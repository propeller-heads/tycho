//! Every pair slot ever written, under `{pair}{slot}`, at the ordinal of its last write in each
//! transaction: read back at a transaction's first ordinal, it is the pair's storage before that
//! transaction. A pair's storage is all zero before its creation (it is created by CREATE2 and has
//! no code before), and the package starts before the first pair, so it holds every nonzero slot.
//!
//! And which slots are each named tick's own: when a naming event of the pair first names a tick
//! in a block, a marker under `{pair}:t{tick}` and the owner of each of the tick's 9 static slots
//! under `{pair}:o{slot}` (`owners.rs`). A key's value depends on the key alone, so a tick named
//! again writes the same values, and none is ever removed.

use std::collections::HashSet;

use substreams::store::{StoreNew, StoreSet, StoreSetRaw};

use crate::{
    modules::{named_key, owner_key, slot_key},
    owners::static_owners,
    pb::unipool::v3::PairTxs,
};

#[substreams::handlers::store]
pub fn store_pair_slots(pair_txs: PairTxs, store: StoreSetRaw) {
    for (ordinal, key, value) in pair_slot_writes(&pair_txs) {
        store.set(ordinal, key, &value);
    }
}

/// The block's operations, sorted by ordinal: for each transaction, at its first ordinal, the
/// marker and the 9 static owners of each tick its naming events name for the first time in the
/// block, and its writes at their own ordinals, all above it.
///
/// A read at a transaction's first ordinal walks the block's deltas back from the last and stops
/// at the first one at or below that ordinal, so it is the storage before the transaction only if
/// no delta at or below it comes after a delta of the transaction or of a later one. Laid out
/// `PairTx` by `PairTx`, that fails: a transaction's writes keep `map_pair_txs`'s slot order, not
/// the order they ran in, and its writes to one pair come before its markers for the next pair,
/// which share its first ordinal. The stable sort puts every operation in place, a transaction's
/// markers still before its writes, so the reads do not depend on the store sorting them.
pub fn pair_slot_writes(pair_txs: &PairTxs) -> Vec<(u64, String, Vec<u8>)> {
    let mut named = HashSet::new();
    let mut out = Vec::new();
    for tx in &pair_txs.txs {
        for &tick in &tx.ticks {
            if !named.insert((tx.pair.as_slice(), tick)) {
                continue;
            }
            out.push((tx.begin_ordinal, named_key(&tx.pair, tick), tick.to_be_bytes().to_vec()));
            out.extend(
                static_owners(tick)
                    .into_iter()
                    .map(|(slot, owner)| {
                        (tx.begin_ordinal, owner_key(&tx.pair, &slot), owner.encode())
                    }),
            );
        }
        out.extend(
            tx.writes
                .iter()
                .map(|w| (w.ordinal, slot_key(&tx.pair, &w.slot), w.value.clone())),
        );
    }
    out.sort_by_key(|(ordinal, _, _)| *ordinal);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pb::unipool::v3::{PairTx, SlotWrite};

    fn write(slot: u8, ordinal: u64) -> SlotWrite {
        SlotWrite { slot: vec![slot; 32], value: vec![1; 32], ordinal }
    }

    fn markers(pair: &[u8], tick: i32, ordinal: u64) -> Vec<(u64, String, Vec<u8>)> {
        let mut out = vec![(ordinal, named_key(pair, tick), tick.to_be_bytes().to_vec())];
        out.extend(
            static_owners(tick)
                .into_iter()
                .map(|(slot, owner)| (ordinal, owner_key(pair, &slot), owner.encode())),
        );
        out
    }

    /// Two transactions of one pair naming -49, then a third naming 451: -49 is registered once,
    /// at the first one's first ordinal, before that transaction's writes; the first transaction's
    /// two writes ran in the opposite order of their slots, and come out in the order they ran.
    #[test]
    fn test_registers_each_named_tick_once_per_block_before_its_writes() {
        let pair = vec![0x11; 20];
        let tx = |begin: u64, ticks: Vec<i32>, writes: Vec<SlotWrite>| PairTx {
            pair: pair.clone(),
            writes,
            ticks,
            begin_ordinal: begin,
            ..Default::default()
        };
        let pair_txs = PairTxs {
            txs: vec![
                tx(3, vec![-49, -49], vec![write(1, 6), write(2, 4)]),
                tx(10, vec![-49], vec![write(10, 11)]),
                tx(20, vec![451], vec![write(20, 21)]),
            ],
        };
        let ops = pair_slot_writes(&pair_txs);
        let mut expected = markers(&pair, -49, 3);
        expected.push((4, slot_key(&pair, &[2; 32]), vec![1; 32]));
        expected.push((6, slot_key(&pair, &[1; 32]), vec![1; 32]));
        expected.push((11, slot_key(&pair, &[10; 32]), vec![1; 32]));
        expected.extend(markers(&pair, 451, 20));
        expected.push((21, slot_key(&pair, &[20; 32]), vec![1; 32]));
        assert_eq!(ops, expected);
    }

    /// One transaction that writes pair 0x11 and deposits at a new tick of pair 0x22: the second
    /// pair's markers, at the transaction's first ordinal, come before the first pair's write, so a
    /// read of the first pair at that ordinal stops before its write whatever the store's order.
    #[test]
    fn test_puts_a_transactions_markers_before_its_writes_to_every_pair() {
        let (a, b) = (vec![0x11; 20], vec![0x22; 20]);
        let pair_txs = PairTxs {
            txs: vec![
                PairTx {
                    pair: a.clone(),
                    writes: vec![write(1, 12)],
                    begin_ordinal: 10,
                    ..Default::default()
                },
                PairTx {
                    pair: b.clone(),
                    writes: vec![write(2, 15)],
                    ticks: vec![5],
                    begin_ordinal: 10,
                    ..Default::default()
                },
            ],
        };
        let mut expected = markers(&b, 5, 10);
        expected.push((12, slot_key(&a, &[1; 32]), vec![1; 32]));
        expected.push((15, slot_key(&b, &[2; 32]), vec![1; 32]));
        assert_eq!(pair_slot_writes(&pair_txs), expected);
    }
}
