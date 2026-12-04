use std::{
    collections::{BTreeMap, HashMap},
    str::FromStr,
};

use alloy::primitives::U256;
use num_bigint::BigUint;
use tycho_client::feed::{synchronizer::ComponentWithState, BlockHeader};
use tycho_common::{
    dto::ProtocolStateDelta,
    models::{
        protocol::{ProtocolComponent, ProtocolComponentState},
        token::Token,
        Chain,
    },
    simulation::{
        errors::SimulationError,
        protocol_sim::{
            Balances, BlockContext, Price, ProtocolSim, QueryPoolSwapParams, SwapConstraint,
        },
    },
    Bytes,
};

use super::state::{
    Asset, DollarStoreState, FeedRound, Position, Queue, Spoke, SETTLE_GAS, SWAP_GAS,
};
use crate::protocol::models::TryFromWithBlock;

// Sorted: USDC < USDS < USDG.
const USDC: &str = "0xa0b86991c6218b36c1d19d4a2e9eb0ce3606eb48";
const USDS: &str = "0xdc035d45d973e3ec169d2276ddab16f1e407384f";
const USDG: &str = "0xe343167631d89b6ffc58b88d6b7fb0228795491d";
const NOW: u64 = 1_800_000_000;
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

fn feed() -> FeedRound {
    FeedRound {
        round_id: U256::from(7u8),
        answer: U256::from(100_000_000u64),
        updated_at: U256::from(NOW - 60),
        answered_in_round: U256::from(7u8),
        decimals: U256::from(8u8),
    }
}

fn asset(address: &str, pool_id: u16, scaling: u64, reserve: u64) -> Asset {
    Asset {
        address: Bytes::from_str(address).unwrap(),
        pool_id,
        scaling: U256::from(scaling),
        listed: true,
        deposit_paused: false,
        reserve: U256::from(reserve),
        feed: Some(feed()),
    }
}

/// USDC (hub, 6 decimals) / USDS (hub, 18 decimals), with `usdc` and `usds` reserve units.
fn hub_pair(usdc_reserve: u64, usds_reserve: u64) -> DollarStoreState {
    DollarStoreState {
        component_id: "hub".to_string(),
        tokens: [asset(USDC, 0, 1, usdc_reserve), asset(USDS, 0, 1_000_000_000_000, usds_reserve)],
        store_paused: false,
        paused: false,
        hub_paused: false,
        spoke: None,
        peg_tolerance: U256::from(50u8),
        max_staleness: U256::from(90_000u32),
        impl_reviewed: true,
        queues: [Queue::default(), Queue::default()],
        positions: BTreeMap::new(),
        timestamp: NOW,
    }
}

/// USDC (hub) / USDG (spoke pool 1): token 0 is USDC, token 1 is USDG.
fn spoke_pair(usdc_reserve: u64, usdg_reserve: u64, dlrs: u64, min_dlrs: u64) -> DollarStoreState {
    DollarStoreState {
        tokens: [asset(USDC, 0, 1, usdc_reserve), asset(USDG, 1, 1, usdg_reserve)],
        spoke: Some(Spoke {
            paused: false,
            status: 0,
            dlrs_reserve: U256::from(dlrs),
            min_dlrs_reserve: U256::from(min_dlrs),
        }),
        component_id: "spoke".to_string(),
        ..hub_pair(0, 0)
    }
}

/// Puts positions `ids` with `amounts` into queue `q`, in order.
fn enqueue(state: &mut DollarStoreState, q: usize, ids: &[u64], amounts: &[u64]) {
    for (i, (&id, &amount)) in ids.iter().zip(amounts).enumerate() {
        let next = ids.get(i + 1).copied().unwrap_or(0);
        state
            .positions
            .insert(id, Position { amount: U256::from(amount), next });
    }
    state.queues[q] = Queue {
        head: ids.first().copied().unwrap_or(0),
        count: U256::from(ids.len()),
        depth: U256::from(amounts.iter().sum::<u64>()),
    };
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
fn swaps_one_unit_for_one_across_decimals() {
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
fn sub_unit_input_is_left_over_and_below_one_unit_is_refused() {
    let state = hub_pair(1_000 * UNIT6, 0);
    // One unit of USDS is 10^12 wei: 1.5 units pays out one unit (10^-6) of USDC.
    assert_eq!(out(&state, 15 * 10u128.pow(11), &usds(), &usdc()).unwrap(), BigUint::from(1u8));
    assert!(out(&state, 10u128.pow(12) - 1, &usds(), &usdc()).is_err());
}

#[test]
fn limit_is_the_reserve_and_one_unit_more_is_refused() {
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
fn swap_moves_reserves_in_the_new_state() {
    let state = hub_pair(100 * UNIT6, 0);
    let next = new_state(&state, 40u128 * 10u128.pow(18), &usds(), &usdc());
    assert_eq!(next.tokens[0].reserve, U256::from(60 * UNIT6));
    assert_eq!(next.tokens[1].reserve, U256::from(40 * UNIT6));
}

#[test]
fn each_refusal_zeroes_limits_and_fails_quotes() {
    type Refusal = fn(&mut DollarStoreState);
    fn feed(s: &mut DollarStoreState) -> &mut FeedRound {
        s.tokens[1].feed.as_mut().unwrap()
    }
    // The last field: whether the refusal also stops USDC -> USDS.
    let cases: [(&str, Refusal, bool); 15] = [
        ("store paused", |s| s.store_paused = true, true),
        ("not reviewed", |s| s.impl_reviewed = false, true),
        ("delisted", |s| s.tokens[1].listed = false, true),
        ("deposit paused", |s| s.tokens[1].deposit_paused = true, false),
        ("hub paused", |s| s.hub_paused = true, true),
        ("no feed", |s| s.tokens[1].feed = None, false),
        ("stale", |s| feed(s).updated_at = U256::from(NOW - 90_001), false),
        ("future", |s| feed(s).updated_at = U256::from(NOW + 1), false),
        ("off peg", |s| feed(s).answer = U256::from(99_400_000u64), false),
        // At a 100% tolerance the band starts at 0, so only the sign check refuses a zero answer.
        // A negative answer cannot be isolated: with the sign bit set it is past any band.
        (
            "zero answer",
            |s| {
                s.peg_tolerance = U256::from(10_000u32);
                feed(s).answer = U256::ZERO;
            },
            false,
        ),
        // Answered after the round, so only the uint80 check refuses it. Its `round_id` half
        // cannot be isolated, as in `PegLib.canInflow`: a round id past uint80 is either answered
        // before the round (the stale check) or answered past uint80 too (this case).
        (
            "answered in round past uint80",
            |s| feed(s).answered_in_round = U256::from(1u8) << 80,
            false,
        ),
        ("answered before the round", |s| feed(s).answered_in_round = U256::from(6u8), false),
        ("more than 18 decimals", |s| feed(s).decimals = U256::from(19u8), false),
        ("peg tolerance overflows", |s| s.peg_tolerance = U256::MAX, true),
        ("peg tolerance past 100%", |s| s.peg_tolerance = U256::from(10_001u32), true),
    ];
    for (name, refuse, both) in cases {
        let mut state = hub_pair(100 * UNIT6, 100 * UNIT6);
        refuse(&mut state);
        assert_eq!(limits(&state, &usds(), &usdc()), (BigUint::ZERO, BigUint::ZERO), "{name}");
        assert!(out(&state, 10u128.pow(18), &usds(), &usdc()).is_err(), "{name}");
        assert_eq!(limits(&state, &usdc(), &usds()).1 == BigUint::ZERO, both, "{name}");
        // USDC priced in USDS is the refused trade USDS -> USDC; USDS priced in USDC is
        // USDC -> USDS, refused only when both directions are.
        assert!(
            state
                .spot_price(&usdc(), &usds())
                .is_err(),
            "{name}"
        );
        assert_eq!(
            state
                .spot_price(&usds(), &usdc())
                .is_err(),
            both,
            "{name}"
        );
    }
}

#[test]
fn peg_band_edges_are_inside() {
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
fn only_the_offered_asset_is_gated() {
    let mut state = hub_pair(100 * UNIT6, 100 * UNIT6);
    state.tokens[0].feed = None;
    // Selling USDS for USDC checks only USDS.
    assert!(out(&state, 10u128.pow(18), &usds(), &usdc()).is_ok());
    assert!(out(&state, UNIT6 as u128, &usdc(), &usds()).is_err());
}

#[test]
fn winding_down_spoke_blocks_spoke_to_hub_only() {
    let mut state = spoke_pair(100 * UNIT6, 100 * UNIT6, 100 * UNIT6, 0);
    state.spoke.as_mut().unwrap().status = 1;
    assert_eq!(limits(&state, &usdg(), &usdc()), (BigUint::ZERO, BigUint::ZERO));
    assert_eq!(limits(&state, &usdc(), &usdg()).1, BigUint::from(100 * UNIT6));
    state.spoke.as_mut().unwrap().paused = true;
    assert_eq!(limits(&state, &usdc(), &usdg()), (BigUint::ZERO, BigUint::ZERO));
}

#[test]
fn spoke_to_hub_keeps_the_minimum_dlrs_reserve() {
    let state = spoke_pair(100 * UNIT6, 0, 30 * UNIT6, 10 * UNIT6);
    assert_eq!(limits(&state, &usdg(), &usdc()).1, BigUint::from(20 * UNIT6));
    let next = new_state(&state, 20 * UNIT6 as u128, &usdg(), &usdc());
    let spoke = next.spoke.unwrap();
    assert_eq!(spoke.dlrs_reserve, U256::from(10 * UNIT6));
    assert_eq!(next.tokens[0].reserve, U256::from(80 * UNIT6));
    assert_eq!(next.tokens[1].reserve, U256::from(20 * UNIT6));
}

#[test]
fn hub_to_spoke_grows_the_dlrs_reserve() {
    let state = spoke_pair(0, 50 * UNIT6, 0, 0);
    let next = new_state(&state, 50 * UNIT6 as u128, &usdc(), &usdg());
    assert_eq!(next.spoke.unwrap().dlrs_reserve, U256::from(50 * UNIT6));
    assert_eq!(next.tokens[0].reserve, U256::from(50 * UNIT6));
    assert_eq!(next.tokens[1].reserve, U256::ZERO);
}

#[test]
fn opposite_queue_raises_the_limit_and_is_consumed() {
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
fn same_direction_queue_settles_before_the_swapper() {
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
fn a_position_larger_than_the_reserve_blocks_reserves() {
    let mut state = hub_pair(100 * UNIT6, 0);
    enqueue(&mut state, 1, &[2], &[150 * UNIT6]);
    assert_eq!(limits(&state, &usds(), &usdc()), (BigUint::ZERO, BigUint::ZERO));
}

#[test]
fn more_than_eight_queued_positions_block_reserves() {
    let mut state = hub_pair(100 * UNIT6, 0);
    let ids: Vec<u64> = (1..=9).collect();
    enqueue(&mut state, 1, &ids, &[UNIT6; 9]);
    assert_eq!(limits(&state, &usds(), &usdc()), (BigUint::ZERO, BigUint::ZERO));
    let mut state = hub_pair(100 * UNIT6, 0);
    enqueue(&mut state, 1, &ids[..8], &[UNIT6; 8]);
    assert_eq!(limits(&state, &usds(), &usdc()).1, BigUint::from(92 * UNIT6));
}

#[test]
fn opposite_queue_alone_fills_while_the_same_line_blocks() {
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
fn apply_block_reports_a_feed_going_stale() {
    let mut state = hub_pair(100 * UNIT6, 100 * UNIT6);
    assert!(!state.apply_block(&BlockContext::new(1, NOW)));
    assert!(!state.apply_block(&BlockContext::new(2, NOW + 12)));
    assert!(state.apply_block(&BlockContext::new(3, NOW + 90_000)));
    assert_eq!(limits(&state, &usds(), &usdc()), (BigUint::ZERO, BigUint::ZERO));
}

fn bytes(value: u64) -> Bytes {
    Bytes::from(U256::from(value).to_be_bytes_vec())
}

#[test]
fn delta_transition_updates_fields_and_deletes_positions() {
    let mut state = hub_pair(0, 0);
    enqueue(&mut state, 0, &[3], &[10 * UNIT6]);
    let delta = ProtocolStateDelta {
        component_id: "hub".to_string(),
        updated_attributes: HashMap::from([
            ("t0_reserve".to_string(), bytes(5 * UNIT6)),
            ("store_paused".to_string(), bytes(1)),
            ("q01_head".to_string(), bytes(0)),
            ("q01_count".to_string(), bytes(0)),
            ("q01_depth".to_string(), bytes(0)),
            ("t1_feed_answer".to_string(), bytes(99_000_000)),
        ]),
        deleted_attributes: ["pos_3_amount".to_string(), "pos_3_next".to_string()].into(),
    };
    state
        .delta_transition(delta, &HashMap::new(), &Balances::default())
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
fn delta_transition_ignores_names_it_does_not_read() {
    // A later package release may add attributes before clients update.
    let mut state = hub_pair(100 * UNIT6, 0);
    let before = state.clone();
    let delta = ProtocolStateDelta {
        component_id: "hub".to_string(),
        updated_attributes: [
            "t0_mystery",
            "spoke_mystery",
            "t1_feed_mystery",
            "q01_tail",
            "pos_9_owner",
            "block_number",
            "new_global",
        ]
        .into_iter()
        .map(|name| (name.to_string(), bytes(1)))
        .collect(),
        deleted_attributes: Default::default(),
    };
    state
        .delta_transition(delta, &HashMap::new(), &Balances::default())
        .unwrap();
    // No spoke, feed or position appears for a name the state does not read.
    assert_eq!(state, before);
}

fn snapshot(attributes: &[(&str, u64)]) -> ComponentWithState {
    ComponentWithState {
        state: ProtocolComponentState {
            component_id: "hub".to_string(),
            attributes: attributes
                .iter()
                .map(|(k, v)| (k.to_string(), bytes(*v)))
                .collect(),
            balances: HashMap::new(),
        },
        component: ProtocolComponent {
            id: "hub".to_string(),
            // Deliberately unsorted: the decoder sorts.
            tokens: vec![Bytes::from_str(USDS).unwrap(), Bytes::from_str(USDC).unwrap()],
            ..Default::default()
        },
        component_tvl: None,
        entrypoints: Vec::new(),
    }
}

async fn decode(snapshot: ComponentWithState) -> Result<DollarStoreState, String> {
    DollarStoreState::try_from_with_header(
        snapshot,
        BlockHeader { timestamp: NOW, ..Default::default() },
        &HashMap::new(),
        &HashMap::new(),
        &Default::default(),
    )
    .await
    .map_err(|e| e.to_string())
}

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
async fn decodes_a_snapshot_into_a_quoting_state() {
    let state = decode(snapshot(&hub_attributes()))
        .await
        .unwrap();
    assert_eq!(state.tokens[0].address, Bytes::from_str(USDC).unwrap());
    assert_eq!(state.timestamp, NOW);
    assert_eq!(limits(&state, &usds(), &usdc()).1, BigUint::from(100 * UNIT6));
}

#[tokio::test]
async fn decoding_needs_the_core_attributes() {
    for missing in ["impl_reviewed", "store_paused", "t0_scaling", "t1_listed", "q10_depth"] {
        let attributes: Vec<_> = hub_attributes()
            .into_iter()
            .filter(|(k, _)| *k != missing)
            .collect();
        assert!(
            decode(snapshot(&attributes))
                .await
                .is_err(),
            "{missing}"
        );
    }
}

#[test]
fn delta_transition_accepts_the_block_the_stream_decoder_adds() {
    // The decoder adds both to every delta as 8-byte big-endian integers.
    let mut state = hub_pair(0, 0);
    let delta = ProtocolStateDelta {
        component_id: "hub".to_string(),
        updated_attributes: HashMap::from([
            ("block_number".to_string(), Bytes::from(24_000_000u64.to_be_bytes().to_vec())),
            ("block_timestamp".to_string(), Bytes::from((NOW + 24).to_be_bytes().to_vec())),
            ("t0_reserve".to_string(), bytes(5 * UNIT6)),
        ]),
        deleted_attributes: Default::default(),
    };
    state
        .delta_transition(delta, &HashMap::new(), &Balances::default())
        .unwrap();
    assert_eq!(state.timestamp, NOW + 24);
    assert_eq!(state.tokens[0].reserve, U256::from(5 * UNIT6));
    // An older block's time does not move the clock back.
    let delta = ProtocolStateDelta {
        component_id: "hub".to_string(),
        updated_attributes: HashMap::from([(
            "block_timestamp".to_string(),
            Bytes::from(NOW.to_be_bytes().to_vec()),
        )]),
        deleted_attributes: Default::default(),
    };
    state
        .delta_transition(delta, &HashMap::new(), &Balances::default())
        .unwrap();
    assert_eq!(state.timestamp, NOW + 24);
}

#[test]
fn tychos_paused_attribute_stops_the_pair() {
    let mut state = hub_pair(100 * UNIT6, 100 * UNIT6);
    let delta = |updated: Vec<(&str, Bytes)>, deleted: Vec<&str>| ProtocolStateDelta {
        component_id: "hub".to_string(),
        updated_attributes: updated
            .into_iter()
            .map(|(k, v)| (k.to_string(), v))
            .collect(),
        deleted_attributes: deleted
            .into_iter()
            .map(String::from)
            .collect(),
    };
    state
        .delta_transition(
            delta(vec![("paused", Bytes::from(vec![1u8]))], vec![]),
            &HashMap::new(),
            &Balances::default(),
        )
        .unwrap();
    assert_eq!(limits(&state, &usds(), &usdc()), (BigUint::ZERO, BigUint::ZERO));
    assert!(state
        .spot_price(&usdc(), &usds())
        .is_err());
    state
        .delta_transition(delta(vec![], vec!["paused"]), &HashMap::new(), &Balances::default())
        .unwrap();
    assert_eq!(limits(&state, &usds(), &usdc()).1, BigUint::from(100 * UNIT6));
}

#[test]
fn a_value_longer_than_a_word_is_a_decode_error() {
    let mut state = hub_pair(0, 0);
    let delta = ProtocolStateDelta {
        component_id: "hub".to_string(),
        updated_attributes: HashMap::from([("t0_reserve".to_string(), Bytes::from(vec![1u8; 33]))]),
        deleted_attributes: Default::default(),
    };
    assert!(state
        .delta_transition(delta, &HashMap::new(), &Balances::default())
        .is_err());
}

#[test]
fn queue_totals_that_miss_a_position_fail_instead_of_wrapping() {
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
fn a_listed_asset_without_a_scaling_factor_is_a_broken_state() {
    let mut state = hub_pair(100 * UNIT6, 100 * UNIT6);
    state.tokens[1].scaling = U256::ZERO;
    assert!(matches!(
        state.get_amount_out(BigUint::from(10u128.pow(18)), &usds(), &usdc()),
        Err(SimulationError::FatalError(_))
    ));
}

#[test]
fn a_trade_limit_price_takes_whole_units_at_the_flat_price() {
    let state = hub_pair(100 * UNIT6, 0);
    let swap = |limit: Price| {
        state
            .query_pool_swap(&QueryPoolSwapParams::new(
                usds(),
                usdc(),
                SwapConstraint::TradeLimitPrice {
                    limit,
                    tolerance: 0.0,
                    min_amount_in: None,
                    max_amount_in: None,
                },
            ))
            .unwrap()
    };
    // A limit of exactly 1 USDC per USDS: the whole limit, priced at exactly 1.
    let at_par = swap(Price::new(BigUint::from(UNIT6), BigUint::from(10u128.pow(18))));
    assert_eq!(at_par.amount_in(), &BigUint::from(100u128 * 10u128.pow(18)));
    assert_eq!(at_par.amount_out(), &BigUint::from(100 * UNIT6));
    // A limit above 1 cannot be met.
    let above = swap(Price::new(BigUint::from(UNIT6 + 1), BigUint::from(10u128.pow(18))));
    assert_eq!(above.amount_in(), &BigUint::ZERO);
}

#[tokio::test]
async fn a_spoke_pair_needs_its_spoke_pool() {
    let mut attributes = hub_attributes();
    for (name, value) in attributes.iter_mut() {
        if *name == "t1_pool_id" {
            *value = 1;
        }
    }
    assert!(decode(snapshot(&attributes))
        .await
        .is_err());
    attributes.extend([
        ("spoke_paused", 0),
        ("spoke_status", 0),
        ("spoke_dlrs_reserve", 0),
        ("spoke_min_dlrs_reserve", 0),
    ]);
    assert!(decode(snapshot(&attributes))
        .await
        .is_ok());
}

#[test]
fn exactly_eight_queued_positions_settle_and_the_swap_fills() {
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
async fn a_value_longer_than_a_word_in_a_snapshot_is_an_error() {
    let mut snap = snapshot(&hub_attributes());
    snap.state
        .attributes
        .insert("t0_pool_id".to_string(), Bytes::from(vec![1u8; 33]));
    assert!(decode(snap).await.is_err());
}

#[test]
fn an_unread_name_with_a_long_value_is_ignored() {
    let mut state = hub_pair(0, 0);
    let delta = ProtocolStateDelta {
        component_id: "hub".to_string(),
        updated_attributes: HashMap::from([(
            "future_blob".to_string(),
            Bytes::from(vec![1u8; 64]),
        )]),
        deleted_attributes: Default::default(),
    };
    assert!(state
        .delta_transition(delta, &HashMap::new(), &Balances::default())
        .is_ok());
}

#[test]
fn spoke_to_spoke_and_an_unindexed_spoke_are_refused() {
    // USDC in another spoke pool than USDG: the store routes no spoke to spoke pair.
    let mut state = spoke_pair(100 * UNIT6, 100 * UNIT6, 100 * UNIT6, 0);
    state.tokens[0].pool_id = 2;
    for (sell, buy) in [(usdc(), usdg()), (usdg(), usdc())] {
        assert_eq!(limits(&state, &sell, &buy), (BigUint::ZERO, BigUint::ZERO));
        assert!(out(&state, UNIT6 as u128, &sell, &buy).is_err());
        assert!(state.spot_price(&buy, &sell).is_err());
    }
    // A spoke asset without its spoke pool's state.
    let mut state = spoke_pair(100 * UNIT6, 100 * UNIT6, 100 * UNIT6, 0);
    state.spoke = None;
    assert_eq!(limits(&state, &usdc(), &usdg()), (BigUint::ZERO, BigUint::ZERO));
    assert!(out(&state, UNIT6 as u128, &usdc(), &usdg()).is_err());
}

#[test]
fn spot_price_follows_the_direction_it_prices() {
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
fn each_settled_position_adds_its_gas() {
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
/// checks the gas in `assets/gas.json` against the chain, so the constants must equal it.
#[test]
fn gas_constants_match_the_gas_file() {
    #[derive(serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct GasFile {
        swap_gas: u64,
        settle_gas: u64,
    }
    let file: GasFile = serde_json::from_str(include_str!("assets/gas.json")).unwrap();
    assert_eq!(file.swap_gas, SWAP_GAS, "swap_gas in assets/gas.json");
    assert_eq!(file.settle_gas, SETTLE_GAS, "settle_gas in assets/gas.json");
}

#[test]
fn a_limit_price_one_part_in_10_pow_20_above_par_is_refused() {
    // f64 cannot tell this limit from 1, so the comparison must be exact.
    let state = hub_pair(100 * UNIT6, 0);
    let scale = BigUint::from(10u8).pow(20);
    let limit =
        Price::new(BigUint::from(UNIT6) * &scale + 1u8, BigUint::from(10u128.pow(18)) * &scale);
    let swap = state
        .query_pool_swap(&QueryPoolSwapParams::new(
            usds(),
            usdc(),
            SwapConstraint::TradeLimitPrice {
                limit,
                tolerance: 0.0,
                min_amount_in: None,
                max_amount_in: None,
            },
        ))
        .unwrap();
    assert_eq!(swap.amount_in(), &BigUint::ZERO);
}

#[tokio::test]
async fn deleted_round_and_spoke_attributes_match_a_snapshot_without_them() {
    // A pair whose USDS round and spoke pool attributes are deleted (as when its spoke asset is
    // relisted in the hub), against a snapshot that never had them.
    let mut attributes = hub_attributes();
    attributes.extend([
        ("spoke_paused", 0),
        ("spoke_status", 0),
        ("spoke_dlrs_reserve", 0),
        ("spoke_min_dlrs_reserve", 0),
    ]);
    let mut from_deltas = decode(snapshot(&attributes))
        .await
        .unwrap();
    let deleted: Vec<String> = attributes
        .iter()
        .map(|(name, _)| name.to_string())
        .filter(|name| name.starts_with("t1_feed_") || name.starts_with("spoke_"))
        .collect();
    from_deltas
        .delta_transition(
            ProtocolStateDelta {
                component_id: "hub".to_string(),
                updated_attributes: HashMap::new(),
                deleted_attributes: deleted.iter().cloned().collect(),
            },
            &HashMap::new(),
            &Balances::default(),
        )
        .unwrap();
    let kept: Vec<_> = attributes
        .into_iter()
        .filter(|(name, _)| !deleted.iter().any(|d| d == name))
        .collect();
    let from_snapshot = decode(snapshot(&kept)).await.unwrap();
    assert!(from_deltas.tokens[1].feed.is_none());
    assert!(from_deltas.spoke.is_none());
    assert_eq!(from_deltas, from_snapshot);
}
