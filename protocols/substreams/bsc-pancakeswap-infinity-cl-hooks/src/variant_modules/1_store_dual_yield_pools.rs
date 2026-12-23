use pancakeswap_infinity_substreams::params::decode_address;
use serde::Deserialize;
use substreams::store::{Appender, StoreAppend};
use substreams_ethereum::pb::eth::v2 as eth;
use substreams_helper::hex::Hexable;

use super::dual_yield::{decode_pool_registered, pool_key, vault_key, POOLS_KEY};

/// `hook`: the `DualYieldHook` address, hex without `0x`.
#[derive(Debug, Deserialize)]
struct Params {
    hook: String,
}

/// The `DualYieldHook` pools, from every `PoolRegistered`, written at the log's ordinal:
/// `pool:<id>` holds its vault, `vault:<vault>` its pool id, and `pools` every pool id, which
/// `map_dual_yield_changes` walks when the global pause flips. The hook owner registers pools one
/// by one and a pool cannot be registered twice, so the list stays short.
#[substreams::handlers::store]
pub fn store_dual_yield_pools(params: String, block: eth::Block, store: StoreAppend<String>) {
    let params: Params = serde_qs::from_str(&params)
        .unwrap_or_else(|err| panic!("invalid store_dual_yield_pools params {params:?}: {err}"));
    let hook =
        decode_address("hook", &params.hook).unwrap_or_else(|err| panic!("invalid hook: {err}"));

    for tx in block
        .transaction_traces
        .iter()
        .filter(|tx| tx.status == 1)
    {
        let Some(receipt) = tx.receipt.as_ref() else { continue };
        for log in &receipt.logs {
            let Some((pool_id, vault)) = decode_pool_registered(log, &hook) else { continue };
            store.append(log.ordinal, pool_key(&pool_id), vault.to_hex());
            store.append(log.ordinal, vault_key(&vault), pool_id.clone());
            store.append(log.ordinal, POOLS_KEY, pool_id);
        }
    }
}
