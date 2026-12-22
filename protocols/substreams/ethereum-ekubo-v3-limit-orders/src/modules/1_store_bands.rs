use substreams::store::{StoreNew, StoreSetIfNotExists, StoreSetIfNotExistsInt64};
use substreams_ethereum::pb::eth::v2 as eth;

use crate::{book, trace};

/// Every band that has had a level written, keyed by its component id. A key is set once, so the
/// store's deltas are the bands a block creates.
#[substreams::handlers::store]
pub fn store_bands(params: String, block: eth::Block, store: StoreSetIfNotExistsInt64) {
    let limit_orders =
        book::limit_orders(&params).expect("the params name the LimitOrders contract");
    for tx in block.transactions() {
        for write in trace::level_writes(tx, &limit_orders) {
            store.set_if_not_exists(write.ordinal, write.band.id(&limit_orders), &1);
        }
    }
}
