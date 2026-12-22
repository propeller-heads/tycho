use anyhow::{anyhow, Result};
use itertools::Itertools;
use substreams::{
    scalar::BigInt,
    store::{StoreSetSum, StoreSetSumBigInt},
};
use tycho_substreams::prelude::*;

/// The component's absolute balance per token, and the pocket's USDC allowance to the PSM under
/// `crate::allowance::ALLOWANCE_TOKEN`, keyed by `balance_key`: `map_absolute_balances` entries
/// set a value and `map_balance_deltas` entries add to it, in ordinal order. Panics when an entry's
/// component id is not UTF-8, which the package's own maps never write.
#[substreams::handlers::store]
pub fn store_component_balances(
    deltas: BlockBalanceDeltas,
    absolutes: BlockBalanceDeltas,
    store: StoreSetSumBigInt,
) {
    for (op, entry) in merged_in_ordinal_order(deltas, absolutes) {
        let component_id = std::str::from_utf8(&entry.component_id)
            .expect("the package writes UTF-8 component ids");
        let key = balance_key(component_id, &entry.token);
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

/// Both inputs merged into one sequence by ordinal, deltas tagged `Add` and absolutes `Set`.
/// Each input is in ordinal order already. At equal ordinals the delta comes first, so the
/// absolute value is what the store keeps.
fn merged_in_ordinal_order(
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

/// The store key of a component's balance of `token`: `<component id>:<token hex>`.
pub(crate) fn balance_key(component_id: &str, token: &[u8]) -> String {
    format!("{component_id}:{}", hex::encode(token))
}

/// The component id and token of a [`balance_key`]. Fails when the key has no `:` or the token
/// is not hex.
pub(crate) fn parse_balance_key(key: &str) -> Result<(&str, Vec<u8>)> {
    let (component_id, token) = key
        .split_once(':')
        .ok_or_else(|| anyhow!("balance store key {key} has no `:` before the token"))?;
    let token = hex::decode(token)
        .map_err(|_not_hex| anyhow!("balance store key {key}: token is not hex"))?;
    Ok((component_id, token))
}

#[cfg(test)]
mod tests {
    use alloy_primitives::Address;
    use rstest::rstest;
    use substreams_ethereum::pb::eth::v2::{Block, Log};

    use super::*;
    use crate::{
        allowance::ALLOWANCE_TOKEN,
        config::Config,
        modules::{map_absolute_balances::absolute_values, map_balance_deltas::balance_deltas},
        testing::*,
    };

    fn entries(ords: &[u64]) -> BlockBalanceDeltas {
        BlockBalanceDeltas {
            balance_deltas: ords
                .iter()
                .map(|&ord| BalanceDelta { ord, ..Default::default() })
                .collect(),
        }
    }

    fn order(deltas: &[u64], absolutes: &[u64]) -> Vec<(Op, u64)> {
        merged_in_ordinal_order(entries(deltas), entries(absolutes))
            .map(|(op, entry)| (op, entry.ord))
            .collect()
    }

    #[test]
    fn test_sets_and_adds_interleave_by_ordinal() {
        assert_eq!(
            order(&[21, 22, 41], &[20, 30]),
            vec![(Op::Set, 20), (Op::Add, 21), (Op::Add, 22), (Op::Set, 30), (Op::Add, 41)]
        );
    }

    #[test]
    fn test_set_follows_a_delta_at_the_same_ordinal() {
        assert_eq!(order(&[12], &[12]), vec![(Op::Add, 12), (Op::Set, 12)]);
    }

    /// The allowance after `block`, from `before`, as the store computes it from both maps'
    /// entries while the pocket is `NEW_POCKET`.
    fn allowance_after(block: &Block, before: i64) -> BigInt {
        let config = base_config();
        let pocket = Some(NEW_POCKET.into());
        let deltas = balance_deltas(&config, block, pocket).unwrap();
        let no_balance_read = |_: &Config, _: Vec<u8>| -> BigInt { panic!("unexpected eth_call") };
        let no_allowance_read =
            |_: &Config, _: Address| -> BigInt { panic!("unexpected eth_call") };
        let absolutes =
            absolute_values(&config, block, pocket, no_balance_read, no_allowance_read).unwrap();
        merged_in_ordinal_order(
            BlockBalanceDeltas { balance_deltas: deltas },
            BlockBalanceDeltas { balance_deltas: absolutes },
        )
        .filter(|(_, entry)| entry.token == ALLOWANCE_TOKEN)
        .fold(BigInt::from(before), |value, (op, entry)| {
            let amount = BigInt::from_signed_bytes_be(&entry.delta);
            match op {
                Op::Add => value + amount,
                Op::Set => amount,
            }
        })
    }

    /// Within a block, the pocket's approvals and the PSM's spends apply in log order: a spend
    /// after an approval reduces the approved value, and an approval after a spend replaces it.
    #[rstest]
    #[case::approval_then_spend(
        vec![approval_log(USDC, NEW_POCKET, PSM, 500, 11), withdraw_log(USDC, USER, USER, 200, 12)],
        300
    )]
    #[case::spend_then_approval(
        vec![withdraw_log(USDC, USER, USER, 200, 11), approval_log(USDC, NEW_POCKET, PSM, 500, 12)],
        500
    )]
    #[case::spends_only(
        vec![withdraw_log(USDC, USER, USER, 200, 11), swap_log(USDS, USDC, USER, USER, 9, 9, 12)],
        791
    )]
    fn test_allowance_events_apply_in_log_order(#[case] logs: Vec<Log>, #[case] expected: i64) {
        let later = block(30_000_000, vec![tx(hash(5), 1, 10, 19, logs)]);
        assert_eq!(allowance_after(&later, 1000), BigInt::from(expected));
    }

    #[test]
    fn test_balance_key_is_component_id_and_token_hex() {
        let key = balance_key("0x1601843c5e9bc251a3272907010afa41fa18347e", &[0x83, 0x35]);
        assert_eq!(key, "0x1601843c5e9bc251a3272907010afa41fa18347e:8335");
        let (component_id, token) = parse_balance_key(&key).unwrap();
        assert_eq!(component_id, "0x1601843c5e9bc251a3272907010afa41fa18347e");
        assert_eq!(token, vec![0x83, 0x35]);
    }

    #[rstest]
    #[case::no_separator("0x16", "balance store key 0x16 has no `:` before the token")]
    #[case::token_not_hex("0x16:zz", "balance store key 0x16:zz: token is not hex")]
    fn test_parse_balance_key_rejects_malformed_keys(#[case] key: &str, #[case] expected: &str) {
        assert_eq!(
            parse_balance_key(key)
                .unwrap_err()
                .to_string(),
            expected
        );
    }
}
