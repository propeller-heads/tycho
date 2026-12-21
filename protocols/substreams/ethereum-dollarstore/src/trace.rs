//! The storage writes and logs of successful transactions, counting only the calls that were not
//! reverted: per transaction, or the last write in a block.
use substreams_ethereum::pb::eth::v2::{Block, Log, StorageChange, TransactionTrace};

/// The storage writes of the transaction's calls that were not reverted.
pub(crate) fn storage_writes(tx: &TransactionTrace) -> impl Iterator<Item = &StorageChange> {
    tx.calls
        .iter()
        .filter(|call| !call.state_reverted)
        .flat_map(|call| call.storage_changes.iter())
}

/// The logs of the transaction: its receipt's, which hold the logs of its calls that were not
/// reverted, the same logs `Block::logs` gives the other modules.
pub(crate) fn logs(tx: &TransactionTrace) -> impl Iterator<Item = &Log> {
    tx.receipt
        .iter()
        .flat_map(|receipt| receipt.logs.iter())
}

/// The last ordinal at which a non-reverted call of a successful transaction in the block writes
/// `account`'s storage.
pub(crate) fn last_write_ordinal(block: &Block, account: &[u8]) -> Option<u64> {
    block
        .transactions()
        .flat_map(storage_writes)
        .filter(|change| change.address == account)
        .map(|change| change.ordinal)
        .max()
}
