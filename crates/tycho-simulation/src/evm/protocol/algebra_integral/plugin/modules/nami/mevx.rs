//! The MEVX module of Nami's plugins: the gas of `afterSwap`, and the gas floor it enforces.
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
//!
//! The module can also revert the swap itself: with a router set, `afterSwap` requires
//! `gasleft() >= minGasLeft` of every sender except the module's executor and the senders its
//! admin exempts. The admin can raise the floor to 5M at any time. A route's gas limit is not
//! known when it is quoted, so a pool with a floor is not quoted.

use std::collections::HashMap;

use alloy::primitives::{Address, U256};
use tycho_common::{simulation::protocol_sim::BlockContext, Bytes};

use crate::{
    evm::protocol::algebra_integral::plugin::{
        composed::{GasModule, GateModule},
        modules::field_bytes,
    },
    protocol::errors::InvalidSnapshotError,
};

// The `afterSwap` figures below include the pool's call into the plugin it already called before
// the swap. They come from Nami's Base WETH/USDC pool `0x0E8AF367…7237` under the Base
// implementation `0xd1dfA0…a642`, less the 2.8k its farming incentive takes there. The build that
// follows it, `0x1DEc40…cF2E`, spends 138 gas less in `afterSwap`: 8 of 8 swaps of that pool
// around block 62.1M, replayed under both builds. Re-measure them when the plugin implementation
// or the router changes.

/// `afterSwap` with no router set. 12.0k: the swaps of blocks 61563353, 61571666 and 61577884,
/// replayed with `debug_traceCall` and the router overridden to zero, spent 14.8k in the hook.
const AFTER_SWAP_GAS: u64 = 12_000;
/// `afterSwap` with a router set and a call gas budget of zero, so the backrun call fails at
/// once. 17.4k: the same three swaps replayed with the budget overridden to zero spent 20.2k in
/// the hook.
const AFTER_SWAP_NO_BUDGET_GAS: u64 = 17_000;
/// `afterSwap` with a router set whose backrun check finds nothing. Measured at 44.3k: 47.1k for
/// the hook in 8 of 9 swaps of the pool between blocks 61560000 and 61622000. Swaps of Base pool
/// `0x337bEA70…B122` ranged from 36k to 63k. See the module docs for the backrun itself.
pub(crate) const AFTER_SWAP_ROUTER_GAS: u64 = 44_000;

/// What a plugin's MEVX module does in `afterSwap`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mevx {
    /// No router is set: `afterSwap` returns after reading it.
    NoRouter,
    /// A router is set.
    Router {
        /// `minGasLeft`: the gas `afterSwap` requires to be left, zero for no floor.
        min_gas_left: U256,
        /// `callGasBudget`: the gas the backrun call gets, zero for a call that fails at once.
        call_gas_budget: U256,
    },
}

impl Mevx {
    /// Reads `mevx/router`, zero while no router is set, and the router's `mevx/min_gas_left`
    /// and `mevx/call_gas_budget`.
    ///
    /// Fails when an attribute is missing or has the wrong width.
    pub fn from_attributes(
        attributes: &HashMap<String, Bytes>,
    ) -> Result<Self, InvalidSnapshotError> {
        let router = Address::from(field_bytes::<20>(attributes, "mevx/router")?);
        let min_gas_left = U256::from_be_bytes(field_bytes::<32>(attributes, "mevx/min_gas_left")?);
        let call_gas_budget =
            U256::from_be_bytes(field_bytes::<32>(attributes, "mevx/call_gas_budget")?);
        if router.is_zero() {
            return Ok(Self::NoRouter);
        }
        Ok(Self::Router { min_gas_left, call_gas_budget })
    }
}

impl GateModule for Mevx {
    fn swaps_enabled(&self, _block: &BlockContext) -> bool {
        match self {
            Self::NoRouter => true,
            Self::Router { min_gas_left, call_gas_budget: _ } => min_gas_left.is_zero(),
        }
    }

    fn clone_box(&self) -> Box<dyn GateModule> {
        Box::new(*self)
    }
}

impl GasModule for Mevx {
    fn gas(&self) -> u64 {
        match self {
            Self::NoRouter => AFTER_SWAP_GAS,
            Self::Router { min_gas_left: _, call_gas_budget } if call_gas_budget.is_zero() => {
                AFTER_SWAP_NO_BUDGET_GAS
            }
            Self::Router { min_gas_left: _, call_gas_budget: _ } => AFTER_SWAP_ROUTER_GAS,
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

    /// Router of plugin 0xb0918bddea10fcc127bbe816725b2be536cebb8a on Robinhood at block
    /// 118127446.
    const ROUTER: [u8; 20] = alloy::hex!("011242bf9f5c4832f152be5a5838daae40e0405c");
    /// `callGasBudget` of the Base plugins sampled: 5M.
    const BUDGET: u64 = 5_000_000;

    fn word(value: u64) -> Vec<u8> {
        U256::from(value)
            .to_be_bytes::<32>()
            .to_vec()
    }

    fn attributes(
        router: &[u8],
        min_gas_left: u64,
        call_gas_budget: u64,
    ) -> HashMap<String, Bytes> {
        HashMap::from([
            ("mevx/router".to_string(), Bytes::from(router.to_vec())),
            ("mevx/min_gas_left".to_string(), Bytes::from(word(min_gas_left))),
            ("mevx/call_gas_budget".to_string(), Bytes::from(word(call_gas_budget))),
        ])
    }

    #[rstest]
    #[case::router_set(attributes(&ROUTER, 0, BUDGET), 44_000)]
    #[case::router_without_budget(attributes(&ROUTER, 0, 0), 17_000)]
    #[case::router_cleared(attributes(&[0; 20], 0, BUDGET), 12_000)]
    fn after_swap_gas_depends_on_the_router_and_its_budget(
        #[case] attributes: HashMap<String, Bytes>,
        #[case] gas: u64,
    ) {
        let module = Mevx::from_attributes(&attributes).expect("the module should decode");

        assert_eq!(module.gas(), gas);
    }

    #[rstest]
    #[case::no_floor(attributes(&ROUTER, 0, BUDGET), true)]
    #[case::floor(attributes(&ROUTER, 1, BUDGET), false)]
    #[case::the_highest_floor(attributes(&ROUTER, 5_000_000, BUDGET), false)]
    // Without a router `afterSwap` returns before it reads the floor.
    #[case::floor_without_router(attributes(&[0; 20], 5_000_000, BUDGET), true)]
    fn a_gas_floor_stops_the_pool_from_quoting(
        #[case] attributes: HashMap<String, Bytes>,
        #[case] enabled: bool,
    ) {
        let module = Mevx::from_attributes(&attributes).expect("the module should decode");

        assert_eq!(module.swaps_enabled(&BlockContext::new(1, 1)), enabled);
    }

    #[rstest]
    #[case::router("mevx/router", vec![0x01; 32])]
    #[case::floor("mevx/min_gas_left", vec![0x01; 20])]
    #[case::budget("mevx/call_gas_budget", vec![0x01; 31])]
    fn wrong_width_is_rejected(#[case] name: &str, #[case] value: Vec<u8>) {
        let mut attributes = attributes(&ROUTER, 0, BUDGET);
        attributes.insert(name.to_string(), Bytes::from(value));

        let error =
            Mevx::from_attributes(&attributes).expect_err("a wrong width should not decode");

        let InvalidSnapshotError::ValueError(message) = error else {
            panic!("expected a value error, got {error:?}");
        };
        assert!(message.contains(name), "{message}");
    }

    #[test]
    fn missing_floor_is_rejected() {
        let mut attributes = attributes(&ROUTER, 0, BUDGET);
        attributes.remove("mevx/min_gas_left");

        let error = Mevx::from_attributes(&attributes).expect_err("the floor is required");

        let InvalidSnapshotError::MissingAttribute(name) = error else {
            panic!("expected a missing attribute, got {error:?}");
        };
        assert_eq!(name, "mevx/min_gas_left");
    }
}
