//! Replays `tests/assets/dollarstore/quote_parity_dataset.json`: mainnet pair state written as the
//! package's attributes, and what `getSwapQuote` returned on chain at the same block, for both
//! directions at a spread of amounts. Some cases run under a state override (the store or a
//! pool paused, a winding-down spoke, a stale or off-peg feed, positions queued ahead of a
//! swapper, a funded PYUSD spoke); see the script that records them,
//! `tests/assets/dollarstore/fetch_quote_parity_dataset.py`.
//!
//! - An unbounded amount: `get_limits` returns the quote as its output, and the largest input that
//!   buys it.
//! - Any other amount: where the chain quotes the whole input, `get_amount_out` returns the same
//!   amount; where it quotes less (past the limit, or below one unit), `get_amount_out` refuses
//!   with `InvalidInput` or `RecoverableError`, since `swapExactInput` reverts there.
use std::{collections::HashMap, fs, path::PathBuf, str::FromStr};

use alloy::primitives::U256;
use serde_json::Value;
use tycho_client::feed::{synchronizer::ComponentWithState, BlockHeader};
use tycho_common::{
    models::{
        protocol::{ProtocolComponent, ProtocolComponentState},
        token::Token,
        Chain,
    },
    simulation::{errors::SimulationError, protocol_sim::ProtocolSim},
    Bytes,
};

use super::state::DollarStoreState;
use crate::{evm::protocol::u256_num::u256_to_biguint, protocol::models::TryFromWithBlock};

const DATASET: &str = "tests/assets/dollarstore/quote_parity_dataset.json";

fn text<'a>(value: &'a Value, field: &str) -> &'a str {
    value[field]
        .as_str()
        .unwrap_or_else(|| panic!("`{field}` must be a string"))
}

fn uint(value: &Value, field: &str) -> U256 {
    U256::from_str(text(value, field)).unwrap()
}

fn token(address: &str) -> Token {
    Token::new(&Bytes::from_str(address).unwrap(), "T", 18, 0, &[None], Chain::Ethereum, 100)
}

async fn decode(pair: &Value, timestamp: u64) -> DollarStoreState {
    let attributes: HashMap<String, Bytes> = pair["attributes"]
        .as_object()
        .unwrap()
        .iter()
        .map(|(k, v)| {
            let hex = v.as_str().unwrap();
            let value = U256::from_str_radix(&hex[2..], 16).unwrap();
            (k.clone(), Bytes::from(value.to_be_bytes_vec()))
        })
        .collect();
    let tokens: Vec<Bytes> = pair["tokens"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| Bytes::from_str(t.as_str().unwrap()).unwrap())
        .collect();
    let snapshot = ComponentWithState {
        state: ProtocolComponentState {
            component_id: "pair".to_string(),
            attributes,
            balances: HashMap::new(),
        },
        component: ProtocolComponent { id: "pair".to_string(), tokens, ..Default::default() },
        component_tvl: None,
        entrypoints: Vec::new(),
    };
    DollarStoreState::try_from_with_header(
        snapshot,
        BlockHeader { timestamp, ..Default::default() },
        &HashMap::new(),
        &HashMap::new(),
        &Default::default(),
    )
    .await
    .expect("the dataset's attributes decode")
}

#[tokio::test]
async fn native_quotes_match_get_swap_quote_on_chain() {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(DATASET);
    let raw = fs::read_to_string(&path).unwrap_or_else(|e| panic!("cannot read {path:?}: {e}"));
    let root: Value = serde_json::from_str(&raw).expect("dataset is not valid JSON");
    let mut checked = 0;
    for case in root["cases"].as_array().unwrap() {
        let name = text(case, "name");
        let timestamp = case["timestamp"].as_u64().unwrap();
        for pair in case["pairs"].as_array().unwrap() {
            let state = decode(pair, timestamp).await;
            for q in pair["quotes"].as_array().unwrap() {
                let (sell, buy) = (token(text(q, "sell")), token(text(q, "buy")));
                let (amount, quote) = (uint(q, "amount"), uint(q, "quote"));
                let at = format!("{name}: {} -> {} for {amount}", sell.address, buy.address);
                let (offer, want) = if state.tokens[0].address == sell.address {
                    (&state.tokens[0], &state.tokens[1])
                } else {
                    (&state.tokens[1], &state.tokens[0])
                };
                if amount == U256::MAX {
                    let (max_in, max_out) = state
                        .get_limits(sell.address, buy.address)
                        .unwrap();
                    let units = quote / want.scaling.max(U256::from(1u8));
                    assert_eq!(max_out, u256_to_biguint(quote), "limit, {at}");
                    // The largest input: whole units plus the dust left with the caller.
                    let largest = if units.is_zero() {
                        U256::ZERO
                    } else {
                        units * offer.scaling + offer.scaling - U256::from(1u8)
                    };
                    assert_eq!(max_in, u256_to_biguint(largest), "limit in, {at}");
                } else {
                    let whole = amount / offer.scaling.max(U256::from(1u8)) * want.scaling;
                    let native = state.get_amount_out(u256_to_biguint(amount), &sell, &buy);
                    if !whole.is_zero() && quote == whole {
                        let out = native.unwrap_or_else(|e| panic!("{at}: {e:?}"));
                        assert_eq!(out.amount, u256_to_biguint(quote), "{at}");
                    } else {
                        assert!(quote <= whole, "{at}: the chain quoted more than the input");
                        // A refusal, never a broken state: a missing position, queue totals that
                        // miss a position or a fill that disagrees with the quote is fatal.
                        assert!(
                            matches!(
                                native,
                                Err(SimulationError::InvalidInput(..) |
                                    SimulationError::RecoverableError(..))
                            ),
                            "{at}: the chain fills only {quote}, got {native:?}"
                        );
                    }
                }
                checked += 1;
            }
        }
    }
    assert!(checked > 700, "only {checked} quotes checked");
}
