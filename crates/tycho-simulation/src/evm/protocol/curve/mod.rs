//! Hybrid Curve implementation: pure-Rust quote math via the vendored `math` / `adapter` modules,
//! with pool state read from the locally indexed VM storage at decode and update time.
//!
//! `math` and `adapter` are vendored from the MIT-licensed `curve-math` / `curve-adapter` crates
//! (see `LICENSE-curve-math`); the post-MIT features (StableSwapSTETH, TwoCryptoV1 `eth_variant`,
//! the ALend `+1` `get_D` quirk) are re-derived from Curve's public Vyper sources.
pub mod adapter;
mod decoder;
mod math;
mod policy;
mod pool_memo;
mod state;
mod swap_to_price;
mod variant;
#[cfg(test)]
mod variant_tests;
mod vm;

pub use policy::{
    CurvePolicy, GrantFee, PolicyDecodeError, POLICY_ATTRIBUTE, POLICY_CONTROLLER_ATTRIBUTE,
    POLICY_GAIN_SHARE_ATTRIBUTE, POLICY_KILLED_ATTRIBUTE, POLICY_MAX_REPORT_AGE_ATTRIBUTE,
    POLICY_MIN_FEE_ATTRIBUTE, POLICY_ROUTER_ATTRIBUTE, POLICY_TOXIC_MARGIN_ATTRIBUTE,
    POLICY_VERSION_ATTRIBUTE,
};
pub use state::{CurveState, ReportedAmountOut};
pub use variant::resolve_variant;
pub use vm::{decode_raw_state, encode_raw_state, read_raw_pool_state, POOL_STATE_ADJUSTED};
