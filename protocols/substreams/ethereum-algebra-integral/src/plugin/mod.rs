//! Plugins of Algebra Integral pools.
//!
//! A plugin implementation is a set of modules behind one contract, and each module keeps its
//! configuration at slots fixed by its code. [`modules`] lists those slots per module;
//! [`attributes`] turns a plugin's storage writes into the pool's attributes.
//! [`beacon`] finds the implementation a plugin runs, which is what the simulation picks its
//! modules by. [`changes`] is the entry point: a pool's plugin attributes from one transaction.

use substreams_ethereum::pb::eth::v2::{Call, TransactionTrace};

pub(crate) mod attributes;
pub(crate) mod beacon;
pub(crate) mod changes;
pub(crate) mod modules;
pub(crate) mod storage;
#[cfg(test)]
pub(crate) mod test_support;

/// The calls of `trx` whose state changes were kept: the package reads logs, writes and
/// creations from these only.
pub(crate) fn live_calls(trx: &TransactionTrace) -> impl Iterator<Item = &Call> {
    trx.calls
        .iter()
        .filter(|call| !call.state_reverted)
}
