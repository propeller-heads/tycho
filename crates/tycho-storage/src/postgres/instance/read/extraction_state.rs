use std::collections::HashMap;

use chrono::NaiveDateTime;
use diesel::prelude::*;
use diesel_async::{AsyncPgConnection, RunQueryDsl};
use tycho_common::{
    models::{Chain, ExtractionState},
    storage::StorageError,
};

use crate::postgres::{
    cache::CommittedBlock,
    instance::{
        gateway::PostgresGatewayNew, orm::ExtractionState as StoredState,
        schema::tycho::extraction_state, InstanceId,
    },
    schema::protocol_system,
    storage_error_from_diesel,
};

impl PostgresGatewayNew {
    /// Returns the cursor, the last committed block hash and the attributes of `instance`.
    ///
    /// The row has no name and no chain. `name` and `chain` come from the caller and go into the
    /// result as given.
    ///
    /// `NotFound` when `instance` has no saved state.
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

    /// Returns the number and timestamp of the block the active instance of each protocol system
    /// last saved its state at, keyed by the protocol system's name.
    ///
    /// The writer saves a state in the same transaction as the block data it covers, so this is
    /// the newest block whose data is in the database for that protocol's extractor.
    ///
    /// A protocol system without an active instance is absent, and so is one whose active instance
    /// has no saved state yet. This read ignores the states of inactive instances. The instance
    /// tables have no chain: `chain` is only checked, `NotFound` when the database does not know
    /// it. `Unexpected` for a negative block number.
    pub async fn get_committed_blocks(
        &self,
        chain: &Chain,
        conn: &mut AsyncPgConnection,
    ) -> Result<HashMap<String, CommittedBlock>, StorageError> {
        self.get_chain_id(chain)?;
        let rows: Vec<(String, i64, NaiveDateTime)> = protocol_system::table
            .inner_join(
                extraction_state::table.on(extraction_state::instance_id
                    .nullable()
                    .eq(protocol_system::active_instance_id)),
            )
            .select((
                protocol_system::name,
                extraction_state::block_number,
                extraction_state::block_ts,
            ))
            .load(conn)
            .await
            .map_err(|err| {
                storage_error_from_diesel(err, "ExtractionState", &chain.to_string(), None)
            })?;
        let mut blocks = HashMap::with_capacity(rows.len());
        for (name, number, ts) in rows {
            let number = u64::try_from(number).map_err(|_negative| {
                StorageError::Unexpected(format!(
                    "Extraction state of {name} has negative block number {number}"
                ))
            })?;
            blocks.insert(name, CommittedBlock { number, ts });
        }
        Ok(blocks)
    }
}

#[cfg(test)]
mod tests {
    use diesel_async::AsyncPgConnection;
    use tycho_common::{
        models::{blockchain::Block, Chain},
        Bytes,
    };

    use super::*;
    use crate::postgres::{
        db_fixtures::{self, yesterday_one_am},
        instance::origins::BatchOrigins,
        testing::instance_test_connection,
    };

    struct Setup {
        conn: AsyncPgConnection,
        gateway: PostgresGatewayNew,
        instance: InstanceId,
        block: Block,
    }

    /// An instance of `vm:curve` and a stored block, on ethereum.
    async fn setup() -> Setup {
        let mut conn = instance_test_connection().await;
        let chain_id = db_fixtures::insert_chain(&mut conn, "ethereum").await;
        db_fixtures::insert_blocks(&mut conn, chain_id).await;
        let system = db_fixtures::insert_protocol_system(&mut conn, "vm:curve".to_string()).await;
        let instance = db_fixtures::insert_instance(&mut conn, system, "0.0.2").await;
        let gateway = PostgresGatewayNew::from_connection(&mut conn).await;
        let block = Block::new(
            1,
            Chain::Ethereum,
            Bytes::from(vec![1; 32]),
            Bytes::from(vec![0; 32]),
            yesterday_one_am(),
        );
        gateway
            .upsert_block(std::slice::from_ref(&block), &mut conn)
            .await
            .expect("storing the block failed");
        Setup { conn, gateway, instance, block }
    }

    fn state(block: &Block, cursor: &str) -> ExtractionState {
        ExtractionState::new(
            "vm:curve".to_string(),
            Chain::Ethereum,
            Some(serde_json::json!({"key": cursor})),
            cursor.as_bytes(),
            block.hash.clone(),
        )
    }

    #[tokio::test]
    async fn test_get_state_reads_saved_state() {
        let mut setup = setup().await;
        let saved = state(&setup.block, "c1");
        setup
            .gateway
            .save_state(setup.instance, &BatchOrigins::default(), &saved, &mut setup.conn)
            .await
            .expect("saving the state failed");

        let read = setup
            .gateway
            .get_state(setup.instance, "vm:curve", &Chain::Ethereum, &mut setup.conn)
            .await
            .unwrap();

        assert_eq!(read, saved);
    }

    #[tokio::test]
    async fn test_get_state_does_not_read_other_instance() {
        let mut setup = setup().await;
        let system =
            db_fixtures::insert_protocol_system(&mut setup.conn, "uniswap_v4".to_string()).await;
        let other = db_fixtures::insert_instance(&mut setup.conn, system, "3").await;
        setup
            .gateway
            .save_state(
                other,
                &BatchOrigins::default(),
                &state(&setup.block, "other"),
                &mut setup.conn,
            )
            .await
            .expect("saving the state failed");
        let saved = state(&setup.block, "c1");
        setup
            .gateway
            .save_state(setup.instance, &BatchOrigins::default(), &saved, &mut setup.conn)
            .await
            .expect("saving the state failed");

        let read = setup
            .gateway
            .get_state(setup.instance, "vm:curve", &Chain::Ethereum, &mut setup.conn)
            .await
            .unwrap();

        assert_eq!(read, saved);
    }

    #[tokio::test]
    async fn test_get_state_without_row_is_not_found() {
        let mut setup = setup().await;

        let result = setup
            .gateway
            .get_state(setup.instance, "vm:curve", &Chain::Ethereum, &mut setup.conn)
            .await;

        assert!(matches!(result, Err(StorageError::NotFound(..))), "{result:?}");
    }
}
