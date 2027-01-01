//! The listing doors' book feed: polls one front's doors over JSON-RPC and publishes every poll as
//! a complete [`BookSnapshot`].

use std::{
    collections::{BTreeSet, HashSet},
    future::Future,
    net::IpAddr,
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use alloy::primitives::{address, Address, U256};
use reqwest::Url;
use tracing::{debug, warn};
use tycho_common::{models::Chain, Bytes};

use crate::{
    book::{
        component::{pair_book, pair_component_id},
        quote_tokens::usd_stablecoins_for_chain,
        sim, BookFeedConfig, BookSnapshot, Books, ReceivedAt,
    },
    pamm::{
        protocols::efficient_prop::{
            desks::{ApprovedDesks, DEFAULT_MAX_AGE},
            ladder::Ladder,
            overrides::{Cadence, NextBlockReader},
            reader::{
                lagging, DoorRead, DoorsRead, DoorsReader, Hold, RungGasMap, Samples,
                MAX_TOKEN_DECIMALS, POOL_VERSION,
            },
            state::{Deadline, EfficientPropState, FALLBACK_LENDER_QUOTE_GAS, ROUTE_GAS},
            telemetry::{self, Fault, PollOutcome},
            walk::SideWalk,
            EfficientPropDeployment, ASK_VALID_UNTIL_MS_ATTRIBUTE, BID_VALID_UNTIL_MS_ATTRIBUTE,
            EXPECTED_GAS_ATTRIBUTE, FALLBACK_PROTOCOL_SYSTEM, GAS_LIMIT_ADDITION_ATTRIBUTE,
            PAMM_ADDRESS_ATTRIBUTE, POOL_ADDRESS_ATTRIBUTE, PROTOCOL_SYSTEM, PROTOCOL_TYPE,
            TIP_CAP_WEI_ATTRIBUTE, VALID_FROM_BLOCK_ATTRIBUTE,
        },
        read_guard::ReadGuard,
    },
    snapshot_feed::{
        errors::FeedError,
        http::{default_http_feed_config, run_http_poll_feed, HttpFeedConfig, HttpSource},
        Publisher, SnapshotFeed,
    },
};

/// How many seconds a read's block timestamp may trail the wall clock. Past it the node is
/// lagging, and the words its quotes priced may already have been replaced.
const MAX_READ_LAG_SECS: u64 = 4;

/// The sizes each side is sampled at by default: the most it fills and eleven halvings of it,
/// down to 1/2048 of it.
const DEFAULT_RUNGS: u32 = 12;

/// USD1 on BNB Chain, outside the chain's curated stablecoins: a feed there values books in it as
/// well.
const BNB_USD1: Address = address!("8d0D000Ee44948FC98c9B98A4FA4921476f08B0d");

/// How long a route priced from a book may take to land after the book stops being served, by
/// default on Base: ten of its 200 ms blocks.
const DEFAULT_LANDING_ALLOWANCE: Duration = Duration::from_secs(2);

/// The same on Ethereum: how long a route priced from a book may take to reach a builder of the
/// block it is to land in.
const ETHEREUM_LANDING_ALLOWANCE: Duration = Duration::from_secs(1);

/// The same on BNB Chain, whose blocks come every 450 ms: the BAP-710 block door's builder takes
/// updates up to about 100 ms before its block's end. Unmeasured for a taker's route.
const BNB_LANDING_ALLOWANCE: Duration = Duration::from_millis(100);

/// The least time, ms, a side whose print lapses within the book's life is served for: one that
/// would quote for less from the poll's end, a route priced from it then landing while the print
/// lives, is left out.
pub(super) const MIN_SIDE_SERVED_MS: u64 = 200;

/// The same on BNB Chain, where a block lasts 450 ms.
pub(super) const BNB_MIN_SIDE_SERVED_MS: u64 = 50;

/// The most sizes a side may be sampled at.
const MAX_RUNGS: u32 = 64;

/// The longest a maker's word stands where it is written in the front's storage.
const MAX_WORD_LIFE: Duration = Duration::from_secs(30);

/// How often a new feed polls on Base, Arbitrum and Robinhood, whose blocks come every 100 to 250
/// ms and hold a maker's post as it's sent. A poll that finds nothing moved is one HTTP request.
const DEFAULT_POLL_INTERVAL: Duration = Duration::from_millis(50);

/// The same on Ethereum and BNB Chain, where a poll that finds nothing new asks the node its latest
/// header alone. On BNB Chain a route reaches the next block only within about 350 ms of the head,
/// and a head is seen at the first poll after it.
const BUILDER_POLL_INTERVAL: Duration = Duration::from_millis(100);

/// How long a new feed waits after a failed poll, twice as long after each one more: a node that
/// fails is asked no more often, and a limit of failed polls lasts as long, as at a poll every 250
/// ms. BNB Chain's waits one interval.
const MIN_BACKOFF: Duration = Duration::from_millis(250);

/// What the desk list's and the state map's URLs are told of who asks, by default.
const DEFAULT_USER_AGENT: &str = concat!(env!("CARGO_PKG_NAME"), "/", env!("CARGO_PKG_VERSION"));

/// The time a new feed gives a poll's requests.
const DEFAULT_REQUEST_TIMEOUT: Duration = Duration::from_secs(2);

/// The same on BNB Chain, where a carrying listing's side is served only by a poll that ends within
/// about 750 ms of the head: a slower one publishes nothing and keeps the next from starting.
const BNB_REQUEST_TIMEOUT: Duration = Duration::from_millis(800);

/// The listing doors' book feed. Built through [`EfficientPropFeedBuilder`]. Neither its `Debug`
/// output, its errors nor its logs, at any level, carry the RPC URL, which commonly carries a key
/// in its query or its userinfo.
#[derive(Debug, Clone)]
pub struct EfficientPropFeed {
    feed_config: HttpFeedConfig,
    source: EfficientPropBookSource,
}

/// Builds an [`EfficientPropFeed`] from the shared [`BookFeedConfig`] and a JSON-RPC URL of its
/// chain. Every poll is one JSON-RPC batch or a few, all reads of a full node
/// ([`EfficientPropFeedBuilder::default_feed_config`] counts them).
pub struct EfficientPropFeedBuilder {
    book_config: BookFeedConfig,
    rpc_url: String,
    deployment: EfficientPropDeployment,
    rungs: u32,
    min_tip_cap_wei: U256,
    price_sources: BTreeSet<u32>,
    versions_read_as_5: Vec<u32>,
    approved_desks: Vec<Bytes>,
    approved_desks_url: Option<String>,
    approved_desks_max_age: Duration,
    landing_allowance: Option<Duration>,
    state_urls: Vec<String>,
    user_agent: String,
    usd_quote_tokens: HashSet<Bytes>,
    feed_config: HttpFeedConfig,
    fallback_router: bool,
}

/// The protocol's API, which answers under a chain's id its approved desks and, on Ethereum and BNB
/// Chain, the next block's state map.
const API_URL: &str = "https://api.efficientdex.com/v1";

/// The URL of `answer` for `chain` at the protocol's API; none for a chain with no id, which no
/// feed builds for.
fn api_url(chain: Chain, answer: &str) -> Option<String> {
    let id = chain.try_id().ok()?;
    Some(format!("{API_URL}/{id}/{answer}"))
}

/// The lowest taker tip cap served by default, wei per gas: 0.1 gwei everywhere but on Ethereum.
/// A listing with a lower one refuses swaps an ordinary transaction there would send.
fn default_min_tip_cap_wei(chain: Chain) -> U256 {
    if chain == Chain::Ethereum {
        U256::ZERO
    } else {
        U256::from(100_000_000u64)
    }
}

impl EfficientPropFeedBuilder {
    /// A feed of the front on `book_config`'s chain, one of Ethereum, BNB Chain, Base, Arbitrum
    /// and Robinhood, polling the node at `rpc_url`: an http or https URL that answers for itself,
    /// as a redirect is not followed. The front and its listing-door factory have the same two
    /// addresses on all five ([`EfficientPropDeployment::default`]). Nothing else needs setting: by
    /// default the protocol's API names the approved desks ([`Self::with_approved_desks_url`]),
    /// which decides whose listings are served, and on Ethereum and BNB Chain answers the next
    /// block's state ([`Self::state_urls`]).
    ///
    /// ```
    /// # use tycho_simulation::{
    /// #     book::BookFeedConfig,
    /// #     pamm::protocols::efficient_prop::{EfficientPropFeed, EfficientPropFeedBuilder},
    /// #     snapshot_feed::errors::FeedError,
    /// # };
    /// # fn feed(
    /// #     book_config: BookFeedConfig,
    /// #     (rpc_url, state_url): (String, String),
    /// # ) -> Result<EfficientPropFeed, FeedError> {
    /// EfficientPropFeedBuilder::new(book_config, rpc_url)
    ///     // On Ethereum and BNB Chain, a builder's own URL answers sooner than the default.
    ///     .state_urls([state_url])
    ///     .build()
    /// # }
    /// ```
    ///
    /// The floor holds for listings quoted in the chain's curated stablecoins, and on BNB Chain in
    /// USD1 beside them ([`Self::usd_quote_tokens`]).
    pub fn new(book_config: BookFeedConfig, rpc_url: String) -> Self {
        let chain = book_config.chain;
        let mut usd_quote_tokens = usd_stablecoins_for_chain(chain).unwrap_or_default();
        if chain == Chain::Bsc {
            usd_quote_tokens.insert(Bytes::from(BNB_USD1.0.to_vec()));
        }
        Self {
            book_config,
            rpc_url,
            deployment: EfficientPropDeployment::default(),
            rungs: DEFAULT_RUNGS,
            min_tip_cap_wei: default_min_tip_cap_wei(chain),
            price_sources: BTreeSet::new(),
            versions_read_as_5: Vec::new(),
            approved_desks: Vec::new(),
            approved_desks_url: api_url(chain, "approved-desks"),
            approved_desks_max_age: DEFAULT_MAX_AGE,
            landing_allowance: None,
            state_urls: if matches!(chain, Chain::Ethereum | Chain::Bsc) {
                Vec::from_iter(api_url(chain, "state"))
            } else {
                Vec::new()
            },
            user_agent: DEFAULT_USER_AGENT.to_string(),
            usd_quote_tokens,
            feed_config: Self::default_feed_config(chain),
            fallback_router: false,
        }
    }

    /// Serves the front and the factory `deployment` names in place of the default ones, or holds
    /// the default front to the implementations it names (see
    /// [`EfficientPropDeployment::implementations`]).
    pub fn with_deployment(mut self, deployment: EfficientPropDeployment) -> Self {
        self.deployment = deployment;
        self
    }

    /// How many sizes each side is sampled at from the top: the most the listing fills and
    /// `rungs - 1` halvings of it. Below those, each side is also sampled at quarterings of the
    /// smallest down to one part in 10,000 over the listing's least fill, and at that, so a small
    /// swap is quoted however deep the listing. More sizes price between them more closely and
    /// cost a larger read.
    pub fn rungs(mut self, rungs: u32) -> Self {
        self.rungs = rungs;
        self
    }

    /// The lowest taker tip cap, wei per gas above the base fee, of a listing served: by default 0,
    /// every listing, on Ethereum and 0.1 gwei on the other chains. A listing refuses a swap sent
    /// with a priority fee above its cap, which no book can enforce, so a caller who sends at a
    /// known priority fee sets it here to leave out the listings that would refuse its swaps. A
    /// listing with no cap is always served.
    ///
    /// On BNB Chain the base fee is zero, so a swap's whole gas price is its tip: a listing capping
    /// it under the price a swap is sent at refuses every swap.
    pub fn min_tip_cap_wei(mut self, min_tip_cap_wei: U256) -> Self {
        self.min_tip_cap_wei = min_tip_cap_wei;
        self
    }

    /// Narrows the listings that read a price print (fence kind PRINT or SESSION) to those bound
    /// to the price sources named here, by the ids the front's `registerSource` gave them. None is
    /// named by default: an approved desk's listing is served on any source it reads.
    ///
    /// Such a listing fills at its source's answer. A source is any contract registered on the
    /// front, which anyone may register, and the listing's operator binds it, so approving a desk
    /// covers its sources. The source's code runs inside the quote and again inside the fill, and
    /// it can tell the two apart: by what the call reads of its transaction and block, and by
    /// state the fill has already changed when the source runs. On this route the front holds its
    /// lock through the fill, and the input is already at the pool. A source that tells them apart
    /// can fill a real transaction for less than the book quoted, down to the route's minimum
    /// output. To serve checked sources alone, name those whose code cannot change and whose
    /// answer comes from their own stored prices and the clock alone: a listing is then served
    /// only where every source it is bound to, its primary and its backup (record word 10 of the
    /// front's storage, read with its settings by each poll that asks the doors, so the next of
    /// those sees a rebinding), is one of these.
    ///
    /// A listing's two tokens can do the same: their code runs inside the fill and can tell it
    /// from a quote in the same ways, and the feed does not screen them. It serves the listings
    /// between the tokens the book configuration names, whatever their code. Name only tokens whose
    /// code cannot change and moves exactly the amounts asked. A tokenized stock is an exception to
    /// name only where you trust its issuer, who can pause it, change its multiplier and perhaps
    /// change its code (see the module doc of `efficient_prop`).
    pub fn approved_price_sources(mut self, sources: impl IntoIterator<Item = u32>) -> Self {
        self.price_sources = sources.into_iter().collect();
        self
    }

    /// The pool code versions beside 5 whose pools are read as version 5's are, replacing any given
    /// before: none by default, so a pool of any other version is left out. For a later build of
    /// the pool: name one only after checking that it keeps the swap interface and the views every
    /// poll asks (`poolCodeVersion`, `complianceConfig`, `tokenCount`, `safetyHooks`, `custodyOf`,
    /// `venueCount`, `venueInfo` and `laneStateOf`). The feed does not build with 0 to 3, 5, or a
    /// version named twice.
    pub fn pool_versions_read_as_5(mut self, versions: impl IntoIterator<Item = u32>) -> Self {
        self.versions_read_as_5 = versions.into_iter().collect();
        self
    }

    /// The desk contracts whose listings are served, replacing any given before. Anyone can
    /// reserve a listing and post quotes to it, so a listing is served only where its maker's
    /// desk contract (the front's `deskCellOf` of the listing's desk id) is approved. Empty by
    /// default.
    ///
    /// When this set is empty, the list read from [`Self::with_approved_desks_url`] (on by
    /// default) rules. When this set is non-empty, only desks present in both this set and that
    /// list are served, while the list is fresh and after it expires: the list can drop a desk
    /// from this set, never add one outside it (before any list is read, this set rules alone).
    /// Adding a desk that the list does not name needs [`Self::without_approved_desks_url`] as
    /// well.
    ///
    /// Approve a desk on each chain by itself. A desk contract's address follows from its desk's id
    /// and the front's desk code, and each front gives the ids in the order its desks are opened,
    /// so the address of a maker's desk on one chain may be another party's on the next, or
    /// nobody's. Name it there once the front answers the maker's own cold key for that id: the low
    /// 160 bits of `deskOf`'s first word.
    pub fn with_approved_desks(mut self, desks: impl IntoIterator<Item = Bytes>) -> Self {
        self.approved_desks = desks.into_iter().collect();
        self
    }

    /// A URL answering a GET with the approved desk contracts, by default the protocol's own for
    /// the chain, `https://api.efficientdex.com/v1/<chain id>/approved-desks`:
    /// `{"chainId": 1, "updatedAt": <Unix seconds>, "desks": ["0x…"]}` (`updatedAt` when the list
    /// last changed; other fields are ignored). The list is read every 15 s at most, each read
    /// given 5 s beside the polls: only the first poll waits for it, for half the request timeout
    /// at most.
    ///
    /// When [`Self::with_approved_desks`] is empty, the last list taken rules (an empty list
    /// approving nobody) until its read is a day old ([`Self::with_approved_desks_max_age`]); once
    /// expired, no desk is approved and polls publish an empty snapshot with a rate-limited warning
    /// rather than failing. Before this process has ever read a list, polls fail until one is read.
    ///
    /// When [`Self::with_approved_desks`] is given, only desks present in both that set and the
    /// list are served, while the list is fresh and after it expires: the list can remove a desk
    /// from the caller's set, never add one outside it. Adding a desk that the list does not name
    /// requires [`Self::without_approved_desks_url`] as well. Before this process has read a list
    /// (after a restart too), the caller's set rules alone, so remove a dropped desk from that set
    /// as well.
    ///
    /// A list stamped earlier than the one held is taken and logged (supporting rollbacks). An
    /// answer is refused whole where its status is neither 200 nor 404, it is for another chain,
    /// over 64 KiB or 1,024 desks, names the zero address, or is stamped zero or more than a minute
    /// ahead of the clock. A 404 says that the chain has no list: it is taken as one that names no
    /// desk, with a rate-limited warning.
    ///
    /// The URL must be https, or http to a loopback host, and a redirect it answers is not
    /// followed: it is a failed read.
    ///
    /// Without a list URL ([`Self::without_approved_desks_url`]), the desks given to
    /// [`Self::with_approved_desks`] are the whole set, and they rule.
    pub fn with_approved_desks_url(mut self, url: impl Into<String>) -> Self {
        self.approved_desks_url = Some(url.into());
        self
    }

    /// Reads no list of approved desks: the feed serves the desks given to
    /// [`Self::with_approved_desks`] and no other, and nothing where none is given.
    pub fn without_approved_desks_url(mut self) -> Self {
        self.approved_desks_url = None;
        self
    }

    /// How old the read of [`Self::with_approved_desks_url`]'s list may be while the list rules:
    /// a day by default, and 30 s, two reads, at the least, under which the feed does not build.
    /// It only counts while the URL fails to answer, since a list that answers is read every 15 s:
    /// a desk taken off the list is served on for up to a day only through an outage. On expiry,
    /// no desk outside [`Self::with_approved_desks`] (still intersected with that expired list) is
    /// served, and polls log a rate-limited warning and publish an empty snapshot instead of
    /// failing.
    pub fn with_approved_desks_max_age(mut self, max_age: Duration) -> Self {
        self.approved_desks_max_age = max_age;
        self
    }

    /// Settles the listings' swaps through Tycho's `PropAMMFallbackRouter` instead of direct at
    /// their doors, the default: the router quotes the door in the block the swap lands in and runs
    /// the pool the solver names in the swap's `user_data` where the door quotes less or cannot
    /// fill, as in a block without the maker's update, where the direct path reverts the route.
    /// Components then carry [`FALLBACK_PROTOCOL_SYSTEM`] rather than [`PROTOCOL_SYSTEM`], which is
    /// what selects the fallback encoder. tycho-execution encodes such a swap on a chain whose
    /// `fallback` executor its config names: Ethereum and Base today.
    ///
    /// The books are the direct path's. A swap is charged what its fill at the door is charged sent
    /// direct, and 150,000 more where a lender step pays it, since the router's quote runs that
    /// step once more; tycho-execution adds the router's own work. A swap that falls back is
    /// charged the same, whatever the solver's pool costs. A listing with a credit mode names twice
    /// the gas limit addition, since the router's quote runs the listing's route once more.
    pub fn with_fallback_router(mut self) -> Self {
        self.fallback_router = true;
        self
    }

    /// The USD stablecoins `min_tvl_usd` holds for, replacing the default set (the chain's curated
    /// ones, and USD1 on BNB Chain): a listing quoted in one is served where its notional reaches
    /// the floor. One quoted in any other token is served whatever the floor is: it is an approved
    /// desk's, as every listing served is.
    pub fn usd_quote_tokens(mut self, usd_quote_tokens: HashSet<Bytes>) -> Self {
        self.usd_quote_tokens = usd_quote_tokens;
        self
    }

    /// How long a route priced from a book may take to land after the book stops being served: a
    /// side quotes only until that long before its word, or the print it reads, runs out. Two
    /// seconds by default on Base, Arbitrum and Robinhood.
    ///
    /// On Ethereum a side quotes until 12 s past the time of the block it was read for, or until
    /// the block after's where its listing carries, less this, one second by default. Past that
    /// block it is the maker's last price and size, which stand until the next is in: a route sent
    /// then lands in a later block, where the maker's next update prices it (or none does and it
    /// reverts), held only by the route's minimum output. A longer allowance serves each book for
    /// less of that. On BNB Chain the same, 2.1 s past the next block's milliseconds (the head's
    /// and 450 ms) less 100 ms by default. An allowance of about 2.5 s or more serves no listing
    /// there. A host clock running behind the chain's serves a side for longer by as much (see the
    /// module doc of `efficient_prop`, "On BNB Chain").
    pub fn landing_allowance(mut self, landing_allowance: Duration) -> Self {
        self.landing_allowance = Some(landing_allowance);
        self
    }

    /// The state endpoints to read the next block's state map from, on Ethereum and BNB Chain
    /// (refused elsewhere), in place of the default one, the protocol's own,
    /// `https://api.efficientdex.com/v1/<chain id>/state`: URLs answering the JSON-RPC method
    /// `titan_getPammStateOverrides` for the chain.
    ///
    /// Every poll asks all URLs in parallel and keeps only maps for the block after the latest
    /// one. This is not a fallback list: for each listing, the feed picks the answer carrying its
    /// maker's newest quote (whichever URL gave it) among those that write the listing for that
    /// block and also write the price contract it reads; URL order settles only a tie between
    /// equal-age quotes. On BNB Chain a map names its block (`blockNumber`) and no slot. Until a
    /// URL answers one for that block, only the last books that stand are served, on both chains. A
    /// URL may carry a key, in its query or its userinfo; it is never logged, nor is any part of
    /// it.
    ///
    /// Each URL must be https, or http to a loopback host (a local proxy), and a redirect it
    /// answers is not followed: it is a failed read.
    pub fn state_urls(mut self, state_urls: impl IntoIterator<Item = String>) -> Self {
        self.state_urls = state_urls.into_iter().collect();
        self
    }

    /// The `User-Agent` the desk list's and the state map's URLs are asked with, in place of this
    /// crate's name and version: a name of yours and where you can be reached. The node is not told
    /// it. One that no header can carry fails the build.
    pub fn user_agent(mut self, user_agent: impl Into<String>) -> Self {
        self.user_agent = user_agent.into();
        self
    }

    /// Tune the poll loop (poll cadence, request timeout, failure limit). On Base, Arbitrum and
    /// Robinhood `request_timeout`, `max_snapshot_age` and [`Self::landing_allowance`] together are
    /// a book's life: a maker's word stands 30 s at most, so the feed does not build where they
    /// come to that. By default they come to 8 s. A side whose word runs out sooner quotes until a
    /// route sent then still lands on it, so a maker posting every second is quoted at every moment
    /// with a word of about 4 s.
    pub fn feed_config(mut self, feed_config: HttpFeedConfig) -> Self {
        self.feed_config = feed_config;
        self
    }

    /// The feed tuning a new builder on `chain` starts from: the feed polls every 50 ms, on
    /// Ethereum and BNB Chain every 100 ms, gives a poll's requests 2 s, on BNB Chain 800 ms, and
    /// withdraws a snapshot 4 s (`MAX_READ_LAG_SECS`) after its last refresh. A poll slower than
    /// the interval is followed by the next as soon as it answers, so a slow node is read as often
    /// as it answers and no more. After a failed poll it waits 250 ms, on BNB Chain 100 ms, and
    /// twice as long after each one more, up to eight times that.
    ///
    /// # The load on the node
    ///
    /// On Base, Arbitrum and Robinhood a poll that finds nothing moved asks no door: it's one HTTP
    /// request of one `eth_call`, and every 250 ms of a second one where a listing borrows (a third
    /// past 48 lenders). The doors are asked where something moved, and all the same every 500 ms,
    /// or every 250 ms where a listing served reads a price print. So at 50 ms a quiet second is
    /// two polls that ask the doors, four with a print, and eighteen or sixteen that don't. Each
    /// post or fill turns one of these into one of those.
    ///
    /// The figures from here on are of a poll that asks every size everything. Most polls of a
    /// listing that reads no print ask less: see the `README.md` of `efficient_prop`.
    ///
    /// A poll is three HTTP requests (four where a print lapses within the book's life), more where
    /// one would carry over 50 JSON-RPC calls (they then go out at once) and where a listing
    /// borrows, but a node meters each JSON-RPC call inside them. For `n` listings, each side
    /// sampled at about 16 sizes (32 door quotes a listing; a side on a depth post adds one for
    /// each rung boundary its walk crosses, at most 17), a poll makes:
    /// - `2 + 6n` `eth_getStorageAt` calls: the front's implementation slot twice (once on a poll
    ///   that a move set off), and each listing's settings, session, source, live-source and two
    ///   board words;
    /// - `eth_call`s of `Multicall3.aggregate3`: `ceil((n + 11 + 2s + d) / 48)` reading the
    ///   listings and the stops of the front and of `s` pools, where `d` is how many approved
    ///   desks' words are read, eight a poll at most, each 256 words of the front's storage (about
    ///   0.54M gas, and 16 KB of hex each way), `ceil(6n / 48)` asking each door's front, listing,
    ///   base and fills and how many lenders its pool has, `ceil(36n / 48)` for the quotes at the
    ///   read's block, with four calls to each listing's pool, its code version, its compliance
    ///   hook, its tokens' count and its safety hooks, and one for each lender it has, and
    ///   `ceil(32n / 45)` for the quotes at the life's end, under a block override (listings whose
    ///   words end at another block within the life are asked there, in `eth_call`s of their own);
    /// - where `p` of the listings read a price print, `ceil(4p / 45)` more under each block
    ///   override at the last block of each second of the life between the read's block and its
    ///   last, asking each of their sides two quotes: `4p` quotes for each second asked. That is
    ///   seven or eight such seconds where the poll starts at the read block's time, as the read
    ///   lands in its second, and about one more for each second the poll starts after it (a node's
    ///   latest block trails the wall clock by a few hundred milliseconds on Base), at most twelve,
    ///   since a read more than four seconds behind fails at the first request: so 7 to 12 more
    ///   `eth_call`s a poll for up to 11 such listings, and 28 to 48 more quotes a poll for each.
    ///   At eight, one such listing adds 32 calls and 128 quotes a second. A listing that reads no
    ///   print adds none;
    /// - where `g` of those listings read a guarded source, `ceil(32g / 45)` more under each block
    ///   override at each block of its lane's hold after the read's block, through the first at or
    ///   past its end, asking every size of both sides: two blocks where the lane holds 400 ms on a
    ///   front stepping 200 ms, or 2 s on one stepping a second, and ten on a front stepping 200 ms
    ///   where the lane refused its `HOLD_MS`. Each lane is asked that once, in one `eth_call` more
    ///   before the quotes of the first poll that reads its listing;
    /// - where `q` of those listings' prints lapse within the life, a fourth request: `ceil(32q /
    ///   45)` under each block override at the last second's ask the print lived through and at
    ///   each block between it and the next ask, five blocks where the front's clock steps 200 ms
    ///   and one where it steps a second, each asking every size of their sides.
    ///
    /// A credit listing served is sampled at up to ten sizes more a side, seven even steps and
    /// three about the end of its pool's own tokens. It asks the front's plan at each, and the
    /// door's quote and, where the pool answers that, its `swapSteps` at each or at the few that
    /// decide: one to three calls a size. Its pool is asked seven calls more, two for what it holds
    /// of the pair, two for what its direct lane pays of that, two for the lender steps it can take
    /// and one for its router, which is asked whether it's stopped. Where a side of it may route, a
    /// request before the doors' asks its door at the read's block across its token's scale, 17 to
    /// 34 sizes and a few more where its maker's depth goes past 953,674 whole tokens, how far the
    /// route reaches, and the pool's `swapSteps` beside them where a swap can take two lender
    /// steps. A side whose route reaches past its pool's own tokens is then sampled at those of
    /// them it fills and at eight sizes up to the next, up to about 31 more, or 41 where its
    /// maker's depth goes that far, at two about the end of the first of two steps, and at up to
    /// sixteen that narrow the gaps the last poll left. Each is asked at a routed fill's gas,
    /// several times a plain quote's. On Base a poll that asks every size everything makes 24 calls
    /// for one such listing, which hold about 585 of the front's, its door's and its pool's, and
    /// 214 for ten. Most polls that ask the doors make 14, which hold about 150, and 124. They go
    /// out in several requests at once, which a node answers side by side: about 9 for the first of
    /// those polls and 4 for the others, 13 where it reads a price print, 20 where that print's
    /// source is guarded, and up to 35 where such a print lapses within the life. On BNB Chain,
    /// where they are smaller, it is about 21, or 32 where the listing carries. The `README.md` of
    /// `efficient_prop` says what they cost the node.
    ///
    /// Where the listings are of several pools, each pool's doors are asked in requests of their
    /// own, 64 pools at a time, and a listing that borrows counts as a pool of its own, since its
    /// quotes run its lenders: past the listings' read, the counts above are each pool's. A poll's
    /// books wait for the slowest pool. A pool is given half the request timeout, and on BNB Chain
    /// half a block at most: one that takes longer is left out of that poll, and from the second
    /// time in a row for ten times as long, 10 s on Ethereum and 2.25 s on BNB Chain by default.
    /// Past 64 pools a pool is asked once an earlier one ends, so a poll's books can wait up to
    /// nine tenths of the request timeout. A pool that has not answered by then, or not been asked,
    /// is left out of that poll alone, and each poll begins with other pools. Where a poll asked
    /// only part of the pools and each of those took longer twice in a row, all of those are left
    /// out so. Makers whose books must not wait for one another's can each be given a feed of their
    /// own, by a builder each with its own approved desks, added under a label of its own: name
    /// each feed's desks with [`Self::with_approved_desks`] (and
    /// [`Self::without_approved_desks_url`] where a desk is not on the list). Two feeds can then
    /// hold books of one pool: each book names its pool in its `pool_address` static attribute.
    ///
    /// One listing reading no print makes 12 calls a poll, 8 `eth_getStorageAt` and 4 `eth_call`,
    /// which run 42 door quotes of about 70k to 110k gas each: 42 calls and 84 quotes in a quiet
    /// second at 50 ms; reading a print, 18 calls a poll (88 a second, 392 quotes). Ten listings
    /// of one pool make 75 calls a poll (168 a second, 840 quotes), and 88 (368 a second, 3,920
    /// quotes) when each reads a print. A print living four seconds and posted every second lapses
    /// within each poll's life: such a listing makes 19 calls a poll on Base (92 a second, 536
    /// quotes). The default therefore needs a node that allows that rate: a rate-limited endpoint
    /// answers with errors, the polls fail, and the snapshots are withdrawn 4 s after the last
    /// refresh. For such an endpoint, set a longer `poll_interval` with [`Self::feed_config`].
    ///
    /// On Ethereum a poll that samples is four requests to the node and one POST to each state URL,
    /// sent with the first: ten POSTs a second to each URL at 100 ms. The first request is the
    /// latest header (`eth_getBlockByNumber`), and every request after it names its block by that
    /// header's hash where the node answers it (EIP-1898), at the latest block or by its number
    /// where it does not. The node is asked as on Base, less BaseTime, and, before the doors, each
    /// listing's quote contract (`ceil(n / 48)` `eth_call`s) and its settings and live-source words
    /// (`2n` `eth_getStorageAt` calls, and one for each desk contract and two a listing from it) at
    /// the latest block, from which the accounts each listing is asked under are picked. Every
    /// quote is asked at one block, the next, and again at the block after for the listings that
    /// carry: `ceil(35n / 46)` `eth_call`s for the quotes and the pools' three calls, at each time
    /// that block is asked at, and up to `ceil(32c / 46)` more for `c` carrying listings. No print
    /// or hold asks are made. On BNB Chain the second request, the listings', also reads the head's
    /// parent's header (`eth_getBlockByNumber`), for the time between the two.
    ///
    /// What the node answered at a head by its hash with no override is not asked again there: the
    /// listings, the implementation and every storage word are read once a head, the listings'
    /// words in the listings' request at a head not read yet. A poll that finds nothing the doors
    /// read changed since the last poll that sampled them asks no door: it is the header alone, one
    /// call, and the POSTs, and publishes that poll's samples (see the module doc of
    /// `efficient_prop`, "On Ethereum"); so is a poll finding no state map for the next block.
    /// Between two blocks that is every poll but the ones a state URL answers a new update on, and
    /// each of those is the header and the doors' `eth_call`s alone. With more than eight approved
    /// desks a poll reads the words of the next eight until it has read each desk's at that head.
    /// At 100 ms the polls that find nothing changed make ten calls a second, and each state URL is
    /// sent ten POSTs a second. The protocol's own API takes 20 a second of one address for each
    /// chain. Two feeds of a chain behind one address use that up, so a second one should ask five
    /// times a second (`poll_interval`). A URL that answers an error is left alone for the seconds
    /// its `Retry-After` names, 300 s at most, else for a second, twice as long after each error
    /// more, 30 s at most.
    pub fn default_feed_config(chain: Chain) -> HttpFeedConfig {
        HttpFeedConfig {
            poll_interval: if matches!(chain, Chain::Ethereum | Chain::Bsc) {
                BUILDER_POLL_INTERVAL
            } else {
                DEFAULT_POLL_INTERVAL
            },
            request_timeout: if chain == Chain::Bsc {
                BNB_REQUEST_TIMEOUT
            } else {
                DEFAULT_REQUEST_TIMEOUT
            },
            min_backoff: if chain == Chain::Bsc { Duration::ZERO } else { MIN_BACKOFF },
            max_snapshot_age: Some(Duration::from_secs(MAX_READ_LAG_SECS)),
            ..default_http_feed_config()
        }
    }

    /// The feed of the chain's own path.
    ///
    /// Fails for a chain other than Ethereum, Base, BNB Chain, Arbitrum and Robinhood, for Ethereum
    /// or BNB Chain given no state URL or another given one, for an RPC URL, a state URL or a desk
    /// list URL that is not one, for an RPC URL that is neither http nor https, for a state URL or
    /// a desk list URL that is neither https nor http to a loopback host, for a desk list's largest
    /// age under 30 s, for a `min_tvl_usd` that is negative or not finite, for a front, factory or
    /// implementation that is not an address or is the zero address, for a pool code version that
    /// cannot be read as 5, for a feed config that never withdraws a snapshot, for one whose books
    /// must hold for as long as a maker's word stands or longer ([`Self::feed_config`]), and for a
    /// number of sizes outside 1 to 64. The node's chain is checked on every poll, which fails
    /// fatally when the node serves another one the front stands on; where no front stands there,
    /// each poll fails and is retried.
    pub fn build(self) -> Result<EfficientPropFeed, FeedError> {
        telemetry::init();
        let chain = self.book_config.chain;
        let default_landing_allowance = match chain {
            Chain::Base | Chain::Arbitrum | Chain::Robinhood => DEFAULT_LANDING_ALLOWANCE,
            Chain::Ethereum => ETHEREUM_LANDING_ALLOWANCE,
            Chain::Bsc => BNB_LANDING_ALLOWANCE,
            Chain::Starknet |
            Chain::ZkSync |
            Chain::Unichain |
            Chain::Polygon |
            Chain::Plasma |
            Chain::Arc |
            Chain::Elysium |
            Chain::Custom(_) |
            _ => {
                return Err(FeedError::InvalidInput(format!(
                    "Efficient PropAMM listing doors are served on Ethereum, Base, BNB Chain, \
                     Arbitrum and Robinhood, not {chain}"
                )));
            }
        };
        let cadence = if chain == Chain::Bsc { Cadence::BNB } else { Cadence::Slots };
        let builder_chain = matches!(chain, Chain::Ethereum | Chain::Bsc);
        let next_block = match (builder_chain, self.state_urls.is_empty()) {
            (false, true) => None,
            (false, false) => {
                return Err(FeedError::InvalidInput(
                    "Efficient PropAMM state URLs are read on Ethereum and BNB Chain only".into(),
                ))
            }
            (true, true) => {
                return Err(FeedError::InvalidInput(format!(
                    "Efficient PropAMM on {chain} needs a state URL: its makers' quotes are in \
                         the next block's state map"
                )))
            }
            (true, false) => {
                let urls = self
                    .state_urls
                    .iter()
                    .enumerate()
                    .map(|(i, url)| checked_url(url, &format!("state URL {}", i + 1)))
                    .collect::<Result<Vec<_>, _>>()?;
                // Half the poll's own timeout at most, so a URL that hangs leaves the poll time
                // to read the doors from the others' maps; the reader gives less on short blocks.
                Some(NextBlockReader::new_in(
                    urls,
                    self.feed_config.request_timeout / 2,
                    cadence,
                    &self.user_agent,
                )?)
            }
        };
        let mut versions = BTreeSet::from([POOL_VERSION]);
        for version in self.versions_read_as_5 {
            if version <= 3 || !versions.insert(version) {
                return Err(FeedError::InvalidInput(format!(
                    "Efficient PropAMM pool code version {version} cannot be read as 5: it is 0 to \
                     3, 5 itself, or named twice"
                )));
            }
        }
        let desks = ApprovedDesks::new(
            self.approved_desks
                .iter()
                .map(|desk| address(desk, "approved desk"))
                .collect::<Result<_, _>>()?,
            self.approved_desks_url
                .as_deref()
                .map(|url| checked_url(url, "approved desks URL"))
                .transpose()?,
            chain.id(),
            self.approved_desks_max_age,
            self.feed_config.request_timeout / 2,
            &self.user_agent,
        )?;
        if self.approved_desks.is_empty() && self.approved_desks_url.is_none() {
            warn!(%chain, "the Efficient PropAMM feed is given no approved desk: it serves nothing");
        }
        let landing_allowance = self
            .landing_allowance
            .unwrap_or(default_landing_allowance);
        let invalid_url = |reason: String| {
            FeedError::InvalidInput(format!("Efficient PropAMM RPC URL (omitted): {reason}"))
        };
        let rpc_url = Url::parse(&self.rpc_url).map_err(|e| invalid_url(e.to_string()))?;
        if !matches!(rpc_url.scheme(), "http" | "https") {
            return Err(invalid_url("the scheme must be http or https".to_string()));
        }
        let min_tvl_usd = self.book_config.min_tvl_usd;
        if !min_tvl_usd.is_finite() || min_tvl_usd < 0.0 {
            return Err(FeedError::InvalidInput(format!(
                "Efficient PropAMM min_tvl_usd must be finite and not negative, got {min_tvl_usd}"
            )));
        }
        if !(1..=MAX_RUNGS).contains(&self.rungs) {
            return Err(FeedError::InvalidInput(format!(
                "Efficient PropAMM sizes per side must be 1 to {MAX_RUNGS}, not {}",
                self.rungs
            )));
        }
        let EfficientPropDeployment { front, factory, implementations } = &self.deployment;
        let implementations = implementations
            .iter()
            .map(|implementation| address(implementation, "front implementation"))
            .collect::<Result<Vec<_>, _>>()?;
        // An address left unset: no front answers there.
        let (front, factory) = (address(front, "front")?, address(factory, "factory")?);
        if [front, factory]
            .iter()
            .chain(&implementations)
            .any(|address| *address == Address::ZERO)
        {
            return Err(FeedError::InvalidInput(
                "Efficient PropAMM front, factory or implementation is the zero address: a \
                 deployment left unset"
                    .into(),
            ));
        }
        // A poll's books are published when its fetch ends, at most a request timeout after it
        // starts; a published snapshot is served until the next one or until it is withdrawn, at
        // most its age limit; and a route priced from it then needs time to land. A book must
        // hold for all of that.
        let Some(max_snapshot_age) = self.feed_config.max_snapshot_age else {
            return Err(FeedError::InvalidInput(
                "Efficient PropAMM books must be withdrawn once stale: set max_snapshot_age".into(),
            ));
        };
        let served = max_snapshot_age.saturating_add(landing_allowance);
        let hold = served.saturating_add(self.feed_config.request_timeout);
        if !builder_chain && hold >= MAX_WORD_LIFE {
            return Err(FeedError::InvalidInput(format!(
                "Efficient PropAMM request_timeout, max_snapshot_age and landing allowance must \
                 come to less than {MAX_WORD_LIFE:?}, the longest a maker's word stands on \
                 {chain}, not {hold:?}"
            )));
        }
        let millis = |duration: Duration| u64::try_from(duration.as_millis()).unwrap_or(u64::MAX);
        let mut reader = DoorsReader::new(
            rpc_url,
            self.book_config.chain,
            front,
            factory,
            implementations,
            self.rungs,
            self.min_tip_cap_wei,
            self.price_sources,
            desks,
            next_block,
        )?;
        reader.pool_versions = versions;
        // Half the poll's timeout, as a state URL is given, and less where what is read before took
        // longer: a pool that hangs is cut at nine tenths of the whole, and the books of the others
        // still go out in it.
        let poll_timeout = self.feed_config.request_timeout;
        reader.pool_timeout = cadence.pool_timeout(poll_timeout / 2);
        reader.lender_parts = cadence.lender_parts();
        reader.pools_within = poll_timeout * 9 / 10;
        reader.whole_every = reader.whole_every.min(poll_timeout / 2);
        Ok(EfficientPropFeed {
            feed_config: self.feed_config,
            source: EfficientPropBookSource {
                reader,
                assembler: EfficientPropBookAssembler {
                    through_fallback: self.fallback_router,
                    book_config: self.book_config,
                    usd_quote_tokens: Arc::new(self.usd_quote_tokens),
                    landing_ms: millis(landing_allowance),
                },
                hold_ms: millis(hold),
                served_ms: millis(served),
                clock: Arc::new(unix_now_ms),
                read_guard: Arc::new(ReadGuard::new(
                    "Efficient PropAMM",
                    Duration::from_secs(MAX_READ_LAG_SECS),
                )),
            },
        })
    }
}

/// `url` parsed, where a feed may read it: over https, or over http from a loopback host. A state
/// URL may carry a key and its answer decides prices, and the desk list decides whose listings are
/// served, so neither is read in the clear off the host. `what` names the URL in the error, which
/// never carries the URL itself.
fn checked_url(url: &str, what: &str) -> Result<Url, FeedError> {
    let url = Url::parse(url).map_err(|e| {
        FeedError::InvalidInput(format!("Efficient PropAMM {what} is not one: {e}"))
    })?;
    let loopback = url.host_str().is_some_and(|host| {
        // An IPv6 host is written in brackets.
        let address = host
            .trim_start_matches('[')
            .trim_end_matches(']');
        host == "localhost" ||
            address
                .parse::<IpAddr>()
                .is_ok_and(|ip| ip.is_loopback())
    });
    match url.scheme() {
        "https" => Ok(url),
        "http" if loopback => Ok(url),
        _ => Err(FeedError::InvalidInput(format!(
            "Efficient PropAMM {what} must be https, or http to a loopback host"
        ))),
    }
}

fn address(bytes: &Bytes, what: &str) -> Result<Address, FeedError> {
    Address::try_from(bytes.as_ref()).map_err(|e| {
        FeedError::InvalidInput(format!("Efficient PropAMM {what} {bytes} is not an address: {e}"))
    })
}

impl EfficientPropFeed {
    /// The desk contracts approved now, as last read by the feed.
    ///
    /// [`EfficientPropFeed`] is [`Clone`] and shares its desk-list state across clones, so a
    /// caller can keep a clone before handing the feed to [`SnapshotFeed::run`] and read the desks
    /// approved while it runs — for example, to pass each address to
    /// `PriceLevelStreamBuilder::deny_pamm` when running the price-level stream beside this feed,
    /// so maker desk contracts are not auto-detected as executable venues.
    pub fn approved_desks(&self) -> Vec<Bytes> {
        self.source
            .reader
            .desks
            .snapshot()
            .iter()
            .map(|address| Bytes::from(address.as_slice()))
            .collect()
    }
}

impl SnapshotFeed for EfficientPropFeed {
    type Snapshot = BookSnapshot<ReceivedAt>;
    type Error = FeedError;

    fn run(
        self,
        publisher: Publisher<Self::Snapshot>,
    ) -> impl Future<Output = Result<(), FeedError>> + Send + 'static {
        run_http_poll_feed(self.feed_config, publisher, self.source)
    }
}

/// One poll: every door read from the chain and turned into books.
#[derive(Clone, derive_more::Debug)]
pub(super) struct EfficientPropBookSource {
    pub(super) reader: DoorsReader,
    pub(super) assembler: EfficientPropBookAssembler,
    /// The current Unix time in milliseconds.
    #[debug(skip)]
    pub(super) clock: Arc<dyn Fn() -> u64 + Send + Sync>,
    /// How long past a poll's start, in ms, its books must hold: the request timeout, the
    /// snapshot's age limit and the landing allowance.
    pub(super) hold_ms: u64,
    /// How long past a poll's end, in ms, its books may be served and a route priced from them
    /// land: the snapshot's age limit and the landing allowance.
    pub(super) served_ms: u64,
    /// Holds the newest block a poll has read, so that a node answering from an older one is
    /// caught.
    pub(super) read_guard: Arc<ReadGuard>,
}

impl HttpSource for EfficientPropBookSource {
    type Snapshot = BookSnapshot<ReceivedAt>;

    /// A read that fails fails the poll, and so does one from a block older than a previous
    /// poll's, until ten in a row are ([`ReadGuard`]), or more than [`MAX_READ_LAG_SECS`] behind
    /// the wall clock, at the poll's start (at
    /// the read's first request, before any door is asked) or at its end: a load-balanced or
    /// lagging node would otherwise roll the books back or publish quotes of replaced words. On
    /// Ethereum, where a poll with no map for the next block serves the last books that stand, or
    /// nothing, without failing, a node whose latest block is more than two slots and that lag
    /// behind the poll's start fails it too, so a stalled node is warned of rather than silent.
    /// Doors whose sides quoted nothing are left out, so a poll where no listing fills publishes no
    /// book; so does a front with no door open yet. A poll that has never read the desk list and
    /// has no caller-approved desk fails ([`ApprovedDesks::wants_a_list`]); once a list has been
    /// taken, expiry publishes an empty snapshot (or the caller's desks the list kept) with a
    /// warning rather than failing. The read samples the doors for the books' whole life,
    /// [`Self::hold_ms`] from the poll's start; a poll that ends too late for its books to be
    /// served and land within it fails.
    async fn fetch(&self) -> Result<BookSnapshot<ReceivedAt>, FeedError> {
        let mut counted = telemetry::CountedPoll(PollOutcome::Failed);
        let (snapshot, outcome) = self.poll().await?;
        counted.0 = outcome;
        Ok(snapshot)
    }
}

impl EfficientPropBookSource {
    /// One poll, and how it ended where it publishes: see [`HttpSource::fetch`] of this source.
    async fn poll(&self) -> Result<(BookSnapshot<ReceivedAt>, PollOutcome), FeedError> {
        let started_ms = (self.clock)();
        let tokens = &self.assembler.book_config.tokens;
        let read = self
            .reader
            .read(
                |token| {
                    tokens
                        .get(&Bytes::from(token.to_vec()))
                        .map(|token| token.decimals)
                        .filter(|decimals| *decimals <= MAX_TOKEN_DECIMALS)
                },
                Hold {
                    from_ms: started_ms,
                    for_ms: self.hold_ms,
                    max_lag_secs: MAX_READ_LAG_SECS,
                    min_side_ms: self
                        .assembler
                        .landing_ms
                        .saturating_add(self.assembler.min_side_ms()),
                },
            )
            .await?;
        self.publish(read)
            .inspect_err(|_| self.reader.last_whole.forget())
    }

    /// The books of a poll's `read`, or why it's refused.
    fn publish(
        &self,
        mut read: DoorsRead,
    ) -> Result<(BookSnapshot<ReceivedAt>, PollOutcome), FeedError> {
        if self.reader.desks.wants_a_list() {
            return Err(FeedError::Connection(
                "Efficient PropAMM desk list was not read yet, and no other desk is approved"
                    .into(),
            ));
        }
        let now_ms = (self.clock)();
        let now = now_ms / 1000;
        let timestamp = read.timestamp;
        if now > timestamp.saturating_add(MAX_READ_LAG_SECS) {
            return Err(lagging(now, read.block_number, read.timestamp));
        }
        self.read_guard
            .check_block_order(read.block_number)?;
        if self.clock_behind(&read, now_ms) {
            read.doors.clear();
            read.outcome = PollOutcome::ClockBehind;
        }
        self.reader.publishes(&read.doors);
        if !read.block_lives &&
            now_ms
                .saturating_add(read.lead_ms)
                .saturating_add(self.served_ms) >
                read.until_ms
        {
            return Err(FeedError::Connection(format!(
                "Efficient PropAMM read ended at {now_ms} ms, too late for books sampled to hold \
                 until {} ms to be served and land",
                read.until_ms
            )));
        }
        Ok((BookSnapshot::received_now(self.assembler.books(&read, now_ms)), read.outcome))
    }

    /// Whether the wall clock, reading `now_ms` at the poll's end, runs behind the chain's: it
    /// reads earlier than the milliseconds of the head the read timed its sides from (BNB
    /// Chain). Each side is served until its life's end on the wall clock, so a clock that runs
    /// behind serves it that much longer: past its block's seal where it runs 100 ms behind, the
    /// landing allowance. A clock behind by less than the head's age at the poll's end goes
    /// unseen; one found behind is warned of.
    fn clock_behind(&self, read: &DoorsRead, now_ms: u64) -> bool {
        let Some(head_ms) = read
            .head_ms
            .filter(|head_ms| now_ms < *head_ms)
        else {
            return false;
        };
        if self
            .reader
            .warned
            .due(Fault::ClockBehind)
        {
            warn!(
                front = %self.reader.front(),
                head_ms,
                now_ms,
                "serving no listing while the host's clock runs behind the chain's: it reads \
                 earlier than the head's milliseconds"
            );
        }
        true
    }
}

/// The current Unix time in milliseconds.
fn unix_now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX))
}

/// Turns one [`DoorsRead`] into books: one per door between served tokens that quotes on at least
/// one side and clears the TVL floor.
#[derive(Debug, Clone)]
pub(super) struct EfficientPropBookAssembler {
    /// Whether the listings settle through the fallback router, as the caller asks.
    pub(super) through_fallback: bool,
    pub(super) book_config: BookFeedConfig,
    pub(super) usd_quote_tokens: Arc<HashSet<Bytes>>,
    /// The landing allowance, ms: how long a route sent takes to land.
    pub(super) landing_ms: u64,
}

impl EfficientPropBookAssembler {
    /// The least time a side is served for on this chain ([`MIN_SIDE_SERVED_MS`],
    /// [`BNB_MIN_SIDE_SERVED_MS`]).
    pub(super) fn min_side_ms(&self) -> u64 {
        if self.book_config.chain == Chain::Bsc {
            BNB_MIN_SIDE_SERVED_MS
        } else {
            MIN_SIDE_SERVED_MS
        }
    }

    /// The books of `read`, each side judged against the life its samples were read for, the wall
    /// clock reading `now_ms`.
    pub(super) fn books(&self, read: &DoorsRead, now_ms: u64) -> Books {
        let mut books = Books::new();
        for door in &read.doors {
            let Some(state) = self.state(door, read, now_ms) else {
                continue;
            };
            let (base, quote) = (&state.base_token.address, &state.quote_token.address);
            let system = protocol_system(&state);
            let component_id = component_id(system, base, quote, &state.door);
            // The floor counts in USD. A listing quoted in any other token is served whatever it
            // is: it is an approved desk's.
            if self.usd_quote_tokens.contains(quote) {
                let tvl_usd = sim::to_human(&state.notional_in_quote(), state.quote_token.decimals);
                if !self
                    .book_config
                    .clears_min_tvl(tvl_usd, &component_id)
                {
                    continue;
                }
            }
            // By the listing's credit mode, not by the sizes this book serves: a credit listing cut
            // to its custody sizes still fills through the route where custody falls short at the
            // fill.
            let expected_gas = EfficientPropState::expected_gas(door.credit.is_some());
            let mut book = pair_book(
                system,
                PROTOCOL_TYPE,
                self.book_config.chain,
                component_id,
                state.clone(),
                None,
            );
            book.component
                .static_attributes
                .extend([
                    (PAMM_ADDRESS_ATTRIBUTE.to_string(), state.door.clone()),
                    (POOL_ADDRESS_ATTRIBUTE.to_string(), Bytes::from(door.pool.to_vec())),
                ]);
            if let Some(cap) = door.tip_cap_wei {
                book.component.static_attributes.insert(
                    TIP_CAP_WEI_ATTRIBUTE.to_string(),
                    Bytes::from(cap.to_be_bytes_trimmed_vec()),
                );
            }
            let number = |number: u64| Bytes::from(U256::from(number).to_be_bytes_trimmed_vec());
            // On a builder chain the read's block is the one after the node's latest, which its
            // quotes were sampled for, or a last book's for one before it.
            if read.block_lives {
                book.component
                    .static_attributes
                    .insert(VALID_FROM_BLOCK_ATTRIBUTE.to_string(), number(read.block_number));
            }
            for (attribute, until) in [
                (BID_VALID_UNTIL_MS_ATTRIBUTE, state.bid_until),
                (ASK_VALID_UNTIL_MS_ATTRIBUTE, state.ask_until),
            ] {
                if let Some(until) = until {
                    book.component
                        .static_attributes
                        .insert(attribute.to_string(), number(until.unix_ms));
                }
            }
            // The fallback router asks the door for its quote ahead of the fill, which runs a
            // credit listing's route twice.
            let runs = if self.through_fallback && door.credit.is_some() { 2 } else { 1 };
            let gas_limit_addition = door.gas_limit_addition * runs;
            for (attribute, gas) in [
                (EXPECTED_GAS_ATTRIBUTE, expected_gas),
                (GAS_LIMIT_ADDITION_ATTRIBUTE, Some(gas_limit_addition)),
            ] {
                if let Some(gas) = gas {
                    book.component
                        .static_attributes
                        .insert(attribute.to_string(), number(gas));
                }
            }
            books.insert(book);
        }
        books
    }

    /// The door's state, or `None` when its tokens are not served or neither side quotes. A side
    /// quotes nothing when its samples do not hold until the end of its life on the front's clock:
    /// the book's, or sooner where its word or its print runs out within it.
    ///
    /// A side whose life ends within the book's quotes only until the last moment a route sent then
    /// lands before it: its life's end, less the landing allowance and how far the front's clock
    /// leads the wall clock. A side that would quote for less than [`MIN_SIDE_SERVED_MS`] from now
    /// quotes nothing.
    fn state(&self, door: &DoorRead, read: &DoorsRead, now_ms: u64) -> Option<EfficientPropState> {
        let base = Bytes::from(door.base.to_vec());
        let quote = Bytes::from(door.quote.to_vec());
        let (base_token, quote_token) = self
            .book_config
            .pair_tokens(&base, &quote)?;
        let holes = door
            .credit
            .as_ref()
            .is_some_and(|credit| credit.holes);
        let side = |samples: &Samples,
                    route_from: Option<U256>,
                    rung_gas: Option<&RungGasMap>,
                    walk: Option<SideWalk>,
                    holds: bool,
                    side_until_ms: u64,
                    name: &str|
         -> (Ladder, Option<Deadline>) {
            let quotes = samples
                .iter()
                .any(|(_, output)| output.is_some());
            // The reader ends a side's own life no later than the book's.
            let until_ms = side_until_ms;
            let mut deadline = None;
            if quotes && (read.block_lives || until_ms < read.until_ms) {
                let deadline_ms = until_ms
                    .saturating_sub(read.lead_ms)
                    .saturating_sub(self.landing_ms);
                if deadline_ms < now_ms.saturating_add(self.min_side_ms()) {
                    debug!(
                        listing = door.listing,
                        door = %door.door,
                        side = name,
                        until_ms,
                        "skipping side whose life ends too soon for a route to be sent and land: its \
                         print lapses, or its word or depth runs out"
                    );
                    telemetry::record_side_ending_too_soon();
                    return (Ladder::from_samples(&[], None), None);
                }
                deadline = Some(Deadline::at_unix_ms(deadline_ms, now_ms));
            }
            if quotes && !holds {
                debug!(
                    listing = door.listing,
                    door = %door.door,
                    side = name,
                    "skipping side whose later quotes the node did not show where its levels age \
                     or it reads a print, or whose print the door refuses within the book's life"
                );
                return (Ladder::from_samples(&[], None), None);
            }
            let through_fallback = rung_gas
                .filter(|_| self.through_fallback)
                .map(|rungs| {
                    rungs
                        .iter()
                        .map(|(&size, rung)| (size, rung.through_fallback()))
                        .collect::<RungGasMap>()
                });
            let rung_gas = through_fallback.as_ref().or(rung_gas);
            let ladder = Ladder::of(samples, route_from, rung_gas, holes);
            // A side with no limit has nothing to hand a solver: it fills nothing, or at one size
            // alone.
            if ladder.limit().is_none() {
                return (Ladder::from_samples(&[], None), None);
            }
            let Some(walk) = walk else {
                return (ladder, deadline);
            };
            // Between its samples the side quotes the front's own walk of it, where that walk
            // paid exactly what the door quoted at every one of them; else its chords.
            let ladder = ladder
                .clone()
                .with_walk(walk)
                .unwrap_or_else(|why| {
                    warn!(
                        listing = door.listing,
                        door = %door.door,
                        side = name,
                        %why,
                        "side quoted along its chords: the front's walk of it differs from the door"
                    );
                    ladder
                });
            (ladder, deadline)
        };
        let credit = door.credit.as_ref();
        let (bid, bid_until) = side(
            &door.bid,
            credit.and_then(|credit| credit.bid_route_from),
            credit.and_then(|credit| credit.bid_rung_gas.as_ref()),
            door.bid_walk,
            door.bid_holds,
            door.bid_until_ms,
            "bid",
        );
        let (ask, ask_until) = side(
            &door.ask,
            credit.and_then(|credit| credit.ask_route_from),
            credit.and_then(|credit| credit.ask_rung_gas.as_ref()),
            door.ask_walk,
            door.ask_holds,
            door.ask_until_ms,
            "ask",
        );
        if bid.is_empty() && ask.is_empty() {
            debug!(
                listing = door.listing,
                door = %door.door,
                "skipping listing that fills nothing"
            );
            return None;
        }
        let (bid_held, ask_held) = credit
            .map(|credit| (credit.bid_held, credit.ask_held))
            .unwrap_or_default();
        Some(
            EfficientPropState::new(
                base_token.clone(),
                quote_token.clone(),
                Bytes::from(door.door.to_vec()),
                bid,
                ask,
            )
            .with_fallback_router(self.through_fallback)
            .with_charges(
                door.direct_gas,
                credit.map_or(ROUTE_GAS, |credit| credit.own_route_gas),
                credit
                    .and_then(|credit| credit.route_gas)
                    .unwrap_or(ROUTE_GAS) +
                    if self.through_fallback { FALLBACK_LENDER_QUOTE_GAS } else { 0 },
            )
            .with_held(bid_held, ask_held)
            .with_deadlines(bid_until, ask_until)
            .with_priced_block(door.priced.clone()),
        )
    }
}

/// The protocol system a listing's book is published under: the fallback router's where it settles
/// through it, the listings' own where it is sent direct.
fn protocol_system(state: &EfficientPropState) -> &'static str {
    if state.through_fallback {
        FALLBACK_PROTOCOL_SYSTEM
    } else {
        PROTOCOL_SYSTEM
    }
}

/// The id of a listing door's book: the protocol system it is published under, the pair's base
/// and quote, then the door, since two listings may trade one pair.
fn component_id(protocol_system: &str, base: &Bytes, quote: &Bytes, door: &Bytes) -> Bytes {
    let pair = pair_component_id(protocol_system, base, quote);
    Bytes::from([pair.as_ref(), door.as_ref()].concat())
}

#[cfg(test)]
mod tests {
    use std::{
        collections::HashMap,
        sync::{
            atomic::{AtomicU32, AtomicU64, Ordering},
            Mutex,
        },
    };

    use alloy::primitives::B256;
    use num_bigint::BigUint;
    use rstest::rstest;
    use tycho_common::simulation::{errors::SimulationError, protocol_sim::ProtocolSim as _};

    use super::*;
    use crate::{
        book::{
            chain_without_id, component::PairState as _, sim::SwapDirection, Book,
            SWAP_DIRECTIONS_ATTRIBUTE,
        },
        pamm::protocols::efficient_prop::{
            desks::READ_EVERY,
            look::{DoorWatch, WHOLE_EVERY},
            steps::NO_LENDER_GAS_LIMIT,
            test_support::{
                approved_desks, book_config, bytes, cbbtc_address, deployment, desk_cell, door_of,
                own_pool, token, usdc, usdc_address, weth, weth_address, FakeAging, FakeClock,
                FakeHold, FakeLender, FakeListing, FakeNode, FakeSide, Logs, Overrides, PoolView,
                APPROVED_SOURCE, CELL_CODEHASH, FACTORY, FENCE_PRINT, FENCE_SESSION, FENCE_WORD,
                FRONT, MAX_TTL_MS, NODE_TIMESTAMP,
            },
        },
        snapshot_feed::http::test_support::spawn_http_server,
    };

    /// A source polling `node_url`, its wall clock stopped at `now_ms`, Unix milliseconds, with no
    /// price source named.
    fn source(node_url: &str, book_config: BookFeedConfig, now_ms: u64) -> EfficientPropBookSource {
        source_approving(node_url, book_config, now_ms, &[])
    }

    /// The same, naming the price sources `approved`.
    fn source_approving(
        node_url: &str,
        book_config: BookFeedConfig,
        now_ms: u64,
        approved: &[u32],
    ) -> EfficientPropBookSource {
        let builder = feed_builder(book_config, node_url.to_string())
            .approved_price_sources(approved.iter().copied());
        source_at(builder, now_ms)
    }

    /// The source `builder` gives, its wall clock stopped at `now_ms` and its front's listings
    /// [`known`].
    fn source_at(builder: EfficientPropFeedBuilder, now_ms: u64) -> EfficientPropBookSource {
        let source = patient(builder, now_ms);
        known(&source);
        source
    }

    /// The source `builder` gives, its wall clock stopped at `now_ms`, each pool's doors and each
    /// state URL given a minute: a machine that runs every test at once answers slower than a node
    /// does. Each poll reads the doors whole.
    fn patient(builder: EfficientPropFeedBuilder, now_ms: u64) -> EfficientPropBookSource {
        let mut source = builder.build().unwrap().source;
        source.clock = Arc::new(move || now_ms);
        source.reader.pool_timeout = Duration::from_secs(60);
        source.reader.pools_within = Duration::from_secs(120);
        source.reader.whole_every = Duration::ZERO;
        if let Some(next_block) = &mut source.reader.next_block {
            next_block.client = reqwest::Client::builder()
                .timeout(Duration::from_secs(60))
                .redirect(reqwest::redirect::Policy::none())
                .build()
                .unwrap();
        }
        source
    }

    /// The same, its clock at the fake node's block.
    fn known_source(builder: EfficientPropFeedBuilder) -> EfficientPropBookSource {
        source_at(builder, NODE_TIMESTAMP * 1000)
    }

    /// Leaves `source` as earlier polls would have: its front's first eight desk ids placed, and
    /// its first sixteen listing ids known, which its next poll asks the front for.
    fn known(source: &EfficientPropBookSource) {
        source
            .reader
            .finder
            .known(CELL_CODEHASH, 8, 16);
    }

    /// A builder of the fake front on `book_config`'s chain, approving the desk contracts of its
    /// first 64 desk ids.
    fn feed_builder(book_config: BookFeedConfig, node_url: String) -> EfficientPropFeedBuilder {
        EfficientPropFeedBuilder::new(book_config, node_url)
            .with_deployment(deployment())
            .without_approved_desks_url()
            .with_approved_desks(approved_desks())
    }

    /// The source `builder` gives, having polled nothing yet, as a restart leaves it.
    fn unpolled_source(builder: EfficientPropFeedBuilder) -> EfficientPropBookSource {
        patient(builder, NODE_TIMESTAMP * 1000)
    }

    /// The same of a feed polling `node_url` on Base, approving the desk contracts `desks`.
    fn unpolled(node_url: &str, desks: Vec<Bytes>) -> EfficientPropBookSource {
        unpolled_source(
            feed_builder(book_config(), node_url.to_string()).with_approved_desks(desks),
        )
    }

    /// The desk contracts of the fake front's desk ids `desks`.
    fn cells(desks: impl IntoIterator<Item = u32>) -> Vec<Bytes> {
        desks
            .into_iter()
            .map(|desk| bytes(desk_cell(desk)))
            .collect()
    }

    /// Listing `listing` as anyone may reserve it: bound to a desk no test approves.
    fn stranger(listing: u32) -> FakeListing {
        FakeListing { desk: 10_000 + listing, ..FakeListing::weth_usdc(listing) }
    }

    /// What the last of the next `polls` polls of `source` publishes, by component id, the search
    /// for the approved desks' ids that runs between two polls ended before the next.
    async fn after_polls(source: &EfficientPropBookSource, polls: usize) -> BTreeSet<String> {
        let mut published = BTreeSet::new();
        for _ in 0..polls {
            let snapshot = source.fetch().await.unwrap();
            published = snapshot.books.keys().cloned().collect();
            source.reader.finder.searched().await;
        }
        published
    }

    /// How many calls, `eth_call`s and storage words `node` has answered, whenever asked.
    fn asked(node: &FakeNode) -> impl Fn() -> [usize; 3] {
        let counts = [&node.calls, &node.eth_calls, &node.storage_reads].map(Arc::clone);
        move || {
            counts
                .each_ref()
                .map(|count| count.load(Ordering::SeqCst))
        }
    }

    /// The component ids of `listings`' doors.
    fn ids(listings: impl IntoIterator<Item = u32>) -> BTreeSet<String> {
        listings
            .into_iter()
            .map(|listing| id(listing).to_string())
            .collect()
    }

    /// The books one poll of `node` publishes, with the wall clock at the node's block timestamp.
    async fn fetch(
        node: FakeNode,
        book_config: BookFeedConfig,
    ) -> Result<HashMap<String, Book>, FeedError> {
        let now = node.timestamp * 1000;
        let server = node.spawn().await;
        let snapshot = source(&server.url(), book_config, now)
            .fetch()
            .await?;
        Ok(Arc::try_unwrap(snapshot.books).unwrap())
    }

    async fn books(node: FakeNode) -> HashMap<String, Book> {
        fetch(node, book_config())
            .await
            .unwrap()
    }

    /// A door's book id on the direct path.
    fn door_component_id(base: &Bytes, quote: &Bytes, door: &Bytes) -> Bytes {
        component_id(PROTOCOL_SYSTEM, base, quote, door)
    }

    fn id(listing: u32) -> Bytes {
        door_component_id(&bytes(weth_address()), &bytes(usdc_address()), &bytes(door_of(listing)))
    }

    fn eth(value: u64) -> BigUint {
        BigUint::from(value) * BigUint::from(10u64).pow(15)
    }

    /// The front's walk of a maker's quote reaches the book: a side of a listing that reads no
    /// print quotes it between its samples, from where the side's board word stands, so 200 USDC
    /// buys what the ladder suite's ask pays for them past its first tier, to the unit (`walk.rs`).
    /// Three others quote the chords of their samples, which pay less: a listing that reads a
    /// print, whose fence may hold its levels back, one with a credit mode, whose route may take
    /// over at any size, and one whose door pays a unit less than the walk.
    #[rstest]
    #[case::reading_no_print(FENCE_WORD, 0, 0, true)]
    #[case::reading_a_print(FENCE_PRINT, 0, 0, false)]
    #[case::with_a_credit_mode(FENCE_WORD, 2, 0, false)]
    #[case::a_door_a_unit_under_the_walk(FENCE_WORD, 0, 1, false)]
    #[tokio::test]
    async fn a_side_quotes_the_fronts_walk_where_its_door_pays_it(
        #[case] fence: u64,
        #[case] credit_mode: u8,
        #[case] door_under: u64,
        #[case] walked: bool,
    ) {
        let listing = FakeListing { fence, credit_mode, ..FakeListing::walked(1, door_under) };

        let books = books(FakeNode::new(vec![listing])).await;

        let state = state_of(&books, 1);
        let bought = state
            .get_amount_out(BigUint::from(200_000_000u64), &usdc(), &weth())
            .unwrap()
            .amount;
        let paid = BigUint::from(79_988_002_114_136_391u64);
        assert!(if walked { bought == paid } else { bought < paid }, "{bought}");
        for direction in [SwapDirection::BaseToQuote, SwapDirection::QuoteToBase] {
            let side = state.side(direction);
            let chords = Ladder::new(side.points().to_vec(), None).unwrap();
            assert_eq!(*side != chords, walked, "{direction:?}: {side:?}");
        }
    }

    /// A token whose probe, ten to its decimals and twelve more, passes 256 bits is taken as one
    /// the token list lacks, not wrapped in the reader: the listings that trade it are not served,
    /// and every other is. Anyone can deploy such a token, so one in the caller's list must not
    /// keep the feed from being built.
    #[rstest]
    #[case::at_the_most(65, true)]
    #[case::one_over(66, false)]
    #[tokio::test]
    async fn a_token_whose_probe_does_not_fit_costs_its_own_listings_alone(
        #[case] decimals: u32,
        #[case] served: bool,
    ) {
        let mut config = book_config();
        let address = bytes(cbbtc_address());
        let mut tokens = (*config.tokens).clone();
        tokens.insert(
            address.clone(),
            tycho_common::models::token::Token::new(
                &address,
                "BIG",
                decimals,
                0,
                &[Some(10_000)],
                Chain::Base,
                100,
            ),
        );
        config.tokens = Arc::new(tokens);
        let mut big = FakeListing::weth_usdc(2);
        big.base = cbbtc_address();
        let big_id = door_component_id(&address, &bytes(usdc_address()), &bytes(door_of(2)));

        let books = fetch(FakeNode::new(vec![FakeListing::weth_usdc(1), big]), config)
            .await
            .unwrap();

        assert!(books.contains_key(&id(1).to_string()));
        assert_eq!(books.contains_key(&big_id.to_string()), served);
    }

    /// One book per open door, labelled for the generic pAMM encoder with the door, priced
    /// from the door's own quotes.
    #[tokio::test]
    async fn every_open_door_is_published_as_a_book() {
        let books = books(FakeNode::new(vec![FakeListing::weth_usdc(1)])).await;

        assert_eq!(books.len(), 1);
        let book = &books[&id(1).to_string()];
        assert_eq!(book.component.protocol_system, "pamm:efficient_prop");
        assert_eq!(book.component.protocol_type_name, "efficient_prop_listing");
        assert_eq!(book.component.static_attributes["pamm_address"], bytes(door_of(1)));
        assert!(!book
            .component
            .static_attributes
            .contains_key(SWAP_DIRECTIONS_ATTRIBUTE));
        let tokens: Vec<_> = book
            .component
            .tokens
            .iter()
            .map(|token| token.address.clone())
            .collect();
        assert_eq!(tokens, [weth().address, usdc().address]);
        // The bid fills up to 1 WETH and the ask up to 3,010 USDC. Each limit is 100 parts per
        // million under that, at the output the book quotes for it.
        for (sell, buy, limit) in
            [(weth(), usdc(), 999_900_000_000_000_000u64), (usdc(), weth(), 3_009_699_000)]
        {
            let (most_in, most_out) = book
                .state
                .get_limits(sell.address.clone(), buy.address.clone())
                .unwrap();
            assert_eq!(most_in, BigUint::from(limit));
            let quoted = book
                .state
                .get_amount_out(most_in, &sell, &buy)
                .unwrap();
            assert_eq!(quoted.amount, most_out);
        }
        let half = book
            .state
            .get_amount_out(eth(500), &weth(), &usdc())
            .unwrap();
        assert_eq!(half.amount, BigUint::from(1_495_000_000u64));
    }

    /// The listing fills from 3 USDC: an ask from 3 USDC in, a bid from the WETH that pays 3 USDC
    /// at 2,990, 1,003,344,481,605,352 wei. Each side is quoted from one part in 10,000 over that,
    /// rounded up, however deep the listing: a split leg planned at the least size the state quotes
    /// and arriving up to that much under it still fills, and the state refuses one unit less.
    #[rstest]
    #[case::one_weth_deep(1)]
    #[case::a_thousand_weth_deep(1_000)]
    #[tokio::test]
    async fn a_side_is_quoted_from_the_listings_least_fill(#[case] weth_deep: u64) {
        let mut listing = FakeListing::weth_usdc(1);
        listing.bid.max_in = U256::from(weth_deep) * U256::from(10u64).pow(U256::from(18));
        listing.ask.max_in = U256::from(weth_deep * 3_010_000_000);
        let books = books(FakeNode::new(vec![listing.clone()])).await;
        let state = &books[&id(1).to_string()].state;

        for (sell, buy, least_fill, quoted_from) in [
            (weth(), usdc(), 1_003_344_481_605_352u64, 1_003_444_816_053_513u64),
            (usdc(), weth(), 3_000_000, 3_000_300),
        ] {
            let fills = |amount: u64| {
                listing
                    .quote_at(
                        Address::from_slice(&sell.address),
                        Address::from_slice(&buy.address),
                        U256::from(amount),
                        NODE_TIMESTAMP * 1000,
                    )
                    .is_some()
            };
            assert!(fills(least_fill) && !fills(least_fill - 1));
            let quotes = |amount: u64| {
                state
                    .get_amount_out(BigUint::from(amount), &sell, &buy)
                    .is_ok()
            };
            assert!(quotes(quoted_from), "{} from {quoted_from}", sell.symbol);
            assert!(!quotes(quoted_from - 1), "{} under {quoted_from}", sell.symbol);
        }
    }

    /// A poll may take two seconds, a published snapshot may then be served for four, and a route
    /// priced from it needs two more to land, so a word standing eight seconds after the wall clock
    /// at the poll's start is served for as long as its book. One that stops standing sooner, such
    /// as a word of four seconds, is served until the last moment a route then sent lands on it,
    /// and left out where that is under 200 ms away. The wall clock counts to the millisecond,
    /// however far into the block's second the read lands.
    #[rstest]
    #[case::the_books_life(BOOK_LIFE_MS, true, None)]
    #[case::a_millisecond_less(BOOK_LIFE_MS - 1, true, Some(BOOK_LIFE_MS - 1 - LANDING_MS))]
    #[case::four_seconds(4_000, true, Some(4_000 - LANDING_MS))]
    #[case::the_least_served(LANDING_MS + MIN_SIDE_SERVED_MS, true, Some(MIN_SIDE_SERVED_MS))]
    #[case::less(LANDING_MS + MIN_SIDE_SERVED_MS - 1, false, None)]
    #[tokio::test]
    async fn a_word_is_served_for_as_long_as_a_route_sent_lands_on_it(
        #[case] stands_ms: u64,
        #[case] served: bool,
        #[case] ends_in_ms: Option<u64>,
        #[values(0, 999)] into_the_second_ms: u64,
    ) {
        let now_ms = NODE_TIMESTAMP * 1000 + into_the_second_ms;
        let mut listing = FakeListing::weth_usdc(1);
        // The word's first millisecond out is its maker time plus its life plus one.
        listing.maker_ms = now_ms + stands_ms - MAX_TTL_MS - 1;
        let server = FakeNode::new(vec![listing])
            .spawn()
            .await;

        let books = source(&server.url(), book_config(), now_ms)
            .fetch()
            .await
            .unwrap()
            .books;

        assert_eq!(books.len(), usize::from(served));
        if served {
            assert_eq!(ends_of(state_of(&books, 1)), [ends_in_ms.map(|ms| now_ms + ms); 2]);
        }
    }

    /// How long past the read, by default, a book must hold: a poll's request timeout, the
    /// snapshot's age limit and the landing allowance, 2 + 4 + 2 seconds.
    const BOOK_LIFE_MS: u64 = 8_000;

    /// Beside a node, a chain is all a builder is given: by default the protocol's API names its
    /// approved desks and, where makers' updates land in the block that fills them, answers its
    /// next block's state, and a tip cap under 0.1 gwei is not served off Ethereum.
    #[rstest]
    #[case::ethereum(Chain::Ethereum, 1, true, 0)]
    #[case::bnb(Chain::Bsc, 56, true, 100_000_000)]
    #[case::base(Chain::Base, 8453, false, 100_000_000)]
    #[case::arbitrum(Chain::Arbitrum, 42161, false, 100_000_000)]
    #[case::robinhood(Chain::Robinhood, 4663, false, 100_000_000)]
    fn a_chain_alone_sets_up_its_feed(
        #[case] chain: Chain,
        #[case] number: u64,
        #[case] has_state: bool,
        #[case] min_tip_cap_wei: u64,
    ) {
        let url = |answer: &str| format!("https://api.efficientdex.com/v1/{number}/{answer}");
        let given_a_chain = || {
            let config = BookFeedConfig { chain, ..book_config() };
            EfficientPropFeedBuilder::new(config, "http://node".to_string())
        };

        let builder = given_a_chain();

        assert_eq!(builder.approved_desks_url, Some(url("approved-desks")));
        assert_eq!(builder.state_urls, Vec::from_iter(has_state.then(|| url("state"))));
        assert_eq!(builder.min_tip_cap_wei, U256::from(min_tip_cap_wei));
        assert_eq!(builder.approved_desks_max_age, Duration::from_secs(86_400));
        assert!(builder.build().is_ok());
        // What the caller sets stands in the defaults' place.
        let set = given_a_chain()
            .state_urls(["https://builder".to_string()])
            .with_approved_desks_url("https://desks")
            .min_tip_cap_wei(U256::ZERO);
        assert_eq!(set.state_urls, ["https://builder"]);
        assert_eq!(set.approved_desks_url.as_deref(), Some("https://desks"));
        assert_eq!(set.min_tip_cap_wei, U256::ZERO);
        assert_eq!(
            set.without_approved_desks_url()
                .approved_desks_url,
            None
        );
    }

    /// The book of `listing` that `books` publishes.
    fn state_of(books: &HashMap<String, Book>, listing: u32) -> &EfficientPropState {
        books[&id(listing).to_string()]
            .state
            .as_any()
            .downcast_ref::<EfficientPropState>()
            .unwrap()
    }

    /// Holds every size a book quotes on both sides, at its samples and seven between each two,
    /// to the door's quote at every block of the book's life, `life` (the front's clock at each):
    /// never above it, and never a size the door refuses.
    fn assert_holds(listing: &FakeListing, state: &EfficientPropState, life: &[u64]) {
        use crate::book::sim::SwapDirection;
        // Whether a side quotes yet on this process's clock is not what is held here.
        let state = &state.clone().with_deadlines(None, None);
        let (base, quote) = (token(listing.base), token(listing.quote));
        for (direction, token_in, token_out) in [
            (SwapDirection::BaseToQuote, base.clone(), quote.clone()),
            (SwapDirection::QuoteToBase, quote, base),
        ] {
            let points: Vec<(U256, U256)> = state.side(direction).clone().into();
            assert!(!points.is_empty(), "{direction:?} quotes nothing");
            let mut sizes = Vec::new();
            for pair in points.windows(2) {
                let ((a0, _), (a1, _)) = (pair[0], pair[1]);
                sizes.extend((0u8..8).map(|i| a0 + (a1 - a0) * U256::from(i) / U256::from(8u8)));
            }
            sizes.push(points[points.len() - 1].0);
            for &now_ms in life {
                for &amount in &sizes {
                    let book = state
                        .get_amount_out(
                            BigUint::from_bytes_be(&amount.to_be_bytes::<32>()),
                            &token_in,
                            &token_out,
                        )
                        .unwrap()
                        .amount;
                    let door = listing
                        .quote_at(
                            Address::from_slice(&token_in.address),
                            Address::from_slice(&token_out.address),
                            amount,
                            now_ms,
                        )
                        .unwrap_or_else(|| {
                            panic!("{direction:?}: the door refuses {amount} at {now_ms} ms")
                        });
                    assert!(
                        book <= BigUint::from_bytes_be(&door.to_be_bytes::<32>()),
                        "{direction:?} at {amount}, at {now_ms} ms: the book quotes {book}, the \
                         door {door}"
                    );
                }
            }
        }
    }

    /// The book of `books` that quotes `listing`.
    fn book_of<'a>(books: &'a HashMap<String, Book>, listing: &FakeListing) -> &'a Book {
        let id = door_component_id(
            &bytes(listing.base),
            &bytes(listing.quote),
            &bytes(door_of(listing.id)),
        );
        &books[&id.to_string()]
    }

    /// The book of `listing`, of any pair, that `books` publishes.
    fn state_for<'a>(
        books: &'a HashMap<String, Book>,
        listing: &FakeListing,
    ) -> &'a EfficientPropState {
        book_of(books, listing)
            .state
            .as_any()
            .downcast_ref::<EfficientPropState>()
            .unwrap()
    }

    /// What makes a door quote less where the front's clock reads earlier: nothing, a price print
    /// fed 100 ms before the read's reading (the front refuses a print from its future), or an ask
    /// bucket at its read's room and refilling at 301 USDC a second (less room earlier).
    #[derive(Clone, Copy, Debug)]
    enum Earlier {
        Nothing,
        PrintJustFed,
        AskRefilling,
    }

    /// Listing 1 of `node`, quoting less where its clock reads earlier than at its block, as
    /// `earlier` says.
    fn listing_on(node: &mut FakeNode, earlier: Earlier) -> FakeListing {
        let read_ms = node
            .clock
            .ms(node.block, node.timestamp);
        let mut listing = FakeListing::weth_usdc(1);
        match earlier {
            Earlier::Nothing => {}
            Earlier::PrintJustFed => {
                listing.fence = FENCE_PRINT;
                listing.print_fed_ms = Some(read_ms - 100);
                listing.print_ends_ms = Some(read_ms + 60_000);
            }
            Earlier::AskRefilling => listing.ask_refill = Some((read_ms, 301_000_000)),
        }
        node.listings = vec![listing.clone()];
        listing
    }

    /// Off its anchor by less than a second, behind or ahead, the front's block count lands in the
    /// block's second in some blocks and BaseTime is read in the others, so a block after the read
    /// may read earlier than it: there the door refuses a print fed just before the read, and a
    /// refilling bucket has less room. Such a front serves no book, whatever the node shows, and
    /// the poll's outcome says why.
    #[rstest]
    #[tokio::test]
    async fn a_front_whose_clock_may_step_back_serves_no_book(
        #[values(Earlier::Nothing, Earlier::PrintJustFed, Earlier::AskRefilling)] earlier: Earlier,
        #[values(
            FakeClock::behind_its_anchor(600, 200),
            FakeClock::behind_its_anchor(200, 0),
            FakeClock::ahead_of_its_anchor(600, 200),
            FakeClock::ahead_of_its_anchor(400, 0)
        )]
        clock: FakeClock,
        #[values(Overrides::Honoured, Overrides::Refused)] overrides: Overrides,
    ) {
        let mut node = FakeNode::new(Vec::new());
        node.clock = clock;
        node.overrides = overrides;
        listing_on(&mut node, earlier);
        let now = node.timestamp * 1000;
        let node = node.spawn().await;

        let (snapshot, outcome) = source(&node.url(), book_config(), now)
            .poll()
            .await
            .unwrap();

        assert!(snapshot.books.is_empty());
        assert_eq!(outcome, PollOutcome::ClockMayStepBack);
    }

    /// A front whose clock may step back is warned of, and not on every poll.
    #[tokio::test]
    async fn a_front_whose_clock_may_step_back_is_warned_of_once() {
        let mut node = FakeNode::new(vec![FakeListing::weth_usdc(1)]);
        node.clock = FakeClock::behind_its_anchor(600, 200);
        let now = node.timestamp * 1000;
        let node = node.spawn().await;
        let source = source(&node.url(), book_config(), now);
        let logs = Logs::default();
        let _logging = logs.warnings();

        for _ in 0..3 {
            assert!(source
                .fetch()
                .await
                .unwrap()
                .books
                .is_empty());
        }

        assert_eq!(logs.count("until its clock no longer steps back"), 1);
    }

    /// The two clocks Base's front reads never read earlier at a later block: its count on its
    /// anchor, a block every 200 ms, or BaseTime alone where the count is a second or more off it,
    /// on Base or on a fork making a block a second. There the same listings are served, and hold
    /// for their life, with or without the node showing later blocks; but for the listing reading
    /// a print, whose print's life only later blocks show, which is left out without them.
    #[rstest]
    #[tokio::test]
    async fn a_front_whose_clock_cannot_step_back_serves_its_books(
        #[values(Earlier::Nothing, Earlier::PrintJustFed, Earlier::AskRefilling)] earlier: Earlier,
        #[values(
            FakeClock::counted(200),
            FakeClock::counted(0),
            FakeClock::base_time_blocks(2, 200),
            FakeClock::base_time(200)
        )]
        clock: FakeClock,
        #[values(Overrides::Honoured, Overrides::Refused)] overrides: Overrides,
    ) {
        let mut node = FakeNode::new(Vec::new());
        node.clock = clock;
        node.overrides = overrides;
        let listing = listing_on(&mut node, earlier);
        let life = node.life(node.timestamp * 1000, BOOK_LIFE_MS);
        let served = !matches!((earlier, overrides), (Earlier::PrintJustFed, Overrides::Refused));

        let books = books(node).await;

        if served {
            assert_holds(&listing, state_of(&books, 1), &life);
        } else {
            assert!(books.is_empty());
        }
    }

    /// A listing whose price reads a print fills only while that print is younger than the
    /// listing allows, and no later print is assumed. A print that outlives the book's life is
    /// served for all of it; one that lapses within it is served with each side's deadline, from
    /// which it quotes nothing: the last moment a route priced from it can be sent and land while
    /// the print lives. Where that leaves less than 200 ms to send one in, the listing is left
    /// out: here a print lapsing 2.1 s after the read, with two seconds to land.
    #[rstest]
    #[case::the_print_outlives_the_book(BOOK_LIFE_MS, true, false)]
    #[case::the_print_lapses_at_the_books_last_moment(BOOK_LIFE_MS - 1, true, false)]
    #[case::the_print_lapses_within_the_book(BOOK_LIFE_MS - 1_001, true, true)]
    #[case::the_print_lapses_soon(4_000, true, true)]
    #[case::the_print_lapses_too_soon(2_100, false, true)]
    #[tokio::test]
    async fn a_listing_is_served_only_while_its_print_lives(
        #[case] print_left_ms: u64,
        #[case] served: bool,
        #[case] cut: bool,
        #[values(FakeClock::seal(), FakeClock::counted(0), FakeClock::counted(600))]
        clock: FakeClock,
    ) {
        let mut node = FakeNode::new(Vec::new());
        node.clock = clock;
        let listing = print_listing_on(&mut node, FENCE_PRINT, print_left_ms, None);
        let wall = node.timestamp * 1000;
        let life = node.life(wall, BOOK_LIFE_MS);
        assert!(listing
            .quote_at(weth_address(), usdc_address(), U256::from(10u64.pow(17)), life[0])
            .is_some());

        let books = books(node).await;

        assert_eq!(books.len(), usize::from(served));
        if served {
            assert_serves_its_print(&listing, state_of(&books, 1), &life, wall, cut);
        }
    }

    /// The landing allowance by default, ms.
    const LANDING_MS: u64 = 2_000;

    /// Holds `state`, `listing`'s book read with the wall clock at `wall_ms`, to its print: each
    /// side has a deadline exactly where `cut`, and holds at every block of `life` at which a
    /// route sent before it may land, where the door fills it, so never past the print.
    fn assert_serves_its_print(
        listing: &FakeListing,
        state: &EfficientPropState,
        life: &[u64],
        wall_ms: u64,
        cut: bool,
    ) {
        use crate::book::sim::SwapDirection;
        // The front's clock leads the wall clock at the read by this much, or none.
        let lead = life[0].saturating_sub(wall_ms);
        let mut served = life.len();
        for direction in [SwapDirection::BaseToQuote, SwapDirection::QuoteToBase] {
            let until = state.side_until(direction);
            assert_eq!(until.is_some(), cut, "{direction:?}: {until:?}");
            if let Some(until) = until {
                assert!(until.unix_ms >= wall_ms + 200, "{direction:?}: {until:?}");
                let lands_by = until.unix_ms + lead + LANDING_MS;
                served = served.min(
                    life.iter()
                        .filter(|&&ms| ms < lands_by)
                        .count(),
                );
                let print_ends = listing.print_ends_ms.unwrap();
                assert!(lands_by <= print_ends + 1, "{direction:?}: lands by {lands_by}");
            }
        }
        assert_holds(listing, state, &life[..served]);
    }

    /// A print that lives 4 s, posted every second, is read between 0 and 1 s old: the side is
    /// served at the default settings, a book's life of 8 s, with a deadline that lets a route
    /// sent before it land while the print lives, never past it.
    #[rstest]
    #[tokio::test]
    async fn a_print_living_four_seconds_is_served_at_the_defaults(
        #[values(0, 400, 999)] age_ms: u64,
        #[values(
            FakeClock::seal(),
            FakeClock::counted(0),
            FakeClock::counted(600),
            FakeClock::base_time_blocks(1, 200)
        )]
        clock: FakeClock,
    ) {
        let mut node = FakeNode::new(Vec::new());
        node.clock = clock;
        let mut listing = print_listing_on(&mut node, FENCE_PRINT, 3_999 - age_ms, None);
        let read_ms = listing.print_ends_ms.unwrap() + age_ms - 3_999;
        listing.print_fed_ms = Some(read_ms - age_ms);
        node.listings = vec![listing.clone()];
        let wall = node.timestamp * 1000;
        let life = node.life(wall, BOOK_LIFE_MS);

        let books = books(node).await;

        assert_serves_its_print(&listing, state_of(&books, 1), &life, wall, true);
    }

    /// Where a print lapses between two seconds' asks, a fourth request asks every size of its
    /// sides at the last ask's block and at each block between it and the next, so the side's
    /// deadline falls at the last block the print lives, not up to a second sooner: on a counted
    /// clock read at the start of a second, a print lapsing 3.1 s after the read is asked at 2.8,
    /// 3.0, 3.2, 3.4 and 3.6 s. A print lapsing so soon that no route could be sent in and land
    /// is left out without it.
    #[rstest]
    #[case::lapsing_within_the_life(3_100, 1, 4, 16)]
    #[case::lapsing_too_soon(1_100, 0, 3, 11)]
    #[tokio::test]
    async fn a_print_lapsing_within_the_life_is_asked_block_by_block(
        #[case] print_left_ms: u64,
        #[case] books_served: usize,
        #[case] requests: usize,
        #[case] eth_calls: usize,
    ) {
        let mut node = FakeNode::new(Vec::new());
        node.clock = FakeClock::counted(0);
        print_listing_on(&mut node, FENCE_PRINT, print_left_ms, None);
        let calls = Arc::clone(&node.eth_calls);
        let now = node.timestamp * 1000;
        let server = node.spawn().await;

        let books = source(&server.url(), book_config(), now)
            .fetch()
            .await
            .unwrap()
            .books;

        assert_eq!(books.len(), books_served);
        assert_eq!(server.request_count(), requests);
        assert_eq!(calls.load(Ordering::SeqCst), eth_calls);
        if books_served == 1 {
            use crate::book::sim::SwapDirection;
            let state = state_of(&books, 1);
            // The print's last block is 3.0 s after the read: a route sent by 1.0 s lands by it.
            let until = state
                .side_until(SwapDirection::BaseToQuote)
                .unwrap();
            assert_eq!(until.unix_ms, now + 3_001 - LANDING_MS);
        }
    }

    /// A side whose print lapses within the book's life quotes every size it would quote were its
    /// print to outlive the life: a size refused only at an ask after the print lapsed is not
    /// dropped, since the side is not served there.
    #[tokio::test]
    async fn a_side_cut_at_its_print_keeps_its_sizes() {
        let points = |books: &HashMap<String, Book>| {
            use crate::book::sim::SwapDirection;
            let state = state_of(books, 1);
            [SwapDirection::BaseToQuote, SwapDirection::QuoteToBase].map(|direction| {
                let points: Vec<(U256, U256)> = state.side(direction).clone().into();
                points
                    .into_iter()
                    .map(|(amount, _)| amount)
                    .collect::<Vec<_>>()
            })
        };
        let read = |print_left_ms: u64| async move {
            let mut node = FakeNode::new(Vec::new());
            node.clock = FakeClock::counted(0);
            print_listing_on(&mut node, FENCE_PRINT, print_left_ms, None);
            books(node).await
        };
        let outliving = read(60_000).await;
        let cut = read(3_100).await;

        assert!(!points(&outliving)[0].is_empty());
        assert_eq!(points(&cut), points(&outliving));
    }

    /// A cut side stops quoting on this process's clock where its deadline says: a print lapsing
    /// 3.1 s after the read, with two seconds to land, quotes for one second more.
    #[tokio::test]
    async fn a_cut_sides_deadline_is_that_far_ahead_on_the_monotonic_clock() {
        use crate::book::sim::SwapDirection;
        let mut node = FakeNode::new(Vec::new());
        node.clock = FakeClock::counted(0);
        print_listing_on(&mut node, FENCE_PRINT, 3_100, None);

        let books = books(node).await;

        let until = state_of(&books, 1)
            .side_until(SwapDirection::BaseToQuote)
            .unwrap();
        let left = until
            .at
            .saturating_duration_since(std::time::Instant::now());
        assert!(left <= Duration::from_millis(1_001), "{left:?}");
        assert!(left >= Duration::from_millis(500), "{left:?}");
    }

    /// Each side keeps its own deadline: the bid's depth expires 4 s after the read, so the door
    /// refuses every bid from then, while the ask fills for the book's life.
    #[tokio::test]
    async fn each_side_keeps_its_own_deadline() {
        use crate::book::sim::SwapDirection;
        let mut node = FakeNode::new(Vec::new());
        node.clock = FakeClock::counted(0);
        let mut listing = print_listing_on(&mut node, FENCE_PRINT, 60_000, None);
        listing.bid_depth_expires = node.timestamp + 4;
        node.listings = vec![listing.clone()];
        let now = node.timestamp * 1000;

        let books = books(node).await;

        let state = state_of(&books, 1);
        let bid = state
            .side_until(SwapDirection::BaseToQuote)
            .unwrap();
        assert_eq!(bid.unix_ms, now + 3_801 - LANDING_MS);
        assert_eq!(state.side_until(SwapDirection::QuoteToBase), None);
    }

    /// Where the node refuses one block of the fourth request, the side's life ends before it,
    /// even where the door fills at later blocks: no gap in what it shows is bridged. A print
    /// lapsing 3.5 s after the read lives at 2.8, 3.0, 3.2 and 3.4 s; with 3.0 s refused the bid
    /// lives to 2.8 s.
    #[tokio::test]
    async fn a_refused_block_ends_a_sides_life_before_it() {
        use crate::book::sim::SwapDirection;
        let mut node = FakeNode::new(Vec::new());
        node.clock = FakeClock::counted(0);
        let listing = print_listing_on(&mut node, FENCE_PRINT, 3_500, None);
        node.refused_blocks = vec![node.block + 15];
        let now = node.timestamp * 1000;
        let wall = now;
        let life = node.life(wall, BOOK_LIFE_MS);

        let books = books(node).await;

        assert_eq!(books.len(), 1);
        let state = state_of(&books, 1);
        let until = state
            .side_until(SwapDirection::BaseToQuote)
            .unwrap();
        assert_eq!(until.unix_ms, now + 2_801 - LANDING_MS);
        assert_serves_its_print(&listing, state, &life, wall, true);
    }

    /// Listing 1 of `node`, a WETH/USDC listing of fence kind `fence` reading a print that the
    /// front refuses as stale `print_left_ms` after the read, and, where `closed_after_ms` is set,
    /// fills again in a SESSION listing's closed phase from that long after the read, its session
    /// word then holding a `closedAfter` of 60 s.
    fn print_listing_on(
        node: &mut FakeNode,
        fence: u64,
        print_left_ms: u64,
        closed_after_ms: Option<u64>,
    ) -> FakeListing {
        let read_ms = node
            .clock
            .ms(node.block, node.timestamp);
        let mut listing = FakeListing::weth_usdc(1);
        listing.fence = fence;
        listing.print_ends_ms = Some(read_ms + print_left_ms);
        listing.closed_from_ms = closed_after_ms.map(|after| read_ms + after);
        listing.closed_after_s = if closed_after_ms.is_some() { 60 } else { 0 };
        node.listings = vec![listing.clone()];
        listing
    }

    /// Whether `listing`'s door fills a tenth of a WETH at each of `life`'s blocks.
    fn fills_over(listing: &FakeListing, life: &[u64]) -> Vec<bool> {
        life.iter()
            .map(|&ms| {
                listing
                    .quote_at(weth_address(), usdc_address(), U256::from(10u64.pow(17)), ms)
                    .is_some()
            })
            .collect()
    }

    /// A listing that reads a price print fills while the print is young enough, and a SESSION
    /// listing fills again in its closed phase, once its print is stale for its closed-phase
    /// delay; between the two the door refuses every size. A print fresh at the read that the
    /// door refuses later in the book's life is served only until its deadline, though a SESSION
    /// listing's door fills again at the life's end. Here the print lapses 3 s after the read, and
    /// the SESSION listing's closed phase starts 5 s after it. A node that hides later blocks
    /// cannot show the print's life at all.
    #[rstest]
    #[case::a_session_listing_refusing_until_its_closed_phase(FENCE_SESSION, Some(5_000))]
    #[case::a_print_listing_going_stale(FENCE_PRINT, None)]
    #[tokio::test]
    async fn a_listing_whose_print_refuses_within_the_books_life_is_served_until_it_does(
        #[case] fence: u64,
        #[case] closed_after_ms: Option<u64>,
        #[values(FakeClock::counted(0), FakeClock::base_time_blocks(1, 200), FakeClock::seal())]
        clock: FakeClock,
        #[values(Overrides::Honoured, Overrides::Refused)] overrides: Overrides,
    ) {
        let mut node = FakeNode::new(Vec::new());
        node.clock = clock;
        node.overrides = overrides;
        let listing = print_listing_on(&mut node, fence, 3_000, closed_after_ms);
        let wall = node.timestamp * 1000;
        let life = node.life(wall, BOOK_LIFE_MS);
        let fills = fills_over(&listing, &life);
        assert!(fills[0] && fills.contains(&false));
        assert_eq!(fills[fills.len() - 1], closed_after_ms.is_some());

        let books = books(node).await;

        // Served for as long as its print lives, which the node shows only under its overrides.
        let served = overrides == Overrides::Honoured;
        assert_eq!(books.len(), usize::from(served));
        if served {
            assert_serves_its_print(&listing, state_of(&books, 1), &life, wall, true);
        }
    }

    /// A listing reading a print whose print outlives the book fills at every block of the life,
    /// so it is served and holds for it: a PRINT listing, and a SESSION listing with no closed
    /// phase, which reads its print as a PRINT listing does.
    #[rstest]
    #[case::a_print_listing(FENCE_PRINT)]
    #[case::a_session_listing_with_no_closed_phase(FENCE_SESSION)]
    #[tokio::test]
    async fn a_listing_whose_print_fills_for_the_books_life_is_served(
        #[case] fence: u64,
        #[values(FakeClock::counted(0), FakeClock::base_time_blocks(1, 200), FakeClock::seal())]
        clock: FakeClock,
    ) {
        let mut node = FakeNode::new(Vec::new());
        node.clock = clock;
        let listing = print_listing_on(&mut node, fence, 60_000, None);
        let life = node.life(node.timestamp * 1000, BOOK_LIFE_MS);
        assert!(!fills_over(&listing, &life).contains(&false));

        let books = books(node).await;

        assert_holds(&listing, state_of(&books, 1), &life);
    }

    /// A SESSION listing with a closed phase is served in whichever phase the book's life falls:
    /// while its print is fresh, as a PRINT listing is, and once that print is `closedAfter` old,
    /// when its door fills on it again. In the gap between the two the door refuses every size at
    /// the read, and no book is served. Here the print lapses and the closed phase starts at the
    /// given offsets from the read, ms.
    #[rstest]
    #[case::in_its_open_phase(60_000, 120_000, true)]
    #[case::in_its_gap(-1_000, 3_000, false)]
    #[case::in_its_closed_phase(-10_000, -5_000, true)]
    #[tokio::test]
    async fn a_session_listing_is_served_in_either_phase(
        #[case] print_ends_ms: i64,
        #[case] closed_from_ms: i64,
        #[case] served: bool,
        #[values(FakeClock::counted(0), FakeClock::base_time_blocks(1, 200), FakeClock::seal())]
        clock: FakeClock,
    ) {
        let mut node = FakeNode::new(Vec::new());
        node.clock = clock;
        let read_ms = node
            .clock
            .ms(node.block, node.timestamp);
        let at = |offset: i64| {
            read_ms
                .checked_add_signed(offset)
                .unwrap()
        };
        let mut listing = FakeListing::weth_usdc(1);
        listing.fence = FENCE_SESSION;
        listing.print_ends_ms = Some(at(print_ends_ms));
        listing.closed_from_ms = Some(at(closed_from_ms));
        listing.closed_after_s = 60;
        node.listings = vec![listing.clone()];
        let life = node.life(node.timestamp * 1000, BOOK_LIFE_MS);
        assert_eq!(!fills_over(&listing, &life).contains(&false), served);

        let books = books(node).await;

        assert_eq!(books.len(), usize::from(served));
        if served {
            assert_holds(&listing, state_of(&books, 1), &life);
        }
    }

    /// A print's life is asked once a second, so a SESSION listing whose two phases may stand less
    /// than two seconds apart, its closed one `closedAfter` after the print and its open one up to
    /// its maximum age, is left out: its door could refuse between two asks. The maximum age is 16
    /// bits of the settings word, `closedAfter` 16 of the session word: the front takes an age of
    /// 60 s at most, so 65,535 ms tests the field's width alone.
    #[rstest]
    #[case::two_seconds_apart(60, 58_000, true)]
    #[case::a_millisecond_less(60, 58_001, false)]
    #[case::the_longest_maximum_age(60, 65_535, false)]
    #[case::a_closed_phase_past_it(257, 65_535, true)]
    #[tokio::test]
    async fn a_session_listing_is_served_only_with_two_seconds_between_its_phases(
        #[case] closed_after_s: u64,
        #[case] max_age_ms: u64,
        #[case] served: bool,
    ) {
        let mut node = FakeNode::new(Vec::new());
        node.clock = FakeClock::counted(0);
        let listing = FakeListing {
            closed_after_s,
            max_age_ms,
            ..print_listing_on(&mut node, FENCE_SESSION, 60_000, Some(120_000))
        };
        node.listings = vec![listing];

        assert_eq!(books(node).await.len(), usize::from(served));
    }

    /// A SESSION listing whose session word the node does not answer may have a closed phase, so
    /// it is left out; a PRINT or WORD listing does not read that word, and is served.
    #[rstest]
    #[case::session(FENCE_SESSION, false)]
    #[case::print(FENCE_PRINT, true)]
    #[case::word(FENCE_WORD, true)]
    #[tokio::test]
    async fn a_session_listing_whose_session_word_is_unread_is_left_out(
        #[case] fence: u64,
        #[case] served: bool,
    ) {
        let mut node = FakeNode::new(Vec::new());
        node.clock = FakeClock::counted(0);
        let mut listing = print_listing_on(&mut node, fence, 60_000, None);
        listing.unread_words = vec![13];
        node.listings = vec![listing.clone()];
        let life = node.life(node.timestamp * 1000, BOOK_LIFE_MS);

        let books = books(node).await;

        assert_eq!(books.len(), usize::from(served));
        if served {
            assert_holds(&listing, state_of(&books, 1), &life);
        }
    }

    /// A listing reading a price print fills at its source's answer, read in the fill itself, and a
    /// source's code can tell a fill from a quote: one may answer well where the transaction
    /// carries no gas price, as every quote here does, and worse in a real fill. So where the
    /// caller names price sources, such a listing is served only where every source it is bound to,
    /// its primary and its backup, is one of them; a listing reading no print reads no source,
    /// whatever it is bound to.
    #[rstest]
    #[case::print_on_an_approved_source(FENCE_PRINT, false, (APPROVED_SOURCE, 0), true)]
    #[case::print_on_another(FENCE_PRINT, false, (9, 0), false)]
    #[case::print_with_an_approved_backup(FENCE_PRINT, false, (APPROVED_SOURCE, 2), true)]
    #[case::print_with_another_backup(FENCE_PRINT, false, (APPROVED_SOURCE, 9), false)]
    #[case::print_on_another_with_an_approved_backup(FENCE_PRINT, false, (9, 2), false)]
    #[case::print_on_none(FENCE_PRINT, false, (0, 0), false)]
    // Ids are 32 bits: 65,537 and 65,538 are not 1 and 2, which their low 16 bits read.
    #[case::print_on_an_id_past_16_bits(FENCE_PRINT, false, (65_536 + APPROVED_SOURCE, 0), false)]
    #[case::print_with_a_backup_past_16_bits(FENCE_PRINT, false, (APPROVED_SOURCE, 65_538), false)]
    #[case::session_on_another(FENCE_SESSION, false, (9, 0), false)]
    #[case::session_on_an_approved_source(FENCE_SESSION, false, (APPROVED_SOURCE, 0), true)]
    #[case::tied_on_another(FENCE_PRINT, true, (9, 0), false)]
    #[case::word_on_another(FENCE_WORD, false, (9, 0), true)]
    #[tokio::test]
    async fn a_listing_reading_a_print_is_served_only_on_approved_sources(
        #[case] fence: u64,
        #[case] tied: bool,
        #[case] sources: (u32, u32),
        #[case] served: bool,
    ) {
        let mut node = FakeNode::new(Vec::new());
        node.clock = FakeClock::counted(0);
        let mut listing = print_listing_on(&mut node, fence, 60_000, None);
        listing.tied = tied;
        listing.sources = sources;
        node.listings = vec![listing.clone()];
        let life = node.life(node.timestamp * 1000, BOOK_LIFE_MS);
        let now = node.timestamp * 1000;
        let server = node.spawn().await;

        let books = source_approving(&server.url(), book_config(), now, &[APPROVED_SOURCE, 2])
            .fetch()
            .await
            .unwrap()
            .books;

        assert_eq!(books.len(), usize::from(served));
        if served {
            assert_holds(&listing, state_of(&books, 1), &life);
        }
    }

    /// A tied listing is not served, its source named or not: it walks its maker's ladder from
    /// its print rather than its word, which no few samples bound over a book's life. A listing
    /// reading a print whose live source's copy the node does not answer may be tied to a source
    /// whose lane is unknown, and is left out too. A listing on a guarded source is served (see
    /// `a_listing_on_a_guarded_source_holds_through_its_lanes_hold`), and one reading no print
    /// reads no source, whatever its copy says.
    #[rstest]
    #[case::print_on_an_unguarded_source(FENCE_PRINT, false, false, None, true)]
    #[case::print_on_a_guarded_source(FENCE_PRINT, false, true, None, true)]
    #[case::session_on_a_guarded_source(FENCE_SESSION, false, true, None, true)]
    #[case::tied_on_a_guarded_source(FENCE_PRINT, true, true, None, false)]
    #[case::tied_on_an_unguarded_copy(FENCE_PRINT, true, false, None, false)]
    #[case::print_whose_copy_is_unread(FENCE_PRINT, false, false, Some(2), false)]
    #[case::word_with_a_guarded_copy(FENCE_WORD, false, true, None, true)]
    #[case::word_whose_copy_is_unread(FENCE_WORD, false, false, Some(2), true)]
    #[tokio::test]
    async fn a_tied_listing_or_one_whose_sources_copy_is_unread_is_left_out(
        #[case] fence: u64,
        #[case] tied: bool,
        #[case] guarded: bool,
        #[case] unread: Option<u64>,
        #[case] served: bool,
    ) {
        let mut node = FakeNode::new(Vec::new());
        node.clock = FakeClock::counted(0);
        let mut listing = print_listing_on(&mut node, fence, 60_000, None);
        listing.tied = tied;
        listing.guarded = guarded;
        listing.unread_words = unread.into_iter().collect();
        node.listings = vec![listing.clone()];
        let life = node.life(node.timestamp * 1000, BOOK_LIFE_MS);

        let books = books(node).await;

        assert_eq!(books.len(), usize::from(served));
        if served {
            assert_holds(&listing, state_of(&books, 1), &life);
        }
    }

    /// The most the bid of [`guarded_listing_on`] pays out, as a maker's bucket or the pool's room
    /// bounds it: 2,989.5 USDC, which 1 WETH passes at the held print and not at the kept one.
    const GUARDED_BID_CAP: u64 = 2_989_500_000;

    /// Listing 1 of `node`, a PRINT WETH/USDC listing on a guarded source whose lane holds
    /// `hold_ms` and answers `lane_hold_ms` for it, a post having replaced the print
    /// `posted_before_ms` before the read, with the maker's word: within the hold the bid pays
    /// `bid_ppm` less and the ask `ask_ppm` less. The bid drifts `bid_drift` ppm a second and pays
    /// out at most [`GUARDED_BID_CAP`], so 1 WETH (2,990 USDC at the kept print) fills within a
    /// hold of the bid, is refused once it ends, and fills again once the drift brings it under the
    /// cap, before the next second's ask of the print. Each side fills from one atom, so its
    /// smallest size shows its print living at every ask.
    fn guarded_listing_on(
        node: &mut FakeNode,
        hold_ms: u64,
        lane_hold_ms: Option<u64>,
        posted_before_ms: u64,
        (bid_ppm, ask_ppm): (u64, u64),
        bid_drift: u64,
    ) -> FakeListing {
        let read_ms = node
            .clock
            .ms(node.block, node.timestamp);
        let mut listing = print_listing_on(node, FENCE_PRINT, 60_000, None);
        listing.guarded = true;
        listing.maker_ms = read_ms - posted_before_ms;
        listing.lane_hold_ms = lane_hold_ms;
        listing.held = Some(FakeHold {
            from_ms: read_ms - posted_before_ms,
            for_ms: hold_ms,
            bid_ppm,
            ask_ppm,
        });
        listing.aging.bid_drift = bid_drift;
        listing.bid_out_cap = Some(U256::from(GUARDED_BID_CAP));
        listing.min_fill = 0;
        listing.bid.min_in = U256::from(1u8);
        listing.ask.min_in = U256::from(1u8);
        node.listings = vec![listing.clone()];
        listing
    }

    /// The books the second of two polls of `node` publishes, by one source: the first asks a
    /// guarded source's lane its hold, which the second samples.
    async fn books_after_a_poll(node: FakeNode) -> HashMap<String, Book> {
        let now = node.timestamp * 1000;
        let server = node.spawn().await;
        let source = source(&server.url(), book_config(), now);
        source.fetch().await.unwrap();
        let snapshot = source.fetch().await.unwrap();
        Arc::try_unwrap(snapshot.books).unwrap()
    }

    /// A listing whose live source is guarded is served: its lane prices a fill's side at the
    /// worst of the prints it still holds, for its `HOLD_MS` after a post replaced one, so where a
    /// post moved the price at or just before the read the door quotes that side less within the
    /// hold and more once it ends, past an output bound it then refuses. So every block of the
    /// hold after the read's is sampled, through the first that is past it, and the book holds at
    /// every block of its life: here a post that moved the price up holds the bid 300 ppm down, at
    /// the read's block or the block before, and one that moved it down holds the ask, on the first
    /// poll, which asks the lane its hold, and on the one after. A lane on
    /// Base holds 400 ms, and 2 s where the front's clock reads the block's second; the bid drifts
    /// 250 ppm a second there and 70 here, so 1 WETH is refused from the hold's end until the drift
    /// brings it under the cap, within a second.
    #[rstest]
    #[case::moved_up_at_the_read(0, (300, 0))]
    #[case::moved_up_a_block_before_the_read(200, (300, 0))]
    #[case::moved_down_at_the_read(0, (0, 300))]
    #[tokio::test]
    async fn a_listing_on_a_guarded_source_holds_through_its_lanes_hold(
        #[case] posted_before_ms: u64,
        #[case] held_ppm: (u64, u64),
        #[values(
            FakeClock::counted(0),
            FakeClock::counted(600),
            FakeClock::base_time_blocks(1, 200),
            FakeClock::seal()
        )]
        clock: FakeClock,
    ) {
        let mut node = FakeNode::new(Vec::new());
        node.clock = clock;
        let (hold_ms, drift) = if clock.fast_blocks { (400, 250) } else { (2_000, 70) };
        let listing = guarded_listing_on(
            &mut node,
            hold_ms,
            Some(hold_ms),
            posted_before_ms,
            held_ppm,
            drift,
        );
        let life = node.life(node.timestamp * 1000, BOOK_LIFE_MS);
        let one_weth = U256::from(10u64.pow(18));
        let fills = |ms: u64| {
            listing
                .quote_at(weth_address(), usdc_address(), one_weth, ms)
                .is_some()
        };
        assert_eq!(fills(life[0]), held_ppm.0 != 0);
        assert!(life.iter().any(|&ms| !fills(ms)));
        assert!(fills(life[life.len() - 1]));

        let first = books(node.clone()).await;
        let books = books_after_a_poll(node).await;

        assert_holds(&listing, state_of(&first, 1), &life);
        assert_holds(&listing, state_of(&books, 1), &life);
    }

    /// Where a guarded source's lane does not answer its `HOLD_MS`, the longest a lane holds, 2 s,
    /// is sampled: here a lane holding 2 s on a front counting 200 ms blocks, the bid drifting
    /// 70 ppm a second, so 1 WETH is refused from 2 s after the read to 2.4 s.
    #[tokio::test]
    async fn a_lanes_hold_it_does_not_answer_is_sampled_as_the_longest() {
        let mut node = FakeNode::new(Vec::new());
        node.clock = FakeClock::counted(0);
        let listing = guarded_listing_on(&mut node, 2_000, None, 0, (300, 0), 70);
        let life = node.life(node.timestamp * 1000, BOOK_LIFE_MS);

        let books = books(node).await;

        assert_holds(&listing, state_of(&books, 1), &life);
    }

    /// The ask of a guarded listing, bound by its output (the pool's room), holds through its
    /// lane's hold as the bid does: a post that moved the price down holds the ask 300 ppm down at
    /// the read, so 3,010 USDC (1 WETH at the kept print) fills within the hold, is refused from
    /// its end, and fills again once the ask's drift brings it under the cap.
    #[tokio::test]
    async fn an_ask_bound_by_its_output_holds_through_its_lanes_hold() {
        let mut node = FakeNode::new(Vec::new());
        node.clock = FakeClock::counted(0);
        let mut listing = guarded_listing_on(&mut node, 400, Some(400), 0, (0, 300), 0);
        listing.bid_out_cap = None;
        listing.aging.ask_drift = 250;
        listing.ask_out_cap = Some(U256::from(999_833_000_000_000_000u64));
        node.listings = vec![listing.clone()];
        let life = node.life(node.timestamp * 1000, BOOK_LIFE_MS);
        let most = U256::from(3_010_000_000u64);
        let fills = |ms: u64| {
            listing
                .quote_at(usdc_address(), weth_address(), most, ms)
                .is_some()
        };
        assert!(fills(life[0]));
        assert!(life.iter().any(|&ms| !fills(ms)));
        assert!(fills(life[life.len() - 1]));

        let first = books(node.clone()).await;
        let books = books_after_a_poll(node).await;

        assert_holds(&listing, state_of(&first, 1), &life);
        assert_holds(&listing, state_of(&books, 1), &life);
    }

    /// A size the door refuses only at the first block after the read is not quoted: the hold of a
    /// post made a block before the read ends there, and the bid's drift (300 ppm a second) brings
    /// 1 WETH back under the cap by the next block.
    #[tokio::test]
    async fn a_size_refused_only_at_the_first_block_after_the_read_is_not_quoted() {
        let mut node = FakeNode::new(Vec::new());
        node.clock = FakeClock::counted(0);
        let listing = guarded_listing_on(&mut node, 400, Some(400), 200, (300, 0), 300);
        let life = node.life(node.timestamp * 1000, BOOK_LIFE_MS);
        let one_weth = U256::from(10u64.pow(18));
        let fills = |ms: u64| {
            listing
                .quote_at(weth_address(), usdc_address(), one_weth, ms)
                .is_some()
        };
        assert_eq!(
            life.iter()
                .take(4)
                .map(|&ms| fills(ms))
                .collect::<Vec<_>>(),
            [true, false, true, true]
        );

        let first = books(node.clone()).await;
        let books = books_after_a_poll(node).await;

        assert_holds(&listing, state_of(&first, 1), &life);
        assert_holds(&listing, state_of(&books, 1), &life);
    }

    /// A lane's `HOLD_MS` is an immutable of its code: the first poll serving a listing on it asks
    /// for it, in one `eth_call` more, and every poll samples the hold it answered, or the longest
    /// where it refused. A lane is a contract its pool's operator names, so one that refuses is not
    /// asked at every poll.
    #[rstest]
    #[case::answered(400, Some(400), 250)]
    #[case::refused(2_000, None, 70)]
    #[tokio::test]
    async fn a_lane_is_asked_its_hold_once(
        #[case] hold_ms: u64,
        #[case] answer: Option<u64>,
        #[case] bid_drift: u64,
    ) {
        let mut node = FakeNode::new(Vec::new());
        node.clock = FakeClock::counted(0);
        let listing = guarded_listing_on(&mut node, hold_ms, answer, 0, (300, 0), bid_drift);
        let life = node.life(node.timestamp * 1000, BOOK_LIFE_MS);
        let (reads, calls) = (Arc::clone(&node.hold_ms_reads), Arc::clone(&node.eth_calls));
        let now = node.timestamp * 1000;
        let server = node.spawn().await;
        let source = source(&server.url(), book_config(), now);

        source.fetch().await.unwrap();
        let first = calls.swap(0, Ordering::SeqCst);
        let books = source.fetch().await.unwrap().books;

        assert_eq!(reads.load(Ordering::SeqCst), 1);
        assert_eq!(calls.load(Ordering::SeqCst) + 1, first);
        let books = Arc::try_unwrap(books).unwrap();
        assert_holds(&listing, state_of(&books, 1), &life);
    }

    /// A lane that answers a longer hold than any lane keeps is sampled as the longest, so that it
    /// does not set how many blocks a poll asks: no more than where the lane refused.
    #[tokio::test]
    async fn a_lanes_hold_past_the_longest_asks_no_more_blocks() {
        let mut asked = Vec::new();
        for answer in [Some(400), None, Some(u64::MAX)] {
            let mut node = FakeNode::new(Vec::new());
            node.clock = FakeClock::counted(0);
            guarded_listing_on(&mut node, 400, answer, 0, (300, 0), 250);
            let calls = Arc::clone(&node.eth_calls);
            books(node).await;
            asked.push(calls.load(Ordering::SeqCst));
        }

        assert!(asked[0] < asked[1], "{asked:?}");
        assert_eq!(asked[1], asked[2]);
    }

    /// A node that refuses or ignores the overrides cannot show a guarded listing's hold, nor its
    /// print's life: the listing is left out.
    #[rstest]
    #[case::refused(Overrides::Refused)]
    #[case::ignored(Overrides::Ignored)]
    #[tokio::test]
    async fn without_overrides_a_listing_on_a_guarded_source_is_left_out(
        #[case] overrides: Overrides,
    ) {
        let mut node = FakeNode::new(Vec::new());
        node.clock = FakeClock::counted(0);
        node.overrides = overrides;
        guarded_listing_on(&mut node, 400, Some(400), 0, (300, 0), 250);

        let books = books(node).await;

        assert!(books.is_empty());
    }

    /// A swap is charged one figure where its pool's own tokens pay it, whatever its listing reads
    /// (the word alone, a print, a print from a guarded source) and wherever its pair sits among
    /// its pool's tokens: a WETH/USDC listing of a pool whose token 0 is WETH and token 1 USDC, one
    /// whose WETH is its pool's token 1, one whose USDC is its pool's token 2, and a cbBTC/USDC
    /// listing of a pool holding cbBTC as its token 2 and USDC as its token 1.
    #[rstest]
    #[case::weth_token_0_and_usdc_token_1(weth_address(), 0, None)]
    #[case::weth_token_1_and_usdc_token_0(weth_address(), 1, None)]
    #[case::weth_token_0_and_usdc_token_2(weth_address(), 0, Some(2))]
    #[case::cbbtc_token_2_and_usdc_token_1(cbbtc_address(), 2, Some(1))]
    #[tokio::test]
    async fn a_listing_is_charged_the_same_whatever_it_reads_and_wherever_its_pair_sits(
        #[case] base: Address,
        #[case] base_index: u8,
        #[case] quote_index: Option<u8>,
        #[values(FENCE_WORD, FENCE_PRINT, FENCE_SESSION)] fence: u64,
        #[values(false, true)] guarded: bool,
    ) {
        let mut node = FakeNode::new(Vec::new());
        node.clock = FakeClock::counted(0);
        let listing = FakeListing {
            base,
            base_index,
            quote_index,
            guarded,
            ..print_listing_on(&mut node, fence, 60_000, None)
        };
        node.listings = vec![listing.clone()];

        let books = books(node).await;

        assert_eq!(least_charges(state_for(&books, &listing)), [91_000u64; 2].map(BigUint::from));
    }

    /// A listing of a stock token's pair, whose fills ask the front's asset module for its verdict,
    /// is served as any other, whatever it reads: its door's quote runs the same module, and no
    /// quote is above it. It is charged the same figure, which its fills cost more than.
    #[rstest]
    #[case::the_word_alone(FENCE_WORD, None)]
    #[case::a_print(FENCE_PRINT, None)]
    #[case::a_session(FENCE_SESSION, Some(120_000))]
    #[tokio::test]
    async fn a_listing_of_a_stock_pair_is_served_as_any_other(
        #[case] fence: u64,
        #[case] closed_after_ms: Option<u64>,
    ) {
        let mut node = FakeNode::new(Vec::new());
        node.clock = FakeClock::counted(0);
        let stock = FakeListing {
            asset_module: true,
            ..print_listing_on(&mut node, fence, 60_000, closed_after_ms)
        };
        node.listings = vec![stock.clone(), FakeListing::weth_usdc(2)];
        let life = node.life(node.timestamp * 1000, BOOK_LIFE_MS);

        let books = books(node).await;

        assert_eq!(ids_of(&books), ids([1, 2]));
        let state = state_of(&books, 1);
        assert_holds(&stock, state, &life);
        assert_eq!(least_charges(state), [91_000u64; 2].map(BigUint::from));
    }

    /// A stock is quoted no longer than its asset module lets its door fill: not at all where it is
    /// halted at the read, until the refusal where the listing reads a print, and not at all on the
    /// word alone, whose life has no cut. The other listing is served throughout.
    #[rstest]
    #[case::halted_on_the_word_alone(FENCE_WORD, 0, None)]
    #[case::halted_on_a_print(FENCE_PRINT, 0, None)]
    #[case::a_switch_nearing_on_the_word_alone(FENCE_WORD, 3_100, None)]
    #[case::a_switch_nearing_on_a_print(FENCE_PRINT, 3_100, Some(3_001 - LANDING_MS))]
    #[tokio::test]
    async fn a_stock_is_quoted_no_longer_than_its_module_lets_it_fill(
        #[case] fence: u64,
        #[case] refuses_after_ms: u64,
        #[case] quoted_for_ms: Option<u64>,
        #[values(0, 2)] credit_mode: u8,
    ) {
        let mut node = FakeNode::new(Vec::new());
        node.clock = FakeClock::counted(0);
        let now = node.timestamp * 1000;
        let stock = FakeListing {
            asset_module: true,
            module_refuses_from_ms: Some(now + refuses_after_ms),
            credit_mode,
            ..print_listing_on(&mut node, fence, 60_000, None)
        };
        node.listings = vec![stock, FakeListing::weth_usdc(2)];

        let books = books(node).await;

        let Some(quoted_for_ms) = quoted_for_ms else {
            assert_eq!(ids_of(&books), ids([2]));
            return;
        };
        assert_eq!(ids_of(&books), ids([1, 2]));
        for direction in [SwapDirection::BaseToQuote, SwapDirection::QuoteToBase] {
            let until = state_of(&books, 1).side_until(direction);
            assert_eq!(until.map(|until| until.unix_ms), Some(now + quoted_for_ms));
        }
    }

    /// Each poll reads its doors anew: a listing whose closed phase a new print has ended is quoted
    /// on that print, until it lapses, and once its stock is halted it is not quoted.
    #[tokio::test]
    async fn a_new_print_or_a_halt_between_two_polls_is_in_the_next_book() {
        let mut node = FakeNode::new(Vec::new());
        node.clock = FakeClock::counted(0);
        let now = node.timestamp * 1000;
        let listing = FakeListing {
            asset_module: true,
            print_ends_ms: Some(now - 10_000),
            closed_from_ms: Some(now - 8_000),
            ..print_listing_on(&mut node, FENCE_SESSION, 0, Some(0))
        };
        node.listings = vec![listing];
        let node = Arc::new(Mutex::new(node));
        let server = FakeNode::spawn_shared(Arc::clone(&node)).await;
        let source = source(&server.url(), book_config(), now);
        let bid_until = |books: &HashMap<String, Book>| {
            state_of(books, 1)
                .side_until(SwapDirection::BaseToQuote)
                .map(|until| until.unix_ms)
        };

        let in_closed_phase = source.fetch().await.unwrap();
        assert_eq!(bid_until(&in_closed_phase.books), None);

        {
            let mut node = node.lock().unwrap();
            node.listings[0].print_ends_ms = Some(now + 3_100);
            node.listings[0].closed_from_ms = Some(now + 5_100);
        }
        let on_the_new_print = source.fetch().await.unwrap();
        assert_eq!(bid_until(&on_the_new_print.books), Some(now + 3_001 - LANDING_MS));

        node.lock().unwrap().listings[0].module_refuses_from_ms = Some(now);
        assert!(source
            .fetch()
            .await
            .unwrap()
            .books
            .is_empty());
    }

    /// Holds that `builder` does not build, for `reason`.
    fn assert_refused(builder: EfficientPropFeedBuilder, reason: &str) {
        let error = builder.build().unwrap_err();
        assert!(
            matches!(&error, FeedError::InvalidInput(message) if message.contains(reason)),
            "{error}"
        );
    }

    /// The component ids of `books`.
    fn ids_of(books: &HashMap<String, Book>) -> BTreeSet<String> {
        books.keys().cloned().collect()
    }

    /// The gas `state` charges its least size sampled selling base, and its least buying it.
    fn least_charges(state: &EfficientPropState) -> [BigUint; 2] {
        [SwapDirection::BaseToQuote, SwapDirection::QuoteToBase].map(|direction| {
            charged(state, direction, state.side(direction).points()[0].0).unwrap()
        })
    }

    /// On Base too a listing is served only where its maker's desk contract is approved, the
    /// front's CREATE2 child under the code hash the front answers.
    #[tokio::test]
    async fn a_listing_on_base_of_a_desk_not_approved_is_left_out() {
        let other = FakeListing { desk: 7, ..FakeListing::weth_usdc(2) };
        let server = FakeNode::new(vec![FakeListing::weth_usdc(1), other])
            .spawn()
            .await;
        let source =
            known_source(feed_builder(book_config(), server.url()).with_approved_desks(cells([1])));

        assert_eq!(quoted_by(&source).await, ids([1]));
    }

    /// With no price source named, a listing is served on any it reads. One reading a print whose
    /// binding the node does not answer is left out, its source named or not, and one reading no
    /// print is served all the same.
    #[rstest]
    #[case::none_named(&[], false, &[1, 2])]
    #[case::none_named_and_the_word_unread(&[], true, &[1])]
    #[case::its_source_named_and_the_word_unread(&[9], true, &[1])]
    #[tokio::test]
    async fn with_no_price_source_named_a_listing_is_served_on_any_it_reads(
        #[case] named: &[u32],
        #[case] unread: bool,
        #[case] served: &[u32],
    ) {
        let mut node = FakeNode::new(Vec::new());
        node.clock = FakeClock::counted(0);
        let unread_words = if unread { vec![10] } else { Vec::new() };
        let print = FakeListing {
            id: 2,
            door_listing: 2,
            sources: (9, 0),
            unread_words: unread_words.clone(),
            ..print_listing_on(&mut node, FENCE_PRINT, 60_000, None)
        };
        let word = FakeListing { unread_words, ..FakeListing::weth_usdc(1) };
        node.listings = vec![word, print];
        let now = node.timestamp * 1000;
        let server = node.spawn().await;

        let source = source_approving(&server.url(), book_config(), now, named);

        assert_eq!(quoted_by(&source).await, ids(served.iter().copied()));
    }

    /// A listing whose settings word cannot be read is left out alone, not the other listings of
    /// its pool.
    #[tokio::test]
    async fn a_listing_whose_settings_word_is_unread_leaves_its_pools_other_listings_served() {
        let kept = FakeListing::weth_usdc(2);
        let unread =
            FakeListing { pool: kept.pool, unread_words: vec![1], ..FakeListing::weth_usdc(1) };
        let server = FakeNode::new(vec![unread, kept])
            .spawn()
            .await;
        let source = known_source(feed_builder(book_config(), server.url()));

        assert_eq!(quoted_by(&source).await, ids([2]));
    }

    /// An operator may rebind a listing's source: each poll reads the binding at its own block, so
    /// where the caller names sources, a listing rebound to another is left out from the next poll.
    #[tokio::test]
    async fn a_listing_rebound_to_a_source_not_approved_is_left_out_from_the_next_poll() {
        let mut node = FakeNode::new(Vec::new());
        node.clock = FakeClock::counted(0);
        let listing = print_listing_on(&mut node, FENCE_PRINT, 60_000, None);
        let mut rebound = node.clone();
        rebound.listings[0].sources = (9, 0);
        let now = node.timestamp * 1000;
        let (before, after) = (node.spawn().await, rebound.spawn().await);
        let source = |url: String| source_approving(&url, book_config(), now, &[APPROVED_SOURCE]);
        let first = source(before.url());
        assert_eq!(first.fetch().await.unwrap().books.len(), 1);
        let mut second = source(after.url());
        second.read_guard = Arc::clone(&first.read_guard);

        let books = second.fetch().await.unwrap().books;

        assert!(books.is_empty(), "listing {} is served on a source not approved", listing.id);
    }

    /// A print's life is asked with the smallest and the largest size a side is sampled at. Where
    /// the door refuses the smallest throughout (here the halvings' smallest, under the door's
    /// minimum on a listing with no least fill), the largest shows the print's life, and the side
    /// is served from its other sizes, whether or not it reads a print.
    #[rstest]
    #[case::reading_no_print(FENCE_WORD)]
    #[case::reading_a_print(FENCE_PRINT)]
    #[tokio::test]
    async fn a_print_whose_smallest_size_the_door_always_refuses_is_shown_by_its_largest(
        #[case] fence: u64,
    ) {
        let mut node = FakeNode::new(Vec::new());
        node.clock = FakeClock::counted(0);
        let mut listing = print_listing_on(&mut node, fence, 60_000, None);
        listing.min_fill = 0;
        node.listings = vec![listing.clone()];
        let smallest = U256::from(10u64.pow(18)) >> (DEFAULT_RUNGS - 1);
        assert!(listing
            .quote_at(weth_address(), usdc_address(), smallest, node.timestamp * 1000)
            .is_none());
        let life = node.life(node.timestamp * 1000, BOOK_LIFE_MS);

        let books = books(node).await;

        assert_holds(&listing, state_of(&books, 1), &life);
    }

    /// The front refuses every size while it refuses a print, so a door that fills the smallest
    /// size at each ask took the print there, though it refused that size at the read: here a
    /// premium of 100 ppm, closing 500 ms after the read, takes the bid's least size under the
    /// listing's minimum at the read alone. The bid is served from its larger sizes.
    #[tokio::test]
    async fn a_print_is_shown_by_its_smallest_size_where_the_read_alone_refuses_it() {
        let mut node = FakeNode::new(Vec::new());
        node.clock = FakeClock::counted(0);
        let mut listing = print_listing_on(&mut node, FENCE_PRINT, 60_000, None);
        listing.aging = FakeAging { premium: 100, window_ms: 500, ..FakeAging::default() };
        node.listings = vec![listing.clone()];
        let life = node.life(node.timestamp * 1000, BOOK_LIFE_MS);
        let floor = U256::from(1_003_444_816_053_513u64);
        let read = node.timestamp * 1000;
        assert!(listing
            .quote_at(weth_address(), usdc_address(), floor, read)
            .is_none());
        assert!(listing
            .quote_at(weth_address(), usdc_address(), floor, read + 800)
            .is_some());

        let books = books(node).await;

        assert_holds(&listing, state_of(&books, 1), &life);
    }

    /// The front refuses every size while it refuses a print, so a side is left out only where
    /// the door refuses both its smallest and its largest size at an ask. A side whose least size
    /// drifts under the listing's minimum within the life drops that size alone: here the least
    /// size the bid is sampled at, on stepped depth, fills until its drift takes its output under
    /// the minimum, at 27 ppm a second in the life's last second, past the last ask, and at 49 ppm
    /// a second from about 4.2 s, refused at the asks after.
    #[rstest]
    #[case::reading_no_print(FENCE_WORD, 27)]
    #[case::reading_a_print(FENCE_PRINT, 27)]
    #[case::reading_a_print_refused_at_the_asks(FENCE_PRINT, 49)]
    #[tokio::test]
    async fn a_print_side_whose_least_fill_drifts_under_the_minimum_keeps_its_larger_sizes(
        #[case] fence: u64,
        #[case] drift: u64,
    ) {
        use crate::book::sim::SwapDirection;
        let mut node = FakeNode::new(Vec::new());
        node.clock = FakeClock::counted(0);
        let mut listing = print_listing_on(&mut node, fence, 60_000, None);
        listing.bid = FakeSide::stepped_weth_bid();
        listing.aging.bid_drift = drift;
        node.listings = vec![listing.clone()];
        let life = node.life(node.timestamp * 1000, BOOK_LIFE_MS);
        // 100 ppm over the bid's least fill, 3 USDC at the full fill's average price, 105 ppm
        // under the top rung's; the asks fall 800 ms into each second after the read's, the last
        // 6.8 s after it, and the life's last block 7.8 s.
        let floor = U256::from(1_003_550_188_823_339u64);
        let read = node.timestamp * 1000;
        let refused_from = if drift == 27 { 7_800 } else { 4_800 };
        assert_eq!(life[life.len() - 1], read + 7_800);
        assert!(listing
            .quote_at(weth_address(), usdc_address(), floor, read + refused_from - 1_000)
            .is_some());
        assert!(listing
            .quote_at(weth_address(), usdc_address(), floor, read + refused_from)
            .is_none());

        let books = books(node).await;

        let state = state_of(&books, 1);
        let bid: Vec<(U256, U256)> = state
            .side(SwapDirection::BaseToQuote)
            .clone()
            .into();
        assert!(bid[0].0 > floor, "the bid quotes its least size");
        assert_holds(&listing, state, &life);
    }

    /// A size the door refuses at any ask is not quoted, though the door fills it at the read and
    /// at the life's end: here the bid's least size, or its largest (1 WETH, its halving 0.5 WETH
    /// not refused), is refused from 2 s to 3 s after the read, across the ask 2.8 s after it,
    /// while the other fills throughout.
    #[rstest]
    #[case::the_smallest(1_003_444_816_053_513, 1_003_444_816_053_513)]
    #[case::the_largest(600_000_000_000_000_000, 1_000_000_000_000_000_000)]
    #[tokio::test]
    async fn a_size_refused_at_an_ask_is_not_quoted(#[case] least: u64, #[case] most: u64) {
        use crate::book::sim::SwapDirection;
        let mut node = FakeNode::new(Vec::new());
        node.clock = FakeClock::counted(0);
        let mut listing = print_listing_on(&mut node, FENCE_PRINT, 60_000, None);
        let (least, most) = (U256::from(least), U256::from(most));
        let read = node.timestamp * 1000;
        listing.bid_refused = Some((read + 2_000, read + 3_000, least, most));
        node.listings = vec![listing.clone()];
        let life = node.life(node.timestamp * 1000, BOOK_LIFE_MS);
        for (at, fills) in [(read, true), (read + 2_800, false), (read + 7_800, true)] {
            assert_eq!(
                listing
                    .quote_at(weth_address(), usdc_address(), most, at)
                    .is_some(),
                fills
            );
        }

        let books = books(node).await;

        let state = state_of(&books, 1);
        let bid: Vec<(U256, U256)> = state
            .side(SwapDirection::BaseToQuote)
            .clone()
            .into();
        assert!(
            bid.iter()
                .all(|&(amount, _)| amount < least || amount > most),
            "the bid quotes a size refused at an ask"
        );
        assert_holds(&listing, state, &life);
    }

    /// A node that refuses a block override, ignores it, or moves its time alone cannot show how
    /// long a print lives, so a listing reading one is left out, however long its print lasts
    /// and though its levels cannot age; a listing reading none beside it is served. So is one
    /// that answers some overrides and not others: here the life's end, at an odd block, and
    /// every other second's ask. A node that shows nothing at the life's end is warned of, and not
    /// on every poll.
    #[rstest]
    #[case::refused(Overrides::Refused, 1)]
    #[case::ignored(Overrides::Ignored, 1)]
    #[case::time_only(Overrides::TimeOnly, 1)]
    #[case::some_answered(Overrides::OddBlocksOnly, 0)]
    #[tokio::test]
    async fn without_overrides_a_listing_reading_a_print_is_left_out(
        #[case] overrides: Overrides,
        #[case] warnings: usize,
    ) {
        let word = FakeListing::weth_usdc(1);
        let mut node = FakeNode::new(Vec::new());
        node.clock = FakeClock::counted(0);
        let mut print = print_listing_on(&mut node, FENCE_PRINT, 60_000, None);
        print.id = 2;
        print.door_listing = 2;
        print.desk = 2;
        let mut session = print_listing_on(&mut node, FENCE_SESSION, 60_000, Some(120_000));
        session.id = 3;
        session.door_listing = 3;
        session.desk = 3;
        node.listings = vec![word.clone(), print, session];
        node.overrides = overrides;
        let now = node.timestamp * 1000;
        let life = node.life(now, BOOK_LIFE_MS);
        let node = node.spawn().await;
        let source = source(&node.url(), book_config(), now);
        let logs = Logs::default();
        let _logging = logs.warnings();

        for _ in 0..2 {
            let books = source.fetch().await.unwrap().books;
            assert_eq!(ids_of(&books), ids([1]));
            assert_holds(&word, state_of(&books, 1), &life);
        }

        assert_eq!(logs.count("leaving out listings that read a price print"), warnings);
    }

    /// A listing reading a print is probed at the last block of each second of the book's life
    /// after the read's and before its last, in the third request: on Base's clock, read at the
    /// start of a second, seven more `eth_call`s, and eight read 400 ms into it, its life then
    /// ending 400 ms into its eighth second after. One reading none adds nothing: four, the
    /// listings, the doors, and the quotes at the read and at the life's end. The listing's pool
    /// is asked how many lenders it has in the `eth_call` that asks the doors, and its other views
    /// once, in the one that asks the quotes at the read: six calls, and no `eth_call` of their
    /// own.
    #[rstest]
    #[case::reading_no_print(FENCE_WORD, 0, 4)]
    #[case::reading_no_print_read_into_a_second(FENCE_WORD, 400, 4)]
    #[case::reading_a_print(FENCE_PRINT, 0, 11)]
    #[case::reading_a_print_read_into_a_second(FENCE_PRINT, 400, 12)]
    #[case::reading_a_session_print(FENCE_SESSION, 0, 11)]
    #[tokio::test]
    async fn a_print_is_probed_each_second_of_the_life_in_the_third_request(
        #[case] fence: u64,
        #[case] into_second_ms: u64,
        #[case] eth_calls: usize,
    ) {
        let mut node = FakeNode::new(Vec::new());
        node.clock = FakeClock::counted(into_second_ms);
        print_listing_on(&mut node, fence, 60_000, None);
        let (calls, views) = (Arc::clone(&node.eth_calls), Arc::clone(&node.pool_views));
        let now = node.timestamp * 1000;
        let server = node.spawn().await;

        let books = source(&server.url(), book_config(), now)
            .fetch()
            .await
            .unwrap()
            .books;

        assert_eq!(books.len(), 1);
        assert_eq!(server.request_count(), 3);
        assert_eq!(calls.load(Ordering::SeqCst), eth_calls);
        assert_eq!(views.load(Ordering::SeqCst), 6);
    }

    /// The landing allowance is the caller's to set: with none, a word standing six seconds past
    /// the poll's start, its request timeout and the snapshot's age limit, is served.
    #[tokio::test]
    async fn the_landing_allowance_is_configurable() {
        let mut listing = FakeListing::weth_usdc(1);
        listing.maker_ms = NODE_TIMESTAMP * 1000 + 6_000 - MAX_TTL_MS - 1;
        let node = FakeNode::new(vec![listing]);
        let server = node.spawn().await;
        let mut source = feed_builder(book_config(), server.url())
            .landing_allowance(Duration::ZERO)
            .build()
            .unwrap()
            .source;
        source.clock = Arc::new(|| NODE_TIMESTAMP * 1000);
        known(&source);

        assert_eq!(
            source
                .fetch()
                .await
                .unwrap()
                .books
                .len(),
            1
        );
    }

    /// When each side of `state` stops quoting, Unix ms: its bid, then its ask.
    fn ends_of(state: &EfficientPropState) -> [Option<u64>; 2] {
        [SwapDirection::BaseToQuote, SwapDirection::QuoteToBase].map(|direction| {
            state
                .side_until(direction)
                .map(|until| until.unix_ms)
        })
    }

    /// The word's life is capped at the front's: a word posted with a longer one runs out as
    /// if it had the cap.
    #[tokio::test]
    async fn a_word_lives_no_longer_than_the_fronts_cap() {
        let now_ms = NODE_TIMESTAMP * 1000;
        let mut listing = FakeListing::weth_usdc(1);
        listing.maker_ms = now_ms - MAX_TTL_MS + 3_000;
        listing.life_s = 600;

        let books = books(FakeNode::new(vec![listing.clone()])).await;

        assert_eq!(ends_of(state_for(&books, &listing)), [Some(now_ms + 3_001 - LANDING_MS); 2]);
    }

    /// The gas `state` charges a swap of `amount` in `direction`, or its refusal.
    fn charged(
        state: &EfficientPropState,
        direction: SwapDirection,
        amount: U256,
    ) -> Result<BigUint, SimulationError> {
        let (token_in, token_out) = match direction {
            SwapDirection::BaseToQuote => (&state.base_token, &state.quote_token),
            SwapDirection::QuoteToBase => (&state.quote_token, &state.base_token),
        };
        state
            .get_amount_out(
                BigUint::from_bytes_be(&amount.to_be_bytes::<32>()),
                token_in,
                token_out,
            )
            .map(|result| result.gas)
    }

    /// What a credit listing's swap on `chain` is charged: of its pool's own tokens by the direct
    /// lane, the same through the pool's swap, and at a Morpho Blue lender whose step no plan says.
    fn credit_gas(chain: Chain) -> [u64; 3] {
        if chain == Chain::Ethereum {
            [110_000, 255_000, 420_000]
        } else if chain == Chain::Base {
            [130_000, 210_000, 390_000]
        } else {
            [105_000, 210_000, 390_000]
        }
    }

    /// Whether `books` quote the credit listing `listing` through its route, past the 0.1 WETH its
    /// pool's custody pays. Its bid is held to the door's own answer at every size, and every size
    /// to its path's charge: a routed one to that of its pool's own tokens where they pay it, else
    /// of its lenders.
    fn routes(books: &HashMap<String, Book>, listing: &FakeListing) -> bool {
        let custody_most = U256::from(100_000_000_000_000_000u64);
        let at_venus = listing
            .lenders
            .iter()
            .all(|lender| lender.kind == 2);
        let [direct, own_route, at_morpho] = credit_gas(book_of(books, listing).component.chain);
        let route_gas = if at_venus { 1_250_000 } else { at_morpho };
        let state = state_for(books, listing);
        let bid = state
            .side(SwapDirection::BaseToQuote)
            .points();
        for &(amount, output) in bid {
            assert_eq!(Some(output), listing.bid.quote(amount), "the door's own answer");
            let gas = if amount <= custody_most {
                direct
            } else if output <= listing.bid.own_out() {
                own_route
            } else {
                route_gas
            };
            assert_eq!(
                charged(state, SwapDirection::BaseToQuote, amount).unwrap(),
                BigUint::from(gas),
                "{amount}"
            );
        }
        assert_eq!(least_charges(state), [direct; 2].map(BigUint::from));
        bid.last()
            .is_some_and(|&(most, _)| most > custody_most)
    }

    /// A listing of credit mode 3, which routes what its pool's custody holds too, or of a mode the
    /// front does not know today, is not served.
    #[rstest]
    #[tokio::test]
    async fn a_listing_of_another_credit_mode_is_not_served(#[values(3, 4)] credit_mode: u8) {
        let other = FakeListing { credit_mode, ..FakeListing::weth_usdc(2) };

        let books = books(FakeNode::new(vec![FakeListing::weth_usdc(1), other])).await;

        assert_eq!(ids_of(&books), ids([1]));
    }

    /// A credit listing is served on Base with its words standing in storage: each size is asked
    /// the door's quote and the front's plan at the read's block and at every later moment of the
    /// life sampled, and quoted at the least output where every moment agrees on its path. The
    /// bid's sizes inside the 0.1 WETH prefix fill from custody and those above it through the
    /// route, each charged its path's gas, nothing quoted between them; the ask is all custody.
    #[rstest]
    #[case::the_pool_route(1)]
    #[case::the_venue_route(2)]
    #[tokio::test]
    async fn a_credit_listing_on_base_is_served_with_its_route_and_each_paths_gas(
        #[case] credit_mode: u8,
    ) {
        let listing = FakeListing {
            credit_mode,
            bid: FakeSide::credit_weth_bid(),
            ..FakeListing::weth_usdc(1)
        };

        let books = books(FakeNode::new(vec![listing.clone()])).await;

        assert!(routes(&books, &listing));
        let state = state_for(&books, &listing);
        let bid = state.side(SwapDirection::BaseToQuote);
        let (custody_most, custody_out) = *bid
            .points()
            .iter()
            .rfind(|(amount, _)| *amount <= U256::from(100_000_000_000_000_000u64))
            .unwrap();
        let across = custody_most + U256::from(1u8);
        let refused = charged(state, SwapDirection::BaseToQuote, across).unwrap_err();
        let SimulationError::InvalidInput(_, Some(partial)) = refused else {
            panic!("expected the custody's fill handed back, got {refused}");
        };
        // 100 parts per million under the custody's most.
        let (handed_back, _) = bid
            .quote(custody_most - custody_most.div_ceil(U256::from(10_000u64)))
            .unwrap();
        assert!(handed_back < custody_out);
        assert_eq!(partial.amount, BigUint::from_bytes_be(&handed_back.to_be_bytes::<32>()));
    }

    /// A credit listing on Base whose pool pays the bid itself up to `own` WETH base units, and
    /// whose lender fills the maker's whole depth, 1 WETH, at 2,980: its door reports that depth
    /// fillable, and not where the pool's own tokens end.
    fn routed_whole(own: u64) -> FakeListing {
        FakeListing {
            credit_mode: 2,
            bid: FakeSide {
                credit_route: Some((U256::from(own), U256::from(2_980_000_000u64))),
                ..FakeSide::weth_bid()
            },
            ..FakeListing::weth_usdc(1)
        }
    }

    /// The pool says what it pays of its own tokens, and the bid is sampled just under and just
    /// over their end: a size 1% from it is quoted on either side, at its path's gas.
    #[rstest]
    #[case::at_a_fourteenth_of_the_depth(70_000_000_000_000_000)]
    #[case::near_the_whole_of_it(950_000_000_000_000_000)]
    #[tokio::test]
    async fn a_credit_listing_is_quoted_on_both_sides_of_the_end_of_its_pools_own_tokens(
        #[case] own: u64,
    ) {
        let listing = routed_whole(own);

        let books = books(FakeNode::new(vec![listing.clone()])).await;

        let state = state_for(&books, &listing);
        let gas =
            |amount: u64| charged(state, SwapDirection::BaseToQuote, U256::from(amount)).unwrap();
        assert_eq!(gas(own - own / 100), BigUint::from(130_000u64));
        assert_eq!(gas(own + own / 100), BigUint::from(390_000u64));
    }

    /// Where the pool does not say it, the bid is still sampled at each eighth of its depth: of 1
    /// WETH, of which the pool pays 0.95 itself, 0.875 WETH.
    #[tokio::test]
    async fn a_credit_listing_is_quoted_its_pools_own_tokens_to_the_last_eighth_of_its_depth() {
        let mut listing = routed_whole(950_000_000_000_000_000);
        listing.pool_answers = vec![(PoolView::LaneState(listing.side_pair(true)), None)];

        let books = books(FakeNode::new(vec![listing.clone()])).await;

        let state = state_for(&books, &listing);
        let (most, _) = state
            .get_limits(weth().address, usdc().address)
            .unwrap();
        // 100 parts per million under the largest size sampled that the pool pays itself.
        assert_eq!(most, BigUint::from(874_912_500_000_000_000u64));
        assert_eq!(
            charged(state, SwapDirection::BaseToQuote, U256::from(875_000_000_000_000_000u64))
                .unwrap(),
            BigUint::from(130_000u64)
        );
    }

    /// A size the front's plan routes at the read and fills from custody later in the life (the
    /// pool's custody grew past it, from 0.1 to 0.3 WETH) bounds neither its gas nor its output
    /// over the life: it is not quoted. Those custody fills throughout are, and those the route
    /// does.
    #[tokio::test]
    async fn a_size_whose_path_changes_within_the_life_is_not_quoted_on_base() {
        let later = U256::from(300_000_000_000_000_000u64);
        let listing = FakeListing {
            credit_mode: 2,
            bid: FakeSide::credit_weth_bid(),
            bid_prefix_from: Some((NODE_TIMESTAMP * 1000 + 3_000, later)),
            ..FakeListing::weth_usdc(1)
        };

        let books = books(FakeNode::new(vec![listing.clone()])).await;

        assert!(routes(&books, &listing));
        let state = state_for(&books, &listing);
        for amount in [150_000_000_000_000_000u64, 299_000_000_000_000_000] {
            assert!(charged(state, SwapDirection::BaseToQuote, U256::from(amount)).is_err());
        }
    }

    /// A credit listing whose route is not quoted, here for its pool's Moolah lender, is served the
    /// sizes the front's plan pays from its pool's balance at every moment of the life sampled,
    /// each charged the custody's gas, and no other: its bid ends below the first size that routes
    /// at any of them.
    #[rstest]
    #[case::the_balance_pays_the_same_throughout(None, 100_000_000_000_000_000)]
    #[case::the_balance_pays_less_later(Some(50_000_000_000_000_000), 50_000_000_000_000_000)]
    #[case::the_balance_pays_more_later(Some(300_000_000_000_000_000), 100_000_000_000_000_000)]
    #[tokio::test]
    async fn a_credit_listing_whose_route_is_not_quoted_is_served_its_custody_alone_on_base(
        #[case] pays_later: Option<u64>,
        #[case] most: u64,
    ) {
        let listing = FakeListing {
            credit_mode: 2,
            bid: FakeSide::credit_weth_bid(),
            bid_prefix_from: pays_later
                .map(|most| (NODE_TIMESTAMP * 1000 + 3_000, U256::from(most))),
            lenders: vec![FakeLender::of(3)],
            ..FakeListing::weth_usdc(1)
        };

        let books = books(FakeNode::new(vec![listing.clone()])).await;

        assert!(!routes(&books, &listing));
        let above = U256::from(most) + U256::from(1u8);
        assert!(charged(state_for(&books, &listing), SwapDirection::BaseToQuote, above).is_err());
    }

    /// A credit listing on Base keeps the sizes its route fills beside a listing of no credit mode
    /// on its pool, though its door reports its pool's custody alone as fillable.
    #[tokio::test]
    async fn a_credit_listing_keeps_its_route_beside_a_plain_listing_of_its_pool_on_base() {
        let listing = credit_on(1, vec![FakeLender::of(0)]);
        let other = FakeListing { pool: listing.pool, ..FakeListing::weth_usdc(2) };

        let books = books(FakeNode::new(vec![listing.clone(), other])).await;

        assert_eq!(ids_of(&books), ids([1, 2]));
        assert!(routes(&books, &listing));
    }

    /// A book names the one figure its swaps are charged, and what to add to a gas limit. A credit
    /// listing's names no figure, for its swaps are charged by their path.
    #[rstest]
    #[case::of_no_credit_mode(0, Some(91_000), 550_000)]
    #[case::of_a_credit_mode(2, None, 2_500_000)]
    #[tokio::test]
    async fn a_base_book_names_its_gas(
        #[case] credit_mode: u8,
        #[case] expected: Option<u64>,
        #[case] limit: u64,
    ) {
        let listing = FakeListing { credit_mode, ..FakeListing::weth_usdc(1) };

        let books = books(FakeNode::new(vec![listing])).await;

        assert_names_gas(&books[&id(1).to_string()], expected, limit);
    }

    /// A pool's safety hooks are charged to each of its swaps, more by the direct lane than through
    /// the pool's swap, and the limit counts what they and a tokenized stock's checks need. Hooks
    /// the pool does not show are charged nothing and counted as four, the most a pool runs. A hook
    /// can read every token of the pool, which counts as 64, the most, where it doesn't say.
    #[rstest]
    #[case::one_hook(Some(1), Some(2), 0, false, [280_000, 450_000], 2_900_000)]
    #[case::three_hooks(Some(3), Some(2), 0, false, [320_000, 490_000], 3_120_000)]
    #[case::three_hooks_at_venus(Some(3), Some(2), 2, false, [320_000, 1_350_000], 7_570_000)]
    #[case::hooks_not_shown(None, Some(2), 0, false, [130_000, 390_000], 3_230_000)]
    #[case::ten_tokens(Some(1), Some(10), 0, false, [280_000, 450_000], 3_180_000)]
    #[case::tokens_not_shown(Some(1), None, 0, false, [280_000, 450_000], 5_070_000)]
    #[case::ten_tokens_and_no_hook(Some(0), Some(10), 0, false, [130_000, 390_000], 2_500_000)]
    #[case::a_stock(Some(0), Some(2), 0, true, [130_000, 390_000], 2_500_000 + 500_000)]
    #[case::a_stock_and_a_hook(Some(1), Some(2), 0, true, [280_000, 450_000], 2_900_000 + 500_000)]
    #[tokio::test]
    async fn a_pools_hooks_are_charged_and_its_checks_counted_in_the_limit(
        #[case] hooks: Option<usize>,
        #[case] tokens: Option<u64>,
        #[case] lender: u8,
        #[case] asset_module: bool,
        #[case] charges: [u64; 2],
        #[case] limit: u64,
    ) {
        let mut listing = FakeListing {
            safety_hooks: hooks.unwrap_or_default(),
            tokens: tokens.unwrap_or_default(),
            asset_module,
            ..credit_on(1, vec![FakeLender::of(lender)])
        };
        for (shown, view) in
            [(hooks.is_some(), PoolView::SafetyHooks), (tokens.is_some(), PoolView::TokenCount)]
        {
            if !shown {
                listing.pool_answers.push((view, None));
            }
        }

        let books = books(FakeNode::new(vec![listing.clone()])).await;

        assert_names_gas(book_of(&books, &listing), None, limit);
        let state = state_for(&books, &listing);
        let bid = state
            .side(SwapDirection::BaseToQuote)
            .points();
        let ends = [bid[0].0, bid.last().unwrap().0];
        assert_eq!(
            ends.map(|amount| charged(state, SwapDirection::BaseToQuote, amount).unwrap()),
            charges.map(BigUint::from)
        );
    }

    /// A pool's checks run in a swap by its direct lane too: a listing without a credit mode names
    /// them in its limit, what a hook reads of its tokens and lenders too, and not twice through
    /// the fallback router, whose quote of it runs none.
    #[rstest]
    #[case::one_lender(vec![FakeLender::of(0)], 550_000 + 330_000 + 70_000 + 500_000)]
    #[case::three_at_venus(vec![FakeLender::of(2); 3], 550_000 + 330_000 + 3 * 1_370_000 + 500_000)]
    #[tokio::test]
    async fn a_pools_checks_are_counted_in_the_limit_without_a_credit_mode(
        #[case] lenders: Vec<FakeLender>,
        #[case] limit: u64,
        #[values(false, true)] through_fallback: bool,
    ) {
        let listing = FakeListing {
            safety_hooks: 1,
            asset_module: true,
            credit_mode: 0,
            lenders,
            ..FakeListing::weth_usdc(1)
        };
        let server = FakeNode::new(vec![listing.clone()])
            .spawn()
            .await;
        let mut builder = feed_builder(book_config(), server.url());
        if through_fallback {
            builder = builder.with_fallback_router();
        }

        let books = known_source(builder)
            .fetch()
            .await
            .unwrap()
            .books;

        assert_names_gas(books.values().next().unwrap(), Some(91_000), limit);
    }

    /// A listing whose `doorView` answer does not hold what this build reads there is left out: the
    /// front's build changed the view, and its other listings are served.
    #[tokio::test]
    async fn a_listing_whose_view_moved_is_left_out() {
        let moved = FakeListing { quote_index: Some(0), ..FakeListing::weth_usdc(1) };

        let books = books(FakeNode::new(vec![moved, FakeListing::weth_usdc(2)])).await;

        assert_eq!(ids_of(&books), ids([2]));
    }

    /// Holds `book` to the gas it names: `expected`, the charge of every swap of it where one
    /// figure says it, and `limit`, the addition to a gas limit every book carries.
    fn assert_names_gas(book: &Book, expected: Option<u64>, limit: u64) {
        let number = |number: u64| Bytes::from(U256::from(number).to_be_bytes_trimmed_vec());
        let attributes = &book.component.static_attributes;
        assert_eq!(attributes.get(EXPECTED_GAS_ATTRIBUTE), expected.map(number).as_ref());
        assert_eq!(attributes.get(GAS_LIMIT_ADDITION_ATTRIBUTE), Some(&number(limit)));
    }

    /// A credit listing's bid on Base whose door reports nothing fillable, its pool holding none
    /// of the quote token and its route filling less than the maker's depth, is still served as
    /// far as its route reaches: its door is asked across the token's scale at the read's block,
    /// and the bid's sizes run from what its route reaches. Every sample is the door's own
    /// answer, charged the route's gas.
    #[tokio::test]
    async fn a_credit_bid_reporting_nothing_fillable_is_served_as_far_as_its_route_reaches_on_base()
    {
        let most = U256::from(600_000_000_000_000_000u64);
        let mut listing = FakeListing::weth_usdc(1);
        listing.credit_mode = 2;
        listing.bid = FakeSide {
            credit_route: Some((U256::ZERO, U256::from(2_700_000_000u64))),
            custody_most: Some(U256::ZERO),
            max_in: most,
            ..FakeSide::weth_bid()
        };
        let books = books(FakeNode::new(vec![listing.clone()])).await;

        let state = state_for(&books, &listing);
        let bid = state
            .side(SwapDirection::BaseToQuote)
            .points()
            .to_vec();
        let reach = U256::from(10u8).pow(U256::from(30u8)) >> 42usize;
        assert!(
            bid.iter()
                .any(|&(amount, _)| amount == reach),
            "{bid:?}"
        );
        for &(amount, output) in &bid {
            assert_eq!(Some(output), listing.bid.quote(amount), "the door's own answer");
            assert_eq!(
                charged(state, SwapDirection::BaseToQuote, amount).unwrap(),
                BigUint::from(390_000u64)
            );
        }
    }

    /// A route is served as far as it fills where its maker's depth goes past the largest size of
    /// the token's scale, 953,674 whole tokens, and to the unit where it fills that whole depth.
    #[rstest]
    #[case::three_quarters_of_the_depth(3, 7)]
    #[case::the_whole_depth(4, 10)]
    #[tokio::test]
    async fn a_route_is_served_past_the_token_s_scale(#[case] quarters: u8, #[case] tenths: u8) {
        let mut listing = FakeListing::walked(1, 0);
        // The bid's depth counted in units a million times larger.
        listing.quoted.pair_word += U256::from(6u8) << 120usize;
        let depth = *listing
            .quoted
            .walk(true)
            .level_ends()
            .last()
            .unwrap();
        assert!(depth > U256::from(4_000_000u64) * U256::from(10u8).pow(U256::from(18u8)));
        listing.credit_mode = 2;
        listing.bid = FakeSide {
            credit_route: Some((U256::ZERO, U256::from(2_400_000_000u64))),
            custody_most: Some(U256::ZERO),
            max_in: depth * U256::from(quarters) / U256::from(4u8),
            ..FakeSide::weth_bid()
        };

        let books = books(FakeNode::new(vec![listing.clone()])).await;

        let state = state_for(&books, &listing);
        let (top, output) = state
            .side(SwapDirection::BaseToQuote)
            .last()
            .unwrap();
        assert!(top >= depth * U256::from(tenths) / U256::from(10u8), "{top} of {depth}");
        assert_eq!(Some(output), listing.bid.quote(top), "the door's own answer");
    }

    /// How long a print's sides live is asked at sizes the door fills: a credit listing's largest
    /// sample is one its route refused, and its smallest can be too little for the pool to fill.
    #[tokio::test]
    async fn a_borrowing_side_that_reads_a_print_is_asked_at_a_size_its_route_fills() {
        let mut node = FakeNode::new(Vec::new());
        node.clock = FakeClock::counted(0);
        let own = U256::from(100_000_000_000_000_000u64);
        let mut listing = print_listing_on(&mut node, FENCE_PRINT, 60_000, None);
        listing.credit_mode = 2;
        listing.bid = FakeSide {
            credit_route: Some((own, U256::from(2_700_000_000u64))),
            custody_most: Some(own),
            max_in: U256::from(310_000_000_000_000_000u64),
            refused: Some((U256::ZERO, own / U256::from(50u8))),
            ..FakeSide::weth_bid()
        };
        node.listings = vec![listing.clone()];

        let books = books(node).await;

        let state = state_for(&books, &listing);
        let (top, _) = state
            .side(SwapDirection::BaseToQuote)
            .last()
            .unwrap();
        assert!(top > own, "{top}");
    }

    /// A side whose maker shows more than its pool can fill through its lender is quoted, after a
    /// few polls, to within 1/100 of the most its door fills, though the door names no such size,
    /// and again once that has moved.
    #[rstest]
    #[tokio::test]
    async fn the_end_of_a_side_that_borrows_is_found(
        #[values(0, 30_000_000_000_000_000)] own: u64,
    ) {
        let own = U256::from(own);
        let listing = |most: U256| {
            let mut listing = FakeListing::weth_usdc(1);
            listing.credit_mode = 2;
            listing.bid = FakeSide {
                credit_route: Some((own, U256::from(2_700_000_000u64))),
                custody_most: Some(own),
                max_in: most,
                ..FakeSide::weth_bid()
            };
            listing
        };
        // Each a little under a size of the first asks, or of the steps past the last one filled.
        let mosts = [310, 880, 230, 560]
            .map(|milli| U256::from(milli) * U256::from(1_000_000_000_000_000u64));
        let first = listing(mosts[0]);
        let node = FakeNode::new(vec![first.clone()]);
        let now = node.timestamp * 1000;
        let node = Arc::new(Mutex::new(node));
        let server = FakeNode::spawn_shared(Arc::clone(&node)).await;
        let source = source(&server.url(), book_config(), now);

        for most in mosts {
            node.lock().unwrap().listings = vec![listing(most)];
            for poll in 0..16 {
                let books = source.fetch().await.unwrap().books;
                let (top, _) = state_for(&books, &first)
                    .side(SwapDirection::BaseToQuote)
                    .last()
                    .unwrap();
                assert!(top <= most, "poll {poll}: {top} of {most}");
                if poll >= 8 {
                    let least = most - most / U256::from(100u8);
                    assert!(top >= least, "poll {poll}: {top} of {most}");
                }
            }
        }
    }

    /// A credit listing on Base reading a print that lapses within the book's life is asked its
    /// print's life by its smallest and its largest size's door quotes, never by the front's plan
    /// of either, which answers zero where the door refuses: the side is cut where the print
    /// lapses, as a listing with no credit mode is. Here the print lapses 3.1 s after the read.
    #[tokio::test]
    async fn a_credit_listing_reading_a_lapsing_print_is_cut_with_it_on_base() {
        let mut node = FakeNode::new(Vec::new());
        node.clock = FakeClock::counted(0);
        let mut listing = print_listing_on(&mut node, FENCE_PRINT, 3_100, None);
        listing.credit_mode = 2;
        listing.bid = FakeSide::credit_weth_bid();
        node.listings = vec![listing.clone()];
        let now = node.timestamp * 1000;

        let books = books(node).await;

        let state = state_for(&books, &listing);
        for direction in [SwapDirection::BaseToQuote, SwapDirection::QuoteToBase] {
            assert_eq!(
                state
                    .side_until(direction)
                    .map(|until| until.unix_ms),
                Some(now + 3_001 - LANDING_MS),
                "{direction:?}"
            );
        }
    }

    /// On depth whose rungs walk further off the price, the book quotes each sample exactly and
    /// never more than the door between them.
    #[tokio::test]
    async fn a_stepped_side_is_quoted_at_or_under_the_door() {
        let mut listing = FakeListing::weth_usdc(1);
        listing.bid = FakeSide::stepped_weth_bid();
        let door = listing.bid.clone();

        let books = books(FakeNode::new(vec![listing])).await;
        let state = &books[&id(1).to_string()].state;

        let (smallest, _) = state
            .as_any()
            .downcast_ref::<EfficientPropState>()
            .unwrap()
            .side(crate::book::sim::SwapDirection::BaseToQuote)
            .first()
            .unwrap();
        let top = U256::from(10u64).pow(U256::from(18));
        let steps = 997u64;
        for step in 0..=steps {
            let amount = smallest + (top - smallest) * U256::from(step) / U256::from(steps);
            let book = state
                .get_amount_out(
                    BigUint::from_bytes_be(&amount.to_be_bytes::<32>()),
                    &weth(),
                    &usdc(),
                )
                .unwrap()
                .amount;
            let fill = door.quote(amount).unwrap();
            assert!(
                book <= BigUint::from_bytes_be(&fill.to_be_bytes::<32>()),
                "at {amount} the book quotes {book} over the door's {fill}"
            );
        }
    }

    /// Every Base listing has a taker tip cap, which its book carries for a solver to send under.
    #[tokio::test]
    async fn a_book_carries_its_listings_tip_cap() {
        let mut uncapped = FakeListing::weth_usdc(2);
        uncapped.tip_cap = 0;

        let books = books(FakeNode::new(vec![FakeListing::weth_usdc(1), uncapped])).await;

        let attributes = |listing| {
            &books[&id(listing).to_string()]
                .component
                .static_attributes
        };
        assert_eq!(
            attributes(1)[TIP_CAP_WEI_ATTRIBUTE],
            // 10^8, big-endian, with no leading zeros.
            Bytes::from(vec![0x05, 0xf5, 0xe1, 0x00])
        );
        assert!(!attributes(2).contains_key(TIP_CAP_WEI_ATTRIBUTE));
    }

    /// A listing whose tip cap is under the configured floor is not served; one at the floor, or
    /// with no cap, is.
    #[rstest]
    #[case::under_the_floor(1 | (8 << 12), false)]
    #[case::at_the_floor(2 | (8 << 12), true)]
    #[case::no_cap(0, true)]
    #[tokio::test]
    async fn a_listing_capping_the_tip_under_the_floor_is_left_out(
        #[case] tip_cap: u16,
        #[case] served: bool,
    ) {
        let mut listing = FakeListing::weth_usdc(1);
        listing.tip_cap = tip_cap;
        let node = FakeNode::new(vec![listing]);
        let now = node.timestamp * 1000;
        let server = node.spawn().await;
        let mut source = feed_builder(book_config(), server.url())
            .min_tip_cap_wei(U256::from(200_000_000u64))
            .build()
            .unwrap()
            .source;
        source.clock = Arc::new(move || now);
        known(&source);

        let books = source.fetch().await.unwrap().books;

        assert_eq!(books.len(), usize::from(served));
    }

    /// Two listings may trade one pair; each door is its own book.
    #[tokio::test]
    async fn two_doors_on_one_pair_are_two_books() {
        let books =
            books(FakeNode::new(vec![FakeListing::weth_usdc(1), FakeListing::weth_usdc(2)])).await;

        let mut ids: Vec<_> = books.keys().cloned().collect();
        ids.sort();
        let mut expected = vec![id(1).to_string(), id(2).to_string()];
        expected.sort();
        assert_eq!(ids, expected);
    }

    /// Doors are asked together, up to 48 calls in one `eth_call`, for which a node grants 50M gas.
    /// A listing whose quotes cost so much that such a call runs out is asked on its own, in halves
    /// where that runs out too, and is served or left out by itself: a default listing beside it is
    /// served.
    #[rstest]
    // 22 quotes each: 66M gas together, 33M a listing.
    #[case::two_that_fit_only_apart(1_500_000, 1_500_000, &[1, 2])]
    // 66M gas for the second listing's quotes alone, 33M for half of them.
    #[case::one_that_fits_only_in_halves(110_000, 3_000_000, &[1, 2])]
    // 55M gas for half of them.
    #[case::one_past_the_grant_with_half_its_quotes(110_000, 5_000_000, &[1])]
    #[case::one_past_the_grant_with_each(110_000, 60_000_000, &[1])]
    #[tokio::test]
    async fn a_listing_dear_to_quote_leaves_the_others_served(
        #[case] first: u64,
        #[case] second: u64,
        #[case] served: &[u32],
    ) {
        let listing = |of, quote_gas| FakeListing { quote_gas, ..FakeListing::weth_usdc(of) };

        let books = books(FakeNode::new(vec![listing(1, first), listing(2, second)])).await;

        let mut ids: Vec<_> = books.keys().cloned().collect();
        ids.sort();
        let mut expected: Vec<_> = served
            .iter()
            .map(|&of| id(of).to_string())
            .collect();
        expected.sort();
        assert_eq!(ids, expected);
    }

    /// How far a credit listing's route reaches is asked of the listings that may route alone, so
    /// where one is dear no other answers in that read. Its asks are read as refused, and a default
    /// listing is served still. Here its door's two opening asks cost the node 40M gas together,
    /// and three quotes of it more than the node grants.
    #[tokio::test]
    async fn a_route_dear_to_ask_how_far_it_reaches_leaves_the_others_served() {
        let listing = FakeListing::weth_usdc(1);
        let dear = FakeListing {
            credit_mode: 2,
            bid: FakeSide::credit_weth_bid(),
            quote_gas: 20_000_000,
            ..FakeListing::weth_usdc(2)
        };
        let node = FakeNode::new(vec![listing.clone(), dear]);

        let books = books(node).await;

        assert_eq!(books.len(), 1);
        state_for(&books, &listing);
    }

    /// The blocks a lapsing print lives through are asked of the listings whose print lapses alone,
    /// so where one is dear no other answers in that read. Its asks are made again in halves, and
    /// where those too are out of the node's gas they are read as refused: its sides live to the
    /// read alone, which no book serves, and the default listings are served still. Here the print
    /// lapses 3.1 s after the read.
    #[rstest]
    // 110M gas for its 22 quotes, 60M for twelve of them, and 20M for the four that show the print
    // lapsing.
    #[case::out_of_gas_in_halves_too(5_000_000, 2)]
    // 50.6M gas for its 22 quotes asked in one call.
    #[case::answered_in_halves(2_300_000, 3)]
    #[tokio::test]
    async fn a_lapsing_print_dear_to_ask_leaves_the_others_served(
        #[case] quote_gas: u64,
        #[case] served: usize,
    ) {
        let mut node = FakeNode::new(Vec::new());
        node.clock = FakeClock::counted(0);
        let read_ms = node
            .clock
            .ms(node.block, node.timestamp);
        let listings = [FakeListing::weth_usdc(1), FakeListing::weth_usdc(2)];
        let dear = FakeListing {
            fence: FENCE_PRINT,
            print_ends_ms: Some(read_ms + 3_100),
            quote_gas,
            ..FakeListing::weth_usdc(3)
        };
        node.listings = listings
            .iter()
            .cloned()
            .chain([dear])
            .collect();

        let books = books(node).await;

        assert_eq!(books.len(), served);
        for listing in &listings {
            state_for(&books, listing);
        }
    }

    /// The opening read asks every listing the front could serve, so one the node runs out of gas
    /// on whole says the node grants too little, not that every listing is dear: the poll fails,
    /// and publishes no empty book.
    #[tokio::test]
    async fn an_opening_read_wholly_out_of_gas_fails_the_poll() {
        let dear = FakeListing { quote_gas: 60_000_000, ..FakeListing::weth_usdc(1) };

        let polled = fetch(FakeNode::new(vec![dear]), book_config()).await;

        assert!(matches!(polled, Err(FeedError::Connection(_))));
    }

    /// The first read asks the front its view of every listing known, 48 calls to an `eth_call`,
    /// and one that runs out of the node's gas says nothing of any listing. The poll fails for the
    /// node: it neither publishes the books of the other calls' listings alone nor ends the feed.
    #[tokio::test]
    async fn a_node_out_of_gas_on_the_fronts_views_fails_the_poll() {
        let mut dear = FakeListing::weth_usdc(64);
        dear.view_gas = 60_000_000;
        let node = FakeNode::new(vec![FakeListing::weth_usdc(1), dear]);
        let now = node.timestamp * 1000;
        let server = node.spawn().await;
        let source = source(&server.url(), book_config(), now);
        source
            .reader
            .finder
            .known(CELL_CODEHASH, 8, 64);

        let error = source.fetch().await.unwrap_err();

        assert!(matches!(error, FeedError::Connection(_)), "{error}");
    }

    /// A node takes no more than so many requests in one JSON-RPC batch. The records of nine
    /// listings alone are 54 storage words, past the 50 requests the tycho indexer sends in one by
    /// default, and every listing is served all the same.
    #[tokio::test]
    async fn a_node_taking_fifty_requests_a_batch_serves_every_listing() {
        let mut node = FakeNode::new(
            (1..=9)
                .map(FakeListing::weth_usdc)
                .collect(),
        );
        node.batch_limit = Some(50);

        assert_eq!(books(node).await.len(), 9);
    }

    /// A side the listing does not fill is no direction of the book; a listing filling neither
    /// is no book.
    #[tokio::test]
    async fn sides_that_fill_nothing_are_left_out() {
        let mut one_sided = FakeListing::weth_usdc(1);
        one_sided.ask = FakeSide::closed();
        let mut closed = FakeListing::weth_usdc(2);
        closed.bid = FakeSide::closed();
        closed.ask = FakeSide::closed();

        let books = books(FakeNode::new(vec![one_sided, closed])).await;

        assert_eq!(books.len(), 1);
        assert_eq!(
            books[&id(1).to_string()]
                .state
                .as_any()
                .downcast_ref::<EfficientPropState>()
                .unwrap()
                .directions(),
            vec![(weth().address, usdc().address)]
        );
        assert!(books[&id(1).to_string()]
            .component
            .static_attributes
            .contains_key(SWAP_DIRECTIONS_ATTRIBUTE));
    }

    /// A side that fills at one size alone has nothing a margin under it to hand a solver: it is
    /// no direction of the book, and its limit, its spot price and what it adds to the book's
    /// worth agree.
    #[tokio::test]
    async fn a_side_that_fills_at_one_size_alone_is_left_out() {
        let mut listing = FakeListing::weth_usdc(1);
        listing.bid.min_in = listing.bid.max_in;

        let books = books(FakeNode::new(vec![listing])).await;

        let state = state_of(&books, 1);
        assert_eq!(state.directions(), vec![(usdc().address, weth().address)]);
        assert_eq!(
            state
                .get_limits(weth().address, usdc().address)
                .unwrap(),
            (BigUint::ZERO, BigUint::ZERO)
        );
        assert!(state
            .spot_price(&usdc(), &weth())
            .is_err());
        assert_eq!(state.notional_in_quote(), BigUint::from(3_010_000_000u64));
    }

    /// The doors of retired listings, doors the factory has not opened, and contracts at a door's
    /// address that name another front or listing, name a base that is neither of the listing's
    /// tokens, or answer what does not decode, are not served; the rest are.
    #[rstest]
    #[case::retired(|listing: &mut FakeListing| listing.retired = true)]
    #[case::not_opened(|listing: &mut FakeListing| listing.opened = false)]
    #[case::naming_another_front(|listing: &mut FakeListing| listing.door_front = FACTORY)]
    #[case::naming_another_listing(|listing: &mut FakeListing| listing.door_listing = 9)]
    #[case::naming_a_base_of_another_pair(|listing: &mut FakeListing| {
        listing.door_base = Some(cbbtc_address().into_word().to_vec());
    })]
    #[case::answering_what_does_not_decode(|listing: &mut FakeListing| {
        listing.door_base = Some(vec![1]);
    })]
    #[tokio::test]
    async fn only_the_doors_of_the_front_and_listing_are_served(
        #[case] change: fn(&mut FakeListing),
    ) {
        // Of one pool, whose doors are read together: a door left out costs the other nothing.
        let mut other = FakeListing { pool: own_pool(1), ..FakeListing::weth_usdc(2) };
        change(&mut other);

        let books = books(FakeNode::new(vec![FakeListing::weth_usdc(1), other])).await;

        assert_eq!(books.keys().collect::<Vec<_>>(), [&id(1).to_string()]);
    }

    /// The compliance hook of a pool in the tests.
    const HOOK: Address = Address::repeat_byte(0x4b);

    /// The bits of a compliance hook's mask that have a swap ask it: of its caller, and of its
    /// recipient. Every other of the mask's six bits names an action that is no swap.
    const SWAP_CALLER: u8 = 1 << 1;
    const SWAP_RECIPIENT: u8 = 1 << 2;

    /// The types of a compliance hook: a list of depositors, which no swap asks, and the full
    /// hook, which a swap asks where its mask says.
    const DEPOSITORS: u8 = 0;
    const FULL: u8 = 1;

    /// A pool's answer of `words`, 32 bytes each.
    fn answer(words: &[U256]) -> Vec<u8> {
        words
            .iter()
            .flat_map(|word| word.to_be_bytes::<32>())
            .collect()
    }

    /// `value` as one word of an answer.
    fn word(value: u64) -> U256 {
        U256::from(value)
    }

    /// The component ids of the books one poll of `source` publishes.
    async fn quoted_by(source: &EfficientPropBookSource) -> BTreeSet<String> {
        let snapshot = source.fetch().await.unwrap();
        snapshot.books.keys().cloned().collect()
    }

    /// A fill asks its pool's compliance hook what the door's quote does not, where the hook is of
    /// the full type and its mask screens a swap's caller or its recipient. So a listing whose pool
    /// has such a hook is not quoted, and another listing of the front is.
    #[rstest]
    #[case::the_caller(SWAP_CALLER)]
    #[case::the_recipient(SWAP_RECIPIENT)]
    #[case::every_action(0x3f)]
    #[tokio::test]
    async fn a_listing_whose_pools_hook_screens_a_swap_is_not_quoted(#[case] mask: u8) {
        let screened = FakeListing { compliance: (HOOK, mask, FULL), ..FakeListing::weth_usdc(2) };

        let books = books(FakeNode::new(vec![FakeListing::weth_usdc(1), screened])).await;

        assert_eq!(ids_of(&books), ids([1]));
    }

    /// A pool with no compliance hook a swap asks is quoted: one with no hook, one whose full hook
    /// screens actions that are no swap, one whose hook is a list of depositors whatever its mask
    /// says, and one whose mask names a swap with no hook set.
    #[rstest]
    #[case::no_hook(|_: &mut FakeListing| {})]
    #[case::a_hook_screening_no_swap(|listing: &mut FakeListing| {
        listing.compliance = (HOOK, 0x3f & !(SWAP_CALLER | SWAP_RECIPIENT), FULL);
    })]
    #[case::a_list_of_depositors(|listing: &mut FakeListing| {
        listing.compliance = (HOOK, 0x3f, DEPOSITORS);
    })]
    #[case::a_mask_and_no_hook(|listing: &mut FakeListing| {
        listing.compliance = (Address::ZERO, 0x3f, FULL);
    })]
    #[tokio::test]
    async fn a_listing_whose_pool_has_no_hook_a_swap_asks_is_quoted(
        #[case] hook: fn(&mut FakeListing),
    ) {
        let mut listing = FakeListing::weth_usdc(1);
        hook(&mut listing);

        let books = books(FakeNode::new(vec![listing])).await;

        assert_eq!(books.keys().collect::<Vec<_>>(), [&id(1).to_string()]);
    }

    /// A pool of any code version but 5 is not quoted, an older one or a later: what a fill of it
    /// asks, and of which contract, is not known here. Another listing of the front is quoted.
    #[rstest]
    #[tokio::test]
    async fn a_listing_whose_pool_is_of_another_version_is_not_quoted(
        #[values(0, 1, 2, 3, 4, 6, u32::MAX)] version: u32,
    ) {
        let other = FakeListing { pool_code_version: Some(version), ..FakeListing::weth_usdc(2) };

        let books = books(FakeNode::new(vec![FakeListing::weth_usdc(1), other])).await;

        assert_eq!(ids_of(&books), ids([1]));
    }

    /// A pool is quoted only where its code version and its compliance hook answered whole and
    /// clean: a call that failed, an answer shorter or longer than the view's own, or one whose
    /// words are not the view's (an address, a mask or a type out of range) is no answer, and the
    /// listing is not quoted at that poll. It costs no other listing its quote, and never fails the
    /// poll.
    #[rstest]
    #[case::the_version_failing(PoolView::CodeVersion, None)]
    #[case::the_version_empty(PoolView::CodeVersion, Some(Vec::new()))]
    #[case::the_version_short(PoolView::CodeVersion, Some(vec![0; 31]))]
    #[case::the_version_over_long(PoolView::CodeVersion, Some(answer(&[word(5), word(0)])))]
    #[case::the_version_past_32_bits(PoolView::CodeVersion, Some(answer(&[word((1 << 32) | 5)])))]
    #[case::the_compliance_hook_failing(PoolView::ComplianceConfig, None)]
    #[case::the_compliance_hook_empty(PoolView::ComplianceConfig, Some(Vec::new()))]
    #[case::the_compliance_hook_short(PoolView::ComplianceConfig, Some(answer(&[word(0), word(0)])))]
    #[case::the_compliance_hook_over_long(PoolView::ComplianceConfig, Some(answer(&[word(0); 4])))]
    #[case::a_compliance_hook_that_is_no_address(
        PoolView::ComplianceConfig,
        Some(answer(&[word(1) << 160, word(0), word(0)]))
    )]
    #[case::a_mask_of_an_unknown_action(
        PoolView::ComplianceConfig,
        Some(answer(&[word(0), word(0x40), word(0)]))
    )]
    #[case::a_hook_type_unknown(PoolView::ComplianceConfig, Some(answer(&[word(0), word(0), word(2)])))]
    #[tokio::test]
    async fn a_listing_whose_pool_does_not_answer_whole_is_not_quoted(
        #[case] view: PoolView,
        #[case] answered: Option<Vec<u8>>,
    ) {
        let mut odd = FakeListing::weth_usdc(2);
        odd.pool_answers = vec![(view, answered)];

        let books = books(FakeNode::new(vec![FakeListing::weth_usdc(1), odd])).await;

        assert_eq!(books.keys().collect::<Vec<_>>(), [&id(1).to_string()]);
    }

    /// A pool's compliance hook is read at every poll, at the block its door's quotes are: a
    /// listing quoted at one poll is not at the next, once its pool has a hook that screens a swap,
    /// and is again once the hook is gone. The other listing is quoted at each.
    #[tokio::test]
    async fn a_hook_set_between_two_polls_ends_the_listings_quote() {
        let node = FakeNode::new(vec![FakeListing::weth_usdc(1), FakeListing::weth_usdc(2)]);
        let node = Arc::new(Mutex::new(node));
        let server = FakeNode::spawn_shared(Arc::clone(&node)).await;
        let source = known_source(feed_builder(book_config(), server.url()));

        assert_eq!(quoted_by(&source).await, ids([1, 2]));

        node.lock().unwrap().listings[1].compliance = (HOOK, SWAP_RECIPIENT, FULL);
        assert_eq!(quoted_by(&source).await, ids([1]));

        node.lock().unwrap().listings[1].compliance = (Address::ZERO, 0, 0);
        assert_eq!(quoted_by(&source).await, ids([1, 2]));
    }

    /// A pool of a later version is dark until the caller has its version read as 5 is. It is then
    /// quoted and charged as one of version 5, and a pool of a version not named stays dark.
    #[tokio::test]
    async fn a_pool_of_a_later_version_is_quoted_once_it_is_read_as_5() {
        let listings = [(1, 5), (2, 6), (3, 7)].map(|(id, version)| FakeListing {
            pool_code_version: Some(version),
            ..FakeListing::weth_usdc(id)
        });
        let server = FakeNode::new(listings.to_vec())
            .spawn()
            .await;
        let builder = || feed_builder(book_config(), server.url());

        assert_eq!(quoted_by(&known_source(builder())).await, ids([1]));

        let source = known_source(builder().pool_versions_read_as_5([6]));
        let books = source.fetch().await.unwrap().books;

        assert_eq!(ids_of(&books), ids([1, 2]));
        assert_eq!(least_charges(state_of(&books, 2)), [91_000u64; 2].map(BigUint::from));
    }

    /// A pool of a version read as 5 is refused by version 5's rule: where its compliance hook does
    /// not answer, or screens swaps.
    #[rstest]
    #[case::the_compliance_hook_failing(|pool: &mut FakeListing| {
        pool.pool_answers = vec![(PoolView::ComplianceConfig, None)];
    })]
    #[case::a_hook_screening_swaps(|pool: &mut FakeListing| {
        pool.compliance = (HOOK, SWAP_CALLER, FULL);
    })]
    #[tokio::test]
    async fn a_pool_read_as_5_is_refused_as_version_5_is(#[case] change: fn(&mut FakeListing)) {
        let [taken, mut refused] = [1, 2]
            .map(|id| FakeListing { pool_code_version: Some(6), ..FakeListing::weth_usdc(id) });
        change(&mut refused);
        let server = FakeNode::new(vec![taken, refused])
            .spawn()
            .await;

        let source =
            known_source(feed_builder(book_config(), server.url()).pool_versions_read_as_5([6]));

        assert_eq!(quoted_by(&source).await, ids([1]));
    }

    /// The builder reads as 5 any versions but 0 to 3, 5 itself, and one named twice.
    #[rstest]
    #[case::version_0(vec![0])]
    #[case::version_1(vec![1])]
    #[case::version_2(vec![2])]
    #[case::version_3(vec![3])]
    #[case::version_5(vec![5])]
    #[case::named_twice(vec![6, 6])]
    fn the_builder_refuses_a_version_it_cannot_read_as_5(#[case] versions: Vec<u32>) {
        let builder = |versions: Vec<u32>| {
            feed_builder(book_config(), "http://node".to_string()).pool_versions_read_as_5(versions)
        };

        assert!(builder(vec![4, 6]).build().is_ok());
        assert_refused(builder(versions), "read as 5");
    }

    /// A credit listing on Base of credit mode 2, on a pool of `lenders`. Its bid fills up to 0.1
    /// WETH inside its pool's custody, all its door reports, and a larger input whole through the
    /// credit route, at 2,980: every size asked past custody pays more than the largest inside it.
    fn credit_on(id: u32, lenders: Vec<FakeLender>) -> FakeListing {
        let custody_most = U256::from(100_000_000_000_000_000u64);
        FakeListing {
            credit_mode: 2,
            bid: FakeSide {
                credit_route: Some((custody_most, U256::from(2_980_000_000u64))),
                custody_most: Some(custody_most),
                ..FakeSide::weth_bid()
            },
            lenders,
            ..FakeListing::weth_usdc(id)
        }
    }

    /// A credit listing is quoted through its route where the lenders to its pair are known and
    /// none is Moolah's, whichever of the pair's tokens they lend, and what its pool's custody pays
    /// alone anywhere else: on a Moolah lender, with none, or with a count that is no pool's. One
    /// no longer live, fenced off or in bad debt is not one of them: no route draws on it. The pool
    /// is asked its three views, how many lenders it has, the router they sit at and each of them,
    /// two for what it holds of the pair and two for what its direct lane pays of that.
    #[rstest]
    #[case::one_lender(vec![FakeLender::of(0)], true)]
    #[case::one_lending_the_base(vec![FakeLender { tokens: (1, 0), ..FakeLender::of(0) }], true)]
    #[case::one_at_venus(vec![FakeLender::of(2)], true)]
    #[case::two_lenders(vec![FakeLender::of(0), FakeLender::of(2)], true)]
    #[case::one_beside_moolahs_of_another_pair(
        vec![FakeLender { tokens: (0, 2), ..FakeLender::of(3) }, FakeLender::of(0)],
        true
    )]
    #[case::one_beside_moolahs_no_longer_live(
        vec![FakeLender::of(0), FakeLender { flags: 0, ..FakeLender::of(3) }],
        true
    )]
    #[case::one_beside_moolahs_fenced_off(
        vec![FakeLender { flags: 0b11, ..FakeLender::of(3) }, FakeLender::of(0)],
        true
    )]
    #[case::one_beside_moolahs_in_bad_debt(
        vec![FakeLender::of(0), FakeLender { flags: 0b100_0001, ..FakeLender::of(3) }],
        true
    )]
    #[case::the_most_a_pool_has(vec![FakeLender::of(0); 64], true)]
    #[case::more_than_a_pool_has(vec![FakeLender::of(0); 65], false)]
    #[case::the_last_of_the_most_alone(
        [vec![FakeLender { tokens: (0, 2), ..FakeLender::of(3) }; 63], vec![FakeLender::of(0)]]
            .concat(),
        true
    )]
    #[case::no_lender(Vec::new(), false)]
    #[case::one_fenced_off_alone(vec![FakeLender { flags: 0b11, ..FakeLender::of(0) }], false)]
    #[case::one_of_another_pair_alone(
        vec![FakeLender { tokens: (0, 2), ..FakeLender::of(0) }],
        false
    )]
    #[case::moolahs(vec![FakeLender::of(3)], false)]
    #[case::moolahs_beside_another(vec![FakeLender::of(0), FakeLender::of(3)], false)]
    #[tokio::test]
    async fn a_credit_listing_is_quoted_through_lenders_known_and_none_of_them_moolahs(
        #[case] lenders: Vec<FakeLender>,
        #[case] routed: bool,
        #[values(1, 2)] credit_mode: u8,
    ) {
        let known = Some(lenders.len()).filter(|&count| count <= 64);
        let listing = FakeListing { credit_mode, ..credit_on(1, lenders) };
        let node = FakeNode::new(vec![listing.clone()]);
        let views = Arc::clone(&node.pool_views);

        let books = books(node).await;

        assert_eq!(routes(&books, &listing), routed);
        assert_eq!(views.load(Ordering::SeqCst), 4 + 2 + known.unwrap_or(0) + 2 + 2);
    }

    /// The flags of a lender that is live and lends.
    const LENDING: u8 = 0b101;

    /// A pool that may borrow from two lenders on one of its pairs picks one by the size, and may
    /// refuse a size between those the two fill. One that doesn't answer `swapSteps` names neither:
    /// its credit listing is quoted what the pool's custody pays alone. A second lender to the pair
    /// the other way round, or one that does not lend, leaves no such choice.
    #[rstest]
    #[case::on_one_pair(FakeLender { flags: LENDING, ..FakeLender::of(2) }, false)]
    #[case::on_the_pair_the_other_way_round(
        FakeLender { flags: LENDING, pair: 1, tokens: (1, 0), ..FakeLender::of(2) },
        true
    )]
    #[case::on_one_pair_and_not_lending(FakeLender::of(2), true)]
    #[tokio::test]
    async fn a_credit_listing_whose_pool_picks_between_two_lenders_is_quoted_custody_alone(
        #[case] second: FakeLender,
        #[case] routed: bool,
    ) {
        let first = FakeLender { flags: LENDING, ..FakeLender::of(0) };
        let listing = credit_on(1, vec![first, second]);

        let books = books(FakeNode::new(vec![listing.clone()])).await;

        assert_eq!(routes(&books, &listing), routed);
    }

    /// A route draws on the lenders to its listing's own pair, wherever that sits among its pool's
    /// tokens.
    #[rstest]
    #[case::of_its_pair((0, 2), true)]
    #[case::of_the_pools_first_pair((0, 1), false)]
    #[tokio::test]
    async fn a_route_draws_on_the_lenders_to_its_own_pair(
        #[case] tokens: (u8, u8),
        #[case] routed: bool,
    ) {
        let lender = FakeLender { tokens, ..FakeLender::of(0) };
        let listing = FakeListing { quote_index: Some(2), ..credit_on(1, vec![lender]) };

        let books = books(FakeNode::new(vec![listing.clone()])).await;

        assert_eq!(routes(&books, &listing), routed);
    }

    /// A pool's lenders are known from whole answers alone. Where its count, or one it counts,
    /// fails, is shorter or longer than the view's own words or holds one out of its type's range,
    /// its credit listing is quoted what the pool's custody pays alone.
    #[rstest]
    #[case::the_count_failing(PoolView::LenderCount, None)]
    #[case::the_count_empty(PoolView::LenderCount, Some(Vec::new()))]
    #[case::the_count_short(PoolView::LenderCount, Some(answer(&[word(2)])[1..].to_vec()))]
    #[case::the_count_over_long(PoolView::LenderCount, Some(answer(&[word(2), word(0)])))]
    #[case::the_count_past_any(PoolView::LenderCount, Some(answer(&[U256::MAX])))]
    #[case::the_count_past_64_bits(
        PoolView::LenderCount,
        Some(answer(&[word(2) | (word(1) << 64)]))
    )]
    #[case::a_lender_failing(PoolView::Lender(1), None)]
    #[case::a_lender_empty(PoolView::Lender(1), Some(Vec::new()))]
    #[case::a_lender_short(PoolView::Lender(1), Some(answer(&FakeLender::of(2).words()[..9])))]
    #[case::a_lender_over_long(
        PoolView::Lender(1),
        Some(answer(&[&FakeLender::of(2).words()[..], &[word(0)]].concat()))
    )]
    #[case::an_account_past_160_bits(PoolView::Lender(1), Some(stray_bit(0, 160)))]
    #[case::a_pair_past_8_bits(PoolView::Lender(1), Some(stray_bit(1, 8)))]
    #[case::a_collateral_past_8_bits(PoolView::Lender(1), Some(stray_bit(2, 8)))]
    #[case::a_debt_token_past_8_bits(PoolView::Lender(1), Some(stray_bit(3, 8)))]
    #[case::a_kind_past_8_bits(PoolView::Lender(1), Some(stray_bit(4, 8)))]
    #[case::flags_past_8_bits(PoolView::Lender(1), Some(stray_bit(5, 8)))]
    #[case::capabilities_past_32_bits(PoolView::Lender(1), Some(stray_bit(6, 32)))]
    #[case::a_bad_debt_marker_past_8_bits(PoolView::Lender(1), Some(stray_bit(7, 8)))]
    #[case::a_debt_cap_past_128_bits(PoolView::Lender(1), Some(stray_bit(8, 128)))]
    #[case::a_loan_to_value_past_64_bits(PoolView::Lender(1), Some(stray_bit(9, 64)))]
    #[tokio::test]
    async fn a_credit_listing_whose_pools_lenders_do_not_answer_whole_is_quoted_custody_alone(
        #[case] view: PoolView,
        #[case] answered: Option<Vec<u8>>,
    ) {
        let listing = FakeListing {
            pool_answers: vec![(view, answered)],
            ..credit_on(1, vec![FakeLender::of(0), FakeLender::of(2)])
        };

        let books = books(FakeNode::new(vec![listing.clone()])).await;

        assert!(!routes(&books, &listing));
    }

    /// A pool's answer to `venueInfo(uint8)` of a lender of kind 2 to its hook pair, bit `bit` of
    /// its word `word` set besides.
    fn stray_bit(word: usize, bit: usize) -> Vec<u8> {
        let mut words = FakeLender::of(2).words();
        words[word] |= U256::from(1u8) << bit;
        answer(&words)
    }

    /// Two credit listings are each quoted their route, on a pool each or both on one: a book
    /// counts what its pool holds and can borrow as if no other book drew on it.
    #[rstest]
    #[tokio::test]
    async fn two_credit_listings_are_quoted_their_route_on_one_pool_too(
        #[values(false, true)] sharing: bool,
    ) {
        let mut listings = [1, 2].map(|id| credit_on(id, vec![FakeLender::of(0)]));
        if sharing {
            listings[1].pool = listings[0].pool;
        }

        let books = books(FakeNode::new(listings.to_vec())).await;

        for listing in &listings {
            assert!(routes(&books, listing));
        }
    }

    /// Each book names its listing's pool, by which a caller tells the books that share what one
    /// pool holds and can borrow.
    #[tokio::test]
    async fn a_book_names_its_listings_pool() {
        let mut listings = [1, 2, 3].map(FakeListing::weth_usdc);
        listings[1].pool = listings[0].pool;

        let books = books(FakeNode::new(listings.to_vec())).await;

        for listing in &listings {
            assert_eq!(
                books[&id(listing.id).to_string()]
                    .component
                    .static_attributes["pool_address"],
                bytes(listing.pool)
            );
        }
    }

    /// A pool's lenders are read at every poll. Its credit listing's routed sizes are quoted at
    /// one, not at the next, the pool having taken a Moolah lender, and again once that lender is
    /// gone.
    #[tokio::test]
    async fn a_lender_added_between_two_polls_takes_its_listings_routed_sizes_off() {
        let listing = credit_on(1, vec![FakeLender::of(0)]);
        let node = Arc::new(Mutex::new(FakeNode::new(vec![listing.clone()])));
        let server = FakeNode::spawn_shared(Arc::clone(&node)).await;
        let source = known_source(feed_builder(book_config(), server.url()));
        let poll = || async { routes(&source.fetch().await.unwrap().books, &listing) };

        assert!(poll().await);

        node.lock().unwrap().listings[0]
            .lenders
            .push(FakeLender::of(3));
        assert!(!poll().await);

        node.lock().unwrap().listings[0]
            .lenders
            .pop();
        assert!(poll().await);
    }

    /// A door is where its code lands under the configured factory and its listing id, whatever
    /// the factory's `doorOf` says.
    #[tokio::test]
    async fn a_door_is_found_at_its_create2_address_not_where_the_factory_says() {
        let mut node = FakeNode::new(vec![FakeListing::weth_usdc(1)]);
        node.factory_door_of_lies = true;

        let books = books(node).await;

        assert_eq!(books.keys().collect::<Vec<_>>(), [&id(1).to_string()]);
    }

    /// The doors' code hash is no setting: the reader takes it from the factory it is given, so a
    /// factory of another door code (and doors created from it) is served, at the CREATE2 address
    /// of the code the factory names.
    #[tokio::test]
    async fn a_doors_address_comes_from_the_factorys_own_code_hash() {
        let other = B256::repeat_byte(0x99);
        let mut node = FakeNode::new(vec![FakeListing::weth_usdc(1)]);
        node.factory_door_codehash = other;

        let books = books(node).await;

        let door = FACTORY.create2(B256::from(U256::from(1u8)), other);
        assert_ne!(door, door_of(1));
        assert_eq!(books.len(), 1);
        assert_eq!(
            books
                .values()
                .next()
                .unwrap()
                .component
                .static_attributes[PAMM_ADDRESS_ATTRIBUTE],
            bytes(door)
        );
    }

    /// A listing whose tokens are outside the universe is not even quoted.
    #[tokio::test]
    async fn listings_outside_the_token_list_are_skipped() {
        let mut config = book_config();
        let mut tokens = (*config.tokens).clone();
        tokens.remove(&bytes(weth_address()));
        config.tokens = Arc::new(tokens);

        let books = fetch(FakeNode::new(vec![FakeListing::weth_usdc(1)]), config)
            .await
            .unwrap();

        assert!(books.is_empty());
    }

    /// Anyone can reserve listing ids on the front. An approved desk's listing behind two hundred
    /// ids of strangers' is served by a source's third poll whatever was reserved before it, and
    /// by the third again of a source started after it.
    #[tokio::test]
    async fn an_approved_listing_behind_two_hundred_reserved_ids_is_served_by_the_third_poll() {
        let mut listings: Vec<_> = (1..=200).map(stranger).collect();
        listings.push(FakeListing { desk: 1, ..FakeListing::weth_usdc(201) });
        let node = FakeNode::new(listings).spawn().await;

        for start in ["the first start", "a restart"] {
            let source = unpolled(&node.url(), cells([1]));

            assert_eq!(after_polls(&source, 3).await, ids([201]), "{start}");
        }
    }

    /// Once its listings are found, a poll asks the front its view of each approved desk's listing,
    /// once, and of no id a stranger reserved.
    #[tokio::test]
    async fn a_steady_poll_asks_the_front_for_the_approved_desks_listings_alone() {
        let mut listings: Vec<_> = (1..=200).map(stranger).collect();
        listings[2].desk = 1;
        listings[149].desk = 2;
        let node = FakeNode::new(listings);
        let views = Arc::clone(&node.views_asked);
        let node = node.spawn().await;
        let source = unpolled(&node.url(), cells([1, 2]));
        after_polls(&source, 3).await;
        views.lock().unwrap().clear();

        let published = after_polls(&source, 1).await;

        assert_eq!(*views.lock().unwrap(), [3, 150]);
        assert_eq!(published, ids([3, 150]));
    }

    /// What a poll asks the front of its listings costs the same at ten reserved ids and at four
    /// thousand: with one approved desk and its one listing, thirteen calls in one `eth_call`. The
    /// listing trades a token the feed was not given, so the poll asks nothing past them: its two
    /// requests are that one and the implementation slot's second read.
    #[rstest]
    #[case::ten(10)]
    #[case::four_thousand(4_096)]
    #[tokio::test]
    async fn a_poll_costs_the_same_whatever_is_reserved(#[case] reserved: u32) {
        let mut listings: Vec<_> = (1..reserved).map(stranger).collect();
        listings.push(FakeListing {
            desk: 1,
            base: Address::repeat_byte(0x77),
            ..FakeListing::weth_usdc(reserved)
        });
        let node = FakeNode::new(listings);
        let counts = asked(&node);
        let node = node.spawn().await;
        let source = unpolled(&node.url(), cells([1]));
        after_polls(&source, 3).await;
        let (before, requests) = (counts(), node.request_count());

        after_polls(&source, 1).await;

        let after = counts();
        assert_eq!([after[0] - before[0], after[1] - before[1]], [13, 1], "calls, `eth_call`s");
        assert_eq!(after[2] - before[2], 2, "storage words");
        assert_eq!(node.request_count() - requests, 2);
    }

    /// What a poll asks the front of its listings, each approved desk holding one: its own ten
    /// calls, one view a listing, its last desk id, and the slot words of at most eight desks. At
    /// three hundred desks that is seven `eth_call`s, still in one request; the poll's other is
    /// the implementation slot's second read, as no listing's token is the feed's.
    #[rstest]
    #[case::one(1, 13, 1)]
    #[case::eight(8, 27, 1)]
    #[case::three_hundred(300, 319, 7)]
    #[tokio::test]
    async fn what_a_poll_costs_by_its_approved_desks(
        #[case] desks: u32,
        #[case] calls: usize,
        #[case] eth_calls: usize,
    ) {
        let listings = (1..=desks)
            .map(|listing| FakeListing {
                base: Address::repeat_byte(0x77),
                ..FakeListing::weth_usdc(listing)
            })
            .collect();
        let node = FakeNode::new(listings);
        let counts = asked(&node);
        let node = node.spawn().await;
        let source = unpolled(&node.url(), cells(1..=desks));
        // The first poll reads how many desks there are, and each after it eight desks' words.
        after_polls(&source, 1 + usize::try_from(desks.div_ceil(8)).unwrap()).await;
        let (before, requests) = (counts(), node.request_count());

        after_polls(&source, 1).await;

        let after = counts();
        assert_eq!(
            [after[0] - before[0], after[1] - before[1]],
            [calls, eth_calls],
            "calls, `eth_call`s"
        );
        assert_eq!(node.request_count() - requests, 2);
    }

    /// Up to eight approved desks have their slot words read on every poll, so the second poll
    /// after a listing is bound serves it. Past eight they are read eight a poll, in turn, and it
    /// is served the poll after its desk's turn: of twenty desks, the third here. The front is
    /// asked its view of every listing known on every poll all the same.
    #[rstest]
    #[case::eight_desks(8, 2)]
    #[case::twenty_desks(20, 3)]
    #[tokio::test]
    async fn the_slot_words_of_at_most_eight_desks_are_read_a_poll_in_turn(
        #[case] desks: u32,
        #[case] polls: usize,
    ) {
        let node = FakeNode::new(
            (1..=desks)
                .map(FakeListing::weth_usdc)
                .collect(),
        );
        let (slots, views) = (Arc::clone(&node.slots_asked), Arc::clone(&node.views_asked));
        let node = Arc::new(Mutex::new(node));
        let server = FakeNode::spawn_shared(Arc::clone(&node)).await;
        let source = unpolled(&server.url(), cells(1..=desks));
        after_polls(&source, 1 + usize::try_from(desks.div_ceil(8)).unwrap()).await;
        slots.lock().unwrap().clear();
        views.lock().unwrap().clear();
        node.lock()
            .unwrap()
            .listings
            .push(FakeListing { desk: desks, word_index: 1, ..FakeListing::weth_usdc(desks + 1) });

        for poll in 1..=polls {
            let published = after_polls(&source, 1).await;

            let mut asked = std::mem::take(&mut *slots.lock().unwrap());
            asked.sort_unstable();
            asked.dedup();
            assert_eq!(asked.len(), 8, "the desks whose words poll {poll} read: {asked:?}");
            let found = if poll == polls { desks + 1 } else { desks };
            assert_eq!(published, ids(1..=found), "poll {poll}");
            let asked = std::mem::take(&mut *views.lock().unwrap());
            assert_eq!(asked, (1..=found).collect::<Vec<_>>(), "poll {poll}");
        }
        // Whatever the turn, every desk's words are read once in as many polls as it takes.
        slots.lock().unwrap().clear();
        after_polls(&source, usize::try_from(desks.div_ceil(8)).unwrap()).await;
        let asked: BTreeSet<_> = slots
            .lock()
            .unwrap()
            .iter()
            .copied()
            .collect();
        assert_eq!(asked, (1..=desks).collect());
    }

    /// A front that refuses to read a desk's slot words has said nothing of its listings: those
    /// known are asked and served as before, for as long as the front's view of them answers. The
    /// words rule again once they are read.
    #[tokio::test]
    async fn a_refused_read_of_a_desks_words_withdraws_none_of_its_listings() {
        let node = FakeNode::new(vec![FakeListing::weth_usdc(1), FakeListing::weth_usdc(2)]);
        let slots = Arc::clone(&node.slots_asked);
        let node = Arc::new(Mutex::new(node));
        let server = FakeNode::spawn_shared(Arc::clone(&node)).await;
        let source = unpolled(&server.url(), cells([1, 2]));
        assert_eq!(after_polls(&source, 3).await, ids([1, 2]));
        slots.lock().unwrap().clear();
        node.lock().unwrap().refused_slots = vec![1];

        for poll in 1..=3 {
            assert_eq!(after_polls(&source, 1).await, ids([1, 2]), "poll {poll}");
        }
        assert_eq!(*slots.lock().unwrap(), [1, 2, 1, 2, 1, 2], "the desks whose words were asked");

        {
            let mut node = node.lock().unwrap();
            node.refused_slots.clear();
            node.listings
                .push(FakeListing { desk: 1, word_index: 1, ..FakeListing::weth_usdc(3) });
        }
        assert_eq!(after_polls(&source, 2).await, ids([1, 2, 3]));
    }

    /// The front clears no word of its slot map: a listing bound from one approved desk to another
    /// is named by both, and is asked and served once.
    #[tokio::test]
    async fn a_listing_bound_to_another_approved_desk_is_served_once() {
        let mut node = FakeNode::new(vec![FakeListing { desk: 2, ..FakeListing::weth_usdc(1) }]);
        node.left_slots = vec![(1, 0, 1)];
        let node = node.spawn().await;
        let source = unpolled(&node.url(), cells([1, 2]));

        assert_eq!(after_polls(&source, 3).await, ids([1]));
    }

    /// A listing bound away from its approved desk, whose word still names it, is dropped by the
    /// first poll of a block that has it so: the front's view of it is of that block.
    #[tokio::test]
    async fn a_listing_bound_away_from_an_approved_desk_is_dropped_by_the_next_poll() {
        let node = Arc::new(Mutex::new(FakeNode::new(vec![
            FakeListing::weth_usdc(1),
            FakeListing::weth_usdc(2),
        ])));
        let server = FakeNode::spawn_shared(Arc::clone(&node)).await;
        let source = unpolled(&server.url(), cells([1, 2]));
        assert_eq!(after_polls(&source, 3).await, ids([1, 2]));
        {
            let mut node = node.lock().unwrap();
            node.block += 1;
            node.listings[0] = stranger(1);
            node.left_slots = vec![(1, 0, 1)];
        }

        assert_eq!(after_polls(&source, 1).await, ids([2]));
        assert_eq!(source.read_guard.highest_block(), node.lock().unwrap().block);
    }

    /// A desk the list of approved desks names later has its listing served by the second poll
    /// after the one that goes by the list so, which is the one after the poll that asks for it. A
    /// desk it drops has its own dropped by that poll.
    #[tokio::test]
    async fn a_desk_approved_later_is_served_and_one_dropped_is_not() {
        let node = FakeNode::new(vec![FakeListing::weth_usdc(1), FakeListing::weth_usdc(2)])
            .spawn()
            .await;
        let approved = Arc::new(Mutex::new(1));
        let listed = Arc::clone(&approved);
        let list = spawn_http_server(move |_| {
            let desk = desk_cell(*listed.lock().unwrap());
            let list = serde_json::json!({
                "chainId": Chain::Base.id(), "updatedAt": 1, "desks": [desk],
            });
            Some(("200 OK", list.to_string()))
        })
        .await;
        let mut source = unpolled_source(
            EfficientPropFeedBuilder::new(book_config(), node.url())
                .with_deployment(deployment())
                .with_approved_desks_url(list.url()),
        );
        let seconds = Arc::new(AtomicU64::new(NODE_TIMESTAMP));
        let now = Arc::clone(&seconds);
        source.reader.desks.clock = Arc::new(move || now.load(Ordering::Relaxed));
        assert_eq!(after_polls(&source, 3).await, ids([1]));

        *approved.lock().unwrap() = 2;
        seconds.fetch_add(READ_EVERY.as_secs(), Ordering::Relaxed);
        after_polls(&source, 1).await;
        assert!(!after_polls(&source, 1)
            .await
            .contains(&id(1).to_string()));
        assert_eq!(after_polls(&source, 2).await, ids([2]));
    }

    /// Where the list alone names desks, a poll fails while it was never read: nobody is approved,
    /// for want of the list and not by it. A desk the builder names is served meanwhile.
    #[tokio::test]
    async fn a_feed_of_an_unread_desk_list_alone_fails_its_polls() {
        let node = FakeNode::new(vec![FakeListing::weth_usdc(1)])
            .spawn()
            .await;
        let list = spawn_http_server(|_| Some(("503 Service Unavailable", String::new()))).await;
        let source = |desks: Vec<Bytes>| {
            known_source(
                feed_builder(book_config(), node.url())
                    .with_approved_desks(desks)
                    .with_approved_desks_url(list.url()),
            )
        };

        let error = source(Vec::new())
            .fetch()
            .await
            .unwrap_err();

        assert!(matches!(error, FeedError::Connection(_)), "{error}");
        assert!(error.to_string().contains("desk list"), "{error}");
        assert_eq!(quoted_by(&source(cells([1]))).await, ids([1]));
    }

    /// Once a desk list has been taken and later expires, a poll warns and publishes an empty
    /// snapshot instead of failing, unlike a feed that has never read a list yet.
    #[tokio::test]
    async fn an_expired_desk_list_publishes_an_empty_snapshot_without_failing() {
        let node = FakeNode::new(vec![FakeListing::weth_usdc(1)])
            .spawn()
            .await;
        let up = Arc::new(AtomicU64::new(1));
        let served = Arc::clone(&up);
        let list = spawn_http_server(move |_| {
            (served.load(Ordering::Relaxed) == 1).then(|| {
                let body = serde_json::json!({
                    "chainId": Chain::Base.id(),
                    "updatedAt": 1,
                    "desks": [desk_cell(1)],
                });
                ("200 OK", body.to_string())
            })
        })
        .await;
        let mut source = unpolled_source(
            EfficientPropFeedBuilder::new(book_config(), node.url())
                .with_deployment(deployment())
                .with_approved_desks_url(list.url())
                .with_approved_desks_max_age(Duration::from_secs(60)),
        );
        let seconds = Arc::new(AtomicU64::new(NODE_TIMESTAMP));
        let now = Arc::clone(&seconds);
        source.reader.desks.clock = Arc::new(move || now.load(Ordering::Relaxed));
        assert_eq!(after_polls(&source, 3).await, ids([1]));

        up.store(0, Ordering::Relaxed);
        seconds.fetch_add(61, Ordering::Relaxed);
        let snapshot = source.fetch().await.unwrap();
        assert!(snapshot.books.is_empty());
    }

    /// `EfficientPropFeed::approved_desks` shares its desk-list state across clones, so a caller
    /// holding a clone while the feed runs reads live updates and expiry without hitting the URL.
    #[tokio::test]
    async fn approved_desks_getter_reflects_live_updates_across_clones() {
        let node = FakeNode::new(vec![FakeListing::weth_usdc(1), FakeListing::weth_usdc(2)])
            .spawn()
            .await;
        let phase = Arc::new(AtomicU64::new(0));
        let served = Arc::clone(&phase);
        let list = spawn_http_server(move |_| {
            let desks = match served.load(Ordering::Relaxed) {
                0 => vec![desk_cell(1)],
                1 => vec![desk_cell(1), desk_cell(2)],
                _ => return None,
            };
            let body = serde_json::json!({
                "chainId": Chain::Base.id(),
                "updatedAt": 1,
                "desks": desks,
            });
            Some(("200 OK", body.to_string()))
        })
        .await;
        let mut feed = EfficientPropFeedBuilder::new(book_config(), node.url())
            .with_deployment(deployment())
            .with_approved_desks_url(list.url())
            .with_approved_desks_max_age(Duration::from_secs(60))
            .build()
            .unwrap();
        let seconds = Arc::new(AtomicU64::new(NODE_TIMESTAMP));
        let now = Arc::clone(&seconds);
        feed.source.reader.desks.clock = Arc::new(move || now.load(Ordering::Relaxed));
        feed.source.clock = Arc::new(|| NODE_TIMESTAMP * 1000);
        feed.source.reader.pool_timeout = Duration::from_secs(60);
        feed.source.reader.pools_within = Duration::from_secs(120);

        let handle = feed.clone();
        assert!(handle.approved_desks().is_empty());

        feed.source.fetch().await.unwrap();
        assert_eq!(handle.approved_desks(), vec![bytes(desk_cell(1))]);

        phase.store(1, Ordering::Relaxed);
        seconds.fetch_add(READ_EVERY.as_secs(), Ordering::Relaxed);
        feed.source.fetch().await.unwrap();
        // Wait for the background refresh spawned by the poll above.
        for _ in 0..400 {
            if handle.approved_desks().len() == 2 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        let mut expected = vec![bytes(desk_cell(1)), bytes(desk_cell(2))];
        expected.sort();
        assert_eq!(handle.approved_desks(), expected);

        phase.store(2, Ordering::Relaxed);
        seconds.fetch_add(61, Ordering::Relaxed);
        assert!(handle.approved_desks().is_empty());
    }

    /// No later poll can succeed against a deployment that is not the one configured.
    #[rstest]
    #[case::an_upgraded_front(
        |node: &mut FakeNode| node.implementation = Address::repeat_byte(0x99),
        "implementation"
    )]
    #[case::another_chain(|node: &mut FakeNode| node.chain_id = 1, "chain 1")]
    #[case::a_factory_of_another_front(
        |node: &mut FakeNode| node.factory_front = Address::repeat_byte(0x99),
        "serves front"
    )]
    #[case::a_clock_mode_a_base_front_does_not_run(
        |node: &mut FakeNode| node.clock.mode = 3,
        "clock mode 3"
    )]
    #[case::makers_updates_of_another_chains_kind(
        |node: &mut FakeNode| node.lane_kind = 2,
        "lane kind 2, not 1"
    )]
    #[case::an_upgraded_front_at_the_listings_block(
        |node: &mut FakeNode| node.pinned_implementation = Address::repeat_byte(0x99),
        "implementation"
    )]
    #[tokio::test]
    async fn a_deployment_other_than_the_configured_one_ends_the_feed(
        #[case] change: fn(&mut FakeNode),
        #[case] reason: &str,
    ) {
        let mut node = FakeNode::new(vec![FakeListing::weth_usdc(1)]);
        change(&mut node);

        let error = fetch(node, book_config())
            .await
            .unwrap_err();

        assert!(error.is_fatal(), "{error}");
        assert!(error.to_string().contains(reason), "{error}");
    }

    /// A `doorView` that does not answer fails the poll and not the feed: the next asks again.
    #[tokio::test]
    async fn a_reverting_door_view_does_not_end_the_feed() {
        let mut node = FakeNode::new(vec![FakeListing::weth_usdc(1)]);
        node.door_view_reverts = true;

        let error = fetch(node, book_config())
            .await
            .unwrap_err();

        assert!(!error.is_fatal(), "{error}");
        assert!(error.to_string().contains("doorView"), "{error}");
    }

    /// A factory's address is known before it is deployed: until it is, polls fail and retry.
    #[tokio::test]
    async fn a_factory_with_no_code_fails_only_the_poll() {
        let mut node = FakeNode::new(vec![FakeListing::weth_usdc(1)]);
        node.factory_deployed = false;

        let error = fetch(node, book_config())
            .await
            .unwrap_err();

        assert!(!error.is_fatal(), "{error}");
        assert!(
            error
                .to_string()
                .contains("has no code"),
            "{error}"
        );
    }

    /// Where no front stands yet its implementation slot reads zero, as it does on a node still
    /// syncing, at a block before the front was deployed. The poll fails and names the chain, where
    /// an empty snapshot would look like a market with no maker, and the feed serves once the front
    /// is there.
    #[rstest]
    #[case::at_the_latest_block(|node: &mut FakeNode| node.implementation = Address::ZERO)]
    #[case::at_the_listings_block(
        |node: &mut FakeNode| node.pinned_implementation = Address::ZERO
    )]
    #[tokio::test]
    async fn a_chain_with_no_front_yet_is_named_and_served_once_it_has_one(
        #[case] undeployed: fn(&mut FakeNode),
    ) {
        let deployed = FakeNode::new(vec![FakeListing::weth_usdc(1)]);
        let mut node = deployed.clone();
        undeployed(&mut node);
        let node = Arc::new(Mutex::new(node));
        let server = FakeNode::spawn_shared(Arc::clone(&node)).await;
        let source = known_source(feed_builder(book_config(), server.url()));

        let error = source.fetch().await.unwrap_err();

        assert!(!error.is_fatal(), "{error}");
        assert!(
            error
                .to_string()
                .contains(&format!("no front at {FRONT} on base")),
            "{error}"
        );

        *node.lock().unwrap() = deployed;
        assert_eq!(quoted_by(&source).await, ids([1]));
    }

    /// A node answering fewer results than the calls it was asked fails the poll: which call each
    /// result is of cannot be told.
    #[tokio::test]
    async fn a_multicall_answered_one_result_short_fails_the_poll() {
        let mut node = FakeNode::new(vec![FakeListing::weth_usdc(1)]);
        node.short_answers = true;

        let error = fetch(node, book_config())
            .await
            .unwrap_err();

        assert!(matches!(error, FeedError::Parsing(_)), "{error}");
        assert!(error.to_string().contains(" of "), "{error}");
    }

    /// A node whose latest block trails the wall clock by more than four seconds is lagging.
    #[rstest]
    #[case::within_the_lag(4, true)]
    #[case::past_it(5, false)]
    #[tokio::test]
    async fn a_lagging_node_fails_the_poll(#[case] lag: u64, #[case] served: bool) {
        let node = FakeNode::new(vec![FakeListing::weth_usdc(1)]);
        let now = (node.timestamp + lag) * 1000;
        let server = node.spawn().await;

        let result = source(&server.url(), book_config(), now)
            .fetch()
            .await;

        assert_eq!(result.is_ok(), served, "{result:?}");
    }

    /// The lag is judged again when the read is back: a poll that starts 3 s after its block's
    /// second, within the lag, and whose read is back 5 s after it fails as lagging, though its
    /// books would still hold for their life.
    #[tokio::test]
    async fn a_node_lagging_by_the_polls_end_fails_the_poll() {
        let node = FakeNode::new(vec![FakeListing::weth_usdc(1)]);
        let block_ms = node.timestamp * 1000;
        let server = node.spawn().await;
        let mut source = source(&server.url(), book_config(), block_ms);
        let reads = Arc::new(AtomicU32::new(0));
        source.clock = Arc::new(move || {
            if reads.fetch_add(1, Ordering::SeqCst) == 0 {
                block_ms + 3_000
            } else {
                block_ms + 5_000
            }
        });

        let error = source.fetch().await.unwrap_err();

        assert!(error.to_string().contains("behind"), "{error}");
    }

    /// A node whose latest block trails the wall clock at the poll's start by more than four
    /// seconds fails the poll at its first request, before any door is asked: a read of a listing
    /// reading a print would otherwise ask it at each second between the block and the book's
    /// end, one call more for every second the node lags.
    #[rstest]
    #[case::four_seconds_behind(4, true)]
    #[case::five_seconds_behind(5, false)]
    #[case::a_minute_behind(60, false)]
    #[case::ten_minutes_behind(600, false)]
    #[tokio::test]
    async fn a_lagging_node_is_sent_only_the_first_request(
        #[case] lag_s: u64,
        #[case] served: bool,
    ) {
        let mut listing = FakeListing::weth_usdc(1);
        listing.fence = FENCE_PRINT;
        listing.print_ends_ms = Some((NODE_TIMESTAMP + 86_400) * 1000);
        let mut node = FakeNode::new(vec![listing]);
        node.clock = FakeClock::counted(0);
        let calls = Arc::clone(&node.eth_calls);
        let server = node.spawn().await;

        let result = source(&server.url(), book_config(), (NODE_TIMESTAMP + lag_s) * 1000)
            .fetch()
            .await;

        assert_eq!(result.is_ok(), served, "{result:?}");
        if !served {
            assert_eq!(server.request_count(), 1);
            assert_eq!(calls.load(Ordering::SeqCst), 1);
            assert!(result
                .unwrap_err()
                .to_string()
                .contains("behind"));
        }
    }

    /// A poll's books must hold from its start until they are served and a route priced from them
    /// lands: a poll whose read ends past its request timeout (here its wall clock reads 2 s past
    /// its start when the read is back) fails, and one ending at the timeout publishes, wherever
    /// the front's clock leads the wall clock too.
    #[rstest]
    #[case::at_the_timeout(2_000, true)]
    #[case::past_it(2_001, false)]
    #[tokio::test]
    async fn a_poll_ending_too_late_for_its_books_to_be_served_fails(
        #[case] took_ms: u64,
        #[case] served: bool,
        #[values(0, 1_000)] lead_ms: u64,
    ) {
        let node = FakeNode::new(vec![FakeListing::weth_usdc(1)]);
        let start = node.timestamp * 1000 - lead_ms;
        let server = node.spawn().await;
        let mut source = source(&server.url(), book_config(), start);
        let reads = Arc::new(AtomicU32::new(0));
        source.clock = Arc::new(move || {
            let read = reads.fetch_add(1, Ordering::SeqCst);
            if read == 0 {
                start
            } else {
                start + took_ms
            }
        });

        let result = source.fetch().await;

        assert_eq!(result.is_ok(), served, "{result:?}");
        if !served {
            assert!(result
                .unwrap_err()
                .to_string()
                .contains("too late"));
        }
    }

    /// A load-balanced provider can answer from a block older than one already read; publishing
    /// it would roll the books back.
    #[tokio::test]
    async fn a_read_older_than_the_last_one_fails_the_poll() {
        let node = FakeNode::new(vec![FakeListing::weth_usdc(1)]);
        let now = node.timestamp * 1000;
        let mut older = node.clone();
        older.block -= 1;
        let (newer, older) = (node.spawn().await, older.spawn().await);
        let primary = source(&newer.url(), book_config(), now);
        primary.fetch().await.unwrap();
        let mut replica = source(&older.url(), book_config(), now);
        replica.read_guard = Arc::clone(&primary.read_guard);

        let error = replica.fetch().await.unwrap_err();

        assert!(matches!(error, FeedError::Connection(_)), "{error}");
    }

    /// A node that once names a block far ahead of its chain's does not end the listings for good:
    /// the tenth poll in a row of a block before that one is served, and so are those after it,
    /// with the listings the front has opened since.
    #[tokio::test]
    async fn a_block_read_too_high_once_is_given_up_after_ten_polls() {
        let node = Arc::new(Mutex::new(FakeNode::new(vec![FakeListing::weth_usdc(1)])));
        let server = FakeNode::spawn_shared(Arc::clone(&node)).await;
        let source = unpolled(&server.url(), cells([1, 2]));
        let block = node.lock().unwrap().block;
        node.lock().unwrap().block = block + 1_000_000;
        assert_eq!(after_polls(&source, 3).await, ids([1]));

        {
            let mut node = node.lock().unwrap();
            node.block = block;
            node.listings
                .push(FakeListing::weth_usdc(2));
        }
        for poll in 1..10 {
            let error = source.fetch().await.unwrap_err();
            assert!(
                error
                    .to_string()
                    .contains("older than block"),
                "poll {poll}: {error}"
            );
        }

        assert_eq!(after_polls(&source, 3).await, ids([1, 2]));
    }

    /// A new feed polls every 50 ms, on Ethereum every 100 ms, and gives a poll 2 s. On BNB Chain,
    /// where a side good for one block alone must be published within about 300 ms of the head and
    /// one that carries within about 750 ms, it polls every 100 ms and gives a poll 800 ms.
    #[rstest]
    #[case::ethereum(Chain::Ethereum, 100, 2_000)]
    #[case::base(Chain::Base, 50, 2_000)]
    #[case::arbitrum(Chain::Arbitrum, 50, 2_000)]
    #[case::robinhood(Chain::Robinhood, 50, 2_000)]
    #[case::bnb(Chain::Bsc, 100, 800)]
    fn a_new_feed_polls_at_its_chains_pace(
        #[case] chain: Chain,
        #[case] interval_ms: u64,
        #[case] timeout_ms: u64,
    ) {
        let config = BookFeedConfig { chain, ..book_config() };

        let builder = EfficientPropFeedBuilder::new(config, "http://node".to_string());

        assert_eq!(builder.feed_config.poll_interval, Duration::from_millis(interval_ms));
        assert_eq!(builder.feed_config.request_timeout, Duration::from_millis(timeout_ms));
    }

    /// A node that fails every poll, by an error or by no answer at all, is asked at the times it
    /// was at a poll every 250 ms. So no limit of failed polls ends a feed sooner: twenty errors
    /// take 33.75 s.
    #[rstest]
    #[tokio::test(start_paused = true)]
    async fn a_failing_node_uses_up_no_limit_sooner_than_at_250_ms(
        #[values(Chain::Ethereum, Chain::Base, Chain::Arbitrum, Chain::Robinhood)] chain: Chain,
        #[values(false, true)] silent: bool,
    ) {
        let asked_at = |config: HttpFeedConfig| async move {
            let start = tokio::time::Instant::now();
            let asked = Arc::new(Mutex::new(Vec::new()));
            let node = {
                let asked = Arc::clone(&asked);
                move || {
                    asked
                        .lock()
                        .unwrap()
                        .push(start.elapsed().as_millis());
                    async move {
                        if silent {
                            std::future::pending::<()>().await;
                        }
                        Err(FeedError::Connection("no answer".to_string()))
                    }
                }
            };
            let (publisher, _books) = Publisher::<u32>::channel();
            let config = HttpFeedConfig { max_consecutive_failures: Some(20), ..config };
            assert!(run_http_poll_feed(config, publisher, node)
                .await
                .is_err());
            let asked = asked.lock().unwrap().clone();
            asked
        };
        let new = EfficientPropFeedBuilder::default_feed_config(chain);
        let at_250_ms = HttpFeedConfig {
            poll_interval: Duration::from_millis(250),
            request_timeout: new.request_timeout,
            ..default_http_feed_config()
        };

        let asked = asked_at(new).await;

        assert_eq!(asked, asked_at(at_250_ms).await);
        assert_eq!((asked.len(), silent || asked[19] == 33_750), (20, true));
    }

    /// The caller may set how often a feed polls.
    #[test]
    fn a_feed_polls_at_the_interval_its_caller_sets() {
        let feed = EfficientPropFeedBuilder::new(book_config(), "http://node".to_string())
            .feed_config(HttpFeedConfig {
                poll_interval: Duration::from_secs(1),
                ..EfficientPropFeedBuilder::default_feed_config(Chain::Base)
            })
            .build()
            .unwrap();

        assert_eq!(feed.feed_config.poll_interval, Duration::from_secs(1));
    }

    /// A poll reads the chain three times, each read one HTTP request for every 50 JSON-RPC
    /// requests it makes. Its second makes six storage reads a listing and one of the
    /// implementation slot, beside a multicall for every 48 of its five calls a listing: 50 for
    /// eight listings, 56 for nine and 105 for seventeen. Its first and third stay under 50 here.
    /// The listings are of one pool: each pool's doors are read apart.
    #[rstest]
    #[case::the_most_listings_in_three(8, 3)]
    #[case::one_listing_more(9, 4)]
    #[case::past_a_hundred_in_one_read(17, 5)]
    #[tokio::test]
    async fn a_poll_reads_the_chain_in_three_reads_of_fifty_a_request(
        #[case] listings: u32,
        #[case] requests: usize,
    ) {
        let node = FakeNode::new(
            (1..=listings)
                .map(|id| FakeListing { pool: own_pool(1), ..FakeListing::weth_usdc(id) })
                .collect(),
        );
        let server = node.spawn().await;
        let source = known_source(feed_builder(book_config(), server.url()));
        source
            .reader
            .finder
            .known(CELL_CODEHASH, 8, listings);

        let books = source.fetch().await.unwrap().books;

        assert_eq!(books.len(), usize::try_from(listings).unwrap());
        assert_eq!(server.request_count(), requests);
    }

    #[rstest]
    #[case::a_chain_with_no_id(
        |builder: EfficientPropFeedBuilder| {
            let mut config = book_config();
            config.chain = chain_without_id();
            EfficientPropFeedBuilder::new(config, builder.rpc_url)
        },
        "are served on"
    )]
    #[case::not_a_url(
        |builder: EfficientPropFeedBuilder| {
            EfficientPropFeedBuilder::new(builder.book_config, "node".into())
        },
        "relative URL without a base"
    )]
    #[case::a_websocket_url(
        |builder: EfficientPropFeedBuilder| {
            EfficientPropFeedBuilder::new(builder.book_config, "wss://node".into())
        },
        "RPC URL (omitted): the scheme must be http or https"
    )]
    #[case::a_front_that_is_not_an_address(
        |mut builder: EfficientPropFeedBuilder| {
            builder.deployment.front = Bytes::from(vec![1u8; 4]);
            builder
        },
        "front 0x01010101 is not an address"
    )]
    #[case::no_sizes(|builder: EfficientPropFeedBuilder| builder.rungs(0), "sizes per side")]
    #[case::too_many_sizes(
        |builder: EfficientPropFeedBuilder| builder.rungs(MAX_RUNGS + 1),
        "sizes per side"
    )]
    #[case::snapshots_never_withdrawn(
        |builder: EfficientPropFeedBuilder| builder.feed_config(HttpFeedConfig {
            max_snapshot_age: None,
            ..EfficientPropFeedBuilder::default_feed_config(Chain::Base)
        }),
        "set max_snapshot_age"
    )]
    #[case::a_desk_list_ruling_for_under_two_reads(
        |builder: EfficientPropFeedBuilder| builder
            .with_approved_desks_url("https://desks")
            .with_approved_desks_max_age(Duration::from_millis(29_999)),
        "desk list's largest age"
    )]
    fn the_builder_refuses_what_it_cannot_run(
        #[case] change: fn(EfficientPropFeedBuilder) -> EfficientPropFeedBuilder,
        #[case] reason: &str,
    ) {
        let builder = EfficientPropFeedBuilder::new(book_config(), "http://node".to_string());

        assert_refused(change(builder), reason);
    }

    /// A floor no worth can be held to does not build.
    #[rstest]
    fn the_builder_refuses_a_floor_that_is_no_amount(
        #[values(f64::NAN, f64::INFINITY, -1.0)] min_tvl_usd: f64,
    ) {
        let config = BookFeedConfig { min_tvl_usd, ..book_config() };

        assert_refused(
            EfficientPropFeedBuilder::new(config, "http://node".to_string()),
            "min_tvl_usd must be finite and not negative",
        );
    }

    /// The default tuning on Base, withdrawing a snapshot after `max_snapshot_age`.
    fn withdrawing_after(max_snapshot_age: Duration) -> HttpFeedConfig {
        HttpFeedConfig {
            max_snapshot_age: Some(max_snapshot_age),
            ..EfficientPropFeedBuilder::default_feed_config(Chain::Base)
        }
    }

    /// Where makers' words stand in storage, a book must hold for the request timeout, the
    /// snapshot's age and the landing allowance, the first and the last 2 s each by default. A word
    /// stands 30 s at most, so a builder whose books must hold that long or longer does not build.
    #[rstest]
    #[case::a_millisecond_under(withdrawing_after(Duration::from_millis(25_999)), true)]
    #[case::thirty_seconds(withdrawing_after(Duration::from_secs(26)), false)]
    #[case::the_shared_default(default_http_feed_config(), false)]
    #[case::an_age_without_end(withdrawing_after(Duration::MAX), false)]
    fn the_builder_refuses_a_hold_no_word_stands(
        #[case] feed_config: HttpFeedConfig,
        #[case] builds: bool,
        #[values(Chain::Base, Chain::Arbitrum, Chain::Robinhood)] chain: Chain,
    ) {
        let config = BookFeedConfig { chain, ..book_config() };
        let builder = EfficientPropFeedBuilder::new(config, "http://node".to_string())
            .feed_config(feed_config);

        if builds {
            assert!(builder.build().is_ok());
        } else {
            assert_refused(builder, "the longest a maker's word stands");
        }
    }

    #[test]
    fn debug_output_omits_the_rpc_url() {
        let rpc_url = "https://base.example/secret_key".to_string();
        let feed = EfficientPropFeedBuilder::new(book_config(), rpc_url)
            .build()
            .unwrap();

        assert!(!format!("{feed:?}").contains("secret_key"));
    }

    /// The HTTP client quotes the URL a request failed on; the poll's error, which the feed logs,
    /// does not.
    #[tokio::test]
    async fn a_failed_poll_does_not_report_the_rpc_url() {
        let source = source("http://127.0.0.1:1/secret_key", book_config(), 0);

        let error = source.fetch().await.unwrap_err();

        assert!(matches!(error, FeedError::Connection(_)), "{error}");
        assert!(!error.to_string().contains("secret_key"), "{error}");
    }

    /// Nor does it where the answer itself repeats the URL, or its path alone, as a gateway's error
    /// may.
    #[rstest]
    #[case::whole(|url: &str| format!("no answer from {url}"), "no answer from <rpc url>")]
    #[case::its_path_alone(|_: &str| "Cannot POST /secret_key".to_string(), "Cannot POST /<rpc url>")]
    #[tokio::test]
    async fn a_failed_poll_does_not_report_an_rpc_url_its_answer_repeats(
        #[case] page: fn(&str) -> String,
        #[case] reported: &str,
    ) {
        let asked = Arc::new(std::sync::OnceLock::<String>::new());
        let repeated = Arc::clone(&asked);
        let server = spawn_http_server(move |_| {
            let url = repeated.get()?;
            Some(("502 Bad Gateway", page(url)))
        })
        .await;
        let url = asked.get_or_init(|| format!("{}/secret_key", server.url()));
        let source = source(url, book_config(), 0);

        let error = source
            .fetch()
            .await
            .unwrap_err()
            .to_string();

        assert!(error.contains(reported), "{error}");
        assert!(!error.contains("secret_key"), "{error}");
    }

    #[test]
    fn the_id_is_the_pair_id_followed_by_the_door() {
        let id = door_component_id(&bytes(weth_address()), &bytes(usdc_address()), &bytes(FRONT));

        assert_eq!(
            id.to_string(),
            format!(
                "0x{}{}{}{}",
                alloy::primitives::hex::encode("pamm:efficient_prop"),
                alloy::primitives::hex::encode(weth_address()),
                alloy::primitives::hex::encode(usdc_address()),
                alloy::primitives::hex::encode(FRONT),
            )
        );
    }

    alloy::sol! {
        function isActive(address tokenIn, address tokenOut) external view returns (bool active);
    }

    /// The listing doors on Ethereum, whose builders land each maker's update in the block that
    /// fills it: every door is read at the next block under the state map the state URLs answer.
    mod ethereum {
        use std::{
            collections::BTreeMap,
            sync::{
                atomic::{AtomicU64, AtomicUsize},
                Mutex,
            },
        };

        use alloy::sol_types::SolCall as _;
        use tokio::{io::AsyncReadExt as _, net::TcpListener};

        use super::*;
        use crate::{
            pamm::protocols::efficient_prop::{
                overrides::{MERGE_WINDOW, SLOT_SECS},
                reader::{quoteCall, HOLD_MSCall},
                steps::{StepDesc, StepOp, VenueKind},
                test_support::{
                    price_contract, quote_word, spawn_shared_state_server, spawn_state_server,
                    state_map, state_map_of, with_account, FakeSideSteps, HashPins, LatestHeader,
                    Once, BNB_HEAD_SUB_MS, ETHEREUM_BLOCK, ETHEREUM_NEXT_TIME, ETHEREUM_SLOT,
                    FENCE_NONE, HEAD_HASH, HOLD_LANE, IMPLEMENTATION, QUOTE_BASE, VECTOR_WORDS,
                },
            },
            protocol::models::ProtocolComponent,
            snapshot_feed::http::test_support::{
                spawn_http_server, MockHttpServer, MockRequest, MockResponse,
            },
        };

        /// The wall clock of the tests: six seconds before the next block.
        const NOW_MS: u64 = (ETHEREUM_NEXT_TIME - 6) * 1000;

        /// When a side read for the next block alone stops quoting, by default: 11 s past that
        /// block, a second before the one after is due.
        const NEXT_UNTIL_MS: u64 = ETHEREUM_NEXT_TIME * 1000 + 11_000;

        /// The next block's map: for the block after the fake node's latest, its quote contracts'
        /// entries.
        fn next_map(desks: &[(u32, bool)]) -> serde_json::Value {
            state_map(ETHEREUM_BLOCK + 1, ETHEREUM_SLOT, desks)
        }

        fn ethereum_config() -> BookFeedConfig {
            BookFeedConfig { chain: Chain::Ethereum, ..book_config() }
        }

        /// A builder of the fake front on `config`'s chain, reading its maps from `state_urls`.
        fn next_block_builder(
            config: BookFeedConfig,
            node_url: &str,
            state_urls: impl IntoIterator<Item = String>,
        ) -> EfficientPropFeedBuilder {
            feed_builder(config, node_url.to_string())
                .usd_quote_tokens(HashSet::from([bytes(usdc_address())]))
                .state_urls(state_urls)
        }

        /// A source polling `node_url` on Ethereum, reading its maps from `state_urls`, its wall
        /// clock stopped at `now_ms`.
        fn ethereum_source(
            node_url: &str,
            state_urls: Vec<String>,
            now_ms: u64,
        ) -> EfficientPropBookSource {
            source_at(next_block_builder(ethereum_config(), node_url, state_urls), now_ms)
        }

        /// The books one poll of `node` publishes on Ethereum, its maps from servers answering
        /// `maps` in that order.
        async fn fetch_with(
            node: FakeNode,
            maps: Vec<serde_json::Value>,
            now_ms: u64,
        ) -> Result<HashMap<String, Book>, FeedError> {
            let node = node.spawn().await;
            let mut servers = Vec::new();
            for map in maps {
                servers.push(spawn_state_server(map).await);
            }
            let urls = servers
                .iter()
                .map(|server| server.url())
                .collect();
            let snapshot = ethereum_source(&node.url(), urls, now_ms)
                .fetch()
                .await?;
            Ok(Arc::try_unwrap(snapshot.books).unwrap())
        }

        async fn ethereum_books(
            listings: Vec<FakeListing>,
            maps: Vec<serde_json::Value>,
        ) -> HashMap<String, Book> {
            fetch_with(FakeNode::ethereum(listings), maps, NOW_MS)
                .await
                .unwrap()
        }

        /// Each state names the context its quotes were read in, which a consumer simulating a
        /// swap of it runs it in: the next block at its slot's time, under the state override the
        /// doors were asked under, which writes the listing's quote slot of its desk contract.
        #[tokio::test]
        async fn an_ethereum_state_names_the_block_and_overrides_it_was_priced_in() {
            let listing = FakeListing::ethereum(1);

            let books = ethereum_books(vec![listing.clone()], vec![next_map(&[(1, false)])]).await;

            let priced = state_for(&books, &listing)
                .priced_block()
                .unwrap();
            assert_eq!((priced.number, priced.timestamp), (ETHEREUM_BLOCK + 1, ETHEREUM_NEXT_TIME));
            assert_eq!(priced.prev_randao, None);
            assert!(
                priced
                    .state_override
                    .get(&desk_cell(listing.desk))
                    .and_then(|account| account.state_diff.as_ref())
                    .is_some_and(|diff| !diff.is_empty()),
                "{:?}",
                priced.state_override
            );
            assert_eq!(priced.head_hash, Some(HEAD_HASH));
        }

        /// What the door quotes in block `number` for each sample of `side`, with the maker's
        /// update for that block landed.
        fn door_quotes(
            listing: &FakeListing,
            side: &[(U256, U256)],
            bid: bool,
            time: u64,
        ) -> Vec<(U256, U256)> {
            let (token_in, token_out) =
                if bid { (listing.base, listing.quote) } else { (listing.quote, listing.base) };
            side.iter()
                .map(|&(amount, _)| {
                    (
                        amount,
                        listing
                            .quote_at(token_in, token_out, amount, time * 1000)
                            .unwrap(),
                    )
                })
                .collect()
        }

        fn samples(state: &EfficientPropState, direction: SwapDirection) -> Vec<(U256, U256)> {
            state.side(direction).points().to_vec()
        }

        /// A maker's update for the next block makes its listing quotable: the book quotes the
        /// door's own answers in that block, both ways, and each side quotes until a slot past that
        /// block's time less the landing allowance, a second on Ethereum by default. The node never
        /// reads BaseTime, and asks no door without the next block's number, time and state map
        /// (the fake node asserts both).
        #[tokio::test]
        async fn the_next_blocks_state_map_makes_a_listing_quotable() {
            let listing = FakeListing::ethereum(1);

            let books = ethereum_books(vec![listing.clone()], vec![next_map(&[(1, false)])]).await;

            assert_eq!(books.len(), 1);
            let state = state_for(&books, &listing);
            let (bid, ask) = (
                samples(state, SwapDirection::BaseToQuote),
                samples(state, SwapDirection::QuoteToBase),
            );
            assert!(!bid.is_empty() && !ask.is_empty());
            assert_eq!(bid, door_quotes(&listing, &bid, true, ETHEREUM_NEXT_TIME));
            assert_eq!(ask, door_quotes(&listing, &ask, false, ETHEREUM_NEXT_TIME));
            let deadline = NEXT_UNTIL_MS;
            for direction in [SwapDirection::BaseToQuote, SwapDirection::QuoteToBase] {
                assert_eq!(
                    state
                        .side_until(direction)
                        .unwrap()
                        .unix_ms,
                    deadline
                );
            }
            // The component names the block its quotes fill in and when each side stops quoting.
            let attributes = &books
                .values()
                .next()
                .unwrap()
                .component
                .static_attributes;
            let number = |number: u64| Bytes::from(U256::from(number).to_be_bytes_trimmed_vec());
            assert_eq!(attributes["valid_from_block"], number(ETHEREUM_BLOCK + 1));
            assert_eq!(attributes["bid_valid_until_ms"], number(deadline));
            assert_eq!(attributes["ask_valid_until_ms"], number(deadline));
        }

        /// The books of two polls of listings 1 and 2, each with its update in the map, by a feed
        /// the builder was given `desks` and, where `list` is one, a desk list answering it.
        async fn books_approving(desks: Vec<Bytes>, list: Option<serde_json::Value>) -> Vec<Bytes> {
            let node = FakeNode::ethereum(vec![FakeListing::ethereum(1), FakeListing::ethereum(2)])
                .spawn()
                .await;
            let state = spawn_state_server(next_map(&[(1, false), (2, false)])).await;
            let mut builder = next_block_builder(ethereum_config(), &node.url(), [state.url()])
                .with_approved_desks(desks);
            let server = match list {
                Some(list) => {
                    Some(spawn_http_server(move |_| Some(("200 OK", list.to_string()))).await)
                }
                None => None,
            };
            if let Some(server) = &server {
                builder = builder.with_approved_desks_url(server.url());
            }
            let books = source_at(builder, NOW_MS)
                .fetch()
                .await
                .unwrap()
                .books;
            let mut doors: Vec<Bytes> = books
                .values()
                .map(|book| book.component.static_attributes["pamm_address"].clone())
                .collect();
            doors.sort();
            doors
        }

        /// A listing is served only where its maker's desk contract is approved, and a feed built
        /// with no desk serves nothing: anyone can reserve a listing and post quotes to it.
        #[tokio::test]
        async fn only_an_approved_desks_listings_are_served() {
            let door = |listing: u32| bytes(door_of(listing));

            assert_eq!(books_approving(vec![], None).await, Vec::<Bytes>::new());
            assert_eq!(books_approving(vec![bytes(desk_cell(2))], None).await, [door(2)]);
            assert_eq!(
                books_approving(vec![bytes(desk_cell(1)), bytes(desk_cell(2))], None).await,
                {
                    let mut both = vec![door(1), door(2)];
                    both.sort();
                    both
                }
            );
        }

        /// Without a caller set the list from the desks URL rules, however long ago it last
        /// changed. With a caller set, only desks in both the caller's set and the list are
        /// served: the list can drop a desk, never add one, and a refused list leaves the caller's
        /// set ruling.
        #[tokio::test]
        async fn a_desk_list_rules_and_a_refused_one_falls_back() {
            let now = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_secs();
            let list = |chain: u64, updated_at: u64, desks: &[Address]| {
                Some(serde_json::json!({
                    "chainId": chain, "updatedAt": updated_at, "desks": desks,
                }))
            };
            let own = vec![bytes(desk_cell(1))];

            assert_eq!(
                books_approving(vec![], list(1, now, &[desk_cell(2)])).await,
                [bytes(door_of(2))]
            );
            assert_eq!(
                books_approving(vec![], list(1, now - 86_400, &[desk_cell(2)])).await,
                [bytes(door_of(2))]
            );
            assert_eq!(
                books_approving(own.clone(), list(1, now, &[desk_cell(1), desk_cell(2)])).await,
                [bytes(door_of(1))]
            );
            assert_eq!(
                books_approving(own.clone(), list(1, now, &[desk_cell(2)])).await,
                Vec::<Bytes>::new()
            );
            assert_eq!(
                books_approving(own, list(8453, now, &[desk_cell(2)])).await,
                [bytes(door_of(1))]
            );
        }

        /// The same on Ethereum, whose doors are asked under the next block's overrides: a listing
        /// whose quotes pass the gas the node grants an `eth_call` is left out alone.
        #[tokio::test]
        async fn an_ethereum_listing_dear_to_quote_leaves_the_others_served() {
            let listing = FakeListing::ethereum(1);
            let dear = FakeListing { quote_gas: 5_000_000, ..FakeListing::ethereum(2) };

            let books = ethereum_books(
                vec![listing.clone(), dear],
                vec![next_map(&[(1, false), (2, false)])],
            )
            .await;

            assert_eq!(books.len(), 1);
            state_for(&books, &listing);
        }

        /// A listing a poll leaves out hides no other of its desk's: sixteen credit listings with
        /// no update in the map, then one open listing with its own, all of one desk, which the
        /// second poll finds and serves.
        #[tokio::test]
        async fn listings_left_out_do_not_hide_the_ones_reserved_after_them() {
            let mut listings: Vec<_> = (0..16)
                .map(|word_index| FakeListing {
                    desk: 1,
                    word_index,
                    ..FakeListing::ethereum_credit(u32::from(word_index) + 1)
                })
                .collect();
            let open = FakeListing { desk: 1, word_index: 16, ..FakeListing::ethereum(17) };
            listings.push(open.clone());
            let node = FakeNode::ethereum(listings)
                .spawn()
                .await;
            let next = ETHEREUM_BLOCK + 1;
            let state = spawn_state_server(state_map_of(
                next,
                ETHEREUM_SLOT,
                &[("desk-1".to_string(), 1, 16, quote_word(next, 0, false, false))],
            ))
            .await;
            let source = ethereum_source(&node.url(), vec![state.url()], NOW_MS);

            let first = source.fetch().await.unwrap().books;
            let second = source.fetch().await.unwrap().books;

            assert!(first.is_empty());
            assert_eq!(second.len(), 1);
            state_for(&second, &open);
        }

        /// Without its update in the map a listing is not served, even where its maker's last
        /// landing, in the latest block and carrying, would still fill in the next.
        #[tokio::test]
        async fn a_listing_whose_quote_contract_has_no_entry_is_not_served() {
            let with_entry = FakeListing::ethereum(1);
            let without = FakeListing {
                carry: true,
                landed: Some((ETHEREUM_BLOCK, true)),
                ..FakeListing::ethereum(2)
            };

            let books =
                ethereum_books(vec![with_entry.clone(), without], vec![next_map(&[(1, false)])])
                    .await;

            assert_eq!(books.len(), 1);
            state_for(&books, &with_entry);
        }

        /// Two listings of one maker, on desk 1 at word indices 0 and 7 (listing ids 1 and 2), and
        /// the entries of the next block's map: `(key, pair slot, quote word)`, all on desk 1.
        fn two_on_one_desk() -> Vec<FakeListing> {
            vec![
                FakeListing { desk: 1, word_index: 0, ..FakeListing::ethereum(1) },
                FakeListing { desk: 1, word_index: 7, ..FakeListing::ethereum(2) },
            ]
        }

        fn desk_map(entries: &[(&str, u8, B256)]) -> serde_json::Value {
            let entries: Vec<_> = entries
                .iter()
                .map(|(key, pair, word)| ((*key).to_string(), 1u32, *pair, *word))
                .collect();
            state_map_of(ETHEREUM_BLOCK + 1, ETHEREUM_SLOT, &entries)
        }

        fn fresh(epoch: u32) -> B256 {
            quote_word(ETHEREUM_BLOCK + 1, epoch, false, false)
        }

        /// The ids of the listings served, sorted.
        fn served(books: &HashMap<String, Book>, listings: &[FakeListing]) -> Vec<u32> {
            listings
                .iter()
                .filter(|listing| {
                    books.contains_key(
                        &door_component_id(
                            &bytes(listing.base),
                            &bytes(listing.quote),
                            &bytes(door_of(listing.id)),
                        )
                        .to_string(),
                    )
                })
                .map(|listing| listing.id)
                .collect()
        }

        /// Two listings on one desk contract, at word indices 0 and 7: an answer stamping only the
        /// first serves it and not the second, though the second's chain word is old.
        #[tokio::test]
        async fn an_update_of_one_pair_on_a_desk_serves_that_pair_alone() {
            let listings = two_on_one_desk();
            let map = desk_map(&[("a", 0, fresh(0))]);

            let books = ethereum_books(listings.clone(), vec![map]).await;

            assert_eq!(served(&books, &listings), [1]);
        }

        /// Both pairs stamped in the answer are both served, each from its own slot.
        #[tokio::test]
        async fn updates_of_both_pairs_on_a_desk_serve_both() {
            let listings = two_on_one_desk();
            let map = desk_map(&[("a", 0, fresh(0)), ("b", 7, fresh(0))]);

            let books = ethereum_books(listings.clone(), vec![map]).await;

            assert_eq!(served(&books, &listings), [1, 2]);
        }

        /// A stop at the head darkens both pairs of the desk, though the answer stamps both pairs'
        /// words well under the head's epoch with bit 63 clear: a pair's word never shows a stop.
        /// No door is asked for them.
        #[tokio::test]
        async fn a_stop_at_the_head_darkens_both_pairs_on_a_desk() {
            let listings = two_on_one_desk();
            let map = desk_map(&[("a", 0, fresh(5)), ("b", 7, fresh(5))]);
            let mut node = FakeNode::ethereum(listings.clone());
            node.desk_heads.insert(1, (5, true));
            let overridden = Arc::clone(&node.overridden);

            let books = fetch_with(node, vec![map], NOW_MS)
                .await
                .unwrap();

            assert!(books.is_empty());
            assert!(!overridden
                .lock()
                .unwrap()
                .contains(&desk_cell(1)));
        }

        /// After a stop and a revive in a later block the head's epoch is higher: a word written
        /// under the epoch before is empty, whatever its stamp, and a word under the new epoch is
        /// served. The fake front reads the desk word as the front does, so a book served on a
        /// stale word would also be one its door refuses.
        #[tokio::test]
        async fn a_word_written_before_a_stop_and_revive_is_not_served() {
            let listings = two_on_one_desk();
            let map = desk_map(&[("a", 0, fresh(5)), ("b", 7, fresh(6))]);
            let mut node = FakeNode::ethereum(listings.clone());
            node.desk_heads.insert(1, (6, false));

            let books = fetch_with(node, vec![map], NOW_MS)
                .await
                .unwrap();

            assert_eq!(served(&books, &listings), [2]);
        }

        /// The desk epochs 16,847,216 and 4,464 agree in their low 16 bits, not in all 31: a word
        /// of one is empty under a head at the other, in both directions.
        #[rstest]
        #[case::word_big_head_small(16_847_216, 4_464)]
        #[case::word_small_head_big(4_464, 16_847_216)]
        #[tokio::test]
        async fn epochs_agreeing_in_the_low_16_bits_serve_nothing(
            #[case] word_epoch: u32,
            #[case] head_epoch: u32,
        ) {
            let listings = vec![FakeListing::ethereum(1)];
            let map = desk_map(&[("a", 0, fresh(word_epoch))]);
            let mut node = FakeNode::ethereum(listings.clone());
            node.desk_heads
                .insert(1, (head_epoch, false));

            let books = fetch_with(node, vec![map], NOW_MS)
                .await
                .unwrap();

            assert!(books.is_empty());
        }

        /// The vectors' pair slots (0, 7, 255) at their desk epochs (0, 3, 16,847,216): a word at
        /// pair slot `i` is served for the listing at word index `i` under the head's epoch, and
        /// not for the listing at another word index of the desk.
        #[rstest]
        #[case::slot_0_epoch_0(0)]
        #[case::slot_7_epoch_3(1)]
        #[case::slot_255_epoch_16_847_216(2)]
        #[tokio::test]
        async fn a_pair_slot_serves_only_the_listing_at_its_word_index(#[case] index: usize) {
            let (pair, epoch, _, _) = VECTOR_WORDS[index];
            let listings = vec![
                FakeListing { desk: 1, word_index: pair, ..FakeListing::ethereum(1) },
                FakeListing { desk: 1, word_index: pair ^ 1, ..FakeListing::ethereum(2) },
            ];
            let map = desk_map(&[("a", pair, fresh(epoch))]);
            let mut node = FakeNode::ethereum(listings.clone());
            node.desk_heads
                .insert(1, (epoch, false));

            let books = fetch_with(node, vec![map], NOW_MS)
                .await
                .unwrap();

            assert_eq!(served(&books, &listings), [1]);
        }

        /// An answer that also writes a slot of the desk contract the front alone writes (here the
        /// desk word's) covers none of the desk's listings, though both pairs' words are stamped.
        #[rstest]
        #[case::the_desk_word(1)]
        #[case::the_word_key(3)]
        #[case::slot_zero(0)]
        #[tokio::test]
        async fn a_write_to_a_slot_of_the_front_darkens_both_pairs_on_a_desk(#[case] slot: u64) {
            let listings = two_on_one_desk();
            let mut map = desk_map(&[("a", 0, fresh(0)), ("b", 7, fresh(0))]);
            map["a"]["stateOverride"][desk_cell(1).to_string()]["stateDiff"]
                [B256::from(U256::from(slot)).to_string()] =
                B256::repeat_byte(9).to_string().into();

            let books = ethereum_books(listings.clone(), vec![map]).await;

            assert!(books.is_empty());
        }

        /// Two entries of one answer writing pair 0's word differently drop that listing, and leave
        /// the listing at word index 7 served.
        #[tokio::test]
        async fn a_conflict_on_one_pairs_word_leaves_the_other_pair_served() {
            let listings = two_on_one_desk();
            let map = desk_map(&[
                ("a-1", 0, fresh(0)),
                ("a-2", 0, quote_word(ETHEREUM_BLOCK + 1, 0, true, false)),
                ("b", 7, fresh(0)),
            ]);

            let books = ethereum_books(listings.clone(), vec![map]).await;

            assert_eq!(served(&books, &listings), [2]);
        }

        /// A registry lane's write sits in the registry's account until a fill copies it: an answer
        /// writing only the registry's account serves no listing.
        #[tokio::test]
        async fn an_answer_writing_only_the_registry_serves_nothing() {
            let registry = Address::repeat_byte(0xda);
            let listing = FakeListing::ethereum(1);
            let map = serde_json::json!({
                "blockNumber": format!("{:#x}", ETHEREUM_BLOCK + 1),
                "slot": ETHEREUM_SLOT,
                "lane": { "stateOverride": { registry.to_string(): { "stateDiff": {
                    B256::from(U256::from(QUOTE_BASE)).to_string(): fresh(0).to_string(),
                }}}},
            });

            let books = ethereum_books(vec![listing], vec![map]).await;

            assert!(books.is_empty());
        }

        /// A front keeping its makers' updates in another chain's lane kind ends the feed.
        #[tokio::test]
        async fn a_front_of_another_chains_lane_kind_ends_the_feed() {
            let mut node = FakeNode::ethereum(vec![FakeListing::ethereum(1)]);
            node.lane_kind = 1;

            let error = fetch_with(node, vec![next_map(&[(1, false)])], NOW_MS)
                .await
                .unwrap_err();

            assert!(error.is_fatal(), "{error}");
            assert!(
                error
                    .to_string()
                    .contains("lane kind 1, not 0"),
                "{error}"
            );
        }

        /// A map whose entry writes a listing's quote contract stamped for another block carries
        /// no update of it for the next block, and its door is not asked: a stamp of the latest
        /// block serves only a listing that carries, through the next block alone, since the
        /// word fills no later; an older stamp serves none.
        #[rstest]
        #[case::the_latest_carried(ETHEREUM_BLOCK, true, true)]
        #[case::the_latest_not_carrying(ETHEREUM_BLOCK, false, false)]
        #[case::an_older_block(ETHEREUM_BLOCK - 1, true, false)]
        #[tokio::test]
        async fn a_map_stamping_another_block_serves_only_a_word_carried_into_the_next(
            #[case] stamp: u64,
            #[case] carry: bool,
            #[case] served: bool,
        ) {
            // The head holds the word the answer names, so a stamp of the latest block is a word
            // carried into the next.
            let listing = FakeListing {
                carry,
                landed: Some((ETHEREUM_BLOCK, true)),
                ..FakeListing::ethereum(1)
            };
            let mut map = next_map(&[(1, true)]);
            map["desk-1"]["stateOverride"][desk_cell(1).to_string()]["stateDiff"]
                [B256::from(U256::from(QUOTE_BASE)).to_string()] =
                quote_word(stamp, 0, true, false)
                    .to_string()
                    .into();
            let node = FakeNode::ethereum(vec![listing.clone()]);
            let overridden = Arc::clone(&node.overridden);

            let books = fetch_with(node, vec![map], NOW_MS)
                .await
                .unwrap();

            assert_eq!(books.len(), usize::from(served));
            assert_eq!(
                overridden
                    .lock()
                    .unwrap()
                    .contains(&desk_cell(1)),
                served
            );
            if served {
                assert_eq!(
                    state_for(&books, &listing)
                        .side_until(SwapDirection::BaseToQuote)
                        .unwrap()
                        .unix_ms,
                    NEXT_UNTIL_MS
                );
            }
        }

        /// A word stamped with the head block is carried into the next block only where the head
        /// holds it: no landing in the next block writes a stamp of the head block. Where the head
        /// holds an older word, a word that does not carry, or none, the fill in the next block
        /// reads that and refuses, so nothing is served from the answer's word.
        #[rstest]
        #[case::the_head_holds_an_older_word(Some((ETHEREUM_BLOCK - 5, false)))]
        #[case::the_head_holds_the_word_not_carrying(Some((ETHEREUM_BLOCK, false)))]
        #[case::the_pair_never_landed(None)]
        #[tokio::test]
        async fn a_carried_word_the_head_does_not_hold_is_not_served(
            #[case] landed: Option<(u64, bool)>,
        ) {
            let listing = FakeListing { carry: true, landed, ..FakeListing::ethereum(1) };
            let map = state_map_of(
                ETHEREUM_BLOCK + 1,
                ETHEREUM_SLOT,
                &[("desk-1".to_string(), 1, 0, quote_word(ETHEREUM_BLOCK, 0, true, false))],
            );

            let books = ethereum_books(vec![listing], vec![map]).await;

            assert!(books.is_empty());
        }

        /// A map for a block already made, or for one past the node's next, serves nothing.
        #[rstest]
        #[case::for_the_latest_block(ETHEREUM_BLOCK)]
        #[case::for_a_block_already_made(ETHEREUM_BLOCK - 1)]
        #[case::past_the_next_block(ETHEREUM_BLOCK + 2)]
        #[tokio::test]
        async fn a_map_not_for_the_next_block_serves_nothing(#[case] number: u64) {
            let listing = FakeListing { landed: Some((number, false)), ..FakeListing::ethereum(1) };

            let books = ethereum_books(
                vec![listing],
                vec![state_map(number, ETHEREUM_SLOT, &[(1, false)])],
            )
            .await;

            assert!(books.is_empty());
        }

        /// Of several URLs' maps, the one for the next block is read whichever URL answers it, and
        /// a map for the latest block is not.
        #[rstest]
        #[case::first(true)]
        #[case::last(false)]
        #[tokio::test]
        async fn the_map_for_the_next_block_is_read_whichever_url_answers_it(
            #[case] newest_first: bool,
        ) {
            let listing = FakeListing::ethereum(1);
            let older = state_map(ETHEREUM_BLOCK, ETHEREUM_SLOT - 1, &[]);
            let maps = if newest_first {
                vec![next_map(&[(1, false)]), older]
            } else {
                vec![older, next_map(&[(1, false)])]
            };

            let books = ethereum_books(vec![listing.clone()], maps).await;

            assert_eq!(books.len(), 1);
            state_for(&books, &listing);
        }

        /// Where the listing and the maker's word both carry, the word fills in the block after
        /// too: each side is sampled there under the same map, quotes the least of the two
        /// blocks, and quotes until the later block's time less the allowance. Where the word does
        /// not carry, or the listing's fence is NONE, the side is read for the next block only, and
        /// quotes until 11 s past it.
        #[rstest]
        #[case::both_carry(true, true, FENCE_WORD, true)]
        #[case::the_word_does_not(true, false, FENCE_WORD, false)]
        #[case::the_listing_does_not(false, true, FENCE_WORD, false)]
        #[case::no_fence(true, true, FENCE_NONE, false)]
        #[tokio::test]
        async fn a_carrying_listing_is_sampled_through_the_block_after(
            #[case] listing_carries: bool,
            #[case] word_carries: bool,
            #[case] fence: u64,
            #[case] lives_on: bool,
        ) {
            // The bid drifts 1 ppm a second: it quotes less in the block after, and still fills
            // its least size there.
            let listing = FakeListing {
                carry: listing_carries,
                fence,
                aging: FakeAging { bid_drift: 1, ..FakeAging::default() },
                ..FakeListing::ethereum(1)
            };

            let books =
                ethereum_books(vec![listing.clone()], vec![next_map(&[(1, word_carries)])]).await;

            let state = state_for(&books, &listing);
            let bid = samples(state, SwapDirection::BaseToQuote);
            let last = if lives_on { ETHEREUM_NEXT_TIME + SLOT_SECS } else { ETHEREUM_NEXT_TIME };
            assert_eq!(bid, door_quotes(&listing, &bid, true, last));
            assert_eq!(
                state
                    .side_until(SwapDirection::BaseToQuote)
                    .unwrap()
                    .unix_ms,
                if lives_on { last * 1000 + 1 - 1000 } else { NEXT_UNTIL_MS }
            );
        }

        /// A listing whose fence is NONE never lets its maker's word carry, so the poll does not
        /// ask its doors about the block after, whatever its carry bits say.
        #[tokio::test]
        async fn a_listing_without_a_fence_is_not_asked_about_the_block_after() {
            let mut calls = Vec::new();
            for carry in [false, true] {
                let listing = FakeListing { carry, fence: FENCE_NONE, ..FakeListing::ethereum(1) };
                let node = FakeNode::ethereum(vec![listing.clone()]);
                let counted = Arc::clone(&node.eth_calls);

                let books = fetch_with(node, vec![next_map(&[(1, carry)])], NOW_MS)
                    .await
                    .unwrap();

                state_for(&books, &listing);
                calls.push(counted.load(Ordering::SeqCst));
            }
            assert_eq!(calls[0], calls[1]);
        }

        /// A node that ignores or refuses the next block's overrides cannot show any quote on
        /// Ethereum: the poll fails.
        #[rstest]
        #[case::ignored(Overrides::Ignored)]
        #[case::refused(Overrides::Refused)]
        #[tokio::test]
        async fn a_node_without_the_next_blocks_overrides_fails_the_poll(
            #[case] overrides: Overrides,
        ) {
            let mut node = FakeNode::ethereum(vec![FakeListing::ethereum(1)]);
            node.overrides = overrides;

            let error = fetch_with(node, vec![next_map(&[(1, false)])], NOW_MS)
                .await
                .unwrap_err();

            assert!(matches!(error, FeedError::Connection(_)), "{error}");
        }

        /// A front on Ethereum reads the block's second; one on another clock ends the feed.
        #[tokio::test]
        async fn a_front_on_another_clock_ends_the_feed() {
            let mut node = FakeNode::ethereum(vec![FakeListing::ethereum(1)]);
            node.clock = FakeClock::base_time(0);

            let error = fetch_with(node, vec![next_map(&[(1, false)])], NOW_MS)
                .await
                .unwrap_err();

            assert!(matches!(error, FeedError::Fatal(_)), "{error}");
        }

        /// A map whose block's time is more than four seconds behind the wall clock fails the
        /// poll as a lagging read.
        #[tokio::test]
        async fn a_map_past_its_block_fails_the_poll() {
            let late = (ETHEREUM_NEXT_TIME + 5) * 1000;

            let error = fetch_with(
                FakeNode::ethereum(vec![FakeListing::ethereum(1)]),
                vec![next_map(&[(1, false)])],
                late,
            )
            .await
            .unwrap_err();

            assert!(error.to_string().contains("behind"), "{error}");
        }

        /// A poll whose state URLs all fail fails, without the URLs, which may carry a key.
        #[tokio::test]
        async fn a_poll_whose_state_urls_fail_does_not_report_them() {
            let node = FakeNode::ethereum(vec![FakeListing::ethereum(1)])
                .spawn()
                .await;
            let source = ethereum_source(
                &node.url(),
                vec!["http://127.0.0.1:1/secret_key".to_string()],
                NOW_MS,
            );

            let error = source.fetch().await.unwrap_err();

            assert!(matches!(error, FeedError::Connection(_)), "{error}");
            assert!(!error.to_string().contains("secret_key"), "{error}");
        }

        /// A URL may carry a key in its query or its userinfo: neither the node's nor a state
        /// URL's reaches the poll's error, which the feed logs, or any log line at any level,
        /// whether the node fails, a state URL fails beside one that answers, or every state URL
        /// fails.
        #[rstest]
        #[case::the_node_fails(false, true)]
        #[case::one_state_url_fails(true, true)]
        #[case::every_state_url_fails(true, false)]
        #[tokio::test]
        async fn no_key_in_a_url_reaches_an_error_or_a_log(
            #[case] node_answers: bool,
            #[case] one_url_answers: bool,
        ) {
            let logs = Logs::default();
            let writer = logs.clone();
            let _logging = tracing::subscriber::set_default(
                tracing_subscriber::fmt()
                    .with_max_level(tracing::Level::TRACE)
                    .with_ansi(false)
                    .with_writer(move || writer.clone())
                    .finish(),
            );
            let node = FakeNode::ethereum(vec![FakeListing::ethereum(1)])
                .spawn()
                .await;
            let answering = spawn_state_server(next_map(&[(1, false)])).await;
            let keyed = |url: &str, name: &str| {
                let mut url = Url::parse(url).unwrap();
                url.set_username(&format!("{name}_user_key"))
                    .unwrap();
                url.set_password(Some(&format!("{name}_password_key")))
                    .unwrap();
                url.set_query(Some(&format!("apikey={name}_query_key")));
                url.to_string()
            };
            let node_url = keyed(
                &if node_answers { node.url() } else { "http://127.0.0.1:1/".to_string() },
                "node",
            );
            let mut state_urls = vec![keyed("http://127.0.0.1:1/v1/1/state", "state")];
            if one_url_answers {
                state_urls.push(answering.url());
            }
            let source = ethereum_source(&node_url, state_urls, NOW_MS);

            let polled = source.fetch().await;

            let error = polled
                .as_ref()
                .err()
                .map(ToString::to_string)
                .unwrap_or_default();
            assert_eq!(polled.is_ok(), node_answers && one_url_answers, "{error}");
            let logged = String::from_utf8(logs.0.lock().unwrap().clone()).unwrap();
            assert!(logged.contains("state map not read"), "{logged}");
            for key in ["user_key", "password_key", "query_key"] {
                assert!(!error.contains(key), "{key} in the error: {error}");
                assert!(!logged.contains(key), "{key} in the logs: {logged}");
            }
        }

        /// A feed given no approved desk, nor a list of them, serves nothing, and says so once,
        /// when it is built.
        #[rstest]
        #[case::none(EfficientPropFeedBuilder::without_approved_desks_url, 1)]
        #[case::a_desk(
            |builder: EfficientPropFeedBuilder| {
                builder
                    .without_approved_desks_url()
                    .with_approved_desks(cells([1]))
            },
            0
        )]
        #[case::the_default_list(|builder| builder, 0)]
        fn a_feed_given_no_approved_desk_says_so_when_built(
            #[case] approve: fn(EfficientPropFeedBuilder) -> EfficientPropFeedBuilder,
            #[case] warnings: usize,
        ) {
            let logs = Logs::default();
            let writer = logs.clone();
            let _logging = tracing::subscriber::set_default(
                tracing_subscriber::fmt()
                    .with_max_level(tracing::Level::WARN)
                    .with_ansi(false)
                    .with_writer(move || writer.clone())
                    .finish(),
            );

            approve(EfficientPropFeedBuilder::new(book_config(), "http://node".into()))
                .build()
                .unwrap();

            let logged = String::from_utf8(logs.0.lock().unwrap().clone()).unwrap();
            assert_eq!(
                logged
                    .matches("given no approved desk")
                    .count(),
                warnings,
                "{logged}"
            );
        }

        /// An approved address that is the desk contract of no desk the front has given has no
        /// listing to find. It is logged once, by its address, and every other approved desk is
        /// served.
        #[tokio::test]
        async fn an_approved_address_of_no_desk_is_logged_once_and_the_others_are_served() {
            let logs = Logs::default();
            let writer = logs.clone();
            let _logging = tracing::subscriber::set_default(
                tracing_subscriber::fmt()
                    .with_max_level(tracing::Level::WARN)
                    .with_ansi(false)
                    .with_writer(move || writer.clone())
                    .finish(),
            );
            let nobodys = Address::repeat_byte(0x77);
            let mut desks = cells([1]);
            desks.push(bytes(nobodys));
            let node = FakeNode::new(vec![FakeListing::weth_usdc(1)])
                .spawn()
                .await;
            let source = unpolled(&node.url(), desks);

            assert_eq!(after_polls(&source, 5).await, ids([1]));

            let logged = String::from_utf8(logs.0.lock().unwrap().clone()).unwrap();
            assert_eq!(
                logged
                    .matches(&nobodys.to_string())
                    .count(),
                1,
                "{logged}"
            );
        }

        /// A source of `chain` over a node whose listings 1 and 2 are of two pools, each pool's
        /// doors given a second to answer.
        async fn two_pools(chain: Chain) -> (Arc<Mutex<FakeNode>>, EfficientPropBookSource) {
            let on_ethereum = chain == Chain::Ethereum;
            let node = Arc::new(Mutex::new(if on_ethereum {
                FakeNode::ethereum(vec![FakeListing::ethereum(1), FakeListing::ethereum(2)])
            } else {
                FakeNode::new(vec![FakeListing::weth_usdc(1), FakeListing::weth_usdc(2)])
            }));
            let url = FakeNode::spawn_shared(Arc::clone(&node))
                .await
                .url();
            let mut source = if on_ethereum {
                let state = spawn_state_server(next_map(&[(1, false), (2, false)])).await;
                ethereum_source(&url, vec![state.url()], NOW_MS)
            } else {
                super::source(&url, book_config(), NODE_TIMESTAMP * 1000)
            };
            source.reader.pool_timeout = Duration::from_secs(1);
            (node, source)
        }

        /// The listings whose books one poll of `source` publishes.
        async fn polled(source: &EfficientPropBookSource) -> BTreeSet<String> {
            let snapshot = tokio::time::timeout(Duration::from_secs(30), source.fetch())
                .await
                .expect("a poll waits for no door that hangs")
                .unwrap();
            snapshot.books.keys().cloned().collect()
        }

        /// A pool whose doors the node hangs on, as where its price feed burns gas, costs a poll
        /// its own listing alone, which the log names, and is asked again on the next poll.
        #[rstest]
        #[case::base(Chain::Base)]
        #[case::ethereum(Chain::Ethereum)]
        #[tokio::test]
        async fn a_pool_slow_to_quote_leaves_the_other_pools_book_served(#[case] chain: Chain) {
            let logs = Logs::default();
            let _logging = logs.warnings();
            let (node, source) = two_pools(chain).await;
            node.lock().unwrap().hung_doors = vec![2];

            assert_eq!(polled(&source).await, ids([1]));
            node.lock().unwrap().hung_doors.clear();
            assert_eq!(polled(&source).await, ids([1, 2]));

            let logged = String::from_utf8(logs.0.lock().unwrap().clone()).unwrap();
            let left_out: Vec<_> = logged
                .lines()
                .filter(|line| line.contains("leaving out the listings of a pool"))
                .collect();
            assert_eq!(left_out.len(), 1, "{logged}");
            assert!(left_out[0].contains("listings=[2]"), "{logged}");
        }

        /// A pool whose doors ran out of their time on two polls in a row is left out of the polls
        /// after them, which do not wait for it, until its pause ends.
        #[rstest]
        #[case::base(Chain::Base)]
        #[case::ethereum(Chain::Ethereum)]
        #[tokio::test]
        async fn a_pool_slow_twice_in_a_row_is_left_out_for_a_pause(#[case] chain: Chain) {
            let (node, source) = two_pools(chain).await;
            node.lock().unwrap().hung_doors = vec![2];
            for _ in 0..2 {
                assert_eq!(polled(&source).await, ids([1]));
            }
            node.lock().unwrap().hung_doors.clear();

            assert_eq!(polled(&source).await, ids([1]));
            source.reader.end_pauses();
            assert_eq!(polled(&source).await, ids([1, 2]));
        }

        /// Listings that borrow are read each on its own, those of one pool too: one slow to quote
        /// costs itself alone, and is left out for a pause from the second time in a row.
        #[rstest]
        #[case::base(Chain::Base)]
        #[case::ethereum(Chain::Ethereum)]
        #[tokio::test]
        async fn a_borrowing_listing_slow_to_quote_leaves_its_pools_others_served(
            #[case] chain: Chain,
        ) {
            let (node, source) = two_pools(chain).await;
            {
                let mut node = node.lock().unwrap();
                for listing in &mut node.listings {
                    listing.pool = own_pool(1);
                    listing.credit_mode = 2;
                }
                node.hung_doors = vec![2];
            }
            for _ in 0..2 {
                assert_eq!(polled(&source).await, ids([1]));
            }
            node.lock().unwrap().hung_doors.clear();

            assert_eq!(polled(&source).await, ids([1]));
            source.reader.end_pauses();
            assert_eq!(polled(&source).await, ids([1, 2]));
        }

        /// A pool slow on two polls with one it answered between them is slow for the first time on
        /// each: it is not left out for a pause.
        #[tokio::test]
        async fn a_pool_slow_again_once_it_answered_is_not_left_out_for_a_pause() {
            let (node, source) = two_pools(Chain::Base).await;
            for _ in 0..2 {
                node.lock().unwrap().hung_doors = vec![2];
                assert_eq!(polled(&source).await, ids([1]));
                node.lock().unwrap().hung_doors.clear();
                assert_eq!(polled(&source).await, ids([1, 2]));
            }
        }

        /// A pool whose doors' request the node refuses at once, as a rate limit does, holds up no
        /// other: it costs each such poll its own listing alone, and is asked again on the next.
        #[rstest]
        #[case::base(Chain::Base)]
        #[case::ethereum(Chain::Ethereum)]
        #[tokio::test]
        async fn a_pool_the_node_refuses_is_asked_again_on_every_poll(#[case] chain: Chain) {
            let (node, source) = two_pools(chain).await;
            node.lock().unwrap().refused_doors = vec![2];
            for _ in 0..3 {
                assert_eq!(polled(&source).await, ids([1]));
            }
            node.lock()
                .unwrap()
                .refused_doors
                .clear();

            assert_eq!(polled(&source).await, ids([1, 2]));
        }

        /// A pool left out of one poll after another is warned of as it is first left out and,
        /// where it is slow, as it is first paused, and not again where its doors were read in
        /// between.
        #[rstest]
        #[case::refused(|node: &mut FakeNode| node.refused_doors = vec![2], 1)]
        #[case::slow(|node: &mut FakeNode| node.hung_doors = vec![2], 2)]
        #[tokio::test]
        async fn a_pool_left_out_of_every_poll_is_warned_of_as_that_starts(
            #[case] fail: fn(&mut FakeNode),
            #[case] warnings: usize,
        ) {
            let logs = Logs::default();
            let _logging = logs.warnings();
            let (node, source) = two_pools(Chain::Base).await;
            fail(&mut node.lock().unwrap());
            for _ in 0..3 {
                assert_eq!(polled(&source).await, ids([1]));
                source.reader.end_pauses();
            }

            {
                let mut node = node.lock().unwrap();
                node.refused_doors.clear();
                node.hung_doors.clear();
            }
            assert_eq!(polled(&source).await, ids([1, 2]));
            fail(&mut node.lock().unwrap());
            assert_eq!(polled(&source).await, ids([1]));

            assert_eq!(logs.count("leaving out"), warnings);
        }

        /// While a pool is left out for its pause, the others' reads are kept: a poll that finds
        /// nothing changed asks no door.
        #[tokio::test]
        async fn a_pool_left_out_for_a_pause_leaves_the_others_reads_kept() {
            let (node, source) = two_pools(Chain::Ethereum).await;
            node.lock().unwrap().hung_doors = vec![2];
            for _ in 0..3 {
                assert_eq!(polled(&source).await, ids([1]));
            }
            let door_quotes = || {
                node.lock()
                    .unwrap()
                    .door_quotes
                    .load(Ordering::SeqCst)
            };
            let asked = door_quotes();

            assert_eq!(polled(&source).await, ids([1]));

            assert_eq!(door_quotes(), asked);
        }

        /// A pool the node refuses, asked without the other the feed knows, the next block's state
        /// holding no update of that one, costs the poll its own listing alone: the poll serves
        /// nothing and does not fail, so the feed does not back off from the other's next update.
        /// Nothing is kept of it, and the next poll asks the pool again.
        #[test]
        fn a_pool_refused_alone_does_not_fail_the_poll_where_the_feed_knows_others() {
            let counter = counted(async {
                let listings = [1, 2].map(FakeListing::ethereum);
                let node =
                    FakeNode { refused_doors: vec![2], ..FakeNode::ethereum(listings.to_vec()) };
                let alone = Polled::new(node, next_map(&[(2, false)])).await;
                for _ in 0..2 {
                    assert!(polled(&alone.source).await.is_empty());
                }
                alone
                    .node
                    .lock()
                    .unwrap()
                    .refused_doors
                    .clear();

                assert_eq!(polled(&alone.source).await, ids([2]));
            });

            assert_eq!(counter(telemetry::READS_NOT_KEPT, Some(("reason", "unanswered"))), 2);
        }

        /// Slow pools asked without the others, the next block's state holding no update of those,
        /// are given the time they have beside them: while a poll waits, the others' updates go
        /// unseen. They are held slow the same way, so the poll after the second serves the others
        /// and does not wait.
        #[rstest]
        #[case::one_slow_pool(vec![2], ids([1, 3]))]
        #[case::two_slow_pools(vec![2, 3], ids([1]))]
        #[tokio::test]
        async fn slow_pools_asked_alone_are_given_no_longer_where_the_feed_knows_others(
            #[case] slow: Vec<u32>,
            #[case] others: BTreeSet<String>,
        ) {
            let logs = Logs::default();
            let _logging = logs.warnings();
            let updates: Vec<_> = slow
                .iter()
                .map(|&desk| (desk, false))
                .collect();
            let listings = [1, 2, 3].map(FakeListing::ethereum);
            let node = FakeNode { hung_doors: slow, ..FakeNode::ethereum(listings.to_vec()) };
            let mut alone = Polled::new(node, next_map(&updates)).await;
            alone.source.reader.pool_timeout = Duration::from_secs(1);
            for _ in 0..2 {
                assert!(polled(&alone.source).await.is_empty());
            }
            let logged = String::from_utf8(logs.0.lock().unwrap().clone()).unwrap();
            assert_eq!(
                logged
                    .matches("did not answer within 1s")
                    .count(),
                updates.len(),
                "{logged}"
            );
            *alone.map.lock().unwrap() = next_map(&[(1, false), (2, false), (3, false)]);
            let started = std::time::Instant::now();

            assert_eq!(polled(&alone.source).await, others);

            assert!(started.elapsed() < Duration::from_secs(1), "{:?}", started.elapsed());
        }

        /// A poll cut at its request timeout is counted as failed, though it never ends.
        #[test]
        fn a_poll_cut_at_its_timeout_is_counted_as_failed() {
            let counter = counted(async {
                let (node, source) = two_pools(Chain::Base).await;
                node.lock().unwrap().hung_doors = vec![1, 2];

                let cut = tokio::time::timeout(Duration::from_millis(50), source.fetch()).await;

                assert!(cut.is_err());
            });

            assert_eq!(counter(telemetry::POLLS, Some(("outcome", "failed"))), 1);
        }

        /// Where every pool's doors hang, no pool is at fault: the poll fails, and the next asks
        /// them all again.
        #[tokio::test]
        async fn a_node_slow_on_every_pool_fails_the_poll_and_leaves_none_out() {
            let (node, source) = two_pools(Chain::Base).await;
            node.lock().unwrap().hung_doors = vec![1, 2];
            for _ in 0..2 {
                let error = source.fetch().await.unwrap_err();
                assert!(matches!(error, FeedError::Connection(_)), "{error}");
            }
            node.lock().unwrap().hung_doors.clear();

            assert_eq!(polled(&source).await, ids([1, 2]));
        }

        /// A pool left out for its pause is none a poll could have asked: where every other pool's
        /// doors hang, no pool is at fault, and the next poll asks those again.
        #[tokio::test]
        async fn a_node_slow_on_every_pool_beside_one_left_out_leaves_no_other_out() {
            let (node, source) = two_pools(Chain::Base).await;
            {
                let mut node = node.lock().unwrap();
                node.listings
                    .push(FakeListing::weth_usdc(3));
                node.hung_doors = vec![3];
            }
            for _ in 0..2 {
                assert_eq!(polled(&source).await, ids([1, 2]));
            }
            node.lock().unwrap().hung_doors = vec![1, 2];
            for _ in 0..2 {
                let error = source.fetch().await.unwrap_err();
                assert!(matches!(error, FeedError::Connection(_)), "{error}");
            }
            node.lock().unwrap().hung_doors.clear();

            assert_eq!(polled(&source).await, ids([1, 2]));
        }

        /// Where what a poll reads before the pools' doors took most of its time, a pool that hangs
        /// is cut while the poll still has time for the other pools' books. It did not have its
        /// whole time, so it is not left out for a pause: the next poll asks it again.
        #[rstest]
        #[case::base(Chain::Base)]
        #[case::ethereum(Chain::Ethereum)]
        #[tokio::test]
        async fn a_pool_is_cut_before_the_poll_is_and_asked_again(#[case] chain: Chain) {
            let (node, mut source) = two_pools(chain).await;
            source.reader.pool_timeout = Duration::from_secs(3);
            source.reader.pools_within = Duration::from_secs(1);
            node.lock().unwrap().hung_doors = vec![2];
            for _ in 0..2 {
                assert_eq!(polled(&source).await, ids([1]));
            }
            node.lock().unwrap().hung_doors.clear();

            assert_eq!(polled(&source).await, ids([1, 2]));
        }

        /// A pool's doors are given half a poll's time, and on BNB Chain no more than half a
        /// block, past which the other pools' quotes have little life left. The last pool's answer
        /// before nine tenths of the poll's time are over.
        #[rstest]
        #[case::base(Chain::Base, 1_000, 1_800)]
        #[case::ethereum(Chain::Ethereum, 1_000, 1_800)]
        #[case::bnb(Chain::Bsc, 225, 720)]
        fn a_pools_doors_are_given_half_a_poll_or_half_a_bnb_block(
            #[case] chain: Chain,
            #[case] given_ms: u64,
            #[case] within_ms: u64,
        ) {
            let config = BookFeedConfig { chain, ..book_config() };
            let state_urls = ["https://state".to_string()]
                .into_iter()
                .filter(|_| chain != Chain::Base);

            let source = next_block_builder(config, "http://node", state_urls)
                .build()
                .unwrap()
                .source;

            assert_eq!(source.reader.pool_timeout, Duration::from_millis(given_ms));
            assert_eq!(source.reader.pools_within, Duration::from_millis(within_ms));
        }

        /// On Ethereum and BNB Chain the feed needs a state URL that is one; on storage chains
        /// (Base, Arbitrum, Robinhood) none is taken; other chains are refused.
        #[rstest]
        #[case::ethereum_without_a_state_url(Chain::Ethereum, &[], "needs a state URL")]
        #[case::ethereum_with_a_state_url_that_is_not_one(
            Chain::Ethereum,
            &["state"],
            "state URL 1 is not one"
        )]
        #[case::base_with_a_state_url(Chain::Base, &["https://state"], "state URLs are read on")]
        #[case::arbitrum_with_a_state_url(
            Chain::Arbitrum,
            &["https://state"],
            "state URLs are read on"
        )]
        #[case::robinhood_with_a_state_url(
            Chain::Robinhood,
            &["https://state"],
            "state URLs are read on"
        )]
        #[case::another_chain(Chain::Polygon, &[], "listing doors are served on")]
        fn the_builder_refuses_a_chain_and_state_urls_that_do_not_fit(
            #[case] chain: Chain,
            #[case] urls: &[&str],
            #[case] reason: &str,
        ) {
            let config = BookFeedConfig { chain, ..book_config() };
            let builder = EfficientPropFeedBuilder::new(config, "http://node".to_string())
                .state_urls(urls.iter().map(ToString::to_string));

            assert_refused(builder, reason);
        }

        /// Every listing is sent direct unless the builder is told otherwise. Each book carries its
        /// path's protocol system, in its id too, and names what its call adds to a gas limit:
        /// twice as much on a credit listing sent through the router, whose quote of the door runs
        /// the listing's route once more. Its swaps are charged the door's own figure on either
        /// path, as the estimator adds the router's; a credit listing's fills cost one of several
        /// figures, so its book names none.
        #[rstest]
        #[case::by_default(|builder| builder, false)]
        #[case::with_the_router(EfficientPropFeedBuilder::with_fallback_router, true)]
        #[tokio::test]
        async fn an_ethereum_feed_sends_its_listings_direct_unless_told_to_use_the_router(
            #[case] path: fn(EfficientPropFeedBuilder) -> EfficientPropFeedBuilder,
            #[case] through_the_router: bool,
        ) {
            let node =
                FakeNode::ethereum(vec![FakeListing::ethereum(1), FakeListing::ethereum_credit(2)])
                    .spawn()
                    .await;
            let state = spawn_state_server(next_map(&[(1, false), (2, false)])).await;
            let builder = next_block_builder(ethereum_config(), &node.url(), [state.url()]);

            let books = source_at(path(builder), NOW_MS)
                .fetch()
                .await
                .unwrap()
                .books;

            assert_eq!(books.len(), 2);
            let (system, credit_limit) = if through_the_router {
                (FALLBACK_PROTOCOL_SYSTEM, 5_000_000)
            } else {
                (PROTOCOL_SYSTEM, 2_500_000)
            };
            for (listing, expected, limit, charge) in
                [(1, Some(91_000), 550_000, 91_000u64), (2, None, credit_limit, 110_000)]
            {
                let id = component_id(
                    system,
                    &bytes(weth_address()),
                    &bytes(usdc_address()),
                    &bytes(door_of(listing)),
                );
                let book = books
                    .get(&id.to_string())
                    .unwrap_or_else(|| panic!("listing {listing} is not published as {system}"));
                assert_eq!(book.component.protocol_system, system);
                let state = book
                    .state
                    .as_any()
                    .downcast_ref::<EfficientPropState>()
                    .unwrap();
                assert_eq!(state.through_fallback, through_the_router);
                assert_eq!(least_charges(state), [charge; 2].map(BigUint::from), "{listing}");
                assert_names_gas(book, expected, limit);
            }
        }

        /// A listing whose pool can take two lender steps at Venus names 5,650,000, and twice that
        /// through the fallback router.
        #[rstest]
        #[case::sent_direct(|builder| builder, PROTOCOL_SYSTEM, 5_650_000)]
        #[case::through_the_router(
            EfficientPropFeedBuilder::with_fallback_router,
            FALLBACK_PROTOCOL_SYSTEM,
            11_300_000
        )]
        #[tokio::test]
        async fn a_listing_that_can_take_two_steps_names_their_limit(
            #[case] path: fn(EfficientPropFeedBuilder) -> EfficientPropFeedBuilder,
            #[case] system: &str,
            #[case] limit: u64,
        ) {
            let mut steps = FakeSideSteps::second_step_off(2);
            steps.capability.two_way_cross = true;
            let listing = FakeListing {
                lenders: vec![
                    FakeLender::of(2),
                    FakeLender { tokens: (1, 0), pair: 1, ..FakeLender::of(2) },
                ],
                swap_steps: Some((steps.clone(), steps)),
                ..FakeListing::ethereum_credit(1)
            };
            let node = FakeNode::ethereum(vec![listing])
                .spawn()
                .await;
            let state = spawn_state_server(next_map(&[(1, false)])).await;
            let builder = next_block_builder(ethereum_config(), &node.url(), [state.url()]);

            let books = source_at(path(builder), NOW_MS)
                .fetch()
                .await
                .unwrap()
                .books;

            assert_eq!(books.len(), 1);
            let book = books.values().next().unwrap();
            assert_eq!(book.component.protocol_system, system);
            assert_names_gas(book, None, limit);
        }

        /// A lender that lends each token of a pair.
        fn both_ways() -> Vec<FakeLender> {
            vec![FakeLender::of(0), FakeLender { tokens: (1, 0), pair: 1, ..FakeLender::of(0) }]
        }

        /// An ask that borrows past 300 USDC, as [`credit_on`]'s bid does past 0.1 WETH.
        fn borrowed_ask() -> FakeSide {
            let custody_most = U256::from(300_000_000u64);
            FakeSide {
                credit_route: Some((custody_most, U256::from(900_000_000_000_000_000u64))),
                custody_most: Some(custody_most),
                ..FakeSide::weth_ask()
            }
        }

        /// A source over a node of `chain` whose listings 1 and 2 are of one pool with two lenders,
        /// which they borrow from where `borrow`, each then given a second to answer.
        async fn two_of_a_pool(
            chain: Chain,
            borrow: bool,
        ) -> (Arc<Mutex<FakeNode>>, EfficientPropBookSource) {
            let borrowing = |id: u32, listing: FakeListing| {
                let credit = credit_on(id, both_ways());
                FakeListing {
                    pool: own_pool(1),
                    credit_mode: if borrow { credit.credit_mode } else { 0 },
                    bid: credit.bid,
                    ask: borrowed_ask(),
                    lenders: credit.lenders,
                    ..listing
                }
            };
            let on = |make: fn(u32) -> FakeListing| {
                [1, 2]
                    .map(|id| borrowing(id, make(id)))
                    .to_vec()
            };
            let node = Arc::new(Mutex::new(if chain == Chain::Base {
                FakeNode::new(on(FakeListing::weth_usdc))
            } else if chain == Chain::Bsc {
                FakeNode::bnb(on(FakeListing::ethereum))
            } else {
                FakeNode::ethereum(on(FakeListing::ethereum))
            }));
            let url = FakeNode::spawn_shared(Arc::clone(&node))
                .await
                .url();
            let mut source = if chain == Chain::Base {
                super::source(&url, book_config(), NODE_TIMESTAMP * 1000)
            } else {
                let mut map = next_map(&[(1, false), (2, false)]);
                let mut now_ms = NOW_MS;
                if chain == Chain::Bsc {
                    map.as_object_mut()
                        .unwrap()
                        .remove("slot");
                    now_ms = ETHEREUM_NEXT_TIME * 1000 + BNB_HEAD_SUB_MS + 50;
                }
                let state = spawn_state_server(map).await;
                let config = BookFeedConfig { chain, ..book_config() };
                source_at(next_block_builder(config, &url, [state.url()]), now_ms)
            };
            source.reader.pool_timeout = Duration::from_secs(1);
            (node, source)
        }

        /// The calls that run a listing's lenders go out several requests at once, none larger than
        /// a node answers in the time the listing has: one `eth_call` of 24 calls each on BNB
        /// Chain, where that is 225 ms, and two of 48 elsewhere, where it is a second by default.
        /// How large is chosen by the gas measured in the dearest `eth_call`: see
        /// [`Cadence::lender_parts`]. More in one request makes the quotes late, since a node runs
        /// its `eth_call`s one after the other. A listing that doesn't borrow asks each round in
        /// one request.
        #[rstest]
        #[case::base(Chain::Base, 48, 2)]
        #[case::ethereum(Chain::Ethereum, 48, 2)]
        #[case::bnb(Chain::Bsc, 24, 1)]
        #[tokio::test]
        async fn no_request_that_runs_lenders_is_larger_than_its_time_allows(
            #[case] chain: Chain,
            #[case] calls: usize,
            #[case] per_request: usize,
        ) {
            let (node, source) = two_of_a_pool(chain, true).await;
            assert_eq!(polled(&source).await, ids([1, 2]));

            let asked = quote_requests(&node);
            assert_eq!(asked.iter().map(Vec::len).max(), Some(per_request), "{asked:?}");
            assert_eq!(asked.iter().flatten().max(), Some(&calls), "{asked:?}");
            // Each listing is asked how far it reaches and then its sizes.
            assert!(asked.len() > 4, "{asked:?}");

            let (node, source) = two_of_a_pool(chain, false).await;
            assert_eq!(polled(&source).await, ids([1, 2]));

            let asked = quote_requests(&node);
            assert_eq!(asked.len(), 1, "{asked:?}");
        }

        /// How many calls each `eth_call` held of each request that asked `node`'s doors for
        /// quotes.
        fn quote_requests(node: &Mutex<FakeNode>) -> Vec<Vec<usize>> {
            let node = node.lock().unwrap();
            let asked = node.quote_requests.lock().unwrap();
            asked.clone()
        }

        /// One of those requests refused costs its own listing alone, whichever it is: of how far
        /// the listing reaches or of its sizes. On Base the listing is out of that poll. On
        /// Ethereum and BNB Chain, where requests name the head by its hash, it is asked again by
        /// number at once.
        #[rstest]
        #[tokio::test]
        async fn a_refused_part_costs_its_own_listing_alone_for_one_poll(
            #[values(Chain::Base, Chain::Ethereum, Chain::Bsc)] chain: Chain,
            #[values(0, 1, 2)] skip: usize,
        ) {
            let (node, source) = two_of_a_pool(chain, true).await;
            {
                let node = node.lock().unwrap();
                let door = format!("{:x}", node.door_address(2));
                *node.once.lock().unwrap() =
                    Some(Once { holds: vec![door, hex(quoteCall::SELECTOR)], skip, takes: None });
            }

            let served = if chain == Chain::Base { ids([1]) } else { ids([1, 2]) };
            assert_eq!(polled(&source).await, served);
            assert!(node
                .lock()
                .unwrap()
                .once
                .lock()
                .unwrap()
                .is_none());
            assert_eq!(polled(&source).await, ids([1, 2]));
        }

        /// A node that runs the requests it is asked side by side, and those `eth_call`s in one
        /// request one after the other, answers a listing that borrows in its time on BNB Chain:
        /// there all of a round's calls in one request take longer than it has.
        #[tokio::test]
        async fn a_borrowing_listing_is_answered_in_its_time_by_requests_side_by_side() {
            let (node, source) = two_of_a_pool(Chain::Bsc, true).await;
            node.lock().unwrap().call_time = Duration::from_millis(10);

            assert_eq!(polled(&source).await, ids([1, 2]));

            let calls: usize = quote_requests(&node)
                .iter()
                .flatten()
                .sum();
            // One listing's, in a row.
            assert!(calls / 2 * 10 > 1_500, "{calls}");
        }

        /// A source of a listing that borrows and reads a guarded source, beside another pool's,
        /// each given a second to answer, on a front that steps 200 ms. Its lane answers `hold_ms`.
        async fn a_guarded_borrower(
            hold_ms: Option<u64>,
        ) -> (Arc<Mutex<FakeNode>>, EfficientPropBookSource) {
            let mut node = FakeNode::new(Vec::new());
            node.clock = FakeClock::counted(0);
            let guarded = guarded_listing_on(&mut node, 400, hold_ms, 0, (300, 0), 0);
            let credit = credit_on(1, both_ways());
            node.listings = vec![
                FakeListing {
                    credit_mode: credit.credit_mode,
                    bid: credit.bid,
                    bid_out_cap: None,
                    ask: borrowed_ask(),
                    lenders: credit.lenders,
                    ..guarded
                },
                FakeListing { lane_hold_ms: None, ..FakeListing::weth_usdc(2) },
            ];
            let node = Arc::new(Mutex::new(node));
            let url = FakeNode::spawn_shared(Arc::clone(&node))
                .await
                .url();
            let mut source = super::source(&url, book_config(), NODE_TIMESTAMP * 1000);
            source.reader.pool_timeout = Duration::from_secs(1);
            (node, source)
        }

        /// A listing that borrows, on a guarded source, is served where the node has time for the
        /// blocks of its lane's hold, four with the read's and the life's end, and none for the
        /// twelve that the longest a lane holds takes. The lane is asked before the sizes, so no
        /// poll asks more blocks than the hold has.
        #[tokio::test]
        async fn a_guarded_borrower_is_served_where_the_longest_hold_would_take_too_long() {
            let mut asked = Vec::new();
            for hold_ms in [Some(400), None] {
                let (node, source) = a_guarded_borrower(hold_ms).await;
                assert_eq!(polled(&source).await, ids([1, 2]));
                asked.push(
                    node.lock()
                        .unwrap()
                        .calls
                        .load(Ordering::SeqCst),
                );
            }
            // A node that needs 0.7 s for a poll of the hold's blocks.
            let call_time = Duration::from_millis(700) / u32::try_from(asked[0]).unwrap();
            assert!(
                call_time * u32::try_from(asked[1]).unwrap() > Duration::from_millis(1_300),
                "{asked:?}"
            );

            let (node, source) = a_guarded_borrower(Some(400)).await;
            {
                let mut node = node.lock().unwrap();
                node.call_time = call_time;
                node.busy_until = Some(Arc::new(Mutex::new(std::time::Instant::now())));
            }

            for _ in 0..3 {
                assert_eq!(polled(&source).await, ids([1, 2]));
            }
        }

        /// Where the lane's own request fails, the listing is left out of that poll, and the next
        /// asks the lane again: no size is asked at blocks chosen without its hold.
        #[tokio::test]
        async fn a_lane_whose_request_fails_is_asked_again() {
            let (node, source) = a_guarded_borrower(Some(400)).await;
            let reads = {
                let node = node.lock().unwrap();
                let lane = format!("{HOLD_LANE:x}");
                *node.once.lock().unwrap() = Some(Once {
                    holds: vec![lane, hex(HOLD_MSCall::SELECTOR)],
                    skip: 0,
                    takes: None,
                });
                Arc::clone(&node.hold_ms_reads)
            };

            assert_eq!(polled(&source).await, ids([2]));
            assert_eq!(reads.load(Ordering::SeqCst), 0);
            for _ in 0..2 {
                assert_eq!(polled(&source).await, ids([1, 2]));
            }
            assert_eq!(reads.load(Ordering::SeqCst), 1);
        }

        /// The lane's answer is kept where the request beside it, how far the listing reaches, is
        /// refused or late, and where the lane refused: no poll after it asks again.
        #[rstest]
        #[tokio::test]
        async fn a_lanes_answer_outlives_the_request_beside_it(
            #[values(None, Some(Duration::from_secs(3)))] takes: Option<Duration>,
            #[values(Some(400), None)] hold_ms: Option<u64>,
        ) {
            let (node, source) = a_guarded_borrower(hold_ms).await;
            let reads = {
                let node = node.lock().unwrap();
                let door = format!("{:x}", node.door_address(1));
                *node.once.lock().unwrap() =
                    Some(Once { holds: vec![door, hex(quoteCall::SELECTOR)], skip: 0, takes });
                Arc::clone(&node.hold_ms_reads)
            };

            assert_eq!(polled(&source).await, ids([2]));
            assert_eq!(reads.load(Ordering::SeqCst), 1);
            for _ in 0..2 {
                assert_eq!(polled(&source).await, ids([1, 2]));
            }
            assert_eq!(reads.load(Ordering::SeqCst), 1);
        }

        fn hex(selector: [u8; 4]) -> String {
            alloy::primitives::hex::encode(selector)
        }

        /// Every URL a feed asks beside its node is asked under the name its builder was given.
        #[tokio::test]
        async fn the_apis_urls_are_asked_under_the_given_user_agent() {
            async fn asked() -> (String, tokio::task::JoinHandle<String>) {
                let listener = TcpListener::bind("127.0.0.1:0")
                    .await
                    .unwrap();
                let url = format!("http://{}", listener.local_addr().unwrap());
                let request = tokio::spawn(async move {
                    let (mut stream, _) = listener.accept().await.unwrap();
                    let mut head = Vec::new();
                    while !head
                        .windows(4)
                        .any(|end| end == b"\r\n\r\n")
                    {
                        assert_ne!(
                            stream
                                .read_buf(&mut head)
                                .await
                                .unwrap(),
                            0
                        );
                    }
                    String::from_utf8(head)
                        .unwrap()
                        .to_lowercase()
                });
                (url, request)
            }
            let agent = "a-solver/2.1 (+https://solver.example)";
            let ((state, state_asked), (desks, desks_asked)) = (asked().await, asked().await);
            let node = FakeNode::ethereum(vec![FakeListing::ethereum(1)])
                .spawn()
                .await;
            let builder = next_block_builder(ethereum_config(), &node.url(), [state]);
            let mut source = builder
                .user_agent(agent)
                .build()
                .unwrap()
                .source;
            source.clock = Arc::new(|| NOW_MS);
            known(&source);
            // No state URL answers, so the poll ends there, ahead of the desk list.
            assert!(source.fetch().await.is_err());
            let node = FakeNode::new(vec![FakeListing::weth_usdc(1)])
                .spawn()
                .await;
            let builder = feed_builder(book_config(), node.url()).with_approved_desks_url(desks);
            // The list isn't read, and the builder's own desks rule.
            assert!(known_source(builder.user_agent(agent))
                .fetch()
                .await
                .is_ok());

            let asked = async { [state_asked.await.unwrap(), desks_asked.await.unwrap()] };
            for request in tokio::time::timeout(Duration::from_secs(60), asked)
                .await
                .expect("a URL was not asked")
            {
                assert!(request.contains(&format!("user-agent: {agent}\r\n")), "{request}");
            }
        }

        /// A swap its lender pays is charged the router's own quote of the door on top where it
        /// goes through the fallback router: by its step where the pool says it, else by the
        /// lender's least. One the pool's own tokens pay is charged the same on either path.
        #[rstest]
        #[case::a_pool_that_says_no_steps(false, 420_000)]
        #[case::a_first_loan(true, 540_000)]
        #[tokio::test]
        async fn a_loan_through_the_fallback_router_is_charged_its_quote_too(
            #[case] says_steps: bool,
            #[case] direct: u64,
            #[values(false, true)] through_the_router: bool,
        ) {
            let mut listing = FakeListing::ethereum_credit(1);
            if says_steps {
                let steps = |custody: U256| FakeSideSteps {
                    custody_max: custody,
                    own_coins_max: custody,
                    own_lender_read_max: custody,
                    step1: Some(StepDesc {
                        op: StepOp::BorrowFirst,
                        kind: VenueKind::MorphoBlue,
                        venue_id: 0,
                    }),
                    ..FakeSideSteps::second_step_off(1)
                };
                listing.swap_steps = Some((steps(credit_prefix()), steps(U256::MAX)));
            }
            let node = FakeNode::ethereum(vec![listing.clone()])
                .spawn()
                .await;
            let state = spawn_state_server(next_map(&[(1, false)])).await;
            let mut builder = next_block_builder(ethereum_config(), &node.url(), [state.url()]);
            if through_the_router {
                builder = builder.with_fallback_router();
            }

            let books = source_at(builder, NOW_MS)
                .fetch()
                .await
                .unwrap()
                .books;

            let state = books
                .values()
                .next()
                .unwrap()
                .state
                .as_any()
                .downcast_ref::<EfficientPropState>()
                .unwrap();
            let bid = samples(state, SwapDirection::BaseToQuote);
            let gas = |amount| charged(state, SwapDirection::BaseToQuote, amount).unwrap();
            assert_eq!(gas(bid[0].0), BigUint::from(110_000u64));
            let quote = if through_the_router { 150_000 } else { 0 };
            assert_eq!(gas(bid.last().unwrap().0), BigUint::from(direct + quote));
        }

        /// A credit listing whose pool's router is stopped is quoted what the pool holds itself:
        /// the loans past it would revert, which no quote shows.
        #[rstest]
        #[case::running(false)]
        #[case::stopped(true)]
        #[tokio::test]
        async fn a_stop_of_the_router_leaves_the_pools_own_tokens(#[case] router_stopped: bool) {
            let listings = vec![FakeListing::ethereum_credit(1)];
            let node = FakeNode { router_stopped, ..FakeNode::ethereum(listings.clone()) }
                .spawn()
                .await;
            let state = spawn_state_server(next_map(&[(1, false)])).await;
            let builder = next_block_builder(ethereum_config(), &node.url(), [state.url()]);

            let books = source_at(builder, NOW_MS)
                .fetch()
                .await
                .unwrap()
                .books;

            let bid = samples(state_for(&books, &listings[0]), SwapDirection::BaseToQuote);
            assert_eq!(
                bid.iter()
                    .all(|&(size, _)| size <= credit_prefix()),
                router_stopped
            );
        }

        /// The least bid the credit listing's route fills: 0.1 WETH and over.
        fn credit_prefix() -> U256 {
            U256::from(100_000_000_000_000_000u64)
        }

        /// A credit listing is served on Ethereum: its bid quotes the door's own answers in the
        /// next block, the sizes inside custody and those its credit route fills alike, each
        /// charged its path's gas, and nothing between the largest custody size and the smallest
        /// routed one, which pays less, at the route's price, than the pool holds; its ask, all
        /// inside custody, is charged the custody's. The front's plan is
        /// asked beside each quote (the fake front asserts it is asked at no tip, with the door as
        /// the taker).
        #[tokio::test]
        async fn a_credit_listing_is_served_with_its_route_and_each_paths_gas() {
            let listing = FakeListing::ethereum_credit(1);

            let books = ethereum_books(vec![listing.clone()], vec![next_map(&[(1, false)])]).await;

            let state = state_for(&books, &listing);
            let bid = samples(state, SwapDirection::BaseToQuote);
            assert_eq!(bid, door_quotes(&listing, &bid, true, ETHEREUM_NEXT_TIME));
            let (custody, routed): (Vec<_>, Vec<_>) = bid
                .iter()
                .partition(|&&(amount, _)| amount <= credit_prefix());
            let (Some(&(custody_most, _)), Some(&(route_least, _))) =
                (custody.last(), routed.first())
            else {
                panic!("expected both paths in {bid:?}");
            };
            let bid_gas = |amount| charged(state, SwapDirection::BaseToQuote, amount);
            assert_eq!(bid_gas(custody_most).unwrap(), BigUint::from(110_000u64));
            assert_eq!(bid_gas(route_least).unwrap(), BigUint::from(255_000u64));
            assert_eq!(bid_gas(bid.last().unwrap().0).unwrap(), BigUint::from(420_000u64));
            let across = bid_gas(custody_most + U256::from(1u8)).unwrap_err();
            let SimulationError::InvalidInput(_, Some(partial)) = across else {
                panic!("expected the custody's fill handed back, got {across}");
            };
            // 100 parts per million under the custody's most.
            let (handed_back, _) = state
                .side(SwapDirection::BaseToQuote)
                .quote(custody_most - custody_most.div_ceil(U256::from(10_000u64)))
                .unwrap();
            assert!(handed_back < custody.last().unwrap().1);
            assert_eq!(partial.amount, BigUint::from_bytes_be(&handed_back.to_be_bytes::<32>()));
            assert_eq!(partial.gas, BigUint::from(110_000u64), "a custody fill's gas");
            let ask = samples(state, SwapDirection::QuoteToBase);
            assert_eq!(ask, door_quotes(&listing, &ask, false, ETHEREUM_NEXT_TIME));
            assert_eq!(
                charged(state, SwapDirection::QuoteToBase, ask[0].0).unwrap(),
                BigUint::from(110_000u64)
            );
        }

        /// A credit listing's bid whose door reports nothing fillable, its pool holding none of
        /// the quote token and its route filling less than the maker's depth, is still served as
        /// far as its route reaches: the door is asked across the token's scale, the largest size
        /// it answers is 2^-42 of the probe (0.227 WETH; four times that is refused), and the
        /// steps above it are sampled up to the first the door refuses. Every sample is the
        /// door's own answer and is charged the route's gas.
        #[tokio::test]
        async fn a_credit_bid_reporting_nothing_fillable_is_served_as_far_as_its_route_reaches() {
            let most = U256::from(600_000_000_000_000_000u64);
            let bid = FakeSide {
                credit_route: Some((U256::ZERO, U256::from(2_700_000_000u64))),
                custody_most: Some(U256::ZERO),
                max_in: most,
                ..FakeSide::weth_bid()
            };
            let listing = FakeListing { bid, ..FakeListing::ethereum_credit(1) };

            let books = ethereum_books(vec![listing.clone()], vec![next_map(&[(1, false)])]).await;

            let state = state_for(&books, &listing);
            let bid = samples(state, SwapDirection::BaseToQuote);
            assert_eq!(bid, door_quotes(&listing, &bid, true, ETHEREUM_NEXT_TIME));
            let probe = U256::from(10u8).pow(U256::from(30u8));
            let (reach, refused) = (probe >> 42usize, probe >> 40usize);
            let sampled: Vec<_> = bid
                .iter()
                .map(|&(amount, _)| amount)
                .collect();
            assert!(sampled.contains(&reach), "{sampled:?}");
            // The last of the eight steps from the reach to the size refused that the door fills.
            let last = reach + (refused - reach) * U256::from(4u8) / U256::from(8u8);
            assert_eq!(sampled.last(), Some(&last));
            assert!(last <= most && last + (refused - reach) / U256::from(8u8) > most);
            for &(amount, _) in &bid {
                assert_eq!(
                    charged(state, SwapDirection::BaseToQuote, amount).unwrap(),
                    BigUint::from(420_000u64)
                );
            }
        }

        /// A credit listing's ask whose door reports only what its pool's custody fills is also
        /// sampled above that, where its route (a repay and a withdrawal) fills: the door is asked
        /// a 64th above the custody's most, then that step doubled, and the steps from the largest
        /// answered to the first refused. Custody sizes are charged the custody's gas, routed
        /// ones the route's.
        #[tokio::test]
        async fn a_credit_ask_is_sampled_past_its_custody_where_its_route_fills() {
            let custody = U256::from(2_048_000_000u64);
            let most = U256::from(2_100_000_000u64);
            let ask = FakeSide {
                // The route's price, a little under the custody's: a routed size's output still
                // grows past the custody's most.
                credit_route: Some((custody, U256::from(999_000_000_000_000_000u64))),
                custody_most: Some(custody),
                max_in: most,
                ..FakeSide::weth_ask()
            };
            let listing = FakeListing { ask, ..FakeListing::ethereum_credit(1) };

            let books = ethereum_books(vec![listing.clone()], vec![next_map(&[(1, false)])]).await;

            let state = state_for(&books, &listing);
            let ask = samples(state, SwapDirection::QuoteToBase);
            assert_eq!(ask, door_quotes(&listing, &ask, false, ETHEREUM_NEXT_TIME));
            let sampled: Vec<_> = ask
                .iter()
                .map(|&(amount, _)| amount)
                .collect();
            assert!(sampled.contains(&custody), "{sampled:?}");
            // 2,048 + 32 answers, 2,048 + 64 is refused: seven steps of 4 between them, of which
            // 2,084 to 2,100 fill.
            let step = custody >> 6usize;
            assert!(sampled.contains(&(custody + step)), "{sampled:?}");
            assert_eq!(sampled.last(), Some(&most));
            let ask_gas = |amount| charged(state, SwapDirection::QuoteToBase, amount).unwrap();
            assert_eq!(ask_gas(custody), BigUint::from(110_000u64));
            assert_eq!(ask_gas(custody + step), BigUint::from(420_000u64));
            assert_eq!(ask_gas(most), BigUint::from(420_000u64));
        }

        /// A credit listing's ask is served past its custody only in a state where its route
        /// fills there. Where the door refuses every size above the custody's most, the side is its
        /// custody sizes alone, each charged the custody's gas, and nothing is quoted above them.
        #[tokio::test]
        async fn a_credit_ask_refused_past_its_custody_is_served_its_custody_alone() {
            let custody = U256::from(2_048_000_000u64);
            let ask = FakeSide {
                credit_route: None,
                custody_most: Some(custody),
                max_in: custody,
                ..FakeSide::weth_ask()
            };
            let listing = FakeListing { ask, ..FakeListing::ethereum_credit(1) };

            let books = ethereum_books(vec![listing.clone()], vec![next_map(&[(1, false)])]).await;

            let state = state_for(&books, &listing);
            let ask = samples(state, SwapDirection::QuoteToBase);
            assert_eq!(ask, door_quotes(&listing, &ask, false, ETHEREUM_NEXT_TIME));
            assert_eq!(ask.last().map(|&(amount, _)| amount), Some(custody));
            for &(amount, _) in &ask {
                assert_eq!(
                    charged(state, SwapDirection::QuoteToBase, amount).unwrap(),
                    BigUint::from(110_000u64)
                );
            }
            assert!(charged(state, SwapDirection::QuoteToBase, custody + U256::from(1u8)).is_err());
        }

        /// A side whose pool holds none of what it pays routes at every size, whether its door
        /// reports nothing fillable or the whole of what its route reaches. Where its route is not
        /// quoted, here for its pool's Moolah lender, it quotes nothing, and the listing is served
        /// its other side alone.
        #[rstest]
        #[case::its_door_reports_nothing_fillable(Some(U256::ZERO))]
        #[case::its_door_reports_what_its_route_reaches(None)]
        #[tokio::test]
        async fn a_side_its_pool_cannot_pay_quotes_nothing_where_its_route_is_not_quoted(
            #[case] custody_most: Option<U256>,
        ) {
            let bid = FakeSide {
                credit_route: Some((U256::ZERO, U256::from(2_700_000_000u64))),
                custody_most,
                ..FakeSide::weth_bid()
            };
            let listing = FakeListing {
                bid,
                lenders: vec![FakeLender::of(3)],
                ..FakeListing::ethereum_credit(1)
            };

            let books = ethereum_books(vec![listing.clone()], vec![next_map(&[(1, false)])]).await;

            let state = state_for(&books, &listing);
            let bid = samples(state, SwapDirection::BaseToQuote);
            assert!(bid.is_empty(), "{bid:?}");
            assert!(!samples(state, SwapDirection::QuoteToBase).is_empty());
        }

        /// The most USDC [`FakeSide::weth_bid`] pays, and the most WETH [`FakeSide::weth_ask`].
        const MOST_USDC: u64 = 2_990_000_000;
        const MOST_WETH: u64 = 1_000_000_000_000_000_000;

        /// What a pool answers that holds `custody` of a token and keeps `floor` of it idle.
        fn holds(custody: u64, floor: u64) -> Vec<u8> {
            answer(&[word(custody), word(floor)])
        }

        /// A pool whose direct lane is shut fills every size of its listing through its own swap,
        /// which pays from the pool's own tokens before it asks a lender. A size whose output they
        /// cover, over the floor kept idle, is charged that way's figure to the unit, and any
        /// larger one its lender's, whatever the pool holds of the other token. An answer that is
        /// not whole covers nothing. The same goes for Base, whose words stand in storage.
        #[rstest]
        #[case::all_each_side_pays(
            Some(holds(MOST_USDC, 0)), Some(holds(MOST_WETH, 0)), [MOST_USDC, MOST_WETH]
        )]
        #[case::a_unit_less(
            Some(holds(MOST_USDC - 1, 0)), Some(holds(MOST_WETH - 1, 0)),
            [MOST_USDC - 1, MOST_WETH - 1]
        )]
        #[case::half_over_a_floor(
            Some(holds(MOST_USDC, MOST_USDC / 2)), Some(holds(MOST_WETH, MOST_WETH / 2)),
            [MOST_USDC / 2, MOST_WETH / 2]
        )]
        #[case::less_than_the_floor(
            Some(holds(MOST_USDC, u64::MAX)), Some(holds(MOST_WETH, u64::MAX)), [0, 0]
        )]
        #[case::what_the_bid_pays_alone(
            Some(holds(MOST_USDC, 0)), Some(holds(0, 0)), [MOST_USDC, 0]
        )]
        #[case::what_the_ask_pays_alone(
            Some(holds(0, 0)), Some(holds(MOST_WETH, 0)), [0, MOST_WETH]
        )]
        #[case::no_answer(None, None, [0, 0])]
        #[case::an_answer_a_word_short(
            Some(answer(&[word(MOST_USDC)])), Some(answer(&[word(MOST_WETH)])), [0, 0]
        )]
        #[tokio::test]
        async fn a_routed_size_is_charged_by_whether_its_pool_holds_what_it_pays(
            #[case] usdc: Option<Vec<u8>>,
            #[case] weth: Option<Vec<u8>>,
            #[case] covered: [u64; 2],
            #[values((0, None), (2, Some(1_250_000)))] lender: (u8, Option<u64>),
            #[values(0, 1)] base_index: u8,
            #[values(false, true)] next_block: bool,
        ) {
            let mut listing =
                if next_block { FakeListing::ethereum(1) } else { FakeListing::weth_usdc(1) };
            listing.credit_mode = 2;
            listing.base_index = base_index;
            let (kind, lenders_figure) = lender;
            listing.lenders = vec![FakeLender { flags: LENDING, ..FakeLender::of(kind) }];
            listing.pool_answers = vec![
                (PoolView::Custody(1 - base_index), usdc),
                (PoolView::Custody(base_index), weth),
            ];
            for side in [&mut listing.bid, &mut listing.ask] {
                side.credit_route = Some((U256::ZERO, side.price));
            }

            let books = if next_block {
                ethereum_books(vec![listing.clone()], vec![next_map(&[(1, false)])]).await
            } else {
                books(FakeNode::new(vec![listing.clone()])).await
            };

            let state = state_for(&books, &listing);
            let [_, own_route, at_morpho] = credit_gas(
                book_of(&books, &listing)
                    .component
                    .chain,
            );
            let lenders_figure = lenders_figure.unwrap_or(at_morpho);
            for (direction, covered) in [SwapDirection::BaseToQuote, SwapDirection::QuoteToBase]
                .into_iter()
                .zip(covered)
            {
                let sampled = samples(state, direction);
                let between = sampled
                    .windows(2)
                    .map(|pair| (pair[0].0 + pair[1].0) / U256::from(2u8));
                let mut charges = BTreeSet::new();
                for amount in sampled
                    .iter()
                    .map(|&(amount, _)| amount)
                    .chain(between)
                {
                    let (output, _) = state
                        .side(direction)
                        .quote(amount)
                        .unwrap();
                    let figure =
                        if output <= U256::from(covered) { own_route } else { lenders_figure };
                    let charge = charged(state, direction, amount).unwrap();
                    assert_eq!(charge, BigUint::from(figure), "{direction:?} {amount}");
                    charges.insert(charge);
                }
                let most = sampled.last().unwrap().1;
                let split = covered > 0 && U256::from(covered) < most;
                assert_eq!(charges.len(), if split { 2 } else { 1 }, "{direction:?}");
            }
        }

        /// The floor counts in USD and holds for a listing quoted in a USD stablecoin alone, here a
        /// WETH/USDC one worth about 6,000 USD. A WETH/cbBTC listing is served whatever the floor
        /// is, whatever the listing beside it pays for WETH.
        #[rstest]
        #[case::alone(None, 10_000.0, 1)]
        #[case::beside_one_over_the_floor(Some(FakeListing::ethereum(2)), 1.0, 2)]
        #[case::beside_one_under_the_floor(Some(FakeListing::ethereum(2)), 10_000.0, 1)]
        #[case::beside_a_bid_at_a_hundredth_of_the_price(
            Some(FakeListing {
                bid: FakeSide { price: U256::from(29_900_000), ..FakeSide::weth_bid() },
                ask: FakeSide::closed(),
                ..FakeListing::ethereum(2)
            }),
            100.0,
            1
        )]
        #[tokio::test]
        async fn the_floor_holds_for_a_listing_quoted_in_a_usd_stablecoin_alone(
            #[case] beside: Option<FakeListing>,
            #[case] min_tvl_usd: f64,
            #[case] served: usize,
        ) {
            // WETH/cbBTC at 0.03 cbBTC a WETH, 8 decimals.
            let side = |price: u64, per: u64, min_in: u64, max_in: u64| FakeSide {
                price: U256::from(price),
                per: U256::from(per),
                min_in: U256::from(min_in),
                max_in: U256::from(max_in),
                ..FakeSide::weth_bid()
            };
            let weth_cbbtc = FakeListing {
                quote: cbbtc_address(),
                bid: side(
                    3_000_000,
                    1_000_000_000_000_000_000,
                    1_000_000_000_000_000,
                    1_000_000_000_000_000_000,
                ),
                ask: side(1_000_000_000_000_000_000, 3_010_000, 3_000, 3_010_000),
                min_fill: 3_000,
                ..FakeListing::ethereum(1)
            };
            let mut listings = vec![weth_cbbtc.clone()];
            let mut desks = vec![(1, false)];
            if let Some(weth_usdc) = beside {
                listings.push(weth_usdc);
                desks.push((2, false));
            }

            let node = FakeNode::ethereum(listings)
                .spawn()
                .await;
            let state = spawn_state_server(next_map(&desks)).await;
            let mut source = ethereum_source(&node.url(), vec![state.url()], NOW_MS);
            source.assembler.book_config.min_tvl_usd = min_tvl_usd;

            let books = source.fetch().await.unwrap().books;

            assert_eq!(books.len(), served);
            let bid = samples(state_for(&books, &weth_cbbtc), SwapDirection::BaseToQuote);
            assert_eq!(bid, door_quotes(&weth_cbbtc, &bid, true, ETHEREUM_NEXT_TIME));
        }

        /// A credit listing keeps the sizes its route fills beside another listing of its pool,
        /// whatever that one trades: the same pair, the pool's first token, the token its bids
        /// borrow, or with a credit mode of its own.
        #[rstest]
        #[case::trading_its_own_pair(usdc_address(), None, None, 0)]
        #[case::trading_the_pools_first_token(cbbtc_address(), None, Some(2), 0)]
        #[case::trading_the_token_its_bids_borrow(
            usdc_address(),
            Some(cbbtc_address()),
            Some(1),
            0
        )]
        #[case::a_second_credit_listing(cbbtc_address(), None, Some(2), 2)]
        #[tokio::test]
        async fn a_credit_listing_keeps_its_route_beside_another_listing_of_its_pool(
            #[case] quote: Address,
            #[case] base: Option<Address>,
            #[case] quote_index: Option<u8>,
            #[case] credit_mode: u8,
        ) {
            let credit = FakeListing::ethereum_credit(1);
            let template = if credit_mode == 0 {
                FakeListing::ethereum(2)
            } else {
                FakeListing::ethereum_credit(2)
            };
            let sibling = FakeListing {
                pool: credit.pool,
                base: base.unwrap_or(template.base),
                base_index: if base.is_some() { 2 } else { 0 },
                quote,
                quote_index,
                ..template
            };

            let books = ethereum_books(
                vec![credit.clone(), sibling],
                vec![next_map(&[(1, false), (2, false)])],
            )
            .await;

            assert_eq!(books.len(), 2);
            assert!(routes(&books, &credit));
            let bid = samples(state_for(&books, &credit), SwapDirection::BaseToQuote);
            assert_eq!(bid, door_quotes(&credit, &bid, true, ETHEREUM_NEXT_TIME));
        }

        /// A credit listing whose pool's lenders let no route be quoted is served only the sizes
        /// its pool's custody fills, at the custody's gas. Its book still names no gas figure:
        /// where custody falls short at the fill, the front sends it through the route all the
        /// same.
        #[tokio::test]
        async fn a_credit_listing_served_its_custody_alone_names_no_gas_figure() {
            let credit =
                FakeListing { lenders: vec![FakeLender::of(3)], ..FakeListing::ethereum_credit(1) };

            let books = ethereum_books(vec![credit.clone()], vec![next_map(&[(1, false)])]).await;

            assert_eq!(books.len(), 1);
            assert!(!routes(&books, &credit));
            assert_names_gas(&books[&id(1).to_string()], None, 4_500_000);
            let state = state_for(&books, &credit);
            let bid = samples(state, SwapDirection::BaseToQuote);
            assert_eq!(bid, door_quotes(&credit, &bid, true, ETHEREUM_NEXT_TIME));
            let past = bid.last().unwrap().0 + U256::from(1u8);
            let refused = charged(state, SwapDirection::BaseToQuote, past).unwrap_err();
            assert!(matches!(refused, SimulationError::InvalidInput(_, Some(_))), "{refused}");
        }

        /// A size the front's plan answers otherwise than the door (untagged and another output)
        /// is no sample: a middle custody size so answered ends the bid's run below it, and where
        /// every custody size is, the bid starts at the route, every point of it routed, the first
        /// for less than the pool holds.
        #[rstest]
        #[case::a_middle_custody_size(31_250_000_000_000_000, 31_250_000_000_000_000)]
        #[case::every_custody_size(0, 100_000_000_000_000_000)]
        #[tokio::test]
        async fn a_size_whose_plan_disagrees_with_the_door_is_not_quoted(
            #[case] least: u64,
            #[case] most: u64,
        ) {
            let (least, most) = (U256::from(least), U256::from(most));
            let listing = FakeListing {
                bid_plan_lies: Some((least, most)),
                ..FakeListing::ethereum_credit(1)
            };

            let books = ethereum_books(vec![listing.clone()], vec![next_map(&[(1, false)])]).await;

            let state = state_for(&books, &listing);
            let bid = samples(state, SwapDirection::BaseToQuote);
            assert!(!bid.is_empty());
            if least.is_zero() {
                assert!(
                    bid.iter()
                        .all(|&(amount, _)| amount > most),
                    "{bid:?}"
                );
                assert_eq!(
                    charged(state, SwapDirection::BaseToQuote, bid[0].0).unwrap(),
                    BigUint::from(255_000u64)
                );
            } else {
                assert!(
                    bid.iter()
                        .all(|&(amount, _)| amount < least),
                    "{bid:?}"
                );
                assert_eq!(
                    charged(state, SwapDirection::BaseToQuote, bid.last().unwrap().0).unwrap(),
                    BigUint::from(110_000u64)
                );
            }
        }

        /// A carried credit listing whose route takes over at a smaller size in the block after
        /// (0.05 WETH there, 0.1 WETH in the next block) samples the sizes between inside custody
        /// in the next block and routed in the one after: those are not quoted, and the sizes
        /// under them and over them are, at one path's gas in both blocks. The side lives through
        /// the block after.
        #[tokio::test]
        async fn a_size_whose_path_changes_in_the_block_after_is_not_quoted() {
            let after_ms = (ETHEREUM_NEXT_TIME + SLOT_SECS) * 1000;
            let moved = U256::from(50_000_000_000_000_000u64);
            let listing = FakeListing {
                carry: true,
                bid_prefix_from: Some((after_ms, moved)),
                ..FakeListing::ethereum_credit(1)
            };

            let books = ethereum_books(vec![listing.clone()], vec![next_map(&[(1, true)])]).await;

            let state = state_for(&books, &listing);
            let bid = samples(state, SwapDirection::BaseToQuote);
            let gas = |amount| charged(state, SwapDirection::BaseToQuote, amount);
            for &(amount, output) in &bid {
                let path_gas = if amount <= moved {
                    110_000u64
                } else if output <= listing.bid.own_out() {
                    255_000
                } else {
                    420_000
                };
                assert_eq!(gas(amount).unwrap(), BigUint::from(path_gas), "{amount}");
                assert!(amount <= moved || amount > credit_prefix(), "{bid:?}");
            }
            assert!(bid.first().unwrap().0 <= moved && bid.last().unwrap().0 > moved, "{bid:?}");
            assert!(gas(credit_prefix() - U256::from(1u8)).is_err());
            assert_eq!(
                state
                    .side_until(SwapDirection::BaseToQuote)
                    .unwrap()
                    .unix_ms,
                after_ms + 1 - 1000
            );
        }

        /// A carried credit listing whose pool pays the whole bid out of its own tokens in the next
        /// block and nothing of it in the block after, where every size routes at the same price,
        /// has no size that keeps its path through both. Its bid is served for the next block
        /// alone, at the gas of the pool's own tokens.
        #[tokio::test]
        async fn a_side_whose_every_path_changes_in_the_block_after_lives_for_the_next_alone() {
            let bid = FakeSide::weth_bid();
            let listing = FakeListing {
                carry: true,
                bid: FakeSide { credit_route: Some((bid.max_in, bid.price)), ..bid },
                bid_prefix_from: Some(((ETHEREUM_NEXT_TIME + SLOT_SECS) * 1000, U256::from(1u8))),
                ..FakeListing::ethereum_credit(1)
            };

            let books = ethereum_books(vec![listing.clone()], vec![next_map(&[(1, true)])]).await;

            let state = state_for(&books, &listing);
            let bid = samples(state, SwapDirection::BaseToQuote);
            assert!(!bid.is_empty());
            assert_eq!(bid, door_quotes(&listing, &bid, true, ETHEREUM_NEXT_TIME));
            for &(amount, _) in &bid {
                assert_eq!(
                    charged(state, SwapDirection::BaseToQuote, amount).unwrap(),
                    BigUint::from(110_000u64),
                    "{amount}"
                );
            }
            assert_eq!(
                state
                    .side_until(SwapDirection::BaseToQuote)
                    .unwrap()
                    .unix_ms,
                NEXT_UNTIL_MS
            );
        }

        /// A state URL that goes on answering a map for another block than the next leaves the feed
        /// serving nothing, on polls that succeed: that is warned of once it has lasted a minute.
        #[tokio::test]
        async fn state_maps_for_another_block_are_warned_of_after_a_minute() {
            let logs = Logs::default();
            let _logging = logs.warnings();
            let node = FakeNode::ethereum(vec![FakeListing::ethereum(1)])
                .spawn()
                .await;
            let map = state_map(ETHEREUM_BLOCK, ETHEREUM_SLOT - 1, &[(1, false)]);
            let state = spawn_state_server(map).await;
            let source = ethereum_source(&node.url(), vec![state.url()], NOW_MS);
            for (minutes, warnings) in [(0, 0), (1, 1), (0, 1)] {
                tokio::time::pause();
                tokio::time::advance(Duration::from_secs(60 * minutes)).await;
                tokio::time::resume();

                assert!(source
                    .fetch()
                    .await
                    .unwrap()
                    .books
                    .is_empty());

                assert_eq!(logs.count("no listing served for a minute"), warnings);
                assert_eq!(logs.count(&format!("maps_of=[{ETHEREUM_BLOCK}]")), warnings);
            }
        }

        #[test]
        fn the_builder_takes_ethereum_with_a_state_url() {
            let state_url = "https://state/secret_key".to_string();
            let feed = next_block_builder(ethereum_config(), "http://node", [state_url])
                .build()
                .unwrap();

            assert!(!format!("{feed:?}").contains("secret_key"));
            assert_eq!(feed.source.assembler.landing_ms, 1_000);
        }

        /// A state URL and the desk list's URL are read over https, or over http from a loopback
        /// host alone. As it may hold a key, a URL refused is not repeated in the error, nor one
        /// taken in what `Debug` prints of the feed.
        #[rstest]
        #[case::https("https://lists.example/secret_key", true)]
        #[case::http_to_localhost("http://localhost:8080/secret_key", true)]
        #[case::http_to_ipv4_loopback("http://127.9.8.7/secret_key", true)]
        #[case::http_to_ipv6_loopback("http://[::1]:8080/secret_key", true)]
        #[case::http_to_a_remote_host("http://lists.example/secret_key", false)]
        #[case::http_to_a_private_address("http://10.0.0.1/secret_key", false)]
        #[case::http_to_a_name_starting_like_loopback("http://127.0.0.1.example/secret_key", false)]
        #[case::another_scheme("ws://127.0.0.1/secret_key", false)]
        fn the_builder_takes_https_or_loopback_http_urls(
            #[case] url: &str,
            #[case] taken: bool,
            #[values(false, true)] desk_list: bool,
        ) {
            let builder =
                EfficientPropFeedBuilder::new(ethereum_config(), "http://node".to_string());
            let (builder, named) = if desk_list {
                let builder = builder
                    .state_urls(["https://state".to_string()])
                    .with_approved_desks_url(url);
                (builder, "approved desks URL")
            } else {
                (builder.state_urls([url.to_string()]), "state URL 1")
            };

            let built = builder.build();

            match built {
                Ok(feed) => {
                    assert!(taken, "{url} is taken");
                    assert!(!format!("{feed:?}").contains("secret_key"), "{feed:?}");
                }
                Err(error) => {
                    assert!(!taken, "{error}");
                    assert!(
                        matches!(
                            &error,
                            FeedError::InvalidInput(message)
                                if message.contains(named) && message.contains("must be https")
                        ),
                        "{error}"
                    );
                    assert!(!error.to_string().contains("secret_key"), "{error}");
                }
            }
        }

        /// A state URL answering once with a map far ahead of the node (a glitch, or a map of
        /// another chain) serves nothing that poll, and the next poll, answered the next block's
        /// map, serves again: the far map's block is never taken as read.
        #[tokio::test]
        async fn one_far_ahead_map_does_not_stop_later_polls() {
            let listing = FakeListing::ethereum(1);
            let node = FakeNode::ethereum(vec![listing.clone()])
                .spawn()
                .await;
            let answered = Arc::new(AtomicUsize::new(0));
            let counted = Arc::clone(&answered);
            let far = state_map(ETHEREUM_BLOCK + 1_000_000, ETHEREUM_SLOT, &[(1, false)]);
            let next = next_map(&[(1, false)]);
            let server = spawn_http_server(move |request: &MockRequest| {
                let request: serde_json::Value = serde_json::from_str(&request.body).unwrap();
                let first = counted.fetch_add(1, Ordering::SeqCst) == 0;
                let map = if first { far.clone() } else { next.clone() };
                let answer =
                    serde_json::json!({ "jsonrpc": "2.0", "id": request["id"], "result": map });
                Some(("200 OK", answer.to_string()))
            })
            .await;
            let source = ethereum_source(&node.url(), vec![server.url()], NOW_MS);

            let first = source.fetch().await.unwrap();
            let second = source.fetch().await.unwrap();

            assert!(first.books.is_empty());
            assert_eq!(second.books.len(), 1);
        }

        /// One URL's map far ahead of the node does not hide another URL's map for the next
        /// block: only a map for the block after the node's latest is read, whichever URL answers
        /// it.
        #[rstest]
        #[case::far_ahead_first(true)]
        #[case::far_ahead_last(false)]
        #[tokio::test]
        async fn a_map_far_ahead_does_not_hide_the_next_blocks(#[case] far_first: bool) {
            let listing = FakeListing::ethereum(1);
            let far = state_map(ETHEREUM_BLOCK + 1_000_000, ETHEREUM_SLOT + 1_000, &[(1, true)]);
            let next = next_map(&[(1, false)]);
            let maps = if far_first { vec![far, next] } else { vec![next, far] };

            let books = ethereum_books(vec![listing.clone()], maps).await;

            assert_eq!(books.len(), 1);
            state_for(&books, &listing);
        }

        /// A map for the next block whose slot is at or before the node's latest block's is
        /// sampled at no block the door fills in: it serves nothing.
        #[tokio::test]
        async fn a_map_whose_slot_is_not_after_the_latest_block_serves_nothing() {
            let listing = FakeListing::ethereum(1);
            let map = state_map(ETHEREUM_BLOCK + 1, ETHEREUM_SLOT - 1, &[(1, false)]);

            let books = fetch_with(FakeNode::ethereum(vec![listing]), vec![map], NOW_MS - 12_000)
                .await
                .unwrap();

            assert!(books.is_empty());
        }

        /// A map for the next block is read only at the slot right after the node's latest
        /// block's: one naming a later slot, whether a slot was missed or the map runs ahead of
        /// the wall clock, would sample the doors at a time the next block does not land at, so it
        /// serves nothing.
        #[rstest]
        #[case::one_slot_late(1)]
        #[case::two_slots_late(2)]
        #[tokio::test]
        async fn a_map_at_a_later_slot_than_the_next_serves_nothing(#[case] late: u64) {
            let listing = FakeListing::ethereum(1);
            let map = state_map(ETHEREUM_BLOCK + 1, ETHEREUM_SLOT + late, &[(1, false)]);

            let books = ethereum_books(vec![listing], vec![map]).await;

            assert!(books.is_empty());
        }

        /// Of two URLs' maps for the next block, only the one at the slot right after the node's
        /// latest block's is read, whichever URL answers it: the book's life counts from that
        /// block.
        #[rstest]
        #[case::late_first(true)]
        #[case::late_last(false)]
        #[tokio::test]
        async fn only_the_map_at_the_next_slot_is_read(#[case] late_first: bool) {
            let listing = FakeListing::ethereum(1);
            let late = state_map(ETHEREUM_BLOCK + 1, ETHEREUM_SLOT + 1, &[(1, false)]);
            let next = next_map(&[(1, false)]);
            let maps = if late_first { vec![late, next] } else { vec![next, late] };

            let books = ethereum_books(vec![listing.clone()], maps).await;

            assert_eq!(
                state_for(&books, &listing)
                    .side_until(SwapDirection::BaseToQuote)
                    .unwrap()
                    .unix_ms,
                NEXT_UNTIL_MS
            );
        }

        /// A listing whose update only a map at a later slot carries is not served, while the map
        /// at the next slot serves its own listing: one poll never mixes two maps' times.
        #[tokio::test]
        async fn a_listing_only_a_later_slots_map_writes_is_not_served() {
            let (one, two) = (FakeListing::ethereum(1), FakeListing::ethereum(2));
            let next = next_map(&[(1, false)]);
            let late = state_map(ETHEREUM_BLOCK + 1, ETHEREUM_SLOT + 1, &[(2, false)]);

            let books = ethereum_books(vec![one.clone(), two], vec![next, late]).await;

            assert_eq!(books.len(), 1);
            state_for(&books, &one);
        }

        /// A state URL already on the block after the next (ahead of the node) once a poll has
        /// served the next block: that poll samples nothing and does not fail, so the feed does not
        /// back off. The listing's last book stands in it, and the next poll, answered the next
        /// block's map again, serves what the first sampled.
        #[tokio::test]
        async fn a_state_url_ahead_of_the_node_samples_nothing_and_the_next_poll_serves() {
            let listing = FakeListing::ethereum(1);
            let node = FakeNode::ethereum(vec![listing.clone()])
                .spawn()
                .await;
            let answered = Arc::new(AtomicUsize::new(0));
            let counted = Arc::clone(&answered);
            let next = next_map(&[(1, false)]);
            let ahead = state_map(ETHEREUM_BLOCK + 2, ETHEREUM_SLOT + 1, &[(1, false)]);
            let server = spawn_http_server(move |request: &MockRequest| {
                let request: serde_json::Value = serde_json::from_str(&request.body).unwrap();
                let second = counted.fetch_add(1, Ordering::SeqCst) == 1;
                let map = if second { ahead.clone() } else { next.clone() };
                let answer =
                    serde_json::json!({ "jsonrpc": "2.0", "id": request["id"], "result": map });
                Some(("200 OK", answer.to_string()))
            })
            .await;
            let source = ethereum_source(&node.url(), vec![server.url()], NOW_MS);

            for polled in [PollOutcome::Sampled, PollOutcome::NoStateMap, PollOutcome::Reused] {
                let (snapshot, outcome) = source.poll().await.unwrap();
                assert_eq!(outcome, polled);
                assert_eq!(snapshot.books.len(), 1);
            }
        }

        /// A load-balanced pair of nodes, one a block behind the other, after a served poll: the
        /// newer node's poll serves the map for its next block, and the older node's fails as a
        /// rollback. Answered a lagging URL's map for its own next block within the lag allowance,
        /// it would publish a block older than one served, still live since the listing carries;
        /// answered the newer map, which is not for its next block, no book over the ones served.
        #[rstest]
        #[case::answered_its_own_next_blocks_map(next_map(&[(1, true)]))]
        #[case::answered_the_newer_map(newer_map())]
        #[tokio::test]
        async fn a_lagging_node_after_a_served_poll_fails_the_poll(
            #[case] answered: serde_json::Value,
        ) {
            let listing = FakeListing { carry: true, ..FakeListing::ethereum(1) };
            let now = (ETHEREUM_NEXT_TIME + 1) * 1000;
            let newer = FakeNode {
                block: ETHEREUM_BLOCK + 1,
                timestamp: ETHEREUM_NEXT_TIME,
                ..FakeNode::ethereum(vec![listing.clone()])
            }
            .spawn()
            .await;
            let older = FakeNode::ethereum(vec![listing.clone()])
                .spawn()
                .await;
            let ahead = spawn_state_server(newer_map()).await;
            let behind = spawn_state_server(answered).await;
            let primary = ethereum_source(&newer.url(), vec![ahead.url()], now);
            assert_eq!(
                primary
                    .fetch()
                    .await
                    .unwrap()
                    .books
                    .len(),
                1
            );
            let mut replica = ethereum_source(&older.url(), vec![behind.url()], now);
            replica.read_guard = Arc::clone(&primary.read_guard);

            let error = replica.fetch().await.unwrap_err();

            assert!(
                error
                    .to_string()
                    .contains("older than block"),
                "{error}"
            );
        }

        /// The map for the block after the next.
        fn newer_map() -> serde_json::Value {
            state_map(ETHEREUM_BLOCK + 2, ETHEREUM_SLOT + 1, &[(1, true)])
        }

        /// A node stopped at its latest block while the state URL follows the chain: ten minutes
        /// after a served poll, the poll fails as lagging, so the feed warns and backs off, rather
        /// than publishing nothing in silence.
        #[tokio::test]
        async fn a_stalled_node_fails_the_poll_as_lagging() {
            let listing = FakeListing::ethereum(1);
            let node = FakeNode::ethereum(vec![listing.clone()])
                .spawn()
                .await;
            let answered = Arc::new(AtomicUsize::new(0));
            let counted = Arc::clone(&answered);
            let next = next_map(&[(1, false)]);
            // Fifty slots later, the chain's real next block.
            let real = state_map(ETHEREUM_BLOCK + 51, ETHEREUM_SLOT + 50, &[(1, false)]);
            let server = spawn_http_server(move |request: &MockRequest| {
                let request: serde_json::Value = serde_json::from_str(&request.body).unwrap();
                let first = counted.fetch_add(1, Ordering::SeqCst) == 0;
                let map = if first { next.clone() } else { real.clone() };
                let answer =
                    serde_json::json!({ "jsonrpc": "2.0", "id": request["id"], "result": map });
                Some(("200 OK", answer.to_string()))
            })
            .await;
            let mut source = ethereum_source(&node.url(), vec![server.url()], NOW_MS);
            assert_eq!(
                source
                    .fetch()
                    .await
                    .unwrap()
                    .books
                    .len(),
                1
            );
            source.clock = Arc::new(|| NOW_MS + 600_000);

            let error = source.fetch().await.unwrap_err();

            assert!(matches!(error, FeedError::Connection(_)), "{error}");
            assert!(error.to_string().contains("behind"), "{error}");
        }

        /// A node's latest block may be two slots old (one slot missed) plus the lag allowance
        /// before a poll fails: up to there a poll with no map for the next slot serves nothing
        /// without failing, so a missed slot or a state URL ahead never backs the feed off. A
        /// second later it fails as lagging.
        #[rstest]
        #[case::at_two_slots_and_the_allowance(0, true)]
        #[case::a_second_past_it(1, false)]
        #[tokio::test]
        async fn a_node_fails_as_lagging_only_two_slots_and_the_allowance_behind(
            #[case] past: u64,
            #[case] serves_nothing: bool,
        ) {
            let head_time = ETHEREUM_NEXT_TIME - SLOT_SECS;
            let now = (head_time + 2 * SLOT_SECS + MAX_READ_LAG_SECS + past) * 1000 + 999;
            // The block after the latest, a slot late: the slot after the latest was missed.
            let late = state_map(ETHEREUM_BLOCK + 1, ETHEREUM_SLOT + 1, &[(1, false)]);

            let books =
                fetch_with(FakeNode::ethereum(vec![FakeListing::ethereum(1)]), vec![late], now)
                    .await;

            match books {
                Ok(books) => {
                    assert!(serves_nothing, "a poll {past} s past the allowance did not fail");
                    assert!(books.is_empty());
                }
                Err(error) => {
                    assert!(!serves_nothing, "{error}");
                    assert!(error.to_string().contains("behind"), "{error}");
                }
            }
        }

        /// Two URLs carry the same quote contract's update for the next block under different
        /// keys: the first URL's is read, whatever the keys. Here the first URL's word carries and
        /// the second's, keyed to sort first, does not.
        #[tokio::test]
        async fn the_first_urls_update_is_read_whatever_its_key() {
            let listing = FakeListing { carry: true, ..FakeListing::ethereum(1) };
            let rekey = |map: serde_json::Value, key: &str| {
                let mut map = map.as_object().unwrap().clone();
                let entry = map.remove("desk-1").unwrap();
                map.insert(key.to_string(), entry);
                serde_json::Value::Object(map)
            };
            let first = rekey(next_map(&[(1, true)]), "zz-update");
            let second = rekey(next_map(&[(1, false)]), "aa-update");

            let books = ethereum_books(vec![listing.clone()], vec![first, second]).await;

            let until = state_for(&books, &listing)
                .side_until(SwapDirection::BaseToQuote)
                .unwrap()
                .unix_ms;
            assert_eq!(until, (ETHEREUM_NEXT_TIME + SLOT_SECS) * 1000 + 1 - 1000);
        }

        /// Only the accounts of the listings sampled are overridden: their quote contracts and the
        /// price contracts they are bound to. Another account a URL's map writes (here the front's
        /// storage, which holds the implementation slot and every listing's record) is never in a
        /// call's override.
        #[tokio::test]
        async fn only_the_quote_and_price_contracts_are_overridden() {
            let listing = FakeListing { fence: FENCE_PRINT, ..FakeListing::ethereum(1) };
            let map = with_account(next_map(&[(1, false)]), "desk-1", price_contract(1));
            let map = with_account(map, "desk-1", FRONT);
            let node = FakeNode::ethereum(vec![listing.clone()]);
            let overridden = Arc::clone(&node.overridden);

            let books = fetch_with(node, vec![map], NOW_MS)
                .await
                .unwrap();

            state_for(&books, &listing);
            assert_eq!(
                *overridden.lock().unwrap(),
                std::collections::BTreeSet::from([desk_cell(1), price_contract(1)])
            );
        }

        /// A pool's doors are asked under its own listings' slots alone, so what one maker's update
        /// writes adds nothing to the calls for another pool: not for one of the same desk, and not
        /// for one beside a listing whose price contract the update writes.
        #[tokio::test]
        async fn a_pools_doors_are_asked_under_its_own_listings_slots() {
            let listings = vec![
                FakeListing::ethereum(1),
                FakeListing { desk: 1, word_index: 2, ..FakeListing::ethereum(2) },
                FakeListing { fence: FENCE_PRINT, ..FakeListing::ethereum(3) },
            ];
            let entries: Vec<_> = listings
                .iter()
                .map(|listing| {
                    let word = quote_word(ETHEREUM_BLOCK + 1, 0, false, false);
                    (format!("desk-{}", listing.id), listing.desk, listing.word_index, word)
                })
                .collect();
            let map = state_map_of(ETHEREUM_BLOCK + 1, ETHEREUM_SLOT, &entries);
            let map = with_account(map, "desk-3", price_contract(APPROVED_SOURCE));
            let node = FakeNode::ethereum(listings.clone());
            let doors_under = Arc::clone(&node.doors_under);

            let books = fetch_with(node, vec![map], NOW_MS)
                .await
                .unwrap();

            assert_eq!(books.len(), 3);
            let word = |listing: &FakeListing| {
                let slot = U256::from(QUOTE_BASE + u64::from(listing.word_index));
                let word = quote_word(ETHEREUM_BLOCK + 1, 0, false, false);
                (desk_cell(listing.desk), slot, word)
            };
            let print = (price_contract(APPROVED_SOURCE), U256::ZERO, B256::repeat_byte(0x5a));
            assert_eq!(
                *doors_under.lock().unwrap(),
                BTreeMap::from([
                    (1, BTreeSet::from([word(&listings[0])])),
                    (2, BTreeSet::from([word(&listings[1])])),
                    (3, BTreeSet::from([word(&listings[2]), print])),
                ])
            );
        }

        /// Two pools' listings read one price contract, and each one's newest word is in another
        /// URL's answer: the second pool's door is asked under the words its book names too, those
        /// of the first listing's answer.
        #[tokio::test]
        async fn a_pools_doors_are_asked_under_the_answers_its_books_name() {
            let listings =
                [1, 2].map(|id| FakeListing { fence: FENCE_PRINT, ..FakeListing::ethereum(id) });
            let quote = |version: u64| {
                let word = quote_word(ETHEREUM_BLOCK + 1, 0, false, false);
                B256::from(U256::from_be_bytes(word.0) | (U256::from(version) << 192usize))
            };
            let price = price_contract(APPROVED_SOURCE);
            let answer = |versions: [u64; 2], print: u8| {
                let entries: Vec<_> = listings
                    .iter()
                    .zip(versions)
                    .map(|(listing, version)| {
                        (format!("desk-{}", listing.id), listing.desk, 0, quote(version))
                    })
                    .collect();
                let map = state_map_of(ETHEREUM_BLOCK + 1, ETHEREUM_SLOT, &entries);
                let mut map = with_account(map, "desk-1", price);
                map["desk-1"]["stateOverride"][price.to_string()]["stateDiff"]
                    [B256::ZERO.to_string()] = B256::repeat_byte(print)
                    .to_string()
                    .into();
                map
            };
            let node = FakeNode::ethereum(listings.to_vec());
            let doors_under = Arc::clone(&node.doors_under);

            let books = fetch_with(node, vec![answer([5, 4], 1), answer([4, 5], 2)], NOW_MS)
                .await
                .unwrap();

            let first = [5, 4].map(quote);
            let doors_under = doors_under.lock().unwrap();
            for (listing, word) in listings.iter().zip(first) {
                assert_eq!(
                    doors_under[&listing.id],
                    BTreeSet::from([
                        (desk_cell(listing.desk), U256::from(QUOTE_BASE), word),
                        (price, U256::ZERO, B256::repeat_byte(1)),
                    ])
                );
                let priced = state_for(&books, listing)
                    .priced_block()
                    .unwrap();
                let diff = priced.state_override[&desk_cell(listing.desk)]
                    .state_diff
                    .as_ref()
                    .unwrap();
                assert_eq!(diff.values().collect::<Vec<_>>(), [&word]);
            }
        }

        /// A listing reading a print, PRINT or SESSION (with no closed phase), is served only
        /// where the answer carrying its quote contract's update also writes the price contract it
        /// reads: without it the door would be sampled on the latest block's print, not the one
        /// the next block's fill reads.
        #[rstest]
        #[case::with_its_price_contract(true)]
        #[case::without_it(false)]
        #[tokio::test]
        async fn a_print_listing_needs_its_price_contracts_entry(
            #[case] priced: bool,
            #[values(FENCE_PRINT, FENCE_SESSION)] fence: u64,
        ) {
            let listing = FakeListing { fence, ..FakeListing::ethereum(1) };
            let mut map = next_map(&[(1, false)]);
            if priced {
                map = with_account(map, "desk-1", price_contract(APPROVED_SOURCE));
            }

            let books = ethereum_books(vec![listing.clone()], vec![map]).await;

            assert_eq!(books.len(), usize::from(priced));
        }

        /// A stock's SESSION listing is served in its closed phase as in its open one where the
        /// answer carrying its maker's update writes its price contract too, and in neither without
        /// it. Its book quotes the door's own answers and names the listing's pool.
        #[rstest]
        #[tokio::test]
        async fn a_stocks_session_listing_is_served_in_either_phase_on_ethereum(
            #[values(false, true)] closed: bool,
            #[values(false, true)] priced: bool,
        ) {
            let next_ms = ETHEREUM_NEXT_TIME * 1000;
            let ends_ms = if closed { next_ms - 60_000 } else { next_ms + 4_000 };
            let listing = FakeListing {
                asset_module: true,
                fence: FENCE_SESSION,
                max_age_ms: 58_000,
                closed_after_s: 60,
                print_ends_ms: Some(ends_ms),
                closed_from_ms: Some(ends_ms + 2_000),
                ..FakeListing::ethereum(1)
            };
            let mut map = next_map(&[(1, false)]);
            if priced {
                map = with_account(map, "desk-1", price_contract(APPROVED_SOURCE));
            }

            let books = ethereum_books(vec![listing.clone()], vec![map]).await;

            assert_eq!(books.len(), usize::from(priced));
            if priced {
                let bid = samples(state_for(&books, &listing), SwapDirection::BaseToQuote);
                assert!(!bid.is_empty());
                assert_eq!(bid, door_quotes(&listing, &bid, true, ETHEREUM_NEXT_TIME));
                let attributes = &books[&id(1).to_string()]
                    .component
                    .static_attributes;
                assert_eq!(attributes["pool_address"], bytes(listing.pool));
            }
        }

        /// A listing bound to a guarded source is not quoted on Ethereum, where sources are price
        /// contracts and no lane holds a print.
        #[tokio::test]
        async fn a_listing_on_a_guarded_source_is_not_quoted() {
            let listing =
                FakeListing { fence: FENCE_PRINT, guarded: true, ..FakeListing::ethereum(1) };
            let map = with_account(next_map(&[(1, false)]), "desk-1", price_contract(1));

            let books = ethereum_books(vec![listing], vec![map]).await;

            assert!(books.is_empty());
        }

        /// A URL answering at once with a map carrying no update does not cut off a slower one
        /// carrying the next block's updates: the wait for the other URLs starts only once a map
        /// with an update has answered.
        #[tokio::test]
        async fn an_empty_map_does_not_cut_off_a_slower_one_with_the_updates() {
            let listing = FakeListing::ethereum(1);
            let node = FakeNode::ethereum(vec![listing.clone()])
                .spawn()
                .await;
            let empty = spawn_state_server(next_map(&[])).await;
            let next = next_map(&[(1, false)]);
            let slow = spawn_http_server(move |request: &MockRequest| {
                let request: serde_json::Value = serde_json::from_str(&request.body).unwrap();
                let answer =
                    serde_json::json!({ "jsonrpc": "2.0", "id": request["id"], "result": next });
                Some(MockResponse {
                    status: "200 OK",
                    body: answer.to_string(),
                    delay: MERGE_WINDOW * 2,
                })
            })
            .await;
            let source = ethereum_source(&node.url(), vec![empty.url(), slow.url()], NOW_MS);

            let snapshot = source.fetch().await.unwrap();

            assert_eq!(snapshot.books.len(), 1);
        }

        /// A poll late in the slot, three seconds before the next block, still serves: its sides
        /// quote until a second before that block, whatever the snapshot's age limit.
        #[tokio::test]
        async fn a_poll_late_in_the_slot_still_serves() {
            let listing = FakeListing::ethereum(1);

            let books = fetch_with(
                FakeNode::ethereum(vec![listing.clone()]),
                vec![next_map(&[(1, false)])],
                (ETHEREUM_NEXT_TIME - 3) * 1000,
            )
            .await
            .unwrap();

            assert_eq!(books.len(), 1);
            state_for(&books, &listing);
        }

        /// A carrying side whose door pays more in the block after (here a premium window closes
        /// between the two blocks) quotes the next block's lesser output, and lives through both.
        #[tokio::test]
        async fn a_carried_side_quotes_the_lesser_block_where_the_later_pays_more() {
            let listing = FakeListing {
                carry: true,
                aging: FakeAging { premium: 500, window_ms: 5_000, ..FakeAging::default() },
                ..FakeListing::ethereum(1)
            };

            let books = ethereum_books(vec![listing.clone()], vec![next_map(&[(1, true)])]).await;

            let state = state_for(&books, &listing);
            for (direction, bid) in
                [(SwapDirection::BaseToQuote, true), (SwapDirection::QuoteToBase, false)]
            {
                let points = samples(state, direction);
                assert!(!points.is_empty());
                assert_eq!(points, door_quotes(&listing, &points, bid, ETHEREUM_NEXT_TIME));
                assert!(points.iter().all(|&(amount, out)| {
                    door_quotes(&listing, &[(amount, out)], bid, ETHEREUM_NEXT_TIME + SLOT_SECS)[0]
                        .1 >
                        out
                }));
                assert_eq!(
                    state
                        .side_until(direction)
                        .unwrap()
                        .unix_ms,
                    (ETHEREUM_NEXT_TIME + SLOT_SECS) * 1000 + 1 - 1000
                );
            }
        }

        /// A carrying side's size the door refuses in the next block is not quoted, though the
        /// door fills it in the block after: here the smallest bids are refused in the next block
        /// alone.
        #[tokio::test]
        async fn a_size_refused_in_the_next_block_is_not_quoted_from_the_one_after() {
            let refused_to = U256::from(10_000_000_000_000_000u64);
            let next_ms = ETHEREUM_NEXT_TIME * 1000;
            let listing = FakeListing {
                carry: true,
                bid_refused: Some((next_ms, next_ms + 1, U256::ZERO, refused_to)),
                ..FakeListing::ethereum(1)
            };

            let books = ethereum_books(vec![listing.clone()], vec![next_map(&[(1, true)])]).await;

            let bid = samples(state_for(&books, &listing), SwapDirection::BaseToQuote);
            assert!(!bid.is_empty());
            assert!(
                bid.iter()
                    .all(|&(amount, _)| amount > refused_to),
                "{bid:?}"
            );
        }

        /// The carry falls back: where the listing and its word carry but the door refuses every
        /// size in the block after (the word's life ends before it), the side keeps the next
        /// block's samples and quotes until 11 s past that block.
        #[tokio::test]
        async fn a_carried_block_refusing_every_size_keeps_the_next_blocks_book() {
            let listing = FakeListing { carry: true, life_s: 11, ..FakeListing::ethereum(1) };

            let books = ethereum_books(vec![listing.clone()], vec![next_map(&[(1, true)])]).await;

            let state = state_for(&books, &listing);
            for (direction, bid) in
                [(SwapDirection::BaseToQuote, true), (SwapDirection::QuoteToBase, false)]
            {
                let points = samples(state, direction);
                assert!(!points.is_empty());
                assert_eq!(points, door_quotes(&listing, &points, bid, ETHEREUM_NEXT_TIME));
                assert_eq!(
                    state
                        .side_until(direction)
                        .unwrap()
                        .unix_ms,
                    NEXT_UNTIL_MS
                );
            }
        }

        /// What the reader itself serves or leaves out on Ethereum whatever its maker's update
        /// writes: credit mode 3, a PRINT/SESSION listing with no primary source or an unapproved
        /// source (when the caller names sources), a tied listing, an unread live-source word on
        /// PRINT, or a SESSION listing whose closed phase begins under 2 s after `max_age_ms`.
        #[rstest]
        #[case::a_word_listing(0, FENCE_WORD, false, (0, 0), 0, &[], (true, true))]
        #[case::no_fence(0, FENCE_NONE, false, (0, 0), 0, &[], (true, true))]
        #[case::a_print_on_an_approved_source(
            0, FENCE_PRINT, false, (APPROVED_SOURCE, 0), 0, &[], (true, true)
        )]
        #[case::a_print_with_an_approved_backup(
            0, FENCE_PRINT, false, (APPROVED_SOURCE, 2), 0, &[], (true, true)
        )]
        #[case::a_session_on_an_approved_source(
            0, FENCE_SESSION, false, (APPROVED_SOURCE, 0), 0, &[], (true, true)
        )]
        #[case::credit_mode_1(1, FENCE_WORD, false, (0, 0), 0, &[], (true, true))]
        #[case::credit_mode_2_on_an_approved_source(
            2, FENCE_PRINT, false, (APPROVED_SOURCE, 0), 0, &[], (true, true)
        )]
        #[case::credit_mode_3(3, FENCE_NONE, false, (0, 0), 0, &[], (false, false))]
        #[case::a_print_with_no_primary_source(0, FENCE_PRINT, false, (0, 0), 0, &[], (false, false))]
        #[case::a_print_on_another_source(0, FENCE_PRINT, false, (9, 0), 0, &[], (false, true))]
        #[case::a_print_with_another_backup(
            0, FENCE_PRINT, false, (APPROVED_SOURCE, 9), 0, &[], (false, true)
        )]
        #[case::a_session_on_another_source(0, FENCE_SESSION, false, (9, 0), 0, &[], (false, true))]
        #[case::a_word_listing_naming_another_source(
            0, FENCE_WORD, false, (9, 0), 0, &[], (true, true)
        )]
        #[case::a_tied_print(0, FENCE_PRINT, true, (APPROVED_SOURCE, 0), 0, &[], (false, false))]
        #[case::a_print_with_unread_live_source(
            0, FENCE_PRINT, false, (APPROVED_SOURCE, 0), 0, &[2], (false, false)
        )]
        #[case::a_session_with_phases_under_2s_apart(
            0, FENCE_SESSION, false, (APPROVED_SOURCE, 0), 1, &[], (false, false)
        )]
        #[tokio::test]
        async fn a_poll_leaves_out_a_listing_it_can_never_serve(
            #[case] credit_mode: u8,
            #[case] fence: u64,
            #[case] tied: bool,
            #[case] sources: (u32, u32),
            #[case] closed_after_s: u64,
            #[case] unread_words: &[u64],
            #[case] (served_restricted, served_unrestricted): (bool, bool),
        ) {
            let listing = FakeListing {
                credit_mode,
                fence,
                tied,
                sources,
                closed_after_s,
                max_age_ms: 0,
                unread_words: unread_words.to_vec(),
                ..FakeListing::ethereum(1)
            };
            let mut map = next_map(&[(1, false)]);
            if sources.0 != 0 {
                map = with_account(map, "desk-1", price_contract(sources.0));
            }
            let node = FakeNode::ethereum(vec![listing])
                .spawn()
                .await;
            let state = spawn_state_server(map).await;

            for (named, expected) in
                [(&[APPROVED_SOURCE, 2][..], served_restricted), (&[][..], served_unrestricted)]
            {
                let mut builder = next_block_builder(ethereum_config(), &node.url(), [state.url()]);
                if !named.is_empty() {
                    builder = builder.approved_price_sources(named.iter().copied());
                }
                let books = source_at(builder, NOW_MS)
                    .fetch()
                    .await
                    .unwrap()
                    .books;
                assert_eq!(!books.is_empty(), expected, "naming {named:?}");
            }
        }

        /// A second implementation the reuse tests' front may run.
        const OTHER_IMPLEMENTATION: Address = Address::repeat_byte(0x1b);

        /// One source polling a node and a state URL that a test changes between its polls.
        struct Polled {
            node: Arc<Mutex<FakeNode>>,
            map: Arc<Mutex<serde_json::Value>>,
            source: EfficientPropBookSource,
            now_ms: Arc<AtomicU64>,
            urls: (String, String),
            _servers: (MockHttpServer, MockHttpServer),
        }

        impl Polled {
            async fn new(node: FakeNode, map: serde_json::Value) -> Self {
                let node = Arc::new(Mutex::new(node));
                let map = Arc::new(Mutex::new(map));
                let servers = (
                    FakeNode::spawn_shared(Arc::clone(&node)).await,
                    spawn_shared_state_server(Arc::clone(&map)).await,
                );
                let urls = (servers.0.url(), servers.1.url());
                let now_ms = Arc::new(AtomicU64::new(NOW_MS));
                let mut polled = Self {
                    node,
                    map,
                    source: ethereum_source(&urls.0, vec![urls.1.clone()], NOW_MS),
                    now_ms,
                    urls,
                    _servers: servers,
                };
                polled.source = polled.fresh();
                polled
            }

            /// A source that has sampled nothing yet, polling the same node and state URL on the
            /// same clock: its front may run either implementation.
            fn fresh(&self) -> EfficientPropBookSource {
                let builder =
                    next_block_builder(ethereum_config(), &self.urls.0, [self.urls.1.clone()])
                        .with_deployment(EfficientPropDeployment {
                            implementations: vec![
                                bytes(IMPLEMENTATION),
                                bytes(OTHER_IMPLEMENTATION),
                            ],
                            ..deployment()
                        });
                let mut source = source_at(builder, NOW_MS);
                let now_ms = Arc::clone(&self.now_ms);
                source.clock = Arc::new(move || now_ms.load(Ordering::SeqCst));
                source
            }

            /// How many quotes the node has answered at a door.
            fn door_quotes(&self) -> usize {
                let node = self.node.lock().unwrap();
                node.door_quotes.load(Ordering::SeqCst)
            }

            /// How many of those it was asked at a block named by its number, not its hash.
            fn door_quotes_by_number(&self) -> usize {
                let node = self.node.lock().unwrap();
                node.door_quotes_by_number
                    .load(Ordering::SeqCst)
            }

            /// How many times the node was asked its latest block's header.
            fn latest_headers(&self) -> usize {
                let node = self.node.lock().unwrap();
                node.latest_headers
                    .load(Ordering::SeqCst)
            }

            /// How many of the source's polls asked no door.
            fn reuses(&self) -> usize {
                self.source
                    .reader
                    .reuses
                    .load(Ordering::SeqCst)
            }
        }

        /// One book as a poll publishes it: its component, its state, and when each side stops
        /// quoting on the wall clock, the bid then the ask. The state is held without those two
        /// deadlines, whose monotonic moments are each poll's own.
        type Published = (ProtocolComponent, EfficientPropState, [Option<u64>; 2]);

        /// What one poll of `source` publishes, by component id. What its last read left of the
        /// sides is forgotten first, so that every poll asks what a first one does.
        async fn published(source: &EfficientPropBookSource) -> BTreeMap<String, Published> {
            source
                .reader
                .kept_sides
                .lock()
                .unwrap()
                .clear();
            let snapshot = source.fetch().await.unwrap();
            snapshot
                .books
                .iter()
                .map(|(id, book)| {
                    let mut state = book
                        .state
                        .as_any()
                        .downcast_ref::<EfficientPropState>()
                        .unwrap()
                        .clone();
                    let until = [state.bid_until.take(), state.ask_until.take()]
                        .map(|until| until.map(|until| until.unix_ms));
                    (id.clone(), (book.component.clone(), state, until))
                })
                .collect()
        }

        /// `map` with `word` written at `slot` of `account` by its entry `key`.
        fn written(
            mut map: serde_json::Value,
            key: &str,
            account: Address,
            slot: U256,
            word: B256,
        ) -> serde_json::Value {
            map[key]["stateOverride"][account.to_string()]["stateDiff"]
                [B256::from(slot).to_string()] = word.to_string().into();
            map
        }

        /// The firm word's slot of pair 0 in a desk contract.
        fn firm_slot() -> U256 {
            U256::from(0x200u64)
        }

        /// Four listings of four desks: a plain one whose word counts its firm word, one reading
        /// a print, one whose maker has sent no update, and a credit listing. The map writes the
        /// first's quote and firm words, the second's quote word and its price contract, and the
        /// fourth's quote word.
        fn reuse_fixture() -> (Vec<FakeListing>, serde_json::Value) {
            let listings = vec![
                FakeListing::ethereum(1),
                FakeListing { fence: FENCE_PRINT, ..FakeListing::ethereum(2) },
                FakeListing::ethereum(3),
                FakeListing::ethereum_credit(4),
            ];
            (listings, reuse_map(ETHEREUM_BLOCK + 1, ETHEREUM_SLOT))
        }

        /// The state answer of [`reuse_fixture`] for block `next` at slot `slot`.
        fn reuse_map(next: u64, slot: u64) -> serde_json::Value {
            let map = state_map_of(
                next,
                slot,
                &[
                    ("desk-1".to_string(), 1, 0, quote_word(next, 0, false, true)),
                    ("desk-2".to_string(), 2, 0, quote_word(next, 0, false, false)),
                    ("desk-4".to_string(), 4, 0, quote_word(next, 0, false, false)),
                ],
            );
            let map = written(map, "desk-1", desk_cell(1), firm_slot(), B256::repeat_byte(0xf1));
            with_account(map, "desk-2", price_contract(APPROVED_SOURCE))
        }

        /// A poll that finds nothing changed asks no door: the head, the next block, the state
        /// answer and every listing's words are as the last sampled poll found them, so it
        /// publishes that poll's books, the credit listing's among them. Before, every poll asked
        /// every door again. The poll that did ask them named their block by the head's hash, so
        /// the node answered each from that block. Once the listings asked are the same too, a
        /// poll at the head asks the node its latest header alone: everything else it would ask
        /// was answered at that hash.
        #[tokio::test]
        async fn a_poll_that_finds_nothing_changed_asks_no_door() {
            let (listings, map) = reuse_fixture();
            let polled = Polled::new(FakeNode::ethereum(listings), map).await;

            let sampled = published(&polled.source).await;
            let (asked, requests) = (polled.door_quotes(), polled._servers.0.request_count());
            let kept = published(&polled.source).await;

            assert_eq!(sampled.len(), 3);
            assert!(asked > 0);
            assert_eq!(polled.door_quotes(), asked, "an unchanged poll asked a door");
            assert_eq!(
                polled.door_quotes_by_number(),
                0,
                "a door asked at a block named by number"
            );
            assert_eq!(polled._servers.0.request_count(), requests + 2);
            assert_eq!(polled.reuses(), 1);
            assert_eq!(kept, sampled);
            let requests = polled._servers.0.request_count();
            assert_eq!(published(&polled.source).await, sampled);
            assert_eq!(polled._servers.0.request_count(), requests + 1);
            assert_eq!(polled.reuses(), 2);
        }

        /// At a head it has read, a poll asks the node only what it has not answered at that
        /// head's hash: one finding no state map for the next block sends the latest header
        /// alone, and one whose state map moved sends that and the doors' requests, none of
        /// which reads a storage word. A new head is read again: its listings, with the words the
        /// last poll's second request read, in one request after the header.
        #[tokio::test]
        async fn a_poll_at_a_head_it_has_read_asks_only_what_moved() {
            let (listings, map) = reuse_fixture();
            let polled = Polled::new(FakeNode::ethereum(listings), map).await;
            let sampled = published(&polled.source).await;
            published(&polled.source).await;
            let storage = || {
                polled
                    .node
                    .lock()
                    .unwrap()
                    .storage_reads
                    .load(Ordering::SeqCst)
            };

            let kept = polled.map.lock().unwrap().clone();
            *polled.map.lock().unwrap() = reuse_map(ETHEREUM_BLOCK, ETHEREUM_SLOT - 1);
            let (requests, words) = (polled._servers.0.request_count(), storage());
            assert!(published(&polled.source)
                .await
                .is_empty());
            assert_eq!(polled._servers.0.request_count(), requests + 1, "a dark poll");
            assert_eq!(storage(), words);

            *polled.map.lock().unwrap() =
                written(kept, "desk-1", desk_cell(1), firm_slot(), B256::repeat_byte(0xf3));
            let (requests, asked) = (polled._servers.0.request_count(), polled.door_quotes());
            published(&polled.source).await;
            assert!(polled.door_quotes() > asked, "the moved poll asked no door");
            assert_eq!(storage(), words, "a word asked again at the head");
            let doors = polled._servers.0.request_count() - requests;
            assert!(doors >= 3, "{doors} requests");

            head_moves_on(&polled, 1);
            let requests = polled._servers.0.request_count();
            assert_eq!(published(&polled.source).await.len(), sampled.len());
            assert_eq!(polled._servers.0.request_count() - requests, doors + 1, "a new head");
            assert!(storage() > words);
        }

        /// A node that names its latest block by no hash, answering no block or one whose hash is
        /// null, has its listings read at the latest block, and is not asked that header again
        /// until a poll has read a head 32 past the one it named none at.
        #[rstest]
        #[case::no_block(|node: &mut FakeNode| node.head_hash = None)]
        #[case::a_block_of_no_hash(|node: &mut FakeNode| node.latest_header = LatestHeader::NoHash)]
        #[tokio::test]
        async fn a_node_naming_no_latest_hash_is_read_at_the_latest_block_for_32_heads(
            #[case] unnamed: fn(&mut FakeNode),
        ) {
            let (listings, map) = reuse_fixture();
            let mut node = FakeNode::ethereum(listings);
            unnamed(&mut node);
            let polled = Polled::new(node, map).await;
            let headers = || polled.latest_headers();

            published(&polled.source).await;
            assert_eq!(headers(), 1);
            published(&polled.source).await;
            head_moves_on(&polled, 31);
            published(&polled.source).await;
            assert_eq!(headers(), 1);

            head_moves_on(&polled, 1);
            published(&polled.source).await;
            assert_eq!(headers(), 1);
            assert_eq!(published(&polled.source).await.len(), 3);
            assert_eq!(headers(), 2);
        }

        /// A latest header answered with a web page, as a gateway in front of a node may, is a read
        /// that failed: that poll reads the listings at the latest block, and the next asks for the
        /// header again.
        #[tokio::test]
        async fn a_page_in_place_of_the_latest_header_leaves_it_asked_on_the_next_poll() {
            let (listings, map) = reuse_fixture();
            let node =
                FakeNode { latest_header: LatestHeader::Page, ..FakeNode::ethereum(listings) };
            let polled = Polled::new(node, map).await;

            assert_eq!(published(&polled.source).await.len(), 3);
            assert_eq!(polled.latest_headers(), 1);
            let node = &polled.node;
            node.lock().unwrap().latest_header = LatestHeader::Named;
            assert_eq!(published(&polled.source).await.len(), 3);
            assert_eq!(polled.latest_headers(), 2);
        }

        /// A node that does not name its blocks by hash is asked every door on every poll: no
        /// read of it is kept.
        #[tokio::test]
        async fn a_node_that_names_no_block_is_asked_every_door_on_every_poll() {
            let (listings, map) = reuse_fixture();
            let node = FakeNode { head_hash: None, ..FakeNode::ethereum(listings) };
            let polled = Polled::new(node, map).await;

            let sampled = published(&polled.source).await;
            let asked = polled.door_quotes();
            let again = published(&polled.source).await;

            assert_eq!(polled.door_quotes(), 2 * asked);
            assert_eq!(polled.door_quotes_by_number(), 2 * asked);
            assert_eq!(polled.reuses(), 0);
            assert_eq!(again, sampled);
        }

        /// On Ethereum too a listing is quoted only where its pool is of a known code version
        /// and has no compliance hook a fill asks, and another listing is quoted beside it. Each
        /// pool is asked how many lenders it has, and in the next block, with its door's quotes,
        /// its four views and its one lender.
        #[rstest]
        #[case::a_hook_screening_the_caller(|listing: &mut FakeListing| {
            listing.compliance = (HOOK, SWAP_CALLER, FULL);
        })]
        #[case::an_unknown_version(|listing: &mut FakeListing| {
            listing.pool_code_version = Some(6);
        })]
        #[tokio::test]
        async fn an_ethereum_listing_whose_pool_has_a_hook_a_fill_asks_is_not_quoted(
            #[case] hook: fn(&mut FakeListing),
        ) {
            let mut hooked = FakeListing::ethereum(2);
            hook(&mut hooked);
            let listings = vec![FakeListing::ethereum(1), hooked];
            let node = FakeNode::ethereum(listings.clone());
            let views = Arc::clone(&node.pool_views);

            let books = fetch_with(node, vec![next_map(&[(1, false), (2, false)])], NOW_MS)
                .await
                .unwrap();

            assert_eq!(served(&books, &listings), [1]);
            assert_eq!(views.load(Ordering::SeqCst), 12);
        }

        /// A pool's compliance hook is read with its door's quotes at every head: a listing quoted
        /// at one head is not at the next, where its pool has a hook that screens a swap, nor at
        /// the polls after it at that head, which ask no door. It is quoted again at the head the
        /// hook is gone at. The other listings are quoted at each.
        #[tokio::test]
        async fn a_hook_set_at_a_new_head_ends_the_listings_quote() {
            let (listings, map) = reuse_fixture();
            let polled = Polled::new(FakeNode::ethereum(listings), map).await;
            let first = id(1).to_string();

            let sampled = published(&polled.source).await;
            assert!(sampled.contains_key(&first));

            head_moves_on(&polled, 1);
            polled.node.lock().unwrap().listings[0].compliance = (HOOK, SWAP_CALLER, FULL);
            let hooked = published(&polled.source).await;
            assert!(!hooked.contains_key(&first), "quoted with a hook screening its swaps");
            assert_eq!(hooked.len(), sampled.len() - 1);
            let reuses = polled.reuses();
            assert_eq!(published(&polled.source).await, hooked);
            assert_eq!(polled.reuses(), reuses + 1, "a poll at the head it read asked a door");

            head_moves_on(&polled, 1);
            polled.node.lock().unwrap().listings[0].compliance = (Address::ZERO, 0, 0);
            let again = published(&polled.source).await;
            assert!(again.contains_key(&first));
            assert_eq!(again.len(), sampled.len());
        }

        /// A pool's lenders are read with its door's quotes at every head. Its credit listing's
        /// routed sizes are quoted at one head and not at the next, where its pool has a Moolah
        /// lender, nor at the poll after it at that head, which asks no door. They are quoted
        /// again at the head that lender is gone at.
        #[tokio::test]
        async fn a_lender_added_at_a_new_head_takes_its_listings_routed_sizes_off() {
            let (listings, map) = reuse_fixture();
            let listing = listings[3].clone();
            let polled = Polled::new(FakeNode::ethereum(listings), map).await;
            let routed = || async {
                let snapshot = polled.source.fetch().await.unwrap();
                routes(&snapshot.books, &listing)
            };

            assert!(routed().await);

            head_moves_on(&polled, 1);
            polled.node.lock().unwrap().listings[3]
                .lenders
                .push(FakeLender::of(3));
            assert!(!routed().await);
            assert!(!routed().await);
            assert_eq!(polled.reuses(), 1, "a poll at the head it read asked a door");

            head_moves_on(&polled, 1);
            polled.node.lock().unwrap().listings[3]
                .lenders
                .pop();
            assert!(routed().await);
        }

        /// The node's head `blocks` further on, with its makers' updates for the block after it
        /// and the wall clock.
        fn head_moves_on(polled: &Polled, blocks: u64) {
            let mut node = polled.node.lock().unwrap();
            node.block += blocks;
            // Another block, another hash: its first eight bytes are its number.
            let number = node.block.to_be_bytes();
            if let Some(hash) = node.head_hash.as_mut() {
                hash[..8].copy_from_slice(&number);
            }
            node.timestamp += blocks * SLOT_SECS;
            for listing in &mut node.listings {
                listing.maker_ms += blocks * SLOT_SECS * 1000;
            }
            polled
                .now_ms
                .fetch_add(blocks * SLOT_SECS * 1000, Ordering::SeqCst);
            *polled.map.lock().unwrap() =
                reuse_map(node.block + 1, ETHEREUM_SLOT + node.block - ETHEREUM_BLOCK);
        }

        /// What `polls` count through the `metrics` facade: each counter, by its name and label.
        fn counted(
            polls: impl std::future::Future<Output = ()>,
        ) -> impl Fn(&str, Option<(&str, &str)>) -> u64 {
            use metrics_util::{
                debugging::{DebugValue, DebuggingRecorder},
                MetricKind,
            };

            let recorder = DebuggingRecorder::new();
            let snapshotter = recorder.snapshotter();
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            // `with_local_recorder` takes a sync closure, so the polls run on a runtime inside it.
            metrics::with_local_recorder(&recorder, || runtime.block_on(polls));
            let recorded: HashMap<_, _> = snapshotter
                .snapshot()
                .into_vec()
                .into_iter()
                .filter(|(key, ..)| key.kind() == MetricKind::Counter)
                .map(|(key, _, _, value)| {
                    let labels: Vec<_> = key
                        .key()
                        .labels()
                        .map(|label| (label.key().to_string(), label.value().to_string()))
                        .collect();
                    ((key.key().name().to_string(), labels), value)
                })
                .collect();
            move |name, label| {
                let labels = label
                    .map(|(key, value)| (key.to_string(), value.to_string()))
                    .into_iter()
                    .collect();
                match recorded.get(&(name.to_string(), labels)) {
                    Some(DebugValue::Counter(count)) => *count,
                    other => panic!("{name} {label:?} is not a counter recorded: {other:?}"),
                }
            }
        }

        /// A node that refuses a block named by its hash is asked every door on every poll, by
        /// number, as every poll was before any read was kept, and publishes what a node taking
        /// the hash does. The reader asks by hash first on three polls, one request more each for
        /// each of its three pools, finds the form refused and the number form answered every
        /// time, and sets the hash form aside for 32 heads. Then it tries once, is refused, and
        /// sets it aside as long again.
        #[tokio::test]
        async fn a_node_refusing_a_block_named_by_its_hash_is_asked_every_door_by_number() {
            let (listings, map) = reuse_fixture();
            let taking = Polled::new(FakeNode::ethereum(listings.clone()), map.clone()).await;
            let node = FakeNode { hash_pins: HashPins::Refused, ..FakeNode::ethereum(listings) };
            let polled = Polled::new(node, map).await;

            let sampled = published(&polled.source).await;
            let asked = polled.door_quotes();
            let mut requests = vec![polled._servers.0.request_count()];
            for poll in 2..=5 {
                assert_eq!(published(&polled.source).await, sampled);
                assert_eq!(polled.door_quotes(), poll * asked);
                requests.push(polled._servers.0.request_count());
            }

            assert!(asked > 0);
            assert_eq!(polled.door_quotes_by_number(), 5 * asked);
            assert_eq!(polled.reuses(), 0);
            assert_eq!(sampled, published(&taking.source).await);
            let a_poll: Vec<_> = requests
                .windows(2)
                .map(|pair| pair[1] - pair[0])
                .collect();
            assert_eq!(a_poll, [12, 12, 9, 9]);

            let mut a_poll = Vec::new();
            for blocks in [31, 1, 0, 32] {
                head_moves_on(&polled, blocks);
                let before = polled._servers.0.request_count();
                published(&polled.source).await;
                a_poll.push(polled._servers.0.request_count() - before);
            }
            assert_eq!(a_poll, [9, 12, 9, 12]);
            assert_eq!(polled.door_quotes_by_number(), polled.door_quotes());
            assert_eq!(polled.reuses(), 0);
        }

        /// The hash form comes back. Three polls of a node that refuses a block named by its
        /// hash set the form aside; the node then takes it, and the reader goes on asking by
        /// number until 32 heads have passed, tries the hash once, is answered, keeps that read,
        /// and the poll after it asks no door. Before, the form stayed off for the reader's
        /// life, and no read was kept again. The feed counts the once it set the form aside and
        /// each read it did not keep, by reason.
        #[test]
        fn a_node_taking_the_hash_form_again_is_named_its_blocks_by_hash_again() {
            use crate::pamm::protocols::efficient_prop::telemetry::{
                HASH_FORM_SET_ASIDE, POLLS, READS_NOT_KEPT,
            };

            let counter = counted(async {
                let (listings, map) = reuse_fixture();
                let node =
                    FakeNode { hash_pins: HashPins::Refused, ..FakeNode::ethereum(listings) };
                let polled = Polled::new(node, map).await;
                for _ in 0..3 {
                    published(&polled.source).await;
                }
                polled.node.lock().unwrap().hash_pins = HashPins::Taken;
                let by_number = polled.door_quotes_by_number();
                published(&polled.source).await;
                published(&polled.source).await;
                assert!(polled.door_quotes_by_number() > by_number);
                assert_eq!(polled.reuses(), 0);

                head_moves_on(&polled, 32);
                let by_number = polled.door_quotes_by_number();
                let sampled = published(&polled.source).await;
                assert_eq!(polled.door_quotes_by_number(), by_number, "a door asked by number");
                let asked = polled.door_quotes();
                assert_eq!(published(&polled.source).await, sampled);
                assert_eq!(polled.door_quotes(), asked, "the poll after the kept read asked");
                assert_eq!(polled.reuses(), 1);
            });

            assert_eq!(counter(HASH_FORM_SET_ASIDE, None), 1);
            for (reason, reads) in [
                ("hash_read_failed", 3),
                ("hash_form_set_aside", 2),
                ("no_block_hash", 0),
                ("answered_in_part", 0),
            ] {
                assert_eq!(counter(READS_NOT_KEPT, Some(("reason", reason))), reads, "{reason}");
            }
            assert_eq!(counter(POLLS, Some(("outcome", "sampled"))), 6);
            assert_eq!(counter(POLLS, Some(("outcome", "reused"))), 1);
        }

        /// A backend that knows no block of the head's hash, one a block behind the backend that
        /// named the head, sets nothing aside, however many polls meet it: each is asked again
        /// by number and tries the hash on the next. A poll so met sends fourteen requests: the
        /// latest header, the listings by its hash and again at the latest block, their words
        /// by number with the header, and for each of three pools its doors' first request by
        /// hash and its doors' two by number, the credit listing's three. Once a backend knows the
        /// hash, that read is kept and the poll after it asks no door. Before, three such polls in
        /// a row switched the hash form off for good.
        #[tokio::test]
        async fn a_backend_that_knows_no_block_of_the_heads_hash_sets_nothing_aside() {
            let (listings, map) = reuse_fixture();
            let node = FakeNode { hash_pins: HashPins::Unknown, ..FakeNode::ethereum(listings) };
            let polled = Polled::new(node, map).await;

            for poll in 1..=5 {
                let before = polled._servers.0.request_count();
                published(&polled.source).await;
                assert_eq!(polled._servers.0.request_count() - before, 14, "poll {poll}");
            }
            assert_eq!(polled.door_quotes_by_number(), polled.door_quotes());
            assert_eq!(polled.reuses(), 0);

            polled.node.lock().unwrap().hash_pins = HashPins::Taken;
            let by_number = polled.door_quotes_by_number();
            let sampled = published(&polled.source).await;
            assert_eq!(polled.door_quotes_by_number(), by_number, "a door asked by number");
            assert_eq!(published(&polled.source).await, sampled);
            assert_eq!(polled.reuses(), 1);
        }

        /// A read the node answers by hash starts the count of refusals again: two refused
        /// polls, one answered, and two more refused on the next head set nothing aside, so the
        /// read after them is asked by hash and kept.
        #[tokio::test]
        async fn a_read_answered_by_hash_starts_the_count_of_refusals_again() {
            let (listings, map) = reuse_fixture();
            let node = FakeNode { hash_pins: HashPins::Refused, ..FakeNode::ethereum(listings) };
            let polled = Polled::new(node, map).await;

            for blocks in [0, 1] {
                head_moves_on(&polled, blocks);
                polled.node.lock().unwrap().hash_pins = HashPins::Refused;
                published(&polled.source).await;
                published(&polled.source).await;
                polled.node.lock().unwrap().hash_pins = HashPins::Taken;
                let by_number = polled.door_quotes_by_number();
                published(&polled.source).await;
                assert_eq!(
                    polled.door_quotes_by_number(),
                    by_number,
                    "the hash form was set aside after two refusals in a row"
                );
            }
            let asked = polled.door_quotes();
            published(&polled.source).await;
            assert_eq!(polled.door_quotes(), asked);
            assert_eq!(polled.reuses(), 1);
        }

        /// A failure of the read by hash that ends the feed is not asked again by number: a
        /// front found on an implementation its deployment does not name at the block named by
        /// its hash fails the poll at that request, its second, the listings' read after the
        /// latest header.
        #[tokio::test]
        async fn a_fatal_failure_of_the_read_by_hash_is_not_asked_again_by_number() {
            let (listings, map) = reuse_fixture();
            let node = FakeNode {
                implementation_by_hash: Some(Address::repeat_byte(0x99)),
                ..FakeNode::ethereum(listings)
            };
            let polled = Polled::new(node, map).await;

            let error = polled.source.fetch().await.unwrap_err();

            assert!(matches!(error, FeedError::Fatal(_)), "{error:?}");
            assert_eq!(polled._servers.0.request_count(), 2);
            assert_eq!(polled.door_quotes_by_number(), 0);
        }

        /// The feed counts each read it does not keep by its reason: a node that names no block
        /// by hash, and a node that never answers the block after the next for a listing that
        /// carries, are each asked every door on every poll, which the poll's outcome alone
        /// does not tell from a poll that sampled because something changed.
        #[test]
        fn the_feed_counts_a_read_it_does_not_keep_by_its_reason() {
            use crate::pamm::protocols::efficient_prop::telemetry::{
                HASH_FORM_SET_ASIDE, READS_NOT_KEPT,
            };

            let counter = counted(async {
                let (mut listings, map) = reuse_fixture();
                let node = FakeNode { head_hash: None, ..FakeNode::ethereum(listings.clone()) };
                let polled = Polled::new(node, map.clone()).await;
                published(&polled.source).await;
                published(&polled.source).await;

                listings[0].carry = true;
                let map = written(
                    map,
                    "desk-1",
                    desk_cell(1),
                    U256::from(QUOTE_BASE),
                    quote_word(ETHEREUM_BLOCK + 1, 0, true, true),
                );
                let mut node = FakeNode::ethereum(listings);
                Unanswered::BlockAfter.on(&mut node, true);
                let polled = Polled::new(node, map).await;
                for _ in 0..3 {
                    published(&polled.source).await;
                }
                assert_eq!(polled.reuses(), 0);
            });

            for (reason, reads) in [
                ("no_block_hash", 2),
                ("answered_in_part", 3),
                ("hash_read_failed", 0),
                ("hash_form_set_aside", 0),
            ] {
                assert_eq!(counter(READS_NOT_KEPT, Some(("reason", reason))), reads, "{reason}");
            }
            assert_eq!(counter(HASH_FORM_SET_ASIDE, None), 0);
        }

        /// The feed counts by its own reason a listing it does not serve, here one whose `doorView`
        /// names a credit mode above the front's three, and as covered the others, a stock pair's
        /// among them. None is dropped from both counts.
        #[test]
        fn the_feed_counts_a_listing_it_does_not_serve_by_its_reason() {
            use crate::pamm::protocols::efficient_prop::telemetry::{
                LISTINGS_COVERED, LISTINGS_NOT_COVERED,
            };

            let counter = counted(async {
                let unknown = FakeListing { credit_mode: 4, ..FakeListing::ethereum_credit(1) };
                let stock = FakeListing { asset_module: true, ..FakeListing::ethereum(3) };
                let books = ethereum_books(
                    vec![unknown, FakeListing::ethereum(2), stock],
                    vec![next_map(&[(1, false), (2, false), (3, false)])],
                )
                .await;
                assert_eq!(books.len(), 2);
            });

            assert_eq!(counter(LISTINGS_NOT_COVERED, Some(("reason", "credit_mode"))), 1);
            assert_eq!(counter(LISTINGS_COVERED, None), 2);
        }

        /// What a node leaves unanswered of one read of the doors, which fails no poll.
        #[derive(Debug, Clone, Copy)]
        enum Unanswered {
            /// The sources word of the listing reading a print, which is then left out.
            SourcesWord,
            /// The block after the next, which the carrying listing's sides then do not live to.
            BlockAfter,
        }

        impl Unanswered {
            fn on(self, node: &mut FakeNode, unanswered: bool) {
                match self {
                    Self::SourcesWord => {
                        node.listings[1].unread_words =
                            if unanswered { vec![10] } else { Vec::new() };
                    }
                    Self::BlockAfter => {
                        node.refused_blocks =
                            if unanswered { vec![ETHEREUM_BLOCK + 2] } else { Vec::new() };
                    }
                }
            }
        }

        /// A read of the doors the node answered in part is published by its own poll and not
        /// kept: the next poll asks every door again, where before it would have published the
        /// listing left out, or the shorter life, for as long as the head stood. Once the node
        /// answers all of it, that read is kept and the poll after it asks no door.
        #[rstest]
        #[case::a_listings_sources_word(Unanswered::SourcesWord)]
        #[case::the_block_after_the_next(Unanswered::BlockAfter)]
        #[tokio::test]
        async fn a_read_answered_in_part_is_not_kept(#[case] unanswered: Unanswered) {
            let (mut listings, map) = reuse_fixture();
            // The first listing and its word carry: its sides live to the block after the next
            // where the door fills there.
            listings[0].carry = true;
            let map = written(
                map,
                "desk-1",
                desk_cell(1),
                U256::from(QUOTE_BASE),
                quote_word(ETHEREUM_BLOCK + 1, 0, true, true),
            );
            let mut node = FakeNode::ethereum(listings);
            unanswered.on(&mut node, true);
            let polled = Polled::new(node, map).await;

            let in_part = published(&polled.source).await;
            let asked = polled.door_quotes();
            assert_eq!(published(&polled.source).await, in_part);
            assert!(polled.door_quotes() > asked, "the poll after a read in part asked no door");
            assert_eq!(polled.reuses(), 0);

            unanswered.on(&mut polled.node.lock().unwrap(), false);
            let whole = published(&polled.source).await;
            let asked = polled.door_quotes();
            assert_ne!(whole, in_part);
            assert_eq!(polled.reuses(), 0);
            assert_eq!(published(&polled.source).await, whole);
            assert_eq!(polled.door_quotes(), asked, "the poll after a whole read asked a door");
            assert_eq!(polled.reuses(), 1);
        }

        /// One thing the doors' answers are read from, which a test moves alone on the fake node
        /// or in the state answer.
        #[derive(Debug, Clone, Copy)]
        enum Moved {
            HeadHash,
            NextSecond,
            /// Its numbers, its time and the words' stamps together.
            NewBlock,
            QuoteWordInTheAnswer,
            FirmWordInTheAnswer,
            PriceContractInTheAnswer,
            DeskWord,
            DoorView,
            /// A byte of the front's `doorView` answer that no field of the listing is read from.
            DoorViewByteNoFieldReads,
            SettingsWord,
            LiveSourceWord,
            Implementation,
            ListingsServed,
        }

        impl Moved {
            /// Moves it. A block's state never changes, and the reader asks a head it read by
            /// its hash nothing again: what moves on the node moves the head's hash with it.
            fn on(self, node: &mut FakeNode, map: &mut serde_json::Value) {
                let next = ETHEREUM_BLOCK + 1;
                if !matches!(
                    self,
                    Self::HeadHash |
                        Self::QuoteWordInTheAnswer |
                        Self::FirmWordInTheAnswer |
                        Self::PriceContractInTheAnswer |
                        Self::ListingsServed
                ) {
                    node.head_hash = Some(B256::repeat_byte(0xb3));
                }
                match self {
                    Self::HeadHash => node.head_hash = Some(B256::repeat_byte(0xb2)),
                    Self::NextSecond => {
                        node.timestamp += SLOT_SECS;
                        map["slot"] = (ETHEREUM_SLOT + 1).into();
                    }
                    Self::NewBlock => {
                        node.block += 1;
                        node.timestamp += SLOT_SECS;
                        *map = reuse_map(next + 1, ETHEREUM_SLOT + 1);
                    }
                    Self::QuoteWordInTheAnswer => {
                        let word = U256::from_be_bytes(quote_word(next, 0, false, true).0);
                        let word = B256::from(word | (U256::from(1u8) << 64usize));
                        *map = written(
                            map.take(),
                            "desk-1",
                            desk_cell(1),
                            U256::from(QUOTE_BASE),
                            word,
                        );
                    }
                    Self::FirmWordInTheAnswer => {
                        let word = B256::repeat_byte(0xf2);
                        *map = written(map.take(), "desk-1", desk_cell(1), firm_slot(), word);
                    }
                    Self::PriceContractInTheAnswer => {
                        let (account, word) =
                            (price_contract(APPROVED_SOURCE), B256::repeat_byte(0x5b));
                        *map = written(map.take(), "desk-2", account, U256::ZERO, word);
                    }
                    Self::DeskWord => node.desk_word_spare = U256::from(1u8) << 192usize,
                    // A tip cap of 5 gwei.
                    Self::DoorView => node.listings[0].tip_cap = 5 | (9 << 12),
                    Self::DoorViewByteNoFieldReads => node.listings[0].conf_mul = 7,
                    Self::SettingsWord => node.listings[0].carry = true,
                    Self::LiveSourceWord => node.listings[1].guarded = true,
                    Self::Implementation => {
                        node.implementation = OTHER_IMPLEMENTATION;
                        node.pinned_implementation = OTHER_IMPLEMENTATION;
                    }
                    Self::ListingsServed => {
                        let word = quote_word(next, 0, false, false);
                        *map = written(
                            map.take(),
                            "desk-3",
                            desk_cell(3),
                            U256::from(QUOTE_BASE),
                            word,
                        );
                    }
                }
            }
        }

        /// A change in any one thing the doors' answers are read from makes the next poll ask
        /// them again, and it publishes what a source that never sampled publishes there; the
        /// poll after it, finding that again, asks none. Each case moves one thing alone, but a
        /// new block, which moves its numbers, its time and the words' stamps together.
        #[rstest]
        #[case::the_heads_hash(Moved::HeadHash)]
        #[case::the_next_blocks_second(Moved::NextSecond)]
        #[case::a_new_block(Moved::NewBlock)]
        #[case::its_quote_words_bytes_in_the_state_answer(Moved::QuoteWordInTheAnswer)]
        #[case::its_firm_words_bytes_in_the_state_answer(Moved::FirmWordInTheAnswer)]
        #[case::its_price_contracts_bytes_in_the_state_answer(Moved::PriceContractInTheAnswer)]
        #[case::its_desk_word(Moved::DeskWord)]
        #[case::its_door_view(Moved::DoorView)]
        #[case::a_byte_of_its_door_view_no_field_reads(Moved::DoorViewByteNoFieldReads)]
        #[case::its_settings_word(Moved::SettingsWord)]
        #[case::its_live_source_word(Moved::LiveSourceWord)]
        #[case::the_fronts_implementation(Moved::Implementation)]
        #[case::the_listings_served(Moved::ListingsServed)]
        #[tokio::test]
        async fn a_change_in_what_the_doors_read_asks_them_again(#[case] moved: Moved) {
            let (listings, map) = reuse_fixture();
            let polled = Polled::new(FakeNode::ethereum(listings), map).await;
            published(&polled.source).await;
            published(&polled.source).await;
            let asked = polled.door_quotes();
            assert_eq!(polled.reuses(), 1);

            moved.on(&mut polled.node.lock().unwrap(), &mut polled.map.lock().unwrap());
            let changed = published(&polled.source).await;

            assert!(polled.door_quotes() > asked, "the changed poll asked no door");
            assert_eq!(polled.reuses(), 1);
            let asked = polled.door_quotes();
            assert_eq!(published(&polled.source).await, changed);
            assert_eq!(polled.door_quotes(), asked, "the poll after the changed one asked a door");
            assert_eq!(polled.reuses(), 2);
            assert_eq!(changed, published(&polled.fresh()).await);
        }

        /// The feed counts what it does, through the `metrics` facade: each poll by how it ended,
        /// each listing whose door a poll's read holds, each listing it leaves out, by reason,
        /// and how old the node's answer was. Four polls here: one samples, one finds nothing
        /// changed, one finds no state map for the next block (the node has moved on a block),
        /// where the three books stand, and one finds that block ahead of the wall clock, serves
        /// nothing and records its age as zero. Each of the first two holds three doors, finds no
        /// update for the fourth listing, no door open for the fifth, which the state answer
        /// covers, and no token of the feed's for the seventh; all four leave out the sixth, bound
        /// to a desk not approved since an approved one held it, in their first request. Every
        /// outcome and reason is registered at zero from the build.
        #[test]
        fn the_feed_counts_its_polls_its_listings_and_its_answers_age() {
            use metrics_util::{
                debugging::{DebugValue, DebuggingRecorder},
                MetricKind,
            };
            use strum::IntoEnumIterator;

            use crate::pamm::protocols::efficient_prop::telemetry::{
                NotCovered, ANSWER_AGE, LISTINGS_COVERED, LISTINGS_NOT_COVERED, POLLS,
            };

            let recorder = DebuggingRecorder::new();
            let snapshotter = recorder.snapshotter();
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            // `with_local_recorder` takes a sync closure, so the polls run on a runtime inside it.
            metrics::with_local_recorder(&recorder, || {
                runtime.block_on(async {
                    let (mut listings, map) = reuse_fixture();
                    listings.extend([
                        FakeListing { opened: false, ..FakeListing::ethereum(5) },
                        FakeListing { desk: 99, ..FakeListing::ethereum(6) },
                        FakeListing {
                            base: Address::repeat_byte(0x77),
                            ..FakeListing::ethereum(7)
                        },
                    ]);
                    // The fifth listing's maker has its update in the state answer.
                    let mut entry = state_map_of(
                        ETHEREUM_BLOCK + 1,
                        ETHEREUM_SLOT,
                        &[(
                            "desk-5".to_string(),
                            5,
                            0,
                            quote_word(ETHEREUM_BLOCK + 1, 0, false, false),
                        )],
                    );
                    let mut map = map;
                    map["desk-5"] = entry["desk-5"].take();
                    let node =
                        FakeNode { left_slots: vec![(6, 0, 6)], ..FakeNode::ethereum(listings) };
                    let polled = Polled::new(node, map).await;
                    assert_eq!(published(&polled.source).await.len(), 3);
                    assert_eq!(published(&polled.source).await.len(), 3);
                    assert_eq!(polled.reuses(), 1);
                    {
                        let mut node = polled.node.lock().unwrap();
                        node.block += 1;
                        node.timestamp += SLOT_SECS;
                        node.head_hash = Some(B256::repeat_byte(0xb2));
                    }
                    for (now_ms, books) in [(ETHEREUM_NEXT_TIME * 1000 + 2_000, 3), (NOW_MS, 0)] {
                        polled
                            .now_ms
                            .store(now_ms, Ordering::SeqCst);
                        assert_eq!(published(&polled.source).await.len(), books);
                    }
                });
            });

            let recorded: HashMap<_, _> = snapshotter
                .snapshot()
                .into_vec()
                .into_iter()
                .map(|(key, _, _, value)| {
                    let labels: Vec<_> = key
                        .key()
                        .labels()
                        .map(|label| (label.key().to_string(), label.value().to_string()))
                        .collect();
                    ((key.kind(), key.key().name().to_string(), labels), value)
                })
                .collect();
            let counter = |name: &str, label: Option<(&str, &str)>| {
                let labels = label
                    .map(|(key, value)| (key.to_string(), value.to_string()))
                    .into_iter()
                    .collect();
                match recorded.get(&(MetricKind::Counter, name.to_string(), labels)) {
                    Some(DebugValue::Counter(count)) => *count,
                    other => panic!("{name} {label:?} is not a counter recorded: {other:?}"),
                }
            };
            let ended = [
                PollOutcome::Sampled,
                PollOutcome::Reused,
                PollOutcome::NoStateMap,
                PollOutcome::ClockBehind,
            ];
            for outcome in PollOutcome::iter() {
                let polls = u64::from(ended.contains(&outcome));
                let outcome = <&'static str>::from(outcome);
                assert_eq!(counter(POLLS, Some(("outcome", outcome))), polls, "{outcome}");
            }
            assert_eq!(counter(LISTINGS_COVERED, None), 6);
            let left_out = [
                (NotCovered::DeskNotApproved, 4),
                (NotCovered::UnknownToken, 2),
                (NotCovered::NoEntry, 2),
                (NotCovered::NotOpened, 2),
            ];
            for reason in NotCovered::iter() {
                let not_covered = left_out
                    .iter()
                    .find(|(left_out, _)| *left_out == reason)
                    .map_or(0, |(_, listings)| *listings);
                let reason = <&'static str>::from(reason);
                assert_eq!(
                    counter(LISTINGS_NOT_COVERED, Some(("reason", reason))),
                    not_covered,
                    "{reason}"
                );
            }
            // The wall clock stands six seconds after the node's latest block on the first two
            // polls, two after its next one on the third, and six before that on the fourth, which
            // is recorded as zero.
            let ages = &recorded[&(MetricKind::Histogram, ANSWER_AGE.to_string(), Vec::new())];
            let DebugValue::Histogram(ages) = ages else {
                panic!("{ANSWER_AGE} is not a histogram: {ages:?}");
            };
            let ages: Vec<f64> = ages
                .iter()
                .map(|age| age.into_inner())
                .collect();
            assert_eq!(ages, [6.0, 6.0, 2.0, 0.0]);
        }

        /// A listing's last book, from the block it was read for to its maker's next word.
        mod last_books {
            use super::*;
            use crate::pamm::protocols::efficient_prop::desks::ApprovedDesks;

            /// A source on `chain` whose first poll found the words of listings 1, 2 and 4 of
            /// [`reuse_fixture`] for the next block, what that poll published, and that block's
            /// time, ms.
            async fn sampled(chain: Chain) -> (Polled, BTreeMap<String, Published>, u64) {
                let (listings, mut map) = reuse_fixture();
                if chain == Chain::Ethereum {
                    let polled = Polled::new(FakeNode::ethereum(listings), map).await;
                    let books = published(&polled.source).await;
                    return (polled, books, ETHEREUM_NEXT_TIME * 1000);
                }
                map.as_object_mut()
                    .unwrap()
                    .remove("slot");
                let mut polled = Polled::new(FakeNode::bnb(listings), map).await;
                let head_ms = ETHEREUM_NEXT_TIME * 1000 + BNB_HEAD_SUB_MS;
                polled
                    .now_ms
                    .store(head_ms + 50, Ordering::SeqCst);
                let config = BookFeedConfig { chain, ..book_config() };
                let builder = next_block_builder(config, &polled.urls.0, [polled.urls.1.clone()]);
                polled.source = source_at(builder, 0);
                let now_ms = Arc::clone(&polled.now_ms);
                polled.source.clock = Arc::new(move || now_ms.load(Ordering::SeqCst));
                let books = published(&polled.source).await;
                (polled, books, head_ms + 450)
            }

            /// `blocks` more blocks made, the wall clock at `now_ms`, and no maker's word for the
            /// one after them come: the state URL still answers the map it did.
            fn made(polled: &Polled, blocks: u64, now_ms: u64) {
                let mut node = polled.node.lock().unwrap();
                node.block += blocks;
                let number = node.block.to_be_bytes();
                if let Some(hash) = &mut node.head_hash {
                    hash[..8].copy_from_slice(&number);
                }
                match node.head_ms.map(|ms| ms + blocks * 450) {
                    Some(ms) => {
                        node.head_ms = Some(ms);
                        node.timestamp = ms / 1000;
                    }
                    None => node.timestamp += blocks * SLOT_SECS,
                }
                // The words that landed in them are their listings' at the head.
                for listing in &mut node.listings {
                    listing.maker_ms += 1;
                }
                polled
                    .now_ms
                    .store(now_ms, Ordering::SeqCst);
            }

            /// What each book of `books` quotes and until when: all but the block its component
            /// names.
            fn quotes(
                books: &BTreeMap<String, Published>,
            ) -> Vec<(&String, &EfficientPropState, &[Option<u64>; 2])> {
                books
                    .iter()
                    .map(|(id, (_, state, until))| (id, state, until))
                    .collect()
            }

            /// The listings, by id, that `books` holds.
            fn listed(books: &BTreeMap<String, Published>) -> Vec<u32> {
                [1, 2, 3, 4]
                    .into_iter()
                    .filter(|&listing| books.contains_key(&id(listing).to_string()))
                    .collect()
            }

            /// Once a block is made, and until the makers' words for the one after are in, each
            /// listing's last book stands: the same quotes, priced for the block just made, under
            /// the same deadlines, 11 s past that block on Ethereum and 2 s on BNB Chain. No door
            /// is asked for it. Its component names the next block a route can land in. The first
            /// poll at the new head sends the two requests of any, and the next sends one. Before,
            /// no listing was quoted in that gap.
            #[rstest]
            #[case::ethereum(Chain::Ethereum, 11_000, MIN_SIDE_SERVED_MS)]
            #[case::bnb_chain(Chain::Bsc, 2_001, BNB_MIN_SIDE_SERVED_MS)]
            #[tokio::test]
            async fn a_last_book_stands_until_the_makers_next_word(
                #[case] chain: Chain,
                #[case] stands_ms: u64,
                #[case] least_ms: u64,
            ) {
                let (polled, books, made_ms) = sampled(chain).await;
                assert_eq!(listed(&books), [1, 2, 4]);
                for (.., until) in books.values() {
                    assert_eq!(*until, [Some(made_ms + stands_ms); 2]);
                }
                let asked = polled.door_quotes();

                made(&polled, 1, made_ms + 300);
                for sent in [2, 1] {
                    let before = polled._servers.0.request_count();
                    let stand = published(&polled.source).await;
                    assert_eq!(quotes(&stand), quotes(&books));
                    let next =
                        Bytes::from(U256::from(ETHEREUM_BLOCK + 2).to_be_bytes_trimmed_vec());
                    for (component, ..) in stand.values() {
                        assert_eq!(component.static_attributes[VALID_FROM_BLOCK_ATTRIBUTE], next);
                    }
                    assert_eq!(polled._servers.0.request_count() - before, sent);
                }
                for (left_ms, stand) in [(least_ms, vec![1, 2, 4]), (least_ms - 1, vec![])] {
                    polled
                        .now_ms
                        .store(made_ms + stands_ms - left_ms, Ordering::SeqCst);
                    assert_eq!(
                        listed(&published(&polled.source).await),
                        stand,
                        "{left_ms} ms left"
                    );
                }
                assert_eq!(polled.door_quotes(), asked, "a door asked for a book that stands");
            }

            /// A listing whose word fills in the block after too is served until a second before
            /// that block while its word is in the maps, that block's own millisecond included. Its
            /// last book stands no longer than any other.
            #[tokio::test]
            async fn a_last_book_whose_word_carries_stands_no_longer() {
                let listings = vec![
                    FakeListing { carry: true, ..FakeListing::ethereum(1) },
                    FakeListing::ethereum(2),
                ];
                let map = next_map(&[(1, true), (2, false)]);
                let polled = Polled::new(FakeNode::ethereum(listings), map).await;
                let made_ms = ETHEREUM_NEXT_TIME * 1000;
                for (blocks, ends_ms) in [(0, [11_001, 11_000]), (1, [11_000; 2]), (0, [11_000; 2])]
                {
                    if blocks > 0 {
                        made(&polled, blocks, made_ms + 300);
                    }
                    let books = published(&polled.source).await;
                    for (listing, ends_ms) in [1, 2].into_iter().zip(ends_ms) {
                        assert_eq!(books[&id(listing).to_string()].2, [Some(made_ms + ends_ms); 2]);
                    }
                }
            }

            /// A node that names no block by its hash is asked the desks' words for it by number.
            #[tokio::test]
            async fn a_last_book_stands_on_a_node_naming_no_hash_too() {
                let (listings, map) = reuse_fixture();
                let node = FakeNode { head_hash: None, ..FakeNode::ethereum(listings) };
                let polled = Polled::new(node, map).await;
                let books = published(&polled.source).await;

                {
                    let mut node = polled.node.lock().unwrap();
                    node.block += 1;
                    node.timestamp += SLOT_SECS;
                }
                polled
                    .now_ms
                    .store(ETHEREUM_NEXT_TIME * 1000 + 300, Ordering::SeqCst);
                assert_eq!(quotes(&published(&polled.source).await), quotes(&books));

                polled
                    .node
                    .lock()
                    .unwrap()
                    .desk_heads
                    .insert(1, (0, true));
                assert_eq!(listed(&published(&polled.source).await), [2, 4]);
            }

            /// A last book goes in the first poll whose head shows its listing refused by the
            /// front, or bound or set otherwise, or its desk stopped or at another epoch, within
            /// its seconds too: here the block just made is replaced by another that holds the
            /// change. The other listings' books stand.
            #[rstest]
            #[case::its_desk_stopped(|node: &mut FakeNode| {
                node.desk_heads.insert(1, (0, true));
            })]
            #[case::its_desk_at_another_epoch(|node: &mut FakeNode| {
                node.desk_heads.insert(1, (1, false));
            })]
            #[case::refused_by_its_controls(|node: &mut FakeNode| node.listings[0].dark = 1 << 1)]
            #[case::frozen(|node: &mut FakeNode| node.listings[0].dark = 1 << 2)]
            #[case::paused_by_its_maker(|node: &mut FakeNode| node.listings[0].dark = 1 << 3)]
            #[case::retired(|node: &mut FakeNode| node.listings[0].retired = true)]
            #[case::another_tip_cap(|node: &mut FakeNode| node.listings[0].tip_cap = 2 | (8 << 12))]
            #[case::another_pool(|node: &mut FakeNode| node.listings[0].pool = own_pool(9))]
            #[case::another_confidence_factor(|node: &mut FakeNode| node.listings[0].conf_mul = 3)]
            #[tokio::test]
            async fn a_last_book_ends_with_what_the_head_shows(#[case] changed: fn(&mut FakeNode)) {
                let (polled, _, made_ms) = sampled(Chain::Ethereum).await;
                made(&polled, 1, made_ms + 300);
                assert_eq!(listed(&published(&polled.source).await), [1, 2, 4]);

                {
                    let mut node = polled.node.lock().unwrap();
                    changed(&mut node);
                    node.head_hash = Some(B256::repeat_byte(0xb7));
                }

                assert_eq!(listed(&published(&polled.source).await), [2, 4]);
            }

            /// So do all of them where the front runs another implementation.
            #[tokio::test]
            async fn a_last_book_ends_with_its_fronts_implementation() {
                let (polled, _, made_ms) = sampled(Chain::Ethereum).await;
                made(&polled, 1, made_ms + 300);
                {
                    let mut node = polled.node.lock().unwrap();
                    node.implementation = OTHER_IMPLEMENTATION;
                    node.pinned_implementation = OTHER_IMPLEMENTATION;
                }

                assert!(published(&polled.source)
                    .await
                    .is_empty());
            }

            /// So do they all on a host's clock that reads earlier than the head, map or none, on a
            /// node that names its head's hash and on one that does not.
            #[rstest]
            #[tokio::test]
            async fn a_last_book_ends_with_a_clock_behind_the_chain(
                #[values(Chain::Ethereum, Chain::Bsc)] chain: Chain,
                #[values(true, false)] names_its_hash: bool,
            ) {
                let (polled, _, made_ms) = sampled(chain).await;
                if !names_its_hash {
                    polled.node.lock().unwrap().head_hash = None;
                }

                made(&polled, 1, made_ms - 1);
                assert!(published(&polled.source)
                    .await
                    .is_empty());
                made(&polled, 0, made_ms);
                assert!(published(&polled.source)
                    .await
                    .is_empty());
            }

            /// So do they all in a poll that serves nothing for another reason: on BNB Chain, at a
            /// head less than 450 ms after its parent.
            #[tokio::test]
            async fn a_last_book_ends_at_a_head_off_the_chains_cadence() {
                let (polled, _, made_ms) = sampled(Chain::Bsc).await;
                let mut next = reuse_map(ETHEREUM_BLOCK + 2, ETHEREUM_SLOT);
                let entries = next.as_object_mut().unwrap();
                entries.remove("slot");
                entries.remove("desk-1");
                *polled.map.lock().unwrap() = next;

                for (spacing_ms, after_ms) in [(400, 50), (450, 500)] {
                    made(&polled, 1, made_ms + after_ms);
                    polled
                        .node
                        .lock()
                        .unwrap()
                        .head_spacing_ms = Some(spacing_ms);
                    assert!(published(&polled.source)
                        .await
                        .is_empty());
                }
            }

            /// So does a book of a desk that the approved list drops, at the same head.
            #[tokio::test]
            async fn a_last_book_ends_with_its_desks_approval() {
                let (mut polled, _, made_ms) = sampled(Chain::Ethereum).await;
                made(&polled, 1, made_ms + 300);
                assert_eq!(listed(&published(&polled.source).await), [1, 2, 4]);

                polled.source.reader.desks = ApprovedDesks::new(
                    BTreeSet::from([desk_cell(2), desk_cell(4)]),
                    None,
                    Chain::Ethereum.id(),
                    Duration::from_secs(60),
                    Duration::from_secs(5),
                    "test",
                )
                .unwrap();

                assert_eq!(listed(&published(&polled.source).await), [2, 4]);
            }

            /// On BNB Chain blocks go on being made while a book stands, one or several between two
            /// polls: it stands at each, and goes at the one that stops its desk.
            #[tokio::test]
            async fn a_last_book_stands_through_later_blocks_until_one_stops_its_desk() {
                let (polled, books, made_ms) = sampled(Chain::Bsc).await;

                made(&polled, 1, made_ms + 50);
                assert_eq!(quotes(&published(&polled.source).await), quotes(&books));
                made(&polled, 2, made_ms + 950);
                assert_eq!(quotes(&published(&polled.source).await), quotes(&books));

                made(&polled, 1, made_ms + 1_400);
                polled
                    .node
                    .lock()
                    .unwrap()
                    .desk_heads
                    .insert(1, (0, true));
                assert_eq!(listed(&published(&polled.source).await), [2, 4]);
                made(&polled, 1, made_ms + 1_850);
                assert_eq!(listed(&published(&polled.source).await), [2, 4]);
            }

            /// A head that skips the block a book was read for ends nothing on BNB Chain, whose
            /// blocks come every 450 ms, and shows none on Ethereum, where the block after it comes
            /// 12 s later.
            #[rstest]
            #[case::ethereum(Chain::Ethereum, SLOT_SECS * 1000, vec![])]
            #[case::bnb_chain(Chain::Bsc, 450, vec![1, 2, 4])]
            #[tokio::test]
            async fn a_head_that_skips_a_block_ends_a_last_book_by_its_age_alone(
                #[case] chain: Chain,
                #[case] later_ms: u64,
                #[case] stand: Vec<u32>,
            ) {
                let (polled, _, made_ms) = sampled(chain).await;

                made(&polled, 2, made_ms + later_ms + 100);

                assert_eq!(listed(&published(&polled.source).await), stand);
            }

            /// A last book stands from its block's time on, though no block comes in that slot, or
            /// from a map for the block after it, which shows it made ahead of the head: in a
            /// record of 100 blocks a `/state` endpoint named the next one at each, before any
            /// maker's word for it was in. A poll before either whose maps no longer hold its
            /// maker's word ends it for good.
            #[rstest]
            #[case::at_its_blocks_time(0, ETHEREUM_BLOCK, true)]
            #[case::before_it(1, ETHEREUM_BLOCK, false)]
            #[case::before_it_beside_a_map_for_the_block_after(1, ETHEREUM_BLOCK + 2, true)]
            #[tokio::test]
            async fn a_last_book_stands_once_its_block_is_made(
                #[case] before_ms: u64,
                #[case] map_of: u64,
                #[case] stands: bool,
            ) {
                let (polled, books, made_ms) = sampled(Chain::Ethereum).await;
                let slot = ETHEREUM_SLOT + map_of - ETHEREUM_BLOCK - 1;
                *polled.map.lock().unwrap() = reuse_map(map_of, slot);

                for now_ms in [made_ms - before_ms, made_ms + 300] {
                    polled
                        .now_ms
                        .store(now_ms, Ordering::SeqCst);
                    let stand = published(&polled.source).await;
                    assert_eq!(stand.is_empty(), !stands, "at {now_ms}");
                    assert!(!stands || quotes(&stand) == quotes(&books));
                }
            }

            /// A poll that fails publishes nothing and ends nothing: the last books stand in the
            /// next.
            #[tokio::test]
            async fn a_last_book_outlives_a_poll_that_fails() {
                let (polled, books, made_ms) = sampled(Chain::Ethereum).await;

                made(&polled, 1, made_ms + 60_000);
                assert!(polled.source.fetch().await.is_err());
                made(&polled, 0, made_ms + 300);

                assert_eq!(quotes(&published(&polled.source).await), quotes(&books));
            }

            /// A last book whose maker's word alone went from the map ends for good: the maker
            /// withdrew it. So it does once its block's time has come, while the node does not show
            /// that block and the map is still for it.
            #[rstest]
            #[tokio::test]
            async fn a_last_book_of_a_withdrawn_word_does_not_stand(
                #[values(Chain::Ethereum, Chain::Bsc)] chain: Chain,
                #[values(None, Some(0), Some(300))] past_its_time_ms: Option<u64>,
            ) {
                let (polled, _, made_ms) = sampled(chain).await;
                if let Some(past_ms) = past_its_time_ms {
                    polled
                        .now_ms
                        .store(made_ms + past_ms, Ordering::SeqCst);
                }
                polled
                    .map
                    .lock()
                    .unwrap()
                    .as_object_mut()
                    .unwrap()
                    .remove("desk-1");

                assert_eq!(listed(&published(&polled.source).await), [2, 4]);
                made(&polled, 1, made_ms + 300);
                assert_eq!(listed(&published(&polled.source).await), [2, 4]);
            }

            /// Nor does it beside another state URL's map for the block after, which shows its
            /// block made ahead of the node.
            #[tokio::test]
            async fn a_later_map_does_not_hide_a_withdrawn_word() {
                let (mut polled, ..) = sampled(Chain::Ethereum).await;
                let later = reuse_map(ETHEREUM_BLOCK + 2, ETHEREUM_SLOT + 1);
                let later = spawn_shared_state_server(Arc::new(Mutex::new(later))).await;
                polled.source = ethereum_source(
                    &polled.urls.0,
                    vec![polled.urls.1.clone(), later.url()],
                    NOW_MS,
                );

                assert_eq!(listed(&published(&polled.source).await), [1, 2, 4]);
                polled
                    .map
                    .lock()
                    .unwrap()
                    .as_object_mut()
                    .unwrap()
                    .remove("desk-1");
                assert_eq!(listed(&published(&polled.source).await), [2, 4]);
            }

            /// Each listing's book stands by itself: one whose maker's word is not in yet keeps its
            /// last beside the others' new ones, and takes its new one with that word. A listing
            /// whose word is in keeps no last book, though its new one cannot be read: here its
            /// pool's code is of a version the feed does not know. Nor does the last one come back
            /// once that word is gone from the map.
            #[tokio::test]
            async fn a_last_book_ends_with_its_makers_next_word() {
                let (polled, books, made_ms) = sampled(Chain::Ethereum).await;
                let first = id(1).to_string();
                head_moves_on(&polled, 1);
                polled
                    .now_ms
                    .store(made_ms + 300, Ordering::SeqCst);
                let whole = polled.map.lock().unwrap().clone();
                polled
                    .map
                    .lock()
                    .unwrap()
                    .as_object_mut()
                    .unwrap()
                    .remove("desk-1");

                let some = published(&polled.source).await;
                assert_eq!(listed(&some), [1, 2, 4]);
                for (listing, (_, state, until)) in &some {
                    let (_, last, last_until) = &books[listing];
                    let slots = u64::from(*listing != first);
                    assert_eq!(
                        *until,
                        last_until.map(|until| until.map(|until| until + slots * SLOT_SECS * 1000))
                    );
                    let priced = |state: &EfficientPropState| state.priced_block().unwrap().number;
                    assert_eq!(priced(state), priced(last) + slots);
                }

                *polled.map.lock().unwrap() = whole.clone();
                let all = published(&polled.source).await;
                assert_eq!(all[&first].2, some[&id(2).to_string()].2);

                head_moves_on(&polled, 1);
                polled
                    .now_ms
                    .store(made_ms + SLOT_SECS * 1000 + 300, Ordering::SeqCst);
                polled.node.lock().unwrap().listings[0].pool_code_version = Some(6);
                assert_eq!(listed(&published(&polled.source).await), [2, 4]);
                polled
                    .map
                    .lock()
                    .unwrap()
                    .as_object_mut()
                    .unwrap()
                    .remove("desk-1");
                assert_eq!(listed(&published(&polled.source).await), [2, 4]);
            }

            /// Any word for the next block ends a last book, though it is not taken: written under
            /// another desk epoch, beside a write of the desk's own word (a stop landing in that
            /// block), or carried from the block just made, which doesn't hold it. The book doesn't
            /// come back once that word is gone. A word of the block just made that doesn't carry
            /// is no such word: its maker's next is still to come.
            #[rstest]
            #[case::under_another_epoch(ETHEREUM_BLOCK + 2, 1, None, false, false)]
            #[case::beside_a_stop(ETHEREUM_BLOCK + 2, 0, Some(1), false, false)]
            #[case::carried_and_not_held(ETHEREUM_BLOCK + 1, 0, None, true, false)]
            #[case::of_the_block_just_made(ETHEREUM_BLOCK + 1, 0, None, false, true)]
            #[tokio::test]
            async fn a_last_book_ends_with_a_next_word_that_is_not_taken(
                #[case] stamp: u64,
                #[case] epoch: u32,
                #[case] desk_slot: Option<u64>,
                #[case] carry: bool,
                #[case] stands: bool,
            ) {
                let (mut listings, _) = reuse_fixture();
                listings[0].carry = carry;
                let mut map = reuse_map(ETHEREUM_BLOCK + 1, ETHEREUM_SLOT);
                let quote = U256::from(QUOTE_BASE);
                let word = quote_word(ETHEREUM_BLOCK + 1, 0, carry, false);
                map = written(map, "desk-1", desk_cell(1), quote, word);
                let polled = Polled::new(FakeNode::ethereum(listings), map).await;
                assert_eq!(listed(&published(&polled.source).await), [1, 2, 4]);
                head_moves_on(&polled, 1);
                polled
                    .now_ms
                    .store(ETHEREUM_NEXT_TIME * 1000 + 300, Ordering::SeqCst);

                let next = polled.map.lock().unwrap().clone();
                let word = quote_word(stamp, epoch, carry, false);
                let mut refused = written(next.clone(), "desk-1", desk_cell(1), quote, word);
                if let Some(slot) = desk_slot {
                    let stop = B256::repeat_byte(9);
                    refused = written(refused, "desk-1", desk_cell(1), U256::from(slot), stop);
                }
                *polled.map.lock().unwrap() = refused;
                let stand = if stands { vec![1, 2, 4] } else { vec![2, 4] };
                assert_eq!(listed(&published(&polled.source).await), stand);

                let mut without = next;
                without
                    .as_object_mut()
                    .unwrap()
                    .remove("desk-1");
                *polled.map.lock().unwrap() = without;
                assert_eq!(listed(&published(&polled.source).await), stand);
            }
        }

        /// BNB Chain: the builder build of the front, whose makers' updates land in the block
        /// that fills them, read as on Ethereum with BNB Chain's clock.
        mod bnb {
            use super::*;
            use crate::pamm::protocols::efficient_prop::test_support::{
                FakePrecompile, PARENT_HASH,
            };

            /// The fake node's latest block's milliseconds.
            const HEAD_MS: u64 = ETHEREUM_NEXT_TIME * 1000 + BNB_HEAD_SUB_MS;

            /// The wall clock of the tests: 50 ms after the latest block was made.
            const NOW_MS: u64 = HEAD_MS + 50;

            /// When a side stops quoting, by default: 2 s past the next block, which comes 450 ms
            /// after the latest.
            const BNB_UNTIL_MS: u64 = HEAD_MS + 450 + 1 + 2_000;

            fn bnb_config() -> BookFeedConfig {
                BookFeedConfig { chain: Chain::Bsc, ..book_config() }
            }

            /// The books one poll of `node` publishes on BNB Chain, its maps from servers
            /// answering `maps`, the wall clock at `now_ms`.
            async fn bnb_fetch(
                node: FakeNode,
                maps: Vec<serde_json::Value>,
                now_ms: u64,
            ) -> Result<HashMap<String, Book>, FeedError> {
                let node = node.spawn().await;
                let mut servers = Vec::new();
                for map in maps {
                    servers.push(spawn_state_server(map).await);
                }
                let urls = servers
                    .iter()
                    .map(|server| server.url());
                let builder = next_block_builder(bnb_config(), &node.url(), urls);
                let snapshot = source_at(builder, now_ms)
                    .fetch()
                    .await?;
                Ok(Arc::try_unwrap(snapshot.books).unwrap())
            }

            /// A map for the block after the node's latest, naming no slot: BNB Chain has none.
            fn bnb_map(desks: &[(u32, bool)]) -> serde_json::Value {
                let mut map = next_map(desks);
                map.as_object_mut()
                    .unwrap()
                    .remove("slot");
                map
            }

            /// On a front reading the block's second (clock mode 0), the next block lands 450 ms
            /// after the latest, in its second or the one after: each side is sampled at both
            /// and quotes the least, valid for the next block, until 2.1 s past that block's 450 ms
            /// less the 100 ms landing allowance, and where the listing and the word carry, no
            /// longer. It is sent direct. Its pool is asked its four views and its one lender
            /// with the quotes at the first of the next block's two seconds alone, and once how
            /// many lenders it has: six calls.
            #[rstest]
            #[case::the_next_block(false)]
            #[case::through_the_block_after(true)]
            #[tokio::test]
            async fn a_bnb_listing_quotes_its_next_block_at_either_second(#[case] carries: bool) {
                // The bid drifts 10 ppm a second: it quotes less in the later second.
                let listing = FakeListing {
                    carry: carries,
                    aging: FakeAging { bid_drift: 10, ..FakeAging::default() },
                    ..FakeListing::ethereum(1)
                };
                let node = FakeNode::bnb_second(vec![listing.clone()]);
                let views = Arc::clone(&node.pool_views);

                let books = bnb_fetch(node, vec![bnb_map(&[(1, carries)])], NOW_MS)
                    .await
                    .unwrap();

                let state = state_for(&books, &listing);
                let bid = samples(state, SwapDirection::BaseToQuote);
                assert!(!bid.is_empty());
                assert_eq!(bid, door_quotes(&listing, &bid, true, ETHEREUM_NEXT_TIME + 1));
                assert_eq!(
                    state
                        .side_until(SwapDirection::BaseToQuote)
                        .unwrap()
                        .unix_ms,
                    BNB_UNTIL_MS
                );
                assert_eq!(views.load(Ordering::SeqCst), 6);
                assert!(!state.through_fallback);
                let book = books.values().next().unwrap();
                assert_eq!(book.component.protocol_system, PROTOCOL_SYSTEM);
                assert_eq!(
                    book.component.static_attributes[VALID_FROM_BLOCK_ATTRIBUTE],
                    Bytes::from(U256::from(ETHEREUM_BLOCK + 1).to_be_bytes_trimmed_vec())
                );
            }

            /// The head's parent's header, which the chain's block time is checked against, is
            /// asked in the request that reads the listings: no request of its own holds up a poll
            /// at a new head.
            #[tokio::test]
            async fn a_bnb_poll_reads_the_heads_parent_beside_the_listings() {
                let node = FakeNode::bnb(vec![FakeListing::ethereum(1)]);
                let asked = Arc::new(Mutex::new(Vec::new()));
                let bodies = Arc::clone(&asked);
                let server = spawn_http_server(move |request: &MockRequest| {
                    bodies
                        .lock()
                        .unwrap()
                        .push(request.body.clone());
                    Some(node.respond(request))
                })
                .await;
                let state = spawn_state_server(bnb_map(&[(1, false)])).await;
                let builder = next_block_builder(bnb_config(), &server.url(), [state.url()]);

                let snapshot = source_at(builder, NOW_MS)
                    .fetch()
                    .await
                    .unwrap();

                assert_eq!(snapshot.books.len(), 1);
                let headers: Vec<_> = asked
                    .lock()
                    .unwrap()
                    .iter()
                    .filter(|body| body.contains("eth_getBlockByNumber"))
                    .map(|body| body.contains("eth_call"))
                    .collect();
                assert_eq!(headers, [false, true], "the latest header, then its parent's");
            }

            /// A URL that hangs beside one answering does not cost a BNB Chain poll its listing:
            /// the feed reads them at BNB Chain's cadence, which gives the hung one 100 ms more
            /// (`a_hung_url_costs_little_on_short_blocks` times it).
            #[tokio::test]
            async fn a_bnb_poll_does_not_wait_long_for_a_hung_url() {
                let listing = FakeListing::ethereum(1);
                let node = FakeNode::bnb(vec![listing.clone()])
                    .spawn()
                    .await;
                let answering = spawn_state_server(bnb_map(&[(1, false)])).await;
                let hung = spawn_http_server(|_: &MockRequest| {
                    Some(MockResponse {
                        status: "200 OK",
                        body: String::new(),
                        delay: Duration::from_secs(30),
                    })
                })
                .await;
                let urls = [answering.url(), hung.url()];
                let source = source_at(next_block_builder(bnb_config(), &node.url(), urls), NOW_MS);

                let snapshot = source.fetch().await.unwrap();

                assert_eq!(snapshot.books.len(), 1);
                state_for(&snapshot.books, &listing);
                let next_block = source
                    .reader
                    .next_block
                    .as_ref()
                    .unwrap();
                assert_eq!(next_block.cadence, Cadence::BNB);
            }

            /// A listing is served where its sides quote for 50 ms more, which end 2 s past the
            /// next block. A poll ending later serves neither side, and counts each of the two.
            #[rstest]
            #[case::fifty_milliseconds_left(2_401, 1, 0)]
            #[case::less_left(2_402, 0, 2)]
            fn a_bnb_poll_too_late_for_the_next_block_serves_nothing(
                #[case] past_the_head_ms: u64,
                #[case] served: usize,
                #[case] left_out: u64,
            ) {
                let counter = counted(async {
                    let books = bnb_fetch(
                        FakeNode::bnb(vec![FakeListing::ethereum(1)]),
                        vec![bnb_map(&[(1, false)])],
                        HEAD_MS + past_the_head_ms,
                    )
                    .await
                    .unwrap();

                    assert_eq!(books.len(), served);
                });

                assert_eq!(counter("efficient_prop_sides_ending_too_soon_total", None), left_out);
            }

            /// A side's life is timed from the head's milliseconds by the chain's 450 ms blocks, so
            /// the read checks both against the chain: the head's header must name its
            /// milliseconds, and its parent's, of the hash the head names, must be at least 450 ms
            /// before them. A chain whose blocks come faster seals the next block before such a
            /// side ends; a head that came later than that (a missed turn) says nothing of the
            /// next.
            #[rstest]
            #[case::on_its_cadence(Some(HEAD_MS), Some(450), PARENT_HASH, true)]
            #[case::faster_blocks(Some(HEAD_MS), Some(400), PARENT_HASH, false)]
            #[case::a_later_head(Some(HEAD_MS), Some(900), PARENT_HASH, true)]
            #[case::a_parent_naming_no_milliseconds(Some(HEAD_MS), None, PARENT_HASH, false)]
            #[case::another_parent(Some(HEAD_MS), Some(450), B256::repeat_byte(0xbb), false)]
            #[case::a_head_naming_no_milliseconds(None, Some(450), PARENT_HASH, false)]
            #[tokio::test]
            async fn a_bnb_head_off_the_chains_block_time_serves_nothing(
                #[case] head_ms: Option<u64>,
                #[case] spacing_ms: Option<u64>,
                #[case] parent_hash: B256,
                #[case] served: bool,
            ) {
                let listing = FakeListing::ethereum(1);
                let mut node = FakeNode::bnb(vec![listing]);
                node.head_ms = head_ms;
                node.head_spacing_ms = spacing_ms;
                node.parent_hash = parent_hash;

                let books = bnb_fetch(node, vec![bnb_map(&[(1, false)])], NOW_MS)
                    .await
                    .unwrap();

                assert_eq!(books.len(), usize::from(served));
            }

            /// A chain found off its block time is warned of, and not on every poll, nor each time
            /// it leaves it. It is served the first poll that finds it back on it.
            #[tokio::test]
            async fn a_bnb_chain_off_its_block_time_is_warned_of_once() {
                let listing = FakeListing::ethereum(1);
                let mut node = FakeNode::bnb(vec![listing]);
                node.head_spacing_ms = Some(400);
                let node = Arc::new(Mutex::new(node));
                let server = FakeNode::spawn_shared(Arc::clone(&node)).await;
                let state = spawn_state_server(bnb_map(&[(1, false)])).await;
                let builder = next_block_builder(bnb_config(), &server.url(), [state.url()]);
                let source = source_at(builder, NOW_MS);
                let logs = Logs::default();
                let _logging = logs.warnings();
                let mut served = Vec::new();

                // Each poll finds a head of its own: what a node answered at one hash is kept for
                // the polls at it, the spacing to its parent included.
                for (head, spacing_ms) in [400, 400, 450, 400]
                    .into_iter()
                    .enumerate()
                {
                    {
                        let mut node = node.lock().unwrap();
                        node.head_spacing_ms = Some(spacing_ms);
                        node.head_hash =
                            Some(B256::repeat_byte(0xc0 + u8::try_from(head).unwrap()));
                    }
                    served.push(
                        source
                            .fetch()
                            .await
                            .unwrap()
                            .books
                            .len(),
                    );
                }

                assert_eq!(served, [0, 0, 1, 0]);
                assert_eq!(logs.count("until the chain's blocks are 450 ms apart"), 1);
            }

            /// A parent's header the node did not answer is asked again at the same head: the poll
            /// that missed it serves nothing, and the next serves the listing.
            #[tokio::test]
            async fn a_bnb_parent_not_answered_is_asked_again_at_the_same_head() {
                let mut node = FakeNode::bnb(vec![FakeListing::ethereum(1)]);
                node.parent_refused = true;
                let node = Arc::new(Mutex::new(node));
                let server = FakeNode::spawn_shared(Arc::clone(&node)).await;
                let state = spawn_state_server(bnb_map(&[(1, false)])).await;
                let builder = next_block_builder(bnb_config(), &server.url(), [state.url()]);
                let source = source_at(builder, NOW_MS);

                assert!(quoted_by(&source).await.is_empty());
                node.lock().unwrap().parent_refused = false;

                assert_eq!(quoted_by(&source).await, ids([1]));
            }

            /// Each side is served until its life's end on the host's clock: one running behind
            /// the chain's serves it past its block's seal. A poll ending on a clock that reads
            /// earlier than the head's milliseconds serves nothing, which is warned of, and not on
            /// every poll.
            #[rstest]
            #[case::behind(HEAD_MS - 1, false)]
            #[case::at_the_head(HEAD_MS, true)]
            #[tokio::test]
            async fn a_bnb_poll_on_a_clock_behind_the_chain_serves_nothing(
                #[case] now_ms: u64,
                #[case] served: bool,
            ) {
                let listing = FakeListing::ethereum(1);
                let node = FakeNode::bnb(vec![listing])
                    .spawn()
                    .await;
                let state = spawn_state_server(bnb_map(&[(1, false)])).await;
                let builder = next_block_builder(bnb_config(), &node.url(), [state.url()]);
                let source = source_at(builder, now_ms);
                let logs = Logs::default();
                let _logging = logs.warnings();

                for _ in 0..2 {
                    let books = source.fetch().await.unwrap().books;
                    assert_eq!(books.len(), usize::from(served));
                }

                assert_eq!(
                    logs.count("host's clock runs behind the chain's"),
                    usize::from(!served)
                );
            }

            /// BNB Chain's base fee is zero, so a swap's whole gas price is its tip, and a listing
            /// capping the tip under the price a swap is sent at refuses every swap: a listing
            /// whose cap is under 0.1 gwei is not served unless the caller sets a lower floor,
            /// whatever gas price the node names (it is not asked: the fake node answers none). The
            /// operator hears of it once. A listing with no cap is served.
            #[rstest]
            #[case::under_the_default(5 | (7 << 12), None, false)]
            #[case::at_the_default(1 | (8 << 12), None, true)]
            #[case::under_the_callers_floor(1 | (8 << 12), Some(200_000_000), false)]
            #[case::at_the_callers_lower_floor(5 | (7 << 12), Some(50_000_000), true)]
            #[case::no_cap(0, None, true)]
            #[tokio::test]
            async fn a_bnb_listing_capping_the_tip_under_the_floor_is_not_served(
                #[case] tip_cap: u16,
                #[case] floor_wei: Option<u64>,
                #[case] served: bool,
            ) {
                let listing = FakeListing { tip_cap, ..FakeListing::ethereum(1) };
                let node = FakeNode::bnb(vec![listing])
                    .spawn()
                    .await;
                let state = spawn_state_server(bnb_map(&[(1, false)])).await;
                let mut builder = next_block_builder(bnb_config(), &node.url(), [state.url()]);
                if let Some(floor) = floor_wei {
                    builder = builder.min_tip_cap_wei(U256::from(floor));
                }
                let source = source_at(builder, NOW_MS);
                let logs = Logs::default();
                let _logging = logs.warnings();

                for _ in 0..2 {
                    let books = source.fetch().await.unwrap().books;
                    assert_eq!(books.len(), usize::from(served));
                }

                assert_eq!(
                    logs.count("caps the taker's tip under the feed's floor"),
                    usize::from(!served)
                );
            }

            /// A node's latest block may be a second (its next two blocks' reach) plus the lag
            /// allowance behind a poll's start before the poll fails: up to there a poll with no
            /// map for the block after it serves nothing without failing. A second later it fails
            /// as lagging.
            #[rstest]
            #[case::at_a_second_and_the_allowance(0, true)]
            #[case::a_second_past_it(1, false)]
            #[tokio::test]
            async fn a_bnb_node_fails_as_lagging_only_a_second_and_the_allowance_behind(
                #[case] past: u64,
                #[case] serves_nothing: bool,
            ) {
                let now = (ETHEREUM_NEXT_TIME + 1 + MAX_READ_LAG_SECS + past) * 1000 + 999;
                // A map for a block past the one after the latest: none is for that one.
                let mut later = state_map(ETHEREUM_BLOCK + 2, ETHEREUM_SLOT, &[(1, false)]);
                later
                    .as_object_mut()
                    .unwrap()
                    .remove("slot");

                let books =
                    bnb_fetch(FakeNode::bnb(vec![FakeListing::ethereum(1)]), vec![later], now)
                        .await;

                match books {
                    Ok(books) => {
                        assert!(serves_nothing, "a poll {past} s past the allowance did not fail");
                        assert!(books.is_empty());
                    }
                    Err(error) => {
                        assert!(!serves_nothing, "{error}");
                        assert!(error.to_string().contains("behind"), "{error}");
                    }
                }
            }

            /// On a front reading the block's second, the block after the next lands 900 ms after
            /// the head, in the head's second or the one after, and a carrying side is asked there
            /// at both, as at the next block: its quotes at four moments, where one that does not
            /// carry is asked at two. Were a carried word to fill only within the head's second (a
            /// rule the fake front adds here; the deployed one counts a carry in blocks alone), the
            /// carry would end at the next block. The side quotes until 2 s past that all the same.
            #[rstest]
            #[case::not_carried(false, None, 2)]
            #[case::carried_through_both_seconds(true, None, 4)]
            #[case::carried_in_the_heads_second_alone(
                true,
                Some((ETHEREUM_NEXT_TIME + 1) * 1000 - 1),
                4
            )]
            #[tokio::test]
            async fn a_bnb_carry_is_asked_at_each_second_the_block_after_may_land_in(
                #[case] carry: bool,
                #[case] carried_until_ms: Option<u64>,
                #[case] moments: usize,
            ) {
                let listing = FakeListing { carry, carried_until_ms, ..FakeListing::ethereum(1) };
                let node = FakeNode::bnb_second(vec![listing.clone()]);
                let asked = Arc::clone(&node.quote_requests);

                let books = bnb_fetch(node, vec![bnb_map(&[(1, carry)])], NOW_MS)
                    .await
                    .unwrap();

                // The poll's last request asks each side's sizes at every moment.
                let last = asked
                    .lock()
                    .unwrap()
                    .last()
                    .unwrap()
                    .len();
                assert_eq!(last, moments);

                let state = state_for(&books, &listing);
                assert_eq!(
                    state
                        .side_until(SwapDirection::BaseToQuote)
                        .unwrap()
                        .unix_ms,
                    BNB_UNTIL_MS
                );
            }

            /// A book on BNB Chain is charged, and names its gas, as one on Ethereum: a listing in
            /// no credit mode, and a credit listing whose pool's lender is of Venus' kind.
            #[tokio::test]
            async fn a_bnb_book_is_charged_and_names_its_gas_as_on_ethereum() {
                let plain = FakeListing::ethereum(1);
                let credit = FakeListing {
                    lenders: vec![FakeLender::of(2)],
                    ..FakeListing::ethereum_credit(2)
                };

                let books = bnb_fetch(
                    FakeNode::bnb(vec![plain.clone(), credit.clone()]),
                    vec![bnb_map(&[(1, false), (2, false)])],
                    NOW_MS,
                )
                .await
                .unwrap();

                let plain = least_charges(state_for(&books, &plain));
                assert_eq!(plain, [91_000u64; 2].map(BigUint::from));
                assert_names_gas(&books[&id(1).to_string()], Some(91_000), 550_000);
                assert!(routes(&books, &credit));
                assert_names_gas(&books[&id(2).to_string()], None, 5_650_000);
            }

            /// A front keeping its makers' updates in another chain's lane kind ends the feed, as
            /// on Ethereum.
            #[tokio::test]
            async fn a_bnb_front_of_another_chains_lane_kind_ends_the_feed() {
                let mut node = FakeNode::bnb(vec![FakeListing::ethereum(1)]);
                node.lane_kind = 0;

                let error = bnb_fetch(node, vec![bnb_map(&[(1, false)])], NOW_MS)
                    .await
                    .unwrap_err();

                assert!(error.is_fatal(), "{error}");
                assert!(
                    error
                        .to_string()
                        .contains("lane kind 0, not 2"),
                    "{error}"
                );
            }

            /// A front in clock mode 3 is served where BNB Chain's millisecond precompile answers
            /// the block's milliseconds, as it does on mainnet; a front in mode 0 whatever it
            /// answers. A front on any other clock ends the feed.
            #[rstest]
            #[case::mode_3_precompile_answers(3, FakePrecompile::BlockMs, true)]
            #[case::mode_0_precompile_answers(0, FakePrecompile::BlockMs, true)]
            #[case::mode_2(2, FakePrecompile::Silent, false)]
            #[case::mode_2_precompile_answers(2, FakePrecompile::BlockMs, false)]
            #[tokio::test]
            async fn a_bnb_front_is_served_on_either_clock_it_runs(
                #[case] mode: u64,
                #[case] precompile: FakePrecompile,
                #[case] served: bool,
            ) {
                let listing = FakeListing::ethereum(1);
                let mut node = FakeNode::bnb(vec![listing]);
                node.clock.mode = mode;
                node.precompile = precompile;

                let books = bnb_fetch(node, vec![bnb_map(&[(1, false)])], NOW_MS).await;

                match books {
                    Ok(books) => assert!(served && books.len() == 1, "{books:?}"),
                    Err(error) => {
                        assert!(!served, "{error}");
                        assert!(matches!(error, FeedError::Fatal(_)), "{error}");
                    }
                }
            }

            /// Where the front reads the precompile, as on mainnet, the next block is quoted at
            /// the head's milliseconds and 450 ms alone, and through the block after at 900 ms:
            /// the door's quotes there, where the bid's drift makes the later the lesser, each
            /// side living as long as on a front reading the block's second.
            #[rstest]
            #[case::the_next_block(false, HEAD_MS + 450)]
            #[case::through_the_block_after(true, HEAD_MS + 900)]
            #[tokio::test]
            async fn a_bnb_front_reading_the_precompile_quotes_each_block_at_its_milliseconds(
                #[case] carries: bool,
                #[case] least_ms: u64,
            ) {
                let listing = FakeListing {
                    carry: carries,
                    aging: FakeAging { bid_drift: 10, ..FakeAging::default() },
                    ..FakeListing::ethereum(1)
                };
                let mut node = FakeNode::bnb(vec![listing.clone()]);
                node.precompile = FakePrecompile::BlockMs;

                let books = bnb_fetch(node, vec![bnb_map(&[(1, carries)])], NOW_MS)
                    .await
                    .unwrap();

                let state = state_for(&books, &listing);
                let bid = samples(state, SwapDirection::BaseToQuote);
                assert!(!bid.is_empty());
                let at_least_ms: Vec<_> = bid
                    .iter()
                    .map(|&(amount, _)| {
                        let quoted = listing
                            .quote_at(listing.base, listing.quote, amount, least_ms)
                            .unwrap();
                        (amount, quoted)
                    })
                    .collect();
                assert_eq!(bid, at_least_ms);
                // Not the start of either second, which a front reading the second is quoted at.
                assert_ne!(bid, door_quotes(&listing, &bid, true, ETHEREUM_NEXT_TIME + 1));
                // The context a consumer re-simulates a swap in: the next block at its own
                // milliseconds, its sub-second in `prevRandao`.
                let next_ms = HEAD_MS + 450;
                let priced = state.priced_block().unwrap();
                assert_eq!((priced.number, priced.timestamp), (ETHEREUM_BLOCK + 1, next_ms / 1000));
                assert_eq!(priced.prev_randao, Some(B256::from(U256::from(next_ms % 1000))));
                assert_eq!(
                    state
                        .side_until(SwapDirection::BaseToQuote)
                        .unwrap()
                        .unix_ms,
                    BNB_UNTIL_MS
                );
            }

            /// A head at which the precompile reads other milliseconds than its header names
            /// leaves the next block's clock unknown: nothing is served, the poll is counted as
            /// `clock_unknown`, and the feed runs on.
            #[test]
            fn a_bnb_head_whose_precompile_and_header_disagree_serves_nothing() {
                use crate::pamm::protocols::efficient_prop::telemetry::POLLS;

                let counter = counted(async {
                    let listing = FakeListing::ethereum(1);
                    let mut node = FakeNode::bnb(vec![listing]);
                    node.precompile = FakePrecompile::Fixed(HEAD_MS - 100);

                    let books = bnb_fetch(node, vec![bnb_map(&[(1, false)])], NOW_MS)
                        .await
                        .unwrap();

                    assert!(books.is_empty());
                });

                assert_eq!(counter(POLLS, Some(("outcome", "clock_unknown"))), 1);
            }

            /// A node whose precompile, under a block override, answers another time than the
            /// read set (one that ignores `prevRandao`), or whose precompile answers nothing or
            /// a time outside the head's second, fails the poll: the doors' answers would be read
            /// at a time the front does not read in the block. The feed is not ended.
            #[rstest]
            #[case::prev_randao_ignored(FakePrecompile::NoRandao)]
            #[case::nothing(FakePrecompile::Silent)]
            #[case::another_second(FakePrecompile::Fixed(HEAD_MS + 1_000))]
            #[tokio::test]
            async fn a_bnb_precompile_answering_another_time_fails_the_poll(
                #[case] precompile: FakePrecompile,
            ) {
                let listing = FakeListing::ethereum(1);
                let mut node = FakeNode::bnb(vec![listing]);
                node.precompile = precompile;

                let error = bnb_fetch(node, vec![bnb_map(&[(1, false)])], NOW_MS)
                    .await
                    .unwrap_err();

                assert!(matches!(error, FeedError::Connection(_)), "{error}");
            }

            /// BNB Chain needs a state URL, as Ethereum does.
            #[test]
            fn a_bnb_feed_without_a_state_url_is_refused() {
                let builder = next_block_builder(bnb_config(), "http://node", None);

                assert_refused(builder, "needs a state URL");
            }
        }

        /// What the sizes that decide give ([`super::reader`]'s `SideAsk`) against what every size
        /// gives, over the cases of `testdata/deciding.json`, whose `about` says how to read them.
        mod few_sizes {
            use std::iter::once;

            use serde::Deserialize;

            use super::*;
            use crate::pamm::protocols::efficient_prop::{
                reader::{DoorRead, Hold},
                steps::{
                    PoolPath, RungGas, StepCapability, StepGasClass, StepStatus, SwapStepPlan,
                },
                test_support::{FakePaid, PaidRun},
            };

            #[derive(Deserialize)]
            struct Cases {
                cases: Vec<Case>,
            }

            #[derive(Clone, Deserialize)]
            struct Case {
                name: String,
                lenders: Vec<Lender>,
                states: Vec<State>,
            }

            #[derive(Clone, Deserialize)]
            struct Lender {
                pair: u8,
                #[serde(rename = "in")]
                takes: u8,
                out: u8,
                kind: u8,
                flags: u8,
            }

            type Runs = [Vec<(String, String)>; 2];

            #[derive(Clone, Deserialize)]
            struct State {
                own: [String; 2],
                now: Runs,
                later: Option<Runs>,
                flags: Option<Vec<u8>>,
            }

            fn amount(text: &str) -> U256 {
                if text.is_empty() {
                    U256::MAX
                } else {
                    text.parse().unwrap()
                }
            }

            impl Case {
                fn two_lend(&self) -> bool {
                    self.lenders.len() > 2
                }

                /// The lenders' flags in state `k`.
                fn flags(&self, k: usize) -> Vec<u8> {
                    self.states[..=k]
                        .iter()
                        .rev()
                        .find_map(|state| state.flags.clone())
                        .unwrap_or_else(|| {
                            self.lenders
                                .iter()
                                .map(|lender| lender.flags)
                                .collect()
                        })
                }

                /// The lenders that lend in state `k`.
                fn lending(&self, k: usize) -> Vec<&Lender> {
                    self.lenders
                        .iter()
                        .zip(self.flags(k))
                        .filter(|(_, flags)| flags & 67 == 1)
                        .map(|(lender, _)| lender)
                        .collect()
                }

                /// Whether a few sizes can stand for the others in state `k`: Lista's lends in
                /// none.
                fn settles(&self, k: usize) -> bool {
                    self.lending(k)
                        .iter()
                        .all(|lender| lender.kind != 3)
                }

                /// Whether each pair has one lender at most that lends in state `k`.
                fn lends_alone(&self, k: usize) -> bool {
                    (0..2).all(|pair| {
                        self.lending(k)
                            .iter()
                            .filter(|lender| lender.pair == pair)
                            .count() <
                            2
                    })
                }

                /// `runs` as the pool answers them, each two steps with where the first ends.
                fn paid(&self, runs: &[(String, String)]) -> Vec<PaidRun> {
                    let mut from = U256::from(1u8);
                    runs.iter()
                        .map(|(up_to, paid)| {
                            let mut steps = paid
                                .split_whitespace()
                                .filter(|word| word.contains(':'))
                                .map(|word| {
                                    let parts: Vec<u8> = word
                                        .split(':')
                                        .map(|part| part.parse().unwrap())
                                        .collect();
                                    StepDesc {
                                        op: StepOp::from_repr(parts[0]).unwrap(),
                                        kind: VenueKind::from_u8(parts[1]).unwrap(),
                                        venue_id: parts[2],
                                    }
                                });
                            let (step1, step2) = (steps.next(), steps.next());
                            let read = paid == "read";
                            let plan = (read || step1.is_some()).then(|| SwapStepPlan {
                                capability: self.capability(),
                                status: StepStatus::Fillable,
                                pool_path: if read {
                                    PoolPath::OwnCoinsAfterLenderRead
                                } else {
                                    PoolPath::LenderSteps
                                },
                                step1,
                                step2,
                                step1_bound_in: if step2.is_some() { from.to() } else { 0 },
                            });
                            from = amount(up_to);
                            PaidRun { up_to: from, fills: !paid.starts_with("none"), plan }
                        })
                        .collect()
                }

                fn capability(&self) -> StepCapability {
                    StepCapability {
                        multi_lender_pair: self.two_lend(),
                        two_way_cross: true,
                        max_pool_steps: 2,
                    }
                }

                /// `listing` in the case's state `k`, whose later moments begin at `later_from_ms`
                /// on the front's clock.
                fn listing(
                    &self,
                    k: usize,
                    listing: FakeListing,
                    later_from_ms: u64,
                ) -> FakeListing {
                    let state = &self.states[k];
                    let later = state
                        .later
                        .as_ref()
                        .unwrap_or(&state.now);
                    let flags = self.flags(k);
                    let own = [0, 1].map(|side| amount(&state.own[side]));
                    let side = |side: FakeSide, own: U256, max_in: u64, route: u64| FakeSide {
                        max_in: U256::from(max_in),
                        credit_route: Some((own, U256::from(route))),
                        custody_most: Some(own),
                        ..side
                    };
                    let steps = |own| FakeSideSteps {
                        capability: self.capability(),
                        custody_max: own,
                        ..FakeSideSteps::second_step_off(2)
                    };
                    FakeListing {
                        credit_mode: 2,
                        bid: side(
                            FakeSide::weth_bid(),
                            own[0],
                            12_000_000_000_000_000_000,
                            2_980_000_000,
                        ),
                        ask: side(
                            FakeSide::weth_ask(),
                            own[1],
                            30_000_000_000,
                            900_000_000_000_000_000,
                        ),
                        lenders: self
                            .lenders
                            .iter()
                            .enumerate()
                            .map(|(id, lender)| FakeLender {
                                tokens: (lender.takes, lender.out),
                                pair: lender.pair,
                                kind: lender.kind,
                                flags: flags[id],
                                ..FakeLender::of(0)
                            })
                            .collect(),
                        swap_steps: Some((steps(own[0]), steps(own[1]))),
                        paid: Some([0, 1].map(|side| FakePaid {
                            now: self.paid(&state.now[side]),
                            later: self.paid(&later[side]),
                            later_from_ms,
                        })),
                        ..listing
                    }
                }

                /// Every size `read` quotes past the pool's own tokens is paid by the case, at the
                /// read and at each later moment, in the steps `read` charges for.
                fn bears_out(
                    listing: &FakeListing,
                    read: &DoorRead,
                    lives_until_ms: u64,
                    what: &str,
                ) {
                    let credit = read.credit.as_ref().unwrap();
                    for (side, samples, from, rungs, until_ms) in [
                        (
                            0,
                            &read.bid,
                            credit.bid_route_from,
                            &credit.bid_rung_gas,
                            read.bid_until_ms,
                        ),
                        (
                            1,
                            &read.ask,
                            credit.ask_route_from,
                            &credit.ask_rung_gas,
                            read.ask_until_ms,
                        ),
                    ] {
                        let paid = &listing.paid.as_ref().unwrap()[side];
                        for (size, _) in samples.iter().filter(|(size, output)| {
                            output.is_some() && from.is_some_and(|from| *size >= from)
                        }) {
                            let Some(RungGas::Stable { class, .. }) = rungs
                                .as_ref()
                                .and_then(|rungs| rungs.get(size))
                            else {
                                continue;
                            };
                            let later = (until_ms > lives_until_ms).then_some(u64::MAX);
                            for ms in once(0).chain(later) {
                                let run = paid
                                    .run(*size, ms)
                                    .unwrap_or_else(|| panic!("{what}: {size} is refused"));
                                assert!(run.fills, "{what}: {size} is refused");
                                let plan = run.plan.unwrap();
                                let steps = match class {
                                    StepGasClass::OwnCoinsCheapFill |
                                    StepGasClass::OwnCoinsNoLenderRead |
                                    StepGasClass::OwnCoinsAfterLenderRead => (None, None),
                                    StepGasClass::OneStep(step) => (Some(*step), None),
                                    StepGasClass::TwoStep(first, second) => {
                                        (Some(*first), Some(*second))
                                    }
                                };
                                if ms == 0 {
                                    assert_eq!((plan.step1, plan.step2), steps, "{what}: {size}");
                                }
                            }
                        }
                    }
                }
            }

            /// The next poll's door of `listing` alone.
            async fn read(polled: &Polled, listing: &FakeListing, head: u64) -> DoorRead {
                let [door] = read_all(polled, &[listing], head)
                    .await
                    .try_into()
                    .unwrap();
                door
            }

            /// The next poll's doors at `polled`'s front, its latest block a new one, `head`.
            async fn read_all(
                polled: &Polled,
                listings: &[&FakeListing],
                head: u64,
            ) -> Vec<DoorRead> {
                {
                    let mut node = polled.node.lock().unwrap();
                    node.listings = listings
                        .iter()
                        .map(|&listing| listing.clone())
                        .collect();
                    node.head_hash = Some(B256::from(U256::from(0xbeef_0000 + head)));
                }
                let hold = Hold {
                    from_ms: (polled.source.clock)(),
                    for_ms: polled.source.hold_ms,
                    max_lag_secs: MAX_READ_LAG_SECS,
                    min_side_ms: 0,
                };
                let decimals =
                    |token: &Address| Some(if *token == weth_address() { 18 } else { 6 });
                polled
                    .source
                    .reader
                    .read(decimals, hold)
                    .await
                    .unwrap()
                    .doors
            }

            /// Case `k` of the shared ones.
            fn case(k: usize) -> Case {
                let Cases { mut cases } =
                    serde_json::from_str(include_str!("testdata/deciding.json")).unwrap();
                cases.swap_remove(k)
            }

            /// Until when each side's sizes that decide stand for the others.
            fn stands(polled: &Polled) -> Vec<Option<tokio::time::Instant>> {
                let kept = polled
                    .source
                    .reader
                    .kept_sides
                    .lock()
                    .unwrap();
                kept.values()
                    .map(|kept| kept.until)
                    .collect()
            }

            /// Lets them stand until `until`, each side's own.
            fn stand(polled: &Polled, until: &[Option<tokio::time::Instant>]) {
                let mut kept = polled
                    .source
                    .reader
                    .kept_sides
                    .lock()
                    .unwrap();
                for (kept, until) in kept.values_mut().zip(until) {
                    kept.until = *until;
                }
            }

            /// The largest size that `samples` quote, and the next above it, which was refused.
            fn end(samples: &[(U256, Option<U256>)]) -> (U256, Option<U256>) {
                let top = samples
                    .iter()
                    .rposition(|(_, output)| output.is_some())
                    .unwrap();
                (
                    samples[top].0,
                    samples
                        .get(top + 1)
                        .map(|(size, _)| *size),
                )
            }

            /// The quotes and the sized plans the node was asked.
            fn asked(polled: &Polled) -> [usize; 2] {
                let node = polled.node.lock().unwrap();
                [&node.door_quotes, &node.swap_steps_sized_calls]
                    .map(|calls| calls.load(Ordering::SeqCst))
            }

            /// A source of `chain` polling its own node, whose listing carries where `carry`, and
            /// that listing with its first later moment on the front's clock.
            async fn polled(chain: Chain, carry: bool) -> (Polled, FakeListing, u64) {
                let config = BookFeedConfig { chain, ..book_config() };
                let stands = chain == Chain::Base;
                let mut listing =
                    if stands { FakeListing::weth_usdc(1) } else { FakeListing::ethereum(1) };
                listing.carry = carry;
                let mut map = next_map(&[(1, carry)]);
                if stands {
                    let mut polled = Polled::new(FakeNode::new(vec![listing.clone()]), map).await;
                    polled.source = source(&polled.urls.0, config, NODE_TIMESTAMP * 1000);
                    return (polled, listing, NODE_TIMESTAMP * 1000 + 1);
                }
                let (node, now_ms) = if chain == Chain::Bsc {
                    map.as_object_mut()
                        .unwrap()
                        .remove("slot");
                    (
                        FakeNode::bnb_second(vec![listing.clone()]),
                        ETHEREUM_NEXT_TIME * 1000 + BNB_HEAD_SUB_MS + 50,
                    )
                } else {
                    (FakeNode::ethereum(vec![listing.clone()]), NOW_MS)
                };
                let mut polled = Polled::new(node, map).await;
                polled.source = source_at(
                    next_block_builder(config, &polled.urls.0, [polled.urls.1.clone()]),
                    now_ms,
                );
                (polled, listing, ETHEREUM_NEXT_TIME * 1000 + 1)
            }

            /// Every case on a chain whose makers store their updates, on Ethereum and on BNB
            /// Chain, where the listing carries and where it doesn't: poll after poll, and after
            /// each change of the pool from the first poll on, the door read is the same whether
            /// every size is asked everything or not, and what it quotes past the pool's own
            /// tokens the case pays. Where one lender of each pair lends and nothing changes, the
            /// first way asks fewer than half the sized plans, and fewer quotes. Where two of a
            /// pair lend it asks fewer quotes alone, and with Lista's every size of everything. The
            /// cases go in four parts, side by side.
            #[rstest]
            #[case::a_word_stands(Chain::Base, false)]
            #[case::ethereum(Chain::Ethereum, true)]
            #[case::bnb_chain(Chain::Bsc, true)]
            #[tokio::test]
            async fn the_sizes_that_decide_give_what_every_size_gives(
                #[case] chain: Chain,
                #[case] carry: bool,
                #[values(0, 1, 2, 3)] part: usize,
            ) {
                let Cases { mut cases } =
                    serde_json::from_str(include_str!("testdata/deciding.json")).unwrap();
                assert_eq!(cases.len(), 30);
                // Where the loan grows as time passes, a size that pays it back whole at the read
                // pays back a part of it later: each state's later moments are the next's.
                let mut grows = cases
                    .iter()
                    .find(|case| {
                        case.name
                            .starts_with("the loan to pay back grows")
                    })
                    .unwrap()
                    .clone();
                for k in 1..grows.states.len() {
                    grows.states[k - 1].later = Some(grows.states[k].now.clone());
                }
                grows
                    .name
                    .push_str(", within a read's life");
                cases.push(grows);
                for case in cases.iter().skip(part).step_by(4) {
                    let (few, base, later_from_ms) = polled(chain, carry).await;
                    // On Ethereum the next block has one time, and a side read for it alone ends
                    // before the block after: only one that ends later was read there.
                    let lives_until_ms =
                        if chain == Chain::Ethereum { later_from_ms + 11_999 } else { 0 };
                    let (mut all, ..) = polled(chain, carry).await;
                    all.source.reader.every_size = true;
                    let mut head = 0;
                    for k in 0..case.states.len() {
                        let listing = case.listing(k, base.clone(), later_from_ms);
                        for poll in 0..3 {
                            let what = format!("{}, state {k}, poll {poll}", case.name);
                            head += 1;
                            // After a read that didn't settle both search how far the sides reach.
                            stand(&all, &stands(&few));
                            let before = [asked(&few), asked(&all)];
                            let got = read(&few, &listing, head).await;
                            let want = read(&all, &listing, head).await;
                            assert_eq!(got, want, "{what}");
                            Case::bears_out(&listing, &got, lives_until_ms, &what);
                            if poll == 2 && case.states[k].later.is_none() {
                                let [few, all] =
                                    [(&few, before[0]), (&all, before[1])].map(|(polled, was)| {
                                        let now = asked(polled);
                                        [now[0] - was[0], now[1] - was[1]]
                                    });
                                let quoted = !got.bid.is_empty() && !got.ask.is_empty();
                                assert!(
                                    if !case.settles(k) {
                                        few == all
                                    } else if case.lends_alone(k) {
                                        !quoted || (few[0] <= all[0] && 2 * few[1] < all[1])
                                    } else {
                                        !quoted || (few[0] < all[0] && few[1] == all[1])
                                    },
                                    "{what}: {few:?} of {all:?}"
                                );
                            }
                        }
                    }
                }
            }

            /// A listing that fills from its pool's own tokens alone reads the same either way, as
            /// its depth falls, as its price begins to fall with time, and as both are back.
            #[rstest]
            #[case::a_word_stands(Chain::Base)]
            #[case::ethereum(Chain::Ethereum)]
            #[case::bnb_chain(Chain::Bsc)]
            #[tokio::test]
            async fn a_listing_without_a_lender_reads_the_same_either_way(#[case] chain: Chain) {
                let (few, base, _) = polled(chain, true).await;
                let (mut all, ..) = polled(chain, true).await;
                all.source.reader.every_size = true;
                let mut lower = base.clone();
                lower.bid.max_in >>= 2usize;
                let falls = FakeListing {
                    aging: FakeAging { bid_drift: 10, ..FakeAging::default() },
                    ..base.clone()
                };
                let mut head = 0;
                for listing in [&base, &lower, &falls, &base] {
                    for poll in 0..3 {
                        head += 1;
                        let got = read(&few, listing, head).await;
                        assert_eq!(got, read(&all, listing, head).await, "{head}, poll {poll}");
                        assert!(got.credit.is_none() && !got.bid.is_empty());
                    }
                }
                assert!(asked(&few)[0] < asked(&all)[0]);
            }

            /// The size a side's own tokens end at is no end of the last read's runs once they
            /// have fallen, and the door may refuse it later, or fill it by the pool's swap: it
            /// reads the same either way.
            #[rstest]
            #[case::refused_later(0, "none")]
            #[case::by_the_route_later(2, "read")]
            #[tokio::test]
            async fn own_tokens_that_fall_are_asked_where_they_end(
                #[case] credit_mode: u8,
                #[case] past: &str,
            ) {
                let (few, _, later_from_ms) = polled(Chain::Base, false).await;
                let (mut all, ..) = polled(Chain::Base, false).await;
                all.source.reader.every_size = true;
                let pays = case(0).paid(&[(String::new(), past.into())]);
                let paid = |now| FakePaid { now, later: pays.clone(), later_from_ms };
                let steps = || FakeSideSteps {
                    capability: case(0).capability(),
                    custody_max: U256::MAX,
                    ..FakeSideSteps::second_step_off(2)
                };
                let mut listing = FakeListing {
                    credit_mode,
                    paid: Some([paid(Vec::new()), paid(Vec::new())]),
                    swap_steps: Some((steps(), steps())),
                    ..FakeListing::walked(1, 0)
                };
                let whole = listing.bid.max_in;
                let mut head = 0;
                for (own, later) in [(whole, whole), (whole >> 2usize, whole >> 3usize)] {
                    listing.bid.credit_route = Some((own, listing.bid.price));
                    listing.bid.custody_most = Some(own);
                    listing.bid_prefix_from = Some((later_from_ms, later));
                    for poll in 0..3 {
                        head += 1;
                        let got = read(&few, &listing, head).await;
                        assert_eq!(got, read(&all, &listing, head).await, "{own}, poll {poll}");
                        let (top, _) = end(&got.bid);
                        assert!(top <= later && later <= top << 1usize, "{top} of {later}");
                    }
                }
            }

            /// A side with none of its own tokens keeps its least size quoted as its price falls,
            /// and is asked no more for it.
            #[tokio::test]
            async fn a_price_that_falls_keeps_the_least_size() {
                let (polled, base, later_from_ms) = polled(Chain::Base, false).await;
                let mut listing = case(0).listing(0, base, later_from_ms);
                listing.bid.credit_route = Some((U256::ZERO, U256::from(2_980_000_000u64)));
                listing.bid.custody_most = Some(U256::ZERO);
                let mut asks = Vec::new();
                for (head, price) in (1..).zip([0, 0, 0, 0, 0, 0, 0, 0, 0, 10, 25]) {
                    let price = 2_980_000_000 - price * 298_000u64;
                    listing.bid.credit_route = Some((U256::ZERO, U256::from(price)));
                    let before = asked(&polled);
                    let got = read(&polled, &listing, head).await;
                    let now = asked(&polled);
                    asks.push([now[0] - before[0], now[1] - before[1]]);
                    assert!(got.bid[0].1.is_some(), "{head}: {:?}", got.bid);
                }
                let most = asks[6..9].iter().max();
                assert!(asks[9..].iter().max() <= most, "{asks:?}");
            }

            /// An ask's least size is in the quote token, which no price moves: a poll that takes
            /// the last one's reach quotes it as low as one that searches it.
            #[tokio::test]
            async fn an_ask_keeps_its_least_size() {
                let (polled, base, later_from_ms) = polled(Chain::Base, false).await;
                let mut listing = case(0).listing(0, base, later_from_ms);
                listing.ask.credit_route =
                    Some((U256::ZERO, U256::from(900_000_000_000_000_000u64)));
                listing.ask.custody_most = Some(U256::ZERO);
                let mut least = Vec::new();
                for head in 1..5 {
                    let got = read(&polled, &listing, head).await;
                    least.push(
                        got.ask
                            .iter()
                            .find(|(_, output)| output.is_some())
                            .unwrap()
                            .0,
                    );
                }
                assert_eq!(least, vec![least[0]; 4]);
            }

            /// Of two lenders of one kind and one pair the second can pay later what the first
            /// pays at the read, and the pool refuse a size under it then. A book that lives until
            /// then quotes nothing there, though each size asked fills at both, for one charge.
            #[rstest]
            #[case::a_word_stands(Chain::Base, false)]
            #[case::ethereum(Chain::Ethereum, true)]
            #[case::bnb_chain(Chain::Bsc, false)]
            #[case::bnb_chain_carries(Chain::Bsc, true)]
            #[tokio::test]
            async fn a_size_refused_later_between_two_lenders_of_a_kind_is_not_quoted(
                #[case] chain: Chain,
                #[case] carry: bool,
            ) {
                let runs = |runs: &[(&str, &str)]| -> Vec<(String, String)> {
                    runs.iter()
                        .map(|&(up_to, paid)| (up_to.into(), paid.into()))
                        .collect()
                };
                let ask = || runs(&[("", "5:0:2")]);
                let lender = |pair, takes, out| Lender { pair, takes, out, kind: 0, flags: 5 };
                let case = Case {
                    name: "one lender hands over to the next".into(),
                    lenders: vec![lender(0, 0, 1), lender(0, 0, 1), lender(1, 1, 0)],
                    states: vec![State {
                        own: ["2000000000000000000".into(), "2000000000".into()],
                        now: [runs(&[("6000000000000000000", "5:0:0"), ("", "5:0:1")]), ask()],
                        later: Some([
                            runs(&[
                                ("4298000000000000000", "5:0:0"),
                                ("4302000000000000000", "none"),
                                ("", "5:0:1"),
                            ]),
                            ask(),
                        ]),
                        flags: None,
                    }],
                };
                let refused = U256::from(4_300_000_000_000_000_000u64);
                let (polled, base, later_from_ms) = polled(chain, carry).await;
                let listing = case.listing(0, base, later_from_ms);
                // On Ethereum a side read for the next block alone ends before the block after.
                let lives_until_ms =
                    later_from_ms + if chain == Chain::Ethereum { 11_999 } else { 0 };
                let mut live_later = 0;
                for head in 1..4 {
                    let got = read(&polled, &listing, head).await;
                    let credit = got.credit.as_ref().unwrap();
                    let ladder = Ladder::of(
                        &got.bid,
                        credit.bid_route_from,
                        credit.bid_rung_gas.as_ref(),
                        credit.holes,
                    );
                    assert!(ladder.last().unwrap().0 > refused, "{head}: {:?}", got.bid);
                    // A poll that asks a size refused later ends its book before then.
                    if got.bid_until_ms > lives_until_ms {
                        live_later += 1;
                        assert!(ladder.quote(refused).is_err(), "{head}: {:?}", got.bid);
                    }
                }
                assert!(live_later > 0);
            }

            /// The front's plan stands for the door at no size where it names another amount than
            /// the door: each such poll serves what the door quotes.
            #[tokio::test]
            async fn a_plan_that_names_another_amount_stands_for_no_size() {
                let (few, base, later_from_ms) = polled(Chain::Base, false).await;
                let (mut all, ..) = polled(Chain::Base, false).await;
                all.source.reader.every_size = true;
                let mut listing = case(0).listing(0, base, later_from_ms);
                let (own, _) = listing.bid.credit_route.unwrap();
                for head in 1..7 {
                    listing.bid_plan_lies = (head > 4).then_some((own, U256::MAX));
                    stand(&all, &stands(&few));
                    let got = read(&few, &listing, head).await;
                    assert_eq!(got, read(&all, &listing, head).await, "{head}");
                    assert_eq!(stands(&few)[1].is_none(), head > 4, "{head}");
                }
            }

            /// Where the next size refused lies more than a quarter over a route's end, that end
            /// isn't kept: the next poll searches again how far it reaches.
            #[tokio::test]
            async fn an_end_far_under_the_next_refusal_is_searched_again() {
                let mut far = 0;
                for top in (3_000..9_000).step_by(250) {
                    let (polled, base, later_from_ms) = polled(Chain::Base, false).await;
                    let mut listing = case(0).listing(0, base, later_from_ms);
                    listing.bid.credit_route = Some((U256::ZERO, U256::from(2_980_000_000u64)));
                    listing.bid.custody_most = Some(U256::ZERO);
                    listing.paid.as_mut().unwrap()[0].now[0].up_to =
                        U256::from(top) * U256::from(10u8).pow(U256::from(15u8));
                    let mut calls = Vec::new();
                    let mut keeps = true;
                    for head in 1..3 {
                        let before = asked(&polled)[0];
                        let got = read(&polled, &listing, head).await;
                        calls.push(asked(&polled)[0] - before);
                        if head == 1 {
                            keeps = [&got.bid, &got.ask]
                                .into_iter()
                                .all(|side| {
                                    let (top, refused) = end(side);
                                    refused.is_some_and(|refused| refused - top <= top >> 2usize)
                                });
                        }
                    }
                    far += u8::from(!keeps);
                    assert_eq!(2 * calls[1] < calls[0], keeps, "{top}: {calls:?}");
                }
                assert!((1..24).contains(&far), "{far}");
            }

            /// The poll after one that didn't settle searches how far each side reaches and asks
            /// every size everything, and the one after that a few.
            #[tokio::test]
            async fn a_read_that_did_not_settle_is_whole_the_next_time() {
                let (polled, base, later_from_ms) = polled(Chain::Base, false).await;
                let case = case(1);
                let mut asks = Vec::new();
                for (head, state) in (1..).zip([0, 0, 0, 1, 1, 1]) {
                    let listing = case.listing(state, base.clone(), later_from_ms);
                    let before = (asked(&polled), polled._servers.0.request_count());
                    read(&polled, &listing, head).await;
                    let now = (asked(&polled), polled._servers.0.request_count());
                    asks.push([now.0[0] - before.0[0], now.0[1] - before.0[1], now.1 - before.1]);
                }
                let [first, _, few, _, next, after] =
                    <[_; 6]>::try_from(asks.as_slice()).expect("six polls");
                assert!(next[2] == first[2] && next[1] > 2 * few[1], "{asks:?}");
                assert!(after[2] == few[2] && 2 * after[1] < next[1], "{asks:?}");
            }

            /// A route that comes to reach much further is quoted as far as one that is searched
            /// on every poll within three polls.
            #[rstest]
            #[case::twice_as_far("6200000000000000000")]
            #[case::to_the_whole_depth("")]
            #[tokio::test]
            async fn a_route_that_grows_is_found(#[case] up_to: &str) {
                let (few, base, later_from_ms) = polled(Chain::Base, false).await;
                let (searches, ..) = polled(Chain::Base, false).await;
                let case = case(1);
                for (head, state) in (1..5).zip([1; 4]) {
                    let listing = case.listing(state, base.clone(), later_from_ms);
                    read(&few, &listing, head).await;
                    read(&searches, &listing, head).await;
                }
                let mut listing = case.listing(1, base, later_from_ms);
                for run in {
                    let paid = &mut listing.paid.as_mut().unwrap()[0];
                    [&mut paid.now[0], &mut paid.later[0]]
                } {
                    run.up_to = amount(up_to);
                }
                let mut tops = Vec::new();
                for head in 5..8 {
                    stand(&searches, &[None; 2]);
                    let [few, all] =
                        [read(&few, &listing, head).await, read(&searches, &listing, head).await]
                            .map(|read| end(&read.bid).0);
                    tops.push((few, all));
                }
                let (few, all) = tops[2];
                assert!(few + (few >> 6usize) >= all, "{tops:?}");
            }

            /// What was kept of a listing goes with it.
            #[tokio::test]
            async fn a_listing_that_has_left_keeps_nothing() {
                let (polled, base, _) = polled(Chain::Base, false).await;
                let other = FakeListing { id: 2, door_listing: 2, ..FakeListing::weth_usdc(2) };
                assert_eq!(
                    read_all(&polled, &[&base, &other], 1)
                        .await
                        .len(),
                    2
                );
                assert_eq!(stands(&polled).len(), 4);

                read(&polled, &base, 2).await;

                assert_eq!(stands(&polled).len(), 2);
            }

            /// How far a side reaches is searched again on each poll until something past what its
            /// door reports is refused, but not where that report is the maker's whole depth.
            #[rstest]
            #[case::the_whole_depth(false)]
            #[case::its_own_tokens_alone(true)]
            #[tokio::test]
            async fn a_side_that_fills_its_depth_is_not_searched_again(#[case] own_alone: bool) {
                let (polled, ..) = polled(Chain::Base, false).await;
                let steps = || FakeSideSteps {
                    custody_max: U256::MAX,
                    ..FakeSideSteps::second_step_off(1)
                };
                let mut listing = FakeListing {
                    credit_mode: 2,
                    swap_steps: Some((steps(), steps())),
                    ..FakeListing::walked(1, 0)
                };
                if own_alone {
                    for side in [&mut listing.bid, &mut listing.ask] {
                        side.custody_most = Some(side.max_in >> 1usize);
                    }
                }
                let mut requests = Vec::new();
                for head in 1..5 {
                    let before = polled._servers.0.request_count();
                    read(&polled, &listing, head).await;
                    requests.push(polled._servers.0.request_count() - before);
                }

                assert_eq!(requests, if own_alone { [8; 4] } else { [6, 4, 4, 4] });
            }

            /// A listing can come to read a price print between two polls: the next asks it every
            /// size everything, whatever else of it changed and whether its print outlives the
            /// book.
            #[rstest]
            #[case::lapsing_within_the_life(3_100, 2, |_: &mut FakeListing| ())]
            #[case::outliving_it(60_000, 2, |_: &mut FakeListing| ())]
            #[case::as_its_credit_ends(3_100, 2, |listing: &mut FakeListing| listing.credit_mode = 0)]
            #[case::as_its_steps_go(3_100, 2, |listing: &mut FakeListing| listing.swap_steps = None)]
            #[case::without_credit(3_100, 0, |_: &mut FakeListing| ())]
            #[tokio::test]
            async fn a_listing_that_comes_to_read_a_print_is_asked_in_full(
                #[case] print_left: u64,
                #[case] credit_mode: u8,
                #[case] change: fn(&mut FakeListing),
            ) {
                // The first pays a loan back on the one side and takes one on the other: after one
                // read the ends of its runs are few, its largest size late among all of them.
                for (of, polls) in [(16, 1), (0, 3)] {
                    let (few, base, later_from_ms) = polled(Chain::Base, false).await;
                    let (mut all, ..) = polled(Chain::Base, false).await;
                    all.source.reader.every_size = true;
                    let mut listing = case(of).listing(0, base, later_from_ms);
                    listing.credit_mode = credit_mode;
                    for head in 1..=polls {
                        read(&few, &listing, head).await;
                        read(&all, &listing, head).await;
                    }
                    listing.fence = FENCE_PRINT;
                    listing.print_ends_ms = Some(NODE_TIMESTAMP * 1000 + print_left);
                    change(&mut listing);
                    let before = [asked(&few), asked(&all)];

                    let got = read(&few, &listing, 4).await;

                    assert_eq!(got, read(&all, &listing, 4).await);
                    for side in [&got.bid, &got.ask] {
                        assert!(side
                            .iter()
                            .any(|(_, output)| output.is_some()));
                    }
                    let after = [asked(&few), asked(&all)];
                    assert_eq!(after[0][0] - before[0][0], after[1][0] - before[1][0]);
                }
            }

            /// A size that the door refuses at one second of a print's life is not quoted, though
            /// it fills at the read and at the life's end, and though the route refused a larger
            /// one all along.
            #[tokio::test]
            async fn a_size_refused_at_one_second_is_not_quoted() {
                let (polled, base, later_from_ms) = polled(Chain::Base, false).await;
                let mut listing = case(4).listing(0, base, later_from_ms);
                for paid in listing.paid.as_mut().unwrap() {
                    paid.later = paid.now.clone();
                }
                listing.fence = FENCE_PRINT;
                listing.print_ends_ms = Some(NODE_TIMESTAMP * 1000 + 60_000);
                let (top, refused) = end(&read(&polled, &listing, 1).await.bid);
                assert!(refused.is_some());
                let second = NODE_TIMESTAMP * 1000 + 1_000;
                listing.bid_refused = Some((second, second + 1_000, top, U256::MAX));

                let got = read(&polled, &listing, 2).await;

                assert!(end(&got.bid).0 < top, "{:?}", got.bid);
            }

            /// Once a listing's credit mode is switched off, the next poll asks it no size that its
            /// route alone reached: it reads as a listing that never had a mode.
            #[tokio::test]
            async fn a_listing_whose_credit_ends_keeps_no_reach() {
                let (once, base, later_from_ms) = polled(Chain::Base, false).await;
                let (never, ..) = polled(Chain::Base, false).await;
                let mut listing = case(0).listing(0, base, later_from_ms);
                for head in 1..4 {
                    read(&once, &listing, head).await;
                }
                listing.credit_mode = 0;

                let got = read(&once, &listing, 4).await;

                assert_eq!(got, read(&never, &listing, 4).await);
                assert!(!got.bid.is_empty() && !got.ask.is_empty());
            }

            /// Every size is asked everything again after [`EVERY_SIZE`], and on each poll where
            /// the pool has a safety hook or names no steps, or where a lender is of a kind not
            /// known or didn't answer.
            #[rstest]
            #[case::a_moment_later(|_: &mut FakeListing| (), false, false)]
            #[case::ten_seconds_later(|_: &mut FakeListing| (), true, true)]
            #[case::a_safety_hook(|listing: &mut FakeListing| listing.safety_hooks = 1, false, true)]
            #[case::hooks_unanswered(
                |listing: &mut FakeListing| listing.pool_answers = vec![(PoolView::SafetyHooks, None)],
                false,
                true
            )]
            #[case::no_steps(|listing: &mut FakeListing| listing.swap_steps = None, false, true)]
            #[case::a_lender_not_known(
                |listing: &mut FakeListing| listing.lenders.push(FakeLender {
                    pair: 2,
                    tokens: (0, 1),
                    ..FakeLender::of(40)
                }),
                false,
                true
            )]
            #[case::a_lender_unanswered(
                |listing: &mut FakeListing| {
                    listing.lenders.push(FakeLender { pair: 2, tokens: (0, 1), ..FakeLender::of(0) });
                    listing.pool_answers = vec![(PoolView::Lender(2), None)];
                },
                false,
                true
            )]
            #[case::a_further_lender_known(
                |listing: &mut FakeListing| listing.lenders.push(FakeLender {
                    pair: 2,
                    tokens: (0, 1),
                    ..FakeLender::of(0)
                }),
                false,
                false
            )]
            #[tokio::test]
            async fn every_size_is_asked_again(
                #[case] change: fn(&mut FakeListing),
                #[case] later: bool,
                #[case] whole: bool,
            ) {
                let (few, base, later_from_ms) = polled(Chain::Base, false).await;
                let (mut all, ..) = polled(Chain::Base, false).await;
                all.source.reader.every_size = true;
                let mut listing = case(0).listing(0, base, later_from_ms);
                change(&mut listing);
                for head in 1..4 {
                    read(&few, &listing, head).await;
                    read(&all, &listing, head).await;
                }
                if later {
                    for kept in few
                        .source
                        .reader
                        .kept_sides
                        .lock()
                        .unwrap()
                        .values_mut()
                    {
                        kept.until = Some(tokio::time::Instant::now());
                    }
                }
                let before = [asked(&few), asked(&all)];

                read(&few, &listing, 4).await;
                read(&all, &listing, 4).await;

                let [few, all] = [(asked(&few), before[0]), (asked(&all), before[1])]
                    .map(|(now, was)| [now[0] - was[0], now[1] - was[1]]);
                // One that searches anew how far each side reaches asks more.
                assert_eq!(few[0] >= all[0] && few[1] >= all[1], whole, "{few:?} of {all:?}");
            }
        }
    }

    /// What a poll looks at before it asks the doors anything (`look.rs`).
    mod looks {
        use super::{
            swap_steps::{steps_on, two_sided_credit},
            *,
        };
        use crate::{
            pamm::protocols::efficient_prop::{
                look::LENDER_READ_GAS,
                steps::StepOp,
                test_support::{Once, IMPLEMENTATION},
            },
            snapshot_feed::http::test_support::MockHttpServer,
        };

        /// The implementation the front is upgraded to, which its deployment names too.
        const NEXT: Address = Address::repeat_byte(0x1b);

        /// A source whose whole reads are due again only where a look finds one moved, and its
        /// node.
        struct Watched {
            source: EfficientPropBookSource,
            node: Arc<Mutex<FakeNode>>,
            server: MockHttpServer,
        }

        impl Watched {
            /// As its first two polls leave it: the first read of a pool has nothing yet that a
            /// look can be held against.
            async fn on(chain: Chain, node: FakeNode) -> Self {
                let config = BookFeedConfig { chain, ..book_config() };
                let node = Arc::new(Mutex::new(node));
                let server = FakeNode::spawn_shared(Arc::clone(&node)).await;
                let deployment = EfficientPropDeployment {
                    implementations: [IMPLEMENTATION, NEXT]
                        .map(bytes)
                        .to_vec(),
                    ..deployment()
                };
                let mut source =
                    known_source(feed_builder(config, server.url()).with_deployment(deployment));
                source.reader.whole_every = Duration::MAX;
                source.reader.lenders_every = Duration::ZERO;
                let watched = Self { source, node, server };
                for _ in 0..2 {
                    assert_eq!(watched.poll().await.1, PollOutcome::Sampled);
                }
                watched
            }

            async fn base(listing: FakeListing) -> Self {
                Self::on(Chain::Base, FakeNode::new(vec![listing])).await
            }

            async fn poll(&self) -> (HashMap<String, Book>, PollOutcome) {
                let (snapshot, outcome) = self.source.poll().await.unwrap();
                (Arc::try_unwrap(snapshot.books).unwrap(), outcome)
            }

            fn change(&self, change: impl FnOnce(&mut FakeNode)) {
                change(&mut self.node.lock().unwrap());
            }
        }

        /// What a sale of 1 WETH is paid.
        fn paid(books: &HashMap<String, Book>) -> BigUint {
            state_of(books, 1)
                .get_amount_out(eth(1_000), &weth(), &usdc())
                .unwrap()
                .amount
        }

        /// A poll that finds nothing moved asks no door: it's one request of one `eth_call`, and
        /// publishes the last read again.
        #[tokio::test]
        async fn a_quiet_listing_is_asked_no_quote() {
            let watched = Watched::base(FakeListing::weth_usdc(1)).await;
            let (counts, quotes) = {
                let node = watched.node.lock().unwrap();
                (asked(&node), Arc::clone(&node.door_quotes))
            };
            let (before, requests) = (counts(), watched.server.request_count());
            let quotes_before = quotes.load(Ordering::SeqCst);

            let (books, outcome) = watched.poll().await;

            assert_eq!(outcome, PollOutcome::Reused);
            assert_eq!(ids_of(&books), ids([1]));
            let after = counts();
            assert_eq!([0, 1, 2].map(|count| after[count] - before[count]), [14, 1, 0]);
            assert_eq!(watched.server.request_count() - requests, 1);
            assert_eq!(quotes.load(Ordering::SeqCst), quotes_before);
        }

        /// The poll after a maker's post serves it, on each chain whose makers store their words;
        /// so it does after a fill, which moves other words of the listing's record, and after an
        /// upgrade of the front.
        #[rstest]
        #[case::a_post(|node: &mut FakeNode| node.listings[0].maker_ms += 1)]
        #[case::a_fill(|node: &mut FakeNode| node.listings[0].conf_mul += 1)]
        #[case::an_upgrade(|node: &mut FakeNode| {
            node.implementation = NEXT;
            node.pinned_implementation = NEXT;
        })]
        #[tokio::test]
        async fn a_post_between_two_whole_polls_is_served_after_one_look(
            #[case] moves: fn(&mut FakeNode),
            #[values(Chain::Base, Chain::Arbitrum, Chain::Robinhood)] chain: Chain,
        ) {
            let listings = vec![FakeListing::weth_usdc(1)];
            let node = if chain == Chain::Base {
                FakeNode::new(listings)
            } else {
                FakeNode { chain_id: chain.id(), ..FakeNode::arbitrum(listings) }
            };
            let watched = Watched::on(chain, node).await;
            let price =
                |node: &mut FakeNode| node.listings[0].bid.price = U256::from(2_980_000_000u64);

            // The door's price alone, which nothing a look reads shows.
            watched.change(price);
            let (books, outcome) = watched.poll().await;
            assert_eq!((paid(&books), outcome), (2_990_000_000u64.into(), PollOutcome::Reused));

            watched.change(moves);
            let (books, outcome) = watched.poll().await;

            assert_eq!((paid(&books), outcome), (2_980_000_000u64.into(), PollOutcome::Sampled));
            assert_eq!(watched.poll().await.1, PollOutcome::Reused);
        }

        /// A stop ends the books it refuses at the next poll, though a listing's view shows its own
        /// alone.
        #[rstest]
        #[case::of_the_front(|node: &mut FakeNode| node.front_settings = U256::from(1u8) << 160)]
        #[case::of_its_pool(|node: &mut FakeNode| node.listings[0].stops = [true, false])]
        #[case::of_its_pools_risk(|node: &mut FakeNode| node.listings[0].stops = [false, true])]
        #[case::of_the_listing(|node: &mut FakeNode| node.listings[0].retired = true)]
        #[tokio::test]
        async fn a_stop_ends_its_books_at_the_next_look(
            #[case] stops: fn(&mut FakeNode),
            #[values(FakeListing::weth_usdc(1), two_sided_credit())] listing: FakeListing,
        ) {
            let watched = Watched::base(listing).await;
            assert_eq!(watched.poll().await.1, PollOutcome::Reused);

            watched.change(stops);

            assert!(watched.poll().await.0.is_empty());
        }

        /// A stop of the router a pool's lenders sit at, which no quote shows, takes the sizes that
        /// need a new loan out of the next book: those that pay one back or free a pledge stay, and
        /// what the pool holds itself. A pool that doesn't name its steps keeps its own coins
        /// alone.
        #[rstest]
        #[case::a_first_loan(Some(StepOp::BorrowFirst), false)]
        #[case::a_further_loan(Some(StepOp::BorrowOwing), false)]
        #[case::a_loan_paid_in_part(Some(StepOp::RepayPartial), true)]
        #[case::a_loan_paid_whole(Some(StepOp::RepayFullAndFree), true)]
        #[case::a_pledge_freed(Some(StepOp::FreeZeroDebtPledge), true)]
        #[case::unnamed(None, false)]
        #[tokio::test]
        async fn a_stop_of_the_router_leaves_out_every_new_loan(
            #[case] op: Option<StepOp>,
            #[case] stays: bool,
        ) {
            let mut listing = two_sided_credit();
            match op {
                Some(op) => {
                    for ask in [false, true] {
                        steps_on(&mut listing, ask)
                            .step1
                            .as_mut()
                            .unwrap()
                            .op = op;
                    }
                }
                None => listing.swap_steps = None,
            }
            let watched = Watched::base(listing).await;
            let quoted = |books: &HashMap<String, Book>| {
                let sizes = [
                    (
                        SwapDirection::BaseToQuote,
                        50_000_000_000_000_000u64,
                        800_000_000_000_000_000,
                    ),
                    (SwapDirection::QuoteToBase, 150_000_000, 2_400_000_000),
                ];
                sizes.map(|(direction, own, lent)| {
                    [own, lent].map(|size| {
                        charged(state_of(books, 1), direction, U256::from(size)).is_ok()
                    })
                })
            };
            assert_eq!(quoted(&watched.poll().await.0), [[true; 2]; 2]);

            watched.change(|node| node.router_stopped = true);

            assert_eq!(quoted(&watched.poll().await.0), [[true, stays]; 2]);
        }

        /// What a lender can lend, or give back of a pledge, starts a whole read where it falls
        /// under the most that the doors' samples pay past what the pool holds of that token: a
        /// loan pays its own token, a pledge freed its own. What moves above it starts none.
        #[rstest]
        #[tokio::test]
        async fn a_lenders_cash_below_the_largest_need_starts_a_whole_poll(
            #[values(0, 1)] lender: usize,
            #[values(0, 1)] of_its_pledge: usize,
            #[values(0, 1)] under: u8,
        ) {
            let listing = two_sided_credit();
            let watched = Watched::base(listing.clone()).await;
            let (books, _) = watched.poll().await;
            let (pledge, loan) = listing.lenders[lender].tokens;
            let paid = [loan, pledge][of_its_pledge];
            // Token 1 is the quote, which a sale of the base is paid.
            let direction =
                if paid == 1 { SwapDirection::BaseToQuote } else { SwapDirection::QuoteToBase };
            let (_, most) = *state_of(&books, 1)
                .side(direction)
                .points()
                .last()
                .unwrap();
            let (held, _) = listing
                .custody(paid, NODE_TIMESTAMP * 1000)
                .unwrap();
            assert!(most > held);

            watched.change(|node| {
                node.listings[0].lenders[lender].cash[of_its_pledge] =
                    most - held - U256::from(under);
            });

            let expected = if under == 0 { PollOutcome::Reused } else { PollOutcome::Sampled };
            assert_eq!(watched.poll().await.1, expected);
            assert_eq!(watched.poll().await.1, PollOutcome::Reused);
        }

        /// What the lenders have left is looked at once their last answers are due, and until then
        /// those stand: a whole read that something else sets off meanwhile is held against them.
        #[tokio::test]
        async fn what_lenders_have_left_is_held_against_their_last_answers() {
            let mut watched = Watched::base(two_sided_credit()).await;
            let counts = asked(&watched.node.lock().unwrap());
            watched.source.reader.lenders_every = Duration::MAX;
            watched.change(|node| node.listings[0].lenders[0].cash = [U256::ZERO; 2]);
            let before = counts();

            assert_eq!(watched.poll().await.1, PollOutcome::Reused);

            assert_eq!(counts()[1] - before[1], 1);
            watched.change(|node| node.listings[0].maker_ms += 1);
            assert_eq!(watched.poll().await.1, PollOutcome::Sampled);
            watched.source.reader.lenders_every = Duration::ZERO;
            assert_eq!(watched.poll().await.1, PollOutcome::Sampled);
            // Asked by a look that finds nothing moved, they are due again that much later.
            tokio::time::sleep(Duration::from_millis(500)).await;
            assert_eq!(watched.poll().await.1, PollOutcome::Reused);
            watched.source.reader.lenders_every = Duration::from_millis(500);
            let before = counts();
            assert_eq!(watched.poll().await.1, PollOutcome::Reused);
            assert_eq!(counts()[1] - before[1], 1);
        }

        /// Two listings of one pool draw on the same lender, so the larger need of the two counts.
        #[rstest]
        #[tokio::test]
        async fn a_lender_of_two_listings_is_held_to_the_larger_need(
            #[values(0, 1)] larger: usize,
        ) {
            let mut listings = [1, 2].map(|id| {
                let FakeListing { door_listing, desk, word_index, .. } = FakeListing::weth_usdc(id);
                let pool = own_pool(1);
                FakeListing { id, door_listing, desk, word_index, pool, ..two_sided_credit() }
            });
            listings[1 - larger].bid.max_in /= U256::from(2u8);
            let watched = Watched::on(Chain::Base, FakeNode::new(listings.to_vec())).await;
            let (books, _) = watched.poll().await;
            let most = [1, 2].map(|id| {
                state_of(&books, id)
                    .side(SwapDirection::BaseToQuote)
                    .points()
                    .last()
                    .unwrap()
                    .1
            });
            assert!(most[larger] > most[1 - larger]);
            let (held, _) = listings[0]
                .custody(1, NODE_TIMESTAMP * 1000)
                .unwrap();

            // Token 1 is lent by the first lender.
            watched.change(|node| {
                for listing in &mut node.listings {
                    listing.lenders[0].cash[0] = most[larger] - held - U256::from(1u8);
                }
            });

            assert_eq!(watched.poll().await.1, PollOutcome::Sampled);
        }

        /// A lender the pool takes on later has nothing yet that a look can be held against at the
        /// first read that finds it, so the next one is whole too.
        #[tokio::test]
        async fn a_lender_taken_on_later_is_looked_at_from_its_second_read() {
            let watched = Watched::base(two_sided_credit()).await;
            watched.change(|node| {
                node.listings[0]
                    .lenders
                    .push(FakeLender::of(0));
                node.listings[0].maker_ms += 1;
            });

            let mut outcomes = Vec::new();
            for _ in 0..3 {
                outcomes.push(watched.poll().await.1);
            }

            use PollOutcome::{Reused, Sampled};
            assert_eq!(outcomes, [Sampled, Sampled, Reused]);
            watched.change(|node| node.listings[0].lenders[2].cash = [U256::ZERO; 2]);
            assert_eq!(watched.poll().await.1, Sampled);
        }

        /// A lender that burns all the gas its `eth_call` is given leaves every lender of that call
        /// unread, as a node does that refuses the call, and nothing else: the stops are seen all
        /// the same, no price rests on it, and what lenders have left waits for the next whole
        /// read.
        #[rstest]
        #[case::within_its_gas(LENDER_READ_GAS, u64::MAX, PollOutcome::Sampled)]
        #[case::four_times_its_gas(4 * LENDER_READ_GAS, u64::MAX, PollOutcome::Reused)]
        #[case::all_of_it(u64::MAX / 2, u64::MAX, PollOutcome::Reused)]
        #[case::refused(0, LENDER_READ_GAS, PollOutcome::Reused)]
        #[tokio::test]
        async fn a_lender_that_burns_its_gas_hides_no_stop(
            #[case] read_gas: u64,
            #[case] gas_cap: u64,
            #[case] once_empty: PollOutcome,
        ) {
            let mut listing = two_sided_credit();
            let quiet = Watched::base(listing.clone())
                .await
                .poll()
                .await
                .0;
            listing.lenders[1].read_gas = read_gas;
            let node = FakeNode { gas_cap, ..FakeNode::new(vec![listing]) };
            let watched = Watched::on(Chain::Base, node).await;
            let (books, outcome) = watched.poll().await;
            assert_eq!(outcome, PollOutcome::Reused);
            for direction in [SwapDirection::BaseToQuote, SwapDirection::QuoteToBase] {
                let [side, unburnt] = [&books, &quiet].map(|books| {
                    state_of(books, 1)
                        .side(direction)
                        .points()
                });
                assert_eq!(side, unburnt);
            }

            watched.change(|node| node.listings[0].lenders[0].cash = [U256::ZERO; 2]);
            assert_eq!(watched.poll().await.1, once_empty);

            watched.change(|node| node.listings[0].stops = [true, false]);
            assert!(watched.poll().await.0.is_empty());
        }

        /// The most lenders a pool has are looked at in two `eth_call`s beside the first, each
        /// within the gas a node grants one, however much of its share each takes.
        #[tokio::test]
        async fn sixty_four_lenders_are_looked_at_in_two_calls() {
            let lender = FakeLender { read_gas: LENDER_READ_GAS, ..FakeLender::of(0) };
            let watched = Watched::base(credit_on(1, vec![lender; 64])).await;
            let counts = asked(&watched.node.lock().unwrap());
            let (before, requests) = (counts(), watched.server.request_count());

            assert_eq!(watched.poll().await.1, PollOutcome::Reused);

            assert_eq!(counts()[1] - before[1], 3);
            assert_eq!(watched.server.request_count() - requests, 1);
            watched.change(|node| node.listings[0].lenders[63].cash = [U256::ZERO; 2]);
            assert_eq!(watched.poll().await.1, PollOutcome::Sampled);
        }

        /// A poll that fails leaves no read to hand out again: the next one reads the doors whole,
        /// though nothing moved.
        #[tokio::test]
        async fn a_failed_look_is_followed_by_a_whole_poll() {
            let watched = Watched::base(FakeListing::weth_usdc(1)).await;
            let refusal = Once { holds: Vec::new(), skip: 0, takes: None };
            watched.change(|node| node.once = Arc::new(Mutex::new(Some(refusal))));

            assert!(watched.source.poll().await.is_err());

            assert_eq!(watched.poll().await.1, PollOutcome::Sampled);
            assert_eq!(watched.poll().await.1, PollOutcome::Reused);
        }

        /// A backend a block behind the last one answers the post before the one served: the later
        /// read stands.
        #[tokio::test]
        async fn an_older_blocks_answer_keeps_the_last_read() {
            let watched = Watched::base(FakeListing::weth_usdc(1)).await;

            watched.change(|node| {
                node.block -= 1;
                node.listings[0].maker_ms -= 1;
                node.listings[0].bid.price = U256::from(2_980_000_000u64);
            });

            let (books, outcome) = watched.poll().await;
            assert_eq!((paid(&books), outcome), (2_990_000_000u64.into(), PollOutcome::Reused));
        }

        /// A read handed out again keeps the end it was sampled to hold until, 8 s after its poll
        /// began, on the front's clock: so for 2 s it can still be served until it's withdrawn and
        /// land. The node, 3 s behind here, isn't taken for one that stopped, as each look finds a
        /// later block.
        #[rstest]
        #[case::while_it_holds(2, 2, None)]
        #[case::past_it(3, 3, Some("too late"))]
        #[case::a_front_a_second_ahead(2, 6, Some("too late"))]
        #[tokio::test]
        async fn a_read_handed_out_again_keeps_its_own_end(
            #[case] now_s: u64,
            #[case] block_s: u64,
            #[case] refusal: Option<&str>,
        ) {
            let node = FakeNode::new(vec![FakeListing::weth_usdc(1)]);
            let node = FakeNode { timestamp: NODE_TIMESTAMP - 3, ..node };
            let mut watched = Watched::on(Chain::Base, node).await;
            watched.change(|node| {
                node.block += 1;
                node.timestamp += block_s;
            });
            watched.source.clock = Arc::new(move || (NODE_TIMESTAMP + now_s) * 1000);

            let polled = watched.source.poll().await;

            match refusal {
                None => assert_eq!(polled.unwrap().1, PollOutcome::Reused),
                Some(refusal) => {
                    let error = polled.err().unwrap().to_string();
                    assert!(error.contains(refusal), "{error}");
                }
            }
        }

        /// A whole read that the feed refuses, as one of a block before the last, is not handed out
        /// again by a look that finds a later block.
        #[tokio::test]
        async fn a_read_refused_for_its_block_is_not_handed_out_again() {
            let mut watched = Watched::base(FakeListing::weth_usdc(1)).await;
            watched.source.reader.whole_every = Duration::ZERO;
            watched.change(|node| {
                node.block -= 1;
                node.listings[0].bid.price = U256::from(2_980_000_000u64);
            });
            let refused = watched
                .source
                .poll()
                .await
                .err()
                .unwrap()
                .to_string();
            assert!(refused.contains("older than block"), "{refused}");
            watched.source.reader.whole_every = Duration::MAX;
            watched.change(|node| {
                node.block += 1;
                node.listings[0].bid.price = U256::from(2_990_000_000u64);
            });

            let (books, outcome) = watched.poll().await;

            assert_eq!((paid(&books), outcome), (2_990_000_000u64.into(), PollOutcome::Sampled));
        }

        /// A post on a listing of a token the feed was not given asks nothing of the others' doors;
        /// one on a listing it serves does.
        #[rstest]
        #[case::of_a_token_not_given(1, PollOutcome::Reused)]
        #[case::served(0, PollOutcome::Sampled)]
        #[tokio::test]
        async fn a_post_on_a_pair_the_feed_does_not_trade_sets_off_no_read(
            #[case] posted: usize,
            #[case] outcome: PollOutcome,
        ) {
            let other =
                FakeListing { base: Address::repeat_byte(0x77), ..FakeListing::weth_usdc(2) };
            let node = FakeNode::new(vec![FakeListing::weth_usdc(1), other]);
            let watched = Watched::on(Chain::Base, node).await;

            watched.change(|node| node.listings[posted].maker_ms += 1);

            let (books, polled) = watched.poll().await;
            assert_eq!((ids_of(&books), polled), (ids([1]), outcome));
        }

        /// A listing that reads a price print, whose posts no look sees, is read whole every 250
        /// ms; one that reads none waits for its own time.
        #[rstest]
        #[case::a_print(FENCE_PRINT, PollOutcome::Sampled)]
        #[case::none(FENCE_WORD, PollOutcome::Reused)]
        #[tokio::test]
        async fn a_listing_with_a_print_is_read_whole_every_250_ms(
            #[case] fence: u64,
            #[case] outcome: PollOutcome,
        ) {
            let watched = Watched::base(FakeListing { fence, ..FakeListing::weth_usdc(1) }).await;

            tokio::time::sleep(Duration::from_millis(250)).await;

            assert_eq!(watched.poll().await.1, outcome);
        }

        /// A read that the node left out an answer of is handed out again as any other, for 250 ms:
        /// a word it never answers keeps no poll whole.
        #[tokio::test]
        async fn a_read_answered_in_part_is_read_whole_every_250_ms() {
            let unread = FakeListing { unread_words: vec![13], ..FakeListing::weth_usdc(2) };
            let watched =
                Watched::on(Chain::Base, FakeNode::new(vec![FakeListing::weth_usdc(1), unread]))
                    .await;
            let whole = watched
                .source
                .reader
                .last_whole
                .sooner();
            assert_eq!(whole, Some(true));

            tokio::time::sleep(Duration::from_millis(250)).await;

            let (books, outcome) = watched.poll().await;
            assert_eq!((ids_of(&books), outcome), (ids([1, 2]), PollOutcome::Sampled));
        }

        /// Polls that posts keep whole don't put off the search for new listings, which a look
        /// leaves out.
        #[tokio::test]
        async fn a_new_listing_is_found_while_posts_keep_every_poll_whole() {
            let mut watched = Watched::base(FakeListing::weth_usdc(1)).await;
            watched.source.reader.whole_every = Duration::from_millis(200);
            let new = FakeListing { desk: 1, word_index: 1, ..FakeListing::weth_usdc(20) };
            watched.change(|node| node.listings.push(new));

            let found = async {
                loop {
                    watched.change(|node| node.listings[0].maker_ms += 1);
                    if ids_of(&watched.poll().await.0) == ids([1, 20]) {
                        break;
                    }
                }
            };

            assert!(tokio::time::timeout(Duration::from_secs(20), found)
                .await
                .is_ok());
        }

        /// A read is handed out again for half a poll's own timeout at the most, so that it's
        /// never too old to serve.
        #[rstest]
        #[case::by_default(2_000, WHOLE_EVERY)]
        #[case::a_short_timeout(500, Duration::from_millis(250))]
        fn a_kept_read_is_handed_out_until_it_is_too_old(
            #[case] timeout_ms: u64,
            #[case] whole_every: Duration,
        ) {
            let feed = feed_builder(book_config(), "http://node".to_string())
                .feed_config(HttpFeedConfig {
                    request_timeout: Duration::from_millis(timeout_ms),
                    ..EfficientPropFeedBuilder::default_feed_config(Chain::Base)
                })
                .build()
                .unwrap();

            assert_eq!(feed.source.reader.whole_every, whole_every);
            assert_eq!(feed.source.reader.lenders_every, Duration::from_millis(250));
        }
    }

    /// The front a new builder names on every chain, and the fronts a caller names.
    mod deployments {
        use alloy::primitives::keccak256;

        use super::*;
        use crate::pamm::protocols::efficient_prop::test_support::IMPLEMENTATION;

        /// A deployment naming the zero address as its front, its factory or an implementation
        /// does not build: no front answers there.
        #[rstest]
        #[case::front(EfficientPropDeployment { front: bytes(Address::ZERO), ..deployment() })]
        #[case::factory(EfficientPropDeployment { factory: bytes(Address::ZERO), ..deployment() })]
        #[case::implementation(EfficientPropDeployment {
            implementations: vec![bytes(Address::ZERO)],
            ..deployment()
        })]
        fn a_deployment_naming_the_zero_address_does_not_build(
            #[case] unset: EfficientPropDeployment,
        ) {
            let builder = feed_builder(book_config(), "http://node".into()).with_deployment(unset);

            assert_refused(builder, "zero address");
        }

        /// A new builder names the front and its listing-door factory, which stand at the same two
        /// addresses on all five chains, and accepts any implementation the front runs. A node's
        /// URL, and a state URL on Ethereum and BNB Chain, are then all it needs to build. Books
        /// are valued in the chain's curated stablecoins, and on BNB Chain in USD1 beside them.
        #[rstest]
        fn a_new_builder_names_the_front_on_every_chain(
            #[values(Chain::Ethereum, Chain::Bsc, Chain::Base, Chain::Arbitrum, Chain::Robinhood)]
            chain: Chain,
        ) {
            let config = BookFeedConfig { chain, ..book_config() };
            let state_urls = ["https://state".to_string()]
                .into_iter()
                .filter(|_| matches!(chain, Chain::Ethereum | Chain::Bsc));
            let mut usd = usd_stablecoins_for_chain(chain).unwrap_or_default();
            if chain == Chain::Bsc {
                assert!(usd.insert(bytes(BNB_USD1)), "USD1 is among the curated stablecoins");
            }

            let builder =
                EfficientPropFeedBuilder::new(config, "http://node".into()).state_urls(state_urls);

            assert_eq!(
                builder.deployment,
                EfficientPropDeployment {
                    front: bytes(address!("0000000000aA12e24c43369A03A4b916D3Cd7CED")),
                    factory: bytes(address!("96aff8335B2Ad024557885e76338A519DE788e95")),
                    implementations: Vec::new(),
                }
            );
            assert_eq!(builder.usd_quote_tokens, usd);
            assert!(builder.build().is_ok());
        }

        /// The live front and factory of the default deployment answer a feed's polls on each chain
        /// whose fronts store their makers' updates, where no state URL is needed. The desk
        /// approved is nobody's, so no book is published.
        #[rstest]
        #[case::base(Chain::Base, "BASE_RPC_URL")]
        #[case::arbitrum(Chain::Arbitrum, "ARB_RPC_URL")]
        #[case::robinhood(Chain::Robinhood, "ROBINHOOD_RPC_URL")]
        #[tokio::test]
        #[ignore = "reads the live fronts; set BASE_RPC_URL, ARB_RPC_URL and ROBINHOOD_RPC_URL"]
        async fn live_fronts_answer_a_feeds_polls(#[case] chain: Chain, #[case] variable: &str) {
            let url = std::env::var(variable).unwrap_or_else(|_| panic!("{variable} is not set"));
            let config = BookFeedConfig { chain, ..book_config() };
            let source = EfficientPropFeedBuilder::new(config, url)
                .with_approved_desks([bytes(Address::repeat_byte(0x77))])
                .build()
                .unwrap()
                .source;

            assert_eq!(after_polls(&source, 3).await, ids([]));
        }

        /// A storage-lane front this crate names nowhere is served from the caller's settings
        /// alone, here on Arbitrum: its deployment and one approved desk contract. The feed finds
        /// that desk's listing itself.
        #[tokio::test]
        async fn a_storage_front_named_nowhere_is_served_from_settings_alone() {
            let [front, factory, implementation] = ["front", "factory", "implementation"]
                .map(|what| Address::from_word(keccak256(format!("another {what}"))));
            let desk_codehash = keccak256("another front's desk contract");
            let node = FakeNode::arbitrum(vec![FakeListing::weth_usdc(1)]).deployed_at(
                front,
                factory,
                implementation,
                desk_codehash,
            );
            let (door, desk) = (node.door_address(1), node.desk_cell(1));
            let server = node.spawn().await;
            let deployment = EfficientPropDeployment {
                front: bytes(front),
                factory: bytes(factory),
                implementations: vec![bytes(implementation)],
            };
            let config = BookFeedConfig { chain: Chain::Arbitrum, ..book_config() };
            let source = unpolled_source(
                EfficientPropFeedBuilder::new(config, server.url())
                    .with_deployment(deployment)
                    .without_approved_desks_url()
                    .with_approved_desks([bytes(desk)]),
            );
            let listing =
                door_component_id(&bytes(weth_address()), &bytes(usdc_address()), &bytes(door))
                    .to_string();

            assert_eq!(after_polls(&source, 3).await, BTreeSet::from([listing.clone()]));

            let books = source.fetch().await.unwrap().books;
            let state = &books[&listing].state;
            let half = state
                .get_amount_out(eth(500), &weth(), &usdc())
                .unwrap();
            assert_eq!(half.amount, BigUint::from(1_495_000_000u64));
            assert_eq!(half.gas, BigUint::from(91_000u64));
        }

        /// Arbitrum and Robinhood run storage-lane fronts, served in whole-second `clockMode == 0`
        /// without reading BaseTime.
        #[rstest]
        #[case::arbitrum(Chain::Arbitrum, FakeNode::arbitrum)]
        #[case::robinhood(Chain::Robinhood, FakeNode::robinhood)]
        #[tokio::test]
        async fn arbitrum_and_robinhood_storage_fronts_serve_listings_in_clock_mode_zero(
            #[case] chain: Chain,
            #[case] node_of: fn(Vec<FakeListing>) -> FakeNode,
        ) {
            let listing = FakeListing::weth_usdc(1);
            let server = node_of(vec![listing.clone()])
                .spawn()
                .await;
            let config = BookFeedConfig { chain, ..book_config() };

            let books = known_source(feed_builder(config, server.url()))
                .fetch()
                .await
                .unwrap()
                .books;

            assert_eq!(books.len(), 1);
            let book = &books[&id(1).to_string()];
            assert_eq!(book.component.chain, chain);
            assert_eq!(book.component.protocol_system, PROTOCOL_SYSTEM);
            assert!(state_for(&books, &listing)
                .priced_block()
                .is_none());
        }

        /// On Arbitrum and Robinhood `block.number` is the parent chain's block, which names no
        /// block of their own to the node. Every read after the first is pinned to the chain's
        /// own height, the one later polls are held to, and the reads of the book's later blocks
        /// are held to theirs, so a listing reading a print is served for its life. The book names
        /// no first block, which only a builder chain's does.
        #[rstest]
        #[case::arbitrum(Chain::Arbitrum, FakeNode::arbitrum)]
        #[case::robinhood(Chain::Robinhood, FakeNode::robinhood)]
        #[tokio::test]
        async fn arbitrum_and_robinhood_doors_are_read_at_the_chains_own_block(
            #[case] chain: Chain,
            #[case] node_of: fn(Vec<FakeListing>) -> FakeNode,
        ) {
            let mut node = node_of(Vec::new());
            let listing = print_listing_on(&mut node, FENCE_PRINT, 60_000, None);
            let block = node.block;
            assert!(node
                .parent_block
                .is_some_and(|parent| parent != block));
            let now = node.timestamp * 1000;
            let life = node.life(now, BOOK_LIFE_MS);
            let server = node.spawn().await;
            let config = BookFeedConfig { chain, ..book_config() };
            let source = source_at(feed_builder(config, server.url()), now);

            let snapshot = source.fetch().await.unwrap();

            let books = Arc::try_unwrap(snapshot.books).unwrap();
            let book = &books[&id(1).to_string()];
            assert_eq!(source.read_guard.highest_block(), block);
            assert!(!book
                .component
                .static_attributes
                .contains_key(VALID_FROM_BLOCK_ATTRIBUTE));
            assert_holds(&listing, state_of(&books, 1), &life);
        }

        /// On Arbitrum and Robinhood only `clockMode == 0` (whole-second timestamp) is valid; a
        /// front advertising Base's block-count mode (`clockMode == 2`) ends the feed fatally.
        #[rstest]
        #[case::arbitrum(Chain::Arbitrum, FakeNode::arbitrum)]
        #[case::robinhood(Chain::Robinhood, FakeNode::robinhood)]
        #[tokio::test]
        async fn arbitrum_and_robinhood_reject_non_seal_clock_modes(
            #[case] chain: Chain,
            #[case] node_of: fn(Vec<FakeListing>) -> FakeNode,
        ) {
            let mut node = node_of(vec![FakeListing::weth_usdc(1)]);
            node.clock.mode = 2;

            let error = fetch(node, BookFeedConfig { chain, ..book_config() })
                .await
                .unwrap_err();

            assert!(matches!(error, FeedError::Fatal(_)), "{error}");
        }

        /// Where a maker's desk contract stands follows from the code hash the front answers, which
        /// no setting names. On a front of another desk code a maker is found and served, and a
        /// desk approved at the address it has under the first one's is no desk of it: its listing
        /// is left out, and the feed runs on.
        #[rstest]
        #[case::base(Chain::Base, FakeNode::new)]
        #[case::arbitrum(Chain::Arbitrum, FakeNode::arbitrum)]
        #[case::robinhood(Chain::Robinhood, FakeNode::robinhood)]
        #[tokio::test]
        async fn a_maker_is_found_under_the_desk_code_hash_its_front_answers(
            #[case] chain: Chain,
            #[case] node_of: fn(Vec<FakeListing>) -> FakeNode,
        ) {
            let mut node = node_of(vec![FakeListing::weth_usdc(1)]);
            node.front_cell_codehash = B256::repeat_byte(0x99);
            let its_own = node.desk_cell(1);
            let server = node.spawn().await;
            let config = BookFeedConfig { chain, ..book_config() };
            let approving = |desk: Address| {
                unpolled_source(
                    feed_builder(config.clone(), server.url()).with_approved_desks([bytes(desk)]),
                )
            };

            assert_eq!(after_polls(&approving(its_own), 3).await, ids([1]));
            assert_eq!(after_polls(&approving(desk_cell(1)), 3).await, ids([]));
        }

        /// The implementation the front of a feed is upgraded to.
        const NEXT: Address = Address::repeat_byte(0x1b);

        /// A feed runs on through an upgrade of its front: any where its deployment names no
        /// implementation, and to one it names where it names some, which ends it on any other.
        #[rstest]
        #[case::naming_none(Vec::new(), true)]
        #[case::naming_two(vec![IMPLEMENTATION, NEXT], false)]
        #[tokio::test]
        async fn a_feed_runs_on_through_an_upgrade_to_an_implementation_it_accepts(
            #[case] named: Vec<Address>,
            #[case] accepts_a_third: bool,
        ) {
            let node = Arc::new(Mutex::new(FakeNode::new(vec![FakeListing::weth_usdc(1)])));
            let server = FakeNode::spawn_shared(Arc::clone(&node)).await;
            let deployment = EfficientPropDeployment {
                implementations: named.into_iter().map(bytes).collect(),
                ..deployment()
            };
            let source =
                known_source(feed_builder(book_config(), server.url()).with_deployment(deployment));
            let upgraded_to = |implementation: Address| {
                let mut node = node.lock().unwrap();
                node.implementation = implementation;
                node.pinned_implementation = implementation;
            };

            assert_eq!(quoted_by(&source).await, ids([1]));
            upgraded_to(NEXT);
            assert_eq!(quoted_by(&source).await, ids([1]));
            upgraded_to(Address::repeat_byte(0x99));
            match source.fetch().await {
                Ok(snapshot) => assert!(accepts_a_third && snapshot.books.len() == 1),
                Err(error) => {
                    assert!(!accepts_a_third && error.is_fatal(), "{error}");
                    assert!(
                        error
                            .to_string()
                            .contains("runs implementation"),
                        "{error}"
                    );
                }
            }
        }

        /// A side dropped for failing its hold check or producing only zero samples never leaks a
        /// `*_valid_until_ms` deadline onto a one-sided book. Each side is sampled at two sizes,
        /// since one quoted at one size alone is left out whatever else holds.
        #[rstest]
        #[case::bid_does_not_hold(
            vec![
                (U256::from(500_000_000_000_000_000u128), Some(U256::from(1_495_000_000u64))),
                (U256::from(1_000_000_000_000_000_000u128), Some(U256::from(2_990_000_000u64))),
            ],
            false
        )]
        #[case::bid_has_zero_output(
            vec![
                (U256::from(500_000_000_000_000_000u128), Some(U256::ZERO)),
                (U256::from(1_000_000_000_000_000_000u128), Some(U256::ZERO)),
            ],
            true
        )]
        fn a_dropped_side_does_not_leak_a_deadline_onto_a_one_sided_book(
            #[case] bid: Vec<(U256, Option<U256>)>,
            #[case] bid_holds: bool,
        ) {
            let now_ms = NODE_TIMESTAMP * 1000;
            let assembler = EfficientPropBookAssembler {
                through_fallback: false,
                book_config: book_config(),
                usd_quote_tokens: Arc::new(HashSet::from([bytes(usdc_address())])),
                landing_ms: 2_000,
            };
            let read = DoorsRead {
                block_number: 100,
                timestamp: NODE_TIMESTAMP,
                until_ms: now_ms + 30_000,
                lead_ms: 0,
                block_lives: false,
                head_ms: None,
                outcome: PollOutcome::Sampled,
                doors: vec![DoorRead {
                    listing: 1,
                    door: door_of(1),
                    pool: own_pool(1),
                    base: weth_address(),
                    quote: usdc_address(),
                    bid,
                    ask: vec![
                        (
                            U256::from(1_505_000_000u64),
                            Some(U256::from(500_000_000_000_000_000u128)),
                        ),
                        (
                            U256::from(3_010_000_000u64),
                            Some(U256::from(1_000_000_000_000_000_000u128)),
                        ),
                    ],
                    bid_walk: None,
                    ask_walk: None,
                    tip_cap_wei: None,
                    direct_gas: 91_000,
                    gas_limit_addition: NO_LENDER_GAS_LIMIT,
                    bid_holds,
                    ask_holds: true,
                    bid_until_ms: now_ms + 10_000,
                    ask_until_ms: now_ms + 30_000,
                    credit: None,
                    priced: None,
                    stands_by: None,
                    watch: DoorWatch::default(),
                }],
            };

            let books = assembler.books(&read, now_ms);

            assert_eq!(books.len(), 1);
            let book = books.values().next().unwrap();
            assert!(
                !book
                    .component
                    .static_attributes
                    .contains_key(BID_VALID_UNTIL_MS_ATTRIBUTE),
                "dropped bid must not publish bid_valid_until_ms"
            );
            let state = book
                .state
                .as_any()
                .downcast_ref::<EfficientPropState>()
                .unwrap();
            assert_eq!(state.bid_until, None);
            assert!(state.bid.is_empty());
            assert!(!state.ask.is_empty());
        }
    }

    mod swap_steps {
        use std::sync::atomic::Ordering;

        use super::*;
        use crate::pamm::protocols::efficient_prop::{
            steps::{StepCapability, StepDesc, StepOp, VenueKind},
            test_support::{
                spawn_state_server, state_map, FakeSideSteps, RawCapabilityOverride,
                ETHEREUM_BLOCK, ETHEREUM_NEXT_TIME, ETHEREUM_SLOT,
            },
        };

        /// What a swap is charged on Base, which these feeds serve, by its own tokens' lane and by
        /// the lender's step: see `steps.rs`.
        const DIRECT_GAS: u64 = 130_000;
        const MORPHO_REPAY_PARTIAL_GAS: u64 = 420_000;
        const MORPHO_REPAY_FULL_AND_FREE_GAS: u64 = 420_000;
        const MORPHO_FREE_ZERO_DEBT_PLEDGE_GAS: u64 = 390_000;
        const MORPHO_BORROW_FIRST_GAS: u64 = 455_000;
        const MORPHO_BORROW_OWING_GAS: u64 = 455_000;
        const MORPHO_CROSS_GAS: u64 = 775_000;
        const MORPHO_TWO_BORROWS_GAS: u64 = 570_000;
        const MORPHO_TWO_REPAYS_GAS: u64 = 535_000;
        const VENUS_REPAY_PARTIAL_GAS: u64 = 1_315_000;
        const VENUS_REPAY_FULL_AND_FREE_GAS: u64 = 1_250_000;
        const VENUS_FREE_ZERO_DEBT_PLEDGE_GAS: u64 = 1_260_000;
        const VENUS_BORROW_FIRST_GAS: u64 = 1_700_000;
        const VENUS_BORROW_OWING_GAS: u64 = 1_475_000;
        const VENUS_CROSS_GAS: u64 = 2_410_000;
        const LISTA_REPAY_FULL_AND_FREE_GAS: u64 = 670_000;
        const LISTA_BORROW_FIRST_GAS: u64 = 780_000;

        async fn eth_books(node: FakeNode, map: serde_json::Value) -> Arc<HashMap<String, Book>> {
            let rpc = node.spawn().await;
            let state_srv = spawn_state_server(map).await;
            let mut cfg = book_config();
            cfg.chain = Chain::Ethereum;
            let builder = feed_builder(cfg, rpc.url()).state_urls([state_srv.url()]);
            let src = source_at(builder, (ETHEREUM_NEXT_TIME - 4) * 1000);
            src.fetch().await.unwrap().books
        }

        fn gas_limit_attr(book: &Book) -> u64 {
            let raw = &book.component.static_attributes[GAS_LIMIT_ADDITION_ATTRIBUTE];
            U256::from_be_slice(raw).to::<u64>()
        }

        /// Exact bit-for-bit preservation for legacy pools (where `swapSteps(0)` reverts):
        /// emits only the two capability probes (`amountIn == 0`), zero `amountIn > 0` `swapSteps`
        /// calls, names the limit of two steps at its lender, and charges a routed fill its
        /// lender's least step, with identical quotes and limits.
        #[tokio::test]
        async fn legacy_pool_is_bit_for_bit_unchanged_with_zero_sized_swap_steps_calls() {
            let custody_most = U256::from(100_000_000_000_000_000u64);
            let mut morpho = credit_on(1, vec![FakeLender::of(0)]);
            morpho.bid = FakeSide {
                credit_route: Some((custody_most, U256::from(2_980_000_000u64))),
                custody_most: Some(custody_most),
                ..FakeSide::weth_bid()
            };
            let mut venus = credit_on(2, vec![FakeLender::of(2)]);
            venus.bid = FakeSide {
                credit_route: Some((custody_most, U256::from(2_980_000_000u64))),
                custody_most: Some(custody_most),
                ..FakeSide::weth_bid()
            };

            let node = FakeNode::new(vec![morpho.clone(), venus.clone()]);
            let cap_calls = Arc::clone(&node.swap_steps_calls);
            let sized_calls = Arc::clone(&node.swap_steps_sized_calls);
            let published = books(node).await;

            assert_eq!(published.len(), 2);
            // Two listings * 2 directions = 4 capability probes; zero `amountIn > 0` calls.
            assert_eq!(cap_calls.load(Ordering::SeqCst), 4);
            assert_eq!(sized_calls.load(Ordering::SeqCst), 0);

            for (listing, expected_route_gas, limit) in [
                (&morpho, ROUTE_GAS, 2_500_000),
                (&venus, VENUS_REPAY_FULL_AND_FREE_GAS, 5_650_000),
            ] {
                let book = &published[&id(listing.id).to_string()];
                assert_eq!(gas_limit_attr(book), limit);
                let state = state_for(&published, listing);
                assert_eq!(
                    charged(
                        state,
                        SwapDirection::BaseToQuote,
                        U256::from(50_000_000_000_000_000u64)
                    )
                    .unwrap(),
                    BigUint::from(DIRECT_GAS)
                );
                assert_eq!(
                    charged(
                        state,
                        SwapDirection::BaseToQuote,
                        U256::from(150_000_000_000_000_000u64)
                    )
                    .unwrap(),
                    BigUint::from(expected_route_gas)
                );
                assert_eq!(
                    charged(
                        state,
                        SwapDirection::BaseToQuote,
                        U256::from(500_000_000_000_000_000u64)
                    )
                    .unwrap(),
                    BigUint::from(expected_route_gas)
                );
                // Quotes match the legacy door directly.
                let q = state
                    .get_amount_out(BigUint::from(500_000_000_000_000_000u64), &weth(), &usdc())
                    .unwrap();
                assert_eq!(
                    q.amount,
                    BigUint::from(
                        listing
                            .bid
                            .quote(U256::from(500_000_000_000_000_000u64))
                            .unwrap()
                            .to::<u128>()
                    )
                );
                assert_eq!(q.gas, BigUint::from(expected_route_gas));
            }
        }

        /// Per-op one-step gas on bit-255-only pools (`bits 253 == 0 && 254 == 0`,
        /// `max_pool_steps == 1`):
        /// - all 5 Morpho Blue ops and all 5 Venus Core ops charge their rows at the one step's
        ///   limit;
        /// - a lender read through Morpho Blue's proofs charges Morpho Blue's row;
        /// - `max_pool_steps == 1` emits strictly fewer sized `swapSteps` calls than an identical
        ///   `max_pool_steps == 2` pool (zero `step_probes` calls in `reaches()`).
        #[tokio::test]
        async fn bit_255_only_pool_uses_one_step_rows_and_skips_step_edge_probes() {
            let custody_most = U256::from(100_000_000_000_000_000u64);
            let sample_amt = U256::from(500_000_000_000_000_000u64);
            let one_step_cap = StepCapability {
                multi_lender_pair: false,
                two_way_cross: false,
                max_pool_steps: 1,
            };
            let ask_custody = FakeSideSteps {
                capability: one_step_cap,
                custody_max: U256::MAX,
                own_coins_max: U256::MAX,
                own_lender_read_max: U256::MAX,
                step1: None,
                step1_bound_in: 0,
                step2: None,
                step1_bound_from: None,
                step1_from: None,
                step1_bound_in_large: None,
                raw_capability_override: None,
                raw_above_bound: None,
                raw_on_size: None,
            };
            let cases: [(u32, u8, StepOp, u64); 11] = [
                (1, 0, StepOp::RepayPartial, MORPHO_REPAY_PARTIAL_GAS),
                (2, 0, StepOp::RepayFullAndFree, MORPHO_REPAY_FULL_AND_FREE_GAS),
                (3, 0, StepOp::FreeZeroDebtPledge, MORPHO_FREE_ZERO_DEBT_PLEDGE_GAS),
                (4, 0, StepOp::BorrowFirst, MORPHO_BORROW_FIRST_GAS),
                (5, 0, StepOp::BorrowOwing, MORPHO_BORROW_OWING_GAS),
                (6, 2, StepOp::RepayPartial, VENUS_REPAY_PARTIAL_GAS),
                (7, 2, StepOp::RepayFullAndFree, VENUS_REPAY_FULL_AND_FREE_GAS),
                (8, 2, StepOp::FreeZeroDebtPledge, VENUS_FREE_ZERO_DEBT_PLEDGE_GAS),
                (9, 2, StepOp::BorrowFirst, VENUS_BORROW_FIRST_GAS),
                (10, 2, StepOp::BorrowOwing, VENUS_BORROW_OWING_GAS),
                (11, 4, StepOp::BorrowFirst, MORPHO_BORROW_FIRST_GAS),
            ];
            for (listing_id, kind_code, op, expected_gas) in cases {
                let kind = VenueKind::from_u8(kind_code).unwrap();
                let mut listing = credit_on(listing_id, vec![FakeLender::of(kind_code)]);
                listing.swap_steps = Some((
                    FakeSideSteps {
                        capability: one_step_cap,
                        custody_max: custody_most,
                        own_coins_max: custody_most,
                        own_lender_read_max: custody_most,
                        step1: Some(StepDesc { op, kind, venue_id: 0 }),
                        step1_bound_in: 0,
                        step2: None,
                        step1_bound_from: None,
                        step1_from: None,
                        step1_bound_in_large: None,
                        raw_capability_override: None,
                        raw_above_bound: None,
                        raw_on_size: None,
                    },
                    ask_custody.clone(),
                ));
                let published = books(FakeNode::new(vec![listing.clone()])).await;
                let book = &published[&id(listing_id).to_string()];
                assert_eq!(
                    gas_limit_attr(book),
                    if kind == VenueKind::MorphoBlue { 1_650_000 } else { 4_200_000 },
                    "limit mismatch for kind={kind_code}, op={op:?}"
                );
                let state = state_for(&published, &listing);
                assert_eq!(
                    charged(state, SwapDirection::BaseToQuote, sample_amt).unwrap(),
                    BigUint::from(expected_gas),
                    "gas mismatch for kind={kind_code}, op={op:?}"
                );
            }

            // Verify `max_pool_steps == 1` emits zero `step_probes` calls in `reaches()` compared
            // to an otherwise-identical `max_pool_steps == 2` listing.
            let mut one_step_listing = credit_on(1, vec![FakeLender::of(0)]);
            one_step_listing.swap_steps = Some((
                FakeSideSteps {
                    capability: one_step_cap,
                    custody_max: custody_most,
                    own_coins_max: custody_most,
                    own_lender_read_max: custody_most,
                    step1: Some(StepDesc {
                        op: StepOp::BorrowFirst,
                        kind: VenueKind::MorphoBlue,
                        venue_id: 0,
                    }),
                    step1_bound_in: 0,
                    step2: None,
                    step1_bound_from: None,
                    step1_from: None,
                    step1_bound_in_large: None,
                    raw_capability_override: None,
                    raw_above_bound: None,
                    raw_on_size: None,
                },
                ask_custody.clone(),
            ));
            let two_step_cap =
                StepCapability { multi_lender_pair: false, two_way_cross: true, max_pool_steps: 2 };
            let mut two_step_listing = one_step_listing.clone();
            if let Some((ref mut bid_s, ref mut ask_s)) = two_step_listing.swap_steps {
                bid_s.capability = two_step_cap;
                ask_s.capability = two_step_cap;
            }
            let one_node = FakeNode::new(vec![one_step_listing]);
            let one_sized = Arc::clone(&one_node.swap_steps_sized_calls);
            let two_node = FakeNode::new(vec![two_step_listing]);
            let two_sized = Arc::clone(&two_node.swap_steps_sized_calls);
            let one_published = books(one_node).await;
            let two_published = books(two_node).await;
            assert_eq!(one_published.len(), 1);
            assert_eq!(two_published.len(), 1);
            assert!(
                one_sized.load(Ordering::SeqCst) > 0 &&
                    one_sized.load(Ordering::SeqCst) < two_sized.load(Ordering::SeqCst),
                "max_pool_steps == 1 must skip reaches() step_probes: one={} two={}",
                one_sized.load(Ordering::SeqCst),
                two_sized.load(Ordering::SeqCst)
            );
        }

        /// Crossing 2-step (`CAP_TWO_WAY_CROSS = 1`, `maxPoolSteps = 2`): probes both sides of
        /// `step1BoundIn` (`bound - bound/256`, `bound + bound/256`) on poll 1, charges
        /// per-rung gas across custody -> own-coins -> 1-step -> 2-step, and advertises the
        /// pool's 2-step `gas_limit_addition` on both Base and Ethereum next-block reads.
        #[rstest]
        #[case::base(false)]
        #[case::ethereum(true)]
        #[tokio::test]
        async fn crossing_two_step_probes_step_edge_and_charges_per_rung_gas(
            #[case] ethereum: bool,
        ) {
            let custody_most = U256::from(100_000_000_000_000_000u64);
            let own_coins_max = U256::from(200_000_000_000_000_000u64);
            let step1_bound: u128 = 500_000_000_000_000_000;
            let bound = U256::from(step1_bound);
            let delta = bound >> 8usize;

            let bid_cap =
                StepCapability { multi_lender_pair: false, two_way_cross: true, max_pool_steps: 2 };
            let ask_cap =
                StepCapability { multi_lender_pair: false, two_way_cross: true, max_pool_steps: 1 };
            let bid_steps = FakeSideSteps {
                capability: bid_cap,
                custody_max: custody_most,
                own_coins_max,
                own_lender_read_max: own_coins_max,
                step1: Some(StepDesc {
                    op: StepOp::RepayFullAndFree,
                    kind: VenueKind::MorphoBlue,
                    venue_id: 0,
                }),
                step1_bound_in: step1_bound,
                step2: Some(StepDesc {
                    op: StepOp::BorrowFirst,
                    kind: VenueKind::MorphoBlue,
                    venue_id: 1,
                }),
                step1_bound_from: None,
                step1_from: None,
                step1_bound_in_large: None,
                raw_capability_override: None,
                raw_above_bound: None,
                raw_on_size: None,
            };
            let ask_steps = FakeSideSteps {
                capability: ask_cap,
                custody_max: U256::MAX,
                own_coins_max: U256::MAX,
                own_lender_read_max: U256::MAX,
                step1: None,
                step1_bound_in: 0,
                step2: None,
                step1_bound_from: None,
                step1_from: None,
                step1_bound_in_large: None,
                raw_capability_override: None,
                raw_above_bound: None,
                raw_on_size: None,
            };

            let mut listing = if ethereum {
                FakeListing::ethereum_credit(1)
            } else {
                credit_on(1, vec![FakeLender::of(0)])
            };
            listing.lenders = opposing_lenders(0);
            listing.bid = FakeSide {
                credit_route: Some((custody_most, U256::from(2_980_000_000u64))),
                custody_most: Some(custody_most),
                ..FakeSide::weth_bid()
            };
            listing.swap_steps = Some((bid_steps, ask_steps));

            let published = if ethereum {
                let node = FakeNode::ethereum(vec![listing.clone()]);
                let map = state_map(ETHEREUM_BLOCK + 1, ETHEREUM_SLOT, &[(1, false)]);
                eth_books(node, map).await
            } else {
                Arc::new(books(FakeNode::new(vec![listing.clone()])).await)
            };

            let book = &published[&id(1).to_string()];
            assert_eq!(gas_limit_attr(book), 2_500_000);

            let state = state_for(&published, &listing);
            let bid_points = state
                .side(SwapDirection::BaseToQuote)
                .points();
            for probe in [bound - delta, bound + delta] {
                assert!(
                    bid_points
                        .iter()
                        .any(|&(size, _)| size == probe),
                    "missing step-edge probe {probe} in {bid_points:?}"
                );
            }

            let [direct, own_route, repaid, crossed] = if ethereum {
                [110_000u64, 255_000, 475_000, 770_000]
            } else {
                [DIRECT_GAS, 210_000, MORPHO_REPAY_FULL_AND_FREE_GAS, MORPHO_CROSS_GAS]
            };
            let gas_at = |amt: U256| charged(state, SwapDirection::BaseToQuote, amt).unwrap();
            assert_eq!(gas_at(U256::from(50_000_000_000_000_000u64)), BigUint::from(direct));
            assert_eq!(gas_at(U256::from(150_000_000_000_000_000u64)), BigUint::from(own_route));
            assert_eq!(gas_at(bound - delta), BigUint::from(repaid));
            assert_eq!(gas_at(bound), BigUint::from(repaid));
            assert_eq!(gas_at(bound + delta), BigUint::from(crossed));
            assert_eq!(gas_at(U256::from(800_000_000_000_000_000u64)), BigUint::from(crossed));
        }

        /// A loan split between a pair's two lenders requires the multi-lender bit in that
        /// direction, one at either of them does not.
        #[rstest]
        #[case::without_the_bit(false)]
        #[case::with_the_bit(true)]
        #[tokio::test]
        async fn a_loan_split_between_two_lenders_needs_the_multi_lender_bit(
            #[case] allow_multi: bool,
        ) {
            let custody_most = U256::from(100_000_000_000_000_000u64);
            let step1_bound: u128 = 400_000_000_000_000_000;
            let bound = U256::from(step1_bound);
            let delta = bound >> 8usize;

            let lenders = vec![
                FakeLender { flags: LENDING, ..FakeLender::of(0) },
                FakeLender { flags: LENDING, ..FakeLender::of(1) },
            ];
            let bid_cap = StepCapability {
                multi_lender_pair: allow_multi,
                two_way_cross: !allow_multi,
                max_pool_steps: 2,
            };
            let ask_cap = StepCapability {
                multi_lender_pair: allow_multi,
                two_way_cross: !allow_multi,
                max_pool_steps: 1,
            };
            let mut listing = credit_on(1, lenders);
            listing.swap_steps = Some((
                FakeSideSteps {
                    capability: bid_cap,
                    custody_max: custody_most,
                    own_coins_max: custody_most,
                    own_lender_read_max: custody_most,
                    step1: Some(StepDesc {
                        op: StepOp::BorrowFirst,
                        kind: VenueKind::MorphoBlue,
                        venue_id: 0,
                    }),
                    step1_bound_in: step1_bound,
                    step2: Some(StepDesc {
                        op: StepOp::BorrowFirst,
                        kind: VenueKind::AaveV3,
                        venue_id: 1,
                    }),
                    step1_bound_from: None,
                    step1_from: None,
                    step1_bound_in_large: None,
                    raw_capability_override: None,
                    raw_above_bound: None,
                    raw_on_size: None,
                },
                FakeSideSteps {
                    capability: ask_cap,
                    custody_max: U256::MAX,
                    own_coins_max: U256::MAX,
                    own_lender_read_max: U256::MAX,
                    step1: None,
                    step1_bound_in: 0,
                    step2: None,
                    step1_bound_from: None,
                    step1_from: None,
                    step1_bound_in_large: None,
                    raw_capability_override: None,
                    raw_above_bound: None,
                    raw_on_size: None,
                },
            ));

            let published = books(FakeNode::new(vec![listing.clone()])).await;
            if !allow_multi {
                let state = state_for(&published, &listing);
                assert_eq!(
                    charged(state, SwapDirection::BaseToQuote, custody_most).unwrap(),
                    BigUint::from(DIRECT_GAS)
                );
                assert_eq!(
                    charged(state, SwapDirection::BaseToQuote, bound >> 1usize).unwrap(),
                    BigUint::from(MORPHO_BORROW_FIRST_GAS)
                );
                assert!(charged(state, SwapDirection::BaseToQuote, bound + delta).is_err());
                return;
            }
            let state = state_for(&published, &listing);
            assert!(state
                .side(SwapDirection::BaseToQuote)
                .routes());
            let book = &published[&id(1).to_string()];
            // Two steps at Aave V3, the dearer, its read beside Morpho Blue's and a second loan.
            assert_eq!(gas_limit_attr(book), 2_900_000 + 600_000 + 600_000);
            assert_eq!(
                charged(state, SwapDirection::BaseToQuote, bound - delta).unwrap(),
                BigUint::from(MORPHO_BORROW_FIRST_GAS)
            );
            // `bound` (0.4 WETH) is not injected and lies in the unquoted gas-transition gap
            // between `bound - delta` (455,000) and `bound + delta` (1,135,000).
            assert!(charged(state, SwapDirection::BaseToQuote, bound).is_err());
            assert_eq!(
                charged(state, SwapDirection::BaseToQuote, bound + delta).unwrap(),
                BigUint::from(1_135_000u64)
            );
            assert_eq!(
                charged(state, SwapDirection::BaseToQuote, U256::from(800_000_000_000_000_000u64))
                    .unwrap(),
                BigUint::from(1_135_000u64)
            );
        }

        /// An unmeasured pair of steps is charged its dearer step's figure and 115,000 for the
        /// other. Invalid operations and disallowed lender combinations exclude the affected sizes.
        #[tokio::test]
        async fn unmeasured_steps_are_quoted_while_invalid_steps_close_a_size() {
            let custody_most = U256::from(100_000_000_000_000_000u64);
            let step1_bound: u128 = 500_000_000_000_000_000;
            let bound = U256::from(step1_bound);
            let delta = bound >> 8usize;

            let bid_cap =
                StepCapability { multi_lender_pair: false, two_way_cross: true, max_pool_steps: 2 };
            let ask_cap =
                StepCapability { multi_lender_pair: false, two_way_cross: true, max_pool_steps: 1 };
            let ask_custody = FakeSideSteps {
                capability: ask_cap,
                custody_max: U256::MAX,
                own_coins_max: U256::MAX,
                own_lender_read_max: U256::MAX,
                step1: None,
                step1_bound_in: 0,
                step2: None,
                step1_bound_from: None,
                step1_from: None,
                step1_bound_in_large: None,
                raw_capability_override: None,
                raw_above_bound: None,
                raw_on_size: None,
            };

            // 1. Unmeasured 2-step Lista crossing : does NOT close the pool; quotes one step at its
            //    670,000 and two at the loan's 780,000 and 115,000 more, with the two steps' limit.
            let mut unmeasured_cross = credit_on(1, opposing_lenders(3));
            unmeasured_cross.swap_steps = Some((
                FakeSideSteps {
                    capability: bid_cap,
                    custody_max: custody_most,
                    own_coins_max: custody_most,
                    own_lender_read_max: custody_most,
                    step1: Some(StepDesc {
                        op: StepOp::RepayFullAndFree,
                        kind: VenueKind::ListaMoolah,
                        venue_id: 0,
                    }),
                    step1_bound_in: step1_bound,
                    step2: Some(StepDesc {
                        op: StepOp::BorrowFirst,
                        kind: VenueKind::ListaMoolah,
                        venue_id: 1,
                    }),
                    step1_bound_from: None,
                    step1_from: None,
                    step1_bound_in_large: None,
                    raw_capability_override: None,
                    raw_above_bound: None,
                    raw_on_size: None,
                },
                ask_custody.clone(),
            ));
            let published = books(FakeNode::new(vec![unmeasured_cross.clone()])).await;
            assert_eq!(gas_limit_attr(&published[&id(1).to_string()]), 4_500_000);
            let state = state_for(&published, &unmeasured_cross);
            assert_eq!(
                charged(state, SwapDirection::BaseToQuote, bound - delta).unwrap(),
                BigUint::from(LISTA_REPAY_FULL_AND_FREE_GAS)
            );
            assert_eq!(
                charged(state, SwapDirection::BaseToQuote, bound + delta).unwrap(),
                BigUint::from(895_000u64)
            );

            // 2. 1-step lender kinds not measured (codes 4, 40), and Aave V4 (16), on a 1-step pool
            //    with capability bit set: do NOT close the pool, and are charged Morpho Blue's row
            //    (4), Venus's (40) or Aave V4's (16), with the one step's limit.
            for (listing_id, kind_code, gas, limit) in [
                (2u32, 4u8, MORPHO_BORROW_FIRST_GAS, 4_200_000),
                (3, 40, VENUS_BORROW_FIRST_GAS, 4_200_000),
                (4, 16, 940_000, 2_500_000),
            ] {
                let kind = VenueKind::from_u8(kind_code).unwrap();
                let mut unmeasured = credit_on(listing_id, vec![FakeLender::of(kind_code)]);
                unmeasured.swap_steps = Some((
                    FakeSideSteps {
                        capability: ask_cap,
                        custody_max: custody_most,
                        own_coins_max: custody_most,
                        own_lender_read_max: custody_most,
                        step1: Some(StepDesc { op: StepOp::BorrowFirst, kind, venue_id: 0 }),
                        step1_bound_in: 0,
                        step2: None,
                        step1_bound_from: None,
                        step1_from: None,
                        step1_bound_in_large: None,
                        raw_capability_override: None,
                        raw_above_bound: None,
                        raw_on_size: None,
                    },
                    ask_custody.clone(),
                ));
                let published = books(FakeNode::new(vec![unmeasured.clone()])).await;
                assert_eq!(gas_limit_attr(&published[&id(listing_id).to_string()]), limit);
                let state = state_for(&published, &unmeasured);
                assert_eq!(
                    charged(state, SwapDirection::BaseToQuote, bound).unwrap(),
                    BigUint::from(gas)
                );
            }

            // 3. Out-of-table step kind (`op == 6`) above `step1BoundIn`: closes ONLY those sizes
            //    while keeping 1-step sizes up to `step1BoundIn` served.
            let bad_op6_word = (U256::from(1u8) << 255usize) |
                (U256::from(1u8) << 253usize) |
                (U256::from(1u8)) |
                (U256::from(2u8) << 8usize) |
                (U256::from(2u8) << 16usize) |
                (U256::from(3u8) << 24usize) |
                (U256::from(2u8) << 32usize) |
                (U256::from(6u8) << 64usize) |
                (U256::from(step1_bound) << 96usize);
            let mut bad_op = unmeasured_cross.clone();
            bad_op.id = 5;
            bad_op.door_listing = 5;
            bad_op.desk = 5;
            bad_op.pool = own_pool(5);
            if let Some((ref mut bid_steps, _)) = bad_op.swap_steps {
                bid_steps.raw_above_bound = Some(vec![(U256::ZERO, bad_op6_word)]);
            }
            let published = books(FakeNode::new(vec![bad_op.clone()])).await;
            let state = state_for(&published, &bad_op);
            assert_eq!(
                charged(state, SwapDirection::BaseToQuote, bound - delta).unwrap(),
                BigUint::from(LISTA_REPAY_FULL_AND_FREE_GAS)
            );
            assert!(charged(state, SwapDirection::BaseToQuote, bound + delta).is_err());

            // A partial repayment first is quoted only for two Morpho steps.
            for (first, second, allow) in
                [(0, 1, false), (0, 2, false), (2, 0, false), (2, 2, false), (0, 0, true)]
            {
                let mut listing = unmeasured_cross.clone();
                listing.lenders[0].kind = first;
                listing.lenders[1].kind = second;
                let side = steps_on(&mut listing, false);
                side.step1 = Some(StepDesc {
                    op: StepOp::RepayPartial,
                    kind: VenueKind::from_u8(first).unwrap(),
                    venue_id: 0,
                });
                side.step2.as_mut().unwrap().kind = VenueKind::from_u8(second).unwrap();
                let published = books(FakeNode::new(vec![listing.clone()])).await;
                let state = state_for(&published, &listing);
                let gas =
                    if first == 0 { MORPHO_REPAY_PARTIAL_GAS } else { VENUS_REPAY_PARTIAL_GAS };
                assert_eq!(
                    charged(state, SwapDirection::BaseToQuote, bound - delta).unwrap(),
                    BigUint::from(gas)
                );
                let above = charged(state, SwapDirection::BaseToQuote, bound + delta);
                if allow {
                    assert_eq!(above.unwrap(), BigUint::from(MORPHO_TWO_BORROWS_GAS));
                } else {
                    assert!(above.is_err());
                }
            }

            // 5. Lista (3) is routed, at its own figure.
            let mut moolah = credit_on(7, vec![FakeLender::of(3)]);
            moolah.swap_steps = Some((
                FakeSideSteps {
                    capability: ask_cap,
                    custody_max: custody_most,
                    own_coins_max: custody_most,
                    own_lender_read_max: custody_most,
                    step1: Some(StepDesc {
                        op: StepOp::BorrowFirst,
                        kind: VenueKind::ListaMoolah,
                        venue_id: 0,
                    }),
                    step1_bound_in: 0,
                    step2: None,
                    step1_bound_from: None,
                    step1_from: None,
                    step1_bound_in_large: None,
                    raw_capability_override: None,
                    raw_above_bound: None,
                    raw_on_size: None,
                },
                ask_custody,
            ));
            let published = books(FakeNode::new(vec![moolah.clone()])).await;
            let state = state_for(&published, &moolah);
            assert_eq!(
                charged(state, SwapDirection::BaseToQuote, bound).unwrap(),
                BigUint::from(LISTA_BORROW_FIRST_GAS)
            );
        }

        /// What the pool of [`no_gap_stays_wide`] owes its lender, and a Venus lender beside it.
        #[derive(Clone, Copy, PartialEq)]
        enum Owes {
            Nothing,
            ALoan,
            ALoanAndIsStopped,
            /// Behind a loan at Venus of half its size, which a swap pays back first.
            ALoanBehindVenus,
            /// Before a loan at Venus, which a swap pays back a part of with what is left.
            ALoanBeforeVenus,
        }

        /// Whatever leaves two neighbouring sizes of a side without a price between them, the polls
        /// narrow it to about 1/128 of the size, or to three times what the door itself refuses
        /// there, and hold it: at every kind of lender, one not known among them, whatever the pool
        /// owes, and again once its own tokens and its debt have changed. The sizes above are
        /// quoted to the side's end, and those past the debt never go once a poll found them.
        #[rstest]
        #[tokio::test]
        async fn no_gap_stays_wide(
            #[values(0, 1, 2, 3, 16, 40)] kind: u8,
            #[values(Owes::Nothing, Owes::ALoan, Owes::ALoanAndIsStopped)] pool: Owes,
            #[values(1, 2)] max_pool_steps: u8,
        ) {
            gaps_narrow(kind, pool, max_pool_steps).await;
        }

        /// The same where the pool owes a Venus lender of the pair too. The steps before and past
        /// the debt then share Venus's charge.
        #[rstest]
        #[tokio::test]
        async fn no_gap_stays_wide_beside_a_venus_lender(
            #[values(0, 1, 3, 16, 40)] kind: u8,
            #[values(Owes::ALoanBehindVenus, Owes::ALoanBeforeVenus)] pool: Owes,
        ) {
            gaps_narrow(kind, pool, 2).await;
        }

        async fn gaps_narrow(kind: u8, pool: Owes, max_pool_steps: u8) {
            use crate::pamm::protocols::efficient_prop::steps::{
                encode_plan, PoolPath, StepStatus, SwapStepPlan,
            };
            let owes = pool != Owes::Nothing;
            let behind = pool == Owes::ALoanBehindVenus;
            let beside = behind || pool == Owes::ALoanBeforeVenus;
            // A stopped pool fills what pays its loan back, and nothing from its own tokens.
            let stopped = pool == Owes::ALoanAndIsStopped;
            let two_steps = max_pool_steps > 1 && !stopped;
            let lender = VenueKind::from_u8(kind).unwrap_or(VenueKind::Unknown(kind));
            let least_loan = matches!(lender, VenueKind::ListaMoolah | VenueKind::Unknown(_));
            let step = |op| StepDesc { op, kind: lender, venue_id: 0 };
            let venus = |op| StepDesc { op, kind: VenueKind::VenusCore, venue_id: 1 };
            let capability = StepCapability {
                multi_lender_pair: beside,
                two_way_cross: !beside,
                max_pool_steps,
            };
            // `lane` is what the pool's direct lane fills, `own` what it fills from its own tokens,
            // `strip` the width of the sizes a lender with a least loan refuses.
            let listing = |[lane, own, debt, strip]: [u128; 4]| {
                let own_part = |lane, own| FakeSideSteps {
                    capability,
                    custody_max: lane,
                    own_coins_max: own,
                    own_lender_read_max: own,
                    ..FakeSideSteps::second_step_off(max_pool_steps)
                };
                let mut bid = own_part(U256::from(lane), U256::from(own));
                bid.step1 = Some(step(StepOp::BorrowFirst));
                let mut refused = (own, own + strip);
                if owes {
                    let past = |from, first, second: Option<StepDesc>| {
                        let plan = SwapStepPlan {
                            capability,
                            status: StepStatus::Fillable,
                            pool_path: PoolPath::LenderSteps,
                            step1: Some(first),
                            step2: second,
                            step1_bound_in: second
                                .map_or(0, |_| if behind { debt / 2 } else { debt }),
                        };
                        (U256::from(from), encode_plan(plan))
                    };
                    let paid = step(StepOp::RepayFullAndFree);
                    (bid.step1, bid.step1_bound_in) = (Some(step(StepOp::RepayPartial)), debt);
                    bid.raw_above_bound = Some(if behind {
                        let first = venus(StepOp::RepayFullAndFree);
                        (bid.step1, bid.step1_bound_in) =
                            (Some(venus(StepOp::RepayPartial)), debt / 2);
                        vec![
                            past(debt / 2, first, Some(step(StepOp::RepayPartial))),
                            past(debt, first, Some(paid)),
                        ]
                    } else if beside {
                        vec![past(debt, paid, Some(venus(StepOp::RepayPartial)))]
                    } else {
                        vec![past(debt, paid, two_steps.then(|| step(StepOp::BorrowFirst)))]
                    });
                    refused = (debt - strip, debt);
                }
                let mut listing = FakeListing {
                    swap_steps: Some((bid, own_part(U256::MAX, U256::MAX))),
                    ..credit_on(
                        1,
                        if beside {
                            vec![FakeLender::of(kind), FakeLender::of(2)]
                        } else {
                            vec![FakeLender::of(kind)]
                        },
                    )
                };
                let lane = U256::from(lane);
                listing.bid.custody_most = Some(lane);
                listing.bid.credit_route = Some((lane, U256::from(2_980_000_000u64)));
                listing.bid.refused =
                    least_loan.then(|| (U256::from(refused.0), U256::from(refused.1)));
                listing
            };
            let milli = 1_000_000_000_000_000u128;
            let states =
                [
                    [120 * milli, 190 * milli, 550 * milli, 3 * milli],
                    [90 * milli, 90 * milli, 390 * milli, 40 * milli],
                ]
                .map(|[lane, own, debt, strip]| {
                    if stopped {
                        [0, 0, debt, strip]
                    } else {
                        [lane, own, debt, strip]
                    }
                });
            let first = listing(states[0]);
            let node = FakeNode::new(vec![first.clone()]);
            let now = node.timestamp * 1000;
            let node = Arc::new(Mutex::new(node));
            let server = FakeNode::spawn_shared(Arc::clone(&node)).await;
            let source = source(&server.url(), book_config(), now);

            for state in states {
                let [lane, own, debt, strip] = state;
                node.lock().unwrap().listings = vec![listing(state)];
                let mut past_debt = false;
                for poll in 0..20 {
                    let books = source.fetch().await.unwrap().books;
                    let side = state_for(&books, &first).side(SwapDirection::BaseToQuote);
                    let (top, _) = side.last().unwrap();
                    let was = past_debt;
                    past_debt = top > U256::from(debt);
                    assert!(past_debt || !was, "poll {poll}: the sizes past the debt are gone");
                    if poll < 8 {
                        continue;
                    }
                    let gaps = side.gaps();
                    let mut ends = if stopped { vec![] } else { vec![lane, own] };
                    if owes && (least_loan || (two_steps && !behind)) {
                        ends.push(debt);
                    }
                    if behind {
                        ends.push(debt / 2);
                    }
                    for end in ends {
                        let end = U256::from(end);
                        assert!(
                            gaps.iter()
                                .any(|&(low, high)| low <= end && end <= high),
                            "poll {poll}: no gap at {end} in {gaps:?}"
                        );
                    }
                    for (low, high) in gaps {
                        let refuses = least_loan && {
                            let from = if owes { debt - strip } else { own };
                            low <= U256::from(from) && U256::from(from + strip) <= high
                        };
                        let most = high / U256::from(100u8) +
                            U256::from(if refuses { 3 * strip } else { 0 });
                        assert!(high - low <= most, "poll {poll}: no price from {low} to {high}");
                    }
                    assert!(top >= U256::from(900 * milli), "poll {poll}: the side ends at {top}");
                }
            }
        }

        /// Of a pool's two lenders of one pair the first can hold less room than its cash and caps
        /// say. Then the pool splits a loan between the two, can refuse a larger one, and gives one
        /// larger still from the second alone. With its second step off it gives each loan from one
        /// of the two. The polls find those sizes, narrow what stays
        /// without a price, and quote the side to its end.
        #[rstest]
        #[case::a_loan_split_then_the_second_alone([120, 300, 500, 500])]
        #[case::a_refused_stretch_between([120, 300, 500, 620])]
        #[case::all_of_it_between_two_first_asks([120, 300, 310, 330])]
        #[case::one_lender_a_loan([120, 300, 300, 300])]
        #[case::one_lender_a_loan_and_a_refused_stretch([120, 300, 300, 360])]
        #[tokio::test]
        async fn a_loan_the_second_lender_gives_alone_is_quoted(#[case] sizes: [u64; 4]) {
            use crate::pamm::protocols::efficient_prop::steps::{
                encode_plan, PoolPath, StepStatus, SwapStepPlan,
            };
            let milli = |size: u64| U256::from(size) * U256::from(1_000_000_000_000_000u64);
            let [own, first, both, second] = sizes.map(milli);
            let loan = |venue_id| StepDesc {
                op: StepOp::BorrowOwing,
                kind: VenueKind::MorphoBlue,
                venue_id,
            };
            let splits = both > first;
            let capability = StepCapability {
                multi_lender_pair: splits,
                two_way_cross: false,
                max_pool_steps: 1 + u8::from(splits),
            };
            let plan = |step1, step2, step1_bound_in| {
                encode_plan(SwapStepPlan {
                    capability,
                    status: StepStatus::Fillable,
                    pool_path: PoolPath::LenderSteps,
                    step1: Some(step1),
                    step2,
                    step1_bound_in,
                })
            };
            let side = |own| FakeSideSteps {
                capability,
                custody_max: own,
                own_coins_max: own,
                own_lender_read_max: own,
                ..FakeSideSteps::second_step_off(2)
            };
            let first_in = first.to::<u128>();
            let bid = FakeSideSteps {
                step1: Some(loan(0)),
                step1_bound_in: first_in,
                raw_above_bound: Some(
                    splits
                        .then(|| (first, plan(loan(0), Some(loan(1)), first_in)))
                        .into_iter()
                        .chain([(both, plan(loan(1), None, 0))])
                        .collect(),
                ),
                ..side(own)
            };
            let lends = FakeLender { flags: 0b101, ..FakeLender::of(0) };
            let mut listing = FakeListing {
                swap_steps: Some((bid, side(U256::MAX))),
                ..credit_on(1, vec![lends, lends])
            };
            listing.bid.custody_most = Some(own);
            listing.bid.credit_route = Some((own, U256::from(2_980_000_000u64)));
            listing.bid.refused = Some((both, second));
            let node = FakeNode::new(vec![listing.clone()]);
            let now = node.timestamp * 1000;
            let server = FakeNode::spawn_shared(Arc::new(Mutex::new(node))).await;
            let source = source(&server.url(), book_config(), now);

            for poll in 0..12 {
                let books = source.fetch().await.unwrap().books;
                if poll < 8 {
                    continue;
                }
                let side = state_for(&books, &listing).side(SwapDirection::BaseToQuote);
                let gaps = side.gaps();
                let edges = [(first, first), (both, second)];
                for (from, to) in edges
                    .into_iter()
                    .skip(usize::from(!splits))
                {
                    let (low, high) = gaps
                        .iter()
                        .copied()
                        .find(|&(low, high)| low <= from && to <= high)
                        .unwrap_or_else(|| panic!("poll {poll}: no gap at {from} in {gaps:?}"));
                    let most = high / U256::from(100u8) + U256::from(3u8) * (to - from);
                    assert!(high - low <= most, "poll {poll}: no price from {low} to {high}");
                }
                let (top, _) = side.last().unwrap();
                assert!(top >= milli(900), "poll {poll}: the side ends at {top}");
            }
        }

        /// `gas_limit_addition` stays at the worst case the pool can reach (`maxPoolSteps == 2`
        /// across either direction and all reachable venue kinds, even when current depth only
        /// reaches 1-step), and lowers strictly ONLY when `maxPoolSteps <= 1` on both directions.
        #[rstest]
        #[case::two_step_bid_even_with_one_step_depth_only(2, 1, 2, 5_650_000)]
        #[case::two_step_ask_only_keeps_two_step_limit(1, 2, 2, 5_650_000)]
        #[case::two_steps_at_morpho_blue_alone(2, 2, 0, 2_500_000)]
        #[case::max_steps_one_both_ways_lowers_to_one_step_limit(1, 1, 2, 4_200_000)]
        #[tokio::test]
        async fn gas_limit_addition_stays_at_pool_worst_case_and_lowers_only_when_max_steps_le_1(
            #[case] bid_max_steps: u8,
            #[case] ask_max_steps: u8,
            #[case] other_kind: u8,
            #[case] expected_limit: u64,
        ) {
            let custody_most = U256::from(100_000_000_000_000_000u64);
            let other = FakeLender { tokens: (1, 0), pair: 1, ..FakeLender::of(other_kind) };
            let mut listing = credit_on(1, vec![FakeLender::of(0), other]);
            // Current depth stops inside Step 1 (`step1_bound_in = 0`), yet `max_pool_steps`
            // controls the escalation-safe `gas_limit_addition`.
            listing.swap_steps = Some((
                FakeSideSteps {
                    capability: StepCapability {
                        multi_lender_pair: false,
                        two_way_cross: true,
                        max_pool_steps: bid_max_steps,
                    },
                    custody_max: custody_most,
                    own_coins_max: custody_most,
                    own_lender_read_max: custody_most,
                    step1: Some(StepDesc {
                        op: StepOp::BorrowFirst,
                        kind: VenueKind::MorphoBlue,
                        venue_id: 0,
                    }),
                    step1_bound_in: 0,
                    step2: None,
                    step1_bound_from: None,
                    step1_from: None,
                    step1_bound_in_large: None,
                    raw_capability_override: None,
                    raw_above_bound: None,
                    raw_on_size: None,
                },
                FakeSideSteps {
                    capability: StepCapability {
                        multi_lender_pair: false,
                        two_way_cross: true,
                        max_pool_steps: ask_max_steps,
                    },
                    custody_max: U256::MAX,
                    own_coins_max: U256::MAX,
                    own_lender_read_max: U256::MAX,
                    step1: None,
                    step1_bound_in: 0,
                    step2: None,
                    step1_bound_from: None,
                    step1_from: None,
                    step1_bound_in_large: None,
                    raw_capability_override: None,
                    raw_above_bound: None,
                    raw_on_size: None,
                },
            ));
            let published = books(FakeNode::new(vec![listing])).await;
            let book = &published[&id(1).to_string()];
            assert_eq!(gas_limit_attr(book), expected_limit);
        }

        /// Output drop across the Step-1/Step-2 boundary forbids interpolating a single chord
        /// across the drop while quoting larger Step-2 fills cleanly at 2-step gas.
        #[tokio::test]
        async fn step_edge_output_drop_forbids_chord_interpolation_end_to_end() {
            let custody_most = U256::from(100_000_000_000_000_000u64);
            let step1_bound: u128 = 500_000_000_000_000_000;
            let bound = U256::from(step1_bound);
            let delta = bound >> 8usize;

            let mut listing = credit_on(1, opposing_lenders(0));
            // Step 1 pays 2,980 USDC/WETH (at 0.5 WETH -> 1,490 USDC); Step 2 reprices whole swap
            // at 2,400 USDC/WETH (at 0.502 WETH -> 1,204 USDC < 1,490, recovering above ~0.621
            // WETH).
            listing.bid = FakeSide {
                credit_route: Some((custody_most, U256::from(2_980_000_000u64))),
                step2_route: Some((bound, U256::from(2_400_000_000u64))),
                custody_most: Some(custody_most),
                ..FakeSide::weth_bid()
            };
            listing.swap_steps = Some((
                FakeSideSteps {
                    capability: StepCapability {
                        multi_lender_pair: false,
                        two_way_cross: true,
                        max_pool_steps: 2,
                    },
                    custody_max: custody_most,
                    own_coins_max: custody_most,
                    own_lender_read_max: custody_most,
                    step1: Some(StepDesc {
                        op: StepOp::RepayFullAndFree,
                        kind: VenueKind::MorphoBlue,
                        venue_id: 0,
                    }),
                    step1_bound_in: step1_bound,
                    step2: Some(StepDesc {
                        op: StepOp::BorrowFirst,
                        kind: VenueKind::MorphoBlue,
                        venue_id: 1,
                    }),
                    step1_bound_from: None,
                    step1_from: None,
                    step1_bound_in_large: None,
                    raw_capability_override: None,
                    raw_above_bound: None,
                    raw_on_size: None,
                },
                FakeSideSteps {
                    capability: StepCapability {
                        multi_lender_pair: false,
                        two_way_cross: true,
                        max_pool_steps: 1,
                    },
                    custody_max: U256::MAX,
                    own_coins_max: U256::MAX,
                    own_lender_read_max: U256::MAX,
                    step1: None,
                    step1_bound_in: 0,
                    step2: None,
                    step1_bound_from: None,
                    step1_from: None,
                    step1_bound_in_large: None,
                    raw_capability_override: None,
                    raw_above_bound: None,
                    raw_on_size: None,
                },
            ));

            let published = books(FakeNode::new(vec![listing.clone()])).await;
            let state = state_for(&published, &listing);

            // Below/at `step1BoundIn`: 1-step gas.
            assert_eq!(
                charged(state, SwapDirection::BaseToQuote, bound).unwrap(),
                BigUint::from(MORPHO_REPAY_FULL_AND_FREE_GAS)
            );
            // Right above `step1BoundIn` where output dropped: refused (no chord across drop),
            // handing back the 1-step limit at 1-step gas.
            let err = charged(state, SwapDirection::BaseToQuote, bound + delta).unwrap_err();
            let SimulationError::InvalidInput(msg, Some(partial)) = err else {
                panic!("expected AcrossGasStep refusal, got {err:?}");
            };
            assert!(msg.contains("step transition"), "{msg}");
            assert_eq!(partial.gas, BigUint::from(MORPHO_REPAY_FULL_AND_FREE_GAS));
            // Past recovery (0.9 WETH): quoted cleanly at 2-step gas.
            assert_eq!(
                charged(state, SwapDirection::BaseToQuote, U256::from(900_000_000_000_000_000u64))
                    .unwrap(),
                BigUint::from(MORPHO_CROSS_GAS)
            );
        }

        /// Step class drift skips the affected sizes and keeps stable two-step liquidity.
        #[tokio::test]
        async fn step_class_drift_preserves_stable_sizes() {
            let custody_most = U256::from(100_000_000_000_000_000u64);
            let mut drifting = credit_on(1, opposing_lenders(0));
            drifting.swap_steps = Some((
                FakeSideSteps {
                    capability: StepCapability {
                        multi_lender_pair: false,
                        two_way_cross: true,
                        max_pool_steps: 2,
                    },
                    custody_max: custody_most,
                    own_coins_max: custody_most,
                    own_lender_read_max: custody_most,
                    step1: Some(StepDesc {
                        op: StepOp::RepayFullAndFree,
                        kind: VenueKind::MorphoBlue,
                        venue_id: 0,
                    }),
                    // At poll time `step1BoundIn = 0.5 WETH`; 3 s later it shrinks to `0.3 WETH`,
                    // so sizes in `(0.3, 0.5]` flip from 1-step to 2-step within the book's life.
                    step1_bound_in: 500_000_000_000_000_000,
                    step2: Some(StepDesc {
                        op: StepOp::BorrowFirst,
                        kind: VenueKind::MorphoBlue,
                        venue_id: 1,
                    }),
                    step1_bound_from: Some((
                        NODE_TIMESTAMP * 1000 + 3_000,
                        300_000_000_000_000_000,
                    )),
                    step1_from: None,
                    step1_bound_in_large: None,
                    raw_capability_override: None,
                    raw_above_bound: None,
                    raw_on_size: None,
                },
                FakeSideSteps {
                    capability: StepCapability {
                        multi_lender_pair: false,
                        two_way_cross: true,
                        max_pool_steps: 1,
                    },
                    custody_max: U256::MAX,
                    own_coins_max: U256::MAX,
                    own_lender_read_max: U256::MAX,
                    step1: None,
                    step1_bound_in: 0,
                    step2: None,
                    step1_bound_from: None,
                    step1_from: None,
                    step1_bound_in_large: None,
                    raw_capability_override: None,
                    raw_above_bound: None,
                    raw_on_size: None,
                },
            ));
            let published = books(FakeNode::new(vec![drifting.clone()])).await;
            let state = state_for(&published, &drifting);
            // 0.45 WETH drifted 1-step -> 2-step, so it is refused (AcrossGasStep gap).
            assert!(charged(
                state,
                SwapDirection::BaseToQuote,
                U256::from(450_000_000_000_000_000u64)
            )
            .is_err());
            // Sizes above 0.5 WETH keep a stable two-step plan.

            assert_eq!(
                charged(state, SwapDirection::BaseToQuote, U256::from(800_000_000_000_000_000u64))
                    .unwrap(),
                BigUint::from(MORPHO_CROSS_GAS)
            );
        }

        fn opposing_lenders(kind: u8) -> Vec<FakeLender> {
            vec![
                FakeLender::of(kind),
                FakeLender { tokens: (1, 0), pair: 1, ..FakeLender::of(kind) },
            ]
        }

        // Both directions have direct custody followed by an independently priced loan.
        pub(super) fn two_sided_credit() -> FakeListing {
            let mut listing = credit_on(1, opposing_lenders(0));
            let ask_custody = U256::from(300_000_000u64);
            listing.ask = FakeSide {
                credit_route: Some((ask_custody, U256::from(900_000_000_000_000_000u64))),
                custody_most: Some(ask_custody),
                ..FakeSide::weth_ask()
            };
            let side = |custody_max, venue_id| FakeSideSteps {
                custody_max,
                step1: Some(StepDesc {
                    op: StepOp::BorrowFirst,
                    kind: VenueKind::MorphoBlue,
                    venue_id,
                }),
                ..FakeSideSteps::second_step_off(1)
            };
            listing.swap_steps =
                Some((side(U256::from(100_000_000_000_000_000u64), 0), side(ask_custody, 1)));
            listing
        }

        pub(super) fn steps_on(listing: &mut FakeListing, ask: bool) -> &mut FakeSideSteps {
            let (bid_steps, ask_steps) = listing.swap_steps.as_mut().unwrap();
            if ask {
                ask_steps
            } else {
                bid_steps
            }
        }

        // Check custody and a size above the step edge on each side, even on refusal.
        async fn check_two_sides(
            listing: FakeListing,
            ask_first: bool,
            first: Option<u64>,
            other: Option<u64>,
            limit: u64,
        ) {
            let published = books(FakeNode::new(vec![listing.clone()])).await;
            assert_eq!(gas_limit_attr(&published[&id(listing.id).to_string()]), limit);
            let state = state_for(&published, &listing);
            for (ask, expected) in [(ask_first, first), (!ask_first, other)] {
                let (dir, cash, loan) = if ask {
                    (SwapDirection::QuoteToBase, 150_000_000u64, 2_400_000_000u64)
                } else {
                    (SwapDirection::BaseToQuote, 50_000_000_000_000_000, 800_000_000_000_000_000)
                };
                assert_eq!(
                    charged(state, dir, U256::from(cash)).unwrap(),
                    BigUint::from(DIRECT_GAS)
                );
                let quote = charged(state, dir, U256::from(loan));
                match expected {
                    Some(gas) => assert_eq!(quote.unwrap(), BigUint::from(gas), "ask={ask}"),
                    None => assert!(quote.is_err(), "unexpected loan, ask={ask}"),
                }
            }
        }

        #[tokio::test]
        async fn each_direction_can_cross_or_use_two_lenders_opposite_a_one_step_loan() {
            for ask in [false, true] {
                for cross in [true, false] {
                    let mut listing = two_sided_credit();
                    let first = usize::from(ask);
                    let second = if cross {
                        u8::from(!ask)
                    } else {
                        let mut lender = listing.lenders[first];
                        lender.flags = LENDING;
                        listing.lenders[first] = lender;
                        listing.lenders.push(lender);
                        2
                    };
                    let side = steps_on(&mut listing, ask);
                    side.capability = StepCapability {
                        multi_lender_pair: !cross,
                        two_way_cross: cross,
                        max_pool_steps: 2,
                    };
                    if cross {
                        side.step1.as_mut().unwrap().op = StepOp::RepayFullAndFree;
                    }
                    side.step1_bound_in = if ask { 1_400_000_000 } else { 470_000_000_000_000_000 };
                    side.step2 = Some(StepDesc {
                        op: StepOp::BorrowFirst,
                        kind: VenueKind::MorphoBlue,
                        venue_id: second,
                    });
                    let (expected, limit) = if cross {
                        (MORPHO_CROSS_GAS, 2_500_000)
                    } else {
                        (MORPHO_TWO_BORROWS_GAS, 3_265_000)
                    };
                    check_two_sides(
                        listing,
                        ask,
                        Some(expected),
                        Some(MORPHO_BORROW_FIRST_GAS),
                        limit,
                    )
                    .await;
                }
            }
        }

        #[tokio::test]
        async fn unreadable_headers_keep_custody_and_the_other_directions_loan() {
            use crate::pamm::protocols::efficient_prop::steps::encode_capability;

            let one = FakeSideSteps::second_step_off(1).capability;
            let word = encode_capability(one);
            let reserved = word | (U256::from(1u8) << 224usize);
            let clear = word ^ (U256::from(1u8) << 255usize);
            let inconsistent = encode_capability(StepCapability { max_pool_steps: 2, ..one });
            for ask in [false, true] {
                for bad in [
                    RawCapabilityOverride::Revert,
                    RawCapabilityOverride::Bytes(reserved.to_be_bytes_vec()),
                    RawCapabilityOverride::Bytes(clear.to_be_bytes_vec()),
                    RawCapabilityOverride::Bytes(inconsistent.to_be_bytes_vec()),
                ] {
                    let mut listing = two_sided_credit();
                    listing.lenders[usize::from(ask)].kind = 2;
                    let side = steps_on(&mut listing, ask);
                    side.step1.as_mut().unwrap().kind = VenueKind::VenusCore;
                    side.raw_capability_override = Some(bad);
                    check_two_sides(listing, ask, None, Some(455_000), 5_650_000).await;
                }
            }

            let mut listing = two_sided_credit();
            listing.lenders[1].kind = 2;
            steps_on(&mut listing, true)
                .step1
                .as_mut()
                .unwrap()
                .kind = VenueKind::VenusCore;
            for ask in [false, true] {
                steps_on(&mut listing, ask).raw_capability_override =
                    Some(RawCapabilityOverride::Bytes(reserved.to_be_bytes_vec()));
            }
            check_two_sides(listing, false, None, None, 5_650_000).await;
        }

        #[tokio::test]
        async fn a_loan_at_one_of_two_lenders_of_a_pair_needs_no_bit() {
            for ask in [false, true] {
                let mut listing = two_sided_credit();
                let lender = &mut listing.lenders[usize::from(ask)];
                lender.flags = LENDING;
                let duplicate = *lender;
                listing.lenders.push(duplicate);
                for bit in [false, true] {
                    steps_on(&mut listing, ask)
                        .capability
                        .multi_lender_pair = bit;
                    check_two_sides(listing.clone(), ask, Some(455_000), Some(455_000), 2_415_000)
                        .await;
                }
            }
        }

        #[tokio::test]
        async fn a_route_beside_an_unread_lender_needs_available_coins() {
            for ask in [false, true] {
                let mut listing = two_sided_credit();
                listing.lenders.push(FakeLender::of(0));
                listing.pool_answers = vec![(PoolView::Lender(2), None)];
                let side = steps_on(&mut listing, ask);
                side.own_coins_max = U256::MAX;
                side.capability = StepCapability {
                    two_way_cross: true,
                    multi_lender_pair: false,
                    max_pool_steps: 2,
                };
                check_two_sides(listing, ask, None, Some(455_000), 5_650_000 + 1_370_000).await;
            }
        }

        /// A pair's debt cap counts what is owed at each of its lenders, so a loan at one reads
        /// those fenced off or in bad debt too, and the limit holds them. A retired one isn't read.
        #[rstest]
        #[case::morpho_blue(0, 165_000 + 600_000)]
        #[case::aave_v3(1, 600_000 + 600_000)]
        #[case::venus(2, 1_370_000 + 600_000)]
        #[tokio::test]
        async fn a_lender_that_no_step_can_use_is_in_the_limit(
            #[case] kind: u8,
            #[case] beside: u64,
        ) {
            for (flags, more) in [
                (LENDING | 0b10, beside),
                (0b11, beside),
                (LENDING | 0b100_0000, beside),
                (LENDING & !1, 0),
            ] {
                let mut listing = two_sided_credit();
                listing
                    .lenders
                    .push(FakeLender { flags, ..FakeLender::of(kind) });
                check_two_sides(listing, false, Some(455_000), Some(455_000), 1_650_000 + more)
                    .await;
            }
        }

        #[tokio::test]
        async fn routed_zero_step_fills_need_a_header_and_enough_coins_without_open_lenders() {
            for ask in [false, true] {
                let mut base = two_sided_credit();
                base.lenders.clear();
                for side in [false, true] {
                    steps_on(&mut base, side).own_coins_max = U256::MAX;
                }
                let (token, held) =
                    if ask { (0, 1_000_000_000_000_000_000) } else { (1, 3_000_000_000) };
                base.pool_answers =
                    vec![(PoolView::Custody(token), Some(answer(&[word(held), word(0)])))];
                check_two_sides(base.clone(), ask, Some(210_000), None, 550_000).await;

                let mut unreadable = base.clone();
                unreadable
                    .pool_answers
                    .push((PoolView::LenderCount, None));
                check_two_sides(unreadable, ask, Some(210_000), None, 4_200_000).await;

                let mut idle = base.clone();
                idle.pool_answers =
                    vec![(PoolView::Custody(token), Some(answer(&[word(held), word(held)])))];
                check_two_sides(idle, ask, None, None, 550_000).await;

                let side = steps_on(&mut base, ask);
                side.raw_capability_override = Some(RawCapabilityOverride::Revert);
                check_two_sides(base, ask, None, None, 550_000).await;
            }
        }

        #[tokio::test]
        async fn sized_plans_must_echo_their_own_header() {
            use crate::pamm::protocols::efficient_prop::steps::encode_capability;

            let cross =
                StepCapability { multi_lender_pair: false, two_way_cross: true, max_pool_steps: 2 };
            for ask in [false, true] {
                for echoed in [
                    StepCapability { max_pool_steps: 1, ..cross },
                    StepCapability { multi_lender_pair: true, ..cross },
                    StepCapability { two_way_cross: false, max_pool_steps: 1, ..cross },
                ] {
                    let mut listing = two_sided_credit();
                    let side = steps_on(&mut listing, ask);
                    side.raw_capability_override = Some(RawCapabilityOverride::Bytes(
                        encode_capability(cross).to_be_bytes_vec(),
                    ));
                    side.capability = echoed;
                    steps_on(&mut listing, !ask).capability = echoed;
                    check_two_sides(listing, ask, None, Some(455_000), 2_500_000).await;
                }
            }
        }

        /// Path 2 selects the gas row for spending own coins after a lender read.
        #[tokio::test]
        async fn path_two_uses_its_own_gas_row() {
            let custody_most = U256::from(100_000_000_000_000_000u64);
            let own_coins_max = U256::from(200_000_000_000_000_000u64);
            let lender_read_max = U256::from(350_000_000_000_000_000u64);
            let mut path2_listing = credit_on(2, vec![FakeLender::of(1)]);
            path2_listing.swap_steps = Some((
                FakeSideSteps {
                    capability: StepCapability {
                        multi_lender_pair: false,
                        two_way_cross: true,
                        max_pool_steps: 2,
                    },
                    custody_max: custody_most,
                    own_coins_max,
                    own_lender_read_max: lender_read_max,
                    step1: Some(StepDesc {
                        op: StepOp::BorrowFirst,
                        kind: VenueKind::AaveV3,
                        venue_id: 0,
                    }),
                    step1_bound_in: 0,
                    step2: None,
                    step1_bound_from: None,
                    step1_from: None,
                    step1_bound_in_large: None,
                    raw_capability_override: None,
                    raw_above_bound: None,
                    raw_on_size: None,
                },
                FakeSideSteps {
                    capability: StepCapability {
                        multi_lender_pair: false,
                        two_way_cross: true,
                        max_pool_steps: 1,
                    },
                    custody_max: U256::MAX,
                    own_coins_max: U256::MAX,
                    own_lender_read_max: U256::MAX,
                    step1: None,
                    step1_bound_in: 0,
                    step2: None,
                    step1_bound_from: None,
                    step1_from: None,
                    step1_bound_in_large: None,
                    raw_capability_override: None,
                    raw_above_bound: None,
                    raw_on_size: None,
                },
            ));
            let published = books(FakeNode::new(vec![path2_listing.clone()])).await;
            let state = state_for(&published, &path2_listing);
            assert_eq!(
                charged(state, SwapDirection::BaseToQuote, U256::from(150_000_000_000_000_000u64))
                    .unwrap(),
                BigUint::from(210_000u64)
            );
            assert_eq!(
                charged(state, SwapDirection::BaseToQuote, U256::from(300_000_000_000_000_000u64))
                    .unwrap(),
                BigUint::from(370_000u64)
            );
            assert_eq!(
                charged(state, SwapDirection::BaseToQuote, U256::from(600_000_000_000_000_000u64))
                    .unwrap(),
                BigUint::from(755_000u64)
            );
        }

        /// A pool with safety hooks is charged as one that reads its lender, where an open lender
        /// takes the token a swap pays out as its pledge. The bid pays out the quote token, the ask
        /// the base one.
        #[rstest]
        #[case::pledged_by_the_bid(1, (1, 0), 2, [840_000, 270_000])]
        #[case::pledged_by_the_ask(1, (0, 1), 2, [270_000, 840_000])]
        #[case::at_morpho_blue(1, (1, 0), 0, [330_000, 270_000])]
        #[case::no_hook(0, (1, 0), 2, [210_000, 210_000])]
        #[tokio::test]
        async fn a_pool_with_safety_hooks_is_charged_as_one_that_reads_its_lender(
            #[case] safety_hooks: usize,
            #[case] tokens: (u8, u8),
            #[case] kind: u8,
            #[case] charges: [u64; 2],
        ) {
            let mut listing = FakeListing { safety_hooks, ..two_sided_credit() };
            listing.lenders = vec![FakeLender { tokens, ..FakeLender::of(kind) }];
            for side in [false, true] {
                steps_on(&mut listing, side).own_coins_max = U256::MAX;
            }

            let published = books(FakeNode::new(vec![listing.clone()])).await;

            let state = state_for(&published, &listing);
            let charged = [
                (SwapDirection::BaseToQuote, U256::from(800_000_000_000_000_000u64)),
                (SwapDirection::QuoteToBase, U256::from(2_400_000_000u64)),
            ]
            .map(|(direction, amount)| charged(state, direction, amount).unwrap());
            assert_eq!(charged, charges.map(BigUint::from));
        }

        /// A pool whose lenders don't all answer may reach any: what reads its lender is charged as
        /// at Venus, the dearest, and its limit counts one more read there, and the hooks as there.
        #[tokio::test]
        async fn a_lender_not_read_counts_as_the_dearest() {
            let mut listing = FakeListing { safety_hooks: 1, ..two_sided_credit() };
            for side in [false, true] {
                steps_on(&mut listing, side).own_lender_read_max = U256::MAX;
            }
            let held = |amount: u64| Some(answer(&[word(amount), word(0)]));
            listing.pool_answers = vec![
                (PoolView::Lender(1), None),
                (PoolView::Custody(0), held(1_000_000_000_000_000_000)),
                (PoolView::Custody(1), held(3_000_000_000)),
            ];

            let published = books(FakeNode::new(vec![listing.clone()])).await;

            assert_eq!(gas_limit_attr(&published[&id(1).to_string()]), 5_970_000 + 1_370_000);
            let state = state_for(&published, &listing);
            for (direction, amount) in [
                (SwapDirection::BaseToQuote, 800_000_000_000_000_000u64),
                (SwapDirection::QuoteToBase, 2_400_000_000),
            ] {
                let charge = charged(state, direction, U256::from(amount)).unwrap();
                assert_eq!(charge, BigUint::from(840_000u64), "{direction:?}");
            }
        }

        /// A pool may have many lenders, of several kinds: each listing goes by those of its own
        /// pair, wherever they stand among them, and the others add nothing to its charge or limit.
        #[rstest]
        #[case::aave_v3_at_the_last(62, VenueKind::AaveV3, 755_000, 2_900_000)]
        #[case::morpho_blue_past_the_eighth(9, VenueKind::MorphoBlue, 455_000, 2_500_000)]
        #[tokio::test]
        async fn a_listing_goes_by_its_own_pairs_lenders_among_many(
            #[case] first: u8,
            #[case] kind: VenueKind,
            #[case] charge: u64,
            #[case] limit: u64,
        ) {
            let mut listing = two_sided_credit();
            let others =
                [0, 1, 2, 3].map(|kind| FakeLender { tokens: (0, 2), ..FakeLender::of(kind) });
            listing.lenders = others
                .into_iter()
                .cycle()
                .take(usize::from(first))
                .chain(opposing_lenders(kind.to_u8()))
                .collect();
            for ask in [false, true] {
                let side = steps_on(&mut listing, ask);
                side.capability = StepCapability {
                    multi_lender_pair: false,
                    two_way_cross: true,
                    max_pool_steps: 2,
                };
                let step = side.step1.as_mut().unwrap();
                step.kind = kind;
                step.venue_id = first + u8::from(ask);
            }

            check_two_sides(listing, false, Some(charge), Some(charge), limit).await;
        }

        /// What a poll asks of a pool whose listings borrow, each at one lender or two each way
        /// among all the pool's, once the gaps between its sizes are narrowed: `aggregate3`'s
        /// calls, the `eth_call`s that hold them, storage words and requests. Each listing is asked
        /// in requests of its own. A poll that finds nothing moved asks `look` alone.
        #[rstest]
        #[case::one(1, 1, false, [148, 6, 8, 4], [15, 1, 0, 1])]
        #[case::one_with_two_lenders_each_way(1, 2, false, [334, 11, 8, 6], [15, 1, 0, 1])]
        #[case::ten(10, 1, false, [1_550, 53, 71, 31], [42, 1, 0, 1])]
        #[case::ten_of_one_pool(10, 1, true, [1_532, 52, 71, 31], [24, 1, 0, 1])]
        #[tokio::test]
        async fn what_a_poll_costs_by_the_listings_that_borrow(
            #[case] listings: u8,
            #[case] each_way: u8,
            #[case] one_pool: bool,
            #[case] whole: [usize; 4],
            #[case] look: [usize; 4],
        ) {
            let lenders: Vec<_> = (1..=listings)
                .flat_map(|quote| {
                    [(0, quote), (quote, 0)].map(|tokens| {
                        (0..each_way).map(move |next| FakeLender {
                            tokens,
                            pair: 2 * (quote - 1) + u8::from(tokens.0 != 0),
                            // Live, and it lends.
                            flags: 5,
                            ..FakeLender::of((quote + next) % 2)
                        })
                    })
                })
                .flatten()
                .collect();
            let node = FakeNode::new(
                (1..=listings)
                    .map(|quote| {
                        let mut listing = two_sided_credit();
                        listing.id = u32::from(quote);
                        listing.desk = u32::from(quote);
                        listing.door_listing = u32::from(quote);
                        listing.pool = own_pool(if one_pool { 1 } else { u32::from(quote) });
                        listing.quote = Address::repeat_byte(quote);
                        listing.quote_index = Some(quote);
                        listing.lenders = lenders.clone();
                        for ask in [false, true] {
                            let side = steps_on(&mut listing, ask);
                            side.capability = StepCapability {
                                multi_lender_pair: each_way > 1,
                                two_way_cross: true,
                                max_pool_steps: 2,
                            };
                            let step = side.step1.as_mut().unwrap();
                            step.kind = VenueKind::from_u8(quote % 2).unwrap();
                            step.venue_id = each_way * (2 * (quote - 1) + u8::from(ask));
                        }
                        listing
                    })
                    .collect(),
            );
            let counts = asked(&node);
            let node = node.spawn().await;
            let mut config = book_config();
            let tokens = Arc::make_mut(&mut config.tokens);
            for quote in 1..=listings {
                let mut token = usdc();
                token.address = bytes(Address::repeat_byte(quote));
                tokens.insert(token.address.clone(), token);
            }
            let mut source = unpolled_source(
                feed_builder(config, node.url())
                    .with_approved_desks(cells(1..=u32::from(listings))),
            );
            after_polls(&source, 8).await;
            for (whole_every, asks) in [(Duration::ZERO, whole), (Duration::MAX, look)] {
                source.reader.whole_every = whole_every;
                source.reader.lenders_every = whole_every;
                let (before, requests) = (counts(), node.request_count());

                let served = after_polls(&source, 1).await;

                assert_eq!(served.len(), usize::from(listings));
                let after = counts();
                let [calls, eth_calls, words] = [0, 1, 2].map(|count| after[count] - before[count]);
                assert_eq!([calls, eth_calls, words, node.request_count() - requests], asks);
            }
        }

        /// A pair can have Morpho Blue lend one way and Aave V3 the other: each step is charged its
        /// own lender's figure, a swap over both the figure measured with the two in that order,
        /// and the limit is the dearer lender's.
        #[rstest]
        #[case::morpho_blue_first(0, 1, 455_000, 1_000_000)]
        #[case::aave_v3_first(1, 0, 755_000, 925_000)]
        #[tokio::test]
        async fn a_pair_with_two_kinds_of_lender_is_charged_by_the_steps_it_takes(
            #[case] first: u8,
            #[case] second: u8,
            #[case] opposite: u64,
            #[case] crossing: u64,
        ) {
            let mut listing = two_sided_credit();
            listing.lenders[0].kind = first;
            listing.lenders[1].kind = second;
            let [first, second] = [first, second].map(|kind| VenueKind::from_u8(kind).unwrap());
            // The ask pays back what the bid borrowed at the first lender, then borrows at the
            // second; the bid borrows at the first.
            steps_on(&mut listing, false)
                .step1
                .as_mut()
                .unwrap()
                .kind = first;
            let ask = steps_on(&mut listing, true);
            ask.capability =
                StepCapability { multi_lender_pair: false, two_way_cross: true, max_pool_steps: 2 };
            ask.step1 = Some(StepDesc { op: StepOp::RepayFullAndFree, kind: first, venue_id: 0 });
            ask.step1_bound_in = 1_400_000_000;
            ask.step2 = Some(StepDesc { op: StepOp::BorrowFirst, kind: second, venue_id: 1 });

            check_two_sides(listing, true, Some(crossing), Some(opposite), 2_900_000).await;
        }

        /// Quotes Venus Core two-step crossings at their measured pair and the two steps' limit,
        /// closes invalid 2-step pairings (`BorrowFirst -> BorrowFirst` without bit 254), charges
        /// valid unmeasured 2-step pairs (`BorrowFirst -> BorrowFirst` with bit 254) their dearer
        /// step and 115,000, names one step's limit when bits 253 and 254 are both 0, and bills
        /// legacy reverting pools at Venus's least step while bit-255-enabled pools bill per-op
        /// Venus 1-step rows.
        #[tokio::test]
        async fn measured_venus_two_step_crossing_uses_production_gas_table_and_4m_limit() {
            let custody_most = U256::from(100_000_000_000_000_000u64);
            let own_coins_max = U256::from(200_000_000_000_000_000u64);
            let step1_bound: u128 = 500_000_000_000_000_000;
            let bound = U256::from(step1_bound);
            let delta = bound >> 8usize;

            let venus_lenders = vec![
                FakeLender::of(2),
                FakeLender { tokens: (1, 0), pair: 1, ..FakeLender::of(2) },
            ];
            let bid_cap =
                StepCapability { multi_lender_pair: false, two_way_cross: true, max_pool_steps: 2 };
            let ask_cap =
                StepCapability { multi_lender_pair: false, two_way_cross: true, max_pool_steps: 2 };

            // 1. Full Venus two-step crossing.
            let mut crossing = credit_on(1, venus_lenders.clone());
            crossing.swap_steps = Some((
                FakeSideSteps {
                    capability: bid_cap,
                    custody_max: custody_most,
                    own_coins_max,
                    own_lender_read_max: own_coins_max,
                    step1: Some(StepDesc {
                        op: StepOp::RepayFullAndFree,
                        kind: VenueKind::VenusCore,
                        venue_id: 0,
                    }),
                    step1_bound_in: step1_bound,
                    step2: Some(StepDesc {
                        op: StepOp::BorrowFirst,
                        kind: VenueKind::VenusCore,
                        venue_id: 1,
                    }),
                    step1_bound_from: None,
                    step1_from: None,
                    step1_bound_in_large: None,
                    raw_capability_override: None,
                    raw_above_bound: None,
                    raw_on_size: None,
                },
                FakeSideSteps {
                    capability: ask_cap,
                    custody_max: U256::MAX,
                    own_coins_max: U256::MAX,
                    own_lender_read_max: U256::MAX,
                    step1: None,
                    step1_bound_in: 0,
                    step2: None,
                    step1_bound_from: None,
                    step1_from: None,
                    step1_bound_in_large: None,
                    raw_capability_override: None,
                    raw_above_bound: None,
                    raw_on_size: None,
                },
            ));
            let published = books(FakeNode::new(vec![crossing.clone()])).await;
            let book = &published[&id(1).to_string()];
            assert_eq!(gas_limit_attr(book), 5_650_000);
            let state = state_for(&published, &crossing);
            assert_eq!(
                charged(state, SwapDirection::BaseToQuote, U256::from(50_000_000_000_000_000u64))
                    .unwrap(),
                BigUint::from(DIRECT_GAS)
            );
            assert_eq!(
                charged(state, SwapDirection::BaseToQuote, U256::from(150_000_000_000_000_000u64))
                    .unwrap(),
                BigUint::from(210_000u64)
            );
            assert_eq!(
                charged(state, SwapDirection::BaseToQuote, bound - delta).unwrap(),
                BigUint::from(VENUS_REPAY_FULL_AND_FREE_GAS)
            );
            assert_eq!(
                charged(state, SwapDirection::BaseToQuote, bound).unwrap(),
                BigUint::from(VENUS_REPAY_FULL_AND_FREE_GAS)
            );
            assert_eq!(
                charged(state, SwapDirection::BaseToQuote, bound + delta).unwrap(),
                BigUint::from(VENUS_CROSS_GAS)
            );
            assert_eq!(
                charged(state, SwapDirection::BaseToQuote, U256::from(800_000_000_000_000_000u64))
                    .unwrap(),
                BigUint::from(VENUS_CROSS_GAS)
            );

            // 2a. Venus `BorrowFirst -> BorrowFirst` WITHOUT bit 254 (`multi_lender_pair = 0`):
            //     invalid pairing closes sizes above `step1BoundIn` while keeping 1-step sizes
            //     served.
            let mut missing_bit254 = crossing.clone();
            if let Some((ref mut bid_steps, _)) = missing_bit254.swap_steps {
                bid_steps.step1 = Some(StepDesc {
                    op: StepOp::BorrowFirst,
                    kind: VenueKind::VenusCore,
                    venue_id: 0,
                });
            }
            let partial = books(FakeNode::new(vec![missing_bit254.clone()])).await;
            assert_eq!(gas_limit_attr(&partial[&id(1).to_string()]), 5_650_000);
            let partial_state = state_for(&partial, &missing_bit254);
            assert_eq!(
                charged(partial_state, SwapDirection::BaseToQuote, bound).unwrap(),
                BigUint::from(VENUS_BORROW_FIRST_GAS)
            );
            assert!(charged(partial_state, SwapDirection::BaseToQuote, bound + delta).is_err());

            // 2b. Venus `BorrowFirst -> BorrowFirst` WITH bit 254 (`multi_lender_pair = 1`):
            //     valid unmeasured 2-step pair does NOT close the pool; quotes its dearer
            //     step and 115,000 at the two steps' limit.
            let mut valid_unmeasured = missing_bit254.clone();
            if let Some((ref mut bid_steps, ref mut ask_steps)) = valid_unmeasured.swap_steps {
                bid_steps.capability.multi_lender_pair = true;
                ask_steps.capability.multi_lender_pair = true;
            }
            let fallback = books(FakeNode::new(vec![valid_unmeasured.clone()])).await;
            assert_eq!(gas_limit_attr(&fallback[&id(1).to_string()]), 5_650_000);
            let fallback_state = state_for(&fallback, &valid_unmeasured);
            assert_eq!(
                charged(fallback_state, SwapDirection::BaseToQuote, bound).unwrap(),
                BigUint::from(VENUS_BORROW_FIRST_GAS)
            );
            assert_eq!(
                charged(fallback_state, SwapDirection::BaseToQuote, bound + delta).unwrap(),
                BigUint::from(1_815_000u64)
            );

            // 3. Bits 253 == 0 && 254 == 0 on Venus: one step's limit. A legacy reverting pool
            //    names two steps' and keeps Venus's least step; a bit-255-enabled one bills per op.
            let legacy_venus = credit_on(2, venus_lenders.clone());
            let mut off_venus = legacy_venus.clone();
            off_venus.swap_steps = Some((
                FakeSideSteps {
                    custody_max: custody_most,
                    own_coins_max: custody_most,
                    own_lender_read_max: custody_most,
                    step1: Some(StepDesc {
                        op: StepOp::BorrowOwing,
                        kind: VenueKind::VenusCore,
                        venue_id: 0,
                    }),
                    ..FakeSideSteps::second_step_off(1)
                },
                FakeSideSteps::second_step_off(1),
            ));
            let legacy_books = books(FakeNode::new(vec![legacy_venus.clone()])).await;
            let off_books = books(FakeNode::new(vec![off_venus.clone()])).await;
            assert_eq!(gas_limit_attr(&legacy_books[&id(2).to_string()]), 5_650_000);
            assert_eq!(gas_limit_attr(&off_books[&id(2).to_string()]), 4_200_000);
            assert_eq!(
                charged(state_for(&legacy_books, &legacy_venus), SwapDirection::BaseToQuote, bound)
                    .unwrap(),
                BigUint::from(VENUS_REPAY_FULL_AND_FREE_GAS)
            );
            assert_eq!(
                charged(state_for(&off_books, &off_venus), SwapDirection::BaseToQuote, bound)
                    .unwrap(),
                BigUint::from(VENUS_BORROW_OWING_GAS)
            );
        }

        /// Shifting `step1BoundIn` across the sampling window (`+1 wei`, `-1 wei`, `+10 bps`) or
        /// flipping a first step's operation at identical gas
        /// never amputates 2-step liquidity: `step1_bound_sizes` omits exact `bound`, unstable
        /// grid points landing inside the shifting edge are skipped with `AcrossGasStep`, and
        /// same-gas 1-step op changes remain stable.
        #[tokio::test]
        async fn window_step_edge_shift_and_same_gas_op_change_preserve_two_step_liquidity() {
            let custody_most = U256::from(100_000_000_000_000_000u64);
            let venus_lenders = vec![
                FakeLender::of(2),
                FakeLender { tokens: (1, 0), pair: 1, ..FakeLender::of(2) },
            ];
            let bid_cap =
                StepCapability { multi_lender_pair: false, two_way_cross: true, max_pool_steps: 2 };
            let ask_cap =
                StepCapability { multi_lender_pair: false, two_way_cross: true, max_pool_steps: 2 };
            let ask_custody = FakeSideSteps {
                capability: ask_cap,
                custody_max: U256::MAX,
                own_coins_max: U256::MAX,
                own_lender_read_max: U256::MAX,
                step1: None,
                step1_bound_in: 0,
                step2: None,
                step1_bound_from: None,
                step1_from: None,
                step1_bound_in_large: None,
                raw_capability_override: None,
                raw_above_bound: None,
                raw_on_size: None,
            };

            // 1. Non-grid `step1BoundIn` (0.47 WETH) shifts by +10 bps across the window: exact
            //    `bound` is NOT injected into `bid_points`, both flanking probes survive cleanly,
            //    and `bound` itself lies in the unquoted `AcrossGasStep` gap.
            let non_grid: u128 = 470_000_000_000_000_000;
            let ng_bound = U256::from(non_grid);
            let ng_delta = ng_bound >> 8usize;
            let mut non_grid_listing = credit_on(1, venus_lenders.clone());
            non_grid_listing.swap_steps = Some((
                FakeSideSteps {
                    capability: bid_cap,
                    custody_max: custody_most,
                    own_coins_max: custody_most,
                    own_lender_read_max: custody_most,
                    step1: Some(StepDesc {
                        op: StepOp::RepayFullAndFree,
                        kind: VenueKind::VenusCore,
                        venue_id: 0,
                    }),
                    step1_bound_in: non_grid,
                    step2: Some(StepDesc {
                        op: StepOp::BorrowFirst,
                        kind: VenueKind::VenusCore,
                        venue_id: 1,
                    }),
                    step1_bound_from: Some((
                        NODE_TIMESTAMP * 1000 + 3_000,
                        non_grid + 470_000_000_000_000, // +10 bps
                    )),
                    step1_from: None,
                    step1_bound_in_large: None,
                    raw_capability_override: None,
                    raw_above_bound: None,
                    raw_on_size: None,
                },
                ask_custody.clone(),
            ));
            let published = books(FakeNode::new(vec![non_grid_listing.clone()])).await;
            let state = state_for(&published, &non_grid_listing);
            let pts = state
                .side(SwapDirection::BaseToQuote)
                .points();
            assert!(pts
                .iter()
                .any(|&(s, _)| s == ng_bound - ng_delta));
            assert!(pts
                .iter()
                .any(|&(s, _)| s == ng_bound + ng_delta));
            assert!(
                !pts.iter().any(|&(s, _)| s == ng_bound),
                "exact step1BoundIn must not be injected into sampled ladder"
            );
            assert_eq!(
                charged(state, SwapDirection::BaseToQuote, ng_bound - ng_delta).unwrap(),
                BigUint::from(VENUS_REPAY_FULL_AND_FREE_GAS)
            );
            assert!(charged(state, SwapDirection::BaseToQuote, ng_bound).is_err());
            assert_eq!(
                charged(state, SwapDirection::BaseToQuote, ng_bound + ng_delta).unwrap(),
                BigUint::from(VENUS_CROSS_GAS)
            );
            assert_eq!(
                charged(state, SwapDirection::BaseToQuote, U256::from(800_000_000_000_000_000u64))
                    .unwrap(),
                BigUint::from(VENUS_CROSS_GAS)
            );

            // 2. Grid-aligned `0.5 WETH` point flips `1-step <-> 2-step` when `step1BoundIn` shifts
            //    by 1 wei or 10 bps across the window: skipped with `AcrossGasStep`, never
            //    amputating 2-step liquidity above it.
            let grid_bound: u128 = 500_000_000_000_000_000;
            let g_bound = U256::from(grid_bound);
            let g_delta = g_bound >> 8usize;
            for (listing_id, initial, shifted) in [
                (2u32, grid_bound, grid_bound - 1), // -1 wei (1-step -> 2-step)
                (3u32, grid_bound - 1, grid_bound), // +1 wei (2-step -> 1-step)
                (4u32, grid_bound - 250_000_000_000_000, grid_bound + 250_000_000_000_000), /* +10 bps */
            ] {
                let mut listing = credit_on(listing_id, venus_lenders.clone());
                listing.swap_steps = Some((
                    FakeSideSteps {
                        capability: bid_cap,
                        custody_max: custody_most,
                        own_coins_max: custody_most,
                        own_lender_read_max: custody_most,
                        step1: Some(StepDesc {
                            op: StepOp::RepayFullAndFree,
                            kind: VenueKind::VenusCore,
                            venue_id: 0,
                        }),
                        step1_bound_in: initial,
                        step2: Some(StepDesc {
                            op: StepOp::BorrowFirst,
                            kind: VenueKind::VenusCore,
                            venue_id: 1,
                        }),
                        step1_bound_from: Some((NODE_TIMESTAMP * 1000 + 3_000, shifted)),
                        step1_from: None,
                        step1_bound_in_large: None,
                        raw_capability_override: None,
                        raw_above_bound: None,
                        raw_on_size: None,
                    },
                    ask_custody.clone(),
                ));
                let init_u256 = U256::from(initial);
                let init_delta = init_u256 >> 8usize;
                let published = books(FakeNode::new(vec![listing.clone()])).await;
                let state = state_for(&published, &listing);
                assert_eq!(
                    charged(state, SwapDirection::BaseToQuote, init_u256 - init_delta).unwrap(),
                    BigUint::from(VENUS_REPAY_FULL_AND_FREE_GAS)
                );
                assert!(charged(state, SwapDirection::BaseToQuote, g_bound).is_err());
                assert_eq!(
                    charged(state, SwapDirection::BaseToQuote, init_u256 + init_delta).unwrap(),
                    BigUint::from(VENUS_CROSS_GAS)
                );
                assert_eq!(
                    charged(
                        state,
                        SwapDirection::BaseToQuote,
                        U256::from(800_000_000_000_000_000u64)
                    )
                    .unwrap(),
                    BigUint::from(VENUS_CROSS_GAS)
                );
            }

            // 3. A first step whose operation changes within the window to one of the same charge,
            //    a first loan to a further one at Morpho Blue, keeps its sizes and those of the two
            //    steps above it; likewise a payback in part to one in full where the pool takes one
            //    step at most.
            let both_lenders = vec![FakeLender { flags: LENDING, ..FakeLender::of(0) }; 2];
            let mut op_flip = credit_on(5, both_lenders);
            op_flip.swap_steps = Some((
                FakeSideSteps {
                    capability: StepCapability {
                        multi_lender_pair: true,
                        two_way_cross: false,
                        max_pool_steps: 2,
                    },
                    custody_max: custody_most,
                    own_coins_max: custody_most,
                    own_lender_read_max: custody_most,
                    step1: Some(StepDesc {
                        op: StepOp::BorrowFirst,
                        kind: VenueKind::MorphoBlue,
                        venue_id: 0,
                    }),
                    step1_bound_in: grid_bound,
                    step2: Some(StepDesc {
                        op: StepOp::BorrowFirst,
                        kind: VenueKind::MorphoBlue,
                        venue_id: 1,
                    }),
                    step1_bound_from: None,
                    step1_from: Some((
                        NODE_TIMESTAMP * 1000 + 3_000,
                        StepDesc {
                            op: StepOp::BorrowOwing,
                            kind: VenueKind::MorphoBlue,
                            venue_id: 0,
                        },
                    )),
                    step1_bound_in_large: None,
                    raw_capability_override: None,
                    raw_above_bound: None,
                    raw_on_size: None,
                },
                ask_custody.clone(),
            ));
            let published = books(FakeNode::new(vec![op_flip.clone()])).await;
            let state = state_for(&published, &op_flip);
            assert_eq!(
                charged(state, SwapDirection::BaseToQuote, g_bound - g_delta).unwrap(),
                BigUint::from(MORPHO_BORROW_FIRST_GAS)
            );
            assert_eq!(
                charged(state, SwapDirection::BaseToQuote, g_bound).unwrap(),
                BigUint::from(MORPHO_BORROW_FIRST_GAS)
            );
            assert_eq!(
                charged(state, SwapDirection::BaseToQuote, g_bound + g_delta).unwrap(),
                BigUint::from(MORPHO_TWO_BORROWS_GAS)
            );

            let mut one_step_flip = credit_on(6, vec![FakeLender::of(0)]);
            let one_cap = StepCapability {
                multi_lender_pair: false,
                two_way_cross: false,
                max_pool_steps: 1,
            };
            one_step_flip.swap_steps = Some((
                FakeSideSteps {
                    capability: one_cap,
                    custody_max: custody_most,
                    own_coins_max: custody_most,
                    own_lender_read_max: custody_most,
                    step1: Some(StepDesc {
                        op: StepOp::RepayPartial,
                        kind: VenueKind::MorphoBlue,
                        venue_id: 0,
                    }),
                    step1_bound_in: 0,
                    step2: None,
                    step1_bound_from: None,
                    step1_from: Some((
                        NODE_TIMESTAMP * 1000 + 3_000,
                        StepDesc {
                            op: StepOp::RepayFullAndFree,
                            kind: VenueKind::MorphoBlue,
                            venue_id: 0,
                        },
                    )),
                    step1_bound_in_large: None,
                    raw_capability_override: None,
                    raw_above_bound: None,
                    raw_on_size: None,
                },
                FakeSideSteps { capability: one_cap, ..ask_custody },
            ));
            let published = books(FakeNode::new(vec![one_step_flip.clone()])).await;
            let state = state_for(&published, &one_step_flip);
            assert_eq!(
                charged(state, SwapDirection::BaseToQuote, g_bound).unwrap(),
                BigUint::from(MORPHO_REPAY_PARTIAL_GAS)
            );
        }

        /// Non-dropping gas transitions (`own_coins -> 1-step` and `1-step -> 2-step` with a
        /// `< 1/256` fee notch where output increases across the edge) refuse chord interpolation
        /// (`AcrossGasStep`) and give every quotable span one exact gas figure; `reaches` selects
        /// the smallest fillable 2-step probe's `step1BoundIn`.
        #[tokio::test]
        async fn non_dropping_gas_transitions_refuse_chord_and_reaches_uses_smallest_two_step_probe(
        ) {
            let custody_most = U256::from(100_000_000_000_000_000u64);
            let own_coins_max = U256::from(200_000_000_000_000_000u64);
            let step1_bound: u128 = 470_000_000_000_000_000;
            let bound = U256::from(step1_bound);
            let delta = bound >> 8usize;
            let venus_lenders = vec![
                FakeLender::of(2),
                FakeLender { tokens: (1, 0), pair: 1, ..FakeLender::of(2) },
            ];

            let mut listing = credit_on(1, venus_lenders);
            // 25 bps (< 1/256 = ~39 bps) step-2 fee notch: output strictly INCREASES from
            // `bound - delta` to `bound + delta`, yet chord interpolation across `bound` must
            // still be refused (`AcrossGasStep`).
            listing.bid = FakeSide {
                credit_route: Some((custody_most, U256::from(2_980_000_000u64))),
                step2_route: Some((bound, U256::from(2_972_550_000u64))),
                custody_most: Some(custody_most),
                ..FakeSide::weth_bid()
            };
            listing.swap_steps = Some((
                FakeSideSteps {
                    capability: StepCapability {
                        multi_lender_pair: false,
                        two_way_cross: true,
                        max_pool_steps: 2,
                    },
                    custody_max: custody_most,
                    own_coins_max,
                    own_lender_read_max: own_coins_max,
                    step1: Some(StepDesc {
                        op: StepOp::RepayFullAndFree,
                        kind: VenueKind::VenusCore,
                        venue_id: 0,
                    }),
                    step1_bound_in: step1_bound,
                    step2: Some(StepDesc {
                        op: StepOp::BorrowFirst,
                        kind: VenueKind::VenusCore,
                        venue_id: 1,
                    }),
                    step1_bound_from: None,
                    step1_from: None,
                    // Larger 2-step probes (>= 0.8 WETH) report a stale distant bound (0.63 WETH);
                    // `reaches` must pick the smallest fillable 2-step probe's bound (0.47 WETH).
                    step1_bound_in_large: Some((
                        U256::from(800_000_000_000_000_000u64),
                        630_000_000_000_000_000,
                    )),
                    raw_capability_override: None,
                    raw_above_bound: None,
                    raw_on_size: None,
                },
                FakeSideSteps {
                    capability: StepCapability {
                        multi_lender_pair: false,
                        two_way_cross: true,
                        max_pool_steps: 2,
                    },
                    custody_max: U256::MAX,
                    own_coins_max: U256::MAX,
                    own_lender_read_max: U256::MAX,
                    step1: None,
                    step1_bound_in: 0,
                    step2: None,
                    step1_bound_from: None,
                    step1_from: None,
                    step1_bound_in_large: None,
                    raw_capability_override: None,
                    raw_above_bound: None,
                    raw_on_size: None,
                },
            ));

            let published = books(FakeNode::new(vec![listing.clone()])).await;
            let state = state_for(&published, &listing);
            let pts = state
                .side(SwapDirection::BaseToQuote)
                .points();
            // Confirm `reaches` picked the smallest 2-step probe's 0.47 WETH bound (not 0.63).
            assert!(pts
                .iter()
                .any(|&(s, _)| s == bound - delta));
            assert!(pts
                .iter()
                .any(|&(s, _)| s == bound + delta));
            assert!(!pts.iter().any(|&(s, _)| s ==
                U256::from(630_000_000_000_000_000u64) +
                    (U256::from(630_000_000_000_000_000u64) >> 8usize)));
            // Confirm output strictly increased across the step edge.
            let out_below = listing
                .bid
                .quote(bound - delta)
                .unwrap();
            let out_above = listing
                .bid
                .quote(bound + delta)
                .unwrap();
            assert!(out_above > out_below);

            // Own-coins (up to 0.2 WETH) -> 1-step (from 0.25 WETH) non-dropping
            // transition refuses chord interpolation at 0.225 WETH.
            let err_own_to_s1 =
                charged(state, SwapDirection::BaseToQuote, U256::from(225_000_000_000_000_000u64))
                    .unwrap_err();
            let SimulationError::InvalidInput(msg, Some(partial)) = err_own_to_s1 else {
                panic!("expected AcrossGasStep refusal across own-coins -> 1-step, got {err_own_to_s1:?}");
            };
            assert!(msg.contains("step transition"), "{msg}");
            assert_eq!(partial.gas, BigUint::from(210_000u64));

            // 1-step -> 2-step non-dropping fee notch refuses chord interpolation.
            let err_s1_to_s2 = charged(state, SwapDirection::BaseToQuote, bound).unwrap_err();
            let SimulationError::InvalidInput(msg, Some(partial)) = err_s1_to_s2 else {
                panic!(
                    "expected AcrossGasStep refusal across 1-step -> 2-step, got {err_s1_to_s2:?}"
                );
            };
            assert!(msg.contains("step transition"), "{msg}");
            assert_eq!(partial.gas, BigUint::from(VENUS_REPAY_FULL_AND_FREE_GAS));

            // Each unsplit span carries its exact gas.
            assert_eq!(
                charged(state, SwapDirection::BaseToQuote, U256::from(150_000_000_000_000_000u64))
                    .unwrap(),
                BigUint::from(210_000u64)
            );
            assert_eq!(
                charged(state, SwapDirection::BaseToQuote, bound - delta).unwrap(),
                BigUint::from(VENUS_REPAY_FULL_AND_FREE_GAS)
            );
            assert_eq!(
                charged(state, SwapDirection::BaseToQuote, bound + delta).unwrap(),
                BigUint::from(VENUS_CROSS_GAS)
            );
            assert_eq!(
                charged(state, SwapDirection::BaseToQuote, U256::from(800_000_000_000_000_000u64))
                    .unwrap(),
                BigUint::from(VENUS_CROSS_GAS)
            );
        }

        /// Direct custody fills (`!ROUTED`) never enter `pool.swap` and must stay
        /// decoupled from `pool.swapSteps`:
        /// - If `pool.swapSteps` returns `path = 3` (`LenderSteps`), `status = 0` (`Unfillable`),
        ///   or reverts on a custody-edge rung (`0.1 WETH`), custody stays quoted at its charge and
        ///   all 1-step / 2-step routed rungs above it survive intact.
        /// - If `pool.swapSteps` returns `path = 1` or `path = 2` on direct-custody rungs, they
        ///   still charge it with no bogus custody `step_break` and a valid non-zero `AcrossStep`
        ///   custody partial fill.
        #[tokio::test]
        async fn direct_custody_is_decoupled_from_pool_swap_steps() {
            use crate::pamm::protocols::efficient_prop::steps::{
                encode_plan, PoolPath, StepStatus, SwapStepPlan,
            };
            let custody_most = U256::from(100_000_000_000_000_000u64);
            let step1_bound: u128 = 500_000_000_000_000_000;
            let bound = U256::from(step1_bound);
            let delta = bound >> 8usize;
            let venus_lenders = vec![
                FakeLender::of(2),
                FakeLender { tokens: (1, 0), pair: 1, ..FakeLender::of(2) },
            ];
            let cap =
                StepCapability { multi_lender_pair: false, two_way_cross: true, max_pool_steps: 2 };
            let ask_custody = FakeSideSteps {
                capability: cap,
                custody_max: U256::MAX,
                own_coins_max: U256::MAX,
                own_lender_read_max: U256::MAX,
                step1: None,
                step1_bound_in: 0,
                step2: None,
                step1_bound_from: None,
                step1_from: None,
                step1_bound_in_large: None,
                raw_capability_override: None,
                raw_above_bound: None,
                raw_on_size: None,
            };

            let unfillable_word = encode_plan(SwapStepPlan {
                capability: cap,
                status: StepStatus::Unfillable,
                pool_path: PoolPath::OwnCoinsCheapFill,
                step1: None,
                step2: None,
                step1_bound_in: 0,
            });
            let base_bid = FakeSideSteps {
                capability: cap,
                custody_max: U256::from(50_000_000_000_000_000u64),
                own_coins_max: U256::from(50_000_000_000_000_000u64),
                own_lender_read_max: U256::from(50_000_000_000_000_000u64),
                step1: Some(StepDesc {
                    op: StepOp::RepayFullAndFree,
                    kind: VenueKind::VenusCore,
                    venue_id: 0,
                }),
                step1_bound_in: step1_bound,
                step2: Some(StepDesc {
                    op: StepOp::BorrowFirst,
                    kind: VenueKind::VenusCore,
                    venue_id: 1,
                }),
                step1_bound_from: None,
                step1_from: None,
                step1_bound_in_large: None,
                raw_capability_override: None,
                raw_above_bound: None,
                raw_on_size: None,
            };

            // Case 1: `pool.swapSteps` returns `path = 3` (`LenderSteps`) at custody edge 0.1 WETH.
            let case_path3 = base_bid.clone();
            // Case 2: `pool.swapSteps` returns `status = 0` (`Unfillable`) at custody edge 0.1
            // WETH.
            let case_status0 = FakeSideSteps {
                custody_max: custody_most,
                own_coins_max: custody_most,
                own_lender_read_max: custody_most,
                raw_on_size: Some((custody_most, Some(unfillable_word))),
                ..base_bid.clone()
            };
            // Case 3: `pool.swapSteps` reverts at custody edge 0.1 WETH.
            let case_revert = FakeSideSteps {
                custody_max: custody_most,
                own_coins_max: custody_most,
                own_lender_read_max: custody_most,
                raw_on_size: Some((custody_most, None)),
                ..base_bid.clone()
            };
            // Case 4: `pool.swapSteps` returns `path = 1` on (0.05, 0.075] and `path = 2` on
            // (0.075, 0.10] inside direct custody.
            let case_path1_path2 = FakeSideSteps {
                custody_max: U256::from(50_000_000_000_000_000u64),
                own_coins_max: U256::from(75_000_000_000_000_000u64),
                own_lender_read_max: custody_most,
                ..base_bid
            };

            for (listing_id, bid_steps) in
                [(1u32, case_path3), (2, case_status0), (3, case_revert), (4, case_path1_path2)]
            {
                let mut listing = credit_on(listing_id, venus_lenders.clone());
                listing.swap_steps = Some((bid_steps, ask_custody.clone()));
                let published = books(FakeNode::new(vec![listing.clone()])).await;
                let state = state_for(&published, &listing);

                // Every direct-custody size keeps its charge with no bogus custody step_break.
                for custody_amt in [
                    25_000_000_000_000_000u64,
                    62_500_000_000_000_000,
                    87_500_000_000_000_000,
                    100_000_000_000_000_000,
                ] {
                    assert_eq!(
                        charged(state, SwapDirection::BaseToQuote, U256::from(custody_amt))
                            .unwrap(),
                        BigUint::from(DIRECT_GAS),
                        "case {listing_id}: custody amount {custody_amt} must charge {DIRECT_GAS}"
                    );
                }

                // AcrossStep strictly between custody (0.1 WETH) and first routed probe
                // (0.1015625 WETH) hands back a non-zero custody partial fill at the custody's gas.
                let err = charged(
                    state,
                    SwapDirection::BaseToQuote,
                    U256::from(100_500_000_000_000_000u64),
                )
                .unwrap_err();
                let SimulationError::InvalidInput(_, Some(partial)) = err else {
                    panic!("case {listing_id}: expected AcrossStep partial fill, got {err:?}");
                };
                assert!(partial.amount > BigUint::ZERO, "case {listing_id}: partial amount zero");
                assert_eq!(partial.gas, BigUint::from(DIRECT_GAS));

                // All 1-step and 2-step routed liquidity above survives intact.
                assert_eq!(
                    charged(state, SwapDirection::BaseToQuote, bound - delta).unwrap(),
                    BigUint::from(VENUS_REPAY_FULL_AND_FREE_GAS)
                );
                assert_eq!(
                    charged(state, SwapDirection::BaseToQuote, bound + delta).unwrap(),
                    BigUint::from(VENUS_CROSS_GAS)
                );
                assert_eq!(
                    charged(
                        state,
                        SwapDirection::BaseToQuote,
                        U256::from(800_000_000_000_000_000u64)
                    )
                    .unwrap(),
                    BigUint::from(VENUS_CROSS_GAS)
                );
            }
        }

        /// A side whose lenders are not known is served what its pool's own tokens pay, and the
        /// other side its loans. Lista's lenders are known, and charged their own figure.
        #[tokio::test]
        async fn two_step_headers_keep_custody_without_known_lenders() {
            let mut base = two_sided_credit();
            let bid = steps_on(&mut base, false);
            bid.capability =
                StepCapability { multi_lender_pair: false, two_way_cross: true, max_pool_steps: 2 };

            let mut empty = base.clone();
            empty.lenders.clear();
            check_two_sides(empty, false, None, None, 550_000).await;

            let mut unknown_count = base.clone();
            unknown_count.pool_answers = vec![(PoolView::LenderCount, None)];
            check_two_sides(unknown_count, false, None, None, 5_650_000).await;

            for ask in [false, true] {
                let mut unreadable = base.clone();
                unreadable.pool_answers = vec![(PoolView::Lender(u8::from(ask)), None)];
                check_two_sides(unreadable, ask, None, Some(455_000), 5_650_000 + 1_370_000).await;

                let mut mixed = base.clone();
                mixed.lenders[usize::from(ask)].kind = 3;
                let step = steps_on(&mut mixed, ask)
                    .step1
                    .as_mut()
                    .unwrap();
                step.kind = VenueKind::ListaMoolah;
                check_two_sides(mixed, ask, Some(780_000), Some(455_000), 4_500_000).await;
            }

            let mut too_many = base.clone();
            too_many
                .lenders
                .extend((2u8..65).map(|pair| FakeLender { pair, ..FakeLender::of(0) }));
            check_two_sides(too_many, false, None, None, 5_650_000).await;

            let mut lista = base;
            lista.lenders = opposing_lenders(3);
            for ask in [false, true] {
                let side = steps_on(&mut lista, ask);
                side.step1.as_mut().unwrap().kind = VenueKind::ListaMoolah;
            }
            check_two_sides(lista, false, Some(780_000), Some(780_000), 4_500_000).await;
        }

        /// Each crossing is billed for the ordered pair of operations on that side.
        #[tokio::test]
        async fn measured_morpho_two_step_crossing_both_ways_uses_production_gas_table() {
            let custody_most = U256::from(100_000_000_000_000_000u64);
            let bid_bound_u128: u128 = 470_000_000_000_000_000;
            let bid_bound = U256::from(bid_bound_u128);
            let bid_delta = bid_bound >> 8usize;

            let ask_custody = U256::from(300_000_000u64);
            let ask_bound_u128: u128 = 1_400_000_000;
            let ask_bound = U256::from(ask_bound_u128);
            let ask_delta = ask_bound >> 8usize;

            let morpho_lenders = vec![
                FakeLender::of(0),
                FakeLender { tokens: (1, 0), pair: 1, ..FakeLender::of(0) },
            ];
            let cap =
                StepCapability { multi_lender_pair: false, two_way_cross: true, max_pool_steps: 2 };
            let mut listing = credit_on(1, morpho_lenders);
            listing.ask = FakeSide {
                credit_route: Some((ask_custody, U256::from(900_000_000_000_000_000u64))),
                custody_most: Some(ask_custody),
                ..FakeSide::weth_ask()
            };
            listing.swap_steps = Some((
                FakeSideSteps {
                    capability: cap,
                    custody_max: custody_most,
                    own_coins_max: custody_most,
                    own_lender_read_max: custody_most,
                    step1: Some(StepDesc {
                        op: StepOp::RepayFullAndFree,
                        kind: VenueKind::MorphoBlue,
                        venue_id: 0,
                    }),
                    step1_bound_in: bid_bound_u128,
                    step2: Some(StepDesc {
                        op: StepOp::BorrowFirst,
                        kind: VenueKind::MorphoBlue,
                        venue_id: 1,
                    }),
                    step1_bound_from: None,
                    step1_from: None,
                    step1_bound_in_large: None,
                    raw_capability_override: None,
                    raw_above_bound: None,
                    raw_on_size: None,
                },
                FakeSideSteps {
                    capability: cap,
                    custody_max: ask_custody,
                    own_coins_max: ask_custody,
                    own_lender_read_max: ask_custody,
                    step1: Some(StepDesc {
                        op: StepOp::FreeZeroDebtPledge,
                        kind: VenueKind::MorphoBlue,
                        venue_id: 1,
                    }),
                    step1_bound_in: ask_bound_u128,
                    step2: Some(StepDesc {
                        op: StepOp::BorrowOwing,
                        kind: VenueKind::MorphoBlue,
                        venue_id: 0,
                    }),
                    step1_bound_from: None,
                    step1_from: None,
                    step1_bound_in_large: None,
                    raw_capability_override: None,
                    raw_above_bound: None,
                    raw_on_size: None,
                },
            ));

            let published = books(FakeNode::new(vec![listing.clone()])).await;
            let book = &published[&id(1).to_string()];
            assert_eq!(gas_limit_attr(book), 2_500_000);
            let state = state_for(&published, &listing);

            // Base to quote repays in full, then borrows for the first time.
            assert_eq!(
                charged(state, SwapDirection::BaseToQuote, bid_bound - bid_delta).unwrap(),
                BigUint::from(MORPHO_REPAY_FULL_AND_FREE_GAS)
            );
            assert_eq!(
                charged(state, SwapDirection::BaseToQuote, bid_bound + bid_delta).unwrap(),
                BigUint::from(MORPHO_CROSS_GAS)
            );
            // Quote to base frees a pledge, then borrows with outstanding debt.
            assert_eq!(
                charged(state, SwapDirection::QuoteToBase, ask_bound - ask_delta).unwrap(),
                BigUint::from(MORPHO_FREE_ZERO_DEBT_PLEDGE_GAS)
            );
            assert_eq!(
                charged(state, SwapDirection::QuoteToBase, ask_bound + ask_delta).unwrap(),
                BigUint::from(MORPHO_TWO_BORROWS_GAS)
            );

            for (first, second, gas) in [
                (StepOp::FreeZeroDebtPledge, StepOp::BorrowFirst, 815_000u64),
                (StepOp::RepayFullAndFree, StepOp::BorrowOwing, 570_000),
            ] {
                let side = steps_on(&mut listing, false);
                side.step1.as_mut().unwrap().op = first;
                side.step2.as_mut().unwrap().op = second;
                let published = books(FakeNode::new(vec![listing.clone()])).await;
                assert_eq!(gas_limit_attr(&published[&id(1).to_string()]), 2_500_000);
                let state = state_for(&published, &listing);
                assert_eq!(
                    charged(state, SwapDirection::BaseToQuote, bid_bound + bid_delta).unwrap(),
                    BigUint::from(gas)
                );
            }
        }

        /// Two Morpho lenders on one credit pair charge the ordered operation row.
        #[tokio::test]
        async fn measured_morpho_two_lender_same_pair_charges_and_fallbacks() {
            let custody_most = U256::from(100_000_000_000_000_000u64);
            let step1_bound: u128 = 470_000_000_000_000_000;
            let bound = U256::from(step1_bound);
            let delta = bound >> 8usize;

            let lenders = vec![
                FakeLender { flags: LENDING, ..FakeLender::of(0) },
                FakeLender { flags: LENDING, ..FakeLender::of(0) },
            ];
            let cap =
                StepCapability { multi_lender_pair: true, two_way_cross: false, max_pool_steps: 2 };
            let ask_cap =
                StepCapability { multi_lender_pair: true, two_way_cross: false, max_pool_steps: 1 };
            let make_listing = |listing_id: u32, op1: StepOp, op2: StepOp| {
                let mut listing = credit_on(listing_id, lenders.clone());
                listing.swap_steps = Some((
                    FakeSideSteps {
                        capability: cap,
                        custody_max: custody_most,
                        own_coins_max: custody_most,
                        own_lender_read_max: custody_most,
                        step1: Some(StepDesc { op: op1, kind: VenueKind::MorphoBlue, venue_id: 0 }),
                        step1_bound_in: step1_bound,
                        step2: Some(StepDesc { op: op2, kind: VenueKind::MorphoBlue, venue_id: 1 }),
                        step1_bound_from: None,
                        step1_from: None,
                        step1_bound_in_large: None,
                        raw_capability_override: None,
                        raw_above_bound: None,
                        raw_on_size: None,
                    },
                    FakeSideSteps {
                        capability: ask_cap,
                        custody_max: U256::MAX,
                        own_coins_max: U256::MAX,
                        own_lender_read_max: U256::MAX,
                        step1: None,
                        step1_bound_in: 0,
                        step2: None,
                        step1_bound_from: None,
                        step1_from: None,
                        step1_bound_in_large: None,
                        raw_capability_override: None,
                        raw_above_bound: None,
                        raw_on_size: None,
                    },
                ));
                listing
            };

            // 1. Borrow both (`BorrowFirst -> BorrowFirst`): the dearer and 115,000.
            let borrow_both = make_listing(1, StepOp::BorrowFirst, StepOp::BorrowFirst);
            let published = books(FakeNode::new(vec![borrow_both.clone()])).await;
            assert_eq!(gas_limit_attr(&published[&id(1).to_string()]), 3_265_000);
            let state = state_for(&published, &borrow_both);
            assert_eq!(
                charged(state, SwapDirection::BaseToQuote, bound - delta).unwrap(),
                BigUint::from(MORPHO_BORROW_FIRST_GAS)
            );
            assert_eq!(
                charged(state, SwapDirection::BaseToQuote, bound + delta).unwrap(),
                BigUint::from(MORPHO_TWO_BORROWS_GAS)
            );

            // 2. Repay both whole (`RepayFullAndFree -> RepayFullAndFree`).
            let repay_both = make_listing(2, StepOp::RepayFullAndFree, StepOp::RepayFullAndFree);
            let published = books(FakeNode::new(vec![repay_both.clone()])).await;
            assert_eq!(gas_limit_attr(&published[&id(2).to_string()]), 3_265_000);
            let state = state_for(&published, &repay_both);
            assert_eq!(
                charged(state, SwapDirection::BaseToQuote, bound + delta).unwrap(),
                BigUint::from(MORPHO_TWO_REPAYS_GAS)
            );

            for (op1, op2, expected) in [
                (StepOp::RepayFullAndFree, StepOp::RepayPartial, 535_000u64),
                (StepOp::RepayFullAndFree, StepOp::FreeZeroDebtPledge, 535_000),
                (StepOp::FreeZeroDebtPledge, StepOp::FreeZeroDebtPledge, 505_000),
                (StepOp::BorrowOwing, StepOp::BorrowOwing, 570_000),
                (StepOp::BorrowFirst, StepOp::BorrowOwing, 570_000),
                (StepOp::BorrowOwing, StepOp::BorrowFirst, 570_000),
                (StepOp::FreeZeroDebtPledge, StepOp::RepayPartial, 535_000),
                (StepOp::FreeZeroDebtPledge, StepOp::RepayFullAndFree, 535_000),
                (StepOp::RepayPartial, StepOp::RepayFullAndFree, 535_000),
            ] {
                let listing = make_listing(3, op1, op2);
                let published = books(FakeNode::new(vec![listing.clone()])).await;
                assert_eq!(gas_limit_attr(&published[&id(3).to_string()]), 3_265_000);
                let state = state_for(&published, &listing);
                assert_eq!(
                    charged(state, SwapDirection::BaseToQuote, bound + delta).unwrap(),
                    BigUint::from(expected),
                    "{op1:?} then {op2:?}"
                );
            }
        }

        #[tokio::test]
        async fn only_live_unfenced_lenders_without_bad_debt_can_borrow_or_repay() {
            for ask in [false, true] {
                for flags in [LENDING | 0b10, LENDING | 0b100_0000, 0b100] {
                    for (kind, read) in [(0, 165_000), (2, 1_370_000)] {
                        let limit = 2_500_000 + read * u64::from(flags & 1);
                        let mut listing = two_sided_credit();
                        let venue = &mut listing.lenders[usize::from(ask)];
                        venue.flags = flags;
                        venue.kind = kind;
                        let side = steps_on(&mut listing, ask);
                        side.capability.two_way_cross = true;
                        side.capability.max_pool_steps = 2;
                        side.step1.as_mut().unwrap().kind = VenueKind::from_u8(kind).unwrap();
                        check_two_sides(listing.clone(), ask, None, Some(455_000), limit).await;

                        let side = steps_on(&mut listing, ask);
                        side.step1.as_mut().unwrap().op = StepOp::RepayFullAndFree;
                        check_two_sides(listing, ask, None, Some(455_000), limit).await;
                    }
                }
            }

            let mut listing = two_sided_credit();
            listing.lenders = opposing_lenders(2);
            for ask in [false, true] {
                listing.lenders[usize::from(ask)].flags = LENDING | 0b10;
                let side = steps_on(&mut listing, ask);
                side.capability.two_way_cross = true;
                side.capability.max_pool_steps = 2;
                side.step1.as_mut().unwrap().kind = VenueKind::VenusCore;
            }
            check_two_sides(listing, false, None, None, 550_000 + 2 * 1_370_000).await;
        }

        #[tokio::test]
        async fn a_fenced_second_step_preserves_the_first_and_the_other_side() {
            for ask in [false, true] {
                let mut listing = two_sided_credit();
                let other = listing.lenders[usize::from(!ask)];
                listing
                    .lenders
                    .push(FakeLender { flags: LENDING | 0b10, ..other });
                let side = steps_on(&mut listing, ask);
                side.capability.two_way_cross = true;
                side.capability.max_pool_steps = 2;
                side.step1.as_mut().unwrap().op = StepOp::RepayFullAndFree;
                side.step1_bound_in = if ask { 1_400_000_000 } else { 470_000_000_000_000_000 };
                side.step2 = Some(StepDesc {
                    op: StepOp::BorrowFirst,
                    kind: VenueKind::MorphoBlue,
                    venue_id: 2,
                });
                let published = books(FakeNode::new(vec![listing.clone()])).await;
                assert_eq!(gas_limit_attr(&published[&id(1).to_string()]), 3_265_000);
                let state = state_for(&published, &listing);
                let bid = SwapDirection::BaseToQuote;
                let offer = SwapDirection::QuoteToBase;
                let (dir, small, large, reverse, reverse_in) = if ask {
                    (offer, 900_000_000u64, 2_400_000_000u64, bid, 800_000_000_000_000_000u64)
                } else {
                    (bid, 300_000_000_000_000_000, 800_000_000_000_000_000, offer, 2_400_000_000)
                };
                assert_eq!(
                    charged(state, dir, U256::from(small)).unwrap(),
                    BigUint::from(MORPHO_REPAY_FULL_AND_FREE_GAS)
                );
                assert!(charged(state, dir, U256::from(large)).is_err());
                assert_eq!(
                    charged(state, reverse, U256::from(reverse_in)).unwrap(),
                    BigUint::from(MORPHO_BORROW_FIRST_GAS)
                );
            }
        }

        #[tokio::test]
        async fn a_step_must_match_its_own_venue_and_kind() {
            for ask in [false, true] {
                for (id, kind) in
                    [(7, VenueKind::MorphoBlue), (u8::from(ask), VenueKind::VenusCore)]
                {
                    let mut listing = two_sided_credit();
                    let side = steps_on(&mut listing, ask);
                    side.step1 = Some(StepDesc { op: StepOp::BorrowFirst, kind, venue_id: id });
                    check_two_sides(listing, ask, None, Some(455_000), 1_650_000).await;
                }
            }
        }
    }
}
