//! The instance an extractor runs. Every process plans it without writing; only the database
//! writer creates or activates it.
use diesel::{
    prelude::*,
    sql_query,
    sql_types::{Int4, Text},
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
}

/// The active instance that [`ensure_instance`] returns.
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
/// extractor must not run the instance: it is loading or dropped, or another instance serves the
/// protocol. The message says what to do.
pub async fn plan_instance(
    protocol_system: &str,
    label: &str,
    conn: &mut AsyncPgConnection,
) -> Result<InstancePlan, StorageError> {
    let stored = read_stored(protocol_system, label, conn).await?;
    plan(protocol_system, label, &stored)
}

/// Makes the instance `label` of `protocol_system` the active instance of its protocol, as
/// [`plan_instance`] plans it, and creates the instance with its partitions when the plan says
/// so.
///
/// Runs in one transaction that first checks that the stored writer epoch is `epoch`, so only the
/// database writer changes instances. Before it activates a stored instance, it checks that no
/// component of the instance has the external id of a component of another active instance.
///
/// The gateway that calls it has run the migrations and stored its protocol systems when it was
/// built.
///
/// Fails with `Fenced` when another process claimed a newer epoch, with `DuplicateEntry` for the
/// first external id that another active instance has too, and as [`plan_instance`] fails.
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
            let ensured = match plan(protocol_system, label, &stored)? {
                InstancePlan::Run(instance) => return Ok(EnsuredInstance::Existing(instance)),
                InstancePlan::Activate(instance) => {
                    check_external_ids_unique(instance, conn).await?;
                    EnsuredInstance::Existing(instance)
                }
                InstancePlan::Create => {
                    EnsuredInstance::Created(create(stored.system_id, label, conn).await?)
                }
            };
            diesel::update(schema::protocol_system::table.find(stored.system_id))
                .set(schema::protocol_system::active_instance_id.eq(ensured.id()))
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

/// What the database holds for one label of a protocol.
#[derive(Debug, Clone, Copy)]
struct Stored {
    system_id: i64,
    /// The instance with the label, and its status.
    labelled: Option<(InstanceId, InstanceStatus)>,
    /// The active instance of the protocol.
    active: Option<InstanceId>,
}

/// One statement, so the label and the active instance come from one state of the database.
async fn read_stored(
    protocol_system: &str,
    label: &str,
    conn: &mut AsyncPgConnection,
) -> Result<Stored, StorageError> {
    let (system_id, active, labelled) = schema::protocol_system::table
        .left_join(
            protocol_instance::table.on(protocol_instance::protocol_system_id
                .eq(schema::protocol_system::id)
                .and(protocol_instance::label.eq(label))),
        )
        .filter(schema::protocol_system::name.eq(protocol_system))
        .select((
            schema::protocol_system::id,
            schema::protocol_system::active_instance_id,
            (protocol_instance::id, protocol_instance::status).nullable(),
        ))
        .get_result(conn)
        .await
        .map_err(|err| storage_error_from_diesel(err, "ProtocolSystem", protocol_system, None))?;
    Ok(Stored { system_id, labelled, active })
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
        (Some((instance, InstanceStatus::Ready)), Some(active)) => {
            Err(StorageError::Unsupported(format!(
                "{protocol_system} is served by instance {active}; switching it to instance \
                 {instance} ({label}) is not supported yet"
            )))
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
    #[diesel(sql_type = Text)]
    external_id: String,
}

/// Fails with `DuplicateEntry` for the first external id of a component of `instance` that a
/// component of another active instance has too. Reads with an external id that has no protocol
/// system rely on external ids being unique across the active instances.
async fn check_external_ids_unique(
    instance: InstanceId,
    conn: &mut AsyncPgConnection,
) -> Result<(), PostgresError> {
    let duplicate: Option<ExternalId> = sql_query(
        "SELECT c.external_id FROM tycho.protocol_component c \
         JOIN tycho.protocol_component o ON o.external_id = c.external_id \
         WHERE c.instance_id = $1 \
         AND o.instance_id IN ( \
             SELECT active_instance_id FROM protocol_system \
             WHERE active_instance_id IS NOT NULL AND active_instance_id <> $1) \
         LIMIT 1",
    )
    .bind::<Int4, _>(instance)
    .get_result(conn)
    .await
    .optional()
    .map_err(|err| {
        storage_error_from_diesel(err, "ProtocolComponent", &instance.to_string(), None)
    })?;
    match duplicate {
        None => Ok(()),
        Some(ExternalId { external_id }) => Err(PostgresError(StorageError::DuplicateEntry(
            format!("ProtocolComponent of instance {instance}, in another active instance"),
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
    use tycho_common::storage::StorageError;

    use super::ensure_instance;
    use crate::postgres::{
        db_fixtures,
        instance::{orm::InstanceStatus, schema::tycho::protocol_instance},
        schema,
        testing::instance_test_connection,
    };

    #[derive(QueryableByName)]
    struct Leaf {
        #[diesel(sql_type = Text)]
        tablename: String,
    }

    /// A test connection with the protocol system `vm:curve` stored.
    async fn setup() -> AsyncPgConnection {
        let mut conn = instance_test_connection().await;
        db_fixtures::insert_protocol_system(&mut conn, "vm:curve".to_string()).await;
        conn
    }

    #[tokio::test]
    async fn test_ensure_instance_creates_an_active_instance_with_its_partitions() {
        let mut conn = setup().await;

        let (instance, created) = ensure_instance("vm:curve", "0.0.1", &mut conn)
            .await
            .unwrap();

        assert!(created);
        let status: InstanceStatus = protocol_instance::table
            .find(instance)
            .select(protocol_instance::status)
            .get_result(&mut conn)
            .await
            .unwrap();
        assert_eq!(status, InstanceStatus::Ready);
        let active: Option<i32> = schema::protocol_system::table
            .filter(schema::protocol_system::name.eq("vm:curve"))
            .select(schema::protocol_system::active_instance_id)
            .get_result(&mut conn)
            .await
            .unwrap();
        assert_eq!(active, Some(instance.0));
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
    async fn test_ensure_instance_returns_the_stored_instance() {
        let mut conn = setup().await;
        let (first, _) = ensure_instance("vm:curve", "0.0.1", &mut conn)
            .await
            .unwrap();

        let (second, created) = ensure_instance("vm:curve", "0.0.1", &mut conn)
            .await
            .unwrap();

        assert_eq!(first, second);
        assert!(!created);
    }

    #[tokio::test]
    async fn test_ensure_instance_fails_for_a_dropped_instance() {
        let mut conn = setup().await;
        let (instance, _) = ensure_instance("vm:curve", "0.0.1", &mut conn)
            .await
            .unwrap();
        diesel::update(protocol_instance::table.find(instance))
            .set(protocol_instance::status.eq(InstanceStatus::Dropped))
            .execute(&mut conn)
            .await
            .unwrap();

        let result = ensure_instance("vm:curve", "0.0.1", &mut conn).await;

        assert!(matches!(result, Err(StorageError::Unexpected(_))), "{result:?}");
    }

    #[tokio::test]
    async fn test_ensure_instance_fails_for_an_unknown_protocol_system() {
        let mut conn = instance_test_connection().await;

        let result = ensure_instance("vm:unknown", "0.0.1", &mut conn).await;

        assert!(matches!(result, Err(StorageError::NotFound(..))), "{result:?}");
    }
}
