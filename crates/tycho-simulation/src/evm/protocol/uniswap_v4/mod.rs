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
