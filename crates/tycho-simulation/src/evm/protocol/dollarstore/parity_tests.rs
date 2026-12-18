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
use std::{collections::HashMap, fs, path::PathBuf};

use alloy::primitives::U256;
use serde::Deserialize;
use tycho_common::{
    models::{token::Token, Chain},
    simulation::{errors::SimulationError, protocol_sim::ProtocolSim},
    Bytes,
};

use super::fixtures::{decode_at, snapshot_of};
use crate::evm::protocol::u256_num::u256_to_biguint;

const DATASET: &str = "tests/assets/dollarstore/quote_parity_dataset.json";

/// The dataset `fetch_quote_parity_dataset.py` writes.
#[derive(Deserialize)]
struct Dataset {
    cases: Vec<Case>,
}

#[derive(Deserialize)]
struct Case {
    name: String,
    timestamp: u64,
    pairs: Vec<Pair>,
}

#[derive(Deserialize)]
struct Pair {
    tokens: Vec<Bytes>,
    /// The package's attributes, each a `0x`-prefixed hex integer, which `U256` reads.
    attributes: HashMap<String, U256>,
    quotes: Vec<Quote>,
}

/// What `getSwapQuote(sell, buy, amount)` returned on chain; `U256` reads the decimal strings.
#[derive(Deserialize)]
struct Quote {
    sell: Bytes,
    buy: Bytes,
    amount: U256,
    quote: U256,
}

fn token(address: &Bytes) -> Token {
    Token::new(address, "T", 18, 0, &[None], Chain::Ethereum, 100)
}

#[tokio::test]
async fn test_native_quotes_match_get_swap_quote_on_chain() {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(DATASET);
    let raw = fs::read_to_string(&path).unwrap_or_else(|e| panic!("cannot read {path:?}: {e}"));
    let dataset: Dataset = serde_json::from_str(&raw).expect("dataset has the expected shape");
    let mut checked = 0;
    for case in dataset.cases {
        let name = &case.name;
        for pair in case.pairs {
            let attributes = pair
                .attributes
                .into_iter()
                .map(|(name, value)| (name, Bytes::from(value.to_be_bytes_vec())))
                .collect();
            let state = decode_at(snapshot_of(pair.tokens, attributes), case.timestamp)
                .await
                .expect("the dataset's attributes decode");
            for q in pair.quotes {
                let (sell, buy) = (token(&q.sell), token(&q.buy));
                let (amount, quote) = (q.amount, q.quote);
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
                        // A refusal, never a broken state, which is fatal: a missing position,
                        // queue totals that miss a position, a fill that disagrees with the quote,
                        // a listed asset without a scaling factor, or an amount past 256 bits.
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
