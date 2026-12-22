//! The band's quotes against the contract.
//!
//! The expected amounts are not this module's: the Ethereum ones are what the chain stored and
//! paid (the order of transaction `0x6a10b588…cdf3`, its partial fill in `0x80684180…9b3d` and
//! its withdrawal in `0xd62e749d…353c`), and the others come from a separate port of
//! `LimitOrders._take` and `math/levels.sol` that reproduces that fill.
use std::{
    collections::{BTreeMap, HashMap},
    str::FromStr,
};

use alloy::primitives::U256;
use num_bigint::BigUint;
use rstest::rstest;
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
        protocol_sim::{Balances, ProtocolSim},
    },
    Bytes,
};

use super::state::{
    EkuboV3LimitOrdersState, Level, BASE_GAS, EXHAUSTED_LEVEL_GAS, MAX_TAKE_AMOUNT,
    PROMOTED_COHORT_GAS,
};
use crate::protocol::{errors::InvalidSnapshotError, models::TryFromWithBlock};

const ETH: &str = "0x0000000000000000000000000000000000000000";
const USDC: &str = "0xa0b86991c6218b36c1d19d4a2e9eb0ce3606eb48";
const WBTC: &str = "0x2260fac5e5542a773aa44fbcfedf7c193bc2c599";

/// The band of the first Ethereum order: bitmap word 31969 of the ETH/USDC book.
const MIN_LEVEL: i32 = -204544;
const MAX_LEVEL: i32 = -204289;
/// The level of that order, an ask of 0.0015 ETH at about 1333.5 USDC.
const ORDER_LEVEL: i32 = -204355;
const ORDER_SIZE: u64 = 1_500_000_000_000_000;
/// What transaction `0x80684180…9b3d` paid, received and left of the order.
const FILL_USDC: u64 = 1_538_098;
const FILL_ETH: u64 = 1_153_465_089_675_384;
const ORDER_LEFT: u64 = 346_534_910_324_616;

fn token(address: &str, decimals: u32) -> Token {
    Token::new(&Bytes::from_str(address).unwrap(), "T", decimals, 0, &[], Chain::Ethereum, 100)
}

fn eth() -> Token {
    token(ETH, 18)
}

fn usdc() -> Token {
    token(USDC, 6)
}

fn big(value: &str) -> BigUint {
    BigUint::from_str(value).unwrap()
}

fn level(remaining: u64, queued: u64) -> Level {
    Level { remaining: U256::from(remaining), queued: U256::from(queued) }
}

fn band(asks: &[(i32, Level)], bids: &[(i32, Level)]) -> EkuboV3LimitOrdersState {
    EkuboV3LimitOrdersState {
        token0: eth().address,
        token1: usdc().address,
        min_level: MIN_LEVEL,
        max_level: MAX_LEVEL,
        asks: asks.iter().copied().collect(),
        bids: bids.iter().copied().collect(),
    }
}

/// Three ask levels, the second with a cohort queued behind its head.
fn asks() -> Vec<(i32, Level)> {
    vec![
        (ORDER_LEVEL, level(ORDER_SIZE, 0)),
        (-204354, level(2_000_000_000_000_000, 500_000_000_000_000)),
        (-204300, level(1_000_000_000_000_000, 0)),
    ]
}

/// Three bid levels of USDC, the second with a cohort queued behind its head, the last at the
/// band's lowest level.
fn bids() -> Vec<(i32, Level)> {
    vec![
        (-204400, level(3_000_000, 0)),
        (-204401, level(2_000_000, 1_000_000)),
        (MIN_LEVEL, level(7_000_000, 0)),
    ]
}

fn quote(
    state: &EkuboV3LimitOrdersState,
    amount_in: BigUint,
    token_in: &Token,
    token_out: &Token,
) -> (BigUint, BigUint, EkuboV3LimitOrdersState) {
    let result = state
        .get_amount_out(amount_in, token_in, token_out)
        .unwrap();
    let new_state = result
        .new_state
        .as_any()
        .downcast_ref::<EkuboV3LimitOrdersState>()
        .unwrap()
        .clone();
    (result.amount, result.gas, new_state)
}

fn limits(state: &EkuboV3LimitOrdersState, sell: &Token, buy: &Token) -> (BigUint, BigUint) {
    state
        .get_limits(sell.address.clone(), buy.address.clone())
        .unwrap()
}

fn level_name(side: &str, level: i32, field: &str) -> String {
    format!("{side}/{level}/{field}")
}

fn level_bytes(level: i32) -> Vec<u8> {
    level.to_be_bytes().to_vec()
}

fn word(value: u64) -> Bytes {
    Bytes::from(U256::from(value).to_be_bytes::<32>())
}

/// The band's snapshot with `attributes`, its tokens unsorted as a component may list them.
fn snapshot(attributes: &[(String, Bytes)]) -> ComponentWithState {
    ComponentWithState {
        state: ProtocolComponentState {
            component_id: "band".to_string(),
            attributes: attributes.iter().cloned().collect(),
            balances: HashMap::new(),
        },
        component: ProtocolComponent {
            id: "band".to_string(),
            tokens: vec![usdc().address, eth().address],
            static_attributes: HashMap::from([
                ("min_level".to_string(), Bytes::from(level_bytes(MIN_LEVEL))),
                ("max_level".to_string(), Bytes::from(level_bytes(MAX_LEVEL))),
            ]),
            ..Default::default()
        },
        component_tvl: None,
        entrypoints: Vec::new(),
    }
}

async fn decode(
    snapshot: ComponentWithState,
) -> Result<EkuboV3LimitOrdersState, InvalidSnapshotError> {
    EkuboV3LimitOrdersState::try_from_with_header(
        snapshot,
        BlockHeader::default(),
        &HashMap::new(),
        &HashMap::new(),
        &Default::default(),
    )
    .await
}

fn apply(
    state: &mut EkuboV3LimitOrdersState,
    updated: &[(String, Bytes)],
    deleted: &[String],
) -> Result<(), TransitionError> {
    let delta = ProtocolStateDelta {
        component_id: "band".to_string(),
        updated_attributes: updated.iter().cloned().collect(),
        deleted_attributes: deleted.iter().cloned().collect(),
    };
    state.delta_transition(delta, &HashMap::new(), &Balances::default())
}

fn assert_invalid_input<T: std::fmt::Debug>(result: Result<T, SimulationError>, message: &str) {
    match result {
        Err(SimulationError::InvalidInput(actual, None)) => assert_eq!(actual, message),
        other => panic!("expected InvalidInput({message}), got {other:?}"),
    }
}

/// The band as the chain held it at block 26674532, quoted for the take of block 26674533.
#[tokio::test]
async fn test_mainnet_partial_fill() {
    let remaining = level_name("asks", ORDER_LEVEL, "remaining");
    let state = decode(snapshot(&[(remaining, word(ORDER_SIZE))]))
        .await
        .unwrap();
    assert_eq!(state, band(&[(ORDER_LEVEL, level(ORDER_SIZE, 0))], &[]));
    assert_eq!(
        limits(&state, &usdc(), &eth()),
        (BigUint::from(2_000_188u64), BigUint::from(ORDER_SIZE))
    );

    let (amount_out, gas, after) = quote(&state, BigUint::from(FILL_USDC), &usdc(), &eth());

    assert_eq!(amount_out, BigUint::from(FILL_ETH));
    assert_eq!(gas, gas_of(0, 0));
    assert_eq!(after, band(&[(ORDER_LEVEL, level(ORDER_LEFT, 0))], &[]));
    assert_eq!(
        limits(&after, &usdc(), &eth()),
        (BigUint::from(462_090u64), BigUint::from(ORDER_LEFT))
    );
    // The quote leaves the state it was asked of as it was.
    assert_eq!(state, band(&[(ORDER_LEVEL, level(ORDER_SIZE, 0))], &[]));
}

/// The order's life as the package reports it: placed, partly filled, withdrawn.
#[tokio::test]
async fn test_deltas_follow_the_mainnet_order() {
    let remaining = level_name("asks", ORDER_LEVEL, "remaining");
    let mut state = decode(snapshot(&[])).await.unwrap();
    assert_eq!(state, band(&[], &[]));

    apply(&mut state, &[(remaining.clone(), word(ORDER_SIZE))], &[]).unwrap();
    assert_eq!(state, band(&[(ORDER_LEVEL, level(ORDER_SIZE, 0))], &[]));

    apply(&mut state, &[(remaining.clone(), word(ORDER_LEFT))], &[]).unwrap();
    assert_eq!(state, band(&[(ORDER_LEVEL, level(ORDER_LEFT, 0))], &[]));

    apply(&mut state, &[], &[remaining]).unwrap();
    assert_eq!(state, band(&[], &[]));
}

#[test]
fn test_delta_sets_and_clears_both_sides_and_queued_cohorts() {
    let mut state = band(&asks(), &bids());
    let ask_queued = level_name("asks", -204354, "queued");
    let bid_remaining = level_name("bids", -204401, "remaining");
    let bid_queued = level_name("bids", -204401, "queued");
    let new_bid = level_name("bids", MAX_LEVEL, "remaining");

    // The ask's queued cohort is promoted, the bid level is emptied and a bid appears at the
    // band's highest level.
    apply(
        &mut state,
        &[(new_bid, word(9)), (level_name("asks", -204354, "remaining"), word(400))],
        &[ask_queued, bid_remaining, bid_queued],
    )
    .unwrap();

    let expected = band(
        &[
            (ORDER_LEVEL, level(ORDER_SIZE, 0)),
            (-204354, level(400, 0)),
            (-204300, level(1_000_000_000_000_000, 0)),
        ],
        &[
            (-204400, level(3_000_000, 0)),
            (MIN_LEVEL, level(7_000_000, 0)),
            (MAX_LEVEL, level(9, 0)),
        ],
    );
    assert_eq!(state, expected);
}

#[test]
fn test_bad_deletion_leaves_the_band_unchanged() {
    let before = band(&asks(), &bids());
    let mut state = before.clone();
    let updated = [(level_name("asks", ORDER_LEVEL, "remaining"), word(10))];
    let deleted = [level_name("bids", MAX_LEVEL + 1, "queued")];

    assert!(apply(&mut state, &updated, &deleted).is_err());
    assert_eq!(state, before);
}

#[test]
fn test_delta_ignores_attributes_of_no_level() {
    let mut state = band(&asks(), &bids());
    let unread =
        ["balance_owner", "asks", "asks/-204355", "asks/-204355/total", "offers/1/remaining"]
            .map(|name| (name.to_string(), word(1)));
    apply(&mut state, &unread, &["bids/x/remaining".to_string()]).unwrap();
    assert_eq!(state, band(&asks(), &bids()));
}

#[rstest]
#[case::below_the_band(level_name("asks", MIN_LEVEL - 1, "remaining"), word(1))]
#[case::above_the_band(level_name("bids", MAX_LEVEL + 1, "queued"), word(1))]
#[case::more_than_a_word(level_name("asks", ORDER_LEVEL, "remaining"), Bytes::from(vec![1u8; 33]))]
#[case::more_than_a_uint112(
    level_name("asks", ORDER_LEVEL, "queued"),
    Bytes::from((U256::from(1u8) << 112_usize).to_be_bytes::<32>())
)]
fn test_delta_rejects_a_size_the_contract_cannot_hold(#[case] name: String, #[case] value: Bytes) {
    let mut state = band(&asks(), &bids());
    let result = apply(&mut state, &[(name.clone(), value)], &[]);
    assert!(
        matches!(&result, Err(TransitionError::DecodeError(message)) if message.contains(&name)),
        "{result:?}"
    );
}

#[tokio::test]
async fn test_decode_reads_every_size_of_both_sides() {
    let attributes = [
        (level_name("asks", ORDER_LEVEL, "remaining"), word(ORDER_SIZE)),
        (level_name("asks", -204354, "remaining"), word(2_000_000_000_000_000)),
        (level_name("asks", -204354, "queued"), word(500_000_000_000_000)),
        (level_name("asks", -204300, "remaining"), word(1_000_000_000_000_000)),
        (level_name("bids", -204400, "remaining"), word(3_000_000)),
        (level_name("bids", -204401, "remaining"), word(2_000_000)),
        (level_name("bids", -204401, "queued"), word(1_000_000)),
        // A size shorter than a word is still a big-endian integer.
        (level_name("bids", MIN_LEVEL, "remaining"), Bytes::from(7_000_000u32.to_be_bytes())),
    ];
    let state = decode(snapshot(&attributes))
        .await
        .unwrap();
    assert_eq!(state, band(&asks(), &bids()));
}

/// A band's window, `None` for a level the component does not carry.
#[rstest]
#[case::no_min_level(None, Some(level_bytes(MAX_LEVEL)), "Missing attributes min_level")]
#[case::no_max_level(Some(level_bytes(MIN_LEVEL)), None, "Missing attributes max_level")]
#[case::adjacent_words(
    Some(level_bytes(-1)),
    Some(level_bytes(0)),
    "levels -1 to 0 span more than one bitmap word"
)]
#[case::short_level(
    Some(vec![0xff, 0xfc, 0xe1]),
    Some(level_bytes(MAX_LEVEL)),
    "min_level is 3 bytes, not an int32"
)]
#[case::reversed_window(
    Some(level_bytes(MAX_LEVEL)),
    Some(level_bytes(MIN_LEVEL)),
    "the levels -204289 to -204544 are not a window within -887228 to 887228"
)]
#[case::below_the_contract_range(
    Some(level_bytes(-887229)),
    Some(level_bytes(MAX_LEVEL)),
    "the levels -887229 to -204289 are not a window within -887228 to 887228"
)]
#[case::above_the_contract_range(
    Some(level_bytes(MIN_LEVEL)),
    Some(level_bytes(887229)),
    "the levels -204544 to 887229 are not a window within -887228 to 887228"
)]
#[tokio::test]
async fn test_decode_rejects_a_band_without_a_valid_window(
    #[case] min_level: Option<Vec<u8>>,
    #[case] max_level: Option<Vec<u8>>,
    #[case] message: &str,
) {
    let mut snapshot = snapshot(&[]);
    snapshot.component.static_attributes = [("min_level", min_level), ("max_level", max_level)]
        .into_iter()
        .filter_map(|(name, value)| Some((name.to_string(), Bytes::from(value?))))
        .collect();
    let error = decode(snapshot).await.unwrap_err();
    assert!(error.to_string().contains(message), "{error}");
}

#[rstest]
#[case::one_token(vec![USDC], "a limit order band has two tokens, got 1")]
#[case::short_address(vec![USDC, "0x01"], "expected two 20-byte token addresses")]
#[case::three_tokens(vec![USDC, ETH, WBTC], "a limit order band has two tokens, got 3")]
#[case::the_same_token_twice(
    vec![USDC, USDC],
    "a limit order band has two tokens, got 0xa0b86991c6218b36c1d19d4a2e9eb0ce3606eb48 twice"
)]
#[tokio::test]
async fn test_decode_rejects_a_band_without_two_tokens(
    #[case] tokens: Vec<&str>,
    #[case] message: &str,
) {
    let mut snapshot = snapshot(&[]);
    snapshot.component.tokens = tokens
        .into_iter()
        .map(|address| Bytes::from_str(address).unwrap())
        .collect();
    let error = decode(snapshot).await.unwrap_err();
    assert!(error.to_string().contains(message), "{error}");
}

#[tokio::test]
async fn test_decode_rejects_a_level_outside_the_band() {
    let outside = level_name("asks", MAX_LEVEL + 1, "remaining");
    let error = decode(snapshot(&[(outside, word(1))]))
        .await
        .unwrap_err();
    assert!(
        error
            .to_string()
            .contains("asks/-204288/remaining is outside the band's levels -204544 to -204289"),
        "{error}"
    );
}

/// What a take that exhausts `exhausted` levels and promotes `promoted` queued cohorts is charged.
fn gas_of(exhausted: usize, promoted: u64) -> BigUint {
    BigUint::from(
        BASE_GAS + EXHAUSTED_LEVEL_GAS * exhausted as u64 + PROMOTED_COHORT_GAS * promoted,
    )
}

/// Takes of the asks, buying ETH with USDC: the amount received, the levels exhausted, the
/// queued cohorts promoted and what is left of the level the take ended in.
/// `EkuboV3LimitOrdersExecutorTest.testTakesOfTheAsks` in tycho-execution runs the same takes on
/// the same book on a fork.
#[rstest]
#[case::one_unit(1, "749929516", 0, 0, Some((ORDER_LEVEL, level(1_499_999_250_070_484, 0))))]
#[case::the_mainnet_fill(FILL_USDC, "1153465089675384", 0, 0, Some((ORDER_LEVEL, level(ORDER_LEFT, 0))))]
#[case::the_first_level(2_000_188, "1500000000000000", 1, 0, None)]
#[case::one_unit_into_the_second_level(
    2_000_189,
    "1500000749854527",
    1,
    0,
    Some((-204354, level(1_999_999_250_145_473, 500_000_000_000_000)))
)]
#[case::part_of_the_second_level(
    3_000_000,
    "2249713554817968",
    1,
    0,
    Some((-204354, level(1_250_286_445_182_032, 500_000_000_000_000)))
)]
#[case::into_the_queued_cohort(
    5_334_000,
    "3999874021930922",
    1,
    1,
    Some((-204354, level(125_978_069_078, 0)))
)]
#[case::into_the_last_level(
    6_000_000,
    "4496587565079161",
    2,
    1,
    Some((-204300, level(503_412_434_920_839, 0)))
)]
#[case::every_level(6_674_982, "5000000000000000", 3, 1, None)]
fn test_take_of_the_asks(
    #[case] amount_in: u64,
    #[case] amount_out: &str,
    #[case] exhausted: usize,
    #[case] promoted: u64,
    #[case] ended_in: Option<(i32, Level)>,
) {
    let state = band(&asks(), &bids());

    let (out, gas, after) = quote(&state, BigUint::from(amount_in), &usdc(), &eth());

    assert_eq!(out, big(amount_out));
    assert_eq!(gas, gas_of(exhausted, promoted));
    let left: Vec<(i32, Level)> = ended_in
        .into_iter()
        .chain(
            asks()
                .into_iter()
                .skip(exhausted + usize::from(ended_in.is_some())),
        )
        .collect();
    // A take of one side leaves the other alone.
    assert_eq!(after, band(&left, &bids()));
}

/// Takes of the bids, buying USDC with ETH, from the highest level down.
/// `EkuboV3LimitOrdersExecutorTest.testTakesOfTheBids` in tycho-execution runs the same takes on
/// the same book on a fork.
#[rstest]
#[case::part_of_the_first_level("1000000000000000", 1_327_471, 0, 0, Some((-204400, level(1_672_529, 0))))]
#[case::most_of_the_first_level("2250000000000000", 2_986_811, 0, 0, Some((-204400, level(13_189, 0))))]
#[case::part_of_the_second_level(
    "3000000000000000",
    3_982_316,
    1,
    0,
    Some((-204401, level(1_017_684, 1_000_000)))
)]
#[case::into_the_queued_cohort("4500000000000000", 5_973_324, 1, 1, Some((-204401, level(26_676, 0))))]
#[case::into_the_last_level("9000000000000000", 11_861_921, 2, 1, Some((MIN_LEVEL, level(1_138_079, 0))))]
#[case::every_level("9869763346062909", 13_000_000, 3, 1, None)]
fn test_take_of_the_bids(
    #[case] amount_in: &str,
    #[case] amount_out: u64,
    #[case] exhausted: usize,
    #[case] promoted: u64,
    #[case] ended_in: Option<(i32, Level)>,
) {
    let state = band(&asks(), &bids());

    let (out, gas, after) = quote(&state, big(amount_in), &eth(), &usdc());

    assert_eq!(out, BigUint::from(amount_out));
    assert_eq!(gas, gas_of(exhausted, promoted));
    let left: Vec<(i32, Level)> = ended_in
        .into_iter()
        .chain(
            bids()
                .into_iter()
                .skip(exhausted + usize::from(ended_in.is_some())),
        )
        .collect();
    assert_eq!(after, band(&asks(), &left));
}

/// The book keeps inputs below the cost of one unit. Refuse a zero-output leg even when a
/// different leg of a split could meet the route minimum.
#[rstest]
#[case::one_wei(1)]
#[case::below_one_unit(753_311_802)]
fn test_an_input_below_the_cost_of_one_unit_is_refused(#[case] amount_in: u64) {
    let state = band(&asks(), &bids());
    assert_invalid_input(
        state.get_amount_out(BigUint::from(amount_in), &eth(), &usdc()),
        &format!("amount in {amount_in} is below the cost of one output unit (753311803)"),
    );
    let (out, _, _) = quote(&state, BigUint::from(753_311_803u64), &eth(), &usdc());
    assert_eq!(out, BigUint::from(1u8));
}

/// The limit is the largest input the contract uses up: the cost of every level, and what the
/// book keeps below the price of one more unit at the last one (nothing at the asks' prices,
/// 764237966 wei at the lowest bid's). One unit more is left unspent on chain, where the swap
/// reverts.
#[rstest]
#[case::asks(usdc(), eth(), "6674982", "5000000000000000")]
#[case::bids(eth(), usdc(), "9869763346062909", "13000000")]
fn test_limits_are_the_most_a_take_uses_up(
    #[case] sell: Token,
    #[case] buy: Token,
    #[case] max_in: &str,
    #[case] max_out: &str,
) {
    let state = band(&asks(), &bids());

    assert_eq!(limits(&state, &sell, &buy), (big(max_in), big(max_out)));

    let (out, _, after) = quote(&state, big(max_in), &sell, &buy);
    assert_eq!(out, big(max_out));
    assert_eq!(limits(&after, &sell, &buy), (BigUint::ZERO, BigUint::ZERO));
    assert_invalid_input(
        state.get_amount_out(big(max_in) + 1u8, &sell, &buy),
        &format!("amount in {} exceeds the limit of {max_in}", big(max_in) + 1u8),
    );
}

/// A take names its amount as an `int128`. At a price of about 2^20 two full levels cost more
/// than that, so the limit is the largest amount a take can name and what it buys.
#[test]
fn test_limits_stop_at_the_largest_amount_a_take_can_name() {
    let lowest = (33309 << 8) - 0x800000;
    let full = U256::from(u128::MAX >> 16);
    let state = EkuboV3LimitOrdersState {
        token0: eth().address,
        token1: usdc().address,
        min_level: lowest,
        max_level: lowest + 255,
        asks: BTreeMap::from([
            (lowest, Level { remaining: full, queued: full }),
            (lowest + 255, Level { remaining: full, queued: U256::ZERO }),
        ]),
        bids: BTreeMap::new(),
    };
    let cap = BigUint::from(i128::MAX as u128);
    assert_eq!(cap, big(&MAX_TAKE_AMOUNT.to_string()));

    assert_eq!(
        limits(&state, &usdc(), &eth()),
        (cap.clone(), big("164440049999204744504902219307737"))
    );

    let (out, _, after) = quote(&state, cap.clone(), &usdc(), &eth());
    assert_eq!(out, big("164440049999204744504902219307737"));
    let left = Level {
        remaining: U256::from_str("5027856808535622884025594109912358").unwrap(),
        queued: full,
    };
    assert_eq!(after.asks.get(&lowest), Some(&left));
    assert_invalid_input(
        state.get_amount_out(&cap + 1u8, &usdc(), &eth()),
        &format!("amount in {} exceeds the limit of {cap}", &cap + 1u8),
    );
}

/// At price level 880298 even one raw output unit costs more than int128::MAX. One
/// level better still trades. The bid side uses the price of the negated level.
#[rstest]
#[case::ask(880_298, usdc(), eth(), "asks")]
#[case::bid(-880_298, eth(), usdc(), "bids")]
fn test_one_unit_must_be_payable_with_a_signed_input(
    #[case] index: i32,
    #[case] sell: Token,
    #[case] buy: Token,
    #[case] side: &str,
) {
    let mut state = band(&[], &[]);
    state.min_level = index & !255;
    state.max_level = state.min_level + 255;
    let direction = state
        .side(&sell.address, &buy.address)
        .unwrap();
    state
        .levels_mut(direction)
        .insert(index, level(1, 0));
    let cap = BigUint::from(i128::MAX as u128);
    let message = format!("the band has no fillable {side}");
    assert_eq!(limits(&state, &sell, &buy), (BigUint::ZERO, BigUint::ZERO));
    assert_invalid_input(state.get_amount_out(cap.clone(), &sell, &buy), &message);
    assert_invalid_input(state.spot_price(&buy, &sell), &message);

    state
        .levels_mut(direction)
        .insert(index - index.signum(), level(1, 0));
    assert_eq!(limits(&state, &sell, &buy), (cap.clone(), BigUint::from(1u8)));
    assert_eq!(quote(&state, cap, &sell, &buy).0, BigUint::from(1u8));
    assert!(state.spot_price(&buy, &sell).is_ok());
}

/// A level whose head cohort has nothing left is not in the book's bitmap, and a take skips it.
#[test]
fn test_a_level_with_no_head_cohort_is_not_taken() {
    let dead = (-204356, level(0, 1_000_000_000_000_000));
    let state = band(&[dead, (ORDER_LEVEL, level(ORDER_SIZE, 0))], &[]);

    assert_eq!(
        limits(&state, &usdc(), &eth()),
        (BigUint::from(2_000_188u64), BigUint::from(ORDER_SIZE))
    );
    let (out, _, after) = quote(&state, BigUint::from(FILL_USDC), &usdc(), &eth());
    assert_eq!(out, BigUint::from(FILL_ETH));
    assert_eq!(after, band(&[dead, (ORDER_LEVEL, level(ORDER_LEFT, 0))], &[]));
}

/// A side with no level gives one answer through every method: no limit, no quote, no price.
#[rstest]
#[case::no_asks(band(&[], &bids()), usdc(), eth(), "the band has no fillable asks")]
#[case::no_bids(band(&asks(), &[]), eth(), usdc(), "the band has no fillable bids")]
fn test_an_empty_side_is_refused(
    #[case] state: EkuboV3LimitOrdersState,
    #[case] sell: Token,
    #[case] buy: Token,
    #[case] message: &str,
) {
    assert_eq!(limits(&state, &sell, &buy), (BigUint::ZERO, BigUint::ZERO));
    assert_invalid_input(state.get_amount_out(BigUint::from(1u8), &sell, &buy), message);
    // The emptiness of the side is reported before the size of the input.
    assert_invalid_input(state.get_amount_out(BigUint::ZERO, &sell, &buy), message);
    assert_invalid_input(state.spot_price(&buy, &sell), message);
    // The other side still trades.
    assert!(state
        .get_amount_out(limits(&state, &buy, &sell).0, &buy, &sell)
        .is_ok());
    assert!(state.spot_price(&sell, &buy).is_ok());
}

#[rstest]
#[case::asks(usdc(), eth())]
#[case::bids(eth(), usdc())]
fn test_a_zero_input_is_refused(#[case] sell: Token, #[case] buy: Token) {
    let state = band(&asks(), &bids());
    assert_invalid_input(state.get_amount_out(BigUint::ZERO, &sell, &buy), "amount in is zero");
}

#[rstest]
#[case::a_token_outside_the_book(token(WBTC, 8), eth())]
#[case::a_token_outside_the_book_bought(usdc(), token(WBTC, 8))]
#[case::the_same_token(usdc(), usdc())]
fn test_a_pair_that_is_not_the_books_is_refused(#[case] sell: Token, #[case] buy: Token) {
    let state = band(&asks(), &bids());
    let message = format!("invalid token pair: {}, {}", sell.address, buy.address);

    assert_invalid_input(state.get_amount_out(BigUint::from(1u8), &sell, &buy), &message);
    assert_invalid_input(state.get_limits(sell.address.clone(), buy.address.clone()), &message);
    assert_invalid_input(state.spot_price(&buy, &sell), &message);
}

/// The price of the best level of the side that sells the base token, in whole tokens: the
/// lowest ask sells ETH at 1.000001^-20435500 USDC units a wei, the highest bid sells USDC at
/// 1.000001^20440000 wei a unit.
#[test]
fn test_spot_price_is_the_best_levels() {
    let state = band(&asks(), &bids());

    let ask = state
        .spot_price(&eth(), &usdc())
        .unwrap();
    let bid = state
        .spot_price(&usdc(), &eth())
        .unwrap();

    assert!((ask - 1333.458648872).abs() < 1e-8, "{ask}");
    assert!((bid - 0.000753311802202417).abs() < 1e-17, "{bid}");
    // The bids are below the asks, so buying a token and selling it back loses.
    assert!(ask * bid > 1.0);
    assert_eq!(state.fee(), 0.0);

    // Once the best ask is taken the next level is the price.
    let (_, _, after) = quote(&state, BigUint::from(2_000_188u64), &usdc(), &eth());
    let next = after
        .spot_price(&eth(), &usdc())
        .unwrap();
    assert!((next / ask - 1.00010000495).abs() < 1e-11, "{next}");
}

/// `testGasOfTakes` in `tycho-execution/contracts/test/protocols/EkuboV3LimitOrders.t.sol` checks
/// the gas in its `test/assets/ekubo_v3_limit_orders_gas.json` against the chain, so the
/// constants must equal that file.
#[test]
fn test_gas_constants_match_the_gas_file() {
    #[derive(serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct GasFile {
        base_gas: u64,
        exhausted_level_gas: u64,
        promoted_cohort_gas: u64,
    }
    let file: GasFile = serde_json::from_str(include_str!(
        "../../../../../tycho-execution/contracts/test/assets/ekubo_v3_limit_orders_gas.json"
    ))
    .unwrap();
    assert_eq!(file.base_gas, BASE_GAS, "base_gas in ekubo_v3_limit_orders_gas.json");
    assert_eq!(
        file.exhausted_level_gas, EXHAUSTED_LEVEL_GAS,
        "exhausted_level_gas in ekubo_v3_limit_orders_gas.json"
    );
    assert_eq!(
        file.promoted_cohort_gas, PROMOTED_COHORT_GAS,
        "promoted_cohort_gas in ekubo_v3_limit_orders_gas.json"
    );
}

#[test]
fn test_state_survives_a_serde_round_trip() {
    let state = band(&asks(), &bids());
    let json = serde_json::to_string(&state).unwrap();
    assert_eq!(serde_json::from_str::<EkuboV3LimitOrdersState>(&json).unwrap(), state);
}
