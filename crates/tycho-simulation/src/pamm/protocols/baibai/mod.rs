//! BaiBai v2.2 on Base: maker-funded immutable `PropVault`s behind a single UUPS router proxy
//! (`BaibaiRouterV2`), each quoting pairs against USDC with a kinked virtual-liquidity curve
//! (`KinkedCurvePricer v1`) read from a 1-word `QuoteStore`.
//!
//! The feed discovers routed bases and vaults from `BaibaiRouterV2` (`routedBases()` and
//! `vaultsFor(base)`), verifies each vault against `PropVaultFactory`, reads each vault's
//! `getPairState(base)` and `callerSurchargePips(taker, base)` over JSON-RPC every poll, and
//! prices swaps locally with the contract's exact integer arithmetic (including best-of-N vault
//! selection when multiple vaults quote one base).
//!
//! # Source verification and pins
//!
//! All BaiBai v2.2 Base mainnet contracts are Sourcify `exact_match` verified:
//!
//! | Contract            | Address        | Kind      | Pinned implementation / role     |
//! |---------------------|----------------|-----------|----------------------------------|
//! | `BaibaiEntrypoint`  | `0x98c1…fFBa`  | UUPS      | `BaibaiRouterV2` (`0x53f5…77F6`) |
//! | `PropVaultFactory`  | `0x2363…Da0C`  | Immutable | Deploys and approves vaults      |
//! | `KinkedCurvePricer` | `0x300e…20cb`  | Immutable | `PRICER_VERSION = 1` (32 B word) |
//!
//! `BaibaiEntrypoint` keeps the v1 taker ABI (`quoteToken`, `quoteFor`, `swapExactAmountIn`), so
//! `tycho-execution`'s `BaibaiExecutor` and `BaibaiFallbackRouter` settle against v2.2 unchanged.
//!
//! Every poll reads the `BaibaiEntrypoint` proxy's EIP-1967 implementation slot and each
//! registered `(vault, base)`'s `_pairs[base]` word 0 (slot 4) alongside the multicall, and checks
//! the wiring between `BaibaiEntrypoint`, `PropVaultFactory` and `KinkedCurvePricer`: an unpinned
//! implementation or rewired deployment ends the feed fatally. Pairs whose vault is not
//! factory-approved, has `_CUSTOM_PRICER` (`0x80`) set in its status byte, or whose configured
//! pricer differs from the pinned `KinkedCurvePricer` v1 fail closed and are withheld rather than
//! mispriced.
//!
//! # Priority surcharge
//!
//! Each `PropVault` pair may withhold a priority-fee surcharge when a transaction's priority tip
//! (`tx.gasprice - block.basefee`) exceeds `priorityTipFloorMwei` (protocol floor `>= 25 Mwei`,
//! i.e. 0.025 gwei): `min(priorityCapPips, floor((tip - floorWei) * priorityPipsPerMwei / 1e6))`
//! pips added to the swap's total fee. On Base mainnet WETH and NVDAc, the schedule starts at
//! 0.025 gwei and ramps by 1 bp per 0.001 gwei up to 25 bps (reached at 0.050 gwei). The books do
//! not price this surcharge because the sending client chooses the priority tip and ordinary Base
//! aggregator flow sits below the 0.025 gwei floor.
//!
//! # Age fee and expiry
//!
//! Each quote carries the 32-bit Base block number (`blockStamp`) at which it was posted, an
//! effective cliff `effCliff = max(word.cliff, pair.minCliffBlocks)`, and a hard expiry
//! `maxAgeBlocks`. Quotes aged `effCliff..=maxAgeBlocks` add
//! `ageStepPips + (age - effCliff) * ageSlopePipsPerBlock` pips to the side fee; quotes older than
//! `maxAgeBlocks` revert (`QuoteExpired`). The feed prices each published state at
//! `read.block_number + 1` (the earliest block a swap can execute) and withdraws vaults whose
//! quote will expire within the fill margin.
//!
//! Reference: <https://docs.baibai.cx/takers/quoting-and-swapping>

use alloy::primitives::{address, Address};
use tycho_common::models::Chain;

pub mod feed;
mod math;
mod reader;
pub mod state;

pub use feed::{BaibaiFeed, BaibaiFeedBuilder};
pub use state::BaibaiState;

/// Protocol system stamped on every component this integration emits; tycho-execution keys
/// BaiBai's encoder on it.
pub const PROTOCOL_SYSTEM: &str = "pamm:baibai";

/// Protocol system stamped instead of [`PROTOCOL_SYSTEM`] by a feed built
/// [`with_fallback_router`](BaibaiFeedBuilder::with_fallback_router), which settles swaps through
/// BaiBai's fallback router.
pub const FALLBACK_PROTOCOL_SYSTEM: &str = "fallback:pamm:baibai";

/// Component type stamped on every pair this integration emits.
pub(crate) const PROTOCOL_TYPE: &str = "baibai_pair";

/// Static attributes naming the pair's base and quote token, which the encoder reads to choose
/// the base and the direction.
pub const BASE_ATTRIBUTE: &str = "base";
pub const QUOTE_ATTRIBUTE: &str = "quote";

/// `KinkedCurvePricer.PRICER_VERSION()` supported by this integration.
pub(crate) const KINKED_CURVE_PRICER_VERSION: u16 = 1;

/// `BaibaiRouterV2.MAX_VAULTS`: maximum registered vaults per base.
pub(crate) const MAX_VAULTS_PER_BASE: usize = 4;

/// One BaiBai v2.2 deployment: the UUPS router proxy and its pinned implementation, the immutable
/// factory, the pinned `KinkedCurvePricer` v1 module, the chain and the quote token every vault
/// trades against.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Deployment {
    pub chain: Chain,
    pub entrypoint: Address,
    pub entrypoint_implementation: Address,
    pub factory: Address,
    pub kinked_curve_pricer: Address,
    pub quote: Address,
}

/// The Base v2.2 deployment, quoted in USDC.
pub(crate) const BASE_DEPLOYMENT: Deployment = Deployment {
    chain: Chain::Base,
    entrypoint: address!("98c1D9E102Eb2806D902b13186BDc7892aC4fFBa"),
    entrypoint_implementation: address!("53f5337c24DF3C99701490935b86a5Bd222F77F6"),
    factory: address!("2363121350056E9E278E457a543CA3BE65FfDa0C"),
    kinked_curve_pricer: address!("300eF1f776184bf0d191ed81C70A98963eb720cb"),
    quote: address!("833589fCD6eDb6E08f4c7C32D4f71b54bdA02913"),
};

/// Tycho's default router on Base, the taker the books are priced for unless
/// [`BaibaiFeedBuilder::taker`] sets another. Each vault's `callerSurchargePips(taker, base)` is
/// read every poll for this caller.
pub(crate) const BASE_ROUTER: Address = address!("d374c00614f95492D816b5957E3797ce3f0c445C");

/// Tycho's `BaibaiFallbackRouter` on Base, the taker the books are priced for when the feed is
/// built [`with_fallback_router`](BaibaiFeedBuilder::with_fallback_router).
pub(crate) const BASE_FALLBACK_ROUTER: Address =
    address!("3A57167E95a00c31fa86D93aDa39484CaD590Fb4");

#[cfg(test)]
mod test_support;

#[cfg(test)]
mod tests {
    use tycho_execution::encoding::evm::{
        get_router_address, BAIBAI_BASE_ATTRIBUTE, BAIBAI_PROTOCOL_SYSTEM, BAIBAI_QUOTE_ATTRIBUTE,
    };

    use super::*;

    /// By default the books are priced for the router tycho-execution encodes BaiBai swaps
    /// through.
    #[test]
    fn the_books_are_priced_for_the_base_router_by_default() {
        let router = get_router_address(&Chain::Base).unwrap();

        assert_eq!(router.as_ref(), BASE_ROUTER.as_slice());
    }

    /// tycho-execution keys BaiBai's encoder on the protocol system and reads the pair from the
    /// two attributes, keeping its own copy of each; this holds the two crates to one spelling.
    #[test]
    fn the_component_carries_the_names_the_encoder_reads() {
        assert_eq!(PROTOCOL_SYSTEM, BAIBAI_PROTOCOL_SYSTEM);
        assert_eq!(BASE_ATTRIBUTE, BAIBAI_BASE_ATTRIBUTE);
        assert_eq!(QUOTE_ATTRIBUTE, BAIBAI_QUOTE_ATTRIBUTE);
    }

    /// The pinned Base deployment addresses match what the live recordings observed on chain.
    #[test]
    fn deployment_pins_match_recorded_fixtures() {
        for fixture in test_support::fixtures() {
            assert_eq!(fixture.entrypoint, BASE_DEPLOYMENT.entrypoint);
            assert_eq!(
                fixture.entrypoint_implementation,
                BASE_DEPLOYMENT.entrypoint_implementation
            );
            assert_eq!(fixture.factory, BASE_DEPLOYMENT.factory);
            assert_eq!(fixture.default_pricer, BASE_DEPLOYMENT.kinked_curve_pricer);
            assert_eq!(fixture.quote, BASE_DEPLOYMENT.quote);
            assert_eq!(fixture.taker, BASE_ROUTER);
        }
    }
}
