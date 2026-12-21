//! The MEVX module of Nami's plugins: the gas of `afterSwap`.
//!
//! `afterSwap` asks the module's router for a backrun when one is set, and returns after its
//! checks otherwise.
//!
//! A backrun is a state effect no quote models. When the router finds one, `afterSwap` arbitrages
//! this pool against other venues inside the user's swap. The user's output is unchanged, but
//! the backrun trades those venues in the direction the user just traded this pool, so a later
//! leg of the route, on this pool or another pool of the pair, is priced from a state it has
//! moved. Whether a backrun fires depends on the other venues' state, so no single pool's quote
//! can model it.
//!
//! Its gas, up to the module's call gas budget (5M at most), is not in the quote and can be many
//! times the 44k charged for the check. A failing backrun cannot revert the swap: it runs in a
//! capped call whose failure is ignored. But a gas limit estimated while no arbitrage existed
//! can leave the route too little gas once a backrun spends its share, so a transaction through
//! these pools needs gas headroom.

use std::collections::HashMap;

use alloy::primitives::Address;
use tycho_common::Bytes;

use crate::{
    evm::protocol::algebra_integral::plugin::{composed::GasModule, modules::field_bytes},
    protocol::errors::InvalidSnapshotError,
};

/// `afterSwap` with no router set, including the pool's call into the plugin it already called
/// before the swap. Measured at 9.1k on Nami's Base WETH/USDC pool `0x0E8AF367…7237`, traced on
/// a fork at block 52562900, under the Base build before both registered ones. The pools had a
/// router in every later measurement, those of `AFTER_SWAP_ROUTER_GAS` included.
const AFTER_SWAP_GAS: u64 = 9_000;
/// `afterSwap` with a router set whose backrun check finds nothing. Measured at 44.3k on the
/// Base implementation `0xd1dfA0…a642`: 47.1k for the hook in 8 of 9 swaps of pool
/// `0x0E8AF367…7237` between blocks 61560000 and 61622000, less the 2.8k its farming incentive
/// takes there. Swaps of Base pool `0x337bEA70…B122` ranged from 36k to 63k. See the module docs
/// for the backrun itself.
///
/// The build that follows it, `0x1DEc40…cF2E`, spends 138 gas less in `afterSwap`: 8 of 8 swaps
/// of that pool around block 62.1M, replayed under both builds.
///
/// Re-measure both when the plugin implementation or the router changes.
pub(crate) const AFTER_SWAP_ROUTER_GAS: u64 = 44_000;

/// Whether a plugin's MEVX module has a router to ask.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Mevx {
    router_set: bool,
}

impl Mevx {
    /// Reads `mevx/router`, which is zero while no router is set.
    ///
    /// Fails when the attribute is missing or is not an address.
    pub fn from_attributes(
        attributes: &HashMap<String, Bytes>,
    ) -> Result<Self, InvalidSnapshotError> {
        let router = Address::from(field_bytes::<20>(attributes, "mevx/router")?);
        Ok(Self { router_set: !router.is_zero() })
    }
}

impl GasModule for Mevx {
    fn gas(&self) -> u64 {
        if self.router_set {
            AFTER_SWAP_ROUTER_GAS
        } else {
            AFTER_SWAP_GAS
        }
    }

    fn clone_box(&self) -> Box<dyn GasModule> {
        Box::new(*self)
    }
}

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::*;

    fn attributes(router: &[u8]) -> HashMap<String, Bytes> {
        HashMap::from([("mevx/router".to_string(), Bytes::from(router.to_vec()))])
    }

    #[rstest]
    // Plugin 0xb0918bddea10fcc127bbe816725b2be536cebb8a on Robinhood at block 118127446.
    #[case::router_set(attributes(&alloy::hex!("011242bf9f5c4832f152be5a5838daae40e0405c")), 44_000)]
    #[case::router_cleared(attributes(&[0; 20]), 9_000)]
    fn after_swap_gas_depends_on_the_router(
        #[case] attributes: HashMap<String, Bytes>,
        #[case] gas: u64,
    ) {
        let module = Mevx::from_attributes(&attributes).expect("the router should decode");

        assert_eq!(module.gas(), gas);
    }

    #[test]
    fn wrong_width_is_rejected() {
        let error = Mevx::from_attributes(&attributes(&[0x01; 32]))
            .expect_err("a 32-byte router should not decode");

        let InvalidSnapshotError::ValueError(message) = error else {
            panic!("expected a value error, got {error:?}");
        };
        assert!(message.contains("mevx/router"), "{message}");
    }
}
