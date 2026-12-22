//! Finds logs that carry a Uniswap V4 `PoolManager` event signature and the id of a pool that
//! `PoolManager` initialized, but that another contract emitted, and reads the state of every pool
//! they touched from a package that indexes only `PoolManager` logs.
//!
//! The manifest imports that package as `fixed`: `store_pools` and `map_events` and the state
//! stores of `map_corrections` are its modules, so a run reuses the store caches of its
//! deployment. `map_corrections` at block N holds the values that package's
//! `map_protocol_changes` emitted last for those pools by block N, encoded as Tycho stores them.

#![allow(clippy::not_unsafe_ptr_arg_deref)]

mod pb;

use std::{collections::BTreeSet, str::FromStr};

use ethereum_uniswap_v4_shared::{
    abi::pool_manager::events::{Initialize, ModifyLiquidity, ProtocolFeeUpdated, Swap},
    pb::uniswap::v4::{events::pool_event, Events, Pool},
};
use substreams::{
    errors::Error,
    pb::substreams::Clock,
    scalar::BigInt,
    store::{
        Appender, StoreAdd, StoreAddInt64, StoreAppend, StoreGet, StoreGetArray, StoreGetBigInt,
        StoreGetInt64, StoreGetProto, StoreGetRaw, StoreMin, StoreMinInt64, StoreNew, StoreSet,
        StoreSetInt64,
    },
};
use substreams_ethereum::{pb::eth::v2 as eth, Event};

use pb::{
    Attribute, Corrections, EventKind, ForeignLog, ForeignLogs, PoolCorrection, TokenBalance,
};

/// The key under which `store_foreign_pools` appends the id of every pool a foreign log touched.
const FOREIGN_POOLS_KEY: &str = "pools";

#[substreams::handlers::map]
fn map_foreign_logs(
    params: String,
    block: eth::Block,
    pools: StoreGetProto<Pool>,
) -> Result<ForeignLogs, Error> {
    let pool_manager = parse_address(&params)?;
    let logs = block
        .transaction_traces
        .iter()
        .filter(|tx| tx.status == 1)
        .flat_map(|tx| {
            tx.receipt
                .iter()
                .flat_map(|receipt| receipt.logs.iter())
                .filter(|log| log.address != pool_manager)
                .filter_map(|log| decode_foreign_log(log, &tx.hash))
        })
        .filter(|log| pools.has_last(format!("pool:{}", log.pool_id)))
        .collect();
    Ok(ForeignLogs { logs })
}

/// Appends each pool once, in the block of its first foreign log: an append store's value is
/// capped in size, and a pool can see foreign logs in many blocks.
#[substreams::handlers::store]
fn store_foreign_pools(
    clock: Clock,
    logs: ForeignLogs,
    first_foreign_blocks: StoreGetInt64,
    store: StoreAppend<String>,
) {
    let block = i64::try_from(clock.number).expect("block number fits in i64");
    let pool_ids: BTreeSet<&str> = logs
        .logs
        .iter()
        .map(|log| log.pool_id.as_str())
        .collect();
    for pool_id in pool_ids {
        if first_foreign_blocks.get_last(format!("pool:{pool_id}")) == Some(block) {
            store.append(0, FOREIGN_POOLS_KEY, pool_id.to_owned());
        }
    }
}

/// The ticks that the foreign `ModifyLiquidity` logs of a block touch, per pool.
fn foreign_ticks(logs: &ForeignLogs) -> BTreeSet<(&str, i32)> {
    logs.logs
        .iter()
        .filter(|log| log.kind() == EventKind::ModifyLiquidity)
        .flat_map(|log| {
            [(log.pool_id.as_str(), log.tick_lower), (log.pool_id.as_str(), log.tick_upper)]
        })
        .collect()
}

/// Counts the blocks in which foreign logs touch a tick, so `store_foreign_ticks` can append the
/// tick only in the first of them.
#[substreams::handlers::store]
fn store_foreign_tick_blocks(logs: ForeignLogs, store: StoreAddInt64) {
    for (pool_id, tick) in foreign_ticks(&logs) {
        store.add(0, format!("pool:{pool_id}:tick:{tick}"), 1);
    }
}

/// Appends each tick once per pool, in the first block a foreign log touches it.
#[substreams::handlers::store]
fn store_foreign_ticks(logs: ForeignLogs, tick_blocks: StoreGetInt64, store: StoreAppend<String>) {
    for (pool_id, tick) in foreign_ticks(&logs) {
        if tick_blocks.get_last(format!("pool:{pool_id}:tick:{tick}")) == Some(1) {
            store.append(0, format!("pool:{pool_id}"), tick.to_string());
        }
    }
}

#[substreams::handlers::store]
fn store_foreign_first_block(clock: Clock, logs: ForeignLogs, store: StoreMinInt64) {
    let block = i64::try_from(clock.number).expect("block number fits in i64");
    for log in &logs.logs {
        store.min(0, format!("pool:{}", log.pool_id), block);
    }
}

#[substreams::handlers::store]
fn store_foreign_log_counts(logs: ForeignLogs, store: StoreAddInt64) {
    for log in &logs.logs {
        store.add(log.ordinal, count_key(&log.pool_id, log.kind()), 1);
    }
}

/// The last `protocolFee` the `PoolManager` set for each pool.
#[substreams::handlers::store]
fn store_protocol_fees(events: Events, store: StoreSetInt64) {
    for event in events.pool_events {
        if let Some(pool_event::Type::ProtocolFeeUpdated(update)) = event.r#type {
            store.set(
                event.log_ordinal,
                format!("pool:{}", event.pool_id),
                &i64::from(update.protocol_fee),
            );
        }
    }
}

#[substreams::handlers::map]
#[allow(clippy::too_many_arguments)]
fn map_corrections(
    // Store inputs in get mode do not trigger a module; the block does, and gives its hash.
    block: eth::Block,
    foreign_pools: StoreGetArray<String>,
    foreign_ticks: StoreGetArray<String>,
    first_foreign_blocks: StoreGetInt64,
    foreign_log_counts: StoreGetInt64,
    protocol_fees: StoreGetInt64,
    pools: StoreGetProto<Pool>,
    balances: StoreGetBigInt,
    tick_liquidity: StoreGetBigInt,
    liquidity: StoreGetRaw,
    sqrt_prices: StoreGetBigInt,
    current_ticks: StoreGetInt64,
) -> Result<Corrections, Error> {
    let pool_ids: BTreeSet<String> = foreign_pools
        .get_last(FOREIGN_POOLS_KEY)
        .unwrap_or_default()
        .into_iter()
        .collect();

    let pools = pool_ids
        .into_iter()
        .map(|pool_id| {
            let pool_key = format!("pool:{pool_id}");
            let pool = pools
                .get_last(&pool_key)
                .ok_or_else(|| Error::msg(format!("pool {pool_id} is not in store_pools")))?;
            let sqrt_price = sqrt_prices
                .get_last(&pool_key)
                .ok_or_else(|| Error::msg(format!("pool {pool_id} has no sqrt price")))?;
            let tick = current_ticks
                .get_last(&pool_key)
                .ok_or_else(|| Error::msg(format!("pool {pool_id} has no current tick")))?;
            let pool_liquidity = match liquidity.get_last(&pool_key) {
                Some(raw) => parse_set_sum(&raw)?,
                None => BigInt::zero(),
            };
            let (zero2one, one2zero) = split_protocol_fee(
                protocol_fees
                    .get_last(&pool_key)
                    .unwrap_or(0),
            );

            let mut attributes = vec![
                attribute("liquidity", &pool_liquidity),
                attribute("sqrt_price_x96", &sqrt_price),
                attribute("tick", &BigInt::from(tick)),
                attribute("protocol_fees/zero2one", &BigInt::from(zero2one)),
                attribute("protocol_fees/one2zero", &BigInt::from(one2zero)),
            ];
            let mut deleted_attributes = vec![];
            let ticks: BTreeSet<i32> = foreign_ticks
                .get_last(&pool_key)
                .unwrap_or_default()
                .iter()
                .map(|tick| tick.parse())
                .collect::<Result<_, _>>()?;
            for tick in ticks {
                let name = format!("ticks/{tick}/net-liquidity");
                match tick_liquidity.get_last(format!("{pool_key}:tick:{tick}")) {
                    Some(net) if !net.is_zero() => attributes.push(attribute(&name, &net)),
                    _ => deleted_attributes.push(name),
                }
            }

            let balances = [pool.currency0, pool.currency1]
                .into_iter()
                .map(|token| {
                    let balance = balances
                        .get_last(format!("{pool_id}:{}", hex::encode(&token)))
                        .unwrap_or_else(BigInt::zero);
                    TokenBalance { balance: encode_balance(&balance), token }
                })
                .collect();

            let count = |kind| {
                foreign_log_counts
                    .get_last(count_key(&pool_id, kind))
                    .map_or(0, |n| n as u64)
            };
            Ok(PoolCorrection {
                first_foreign_block: first_foreign_blocks
                    .get_last(&pool_key)
                    .map_or(0, |block| block as u64),
                initialize_logs: count(EventKind::Initialize),
                swap_logs: count(EventKind::Swap),
                modify_liquidity_logs: count(EventKind::ModifyLiquidity),
                protocol_fee_updated_logs: count(EventKind::ProtocolFeeUpdated),
                attributes,
                deleted_attributes,
                balances,
                pool_id,
            })
        })
        .collect::<Result<_, Error>>()?;

    Ok(Corrections { pools, block_hash: block.hash })
}

fn parse_address(params: &str) -> Result<Vec<u8>, Error> {
    let address = hex::decode(params.trim_start_matches("0x"))
        .map_err(|e| Error::msg(format!("param `{params}` is not hex: {e}")))?;
    if address.len() != 20 {
        return Err(Error::msg(format!("param `{params}` is not a 20-byte address")));
    }
    Ok(address)
}

fn decode_foreign_log(log: &eth::Log, tx_hash: &[u8]) -> Option<ForeignLog> {
    let (id, kind, (tick_lower, tick_upper)) = Initialize::match_and_decode(log)
        .map(|e| (e.id, EventKind::Initialize, (0, 0)))
        .or_else(|| Swap::match_and_decode(log).map(|e| (e.id, EventKind::Swap, (0, 0))))
        .or_else(|| {
            let e = ModifyLiquidity::match_and_decode(log)?;
            let ticks = (tick(&e.tick_lower)?, tick(&e.tick_upper)?);
            Some((e.id, EventKind::ModifyLiquidity, ticks))
        })
        .or_else(|| {
            ProtocolFeeUpdated::match_and_decode(log)
                .map(|e| (e.id, EventKind::ProtocolFeeUpdated, (0, 0)))
        })?;
    Some(ForeignLog {
        pool_id: format!("0x{}", hex::encode(id)),
        kind: kind.into(),
        emitter: log.address.clone(),
        tx_hash: tx_hash.to_vec(),
        ordinal: log.ordinal,
        tick_lower,
        tick_upper,
    })
}

/// A tick field as `i32`, or `None` when it does not fit. The decoder does not check the `int24`
/// range, and any contract can emit a `PoolManager` event signature with any value. A tick outside
/// `i32` made the packages before the fix panic rather than index the log, so such a log changed
/// no state; a tick that fits `i32` but not `int24` was indexed and is kept.
fn tick(value: &BigInt) -> Option<i32> {
    if *value < BigInt::from(i32::MIN) || *value > BigInt::from(i32::MAX) {
        return None;
    }
    Some(value.to_i32())
}

fn count_key(pool_id: &str, kind: EventKind) -> String {
    format!("pool:{pool_id}:{}", kind as i32)
}

/// Parses a `set_sum` store value: `set:<n>` or `sum:<n>` as written in the current segment, or
/// the bare `<n>` that Substreams leaves once it has merged the store.
fn parse_set_sum(raw: &[u8]) -> Result<BigInt, Error> {
    let value = std::str::from_utf8(raw)?;
    let number = value
        .strip_prefix("set:")
        .or_else(|| value.strip_prefix("sum:"))
        .unwrap_or(value);
    BigInt::from_str(number)
        .map_err(|e| Error::msg(format!("`{value}` is not a set_sum value: {e}")))
}

/// Splits `protocolFee` into its zero-for-one (lower 12 bits) and one-for-zero (next 12 bits)
/// fees.
fn split_protocol_fee(protocol_fee: i64) -> (i64, i64) {
    (protocol_fee & 0xFFF, (protocol_fee >> 12) & 0xFFF)
}

fn attribute(name: &str, value: &BigInt) -> Attribute {
    Attribute { name: name.to_owned(), value: value.to_signed_bytes_be() }
}

/// Encodes a balance as `aggregate_balances_changes` does: negative balances become zero.
fn encode_balance(balance: &BigInt) -> Vec<u8> {
    if *balance < BigInt::zero() {
        BigInt::zero().to_bytes_be().1
    } else {
        balance.to_bytes_be().1
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_encode_balance_clamps_negative_to_zero() {
        assert_eq!(encode_balance(&BigInt::from(-5)), vec![0x00]);
        assert_eq!(encode_balance(&BigInt::from(0x01_02)), vec![0x01, 0x02]);
    }

    #[test]
    fn test_split_protocol_fee() {
        // 0x064_0C8: one-for-zero 100 (0x064), zero-for-one 200 (0x0C8).
        assert_eq!(split_protocol_fee(0x0640C8), (200, 100));
    }

    const MODIFY_LIQUIDITY_TOPIC: &str =
        "f208f4912782fd25c7f114ca3723a2d5dd6f3bcc3ac8db5af63baa85f711d5ec";

    /// A `ModifyLiquidity` log whose tick words are the given 32-byte words.
    fn modify_liquidity_log(tick_lower: [u8; 32], tick_upper: [u8; 32]) -> eth::Log {
        let mut data = Vec::with_capacity(128);
        data.extend_from_slice(&tick_lower);
        data.extend_from_slice(&tick_upper);
        data.extend_from_slice(&[0u8; 64]);
        eth::Log {
            address: vec![0x11; 20],
            topics: vec![
                hex::decode(MODIFY_LIQUIDITY_TOPIC).unwrap(),
                vec![0x22; 32],
                [vec![0u8; 12], vec![0x33; 20]].concat(),
            ],
            data,
            ..Default::default()
        }
    }

    fn word(value: i64) -> [u8; 32] {
        let mut word = if value < 0 { [0xff; 32] } else { [0u8; 32] };
        word[24..].copy_from_slice(&value.to_be_bytes());
        word
    }

    #[test]
    fn test_decode_foreign_log_reads_ticks() {
        // Ticks outside int24 that fit i32 were indexed before the fix, so they are kept.
        for (tick_lower, tick_upper) in [
            (-887272, 887272),
            (-(1 << 23) - 1, 1 << 23),
            (i64::from(i32::MIN), i64::from(i32::MAX)),
        ] {
            let log =
                decode_foreign_log(&modify_liquidity_log(word(tick_lower), word(tick_upper)), &[])
                    .expect("a ModifyLiquidity log with ticks that fit i32 decodes");
            assert_eq!(log.kind(), EventKind::ModifyLiquidity);
            assert_eq!(
                (i64::from(log.tick_lower), i64::from(log.tick_upper)),
                (tick_lower, tick_upper)
            );
        }
    }

    #[test]
    fn test_decode_foreign_log_skips_ticks_outside_i32() {
        // Any contract can emit the topic with tick words that do not fit i32.
        for (tick_lower, tick_upper) in
            [(word(1 << 31), word(0)), (word(0), word(-(1 << 31) - 1)), ([0x7f; 32], word(0))]
        {
            assert!(
                decode_foreign_log(&modify_liquidity_log(tick_lower, tick_upper), &[]).is_none()
            );
        }
    }

    #[test]
    fn test_parse_set_sum() {
        assert_eq!(parse_set_sum(b"sum:-42").unwrap(), BigInt::from(-42));
        assert_eq!(parse_set_sum(b"set:7").unwrap(), BigInt::from(7));
        // A merged store holds the bare number: Unichain's store_liquidity at block 17200000.
        assert_eq!(
            parse_set_sum(b"11459984068220803972").unwrap(),
            BigInt::from_str("11459984068220803972").unwrap()
        );
        assert!(parse_set_sum(b"add:7").is_err());
    }
}
