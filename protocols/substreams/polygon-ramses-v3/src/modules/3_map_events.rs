use std::{cell::RefCell, collections::HashMap};

use substreams::store::{StoreGet, StoreGetProto};
use substreams_ethereum::{
    pb::eth::v2::{self as eth, Log, TransactionTrace},
    Event,
};
use tycho_substreams::{balances::extract_balance_deltas_from_tx, models::BalanceDelta};

use crate::{
    abi::pool::events::{
        Burn, Collect, CollectProtocol, FeeAdjustment, Flash, Initialize, Mint, Swap,
    },
    pb::ramses::v3::{
        events::{
            pool_event::{self, Typ},
            PoolEvent,
        },
        Events, Pool,
    },
};

/// Everything the block's logs say about known pools: their events, and what their token balances
/// moved by.
///
/// Both are read here because decoding the block costs far more than going over its logs once more.
#[substreams::handlers::map]
pub fn map_events(block: eth::Block, pools_store: StoreGetProto<Pool>) -> Events {
    // Most of a block's logs and transfers name the same few addresses, so each is looked up once.
    let known: RefCell<HashMap<Vec<u8>, Option<Pool>>> = RefCell::default();
    collect_events(&block, |address| {
        if let Some(pool) = known.borrow().get(address) {
            return pool.clone();
        }
        let pool = pools_store.get_last(hex::encode(address));
        known
            .borrow_mut()
            .insert(address.to_vec(), pool.clone());
        pool
    })
}

fn collect_events(block: &eth::Block, find_pool: impl Fn(&[u8]) -> Option<Pool>) -> Events {
    let mut events = Events::default();
    for tx in block.transactions() {
        events.pool_events.extend(
            tx.logs_with_calls()
                .filter_map(|(log, _)| maybe_pool_event(log, find_pool(&log.address)?, tx)),
        );
        events
            .balance_deltas
            .extend(pool_balance_deltas(tx, &find_pool));
    }
    events
}

/// The changes of the pools' token balances in `tx`, by increasing ordinal.
///
/// Read from the tokens' events, not the pools': a pool accepts more than its `Swap` event reports,
/// and anyone can send it tokens without a pool event.
fn pool_balance_deltas(
    tx: &TransactionTrace,
    find_pool: impl Fn(&[u8]) -> Option<Pool>,
) -> Vec<BalanceDelta> {
    let mut deltas = extract_balance_deltas_from_tx(tx, |token, holder| {
        find_pool(holder).is_some_and(|pool| pool.token0 == token || pool.token1 == token)
    });
    // The helper goes over the logs call by call, and the balance store needs increasing ordinals.
    deltas.sort_by_key(|delta| delta.ord);
    for delta in &mut deltas {
        // Component ids have the 0x prefix, the helper's do not.
        delta.component_id.splice(0..0, *b"0x");
    }
    deltas
}

// The symmetric `else if let Some(..)` chain reads better here than the `?` form clippy wants.
#[allow(clippy::question_mark)]
fn maybe_pool_event(log: &Log, pool: Pool, tx: &TransactionTrace) -> Option<PoolEvent> {
    let typ = if let Some(init) = Initialize::match_and_decode(log) {
        Typ::Initialize(pool_event::Initialize {
            sqrt_price: init.sqrt_price_x96.to_bytes_be().1,
            tick: init.tick.into(),
        })
    } else if let Some(swap) = Swap::match_and_decode(log) {
        Typ::Swap(pool_event::Swap {
            // amount0/amount1 are signed pool balance deltas (int256).
            amount_0: swap.amount0.to_signed_bytes_be(),
            amount_1: swap.amount1.to_signed_bytes_be(),
            sqrt_price: swap.sqrt_price_x96.to_bytes_be().1,
            liquidity: swap.liquidity.to_bytes_be().1,
            tick: swap.tick.into(),
        })
    } else if let Some(flash) = Flash::match_and_decode(log) {
        Typ::Flash(pool_event::Flash {
            paid_0: flash.paid0.to_bytes_be().1,
            paid_1: flash.paid1.to_bytes_be().1,
        })
    } else if let Some(mint) = Mint::match_and_decode(log) {
        Typ::Mint(pool_event::Mint {
            tick_lower: mint.tick_lower.into(),
            tick_upper: mint.tick_upper.into(),
            amount: mint.amount.to_bytes_be().1,
            amount_0: mint.amount0.to_bytes_be().1,
            amount_1: mint.amount1.to_bytes_be().1,
        })
    } else if let Some(burn) = Burn::match_and_decode(log) {
        Typ::Burn(pool_event::Burn {
            tick_lower: burn.tick_lower.into(),
            tick_upper: burn.tick_upper.into(),
            amount: burn.amount.to_bytes_be().1,
        })
    } else if let Some(collect) = Collect::match_and_decode(log) {
        Typ::Collect(pool_event::Collect {
            amount_0: collect.amount0.to_bytes_be().1,
            amount_1: collect.amount1.to_bytes_be().1,
        })
    } else if let Some(cp) = CollectProtocol::match_and_decode(log) {
        Typ::CollectProtocol(pool_event::CollectProtocol {
            amount_0: cp.amount0.to_bytes_be().1,
            amount_1: cp.amount1.to_bytes_be().1,
        })
    } else if let Some(fee_adjustment) = FeeAdjustment::match_and_decode(log) {
        Typ::FeeAdjustment(pool_event::FeeAdjustment {
            new_fee: fee_adjustment.new_fee.to_bytes_be().1,
        })
    } else {
        return None;
    };

    Some(PoolEvent {
        log_ordinal: log.ordinal,
        pool_address: log.address.clone(),
        token0: pool.token0,
        token1: pool.token1,
        transaction: Some(tx.into()),
        typ: Some(typ),
    })
}

#[cfg(test)]
mod tests {
    use substreams::{hex, scalar::BigInt};
    use substreams_ethereum::pb::eth::v2::{Block, Call, TransactionTraceStatus};

    use super::*;

    const POOL: [u8; 20] = hex!("009c0a025ae15204b1a76ad409b73e6bc7456486");
    const WETH: [u8; 20] = hex!("0bd7d308f8e1639fab988df18a8011f41eacad73");
    const COST: [u8; 20] = hex!("4ea005168d7f09a7a0ba9d1def21a479950e44c2");
    const TRADER: [u8; 20] = [7; 20];
    const TRANSFER: [u8; 32] =
        hex!("ddf252ad1be2c89b69c2b068fc378daa952ba7f163c4a11628f55a4df523b3ef");

    fn word(bytes: &[u8]) -> Vec<u8> {
        let mut word = vec![0; 32 - bytes.len()];
        word.extend(bytes);
        word
    }

    fn transfer(ordinal: u64, token: [u8; 20], from: [u8; 20], to: [u8; 20], value: u128) -> Log {
        Log {
            address: token.to_vec(),
            topics: vec![TRANSFER.to_vec(), word(&from), word(&to)],
            data: word(&value.to_be_bytes()),
            ordinal,
            ..Default::default()
        }
    }

    /// The deltas of a block with one transaction, whose calls emit `calls`.
    fn deltas(calls: Vec<Vec<Log>>) -> Vec<(u64, Vec<u8>, String, String)> {
        let tx = TransactionTrace {
            status: TransactionTraceStatus::Succeeded.into(),
            calls: calls
                .into_iter()
                .map(|logs| Call { logs, ..Default::default() })
                .collect(),
            ..Default::default()
        };
        let block = Block { transaction_traces: vec![tx], ..Default::default() };
        let find_pool = |address: &[u8]| {
            (address == POOL).then(|| Pool { token0: WETH.to_vec(), token1: COST.to_vec() })
        };
        collect_events(&block, find_pool)
            .balance_deltas
            .into_iter()
            .map(|delta| {
                (
                    delta.ord,
                    delta.token,
                    BigInt::from_signed_bytes_be(&delta.delta).to_string(),
                    String::from_utf8(delta.component_id).unwrap(),
                )
            })
            .collect()
    }

    /// Robinhood transaction 0x5a1070ac…: the pool's `Swap` reports 31437408308661621 COST in, and
    /// its balance rose by one more.
    #[test]
    fn a_balance_rises_by_what_the_pool_received() {
        let received = 31_437_408_308_661_622;
        assert_eq!(
            deltas(vec![vec![transfer(1, COST, TRADER, POOL, received)]]),
            vec![(1, COST.to_vec(), received.to_string(), format!("0x{}", hex::encode(POOL)))]
        );
    }

    /// The outer call's later log comes first in the trace; the store would refuse that order.
    #[test]
    fn deltas_come_by_increasing_ordinal() {
        let found = deltas(vec![
            vec![transfer(9, WETH, POOL, TRADER, 5)],
            vec![transfer(4, WETH, TRADER, POOL, 8)],
        ]);
        let found: Vec<_> = found
            .iter()
            .map(|(ord, _, delta, _)| (*ord, delta.as_str()))
            .collect();
        assert_eq!(found, vec![(4, "8"), (9, "-5")]);
    }

    #[test]
    fn transfers_that_move_no_pool_balance_are_ignored() {
        assert!(deltas(vec![vec![
            // Not a token of the pool.
            transfer(1, [9; 20], TRADER, POOL, 1),
            // Not a pool.
            transfer(2, WETH, TRADER, [8; 20], 1),
            // The pool to itself.
            transfer(3, WETH, POOL, POOL, 1),
        ]])
        .is_empty());
    }
}
