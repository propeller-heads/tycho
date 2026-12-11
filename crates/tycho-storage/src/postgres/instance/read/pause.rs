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

#[cfg(test)]
mod tests {
    use chrono::NaiveDateTime;

    use super::*;
    use crate::postgres::{db_fixtures, testing::instance_test_connection};

    fn at(secs: i64) -> NaiveDateTime {
        chrono::DateTime::from_timestamp(secs, 0)
            .unwrap()
            .naive_utc()
    }

    async fn insert_pause(
        conn: &mut AsyncPgConnection,
        chain_id: i64,
        system_id: i64,
        component_id: &str,
        paused_at: NaiveDateTime,
        unpaused_at: Option<NaiveDateTime>,
    ) {
        diesel::insert_into(cp::table)
            .values((
                cp::chain_id.eq(chain_id),
                cp::protocol_system_id.eq(system_id),
                cp::component_id.eq(component_id),
                cp::reason.eq(format!("reason of {component_id}")),
                cp::actor.eq("operator"),
                cp::paused_at.eq(paused_at),
                cp::unpaused_at.eq(unpaused_at),
            ))
            .execute(conn)
            .await
            .unwrap();
    }

    /// Open pauses on ethereum: "zigzag" "pool_b", "ambient" "pool_z" and "ambient" "pool_a".
    /// Left out: a closed pause on ethereum and an open pause on base.
    async fn setup(conn: &mut AsyncPgConnection) -> PostgresGatewayNew {
        let ethereum = db_fixtures::insert_chain(conn, "ethereum").await;
        let base = db_fixtures::insert_chain(conn, "base").await;
        let ambient = db_fixtures::insert_protocol_system(conn, "ambient".to_string()).await;
        let zigzag = db_fixtures::insert_protocol_system(conn, "zigzag".to_string()).await;

        insert_pause(conn, ethereum, zigzag, "pool_b", at(1_000), None).await;
        insert_pause(conn, ethereum, ambient, "pool_z", at(2_000), None).await;
        insert_pause(conn, ethereum, ambient, "pool_a", at(3_000), None).await;
        insert_pause(conn, ethereum, ambient, "pool_closed", at(4_000), Some(at(5_000))).await;
        insert_pause(conn, base, ambient, "pool_base", at(6_000), None).await;
        PostgresGatewayNew::from_connection(conn).await
    }

    fn pause(system: &str, component_id: &str, paused_at: NaiveDateTime) -> ComponentPause {
        ComponentPause {
            protocol_system: system.to_string(),
            record: PauseRecord {
                component_id: component_id.to_string(),
                reason: Some(format!("reason of {component_id}")),
                actor: Some("operator".to_string()),
                evidence_url: None,
            },
            paused_at,
        }
    }

    #[tokio::test]
    async fn test_get_component_pauses_returns_open_pauses_in_order() {
        let mut conn = instance_test_connection().await;
        let gateway = setup(&mut conn).await;

        let pauses = gateway
            .get_component_pauses(&Chain::Ethereum, &mut conn)
            .await
            .unwrap();

        assert_eq!(
            pauses,
            [
                pause("ambient", "pool_a", at(3_000)),
                pause("ambient", "pool_z", at(2_000)),
                pause("zigzag", "pool_b", at(1_000)),
            ]
        );
    }

    #[tokio::test]
    async fn test_get_component_pauses_returns_only_the_pauses_of_the_chain() {
        let mut conn = instance_test_connection().await;
        let gateway = setup(&mut conn).await;

        let pauses = gateway
            .get_component_pauses(&Chain::Base, &mut conn)
            .await
            .unwrap();

        assert_eq!(pauses, [pause("ambient", "pool_base", at(6_000))]);
    }
}
