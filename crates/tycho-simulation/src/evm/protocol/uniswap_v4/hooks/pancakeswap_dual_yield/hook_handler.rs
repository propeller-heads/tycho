use std::{
    any::Any,
    collections::{BTreeSet, HashMap},
};

use alloy::primitives::{address, aliases::U24, Address, I128, I256, U256};
use tycho_common::{
    dto::ProtocolStateDelta,
    models::token::Token,
    simulation::{
        errors::{SimulationError, TransitionError},
        protocol_sim::Balances,
    },
    Bytes,
};

use super::{decode_paused, is_initialized, tick_of, PAUSED_ATTRIBUTE};
use crate::evm::protocol::{
    uniswap_v4::{
        hooks::{
            hook_handler::HookHandler,
            launchpad::INT128_MAX,
            models::{
                AfterSwapDelta, AfterSwapParameters, BeforeSwapDelta, BeforeSwapOutput,
                BeforeSwapParameters, SwapOutcome, SwapParams, WithGasEstimate,
            },
            utils::HookOptions,
        },
        state::UniswapV4State,
    },
    utils::uniswap::{tick_math::get_sqrt_ratio_at_tick, FEE_PIPS_DENOMINATOR},
};

/// The `DualYieldHook` deployment on BSC, verified on BscScan.
pub const DUAL_YIELD_HOOK_BSC: Address = address!("8BE8c1eE2a0A401e89d681c4Db05DA60e49F2BAC");

/// Gas the hook's `beforeSwap` adds to a swap: reading the bucket table and adding the bucket to
/// the pool. Measured on the USDT/USDC pool (one bucket) as the `beforeSwap` frame of a
/// `CLQuoter.quoteExactInputSingle` trace on a BSC fork around block 140993500: 257_710.
///
/// Both callbacks loop over every bucket a swap can reach, which with the executor's extreme price
/// limit is every bucket on the swap's side of the price. Both estimates are for one bucket: each
/// further bucket costs about 108k to 139k gas more in all (measured with the table overridden on
/// chain), so a 48-bucket table costs about 5.7M more. Every open pool has one bucket today.
pub const DUAL_YIELD_BEFORE_SWAP_GAS: u64 = 258_000;

/// Gas the hook's `afterSwap` adds to a swap: removing the bucket, settling with the pool vault
/// and moving the vault's principal to or from its Venus yield vault, which is most of it.
///
/// Measured on the USDT/USDC pool around block 140993500 as `CLQuoter.quoteExactInputSingle`'s gas
/// estimate for 1,000 tokens on the pool minus the same quote on the hookless USDT/USDC pool with
/// the same fee and tick spacing, less [`DUAL_YIELD_BEFORE_SWAP_GAS`]: 4_235_428 - 63_866 - 257_710
/// = 3_913_852 selling USDT, 4_226_752 - 85_029 - 257_710 = 3_884_013 selling USDC. The yield move
/// depends on the vault's yield caps and on Venus's state, so re-measure when either changes. A
/// swap also needs more gas left than it uses: the vault reverts `InsufficientYieldMoveGas` unless
/// `yieldMoveGas * 64 / 63 + 5_000` is left before each move. Like
/// [`DUAL_YIELD_BEFORE_SWAP_GAS`], measured with one bucket.
pub const DUAL_YIELD_AFTER_SWAP_GAS: u64 = 3_900_000;

/// A PancakeSwap Infinity `DualYieldHook`: just-in-time liquidity from a per-pool vault.
///
/// `_beforeSwap` reverts `InflowPaused` while the pool's or the hook's inflow pause is set and
/// `NoBucketReached` when the swap reaches no bucket, and otherwise adds the buckets and returns
/// a zero delta and no fee override. `_afterSwap` reverts `PriceOutsideTable` unless the swap
/// ended at `sqrtPrice(lowest tickLower) <= price < sqrtPrice(highest tickUpper)`, and otherwise
/// removes the buckets and returns a zero delta. The indexer publishes the bucket table as the
/// pool's ticks, so the lowest and highest initialized ticks are the table's edges.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PancakeswapDualYieldHookHandler {
    address: Address,
    /// The pool's ticks with non-zero net liquidity, the ones the decoder keeps.
    ticks: BTreeSet<i32>,
    paused: bool,
}

impl PancakeswapDualYieldHookHandler {
    pub fn new(address: Address, ticks: BTreeSet<i32>, paused: bool) -> Self {
        Self { address, ticks, paused }
    }

    fn refuse(&self, reason: &str) -> SimulationError {
        SimulationError::InvalidInput(format!("dual yield hook {}: {reason}", self.address), None)
    }

    /// The table's lowest and highest edges as ticks, `None` for an empty table.
    fn edges(&self) -> Option<(i32, i32)> {
        Some((*self.ticks.first()?, *self.ticks.last()?))
    }

    /// The swap fee in pips of a swap in the direction given by `zero_for_one`, refused at 100%:
    /// such a swap keeps all of its input and never moves the price.
    fn swap_fee_pips(
        &self,
        state: &UniswapV4State,
        zero_for_one: bool,
    ) -> Result<u32, SimulationError> {
        let fee = state.swap_fee_pips(zero_for_one, None)?;
        if fee >= FEE_PIPS_DENOMINATOR {
            return Err(self.refuse(&format!("a swap fee of {fee} pips leaves nothing")));
        }
        Ok(fee)
    }
}

impl HookHandler for PancakeswapDualYieldHookHandler {
    fn address(&self) -> Address {
        self.address
    }

    /// The hook registers `beforeSwap` and `afterSwap` among the swap callbacks, neither
    /// returning a delta. Infinity reads permissions from the pool key's `parameters`.
    fn has_permission(&self, option: HookOptions) -> bool {
        matches!(option, HookOptions::BeforeSwap | HookOptions::AfterSwap)
    }

    fn swaps_enabled(&self) -> bool {
        !self.paused
    }

    /// The pool swaps across gaps between buckets, as v4's swap loop does with no liquidity
    /// check; a swap past the table's edges is refused in [`Self::check_swap_outcome`].
    fn swaps_from_empty_range(&self) -> bool {
        true
    }

    /// The gas estimates are measured end to end and already include the dispatch.
    fn pool_manager_call_overhead(&self) -> u64 {
        0
    }

    fn before_swap(
        &self,
        params: BeforeSwapParameters,
        _overwrites: Option<HashMap<Address, HashMap<U256, U256>>>,
        _transient_storage: Option<HashMap<Address, HashMap<U256, U256>>>,
    ) -> Result<WithGasEstimate<BeforeSwapOutput>, SimulationError> {
        if params
            .swap_params
            .amount_specified
            .is_zero()
        {
            return Err(self.refuse("SwapAmountCannotBeZero"));
        }
        if self.paused {
            return Err(self.refuse("InflowPaused"));
        }
        if self.ticks.is_empty() {
            return Err(self.refuse("NoBucketReached: the pool has no buckets"));
        }
        Ok(WithGasEstimate {
            gas_estimate: DUAL_YIELD_BEFORE_SWAP_GAS,
            result: BeforeSwapOutput {
                amount_delta: BeforeSwapDelta(I256::ZERO),
                fee: U24::ZERO,
                overwrites: HashMap::new(),
                transient_storage: HashMap::new(),
            },
        })
    }

    fn after_swap(
        &self,
        _params: AfterSwapParameters,
        _overwrites: Option<HashMap<Address, HashMap<U256, U256>>>,
        _transient_storage: Option<HashMap<Address, HashMap<U256, U256>>>,
    ) -> Result<WithGasEstimate<AfterSwapDelta>, SimulationError> {
        Ok(WithGasEstimate { gas_estimate: DUAL_YIELD_AFTER_SWAP_GAS, result: I128::ZERO })
    }

    /// Refuses, as `_afterSwap` reverts with `PriceOutsideTable`, a swap that ends below the
    /// table's lowest edge or at or above its highest, and one the pool could not fill: with no
    /// liquidity past an edge, the price runs to the swap's limit and the input is left over.
    fn check_swap_outcome(
        &self,
        zero_for_one: bool,
        outcome: &SwapOutcome,
    ) -> Result<(), SimulationError> {
        let Some((lower, upper)) = self.edges() else {
            return Err(self.refuse("NoBucketReached: the pool has no buckets"));
        };
        if !outcome.amount_unfilled.is_zero() {
            return Err(self.refuse(&format!(
                "PriceOutsideTable: {} of the input is past the table's edge",
                outcome.amount_unfilled
            )));
        }
        let outside = if zero_for_one {
            outcome.sqrt_price_x96 < get_sqrt_ratio_at_tick(lower)?
        } else {
            outcome.sqrt_price_x96 >= get_sqrt_ratio_at_tick(upper)?
        };
        if outside {
            return Err(self.refuse("PriceOutsideTable: the swap ends past the table's edge"));
        }
        Ok(())
    }

    /// The input that takes the price to the table's edge: exactly to the lowest edge for a swap
    /// down, which `_afterSwap` accepts, and one unit less than the input to the highest edge for
    /// a swap up, which it must stay under. That input reaches the edge's price only through its
    /// last unit, as [`UniswapV4State::amount_in_to_price`] rounds each step's input and fee up.
    ///
    /// The limits are exact for the table the indexer publishes. Where two adjacent buckets have
    /// the same `L`, their shared tick nets to zero and is left out, so the simulated swap takes
    /// one step fewer than the chain's: quotes across it can run a few base units high, and the
    /// limit stays at or below the chain's.
    fn max_amount_in(
        &self,
        state: &UniswapV4State,
        zero_for_one: bool,
    ) -> Result<Option<U256>, SimulationError> {
        let Some((lower, upper)) = self.edges() else {
            return Ok(Some(U256::ZERO));
        };
        self.swap_fee_pips(state, zero_for_one)?;
        let limit = if zero_for_one {
            state
                .amount_in_to_price(true, get_sqrt_ratio_at_tick(lower)?, None)?
                .amount_in
        } else {
            state
                .amount_in_to_price(false, get_sqrt_ratio_at_tick(upper)?, None)?
                .amount_in
                .saturating_sub(U256::from(1))
        };
        Ok(Some(limit.min(INT128_MAX)))
    }

    /// The hook takes no fee.
    fn fee(&self, _context: &UniswapV4State, _params: SwapParams) -> Result<f64, SimulationError> {
        Ok(0.0)
    }

    /// The hook keeps nothing of a swap.
    fn unspecified_fee_amount(
        &self,
        _unspecified: U256,
        _zero_for_one: bool,
    ) -> Result<Option<U256>, SimulationError> {
        Ok(Some(U256::ZERO))
    }

    /// Follows the table's edges through the pool's ticks and the pause flag through `paused`,
    /// whose deletion reopens the pool.
    fn delta_transition(
        &mut self,
        delta: ProtocolStateDelta,
        _tokens: &HashMap<Bytes, Token>,
        _balances: &Balances,
    ) -> Result<(), TransitionError> {
        for (name, value) in &delta.updated_attributes {
            if let Some(tick) = tick_of(name) {
                if is_initialized(value) {
                    self.ticks.insert(tick);
                } else {
                    self.ticks.remove(&tick);
                }
            } else if name == PAUSED_ATTRIBUTE {
                self.paused = decode_paused(value);
            }
        }
        for name in &delta.deleted_attributes {
            if let Some(tick) = tick_of(name) {
                self.ticks.remove(&tick);
            } else if name == PAUSED_ATTRIBUTE {
                self.paused = false;
            }
        }
        Ok(())
    }

    fn clone_box(&self) -> Box<dyn HookHandler> {
        Box::new(self.clone())
    }

    fn as_any(&self) -> &dyn Any {
        self
    }

    fn is_equal(&self, other: &dyn HookHandler) -> bool {
        other.as_any().downcast_ref::<Self>() == Some(self)
    }
}
