use diesel::prelude::*;
use diesel_async::{AsyncPgConnection, RunQueryDsl};
use tycho_common::{
    models::{
        protocol::{ComponentPause, PauseRecord},
        Chain,
    },
    storage::StorageError,
};

use crate::postgres::{
    instance::gateway::PostgresGatewayNew,
    orm,
    schema::{component_pause as cp, protocol_system as ps},
    storage_error_from_diesel,
};

impl PostgresGatewayNew {
    /// Loads the open pause rows of a chain, ordered by protocol system and component id.
    ///
    /// The `component_pause` table is shared by all protocol instances.
    pub async fn get_component_pauses(
        &self,
        chain: &Chain,
        conn: &mut AsyncPgConnection,
    ) -> Result<Vec<ComponentPause>, StorageError> {
        let chain_id = self.get_chain_id(chain)?;
        let rows: Vec<orm::OpenComponentPause> = cp::table
            .inner_join(ps::table)
            .filter(cp::chain_id.eq(chain_id))
            .filter(cp::unpaused_at.is_null())
            .order_by((ps::name, cp::component_id))
            .select((
                ps::name,
                cp::component_id,
                cp::reason,
                cp::actor,
                cp::evidence_url,
                cp::paused_at,
            ))
            .load(conn)
            .await
            .map_err(|err| {
                storage_error_from_diesel(err, "ComponentPause", &chain.to_string(), None)
            })?;

        Ok(rows
            .into_iter()
            .map(|row| ComponentPause {
                protocol_system: row.protocol_system,
                record: PauseRecord {
                    component_id: row.component_id,
                    reason: row.reason,
                    actor: row.actor,
                    evidence_url: row.evidence_url,
                },
                paused_at: row.paused_at,
            })
            .collect())
    }
}
