use substreams::store::{StoreGet, StoreGetArray, StoreNew, StoreSet, StoreSetRaw};
use substreams_ethereum::pb::eth::v2 as eth;

use super::dual_yield::{tx_writes, HookDeployment};

/// What a `DualYieldHook` pool prices from, written at each change's ordinal: its price and
/// tokens from the pool manager's logs, and its pause flag and bucket table from the pool vault's
/// storage, plus the hook's global pause flag. `dual_yield::tx_writes` lists the keys.
#[substreams::handlers::store]
pub fn store_dual_yield_state(
    params: String,
    block: eth::Block,
    pools: StoreGetArray<String>,
    store: StoreSetRaw,
) {
    let deployment = HookDeployment::parse("store_dual_yield_state", &params)
        .unwrap_or_else(|err| panic!("{err}"));
    for tx in &block.transaction_traces {
        for write in tx_writes(tx, &deployment, &pools) {
            store.set(write.ordinal, write.key, &write.value);
        }
    }
}
