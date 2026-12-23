//! Fixtures shared by the LiquidFi tests: a pair built by hand, and a JSON-RPC node that answers
//! Multicall3 batches from a model of the venue.

use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use alloy::{
    primitives::{address, Address, U256},
    providers::{
        bindings::IMulticall3::{
            aggregate3Call, getBlockNumberCall, getCurrentBlockTimestampCall, Result as Result3,
        },
        MULTICALL3_ADDRESS,
    },
    sol_types::{SolCall, SolValue},
};
use tycho_common::{
    models::{token::Token, Chain},
    Bytes,
};

use crate::{
    book::BookFeedConfig,
    pamm::protocols::liquidfi::{
        models::{
            balanceOfCall, getPairCumulativesCall, getPairGlobalConfigCall, getSupportedPairsCall,
            pricingCall, quoteExactInputCall, vaultCall, DiscountVoucher, IVoucherQuote,
            LiquidfiSupportedChain, TokenPair,
        },
        state::LiquidfiState,
    },
    snapshot_feed::http::test_support::{spawn_http_server, MockHttpServer, MockResponse},
};

pub(super) const USDT: Address = address!("55d398326f99059ff775485246999027b3197955");
pub(super) const WBNB: Address = address!("bb4cdb9cbd36b01bd1cbaebf2de08d9173bc095c");
pub(super) const USDC: Address = address!("8ac76a51cc950d9822d68b83fe1ad97b32cd580d");
pub(super) const PRICING: Address = address!("19f45175e813338fc79e972601a0cec7182bddc8");
pub(super) const VAULT: Address = address!("8d6fcf96253cd9c828b7c5d37ebcc1e1f0d7aa5e");
/// The TychoRouter on BSC, the caller the tests' vouchers are issued to.
pub(super) const ROUTER: Address = address!("ee7ece626064bda1c6afdb8a281afe44eabd3242");
/// A discount of 1 bp in the venue's unit, which the fake venue takes off its spread as 100 ppm.
/// The unit is 2000 per bp, not the 1000 `discountMillibps` suggests: PancakeSwap's voucher
/// documentation defines it so, and the live Base grant of 100 is 0.05 bp.
pub(super) const ONE_BP: u64 = 2_000;

/// A reusable voucher's `pricingData` for `caller` selling `from` for `to`, with a placeholder
/// signature: the fake venue, like the feed, checks only the voucher's terms.
pub(super) fn pricing_data(
    caller: Address,
    (from, to): (Address, Address),
    discount: u64,
    deadline: u64,
) -> Bytes {
    let voucher = DiscountVoucher {
        caller,
        origin: Address::ZERO,
        fromToken: from,
        toToken: to,
        discountMillibps: U256::from(discount),
        nonce: U256::ZERO,
        deadline: U256::from(deadline),
    };
    Bytes::from((voucher, alloy::primitives::Bytes::from(vec![7u8; 65])).abi_encode_params())
}

/// One whole token of 18 decimals.
pub(super) const ONE: u128 = 1_000_000_000_000_000_000;

pub(super) fn bytes(address: Address) -> Bytes {
    Bytes::from(address.to_vec())
}

fn token(address: Address, symbol: &str) -> Token {
    Token::new(&bytes(address), symbol, 18, 0, &[Some(10_000)], Chain::Bsc, 100)
}

pub(super) fn usdt() -> Token {
    token(USDT, "USDT")
}

pub(super) fn wbnb() -> Token {
    token(WBNB, "WBNB")
}

pub(super) fn usdc() -> Token {
    token(USDC, "USDC")
}

pub(super) use crate::pamm::ladder::test_support::{big, ladder};

/// USDT/WBNB on BSC around 600 USDT a WBNB. USDT is the base (token0, the lower address):
/// selling 600 USDT buys 0.99 WBNB, 1,200 more buy 1.96; selling 1 WBNB buys 600 USDT, 2 more buy
/// 1,190 (595 each).
pub(super) fn usdt_wbnb_state() -> LiquidfiState {
    LiquidfiState::new(
        LiquidfiSupportedChain::Bsc,
        (138_000_000, 1_796_000_000),
        (usdt(), wbnb()),
        (
            ladder(&[(600 * ONE, 99 * ONE / 100), (1_800 * ONE, 295 * ONE / 100)]),
            ladder(&[(ONE, 600 * ONE), (3 * ONE, 1_790 * ONE)]),
        ),
    )
}

/// USDT, WBNB and USDC on BSC, with a TVL floor of `min_tvl_usd`.
pub(super) fn bsc_book_config(min_tvl_usd: f64) -> BookFeedConfig {
    let tokens = [usdt(), wbnb(), usdc()]
        .into_iter()
        .map(|token| (token.address.clone(), token))
        .collect::<HashMap<_, _>>();
    BookFeedConfig { chain: Chain::Bsc, tokens: Arc::new(tokens), min_tvl_usd }
}

pub(super) fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs()
}

/// One pair of a [`FakeVenue`]. Selling token0 pays `price.0 / price.1` token1 per token0, less a
/// spread of `base_spread` ppm that grows by up to `growth` ppm, quadratically, as the input
/// approaches the pair's capacity for the current price push. A simple price that worsens with
/// size, for the feed's tests; not the venue's own formula, which the feed does not model.
#[derive(Clone, Debug)]
pub(super) struct FakePair {
    pub token0: Address,
    pub token1: Address,
    pub price: (u128, u128),
    pub max_input: [u128; 2],
    pub cumulative: [u128; 2],
    pub base_spread: u128,
    pub growth: u128,
}

/// The venue a fake node answers for, which tests may change between polls.
#[derive(Clone, Debug)]
pub(super) struct FakeVenue {
    pub chain_id: u64,
    pub block: u64,
    pub timestamp: u64,
    pub pricing: Address,
    pub vault: Address,
    pub pairs: Vec<FakePair>,
    pub balances: HashMap<Address, u128>,
    /// Every quote reverts, as for an expired price.
    pub stale: bool,
    /// Which quotes succeed with an answer that does not decode.
    pub short_quotes: ShortQuotes,
    /// Every quote with a voucher reverts, as for a revoked one.
    pub refuses_vouchers: bool,
    /// The entry lists its pairs in the other order after every read at the latest block, as
    /// if the venue were reconfigured between any two reads.
    pub reconfigures_every_read: bool,
    /// What the node does with a block number override.
    pub overrides: Overrides,
    /// Calls with this selector revert, whatever they address.
    pub reverting: Option<[u8; 4]>,
    /// How many results short of its calls the node answers each batch.
    pub missing_results: usize,
}

/// How a fake node treats a block number override on `eth_call`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Overrides {
    Applied,
    /// Runs the call at the named block, as a node that does not support overrides may.
    Ignored,
    /// Answers with an invalid-params error, as a node that does not take the parameter does.
    Rejected,
}

/// Quotes that succeed with an answer that does not decode, as after an upgrade that changed the
/// entry's return shape.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ShortQuotes {
    None,
    All,
    /// Those selling this token.
    Selling(Address),
    /// Those with a voucher.
    WithVoucher,
}

/// One `eth_call` the fake node answered: the block it named, and the block number it was told
/// to run at, when overridden.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct FakeCall {
    pub block: String,
    pub number_override: Option<u64>,
    pub calls: usize,
}

/// What a running fake node serves and has been asked.
pub(super) struct FakeNodeHandle {
    pub server: MockHttpServer,
    pub venue: Arc<Mutex<FakeVenue>>,
    pub calls: Arc<Mutex<Vec<FakeCall>>>,
    pub chain_id_calls: Arc<Mutex<usize>>,
}

impl FakeVenue {
    /// BSC's two pairs, USDT/WBNB at 600 and USDT/USDC at par, at the current time.
    pub(super) fn bsc() -> Self {
        let pair = |token1, price, max_input| FakePair {
            token0: USDT,
            token1,
            price,
            max_input,
            cumulative: [0, 0],
            base_spread: 200,
            growth: 5_000,
        };
        FakeVenue {
            chain_id: Chain::Bsc.id(),
            block: 138_000_000,
            timestamp: now_secs(),
            pricing: PRICING,
            vault: VAULT,
            pairs: vec![
                pair(WBNB, (1, 600), [5_000 * ONE, 15 * ONE / 2]),
                pair(USDC, (1, 1), [10_000 * ONE, 10_000 * ONE]),
            ],
            balances: HashMap::from([(USDT, 30_000 * ONE), (WBNB, 50 * ONE), (USDC, 20_000 * ONE)]),
            stale: false,
            short_quotes: ShortQuotes::None,
            refuses_vouchers: false,
            reconfigures_every_read: false,
            overrides: Overrides::Applied,
            reverting: None,
            missing_results: 0,
        }
    }

    /// The output of selling `amount` of `from` for `to`, or `None` where the venue reverts: an
    /// unknown pair, a stale price, an input past the pair's capacity or an output past the
    /// vault's balance.
    pub(super) fn quote(&self, from: Address, to: Address, amount: U256) -> Option<U256> {
        self.quote_with(from, to, amount, 0)
    }

    /// [`Self::quote`] with a voucher of `discount`, which narrows the spread by `discount / 20`
    /// ppm, down to nothing.
    pub(super) fn quote_with(
        &self,
        from: Address,
        to: Address,
        amount: U256,
        discount: u64,
    ) -> Option<U256> {
        if self.stale || amount.is_zero() {
            return None;
        }
        let (pair, direction) = self.pairs.iter().find_map(|pair| {
            if (pair.token0, pair.token1) == (from, to) {
                Some((pair, 0))
            } else if (pair.token1, pair.token0) == (from, to) {
                Some((pair, 1))
            } else {
                None
            }
        })?;
        let max = U256::from(pair.max_input[direction]);
        let room = max.saturating_sub(U256::from(pair.cumulative[direction]));
        if amount > room {
            return None;
        }
        let (num, den) = if direction == 0 { pair.price } else { (pair.price.1, pair.price.0) };
        let million = U256::from(1_000_000u32);
        let used = U256::from(pair.cumulative[direction]) + amount;
        let spread =
            U256::from(pair.base_spread) + U256::from(pair.growth) * used * used / (max * max);
        let spread = spread.saturating_sub(U256::from(discount / 20));
        let gross = amount * U256::from(num) / U256::from(den);
        let output = gross * (million - spread) / million;
        let balance = U256::from(
            self.balances
                .get(&to)
                .copied()
                .unwrap_or_default(),
        );
        (output <= balance && !output.is_zero()).then_some(output)
    }

    /// The answer to one Multicall3 call at `block`, `None` for a call that reverts.
    fn answer(&self, target: Address, data: &[u8], block: u64) -> Option<Vec<u8>> {
        let selector: [u8; 4] = data.get(..4)?.try_into().ok()?;
        if self.reverting == Some(selector) {
            return None;
        }
        let multicall = MULTICALL3_ADDRESS;
        let entry = LiquidfiSupportedChain::Bsc.entry();
        match (target, selector) {
            (t, getBlockNumberCall::SELECTOR) if t == multicall => {
                Some(U256::from(block).abi_encode())
            }
            (t, getCurrentBlockTimestampCall::SELECTOR) if t == multicall => {
                Some(U256::from(self.timestamp).abi_encode())
            }
            (t, getSupportedPairsCall::SELECTOR) if t == entry => {
                let pairs: Vec<_> = self
                    .pairs
                    .iter()
                    .map(|pair| TokenPair { token0: pair.token0, token1: pair.token1 })
                    .collect();
                Some(getSupportedPairsCall::abi_encode_returns(&pairs))
            }
            (t, pricingCall::SELECTOR) if t == entry => Some(self.pricing.abi_encode()),
            (t, vaultCall::SELECTOR) if t == entry => Some(self.vault.abi_encode()),
            (t, quoteExactInputCall::SELECTOR | IVoucherQuote::quoteExactInputCall::SELECTOR)
                if t == entry && self.answers_short(selector, data) =>
            {
                Some(vec![1u8; 31])
            }
            (t, quoteExactInputCall::SELECTOR) if t == entry => {
                let call = quoteExactInputCall::abi_decode(data).ok()?;
                let output = self.quote(call.fromToken, call.toToken, call.fromAmount)?;
                Some(output.abi_encode())
            }
            (t, IVoucherQuote::quoteExactInputCall::SELECTOR) if t == entry => {
                let call = IVoucherQuote::quoteExactInputCall::abi_decode(data).ok()?;
                let (voucher, _signature) =
                    <(DiscountVoucher, alloy::primitives::Bytes)>::abi_decode_params(&call.data)
                        .ok()?;
                let for_this_swap = voucher.fromToken == call.fromToken &&
                    voucher.toToken == call.toToken &&
                    voucher.deadline >= U256::from(self.timestamp);
                if self.refuses_vouchers || !for_this_swap {
                    return None;
                }
                let discount = u64::try_from(voucher.discountMillibps).ok()?;
                let output =
                    self.quote_with(call.fromToken, call.toToken, call.fromAmount, discount)?;
                Some(output.abi_encode())
            }
            // The pricing contract answers zeros for a pair id it does not know, as on chain.
            (t, getPairGlobalConfigCall::SELECTOR) if t == self.pricing => {
                let id = getPairGlobalConfigCall::abi_decode(data)
                    .ok()?
                    .pairId;
                let [max0, max1] = self
                    .pair(id)
                    .map_or([0, 0], |pair| pair.max_input);
                Some((U256::from(max0), U256::from(max1)).abi_encode())
            }
            (t, getPairCumulativesCall::SELECTOR) if t == self.pricing => {
                let id = getPairCumulativesCall::abi_decode(data)
                    .ok()?
                    .pairId;
                let [input0, input1] = self
                    .pair(id)
                    .map_or([0, 0], |pair| pair.cumulative);
                Some((U256::from(input0), U256::from(input1)).abi_encode())
            }
            (token, balanceOfCall::SELECTOR) => {
                let call = balanceOfCall::abi_decode(data).ok()?;
                let balance = if call.account == self.vault {
                    self.balances
                        .get(&token)
                        .copied()
                        .unwrap_or_default()
                } else {
                    0
                };
                Some(U256::from(balance).abi_encode())
            }
            _ => None,
        }
    }

    /// Whether the quote `data` answers with bytes that do not decode.
    fn answers_short(&self, selector: [u8; 4], data: &[u8]) -> bool {
        match self.short_quotes {
            ShortQuotes::None => false,
            ShortQuotes::All => true,
            // The sold token is the first argument, right-aligned in the word after the selector.
            ShortQuotes::Selling(token) => data.get(16..36) == Some(token.as_slice()),
            ShortQuotes::WithVoucher => selector == IVoucherQuote::quoteExactInputCall::SELECTOR,
        }
    }

    fn pair(&self, id: U256) -> Option<&FakePair> {
        let index = usize::try_from(id)
            .ok()?
            .checked_sub(1)?;
        self.pairs.get(index)
    }

    /// Serves `eth_chainId` and Multicall3 `eth_call`s from this venue, which the handle can
    /// change between polls.
    pub(super) async fn spawn(self) -> FakeNodeHandle {
        let venue = Arc::new(Mutex::new(self));
        let calls = Arc::new(Mutex::new(Vec::new()));
        let chain_id_calls = Arc::new(Mutex::new(0usize));
        let (served_venue, served_calls, served_ids) =
            (Arc::clone(&venue), Arc::clone(&calls), Arc::clone(&chain_id_calls));
        let server = spawn_http_server(move |request| {
            let request: serde_json::Value = serde_json::from_str(&request.body).unwrap();
            let id = request["id"].clone();
            let venue = served_venue.lock().unwrap().clone();
            let result = match request["method"].as_str() {
                Some("eth_chainId") => {
                    *served_ids.lock().unwrap() += 1;
                    serde_json::json!(format!("{:#x}", venue.chain_id))
                }
                Some("eth_call") => {
                    let params = &request["params"];
                    let block = params[1]
                        .as_str()
                        .unwrap_or_default()
                        .to_string();
                    let number_override = params[3]["number"]
                        .as_str()
                        .map(|hex| u64::from_str_radix(hex.trim_start_matches("0x"), 16).unwrap());
                    let data = params[0]["input"]
                        .as_str()
                        .or_else(|| params[0]["data"].as_str())
                        .unwrap();
                    let data = alloy::primitives::hex::decode(data).unwrap();
                    let batch = aggregate3Call::abi_decode(&data).unwrap();
                    served_calls
                        .lock()
                        .unwrap()
                        .push(FakeCall { block, number_override, calls: batch.calls.len() });
                    if number_override.is_some() && venue.overrides == Overrides::Rejected {
                        let error = serde_json::json!({
                            "jsonrpc": "2.0",
                            "id": id,
                            "error": { "code": -32602, "message": "too many arguments, want at most 3" }
                        });
                        return Some(("200 OK", error.to_string()));
                    }
                    let at = match venue.overrides {
                        Overrides::Applied => number_override.unwrap_or(venue.block),
                        Overrides::Ignored | Overrides::Rejected => venue.block,
                    };
                    let mut results: Vec<Result3> = batch
                        .calls
                        .iter()
                        .map(|call| match venue.answer(call.target, &call.callData, at) {
                            Some(data) => Result3 { success: true, returnData: data.into() },
                            None => Result3 { success: false, returnData: Default::default() },
                        })
                        .collect();
                    results.truncate(
                        results
                            .len()
                            .saturating_sub(venue.missing_results),
                    );
                    if venue.reconfigures_every_read && number_override.is_none() {
                        served_venue
                            .lock()
                            .unwrap()
                            .pairs
                            .reverse();
                    }
                    let encoded = aggregate3Call::abi_encode_returns(&results);
                    serde_json::json!(format!("0x{}", alloy::primitives::hex::encode(encoded)))
                }
                method => panic!("the fake node does not serve {method:?}"),
            };
            let body = serde_json::json!({ "jsonrpc": "2.0", "id": id, "result": result });
            Some(("200 OK", body.to_string()))
        })
        .await;
        FakeNodeHandle { server, venue, calls, chain_id_calls }
    }
}

/// A voucher service that issues a voucher for `ROUTER`, lasting `lifetime` seconds, for every hop
/// it is asked about except those selling a token in `declines`.
pub(super) async fn voucher_service(lifetime: u64, declines: Vec<Address>) -> MockHttpServer {
    slow_voucher_service(Duration::ZERO, lifetime, declines).await
}

/// [`voucher_service`] answering each request after `delay`.
pub(super) async fn slow_voucher_service(
    delay: Duration,
    lifetime: u64,
    declines: Vec<Address>,
) -> MockHttpServer {
    spawn_http_server(move |request| {
        let body: serde_json::Value = serde_json::from_str(&request.body).unwrap();
        assert_eq!(body["caller"], body["recipient"], "the router receives the swap's output");
        let hops: Vec<_> = body["hops"]
            .as_array()
            .unwrap()
            .iter()
            .map(|hop| {
                let token = |name: &str| {
                    hop[name]
                        .as_str()
                        .unwrap()
                        .parse::<Address>()
                        .unwrap()
                };
                let (from, to) = (token("fromToken"), token("toToken"));
                if declines.contains(&from) {
                    return serde_json::json!({ "entry": hop["entry"], "declined": "no_grant" });
                }
                let data = pricing_data(ROUTER, (from, to), ONE_BP, now_secs() + lifetime);
                serde_json::json!({
                    "entry": hop["entry"],
                    "voucher": { "grantId": 1, "pricingData": data, "digest": "0x00" }
                })
            })
            .collect();
        let answer = serde_json::json!({ "chainId": 56, "signer": "0x00", "hops": hops });
        Some(MockResponse { status: "200 OK", body: answer.to_string(), delay })
    })
    .await
}
