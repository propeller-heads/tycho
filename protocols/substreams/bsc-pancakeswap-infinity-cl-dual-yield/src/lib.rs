#![allow(clippy::not_unsafe_ptr_arg_deref)]

//! PancakeSwap Infinity CL pools whose hook is the `DualYieldHook`, which keeps a pool's liquidity
//! in a vault that earns yield and adds it just in time for each swap.
//!
//! The CL package skips every pool with a swap hook. This package emits these pools with the CL
//! package's attribute schema, except that:
//!
//! - `hooks` carries the real hook address, so `UniswapV4State` attaches the native handler
//!   registered for it;
//! - the ticks, liquidity and balances come from the pool vault's bucket table, not the pool
//!   manager, and `paused` marks paused inflows (`modules::dual_yield`).
//!
//! Solidity references are the verified hook and vault sources on BscScan.

mod modules;

pub use modules::*;
