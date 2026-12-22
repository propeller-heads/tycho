use substreams::store::{StoreAddBigInt, StoreNew};
use tycho_substreams::prelude::*;

/// Each band's balance of each token: the sum of the deltas of `map_relative_balances`.
#[substreams::handlers::store]
pub fn store_balances(deltas: BlockBalanceDeltas, store: StoreAddBigInt) {
    tycho_substreams::balances::store_balance_changes(deltas, store);
}
