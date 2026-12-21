//! One band of an Ekubo v3 limit order book: the 256 levels of one word of the book's bitmaps,
//! on both sides.
//!
//! A swap is `LimitOrders._take` over the band, with an exact input the book consumes in full
//! (`consumeAll`), as the executor encodes it. The take fills the live levels of the side that
//! sells the token bought, from the best price on, at each level's price.
use std::{any::Any, collections::BTreeMap};

use alloy::primitives::U256;
use num_bigint::BigUint;
use serde::{Deserialize, Serialize};
use tycho_common::{
    dto::ProtocolStateDelta,
    models::token::Token,
    simulation::{
        errors::{SimulationError, TransitionError},
        protocol_sim::{Balances, GetAmountOutResult, ProtocolSim},
    },
    Bytes,
};

use super::{
    attributes,
    math::{div_price_x128_down, level_to_price_x128, min_cost_for_one, mul_price_x128_up},
};
use crate::{
    evm::protocol::{
        safe_math::{safe_add_u256, safe_sub_u256},
        u256_num::{biguint_to_uint, u256_to_biguint, u256_to_f64},
    },
    utils::decimals_exponent,
};

/// Gas of the executor's `swap` inside a routed swap that takes part of one level, on the dearer
/// side of the book, as `TakeMeter` in
/// `tycho-execution/contracts/test/protocols/EkuboV3LimitOrders.t.sol` measures it: the take, the
/// payment of the input to Core in the lock callback and the withdrawal of the output.
/// `testGasOfTakes` there checks the figures in `test/assets/ekubo_v3_limit_orders_gas.json`
/// against takes of both sides of a three-level book (run it with `-vv` for the measurements),
/// and `test_gas_constants_match_the_gas_file` checks that these constants equal that file.
pub(super) const BASE_GAS: u64 = 60_000;
/// Gas each level a take exhausts adds: the write of its head, and the read, price and write of
/// the level the take moves on to. It is `exhausted_level_gas` in the same file.
pub(super) const EXHAUSTED_LEVEL_GAS: u64 = 11_000;
/// Gas each queued cohort a take promotes to the head of its level adds: the read and the reset
/// of the cohort's slot. It is `promoted_cohort_gas` in the same file.
pub(super) const PROMOTED_COHORT_GAS: u64 = 5_500;

/// The largest amount a take accepts: `TakeParameters` holds it as an `int128`.
pub(super) const MAX_TAKE_AMOUNT: U256 = U256::from_limbs([u64::MAX, i64::MAX as u64, 0, 0]);

/// The side of the book: asks sell token0 for token1, bids sell token1 for token0.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Side {
    Asks,
    Bids,
}

/// The sizes of one level, in the token its side sells.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Level {
    /// What is left to fill of the head cohort. The level is live, its bit set in the book's
    /// bitmap, exactly while this is not zero.
    pub(super) remaining: U256,
    /// The size of the cohort queued behind the head, which a take fills once the head is
    /// exhausted.
    pub(super) queued: U256,
}

impl Level {
    /// What a take can fill at the level.
    pub(super) fn depth(&self) -> Result<U256, SimulationError> {
        safe_add_u256(self.remaining, self.queued)
    }

    /// `_fillLevel`: fills up to `cap` from the head cohort and, once that is exhausted, from the
    /// queued cohort, which becomes the head. Returns what it filled and whether it promoted the
    /// queued cohort.
    fn fill(&mut self, cap: U256) -> Result<(U256, bool), SimulationError> {
        let mut filled = self.remaining.min(cap);
        self.remaining = safe_sub_u256(self.remaining, filled)?;
        let promoted = self.remaining.is_zero() && !self.queued.is_zero();
        if promoted {
            let from_queued = self
                .queued
                .min(safe_sub_u256(cap, filled)?);
            filled = safe_add_u256(filled, from_queued)?;
            self.remaining = safe_sub_u256(self.queued, from_queued)?;
            self.queued = U256::ZERO;
        }
        Ok((filled, promoted))
    }
}

/// A level a take visits.
#[derive(Clone, Copy, Debug)]
pub(super) struct Visit {
    pub(super) level: i32,
    pub(super) sizes: Level,
    /// The price of the makers' sell token in their buy token, a Q128.128 number.
    pub(super) price: U256,
}

/// What a take does to one side of the band.
struct Take {
    /// The sizes the take leaves at each level it fills from.
    levels: Vec<(i32, Level)>,
    /// The makers' sell token the taker receives.
    filled: U256,
    /// The queued cohorts the take promotes to the head of their level.
    promoted: u64,
    /// What the take leaves of the input once it runs out of levels.
    unspent: U256,
}

/// `LimitOrders._take` over the levels of `walk` with an exact input of `amount_in` that the
/// book consumes in full.
///
/// At each level the take fills what the rest of the input pays for, rounded down, and charges
/// the fill's cost rounded up. Once the rest pays for no unit at the level just visited the take
/// ends and the book keeps that rest. An input the levels do not use up is left unspent.
fn take(walk: &[Visit], amount_in: U256) -> Result<Take, SimulationError> {
    let mut levels = Vec::new();
    let mut unspent = amount_in;
    let mut filled = U256::ZERO;
    let mut promoted = 0;
    for Visit { level, mut sizes, price } in walk.iter().copied() {
        if unspent.is_zero() {
            break;
        }
        let cap = div_price_x128_down(unspent, price)?;
        if !cap.is_zero() {
            let (fill, promoted_queue) = sizes.fill(cap)?;
            unspent = safe_sub_u256(unspent, mul_price_x128_up(fill, price)?)?;
            filled = safe_add_u256(filled, fill)?;
            promoted += u64::from(promoted_queue);
            levels.push((level, sizes));
        }
        if unspent < min_cost_for_one(price)? {
            unspent = U256::ZERO;
        }
    }
    Ok(Take { levels, filled, promoted, unspent })
}

/// The largest input a take over the levels of `walk` uses up, and what it pays out.
///
/// A take uses its input up when it ends at a level, and the largest that does fills every level
/// and leaves one unit less than the last level's price of one unit, which the book keeps. One
/// unit more is left unspent, so the taker would pay for less than it sent and the swap reverts.
/// The amount of a take is an `int128`, which binds first on a band whose levels cost more than
/// that.
fn limits(walk: &[Visit]) -> Result<(U256, U256), SimulationError> {
    let Some(last) = walk.last() else {
        return Ok((U256::ZERO, U256::ZERO));
    };
    let mut max_in = safe_sub_u256(min_cost_for_one(last.price)?, U256::from(1u8))?;
    let mut max_out = U256::ZERO;
    for Visit { level: _, sizes, price } in walk {
        let depth = sizes.depth()?;
        max_in = safe_add_u256(max_in, mul_price_x128_up(depth, *price)?)?;
        max_out = safe_add_u256(max_out, depth)?;
    }
    if max_in > MAX_TAKE_AMOUNT {
        return Ok((MAX_TAKE_AMOUNT, take(walk, MAX_TAKE_AMOUNT)?.filled));
    }
    Ok((max_in, max_out))
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct EkuboV3LimitOrdersState {
    /// The book's tokens, `token0 < token1`, the native token as the zero address.
    pub(super) token0: Bytes,
    pub(super) token1: Bytes,
    /// The band's lowest and highest level, the window of its takes.
    pub(super) min_level: i32,
    pub(super) max_level: i32,
    /// The levels that hold a size, by level.
    pub(super) asks: BTreeMap<i32, Level>,
    pub(super) bids: BTreeMap<i32, Level>,
}

impl EkuboV3LimitOrdersState {
    pub(super) fn levels(&self, side: Side) -> &BTreeMap<i32, Level> {
        match side {
            Side::Asks => &self.asks,
            Side::Bids => &self.bids,
        }
    }

    pub(super) fn levels_mut(&mut self, side: Side) -> &mut BTreeMap<i32, Level> {
        match side {
            Side::Asks => &mut self.asks,
            Side::Bids => &mut self.bids,
        }
    }

    /// The side a swap of `sell` for `buy` takes from: the one whose makers sell `buy`.
    pub(super) fn side(&self, sell: &Bytes, buy: &Bytes) -> Result<Side, SimulationError> {
        if *sell == self.token1 && *buy == self.token0 {
            Ok(Side::Asks)
        } else if *sell == self.token0 && *buy == self.token1 {
            Ok(Side::Bids)
        } else {
            Err(SimulationError::InvalidInput(format!("invalid token pair: {sell}, {buy}"), None))
        }
    }

    /// The levels a take of `side` visits, in its order: the band's live levels, asks from the
    /// lowest and bids from the highest (`LimitOrders._take` walks the bitmap word that way, and
    /// a level's bit is set while its head cohort has something left).
    pub(super) fn walk(&self, side: Side) -> Result<Vec<Visit>, SimulationError> {
        let live = self
            .levels(side)
            .iter()
            .filter(|(_, sizes)| !sizes.remaining.is_zero());
        let walk: Vec<Visit> = match side {
            Side::Asks => live
                .map(|(level, sizes)| visit(*level, *sizes, *level))
                .collect::<Result<_, _>>()?,
            // A bid's price is token1 in token0, the inverse of its level's.
            Side::Bids => live
                .rev()
                .map(|(level, sizes)| visit(*level, *sizes, -*level))
                .collect::<Result<_, _>>()?,
        };
        // Even a nonempty side is unfillable if the largest signed input cannot buy one
        // unit at the best level. The remaining levels are all at least as expensive.
        if walk
            .first()
            .is_some_and(|best| best.price > (MAX_TAKE_AMOUNT << 128_usize))
        {
            return Ok(Vec::new());
        }
        Ok(walk)
    }
}

fn visit(level: i32, sizes: Level, price_level: i32) -> Result<Visit, SimulationError> {
    Ok(Visit { level, sizes, price: level_to_price_x128(price_level)? })
}

fn no_liquidity(side: Side) -> SimulationError {
    let side = match side {
        Side::Asks => "asks",
        Side::Bids => "bids",
    };
    SimulationError::InvalidInput(format!("the band has no fillable {side}"), None)
}

#[typetag::serde]
impl ProtocolSim for EkuboV3LimitOrdersState {
    /// The book charges no fee: a taker pays the level's price.
    fn fee(&self) -> f64 {
        0.0
    }

    /// The price of the best level that sells `base`: what its makers ask for one `base`, in
    /// `quote`. A side with no level has no price and gives the refusal `get_amount_out` gives.
    fn spot_price(&self, base: &Token, quote: &Token) -> Result<f64, SimulationError> {
        let side = self.side(&quote.address, &base.address)?;
        let walk = self.walk(side)?;
        let Visit { level: _, sizes: _, price: price_x128 } = walk
            .first()
            .ok_or_else(|| no_liquidity(side))?;
        // The Q128.128 price is in raw `quote` per raw `base`.
        let price = u256_to_f64(*price_x128)? / 2f64.powi(128) *
            10f64.powi(decimals_exponent(base.decimals, quote.decimals)?);
        if !(price.is_finite() && price > 0.0) {
            return Err(SimulationError::InvalidInput(
                format!(
                    "the price {price_x128} / 2^128 at {} and {} decimals is {price}, outside \
                     what an f64 holds",
                    base.decimals, quote.decimals
                ),
                None,
            ));
        }
        Ok(price)
    }

    fn get_amount_out(
        &self,
        amount_in: BigUint,
        token_in: &Token,
        token_out: &Token,
    ) -> Result<GetAmountOutResult, SimulationError> {
        let side = self.side(&token_in.address, &token_out.address)?;
        let walk = self.walk(side)?;
        let best = walk
            .first()
            .ok_or_else(|| no_liquidity(side))?;
        let amount_in: U256 = biguint_to_uint(&amount_in)?;
        if amount_in.is_zero() {
            return Err(SimulationError::InvalidInput("amount in is zero".to_string(), None));
        }
        let (max_in, _) = limits(&walk)?;
        if amount_in > max_in {
            return Err(SimulationError::InvalidInput(
                format!("amount in {amount_in} exceeds the limit of {max_in}"),
                None,
            ));
        }
        let take = take(&walk, amount_in)?;
        // With consumeAll the book keeps a sub-unit input. A split can still meet its
        // aggregate minimum, so refuse this leg before it enters a route.
        if take.filled.is_zero() {
            let minimum = min_cost_for_one(best.price)?;
            return Err(SimulationError::InvalidInput(
                format!("amount in {amount_in} is below the cost of one output unit ({minimum})"),
                None,
            ));
        }
        if !take.unspent.is_zero() {
            // `limits` is the largest input a take uses up.
            return Err(SimulationError::FatalError(format!(
                "a take of {amount_in} within the limit of {max_in} leaves {} unspent",
                take.unspent
            )));
        }
        let mut new_state = self.clone();
        let levels = new_state.levels_mut(side);
        let mut exhausted = 0;
        for (level, sizes) in take.levels {
            if sizes.remaining.is_zero() {
                levels.remove(&level);
                exhausted += 1;
            } else {
                levels.insert(level, sizes);
            }
        }
        Ok(GetAmountOutResult::new(
            u256_to_biguint(take.filled),
            BigUint::from(
                BASE_GAS + EXHAUSTED_LEVEL_GAS * exhausted + PROMOTED_COHORT_GAS * take.promoted,
            ),
            Box::new(new_state),
        ))
    }

    fn get_limits(
        &self,
        sell_token: Bytes,
        buy_token: Bytes,
    ) -> Result<(BigUint, BigUint), SimulationError> {
        let walk = self.walk(self.side(&sell_token, &buy_token)?)?;
        let (max_in, max_out) = limits(&walk)?;
        Ok((u256_to_biguint(max_in), u256_to_biguint(max_out)))
    }

    fn delta_transition(
        &mut self,
        delta: ProtocolStateDelta,
        _tokens: &std::collections::HashMap<Bytes, Token>,
        _balances: &Balances,
    ) -> Result<(), TransitionError> {
        attributes::apply(self, &delta.updated_attributes, delta.deleted_attributes.iter())
            .map_err(TransitionError::DecodeError)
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
            .downcast_ref::<Self>()
            .is_some_and(|other| self == other)
    }
}
