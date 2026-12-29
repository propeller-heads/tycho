use substreams::store::{Appender, StoreAppend};
use substreams_ethereum::pb::eth::v2 as eth;
use substreams_helper::hex::Hexable;

use super::dual_yield::{decode_pool_registered, pool_key, vault_key, HookDeployment, POOLS_KEY};

/// The `DualYieldHook` pools, from every `PoolRegistered`, written at the log's ordinal:
/// `pool:<id>` marks it registered (its value, the vault, is not read), `vault:<vault>` holds its
/// pool id, and `pools` every pool id, which
/// `map_dual_yield_changes` walks when the global pause flips. The hook owner registers pools one
/// by one and a pool cannot be registered twice, so the list stays short.
#[substreams::handlers::store]
pub fn store_dual_yield_pools(params: String, block: eth::Block, store: StoreAppend<String>) {
    let deployment = HookDeployment::parse("store_dual_yield_pools", &params)
        .unwrap_or_else(|err| panic!("{err}"));

    for tx in block
        .transaction_traces
        .iter()
        .filter(|tx| tx.status == 1)
    {
        let Some(receipt) = tx.receipt.as_ref() else { continue };
        for log in &receipt.logs {
            let Some((pool_id, vault)) = decode_pool_registered(log, &deployment.hook) else {
                continue;
            };
            store.append(log.ordinal, pool_key(&pool_id), vault.to_hex());
            store.append(log.ordinal, vault_key(&vault), pool_id.clone());
            store.append(log.ordinal, POOLS_KEY, pool_id);
        }
    }
}
