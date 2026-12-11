//! The pairs' history and swaps, against what the deployed pairs did.
//!
//! - `assets/history.json`: per pair, what the indexer streams for it block by block, from its
//!   creation to 4 December 2026, and the block's swap with the output the pair paid. USDC/USDT's
//!   last two blocks are simulated on top of the chain's (`eth_simulateV1`): orders, loans and
//!   liquidity, then only a transfer of USDT to the pair.
//! - `assets/swaps.json`: transactions of one or more swaps and the pair's answer to each, its
//!   output or its revert, on states of the pairs and states reached by real calls on a fork. A
//!   swap the pair refused at the caller's output floor carries that floor, a swap the caller
//!   capped at a number of ticks to fill (`swap(p, cap)`) that cap. `after` is what the transaction
//!   left changed, `parked` and `solve` what it left in its transient storage, `parked_before` what
//!   an earlier call of it left parked. Some transactions come without `after`: their source
//!   recorded only the answers.
//! - `assets/curve.json`: the deployed code's answers of the curve's and the pair's pure math, for
//!   `pair/curve/tests.rs`.
//! - `assets/gas.json`: swaps on states real calls built, the gas of the pair's call traced (and of
//!   its flips' frames), and the steps each swap counts.
//!
//! A state is written as the attributes the package emits for it, zero ones left out.

use std::{
    collections::{HashMap, HashSet},
    str::FromStr,
};

use alloy::primitives::keccak256;
use num_bigint::BigUint;
use num_traits::ToPrimitive;
use rstest::rstest;
use serde::Deserialize;
use tycho_client::feed::{synchronizer::ComponentWithState, BlockHeader};
use tycho_common::{
    dto::ProtocolStateDelta,
    models::{
        protocol::{ProtocolComponent, ProtocolComponentState},
        token::Token,
        Chain,
    },
    simulation::{
        errors::{SimulationError, TransitionError},
        protocol_sim::{
            Balances, BlockContext, GetAmountOutResult, PoolSwap, Price, ProtocolSim,
            QueryPoolSwapParams, SwapConstraint,
        },
    },
    Bytes,
};

use super::{
    attributes::{apply, is_read},
    gas::{counted, flip_gas, Work},
    pair::{State, TxScratch, IMPLEMENTATION, U256},
    state::{UniPoolV3State, IMPLEMENTATION_ATTRIBUTE},
};
use crate::{
    evm::query_pool_swap::{
        calculate_trade_price, price_to_f64_with_decimals, test_helpers::to_price,
    },
    protocol::models::TryFromWithBlock,
    utils::decimals_scale,
};

const USDC_USDT: &str = "0x61e35fabdd47d136d8684aa7886c435979c5a5f9";
const USDT0_WETH: &str = "0xd3c4fb4c2e5d7b833d1cdd13414bc9ee8b0e2341";
const EV_WETH: &str = "0x701733b745c5313512331cb5dc42da3db657e625";

#[derive(Deserialize)]
struct StreamedBlock {
    block: u64,
    timestamp: u64,
    updated: HashMap<String, Bytes>,
    deleted: Vec<String>,
    balances: HashMap<Bytes, Bytes>,
    /// Whether token0 came out, the input and the output.
    swap: Option<(bool, String, String)>,
}

impl StreamedBlock {
    fn delta(&self) -> (ProtocolStateDelta, Balances) {
        // a block that changes no attribute of the pair streams no delta of it, only balances
        let mut delta = ProtocolStateDelta::default();
        delta
            .updated_attributes
            .extend(self.updated.clone());
        delta
            .deleted_attributes
            .extend(self.deleted.clone());
        let component_balances = HashMap::from([(PAIR.to_string(), self.balances.clone())]);
        (delta, Balances { component_balances, ..Default::default() })
    }
}

/// The component id the tests give every pair.
const PAIR: &str = "0x01";

fn history(pair: &str) -> Vec<StreamedBlock> {
    let mut pairs: HashMap<String, Vec<StreamedBlock>> =
        serde_json::from_str(include_str!("assets/history.json")).unwrap();
    pairs.remove(pair).unwrap()
}

async fn decode(
    attributes: HashMap<String, Bytes>,
    balances: HashMap<Bytes, Bytes>,
    timestamp: u64,
) -> Result<UniPoolV3State, String> {
    UniPoolV3State::try_from_with_header(
        ComponentWithState {
            state: ProtocolComponentState::new(PAIR, attributes, balances),
            component: ProtocolComponent { id: PAIR.to_string(), ..Default::default() },
            component_tvl: None,
            entrypoints: vec![],
        },
        BlockHeader { timestamp, ..Default::default() },
        &HashMap::default(),
        &HashMap::default(),
        &Default::default(),
    )
    .await
    .map_err(|error| error.to_string())
}

/// The pair at the end of `block`, decoded at its creation and streamed from there.
async fn streamed(pair: &str, block: u64) -> UniPoolV3State {
    let mut blocks = history(pair).into_iter();
    let creation = blocks.next().unwrap();
    let mut state = decode(creation.updated, creation.balances, creation.timestamp)
        .await
        .unwrap();
    for next in blocks.take_while(|b| b.block <= block) {
        let (delta, balances) = next.delta();
        state
            .delta_transition(delta, &HashMap::new(), &balances)
            .unwrap();
        state.apply_block(&BlockContext::new(next.block, next.timestamp));
    }
    state
}

fn token(address: &[u8; 20], decimals: u32) -> Token {
    Token::new(&Bytes::from(address.to_vec()), "T", decimals, 0, &[Some(0)], Chain::Ethereum, 100)
}

fn tokens(state: &UniPoolV3State) -> [Token; 2] {
    let pair = &state.state.pair;
    let [token0, token1] = &state.state.token;
    [(token0, pair.precision0), (token1, pair.precision1)]
        .map(|(t, precision)| token(&t.token_address, 18 - precision.ilog10()))
}

fn refusal<T: std::fmt::Debug>(result: Result<T, SimulationError>) -> String {
    match result {
        Err(SimulationError::InvalidInput(message, None)) => message,
        other => panic!("not a refusal: {other:?}"),
    }
}

/// Every swap of the three pairs, quoted on the state streamed before it: the output is what the
/// pair paid, and the returned state, once its transaction has ended, the one streamed after it.
#[tokio::test]
async fn test_history_quotes_its_swaps() {
    let mut swaps = 0;
    for pair in [USDC_USDT, USDT0_WETH, EV_WETH] {
        for next in history(pair) {
            let Some((is_token0_out, amount_in, amount_out)) = &next.swap else { continue };
            let mut before = streamed(pair, next.block - 1).await;
            before.apply_block(&BlockContext::new(next.block, next.timestamp));
            let [token0, token1] = tokens(&before);
            let (token_in, token_out) =
                if *is_token0_out { (&token1, &token0) } else { (&token0, &token1) };
            let amount_in = BigUint::from_str(amount_in).unwrap();
            let quote = before
                .get_amount_out(amount_in, token_in, token_out)
                .unwrap();
            assert_eq!(quote.amount.to_string(), *amount_out, "{pair} at {}", next.block);

            let mut left = quote.new_state;
            let after = streamed(pair, next.block).await;
            assert!(!ProtocolSim::eq(&after, left.as_ref()), "its transaction has not ended");
            left.delta_transition(Default::default(), &HashMap::new(), &Balances::default())
                .unwrap();
            assert!(ProtocolSim::eq(&after, left.as_ref()), "{pair} after {}", next.block);
            swaps += 1;
        }
    }
    assert_eq!(swaps, 12);
}

/// A block that only transfers tokens to the pair changes none of its attributes, and the balance
/// its orders are paid from: the pair pays the second output in the next block, the first without
/// the transfer.
#[tokio::test]
async fn test_a_transfer_to_the_pair_reaches_its_quotes() {
    let mut before = streamed(USDC_USDT, 26553133).await;
    let after = streamed(USDC_USDT, 26553134).await;
    before.apply_block(&BlockContext::new(26553135, after.timestamp));
    let [usdc, usdt] = tokens(&before);
    for (amount_in, without, with) in [
        (1_000_000_007u64, "1001283816", "1001283816"),
        (9_999_999_967, "10011729172", "10011729518"),
        (15_000_000_013, "15016473018", "15016473479"),
        (21_000_000_001, "21021916640", "21021917216"),
    ] {
        for (state, expected) in [(&before, without), (&after, with)] {
            let quote = state
                .get_amount_out(BigUint::from(amount_in), &usdc, &usdt)
                .unwrap();
            assert_eq!(quote.amount.to_string(), expected, "{amount_in} USDC");
        }
    }
}

#[derive(Deserialize)]
struct Case {
    name: String,
    state: HashMap<String, Bytes>,
    transactions: Vec<Transaction>,
}

#[derive(Deserialize)]
struct Transaction {
    timestamp: u64,
    /// The side that comes out, the input, the pair's answer, for a swap it refused at the
    /// caller's output floor that floor, and for a capped swap its cap.
    swaps: Vec<Swap>,
    after: Option<HashMap<String, Bytes>>,
    /// The sides the transaction left parked, in its transient storage, where recorded.
    parked: Option<[bool; 2]>,
    /// The sides the transaction had parked before these swaps (an earlier call of the same
    /// transaction), where it had.
    parked_before: Option<[bool; 2]>,
    /// The solve of the curve its transient storage held after it, where recorded: its key (the
    /// keccak256 the pair keeps), status, D and spot, or none.
    solve: Option<Vec<String>>,
}

#[derive(Deserialize)]
struct Swap(usize, String, String, #[serde(default)] Option<String>, #[serde(default)] Option<u16>);

/// The quote of `swap(p)`, or of `swap(p, cap)` with `cap` already clamped to the pair's
/// `[minFillTicks, maxFillTicks]`: the sweep fills at most that many ticks, and the state it leaves
/// keeps the pair's own `maxFillTicks`.
fn quote_swap(
    state: &dyn ProtocolSim,
    cap: Option<u16>,
    amount_in: BigUint,
    token_in: &Token,
    token_out: &Token,
) -> Result<GetAmountOutResult, SimulationError> {
    let Some(cap) = cap else { return state.get_amount_out(amount_in, token_in, token_out) };
    let mut capped = state
        .as_any()
        .downcast_ref::<UniPoolV3State>()
        .unwrap()
        .clone();
    let own = std::mem::replace(&mut capped.state.pair.max_fill_ticks, cap);
    let mut quote = capped.get_amount_out(amount_in, token_in, token_out)?;
    let mut left = quote
        .new_state
        .as_any()
        .downcast_ref::<UniPoolV3State>()
        .unwrap()
        .clone();
    left.state.pair.max_fill_ticks = own;
    quote.new_state = Box::new(left);
    Ok(quote)
}

/// The refusals of the swap's entry and preamble, which the pair raises before its sweep: a swap it
/// refused at the caller's output floor, checked right after the sweep, got past them.
const BEFORE_THE_FLOOR: [&str; 4] = [
    "UniPoolPairPaused(1)",
    "UniPoolPairInvalidAmount()",
    "UniPoolPairLiquidationParked()",
    "UniPoolPairLiquidationUnpriceable()",
];

/// Sets the attributes of `values`, an empty one to zero.
fn set(state: &mut State, values: &HashMap<String, Bytes>) {
    for (name, value) in values {
        let value = if value.is_empty() { &Bytes::from(vec![0]) } else { value };
        match name.as_str() {
            "balance0" => state.token[0].balance_of = U256::try_from_be_slice(value).unwrap(),
            "balance1" => state.token[1].balance_of = U256::try_from_be_slice(value).unwrap(),
            _ => apply(state, name, value).unwrap(),
        }
    }
}

fn cases() -> Vec<(String, UniPoolV3State, Vec<Transaction>)> {
    let cases: Vec<Case> = serde_json::from_str(include_str!("assets/swaps.json")).unwrap();
    cases
        .into_iter()
        .map(|case| {
            let mut state = State::default();
            set(&mut state, &case.state);
            let state = UniPoolV3State {
                component_id: PAIR.into(),
                state,
                implementation: IMPLEMENTATION.to_vec().into(),
                timestamp: 0,
            };
            (case.name, state, case.transactions)
        })
        .collect()
}

/// Every recorded swap is answered as the pair answered it, and leaves what the pair left, its park
/// verdict included.
#[test]
fn test_swaps_match_the_chain() {
    for (name, pair, transactions) in cases() {
        let tokens = tokens(&pair);
        for (i, transaction) in transactions.iter().enumerate() {
            let mut start = pair.clone();
            if let Some(parked) = transaction.parked_before {
                start.state.tx.parked = parked;
            }
            let mut state: Box<dyn ProtocolSim> = Box::new(start);
            state.apply_block(&BlockContext::new(0, transaction.timestamp));
            for Swap(side, amount_in, answer, floor, cap) in &transaction.swaps {
                let amount_in = BigUint::from_str(amount_in).unwrap();
                let quote =
                    quote_swap(state.as_ref(), *cap, amount_in, &tokens[1 - side], &tokens[*side]);
                if let Some(floor) = floor {
                    // a refusal at the floor undoes the call: the swap leaves nothing
                    assert_eq!(answer, "UniPoolPairInsufficientOutput()");
                    match quote {
                        Ok(quote) => {
                            let floor = BigUint::from_str(floor).unwrap();
                            assert!(quote.amount < floor, "{name}, transaction {i}");
                        }
                        refused => {
                            let refusal = refusal(refused);
                            let early = BEFORE_THE_FLOOR.contains(&refusal.as_str());
                            assert!(!early, "{name}, transaction {i}: {refusal}");
                        }
                    }
                    continue;
                }
                match quote {
                    Ok(quote) => {
                        assert_eq!(quote.amount.to_string(), *answer, "{name}, transaction {i}");
                        state = quote.new_state;
                    }
                    refused => assert_eq!(refusal(refused), *answer, "{name}, transaction {i}"),
                }
            }
            let left = state
                .as_any()
                .downcast_ref::<UniPoolV3State>()
                .unwrap();
            if let Some(after) = &transaction.after {
                let mut expected = pair.state.clone();
                set(&mut expected, after);
                expected.tx = left.state.tx;
                assert_eq!(left.state, expected, "after {name}, transaction {i}");
            }
            if let Some(parked) = transaction.parked {
                assert_eq!(left.state.tx.parked, parked, "parked after {name}, transaction {i}");
            }
            if let Some(solve) = &transaction.solve {
                let left_solve = left
                    .state
                    .tx
                    .spot_cache
                    .map(|c| {
                        let key = [c.key.value0, c.key.value1, c.key.ann, c.key.gamma]
                            .map(|word| word.to_be_bytes::<32>())
                            .concat();
                        vec![
                            keccak256(key).to_string(),
                            format!("{:?}", c.status),
                            c.d.to_string(),
                            c.live_spot_wad.to_string(),
                        ]
                    })
                    .unwrap_or_default();
                assert_eq!(&left_solve, solve, "solve after {name}, transaction {i}");
            }
        }
    }
}

/// The recorded state named `name`, at `timestamp`.
fn case(name: &str, timestamp: u64) -> UniPoolV3State {
    let (_, mut state, _) = cases()
        .into_iter()
        .find(|case| case.0 == name)
        .unwrap();
    state.apply_block(&BlockContext::new(0, timestamp));
    state
}

/// The limit is an input the pair accepts, as its successor, and its output is the second number.
/// The spot price is what a small swap (a thousandth of the limit) pays to 0.1%, and no more: no
/// swap buys cheaper. EV/WETH selling EV has the ragged edge `limits` describes.
#[rstest]
#[case::usdc_usdt(
    USDC_USDT,
    26553131,
    [("48502789316", "48538572186"), ("1523844688", "1503057341")]
)]
#[case::usdc_usdt_filling_orders_first(
    USDC_USDT,
    26553105,
    [("44013720839", "44026300444"), ("6129381627", "6118364960")]
)]
#[case::ev_weth(
    EV_WETH,
    529164429,
    [
        ("29820195981163480216141", "2559081265624453"),
        ("2661614445109340", "28671434742498945615740"),
    ]
)]
#[tokio::test]
async fn test_limits_and_spot_price(
    #[case] pair: &str,
    #[case] block: u64,
    #[case] expected: [(&str, &str); 2],
) {
    let state = streamed(pair, block).await;
    let tokens = tokens(&state);
    for (side_in, limits) in expected.into_iter().enumerate() {
        let (token_in, token_out) = (&tokens[side_in], &tokens[1 - side_in]);
        let quote = |amount: &BigUint| {
            state
                .get_amount_out(amount.clone(), token_in, token_out)
                .unwrap()
                .amount
        };
        let (max_in, max_out) = state
            .get_limits(token_in.address.clone(), token_out.address.clone())
            .unwrap();
        assert_eq!((max_in.to_string().as_str(), max_out.to_string().as_str()), limits);
        assert_eq!(quote(&max_in), max_out);
        quote(&(&max_in + 1u8));

        let small = &max_in / 1000u32;
        let paid = small.to_f64().unwrap() / decimals_scale(token_in.decimals);
        let bought = quote(&small).to_f64().unwrap() / decimals_scale(token_out.decimals);
        let spot = state
            .spot_price(token_out, token_in)
            .unwrap();
        let premium = paid / bought / spot - 1.0;
        assert!((-1e-9..1e-3).contains(&premium), "{pair}: spot {spot}, premium {premium}");
    }
}

fn limits(state: &UniPoolV3State, token_in: &Token, token_out: &Token) -> (BigUint, BigUint) {
    state
        .get_limits(token_in.address.clone(), token_out.address.clone())
        .unwrap()
}

/// A paused pair refuses every input, so its limits are zero and it has no price.
#[tokio::test]
async fn test_a_paused_pair_has_no_limits_and_no_price() {
    let paused = streamed(USDC_USDT, 26527061).await;
    let [usdc, usdt] = tokens(&paused);
    assert_eq!(limits(&paused, &usdc, &usdt), (BigUint::ZERO, BigUint::ZERO));
    assert_eq!(refusal(paused.spot_price(&usdt, &usdc)), "UniPoolPairPaused(1)");
    let quote = paused.get_amount_out(BigUint::ZERO, &usdc, &usdt);
    assert_eq!(refusal(quote), "UniPoolPairPaused(1)");
}

/// A side whose due loans the swap's preamble leaves unliquidated cannot come out.
#[test]
fn test_a_parked_side_has_no_limits_and_no_price() {
    let state = case("a parked side", 1797296749);
    let [token0, token1] = tokens(&state);
    assert_eq!(limits(&state, &token0, &token1), (BigUint::ZERO, BigUint::ZERO));
    assert_eq!(refusal(state.spot_price(&token1, &token0)), "UniPoolPairLiquidationParked()");
    assert_ne!(limits(&state, &token1, &token0).0, BigUint::ZERO);
}

/// The best tick can hold an order its maker lends, an order its maker does not, or both. A small
/// swap pays the tick's price, over 1% better than the curve's here.
#[rstest]
#[case::lent("a lent order first", 1796533613, 0, 1_000_003)]
#[case::both("an order of each kind first", 1796386937, 1, 1_000_000_000_000_000_007)]
fn test_spot_price_of_the_best_order(
    #[case] name: &str,
    #[case] timestamp: u64,
    #[case] side: usize,
    #[case] amount_in: u64,
) {
    expect_spot_paid(&case(name, timestamp), side, amount_in);
}

/// A swap passes over a lent order the pair cannot deliver, whatever its size, for the curve: here
/// the best order, in the state the third recorded transaction on "a surplus advance standing"
/// left. A small swap pays the curve's price, 0.1% worse than the order's.
#[test]
fn test_spot_price_passes_over_an_order_the_pair_cannot_deliver() {
    let (_, mut state, transactions) = cases()
        .into_iter()
        .find(|case| case.0 == "a surplus advance standing")
        .unwrap();
    set(&mut state.state, transactions[2].after.as_ref().unwrap());
    state.apply_block(&BlockContext::new(0, transactions[2].timestamp));
    expect_spot_paid(&state, 0, 1_000_003);
}

/// The spot price is what a swap of `amount_in` taking out the `side` token pays, to 0.001%, and no
/// more.
fn expect_spot_paid(state: &UniPoolV3State, side: usize, amount_in: u64) {
    let tokens = tokens(state);
    let (token_in, token_out) = (&tokens[1 - side], &tokens[side]);
    let spot = state
        .spot_price(token_out, token_in)
        .unwrap();
    let quote = state
        .get_amount_out(amount_in.into(), token_in, token_out)
        .unwrap();
    let premium = amount_in as f64 / quote.amount.to_f64().unwrap() / spot - 1.0;
    assert!((-1e-9..1e-5).contains(&premium), "spot {spot}, premium {premium}");
}

#[test]
fn test_fee_adds_the_static_fees() {
    assert_eq!(case("a lent order first", 0).fee(), 72e-6);
}

/// A loan tick's version is a `uint232` the liquidation increments, checked: the recorded swap
/// liquidates its first due tick at a version just under the top as at version 0, and overflows at
/// the top.
#[test]
fn test_a_loan_tick_at_its_last_version() {
    let mut state = case("loans due by price", 1796081868);
    let [token0, token1] = tokens(&state);
    for (bits, answer) in [(231, "99681254"), (232, "Panic(17)")] {
        state.state.loans[0]
            .tick_mut(70)
            .version = (U256::ONE << bits) - U256::ONE;
        let quote = state.get_amount_out(BigUint::from(99_999_877u32), &token1, &token0);
        match quote {
            Ok(quote) => assert_eq!(quote.amount.to_string(), answer),
            refused => assert_eq!(refusal(refused), answer),
        }
    }
}

/// The pair's own `getCurveParams()` mid-ramp, its ramp fields overridden by an `eth_call` state
/// override at 26541583, its refusal of a ramp past `MAX_A`, and its checkpoint served while the
/// stamp matches although the reserves re-solve otherwise: `currentAGammaAndD` on the state
/// streamed at that block, with the same fields, gives the same `(ann, gamma, D)`, `D` re-solved
/// from the reserves, and the same revert.
#[rstest]
#[case::down_mid_ramp(
    Some([400000000, 100000000000000000, 1796203267, 200000000, 50000000000000000, 1796205267]),
    None,
    "300000000 75000000000000000 10459315435676828769502"
)]
#[case::up_a_quarter_in(
    Some([100000000, 200000000000000000, 1796203767, 400000000, 100000000000000000, 1796205767]),
    None,
    "175000000 175000000000000000 10459315376101509959811"
)]
#[case::past_max_a_mid_ramp(
    Some([400000000, 100000000000000000, 1796203267, 800000000, 50000000000000000, 1796205267]),
    None,
    "CryptoSwapInvalidInput()"
)]
#[case::checkpoint_stamp_matching(
    None,
    Some("10459315456813758315913"),
    "400000000 100000000000000000 10459315456813758315913"
)]
#[tokio::test]
async fn test_curve_mid_ramp_matches_the_pair(
    #[case] ramp: Option<[u64; 6]>,
    #[case] invariant_d: Option<&str>,
    #[case] expected: &str,
) {
    let mut state = streamed(USDC_USDT, 26541583)
        .await
        .state;
    let pair = &mut state.pair;
    if let Some([initial_ann, initial_gamma, initial_time, future_ann, future_gamma, future_time]) =
        ramp
    {
        (pair.initial_ann, pair.initial_gamma, pair.initial_a_gamma_time) =
            (initial_ann, initial_gamma, initial_time);
        (pair.future_ann, pair.future_gamma, pair.future_a_gamma_time) =
            (future_ann, future_gamma, future_time);
    }
    if let Some(d) = invariant_d {
        pair.invariant_d = U256::from_str(d).unwrap();
    }
    let got = match state.call(1796204267, |call| call.current_a_gamma_and_d()) {
        Ok(((ann, gamma, d), _)) => format!("{ann} {gamma} {d}"),
        Err(revert) => revert.to_string(),
    };
    assert_eq!(got, expected);
}

/// `UniPoolPairRamp._currentAGamma` as the deployed library answers it one second into a ramp of
/// ten, `ann` going up and `gamma` down. `ann`'s step divides exactly, 28931070 / 10, so one unit
/// less in its product moves `ann`; `gamma`'s step drops a remainder of 9, 28422972455859 / 10, so
/// `gamma` stays above the exact line (26021424492889, not 26021424492888.1) and one unit more in
/// its product moves it.
#[test]
fn test_a_ramp_truncates_gammas_step_and_keeps_anns_exact() {
    let mut state = State::default();
    let pair = &mut state.pair;
    (pair.initial_ann, pair.initial_gamma, pair.initial_a_gamma_time) =
        (960117, 28863721738474, 1796103618);
    (pair.future_ann, pair.future_gamma, pair.future_a_gamma_time) =
        (29891187, 440749282615, 1796103628);
    let ((ann, gamma), _) = state
        .call(1796103619, |call| call.current_a_gamma())
        .unwrap();
    assert_eq!((ann.to_string(), gamma.to_string()), ("3853224".into(), "26021424492889".into()));
}

/// A pair can hold less of a token than it accounts for, once the token's issuer destroyed some of
/// it. It refuses to pay one unit more than it holds and pays exactly that, as the deployed pair
/// does (`eth_call` at 26553131, its balance overridden); the limits end there.
#[tokio::test]
async fn test_an_output_the_pair_does_not_hold_is_refused() {
    let mut state = streamed(USDC_USDT, 26553131).await;
    let [usdc, usdt] = tokens(&state);
    let quote = |state: &UniPoolV3State, amount| state.get_amount_out(amount, &usdc, &usdt);
    let amount_in = BigUint::from(1_000_000_007u32);
    state.state.token[1].balance_of = U256::from(1_001_090_322);
    assert_eq!(
        quote(&state, amount_in.clone())
            .unwrap()
            .amount,
        BigUint::from(1_001_090_322u32)
    );

    state.state.token[1].balance_of = U256::from(1_001_090_321);
    assert_eq!(refusal(quote(&state, amount_in)), "OutputNotHeld()");
    let (max_in, max_out) = limits(&state, &usdc, &usdt);
    assert_eq!(
        quote(&state, max_in.clone())
            .unwrap()
            .amount,
        max_out
    );
    assert_eq!(refusal(quote(&state, max_in + 2u8)), "OutputNotHeld()");

    state.state.token[1].balance_of = U256::ZERO;
    assert_eq!(limits(&state, &usdc, &usdt), (BigUint::ZERO, BigUint::ZERO));
    assert_eq!(refusal(state.spot_price(&usdt, &usdc)), "OutputNotHeld()");
}

/// What a route through Tycho's router saves on the pair's call alone with everything cold: the
/// router has already touched the pair and the input token, and holds some of the output token.
/// It holds no EV: a route buying EV costs 8,375 more than the call alone.
const ROUTER_SAVES: u64 = 24_500;

/// The gas of swaps on states the pairs had, against the pair's `swapWithHint` traced on the node
/// at that block and time (net of the transaction's intrinsic and calldata gas, and on Arbitrum of
/// its L1 data), less what the router saves: the curve alone, the pair's own orders, after a trade.
#[rstest]
#[case::curve(USDC_USDT, 26547000, 1796269452, 1, "38013533", "37977746", 327_343)]
#[case::orders(USDC_USDT, 26547000, 1796273051, 0, "32227665079", "32253536176", 1_762_748)]
#[case::after_a_trade(USDC_USDT, 26541583, 1796204279, 0, "125690999", "125804958", 343_588)]
#[case::orders_after_a_trade(
    USDC_USDT,
    26541583,
    1796204417,
    0,
    "25805155147",
    "25826468556",
    1_557_113
)]
#[case::ev_weth(
    EV_WETH,
    529640000,
    1796267582,
    1,
    "1351936801702148",
    "14950529607794678302163",
    321_077
)]
#[tokio::test]
async fn test_gas_is_close_to_the_traced_calls(
    #[case] pair: &str,
    #[case] block: u64,
    #[case] timestamp: u64,
    #[case] side_in: usize,
    #[case] amount_in: &str,
    #[case] amount_out: &str,
    #[case] traced: u64,
) {
    let mut state = streamed(pair, block).await;
    state.apply_block(&BlockContext::new(block + 1, timestamp));
    let (out, gas) = swap(&state, side_in, amount_in);
    assert_eq!(out, amount_out);
    expect_gas(gas, traced - ROUTER_SAVES);
}

/// A second swap of a transaction on the pair, against the pair's call traced inside a route that
/// made both, where nothing it reads is cold.
#[tokio::test]
async fn test_gas_of_a_second_swap_is_close_to_the_traced_call() {
    let mut state = streamed(USDC_USDT, 26542193).await;
    state.apply_block(&BlockContext::new(26542194, 1796211589));
    let tokens = tokens(&state);
    let first = state
        .get_amount_out(BigUint::from(87_264_615u32), &tokens[1], &tokens[0])
        .unwrap();
    let second = first
        .new_state
        .get_amount_out(BigUint::from(36_451_984u32), &tokens[1], &tokens[0])
        .unwrap();
    expect_gas(second.gas.to_u64().unwrap(), 134_618);
}

/// Swaps that liquidate loans and that fill lent orders, against the pair's call on the fork that
/// reached the state, less what the router saves.
#[rstest]
#[case::loans("loans due by price", 1796081868, "99999877", 2_207_025)]
#[case::lent_orders("flipped liquidity cells", 1796082048, "3476560104", 1_205_662)]
fn test_gas_is_close_to_the_calls(
    #[case] name: &str,
    #[case] timestamp: u64,
    #[case] amount_in: &str,
    #[case] measured: u64,
) {
    let (_, gas) = swap(&case(name, timestamp), 1, amount_in);
    expect_gas(gas, measured - ROUTER_SAVES);
}

/// Swaps on a state real calls of the pair built and their calls traced on the node: each the first
/// of its transaction, the pair called alone (net of the transaction's intrinsic, calldata and L1
/// data gas), or a later one inside the route that made both.
#[derive(Deserialize)]
struct Traced {
    name: String,
    state: HashMap<String, Bytes>,
    swaps: Vec<TracedSwap>,
    #[serde(default)]
    later: Vec<TracedLater>,
}

/// A first swap: the time, the side that comes out, the input, the output, the gas traced, the
/// steps the swap counts (the others none) and the gas of its flips' frames.
#[derive(Deserialize)]
struct TracedSwap(u64, usize, String, String, u64, HashMap<String, u32>, u64);

/// A later swap: the time, the first swap's side out and input, the later one's side out, input
/// and output, its gas in the route and the steps it counts.
#[derive(Deserialize)]
struct TracedLater(u64, usize, String, usize, String, String, u64, HashMap<String, u32>);

/// The fixture's pairs, their swaps and later swaps.
fn traced() -> Vec<(String, UniPoolV3State, Traced)> {
    let cases: Vec<Traced> = serde_json::from_str(include_str!("assets/gas.json")).unwrap();
    cases
        .into_iter()
        .map(|case| {
            let mut state = State::default();
            set(&mut state, &case.state);
            let pair = UniPoolV3State {
                component_id: PAIR.into(),
                state,
                implementation: IMPLEMENTATION.to_vec().into(),
                timestamp: 0,
            };
            (case.name.clone(), pair, case)
        })
        .collect()
}

/// The steps a swap of `amount_in` with the side `side_out` coming out counts on `pair`.
fn work(pair: &UniPoolV3State, side_out: usize, amount_in: &str) -> Work {
    let at = pair
        .timestamp
        .max(pair.state.pair.last_update_timestamp);
    let amount = u128::from_str(amount_in).unwrap();
    counted(|| {
        pair.state
            .swap_exact_in(side_out == 0, amount, at)
    })
    .1
}

/// The steps `work` counts, by name, those it counts none of left out.
fn steps(work: Work) -> HashMap<String, u32> {
    [
        ("spot_lookups", work.spot_lookups),
        ("spot_misses", work.spot_misses),
        ("solves", work.solves),
        ("d_steps", work.d_steps),
        ("y_steps", work.y_steps),
        ("cubic_seeds", work.cubic_seeds),
        ("target_points", work.target_points),
        ("dynamic_fees", work.dynamic_fees),
        ("budgets", work.budgets),
        ("books", work.books),
        ("boundaries", work.boundaries),
        ("order_ticks", work.order_ticks),
        ("closes", work.closes),
        ("drains", work.drains),
        ("partials", work.partials),
        ("fill_words", work.fill_words),
        ("bookings", work.bookings),
        ("joins", work.joins),
        ("fresh_words", work.fresh_words),
        ("bitmap_words", work.bitmap_words),
        ("loan_ticks", work.loan_ticks),
        ("walks", work.walks),
        ("collected", work.collected),
        ("lent_legs", work.lent_legs),
        ("loan_sides", work.loan_sides),
    ]
    .into_iter()
    .filter(|&(_, n)| n != 0)
    .map(|(name, n)| (name.to_string(), n))
    .collect()
}

/// Swaps through books whose ticks hold liquidity cells with lent or dead orders, before and after
/// trades crossed them, and through loans fallen due, against the traced calls less what the router
/// saves. Each counts the steps recorded: a tick holding both kinds fills both, a cell's share
/// books into a slot from zero, into a drained one or joins one no longer fresh, a fill writes its
/// slot's first words; none is more than 8% under or 4% over, and the bookings' part is at most
/// 10% under their frames and at most 30% over (a share kept idle is priced as a booking that
/// writes its word from zero).
#[test]
fn test_gas_of_books_mixing_cells_and_orders_is_close_to_the_traced_calls() {
    for (name, pair, case) in traced() {
        for TracedSwap(timestamp, side_out, amount_in, amount_out, traced, recorded, flips) in
            &case.swaps
        {
            let mut pair = pair.clone();
            pair.apply_block(&BlockContext::new(0, *timestamp));
            let (out, gas) = swap(&pair, 1 - side_out, amount_in);
            assert_eq!(out, *amount_out, "{name}");
            let work = work(&pair, *side_out, amount_in);
            assert_eq!(&steps(work), recorded, "{name}");
            expect_gas(gas, traced - ROUTER_SAVES);
            let error = flip_gas(work) as f64 / (*flips).max(1) as f64 - 1.0;
            assert!(
                (*flips == 0 && flip_gas(work) == 0) || (-0.10..=0.30).contains(&error),
                "{name}: bookings {}, their frames {flips}",
                flip_gas(work)
            );
        }
    }
}

/// Later swaps of a transaction against the pair's call traced inside the route: one on a pair
/// holding loans, which the first one checked and liquidated, one on a pair whose loans all sit on
/// one side, one back the other way, and one filling orders the first one did not reach. That one
/// reads the book cold, which the estimate prices as a first swap that reached it would leave it,
/// warm: none is more than 20% under.
#[test]
fn test_gas_of_later_swaps_is_close_to_the_traced_calls() {
    for (name, pair, case) in traced() {
        for TracedLater(
            timestamp,
            first_out,
            first_in,
            side_out,
            amount_in,
            amount_out,
            traced,
            recorded,
        ) in &case.later
        {
            let mut pair = pair.clone();
            pair.apply_block(&BlockContext::new(0, *timestamp));
            let tokens = tokens(&pair);
            let first = pair
                .get_amount_out(
                    BigUint::from_str(first_in).unwrap(),
                    &tokens[1 - first_out],
                    &tokens[*first_out],
                )
                .unwrap();
            let after = first
                .new_state
                .as_any()
                .downcast_ref::<UniPoolV3State>()
                .unwrap();
            let (out, gas) = swap(after, 1 - side_out, amount_in);
            assert_eq!(out, *amount_out, "{name}");
            assert_eq!(&steps(work(after, *side_out, amount_in)), recorded, "{name}");
            expect_gas_within(gas, *traced, 0.20);
        }
    }
}

/// The output and the gas of a swap of `amount_in` of the side `side_in`.
fn swap(state: &UniPoolV3State, side_in: usize, amount_in: &str) -> (String, u64) {
    let tokens = tokens(state);
    let quote = state
        .get_amount_out(
            BigUint::from_str(amount_in).unwrap(),
            &tokens[side_in],
            &tokens[1 - side_in],
        )
        .unwrap();
    (quote.amount.to_string(), quote.gas.to_u64().unwrap())
}

/// An estimate at most 8% under the measure and at most 4% over: where it misses it reads low, as
/// an estimate over the cost makes the pair look dearer than it is.
fn expect_gas(gas: u64, measured: u64) {
    expect_gas_within(gas, measured, 0.08);
}

/// An estimate at most `under` below the measure and at most 4% over.
fn expect_gas_within(gas: u64, measured: u64, under: f64) {
    let error = gas as f64 / measured as f64 - 1.0;
    assert!((-under..=0.04).contains(&error), "gas {gas}, measured {measured}");
}

/// `SwapParams.amountIn` is a `uint128`: the pair answers 0 and 2^128 - 1, a wider input is
/// refused.
#[tokio::test]
async fn test_inputs_at_the_ends_of_uint128() {
    let state = streamed(USDC_USDT, 26528434).await;
    let [usdc, usdt] = tokens(&state);
    let quote = state.get_amount_out(BigUint::ZERO, &usdc, &usdt);
    assert_eq!(refusal(quote), "UniPoolPairInvalidAmount()");
    let max = BigUint::from(u128::MAX);
    let quote = state.get_amount_out(max, &usdc, &usdt);
    assert_eq!(refusal(quote), "UniPoolPairInsufficientSwapLiquidity()");
    // the bound refuses the first input past it, and every wider one, both ways
    for bits in [128u32, 192, 256] {
        let far = BigUint::from(1u8) << bits;
        for (token_in, token_out) in [(&usdc, &usdt), (&usdt, &usdc)] {
            let quote = state.get_amount_out(far.clone(), token_in, token_out);
            assert_eq!(
                refusal(quote),
                format!("amount {far} exceeds the uint128 SwapParams.amountIn")
            );
        }
    }
}

#[tokio::test]
async fn test_tokens_the_pair_does_not_trade_are_refused() {
    let state = streamed(USDC_USDT, 26528434).await;
    let [usdc, usdt] = tokens(&state);
    let foreign = token(&[0x0c; 20], 18);
    for (token_in, token_out) in [(&foreign, &usdc), (&usdt, &foreign), (&usdc, &usdc)] {
        let expected =
            format!("the pair does not trade {} for {}", token_in.address, token_out.address);
        let quote = state.get_amount_out(BigUint::from(1_000_000u32), token_in, token_out);
        assert_eq!(refusal(quote), expected);
        let limits = state.get_limits(token_in.address.clone(), token_out.address.clone());
        assert_eq!(refusal(limits), expected);
        assert_eq!(refusal(state.spot_price(token_out, token_in)), expected);
    }
}

/// A state and the one a quote returns, its transient storage included, read back from JSON.
#[tokio::test]
async fn test_states_survive_json() {
    let state = streamed(USDC_USDT, 26553131).await;
    let [usdc, usdt] = tokens(&state);
    let quote = state
        .get_amount_out(BigUint::from(1_000_000u32), &usdc, &usdt)
        .unwrap();
    let json = serde_json::to_string(&quote.new_state).unwrap();
    let read: Box<dyn ProtocolSim> = serde_json::from_str(&json).unwrap();
    assert!(ProtocolSim::eq(read.as_ref(), quote.new_state.as_ref()));
}

/// A quote never runs before the pair's last write: here a delta newer than the announced block.
#[tokio::test]
async fn test_a_delta_newer_than_the_announced_block() {
    let mut state = streamed(USDC_USDT, 26528682).await;
    let announced = state.timestamp;
    let after = streamed(USDC_USDT, 26528683).await;
    state.state = after.state.clone();
    let [usdc, usdt] = tokens(&state);
    let quote = |state: &UniPoolV3State| {
        state
            .get_amount_out(BigUint::from(10_000_000u32), &usdc, &usdt)
            .unwrap()
            .amount
    };
    assert_eq!(quote(&state), quote(&after));
    assert!(!state.apply_block(&BlockContext::new(0, announced)));
    assert!(state.apply_block(&BlockContext::new(0, after.timestamp)));
}

/// The state after a tick's deletion is the one before its creation.
#[tokio::test]
async fn test_a_deleted_tick_is_gone() {
    let mut state = streamed(USDC_USDT, 26553131).await;
    let before = state.clone();
    for name in ["exec0/7/dead/count", "loans1/7/loans", "cells/7/idle0"] {
        let created = ProtocolStateDelta {
            updated_attributes: HashMap::from([(name.into(), Bytes::from(vec![1]))]),
            ..Default::default()
        };
        let deleted = ProtocolStateDelta {
            deleted_attributes: HashSet::from([name.into()]),
            ..Default::default()
        };
        for (delta, is_gone) in [(created, false), (deleted, true)] {
            state
                .delta_transition(delta, &HashMap::new(), &Balances::default())
                .unwrap();
            assert_eq!(state == before, is_gone, "{name}");
        }
    }
}

/// A new implementation stops the quotes, before the tokens are looked at; an attribute this
/// version does not know does not.
#[tokio::test]
async fn test_a_new_implementation_stops_the_quotes() {
    let mut state = streamed(USDC_USDT, 26553131).await;
    let [usdc, usdt] = tokens(&state);
    for (name, error) in [("a_later_attribute", None), ("implementation", Some("0x11"))] {
        let mut delta = ProtocolStateDelta::default();
        delta
            .updated_attributes
            .insert(name.into(), Bytes::from(vec![0x11]));
        state
            .delta_transition(delta, &HashMap::new(), &Balances::default())
            .unwrap();
        match (state.get_amount_out(BigUint::from(1_000_000u32), &usdc, &usdt), error) {
            (Ok(_), None) => {}
            (Err(SimulationError::FatalError(message)), Some(error)) => {
                assert!(message.contains(error), "{message}")
            }
            (other, _) => panic!("{name}: {other:?}"),
        }
    }
    let quote = state.get_amount_out(BigUint::from(1_000_000u32), &usdc, &usdc);
    let limits = state.get_limits(usdc.address.clone(), usdc.address.clone());
    let price = state.spot_price(&usdc, &usdc);
    for result in [quote.map(drop), limits.map(drop), price.map(drop)] {
        match result {
            Err(SimulationError::FatalError(message)) => assert!(message.contains("0x11")),
            other => panic!("{other:?}"),
        }
    }
}

/// A snapshot missing a scalar or part of a tick, or holding a malformed value, is refused.
#[rstest]
#[case::scalar(&[("price_scale", None)], "price_scale")]
#[case::token(&[("token1/lowest_tick", None)], "token1/lowest_tick")]
#[case::orders(&[("exec0/5/populated", Some(vec![1]))], "exec0/5/lent/version")]
#[case::loans(&[("loans1/5/populated", Some(vec![1]))], "loans1/5/version")]
#[case::cell(&[("cells/5/idle1", Some(vec![1]))], "cells/5/idle0")]
#[case::too_wide(&[("swap_fee_gamma", Some(vec![1; 9]))], "swap_fee_gamma")]
#[case::implementation(&[("implementation", Some(vec![0x11]))], "implementation 0x11")]
#[tokio::test]
async fn test_a_broken_snapshot_is_refused(
    #[case] changes: &[(&str, Option<Vec<u8>>)],
    #[case] expected: &str,
) {
    let creation = history(USDC_USDT).remove(0);
    let mut attributes = creation.updated;
    for (name, value) in changes {
        match value {
            Some(value) => attributes.insert(name.to_string(), value.clone().into()),
            None => attributes.remove(*name),
        };
    }
    let error = decode(attributes, creation.balances, creation.timestamp)
        .await
        .unwrap_err();
    assert!(error.contains(expected), "{error}");
}

/// An attribute of a known family naming no field this version reads is not read and changes
/// nothing, set to any value or deleted: it sets no field and creates or removes no tick or cell,
/// whether the tick holds orders, a loan and a cell or nothing. A snapshot carrying such attributes
/// decodes as it does without them.
#[tokio::test]
async fn test_an_attribute_this_version_does_not_read_changes_nothing() {
    let mut state = streamed(USDC_USDT, 26553131).await;
    for name in ["exec0/7/dead/count", "loans1/7/loans", "cells/7/idle0"] {
        let created = ProtocolStateDelta {
            updated_attributes: HashMap::from([(name.into(), Bytes::from(vec![1]))]),
            ..Default::default()
        };
        state
            .delta_transition(created, &HashMap::new(), &Balances::default())
            .unwrap();
    }
    let before = state.clone();
    let later = [
        "exec0/7/a_later_field",
        "exec0/7/lent/a_later_field",
        "exec0/7/a_later_leg/count",
        "exec0/8/a_later_field",
        "loans1/7/a_later_field",
        "loans1/8/a_later_field",
        "cells/7/a_later_field",
        "cells/8/a_later_field",
        "a_later_scalar",
        "token0/a_later_field",
        "tick_grid/a_later_field",
        "a_later_family/7/populated",
    ];
    for name in later {
        assert!(!is_read(name), "{name}");
        for value in [vec![1], vec![0xff; 40]] {
            let updated = ProtocolStateDelta {
                updated_attributes: HashMap::from([(name.into(), Bytes::from(value))]),
                ..Default::default()
            };
            state
                .delta_transition(updated, &HashMap::new(), &Balances::default())
                .unwrap();
            assert_eq!(state, before, "{name} updated");
        }
        let deleted = ProtocolStateDelta {
            deleted_attributes: HashSet::from([name.into()]),
            ..Default::default()
        };
        state
            .delta_transition(deleted, &HashMap::new(), &Balances::default())
            .unwrap();
        assert_eq!(state, before, "{name} deleted");
    }

    let creation = history(USDC_USDT).remove(0);
    let plain = decode(creation.updated.clone(), creation.balances.clone(), creation.timestamp)
        .await
        .unwrap();
    let mut attributes = creation.updated;
    attributes.extend(later.map(|name| (name.to_string(), Bytes::from(vec![1]))));
    let decoded = decode(attributes, creation.balances, creation.timestamp)
        .await
        .unwrap();
    assert_eq!(decoded, plain);
}

/// Every attribute the package streamed for the three pairs, set or deleted, has a reader: a field
/// `apply` sets, the implementation, which the decoder and `delta_transition` read, or `paused`,
/// Tycho's pause marker of the component (the quotes read the whole `paused_mask`).
#[test]
fn test_every_streamed_attribute_has_a_reader() {
    let outside_apply = [IMPLEMENTATION_ATTRIBUTE, "paused"];
    for pair in [USDC_USDT, USDT0_WETH, EV_WETH] {
        for block in history(pair) {
            for name in block
                .updated
                .keys()
                .chain(&block.deleted)
            {
                let read = outside_apply.contains(&name.as_str()) || is_read(name);
                assert!(read, "{pair}: {name}");
            }
        }
    }
}

/// A delta whose last attribute does not fit its field moves nothing: not its deleted tick, not
/// the implementation, not the balance, and not the transient storage of a swap the state is in
/// the middle of.
#[tokio::test]
async fn test_a_delta_that_does_not_apply_leaves_the_state_as_it_was() {
    let pair = streamed(USDC_USDT, 26553131).await;
    let [usdc, usdt] = tokens(&pair);
    let quote = pair
        .get_amount_out(BigUint::from(1_000_000_007u32), &usdc, &usdt)
        .unwrap();
    let before = quote
        .new_state
        .as_any()
        .downcast_ref::<UniPoolV3State>()
        .unwrap()
        .clone();
    assert_ne!(before.state.tx, TxScratch::default());
    let tick = before.state.exec[1]
        .ticks
        .first()
        .expect("the pair holds orders")
        .tick;

    let mut delta = ProtocolStateDelta::default();
    delta
        .deleted_attributes
        .insert(format!("exec1/{tick}/populated"));
    delta
        .updated_attributes
        .insert(IMPLEMENTATION_ATTRIBUTE.to_string(), Bytes::from(vec![0x11; 20]));
    delta
        .updated_attributes
        .insert("paused_mask".to_string(), Bytes::from(vec![0xff; 33]));
    let balances = Balances {
        component_balances: HashMap::from([(
            PAIR.to_string(),
            HashMap::from([(usdc.address, Bytes::from(vec![5]))]),
        )]),
        ..Default::default()
    };

    let mut state = before.clone();
    let result = state.delta_transition(delta, &HashMap::new(), &balances);
    assert!(matches!(result, Err(TransitionError::DecodeError(_))), "{result:?}");
    assert_eq!(state, before);
}

/// A trade limit of `rate` whole units of `token_out` per unit of `token_in`, and the rate it is
/// to `query_pool_swap`.
fn trade_limit(rate: f64, token_in: &Token, token_out: &Token) -> (Price, f64) {
    let limit = to_price(rate, token_in, token_out);
    let read = price_to_f64_with_decimals(&limit, token_in.decimals, token_out.decimals).unwrap();
    (limit, read)
}

/// `query_pool_swap` of `token_in` for `token_out` at `limit`, with `tolerance` and the bounds on
/// the input.
fn query_trade_limit(
    state: &UniPoolV3State,
    (token_in, token_out): (&Token, &Token),
    limit: &Price,
    tolerance: f64,
    (min_amount_in, max_amount_in): (Option<BigUint>, Option<BigUint>),
) -> Result<PoolSwap, SimulationError> {
    let constraint = SwapConstraint::TradeLimitPrice {
        limit: limit.clone(),
        tolerance,
        min_amount_in,
        max_amount_in,
    };
    state.query_pool_swap(&QueryPoolSwapParams::new(
        token_in.clone(),
        token_out.clone(),
        constraint,
    ))
}

fn swap_amounts(swap: &PoolSwap) -> (BigUint, BigUint) {
    (swap.amount_in().clone(), swap.amount_out().clone())
}

/// EV/WETH, as streamed to block 529164429, takes 29820195981163480216147 EV, refuses the next
/// three inputs and takes the two after them, as the deployed pair answered `eth_call` at block
/// 529476092 with no transaction of the pair in between; it refuses every input under 11314771 EV
/// and under 2 wei of WETH. For limits from just under the spot rate to under the rate of the
/// largest input, in both directions, `TradeLimitPrice` answers an input the pair takes, at that
/// rate or better, whose successor the pair refuses or pays under the limit for, or the largest
/// input; and a zero swap above any rate the pair pays.
#[tokio::test]
async fn test_trade_limit_price_ends_at_an_input_the_pair_takes() {
    let state = streamed(EV_WETH, 529164429).await;
    let [ev, weth] = tokens(&state);
    let takes = |amount: u128, token_in: &Token, token_out: &Token| {
        state
            .get_amount_out(BigUint::from(amount), token_in, token_out)
            .ok()
            .map(|quote| quote.amount)
    };
    let top = 29_820_195_981_163_480_216_147u128;
    let taken = [0, 1, 2, 3, 4, 5, 6].map(|k| takes(top + k, &ev, &weth).is_some());
    assert_eq!(taken, [true, false, false, false, true, true, false]);
    assert!(takes(11_314_770, &ev, &weth).is_none());
    assert!(takes(11_314_771, &ev, &weth).is_some());
    assert!(takes(1, &weth, &ev).is_none());
    assert!(takes(2, &weth, &ev).is_some());

    for (token_in, token_out) in [(&ev, &weth), (&weth, &ev)] {
        let rate = |amount: u128, out: &BigUint| {
            let (amount, out) = (amount.to_f64().unwrap(), out.to_f64().unwrap());
            calculate_trade_price(amount, out, token_in.decimals, token_out.decimals)
        };
        let clears = |amount: u128, limit: f64| {
            takes(amount, token_in, token_out).is_some_and(|out| rate(amount, &out) >= limit)
        };
        let spot = state
            .spot_price(token_in, token_out)
            .unwrap();
        let (max_in, max_out) = limits(&state, token_in, token_out);
        let max_in = max_in.to_u128().unwrap();
        let lowest = rate(max_in, &max_out);
        for share in [1e-12, 1e-9, 1e-6, 1e-3, 0.1, 0.5, 0.9, 1.0, 1.1] {
            let (limit, read) = trade_limit(spot - (spot - lowest) * share, token_in, token_out);
            let swap = query_trade_limit(&state, (token_in, token_out), &limit, 0.0, (None, None))
                .unwrap();
            let amount = swap.amount_in().to_u128().unwrap();
            if amount == 0 {
                assert_eq!(swap.amount_out(), &BigUint::ZERO);
                continue;
            }
            let out = takes(amount, token_in, token_out).expect("the pair takes the answer");
            assert_eq!(swap.amount_out(), &out);
            assert!(rate(amount, &out) >= read, "{share}: {amount}");
            assert!(amount == max_in || !clears(amount + 1, read), "{share}: {amount}");
        }
        let (above, _) = trade_limit(spot * 1.01, token_in, token_out);
        let above =
            query_trade_limit(&state, (token_in, token_out), &above, 0.0, (None, None)).unwrap();
        assert_eq!(swap_amounts(&above), (BigUint::ZERO, BigUint::ZERO));
    }
}

/// `TradeLimitPrice` answers from `min_amount_in` to the smaller of `max_amount_in` and the limits'
/// input, the same for every tolerance: under a maximum the limit clears at, that maximum; from a
/// minimum, an input the search finds from there, or a zero swap when it finds none or the
/// minimum is above the limits' input. A maximum past `uint128` bounds nothing and a minimum past
/// it leaves nothing. A negative or non-finite tolerance and a minimum above the maximum are
/// refused.
#[tokio::test]
async fn test_trade_limit_price_keeps_to_its_bounds() {
    let state = streamed(EV_WETH, 529164429).await;
    let [ev, weth] = tokens(&state);
    for (token_in, token_out) in [(&ev, &weth), (&weth, &ev)] {
        let quote = |amount: u128| {
            state
                .get_amount_out(BigUint::from(amount), token_in, token_out)
                .ok()
                .map(|quote| quote.amount)
        };
        let rate = |amount: u128, out: &BigUint| {
            let (amount, out) = (amount.to_f64().unwrap(), out.to_f64().unwrap());
            calculate_trade_price(amount, out, token_in.decimals, token_out.decimals)
        };
        let spot = state
            .spot_price(token_in, token_out)
            .unwrap();
        let (max_in, max_out) = limits(&state, token_in, token_out);
        let max_in = max_in.to_u128().unwrap();
        let (limit, read) =
            trade_limit(spot - (spot - rate(max_in, &max_out)) * 0.5, token_in, token_out);
        let clears = |amount: u128| quote(amount).is_some_and(|out| rate(amount, &out) >= read);
        let ask = |tolerance: f64, bounds: (Option<u128>, Option<u128>)| {
            let bounds = (bounds.0.map(BigUint::from), bounds.1.map(BigUint::from));
            query_trade_limit(&state, (token_in, token_out), &limit, tolerance, bounds)
        };
        // an input from `floor` to `top` the pair takes at the limit or better, the top or one
        // whose successor does not clear it
        let edge = |swap: PoolSwap, floor: u128, top: u128| {
            let amount = swap.amount_in().to_u128().unwrap();
            assert!((floor..=top).contains(&amount), "{amount} not in {floor}..={top}");
            assert_eq!(Some(swap.amount_out().clone()), quote(amount), "{amount}");
            assert!(clears(amount) && (amount == top || !clears(amount + 1)), "{amount}");
            amount
        };
        let zero = (BigUint::ZERO, BigUint::ZERO);

        let free = edge(ask(0.0, (None, None)).unwrap(), 1, max_in);
        assert!(free < max_in);
        for tolerance in [1e-9, 0.01, 0.5, 1e6] {
            assert_eq!(
                ask(tolerance, (None, None))
                    .unwrap()
                    .amount_in(),
                &BigUint::from(free)
            );
        }
        let max = free / 3 * 2 + 1;
        assert!(clears(max));
        assert_eq!(edge(ask(0.0, (None, Some(max))).unwrap(), 1, max), max);
        assert_eq!(edge(ask(0.0, (Some(max), Some(max))).unwrap(), max, max), max);
        edge(ask(0.0, (Some(free), None)).unwrap(), free, max_in);
        edge(ask(0.0, (Some(free / 2 + 1), Some(max_in))).unwrap(), free / 2 + 1, max_in);
        for bounds in [(Some(free + 1), None), (Some(max_in + 1), None), (None, Some(0))] {
            assert_eq!(swap_amounts(&ask(0.0, bounds).unwrap()), zero, "{bounds:?}");
        }

        let past = BigUint::from(u128::MAX) + 1u8;
        let pair = (token_in, token_out);
        let unbounded = query_trade_limit(&state, pair, &limit, 0.0, (None, Some(past.clone())));
        assert_eq!(unbounded.unwrap().amount_in(), &BigUint::from(free));
        let nothing = query_trade_limit(&state, pair, &limit, 0.0, (Some(past), None));
        assert_eq!(swap_amounts(&nothing.unwrap()), zero);

        for tolerance in [-1e-9, f64::NAN, f64::INFINITY] {
            assert!(refusal(ask(tolerance, (None, None))).starts_with("tolerance"));
        }
        let inverted = refusal(ask(0.0, (Some(max + 1), Some(max))));
        assert_eq!(inverted, format!("min_amount_in {} is above max_amount_in {max}", max + 1));
    }
}

/// A target price is refused as an input the pair cannot serve, whatever the pair: no input is the
/// one that moves its price there. `query_supply_to_price`, which asks `query_pool_swap` for a
/// target price, answers that no supply reaches it.
#[tokio::test]
async fn test_pool_target_price_is_refused() {
    let state = streamed(USDC_USDT, 26553131).await;
    let [usdc, usdt] = tokens(&state);
    let constraint = SwapConstraint::PoolTargetPrice {
        target: Price::new(BigUint::from(999u32), BigUint::from(1000u32)),
        tolerance: 1e-4,
        min_amount_in: None,
        max_amount_in: None,
    };
    let params = QueryPoolSwapParams::new(usdc.clone(), usdt.clone(), constraint);
    let refused = state.query_pool_swap(&params);
    assert!(matches!(refused, Err(SimulationError::InvalidInput(_, None))), "{refused:?}");
    let supply = state.query_supply_to_price(&usdc, &usdt, [999, 0, 0, 0], [1000, 0, 0, 0]);
    assert!(matches!(supply, Ok(None)), "{supply:?}");
}
