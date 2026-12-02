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
