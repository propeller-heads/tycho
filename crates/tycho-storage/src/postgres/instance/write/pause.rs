use diesel::prelude::*;
use diesel_async::{
    scoped_futures::ScopedFutureExt, AsyncConnection, AsyncPgConnection, RunQueryDsl,
};
use tycho_common::{
    models::{
        protocol::{PauseRecord, UnpauseRecord},
        Chain, ComponentId,
    },
    storage::StorageError,
};

use crate::postgres::{
    instance::gateway::PostgresGatewayNew,
    orm,
    schema::{component_pause as cp, protocol_system as ps},
    storage_error_from_diesel, PostgresError,
};

impl PostgresGatewayNew {
    /// Inserts one open pause row per record into the shared `component_pause` table, skipping
    /// components that already have one. Inserts every row or none.
    ///
    /// Returns the component ids of the inserted rows. `NotFound` for an unknown chain or
    /// protocol system.
    pub async fn pause_components(
        &self,
        chain: &Chain,
        system: &str,
        pauses: &[PauseRecord],
        conn: &mut AsyncPgConnection,
    ) -> Result<Vec<ComponentId>, StorageError> {
        let chain_id = self.get_chain_id(chain)?;
        let system_id = self
            .load_protocol_system_id(system, conn)
            .await?;
        if pauses.is_empty() {
            return Ok(Vec::new());
        }
        let rows: Vec<_> = pauses
            .iter()
            .map(|pause| orm::NewComponentPause {
                chain_id,
                protocol_system_id: system_id,
                component_id: &pause.component_id,
                reason: pause.reason.as_deref(),
                actor: pause.actor.as_deref(),
                evidence_url: pause.evidence_url.as_deref(),
            })
            .collect();

        // One transaction across all batches, so a failed batch leaves no component paused.
        conn.transaction(|conn| {
            async move {
                let mut paused = Vec::with_capacity(rows.len());
                for chunk in rows.chunks(orm::NewComponentPause::MAX_BATCH_SIZE) {
                    let mut chunk_paused: Vec<ComponentId> = diesel::insert_into(cp::table)
                        .values(chunk)
                        .on_conflict((cp::chain_id, cp::component_id))
                        .filter_target(cp::unpaused_at.is_null())
                        .do_nothing()
                        .returning(cp::component_id)
                        .get_results(conn)
                        .await
                        .map_err(|err| {
                            storage_error_from_diesel(err, "ComponentPause", system, None)
                        })?;
                    paused.append(&mut chunk_paused);
                }
                Ok::<_, PostgresError>(paused)
            }
            .scope_boxed()
        })
        .await
        .map_err(StorageError::from)
    }

    /// Closes the open pause rows of the given components that were recorded under `system`.
    ///
    /// Returns the component ids of the closed rows. `NotFound` for an unknown chain or protocol
    /// system.
    pub async fn unpause_components(
        &self,
        chain: &Chain,
        system: &str,
        component_ids: &[&str],
        unpause: &UnpauseRecord,
        conn: &mut AsyncPgConnection,
    ) -> Result<Vec<ComponentId>, StorageError> {
        let chain_id = self.get_chain_id(chain)?;
        let system_id = self
            .load_protocol_system_id(system, conn)
            .await?;
        if component_ids.is_empty() {
            return Ok(Vec::new());
        }
        diesel::update(cp::table)
            .filter(cp::chain_id.eq(chain_id))
            .filter(cp::protocol_system_id.eq(system_id))
            .filter(cp::component_id.eq_any(component_ids))
            .filter(cp::unpaused_at.is_null())
            .set((
                cp::unpaused_at.eq(diesel::dsl::now),
                cp::unpause_reason.eq(unpause.reason.as_deref()),
                cp::unpause_actor.eq(unpause.actor.as_deref()),
            ))
            .returning(cp::component_id)
            .get_results(conn)
            .await
            .map_err(|err| {
                storage_error_from_diesel(err, "ComponentPause", &chain.to_string(), None).into()
            })
    }

    /// Resolves a protocol system id from the cache, or from the table if another process added
    /// the system after the cache was loaded.
    async fn load_protocol_system_id(
        &self,
        system: &str,
        conn: &mut AsyncPgConnection,
    ) -> Result<i64, StorageError> {
        if let Ok(id) = self.get_protocol_system_id(system) {
            return Ok(id);
        }
        ps::table
            .filter(ps::name.eq(system))
            .select(ps::id)
            .first(conn)
            .await
            .map_err(|err| storage_error_from_diesel(err, "ProtocolSystem", system, None).into())
    }
}
