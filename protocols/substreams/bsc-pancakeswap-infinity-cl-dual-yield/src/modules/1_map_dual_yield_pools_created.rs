use base_pancakeswap_infinity_cl::{
    abi::cl_pool_manager::events::Initialize, modules::map_pool_created::pool_component,
};
use substreams_ethereum::{pb::eth::v2 as eth, Event};
use substreams_helper::hex::Hexable;
use tycho_substreams::prelude::*;

use super::dual_yield::{decode_pool_registered, HookDeployment};

/// One `ProtocolComponent` per `PoolRegistered` the `DualYieldHook` emits.
///
/// `registerPool` is the only way into a `DualYieldHook` pool: `_beforeInitialize` reverts for any
/// other caller, and `registerPool` rejects a dynamic LP fee. It initializes the pool and then
/// emits `PoolRegistered`, so the pool's `Initialize` is in the same transaction, earlier. The
/// component is the CL package's with the real hook in `hooks`, so `UniswapV4State` attaches the
/// `DualYieldHook` handler. Its liquidity, ticks and balances start at zero, as the CL package's
/// do; `map_dual_yield_changes` fills them from the bucket table.
#[substreams::handlers::map]
pub fn map_dual_yield_pools_created(
    params: String,
    block: eth::Block,
) -> Result<BlockEntityChanges, substreams::errors::Error> {
    let deployment = HookDeployment::parse("map_dual_yield_pools_created", &params)?;

    let changes = block
        .transaction_traces
        .iter()
        .filter(|tx| tx.status == 1)
        .flat_map(|tx| created_in_tx(tx, &deployment))
        .collect();
    Ok(BlockEntityChanges { block: None, changes })
}

fn created_in_tx(
    tx: &eth::TransactionTrace,
    deployment: &HookDeployment,
) -> Vec<TransactionEntityChanges> {
    let Some(receipt) = tx.receipt.as_ref() else { return vec![] };
    let mut pools = vec![];
    for log in &receipt.logs {
        let Some((pool_id, _)) = decode_pool_registered(log, &deployment.hook) else { continue };
        let (event, initialize_log) = receipt
            .logs
            .iter()
            .filter(|other| other.address == deployment.pool_manager && other.ordinal < log.ordinal)
            .filter_map(|other| Initialize::match_and_decode(other).map(|event| (event, other)))
            .find(|(event, _)| event.id.to_vec().to_hex() == pool_id)
            .unwrap_or_else(|| {
                panic!(
                    "PoolRegistered for {pool_id} without its Initialize in tx {}",
                    tx.hash.to_hex()
                )
            });

        let mut pool =
            pool_component(event, tx, initialize_log, &deployment.pool_manager, &deployment.vault);
        for attribute in &mut pool.component_changes[0].static_att {
            if attribute.name == "hooks" {
                attribute.value = deployment.hook.to_vec();
            }
        }
        pools.push(pool);
    }
    pools
}

#[cfg(test)]
mod tests {
    use base_pancakeswap_infinity_cl::parameters::CL_POOLS_MAPPING_SLOT;
    use pancakeswap_infinity_substreams::parameters::pool_state_base_slot;
    use substreams_ethereum::pb::eth::v2::{Call, Log, StorageChange, TransactionReceipt};

    use super::*;
    use crate::modules::{
        dual_yield::POOL_REGISTERED,
        test_support::{initialize_log, DEPLOYMENT, HOOK, POOL_MANAGER},
    };

    const POOL_VAULT: [u8; 20] = [0xda; 20];
    const POOL_ID: [u8; 32] = [0xaa; 32];

    fn registered_log(ordinal: u64, emitter: [u8; 20]) -> Log {
        Log {
            address: emitter.to_vec(),
            topics: vec![
                POOL_REGISTERED.to_vec(),
                POOL_ID.to_vec(),
                [[0u8; 12].as_slice(), &POOL_VAULT].concat(),
            ],
            ordinal,
            ..Default::default()
        }
    }

    fn tx(logs: Vec<Log>) -> eth::TransactionTrace {
        let slot0 = StorageChange {
            address: POOL_MANAGER.to_vec(),
            key: pool_state_base_slot(&POOL_ID, CL_POOLS_MAPPING_SLOT).to_vec(),
            new_value: vec![0u8; 32],
            ordinal: 1,
            ..Default::default()
        };
        eth::TransactionTrace {
            status: 1,
            hash: vec![0x99; 32],
            calls: vec![Call { storage_changes: vec![slot0], ..Default::default() }],
            receipt: Some(TransactionReceipt { logs, ..Default::default() }),
            ..Default::default()
        }
    }

    #[test]
    fn registered_pool_is_created_with_the_real_hook() {
        let created = created_in_tx(
            &tx(vec![initialize_log(POOL_ID, 5), registered_log(9, HOOK)]),
            &DEPLOYMENT,
        );
        assert_eq!(created.len(), 1);
        let component = &created[0].component_changes[0];
        assert_eq!(component.id, POOL_ID.to_vec().to_hex());
        let hooks = component
            .static_att
            .iter()
            .find(|attribute| attribute.name == "hooks")
            .unwrap();
        assert_eq!(hooks.value, HOOK.to_vec());
    }

    #[test]
    fn another_contracts_event_creates_nothing() {
        let created = created_in_tx(
            &tx(vec![initialize_log(POOL_ID, 5), registered_log(9, [0x77; 20])]),
            &DEPLOYMENT,
        );
        assert!(created.is_empty());
    }

    #[test]
    #[should_panic(expected = "without its Initialize")]
    fn registration_without_initialize_is_an_invariant_violation() {
        created_in_tx(&tx(vec![registered_log(9, HOOK)]), &DEPLOYMENT);
    }
}
