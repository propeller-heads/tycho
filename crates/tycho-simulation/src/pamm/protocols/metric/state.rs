use std::{any::Any, collections::HashMap};

use num_bigint::BigUint;
use num_traits::Zero;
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

use super::fill::{exact_fill_inside_bin, Bin, BookSide};
use crate::{
    book::{component::PairState, sim},
    pamm::protocols::metric::models::{MetricBidAskResponse, MetricDepthBin, MetricMetadata},
    utils::saturating_sub,
};

/// Gas estimate for one MetricExecutor swap (pool swap + callback settlement).
const METRIC_SWAP_GAS: u64 = 235_000;

/// The error of a swap on the other direction once a swap filled this one.
const OTHER_DIRECTION_AFTER_FILL: &str =
    "Metric depth does not describe the pool after a fill in the other direction";

/// The error for a side Metric quotes no price on, or holds no depth on.
const NO_TRADABLE_SIDE: &str =
    "Metric pool has no tradable side in this direction (no price or no depth)";

/// The error for a direction an earlier fill has used up.
const USED_UP_BY_FILL: &str = "Metric side is used up by earlier swaps on this state";

/// One Metric pool, priced from the bid and ask depth of its latest API quote. A swap walks the
/// depth bins of its side and returns the pool after it: the state records the input sold into
/// that side, so a later swap in the same direction walks on from there (see `get_amount_out`).
#[derive(Clone, derive_more::Debug, Serialize, Deserialize)]
pub struct MetricState {
    pub(super) base_token: Token,
    pub(super) quote_token: Token,
    #[debug("{{ pool_address: {:?}, .. }}", metadata.pool_address)]
    pub(super) metadata: MetricMetadata,
    /// The depth bins are too long for a log line; the timestamp says which quote this is.
    #[debug("{{ server_ts: {}, .. }}", bid_ask.server_ts)]
    pub(super) bid_ask: MetricBidAskResponse,
    /// What earlier swaps filled on this state. A state serialized without a fill deserializes
    /// with none, as `PriceLevelStreamState` does.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) fill: Option<MetricFill>,
}

/// The input earlier swaps sold into one side of the pool, in atomic units.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct MetricFill {
    direction: MetricDirection,
    /// The input of every earlier swap in `direction`, summed.
    amount_in: BigUint,
}

impl MetricState {
    fn direction(
        &self,
        token_in: &Bytes,
        token_out: &Bytes,
    ) -> Result<MetricDirection, SimulationError> {
        if token_in == &self.base_token.address && token_out == &self.quote_token.address {
            Ok(MetricDirection::ZeroForOne)
        } else if token_in == &self.quote_token.address && token_out == &self.base_token.address {
            Ok(MetricDirection::OneForZero)
        } else {
            Err(SimulationError::InvalidInput(
                format!(
                    "Invalid token addresses. Got {token_in} and {token_out}, expected {} / {}",
                    self.base_token.address, self.quote_token.address
                ),
                None,
            ))
        }
    }

    /// The book side `direction` trades against — the bid when selling token0, the ask when
    /// buying it — or `None` when that side cannot be traded: Metric quotes no price on it or it
    /// has no depth.
    fn tradable_side(
        &self,
        direction: MetricDirection,
    ) -> Result<Option<TradableSide<'_>>, SimulationError> {
        let bins = match direction {
            MetricDirection::ZeroForOne => self.bid_ask.tradable_bids(),
            MetricDirection::OneForZero => self.bid_ask.tradable_asks(),
        };
        let Some(bins) = bins else {
            return Ok(None);
        };
        let Some((last_bin, _)) = bins.split_last() else {
            return Ok(None);
        };
        let price = match direction {
            MetricDirection::ZeroForOne => self.bid_ask.bid_price()?,
            MetricDirection::OneForZero => self.bid_ask.ask_price()?,
        };
        let Some(price) = price else {
            return Ok(None);
        };
        let side = match direction {
            MetricDirection::ZeroForOne => BookSide::Bids,
            MetricDirection::OneForZero => BookSide::Asks,
        };
        let decimals = (self.base_token.decimals, self.quote_token.decimals);
        Ok(Some(TradableSide { price, bins, last_bin, side, decimals }))
    }

    /// The fill an earlier swap made on `direction`, if any. Errors when the state was filled on
    /// the other direction.
    fn recorded_fill(
        &self,
        direction: MetricDirection,
    ) -> Result<Option<&MetricFill>, SimulationError> {
        match &self.fill {
            Some(fill) if fill.direction == direction => Ok(Some(fill)),
            Some(_) => {
                Err(SimulationError::InvalidInput(OTHER_DIRECTION_AFTER_FILL.to_string(), None))
            }
            None => Ok(None),
        }
    }

    /// The tradable side `direction` walks, with the most output a swap on it can pay: the side's
    /// depth, capped by the output inventory the swap draws on. `None` when the side cannot be
    /// traded (see `tradable_side`).
    fn walkable_side(
        &self,
        direction: MetricDirection,
    ) -> Result<Option<WalkableSide<'_>>, SimulationError> {
        let Some(side) = self.tradable_side(direction)? else {
            return Ok(None);
        };
        let inventory = match direction {
            MetricDirection::ZeroForOne => self.bid_ask.total_token1_available()?,
            MetricDirection::OneForZero => self.bid_ask.total_token0_available()?,
        };
        let output_cap = side
            .last_bin
            .cumulative_volume
            .clone()
            .min(inventory);
        Ok(Some(WalkableSide { side, output_cap }))
    }

    /// The output the walk pays for the input `fill` sold into its side: what the pool has paid
    /// out of that side so far.
    fn filled_output(&self, fill: &MetricFill) -> Result<BigUint, SimulationError> {
        let Some(walkable) = self.walkable_side(fill.direction)? else {
            return Err(SimulationError::InvalidInput(NO_TRADABLE_SIDE.into(), None));
        };
        Ok(walkable.walk(&fill.amount_in)?.output)
    }

    /// The price of the next unit after the fill, in token1 per token0: the average price of the
    /// bin that unit comes from. A bin's price moves in a straight line through it, so its average
    /// is within half the bin's width of any price inside it. An invalid-input error once the fill
    /// used up the side.
    fn price_after_fill(&self, fill: &MetricFill) -> Result<f64, SimulationError> {
        let Some(walkable) = self.walkable_side(fill.direction)? else {
            return Err(SimulationError::InvalidInput(NO_TRADABLE_SIDE.into(), None));
        };
        let WalkEnd::InBin(NextBin { input, output }) = walkable.walk(&fill.amount_in)?.end else {
            return Err(SimulationError::InvalidInput(USED_UP_BY_FILL.into(), None));
        };
        let (decimals0, decimals1) = walkable.side.decimals;
        Ok(match walkable.side.side {
            BookSide::Bids => sim::to_human(&output, decimals1) / sim::to_human(&input, decimals0),
            BookSide::Asks => sim::to_human(&input, decimals1) / sim::to_human(&output, decimals0),
        })
    }

    /// The limits of a swap in `direction` on the quoted book, before any fill.
    fn unfilled_limits(
        &self,
        direction: MetricDirection,
    ) -> Result<(BigUint, BigUint), SimulationError> {
        let Some(walkable) = self.walkable_side(direction)? else {
            // An untradable side is no swap at any size, so there is no limit to report.
            return Err(SimulationError::InvalidInput(NO_TRADABLE_SIDE.into(), None));
        };
        let last_bin = walkable.side.last_bin;
        let output_cap = walkable.output_cap.clone();

        // The sell limit is the input the walk takes to reach the output cap, so a swap of that
        // input pays exactly the cap, and a swap after a partial fill sees what is left.
        let walk = walkable.walk(&last_bin.cumulative_input_volume)?;
        Ok((walk.consumed_input, output_cap))
    }
}

/// One side of the book that can be traded: Metric quotes its price and it has at least one
/// bin.
struct TradableSide<'a> {
    /// Top-of-book price of token0 in token1.
    price: f64,
    /// The side's bins, nearest the top of the book first.
    bins: &'a [MetricDepthBin],
    /// The deepest bin, which carries the side's cumulative totals.
    last_bin: &'a MetricDepthBin,
    /// Which side of the book an order walks, and the token0 and token1 decimals.
    side: BookSide,
    decimals: (u32, u32),
}

/// A tradable side a swap walks, and the most output the walk can pay.
struct WalkableSide<'a> {
    side: TradableSide<'a>,
    /// The side's depth, capped by the output inventory the swap draws on.
    output_cap: BigUint,
}

impl WalkableSide<'_> {
    /// Walks the side's bins with `amount_in`, paying at most `output_cap`.
    fn walk(&self, amount_in: &BigUint) -> Result<DepthFill, SimulationError> {
        depth_output_for_input(
            self.side.bins,
            self.side.side,
            self.side.decimals,
            amount_in,
            &self.output_cap,
        )
    }
}

/// Which way a swap trades the pool: `ZeroForOne` sells token0 into the bids, `OneForZero` buys
/// it from the asks. A recorded fill serializes it, so renaming a variant breaks stored states.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
enum MetricDirection {
    ZeroForOne,
    OneForZero,
}

#[derive(Debug)]
struct DepthFill {
    output: BigUint,
    /// The input the walk took; the rest of the input it was given is unused.
    consumed_input: BigUint,
    end: WalkEnd,
}

/// Where a depth walk stopped.
#[derive(Debug, PartialEq)]
enum WalkEnd {
    /// The input ran out inside this bin, which the next unit comes from.
    InBin(NextBin),
    /// The walk took all its input and no bin is left to price: it stopped at the output cap or
    /// at the end of the depth, or it was given no input.
    NoNextBin,
    /// The output cap or the end of the depth came first; part of the input is unused.
    Exhausted,
}

/// The bin a walk stopped inside: its whole input and output.
#[derive(Debug, PartialEq)]
struct NextBin {
    input: BigUint,
    output: BigUint,
}

impl PairState for MetricState {
    fn base_token(&self) -> &Token {
        &self.base_token
    }

    fn quote_token(&self) -> &Token {
        &self.quote_token
    }

    fn directions(&self) -> Vec<(Bytes, Bytes)> {
        let tradable =
            |direction| matches!(self.tradable_side(direction), Ok(Some(side)) if side.price > 0.0);
        sim::directions(
            &self.base_token,
            &self.quote_token,
            tradable(MetricDirection::ZeroForOne),
            tradable(MetricDirection::OneForZero),
        )
    }
}

#[typetag::serde]
impl ProtocolSim for MetricState {
    fn fee(&self) -> f64 {
        0.0
    }

    /// Before a fill, both argument orders give the mid of the bid and ask.
    ///
    /// After a fill this prices the direction that sells `base` for `quote`, unlike the trait's
    /// doc, which asks for the price of buying `base`. That is the direction `AllPairs`,
    /// `PriceLevelStreamState`, the VM adapters and Curve price, and the one a caller pricing a
    /// hop by its `token_in` and `token_out` reads. The order the fill went gives the average
    /// price of the bin the next unit comes from. The other order is refused, as a swap that way
    /// is.
    fn spot_price(&self, base: &Token, quote: &Token) -> Result<f64, SimulationError> {
        let direction = self.direction(&base.address, &quote.address)?;
        let price = match self.recorded_fill(direction)? {
            Some(fill) => self.price_after_fill(fill)?,
            None => {
                let side_price = |direction| -> Result<Option<f64>, SimulationError> {
                    Ok(self
                        .tradable_side(direction)?
                        .map(|side| side.price))
                };
                let bid = side_price(MetricDirection::ZeroForOne)?;
                let ask = side_price(MetricDirection::OneForZero)?;
                match (bid, ask) {
                    (Some(bid), Some(ask)) => (bid + ask) / 2.0,
                    (Some(bid), None) => bid,
                    (None, Some(ask)) => ask,
                    (None, None) => {
                        return Err(SimulationError::InvalidInput("No liquidity".into(), None))
                    }
                }
            }
        };
        Ok(match direction {
            MetricDirection::ZeroForOne => price,
            MetricDirection::OneForZero => 1.0 / price,
        })
    }

    /// The output of `amount_in` walking the depth of its side, with the fill recorded in the
    /// returned state, which is the pool after the swap. Every swap costs the gas of one swap.
    ///
    /// On a state that already holds a fill in this direction, the swap pays
    /// `walk(previous + amount_in) - walk(previous)`: the rest of one walk through the depth.
    /// The depth carries neither how far into its bin the pool already is nor how its inventory
    /// moves its prices, so this models the pool after a fill with these limits:
    /// - On narrow bins it matches the pool: on Base WETH/USDC
    ///   (`0x600668566fc5E9d471A1A235937221e39aC0ed04`, block 48957697, bins under 1 bp) two halves
    ///   of a 0.1, 1 or 5 WETH sale pay the whole sale to one raw unit.
    /// - On curved bins it under-quotes: the pool prices each swap from where the previous one left
    ///   it, and two swaps into a bid bin with `E / I` about 6% pay 1.7 to 13.3 bp more than one
    ///   swap of their total.
    /// - On a bid bin whose output dips (`E / I` above `√2 − 1`), a swap into the dip pays 0 where
    ///   the pool pays more.
    /// - A swap in the other direction is refused: the pool trades it at prices its inventory has
    ///   moved, by a rule the depth does not carry.
    fn get_amount_out(
        &self,
        amount_in: BigUint,
        token_in: &Token,
        token_out: &Token,
    ) -> Result<GetAmountOutResult, SimulationError> {
        // The pool a Metric swap settles against reverts `InvalidAmount()` on a zero input, and
        // the venue's routing API answers one with `400 amountIn must be positive`.
        sim::require_positive_amount(&amount_in)?;

        let direction = self.direction(&token_in.address, &token_out.address)?;
        let previous = self.recorded_fill(direction)?;
        let Some(walkable) = self.walkable_side(direction)? else {
            return Err(SimulationError::InvalidInput(
                format!("{NO_TRADABLE_SIDE}. Input {amount_in} cannot be filled"),
                None,
            ));
        };
        let merged_in = match previous {
            Some(previous) => &previous.amount_in + &amount_in,
            None => amount_in.clone(),
        };

        // The depth walk runs entirely in raw integer units on Metric's own per-bin accounting,
        // so the cap it reports when the depth is exhausted is exact (no f64 round-trip); see
        // `depth_output_for_input` for the intra-bin rounding.
        let walk = walkable.walk(&merged_in)?;
        let paid_before = match previous {
            Some(fill) => self.filled_output(fill)?,
            None => BigUint::ZERO,
        };
        let new_state = Self {
            fill: Some(MetricFill {
                direction,
                // A partly filled swap records the merged input it was given, not the input the
                // walk took. Every reader then finds the side used up whatever the recorded
                // size: the limits saturate to zero, the walk has no next bin, and a further
                // swap is exhausted.
                amount_in: merged_in,
            }),
            ..self.clone()
        };
        // The walk's output does not always grow with its input: rounding inside a bin can take
        // a raw unit off, and on a steep bid bin the output peaks and then falls, as the pool's
        // own does. A swap that would pay less than nothing pays nothing.
        let result = GetAmountOutResult {
            amount: saturating_sub(&walk.output, &paid_before),
            gas: BigUint::from(METRIC_SWAP_GAS),
            new_state: Box::new(new_state),
        };
        if let WalkEnd::Exhausted = walk.end {
            return Err(SimulationError::InvalidInput(
                format!(
                    "Metric pool depth exhausted. Input {amount_in} cannot be fully filled; \
                     tradable depth caps output at {}",
                    saturating_sub(&walkable.output_cap, &paid_before)
                ),
                Some(result),
            ));
        }
        Ok(result)
    }

    fn get_limits(
        &self,
        sell_token: Bytes,
        buy_token: Bytes,
    ) -> Result<(BigUint, BigUint), SimulationError> {
        let direction = self.direction(&sell_token, &buy_token)?;
        let fill = self.recorded_fill(direction)?;
        let (sell_limit, buy_limit) = self.unfilled_limits(direction)?;
        Ok(match fill {
            Some(fill) => (
                saturating_sub(&sell_limit, &fill.amount_in),
                saturating_sub(&buy_limit, &self.filled_output(fill)?),
            ),
            None => (sell_limit, buy_limit),
        })
    }

    fn delta_transition(
        &mut self,
        _delta: ProtocolStateDelta,
        _tokens: &HashMap<Bytes, Token>,
        _balances: &Balances,
    ) -> Result<(), TransitionError> {
        // RFQ updates arrive as full API snapshots, not block deltas.
        Err(TransitionError::DecodeError(
            "Metric RFQ state is snapshot-based and does not support deltas".into(),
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
        if let Some(other_state) = other
            .as_any()
            .downcast_ref::<MetricState>()
        {
            self.base_token == other_state.base_token &&
                self.quote_token == other_state.quote_token &&
                self.metadata == other_state.metadata &&
                self.bid_ask == other_state.bid_ask &&
                self.fill == other_state.fill
        } else {
            false
        }
    }
}

/// Walks the depth bins and computes the output bought by `amount_in`, entirely in raw integer
/// units using Metric's own per-bin accounting.
///
/// Full bins cost exactly their `cumulativeInputVolume` difference — Metric's authoritative,
/// fee-adjusted accounting. The bin an order ends in is priced along its own straight-line curve
/// (see `fill::exact_fill_inside_bin`). A bin the inventory cap cuts short is charged pro-rata.
fn depth_output_for_input(
    bins: &[MetricDepthBin],
    side: BookSide,
    decimals: (u32, u32),
    amount_in: &BigUint,
    output_cap: &BigUint,
) -> Result<DepthFill, SimulationError> {
    if amount_in.is_zero() || output_cap.is_zero() {
        return Ok(DepthFill {
            output: BigUint::ZERO,
            consumed_input: BigUint::ZERO,
            end: if amount_in.is_zero() { WalkEnd::NoNextBin } else { WalkEnd::Exhausted },
        });
    }

    let mut previous_output = BigUint::ZERO;
    let mut previous_input = BigUint::ZERO;
    let mut remaining_input = amount_in.clone();
    let mut output = BigUint::ZERO;
    let mut next_bin = None;

    for bin in bins {
        // Metric reports both sides cumulatively to each boundary: output volume in output-token
        // raw units and the input required to reach it in input-token raw units. Adjacent
        // differences give the per-bin amounts.
        let cumulative_output = &bin.cumulative_volume;
        let cumulative_input = &bin.cumulative_input_volume;
        if cumulative_output < &previous_output || cumulative_input < &previous_input {
            return Err(SimulationError::RecoverableError(
                "Metric depth cumulative volumes are not monotonic".into(),
            ));
        }
        let volume_in_bin = cumulative_output - &previous_output;
        let input_in_bin = cumulative_input - &previous_input;
        previous_output = cumulative_output.clone();
        previous_input = cumulative_input.clone();

        // Price-grid bins without liquidity carry neither volume nor input.
        if volume_in_bin.is_zero() && input_in_bin.is_zero() {
            continue;
        }
        // A bin with volume but no input (or vice versa) would hand out output for free or charge
        // input for nothing; refuse to price against corrupt data.
        if volume_in_bin.is_zero() || input_in_bin.is_zero() {
            return Err(SimulationError::RecoverableError(
                "Metric depth bin has inconsistent volume and input".into(),
            ));
        }

        let output_capacity = output_cap - &output;
        if output_capacity.is_zero() {
            break;
        }

        if volume_in_bin > output_capacity {
            // The aggregate inventory cap cuts the bin short: charge the fillable slice pro-rata,
            // rounding the input up so the quote never undercharges.
            let fillable_input = (&input_in_bin * &output_capacity + &volume_in_bin -
                BigUint::from(1u8)) /
                &volume_in_bin;
            if remaining_input >= fillable_input {
                output += &output_capacity;
                remaining_input -= &fillable_input;
                continue;
            }
            output += &output_capacity * &remaining_input / &fillable_input;
            remaining_input = BigUint::ZERO;
            next_bin = Some(NextBin { input: input_in_bin, output: volume_in_bin });
            break;
        }

        if remaining_input >= input_in_bin {
            output += &volume_in_bin;
            remaining_input -= &input_in_bin;
            continue;
        }

        // The input runs out inside this bin: the exact fill along the bin's own curve.
        let bin_curve = Bin { input: &input_in_bin, output: &volume_in_bin, price: &bin.price };
        output += exact_fill_inside_bin(bin_curve, side, &remaining_input, decimals)
            .unwrap_or_else(|| &volume_in_bin * &remaining_input / &input_in_bin);
        remaining_input = BigUint::ZERO;
        next_bin = Some(NextBin { input: input_in_bin, output: volume_in_bin });
        break;
    }

    let end = match next_bin {
        Some(bin) => WalkEnd::InBin(bin),
        None if remaining_input.is_zero() => WalkEnd::NoNextBin,
        None => WalkEnd::Exhausted,
    };
    Ok(DepthFill { output, consumed_input: amount_in - &remaining_input, end })
}

#[cfg(test)]
mod tests {
    use std::str::FromStr;

    use tycho_common::models::Chain;

    use super::*;
    use crate::pamm::protocols::metric::models::MetricDepth;

    fn big(value: &str) -> BigUint {
        value.parse().unwrap()
    }

    fn weth() -> Token {
        Token::new(
            &Bytes::from_str("0xC02aaA39b223FE8D0A0e5C4F27eAD9083C756Cc2").unwrap(),
            "WETH",
            18,
            0,
            &[Some(2300)],
            Chain::Ethereum,
            100,
        )
    }

    fn usdc() -> Token {
        Token::new(
            &Bytes::from_str("0xA0b86991c6218b36c1d19D4a2e9Eb0cE3606eB48").unwrap(),
            "USDC",
            6,
            0,
            &[Some(1)],
            Chain::Ethereum,
            100,
        )
    }

    fn base_weth() -> Token {
        Token::new(
            &Bytes::from_str("0x4200000000000000000000000000000000000006").unwrap(),
            "WETH",
            18,
            0,
            &[Some(2300)],
            Chain::Base,
            100,
        )
    }

    fn base_usdc() -> Token {
        Token::new(
            &Bytes::from_str("0x833589fCD6eDb6E08f4c7C32D4f71b54bdA02913").unwrap(),
            "USDC",
            6,
            0,
            &[Some(1)],
            Chain::Base,
            100,
        )
    }

    fn state() -> MetricState {
        let weth = weth();
        let usdc = usdc();
        let metadata = MetricMetadata {
            pool_address: Bytes::from_str("0xbF48bCf474d57fF82A3215319229e0DE1476A557").unwrap(),
            token0: weth.address.clone(),
            token1: usdc.address.clone(),
            tvl_fiat: Some(3000.0),
            pause_level: Some(0),
        };
        let bid_ask = MetricBidAskResponse {
            // 3000 * 2^64
            bid_adj: big("55340232221128654848000"),
            // 3010 * 2^64
            ask_adj: big("55524699661865750400000"),
            total_token0_available: Some(big("10000000000000000000")),
            total_token1_available: Some(big("30000000000")),
            server_ts: 100,
            price_provider_status: Some("healthy".to_string()),
            // One flat bin per side at the quoted prices: the bid buys 10 WETH for 30000 USDC
            // (3000), the ask sells 10 WETH for 30100 USDC (3010). Closing at the
            // quoted price keeps each bin flat, so the walk takes the proportional
            // share.
            depth: MetricDepth {
                bids: vec![MetricDepthBin {
                    price: big("55340232221128654848000"),
                    ..depth_bin("30000000000", "10000000000000000000")
                }],
                asks: vec![MetricDepthBin {
                    price: big("55524699661865750400000"),
                    ..depth_bin("10000000000000000000", "30100000000")
                }],
            },
        };
        MetricState { base_token: weth, quote_token: usdc, metadata, bid_ask, fill: None }
    }

    /// A book whose bid side Metric closed, as it answers one: the bid sentinel and no bid bins.
    /// The ask side is one bin selling 1 WETH for 3011 USDC.
    fn state_without_bid() -> MetricState {
        let mut state = state();
        state.bid_ask.bid_adj = BigUint::zero();
        state.bid_ask.depth.bids = vec![];
        state.bid_ask.depth.asks = vec![depth_bin("1000000000000000000", "3011000000")];
        state
    }

    /// A book whose ask side Metric closed: the ask sentinel and no ask bins. The bid side is one
    /// bin buying 1 WETH for 2999 USDC.
    fn state_without_ask() -> MetricState {
        let mut state = state();
        state.bid_ask.ask_adj = BigUint::from(u128::MAX);
        state.bid_ask.depth.asks = vec![];
        state.bid_ask.depth.bids = vec![depth_bin("2999000000", "1000000000000000000")];
        state
    }

    /// A side whose price Metric quotes but whose depth holds nothing is not traded at the top of
    /// the book: there is no size the quote is good for. Metric sends such a side either with no
    /// bins or with bins whose volumes are all zero.
    #[rstest::rstest]
    #[case::no_bins(vec![])]
    #[case::bins_without_volume(vec![depth_bin("0", "0"), depth_bin("0", "0")])]
    fn a_priced_side_without_depth_is_not_tradable(#[case] bids: Vec<MetricDepthBin>) {
        let mut state = state();
        state.bid_ask.depth.bids = bids;
        let ask = state
            .bid_ask
            .ask_price()
            .unwrap()
            .unwrap();

        assert_eq!(state.directions(), vec![(usdc().address, weth().address)]);
        assert_eq!(
            state
                .spot_price(&weth(), &usdc())
                .unwrap(),
            ask
        );
        assert!(matches!(
            state.get_limits(weth().address, usdc().address),
            Err(SimulationError::InvalidInput(_, None))
        ));
        let Err(SimulationError::InvalidInput(msg, None)) =
            state.get_amount_out(big("100000000000000000"), &weth(), &usdc())
        else {
            panic!("selling WETH into a bid without depth must fail");
        };
        assert!(msg.contains("no tradable side"), "{msg}");
    }

    /// A side Metric closed by its sentinel price is not traded even when bins are left on it.
    #[test]
    fn a_side_with_bins_but_no_price_is_not_tradable() {
        let mut state = state();
        state.bid_ask.ask_adj = BigUint::from(u128::MAX);

        assert_eq!(state.directions(), vec![(weth().address, usdc().address)]);
        assert!(state
            .get_amount_out(big("3010000000"), &usdc(), &weth())
            .is_err());
    }

    #[test]
    fn book_without_bid_trades_only_the_ask_side() {
        let state = state_without_bid();
        let ask = state
            .bid_ask
            .ask_price()
            .unwrap()
            .unwrap();

        assert!(state.bid_ask.is_quotable());
        assert_eq!(
            state
                .spot_price(&weth(), &usdc())
                .unwrap(),
            ask
        );
        assert!(matches!(
            state.get_limits(weth().address, usdc().address),
            Err(SimulationError::InvalidInput(_, None))
        ));
        let Err(SimulationError::InvalidInput(msg, None)) =
            state.get_amount_out(big("100000000000000000"), &weth(), &usdc())
        else {
            panic!("selling WETH into a book without a bid must fail");
        };
        assert!(msg.contains("no tradable side"), "{msg}");
        assert_eq!(
            state
                .get_limits(usdc().address, weth().address)
                .unwrap(),
            (big("3011000000"), big("1000000000000000000"))
        );
    }

    #[test]
    fn book_without_ask_trades_only_the_bid_side() {
        let state = state_without_ask();
        let bid = state
            .bid_ask
            .bid_price()
            .unwrap()
            .unwrap();

        assert!(state.bid_ask.is_quotable());
        assert_eq!(
            state
                .spot_price(&weth(), &usdc())
                .unwrap(),
            bid
        );
        assert!(matches!(
            state.get_limits(usdc().address, weth().address),
            Err(SimulationError::InvalidInput(_, None))
        ));
        let Err(SimulationError::InvalidInput(msg, None)) =
            state.get_amount_out(big("300000000"), &usdc(), &weth())
        else {
            panic!("buying WETH from a book without an ask must fail");
        };
        assert!(msg.contains("no tradable side"), "{msg}");
        assert_eq!(
            state
                .get_limits(weth().address, usdc().address)
                .unwrap(),
            (big("1000000000000000000"), big("2999000000"))
        );
    }

    /// A zero ask price is no quote, so the ask side is not traded even with bins on it:
    /// `directions`, `get_limits` and `get_amount_out` all leave it out, and the bid side still
    /// trades.
    #[test]
    fn zero_ask_price_is_not_quoted() {
        let mut state = state();
        state.bid_ask.ask_adj = BigUint::zero();

        assert!(state.bid_ask.is_quotable());
        assert_eq!(state.directions(), vec![(weth().address, usdc().address)]);
        assert!(matches!(
            state.get_limits(usdc().address, weth().address),
            Err(SimulationError::InvalidInput(_, None))
        ));
        let Err(SimulationError::InvalidInput(msg, None)) =
            state.get_amount_out(big("300000000"), &usdc(), &weth())
        else {
            panic!("buying WETH from a zero ask price must fail");
        };
        assert!(msg.contains("no tradable side"), "{msg}");
    }

    #[test]
    fn book_without_quotes_has_no_spot_price() {
        let mut state = state();
        state.bid_ask.bid_adj = BigUint::zero();
        state.bid_ask.ask_adj = BigUint::from(u128::MAX);

        let Err(SimulationError::InvalidInput(msg, None)) = state.spot_price(&weth(), &usdc())
        else {
            panic!("a book without quotes has no spot price");
        };
        assert_eq!(msg, "No liquidity");
    }

    #[test]
    fn get_amount_out_zero_for_one() {
        let state = state();
        let result = state
            .get_amount_out(
                BigUint::from(1_000_000_000_000_000_000u128),
                &state.base_token,
                &state.quote_token,
            )
            .unwrap();

        assert_eq!(result.amount, BigUint::from(3_000_000_000u64));
    }

    #[test]
    fn get_amount_out_one_for_zero() {
        let state = state();
        let result = state
            .get_amount_out(BigUint::from(3_010_000_000u64), &state.quote_token, &state.base_token)
            .unwrap();

        assert_eq!(result.amount, BigUint::from(1_000_000_000_000_000_000u128));
    }

    #[test]
    fn get_amount_out_caps_to_available_liquidity() {
        let mut state = state();
        state.bid_ask.total_token1_available = Some(big("1500000000"));
        let err = state
            .get_amount_out(
                BigUint::from(1_000_000_000_000_000_000u128),
                &state.base_token,
                &state.quote_token,
            )
            .unwrap_err();

        assert!(matches!(err, SimulationError::InvalidInput(_, Some(_))));
    }

    #[test]
    fn get_amount_out_depth_exhausted_reports_depth_message() {
        let mut state = state();
        state.bid_ask.depth.bids = vec![MetricDepthBin {
            bin_idx: 0,
            // 2900 * 2^64
            price: big("53495557813757699686400"),
            // Only 3000 USDC of depth, far less than the 30000 USDC aggregate inventory.
            cumulative_volume: big("3000000000"),
            // Full-bin input at avg price 2950 (3000 USDC / 2950) ≈ 1.0169 WETH.
            cumulative_input_volume: big("1016949152542372881"),
        }];

        let err = state
            .get_amount_out(
                // 2 WETH buys more output than the depth can fill.
                BigUint::from(2_000_000_000_000_000_000u128),
                &state.base_token,
                &state.quote_token,
            )
            .unwrap_err();

        match err {
            SimulationError::InvalidInput(msg, Some(_)) => {
                assert!(msg.contains("depth exhausted"), "unexpected message: {msg}");
            }
            other @ (SimulationError::FatalError(_) |
            SimulationError::InvalidInput(..) |
            SimulationError::RecoverableError(_)) => panic!("expected InvalidInput, got {other:?}"),
        }
    }

    #[test]
    fn get_amount_out_exhausted_returns_exact_cap() {
        let mut state = state();
        // An 18-decimal cap above 2^53 that is NOT representable exactly as f64. This is the
        // value from the production log; the f64 round-trip would drift it to ...662912.
        let cap = "6575581573690662958";
        state.bid_ask.depth.asks = vec![MetricDepthBin {
            bin_idx: 0,
            // 3100 * 2^64
            price: big("57184906628499610009600"),
            cumulative_volume: big(cap),
            // Full-bin input at avg price 3055 (~6.5756 WETH * 3055) ≈ 20088 USDC, below the
            // 30000 USDC input so the whole bin is consumed and the trade is depth-exhausted.
            cumulative_input_volume: big("20088000000"),
        }];

        let err = state
            .get_amount_out(
                // 30000 USDC buys more WETH than the depth can fill.
                BigUint::from(30_000_000_000u64),
                &state.quote_token,
                &state.base_token,
            )
            .unwrap_err();

        match err {
            SimulationError::InvalidInput(msg, Some(res)) => {
                assert!(msg.contains("depth exhausted"), "unexpected message: {msg}");
                // Exact cap, not the f64-reconstructed 6575581573690662912.
                assert_eq!(res.amount, BigUint::from_str(cap).unwrap());
            }
            other @ (SimulationError::FatalError(_) |
            SimulationError::InvalidInput(..) |
            SimulationError::RecoverableError(_)) => panic!("expected InvalidInput, got {other:?}"),
        }
    }

    #[test]
    fn get_limits_caps_to_depth() {
        let mut state = state();
        state.bid_ask.depth.bids = vec![MetricDepthBin {
            bin_idx: 0,
            // 2900 * 2^64
            price: big("53495557813757699686400"),
            // 1500 USDC of depth, below the 30000 USDC aggregate inventory.
            cumulative_volume: big("1500000000"),
            // 1500 USDC / avg price 2950 ≈ 0.508 WETH.
            cumulative_input_volume: big("508474576271186440"),
        }];

        let (sell_limit, buy_limit) = state
            .get_limits(state.base_token.address.clone(), state.quote_token.address.clone())
            .unwrap();

        // Output limit follows the depth, not the aggregate inventory.
        assert_eq!(buy_limit, BigUint::from(1_500_000_000u64));
        // Input limit is Metric's own accounting: the last bin's cumulativeInputVolume.
        assert_eq!(sell_limit, BigUint::from(508_474_576_271_186_440u128));
    }

    #[test]
    fn get_limits_aggregate_truncates_depth() {
        let mut state = state();
        // Aggregate inventory (1000 USDC) is below the 3000 USDC depth total, so the exact
        // last-bin input does not apply and the limit is the input the depth walk takes for that
        // inventory.
        state.bid_ask.total_token1_available = Some(big("1000000000"));
        state.bid_ask.depth.bids = vec![MetricDepthBin {
            bin_idx: 0,
            // 2900 * 2^64
            price: big("53495557813757699686400"),
            cumulative_volume: big("3000000000"),
            cumulative_input_volume: big("1016949152542372881"),
        }];

        let (sell_limit, buy_limit) = state
            .get_limits(state.base_token.address.clone(), state.quote_token.address.clone())
            .unwrap();

        // Output limit follows the aggregate inventory, not the deeper book.
        assert_eq!(buy_limit, BigUint::from(1_000_000_000u64));
        // Input the walk takes for 1000 USDC of the 3000 USDC bin: 1.0169 WETH × 1000 / 3000.
        assert_eq!(sell_limit, BigUint::from(338_983_050_847_457_627u128));
    }

    #[test]
    fn get_amount_out_walks_bid_depth() {
        let mut state = state();
        state.bid_ask.depth.bids = vec![MetricDepthBin {
            bin_idx: 0,
            // 2900 * 2^64
            price: big("53495557813757699686400"),
            cumulative_volume: big("3000000000"),
            // Full-bin input at avg price 2950 (3000 USDC / 2950) ≈ 1.0169 WETH.
            cumulative_input_volume: big("1016949152542372881"),
        }];

        let result = state
            .get_amount_out(
                BigUint::from(1_000_000_000_000_000_000u128),
                &state.base_token,
                &state.quote_token,
            )
            .unwrap();

        // Pro-rata at the bin's own average price (3000 USDC over 1.016949... WETH = 2950):
        // 1 WETH buys exactly 2950 USDC.
        assert_eq!(result.amount, BigUint::from(2_950_000_000u64));
    }

    #[test]
    fn get_amount_out_walks_ask_depth() {
        let mut state = state();
        state.bid_ask.depth.asks = vec![MetricDepthBin {
            bin_idx: 0,
            // 3100 * 2^64
            price: big("57184906628499610009600"),
            cumulative_volume: big("1000000000000000000"),
            // Full-bin input at avg price 3055 (1 WETH * 3055) = 3055 USDC.
            cumulative_input_volume: big("3055000000"),
        }];

        let result = state
            .get_amount_out(BigUint::from(3_000_000_000u64), &state.quote_token, &state.base_token)
            .unwrap();

        assert!(result.amount < BigUint::from(1_000_000_000_000_000_000u128));
        assert!(result.amount > BigUint::from(980_000_000_000_000_000u128));
    }

    fn depth_bin(cumulative_volume: &str, cumulative_input_volume: &str) -> MetricDepthBin {
        MetricDepthBin {
            bin_idx: 0,
            // 2900 * 2^64. A bin's closing price is read only when the walk ends inside it, where
            // it decides how the walk prices the bin, and tests that end inside a bin built with
            // this helper rely on that: a bid bin is curved when its average is between 2900 and
            // 5800 and priced pro rata otherwise; an ask bin is curved when its average is between
            // 1450 and 2900 and priced pro rata otherwise.
            price: big("53495557813757699686400"),
            cumulative_volume: big(cumulative_volume),
            cumulative_input_volume: big(cumulative_input_volume),
        }
    }

    #[test]
    fn depth_output_for_input_partially_fills_bid_bin() {
        // Full-bin input at price 2950: 3000 USDC costs 3000/2950 ≈ 1.0169 WETH.
        let bins = vec![depth_bin("3000000000", "1016949152542372881")];

        let fill = depth_output_for_input(
            &bins,
            BookSide::Bids,
            (18, 6),
            &BigUint::from(1_000_000_000_000_000_000u128),
            &BigUint::from(3_000_000_000u64),
        )
        .unwrap();

        // Pro-rata within the bin: 1 WETH buys exactly 2950 USDC.
        assert_eq!(fill.output, BigUint::from(2_950_000_000u64));
        assert_eq!(
            fill.end,
            WalkEnd::InBin(NextBin {
                input: big("1016949152542372881"),
                output: big("3000000000")
            })
        );
    }

    #[test]
    fn depth_output_for_input_partially_fills_ask_bin() {
        // Full-bin input at price 3055: 1 WETH costs 3055 USDC.
        let bins = vec![depth_bin("1000000000000000000", "3055000000")];

        let fill = depth_output_for_input(
            &bins,
            BookSide::Asks,
            (18, 6),
            &BigUint::from(3_000_000_000u64),
            &BigUint::from(1_000_000_000_000_000_000u128),
        )
        .unwrap();

        // Pro-rata within the bin, rounded down: 1e18 * 3000 / 3055.
        let expected = BigUint::from(1_000_000_000_000_000_000u128) *
            BigUint::from(3_000_000_000u64) /
            BigUint::from(3_055_000_000u64);
        assert_eq!(fill.output, expected);
        assert_eq!(
            fill.end,
            WalkEnd::InBin(NextBin {
                input: big("3055000000"),
                output: big("1000000000000000000")
            })
        );
    }

    #[test]
    fn depth_output_for_input_exhausts_available_depth() {
        let bins = vec![depth_bin("3000000000", "1016949152542372881")];

        let fill = depth_output_for_input(
            &bins,
            BookSide::Bids,
            (18, 6),
            &BigUint::from(2_000_000_000_000_000_000u128),
            &BigUint::from(3_000_000_000u64),
        )
        .unwrap();

        assert_eq!(fill.output, BigUint::from(3_000_000_000u64));
        assert_eq!(fill.end, WalkEnd::Exhausted);
    }

    #[test]
    fn depth_output_for_input_that_ends_with_the_depth_has_no_next_bin() {
        let bins = vec![depth_bin("3000000000", "1016949152542372881")];

        let fill = depth_output_for_input(
            &bins,
            BookSide::Bids,
            (18, 6),
            &big("1016949152542372881"),
            &BigUint::from(3_000_000_000u64),
        )
        .unwrap();

        assert_eq!(fill.output, BigUint::from(3_000_000_000u64));
        assert_eq!(fill.end, WalkEnd::NoNextBin);
    }

    #[test]
    fn depth_output_for_input_with_no_output_cap_is_exhausted_unless_given_no_input() {
        let bins = vec![depth_bin("3000000000", "1016949152542372881")];
        let walk = |amount_in: u64| {
            depth_output_for_input(
                &bins,
                BookSide::Bids,
                (18, 6),
                &BigUint::from(amount_in),
                &BigUint::ZERO,
            )
            .unwrap()
        };

        assert_eq!(walk(1).end, WalkEnd::Exhausted);
        assert_eq!(walk(0).end, WalkEnd::NoNextBin);
    }

    #[test]
    fn depth_output_for_input_walks_multiple_bins() {
        // Bin 1 sells 3000 USDC for 1 WETH; bin 2 sells another 3000 USDC for 1.1 WETH.
        let bins = vec![
            depth_bin("3000000000", "1000000000000000000"),
            depth_bin("6000000000", "2100000000000000000"),
        ];

        let fill = depth_output_for_input(
            &bins,
            BookSide::Bids,
            (18, 6),
            // 1.55 WETH: consumes bin 1 fully, then half of bin 2's 1.1 WETH.
            &BigUint::from(1_550_000_000_000_000_000u128),
            &BigUint::from(6_000_000_000u64),
        )
        .unwrap();

        // 3000 + 3000 * 0.55/1.1 = 4500 USDC.
        assert_eq!(fill.output, BigUint::from(4_500_000_000u64));
        assert_eq!(
            fill.end,
            WalkEnd::InBin(NextBin {
                input: big("1100000000000000000"),
                output: big("3000000000")
            })
        );
    }

    #[test]
    fn depth_output_for_input_caps_slice_to_aggregate_inventory() {
        let bins = vec![depth_bin("3000000000", "1000000000000000000")];

        // Aggregate inventory truncates the bin to 1500 USDC; the fillable slice costs a
        // pro-rata 0.5 WETH, so 1 WETH exhausts it.
        let fill = depth_output_for_input(
            &bins,
            BookSide::Bids,
            (18, 6),
            &BigUint::from(1_000_000_000_000_000_000u128),
            &BigUint::from(1_500_000_000u64),
        )
        .unwrap();

        assert_eq!(fill.output, BigUint::from(1_500_000_000u64));
        assert_eq!(fill.end, WalkEnd::Exhausted);
    }

    #[test]
    fn depth_output_for_input_rejects_inconsistent_bin() {
        // Volume without input would hand out output for free.
        let bins = vec![depth_bin("3000000000", "0")];

        let err = depth_output_for_input(
            &bins,
            BookSide::Bids,
            (18, 6),
            &BigUint::from(1_000_000_000_000_000_000u128),
            &BigUint::from(3_000_000_000u64),
        )
        .unwrap_err();

        assert!(matches!(err, SimulationError::RecoverableError(_)));
    }

    #[test]
    fn depth_output_for_input_rejects_non_monotonic_bins() {
        let bins = vec![
            depth_bin("3000000000", "1000000000000000000"),
            // Cumulative volume goes backwards.
            depth_bin("2000000000", "2000000000000000000"),
        ];

        let err = depth_output_for_input(
            &bins,
            BookSide::Bids,
            (18, 6),
            &BigUint::from(2_000_000_000_000_000_000u128),
            &BigUint::from(3_000_000_000u64),
        )
        .unwrap_err();

        assert!(matches!(err, SimulationError::RecoverableError(_)));
    }

    #[tokio::test]
    #[ignore = "hits Metric's public API; requires METRIC_API_KEY"]
    async fn live_metric_api_state_get_amount_out() {
        let Some(state) = live_base_weth_usdc_state().await else {
            return;
        };

        let amount_in = BigUint::from(1_000_000_000u64);
        let quote = state
            .get_amount_out(amount_in, &state.base_token, &state.quote_token)
            .unwrap();

        assert!(quote.amount > BigUint::from(0u8));
    }

    /// The pool a Metric swap settles against reverts on a zero input, so simulating one must
    /// not report a fill.
    #[test]
    fn rejects_a_zero_amount() {
        let state = state();

        let result = state.get_amount_out(BigUint::ZERO, &weth(), &usdc());

        assert!(matches!(result, Err(SimulationError::InvalidInput(_, None))), "{result:?}");
    }

    /// The WETH/USDC example of Metric's "Estimate a fill from depth" page: 5 WETH sold into two
    /// bid bins. The second bin is only partly filled, and the page's exact fill inside it gives
    /// 13535754492 raw USDC in total.
    #[test]
    fn get_amount_out_fills_the_bin_on_the_pool_curve() {
        let mut state = state();
        state.bid_ask.depth.bids = vec![
            MetricDepthBin {
                bin_idx: -1,
                price: big("49937913286041055521250"),
                cumulative_volume: big("7430706558"),
                cumulative_input_volume: big("2744786401520641763"),
            },
            MetricDepthBin {
                bin_idx: -2,
                price: big("49932918995283375647711"),
                cumulative_volume: big("21731301391"),
                cumulative_input_volume: big("8027598362225637937"),
            },
        ];

        let result = state
            .get_amount_out(big("5000000000000000000"), &state.base_token, &state.quote_token)
            .unwrap();

        assert_eq!(result.amount, big("13535754492"));
    }

    fn sell_weth(state: &MetricState, amount: u128) -> Result<GetAmountOutResult, SimulationError> {
        state.get_amount_out(BigUint::from(amount), &state.base_token, &state.quote_token)
    }

    fn buy_weth(state: &MetricState, amount: u128) -> Result<GetAmountOutResult, SimulationError> {
        state.get_amount_out(BigUint::from(amount), &state.quote_token, &state.base_token)
    }

    /// The partial fill a refused swap still reports.
    fn partial(result: Result<GetAmountOutResult, SimulationError>) -> GetAmountOutResult {
        match result {
            Err(SimulationError::InvalidInput(_, Some(partial))) => partial,
            other => panic!("expected a partial fill, got {other:?}"),
        }
    }

    fn metric_state(result: &GetAmountOutResult) -> &MetricState {
        result
            .new_state
            .as_any()
            .downcast_ref::<MetricState>()
            .unwrap()
    }

    /// Bin 1 buys 1 WETH for 3000 USDC, bin 2 another 1 WETH for 2000 USDC. Each bin closes at
    /// its own average price, so both are flat.
    fn two_bin_bid_state() -> MetricState {
        let mut state = state();
        state.bid_ask.depth.bids = vec![
            MetricDepthBin {
                price: big("55340232221128654848000"),
                ..depth_bin("3000000000", "1000000000000000000")
            },
            MetricDepthBin {
                // 2000 * 2^64
                price: big("36893488147419103232000"),
                ..depth_bin("5000000000", "2000000000000000000")
            },
        ];
        state
    }

    /// The first quotable Base WETH/USDC pool the live API serves with liquid quote tokens.
    async fn live_base_weth_usdc_state() -> Option<MetricState> {
        use crate::pamm::protocols::metric::models::PaginatedMetadataResponse;

        let api_key = std::env::var("METRIC_API_KEY").expect("METRIC_API_KEY not set");

        // Base: the only supported chain with pools published on the live API so far.
        let weth = base_weth();
        let usdc = base_usdc();
        let base_url = "https://api.metric.xyz";

        let http_client = reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(30))
            .build()
            .unwrap();
        let metadata: PaginatedMetadataResponse = http_client
            .get(format!("{base_url}/public/v1/evm/8453/metadata"))
            .header("accept", "application/json")
            .query(&[("count", "500")])
            .bearer_auth(&api_key)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();

        let mut selected = None;
        for pool in metadata
            .data
            .into_iter()
            .filter(|pool| pool.token0 == weth.address && pool.token1 == usdc.address)
        {
            let pool_address = alloy::primitives::Address::try_from(pool.pool_address.as_ref())
                .expect("Metric returned a pool address that is not 20 bytes");
            let checksummed = pool_address.to_checksum(None);
            let bid_ask: MetricBidAskResponse = http_client
                .get(format!("{base_url}/public/v1/evm/8453/{checksummed}/bid_ask"))
                .header("accept", "application/json")
                .bearer_auth(&api_key)
                .send()
                .await
                .unwrap()
                .json()
                .await
                .unwrap();
            let has_enough_quote_liquidity = bid_ask
                .total_token1_available()
                .map(|available| available > BigUint::from(10u8))
                .unwrap_or(false);
            if bid_ask.is_quotable() && has_enough_quote_liquidity {
                selected = Some((pool, bid_ask));
                break;
            }
        }

        let Some((metadata, bid_ask)) = selected else {
            eprintln!("Metric live API returned no liquid Base WETH/USDC pool; skipping");
            return None;
        };

        let state =
            MetricState { base_token: weth, quote_token: usdc, metadata, bid_ask, fill: None };
        assert!(state.bid_ask.is_quotable());
        Some(state)
    }

    /// A continuation that runs past the depth names the input of that swap, not the merged input.
    #[test]
    fn continuation_refusal_names_the_swaps_own_input() {
        let mut state = state();
        state.bid_ask.depth.bids = vec![depth_bin("3000000000", "1000000000000000000")];
        let first = sell_weth(&state, 500_000_000_000_000_000).unwrap();

        let Err(SimulationError::InvalidInput(message, _)) =
            sell_weth(metric_state(&first), 700_000_000_000_000_000)
        else {
            panic!("a continuation past the depth must be refused");
        };
        assert!(message.contains("Input 700000000000000000 cannot be fully filled"), "{message}");
    }

    #[test]
    fn fill_refuses_the_other_direction() {
        let state = two_bin_bid_state();

        let first = sell_weth(&state, 500_000_000_000_000_000).unwrap();
        let after = metric_state(&first);

        assert!(buy_weth(&state, 1_000_000_000).is_ok());
        let Err(SimulationError::InvalidInput(message, None)) = buy_weth(after, 1_000_000_000)
        else {
            panic!("the other direction is refused after a fill");
        };
        assert_eq!(message, OTHER_DIRECTION_AFTER_FILL);
        assert!(matches!(
            after.get_limits(usdc().address, weth().address),
            Err(SimulationError::InvalidInput(_, None))
        ));
    }

    #[test]
    fn fill_survives_serialization() {
        let first = sell_weth(&two_bin_bid_state(), 500_000_000_000_000_000).unwrap();
        let after = metric_state(&first);

        let json = serde_json::to_string(after).unwrap();
        let restored: MetricState = serde_json::from_str(&json).unwrap();

        assert!(ProtocolSim::eq(&restored, after));
        assert_eq!(
            restored
                .get_limits(weth().address, usdc().address)
                .unwrap(),
            after
                .get_limits(weth().address, usdc().address)
                .unwrap()
        );
        assert!(!ProtocolSim::eq(&restored, &two_bin_bid_state()));
    }

    #[test]
    fn fill_that_uses_up_the_depth_refuses_the_next_one() {
        let mut state = state();
        state.bid_ask.depth.bids = vec![depth_bin("3000000000", "1000000000000000000")];

        let first = sell_weth(&state, 1_000_000_000_000_000_000).unwrap();
        let next = partial(sell_weth(metric_state(&first), 100_000_000_000_000_000));

        assert_eq!(first.amount, BigUint::from(3_000_000_000u64));
        assert_eq!(next.amount, BigUint::ZERO);
        // The exhausted swap records more input than the side takes; both states are used up.
        for filled in [metric_state(&first), metric_state(&next)] {
            assert_eq!(
                filled
                    .get_limits(weth().address, usdc().address)
                    .unwrap(),
                (BigUint::ZERO, BigUint::ZERO)
            );
        }
    }

    /// Two ask-side swaps against one ask bin of 2 WETH for 6000 USDC: the merged buy of 3000 USDC
    /// buys 1 WETH, so the second swap pays the second half.
    #[test]
    fn ask_side_fills_in_sequence_sum_to_one_fill() {
        let mut state = state();
        state.bid_ask.depth.asks = vec![depth_bin("2000000000000000000", "6000000000")];

        let first = buy_weth(&state, 1_500_000_000).unwrap();
        let second = buy_weth(metric_state(&first), 1_500_000_000).unwrap();
        let whole = buy_weth(&state, 3_000_000_000).unwrap();

        assert_eq!(whole.amount, BigUint::from(1_000_000_000_000_000_000u128));
        assert_eq!(first.amount, BigUint::from(500_000_000_000_000_000u128));
        assert_eq!(&first.amount + &second.amount, whole.amount);
        assert_eq!(second.gas, BigUint::from(METRIC_SWAP_GAS));
    }

    #[test]
    fn bid_fills_in_sequence_sum_to_one_fill() {
        let mut state = state();
        // Bin 1 buys 1 WETH for 3000 USDC and closes at 3000, so it is flat; bin 2 buys another
        // 1.1 WETH for 3000 USDC and closes at its average, 3000 / 1.1.
        state.bid_ask.depth.bids = vec![
            MetricDepthBin {
                price: big("55340232221128654848000"),
                ..depth_bin("3000000000", "1000000000000000000")
            },
            MetricDepthBin {
                // 30000 * 2^64 / 11, rounded down
                price: big("50309302019207868043636"),
                ..depth_bin("6000000000", "2100000000000000000")
            },
        ];

        // The first fill stops inside bin 1, the second one inside bin 2.
        let first = sell_weth(&state, 500_000_000_000_000_000).unwrap();
        let second = sell_weth(metric_state(&first), 1_050_000_000_000_000_000).unwrap();
        let whole = sell_weth(&state, 1_550_000_000_000_000_000).unwrap();

        assert_eq!(first.amount, BigUint::from(1_500_000_000u64));
        assert_eq!(&first.amount + &second.amount, whole.amount);
        assert_eq!(first.gas, BigUint::from(METRIC_SWAP_GAS));
        assert_eq!(second.gas, BigUint::from(METRIC_SWAP_GAS));
    }

    /// On a flat bin a continuation is priced at the quoted price, and pays the merged flat quote
    /// less what the first swap paid.
    #[test]
    fn flat_continuation_is_priced_at_the_top_of_book() {
        let first = sell_weth(&state(), 5_000_000_000_000_000_000).unwrap();
        let after = metric_state(&first);

        let price = after
            .spot_price(&weth(), &usdc())
            .unwrap();
        assert!((price - 3000.0).abs() < 1e-9, "{price}");
        let next = after
            .get_amount_out(big("1000000000000000000"), &weth(), &usdc())
            .unwrap();
        assert_eq!(next.amount, BigUint::from(3_000_000_000u64));
    }

    #[test]
    fn flat_fill_counts_towards_the_inventory() {
        // One flat bin at 3000 USDC per WETH, with 30000 USDC of inventory.
        let state = state();

        let first = sell_weth(&state, 5_000_000_000_000_000_000).unwrap();
        let second = partial(sell_weth(metric_state(&first), 6_000_000_000_000_000_000));

        assert_eq!(first.amount, BigUint::from(15_000_000_000u64));
        assert_eq!(second.amount, BigUint::from(15_000_000_000u64));
        assert_eq!(
            sell_weth(&state, 6_000_000_000_000_000_000)
                .unwrap()
                .amount,
            BigUint::from(18_000_000_000u64)
        );
    }

    #[test]
    fn get_limits_is_the_flat_bin_when_inventory_covers_it() {
        let state = state();

        let (sell_limit, buy_limit) = state
            .get_limits(state.base_token.address.clone(), state.quote_token.address.clone())
            .unwrap();

        // The inventory (30000 USDC) covers the one flat bin, so the limit is that bin's total.
        assert_eq!(buy_limit, BigUint::from(30_000_000_000u64));
        assert_eq!(sell_limit, BigUint::from(10_000_000_000_000_000_000u128));
    }

    #[test]
    fn inventory_cap_inside_a_bin_binds_across_fills() {
        let mut state = state();
        state.bid_ask.depth.bids = vec![depth_bin("3000000000", "1000000000000000000")];
        state.bid_ask.total_token1_available = Some(big("2000000000"));

        let first = sell_weth(&state, 400_000_000_000_000_000).unwrap();
        let second = partial(sell_weth(metric_state(&first), 400_000_000_000_000_000));

        // The capped bin charges its input rounded up, so the first fill rounds a unit down and
        // the second one makes up for it.
        assert_eq!(first.amount, BigUint::from(1_199_999_999u64));
        assert_eq!(second.amount, BigUint::from(800_000_001u64));
    }

    #[test]
    fn limits_after_a_fill_are_what_is_left() {
        let state = two_bin_bid_state();

        let first = sell_weth(&state, 500_000_000_000_000_000).unwrap();

        assert_eq!(
            state
                .get_limits(weth().address, usdc().address)
                .unwrap(),
            (big("2000000000000000000"), big("5000000000"))
        );
        assert_eq!(
            metric_state(&first)
                .get_limits(weth().address, usdc().address)
                .unwrap(),
            (big("1500000000000000000"), big("3500000000"))
        );
    }

    /// Bids of 1 WETH for 3000 USDC and 1 WETH for 2000 USDC, with 4000 USDC of inventory, so the
    /// inventory cuts the book short. The limit's input must pay its output, and a swap after a
    /// partial fill must still see the input it has left.
    #[test]
    fn limits_agree_with_the_fills_on_a_truncated_book() {
        let mut state = two_bin_bid_state();
        state.bid_ask.total_token1_available = Some(big("4000000000"));
        let (sell_limit, buy_limit) = state
            .get_limits(state.base_token.address.clone(), state.quote_token.address.clone())
            .unwrap();
        assert_eq!(buy_limit, big("4000000000"));
        let whole = state
            .get_amount_out(sell_limit.clone(), &weth(), &usdc())
            .unwrap();
        assert_eq!(whole.amount, buy_limit);
        let past = state.get_amount_out(sell_limit + BigUint::from(1u8), &weth(), &usdc());
        assert_eq!(partial(past).amount, buy_limit);

        let filled = state
            .get_amount_out(big("1400000000000000000"), &weth(), &usdc())
            .unwrap();
        let (rest_sell, rest_buy) = filled
            .new_state
            .get_limits(weth().address, usdc().address)
            .unwrap();
        assert_eq!(rest_buy, big("200000000"));
        let rest = filled
            .new_state
            .get_amount_out(rest_sell, &weth(), &usdc())
            .unwrap();
        assert_eq!(rest.amount, rest_buy);
    }

    /// After a buy of WETH on the ask side, the filled direction's spot price, quoted in WETH per
    /// USDC, is the inverse of the bin's average price: 30100 USDC for 10 WETH, so 3010 USDC per
    /// WETH.
    #[test]
    fn spot_price_after_an_ask_side_fill_on_a_flat_bin_is_the_bins_price() {
        let bought = buy_weth(&state(), 3_010_000_000).unwrap();

        let spot = metric_state(&bought)
            .spot_price(&usdc(), &weth())
            .unwrap();

        assert!((spot - 1.0 / 3010.0).abs() < 1e-12, "{spot}");
    }

    /// The spot price after a fill is the average price of the bin the next unit comes from: the
    /// bin the fill stopped in, or the next bin when it stopped at a bin's end.
    #[test]
    fn spot_price_after_a_fill_is_the_next_bins_average() {
        let state = two_bin_bid_state();

        let inside_bin_1 = sell_weth(&state, 500_000_000_000_000_000).unwrap();
        let end_of_bin_1 = sell_weth(&state, 1_000_000_000_000_000_000).unwrap();
        let all = sell_weth(&state, 2_000_000_000_000_000_000).unwrap();
        let price = |result: &GetAmountOutResult| metric_state(result).spot_price(&weth(), &usdc());

        assert_eq!(price(&inside_bin_1).unwrap(), 3000.0);
        assert_eq!(price(&end_of_bin_1).unwrap(), 2000.0);
        let Err(SimulationError::InvalidInput(message, None)) =
            metric_state(&end_of_bin_1).spot_price(&usdc(), &weth())
        else {
            panic!("the other direction has no spot price after a fill");
        };
        assert_eq!(message, OTHER_DIRECTION_AFTER_FILL);
        // The fill took the whole depth, which is below the inventory.
        let Err(SimulationError::InvalidInput(message, None)) = price(&all) else {
            panic!("a used-up side has no spot price");
        };
        assert_eq!(message, USED_UP_BY_FILL);
    }

    /// A fill that stops at a bin's end skips the empty bins after it to the next bin with
    /// liquidity. With 1500 USDC of inventory, a fill one unit short of the cap leaves the next
    /// unit in the capped bin, and a fill that reaches the cap leaves the side used up.
    #[test]
    fn spot_price_after_a_fill_skips_empty_bins_and_ends_at_the_cap() {
        let mut state = two_bin_bid_state();
        let end_of_bin_1 = state.bid_ask.depth.bids[0].clone();
        state
            .bid_ask
            .depth
            .bids
            .insert(1, end_of_bin_1.clone());
        state
            .bid_ask
            .depth
            .bids
            .insert(1, end_of_bin_1);
        let mut capped = two_bin_bid_state();
        capped.bid_ask.total_token1_available = Some(big("1500000000"));

        let past_empty_bins = sell_weth(&state, 1_000_000_000_000_000_000).unwrap();
        let short_of_the_cap = sell_weth(&capped, 499_999_999_999_999_999).unwrap();
        let at_the_cap = sell_weth(&capped, 500_000_000_000_000_000).unwrap();
        let price = |result: &GetAmountOutResult| metric_state(result).spot_price(&weth(), &usdc());

        assert_eq!(price(&past_empty_bins).unwrap(), 2000.0);
        assert_eq!(price(&short_of_the_cap).unwrap(), 3000.0);
        let Err(SimulationError::InvalidInput(message, None)) = price(&at_the_cap) else {
            panic!("a side filled to the cap has no spot price");
        };
        assert_eq!(message, USED_UP_BY_FILL);
        assert_eq!(
            metric_state(&at_the_cap)
                .get_limits(weth().address, usdc().address)
                .unwrap(),
            (BigUint::ZERO, BigUint::ZERO)
        );
    }

    /// A fill on a side Metric no longer prices, as a hand-built state can carry, has no spot
    /// price.
    #[test]
    fn spot_price_after_a_fill_refuses_an_untradable_side() {
        let mut state = state_without_bid();
        state.fill = Some(MetricFill {
            direction: MetricDirection::ZeroForOne,
            amount_in: big("1000000000000000000"),
        });

        let Err(SimulationError::InvalidInput(message, None)) = state.spot_price(&weth(), &usdc())
        else {
            panic!("an untradable side has no spot price");
        };
        assert_eq!(message, NO_TRADABLE_SIDE);
    }

    /// The USDC per WETH a sale of 1e-4 WETH on `state` pays.
    fn next_sale_price(state: &MetricState) -> f64 {
        let sold = 100_000_000_000_000u128;
        let next = sell_weth(state, sold).unwrap();
        sim::to_human(&next.amount, 6) / sim::to_human(&BigUint::from(sold), 18)
    }

    /// The USDC per WETH a buy of 0.1 USDC on `state` pays.
    fn next_buy_price(state: &MetricState) -> f64 {
        let spent = 100_000u128;
        let next = buy_weth(state, spent).unwrap();
        sim::to_human(&BigUint::from(spent), 6) / sim::to_human(&next.amount, 18)
    }

    /// One bid bin buying 1 WETH for 2950 USDC and closing at 2900, so it is curved: `E / I` is
    /// 50 / 2900, and its price runs from 2950 / (1 - E / I) down to 2950 / (1 + E / I).
    fn curved_bid_state() -> MetricState {
        let mut state = state();
        state.bid_ask.depth.bids = vec![depth_bin("2950000000", "1000000000000000000")];
        state
    }

    /// One ask bin selling 1 WETH for 3000 USDC and closing at 3100, so it is curved: its price
    /// runs from 2900 to 3100 USDC per WETH, and `E / I` is 100 / 3000.
    fn curved_ask_state() -> MetricState {
        let mut state = state();
        state.bid_ask.depth.asks = vec![MetricDepthBin {
            // 3100 * 2^64
            price: big("57184906628499610009600"),
            ..depth_bin("1000000000000000000", "3000000000")
        }];
        state
    }

    /// Inside a curved bid bin the spot price after a fill is the bin's average, and the next sale
    /// pays a price on the bin's line, within `E / (I - E)` of that average.
    #[rstest::rstest]
    #[case::dust(1_000_000_000_000)]
    #[case::mid_bin(500_000_000_000_000_000)]
    #[case::past_the_curve(990_000_000_000_000_000)]
    fn spot_price_inside_a_curved_bid_bin_is_its_average(#[case] sold: u128) {
        let filled = sell_weth(&curved_bid_state(), sold).unwrap();
        let after = metric_state(&filled);

        let spot = after
            .spot_price(&weth(), &usdc())
            .unwrap();

        assert!((spot - 2950.0).abs() < 1e-9, "spot {spot}");
        let next = next_sale_price(after);
        assert!((next - spot).abs() / spot <= 50.0 / 2850.0, "next {next}");
    }

    /// Inside a curved ask bin the spot price after a fill is the bin's average, 3000 USDC per
    /// WETH, and the next buy pays a price on the bin's line, within `E / I` of that average.
    #[rstest::rstest]
    #[case::dust(1_000_000)]
    #[case::mid_bin(1_500_000_000)]
    fn spot_price_inside_a_curved_ask_bin_is_its_average(#[case] spent: u128) {
        let bought = buy_weth(&curved_ask_state(), spent).unwrap();
        let after = metric_state(&bought);

        let spot = 1.0 /
            after
                .spot_price(&usdc(), &weth())
                .unwrap();

        assert!((spot - 3000.0).abs() < 1e-6, "spot {spot}");
        let next = next_buy_price(after);
        assert!((next - spot).abs() / spot <= 100.0 / 3000.0, "next {next}");
    }

    /// Where the inventory cuts a bin short the walk charges it pro rata, so the next unit pays the
    /// bin's average, which is the spot price.
    #[test]
    fn spot_price_inside_a_bin_the_inventory_cuts_is_what_the_next_unit_pays() {
        let mut bid = curved_bid_state();
        bid.bid_ask.total_token1_available = Some(big("1500000000"));
        let mut ask = curved_ask_state();
        ask.bid_ask.total_token0_available = Some(big("500000000000000000"));

        let sold = sell_weth(&bid, 100_000_000_000_000_000).unwrap();
        let bought = buy_weth(&ask, 300_000_000).unwrap();
        let sale_spot = metric_state(&sold)
            .spot_price(&weth(), &usdc())
            .unwrap();
        let buy_spot = 1.0 /
            metric_state(&bought)
                .spot_price(&usdc(), &weth())
                .unwrap();

        assert!((sale_spot - 2950.0).abs() < 1e-9, "spot {sale_spot}");
        assert!((next_sale_price(metric_state(&sold)) / sale_spot - 1.0).abs() < 1e-5);
        assert!((buy_spot - 3000.0).abs() < 1e-6, "spot {buy_spot}");
        assert!((next_buy_price(metric_state(&bought)) / buy_spot - 1.0).abs() < 1e-5);
    }

    /// A bid bin of 1 WETH for 3000 USDC closing at 1800 is far steeper than Metric's bins: its
    /// price would run from 9000 down to 1800, and the walk pays less for 0.3 WETH than for 0.25.
    /// This pins the model's known under-quote there, not the pool's price: a swap into the dip
    /// pays 0 where the pool pays more, and the next swap pays the rest of the walk from the dip
    /// (see #1969).
    #[test]
    fn continuation_the_depth_pays_less_for_pays_nothing() {
        let mut state = state();
        state.bid_ask.depth.bids = vec![MetricDepthBin {
            // 1800 * 2^64
            price: big("33204139332677192908800"),
            ..depth_bin("3000000000", "1000000000000000000")
        }];

        let first = sell_weth(&state, 250_000_000_000_000_000).unwrap();
        let second = sell_weth(metric_state(&first), 50_000_000_000_000_000).unwrap();
        let third = sell_weth(metric_state(&second), 600_000_000_000_000_000).unwrap();
        let merged = sell_weth(&state, 900_000_000_000_000_000).unwrap();
        let merged_in_the_dip = sell_weth(&state, 300_000_000_000_000_000).unwrap();

        assert!(merged_in_the_dip.amount < first.amount);
        assert_eq!(second.amount, BigUint::ZERO);
        assert_eq!(&third.amount + &merged_in_the_dip.amount, merged.amount);
    }

    /// After a fill inside a curved ask bin, the input the limits leave buys exactly the output
    /// they leave, and one more unit is past the depth.
    #[test]
    fn limits_after_a_fill_inside_a_curved_ask_bin_are_what_is_left() {
        let first = buy_weth(&curved_ask_state(), 1_500_000_000).unwrap();
        let after = metric_state(&first);

        let (rest_sell, rest_buy) = after
            .get_limits(usdc().address, weth().address)
            .unwrap();

        assert_eq!(rest_sell, big("1500000000"));
        assert_eq!(&first.amount + &rest_buy, big("1000000000000000000"));
        assert_eq!(
            buy_weth(after, 1_500_000_000)
                .unwrap()
                .amount,
            rest_buy
        );
        assert_eq!(partial(buy_weth(after, 1_500_000_001)).amount, rest_buy);
    }

    /// Without a fill the state carries no `fill` key, and a state without one restores unfilled.
    #[test]
    fn unfilled_state_serializes_without_a_fill_key() {
        let json = serde_json::to_string(&state()).unwrap();
        assert!(!json.contains("\"fill\""), "{json}");

        let restored: MetricState = serde_json::from_str(&json).unwrap();
        assert!(restored.fill.is_none());
    }

    /// Two swaps of one live snapshot, sold one after the other, pay what one swap of their total
    /// pays, and each costs the gas of one swap.
    #[tokio::test]
    #[ignore = "hits Metric's public API; requires METRIC_API_KEY"]
    async fn live_metric_api_continuation_sums_to_one_swap() {
        let Some(state) = live_base_weth_usdc_state().await else {
            return;
        };

        let half = BigUint::from(500_000_000_000_000u64);
        let whole = &half + &half;
        let first = state
            .get_amount_out(half.clone(), &state.base_token, &state.quote_token)
            .unwrap();
        let after_first = first
            .new_state
            .as_any()
            .downcast_ref::<MetricState>()
            .unwrap();
        let second = after_first
            .get_amount_out(half, &state.base_token, &state.quote_token)
            .unwrap();
        let one = state
            .get_amount_out(whole, &state.base_token, &state.quote_token)
            .unwrap();

        assert_eq!(&first.amount + &second.amount, one.amount);
        assert_eq!(second.gas, BigUint::from(METRIC_SWAP_GAS));
    }
}
