use std::collections::{HashMap, HashSet};

use lunarbase_v2_math::U256;
use tycho_client::feed::{synchronizer::ComponentWithState, BlockHeader};
use tycho_common::{
    dto::{ProtocolComponent, ProtocolStateDelta, ResponseProtocolState},
    models::{token::Token, Chain},
    simulation::protocol_sim::{Balances, BlockContext, ProtocolSim},
    Bytes,
};

use super::{decoder::Wire, LunarBaseV2State, PROTOCOL_SYSTEM};
use crate::protocol::models::{DecoderContext, TryFromWithBlock};

fn token(address: [u8; 20]) -> Token {
    Token::new(&Bytes::from(address.to_vec()), "token", 18, 100, &[Some(100_000)], Chain::Bsc, 100)
}

// BSC local funded fork, Core v5, registered caller, block 139489029.
// Inputs and exact outputs were captured from Core (including partner markup).
fn fixture() -> Wire {
    Wire {
        core: hex::decode("00008a130e1a6b9195c17818cacf5d9990aa1b99")
            .unwrap()
            .try_into()
            .unwrap(),
        base: [0; 20],
        cash: hex::decode("55d398326f99059ff775485246999027b3197955")
            .unwrap()
            .try_into()
            .unwrap(),
        lane_id: 0,
        block_number: 139489029,
        timestamp: 1797337502,
        attributes: serde_json::from_str(include_str!("fork.json")).unwrap(),
    }
}

fn change(state: &mut LunarBaseV2State, name: &str, value: &[u8]) -> bool {
    state
        .delta_transition(
            ProtocolStateDelta {
                component_id: format!(
                    "0x{}{:016x}",
                    hex::encode(state.wire.core),
                    state.wire.lane_id
                ),
                updated_attributes: HashMap::from([(name.into(), Bytes::from(value.to_vec()))]),
                deleted_attributes: HashSet::new(),
            },
            &HashMap::new(),
            &Balances::default(),
        )
        .is_ok()
}

#[test]
fn fork_bid_ask_and_post_swap_ledger() {
    let state = LunarBaseV2State::try_from(fixture()).unwrap();
    let (base, cash) = (token(state.wire.base), token(state.wire.cash));
    let bid = state
        .get_amount_out(10_000_000_000_000_000u64.into(), &base, &cash)
        .unwrap();
    assert_eq!(bid.amount, 5_352_954_005_840_000_000u64.into());
    let next = bid
        .new_state
        .as_any()
        .downcast_ref::<LunarBaseV2State>()
        .unwrap();
    let s = &next.snapshot;
    assert_eq!(s.cash.treasury_fees, 16_334_351_832_000_000);
    assert_eq!(s.cash.partner_fees, 81_346_697_432_000_000);
    assert_eq!(s.cash_partner.cumulative_fees, s.cash.partner_fees);
    assert_eq!(s.base.balance, state.snapshot.base.balance + U256::from(10_000_000_000_000_000u64));
    assert_eq!(state.snapshot.cash.partner_fees, 0);
    let restored: LunarBaseV2State =
        serde_json::from_str(&serde_json::to_string(next).unwrap()).unwrap();
    assert_eq!(&restored, next);
    let ask = state
        .get_amount_out(5_000_000_000_000_000_000u64.into(), &cash, &base)
        .unwrap();
    assert_eq!(ask.amount, 7_073_506_658_387_244u64.into());
}

#[test]
fn exact_limits_are_executable_and_maximal() {
    let state = LunarBaseV2State::try_from(fixture()).unwrap();
    let (base, cash) = (token(state.wire.base), token(state.wire.cash));
    for (sell, buy) in [(&base, &cash), (&cash, &base)] {
        let (input, output) = state
            .get_limits(sell.address.clone(), buy.address.clone())
            .unwrap();
        assert!(state.spot_price(sell, buy).unwrap() > 0.0);
        assert_eq!(
            state
                .get_amount_out(input.clone(), sell, buy)
                .unwrap()
                .amount,
            output
        );
        assert!(state
            .get_amount_out(input + 1u32, sell, buy)
            .is_err());
        assert!(state
            .get_amount_out(0u32.into(), sell, buy)
            .is_err());
    }
    assert!(state
        .get_limits(cash.address.clone(), cash.address.clone())
        .is_err());
}

#[test]
fn state_changes_are_atomic_and_guards_fail_closed() {
    let mut state = LunarBaseV2State::try_from(fixture()).unwrap();
    let (base, cash) = (token(state.wire.base), token(state.wire.cash));
    let original = state.clone();
    assert!(!change(&mut state, "base_balance", &[0; 33]));
    assert!(!change(&mut state, "lane_paused", &[2]));
    assert!(change(&mut state, "unknown_future_key", &[1]));
    assert_eq!(original, state);
    for key in ["core_paused", "lane_paused", "unsupported_policy"] {
        assert!(change(&mut state, key, &[1]));
        assert_eq!(
            state
                .get_limits(cash.address.clone(), base.address.clone())
                .unwrap(),
            (0u32.into(), 0u32.into())
        );
        assert!(state
            .get_amount_out(10_000u32.into(), &base, &cash)
            .is_err());
        assert!(state.spot_price(&cash, &base).is_err());
        assert!(change(&mut state, key, &[0]));
    }
    let end = state
        .snapshot
        .oracle
        .valid_through_block
        .unwrap();
    state.apply_block(&BlockContext::new(end, state.wire.timestamp));
    assert!(state.spot_price(&base, &cash).is_ok());
    assert!(state.apply_block(&BlockContext::new(end + 1, state.wire.timestamp)));
    assert!(state.spot_price(&base, &cash).is_err());
    assert!(state.apply_block(&BlockContext::new(end, state.wire.timestamp)));
    assert!(state.spot_price(&base, &cash).is_ok());
}

#[test]
fn odd_lane_has_its_own_expiry_and_sentinel() {
    let mut wire = fixture();
    wire.lane_id = 1;
    let pair = U256::from_be_slice(wire.attributes["quote_pair"].as_ref());
    for age in [1u64, 255] {
        let mask: U256 = U256::from(255u64) << 248;
        let updated: U256 = (pair & !mask) | (U256::from(age) << 248);
        wire.attributes
            .insert("quote_pair".into(), Bytes::from(updated.to_be_bytes::<32>().to_vec()));
        let state = LunarBaseV2State::try_from(wire.clone()).unwrap();
        assert_eq!(
            state
                .snapshot
                .oracle
                .valid_through_block,
            (age != 255).then_some(139489038)
        );
    }
}

#[tokio::test]
async fn decode_checks_static_identity_independent_of_token_order() {
    let w = fixture();
    let id = format!("0x{}{:016x}", hex::encode(w.core), w.lane_id);
    let component = ProtocolComponent {
        id: id.clone(),
        protocol_system: PROTOCOL_SYSTEM.into(),
        chain: Chain::Bsc.into(),
        tokens: vec![Bytes::from(w.cash.to_vec()), Bytes::from(w.base.to_vec())],
        static_attributes: HashMap::from([
            ("core".into(), Bytes::from(w.core.to_vec())),
            ("lane_id".into(), Bytes::from(w.lane_id.to_be_bytes().to_vec())),
            ("cash".into(), Bytes::from(w.cash.to_vec())),
            ("base".into(), Bytes::from(w.base.to_vec())),
        ]),
        ..Default::default()
    };
    let mut snapshot = ComponentWithState {
        state: ResponseProtocolState {
            component_id: id,
            attributes: w.attributes.clone(),
            balances: HashMap::new(),
        }
        .into(),
        component: component.into(),
        component_tvl: None,
        entrypoints: vec![],
    };
    for valid in [true, false] {
        let state = LunarBaseV2State::try_from_with_header(
            snapshot.clone(),
            BlockHeader { number: w.block_number, timestamp: w.timestamp, ..Default::default() },
            &HashMap::new(),
            &HashMap::new(),
            &DecoderContext::new(),
        )
        .await;
        assert_eq!(state.is_ok(), valid);
        snapshot.component.id.push('0');
    }
}

#[test]
fn shared_core_carries_cash_across_lanes_and_rejects_mixed_blocks() {
    let a = LunarBaseV2State::try_from(fixture()).unwrap();
    let mut wire = fixture();
    wire.lane_id = 1;
    wire.base = [2; 20];
    let mut b = LunarBaseV2State::try_from(wire).unwrap();
    let mut core = a.shared_core(&[&b]).unwrap();
    let fill = core
        .swap_exact_in(
            U256::from(10_000_000_000_000_000u64),
            a.wire.base.into(),
            a.wire.cash.into(),
        )
        .unwrap();
    let sibling = core
        .get_lane(b.wire.base.into())
        .unwrap();
    assert_eq!(sibling.snapshot().cash.balance, b.snapshot.cash.balance - fill.amount_out);
    assert_eq!(sibling.snapshot().cash.partner_fees, 81_346_697_432_000_000);
    assert!(a.shared_core(&[&a]).is_err());
    b.apply_block(&BlockContext::new(b.wire.block_number + 1, b.wire.timestamp));
    assert!(a.shared_core(&[&b]).is_err());
}

// Captured on a locally funded fork at block 139502385. The attributes
// are the indexer's EntityChanges, and each bid/ask pair is [amountIn,
// Core.quoteExactIn(amountIn, tokenIn, tokenOut)] from the BSC Tycho router.
#[tokio::test]
async fn projected_fork_matches_core_in_all_six_directions() {
    let data: serde_json::Value = serde_json::from_str(include_str!("projected.json")).unwrap();
    let mut count = 0;
    for component in data["components"].as_array().unwrap() {
        let id = component["id"]
            .as_str()
            .unwrap()
            .to_owned();
        let statics: HashMap<String, Bytes> =
            serde_json::from_value(component["static_attributes"].clone()).unwrap();
        let snapshot = ComponentWithState {
            component: ProtocolComponent {
                id: id.clone(),
                protocol_system: PROTOCOL_SYSTEM.into(),
                chain: Chain::Bsc.into(),
                tokens: vec![statics["base"].clone(), statics["cash"].clone()],
                static_attributes: statics,
                ..Default::default()
            }
            .into(),
            state: ResponseProtocolState {
                component_id: id,
                attributes: serde_json::from_value(component["attributes"].clone()).unwrap(),
                balances: HashMap::new(),
            }
            .into(),
            component_tvl: None,
            entrypoints: vec![],
        };
        let state = LunarBaseV2State::try_from_with_header(
            snapshot,
            BlockHeader {
                number: data["number"].as_u64().unwrap(),
                timestamp: data["timestamp"].as_u64().unwrap(),
                ..Default::default()
            },
            &HashMap::new(),
            &HashMap::new(),
            &DecoderContext::new(),
        )
        .await
        .unwrap();
        let (base, cash) = (token(state.wire.base), token(state.wire.cash));
        for (name, sell, buy) in [("bid", &base, &cash), ("ask", &cash, &base)] {
            let input = component[name][0]
                .as_str()
                .unwrap()
                .parse()
                .unwrap();
            let out = state
                .get_amount_out(input, sell, buy)
                .unwrap();
            assert_eq!(out.amount.to_string(), component[name][1].as_str().unwrap());
            let (max, output) = state
                .get_limits(sell.address.clone(), buy.address.clone())
                .unwrap();
            assert!(state
                .spot_price(sell, buy)
                .unwrap()
                .is_finite());
            assert_eq!(
                state
                    .get_amount_out(max.clone(), sell, buy)
                    .unwrap()
                    .amount,
                output
            );
            assert!(state
                .get_amount_out(max + 1u32, sell, buy)
                .is_err());
            count += 1;
        }
    }
    assert_eq!(count, 6);
}

#[test]
fn price_queries_fill_the_executable_bound_in_both_directions() {
    use tycho_common::simulation::protocol_sim::{Price, QueryPoolSwapParams, SwapConstraint};
    let mut state = LunarBaseV2State::try_from(fixture()).unwrap();
    let (base, cash) = (token(state.wire.base), token(state.wire.cash));
    for (sell, buy) in [(&base, &cash), (&cash, &base)] {
        let (capacity, _) = state
            .get_limits(sell.address.clone(), buy.address.clone())
            .unwrap();
        for cap in [Some(10_000_000_000_000_000u64.into()), None] {
            let expected = cap
                .clone()
                .unwrap_or_else(|| capacity.clone());
            let amount = state
                .get_amount_out(expected.clone(), sell, buy)
                .unwrap()
                .amount;
            for constraint in [
                SwapConstraint::TradeLimitPrice {
                    limit: Price::new(amount.clone(), expected.clone()),
                    tolerance: 0.0,
                    min_amount_in: None,
                    max_amount_in: cap.clone(),
                },
                SwapConstraint::PoolTargetPrice {
                    target: Price::new(1u32.into(), 1_000_000_000u32.into()),
                    tolerance: 1e-6,
                    min_amount_in: None,
                    max_amount_in: cap.clone(),
                },
            ] {
                let params = QueryPoolSwapParams::new(sell.clone(), buy.clone(), constraint);
                let result = state.query_pool_swap(&params).unwrap();
                assert_eq!(*result.amount_in(), expected);
                assert_eq!(*result.amount_out(), amount);
            }
        }
    }
    let end = state
        .snapshot
        .oracle
        .valid_through_block
        .unwrap();
    assert!(state.apply_block(&BlockContext::new(end + 1, state.wire.timestamp)));
    let params = QueryPoolSwapParams::new(
        base,
        cash,
        SwapConstraint::TradeLimitPrice {
            limit: Price::new(1u32.into(), 1u32.into()),
            tolerance: 0.0,
            min_amount_in: None,
            max_amount_in: None,
        },
    );
    assert_eq!(
        *state
            .query_pool_swap(&params)
            .unwrap()
            .amount_in(),
        num_bigint::BigUint::ZERO
    );
}
