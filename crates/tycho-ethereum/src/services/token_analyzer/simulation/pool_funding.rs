//! Gives a pool that holds too little of the token a balance, so that a token can be analysed
//! before its liquidity arrives. A Uniswap V2 pair also gets a balance of the wrapped native
//! token and matching reserves, so that the legs still trade as real swaps.

use std::collections::BTreeMap;

use alloy::{
    primitives::{Address, B256, U256},
    rpc::types::{state::StateOverride, BlockNumberOrTag},
    sol_types::SolCall,
};
use futures::future::try_join_all;
use tracing::debug;
use tycho_common::traits::BalanceSlotDetector;

use super::{
    code::{CodeSummary, TokenCode},
    error::AnalysisError,
    evm::{add_storage_overrides, first_word, mapping_entry, StorageByAddress},
    legs::{Route, V2Pair},
    market::Market,
    runner::getReservesCall,
};
use crate::{
    erc20::{balanceOfCall, totalSupplyCall},
    rpc::{errors::RPCError, EthereumRpcClient},
    services::{
        entrypoint_tracer::balance_slot_detector::EVMBalanceSlotDetector,
        token_analyzer::common::zero_price_call,
    },
    BytesCodec,
};

/// Smallest pool balance, in the token's raw units, worth simulating: the small buy is 0.5% of
/// it and must be large enough to resolve fees to a basis point. A pool holding less gets a
/// balance written for the analysis.
const MIN_POOL_BALANCE: u64 = 2_000_000;

/// Smallest wrapped native reserve, in wei, of a pair worth swapping against: the small buy and
/// the sell's output are about 0.5% of it and must not round to nothing. A pair holding less,
/// e.g. 1 wei after its liquidity was removed, is funded like a pool holding too little of the
/// token: its token reserve is as worthless, and a token selling its fees into it during the
/// sell leaves the sell nothing.
const MIN_NATIVE_RESERVE: u64 = 2_000_000;

/// The pool gets `1 / SUPPLY_DIVISOR` of the total supply: launch liquidity usually holds most
/// of the supply, and the large buy (2% of the pool) stays below common max-transaction limits.
const SUPPLY_DIVISOR: u64 = 4;
/// Writes tried per balance slot while calibrating.
const CALIBRATION_STEPS: usize = 5;
/// Uniswap V2 pairs pack `reserve0`, `reserve1` and `blockTimestampLast` into slot 8.
const V2_RESERVES_SLOT: B256 = B256::with_last_byte(8);
/// Wrapped native token a funded pair gets: 10 units with 18 decimals. Any amount prices the
/// token; the buys are a share of it.
const FUNDED_NATIVE_RESERVE: u64 = 10_000_000_000_000_000_000;

/// Slots of the balance mapping in known wrapped native tokens: 3 on Ethereum, Base, BSC, Polygon
/// and Plasma, 0 on Unichain, 51 on Arbitrum and Robinhood. The address does not tell the slot:
/// Base and Unichain use the same address with different code.
const WRAPPED_NATIVE_BALANCE_MAPPINGS: [B256; 3] =
    [B256::with_last_byte(3), B256::with_last_byte(0), B256::with_last_byte(51)];

/// The largest reserve a Uniswap V2 pair stores (`uint112`).
fn max_reserve() -> U256 {
    (U256::from(1) << 112) - U256::from(1)
}

/// The market to simulate, with a pool that holds enough to trade against.
pub struct Liquidity {
    pub market: Market,
    pub route: Route,
    /// What funding wrote; empty when the pool held enough.
    pub storage: StorageByAddress,
    pub funded: bool,
    /// The token's code, when funding had to read it.
    pub code: Option<TokenCode>,
}

/// Gives the pool a balance when it holds less than `MIN_POOL_BALANCE`, or when it is a Uniswap
/// V2 pair holding less than `MIN_NATIVE_RESERVE`. A pair also gets wrapped native token and
/// matching reserves, so that the legs still trade as swaps; when that fails, or for other pools,
/// the legs are direct: a pool's reserves would not match the written balance, and a swap would
/// price it wrongly. A pair that holds enough of the token but cannot be funded gets the direct
/// legs. `None` when the pool holds too little and its balance could not be written safely.
pub async fn ensure_liquidity(
    rpc: &EthereumRpcClient,
    market: Market,
    route: Route,
) -> Result<Option<Liquidity>, AnalysisError> {
    let holds_enough = market.pool_balance >= U256::from(MIN_POOL_BALANCE);
    let pair_without_native = match route {
        Route::Swap(pair) => pair.reserve < U256::from(MIN_NATIVE_RESERVE),
        Route::Direct => false,
    };
    if holds_enough && !pair_without_native {
        let storage = StorageByAddress::new();
        return Ok(Some(Liquidity { market, route, storage, funded: false, code: None }));
    }
    let Market { token, pool, .. } = market;
    let code = TokenCode::load(rpc, token, market.block.tag()).await?;
    let Some(funded) = fund_pool_with_token(rpc, &market, &code.summary).await? else {
        return Ok(holds_enough.then_some(Liquidity {
            market,
            route: Route::Direct,
            storage: StorageByAddress::new(),
            funded: false,
            code: Some(code),
        }));
    };
    debug!(?token, ?pool, balance = %funded.balance, "Funded the pool");
    let funded_pair = match route {
        Route::Swap(pair) => fund_pair(rpc, &market, pair, funded).await?,
        Route::Direct => None,
    };
    let (route, storage) = match funded_pair {
        Some((pair, storage)) => (Route::Swap(pair), storage),
        None => {
            let token_storage = BTreeMap::from([(funded.slot, B256::from(funded.stored))]);
            (Route::Direct, StorageByAddress::from([(token, token_storage)]))
        }
    };
    Ok(Some(Liquidity {
        market: Market { pool_balance: funded.balance, ..market },
        route,
        storage,
        funded: true,
        code: Some(code),
    }))
}

/// The pool's balance written into the token's storage.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct FundedBalance {
    slot: B256,
    /// The value written to `slot`.
    stored: U256,
    /// What `balanceOf(pool)` returns with it.
    balance: U256,
}

/// Gives the pool a balance of the analysed token, `market.token`: `1 / SUPPLY_DIVISOR` of its
/// supply, written to a slot `balanceOf` reads and confirmed with `balanceOf`. When the pool is a
/// pair, `fund_pair` adds the wrapped native token.
///
/// Reflection tokens report a multiple of the stored value, so the value is scaled by what
/// `balanceOf` reports, with at most `CALIBRATION_STEPS` writes per slot. `None` when no slot gives
/// a balance within 0.1% of the target, or the supply is too small.
async fn fund_pool_with_token(
    rpc: &EthereumRpcClient,
    market: &Market,
    code: &CodeSummary,
) -> Result<Option<FundedBalance>, AnalysisError> {
    let Market { token, pool, .. } = *market;
    let block = market.block.tag();
    let slots: Vec<B256> = match balance_mappings(code).as_slice() {
        [] => detect_balance_slot(rpc, token, pool)
            .await
            .into_iter()
            .collect(),
        mappings => mappings
            .iter()
            .map(|mapping| mapping_entry(pool, *mapping))
            .collect(),
    };
    if slots.is_empty() {
        return Ok(None);
    }
    let supply = rpc
        .eth_call(zero_price_call(Address::ZERO, token, totalSupplyCall {}.abi_encode()), block)
        .await;
    let Some(supply) = RPCError::none_if_execution_failed(supply)
        .map_err(|e| AnalysisError::rpc(format!("totalSupply of {token:#x}"), e))?
    else {
        return Ok(None);
    };
    // Capped so that the balance also fits a V2 pair's reserve.
    let target = (first_word(supply.as_ref()) / U256::from(SUPPLY_DIVISOR)).min(max_reserve());
    if target < U256::from(MIN_POOL_BALANCE) {
        return Ok(None);
    }
    for slot in slots {
        if let Some(funded) = calibrate(rpc, (token, pool), block, slot, target).await? {
            return Ok(Some(funded));
        }
    }
    debug!(?token, "balanceOf does not return the written balance in any slot");
    Ok(None)
}

/// Writes `target` to `slot`, then a value scaled by what `balanceOf` reported, until
/// `balanceOf` reports `target` within rounding. A reflection token divides the stored value by
/// a rate that can exceed 10^60, so a value reading as zero is raised by 2^64 before scaling.
async fn calibrate(
    rpc: &EthereumRpcClient,
    (token, pool): (Address, Address),
    block: BlockNumberOrTag,
    slot: B256,
    target: U256,
) -> Result<Option<FundedBalance>, AnalysisError> {
    let mut stored = target;
    for _ in 0..CALIBRATION_STEPS {
        let Some(balance) = read_balance_with(rpc, token, pool, block, slot, stored).await? else {
            return Ok(None);
        };
        if close_to(balance, target) {
            return Ok(Some(FundedBalance { slot, stored, balance }));
        }
        let next =
            if balance.is_zero() { stored.checked_shl(64) } else { scale(stored, target, balance) };
        let Some(next) = next else { return Ok(None) };
        stored = next;
    }
    Ok(None)
}

/// `stored * target / balance`, without overflowing for large `stored`.
fn scale(stored: U256, target: U256, balance: U256) -> Option<U256> {
    match stored.checked_mul(target) {
        Some(product) => Some(product / balance),
        None => (stored / balance).checked_mul(target),
    }
}

/// Within 0.1% of `target`.
fn close_to(value: U256, target: U256) -> bool {
    let difference = if value > target { value - target } else { target - value };
    difference <= target / U256::from(1000)
}

/// `pair` holding the `funded` balance of the token and `FUNDED_NATIVE_RESERVE` of the wrapped
/// native token, with matching reserves, and the storage that makes it so. `None` when the wrapped
/// native token's balance slot is not found or the pair does not report the written reserves. The
/// pair's reserve of the token is the balance `balanceOf` reports.
async fn fund_pair(
    rpc: &EthereumRpcClient,
    market: &Market,
    pair: V2Pair,
    funded: FundedBalance,
) -> Result<Option<(V2Pair, StorageByAddress)>, AnalysisError> {
    let Market { token, pool, .. } = *market;
    let block = market.block.tag();
    let native = U256::from(FUNDED_NATIVE_RESERVE);
    let Some(native_slot) =
        wrapped_native_balance_slot(rpc, pair.wrapped_native, pool, block, native).await?
    else {
        return Ok(None);
    };
    let (reserve0, reserve1) = if token < pair.wrapped_native {
        (funded.balance, native)
    } else {
        (native, funded.balance)
    };
    // The pair keeps the last block time as a uint32, so modulo 2^32.
    let reserves =
        reserve0 | (reserve1 << 112) | (U256::from(market.block.timestamp % (1 << 32)) << 224);
    let storage = StorageByAddress::from([
        (token, BTreeMap::from([(funded.slot, B256::from(funded.stored))])),
        (pair.wrapped_native, BTreeMap::from([(native_slot, B256::from(native))])),
        (pool, BTreeMap::from([(V2_RESERVES_SLOT, B256::from(reserves))])),
    ]);
    let mut state = StateOverride::default();
    add_storage_overrides(&mut state, &storage);
    let read_reserves = zero_price_call(Address::ZERO, pool, getReservesCall {}.abi_encode());
    let read_native = zero_price_call(
        Address::ZERO,
        pair.wrapped_native,
        balanceOfCall { _owner: pool }.abi_encode(),
    );
    let (reported, held) = tokio::join!(
        rpc.eth_call_with_state_overrides(read_reserves, block, state.clone()),
        rpc.eth_call_with_state_overrides(read_native, block, state),
    );
    let reported = reported
        .map_err(|e| AnalysisError::rpc(format!("getReserves of the funded pair {pool:#x}"), e))?;
    let held = held.map_err(|e| {
        AnalysisError::rpc(format!("wrapped native balance of the funded pair {pool:#x}"), e)
    })?;
    let Ok(reported) = getReservesCall::abi_decode_returns(reported.as_ref()) else {
        return Ok(None);
    };
    let matches = U256::from(reported.reserve0) == reserve0 &&
        U256::from(reported.reserve1) == reserve1 &&
        first_word(held.as_ref()) == native;
    if !matches {
        debug!(?pool, "the funded pair does not report the written reserves");
        return Ok(None);
    }
    Ok(Some((V2Pair { reserve: native, ..pair }, storage)))
}

/// The slot that holds `pool`'s balance of `wrapped_native`: the first known one with which
/// `balanceOf` reports `balance`, else the one found by tracing `balanceOf`.
async fn wrapped_native_balance_slot(
    rpc: &EthereumRpcClient,
    wrapped_native: Address,
    pool: Address,
    block: BlockNumberOrTag,
    balance: U256,
) -> Result<Option<B256>, AnalysisError> {
    let slots = WRAPPED_NATIVE_BALANCE_MAPPINGS.map(|mapping| mapping_entry(pool, mapping));
    let reported = try_join_all(
        slots
            .iter()
            .map(|slot| read_balance_with(rpc, wrapped_native, pool, block, *slot, balance)),
    )
    .await?;
    for (slot, reported) in slots.into_iter().zip(reported) {
        if reported == Some(balance) {
            return Ok(Some(slot));
        }
    }
    Ok(detect_balance_slot(rpc, wrapped_native, pool).await)
}

/// Slots of the `address => uint256` mappings `balanceOf` reads.
fn balance_mappings(code: &CodeSummary) -> Vec<B256> {
    let mut mappings = Vec::new();
    for record in &code.storage {
        let read_by_balance_of = record
            .reads
            .iter()
            .any(|sel| sel.as_ref() == balanceOfCall::SELECTOR);
        if read_by_balance_of && record.r#type.replace(' ', "") == "mapping(address=>uint256)" {
            mappings.push(record.slot);
        }
    }
    mappings
}

/// The balance slot from tracing `balanceOf`, for code evmole could not read and wrapped native
/// tokens with an unknown layout.
async fn detect_balance_slot(
    rpc: &EthereumRpcClient,
    token: Address,
    pool: Address,
) -> Option<B256> {
    let detector = EVMBalanceSlotDetector::new(rpc);
    let mut results = detector
        .detect_balance_slots(&[token.to_bytes()], pool.to_bytes())
        .await;
    match results.remove(&token.to_bytes()) {
        Some(Ok((storage, slot))) if storage == token.to_bytes() && slot.len() == 32 => {
            Some(B256::from_slice(slot.as_ref()))
        }
        Some(Ok((storage, _))) => {
            debug!(?token, ?storage, "balances live outside the token; not funding the pool");
            None
        }
        Some(Err(error)) => {
            debug!(?token, %error, "no balance slot found");
            None
        }
        None => None,
    }
}

async fn read_balance_with(
    rpc: &EthereumRpcClient,
    token: Address,
    pool: Address,
    block: BlockNumberOrTag,
    slot: B256,
    stored: U256,
) -> Result<Option<U256>, AnalysisError> {
    let mut state = StateOverride::default();
    state
        .entry(token)
        .or_default()
        .state_diff = Some(
        [(slot, B256::from(stored))]
            .into_iter()
            .collect(),
    );
    let read = zero_price_call(Address::ZERO, token, balanceOfCall { _owner: pool }.abi_encode());
    let result = rpc
        .eth_call_with_state_overrides(read, block, state)
        .await;
    let out = RPCError::none_if_execution_failed(result).map_err(|e| {
        AnalysisError::rpc(format!("balanceOf of {token:#x} with the funded balance"), e)
    })?;
    Ok(out.map(|out| first_word(out.as_ref())))
}

#[cfg(test)]
mod tests {
    use alloy::primitives::{keccak256, Bytes};
    use rstest::rstest;

    use super::*;
    use crate::services::token_analyzer::simulation::code::StorageField;

    fn mapping(slot: u8, reads: &[&str]) -> StorageField {
        StorageField {
            slot: B256::with_last_byte(slot),
            offset: 0,
            r#type: "mapping(address => uint256)".to_string(),
            reads: reads
                .iter()
                .map(|s| Bytes::copy_from_slice(&keccak256(s)[..4]))
                .collect(),
            writes: vec![],
        }
    }

    #[test]
    fn finds_the_mapping_balance_of_reads() {
        let code = CodeSummary {
            functions: vec![],
            storage: vec![
                mapping(0, &["balanceOf(address)", "transfer(address,uint256)"]),
                mapping(1, &["allowance(address,address)"]),
            ],
        };
        assert_eq!(balance_mappings(&code), [B256::with_last_byte(0)]);
    }

    const WRAPPED_NATIVE: Address = Address::repeat_byte(0xee);
    const POOL: Address = Address::repeat_byte(0xaa);

    /// A node where `balanceOf` reports `balance` only with a write to `mapping`, and 0 otherwise.
    async fn node_with_balances_in(mapping: B256, balance: U256) -> mockito::ServerGuard {
        let mut server = mockito::Server::new_async().await;
        let slot = mapping_entry(POOL, mapping).to_string();
        server
            .mock("POST", "/")
            .match_body(mockito::Matcher::Regex("eth_call".to_string()))
            .with_header("content-type", "application/json")
            .with_body_from_request(move |request| {
                let body = request.utf8_lossy_body().expect("body");
                let reported = if body.contains(&slot) { balance } else { U256::ZERO };
                let result = B256::from(reported);
                format!(r#"{{"jsonrpc":"2.0","id":0,"result":"{result}"}}"#).into_bytes()
            })
            .create_async()
            .await;
        server
    }

    #[rstest]
    #[case::weth9(3)]
    #[case::unichain(0)]
    #[case::arbitrum(51)]
    #[tokio::test]
    async fn a_known_wrapped_native_slot_needs_no_trace(#[case] mapping: u8) {
        let mapping = B256::with_last_byte(mapping);
        let balance = U256::from(FUNDED_NATIVE_RESERVE);
        let mut server = node_with_balances_in(mapping, balance).await;
        let traced = server
            .mock("POST", "/")
            .match_body(mockito::Matcher::Regex("debug_traceCall".to_string()))
            .expect(0)
            .create_async()
            .await;
        let rpc = EthereumRpcClient::new(&server.url()).expect("client");

        let slot = wrapped_native_balance_slot(
            &rpc,
            WRAPPED_NATIVE,
            POOL,
            BlockNumberOrTag::Latest,
            balance,
        )
        .await
        .expect("node answers");

        assert_eq!(slot, Some(mapping_entry(POOL, mapping)));
        traced.assert_async().await;
    }

    #[tokio::test]
    async fn an_unknown_wrapped_native_slot_is_traced() {
        let balance = U256::from(FUNDED_NATIVE_RESERVE);
        let mut server = node_with_balances_in(B256::with_last_byte(7), balance).await;
        let traced = server
            .mock("POST", "/")
            .match_body(mockito::Matcher::Regex("debug_traceCall".to_string()))
            .with_status(400)
            .expect_at_least(1)
            .create_async()
            .await;
        let rpc = EthereumRpcClient::new(&server.url()).expect("client");

        let slot = wrapped_native_balance_slot(
            &rpc,
            WRAPPED_NATIVE,
            POOL,
            BlockNumberOrTag::Latest,
            balance,
        )
        .await
        .expect("node answers the reads");

        assert_eq!(slot, None);
        traced.assert_async().await;
    }

    #[test]
    fn a_full_reserve_fits_the_pair_slot() {
        let reserves = max_reserve() | (max_reserve() << 112) | (U256::from(u32::MAX) << 224);
        assert_eq!(reserves, U256::MAX);
    }

    #[test]
    fn reflection_tokens_read_several_mappings() {
        let code = CodeSummary {
            functions: vec![],
            storage: vec![mapping(2, &["balanceOf(address)"]), mapping(3, &["balanceOf(address)"])],
        };
        assert_eq!(balance_mappings(&code).len(), 2);
    }

    #[test]
    fn scaling_a_reflection_value_does_not_overflow() {
        let rate = U256::from(10).pow(U256::from(60));
        let target = U256::from(10).pow(U256::from(16));
        let stored = target << 192;
        let balance = stored / rate;
        let scaled = scale(stored, target, balance).expect("fits");
        assert!(close_to(scaled / rate, target));
    }

    #[test]
    fn a_balance_within_a_tenth_of_a_percent_is_close_enough() {
        let target = U256::from(1_000_000);
        assert!(close_to(U256::from(999_000), target));
        assert!(close_to(U256::from(1_001_000), target));
        assert!(!close_to(U256::from(998_999), target));
    }
}
