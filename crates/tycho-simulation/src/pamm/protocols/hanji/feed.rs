//! Hanji's book feed: polls every market of the deployment over JSON-RPC and publishes every poll
//! as a complete [`BookSnapshot`].

use std::{
    collections::HashSet,
    future::Future,
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc,
    },
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use alloy::primitives::Address;
use chrono::DateTime;
use reqwest::Url;
use tracing::{debug, warn};
use tycho_common::{simulation::errors::SimulationError, Bytes};

use crate::{
    book::{
        component::{maker_component_id, pair_book},
        levels::{Levels, PriceLevel},
        quote_tokens::usd_stablecoins_for_chain,
        tvl::tvl_in_usd,
        BookFeedConfig, BookSnapshot, Books, ReceivedAt,
    },
    evm::protocol::u256_num::u256_to_f64,
    pamm::protocols::hanji::{
        reader::{BookRead, HanjiReader, MarketRead},
        state::{HanjiState, Level},
        BASE_DEPLOYMENT, BASE_ROUTER, ORDERBOOK_ATTRIBUTE, PROTOCOL_SYSTEM, PROTOCOL_TYPE,
    },
    snapshot_feed::{
        errors::FeedError,
        http::{default_http_feed_config, run_http_poll_feed, HttpFeedConfig, HttpSource},
        Publisher, SnapshotFeed,
    },
};

/// How many milliseconds a read's block timestamp may trail the wall clock read just before the
/// read is sent. Base block timestamps are whole seconds, shared by about five 200 ms blocks, so
/// a synced node's latest block already trails the clock by up to a second; past that, the node
/// is lagging. The quoters' books empty about 3 s after their keepers last pushed a price, and
/// they push several times a second. With [`MAX_SNAPSHOT_AGE`], a book is withdrawn at most
/// 3.5 s, plus the poll's two round trips (the read, then the batch of implementations), after its
/// block's timestamp: up to about half a second past the point where a book whose keepers stopped
/// at that block would have emptied.
const MAX_READ_LAG_MS: u64 = 1_500;

/// How long a book is served after the poll that read it, unless a later poll replaces it.
const MAX_SNAPSHOT_AGE: Duration = Duration::from_secs(2);

/// Hanji's book feed. Built through [`HanjiFeedBuilder`]. Neither its `Debug` output nor its
/// errors carry the RPC URL, which commonly carries a key.
#[derive(Debug, Clone)]
pub struct HanjiFeed {
    feed_config: HttpFeedConfig,
    source: HanjiBookSource,
}

/// Builds a [`HanjiFeed`] from the shared [`BookFeedConfig`] and a Base JSON-RPC URL. A poll sends
/// one `eth_call` at the latest block and one batch of `eth_getStorageAt` at the read's block for
/// the implementations it pins, so a full node that serves recent state is enough.
pub struct HanjiFeedBuilder {
    book_config: BookFeedConfig,
    rpc_url: String,
    taker: Bytes,
    feed_config: HttpFeedConfig,
}

impl HanjiFeedBuilder {
    pub fn new(book_config: BookFeedConfig, rpc_url: String) -> Self {
        Self {
            book_config,
            rpc_url,
            taker: Bytes::from(BASE_ROUTER.to_vec()),
            feed_config: Self::default_feed_config(),
        }
    }

    /// The address that calls the proxy orderbooks, replacing Tycho's router on Base. A proxy
    /// fills a contract against a wider book than the one it fills a whitelisted caller against,
    /// and the books are read for this one, so set it when swaps go through another router.
    pub fn taker(mut self, taker: Bytes) -> Self {
        self.taker = taker;
        self
    }

    /// Tune the poll loop (poll cadence, request timeout, failure limit, snapshot age). This
    /// replaces [`Self::default_feed_config`] whole, including its `max_snapshot_age`, which keeps
    /// a book from being served after the quoters stop quoting it; start from that default.
    pub fn feed_config(mut self, feed_config: HttpFeedConfig) -> Self {
        self.feed_config = feed_config;
        self
    }

    /// The feed tuning a new builder starts from, set by the quoters' freshness: a poll every
    /// second, given 2 s, and a book withdrawn [`MAX_SNAPSHOT_AGE`] after the poll that read it,
    /// so that with the read lag allowed it is gone about when the quoters stop quoting without a
    /// newer price (see [`MAX_READ_LAG_MS`]).
    pub fn default_feed_config() -> HttpFeedConfig {
        HttpFeedConfig {
            poll_interval: Duration::from_secs(1),
            request_timeout: Duration::from_secs(2),
            max_snapshot_age: Some(MAX_SNAPSHOT_AGE),
            ..default_http_feed_config()
        }
    }

    /// The feed. Fails for a chain other than Base, the only Tycho chain Hanji is deployed on, for
    /// an RPC URL that is not one, and for a taker that is not an address. The node's chain is
    /// checked on every poll, which fails fatally when the node serves another one.
    pub fn build(self) -> Result<HanjiFeed, FeedError> {
        let deployment = BASE_DEPLOYMENT;
        if self.book_config.chain != deployment.chain {
            return Err(FeedError::InvalidInput(format!(
                "Hanji is integrated on Base only, not {}",
                self.book_config.chain
            )));
        }
        let rpc_url = Url::parse(&self.rpc_url)
            .map_err(|e| FeedError::InvalidInput(format!("Hanji RPC URL: {e}")))?;
        // The slice error says only that the length is not 20 bytes, which the message states.
        let taker = Address::try_from(self.taker.as_ref()).map_err(|_wrong_length| {
            FeedError::InvalidInput(format!("Hanji taker {} is not a 20-byte address", self.taker))
        })?;
        Ok(HanjiFeed {
            source: HanjiBookSource {
                reader: HanjiReader::new(rpc_url, deployment, taker),
                assembler: HanjiBookAssembler { book_config: self.book_config },
                clock: Arc::new(unix_now_ms),
                last_block: Arc::new(AtomicU64::new(0)),
            },
            feed_config: self.feed_config,
        })
    }
}

impl SnapshotFeed for HanjiFeed {
    type Snapshot = BookSnapshot<ReceivedAt>;
    type Error = FeedError;

    fn run(
        self,
        publisher: Publisher<Self::Snapshot>,
    ) -> impl Future<Output = Result<(), FeedError>> + Send + 'static {
        run_http_poll_feed(self.feed_config, publisher, self.source)
    }
}

/// One poll: every market of the deployment read from the chain and turned into books.
#[derive(Clone, derive_more::Debug)]
pub(super) struct HanjiBookSource {
    pub(super) reader: HanjiReader,
    pub(super) assembler: HanjiBookAssembler,
    /// The current Unix time in milliseconds.
    #[debug(skip)]
    pub(super) clock: Arc<dyn Fn() -> u64 + Send + Sync>,
    /// The newest block a poll has read, so that a node answering from an older one is caught.
    pub(super) last_block: Arc<AtomicU64>,
}

impl HttpSource for HanjiBookSource {
    type Snapshot = BookSnapshot<ReceivedAt>;

    /// A read that fails fails the poll, and so does one from a block older than a previous
    /// poll's or more than [`MAX_READ_LAG_MS`] behind the wall clock: a load-balanced or
    /// lagging node would otherwise roll the books back or publish books the quoters no longer
    /// quote.
    async fn fetch(&self) -> Result<BookSnapshot<ReceivedAt>, FeedError> {
        // Read just before the read is sent, so the lag measures the node and not round trips.
        let now_ms = (self.clock)();
        let read = self.reader.read().await?;
        let block_ms = read.timestamp.saturating_mul(1_000);
        if now_ms > block_ms.saturating_add(MAX_READ_LAG_MS) {
            return Err(FeedError::Connection(format!(
                "Hanji node is {} ms behind: its latest block {} is from {}",
                now_ms.saturating_sub(block_ms),
                read.block_number,
                read.timestamp
            )));
        }
        let newest = self
            .last_block
            .fetch_max(read.block_number, Ordering::Relaxed);
        if read.block_number < newest {
            return Err(FeedError::Connection(format!(
                "Hanji node answered from block {}, older than block {newest} already read",
                read.block_number
            )));
        }
        Ok(BookSnapshot::received_now(self.assembler.books(&read)?))
    }
}

/// The wall clock in Unix milliseconds. A clock set before 1970 reads as `u64::MAX`, which fails
/// every read's lag check rather than passing it.
fn unix_now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(u64::MAX, |elapsed| u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX))
}

/// Turns one [`BookRead`] into books: one per market between served tokens with a quotable side
/// that clears the TVL floor.
#[derive(Debug, Clone)]
pub(super) struct HanjiBookAssembler {
    pub(super) book_config: BookFeedConfig,
}

impl HanjiBookAssembler {
    /// Every market of `read` that is served, with its state: those between served tokens whose
    /// book has a level and reads as one the contracts could report. Fails when every market
    /// read is malformed, which is a change in what the chain reports rather than in its books.
    fn states<'r>(
        &self,
        read: &'r BookRead,
    ) -> Result<Vec<(&'r MarketRead, HanjiState)>, FeedError> {
        let native = self
            .book_config
            .chain
            .native_token()
            .address;
        let mut states = Vec::new();
        let mut malformed = Vec::new();
        for market_read in &read.markets {
            match self.state(market_read, &native) {
                Ok(Some(state)) => states.push((market_read, state)),
                Ok(None) => {}
                Err(error) => malformed.push((market_read.market.orderbook, error)),
            }
        }
        if let Some((orderbook, error)) = malformed.first() {
            if malformed.len() == read.markets.len() {
                return Err(FeedError::Parsing(format!(
                    "Hanji: all {} markets read are malformed; {orderbook}: {error}",
                    malformed.len()
                )));
            }
            warn!(skipped = malformed.len(), %orderbook, %error, "skipping Hanji markets the chain reports malformed");
        }
        Ok(states)
    }

    /// The books of `read`'s served markets that clear the TVL floor: see [`Self::states`].
    pub(super) fn books(&self, read: &BookRead) -> Result<Books, FeedError> {
        let states = self.states(read)?;
        let usd_tokens = usd_stablecoins_for_chain(self.book_config.chain).unwrap_or_default();
        let bids: Vec<(Bytes, Bytes, Levels)> = states
            .iter()
            .filter_map(|(_, state)| {
                let levels = human_levels(state, &state.bids)?;
                Some((state.base_token.address.clone(), state.quote_token.address.clone(), levels))
            })
            .collect();
        let updated_at = i64::try_from(read.timestamp)
            .ok()
            .and_then(|seconds| DateTime::from_timestamp(seconds, 0));
        let mut books = Books::new();
        for (market_read, state) in states {
            let orderbook = market_read.market.orderbook;
            // A pair could be listed on two proxies, each its own market, so the proxy is part of
            // the id.
            let component_id = maker_component_id(
                PROTOCOL_SYSTEM,
                &state.base_token.address,
                &state.quote_token.address,
                &orderbook.to_string(),
            );
            let Some(tvl) = tvl_usd(&state, &usd_tokens, &bids) else {
                debug!(%component_id, "skipping Hanji market whose quote token has no USD price");
                continue;
            };
            if !self
                .book_config
                .clears_min_tvl(tvl, &component_id)
            {
                continue;
            }
            let mut book = pair_book(
                PROTOCOL_SYSTEM,
                PROTOCOL_TYPE,
                self.book_config.chain,
                component_id,
                state,
                updated_at,
            );
            book.component
                .static_attributes
                .insert(ORDERBOOK_ATTRIBUTE.to_string(), Bytes::from(orderbook.to_vec()));
            books.insert(book);
        }
        Ok(books)
    }

    /// The market's state; `None`, logged, when its tokens are not served or neither side of its
    /// book holds a level; an error when the chain reports it malformed.
    fn state(
        &self,
        market_read: &MarketRead,
        native: &Bytes,
    ) -> Result<Option<HanjiState>, SimulationError> {
        let market = &market_read.market;
        let (base, quote) = market.published_tokens(native);
        let Some((base_token, quote_token)) = self
            .book_config
            .pair_tokens(&base, &quote)
        else {
            debug!(orderbook = %market.orderbook, %base, %quote, "skipping Hanji market of unserved tokens");
            return Ok(None);
        };
        if market_read.asks.is_empty() && market_read.bids.is_empty() {
            debug!(orderbook = %market.orderbook, "skipping Hanji market with an empty book");
            return Ok(None);
        }
        let state = HanjiState {
            orderbook: market.orderbook,
            base_token: base_token.clone(),
            quote_token: quote_token.clone(),
            scaling_x: market_read.config.scaling_x,
            scaling_y: market_read.config.scaling_y,
            fee_rate: market_read.config.fee_rate,
            first_level_gas: market.first_level_gas,
            asks: market_read.asks.clone(),
            bids: market_read.bids.clone(),
        };
        state.validated().map(Some)
    }
}

/// One side of `state`'s book in whole tokens: base quantities, priced in quote per base. `None`
/// for an empty side or one that does not convert.
fn human_levels(state: &HanjiState, side: &[Level]) -> Option<Levels> {
    let base_unit = 10f64.powf(f64::from(state.base_token.decimals));
    let quote_unit = 10f64.powf(f64::from(state.quote_token.decimals));
    let scaling_x = u256_to_f64(state.scaling_x).ok()?;
    let scaling_y = u256_to_f64(state.scaling_y).ok()?;
    let levels = side
        .iter()
        .map(|level| {
            Some(PriceLevel {
                quantity: u256_to_f64(level.shares).ok()? * scaling_x / base_unit,
                price: u256_to_f64(level.price).ok()? * scaling_y / quote_unit * base_unit /
                    scaling_x,
            })
        })
        .collect::<Option<Vec<_>>>()?;
    Levels::new(levels)
        .ok()
        .filter(|levels| !levels.is_empty())
}

/// The book's depth on both sides, in USD: valued in its quote token, then converted through the
/// bids of a market that sells the quote token for a USD stablecoin (see [`tvl_in_usd`]). `None`
/// when the quote token is neither a stablecoin nor sold for one in `bids`.
fn tvl_usd(
    state: &HanjiState,
    usd_tokens: &HashSet<Bytes>,
    bids: &[(Bytes, Bytes, Levels)],
) -> Option<f64> {
    let notional =
        |side: &[Level]| human_levels(state, side).map_or(0.0, |levels| levels.notional());
    let raw_tvl = notional(&state.asks) + notional(&state.bids);
    tvl_in_usd(
        raw_tvl,
        &state.quote_token.address,
        usd_tokens,
        bids.iter()
            .map(|(base, quote, levels)| (base, quote, levels)),
    )
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::Ordering;

    use rstest::rstest;
    use tycho_common::models::{token::Token, Chain};

    use super::*;
    use crate::pamm::protocols::hanji::{
        state::Level,
        test_support::{
            book_config, cbbtc, eth, fixture, levels, source, state, usdc, Caller, FakeNode, Rates,
            CBBTC_ETH, CBBTC_USDC, ETH_USDC, MARKETS_API, NVDA_USDC,
        },
    };

    fn component_id(base: &Token, quote: &Token, orderbook: Address) -> String {
        maker_component_id(PROTOCOL_SYSTEM, &base.address, &quote.address, &orderbook.to_string())
            .to_string()
    }

    fn recorded_bids(orderbook: Address, caller: Caller) -> Vec<Level> {
        let fixture = fixture();
        levels(
            &fixture
                .market(orderbook)
                .books
                .of(caller)
                .unwrap()
                .bids,
        )
    }

    fn published_bids(snapshot: &BookSnapshot<ReceivedAt>, id: &str) -> Vec<Level> {
        snapshot.books[id]
            .state
            .as_any()
            .downcast_ref::<HanjiState>()
            .unwrap()
            .bids
            .clone()
    }

    /// A node, a source reading it for Tycho's router at the recorded block, and the server they
    /// talk through.
    async fn served(
        node: FakeNode,
    ) -> (Arc<FakeNode>, HanjiBookSource, crate::snapshot_feed::http::test_support::MockHttpServer)
    {
        let node = Arc::new(node);
        let server = Arc::clone(&node).serve().await;
        let source = source(&server, node.fixture.timestamp * 1_000);
        (node, source, server)
    }

    /// A poll at the recorded block publishes the three markets whose tokens the universe holds,
    /// with ETH as the native token on whichever side it is, the proxy each trades through, and
    /// the book of the contract quoter, which Tycho's router gets while it is not whitelisted, as
    /// at the recorded block.
    #[tokio::test]
    async fn a_poll_publishes_the_markets_of_served_tokens() {
        let (_node, source, _server) = served(FakeNode::new()).await;

        let snapshot = source.fetch().await.unwrap();

        let expected = [
            (component_id(&eth(), &usdc(), ETH_USDC), ETH_USDC),
            (component_id(&cbbtc(), &usdc(), CBBTC_USDC), CBBTC_USDC),
            (component_id(&cbbtc(), &eth(), CBBTC_ETH), CBBTC_ETH),
        ];
        assert_eq!(snapshot.books.len(), expected.len());
        for (id, orderbook) in &expected {
            let book = &snapshot.books[id];
            assert_eq!(book.component.protocol_system, PROTOCOL_SYSTEM);
            assert_eq!(
                book.component.static_attributes[ORDERBOOK_ATTRIBUTE],
                Bytes::from(orderbook.to_vec())
            );
            assert_eq!(published_bids(&snapshot, id), recorded_bids(*orderbook, Caller::Contract));
        }
        let eth_usdc = &snapshot.books[&expected[0].0].component;
        assert_eq!(eth_usdc.tokens, vec![eth(), usdc()]);
    }

    /// Each published state is the market's config and the book its proxy fills the taker
    /// against, field for field: both scalings, the taker's rate (the aggressive commission plus
    /// the passive payout, not the passive commission), and both sides from the same quoter.
    #[rstest]
    #[case::contract_taker(false, Caller::Contract)]
    #[case::whitelisted_taker(true, Caller::Direct)]
    #[tokio::test]
    async fn a_published_state_is_the_config_and_the_takers_book(
        #[case] whitelisted: bool,
        #[case] book: Caller,
    ) {
        let node = FakeNode { rates: Some(Rates::DISTINCT), ..FakeNode::new() };
        if whitelisted {
            node.whitelist_the_router_everywhere();
        }
        let (_node, source, _server) = served(node).await;

        let snapshot = source.fetch().await.unwrap();

        for (base, quote, orderbook) in
            [(eth(), usdc(), ETH_USDC), (cbbtc(), usdc(), CBBTC_USDC), (cbbtc(), eth(), CBBTC_ETH)]
        {
            let published = snapshot.books[&component_id(&base, &quote, orderbook)]
                .state
                .as_any()
                .downcast_ref::<HanjiState>()
                .unwrap()
                .clone();
            let mut expected = state(orderbook, book);
            expected.fee_rate = Rates::DISTINCT.taker();
            assert_eq!(published, expected, "{orderbook}");
        }
    }

    /// The TVL floor applies in USD: cbBTC/ETH's depth, valued in ETH, is converted through
    /// ETH/USDC's bids. At the recorded block every book is worth more than 100k USD and less
    /// than 100M.
    #[test]
    fn the_tvl_floor_is_applied_in_usd() {
        let fixture = fixture();
        let read = fixture.read(Caller::Contract);
        let published = |min_tvl_usd| {
            HanjiBookAssembler { book_config: BookFeedConfig { min_tvl_usd, ..book_config() } }
                .books(&read)
                .unwrap()
                .into_map()
                .len()
        };

        assert_eq!(published(100_000.0), 3);
        assert_eq!(published(100_000_000.0), 0);
    }

    /// A read whose every market is malformed fails rather than publishing nothing; one malformed
    /// market among others is left out.
    #[test]
    fn a_read_of_malformed_markets_fails() {
        let fixture = fixture();
        let assembler = HanjiBookAssembler { book_config: book_config() };
        let mut read = fixture.read(Caller::Contract);
        read.markets[0].config.scaling_x = alloy::primitives::U256::ZERO;
        let served = assembler.states(&read).unwrap().len();
        for market in &mut read.markets {
            market.config.scaling_x = alloy::primitives::U256::ZERO;
        }

        let all_malformed = assembler.states(&read);

        assert_eq!(served, 2);
        assert!(matches!(all_malformed, Err(FeedError::Parsing(_))));
    }

    #[test]
    fn a_market_with_an_empty_book_is_not_published() {
        let fixture = fixture();
        let mut read = fixture.read(Caller::Contract);
        for market in &mut read.markets {
            market.asks.clear();
            market.bids.clear();
        }

        let books = HanjiBookAssembler { book_config: book_config() }
            .books(&read)
            .unwrap();

        assert!(books.into_map().is_empty());
    }

    /// A read whose block trails the clock by the allowed lag is published; one more millisecond
    /// fails the poll.
    #[rstest]
    #[case::at_the_allowed_lag(MAX_READ_LAG_MS, true)]
    #[case::past_the_allowed_lag(MAX_READ_LAG_MS + 1, false)]
    #[tokio::test]
    async fn a_lagging_node_fails_the_poll(#[case] lag_ms: u64, #[case] published: bool) {
        let node = Arc::new(FakeNode::new());
        let server = Arc::clone(&node).serve().await;
        let source = source(&server, node.fixture.timestamp * 1_000 + lag_ms);

        let result = source.fetch().await;

        assert_eq!(result.is_ok(), published);
        assert!(result.is_ok() || matches!(result, Err(FeedError::Connection(_))));
    }

    /// The lag is measured just before the read is sent: a read that takes 500 ms to answer does
    /// not count, so a node 250 ms inside the allowed lag when the read leaves is published.
    #[tokio::test]
    async fn the_lag_is_measured_when_the_read_is_sent() {
        let node = Arc::new(FakeNode::new());
        *node.node_delay.lock().unwrap() = Duration::from_millis(500);
        let server = Arc::clone(&node).serve().await;
        let started = std::time::Instant::now();
        let start_ms = node.fixture.timestamp * 1_000 + MAX_READ_LAG_MS - 250;
        let mut source = source(&server, start_ms);
        source.clock =
            Arc::new(move || start_ms + u64::try_from(started.elapsed().as_millis()).unwrap());

        let result = source.fetch().await;

        assert!(result.is_ok(), "{result:?}");
    }

    #[tokio::test]
    async fn a_node_answering_from_an_older_block_fails_the_poll() {
        let (node, source, _server) = served(FakeNode::new()).await;
        source.fetch().await.unwrap();

        node.block
            .fetch_sub(1, Ordering::SeqCst);
        let result = source.fetch().await;

        assert!(matches!(result, Err(FeedError::Connection(_))));
    }

    #[tokio::test]
    async fn a_node_on_another_chain_ends_the_feed() {
        let (_node, source, _server) = served(FakeNode { chain_id: 1, ..FakeNode::new() }).await;

        let result = source.fetch().await;

        assert!(matches!(result, Err(FeedError::Fatal(_))));
    }

    /// One market's proxy reverting leaves it out; the others are still published.
    #[tokio::test]
    async fn a_reverting_market_is_left_out() {
        let mut node = FakeNode::new();
        node.reverting.insert(CBBTC_USDC);
        let (_node, source, _server) = served(node).await;

        let snapshot = source.fetch().await.unwrap();

        assert_eq!(snapshot.books.len(), 2);
        assert!(!snapshot
            .books
            .contains_key(&component_id(&cbbtc(), &usdc(), CBBTC_USDC)));
    }

    /// A proxy whose config puts native ETH on the other side than the deployment is left out.
    #[tokio::test]
    async fn a_market_whose_config_moves_the_native_side_is_left_out() {
        let mut node = FakeNode::new();
        node.native_flipped.insert(CBBTC_ETH);
        let (_node, source, _server) = served(node).await;

        let snapshot = source.fetch().await.unwrap();

        assert_eq!(snapshot.books.len(), 2);
        assert!(!snapshot
            .books
            .contains_key(&component_id(&cbbtc(), &eth(), CBBTC_ETH)));
    }

    /// A poll where no market reads cleanly fails instead of publishing nothing.
    #[tokio::test]
    async fn a_poll_where_no_market_reads_fails() {
        let mut node = FakeNode::new();
        node.reverting = BASE_DEPLOYMENT
            .markets
            .iter()
            .map(|market| market.orderbook)
            .collect();
        let (_node, source, _server) = served(node).await;

        assert!(matches!(source.fetch().await, Err(FeedError::Parsing(_))));
    }

    /// A proxy whose CLOB getter reverts is left out; the others are still published.
    #[tokio::test]
    async fn a_market_whose_wiring_does_not_read_is_left_out() {
        let mut node = FakeNode::new();
        node.unwired.insert(CBBTC_USDC);
        let (_node, source, _server) = served(node).await;

        let snapshot = source.fetch().await.unwrap();

        assert_eq!(snapshot.books.len(), 2);
        assert!(!snapshot
            .books
            .contains_key(&component_id(&cbbtc(), &usdc(), CBBTC_USDC)));
    }

    /// A proxy whose config names other tokens than the deployment is left out.
    #[tokio::test]
    async fn a_market_whose_config_disagrees_with_the_deployment_is_left_out() {
        let mut node = FakeNode::new();
        node.misreporting.insert(CBBTC_USDC);
        let (_node, source, _server) = served(node).await;

        let snapshot = source.fetch().await.unwrap();

        assert_eq!(snapshot.books.len(), 2);
        assert!(!snapshot
            .books
            .contains_key(&component_id(&cbbtc(), &usdc(), CBBTC_USDC)));
    }

    /// Every poll asks the node twice: once for the read and once for the batch of
    /// implementations.
    #[tokio::test]
    async fn each_poll_reads_the_node_twice() {
        let (_node, source, server) = served(FakeNode::new()).await;

        for _ in 0..3 {
            source.fetch().await.unwrap();
        }

        assert_eq!(server.request_count(), 3 * 2);
    }

    /// Once the proxies whitelist the taker, they fill it against FastQuoter's book, and the feed
    /// publishes that one from the next poll.
    #[tokio::test]
    async fn a_whitelisted_taker_gets_the_fastquoter_book() {
        let (node, source, _server) = served(FakeNode::new()).await;
        let id = component_id(&eth(), &usdc(), ETH_USDC);
        let before = source.fetch().await.unwrap();

        node.whitelist_the_router_everywhere();
        node.block
            .fetch_add(1, Ordering::SeqCst);
        let after = source.fetch().await.unwrap();

        assert_eq!(published_bids(&before, &id), recorded_bids(ETH_USDC, Caller::Contract));
        assert_eq!(published_bids(&after, &id), recorded_bids(ETH_USDC, Caller::Direct));
    }

    /// A market the deployment does not list (the tokenized equities) is not published, even
    /// with its tokens served.
    #[tokio::test]
    async fn a_market_the_deployment_does_not_list_is_not_published() {
        let (_node, mut source, _server) = served(FakeNode::new()).await;
        let nvda = Token::new(
            &Bytes::from("0xb20000000000000000000078ee7ce2fe4908108c"),
            "NVDAc",
            8,
            0,
            &[Some(10_000)],
            Chain::Base,
            100,
        );
        let mut tokens = (*book_config().tokens).clone();
        tokens.insert(nvda.address.clone(), nvda.clone());
        source.assembler.book_config.tokens = Arc::new(tokens);

        let snapshot = source.fetch().await.unwrap();

        assert!(!snapshot
            .books
            .contains_key(&component_id(&nvda, &usdc(), NVDA_USDC)));
        assert_eq!(snapshot.books.len(), 3);
    }

    /// A paused proxy fills nothing, though its quoters still report a book: it is left out, and
    /// the others are still published.
    #[tokio::test]
    async fn a_paused_market_is_left_out() {
        let mut node = FakeNode::new();
        node.paused.insert(CBBTC_USDC);
        let (_node, source, _server) = served(node).await;

        let snapshot = source.fetch().await.unwrap();

        assert_eq!(snapshot.books.len(), 2);
        assert!(!snapshot
            .books
            .contains_key(&component_id(&cbbtc(), &usdc(), CBBTC_USDC)));
    }

    /// A proxy that starts naming another quoter or CLOB is withheld from the read that sees
    /// the change, while the others are published, and published again from the read that sees
    /// it name the pinned ones.
    #[rstest]
    #[case::another_contract_quoter(Wiring::ContractQuoter)]
    #[case::no_contract_quoter(Wiring::NoContractQuoter)]
    #[case::another_clob(Wiring::Clob)]
    #[tokio::test]
    async fn a_rewired_market_is_withheld_until_it_names_the_pinned_contracts(
        #[case] change: Wiring,
    ) {
        let (node, source, _server) = served(FakeNode::new()).await;
        let id = component_id(&cbbtc(), &usdc(), CBBTC_USDC);
        let other = node
            .fixture
            .market(CBBTC_ETH)
            .wiring
            .lob;
        let before = source.fetch().await.unwrap();

        match change {
            Wiring::ContractQuoter => {
                let fastquoter = BASE_DEPLOYMENT.quoters.fast;
                node.rewired
                    .lock()
                    .unwrap()
                    .insert(CBBTC_USDC, fastquoter);
            }
            Wiring::NoContractQuoter => {
                node.rewired
                    .lock()
                    .unwrap()
                    .insert(CBBTC_USDC, Address::ZERO);
            }
            Wiring::Clob => {
                node.relinked
                    .lock()
                    .unwrap()
                    .insert(CBBTC_USDC, other);
            }
        }
        node.block
            .fetch_add(1, Ordering::SeqCst);
        let changed = source.fetch().await.unwrap();
        node.rewired.lock().unwrap().clear();
        node.relinked.lock().unwrap().clear();
        node.block
            .fetch_add(1, Ordering::SeqCst);
        let restored = source.fetch().await.unwrap();

        assert!(before.books.contains_key(&id));
        assert_eq!(changed.books.len(), 2);
        assert!(!changed.books.contains_key(&id));
        assert_eq!(published_bids(&restored, &id), recorded_bids(CBBTC_USDC, Caller::Contract));
    }

    /// What a test changes in a proxy's wiring.
    #[derive(Debug, Clone, Copy)]
    enum Wiring {
        ContractQuoter,
        NoContractQuoter,
        Clob,
    }

    /// A market whose proxy or CLOB is upgraded to an implementation not pinned is withheld from
    /// the poll that reads the upgrade, while the others are published, and published again once
    /// it runs the pinned one.
    #[rstest]
    #[case::proxy(false)]
    #[case::clob(true)]
    #[tokio::test]
    async fn an_upgraded_market_is_withheld_until_it_runs_the_pinned_implementation(
        #[case] clob: bool,
    ) {
        let (node, source, _server) = served(FakeNode::new()).await;
        let id = component_id(&cbbtc(), &usdc(), CBBTC_USDC);
        let market = BASE_DEPLOYMENT.markets[1];
        assert_eq!(market.orderbook, CBBTC_USDC);
        let (upgraded, pinned) = if clob {
            (market.clob, market.clob_implementation)
        } else {
            (market.orderbook, market.orderbook_implementation)
        };
        let before = source.fetch().await.unwrap();

        node.implementations
            .lock()
            .unwrap()
            .insert(upgraded, Address::repeat_byte(0x11));
        node.block
            .fetch_add(1, Ordering::SeqCst);
        let withheld = source.fetch().await.unwrap();
        node.implementations
            .lock()
            .unwrap()
            .insert(upgraded, pinned);
        node.block
            .fetch_add(1, Ordering::SeqCst);
        let restored = source.fetch().await.unwrap();

        assert!(before.books.contains_key(&id));
        assert_eq!(withheld.books.len(), 2);
        assert!(!withheld.books.contains_key(&id));
        assert!(restored.books.contains_key(&id));
    }

    /// The LPManager holds every market's inventory: while it runs an implementation not pinned,
    /// every market is withheld.
    #[tokio::test]
    async fn an_upgraded_lp_manager_withholds_every_market() {
        let node = FakeNode::new();
        let (lp_manager, _) = BASE_DEPLOYMENT.shared[0];
        node.implementations
            .lock()
            .unwrap()
            .insert(lp_manager, Address::repeat_byte(0x11));
        let (_node, source, _server) = served(node).await;

        let snapshot = source.fetch().await.unwrap();

        assert!(snapshot.books.is_empty());
    }

    /// Withholding the markets that read cleanly publishes nothing rather than failing the poll,
    /// which would only back the feed off, even when the other markets failed to read.
    #[tokio::test]
    async fn a_poll_whose_readable_markets_are_upgraded_publishes_nothing() {
        let mut node = FakeNode::new();
        node.reverting.insert(CBBTC_USDC);
        for implementation in node
            .implementations
            .get_mut()
            .unwrap()
            .values_mut()
        {
            *implementation = Address::repeat_byte(0x11);
        }
        let (_node, source, _server) = served(node).await;

        let snapshot = source.fetch().await.unwrap();

        assert!(snapshot.books.is_empty());
    }

    /// A node that cannot report the implementations fails the poll: nothing is published that
    /// could not be checked.
    #[tokio::test]
    async fn unreadable_implementations_fail_the_poll() {
        let node = FakeNode::new();
        node.storage_failing
            .store(true, Ordering::SeqCst);
        let (_node, source, _server) = served(node).await;

        let result = source.fetch().await;

        assert!(matches!(result, Err(FeedError::Connection(_))), "{result:?}");
    }

    /// Against Base mainnet: a poll publishes every market of the deployment, so each one's
    /// proxy and CLOB still run and name what is pinned.
    #[tokio::test]
    #[ignore = "reads Base mainnet; set BASE_RPC_URL"]
    async fn live_markets_run_the_pinned_implementations() {
        let url = std::env::var("BASE_RPC_URL").expect("BASE_RPC_URL not set");
        let feed = HanjiFeedBuilder::new(book_config(), url)
            .build()
            .unwrap();

        let snapshot = feed.source.fetch().await.unwrap();

        assert_eq!(
            snapshot.books.len(),
            BASE_DEPLOYMENT.markets.len(),
            "{:?}",
            snapshot.books.keys()
        );
    }

    /// Against Hanji's aggregator API and Base mainnet: every market the API lists whose proxy
    /// names the pinned contract quoter, as the deployment's markets do, is in the deployment
    /// with the tokens and native side the API gives it, and every market of the deployment is
    /// still listed. A market the API adds fails this test until its fills are recorded and it
    /// is pinned; one the API drops fails it until the deployment drops it. The tokenized
    /// equities name no contract quoter and are not served.
    #[tokio::test]
    #[ignore = "reads Hanji's API and Base mainnet; set BASE_RPC_URL"]
    async fn live_the_deployment_lists_every_market_hanji_serves() {
        use alloy::{
            providers::{Provider, RootProvider},
            rpc::types::{TransactionInput, TransactionRequest},
            sol_types::SolValue,
        };

        use crate::pamm::protocols::hanji::{market::NativeSide, reader::CONTRACT_QUOTER_SELECTOR};

        let url = std::env::var("BASE_RPC_URL").expect("BASE_RPC_URL not set");
        let provider: RootProvider = RootProvider::new_http(url.parse().unwrap());
        let listed: Vec<serde_json::Value> = reqwest::Client::new()
            .get(MARKETS_API)
            .timeout(Duration::from_secs(10))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        let address = |value: &serde_json::Value| -> Address {
            serde_json::from_value(value.clone()).unwrap()
        };
        let weth = Address::from_slice(
            &Chain::Base
                .wrapped_native_token()
                .unwrap()
                .address,
        );

        let mut missing = Vec::new();
        let mut listed_orderbooks = Vec::new();
        for entry in &listed {
            let orderbook = address(&entry["orderbookAddress"]);
            listed_orderbooks.push(orderbook);
            let request = TransactionRequest::default()
                .to(orderbook)
                .input(TransactionInput::new(CONTRACT_QUOTER_SELECTOR.to_vec().into()));
            let answer = provider.call(request).await.unwrap();
            let contract_quoter = Address::abi_decode(&answer).unwrap();
            if contract_quoter != BASE_DEPLOYMENT.quoters.contract {
                continue;
            }
            let Some(market) = BASE_DEPLOYMENT
                .markets
                .iter()
                .find(|market| market.orderbook == orderbook)
            else {
                missing.push(entry.clone());
                continue;
            };
            let (base, quote) = (&entry["baseToken"], &entry["quoteToken"]);
            let native = match (base["isNative"].as_bool(), quote["isNative"].as_bool()) {
                (Some(true), _) => NativeSide::X,
                (_, Some(true)) => NativeSide::Y,
                _ => NativeSide::None,
            };
            assert_eq!(
                (address(&base["contractAddress"]), address(&quote["contractAddress"]), native),
                (market.token_x, market.token_y, market.native),
                "{}: the API lists it differently",
                market.name
            );
            let native_token = match native {
                NativeSide::None => None,
                NativeSide::X => Some(market.token_x),
                NativeSide::Y => Some(market.token_y),
            };
            assert!(native_token.is_none_or(|token| token == weth), "{}", market.name);
        }

        assert!(missing.is_empty(), "the API lists markets the deployment lacks: {missing:#?}");
        for market in BASE_DEPLOYMENT.markets {
            assert!(
                listed_orderbooks.contains(&market.orderbook),
                "{} ({}) is no longer listed",
                market.name,
                market.orderbook
            );
        }
    }

    #[test]
    fn the_builder_refuses_other_chains_and_bad_input() {
        let rpc = "http://localhost:8545".to_string();
        let on_ethereum = BookFeedConfig { chain: Chain::Ethereum, ..book_config() };

        let other_chain = HanjiFeedBuilder::new(on_ethereum, rpc.clone()).build();
        let bad_url = HanjiFeedBuilder::new(book_config(), "not a url".into()).build();
        let bad_taker = HanjiFeedBuilder::new(book_config(), rpc.clone())
            .taker(Bytes::from("0x1234"))
            .build();

        assert!(matches!(other_chain, Err(FeedError::InvalidInput(_))));
        assert!(matches!(bad_url, Err(FeedError::InvalidInput(_))));
        assert!(matches!(bad_taker, Err(FeedError::InvalidInput(_))));
        assert!(HanjiFeedBuilder::new(book_config(), rpc)
            .build()
            .is_ok());
    }

    /// The RPC URL commonly carries a key: neither the feed's `Debug` output nor a failed poll's
    /// error repeats it.
    #[tokio::test]
    async fn the_rpc_url_stays_out_of_debug_output_and_errors() {
        let rpc = "http://127.0.0.1:1/secret-key".to_string();
        let feed = HanjiFeedBuilder::new(book_config(), rpc)
            .build()
            .unwrap();
        let reader = feed.source.reader.clone();

        let debug = format!("{feed:?}");
        let error = reader
            .read()
            .await
            .unwrap_err()
            .to_string();

        assert!(!debug.contains("secret-key"), "{debug}");
        assert!(!error.contains("secret-key"), "{error}");
    }
}
