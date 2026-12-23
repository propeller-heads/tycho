//! The USDT/USDC `DualYieldHook` pool on BSC, decoded from the attributes the indexer publishes
//! for it and quoted against `CLQuoter.quoteExactInputSingle`
//! (`0xd0737C9762912dD34c3271197E362Aa736Df0926`) at block 140992889.
use std::{collections::HashMap, str::FromStr};

use chrono::DateTime;
use num_bigint::BigUint;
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
        protocol_sim::{Balances, ProtocolSim},
    },
    Bytes,
};

use crate::{
    evm::protocol::uniswap_v4::{
        hooks::hook_handler_creator::initialize_hook_handlers, state::UniswapV4State,
    },
    protocol::models::{DecoderContext, TryFromWithBlock},
};

const HOOK: &str = "0x8BE8c1eE2a0A401e89d681c4Db05DA60e49F2BAC";
const USDT: &str = "0x55d398326f99059fF775485246999027B3197955";
const USDC: &str = "0x8AC76a51cc950d9822D68b83fE1Ad97B32Cd580d";
/// The pool's only bucket at block 140992889: `[-16, 4)`.
const BUCKET_L: u128 = 214_000_000_000_000_000_000_000_000;
/// `getSlot0` at that block: tick -11.
const SQRT_PRICE: u128 = 79_186_876_085_650_333_971_940_590_616;

fn token(address: &str, symbol: &str) -> Token {
    Token::new(&Bytes::from_str(address).unwrap(), symbol, 18, 0, &[Some(10_000)], Chain::Bsc, 100)
}

fn usdt() -> Token {
    token(USDT, "USDT")
}

fn usdc() -> Token {
    token(USDC, "USDC")
}

fn snapshot(paused: bool) -> ComponentWithState {
    let static_attributes = HashMap::from([
        ("key_lp_fee".to_string(), Bytes::from(vec![0x01])),
        ("tick_spacing".to_string(), Bytes::from(vec![0x01])),
        ("hooks".to_string(), Bytes::from_str(HOOK).unwrap()),
    ]);
    let liquidity = i128::try_from(BUCKET_L).unwrap();
    let mut attributes = HashMap::from([
        ("liquidity".to_string(), Bytes::from(BUCKET_L.to_be_bytes().to_vec())),
        // Minimal two's complement, as the indexer writes it with `to_signed_bytes_be`.
        ("tick".to_string(), Bytes::from(vec![0xf5])),
        ("sqrt_price_x96".to_string(), Bytes::from(SQRT_PRICE.to_be_bytes().to_vec())),
        ("protocol_fees/zero2one".to_string(), Bytes::from(vec![0x00])),
        ("protocol_fees/one2zero".to_string(), Bytes::from(vec![0x00])),
        ("ticks/-16/net-liquidity".to_string(), Bytes::from(liquidity.to_be_bytes().to_vec())),
        ("ticks/4/net-liquidity".to_string(), Bytes::from((-liquidity).to_be_bytes().to_vec())),
    ]);
    if paused {
        attributes.insert("paused".to_string(), Bytes::from(vec![0x01]));
    }
    ComponentWithState {
        state: ProtocolComponentState {
            component_id: "0xaa9f3a8807a34484c456ed157e5258ab6b9b4d371e77087172105a32e7f2bba8"
                .to_string(),
            attributes,
            balances: HashMap::new(),
        },
        component: ProtocolComponent {
            id: "0xaa9f3a8807a34484c456ed157e5258ab6b9b4d371e77087172105a32e7f2bba8".to_string(),
            protocol_system: "pancakeswap_infinity_cl_hooks".to_string(),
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

async fn decode(paused: bool) -> UniswapV4State {
    initialize_hook_handlers().expect("hook handler registration should succeed");
    let tokens = HashMap::from([(usdt().address, usdt()), (usdc().address, usdc())]);
    UniswapV4State::try_from_with_header(
        snapshot(paused),
        BlockHeader::default(),
        &HashMap::default(),
        &tokens,
        &DecoderContext::new().chain(Chain::Bsc),
    )
    .await
    .expect("a DualYieldHook pool decodes on BSC")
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

/// Quotes match `CLQuoter` to the unit, and a swap the quoter reverts on (`PriceOutsideTable`)
/// is refused.
#[tokio::test]
async fn quotes_match_the_chain() {
    let state = decode(false).await;
    let cases = [
        (units(1_000), true, Some("998952391048461074373")),
        (units(100_000), true, None),
        (units(1_000), false, Some("1001037349987554256649")),
        (units(100_000), false, Some("100057422880806825869143")),
        (units(1_000_000), false, None),
    ];
    for (amount_in, zero_for_one, expected) in cases {
        let quoted = amount_out(&state, amount_in.clone(), zero_for_one);
        match expected {
            Some(expected) => assert_eq!(
                quoted.unwrap(),
                BigUint::from_str(expected).unwrap(),
                "{amount_in} zero_for_one={zero_for_one}"
            ),
            None => assert!(
                matches!(quoted, Err(SimulationError::InvalidInput(..))),
                "{amount_in} zero_for_one={zero_for_one}: {quoted:?}"
            ),
        }
    }
}

/// The limits are the edge of what the hook accepts: the maximum quotes, one unit more does not.
#[tokio::test]
async fn limits_are_the_table_edges() {
    let state = decode(false).await;
    for (zero_for_one, (sell, buy)) in [(true, (usdt(), usdc())), (false, (usdc(), usdt()))] {
        let (max_in, max_out) = state
            .get_limits(sell.address, buy.address)
            .unwrap();
        assert!(max_in > BigUint::ZERO, "zero_for_one={zero_for_one}");
        assert_eq!(amount_out(&state, max_in.clone(), zero_for_one).unwrap(), max_out);
        assert!(
            amount_out(&state, max_in + 1u32, zero_for_one).is_err(),
            "one unit past the limit must be refused, zero_for_one={zero_for_one}"
        );
    }
}

/// A paused pool trades nothing; deleting `paused` reopens it.
#[tokio::test]
async fn pause_closes_and_reopens_the_pool() {
    let mut state = decode(true).await;
    assert_eq!(
        state
            .get_limits(usdt().address, usdc().address)
            .unwrap(),
        (BigUint::ZERO, BigUint::ZERO)
    );
    assert!(amount_out(&state, units(1), true).is_err());

    let delta = ProtocolStateDelta {
        component_id: "0xaa".to_string(),
        updated_attributes: HashMap::new(),
        deleted_attributes: ["paused".to_string()].into(),
    };
    state
        .delta_transition(delta, &HashMap::new(), &Balances::default())
        .unwrap();
    assert!(amount_out(&state, units(1), true).is_ok());
}

/// Moving the table's upper edge moves the limit with it.
#[tokio::test]
async fn reconfigured_table_moves_the_edge() {
    let mut state = decode(false).await;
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
    assert!(amount_out(&state, after, false).is_ok());
}

/// A quote carries both callbacks' measured gas on top of the pool's own swap.
#[tokio::test]
async fn gas_includes_both_callbacks() {
    use crate::evm::protocol::uniswap_v4::hooks::pancakeswap_dual_yield::hook_handler::{
        DUAL_YIELD_AFTER_SWAP_GAS, DUAL_YIELD_BEFORE_SWAP_GAS,
    };
    let state = decode(false).await;
    let quote = state
        .get_amount_out(units(1_000), &usdt(), &usdc())
        .unwrap();
    let callbacks = BigUint::from(DUAL_YIELD_BEFORE_SWAP_GAS + DUAL_YIELD_AFTER_SWAP_GAS);
    assert!(quote.gas > callbacks, "{} <= {callbacks}", quote.gas);
    assert!(quote.gas < callbacks + BigUint::from(300_000u32), "{}", quote.gas);
}
