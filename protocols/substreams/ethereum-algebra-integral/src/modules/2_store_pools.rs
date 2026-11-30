use substreams::store::{StoreNew, StoreSetIfNotExists, StoreSetIfNotExistsProto};
use tycho_substreams::models::BlockEntityChanges;

use crate::pb::algebra::integral::v1::Pool;

/// The key of a pool in every store keyed by pool: its address in lowercase hex, without `0x`.
pub(crate) fn pool_key(pool: &[u8]) -> String {
    hex::encode(pool)
}

/// Each pool's tokens under [`pool_key`], so later modules can tell a pool's logs and transfers
/// from any other address's.
#[substreams::handlers::store]
pub fn store_pools(pools_created: BlockEntityChanges, store: StoreSetIfNotExistsProto<Pool>) {
    for change in pools_created.changes {
        for component_change in change.component_changes {
            let [token0, token1] = component_change
                .tokens
                .try_into()
                .expect("exactly two tokens");

            let id = &component_change.id;
            let pool = hex::decode(id.trim_start_matches("0x"))
                .unwrap_or_else(|error| panic!("component id {id} is not an address: {error}"));

            store.set_if_not_exists(0, pool_key(&pool), &Pool { token0, token1 });
        }
    }
}
