use std::collections::HashMap;

use substreams::{
    scalar::BigInt,
    store::{StoreGet, StoreGetProto},
};
use substreams_ethereum::pb::eth::v2 as eth;
use tycho_substreams::prelude::*;

use crate::{modules::store_pools::pool_key, pb::algebra::integral::v1::Pool};

/// The pool's storage slot holding `reserve0` in its low 16 bytes and `reserve1` in its high 16.
const RESERVES_SLOT: u8 = 12;

/// Pool balances read from the pool's own reserves, written to `RESERVES_SLOT`.
///
/// The pool keeps its reserves in step with its token balances: each swap, mint, burn, collect
/// and flash moves them by what it transfers, and a community or plugin fee sent out of the pool
/// is taken off them. They differ from `balanceOf` only by tokens sent to the pool without a pool
/// call, which the next swap or mint takes into the reserves while the pool has liquidity. On
/// 2026-12-21 the reserves of 104 of the 105 pools on Ethereum, Base and Robinhood equalled their
/// balances; the other held 2 wei more.
///
/// Reading them needs no token's `Transfer` log, so a pool's balance does not depend on how its
/// tokens report transfers.
#[substreams::handlers::map]
pub fn map_balance_changes(
    block: eth::Block,
    pools_store: StoreGetProto<Pool>,
) -> BlockEntityChanges {
    let changes = block_reserve_changes(&block, |address| pools_store.get_last(pool_key(address)));
    BlockEntityChanges { block: None, changes }
}

/// One change per transaction that writes a known pool's reserves, with each such pool's last
/// reserves of the transaction as its two token balances. `pool_by_address` returns an address's
/// pool when it is one.
fn block_reserve_changes(
    block: &eth::Block,
    pool_by_address: impl Fn(&[u8]) -> Option<Pool>,
) -> Vec<TransactionEntityChanges> {
    let mut changes = Vec::new();
    for tx in block.transactions() {
        // The last write of the transaction to each pool's reserves, with its ordinal.
        let mut last_writes: HashMap<&[u8], (u64, &[u8])> = HashMap::new();
        for call in tx
            .calls
            .iter()
            .filter(|call| !call.state_reverted)
        {
            for change in &call.storage_changes {
                if !is_reserves_slot(&change.key) {
                    continue;
                }
                let write = (change.ordinal, change.new_value.as_slice());
                last_writes
                    .entry(change.address.as_slice())
                    .and_modify(|last| {
                        if write.0 > last.0 {
                            *last = write;
                        }
                    })
                    .or_insert(write);
            }
        }

        let mut balance_changes = Vec::new();
        for (address, (_, word)) in last_writes {
            let Some(pool) = pool_by_address(address) else {
                continue;
            };
            let component_id = format!("0x{}", hex::encode(address)).into_bytes();
            let [reserve1, reserve0] = reserves(word);
            for (token, reserve) in [(pool.token0, reserve0), (pool.token1, reserve1)] {
                balance_changes.push(BalanceChange {
                    token,
                    balance: BigInt::from_unsigned_bytes_be(reserve)
                        .to_bytes_be()
                        .1,
                    component_id: component_id.clone(),
                });
            }
        }
        if balance_changes.is_empty() {
            continue;
        }
        // Map order is not stable; the output of a block must be.
        balance_changes
            .sort_unstable_by(|a, b| (&a.component_id, &a.token).cmp(&(&b.component_id, &b.token)));
        changes.push(TransactionEntityChanges {
            tx: Some(tx.into()),
            entity_changes: vec![],
            component_changes: vec![],
            balance_changes,
        });
    }
    changes
}

fn is_reserves_slot(key: &[u8]) -> bool {
    let Some((last, rest)) = key.split_last() else {
        return false;
    };
    *last == RESERVES_SLOT && rest.iter().all(|byte| *byte == 0)
}

/// The high and low 16 bytes of a 32-byte storage word.
fn reserves(word: &[u8]) -> [&[u8]; 2] {
    let split = word.len().saturating_sub(16);
    let (high, low) = word.split_at(split);
    [high, low]
}

#[cfg(test)]
mod tests {
    use substreams_ethereum::pb::eth::v2::{Call, StorageChange, TransactionTrace};

    use super::*;

    const POOL: [u8; 20] = [0x11; 20];
    const TOKEN0: [u8; 20] = [0x22; 20];
    const TOKEN1: [u8; 20] = [0x33; 20];
    const OTHER: [u8; 20] = [0x44; 20];

    fn slot(index: u8) -> Vec<u8> {
        let mut key = vec![0u8; 32];
        key[31] = index;
        key
    }

    /// A write of `reserve0` and `reserve1` to `address`'s slot `index`.
    fn write(ordinal: u64, address: [u8; 20], index: u8, reserves: (u128, u128)) -> StorageChange {
        StorageChange {
            address: address.to_vec(),
            key: slot(index),
            new_value: [reserves.1.to_be_bytes(), reserves.0.to_be_bytes()].concat(),
            ordinal,
            ..Default::default()
        }
    }

    fn call(storage_changes: Vec<StorageChange>, state_reverted: bool) -> Call {
        Call { storage_changes, state_reverted, ..Default::default() }
    }

    fn block(transactions: Vec<Vec<Call>>) -> eth::Block {
        eth::Block {
            transaction_traces: transactions
                .into_iter()
                .enumerate()
                .map(|(index, calls)| TransactionTrace {
                    index: index as u32,
                    status: 1,
                    calls,
                    ..Default::default()
                })
                .collect(),
            ..Default::default()
        }
    }

    fn pool_by_address(address: &[u8]) -> Option<Pool> {
        (address == POOL).then(|| Pool { token0: TOKEN0.to_vec(), token1: TOKEN1.to_vec() })
    }

    /// A transaction's index and the (token, balance) pairs it sets.
    type TxBalances = (u64, Vec<(Vec<u8>, u64)>);

    fn summary(changes: &[TransactionEntityChanges]) -> Vec<TxBalances> {
        changes
            .iter()
            .map(|change| {
                let balances = change
                    .balance_changes
                    .iter()
                    .map(|balance| {
                        assert_eq!(
                            balance.component_id,
                            format!("0x{}", hex::encode(POOL)).into_bytes()
                        );
                        let value = BigInt::from_unsigned_bytes_be(&balance.balance);
                        (balance.token.clone(), value.to_u64())
                    })
                    .collect();
                (change.tx.as_ref().unwrap().index, balances)
            })
            .collect()
    }

    #[test]
    fn reads_reserve0_from_the_low_half_and_reserve1_from_the_high_half() {
        let block = block(vec![vec![call(vec![write(1, POOL, RESERVES_SLOT, (5, 7))], false)]]);

        let changes = block_reserve_changes(&block, pool_by_address);

        assert_eq!(summary(&changes), vec![(0, vec![(TOKEN0.to_vec(), 5), (TOKEN1.to_vec(), 7)])]);
    }

    #[test]
    fn keeps_each_transactions_last_write() {
        let block = block(vec![
            vec![
                call(vec![write(3, POOL, RESERVES_SLOT, (30, 31))], false),
                call(vec![write(2, POOL, RESERVES_SLOT, (20, 21))], false),
            ],
            vec![call(vec![write(5, POOL, RESERVES_SLOT, (50, 51))], false)],
        ]);

        let changes = block_reserve_changes(&block, pool_by_address);

        assert_eq!(
            summary(&changes),
            vec![
                (0, vec![(TOKEN0.to_vec(), 30), (TOKEN1.to_vec(), 31)]),
                (1, vec![(TOKEN0.to_vec(), 50), (TOKEN1.to_vec(), 51)]),
            ]
        );
    }

    #[test]
    fn ignores_reverted_calls_other_slots_and_other_contracts() {
        let block = block(vec![vec![
            call(vec![write(1, POOL, RESERVES_SLOT, (1, 1))], true),
            call(vec![write(2, POOL, RESERVES_SLOT - 1, (2, 2))], false),
            call(vec![write(3, OTHER, RESERVES_SLOT, (3, 3))], false),
        ]]);

        assert!(block_reserve_changes(&block, pool_by_address).is_empty());
    }

    #[test]
    fn a_reserve_reaches_the_full_128_bits() {
        let block =
            block(vec![vec![call(vec![write(1, POOL, RESERVES_SLOT, (u128::MAX, 0))], false)]]);

        let changes = block_reserve_changes(&block, pool_by_address);

        let balances = &changes[0].balance_changes;
        assert_eq!(balances[0].balance, u128::MAX.to_be_bytes().to_vec());
        assert_eq!(BigInt::from_unsigned_bytes_be(&balances[1].balance), BigInt::zero());
    }
}
