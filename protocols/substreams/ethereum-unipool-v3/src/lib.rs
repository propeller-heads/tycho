// The `substreams::handlers` macros expand to `pub fn`s taking raw pointers.
#![allow(clippy::not_unsafe_ptr_arg_deref)]
//! UniPool V3 pairs: one component per pair the factory creates, with every field a swap of the
//! pinned implementation reads or writes as a state attribute (`state.rs`), decoded from the
//! pair's storage writes at the compiler's layout (`layout.rs`), and the pair's balance of each
//! token, from the tokens' `Transfer` logs (and WETH's `Deposit` and `Withdrawal`).
//!
//! The ticks whose mapping entries hold state cannot be read back from a storage write (a slot is
//! a hash): once one of the four naming events of `ticks.rs` names a tick (an order placed,
//! liquidity deposited, a loan taken or moved), the package records the slots that are the tick's
//! own, and each transaction reads the named ticks its written slots and its logs bring in
//! (`owners.rs`).
//!
//! A `File.sol:line` is a line of the implementation's source as verified on Sourcify (the Arbitrum
//! implementation, at the same address, has the same code hash):
//! <https://repo.sourcify.dev/1/0xe9a6bec51b484f5eb55b0528616e4378fa3080d7>.

pub mod abi;
pub mod layout;
pub mod modules;
pub mod owners;
pub mod pb;
pub mod state;
pub mod ticks;

#[cfg(test)]
mod replay;

pub use modules::*;

use crate::pb::unipool::v3::Transaction;
use substreams_ethereum::pb::eth::v2::TransactionTrace;

impl From<&TransactionTrace> for Transaction {
    fn from(value: &TransactionTrace) -> Self {
        Self {
            hash: value.hash.clone(),
            from: value.from.clone(),
            to: value.to.clone(),
            index: value.index.into(),
        }
    }
}

impl From<&Transaction> for tycho_substreams::prelude::Transaction {
    fn from(value: &Transaction) -> Self {
        Self {
            hash: value.hash.clone(),
            from: value.from.clone(),
            to: value.to.clone(),
            index: value.index,
        }
    }
}
