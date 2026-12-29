//! The USDT/USDC `DualYieldHook` pool on BSC, decoded from the attributes the indexer publishes
//! for it and checked against `CLQuoter.quoteExactInputSingle`
//! (`0xd0737C9762912dD34c3271197E362Aa736Df0926`) on chain: quotes at block 140992889, limits at
//! block 140993439. The bucket table, `[-16, 4)` at `L = 2.14e26`, is the same at both.
use std::{collections::HashMap, str::FromStr};

use alloy::primitives::U256;
use chrono::DateTime;
use num_bigint::{BigInt, BigUint};
use rstest::rstest;
use tycho_client::feed::{synchronizer::ComponentWithState, BlockHeader};
use tycho_common::{
    dto::ProtocolStateDelta,
    models::{
        protocol::{ProtocolComponent, ProtocolComponentState},
        token::Token,
        Chain, ChangeType,
    },
    simulation::{
        errors::SimulationError,
        protocol_sim::{Balances, Price, ProtocolSim, QueryPoolSwapParams, SwapConstraint},
    },
    Bytes,
};

use crate::{
    evm::protocol::{
        uniswap_v4::{
            hooks::{
                hook_handler_creator::initialize_hook_handlers,
                pancakeswap_dual_yield::hook_handler::DUAL_YIELD_HOOK_BSC,
            },
            state::UniswapV4State,
        },
        utils::uniswap::tick_math::get_sqrt_ratio_at_tick,
    },
    protocol::models::{DecoderContext, TryFromWithBlock},
};

const USDT: &str = "0x55d398326f99059fF775485246999027B3197955";
const USDC: &str = "0x8AC76a51cc950d9822D68b83fE1Ad97B32Cd580d";
const BUCKET_L: u128 = 214_000_000_000_000_000_000_000_000;
/// `getSlot0` at block 140992889; tick -11.
const QUOTE_BLOCK_SQRT_PRICE: u128 = 79_186_876_085_650_333_971_940_590_616;
/// `getSlot0` at block 140993439; tick -11.
const LIMIT_BLOCK_SQRT_PRICE: u128 = 79_186_782_353_677_883_828_557_958_017;

fn token(address: &str, symbol: &str) -> Token {
    Token::new(&Bytes::from_str(address).unwrap(), symbol, 18, 0, &[Some(10_000)], Chain::Bsc, 100)
}

fn usdt() -> Token {
    token(USDT, "USDT")
}

fn usdc() -> Token {
    token(USDC, "USDC")
}

/// A signed integer as the indexer writes it, minimal two's complement (`to_signed_bytes_be`).
fn signed(value: i128) -> Bytes {
    Bytes::from(BigInt::from(value).to_signed_bytes_be())
}

/// A pool as the indexer publishes it, at `sqrt_price` and `tick` with `liquidity` in range, a
/// bucket table of `(tickLower, tickUpper, L)` buckets and `hook` as its hook.
struct Table<'a> {
    sqrt_price: U256,
    tick: i32,
    liquidity: u128,
    buckets: &'a [(i32, i32, u128)],
    lp_fee: u32,
}

/// The USDT/USDC table, `[-16, 4)` at `L = 2.14e26`, at `sqrt_price` (tick -11).
fn usdt_usdc_table(sqrt_price: u128) -> Table<'static> {
    Table {
        sqrt_price: U256::from(sqrt_price),
        tick: -11,
        liquidity: BUCKET_L,
        buckets: &[(-16, 4, BUCKET_L)],
        lp_fee: 1,
    }
}

/// The pool as the indexer publishes it at `sqrt_price` (tick -11), with `hook` as its hook.
fn snapshot(sqrt_price: u128, hook: Bytes, paused: bool) -> ComponentWithState {
    table_snapshot(&usdt_usdc_table(sqrt_price), hook, paused)
}

fn table_snapshot(table: &Table, hook: Bytes, paused: bool) -> ComponentWithState {
    let static_attributes = HashMap::from([
        ("key_lp_fee".to_string(), Bytes::from(table.lp_fee.to_be_bytes()[1..].to_vec())),
        ("tick_spacing".to_string(), Bytes::from(vec![0x01])),
        ("hooks".to_string(), hook),
    ]);
    let mut attributes = HashMap::from([
        ("liquidity".to_string(), Bytes::from(table.liquidity.to_be_bytes().to_vec())),
        ("tick".to_string(), signed(table.tick.into())),
        ("sqrt_price_x96".to_string(), Bytes::from(table.sqrt_price.to_be_bytes_vec())),
        ("protocol_fees/zero2one".to_string(), Bytes::from(vec![0x00])),
        ("protocol_fees/one2zero".to_string(), Bytes::from(vec![0x00])),
    ]);
    let mut net: HashMap<i32, i128> = HashMap::new();
    for &(lower, upper, liquidity) in table.buckets {
        let liquidity = i128::try_from(liquidity).unwrap();
        *net.entry(lower).or_default() += liquidity;
        *net.entry(upper).or_default() -= liquidity;
    }
    for (tick, net) in net
        .into_iter()
        .filter(|(_, net)| *net != 0)
    {
        attributes.insert(format!("ticks/{tick}/net-liquidity"), signed(net));
    }
    if paused {
        attributes.insert("paused".to_string(), Bytes::from(vec![0x01]));
    }
    let id = "0xaa9f3a8807a34484c456ed157e5258ab6b9b4d371e77087172105a32e7f2bba8";
    ComponentWithState {
        state: ProtocolComponentState {
            component_id: id.to_string(),
            attributes,
            balances: HashMap::new(),
        },
        component: ProtocolComponent {
            id: id.to_string(),
            protocol_system: "pancakeswap_infinity_cl_dual_yield".to_string(),
            protocol_type_name: "pancakeswap_infinity_cl_pool".to_string(),
            chain: Chain::Bsc,
            tokens: vec![usdt().address, usdc().address],
            contract_addresses: Vec::new(),
            static_attributes,
            change: ChangeType::Creation,
            creation_tx: Bytes::from_str("0x0000").unwrap(),
            created_at: DateTime::from_timestamp(1_766_000_000, 0)
                .unwrap()
                .naive_utc(),
        },
        component_tvl: None,
        entrypoints: Vec::new(),
    }
}

async fn decode_snapshot(snapshot: ComponentWithState) -> UniswapV4State {
    initialize_hook_handlers().expect("hook handler registration should succeed");
    let tokens = HashMap::from([(usdt().address, usdt()), (usdc().address, usdc())]);
    UniswapV4State::try_from_with_header(
        snapshot,
        BlockHeader::default(),
        &HashMap::default(),
        &tokens,
        &DecoderContext::new().chain(Chain::Bsc),
    )
    .await
    .expect("the pool decodes on BSC")
}

async fn decode_at(sqrt_price: u128, paused: bool) -> UniswapV4State {
    decode_snapshot(snapshot(sqrt_price, Bytes::from(DUAL_YIELD_HOOK_BSC.to_vec()), paused)).await
}

fn units(whole: u64) -> BigUint {
    BigUint::from(whole) * BigUint::from(10u64).pow(18)
}

fn amount_out(
    state: &UniswapV4State,
    amount_in: BigUint,
    zero_for_one: bool,
) -> Result<BigUint, SimulationError> {
    let (token_in, token_out) = if zero_for_one { (usdt(), usdc()) } else { (usdc(), usdt()) };
    state
        .get_amount_out(amount_in, &token_in, &token_out)
        .map(|result| result.amount)
}

fn is_refused<T: std::fmt::Debug>(result: &Result<T, SimulationError>) -> bool {
    matches!(result, Err(SimulationError::InvalidInput(..)))
}

/// `CLQuoter` at block 140992889.
#[rstest]
#[case::usdt_in(1_000, true, "998952391048461074373")]
#[case::usdc_in(1_000, false, "1001037349987554256649")]
#[case::usdc_in_large(100_000, false, "100057422880806825869143")]
#[tokio::test]
async fn test_quote_matches_the_chain(
    #[case] whole: u64,
    #[case] zero_for_one: bool,
    #[case] expected: &str,
) {
    let state = decode_at(QUOTE_BLOCK_SQRT_PRICE, false).await;
    assert_eq!(
        amount_out(&state, units(whole), zero_for_one).unwrap(),
        BigUint::from_str(expected).unwrap()
    );
}

/// `CLQuoter` reverts with `PriceOutsideTable` at block 140992889.
#[rstest]
#[case::usdt_in(100_000, true)]
#[case::usdc_in(1_000_000, false)]
#[tokio::test]
async fn test_quote_past_the_table_is_refused(#[case] whole: u64, #[case] zero_for_one: bool) {
    let state = decode_at(QUOTE_BLOCK_SQRT_PRICE, false).await;
    assert!(is_refused(&amount_out(&state, units(whole), zero_for_one)));
}

/// At block 140993439 `CLQuoter` quotes each limit to these outputs and reverts one unit more.
#[rstest]
#[case::usdt_in(true, "59431298517648768963899", "59352699899787040394344")]
#[case::usdc_in(false, "154572580345732999851506", "154622273755040881369364")]
#[tokio::test]
async fn test_limits_are_the_chains_last_settling_input(
    #[case] zero_for_one: bool,
    #[case] max_in: &str,
    #[case] max_out: &str,
) {
    let state = decode_at(LIMIT_BLOCK_SQRT_PRICE, false).await;
    let (sell, buy) = if zero_for_one { (usdt(), usdc()) } else { (usdc(), usdt()) };
    let max_in = BigUint::from_str(max_in).unwrap();
    assert_eq!(
        state
            .get_limits(sell.address, buy.address)
            .unwrap(),
        (max_in.clone(), BigUint::from_str(max_out).unwrap())
    );
    assert!(is_refused(&amount_out(&state, max_in + 1u32, zero_for_one)));
}

/// A delta setting `paused` to `value`, or deleting it.
fn paused_delta(value: Option<u8>) -> ProtocolStateDelta {
    let (updated_attributes, deleted_attributes) = match value {
        Some(value) => {
            (HashMap::from([("paused".to_string(), Bytes::from(vec![value]))]), Default::default())
        }
        None => (HashMap::new(), ["paused".to_string()].into()),
    };
    ProtocolStateDelta { component_id: "0xaa".to_string(), updated_attributes, deleted_attributes }
}

#[tokio::test]
async fn test_paused_pool_has_no_limits_and_refuses_quotes() {
    let state = decode_at(QUOTE_BLOCK_SQRT_PRICE, true).await;
    assert_eq!(
        state
            .get_limits(usdt().address, usdc().address)
            .unwrap(),
        (BigUint::ZERO, BigUint::ZERO)
    );
    assert!(is_refused(&amount_out(&state, units(1_000), true)));
}

#[tokio::test]
async fn test_deleting_paused_reopens_the_pool() {
    let mut state = decode_at(QUOTE_BLOCK_SQRT_PRICE, true).await;
    state
        .delta_transition(paused_delta(None), &HashMap::new(), &Balances::default())
        .unwrap();
    assert_eq!(
        amount_out(&state, units(1_000), true).unwrap(),
        BigUint::from_str("998952391048461074373").unwrap()
    );
}

#[tokio::test]
async fn test_updating_paused_pauses_the_pool() {
    let mut state = decode_at(QUOTE_BLOCK_SQRT_PRICE, false).await;
    state
        .delta_transition(paused_delta(Some(0x01)), &HashMap::new(), &Balances::default())
        .unwrap();
    assert!(is_refused(&amount_out(&state, units(1_000), true)));
}

/// Moving the table's upper edge from tick 4 to tick 8 moves the limit with it: the new limit
/// settles and one unit more does not.
#[tokio::test]
async fn test_reconfigured_table_moves_the_edge() {
    let mut state = decode_at(QUOTE_BLOCK_SQRT_PRICE, false).await;
    let before = state
        .get_limits(usdc().address, usdt().address)
        .unwrap()
        .0;
    let liquidity = i128::try_from(BUCKET_L).unwrap();
    let delta = ProtocolStateDelta {
        component_id: "0xaa".to_string(),
        updated_attributes: HashMap::from([(
            "ticks/8/net-liquidity".to_string(),
            Bytes::from((-liquidity).to_be_bytes().to_vec()),
        )]),
        deleted_attributes: ["ticks/4/net-liquidity".to_string()].into(),
    };
    state
        .delta_transition(delta, &HashMap::new(), &Balances::default())
        .unwrap();
    let after = state
        .get_limits(usdc().address, usdt().address)
        .unwrap()
        .0;
    assert!(after > before);
    assert!(amount_out(&state, after.clone(), false).is_ok());
    assert!(is_refused(&amount_out(&state, after + 1u32, false)));
}

/// A quote costs the pool's own swap plus the hook's measured 258,000 and 3,900,000 gas.
#[tokio::test]
async fn test_quote_gas_adds_both_callbacks_to_the_pool_swap() {
    let hooked = decode_at(QUOTE_BLOCK_SQRT_PRICE, false).await;
    let hookless =
        decode_snapshot(snapshot(QUOTE_BLOCK_SQRT_PRICE, Bytes::from(vec![0u8; 20]), false)).await;
    let gas = |state: &UniswapV4State| {
        state
            .get_amount_out(units(1_000), &usdt(), &usdc())
            .unwrap()
            .gas
    };
    assert_eq!(gas(&hooked), gas(&hookless) + BigUint::from(258_000u32 + 3_900_000u32));
}

/// The input a target-price query selling USDC returns.
fn target_query(state: &UniswapV4State, target: Price) -> Result<BigUint, SimulationError> {
    state
        .query_pool_swap(&QueryPoolSwapParams::new(
            usdc(),
            usdt(),
            SwapConstraint::PoolTargetPrice {
                target,
                tolerance: 0f64,
                min_amount_in: None,
                max_amount_in: None,
            },
        ))
        .map(|swap| swap.amount_in().clone())
}

/// A target past the table's upper edge stops at the last input the hook settles (the limit
/// `CLQuoter` confirms at block 140993439), not one tick spacing past the edge as the pool's own
/// walk would.
#[tokio::test]
async fn test_target_query_past_the_edge_stops_at_the_limit() {
    let state = decode_at(LIMIT_BLOCK_SQRT_PRICE, false).await;
    let amount_in =
        target_query(&state, Price::new(BigUint::from(1u32), BigUint::from(2u32))).unwrap();
    assert_eq!(amount_in, BigUint::from_str("154572580345732999851506").unwrap());
}

fn target(numerator: u32, denominator: u32) -> SwapConstraint {
    SwapConstraint::PoolTargetPrice {
        target: Price::new(BigUint::from(numerator), BigUint::from(denominator)),
        tolerance: 0f64,
        min_amount_in: None,
        max_amount_in: None,
    }
}

fn price_of(state: &dyn ProtocolSim) -> U256 {
    state
        .as_any()
        .downcast_ref::<UniswapV4State>()
        .expect("a DualYield pool is a UniswapV4State")
        .price_and_tick()
        .0
}

/// Selling USDT to a target below the table: the pool's own walk crosses the lower edge into the
/// empty range below without using more input, so the query stops at the limit and leaves the
/// pool on the edge, where `afterSwap` accepts it.
#[tokio::test]
async fn test_target_query_below_the_table_leaves_the_pool_on_the_lower_edge() {
    let state = decode_at(LIMIT_BLOCK_SQRT_PRICE, false).await;
    let swap = state
        .query_pool_swap(&QueryPoolSwapParams::new(usdt(), usdc(), target(1, 2)))
        .unwrap();
    assert_eq!(swap.amount_in(), &BigUint::from_str("59431298517648768963899").unwrap());
    assert_eq!(price_of(swap.new_state()), get_sqrt_ratio_at_tick(-16).unwrap());
}

/// `query_supply_to_price` stops at the same limit as `query_pool_swap` and `get_limits`.
#[tokio::test]
async fn test_supply_query_past_the_edge_stops_at_the_limit() {
    let state = decode_at(LIMIT_BLOCK_SQRT_PRICE, false).await;
    let (amount_in, amount_out) = state
        .query_supply_to_price(
            &usdc(),
            &usdt(),
            U256::from(1u8).into_limbs(),
            U256::from(2u8).into_limbs(),
        )
        .unwrap()
        .expect("the table pays more than half a USDT per USDC up to its edge");
    assert_eq!(
        (U256::from_limbs(amount_in), U256::from_limbs(amount_out)),
        (
            U256::from_str("154572580345732999851506").unwrap(),
            U256::from_str("154622273755040881369364").unwrap()
        )
    );
}

/// On the lower edge, where selling the whole USDT limit leaves the pool, the active liquidity
/// is zero: USDT can go no further, while USDC is still quoted and target queries still answer.
#[tokio::test]
async fn test_pool_on_the_lower_edge_quotes_upwards_only() {
    let state = decode_at(LIMIT_BLOCK_SQRT_PRICE, false).await;
    let limit = state
        .get_limits(usdt().address, usdc().address)
        .unwrap()
        .0;
    let on_edge = state
        .get_amount_out(limit, &usdt(), &usdc())
        .unwrap()
        .new_state;
    assert_eq!(price_of(on_edge.as_ref()), get_sqrt_ratio_at_tick(-16).unwrap());

    assert_eq!(
        on_edge
            .get_limits(usdt().address, usdc().address)
            .unwrap(),
        (BigUint::ZERO, BigUint::ZERO)
    );
    let (usdc_limit, usdc_limit_out) = on_edge
        .get_limits(usdc().address, usdt().address)
        .unwrap();
    assert!(usdc_limit > BigUint::ZERO);
    let swap = on_edge
        .query_pool_swap(&QueryPoolSwapParams::new(usdc(), usdt(), target(1, 2)))
        .unwrap();
    assert_eq!((swap.amount_in(), swap.amount_out()), (&usdc_limit, &usdc_limit_out));
    assert!(on_edge
        .query_supply_to_price(
            &usdc(),
            &usdt(),
            U256::from(1u8).into_limbs(),
            U256::from(2u8).into_limbs()
        )
        .unwrap()
        .is_some());
}

/// Two buckets with a gap between them, the price in the gap: the active liquidity is zero, but
/// a swap crosses the gap into the next bucket, as v4's swap loop does. Each limit settles and one
/// unit more is refused, and a target query answers.
#[rstest]
#[case::usdt_in(true)]
#[case::usdc_in(false)]
#[tokio::test]
async fn test_price_in_a_gap_between_buckets_still_quotes(#[case] zero_for_one: bool) {
    let table = Table {
        sqrt_price: get_sqrt_ratio_at_tick(-8).unwrap(),
        tick: -8,
        liquidity: 0,
        buckets: &[(-16, -10, BUCKET_L), (-4, 4, BUCKET_L / 2)],
        lp_fee: 1,
    };
    let state =
        decode_snapshot(table_snapshot(&table, Bytes::from(DUAL_YIELD_HOOK_BSC.to_vec()), false))
            .await;
    let (sell, buy) = if zero_for_one { (usdt(), usdc()) } else { (usdc(), usdt()) };
    let (limit, limit_out) = state
        .get_limits(sell.address.clone(), buy.address.clone())
        .unwrap();
    assert!(limit > BigUint::ZERO);
    assert_eq!(amount_out(&state, limit.clone(), zero_for_one).unwrap(), limit_out);
    assert!(is_refused(&amount_out(&state, limit.clone() + 1u32, zero_for_one)));

    let swap = state
        .query_pool_swap(&QueryPoolSwapParams::new(sell, buy, target(1, 2)))
        .unwrap();
    assert_eq!(swap.amount_in(), &limit);
}

/// With no bucket the pool has nothing to swap, as `beforeSwap` reverts `NoBucketReached`.
#[tokio::test]
async fn test_empty_table_has_no_limits_and_refuses_quotes() {
    let table = Table {
        sqrt_price: U256::from(LIMIT_BLOCK_SQRT_PRICE),
        tick: -11,
        liquidity: 0,
        buckets: &[],
        lp_fee: 1,
    };
    let state =
        decode_snapshot(table_snapshot(&table, Bytes::from(DUAL_YIELD_HOOK_BSC.to_vec()), false))
            .await;
    for (sell, buy) in [(usdt(), usdc()), (usdc(), usdt())] {
        assert_eq!(
            state
                .get_limits(sell.address.clone(), buy.address.clone())
                .unwrap(),
            (BigUint::ZERO, BigUint::ZERO)
        );
        assert!(state
            .get_amount_out(units(1), &sell, &buy)
            .is_err());
    }
}

/// `CLPoolManager.swap` reverts `SwapAmountCannotBeZero`.
#[tokio::test]
async fn test_zero_amount_is_refused() {
    let state = decode_at(QUOTE_BLOCK_SQRT_PRICE, false).await;
    assert!(is_refused(&amount_out(&state, BigUint::ZERO, true)));
}

/// A 100% swap fee keeps every input and never moves the price, so the hook has no limit to give.
#[tokio::test]
async fn test_full_swap_fee_is_refused() {
    let mut table = usdt_usdc_table(LIMIT_BLOCK_SQRT_PRICE);
    table.lp_fee = 1_000_000;
    let state =
        decode_snapshot(table_snapshot(&table, Bytes::from(DUAL_YIELD_HOOK_BSC.to_vec()), false))
            .await;
    assert!(is_refused(&state.get_limits(usdt().address, usdc().address)));
}
