//! Hanji on Base: central limit order books whose depth is virtual liquidity placed by a quoter
//! around each swap, quoted and executed through one proxy orderbook per market.
//!
//! Reference: <https://docs.hanji.io/for-developers/liquidity-source-integration>
//!
//! # Where the books come from
//!
//! Hanji's aggregator API (`/aggregators/markets`) lists the markets and the proxy orderbook of
//! each. The feed reads that list on its first poll and again every
//! [`HanjiFeedBuilder::market_refresh`] after, in the background so no poll waits for the API; a
//! refresh that fails keeps the last list. Every poll
//! then reads each listed market over JSON-RPC, all at one block in one `Multicall3.aggregate3`
//! (see `reader.rs`), after a multicall that resolves the wiring of markets not yet resolved.
//! Events cannot rebuild these books: the quoter places its orders inside the swap and removes them
//! after, so no event ever records them.
//!
//! # Whose book
//!
//! A proxy fills a caller against the orders of one of two quoters. The transaction's sender and
//! callers on the proxy's whitelist (`whitelisted(address)`) get its FastQuoter
//! (`0x598877e528437c0b4429e910d0bba850708cd98c` on the three ETH and cbBTC markets); any other
//! contract, such as Tycho's router, gets a second quoter
//! (`0x611c491d84469c4498b2c4ffd56fd3adc7ce5a1f`) whose book is wider: at Base block 61,693,481
//! its best bid sat 2.0 bps under FastQuoter's on ETH/USDC, 2.2 bps on cbBTC/USDC and 6.2 bps on
//! cbBTC/ETH. FastQuoterHelper, which Hanji's documentation points aggregators to, reports only
//! FastQuoter's book. The feed reads both quoters' books, and whether its taker (Tycho's router
//! unless [`HanjiFeedBuilder::taker`] says otherwise) is whitelisted, and publishes the book the
//! proxy will fill the taker against. The router was not whitelisted on any market at that block;
//! Hanji whitelisted it on every Base market at about block 62,515,500 (2026-11-26), from when it
//! is filled against FastQuoter's book.
//! The tokenized-equity markets name no second quoter and run other implementations, and their
//! fills and gas were not recorded, so the feed does not read them, whoever the taker. A paused
//! proxy reverts every fill while its quoters still report a book, so a paused market is left out.
//!
//! # One inventory, re-priced on every fill
//!
//! One FastQuoter and one contract quoter serve all three ETH and cbBTC markets, from one shared
//! inventory, and after every fill they place a new book on all three, at worse prices for a
//! second fill that takes the same token out. Measured on a fork of Base block 61,711,413: after a
//! cbBTC/USDC sell of about $2k a second cbBTC/USDC sell filled 1.5 bps under the levels the first
//! left, and 10.8 bps under after one of about $18k; after the $18k sell, selling ETH on ETH/USDC
//! filled 10.7 bps under its book. Depth came back each time, so the executor fills such a swap in
//! full, and only the route's `minAmountOut` meets the difference. No state here models it: a
//! simulated swap leaves the side it walked empty, so a route cannot use the same market twice in
//! one direction, but a route through two of these markets that takes the same token out of both
//! is over-quoted by about 0.75 bps per $1k the first hop took.
//!
//! # Freshness
//!
//! A fleet of keeper addresses pushes the quoters' prices several times a second (selector
//! `0xae7e8d81`). The book is empty from about 3 s after the last push, measured at Base block
//! 61,595,000 with `eth_call` time overrides. The feed publishes only reads whose block trails the
//! wall clock by little more than Base's whole-second timestamps explain, and withdraws a book
//! soon after the poll that read it, so a book is served about as long as the quoters keep it
//! without a newer price (`feed.rs` has the bound). A swap that lands after the book went empty
//! fills nothing, and the executor reverts it. The quoters also price off four Base pools seen in
//! their call traces (two Uniswap V3, one PancakeSwap V3 and one Aerodrome CL, whose TWAP they
//! read), so a route that trades through one of those before Hanji meets a different Hanji book
//! than the one simulated.
//!
//! # How a market fills
//!
//! A market trades token X (the base) against token Y (the quote). Prices are Y units per X unit
//! (`shares`), both scaled by the market's `scalingFactorTokenX`/`scalingFactorTokenY`. Recorded
//! at Base block 61,693,481 (`testdata/`) for both kinds of caller, with each output measured as
//! the caller's balance gain, and matched wei for wei by [`HanjiState`] against the book each kind
//! gets:
//!
//! - Selling X sends `placeOrder` with `floor(amountIn / scalingX)` shares. They fill best bid
//!   first, and the taker receives `(value - fee) * scalingY`, where `value` is the sum of `shares
//!   * price` over the levels filled and `fee = ceil(value * rate / 1e18)`.
//! - Buying X sends `placeMarketOrderWithTargetValue` with a target of `floor(amountIn /
//!   scalingY)`. It buys, best ask first, the most shares whose `value + fee` fits in the target,
//!   and the taker receives `shares * scalingX`.
//!
//! The rate is `totalAggressiveCommissionRate + passiveOrderPayoutRate` from `getConfig()`; the
//! fee rounds up, where the documented formula reads as rounding down. `passiveOrderPayoutRate`
//! was zero on every recorded market, so whether a taker pays it is not measured. The proxy pulls
//! only what it fills and does not revert when its book runs out; tycho-execution's executor
//! reverts a fill short of the input instead. Within that, the input left over below one share
//! (selling) or one share's cost (buying) stays with the caller, which for a swap through Tycho's
//! router is the router, and a native input the proxy does not use is refunded to it. The quotes
//! are the exact fill of the input; the leftover is not returned to the user.
//!
//! # Native ETH
//!
//! On a market that trades ETH (`supportsNativeEth`), the ETH side is always paid out as native
//! ETH, whichever side it is, and taken as `msg.value`. Components therefore carry the chain's
//! native token (the zero address) in place of WETH, which the API lists for it.
//!
//! # What this integration depends on
//!
//! The proxies and the underlying CLOBs are UUPS proxies whose shells are verified on Sourcify;
//! their implementations and both quoters are not source-verified (checked 2026-11-26), and each
//! market's proxy runs its own implementation. One EOA,
//! `0xA24D2aF7B9d58579225800B32111D71fb34643C9`, owns them all and upgrades them without a
//! timelock: ETH/USDC's proxy was upgraded at Base blocks 56,481,785 and 59,531,598, cbBTC/ETH's at
//! 59,531,787, and Hanji says it adjusts the on-chain quoting logic from time to time. Beside what
//! Hanji documents (the API's market list, `getConfig()`, `assembleOrderbookFromOrders` and the
//! two swap methods), the feed calls three unnamed getters of the proxies, identified by what they
//! return (`reader.rs`), and `whitelisted(address)`. The fill rules and the choice of quoter were
//! measured rather than read from source, so an upgrade can break the quotes without failing any
//! read. The feed therefore pins what the fills were recorded against: the implementation each
//! proxy and CLOB ran, and that of the LPManager
//! (`0x69a9f156d5902191dce331ab348f3e9e96e48b22`), a UUPS proxy of the same owner that holds the
//! quoters' shared inventory and is an immutable of both ([`Deployment::implementations`]), and
//! the two quoters every market names ([`Deployment::quoters`]). The quoters are not proxies, and
//! the other Hanji contracts their code names have no `DELEGATECALL`, so their code cannot
//! change; the owner can only point a proxy at another quoter, which the quoter pins catch. Every
//! poll reads the implementations from their EIP-1967 slots, in one batch at the read's block: a
//! market whose proxy or CLOB runs another implementation or one not pinned, or that names other
//! quoters, is withheld until the pins are updated, and every market is withheld while the
//! LPManager runs another. The fixture records the implementations it ran against, and the tests
//! check the pins against it, so updating a pin means re-recording the fixture with
//! `testdata/record_fixture.py`, whose fills the state tests check across sizes.

use alloy::primitives::{address, Address};
use tycho_common::models::Chain;

pub mod feed;
mod market;
mod reader;
pub mod state;

pub use feed::{HanjiFeed, HanjiFeedBuilder};
pub use state::HanjiState;

/// Protocol system stamped on every component this integration emits; tycho-execution keys
/// Hanji's encoder on it.
pub const PROTOCOL_SYSTEM: &str = "pamm:hanji";

/// Component type stamped on every market this integration emits.
pub(crate) const PROTOCOL_TYPE: &str = "hanji_orderbook";

/// Static attribute holding the market's proxy orderbook, which the encoder calls.
pub const ORDERBOOK_ATTRIBUTE: &str = "orderbook";

/// Where one chain's Hanji markets are listed and read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Deployment {
    pub chain: Chain,
    /// The aggregator API's market list.
    pub markets_url: &'static str,
    /// The implementation each served proxy and CLOB, and each of [`Self::shared`], must run, as
    /// (proxy, implementation): those the fill rules were recorded against (see the module docs).
    pub implementations: &'static [(Address, Address)],
    /// Proxies beyond its own proxy and CLOB that every market's quotes depend on, so that one
    /// running another implementation withholds every market.
    pub shared: &'static [Address],
    /// The quoters every served market must name: those the fill rules were recorded against.
    pub quoters: Quoters,
}

/// The two quoters a proxy fills its callers against (see the module docs).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Quoters {
    /// For the transaction's sender and whitelisted callers.
    pub fast: Address,
    /// For any other contract.
    pub contract: Address,
}

impl Deployment {
    /// The implementation `proxy` must run, or `None` for a contract not pinned.
    pub(crate) fn pinned_implementation(&self, proxy: Address) -> Option<Address> {
        self.implementations
            .iter()
            .find(|(pinned, _)| *pinned == proxy)
            .map(|(_, implementation)| *implementation)
    }

    /// The token the API and `getConfig()` name for the native side of a native market: the
    /// chain's wrapped native token, if Tycho knows one.
    pub(crate) fn wrapped_native(&self) -> Option<Address> {
        self.chain
            .wrapped_native_token()
            .map(|token| Address::from_slice(&token.address))
    }
}

/// Hanji's LPManager on Base, which holds the quoters' shared inventory.
const BASE_LP_MANAGER: Address = address!("69a9f156d5902191dce331ab348f3e9e96e48b22");

/// The Base deployment, as recorded in the fixture at Base block 61,693,481. The implementations
/// and quoters were the same at 62,975,718 (2026-11-27).
pub(crate) const BASE_DEPLOYMENT: Deployment = Deployment {
    chain: Chain::Base,
    markets_url: "https://api-base.hanji.io/aggregators/markets",
    implementations: &[
        // ETH/USDC, cbBTC/USDC and cbBTC/ETH proxies, each on its own implementation.
        (
            address!("6a6951db3bb99f76a8ccb9f8a8399b613666298b"),
            address!("d6e13dfc6730d6eafbb0d1c605e78d97767fc3a3"),
        ),
        (
            address!("15c8cb4e336b1e478d155d813830129fb225eee3"),
            address!("8a5417c47d3c56dadb232cb8b40ecb135752737c"),
        ),
        (
            address!("f455b3c0756908c6a2f44a7f7390053cfe354eea"),
            address!("db613bf573977aa8948b43e5ab794c980e812d02"),
        ),
        // Their CLOBs, in the same order, on one shared implementation.
        (
            address!("7c976801c8589d924ce93bbcce6966d34edf91bf"),
            address!("f1466addf635bf0ba0a0c4bb9fecaa03b0945510"),
        ),
        (
            address!("84792a7e7d80e20404d8ebb77574cfdf91093bfd"),
            address!("f1466addf635bf0ba0a0c4bb9fecaa03b0945510"),
        ),
        (
            address!("b6e72302898ec065038cefacf014b45f0b7e8498"),
            address!("f1466addf635bf0ba0a0c4bb9fecaa03b0945510"),
        ),
        (BASE_LP_MANAGER, address!("836310b078f21872b353ae66a3fe4595db73e104")),
    ],
    shared: &[BASE_LP_MANAGER],
    quoters: Quoters {
        fast: address!("598877e528437c0b4429e910d0bba850708cd98c"),
        contract: address!("611c491d84469c4498b2c4ffd56fd3adc7ce5a1f"),
    },
};

/// Tycho's default router on Base, the taker the books are read for unless
/// [`HanjiFeedBuilder::taker`] sets another.
pub(crate) const BASE_ROUTER: Address = address!("d374c00614f95492D816b5957E3797ce3f0c445C");

#[cfg(test)]
mod test_support;

#[cfg(test)]
mod tests {
    use tycho_execution::encoding::evm::{
        get_router_address, HANJI_ORDERBOOK_ATTRIBUTE, HANJI_PROTOCOL_SYSTEM,
    };

    use super::*;

    /// By default the books are read for the router tycho-execution encodes Hanji swaps through.
    #[test]
    fn the_books_are_read_for_the_base_router_by_default() {
        let router = get_router_address(&Chain::Base).unwrap();

        assert_eq!(router.as_ref(), BASE_ROUTER.as_slice());
    }

    /// The pins are what the fixture was recorded against: each pinned implementation is the one
    /// recorded, each shared contract is pinned, and every market with recorded fills has its
    /// proxy and CLOB pinned and names the pinned quoters.
    #[test]
    fn the_pins_are_what_the_fixture_recorded() {
        let fixture = test_support::fixture();

        for (contract, implementation) in BASE_DEPLOYMENT.implementations {
            let recorded = fixture.implementations.get(contract);
            assert_eq!(recorded, Some(implementation), "{contract}");
        }
        for shared in BASE_DEPLOYMENT.shared {
            assert!(
                BASE_DEPLOYMENT
                    .pinned_implementation(*shared)
                    .is_some(),
                "{shared}"
            );
        }
        for market in fixture
            .markets
            .iter()
            .filter(|market| !market.cases.is_empty())
        {
            let wiring = &market.wiring;
            for contract in [market.market().orderbook, wiring.lob] {
                assert!(
                    BASE_DEPLOYMENT
                        .pinned_implementation(contract)
                        .is_some(),
                    "{contract}"
                );
            }
            let quoters = Quoters { fast: wiring.quoter, contract: wiring.contract_quoter };
            assert_eq!(quoters, BASE_DEPLOYMENT.quoters);
        }
    }

    /// tycho-execution keys Hanji's encoder on the protocol system and reads the orderbook from
    /// the attribute, keeping its own copy of each; this holds the two crates to one spelling.
    #[test]
    fn the_component_carries_the_names_the_encoder_reads() {
        assert_eq!(PROTOCOL_SYSTEM, HANJI_PROTOCOL_SYSTEM);
        assert_eq!(ORDERBOOK_ATTRIBUTE, HANJI_ORDERBOOK_ATTRIBUTE);
    }
}
