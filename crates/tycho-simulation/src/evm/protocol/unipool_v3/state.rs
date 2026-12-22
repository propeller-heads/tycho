use std::{any::Any, collections::HashMap};

use num_bigint::BigUint;
use serde::{Deserialize, Serialize};
use tycho_common::{
    dto::ProtocolStateDelta,
    models::token::Token,
    simulation::{
        errors::{SimulationError, TransitionError},
        protocol_sim::{
            Balances, BlockContext, GetAmountOutResult, PoolSwap, ProtocolSim, QueryPoolSwapParams,
            SwapConstraint,
        },
    },
    Bytes,
};

use super::{
    attributes::{apply, apply_balances, delete},
    gas::{counted, swap_gas},
    limits::{edge_below, max_input},
    pair::{Revert, State, SwapResult, TxScratch, IMPLEMENTATION},
    price::marginal_price,
};
use crate::evm::{
    protocol::u256_num::{u256_to_biguint, u256_to_f64},
    query_pool_swap::{calculate_trade_price, price_to_f64_with_decimals},
};

/// The attribute naming the implementation behind the pairs' beacon.
pub const IMPLEMENTATION_ATTRIBUTE: &str = "implementation";

/// Why `query_pool_swap` refuses a `PoolTargetPrice`.
const TARGET_PRICE_REFUSED: &str = "UniPool V3 does not move a pair's price to a target: the next \
    swap's price is not monotone in a swap's input";

/// A UniPool V3 pair. Every quote is the pair's whole swap, run by `pair` on the pair's state: the
/// output to the wei, or the pair's own revert.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct UniPoolV3State {
    /// The id a block's token balances are keyed by.
    pub(super) component_id: String,
    pub(super) state: State,
    pub(super) implementation: Bytes,
    /// When a quote executes: the block `apply_block` announced, else the decoded snapshot's.
    pub(super) timestamp: u64,
}

/// A revert of the pair refuses the input.
fn refusal(revert: Revert) -> SimulationError {
    SimulationError::InvalidInput(revert.to_string(), None)
}

/// Refuses an implementation `pair` does not simulate.
pub(super) fn check_implementation(implementation: &Bytes) -> Result<(), String> {
    if implementation.as_ref() == IMPLEMENTATION.as_slice() {
        return Ok(());
    }
    Err(format!(
        "pair runs implementation {implementation}, the simulator only 0x{}",
        hex::encode(IMPLEMENTATION)
    ))
}

impl UniPoolV3State {
    /// Never before the pair's last write, which no block of the chain precedes: a state a delta
    /// moved past the announced block is quoted at that write.
    fn quote_timestamp(&self) -> u64 {
        self.timestamp
            .max(self.state.pair.last_update_timestamp)
    }

    fn side_of(&self, token: &Bytes) -> Option<usize> {
        self.state
            .token
            .iter()
            .position(|t| t.token_address.as_slice() == token.as_ref())
    }

    /// Whether buying `token_out` with `token_in` takes token0 out.
    fn is_token0_out(&self, token_in: &Bytes, token_out: &Bytes) -> Result<bool, SimulationError> {
        match (self.side_of(token_in), self.side_of(token_out)) {
            (Some(1), Some(0)) => Ok(true),
            (Some(0), Some(1)) => Ok(false),
            _ => Err(SimulationError::InvalidInput(
                format!("the pair does not trade {token_in} for {token_out}"),
                None,
            )),
        }
    }

    fn swap(
        &self,
        amount_in: &BigUint,
        token_in: &Bytes,
        token_out: &Bytes,
    ) -> Result<SwapResult, SimulationError> {
        self.require_known_implementation()?;
        let is_token0_out = self.is_token0_out(token_in, token_out)?;
        // SwapParams.amountIn is a uint128
        let amount_in = u128::try_from(amount_in).map_err(|_too_wide| {
            SimulationError::InvalidInput(
                format!("amount {amount_in} exceeds the uint128 SwapParams.amountIn"),
                None,
            )
        })?;
        self.state
            .swap_exact_in(is_token0_out, amount_in, self.quote_timestamp())
            .map_err(refusal)
    }

    fn require_known_implementation(&self) -> Result<(), SimulationError> {
        check_implementation(&self.implementation).map_err(SimulationError::FatalError)
    }
}

#[typetag::serde]
impl ProtocolSim for UniPoolV3State {
    /// The pair's static swap fee fields, `lpSwapFeePips + protocolSwapFeePips`, as a ratio. A
    /// swap's fee also depends on its direction, its size and the side's utilization (the dynamic
    /// LP fee and the utilization surcharge): `get_amount_out` and `spot_price` charge that one.
    fn fee(&self) -> f64 {
        let pips = self.state.pair.lp_swap_fee_pips + self.state.pair.protocol_swap_fee_pips;
        f64::from(pips) / 1_000_000.0
    }

    /// What one unit of `base` costs in `quote` at the smallest size, fee included
    /// (`marginal_price`). A pair that refuses to trade this way has no price in it.
    fn spot_price(&self, base: &Token, quote: &Token) -> Result<f64, SimulationError> {
        self.require_known_implementation()?;
        let is_token0_out = self.is_token0_out(&quote.address, &base.address)?;
        let (price, fee_pips) =
            marginal_price(&self.state, is_token0_out, self.quote_timestamp()).map_err(refusal)?;
        let token0_per_token1 = u256_to_f64(price)? / 1e18;
        let before_fee = if is_token0_out { 1.0 / token0_per_token1 } else { token0_per_token1 };
        Ok(before_fee / (1.0 - f64::from(fee_pips) / 1e6))
    }

    /// The swap of `amount_in`, with the state the pair is left in: its storage and the
    /// transaction's transient storage, so that another swap on this pair in the same route is
    /// quoted as the pair executes it.
    fn get_amount_out(
        &self,
        amount_in: BigUint,
        token_in: &Token,
        token_out: &Token,
    ) -> Result<GetAmountOutResult, SimulationError> {
        let (swap, work) = counted(|| self.swap(&amount_in, &token_in.address, &token_out.address));
        let swap = swap?;
        let gas = swap_gas(work, self.state.tx != TxScratch::default());
        Ok(GetAmountOutResult::new(
            u256_to_biguint(swap.amount_out),
            BigUint::from(gas),
            Box::new(Self {
                component_id: self.component_id.clone(),
                state: swap.post,
                implementation: self.implementation.clone(),
                timestamp: self.timestamp,
            }),
        ))
    }

    /// The input `max_input` finds over the swap's own acceptance, which is not monotone, and
    /// that input's output. `(0, 0)` when the pair refuses every input, as a paused pair does.
    fn get_limits(
        &self,
        sell_token: Bytes,
        buy_token: Bytes,
    ) -> Result<(BigUint, BigUint), SimulationError> {
        self.require_known_implementation()?;
        let is_token0_out = self.is_token0_out(&sell_token, &buy_token)?;
        let swap = |amount_in| {
            self.state
                .swap_exact_in(is_token0_out, amount_in, self.quote_timestamp())
        };
        let Some(amount_in) = max_input(|amount_in| swap(amount_in).is_ok()) else {
            return Ok((BigUint::ZERO, BigUint::ZERO));
        };
        let amount_out = swap(amount_in)
            .map_err(refusal)?
            .amount_out;
        Ok((amount_in.into(), u256_to_biguint(amount_out)))
    }

    /// `TradeLimitPrice`: an input the pair takes, from `min_amount_in` (1 without one) to the top
    /// (the `get_limits` input, or `max_amount_in` when it is smaller), whose rate (`amount_out /
    /// amount_in`, decimals applied) is at least the limit and whose successor's is not, the
    /// successor being refused or under the limit; or the top, when it clears the limit. It need
    /// not be the largest input that clears: the rate is a sawtooth of integer rounding, and a pair
    /// refuses holes of inputs (`limits`). The crate's generic search assumes every input under the
    /// limits taken, and fails on the first refused one it asks; here `edge_below` searches from
    /// the top down to `min_amount_in` on "taken, at a rate at least the limit". A zero swap when
    /// it finds no such input or `min_amount_in` is above the top. `tolerance` lets a search stop
    /// early at a rate above the limit; this one always goes on to an edge, so every tolerance gets
    /// the same answer. A negative or non-finite `tolerance`, or a `min_amount_in` above
    /// `max_amount_in`, is refused with `InvalidInput`.
    ///
    /// `PoolTargetPrice` is refused with `InvalidInput`: a pair can quote the next swap of a
    /// transaction above what it quoted before the first (orders, cells and the transaction's
    /// transient storage), so the next swap's price is not monotone in a swap's input and no input
    /// is the one that moves it to a target.
    fn query_pool_swap(&self, params: &QueryPoolSwapParams) -> Result<PoolSwap, SimulationError> {
        let (token_in, token_out) = (params.token_in(), params.token_out());
        let (limit, tolerance, min_amount_in, max_amount_in) = match params.swap_constraint() {
            SwapConstraint::TradeLimitPrice { limit, tolerance, min_amount_in, max_amount_in } => {
                (limit, *tolerance, min_amount_in, max_amount_in)
            }
            SwapConstraint::PoolTargetPrice { .. } => {
                return Err(SimulationError::InvalidInput(TARGET_PRICE_REFUSED.into(), None))
            }
        };
        if !tolerance.is_finite() || tolerance < 0.0 {
            return Err(SimulationError::InvalidInput(
                format!("tolerance {tolerance} is not a finite fraction of at least 0"),
                None,
            ));
        }
        if let (Some(min), Some(max)) = (min_amount_in, max_amount_in) {
            if min > max {
                return Err(SimulationError::InvalidInput(
                    format!("min_amount_in {min} is above max_amount_in {max}"),
                    None,
                ));
            }
        }
        let limit = price_to_f64_with_decimals(limit, token_in.decimals, token_out.decimals)?;
        self.require_known_implementation()?;
        let is_token0_out = self.is_token0_out(&token_in.address, &token_out.address)?;
        let swap = |amount_in| {
            self.state
                .swap_exact_in(is_token0_out, amount_in, self.quote_timestamp())
        };
        let clears = |amount_in: u128| {
            swap(amount_in).is_ok_and(|swap| {
                u256_to_f64(swap.amount_out).is_ok_and(|amount_out| {
                    let amount_in = amount_in as f64;
                    calculate_trade_price(
                        amount_in,
                        amount_out,
                        token_in.decimals,
                        token_out.decimals,
                    ) >= limit
                })
            })
        };
        let zero = || PoolSwap::new(BigUint::ZERO, BigUint::ZERO, self.clone_box(), None);
        let Some(limits_in) = max_input(|amount_in| swap(amount_in).is_ok()) else {
            return Ok(zero());
        };
        // a maximum past `uint128` bounds no input, a minimum past it leaves none; the pair
        // refuses an input of 0
        let top = max_amount_in
            .as_ref()
            .and_then(|max| u128::try_from(max).ok())
            .map_or(limits_in, |max| max.min(limits_in));
        let Ok(floor) = min_amount_in
            .as_ref()
            .map_or(Ok(1), |min| u128::try_from(min).map(|min| min.max(1)))
        else {
            return Ok(zero());
        };
        let Some(amount_in) = edge_below(floor, top, clears) else {
            return Ok(zero());
        };
        let quote = self.get_amount_out(BigUint::from(amount_in), token_in, token_out)?;
        Ok(PoolSwap::new(BigUint::from(amount_in), quote.amount, quote.new_state, None))
    }

    /// Applies a block's attributes and the pair's balances. A new block starts new transactions,
    /// so the transient storage a quote's `new_state` carried is cleared. The delta is applied to
    /// a copy that replaces the state once all of it applied: a malformed attribute or balance
    /// leaves the state as it was.
    fn delta_transition(
        &mut self,
        delta: ProtocolStateDelta,
        _tokens: &HashMap<Bytes, Token>,
        balances: &Balances,
    ) -> Result<(), TransitionError> {
        let mut next = self.clone();
        for name in &delta.deleted_attributes {
            delete(&mut next.state, name);
        }
        for (name, value) in &delta.updated_attributes {
            if name == IMPLEMENTATION_ATTRIBUTE {
                next.implementation = value.clone();
            }
            apply(&mut next.state, name, value)?;
        }
        // under the state's own id: the delta of a block that changed no attribute carries none
        if let Some(by_token) = balances
            .component_balances
            .get(&self.component_id)
        {
            apply_balances(&mut next.state, by_token)?;
        }
        next.state.tx = TxScratch::default();
        *self = next;
        Ok(())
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
        other
            .as_any()
            .downcast_ref::<UniPoolV3State>()
            .is_some_and(|other| self == other)
    }

    /// Records the block a quote executes in. Every number a swap computes depends on the time
    /// (band decay, interest and supply indices, the price oracle, the ramp, liquidations falling
    /// due), so a new timestamp changes the quotes.
    fn apply_block(&mut self, block: &BlockContext) -> bool {
        let changed = self.timestamp != block.timestamp();
        self.timestamp = block.timestamp();
        changed
    }
}
