use std::{
    collections::{hash_map::Entry, HashMap},
    fmt::Debug,
    hash::Hash,
};

use chrono::NaiveDateTime;
use diesel_async::AsyncPgConnection;
use metrics::counter;
use tycho_common::storage::{
    BlockIdentifier, BlockOrTimestamp, StorageError, Version, VersionKind,
};

use crate::postgres::{
    instance::{
        active::{instance_limits, InstanceLimits},
        InstanceId,
    },
    maybe_lookup_version_ts,
};

/// Which rows answer a read at a version.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ReadAt {
    /// The current tables answer: every current row is valid at this version, so the read takes
    /// them all, unfiltered. No current row is newer than the head, because the writer saves the
    /// extraction state in the same transaction as the rows.
    Current,
    /// A version before the head: current rows with `valid_from <= ts`, and history rows with
    /// `valid_from <= ts < valid_to` and `valid_to <= head`.
    ///
    /// When the head and the rows come from one snapshot, `valid_to <= head` removes no row: it
    /// lets Postgres skip the history days that pg_partman makes in advance. Read the head in the
    /// same snapshot as the rows. Outside one snapshot, the filter drops a key that the writer
    /// moves between the head lookup and the row queries.
    Past { ts: NaiveDateTime, head: NaiveDateTime },
}

impl ReadAt {
    /// The `valid_from` bound of the current rows: `None` for `Current`, which takes every current
    /// row, and `ts` for `Past`.
    pub(super) fn current_until(self) -> Option<NaiveDateTime> {
        match self {
            ReadAt::Current => None,
            ReadAt::Past { ts, .. } => Some(ts),
        }
    }
}

/// Resolves the version `at` of `instance` to the rows that answer it.
///
/// In this order:
/// - `None` or the `Latest` block with kind `Last`: `Current`, without a query.
/// - a timestamp at or after the head, or any timestamp when the instance has no head: `Current`.
/// - a timestamp before the history horizon: `Unsupported`, because older history is dropped.
/// - a timestamp before the base block of the instance: `Unsupported`, because the instance has no
///   history before it.
/// - any other timestamp before the head: `Past { ts, head }`.
///
/// A version kind other than `Last` is `Unsupported`.
pub(super) async fn resolve_version(
    instance: InstanceId,
    at: Option<&Version>,
    conn: &mut AsyncPgConnection,
) -> Result<ReadAt, StorageError> {
    let Some(at) = at else {
        return Ok(ReadAt::Current);
    };
    if let Version(BlockOrTimestamp::Block(BlockIdentifier::Latest(_)), VersionKind::Last) = at {
        return Ok(ReadAt::Current);
    }
    let ts = maybe_lookup_version_ts(at, conn).await?;
    let limits = instance_limits(instance, conn).await?;
    resolve_ts(instance, &limits, ts)
}

/// Resolves a timestamp as [`resolve_version`] does, for an instance with these `limits`.
fn resolve_ts(
    instance: InstanceId,
    limits: &InstanceLimits,
    ts: NaiveDateTime,
) -> Result<ReadAt, StorageError> {
    let Some(head) = limits.head.filter(|head| ts < *head) else {
        return Ok(ReadAt::Current);
    };
    if ts < limits.history_horizon {
        return Err(StorageError::Unsupported(format!(
            "version {ts} is before the history horizon {} (now() - partition_retention()): older \
             history is dropped",
            limits.history_horizon
        )));
    }
    if let Some(base) = limits.base.filter(|base| ts < *base) {
        return Err(StorageError::Unsupported(format!(
            "version {ts} is before the base block of instance {instance} at {base}: the instance \
             has no history before it"
        )));
    }
    Ok(ReadAt::Past { ts, head })
}

/// Collects `rows` into a map by outer key, then by inner key. `Unexpected` if two rows have the
/// same outer and inner key: two rows of `entity` are then valid at one version, which the writer
/// must prevent. The error names the `instance` and the version of `read`, and
/// `storage_overlapping_versions{entity}` counts it.
pub(super) fn unique_by_key_nested<O, I, V>(
    entity: &'static str,
    instance: InstanceId,
    read: ReadAt,
    rows: impl IntoIterator<Item = ((O, I), V)>,
) -> Result<HashMap<O, HashMap<I, V>>, StorageError>
where
    O: Eq + Hash + Debug,
    I: Eq + Hash + Debug,
{
    rows.into_iter().try_fold(
        HashMap::new(),
        |mut map: HashMap<O, HashMap<I, V>>, ((outer, inner), value)| {
            match map.entry(outer) {
                Entry::Vacant(e) => {
                    e.insert(HashMap::from([(inner, value)]));
                }
                Entry::Occupied(mut e) if !e.get().contains_key(&inner) => {
                    e.get_mut().insert(inner, value);
                }
                Entry::Occupied(e) => {
                    return Err(overlap(entity, instance, read, (e.key(), &inner)));
                }
            }
            Ok(map)
        },
    )
}

/// Collects `rows` into a map by key. `Unexpected` if two rows have the same key, as for
/// [`unique_by_key_nested`].
pub(super) fn unique_by_key<K: Eq + Hash + Debug, V>(
    entity: &'static str,
    instance: InstanceId,
    read: ReadAt,
    rows: impl IntoIterator<Item = (K, V)>,
) -> Result<HashMap<K, V>, StorageError> {
    rows.into_iter()
        .try_fold(HashMap::new(), |mut map, (key, value)| match map.entry(key) {
            Entry::Vacant(e) => {
                e.insert(value);
                Ok(map)
            }
            Entry::Occupied(e) => Err(overlap(entity, instance, read, e.key())),
        })
}

/// The error for two rows of `key` of `entity` valid at the version of `read`. Counts it in
/// `storage_overlapping_versions{entity}`.
fn overlap(
    entity: &'static str,
    instance: InstanceId,
    read: ReadAt,
    key: impl Debug,
) -> StorageError {
    counter!("storage_overlapping_versions", "entity" => entity).increment(1);
    let version = match read {
        ReadAt::Current => "the head".to_string(),
        ReadAt::Past { ts, head: _ } => format!("version {ts}"),
    };
    StorageError::Unexpected(format!(
        "{entity} of instance {instance} at {version}: two rows of {key:?} are valid"
    ))
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use chrono::{NaiveDate, NaiveDateTime};
    use rstest::rstest;
    use tycho_common::{
        models::Chain,
        storage::{BlockIdentifier, BlockOrTimestamp, StorageError, Version, VersionKind},
    };

    use super::{resolve_ts, resolve_version, unique_by_key, unique_by_key_nested, ReadAt};
    use crate::postgres::{
        instance::{active::InstanceLimits, InstanceId},
        testing::instance_test_connection,
    };

    fn day(d: u32) -> NaiveDateTime {
        NaiveDate::from_ymd_opt(2020, 1, d)
            .and_then(|date| date.and_hms_opt(0, 0, 0))
            .expect("a valid date")
    }

    fn latest() -> Version {
        Version(
            BlockOrTimestamp::Block(BlockIdentifier::Latest(Chain::Ethereum)),
            VersionKind::Last,
        )
    }

    #[rstest]
    #[case::no_version(None)]
    #[case::latest(Some(latest()))]
    #[tokio::test]
    async fn test_resolve_version_at_the_head_does_not_look_up_the_instance(
        #[case] at: Option<Version>,
    ) {
        let mut conn = instance_test_connection().await;
        let missing = InstanceId(-1);

        let read = resolve_version(missing, at.as_ref(), &mut conn)
            .await
            .unwrap();
        let past = Version(BlockOrTimestamp::Timestamp(day(1)), VersionKind::Last);
        let looked_up = resolve_version(missing, Some(&past), &mut conn).await;

        assert_eq!(read, ReadAt::Current);
        assert!(matches!(looked_up, Err(StorageError::NotFound(..))), "{looked_up:?}");
    }

    #[rstest]
    #[case::at_head(Some(day(5)), None, day(5), Ok(ReadAt::Current))]
    #[case::after_head(Some(day(5)), None, day(6), Ok(ReadAt::Current))]
    #[case::without_head(None, None, day(1), Ok(ReadAt::Current))]
    #[case::before_head(Some(day(5)), None, day(3), Ok(ReadAt::Past { ts: day(3), head: day(5) }))]
    #[case::at_horizon(Some(day(5)), None, day(2), Ok(ReadAt::Past { ts: day(2), head: day(5) }))]
    #[case::at_base(Some(day(5)), Some(day(3)), day(3), Ok(ReadAt::Past { ts: day(3), head: day(5) }))]
    #[case::before_horizon(Some(day(5)), None, day(1), Err("history horizon"))]
    #[case::before_base(Some(day(5)), Some(day(4)), day(3), Err("base block"))]
    fn test_resolve_ts(
        #[case] head: Option<NaiveDateTime>,
        #[case] base: Option<NaiveDateTime>,
        #[case] ts: NaiveDateTime,
        #[case] expected: Result<ReadAt, &str>,
    ) {
        let limits = InstanceLimits { head, base, history_horizon: day(2) };

        let result = resolve_ts(InstanceId(1), &limits, ts);

        match (result, expected) {
            (Ok(read), Ok(expected)) => assert_eq!(read, expected),
            (Err(StorageError::Unsupported(msg)), Err(part)) => {
                assert!(msg.contains(part), "{msg}")
            }
            (result, expected) => panic!("expected {expected:?}, got {result:?}"),
        }
    }

    #[test]
    fn test_unique_by_key_nested_collects_rows() {
        let map = unique_by_key_nested(
            "protocol_state",
            InstanceId(7),
            ReadAt::Current,
            [((1, "x"), "a"), ((1, "y"), "b"), ((2, "x"), "c")],
        )
        .unwrap();

        assert_eq!(
            map,
            HashMap::from([
                (1, HashMap::from([("x", "a"), ("y", "b")])),
                (2, HashMap::from([("x", "c")])),
            ])
        );
    }

    #[rstest]
    #[case::current(ReadAt::Current, "the head")]
    #[case::past(ReadAt::Past { ts: day(3), head: day(5) }, "version 2020-01-03 00:00:00")]
    fn test_unique_by_key_nested_fails_on_a_repeated_key(
        #[case] read: ReadAt,
        #[case] version: &str,
    ) {
        let result = unique_by_key_nested(
            "protocol_state",
            InstanceId(7),
            read,
            [((42, "x"), "a"), ((42, "x"), "b")],
        );

        let Err(StorageError::Unexpected(msg)) = result else {
            panic!("expected Unexpected, got {result:?}");
        };
        assert_eq!(
            msg,
            format!("protocol_state of instance 7 at {version}: two rows of (42, \"x\") are valid")
        );
    }

    #[test]
    fn test_unique_by_key_collects_rows() {
        let map =
            unique_by_key("contract_code", InstanceId(7), ReadAt::Current, [(1, "a"), (2, "b")])
                .unwrap();

        assert_eq!(map, HashMap::from([(1, "a"), (2, "b")]));
    }

    #[test]
    fn test_unique_by_key_fails_on_a_repeated_key() {
        let read = ReadAt::Past { ts: day(3), head: day(5) };
        let result = unique_by_key("contract_code", InstanceId(7), read, [(42, "a"), (42, "b")]);

        let Err(StorageError::Unexpected(msg)) = result else {
            panic!("expected Unexpected, got {result:?}");
        };
        assert_eq!(
            msg,
            "contract_code of instance 7 at version 2020-01-03 00:00:00: two rows of 42 are valid"
        );
    }
}
