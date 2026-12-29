use std::sync::Arc;

use chrono::NaiveDateTime;
use diesel_async::{pooled_connection::deadpool::Pool, AsyncPgConnection};
use tycho_common::{models::Chain, storage::StorageError};

use crate::postgres::{
    instance::{
        active::active_instance,
        cache::{component_index::ComponentIndex, token::TokenCache},
        InstanceId,
    },
    writer_epoch::ClaimedEpoch,
    ChainEnumCache, FromConnection, ProtocolSystemEnumCache,
};

/// Inner gateway on the `tycho` instance tables. It runs the SQL for the public gateways.
///
/// A read that names a protocol reads that protocol's read instance, see
/// [`Self::read_instance`]: the instance the gateway is bound to, or the active instance when the
/// gateway is not bound. A read across protocols (tokens, prices, token owners, components or TVL
/// without a protocol) always reads the active instances, on a bound gateway too.
///
/// The database writer and the unbound `CachedGateway`s share one gateway through an `Arc`. A
/// `CachedGateway` bound to an instance holds a clone made by [`Self::bound_to`]: clones share the
/// caches and the claimed writer epoch.
///
/// A read runs several statements and starts no transaction. Run each read in one
/// [`snapshot_transaction`](crate::postgres::snapshot::snapshot_transaction), so a block that
/// commits between its statements cannot change the answer.
///
/// A working name while both inner gateways exist: the cut-over renames it to `PostgresGateway`
/// and deletes the gateway on the old tables.
#[derive(Clone)]
pub struct PostgresGatewayNew {
    pub(super) chain_id_cache: Arc<ChainEnumCache>,
    pub(super) protocol_system_id_cache: Arc<ProtocolSystemEnumCache>,
    /// The start of the retention period. History keeps only versions that end after this time,
    /// so `write_versions` does not archive a version that ends at or before it.
    pub(super) retention_horizon: NaiveDateTime,
    pub(super) token_cache: Option<Arc<TokenCache>>,
    pub(super) component_index: Option<Arc<ComponentIndex>>,
    /// Writer epoch claimed by this process. Clones share it, so a claim through a bound gateway
    /// also counts for the write executor.
    pub(crate) claimed_epoch: ClaimedEpoch,
    bound: Option<BoundInstance>,
}

/// The instance a gateway is bound to, and the protocol system the instance belongs to.
#[derive(Clone)]
struct BoundInstance {
    protocol_system: String,
    id: InstanceId,
}

impl PostgresGatewayNew {
    /// Loads the chain and protocol system names from the database.
    ///
    /// A name added to the database later is unknown to this gateway.
    pub async fn new(
        pool: Pool<AsyncPgConnection>,
        retention_horizon: NaiveDateTime,
    ) -> Result<Self, StorageError> {
        let chain_id_cache = ChainEnumCache::from_pool(pool.clone()).await?;
        let protocol_system_id_cache = ProtocolSystemEnumCache::from_pool(pool).await?;
        Ok(Self {
            chain_id_cache: Arc::new(chain_id_cache),
            protocol_system_id_cache: Arc::new(protocol_system_id_cache),
            retention_horizon,
            token_cache: None,
            component_index: None,
            claimed_epoch: ClaimedEpoch::default(),
            bound: None,
        })
    }

    /// Increments the writer epoch in the database and fences this process's writes on the new
    /// value. See [`ClaimedEpoch::increment_writer_epoch`].
    pub(crate) async fn increment_writer_epoch(
        &self,
        conn: &mut AsyncPgConnection,
    ) -> Result<i64, StorageError> {
        self.claimed_epoch
            .increment_writer_epoch(conn)
            .await
    }

    #[cfg(test)]
    pub async fn from_connection(conn: &mut AsyncPgConnection) -> Self {
        let chain_id_cache = ChainEnumCache::from_connection(conn)
            .await
            .expect("loading the chain cache failed");
        let protocol_system_id_cache = ProtocolSystemEnumCache::from_connection(conn)
            .await
            .expect("loading the protocol system cache failed");
        Self {
            chain_id_cache: Arc::new(chain_id_cache),
            protocol_system_id_cache: Arc::new(protocol_system_id_cache),
            retention_horizon: NaiveDateTime::default(),
            token_cache: None,
            component_index: None,
            claimed_epoch: ClaimedEpoch::default(),
            bound: None,
        }
    }

    /// Answers `get_tokens` from `cache` instead of SQL.
    #[cfg_attr(not(test), expect(dead_code, reason = "no builder wires it until cut-over"))]
    pub fn with_token_cache(mut self, cache: Arc<TokenCache>) -> Self {
        self.token_cache = Some(cache);
        self
    }

    /// Counts and pages `get_protocol_components` reads of one protocol without ids from `index`,
    /// when it has a unit for the protocol's read instance.
    #[cfg_attr(not(test), expect(dead_code, reason = "no builder wires it until cut-over"))]
    pub fn with_component_index(mut self, index: Arc<ComponentIndex>) -> Self {
        self.component_index = Some(index);
        self
    }

    /// This gateway, bound to `instance` of `protocol_system`. The caller names the protocol, so
    /// that a read of another protocol fails without a query.
    pub(crate) fn bound_to(&self, protocol_system: &str, instance: InstanceId) -> Self {
        let bound = BoundInstance { protocol_system: protocol_system.to_string(), id: instance };
        Self { bound: Some(bound), ..self.clone() }
    }

    /// The instance this gateway is bound to. `None` for an unbound gateway.
    pub(crate) fn bound_instance(&self) -> Option<InstanceId> {
        self.bound
            .as_ref()
            .map(|bound| bound.id)
    }

    /// The read instance of `protocol_system`: the instance that answers every read that names
    /// this protocol. Look it up once per read and filter every query of the read on it.
    ///
    /// - Bound gateway: the bound instance, without a query. `Unexpected` when it is bound to an
    ///   instance of another protocol system: use an unbound gateway for that read.
    /// - Unbound gateway: the active instance. `None` if the protocol system has none.
    ///
    /// `NotFound` for an unknown protocol system.
    pub(super) async fn read_instance(
        &self,
        protocol_system: &str,
        conn: &mut AsyncPgConnection,
    ) -> Result<Option<InstanceId>, StorageError> {
        self.get_protocol_system_id(protocol_system)?;
        match &self.bound {
            None => active_instance(protocol_system, conn).await,
            Some(bound) if bound.protocol_system == protocol_system => Ok(Some(bound.id)),
            Some(bound) => Err(StorageError::Unexpected(format!(
                "cannot read {protocol_system} on a gateway bound to instance {} of {}: use an \
                 unbound gateway",
                bound.id, bound.protocol_system
            ))),
        }
    }

    /// The database id of `chain`, or `NotFound` for a chain the database does not know.
    pub(super) fn get_chain_id(&self, chain: &Chain) -> Result<i64, StorageError> {
        self.chain_id_cache.try_get_id(chain)
    }

    /// The database id of the protocol system `name`, or `NotFound` for an unknown name.
    pub(super) fn get_protocol_system_id(&self, name: &str) -> Result<i64, StorageError> {
        self.protocol_system_id_cache
            .try_get_id(&name.to_string())
    }
}

#[cfg(test)]
mod tests {
    use diesel_async::RunQueryDsl;

    use super::*;
    use crate::postgres::{
        db_fixtures,
        testing::{instance_test_connection, run_against_db},
    };

    #[tokio::test]
    async fn test_read_instance_of_a_bound_gateway_runs_no_query() {
        let mut conn = instance_test_connection().await;
        db_fixtures::insert_protocol_system(&mut conn, "vm:curve".to_string()).await;
        let unbound = PostgresGatewayNew::from_connection(&mut conn).await;
        let bound = unbound.bound_to("vm:curve", InstanceId(7));
        // An error aborts the transaction of the test: every later query fails.
        diesel::sql_query("SELECT 1 / 0")
            .execute(&mut conn)
            .await
            .expect_err("dividing by zero must fail");

        let read = bound
            .read_instance("vm:curve", &mut conn)
            .await;
        let queried = unbound
            .read_instance("vm:curve", &mut conn)
            .await;

        assert_eq!(read, Ok(Some(InstanceId(7))));
        assert!(queried.is_err(), "{queried:?}");
    }

    #[tokio::test]
    async fn test_serial_db_new_gateway_resolves_known_names() {
        run_against_db(|pool| async move {
            {
                let mut conn = pool
                    .get()
                    .await
                    .expect("getting a connection failed");
                db_fixtures::insert_chain(&mut conn, "ethereum").await;
                db_fixtures::insert_protocol_system(&mut conn, "vm:curve".to_string()).await;
            }

            let gateway = PostgresGatewayNew::new(pool, NaiveDateTime::default())
                .await
                .expect("creating the gateway failed");

            assert!(gateway
                .get_chain_id(&Chain::Ethereum)
                .is_ok());
            assert!(matches!(gateway.get_chain_id(&Chain::Base), Err(StorageError::NotFound(..))));
            assert!(gateway
                .get_protocol_system_id("vm:curve")
                .is_ok());
            assert!(matches!(
                gateway.get_protocol_system_id("unknown"),
                Err(StorageError::NotFound(..))
            ));
        })
        .await;
    }
}
