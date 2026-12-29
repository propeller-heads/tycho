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

#[cfg(test)]
mod tests {
    use chrono::NaiveDateTime;
    use tycho_common::models::protocol::ComponentPause;

    use super::*;
    use crate::postgres::{db_fixtures, testing::instance_test_connection};

    const SYSTEM: &str = "ambient";
    const OTHER_SYSTEM: &str = "zigzag";

    /// Ethereum and Starknet, with the protocol systems `SYSTEM` and `OTHER_SYSTEM`.
    async fn setup(conn: &mut AsyncPgConnection) -> PostgresGatewayNew {
        for chain in ["ethereum", "starknet"] {
            db_fixtures::insert_chain(conn, chain).await;
        }
        for system in [SYSTEM, OTHER_SYSTEM] {
            db_fixtures::insert_protocol_system(conn, system.to_owned()).await;
        }
        PostgresGatewayNew::from_connection(conn).await
    }

    /// Inserts an open pause of `SYSTEM` without going through `pause_components`.
    async fn insert_open_pause(
        gw: &PostgresGatewayNew,
        conn: &mut AsyncPgConnection,
        chain: &Chain,
        component_id: &str,
    ) {
        let row = orm::NewComponentPause {
            chain_id: gw
                .get_chain_id(chain)
                .expect("chain is set up"),
            protocol_system_id: gw
                .get_protocol_system_id(SYSTEM)
                .expect("protocol system is set up"),
            component_id,
            reason: None,
            actor: None,
            evidence_url: None,
        };
        diesel::insert_into(cp::table)
            .values(&row)
            .execute(conn)
            .await
            .expect("failed to insert an open pause");
    }

    fn pause(component_id: &str, reason: &str) -> PauseRecord {
        PauseRecord {
            component_id: component_id.to_owned(),
            reason: Some(reason.to_owned()),
            actor: Some("watcher".to_owned()),
            evidence_url: Some("https://example.com/evidence".to_owned()),
        }
    }

    fn unpause() -> UnpauseRecord {
        UnpauseRecord {
            reason: Some("pool is healthy".to_owned()),
            actor: Some("operator".to_owned()),
        }
    }

    /// The `unpaused_at` of every row stored for a component, open or closed, oldest first.
    async fn stored_rows(conn: &mut AsyncPgConnection, id: &str) -> Vec<Option<NaiveDateTime>> {
        cp::table
            .filter(cp::component_id.eq(id))
            .order_by(cp::id)
            .select(cp::unpaused_at)
            .load(conn)
            .await
            .expect("failed to read component_pause rows")
    }

    fn paused_ids(pauses: &[ComponentPause]) -> Vec<&str> {
        pauses
            .iter()
            .map(|p| p.record.component_id.as_str())
            .collect()
    }

    #[tokio::test]
    async fn test_pause_components_twice() {
        let mut conn = instance_test_connection().await;
        let gw = setup(&mut conn).await;

        let mut first = gw
            .pause_components(
                &Chain::Ethereum,
                SYSTEM,
                &[pause("pool_a", "first"), pause("pool_b", "first")],
                &mut conn,
            )
            .await
            .expect("first pause failed");
        let second = gw
            .pause_components(
                &Chain::Ethereum,
                SYSTEM,
                &[pause("pool_a", "second"), pause("pool_c", "second")],
                &mut conn,
            )
            .await
            .expect("second pause failed");

        first.sort();
        assert_eq!(first, ["pool_a", "pool_b"]);
        assert_eq!(second, ["pool_c"]);
        let paused = gw
            .get_component_pauses(&Chain::Ethereum, &mut conn)
            .await
            .expect("reading pauses failed");
        assert_eq!(paused_ids(&paused), ["pool_a", "pool_b", "pool_c"]);
        assert_eq!(paused[0].protocol_system, SYSTEM);
        assert_eq!(paused[0].record, pause("pool_a", "first"));
        assert_eq!(stored_rows(&mut conn, "pool_a").await, [None]);
    }

    #[tokio::test]
    async fn test_pause_components_duplicate_ids() {
        let mut conn = instance_test_connection().await;
        let gw = setup(&mut conn).await;

        let paused = gw
            .pause_components(
                &Chain::Ethereum,
                SYSTEM,
                &[pause("pool_a", "first"), pause("pool_a", "second")],
                &mut conn,
            )
            .await
            .expect("pause failed");

        assert_eq!(paused, ["pool_a"]);
        assert_eq!(stored_rows(&mut conn, "pool_a").await, [None]);
        let pauses = gw
            .get_component_pauses(&Chain::Ethereum, &mut conn)
            .await
            .expect("reading pauses failed");
        assert_eq!(pauses[0].record, pause("pool_a", "first"));
    }

    #[tokio::test]
    async fn test_pause_components_over_parameter_limit() {
        let mut conn = instance_test_connection().await;
        let gw = setup(&mut conn).await;
        // More pauses than one statement can bind, so only a batched insert succeeds.
        let count = usize::from(u16::MAX) / orm::NewComponentPause::FIELD_COUNT + 1;
        let pauses: Vec<_> = (0..count)
            .map(|i| pause(&format!("pool_{i}"), "r"))
            .collect();

        let paused = gw
            .pause_components(&Chain::Ethereum, SYSTEM, &pauses, &mut conn)
            .await
            .expect("pause failed");

        assert_eq!(paused.len(), count);
    }

    #[tokio::test]
    async fn test_pause_components_later_batch_fails() {
        let mut conn = instance_test_connection().await;
        let gw = setup(&mut conn).await;
        // The first batch is valid; the second holds one id too long for its column.
        let mut pauses: Vec<_> = (0..orm::NewComponentPause::MAX_BATCH_SIZE)
            .map(|i| pause(&format!("pool_{i}"), "r"))
            .collect();
        pauses.push(pause(&"x".repeat(256), "r"));

        let res = gw
            .pause_components(&Chain::Ethereum, SYSTEM, &pauses, &mut conn)
            .await;

        assert!(res.is_err(), "got {res:?}");
        let paused = gw
            .get_component_pauses(&Chain::Ethereum, &mut conn)
            .await
            .expect("reading pauses failed");
        assert!(paused.is_empty());
    }

    #[tokio::test]
    async fn test_pause_components_other_system() {
        let mut conn = instance_test_connection().await;
        let gw = setup(&mut conn).await;
        gw.pause_components(&Chain::Ethereum, SYSTEM, &[pause("pool_a", "r")], &mut conn)
            .await
            .expect("first pause failed");

        let second = gw
            .pause_components(&Chain::Ethereum, OTHER_SYSTEM, &[pause("pool_a", "r")], &mut conn)
            .await
            .expect("second pause failed");

        assert!(second.is_empty());
        assert_eq!(stored_rows(&mut conn, "pool_a").await, [None]);
    }

    #[tokio::test]
    async fn test_pause_components_other_chain() {
        let mut conn = instance_test_connection().await;
        let gw = setup(&mut conn).await;
        gw.pause_components(&Chain::Starknet, SYSTEM, &[pause("pool_a", "r")], &mut conn)
            .await
            .expect("pause failed");

        let paused = gw
            .get_component_pauses(&Chain::Ethereum, &mut conn)
            .await
            .expect("reading pauses failed");

        assert!(paused.is_empty());
    }

    #[tokio::test]
    async fn test_pause_components_system_added_after_startup() {
        let mut conn = instance_test_connection().await;
        let gw = setup(&mut conn).await;
        db_fixtures::insert_protocol_system(&mut conn, "new_system".to_owned()).await;

        let paused = gw
            .pause_components(&Chain::Ethereum, "new_system", &[pause("pool_a", "r")], &mut conn)
            .await
            .expect("pause failed");

        assert_eq!(paused, ["pool_a"]);
    }

    #[tokio::test]
    async fn test_pause_components_empty() {
        let mut conn = instance_test_connection().await;
        let gw = setup(&mut conn).await;

        let paused = gw
            .pause_components(&Chain::Ethereum, SYSTEM, &[], &mut conn)
            .await
            .expect("pause failed");

        assert!(paused.is_empty());
    }

    #[tokio::test]
    async fn test_pause_components_unknown_system() {
        let mut conn = instance_test_connection().await;
        let gw = setup(&mut conn).await;

        let res = gw
            .pause_components(&Chain::Ethereum, "unknown", &[pause("pool_a", "r")], &mut conn)
            .await;

        assert!(matches!(res, Err(StorageError::NotFound(..))), "got {res:?}");
    }

    #[tokio::test]
    async fn test_pause_after_unpause() {
        let mut conn = instance_test_connection().await;
        let gw = setup(&mut conn).await;
        let pauses = [pause("pool_a", "r")];
        gw.pause_components(&Chain::Ethereum, SYSTEM, &pauses, &mut conn)
            .await
            .expect("pause failed");
        gw.unpause_components(&Chain::Ethereum, SYSTEM, &["pool_a"], &unpause(), &mut conn)
            .await
            .expect("unpause failed");

        let repaused = gw
            .pause_components(&Chain::Ethereum, SYSTEM, &pauses, &mut conn)
            .await
            .expect("second pause failed");

        assert_eq!(repaused, ["pool_a"]);
        let rows = stored_rows(&mut conn, "pool_a").await;
        assert_eq!(rows.len(), 2);
        assert!(rows[0].is_some());
        assert!(rows[1].is_none());
    }

    #[tokio::test]
    async fn test_unpause_components_other_chain() {
        let mut conn = instance_test_connection().await;
        let gw = setup(&mut conn).await;
        for chain in [Chain::Ethereum, Chain::Starknet] {
            insert_open_pause(&gw, &mut conn, &chain, "pool_a").await;
        }

        gw.unpause_components(&Chain::Ethereum, SYSTEM, &["pool_a"], &unpause(), &mut conn)
            .await
            .expect("unpause failed");

        let paused = gw
            .get_component_pauses(&Chain::Starknet, &mut conn)
            .await
            .expect("reading pauses failed");
        assert_eq!(paused_ids(&paused), ["pool_a"]);
    }

    #[tokio::test]
    async fn test_unpause_components_other_system() {
        let mut conn = instance_test_connection().await;
        let gw = setup(&mut conn).await;
        insert_open_pause(&gw, &mut conn, &Chain::Ethereum, "pool_a").await;

        let unpaused = gw
            .unpause_components(&Chain::Ethereum, OTHER_SYSTEM, &["pool_a"], &unpause(), &mut conn)
            .await
            .expect("unpause failed");

        assert!(unpaused.is_empty());
        assert_eq!(stored_rows(&mut conn, "pool_a").await, [None]);
    }

    #[tokio::test]
    async fn test_unpause_components_unknown_system() {
        let mut conn = instance_test_connection().await;
        let gw = setup(&mut conn).await;

        let res = gw
            .unpause_components(&Chain::Ethereum, "unknown", &["pool_a"], &unpause(), &mut conn)
            .await;

        assert!(matches!(res, Err(StorageError::NotFound(..))), "got {res:?}");
    }

    #[tokio::test]
    async fn test_unpause_components_twice() {
        let mut conn = instance_test_connection().await;
        let gw = setup(&mut conn).await;
        for component_id in ["pool_a", "pool_b"] {
            insert_open_pause(&gw, &mut conn, &Chain::Ethereum, component_id).await;
        }

        let first = gw
            .unpause_components(
                &Chain::Ethereum,
                SYSTEM,
                &["pool_a", "never_paused"],
                &unpause(),
                &mut conn,
            )
            .await
            .expect("first unpause failed");
        let second = gw
            .unpause_components(&Chain::Ethereum, SYSTEM, &["pool_a"], &unpause(), &mut conn)
            .await
            .expect("second unpause failed");

        assert_eq!(first, ["pool_a"]);
        assert!(second.is_empty());
        let paused = gw
            .get_component_pauses(&Chain::Ethereum, &mut conn)
            .await
            .expect("reading pauses failed");
        assert_eq!(paused_ids(&paused), ["pool_b"]);
        let rows = stored_rows(&mut conn, "pool_a").await;
        assert_eq!(rows.len(), 1);
        assert!(rows[0].is_some(), "the unpaused row is kept as history");
    }

    #[tokio::test]
    async fn test_unpause_components_audit() {
        let mut conn = instance_test_connection().await;
        let gw = setup(&mut conn).await;
        insert_open_pause(&gw, &mut conn, &Chain::Ethereum, "pool_a").await;

        gw.unpause_components(&Chain::Ethereum, SYSTEM, &["pool_a"], &unpause(), &mut conn)
            .await
            .expect("unpause failed");

        let audit: (Option<String>, Option<String>) = cp::table
            .filter(cp::component_id.eq("pool_a"))
            .select((cp::unpause_reason, cp::unpause_actor))
            .first(&mut conn)
            .await
            .expect("failed to read the closed pause");
        let expected = unpause();
        assert_eq!(audit, (expected.reason, expected.actor));
    }

    #[tokio::test]
    async fn test_unpause_components_empty() {
        let mut conn = instance_test_connection().await;
        let gw = setup(&mut conn).await;
        insert_open_pause(&gw, &mut conn, &Chain::Ethereum, "pool_a").await;

        let unpaused = gw
            .unpause_components(&Chain::Ethereum, SYSTEM, &[], &unpause(), &mut conn)
            .await
            .expect("unpause failed");

        assert!(unpaused.is_empty());
        assert_eq!(stored_rows(&mut conn, "pool_a").await, [None]);
    }
}
