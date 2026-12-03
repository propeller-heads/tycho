//! BaiBai v2.2's book feed: polls the Base deployment over JSON-RPC and publishes every poll as a
//! complete [`BookSnapshot`].

use std::{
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
use tycho_common::Bytes;

use crate::{
    book::{
        component::{pair_book, pair_component_id, PairState},
        BookFeedConfig, BookSnapshot, Books, ReceivedAt,
    },
    pamm::protocols::baibai::{
        math::{block_age, unpack_word},
        reader::{BaibaiReader, BookRead, PairRead, VaultAvailability, STATUS_CUSTOM_PRICER},
        state::{BaibaiState, VaultPairState},
        Deployment, BASE_ATTRIBUTE, BASE_DEPLOYMENT, BASE_FALLBACK_ROUTER, BASE_ROUTER,
        FALLBACK_PROTOCOL_SYSTEM, KINKED_CURVE_PRICER_VERSION, PROTOCOL_SYSTEM, PROTOCOL_TYPE,
        QUOTE_ATTRIBUTE,
    },
    snapshot_feed::{
        errors::FeedError,
        http::{default_http_feed_config, run_http_poll_feed, HttpFeedConfig, HttpSource},
        Publisher, SnapshotFeed,
    },
};

/// How many seconds a read's block timestamp may trail the wall clock. Past it the node is
/// lagging, and quotes it reports live may already have expired on chain.
const MAX_READ_LAG_SECS: u64 = 4;

/// How many seconds past now a quote must stay live to be published: the time for a swap priced
/// from it to be sent and land.
const FILL_MARGIN_SECS: u64 = 2;

/// Base L2 produces 200 ms blocks (5 blocks per second).
const BASE_BLOCKS_PER_SEC: u64 = 5;

/// BaiBai's book feed. Built through [`BaibaiFeedBuilder`]. Neither its `Debug` output nor its
/// errors carry the RPC URL, which commonly carries a key.
#[derive(Debug, Clone)]
pub struct BaibaiFeed {
    feed_config: HttpFeedConfig,
    source: BaibaiBookSource,
}

/// Builds a [`BaibaiFeed`] from the shared [`BookFeedConfig`] and a Base JSON-RPC URL. Every
/// steady-state poll sends one JSON-RPC batch at the latest block (one `eth_call` to Multicall3,
/// one `eth_getStorageAt` for `BaibaiEntrypoint`'s EIP-1967 implementation slot, and one
/// `eth_getStorageAt` per `(vault, base)` for `PropVaultBase._pairs[base]` status flags), so a
/// full node is enough.
pub struct BaibaiFeedBuilder {
    book_config: BookFeedConfig,
    rpc_url: String,
    bases: Option<Vec<Bytes>>,
    taker: Bytes,
    protocol_system: &'static str,
    feed_config: HttpFeedConfig,
}

impl BaibaiFeedBuilder {
    pub fn new(book_config: BookFeedConfig, rpc_url: String) -> Self {
        Self {
            book_config,
            rpc_url,
            bases: None,
            taker: Bytes::from(BASE_ROUTER.to_vec()),
            protocol_system: PROTOCOL_SYSTEM,
            feed_config: Self::default_feed_config(),
        }
    }

    /// Restricts the feed to an explicit list of base tokens instead of discovering every base
    /// from `BaibaiRouterV2.routedBases()`. A base with no registered vaults is skipped every poll.
    pub fn bases(mut self, bases: Vec<Bytes>) -> Self {
        self.bases = Some(bases);
        self
    }

    /// The address that calls BaiBai's entrypoint, replacing Tycho's router on Base. Each vault
    /// can configure a per-caller surcharge (`callerSurchargePips(taker, base)`) and the books are
    /// priced with this caller's, so set it when swaps go through another router.
    pub fn taker(mut self, taker: Bytes) -> Self {
        self.taker = taker;
        self
    }

    /// Settles this venue's swaps through Tycho's `BaibaiFallbackRouter`, which retries against a
    /// solver-named fallback pool when the venue reverts. Components then carry
    /// [`FALLBACK_PROTOCOL_SYSTEM`] rather than [`PROTOCOL_SYSTEM`], which is what selects the
    /// fallback encoder, and the books are priced with the surcharge each vault charges that
    /// router. A later [`taker`](Self::taker) overrides the taker. Off by default.
    pub fn with_fallback_router(mut self) -> Self {
        self.protocol_system = FALLBACK_PROTOCOL_SYSTEM;
        self.taker = Bytes::from(BASE_FALLBACK_ROUTER.to_vec());
        self
    }

    /// Tune the poll loop (poll cadence, request timeout, failure limit).
    pub fn feed_config(mut self, feed_config: HttpFeedConfig) -> Self {
        self.feed_config = feed_config;
        self
    }

    /// The feed tuning a new builder starts from, set by BaiBai's quote TTLs rather than Base's
    /// block cadence.
    ///
    /// Posters refresh quotes roughly every second and each pair enforces a hard block expiry
    /// (`maxAgeBlocks`, e.g. 24 blocks / ~4.8 s for WETH). The feed polls every second, gives a
    /// poll 2 s, and withdraws books 4 s after their last refresh.
    pub fn default_feed_config() -> HttpFeedConfig {
        HttpFeedConfig {
            poll_interval: Duration::from_secs(1),
            request_timeout: Duration::from_secs(2),
            max_snapshot_age: Some(Duration::from_secs(MAX_READ_LAG_SECS)),
            ..default_http_feed_config()
        }
    }

    /// Fails for a chain other than Base, the only one BaiBai is deployed on, for an RPC URL
    /// that is not one, for an empty explicit base list, and for bases or a taker that are not
    /// addresses. The node's chain is checked on every poll, which fails fatally when the node
    /// serves another one.
    pub fn build(self) -> Result<BaibaiFeed, FeedError> {
        let deployment = BASE_DEPLOYMENT;
        if self.book_config.chain != deployment.chain {
            return Err(FeedError::InvalidInput(format!(
                "BaiBai is deployed on Base only, not {}",
                self.book_config.chain
            )));
        }
        let rpc_url = Url::parse(&self.rpc_url)
            .map_err(|e| FeedError::InvalidInput(format!("BaiBai RPC URL: {e}")))?;
        let bases = match self.bases {
            Some(bases) if bases.is_empty() => {
                return Err(FeedError::InvalidInput("BaiBai feed has no bases to serve".into()));
            }
            Some(bases) => Some(
                bases
                    .iter()
                    .map(|base| address(base, "base"))
                    .collect::<Result<Vec<_>, _>>()?,
            ),
            None => None,
        };
        let taker = address(&self.taker, "taker")?;
        Ok(BaibaiFeed {
            feed_config: self.feed_config,
            source: BaibaiBookSource {
                reader: BaibaiReader::new(rpc_url, deployment, bases, taker),
                assembler: BaibaiBookAssembler {
                    book_config: self.book_config,
                    deployment,
                    protocol_system: self.protocol_system,
                },
                clock: Arc::new(unix_now),
                last_block: Arc::new(AtomicU64::new(0)),
            },
        })
    }
}

fn address(bytes: &Bytes, what: &str) -> Result<Address, FeedError> {
    Address::try_from(bytes.as_ref()).map_err(|e| {
        FeedError::InvalidInput(format!("BaiBai {what} {bytes} is not an address: {e}"))
    })
}

impl SnapshotFeed for BaibaiFeed {
    type Snapshot = BookSnapshot<ReceivedAt>;
    type Error = FeedError;

    fn run(
        self,
        publisher: Publisher<Self::Snapshot>,
    ) -> impl Future<Output = Result<(), FeedError>> + Send + 'static {
        run_http_poll_feed(self.feed_config, publisher, self.source)
    }
}

/// One poll: every routed/configured pair read from the chain and turned into books.
#[derive(Clone, derive_more::Debug)]
pub(super) struct BaibaiBookSource {
    pub(super) reader: BaibaiReader,
    pub(super) assembler: BaibaiBookAssembler,
    /// The current Unix time in seconds.
    #[debug(skip)]
    pub(super) clock: Arc<dyn Fn() -> u64 + Send + Sync>,
    /// The newest block a poll has read, so that a node answering from an older one is caught.
    pub(super) last_block: Arc<AtomicU64>,
}

impl HttpSource for BaibaiBookSource {
    type Snapshot = BookSnapshot<ReceivedAt>;

    /// A read that fails fails the poll, and so does one from a block older than a previous
    /// poll's or more than [`MAX_READ_LAG_SECS`] behind the wall clock: a load-balanced or
    /// lagging node would otherwise roll the books back or publish quotes expired on chain.
    /// Pairs with no live, supported vaults are left out of the snapshot, so a poll whose every
    /// quote has expired withdraws every pair.
    async fn fetch(&self) -> Result<BookSnapshot<ReceivedAt>, FeedError> {
        let read = self.reader.read().await?;
        let now = (self.clock)();
        if now > read.timestamp + MAX_READ_LAG_SECS {
            return Err(FeedError::Connection(format!(
                "BaiBai node is {} s behind: its latest block {} is from {}",
                now - read.timestamp,
                read.block_number,
                read.timestamp
            )));
        }
        let newest = self
            .last_block
            .fetch_max(read.block_number, Ordering::Relaxed);
        if read.block_number < newest {
            return Err(FeedError::Connection(format!(
                "BaiBai node answered from block {}, older than block {newest} already read",
                read.block_number
            )));
        }
        Ok(BookSnapshot::received_now(self.assembler.books(&read, now)))
    }
}

fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs())
}

/// Turns one [`BookRead`] into books: one per pair between served tokens whose vaults are
/// approved, run the pinned `KinkedCurvePricer` v1, clear the TVL floor, and stay live for
/// [`FILL_MARGIN_SECS`].
#[derive(Debug, Clone)]
pub(super) struct BaibaiBookAssembler {
    pub(super) book_config: BookFeedConfig,
    pub(super) deployment: Deployment,
    pub(super) protocol_system: &'static str,
}

impl BaibaiBookAssembler {
    /// The books of `read`, projecting quote age to `now` (Unix seconds) or the read's block
    /// timestamp, whichever is later.
    pub(super) fn books(&self, read: &BookRead, now: u64) -> Books {
        let mut books = Books::new();
        let eval_now = now.max(read.timestamp);
        for pair in &read.pairs {
            let Some((state, min_age_blocks)) = self.state(read, pair, eval_now) else {
                continue;
            };
            let base = state.base_token.address.clone();
            let quote = state.quote_token.address.clone();
            let component_id = pair_component_id(PROTOCOL_SYSTEM, &base, &quote);
            if !self
                .book_config
                .clears_min_tvl(state.tvl_usd(), &component_id)
            {
                continue;
            }
            let updated_secs = read
                .timestamp
                .saturating_sub(u64::from(min_age_blocks) / BASE_BLOCKS_PER_SEC);
            let updated_at = i64::try_from(updated_secs)
                .ok()
                .and_then(|seconds| DateTime::from_timestamp(seconds, 0));
            let mut book = pair_book(
                self.protocol_system,
                PROTOCOL_TYPE,
                self.book_config.chain,
                component_id,
                state,
                updated_at,
            );
            let attributes = &mut book.component.static_attributes;
            attributes.insert(BASE_ATTRIBUTE.to_string(), base);
            attributes.insert(QUOTE_ATTRIBUTE.to_string(), quote);
            books.insert(book);
        }
        books
    }

    /// The pair's state and freshest quote age (in blocks), or `None` when its tokens are not
    /// served, any registered vault fails closed (unapproved or unknown pricer), or no vault stays
    /// live for [`FILL_MARGIN_SECS`].
    fn state(&self, read: &BookRead, pair: &PairRead, now: u64) -> Option<(BaibaiState, u32)> {
        let base = Bytes::from(pair.base.to_vec());
        let quote = Bytes::from(self.deployment.quote.to_vec());
        let (base_token, quote_token) = self
            .book_config
            .pair_tokens(&base, &quote)?;

        // Fail closed for the whole pair if any registered vault is unapproved or uses an
        // unsupported pricer: the router still evaluates every registered vault during best-of-N,
        // so omitting one while serving another could misprice swaps.
        for v in &pair.vaults {
            if !v.approved {
                warn!(
                    %base,
                    vault = %v.vault,
                    block = read.block_number,
                    "skipping pair with unapproved BaiBai vault"
                );
                return None;
            }
            if v.availability != VaultAvailability::Unlisted {
                // `PropVaultBase._prepare` picks the custom pricing path from the `_CUSTOM_PRICER`
                // flag (`status & 0x80` in `_pairs[base]` slot 0), not from `Pair.pricer`. Check
                // both the status flag and the configured pricer/version.
                if (v.pair_status & STATUS_CUSTOM_PRICER) != 0 ||
                    v.pricer != self.deployment.kinked_curve_pricer ||
                    v.pricer_version != KINKED_CURVE_PRICER_VERSION
                {
                    warn!(
                        %base,
                        vault = %v.vault,
                        status = format_args!("{:#04x}", v.pair_status),
                        pricer = %v.pricer,
                        pricer_version = v.pricer_version,
                        block = read.block_number,
                        "skipping pair with custom or unsupported BaiBai pricer"
                    );
                    return None;
                }
                if !v.word.is_zero() && v.quote_data_len != 32 {
                    warn!(
                        %base,
                        vault = %v.vault,
                        quote_bytes = v.quote_data_len,
                        block = read.block_number,
                        "skipping pair with non-32-byte quote store payload"
                    );
                    return None;
                }
            }
        }

        // Swaps quoted from this snapshot execute at `read.block_number + 1` at the earliest
        // (matching `TychoStreamDecoder`'s convention for block-sensitive states), so pricing at
        // `execution_block` avoids over-quoting across `effCliff`. The `projected_age` filter below
        // already includes `FILL_MARGIN_SECS` (10 blocks) on top of `read.block_number`.
        let execution_block = read.block_number.saturating_add(1);
        let lag_blocks = now
            .saturating_sub(read.timestamp)
            .saturating_mul(BASE_BLOCKS_PER_SEC);
        let margin_blocks = FILL_MARGIN_SECS * BASE_BLOCKS_PER_SEC;
        let mut live_vaults = Vec::with_capacity(pair.vaults.len());
        let mut min_age: Option<u32> = None;

        for v in &pair.vaults {
            if v.availability != VaultAvailability::Live {
                debug!(
                    %base,
                    vault = %v.vault,
                    availability = ?v.availability,
                    "skipping inactive BaiBai vault"
                );
                continue;
            }
            if v.word.is_zero() {
                debug!(%base, vault = %v.vault, "skipping unquoted BaiBai vault");
                continue;
            }
            let word = unpack_word(v.word);
            let age = block_age(read.block_number, word.block_stamp);
            let projected_age = u64::from(age)
                .saturating_add(lag_blocks)
                .saturating_add(margin_blocks);
            if projected_age > u64::from(v.max_age_blocks) {
                debug!(
                    %base,
                    vault = %v.vault,
                    age,
                    projected_age,
                    max_age = v.max_age_blocks,
                    "skipping expiring BaiBai vault quote"
                );
                continue;
            }
            let vault_state = VaultPairState {
                vault: v.vault,
                pricer: v.pricer,
                pricer_version: v.pricer_version,
                has_b20: v.b20_registry != Address::ZERO,
                ref_sqrt_x96: v.ref_sqrt_x96,
                ref_epoch: v.ref_epoch,
                band_ppm: v.band_ppm,
                offset_step_ppb: v.offset_step_ppb,
                lot: v.lot,
                min_cliff_blocks: v.min_cliff_blocks,
                max_age_blocks: v.max_age_blocks,
                age_step_pips: v.age_step_pips,
                age_slope_pips_per_block: v.age_slope_pips_per_block,
                protocol_fee_pips: v.protocol_fee_pips,
                priority_tip_floor_mwei: v.priority_tip_floor_mwei,
                priority_pips_per_mwei: v.priority_pips_per_mwei,
                priority_cap_pips: v.priority_cap_pips,
                caller_surcharge_pips: v.caller_surcharge_pips,
                cum_atoms: v.cum_atoms,
                protocol_fees_owed: v.protocol_fees_owed,
                base_bucket_avail: v.base_bucket_avail,
                quote_bucket_avail: v.quote_bucket_avail,
                free_base: v.free_base,
                free_quote: v.free_quote,
                word: v.word,
            };
            if let Err(error) = vault_state.validated(execution_block) {
                warn!(
                    %base,
                    vault = %v.vault,
                    block = execution_block,
                    %error,
                    "skipping vault the chain reports malformed"
                );
                continue;
            }
            min_age = Some(min_age.map_or(age, |cur| cur.min(age)));
            live_vaults.push(vault_state);
        }

        if live_vaults.is_empty() {
            return None;
        }
        // Each routed `(base, USDC)` pair is published as its own component matching
        // `BaibaiRouterV2.swapExactAmountIn(base, ...)` and `BaibaiSwapEncoder`. Note that inside
        // a `PropVault`, the quote-token account (`free_quote`, `quote_bucket_avail`,
        // `protocol_fees_owed`) is shared across every pair that vault lists. Today every deployed
        // v2.2 vault lists a single base, so no two published components share a quote account; if
        // a vault later lists multiple bases, two base-selling legs through that vault in the same
        // transaction would share its USDC balance and outflow bucket (modelling shared USDC state
        // in simulation would require vault-level multi-token components routed via
        // `BaibaiRouterV2.swapVault`).
        let state = match (BaibaiState {
            base_token: base_token.clone(),
            quote_token: quote_token.clone(),
            block_number: execution_block,
            vaults: live_vaults,
        }
        .validated())
        {
            Ok(state) => state,
            Err(error) => {
                warn!(
                    %base,
                    block = execution_block,
                    %error,
                    "skipping pair the chain reports malformed"
                );
                return None;
            }
        };
        if state.directions().is_empty() {
            debug!(%base, "skipping BaiBai pair with no active swap direction");
            return None;
        }
        Some((state, min_age.unwrap_or(0)))
    }
}

#[cfg(test)]
mod tests {
    use std::{collections::HashMap, sync::Arc};

    use alloy::{primitives::Address, sol_types::SolCall};
    use rstest::rstest;
    use tycho_common::models::{token::Token, Chain};

    use super::*;
    use crate::{
        book::{chain_without_id, Book},
        pamm::protocols::baibai::{
            reader::{
                callerSurchargePipsCall, factoryCall, getPairStateCall, isApprovedVaultCall,
                isFactoryVaultCall, routedBasesCall, vaultsForCall, DEFAULT_PRICERCall,
                IMPLEMENTATION_SLOT,
            },
            test_support::{
                book_config, bytes, mixed_fixture, nvdac, state_at, token, weth, FakeNode,
            },
            MAX_VAULTS_PER_BASE,
        },
    };

    fn feed(node_url: &str, book_config: BookFeedConfig) -> BaibaiFeed {
        BaibaiFeedBuilder::new(book_config, node_url.to_string())
            .build()
            .unwrap()
    }

    async fn fetch(
        node: FakeNode,
        book_config: BookFeedConfig,
        bases: Option<Vec<Address>>,
    ) -> Result<HashMap<String, Book>, FeedError> {
        let now = node.timestamp;
        let server = node.spawn().await;
        let mut builder = BaibaiFeedBuilder::new(book_config, server.url());
        if let Some(bases) = bases {
            builder = builder.bases(bases.into_iter().map(bytes).collect());
        }
        let mut source = builder.build().unwrap().source;
        source.clock = Arc::new(move || now);
        let snapshot = source.fetch().await?;
        Ok(Arc::try_unwrap(snapshot.books).unwrap())
    }

    async fn books(node: FakeNode, book_config: BookFeedConfig) -> HashMap<String, Book> {
        fetch(node, book_config, None)
            .await
            .unwrap()
    }

    fn quote_token() -> Token {
        token(BASE_DEPLOYMENT.quote)
    }

    /// Auto-discovers `routedBases()` and publishes one book per live pair, labelled for
    /// `tycho-execution`'s BaiBai encoder.
    #[tokio::test]
    async fn every_live_routed_pair_is_published_as_a_book() {
        let node = FakeNode::new();
        let fixture = node.fixture.clone();

        let books = books(node, book_config()).await;

        assert_eq!(books.len(), fixture.pairs.len());
        for pair in &fixture.pairs {
            let base = bytes(pair.base);
            let id = pair_component_id(PROTOCOL_SYSTEM, &base, &quote_token().address);
            let book = &books[&id.to_string()];
            assert_eq!(book.component.protocol_system, PROTOCOL_SYSTEM);
            assert_eq!(book.component.static_attributes[BASE_ATTRIBUTE], base);
            assert_eq!(book.component.static_attributes[QUOTE_ATTRIBUTE], quote_token().address);
            let expected = state_at(&fixture, pair, fixture.block + 1).unwrap();
            assert!(book.state.eq(&expected), "{:?}", book.state);
        }
    }

    /// Quotes are priced for `read.block_number + 1`, the earliest block a swap can execute. When
    /// the word's age crosses `effCliff` between the read block and the next block, the published
    /// book already includes `age_step_pips` instead of over-quoting by +2 bps.
    #[tokio::test]
    async fn books_are_priced_for_next_block_across_age_cliff() {
        use alloy::primitives::U256;
        use num_bigint::BigUint;

        use crate::evm::protocol::u256_num::u256_to_biguint;

        let mut node = FakeNode::new();
        // Keep NVDAc/WETH well inside `maxAgeBlocks` by raising WETH's max_age_blocks for this
        // test so age = effCliff - 1 (16) clears the 10-block fill margin, then step `node.block`
        // to `block_stamp + 16` (one block before WETH's `effCliff = 17`).
        let weth_vault = &mut node.fixture.pairs[0].vaults[0];
        let word = unpack_word(weth_vault.state.word);
        let eff_cliff = word
            .cliff
            .max(weth_vault.state.config.min_cliff_blocks);
        weth_vault.state.config.max_age_blocks = eff_cliff + 20;
        let read_block = u64::from(word.block_stamp) + u64::from(eff_cliff) - 1;
        node.block = read_block;
        let fixture = node.fixture.clone();

        let published = books(node, book_config()).await;
        let weth_id = pair_component_id(PROTOCOL_SYSTEM, &bytes(weth()), &quote_token().address);
        let book = &published[&weth_id.to_string()];

        let weth_token = token(weth());
        let amount_in = U256::from(100_000_000_000_000_000u64); // 0.1 WETH
        let sim_out = book
            .state
            .get_amount_out(u256_to_biguint(amount_in), &weth_token, &quote_token())
            .unwrap()
            .amount;

        let at_read = state_at(&fixture, &fixture.pairs[0], read_block).unwrap();
        let out_at_read = at_read
            .quote_at(amount_in, &weth_token, &quote_token(), read_block, U256::ZERO)
            .unwrap()
            .1
            .amount_out;
        let out_at_next = at_read
            .quote_at(amount_in, &weth_token, &quote_token(), read_block + 1, U256::ZERO)
            .unwrap()
            .1
            .amount_out;

        assert!(out_at_next < out_at_read, "expected age cliff step to lower output at read + 1");
        assert_eq!(sim_out, u256_to_biguint(out_at_next));
        assert_eq!(
            book.state
                .as_any()
                .downcast_ref::<BaibaiState>()
                .unwrap()
                .block_number,
            read_block + 1
        );
        // Verify buy direction too (300 USDC).
        let usdc_in = BigUint::from(300_000_000u64);
        let buy_sim = book
            .state
            .get_amount_out(usdc_in, &quote_token(), &weth_token)
            .unwrap()
            .amount;
        let buy_next = at_read
            .quote_at(
                U256::from(300_000_000u64),
                &quote_token(),
                &weth_token,
                read_block + 1,
                U256::ZERO,
            )
            .unwrap()
            .1
            .amount_out;
        assert_eq!(buy_sim, u256_to_biguint(buy_next));
    }

    /// The post-hours fixture carries one live pair (WETH), one paused/expired pair (NVDAc), and
    /// one unquoted zero-word pair (cNGN); only WETH is published.
    #[tokio::test]
    async fn inactive_paused_and_unquoted_pairs_are_withdrawn() {
        let node = FakeNode::from_fixture(mixed_fixture());

        let books = books(node, book_config()).await;

        assert_eq!(books.len(), 1);
        let weth_id = pair_component_id(PROTOCOL_SYSTEM, &bytes(weth()), &quote_token().address);
        assert!(books.contains_key(&weth_id.to_string()));
    }

    /// Steady-state polls read the chain in a single HTTP request (one JSON-RPC batch of the
    /// multicall plus the entrypoint's EIP-1967 implementation slot).
    #[tokio::test]
    async fn steady_state_poll_reads_the_chain_in_one_request() {
        let node = FakeNode::new();
        let now = node.timestamp;
        let server = node.spawn().await;
        let mut source = feed(&server.url(), book_config()).source;
        source.clock = Arc::new(move || now);

        // Cold poll discovers `routedBases` + `vaultsFor`, then reads state.
        let first = source.fetch().await.unwrap().books;
        assert_eq!(first.len(), 2);
        let after_cold = server.request_count();

        // Steady-state poll uses cached routes and verifies topology in one HTTP request.
        let second = source.fetch().await.unwrap().books;
        assert_eq!(second.len(), 2);
        assert_eq!(server.request_count() - after_cold, 1);
    }

    /// When governance registers a new routed base or vault between polls, the next poll detects
    /// the topology change inside the same multicall, refreshes the cache, and publishes the
    /// updated books without restarting the feed.
    #[tokio::test]
    async fn dynamic_route_and_vault_changes_refresh_automatically() {
        let mut initial = FakeNode::new();
        let nvdac_pair = initial.fixture.pairs.pop().unwrap();
        let now = initial.timestamp;
        let shared = Arc::new(std::sync::RwLock::new(initial));
        let server = FakeNode::spawn_shared(Arc::clone(&shared)).await;
        let mut source = feed(&server.url(), book_config()).source;
        source.clock = Arc::new(move || now);

        // First poll sees only WETH.
        assert_eq!(
            source
                .fetch()
                .await
                .unwrap()
                .books
                .len(),
            1
        );

        // Register NVDAc on `routedBases()`.
        shared
            .write()
            .unwrap()
            .fixture
            .pairs
            .push(nvdac_pair);
        assert_eq!(
            source
                .fetch()
                .await
                .unwrap()
                .books
                .len(),
            2
        );

        // Register a second vault on WETH (`vaultsFor` change) and verify steady-state resumes.
        {
            let mut node = shared.write().unwrap();
            let mut second_vault = node.fixture.pairs[0].vaults[0].clone();
            second_vault.vault = Address::repeat_byte(0x44);
            node.fixture.pairs[0]
                .vaults
                .push(second_vault);
        }
        let books = source.fetch().await.unwrap().books;
        assert_eq!(books.len(), 2);
        let weth_id = pair_component_id(PROTOCOL_SYSTEM, &bytes(weth()), &quote_token().address);
        let weth_state = books[&weth_id.to_string()]
            .state
            .as_any()
            .downcast_ref::<BaibaiState>()
            .unwrap();
        assert_eq!(weth_state.vaults.len(), 2);

        let before_steady = server.request_count();
        assert_eq!(
            source
                .fetch()
                .await
                .unwrap()
                .books
                .len(),
            2
        );
        assert_eq!(server.request_count() - before_steady, 1);
    }

    /// The books carry the caller surcharge each vault reports for the configured taker.
    #[tokio::test]
    async fn the_books_carry_the_surcharge_of_the_configured_taker() {
        let taker = Address::repeat_byte(0x11);
        let mut node = FakeNode::new();
        node.taker = taker;
        node.fixture.pairs[0].vaults[0].caller_surcharge_pips = 50;
        let now = node.timestamp;
        let server = node.spawn().await;
        let mut source = BaibaiFeedBuilder::new(book_config(), server.url())
            .taker(bytes(taker))
            .build()
            .unwrap()
            .source;
        source.clock = Arc::new(move || now);

        let books = source.fetch().await.unwrap().books;

        let weth_id = pair_component_id(PROTOCOL_SYSTEM, &bytes(weth()), &quote_token().address);
        // WETH ask_fee = 265 pips + 50 pips caller surcharge = 315 pips.
        assert_eq!(books[&weth_id.to_string()].state.fee(), 315.0 / 1_000_000.0);
    }

    /// Through the fallback router, books carry `fallback:pamm:baibai` and are priced for
    /// `BaibaiFallbackRouter`.
    #[tokio::test]
    async fn the_fallback_router_labels_and_prices_the_books() {
        let mut node = FakeNode::new();
        node.taker = BASE_FALLBACK_ROUTER;
        let now = node.timestamp;
        let server = node.spawn().await;
        let mut source = BaibaiFeedBuilder::new(book_config(), server.url())
            .with_fallback_router()
            .build()
            .unwrap()
            .source;
        source.clock = Arc::new(move || now);

        let books = source.fetch().await.unwrap().books;

        assert_eq!(books.len(), 2);
        for book in books.values() {
            assert_eq!(book.component.protocol_system, FALLBACK_PROTOCOL_SYSTEM);
        }
    }

    /// A pair whose vault sets `_CUSTOM_PRICER`, uses an unknown pricer or version, or loses
    /// factory approval, fails closed (is withheld) without breaking other live pairs.
    #[rstest]
    #[case::custom_pricer_flag(|n: &mut FakeNode| {
        n.fixture.pairs[0].vaults[0].pair_status |= STATUS_CUSTOM_PRICER;
    })]
    #[case::unknown_pricer(|n: &mut FakeNode| {
        n.fixture.pairs[0].vaults[0].state.config.pricer = Address::repeat_byte(0x88);
    })]
    #[case::unknown_pricer_version(|n: &mut FakeNode| {
        n.fixture.pairs[0].vaults[0].state.config.pricer_version = 2;
    })]
    #[case::unapproved_vault(|n: &mut FakeNode| {
        n.fixture.pairs[0].vaults[0].is_approved_vault = false;
    })]
    #[tokio::test]
    async fn unknown_pricer_or_unapproved_vault_fails_closed_per_pair(
        #[case] corrupt: fn(&mut FakeNode),
    ) {
        let mut node = FakeNode::new();
        corrupt(&mut node);

        let books = books(node, book_config()).await;

        // WETH is withheld, NVDAc remains served.
        assert_eq!(books.len(), 1);
        let nvdac_id = pair_component_id(PROTOCOL_SYSTEM, &bytes(nvdac()), &quote_token().address);
        assert!(books.contains_key(&nvdac_id.to_string()));
    }

    /// If `BaibaiEntrypoint` routes a base to a non-factory vault or more than `MAX_VAULTS`
    /// vaults, the feed ends fatally.
    #[tokio::test]
    async fn non_factory_vault_or_excess_vaults_ends_the_feed() {
        let mut non_factory = FakeNode::new();
        non_factory.fixture.pairs[0].vaults[0].is_factory_vault = false;
        let err = fetch(non_factory, book_config(), None)
            .await
            .unwrap_err();
        assert!(err.is_fatal(), "{err}");

        let mut too_many = FakeNode::new();
        let v = too_many.fixture.pairs[0].vaults[0].clone();
        too_many.fixture.pairs[0].vaults = vec![v; MAX_VAULTS_PER_BASE + 1];
        let err = fetch(too_many, book_config(), None)
            .await
            .unwrap_err();
        assert!(err.is_fatal(), "{err}");
    }

    /// After an upgrade that removes a router or factory getter the feed reads, no later poll can
    /// succeed.
    #[rstest]
    #[case::factory_getter(factoryCall::SELECTOR)]
    #[case::default_pricer_getter(DEFAULT_PRICERCall::SELECTOR)]
    #[case::routed_bases_getter(routedBasesCall::SELECTOR)]
    #[case::vaults_for_getter(vaultsForCall::SELECTOR)]
    #[case::is_factory_vault_getter(isFactoryVaultCall::SELECTOR)]
    #[case::is_approved_vault_getter(isApprovedVaultCall::SELECTOR)]
    #[tokio::test]
    async fn a_reverting_deployment_getter_ends_the_feed(#[case] selector: [u8; 4]) {
        let mut node = FakeNode::new();
        node.reverting.push(selector);

        let error = fetch(node, book_config(), None)
            .await
            .unwrap_err();

        assert!(error.is_fatal(), "{error}");
    }

    /// A reverting per-pair vault getter (for example, a base token whose `balanceOf` reverts
    /// inside `getPairState`) skips only that pair instead of tearing down the whole feed.
    #[rstest]
    #[case::pair_state_getter(getPairStateCall::SELECTOR)]
    #[case::surcharge_getter(callerSurchargePipsCall::SELECTOR)]
    #[tokio::test]
    async fn a_reverting_vault_getter_skips_only_that_pair(#[case] selector: [u8; 4]) {
        let mut node = FakeNode::new();
        let weth_vault = node.fixture.pairs[0].vaults[0].vault;
        node.reverting_vaults
            .push((weth_vault, selector));

        let books = books(node, book_config()).await;

        assert_eq!(books.len(), 1);
        let nvdac_id = pair_component_id(PROTOCOL_SYSTEM, &bytes(nvdac()), &quote_token().address);
        assert!(books.contains_key(&nvdac_id.to_string()));
    }

    /// On a multi-vault pair, a reverting getter on one registered vault withholds the whole pair
    /// (fail-closed) without affecting other bases.
    #[tokio::test]
    async fn a_reverting_vault_getter_on_one_of_multiple_vaults_skips_whole_pair() {
        let mut node = FakeNode::new();
        let mut second_vault = node.fixture.pairs[0].vaults[0].clone();
        second_vault.vault = Address::repeat_byte(0x44);
        node.fixture.pairs[0]
            .vaults
            .push(second_vault);
        node.reverting_vaults
            .push((Address::repeat_byte(0x44), getPairStateCall::SELECTOR));

        let books = books(node, book_config()).await;

        assert_eq!(books.len(), 1);
        let nvdac_id = pair_component_id(PROTOCOL_SYSTEM, &bytes(nvdac()), &quote_token().address);
        assert!(books.contains_key(&nvdac_id.to_string()));
    }

    #[tokio::test]
    async fn a_node_on_another_chain_ends_the_feed() {
        let mut node = FakeNode::new();
        node.chain_id = 1;

        let error = fetch(node, book_config(), None)
            .await
            .unwrap_err();

        assert!(error.is_fatal(), "{error}");
        assert!(error.to_string().contains("chain 1"), "{error}");
    }

    /// Upgrading `BaibaiEntrypoint` to an unpinned implementation ends the feed fatally, and is
    /// reported before any getter it broke.
    #[tokio::test]
    async fn an_upgraded_entrypoint_proxy_ends_the_feed_first() {
        let upgraded = Address::repeat_byte(0x99);
        let mut node = FakeNode::new();
        node.entrypoint_implementation = upgraded;
        node.reverting
            .push(factoryCall::SELECTOR);

        let error = fetch(node, book_config(), None)
            .await
            .unwrap_err();

        assert!(error.is_fatal(), "{error}");
        let message = error.to_string();
        assert!(message.contains("Entrypoint proxy"), "{message}");
        assert!(message.contains(&upgraded.to_string()), "{message}");
    }

    /// Rewiring `Entrypoint.factory()` or `Factory.DEFAULT_PRICER()` ends the feed fatally.
    #[rstest]
    #[case::rewired_factory(|n: &mut FakeNode| n.entrypoint_factory = Address::repeat_byte(0x99))]
    #[case::rewired_default_pricer(|n: &mut FakeNode| n.factory_default_pricer = Address::repeat_byte(0x99))]
    #[tokio::test]
    async fn a_rewired_deployment_ends_the_feed(#[case] rewire: fn(&mut FakeNode)) {
        let mut node = FakeNode::new();
        rewire(&mut node);

        let error = fetch(node, book_config(), None)
            .await
            .unwrap_err();

        assert!(error.is_fatal(), "{error}");
    }

    /// A node that cannot read the implementation slot this poll may next poll: the feed retries.
    #[tokio::test]
    async fn an_unreadable_implementation_slot_fails_only_the_poll() {
        let mut node = FakeNode::new();
        node.storage_fails = true;

        let error = fetch(node, book_config(), None)
            .await
            .unwrap_err();

        assert!(!error.is_fatal(), "{error}");
        assert!(
            error
                .to_string()
                .contains("implementation slot"),
            "{error}"
        );
    }

    #[test]
    fn the_implementation_slot_is_eip_1967s() {
        use alloy::primitives::{keccak256, B256, U256};

        let hash = keccak256("eip1967.proxy.implementation");
        let slot = U256::from_be_bytes(hash.0) - U256::from(1);

        assert_eq!(IMPLEMENTATION_SLOT, B256::from(slot));
    }

    /// A load-balanced node answering from an older block fails the poll transiently.
    #[tokio::test]
    async fn a_read_older_than_the_last_one_fails_the_poll() {
        let node = FakeNode::new();
        let now = node.timestamp;
        let mut older = node.clone();
        older.block -= 1;
        let (newer, older) = (node.spawn().await, older.spawn().await);
        let mut source = feed(&newer.url(), book_config()).source;
        source.clock = Arc::new(move || now);
        source.fetch().await.unwrap();
        let mut replica = feed(&older.url(), book_config()).source;
        replica.clock = Arc::new(move || now);
        replica.last_block = Arc::clone(&source.last_block);

        let error = replica.fetch().await.unwrap_err();

        assert!(matches!(error, FeedError::Connection(_)), "{error}");
        source.fetch().await.unwrap();
    }

    async fn fetch_behind(node: FakeNode, lag: u64) -> Result<usize, FeedError> {
        let now = node.timestamp + lag;
        let server = node.spawn().await;
        let mut source = feed(&server.url(), book_config()).source;
        source.clock = Arc::new(move || now);
        Ok(source.fetch().await?.books.len())
    }

    /// A node lagging more than 4 s fails the poll; within 4 s, lag is projected onto quote age
    /// (at 3 s lag = 15 blocks + 10-block margin = 25 > 24, WETH is withdrawn while NVDAc with
    /// `maxAgeBlocks = 660` remains live).
    #[tokio::test]
    async fn node_lag_is_rejected_past_limit_and_projected_onto_quote_age() {
        // 2 s lag -> projected WETH age = 0 + 10 + 10 = 20 <= 24 -> both live.
        assert_eq!(
            fetch_behind(FakeNode::new(), 2)
                .await
                .unwrap(),
            2
        );
        // 3 s lag -> projected WETH age = 0 + 15 + 10 = 25 > 24 -> only NVDAc live.
        assert_eq!(
            fetch_behind(FakeNode::new(), 3)
                .await
                .unwrap(),
            1
        );
        // 5 s lag > MAX_READ_LAG_SECS (4 s) -> poll fails.
        let error = fetch_behind(FakeNode::new(), 5)
            .await
            .unwrap_err();
        assert!(matches!(error, FeedError::Connection(_)), "{error}");
    }

    /// Quotes expiring within the fill margin (10 blocks = 2 s) are withdrawn.
    #[rstest]
    #[case::fresh(0, 2)]
    #[case::weth_at_last_safe_block(14, 2)]
    #[case::weth_inside_fill_margin(15, 1)]
    #[case::both_inside_fill_margin(651, 0)]
    #[tokio::test]
    async fn quotes_expiring_within_the_fill_margin_are_withdrawn(
        #[case] blocks_later: u64,
        #[case] expected: usize,
    ) {
        let mut node = FakeNode::new();
        node.block += blocks_later;

        assert_eq!(books(node, book_config()).await.len(), expected);
    }

    /// Explicit `.bases(...)` skips bases with no registered vaults while serving the rest.
    #[tokio::test]
    async fn explicit_bases_skips_unrouted_tokens() {
        let stranger = Address::repeat_byte(0x77);
        let books = fetch(FakeNode::new(), book_config(), Some(vec![stranger, weth(), nvdac()]))
            .await
            .unwrap();

        assert_eq!(books.len(), 2);
    }

    #[tokio::test]
    async fn pairs_outside_the_token_list_or_under_the_floor_are_skipped() {
        let mut config = book_config();
        let mut tokens = (*config.tokens).clone();
        tokens.remove(&bytes(nvdac()));
        config.tokens = Arc::new(tokens);
        assert_eq!(
            books(FakeNode::new(), config)
                .await
                .len(),
            1
        );

        let mut config = book_config();
        config.min_tvl_usd = 1e12;
        assert!(books(FakeNode::new(), config)
            .await
            .is_empty());
    }

    #[rstest]
    #[case::another_chain(Some(Chain::Ethereum), "http://node", None)]
    #[case::a_chain_with_no_id(Some(chain_without_id()), "http://node", None)]
    #[case::not_a_url(None, "node", None)]
    #[case::a_base_that_is_not_an_address(None, "http://node", Some(vec![Bytes::from(vec![1u8; 4])]))]
    #[case::no_bases(None, "http://node", Some(vec![]))]
    fn the_builder_refuses_what_it_cannot_run(
        #[case] chain: Option<Chain>,
        #[case] url: &str,
        #[case] bases: Option<Vec<Bytes>>,
    ) {
        let mut config = book_config();
        if let Some(chain) = chain {
            config.chain = chain;
        }
        let mut builder = BaibaiFeedBuilder::new(config, url.to_string());
        if let Some(bases) = bases {
            builder = builder.bases(bases);
        }

        let error = builder.build().unwrap_err();

        assert!(matches!(error, FeedError::InvalidInput(_)), "{error}");
    }

    #[test]
    fn the_builder_refuses_a_taker_that_is_not_an_address() {
        let error = BaibaiFeedBuilder::new(book_config(), "http://node".to_string())
            .taker(Bytes::from(vec![1u8; 4]))
            .build()
            .unwrap_err();

        assert!(matches!(error, FeedError::InvalidInput(_)), "{error}");
    }

    #[test]
    fn debug_output_omits_the_rpc_url() {
        let feed = feed("https://base.example/secret_key", book_config());

        assert!(!format!("{feed:?}").contains("secret_key"));
    }

    #[tokio::test]
    async fn a_failed_poll_does_not_report_the_rpc_url() {
        let feed = feed("http://127.0.0.1:1/secret_key", book_config());

        let error = feed.source.fetch().await.unwrap_err();

        assert!(matches!(error, FeedError::Connection(_)), "{error}");
        assert!(!error.to_string().contains("secret_key"), "{error}");
    }

    /// Polls the live Base v2.2 deployment: steady-state polls fit within the request timeout and
    /// publish at least the 24/7 WETH/USDC book.
    #[tokio::test]
    #[ignore = "reads Base mainnet; set BASE_RPC_URL"]
    async fn live_poll_publishes_the_routed_pairs() {
        let url = std::env::var("BASE_RPC_URL").expect("BASE_RPC_URL not set");
        let feed = feed(&url, book_config());
        let budget = BaibaiFeedBuilder::default_feed_config().request_timeout;
        let mut snapshot = None;
        for poll in 0..3 {
            let started = std::time::Instant::now();
            snapshot = Some(feed.source.fetch().await.unwrap());
            let elapsed = started.elapsed();
            println!("poll {poll} took {elapsed:?} of a {budget:?} budget");
            if poll > 0 {
                assert!(elapsed < budget);
            }
        }
        let snapshot = snapshot.unwrap();

        for book in snapshot.books.values() {
            let tokens = &book.component.tokens;
            let limits = book
                .state
                .get_limits(tokens[0].address.clone(), tokens[1].address.clone())
                .unwrap();
            println!(
                "{} {}/{}: sell limits {limits:?}, fee {}",
                book.component.id,
                tokens[0].symbol,
                tokens[1].symbol,
                book.state.fee()
            );
        }
        assert!(!snapshot.books.is_empty(), "expected at least WETH/USDC to be live");
    }
}
