use tracing::debug;
use tycho_client::feed::synchronizer::ComponentWithState;

use crate::evm::protocol::utils::uniswap::lp_fee;

mod decoder;
pub mod hooks;
pub mod state;

/// Filters out pools whose pool key has the dynamic-fee flag.
///
/// Meant for the `uniswap_v4` system, whose pools get no hook handler. The LP fee of such a pool
/// is whatever its hook last set with `PoolManager.updateDynamicLPFee`. That call emits no event,
/// so the indexed state does not carry the fee, and the pool would be priced with a fee of 0.
///
/// A pool without a decodable `key_lp_fee` is kept, so that the decoder reports the problem.
/// [`ProtocolStreamBuilder`](crate::evm::stream::ProtocolStreamBuilder) applies this filter to
/// `uniswap_v4` alongside any filter function the caller passes.
pub fn dynamic_fee_filter_fn(component: &ComponentWithState) -> bool {
    let Some(Ok(fee)) = component
        .component
        .static_attributes
        .get("key_lp_fee")
        .map(|fee| u32::try_from(fee.clone()))
    else {
        return true;
    };
    if lp_fee::is_dynamic(fee) {
        debug!(
            component_id = %component.component.id,
            "filtering out Uniswap V4 pool with a dynamic LP fee"
        );
        return false;
    }
    true
}

/// Test-only: the recorded Robinhood Pons pool fixture, so the stream-decoder tests in
/// `crate::evm::decoder` can build the same snapshot this module's tests decode.
#[cfg(test)]
pub(crate) use decoder::pons_fixture;

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use rstest::rstest;
    use tycho_common::{
        models::protocol::{ProtocolComponent, ProtocolComponentState},
        Bytes,
    };

    use super::*;

    fn pool_with_static_attributes(static_attributes: &[(&str, Bytes)]) -> ComponentWithState {
        ComponentWithState {
            state: ProtocolComponentState::new("pool", HashMap::new(), HashMap::new()),
            component: ProtocolComponent {
                static_attributes: static_attributes
                    .iter()
                    .map(|(name, value)| (name.to_string(), value.clone()))
                    .collect(),
                ..Default::default()
            },
            component_tvl: None,
            entrypoints: Vec::new(),
        }
    }

    #[rstest]
    // The ALEO/USDT pool's `key_lp_fee`, as the `uniswap_v4` package emits it.
    #[case::dynamic_fee(Bytes::from(vec![0x00, 0x80, 0x00, 0x00]), false)]
    #[case::static_fee(Bytes::from(vec![0x0b, 0xb8]), true)]
    #[case::zero_fee(Bytes::from(vec![0x00]), true)]
    // Wider than a u32: kept, so the decoder reports it.
    #[case::undecodable_fee(Bytes::from(vec![0x01; 5]), true)]
    fn dynamic_fee_filter_drops_only_dynamic_fee_pools(#[case] fee: Bytes, #[case] kept: bool) {
        let pool = pool_with_static_attributes(&[("key_lp_fee", fee)]);

        assert_eq!(dynamic_fee_filter_fn(&pool), kept);
    }

    #[test]
    fn dynamic_fee_filter_keeps_pool_without_fee_attribute() {
        assert!(dynamic_fee_filter_fn(&pool_with_static_attributes(&[])));
    }
}
