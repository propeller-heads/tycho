use diesel_async::AsyncPgConnection;
use tycho_common::{
    models::{Chain, PaginationParams},
    storage::{StorageError, WithTotal},
};

use crate::postgres::{
    count_to_i64,
    instance::{active::active_protocols, gateway::PostgresGatewayNew},
    page_window,
};

impl PostgresGatewayNew {
    /// Returns the names of the protocol systems with an active instance, sorted, and the number
    /// of such protocol systems on all pages.
    ///
    /// - `pagination_params`: the page to return. Without it, all names are returned.
    ///
    /// A protocol system without an active instance is left out. `NotFound` for an unknown chain.
    pub async fn get_protocol_systems(
        &self,
        chain: &Chain,
        pagination_params: Option<&PaginationParams>,
        conn: &mut AsyncPgConnection,
    ) -> Result<WithTotal<Vec<String>>, StorageError> {
        self.get_chain_id(chain)?;
        let mut names: Vec<String> = active_protocols(conn)
            .await?
            .into_iter()
            .map(|(name, _)| name)
            .collect();
        names.sort_unstable();

        let total = count_to_i64(names.len());
        let entity = match pagination_params {
            Some(params) => {
                let (offset, limit) = page_window(params)?;
                names
                    .into_iter()
                    .skip(offset)
                    .take(limit)
                    .collect()
            }
            None => names,
        };
        Ok(WithTotal { total: Some(total), entity })
    }
}
