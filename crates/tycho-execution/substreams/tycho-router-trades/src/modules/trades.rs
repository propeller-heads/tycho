//! Trade extraction from router call traces.
use std::collections::HashSet;

use anyhow::Result;
use substreams::{prelude::*, scalar::BigInt, store::StoreGetString};
use substreams_ethereum::{
    pb::eth::v2::{Block, Call, CallType, TransactionTrace},
    Event,
};

use super::{block_timestamp, keys};
use crate::{
    abi::tycho_router_v3_1::events::FeesTaken,
    decode::{self, revert::decode_revert, swaps::decode_hops, SwapCall},
    params::{Params, RouterConfig, RouterVersion},
    pb::tycho::router::v1::{
        ClientFee, FeeTaken, Hop, RouterCallError, RouterFeeConfig, Trade, Trades,
    },
};

const ZERO_ADDRESS: [u8; 20] = [0u8; 20];

/// Clamps a uint256 to u64; the router ABI uses u16/u32 here so anything larger is garbage.
fn saturating_u64(value: &BigInt) -> u64 {
    value
        .to_string()
        .parse::<u64>()
        .unwrap_or(u64::MAX)
}

/// Finds every call into a configured router's swap entry points, in every transaction
/// (including reverted ones), and decodes it into a [`Trade`].
#[substreams::handlers::map]
pub fn map_trades(params: String, block: Block, fee_store: StoreGetString) -> Result<Trades> {
    let params = Params::parse(&params)?;
    let timestamp = block_timestamp(&block);
    let mut trades = Vec::new();
    let mut errors = Vec::new();
    for tx in &block.transaction_traces {
        // A wrapper call that does not decode is reported once, however many router calls it made.
        let mut reported_wrappers = HashSet::new();
        for call in &tx.calls {
            let Some(router) = params.router(&call.address) else {
                continue;
            };
            let Some(decoded) = decode::decode_swap_call(router.version, call) else {
                continue;
            };
            let swap = match decoded {
                Ok(mut swap) => {
                    let own = std::mem::take(&mut swap.watermark);
                    match trade_watermark(&params, router.version, tx, call, own) {
                        Ok(watermark) => swap.watermark = watermark,
                        Err(err) => {
                            if reported_wrappers.insert(err.frame.index) {
                                errors.push(call_error(
                                    &params.chain,
                                    &block,
                                    timestamp,
                                    tx,
                                    err.frame,
                                    router,
                                    "wrapper_calldata",
                                    err.message,
                                ));
                            }
                        }
                    }
                    swap
                }
                Err(err) => {
                    errors.push(call_error(
                        &params.chain,
                        &block,
                        timestamp,
                        tx,
                        call,
                        router,
                        "calldata",
                        err.to_string(),
                    ));
                    continue;
                }
            };
            match build_trade(&params.chain, &block, timestamp, tx, call, router, swap, &fee_store)
            {
                Ok(trade) => trades.push(trade),
                Err(err) => errors.push(call_error(
                    &params.chain,
                    &block,
                    timestamp,
                    tx,
                    call,
                    router,
                    err.stage,
                    err.message,
                )),
            }
        }
    }
    Ok(Trades { trades, errors })
}

/// The watermark a router call is stored with: its own, or else the one on the swap call into the
/// wrapper that made it (see [`wrapper_watermark`]).
fn trade_watermark<'a>(
    params: &Params,
    version: RouterVersion,
    tx: &'a TransactionTrace,
    call: &Call,
    own: Vec<u8>,
) -> Result<Vec<u8>, WrapperDecodeError<'a>> {
    if !own.is_empty() {
        return Ok(own);
    }
    wrapper_watermark(params, version, tx, call)
}

/// A frame on the way up from a router call whose selector is a router swap entry point but whose
/// arguments do not decode under any router generation.
struct WrapperDecodeError<'a> {
    frame: &'a Call,
    message: String,
}

/// The watermark on the swap call into the contract that made router call `call`, or empty.
///
/// A wrapper (InBlock) takes the router's swap ABI and calls the router with calldata it
/// rebuilds, so the bytes its caller appended never reach the router. They are on the swap call
/// that reached the router's caller: walking up from the router call, the nearest frame run in the
/// caller's context, a delegatecall into its implementation or library or the call into the caller
/// itself, whose calldata is a swap of a router ABI. That calldata is what makes the caller a
/// wrapper, so no list of wrappers is needed. The walk passes only delegatecalls run in the
/// caller's context and ends at the call into the caller, so a sibling swap, an unrelated branch
/// or a transaction-wide guess never lends a watermark.
fn wrapper_watermark<'a>(
    params: &Params,
    version: RouterVersion,
    tx: &'a TransactionTrace,
    call: &Call,
) -> Result<Vec<u8>, WrapperDecodeError<'a>> {
    let wrapper = &call.caller;
    // A router's own swap call is a trade in its own right, with its own watermark.
    if params.router(wrapper).is_some() {
        return Ok(Vec::new());
    }
    let mut parent = call.parent_index;
    // Each step goes one frame up, so the depth bounds the walk.
    for _ in 0..call.depth {
        let Some(frame) = call_at(tx, parent) else {
            break;
        };
        let delegated = frame.call_type == CallType::Delegate as i32 && &frame.caller == wrapper;
        let entered = frame.call_type == CallType::Call as i32 && &frame.address == wrapper;
        if !delegated && !entered {
            break;
        }
        match decode_any_generation(version, frame) {
            Some(Ok(swap)) => return Ok(swap.watermark),
            Some(Err(message)) => return Err(WrapperDecodeError { frame, message }),
            None if delegated => parent = frame.parent_index,
            None => break,
        }
    }
    Ok(Vec::new())
}

/// The call numbered `index` in `tx`. Firehose numbers a transaction's calls in order without
/// gaps, so the position answers; the scan is only for a trace that breaks that.
fn call_at(tx: &TransactionTrace, index: u32) -> Option<&Call> {
    index
        .checked_sub(1)
        .and_then(|i| tx.calls.get(i as usize))
        .filter(|c| c.index == index)
        .or_else(|| {
            tx.calls
                .iter()
                .find(|c| c.index == index)
        })
}

/// Decodes `frame` as a swap of any router generation, `version` first: a wrapper can take
/// another generation's ABI than the router it calls.
fn decode_any_generation(version: RouterVersion, frame: &Call) -> Option<Result<SwapCall, String>> {
    let mut failed = None;
    let others = RouterVersion::ALL
        .into_iter()
        .filter(|v| *v != version);
    for v in std::iter::once(version).chain(others) {
        match decode::decode_swap_call(v, frame) {
            Some(Ok(swap)) => return Some(Ok(swap)),
            Some(Err(err)) => {
                failed.get_or_insert(err);
            }
            None => {}
        }
    }
    failed.map(Err)
}

struct TradeDecodeError {
    stage: &'static str,
    message: String,
}

#[allow(clippy::too_many_arguments)]
fn call_error(
    chain: &str,
    block: &Block,
    timestamp: u64,
    tx: &TransactionTrace,
    call: &Call,
    router: &RouterConfig,
    stage: &'static str,
    error: String,
) -> RouterCallError {
    RouterCallError {
        chain: chain.to_string(),
        block_number: block.number,
        block_timestamp: timestamp,
        tx_hash: tx.hash.clone(),
        tx_index: tx.index,
        call_index: call.index,
        router: router.address.clone(),
        router_version: router.version.as_str().to_string(),
        stage: stage.to_string(),
        error,
        tx_success: tx.status == 1,
        call_success: !call.status_failed && !call.status_reverted,
        state_committed: !call.state_reverted,
    }
}

#[allow(clippy::too_many_arguments)]
fn build_trade(
    chain: &str,
    block: &Block,
    timestamp: u64,
    tx: &TransactionTrace,
    call: &Call,
    router: &RouterConfig,
    swap: SwapCall,
    fee_store: &StoreGetString,
) -> std::result::Result<Trade, TradeDecodeError> {
    // Whether the call returned normally, which decides where the amount out comes from. It is
    // not whether the chain kept the result: see `Trade.state_committed`.
    let call_success = !call.status_failed && !call.status_reverted;
    let (amount_out, revert) = if call_success {
        match decode::decode_amount_out(&call.return_data) {
            Ok(v) => (v.to_string(), Default::default()),
            Err(err) => {
                return Err(TradeDecodeError { stage: "amount_out", message: err.to_string() });
            }
        }
    } else {
        let mut revert = decode_revert(&call.return_data);
        if revert.reason.is_empty() && revert.selector.is_empty() {
            revert.reason = call.failure_reason.clone();
        }
        (String::new(), revert)
    };

    let hops = match decode_hops(swap.method, &swap.swaps) {
        Ok(hops) => hops,
        Err(err) if call_success => {
            return Err(TradeDecodeError { stage: "hops", message: err });
        }
        Err(err) => {
            substreams::log::info!(
                "undecodable swaps payload in tx 0x{} call {}: {err}",
                hex::encode(&tx.hash),
                call.index
            );
            Vec::new()
        }
    };
    let hops = hops
        .into_iter()
        .enumerate()
        .map(|(i, hop)| Hop {
            index: i as u32,
            executor: hop.executor,
            token_in_index: hop
                .token_in_index
                .map(u32::from)
                .unwrap_or_default(),
            token_out_index: hop
                .token_out_index
                .map(u32::from)
                .unwrap_or_default(),
            split: hop.split.unwrap_or_default(),
            protocol_data: hop.protocol_data,
        })
        .collect();

    let fees_taken = call
        .logs
        .iter()
        .filter_map(FeesTaken::match_and_decode)
        .flat_map(|ev| {
            let token = ev.token;
            ev.fees
                .into_iter()
                .map(move |fee| (token.clone(), fee))
        })
        .enumerate()
        .map(|(index, (token, (recipient, amount)))| FeeTaken {
            recipient,
            amount: amount.to_string(),
            role: match index {
                0 => "router",
                1 => "client",
                _ => "unknown",
            }
            .to_string(),
            token,
        })
        .collect();

    let client_fee = swap
        .client_fee
        .as_ref()
        .map(|c| ClientFee {
            fee_bps: saturating_u64(&c.fee_bps),
            receiver: c.receiver.clone(),
            max_client_contribution: c.max_client_contribution.to_string(),
            deadline: c.deadline.to_string(),
            has_signature: !c.signature.is_empty(),
        });
    let lookup = FeeLookup {
        tx_origin: &tx.from,
        client: swap
            .client_fee
            .as_ref()
            .map(|c| c.receiver.as_slice()),
        token_in: &swap.token_in,
        token_out: &swap.token_out,
    };
    let router_fee_config = resolve_fee_config(fee_store, router, call.begin_ordinal, &lookup);

    Ok(Trade {
        chain: chain.to_string(),
        block_number: block.number,
        block_timestamp: timestamp,
        tx_hash: tx.hash.clone(),
        tx_index: tx.index,
        call_index: call.index,
        tx_success: tx.status == 1,
        call_success,
        state_committed: !call.state_reverted,
        router: router.address.clone(),
        router_version: router.version.as_str().to_string(),
        strategy: swap.method.as_str().to_string(),
        funding: swap.funding.as_str().to_string(),
        eoa: tx.from.clone(),
        msg_sender: call.caller.clone(),
        receiver: swap.receiver,
        token_in: swap.token_in,
        token_out: swap.token_out,
        amount_in: swap.amount_in.to_string(),
        expected_amount_out: swap
            .expected_amount_out
            .map(|v| v.to_string())
            .unwrap_or_default(),
        min_amount_out: swap.min_amount_out.to_string(),
        amount_out,
        native_value: call
            .value
            .as_ref()
            .map(|v| BigInt::from_unsigned_bytes_be(&v.bytes).to_string())
            .unwrap_or_else(|| "0".to_string()),
        gas_used: call.gas_consumed,
        revert_selector: revert.selector,
        revert_reason: revert.reason,
        client_fee,
        router_fee_config,
        fees_taken,
        n_tokens: swap.n_tokens.unwrap_or_default(),
        hops,
        watermark: swap.watermark,
        wrap_eth: swap.wrap_eth,
        unwrap_eth: swap.unwrap_eth,
    })
}

/// A router positive slippage of 100% in fee units. Router positive slippage bps exist only on the
/// `uint32` calculator generation, so they are always on its denominator.
const FULL_ROUTER_POSITIVE_SLIPPAGE_BPS: u64 = 100_000_000;

/// The denominator the fee bps of a calculator are on.
///
/// The scale belongs to the calculator, not to the router that resolves to it: a router rotated
/// onto a calculator of another generation reports bps on that generation's denominator. So an
/// observed scale wins, and the generation the router shipped with is only the fallback for a
/// calculator no observed event gives away.
fn bps_scale(observed: Option<u64>, router: RouterVersion) -> Option<u64> {
    observed.or_else(|| router.default_bps_scale())
}

/// A client cap of 100% in fee units, which captures as much as no cap does. The FeeCalculator
/// reports it for a client without a cap.
const UNCAPPED_POSITIVE_SLIPPAGE_BPS: u64 = 100_000_000;

/// What a trade's fee configuration depends on besides the calculator.
struct FeeLookup<'a> {
    tx_origin: &'a [u8],
    /// The signed client fee receiver, if the trade carries one.
    client: Option<&'a [u8]>,
    token_in: &'a [u8],
    token_out: &'a [u8],
}

/// The router fee on output for a trade, as `FeeCalculator._applyTokenPairFee` resolves it: a
/// pair fee replaces the default fee, and against a client's custom fee the lower one applies.
fn fee_on_output_with_pair_fee(fee_on_output: u64, custom: Option<u64>, pair: Option<u64>) -> u64 {
    match (pair, custom) {
        (None, _) => fee_on_output,
        (Some(pair), None) => pair,
        (Some(pair), Some(custom)) => pair.min(custom),
    }
}

/// Resolves the router fee configuration in effect at `ordinal`, applying per-client overrides
/// the same way `FeeCalculator._resolveClient` does (zero client falls back to `tx.origin`).
fn resolve_fee_config(
    store: &StoreGetString,
    router: &RouterConfig,
    ordinal: u64,
    lookup: &FeeLookup,
) -> Option<RouterFeeConfig> {
    if router.version == RouterVersion::V2 {
        return None;
    }
    let fee_calculator = store
        .get_at(ordinal, keys::router_fee_calculator(&router.address))
        .and_then(|v| hex::decode(v.trim_start_matches("0x")).ok())
        .or_else(|| router.fee_calculator.clone())?;
    let observed_scale = store
        .get_at(ordinal, keys::fee_bps_scale(&fee_calculator))
        .and_then(|v| v.parse::<u64>().ok());
    let bps_scale = bps_scale(observed_scale, router.version)?;
    let client = match lookup.client {
        Some(c) if c != ZERO_ADDRESS => c,
        _ => lookup.tx_origin,
    };
    let get_u64 = |key: String| {
        store
            .get_at(ordinal, key)
            .and_then(|v| v.parse::<u64>().ok())
    };
    let custom_output = get_u64(keys::custom_fee_on_output(&fee_calculator, client));
    let custom_client = get_u64(keys::custom_fee_on_client_fee(&fee_calculator, client));
    let (token0, token1) = if lookup.token_in <= lookup.token_out {
        (lookup.token_in, lookup.token_out)
    } else {
        (lookup.token_out, lookup.token_in)
    };
    let pair_fee = get_u64(keys::token_pair_fee(&fee_calculator, token0, token1));
    let fee_on_output_bps = fee_on_output_with_pair_fee(
        custom_output
            .or_else(|| get_u64(keys::fee_on_output(&fee_calculator)))
            .unwrap_or_default(),
        custom_output,
        pair_fee,
    );
    let fee_on_client_fee_bps = custom_client
        .or_else(|| get_u64(keys::fee_on_client_fee(&fee_calculator)))
        .unwrap_or_default();
    let global_router_bps = get_u64(keys::router_positive_slippage(&fee_calculator));
    // Older calculators turn capture on and off with `PositiveSlippageToggled`. A calculator with
    // a router positive slippage bps has no switch, so its router positive slippage bps alone
    // decides what the router captures.
    let positive_slippage_enabled = router.version == RouterVersion::V3_1 &&
        (global_router_bps.is_some() ||
            store
                .get_at(ordinal, keys::positive_slippage(&fee_calculator))
                .is_some_and(|v| v == "1"));
    // A calculator that never emitted a router positive slippage event captures the full surplus.
    let router_positive_slippage_bps =
        get_u64(keys::custom_router_positive_slippage(&fee_calculator, client))
            .or(global_router_bps)
            .unwrap_or(FULL_ROUTER_POSITIVE_SLIPPAGE_BPS);
    let client_positive_slippage_share_bps =
        get_u64(keys::client_positive_slippage_share(&fee_calculator, client)).unwrap_or_default();
    let positive_slippage_cap_bps = get_u64(keys::positive_slippage_cap(&fee_calculator, client))
        .unwrap_or(UNCAPPED_POSITIVE_SLIPPAGE_BPS);
    Some(RouterFeeConfig {
        fee_calculator,
        fee_on_output_bps,
        fee_on_client_fee_bps,
        custom_fee_on_output: custom_output.is_some(),
        custom_fee_on_client_fee: custom_client.is_some(),
        positive_slippage_enabled,
        router_positive_slippage_bps,
        client_positive_slippage_share_bps,
        bps_scale,
        positive_slippage_cap_bps,
        token_pair_fee: pair_fee.is_some(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    use crate::decode::tests::fixture;

    const ROUTER: [u8; 20] = [0x22; 20];
    const WRAPPER: [u8; 20] = [0x55; 20];
    const WRAPPER_IMPL: [u8; 20] = [0x66; 20];
    const ACCOUNT: [u8; 20] = [0x77; 20];
    const HELPER: [u8; 20] = [0x88; 20];

    /// A `splitSwapPermit2` (V3.1 ABI) with `mark` appended: the call into the wrapper.
    fn wrapper_input(mark: &[u8]) -> Vec<u8> {
        let mut input = fixture("test_split_swap_strategy_encoder");
        input.extend_from_slice(mark);
        input
    }

    /// The `splitSwap` the wrapper makes, rebuilt without any trailing bytes.
    fn router_input() -> Vec<u8> {
        fixture("test_split_swap_strategy_with_fees")
    }

    /// Calldata of a contract's own ABI (an ERC-20 `transfer`), with `mark` appended.
    fn own_abi_input(mark: &[u8]) -> Vec<u8> {
        let mut input = hex::decode("a9059cbb").unwrap();
        input.extend_from_slice(&[0u8; 64]);
        input.extend_from_slice(mark);
        input
    }

    fn frame(
        index: u32,
        parent_index: u32,
        depth: u32,
        call_type: CallType,
        caller: [u8; 20],
        address: [u8; 20],
        input: Vec<u8>,
    ) -> Call {
        Call {
            index,
            parent_index,
            depth,
            call_type: call_type as i32,
            caller: caller.to_vec(),
            address: address.to_vec(),
            input,
            ..Default::default()
        }
    }

    fn trace(calls: Vec<Call>) -> TransactionTrace {
        TransactionTrace { calls, ..Default::default() }
    }

    fn params() -> Params {
        Params::parse(&format!("chain=ethereum&routers=0x{}:v3_1", hex::encode(ROUTER))).unwrap()
    }

    /// The shape InBlock has on chain: account -> wrapper (proxy) -> delegatecall into its
    /// implementation -> router, with the router call made in the proxy's context.
    fn wrapped(mark: &[u8]) -> TransactionTrace {
        trace(vec![
            frame(1, 0, 0, CallType::Call, ACCOUNT, ACCOUNT, Vec::new()),
            frame(2, 1, 1, CallType::Call, ACCOUNT, WRAPPER, wrapper_input(mark)),
            frame(3, 2, 2, CallType::Delegate, WRAPPER, WRAPPER_IMPL, wrapper_input(mark)),
            frame(4, 3, 3, CallType::Call, WRAPPER, ROUTER, router_input()),
        ])
    }

    /// The watermark the router call `index` of `tx` inherits, with no own watermark.
    fn inherited(tx: &TransactionTrace, index: u32) -> Vec<u8> {
        let call = call_at(tx, index).unwrap();
        trade_watermark(&params(), RouterVersion::V3_1, tx, call, Vec::new())
            .unwrap_or_else(|err| panic!("unexpected wrapper error: {}", err.message))
    }

    #[test]
    fn a_wrapped_router_call_takes_the_watermark_of_the_call_into_the_wrapper() {
        assert_eq!(inherited(&wrapped(b"propeller/example"), 4), b"propeller/example".to_vec());
    }

    #[test]
    fn an_own_watermark_is_kept() {
        let tx = wrapped(b"propeller/example");
        let call = call_at(&tx, 4).unwrap();
        let kept = trade_watermark(&params(), RouterVersion::V3_1, &tx, call, b"own".to_vec());
        assert_eq!(kept.ok(), Some(b"own".to_vec()));
    }

    #[test]
    fn the_wrapper_call_must_carry_one() {
        assert!(inherited(&wrapped(b""), 4).is_empty());
    }

    /// A wrapper call that matches a swap selector but does not decode is reported, at the frame
    /// it was read from, rather than dropped.
    #[test]
    fn a_wrapper_call_that_does_not_decode_is_an_error() {
        let mut tx = wrapped(b"propeller/example");
        tx.calls[1].input.truncate(100);
        tx.calls[2].input.truncate(100);
        let call = call_at(&tx, 4).unwrap();
        let err = trade_watermark(&params(), RouterVersion::V3_1, &tx, call, Vec::new())
            .expect_err("a wrapper decode error");
        assert_eq!(err.frame.index, 3);
    }

    /// A wrapper that takes another router generation's ABI than the router it calls.
    #[test]
    fn a_wrapper_on_another_generation_still_lends_its_watermark() {
        let tx = wrapped(b"propeller/example");
        let call = call_at(&tx, 4).unwrap();
        let watermark = trade_watermark(&params(), RouterVersion::V3_0, &tx, call, Vec::new());
        assert_eq!(watermark.ok(), Some(b"propeller/example".to_vec()));
    }

    /// A contract called with its own ABI (a settlement, an aggregator, a smart account) is not
    /// a wrapper, whatever bytes trail its calldata.
    #[test]
    fn a_caller_not_called_with_the_router_abi_lends_nothing() {
        let mut tx = wrapped(b"");
        tx.calls[1].input = own_abi_input(b"propeller/example");
        tx.calls[2].input = own_abi_input(b"propeller/example");
        assert!(inherited(&tx, 4).is_empty());
    }

    /// A router calling a router: the outer call is a trade of its own and keeps its watermark.
    #[test]
    fn a_router_as_caller_lends_nothing() {
        let tx = wrapped(b"propeller/example");
        let both = Params::parse(&format!(
            "chain=ethereum&routers=0x{}:v3_1,0x{}:v3_1",
            hex::encode(ROUTER),
            hex::encode(WRAPPER)
        ))
        .unwrap();
        let call = call_at(&tx, 4).unwrap();
        let watermark = trade_watermark(&both, RouterVersion::V3_1, &tx, call, Vec::new());
        assert_eq!(watermark.ok(), Some(Vec::new()));
    }

    /// Wrapper logic run by delegatecall from the account itself (a Safe's MultiSend, a smart
    /// account module): the router-ABI calldata is on a delegatecall in the account's context.
    #[test]
    fn a_wrapper_run_by_delegatecall_lends_its_watermark() {
        let tx = trace(vec![
            frame(1, 0, 0, CallType::Call, ACCOUNT, ACCOUNT, own_abi_input(b"")),
            frame(2, 1, 1, CallType::Delegate, ACCOUNT, HELPER, own_abi_input(b"")),
            frame(
                3,
                2,
                2,
                CallType::Delegate,
                ACCOUNT,
                WRAPPER_IMPL,
                wrapper_input(b"propeller/example"),
            ),
            frame(4, 3, 3, CallType::Call, ACCOUNT, ROUTER, router_input()),
        ]);
        assert_eq!(inherited(&tx, 4), b"propeller/example".to_vec());
    }

    /// Two wrapped swaps in one batch, each under its own call into the wrapper: each router call
    /// takes the watermark of its own ancestor, never its sibling's.
    #[test]
    fn sibling_swaps_keep_their_own_watermarks() {
        let tx = trace(vec![
            frame(1, 0, 0, CallType::Call, ACCOUNT, ACCOUNT, Vec::new()),
            frame(2, 1, 1, CallType::Call, ACCOUNT, WRAPPER, wrapper_input(b"propeller/first")),
            frame(3, 2, 2, CallType::Call, WRAPPER, ROUTER, router_input()),
            frame(4, 1, 1, CallType::Call, ACCOUNT, WRAPPER, wrapper_input(b"propeller/second")),
            frame(5, 4, 2, CallType::Call, WRAPPER, ROUTER, router_input()),
        ]);
        assert_eq!(inherited(&tx, 3), b"propeller/first".to_vec());
        assert_eq!(inherited(&tx, 5), b"propeller/second".to_vec());
    }

    /// The wrapper calls a helper, and the helper calls the router: the router's caller is the
    /// helper, which was not called with a router swap, so the wrapper's watermark two levels up
    /// is not lent.
    #[test]
    fn a_wrapper_above_the_routers_caller_lends_nothing() {
        let tx = trace(vec![
            frame(1, 0, 0, CallType::Call, ACCOUNT, ACCOUNT, Vec::new()),
            frame(2, 1, 1, CallType::Call, ACCOUNT, WRAPPER, wrapper_input(b"propeller/example")),
            frame(3, 2, 2, CallType::Call, WRAPPER, HELPER, own_abi_input(b"")),
            frame(4, 3, 3, CallType::Call, HELPER, ROUTER, router_input()),
        ]);
        assert!(inherited(&tx, 4).is_empty());
    }

    #[test]
    fn a_call_is_found_by_its_index() {
        let tx = wrapped(b"");
        assert_eq!(call_at(&tx, 3).map(|c| c.index), Some(3));
        assert!(call_at(&tx, 0).is_none());
        assert!(call_at(&tx, 9).is_none());
        let gapped = trace(vec![frame(5, 0, 0, CallType::Call, ACCOUNT, ACCOUNT, Vec::new())]);
        assert_eq!(call_at(&gapped, 5).map(|c| c.index), Some(5));
    }

    #[test]
    fn without_a_pair_fee_the_fee_on_output_stands() {
        assert_eq!(fee_on_output_with_pair_fee(100, None, None), 100);
        assert_eq!(fee_on_output_with_pair_fee(40, Some(40), None), 40);
    }

    #[test]
    fn a_pair_fee_replaces_the_default_fee_in_both_directions() {
        assert_eq!(fee_on_output_with_pair_fee(100, None, Some(300)), 300);
        assert_eq!(fee_on_output_with_pair_fee(100, None, Some(0)), 0);
    }

    #[test]
    fn against_a_custom_fee_the_lower_one_applies() {
        assert_eq!(fee_on_output_with_pair_fee(40, Some(40), Some(300)), 40);
        assert_eq!(fee_on_output_with_pair_fee(400, Some(400), Some(300)), 300);
    }

    /// The rotation this fixes: a v3_0 router pointed at a calculator of the next generation
    /// reports its bps on 100000000, and reading 10000 off the router makes the rate 10000 times
    /// too large.
    #[test]
    fn an_observed_scale_beats_the_router_generation() {
        assert_eq!(bps_scale(Some(100_000_000), RouterVersion::V3_0), Some(100_000_000));
        assert_eq!(bps_scale(Some(10_000), RouterVersion::V3_1), Some(10_000));
    }

    #[test]
    fn without_one_the_router_generation_answers() {
        assert_eq!(bps_scale(None, RouterVersion::V3_0), Some(10_000));
        assert_eq!(bps_scale(None, RouterVersion::V3_1), Some(100_000_000));
    }

    #[test]
    fn v2_has_no_scale_either_way() {
        assert_eq!(bps_scale(None, RouterVersion::V2), None);
    }
}
