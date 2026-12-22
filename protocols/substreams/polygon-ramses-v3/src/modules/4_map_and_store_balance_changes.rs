use substreams::store::{StoreAddBigInt, StoreNew};
use tycho_substreams::models::BlockBalanceDeltas;

use crate::pb::ramses::v3::Events;

#[substreams::handlers::map]
pub fn map_balance_changes(events: Events) -> BlockBalanceDeltas {
    BlockBalanceDeltas { balance_deltas: events.balance_deltas }
}

#[substreams::handlers::store]
pub fn store_pools_balances(balances_deltas: BlockBalanceDeltas, store: StoreAddBigInt) {
    tycho_substreams::balances::store_balance_changes(balances_deltas, store);
}
