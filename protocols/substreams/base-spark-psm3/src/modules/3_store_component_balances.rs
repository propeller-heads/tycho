use itertools::Itertools;
use substreams::{
    scalar::BigInt,
    store::{StoreSetSum, StoreSetSumBigInt},
};
use tycho_substreams::prelude::*;

/// The component's absolute balance per token: `map_absolute_balances` entries set it,
/// `map_balance_deltas` entries add to it, applied in ordinal order. Keys are
/// `<component id>:<token hex>`.
#[substreams::handlers::store]
pub fn store_component_balances(
    deltas: BlockBalanceDeltas,
    absolutes: BlockBalanceDeltas,
    store: StoreSetSumBigInt,
) {
    for (op, entry) in in_ordinal_order(deltas, absolutes) {
        let key = balance_key(&entry.component_id, &entry.token);
        let value = BigInt::from_signed_bytes_be(&entry.delta);
        match op {
            Op::Add => store.sum(entry.ord, key, value),
            Op::Set => store.set(entry.ord, key, value),
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Op {
    Add,
    Set,
}

/// Both inputs are each in ordinal order (built in one pass over the block); an absolute value
/// at the same ordinal as a delta is applied after it.
fn in_ordinal_order(
    deltas: BlockBalanceDeltas,
    absolutes: BlockBalanceDeltas,
) -> impl Iterator<Item = (Op, BalanceDelta)> {
    deltas
        .balance_deltas
        .into_iter()
        .map(|d| (Op::Add, d))
        .merge_by(
            absolutes
                .balance_deltas
                .into_iter()
                .map(|d| (Op::Set, d)),
            |(_, a), (_, b)| a.ord <= b.ord,
        )
}

fn balance_key(component_id: &[u8], token: &[u8]) -> String {
    format!("{}:{}", String::from_utf8_lossy(component_id), hex::encode(token))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entries(ords: &[u64]) -> BlockBalanceDeltas {
        BlockBalanceDeltas {
            balance_deltas: ords
                .iter()
                .map(|&ord| BalanceDelta { ord, ..Default::default() })
                .collect(),
        }
    }

    #[test]
    fn sets_and_adds_interleave_by_ordinal() {
        let order: Vec<_> = in_ordinal_order(entries(&[21, 22, 41]), entries(&[20, 30]))
            .map(|(op, entry)| (op, entry.ord))
            .collect();
        assert_eq!(
            order,
            vec![(Op::Set, 20), (Op::Add, 21), (Op::Add, 22), (Op::Set, 30), (Op::Add, 41)]
        );
    }

    #[test]
    fn key_is_component_id_and_token_hex() {
        assert_eq!(
            balance_key(b"0x1601843c5e9bc251a3272907010afa41fa18347e", &[0x83, 0x35]),
            "0x1601843c5e9bc251a3272907010afa41fa18347e:8335"
        );
    }
}
