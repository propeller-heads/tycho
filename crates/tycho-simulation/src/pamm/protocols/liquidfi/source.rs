//! One poll: the venue's pairs, capacities and balances at the latest block, then the entry's
//! quotes at several sizes for the block after it, turned into simulate-ready states.

use std::{
    collections::HashSet,
    sync::{Mutex, PoisonError},
    time::SystemTime,
};

use alloy::{
    primitives::{Address, U256},
    providers::{
        bindings::IMulticall3::{
            getBlockNumberCall, getCurrentBlockTimestampCall, Call3, Result as Result3,
        },
        MULTICALL3_ADDRESS,
    },
    sol_types::SolCall,
};
use num_bigint::BigUint;
use num_traits::{ToPrimitive, Zero};
use tracing::{debug, warn};
use tycho_common::{models::token::Token, simulation::protocol_sim::ProtocolSim, Bytes};

use crate::{
    book::{
        component::{pair_book, pair_component_id, PairState},
        levels::{Levels, PriceLevel},
        sim::SwapDirection,
        tvl::tvl_in_usd,
        BookFeedConfig, BookSnapshot, Books, ReceivedAt,
    },
    evm::protocol::u256_num::u256_to_biguint,
    pamm::{
        ladder::Ladder,
        protocols::liquidfi::{
            client::{LiquidfiClient, ReadAt},
            models::{
                balanceOfCall, getPairCumulativesCall, getPairGlobalConfigCall,
                getSupportedPairsCall, pricingCall, quoteExactInputCall, vaultCall, IVoucherQuote,
                LiquidfiSupportedChain,
            },
            state::{LiquidfiState, PerDirection},
            voucher::{TokenDirection, Vouchers},
            PROTOCOL_SYSTEM, PROTOCOL_TYPE, VOUCHER_ATTRIBUTE_PREFIX,
        },
        read_guard::ReadGuard,
    },
    snapshot_feed::{errors::FeedError, http::HttpSource},
    utils::decimals_scale,
};

/// Quotes sampled per direction, evenly spaced from zero to the direction's bound, besides the
/// probe. Sixteen keep the interpolation within 0.02 bp of the entry's own quotes on every pair
/// (measured on 2026-12-10, at 400 sizes per direction on BSC and Base).
pub(super) const SAMPLES_PER_DIRECTION: u32 = 16;

/// The calls the first read makes before any pair's: block number, block timestamp, the entry's
/// pairs, its pricing contract and its vault.
const HEADER_CALLS: usize = 5;

/// The calls the first read makes per pair: capacities, cumulatives, the vault's balance of each
/// token and a probe quote each way. A direction with a voucher adds a probe quoted with it.
const PAIR_CALLS: usize = 6;

/// Both directions of a pair. The pair's base is its token0, so `BaseToQuote` sells token0.
const DIRECTIONS: [SwapDirection; 2] = [SwapDirection::BaseToQuote, SwapDirection::QuoteToBase];

/// Polls one chain's entry and publishes every servable pair as a complete [`BookSnapshot`].
#[derive(derive_more::Debug)]
pub(super) struct LiquidfiBookSource {
    pub(super) client: LiquidfiClient,
    pub(super) chain: LiquidfiSupportedChain,
    pub(super) book_config: BookFeedConfig,
    #[debug(skip)]
    pub(super) usd_quote_tokens: HashSet<Bytes>,
    /// Refuses reads behind the clock or older than one already published.
    pub(super) read_guard: ReadGuard,
    /// What the last read found the entry delegating to and trading, so the next one can read
    /// every pair in the same batch as the entry itself.
    #[debug(skip)]
    pub(super) venue: Mutex<Venue>,
    /// The discount vouchers the feed quotes with, when it was built with them.
    pub(super) vouchers: Option<Vouchers>,
}

/// The pricing contract and vault the entry delegates to, and the pairs it trades in their
/// pricing-contract order. Changes only when the venue reconfigures.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct Venue {
    pricing: Address,
    vault: Address,
    pairs: Vec<(Address, Address)>,
}

/// A pair whose tokens are both in the configured universe, with its id on the pricing contract.
/// The entry names token0 first, the lower address.
#[derive(Clone, Debug)]
struct ServedPair {
    id: U256,
    addresses: (Address, Address),
    token0: Token,
    token1: Token,
}

impl ServedPair {
    /// The tokens sold and bought in `direction`.
    fn tokens(&self, direction: SwapDirection) -> TokenDirection {
        let (token0, token1) = self.addresses;
        match direction {
            SwapDirection::BaseToQuote => (token0, token1),
            SwapDirection::QuoteToBase => (token1, token0),
        }
    }

    /// The probe size of `direction`: a thousandth of one token sold.
    fn probe_amount(&self, direction: SwapDirection) -> U256 {
        let sold = match direction {
            SwapDirection::BaseToQuote => &self.token0,
            SwapDirection::QuoteToBase => &self.token1,
        };
        probe_amount(sold.decimals)
    }

    fn name(&self) -> String {
        format!("{}/{}", self.token0.symbol, self.token1.symbol)
    }
}

/// One pair as the first read found it.
#[derive(Clone, Debug)]
struct PairRead {
    pair: ServedPair,
    /// An upper bound on the token each direction sells that the pair takes per price push, and
    /// how much it took since the last.
    max_input: PerDirection<U256>,
    cumulative: PerDirection<U256>,
    /// The vault's balance of the token each direction buys.
    balance_out: PerDirection<U256>,
    /// A small quote each way, as `(input, output)`, with the direction's voucher where it has
    /// one; `None` where the entry refused it.
    probe: PerDirection<Option<(U256, U256)>>,
    /// The `pricingData` each direction is quoted with, where the entry took it on the probe.
    voucher: PerDirection<Option<Bytes>>,
}

/// What the first read returned.
#[derive(Debug)]
struct StateRead {
    block_number: u64,
    block_timestamp: u64,
    /// When the node answered. The read guard measures the block's age to this moment, not to
    /// the end of the voucher renewal that runs alongside the read.
    received_at: SystemTime,
    venue: Venue,
    pairs: Vec<PairRead>,
    /// Directions whose voucher the entry refused while it quoted them without one, with that
    /// voucher's `pricingData`.
    refused_vouchers: Vec<(TokenDirection, Bytes)>,
    /// Why each served pair missing from `pairs` could not be read.
    rejected: Vec<String>,
}

impl HttpSource for LiquidfiBookSource {
    type Snapshot = BookSnapshot<ReceivedAt>;

    /// Reads the venue at the latest block, renewing vouchers alongside, and samples its quotes
    /// for the block after. Fails, as a retryable poll, for a read the [`ReadGuard`] refuses,
    /// when the venue reconfigures twice in a row, and when no served pair's answers decode.
    async fn fetch(&self) -> Result<BookSnapshot<ReceivedAt>, FeedError> {
        self.client.verify_chain().await?;
        let (read, ()) = tokio::join!(self.read_settled_venue(), self.refresh_vouchers());
        let read = read?;
        self.read_guard
            .check(read.block_number, read.block_timestamp, read.received_at)?;
        if let Some(vouchers) = &self.vouchers {
            for (direction, pricing_data) in &read.refused_vouchers {
                vouchers.forget(*direction, pricing_data);
            }
        }
        let samples = self.sample(&read).await?;
        Ok(BookSnapshot::received_now(self.books(&read, samples)?))
    }
}

impl LiquidfiBookSource {
    /// The first read, made against the venue the last read found. When the entry turns out to
    /// trade other pairs or delegate elsewhere (always on the first poll), the per-pair calls
    /// addressed the wrong ones, so the read is made again against what it found. The pairs a read
    /// rejects count only once the venue is settled: a read against the wrong one may reject all.
    async fn read_settled_venue(&self) -> Result<StateRead, FeedError> {
        let known = self.known_venue();
        let read = self.read_state(&known).await?;
        if read.venue == known {
            report_rejected(&read.rejected, read.pairs.is_empty())?;
            return Ok(read);
        }
        debug!(venue = ?read.venue, "LiquidFi venue changed; reading it again");
        *self
            .venue
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = read.venue.clone();
        let again = self.read_state(&read.venue).await?;
        if again.venue != read.venue {
            return Err(FeedError::Connection(
                "LiquidFi changed its pairs or contracts between two reads".to_string(),
            ));
        }
        report_rejected(&again.rejected, again.pairs.is_empty())?;
        Ok(again)
    }

    /// Renews the vouchers of every direction of the pairs the last read found, as they near
    /// their deadline; on the first poll there are none yet.
    async fn refresh_vouchers(&self) {
        let Some(vouchers) = &self.vouchers else {
            return;
        };
        let directions: Vec<TokenDirection> = self
            .served_pairs(&self.known_venue())
            .iter()
            .flat_map(|pair| DIRECTIONS.map(|direction| pair.tokens(direction)))
            .collect();
        vouchers.refresh(&directions).await;
    }

    fn known_venue(&self) -> Venue {
        self.venue
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// The pairs of `venue` whose tokens are both in the configured universe, on this chain.
    fn served_pairs(&self, venue: &Venue) -> Vec<ServedPair> {
        let chain = self.chain.chain();
        let mut served = Vec::new();
        for (index, (token0, token1)) in venue.pairs.iter().enumerate() {
            let (a, b) = (Bytes::from(token0.to_vec()), Bytes::from(token1.to_vec()));
            let Some((first, second)) = self
                .book_config
                .pair_tokens(&a, &b)
                .filter(|(a, b)| a.chain == chain && b.chain == chain)
            else {
                debug!(token0 = %a, token1 = %b, "skipping LiquidFi pair outside the token list");
                continue;
            };
            served.push(ServedPair {
                id: U256::from(index) + U256::from(1u8),
                addresses: (*token0, *token1),
                token0: first.clone(),
                token1: second.clone(),
            });
        }
        served
    }

    /// The venue at the latest block, with every served pair of `venue` read in the same batch.
    async fn read_state(&self, venue: &Venue) -> Result<StateRead, FeedError> {
        let entry = self.chain.entry();
        let served = self.served_pairs(venue);
        let mut calls = vec![
            call(MULTICALL3_ADDRESS, getBlockNumberCall {}.abi_encode()),
            call(MULTICALL3_ADDRESS, getCurrentBlockTimestampCall {}.abi_encode()),
            call(entry, getSupportedPairsCall {}.abi_encode()),
            call(entry, pricingCall {}.abi_encode()),
            call(entry, vaultCall {}.abi_encode()),
        ];
        let vouchers: Vec<PerDirection<Option<Bytes>>> = served
            .iter()
            .map(|pair| {
                PerDirection::from_fn(|direction| {
                    self.vouchers
                        .as_ref()?
                        .pricing_data(pair.tokens(direction))
                })
            })
            .collect();
        for (pair, vouchers) in served.iter().zip(&vouchers) {
            calls.extend(pair_calls(entry, venue, pair));
            for direction in DIRECTIONS {
                if let Some(data) = vouchers.get(direction) {
                    let probe = pair.probe_amount(direction);
                    calls.push(quote_call(entry, pair, direction, probe, Some(data)));
                }
            }
        }
        let results = self
            .client
            .aggregate(calls, ReadAt::Latest)
            .await?;
        let received_at = SystemTime::now();
        let short = || FeedError::Parsing("LiquidFi read answered fewer results than calls".into());
        let (header, mut rest) = results
            .split_first_chunk::<HEADER_CALLS>()
            .ok_or_else(short)?;
        let (block_number, block_timestamp, found) = decode_header(header)?;

        let mut pairs = Vec::with_capacity(served.len());
        let mut refused_vouchers = Vec::new();
        let mut rejected = Vec::new();
        for (pair, vouchers) in served.into_iter().zip(vouchers) {
            let (plain, remaining) = rest
                .split_first_chunk::<PAIR_CALLS>()
                .ok_or_else(short)?;
            let probes = vouchers
                .iter()
                .filter(|voucher| voucher.is_some())
                .count();
            let (with_voucher, remaining) = remaining
                .split_at_checked(probes)
                .ok_or_else(short)?;
            rest = remaining;
            let mut with_voucher = with_voucher.iter();
            let probed = vouchers.clone();
            let tried =
                vouchers.map(|voucher| voucher.and_then(|data| Some((data, with_voucher.next()?))));
            let name = pair.name();
            match decode_pair(pair, plain, tried) {
                Ok((pair, refused)) => {
                    for direction in DIRECTIONS {
                        if let (true, Some(data)) = (refused.get(direction), probed.get(direction))
                        {
                            refused_vouchers.push((pair.pair.tokens(direction), data.clone()));
                        }
                    }
                    pairs.push(pair);
                }
                Err(reason) => rejected.push(format!("{name}: {reason}")),
            }
        }
        Ok(StateRead {
            block_number,
            block_timestamp,
            received_at,
            venue: found,
            pairs,
            refused_vouchers,
            rejected,
        })
    }

    /// The entry's quote for every sample size of every pair, read with the block number set to
    /// the block after the first read's, as a swap landing next sees it. Indexed like
    /// `read.pairs`, then by direction, then by size. The batch also reads the block number it
    /// ran at, and fails, ending the feed, when that is not the one set: a node may ignore an
    /// override it does not support rather than reject it, and its quotes would be for the read
    /// block.
    async fn sample(&self, read: &StateRead) -> Result<Vec<PerDirection<Samples>>, FeedError> {
        let entry = self.chain.entry();
        let mut planned: Vec<PerDirection<Vec<U256>>> = Vec::with_capacity(read.pairs.len());
        let mut calls = vec![call(MULTICALL3_ADDRESS, getBlockNumberCall {}.abi_encode())];
        for pair in &read.pairs {
            let inputs = PerDirection::from_fn(|direction| sample_inputs(pair, direction));
            for direction in DIRECTIONS {
                let voucher = pair.voucher.get(direction).as_ref();
                for input in inputs.get(direction) {
                    calls.push(quote_call(entry, &pair.pair, direction, *input, voucher));
                }
            }
            planned.push(inputs);
        }
        let results = if calls.len() == 1 {
            Vec::new()
        } else {
            self.client
                .aggregate(calls, ReadAt::NextBlockAfter(read.block_number))
                .await?
        };
        let quotes = match results.split_first() {
            Some((ran_at, quotes)) => {
                check_ran_at(ran_at, read.block_number + 1)?;
                quotes
            }
            None => &[],
        };
        let mut results = quotes.iter();
        let mut samples = Vec::with_capacity(planned.len());
        for inputs in planned {
            samples.push(inputs.map(|inputs| {
                inputs
                    .into_iter()
                    .map(|input| {
                        let output = results
                            .next()
                            .map_or(Ok(None), decode_quote);
                        (input, output)
                    })
                    .collect()
            }));
        }
        Ok(samples)
    }

    /// The states of the pairs this feed serves: every sample decoded, at least one direction
    /// tradable and a TVL that clears the floor. Each pair is valued at the vault's whole balance
    /// of both its tokens. Fails when no pair's samples decode.
    fn books(
        &self,
        read: &StateRead,
        samples: Vec<PerDirection<Samples>>,
    ) -> Result<Books, FeedError> {
        let mut states = Vec::with_capacity(read.pairs.len());
        let mut rejected = Vec::new();
        for (pair, PerDirection { base_to_quote: sell_base, quote_to_base: sell_quote }) in
            read.pairs.iter().zip(samples)
        {
            let name = pair.pair.name();
            let ladders = ladder(&name, sell_base)
                .and_then(|sell_base| Ok((sell_base, ladder(&name, sell_quote)?)));
            match ladders {
                Ok(ladders) => {
                    let state = LiquidfiState::new(
                        self.chain,
                        (read.block_number, read.block_timestamp),
                        (pair.pair.token0.clone(), pair.pair.token1.clone()),
                        ladders,
                    )
                    .with_vouchers(
                        pair.voucher
                            .clone()
                            .map(|voucher| voucher.is_some()),
                    );
                    states.push((pair, state));
                }
                Err(reason) => rejected.push(format!("{name}: {reason}")),
            }
        }
        report_rejected(&rejected, states.is_empty())?;
        let priced: Vec<_> = states
            .iter()
            .filter_map(|(pair, state)| {
                Some((&pair.pair.token0.address, &pair.pair.token1.address, base_levels(state)?))
            })
            .collect();
        let mut books = Books::new();
        for (pair, state) in &states {
            let id = pair_component_id(
                PROTOCOL_SYSTEM,
                &pair.pair.token0.address,
                &pair.pair.token1.address,
            );
            let Some(tvl) = pair_tvl(state, pair, &self.usd_quote_tokens, &priced) else {
                debug!(pair = %id, "skipping LiquidFi pair with no tradable side or no value in USD");
                continue;
            };
            if !self
                .book_config
                .clears_min_tvl(tvl, &id)
            {
                continue;
            }
            let mut book = pair_book(
                PROTOCOL_SYSTEM,
                PROTOCOL_TYPE,
                self.chain.chain(),
                id,
                state.clone(),
                None,
            );
            for direction in DIRECTIONS {
                if let Some(data) = pair.voucher.get(direction) {
                    let sold = Bytes::from(pair.pair.tokens(direction).0.to_vec());
                    book.component
                        .static_attributes
                        .insert(format!("{VOUCHER_ATTRIBUTE_PREFIX}{sold}"), data.clone());
                }
            }
            books.insert(book);
        }
        Ok(books)
    }
}

/// One direction's sample sizes with the entry's answer for each: the output, `None` where the
/// entry refused, or why the answer does not decode.
type Samples = Vec<(U256, Result<Option<U256>, String>)>;

/// Warns about the pairs a step rejected; fails when it rejected every pair it had, since an
/// answer that withdraws the venue because its format changed is an outage, not an empty venue.
fn report_rejected(rejected: &[String], none_left: bool) -> Result<(), FeedError> {
    let Some(first) = rejected.first() else {
        return Ok(());
    };
    warn!(skipped = rejected.len(), first_reason = %first, "skipping LiquidFi pairs");
    if none_left {
        return Err(FeedError::Parsing(format!(
            "none of the {} LiquidFi pairs could be read; first: {first}",
            rejected.len()
        )));
    }
    Ok(())
}

/// Fails, ending the feed, unless `ran_at`, the samples batch's `getBlockNumber`, is `expected`,
/// the block number the batch was told to run at.
fn check_ran_at(ran_at: &Result3, expected: u64) -> Result<(), FeedError> {
    let ran_at = returned(ran_at, "getBlockNumber")
        .and_then(|data| {
            getBlockNumberCall::abi_decode_returns(&data)
                .map_err(|e| format!("getBlockNumber: {e}"))
        })
        .map_err(|reason| FeedError::Parsing(format!("LiquidFi samples batch: {reason}")))?;
    if ran_at != U256::from(expected) {
        return Err(FeedError::Fatal(format!(
            "LiquidFi: the RPC node ran the samples batch at block number {ran_at}, not the \
             {expected} it was set to; it must apply block overrides on eth_call"
        )));
    }
    Ok(())
}

fn call(target: Address, data: Vec<u8>) -> Call3 {
    Call3 { target, allowFailure: true, callData: data.into() }
}

/// The calls [`decode_pair`] reads, in its order.
fn pair_calls(entry: Address, venue: &Venue, pair: &ServedPair) -> [Call3; PAIR_CALLS] {
    let (token0, token1) = pair.addresses;
    let [sell_token0, sell_token1] = DIRECTIONS
        .map(|direction| quote_call(entry, pair, direction, pair.probe_amount(direction), None));
    [
        call(venue.pricing, getPairGlobalConfigCall { pairId: pair.id }.abi_encode()),
        call(venue.pricing, getPairCumulativesCall { pairId: pair.id }.abi_encode()),
        call(token0, balanceOfCall { account: venue.vault }.abi_encode()),
        call(token1, balanceOfCall { account: venue.vault }.abi_encode()),
        sell_token0,
        sell_token1,
    ]
}

/// The entry's quote for selling `amount` in `direction`, with a voucher's `pricing_data` when
/// there is one.
fn quote_call(
    entry: Address,
    pair: &ServedPair,
    direction: SwapDirection,
    amount: U256,
    pricing_data: Option<&Bytes>,
) -> Call3 {
    let (from, to) = pair.tokens(direction);
    let data = match pricing_data {
        Some(data) => IVoucherQuote::quoteExactInputCall {
            fromToken: from,
            toToken: to,
            fromAmount: amount,
            data: data.to_vec().into(),
        }
        .abi_encode(),
        None => {
            quoteExactInputCall { fromToken: from, toToken: to, fromAmount: amount }.abi_encode()
        }
    };
    call(entry, data)
}

/// A thousandth of one token: small enough to fit any capacity the venue configures, large
/// enough that the quote's rounding does not distort the price it implies.
fn probe_amount(decimals: u32) -> U256 {
    let unit = U256::from(10u8).pow(U256::from(decimals));
    (unit / U256::from(1_000u16)).max(U256::from(1u8))
}

/// The successful return data of `result`, or why there is none.
fn returned(result: &Result3, what: &str) -> Result<Vec<u8>, String> {
    if !result.success {
        return Err(format!("{what} reverted"));
    }
    Ok(result.returnData.to_vec())
}

fn decode_header(header: &[Result3; HEADER_CALLS]) -> Result<(u64, u64, Venue), FeedError> {
    let parsing = |reason: String| FeedError::Parsing(format!("LiquidFi {reason}"));
    let [block, timestamp, pairs, pricing, vault] = header;
    let data = |result: &Result3, what: &str| returned(result, what).map_err(parsing);
    let block = getBlockNumberCall::abi_decode_returns(&data(block, "getBlockNumber")?)
        .map_err(|e| parsing(format!("getBlockNumber: {e}")))?;
    let timestamp = getCurrentBlockTimestampCall::abi_decode_returns(&data(
        timestamp,
        "getCurrentBlockTimestamp",
    )?)
    .map_err(|e| parsing(format!("getCurrentBlockTimestamp: {e}")))?;
    let pairs = getSupportedPairsCall::abi_decode_returns(&data(pairs, "getSupportedPairs")?)
        .map_err(|e| parsing(format!("getSupportedPairs: {e}")))?;
    let pricing = pricingCall::abi_decode_returns(&data(pricing, "pricing")?)
        .map_err(|e| parsing(format!("pricing: {e}")))?;
    let vault = vaultCall::abi_decode_returns(&data(vault, "vault")?)
        .map_err(|e| parsing(format!("vault: {e}")))?;
    let to_u64 = |value: U256, what: &str| {
        u64::try_from(value).map_err(|_overflow| parsing(format!("{what} {value} exceeds u64")))
    };
    let venue = Venue {
        pricing,
        vault,
        pairs: pairs
            .into_iter()
            .map(|pair| (pair.token0, pair.token1))
            .collect(),
    };
    Ok((to_u64(block, "block number")?, to_u64(timestamp, "block timestamp")?, venue))
}

/// One pair from the six results [`pair_calls`] asked for and the voucher probes `tried`, or why
/// it cannot be read; with, per direction, whether the entry refused its voucher while quoting
/// without it. A refused probe is not an error: it leaves that direction without samples. A
/// direction whose voucher the entry refused is quoted without it. An answer that does not decode
/// is an error.
fn decode_pair(
    pair: ServedPair,
    results: &[Result3; PAIR_CALLS],
    mut tried: PerDirection<Option<(Bytes, &Result3)>>,
) -> Result<(PairRead, PerDirection<bool>), String> {
    let [config, cumulatives, balance0, balance1, probe0, probe1] = results;
    let config = getPairGlobalConfigCall::abi_decode_returns(&returned(config, "capacity")?)
        .map_err(|e| format!("capacity: {e}"))?;
    let cumulatives =
        getPairCumulativesCall::abi_decode_returns(&returned(cumulatives, "cumulatives")?)
            .map_err(|e| format!("cumulatives: {e}"))?;
    let balance = |result: &Result3| {
        balanceOfCall::abi_decode_returns(&returned(result, "vault balance")?)
            .map_err(|e| format!("vault balance: {e}"))
    };
    let mut probe = PerDirection::default();
    let mut voucher = PerDirection::default();
    let mut refused = PerDirection::default();
    for (direction, plain) in DIRECTIONS
        .into_iter()
        .zip([probe0, probe1])
    {
        let input = pair.probe_amount(direction);
        let plain = decode_quote(plain)?;
        let with_voucher = match tried.get_mut(direction).take() {
            Some((data, result)) => Some((data, decode_quote(result)?)),
            None => None,
        };
        match with_voucher {
            Some((data, Some(output))) => {
                *probe.get_mut(direction) = Some((input, output));
                *voucher.get_mut(direction) = Some(data);
            }
            Some((_, None)) => {
                *refused.get_mut(direction) = plain.is_some();
                *probe.get_mut(direction) = plain.map(|output| (input, output));
            }
            None => *probe.get_mut(direction) = plain.map(|output| (input, output)),
        }
    }
    let (balance0, balance1) = (balance(balance0)?, balance(balance1)?);
    let read = PairRead {
        max_input: PerDirection {
            base_to_quote: config.maxInput0,
            quote_to_base: config.maxInput1,
        },
        cumulative: PerDirection {
            base_to_quote: cumulatives.input0Cumulative,
            quote_to_base: cumulatives.input1Cumulative,
        },
        balance_out: PerDirection { base_to_quote: balance1, quote_to_base: balance0 },
        probe,
        voucher,
        pair,
    };
    Ok((read, refused))
}

/// A quote's output, `None` where the entry refused it, or why a successful answer does not
/// decode: an entry or pricing upgrade that changed its return shape, which must not pass as a
/// venue with nothing to sell.
fn decode_quote(result: &Result3) -> Result<Option<U256>, String> {
    if !result.success {
        return Ok(None);
    }
    quoteExactInputCall::abi_decode_returns(&result.returnData)
        .map(Some)
        .map_err(|e| format!("a quote does not decode: {e}"))
}

/// The most input worth sampling in `direction`: the pair's capacity left under the current price
/// push (an upper bound: the venue may stop earlier), and no more than the input that would buy
/// the vault's whole balance of the output at the probe's price. The venue's price only worsens
/// with size, so that input buys less than the balance and stays sampleable. `None` where the
/// probe was refused or either bound is zero.
fn sampling_bound(pair: &PairRead, direction: SwapDirection) -> Option<U256> {
    let (probe_in, probe_out) = (*pair.probe.get(direction))?;
    if probe_out.is_zero() {
        return None;
    }
    let capacity = pair
        .max_input
        .get(direction)
        .saturating_sub(*pair.cumulative.get(direction));
    let vault = pair
        .balance_out
        .get(direction)
        .checked_mul(probe_in)? /
        probe_out;
    let bound = capacity.min(vault);
    (!bound.is_zero()).then_some(bound)
}

/// The sizes to quote in `direction`: [`SAMPLES_PER_DIRECTION`] evenly spaced up to its bound,
/// and the probe's size below the first of them, in rising order. Empty where the direction has no
/// bound.
fn sample_inputs(pair: &PairRead, direction: SwapDirection) -> Vec<U256> {
    let Some(bound) = sampling_bound(pair, direction) else {
        return Vec::new();
    };
    let mut inputs = Vec::with_capacity(SAMPLES_PER_DIRECTION as usize + 1);
    if let Some((probe_in, _)) = *pair.probe.get(direction) {
        inputs.push(probe_in);
    }
    for step in 1..=SAMPLES_PER_DIRECTION {
        // Saturates rather than wraps for a bound past 2^252, which no venue configures.
        inputs.push(bound.saturating_mul(U256::from(step)) / U256::from(SAMPLES_PER_DIRECTION));
    }
    inputs.retain(|input| !input.is_zero() && *input <= bound);
    inputs.sort_unstable();
    inputs.dedup();
    inputs
}

/// The cumulative ladder of one direction's samples, in rising size: up to the first size the
/// entry refused (anything past it is past the venue's bound), skipping a size whose output does
/// not rise above the one before. Empty where nothing priced; an error where an answer does not
/// decode.
fn ladder(pair: &str, samples: Samples) -> Result<Ladder, String> {
    let mut points: Vec<(BigUint, BigUint)> = Vec::with_capacity(samples.len());
    for (input, output) in samples {
        let Some(output) = output? else {
            break;
        };
        let output = u256_to_biguint(output);
        let rises = points
            .last()
            .is_none_or(|(_, last)| output > *last);
        if output.is_zero() || !rises {
            debug!(pair, %input, %output, "skipping a LiquidFi sample that does not rise");
            continue;
        }
        points.push((u256_to_biguint(input), output));
    }
    // The points rise strictly by construction, which is all `Ladder::new` checks.
    Ladder::new(points)
}

/// The first segment of selling the base token, as a one-level ladder in human units, which is
/// all [`tvl_in_usd`] needs to price the base token in the quote token; `None` without one.
fn base_levels(state: &LiquidfiState) -> Option<Levels> {
    let (base, quote) = (state.base_token(), state.quote_token());
    let price = state.spot_price(quote, base).ok()?;
    Levels::new(vec![PriceLevel { quantity: 1.0, price: 1.0 / price }]).ok()
}

/// The pair's value in USD: the vault's balances of both tokens, valued in the quote token at the
/// pair's own price, or in the base token where only that one converts to USD. `None` for a pair
/// with no tradable side, which has no price.
fn pair_tvl(
    state: &LiquidfiState,
    pair: &PairRead,
    usd_quote_tokens: &HashSet<Bytes>,
    priced_pairs: &[(&Bytes, &Bytes, Levels)],
) -> Option<f64> {
    let (base, quote) = (state.base_token(), state.quote_token());
    let base_price = state
        .spot_price(base, quote)
        .or_else(|_| {
            state
                .spot_price(quote, base)
                .map(|price| 1.0 / price)
        })
        .ok()?;
    let human = |amount: U256, decimals| {
        u256_to_biguint(amount)
            .to_f64()
            .unwrap_or(f64::INFINITY) /
            decimals_scale(decimals)
    };
    let (base_amount, quote_amount) = (
        human(pair.balance_out.quote_to_base, base.decimals),
        human(pair.balance_out.base_to_quote, quote.decimals),
    );
    let pairs = || {
        priced_pairs
            .iter()
            .map(|(base, quote, levels)| (*base, *quote, levels))
    };
    tvl_in_usd(quote_amount + base_amount * base_price, &quote.address, usd_quote_tokens, pairs())
        .or_else(|| {
            tvl_in_usd(
                base_amount + quote_amount / base_price,
                &base.address,
                usd_quote_tokens,
                pairs(),
            )
        })
}

#[cfg(test)]
mod tests {
    use std::{
        sync::Arc,
        time::{Duration, Instant, UNIX_EPOCH},
    };

    use num_traits::ToPrimitive;

    use super::*;
    use crate::pamm::protocols::liquidfi::{
        feed::LiquidfiFeedBuilder,
        test_support::{
            bsc_book_config, bytes, now_secs, slow_voucher_service, usdc, usdt, voucher_service,
            wbnb, FakeCall, FakeNodeHandle, FakeVenue, Overrides, ShortQuotes, ONE, ONE_BP, ROUTER,
            USDC, USDT, WBNB,
        },
        DiscountVouchers,
    };

    fn address(token: &Token) -> Address {
        Address::from_slice(&token.address)
    }

    fn source(url: String, config: BookFeedConfig) -> LiquidfiBookSource {
        LiquidfiFeedBuilder::new(config, url)
            .build()
            .unwrap()
            .source
    }

    async fn serving(venue: FakeVenue) -> (LiquidfiBookSource, FakeNodeHandle) {
        let node = venue.spawn().await;
        (source(node.server.url(), bsc_book_config(0.0)), node)
    }

    fn id(a: Address, b: Address) -> String {
        pair_component_id(PROTOCOL_SYSTEM, &bytes(a), &bytes(b)).to_string()
    }

    fn ids(snapshot: &BookSnapshot<ReceivedAt>) -> Vec<String> {
        let mut ids: Vec<_> = snapshot.books.keys().cloned().collect();
        ids.sort();
        ids
    }

    fn state(snapshot: &BookSnapshot<ReceivedAt>, other: Address) -> &LiquidfiState {
        snapshot.books[&id(USDT, other)]
            .state
            .as_any()
            .downcast_ref::<LiquidfiState>()
            .unwrap()
    }

    fn limit(state: &LiquidfiState, sell: &Token, buy: &Token) -> (BigUint, BigUint) {
        state
            .get_limits(sell.address.clone(), buy.address.clone())
            .unwrap()
    }

    fn quote(state: &LiquidfiState, amount: &BigUint, sell: &Token, buy: &Token) -> BigUint {
        state
            .get_amount_out(amount.clone(), sell, buy)
            .unwrap()
            .amount
    }

    fn venue_quote(
        node: &FakeNodeHandle,
        amount: &BigUint,
        sell: Address,
        buy: Address,
    ) -> BigUint {
        let amount = U256::from_str_radix(&amount.to_str_radix(16), 16).unwrap();
        let output = node
            .venue
            .lock()
            .unwrap()
            .quote(sell, buy, amount)
            .unwrap();
        u256_to_biguint(output)
    }

    #[tokio::test]
    async fn a_poll_publishes_every_pair_both_ways() {
        let (source, _node) = serving(FakeVenue::bsc()).await;

        let snapshot = source.fetch().await.unwrap();

        assert_eq!(ids(&snapshot), {
            let mut expected = vec![id(USDT, WBNB), id(USDT, USDC)];
            expected.sort();
            expected
        });
        let book = &snapshot.books[&id(USDT, WBNB)];
        assert_eq!(book.component.protocol_system, PROTOCOL_SYSTEM);
        assert_eq!(book.component.tokens, vec![usdt(), wbnb()]);
        let state = state(&snapshot, WBNB);
        assert_eq!(state.block_number(), 138_000_000);
        assert_eq!(
            state.directions(),
            vec![(usdt().address, wbnb().address), (wbnb().address, usdt().address)]
        );
    }

    /// The first poll reads the venue, finds its pairs, reads it again with them, then samples
    /// the block after; later polls read once and sample.
    #[tokio::test]
    async fn the_first_poll_finds_the_pairs_and_every_poll_samples_the_next_block() {
        let (source, node) = serving(FakeVenue::bsc()).await;

        source.fetch().await.unwrap();
        source.fetch().await.unwrap();

        let block = format!("{:#x}", 138_000_000u64);
        let latest = |calls| FakeCall { block: "latest".into(), number_override: None, calls };
        let next =
            |calls| FakeCall { block: block.clone(), number_override: Some(138_000_001), calls };
        // Each direction's sizes and its probe's, and the block number the batch ran at.
        let samples = 4 * (SAMPLES_PER_DIRECTION as usize + 1) + 1;
        assert_eq!(
            *node.calls.lock().unwrap(),
            vec![
                latest(HEADER_CALLS),
                latest(HEADER_CALLS + 2 * PAIR_CALLS),
                next(samples),
                latest(HEADER_CALLS + 2 * PAIR_CALLS),
                next(samples),
            ]
        );
    }

    /// A node that runs the samples at the read block, ignoring the block number override, or
    /// that refuses the override, ends the feed: no retry changes it, and the first would
    /// otherwise publish quotes for the wrong block.
    #[rstest::rstest]
    #[case::ignored(Overrides::Ignored, "ran the samples batch at block number 138000000")]
    #[case::rejected(Overrides::Rejected, "JSON-RPC error -32602")]
    #[tokio::test]
    async fn a_node_without_block_overrides_ends_the_feed(
        #[case] overrides: Overrides,
        #[case] reason: &str,
    ) {
        let mut venue = FakeVenue::bsc();
        venue.overrides = overrides;
        let (source, _node) = serving(venue).await;

        let error = source.fetch().await.unwrap_err();

        assert!(matches!(error, FeedError::Fatal(_)), "{error}");
        assert!(error.to_string().contains(reason), "{error}");
        assert!(
            error
                .to_string()
                .contains("block overrides"),
            "{error}"
        );
    }

    /// At every sample the state pays exactly what the venue quotes, and between samples never
    /// more: the venue's price only worsens with size. The fake venue's spread grows from the
    /// first unit, so the shortfall is largest in the first segment, about the growth at the first
    /// sample: 5,000 ppm over (1/16)^2, 19.5 ppm.
    #[tokio::test]
    async fn the_states_pay_the_venues_quotes_at_their_samples_and_never_more() {
        let (source, node) = serving(FakeVenue::bsc()).await;
        let snapshot = source.fetch().await.unwrap();

        for (other, sell, buy) in [
            (WBNB, usdt(), wbnb()),
            (WBNB, wbnb(), usdt()),
            (USDC, usdt(), usdc()),
            (USDC, usdc(), usdt()),
        ] {
            let state = state(&snapshot, other);
            let (max_in, max_out) = limit(state, &sell, &buy);
            assert_eq!(max_out, venue_quote(&node, &max_in, address(&sell), address(&buy)));
            for step in 1..=200u32 {
                let amount = &max_in * step / 200u32;
                let simulated = quote(state, &amount, &sell, &buy);
                let exact = venue_quote(&node, &amount, address(&sell), address(&buy));
                assert!(simulated <= exact, "{} {amount}: {simulated} > {exact}", sell.symbol);
                let shortfall = (&exact - &simulated).to_f64().unwrap() / exact.to_f64().unwrap();
                assert!(shortfall < 2e-5, "{} {amount}: {shortfall}", sell.symbol);
            }
        }
    }

    /// Selling USDT for WBNB has 100 USDT of capacity left: the limit is the last sample within
    /// it, a sixteenth of it short at most.
    #[tokio::test]
    async fn a_direction_is_bounded_by_the_capacity_left() {
        let mut venue = FakeVenue::bsc();
        venue.pairs[0].cumulative[0] = 4_900 * ONE;
        let (source, _node) = serving(venue).await;

        let snapshot = source.fetch().await.unwrap();

        let (max_in, _) = limit(state(&snapshot, WBNB), &usdt(), &wbnb());
        assert_eq!(max_in, BigUint::from(100 * ONE));
    }

    /// With 1 WBNB in the vault, selling USDT for WBNB stops before it buys more than that.
    #[tokio::test]
    async fn a_direction_is_bounded_by_the_vault_balance() {
        let mut venue = FakeVenue::bsc();
        venue.balances.insert(WBNB, ONE);
        let (source, _node) = serving(venue).await;

        let snapshot = source.fetch().await.unwrap();

        let (max_in, max_out) = limit(state(&snapshot, WBNB), &usdt(), &wbnb());
        assert!(max_out <= BigUint::from(ONE), "{max_out}");
        assert!(max_in > BigUint::from(500 * ONE), "{max_in}");
    }

    /// An answer that succeeds but does not decode, as after an upgrade that changed the entry's
    /// return shape, fails the poll instead of passing as a venue with nothing to sell.
    #[tokio::test]
    async fn quotes_that_do_not_decode_fail_the_poll() {
        let mut venue = FakeVenue::bsc();
        venue.short_quotes = ShortQuotes::All;
        let (source, _node) = serving(venue).await;

        let error = source.fetch().await.unwrap_err();

        assert!(matches!(error, FeedError::Parsing(_)), "{error}");
        assert!(
            error
                .to_string()
                .contains("does not decode"),
            "{error}"
        );
    }

    /// A pair whose quotes do not decode is skipped, and the poll publishes the others.
    #[tokio::test]
    async fn a_pair_whose_quotes_do_not_decode_leaves_the_others_published() {
        let mut venue = FakeVenue::bsc();
        venue.short_quotes = ShortQuotes::Selling(USDC);
        let (source, _node) = serving(venue).await;

        let snapshot = source.fetch().await.unwrap();

        assert_eq!(ids(&snapshot), [id(USDT, WBNB)]);
    }

    /// A voucher probe that succeeds with an answer that does not decode rejects its pair like
    /// any other quote, rather than passing as a refused voucher.
    #[tokio::test]
    async fn voucher_quotes_that_do_not_decode_fail_the_poll() {
        let node = FakeVenue::bsc().spawn().await;
        let service = voucher_service(100, vec![]).await;
        let source = vouchered_source(node.server.url(), service.url());
        source.fetch().await.unwrap();
        source.fetch().await.unwrap();
        node.venue.lock().unwrap().short_quotes = ShortQuotes::WithVoucher;

        let error = source.fetch().await.unwrap_err();

        assert!(matches!(error, FeedError::Parsing(_)), "{error}");
        assert!(
            error
                .to_string()
                .contains("does not decode"),
            "{error}"
        );
    }

    /// A reverting entry view fails the poll, and so does a vault balance that cannot be read,
    /// which rejects every pair.
    #[rstest::rstest]
    #[case::header(getSupportedPairsCall::SELECTOR, "getSupportedPairs reverted")]
    #[case::vault_balance(balanceOfCall::SELECTOR, "vault balance reverted")]
    #[tokio::test]
    async fn a_read_that_reverts_fails_the_poll(#[case] selector: [u8; 4], #[case] reason: &str) {
        let mut venue = FakeVenue::bsc();
        venue.reverting = Some(selector);
        let (source, _node) = serving(venue).await;

        let error = source.fetch().await.unwrap_err();

        assert!(matches!(error, FeedError::Parsing(_)), "{error}");
        assert!(error.to_string().contains(reason), "{error}");
    }

    /// A batch answered with fewer results than calls fails the poll rather than pairing the
    /// results with the wrong calls.
    #[tokio::test]
    async fn a_batch_answered_short_fails_the_poll() {
        let mut venue = FakeVenue::bsc();
        venue.missing_results = 1;
        let (source, _node) = serving(venue).await;

        let error = source.fetch().await.unwrap_err();

        assert!(matches!(error, FeedError::Parsing(_)), "{error}");
        assert!(
            error.to_string().contains(&format!(
                "answered {} results for {HEADER_CALLS} calls",
                HEADER_CALLS - 1
            )),
            "{error}"
        );
    }

    /// An undecodable sample rejects its pair rather than cutting its ladder short.
    #[test]
    fn a_sample_that_does_not_decode_rejects_its_ladder() {
        let samples = vec![
            (U256::from(1), Ok(Some(U256::from(10)))),
            (U256::from(2), Err("a quote does not decode: short".to_string())),
        ];

        assert!(ladder("test", samples).is_err());
    }

    /// An expired price leaves every pair without samples: nothing to publish, and not an error.
    #[tokio::test]
    async fn an_expired_price_publishes_no_pair() {
        let mut venue = FakeVenue::bsc();
        venue.stale = true;
        let (source, _node) = serving(venue).await;

        let snapshot = source.fetch().await.unwrap();

        assert!(snapshot.books.is_empty());
    }

    /// When the entry drops a pair, the poll that finds it reads the venue again for the pairs
    /// it has now.
    #[tokio::test]
    async fn a_change_of_pairs_is_read_again() {
        let (source, node) = serving(FakeVenue::bsc()).await;
        source.fetch().await.unwrap();
        node.venue.lock().unwrap().pairs.pop();

        let snapshot = source.fetch().await.unwrap();

        assert_eq!(ids(&snapshot), [id(USDT, WBNB)]);
        let calls = node.calls.lock().unwrap();
        assert_eq!(calls.len(), 6);
        assert_eq!(calls[4].calls, HEADER_CALLS + PAIR_CALLS);
    }

    /// When the entry moves to another pricing contract, the read against the old one rejects
    /// every pair; the poll still takes the new venue and reads it again.
    #[tokio::test]
    async fn a_move_that_rejects_every_pair_is_read_again() {
        let (source, node) = serving(FakeVenue::bsc()).await;
        source.fetch().await.unwrap();
        node.venue.lock().unwrap().pricing = Address::repeat_byte(0x11);

        let snapshot = source.fetch().await.unwrap();

        assert_eq!(ids(&snapshot), [id(USDT, USDC), id(USDT, WBNB)]);
    }

    /// A venue that changes again while it is read a second time fails the poll rather than
    /// being read without end.
    #[tokio::test]
    async fn a_venue_that_changes_between_two_reads_fails_the_poll() {
        let mut venue = FakeVenue::bsc();
        venue.reconfigures_every_read = true;
        let (source, node) = serving(venue).await;

        let error = source.fetch().await.unwrap_err();

        assert!(matches!(error, FeedError::Connection(_)), "{error}");
        assert!(
            error
                .to_string()
                .contains("between two reads"),
            "{error}"
        );
        assert_eq!(node.calls.lock().unwrap().len(), 2);
    }

    #[tokio::test]
    async fn pairs_outside_the_token_list_are_not_served() {
        let node = FakeVenue::bsc().spawn().await;
        let mut config = bsc_book_config(0.0);
        let mut tokens = (*config.tokens).clone();
        tokens.remove(&usdc().address);
        config.tokens = Arc::new(tokens);

        let snapshot = source(node.server.url(), config)
            .fetch()
            .await
            .unwrap();

        assert_eq!(ids(&snapshot), [id(USDT, WBNB)]);
    }

    /// The USDT/WBNB pair is worth about 60,000 USD (30,000 USDT and 50 WBNB at 600); the
    /// USDT/USDC pair about 50,000.
    #[tokio::test]
    async fn pairs_under_the_tvl_floor_are_not_served() {
        let node = FakeVenue::bsc().spawn().await;

        let snapshot = source(node.server.url(), bsc_book_config(55_000.0))
            .fetch()
            .await
            .unwrap();

        assert_eq!(ids(&snapshot), [id(USDT, WBNB)]);
    }

    #[tokio::test]
    async fn a_read_behind_the_clock_fails_the_poll() {
        let mut venue = FakeVenue::bsc();
        venue.timestamp = now_secs() - 10;
        let (source, _node) = serving(venue).await;

        let error = source.fetch().await.unwrap_err();

        assert!(matches!(error, FeedError::Connection(_)), "{error}");
        assert!(
            error
                .to_string()
                .contains("LiquidFi read block"),
            "{error}"
        );
    }

    /// The voucher renewal that runs alongside the read does not age it: a block just over a
    /// second old passes the guard although a hanging voucher service holds the poll for the
    /// service's whole one-second timeout, which bounds the poll.
    #[tokio::test]
    async fn a_hanging_voucher_service_neither_ages_the_read_nor_holds_the_poll() {
        let node = FakeVenue::bsc().spawn().await;
        let service = slow_voucher_service(Duration::from_secs(5), 100, vec![]).await;
        let source = vouchered_source(node.server.url(), service.url());
        source.fetch().await.unwrap();
        let into_second = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .subsec_nanos();
        let to_next_second = Duration::from_secs(1) - Duration::from_nanos(into_second.into());
        tokio::time::sleep(to_next_second + Duration::from_millis(10)).await;
        node.venue.lock().unwrap().timestamp = now_secs() - 1;

        let started = Instant::now();
        source.fetch().await.unwrap();

        let elapsed = started.elapsed();
        assert!(elapsed >= Duration::from_secs(1), "{elapsed:?}");
        // Well short of the service's 5 s, with room for a loaded machine.
        assert!(elapsed < Duration::from_secs(4), "{elapsed:?}");
        assert_eq!(service.request_count(), 1);
    }

    #[tokio::test]
    async fn a_node_on_another_chain_ends_the_feed_and_a_right_one_is_asked_once() {
        let mut wrong = FakeVenue::bsc();
        wrong.chain_id = 8453;
        let (wrong, _node) = serving(wrong).await;
        let error = wrong.fetch().await.unwrap_err();
        assert!(error.is_fatal(), "{error}");

        let (right, node) = serving(FakeVenue::bsc()).await;
        right.fetch().await.unwrap();
        right.fetch().await.unwrap();
        assert_eq!(*node.chain_id_calls.lock().unwrap(), 1);
    }

    #[tokio::test]
    async fn errors_leave_the_rpc_url_out() {
        let url = "http://127.0.0.1:1/secret-api-key".to_string();

        let error = source(url.clone(), bsc_book_config(0.0))
            .fetch()
            .await
            .unwrap_err();

        assert!(matches!(error, FeedError::Connection(_)), "{error}");
        assert!(
            !error
                .to_string()
                .contains("secret-api-key"),
            "{error}"
        );
        assert!(!format!("{:?}", source(url, bsc_book_config(0.0))).contains("secret-api-key"));
    }

    /// A feed with vouchers quotes every direction with its voucher from the third poll on: the
    /// first finds the pairs, the second asks for their vouchers alongside its read. Its states
    /// pay the discounted quote, charge the voucher's gas, and carry the voucher for the encoder.
    #[tokio::test]
    async fn a_vouchered_direction_pays_the_discounted_quote() {
        let node = FakeVenue::bsc().spawn().await;
        let service = voucher_service(100, vec![USDC]).await;
        let source = vouchered_source(node.server.url(), service.url());

        source.fetch().await.unwrap();
        source.fetch().await.unwrap();
        let snapshot = source.fetch().await.unwrap();

        let book = &snapshot.books[&id(USDT, WBNB)];
        let state = state(&snapshot, WBNB);
        let sold = BigUint::from(ONE);
        let paid = state
            .get_amount_out(sold.clone(), &wbnb(), &usdt())
            .unwrap();
        let venue = node.venue.lock().unwrap().clone();
        let discounted = venue
            .quote_with(WBNB, USDT, U256::from(ONE), ONE_BP)
            .unwrap();
        assert!(paid.amount <= u256_to_biguint(discounted));
        assert!(paid.amount > venue_quote(&node, &sold, WBNB, USDT));
        assert_eq!(paid.gas, BigUint::from(210_000u32));
        for sold in [WBNB, USDT] {
            let key = format!("{VOUCHER_ATTRIBUTE_PREFIX}{}", bytes(sold));
            assert!(
                book.component
                    .static_attributes
                    .contains_key(&key),
                "{key}"
            );
        }
        assert_eq!(service.request_count(), 1);
    }

    /// The voucher a published component carries is the one tycho-execution's encoder appends to
    /// a swap through the router it was issued to: the swap data is the tokens and then the
    /// voucher's bytes, unchanged.
    #[tokio::test]
    async fn the_encoder_sends_the_voucher_the_feed_published() {
        use tycho_execution::encoding::{
            evm::swap_encoder::swap_encoder_registry::SwapEncoderRegistry,
            models::{EncodingContext, Swap},
        };

        let node = FakeVenue::bsc().spawn().await;
        let service = voucher_service(100, vec![]).await;
        let source = vouchered_source(node.server.url(), service.url());
        source.fetch().await.unwrap();
        source.fetch().await.unwrap();
        let snapshot = source.fetch().await.unwrap();
        let book = &snapshot.books[&id(USDT, WBNB)];
        let voucher = &book.component.static_attributes
            [&format!("{VOUCHER_ATTRIBUTE_PREFIX}{}", bytes(WBNB))];

        let swap = Swap::new(book.component.clone(), wbnb(), usdt(), BigUint::ZERO);
        let executors = format!(r#"{{"bsc": {{"{PROTOCOL_SYSTEM}": "{}"}}}}"#, Bytes::zero(20));
        let registry = SwapEncoderRegistry::new(tycho_common::models::Chain::Bsc)
            .add_default_encoders(Some(executors))
            .unwrap();
        let context = EncodingContext {
            router_address: Some(bytes(ROUTER)),
            group_token_in: wbnb().address,
            group_token_out: usdt().address,
            origin: None,
        };
        let data = registry
            .get_encoder(PROTOCOL_SYSTEM)
            .unwrap()
            .encode_swap(&swap, &context)
            .unwrap();

        assert_eq!(data, [bytes(WBNB).to_vec(), bytes(USDT).to_vec(), voucher.to_vec()].concat());
    }

    /// A direction the service declined is quoted at the standard price and carries no voucher.
    #[tokio::test]
    async fn a_declined_direction_is_quoted_without_a_voucher() {
        let node = FakeVenue::bsc().spawn().await;
        let service = voucher_service(100, vec![USDC]).await;
        let source = vouchered_source(node.server.url(), service.url());

        source.fetch().await.unwrap();
        source.fetch().await.unwrap();
        let snapshot = source.fetch().await.unwrap();

        let book = &snapshot.books[&id(USDT, USDC)];
        let key = format!("{VOUCHER_ATTRIBUTE_PREFIX}{}", bytes(USDC));
        assert!(!book
            .component
            .static_attributes
            .contains_key(&key));
        let state = state(&snapshot, USDC);
        let sold = BigUint::from(100 * ONE);
        let paid = state
            .get_amount_out(sold.clone(), &usdc(), &usdt())
            .unwrap();
        assert!(paid.amount <= venue_quote(&node, &sold, USDC, USDT));
        assert_eq!(paid.gas, BigUint::from(187_000u32));
    }

    /// When the entry refuses the vouchers (revoked), every direction is quoted at the standard
    /// price, no component carries one, and they are not used again.
    #[tokio::test]
    async fn refused_vouchers_fall_back_to_the_standard_price() {
        let mut venue = FakeVenue::bsc();
        venue.refuses_vouchers = true;
        let node = venue.spawn().await;
        let service = voucher_service(100, vec![]).await;
        let source = vouchered_source(node.server.url(), service.url());

        source.fetch().await.unwrap();
        source.fetch().await.unwrap();
        let snapshot = source.fetch().await.unwrap();

        for book in snapshot.books.values() {
            assert!(
                !book
                    .component
                    .static_attributes
                    .keys()
                    .any(|key| key.starts_with(VOUCHER_ATTRIBUTE_PREFIX)),
                "{}",
                book.component.id
            );
        }
        let state = state(&snapshot, WBNB);
        let sold = BigUint::from(ONE);
        let paid = state
            .get_amount_out(sold.clone(), &wbnb(), &usdt())
            .unwrap();
        assert!(paid.amount <= venue_quote(&node, &sold, WBNB, USDT));
        let vouchers = source.vouchers.as_ref().unwrap();
        assert!(vouchers
            .pricing_data((WBNB, USDT))
            .is_none());
    }

    fn vouchered_source(rpc_url: String, service_url: String) -> LiquidfiBookSource {
        LiquidfiFeedBuilder::new(bsc_book_config(0.0), rpc_url)
            .with_discount_vouchers(DiscountVouchers {
                api_key: "key".to_string(),
                caller: ROUTER,
                base_url: Some(service_url),
            })
            .build()
            .unwrap()
            .source
    }

    fn pair_read(probe: Option<(u128, u128)>, capacity: u128, balance_out: u128) -> PairRead {
        PairRead {
            pair: ServedPair {
                id: U256::from(1u8),
                addresses: (USDT, WBNB),
                token0: usdt(),
                token1: wbnb(),
            },
            max_input: PerDirection {
                base_to_quote: U256::from(capacity),
                quote_to_base: U256::ZERO,
            },
            cumulative: PerDirection::default(),
            balance_out: PerDirection {
                base_to_quote: U256::from(balance_out),
                quote_to_base: U256::ZERO,
            },
            probe: PerDirection {
                base_to_quote: probe.map(|(input, output)| (U256::from(input), U256::from(output))),
                quote_to_base: None,
            },
            voucher: PerDirection::default(),
        }
    }

    /// The probe's size, then sixteen evenly spaced sizes up to the bound.
    #[test]
    fn samples_are_evenly_spaced_after_the_probe() {
        let inputs =
            sample_inputs(&pair_read(Some((1, 1)), 1_600, u128::MAX), SwapDirection::BaseToQuote);

        let mut expected = vec![U256::from(1u8)];
        expected.extend((1..=16u32).map(|step| U256::from(step * 100)));
        assert_eq!(inputs, expected);
    }

    /// At the probe's price of 2 out per 1 in, a vault holding 200 bounds the input at 100.
    #[test]
    fn the_vault_balance_bounds_the_samples() {
        assert_eq!(
            sampling_bound(&pair_read(Some((1, 2)), 1_600, 200), SwapDirection::BaseToQuote),
            Some(U256::from(100))
        );
    }

    #[test]
    fn a_refused_probe_or_a_zero_bound_leaves_no_samples() {
        assert!(sample_inputs(&pair_read(None, 1_600, 200), SwapDirection::BaseToQuote).is_empty());
        assert!(sample_inputs(&pair_read(Some((1, 0)), 1_600, 200), SwapDirection::BaseToQuote)
            .is_empty());
        assert!(
            sample_inputs(&pair_read(Some((1, 2)), 0, 200), SwapDirection::BaseToQuote).is_empty()
        );
        assert!(sample_inputs(&pair_read(Some((1, 2)), 1_600, 0), SwapDirection::BaseToQuote)
            .is_empty());
    }

    /// A ladder stops at the first refused size and skips a size whose output does not rise.
    #[test]
    fn a_ladder_stops_at_the_first_refusal_and_skips_flat_samples() {
        let samples = vec![
            (U256::from(1), Ok(Some(U256::ZERO))),
            (U256::from(2), Ok(Some(U256::from(10)))),
            (U256::from(3), Ok(Some(U256::from(10)))),
            (U256::from(4), Ok(Some(U256::from(20)))),
            (U256::from(5), Ok(None)),
            (U256::from(6), Ok(Some(U256::from(30)))),
        ];

        let ladder = ladder("test", samples).unwrap();

        assert_eq!(ladder.last_rung(), Some((&BigUint::from(4u8), &BigUint::from(20u8))));
        assert_eq!(ladder.first_rung(), Some((&BigUint::from(2u8), &BigUint::from(10u8))));
    }

    /// Reads each chain's live venue once and checks the published states against the entry's
    /// own quotes at the block after the read. Needs `BSC_RPC_URL` and `BASE_RPC_URL`.
    #[tokio::test]
    #[ignore = "reads the live venue over the network"]
    async fn live_venues_publish_quotable_pairs() {
        for (chain, variable) in [
            (LiquidfiSupportedChain::Bsc, "BSC_RPC_URL"),
            (LiquidfiSupportedChain::Base, "BASE_RPC_URL"),
        ] {
            let url = std::env::var(variable).unwrap_or_else(|_| panic!("{variable} is not set"));
            let source = source(url, live_book_config(chain));

            let snapshot = source.fetch().await.unwrap();

            assert!(!snapshot.books.is_empty(), "{chain:?} publishes no pairs");
            for book in snapshot.books.values() {
                let state = book
                    .state
                    .as_any()
                    .downcast_ref::<LiquidfiState>()
                    .unwrap();
                assert!(!state.directions().is_empty(), "{chain:?} {}", book.component.id);
                assert_matches_the_entry(&source, book).await;
            }
        }
    }

    /// Every tradable direction of `book`, at seven sizes up to its limit, pays at most what the
    /// entry quotes for the same block, with the voucher the component carries for that direction,
    /// and within 1 bp of it. Returns how many directions carried a voucher.
    async fn assert_matches_the_entry(
        source: &LiquidfiBookSource,
        book: &crate::book::Book,
    ) -> usize {
        let state = book
            .state
            .as_any()
            .downcast_ref::<LiquidfiState>()
            .unwrap();
        let (token0, token1) = (state.base_token().clone(), state.quote_token().clone());
        let mut vouchered = 0;
        for (sell, buy) in [(&token0, &token1), (&token1, &token0)] {
            let voucher = book
                .component
                .static_attributes
                .get(&format!("{VOUCHER_ATTRIBUTE_PREFIX}{}", sell.address));
            vouchered += usize::from(voucher.is_some());
            let (max_in, _) = limit(state, sell, buy);
            if max_in.is_zero() {
                continue;
            }
            let amounts: Vec<BigUint> = (1..=7u32)
                .map(|step| &max_in * step / 7u32)
                .collect();
            let calls = amounts
                .iter()
                .map(|amount| {
                    let amount = U256::from_str_radix(&amount.to_str_radix(16), 16).unwrap();
                    let data = match voucher {
                        Some(data) => IVoucherQuote::quoteExactInputCall {
                            fromToken: address(sell),
                            toToken: address(buy),
                            fromAmount: amount,
                            data: data.to_vec().into(),
                        }
                        .abi_encode(),
                        None => quoteExactInputCall {
                            fromToken: address(sell),
                            toToken: address(buy),
                            fromAmount: amount,
                        }
                        .abi_encode(),
                    };
                    call(source.chain.entry(), data)
                })
                .collect();
            let results = source
                .client
                .aggregate(calls, ReadAt::NextBlockAfter(state.block_number()))
                .await
                .unwrap();
            for (amount, result) in amounts.iter().zip(&results) {
                let exact = u256_to_biguint(decode_quote(result).unwrap().unwrap());
                let simulated = quote(state, amount, sell, buy);
                assert!(simulated <= exact, "{} {amount}: {simulated} > {exact}", sell.symbol);
                let shortfall = (&exact - &simulated).to_f64().unwrap() / exact.to_f64().unwrap();
                assert!(shortfall < 1e-4, "{} {amount}: {shortfall}", sell.symbol);
            }
        }
        vouchered
    }

    /// Quotes Base's live venue with live discount vouchers for the Base TychoRouter: from the
    /// third poll the vouchered directions carry the voucher and match the entry's quotes made
    /// with it. Needs `BASE_RPC_URL` and `LIQUIDFI_VOUCHER_API_KEY` (a key with a Base grant).
    #[tokio::test]
    #[ignore = "reads the live venue and voucher service over the network"]
    async fn live_vouchered_states_match_the_entry() {
        let url = std::env::var("BASE_RPC_URL").expect("BASE_RPC_URL is not set");
        let api_key =
            std::env::var("LIQUIDFI_VOUCHER_API_KEY").expect("LIQUIDFI_VOUCHER_API_KEY is not set");
        let router =
            tycho_execution::encoding::evm::get_router_address(&tycho_common::models::Chain::Base)
                .unwrap()
                .clone();
        let source = LiquidfiFeedBuilder::new(live_book_config(LiquidfiSupportedChain::Base), url)
            .with_discount_vouchers(DiscountVouchers {
                api_key,
                caller: Address::from_slice(&router),
                base_url: None,
            })
            .build()
            .unwrap()
            .source;

        source.fetch().await.unwrap();
        source.fetch().await.unwrap();
        let snapshot = source.fetch().await.unwrap();

        let mut vouchered = 0;
        for book in snapshot.books.values() {
            vouchered += assert_matches_the_entry(&source, book).await;
        }
        assert!(vouchered > 0, "no Base direction was quoted with a voucher");
    }

    fn live_book_config(chain: LiquidfiSupportedChain) -> BookFeedConfig {
        let token = |address: Address, symbol: &str, decimals| {
            Token::new(&bytes(address), symbol, decimals, 0, &[Some(10_000)], chain.chain(), 100)
        };
        let tokens = match chain {
            LiquidfiSupportedChain::Bsc => {
                vec![token(USDT, "USDT", 18), token(WBNB, "WBNB", 18), token(USDC, "USDC", 18)]
            }
            LiquidfiSupportedChain::Base => vec![
                token(
                    alloy::primitives::address!("4200000000000000000000000000000000000006"),
                    "WETH",
                    18,
                ),
                token(
                    alloy::primitives::address!("833589fcd6edb6e08f4c7c32d4f71b54bda02913"),
                    "USDC",
                    6,
                ),
            ],
        };
        BookFeedConfig {
            chain: chain.chain(),
            tokens: Arc::new(
                tokens
                    .into_iter()
                    .map(|token| (token.address.clone(), token))
                    .collect(),
            ),
            min_tvl_usd: 0.0,
        }
    }
}
