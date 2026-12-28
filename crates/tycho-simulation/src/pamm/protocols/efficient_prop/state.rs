use std::{any::Any, collections::HashMap, sync::Arc, time::Instant};

use alloy::{
    primitives::{Address, B256, U256},
    rpc::types::state::StateOverride,
};
use num_bigint::BigUint;
use serde::{Deserialize, Serialize};
use tycho_common::{
    dto::ProtocolStateDelta,
    models::token::Token,
    simulation::{
        errors::{SimulationError, TransitionError},
        protocol_sim::{
            Balances, GetAmountOutResult, PoolSwap, ProtocolSim, QueryPoolSwapParams,
            SwapConstraint,
        },
    },
    Bytes,
};

use crate::{
    book::{
        component::PairState,
        sim::{self, SwapDirection},
    },
    evm::protocol::u256_num::{biguint_to_uint, u256_to_biguint},
    pamm::protocols::efficient_prop::ladder::{FillPath, Ladder, Refusal},
};

/// What a swap sent direct is charged where the pool's direct lane pays it from its own tokens,
/// the same on every pool, chain, price source and side. Each figure is set under the least first
/// fill in a fresh block measured of its kind, so a slightly cheaper build of the front or the pool
/// needs no change here. The fills are measured through `PropAMMExecutor`, net of their refund.
/// This kind's least is 91,944, measured in December 2026 on a fork of Ethereum at block 26,685,400
/// with a test pool: a fill that takes all its pool holds of the output, on a listing that reads no
/// price and has no credit mode, on a pool with no safety hook. One that leaves some costs 4,800
/// more. The receiver already held some of the token: one that holds none pays 17,100 more. Measure
/// each figure again when the front's or the pool's code changes.
pub(super) const OWN_TOKENS_GAS: u64 = 91_000;

/// What a swap sent direct is charged where the front routes its fill through the pool's own swap
/// and the pool pays it from its own tokens, whatever its lenders: a routed size whose output is at
/// most what the pool holds of that token over the floor it keeps idle. Where the pool's operator
/// or guardian has shut its direct lane, the front routes those sizes too. The least is 212,249,
/// measured in December 2026 by simulation on BNB Chain's USDC/USDT pool, its direct lane shut and
/// its credit route opened for the run, with no cap on a swap and no proxy in front of USDC; as
/// that pool stands it is 218,938. On the same fork of Ethereum as [`OWN_TOKENS_GAS`]'s it is
/// 255,788, since wstETH's price feed costs more to read than a plain one, and a fill that takes
/// all the pool holds of the output costs 334,822. A pool with no price band, or with a price feed
/// cheaper to read than two plain ones, was not measured: such a fill can cost less there than it
/// is charged. Three kinds of fill cost far more than they are charged here. One within the pool's
/// price band (1 % on the pools measured) of all it holds reads its lender, though it borrows
/// nothing: 1,200,072 beside Venus. One a little past all it holds, which pays more than that while
/// its quote, drawn between two samples, does not, borrows: 1,765,284 to 2,219,235 at Venus. And a
/// pool that owes has its lender pay, whatever it holds, while it is paused or a safety hook of its
/// caps what it pays.
pub(super) const OWN_TOKENS_ROUTE_GAS: u64 = 210_000;

/// What a swap sent direct is charged where its fill takes the pool's credit route and the pool's
/// own tokens do not cover it, the same on every pool, chain, side and lender but a cToken market
/// ([`CTOKEN_ROUTE_GAS`]). The least is 422,673, measured on the same fork as [`OWN_TOKENS_GAS`]'s:
/// a fill that takes back all the pool's collateral at Morpho Blue, where it owes nothing any more.
/// A route there was measured up to about 213,000 above the figure. A route after its lender's
/// market was already touched in the same block can cost less, 392,805 measured at Morpho Blue and
/// 1,257,258 at Venus: no figure counts on it.
pub(super) const ROUTE_GAS: u64 = 420_000;

/// The same where the lender is a cToken market, such as Venus's. The least measured there is
/// 1,328,500, the same kind of fill on a fork of BNB Chain at block 140,838,285 with a test pool,
/// and the most 2,219,235. The figure is under every Venus fill measured, with room for a cheaper
/// build of the pool.
pub(super) const CTOKEN_ROUTE_GAS: u64 = 1_100_000;

/// What one swap's call adds to a transaction's gas limit, named by every book
/// (`gas_limit_addition`): the dearest call measured on any route, 2,305,335 before refunds for a
/// first borrow through Venus on BNB Chain, and half of it, rounded up to 50,000. The half covers
/// what each nested call holds back of the gas it is given, a pool's safety hooks, and the fallback
/// router's quotes.
pub(super) const GAS_LIMIT_ADDITION: u64 = 3_500_000;

/// What a swap of a component settling through Tycho's fallback router is charged, whichever its
/// listing: the least a transaction pays on either of the router's two branches, less what
/// tycho-execution's gas estimator adds for every `fallback:` component on the pool it falls back
/// on (40,000 for the router, [`FALLBACK_ROUTER_OVERHEAD_GAS`], and its quote of that pool,
/// [`FALLBACK_V2_QUOTE_GAS`] or [`FALLBACK_V3_QUOTE_GAS`]), so that the sum is never over what the
/// swap costs on either kind of pool measured.
///
/// Measured on 24 Nov with real transactions on a fork of Ethereum holding the earlier build,
/// which this integration no longer reads (see [`FALLBACK_MEASURED_ON`]),
/// through the `PropAMMFallbackExecutor` (`0x355d…84c9`) and the router (`0xA4bC…f633`) deployed
/// there, beside the same fill through `PropAMMExecutor`, and stated as that fill's charge plus
/// the difference between the two receipts:
/// - where the door quotes nothing (a block without the maker's update) the router swaps on the
///   solver's pool, and the transaction pays for the door's refused quote (about 40,000) and that
///   pool's swap: with a Uniswap V2 pair, 90,445 and 90,531 on wstETH/WETH and 99,354 and 102,984
///   on USDT/USDC; with a Uniswap V3 pool, 105,181 to 109,541 over the listings measured;
/// - where the door fills, the router first quotes the door and the pool, and the transaction pays
///   48,794 to 74,415 more than the direct fill (154,693 at the least).
///
/// Less the estimator's additions, the least is 90,445 - 48,000 = 42,445 on a V2 pair and
/// 105,181 - 70,000 = 35,181 on a V3 pool, so the charge is 35,181: 83,181 in all on a V2 pair
/// and 105,181 on a V3 pool. Which branch a swap takes is known only in the block it lands in,
/// and the pool is the solver's: a swap that fills at the door costs about 49,000 to 128,000 more
/// than it is charged, one that falls back to a dearer pool what that pool costs. The router's
/// other fallback protocols, and a door refusing sooner than for a missing update (a stopped
/// desk), were not measured.
pub(super) const FALLBACK_SWAP_GAS: u64 =
    105_181 - FALLBACK_ROUTER_OVERHEAD_GAS - FALLBACK_V3_QUOTE_GAS;

/// What tycho-execution's gas estimator adds for every `fallback:` component, the router's own
/// work: [`FALLBACK_SWAP_GAS`] and [`EfficientPropState::expected_gas`] are stated less it.
pub(super) const FALLBACK_ROUTER_OVERHEAD_GAS: u64 = 40_000;

/// What tycho-execution's gas estimator adds beside [`FALLBACK_ROUTER_OVERHEAD_GAS`] for the
/// router's quote of a Uniswap V2 pair to fall back on (`fallback_quote_gas`), the least of the
/// fallback protocols measured: [`EfficientPropState::expected_gas`] is stated less it.
pub(super) const FALLBACK_V2_QUOTE_GAS: u64 = 8_000;

/// The same for a Uniswap V3 pool on Ethereum, which the router quotes through its static quoter.
pub(super) const FALLBACK_V3_QUOTE_GAS: u64 = 30_000;

/// What a fill at the door spends more through the fallback router than sent direct, the least
/// measured (the most is 74,415): the router's quotes of the door and of the pool, and its own
/// work (see [`FALLBACK_SWAP_GAS`]).
pub(super) const FALLBACK_DOOR_FILL_EXTRA_GAS: u64 = 48_794;

/// The front implementations [`FALLBACK_SWAP_GAS`] and [`FALLBACK_DOOR_FILL_EXTRA_GAS`] were
/// measured on, through the fallback executor and router tycho-execution's config names now.
/// Empty: those figures are of the earlier build, through an executor and a router config has
/// replaced, and none was measured on the front this integration reads. A feed through the
/// fallback router builds only for a deployment that names its implementations, all of them listed
/// here, so add one with figures measured on that build through the configured executor and router,
/// not before.
pub(super) const FALLBACK_MEASURED_ON: &[Address] = &[];

/// Whether the fallback router's gas figures were measured on `implementation`
/// ([`FALLBACK_MEASURED_ON`]). The tests' fake front stands in for a measured one, so that the
/// tests of the path can run.
pub(super) fn fallback_measured_on(implementation: &Address) -> bool {
    FALLBACK_MEASURED_ON.contains(implementation) || is_the_fake_front(implementation)
}

#[cfg(test)]
fn is_the_fake_front(implementation: &Address) -> bool {
    *implementation == super::test_support::IMPLEMENTATION
}

#[cfg(not(test))]
fn is_the_fake_front(_implementation: &Address) -> bool {
    false
}

/// The moment a side stops quoting: on this process's monotonic clock, and the wall clock's Unix
/// milliseconds it was set from. Two deadlines are equal where they name the same millisecond:
/// the `Instant` is this process's own reading of it, which a state read back makes afresh.
#[derive(Clone, Copy, Debug)]
pub(super) struct Deadline {
    pub(super) at: Instant,
    pub(super) unix_ms: u64,
}

impl PartialEq for Deadline {
    fn eq(&self, other: &Self) -> bool {
        self.unix_ms == other.unix_ms
    }
}

impl Eq for Deadline {}

/// The furthest a [`Deadline`]'s instant stands from now.
const MAX_DEADLINE_AHEAD: std::time::Duration = std::time::Duration::from_secs(24 * 60 * 60);

impl Deadline {
    /// `unix_ms`, on the wall clock that reads `now_ms` now.
    pub(super) fn at_unix_ms(unix_ms: u64, now_ms: u64) -> Self {
        // A deadline further off than a day is held at a day: a side lives seconds, and a stamp
        // past the clock's range must not panic the sum. `unix_ms` stays exact.
        let wait = std::time::Duration::from_millis(unix_ms.saturating_sub(now_ms))
            .min(MAX_DEADLINE_AHEAD);
        let now = Instant::now();
        let at = now.checked_add(wait).unwrap_or(now);
        Self { at, unix_ms }
    }
}

/// A side's deadline on the wire: its Unix milliseconds, or null where it has none. The monotonic
/// `Instant` is rebuilt from the wall clock at the read, so it stays this process's own.
mod until_ms {
    use serde::{Deserialize, Deserializer, Serialize, Serializer};

    use super::Deadline;

    #[expect(clippy::ref_option, reason = "the shape serde's `with` takes")]
    pub(super) fn serialize<S: Serializer>(
        until: &Option<Deadline>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        until
            .map(|until| until.unix_ms)
            .serialize(serializer)
    }

    pub(super) fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Option<Deadline>, D::Error> {
        let now_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(u64::MAX, |elapsed| u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX));
        Ok(Option::<u64>::deserialize(deserializer)?
            .map(|unix_ms| Deadline::at_unix_ms(unix_ms, now_ms)))
    }
}

/// The block a book on a chain whose builders land makers' updates (Ethereum, BNB Chain) was priced
/// for, and the state override of every listing its poll took from the state maps, each pool's
/// doors asked under their own listings' part of it. A consumer that simulates a swap of the book
/// meets the context its quotes were read in by running it in this block's context (its number and
/// time, as a block override), on the state after the block before it, under this state override:
/// on the mined head alone, without them, the door refuses (`NoWord`) or fills at another block's
/// word.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PricedBlock {
    /// The block's number: the one after the node's latest at the read.
    pub number: u64,
    /// The block's time, Unix seconds, as the block override set it.
    pub timestamp: u64,
    /// The hash of the node's latest block at the read, the block the doors were asked after
    /// (the one before `number`), where the node named it; `None` where it did not.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub head_hash: Option<B256>,
    /// On BNB Chain, where the front's clock reads the millisecond precompile, the block
    /// override's `prevRandao`, which the node takes as the block's millisecond remainder (below
    /// 1000) and the precompile answers as its sub-second; `None` elsewhere.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prev_randao: Option<B256>,
    /// The state override of the builder's state map: per account its `stateDiff`, and a `balance`
    /// and `nonce` where the map named them. Each pool's doors were asked under its own listings'
    /// part of it.
    pub state_override: StateOverride,
}

/// One listing door as the door quoted it at one block: its pair, and each side's quotes at the
/// sizes sampled.
///
/// Quotes exactly what the door quoted at a sampled size and the chord between two neighbouring
/// sizes, rounded down; it refuses sizes below the smallest or above the largest the door quoted at
/// the read. A fill is the door's all or nothing, so the state after a swap quotes nothing: the
/// listing's next quote depends on how the fill moved the front, which was not
/// sampled. On a credit listing it quotes nothing between the largest size its pool's custody
/// fills and the smallest its credit route was sampled at. A fill is charged a fixed gas figure,
/// by the path it takes and what that path draws on.
///
/// A side may stop quoting at a wall-clock moment, and a state read back from its serialized form
/// refuses from that same moment: to replay a recording, set its `bid_until` and `ask_until` to
/// null.
#[derive(Clone, derive_more::Debug, PartialEq, Serialize, Deserialize)]
pub struct EfficientPropState {
    pub(super) base_token: Token,
    pub(super) quote_token: Token,
    /// The listing door a swap is sent to.
    pub(super) door: Bytes,
    /// Selling base for quote.
    #[debug("{{ most: {:?} }}", bid.last())]
    pub(super) bid: Ladder,
    /// Selling quote for base.
    #[debug("{{ most: {:?} }}", ask.last())]
    pub(super) ask: Ladder,
    /// Whether the state's component settles through Tycho's fallback router, and so every swap
    /// is charged [`FALLBACK_SWAP_GAS`]. Absent from the serialized state where it does not.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(super) through_fallback: bool,
    /// What a fill through the pool's credit route is charged where the pool's own tokens do not
    /// cover it, by the lenders it may draw on: [`ROUTE_GAS`] or [`CTOKEN_ROUTE_GAS`].
    pub(super) route_gas: u64,
    /// What the pool holds of the token the bid pays, over the floor it keeps idle: a fill through
    /// its credit route that pays no more is charged [`OWN_TOKENS_ROUTE_GAS`]. Absent from the
    /// serialized state where it is zero.
    #[serde(default, skip_serializing_if = "U256::is_zero")]
    pub(super) bid_held: U256,
    /// The same of the token the ask pays.
    #[serde(default, skip_serializing_if = "U256::is_zero")]
    pub(super) ask_held: U256,
    /// From when the bid refuses every quote: the last moment a route priced from it can be sent
    /// and still land while the price print it read lives, where that is sooner than the book's
    /// life. `None` where the side quotes for as long as the book is served. Serialized as its
    /// Unix milliseconds and read back against the wall clock, so a state read back refuses from
    /// the same moment, give or take how far the reader's wall clock is off the writer's.
    #[serde(with = "until_ms")]
    pub(super) bid_until: Option<Deadline>,
    /// The same for the ask.
    #[serde(with = "until_ms")]
    pub(super) ask_until: Option<Deadline>,
    /// On a chain whose builders land makers' updates, the block the state was priced for and its
    /// poll's state override there ([`PricedBlock`]), shared by every state of one read. Absent
    /// from the serialized state elsewhere.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[debug(skip)]
    pub(super) priced_block: Option<Arc<PricedBlock>>,
}

impl EfficientPropState {
    pub(super) fn new(
        base_token: Token,
        quote_token: Token,
        door: Bytes,
        bid: Ladder,
        ask: Ladder,
    ) -> Self {
        Self {
            base_token,
            quote_token,
            door,
            bid,
            ask,
            through_fallback: false,
            route_gas: ROUTE_GAS,
            bid_held: U256::ZERO,
            ask_held: U256::ZERO,
            bid_until: None,
            ask_until: None,
            priced_block: None,
        }
    }

    /// This state, priced for the block `priced_block` names under its overrides.
    pub(super) fn with_priced_block(mut self, priced_block: Option<Arc<PricedBlock>>) -> Self {
        self.priced_block = priced_block;
        self
    }

    /// The block the state was priced for and its poll's state override there, on a chain whose
    /// builders land makers' updates (Ethereum, BNB Chain); `None` on storage-lane chains (Base,
    /// Arbitrum, Robinhood), whose doors are read at the node's latest block as it stands.
    pub fn priced_block(&self) -> Option<&PricedBlock> {
        self.priced_block.as_deref()
    }

    /// This state, charged as a component settling through Tycho's fallback router where
    /// `through_fallback`.
    pub(super) fn with_fallback_router(mut self, through_fallback: bool) -> Self {
        self.through_fallback = through_fallback;
        self
    }

    /// This state, a fill through its pool's credit route charged `route_gas` where the pool's own
    /// tokens do not cover it.
    pub(super) fn with_route_gas(mut self, route_gas: u64) -> Self {
        self.route_gas = route_gas;
        self
    }

    /// This state, its pool holding `bid_held` of the token the bid pays and `ask_held` of the one
    /// the ask pays, over the floors it keeps idle.
    pub(super) fn with_held(mut self, bid_held: U256, ask_held: U256) -> Self {
        self.bid_held = bid_held;
        self.ask_held = ask_held;
        self
    }

    /// This state, its sides refusing every quote from `bid_until` and `ask_until`.
    pub(super) fn with_deadlines(
        mut self,
        bid_until: Option<Deadline>,
        ask_until: Option<Deadline>,
    ) -> Self {
        self.bid_until = bid_until;
        self.ask_until = ask_until;
        self
    }

    /// When the side a swap in `direction` fills stops quoting, if it does before the book's
    /// life ends.
    pub(super) fn side_until(&self, direction: SwapDirection) -> Option<Deadline> {
        match direction {
            SwapDirection::BaseToQuote => self.bid_until,
            SwapDirection::QuoteToBase => self.ask_until,
        }
    }

    /// Fails once the side a swap in `direction` fills has stopped quoting at `now`.
    fn ensure_quotable(
        &self,
        direction: SwapDirection,
        now: Instant,
    ) -> Result<(), SimulationError> {
        match self.side_until(direction) {
            Some(until) if now >= until.at => Err(SimulationError::RecoverableError(format!(
                "the listing may stop filling before a route priced now lands, its price print \
                 lapsing or its word or depth running out: the side stopped quoting at {} ms",
                until.unix_ms
            ))),
            _ => Ok(()),
        }
    }

    /// The side a swap in `direction` fills.
    pub(super) fn side(&self, direction: SwapDirection) -> &Ladder {
        match direction {
            SwapDirection::BaseToQuote => &self.bid,
            SwapDirection::QuoteToBase => &self.ask,
        }
    }

    /// What the listing pays out across both sides at the read, in quote token atoms: the bid's
    /// largest output, and the ask's largest input, which values the base it pays at its own
    /// price.
    pub(super) fn notional_in_quote(&self) -> BigUint {
        let bid = self
            .bid
            .last()
            .map_or(BigUint::ZERO, |(_, out)| u256_to_biguint(out));
        let ask = self
            .ask
            .last()
            .map_or(BigUint::ZERO, |(input, _)| u256_to_biguint(input));
        bid + ask
    }

    /// The gas charged for a swap in `direction` whose fill pays `output` by `path`: through the
    /// fallback router [`FALLBACK_SWAP_GAS`], else [`OWN_TOKENS_GAS`], and through the credit route
    /// [`OWN_TOKENS_ROUTE_GAS`] where the pool's own tokens cover it, else [`Self::route_gas`].
    fn gas(&self, direction: SwapDirection, output: U256, path: FillPath) -> BigUint {
        let held = match direction {
            SwapDirection::BaseToQuote => self.bid_held,
            SwapDirection::QuoteToBase => self.ask_held,
        };
        BigUint::from(match path {
            _ if self.through_fallback => FALLBACK_SWAP_GAS,
            FillPath::Custody => OWN_TOKENS_GAS,
            FillPath::Route if output <= held => OWN_TOKENS_ROUTE_GAS,
            FillPath::Route => self.route_gas,
            FillPath::StepGas(gas) => gas,
        })
    }

    /// Under the least a fill the pool pays from its own tokens costs its transaction, beside what
    /// tycho-execution's estimator adds, published with the book (`expected_gas`). Through the
    /// fallback router it is that fill at the door and the least of the router's additions, over
    /// the charge, which is the cheaper branch's. `None` on a listing with a credit mode, where
    /// `credit_mode`: its routed fills cost several times the others, whichever sizes the book
    /// serves, since the front sends any size through the route where another fill took the pool's
    /// balance first.
    pub(super) fn expected_gas(&self, credit_mode: bool) -> Option<u64> {
        let router = if self.through_fallback {
            FALLBACK_DOOR_FILL_EXTRA_GAS - FALLBACK_ROUTER_OVERHEAD_GAS - FALLBACK_V2_QUOTE_GAS
        } else {
            0
        };
        (!credit_mode).then_some(OWN_TOKENS_GAS + router)
    }

    /// The fill in `direction` handed back beside a refusal, `output` at the gas of its `path`:
    /// none where the ladder has nothing to hand back, an output of zero.
    fn handed_back(
        &self,
        direction: SwapDirection,
        output: U256,
        path: FillPath,
    ) -> Option<GetAmountOutResult> {
        (!output.is_zero()).then(|| {
            GetAmountOutResult::new(
                u256_to_biguint(output),
                self.gas(direction, output, path),
                Box::new(self.spent()),
            )
        })
    }

    /// The state after a fill: the same pair, quoting nothing.
    fn spent(&self) -> Self {
        // Field by field: a struct update of a clone would copy both ladders first.
        let empty = || Ladder::from_samples(&[], None);
        Self {
            base_token: self.base_token.clone(),
            quote_token: self.quote_token.clone(),
            door: self.door.clone(),
            bid: empty(),
            ask: empty(),
            through_fallback: self.through_fallback,
            route_gas: self.route_gas,
            bid_held: self.bid_held,
            ask_held: self.ask_held,
            bid_until: self.bid_until,
            ask_until: self.ask_until,
            priced_block: self.priced_block.clone(),
        }
    }
}

/// The largest input in `[lo, hi]` whose output under `quote` clears
/// `output * limit_den >= input * limit_num`, by monotone snap-down and tooth-peak bisection
/// against the sawtooth the integer floor makes of the output. What it returns always clears.
/// Where the limit is within rounding of the side's own price, it can fall short of the largest
/// that clears, or be `None` though one does.
fn largest_clearing(
    lo: &BigUint,
    hi: BigUint,
    (limit_num, limit_den): (&BigUint, &BigUint),
    mut quote: impl FnMut(&BigUint) -> Result<BigUint, SimulationError>,
) -> Result<Option<BigUint>, SimulationError> {
    let clears =
        |amount_in: &BigUint, amount_out: &BigUint| amount_out * limit_den >= amount_in * limit_num;
    let snap = |amount_out: &BigUint| (amount_out * limit_den) / limit_num;
    let one = BigUint::from(1u32);

    let hi_out = quote(&hi)?;
    if clears(&hi, &hi_out) {
        return Ok(Some(hi));
    }
    if lo == &hi {
        return Ok(None);
    }

    // Monotone snap-down: for any non-clearing `x` with output `y`, no `z` in
    // `(floor(y * D / N), x]` can clear because `y(z) <= y` implies `y(z) * D < z * N`. If the
    // snapped input clears, it is the proven maximum in `[lo, hi]`; two steps cover both sawtooth
    // chords (1 step) and flat-span endpoint jumps (2 steps).
    let mut upper = hi;
    let mut upper_out = hi_out;
    for _ in 0..2 {
        let snapped = snap(&upper_out);
        if &snapped < lo {
            return Ok(None);
        }
        if snapped >= upper {
            break;
        }
        let snapped_out = quote(&snapped)?;
        if clears(&snapped, &snapped_out) {
            return Ok(Some(snapped));
        }
        upper = snapped;
        upper_out = snapped_out;
    }
    if &upper == lo || &snap(&upper_out) < lo {
        return Ok(None);
    }

    let lo_out = quote(lo)?;
    let mut best = clears(lo, &lo_out).then(|| lo.clone());
    // A span's average price is highest at one of its ends. The upper one misses, so nothing
    // clears where the lower one pays as little or misses by more than its output's rounding.
    if best.is_none() && (lo_out == upper_out || (&lo_out + &one) * limit_den < lo * limit_num) {
        return Ok(None);
    }

    // Tooth-peak bisection decouples `best` from `[search_lo, search_hi]`: when `mid` falls in a
    // floor trough whose tooth peak `snap(y(mid))` clears, we record that peak and go on searching
    // above `mid`.
    let mut search_lo = lo.clone();
    let mut search_hi = upper;
    while &search_hi - &search_lo > one {
        let mid = (&search_lo + &search_hi) / 2u32;
        let mid_out = quote(&mid)?;
        if clears(&mid, &mid_out) {
            best = best.max(Some(mid.clone()));
            search_lo = mid;
            continue;
        }
        let snapped = snap(&mid_out);
        if &snapped < lo {
            if mid_out == lo_out && (&lo_out + &one) * limit_den >= &mid * limit_num {
                search_lo = mid;
            } else {
                search_hi = mid;
            }
            continue;
        }
        if snapped >= mid {
            search_hi = mid;
            continue;
        }
        let snapped_out = quote(&snapped)?;
        if clears(&snapped, &snapped_out) {
            best = best.max(Some(snapped));
            search_lo = mid;
        } else {
            search_hi = snapped.max(search_lo.clone());
        }
    }
    Ok(best)
}

impl PairState for EfficientPropState {
    fn base_token(&self) -> &Token {
        &self.base_token
    }

    fn quote_token(&self) -> &Token {
        &self.quote_token
    }

    fn directions(&self) -> Vec<(Bytes, Bytes)> {
        sim::directions(
            &self.base_token,
            &self.quote_token,
            !self.bid.is_empty(),
            !self.ask.is_empty(),
        )
    }
}

#[typetag::serde]
impl ProtocolSim for EfficientPropState {
    /// Zero: the listing's fees are inside the quotes the door returned.
    fn fee(&self) -> f64 {
        0.0
    }

    /// What buying `base` with `quote` costs at the smallest size the side selling `base` was
    /// quoted at, `quote` per `base` in human units.
    fn spot_price(&self, base: &Token, quote: &Token) -> Result<f64, SimulationError> {
        // Buying `base` is the swap of `quote` into it.
        let direction = SwapDirection::require(
            &self.base_token,
            &self.quote_token,
            &quote.address,
            &base.address,
        )?;
        self.ensure_quotable(direction, Instant::now())?;
        let (input, output) = self
            .side(direction)
            .first()
            .ok_or(Refusal::Empty)?;
        let paid = sim::to_human(&u256_to_biguint(input), quote.decimals);
        let bought = sim::to_human(&u256_to_biguint(output), base.decimals);
        let price = paid / bought;
        if !price.is_finite() || price <= 0.0 {
            return Err(SimulationError::InvalidInput(
                "spot price is not finite and positive".into(),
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
        sim::require_positive_amount(&amount_in)?;
        let direction = SwapDirection::require(
            &self.base_token,
            &self.quote_token,
            &token_in.address,
            &token_out.address,
        )?;
        self.ensure_quotable(direction, Instant::now())?;
        if amount_in.bits() > 256 {
            return Err(SimulationError::InvalidInput("amount exceeds uint256".into(), None));
        }
        let asked: U256 = biguint_to_uint(&amount_in)?;
        match self.side(direction).quote(asked) {
            Ok((output, path)) => Ok(GetAmountOutResult::new(
                u256_to_biguint(output),
                self.gas(direction, output, path),
                Box::new(self.spent()),
            )),
            // The side's limit, attached as the partial result a ladder hands back, at the gas of
            // that fill's path.
            Err(Refusal::AboveLargest { amount_in: most, amount_out, path }) => {
                Err(SimulationError::InvalidInput(
                    format!(
                        "Pool has not enough liquidity to support complete swap. Input amount: \
                         {amount_in}, consumed amount: {most}"
                    ),
                    self.handed_back(direction, amount_out, path),
                ))
            }
            // Between the largest custody size sampled and the least routed one nothing is quoted,
            // though the door fills there: the most of the amount a solver may send is a margin
            // under that custody size, attached as the partial result at the custody's gas. The
            // side's limit is in its route, so amounts between the two runs fail here though they
            // are under it.
            Err(Refusal::AcrossStep { custody_most, custody_out, route_least }) => {
                Err(SimulationError::InvalidInput(
                    format!(
                        "Pool is not quoted between its custody and its credit route, quoted from \
                         {route_least}. Input amount: {amount_in}, consumed amount: {custody_most}"
                    ),
                    self.handed_back(direction, custody_out, FillPath::Custody),
                ))
            }
            Err(Refusal::AcrossGasStep { prev_most, prev_out, prev_path, next_least }) => {
                Err(SimulationError::InvalidInput(
                    format!(
                        "Pool is not quoted across a credit step transition, quoted from \
                         {next_least}. Input amount: {amount_in}, consumed amount: {prev_most}"
                    ),
                    self.handed_back(direction, prev_out, prev_path),
                ))
            }
            Err(refusal) => Err(refusal.into()),
        }
    }

    /// The most a solver may size a swap to, and its output: a margin under the largest size the
    /// door quoted at the read ([`Ladder::limit`]). Zero both ways where it fills nothing.
    fn get_limits(
        &self,
        sell_token: Bytes,
        buy_token: Bytes,
    ) -> Result<(BigUint, BigUint), SimulationError> {
        let direction =
            SwapDirection::require(&self.base_token, &self.quote_token, &sell_token, &buy_token)?;
        self.ensure_quotable(direction, Instant::now())?;
        Ok(self
            .side(direction)
            .limit()
            .map_or((BigUint::ZERO, BigUint::ZERO), |(input, output, _)| {
                (u256_to_biguint(input), u256_to_biguint(output))
            }))
    }

    fn delta_transition(
        &mut self,
        _delta: ProtocolStateDelta,
        _tokens: &HashMap<Bytes, Token>,
        _balances: &Balances,
    ) -> Result<(), TransitionError> {
        Err(TransitionError::DecodeError(
            "Efficient PropAMM state is read whole every poll and does not take deltas".into(),
        ))
    }

    /// The largest trade the search finds that clears a trade-price limit within the amounts asked
    /// for. Every answer clears the limit. Where the limit is within rounding of the side's own
    /// price, the answer can fall short of the largest trade that clears, or be none though one
    /// does.
    fn query_pool_swap(&self, params: &QueryPoolSwapParams) -> Result<PoolSwap, SimulationError> {
        let token_in = params.token_in();
        let token_out = params.token_out();
        let direction = SwapDirection::require(
            &self.base_token,
            &self.quote_token,
            &token_in.address,
            &token_out.address,
        )?;
        self.ensure_quotable(direction, Instant::now())?;
        let (limit, tolerance, min_amount_in, max_amount_in) = match params.swap_constraint() {
            SwapConstraint::TradeLimitPrice { limit, tolerance, min_amount_in, max_amount_in } => {
                (limit, *tolerance, min_amount_in, max_amount_in)
            }
            // A fill spends both sides of the book, so there is no post-trade marginal pool price
            // to target.
            SwapConstraint::PoolTargetPrice { .. } => {
                return Err(SimulationError::InvalidInput(
                    "Efficient PropAMM supports trade-price limits, not pool-price targets".into(),
                    None,
                ));
            }
        };
        if limit.numerator == BigUint::ZERO || limit.denominator == BigUint::ZERO {
            return Err(SimulationError::InvalidInput(
                "trade limit price must have positive numerator and denominator".into(),
                None,
            ));
        }
        if !tolerance.is_finite() || tolerance < 0.0 {
            return Err(SimulationError::InvalidInput(
                "trade limit tolerance must be finite and non-negative".into(),
                None,
            ));
        }
        let side = self.side(direction);
        let (Some((first_in, _)), Some((most_in, ..))) = (side.first(), side.limit()) else {
            return Err(Refusal::Empty.into());
        };
        let first_in = u256_to_biguint(first_in);
        let most_in = u256_to_biguint(most_in);
        let min_bound = match min_amount_in {
            Some(min) if *min > first_in => min.clone(),
            Some(_) | None => first_in,
        };
        let max_bound = match max_amount_in {
            Some(max) if *max < most_in => max.clone(),
            Some(_) | None => most_in,
        };
        if min_bound > max_bound {
            return Err(SimulationError::InvalidInput(
                format!(
                    "no size the listing quotes is within the amounts asked for: at least \
                     {min_bound}, at most {max_bound}"
                ),
                None,
            ));
        }
        // From the largest sizes down, so that a trade found in one span is larger than any in the
        // spans below it, a side whose limit clears is found in one quote, and credit-route gaps
        // are never probed.
        for (span_lo, span_hi) in side.quotable_spans().into_iter().rev() {
            let span_lo = u256_to_biguint(span_lo);
            let span_hi = u256_to_biguint(span_hi);
            let lo = if span_lo < min_bound { min_bound.clone() } else { span_lo };
            let hi = if span_hi > max_bound { max_bound.clone() } else { span_hi };
            if lo > hi {
                continue;
            }
            let quote = |amount_in: &BigUint| {
                self.get_amount_out(amount_in.clone(), token_in, token_out)
                    .map(|quoted| quoted.amount)
            };
            let limit = (&limit.numerator, &limit.denominator);
            if let Some(amount_in) = largest_clearing(&lo, hi, limit, quote)? {
                let quoted = self.get_amount_out(amount_in.clone(), token_in, token_out)?;
                return Ok(PoolSwap::new(amount_in, quoted.amount, quoted.new_state, None));
            }
        }
        Err(SimulationError::InvalidInput(
            "no trade within the listing's bounds clears the limit price".into(),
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

#[cfg(test)]
mod tests {
    use num_traits::ToPrimitive;
    use rstest::rstest;

    use super::*;
    use crate::pamm::protocols::efficient_prop::{
        reader::sizes,
        test_support::{usdc, weth, weth_usdc_credit_state, weth_usdc_state},
        walk::SideWalk,
    };

    fn amount(value: u64) -> BigUint {
        BigUint::from(value)
    }

    /// The WETH/USDC fixture sells 0.5 WETH for 1,499 USDC and 1 WETH for 2,990 USDC.
    #[rstest]
    #[case::a_sampled_size(500_000_000_000_000_000, 1_499_000_000)]
    #[case::the_largest_size(1_000_000_000_000_000_000, 2_990_000_000)]
    // 1,499 USDC + 0.25 / 0.5 of the 1,491 USDC more the chord adds, less 16 wei of input, rounded
    // down.
    #[case::along_the_chord(750_000_000_000_000_000, 2_244_499_999)]
    fn selling_base_quotes_the_samples_and_their_chords(
        #[case] amount_in: u64,
        #[case] expected: u64,
    ) {
        let state = weth_usdc_state();

        let result = state
            .get_amount_out(amount(amount_in), &weth(), &usdc())
            .unwrap();

        assert_eq!(result.amount, amount(expected));
        assert_eq!(result.gas, amount(91_000));
    }

    #[test]
    fn buying_base_quotes_the_ask() {
        let state = weth_usdc_state();

        let result = state
            .get_amount_out(amount(3_010_000_000), &usdc(), &weth())
            .unwrap();

        assert_eq!(result.amount, amount(1_000_000_000_000_000_000));
        assert_eq!(result.gas, amount(91_000));
    }

    /// The fills measured through `PropAMMExecutor`, each the first of its block and its own
    /// transaction, by its class, the figure it is charged: the least, net of its refund. No class
    /// is charged above it.
    #[rstest]
    #[case::of_all_the_pool_holds_on_ethereum(OWN_TOKENS_GAS, 91_944)]
    #[case::reading_no_price_on_ethereum(OWN_TOKENS_GAS, 96_744)]
    #[case::reading_a_price_print_on_ethereum(OWN_TOKENS_GAS, 107_457)]
    #[case::of_a_credit_mode_on_ethereum(OWN_TOKENS_GAS, 117_667)]
    #[case::of_three_safety_hooks_on_ethereum(OWN_TOKENS_GAS, 321_137)]
    #[case::of_a_credit_mode_on_bnb_chain(OWN_TOKENS_GAS, 110_950)]
    #[case::through_the_pools_swap_on_ethereum(OWN_TOKENS_ROUTE_GAS, 255_788)]
    #[case::another_through_the_pools_swap_on_ethereum(OWN_TOKENS_ROUTE_GAS, 256_816)]
    #[case::of_all_the_pool_holds_through_its_swap_on_ethereum(OWN_TOKENS_ROUTE_GAS, 334_822)]
    #[case::through_the_pools_swap_on_bnb_chain(OWN_TOKENS_ROUTE_GAS, 218_938)]
    #[case::through_the_pools_swap_with_no_caps(OWN_TOKENS_ROUTE_GAS, 214_543)]
    #[case::through_the_pools_swap_with_no_caps_and_no_proxy(OWN_TOKENS_ROUTE_GAS, 212_249)]
    #[case::of_all_collateral_at_morpho_blue(ROUTE_GAS, 424_453)]
    #[case::of_all_collateral_at_morpho_blue_paid_to_the_taker(ROUTE_GAS, 422_673)]
    #[case::of_some_collateral_at_morpho_blue(ROUTE_GAS, 433_951)]
    #[case::of_some_collateral_at_morpho_blue_paid_to_the_taker(ROUTE_GAS, 432_171)]
    #[case::repaying_all_at_morpho_blue(ROUTE_GAS, 477_872)]
    #[case::through_morpho_blue_with_three_safety_hooks(ROUTE_GAS, 587_899)]
    #[case::of_all_collateral_at_venus(CTOKEN_ROUTE_GAS, 1_328_500)]
    #[case::repaying_at_venus(CTOKEN_ROUTE_GAS, 1_384_647)]
    #[case::borrowing_at_venus(CTOKEN_ROUTE_GAS, 1_765_284)]
    fn no_first_fill_measured_is_charged_more_than_it_costs(
        #[case] class: u64,
        #[case] least: u64,
    ) {
        assert!(class <= least);
    }

    /// The figures of own tokens, by the direct lane and through the pool's swap, and of the
    /// default lender are at most 2 % under the least fill measured of their class.
    #[test]
    fn three_figures_are_within_2_percent_of_the_least_fill_of_their_class() {
        for (class, least) in
            [(OWN_TOKENS_GAS, 91_944), (OWN_TOKENS_ROUTE_GAS, 212_249), (ROUTE_GAS, 422_673)]
        {
            assert!((least * 98..=least * 100).contains(&(class * 100)), "{class}");
        }
    }

    /// The dearest call measured of each class, before refunds: the one gas limit covers each and
    /// the most the fallback router adds to one, 74,415.
    #[rstest]
    fn the_gas_limit_covers_every_fill_measured(
        #[values(
            134_257, 159_216, 187_070, 529_512, 180_326, 376_622, 672_392, 842_251, 1_224_789,
            2_305_335
        )]
        dearest: u64,
    ) {
        assert!(GAS_LIMIT_ADDITION >= dearest + 74_415);
    }

    /// Through the fallback router every swap is charged the one figure of that path: the least
    /// measured on a V3 pool, 105,181, less the 40,000 and the 30,000 the gas estimator adds.
    #[test]
    fn a_swap_through_the_fallback_router_is_charged_that_paths_figure() {
        let state = weth_usdc_state().with_fallback_router(true);

        let swap = state
            .get_amount_out(amount(500_000_000_000_000_000), &weth(), &usdc())
            .unwrap();

        assert_eq!(swap.gas, amount(35_181));
    }

    /// A book names a figure under the least a swap costs where one says it: a listing with no
    /// credit mode, sent direct, or through the fallback router (91,000 + 48,794 at its door, less
    /// the 40,000 and the 8,000 the gas estimator adds at the least).
    #[rstest]
    #[case::sent_direct(false, false, Some(91_000))]
    #[case::through_the_fallback_router(true, false, Some(91_794))]
    #[case::of_a_credit_mode(false, true, None)]
    fn a_book_names_an_expected_gas_where_one_figure_says_it(
        #[case] through_fallback: bool,
        #[case] credit_mode: bool,
        #[case] expected: Option<u64>,
    ) {
        let state = weth_usdc_state().with_fallback_router(through_fallback);

        assert_eq!(state.expected_gas(credit_mode), expected);
    }

    /// A stamp past the clock's range holds a day ahead and does not panic, its Unix time exact.
    #[test]
    fn a_deadline_stamped_past_the_clocks_range_does_not_overflow() {
        let deadline = Deadline::at_unix_ms(u64::MAX, 0);

        assert_eq!(deadline.unix_ms, u64::MAX);
        assert!(deadline.at > Instant::now());
    }

    /// A side whose print lapses before the book's life ends stops quoting at its deadline: here
    /// the bid's has passed and the ask's has not. A state read back keeps them.
    #[test]
    fn a_side_past_its_deadline_quotes_nothing() {
        let past = Deadline { at: Instant::now(), unix_ms: 1 };
        let later = Deadline::at_unix_ms(61_000, 1_000);
        let state = weth_usdc_state().with_deadlines(Some(past), Some(later));

        let sell = state.get_amount_out(amount(500_000_000_000_000_000), &weth(), &usdc());
        let buy = state.get_amount_out(amount(3_010_000_000), &usdc(), &weth());

        assert!(matches!(sell, Err(SimulationError::RecoverableError(_))), "{sell:?}");
        assert!(state
            .get_limits(weth().address, usdc().address)
            .is_err());
        assert!(state
            .spot_price(&usdc(), &weth())
            .is_err());
        assert_eq!(
            state
                .spot_price(&weth(), &usdc())
                .unwrap(),
            3_010.0
        );
        assert_eq!(buy.unwrap().amount, amount(1_000_000_000_000_000_000));
    }

    /// A state read back enforces the deadlines it was written with: it quotes before them and
    /// refuses after, and a side with none still has none.
    #[test]
    fn a_state_read_back_keeps_its_deadlines() {
        let now_ms = u64::try_from(
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_millis(),
        )
        .unwrap();
        let bid_ms = now_ms + 60_000;
        let state =
            weth_usdc_state().with_deadlines(Some(Deadline::at_unix_ms(bid_ms, now_ms)), None);

        let back: EfficientPropState =
            serde_json::from_str(&serde_json::to_string(&state).unwrap()).unwrap();

        assert_eq!(
            back.bid_until
                .map(|until| until.unix_ms),
            Some(bid_ms)
        );
        assert_eq!(back.ask_until, None);
        // Equal to the state written, though its `Instant` is rebuilt at the read.
        assert_eq!(back, state);
        assert!(ProtocolSim::eq(&back, &state));
        let sell = amount(500_000_000_000_000_000);
        let before = back.bid_until.unwrap().at - std::time::Duration::from_secs(1);
        assert!(back
            .ensure_quotable(SwapDirection::BaseToQuote, before)
            .is_ok());
        let after = back.bid_until.unwrap().at + std::time::Duration::from_secs(1);
        assert!(back
            .ensure_quotable(SwapDirection::BaseToQuote, after)
            .is_err());
        assert!(back
            .get_amount_out(sell, &weth(), &usdc())
            .is_ok());
    }

    /// A state read back whose deadline had passed at the write still refuses.
    #[test]
    fn a_state_read_back_past_its_deadline_refuses() {
        let past = Deadline { at: Instant::now(), unix_ms: 1 };
        let state = weth_usdc_state().with_deadlines(Some(past), None);

        let back: EfficientPropState =
            serde_json::from_str(&serde_json::to_string(&state).unwrap()).unwrap();

        let sell = back.get_amount_out(amount(500_000_000_000_000_000), &weth(), &usdc());
        assert!(matches!(sell, Err(SimulationError::RecoverableError(_))), "{sell:?}");
    }

    /// A payload that names no deadline for a side, or no gas for its credit route, is refused: the
    /// side would quote for ever, or the route be charged another lender's gas.
    #[rstest]
    #[case("bid_until")]
    #[case("ask_until")]
    #[case("route_gas")]
    fn a_payload_without_a_deadline_or_its_route_gas_is_refused(#[case] field: &str) {
        let mut json = serde_json::to_value(weth_usdc_state()).unwrap();
        json.as_object_mut()
            .unwrap()
            .remove(field)
            .unwrap();

        let error = serde_json::from_value::<EfficientPropState>(json).unwrap_err();

        assert!(error.to_string().contains(field), "{error}");
    }

    /// The door refuses a size it cannot fill whole: the state hands back its limit, a margin
    /// under the most it fills, in its text and in the partial result alike.
    #[test]
    fn a_size_past_the_largest_is_refused_with_the_most_the_listing_fills() {
        let state = weth_usdc_state();

        let error = state
            .get_amount_out(amount(2_000_000_000_000_000_000), &weth(), &usdc())
            .unwrap_err();

        let SimulationError::InvalidInput(message, Some(partial)) = &error else {
            panic!("expected the most the listing fills, got {error:?}");
        };
        assert!(message.contains("consumed amount: 999900000000000000"), "{message}");
        assert_eq!(partial.amount, amount(2_989_701_799));
    }

    #[test]
    fn a_size_below_the_smallest_sample_is_refused() {
        let state = weth_usdc_state();

        let error = state
            .get_amount_out(amount(1_000), &weth(), &usdc())
            .unwrap_err();

        assert!(matches!(error, SimulationError::InvalidInput(_, None)), "{error:?}");
    }

    #[test]
    fn an_amount_past_uint256_is_refused() {
        let state = weth_usdc_state();

        let error = state
            .get_amount_out(BigUint::from(1u8) << 300, &weth(), &usdc())
            .unwrap_err();

        assert!(matches!(error, SimulationError::InvalidInput(_, _)), "{error:?}");
    }

    /// A fill moves the front, which the samples do not show, so the state after it quotes
    /// nothing either way.
    #[test]
    fn the_state_after_a_swap_quotes_nothing() {
        let state = weth_usdc_state();

        let result = state
            .get_amount_out(amount(500_000_000_000_000_000), &weth(), &usdc())
            .unwrap();
        let next = result
            .new_state
            .as_any()
            .downcast_ref::<EfficientPropState>()
            .unwrap();

        assert!(next.directions().is_empty());
        assert!(next
            .get_amount_out(amount(500_000_000_000_000_000), &weth(), &usdc())
            .is_err());
    }

    /// The limit is 100 parts per million under the largest sample, 1 WETH and 3,010 USDC here,
    /// and its output what the side quotes for it.
    #[test]
    fn the_limits_stop_a_margin_short_of_the_largest_samples() {
        let state = weth_usdc_state();

        assert_eq!(
            state
                .get_limits(weth().address, usdc().address)
                .unwrap(),
            (amount(999_900_000_000_000_000), amount(2_989_701_799))
        );
        assert_eq!(
            state
                .get_limits(usdc().address, weth().address)
                .unwrap(),
            (amount(3_009_699_000), amount(999_899_994_684_385_382))
        );
    }

    /// What the router sends the door for a leg a solver sized to `leg` of `total`: the encoder
    /// writes the leg's share to the nearest 1/16,777,215 (tycho-execution's
    /// `percentage_to_uint24`), and the router takes that share of the whole.
    fn split_leg(leg: &BigUint, total: &BigUint) -> BigUint {
        const MAX_UINT24: u32 = 16_777_215;
        let share = leg.to_f64().unwrap() / total.to_f64().unwrap();
        let scaled = (share * f64::from(MAX_UINT24))
            .round()
            .to_u32()
            .unwrap();
        total * BigUint::from(scaled) / BigUint::from(MAX_UINT24)
    }

    /// A split leg sized to the limit is filled whichever way the encoder rounds its share. At the
    /// side's largest size, 1 WETH, each of these shares rounds up, past what the door takes: legs
    /// of 3.4 %, 0.06 % and 0.03 % of their routes.
    #[rstest]
    #[case::of_29_weth(29)]
    #[case::of_1700_weth(1_700)]
    #[case::of_3200_weth(3_200)]
    fn a_split_leg_sized_to_the_limit_is_filled(#[case] route: u64) {
        let state = weth_usdc_state();
        let total = amount(1_000_000_000_000_000_000) * BigUint::from(route);
        let (limit, _) = state
            .get_limits(weth().address, usdc().address)
            .unwrap();

        let leg = split_leg(&limit, &total);

        let filled = state.get_amount_out(leg.clone(), &weth(), &usdc());
        assert!(filled.is_ok(), "{leg} sent for a limit of {limit}: {filled:?}");
    }

    /// A side sampled at one size has none the margin leaves standing: it publishes no limit.
    #[test]
    fn a_side_whose_limit_falls_under_its_smallest_size_publishes_none() {
        let mut state = weth_usdc_state();
        state.bid = Ladder::new(
            vec![(U256::from(1_000_000_000_000_000_000u128), U256::from(2_990_000_000u64))],
            None,
        )
        .unwrap();

        assert_eq!(
            state
                .get_limits(weth().address, usdc().address)
                .unwrap(),
            (BigUint::ZERO, BigUint::ZERO)
        );
    }

    /// A route sampled at one size quotes nothing just under it, so the limit, and what is handed
    /// back of a larger amount, is the margin under the largest size custody fills, 0.1 WETH.
    #[test]
    fn a_route_sampled_once_hands_out_the_custody_limit() {
        let mut state = weth_usdc_credit_state();
        state.bid = Ladder::new(
            vec![
                (U256::from(50_000_000_000_000_000u128), U256::from(149_500_000u64)),
                (U256::from(100_000_000_000_000_000u128), U256::from(299_000_000u64)),
                (U256::from(250_000_000_000_000_000u128), U256::from(675_000_000u64)),
            ],
            Some(2),
        )
        .unwrap();

        assert_eq!(
            state
                .get_limits(weth().address, usdc().address)
                .unwrap(),
            (amount(99_990_000_000_000_000), amount(298_970_099))
        );
        let past = state.get_amount_out(amount(1_000_000_000_000_000_000), &weth(), &usdc());
        let Err(SimulationError::InvalidInput(message, Some(partial))) = &past else {
            panic!("expected the custody's most handed back, got {past:?}");
        };
        assert!(message.contains("consumed amount: 99990000000000000"), "{message}");
        assert_eq!(partial.amount, amount(298_970_099));
        assert_eq!(partial.gas, amount(91_000));
    }

    /// A custody filled at one size has nothing a margin under it to hand back: an amount between
    /// it and the route is refused with no partial result, and the limit is the route's.
    #[test]
    fn a_custody_sampled_once_hands_nothing_back_across_the_step() {
        let mut state = weth_usdc_credit_state();
        state.bid = Ladder::new(
            vec![
                (U256::from(100_000_000_000_000_000u128), U256::from(299_000_000u64)),
                (U256::from(250_000_000_000_000_000u128), U256::from(675_000_000u64)),
                (U256::from(1_000_000_000_000_000_000u128), U256::from(2_700_000_000u64)),
            ],
            Some(1),
        )
        .unwrap();

        let across = state.get_amount_out(amount(200_000_000_000_000_000), &weth(), &usdc());

        assert!(matches!(across, Err(SimulationError::InvalidInput(_, None))), "{across:?}");
        assert_eq!(
            state
                .get_limits(weth().address, usdc().address)
                .unwrap(),
            (amount(999_900_000_000_000_000), amount(2_699_729_999))
        );
    }

    /// Buying costs what the first rung of the side selling that token charges. WETH: the ask
    /// takes 1,505 USDC for 0.5 WETH, so 1,505 / 0.5 = 3,010 USDC a WETH. USDC: the bid takes
    /// 0.5 WETH for 1,499 USDC, so 0.5 / 1,499 WETH a USDC.
    #[test]
    fn the_spot_price_is_what_buying_costs_at_the_smallest_size() {
        let state = weth_usdc_state();

        assert_eq!(
            state
                .spot_price(&weth(), &usdc())
                .unwrap(),
            3_010.0
        );
        assert_eq!(
            state
                .spot_price(&usdc(), &weth())
                .unwrap(),
            0.5 / 1_499.0
        );
    }

    /// The spot price is never better than what a small buy pays: here the ask's smallest size,
    /// 1,505 USDC.
    #[test]
    fn the_spot_price_is_no_better_than_a_small_buy() {
        let state = weth_usdc_state();

        let bought = state
            .get_amount_out(amount(1_505_000_000), &usdc(), &weth())
            .unwrap();

        let paid = 1_505.0 / sim::to_human(&bought.amount, 18);
        let spot = state
            .spot_price(&weth(), &usdc())
            .unwrap();
        assert!(spot >= paid, "spot {spot}, paid {paid}");
    }

    /// A listing that only buys WETH sells USDC: that has a price, 0.5 WETH for 1,499 USDC, and
    /// buying WETH from it has none.
    #[test]
    fn a_one_sided_listing_has_a_spot_price_for_the_side_it_trades() {
        let mut state = weth_usdc_state();
        state.ask = Ladder::from_samples(&[(U256::from(1u8), None)], None);

        assert_eq!(
            state
                .spot_price(&usdc(), &weth())
                .unwrap(),
            0.5 / 1_499.0
        );
        assert!(state
            .spot_price(&weth(), &usdc())
            .is_err());
    }

    #[test]
    fn a_side_with_no_samples_lists_no_direction_and_quotes_nothing() {
        let mut state = weth_usdc_state();
        state.ask = Ladder::from_samples(&[(U256::from(1u8), None)], None);

        assert_eq!(state.directions(), vec![(weth().address, usdc().address)]);
        assert!(state
            .get_amount_out(amount(1_000_000), &usdc(), &weth())
            .is_err());
        assert_eq!(
            state
                .get_limits(usdc().address, weth().address)
                .unwrap(),
            (BigUint::ZERO, BigUint::ZERO)
        );
    }

    /// A credit listing's fills are charged by path: a size inside custody the figure of a fill the
    /// pool pays from its own tokens, up to the largest and on either side, a larger bid the
    /// route's. A bid between the two is refused with a margin under the custody's most handed
    /// back, at the custody's gas.
    #[rstest]
    #[case::a_custody_bid(50_000_000_000_000_000, true, Some(91_000))]
    #[case::a_custody_chord(75_000_000_000_000_000, true, Some(91_000))]
    #[case::the_custody_bid_handed_back(99_990_000_000_000_000, true, Some(91_000))]
    #[case::the_largest_custody_bid(100_000_000_000_000_000, true, Some(91_000))]
    #[case::a_routed_bid(250_000_000_000_000_000, true, Some(420_000))]
    #[case::a_routed_chord(500_000_000_000_000_000, true, Some(420_000))]
    #[case::the_largest_routed_bid(1_000_000_000_000_000_000, true, Some(420_000))]
    #[case::a_custody_ask(1_505_000_000, false, Some(91_000))]
    #[case::the_largest_custody_ask(3_010_000_000, false, Some(91_000))]
    // 0.1 WETH is the most custody fills, 0.25 WETH the least the route was sampled at.
    #[case::across_the_step(200_000_000_000_000_000, true, None)]
    fn a_credit_state_charges_each_fill_its_paths_gas(
        #[case] amount_in: u64,
        #[case] bid: bool,
        #[case] gas: Option<u64>,
    ) {
        let state = weth_usdc_credit_state();
        let (token_in, token_out) = if bid { (weth(), usdc()) } else { (usdc(), weth()) };

        let result = state.get_amount_out(amount(amount_in), &token_in, &token_out);

        match gas {
            Some(gas) => assert_eq!(result.unwrap().gas, amount(gas)),
            None => {
                let Err(SimulationError::InvalidInput(message, Some(partial))) = &result else {
                    panic!("expected the custody's most handed back, got {result:?}");
                };
                assert!(message.contains("credit route"), "{message}");
                assert!(message.contains("consumed amount: 99990000000000000"), "{message}");
                assert_eq!(partial.amount, amount(298_970_099));
                assert_eq!(partial.gas, amount(91_000));
            }
        }
    }

    /// The most a routed side fills is handed back at the route's gas, and a side every point of
    /// which routes charges the route's figure from its smallest size.
    #[test]
    fn a_routed_side_charges_the_routes_gas_to_its_partial_and_its_smallest_fill() {
        let mut state = weth_usdc_credit_state();
        state.ask = Ladder::new(state.ask.points().to_vec(), Some(0)).unwrap();

        let most = state
            .get_amount_out(amount(2_000_000_000_000_000_000), &weth(), &usdc())
            .unwrap_err();
        let smallest = state
            .get_amount_out(amount(1_505_000_000), &usdc(), &weth())
            .unwrap();

        let SimulationError::InvalidInput(_, Some(partial)) = most else {
            panic!("expected the most the listing fills, got {most:?}");
        };
        assert_eq!(partial.amount, amount(2_699_729_999));
        assert_eq!(partial.gas, amount(420_000));
        assert_eq!(smallest.gas, amount(420_000));
    }

    /// A routed size, and the most a routed side hands back, is charged the route's own-token
    /// figure where the pool holds what it pays, to the unit, and its lender's where it does not.
    /// What the pool holds of the token paid in counts for neither, and a custody size is charged
    /// the custody's figure whatever the pool holds.
    #[rstest]
    #[case::of_the_last_unit_held(250_000_000_000_000_000, 675_000_000, 210_000)]
    #[case::of_a_unit_more_than_is_held(250_000_000_000_000_000, 674_999_999, 420_000)]
    #[case::past_the_most_with_that_held(2_000_000_000_000_000_000, 2_699_729_999, 210_000)]
    #[case::past_the_most_with_a_unit_less(2_000_000_000_000_000_000, 2_699_729_998, 420_000)]
    #[case::inside_custody(100_000_000_000_000_000, 2_700_000_000, 91_000)]
    fn a_routed_size_is_charged_by_what_the_pool_holds_of_its_output(
        #[case] amount_in: u64,
        #[case] held: u64,
        #[case] expected: u64,
    ) {
        let state = weth_usdc_credit_state().with_held(U256::from(held), U256::MAX);

        let gas = match state.get_amount_out(amount(amount_in), &weth(), &usdc()) {
            Ok(fill) => fill.gas,
            Err(SimulationError::InvalidInput(_, Some(most))) => most.gas,
            Err(error) => panic!("expected a fill or the most the listing fills, got {error:?}"),
        };

        assert_eq!(gas, amount(expected));
    }

    /// A credit state round-trips with its route marks and what its pool holds.
    #[test]
    fn a_credit_state_round_trips_through_serde_with_its_marks() {
        let state = weth_usdc_credit_state().with_held(U256::from(675_000_000u64), U256::MAX);
        let state: Box<dyn ProtocolSim> = Box::new(state);

        let json = serde_json::to_string(&state).unwrap();
        let back: Box<dyn ProtocolSim> = serde_json::from_str(&json).unwrap();

        assert!(back.eq(state.as_ref()));
        let back = back
            .as_any()
            .downcast_ref::<EfficientPropState>()
            .unwrap();
        assert!(back.bid.routes());
    }

    #[test]
    fn a_state_round_trips_through_serde() {
        let state: Box<dyn ProtocolSim> = Box::new(weth_usdc_state());

        let json = serde_json::to_string(&state).unwrap();
        let back: Box<dyn ProtocolSim> = serde_json::from_str(&json).unwrap();

        assert!(back.eq(state.as_ref()));
    }

    fn trade_limit(
        numerator: u128,
        denominator: u128,
        min_amount_in: Option<u128>,
        max_amount_in: Option<u128>,
    ) -> SwapConstraint {
        use tycho_common::simulation::protocol_sim::Price;
        SwapConstraint::TradeLimitPrice {
            limit: Price::new(BigUint::from(numerator), BigUint::from(denominator)),
            tolerance: 0.0,
            min_amount_in: min_amount_in.map(BigUint::from),
            max_amount_in: max_amount_in.map(BigUint::from),
        }
    }

    /// At exactly a flat side's own price only its samples clear, since between two the side
    /// quotes a little under it, and the top one is past the limit: the one before is returned.
    #[test]
    fn query_pool_swap_at_a_flat_sides_own_price_returns_the_sample_under_the_limit() {
        let state = weth_usdc_state();
        // Ask is flat at 3,010 USDC per WETH: 1,505 -> 0.5 WETH and 3,010 -> 1.0 WETH.
        let params = QueryPoolSwapParams::new(
            usdc(),
            weth(),
            trade_limit(1_000_000_000_000_000_000, 3_010_000_000, None, None),
        );

        let swap = state.query_pool_swap(&params).unwrap();

        assert_eq!(swap.amount_in(), &amount(1_505_000_000));
        assert_eq!(swap.amount_out(), &amount(500_000_000_000_000_000));
        assert!(swap
            .new_state()
            .get_amount_out(amount(1_505_000_000), &usdc(), &weth())
            .is_err());
    }

    /// A side whose limit clears the trade-price limit returns it, the size `get_limits`
    /// publishes: the ask sells at 3,010 USDC per WETH and the price asked is a thousandth worse,
    /// and the credit bid's route pays 2,700 USDC per WETH and the price asked is 2,699.
    #[test]
    fn query_pool_swap_returns_the_sides_limit_where_it_clears() {
        let ask = weth_usdc_state()
            .query_pool_swap(&QueryPoolSwapParams::new(
                usdc(),
                weth(),
                trade_limit(999_000_000_000_000_000, 3_010_000_000, None, None),
            ))
            .unwrap();
        assert_eq!(ask.amount_in(), &amount(3_009_699_000));
        assert_eq!(ask.amount_out(), &amount(999_899_994_684_385_382));

        let route = weth_usdc_credit_state()
            .query_pool_swap(&QueryPoolSwapParams::new(
                weth(),
                usdc(),
                trade_limit(2_699_000_000, 1_000_000_000_000_000_000, None, None),
            ))
            .unwrap();
        assert_eq!(route.amount_in(), &amount(999_900_000_000_000_000));
        assert_eq!(route.amount_out(), &amount(2_699_729_999));
    }

    /// A concave ladder resolves the exact largest integer input clearing the trade limit:
    /// `amount_in` clears the limit and `amount_in + 1` does not.
    #[test]
    fn query_pool_swap_finds_exact_largest_clearing_trade_on_concave_ladder() {
        let state = weth_usdc_state();
        // Bid: 0.5 WETH -> 1,499 USDC (2,998 USDC/WETH), 1.0 WETH -> 2,990 USDC (2,990 USDC/WETH).
        // Limit: 2,994 USDC per WETH (2_994_000_000 / 1e18).
        let limit_num = 2_994_000_000u128;
        let limit_den = 1_000_000_000_000_000_000u128;
        let params =
            QueryPoolSwapParams::new(weth(), usdc(), trade_limit(limit_num, limit_den, None, None));

        let swap = state.query_pool_swap(&params).unwrap();

        let amount_in = swap.amount_in();
        let amount_out = swap.amount_out();
        assert!(amount_in > &amount(500_000_000_000_000_000));
        assert!(amount_in < &amount(1_000_000_000_000_000_000));
        assert_eq!(amount_in, &BigUint::from(666_666_666_332_665_330u128));
        assert_eq!(amount_out, &amount(1_995_999_999));
        assert_eq!(
            amount_out,
            &state
                .get_amount_out(amount_in.clone(), &weth(), &usdc())
                .unwrap()
                .amount
        );
        let num = BigUint::from(limit_num);
        let den = BigUint::from(limit_den);
        assert!(amount_out * &den >= amount_in * &num);
        let next_in = amount_in + BigUint::from(1u32);
        let next_out = state
            .get_amount_out(next_in.clone(), &weth(), &usdc())
            .unwrap()
            .amount;
        assert!(next_out * &den < next_in * &num);
    }

    /// A ladder whose smallest sample exceeds half its limit (where a solver starting from zero
    /// would probe below the smallest sample and fail) succeeds cleanly.
    #[test]
    fn query_pool_swap_succeeds_when_first_sample_exceeds_half_of_limit() {
        let mut state = weth_usdc_state();
        state.bid = Ladder::new(
            vec![
                (U256::from(600_000_000_000_000_000u128), U256::from(1_800_000_000u64)),
                (U256::from(1_000_000_000_000_000_000u128), U256::from(2_900_000_000u64)),
            ],
            None,
        )
        .unwrap();
        // Limit 2,950 USDC/WETH lies between 3,000 (at 0.6 WETH) and 2,900 (at 1.0 WETH).
        let params = QueryPoolSwapParams::new(
            weth(),
            usdc(),
            trade_limit(2_950_000_000, 1_000_000_000_000_000_000, None, None),
        );

        let swap = state.query_pool_swap(&params).unwrap();

        assert!(swap.amount_in() >= &amount(600_000_000_000_000_000));
        assert!(swap.amount_in() < &amount(1_000_000_000_000_000_000));
    }

    /// A credit ladder skips the unquoted custody-to-route gap: a limit clearing the route returns
    /// a routed size, a limit clearing only custody returns a custody size without hitting
    /// `AcrossStep`, and caller bounds strictly inside the gap return `InvalidInput`.
    #[test]
    fn query_pool_swap_handles_credit_ladder_gap_without_hitting_across_step() {
        let state = weth_usdc_credit_state();
        // Bid points: custody (0.05 -> 149.5, 0.10 -> 299 at 2,990 USDC/WETH),
        // route (0.25 -> 675, 1.0 -> 2,700 at 2,700 USDC/WETH).
        // Limit 2,700 USDC/WETH, the route's own price, clears at its samples alone, and the top
        // one (1.0 WETH) is past the side's limit.
        let in_route = state
            .query_pool_swap(&QueryPoolSwapParams::new(
                weth(),
                usdc(),
                trade_limit(2_700_000_000, 1_000_000_000_000_000_000, None, None),
            ))
            .unwrap();
        assert_eq!(in_route.amount_in(), &amount(250_000_000_000_000_000));
        assert_eq!(in_route.amount_out(), &amount(675_000_000));

        // Limit 2,800 USDC/WETH fails route (2,700) and clears custody (2,990) to the margin under
        // its top, 0.10 WETH, without probing the unquoted (0.10, 0.25) gap.
        let in_custody = state
            .query_pool_swap(&QueryPoolSwapParams::new(
                weth(),
                usdc(),
                trade_limit(2_800_000_000, 1_000_000_000_000_000_000, None, None),
            ))
            .unwrap();
        assert_eq!(in_custody.amount_in(), &amount(99_990_000_000_000_000));
        assert_eq!(in_custody.amount_out(), &amount(298_970_099));

        // Bounds strictly inside the unquoted gap (0.12 .. 0.20 WETH) return InvalidInput.
        let in_gap = state.query_pool_swap(&QueryPoolSwapParams::new(
            weth(),
            usdc(),
            trade_limit(
                1,
                1_000_000_000_000_000_000,
                Some(120_000_000_000_000_000),
                Some(200_000_000_000_000_000),
            ),
        ));
        assert!(matches!(in_gap, Err(SimulationError::InvalidInput(_, None))), "{in_gap:?}");
    }

    /// `min_amount_in`/`max_amount_in` bounds, unreachable limits, and `PoolTargetPrice` are
    /// enforced cleanly.
    #[test]
    fn query_pool_swap_respects_bounds_and_rejects_unreachable_limit_or_pool_target() {
        use tycho_common::simulation::protocol_sim::Price;
        let state = weth_usdc_state();

        // Cap below the full ladder: returns the cap when it clears.
        let capped = state
            .query_pool_swap(&QueryPoolSwapParams::new(
                weth(),
                usdc(),
                trade_limit(
                    2_990_000_000,
                    1_000_000_000_000_000_000,
                    Some(600_000_000_000_000_000),
                    Some(800_000_000_000_000_000),
                ),
            ))
            .unwrap();
        assert_eq!(capped.amount_in(), &amount(800_000_000_000_000_000));

        // Limit above the best price on the ladder (3,500 > 2,998).
        let unreachable = state.query_pool_swap(&QueryPoolSwapParams::new(
            weth(),
            usdc(),
            trade_limit(3_500_000_000, 1_000_000_000_000_000_000, None, None),
        ));
        assert!(
            matches!(unreachable, Err(SimulationError::InvalidInput(_, None))),
            "{unreachable:?}"
        );

        // Inverted bounds (min > max).
        let inverted = state.query_pool_swap(&QueryPoolSwapParams::new(
            weth(),
            usdc(),
            trade_limit(
                2_990_000_000,
                1_000_000_000_000_000_000,
                Some(900_000_000_000_000_000),
                Some(600_000_000_000_000_000),
            ),
        ));
        assert!(
            matches!(&inverted, Err(SimulationError::InvalidInput(message, None))
                if message.contains("at least 900000000000000000, at most 600000000000000000")),
            "{inverted:?}"
        );

        // PoolTargetPrice is unsupported because a fill spends both sides.
        let pool_target = state.query_pool_swap(&QueryPoolSwapParams::new(
            weth(),
            usdc(),
            SwapConstraint::PoolTargetPrice {
                target: Price::new(
                    BigUint::from(2_990_000_000u64),
                    BigUint::from(1_000_000_000_000_000_000u64),
                ),
                tolerance: 0.0,
                min_amount_in: None,
                max_amount_in: None,
            },
        ));
        assert!(
            matches!(pool_target, Err(SimulationError::InvalidInput(_, None))),
            "{pool_target:?}"
        );
    }

    /// A limit past every price of a side is told after at most four quotes a stretch, none of
    /// them bisected: a bid of 300,000 USDC at 3,000 USDC a WETH, its first level 100 ppm under
    /// that and 16 more 20 ppm apart, sampled as the feed samples it.
    #[rstest]
    #[case::at_the_mid(3_000_000_000)]
    #[case::a_basis_point_over(3_000_300_000)]
    #[case::ten_percent_over(3_300_000_000)]
    fn a_limit_nothing_clears_is_told_in_a_few_quotes(#[case] usdc_per_weth: u128) {
        let walk = SideWalk {
            bid: true,
            anchor: U256::from(3_000_000_000u64) * U256::from(10u8).pow(U256::from(18u8)),
            offset_ppm: 100,
            total: U256::from(300_000_000_000u64),
            cursor: U256::ZERO,
            // the first tier a quarter of the total, 16 rungs, a step of 20 ppm
            high: ((1 << 7) | (15 << 3) | 4) << 26,
            step_base_ppm: 10,
        };
        let ends = walk.level_ends();
        let mut inputs = sizes(*ends.last().unwrap(), 12, U256::from(300_000_000_000_000u64));
        inputs.extend(ends);
        inputs.sort_unstable();
        inputs.dedup();
        let points: Vec<_> = inputs
            .into_iter()
            .map(|input| (input, walk.walk(input).unwrap().1))
            .collect();
        let mut state = weth_usdc_state();
        state.bid = Ladder::new(points, None)
            .unwrap()
            .with_walk(walk)
            .unwrap();
        let limit = (&BigUint::from(usdc_per_weth), &amount(1_000_000_000_000_000_000));

        for (lo, hi) in state.bid.quotable_spans() {
            let mut quotes = 0;
            let largest =
                largest_clearing(&u256_to_biguint(lo), u256_to_biguint(hi), limit, |amount_in| {
                    quotes += 1;
                    state
                        .get_amount_out(amount_in.clone(), &weth(), &usdc())
                        .map(|quoted| quoted.amount)
                });

            assert_eq!(largest.unwrap(), None);
            assert!(quotes <= 4, "{quotes} quotes from {lo} to {hi}");
        }
    }

    /// A flat 18-decimal-to-8-decimal ladder whose endpoints both land in integer-floor sawtooth
    /// troughs still resolves the exact clearing tooth peak instead of failing with
    /// `InvalidInput`.
    #[test]
    fn query_pool_swap_rescues_sawtooth_trough_on_flat_low_decimal_ladder() {
        use tycho_common::models::Chain;

        let dai = Token::new(&Bytes::from([0xda; 20]), "DAI", 18, 0, &[], Chain::Ethereum, 100);
        let wbtc = Token::new(&Bytes::from([0x22; 20]), "WBTC", 8, 0, &[], Chain::Ethereum, 100);
        let mut state = weth_usdc_state();
        state.base_token = dai.clone();
        state.quote_token = wbtc.clone();
        state.bid = Ladder::new(
            vec![
                (U256::from(100_000_000_000_000_000_000u128), U256::from(103_092u64)),
                (U256::from(10_000_000_000_000_000_000_000u128), U256::from(10_309_278u64)),
            ],
            None,
        )
        .unwrap();
        let limit_num = 1_030_925u128;
        let limit_den = 1_000_000_000_000_000_000_000u128;
        let params = QueryPoolSwapParams::new(
            dai.clone(),
            wbtc.clone(),
            trade_limit(limit_num, limit_den, None, Some(274_001_500_000_000_000_000)),
        );

        let swap = state.query_pool_swap(&params).unwrap();

        assert_eq!(swap.amount_in(), &BigUint::from(274_000_533_501_467_129_034u128));
        assert_eq!(swap.amount_out(), &amount(282_474));
        let num = BigUint::from(limit_num);
        let den = BigUint::from(limit_den);
        assert!(swap.amount_out() * &den >= swap.amount_in() * &num);
        let next_in = swap.amount_in() + BigUint::from(1u32);
        let next_out = state
            .get_amount_out(next_in.clone(), &dai, &wbtc)
            .unwrap()
            .amount;
        assert!(next_out * &den < next_in * &num);
    }

    /// Zero limit numerator/denominator and negative or non-finite tolerances are rejected with
    /// `InvalidInput`.
    #[test]
    fn query_pool_swap_rejects_zero_limit_numerator_and_invalid_tolerance() {
        use tycho_common::simulation::protocol_sim::Price;

        let state = weth_usdc_state();
        let valid_limit = Price::new(
            BigUint::from(2_990_000_000u64),
            BigUint::from(1_000_000_000_000_000_000u64),
        );
        let cases = [
            (
                "zero numerator",
                Price {
                    numerator: BigUint::ZERO,
                    denominator: BigUint::from(1_000_000_000_000_000_000u64),
                },
                0.0,
            ),
            (
                "zero denominator",
                Price { numerator: BigUint::from(2_990_000_000u64), denominator: BigUint::ZERO },
                0.0,
            ),
            ("negative tolerance", valid_limit.clone(), -0.01),
            ("NaN tolerance", valid_limit.clone(), f64::NAN),
            ("infinite tolerance", valid_limit.clone(), f64::INFINITY),
            ("negative infinite tolerance", valid_limit, f64::NEG_INFINITY),
        ];

        for (label, limit, tolerance) in cases {
            let result = state.query_pool_swap(&QueryPoolSwapParams::new(
                weth(),
                usdc(),
                SwapConstraint::TradeLimitPrice {
                    limit,
                    tolerance,
                    min_amount_in: None,
                    max_amount_in: None,
                },
            ));
            assert!(
                matches!(result, Err(SimulationError::InvalidInput(_, None))),
                "{label} must fail with InvalidInput: {result:?}"
            );
        }
    }

    /// Extreme token decimals producing a non-finite or non-positive ratio are refused.
    #[test]
    fn spot_price_rejects_non_finite_or_non_positive_values() {
        let state = weth_usdc_state();
        let mut huge_base = weth();
        huge_base.decimals = 309;
        let mut huge_quote = usdc();
        huge_quote.decimals = 309;

        assert!(matches!(
            state.spot_price(&huge_base, &usdc()),
            Err(SimulationError::InvalidInput(_, None))
        ));
        assert!(matches!(
            state.spot_price(&weth(), &huge_quote),
            Err(SimulationError::InvalidInput(_, None))
        ));
        assert!(matches!(
            state.spot_price(&huge_base, &huge_quote),
            Err(SimulationError::InvalidInput(_, None))
        ));
    }

    /// A state carrying per-rung gas charges each rung its own measured figure across custody,
    /// own-coins, 1-step and 2-step ranges, preserves per-rung gas on partial results, and skips
    /// step-drop gaps cleanly in `query_pool_swap`.
    #[test]
    fn a_stepped_gas_state_charges_per_rung_gas_and_handles_step_drop_gaps() {
        use std::collections::BTreeMap;

        use crate::pamm::protocols::efficient_prop::steps::{
            RungGas, StepGasClass, StepKey, StepOp, VenueKind,
        };

        let s1 = StepGasClass::OneStep(StepKey {
            op: StepOp::RepayFullAndFree,
            kind: VenueKind::MorphoBlue,
        });
        let s2 = StepGasClass::TwoStep(
            StepKey { op: StepOp::RepayFullAndFree, kind: VenueKind::MorphoBlue },
            StepKey { op: StepOp::BorrowFirst, kind: VenueKind::MorphoBlue },
        );
        let samples = vec![
            (U256::from(100_000_000_000_000_000u64), Some(U256::from(299_000_000u64))),
            (U256::from(200_000_000_000_000_000u64), Some(U256::from(590_000_000u64))),
            (U256::from(400_000_000_000_000_000u64), Some(U256::from(1_160_000_000u64))),
            // Drop right across the 1-step -> 2-step boundary, then higher 2-step run.
            (U256::from(410_000_000_000_000_000u64), Some(U256::from(1_100_000_000u64))),
            (U256::from(500_000_000_000_000_000u64), Some(U256::from(1_350_000_000u64))),
            (U256::from(1_000_000_000_000_000_000u64), Some(U256::from(2_650_000_000u64))),
        ];
        let rung_gas = BTreeMap::from([
            (
                U256::from(100_000_000_000_000_000u64),
                RungGas::Stable { gas: OWN_TOKENS_GAS, class: StepGasClass::OwnCoinsCheapFill },
            ),
            (U256::from(200_000_000_000_000_000u64), RungGas::Stable { gas: ROUTE_GAS, class: s1 }),
            (U256::from(400_000_000_000_000_000u64), RungGas::Stable { gas: ROUTE_GAS, class: s1 }),
            (U256::from(410_000_000_000_000_000u64), RungGas::Stable { gas: 920_000, class: s2 }),
            (U256::from(500_000_000_000_000_000u64), RungGas::Stable { gas: 920_000, class: s2 }),
            (U256::from(1_000_000_000_000_000_000u64), RungGas::Stable { gas: 920_000, class: s2 }),
        ]);
        let bid = Ladder::from_stepped_samples(
            &samples,
            Some(U256::from(200_000_000_000_000_000u64)),
            &rung_gas,
        );
        let state = EfficientPropState { bid, ..weth_usdc_state() };

        // Custody, 1-step, and 2-step charges.
        assert_eq!(
            state
                .get_amount_out(amount(100_000_000_000_000_000), &weth(), &usdc())
                .unwrap()
                .gas,
            amount(OWN_TOKENS_GAS)
        );
        assert_eq!(
            state
                .get_amount_out(amount(300_000_000_000_000_000), &weth(), &usdc())
                .unwrap()
                .gas,
            amount(ROUTE_GAS)
        );
        assert_eq!(
            state
                .get_amount_out(amount(750_000_000_000_000_000), &weth(), &usdc())
                .unwrap()
                .gas,
            amount(920_000)
        );

        // Inside the step-drop gap (0.45 WETH): refuses with the 1-step partial fill & 1-step gas.
        let err = state
            .get_amount_out(amount(450_000_000_000_000_000), &weth(), &usdc())
            .unwrap_err();
        let SimulationError::InvalidInput(msg, Some(partial)) = err else {
            panic!("expected AcrossGasStep partial fill, got {err:?}");
        };
        assert!(msg.contains("step transition"), "{msg}");
        assert_eq!(partial.gas, amount(ROUTE_GAS));

        // Above the largest sample: hands back the 2-step limit with 2-step gas.
        let err = state
            .get_amount_out(amount(2_000_000_000_000_000_000), &weth(), &usdc())
            .unwrap_err();
        let SimulationError::InvalidInput(_, Some(partial)) = err else {
            panic!("expected AboveLargest partial fill, got {err:?}");
        };
        assert_eq!(partial.gas, amount(920_000));

        // `query_pool_swap` skips the step-drop gap cleanly when limit clears only the 1-step run.
        let cleared_one_step = state
            .query_pool_swap(&QueryPoolSwapParams::new(
                weth(),
                usdc(),
                trade_limit(2_800_000_000, 1_000_000_000_000_000_000, None, None),
            ))
            .unwrap();
        assert_eq!(cleared_one_step.amount_in(), &amount(399_960_000_000_000_000));
    }
}
