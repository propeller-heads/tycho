use std::{
    any::Any,
    borrow::Cow,
    collections::HashMap,
    fmt,
    sync::{Arc, OnceLock},
};

use alloy::{
    primitives::{keccak256, Address, Sign, I256, U256},
    sol_types::SolValue,
};
use num_bigint::BigUint;
use num_traits::{CheckedSub, ToPrimitive, Zero};
use revm::primitives::I128;
use serde::{Deserialize, Serialize};
use tracing::trace;
use tycho_common::{
    dto::ProtocolStateDelta,
    models::token::Token,
    simulation::{
        errors::{SimulationError, TransitionError},
        protocol_sim::{
            Balances, BlockContext, GetAmountOutResult, PoolSwap, ProtocolSim, QueryPoolSwapParams,
            SwapConstraint, U256Limbs,
        },
    },
    Bytes,
};

use super::hooks::utils::HookOptions;
use crate::{
    evm::{
        protocol::{
            clmm::{clmm_swap_to_price, clmm_swap_to_price_u256},
            safe_math::{safe_add_u256, safe_sub_u256},
            u256_num::{biguint_to_uint, u256_to_biguint, u256_to_f64},
            uniswap_v4::hooks::{
                generic_vm_hook_handler::{
                    mapping_slot, LIQUIDITY_OFFSET, POOLS_SLOT, TICKS_OFFSET, TICK_BITMAP_OFFSET,
                },
                hook_handler::HookHandler,
                models::{
                    AfterSwapParameters, BalanceDelta, BeforeSwapDelta, BeforeSwapParameters,
                    PoolAfterSwap, StateContext, SwapFeeAccrual, SwapOutcome, SwapParams,
                },
            },
            utils::{
                add_fee_markup,
                solidity_math::mul_div,
                uniswap::{
                    i24_be_bytes_to_i32,
                    lp_fee::{self, is_dynamic},
                    pool_tick::PoolTick,
                    sqrt_price_math::{
                        get_amount0_delta, get_amount1_delta, sqrt_price_q96_to_f64,
                    },
                    swap_math::{self, SwapStepResult},
                    swap_step_cache::{StepCacheKey, StepCacheRun, SwapStepCache},
                    tick_list::{TickInfo, TickList, TickListErrorKind},
                    tick_math::{
                        get_sqrt_ratio_at_tick_cached, MAX_SQRT_RATIO, MAX_TICK, MIN_SQRT_RATIO,
                        MIN_TICK,
                    },
                    StepComputation, SwapResults, SwapState, FEE_PIPS_DENOMINATOR,
                },
            },
            vm::constants::EXTERNAL_ACCOUNT,
        },
        simulation::PendingOverrides,
    },
    utils::decimals_exponent,
};

/// The gas a swap through a singleton pool manager costs, by part. Pool managers that share the
/// Uniswap V4 swap math still differ in what each part costs, so every protocol system decoded
/// into this state carries its own.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SwapGasCosts {
    /// Fixed overhead per swap: router overhead, executor preamble (decode, sync,
    /// unlock/callback pattern), and token transfer-in.
    pub base: u64,
    /// Per loop: bitmap lookup + sqrt math + computeSwapStep.
    pub per_bitmap_lookup: u64,
    /// Per initialized tick crossed: `_updateTick()` updates feeGrowthOutside0/1.
    pub per_tick: u64,
    /// Settlement after the swap: `_settle()` + `_getFullCredit()` + misc.
    pub settlement: u64,
}

impl SwapGasCosts {
    /// Uniswap V4's PoolManager. Its singleton storage is warmer than a V3 standalone pool's, so a
    /// loop costs ~3,500. A tick crossing is warm ≈ 10–17k and cold ≈ 40–52k; the estimate is a
    /// blend weighted toward cold. The base matches PancakeSwap Infinity CL's fitted base: at 185k,
    /// router swaps on every chain used a median ~45k–50k less than the estimate (November 2026).
    pub const UNISWAP_V4: Self =
        Self { base: 150_000, per_bitmap_lookup: 3_500, per_tick: 29_000, settlement: 30_000 };

    /// PancakeSwap Infinity's CLPoolManager, fitted by least squares to ~12.9k TychoRouter swaps
    /// through `pancakeswap_infinity_cl` and `pancakeswap_infinity_cl_hooks` on BSC (October
    /// 2026), with the bitmap lookups and tick crossings counted per swap. A loop costs more than
    /// on Uniswap V4 because the bitmap words a swap walks past are mostly cold, and the fixed
    /// part is lower.
    pub const PANCAKESWAP_INFINITY_CL: Self =
        Self { base: 150_000, per_bitmap_lookup: 6_100, per_tick: 23_500, settlement: 30_000 };

    /// The most ticks a swap may cross before it would exceed `MAX_SWAP_GAS`.
    fn max_ticks_crossed(&self) -> u64 {
        (MAX_SWAP_GAS - self.base) / self.per_tick
    }
}

fn uniswap_v4_gas_costs() -> SwapGasCosts {
    SwapGasCosts::UNISWAP_V4
}

// PoolManager Hooks.sol wrapper overhead per hook call: ABI encode params,
// external CALL dispatch, decode return, validate selector, and process
// the returned BeforeSwapDelta / AfterSwapDelta.
pub(crate) const PM_PER_HOOK_CALL_OVERHEAD: u64 = 25_000;
// Conservative max gas budget for a single swap (Ethereum transaction gas limit)
const MAX_SWAP_GAS: u64 = 16_700_000;
// Decimal exponent of the output amount a hook is probed with to read off its fee rate.
// Hooks floor each term of their fee, so the rate is only exact in the limit of a large amount;
// 1e30 makes the rounding smaller than an f64 can hold and still leaves room under U256::MAX for
// the hook's own intermediate products.
const HOOK_FEE_PROBE_EXP: u64 = 30;
/// The exact input `amount_in_to_price` offers its walk: 2^200. Net of the swap fee, either
/// token's amount over the whole tick range is at most a uint128 liquidity times 2^96 divided by
/// the smallest sqrt price (about 2^32), below 2^192. The gross input is that net times
/// `1e6 / (1e6 - fee)`, so the budget covers any walk at a swap fee below 996_094 pips (where
/// that factor reaches 2^8); above it a walk can run out of budget and fails. It is small
/// enough that v4's `amountRemaining * (1e6 - fee)` stays below 2^256.
const PRICE_WALK_BUDGET: I256 = I256::from_raw(U256::from_limbs([0, 0, 0, 1 << 8]));

/// Where a walk of the pool's price to a target ends: the input it took, the output that input
/// returns and the active liquidity at the target.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct PriceWalk {
    /// The exact input, LP fee included, that brings the price to the target.
    pub(crate) amount_in: U256,
    /// The active liquidity a swap from the target continues with, after crossing an initialized
    /// tick at the target.
    pub(crate) liquidity: u128,
    /// The output of the walk's input, before any hook takes a fee from it.
    pub(crate) amount_out: U256,
}

/// Only hookless pools serialize. Deserializing sets `hook: None` and checks the tick list.
#[derive(Clone, Deserialize)]
#[serde(try_from = "UniswapV4StateData<'static>")]
#[expect(
    clippy::partial_pub_fields,
    reason = "public API; making `hook` private or the rest public is a breaking change"
)]
pub struct UniswapV4State {
    liquidity: u128,
    sqrt_price: U256,
    fees: UniswapV4Fees,
    tick: PoolTick,
    /// The tick list, shared by this state, its clones and the states its swaps return, so a quote
    /// does not copy it. Change it only through `Arc::make_mut`, which copies the list while
    /// another state shares it.
    ticks: Arc<TickList>,
    tick_spacing: i32,
    gas_costs: SwapGasCosts,
    pub hook: Option<Box<dyn HookHandler>>,
    /// Storage and block environment a pending quote runs the hook under. `None` on confirmed
    /// state; set only on the clones `apply_deltas_ephemeral` hands out.
    pending_overrides: Option<Arc<PendingOverrides>>,
    /// The hook's and the PoolManager's storage that the hook calls of the quote that returned
    /// this state left, for the hook calls of a quote from it. `None` on a state no quote
    /// returned.
    carried_storage: Option<Arc<HashMap<Address, HashMap<U256, U256>>>>,
    /// Swap steps already taken from this state, shared by its clones. The steps hold only for
    /// this state's price, tick, liquidity, fees and ticks. `delta_transition` and
    /// `clone_post_swap` replace the cache with an empty one, and any other code that changes
    /// those fields must do the same.
    step_cache: SwapStepCache,
    /// The slot of the pool's `Pool.State` in the PoolManager, the slot of each of its
    /// `tickBitmap` words mapped to the word, the `ticks` slot of each tick the state had mapped
    /// to the tick, and those ticks. Built by the first quote that reads a hook's pool writes, and
    /// shared by this state's clones.
    pool_slots: Arc<OnceLock<PoolSlots>>,
}

type PoolSlots = (U256, HashMap<U256, i32>, HashMap<U256, i32>, Arc<TickList>);

#[derive(Serialize, Deserialize)]
struct UniswapV4StateData<'a> {
    liquidity: u128,
    sqrt_price: U256,
    fees: Cow<'a, UniswapV4Fees>,
    tick: i32,
    tick_spacing: i32,
    ticks: Cow<'a, [TickInfo]>,
    /// Absent from states serialized before the field existed, which were all priced as
    /// Uniswap V4.
    #[serde(default = "uniswap_v4_gas_costs")]
    gas_costs: SwapGasCosts,
}

impl TryFrom<UniswapV4StateData<'_>> for UniswapV4State {
    type Error = SimulationError;

    fn try_from(data: UniswapV4StateData<'_>) -> Result<Self, Self::Error> {
        let mut state = UniswapV4State::new(
            data.liquidity,
            data.sqrt_price,
            data.fees.into_owned(),
            data.tick,
            data.tick_spacing,
            data.ticks.into_owned(),
        )?;
        state.set_gas_costs(data.gas_costs);
        Ok(state)
    }
}

impl Serialize for UniswapV4State {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        if self.hook.is_some() {
            return Err(serde::ser::Error::custom(
                "UniswapV4State with a hook cannot be serialized: HookHandler is a trait object",
            ));
        }
        UniswapV4StateData {
            liquidity: self.liquidity,
            sqrt_price: self.sqrt_price,
            fees: Cow::Borrowed(&self.fees),
            tick: self.tick.value(),
            tick_spacing: self.tick_spacing,
            ticks: Cow::Borrowed(self.ticks.ticks()),
            gas_costs: self.gas_costs,
        }
        .serialize(serializer)
    }
}

impl fmt::Debug for UniswapV4State {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("UniswapV4State")
            .field("liquidity", &self.liquidity)
            .field("sqrt_price", &self.sqrt_price)
            .field("fees", &self.fees)
            .field("tick", &self.tick)
            .field("tick_spacing", &self.tick_spacing)
            .field("gas_costs", &self.gas_costs)
            .field("pending_overrides", &self.pending_overrides.is_some())
            .field("carried_storage", &self.carried_storage.is_some())
            .finish_non_exhaustive()
    }
}

impl PartialEq for UniswapV4State {
    fn eq(&self, other: &Self) -> bool {
        match (&self.hook, &other.hook) {
            (Some(a), Some(b)) => a.is_equal(&**b),
            (None, None) => true,
            _ => false,
        }
    }
}

impl Eq for UniswapV4State {}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct UniswapV4Fees {
    // Protocol fees in the zero for one direction
    pub zero_for_one: u32,
    // Protocol fees in the one for zero direction
    pub one_for_zero: u32,
    // Liquidity providers fees
    pub lp_fee: u32,
}

impl UniswapV4Fees {
    pub fn new(zero_for_one: u32, one_for_zero: u32, lp_fee: u32) -> Self {
        Self { zero_for_one, one_for_zero, lp_fee }
    }

    fn calculate_swap_fees_pips(
        &self,
        zero_for_one: bool,
        lp_fee_override: Option<u32>,
    ) -> Result<u32, SimulationError> {
        let protocol_fee = if zero_for_one { self.zero_for_one } else { self.one_for_zero };
        let lp_fee = lp_fee_override.unwrap_or_else(|| {
            // If a protocol has dynamic fees,
            if is_dynamic(self.lp_fee) {
                0
            } else {
                self.lp_fee
            }
        });

        // UniswapV4 formula: protocolFee + lpFee - (protocolFee * lpFee / 1_000_000)
        // Source: https://raw.githubusercontent.com/Uniswap/v4-core/main/src/libraries/ProtocolFeeLibrary.sol
        // This accounts for the fact that protocol fee is taken first, then LP fee applies to
        // remainder
        let overlap = u64::from(protocol_fee) * u64::from(lp_fee) / 1_000_000;
        u32::try_from(u64::from(protocol_fee) + u64::from(lp_fee) - overlap).map_err(|e| {
            SimulationError::InvalidInput(
                format!("swap fee for protocol fee {protocol_fee} and lp fee {lp_fee}: {e}"),
                None,
            )
        })
    }
}

impl UniswapV4State {
    /// Creates a new `UniswapV4State` with specified values.
    pub fn new(
        liquidity: u128,
        sqrt_price: U256,
        fees: UniswapV4Fees,
        tick: i32,
        tick_spacing: i32,
        ticks: Vec<TickInfo>,
    ) -> Result<Self, SimulationError> {
        let tick_spacing_u16 = tick_spacing
            .try_into()
            .map_err(|_out_of_range| {
                // even though it's given as int24, tick_spacing must be positive, see here:
                // https://github.com/Uniswap/v4-core/blob/a22414e4d7c0d0b0765827fe0a6c20dfd7f96291/src/libraries/TickMath.sol#L25-L28
                SimulationError::FatalError(format!(
                    "tick_spacing {} must be positive (int24 -> u16 conversion failed)",
                    tick_spacing
                ))
            })?;
        let tick_list = TickList::from(tick_spacing_u16, ticks)?;
        Ok(UniswapV4State {
            liquidity,
            sqrt_price,
            fees,
            tick: tick.into(),
            ticks: Arc::new(tick_list),
            tick_spacing,
            gas_costs: SwapGasCosts::UNISWAP_V4,
            hook: None,
            pending_overrides: None,
            carried_storage: None,
            step_cache: SwapStepCache::default(),
            pool_slots: Arc::default(),
        })
    }

    /// The pool's square-root price and current tick.
    pub(crate) fn price_and_tick(&self) -> (U256, i32) {
        (self.sqrt_price, self.tick.value())
    }

    pub fn pending_overrides(&self) -> Option<&PendingOverrides> {
        self.pending_overrides.as_deref()
    }

    /// Prices swaps with `gas_costs` instead of the Uniswap V4 costs `new` sets.
    pub fn set_gas_costs(&mut self, gas_costs: SwapGasCosts) {
        self.gas_costs = gas_costs;
        self.step_cache = SwapStepCache::default();
    }

    /// A clone of this state with the final price, tick and liquidity of a swap, and an empty
    /// step cache.
    fn clone_post_swap(&self, sqrt_price: U256, tick: PoolTick, liquidity: u128) -> Self {
        let mut state = self.clone();
        state.sqrt_price = sqrt_price;
        state.tick = tick;
        state.liquidity = liquidity;
        state.step_cache = SwapStepCache::default();
        state
    }

    /// The slot of this pool's `Pool.State` in the PoolManager (v4-core `StateLibrary`).
    fn pool_state_slot(hook: Address, context: &StateContext) -> U256 {
        let key = (
            context.currency_0,
            context.currency_1,
            U256::from(context.fees.lp_fee),
            I256::unchecked_from(context.tick_spacing),
            hook,
        );
        mapping_slot(keccak256(key.abi_encode()), POOLS_SLOT)
    }

    /// A copy of this state with the price, liquidity and ticks a hook wrote to the PoolManager's
    /// `writes` for the pool at `pool_slot` (its `slot0`, liquidity, `ticks` and `tickBitmap`), or
    /// `None` if it changed none of them.
    fn with_pool_writes(
        &self,
        pool_slot: U256,
        writes: Option<&HashMap<U256, U256>>,
    ) -> Result<Option<Self>, SimulationError> {
        let Some(writes) = writes else { return Ok(None) };
        let read = |slot: U256| writes.get(&slot).copied();
        // v4-core `Slot0`: the price in bits 0..160, the int24 tick in bits 160..184.
        let slot0 = read(pool_slot)
            .map(|w| {
                let tick = ((w >> 160usize).wrapping_to::<u32>() << 8).cast_signed() >> 8;
                (w & ((U256::from(1u8) << 160usize) - U256::from(1u8)), tick)
            })
            .filter(|&(sqrt_price, _)| sqrt_price != self.sqrt_price);
        let tick_slot =
            |tick: i32| mapping_slot(I256::unchecked_from(tick), pool_slot + TICKS_OFFSET);
        let net = |w: U256| {
            (w >> 128usize)
                .to::<u128>()
                .cast_signed()
        };
        let tick_net = |tick: i32| read(tick_slot(tick)).map(net);
        let liquidity = read(pool_slot + LIQUIDITY_OFFSET).map(|w| w.wrapping_to::<u128>());
        let spacing = self.tick_spacing;
        let all_slots = || {
            let words = (MIN_TICK.div_euclid(spacing) >> 8)..=(MAX_TICK.div_euclid(spacing) >> 8);
            let word_slots = words
                .map(|word| {
                    let slot =
                        mapping_slot(I256::unchecked_from(word), pool_slot + TICK_BITMAP_OFFSET);
                    (slot, word)
                })
                .collect();
            let tick_slots = self
                .ticks
                .ticks()
                .iter()
                .map(|t| (tick_slot(t.index), t.index))
                .collect();
            (pool_slot, word_slots, tick_slots, Arc::clone(&self.ticks))
        };
        let cached = self.pool_slots.get_or_init(all_slots);
        let uncached;
        let (_, word_slots, tick_slots, cached_ticks) = if cached.0 == pool_slot {
            cached
        } else {
            uncached = all_slots();
            &uncached
        };
        // The state's ticks the hook wrote: found by slot among the ticks the cache knows, and
        // hashed for the ticks the state gained since the cache was built.
        let mut known = cached_ticks
            .ticks()
            .iter()
            .map(|t| t.index)
            .peekable();
        let gained = self
            .ticks
            .ticks()
            .iter()
            .map(|t| t.index)
            .filter(|&tick| {
                while known.next_if(|&k| k < tick).is_some() {}
                known.peek() != Some(&tick)
            });
        let mut ticks: Vec<(i32, i128)> = writes
            .iter()
            .filter_map(|(slot, &w)| Some((*tick_slots.get(slot)?, net(w))))
            .filter(|&(tick, _)| {
                self.ticks
                    .ticks()
                    .binary_search_by_key(&tick, |t| t.index)
                    .is_ok()
            })
            .chain(gained.filter_map(|tick| Some((tick, tick_net(tick)?))))
            .collect();
        // Ticks the hook initialized are set bits of the bitmap words it wrote.
        let mut words: Vec<(i32, U256)> = writes
            .iter()
            .filter_map(|(slot, &bits)| Some((*word_slots.get(slot)?, bits)))
            .collect();
        words.sort_unstable_by_key(|&(word, _)| word);
        for (word, bits) in words {
            for bit in (0..256u16).filter(|&bit| bits.bit(usize::from(bit))) {
                let tick = ((word << 8) + i32::from(bit)) * spacing;
                ticks.extend(tick_net(tick).map(|net| (tick, net)));
            }
        }
        if slot0.is_none() && liquidity.is_none_or(|l| l == self.liquidity) && ticks.is_empty() {
            return Ok(None);
        }
        let mut state = self.clone();
        if let Some((sqrt_price, tick)) = slot0 {
            state.sqrt_price = sqrt_price;
            state.tick = tick.into();
        }
        state.liquidity = liquidity.unwrap_or(self.liquidity);
        for (index, net) in ticks {
            Arc::make_mut(&mut state.ticks).set_tick_liquidity(index, net)?;
        }
        state.step_cache = SwapStepCache::default();
        Ok(Some(state))
    }

    /// Swaps natively. With `fee_accrual`, also records the fees the swap accrues the way
    /// `Pool.swap` accounts them, which needs every step, so the step cache is not used.
    fn swap(
        &self,
        zero_for_one: bool,
        amount_specified: I256,
        sqrt_price_limit: Option<U256>,
        lp_fee_override: Option<u32>,
        mut fee_accrual: Option<&mut SwapFeeAccrual>,
    ) -> Result<SwapResults, SimulationError> {
        // v4-core's `Pool.swap` returns the zero delta at once on a zero amount, before its price
        // checks and its loop, which is what a hook that took the whole input leaves the pool leg
        // with.
        if amount_specified == I256::ZERO {
            return Ok(SwapResults {
                amount_calculated: I256::ZERO,
                amount_specified: I256::ZERO,
                amount_remaining: I256::ZERO,
                sqrt_price: self.sqrt_price,
                liquidity: self.liquidity,
                tick: self.tick.clone(),
                gas_used: U256::from(3_000), // baseline gas cost for no-op swap
            });
        }

        if self.lacks_liquidity() {
            return Err(SimulationError::RecoverableError("No liquidity".to_string()));
        }
        let hook_swaps_from_empty_range = self.hook_swaps_from_empty_range();
        let price_limit = if let Some(limit) = sqrt_price_limit {
            limit
        } else if zero_for_one {
            safe_add_u256(MIN_SQRT_RATIO, U256::from(1u64))?
        } else {
            safe_sub_u256(MAX_SQRT_RATIO, U256::from(1u64))?
        };

        let price_limit_valid = if zero_for_one {
            price_limit > MIN_SQRT_RATIO && price_limit < self.sqrt_price
        } else {
            price_limit < MAX_SQRT_RATIO && price_limit > self.sqrt_price
        };
        if !price_limit_valid {
            return Err(SimulationError::InvalidInput("Price limit out of range".into(), None));
        }

        let exact_input = amount_specified < I256::ZERO;

        let mut state = SwapState {
            amount_remaining: amount_specified,
            amount_calculated: I256::ZERO,
            sqrt_price: self.sqrt_price,
            tick: self.tick.value().into(),
            liquidity: self.liquidity,
        };
        let mut gas_used = U256::from(self.gas_costs.base);

        // A hook's fee override holds for one swap only, so those swaps neither use nor add to the
        // step cache. Only exact-input swaps use the step cache, which finds a step by its input
        // and optional price limit.
        let cache_key = if exact_input && lp_fee_override.is_none() && fee_accrual.is_none() {
            let fee_pips = self
                .fees
                .calculate_swap_fees_pips(zero_for_one, None)?;
            StepCacheKey::new(
                self.sqrt_price,
                state.tick.value(),
                self.liquidity,
                fee_pips,
                gas_used,
            )
        } else {
            None
        };
        let mut cache_run = StepCacheRun::new(
            &self.step_cache,
            zero_for_one,
            cache_key,
            amount_specified.unsigned_abs(),
            sqrt_price_limit,
        );
        if let Some(progress) = cache_run.apply_cached_progress(&mut state) {
            gas_used = progress.gas;
        }

        while state.amount_remaining != I256::ZERO && state.sqrt_price != price_limit {
            let (mut next_tick, next_tick_info) = match self
                .ticks
                .next_initialized_tick_within_one_word(state.tick.value(), zero_for_one)
            {
                Ok((tick, info)) => {
                    gas_used =
                        safe_add_u256(gas_used, U256::from(self.gas_costs.per_bitmap_lookup))?;
                    (tick, info)
                }
                Err(tick_err) => match tick_err.kind {
                    // Past the last initialized tick, v4-core's step loop goes on through the
                    // empty range to the price limit, swapping nothing more; a hook that follows
                    // v4 there then judges the outcome.
                    TickListErrorKind::TicksExeeded if hook_swaps_from_empty_range => {
                        (if zero_for_one { MIN_TICK } else { MAX_TICK }, None)
                    }
                    TickListErrorKind::TicksExeeded => {
                        let new_state = self.clone_post_swap(
                            state.sqrt_price,
                            state.tick.clone(),
                            state.liquidity,
                        );
                        return Err(SimulationError::InvalidInput(
                            "Ticks exceeded".into(),
                            Some(GetAmountOutResult::new(
                                u256_to_biguint(state.amount_calculated.abs().into_raw()),
                                u256_to_biguint(gas_used),
                                Box::new(new_state),
                            )),
                        ));
                    }
                    TickListErrorKind::BelowSmallest | TickListErrorKind::AtOrAboveLargest => {
                        return Err(SimulationError::FatalError("Unknown error".to_string()))
                    }
                },
            };

            next_tick = next_tick.clamp(MIN_TICK, MAX_TICK);

            let sqrt_price_next = match next_tick_info {
                Some(info) => info.sqrt_price,
                None => get_sqrt_ratio_at_tick_cached(next_tick)?,
            };
            let fee_pips = self
                .fees
                .calculate_swap_fees_pips(zero_for_one, lp_fee_override)?;

            let sqrt_price_start = state.sqrt_price;
            let sqrt_price_target =
                UniswapV4State::get_sqrt_ratio_target(sqrt_price_next, price_limit, zero_for_one);
            let SwapStepResult { sqrt_price, amount_in_with_fee, amount_out } =
                swap_math::compute_swap_step(
                    state.sqrt_price,
                    sqrt_price_target,
                    state.liquidity,
                    // The core univ4 swap logic assumes that if the amount is > 0 it's exact in,
                    // and if it's < 0 it's exact out. The compute_swap_step
                    // assumes the opposite (it's like that for univ3).
                    -state.amount_remaining,
                    fee_pips,
                )?;
            state.sqrt_price = sqrt_price;

            let step = StepComputation {
                sqrt_price_start,
                tick_next: next_tick,
                sqrt_price_next,
                amount_in_with_fee,
                amount_out,
            };
            if exact_input {
                state.amount_remaining +=
                    I256::checked_from_sign_and_abs(Sign::Positive, step.amount_in_with_fee)
                        .unwrap();
                state.amount_calculated -=
                    I256::checked_from_sign_and_abs(Sign::Positive, step.amount_out).unwrap();
            } else {
                state.amount_remaining -=
                    I256::checked_from_sign_and_abs(Sign::Positive, step.amount_out).unwrap();
                state.amount_calculated +=
                    I256::checked_from_sign_and_abs(Sign::Positive, step.amount_in_with_fee)
                        .unwrap();
            }
            if let Some(accrual) = fee_accrual.as_deref_mut() {
                let stopped_short = exact_input && state.sqrt_price != sqrt_price_target;
                let fee =
                    step_fee(&step, state.sqrt_price, state.liquidity, stopped_short, fee_pips)?;
                let protocol_fee =
                    if zero_for_one { self.fees.zero_for_one } else { self.fees.one_for_zero };
                accrue_step_fee(accrual, &step, fee, (fee_pips, protocol_fee), state.liquidity);
            }
            if state.sqrt_price == step.sqrt_price_next {
                if let Some(info) = next_tick_info {
                    if let Some(accrual) = fee_accrual.as_deref_mut() {
                        accrual
                            .crossed_ticks
                            .push((step.tick_next, accrual.fee_growth));
                    }
                    state.liquidity =
                        info.liquidity_after_crossing(state.liquidity, zero_for_one)?;
                    gas_used = safe_add_u256(gas_used, U256::from(self.gas_costs.per_tick))?;
                }
                state.tick =
                    PoolTick::from(if zero_for_one { step.tick_next - 1 } else { step.tick_next });
            } else if state.sqrt_price != step.sqrt_price_start {
                state.tick = PoolTick::at_sqrt_price(state.sqrt_price)?;
            }
            cache_run.cache_progress(&step, &state, gas_used);
        }

        Ok(SwapResults {
            amount_calculated: state.amount_calculated,
            amount_specified,
            amount_remaining: state.amount_remaining,
            sqrt_price: state.sqrt_price,
            liquidity: state.liquidity,
            tick: state.tick,
            gas_used: safe_add_u256(gas_used, U256::from(self.gas_costs.settlement))?,
        })
    }

    pub fn set_hook_handler(&mut self, handler: Box<dyn HookHandler>) {
        self.hook = Some(handler);
    }

    fn get_sqrt_ratio_target(
        sqrt_price_next: U256,
        sqrt_price_limit: U256,
        zero_for_one: bool,
    ) -> U256 {
        let cond1 = if zero_for_one {
            sqrt_price_next < sqrt_price_limit
        } else {
            sqrt_price_next > sqrt_price_limit
        };

        if cond1 {
            sqrt_price_limit
        } else {
            sqrt_price_next
        }
    }

    fn find_limits_experimentally(
        &self,
        token_in: &Bytes,
        token_out: &Bytes,
    ) -> (BigUint, BigUint) {
        let (token_in_obj, token_out_obj) = limit_probe_tokens(token_in, token_out);
        self.find_max_amount(&token_in_obj, &token_out_obj)
    }

    /// Finds max amount by performing exponential search.
    ///
    /// Reasoning:
    /// - get_amount_out(I256::MAX) will almost always fail, so this will waste time checking values
    ///   unrealistically high.
    /// - If you were to start binary search from 1 to 10^76, you'd need hundreds of iterations.
    ///
    /// More about exponential search: https://en.wikipedia.org/wiki/Exponential_search
    ///
    /// # Returns
    ///
    /// Returns a tuple containing the max amount in and max amount out respectively.
    fn find_max_amount(&self, token_in: &Token, token_out: &Token) -> (BigUint, BigUint) {
        let mut low = BigUint::from(1u64);

        // The max you can swap on a USV4 is I256::MAX is 5.7e76, since input amount is I256.
        // So start with something much smaller to search for a reasonable upper bound.
        let mut high = BigUint::from(10u64).pow(18); // 1 ether in wei
        let mut last_successful_amount_in = BigUint::from(1u64);
        let mut last_successful_amount_out = BigUint::from(0u64);

        // First, find an upper bound where the swap fails using exponential search.
        // Save and return both the amount in and amount out.
        while let Ok(result) = self.get_amount_out(high.clone(), token_in, token_out) {
            // We haven't found the upper bound yet, increase the attempted upper bound
            // by order of magnitude and store the last success as the lower bound.
            low = last_successful_amount_in.clone();
            last_successful_amount_in = high.clone();
            last_successful_amount_out = result.amount;
            high *= BigUint::from(10u64);

            // Stop if we're getting too large for I256 (about 10^75)
            if high > BigUint::from(10u64).pow(75) {
                return (last_successful_amount_in, last_successful_amount_out);
            }
        }

        // Use binary search to narrow down value between low and high
        while &high - &low > BigUint::from(1u64) {
            let mid = (&low + &high) / BigUint::from(2u64);

            match self.get_amount_out(mid.clone(), token_in, token_out) {
                Ok(result) => {
                    last_successful_amount_in = mid.clone();
                    last_successful_amount_out = result.amount;
                    low = mid;
                }
                Err(_) => {
                    high = mid;
                }
            }
        }

        (last_successful_amount_in, last_successful_amount_out)
    }

    /// The total swap fee in pips an exact-input swap in the direction given by `zero_for_one`
    /// pays the pool when its hook returns `lp_fee_override` (`None`: the pool's own LP fee).
    ///
    /// Fails if the protocol and LP fee combine to more than a `u32`.
    pub(crate) fn swap_fee_pips(
        &self,
        zero_for_one: bool,
        lp_fee_override: Option<u32>,
    ) -> Result<u32, SimulationError> {
        self.fees
            .calculate_swap_fees_pips(zero_for_one, lp_fee_override)
    }

    /// The swap of the hook's [`HookHandler::max_amount_in`] in the direction given by
    /// `zero_for_one`, when a price query's `amount_in` reaches it: a hook that bounds what
    /// settles (a price range it reverts outside) refuses the larger swap on chain, so the query
    /// stops at the bound. `None` when there is no hook, the hook states no bound, or `amount_in`
    /// is below it.
    ///
    /// Fails with `InvalidInput` when the bound is zero: the hook lets nothing through in that
    /// direction.
    fn hook_input_bound(
        &self,
        zero_for_one: bool,
        amount_in: &U256,
    ) -> Result<Option<(U256, SwapResults)>, SimulationError> {
        let Some(hook) = &self.hook else { return Ok(None) };
        let Some(bound) = hook.max_amount_in(self, zero_for_one)? else { return Ok(None) };
        // At the bound itself the query's own walk can be past the edge too: a swap down from the
        // lowest edge crosses the empty range below it without using any input, so its price is
        // not the bounded swap's.
        if *amount_in < bound {
            return Ok(None);
        }
        if bound.is_zero() {
            return Err(SimulationError::InvalidInput(
                format!("hook {} lets no input through in this direction", hook.address()),
                None,
            ));
        }
        let amount_specified = I256::try_from(bound).map_err(|e| {
            SimulationError::FatalError(format!("hook bound {bound} does not fit an int256: {e}"))
        })?;
        let result = self.swap(zero_for_one, -amount_specified, None, None, None)?;
        Ok(Some((bound, result)))
    }

    /// The exact input that moves the pool's price from where it is to `sqrt_price_target` in
    /// the direction given by `zero_for_one`, at the LP fee `lp_fee_override` (`None`: the pool's
    /// own), the output of that input before any hook fee, and the active liquidity once the
    /// price is there.
    ///
    /// The walk takes v4's own swap steps (each ends at the next initialized tick or at the edge
    /// of the current tick-bitmap word) and sums each step's input rounded up with its fee
    /// rounded up, so the result is the input that brings the price exactly to the target; a
    /// swap at the target can absorb a little more without moving the price. A target the price
    /// is already at, or already past, needs no input and returns no output. The liquidity is the
    /// one a swap from the target continues with: where an initialized tick sits at the target,
    /// after crossing it, as v4's first step from that price does.
    ///
    /// Fails if a step's arithmetic fails, the walk leaves the tick range, or the input budget
    /// ([`PRICE_WALK_BUDGET`]) runs out before the target.
    pub(crate) fn amount_in_to_price(
        &self,
        zero_for_one: bool,
        sqrt_price_target: U256,
        lp_fee_override: Option<u32>,
    ) -> Result<PriceWalk, SimulationError> {
        let target_ahead = if zero_for_one {
            sqrt_price_target < self.sqrt_price
        } else {
            sqrt_price_target > self.sqrt_price
        };
        if !target_ahead {
            let liquidity = if self.sqrt_price == sqrt_price_target {
                self.liquidity_leaving_price(zero_for_one)?
            } else {
                self.liquidity
            };
            return Ok(PriceWalk { amount_in: U256::ZERO, liquidity, amount_out: U256::ZERO });
        }
        let result = self.swap(
            zero_for_one,
            -PRICE_WALK_BUDGET,
            Some(sqrt_price_target),
            lp_fee_override,
            None,
        )?;
        if result.sqrt_price != sqrt_price_target {
            return Err(SimulationError::FatalError(format!(
                "walking the price to {sqrt_price_target} used up the input budget at {}",
                result.sqrt_price
            )));
        }
        let consumed = PRICE_WALK_BUDGET + result.amount_remaining;
        Ok(PriceWalk {
            amount_in: consumed.into_raw(),
            liquidity: result.liquidity,
            // An exact-input swap reports its output as a negative amount calculated.
            amount_out: result.amount_calculated.unsigned_abs(),
        })
    }

    /// The active liquidity a swap in the direction given by `zero_for_one` continues with once
    /// it leaves the current price: v4's first step crosses an initialized tick that sits exactly
    /// at the current price (`zero_for_one` from that tick, or `!zero_for_one` from just below it
    /// after a downward cross) before the price moves. With no initialized tick there is nothing
    /// to cross, and the active liquidity stays.
    fn liquidity_leaving_price(&self, zero_for_one: bool) -> Result<u128, SimulationError> {
        // The tick list's search indexes its first and last tick, so it cannot run on an empty
        // list.
        if self.has_no_initialized_ticks() {
            return Ok(self.liquidity);
        }
        match self
            .ticks
            .next_initialized_tick_within_one_word(self.tick.value(), zero_for_one)
        {
            Ok((_, Some(info))) if info.sqrt_price == self.sqrt_price => {
                info.liquidity_after_crossing(self.liquidity, zero_for_one)
            }
            Ok(_) => Ok(self.liquidity),
            Err(tick_err) => match tick_err.kind {
                TickListErrorKind::TicksExeeded => Ok(self.liquidity),
                TickListErrorKind::BelowSmallest | TickListErrorKind::AtOrAboveLargest => {
                    Err(SimulationError::FatalError(format!(
                        "no tick to search from {} in the tick list",
                        self.tick.value()
                    )))
                }
            },
        }
    }

    /// Helper method to check if there are no initialized ticks in either direction
    fn has_no_initialized_ticks(&self) -> bool {
        !self.ticks.has_initialized_ticks()
    }

    /// Whether the pool's hook lets a swap start at zero active liquidity
    /// ([`HookHandler::swaps_from_empty_range`]).
    fn hook_swaps_from_empty_range(&self) -> bool {
        self.hook
            .as_ref()
            .is_some_and(|hook| hook.swaps_from_empty_range())
    }

    /// Whether the pool has nothing a swap could take up from its current price.
    ///
    /// On chain, v4-core's `Pool.swap` has no liquidity check: from a price outside every
    /// position its step loop moves through the empty range to the next initialized tick and
    /// takes up the liquidity there. The simulation treats zero active liquidity as empty unless
    /// the hook opts in ([`HookHandler::swaps_from_empty_range`]), because `get_limits` reports a
    /// zero limit at zero active liquidity unless the hook bounds the limits itself. With no
    /// initialized tick at all the pool is empty either way.
    fn lacks_liquidity(&self) -> bool {
        self.liquidity == 0 &&
            (!self.hook_swaps_from_empty_range() || self.has_no_initialized_ticks())
    }

    /// The pool's own spot buy price for `base` in units of `quote`: the amount of `quote` one
    /// `base` costs at the current price, marked up by the pool's swap fee at the LP fee
    /// `lp_fee_override` (`None`: the pool's own) and ignoring any hook fee.
    fn core_spot_price(
        &self,
        base: &Token,
        quote: &Token,
        lp_fee_override: Option<u32>,
    ) -> Result<f64, SimulationError> {
        let base_is_currency0 = base < quote;
        let fee_pips = self
            .fees
            .calculate_swap_fees_pips(base_is_currency0, lp_fee_override)?;
        let fee = fee_pips as f64 / 1_000_000.0;

        let price = if base_is_currency0 {
            sqrt_price_q96_to_f64(self.sqrt_price, base.decimals, quote.decimals)?
        } else {
            1.0f64 / sqrt_price_q96_to_f64(self.sqrt_price, quote.decimals, base.decimals)?
        };

        Ok(add_fee_markup(price, fee))
    }

    /// The share of a swap's output that the pool's hook keeps, as a fraction of one. `None`
    /// when the pool has no hook, or when its hook does not model its fee analytically and has
    /// to be simulated instead.
    ///
    /// Fails if the hook's fee or its conversion to `f64` fails.
    fn hook_fee_rate(&self, zero_for_one: bool) -> Result<Option<f64>, SimulationError> {
        let Some(hook) = &self.hook else { return Ok(None) };

        let probe = U256::from(10u64).pow(U256::from(HOOK_FEE_PROBE_EXP));
        let Some(fee) = hook.unspecified_fee_amount(probe, zero_for_one)? else {
            return Ok(None);
        };

        Ok(Some(u256_to_f64(fee)? / u256_to_f64(probe)?))
    }
}

/// The error `get_amount_out` reports for a hook call `stage` (`BeforeSwap`, `CheckSwapOutcome`,
/// `AfterSwap`) that failed with `error`: a hook's `InvalidInput` refuses this one swap and passes
/// through, and any other error means the hook cannot be simulated, which is fatal.
///
/// The pass-through holds for every hook. A native hook returns `InvalidInput` for an input its
/// contract reverts on. The generic VM hook returns it only from `coerce_error`
/// (`vm/utils.rs`) for a call that ran out of gas, which a smaller input can avoid, so a refused
/// amount does not stop consumers from simulating the pool.
///
/// `get_amount_out` does not call this for the `beforeSwap` of a hook that disables swaps
/// ([`HookHandler::swaps_enabled`]): that hook's refusal passes through as it is, so a pause can
/// report a `RecoverableError`.
fn hook_call_error(stage: &str, error: SimulationError) -> SimulationError {
    match error {
        SimulationError::InvalidInput(..) => error,
        e @ (SimulationError::FatalError(_) | SimulationError::RecoverableError(_)) => {
            SimulationError::FatalError(format!("{stage} hook simulation failed: {e:?}"))
        }
    }
}

/// The fee of a swap step as v4-core's `SwapMath.computeSwapStep` splits it from the step's input:
/// what remains above the input less fee when an exact-input step stops short of its target,
/// otherwise the input with fee less the input the price move needs. v3 splits a short step
/// differently, so this is not in the shared swap math.
fn step_fee(
    step: &StepComputation,
    sqrt_price_end: U256,
    liquidity: u128,
    stopped_short: bool,
    fee_pips: u32,
) -> Result<U256, SimulationError> {
    if stopped_short {
        let less_fee = mul_div(
            step.amount_in_with_fee,
            U256::from(FEE_PIPS_DENOMINATOR - fee_pips),
            U256::from(FEE_PIPS_DENOMINATOR),
        )?;
        return safe_sub_u256(step.amount_in_with_fee, less_fee);
    }
    let amount_in = if sqrt_price_end <= step.sqrt_price_start {
        get_amount0_delta(sqrt_price_end, step.sqrt_price_start, liquidity, true)?
    } else {
        get_amount1_delta(step.sqrt_price_start, sqrt_price_end, liquidity, true)?
    };
    safe_sub_u256(step.amount_in_with_fee, amount_in)
}

/// Adds a step's fee to `accrual` as `Pool.swap` does: the protocol takes its share of the step's
/// input first, and the rest grows the fee per unit of liquidity. The swap fee and the protocol
/// fee are in pips. The arithmetic wraps where `Pool.swap`'s is unchecked.
fn accrue_step_fee(
    accrual: &mut SwapFeeAccrual,
    step: &StepComputation,
    fee: U256,
    (swap_fee, protocol_fee): (u32, u32),
    liquidity: u128,
) {
    let mut lp_fee = fee;
    if protocol_fee > 0 {
        let to_protocol = if swap_fee == protocol_fee {
            fee
        } else {
            step.amount_in_with_fee
                .wrapping_mul(U256::from(protocol_fee)) /
                U256::from(FEE_PIPS_DENOMINATOR)
        };
        lp_fee = lp_fee.wrapping_sub(to_protocol);
        accrual.protocol_fee = accrual
            .protocol_fee
            .wrapping_add(to_protocol);
    }
    if liquidity > 0 {
        let growth = lp_fee.wrapping_mul(U256::from(1) << 128) / U256::from(liquidity);
        accrual.fee_growth = accrual.fee_growth.wrapping_add(growth);
    }
}

/// Tokens carrying only the addresses `get_limits` was given, for quoting a limit through
/// `get_amount_out`, which reads nothing of a token but its address.
fn limit_probe_tokens(token_in: &Bytes, token_out: &Bytes) -> (Token, Token) {
    (
        Token::new(token_in, "TOKEN_IN", 18, 0, &[Some(10_000)], Default::default(), 100),
        Token::new(token_out, "TOKEN_OUT", 18, 0, &[Some(10_000)], Default::default(), 100),
    )
}

#[typetag::serde]
impl ProtocolSim for UniswapV4State {
    /// Runs the hook of every quote and limit from this state under `overrides`, which must be
    /// [`PendingOverrides`].
    fn set_pending_overrides(
        &mut self,
        overrides: Arc<dyn Any + Send + Sync>,
    ) -> Result<(), SimulationError> {
        #[expect(
            clippy::map_err_ignore,
            reason = "the downcast error is the original `Arc<dyn Any>`, which has no message"
        )]
        let overrides = overrides
            .downcast::<PendingOverrides>()
            .map_err(|_| {
                SimulationError::FatalError(
                    "Uniswap V4 pending overrides must be `PendingOverrides`".to_string(),
                )
            })?;
        if let Some(hook) = &mut self.hook {
            hook.set_pending_overrides(Arc::clone(&overrides));
        }
        self.pending_overrides = Some(overrides);
        Ok(())
    }

    // Not possible to implement correctly with the current interface because we need to know the
    // swap direction.
    #[expect(
        clippy::todo,
        reason = "fee() returns no error and the trait documents the panic for asymmetric fees"
    )]
    fn fee(&self) -> f64 {
        todo!()
    }

    fn spot_price(&self, base: &Token, quote: &Token) -> Result<f64, SimulationError> {
        if let Some(hook) = &self.hook {
            // Buying `base` means selling `quote` into the pool, so the hook sees a swap whose
            // input is `quote` and whose output is `base`. A hook that states the fees of that
            // swap is priced from them: the pool's buy price at the LP fee the hook sets, marked
            // up by the hook's own rate. A hook that prices its cut of the output analytically
            // is priced the same way at the pool's own LP fee.
            let analytic = match hook.spot_fees(quote < base)? {
                Some(fees) => Some((
                    fees.lp_fee_override,
                    f64::from(fees.hook_fee_pips) / f64::from(FEE_PIPS_DENOMINATOR),
                )),
                None => self
                    .hook_fee_rate(quote < base)?
                    .map(|rate| (None, rate)),
            };
            if let Some((lp_fee_override, rate)) = analytic {
                if rate >= 1.0 {
                    return Err(SimulationError::FatalError(format!(
                        "Hook {} keeps {rate} of the swap, leaving no price to quote",
                        hook.address()
                    )));
                }
                let core = self.core_spot_price(base, quote, lp_fee_override)?;
                return Ok(add_fee_markup(core, rate));
            }

            match hook.spot_price(base, quote) {
                Ok(price) => return Ok(price),
                Err(SimulationError::RecoverableError(_)) => {
                    // Buying `base` sells `quote` into the pool, so the slope of two small buys,
                    // in `quote` paid per `base` received, is the buy price marked up by every fee
                    // the swap pays, the pool's and the hook's alike, as `core_spot_price` with
                    // `add_fee_markup` returns. A constant per-swap take cancels out of the slope.

                    // Size the buys from a sale of about 0.01 `base`, not from the pool's price,
                    // which a hook that runs the swap itself (EulerSwap) leaves stale. Both legs
                    // get at least 1e6 raw units so the 1% step is not lost to rounding.
                    let min_amount = BigUint::from(1_000_000u64);
                    let base_amount =
                        (BigUint::from(10u64).pow(base.decimals) / 100u64).max(min_amount.clone());
                    let x1 = self
                        .get_amount_out(base_amount, base, quote)?
                        .amount
                        .max(min_amount);
                    let dx = &x1 / 100u64;
                    let x2 = &x1 + &dx;

                    let y1 = self
                        .get_amount_out(x1.clone(), quote, base)?
                        .amount;
                    let y2 = self
                        .get_amount_out(x2.clone(), quote, base)?
                        .amount;

                    let dy = y2.checked_sub(&y1).ok_or_else(|| {
                        SimulationError::FatalError(
                            "Cannot calculate spot price: y2 < y1".to_string(),
                        )
                    })?;
                    if dy.is_zero() {
                        return Err(SimulationError::RecoverableError(format!(
                            "Cannot calculate spot price: buying with {x1} and {x2} of {} \
                             returned the same {y1} of {}",
                            quote.symbol, base.symbol
                        )));
                    }

                    let to_f64 = |value: &BigUint| {
                        value.to_f64().ok_or_else(|| {
                            SimulationError::FatalError(format!("Failed to convert {value} to f64"))
                        })
                    };
                    let token_correction =
                        10f64.powi(decimals_exponent(base.decimals, quote.decimals)?);

                    return Ok(to_f64(&dx)? / to_f64(&dy)? * token_correction);
                }
                Err(e) => return Err(e),
            }
        }

        self.core_spot_price(base, quote, None)
    }

    fn get_amount_out(
        &self,
        amount_in: BigUint,
        token_in: &Token,
        token_out: &Token,
    ) -> Result<GetAmountOutResult, SimulationError> {
        let zero_for_one = token_in < token_out;
        let amount_specified =
            I256::checked_from_sign_and_abs(Sign::Negative, biguint_to_uint(&amount_in)?)
                .ok_or_else(|| {
                    SimulationError::InvalidInput("I256 overflow: amount_in".to_string(), None)
                })?;

        let mut amount_to_swap = amount_specified;
        let mut lp_fee_override: Option<u32> = None;
        let mut before_swap_gas = 0u64;
        let mut after_swap_gas = 0u64;
        let mut before_swap_delta = BeforeSwapDelta(I256::ZERO);
        let mut storage_overwrites = None;
        let mut transient_storage = None;

        let token_in_address = Address::from_slice(&token_in.address);
        let token_out_address = Address::from_slice(&token_out.address);

        let state_context = StateContext {
            currency_0: if zero_for_one { token_in_address } else { token_out_address },
            currency_1: if zero_for_one { token_out_address } else { token_in_address },
            fees: self.fees.clone(),
            tick_spacing: self.tick_spacing,
            sqrt_price_x96: self.sqrt_price,
            tick: self.tick.value(),
        };

        // The hooks must see the limit an executed swap sends: the full price range, like the
        // default `swap` applies. A hook that fills only up to the taker's limit would otherwise
        // fill nothing in simulation and everything on chain.
        let sqrt_price_limit = if zero_for_one {
            safe_add_u256(MIN_SQRT_RATIO, U256::from(1u64))?
        } else {
            safe_sub_u256(MAX_SQRT_RATIO, U256::from(1u64))?
        };
        let swap_params =
            SwapParams { zero_for_one, amount_specified: amount_to_swap, sqrt_price_limit };

        // Check if hook is set and has before_swap permissions
        if let Some(ref hook) = self.hook {
            if hook.has_permission(HookOptions::BeforeSwap) {
                let before_swap_params = BeforeSwapParameters {
                    context: state_context.clone(),
                    sender: *EXTERNAL_ACCOUNT,
                    swap_params: swap_params.clone(),
                    hook_data: Bytes::new(),
                };

                let before_swap_result = hook
                    .before_swap(before_swap_params, self.carried_storage.as_deref().cloned(), None)
                    .map_err(|e| {
                        if hook.swaps_enabled() {
                            hook_call_error("BeforeSwap", e)
                        } else {
                            e
                        }
                    })?;

                before_swap_gas = before_swap_result.gas_estimate;
                before_swap_delta = before_swap_result.result.amount_delta;
                storage_overwrites = Some(before_swap_result.result.overwrites);
                // On chain, beforeSwap and afterSwap run in one transaction, so afterSwap can read
                // what beforeSwap stored with TSTORE.
                transient_storage = Some(
                    before_swap_result
                        .result
                        .transient_storage,
                );

                // Convert amountDelta to amountToSwap as per Uniswap V4 spec
                // See: https://github.com/Uniswap/v4-core/blob/main/src/libraries/Hooks.sol#L270
                if before_swap_delta.as_i256() != I256::ZERO {
                    amount_to_swap += I256::from(before_swap_delta.get_specified_delta());
                    if amount_to_swap > I256::ZERO {
                        return Err(SimulationError::FatalError(
                            "Hook delta exceeds swap amount".into(),
                        ));
                    }
                }

                // Set LP fee override if provided by hook
                // The fee returned by beforeSwap may have the override flag (bit 22) set,
                // which needs to be removed before using the fee value.
                // See: https://github.com/Uniswap/v4-core/blob/main/src/libraries/LPFeeLibrary.sol
                let hook_fee = before_swap_result
                    .result
                    .fee
                    .to::<u32>();
                if hook_fee != 0 {
                    // Remove the override flag (bit 22) as per LPFeeLibrary.sol
                    let cleaned_fee = lp_fee::remove_override_flag(hook_fee);

                    // Validate the fee doesn't exceed MAX_LP_FEE (1,000,000 pips = 100%)
                    if !lp_fee::is_valid(cleaned_fee) {
                        return Err(SimulationError::FatalError(format!(
                            "LP fee override {} exceeds maximum {} pips",
                            cleaned_fee,
                            lp_fee::MAX_LP_FEE
                        )));
                    }

                    lp_fee_override = Some(cleaned_fee);
                }
            }
        }

        // A hook run in the VM reads and writes the pool in the PoolManager's storage: the swap
        // starts from the pool its beforeSwap leaves, its afterSwap sees the pool the swap leaves.
        let manager_and_pool_slot = self.hook.as_ref().and_then(|hook| {
            if !hook.has_permission(HookOptions::BeforeSwap) &&
                !hook.has_permission(HookOptions::AfterSwap)
            {
                return None;
            }
            Some((hook.pool_manager()?, Self::pool_state_slot(hook.address(), &state_context)))
        });
        let patched = match (manager_and_pool_slot, &storage_overwrites) {
            (Some((manager, pool_slot)), Some(writes)) => {
                self.with_pool_writes(pool_slot, writes.get(&manager))?
            }
            _ => None,
        };
        let pool = patched.as_ref().unwrap_or(self);
        // The hook's later calls run on the storage the previous quote carried, under the writes
        // of this one.
        if let Some(carried) = &self.carried_storage {
            let mut storage = (**carried).clone();
            for (address, slots) in storage_overwrites
                .take()
                .unwrap_or_default()
            {
                storage
                    .entry(address)
                    .or_default()
                    .extend(slots);
            }
            storage_overwrites = Some(storage);
        }

        // Perform the swap with potential hook modifications
        let mut fee_accrual = self
            .hook
            .as_ref()
            .filter(|hook| {
                hook.has_permission(HookOptions::AfterSwap) && hook.needs_swap_fee_accrual()
            })
            .map(|_| SwapFeeAccrual::default());
        let result =
            pool.swap(zero_for_one, amount_to_swap, None, lp_fee_override, fee_accrual.as_mut())?;
        let mut new_state =
            pool.clone_post_swap(result.sqrt_price, result.tick.clone(), result.liquidity);

        if let Some(hook) = &self.hook {
            hook.check_swap_outcome(
                zero_for_one,
                &SwapOutcome {
                    sqrt_price_x96: result.sqrt_price,
                    amount_unfilled: result.amount_remaining.unsigned_abs(),
                },
            )
            .map_err(|e| hook_call_error("CheckSwapOutcome", e))?;
        }

        // A hook whose own storage the swap changed (an observation, a consumed inventory) prices
        // the next swap of a route from the state it leaves. It is taken here, while the context
        // and the swap's parameters are still ours, and a refusal further on drops it with the
        // swap.
        let next_hook = self
            .hook
            .as_ref()
            .map_or(Ok(None), |hook| hook.handler_after_swap(&state_context, &swap_params))
            .map_err(|e| hook_call_error("HandlerAfterSwap", e))?;

        let mut swap_delta = BalanceDelta::from_swap_result(
            result.amount_specified - result.amount_remaining,
            result.amount_calculated,
            zero_for_one,
        );

        // Get deltas (change in the specified/given and unspecified/computed token balances after
        // calling before swap)
        let hook_delta_specified = before_swap_delta.get_specified_delta();
        let mut hook_delta_unspecified = before_swap_delta.get_unspecified_delta();

        if let Some(ref hook) = self.hook {
            let after_swap_params = AfterSwapParameters {
                context: state_context,
                sender: *EXTERNAL_ACCOUNT,
                swap_params,
                delta: swap_delta,
                hook_data: Bytes::new(),
                pool_after_swap: PoolAfterSwap {
                    sqrt_price: result.sqrt_price,
                    tick: result.tick.value(),
                    liquidity: result.liquidity,
                    fees: fee_accrual,
                },
            };
            if hook.has_permission(HookOptions::AfterSwap) {
                let (after_swap_result, writes) = hook
                    .after_swap_with_writes(
                        after_swap_params,
                        &mut storage_overwrites,
                        transient_storage,
                    )
                    .map_err(|e| hook_call_error("AfterSwap", e))?;
                if let Some((manager, pool_slot)) = manager_and_pool_slot {
                    if let Some(state) =
                        new_state.with_pool_writes(pool_slot, writes.get(&manager))?
                    {
                        new_state = state;
                    }
                }
                for (address, slots) in writes {
                    storage_overwrites
                        .get_or_insert_default()
                        .entry(address)
                        .or_default()
                        .extend(slots);
                }
                after_swap_gas = after_swap_result.gas_estimate;
                // Hooks.sol calls afterSwap whenever AFTER_SWAP_FLAG is set, but only parses the
                // returned delta when AFTER_SWAP_RETURNS_DELTA_FLAG is set too. Without that
                // permission the PoolManager discards the return value, so the hook still costs
                // gas but cannot move the swapper's balance.
                if hook.has_permission(HookOptions::AfterSwapReturnsDelta) {
                    hook_delta_unspecified += after_swap_result.result;
                }
            } else if let Some(storage) = &mut storage_overwrites {
                // Without afterSwap, nothing else writes the pool the swap leaves to the storage
                // the next quote's hook calls run on.
                hook.store_pool_after_swap(storage, &after_swap_params)
                    .map_err(|e| hook_call_error("StorePoolAfterSwap", e))?;
            }
        }

        // Replicates the behaviour of the Hooks library wrapper of the afterSwap method:
        // https://github.com/Uniswap/v4-core/blob/59d3ecf53afa9264a16bba0e38f4c5d2231f80bc/src/libraries/Hooks.sol
        if (hook_delta_specified != I128::ZERO) || (hook_delta_unspecified != I128::ZERO) {
            let hook_delta = if (amount_specified < I256::ZERO) == zero_for_one {
                BalanceDelta::new(hook_delta_specified, hook_delta_unspecified)
            } else {
                BalanceDelta::new(hook_delta_unspecified, hook_delta_specified)
            };
            // This is a BalanceDelta subtraction
            swap_delta = swap_delta - hook_delta
        }

        let amount_out = if (amount_specified < I256::ZERO) == zero_for_one {
            swap_delta.amount1()
        } else {
            swap_delta.amount0()
        };

        trace!(?amount_in, ?token_in, ?token_out, ?zero_for_one, ?result, "V4 SWAP");
        if let Some(next_hook) = next_hook {
            new_state.hook = Some(next_hook);
        }
        // The next quote from the returned state runs the hook on the storage this one left.
        if let (Some(hook), Some((manager, _)), Some(mut storage)) =
            (&self.hook, manager_and_pool_slot, storage_overwrites)
        {
            let carried = [hook.address(), manager]
                .into_iter()
                .filter_map(|address| Some((address, storage.remove(&address)?)))
                .collect();
            new_state.carried_storage = Some(Arc::new(carried));
        }

        // Add the hooks' estimates and the PoolManager's dispatch of each hook call to the pool
        // leg's cost. A hook's estimates cover its own frames and, when it takes the whole input
        // and leaves the pool leg the no-op of `swap`, the route around the swap too (see
        // `HookHandler::before_swap`).
        let mut hook_overhead = before_swap_gas + after_swap_gas;
        if let Some(hook) = &self.hook {
            let hook_calls = u64::from(before_swap_gas > 0) + u64::from(after_swap_gas > 0);
            hook_overhead += hook_calls * hook.pool_manager_call_overhead();
        }
        let total_gas_used = result.gas_used + U256::from(hook_overhead);
        Ok(GetAmountOutResult::new(
            u256_to_biguint(U256::from(amount_out.abs())),
            u256_to_biguint(total_gas_used),
            Box::new(new_state),
        ))
    }

    fn get_limits(
        &self,
        sell_token: Bytes,
        buy_token: Bytes,
    ) -> Result<(BigUint, BigUint), SimulationError> {
        if let Some(hook) = &self.hook {
            if !hook.swaps_enabled() {
                return Ok((BigUint::zero(), BigUint::zero()));
            }
            // A hook that bounds what settles reports the input; the output is what a swap of
            // that input returns, so quotes and limits come from one computation.
            if let Some(max_in) = hook.max_amount_in(self, sell_token < buy_token)? {
                if max_in.is_zero() {
                    return Ok((BigUint::zero(), BigUint::zero()));
                }
                let max_in = u256_to_biguint(max_in);
                let (token_in, token_out) = limit_probe_tokens(&sell_token, &buy_token);
                let max_out = self
                    .get_amount_out(max_in.clone(), &token_in, &token_out)?
                    .amount;
                return Ok((max_in, max_out));
            }
            // Such a hook quotes swaps out of an empty range, which the limits derived from the
            // pool's liquidity below report as zero.
            if hook.swaps_from_empty_range() {
                return Err(SimulationError::FatalError(format!(
                    "hook {} swaps from an empty range but reports no max_amount_in",
                    hook.address()
                )));
            }
            // Check if pool has no liquidity & ticks -> hook manages liquidity
            if self.liquidity == 0 && self.has_no_initialized_ticks() {
                // If the hook has a get_amount_ranges entrypoint, call it and return (0, limits[1])
                match hook.get_amount_ranges(sell_token.clone(), buy_token.clone()) {
                    Ok(amount_ranges) => {
                        return Ok((
                            u256_to_biguint(amount_ranges.amount_in_range.1),
                            u256_to_biguint(amount_ranges.amount_out_range.1),
                        ))
                    }
                    // Check if hook get_amount_ranges is not implemented or the limits entrypoint
                    // is not set for this hook
                    Err(SimulationError::RecoverableError(msg))
                        if msg.contains("not implemented") || msg.contains("not set") =>
                    {
                        // Hook manages liquidity but doesn't have get_amount_ranges
                        // Use binary search to find limits by calling swap with increasing amounts
                        return Ok(self.find_limits_experimentally(&sell_token, &buy_token));
                        // Otherwise fall back to default implementation
                    }
                    Err(e) => return Err(e),
                }
            }
        }

        // If the pool has no liquidity, return zeros for both limits
        if self.liquidity == 0 {
            return Ok((BigUint::zero(), BigUint::zero()));
        }

        let zero_for_one = sell_token < buy_token;
        let mut current_tick = self.tick.value();
        let mut current_sqrt_price = self.sqrt_price;
        let mut current_liquidity = self.liquidity;
        let mut total_amount_in = U256::ZERO;
        let mut total_amount_out = U256::ZERO;
        let mut ticks_crossed: u64 = 0;
        let max_ticks_crossed = self.gas_costs.max_ticks_crossed();

        // Iterate through ticks in the direction of the swap
        // Stops when: no more liquidity, no more ticks, or gas limit would be exceeded
        while let Ok((tick, next_tick_info)) = self
            .ticks
            .next_initialized_tick_within_one_word(current_tick, zero_for_one)
        {
            // Cap iteration to prevent exceeding Ethereum's gas limit
            if ticks_crossed >= max_ticks_crossed {
                break;
            }
            ticks_crossed += 1;

            // Clamp the tick value to ensure it's within valid range
            let next_tick = tick.clamp(MIN_TICK, MAX_TICK);

            let sqrt_price_next = match next_tick_info {
                Some(info) => info.sqrt_price,
                None => get_sqrt_ratio_at_tick_cached(next_tick)?,
            };

            // Calculate the amount of tokens swapped when moving from current_sqrt_price to
            // sqrt_price_next. Direction determines which token is being swapped in vs out
            let (amount_in, amount_out) = if zero_for_one {
                let amount0 = get_amount0_delta(
                    sqrt_price_next,
                    current_sqrt_price,
                    current_liquidity,
                    true,
                )?;
                let amount1 = get_amount1_delta(
                    sqrt_price_next,
                    current_sqrt_price,
                    current_liquidity,
                    false,
                )?;
                (amount0, amount1)
            } else {
                let amount0 = get_amount0_delta(
                    sqrt_price_next,
                    current_sqrt_price,
                    current_liquidity,
                    false,
                )?;
                let amount1 = get_amount1_delta(
                    sqrt_price_next,
                    current_sqrt_price,
                    current_liquidity,
                    true,
                )?;
                (amount1, amount0)
            };

            // Accumulate total amounts for this tick range
            total_amount_in = safe_add_u256(total_amount_in, amount_in)?;
            total_amount_out = safe_add_u256(total_amount_out, amount_out)?;

            // If this tick is "initialized" (meaning its someone's position boundary), update the
            // liquidity when crossing it
            // For zero_for_one, liquidity is removed when crossing a tick
            // For one_for_zero, liquidity is added when crossing a tick
            if let Some(info) = next_tick_info {
                // Check if applying this liquidity delta would cause underflow
                // If so, stop here rather than continuing with invalid state
                match info.liquidity_after_crossing(current_liquidity, zero_for_one) {
                    Ok(new_liquidity) => {
                        current_liquidity = new_liquidity;
                    }
                    Err(_) => {
                        // Liquidity would underflow, stop iteration here
                        // This represents the maximum liquidity we can actually use
                        break;
                    }
                }
            }

            // Move to the next tick position
            current_tick = if zero_for_one { next_tick - 1 } else { next_tick };
            current_sqrt_price = sqrt_price_next;

            // If we've consumed all liquidity, no point continuing the loop
            if current_liquidity == 0 {
                break;
            }
        }

        // A hook that charges the output reduces what a swapper can actually receive, so the
        // limit has to be reported net of its cut.
        if let Some(hook) = &self.hook {
            if let Some(fee) = hook.unspecified_fee_amount(total_amount_out, zero_for_one)? {
                total_amount_out = safe_sub_u256(total_amount_out, fee)?;
            }
        }

        Ok((u256_to_biguint(total_amount_in), u256_to_biguint(total_amount_out)))
    }

    fn delta_transition(
        &mut self,
        delta: ProtocolStateDelta,
        tokens: &HashMap<Bytes, Token>,
        balances: &Balances,
    ) -> Result<(), TransitionError> {
        // Swap steps taken from the old state do not hold for the new one, nor does the storage a
        // quote carried.
        self.step_cache = SwapStepCache::default();
        self.carried_storage = None;
        if let Some(mut hook) = self.hook.clone() {
            match hook.delta_transition(delta.clone(), tokens, balances) {
                Ok(()) => self.set_hook_handler(hook),
                Err(TransitionError::SimulationError(SimulationError::RecoverableError(msg)))
                    if msg.contains("not implemented") =>
                {
                    // Fall back to default implementation
                }
                Err(e) => return Err(e),
            }
        }

        // Apply attribute changes
        if let Some(liquidity) = delta
            .updated_attributes
            .get("liquidity")
        {
            self.liquidity = u128::try_from(liquidity.clone())?;
        }
        if let Some(sqrt_price) = delta
            .updated_attributes
            .get("sqrt_price_x96")
        {
            self.sqrt_price = U256::from_be_slice(sqrt_price);
        }
        if let Some(tick) = delta.updated_attributes.get("tick") {
            self.tick = i24_be_bytes_to_i32(tick).into();
        }
        if let Some(lp_fee) = delta.updated_attributes.get("fee") {
            let lp_fee = u32::try_from(lp_fee.clone())?;
            if lp_fee != self.fees.lp_fee {
                // The pool's slot in the PoolManager hashes its LP fee.
                self.pool_slots = Arc::default();
            }
            self.fees.lp_fee = lp_fee;
        }
        if let Some(zero2one_protocol_fee) = delta
            .updated_attributes
            .get("protocol_fees/zero2one")
        {
            self.fees.zero_for_one = u32::try_from(zero2one_protocol_fee.clone())?;
        }
        if let Some(one2zero_protocol_fee) = delta
            .updated_attributes
            .get("protocol_fees/one2zero")
        {
            self.fees.one_for_zero = u32::try_from(one2zero_protocol_fee.clone())?;
        }

        // apply tick changes
        for (key, value) in delta.updated_attributes.iter() {
            // tick liquidity keys are in the format "ticks/{tick_index}/net_liquidity"
            if key.starts_with("ticks/") {
                let parts: Vec<&str> = key.split('/').collect();
                Arc::make_mut(&mut self.ticks)
                    .set_tick_liquidity(
                        parts[1]
                            .parse::<i32>()
                            .map_err(|err| TransitionError::DecodeError(err.to_string()))?,
                        i128::try_from(value.clone())?,
                    )
                    .map_err(|err| TransitionError::DecodeError(err.to_string()))?;
            }
        }
        // delete ticks - ignores deletes for attributes other than tick liquidity
        for key in delta.deleted_attributes.iter() {
            // tick liquidity keys are in the format "ticks/{tick_index}/net_liquidity"
            if key.starts_with("ticks/") {
                let parts: Vec<&str> = key.split('/').collect();
                Arc::make_mut(&mut self.ticks)
                    .set_tick_liquidity(
                        parts[1]
                            .parse::<i32>()
                            .map_err(|err| TransitionError::DecodeError(err.to_string()))?,
                        0,
                    )
                    .map_err(|err| TransitionError::DecodeError(err.to_string()))?;
            }
        }

        Ok(())
    }

    /// See [`ProtocolSim::query_pool_swap`] for the trait documentation.
    ///
    /// This method uses Uniswap V4 internal swap logic by swapping an infinite amount of token_in
    /// until the target price is reached. Takes into account V4-specific features like protocol
    /// fees and dynamic LP fees.
    ///
    /// Note: This implementation does not invoke hooks, as it is a query-only operation meant to
    /// determine available liquidity at a given price without executing an actual swap. It asks
    /// the hook three things. It returns `InvalidInput` when swaps are not enabled, and when the
    /// hook answers [`HookHandler::spot_fees`] for the direction: such a hook sets the swap's LP
    /// fee and charges its own, which the query would leave out. It also fails as `spot_fees`
    /// fails. Otherwise a hook that bounds what settles ([`HookHandler::max_amount_in`]) caps the
    /// query at that input, as [`ProtocolSim::get_limits`] does, and returns `InvalidInput` when
    /// that bound is zero. A hook that swaps from an empty range
    /// ([`HookHandler::swaps_from_empty_range`]) is queried at zero active liquidity too.
    fn query_pool_swap(&self, params: &QueryPoolSwapParams) -> Result<PoolSwap, SimulationError> {
        let zero_for_one = params.token_in().address < params.token_out().address;
        if let Some(hook) = &self.hook {
            if !hook.swaps_enabled() {
                return Err(SimulationError::InvalidInput(
                    format!("hook {} does not allow swaps in the execution block", hook.address()),
                    None,
                ));
            }
            if hook.spot_fees(zero_for_one)?.is_some() {
                return Err(SimulationError::InvalidInput(
                    format!(
                        "hook {} sets the swap's fees, which query_pool_swap does not apply",
                        hook.address()
                    ),
                    None,
                ));
            }
        }
        if self.lacks_liquidity() {
            return Err(SimulationError::FatalError("No liquidity".to_string()));
        }

        // Calculate total fee (protocol + LP fee) for V4
        let fee_pips = self
            .fees
            .calculate_swap_fees_pips(zero_for_one, None)?;

        match params.swap_constraint() {
            SwapConstraint::TradeLimitPrice { .. } => Err(SimulationError::InvalidInput(
                "Uniswap V4 does not support TradeLimitPrice constraint in query_pool_swap"
                    .to_string(),
                None,
            )),
            SwapConstraint::PoolTargetPrice {
                target,
                tolerance: _,
                min_amount_in: _,
                max_amount_in: _,
            } => {
                let (amount_in, amount_out, swap_result) = clmm_swap_to_price(
                    self.sqrt_price,
                    &self.ticks,
                    zero_for_one,
                    target,
                    fee_pips,
                    Sign::Negative, // V4 uses negative for exact input
                    |amount_specified, sqrt_price_limit| {
                        self.swap(
                            zero_for_one,
                            amount_specified,
                            Some(sqrt_price_limit),
                            None,
                            None,
                        )
                    },
                )?;

                let (amount_in, amount_out, swap_result) =
                    match self.hook_input_bound(zero_for_one, &biguint_to_uint(&amount_in)?)? {
                        Some((bound, result)) => (
                            u256_to_biguint(bound),
                            u256_to_biguint(result.amount_calculated.unsigned_abs()),
                            result,
                        ),
                        None => (amount_in, amount_out, swap_result),
                    };

                let new_state = self.clone_post_swap(
                    swap_result.sqrt_price,
                    swap_result.tick,
                    swap_result.liquidity,
                );

                Ok(PoolSwap::new(amount_in, amount_out, Box::new(new_state), None))
            }
        }
    }

    fn query_supply_to_price(
        &self,
        token_in: &Token,
        token_out: &Token,
        target_num: U256Limbs,
        target_den: U256Limbs,
    ) -> Result<Option<(U256Limbs, U256Limbs)>, SimulationError> {
        let zero_for_one = token_in.address < token_out.address;
        if let Some(hook) = &self.hook {
            if !hook.swaps_enabled() || hook.spot_fees(zero_for_one)?.is_some() {
                return Ok(None);
            }
        }
        if self.lacks_liquidity() {
            return Ok(None);
        }
        let fee_pips = self
            .fees
            .calculate_swap_fees_pips(zero_for_one, None)?;
        let res = clmm_swap_to_price_u256(
            self.sqrt_price,
            &self.ticks,
            zero_for_one,
            U256::from_limbs(target_num),
            U256::from_limbs(target_den),
            fee_pips,
            Sign::Negative,
            |amount_specified, sqrt_price_limit| {
                self.swap(zero_for_one, amount_specified, Some(sqrt_price_limit), None, None)
            },
        )?;
        let Some((amount_in, amount_out)) = res else { return Ok(None) };
        let (amount_in, amount_out) = match self.hook_input_bound(zero_for_one, &amount_in)? {
            Some((bound, result)) => (bound, result.amount_calculated.unsigned_abs()),
            None => (amount_in, amount_out),
        };
        Ok(Some((*amount_in.as_limbs(), *amount_out.as_limbs())))
    }

    /// Forwards the execution block to the pool's hook, the only part of a V4 pool whose quoting
    /// can depend on it. Re-emits the pool exactly when the hook says its behavior changed.
    fn apply_block(&mut self, block: &BlockContext) -> bool {
        self.hook
            .as_mut()
            .is_some_and(|hook| hook.apply_block(block))
    }

    fn clone_box(&self) -> Box<dyn ProtocolSim> {
        Box::new(self.clone())
    }

    fn as_any(&self) -> &dyn Any {
        self
    }

    fn as_any_mut(&mut self) -> &mut dyn Any {
        self
    }

    fn eq(&self, other: &dyn ProtocolSim) -> bool {
        if let Some(other_state) = other
            .as_any()
            .downcast_ref::<UniswapV4State>()
        {
            self.liquidity == other_state.liquidity &&
                self.sqrt_price == other_state.sqrt_price &&
                self.fees == other_state.fees &&
                self.tick == other_state.tick &&
                self.ticks == other_state.ticks
        } else {
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use std::{collections::HashSet, fs, path::Path, str::FromStr};

    use alloy::primitives::{aliases::U24, U160};
    use num_traits::FromPrimitive;
    use rstest::rstest;
    use serde_json::Value;
    use tycho_client::feed::{synchronizer::ComponentWithState, BlockHeader};
    use tycho_common::{models::Chain, simulation::protocol_sim::Price};

    use super::*;
    use crate::{
        evm::{
            engine_db::{
                create_engine,
                simulation_db::SimulationDB,
                utils::{get_client, get_runtime},
            },
            protocol::{
                u256_num::biguint_to_uint,
                uniswap_v4::hooks::{
                    angstrom::hook_handler::{AngstromFees, AngstromHookHandler},
                    generic_vm_hook_handler::GenericVMHookHandler,
                    models::{
                        AfterSwapDelta, AmountRanges, BeforeSwapOutput, HookSpotFees,
                        WithGasEstimate,
                    },
                    pons_v2::hook_handler::{PonsV2HookHandler, PONS_V2_HOOK_ROBINHOOD},
                    test_hook::{
                        ExtensionTestHook, HandlerAfterSwapAnswer, OutcomeCheckAnswer,
                        SpotFeesAnswer, WHOLE_INPUT_TEST_HOOK_GAS,
                    },
                },
                utils::uniswap::{
                    lp_fee,
                    sqrt_price_math::get_sqrt_price_q96,
                    tick_math::{get_sqrt_ratio_at_tick, get_tick_at_sqrt_ratio},
                },
            },
        },
        protocol::models::{DecoderContext, TryFromWithBlock},
    };

    // Helper methods to create commonly used tokens
    fn usdc() -> Token {
        Token::new(
            &Bytes::from_str("0xa0b86991c6218b36c1d19d4a2e9eb0ce3606eb48").unwrap(),
            "USDC",
            6,
            0,
            &[Some(10_000)],
            Default::default(),
            100,
        )
    }

    fn weth() -> Token {
        Token::new(
            &Bytes::from_str("0xc02aaa39b223fe8d0a0e5c4f27ead9083c756cc2").unwrap(),
            "WETH",
            18,
            0,
            &[Some(10_000)],
            Default::default(),
            100,
        )
    }

    fn eth() -> Token {
        Token::new(
            &Bytes::from_str("0x0000000000000000000000000000000000000000").unwrap(),
            "ETH",
            18,
            0,
            &[Some(10_000)],
            Default::default(),
            100,
        )
    }

    fn token_x() -> Token {
        Token::new(
            &Bytes::from_str("0x0000000000000000000000000000000000000001").unwrap(),
            "X",
            18,
            0,
            &[Some(10_000)],
            Default::default(),
            100,
        )
    }

    fn token_y() -> Token {
        Token::new(
            &Bytes::from_str("0x0000000000000000000000000000000000000002").unwrap(),
            "Y",
            18,
            0,
            &[Some(10_000)],
            Default::default(),
            100,
        )
    }

    #[test]
    fn delta_with_oversized_liquidity_is_rejected_without_panicking() {
        let mut pool = UniswapV4State::new(
            1000,
            U256::from_str("1000").unwrap(),
            UniswapV4Fees { zero_for_one: 100, one_for_zero: 90, lp_fee: 700 },
            100,
            60,
            vec![TickInfo::new(120, 10000).unwrap(), TickInfo::new(180, -10000).unwrap()],
        )
        .unwrap();
        let address_sized = Bytes::from(vec![0x11_u8; 20]);
        let delta = ProtocolStateDelta {
            component_id: "State1".to_owned(),
            updated_attributes: HashMap::from([("liquidity".to_string(), address_sized.clone())]),
            deleted_attributes: HashSet::new(),
        };

        let result = pool.delta_transition(delta, &HashMap::new(), &Balances::default());

        let Err(TransitionError::DecodeError(message)) = result else {
            panic!("a 20-byte liquidity attribute must not apply");
        };
        assert!(message.contains(&address_sized.to_string()), "{message}");
        assert_eq!(pool.liquidity, 1000);
    }

    /// A walk to the price the pool already sits at needs no input and reports the liquidity a
    /// swap from there continues with. Ticks -60 (+5000), 60 (+2000) and 120 (-7000) give 5000
    /// below tick 60 and 7000 above it. At the price of tick 60, a downward swap from tick 60
    /// crosses 60 first, and so does an upward swap from tick 59 (where a downward cross onto
    /// that price leaves the pool); the other two start with the liquidity they have. With no
    /// initialized tick nothing is crossed.
    #[rstest]
    #[case::down_from_the_tick(60, 7_000, true, 5_000)]
    #[case::up_from_the_tick(60, 7_000, false, 7_000)]
    #[case::up_from_just_below(59, 5_000, false, 7_000)]
    #[case::down_from_just_below(59, 5_000, true, 5_000)]
    fn test_amount_in_to_the_current_price_reports_the_liquidity_leaving_it(
        #[case] tick: i32,
        #[case] liquidity: u128,
        #[case] zero_for_one: bool,
        #[case] expected_liquidity: u128,
    ) {
        let sqrt_price = get_sqrt_ratio_at_tick(60).unwrap();
        let ticks = vec![
            TickInfo::new(-60, 5_000).unwrap(),
            TickInfo::new(60, 2_000).unwrap(),
            TickInfo::new(120, -7_000).unwrap(),
        ];
        let pool = UniswapV4State::new(
            liquidity,
            sqrt_price,
            UniswapV4Fees::new(0, 0, 0),
            tick,
            60,
            ticks,
        )
        .unwrap();

        let walk = pool
            .amount_in_to_price(zero_for_one, sqrt_price, None)
            .unwrap();

        assert_eq!((walk.amount_in, walk.liquidity), (U256::ZERO, expected_liquidity));
    }

    #[rstest]
    #[case::down(true)]
    #[case::up(false)]
    fn test_amount_in_to_the_current_price_without_ticks_keeps_the_liquidity(
        #[case] zero_for_one: bool,
    ) {
        let sqrt_price = get_sqrt_ratio_at_tick(60).unwrap();
        let pool =
            UniswapV4State::new(5_000, sqrt_price, UniswapV4Fees::new(0, 0, 0), 60, 60, vec![])
                .unwrap();

        let walk = pool
            .amount_in_to_price(zero_for_one, sqrt_price, None)
            .unwrap();

        assert_eq!((walk.amount_in, walk.liquidity), (U256::ZERO, 5_000));
    }

    /// A full-range position of 2^126 liquidity walked up from tick 0 to tick 880000 needs about
    /// 2^126 * 1.0001^440000 ≈ 1.09e57 of token1 net of fees. At no LP fee that fits the 2^200
    /// (≈ 1.61e60) budget; at 999900 pips the gross input is 10^4 times the net, about 1.09e61,
    /// so the walk stops short and says so. At 990000 pips (the highest rate a Montra pool
    /// charges) the gross input is 10^2 times the net, about 1.09e59, inside the budget. At
    /// 999500 pips it is 2000 times the net, about 2.18e60: above 2^200 and below 2^201, so a
    /// budget raised by a single bit would reach the target there. The no-fee walk's input and
    /// output are v4's
    /// `getAmount1Delta` rounded up and `getAmount0Delta` rounded down, summed over its 58 steps
    /// to each tick-bitmap word edge at spacing 60, worked out with an independent Python port
    /// of `TickMath.getSqrtPriceAtTick`.
    #[rstest]
    #[case::no_fee_within_the_budget(None, true)]
    #[case::montra_cap_within_the_budget(Some(990_000), true)]
    #[case::fee_just_past_the_budget(Some(999_500), false)]
    #[case::fee_above_the_budget_bound(Some(999_900), false)]
    fn test_amount_in_to_price_against_the_input_budget(
        #[case] lp_fee_override: Option<u32>,
        #[case] reaches_target: bool,
    ) {
        let liquidity: u128 = 1 << 126;
        let net = i128::try_from(liquidity).unwrap();
        let ticks =
            vec![TickInfo::new(-887_220, net).unwrap(), TickInfo::new(887_220, -net).unwrap()];
        let pool = UniswapV4State::new(
            liquidity,
            get_sqrt_ratio_at_tick(0).unwrap(),
            UniswapV4Fees::new(0, 0, 0),
            0,
            60,
            ticks,
        )
        .unwrap();
        let target = get_sqrt_ratio_at_tick(880_000).unwrap();

        let walk = pool.amount_in_to_price(false, target, lp_fee_override);

        match (walk, reaches_target) {
            // A fee only scales the input; that the walk reaches the target is the point.
            (Ok(_), true) if lp_fee_override.is_some() => {}
            (Ok(walk), true) => assert_eq!(
                (walk.amount_in, walk.amount_out, walk.liquidity),
                (
                    U256::from_str("1090890785126545743432254324356798306370102991638442803200")
                        .unwrap(),
                    U256::from_str("85070591730234615859209618757650758722").unwrap(),
                    liquidity
                )
            ),
            (Err(SimulationError::FatalError(message)), false) => {
                assert!(message.contains("used up the input budget"), "{message}")
            }
            (walk, _) => panic!("expected reaches_target = {reaches_target}, got {walk:?}"),
        }
    }

    #[test]
    fn test_delta_transition() {
        let mut pool = UniswapV4State::new(
            1000,
            U256::from_str("1000").unwrap(),
            UniswapV4Fees { zero_for_one: 100, one_for_zero: 90, lp_fee: 700 },
            100,
            60,
            vec![TickInfo::new(120, 10000).unwrap(), TickInfo::new(180, -10000).unwrap()],
        )
        .unwrap();

        let attributes: HashMap<String, Bytes> = [
            ("liquidity".to_string(), Bytes::from(2000_u64.to_be_bytes().to_vec())),
            ("sqrt_price_x96".to_string(), Bytes::from(1001_u64.to_be_bytes().to_vec())),
            ("tick".to_string(), Bytes::from(120_i32.to_be_bytes().to_vec())),
            ("protocol_fees/zero2one".to_string(), Bytes::from(50_u32.to_be_bytes().to_vec())),
            ("protocol_fees/one2zero".to_string(), Bytes::from(75_u32.to_be_bytes().to_vec())),
            ("fee".to_string(), Bytes::from(100_u32.to_be_bytes().to_vec())),
            ("ticks/-120/net_liquidity".to_string(), Bytes::from(10200_u64.to_be_bytes().to_vec())),
            ("ticks/120/net_liquidity".to_string(), Bytes::from(9800_u64.to_be_bytes().to_vec())),
            ("block_number".to_string(), Bytes::from(2000_u64.to_be_bytes().to_vec())),
            ("block_timestamp".to_string(), Bytes::from(1758201935_u64.to_be_bytes().to_vec())),
        ]
        .into_iter()
        .collect();

        let delta = ProtocolStateDelta {
            component_id: "State1".to_owned(),
            updated_attributes: attributes,
            deleted_attributes: HashSet::new(),
        };

        pool.delta_transition(delta, &HashMap::new(), &Balances::default())
            .unwrap();

        assert_eq!(pool.liquidity, 2000);
        assert_eq!(pool.sqrt_price, U256::from(1001));
        assert_eq!(pool.tick.value(), 120);
        assert_eq!(pool.fees.zero_for_one, 50);
        assert_eq!(pool.fees.one_for_zero, 75);
        assert_eq!(pool.fees.lp_fee, 100);
        assert_eq!(
            pool.ticks
                .get_tick(-120)
                .unwrap()
                .net_liquidity,
            10200
        );
        assert_eq!(
            pool.ticks
                .get_tick(120)
                .unwrap()
                .net_liquidity,
            9800
        );
    }

    #[tokio::test]
    /// Compares a quote from the UniswapV4 Quoter contract on Sepolia with a simulation.
    async fn test_swap_sim() {
        use tycho_client::feed::dto;
        let project_root = env!("CARGO_MANIFEST_DIR");
        let asset_path = Path::new(project_root)
            .join("tests/assets/decoder/uniswap_v4_snapshot_sepolia_block_7239119.json");
        let json_data = fs::read_to_string(asset_path).expect("Failed to read test asset");
        let data: Value = serde_json::from_str(&json_data).expect("Failed to parse JSON");
        let state: ComponentWithState = serde_json::from_value::<dto::ComponentWithState>(data)
            .expect("Expected json to match ComponentWithState structure")
            .into();

        let block = BlockHeader {
            number: 7239119,
            hash: Bytes::from_str(
                "0x28d41d40f2ac275a4f5f621a636b9016b527d11d37d610a45ac3a821346ebf8c",
            )
            .expect("Invalid block hash"),
            parent_hash: Bytes::from(vec![0; 32]),
            ..Default::default()
        };

        let t0 = Token::new(
            &Bytes::from_str("0x647e32181a64f4ffd4f0b0b4b052ec05b277729c").unwrap(),
            "T0",
            18,
            0,
            &[Some(10_000)],
            Chain::Ethereum,
            100,
        );
        let t1 = Token::new(
            &Bytes::from_str("0xe390a1c311b26f14ed0d55d3b0261c2320d15ca5").unwrap(),
            "T1",
            18,
            0,
            &[Some(10_000)],
            Chain::Ethereum,
            100,
        );

        let all_tokens = [t0.clone(), t1.clone()]
            .iter()
            .map(|t| (t.address.clone(), t.clone()))
            .collect();

        let usv4_state = UniswapV4State::try_from_with_header(
            state,
            block,
            &Default::default(),
            &all_tokens,
            &DecoderContext::new(),
        )
        .await
        .unwrap();

        // The fixture's `hooks` attribute is the zero address, so this is a plain V4 pool and
        // needs no chain to decode.
        assert!(usv4_state.hook.is_none());

        let res = usv4_state
            .get_amount_out(BigUint::from_u64(1000000000000000000).unwrap(), &t0, &t1)
            .unwrap();

        let expected_amount = BigUint::from(9999909699895_u64);
        assert_eq!(res.amount, expected_amount);
    }

    #[tokio::test]
    async fn test_get_limits() {
        use tycho_client::feed::dto;
        let block = BlockHeader {
            number: 22689129,
            hash: Bytes::from_str(
                "0x7763ea30d11aef68da729b65250c09a88ad00458c041064aad8c9a9dbf17adde",
            )
            .expect("Invalid block hash"),
            parent_hash: Bytes::from(vec![0; 32]),
            ..Default::default()
        };

        let project_root = env!("CARGO_MANIFEST_DIR");
        let asset_path =
            Path::new(project_root).join("tests/assets/decoder/uniswap_v4_snapshot.json");
        let json_data = fs::read_to_string(asset_path).expect("Failed to read test asset");
        let data: Value = serde_json::from_str(&json_data).expect("Failed to parse JSON");
        let state: ComponentWithState = serde_json::from_value::<dto::ComponentWithState>(data)
            .expect("Expected json to match ComponentWithState structure")
            .into();

        let t0 = Token::new(
            &Bytes::from_str("0x2260fac5e5542a773aa44fbcfedf7c193bc2c599").unwrap(),
            "WBTC",
            8,
            0,
            &[Some(10_000)],
            Chain::Ethereum,
            100,
        );
        let t1 = Token::new(
            &Bytes::from_str("0xdac17f958d2ee523a2206206994597c13d831ec7").unwrap(),
            "USDT",
            6,
            0,
            &[Some(10_000)],
            Chain::Ethereum,
            100,
        );

        let all_tokens = [t0.clone(), t1.clone()]
            .iter()
            .map(|t| (t.address.clone(), t.clone()))
            .collect();

        let usv4_state = UniswapV4State::try_from_with_header(
            state,
            block,
            &Default::default(),
            &all_tokens,
            &DecoderContext::new(),
        )
        .await
        .unwrap();

        // The fixture's `hooks` attribute is the zero address, so this is a plain V4 pool and
        // needs no chain to decode.
        assert!(usv4_state.hook.is_none());

        let res = usv4_state
            .get_limits(t0.address.clone(), t1.address.clone())
            .unwrap();

        assert_eq!(&res.0, &BigUint::from_u128(71698353688830259750744466706).unwrap());

        let out = usv4_state
            .get_amount_out(res.0, &t0, &t1)
            .expect("swap for limit in didn't work");

        assert_eq!(&res.1, &out.amount);
    }
    /// The hook calls a quote made, each with the overrides it ran under.
    type SeenCalls = Vec<(&'static str, Option<PendingOverrides>)>;

    /// A hook whose beforeSwap fee is whatever the pending block wrote to its slot 0, and
    /// which records the overrides each call ran under.
    #[derive(Debug, Clone)]
    struct ConfigurableFeeHook {
        address: Address,
        pending_overrides: Option<Arc<PendingOverrides>>,
        seen: Arc<std::sync::Mutex<SeenCalls>>,
    }

    impl ConfigurableFeeHook {
        /// Low address bits are the permission flags: bit 7 beforeSwap, bit 6 afterSwap.
        fn new() -> Self {
            let mut address = [0u8; 20];
            address[19] = 0xC0;
            Self {
                address: Address::from_slice(&address),
                pending_overrides: None,
                seen: Arc::default(),
            }
        }

        fn pending_fee(&self) -> U256 {
            self.pending_overrides
                .as_ref()
                .and_then(|p| p.storage.as_ref())
                .and_then(|storage| storage.get(&self.address))
                .and_then(|slots| slots.get(&U256::ZERO))
                .copied()
                .unwrap_or(U256::ZERO)
        }
    }

    impl HookHandler for ConfigurableFeeHook {
        fn address(&self) -> Address {
            self.address
        }

        #[expect(
            clippy::unwrap_in_result,
            reason = "test mock; a poisoned lock means a test already failed"
        )]
        fn before_swap(
            &self,
            _params: BeforeSwapParameters,
            _overwrites: Option<HashMap<Address, HashMap<U256, U256>>>,
            _transient_storage: Option<HashMap<Address, HashMap<U256, U256>>>,
        ) -> Result<WithGasEstimate<BeforeSwapOutput>, SimulationError> {
            self.seen.lock().unwrap().push((
                "before",
                self.pending_overrides
                    .as_deref()
                    .cloned(),
            ));
            Ok(WithGasEstimate {
                gas_estimate: 0,
                result: BeforeSwapOutput {
                    amount_delta: BeforeSwapDelta(I256::ZERO),
                    fee: U24::from(self.pending_fee()),
                    overwrites: HashMap::new(),
                    transient_storage: HashMap::new(),
                },
            })
        }

        #[expect(
            clippy::unwrap_in_result,
            reason = "test mock; a poisoned lock means a test already failed"
        )]
        fn after_swap(
            &self,
            _params: AfterSwapParameters,
            _overwrites: Option<HashMap<Address, HashMap<U256, U256>>>,
            _transient_storage_params: Option<HashMap<Address, HashMap<U256, U256>>>,
        ) -> Result<WithGasEstimate<AfterSwapDelta>, SimulationError> {
            self.seen.lock().unwrap().push((
                "after",
                self.pending_overrides
                    .as_deref()
                    .cloned(),
            ));
            Ok(WithGasEstimate { gas_estimate: 0, result: I128::ZERO })
        }

        fn fee(
            &self,
            _context: &UniswapV4State,
            _params: SwapParams,
        ) -> Result<f64, SimulationError> {
            Ok(0.0)
        }

        fn spot_price(&self, _base: &Token, _quote: &Token) -> Result<f64, SimulationError> {
            Err(SimulationError::RecoverableError("not implemented".into()))
        }

        fn get_amount_ranges(
            &self,
            _token_in: Bytes,
            _token_out: Bytes,
        ) -> Result<AmountRanges, SimulationError> {
            Err(SimulationError::RecoverableError("not implemented".into()))
        }

        fn set_pending_overrides(&mut self, overrides: Arc<PendingOverrides>) {
            self.pending_overrides = Some(overrides);
        }

        fn delta_transition(
            &mut self,
            _delta: ProtocolStateDelta,
            _tokens: &HashMap<Bytes, Token>,
            _balances: &Balances,
        ) -> Result<(), TransitionError> {
            Ok(())
        }

        fn clone_box(&self) -> Box<dyn HookHandler> {
            Box::new(self.clone())
        }

        fn as_any(&self) -> &dyn Any {
            self
        }

        fn is_equal(&self, other: &dyn HookHandler) -> bool {
            other
                .as_any()
                .downcast_ref::<Self>()
                .is_some_and(|o| o.address == self.address)
        }
    }

    /// A pool at price one with liquidity on both sides of the current tick.
    fn hooked_pool(hook: &ConfigurableFeeHook) -> UniswapV4State {
        let liquidity = 1_000_000_000_000_000_000u128;
        let mut pool = UniswapV4State::new(
            liquidity,
            U256::from(1u8) << 96,
            UniswapV4Fees { zero_for_one: 0, one_for_zero: 0, lp_fee: lp_fee::DYNAMIC_FEE_FLAG },
            0,
            60,
            vec![
                TickInfo::new(-60, i128::try_from(liquidity).unwrap()).unwrap(),
                TickInfo::new(60, -(i128::try_from(liquidity).unwrap())).unwrap(),
            ],
        )
        .unwrap();
        pool.set_hook_handler(Box::new(hook.clone()));
        pool
    }

    fn pending_fee_update(hook: &ConfigurableFeeHook, fee_pips: u64) -> PendingOverrides {
        PendingOverrides {
            storage: Some(HashMap::from([(
                hook.address,
                HashMap::from([(U256::ZERO, U256::from(fee_pips))]),
            )])),
            native_balances: None,
            block: None,
        }
    }

    #[test]
    fn test_pending_overrides_reach_both_hook_calls_and_change_the_quote() {
        let hook = ConfigurableFeeHook::new();
        let amount_in = BigUint::from(1_000_000u64);

        let confirmed = hooked_pool(&hook)
            .get_amount_out(amount_in.clone(), &token_x(), &token_y())
            .unwrap();
        let mut pool = hooked_pool(&hook);
        pool.set_pending_overrides(Arc::new(pending_fee_update(&hook, 100_000)))
            .unwrap();
        let pending = pool
            .get_amount_out(amount_in, &token_x(), &token_y())
            .unwrap();

        assert!(
            pending.amount < confirmed.amount,
            "a 10% fee the pending block wrote must cut the output: {} vs {}",
            pending.amount,
            confirmed.amount
        );
        let seen = hook.seen.lock().unwrap();
        let calls: Vec<(&str, bool)> = seen
            .iter()
            .map(|(call, pending)| {
                (
                    *call,
                    pending
                        .as_ref()
                        .is_some_and(|p| p.storage.is_some()),
                )
            })
            .collect();
        assert_eq!(
            calls,
            vec![("before", false), ("after", false), ("before", true), ("after", true)],
            "the confirmed quote runs both calls without overrides, the pending one with them"
        );
    }

    #[test]
    fn test_pending_overrides_survive_clone_box() {
        let hook = ConfigurableFeeHook::new();
        let mut pool = hooked_pool(&hook);
        pool.set_pending_overrides(Arc::new(pending_fee_update(&hook, 1)))
            .unwrap();

        let cloned = pool.clone_box();
        let cloned = cloned
            .as_any()
            .downcast_ref::<UniswapV4State>()
            .unwrap();

        assert!(cloned.pending_overrides().is_some(), "a clone quotes under the same overrides");
    }

    #[test]
    fn test_set_pending_overrides_rejects_another_payload_type() {
        let hook = ConfigurableFeeHook::new();
        let mut pool = hooked_pool(&hook);

        let result = pool.set_pending_overrides(Arc::new(0u8));

        assert!(matches!(result, Err(SimulationError::FatalError(_))));
        assert!(pool.pending_overrides().is_none(), "a rejected payload sets nothing");
        assert!(hook.seen.lock().unwrap().is_empty());
    }

    #[test]
    fn test_pending_overrides_are_not_part_of_equality() {
        let hook = ConfigurableFeeHook::new();
        let confirmed = hooked_pool(&hook);
        let mut pending = hooked_pool(&hook);
        pending
            .set_pending_overrides(Arc::new(pending_fee_update(&hook, 1)))
            .unwrap();

        assert!(confirmed == pending, "PartialEq ignores the overrides");
        assert!(ProtocolSim::eq(&confirmed, &pending), "ProtocolSim::eq ignores the overrides");
    }

    #[test]
    fn test_get_amount_out_no_hook() {
        // Test using transaction 0x78ea4bbb7d4405000f33fdf6f3fa08b5e557d50e5e7f826a79766d50bd643b6f

        // Pool ID: 0x00b9edc1583bf6ef09ff3a09f6c23ecb57fd7d0bb75625717ec81eed181e22d7
        // Information taken from Tenderly simulation / event emitted on Etherscan
        let usv4_state = UniswapV4State::new(
            541501951282951892,
            U256::from_str("5362798333066270795901222").unwrap(), // Sqrt price
            UniswapV4Fees { zero_for_one: 0, one_for_zero: 0, lp_fee: 100 },
            -192022,
            1,
            // Ticks taken from indexer logs
            vec![
                TickInfo {
                    index: -887272,
                    net_liquidity: 460382969070005,
                    sqrt_price: U256::from(4295128739_u64),
                },
                TickInfo {
                    index: -207244,
                    net_liquidity: 561268407024557,
                    sqrt_price: U256::from_str("2505291706254206075074035").unwrap(),
                },
                TickInfo {
                    index: -196411,
                    net_liquidity: 825711941800452,
                    sqrt_price: U256::from_str("4306080513146952705853399").unwrap(),
                },
                TickInfo {
                    index: -196257,
                    net_liquidity: 64844666874010,
                    sqrt_price: U256::from_str("4339363644587371378270009").unwrap(),
                },
                TickInfo {
                    index: -195611,
                    net_liquidity: 2344045150766798,
                    sqrt_price: U256::from_str("4481806029599743916020126").unwrap(),
                },
                TickInfo {
                    index: -194715,
                    net_liquidity: 391037380558274654,
                    sqrt_price: U256::from_str("4687145946111116896040494").unwrap(),
                },
                TickInfo {
                    index: -194599,
                    net_liquidity: 89032603464508,
                    sqrt_price: U256::from_str("4714409015946702405379370").unwrap(),
                },
                TickInfo {
                    index: -194389,
                    net_liquidity: 66635600426483168,
                    sqrt_price: U256::from_str("4764168603367683402636621").unwrap(),
                },
                TickInfo {
                    index: -194160,
                    net_liquidity: 6123093436523361,
                    sqrt_price: U256::from_str("4819029067726467394386780").unwrap(),
                },
                TickInfo {
                    index: -194025,
                    net_liquidity: 79940813798964,
                    sqrt_price: U256::from_str("4851665907541490407930032").unwrap(),
                },
                TickInfo {
                    index: -193922,
                    net_liquidity: 415630967437234,
                    sqrt_price: U256::from_str("4876715181040466809166531").unwrap(),
                },
                TickInfo {
                    index: -193876,
                    net_liquidity: 9664144015186047,
                    sqrt_price: U256::from_str("4887943972687250473582419").unwrap(),
                },
                TickInfo {
                    index: -193818,
                    net_liquidity: 435344726052344,
                    sqrt_price: U256::from_str("4902138873132735049121973").unwrap(),
                },
                TickInfo {
                    index: -193804,
                    net_liquidity: 221726179374067,
                    sqrt_price: U256::from_str("4905571399964683340605904").unwrap(),
                },
                TickInfo {
                    index: -193719,
                    net_liquidity: 101340835774487,
                    sqrt_price: U256::from_str("4926463397882393957462188").unwrap(),
                },
                TickInfo {
                    index: -193690,
                    net_liquidity: 193367475630077,
                    sqrt_price: U256::from_str("4933611593595025190448924").unwrap(),
                },
                TickInfo {
                    index: -193643,
                    net_liquidity: 357016631583746,
                    sqrt_price: U256::from_str("4945218633428068823432932").unwrap(),
                },
                TickInfo {
                    index: -193520,
                    net_liquidity: 917243184365178,
                    sqrt_price: U256::from_str("4975723910367862081017120").unwrap(),
                },
                TickInfo {
                    index: -193440,
                    net_liquidity: 114125890211958292,
                    sqrt_price: U256::from_str("4995665665861492533686137").unwrap(),
                },
                TickInfo {
                    index: -193380,
                    net_liquidity: -65980729148766579,
                    sqrt_price: U256::from_str("5010674414300823856025303").unwrap(),
                },
                TickInfo {
                    index: -192891,
                    net_liquidity: 1687883551433195,
                    sqrt_price: U256::from_str("5134689105039642314202223").unwrap(),
                },
                TickInfo {
                    index: -192573,
                    net_liquidity: 11108903221360975,
                    sqrt_price: U256::from_str("5216979018647067786855495").unwrap(),
                },
                TickInfo {
                    index: -192448,
                    net_liquidity: 32888457482352,
                    sqrt_price: U256::from_str("5249685603828944002327927").unwrap(),
                },
                TickInfo {
                    index: -191525,
                    net_liquidity: -221726179374067,
                    sqrt_price: U256::from_str("5497623359964843320146512").unwrap(),
                },
                TickInfo {
                    index: -191447,
                    net_liquidity: -32888457482352,
                    sqrt_price: U256::from_str("5519104878745833608097296").unwrap(),
                },
                TickInfo {
                    index: -191444,
                    net_liquidity: -114125890211958292,
                    sqrt_price: U256::from_str("5519932765173943847315221").unwrap(),
                },
                TickInfo {
                    index: -191417,
                    net_liquidity: -101340835774487,
                    sqrt_price: U256::from_str("5527389333636021285046380").unwrap(),
                },
                TickInfo {
                    index: -191384,
                    net_liquidity: -9664144015186047,
                    sqrt_price: U256::from_str("5536516597603056457376182").unwrap(),
                },
                TickInfo {
                    index: -191148,
                    net_liquidity: -561268407024557,
                    sqrt_price: U256::from_str("5602231161238705865493165").unwrap(),
                },
                TickInfo {
                    index: -191147,
                    net_liquidity: -1687883551433195,
                    sqrt_price: U256::from_str("5602511265794328966803451").unwrap(),
                },
                TickInfo {
                    index: -191091,
                    net_liquidity: -89032603464508,
                    sqrt_price: U256::from_str("5618219493196441347292357").unwrap(),
                },
                TickInfo {
                    index: -190950,
                    net_liquidity: -189177935487638,
                    sqrt_price: U256::from_str("5657965894785859782969011").unwrap(),
                },
                TickInfo {
                    index: -190756,
                    net_liquidity: -6123093436523361,
                    sqrt_price: U256::from_str("5713112435031881967192022").unwrap(),
                },
                TickInfo {
                    index: -190548,
                    net_liquidity: -193367475630077,
                    sqrt_price: U256::from_str("5772835841671084402427710").unwrap(),
                },
                TickInfo {
                    index: -190430,
                    net_liquidity: -11108903221360975,
                    sqrt_price: U256::from_str("5806994534290341208820930").unwrap(),
                },
                TickInfo {
                    index: -190195,
                    net_liquidity: -391583014714302569,
                    sqrt_price: U256::from_str("5875625707132601785181387").unwrap(),
                },
                TickInfo {
                    index: -190043,
                    net_liquidity: -357016631583746,
                    sqrt_price: U256::from_str("5920448331650864936739481").unwrap(),
                },
                TickInfo {
                    index: -189779,
                    net_liquidity: -917243184365178,
                    sqrt_price: U256::from_str("5999112356918485175181346").unwrap(),
                },
                TickInfo {
                    index: -189663,
                    net_liquidity: -2344045150766798,
                    sqrt_price: U256::from_str("6034006559279282606084981").unwrap(),
                },
                TickInfo {
                    index: -189620,
                    net_liquidity: -435344726052344,
                    sqrt_price: U256::from_str("6046992979471024289177519").unwrap(),
                },
                TickInfo {
                    index: -189409,
                    net_liquidity: -825711941800452,
                    sqrt_price: U256::from_str("6111123241285165242130911").unwrap(),
                },
                TickInfo {
                    index: -189325,
                    net_liquidity: -3947182209207,
                    sqrt_price: U256::from_str("6136842645893819031257990").unwrap(),
                },
                TickInfo {
                    index: -189324,
                    net_liquidity: -415630967437234,
                    sqrt_price: U256::from_str("6137149480355443943537284").unwrap(),
                },
                TickInfo {
                    index: -115136,
                    net_liquidity: 462452451821,
                    sqrt_price: U256::from_str("250529060232794967902094762").unwrap(),
                },
                TickInfo {
                    index: -92109,
                    net_liquidity: -462452451821,
                    sqrt_price: U256::from_str("792242363124136400178523925").unwrap(),
                },
                TickInfo {
                    index: 887272,
                    net_liquidity: -521280453734808,
                    sqrt_price: U256::from_str("1461446703485210103287273052203988822378723970342")
                        .unwrap(),
                },
            ],
        )
        .unwrap();

        let t0 = usdc();
        let t1 = eth();

        let out = usv4_state
            .get_amount_out(BigUint::from_u64(2000000).unwrap(), &t0, &t1)
            .unwrap();

        assert_eq!(out.amount, BigUint::from_str("436478419853848").unwrap())
    }

    /// The EulerSwap pool of transaction
    /// 0xb372306a81c6e840f4ec55f006da6b0b097f435802a2e6fd216998dd12fb4aca, USDC/WETH. Its hook
    /// runs the whole swap, so the pool itself holds no liquidity and sits at the minimum price.
    fn euler_hook_test_pool() -> UniswapV4State {
        let block = BlockHeader {
            number: 22689128,
            hash: Bytes::from_str(
                "0xfbfa716523d25d6d5248c18d001ca02b1caf10cabd1ab7321465e2262c41157b",
            )
            .expect("Invalid block hash"),
            timestamp: 1749739055,
            ..Default::default()
        };

        // Pool ID: 0xdd8dd509e58ec98631b800dd6ba86ee569c517ffbd615853ed5ab815bbc48ccb
        // Information taken from Tenderly simulation
        let mut usv4_state = UniswapV4State::new(
            0,
            U256::from_str("4295128740").unwrap(),
            UniswapV4Fees { zero_for_one: 100, one_for_zero: 90, lp_fee: 500 },
            0,
            1,
            vec![],
        )
        .unwrap();

        let hook_address: Address = Address::from_str("0x69058613588536167ba0aa94f0cc1fe420ef28a8")
            .expect("Invalid hook address");

        let db = SimulationDB::new(
            get_client(None).expect("Failed to create client"),
            get_runtime().expect("Failed to get runtime"),
            Some(block),
        );
        let engine = create_engine(db, true).expect("Failed to create simulation engine");
        let pool_manager = Address::from_str("0x000000000004444c5dc75cb358380d2e3de08a90")
            .expect("Invalid pool manager address");

        let hook_handler = GenericVMHookHandler::new(
            hook_address,
            engine,
            pool_manager,
            HashMap::new(),
            HashMap::new(),
            None,
            true, // Euler hook
        )
        .unwrap();

        usv4_state.set_hook_handler(Box::new(hook_handler));
        usv4_state
    }

    #[test]
    fn test_get_amount_out_euler_hook() {
        // Test using transaction 0xb372306a81c6e840f4ec55f006da6b0b097f435802a2e6fd216998dd12fb4aca
        //
        // Output of beforeSwap:
        // "output":{
        //      "amountToSwap":"0"
        //      "hookReturn":"2520471492123673565794154180707800634502860978735"
        //      "lpFeeOverride":"0"
        // }
        //
        // Output of entire swap, including hooks:
        // "swapDelta":"-2520471491783391198873215717244426027071092767279"
        //
        // Get amount out:
        // "amountOut":"2681115183499232721"

        let out = euler_hook_test_pool()
            .get_amount_out(BigUint::from_u64(7407000000).unwrap(), &usdc(), &weth())
            .unwrap();

        assert_eq!(out.amount, BigUint::from_str("2681115183499232721").unwrap())
    }

    /// EulerSwap runs the whole swap in its hook and reports no fee analytically, so its spot price
    /// comes from the fallback, which must not size its probes from the pool's own price. The
    /// transaction paid 7407 USDC for 2.681 WETH, 2762.7 USDC per WETH: a small buy pays less.
    #[test]
    #[ignore = "Requires RPC_URL to be set in environment variables or .env file"]
    fn test_spot_price_euler_hook() {
        let pool = euler_hook_test_pool();

        let weth_in_usdc = pool
            .spot_price(&weth(), &usdc())
            .expect("the fallback prices WETH");
        let usdc_in_weth = pool
            .spot_price(&usdc(), &weth())
            .expect("the fallback prices USDC");

        assert!(
            (2700.0..2762.7).contains(&weth_in_usdc),
            "a small buy of WETH costs {weth_in_usdc} USDC"
        );
        let round_trip = weth_in_usdc * usdc_in_weth;
        assert!((1.0..1.01).contains(&round_trip), "buying both ways costs {round_trip}");
    }

    #[test]
    #[ignore = "Requires RPC_URL to be set in environment variables or .env file"]
    fn test_generic_hook_after_swap_price() {
        // ETH/cbBTC pool 0x8514479827d1884c2957e8015b2aed79c4422e89e44476a170a70101b5422203. Its
        // AdaptivePoolPolicyHookV1 reads the pool price in afterSwap and reverts with
        // PriceOutOfBounds (0xccb2e471) when an ETH sell ends below its minSqrtPriceX96,
        // 131666046885297595736429 at this block. The V4 quoter at this block returns 137914 for
        // 0.05 ETH and reverts for 0.13 ETH.
        let block = BlockHeader {
            number: 26399230,
            hash: Bytes::from_str(
                "0xe8a25e8fbdcbeb045aa5da26c1753daae2b8b598115549dbcd11c60b1eee32c0",
            )
            .unwrap(),
            timestamp: 1794490943,
            ..Default::default()
        };
        let mut state = UniswapV4State::new(
            232181134220589,
            U256::from_str("131779315593091412683457").unwrap(),
            UniswapV4Fees { zero_for_one: 0, one_for_zero: 0, lp_fee: 0x800000 },
            -266148,
            10,
            vec![
                TickInfo::new(-266720, 3357011528574).unwrap(),
                TickInfo::new(-266570, 228824122692015).unwrap(),
                TickInfo::new(-266140, 55570436206656).unwrap(),
                TickInfo::new(-266000, -55570436206656).unwrap(),
            ],
        )
        .unwrap();
        let db = SimulationDB::new(get_client(None).unwrap(), get_runtime().unwrap(), Some(block));
        let hook_handler = GenericVMHookHandler::new(
            Address::from_str("0x0ce2adeedcc62493cb3853a6f551426fd8b048c4").unwrap(),
            create_engine(db, true).unwrap(),
            Address::from_str("0x000000000004444c5dc75cb358380d2e3de08a90").unwrap(),
            HashMap::new(),
            HashMap::new(),
            None,
            false,
        )
        .unwrap();
        state.set_hook_handler(Box::new(hook_handler));
        let cbbtc = Token::new(
            &Bytes::from_str("0xcbb7c0000ab88b473b1f5afd9ef808440eed33bf").unwrap(),
            "cbBTC",
            8,
            0,
            &[Some(10_000)],
            Default::default(),
            100,
        );

        let within_bound = state
            .get_amount_out(BigUint::from(50_000_000_000_000_000u64), &eth(), &cbbtc)
            .unwrap();
        assert_eq!(within_bound.amount, BigUint::from(137914u64));

        let past_bound = state
            .get_amount_out(BigUint::from(130_000_000_000_000_000u64), &eth(), &cbbtc)
            .expect_err("the hook rejects a sell that ends below its lower price bound");
        assert!(format!("{past_bound:?}").contains("ccb2e471"), "{past_bound:?}");
    }

    #[test]
    #[ignore = "Requires RPC_URL to be set in environment variables or .env file"]
    fn test_generic_hook_position_trim() {
        // VIBE/ETH pool 0x415829f72e9f54531c26eae76f107618540e898a45d6ae35959e143f5faca704. At
        // the price after this VIBE sell, its CappedBurnHook holds more VIBE than its cap, so in
        // afterSwap it removes liquidity from its full-range position (ticks -887220 and 887220),
        // as it does on chain. The V4 quoter at this block returns 4706330068709201748 wei.
        let block = BlockHeader {
            number: 26435833,
            hash: Bytes::from_str(
                "0xa81315d4e295bbe52cbd461c6267e2a863fe265bb6277bfd1289e9e49309868f",
            )
            .unwrap(),
            timestamp: 1794931367,
            ..Default::default()
        };
        let mut state = UniswapV4State::new(
            204008201760653912541,
            U256::from_str("1939998867938438185707906760302").unwrap(),
            UniswapV4Fees { zero_for_one: 0, one_for_zero: 0, lp_fee: 10000 },
            63965,
            60,
            vec![
                TickInfo::new(-887220, 204008201760653912541).unwrap(),
                TickInfo::new(75780, 1539643993256027183732).unwrap(),
                TickInfo::new(887220, -1743652195016681096273).unwrap(),
            ],
        )
        .unwrap();
        let db = SimulationDB::new(get_client(None).unwrap(), get_runtime().unwrap(), Some(block));
        let hook_handler = GenericVMHookHandler::new(
            Address::from_str("0xc6c965bd164c483e87d0b550671798e9a3602840").unwrap(),
            create_engine(db, true).unwrap(),
            Address::from_str("0x000000000004444c5dc75cb358380d2e3de08a90").unwrap(),
            HashMap::new(),
            HashMap::new(),
            None,
            false,
        )
        .unwrap();
        state.set_hook_handler(Box::new(hook_handler));
        let vibe = Token::new(
            &Bytes::from_str("0xd34a99bc0f67ae1bbd63c660e6d0b0dd03e263b7").unwrap(),
            "VIBE",
            18,
            0,
            &[Some(10_000)],
            Default::default(),
            100,
        );

        let out = state
            .get_amount_out(BigUint::from_str("6067362436548989931004").unwrap(), &vibe, &eth())
            .unwrap();

        assert_eq!(out.amount, BigUint::from(4706330068709201748u64));
    }

    /// A mainnet swap that crossed one initialized tick, with the pool before it and the
    /// PoolManager storage it changed.
    struct RecordedSwap {
        pool: UniswapV4State,
        zero_for_one: bool,
        amount_in: u128,
        lp_fee_override: Option<u32>,
        amount_out: u128,
        sqrt_price_after: &'static str,
        /// Fee growth of the input token, then of the other token, before the swap.
        fee_growth_before: [&'static str; 2],
        input_fee_growth_after: &'static str,
        crossed_tick: i32,
        /// The crossed tick's fee growth outside of token 0 and token 1, before and after.
        outside_before: [&'static str; 2],
        outside_after: [&'static str; 2],
    }

    fn u256(hex: &str) -> U256 {
        U256::from_str(hex).unwrap()
    }

    /// A 0.265 ETH sell on ETH/cbBTC pool
    /// 0x8514479827d1884c2957e8015b2aed79c4422e89e44476a170a70101b5422203 in block 26399072 (tx
    /// 0x45787888fc2dd109dd2ef1fe5df796d713b2b16a54f7e9db9ac5ab6c0e6bbf63; LP fee 750 from its
    /// hook, no protocol fee).
    fn eth_cbbtc_sell() -> RecordedSwap {
        RecordedSwap {
            pool: UniswapV4State::new(
                287751570427245,
                U256::from_str("131899408666490343900873").unwrap(),
                UniswapV4Fees { zero_for_one: 0, one_for_zero: 0, lp_fee: 0x800000 },
                -266130,
                10,
                vec![
                    TickInfo::new(-266720, 3357011528574).unwrap(),
                    TickInfo::new(-266570, 228824122692015).unwrap(),
                    TickInfo::new(-266140, 55570436206656).unwrap(),
                    TickInfo::new(-266000, -55570436206656).unwrap(),
                    TickInfo::new(-265500, 545141848435037).unwrap(),
                    TickInfo::new(-265310, -545141848435037).unwrap(),
                    TickInfo::new(-264580, -228824122692015).unwrap(),
                    TickInfo::new(-262670, -3357011528574).unwrap(),
                ],
            )
            .unwrap(),
            zero_for_one: true,
            amount_in: 264876065113123394,
            lp_fee_override: Some(750),
            amount_out: 732337,
            sqrt_price_after: "131666296751652001327224",
            fee_growth_before: [
                "0x19629d1724f23b6d2c61c11e60a272b85e5",
                "0x3a52f6d24ef7e520358c6c315",
            ],
            input_fee_growth_after: "0x196f62884d7dd5cf55b66cc34f053fd5a90",
            crossed_tick: -266140,
            outside_before: [
                "0x18efb0a967816426f502e0fcb9d9a5fb752",
                "0x39290b807e5895d1952750e10",
            ],
            outside_after: ["0x76c2e71c314d924abdaf230d852dc02f6", "0x129eb51d09f4f4ea0651b505"],
        }
    }

    /// A 2764 USDC buy of ETH on hookless ETH/USDC pool
    /// 0x21c67e77068de97969ba93d4aab21826d33ca12bb9f565d8496e8fda8a82ca27 in block 26437415 (tx
    /// 0x60c621c2fb33d1ba68c4c97c5d220429d145476480a778c03d74e4e92822b961; LP fee 500, protocol
    /// fee 125 in each direction).
    fn eth_usdc_buy() -> RecordedSwap {
        RecordedSwap {
            pool: UniswapV4State::new(
                66420678841621718,
                U256::from_str("3361698241084044207915833").unwrap(),
                UniswapV4Fees { zero_for_one: 125, one_for_zero: 125, lp_fee: 500 },
                -201363,
                10,
                vec![
                    TickInfo::new(-201420, -97835694571045).unwrap(),
                    TickInfo::new(-201390, 176714900096).unwrap(),
                    TickInfo::new(-201380, 8353592860).unwrap(),
                    TickInfo::new(-201370, 73942609341).unwrap(),
                    TickInfo::new(-201360, 2730418515073443).unwrap(),
                    TickInfo::new(-201320, 435352623583966).unwrap(),
                    TickInfo::new(-201300, 504009147482).unwrap(),
                    TickInfo::new(-201290, 10155954859657).unwrap(),
                ],
            )
            .unwrap(),
            zero_for_one: false,
            amount_in: 2764077465,
            lp_fee_override: None,
            amount_out: 1532876437017993081,
            sqrt_price_after: "3364882276308783914745758",
            fee_growth_before: [
                "0x37b83f84f010344b3399123c0005",
                "0x553c6fce0c9399e3b3c305c0eaa1663b7dd",
            ],
            input_fee_growth_after: "0x37b855a07685a0ac94de1612b93f",
            crossed_tick: -201360,
            outside_before: [
                "0x40128e35ef9624ac229cc071fb0efc170fb",
                "0x2eae27c67e5dda447d95075b4582",
            ],
            outside_after: [
                "0x1529e1981cfd75379126454eef926a246e2",
                "0x90a1b1c1bad77adc18738181234",
            ],
        }
    }

    /// The fee accrual a swap records reproduces the PoolManager storage the same swap changed on
    /// chain: the input token's fee growth and the crossed tick's flipped fee growth outside.
    #[rstest]
    #[case::sell_without_protocol_fee(eth_cbbtc_sell())]
    #[case::buy_with_protocol_fee(eth_usdc_buy())]
    fn test_swap_fee_accrual(#[case] swap: RecordedSwap) {
        let mut accrual = SwapFeeAccrual::default();
        let amount_specified = -I256::try_from(swap.amount_in).unwrap();

        let result = swap
            .pool
            .swap(
                swap.zero_for_one,
                amount_specified,
                None,
                swap.lp_fee_override,
                Some(&mut accrual),
            )
            .unwrap();

        assert_eq!(result.amount_calculated.unsigned_abs(), U256::from(swap.amount_out));
        assert_eq!(result.sqrt_price, u256(swap.sqrt_price_after));
        let [input_growth, other_growth] = swap.fee_growth_before.map(u256);
        assert_eq!(
            input_growth.wrapping_add(accrual.fee_growth),
            u256(swap.input_fee_growth_after)
        );
        let [(tick, growth_at_cross)] = accrual.crossed_ticks[..] else {
            panic!("the swap crosses one tick: {:?}", accrual.crossed_ticks);
        };
        assert_eq!(tick, swap.crossed_tick);
        let input_global = input_growth.wrapping_add(growth_at_cross);
        let globals = if swap.zero_for_one {
            [input_global, other_growth]
        } else {
            [other_growth, input_global]
        };
        let [outside0, outside1] = swap.outside_before.map(u256);
        assert_eq!(
            [globals[0].wrapping_sub(outside0), globals[1].wrapping_sub(outside1)],
            swap.outside_after.map(u256)
        );
    }

    #[test]
    fn test_get_amount_out_angstrom_hook() {
        // Test using transaction 0x671b8e1d0966cee520dc2bb9628de8e22a17b036e70077504796d0a476932d21
        let mut usv4_state = UniswapV4State::new(
            // Liquidity and tick taken from tycho indexer for same block as transaction
            66319800403673162,
            U256::from_str("1314588940601923011323000261788004").unwrap(),
            // 8388608 (i.e. 0x800000) signifies a dynamic fee.
            UniswapV4Fees { zero_for_one: 0, one_for_zero: 0, lp_fee: 8388608 },
            194343,
            10,
            vec![
                TickInfo::new(-887270, 198117767801).unwrap(),
                TickInfo::new(191990, 24561988698695).unwrap(),
                TickInfo::new(192280, 2839631428751224).unwrap(),
                TickInfo::new(193130, 318786492813931).unwrap(),
                TickInfo::new(194010, 26209207141081).unwrap(),
                TickInfo::new(194210, -26209207141081).unwrap(),
                TickInfo::new(194220, 63136622375641511).unwrap(),
                TickInfo::new(194420, -63136622375641511).unwrap(),
                TickInfo::new(195130, -318786492813931).unwrap(),
                TickInfo::new(196330, -2839631428751224).unwrap(),
                TickInfo::new(197100, -24561988698695).unwrap(),
                TickInfo::new(887270, -198117767801).unwrap(),
            ],
        )
        .unwrap();

        let fees = AngstromFees {
            // To get these values, enable storage access logs on tenderly,
            // and look at the hex value retrieved right after calling afterSwap
            //
            // The value (hex: 0x70000152) contains two packed uint24 values:
            // Lower 24 bits (unlockedFee):         0x152   = 338
            // Upper 24 bits (protocolUnlockedFee): 0x70    = 112
            unlock: U24::from(338),
            protocol_unlock: U24::from(112),
        };
        let hook_handler = AngstromHookHandler::new(
            Address::from_str("0x0000000aa232009084bd71a5797d089aa4edfad4").unwrap(),
            Address::from_str("0x000000000004444c5dc75cb358380d2e3de08a90").unwrap(),
            fees,
            false,
        );

        let t0 = usdc();
        let t1 = weth();

        usv4_state.set_hook_handler(Box::new(hook_handler));
        let out = usv4_state
            .get_amount_out(
                BigUint::from_u64(
                    6645198144, // usdc
                )
                .unwrap(),
                &t0, // usdc IN
                &t1, // weth OUT
            )
            .unwrap();

        assert_eq!(out.amount, BigUint::from_str("1825627051870330472").unwrap())
    }

    /// Hook that only answers `after_swap`, with a configurable address and returned delta.
    #[derive(Debug, Clone, PartialEq, Eq)]
    struct AfterSwapTestHook {
        address: Address,
        delta: I128,
        /// Share of the output the hook reports analytically, in basis points. `None` models a
        /// hook that cannot price its fee without a simulation.
        analytic_fee_bps: Option<u32>,
        /// Price the hook answers `spot_price` with. `None` models a hook that leaves the price
        /// to the pool by failing recoverably.
        spot_price_override: Option<u64>,
        /// How `after_swap` fails, if it does.
        after_swap_failure: Option<AfterSwapFailure>,
    }

    /// The two ways a hook's `after_swap` can fail.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum AfterSwapFailure {
        /// The hook refuses the swap's outcome, as a revert would.
        Refuses,
        /// The hook cannot be simulated.
        CannotSimulate,
    }

    impl HookHandler for AfterSwapTestHook {
        fn address(&self) -> Address {
            self.address
        }

        fn before_swap(
            &self,
            _: BeforeSwapParameters,
            _: Option<HashMap<Address, HashMap<U256, U256>>>,
            _: Option<HashMap<Address, HashMap<U256, U256>>>,
        ) -> Result<WithGasEstimate<BeforeSwapOutput>, SimulationError> {
            Err(SimulationError::RecoverableError("not implemented".into()))
        }

        fn after_swap(
            &self,
            _: AfterSwapParameters,
            _: Option<HashMap<Address, HashMap<U256, U256>>>,
            _: Option<HashMap<Address, HashMap<U256, U256>>>,
        ) -> Result<WithGasEstimate<AfterSwapDelta>, SimulationError> {
            match self.after_swap_failure {
                Some(AfterSwapFailure::Refuses) => {
                    Err(SimulationError::InvalidInput("refused by the hook".into(), None))
                }
                Some(AfterSwapFailure::CannotSimulate) => {
                    Err(SimulationError::RecoverableError("the hook did not run".into()))
                }
                None => Ok(WithGasEstimate {
                    gas_estimate: AFTER_SWAP_TEST_HOOK_GAS,
                    result: self.delta,
                }),
            }
        }

        fn fee(&self, _: &UniswapV4State, _: SwapParams) -> Result<f64, SimulationError> {
            Err(SimulationError::RecoverableError("not implemented".into()))
        }

        fn spot_price(&self, _: &Token, _: &Token) -> Result<f64, SimulationError> {
            match self.spot_price_override {
                Some(price) => Ok(price as f64),
                None => Err(SimulationError::RecoverableError("not implemented".into())),
            }
        }

        fn unspecified_fee_amount(
            &self,
            unspecified: U256,
            _: bool,
        ) -> Result<Option<U256>, SimulationError> {
            let Some(bps) = self.analytic_fee_bps else { return Ok(None) };
            Ok(Some(unspecified * U256::from(bps) / U256::from(10_000u64)))
        }

        fn get_amount_ranges(&self, _: Bytes, _: Bytes) -> Result<AmountRanges, SimulationError> {
            Err(SimulationError::RecoverableError("not implemented".into()))
        }

        fn delta_transition(
            &mut self,
            _: ProtocolStateDelta,
            _: &HashMap<Bytes, Token>,
            _: &Balances,
        ) -> Result<(), TransitionError> {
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

    // Deliberately different values: the gate tests below assert on a gas delta and on an amount
    // delta, and equal constants would let a mix-up between the two pass.
    const AFTER_SWAP_TEST_HOOK_GAS: u64 = 1_000;
    const AFTER_SWAP_TEST_HOOK_DELTA: u64 = 777;

    fn construct_hook_address(hook_options: &[HookOptions]) -> Address {
        let mut hook_flags = U160::ZERO;
        let one = U160::from_limbs([1, 0, 0]);
        for hook_option in hook_options {
            hook_flags |= one << (*hook_option as u8);
        }
        Address::from(hook_flags)
    }

    /// Hook that, as a limit order does, pulls a position in `beforeSwap` and adds it back in
    /// `afterSwap` by writing the PoolManager's storage. With `after: None` it has no `afterSwap`.
    #[derive(Debug, Clone, PartialEq)]
    struct PoolWritingHook {
        before: HashMap<U256, U256>,
        after: Option<HashMap<U256, U256>>,
    }

    const POOL_MANAGER: Address = Address::repeat_byte(0x44);

    impl HookHandler for PoolWritingHook {
        fn address(&self) -> Address {
            match self.after {
                Some(_) => {
                    construct_hook_address(&[HookOptions::BeforeSwap, HookOptions::AfterSwap])
                }
                None => construct_hook_address(&[HookOptions::BeforeSwap]),
            }
        }

        fn pool_manager(&self) -> Option<Address> {
            Some(POOL_MANAGER)
        }

        /// Writes the price, tick and liquidity as `GenericVMHookHandler` does.
        fn store_pool_after_swap(
            &self,
            overwrites: &mut HashMap<Address, HashMap<U256, U256>>,
            params: &AfterSwapParameters,
        ) -> Result<(), SimulationError> {
            let slot = UniswapV4State::pool_state_slot(self.address(), &params.context);
            let pool = &params.pool_after_swap;
            let tick = U256::from(pool.tick.cast_unsigned() & 0xFF_FFFF) << 160usize;
            overwrites
                .entry(POOL_MANAGER)
                .or_default()
                .extend([
                    (slot, tick | pool.sqrt_price),
                    (slot + LIQUIDITY_OFFSET, U256::from(pool.liquidity)),
                ]);
            Ok(())
        }

        /// Also writes 1 to its own slot 10 + the number of its slots the call ran on.
        fn before_swap(
            &self,
            _: BeforeSwapParameters,
            overwrites: Option<HashMap<Address, HashMap<U256, U256>>>,
            _: Option<HashMap<Address, HashMap<U256, U256>>>,
        ) -> Result<WithGasEstimate<BeforeSwapOutput>, SimulationError> {
            let seen = overwrites
                .and_then(|o| Some(o.get(&self.address())?.len()))
                .unwrap_or(0);
            let hook_writes = HashMap::from([(U256::from(10 + seen), U256::from(1u8))]);
            let result = BeforeSwapOutput {
                amount_delta: BeforeSwapDelta(I256::ZERO),
                fee: U24::ZERO,
                overwrites: HashMap::from([
                    (POOL_MANAGER, self.before.clone()),
                    (self.address(), hook_writes),
                ]),
                transient_storage: HashMap::new(),
            };
            Ok(WithGasEstimate { gas_estimate: 0, result })
        }

        fn after_swap(
            &self,
            _: AfterSwapParameters,
            _: Option<HashMap<Address, HashMap<U256, U256>>>,
            _: Option<HashMap<Address, HashMap<U256, U256>>>,
        ) -> Result<WithGasEstimate<AfterSwapDelta>, SimulationError> {
            Ok(WithGasEstimate { gas_estimate: 0, result: I128::ZERO })
        }

        fn after_swap_with_writes(
            &self,
            params: AfterSwapParameters,
            overwrites: &mut Option<HashMap<Address, HashMap<U256, U256>>>,
            transient_storage: Option<HashMap<Address, HashMap<U256, U256>>>,
        ) -> Result<
            (WithGasEstimate<AfterSwapDelta>, HashMap<Address, HashMap<U256, U256>>),
            SimulationError,
        > {
            let delta = self.after_swap(params, overwrites.clone(), transient_storage)?;
            let hook_writes = HashMap::from([(U256::ZERO, U256::from(1u8))]);
            Ok((
                delta,
                HashMap::from([
                    (POOL_MANAGER, self.after.clone().unwrap_or_default()),
                    (self.address(), hook_writes),
                ]),
            ))
        }

        fn fee(&self, _: &UniswapV4State, _: SwapParams) -> Result<f64, SimulationError> {
            Err(SimulationError::RecoverableError("not implemented".into()))
        }

        fn spot_price(&self, _: &Token, _: &Token) -> Result<f64, SimulationError> {
            Err(SimulationError::RecoverableError("not implemented".into()))
        }

        fn get_amount_ranges(&self, _: Bytes, _: Bytes) -> Result<AmountRanges, SimulationError> {
            Err(SimulationError::RecoverableError("not implemented".into()))
        }

        fn delta_transition(
            &mut self,
            _: ProtocolStateDelta,
            _: &HashMap<Bytes, Token>,
            _: &Balances,
        ) -> Result<(), TransitionError> {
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

    /// The swap is priced on the pool that `beforeSwap` leaves, the returned state holds what
    /// `afterSwap` writes to the pool, and it carries the PoolManager's storage to the next swap.
    #[test]
    fn test_hook_pool_writes() {
        let (wide, order) = (100_000_000_000_000_000_000u128, 1_000_000_000_000_000_000_000u128);
        let pool_with = |ticks: Vec<(i32, i128)>, liquidity| {
            let ticks = ticks
                .into_iter()
                .map(|(index, net)| TickInfo::new(index, net).unwrap())
                .collect();
            let fees = UniswapV4Fees::new(0, 0, 3000);
            UniswapV4State::new(liquidity, get_sqrt_ratio_at_tick(0).unwrap(), fees, 0, 10, ticks)
                .unwrap()
        };
        let wide_ticks = vec![(-1000, wide.cast_signed()), (1000, -wide.cast_signed())];
        let all_ticks = vec![
            wide_ticks[0],
            (-10, order.cast_signed()),
            (10, -order.cast_signed()),
            wide_ticks[1],
        ];
        let mut pool = pool_with(all_ticks.clone(), wide + order);

        // The hook pulls the order at [-10, 10) before the swap and adds it back after it.
        let (token_in, token_out) = (token_x(), token_y());
        let context = StateContext {
            currency_0: Address::from_slice(&token_in.address),
            currency_1: Address::from_slice(&token_out.address),
            fees: pool.fees.clone(),
            tick_spacing: 10,
            sqrt_price_x96: pool.sqrt_price,
            tick: pool.tick.value(),
        };
        let hook = PoolWritingHook { before: HashMap::new(), after: Some(HashMap::new()) };
        let slot = UniswapV4State::pool_state_slot(hook.address(), &context);
        let word = |key: I256, offset: u8| {
            U256::from_be_bytes(keccak256((key, slot + U256::from(offset)).abi_encode()).0)
        };
        let tick_info =
            |net: i128| (U256::from(net.cast_unsigned()) << 128usize) | U256::from(order);
        let writes = |liquidity: u128, lower: U256, upper: U256, bits: [U256; 2]| {
            HashMap::from([
                (slot + U256::from(3u8), U256::from(liquidity)),
                (word(I256::unchecked_from(-10), 4), lower),
                (word(I256::unchecked_from(10), 4), upper),
                (word(I256::unchecked_from(-1), 5), bits[0]),
                (word(I256::ZERO, 5), bits[1]),
            ])
        };
        // At spacing 10, tick -10 is bit 255 of word -1 and tick 10 is bit 1 of word 0.
        let bits = [U256::from(1u8) << 255usize, U256::from(1u8) << 1usize];
        pool.set_hook_handler(Box::new(PoolWritingHook {
            before: writes(wide, U256::ZERO, U256::ZERO, [U256::ZERO; 2]),
            // The swap ends below the order, so it adds no active liquidity.
            after: Some(writes(
                wide,
                tick_info(order.cast_signed()),
                tick_info(-order.cast_signed()),
                bits,
            )),
        }));

        let amount_in = BigUint::from(10u64).pow(18);
        let res = pool
            .get_amount_out(amount_in.clone(), &token_in, &token_out)
            .unwrap();
        let without_order = pool_with(wide_ticks, wide)
            .get_amount_out(amount_in, &token_in, &token_out)
            .unwrap();

        assert_eq!(res.amount, without_order.amount);
        let after = res
            .new_state
            .as_any()
            .downcast_ref::<UniswapV4State>()
            .unwrap();
        let reference = without_order
            .new_state
            .as_any()
            .downcast_ref::<UniswapV4State>()
            .unwrap();
        assert!(after.tick.value() < -10, "the swap crosses the pulled order's range");
        assert_eq!(after.liquidity, reference.liquidity);
        let ticks: Vec<(i32, i128)> = after
            .ticks
            .ticks()
            .iter()
            .map(|t| (t.index, t.net_liquidity))
            .collect();
        assert_eq!(ticks, all_ticks);
        let carried = after
            .carried_storage
            .as_deref()
            .expect("the storage is carried");
        let lower = word(I256::unchecked_from(-10), 4);
        assert_eq!(carried[&POOL_MANAGER].get(&lower), Some(&tick_info(order.cast_signed())));
        assert_eq!(carried[&hook.address()].get(&U256::ZERO), Some(&U256::from(1u8)));
    }

    /// A hook with `beforeSwap` but no `afterSwap` carries the pool a swap leaves: after a swap
    /// that crosses a tick, the carried slot0 and liquidity are those of the returned state.
    #[test]
    fn test_hook_before_swap_only_carry() {
        let (wide, order) = (100_000_000_000_000_000_000i128, 1_000_000_000_000_000_000_000i128);
        let ticks = [(-1000, wide), (-10, order), (10, -order), (1000, -wide)]
            .map(|(index, net)| TickInfo::new(index, net).unwrap());
        let fees = UniswapV4Fees::new(0, 0, 3000);
        let sqrt_price = get_sqrt_ratio_at_tick(0).unwrap();
        let liquidity = (wide + order).cast_unsigned();
        let mut pool =
            UniswapV4State::new(liquidity, sqrt_price, fees, 0, 10, ticks.to_vec()).unwrap();
        let hook = PoolWritingHook { before: HashMap::new(), after: None };
        let (token_in, token_out) = (token_x(), token_y());
        let context = StateContext {
            currency_0: Address::from_slice(&token_in.address),
            currency_1: Address::from_slice(&token_out.address),
            fees: pool.fees.clone(),
            tick_spacing: 10,
            sqrt_price_x96: pool.sqrt_price,
            tick: pool.tick.value(),
        };
        let slot = UniswapV4State::pool_state_slot(hook.address(), &context);
        pool.set_hook_handler(Box::new(hook));

        let amount_in = BigUint::from(10u64).pow(18);
        let res = pool
            .get_amount_out(amount_in, &token_in, &token_out)
            .unwrap();

        let after = res
            .new_state
            .as_any()
            .downcast_ref::<UniswapV4State>()
            .unwrap();
        assert!(after.tick.value() < -10, "the swap crosses tick -10");
        let carried = &after
            .carried_storage
            .as_deref()
            .expect("the storage is carried")[&POOL_MANAGER];
        let slot0 = carried[&slot];
        let tick = ((slot0 >> 160usize).wrapping_to::<u32>() << 8).cast_signed() >> 8;
        assert_eq!(slot0 & ((U256::from(1u8) << 160usize) - U256::from(1u8)), after.sqrt_price);
        assert_eq!(tick, after.tick.value());
        assert_eq!(carried[&(slot + LIQUIDITY_OFFSET)], U256::from(after.liquidity));
    }

    /// A quote from a returned state runs `beforeSwap` on the storage the first quote carried,
    /// and carries that storage on under its own writes.
    #[test]
    fn test_hook_chained_quote_carry() {
        let liquidity = 100_000_000_000_000_000_000u128;
        let ticks = vec![
            TickInfo::new(-1000, liquidity.cast_signed()).unwrap(),
            TickInfo::new(1000, -liquidity.cast_signed()).unwrap(),
        ];
        let fees = UniswapV4Fees::new(0, 0, 3000);
        let sqrt_price = get_sqrt_ratio_at_tick(0).unwrap();
        let mut pool = UniswapV4State::new(liquidity, sqrt_price, fees, 0, 10, ticks).unwrap();
        let hook = PoolWritingHook { before: HashMap::new(), after: Some(HashMap::new()) };
        let address = hook.address();
        pool.set_hook_handler(Box::new(hook));
        let (token_in, token_out) = (token_x(), token_y());
        let amount_in = BigUint::from(10u64).pow(15);
        let hook_storage = |state: &dyn ProtocolSim| {
            state
                .as_any()
                .downcast_ref::<UniswapV4State>()
                .unwrap()
                .carried_storage
                .as_deref()
                .expect("the storage is carried")[&address]
                .clone()
        };

        let first = pool
            .get_amount_out(amount_in.clone(), &token_in, &token_out)
            .unwrap();
        // beforeSwap ran on none of the hook's slots (slot 10), afterSwap wrote slot 0.
        let one = U256::from(1u8);
        let carried = HashMap::from([(U256::ZERO, one), (U256::from(10u8), one)]);
        assert_eq!(hook_storage(first.new_state.as_ref()), carried);
        let second = first
            .new_state
            .get_amount_out(amount_in, &token_in, &token_out)
            .unwrap();
        let storage = hook_storage(second.new_state.as_ref());
        assert_eq!(storage.get(&U256::from(12u8)), Some(&one), "beforeSwap ran on the carry");
        assert_eq!(storage.get(&U256::from(10u8)), Some(&one), "the first quote's write stays");
    }

    /// A hook that moves the price in `beforeSwap`, such as one that swaps on its own pool, moves
    /// the price the swap starts from.
    #[test]
    fn test_hook_price_write() {
        let liquidity = 100_000_000_000_000_000_000u128;
        let pool_at = |tick| {
            let ticks = vec![
                TickInfo::new(-1000, liquidity.cast_signed()).unwrap(),
                TickInfo::new(1000, -liquidity.cast_signed()).unwrap(),
            ];
            let fees = UniswapV4Fees::new(0, 0, 3000);
            let sqrt_price = get_sqrt_ratio_at_tick(tick).unwrap();
            UniswapV4State::new(liquidity, sqrt_price, fees, tick, 10, ticks).unwrap()
        };
        let (token_in, token_out) = (token_x(), token_y());
        let mut pool = pool_at(0);
        let context = StateContext {
            currency_0: Address::from_slice(&token_in.address),
            currency_1: Address::from_slice(&token_out.address),
            fees: pool.fees.clone(),
            tick_spacing: 10,
            sqrt_price_x96: pool.sqrt_price,
            tick: pool.tick.value(),
        };
        let hook = PoolWritingHook { before: HashMap::new(), after: Some(HashMap::new()) };
        let slot = UniswapV4State::pool_state_slot(hook.address(), &context);
        let slot0 = (U256::from((-100i32).cast_unsigned() & 0xFF_FFFF) << 160usize) |
            get_sqrt_ratio_at_tick(-100).unwrap();
        pool.set_hook_handler(Box::new(PoolWritingHook {
            before: HashMap::from([(slot, slot0)]),
            after: Some(HashMap::new()),
        }));

        let amount_in = BigUint::from(10u64).pow(18);
        let res = pool
            .get_amount_out(amount_in.clone(), &token_in, &token_out)
            .unwrap();
        let moved = pool_at(-100)
            .get_amount_out(amount_in, &token_in, &token_out)
            .unwrap();

        assert_eq!(res.amount, moved.amount);
    }

    /// A hook that removes ticks in `beforeSwap` without moving the price or the liquidity: the
    /// swap must not reuse the steps cached on the pool with those ticks.
    #[test]
    fn test_hook_tick_write_step_cache() {
        let (wide, order) = (100_000_000_000_000_000_000i128, 10_000_000_000_000_000_000i128);
        let pool_with = |ticks: &[(i32, i128)]| {
            let ticks = ticks
                .iter()
                .map(|&(index, net)| TickInfo::new(index, net).unwrap())
                .collect();
            let fees = UniswapV4Fees::new(0, 0, 3000);
            let sqrt_price = get_sqrt_ratio_at_tick(0).unwrap();
            UniswapV4State::new(wide.cast_unsigned(), sqrt_price, fees, 0, 10, ticks).unwrap()
        };
        let mut pool = pool_with(&[(-1000, wide), (-30, order), (-20, -order), (1000, -wide)]);
        let (token_in, token_out) = (token_x(), token_y());
        let amount_in = BigUint::from(10u64).pow(18);
        // Fills the step cache that the pool's clones share.
        pool.get_amount_out(amount_in.clone(), &token_in, &token_out)
            .unwrap();
        let context = StateContext {
            currency_0: Address::from_slice(&token_in.address),
            currency_1: Address::from_slice(&token_out.address),
            fees: pool.fees.clone(),
            tick_spacing: 10,
            sqrt_price_x96: pool.sqrt_price,
            tick: pool.tick.value(),
        };
        let hook = PoolWritingHook { before: HashMap::new(), after: Some(HashMap::new()) };
        let slot = UniswapV4State::pool_state_slot(hook.address(), &context);
        let cleared = |tick: i32| {
            let key = (I256::unchecked_from(tick), slot + U256::from(4u8));
            (U256::from_be_bytes(keccak256(key.abi_encode()).0), U256::ZERO)
        };
        let before = HashMap::from([cleared(-30), cleared(-20)]);
        pool.set_hook_handler(Box::new(PoolWritingHook { before, after: Some(HashMap::new()) }));

        let res = pool
            .get_amount_out(amount_in.clone(), &token_in, &token_out)
            .unwrap();
        let without_order = pool_with(&[(-1000, wide), (1000, -wide)])
            .get_amount_out(amount_in, &token_in, &token_out)
            .unwrap();

        assert_eq!(res.amount, without_order.amount);
    }

    /// The slots a state caches for one pool do not hide the words of another, nor the ticks a
    /// state gained after the cache was built.
    #[test]
    fn test_hook_bitmap_word_cache() {
        let fees = UniswapV4Fees::new(0, 0, 3000);
        let sqrt_price = get_sqrt_ratio_at_tick(0).unwrap();
        let pool = UniswapV4State::new(0, sqrt_price, fees, 0, 10, vec![]).unwrap();
        for pool_slot in [U256::from(1u8), U256::from(2u8)] {
            // Bit 1 of word 0 is tick 10 at spacing 10.
            let word = mapping_slot(I256::ZERO, pool_slot + TICK_BITMAP_OFFSET);
            let tick = mapping_slot(I256::unchecked_from(10), pool_slot + TICKS_OFFSET);
            let writes =
                HashMap::from([(word, U256::from(2u8)), (tick, U256::from(5u8) << 128usize)]);
            let patched = pool
                .with_pool_writes(pool_slot, Some(&writes))
                .unwrap()
                .expect("the hook initialized tick 10");
            assert_eq!(patched.ticks.ticks(), [TickInfo::new(10, 5).unwrap()]);

            // `patched` shares the cache, built before the pool had tick 10.
            let writes = HashMap::from([(tick, U256::from(7u8) << 128usize)]);
            let moved = patched
                .with_pool_writes(pool_slot, Some(&writes))
                .unwrap()
                .expect("the hook changed tick 10");
            assert_eq!(moved.ticks.ticks(), [TickInfo::new(10, 7).unwrap()]);
        }

        // A new LP fee moves the pool's slot, so the cache starts over; the same fee keeps it.
        let mut pool = pool;
        for (fee, kept) in [(3000u32, true), (500, false)] {
            let delta = ProtocolStateDelta {
                component_id: "State1".to_owned(),
                updated_attributes: HashMap::from([(
                    "fee".to_string(),
                    Bytes::from(fee.to_be_bytes().to_vec()),
                )]),
                deleted_attributes: HashSet::new(),
            };
            pool.delta_transition(delta, &HashMap::new(), &Balances::default())
                .unwrap();
            assert_eq!(pool.pool_slots.get().is_some(), kept);
        }
    }

    fn after_swap_test_hook(hook_options: &[HookOptions]) -> Box<dyn HookHandler> {
        Box::new(AfterSwapTestHook {
            address: construct_hook_address(hook_options),
            delta: I128::unchecked_from(AFTER_SWAP_TEST_HOOK_DELTA),
            analytic_fee_bps: None,
            spot_price_override: None,
            after_swap_failure: None,
        })
    }

    /// A hook that prices its fee analytically as `analytic_fee_bps` of the output.
    fn analytic_fee_test_hook(analytic_fee_bps: u32) -> Box<dyn HookHandler> {
        Box::new(AfterSwapTestHook {
            address: construct_hook_address(&[
                HookOptions::AfterSwap,
                HookOptions::AfterSwapReturnsDelta,
            ]),
            delta: I128::ZERO,
            analytic_fee_bps: Some(analytic_fee_bps),
            spot_price_override: None,
            after_swap_failure: None,
        })
    }

    /// The price a test hook answers `spot_price` with when it is asked for one. Far from any
    /// price the test pool could quote, so a test cannot confuse the two.
    const TEST_HOOK_SPOT_PRICE: u64 = 1_000_000;

    /// A hook that answers `spot_price` with [`TEST_HOOK_SPOT_PRICE`], and prices its fee
    /// analytically when `analytic_fee_bps` is `Some`.
    fn pricing_test_hook(analytic_fee_bps: Option<u32>) -> Box<dyn HookHandler> {
        Box::new(AfterSwapTestHook {
            address: construct_hook_address(&[
                HookOptions::AfterSwap,
                HookOptions::AfterSwapReturnsDelta,
            ]),
            delta: I128::ZERO,
            analytic_fee_bps,
            spot_price_override: Some(TEST_HOOK_SPOT_PRICE),
            after_swap_failure: None,
        })
    }

    fn basic_v4_test_pool_tokens(zero_for_one: bool) -> (Token, Token) {
        if zero_for_one {
            (token_x(), token_y())
        } else {
            (token_y(), token_x())
        }
    }

    /// An `afterSwap` delta must be discarded unless the hook also carries
    /// `AfterSwapReturnsDelta`, mirroring `Hooks.afterSwap` in v4-core.
    #[rstest]
    #[case::zero_for_one(true)]
    #[case::one_for_zero(false)]
    fn test_after_swap_delta_ignored_without_returns_delta_permission(#[case] zero_for_one: bool) {
        let (token_in, token_out) = basic_v4_test_pool_tokens(zero_for_one);
        let amount_in = BigUint::from(1_000_000_000_000_000u64);

        let hookless = create_basic_v4_test_pool()
            .get_amount_out(amount_in.clone(), &token_in, &token_out)
            .expect("hookless swap should succeed");

        let mut pool = create_basic_v4_test_pool();
        pool.set_hook_handler(after_swap_test_hook(&[HookOptions::AfterSwap]));
        let gated = pool
            .get_amount_out(amount_in, &token_in, &token_out)
            .expect("gated swap should succeed");

        assert_eq!(gated.amount, hookless.amount);
        assert_eq!(
            gated.gas,
            hookless.gas + BigUint::from(AFTER_SWAP_TEST_HOOK_GAS + PM_PER_HOOK_CALL_OVERHEAD)
        );
    }

    /// With `AfterSwapReturnsDelta` set, the returned delta is taken out of the unspecified
    /// (output) currency.
    #[rstest]
    #[case::zero_for_one(true)]
    #[case::one_for_zero(false)]
    fn test_after_swap_delta_applied_with_returns_delta_permission(#[case] zero_for_one: bool) {
        let (token_in, token_out) = basic_v4_test_pool_tokens(zero_for_one);
        let amount_in = BigUint::from(1_000_000_000_000_000u64);

        let hookless = create_basic_v4_test_pool()
            .get_amount_out(amount_in.clone(), &token_in, &token_out)
            .expect("hookless swap should succeed");

        let mut pool = create_basic_v4_test_pool();
        pool.set_hook_handler(after_swap_test_hook(&[
            HookOptions::AfterSwap,
            HookOptions::AfterSwapReturnsDelta,
        ]));
        let with_delta = pool
            .get_amount_out(amount_in, &token_in, &token_out)
            .expect("swap with hook delta should succeed");

        assert_eq!(with_delta.amount, &hookless.amount - BigUint::from(AFTER_SWAP_TEST_HOOK_DELTA));
        assert_eq!(
            with_delta.gas,
            hookless.gas + BigUint::from(AFTER_SWAP_TEST_HOOK_GAS + PM_PER_HOOK_CALL_OVERHEAD)
        );
    }

    /// Hook that records the pool that `afterSwap` gets, and asks for the swap's fees when
    /// `wants_fees` is set.
    #[derive(Debug, Clone)]
    struct RecordingAfterSwapHook {
        wants_fees: bool,
        seen: Arc<std::sync::Mutex<Option<PoolAfterSwap>>>,
    }

    impl HookHandler for RecordingAfterSwapHook {
        fn address(&self) -> Address {
            construct_hook_address(&[HookOptions::AfterSwap])
        }

        fn needs_swap_fee_accrual(&self) -> bool {
            self.wants_fees
        }

        fn before_swap(
            &self,
            _: BeforeSwapParameters,
            _: Option<HashMap<Address, HashMap<U256, U256>>>,
            _: Option<HashMap<Address, HashMap<U256, U256>>>,
        ) -> Result<WithGasEstimate<BeforeSwapOutput>, SimulationError> {
            Err(SimulationError::RecoverableError("hook has no beforeSwap permission".into()))
        }

        #[expect(
            clippy::unwrap_in_result,
            reason = "test mock; a poisoned lock means a test already failed"
        )]
        fn after_swap(
            &self,
            params: AfterSwapParameters,
            _: Option<HashMap<Address, HashMap<U256, U256>>>,
            _: Option<HashMap<Address, HashMap<U256, U256>>>,
        ) -> Result<WithGasEstimate<AfterSwapDelta>, SimulationError> {
            *self.seen.lock().unwrap() = Some(params.pool_after_swap);
            Ok(WithGasEstimate { gas_estimate: 0, result: I128::ZERO })
        }

        fn fee(&self, _: &UniswapV4State, _: SwapParams) -> Result<f64, SimulationError> {
            Err(SimulationError::RecoverableError("not implemented".into()))
        }

        fn spot_price(&self, _: &Token, _: &Token) -> Result<f64, SimulationError> {
            Err(SimulationError::RecoverableError("not implemented".into()))
        }

        fn get_amount_ranges(&self, _: Bytes, _: Bytes) -> Result<AmountRanges, SimulationError> {
            Err(SimulationError::RecoverableError("not implemented".into()))
        }

        fn delta_transition(
            &mut self,
            _: ProtocolStateDelta,
            _: &HashMap<Bytes, Token>,
            _: &Balances,
        ) -> Result<(), TransitionError> {
            Ok(())
        }

        fn clone_box(&self) -> Box<dyn HookHandler> {
            Box::new(self.clone())
        }

        fn as_any(&self) -> &dyn Any {
            self
        }

        fn is_equal(&self, other: &dyn HookHandler) -> bool {
            other
                .as_any()
                .downcast_ref::<Self>()
                .is_some_and(|other| Arc::ptr_eq(&other.seen, &self.seen))
        }
    }

    /// `afterSwap` gets the pool that the native swap left, and the swap's fees only when its
    /// handler asks for them.
    #[rstest]
    #[case::without_fees(false)]
    #[case::with_fees(true)]
    fn test_after_swap_pool(#[case] wants_fees: bool) {
        let (token_in, token_out) = basic_v4_test_pool_tokens(true);
        let amount_in = BigUint::from(1_000_000_000_000_000u64);
        let hookless = create_basic_v4_test_pool()
            .get_amount_out(amount_in.clone(), &token_in, &token_out)
            .expect("hookless swap should succeed");
        let after = hookless
            .new_state
            .as_any()
            .downcast_ref::<UniswapV4State>()
            .expect("the swap returns a V4 state");

        let seen = Arc::new(std::sync::Mutex::new(None));
        let mut pool = create_basic_v4_test_pool();
        pool.set_hook_handler(Box::new(RecordingAfterSwapHook {
            wants_fees,
            seen: Arc::clone(&seen),
        }));
        pool.get_amount_out(amount_in, &token_in, &token_out)
            .expect("hooked swap should succeed");

        let pool_after_swap = seen
            .lock()
            .unwrap()
            .clone()
            .expect("afterSwap ran");
        assert_eq!(
            (pool_after_swap.sqrt_price, pool_after_swap.tick, pool_after_swap.liquidity),
            (after.sqrt_price, after.tick.value(), after.liquidity)
        );
        assert_ne!(pool_after_swap.sqrt_price, pool.sqrt_price);
        assert_eq!(
            pool_after_swap
                .fees
                .is_some_and(|fees| !fees.fee_growth.is_zero()),
            wants_fees
        );
    }

    /// Hook that charges a fee as `EpochHook` (`0x3af656de4507e822ccd86acf235198c3bba3e0cc` on
    /// mainnet) does. `beforeSwap` stores the fee with TSTORE. When token 0 goes in, `beforeSwap`
    /// also takes the fee from the input, and `afterSwap` refuses the swap unless the pool took
    /// the rest of the input. When token 1 goes in, `afterSwap` takes the fee from the output.
    #[derive(Debug, Clone, PartialEq, Eq)]
    struct TransientFeeTestHook;

    const TRANSIENT_FEE_SLOT: U256 = U256::from_limbs([7, 0, 0, 0]);
    const TRANSIENT_FEE: u64 = 4_321;

    impl HookHandler for TransientFeeTestHook {
        fn address(&self) -> Address {
            construct_hook_address(&[
                HookOptions::BeforeSwap,
                HookOptions::AfterSwap,
                HookOptions::AfterSwapReturnsDelta,
            ])
        }

        fn before_swap(
            &self,
            params: BeforeSwapParameters,
            _: Option<HashMap<Address, HashMap<U256, U256>>>,
            _: Option<HashMap<Address, HashMap<U256, U256>>>,
        ) -> Result<WithGasEstimate<BeforeSwapOutput>, SimulationError> {
            let stored_fee = HashMap::from([(TRANSIENT_FEE_SLOT, U256::from(TRANSIENT_FEE))]);
            // A positive specified delta: the hook keeps the fee out of the input.
            let input_fee = if params.swap_params.zero_for_one {
                BeforeSwapDelta(I256::from_raw(U256::from(TRANSIENT_FEE) << 128))
            } else {
                BeforeSwapDelta(I256::ZERO)
            };
            Ok(WithGasEstimate {
                gas_estimate: 0,
                result: BeforeSwapOutput {
                    amount_delta: input_fee,
                    fee: U24::ZERO,
                    overwrites: HashMap::new(),
                    transient_storage: HashMap::from([(self.address(), stored_fee)]),
                },
            })
        }

        fn after_swap(
            &self,
            params: AfterSwapParameters,
            _: Option<HashMap<Address, HashMap<U256, U256>>>,
            transient_storage: Option<HashMap<Address, HashMap<U256, U256>>>,
        ) -> Result<WithGasEstimate<AfterSwapDelta>, SimulationError> {
            let fee = transient_storage
                .unwrap_or_default()
                .get(&self.address())
                .and_then(|slots| slots.get(&TRANSIENT_FEE_SLOT))
                .map_or(0, |fee| fee.to::<u64>());
            if !params.swap_params.zero_for_one {
                return Ok(WithGasEstimate { gas_estimate: 0, result: I128::unchecked_from(fee) });
            }
            let requested = params
                .swap_params
                .amount_specified
                .unsigned_abs();
            let taken = params.delta.amount0().unsigned_abs();
            if U256::from(taken) + U256::from(fee) != requested {
                return Err(SimulationError::FatalError("PartialFill()".into()));
            }
            Ok(WithGasEstimate { gas_estimate: 0, result: I128::ZERO })
        }

        fn fee(&self, _: &UniswapV4State, _: SwapParams) -> Result<f64, SimulationError> {
            Err(SimulationError::RecoverableError("not implemented".into()))
        }

        fn spot_price(&self, _: &Token, _: &Token) -> Result<f64, SimulationError> {
            Err(SimulationError::RecoverableError("not implemented".into()))
        }

        fn get_amount_ranges(&self, _: Bytes, _: Bytes) -> Result<AmountRanges, SimulationError> {
            Err(SimulationError::RecoverableError("not implemented".into()))
        }

        fn delta_transition(
            &mut self,
            _: ProtocolStateDelta,
            _: &HashMap<Bytes, Token>,
            _: &Balances,
        ) -> Result<(), TransitionError> {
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

    /// On chain, `beforeSwap` and `afterSwap` run in one transaction, so `afterSwap` reads the
    /// fee that `beforeSwap` stored with TSTORE. Its delta holds the input that the pool took, as
    /// `Pool.swap` returns it.
    #[rstest]
    #[case::fee_from_input(true)]
    #[case::fee_from_output(false)]
    fn test_after_swap_transient_storage(#[case] zero_for_one: bool) {
        let (token_in, token_out) = basic_v4_test_pool_tokens(zero_for_one);
        let amount_in = 1_000_000_000_000_000u64;
        let (pool_input, output_fee) =
            if zero_for_one { (amount_in - TRANSIENT_FEE, 0) } else { (amount_in, TRANSIENT_FEE) };
        let hookless = create_basic_v4_test_pool()
            .get_amount_out(BigUint::from(pool_input), &token_in, &token_out)
            .expect("hookless swap should succeed");

        let mut pool = create_basic_v4_test_pool();
        pool.set_hook_handler(Box::new(TransientFeeTestHook));
        let hooked = pool
            .get_amount_out(BigUint::from(amount_in), &token_in, &token_out)
            .expect("hooked swap should succeed");

        assert_eq!(hooked.amount, hookless.amount - BigUint::from(output_fee));
    }

    /// A hook's `after_swap` refusal reaches the caller as `InvalidInput`, as a `before_swap` one
    /// does; any other `after_swap` failure is fatal.
    #[rstest]
    #[case::refusal_passes_through(AfterSwapFailure::Refuses, true)]
    #[case::other_failure_is_fatal(AfterSwapFailure::CannotSimulate, false)]
    fn test_after_swap_failure_reaches_the_caller_by_kind(
        #[case] failure: AfterSwapFailure,
        #[case] expect_invalid_input: bool,
    ) {
        let (token_in, token_out) = basic_v4_test_pool_tokens(true);
        let mut pool = create_basic_v4_test_pool();
        pool.set_hook_handler(Box::new(AfterSwapTestHook {
            address: construct_hook_address(&[HookOptions::AfterSwap]),
            delta: I128::ZERO,
            analytic_fee_bps: None,
            spot_price_override: None,
            after_swap_failure: Some(failure),
        }));

        let result =
            pool.get_amount_out(BigUint::from(1_000_000_000_000_000u64), &token_in, &token_out);

        match result {
            Err(SimulationError::InvalidInput(msg, None)) if expect_invalid_input => {
                assert_eq!(msg, "refused by the hook");
            }
            Err(SimulationError::FatalError(msg)) if !expect_invalid_input => {
                assert!(msg.starts_with("AfterSwap hook simulation failed"), "{msg}");
            }
            other => panic!("expected the {failure:?} failure, got {other:?}"),
        }
    }

    /// Hook that fills part of an exact-in swap from its own inventory, the way a limit order
    /// does: only when the taker's price limit reaches the order's price.
    #[derive(Debug, Clone, PartialEq, Eq)]
    struct LimitOrderTestHook {
        fill_sqrt_price: U256,
        /// Input the hook takes from the taker, and output it pays back, when it fills.
        fill_in: u128,
        fill_out: u128,
    }

    impl LimitOrderTestHook {
        fn fill_delta(&self) -> BeforeSwapDelta {
            let specified = U256::from(self.fill_in) << 128;
            // The hook pays the output, so the unspecified delta is `-fill_out`, in two's
            // complement over the lower 128 bits.
            let unspecified = U256::from(self.fill_out.wrapping_neg());
            BeforeSwapDelta(I256::from_raw(specified | unspecified))
        }
    }

    impl HookHandler for LimitOrderTestHook {
        fn address(&self) -> Address {
            construct_hook_address(&[HookOptions::BeforeSwap, HookOptions::BeforeSwapReturnsDelta])
        }

        fn before_swap(
            &self,
            params: BeforeSwapParameters,
            _: Option<HashMap<Address, HashMap<U256, U256>>>,
            _: Option<HashMap<Address, HashMap<U256, U256>>>,
        ) -> Result<WithGasEstimate<BeforeSwapOutput>, SimulationError> {
            let limit = params.swap_params.sqrt_price_limit;
            let limit_reaches_order = if params.swap_params.zero_for_one {
                limit <= self.fill_sqrt_price
            } else {
                limit >= self.fill_sqrt_price
            };
            let amount_delta =
                if limit_reaches_order { self.fill_delta() } else { BeforeSwapDelta(I256::ZERO) };
            Ok(WithGasEstimate {
                gas_estimate: 0,
                result: BeforeSwapOutput {
                    amount_delta,
                    fee: U24::ZERO,
                    overwrites: HashMap::new(),
                    transient_storage: HashMap::new(),
                },
            })
        }

        fn after_swap(
            &self,
            _: AfterSwapParameters,
            _: Option<HashMap<Address, HashMap<U256, U256>>>,
            _: Option<HashMap<Address, HashMap<U256, U256>>>,
        ) -> Result<WithGasEstimate<AfterSwapDelta>, SimulationError> {
            Err(SimulationError::FatalError("hook has no afterSwap permission".into()))
        }

        fn fee(&self, _: &UniswapV4State, _: SwapParams) -> Result<f64, SimulationError> {
            Err(SimulationError::RecoverableError("not implemented".into()))
        }

        fn spot_price(&self, _: &Token, _: &Token) -> Result<f64, SimulationError> {
            Err(SimulationError::RecoverableError("not implemented".into()))
        }

        fn get_amount_ranges(&self, _: Bytes, _: Bytes) -> Result<AmountRanges, SimulationError> {
            Err(SimulationError::RecoverableError("not implemented".into()))
        }

        fn delta_transition(
            &mut self,
            _: ProtocolStateDelta,
            _: &HashMap<Bytes, Token>,
            _: &Balances,
        ) -> Result<(), TransitionError> {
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

    /// `beforeSwap` sees the full-range price limit the executor sends on chain, so a hook that
    /// fills only at a price beyond the pool's current one is quoted as filling.
    #[rstest]
    #[case::zero_for_one(true)]
    #[case::one_for_zero(false)]
    fn test_before_swap_limit_order_fill(#[case] zero_for_one: bool) {
        let (token_in, token_out) = basic_v4_test_pool_tokens(zero_for_one);
        let amount_in = 1_000_000_000_000_000_000u128;
        let fill_in = amount_in / 2;
        let fill_out = 123_456_789u128;

        let mut pool = create_basic_v4_test_pool();
        // An order one percent past the current price, in the direction the swap moves it.
        let fill_sqrt_price = if zero_for_one {
            pool.sqrt_price * U256::from(99u8) / U256::from(100u8)
        } else {
            pool.sqrt_price * U256::from(101u8) / U256::from(100u8)
        };
        let remainder = create_basic_v4_test_pool()
            .get_amount_out(BigUint::from(amount_in - fill_in), &token_in, &token_out)
            .expect("hookless swap of the remainder should succeed");

        pool.set_hook_handler(Box::new(LimitOrderTestHook { fill_sqrt_price, fill_in, fill_out }));
        let quote = pool
            .get_amount_out(BigUint::from(amount_in), &token_in, &token_out)
            .expect("hooked swap should succeed");

        assert_eq!(quote.amount, remainder.amount + BigUint::from(fill_out));
    }

    const FEELESS_POOL_LIQUIDITY: u128 = 100_000_000_000_000_000_000; // 100e18

    /// A pool with no LP fee and no protocol fee, holding a single position that spans the whole
    /// walkable tick range, so every difference between a hooked and a hookless answer is the
    /// hook's doing alone.
    fn create_feeless_v4_test_pool(liquidity: u128) -> UniswapV4State {
        create_v4_test_pool_with_lp_fee(liquidity, 0)
    }

    /// The pool of [`create_feeless_v4_test_pool`] charging an LP fee of `lp_fee` pips.
    fn create_v4_test_pool_with_lp_fee(liquidity: u128, lp_fee: u32) -> UniswapV4State {
        create_v4_test_pool_at_price(liquidity, lp_fee, 2, 1)
    }

    /// A pool trading `amount1` raw units of `currency1` for `amount0` of `currency0`, charging an
    /// LP fee of `lp_fee` pips, with one position spanning 46080 ticks either side of that price.
    fn create_v4_test_pool_at_price(
        liquidity: u128,
        lp_fee: u32,
        amount1: u64,
        amount0: u64,
    ) -> UniswapV4State {
        let sqrt_price = get_sqrt_price_q96(U256::from(amount1), U256::from(amount0))
            .expect("the price has a square root");
        let tick = get_tick_at_sqrt_ratio(sqrt_price).expect("the sqrt price maps to a tick");
        let center = tick / 60 * 60;
        let position = i128::try_from(FEELESS_POOL_LIQUIDITY).unwrap();

        UniswapV4State::new(
            liquidity,
            sqrt_price,
            UniswapV4Fees { zero_for_one: 0, one_for_zero: 0, lp_fee },
            tick,
            60,
            vec![
                TickInfo::new(center - 46_080, position).unwrap(),
                TickInfo::new(center + 46_080, -position).unwrap(),
            ],
        )
        .expect("the pool builds")
    }

    fn pons_test_handler() -> PonsV2HookHandler {
        PonsV2HookHandler::new(PONS_V2_HOOK_ROBINHOOD, 100, 100)
    }

    /// A pool whose `hooks` attribute is the zero address carries no handler, so it prices
    /// through `core_spot_price`: the documented `ProtocolSim::spot_price` contract, which is the
    /// buy price `P / (1 − f)` rather than the sell-side price `P · (1 − f)`. Pinned to a concrete
    /// number in both token orderings.
    #[test]
    fn hookless_spot_price_is_the_documented_buy_price_with_lp_fee_markup() {
        const LP_FEE_PIPS: u32 = 3_000;
        const LP_FEE: f64 = LP_FEE_PIPS as f64 / 1_000_000.0;
        const LIQUIDITY: u128 = 100_000_000_000_000_000_000; // 100e18
        const TOLERANCE: f64 = 1e-12;

        let sqrt_price = get_sqrt_price_q96(U256::from(20_000_000u64), U256::from(10_000_000u64))
            .expect("a price of two has a square root");
        let tick = get_tick_at_sqrt_ratio(sqrt_price).expect("the sqrt price maps to a tick");
        let pool = UniswapV4State::new(
            LIQUIDITY,
            sqrt_price,
            UniswapV4Fees { zero_for_one: 0, one_for_zero: 0, lp_fee: LP_FEE_PIPS },
            tick,
            60,
            vec![
                TickInfo::new(-46_080, i128::try_from(LIQUIDITY).unwrap()).unwrap(),
                TickInfo::new(46_080, -(i128::try_from(LIQUIDITY).unwrap())).unwrap(),
            ],
        )
        .expect("the pool builds");

        assert!(pool.hook.is_none(), "the pinned values only hold with no hook handler");

        let (t0, t1) = (token_x(), token_y());
        let pre_fee = sqrt_price_q96_to_f64(sqrt_price, t0.decimals, t1.decimals)
            .expect("the sqrt price converts to a price");

        let expected_buy_t0 = pre_fee / (1.0 - LP_FEE);
        let expected_buy_t1 = (1.0 / pre_fee) / (1.0 - LP_FEE);

        let buy_t0 = pool
            .spot_price(&t0, &t1)
            .expect("a hookless pool always prices");
        let buy_t1 = pool
            .spot_price(&t1, &t0)
            .expect("a hookless pool always prices");

        assert!(
            (buy_t0 / expected_buy_t0 - 1.0).abs() < TOLERANCE,
            "buying t0 quoted {buy_t0}, expected {expected_buy_t0}"
        );
        assert!(
            (buy_t1 / expected_buy_t1 - 1.0).abs() < TOLERANCE,
            "buying t1 quoted {buy_t1}, expected {expected_buy_t1}"
        );
    }

    /// Pons takes its cut out of the swap's output, so buying one `base` through it costs
    /// `core / (1 − rate)` of `quote`. At 100 + 100 bps that is `1 / 0.98` of the hookless
    /// price: above it, never below.
    #[rstest]
    #[case::base_is_currency0(true)]
    #[case::base_is_currency1(false)]
    fn test_spot_price_marks_up_an_analytic_hook_fee(#[case] base_is_currency0: bool) {
        let (base, quote) = basic_v4_test_pool_tokens(base_is_currency0);
        let mut hooked = create_feeless_v4_test_pool(FEELESS_POOL_LIQUIDITY);
        hooked.set_hook_handler(Box::new(pons_test_handler()));

        let core = create_feeless_v4_test_pool(FEELESS_POOL_LIQUIDITY)
            .spot_price(&base, &quote)
            .expect("a hookless pool always prices");
        let price = hooked
            .spot_price(&base, &quote)
            .expect("the hook prices its own fee");

        assert!(price > core, "hooked {price} is not above hookless {core}");
        let ratio = price / core;
        assert!((ratio * 0.98 - 1.0).abs() < 1e-9, "hooked/hookless is {ratio}, not 1/0.98");
    }

    /// The marked-up spot price is the limit of the hooked quote as the trade shrinks: buying
    /// 1e-4 of a token out of 100e18 of liquidity executes within 1e-4 of it.
    #[rstest]
    #[case::base_is_currency0(true)]
    #[case::base_is_currency1(false)]
    fn test_hooked_spot_price_matches_a_small_hooked_buy(#[case] base_is_currency0: bool) {
        let (base, quote) = basic_v4_test_pool_tokens(base_is_currency0);
        let mut hooked = create_feeless_v4_test_pool(FEELESS_POOL_LIQUIDITY);
        hooked.set_hook_handler(Box::new(pons_test_handler()));

        let quote_in = BigUint::from(100_000_000_000_000u64);
        let base_out = hooked
            .get_amount_out(quote_in.clone(), &quote, &base)
            .expect("a tiny buy always fits the pool")
            .amount;

        let executed = quote_in.to_f64().unwrap() / base_out.to_f64().unwrap();
        let spot = hooked
            .spot_price(&base, &quote)
            .expect("the hook prices its own fee");

        assert!((executed / spot - 1.0).abs() < 1e-4, "executed {executed}, quoted {spot}");
    }

    /// A hook that prices its fee analytically is priced from the pool, not from whatever its
    /// own `spot_price` answers: the analytic rate is the whole of what it does to the price,
    /// and asking the handler would cost a simulation for no gain.
    #[rstest]
    #[case::base_is_currency0(true)]
    #[case::base_is_currency1(false)]
    fn test_spot_price_prefers_an_analytic_fee_over_the_hooks_own_price(
        #[case] base_is_currency0: bool,
    ) {
        let (base, quote) = basic_v4_test_pool_tokens(base_is_currency0);
        let mut hooked = create_feeless_v4_test_pool(FEELESS_POOL_LIQUIDITY);
        hooked.set_hook_handler(pricing_test_hook(Some(200)));

        let core = create_feeless_v4_test_pool(FEELESS_POOL_LIQUIDITY)
            .spot_price(&base, &quote)
            .expect("a hookless pool always prices");
        let price = hooked
            .spot_price(&base, &quote)
            .expect("the hook prices its own fee");

        assert_ne!(
            price, TEST_HOOK_SPOT_PRICE as f64,
            "the pool asked the hook for a price instead of marking up its own"
        );
        let ratio = price / core;
        assert!((ratio * 0.98 - 1.0).abs() < 1e-9, "hooked/hookless is {ratio}, not 1/0.98");
    }

    /// The companion of the test above: the very same handler, with nothing but its analytic fee
    /// taken away, is asked for a price and its answer is passed through. That is what the pool
    /// would return for the hook above if it consulted the handler first.
    #[rstest]
    #[case::base_is_currency0(true)]
    #[case::base_is_currency1(false)]
    fn test_spot_price_uses_the_hooks_own_price_without_an_analytic_fee(
        #[case] base_is_currency0: bool,
    ) {
        let (base, quote) = basic_v4_test_pool_tokens(base_is_currency0);
        let mut hooked = create_feeless_v4_test_pool(FEELESS_POOL_LIQUIDITY);
        hooked.set_hook_handler(pricing_test_hook(None));

        let price = hooked
            .spot_price(&base, &quote)
            .expect("the hook answers with a price");

        assert_eq!(price, TEST_HOOK_SPOT_PRICE as f64);
    }

    /// A handler that does not price its fee analytically keeps the finite-difference fallback,
    /// which reads the slope of two quotes and so cancels out a constant per-swap take. Like the
    /// closed form, it is the buy price marked up by the LP fee: the pool's price of 2 `quote`
    /// per `base` (or 1/2 the other way) divided by `1 − fee`.
    #[rstest]
    #[case::feeless_base_is_currency0(0, true)]
    #[case::feeless_base_is_currency1(0, false)]
    #[case::lp_fee_base_is_currency0(3_000, true)]
    #[case::lp_fee_base_is_currency1(3_000, false)]
    fn test_spot_price_falls_back_to_finite_difference_without_an_analytic_fee(
        #[case] lp_fee: u32,
        #[case] base_is_currency0: bool,
    ) {
        let (base, quote) = basic_v4_test_pool_tokens(base_is_currency0);
        let mut hooked = create_v4_test_pool_with_lp_fee(FEELESS_POOL_LIQUIDITY, lp_fee);
        hooked.set_hook_handler(after_swap_test_hook(&[
            HookOptions::AfterSwap,
            HookOptions::AfterSwapReturnsDelta,
        ]));

        let price = hooked
            .spot_price(&base, &quote)
            .expect("the fallback always prices");

        let mid = if base_is_currency0 { 2.0 } else { 0.5 };
        let expected = mid / (1.0 - f64::from(lp_fee) / 1_000_000.0);
        assert!((price / expected - 1.0).abs() < 1e-3, "fallback {price}, expected {expected}");
    }

    /// The fallback prices pairs whatever the tokens' decimals and price: a hundredth of a
    /// two-decimal token is a single raw unit, and a hundredth of a token worth 0.1 of a
    /// six-decimal `quote` is 1000 raw units, too few to resolve a 0.3% fee. The pool trades
    /// `quote_raw` raw `quote` for `base_raw` raw `base`, which is `mid` in whole tokens, marked up
    /// by the 0.3% fee.
    #[rstest]
    #[case::two_decimal_base(2, 18, 2, 1, 2e-16)]
    #[case::two_decimal_quote(18, 2, 2, 1, 2e16)]
    #[case::cheap_base_in_six_decimal_quote(18, 6, 1, 10_000_000_000_000, 0.1)]
    fn test_spot_price_fallback_prices_any_decimals_and_price(
        #[case] base_decimals: u32,
        #[case] quote_decimals: u32,
        #[case] quote_raw: u64,
        #[case] base_raw: u64,
        #[case] mid: f64,
    ) {
        let (mut base, mut quote) = basic_v4_test_pool_tokens(true);
        base.decimals = base_decimals;
        quote.decimals = quote_decimals;
        let mut hooked =
            create_v4_test_pool_at_price(FEELESS_POOL_LIQUIDITY, 3_000, quote_raw, base_raw);
        hooked.set_hook_handler(after_swap_test_hook(&[
            HookOptions::AfterSwap,
            HookOptions::AfterSwapReturnsDelta,
        ]));

        let price = hooked
            .spot_price(&base, &quote)
            .expect("the fallback prices the pair");

        let expected = mid / 0.997;
        assert!((price / expected - 1.0).abs() < 1e-3, "fallback {price}, expected {expected}");
    }

    /// `get_limits` reports what a swapper actually receives, so the hook's cut comes off the
    /// output. The input the pool can absorb is unchanged: the hook charges the other leg.
    #[rstest]
    #[case::zero_for_one(true)]
    #[case::one_for_zero(false)]
    fn test_get_limits_reports_the_output_net_of_an_analytic_hook_fee(#[case] zero_for_one: bool) {
        let (token_in, token_out) = basic_v4_test_pool_tokens(zero_for_one);
        let mut hooked = create_feeless_v4_test_pool(FEELESS_POOL_LIQUIDITY);
        hooked.set_hook_handler(Box::new(pons_test_handler()));

        let (hookless_in, hookless_out) = create_feeless_v4_test_pool(FEELESS_POOL_LIQUIDITY)
            .get_limits(token_in.address.clone(), token_out.address.clone())
            .expect("a pool with liquidity has limits");
        let (limit_in, limit_out) = hooked
            .get_limits(token_in.address, token_out.address)
            .expect("a pool with liquidity has limits");

        assert!(hookless_out > BigUint::zero(), "the reference pool must move some output");
        assert_eq!(limit_in, hookless_in);
        let taken = pons_test_handler()
            .fee_and_tax(biguint_to_uint(&hookless_out).unwrap())
            .expect("a pool sized output never overflows");
        assert_eq!(limit_out, &hookless_out - u256_to_biguint(taken));
        assert!(limit_out < hookless_out);
    }

    /// A handler with no analytic fee leaves the limits exactly where the pool's own liquidity
    /// puts them, so hooks that quote by simulation are unaffected.
    #[rstest]
    #[case::zero_for_one(true)]
    #[case::one_for_zero(false)]
    fn test_get_limits_unchanged_without_an_analytic_hook_fee(#[case] zero_for_one: bool) {
        let (token_in, token_out) = basic_v4_test_pool_tokens(zero_for_one);
        let mut hooked = create_feeless_v4_test_pool(FEELESS_POOL_LIQUIDITY);
        hooked.set_hook_handler(after_swap_test_hook(&[
            HookOptions::AfterSwap,
            HookOptions::AfterSwapReturnsDelta,
        ]));

        let hookless = create_feeless_v4_test_pool(FEELESS_POOL_LIQUIDITY)
            .get_limits(token_in.address.clone(), token_out.address.clone())
            .expect("a pool with liquidity has limits");
        let limits = hooked
            .get_limits(token_in.address, token_out.address)
            .expect("a pool with liquidity has limits");

        assert_eq!(limits, hookless);
    }

    /// A pool with no liquidity of its own still reports no limits: the hook does not manage the
    /// liquidity here, so there is no output for it to take a cut of.
    #[test]
    fn test_get_limits_on_a_drained_pool_is_zero_with_an_analytic_hook() {
        let (token_in, token_out) = basic_v4_test_pool_tokens(true);
        let mut drained = create_feeless_v4_test_pool(0);
        drained.set_hook_handler(Box::new(pons_test_handler()));

        let limits = drained
            .get_limits(token_in.address, token_out.address)
            .expect("a drained pool reports zero rather than failing");

        assert_eq!(limits, (BigUint::zero(), BigUint::zero()));
    }

    /// A hook that keeps the whole output leaves no price to quote. The markup would divide by
    /// zero or go negative, so the pool has to report the error instead.
    #[rstest]
    #[case::the_whole_output(10_000)]
    #[case::more_than_the_whole_output(20_000)]
    fn test_spot_price_rejects_a_hook_that_takes_the_whole_output(#[case] analytic_fee_bps: u32) {
        let mut pool = create_feeless_v4_test_pool(FEELESS_POOL_LIQUIDITY);
        pool.set_hook_handler(analytic_fee_test_hook(analytic_fee_bps));

        let error = pool
            .spot_price(&token_x(), &token_y())
            .expect_err("a rate of one or more is not a price");

        assert!(matches!(error, SimulationError::FatalError(_)), "{error:?}");
    }

    /// A hook that states its spot fees is priced as the pool's buy price at the LP fee the hook
    /// sets, marked up by the hook's own rate, and is never asked for a price of its own.
    #[rstest]
    #[case::base_is_currency0(true)]
    #[case::base_is_currency1(false)]
    fn test_spot_price_marks_up_the_hooks_lp_fee_and_hook_fee(#[case] base_is_currency0: bool) {
        let (base, quote) = basic_v4_test_pool_tokens(base_is_currency0);
        let mut hooked = create_feeless_v4_test_pool(FEELESS_POOL_LIQUIDITY);
        hooked.set_hook_handler(Box::new(ExtensionTestHook {
            spot_fees: SpotFeesAnswer::Fees(HookSpotFees {
                lp_fee_override: Some(10_000),
                hook_fee_pips: 20_000,
            }),
            ..Default::default()
        }));

        let core = create_feeless_v4_test_pool(FEELESS_POOL_LIQUIDITY)
            .spot_price(&base, &quote)
            .expect("a hookless pool always prices");
        let price = hooked
            .spot_price(&base, &quote)
            .expect("the hook states its fees");

        let ratio = price / core;
        assert!(
            (ratio * 0.99 * 0.98 - 1.0).abs() < 1e-9,
            "hooked/hookless is {ratio}, not 1/(0.99 * 0.98)"
        );
    }

    /// Without an LP fee override the pool's own LP fee stays in the price.
    #[test]
    fn test_spot_price_keeps_the_pool_lp_fee_without_an_override() {
        let mut hooked = create_basic_v4_test_pool();
        hooked.set_hook_handler(Box::new(ExtensionTestHook {
            spot_fees: SpotFeesAnswer::Fees(HookSpotFees {
                lp_fee_override: None,
                hook_fee_pips: 0,
            }),
            ..Default::default()
        }));
        let (base, quote) = basic_v4_test_pool_tokens(true);

        let price = hooked
            .spot_price(&base, &quote)
            .expect("the hook states its fees");

        assert_eq!(
            price,
            create_basic_v4_test_pool()
                .spot_price(&base, &quote)
                .expect("a hookless pool always prices")
        );
    }

    #[test]
    fn test_spot_price_rejects_hook_fees_that_take_the_whole_swap() {
        let mut pool = create_feeless_v4_test_pool(FEELESS_POOL_LIQUIDITY);
        pool.set_hook_handler(Box::new(ExtensionTestHook {
            spot_fees: SpotFeesAnswer::Fees(HookSpotFees {
                lp_fee_override: None,
                hook_fee_pips: 1_000_000,
            }),
            ..Default::default()
        }));

        let error = pool
            .spot_price(&token_x(), &token_y())
            .expect_err("a rate of one is not a price");

        assert!(matches!(error, SimulationError::FatalError(_)), "{error:?}");
    }

    /// An error from `spot_fees` stops the pool from pricing, and keeps its kind.
    #[rstest]
    #[case::refusal(SpotFeesAnswer::Refuses, true)]
    #[case::failure(SpotFeesAnswer::Fails, false)]
    fn test_spot_price_reports_the_error_of_spot_fees(
        #[case] answer: SpotFeesAnswer,
        #[case] is_invalid_input: bool,
    ) {
        let mut pool = create_feeless_v4_test_pool(FEELESS_POOL_LIQUIDITY);
        pool.set_hook_handler(Box::new(ExtensionTestHook {
            spot_fees: answer,
            ..Default::default()
        }));

        let error = pool
            .spot_price(&token_x(), &token_y())
            .expect_err("the hook's error stops the pricing");

        assert_eq!(
            matches!(error, SimulationError::InvalidInput(..)),
            is_invalid_input,
            "{error:?}"
        );
    }

    /// `get_limits` reports the input a hook bounds and the output a swap of that input returns.
    #[test]
    fn test_get_limits_reports_the_hooks_max_amount_in() {
        let max_in = U256::from(1_000_000_000_000_000u64);
        let mut pool = create_feeless_v4_test_pool(FEELESS_POOL_LIQUIDITY);
        pool.set_hook_handler(Box::new(ExtensionTestHook {
            max_amount_in: Some(max_in),
            ..Default::default()
        }));
        let (token_in, token_out) = basic_v4_test_pool_tokens(true);

        let limits = pool
            .get_limits(token_in.address.clone(), token_out.address.clone())
            .expect("the hook bounds the limits");

        let quote = pool
            .get_amount_out(u256_to_biguint(max_in), &token_in, &token_out)
            .expect("the bounded input swaps");
        assert_eq!(limits, (u256_to_biguint(max_in), quote.amount));
    }

    #[test]
    fn test_get_limits_reports_zero_when_the_hook_allows_no_input() {
        let mut pool = create_feeless_v4_test_pool(FEELESS_POOL_LIQUIDITY);
        pool.set_hook_handler(Box::new(ExtensionTestHook {
            max_amount_in: Some(U256::ZERO),
            ..Default::default()
        }));
        let (token_in, token_out) = basic_v4_test_pool_tokens(true);

        let limits = pool
            .get_limits(token_in.address, token_out.address)
            .expect("a zero bound is a limit");

        assert_eq!(limits, (BigUint::zero(), BigUint::zero()));
    }

    /// `check_swap_outcome` sees the price the swap ended at, and its error refuses the swap.
    #[rstest]
    #[case::ends_below_the_floor(U256::MAX, true)]
    #[case::ends_above_the_floor(U256::ZERO, false)]
    fn test_get_amount_out_refuses_a_swap_outcome_the_hook_rejects(
        #[case] floor: U256,
        #[case] refused: bool,
    ) {
        let mut pool = create_feeless_v4_test_pool(FEELESS_POOL_LIQUIDITY);
        pool.set_hook_handler(Box::new(ExtensionTestHook {
            outcome_check: OutcomeCheckAnswer::RefusesBelow(floor),
            ..Default::default()
        }));
        let (token_in, token_out) = basic_v4_test_pool_tokens(true);

        let result =
            pool.get_amount_out(BigUint::from(1_000_000_000_000_000u64), &token_in, &token_out);

        match result {
            Err(SimulationError::InvalidInput(msg, None)) if refused => {
                assert_eq!(msg, "the swap ends below the floor");
            }
            Ok(_) if !refused => {}
            other => panic!("expected refused = {refused}, got {other:?}"),
        }
    }

    /// A `check_swap_outcome` error other than `InvalidInput` means the hook cannot be simulated,
    /// so `get_amount_out` reports it as `FatalError`, as it does for `before_swap` and
    /// `after_swap`.
    #[test]
    fn test_get_amount_out_reports_a_failing_outcome_check_as_fatal() {
        let mut pool = create_feeless_v4_test_pool(FEELESS_POOL_LIQUIDITY);
        pool.set_hook_handler(Box::new(ExtensionTestHook {
            outcome_check: OutcomeCheckAnswer::Fails,
            ..Default::default()
        }));
        let (token_in, token_out) = basic_v4_test_pool_tokens(true);

        let result =
            pool.get_amount_out(BigUint::from(1_000_000_000_000_000u64), &token_in, &token_out);

        assert!(
            matches!(&result, Err(SimulationError::FatalError(msg))
                if msg.starts_with("CheckSwapOutcome hook simulation failed")),
            "{result:?}"
        );
    }

    /// The address of the hook `handler_after_swap` installed in a quote's returned state.
    fn hook_address_of(state: &dyn ProtocolSim) -> Address {
        state
            .as_any()
            .downcast_ref::<UniswapV4State>()
            .and_then(|state| state.hook.as_ref())
            .expect("a hooked pool")
            .address()
    }

    /// The hook `handler_after_swap` returns is the one the state a quote returns carries, the
    /// quote is the hookless one, and the state quoted from keeps its own hook.
    #[test]
    fn test_get_amount_out_installs_the_hook_after_the_swap() {
        let installed = Address::repeat_byte(7);
        let (token_in, token_out) = basic_v4_test_pool_tokens(true);
        let amount_in = BigUint::from(1_000_000_000_000_000u64);
        let hookless = create_feeless_v4_test_pool(FEELESS_POOL_LIQUIDITY)
            .get_amount_out(amount_in.clone(), &token_in, &token_out)
            .expect("the hookless swap");
        let mut pool = create_feeless_v4_test_pool(FEELESS_POOL_LIQUIDITY);
        pool.set_hook_handler(Box::new(ExtensionTestHook {
            handler_after_swap: HandlerAfterSwapAnswer::ReplaceWithAddress(installed),
            ..Default::default()
        }));

        let quote = pool
            .get_amount_out(amount_in, &token_in, &token_out)
            .expect("the swap");

        assert_eq!(hook_address_of(quote.new_state.as_ref()), installed);
        assert_eq!(hook_address_of(&pool), Address::ZERO);
        assert_eq!(quote.amount, hookless.amount);
        assert_eq!(quote.gas, hookless.gas);
    }

    /// A hook that answers `None` stays in the returned state.
    #[test]
    fn test_get_amount_out_keeps_the_hook_that_answers_none() {
        let (token_in, token_out) = basic_v4_test_pool_tokens(true);
        let mut pool = create_feeless_v4_test_pool(FEELESS_POOL_LIQUIDITY);
        pool.set_hook_handler(Box::new(ExtensionTestHook {
            address: Address::repeat_byte(3),
            ..Default::default()
        }));

        let quote = pool
            .get_amount_out(BigUint::from(1_000_000_000_000_000u64), &token_in, &token_out)
            .expect("the swap");

        assert_eq!(hook_address_of(quote.new_state.as_ref()), Address::repeat_byte(3));
    }

    /// A hook that takes the whole input in `beforeSwap` leaves the pool leg a no-op: the quote's
    /// gas is the no-op swap's 3,000, the hook's frame and the PoolManager's dispatch of the one
    /// call, with no route charge on top.
    #[test]
    fn test_get_amount_out_of_a_hook_taking_the_whole_input_charges_the_noop_swap() {
        let (token_in, token_out) = basic_v4_test_pool_tokens(true);
        let mut pool = create_feeless_v4_test_pool(FEELESS_POOL_LIQUIDITY);
        pool.set_hook_handler(Box::new(ExtensionTestHook {
            takes_whole_input: Some(WHOLE_INPUT_TEST_HOOK_GAS),
            ..Default::default()
        }));

        let quote = pool
            .get_amount_out(BigUint::from(1_000_000u64), &token_in, &token_out)
            .expect("the swap");

        assert_eq!(quote.amount, BigUint::from(1_000_000u64));
        assert_eq!(
            quote.gas,
            BigUint::from(3_000 + WHOLE_INPUT_TEST_HOOK_GAS + PM_PER_HOOK_CALL_OVERHEAD)
        );
    }

    /// A refusal of `handler_after_swap` reaches the caller as `InvalidInput`, and any other
    /// error as `FatalError`, as for the other hook calls.
    #[rstest]
    #[case::refusal_passes_through(HandlerAfterSwapAnswer::Refuses, true)]
    #[case::other_failure_is_fatal(HandlerAfterSwapAnswer::Fails, false)]
    fn test_get_amount_out_maps_a_handler_after_swap_error_by_kind(
        #[case] answer: HandlerAfterSwapAnswer,
        #[case] expect_invalid_input: bool,
    ) {
        let (token_in, token_out) = basic_v4_test_pool_tokens(true);
        let mut pool = create_feeless_v4_test_pool(FEELESS_POOL_LIQUIDITY);
        pool.set_hook_handler(Box::new(ExtensionTestHook {
            handler_after_swap: answer,
            ..Default::default()
        }));

        let result =
            pool.get_amount_out(BigUint::from(1_000_000_000_000_000u64), &token_in, &token_out);

        match result {
            Err(SimulationError::InvalidInput(msg, None)) if expect_invalid_input => {
                assert_eq!(msg, "the hook refuses the swap");
            }
            Err(SimulationError::FatalError(msg)) if !expect_invalid_input => {
                assert!(msg.starts_with("HandlerAfterSwap hook simulation failed"), "{msg}");
            }
            other => panic!("expected the {answer:?} answer by kind, got {other:?}"),
        }
    }

    fn pool_target_price_params() -> QueryPoolSwapParams {
        QueryPoolSwapParams::new(
            token_x(),
            token_y(),
            SwapConstraint::PoolTargetPrice {
                target: Price::new(BigUint::from(2_000_000u64), BigUint::from(1_010_000u64)),
                tolerance: 0f64,
                min_amount_in: None,
                max_amount_in: None,
            },
        )
    }

    /// `query_pool_swap` runs the pool's swap math without the hook, so it refuses a direction
    /// whose fees the hook sets, and fails as `spot_fees` does.
    #[rstest]
    #[case::no_fees(SpotFeesAnswer::NoFees, "ok")]
    #[case::fees(
        SpotFeesAnswer::Fees(HookSpotFees { lp_fee_override: Some(500), hook_fee_pips: 100 }),
        "invalid_input"
    )]
    #[case::refusal(SpotFeesAnswer::Refuses, "invalid_input")]
    #[case::failure(SpotFeesAnswer::Fails, "fatal")]
    fn test_query_pool_swap_declines_a_direction_whose_fees_the_hook_sets(
        #[case] answer: SpotFeesAnswer,
        #[case] expected: &str,
    ) {
        let mut pool = create_basic_v4_test_pool();
        pool.set_hook_handler(Box::new(ExtensionTestHook {
            spot_fees: answer,
            ..Default::default()
        }));

        let result = pool.query_pool_swap(&pool_target_price_params());

        let outcome = match &result {
            Ok(_) => "ok",
            Err(SimulationError::InvalidInput(..)) => "invalid_input",
            Err(SimulationError::FatalError(_)) => "fatal",
            Err(_) => "other",
        };
        assert_eq!(outcome, expected, "{result:?}");
    }

    #[test]
    fn test_get_limits_with_hook_managed_liquidity_no_ranges_entrypoint() {
        // This test demonstrates the experimental limit finding logic for hooks that:
        // 1. Manage liquidity (pool has no liquidity & no ticks)
        // 2. Don't have get_amount_ranges entrypoint

        let block = BlockHeader {
            number: 22689128,
            hash: Bytes::from_str(
                "0xfbfa716523d25d6d5248c18d001ca02b1caf10cabd1ab7321465e2262c41157b",
            )
            .expect("Invalid block hash"),
            timestamp: 1749739055,
            ..Default::default()
        };

        let hook_address: Address = Address::from_str("0x69058613588536167ba0aa94f0cc1fe420ef28a8")
            .expect("Invalid hook address");

        let db = SimulationDB::new(
            get_client(None).expect("Failed to create client"),
            get_runtime().expect("Failed to get runtime"),
            Some(block),
        );
        let engine = create_engine(db, true).expect("Failed to create simulation engine");
        let pool_manager = Address::from_str("0x000000000004444c5dc75cb358380d2e3de08a90")
            .expect("Invalid pool manager address");

        // Create a GenericVMHookHandler without limits_entrypoint
        // This will trigger the "not set" error path and use experimental limit finding
        let hook_handler = GenericVMHookHandler::new(
            hook_address,
            engine,
            pool_manager,
            HashMap::new(),
            HashMap::new(),
            None,
            true, // Euler hook
        )
        .unwrap();

        // Create a UniswapV4State with NO liquidity and NO ticks (hook manages all liquidity)
        let mut usv4_state = UniswapV4State::new(
            0, // no liquidity - hook provides it
            U256::from_str("4295128740").unwrap(),
            UniswapV4Fees { zero_for_one: 100, one_for_zero: 90, lp_fee: 500 },
            0,      // current tick
            1,      // tick spacing
            vec![], // no ticks - hook manages liquidity
        )
        .unwrap();

        usv4_state.set_hook_handler(Box::new(hook_handler));

        let token_in = usdc().address;
        let token_out = weth().address;

        let (amount_in_limit, amount_out_limit) = usv4_state
            .get_limits(token_in, token_out)
            .expect("Should find limits through experimental swapping");

        // Assuming pool supply doesn't change drastically at time of this test
        // At least 1 million USDC, not more than 100 million USDC
        assert!(amount_in_limit > BigUint::from(10u64).pow(12));
        assert!(amount_in_limit < BigUint::from(10u64).pow(14));

        // At least 100 ETH, not more than 10 000 ETH
        assert!(amount_out_limit > BigUint::from(10u64).pow(20));
        assert!(amount_out_limit < BigUint::from(10u64).pow(22));
    }

    #[rstest]
    #[case::high_liquidity(u128::MAX / 2)] // Very large liquidity
    #[case::medium_liquidity(10000000000000000000u128)] // Moderate liquidity: 10e18
    #[case::minimal_liquidity(1000u128)] // Very small liquidity
    fn test_find_max_amount(#[case] liquidity: u128) {
        // Use fixed configuration for all test cases
        let fees = UniswapV4Fees { zero_for_one: 100, one_for_zero: 100, lp_fee: 100 };
        let tick_spacing = 60;
        let ticks = vec![
            TickInfo::new(-600, i128::try_from(liquidity / 4).unwrap()).unwrap(),
            TickInfo::new(600, -(i128::try_from(liquidity / 4).unwrap())).unwrap(),
        ];

        let usv4_state = UniswapV4State::new(
            liquidity,
            U256::from_str("79228162514264337593543950336").unwrap(),
            fees,
            0,
            tick_spacing,
            ticks,
        )
        .unwrap();

        let token_in = usdc();
        let token_out = weth();

        let (max_amount_in, _max_amount_out) = usv4_state.find_max_amount(&token_in, &token_out);

        let success = usv4_state
            .get_amount_out(max_amount_in.clone(), &token_in, &token_out)
            .is_ok();
        assert!(success, "Should be able to swap the exact max amount.");

        let one_more = &max_amount_in + BigUint::from(1u64);
        let should_fail = usv4_state
            .get_amount_out(one_more, &token_in, &token_out)
            .is_err();
        assert!(should_fail, "Swapping max_amount + 1 should fail.");
    }

    #[test]
    fn test_calculate_swap_fees_with_override() {
        // Test that calculate_swap_fees_pips works correctly with overridden fees
        let fees = UniswapV4Fees::new(100, 90, 500);

        // Without override, should use UniswapV4 formula: protocol + lp - (protocol * lp /
        // 1_000_000)
        let total_zero_for_one = fees
            .calculate_swap_fees_pips(true, None)
            .unwrap();
        // 100 + 500 - (100 * 500 / 1_000_000) = 600 - 0 = 600 (rounded down)
        assert_eq!(total_zero_for_one, 600);

        // With override, should use override fee + protocol fee with same formula
        let total_with_override = fees
            .calculate_swap_fees_pips(true, Some(1000))
            .unwrap();
        // 100 + 1000 - (100 * 1000 / 1_000_000) = 1100 - 0 = 1100 (rounded down)
        assert_eq!(total_with_override, 1100);
    }

    #[test]
    fn test_max_combined_fees_stays_valid() {
        // Test that even with max protocol + max LP fees, we stay under compute_swap_step limit
        let fees = UniswapV4Fees::new(1000, 1000, 1000);
        let total = fees
            .calculate_swap_fees_pips(true, Some(lp_fee::MAX_LP_FEE))
            .unwrap();

        // Using UniswapV4 formula: 1000 + 1000000 - (1000 * 1000000 / 1_000_000)
        // = 1001000 - 1000 = 1000000
        assert_eq!(total, 1_000_000);
    }

    #[test]
    fn test_get_limits_graceful_underflow() {
        // Verifies graceful handling of liquidity underflow in get_limits for V4
        let usv4_state = UniswapV4State::new(
            1000000,
            U256::from_str("79228162514264337593543950336").unwrap(), // 1:1 price
            UniswapV4Fees { zero_for_one: 0, one_for_zero: 0, lp_fee: 3000 },
            0,
            60,
            vec![
                // A tick with net_liquidity > current_liquidity
                // When zero_for_one=true, this gets negated and would cause underflow
                TickInfo {
                    index: -60,
                    net_liquidity: 2000000, // 2x current liquidity
                    sqrt_price: U256::from_str("79051508376726796163471739988").unwrap(),
                },
            ],
        )
        .unwrap();

        let usdc = usdc();
        let weth = weth();

        let (limit_in, limit_out) = usv4_state
            .get_limits(usdc.address, weth.address)
            .unwrap();

        // Should return some conservative limits
        assert!(limit_in > BigUint::zero());
        assert!(limit_out > BigUint::zero());
    }

    // Tests based on Uniswap V4's ProtocolFeeLibrary.t.sol
    // See: https://github.com/Uniswap/v4-core/blob/main/test/libraries/ProtocolFeeLibrary.t.sol

    /// Maximum protocol fee in pips (1000 = 0.1%)
    const MAX_PROTOCOL_FEE: u32 = 1000;

    #[rstest]
    #[case::max_protocol_and_max_lp(MAX_PROTOCOL_FEE, lp_fee::MAX_LP_FEE, lp_fee::MAX_LP_FEE)]
    #[case::max_protocol_with_3000_lp(MAX_PROTOCOL_FEE, 3000, 3997)]
    #[case::max_protocol_with_zero_lp(MAX_PROTOCOL_FEE, 0, MAX_PROTOCOL_FEE)]
    #[case::zero_protocol_zero_lp(0, 0, 0)]
    #[case::zero_protocol_with_1000_lp(0, 1000, 1000)]
    fn test_calculate_swap_fees_uniswap_test_cases(
        #[case] protocol_fee: u32,
        #[case] lp_fee: u32,
        #[case] expected: u32,
    ) {
        let fees = UniswapV4Fees::new(protocol_fee, protocol_fee, lp_fee);
        let result = fees
            .calculate_swap_fees_pips(true, None)
            .unwrap();
        assert_eq!(result, expected);
    }

    #[test]
    fn test_calculate_swap_fees_with_dynamic_fee() {
        // Test that dynamic fees default to 0 when no override is provided
        let fees = UniswapV4Fees::new(100, 90, lp_fee::DYNAMIC_FEE_FLAG);

        // Without override, dynamic fee should be treated as 0
        let total_zero_for_one = fees
            .calculate_swap_fees_pips(true, None)
            .unwrap();
        // 100 + 0 - (100 * 0 / 1_000_000) = 100
        assert_eq!(total_zero_for_one, 100);

        // With override, should use the override value
        let total_with_override = fees
            .calculate_swap_fees_pips(true, Some(500))
            .unwrap();
        // 100 + 500 - (100 * 500 / 1_000_000) = 600 - 0 = 600
        assert_eq!(total_with_override, 600);
    }

    #[test]
    fn test_calculate_swap_fees_direction_matters() {
        // Test that zero_for_one direction affects which protocol fee is used
        let fees = UniswapV4Fees::new(100, 200, 500);

        let zero_for_one_fee = fees
            .calculate_swap_fees_pips(true, None)
            .unwrap();
        // 100 + 500 - (100 * 500 / 1_000_000) = 600 - 0 = 600
        assert_eq!(zero_for_one_fee, 600);

        let one_for_zero_fee = fees
            .calculate_swap_fees_pips(false, None)
            .unwrap();
        // 200 + 500 - (200 * 500 / 1_000_000) = 700 - 0 = 700
        assert_eq!(one_for_zero_fee, 700);
    }

    #[rstest]
    #[case::high_lp_fee(1000, 500_000, 500_500)] // 1000 + 500k - 500 = 500.5k
    #[case::mid_fees(500, 500_000, 500_250)] // 500 + 500k - 250 = 500.25k
    #[case::low_fees(100, 100_000, 100_090)] // 100 + 100k - 10 = 100.09k
    fn test_calculate_swap_fees_formula_precision(
        #[case] protocol_fee: u32,
        #[case] lp_fee: u32,
        #[case] expected: u32,
    ) {
        // Test cases where the subtraction term (protocol * lp / 1M) significantly affects the
        // result
        let fees = UniswapV4Fees::new(protocol_fee, protocol_fee, lp_fee);
        let result = fees
            .calculate_swap_fees_pips(true, None)
            .unwrap();
        assert_eq!(result, expected, "Failed for protocol={}, lp={}", protocol_fee, lp_fee);
    }

    #[test]
    fn test_calculate_swap_fees_override_takes_precedence() {
        // Test that lp_fee_override completely replaces stored lp_fee
        let fees = UniswapV4Fees::new(100, 100, 3000);

        // With override, stored lp_fee should be ignored
        let result = fees
            .calculate_swap_fees_pips(true, Some(5000))
            .unwrap();
        // 100 + 5000 - (100 * 5000 / 1_000_000) = 5100 - 0 = 5100
        assert_eq!(result, 5100);

        // Without override, should use stored lp_fee
        let result_no_override = fees
            .calculate_swap_fees_pips(true, None)
            .unwrap();
        // 100 + 3000 - (100 * 3000 / 1_000_000) = 3100 - 0 = 3100
        assert_eq!(result_no_override, 3100);
    }

    #[test]
    fn test_calculate_swap_fees_zero_protocol_fee() {
        // When protocol fee is 0, formula simplifies to just lpFee
        let fees = UniswapV4Fees::new(0, 0, 3000);
        let result = fees
            .calculate_swap_fees_pips(true, None)
            .unwrap();
        // 0 + 3000 - (0 * 3000 / 1_000_000) = 3000
        assert_eq!(result, 3000);
    }

    #[test]
    fn test_calculate_swap_fees_zero_lp_fee() {
        // When lp fee is 0, formula simplifies to just protocolFee
        let fees = UniswapV4Fees::new(500, 500, 0);
        let result = fees
            .calculate_swap_fees_pips(true, None)
            .unwrap();
        // 500 + 0 - (500 * 0 / 1_000_000) = 500
        assert_eq!(result, 500);
    }

    // Helper to create a basic test pool for swap_to_price tests
    fn create_basic_v4_test_pool() -> UniswapV4State {
        let liquidity = 100_000_000_000_000_000_000u128; // 100e18
        let sqrt_price = get_sqrt_price_q96(U256::from(20_000_000u64), U256::from(10_000_000u64))
            .expect("Failed to calculate sqrt price");
        let tick = get_tick_at_sqrt_ratio(sqrt_price).expect("Failed to calculate tick");

        let ticks = vec![TickInfo::new(0, 0).unwrap(), TickInfo::new(46080, 0).unwrap()];

        UniswapV4State::new(
            liquidity,
            sqrt_price,
            UniswapV4Fees { zero_for_one: 0, one_for_zero: 0, lp_fee: 3000 }, // 0.3% fee
            tick,
            60, // tick spacing
            ticks,
        )
        .expect("Failed to create pool")
    }

    fn create_tick_boundary_v4_test_pool() -> UniswapV4State {
        let sqrt_price = get_sqrt_ratio_at_tick(0).expect("Failed to calculate sqrt price");
        let ticks = vec![TickInfo::new(-120, 0).unwrap(), TickInfo::new(120, 0).unwrap()];

        UniswapV4State::new(
            100_000_000_000_000_000_000u128,
            sqrt_price,
            UniswapV4Fees { zero_for_one: 0, one_for_zero: 0, lp_fee: 3000 },
            0,
            60,
            ticks,
        )
        .expect("Failed to create pool")
    }

    /// A pool with an inner range at [-60, 60] inside an outer range at [-6000, 6000], so a
    /// zero-for-one swap of `TWO_RANGE_SWAP_AMOUNT` crosses tick -60 and ends inside the outer
    /// range.
    fn create_two_range_v4_test_pool() -> UniswapV4State {
        let (outer, inner) = (1_000_000_000_000_000_000_i128, 4_000_000_000_000_000_000_i128);
        let ticks = vec![
            TickInfo::new(-6000, outer).unwrap(),
            TickInfo::new(-60, inner).unwrap(),
            TickInfo::new(60, -inner).unwrap(),
            TickInfo::new(6000, -outer).unwrap(),
        ];
        UniswapV4State::new(
            u128::try_from(outer + inner).unwrap(),
            get_sqrt_ratio_at_tick(0).unwrap(),
            UniswapV4Fees { zero_for_one: 0, one_for_zero: 0, lp_fee: 3000 },
            0,
            60,
            ticks,
        )
        .expect("Failed to create pool")
    }

    const TWO_RANGE_SWAP_AMOUNT: u64 = 100_000_000_000_000_000;

    fn two_range_swap_gas(pool: &UniswapV4State) -> u64 {
        let amount = -I256::from_raw(U256::from(TWO_RANGE_SWAP_AMOUNT));
        pool.swap(true, amount, None, None, None)
            .expect("the swap ends inside the outer range")
            .gas_used
            .to::<u64>()
    }

    #[rstest]
    #[case::uniswap_v4(SwapGasCosts::UNISWAP_V4)]
    #[case::infinity_cl(SwapGasCosts::PANCAKESWAP_INFINITY_CL)]
    fn test_swap_gas_follows_the_states_gas_costs(#[case] gas_costs: SwapGasCosts) {
        // Costs far enough apart that the gas of a swap gives back how many bitmap lookups and
        // tick crossings it took.
        let mut pool = create_two_range_v4_test_pool();
        pool.set_gas_costs(SwapGasCosts {
            base: 0,
            per_bitmap_lookup: 1,
            per_tick: 1_000_000,
            settlement: 0,
        });
        let counted = two_range_swap_gas(&pool);
        let (ticks, lookups) = (counted / 1_000_000, counted % 1_000_000);
        assert_eq!(ticks, 1, "the swap crosses tick -60 only");
        assert!(lookups >= 2, "the swap walks past tick -60: {lookups} lookups");

        pool.set_gas_costs(gas_costs);

        assert_eq!(
            two_range_swap_gas(&pool),
            gas_costs.base +
                lookups * gas_costs.per_bitmap_lookup +
                ticks * gas_costs.per_tick +
                gas_costs.settlement
        );
    }

    #[test]
    fn test_serde_roundtrip_keeps_gas_costs() {
        let mut pool = create_two_range_v4_test_pool();
        pool.set_gas_costs(SwapGasCosts::PANCAKESWAP_INFINITY_CL);

        let json = serde_json::to_string(&pool).expect("hookless state should serialize");
        let deserialized: UniswapV4State =
            serde_json::from_str(&json).expect("state should deserialize");

        assert_eq!(two_range_swap_gas(&deserialized), two_range_swap_gas(&pool));
    }

    #[test]
    fn test_state_serialized_without_gas_costs_prices_as_uniswap_v4() {
        let mut pool = create_two_range_v4_test_pool();
        pool.set_gas_costs(SwapGasCosts::PANCAKESWAP_INFINITY_CL);
        let mut json = serde_json::to_value(&pool).expect("hookless state should serialize");
        json.as_object_mut()
            .expect("the state serializes to an object")
            .remove("gas_costs");

        let deserialized: UniswapV4State =
            serde_json::from_value(json).expect("state should deserialize");

        let uniswap_v4 = create_two_range_v4_test_pool();
        assert_eq!(two_range_swap_gas(&deserialized), two_range_swap_gas(&uniswap_v4));
    }

    #[test]
    fn test_partial_step_updates_tick_when_price_moves_without_crossing_initialized_tick() {
        let pool = create_tick_boundary_v4_test_pool();
        let amount = -I256::from_raw(U256::from(100_000_000_000_000_000u64));

        let result = pool
            .swap(true, amount, None, None, None)
            .expect("swap should stay within the current liquidity range");
        let expected_tick =
            get_tick_at_sqrt_ratio(result.sqrt_price).expect("new sqrt price should map to a tick");

        assert_ne!(result.sqrt_price, pool.sqrt_price);
        assert_ne!(result.sqrt_price, get_sqrt_ratio_at_tick(-120).unwrap());
        assert_ne!(expected_tick, pool.tick.value());
        assert_eq!(result.tick.value(), expected_tick);
    }

    /// A pool priced at the upper edge of its only position: liquidity 0, tick 0, position
    /// [-600, 0) of L = 1e18.
    fn empty_range_pool() -> UniswapV4State {
        let liquidity = 1_000_000_000_000_000_000i128;
        UniswapV4State::new(
            0,
            U256::from(1u64) << 96,
            UniswapV4Fees::new(0, 0, 3_000),
            0,
            60,
            vec![TickInfo::new(-600, liquidity).unwrap(), TickInfo::new(0, -liquidity).unwrap()],
        )
        .unwrap()
    }

    /// Without a hook that opts in, a pool with no active liquidity refuses to swap and reports
    /// no limits, even with liquidity ahead: quotes and limits give the same answer.
    #[test]
    fn test_a_pool_without_active_liquidity_refuses_and_reports_no_limits() {
        let pool = empty_range_pool();

        let quote =
            pool.get_amount_out(BigUint::from(1_000_000_000_000_000u64), &token_x(), &token_y());
        assert!(
            matches!(&quote, Err(SimulationError::RecoverableError(msg)) if msg == "No liquidity"),
            "{quote:?}"
        );
        let limits = pool
            .get_limits(token_x().address, token_y().address)
            .expect("limits");
        assert_eq!(limits, (BigUint::ZERO, BigUint::ZERO));
    }

    /// The state v4 leaves after crossing tick 0 downwards (tick -1, the position active) swaps
    /// into the position. Expected by hand at sqrtP = 2^96, L = 1e18, fee 0.3%:
    /// `less = 997e12`, `sqrtP' = ceil(L * 2^96 / (L + less))`,
    /// `out = floor(L * (2^96 - sqrtP') / 2^96)`.
    #[test]
    fn test_swap_from_the_upper_edge_inside_the_position() {
        let liquidity = 1_000_000_000_000_000_000i128;
        let pool = UniswapV4State::new(
            liquidity.cast_unsigned(),
            U256::from(1u64) << 96,
            UniswapV4Fees::new(0, 0, 3_000),
            -1,
            60,
            vec![TickInfo::new(-600, liquidity).unwrap(), TickInfo::new(0, -liquidity).unwrap()],
        )
        .unwrap();

        let out = pool
            .get_amount_out(BigUint::from(1_000_000_000_000_000u64), &token_x(), &token_y())
            .expect("the swap reaches the position");

        assert_eq!(out.amount, BigUint::from(996_006_981_039_903u64));
        let new_state = out
            .new_state
            .as_any()
            .downcast_ref::<UniswapV4State>()
            .unwrap();
        assert_eq!(new_state.liquidity, 1_000_000_000_000_000_000u128);
        assert_eq!(new_state.sqrt_price, U256::from_str("79149250711305166342700278159").unwrap());
    }

    /// A hook that opts into swaps from an empty range but states no `max_amount_in` leaves
    /// `get_limits` with nothing but liquidity-derived limits, which are zero there: it refuses.
    #[test]
    fn test_get_limits_refuses_empty_range_swaps_without_max_amount_in() {
        let (token_in, token_out) = basic_v4_test_pool_tokens(true);
        let mut pool = create_basic_v4_test_pool();
        pool.set_hook_handler(Box::new(ExtensionTestHook {
            swaps_from_empty_range: true,
            ..Default::default()
        }));

        let limits = pool.get_limits(token_in.address, token_out.address);

        assert!(
            matches!(&limits, Err(SimulationError::FatalError(m)) if m.contains("no max_amount_in")),
            "{limits:?}"
        );
    }

    /// A hook that opts in lets a swap start with no active liquidity: it crosses the tick at the
    /// price and fills in the position behind it, as the state after crossing it would.
    #[test]
    fn test_swap_from_an_empty_range_fills_in_the_liquidity_ahead_for_an_opted_in_hook() {
        let mut pool = empty_range_pool();
        pool.set_hook_handler(Box::new(ExtensionTestHook {
            swaps_from_empty_range: true,
            ..Default::default()
        }));

        let out = pool
            .get_amount_out(BigUint::from(1_000_000_000_000_000u64), &token_x(), &token_y())
            .expect("the opted-in hook swaps from the empty range");

        assert_eq!(out.amount, BigUint::from(996_006_981_039_903u64));
    }

    /// An opted-in hook also lets a swap run past the last initialized tick to the price limit.
    /// The input left over reaches `check_swap_outcome` as unfilled, and the hook decides.
    #[rstest]
    #[case::hook_accepts_the_leftover(false)]
    #[case::hook_refuses_the_leftover(true)]
    fn test_swap_past_the_last_tick_reports_the_unfilled_input(#[case] refuse_unfilled: bool) {
        let liquidity = 1_000_000_000_000_000_000i128;
        let mut pool = UniswapV4State::new(
            liquidity.cast_unsigned(),
            U256::from(1u64) << 96,
            UniswapV4Fees::new(0, 0, 3_000),
            -1,
            60,
            vec![TickInfo::new(-600, liquidity).unwrap(), TickInfo::new(0, -liquidity).unwrap()],
        )
        .unwrap();
        pool.set_hook_handler(Box::new(ExtensionTestHook {
            swaps_from_empty_range: true,
            outcome_check: if refuse_unfilled {
                OutcomeCheckAnswer::RefusesUnfilledInput
            } else {
                OutcomeCheckAnswer::Accepts
            },
            ..Default::default()
        }));
        // The position holds about 0.03 of token Y, so this input cannot fill.
        let amount_in = BigUint::from(1_000_000_000_000_000_000u64);

        let result = pool.get_amount_out(amount_in, &token_x(), &token_y());

        match result {
            Err(SimulationError::InvalidInput(msg, None)) if refuse_unfilled => {
                assert_eq!(msg, "part of the input is unfilled");
            }
            Ok(out) if !refuse_unfilled => assert!(out.amount > BigUint::zero()),
            other => panic!("expected refuse_unfilled = {refuse_unfilled}, got {other:?}"),
        }
    }

    /// Without the opt-in, a swap that runs past the last initialized tick is refused, as before.
    #[test]
    fn test_swap_past_the_last_tick_without_the_opt_in_is_refused() {
        let liquidity = 1_000_000_000_000_000_000i128;
        let pool = UniswapV4State::new(
            liquidity.cast_unsigned(),
            U256::from(1u64) << 96,
            UniswapV4Fees::new(0, 0, 3_000),
            -1,
            60,
            vec![TickInfo::new(-600, liquidity).unwrap(), TickInfo::new(0, -liquidity).unwrap()],
        )
        .unwrap();

        let result = pool.get_amount_out(
            BigUint::from(1_000_000_000_000_000_000u64),
            &token_x(),
            &token_y(),
        );

        assert!(
            matches!(&result, Err(SimulationError::InvalidInput(m, _)) if m == "Ticks exceeded"),
            "{result:?}"
        );
    }

    #[test]
    fn test_swap_keeps_boundary_tick_when_price_does_not_move() {
        let mut pool = create_tick_boundary_v4_test_pool();
        pool.tick = PoolTick::from(-1);
        let amount = -I256::from_raw(U256::from(1u64));

        let result = pool
            .swap(true, amount, None, None, None)
            .expect("swap should consume the input as fee without moving price");

        assert_eq!(result.sqrt_price, pool.sqrt_price);
        assert_eq!(get_tick_at_sqrt_ratio(result.sqrt_price).unwrap(), 0);
        assert_eq!(result.tick, pool.tick);
    }

    #[test]
    fn test_swap_to_price_price_too_high() {
        let pool = create_basic_v4_test_pool();

        let token_x = token_x();
        let token_y = token_y();

        // Price far above pool price - should return zero
        let target_price = Price::new(BigUint::from(10_000_000u64), BigUint::from(1_000_000u64));

        let result = pool.query_pool_swap(&QueryPoolSwapParams::new(
            token_x,
            token_y,
            SwapConstraint::PoolTargetPrice {
                target: target_price,
                tolerance: 0f64,
                min_amount_in: None,
                max_amount_in: None,
            },
        ));
        assert!(result.is_err(), "Should return error when target price is unreachable");
    }

    #[test]
    fn test_swap_to_price_no_liquidity() {
        // Test that swap_to_price returns zero for pool with no liquidity
        let pool = UniswapV4State::new(
            0, // No liquidity
            U256::from_str("79228162514264337593543950336").unwrap(),
            UniswapV4Fees { zero_for_one: 0, one_for_zero: 0, lp_fee: 3000 },
            0,
            60,
            vec![],
        )
        .unwrap();

        let token_x = token_x();
        let token_y = token_y();

        let target_price = Price::new(BigUint::from(2_000_000u64), BigUint::from(1_000_000u64));

        let pool_swap = pool.query_pool_swap(&QueryPoolSwapParams::new(
            token_x,
            token_y,
            SwapConstraint::PoolTargetPrice {
                target: target_price,
                tolerance: 0f64,
                min_amount_in: None,
                max_amount_in: None,
            },
        ));

        assert!(pool_swap.is_err());
    }

    #[test]
    fn test_swap_to_price_with_protocol_fees() {
        let liquidity = 100_000_000_000_000_000_000u128;
        let sqrt_price = get_sqrt_price_q96(U256::from(20_000_000u64), U256::from(10_000_000u64))
            .expect("Failed to calculate sqrt price");
        let tick = get_tick_at_sqrt_ratio(sqrt_price).expect("Failed to calculate tick");

        let ticks = vec![TickInfo::new(0, 0).unwrap(), TickInfo::new(46080, 0).unwrap()];

        // Create pool with different protocol fees for each direction
        let pool = UniswapV4State::new(
            liquidity,
            sqrt_price,
            UniswapV4Fees {
                zero_for_one: 1000, // 0.1% protocol fee for zero_for_one
                one_for_zero: 200,  // 0.02% protocol fee for one_for_zero
                lp_fee: 3000,       // 0.3% LP fee
            },
            tick,
            60,
            ticks,
        )
        .expect("Failed to create pool");

        let token_x = token_x();
        let token_y = token_y();

        // Pool at 2.0 Y/X = 0.5 X/Y, swap_to_price moves price DOWN to target

        // Test zero_for_one direction (X -> Y, uses zero_for_one fee)
        let target_price = Price::new(BigUint::from(2_000_000u64), BigUint::from(1_010_000u64));
        let pool_swap_forward = pool
            .query_pool_swap(&QueryPoolSwapParams::new(
                token_x.clone(),
                token_y.clone(),
                SwapConstraint::PoolTargetPrice {
                    target: target_price,
                    tolerance: 0f64,
                    min_amount_in: None,
                    max_amount_in: None,
                },
            ))
            .expect("swap_to_price failed");

        // Test one_for_zero direction (Y -> X, uses one_for_zero fee)
        let target_price_reverse =
            Price::new(BigUint::from(1_010_000u64), BigUint::from(2_040_000u64));
        let pool_swap_backward = pool
            .query_pool_swap(&QueryPoolSwapParams::new(
                token_y,
                token_x,
                SwapConstraint::PoolTargetPrice {
                    target: target_price_reverse,
                    tolerance: 0f64,
                    min_amount_in: None,
                    max_amount_in: None,
                },
            ))
            .expect("swap_to_price failed");

        assert!(
            pool_swap_backward.amount_out().clone() > BigUint::ZERO,
            "One for zero swap should return non-zero output"
        );

        // Higher fees require more volume to reach the same price target
        // trade_zfo has 0.1% protocol fee, trade_ofz has 0.02% protocol fee
        assert!(
            pool_swap_forward.amount_out() < pool_swap_backward.amount_in(),
            "Backward fees should be lower therefore backward swap should be bigger"
        );
        assert!(
            pool_swap_forward.amount_in() < pool_swap_backward.amount_out(),
            "Backward fees should be lower therefore backward swap should be bigger"
        );
    }

    #[test]
    fn test_swap_to_price_different_targets() {
        // Test with various target prices using working format
        let pool = create_basic_v4_test_pool();

        let token_x = token_x();
        let token_y = token_y();

        // Pool at 2.0 Y/X (20M/10M)
        // Test 1: Target close to spot (1.98 Y/X)
        let target_price = Price::new(BigUint::from(2_000_000u64), BigUint::from(1_010_000u64));
        let pool_swap_close = pool
            .query_pool_swap(&QueryPoolSwapParams::new(
                token_x.clone(),
                token_y.clone(),
                SwapConstraint::PoolTargetPrice {
                    target: target_price,
                    tolerance: 0f64,
                    min_amount_in: None,
                    max_amount_in: None,
                },
            ))
            .expect("swap_to_price failed");
        assert!(
            *pool_swap_close.amount_out() > BigUint::ZERO,
            "Expected non-zero for 1.98 Y/X target"
        );

        // Test 2: Target further from spot (1.90 Y/X)
        let target_price = Price::new(BigUint::from(1_900_000u64), BigUint::from(1_000_000u64));
        let pool_swap_below = pool
            .query_pool_swap(&QueryPoolSwapParams::new(
                token_x.clone(),
                token_y.clone(),
                SwapConstraint::PoolTargetPrice {
                    target: target_price,
                    tolerance: 0f64,
                    min_amount_in: None,
                    max_amount_in: None,
                },
            ))
            .expect("swap_to_price failed");
        assert!(
            pool_swap_below.amount_out().clone() > BigUint::ZERO,
            "Expected non-zero for 1.90 Y/X target"
        );

        // Test 3: Target far from spot (1.5 Y/X)
        let target_price = Price::new(BigUint::from(1_500_000u64), BigUint::from(1_000_000u64));
        let pool_swap_far = pool
            .query_pool_swap(&QueryPoolSwapParams::new(
                token_x,
                token_y,
                SwapConstraint::PoolTargetPrice {
                    target: target_price,
                    tolerance: 0f64,
                    min_amount_in: None,
                    max_amount_in: None,
                },
            ))
            .expect("swap_to_price failed");
        assert!(
            pool_swap_far.amount_out().clone() > BigUint::ZERO,
            "Expected non-zero for 1.5 Y/X target"
        );

        // Verify that further targets require more volume
        assert!(
            pool_swap_close.amount_out().clone() < pool_swap_below.amount_out().clone(),
            "Closer target (1.98 Y/X) should require less volume than medium target (1.90 Y/X). \
             Got close: {}, medium: {}",
            pool_swap_close.amount_out().clone(),
            pool_swap_below.amount_out().clone()
        );
        assert!(
            pool_swap_below.amount_out().clone() < pool_swap_far.amount_out().clone(),
            "Medium target (1.90 Y/X) should require less volume than far target (1.5 Y/X). \
             Got medium: {}, far: {}",
            pool_swap_below.amount_out().clone(),
            pool_swap_far.amount_out().clone()
        );
    }

    #[test]
    fn test_swap_to_price_around_spot_price() {
        let liquidity = 10_000_000_000_000_000u128;
        let sqrt_price =
            get_sqrt_price_q96(U256::from(2_000_000_000u64), U256::from(1_000_000_000u64))
                .expect("Failed to calculate sqrt price");
        let tick = get_tick_at_sqrt_ratio(sqrt_price).expect("Failed to calculate tick");

        let ticks = vec![TickInfo::new(0, 0).unwrap(), TickInfo::new(46080, 0).unwrap()];

        // Use FeeAmount::Low equivalent (500 pips = 0.05%)
        let pool = UniswapV4State::new(
            liquidity,
            sqrt_price,
            UniswapV4Fees {
                zero_for_one: 0,
                one_for_zero: 0,
                lp_fee: 500, // 0.05% to match V3 FeeAmount::Low
            },
            tick,
            60,
            ticks,
        )
        .expect("Failed to create pool");

        let token_x = token_x();
        let token_y = token_y();

        // Test 1: Price just above spot price, too little to cover fees
        let target_price = Price::new(BigUint::from(1_999_750u64), BigUint::from(1_000_250u64));

        let result = pool.query_pool_swap(&QueryPoolSwapParams::new(
            token_x.clone(),
            token_y.clone(),
            SwapConstraint::PoolTargetPrice {
                target: target_price,
                tolerance: 0f64,
                min_amount_in: None,
                max_amount_in: None,
            },
        ));
        assert!(result.is_err(), "Should return error when target price is unreachable");

        // Test 2: Price far enough from spot prices to enable trading despite fees (0.1% lower)
        let target_price = Price::new(BigUint::from(1_999_000u64), BigUint::from(1_001_000u64));

        let pool_swap = pool
            .query_pool_swap(&QueryPoolSwapParams::new(
                token_x,
                token_y,
                SwapConstraint::PoolTargetPrice {
                    target: target_price,
                    tolerance: 0f64,
                    min_amount_in: None,
                    max_amount_in: None,
                },
            ))
            .expect("swap_to_price failed");

        // Should match V3 output exactly with same fees
        let expected_amount_out =
            BigUint::from_str("7065768926560").expect("Failed to parse expected value");
        assert_eq!(
            pool_swap.amount_out().clone(),
            expected_amount_out,
            "V4 should match V3 output with same fees (0.05%)"
        );
    }

    #[test]
    fn test_swap_to_price_matches_get_amount_out() {
        let pool = create_basic_v4_test_pool();

        let token_x = token_x();
        let token_y = token_y();

        // Get the trade from swap_to_price
        let target_price = Price::new(BigUint::from(2_000_000u64), BigUint::from(1_010_000u64));
        let pool_swap = pool
            .query_pool_swap(&QueryPoolSwapParams::new(
                token_x.clone(),
                token_y.clone(),
                SwapConstraint::PoolTargetPrice {
                    target: target_price,
                    tolerance: 0f64,
                    min_amount_in: None,
                    max_amount_in: None,
                },
            ))
            .expect("swap_to_price failed");
        assert!(*pool_swap.amount_in() > BigUint::ZERO, "Amount in should be positive");

        // Use the amount_in from swap_to_price with get_amount_out
        let result = pool
            .get_amount_out(pool_swap.amount_in().clone(), &token_x, &token_y)
            .expect("get_amount_out failed");

        // The amount_out from get_amount_out should be close to swap_to_price's amount_out
        // Allow for small rounding differences
        assert!(result.amount > BigUint::ZERO);
        assert!(result.amount >= *pool_swap.amount_out());
    }

    #[test]
    fn test_swap_to_price_basic() {
        let liquidity = 100_000_000_000_000_000_000u128;
        let sqrt_price = get_sqrt_price_q96(U256::from(20_000_000u64), U256::from(10_000_000u64))
            .expect("Failed to calculate sqrt price");
        let tick = get_tick_at_sqrt_ratio(sqrt_price).expect("Failed to calculate tick");

        let ticks = vec![TickInfo::new(0, 0).unwrap(), TickInfo::new(46080, 0).unwrap()];

        let pool = UniswapV4State::new(
            liquidity,
            sqrt_price,
            UniswapV4Fees {
                zero_for_one: 0,
                one_for_zero: 0,
                lp_fee: 3000, // 0.3% LP fee
            },
            tick,
            60,
            ticks,
        )
        .expect("Failed to create pool");

        let token_x = token_x();
        let token_y = token_y();

        // Target price: 2_000_000/1_010_000 ≈ 1.98 Y/X
        let target_price = Price::new(BigUint::from(2_000_000u64), BigUint::from(1_010_000u64));

        let pool_swap = pool
            .query_pool_swap(&QueryPoolSwapParams::new(
                token_x,
                token_y,
                SwapConstraint::PoolTargetPrice {
                    target: target_price,
                    tolerance: 0f64,
                    min_amount_in: None,
                    max_amount_in: None,
                },
            ))
            .expect("swap_to_price failed");

        // Should match V3's output exactly with same fees (0.3%)
        let expected_amount_in = BigUint::from_str("246739021727519745").unwrap();
        let expected_amount_out = BigUint::from_str("490291909043340795").unwrap();

        assert_eq!(
            *pool_swap.amount_in(),
            expected_amount_in,
            "amount_in should match expected value"
        );
        assert_eq!(
            *pool_swap.amount_out(),
            expected_amount_out,
            "amount_out should match expected value"
        );
    }

    #[test]
    fn test_swap_price_limit_out_of_range_returns_error() {
        let pool = create_basic_v4_test_pool();
        let amount = -I256::from_raw(U256::from(1000u64)); // V4 uses negative for exact input

        // zero_for_one: price_limit equal to sqrt_price is invalid (must be strictly less)
        let result = pool.swap(true, amount, Some(pool.sqrt_price), None, None);
        assert!(matches!(result, Err(SimulationError::InvalidInput(_, None))));

        // zero_for_one: price_limit at MIN_SQRT_RATIO is invalid (must be strictly greater)
        let result = pool.swap(true, amount, Some(MIN_SQRT_RATIO), None, None);
        assert!(matches!(result, Err(SimulationError::InvalidInput(_, None))));

        // one_for_zero: price_limit equal to sqrt_price is invalid (must be strictly greater)
        let result = pool.swap(false, amount, Some(pool.sqrt_price), None, None);
        assert!(matches!(result, Err(SimulationError::InvalidInput(_, None))));

        // one_for_zero: price_limit at MAX_SQRT_RATIO is invalid (must be strictly less)
        let result = pool.swap(false, amount, Some(MAX_SQRT_RATIO), None, None);
        assert!(matches!(result, Err(SimulationError::InvalidInput(_, None))));
    }

    #[test]
    fn test_swap_at_extreme_price_returns_error() {
        // Simulates the depth calculation scenario: pool sqrt_price is at MIN_SQRT_RATIO + 1,
        // so the default price limit for zero_for_one equals sqrt_price and fails validation.
        let sqrt_price = MIN_SQRT_RATIO + U256::from(1u64);
        let tick = get_tick_at_sqrt_ratio(sqrt_price).expect("Failed to calculate tick");
        // tick_spacing 60; ticks must be aligned
        let aligned_tick = (MIN_TICK / 60) * 60 + 60; // first multiple of 60 above MIN_TICK
        let ticks = vec![
            TickInfo::new(aligned_tick, 0).unwrap(),
            TickInfo::new(aligned_tick + 60, 0).unwrap(),
        ];
        let pool = UniswapV4State::new(
            100_000_000_000_000_000_000u128,
            sqrt_price,
            UniswapV4Fees { zero_for_one: 0, one_for_zero: 0, lp_fee: 3000 },
            tick,
            60,
            ticks,
        )
        .unwrap();

        let amount = -I256::from_raw(U256::from(1000u64));
        // Default price limit for zero_for_one is MIN_SQRT_RATIO + 1 == sqrt_price, so invalid
        let result = pool.swap(true, amount, None, None, None);
        assert!(matches!(result, Err(SimulationError::InvalidInput(_, None))));
    }

    #[test]
    fn test_serde_roundtrip_via_protocol_sim_typetag() {
        let pool = create_basic_v4_test_pool();

        let json =
            serde_json::to_string(&pool as &dyn ProtocolSim).expect("state should serialize");
        let deserialized: Box<dyn ProtocolSim> =
            serde_json::from_str(&json).expect("state should deserialize");

        assert!(deserialized.eq(&pool));
    }

    #[test]
    fn test_serialize_with_hook() {
        let mut pool = create_basic_v4_test_pool();
        let handler = AngstromHookHandler::new(
            Address::from_str("0x0000000aa232009084bd71a5797d089aa4edfad4").unwrap(),
            Address::from_str("0x000000000004444c5dc75cb358380d2e3de08a90").unwrap(),
            AngstromFees { unlock: U24::from(238), protocol_unlock: U24::from(112) },
            false,
        );
        pool.set_hook_handler(Box::new(handler));

        let result = serde_json::to_string(&pool);
        assert!(result
            .unwrap_err()
            .to_string()
            .contains("HookHandler is a trait object"));
    }

    #[test]
    fn test_deserialize_negative_tick_spacing() {
        let pool = UniswapV4State::new(
            1_000,
            U256::from(1u64) << 96,
            UniswapV4Fees::new(0, 0, 3000),
            0,
            60,
            vec![TickInfo::new(0, 0).unwrap(), TickInfo::new(60, 0).unwrap()],
        )
        .expect("valid state");
        let mut json = serde_json::to_value(&pool).expect("hookless state should serialize");
        json["tick_spacing"] = (-60).into();

        let err = serde_json::from_value::<UniswapV4State>(json).unwrap_err();

        assert!(
            err.to_string()
                .contains("must be positive"),
            "unexpected error: {err}"
        );
    }
}

#[cfg(test)]
mod step_cache_tests {
    use std::{
        collections::{HashMap, HashSet},
        str::FromStr,
    };

    use tycho_common::{dto::ProtocolStateDelta, hex_bytes::Bytes};

    use super::*;
    use crate::evm::protocol::utils::uniswap::swap_step_cache::test_fixtures::{
        amount_orders, test_amounts, test_ticks, wbtc_weth, LIQUIDITY, SQRT_PRICE, TICK,
    };

    fn test_pool_with_fees(fees: UniswapV4Fees) -> UniswapV4State {
        UniswapV4State::new(
            LIQUIDITY,
            U256::from_str(SQRT_PRICE).unwrap(),
            fees,
            TICK,
            10,
            test_ticks(),
        )
        .unwrap()
    }

    fn test_pool() -> UniswapV4State {
        test_pool_with_fees(UniswapV4Fees::new(0, 0, 500))
    }

    /// A quote's amount, gas and new state, or its error, as text.
    fn format_quote_result(
        pool: &UniswapV4State,
        amount: &BigUint,
        sell: &Token,
        buy: &Token,
    ) -> String {
        match pool.get_amount_out(amount.clone(), sell, buy) {
            Ok(result) => {
                let state = result
                    .new_state
                    .as_any()
                    .downcast_ref::<UniswapV4State>()
                    .unwrap();
                format!(
                    "{} {} {} {} {}",
                    result.amount,
                    result.gas,
                    state.sqrt_price,
                    state.tick.value(),
                    state.liquidity
                )
            }
            Err(error) => format!("error {error}"),
        }
    }

    #[test]
    fn test_step_cache_quotes_match_a_fresh_state_in_any_order() {
        let (wbtc, weth) = wbtc_weth();
        // No protocol fee, then a protocol fee that differs by direction.
        for fees in [UniswapV4Fees::new(0, 0, 500), UniswapV4Fees::new(100, 90, 3000)] {
            for (sell, buy, smallest) in [(&wbtc, &weth, 1_000u64), (&weth, &wbtc, 1_000_000_000)] {
                for order in amount_orders(&test_amounts(smallest)) {
                    let shared = test_pool_with_fees(fees.clone());
                    for amount in &order {
                        assert_eq!(
                            format_quote_result(&shared, amount, sell, buy),
                            format_quote_result(
                                &test_pool_with_fees(fees.clone()),
                                amount,
                                sell,
                                buy
                            ),
                            "selling {amount} {} with {fees:?}",
                            sell.symbol
                        );
                    }
                    let steps = shared
                        .step_cache
                        .min_inputs(sell < buy)
                        .len();
                    assert!(steps > 2, "only {steps} steps cached");
                }
            }
        }
    }

    #[test]
    fn test_step_cache_quotes_match_a_fresh_state_at_each_cached_step() {
        let (wbtc, weth) = wbtc_weth();
        // Amounts that run past the last tick, so the cache covers the whole tick list. Selling
        // WETH needs a far larger amount to leave its first tick.
        for (sell, buy, doublings) in [(&wbtc, &weth, 30u32), (&weth, &wbtc, 70)] {
            let cached = test_pool();
            #[expect(
                clippy::let_underscore_must_use,
                reason = "the quote may run out of liquidity; only the step cache it fills is used"
            )]
            let _ = cached.get_amount_out(BigUint::from(10u32) << doublings, sell, buy);
            let boundaries = cached.step_cache.min_inputs(sell < buy);
            assert!(boundaries.len() > 2, "only {} steps cached", boundaries.len());
            for boundary in boundaries.into_iter().skip(1) {
                for amount in [boundary - U256::from(1u64), boundary, boundary + U256::from(1u64)] {
                    let amount = u256_to_biguint(amount);
                    assert_eq!(
                        format_quote_result(&cached, &amount, sell, buy),
                        format_quote_result(&test_pool(), &amount, sell, buy),
                        "selling {amount} {}",
                        sell.symbol
                    );
                }
            }
        }
    }

    #[test]
    fn test_step_cache_restarts_after_delta_transition() {
        let (wbtc, weth) = wbtc_weth();
        let large = BigUint::from(3_000_000_000u64);
        // Only a crossed tick's liquidity changes, so the price, tick and liquidity the cache
        // starts from stay the same.
        let delta = || ProtocolStateDelta {
            component_id: "State1".to_owned(),
            updated_attributes: HashMap::from([(
                "ticks/255820/net_liquidity".to_string(),
                Bytes::from(
                    1_000_000_000_000_000i128
                        .to_be_bytes()
                        .to_vec(),
                ),
            )]),
            deleted_attributes: HashSet::new(),
        };
        let mut cached = test_pool();
        cached
            .get_amount_out(large.clone(), &wbtc, &weth)
            .unwrap();
        let mut fresh = test_pool();

        cached
            .delta_transition(delta(), &HashMap::new(), &Balances::default())
            .unwrap();
        fresh
            .delta_transition(delta(), &HashMap::new(), &Balances::default())
            .unwrap();

        assert_eq!(
            format_quote_result(&cached, &large, &wbtc, &weth),
            format_quote_result(&fresh, &large, &wbtc, &weth)
        );
    }
}
