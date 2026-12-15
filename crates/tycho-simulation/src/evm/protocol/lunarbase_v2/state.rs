use std::{any::Any, collections::HashMap};

use lunarbase_v2_math::{
    Direction, LBCore, LBLane, LBLaneBuilder, LaneSnapshot, QuoteContext, U256,
};
use num_bigint::BigUint;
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

use super::decoder::Wire;
use crate::{
    evm::protocol::u256_num::{biguint_to_uint, u256_to_f64},
    utils::decimals_exponent,
};

// Single-hop BSC router calls used 207k–342k gas on the funded fork.
const DEFAULT_GAS: u64 = 350_000;

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(try_from = "Wire", into = "Wire")]
pub struct LunarBaseV2State {
    pub(super) wire: Wire,
    pub(super) snapshot: LaneSnapshot,
    pub(super) router_registered: bool,
    pub(super) unsupported_policy: bool,
}

fn as_big(value: U256) -> BigUint {
    BigUint::from_bytes_be(&value.to_be_bytes::<32>())
}

fn unavailable() -> SimulationError {
    SimulationError::RecoverableError("LunarBase V2 lane unavailable".into())
}

impl LunarBaseV2State {
    /// Compose one planning snapshot for routes touching several lanes of
    /// this Core. Tycho's independent ProtocolSim clones cannot propagate
    /// a hypothetical CASH withdrawal to their siblings. Apply the route
    /// sequentially to the returned Core, using address zero for native BNB.
    pub fn shared_core(&self, other_lanes: &[&Self]) -> Result<LBCore, SimulationError> {
        let mut core = LBCore::new(self.wire.cash.into(), self.context());
        let mut ids = std::collections::HashSet::new();
        for state in std::iter::once(self).chain(other_lanes.iter().copied()) {
            if state.wire.core != self.wire.core ||
                state.wire.cash != self.wire.cash ||
                state.context() != self.context() ||
                !ids.insert(state.wire.lane_id) ||
                core.get_lane(state.wire.base.into())
                    .is_some()
            {
                return Err(SimulationError::InvalidInput(
                    "inconsistent LunarBase V2 lanes".into(),
                    None,
                ));
            }
            core.add_lane(state.wire.base.into(), state.lane()?)
                .map_err(|err| SimulationError::InvalidInput(err.to_string(), None))?;
        }
        Ok(core)
    }

    fn direction(&self, sell: &Bytes, buy: &Bytes) -> Result<Direction, SimulationError> {
        if sell.as_ref() == self.wire.base && buy.as_ref() == self.wire.cash {
            Ok(Direction::SellBase)
        } else if sell.as_ref() == self.wire.cash && buy.as_ref() == self.wire.base {
            Ok(Direction::BuyBase)
        } else {
            Err(SimulationError::FatalError("wrong LunarBase V2 token pair".into()))
        }
    }

    fn context(&self) -> QuoteContext {
        QuoteContext::new(self.wire.block_number, self.wire.timestamp)
    }

    fn active(&self) -> bool {
        let s = &self.snapshot;
        !self.unsupported_policy &&
            !s.lane_paused &&
            !s.core_paused &&
            s.curve.is_some() &&
            s.principal_cash > 0 &&
            !s.oracle.price.is_zero() &&
            s.oracle
                .valid_through_block
                .is_some_and(|end| self.wire.block_number <= end)
    }

    fn lane(&self) -> Result<LBLane, SimulationError> {
        if !self.active() {
            return Err(unavailable());
        }
        let builder = LBLaneBuilder::new();
        // Router membership is global. Partner markup and fee carry are
        // per output token. The indexed account assumes a non-blacklisted origin.
        let builder = if self.router_registered { builder } else { builder.no_whitelist() };
        builder
            .build(self.snapshot.clone())
            .map_err(|err| SimulationError::FatalError(err.to_string()))
    }

    fn with_fill(&self, snapshot: &LaneSnapshot) -> Self {
        let mut next = self.clone();
        next.snapshot.clone_from(snapshot);
        next.wire
            .write_fill("cash", snapshot.cash, snapshot.cash_partner);
        next.wire
            .write_fill("base", snapshot.base, snapshot.base_partner);
        next
    }

    /// The first non-dust exact-in fill. Exact-out provides the inverse
    /// boundary; always check that the actual forward fill can settle.
    fn first_fill(&self, lane: &LBLane, direction: Direction) -> Option<(u128, U256)> {
        let ctx = self.context();
        let first = lane
            .quote_exact_out(direction, U256::ONE, &ctx)
            .ok()?;
        let input = u128::try_from(first.max(U256::ONE)).ok()?;
        let fill = lane
            .simulate_exact_in(direction, U256::from(input), &ctx)
            .ok()?;
        Some((input, fill.amount_out))
    }
    fn probe(&self, lane: &LBLane, direction: Direction) -> Option<(u128, U256)> {
        let (first, output) = self.first_fill(lane, direction)?;
        // Use a small executable trade to include directional retreat, inventory
        // spread, fee policy and markup. Avoid losing a full atom to rounding.
        let mut input = first.saturating_mul(100_000_000);
        let amount = loop {
            if input <= first {
                input = first;
                break output;
            }
            if let Ok(fill) = lane.simulate_exact_in(direction, U256::from(input), &self.context())
            {
                break fill.amount_out;
            }
            input /= 10;
        };
        Some((input, amount))
    }
}

#[typetag::serde]
impl ProtocolSim for LunarBaseV2State {
    fn fee(&self) -> f64 {
        0.0
    }

    fn spot_price(&self, base: &Token, quote: &Token) -> Result<f64, SimulationError> {
        let direction = self.direction(&base.address, &quote.address)?;
        let lane = self.lane()?;
        let (input, amount) = self
            .probe(&lane, direction)
            .ok_or_else(unavailable)?;
        let scale = 10f64.powi(decimals_exponent(base.decimals, quote.decimals)?);
        Ok(u256_to_f64(amount)? / u256_to_f64(U256::from(input))? * scale)
    }

    fn get_amount_out(
        &self,
        amount_in: BigUint,
        token_in: &Token,
        token_out: &Token,
    ) -> Result<GetAmountOutResult, SimulationError> {
        let direction = self.direction(&token_in.address, &token_out.address)?;
        let lane = self.lane()?;
        let fill = lane
            .simulate_exact_in(direction, biguint_to_uint(&amount_in)?, &self.context())
            .map_err(|err| SimulationError::InvalidInput(format!("LunarBase V2: {err}"), None))?;
        Ok(GetAmountOutResult::new(
            as_big(fill.amount_out),
            DEFAULT_GAS.into(),
            Box::new(self.with_fill(fill.next_lane.snapshot())),
        ))
    }

    fn get_limits(
        &self,
        sell_token: Bytes,
        buy_token: Bytes,
    ) -> Result<(BigUint, BigUint), SimulationError> {
        let direction = self.direction(&sell_token, &buy_token)?;
        let zero = (BigUint::ZERO, BigUint::ZERO);
        if !self.active() {
            return Ok(zero);
        }
        let lane = self.lane()?;
        let Some((mut lo, mut out)) = self.first_fill(&lane, direction) else { return Ok(zero) };
        // Bound the contiguous executable interval to the last atom. SDK
        // settlement enforces both model limits and net inventory after fees.
        let mut hi = u128::MAX;
        let ctx = self.context();
        while lo < hi {
            let mid = lo + (hi - lo).div_ceil(2);
            if let Ok(fill) = lane.simulate_exact_in(direction, U256::from(mid), &ctx) {
                lo = mid;
                out = fill.amount_out;
            } else {
                hi = mid - 1;
            }
        }
        Ok((lo.into(), as_big(out)))
    }

    fn delta_transition(
        &mut self,
        delta: ProtocolStateDelta,
        _tokens: &HashMap<Bytes, Token>,
        _balances: &Balances,
    ) -> Result<(), TransitionError> {
        let mut wire = self.wire.clone();
        for name in delta.deleted_attributes {
            wire.attributes.remove(&name);
        }
        for (name, value) in delta.updated_attributes {
            if let Some(old) = wire.attributes.get_mut(&name) {
                *old = value;
            }
        }
        *self =
            Self::try_from(wire).map_err(|err| TransitionError::DecodeError(err.to_string()))?;
        Ok(())
    }

    fn apply_block(&mut self, block: &BlockContext) -> bool {
        let was_active = self.active();
        let elapsed = self.wire.timestamp != block.timestamp();
        self.wire.block_number = block.number();
        self.wire.timestamp = block.timestamp();
        let accrues = !self
            .snapshot
            .cash
            .lp
            .weighted_yield_rate_bps
            .is_zero() ||
            !self
                .snapshot
                .base
                .lp
                .weighted_yield_rate_bps
                .is_zero();
        was_active != self.active() || (elapsed && self.active() && accrues)
    }

    fn query_pool_swap(&self, params: &QueryPoolSwapParams) -> Result<PoolSwap, SimulationError> {
        let (price, tolerance, min, max, trade) = match params.swap_constraint() {
            SwapConstraint::TradeLimitPrice { limit, tolerance, min_amount_in, max_amount_in } => {
                (limit, *tolerance, min_amount_in, max_amount_in, true)
            }
            SwapConstraint::PoolTargetPrice { target, tolerance, min_amount_in, max_amount_in } => {
                (target, *tolerance, min_amount_in, max_amount_in, false)
            }
        };
        if !tolerance.is_finite() ||
            tolerance < 0.0 ||
            price.numerator == BigUint::ZERO ||
            price.denominator == BigUint::ZERO ||
            matches!((min, max), (Some(a), Some(b)) if a > b)
        {
            return Err(SimulationError::InvalidInput("invalid price query bounds".into(), None));
        }
        let sell = &params.token_in().address;
        let buy = &params.token_out().address;
        let direction = self.direction(sell, buy)?;
        let (mut upper, _) = self.get_limits(sell.clone(), buy.clone())?;
        if let Some(cap) = max {
            upper = upper.min(cap.clone());
        }
        let zero = || PoolSwap::new(BigUint::ZERO, BigUint::ZERO, self.clone_box(), None);
        if upper == BigUint::ZERO || min.as_ref().is_some_and(|m| m > &upper) {
            return Ok(zero());
        }
        let lane = self.lane()?;
        let (first, _) = self
            .first_fill(&lane, direction)
            .ok_or_else(unavailable)?;
        let mut lo = min
            .as_ref()
            .and_then(|x| u128::try_from(x).ok())
            .unwrap_or(first)
            .max(first);
        let mut hi = u128::try_from(&upper)
            .map_err(|_too_wide| SimulationError::FatalError("limit overflow".into()))?;
        let ctx = self.context();
        let mut best = None;
        // Test the cap first. An unreachable lower target is a full fill.
        // Search the interior in atoms, comparing rational prices exactly
        // even when the display price rounds to the requested limit.
        let mut input = hi;
        while lo <= hi {
            let fill = lane
                .simulate_exact_in(direction, U256::from(input), &ctx)
                .map_err(|err| SimulationError::InvalidInput(err.to_string(), None))?;
            let (den, num) = if trade {
                (input, fill.amount_out)
            } else if let Some(probe) = self.probe(&fill.next_lane, direction) {
                probe
            } else {
                // No executable trade remains at depletion. Use the left
                // marginal slope at the terminal boundary.
                let step = first
                    .saturating_mul(100_000_000)
                    .min(input);
                let prior = input - step;
                if prior < first {
                    (input, fill.amount_out)
                } else {
                    let previous = lane
                        .simulate_exact_in(direction, U256::from(prior), &ctx)
                        .map_err(|err| SimulationError::InvalidInput(err.to_string(), None))?;
                    (
                        step,
                        fill.amount_out
                            .saturating_sub(previous.amount_out),
                    )
                }
            };
            if as_big(num) * &price.denominator >= BigUint::from(den) * &price.numerator {
                best = Some(fill);
                if input == hi {
                    break;
                }
                lo = input + 1;
            } else {
                hi = input - 1;
            }
            if lo > hi {
                break;
            }
            input = lo + (hi - lo) / 2;
        }
        let Some(fill) = best else { return Ok(zero()) };
        Ok(PoolSwap::new(
            as_big(fill.amount_in),
            as_big(fill.amount_out),
            Box::new(self.with_fill(fill.next_lane.snapshot())),
            None,
        ))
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
        other.as_any().downcast_ref::<Self>() == Some(self)
    }
}
