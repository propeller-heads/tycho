//! The generic handler: runs a plugin's own `beforeSwap` in the EVM.
//!
//! It serves a plugin with no native handler on the chains in
//! [`GENERIC_VM_PLUGIN_CHAINS`](super::registry::GENERIC_VM_PLUGIN_CHAINS), where the indexer
//! tracks the plugin's code and storage. The hook's interface is Algebra Integral 1.2's
//! `IAlgebraPlugin.beforeSwap`.
//!
//! `afterSwap` is not run: it needs the pool's state after the swap, which a quote does not
//! write anywhere. Its gas is a fixed estimate.
//!
//! The engine holds only the accounts the indexer traced `beforeSwap` into, so a plugin that
//! starts calling another contract after its first trace (a fee source enabled later, say) fails
//! every quote with a missing account until its entrypoint is traced again. The upgrade boundary
//! of `protocols/substreams/ethereum-algebra-integral/README.md` says what retraces it.

use alloy::{
    core::sol,
    primitives::{Address, Bytes as AlloyBytes, U160, U256},
    sol_types::SolCall,
};
use revm::{interpreter::gas::calculate_initial_tx_gas, state::AccountInfo, DatabaseRef};
use tycho_common::simulation::{errors::SimulationError, protocol_sim::BlockContext};

use crate::{
    evm::{
        engine_db::{
            create_engine, engine_db_interface::EngineDatabaseInterface, tycho_db::PreCachedDB,
            SHARED_TYCHO_DB,
        },
        protocol::{
            algebra_integral::plugin::{
                modules::{algebra::farming::INCENTIVE_GAS, nami::mevx::AFTER_SWAP_ROUTER_GAS},
                registry::{
                    register_generic_vm_plugin_handler, PluginCreationParams, PluginHandlerCreator,
                },
                PluginFees, PluginHandler, PluginQuote, PluginSwap, StorageOverrides,
                AFTER_SWAP_FLAG,
            },
            vm::{constants::EXTERNAL_ACCOUNT, utils::parse_solidity_error_message},
        },
        simulation::{
            BlockEnvOverrides, SimulationEngine, SimulationEngineError, SimulationParameters,
            SIMULATION_SPEC,
        },
    },
    protocol::errors::InvalidSnapshotError,
};

sol! {
    function beforeSwap(
        address sender,
        address recipient,
        bool zeroToOne,
        int256 amountRequired,
        uint160 limitSqrtPrice,
        bool withPaymentInAdvance,
        bytes data
    ) external returns (bytes4 selector, uint24 feeOverride, uint24 pluginFee);
}

/// Storage slot of `AlgebraPool.globalState` (after `totalFeeGrowth0Token` and
/// `totalFeeGrowth1Token`).
const GLOBAL_STATE_SLOT: u64 = 2;
/// `globalState` packs `price` (160 bits) then `tick` (24 bits) from the low end of the slot.
const PRICE_AND_TICK_BITS: usize = 184;
/// The pool's cold `CALL` into the plugin, on top of the gas the hook itself reports.
const PLUGIN_CALL_OVERHEAD_GAS: u64 = 2_600;
/// An estimate of `afterSwap` for a plugin the simulation has no figures for: the generic
/// handler's plugins, and a registered plugin on a pool that calls only `afterSwap`. It is the
/// one `afterSwap` measured, Nami's with a MEVX router and a farming incentive on a swap that
/// crosses no tick, as those modules' figures add up. Another plugin's hook can cost more or less.
pub(crate) const AFTER_SWAP_ESTIMATE_GAS: u64 = AFTER_SWAP_ROUTER_GAS + INCENTIVE_GAS;

/// Gas every simulated transaction is charged up front: the base cost and its calldata. In a real
/// swap the pool calls the plugin from inside the transaction, so neither part is spent.
fn intrinsic_gas(calldata: &[u8]) -> u64 {
    calculate_initial_tx_gas(SIMULATION_SPEC, calldata, false, 0, 0, 0).initial_gas
}

fn with_price_and_tick(global_state: U256, sqrt_price: U256, tick: i32) -> U256 {
    let price_and_tick_mask = (U256::ONE << PRICE_AND_TICK_BITS) - U256::ONE;
    let tick_bits = U256::from(tick.cast_unsigned() & 0x00FF_FFFF);
    (global_state & !price_and_tick_mask) | sqrt_price | (tick_bits << 160)
}

/// A plugin whose `beforeSwap` is run in the EVM against the indexed state.
#[derive(Debug, Clone)]
pub(crate) struct VmPlugin {
    pool: Address,
    plugin: Address,
    /// Whether the pool also calls `afterSwap`.
    calls_after_swap: bool,
    block: BlockContext,
    /// Built once per handler: building an engine takes the shared database's write lock, which
    /// stalls every other VM simulation.
    engine: SimulationEngine<PreCachedDB>,
}

impl PluginHandler for VmPlugin {
    /// Calls `plugin.beforeSwap` as the pool would.
    ///
    /// The call runs against the engine's indexed state at the execution block, overlaid with
    /// `overrides` and with the pool's `globalState` price and tick replaced by the swap's, so a
    /// quote chained onto a simulated swap is priced from the post-swap tick and sees what that
    /// swap's hook wrote.
    fn quote(
        &self,
        swap: &PluginSwap,
        overrides: &StorageOverrides,
    ) -> Result<PluginQuote, SimulationError> {
        let (pool, plugin) = (self.pool, self.plugin);
        let data = beforeSwapCall {
            // A plugin may price by sender (Nami's charges its MEVX executor another fee). A
            // quote is for any other sender, which is what a solver's swap is.
            sender: *EXTERNAL_ACCOUNT,
            recipient: *EXTERNAL_ACCOUNT,
            zeroToOne: swap.zero_for_one,
            amountRequired: swap.amount_specified,
            limitSqrtPrice: swap.sqrt_price_limit.to::<U160>(),
            withPaymentInAdvance: false,
            data: AlloyBytes::new(),
        }
        .abi_encode();

        let mut overrides = overrides.clone();
        let global_state_slot = U256::from(GLOBAL_STATE_SLOT);
        let overridden = overrides
            .get(&pool)
            .and_then(|slots| slots.get(&global_state_slot))
            .copied();
        // The creator gave the pool an account, so the slot reads: zero for a pool the indexer
        // does not track, whose hook never reads it.
        let global_state = match overridden {
            Some(global_state) => global_state,
            None => self
                .engine
                .state
                .storage_ref(pool, global_state_slot)
                .map_err(|error| {
                    SimulationError::RecoverableError(format!(
                        "algebra pool {pool}'s globalState could not be read: {error:?}"
                    ))
                })?,
        };
        overrides
            .entry(pool)
            .or_default()
            .insert(
                global_state_slot,
                with_price_and_tick(global_state, swap.sqrt_price, swap.tick),
            );

        let intrinsic_gas = intrinsic_gas(&data);
        let params = SimulationParameters {
            caller: pool,
            to: plugin,
            data,
            overrides: Some(overrides),
            block_overrides: Some(BlockEnvOverrides {
                number: Some(self.block.number()),
                timestamp: Some(self.block.timestamp()),
            }),
            ..Default::default()
        };
        let result = self
            .engine
            .simulate(&params)
            .map_err(|err| {
                let reason = match &err {
                    SimulationEngineError::TransactionError { data, .. }
                        if data.starts_with("0x") =>
                    {
                        parse_solidity_error_message(data)
                    }
                    // `Display` gives only the variant's name; `Debug` keeps its payload, such
                    // as the account a storage error is missing.
                    SimulationEngineError::StorageError(_) |
                    SimulationEngineError::OutOfGas(..) |
                    SimulationEngineError::TransactionError { .. } |
                    SimulationEngineError::TraceError(_) => format!("{err:?}"),
                };
                SimulationError::RecoverableError(format!(
                    "algebra plugin {plugin} beforeSwap failed for pool {pool}: {reason}"
                ))
            })?;
        let decoded =
            beforeSwapCall::abi_decode_returns(result.result.as_ref()).map_err(|err| {
                SimulationError::RecoverableError(format!(
                    "algebra plugin {plugin} returned undecodable beforeSwap data: {err}"
                ))
            })?;
        if decoded.selector != beforeSwapCall::SELECTOR {
            return Err(SimulationError::RecoverableError(format!(
                "algebra plugin {plugin} returned the wrong beforeSwap selector; the pool would \
                 revert"
            )));
        }

        let mut storage_writes = StorageOverrides::new();
        for (address, update) in result.state_updates {
            if let Some(storage) = update.storage {
                storage_writes
                    .entry(address)
                    .or_default()
                    .extend(storage);
            }
        }
        let override_fee = decoded.feeOverride.to::<u32>();
        let after_swap_gas = if self.calls_after_swap { AFTER_SWAP_ESTIMATE_GAS } else { 0 };
        Ok(PluginQuote {
            fees: PluginFees {
                override_fee: (override_fee != 0).then_some(override_fee),
                plugin_fee: decoded.pluginFee.to::<u32>(),
            },
            gas: result
                .gas_used
                .saturating_sub(intrinsic_gas)
                .saturating_add(PLUGIN_CALL_OVERHEAD_GAS)
                .saturating_add(after_swap_gas),
            // Only `beforeSwap` runs here. What `afterSwap` spends per crossed tick (a farming
            // incentive's `crossTo`, say) is not measured for an unknown plugin, so it is zero.
            gas_per_crossed_tick: 0,
            storage_writes,
        })
    }

    /// The hook may read the clock, so a new timestamp can change every quote.
    fn apply_block(&mut self, block: &BlockContext) -> bool {
        let timestamp_changed = block.timestamp() != self.block.timestamp();
        self.block = *block;
        timestamp_changed
    }

    fn clone_box(&self) -> Box<dyn PluginHandler> {
        Box::new(self.clone())
    }
}

/// Builds a [`VmPlugin`] for any plugin: it needs no module attributes.
struct VmPluginCreator;

impl PluginHandlerCreator for VmPluginCreator {
    fn instantiate_plugin_handler(
        &self,
        params: PluginCreationParams<'_>,
    ) -> Result<Box<dyn PluginHandler>, InvalidSnapshotError> {
        let engine = create_engine(SHARED_TYCHO_DB.clone(), false).map_err(|error| {
            InvalidSnapshotError::ValueError(format!(
                "no simulation engine for algebra plugin {}: {error}",
                params.plugin
            ))
        })?;
        // The hook is called as the pool, and the engine refuses a caller it has no account for.
        // The pool is indexed only if the traced hook touched it, so a pool the hook never reads
        // gets an empty account. This leaves an account the indexer sent as it is, and a later
        // one from the indexer replaces it. `code: None` matches the empty code hash, which a
        // default account's `Some(empty)` code would make the DB warn about on every rebuild.
        engine
            .state
            .init_account(
                params.pool,
                AccountInfo { code: None, ..AccountInfo::default() },
                None,
                false,
            )
            .map_err(|error| {
                InvalidSnapshotError::ValueError(format!(
                    "no caller account for algebra pool {}: {error:?}",
                    params.pool
                ))
            })?;
        Ok(Box::new(VmPlugin {
            pool: params.pool,
            plugin: params.plugin,
            calls_after_swap: params.plugin_config & AFTER_SWAP_FLAG != 0,
            block: params.block,
            engine,
        }))
    }
}

/// Registers [`VmPlugin`] as the generic VM handler.
pub(super) fn register_generic_handler() {
    register_generic_vm_plugin_handler(Box::new(VmPluginCreator));
}

#[cfg(test)]
pub(crate) mod test_support {
    use std::collections::HashMap;

    use alloy::{
        primitives::{Address, U256},
        sol_types::{Revert, SolCall, SolError},
    };
    use tycho_client::feed::BlockHeader;
    use tycho_common::models::Chain;

    use super::{beforeSwapCall, GLOBAL_STATE_SLOT};
    use crate::evm::{
        engine_db::SHARED_TYCHO_DB,
        tycho_models::{AccountUpdate, ChangeType},
    };

    /// `PUSH4 selector, PUSH1 0xE0, SHL, PUSH1 0, MSTORE`: `selector` at memory 0.
    fn selector_word_of(selector: [u8; 4]) -> Vec<u8> {
        let mut code = vec![0x63];
        code.extend_from_slice(&selector);
        code.extend_from_slice(&[0x60, 0xE0, 0x1B, 0x60, 0x00, 0x52]);
        code
    }

    /// `beforeSwap`'s selector at memory 0.
    fn selector_word() -> Vec<u8> {
        selector_word_of(beforeSwapCall::SELECTOR)
    }

    /// Bytecode of a plugin whose `beforeSwap` answers with `selector` and no fees.
    pub fn selector_plugin_code(selector: [u8; 4]) -> Vec<u8> {
        let mut code = selector_word_of(selector);
        code.extend_from_slice(&RETURN_THREE_WORDS);
        code
    }

    /// `PUSH1 0x60, PUSH1 0, RETURN`: three words, selector, override fee and plugin fee.
    const RETURN_THREE_WORDS: [u8; 5] = [0x60, 0x60, 0x60, 0x00, 0xF3];

    /// Bytecode of a plugin whose `beforeSwap` answers with the override fee `zero_for_one_fee`
    /// for zero-for-one swaps and `one_for_zero_fee` otherwise, and no plugin fee.
    pub fn fee_plugin_code(zero_for_one_fee: u16, one_for_zero_fee: u16) -> Vec<u8> {
        assert!(one_for_zero_fee >= zero_for_one_fee);
        let mut code = selector_word();
        // one_for_zero_fee - zeroToOne * (one_for_zero_fee - zero_for_one_fee) at memory 32:
        // PUSH2, PUSH2, PUSH1 0x44, CALLDATALOAD, MUL, SWAP1, SUB, PUSH1 0x20, MSTORE.
        code.push(0x61);
        code.extend_from_slice(&one_for_zero_fee.to_be_bytes());
        code.push(0x61);
        code.extend_from_slice(&(one_for_zero_fee - zero_for_one_fee).to_be_bytes());
        code.extend_from_slice(&[0x60, 0x44, 0x35, 0x02, 0x90, 0x03, 0x60, 0x20, 0x52]);
        code.extend_from_slice(&RETURN_THREE_WORDS);
        code
    }

    /// Bytecode of a plugin whose `beforeSwap` answers with the override fee in its storage slot
    /// 0 and then stores `next_fee` there, as a hook that keeps state between swaps does.
    pub fn stateful_plugin_code(next_fee: u16) -> Vec<u8> {
        let mut code = selector_word();
        // PUSH1 0, SLOAD, PUSH1 0x20, MSTORE: the stored fee at memory 32.
        code.extend_from_slice(&[0x60, 0x00, 0x54, 0x60, 0x20, 0x52]);
        // PUSH2 next_fee, PUSH1 0, SSTORE.
        code.push(0x61);
        code.extend_from_slice(&next_fee.to_be_bytes());
        code.extend_from_slice(&[0x60, 0x00, 0x55]);
        code.extend_from_slice(&RETURN_THREE_WORDS);
        code
    }

    /// Bytecode that reverts every call with `Error(reason)`.
    pub fn reverting_plugin_code(reason: &str) -> Vec<u8> {
        let data = Revert::from(reason).abi_encode();
        let mut code = Vec::new();
        for (index, word) in data.chunks(32).enumerate() {
            let mut padded = [0u8; 32];
            padded[..word.len()].copy_from_slice(word);
            // PUSH32 word, PUSH1 offset, MSTORE
            code.push(0x7F);
            code.extend_from_slice(&padded);
            code.extend_from_slice(&[
                0x60,
                u8::try_from(index * 32).expect("a short reason"),
                0x52,
            ]);
        }
        // PUSH1 length, PUSH1 0, REVERT
        code.extend_from_slice(&[
            0x60,
            u8::try_from(data.len()).expect("a short reason"),
            0x60,
            0x00,
            0xFD,
        ]);
        code
    }

    /// Loads a plugin running `plugin_code` into the shared simulation DB, and no pool: what the
    /// indexer tracks for a hook that never touches its pool.
    pub fn load_plugin(plugin: Address, plugin_code: Vec<u8>) {
        SHARED_TYCHO_DB
            .update(
                vec![AccountUpdate::new(
                    plugin,
                    Chain::Ethereum,
                    HashMap::new(),
                    Some(U256::ZERO),
                    Some(plugin_code),
                    ChangeType::Creation,
                )],
                Some(BlockHeader { number: 100, timestamp: 1_000, ..Default::default() }),
            )
            .expect("the account should load");
    }

    /// Bytecode of a plugin that reads its caller's `globalState` word and answers with the low
    /// 16 bits of the tick as the override fee and the 16 bits above the price and tick as the
    /// plugin fee, so the fees show which word the pool returned.
    pub fn global_state_plugin_code() -> Vec<u8> {
        // PUSH1 0x20, PUSH1 0x20, PUSH1 0, PUSH1 0, CALLER, GAS, STATICCALL, POP: the pool's
        // answer at memory 32.
        let mut code = vec![0x60, 0x20, 0x60, 0x20, 0x60, 0x00, 0x60, 0x00, 0x33, 0x5A, 0xFA, 0x50];
        // (word >> 184) & 0xFFFF at memory 64: PUSH1 0x20, MLOAD, PUSH1 0xB8, SHR, PUSH2 0xFFFF,
        // AND, PUSH1 0x40, MSTORE.
        code.extend_from_slice(&[
            0x60, 0x20, 0x51, 0x60, 0xB8, 0x1C, 0x61, 0xFF, 0xFF, 0x16, 0x60, 0x40, 0x52,
        ]);
        // (word >> 160) & 0xFFFF at memory 32, the same way.
        code.extend_from_slice(&[
            0x60, 0x20, 0x51, 0x60, 0xA0, 0x1C, 0x61, 0xFF, 0xFF, 0x16, 0x60, 0x20, 0x52,
        ]);
        code.extend_from_slice(&selector_word());
        code.extend_from_slice(&RETURN_THREE_WORDS);
        code
    }

    /// `PUSH1 2, SLOAD, PUSH1 0, MSTORE, PUSH1 0x20, PUSH1 0, RETURN`: a pool that answers every
    /// call with its `globalState` slot.
    const GLOBAL_STATE_POOL_CODE: [u8; 11] =
        [0x60, 0x02, 0x54, 0x60, 0x00, 0x52, 0x60, 0x20, 0x60, 0x00, 0xF3];

    /// Loads a pool that answers every call with its `globalState` slot, set to `global_state`,
    /// and a plugin running [`global_state_plugin_code`] into the shared simulation DB.
    pub fn load_global_state_pool_and_plugin(pool: Address, plugin: Address, global_state: U256) {
        SHARED_TYCHO_DB
            .update(
                vec![
                    AccountUpdate::new(
                        pool,
                        Chain::Ethereum,
                        HashMap::from([(U256::from(GLOBAL_STATE_SLOT), global_state)]),
                        Some(U256::ZERO),
                        Some(GLOBAL_STATE_POOL_CODE.to_vec()),
                        ChangeType::Creation,
                    ),
                    AccountUpdate::new(
                        plugin,
                        Chain::Ethereum,
                        HashMap::new(),
                        Some(U256::ZERO),
                        Some(global_state_plugin_code()),
                        ChangeType::Creation,
                    ),
                ],
                Some(BlockHeader { number: 100, timestamp: 1_000, ..Default::default() }),
            )
            .expect("the accounts should load");
    }

    /// Loads a pool with a `globalState` slot and a plugin running `plugin_code`, with
    /// `plugin_storage`, into the shared simulation DB.
    pub fn load_pool_and_plugin(
        pool: Address,
        plugin: Address,
        plugin_code: Vec<u8>,
        plugin_storage: HashMap<U256, U256>,
    ) {
        SHARED_TYCHO_DB
            .update(
                vec![
                    AccountUpdate::new(
                        pool,
                        Chain::Ethereum,
                        HashMap::from([(U256::from(2), U256::ONE)]),
                        Some(U256::ZERO),
                        Some(vec![0x00]),
                        ChangeType::Creation,
                    ),
                    AccountUpdate::new(
                        plugin,
                        Chain::Ethereum,
                        plugin_storage,
                        Some(U256::ZERO),
                        Some(plugin_code),
                        ChangeType::Creation,
                    ),
                ],
                Some(BlockHeader { number: 100, timestamp: 1_000, ..Default::default() }),
            )
            .expect("the accounts should load");
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use alloy::primitives::I256;
    use rstest::rstest;

    use super::{test_support::*, *};
    use crate::evm::protocol::algebra_integral::plugin::BEFORE_SWAP_FLAG;

    fn plugin_at(pool: Address, plugin: Address, plugin_config: u8) -> Box<dyn PluginHandler> {
        VmPluginCreator
            .instantiate_plugin_handler(PluginCreationParams {
                pool,
                plugin,
                plugin_config,
                attributes: &HashMap::new(),
                block: BlockContext::new(101, 1_012),
            })
            .expect("the VM plugin should build")
    }

    fn swap(zero_for_one: bool) -> PluginSwap {
        PluginSwap {
            zero_for_one,
            amount_specified: I256::ONE,
            sqrt_price_limit: U256::from(4_295_128_740u64),
            sqrt_price: U256::ONE << 96,
            tick: 0,
        }
    }

    #[test]
    fn fee_follows_the_swap_direction() {
        let (pool, plugin) = (Address::repeat_byte(0xA1), Address::repeat_byte(0xA2));
        load_pool_and_plugin(pool, plugin, fee_plugin_code(1_000, 2_000), HashMap::new());
        let handler = plugin_at(pool, plugin, BEFORE_SWAP_FLAG);

        let zero_for_one = handler
            .quote(&swap(true), &StorageOverrides::new())
            .expect("the hook should answer");
        let one_for_zero = handler
            .quote(&swap(false), &StorageOverrides::new())
            .expect("the hook should answer");

        assert_eq!(zero_for_one.fees.override_fee, Some(1_000));
        assert_eq!(one_for_zero.fees.override_fee, Some(2_000));
        assert_eq!(zero_for_one.fees.plugin_fee, 0);
        assert!(zero_for_one.storage_writes.is_empty());
    }

    /// The hook's own gas, without what the simulated transaction is charged up front, plus the
    /// pool's call into it. The hook reads slot 0 cold (2,100) and rewrites it (2,900), on top of
    /// 45 gas of other opcodes and memory.
    #[test]
    fn gas_is_the_hooks_execution_and_the_pools_call() {
        let (pool, plugin) = (Address::repeat_byte(0xAF), Address::repeat_byte(0xB0));
        load_pool_and_plugin(
            pool,
            plugin,
            stateful_plugin_code(3_000),
            HashMap::from([(U256::ZERO, U256::from(1_000))]),
        );

        let quote = plugin_at(pool, plugin, BEFORE_SWAP_FLAG)
            .quote(&swap(true), &StorageOverrides::new())
            .expect("the hook should answer");

        assert_eq!(quote.gas, 2_100 + 2_900 + 45 + PLUGIN_CALL_OVERHEAD_GAS);
        assert_eq!(quote.gas_per_crossed_tick, 0);
    }

    #[test]
    fn zero_override_keeps_the_pools_fee() {
        let (pool, plugin) = (Address::repeat_byte(0xA3), Address::repeat_byte(0xA4));
        load_pool_and_plugin(pool, plugin, fee_plugin_code(0, 0), HashMap::new());

        let quote = plugin_at(pool, plugin, BEFORE_SWAP_FLAG)
            .quote(&swap(true), &StorageOverrides::new())
            .expect("the hook should answer");

        assert_eq!(quote.fees.override_fee, None);
    }

    #[test]
    fn hook_that_never_reads_its_pool_is_quoted_without_the_pool() {
        let (pool, plugin) = (Address::repeat_byte(0xAD), Address::repeat_byte(0xAE));
        load_plugin(plugin, fee_plugin_code(700, 700));

        let quote = plugin_at(pool, plugin, BEFORE_SWAP_FLAG)
            .quote(&swap(true), &StorageOverrides::new())
            .expect("the hook does not need the pool");

        assert_eq!(quote.fees.override_fee, Some(700));
    }

    #[test]
    fn after_swap_adds_its_estimate() {
        let (pool, plugin) = (Address::repeat_byte(0xA5), Address::repeat_byte(0xA6));
        load_pool_and_plugin(pool, plugin, fee_plugin_code(500, 500), HashMap::new());

        let before_only = plugin_at(pool, plugin, BEFORE_SWAP_FLAG)
            .quote(&swap(true), &StorageOverrides::new())
            .expect("the hook should answer");
        let both = plugin_at(pool, plugin, BEFORE_SWAP_FLAG | AFTER_SWAP_FLAG)
            .quote(&swap(true), &StorageOverrides::new())
            .expect("the hook should answer");

        assert_eq!(both.gas, before_only.gas + AFTER_SWAP_ESTIMATE_GAS);
    }

    #[test]
    fn hook_runs_against_the_overrides_and_reports_its_writes() {
        let (pool, plugin) = (Address::repeat_byte(0xA7), Address::repeat_byte(0xA8));
        load_pool_and_plugin(
            pool,
            plugin,
            stateful_plugin_code(3_000),
            HashMap::from([(U256::ZERO, U256::from(1_000))]),
        );
        let handler = plugin_at(pool, plugin, BEFORE_SWAP_FLAG);

        let indexed = handler
            .quote(&swap(true), &StorageOverrides::new())
            .expect("the hook should answer");
        let overridden = handler
            .quote(
                &swap(true),
                &HashMap::from([(plugin, HashMap::from([(U256::ZERO, U256::from(1_500))]))]),
            )
            .expect("the hook should answer");

        assert_eq!(indexed.fees.override_fee, Some(1_000));
        assert_eq!(overridden.fees.override_fee, Some(1_500));
        assert_eq!(
            indexed.storage_writes,
            HashMap::from([(plugin, HashMap::from([(U256::ZERO, U256::from(3_000))]))])
        );
    }

    #[test]
    fn revert_names_the_reason() {
        let (pool, plugin) = (Address::repeat_byte(0xA9), Address::repeat_byte(0xAA));
        load_pool_and_plugin(pool, plugin, reverting_plugin_code("swaps paused"), HashMap::new());

        let error = plugin_at(pool, plugin, BEFORE_SWAP_FLAG)
            .quote(&swap(true), &StorageOverrides::new())
            .expect_err("a reverting hook should not quote");

        let SimulationError::RecoverableError(message) = error else {
            panic!("expected a recoverable error, got {error:?}");
        };
        assert!(message.contains("swaps paused"), "{message}");
    }

    #[test]
    fn missing_account_is_named() {
        let (pool, plugin) = (Address::repeat_byte(0xA7), Address::repeat_byte(0xA8));
        let unloaded = Address::repeat_byte(0xA6);
        // PUSH20 unloaded, BALANCE, POP: reads an account the DB does not hold.
        let mut code = vec![0x73];
        code.extend_from_slice(unloaded.as_slice());
        code.extend_from_slice(&[0x31, 0x50]);
        code.extend_from_slice(&selector_plugin_code(beforeSwapCall::SELECTOR));
        load_pool_and_plugin(pool, plugin, code, HashMap::new());

        let error = plugin_at(pool, plugin, BEFORE_SWAP_FLAG)
            .quote(&swap(true), &StorageOverrides::new())
            .expect_err("a hook reading an unloaded account should not quote");

        let SimulationError::RecoverableError(message) = error else {
            panic!("expected a recoverable error, got {error:?}");
        };
        assert!(message.contains(&format!("MissingAccount({unloaded:#x})")), "{message}");
    }

    #[rstest]
    #[case::no_selector(0xAB, [0; 4])]
    #[case::another_selector(0xC6, [0xDE, 0xAD, 0xBE, 0xEF])]
    fn answer_without_the_selector_is_rejected(#[case] pool_byte: u8, #[case] selector: [u8; 4]) {
        let (pool, plugin) = (Address::repeat_byte(pool_byte), Address::repeat_byte(pool_byte + 1));
        load_pool_and_plugin(pool, plugin, selector_plugin_code(selector), HashMap::new());

        let error = plugin_at(pool, plugin, BEFORE_SWAP_FLAG)
            .quote(&swap(true), &StorageOverrides::new())
            .expect_err("the pool would revert on a wrong selector");

        let SimulationError::RecoverableError(message) = error else {
            panic!("expected a recoverable error, got {error:?}");
        };
        assert!(message.contains("wrong beforeSwap selector"), "{message}");
    }

    #[test]
    fn new_timestamp_is_a_change() {
        let mut handler = plugin_at(Address::ZERO, Address::ZERO, BEFORE_SWAP_FLAG);

        assert!(!handler.apply_block(&BlockContext::new(102, 1_012)));
        assert!(handler.apply_block(&BlockContext::new(103, 1_024)));
    }

    /// The plugin reads the pool's `globalState` through a call, so its fees show the word the
    /// pool returned: the swap's tick (500) in place of the stored one (9), and the bits above
    /// price and tick from the stored slot or, when given, from the caller's override.
    #[rstest]
    #[case::stored_slot(0xB3, None, 7)]
    #[case::existing_override(0xB5, Some(17u64), 17)]
    fn hook_reads_the_pools_global_state_with_the_swaps_tick(
        #[case] pool_byte: u8,
        #[case] overridden_upper_bits: Option<u64>,
        #[case] expected_plugin_fee: u32,
    ) {
        let (pool, plugin) = (Address::repeat_byte(pool_byte), Address::repeat_byte(pool_byte + 1));
        let stored_price_and_tick = (U256::from(9u64) << 160) | (U256::ONE << 96);
        let stored = (U256::from(7u64) << PRICE_AND_TICK_BITS) | stored_price_and_tick;
        load_global_state_pool_and_plugin(pool, plugin, stored);
        let mut overrides = StorageOverrides::new();
        if let Some(upper_bits) = overridden_upper_bits {
            let word = (U256::from(upper_bits) << PRICE_AND_TICK_BITS) | stored_price_and_tick;
            overrides
                .entry(pool)
                .or_default()
                .insert(U256::from(GLOBAL_STATE_SLOT), word);
        }
        let swap = PluginSwap { tick: 500, ..swap(true) };

        let quote = plugin_at(pool, plugin, BEFORE_SWAP_FLAG)
            .quote(&swap, &overrides)
            .expect("the hook should answer");

        assert_eq!(quote.fees.override_fee, Some(500));
        assert_eq!(quote.fees.plugin_fee, expected_plugin_fee);
    }

    #[test]
    fn global_state_override_keeps_the_upper_bits() {
        let upper_bits = U256::from(0xABCDu64) << PRICE_AND_TICK_BITS;
        let price = U256::ONE << 96;

        let updated = with_price_and_tick(upper_bits | U256::from(12345u64), price, -1);

        assert_eq!(updated >> PRICE_AND_TICK_BITS, U256::from(0xABCDu64));
        assert_eq!(updated & ((U256::ONE << 160) - U256::ONE), price);
        assert_eq!((updated >> 160) & U256::from(0xFF_FFFFu64), U256::from(0xFF_FFFFu64));
    }
}
