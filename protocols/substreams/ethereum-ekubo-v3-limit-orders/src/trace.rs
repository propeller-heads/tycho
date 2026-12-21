//! The level sizes a transaction writes.
use substreams_ethereum::pb::eth::v2::TransactionTrace;

use crate::book::{word, Address, Band, Book, LevelSlot, Word};

/// A write of one size of one level: what the slot held before and after it.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct LevelWrite {
    pub(crate) band: Band,
    pub(crate) slot: LevelSlot,
    pub(crate) old: Word,
    pub(crate) new: Word,
    pub(crate) ordinal: u64,
}

/// The level sizes the transaction's calls to `limit_orders` write, reverted calls left out, in
/// the order they are written.
///
/// A write counts when it is to the storage of `limit_orders`, and the book is read from the input
/// of the call that makes it. The writes come out in ordinal order without a sort: the contract
/// calls nothing but Core's `updateSavedBalances`, which calls nothing, so its calls never nest
/// and each one's writes precede the next one's.
pub(crate) fn level_writes<'a>(
    tx: &'a TransactionTrace,
    limit_orders: &'a Address,
) -> impl Iterator<Item = LevelWrite> + 'a {
    tx.calls
        .iter()
        .filter(move |call| !call.state_reverted && call.address == limit_orders)
        .filter_map(|call| Some((Book::from_call_input(&call.input)?, call)))
        .flat_map(move |(book, call)| {
            call.storage_changes
                .iter()
                .filter(move |change| change.address == limit_orders)
                .filter_map(move |change| {
                    let slot = LevelSlot::decode(&book, &change.key)?;
                    Some(LevelWrite {
                        band: Band { book, word: slot.band() },
                        slot,
                        old: slot.size(&word(&change.old_value)?),
                        new: slot.size(&word(&change.new_value)?),
                        ordinal: change.ordinal,
                    })
                })
        })
}
