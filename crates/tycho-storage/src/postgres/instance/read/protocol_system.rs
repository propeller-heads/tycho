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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::postgres::{db_fixtures, testing::instance_test_connection};

    /// "vm:curve", "uniswap_v4" and "sushiswap" on ethereum, each pointing to an instance, and
    /// "vm:old", which has an instance but no pointer.
    async fn setup(conn: &mut AsyncPgConnection) -> PostgresGatewayNew {
        db_fixtures::insert_chain(conn, "ethereum").await;
        for name in ["vm:curve", "uniswap_v4", "sushiswap", "vm:old"] {
            let system_id = db_fixtures::insert_protocol_system(conn, name.to_string()).await;
            let instance = db_fixtures::insert_instance(conn, system_id, "0.0.1").await;
            if name != "vm:old" {
                db_fixtures::set_active_instance(conn, system_id, Some(instance)).await;
            }
        }
        PostgresGatewayNew::from_connection(conn).await
    }

    #[tokio::test]
    async fn test_get_protocol_systems_leaves_out_inactive_protocol() {
        let mut conn = instance_test_connection().await;
        let gateway = setup(&mut conn).await;

        let page = gateway
            .get_protocol_systems(&Chain::Ethereum, None, &mut conn)
            .await
            .unwrap();

        assert_eq!(page.entity, ["sushiswap", "uniswap_v4", "vm:curve"]);
        assert_eq!(page.total, Some(3));
    }

    #[tokio::test]
    async fn test_get_protocol_systems_pages_with_the_full_total() {
        let mut conn = instance_test_connection().await;
        let gateway = setup(&mut conn).await;

        let first = gateway
            .get_protocol_systems(&Chain::Ethereum, Some(&PaginationParams::new(0, 2)), &mut conn)
            .await
            .unwrap();
        let second = gateway
            .get_protocol_systems(&Chain::Ethereum, Some(&PaginationParams::new(1, 2)), &mut conn)
            .await
            .unwrap();

        assert_eq!(first.entity, ["sushiswap", "uniswap_v4"]);
        assert_eq!(second.entity, ["vm:curve"]);
        assert_eq!(first.total, Some(3));
        assert_eq!(second.total, Some(3));
    }

    #[tokio::test]
    async fn test_get_protocol_systems_of_unknown_chain_is_not_found() {
        let mut conn = instance_test_connection().await;
        let gateway = setup(&mut conn).await;

        let result = gateway
            .get_protocol_systems(&Chain::Base, None, &mut conn)
            .await;

        assert!(matches!(result, Err(StorageError::NotFound(..))), "{result:?}");
    }
}
