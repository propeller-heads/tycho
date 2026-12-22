use std::{
    any::Any,
    collections::{BTreeMap, HashMap},
    num::NonZeroU64,
    sync::Arc,
    time::Instant,
};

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

/// What a listing's fill reads besides its operator's word: a gas class, which figures measured on
/// the front's fills would follow.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum FillReads {
    /// Only the word: a WORD or NONE listing of a pair with no asset module.
    Word,
    /// A price source that is not guarded, or an asset-module pair's module.
    Source,
    /// A price print from a guarded source.
    GuardedSource,
}

/// The chain a state's fills land on. A fill on a storage chain (Base, Arbitrum, Robinhood) reads
/// its word from the maker's stored push, one on a builder chain (Ethereum, BNB Chain) consumes
/// the word its maker's update landed in the block, and each chain's tokens and pools cost their
/// own, so no chain's figure stands for another's.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum GasChain {
    Base,
    Ethereum,
    Bnb,
    Arbitrum,
    Robinhood,
}

/// Where a listing's pair sits in its pool, a gas class: the pool settles its hook pair by one
/// route and any other pair by another, and a pair without the pool's asset costs other figures
/// than one with it, and one with it costs by whether the input is the asset.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PairPlace {
    /// The pool's hook pair: its first listing, its base the pool's token 0 and its quote token 1.
    HookPair,
    /// Past the hook pair, the pool's asset (its token 0) the pair's base.
    PastWithAsset,
    /// Past the hook pair, neither of the pair's tokens the pool's asset.
    PastWithoutAsset,
    /// Past the hook pair, the pool's asset the pair's quote.
    PastWithAssetAsQuote,
}

impl PairPlace {
    /// The place of a pair whose base is the pool's token `base_index` and whose quote its token
    /// `quote_index`, as `doorView` gives them.
    pub(super) fn of(base_index: u8, quote_index: u8) -> Self {
        match (base_index, quote_index) {
            (0, 1) => Self::HookPair,
            (0, _) => Self::PastWithAsset,
            (_, 0) => Self::PastWithAssetAsQuote,
            _ => Self::PastWithoutAsset,
        }
    }
}

/// On-chain `poolCodeVersion()` answered by the current pool build (`FLAMM.sol`).
#[cfg(test)]
pub(super) const POOL_CODE_VERSION_CURRENT: u32 = 5;

/// Direct-fill class gas for one `(poolCodeVersion(), GasChain, PairPlace)` entry,
/// measured on a fork through `PropAMMExecutor`.
pub(super) type ClassGasEntry = (u32, GasChain, PairPlace, DirectionGas);

/// Measured direct-fill class gas keyed on the listing pool's on-chain `poolCodeVersion()`.
///
/// One class is measured, a pool of version 5's hook pair on Ethereum, through the deployed
/// `PropAMMExecutor` on a fork of block 26,685,860 holding the front at implementation
/// `0x846F1436b049bbA0631B8CE17F9FDb7d47468a26`: the least first fill of a listing that reads a
/// price print (one that reads none costs less) of wstETH/WETH, on a pool with no safety hook,
/// 0.2 wstETH or 0.25 WETH in, paid from the pool's custody, each its own transaction. Any
/// missing, unknown, or unmeasured `(poolCodeVersion(), GasChain, PairPlace)` fails closed
/// (`None`): sent direct, a listing is served only where its caller names its gas
/// ([`EfficientPropFeedBuilder::credit_listing`]) or its class's
/// ([`EfficientPropFeedBuilder::class_gas`], which a row here overrides); on Ethereum, through
/// the fallback router, it is charged that path's figure (`FALLBACK_SWAP_GAS`).
///
/// [`EfficientPropFeedBuilder::credit_listing`]:
/// crate::pamm::protocols::efficient_prop::EfficientPropFeedBuilder::credit_listing
/// [`EfficientPropFeedBuilder::class_gas`]:
/// crate::pamm::protocols::efficient_prop::EfficientPropFeedBuilder::class_gas
pub(super) const CLASS_GAS_TABLE: &[ClassGasEntry] = &[(
    5,
    GasChain::Ethereum,
    PairPlace::HookPair,
    DirectionGas { sell_base: measured(109_596), buy_base: measured(107_457) },
)];

/// A measured figure as the table holds it.
const fn measured(gas: u64) -> NonZeroU64 {
    match NonZeroU64::new(gas) {
        Some(gas) => gas,
        None => panic!("a measured figure is above zero"),
    }
}

/// Looks up direct-fill class gas in `table` for `pool_code_version`, `chain`, and `pair`: its
/// first row of the class. Fails closed (`None`) for `None`, unknown versions, and unmeasured
/// classes.
pub(super) fn class_gas_in(
    table: &[ClassGasEntry],
    pool_code_version: Option<u32>,
    chain: GasChain,
    pair: PairPlace,
) -> Option<DirectionGas> {
    let version = pool_code_version?;
    table
        .iter()
        .find(|&&(entry_version, entry_chain, entry_pair, _)| {
            entry_version == version && entry_chain == chain && entry_pair == pair
        })
        .map(|&(_, _, _, gas)| gas)
}

/// The gas of a credit listing on a pool of one `poolCodeVersion()`, on one chain, whose lender
/// is of one kind (`venueInfo(uint8)`'s `kind`).
pub(super) type CreditGasEntry = (u32, GasChain, u8, CreditGas);

/// The measured gas of the credit listings a caller names none for, by their pools' lenders
/// ([`credit_gas_by_lender`]): the least first fill the pool pays from its own tokens, the least
/// through that lender in a block where nobody has touched it yet, and the dearest before refunds
/// and a fifth of it, rounded up to 25,000, whichever token is sold. The figures were measured on
/// a pool's hook pair; a pair past it needs its own entry
/// ([`EfficientPropFeedBuilder::credit_listing`]). Each is from a fork, of a listing of credit
/// mode 2 on a pool with no safety hook, each fill its own transaction:
///
/// - Ethereum, Morpho Blue (kind 0): a listing of wstETH/WETH that reads a price print (one that
///   reads none costs less), the front at implementation
///   `0x846F1436b049bbA0631B8CE17F9FDb7d47468a26`. The custody fill is of block 26,685,860, through
///   the deployed `PropAMMExecutor`; the routed ones are of block 26,685,400, the front upgraded to
///   that implementation on the fork, through this repository's `PropAMMExecutor`. The least route
///   repays the whole debt, the pool holding some WETH; the dearest fill, 672,392, is a first
///   borrow on a listing with a spread that switches the pool's fee token, its receiver holding
///   none of the token it buys.
/// - BNB Chain, Venus (kind 2): at block 140,838,285, through this repository's `PropAMMExecutor`,
///   which is not deployed there yet, the front at implementation
///   `0xb7F96016603788C16ed05E580B7c32B98a9e0ae5`, a listing of USDT/USDC that reads no print. The
///   least route repays part of the debt; the dearest fill, 2,305,335, is a first borrow that also
///   makes both Venus markets' reserve payouts.
///
/// [`EfficientPropFeedBuilder::credit_listing`]:
/// crate::pamm::protocols::efficient_prop::EfficientPropFeedBuilder::credit_listing
pub(super) const CREDIT_GAS_TABLE: &[CreditGasEntry] = &[
    (5, GasChain::Ethereum, 0, either_way(120_439, 477_872, 825_000)),
    (5, GasChain::Bnb, 2, either_way(110_950, 1_384_647, 2_775_000)),
];

/// Measured credit gas as the table holds it, each charge one figure for both directions.
const fn either_way(custody: u64, route: u64, most_before_refunds: u64) -> CreditGas {
    let (custody, route) = (measured(custody), measured(route));
    CreditGas {
        custody: DirectionGas { sell_base: custody, buy_base: custody },
        route: Some(DirectionGas { sell_base: route, buy_base: route }),
        most_before_refunds: Some(measured(most_before_refunds)),
    }
}

/// What a credit listing its caller named no gas for is charged on a pool of code version
/// `version`, by the kinds of the `lenders` to its pair: `rows` are its chain's figures, by version
/// and kind, and `hooks_gas` the most its pool's safety hooks add, charged on top of each.
///
/// A fill its pool's custody pays is charged the version's least; a routed one its lenders' least,
/// since the front's plan does not say which of them it draws on; and the dearest fill is the
/// most of theirs. With no lender, or one `rows` has no figures of, neither of the last two is
/// named, so its custody sizes are quoted alone. `None` where `rows` has none of the version.
pub(super) fn credit_gas_by_lender(
    rows: &BTreeMap<(u32, u8), CreditGas>,
    version: u32,
    lenders: &[u8],
    hooks_gas: u64,
) -> Option<CreditGas> {
    let custody = rows
        .iter()
        .filter(|((of, _), _)| *of == version)
        .map(|(_, row)| row.custody)
        .reduce(DirectionGas::least)?;
    let lenders: Vec<_> = lenders
        .iter()
        .map(|kind| rows.get(&(version, *kind)))
        .collect::<Option<_>>()
        .unwrap_or_default();
    let route = lenders
        .iter()
        .map(|row| row.route)
        .reduce(|a, b| Some(a?.least(b?)));
    let most = lenders
        .iter()
        .map(|row| row.most_before_refunds)
        .reduce(|a, b| Some(a?.max(b?)));
    Some(CreditGas {
        custody: custody.plus(hooks_gas),
        route: route
            .flatten()
            .map(|route| route.plus(hooks_gas)),
        most_before_refunds: most
            .flatten()
            .map(|most| most.saturating_add(hooks_gas)),
    })
}

/// One gas figure each direction: selling base for quote, and buying base with quote.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DirectionGas {
    /// Gas charged for a fill selling the listing's base token for its quote token.
    pub sell_base: NonZeroU64,
    /// Gas charged for a fill buying the listing's base token with its quote token.
    pub buy_base: NonZeroU64,
}

impl DirectionGas {
    /// Each figure with `gas` more.
    pub(super) fn plus(self, gas: u64) -> Self {
        Self {
            sell_base: self.sell_base.saturating_add(gas),
            buy_base: self.buy_base.saturating_add(gas),
        }
    }

    /// The lesser of the two each direction.
    fn least(self, other: Self) -> Self {
        Self {
            sell_base: self.sell_base.min(other.sell_base),
            buy_base: self.buy_base.min(other.buy_base),
        }
    }

    fn of(&self, direction: SwapDirection) -> u64 {
        match direction {
            SwapDirection::BaseToQuote => self.sell_base.get(),
            SwapDirection::QuoteToBase => self.buy_base.get(),
        }
    }
}

/// What a custody fill spends more where its pool holds none of the token the fill pays into it:
/// the token writes the pool's balance from zero (22,100 gas for a first write of a cold slot,
/// against the 5,000 of a later one), and the balance stays, so no refund comes back. Measured on
/// Ethereum on 24 Nov, the same fill with the pool holding none and some: 17,068 on a custody
/// fill buying wstETH with WETH, 17,100 on one selling wstETH for USDC, and 16,964 the least seen.
/// Every measured figure is of a pool holding some of both tokens; a read that finds it holding
/// none of a custody fill's input adds this, so that the sum is never over what such a fill
/// spends. A routed fill is charged nothing more: where the token it borrows passes through a
/// pool holding none of it, the balance is written from zero and cleared again, and the refund
/// gives all but about 1,900 back (a routed sale of the first pool's wstETH/WETH listing: 17,028
/// more before refunds, 15,100 more refunded); a routed buy whose input stays in such a pool
/// spends about 17,100 to 18,500 more than it is charged. The write and the clear are priced by
/// the storage rules Base, BNB Chain, Arbitrum and Robinhood share with Ethereum (EIP-2929 and
/// EIP-3529), so it is added on every chain.
pub(super) const FIRST_BALANCE_WRITE_GAS: u64 = 16_964;

/// What the largest size a side's custody fills may earn back beyond its class's refund: where
/// that fill takes the pool's whole balance of the output, the balance is cleared, and each slot
/// cleared refunds 4,800. Measured on Ethereum on 24 Nov on the two served samples that emptied
/// their pool: 4,800 (a wstETH/WETH buy taking the pool's last wstETH) and 9,600 (a wstETH/USDC
/// sale taking its last USDC). The state takes the larger off the charge of each side's largest
/// custody size alone, whether or not that fill empties the pool, so that no charge is over what
/// such a fill costs its transaction; a size under it leaves a balance and earns nothing more.
/// Taken off on every chain, as [`FIRST_BALANCE_WRITE_GAS`] is added.
pub(super) const LAST_CUSTODY_FILL_REFUND: u64 = 9_600;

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
/// work: [`FALLBACK_SWAP_GAS`] and [`GasOutlook::expected`] are stated less it.
pub(super) const FALLBACK_ROUTER_OVERHEAD_GAS: u64 = 40_000;

/// What tycho-execution's gas estimator adds beside [`FALLBACK_ROUTER_OVERHEAD_GAS`] for the
/// router's quote of a Uniswap V2 pair to fall back on (`fallback_quote_gas`), the least of the
/// fallback protocols measured: [`FALLBACK_SWAP_GAS`] and [`GasOutlook::expected`] are stated
/// less it or [`FALLBACK_V3_QUOTE_GAS`].
pub(super) const FALLBACK_V2_QUOTE_GAS: u64 = 8_000;

/// The same for a Uniswap V3 pool on Ethereum, which the router quotes through its static quoter.
pub(super) const FALLBACK_V3_QUOTE_GAS: u64 = 30_000;

/// What a fill at the door spends more through the fallback router than sent direct, the least
/// and the most measured: the router's quotes of the door and of the pool, and its own work (see
/// [`FALLBACK_SWAP_GAS`]).
pub(super) const FALLBACK_DOOR_FILL_EXTRA_GAS: (u64, u64) = (48_794, 74_415);

/// The front implementations [`FALLBACK_SWAP_GAS`], [`FALLBACK_DOOR_FILL_EXTRA_GAS`],
/// [`FIRST_BALANCE_WRITE_GAS`], [`LAST_CUSTODY_FILL_REFUND`] and [`CUSTODY_FILL_REFUND`] were
/// measured on, through the fallback executor and router tycho-execution's config names now.
/// Empty: those figures are of the earlier build, through an executor and a router config has
/// replaced, and none was measured on the front this integration reads. A feed through the
/// fallback router builds only for a deployment whose implementations are all listed here, so add
/// one with figures measured on that build through the configured executor and router, not
/// before.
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

/// What a custody fill's call uses before its transaction ends beyond what it costs it: the
/// refund counter of every custody fill traced, the router's transfer writing the door's balance
/// of the input from zero and the fill clearing it.
pub(super) const CUSTODY_FILL_REFUND: u64 = 19_900;

/// What a listing's fills were measured to cost beside the charge of each swap, published with
/// its book (`expected_gas`, `gas_limit_addition`). A charge is a floor: never above what the
/// fill costs its transaction, so on the fallback path it is the cheaper branch's. These two say
/// what to rank and to size by, and each is left out where no figure measured on the listing
/// states it: a figure is neither under nor over what was measured, on any chain.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct GasOutlook {
    /// What a fill the pool's custody pays is measured to cost its transaction, in the charge's
    /// own terms (beside what tycho-execution's estimator adds): the dearer direction's. Sent
    /// direct that is the charge of that direction. Through the fallback router it is at least
    /// that fill and the least of the router's additions, less the least the estimator adds
    /// ([`FALLBACK_ROUTER_OVERHEAD_GAS`] and [`FALLBACK_V2_QUOTE_GAS`]), so that with what it adds
    /// on either kind of pool measured it stays within the door fills measured through the
    /// router. `None` on a listing with a credit mode sent direct,
    /// whose routed fills cost several times a custody fill (each swap's charge is its own
    /// path's figure), and through the fallback router for a listing with no figure of its own.
    pub expected: Option<u64>,
    /// What one swap's call adds to a transaction's gas limit: the dearest fill the listing has a
    /// figure for, before refunds, what an empty receiver adds ([`RECEIVER_FIRST_WRITE_GAS`]), and
    /// a quarter on top of both, the headroom the calls' forwarding needs (see the module doc of
    /// `efficient_prop`, Gas). That fill, sent direct: the custody fill and its refund, or the
    /// dearest fill the listing's gas names where that is more
    /// ([`CreditGas::most_before_refunds`]); on a listing with a credit mode, that dearest fill
    /// alone, whatever the size and whether or not its book serves a routed size, and `None` where
    /// its gas names none. Through the fallback router: the same fill as sent direct and the most
    /// of the router's additions, `None` for a listing with no figure of its own, and nothing in
    /// it for the pool a solver names to fall back on.
    pub limit: Option<u64>,
}

/// The most a fill spends beyond its figure where its receiver holds none of the output, as the
/// Tycho router does: the token writes the receiver's balance from zero for 20,000, and 2,100
/// more where nothing in the transaction has read that slot, as on a solver's own call of the
/// door, against the 2,900 every figure counts for a receiver that held some and was read. The
/// feed can't know the receiver, so each gas limit counts it, and no charge does. A token that
/// writes more than its balance for a new holder needs its dearest fill measured with a receiver
/// holding none ([`CreditGas::most_before_refunds`]).
const RECEIVER_FIRST_WRITE_GAS: u64 = 20_000 + 2_100 - 2_900;

/// The gas limit of a fill using `gas` before refunds: that, [`RECEIVER_FIRST_WRITE_GAS`] and a
/// quarter on top of both, rounded up.
const fn with_headroom(gas: u64) -> u64 {
    let gas = gas.saturating_add(RECEIVER_FIRST_WRITE_GAS);
    gas.saturating_add(gas.div_ceil(4))
}

/// The gas a credit listing's fills are charged, measured on that listing's own pool, or on one
/// that borrows from the same lender ([`EfficientPropFeedBuilder::class_credit_gas`]): one figure
/// for a fill its pool's custody fills, and one for a fill through the pool's credit route, each
/// direction. Measure each with real transactions through the chain's `PropAMMExecutor`, as the
/// Ethereum figures were (the gas of the executor's `swap` frame, the door's `swap` call and
/// what it calls, not the router call and not the transaction, less the refund its transaction
/// earns as a single fill, read from a trace of that transaction), on the chain the listing is
/// served on: a custody fill of each side, and a routed one of each side, each on a pool holding
/// some of both tokens (`FIRST_BALANCE_WRITE_GAS` is added to a custody fill where it holds none
/// of the input). On the first Ethereum pool's wstETH/WETH listing (credit mode 2, Morpho Blue,
/// measured 24 Nov on a fork of the deployed contracts): custody 117,990 selling wstETH and 113,508
/// buying it (137,890 and 133,408 before a refund of 19,900), route 824,095 and 932,904 (908,514
/// and 1,017,323 before refunds of 84,400, each less 19 for the difference between the two meters
/// used). Each is the least seen over the states run: no loan and a loan open, the pool holding
/// none of the borrowed token (925,553 to 925,593 before a refund of 99,500) and some of it, a
/// route the pool's custody covers in part, which is the cheapest. A purchase of wstETH past
/// custody repays what the pool owes in WETH: owing, it spends 1,045,623 (1,134,823 before a
/// refund of 89,200) up to the debt; owing nothing, the door refuses it (`NotEnoughDepth` in the
/// fill) but for the first 0.0104 wstETH past custody (951,411), and the feed quotes only the
/// sizes the door answers. Name the least figure
/// measured: a charge is never to be over what a first fill in a fresh block pays, and where a
/// pool's route may draw at more than one lender, the cheaper lender's figure. Measure again
/// when the pool's settings change: a route spends less after some of them. A solver's gas
/// limit is another matter: it is sized from the gas before refunds (about 0.93M selling and
/// 1.04M to 1.13M buying on that listing) and must cover the route on any listing that has one:
/// a size sampled inside custody fills through the route where another fill takes the pool's
/// balance first, at several times the gas. A route also spends what its own pool adds (a third
/// token, a rate ceiling or a pair cap on the lender), which figures measured on one pool leave
/// out of another's charge. In credit mode 2, a pool past its first borrow
/// routes every bid until a flush proves it debt-free, so its bids cost the route's figure for most
/// of its life. In mode 3 every size the pool's switches let route is routed, those its custody
/// fills whole too, which draw nothing at the lender: name a mode 3 listing's route figures from
/// a routed fill its custody covers whole, so that no size is charged above its fill. A fill
/// that borrows or repays then spends more than it is charged, as the next lines say.
/// One route figure a side stands for every path the route takes (a borrow, a repay, the pool's
/// first borrow): a dearer path is under-charged, which the figure's measurement states.
///
/// [`EfficientPropFeedBuilder::class_credit_gas`]:
/// crate::pamm::protocols::efficient_prop::EfficientPropFeedBuilder::class_credit_gas
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreditGas {
    /// Gas charged for a fill paid from the pool's custody, each direction.
    pub custody: DirectionGas,
    /// Gas charged for a fill routed through the pool's credit route, each direction, or `None`
    /// where none was measured, as none can be while the listing's credit path is off. A listing
    /// with a credit mode is then quoted only the sizes the front's plan pays from its pool's
    /// balance at every moment sampled, and nothing from the first routed size up. Such a size
    /// may still route when it lands, where the balance falls first: with the credit path off
    /// that fill reverts, and with it on it costs more than it was charged. A listing in no
    /// credit mode is never charged this pair.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub route: Option<DirectionGas>,
    /// The dearest fill measured on the listing, before refunds: what its call used on the
    /// dearest path and pool state seen, either direction (on the first pool's listing
    /// 1,134,823, a purchase repaying what the pool owes). The charges are the least figures; a
    /// gas limit is sized from this one, so the book of a listing with a credit mode names a
    /// limit (`gas_limit_addition`) only where its gas names it, and the book of a listing in no
    /// credit mode sizes its limit from it where it is over the custody fill and its refund.
    /// Measure it with a receiver holding some of the output, whose first balance each limit adds,
    /// or, for a token that writes more than that balance for a new holder, one holding none.
    /// Never under the dearest of the charges named and the least refund
    /// (`Self::least_before_refunds`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub most_before_refunds: Option<NonZeroU64>,
}

impl CreditGas {
    /// The dearest of the charges named.
    pub(super) fn dearest_charge(&self) -> u64 {
        [Some(self.custody), self.route]
            .into_iter()
            .flatten()
            .flat_map(|pair| [pair.sell_base, pair.buy_base])
            .max()
            .map_or(0, NonZeroU64::get)
    }

    /// The least a fill before refunds can be named: the dearest of the charges named, and the
    /// 19,900 every fill traced is refunded ([`CUSTODY_FILL_REFUND`]; a routed fill is refunded
    /// more). A charge is net of its refund, so no fill before refunds is under this.
    pub(super) fn least_before_refunds(&self) -> u64 {
        self.dearest_charge()
            .saturating_add(CUSTODY_FILL_REFUND)
    }

    /// The dearest fill before refunds this gas names, where it names one that can be one: none
    /// where the figure is under [`Self::least_before_refunds`], which the text form refuses and
    /// a value built in code or read from JSON may still hold.
    fn dearest_before_refunds(&self) -> Option<u64> {
        self.most_before_refunds
            .map(NonZeroU64::get)
            .filter(|most| *most >= self.least_before_refunds())
    }
}

impl std::str::FromStr for CreditGas {
    type Err = String;

    /// Reads `custody sell:custody buy:route sell:route buy`, four gas figures above zero: a
    /// custody fill selling base and buying it, then a routed fill selling base and buying it.
    /// A route never measured is `-` in both its places, never a zero ([`Self::route`]). A
    /// fifth, where given, is the dearest fill measured on the listing before refunds
    /// ([`Self::most_before_refunds`]), refused where it is under the dearest of the charges
    /// named and the 19,900 every fill is refunded: a charge is net of its refund.
    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let figures: Vec<_> = text.split(':').map(str::trim).collect();
        let (custody, route, most) = match figures[..] {
            [sell, buy, route_sell, route_buy] => ((sell, buy), (route_sell, route_buy), None),
            [sell, buy, route_sell, route_buy, most] => {
                ((sell, buy), (route_sell, route_buy), Some(most))
            }
            _ => {
                return Err(format!(
                    "{text} is not four gas figures, custody sell:custody buy:route sell:route \
                     buy, or five with the dearest fill before refunds"
                ))
            }
        };
        let figure = |figure: &str| {
            figure
                .parse::<NonZeroU64>()
                .map_err(|e| format!("{figure} is not a gas figure above zero: {e}"))
        };
        let pair = |(sell, buy): (&str, &str)| -> Result<DirectionGas, String> {
            Ok(DirectionGas { sell_base: figure(sell)?, buy_base: figure(buy)? })
        };
        let gas = Self {
            custody: pair(custody)?,
            route: if route == ("-", "-") { None } else { Some(pair(route)?) },
            most_before_refunds: most.map(figure).transpose()?,
        };
        let least = gas.least_before_refunds();
        match gas.most_before_refunds {
            Some(most) if most.get() < least => Err(format!(
                "{most} is under {least}, the dearest of the four charges and the \
                 {CUSTODY_FILL_REFUND} every fill is refunded, so it is not the dearest fill \
                 before refunds"
            )),
            _ => Ok(gas),
        }
    }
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

/// A deadline already past, which a state read back from a payload without one is given: a side
/// whose deadline is unknown refuses every quote.
#[expect(clippy::unnecessary_wraps, reason = "the shape serde's `default` takes")]
fn lapsed() -> Option<Deadline> {
    Some(Deadline { at: Instant::now(), unix_ms: 0 })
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

/// The block a book on a chain whose builders land makers' updates (Ethereum, BNB Chain) was
/// priced for, and the overrides its doors were asked under there. A consumer that simulates a
/// swap of the book meets the context its quotes were read in by running it in this block's
/// context (its number and time, as a block override), on the state after the block before it,
/// under this state override: on the mined head alone, without them, the door refuses (`NoWord`)
/// or fills at another block's word.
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
    /// The state override the doors were asked under: per account its `stateDiff`, and a
    /// `balance` and `nonce` where the builder's state map named them.
    pub state_override: StateOverride,
}

/// One listing door as the door quoted it at one block: its pair, and each side's quotes at the
/// sizes sampled.
///
/// Quotes exactly what the door quoted at a sampled size and the chord between two neighbouring
/// sizes, rounded down; it refuses sizes below the smallest sampled or above the largest, the
/// most the listing filled. A fill is the door's all or nothing, so the state after a swap quotes
/// nothing: the listing's next quote depends on how the fill moved the front, which was not
/// sampled. On a credit listing it quotes nothing between the largest size its pool's custody
/// fills and the smallest its credit route was sampled at, and charges each fill the configured
/// gas of its path ([`CreditGas`]).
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
    /// What a fill reads besides the word, a gas class.
    pub(super) reads: FillReads,
    /// Where the listing's pair sits in its pool, a gas class.
    pub(super) pair: PairPlace,
    /// The chain the listing's fills land on.
    pub(super) gas_chain: GasChain,
    /// The listing pool's on-chain `poolCodeVersion()`, which its class gas is keyed on
    /// ([`class_gas_in`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) pool_code_version: Option<u32>,
    /// The gas named for the listing's fills, else its class's, which every swap of it is charged
    /// by the path its size takes (on a credit listing, required). Absent from the serialized
    /// state of a listing with neither.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) credit: Option<CreditGas>,
    /// Whether the listing's pool held none of the base token when the listing was read, and so
    /// a custody fill paying it in is charged [`FIRST_BALANCE_WRITE_GAS`] more. Absent from the
    /// serialized state where it held some.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(super) pool_lacks_base: bool,
    /// The same for the quote token.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(super) pool_lacks_quote: bool,
    /// Whether the state's component settles through Tycho's fallback router, and so every swap
    /// is charged [`FALLBACK_SWAP_GAS`]. Absent from the serialized state where it does not.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(super) through_fallback: bool,
    /// From when the bid refuses every quote: the last moment a route priced from it can be sent
    /// and still land while the price print it read lives, where that is sooner than the book's
    /// life. `None` where the side quotes for as long as the book is served. Serialized as its
    /// Unix milliseconds and read back against the wall clock, so a state read back refuses from
    /// the same moment, give or take how far the reader's wall clock is off the writer's; a
    /// payload without the field reads as already lapsed, never as no deadline.
    #[serde(default = "lapsed", with = "until_ms")]
    pub(super) bid_until: Option<Deadline>,
    /// The same for the ask.
    #[serde(default = "lapsed", with = "until_ms")]
    pub(super) ask_until: Option<Deadline>,
    /// On a chain whose builders land makers' updates, the block the state was priced for and
    /// the overrides its doors were asked under there ([`PricedBlock`]), shared by every state of
    /// one read. Absent from the serialized state elsewhere.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[debug(skip)]
    pub(super) priced_block: Option<Arc<PricedBlock>>,
}

impl EfficientPropState {
    #[expect(clippy::too_many_arguments, reason = "one argument per field the feed reads")]
    pub(super) fn new(
        base_token: Token,
        quote_token: Token,
        door: Bytes,
        bid: Ladder,
        ask: Ladder,
        reads: FillReads,
        pair: PairPlace,
        gas_chain: GasChain,
        credit: Option<CreditGas>,
    ) -> Self {
        Self {
            base_token,
            quote_token,
            door,
            bid,
            ask,
            reads,
            pair,
            gas_chain,
            pool_code_version: None,
            credit,
            pool_lacks_base: false,
            pool_lacks_quote: false,
            through_fallback: false,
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

    /// The block the state was priced for and the overrides its doors were asked under, on a
    /// chain whose builders land makers' updates (Ethereum, BNB Chain); `None` on storage-lane
    /// chains (Base, Arbitrum, Robinhood), whose doors are read at the node's latest block as it
    /// stands.
    pub fn priced_block(&self) -> Option<&PricedBlock> {
        self.priced_block.as_deref()
    }

    /// This state, of a pool answering `pool_code_version` to `poolCodeVersion()`.
    pub(super) fn with_pool_code_version(mut self, pool_code_version: Option<u32>) -> Self {
        self.pool_code_version = pool_code_version;
        self
    }

    /// This state, charging a custody fill that pays in a token its pool holds none of
    /// [`FIRST_BALANCE_WRITE_GAS`] more: `base` and `quote` are whether the pool held none of each
    /// when the listing was read.
    pub(super) fn with_pool_lacking(mut self, base: bool, quote: bool) -> Self {
        self.pool_lacks_base = base;
        self.pool_lacks_quote = quote;
        self
    }

    /// This state, charged as a component settling through Tycho's fallback router where
    /// `through_fallback`.
    pub(super) fn with_fallback_router(mut self, through_fallback: bool) -> Self {
        self.through_fallback = through_fallback;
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

    /// Whether every fill of this state has a figure to be charged: a feed serves no state
    /// without one.
    pub(super) fn has_gas(&self) -> bool {
        self.through_fallback || self.credit.is_some()
    }

    /// The gas charged for a swap of `amount` in `direction` whose fill takes `path`, less
    /// [`LAST_CUSTODY_FILL_REFUND`] at the side's largest custody size: through the fallback
    /// router [`FALLBACK_SWAP_GAS`], else the listing's configured figure for that path. Fails for
    /// a fill with no figure, which no feed makes: a state with no gas named.
    fn gas(
        &self,
        direction: SwapDirection,
        path: FillPath,
        amount: U256,
    ) -> Result<BigUint, SimulationError> {
        if self.through_fallback {
            return Ok(BigUint::from(FALLBACK_SWAP_GAS));
        }
        let Some(gas) = self.door_fill_gas(direction, path) else {
            return Err(SimulationError::FatalError(match path {
                FillPath::Custody => "an Efficient PropAMM listing's state has no gas named to \
                                      charge it"
                    .into(),
                FillPath::Route => "an Efficient PropAMM side fills through a credit route, but \
                                    its state has no credit gas to charge it"
                    .into(),
            }));
        };
        // The largest size custody fills may take the pool's whole balance of the output, which
        // clears it and earns the transaction more back (every figure is net of refunds).
        let cleared = if path == FillPath::Custody &&
            self.side(direction)
                .is_custody_most(amount)
        {
            LAST_CUSTODY_FILL_REFUND
        } else {
            0
        };
        Ok(BigUint::from(gas.saturating_sub(cleared)))
    }

    /// What a fill at the door in `direction` taking `path` costs its transaction sent direct:
    /// the listing's figure for that path, and [`FIRST_BALANCE_WRITE_GAS`] where a custody fill
    /// pays into a pool holding none of its input. `None` for a fill with no figure.
    fn door_fill_gas(&self, direction: SwapDirection, path: FillPath) -> Option<u64> {
        let gas = match path {
            FillPath::Custody => self.credit?.custody.of(direction),
            FillPath::Route => self.credit?.route?.of(direction),
        };
        // A fill inside custody pays its input into the pool, where it stays. A routed one moves
        // its tokens through the pool: a balance written from zero is cleared again and most of
        // the write is refunded, so nothing is added.
        let first_writes = match (path, direction) {
            (FillPath::Custody, SwapDirection::BaseToQuote) => u64::from(self.pool_lacks_base),
            (FillPath::Custody, SwapDirection::QuoteToBase) => u64::from(self.pool_lacks_quote),
            (FillPath::Route, _) => 0,
        };
        Some(gas.saturating_add(first_writes.saturating_mul(FIRST_BALANCE_WRITE_GAS)))
    }

    /// What the listing's fills were measured to cost beside each swap's charge
    /// ([`GasOutlook`]), on a listing with a credit mode where `credit_mode`, whether or not
    /// this book serves a routed size: the front sends a size sampled inside custody through the
    /// pool's credit route too, where another fill takes the pool's balance first. Neither
    /// figure for a listing with no gas named, its own or its class's.
    pub(super) fn gas_outlook(&self, credit_mode: bool) -> GasOutlook {
        let Some(custody) = [SwapDirection::BaseToQuote, SwapDirection::QuoteToBase]
            .into_iter()
            .filter_map(|direction| self.door_fill_gas(direction, FillPath::Custody))
            .max()
        else {
            return GasOutlook::default();
        };
        // A custody fill before its refund, and the dearest fill the listing's gas names where
        // it names one: the larger, since the custody figure counts a first write into a pool
        // holding none of the input and the named one is measured on the pool as it stood.
        let custody_fill = custody.saturating_add(CUSTODY_FILL_REFUND);
        let named = self
            .credit
            .and_then(|credit| credit.dearest_before_refunds())
            .map(|named| named.max(custody_fill));
        if self.through_fallback {
            let (least, most) = FALLBACK_DOOR_FILL_EXTRA_GAS;
            return GasOutlook {
                expected: Some(
                    custody
                        .saturating_add(least)
                        .saturating_sub(FALLBACK_ROUTER_OVERHEAD_GAS)
                        .saturating_sub(FALLBACK_V2_QUOTE_GAS),
                ),
                limit: Some(with_headroom(
                    named
                        .unwrap_or(custody_fill)
                        .saturating_add(most),
                )),
            };
        }
        if credit_mode {
            // The custody figure is a seventh of what a routed fill costs, and the route's
            // charges are the least seen: neither sizes this book. Its limit is the dearest fill
            // measured on the listing where its gas names one, and nothing where it names none
            // or names less than a fill before refunds can be.
            return GasOutlook { expected: None, limit: named.map(with_headroom) };
        }
        // A listing in no credit mode fills from custody alone. Its gas may still name a dearer
        // fill than the custody figure and the refund (a stock token's module, whose reads cost
        // what its token's state costs), and the limit is then sized from that one.
        GasOutlook {
            expected: Some(custody),
            limit: Some(with_headroom(named.unwrap_or(custody_fill))),
        }
    }

    /// The fill handed back beside a refusal, `amount` for `output`, at the gas of its `path`:
    /// none where the ladder has nothing to hand back, an output of zero.
    fn handed_back(
        &self,
        direction: SwapDirection,
        amount: U256,
        output: U256,
        path: FillPath,
    ) -> Result<Option<GetAmountOutResult>, SimulationError> {
        if output.is_zero() {
            return Ok(None);
        }
        Ok(Some(GetAmountOutResult::new(
            u256_to_biguint(output),
            self.gas(direction, path, amount)?,
            Box::new(self.spent()),
        )))
    }

    /// The state after a fill: the same pair, quoting nothing.
    fn spent(&self) -> Self {
        let empty = || Ladder::from_samples(&[], None);
        Self { bid: empty(), ask: empty(), ..self.clone() }
    }

    /// Finds the largest integer `amount_in` in `[lo, hi]` whose quote clears
    /// `amount_out * limit_den >= amount_in * limit_num`, using monotone snap-down and tooth-peak
    /// bisection so integer-floor sawtooth troughs neither cause false misses nor stop early on an
    /// interior tooth edge.
    fn find_largest_clearing_in_span(
        &self,
        lo: &BigUint,
        hi: BigUint,
        tokens: (&Token, &Token),
        limit: (&BigUint, &BigUint),
    ) -> Result<Option<PoolSwap>, SimulationError> {
        let (token_in, token_out) = tokens;
        let (limit_num, limit_den) = limit;
        let clears = |amount_in: &BigUint, amount_out: &BigUint| {
            amount_out * limit_den >= amount_in * limit_num
        };
        let snap = |amount_out: &BigUint| (amount_out * limit_den) / limit_num;
        let one = BigUint::from(1u32);

        let hi_quote = self.get_amount_out(hi.clone(), token_in, token_out)?;
        if clears(&hi, &hi_quote.amount) {
            return Ok(Some(PoolSwap::new(hi, hi_quote.amount, hi_quote.new_state, None)));
        }
        if lo == &hi {
            return Ok(None);
        }

        // Monotone snap-down: for any non-clearing `x` with output `y`, no `z` in
        // `(floor(y * D / N), x]` can clear because `y(z) <= y` implies `y(z) * D < z * N`. If the
        // snapped input clears, it is the proven maximum in `[lo, hi]`; two steps cover both
        // sawtooth chords (1 step) and flat-span endpoint jumps (2 steps).
        let mut upper = hi;
        let mut upper_quote = hi_quote;
        for _ in 0..2 {
            let snapped = snap(&upper_quote.amount);
            if &snapped < lo {
                return Ok(None);
            }
            if snapped >= upper {
                break;
            }
            let snapped_quote = self.get_amount_out(snapped.clone(), token_in, token_out)?;
            if clears(&snapped, &snapped_quote.amount) {
                return Ok(Some(PoolSwap::new(
                    snapped,
                    snapped_quote.amount,
                    snapped_quote.new_state,
                    None,
                )));
            }
            upper = snapped;
            upper_quote = snapped_quote;
        }
        if &upper == lo || &snap(&upper_quote.amount) < lo {
            return Ok(None);
        }

        let lo_quote = self.get_amount_out(lo.clone(), token_in, token_out)?;
        let lo_out = lo_quote.amount.clone();
        let mut best =
            if clears(lo, &lo_quote.amount) { Some((lo.clone(), lo_quote)) } else { None };
        if best.is_none() && lo_out == upper_quote.amount {
            return Ok(None);
        }

        // Tooth-peak bisection decouples `best` from `[search_lo, search_hi]`: when `mid` falls in
        // a floor trough whose tooth peak `snap(y(mid))` clears, we record that peak and advance
        // `search_lo` so higher clearing teeth are not discarded.
        let mut search_lo = lo.clone();
        let mut search_hi = upper.clone();
        while &search_hi - &search_lo > one {
            let mid = (&search_lo + &search_hi) / 2u32;
            let mid_quote = self.get_amount_out(mid.clone(), token_in, token_out)?;
            if clears(&mid, &mid_quote.amount) {
                record_best(&mut best, mid.clone(), mid_quote);
                search_lo = mid;
                continue;
            }
            let snapped = snap(&mid_quote.amount);
            if &snapped < lo {
                if mid_quote.amount == lo_out && (&lo_out + &one) * limit_den >= &mid * limit_num {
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
            let snapped_quote = self.get_amount_out(snapped.clone(), token_in, token_out)?;
            if clears(&snapped, &snapped_quote.amount) {
                record_best(&mut best, snapped, snapped_quote);
                search_lo = mid;
            } else {
                search_hi = snapped.max(search_lo.clone());
            }
        }

        self.probe_higher_teeth(&mut best, (lo, &upper), lo_out, tokens, limit)?;
        Ok(best.map(|(amount_in, quote)| {
            PoolSwap::new(amount_in, quote.amount, quote.new_state, None)
        }))
    }

    /// Probes the next few tooth peaks above `best` (or `lo_out`) within `[lo, upper]` to recover
    /// any sub-2-wei floor/ceil resonance right at the continuous crossing.
    fn probe_higher_teeth(
        &self,
        best: &mut Option<(BigUint, GetAmountOutResult)>,
        bounds: (&BigUint, &BigUint),
        lo_out: BigUint,
        tokens: (&Token, &Token),
        limit: (&BigUint, &BigUint),
    ) -> Result<(), SimulationError> {
        let (lo, upper) = bounds;
        let (token_in, token_out) = tokens;
        let (limit_num, limit_den) = limit;
        let base_out = best
            .as_ref()
            .map_or(lo_out, |(_, quote)| quote.amount.clone());
        let mut last_tested = best
            .as_ref()
            .map_or(BigUint::ZERO, |(amount_in, _)| amount_in.clone());
        for step in 1u32..=16 {
            let cand = ((&base_out + BigUint::from(step)) * limit_den) / limit_num;
            if &cand > upper {
                break;
            }
            if &cand < lo || cand <= last_tested {
                continue;
            }
            last_tested = cand.clone();
            let cand_quote = self.get_amount_out(cand.clone(), token_in, token_out)?;
            if &cand_quote.amount * limit_den >= &cand * limit_num {
                record_best(best, cand, cand_quote);
            }
        }
        Ok(())
    }
}

fn record_best(
    best: &mut Option<(BigUint, GetAmountOutResult)>,
    cand: BigUint,
    quote: GetAmountOutResult,
) {
    if best
        .as_ref()
        .is_none_or(|(prev, _)| prev < &cand)
    {
        *best = Some((cand, quote));
    }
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
                self.gas(direction, path, asked)?,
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
                    self.handed_back(direction, most, amount_out, path)?,
                ))
            }
            // Between a credit side's custody and its route nothing is quoted: the most of the
            // amount a solver may send is a margin under its largest custody size, attached as the
            // partial result at the custody's gas. The side's limit is in its route, so amounts
            // under it fail here.
            Err(Refusal::AcrossStep { custody_most, custody_out, route_least }) => {
                Err(SimulationError::InvalidInput(
                    format!(
                        "Pool fills nothing between its custody and its credit route, which \
                         starts at {route_least}. Input amount: {amount_in}, consumed amount: \
                         {custody_most}"
                    ),
                    self.handed_back(direction, custody_most, custody_out, FillPath::Custody)?,
                ))
            }
            Err(refusal) => Err(refusal.into()),
        }
    }

    /// The most a solver may size a swap to, and its output: a margin under the most the side
    /// fills at the read ([`Ladder::limit`]). Zero both ways where it fills nothing.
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
                "no trade within the listing's bounds clears the limit price".into(),
                None,
            ));
        }
        // Walk quotable rung spans in descending order so the first clearing trade is the largest
        // clearing trade, a side whose limit clears returns it in O(1), and credit-route gaps are
        // never probed.
        for (span_lo, span_hi) in side.quotable_spans().into_iter().rev() {
            let span_lo = u256_to_biguint(span_lo);
            let span_hi = u256_to_biguint(span_hi);
            let lo = if span_lo < min_bound { min_bound.clone() } else { span_lo };
            let hi = if span_hi > max_bound { max_bound.clone() } else { span_hi };
            if lo > hi {
                continue;
            }
            if let Some(swap) = self.find_largest_clearing_in_span(
                &lo,
                hi,
                (token_in, token_out),
                (&limit.numerator, &limit.denominator),
            )? {
                return Ok(swap);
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
    use alloy::primitives::{address, Address, U256};
    use num_traits::ToPrimitive;
    use rstest::rstest;

    use super::*;
    use crate::pamm::protocols::efficient_prop::test_support::{
        credit_gas, direction_gas, named_gas, token, usdc, weth, weth_usdc_credit_state,
        weth_usdc_state,
    };

    fn amount(value: u64) -> BigUint {
        BigUint::from(value)
    }

    /// [`weth_usdc_state`] with [`named_gas`] named for its listing, as on Base every served
    /// listing is.
    fn named_state() -> EfficientPropState {
        EfficientPropState { credit: Some(named_gas()), ..weth_usdc_state() }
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
        let state = named_state();

        let result = state
            .get_amount_out(amount(amount_in), &weth(), &usdc())
            .unwrap();

        assert_eq!(result.amount, amount(expected));
        let named = named_gas().custody.sell_base.get();
        let cleared =
            if amount_in == 1_000_000_000_000_000_000 { LAST_CUSTODY_FILL_REFUND } else { 0 };
        assert_eq!(result.gas, amount(named - cleared));
    }

    #[test]
    fn buying_base_quotes_the_ask() {
        let state = named_state();

        let result = state
            .get_amount_out(amount(3_010_000_000), &usdc(), &weth())
            .unwrap();

        assert_eq!(result.amount, amount(1_000_000_000_000_000_000));
        assert_eq!(
            result.gas,
            amount(named_gas().custody.buy_base.get() - LAST_CUSTODY_FILL_REFUND)
        );
    }

    /// On Base no fill of the deployed build was measured: a state is charged the gas named for
    /// its listing whatever its fill reads and wherever its pair sits, and with none named it has
    /// no figure, refuses every swap, and is left out by the feed.
    #[rstest]
    fn on_base_only_named_gas_is_charged(
        #[values(FillReads::Word, FillReads::Source, FillReads::GuardedSource)] reads: FillReads,
        #[values(
            PairPlace::HookPair,
            PairPlace::PastWithAsset,
            PairPlace::PastWithoutAsset,
            PairPlace::PastWithAssetAsQuote
        )]
        pair: PairPlace,
        #[values(true, false)] named: bool,
    ) {
        let mut state = named_state();
        state.reads = reads;
        state.pair = pair;
        if !named {
            state.credit = None;
        }

        let selling = state.get_amount_out(amount(500_000_000_000_000_000), &weth(), &usdc());
        let buying = state.get_amount_out(amount(1_505_000_000), &usdc(), &weth());

        assert_eq!(state.gas_chain, GasChain::Base);
        assert_eq!(state.has_gas(), named);
        if named {
            assert_eq!(
                (selling.unwrap().gas, buying.unwrap().gas),
                (amount(95_825), amount(96_239))
            );
        } else {
            assert!(matches!(selling, Err(SimulationError::FatalError(_))), "{selling:?}");
            assert!(matches!(buying, Err(SimulationError::FatalError(_))), "{buying:?}");
        }
    }

    /// On Ethereum no pair has a figure of this crate's own: a listing with no gas named is refused
    /// by the state and left out by the feed, whatever its pair and its place, sent direct.
    /// Through the fallback router every listing is charged the one figure of that path.
    #[rstest]
    fn on_ethereum_a_listing_with_no_gas_named_is_charged_only_through_the_fallback_router(
        #[values(FillReads::Word, FillReads::Source, FillReads::GuardedSource)] reads: FillReads,
        #[values(PairPlace::HookPair, PairPlace::PastWithAsset)] pair: PairPlace,
    ) {
        let mut state = wsteth_weth_state();
        state.reads = reads;
        state.pair = pair;
        let (base, quote) = (state.base_token.clone(), state.quote_token.clone());

        let selling = state.get_amount_out(amount(500_000_000_000_000_000), &base, &quote);

        assert!(!state.has_gas());
        assert!(matches!(selling, Err(SimulationError::FatalError(_))), "{selling:?}");
        let through_fallback = state.with_fallback_router(true);
        assert!(through_fallback.has_gas());
        assert_eq!(
            through_fallback
                .get_amount_out(amount(500_000_000_000_000_000), &base, &quote)
                .unwrap()
                .gas,
            amount(35_181)
        );
    }

    /// A stamp past the clock's range holds a day ahead and does not panic, its Unix time exact.
    #[test]
    fn a_deadline_stamped_past_the_clocks_range_does_not_overflow() {
        let deadline = Deadline::at_unix_ms(u64::MAX, 0);

        assert_eq!(deadline.unix_ms, u64::MAX);
        assert!(deadline.at > Instant::now());
    }

    /// Ethereum's wstETH and WETH.
    const ETHEREUM_WSTETH: Address = address!("7f39C581F595B53c5cb19bD0b3f8dA6c935E2Ca0");
    const ETHEREUM_WETH: Address = address!("C02aaA39b223FE8D0A0e5C4F27eAD9083C756Cc2");

    /// A wstETH/WETH state on Ethereum's hook pair, reading a source, no gas named.
    fn wsteth_weth_state() -> EfficientPropState {
        let mut state = weth_usdc_state();
        (state.base_token, state.quote_token) = (token(ETHEREUM_WSTETH), token(ETHEREUM_WETH));
        state.reads = FillReads::Source;
        state.gas_chain = GasChain::Ethereum;
        state
    }

    /// The first pool's wstETH/WETH listing in credit mode 2, as measured (see [`CreditGas`]).
    fn first_pool_state() -> EfficientPropState {
        let mut state = wsteth_weth_state();
        state.credit = Some(CreditGas {
            custody: direction_gas(117_990, 113_508),
            route: Some(direction_gas(824_095, 932_904)),
            most_before_refunds: None,
        });
        state
    }

    /// That listing, its gas naming the dearest fill measured on it before refunds as well.
    fn first_pool_state_naming(most_before_refunds: u64) -> EfficientPropState {
        let mut state = first_pool_state();
        state.credit = state.credit.map(|credit| CreditGas {
            most_before_refunds: NonZeroU64::new(most_before_refunds),
            ..credit
        });
        state
    }

    /// A listing in no credit mode named its gas, as a stock token's listing is: one pair of
    /// figures for both paths, and the dearest fill measured on it before refunds where
    /// `most_before_refunds` is one.
    fn stock_state_naming(most_before_refunds: Option<u64>) -> EfficientPropState {
        let mut state = wsteth_weth_state();
        state.credit = Some(CreditGas {
            custody: direction_gas(95_825, 96_239),
            route: Some(direction_gas(95_825, 96_239)),
            most_before_refunds: most_before_refunds.and_then(NonZeroU64::new),
        });
        state
    }

    /// `state` cut to the sizes its pool's custody fills, with no routed size on either side:
    /// what a listing in no credit mode named that gas is served, and a listing with a credit
    /// mode that shares its pool.
    fn custody_sizes_alone(mut state: EfficientPropState) -> EfficientPropState {
        for direction in [SwapDirection::BaseToQuote, SwapDirection::QuoteToBase] {
            let custody: Vec<_> = state
                .side(direction)
                .points()
                .iter()
                .filter(|(amount, _)| {
                    matches!(state.side(direction).quote(*amount), Ok((_, FillPath::Custody)))
                })
                .copied()
                .collect();
            let side = Ladder::new(custody, None).unwrap();
            match direction {
                SwapDirection::BaseToQuote => state.bid = side,
                SwapDirection::QuoteToBase => state.ask = side,
            }
        }
        state
    }

    /// What a listing's book names beside its swaps' charges, from the figures measured: the dearer
    /// direction's custody fill, and the dearest fill before refunds, 19,200 for a receiver holding
    /// none of the output, and a quarter on top of both. A pool holding none of a fill's input adds
    /// that write; through the fallback router the door's branch is the fill and the router's
    /// additions, the least of them expected (less the estimator's 40,000) and the most of them
    /// allowed for. A listing with a credit mode names no expected gas, and a limit only from the
    /// dearest fill its gas names; a listing in no credit mode sizes its limit from the dearest
    /// fill its gas names where that is over its custody fill and the refund; a listing with no
    /// figure of its own names neither.
    #[rstest]
    // (1,134,823 + 19,200) * 1.25, rounded up.
    #[case::a_credit_listing_naming_its_dearest_fill(
        first_pool_state_naming(1_134_823),
        true,
        (None, Some(1_442_529))
    )]
    #[case::a_credit_listing_naming_four_figures(first_pool_state(), true, (None, None))]
    // 932,904 + 19,900, the least a routed purchase uses before refunds; + 19,200; * 1.25.
    #[case::a_credit_listing_naming_its_dearest_charge_and_the_refund(
        first_pool_state_naming(952_804),
        true,
        (None, Some(1_215_005))
    )]
    // One under it: the 932,904 a routed purchase is charged is net of at least 19,900.
    #[case::a_credit_listing_naming_less_than_a_charge_and_the_refund(
        first_pool_state_naming(952_803),
        true,
        (None, None)
    )]
    // 96,239; (96,239 + 19,900 + 19,200) * 1.25, rounded up.
    #[case::a_listing_in_no_credit_mode_named_its_gas(
        stock_state_naming(None),
        false,
        (Some(96_239), Some(169_174))
    )]
    // (150,000 + 19,200) * 1.25: the fill named is over the custody fill and its refund.
    #[case::a_listing_in_no_credit_mode_naming_its_dearest_fill(
        stock_state_naming(Some(150_000)),
        false,
        (Some(96_239), Some(211_500))
    )]
    // 96,239 + 19,900 is the least a fill before refunds can be, and what the limit is sized from
    // with no fifth figure.
    #[case::a_listing_in_no_credit_mode_naming_its_custody_fill_and_the_refund(
        stock_state_naming(Some(116_139)),
        false,
        (Some(96_239), Some(169_174))
    )]
    // 96,239 + 16,964 buying into a pool with none of the quote, and 19,900: over the fill named.
    #[case::a_listing_in_no_credit_mode_naming_less_than_a_first_write_costs(
        stock_state_naming(Some(120_000)).with_pool_lacking(false, true),
        false,
        (Some(113_203), Some(190_379))
    )]
    // At least 96,239 + 48,794 - 40,000 - 8,000; (150,000 + 74,415 + 19,200) * 1.25, up.
    #[case::a_listing_in_no_credit_mode_naming_its_dearest_fill_through_the_fallback_router(
        stock_state_naming(Some(150_000)).with_fallback_router(true),
        false,
        (Some(97_033), Some(304_519))
    )]
    #[case::a_pair_with_no_figure_through_the_fallback_router(
        {
            let mut state = wsteth_weth_state().with_fallback_router(true);
            state.reads = FillReads::Word;
            state
        },
        false,
        (None, None)
    )]
    #[case::a_pair_with_no_figure_sent_direct(
        {
            let mut state = wsteth_weth_state();
            state.reads = FillReads::Word;
            state
        },
        false,
        (None, None)
    )]
    #[case::on_base(weth_usdc_state(), false, (None, None))]
    fn a_listings_gas_outlook_follows_its_measured_figures(
        #[case] state: EfficientPropState,
        #[case] credit_mode: bool,
        #[case] outlook: (Option<u64>, Option<u64>),
    ) {
        let found = state.gas_outlook(credit_mode);

        assert_eq!((found.expected, found.limit), outlook);
    }

    /// Where a book names an expected gas, no swap of either side, at any size sampled, is
    /// charged above it, and its limit is over it. A listing with a credit mode names none,
    /// whether its book serves a routed size, charged several times its custody sizes, or its
    /// custody sizes alone: the front sends one of those through the route where another fill
    /// takes the pool's balance first.
    #[rstest]
    #[case::a_listing_in_no_credit_mode_named_its_gas(
        custody_sizes_alone(weth_usdc_credit_state()),
        false,
        false
    )]
    #[case::a_credit_listing_served_its_custody_alone(
        custody_sizes_alone(weth_usdc_credit_state()),
        true,
        false
    )]
    #[case::a_credit_listing_with_its_route(weth_usdc_credit_state(), true, true)]
    fn no_sampled_size_is_charged_above_an_expected_gas_its_book_names(
        #[case] state: EfficientPropState,
        #[case] credit_mode: bool,
        #[case] serves_a_routed_size: bool,
    ) {
        assert_eq!(state.bid.routes() || state.ask.routes(), serves_a_routed_size);
        let outlook = state.gas_outlook(credit_mode);
        let (base, quote) = (state.base_token.clone(), state.quote_token.clone());

        let mut dearest = BigUint::from(0u8);
        for (direction, token_in, token_out) in [
            (SwapDirection::BaseToQuote, &base, &quote),
            (SwapDirection::QuoteToBase, &quote, &base),
        ] {
            assert!(!state
                .side(direction)
                .points()
                .is_empty());
            for (amount, _) in state.side(direction).points() {
                let charged = state
                    .get_amount_out(u256_to_biguint(*amount), token_in, token_out)
                    .unwrap()
                    .gas;
                dearest = dearest.max(charged);
            }
        }
        match outlook.expected {
            Some(expected) => {
                assert!(!credit_mode);
                assert!(dearest <= BigUint::from(expected), "{dearest} charged, {expected} named");
                assert!(outlook.limit.unwrap() > expected);
            }
            None => {
                assert!(credit_mode);
                let custody = state.credit.unwrap().custody;
                let custody = BigUint::from(
                    custody
                        .of(SwapDirection::BaseToQuote)
                        .max(custody.of(SwapDirection::QuoteToBase)),
                );
                assert_eq!(
                    dearest > custody,
                    serves_a_routed_size,
                    "a routed size alone is charged above the custody figure"
                );
                // No limit from a custody figure either: this gas names no dearest fill.
                assert_eq!(outlook.limit, None);
            }
        }
    }

    /// A pair's place from `doorView`'s indices: the hook pair is base 0 and quote 1; past it, a
    /// pair with the pool's asset (its token 0) as its base, one with the asset as its quote, and
    /// one with neither.
    #[rstest]
    #[case::the_hook_pair(0, 1, PairPlace::HookPair)]
    #[case::the_asset_as_base(0, 2, PairPlace::PastWithAsset)]
    #[case::the_asset_as_quote_of_token_1(1, 0, PairPlace::PastWithAssetAsQuote)]
    #[case::the_asset_as_quote_of_token_2(2, 0, PairPlace::PastWithAssetAsQuote)]
    #[case::neither(2, 1, PairPlace::PastWithoutAsset)]
    fn a_pairs_place_follows_its_indices(
        #[case] base_index: u8,
        #[case] quote_index: u8,
        #[case] place: PairPlace,
    ) {
        assert_eq!(PairPlace::of(base_index, quote_index), place);
    }

    /// A state missing a field its gas class is read from is refused, not charged another class.
    #[rstest]
    #[case::what_it_reads("reads")]
    #[case::its_pair("pair")]
    #[case::its_chain("gas_chain")]
    fn a_state_missing_a_gas_class_field_is_refused(#[case] field: &str) {
        let mut json = serde_json::to_value(weth_usdc_state()).unwrap();
        json.as_object_mut()
            .unwrap()
            .remove(field);

        let state = serde_json::from_value::<EfficientPropState>(json);

        assert!(state.is_err(), "{state:?}");
    }

    /// A side whose print lapses before the book's life ends stops quoting at its deadline: here
    /// the bid's has passed and the ask's has not. A state read back keeps them.
    #[test]
    fn a_side_past_its_deadline_quotes_nothing() {
        let past = Deadline { at: Instant::now(), unix_ms: 1 };
        let later = Deadline::at_unix_ms(61_000, 1_000);
        let state = named_state().with_deadlines(Some(past), Some(later));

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
        let state = named_state().with_deadlines(Some(Deadline::at_unix_ms(bid_ms, now_ms)), None);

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
        let state =
            named_state().with_deadlines(Some(Deadline { at: Instant::now(), unix_ms: 1 }), None);

        let back: EfficientPropState =
            serde_json::from_str(&serde_json::to_string(&state).unwrap()).unwrap();

        let sell = back.get_amount_out(amount(500_000_000_000_000_000), &weth(), &usdc());
        assert!(matches!(sell, Err(SimulationError::RecoverableError(_))), "{sell:?}");
    }

    /// A payload without the deadline fields, as an older writer made it, refuses both sides
    /// rather than quoting for ever.
    #[test]
    fn a_payload_without_deadlines_refuses() {
        let mut json = serde_json::to_value(named_state()).unwrap();
        let object = json.as_object_mut().unwrap();
        object.remove("bid_until");
        object.remove("ask_until");

        let back: EfficientPropState = serde_json::from_value(json).unwrap();

        let sell = back.get_amount_out(amount(500_000_000_000_000_000), &weth(), &usdc());
        let buy = back.get_amount_out(amount(3_010_000_000), &usdc(), &weth());
        assert!(matches!(sell, Err(SimulationError::RecoverableError(_))), "{sell:?}");
        assert!(matches!(buy, Err(SimulationError::RecoverableError(_))), "{buy:?}");
    }

    /// The door refuses a size it cannot fill whole: the state hands back its limit, a margin
    /// under the most it fills, in its text and in the partial result alike.
    #[test]
    fn a_size_past_the_largest_is_refused_with_the_most_the_listing_fills() {
        let state = named_state();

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
        let state = named_state();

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
        let state = named_state();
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
        let mut state = named_state();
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
        assert_eq!(partial.gas, amount(160_877));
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
        let state = named_state();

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

    /// A credit listing's fills are charged its configured gas by path: a bid inside custody the
    /// custody figure, a larger bid the route's, the ask (all inside custody here) the custody
    /// figure buying base, and the most the bid fills, handed back, the route's. A bid between
    /// the two is refused with a margin under the custody's most handed back, at the custody's
    /// gas. The largest size custody fills, each side, is charged [`LAST_CUSTODY_FILL_REFUND`]
    /// less: it may take the pool's whole balance, which earns its transaction that much more
    /// back. A size the margin under it leaves some of the balance, and is not.
    #[rstest]
    #[case::a_custody_bid(50_000_000_000_000_000, true, Some(160_877))]
    #[case::a_custody_chord(75_000_000_000_000_000, true, Some(160_877))]
    #[case::the_custody_bid_handed_back(99_990_000_000_000_000, true, Some(160_877))]
    #[case::the_largest_custody_bid(100_000_000_000_000_000, true, Some(151_277))]
    #[case::a_routed_bid(250_000_000_000_000_000, true, Some(610_501))]
    #[case::a_routed_chord(500_000_000_000_000_000, true, Some(610_501))]
    #[case::the_largest_routed_bid(1_000_000_000_000_000_000, true, Some(610_501))]
    #[case::a_custody_ask(1_505_000_000, false, Some(158_340))]
    #[case::the_largest_custody_ask(3_010_000_000, false, Some(148_740))]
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
                assert_eq!(partial.gas, amount(160_877));
            }
        }
    }

    /// A credit listing's gas reads from its text form, `custody sell:custody buy:route
    /// sell:route buy`, and refuses any other.
    #[rstest]
    #[case::four_figures("137909:133427:925544:1035811", Some((137_909, 133_427, 925_544, 1_035_811)))]
    #[case::spaced(" 187000 : 192000 : 610501 : 610501 ", Some((187_000, 192_000, 610_501, 610_501)))]
    #[case::three_figures("137909:133427:925544", None)]
    #[case::six_figures("1:2:3:4:5:6", None)]
    #[case::a_zero("137909:0:925544:1035811", None)]
    #[case::no_number("137909:x:925544:1035811", None)]
    fn credit_gas_reads_from_its_text_form(
        #[case] text: &str,
        #[case] expected: Option<(u64, u64, u64, u64)>,
    ) {
        let figure = |gas: u64| NonZeroU64::new(gas).unwrap();
        let expected =
            expected.map(|(custody_sell, custody_buy, route_sell, route_buy)| CreditGas {
                custody: DirectionGas {
                    sell_base: figure(custody_sell),
                    buy_base: figure(custody_buy),
                },
                route: Some(DirectionGas {
                    sell_base: figure(route_sell),
                    buy_base: figure(route_buy),
                }),
                most_before_refunds: None,
            });

        assert_eq!(text.parse::<CreditGas>().ok(), expected);
    }

    /// A fifth figure is the dearest fill measured on the listing before refunds, which a gas
    /// limit is sized from. A charge is net of its refund, and every fill traced is refunded at
    /// least 19,900, so one under the dearest of the four charges and 19,900 is refused.
    #[rstest]
    #[case::the_first_pools("117990:113508:824095:932904:1134823", Ok(Some(1_134_823)))]
    #[case::the_dearest_charge_and_the_refund(
        "117990:113508:824095:932904:952804",
        Ok(Some(952_804))
    )]
    #[case::a_stock_listings("95825:96239:95825:96239:150000", Ok(Some(150_000)))]
    #[case::none_named("117990:113508:824095:932904", Ok(None))]
    #[case::one_under_the_dearest_charge_and_the_refund(
        "117990:113508:824095:932904:952803",
        Err("952803 is under 952804, the dearest of the four charges and the 19900 every fill")
    )]
    #[case::equal_to_the_dearest_charge(
        "117990:113508:824095:932904:932904",
        Err("is not the dearest fill before refunds")
    )]
    #[case::under_a_custody_charge_and_the_refund(
        "95825:96239:95825:96239:116138",
        Err("116138 is under 116139")
    )]
    #[case::a_zero("117990:113508:824095:932904:0", Err("not a gas figure above zero"))]
    fn credit_gas_reads_its_dearest_fill_before_refunds(
        #[case] text: &str,
        #[case] most: Result<Option<u64>, &str>,
    ) {
        let read = text.parse::<CreditGas>().map(|gas| {
            gas.most_before_refunds
                .map(NonZeroU64::get)
        });

        match (read, most) {
            (Ok(read), Ok(most)) => assert_eq!(read, most),
            (Err(why), Err(part)) => assert!(why.contains(part), "{why}"),
            (read, most) => panic!("read {read:?}, not {most:?}"),
        }
    }

    /// A listing whose route was never measured names `-` for both route figures and is given
    /// none, not a zero nor its custody pair. Its dearest fill, where named, is at least the
    /// dearer custody charge and 19,900. One route figure without the other is refused, and no
    /// other place takes a `-`.
    #[rstest]
    #[case::no_route_figures("117990:113508:-:-", Ok(None))]
    #[case::spaced(" 117990 : 113508 : - : - ", Ok(None))]
    #[case::its_dearest_fill_named("117990:113508:-:-:137890", Ok(Some(137_890)))]
    #[case::a_dearest_fill_under_a_charge_and_its_refund(
        "117990:113508:-:-:137889",
        Err("137889 is under 137890")
    )]
    #[case::selling_alone("117990:113508:824095:-", Err("- is not a gas figure above zero"))]
    #[case::buying_alone("117990:113508:-:932904", Err("- is not a gas figure above zero"))]
    #[case::no_custody_figures("-:-:824095:932904", Err("- is not a gas figure above zero"))]
    #[case::no_dearest_fill("117990:113508:-:-:-", Err("- is not a gas figure above zero"))]
    #[case::a_zero_route("117990:113508:0:0", Err("0 is not a gas figure above zero"))]
    fn credit_gas_reads_a_route_never_measured(
        #[case] text: &str,
        #[case] most: Result<Option<u64>, &str>,
    ) {
        match (text.parse::<CreditGas>(), most) {
            (Ok(read), Ok(most)) => {
                let expected = CreditGas {
                    custody: direction_gas(117_990, 113_508),
                    route: None,
                    most_before_refunds: most.and_then(NonZeroU64::new),
                };
                assert_eq!(read, expected);
            }
            (Err(why), Err(part)) => assert!(why.contains(part), "{why}"),
            (read, most) => panic!("read {read:?}, not {most:?}"),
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
        assert_eq!(partial.gas, amount(610_501));
        assert_eq!(smallest.gas, amount(187_000));
    }

    /// A state with a routed side and no credit gas, which no feed makes, refuses the routed
    /// fill rather than charge it a custody fill's gas.
    #[test]
    fn a_routed_side_without_credit_gas_is_refused() {
        let mut state = weth_usdc_credit_state();
        state.credit = None;
        let (base, quote) = (state.base_token.clone(), state.quote_token.clone());

        let routed = state.get_amount_out(amount(500_000_000_000_000_000), &base, &quote);

        assert!(matches!(routed, Err(SimulationError::FatalError(_))), "{routed:?}");
    }

    /// A state whose gas names no route figures writes none and reads back without them. Its
    /// custody fills are charged theirs, and a routed fill, which no feed gives it, is refused
    /// rather than charged another figure.
    #[test]
    fn a_state_with_no_route_figures_writes_none_and_refuses_a_routed_fill() {
        let mut state = weth_usdc_credit_state();
        state.credit = Some(CreditGas { route: None, ..credit_gas() });

        let json = serde_json::to_value(&state).unwrap();
        let back: EfficientPropState = serde_json::from_value(json.clone()).unwrap();

        assert!(json["credit"].get("route").is_none(), "{json}");
        assert_eq!(back.credit, state.credit);
        let custody = back
            .get_amount_out(amount(50_000_000_000_000_000), &weth(), &usdc())
            .unwrap();
        assert_eq!(custody.gas, amount(160_877));
        let routed = back.get_amount_out(amount(500_000_000_000_000_000), &weth(), &usdc());
        assert!(matches!(routed, Err(SimulationError::FatalError(_))), "{routed:?}");
    }

    /// A credit state round-trips with its route marks and its gas; a state of any other listing
    /// serializes no credit field, as before credit listings were served, and reads back without
    /// one.
    #[test]
    fn a_credit_state_round_trips_through_serde_with_its_marks() {
        let state: Box<dyn ProtocolSim> = Box::new(weth_usdc_credit_state());

        let json = serde_json::to_string(&state).unwrap();
        let back: Box<dyn ProtocolSim> = serde_json::from_str(&json).unwrap();

        assert!(back.eq(state.as_ref()));
        let back = back
            .as_any()
            .downcast_ref::<EfficientPropState>()
            .unwrap();
        assert!(back.bid.routes());
        assert_eq!(back.credit, Some(credit_gas()));
        let plain = serde_json::to_value(weth_usdc_state()).unwrap();
        assert!(plain.get("credit").is_none(), "{plain}");
        let mut zero = serde_json::to_value(weth_usdc_credit_state()).unwrap();
        zero["credit"]["route"]["sell_base"] = serde_json::json!(0);
        assert!(serde_json::from_value::<EfficientPropState>(zero).is_err());
    }

    #[test]
    fn a_state_round_trips_through_serde() {
        let state: Box<dyn ProtocolSim> = Box::new(weth_usdc_state());

        let json = serde_json::to_string(&state).unwrap();
        let back: Box<dyn ProtocolSim> = serde_json::from_str(&json).unwrap();

        assert!(back.eq(state.as_ref()));
    }

    #[test]
    fn class_gas_keys_on_pool_code_version_and_fails_closed() {
        for (chain, pair) in [
            (GasChain::Ethereum, PairPlace::HookPair),
            (GasChain::Bnb, PairPlace::HookPair),
            (GasChain::Base, PairPlace::HookPair),
            (GasChain::Arbitrum, PairPlace::HookPair),
            (GasChain::Robinhood, PairPlace::HookPair),
            (GasChain::Ethereum, PairPlace::PastWithAsset),
            (GasChain::Ethereum, PairPlace::PastWithAssetAsQuote),
            (GasChain::Ethereum, PairPlace::PastWithoutAsset),
        ] {
            for version in [
                None,
                Some(0),
                Some(2),
                Some(3),
                Some(4),
                Some(POOL_CODE_VERSION_CURRENT),
                Some(POOL_CODE_VERSION_CURRENT + 1),
                Some(u32::MAX),
            ] {
                // The one class measured: a pool of version 5's hook pair on Ethereum.
                let measured = (version, chain, pair) ==
                    (Some(POOL_CODE_VERSION_CURRENT), GasChain::Ethereum, PairPlace::HookPair);
                assert_eq!(
                    class_gas_in(CLASS_GAS_TABLE, version, chain, pair),
                    measured.then(|| direction_gas(109_596, 107_457)),
                    "unmeasured class ({version:?}, {chain:?}, {pair:?}) must fail closed"
                );
            }
        }

        let measured = direction_gas(100_000, 102_000);
        let table =
            [(POOL_CODE_VERSION_CURRENT, GasChain::Ethereum, PairPlace::HookPair, measured)];
        assert_eq!(
            class_gas_in(
                &table,
                Some(POOL_CODE_VERSION_CURRENT),
                GasChain::Ethereum,
                PairPlace::HookPair
            ),
            Some(measured)
        );
        for unknown in [
            None,
            Some(0),
            Some(2),
            Some(3),
            Some(4),
            Some(POOL_CODE_VERSION_CURRENT + 1),
            Some(u32::MAX),
        ] {
            assert_eq!(
                class_gas_in(&table, unknown, GasChain::Ethereum, PairPlace::HookPair),
                None,
                "unknown poolCodeVersion {unknown:?} must fail closed"
            );
        }
        for other_chain in [GasChain::Base, GasChain::Bnb, GasChain::Arbitrum, GasChain::Robinhood]
        {
            assert_eq!(
                class_gas_in(
                    &table,
                    Some(POOL_CODE_VERSION_CURRENT),
                    other_chain,
                    PairPlace::HookPair,
                ),
                None,
                "mismatched chain {other_chain:?} must fail closed"
            );
        }
        for other_pair in
            [PairPlace::PastWithAsset, PairPlace::PastWithAssetAsQuote, PairPlace::PastWithoutAsset]
        {
            assert_eq!(
                class_gas_in(
                    &table,
                    Some(POOL_CODE_VERSION_CURRENT),
                    GasChain::Ethereum,
                    other_pair,
                ),
                None,
                "mismatched pair {other_pair:?} must fail closed"
            );
        }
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
        let state = named_state();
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
        let ask = named_state()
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
        let state = named_state();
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
        let mut state = named_state();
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
        let state = named_state();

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
        assert!(matches!(inverted, Err(SimulationError::InvalidInput(_, None))), "{inverted:?}");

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

    /// A flat 18-decimal-to-8-decimal ladder whose endpoints both land in integer-floor sawtooth
    /// troughs still resolves the exact clearing tooth peak instead of failing with
    /// `InvalidInput`.
    #[test]
    fn query_pool_swap_rescues_sawtooth_trough_on_flat_low_decimal_ladder() {
        use tycho_common::models::Chain;

        let dai = Token::new(&Bytes::from([0xda; 20]), "DAI", 18, 0, &[], Chain::Ethereum, 100);
        let wbtc = Token::new(&Bytes::from([0x22; 20]), "WBTC", 8, 0, &[], Chain::Ethereum, 100);
        let mut state = named_state();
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

        let state = named_state();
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

    /// Extreme `CreditGas` figures saturate rather than panicking or wrapping on overflow.
    #[test]
    fn extreme_credit_gas_saturates_without_overflow() {
        let max = NonZeroU64::MAX;
        let mut state = weth_usdc_state()
            .with_pool_lacking(true, true)
            .with_fallback_router(true);
        state.credit = Some(CreditGas {
            custody: DirectionGas { sell_base: max, buy_base: max },
            route: Some(DirectionGas { sell_base: max, buy_base: max }),
            most_before_refunds: Some(max),
        });

        let outlook = state.gas_outlook(false);

        assert!(outlook.expected.is_some());
        assert_eq!(outlook.limit, Some(u64::MAX));
    }
}
