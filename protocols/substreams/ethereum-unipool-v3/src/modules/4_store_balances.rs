//! The pairs' absolute token balances, the running sum of their deltas.

use substreams::store::{StoreAddBigInt, StoreNew};
use tycho_substreams::prelude::BlockBalanceDeltas;

#[substreams::handlers::store]
pub fn store_balances(deltas: BlockBalanceDeltas, store: StoreAddBigInt) {
    tycho_substreams::balances::store_balance_changes(deltas, store);
}
