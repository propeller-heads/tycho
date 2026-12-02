use diesel_async::AsyncPgConnection;
use tycho_common::{
    models::blockchain::Block,
    storage::{BlockIdentifier, StorageError},
};

use crate::postgres::{
    convert_int, instance::gateway::PostgresGatewayNew, orm, storage_error_from_diesel,
};

impl PostgresGatewayNew {
    /// Returns the block with this identifier from the shared block table.
    ///
    /// `NotFound` when no block matches.
    #[cfg_attr(
        not(test),
        expect(dead_code, reason = "the cached gateway calls it in a later commit")
    )]
    pub async fn get_block(
        &self,
        id: &BlockIdentifier,
        conn: &mut AsyncPgConnection,
    ) -> Result<Block, StorageError> {
        let mut orm_block = orm::Block::by_id(id, conn)
            .await
            .map_err(|err| storage_error_from_diesel(err, "Block", &id.to_string(), None))?;
        let chain = self
            .chain_id_cache
            .try_get_value(&orm_block.chain_id)?;
        Ok(Block::new(
            convert_int(orm_block.number, "block number")?,
            chain,
            std::mem::take(&mut orm_block.hash),
            std::mem::take(&mut orm_block.parent_hash),
            orm_block.ts,
        ))
    }
}

#[cfg(test)]
mod tests {
    use diesel_async::AsyncPgConnection;
    use tycho_common::{
        models::{blockchain::Block, Chain},
        storage::{BlockIdentifier, StorageError},
        Bytes,
    };

    use crate::postgres::{
        db_fixtures::{self, yesterday_half_past_midnight, yesterday_midnight},
        instance::gateway::PostgresGatewayNew,
        testing::instance_test_connection,
    };

    const HASH_1: &str = "0x88e96d4537bea4d9c05d12549907b32561d3bf31f45aae734cdc119f13406cb6";
    const HASH_2: &str = "0xb495a1d7e6663152ae92708da4843337b958146015a2802f4193a410044698c9";
    const PARENT_1: &str = "0xd4e56740f876aef8c010b86a40d5f56745a118d0906a34e69aec8c0db1cb8fa3";

    /// Ethereum with blocks 1 and 2.
    async fn setup(conn: &mut AsyncPgConnection) -> PostgresGatewayNew {
        let chain_id = db_fixtures::insert_chain(conn, "ethereum").await;
        db_fixtures::insert_blocks(conn, chain_id).await;
        PostgresGatewayNew::from_connection(conn).await
    }

    fn block_1() -> Block {
        Block::new(
            1,
            Chain::Ethereum,
            Bytes::from(HASH_1),
            Bytes::from(PARENT_1),
            yesterday_midnight(),
        )
    }

    fn block_2() -> Block {
        Block::new(
            2,
            Chain::Ethereum,
            Bytes::from(HASH_2),
            Bytes::from(HASH_1),
            yesterday_half_past_midnight(),
        )
    }

    #[tokio::test]
    async fn test_get_block_by_number() {
        let mut conn = instance_test_connection().await;
        let gateway = setup(&mut conn).await;

        let block = gateway
            .get_block(&BlockIdentifier::Number((Chain::Ethereum, 1)), &mut conn)
            .await
            .unwrap();

        assert_eq!(block, block_1());
    }

    #[tokio::test]
    async fn test_get_block_by_hash() {
        let mut conn = instance_test_connection().await;
        let gateway = setup(&mut conn).await;

        let block = gateway
            .get_block(&BlockIdentifier::Hash(Bytes::from(HASH_2)), &mut conn)
            .await
            .unwrap();

        assert_eq!(block, block_2());
    }

    #[tokio::test]
    async fn test_get_block_latest() {
        let mut conn = instance_test_connection().await;
        let gateway = setup(&mut conn).await;

        let block = gateway
            .get_block(&BlockIdentifier::Latest(Chain::Ethereum), &mut conn)
            .await
            .unwrap();

        assert_eq!(block, block_2());
    }

    #[tokio::test]
    async fn test_get_block_of_unknown_hash_is_not_found() {
        let mut conn = instance_test_connection().await;
        let gateway = setup(&mut conn).await;

        let result = gateway
            .get_block(&BlockIdentifier::Hash(Bytes::from("0xdead")), &mut conn)
            .await;

        assert!(matches!(result, Err(StorageError::NotFound(..))), "{result:?}");
    }
}
