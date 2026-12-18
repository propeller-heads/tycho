//! Traces the legs with `debug_traceCall`: the calls the token makes to other contracts and the
//! storage slots its transfer path reads.
//!
//! The legs traced are those the `base` scenario simulates. Each transaction is traced on top of
//! the state the earlier ones left, rebuilt from their `prestateTracer` diffs as state overrides.

use std::collections::{BTreeMap, BTreeSet};

use alloy::{
    primitives::{Address, B256},
    rpc::types::{
        state::StateOverride,
        trace::geth::{
            CallFrame, DiffMode,
            GethDebugBuiltInTracerType::{self, CallTracer, PreStateTracer},
            GethDebugTracerConfig, GethDebugTracerType, GethDebugTracingCallOptions,
            GethDebugTracingOptions, GethTrace, PreStateFrame,
        },
        BlockOverrides, TransactionRequest,
    },
    sol_types::SolCall,
};
use serde_json::json;
use tycho_common::{models::token::ExternalCall, Bytes};

use super::{
    error::AnalysisError,
    evm::{first_word, revert_reason},
    legs::LegCalls,
    market::Market,
    scenario::Scenario,
    simulator::Simulator,
};
use crate::{
    erc20::{transferCall, transferFromCall},
    BytesCodec,
};

/// What the traces of the legs showed.
#[derive(Debug, Clone, Default)]
pub struct TracedLegs {
    /// Token slots a leg read without writing, with their value before the first leg that read
    /// them: configuration the transfer depends on, such as fee rates, flags, limits and
    /// exemption lists.
    pub read_only_slots: BTreeMap<B256, B256>,
    /// Calls the token made to addresses other than itself and the parties of the trade.
    pub calls: Vec<ExternalCall>,
    /// Why the token refused to pay the buy out of the pool; `None` when it paid.
    pub refused_payout: Option<String>,
}

impl TracedLegs {
    fn add_leg_trace(&mut self, trace: &LegTrace, market: &Market) {
        for (slot, value) in &trace.read_only {
            self.read_only_slots
                .entry(*slot)
                .or_insert(*value);
        }
        collect_calls(&trace.root, market, "read", &mut self.calls);
    }
}

struct LegTrace {
    root: CallFrame,
    read_only: BTreeMap<B256, B256>,
    diff: DiffMode,
}

/// Traces the legs of the `base` scenario: the buy and, in the next block, the sell on top of it.
/// Of a call sent before the sell only the state change is traced, at the same time as the buy,
/// which it does not depend on: the sell's `transferFrom` runs the token code that matters. The
/// call before the buy is not traced: it only records balances. Fails when a trace call fails, so
/// that an incomplete trace is never taken for a token without external calls.
pub async fn trace_legs(simulator: &Simulator) -> Result<TracedLegs, AnalysisError> {
    let (legs, mut state) = simulator.legs_request(&Scenario::realistic("base"));
    let LegCalls { before_buy: _, buy, before_sell, sell } = legs.calls;
    let market = simulator.market();
    let buy_block = market
        .block
        .first_simulated_block(legs.environment, 0);
    let sell_block = market.block.block_after(&buy_block);
    let change_before_sell = async {
        match &before_sell {
            Some(tx) => trace_state_change(simulator, tx, &sell_block, &state)
                .await
                .map(Some),
            None => Ok(None),
        }
    };
    let (buy, change_before_sell) =
        tokio::try_join!(trace_leg(simulator, &buy, &buy_block, &state), change_before_sell)?;

    let mut traced =
        TracedLegs { refused_payout: refused_payout(&buy.root, market), ..Default::default() };
    traced.add_leg_trace(&buy, market);
    if buy.root.error.is_some() {
        return Ok(traced);
    }
    apply_state_diff(&mut state, &buy.diff);
    if let Some(change) = &change_before_sell {
        apply_state_diff(&mut state, change);
    }
    let sell = trace_leg(simulator, &sell, &sell_block, &state).await?;
    traced.add_leg_trace(&sell, market);
    Ok(traced)
}

/// The reason the token refused the pool's `transfer` of the bought tokens, depth first: the
/// call reverted or returned `false`.
fn refused_payout(frame: &CallFrame, market: &Market) -> Option<String> {
    let payout = frame.from == market.pool &&
        frame.to == Some(market.token) &&
        transferCall::abi_decode(frame.input.as_ref()).is_ok();
    if payout {
        let output = frame
            .output
            .as_ref()
            .map(|o| o.as_ref())
            .unwrap_or_default();
        if frame.error.is_some() {
            return Some(revert_reason(output, frame.error.as_deref()));
        }
        if output.len() >= 32 && first_word(output).is_zero() {
            return Some("transfer returned false".to_string());
        }
    }
    frame
        .calls
        .iter()
        .find_map(|child| refused_payout(child, market))
}

/// Which leg a call into the token belongs to: paying the buyer out of the pool, forwarding to
/// the receiving wallet, moving tokens into the pool, or only reading.
fn leg_of(frame: &CallFrame, market: &Market) -> &'static str {
    let input = frame.input.as_ref();
    if let Ok(call) = transferCall::abi_decode(input) {
        return match call._to {
            to if to == market.pool => "sell",
            to if to == market.participants.wallet => "transfer",
            _ => "buy",
        };
    }
    if transferFromCall::abi_decode(input).is_ok() {
        return "sell";
    }
    "read"
}

async fn trace_leg(
    simulator: &Simulator,
    tx: &TransactionRequest,
    block: &BlockOverrides,
    state: &StateOverride,
) -> Result<LegTrace, AnalysisError> {
    let (prestate, diff, calls) = tokio::try_join!(
        debug_trace(simulator, tx, block, state, PreStateTracer, false),
        debug_trace(simulator, tx, block, state, PreStateTracer, true),
        debug_trace(simulator, tx, block, state, CallTracer, false),
    )?;
    let GethTrace::PreStateTracer(PreStateFrame::Default(prestate)) = prestate else {
        return Err(AnalysisError::UnexpectedResponse(
            "prestateTracer returned an unexpected frame".to_string(),
        ));
    };
    let GethTrace::PreStateTracer(PreStateFrame::Diff(diff)) = diff else {
        return Err(AnalysisError::UnexpectedResponse(
            "prestateTracer diff returned an unexpected frame".to_string(),
        ));
    };
    let GethTrace::CallTracer(root) = calls else {
        return Err(AnalysisError::UnexpectedResponse(
            "callTracer returned an unexpected frame".to_string(),
        ));
    };
    let written: BTreeSet<B256> = diff
        .post
        .get(&simulator.market().token)
        .map(|account| {
            account
                .storage
                .keys()
                .copied()
                .collect()
        })
        .unwrap_or_default();
    let read_only = prestate
        .0
        .get(&simulator.market().token)
        .map(|account| {
            account
                .storage
                .iter()
                .filter(|(slot, _)| !written.contains(*slot))
                .map(|(slot, value)| (*slot, *value))
                .collect()
        })
        .unwrap_or_default();
    Ok(LegTrace { root, read_only, diff })
}

async fn trace_state_change(
    simulator: &Simulator,
    tx: &TransactionRequest,
    block: &BlockOverrides,
    state: &StateOverride,
) -> Result<DiffMode, AnalysisError> {
    let diff = debug_trace(simulator, tx, block, state, PreStateTracer, true).await?;
    let GethTrace::PreStateTracer(PreStateFrame::Diff(diff)) = diff else {
        return Err(AnalysisError::UnexpectedResponse(
            "prestateTracer diff returned an unexpected frame".to_string(),
        ));
    };
    Ok(diff)
}

async fn debug_trace(
    simulator: &Simulator,
    tx: &TransactionRequest,
    block: &BlockOverrides,
    state: &StateOverride,
    tracer: GethDebugBuiltInTracerType,
    diff_mode: bool,
) -> Result<GethTrace, AnalysisError> {
    let tracer_config = match tracer {
        PreStateTracer => json!({ "diffMode": diff_mode }),
        CallTracer |
        GethDebugBuiltInTracerType::FourByteTracer |
        GethDebugBuiltInTracerType::FlatCallTracer |
        GethDebugBuiltInTracerType::NoopTracer |
        GethDebugBuiltInTracerType::MuxTracer |
        GethDebugBuiltInTracerType::Erc7562Tracer => json!({}),
    };
    let options = GethDebugTracingCallOptions {
        tracing_options: GethDebugTracingOptions {
            tracer: Some(GethDebugTracerType::BuiltInTracer(tracer)),
            tracer_config: GethDebugTracerConfig(tracer_config),
            ..Default::default()
        },
        state_overrides: Some(state.clone()),
        block_overrides: Some(block.clone()),
        tx_index: None,
    };
    simulator
        .trace_call(tx, &options)
        .await
        .map_err(|e| AnalysisError::rpc(format!("{tracer:?} (diffMode={diff_mode})"), e))
}

/// Folds a leg's state changes into `state`. Geth leaves slots that became zero out of `post`,
/// so slots only in `pre` are set to zero explicitly.
fn apply_state_diff(state: &mut StateOverride, diff: &DiffMode) {
    for (address, pre) in &diff.pre {
        let post = diff.post.get(address);
        let entry = state.entry(*address).or_default();
        let slots = entry
            .state_diff
            .get_or_insert_with(Default::default);
        for slot in pre.storage.keys() {
            if post.is_none_or(|p| !p.storage.contains_key(slot)) {
                slots.insert(*slot, B256::ZERO);
            }
        }
    }
    for (address, post) in &diff.post {
        let entry = state.entry(*address).or_default();
        let slots = entry
            .state_diff
            .get_or_insert_with(Default::default);
        slots.extend(
            post.storage
                .iter()
                .map(|(k, v)| (*k, *v)),
        );
        if let Some(balance) = post.balance {
            entry.balance = Some(balance);
        }
    }
}

/// Collects every call the token made, depth first, except calls back into itself, to the
/// parties of the trade and to precompiles, a proxy's delegate call that forwards the call it
/// received unchanged, and a beacon proxy's lookup of where to forward: a static call that
/// returns the forward's target, whatever the beacon names its getter. Any
/// other delegate call counts: its target's code runs as the token's, so a contract that can
/// change it can change how the token transfers. Each call is labelled with the leg of the call
/// into the token it happened under.
fn collect_calls(
    frame: &CallFrame,
    market: &Market,
    leg: &'static str,
    out: &mut Vec<ExternalCall>,
) {
    let is_party = |to: &Address| {
        [market.token, market.pool].contains(to) || market.participants.all().contains(to)
    };
    let leg = if frame.to == Some(market.token) && frame.from != market.token {
        leg_of(frame, market)
    } else {
        leg
    };
    let is_forward = |child: &CallFrame| forwards(frame, child);
    let forward_targets: Vec<Address> = frame
        .calls
        .iter()
        .filter(|child| is_forward(child))
        .filter_map(|child| child.to)
        .collect();
    for child in &frame.calls {
        let beacon_lookup = child
            .typ
            .eq_ignore_ascii_case("STATICCALL") &&
            child
                .output
                .as_ref()
                .filter(|output| output.len() == 32)
                .is_some_and(|output| {
                    forward_targets.contains(&Address::from_word(B256::from_slice(output)))
                });
        if child.from == market.token && !is_forward(child) && !beacon_lookup {
            if let Some(to) = child
                .to
                .filter(|to| !is_party(to) && !is_precompile(*to))
            {
                out.push(ExternalCall {
                    leg: leg.to_string(),
                    target: to.to_bytes(),
                    selector: (child.input.len() >= 4)
                        .then(|| Bytes::from(child.input[..4].to_vec())),
                    reverted: child.error.is_some(),
                });
            }
        }
        collect_calls(child, market, leg, out);
    }
}

/// Whether `child` is a proxy's delegate call that forwards the call `frame` received unchanged.
fn forwards(frame: &CallFrame, child: &CallFrame) -> bool {
    child
        .typ
        .eq_ignore_ascii_case("DELEGATECALL") &&
        child.input == frame.input
}

/// Precompiles and system contracts sit at the lowest addresses (0x01 to 0x0a, RIP-7212 at
/// 0x100); they cannot change how a token transfers.
fn is_precompile(address: Address) -> bool {
    address.0[..18]
        .iter()
        .all(|byte| *byte == 0)
}

#[cfg(test)]
mod tests {
    use alloy::{
        primitives::{Bytes as AlloyBytes, U256},
        rpc::types::trace::geth::AccountState,
        sol,
    };

    use super::*;
    use crate::services::token_analyzer::simulation::{
        market::tests::market, runner::getReservesCall,
    };

    sol! {
        function childImplementation() view returns (address);
    }

    fn frame(from: Address, to: Address, typ: &str, input: &[u8]) -> CallFrame {
        CallFrame {
            from,
            to: Some(to),
            typ: typ.to_string(),
            input: AlloyBytes::copy_from_slice(input),
            ..Default::default()
        }
    }

    #[test]
    fn collects_token_calls_except_to_known_parties_and_proxy_forwarding() {
        let market = market();
        let veto = Address::repeat_byte(9);
        let library = Address::repeat_byte(3);
        let transfer = transferCall::SELECTOR;
        let mut forward = frame(market.token, Address::repeat_byte(5), "DELEGATECALL", &transfer);
        forward.calls = vec![
            frame(market.token, veto, "CALL", &[1, 2, 3, 4, 5]),
            frame(market.token, market.pool, "STATICCALL", &getReservesCall::SELECTOR),
            frame(market.token, library, "DELEGATECALL", &[1, 1, 1, 1]),
            frame(market.token, Address::repeat_byte(4), "CALL", &[]),
            frame(market.token, Address::with_last_byte(1), "STATICCALL", &[0; 128]),
        ];
        let mut root = frame(market.pool, market.token, "CALL", &transfer);
        root.calls = vec![forward];
        let mut calls = Vec::new();
        collect_calls(&root, &market, "buy", &mut calls);
        let targets: Vec<Bytes> = calls
            .iter()
            .map(|c| c.target.clone())
            .collect();
        assert_eq!(
            targets,
            [veto.to_bytes(), library.to_bytes(), Address::repeat_byte(4).to_bytes()]
        );
        assert_eq!(calls[0].selector, Some(Bytes::from(vec![1, 2, 3, 4])));
        assert_eq!(calls[1].selector, Some(Bytes::from(vec![1, 1, 1, 1])));
        assert_eq!(calls[2].selector, None);
    }

    #[test]
    fn skips_a_beacon_lookup_that_returns_the_forward_target() {
        let market = market();
        let (beacon, implementation) = (Address::repeat_byte(6), Address::repeat_byte(5));
        let transfer = transferCall::SELECTOR;
        let lookup = |returns: Address| {
            // `childImplementation()`: beacons name their getter differently.
            let mut lookup =
                frame(market.token, beacon, "STATICCALL", &childImplementationCall::SELECTOR);
            lookup.output = Some(AlloyBytes::from(returns.into_word().to_vec()));
            lookup
        };
        let forward = || frame(market.token, implementation, "DELEGATECALL", &transfer);
        let call_with = |calls: Vec<CallFrame>| {
            let mut call = frame(market.pool, market.token, "CALL", &transfer);
            call.calls = calls;
            call
        };

        let mut calls = Vec::new();
        collect_calls(
            &call_with(vec![lookup(implementation), forward()]),
            &market,
            "buy",
            &mut calls,
        );
        assert!(calls.is_empty());
        collect_calls(&call_with(vec![lookup(implementation)]), &market, "buy", &mut calls);
        collect_calls(
            &call_with(vec![lookup(Address::repeat_byte(4)), forward()]),
            &market,
            "buy",
            &mut calls,
        );
        let targets: Vec<Bytes> = calls
            .iter()
            .map(|c| c.target.clone())
            .collect();
        assert_eq!(targets, [beacon.to_bytes(), beacon.to_bytes()]);
    }

    #[test]
    fn labels_calls_with_the_leg_they_happen_under() {
        let market = market();
        let tax = Address::repeat_byte(9);
        let under = |caller: Address, input: Vec<u8>| {
            let mut frame = frame(caller, market.token, "CALL", &input);
            frame.calls = vec![frame_to(market.token, tax)];
            frame
        };
        let mut sell_tx =
            frame(market.participants.wallet, market.participants.router, "CALL", &[0; 4]);
        sell_tx.calls = vec![under(
            market.participants.router,
            transferFromCall {
                _from: market.participants.wallet,
                _to: market.pool,
                _value: U256::from(1),
            }
            .abi_encode(),
        )];
        let mut swap_frame = frame(market.participants.router, market.pool, "CALL", &[0; 4]);
        swap_frame.calls = vec![under(
            market.pool,
            transferCall { _to: market.participants.router, _value: U256::from(1) }.abi_encode(),
        )];
        let mut buy_tx =
            frame(market.participants.buyer, market.participants.router, "CALL", &[0; 4]);
        buy_tx.calls = vec![
            swap_frame,
            under(
                market.participants.router,
                transferCall { _to: market.participants.wallet, _value: U256::from(1) }
                    .abi_encode(),
            ),
        ];

        let mut calls = Vec::new();
        collect_calls(&buy_tx, &market, "read", &mut calls);
        collect_calls(&sell_tx, &market, "read", &mut calls);
        let legs: Vec<&str> = calls
            .iter()
            .map(|c| c.leg.as_str())
            .collect();
        assert_eq!(legs, ["buy", "transfer", "sell"]);
    }

    /// The buy as traced: the router calls the pair's `swap`, which reverts with "UniswapV2: K"
    /// when `payout_error` is `None`, and the pair calls the token's `transfer` to the router,
    /// which reverts with `payout_error` or returns `payout_output`.
    fn swap_buy(market: &Market, payout_error: Option<&str>, payout_output: Vec<u8>) -> CallFrame {
        let mut payout = frame(
            market.pool,
            market.token,
            "CALL",
            &transferCall { _to: market.participants.router, _value: U256::from(1) }.abi_encode(),
        );
        payout.error = payout_error.map(str::to_string);
        payout.output = Some(payout_output.into());
        let mut swap_frame = frame(market.participants.router, market.pool, "CALL", &[0; 4]);
        swap_frame.error = Some("execution reverted".to_string());
        swap_frame.calls = vec![payout];
        let mut buy_tx =
            frame(market.participants.buyer, market.participants.router, "CALL", &[0; 4]);
        buy_tx.calls = vec![swap_frame];
        buy_tx
    }

    #[test]
    fn a_token_refusing_the_payout_is_told_apart_from_a_pair_refusing_the_swap() {
        let market = market();
        let reason = alloy::sol_types::Revert { reason: "Trading not open".to_string() };
        let reverted = swap_buy(
            &market,
            Some("execution reverted"),
            alloy::sol_types::SolError::abi_encode(&reason),
        );
        assert_eq!(refused_payout(&reverted, &market).as_deref(), Some("Trading not open"));
        let returned_false = swap_buy(&market, None, vec![0; 32]);
        assert_eq!(
            refused_payout(&returned_false, &market).as_deref(),
            Some("transfer returned false")
        );
        let paid = swap_buy(
            &market,
            None,
            U256::from(1)
                .to_be_bytes::<32>()
                .to_vec(),
        );
        assert_eq!(refused_payout(&paid, &market), None);
    }

    fn frame_to(from: Address, to: Address) -> CallFrame {
        frame(from, to, "CALL", &[1, 2, 3, 4])
    }

    #[test]
    fn carry_forward_zeroes_slots_cleared_by_the_leg() {
        let token = Address::repeat_byte(7);
        let (kept, cleared) = (B256::repeat_byte(1), B256::repeat_byte(2));
        let mut pre = AccountState::default();
        pre.storage
            .insert(kept, B256::repeat_byte(5));
        pre.storage
            .insert(cleared, B256::repeat_byte(6));
        let mut post = AccountState::default();
        post.storage
            .insert(kept, B256::repeat_byte(9));
        let diff = DiffMode {
            pre: [(token, pre)].into_iter().collect(),
            post: [(token, post)].into_iter().collect(),
        };
        let mut state = StateOverride::default();
        apply_state_diff(&mut state, &diff);
        let slots = state[&token]
            .state_diff
            .as_ref()
            .expect("diff set");
        assert_eq!(slots[&kept], B256::repeat_byte(9));
        assert_eq!(slots[&cleared], B256::ZERO);
    }
}
