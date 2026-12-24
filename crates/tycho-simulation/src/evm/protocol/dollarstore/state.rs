//! Native state of a DollarStore pair, reproducing `getSwapQuote` and `swapExactInput`
//! (`SwapRouteLib.quote`, `fillableUnits` and `fillDirected`) from indexed storage.
//!
//! Amounts inside the store are normalized 6-decimal units: a token amount divided by the token's
//! scaling factor, rounded down. One unit in pays one unit out, with no fee.
use std::{any::Any, collections::BTreeMap};

use alloy::primitives::U256;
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

use crate::evm::{
    protocol::u256_num::{biguint_to_uint, u256_to_biguint},
    query_pool_swap::flat_price_target_swap,
};

/// Gas of the executor's `swap` inside a routed swap that settles no queued position, on the
/// dearest route kind, with the input transferred in or as a first hop funded from the router's
/// vault, as `RoutedSwapMeter` in `tycho-execution/contracts/test/protocols/DollarStore.t.sol`
/// measures it. Cheaper routes are charged the same. `testGasOfSettledPositions` there checks the
/// figure in `test/assets/dollarstore_gas.json` against every case (run it with `-vv` for the
/// measurements), and `test_gas_constants_match_the_gas_file` checks that this constant equals
/// that file.
pub(super) const SWAP_GAS: u64 = 145_000;
/// Gas each queued position a swap settles adds above `SWAP_GAS`: the token transfer to its owner
/// and the queue writes. It is `settle_gas` in the same file, and the same test checks it against
/// the dearest position it settles; its lines and paths are listed there.
pub(super) const SETTLE_GAS: u64 = 85_000;
/// `SwapRouteLib.MAX_INLINE_SETTLE`: same-direction positions settled before a swap reaches
/// reserves.
const MAX_INLINE_SETTLE: usize = 8;
/// `PegLib.ONE` and `PegLib.PRICE_DECIMALS`.
const PRICE_DECIMALS: u8 = 18;
const BPS_DENOMINATOR: u64 = 10_000;
/// `RegistryStorage.PoolStatus.WindingDown`.
const STATUS_WINDING_DOWN: u8 = 1;

/// The latest round of an asset's price feed, as `latestRoundData()` and `decimals()` return it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct FeedRound {
    pub(super) round_id: U256,
    /// The answer as a raw two's-complement `int256` word.
    pub(super) answer: U256,
    pub(super) updated_at: U256,
    pub(super) answered_in_round: U256,
    pub(super) decimals: U256,
}

/// One token of the pair, from its `assetConfig`, its reserve in its own pool and its feed.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Asset {
    pub(super) address: Bytes,
    pub(super) pool_id: u16,
    pub(super) scaling: U256,
    pub(super) listed: bool,
    pub(super) deposit_paused: bool,
    /// `reserves[pool_id][address]`, in units.
    pub(super) reserve: U256,
    /// `None` when the asset has no feed, or its round is not indexed yet.
    pub(super) feed: Option<FeedRound>,
}

/// The spoke pool of a hub-spoke pair.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Spoke {
    pub(super) paused: bool,
    pub(super) status: u8,
    pub(super) dlrs_reserve: U256,
    pub(super) min_dlrs_reserve: U256,
}

/// A directed queue of the pair.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Queue {
    pub(super) head: u64,
    pub(super) count: U256,
    pub(super) depth: U256,
}

/// A queued position: its remaining escrow in units and the next position of its queue.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Position {
    pub(super) amount: U256,
    pub(super) next: u64,
}

/// State of one DollarStore pair: its two tokens in address order, and the queue offering each
/// for the other.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "the store's pause, the hub's pause and the upgrade guard are separate switches the simulation checks, and Tycho's `paused` is a fourth attribute the package derives from them and the listing and spoke state"
)]
pub struct DollarStoreState {
    pub(super) tokens: [Asset; 2],
    /// The store's global pause.
    pub(super) store_paused: bool,
    /// Tycho's `paused` attribute: the package marks a pair that cannot trade at all (the store
    /// paused, the implementation not reviewed, or the store's listing, pool and deposit state
    /// refusing both directions).
    pub(super) paused: bool,
    pub(super) hub_paused: bool,
    pub(super) spoke: Option<Spoke>,
    pub(super) peg_tolerance: U256,
    pub(super) max_staleness: U256,
    /// False after an upgrade to an implementation the native math was not checked against.
    pub(super) impl_reviewed: bool,
    pub(super) queues: [Queue; 2],
    pub(super) positions: BTreeMap<u64, Position>,
    /// Timestamp of the block quotes execute in, for the feed staleness check.
    pub(super) timestamp: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RouteKind {
    HubToHub,
    HubToSpoke,
    SpokeToHub,
}

/// A direction of the pair: offer index, want index and route kind.
#[derive(Clone, Copy, Debug)]
struct Route {
    offer: usize,
    want: usize,
    kind: RouteKind,
}

fn refused(reason: &str) -> SimulationError {
    SimulationError::RecoverableError(format!("DollarStore refuses the swap: {reason}"))
}

/// An amount past 256 bits, which no real token supply reaches: the indexed state is broken. It
/// names the amount, which the shared `safe_math::safe_*_u256` helpers' messages do not.
fn overflow(what: &str) -> SimulationError {
    SimulationError::FatalError(format!("DollarStore {what} overflows"))
}

impl DollarStoreState {
    fn index_of(&self, token: &Bytes) -> Option<usize> {
        self.tokens
            .iter()
            .position(|t| t.address == *token)
    }

    fn direction(&self, sell: &Bytes, buy: &Bytes) -> Result<(usize, usize), SimulationError> {
        match (self.index_of(sell), self.index_of(buy)) {
            (Some(offer), Some(want)) if offer != want => Ok((offer, want)),
            _ => Err(SimulationError::InvalidInput(
                format!("invalid token pair: {sell}, {buy}"),
                None,
            )),
        }
    }

    /// `classifyRoute` and `canInflow(offer)`, behind the store's global pause and the upgrade
    /// guard. A refusal is a `RecoverableError` naming it, and every method refuses the same
    /// directions; a state the store cannot hold is a `FatalError`.
    fn route(&self, offer: usize, want: usize) -> Result<Route, SimulationError> {
        if !self.impl_reviewed {
            return Err(refused("the implementation changed and is not reviewed"));
        }
        if self.store_paused {
            return Err(refused("the store is paused"));
        }
        let (o, w) = (&self.tokens[offer], &self.tokens[want]);
        if !o.listed || !w.listed {
            return Err(refused("an asset is not listed"));
        }
        // The store sets a listed asset's scaling factor when it lists it, so zero means the
        // indexed state is broken, not that the store refuses; it would also divide by zero.
        if let Some(asset) = [o, w]
            .into_iter()
            .find(|asset| asset.scaling.is_zero())
        {
            return Err(SimulationError::FatalError(format!(
                "DollarStore lists {} with no scaling factor",
                asset.address
            )));
        }
        let kind = match (o.pool_id, w.pool_id) {
            (0, 0) => RouteKind::HubToHub,
            (0, _) => RouteKind::HubToSpoke,
            (_, 0) => RouteKind::SpokeToHub,
            _ => return Err(refused("spoke to spoke routes nowhere")),
        };
        if kind != RouteKind::HubToHub {
            let spoke = self
                .spoke
                .as_ref()
                .ok_or_else(|| refused("the spoke pool is not indexed"))?;
            if spoke.paused {
                return Err(refused("the spoke pool is paused"));
            }
            if kind == RouteKind::SpokeToHub && spoke.status == STATUS_WINDING_DOWN {
                return Err(refused("the spoke is winding down"));
            }
        }
        self.can_inflow(o)?;
        // Every condition the package marks `paused` for is refused above with its own reason,
        // so this only refuses a pair marked paused for a reason the state does not hold.
        if self.paused {
            return Err(refused("the pair is marked paused"));
        }
        Ok(Route { offer, want, kind })
    }

    /// The route of a direction the store trades, `None` for one it refuses. A broken state is
    /// still an error.
    fn route_unless_refused(
        &self,
        offer: usize,
        want: usize,
    ) -> Result<Option<Route>, SimulationError> {
        match self.route(offer, want) {
            Ok(route) => Ok(Some(route)),
            Err(SimulationError::RecoverableError(_)) => Ok(None),
            Err(broken) => Err(broken),
        }
    }

    /// `PegLib.canInflow` for the offered asset.
    fn can_inflow(&self, asset: &Asset) -> Result<(), SimulationError> {
        if asset.deposit_paused {
            return Err(refused("deposits of the offered asset are paused"));
        }
        // `route` already refuses a paused spoke, so only the hub arm can refuse here; the spoke
        // arm mirrors `PegLib.canInflow`, which checks the offered asset's pool whatever it is.
        let pool_paused = if asset.pool_id == 0 {
            self.hub_paused
        } else {
            self.spoke
                .as_ref()
                .is_none_or(|s| s.paused)
        };
        if pool_paused {
            return Err(refused("the offered asset's pool is paused"));
        }
        let feed = asset
            .feed
            .as_ref()
            .ok_or_else(|| refused("the offered asset has no price feed"))?;
        let uint80_max = (U256::from(1u8) << 80) - U256::from(1u8);
        if feed.round_id > uint80_max || feed.answered_in_round > uint80_max {
            return Err(refused("the feed round is out of range"));
        }
        // An int256 answer <= 0: zero, or the sign bit set.
        if feed.answer.is_zero() || feed.answer.bit(255) {
            return Err(refused("the feed answer is not positive"));
        }
        if feed.answered_in_round < feed.round_id {
            return Err(refused("the feed round is stale"));
        }
        let now = U256::from(self.timestamp);
        if feed.updated_at > now || now - feed.updated_at > self.max_staleness {
            return Err(refused("the feed answer is stale"));
        }
        if feed.decimals > U256::from(PRICE_DECIMALS) {
            return Err(refused("the feed has more than 18 decimals"));
        }
        let scale = U256::from(10u8).pow(U256::from(PRICE_DECIMALS) - feed.decimals);
        let one = U256::from(10u8).pow(U256::from(PRICE_DECIMALS));
        let band = one
            .checked_mul(self.peg_tolerance)
            .ok_or_else(|| refused("the peg tolerance overflows"))? /
            U256::from(BPS_DENOMINATOR);
        let lower = one
            .checked_sub(band)
            .ok_or_else(|| refused("the peg tolerance exceeds 100%"))?;
        // `lower` held, so `band` is at most `one` and this cannot overflow.
        let upper = one + band;
        // Compared as price <= upper / scale first, as on chain, so price * scale cannot overflow.
        if feed.answer > upper / scale || feed.answer * scale < lower {
            return Err(refused("the offered asset is off peg"));
        }
        Ok(())
    }

    /// `wantReserveAvailable`: the want asset's reserve, capped for spoke to hub by the spoke's
    /// DLRS reserve above its minimum.
    fn reserve_available(&self, route: &Route) -> U256 {
        let reserve = self.tokens[route.want].reserve;
        match route.kind {
            RouteKind::HubToHub | RouteKind::HubToSpoke => reserve,
            RouteKind::SpokeToHub => {
                let spoke = self
                    .spoke
                    .as_ref()
                    .expect("route() checked the spoke");
                reserve.min(
                    spoke
                        .dlrs_reserve
                        .saturating_sub(spoke.min_dlrs_reserve),
                )
            }
        }
    }

    fn position(&self, id: u64) -> Result<&Position, SimulationError> {
        self.positions.get(&id).ok_or_else(|| {
            SimulationError::FatalError(format!("DollarStore queue position {id} is not indexed"))
        })
    }

    /// `fillableUnits`: the units of up to `units` a swap fills now.
    fn fillable(&self, route: &Route, units: U256) -> Result<U256, SimulationError> {
        if units.is_zero() {
            return Ok(U256::ZERO);
        }
        // Queue `i` offers token `i`, so the opposite queue offers the wanted token and the
        // same-direction queue the offered one.
        let mut filled = self.queues[route.want].depth;
        if filled >= units {
            return Ok(units);
        }
        let mut available = self.reserve_available(route);
        let mut current = self.queues[route.offer].head;
        let mut n = 0;
        while current != 0 && n < MAX_INLINE_SETTLE {
            let position = self.position(current)?;
            // As `fillableUnits`. A position equal to what is left would quote the same with `>=`:
            // taking it leaves nothing to add.
            if position.amount > available {
                break;
            }
            available -= position.amount;
            current = position.next;
            n += 1;
        }
        if current == 0 {
            filled = filled
                .checked_add(available)
                .ok_or_else(|| overflow("queue depth plus reserve"))?;
        }
        Ok(filled.min(units))
    }

    /// The largest swap of a direction, in units.
    fn max_units(&self, route: &Route) -> Result<U256, SimulationError> {
        self.fillable(route, U256::MAX / self.tokens[route.offer].scaling)
    }

    /// Removes `fill` units from the head position of queue `q`, dropping it when emptied.
    fn take_from_head(&mut self, q: usize, fill: U256) -> Result<(), SimulationError> {
        let head = self.queues[q].head;
        let position = self.position(head)?.clone();
        let inconsistent = || {
            SimulationError::FatalError(format!(
                "DollarStore queue totals do not cover position {head}"
            ))
        };
        let queue = &mut self.queues[q];
        queue.depth = queue
            .depth
            .checked_sub(fill)
            .ok_or_else(inconsistent)?;
        if fill == position.amount {
            self.positions.remove(&head);
            queue.head = position.next;
            queue.count = queue
                .count
                .checked_sub(U256::from(1u8))
                .ok_or_else(inconsistent)?;
        } else {
            self.positions
                .get_mut(&head)
                .expect("checked above")
                .amount -= fill;
        }
        Ok(())
    }

    /// `applyReserveFill`. Both callers clamp `fill` to `reserve_available`, which is at most the
    /// want reserve and, spoke to hub, the spoke's DLRS reserve, so the subtractions cannot wrap;
    /// the additions fail on a state past 256 bits.
    fn apply_reserve_fill(&mut self, route: &Route, fill: U256) -> Result<(), SimulationError> {
        self.tokens[route.want].reserve -= fill;
        let offer = &mut self.tokens[route.offer].reserve;
        *offer = offer
            .checked_add(fill)
            .ok_or_else(|| overflow("reserve paid in"))?;
        if let Some(spoke) = &mut self.spoke {
            match route.kind {
                RouteKind::HubToHub => {}
                RouteKind::HubToSpoke => {
                    spoke.dlrs_reserve = spoke
                        .dlrs_reserve
                        .checked_add(fill)
                        .ok_or_else(|| overflow("spoke DLRS reserve"))?;
                }
                RouteKind::SpokeToHub => spoke.dlrs_reserve -= fill,
            }
        }
        Ok(())
    }

    /// `fillDirected` with every payout succeeding: the opposite queue, then up to eight
    /// same-direction positions from reserves, then reserves if that line is now empty. Returns the
    /// units filled and the number of queued positions paid out, in full or in part.
    fn fill(&mut self, route: &Route, units: U256) -> Result<(U256, u64), SimulationError> {
        let (same, opposite) = (route.offer, route.want);
        let mut remaining = units;
        let mut settled = 0;
        while self.queues[opposite].head != 0 && !remaining.is_zero() {
            let amount = self
                .position(self.queues[opposite].head)?
                .amount;
            let fill = amount.min(remaining);
            self.take_from_head(opposite, fill)?;
            remaining -= fill;
            settled += 1;
        }
        if !remaining.is_zero() {
            for _ in 0..MAX_INLINE_SETTLE {
                if self.queues[same].head == 0 {
                    break;
                }
                let available = self.reserve_available(route);
                if available.is_zero() {
                    break;
                }
                let amount = self
                    .position(self.queues[same].head)?
                    .amount;
                let fill = amount.min(available);
                self.apply_reserve_fill(route, fill)?;
                self.take_from_head(same, fill)?;
                settled += 1;
            }
            if self.queues[same].count.is_zero() {
                let fill = self
                    .reserve_available(route)
                    .min(remaining);
                self.apply_reserve_fill(route, fill)?;
                remaining -= fill;
            }
        }
        Ok((units - remaining, settled))
    }

    /// The raw amount of `units` units of token `token_index`.
    fn raw_amount(&self, token_index: usize, units: U256) -> Result<U256, SimulationError> {
        units
            .checked_mul(self.tokens[token_index].scaling)
            .ok_or_else(|| overflow("raw amount"))
    }

    /// The swap of `units` along `route`, which the caller has checked the store fills.
    fn swap(&self, route: &Route, units: U256) -> Result<GetAmountOutResult, SimulationError> {
        let mut new_state = self.clone();
        let (filled, settled) = new_state.fill(route, units)?;
        if filled != units {
            return Err(SimulationError::FatalError(format!(
                "DollarStore fill of {filled} units does not match its quote of {units}"
            )));
        }
        Ok(GetAmountOutResult {
            amount: u256_to_biguint(self.raw_amount(route.want, units)?),
            gas: BigUint::from(SWAP_GAS + SETTLE_GAS * settled),
            new_state: Box::new(new_state),
        })
    }

    /// Whether each direction can trade now, for `apply_block`.
    fn tradable(&self) -> [bool; 2] {
        [self.route(0, 1).is_ok(), self.route(1, 0).is_ok()]
    }
}

#[typetag::serde]
impl ProtocolSim for DollarStoreState {
    fn fee(&self) -> f64 {
        0.0
    }

    /// The price of `base` paid in `quote`, so of the trade `quote` -> `base`. One normalized unit
    /// buys one unit, so in whole tokens the price is 1. A refused direction has no price and gives
    /// the refusal `get_amount_out` gives.
    fn spot_price(&self, base: &Token, quote: &Token) -> Result<f64, SimulationError> {
        let (offer, want) = self.direction(&quote.address, &base.address)?;
        self.route(offer, want)?;
        Ok(1.0)
    }

    fn get_amount_out(
        &self,
        amount_in: BigUint,
        token_in: &Token,
        token_out: &Token,
    ) -> Result<GetAmountOutResult, SimulationError> {
        let (offer, want) = self.direction(&token_in.address, &token_out.address)?;
        let route = self.route(offer, want)?;
        let amount_in: U256 = biguint_to_uint(&amount_in)?;
        let units = amount_in / self.tokens[offer].scaling;
        if units.is_zero() {
            return Err(SimulationError::InvalidInput(
                format!("amount in {amount_in} is below one unit"),
                None,
            ));
        }
        let fillable = self.fillable(&route, units)?;
        if fillable < units {
            return Err(SimulationError::InvalidInput(
                format!(
                    "amount in {amount_in} exceeds the limit of {} units",
                    self.max_units(&route)?
                ),
                None,
            ));
        }
        self.swap(&route, units)
    }

    /// `getSwapQuote(sell, buy, max)`: the most the store pays out now, and the largest input
    /// that pays it: the whole units, plus the sub-unit dust the store leaves with the caller.
    /// One more wei is one more unit, which the store cannot fill. Refused directions have zero
    /// limits; a broken state is an error.
    fn get_limits(
        &self,
        sell_token: Bytes,
        buy_token: Bytes,
    ) -> Result<(BigUint, BigUint), SimulationError> {
        let (offer, want) = self.direction(&sell_token, &buy_token)?;
        let Some(route) = self.route_unless_refused(offer, want)? else {
            return Ok((BigUint::ZERO, BigUint::ZERO));
        };
        let units = self.max_units(&route)?;
        if units.is_zero() {
            return Ok((BigUint::ZERO, BigUint::ZERO));
        }
        let dust = self.tokens[offer].scaling - U256::from(1u8);
        let max_in = self
            .raw_amount(offer, units)?
            .checked_add(dust)
            .ok_or_else(|| overflow("largest input"))?;
        Ok((u256_to_biguint(max_in), u256_to_biguint(self.raw_amount(want, units)?)))
    }

    fn delta_transition(
        &mut self,
        delta: ProtocolStateDelta,
        _tokens: &std::collections::HashMap<Bytes, Token>,
        _balances: &Balances,
    ) -> Result<(), TransitionError> {
        for (name, value) in &delta.updated_attributes {
            super::attributes::apply(self, name, Some(value))?;
        }
        for name in &delta.deleted_attributes {
            super::attributes::apply(self, name, None)?;
        }
        Ok(())
    }

    fn apply_block(&mut self, block: &BlockContext) -> bool {
        if block.timestamp() == self.timestamp {
            return false;
        }
        let before = self.tradable();
        self.timestamp = block.timestamp();
        before != self.tradable()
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

    /// The full fill that meets the constraint, or a zero-amount swap. The price is flat at 1 up to
    /// the limit, so no search is needed. A fill is in whole units, without the sub-unit dust
    /// `get_limits` adds to its input.
    ///
    /// - `TradeLimitPrice` gives the whole limit if a price of 1 meets the trade limit, compared
    ///   exactly in integers, and a zero-amount swap otherwise or for a refused direction. It
    ///   ignores `min_amount_in` and `max_amount_in`, as the generic search does, and `tolerance`,
    ///   since an exact comparison has nothing to loosen.
    /// - `PoolTargetPrice` gives a zero-amount swap if 1 is at most `tolerance` above the target (a
    ///   1e-12 band at tolerance 0). For a lower target it gives the whole limit, capped at
    ///   `max_amount_in`, or a zero-amount swap if that is below one unit or below `min_amount_in`.
    ///
    /// # Errors
    /// `InvalidInput` for a token pair the component does not swap, and `FatalError` for a broken
    /// indexed state. For `PoolTargetPrice`, also `InvalidInput` for a target above 1, a negative
    /// or non-finite `tolerance`, or `min_amount_in` above `max_amount_in`, and a
    /// `RecoverableError` for a refused direction.
    fn query_pool_swap(&self, params: &QueryPoolSwapParams) -> Result<PoolSwap, SimulationError> {
        let token_in = params.token_in();
        let token_out = params.token_out();
        let zero_swap =
            || PoolSwap::new(BigUint::from(0u8), BigUint::from(0u8), self.clone_box(), None);
        match params.swap_constraint() {
            SwapConstraint::TradeLimitPrice {
                limit,
                tolerance: _,
                min_amount_in: _,
                max_amount_in: _,
            } => {
                let (offer, want) = self.direction(&token_in.address, &token_out.address)?;
                let Some(route) = self.route_unless_refused(offer, want)? else {
                    return Ok(zero_swap());
                };
                let units = self.max_units(&route)?;
                let (offer_scaling, want_scaling) = (
                    u256_to_biguint(self.tokens[offer].scaling),
                    u256_to_biguint(self.tokens[want].scaling),
                );
                // `limit` is out per in in raw amounts; the trade's is want_scaling /
                // offer_scaling.
                if units.is_zero() ||
                    &limit.numerator * offer_scaling > &limit.denominator * want_scaling
                {
                    return Ok(zero_swap());
                }
                // Whole units only, so the trade is exactly at the flat price; `get_limits`'s
                // largest input adds dust the store leaves with the caller.
                let amount_in = u256_to_biguint(self.raw_amount(offer, units)?);
                let result = self.swap(&route, units)?;
                Ok(PoolSwap::new(amount_in, result.amount, result.new_state, None))
            }
            SwapConstraint::PoolTargetPrice { .. } => {
                let (offer, _) = self.direction(&token_in.address, &token_out.address)?;
                // Asked this way round, it gives the refusal of the trade `token_in` ->
                // `token_out`. The price is 1 either way round.
                let price = self.spot_price(token_out, token_in)?;
                let unit = u256_to_biguint(self.tokens[offer].scaling);
                flat_price_target_swap(self, params, price, &unit)
            }
        }
    }
}
