//! Uniswap V4 hook handlers: analytic models of a pool's hook that let [`UniswapV4State`] price a
//! swap without simulating the hook's own EVM bytecode.
//!
//! [`hook_handler_creator`] keys the registry by `(Chain, hook address)`, since the same address
//! on two chains names two different deployments. A hook with a registered native handler always
//! uses it; an unregistered hook falls back to [`generic_vm_hook_handler`] on Ethereum and
//! Unichain only, and fails to decode everywhere else. [`angstrom`] is the native handler for
//! Angstrom's hook on Ethereum; [`pons_v2`] is the native handler for the Pons V2 MemeHook on
//! Robinhood; [`pancakeswap_clalpha`] is the native handler for PancakeSwap Infinity's
//! `CLAlphaHook` on BSC; [`pancakeswap_dual_yield`] the one for its `DualYieldHook` on BSC;
//! [`montra`] is the native handler for Montra's `LaunchHook` on Elysium,
//! and [`ascend`] the one for the Ascend launchpad's hook on Elysium.
//!
//! [`UniswapV4State`]: crate::evm::protocol::uniswap_v4::state::UniswapV4State

pub mod angstrom;
pub mod ascend;
pub mod generic_vm_hook_handler;
pub mod hook_handler;
pub mod hook_handler_creator;
mod launchpad;
pub mod models;
pub mod montra;
pub mod pancakeswap_clalpha;
pub mod pancakeswap_dual_yield;
pub mod pons_v2;
#[cfg(test)]
pub mod test_hook;
pub mod utils;
