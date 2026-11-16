use substreams::{prelude::*, store::StoreSetRaw};
use substreams_ethereum::pb::eth::v2::{self as eth};

use crate::common::*;

/// Every storage write of the proxy, keyed by the slot in hex: the latest value of each slot.
/// Calls are listed by depth, not in execution order, so the writes are applied by ordinal: a slot
/// written in a library frame and again in the proxy frame keeps the later value.
#[substreams::handlers::store]
fn store_slots(params: String, block: eth::Block, slots: StoreSetRaw) {
    let dollar_store = config(&params)
        .expect("invalid params")
        .dollar_store;
    let mut writes: Vec<_> = block
        .transactions()
        .flat_map(|tx| tx.calls.iter())
        .filter(|call| !call.state_reverted)
        .flat_map(|call| call.storage_changes.iter())
        .filter(|change| change.address == dollar_store)
        .collect();
    writes.sort_by_key(|change| change.ordinal);
    for change in writes {
        slots.set(change.ordinal, hex::encode(&change.key), &change.new_value);
    }
}
