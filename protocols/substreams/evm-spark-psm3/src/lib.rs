// The `#[substreams::handlers::*]` macros expand into functions that dereference the raw pointers
// the Substreams runtime passes in, which this lint flags at every handler.
#![allow(clippy::not_unsafe_ptr_arg_deref)]
pub mod abi;
mod allowance;
mod config;
mod encoding;
mod modules;
mod scope;
#[cfg(test)]
mod testing;
mod tracking;

pub use modules::*;
