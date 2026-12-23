use std::{collections::HashMap, str::FromStr};

use alloy::primitives::U256;
use num_bigint::BigUint;
use tycho_client::feed::synchronizer::ComponentWithState;
use tycho_common::{
    dto::ProtocolStateDelta,
    models::{token::Token, Chain},
    simulation::{
        errors::{SimulationError, TransitionError},
        protocol_sim::{
            Balances, BlockContext, PoolSwap, Price, ProtocolSim, QueryPoolSwapParams,
            SwapConstraint,
        },
    },
    Bytes,
};

use super::{
    fixtures::{decode_at, healthy_pair, link_queue, listed_asset, snapshot_of, NOW},
    state::{Asset, DollarStoreState, FeedRound, Queue, Spoke, SETTLE_GAS, SWAP_GAS},
};
use crate::protocol::errors::InvalidSnapshotError;

// Sorted: USDC < USDS < USDG.
const USDC: &str = "0xa0b86991c6218b36c1d19d4a2e9eb0ce3606eb48";
const USDS: &str = "0xdc035d45d973e3ec169d2276ddab16f1e407384f";
const USDG: &str = "0xe343167631d89b6ffc58b88d6b7fb0228795491d";
const UNIT6: u64 = 1_000_000;

fn token(address: &str, decimals: u32) -> Token {
    Token::new(
        &Bytes::from_str(address).unwrap(),
        "T",
        decimals,
        0,
        &[Some(50_000)],
        Chain::Ethereum,
        100,
    )
}

fn usdc() -> Token {
    token(USDC, 6)
}

fn usds() -> Token {
    token(USDS, 18)
}

fn usdg() -> Token {
    token(USDG, 6)
}

fn asset(address: &str, pool_id: u16, scaling: u64, reserve: u64) -> Asset {
    listed_asset(
        Bytes::from_str(address).unwrap(),
        pool_id,
        U256::from(scaling),
        U256::from(reserve),
    )
}

/// USDC (hub, 6 decimals) / USDS (hub, 18 decimals), with `usdc` and `usds` reserve units.
fn hub_pair(usdc_reserve: u64, usds_reserve: u64) -> DollarStoreState {
    healthy_pair(
        [asset(USDC, 0, 1, usdc_reserve), asset(USDS, 0, 1_000_000_000_000, usds_reserve)],
        None,
    )
}

/// USDC (hub) / USDG (spoke pool 1): token 0 is USDC, token 1 is USDG.
fn spoke_pair(usdc_reserve: u64, usdg_reserve: u64, dlrs: u64, min_dlrs: u64) -> DollarStoreState {
    healthy_pair(
        [asset(USDC, 0, 1, usdc_reserve), asset(USDG, 1, 1, usdg_reserve)],
        Some(Spoke {
            paused: false,
            status: 0,
            dlrs_reserve: U256::from(dlrs),
            min_dlrs_reserve: U256::from(min_dlrs),
        }),
    )
}

/// Puts positions `ids` with `amounts` into queue `q`, in order.
fn enqueue(state: &mut DollarStoreState, q: usize, ids: &[u64], amounts: &[u64]) {
    let queued: Vec<(u64, u64)> = ids
        .iter()
        .copied()
        .zip(amounts.iter().copied())
        .collect();
    assert_eq!(ids.len(), amounts.len(), "one amount per id");
    state.queues[q] = link_queue(&mut state.positions, &queued);
}

fn out(
    state: &DollarStoreState,
    amount: u128,
    sell: &Token,
    buy: &Token,
) -> Result<BigUint, String> {
    state
        .get_amount_out(BigUint::from(amount), sell, buy)
        .map(|r| r.amount)
        .map_err(|e| e.to_string())
}

fn limits(state: &DollarStoreState, sell: &Token, buy: &Token) -> (BigUint, BigUint) {
    state
        .get_limits(sell.address.clone(), buy.address.clone())
        .unwrap()
}

fn new_state(
    state: &DollarStoreState,
    amount: u128,
    sell: &Token,
    buy: &Token,
) -> DollarStoreState {
    state
        .get_amount_out(BigUint::from(amount), sell, buy)
        .unwrap()
        .new_state
        .as_any()
        .downcast_ref::<DollarStoreState>()
        .unwrap()
        .clone()
}

#[test]
fn test_swaps_one_unit_for_one_across_decimals() {
    let state = hub_pair(1_000 * UNIT6, 1_000 * UNIT6);
    assert_eq!(
        out(&state, 5 * 10u128.pow(18), &usds(), &usdc()).unwrap(),
        BigUint::from(5 * UNIT6)
    );
    assert_eq!(
        out(&state, 5 * UNIT6 as u128, &usdc(), &usds()).unwrap(),
        BigUint::from(5u128 * 10u128.pow(18))
    );
    assert_eq!(
        state
            .spot_price(&usdc(), &usds())
            .unwrap(),
        1.0
    );
    assert_eq!(state.fee(), 0.0);
}

#[test]
fn test_sub_unit_input_pays_only_the_whole_units() {
    let state = hub_pair(1_000 * UNIT6, 0);
    // One unit of USDS is 10^12 wei: 1.5 units pays out one unit (10^-6) of USDC.
    assert_eq!(out(&state, 15 * 10u128.pow(11), &usds(), &usdc()).unwrap(), BigUint::from(1u8));
}

#[test]
fn test_input_below_one_unit_is_refused() {
    let state = hub_pair(1_000 * UNIT6, 0);
    assert!(matches!(
        state.get_amount_out(BigUint::from(10u128.pow(12) - 1), &usds(), &usdc()),
        Err(SimulationError::InvalidInput(..))
    ));
}

#[test]
fn test_the_limit_is_exactly_the_reserve() {
    let state = hub_pair(100 * UNIT6, 0);
    let (max_in, max_out) = limits(&state, &usds(), &usdc());
    assert_eq!(max_out, BigUint::from(100 * UNIT6));
    // Plus the sub-unit dust the store leaves with the caller.
    assert_eq!(max_in, BigUint::from(100u128 * 10u128.pow(18) + 10u128.pow(12) - 1));
    assert!(out(&state, 100u128 * 10u128.pow(18), &usds(), &usdc()).is_ok());
    assert!(out(&state, 100u128 * 10u128.pow(18) + 10u128.pow(12), &usds(), &usdc()).is_err());
    // Nothing to pay out the other way.
    assert_eq!(limits(&state, &usdc(), &usds()), (BigUint::ZERO, BigUint::ZERO));
}

#[test]
fn test_swap_moves_reserves_in_the_new_state() {
    let state = hub_pair(100 * UNIT6, 0);
    let next = new_state(&state, 40u128 * 10u128.pow(18), &usds(), &usdc());
    assert_eq!(next.tokens[0].reserve, U256::from(60 * UNIT6));
    assert_eq!(next.tokens[1].reserve, U256::from(40 * UNIT6));
}

/// USDS's feed round in `hub_pair`.
fn usds_round(s: &mut DollarStoreState) -> &mut FeedRound {
    s.tokens[1].feed.as_mut().unwrap()
}

/// Each refusal of USDS -> USDC. `both` is whether it also stops USDC -> USDS.
#[rstest::rstest]
#[case::store_paused(|s: &mut DollarStoreState| s.store_paused = true, true)]
#[case::not_reviewed(|s: &mut DollarStoreState| s.impl_reviewed = false, true)]
#[case::delisted(|s: &mut DollarStoreState| s.tokens[1].listed = false, true)]
#[case::deposit_paused(|s: &mut DollarStoreState| s.tokens[1].deposit_paused = true, false)]
#[case::hub_paused(|s: &mut DollarStoreState| s.hub_paused = true, true)]
#[case::no_feed(|s: &mut DollarStoreState| s.tokens[1].feed = None, false)]
#[case::stale(|s: &mut DollarStoreState| usds_round(s).updated_at = U256::from(NOW - 90_001), false)]
#[case::future(|s: &mut DollarStoreState| usds_round(s).updated_at = U256::from(NOW + 1), false)]
#[case::off_peg(|s: &mut DollarStoreState| usds_round(s).answer = U256::from(99_400_000u64), false)]
// At a 100% tolerance the band starts at 0, so only the sign check refuses a zero answer. A
// negative answer cannot be isolated: with the sign bit set it is past any band.
#[case::zero_answer(
    |s: &mut DollarStoreState| {
        s.peg_tolerance = U256::from(10_000u32);
        usds_round(s).answer = U256::ZERO;
    },
    false
)]
// Answered after the round, so only the uint80 check refuses it. Its `round_id` half cannot be
// isolated, as in `PegLib.canInflow`: a round id past uint80 is either answered before the round
// (the stale check) or answered past uint80 too (this case).
#[case::answered_in_round_past_uint80(
    |s: &mut DollarStoreState| usds_round(s).answered_in_round = U256::from(1u8) << 80,
    false
)]
#[case::answered_before_the_round(|s: &mut DollarStoreState| usds_round(s).answered_in_round = U256::from(6u8), false)]
#[case::more_than_18_decimals(|s: &mut DollarStoreState| usds_round(s).decimals = U256::from(19u8), false)]
#[case::peg_tolerance_overflows(|s: &mut DollarStoreState| s.peg_tolerance = U256::MAX, true)]
#[case::peg_tolerance_past_100_percent(|s: &mut DollarStoreState| s.peg_tolerance = U256::from(10_001u32), true)]
fn test_each_refusal_stops_the_direction(
    #[case] refuse: fn(&mut DollarStoreState),
    #[case] both: bool,
) {
    let mut state = hub_pair(100 * UNIT6, 100 * UNIT6);
    refuse(&mut state);
    assert_eq!(limits(&state, &usds(), &usdc()), (BigUint::ZERO, BigUint::ZERO));
    // A refusal, not a broken state.
    assert!(matches!(
        state.get_amount_out(BigUint::from(10u128.pow(18)), &usds(), &usdc()),
        Err(SimulationError::RecoverableError(_))
    ));
    assert_eq!(limits(&state, &usdc(), &usds()).1 == BigUint::ZERO, both);
    // USDC priced in USDS is the refused trade USDS -> USDC; USDS priced in USDC is USDC -> USDS,
    // refused only when both directions are.
    assert!(state
        .spot_price(&usdc(), &usds())
        .is_err());
    assert_eq!(
        state
            .spot_price(&usds(), &usdc())
            .is_err(),
        both
    );
}

#[test]
fn test_peg_band_edges_are_inside() {
    let mut state = hub_pair(100 * UNIT6, 100 * UNIT6);
    for answer in [99_500_000u64, 100_500_000] {
        state.tokens[1]
            .feed
            .as_mut()
            .unwrap()
            .answer = U256::from(answer);
        assert!(out(&state, 10u128.pow(18), &usds(), &usdc()).is_ok(), "{answer}");
    }
    state.tokens[1]
        .feed
        .as_mut()
        .unwrap()
        .answer = U256::from(100_500_001u64);
    assert!(out(&state, 10u128.pow(18), &usds(), &usdc()).is_err());
}

#[test]
fn test_only_the_offered_asset_is_gated() {
    let mut state = hub_pair(100 * UNIT6, 100 * UNIT6);
    state.tokens[0].feed = None;
    // Selling USDS for USDC checks only USDS.
    assert!(out(&state, 10u128.pow(18), &usds(), &usdc()).is_ok());
    assert!(out(&state, UNIT6 as u128, &usdc(), &usds()).is_err());
}

#[test]
fn test_winding_down_spoke_blocks_spoke_to_hub_only() {
    let mut state = spoke_pair(100 * UNIT6, 100 * UNIT6, 100 * UNIT6, 0);
    state.spoke.as_mut().unwrap().status = 1;
    assert_eq!(limits(&state, &usdg(), &usdc()), (BigUint::ZERO, BigUint::ZERO));
    assert_eq!(limits(&state, &usdc(), &usdg()).1, BigUint::from(100 * UNIT6));
    state.spoke.as_mut().unwrap().paused = true;
    assert_eq!(limits(&state, &usdc(), &usdg()), (BigUint::ZERO, BigUint::ZERO));
}

#[test]
fn test_spoke_to_hub_keeps_the_minimum_dlrs_reserve() {
    let state = spoke_pair(100 * UNIT6, 0, 30 * UNIT6, 10 * UNIT6);
    assert_eq!(limits(&state, &usdg(), &usdc()).1, BigUint::from(20 * UNIT6));
    let next = new_state(&state, 20 * UNIT6 as u128, &usdg(), &usdc());
    let spoke = next.spoke.unwrap();
    assert_eq!(spoke.dlrs_reserve, U256::from(10 * UNIT6));
    assert_eq!(next.tokens[0].reserve, U256::from(80 * UNIT6));
    assert_eq!(next.tokens[1].reserve, U256::from(20 * UNIT6));
}

#[test]
fn test_hub_to_spoke_grows_the_dlrs_reserve() {
    let state = spoke_pair(0, 50 * UNIT6, 0, 0);
    let next = new_state(&state, 50 * UNIT6 as u128, &usdc(), &usdg());
    assert_eq!(next.spoke.unwrap().dlrs_reserve, U256::from(50 * UNIT6));
    assert_eq!(next.tokens[0].reserve, U256::from(50 * UNIT6));
    assert_eq!(next.tokens[1].reserve, U256::ZERO);
}

#[test]
fn test_a_swap_fills_from_the_opposite_queue_first() {
    // No USDC reserve; 30 units of USDC queued for USDS (queue q01).
    let mut state = hub_pair(0, 0);
    enqueue(&mut state, 0, &[3, 5], &[10 * UNIT6, 20 * UNIT6]);
    assert_eq!(limits(&state, &usds(), &usdc()).1, BigUint::from(30 * UNIT6));
    let next = new_state(&state, 15u128 * 10u128.pow(18), &usds(), &usdc());
    assert_eq!(next.queues[0].head, 5);
    assert_eq!(next.queues[0].count, U256::from(1u8));
    assert_eq!(next.queues[0].depth, U256::from(15 * UNIT6));
    assert_eq!(next.positions[&5].amount, U256::from(15 * UNIT6));
    assert!(!next.positions.contains_key(&3));
    // Peer to peer: reserves untouched.
    assert_eq!(next.tokens[0].reserve, U256::ZERO);
    assert_eq!(next.tokens[1].reserve, U256::ZERO);
}

#[test]
fn test_same_direction_queue_settles_before_the_swapper() {
    // 100 units of USDC reserve; 30 units of USDS already queued for USDC (queue q10).
    let mut state = hub_pair(100 * UNIT6, 0);
    enqueue(&mut state, 1, &[2], &[30 * UNIT6]);
    assert_eq!(limits(&state, &usds(), &usdc()).1, BigUint::from(70 * UNIT6));
    let next = new_state(&state, 70u128 * 10u128.pow(18), &usds(), &usdc());
    assert_eq!(next.queues[1], Queue::default());
    assert!(next.positions.is_empty());
    assert_eq!(next.tokens[0].reserve, U256::ZERO);
    assert_eq!(next.tokens[1].reserve, U256::from(100 * UNIT6));
}

#[test]
fn test_a_position_larger_than_the_reserve_blocks_reserves() {
    let mut state = hub_pair(100 * UNIT6, 0);
    enqueue(&mut state, 1, &[2], &[150 * UNIT6]);
    assert_eq!(limits(&state, &usds(), &usdc()), (BigUint::ZERO, BigUint::ZERO));
}

#[test]
fn test_more_than_eight_queued_positions_block_reserves() {
    let mut state = hub_pair(100 * UNIT6, 0);
    let ids: Vec<u64> = (1..=9).collect();
    enqueue(&mut state, 1, &ids, &[UNIT6; 9]);
    assert_eq!(limits(&state, &usds(), &usdc()), (BigUint::ZERO, BigUint::ZERO));
    let mut state = hub_pair(100 * UNIT6, 0);
    enqueue(&mut state, 1, &ids[..8], &[UNIT6; 8]);
    assert_eq!(limits(&state, &usds(), &usdc()).1, BigUint::from(92 * UNIT6));
}

#[test]
fn test_opposite_queue_alone_fills_while_the_same_line_blocks() {
    let mut state = hub_pair(100 * UNIT6, 0);
    enqueue(&mut state, 1, &[2], &[150 * UNIT6]);
    enqueue(&mut state, 0, &[4], &[10 * UNIT6]);
    assert_eq!(limits(&state, &usds(), &usdc()).1, BigUint::from(10 * UNIT6));
    let next = new_state(&state, 10u128 * 10u128.pow(18), &usds(), &usdc());
    // The opposite queue covers the whole swap, so the blocked position is untouched.
    assert_eq!(next.queues[0], Queue::default());
    assert_eq!(next.positions[&2].amount, U256::from(150 * UNIT6));
}

#[test]
fn test_apply_block_reports_a_feed_going_stale() {
    let mut state = hub_pair(100 * UNIT6, 100 * UNIT6);
    assert!(!state.apply_block(&BlockContext::new(1, NOW)));
    assert!(!state.apply_block(&BlockContext::new(2, NOW + 12)));
    assert!(state.apply_block(&BlockContext::new(3, NOW + 90_000)));
    assert_eq!(limits(&state, &usds(), &usdc()), (BigUint::ZERO, BigUint::ZERO));
}

fn bytes(value: u64) -> Bytes {
    Bytes::from(U256::from(value).to_be_bytes_vec())
}

/// Applies a delta that updates `updated` and deletes `deleted`, as the stream would.
fn apply_delta(
    state: &mut DollarStoreState,
    updated: Vec<(&str, Bytes)>,
    deleted: &[&str],
) -> Result<(), TransitionError> {
    let delta = ProtocolStateDelta {
        component_id: "pair".to_string(),
        updated_attributes: updated
            .into_iter()
            .map(|(name, value)| (name.to_string(), value))
            .collect(),
        deleted_attributes: deleted
            .iter()
            .map(|name| name.to_string())
            .collect(),
    };
    state.delta_transition(delta, &HashMap::new(), &Balances::default())
}

#[test]
fn test_delta_transition_applies_the_delta() {
    let mut state = hub_pair(0, 0);
    enqueue(&mut state, 0, &[3], &[10 * UNIT6]);
    apply_delta(
        &mut state,
        vec![
            ("t0_reserve", bytes(5 * UNIT6)),
            ("store_paused", bytes(1)),
            ("q01_head", bytes(0)),
            ("q01_count", bytes(0)),
            ("q01_depth", bytes(0)),
            ("t1_feed_answer", bytes(99_000_000)),
        ],
        &["pos_3_amount", "pos_3_next"],
    )
    .unwrap();
    assert_eq!(state.tokens[0].reserve, U256::from(5 * UNIT6));
    assert!(state.store_paused);
    assert!(state.positions.is_empty());
    assert_eq!(
        state.tokens[1]
            .feed
            .as_ref()
            .unwrap()
            .answer,
        U256::from(99_000_000u64)
    );
}

#[test]
fn test_delta_transition_ignores_names_it_does_not_read() {
    // A later package release may add attributes before clients update.
    let mut state = hub_pair(100 * UNIT6, 0);
    let before = state.clone();
    let unread: Vec<_> = [
        "t0_mystery",
        "spoke_mystery",
        "t1_feed_mystery",
        "q01_tail",
        "pos_9_owner",
        "block_number",
        "new_global",
    ]
    .into_iter()
    .map(|name| (name, bytes(1)))
    .collect();
    apply_delta(&mut state, unread, &[]).unwrap();
    // No spoke, feed or position appears for a name the state does not read.
    assert_eq!(state, before);
}

/// A USDC/USDS snapshot with `attributes`, its tokens deliberately unsorted: the decoder sorts.
fn snapshot(attributes: &[(&str, u64)]) -> ComponentWithState {
    snapshot_of(
        vec![Bytes::from_str(USDS).unwrap(), Bytes::from_str(USDC).unwrap()],
        attributes
            .iter()
            .map(|(k, v)| (k.to_string(), bytes(*v)))
            .collect(),
    )
}

async fn decode(snapshot: ComponentWithState) -> Result<DollarStoreState, String> {
    decode_at(snapshot, NOW).await
}

/// The spoke pool's attributes, which a pair with a spoke asset carries.
const SPOKE_ATTRIBUTES: [(&str, u64); 4] = [
    ("spoke_paused", 0),
    ("spoke_status", 0),
    ("spoke_dlrs_reserve", 0),
    ("spoke_min_dlrs_reserve", 0),
];

fn hub_attributes() -> Vec<(&'static str, u64)> {
    vec![
        ("impl_reviewed", 1),
        ("store_paused", 0),
        ("hub_paused", 0),
        ("peg_tolerance", 50),
        ("max_staleness", 90_000),
        ("t0_pool_id", 0),
        ("t0_listed", 1),
        ("t0_scaling", 1),
        ("t0_deposit_paused", 0),
        ("t0_reserve", 100 * UNIT6),
        ("t0_feed", 1),
        ("t1_pool_id", 0),
        ("t1_listed", 1),
        ("t1_scaling", 1_000_000_000_000),
        ("t1_deposit_paused", 0),
        ("t1_reserve", 0),
        ("t1_feed", 1),
        ("t1_feed_round_id", 7),
        ("t1_feed_answered_in_round", 7),
        ("t1_feed_answer", 100_000_000),
        ("t1_feed_updated_at", NOW - 60),
        ("t1_feed_decimals", 8),
        ("q01_head", 0),
        ("q01_count", 0),
        ("q01_depth", 0),
        ("q10_head", 0),
        ("q10_count", 0),
        ("q10_depth", 0),
    ]
}

#[tokio::test]
async fn test_decodes_a_snapshot_into_a_quoting_state() {
    let mut snapshot = snapshot(&hub_attributes());
    // The package emits the store as `balance_owner`, for the indexer; the state does not read it.
    snapshot.state.attributes.insert(
        "balance_owner".to_string(),
        Bytes::from_str("0x825e1e13d804816b8ccda405f1a7b7915461ddc4").unwrap(),
    );
    let state = decode(snapshot).await.unwrap();
    assert_eq!(state.tokens[0].address, Bytes::from_str(USDC).unwrap());
    assert_eq!(state.timestamp, NOW);
    assert_eq!(limits(&state, &usds(), &usdc()).1, BigUint::from(100 * UNIT6));
}

#[rstest::rstest]
#[case::impl_reviewed("impl_reviewed")]
#[case::store_paused("store_paused")]
#[case::t0_scaling("t0_scaling")]
#[case::t1_listed("t1_listed")]
#[case::q10_depth("q10_depth")]
#[tokio::test]
async fn test_decoding_needs_the_core_attributes(#[case] missing: &str) {
    let attributes: Vec<_> = hub_attributes()
        .into_iter()
        .filter(|(k, _)| *k != missing)
        .collect();
    assert_eq!(
        decode(snapshot(&attributes)).await,
        Err(InvalidSnapshotError::MissingAttribute(missing.to_string()).to_string())
    );
}

#[test]
fn test_delta_transition_accepts_the_block_the_stream_decoder_adds() {
    // The decoder adds both to every delta as 8-byte big-endian integers.
    let mut state = hub_pair(0, 0);
    apply_delta(
        &mut state,
        vec![
            ("block_number", Bytes::from(24_000_000u64.to_be_bytes().to_vec())),
            ("block_timestamp", Bytes::from((NOW + 24).to_be_bytes().to_vec())),
            ("t0_reserve", bytes(5 * UNIT6)),
        ],
        &[],
    )
    .unwrap();
    assert_eq!(state.timestamp, NOW + 24);
    assert_eq!(state.tokens[0].reserve, U256::from(5 * UNIT6));
    // An older block's time does not move the clock back.
    apply_delta(
        &mut state,
        vec![("block_timestamp", Bytes::from(NOW.to_be_bytes().to_vec()))],
        &[],
    )
    .unwrap();
    assert_eq!(state.timestamp, NOW + 24);
}

#[test]
fn test_tychos_paused_attribute_stops_the_pair() {
    let mut state = hub_pair(100 * UNIT6, 100 * UNIT6);
    apply_delta(&mut state, vec![("paused", Bytes::from(vec![1u8]))], &[]).unwrap();
    assert_eq!(limits(&state, &usds(), &usdc()), (BigUint::ZERO, BigUint::ZERO));
    assert!(state
        .spot_price(&usdc(), &usds())
        .is_err());
    apply_delta(&mut state, vec![], &["paused"]).unwrap();
    assert_eq!(limits(&state, &usds(), &usdc()).1, BigUint::from(100 * UNIT6));
}

#[test]
fn test_a_value_longer_than_a_word_is_a_decode_error() {
    let mut state = hub_pair(0, 0);
    assert!(apply_delta(&mut state, vec![("t0_reserve", Bytes::from(vec![1u8; 33]))], &[]).is_err());
}

#[test]
fn test_queue_totals_that_miss_a_position_fail_instead_of_wrapping() {
    // The indexed depth says the opposite queue is empty while position 3 holds 100 units.
    let mut state = hub_pair(100 * UNIT6, 0);
    enqueue(&mut state, 0, &[3], &[100 * UNIT6]);
    state.queues[0].depth = U256::ZERO;
    // A broken state, not a refusal: the parity test tells the two apart.
    assert!(matches!(
        state.get_amount_out(BigUint::from(50u128 * 10u128.pow(18)), &usds(), &usdc()),
        Err(SimulationError::FatalError(_))
    ));
}

#[test]
fn test_a_listed_asset_without_a_scaling_factor_is_a_broken_state() {
    let mut state = hub_pair(100 * UNIT6, 100 * UNIT6);
    state.tokens[1].scaling = U256::ZERO;
    // Every method reports it, rather than refusing the direction.
    let fatal = |result: Result<(), SimulationError>| {
        assert!(
            matches!(&result, Err(SimulationError::FatalError(m)) if m.contains(USDS)),
            "{result:?}"
        )
    };
    fatal(
        state
            .get_amount_out(BigUint::from(10u128.pow(18)), &usds(), &usdc())
            .map(|_| ()),
    );
    fatal(
        state
            .get_limits(usds().address, usdc().address)
            .map(|_| ()),
    );
    fatal(
        state
            .get_limits(usdc().address, usds().address)
            .map(|_| ()),
    );
    fatal(
        state
            .spot_price(&usdc(), &usds())
            .map(|_| ()),
    );
    let par = Price::new(BigUint::from(UNIT6), BigUint::from(10u128.pow(18)));
    fatal(usds_for_usdc_at_limit(&state, par).map(|_| ()));
}

/// Amounts past 256 bits, which no token supply reaches, are a broken state, not wrapped.
#[test]
fn test_an_amount_past_256_bits_is_a_broken_state() {
    let fatal = |result: Result<(), SimulationError>, what: &str| {
        assert!(
            matches!(&result, Err(SimulationError::FatalError(m)) if m.contains(what)),
            "{what}: {result:?}"
        )
    };
    // Opposite escrow plus a reserve past 256 bits.
    let mut state = hub_pair(0, 0);
    state.queues[0].depth = U256::from(1u8);
    state.tokens[0].reserve = U256::MAX;
    fatal(
        state
            .get_limits(usds().address, usdc().address)
            .map(|_| ()),
        "queue depth plus reserve",
    );
    // A USDS limit whose raw amount needs more than 256 bits.
    let mut state = hub_pair(0, 0);
    state.tokens[1].reserve = U256::MAX / U256::from(10u64.pow(12)) + U256::from(1u8);
    fatal(
        state
            .get_limits(usdc().address, usds().address)
            .map(|_| ()),
        "raw amount",
    );
    // A USDS limit whose raw amount fits, but not with the sub-unit dust added: 2^256 - 1 is not a
    // whole number of USDS units.
    let mut state = hub_pair(0, 0);
    state.tokens[0].reserve = U256::MAX / U256::from(10u64.pow(12));
    fatal(
        state
            .get_limits(usds().address, usdc().address)
            .map(|_| ()),
        "largest input",
    );
    // A reserve that the swap's input takes past 256 bits.
    let mut state = hub_pair(100 * UNIT6, 0);
    state.tokens[1].reserve = U256::MAX;
    fatal(out_result(&state, 10u128.pow(18), &usds(), &usdc()), "reserve paid in");
    // A spoke's DLRS reserve that a hub to spoke swap takes past 256 bits.
    let mut state = spoke_pair(100 * UNIT6, 100 * UNIT6, 0, 0);
    state
        .spoke
        .as_mut()
        .unwrap()
        .dlrs_reserve = U256::MAX;
    fatal(out_result(&state, UNIT6 as u128, &usdc(), &usdg()), "spoke DLRS reserve");
}

fn out_result(
    state: &DollarStoreState,
    amount: u128,
    sell: &Token,
    buy: &Token,
) -> Result<(), SimulationError> {
    state
        .get_amount_out(BigUint::from(amount), sell, buy)
        .map(|_| ())
}

/// `query_pool_swap` of USDS -> USDC at a trade-limit price of `limit`.
fn usds_for_usdc_at_limit(
    state: &DollarStoreState,
    limit: Price,
) -> Result<PoolSwap, SimulationError> {
    state.query_pool_swap(&QueryPoolSwapParams::new(
        usds(),
        usdc(),
        SwapConstraint::TradeLimitPrice {
            limit,
            tolerance: 0.0,
            min_amount_in: None,
            max_amount_in: None,
        },
    ))
}

#[test]
fn test_a_trade_limit_price_takes_whole_units_at_the_flat_price() {
    let state = hub_pair(100 * UNIT6, 0);
    // A limit of exactly 1 USDC per USDS: the whole limit, priced at exactly 1.
    let at_par = usds_for_usdc_at_limit(
        &state,
        Price::new(BigUint::from(UNIT6), BigUint::from(10u128.pow(18))),
    )
    .unwrap();
    assert_eq!(at_par.amount_in(), &BigUint::from(100u128 * 10u128.pow(18)));
    assert_eq!(at_par.amount_out(), &BigUint::from(100 * UNIT6));
    // The new state paid the USDC reserve out and took the USDS in.
    let after = at_par
        .new_state()
        .as_any()
        .downcast_ref::<DollarStoreState>()
        .unwrap();
    assert_eq!(after.tokens[0].reserve, U256::ZERO);
    assert_eq!(after.tokens[1].reserve, U256::from(100 * UNIT6));
    // A limit above 1 cannot be met.
    let above = usds_for_usdc_at_limit(
        &state,
        Price::new(BigUint::from(UNIT6 + 1), BigUint::from(10u128.pow(18))),
    )
    .unwrap();
    assert_eq!(above.amount_in(), &BigUint::ZERO);
}

#[tokio::test]
async fn test_a_spoke_pair_needs_its_spoke_pool() {
    let mut attributes = hub_attributes();
    for (name, value) in attributes.iter_mut() {
        if *name == "t1_pool_id" {
            *value = 1;
        }
    }
    assert_eq!(
        decode(snapshot(&attributes))
            .await
            .err(),
        Some(InvalidSnapshotError::MissingAttribute("spoke_paused".to_string()).to_string())
    );
    attributes.extend(SPOKE_ATTRIBUTES);
    assert!(decode(snapshot(&attributes))
        .await
        .is_ok());
}

#[test]
fn test_exactly_eight_queued_positions_settle_before_the_swap() {
    // SwapRouteLib settles up to eight same-direction positions before the swapper; the ninth
    // would block reserves.
    let mut state = hub_pair(100 * UNIT6, 0);
    let ids: Vec<u64> = (1..=8).collect();
    enqueue(&mut state, 1, &ids, &[UNIT6; 8]);
    let next = new_state(&state, 92u128 * 10u128.pow(18), &usds(), &usdc());
    assert!(next.positions.is_empty());
    assert_eq!(next.queues[1], Queue::default());
    assert_eq!(next.tokens[0].reserve, U256::ZERO);
}

#[tokio::test]
async fn test_a_value_longer_than_a_word_in_a_snapshot_is_an_error() {
    let mut snap = snapshot(&hub_attributes());
    snap.state
        .attributes
        .insert("t0_pool_id".to_string(), Bytes::from(vec![1u8; 33]));
    assert!(decode(snap).await.is_err());
}

#[test]
fn test_an_unread_name_with_a_long_value_is_ignored() {
    let mut state = hub_pair(0, 0);
    assert!(apply_delta(&mut state, vec![("future_blob", Bytes::from(vec![1u8; 64]))], &[]).is_ok());
}

#[test]
fn test_spoke_to_spoke_is_refused() {
    // USDC in another spoke pool than USDG: the store routes no spoke to spoke pair.
    let mut state = spoke_pair(100 * UNIT6, 100 * UNIT6, 100 * UNIT6, 0);
    state.tokens[0].pool_id = 2;
    for (sell, buy) in [(usdc(), usdg()), (usdg(), usdc())] {
        assert_eq!(limits(&state, &sell, &buy), (BigUint::ZERO, BigUint::ZERO));
        assert!(out(&state, UNIT6 as u128, &sell, &buy).is_err());
        assert!(state.spot_price(&buy, &sell).is_err());
    }
}

#[test]
fn test_a_spoke_pair_without_its_spoke_pool_state_is_refused() {
    let mut state = spoke_pair(100 * UNIT6, 100 * UNIT6, 100 * UNIT6, 0);
    state.spoke = None;
    assert_eq!(limits(&state, &usdc(), &usdg()), (BigUint::ZERO, BigUint::ZERO));
    assert!(out(&state, UNIT6 as u128, &usdc(), &usdg()).is_err());
}

#[test]
fn test_spot_price_follows_the_direction_it_prices() {
    // USDS deposits paused: USDC -> USDS trades, USDS -> USDC does not.
    let mut state = hub_pair(100 * UNIT6, 100 * UNIT6);
    state.tokens[1].deposit_paused = true;
    // USDS paid in USDC is the trade USDC -> USDS.
    assert_eq!(
        state
            .spot_price(&usds(), &usdc())
            .unwrap(),
        1.0
    );
    assert!(state
        .spot_price(&usdc(), &usds())
        .is_err());
}

#[test]
fn test_each_settled_position_adds_its_gas() {
    let gas = |state: &DollarStoreState, amount: u128| {
        state
            .get_amount_out(BigUint::from(amount), &usds(), &usdc())
            .unwrap()
            .gas
    };
    let settles = |n: u64| BigUint::from(SWAP_GAS + n * SETTLE_GAS);
    assert_eq!(gas(&hub_pair(100 * UNIT6, 0), 10u128.pow(18)), settles(0));
    // Opposite queue: three positions, the last filled in part.
    let mut state = hub_pair(0, 0);
    enqueue(&mut state, 0, &[3, 4, 5], &[UNIT6, UNIT6, 5 * UNIT6]);
    assert_eq!(gas(&state, 3u128 * 10u128.pow(18)), settles(3));
    // Same direction: two positions settled from reserves before the swapper.
    let mut state = hub_pair(100 * UNIT6, 0);
    enqueue(&mut state, 1, &[6, 7], &[UNIT6, UNIT6]);
    assert_eq!(gas(&state, 10u128.pow(18)), settles(2));
}

/// `testGasOfSettledPositions` in `tycho-execution/contracts/test/protocols/DollarStore.t.sol`
/// checks the gas in its `test/assets/dollarstore_gas.json` against the chain, so the constants
/// must equal that file.
#[test]
fn test_gas_constants_match_the_gas_file() {
    #[derive(serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct GasFile {
        swap_gas: u64,
        settle_gas: u64,
    }
    let file: GasFile = serde_json::from_str(include_str!(
        "../../../../../tycho-execution/contracts/test/assets/dollarstore_gas.json"
    ))
    .unwrap();
    assert_eq!(file.swap_gas, SWAP_GAS, "swap_gas in dollarstore_gas.json");
    assert_eq!(file.settle_gas, SETTLE_GAS, "settle_gas in dollarstore_gas.json");
}

#[test]
fn test_a_limit_price_one_part_in_10_pow_20_above_par_is_refused() {
    // f64 cannot tell this limit from 1, so the comparison must be exact.
    let state = hub_pair(100 * UNIT6, 0);
    let scale = BigUint::from(10u8).pow(20);
    let limit =
        Price::new(BigUint::from(UNIT6) * &scale + 1u8, BigUint::from(10u128.pow(18)) * &scale);
    let swap = usds_for_usdc_at_limit(&state, limit).unwrap();
    assert_eq!(swap.amount_in(), &BigUint::ZERO);
}

#[tokio::test]
async fn test_deleted_round_and_spoke_attributes_match_a_snapshot_without_them() {
    // A pair whose USDS round and spoke pool attributes are deleted (as when its spoke asset is
    // relisted in the hub), against a snapshot that never had them.
    let mut attributes = hub_attributes();
    attributes.extend(SPOKE_ATTRIBUTES);
    let mut from_deltas = decode(snapshot(&attributes))
        .await
        .unwrap();
    let deleted: Vec<&str> = attributes
        .iter()
        .map(|&(name, _)| name)
        .filter(|name| name.starts_with("t1_feed_") || name.starts_with("spoke_"))
        .collect();
    apply_delta(&mut from_deltas, vec![], &deleted).unwrap();
    let kept: Vec<_> = attributes
        .into_iter()
        .filter(|(name, _)| !deleted.contains(name))
        .collect();
    let from_snapshot = decode(snapshot(&kept)).await.unwrap();
    assert!(from_deltas.tokens[1].feed.is_none());
    assert!(from_deltas.spoke.is_none());
    assert_eq!(from_deltas, from_snapshot);
}

/// A price of `numerator / denominator` USDC per USDS, in raw amounts.
fn usds_usdc_price(numerator: u64, denominator: u64) -> Price {
    Price::new(BigUint::from(UNIT6) * numerator, BigUint::from(10u128.pow(18)) * denominator)
}

/// `query_pool_swap` of USDS -> USDC at a pool target price of `target`.
fn usds_for_usdc_to_target(
    state: &DollarStoreState,
    target: Price,
    tolerance: f64,
    min_amount_in: Option<BigUint>,
    max_amount_in: Option<BigUint>,
) -> Result<PoolSwap, SimulationError> {
    state.query_pool_swap(&QueryPoolSwapParams::new(
        usds(),
        usdc(),
        SwapConstraint::PoolTargetPrice { target, tolerance, min_amount_in, max_amount_in },
    ))
}

fn assert_zero_swap(swap: &PoolSwap, state: &DollarStoreState) {
    assert_eq!(swap.amount_in(), &BigUint::ZERO);
    assert_eq!(swap.amount_out(), &BigUint::ZERO);
    assert!(swap.new_state().eq(state));
}

#[test]
fn test_a_target_below_par_fills_the_limit() {
    let state = hub_pair(100 * UNIT6, 0);
    let swap = usds_for_usdc_to_target(&state, usds_usdc_price(99, 100), 1e-4, None, None).unwrap();
    // Whole units: 100 USDS for 100 USDC.
    assert_eq!(swap.amount_in(), &BigUint::from(100u128 * 10u128.pow(18)));
    assert_eq!(swap.amount_out(), &BigUint::from(100 * UNIT6));
    assert!(swap
        .new_state()
        .eq(&new_state(&state, 100u128 * 10u128.pow(18), &usds(), &usdc())));
}

#[test]
fn test_a_target_below_par_fills_the_limit_from_6_to_18_decimals() {
    let state = hub_pair(0, 100 * UNIT6);
    let swap = state
        .query_pool_swap(&QueryPoolSwapParams::new(
            usdc(),
            usds(),
            SwapConstraint::PoolTargetPrice {
                // 0.99 USDS per USDC.
                target: Price::new(BigUint::from(99u128 * 10u128.pow(16)), BigUint::from(UNIT6)),
                tolerance: 1e-4,
                min_amount_in: None,
                max_amount_in: None,
            },
        ))
        .unwrap();
    assert_eq!(swap.amount_in(), &BigUint::from(100 * UNIT6));
    assert_eq!(swap.amount_out(), &BigUint::from(100u128 * 10u128.pow(18)));
}

#[rstest::rstest]
#[case::at_par_with_zero_tolerance(usds_usdc_price(1, 1), 0.0)]
#[case::inside_the_zero_tolerance_band(usds_usdc_price(9_999_999_999_995, 10_000_000_000_000), 0.0)]
#[case::within_the_tolerance(usds_usdc_price(999_999, 1_000_000), 1e-4)]
fn test_a_target_the_price_already_meets_is_a_zero_swap(
    #[case] target: Price,
    #[case] tolerance: f64,
) {
    let state = hub_pair(100 * UNIT6, 0);
    let swap = usds_for_usdc_to_target(&state, target, tolerance, None, None).unwrap();
    assert_zero_swap(&swap, &state);
}

#[test]
fn test_a_target_above_par_is_an_error() {
    let state = hub_pair(100 * UNIT6, 0);
    assert!(matches!(
        usds_for_usdc_to_target(&state, usds_usdc_price(1_000_001, 1_000_000), 1e-4, None, None),
        Err(SimulationError::InvalidInput(..))
    ));
}

#[test]
fn test_a_target_fill_is_capped_at_the_whole_units_of_max_amount_in() {
    let state = hub_pair(100 * UNIT6, 0);
    // 40 USDS and half a unit: the half stays with the caller.
    let max_amount_in = BigUint::from(40u128 * 10u128.pow(18) + 5 * 10u128.pow(11));
    let swap =
        usds_for_usdc_to_target(&state, usds_usdc_price(99, 100), 1e-4, None, Some(max_amount_in))
            .unwrap();
    assert_eq!(swap.amount_in(), &BigUint::from(40u128 * 10u128.pow(18)));
    assert_eq!(swap.amount_out(), &BigUint::from(40 * UNIT6));
    assert!(swap
        .new_state()
        .eq(&new_state(&state, 40u128 * 10u128.pow(18), &usds(), &usdc())));
}

#[test]
fn test_a_max_amount_in_above_the_limit_does_not_change_a_target_fill() {
    let state = hub_pair(100 * UNIT6, 0);
    // Past 256 bits, so the cap must be compared before it is narrowed.
    let max_amount_in = BigUint::from(1u8) << 400;
    let swap =
        usds_for_usdc_to_target(&state, usds_usdc_price(99, 100), 1e-4, None, Some(max_amount_in))
            .unwrap();
    assert_eq!(swap.amount_in(), &BigUint::from(100u128 * 10u128.pow(18)));
}

#[rstest::rstest]
#[case::no_capacity(0, None, None)]
#[case::max_amount_in_below_one_unit(100, None, Some(BigUint::from(10u128.pow(12) - 1)))]
#[case::limit_below_min_amount_in(100, Some(BigUint::from(101u128 * 10u128.pow(18))), None)]
fn test_a_target_that_no_fill_can_serve_is_a_zero_swap(
    #[case] usdc_reserve: u64,
    #[case] min_amount_in: Option<BigUint>,
    #[case] max_amount_in: Option<BigUint>,
) {
    let state = hub_pair(usdc_reserve * UNIT6, 0);
    let swap = usds_for_usdc_to_target(
        &state,
        usds_usdc_price(99, 100),
        1e-4,
        min_amount_in,
        max_amount_in,
    )
    .unwrap();
    assert_zero_swap(&swap, &state);
}

#[test]
fn test_a_target_on_a_refused_direction_is_the_refusal() {
    let mut state = hub_pair(100 * UNIT6, 100 * UNIT6);
    // Stops USDS -> USDC only.
    state.tokens[1].deposit_paused = true;
    assert!(matches!(
        usds_for_usdc_to_target(&state, usds_usdc_price(99, 100), 1e-4, None, None),
        Err(SimulationError::RecoverableError(_))
    ));
}

#[rstest::rstest]
#[case::negative_tolerance(-1e-4, None, None)]
#[case::nan_tolerance(f64::NAN, None, None)]
#[case::infinite_tolerance(f64::INFINITY, None, None)]
#[case::min_above_max(1e-4, Some(BigUint::from(2u8)), Some(BigUint::from(1u8)))]
fn test_a_target_with_invalid_bounds_is_an_error(
    #[case] tolerance: f64,
    #[case] min_amount_in: Option<BigUint>,
    #[case] max_amount_in: Option<BigUint>,
) {
    let state = hub_pair(100 * UNIT6, 0);
    assert!(matches!(
        usds_for_usdc_to_target(
            &state,
            usds_usdc_price(99, 100),
            tolerance,
            min_amount_in,
            max_amount_in
        ),
        Err(SimulationError::InvalidInput(..))
    ));
}
