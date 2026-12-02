use diesel::prelude::*;
use diesel_async::{AsyncPgConnection, RunQueryDsl};
use tycho_common::{
    models::{Chain, ExtractionState},
    storage::StorageError,
};

use crate::postgres::{
    instance::{
        gateway::PostgresGatewayNew, orm::ExtractionState as StoredState,
        schema::tycho::extraction_state, InstanceId,
    },
    storage_error_from_diesel,
};

impl PostgresGatewayNew {
    /// Returns the cursor, the last committed block hash and the attributes of `instance`.
    ///
    /// The row has no name and no chain. `name` and `chain` come from the caller and go into the
    /// result as given.
    ///
    /// `NotFound` when `instance` has no saved state.
    #[cfg_attr(
        not(test),
        expect(dead_code, reason = "the cached gateway calls it in a later commit")
    )]
    pub async fn get_state(
        &self,
        instance: InstanceId,
        name: &str,
        chain: &Chain,
        conn: &mut AsyncPgConnection,
    ) -> Result<ExtractionState, StorageError> {
        let row = extraction_state::table
            .filter(extraction_state::instance_id.eq(instance))
            .select(StoredState::as_select())
            .get_result(conn)
            .await
            .map_err(|err| storage_error_from_diesel(err, "ExtractionState", name, None))?;
        Ok(ExtractionState::new(
            name.to_owned(),
            *chain,
            row.attributes,
            &row.cursor.unwrap_or_default(),
            row.block_hash,
        ))
    }
}
