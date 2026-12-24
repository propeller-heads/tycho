#![allow(clippy::not_unsafe_ptr_arg_deref)]

//! PancakeSwap Infinity CL pools whose hook is a `CLAlphaHook`, the hook Binance Alpha listings
//! launch their pools with, or the `DualYieldHook`, which adds a vault's liquidity just in time for
//! each swap.
//!
//! The CL package skips every pool with a swap hook; this package indexes these with the same
//! modules and attribute schema, plus:
//!
//! - `hooks` carries the real hook address, so `UniswapV4State` attaches the native handler
//!   registered for it;
//! - for `CLAlphaHook` pools, `alpha_start_timestamp` carries `poolStartedTimestamp[id]`
//!   (`variant_modules::alpha`);
//! - for `DualYieldHook` pools, the ticks, liquidity and balances come from the pool vault's bucket
//!   table, not the pool manager, and `paused` marks paused inflows
//!   (`variant_modules::dual_yield`).
//!
//! Solidity references are paths in `pancakeswap/infinity-core` at commit `7c04695f` and in the
//! verified hook sources on BscScan.

mod variant_modules;

// The CL package's handlers are `#[no_mangle]`, so linking the crate already exports them from
// this wasm; the manifest runs them for every module `variant_modules` does not define.
pub use base_pancakeswap_infinity_cl::*;
pub use variant_modules::*;
