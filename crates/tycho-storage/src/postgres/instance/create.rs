//! The instance an extractor runs. Every process plans it without writing; only the database
//! writer creates it, activates it, or records a switch to it.
use diesel::{
    prelude::*,
    sql_query,
    sql_types::{BigInt, Int4, Nullable, Text},
};
use diesel_async::{
    scoped_futures::ScopedFutureExt, AsyncConnection, AsyncPgConnection, RunQueryDsl,
};
use tycho_common::storage::StorageError;

use crate::postgres::{
    instance::{
        orm::{InstanceStatus, NewProtocolInstance},
        schema::tycho::protocol_instance,
        InstanceId,
    },
    schema, storage_error_from_diesel, writer_epoch, PostgresError,
};

/// What the database writer does so that an extractor can run the instance with its label.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InstancePlan {
    /// Nothing: the instance is the active instance of its protocol.
    Run(InstanceId),
    /// Make the instance active: it is ready, and its protocol has no active instance.
    Activate(InstanceId),
    /// Create the instance and make it active: no instance has the label, and the protocol has no
    /// active instance.
    Create,
    /// Record the switch to the instance: it is ready, and another instance is active.
    Switch(InstanceId),
    /// Catch the instance up, then make it active with `activate_instance`: it is ready, another
    /// instance is active, and the switch is recorded.
    CatchUp(InstanceId),
}

/// The instance that [`ensure_instance`] returns. It is active, unless the protocol switches to it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EnsuredInstance {
    /// The instance was stored before the call.
    Existing(InstanceId),
    /// The call created the instance, so it holds no data yet.
    Created(InstanceId),
}

impl EnsuredInstance {
    /// The id of the instance.
    pub fn id(self) -> InstanceId {
        match self {
            Self::Existing(instance) | Self::Created(instance) => instance,
        }
    }
}

/// Plans what the database writer does for the instance `label` of `protocol_system`, without
/// writing.
///
/// Fails with `NotFound` when the protocol system is not stored, and with `Unsupported` when an
/// extractor must not run the instance: it is loading or dropped, or it is not stored and another
/// instance serves the protocol. The message says what to do. Before a switch is recorded, fails
/// with `DuplicateEntry` for the first external id that an active instance of another protocol has
/// too. After that, only [`activate_instance`] checks it, so that a duplicate that appears during
/// the catch-up does not stop the other protocols of the process.
pub async fn plan_instance(
    protocol_system: &str,
    label: &str,
    conn: &mut AsyncPgConnection,
) -> Result<InstancePlan, StorageError> {
    let stored = read_stored(protocol_system, label, conn).await?;
    let plan = plan(protocol_system, label, &stored)?;
    if let InstancePlan::Switch(instance) = plan {
        check_external_ids_unique(instance, conn).await?;
    }
    Ok(plan)
}

/// Stores what [`plan_instance`] plans for the instance `label` of `protocol_system`, and creates
/// the instance with its partitions when the plan says so.
///
/// The instance becomes the active instance of its protocol. When another instance is active, that
/// one stays active and the call records the switch in `protocol_system.switching_to`; any other
/// plan clears that column.
///
/// Runs in one transaction that first checks that the stored writer epoch is `epoch`, so only the
/// database writer changes instances. Before it activates a stored instance, it checks that no
/// component of the instance has the external id of a component of another active protocol.
///
/// The gateway that calls it has run the migrations and stored its protocol systems when it was
/// built.
///
/// Fails with `Fenced` when another process claimed a newer epoch, with `DuplicateEntry` for the
/// first external id that an active instance of another protocol has too when it activates a
/// stored instance, and with `NotFound` or `Unsupported` as [`plan_instance`] does.
pub async fn ensure_instance(
    protocol_system: &str,
    label: &str,
    epoch: i64,
    conn: &mut AsyncPgConnection,
) -> Result<EnsuredInstance, StorageError> {
    conn.transaction(|conn| {
        async move {
            // Attaching partitions can wait for a lock while this transaction holds the epoch row,
            // which the next writer needs. The process then restarts and tries again.
            sql_query("SET LOCAL lock_timeout = '30s'")
                .execute(conn)
                .await?;
            writer_epoch::lock_epoch_row_and_verify(conn, epoch).await?;
            let stored = read_stored(protocol_system, label, conn).await?;
            let (ensured, switching_to) = match plan(protocol_system, label, &stored)? {
                InstancePlan::Run(instance) if stored.switching_to.is_none() => {
                    return Ok(EnsuredInstance::Existing(instance));
                }
                InstancePlan::Run(instance) => (EnsuredInstance::Existing(instance), None),
                InstancePlan::Activate(instance) => {
                    check_external_ids_unique(instance, conn).await?;
                    (EnsuredInstance::Existing(instance), None)
                }
                InstancePlan::Create => {
                    let instance = create(stored.system_id, label, conn).await?;
                    (EnsuredInstance::Created(instance), None)
                }
                InstancePlan::Switch(instance) | InstancePlan::CatchUp(instance) => {
                    (EnsuredInstance::Existing(instance), Some(instance))
                }
            };
            let active = if switching_to.is_some() { stored.active } else { Some(ensured.id()) };
            diesel::update(schema::protocol_system::table.find(stored.system_id))
                .set((
                    schema::protocol_system::active_instance_id.eq(active),
                    schema::protocol_system::switching_to.eq(switching_to),
                ))
                .execute(conn)
                .await
                .map_err(|err| {
                    storage_error_from_diesel(err, "ProtocolSystem", protocol_system, None)
                })?;
            Ok::<_, PostgresError>(ensured)
        }
        .scope_boxed()
    })
    .await
    .map_err(StorageError::from)
}

/// Postgres advisory lock key that lets one [`activate_instance`] run at a time.
pub const ACTIVATION_LOCK_KEY: i64 = 0x7479_6368_6f5f_6163;

/// Makes `instance` the active instance of its protocol and ends the switch to it, which
/// [`ensure_instance`] recorded.
///
/// Runs in one transaction that first checks that the stored writer epoch is `epoch`. The instance
/// gets the TVL of every component that the former active instance has too, because no extractor
/// writes the TVL, and a read with a minimum TVL leaves out a component without one.
///
/// Two calls take turns: otherwise each could miss a component id that the other is activating. The
/// one that waits does not hold the epoch row, so it does not hold up a new writer. This needs the
/// default isolation level, READ COMMITTED: under a higher one, the call that waited would not see
/// what the other one activated.
///
/// Fails with `Fenced` when another process claimed a newer epoch, with `Unsupported` when no
/// protocol switches to `instance`, and with `DuplicateEntry` for the first external id that an
/// active instance of another protocol has too.
pub async fn activate_instance(
    instance: InstanceId,
    epoch: i64,
    conn: &mut AsyncPgConnection,
) -> Result<(), StorageError> {
    conn.transaction(|conn| {
        async move {
            sql_query("SET LOCAL lock_timeout = '30s'")
                .execute(conn)
                .await?;
            sql_query("SELECT pg_advisory_xact_lock($1)")
                .bind::<BigInt, _>(ACTIVATION_LOCK_KEY)
                .execute(conn)
                .await?;
            writer_epoch::lock_epoch_row_and_verify(conn, epoch).await?;
            let (system_id, former) = schema::protocol_system::table
                .filter(schema::protocol_system::switching_to.eq(instance))
                .select((schema::protocol_system::id, schema::protocol_system::active_instance_id))
                .get_result::<(i64, Option<InstanceId>)>(conn)
                .await
                .optional()?
                .ok_or_else(|| {
                    PostgresError(StorageError::Unsupported(format!(
                        "cannot activate instance {instance}: no protocol is switching to it"
                    )))
                })?;
            check_external_ids_unique(instance, conn).await?;
            if let Some(former) = former {
                copy_tvl(former, instance, conn).await?;
            }
            diesel::update(schema::protocol_system::table.find(system_id))
                .set((
                    schema::protocol_system::active_instance_id.eq(instance),
                    schema::protocol_system::switching_to.eq(None::<InstanceId>),
                ))
                .execute(conn)
                .await?;
            Ok::<_, PostgresError>(())
        }
        .scope_boxed()
    })
    .await
    .map_err(StorageError::from)
}

/// Gives every component of `to` the TVL of the component of `from` with the same external id. A
/// component without one there keeps what it has.
async fn copy_tvl(
    from: InstanceId,
    to: InstanceId,
    conn: &mut AsyncPgConnection,
) -> Result<(), PostgresError> {
    sql_query(
        "INSERT INTO tycho.component_tvl (instance_id, protocol_component_id, tvl) \
         SELECT n.instance_id, n.id, t.tvl \
         FROM tycho.component_tvl t \
         JOIN tycho.protocol_component o \
             ON o.instance_id = t.instance_id AND o.id = t.protocol_component_id \
         JOIN tycho.protocol_component n ON n.external_id = o.external_id \
         WHERE t.instance_id = $1 AND n.instance_id = $2 \
         ON CONFLICT (instance_id, protocol_component_id) DO UPDATE SET tvl = EXCLUDED.tvl",
    )
    .bind::<Int4, _>(from)
    .bind::<Int4, _>(to)
    .execute(conn)
    .await?;
    Ok(())
}

/// What the database holds for one label of a protocol.
#[derive(Debug, Clone, Copy)]
struct Stored {
    system_id: i64,
    /// The instance with the label, and its status.
    labelled: Option<(InstanceId, InstanceStatus)>,
    /// The active instance of the protocol.
    active: Option<InstanceId>,
    /// The instance the protocol switches to.
    switching_to: Option<InstanceId>,
}

/// One statement, so the label and both instances come from one state of the database.
async fn read_stored(
    protocol_system: &str,
    label: &str,
    conn: &mut AsyncPgConnection,
) -> Result<Stored, StorageError> {
    let (system_id, active, switching_to, labelled) = schema::protocol_system::table
        .left_join(
            protocol_instance::table.on(protocol_instance::protocol_system_id
                .eq(schema::protocol_system::id)
                .and(protocol_instance::label.eq(label))),
        )
        .filter(schema::protocol_system::name.eq(protocol_system))
        .select((
            schema::protocol_system::id,
            schema::protocol_system::active_instance_id,
            schema::protocol_system::switching_to,
            (protocol_instance::id, protocol_instance::status).nullable(),
        ))
        .get_result(conn)
        .await
        .map_err(|err| storage_error_from_diesel(err, "ProtocolSystem", protocol_system, None))?;
    Ok(Stored { system_id, labelled, active, switching_to })
}

/// The plan for what is stored for the label. It reads nothing, so every process that reads the
/// same rows plans the same.
fn plan(protocol_system: &str, label: &str, stored: &Stored) -> Result<InstancePlan, StorageError> {
    match (stored.labelled, stored.active) {
        (Some((instance, InstanceStatus::Ready)), Some(active)) if instance == active => {
            Ok(InstancePlan::Run(instance))
        }
        (Some((instance, InstanceStatus::Ready)), None) => Ok(InstancePlan::Activate(instance)),
        (None, None) => Ok(InstancePlan::Create),
        (Some((instance, InstanceStatus::Ready)), Some(_)) => {
            if stored.switching_to == Some(instance) {
                Ok(InstancePlan::CatchUp(instance))
            } else {
                Ok(InstancePlan::Switch(instance))
            }
        }
        (Some((instance, InstanceStatus::Loading)), _) => Err(StorageError::Unsupported(format!(
            "instance {instance} ({protocol_system} {label}) is still loading; wait until its \
             import finishes"
        ))),
        (Some((instance, InstanceStatus::Dropped)), _) => Err(StorageError::Unsupported(format!(
            "instance {instance} ({protocol_system} {label}) was dropped, and a label is never \
             reused; run an spkg with another version"
        ))),
        (None, Some(active)) => Err(StorageError::Unsupported(format!(
            "{protocol_system} is served by instance {active}, and no instance has the label \
             {label}; import {label} before running it"
        ))),
    }
}

#[derive(QueryableByName)]
struct ExternalId {
    #[diesel(sql_type = Nullable<Text>)]
    external_id: Option<String>,
}

/// Fails with `DuplicateEntry` for an external id of a component of `instance` that a component of
/// an active instance of another protocol has too, ignoring case. Reads with an external id that
/// has no protocol system rely on external ids being unique across the active instances. The active
/// instance of the same protocol may share them, because `instance` replaces it.
async fn check_external_ids_unique(
    instance: InstanceId,
    conn: &mut AsyncPgConnection,
) -> Result<(), PostgresError> {
    // With `LIMIT 1` instead of `min`, Postgres expects an early match and picks a nested loop,
    // which reads every pair of components when there is no duplicate.
    let ExternalId { external_id } = sql_query(
        "SELECT min(c.external_id) AS external_id FROM tycho.protocol_component c \
         JOIN tycho.protocol_component o ON lower(o.external_id COLLATE \"C\") = \
             lower(c.external_id COLLATE \"C\") \
         WHERE c.instance_id = $1 \
         AND o.instance_id IN ( \
             SELECT a.id FROM protocol_system s \
             JOIN tycho.protocol_instance a ON a.id = s.active_instance_id \
             WHERE a.protocol_system_id <> ( \
                 SELECT protocol_system_id FROM tycho.protocol_instance WHERE id = $1))",
    )
    .bind::<Int4, _>(instance)
    .get_result(conn)
    .await
    .map_err(|err| {
        storage_error_from_diesel(err, "ProtocolComponent", &instance.to_string(), None)
    })?;
    match external_id {
        None => Ok(()),
        Some(external_id) => Err(PostgresError(StorageError::DuplicateEntry(
            format!("ProtocolComponent of instance {instance}, active in another protocol too"),
            external_id,
        ))),
    }
}

/// Inserts the instance row, then creates and attaches its partitions.
async fn create(
    protocol_system_id: i64,
    label: &str,
    conn: &mut AsyncPgConnection,
) -> Result<InstanceId, StorageError> {
    let instance: InstanceId = diesel::insert_into(protocol_instance::table)
        .values(NewProtocolInstance {
            protocol_system_id,
            label: label.to_string(),
            status: InstanceStatus::Loading,
            base_block_number: None,
            base_block_hash: None,
            base_block_ts: None,
            source: "extractor".to_string(),
        })
        .returning(protocol_instance::id)
        .get_result(conn)
        .await
        .map_err(|err| storage_error_from_diesel(err, "ProtocolInstance", label, None))?;
    for function in ["tycho.create_instance_leaves", "tycho.attach_instance_leaves"] {
        sql_query(format!("SELECT {function}($1)"))
            .bind::<Int4, _>(instance)
            .execute(conn)
            .await
            .map_err(|err| {
                storage_error_from_diesel(err, "ProtocolInstance", &instance.to_string(), None)
            })?;
    }
    diesel::update(protocol_instance::table.find(instance))
        .set(protocol_instance::status.eq(InstanceStatus::Ready))
        .execute(conn)
        .await
        .map_err(|err| {
            storage_error_from_diesel(err, "ProtocolInstance", &instance.to_string(), None)
        })?;
    Ok(instance)
}

#[cfg(test)]
mod tests {
    use diesel::{prelude::*, sql_query, sql_types::Text};
    use diesel_async::{AsyncPgConnection, RunQueryDsl};
    use rstest::rstest;
    use tycho_common::{models::Chain, storage::StorageError, Bytes};

    use super::{
        activate_instance, ensure_instance, plan, plan_instance, EnsuredInstance, InstancePlan,
        Stored,
    };
    use crate::postgres::{
        db_fixtures,
        instance::{
            gateway::PostgresGatewayNew,
            orm::InstanceStatus,
            schema::tycho::{component_tvl, protocol_component, protocol_instance},
            InstanceId,
        },
        schema,
        testing::instance_test_connection,
    };

    #[derive(QueryableByName)]
    struct Leaf {
        #[diesel(sql_type = Text)]
        tablename: String,
    }

    /// A test connection with the protocol system `vm:curve` stored, and its id.
    async fn setup() -> (AsyncPgConnection, i64) {
        let mut conn = instance_test_connection().await;
        let system = db_fixtures::insert_protocol_system(&mut conn, "vm:curve".to_string()).await;
        (conn, system)
    }

    /// The stored writer epoch, which these tests pass as the claimed one.
    async fn stored_epoch(conn: &mut AsyncPgConnection) -> i64 {
        schema::writer_epoch::table
            .select(schema::writer_epoch::epoch)
            .get_result(conn)
            .await
            .unwrap()
    }

    async fn active_instance(conn: &mut AsyncPgConnection, system: &str) -> Option<InstanceId> {
        schema::protocol_system::table
            .filter(schema::protocol_system::name.eq(system))
            .select(schema::protocol_system::active_instance_id)
            .get_result(conn)
            .await
            .unwrap()
    }

    /// The active instance of `system` and the one it switches to.
    async fn pointers(
        conn: &mut AsyncPgConnection,
        system: &str,
    ) -> (Option<InstanceId>, Option<InstanceId>) {
        schema::protocol_system::table
            .filter(schema::protocol_system::name.eq(system))
            .select((
                schema::protocol_system::active_instance_id,
                schema::protocol_system::switching_to,
            ))
            .get_result(conn)
            .await
            .unwrap()
    }

    struct Versions {
        conn: AsyncPgConnection,
        epoch: i64,
        /// The active instance of `vm:curve`, labelled `v0.0.1`.
        old: InstanceId,
        /// A ready instance of `vm:curve`, labelled `v0.0.2`.
        new: InstanceId,
    }

    async fn setup_versions() -> Versions {
        let (mut conn, system) = setup().await;
        let old = db_fixtures::insert_instance(&mut conn, system, "v0.0.1").await;
        let new = db_fixtures::insert_instance(&mut conn, system, "v0.0.2").await;
        db_fixtures::set_active_instance(&mut conn, system, Some(old)).await;
        let epoch = stored_epoch(&mut conn).await;
        Versions { conn, epoch, old, new }
    }

    /// Records the switch of `vm:curve` to `v0.0.2`.
    async fn record_switch(versions: &mut Versions) {
        ensure_instance("vm:curve", "v0.0.2", versions.epoch, &mut versions.conn)
            .await
            .expect("recording the switch failed");
    }

    /// Stores another protocol whose active instance has the component `external_id`.
    async fn insert_other_protocol_with(conn: &mut AsyncPgConnection, external_id: &str) {
        let other = db_fixtures::insert_protocol_system(conn, "vm:other".to_string()).await;
        let instance = db_fixtures::insert_instance(conn, other, "v0.0.1").await;
        db_fixtures::set_active_instance(conn, other, Some(instance)).await;
        db_fixtures::insert_instance_component(conn, instance, external_id, &[]).await;
    }

    /// The stored TVL of every component of `instance`, by component id.
    async fn tvls(conn: &mut AsyncPgConnection, instance: InstanceId) -> Vec<(i64, f64)> {
        component_tvl::table
            .filter(component_tvl::instance_id.eq(instance))
            .order(component_tvl::protocol_component_id)
            .select((component_tvl::protocol_component_id, component_tvl::tvl))
            .load(conn)
            .await
            .unwrap()
    }

    const A: InstanceId = InstanceId(1);
    const B: InstanceId = InstanceId(2);
    const C: InstanceId = InstanceId(3);

    #[rstest]
    #[case::label_active(
        Some((A, InstanceStatus::Ready)),
        Some(A),
        None,
        Some(InstancePlan::Run(A))
    )]
    #[case::label_ready_none_active(
        Some((A, InstanceStatus::Ready)),
        None,
        None,
        Some(InstancePlan::Activate(A))
    )]
    #[case::no_label_none_active(None, None, None, Some(InstancePlan::Create))]
    #[case::label_ready_other_active(
        Some((A, InstanceStatus::Ready)),
        Some(B),
        None,
        Some(InstancePlan::Switch(A))
    )]
    #[case::label_ready_switch_recorded(
        Some((A, InstanceStatus::Ready)),
        Some(B),
        Some(A),
        Some(InstancePlan::CatchUp(A))
    )]
    #[case::label_ready_switch_to_a_third_recorded(
        Some((A, InstanceStatus::Ready)),
        Some(B),
        Some(C),
        Some(InstancePlan::Switch(A))
    )]
    #[case::label_loading(Some((A, InstanceStatus::Loading)), None, None, None)]
    #[case::label_dropped(Some((A, InstanceStatus::Dropped)), None, None, None)]
    #[case::no_label_other_active(None, Some(B), None, None)]
    fn test_plan(
        #[case] labelled: Option<(InstanceId, InstanceStatus)>,
        #[case] active: Option<InstanceId>,
        #[case] switching_to: Option<InstanceId>,
        #[case] expected: Option<InstancePlan>,
    ) {
        let stored = Stored { system_id: 1, labelled, active, switching_to };

        let planned = plan("vm:curve", "v0.0.2", &stored);

        match expected {
            Some(expected) => assert_eq!(planned.unwrap(), expected),
            None => assert!(matches!(planned, Err(StorageError::Unsupported(_))), "{planned:?}"),
        }
    }

    #[tokio::test]
    async fn test_ensure_instance_creates_an_active_instance_with_its_partitions() {
        let (mut conn, _) = setup().await;
        let epoch = stored_epoch(&mut conn).await;

        let ensured = ensure_instance("vm:curve", "v0.0.1", epoch, &mut conn)
            .await
            .unwrap();

        let EnsuredInstance::Created(instance) = ensured else {
            panic!("expected a created instance, got {ensured:?}");
        };
        let status: InstanceStatus = protocol_instance::table
            .find(instance)
            .select(protocol_instance::status)
            .get_result(&mut conn)
            .await
            .unwrap();
        assert_eq!(status, InstanceStatus::Ready);
        assert_eq!(active_instance(&mut conn, "vm:curve").await, Some(instance));
        let leaves: Vec<Leaf> = sql_query(format!(
            "SELECT tablename FROM pg_tables WHERE schemaname = 'tycho' \
             AND tablename = 'account_i{instance}'"
        ))
        .load(&mut conn)
        .await
        .unwrap();
        let names: Vec<&str> = leaves
            .iter()
            .map(|leaf| leaf.tablename.as_str())
            .collect();
        assert_eq!(names, vec![format!("account_i{instance}")]);
    }

    #[tokio::test]
    async fn test_ensure_instance_returns_the_active_instance() {
        let (mut conn, _) = setup().await;
        let epoch = stored_epoch(&mut conn).await;
        let first = ensure_instance("vm:curve", "v0.0.1", epoch, &mut conn)
            .await
            .unwrap();

        let second = ensure_instance("vm:curve", "v0.0.1", epoch, &mut conn)
            .await
            .unwrap();

        assert_eq!(second, EnsuredInstance::Existing(first.id()));
    }

    #[tokio::test]
    async fn test_ensure_instance_activates_a_ready_instance_of_a_protocol_without_one() {
        let (mut conn, system) = setup().await;
        let imported = db_fixtures::insert_instance(&mut conn, system, "v0.0.1").await;
        let epoch = stored_epoch(&mut conn).await;

        let ensured = ensure_instance("vm:curve", "v0.0.1", epoch, &mut conn)
            .await
            .unwrap();

        assert_eq!(ensured, EnsuredInstance::Existing(imported));
        assert_eq!(active_instance(&mut conn, "vm:curve").await, Some(imported));
    }

    #[tokio::test]
    async fn test_ensure_instance_refuses_a_component_another_active_instance_has() {
        let (mut conn, curve) = setup().await;
        let curve_instance = db_fixtures::insert_instance(&mut conn, curve, "v0.0.1").await;
        db_fixtures::set_active_instance(&mut conn, curve, Some(curve_instance)).await;
        db_fixtures::insert_instance_component(&mut conn, curve_instance, "0xPool", &[]).await;
        let other = db_fixtures::insert_protocol_system(&mut conn, "vm:other".to_string()).await;
        let imported = db_fixtures::insert_instance(&mut conn, other, "v0.0.1").await;
        db_fixtures::insert_instance_component(&mut conn, imported, "0xpool", &[]).await;
        let epoch = stored_epoch(&mut conn).await;

        let result = ensure_instance("vm:other", "v0.0.1", epoch, &mut conn).await;

        assert!(
            matches!(&result, Err(StorageError::DuplicateEntry(_, id)) if id == "0xpool"),
            "{result:?}"
        );
        assert_eq!(active_instance(&mut conn, "vm:other").await, None);
    }

    #[tokio::test]
    async fn test_ensure_instance_is_fenced_on_a_stale_epoch() {
        let (mut conn, _) = setup().await;
        let epoch = stored_epoch(&mut conn).await;

        let result = ensure_instance("vm:curve", "v0.0.1", epoch - 1, &mut conn).await;

        assert!(matches!(result, Err(StorageError::Fenced { .. })), "{result:?}");
        assert_eq!(active_instance(&mut conn, "vm:curve").await, None);
    }

    #[tokio::test]
    async fn test_ensure_instance_refuses_a_missing_label_of_a_served_protocol() {
        let (mut conn, system) = setup().await;
        let served = db_fixtures::insert_instance(&mut conn, system, "v0.0.1").await;
        db_fixtures::set_active_instance(&mut conn, system, Some(served)).await;
        let epoch = stored_epoch(&mut conn).await;

        let result = ensure_instance("vm:curve", "v0.0.2", epoch, &mut conn).await;

        assert!(matches!(result, Err(StorageError::Unsupported(_))), "{result:?}");
        assert_eq!(active_instance(&mut conn, "vm:curve").await, Some(served));
    }

    #[tokio::test]
    async fn test_ensure_instance_records_a_switch_until_the_old_label_returns() {
        let Versions { mut conn, epoch, old, new } = setup_versions().await;

        for _ in 0..2 {
            let ensured = ensure_instance("vm:curve", "v0.0.2", epoch, &mut conn)
                .await
                .unwrap();

            assert_eq!(ensured, EnsuredInstance::Existing(new));
            assert_eq!(pointers(&mut conn, "vm:curve").await, (Some(old), Some(new)));
        }

        let ensured = ensure_instance("vm:curve", "v0.0.1", epoch, &mut conn)
            .await
            .unwrap();

        assert_eq!(ensured, EnsuredInstance::Existing(old));
        assert_eq!(pointers(&mut conn, "vm:curve").await, (Some(old), None));
    }

    #[tokio::test]
    async fn test_ensure_instance_records_no_switch_on_a_stale_epoch() {
        let Versions { mut conn, epoch, old, .. } = setup_versions().await;

        let result = ensure_instance("vm:curve", "v0.0.2", epoch - 1, &mut conn).await;

        assert!(matches!(result, Err(StorageError::Fenced { .. })), "{result:?}");
        assert_eq!(pointers(&mut conn, "vm:curve").await, (Some(old), None));
    }

    #[tokio::test]
    async fn test_plan_instance_refuses_another_protocols_component_until_the_switch_is_recorded() {
        let mut versions = setup_versions().await;
        let new = versions.new;
        db_fixtures::insert_instance_component(&mut versions.conn, new, "0xpool", &[]).await;
        insert_other_protocol_with(&mut versions.conn, "0xPool").await;

        let switch = plan_instance("vm:curve", "v0.0.2", &mut versions.conn).await;
        record_switch(&mut versions).await;
        let catch_up = plan_instance("vm:curve", "v0.0.2", &mut versions.conn).await;

        assert!(
            matches!(&switch, Err(StorageError::DuplicateEntry(_, id)) if id == "0xpool"),
            "{switch:?}"
        );
        assert_eq!(catch_up, Ok(InstancePlan::CatchUp(new)));
    }

    #[tokio::test]
    async fn test_plan_instance_accepts_a_component_the_former_version_has() {
        let Versions { mut conn, old, new, .. } = setup_versions().await;
        db_fixtures::insert_instance_component(&mut conn, old, "0xpool", &[]).await;
        db_fixtures::insert_instance_component(&mut conn, new, "0xpool", &[]).await;

        let planned = plan_instance("vm:curve", "v0.0.2", &mut conn).await;

        assert_eq!(planned, Ok(InstancePlan::Switch(new)));
    }

    #[tokio::test]
    async fn test_activate_instance_moves_the_pointer_and_the_tvl() {
        let mut versions = setup_versions().await;
        record_switch(&mut versions).await;
        let Versions { mut conn, epoch, old, new } = versions;
        let system: i64 = schema::protocol_system::table
            .select(schema::protocol_system::id)
            .filter(schema::protocol_system::name.eq("vm:curve"))
            .get_result(&mut conn)
            .await
            .unwrap();
        let third = db_fixtures::insert_instance(&mut conn, system, "v0.0.3").await;
        for external_id in ["shared", "only_new"] {
            db_fixtures::insert_instance_component(&mut conn, third, external_id, &[]).await;
        }
        db_fixtures::insert_chain(&mut conn, "ethereum").await;
        for (external_id, tvl) in [("shared", 10.0), ("shared_stale", 20.0)] {
            let id = db_fixtures::insert_instance_component(&mut conn, old, external_id, &[]).await;
            db_fixtures::insert_instance_tvl(&mut conn, old, id, tvl).await;
        }
        let only_old =
            db_fixtures::insert_instance_component(&mut conn, old, "only_old", &[]).await;
        db_fixtures::insert_instance_tvl(&mut conn, old, only_old, 30.0).await;
        let shared = db_fixtures::insert_instance_component(&mut conn, new, "shared", &[]).await;
        // A read of a component fails when it has no token.
        let token = Bytes::from("0x01");
        let stale =
            db_fixtures::insert_instance_component(&mut conn, new, "shared_stale", &[token]).await;
        db_fixtures::insert_instance_tvl(&mut conn, new, stale, 1.0).await;
        db_fixtures::insert_instance_component(&mut conn, new, "only_new", &[]).await;
        // An imported instance can use the numeric ids of another one for other components.
        diesel::update(
            protocol_component::table
                .filter(protocol_component::instance_id.eq(third))
                .filter(protocol_component::external_id.eq("only_new")),
        )
        .set(protocol_component::id.eq(only_old))
        .execute(&mut conn)
        .await
        .unwrap();

        activate_instance(new, epoch, &mut conn)
            .await
            .unwrap();

        assert_eq!(pointers(&mut conn, "vm:curve").await, (Some(new), None));
        assert_eq!(tvls(&mut conn, new).await, vec![(shared, 10.0), (stale, 20.0)]);
        assert_eq!(tvls(&mut conn, third).await, Vec::new());
        let page = PostgresGatewayNew::from_connection(&mut conn)
            .await
            .get_protocol_components(
                &Chain::Ethereum,
                Some("vm:curve".to_string()),
                None,
                Some(15.0),
                None,
                &mut conn,
            )
            .await
            .unwrap();
        let ids: Vec<&str> = page
            .entity
            .iter()
            .map(|component| component.id.as_str())
            .collect();
        assert_eq!(ids, vec!["shared_stale"]);
    }

    /// Why [`activate_instance`] refuses to move the pointer.
    #[derive(Debug, Clone, Copy)]
    enum Refusal {
        OtherProtocolHasPool,
        SwitchNotRecorded,
        StaleEpoch,
    }

    #[rstest]
    #[case::other_protocol_has_pool(Refusal::OtherProtocolHasPool)]
    #[case::switch_not_recorded(Refusal::SwitchNotRecorded)]
    #[case::stale_epoch(Refusal::StaleEpoch)]
    #[tokio::test]
    async fn test_activate_instance_changes_nothing_when_it_refuses(#[case] refusal: Refusal) {
        let mut versions = setup_versions().await;
        let (old, new) = (versions.old, versions.new);
        let old_pool =
            db_fixtures::insert_instance_component(&mut versions.conn, old, "0xpool", &[]).await;
        db_fixtures::insert_instance_tvl(&mut versions.conn, old, old_pool, 10.0).await;
        db_fixtures::insert_instance_component(&mut versions.conn, new, "0xpool", &[]).await;
        let mut epoch = versions.epoch;
        match refusal {
            Refusal::OtherProtocolHasPool => {
                record_switch(&mut versions).await;
                insert_other_protocol_with(&mut versions.conn, "0xPool").await;
            }
            Refusal::SwitchNotRecorded => {}
            Refusal::StaleEpoch => {
                record_switch(&mut versions).await;
                epoch -= 1;
            }
        }
        let mut conn = versions.conn;
        let before = pointers(&mut conn, "vm:curve").await;

        let result = activate_instance(new, epoch, &mut conn).await;

        match (refusal, &result) {
            (Refusal::OtherProtocolHasPool, Err(StorageError::DuplicateEntry(_, id))) => {
                assert_eq!(id, "0xpool");
            }
            (Refusal::SwitchNotRecorded, Err(StorageError::Unsupported(_))) |
            (Refusal::StaleEpoch, Err(StorageError::Fenced { .. })) => {}
            _ => panic!("{refusal:?} gave {result:?}"),
        }
        assert_eq!(pointers(&mut conn, "vm:curve").await, before);
        assert_eq!(tvls(&mut conn, new).await, Vec::new());
    }

    #[tokio::test]
    async fn test_plan_instance_reads_without_writing() {
        let (mut conn, _) = setup().await;

        let planned = plan_instance("vm:curve", "v0.0.1", &mut conn)
            .await
            .unwrap();

        assert_eq!(planned, InstancePlan::Create);
        let instances: i64 = protocol_instance::table
            .count()
            .get_result(&mut conn)
            .await
            .unwrap();
        assert_eq!(instances, 0);
    }

    #[tokio::test]
    async fn test_plan_instance_fails_for_an_unknown_protocol_system() {
        let mut conn = instance_test_connection().await;

        let result = plan_instance("vm:unknown", "v0.0.1", &mut conn).await;

        assert!(matches!(result, Err(StorageError::NotFound(..))), "{result:?}");
    }
}
