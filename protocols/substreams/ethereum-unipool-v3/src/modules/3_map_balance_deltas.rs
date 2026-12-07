//! The pairs' token balance deltas: every `Transfer` of one of a pair's two tokens from or to the
//! pair, and WETH's `Deposit` to and `Withdrawal` from it, through
//! `tycho_substreams::balances::extract_balance_deltas_from_tx`.
//!
//! Every transaction of the block is read, not only those that call a pair: a plain transfer to
//! a pair moves its `balanceOf`, which the pair reads in a swap (`UniPoolPairClaim.sol:32-33`, the
//! orders' delivery budgets), so the simulation needs it. A log's token is checked first, against
//! the tokens of the pairs (`token_key` in `store_pairs`); only a log of one of them looks its
//! holders up as pairs. What moves a balance without such a log is in the README.

use std::{cell::RefCell, collections::HashMap};

use anyhow::Result;
use substreams::{
    scalar::BigInt,
    store::{StoreGet, StoreGetProto},
};
use substreams_ethereum::pb::eth::v2 as eth;
use tycho_substreams::{
    balances::extract_balance_deltas_from_tx,
    prelude::{BalanceDelta, BlockBalanceDeltas},
};

use crate::{
    modules::{pair_key, token_key},
    pb::unipool::v3::Pair,
};

/// A pair's two tokens.
type Tokens = [Vec<u8>; 2];

#[substreams::handlers::map]
pub fn map_balance_deltas(
    block: eth::Block,
    pairs: StoreGetProto<Pair>,
) -> Result<BlockBalanceDeltas> {
    // one store read per token the block's logs move, then one per holder of a pair's token
    let tokens: RefCell<HashMap<Vec<u8>, bool>> = RefCell::new(HashMap::new());
    let is_pair_token = |token: &[u8]| {
        *tokens
            .borrow_mut()
            .entry(token.to_vec())
            .or_insert_with(|| pairs.has_last(token_key(token)))
    };
    let holders: RefCell<HashMap<Vec<u8>, Option<Tokens>>> = RefCell::new(HashMap::new());
    let tokens_of = |holder: &[u8]| {
        holders
            .borrow_mut()
            .entry(holder.to_vec())
            .or_insert_with(|| {
                pairs
                    .get_last(pair_key(holder))
                    .map(pair_tokens)
            })
            .clone()
    };
    Ok(balance_deltas(&block, is_pair_token, tokens_of))
}

/// A pair's two tokens, in its own order.
pub fn pair_tokens(pair: Pair) -> Tokens {
    [pair.token0, pair.token1]
}

/// The deltas of every successful transaction, in block order, keyed by the pair's component id.
/// `is_pair_token` says whether an address is a token of some pair; `tokens_of` gives a pair's two
/// tokens, `None` for any other address, and is asked only about the holders of such a token.
pub fn balance_deltas(
    block: &eth::Block,
    is_pair_token: impl Fn(&[u8]) -> bool,
    tokens_of: impl Fn(&[u8]) -> Option<Tokens>,
) -> BlockBalanceDeltas {
    let deltas = block
        .transactions()
        .flat_map(|tx| {
            extract_balance_deltas_from_tx(tx, |token, holder| {
                is_pair_token(token) &&
                    tokens_of(holder).is_some_and(|tokens| tokens.iter().any(|t| t == token))
            })
        })
        .map(|delta| BalanceDelta {
            // extract_balance_deltas_from_tx names the holder in hex without `0x`
            component_id: format!("0x{}", String::from_utf8_lossy(&delta.component_id))
                .into_bytes(),
            ..delta
        });
    BlockBalanceDeltas { balance_deltas: one_per_log(deltas) }
}

/// The deltas with one per log, component and token, their sum. A `Transfer` from a pair to itself
/// is the only log that gives two (the value out, then in, at the log's ordinal), and
/// `tycho_substreams::balances::store_balance_changes` panics on a component and token whose
/// ordinal does not grow: anyone could stop the indexing with `transferFrom(pair, pair, 0)`, which
/// needs no allowance. Their sum, zero, is what the transfer does to the pair's `balanceOf`.
fn one_per_log(deltas: impl Iterator<Item = BalanceDelta>) -> Vec<BalanceDelta> {
    let mut out: Vec<BalanceDelta> = Vec::new();
    for delta in deltas {
        match out.last_mut() {
            // the two deltas of a log are consecutive, and the ordinals of a block distinct
            Some(last)
                if (last.ord, &last.component_id, &last.token) ==
                    (delta.ord, &delta.component_id, &delta.token) =>
            {
                let sum = BigInt::from_signed_bytes_be(&last.delta) +
                    BigInt::from_signed_bytes_be(&delta.delta);
                last.delta = sum.to_signed_bytes_be();
            }
            _ => out.push(delta),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use std::{cell::RefCell, collections::HashMap, rc::Rc};

    use substreams::store::{StoreAdd, StoreDelete, StoreNew};
    use substreams_ethereum::pb::eth::v2 as eth;
    use tycho_substreams::balances::store_balance_changes;

    use super::*;

    const PAIR: [u8; 20] = [0x61; 20];
    const USDC: [u8; 20] = [0xa0; 20];
    const USDT: [u8; 20] = [0xda; 20];
    const ALICE: [u8; 20] = [0xa1; 20];

    /// The `Transfer(address,address,uint256)` topic.
    const TRANSFER: [u8; 32] =
        hex_literal::hex!("ddf252ad1be2c89b69c2b068fc378daa952ba7f163c4a11628f55a4df523b3ef");

    fn word(address: &[u8; 20]) -> Vec<u8> {
        [vec![0; 12], address.to_vec()].concat()
    }

    fn transfer(
        token: [u8; 20],
        from: [u8; 20],
        to: [u8; 20],
        value: u64,
        ordinal: u64,
    ) -> eth::Log {
        let mut data = vec![0u8; 24];
        data.extend(value.to_be_bytes());
        eth::Log {
            address: token.to_vec(),
            topics: vec![TRANSFER.to_vec(), word(&from), word(&to)],
            data,
            ordinal,
            ..Default::default()
        }
    }

    /// One successful transaction emitting `logs`, in one call.
    fn block(logs: Vec<eth::Log>) -> eth::Block {
        let tx = eth::TransactionTrace {
            hash: vec![1; 32],
            status: 1,
            calls: vec![eth::Call { logs: logs.clone(), ..Default::default() }],
            receipt: Some(eth::TransactionReceipt { logs, ..Default::default() }),
            ..Default::default()
        };
        eth::Block { number: 1, transaction_traces: vec![tx], ..Default::default() }
    }

    /// The `add` store `store_balances` writes: the sum of the additions, by key.
    #[derive(Clone, Default)]
    struct Added(Rc<RefCell<HashMap<String, BigInt>>>);

    impl StoreNew for Added {
        fn new() -> Self {
            Self::default()
        }
    }

    impl StoreDelete for Added {}

    impl StoreAdd<BigInt> for Added {
        fn add<K: AsRef<str>>(&self, _ord: u64, key: K, value: BigInt) {
            let mut sums = self.0.borrow_mut();
            let sum = sums
                .entry(key.as_ref().to_string())
                .or_insert_with(BigInt::zero);
            *sum = sum.clone() + value;
        }

        fn add_many<K: AsRef<str>>(&self, ord: u64, keys: &Vec<K>, value: BigInt) {
            for key in keys {
                self.add(ord, key, value.clone());
            }
        }
    }

    impl Added {
        fn balance(&self, token: &[u8; 20]) -> BigInt {
            let key = format!("0x{}:{}", hex::encode(PAIR), hex::encode(token));
            self.0
                .borrow()
                .get(&key)
                .cloned()
                .unwrap_or_else(BigInt::zero)
        }
    }

    /// The deltas of `logs`, run through `store_balance_changes` as `store_balances` runs them.
    fn stored(logs: Vec<eth::Log>) -> (BlockBalanceDeltas, Added) {
        let deltas = balance_deltas(
            &block(logs),
            |token| [USDC, USDT].iter().any(|t| t == token),
            |holder| (holder == PAIR).then(|| [USDC.to_vec(), USDT.to_vec()]),
        );
        let store = Added::default();
        store_balance_changes(deltas.clone(), store.clone());
        (deltas, store)
    }

    /// A transfer from the pair to itself, of nothing or of some, leaves its balance as it was and
    /// stores one delta of zero, between transfers to and from the pair.
    #[test]
    fn test_a_transfer_from_the_pair_to_itself_nets_to_zero() {
        for value in [0, 7] {
            let (deltas, store) = stored(vec![
                transfer(USDC, ALICE, PAIR, 1_000_003, 3),
                transfer(USDC, PAIR, PAIR, value, 5),
                transfer(USDC, PAIR, ALICE, 10, 8),
            ]);
            let ords: Vec<(u64, BigInt)> = deltas
                .balance_deltas
                .iter()
                .map(|d| (d.ord, BigInt::from_signed_bytes_be(&d.delta)))
                .collect();
            let expected = [(3, 1_000_003), (5, 0), (8, -10)];
            assert_eq!(ords, expected.map(|(ord, delta)| (ord, BigInt::from(delta))));
            assert_eq!(store.balance(&USDC), BigInt::from(999_993));
        }
    }

    /// Two transfers of one token to the pair in one transaction are two deltas in log order, and
    /// a transfer of the other token in between keys its own balance.
    #[test]
    fn test_two_transfers_of_a_token_to_the_pair_add_up_in_log_order() {
        let (deltas, store) = stored(vec![
            transfer(USDT, ALICE, PAIR, 5, 2),
            transfer(USDC, ALICE, PAIR, 11, 4),
            transfer(USDT, ALICE, PAIR, 13, 9),
        ]);
        assert_eq!(deltas.balance_deltas.len(), 3);
        assert_eq!(store.balance(&USDT), BigInt::from(18));
        assert_eq!(store.balance(&USDC), BigInt::from(11));
    }

    /// A log of a token no pair holds looks up no holder.
    #[test]
    fn test_a_token_no_pair_holds_looks_up_no_holder() {
        let weth = [0xc0; 20];
        let looked_up = RefCell::new(0);
        let deltas = balance_deltas(
            &block(vec![transfer(weth, ALICE, PAIR, 5, 2), transfer(USDC, ALICE, PAIR, 3, 4)]),
            |token| token == USDC,
            |holder| {
                *looked_up.borrow_mut() += 1;
                (holder == PAIR).then(|| [USDC.to_vec(), USDT.to_vec()])
            },
        );
        assert_eq!(deltas.balance_deltas.len(), 1);
        assert_eq!(*looked_up.borrow(), 2);
    }
}
