//! What each successful transaction did to each pair: the last value of every slot it wrote in a
//! call that did not revert, and the ticks its logs name.

use std::collections::{BTreeMap, HashMap};

use anyhow::Result;
use substreams::store::{StoreGet, StoreGetProto};
use substreams_ethereum::pb::eth::v2 as eth;

use crate::{
    modules::pair_key,
    pb::unipool::v3::{Pair, PairTx, PairTxs, SlotWrite},
    ticks::{logged_tick, tick_of_log},
};

#[substreams::handlers::map]
pub fn map_pair_txs(block: eth::Block, pairs: StoreGetProto<Pair>) -> Result<PairTxs> {
    // one store read per address the block touches
    let mut known: HashMap<Vec<u8>, bool> = HashMap::new();
    let is_pair = |address: &[u8]| {
        *known
            .entry(address.to_vec())
            .or_insert_with(|| pairs.has_last(pair_key(address)))
    };
    Ok(pair_txs(&block, is_pair))
}

/// What one transaction did to one pair: each written slot's last value and ordinal, by slot, the
/// ticks its naming events name and every tick its logs name.
type PairActivity = (HashMap<Vec<u8>, (Vec<u8>, u64)>, Vec<i32>, Vec<i32>);

/// One `PairTx` per (successful transaction, pair it wrote to or logged from), in transaction
/// order. Storage writes and logs of reverted calls are left out: the chain undid them. Within a
/// transaction a slot's value is that of its write with the highest ordinal, the last executed
/// (a nested call's writes sit between its caller's in the call list).
pub fn pair_txs(block: &eth::Block, mut is_pair: impl FnMut(&[u8]) -> bool) -> PairTxs {
    let mut txs = Vec::new();
    for tx in block.transactions() {
        let mut by_pair: BTreeMap<Vec<u8>, PairActivity> = BTreeMap::new();
        for call in tx
            .calls
            .iter()
            .filter(|call| !call.state_reverted)
        {
            for change in &call.storage_changes {
                if !is_pair(&change.address) {
                    continue;
                }
                let writes = &mut by_pair
                    .entry(change.address.clone())
                    .or_default()
                    .0;
                match writes.get(&change.key) {
                    Some((_, ordinal)) if *ordinal > change.ordinal => {}
                    _ => {
                        writes
                            .insert(change.key.clone(), (change.new_value.clone(), change.ordinal));
                    }
                }
            }
            for log in &call.logs {
                if is_pair(&log.address) {
                    let activity = by_pair
                        .entry(log.address.clone())
                        .or_default();
                    activity.1.extend(tick_of_log(log));
                    activity.2.extend(logged_tick(log));
                }
            }
        }
        for (pair, (writes, ticks, logged_ticks)) in by_pair {
            let mut writes: Vec<SlotWrite> = writes
                .into_iter()
                .map(|(slot, (value, ordinal))| SlotWrite { slot, value, ordinal })
                .collect();
            writes.sort_by(|a, b| a.slot.cmp(&b.slot));
            txs.push(PairTx {
                tx: Some(tx.into()),
                pair,
                writes,
                ticks,
                begin_ordinal: tx.begin_ordinal,
                logged_ticks,
            });
        }
    }
    PairTxs { txs }
}

#[cfg(test)]
mod tests {
    use hex_literal::hex;

    use super::*;
    use crate::{
        layout::{int_key, tick_id, uint_key},
        ticks::ORDER_FILLED,
    };

    const PAIR: [u8; 20] = [0x11; 20];
    const OTHER: [u8; 20] = [0x22; 20];

    fn write(address: [u8; 20], slot: u8, value: u8, ordinal: u64) -> eth::StorageChange {
        eth::StorageChange {
            address: address.to_vec(),
            key: vec![slot; 32],
            old_value: vec![0; 32],
            new_value: vec![value; 32],
            ordinal,
        }
    }

    /// A `LiquidityDeposited` of the pair at `tick`.
    fn deposited(tick: i32) -> eth::Log {
        eth::Log {
            address: PAIR.to_vec(),
            topics: vec![
                hex!("9ebc87034089ff77fb6762f82e2dd4ee9b6d444420098beaee21c64f930d93ad").to_vec(),
                vec![0; 32],
                int_key(tick.into()).to_vec(),
            ],
            ..Default::default()
        }
    }

    /// An `OrderFilled` of the pair at `tick`, version 0.
    fn filled(tick: i32) -> eth::Log {
        eth::Log {
            address: PAIR.to_vec(),
            topics: vec![ORDER_FILLED.to_vec(), tick_id(tick, &uint_key(0)).to_vec()],
            ..Default::default()
        }
    }

    /// A slot's value is its write with the highest ordinal, whatever the order of the calls; a
    /// reverted call's writes and logs are left out, as are other contracts' writes. A fill names
    /// its tick among the logged ticks only.
    #[test]
    fn test_keeps_the_last_write_of_live_calls() {
        let call = |reverted: bool, storage_changes, logs| eth::Call {
            state_reverted: reverted,
            storage_changes,
            logs,
            ..Default::default()
        };
        let block = eth::Block {
            number: 10,
            transaction_traces: vec![eth::TransactionTrace {
                status: 1,
                begin_ordinal: 1,
                end_ordinal: 20,
                calls: vec![
                    call(
                        false,
                        vec![write(PAIR, 1, 2, 10), write(OTHER, 1, 3, 11)],
                        vec![deposited(-49)],
                    ),
                    call(false, vec![write(PAIR, 1, 1, 5)], vec![filled(451)]),
                    call(true, vec![write(PAIR, 2, 9, 7)], vec![deposited(7), filled(8)]),
                ],
                ..Default::default()
            }],
            ..Default::default()
        };
        let out = pair_txs(&block, |address| address == PAIR);
        assert_eq!(out.txs.len(), 1);
        let tx = &out.txs[0];
        assert_eq!(tx.pair, PAIR.to_vec());
        assert_eq!(
            tx.writes,
            vec![SlotWrite { slot: vec![1; 32], value: vec![2; 32], ordinal: 10 }]
        );
        assert_eq!(tx.ticks, vec![-49]);
        assert_eq!(tx.logged_ticks, vec![-49, 451]);
        assert_eq!(tx.begin_ordinal, 1);
    }
}
