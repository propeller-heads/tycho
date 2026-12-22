//! The listing doors' book feed: polls one front's doors over JSON-RPC and publishes every poll as
//! a complete [`BookSnapshot`].

use std::{
    collections::{BTreeMap, BTreeSet, HashSet},
    future::Future,
    net::IpAddr,
    num::NonZeroU64,
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        Arc,
    },
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use alloy::primitives::{address, Address, B256, U256};
use reqwest::Url;
use tracing::{debug, info, warn};
use tycho_common::{models::Chain, simulation::protocol_sim::ProtocolSim as _, Bytes};

use crate::{
    book::{
        component::{pair_book, pair_component_id},
        quote_tokens::usd_stablecoins_for_chain,
        sim, BookFeedConfig, BookSnapshot, Books, ReceivedAt,
    },
    pamm::protocols::efficient_prop::{
        desks::{ApprovedDesks, DEFAULT_MAX_AGE},
        ladder::Ladder,
        overrides::{Cadence, NextBlockReader},
        reader::{
            lagging, DoorRead, DoorsRead, DoorsReader, Hold, Samples, MAX_TOKEN_DECIMALS,
            POOL_VERSIONS,
        },
        state::{
            class_gas_in, fallback_measured_on, ClassGasEntry, CreditGas, CreditGasEntry, Deadline,
            DirectionGas, EfficientPropState, GasChain, PairPlace, CLASS_GAS_TABLE,
            CREDIT_GAS_TABLE,
        },
        telemetry::{self, PollOutcome},
        walk::SideWalk,
        EfficientPropDeployment, ASK_VALID_UNTIL_MS_ATTRIBUTE, BID_VALID_UNTIL_MS_ATTRIBUTE,
        BNB_IMPLEMENTATIONS, BUILDER_DESK_CODEHASH, ETHEREUM_IMPLEMENTATIONS,
        EXPECTED_GAS_ATTRIBUTE, FALLBACK_PROTOCOL_SYSTEM, GAS_LIMIT_ADDITION_ATTRIBUTE,
        PAMM_ADDRESS_ATTRIBUTE, PROTOCOL_SYSTEM, PROTOCOL_TYPE, QUOTE_LAYOUT_BUILDER,
        TIP_CAP_WEI_ATTRIBUTE, VALID_FROM_BLOCK_ATTRIBUTE,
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

/// The highest listing id the front can hand out: ids are `uint24`, and the last is never issued.
const MAX_LISTING: u32 = (1 << 24) - 2;

/// The most a class's, a lender's or a safety hook's gas figure may be: the gas this crate
/// simulates a call under where the call names no limit of its own.
const MAX_NAMED_GAS: u64 = 8_000_000;

/// The sizes each side is sampled at by default: the most it fills and eleven halvings of it,
/// down to 1/2048 of it.
const DEFAULT_RUNGS: u32 = 12;

/// USD1 on BNB Chain, the quote token of the first pool listed there, outside the chain's curated
/// stablecoins: [`EfficientPropFeedBuilder::bnb`] values books in it as well.
const BNB_USD1: Address = address!("8d0D000Ee44948FC98c9B98A4FA4921476f08B0d");

/// How long a route priced from a book may take to land after the book stops being served, by
/// default on Base: ten of its 200 ms blocks.
const DEFAULT_LANDING_ALLOWANCE: Duration = Duration::from_secs(2);

/// The same on Ethereum: how long before the next block's time a route priced from its book must
/// be sent to reach a builder of that block.
const ETHEREUM_LANDING_ALLOWANCE: Duration = Duration::from_secs(1);

/// The same on BNB Chain, whose blocks come every 450 ms: the BAP-710 block door's builder takes
/// updates up to about 100 ms before its block's end. Unmeasured for a taker's route.
const BNB_LANDING_ALLOWANCE: Duration = Duration::from_millis(100);

/// The least time, ms, a side whose print lapses within the book's life is served for: one that
/// would quote for less from the poll's end, a route priced from it then landing while the print
/// lives, is left out.
pub(super) const MIN_SIDE_SERVED_MS: u64 = 200;

/// The same on BNB Chain, where a block lasts 450 ms and a side lives through one or two of them:
/// 200 ms would leave out most sides a poll finds.
pub(super) const BNB_MIN_SIDE_SERVED_MS: u64 = 50;

/// The most sizes a side may be sampled at.
const MAX_RUNGS: u32 = 64;

/// The listing doors' book feed. Built through [`EfficientPropFeedBuilder`]. Neither its `Debug`
/// output, its errors nor its logs, at any level, carry the RPC URL, which commonly carries a key
/// in its query or its userinfo.
#[derive(Debug, Clone)]
pub struct EfficientPropFeed {
    feed_config: HttpFeedConfig,
    source: EfficientPropBookSource,
}

/// Builds an [`EfficientPropFeed`] from the shared [`BookFeedConfig`], a JSON-RPC URL of its
/// chain and the front and factory to serve. Every poll sends three JSON-RPC batches, and a fourth
/// where a print lapses within the book's life (see the reader), all reads of a full node.
pub struct EfficientPropFeedBuilder {
    book_config: BookFeedConfig,
    rpc_url: String,
    deployment: EfficientPropDeployment,
    rungs: u32,
    min_tip_cap_wei: U256,
    price_sources: BTreeSet<u32>,
    credit_listings: Vec<(u32, CreditGas)>,
    class_gas: Vec<(u32, PairPlace, DirectionGas)>,
    class_credit_gas: Vec<(u32, u8, CreditGas)>,
    safety_hooks: Vec<(Bytes, NonZeroU64)>,
    versions_read_as_5: Vec<u32>,
    approved_desks: Vec<Bytes>,
    approved_desks_url: Option<String>,
    approved_desks_max_age: Duration,
    door_code_hash: Option<Bytes>,
    implementation_code_hashes: Vec<Bytes>,
    /// The chain whose deployment a preset names, which the feed refuses to build for any other.
    preset_chain: Option<Chain>,
    landing_allowance: Option<Duration>,
    state_urls: Vec<String>,
    usd_quote_tokens: HashSet<Bytes>,
    feed_config: HttpFeedConfig,
    fallback_router: Option<bool>,
}

impl EfficientPropFeedBuilder {
    /// A feed of the front on Ethereum ([`EfficientPropDeployment::ethereum`]): `book_config` is
    /// Ethereum's and `rpc_url` an Ethereum node. What is left to set is where the next block's
    /// state comes from ([`Self::state_urls`], one URL at least), the direct path
    /// ([`Self::without_fallback_router`]), whose listings to serve
    /// ([`Self::with_approved_desks`]), the gas of those this crate has no figure of
    /// ([`Self::credit_listing`], [`Self::class_gas`], [`Self::class_credit_gas`]) and which price
    /// sources to approve ([`Self::approved_price_sources`], none by default). Without the first
    /// two the feed does not build: the fallback router, Ethereum's default, is refused as
    /// unmeasured on the front's implementation ([`Self::with_fallback_router`]). Without the
    /// desks it serves nothing.
    ///
    /// ```
    /// # use tycho_simulation::{
    /// #     book::BookFeedConfig,
    /// #     pamm::protocols::efficient_prop::{EfficientPropFeed, EfficientPropFeedBuilder},
    /// #     snapshot_feed::errors::FeedError,
    /// # };
    /// # fn feed(
    /// #     book_config: BookFeedConfig,
    /// #     rpc_url: String,
    /// #     state_url: String,
    /// # ) -> Result<EfficientPropFeed, FeedError> {
    /// EfficientPropFeedBuilder::ethereum(book_config, rpc_url)
    ///     .state_urls([state_url])
    ///     .without_fallback_router()
    ///     .build()
    /// # }
    /// ```
    ///
    /// The preset is Ethereum's alone: it fails to build for any other chain, and pins the runtime
    /// code hash of each implementation it names ([`Self::with_implementation_code_hashes`]).
    pub fn ethereum(book_config: BookFeedConfig, rpc_url: String) -> Self {
        Self::new(book_config, rpc_url, EfficientPropDeployment::ethereum())
            .with_implementation_code_hashes(code_hashes(ETHEREUM_IMPLEMENTATIONS))
            .preset_for(Chain::Ethereum)
    }

    /// The same on BNB Chain ([`EfficientPropDeployment::bnb`]), where every listing is sent
    /// direct, valuing books in USD1 beside the chain's curated stablecoins. It names two
    /// implementations of the front, the second the one that replaces the first, and pins the code
    /// hash of both, so the feed runs on when the front changes from one to the other.
    pub fn bnb(book_config: BookFeedConfig, rpc_url: String) -> Self {
        let mut builder = Self::new(book_config, rpc_url, EfficientPropDeployment::bnb())
            .with_implementation_code_hashes(code_hashes(BNB_IMPLEMENTATIONS))
            .preset_for(Chain::Bsc);
        builder
            .usd_quote_tokens
            .insert(Bytes::from(BNB_USD1.0.to_vec()));
        builder
    }

    /// A feed of the front `deployment` names, on `book_config`'s chain. Base, Arbitrum and
    /// Robinhood have no preset and start here, from their chain's whole deployment, with no
    /// quote layout; they take no state URL, and a listing is served there only where its gas is
    /// named ([`Self::credit_listing`], [`Self::class_gas`], [`Self::class_credit_gas`]).
    ///
    /// ```
    /// # use tycho_simulation::{
    /// #     book::BookFeedConfig,
    /// #     pamm::protocols::efficient_prop::{EfficientPropDeployment, EfficientPropFeedBuilder},
    /// #     tycho_common::Bytes,
    /// # };
    /// # fn builder(
    /// #     book_config: BookFeedConfig,
    /// #     rpc_url: String,
    /// #     (front, factory, implementation): (Bytes, Bytes, Bytes),
    /// #     cell_codehash: Bytes,
    /// # ) -> EfficientPropFeedBuilder {
    /// let deployment = EfficientPropDeployment {
    ///     quote_layout: None,
    ///     front,
    ///     factory,
    ///     cell_codehash: Some(cell_codehash),
    ///     implementations: vec![implementation],
    /// };
    /// EfficientPropFeedBuilder::new(book_config, rpc_url, deployment)
    /// # }
    /// ```
    pub fn new(
        book_config: BookFeedConfig,
        rpc_url: String,
        deployment: EfficientPropDeployment,
    ) -> Self {
        let usd_quote_tokens = usd_stablecoins_for_chain(book_config.chain).unwrap_or_default();
        Self {
            book_config,
            rpc_url,
            deployment,
            rungs: DEFAULT_RUNGS,
            min_tip_cap_wei: U256::ZERO,
            price_sources: BTreeSet::new(),
            credit_listings: Vec::new(),
            class_gas: Vec::new(),
            class_credit_gas: Vec::new(),
            safety_hooks: Vec::new(),
            versions_read_as_5: Vec::new(),
            approved_desks: Vec::new(),
            approved_desks_url: None,
            approved_desks_max_age: DEFAULT_MAX_AGE,
            door_code_hash: None,
            implementation_code_hashes: Vec::new(),
            preset_chain: None,
            landing_allowance: None,
            state_urls: Vec::new(),
            usd_quote_tokens,
            feed_config: Self::default_feed_config(),
            fallback_router: None,
        }
    }

    /// How many sizes each side is sampled at from the top: the most the listing fills and
    /// `rungs - 1` halvings of it. Below those, each side is also sampled at quarterings of the
    /// smallest down to the listing's least fill, and at that, so a small swap is quoted however
    /// deep the listing. More sizes price between them more closely and cost a larger read.
    pub fn rungs(mut self, rungs: u32) -> Self {
        self.rungs = rungs;
        self
    }

    /// The lowest taker tip cap, wei per gas above the base fee, of a listing served (0 by
    /// default, every listing). A listing refuses a swap sent with a priority fee above its cap,
    /// which no book can enforce, so a caller who sends at a known priority fee sets it here to
    /// leave out the listings that would refuse its swaps. A listing with no cap is always served.
    ///
    /// On BNB Chain the floor is at least the node's gas price, read at every poll: the chain's
    /// base fee is zero, so a swap's whole gas price is its tip, and a listing capping it under
    /// the price a swap is sent at refuses every swap.
    pub fn min_tip_cap_wei(mut self, min_tip_cap_wei: U256) -> Self {
        self.min_tip_cap_wei = min_tip_cap_wei;
        self
    }

    /// The front's price sources, by the ids its `registerSource` gave them, that a listing reading
    /// a price print may be bound to and be served: none by default, so only the listings that read
    /// no print (fence kind WORD or NONE) are served until the caller names the protocol's own.
    ///
    /// A PRINT or SESSION listing fills at its source's answer. A source is any contract
    /// registered on the front, which anyone may register, and the listing's operator binds it.
    /// The source's code runs inside the quote and again inside the fill, and it can tell the two
    /// apart: by what the call reads of its transaction and block, and by state the fill has
    /// already changed when the source runs. On this route the front holds its lock through the
    /// fill, and the input is already at the door. A source that tells them apart can fill a real
    /// transaction for less than the book quoted, down to the route's minimum output. So approve a
    /// source only where its code cannot change and its answer comes from its own stored prices
    /// and the clock alone; a guarded source needs approval as any other. Such a listing is served
    /// only where every source it is bound to, its primary and its backup (record word 10 of the
    /// front's storage, read with its settings at each poll's block, so a rebinding is seen on the
    /// next poll), is one of these.
    ///
    /// The same holds of a listing's two tokens. Their code runs inside the fill and can tell it
    /// from a quote in the same ways, and the feed does not screen them: it serves the listings
    /// between the tokens the book configuration names, whatever their code. Name only tokens
    /// whose code cannot change and moves exactly the amounts asked.
    pub fn approved_price_sources(mut self, sources: impl IntoIterator<Item = u32>) -> Self {
        self.price_sources = sources.into_iter().collect();
        self
    }

    /// Serves listing `listing` while its credit mode is set (1 to 3), or while its pair is an
    /// asset-module pair (a stock token, whose module's rules run inside every fill and cost what
    /// its token's reads cost: such a listing in no credit mode is charged `gas`'s custody pair),
    /// charging its fills `gas`. An asset-module listing not named here is not served. Any other
    /// listing named here is charged `gas`'s custody pair rather than its class's figure
    /// ([`Self::class_gas`]).
    ///
    /// A listing with a credit mode fills past its pool's custody through the pool's credit route,
    /// whose output may step down from custody's and whose gas is several times a custody fill's.
    /// One not named here is charged by its pool's lenders ([`Self::class_credit_gas`]) where
    /// their figures hold, and else not served.
    ///
    /// Measure `gas` on that listing's pool with real transactions through the chain's
    /// `PropAMMExecutor` (see [`CreditGas`]), and name the listing again where its pool changes.
    ///
    /// Each size of such a listing is then sampled as any other, and also asked of the front's
    /// own plan (`quoteFrom` with `PLAN_ONLY`), which tells a size its pool's custody fills from
    /// one the route fills; each fill is charged its path's figure. The state quotes nothing
    /// between the largest custody size and the smallest routed size. What the route refuses (a
    /// debt cap, a rate ceiling, a darkened print, a pause) the door refuses in the sample, and
    /// the size is not quoted; what changes between the read and the fill (another taker's borrow
    /// lifting the market's rate past its ceiling, a feed update) reverts the route, held only by
    /// the route's minimum output. On Base, whose words stand in storage, every size is asked
    /// both at each moment of the book's life sampled (the read's block, the life's end, a
    /// premium's edges, a guarded lane's hold, a lapsing print's blocks): a size whose path
    /// differs between two of them is not quoted, and its side's run ends there.
    ///
    /// Where the route was never measured, leave [`CreditGas::route`] `None`, never a guess: the
    /// listing is then served only the sizes its pool's balance pays, and its route is not asked
    /// how far it reaches.
    ///
    /// The four charges are the least seen, so they size no gas limit. Name the dearest fill
    /// measured on the listing before refunds as well ([`CreditGas::most_before_refunds`]) and
    /// its book carries what a swap's call adds to a gas limit; a listing with a credit mode
    /// carries none otherwise, on a pool of its own or on one it shares, where it is served its
    /// custody sizes alone. On a listing in no credit mode that figure sizes the limit where it
    /// is over the custody fill and its refund.
    pub fn credit_listing(mut self, listing: u32, gas: CreditGas) -> Self {
        self.credit_listings
            .push((listing, gas));
        self
    }

    /// The gas of the listings [`Self::credit_listing`] does not name, by class: for a pool code
    /// version and where the pair sits in its pool, what a custody fill costs its transaction
    /// selling base and buying it, on this feed's chain and front. Replaces any given before; empty
    /// by default. Such a listing is not served where its class has no figure, nor on an
    /// asset-module pair, whose fills no class figure holds. One with a credit mode is charged by
    /// its pool's lenders instead ([`Self::class_credit_gas`]). A class this crate has its own
    /// figure of (`CLASS_GAS_TABLE`) is charged that one.
    ///
    /// Measure each as [`Self::credit_listing`]'s custody pair, the least seen over the class. The
    /// feed does not build with a figure over 8,000,000, a class named twice, or a pool code
    /// version it does not read.
    pub fn class_gas(
        mut self,
        figures: impl IntoIterator<Item = (u32, PairPlace, DirectionGas)>,
    ) -> Self {
        self.class_gas = figures.into_iter().collect();
        self
    }

    /// The gas of the listings with a credit mode [`Self::credit_listing`] does not name, by their
    /// pool's code version and the kind of its lender (`venueInfo(uint8)`'s `kind`), on this feed's
    /// chain and front. Replaces any given before; empty by default. A lender this crate has its
    /// own figures of (`CREDIT_GAS_TABLE`) is charged those, so a new pool that borrows from it
    /// needs no setting.
    ///
    /// Every poll that asks such a listing's door asks its pool its lenders, so one the pool takes
    /// later counts from the next poll. A fill the pool's custody pays is charged the least custody
    /// figure of the pool's version, a routed one the least route of the lenders to the listing's
    /// two tokens, and its book's gas limit is sized from the dearest of their fills. Where one of
    /// them has no figures, there is none, or the pool's answers do not show which they are, the
    /// listing is quoted the sizes its pool's custody pays alone.
    ///
    /// The figures were measured on a pool's hook pair; a pair past it needs its own entry in
    /// [`Self::credit_listing`]. So does a listing of credit mode 3, whose routed fills may touch
    /// no lender and then cost far less, one of an asset-module pair, and one on a pool of a
    /// version with no figures. Without an entry each is left out.
    ///
    /// Measure each as [`Self::credit_listing`]'s, on a pool's hook pair with no safety hook: a
    /// fill is charged its pool's hooks on top ([`Self::approved_safety_hooks`]). The feed does not
    /// build with a figure over 8,000,000, a dearest fill before refunds under the dearest charge
    /// and its refund, a lender named twice for one version, or a pool code version it does not
    /// read.
    pub fn class_credit_gas(
        mut self,
        figures: impl IntoIterator<Item = (u32, u8, CreditGas)>,
    ) -> Self {
        self.class_credit_gas = figures.into_iter().collect();
        self
    }

    /// The safety hooks a listing's pool may have, each with the most gas it adds to a fill,
    /// replacing any given before: none by default, so a pool of version 5 with a safety hook is
    /// left out until every one it names is here. A fill runs each of them, and one may refuse it
    /// after a good quote (see the module's documentation), so approve a hook by its code, as a
    /// price source. A compliance hook that screens swaps leaves its pool out whatever is approved.
    ///
    /// A fill charged by its class ([`Self::class_gas`]) or by its pool's lenders
    /// ([`Self::class_credit_gas`]) is charged its pool's hooks on top. Gas named for a listing
    /// ([`Self::credit_listing`]) is charged as it is: measure it with the hooks set. The feed does
    /// not build with the zero address, a hook named twice or a figure over 8,000,000.
    pub fn approved_safety_hooks(
        mut self,
        hooks: impl IntoIterator<Item = (Bytes, NonZeroU64)>,
    ) -> Self {
        self.safety_hooks = hooks.into_iter().collect();
        self
    }

    /// The pool code versions beside 5 whose pools are read as version 5's are, replacing any given
    /// before: none by default, so a pool of any version but 1, 2, 3 and 5 is left out. For a later
    /// build of the pool that keeps version 5's views and its swap interface: every poll asks its
    /// pools those views and serves them by the same rule, its class's and its lenders' gas its own
    /// version's ([`Self::class_gas`], [`Self::class_credit_gas`]). The feed does not build with 0
    /// to 3, 5, or a version named twice.
    pub fn pool_versions_read_as_5(mut self, versions: impl IntoIterator<Item = u32>) -> Self {
        self.versions_read_as_5 = versions.into_iter().collect();
        self
    }

    /// The desk contracts whose listings are served, replacing any given before. Anyone can
    /// reserve a listing and post quotes to it, so a listing is served only where its maker's
    /// desk contract (the front's `deskCellOf` of the listing's desk id) is one of these. Empty by
    /// default: a feed built without them, and without a list from
    /// [`Self::with_approved_desks_url`], serves nothing.
    pub fn with_approved_desks(mut self, desks: impl IntoIterator<Item = Bytes>) -> Self {
        self.approved_desks = desks.into_iter().collect();
        self
    }

    /// A URL answering a GET with the approved desk contracts,
    /// `{"chainId": 1, "updatedAt": <Unix seconds>, "desks": ["0x…"]}` (`updatedAt` when the list
    /// last changed; other fields are ignored). The list is read every 15 s at most, each read
    /// given half the request timeout, and the last one taken replaces
    /// [`Self::with_approved_desks`]'s set, an empty list approving nobody, until its read is ten
    /// minutes old ([`Self::with_approved_desks_max_age`]). Past that age that set rules less
    /// every desk the list left out, and before any answer that set alone: a URL that fails
    /// brings no desk in. An answer is refused whole where its status is not 200, it is for
    /// another chain, over 64 KiB or 1,024 desks, names the zero address, or is stamped zero,
    /// before the one held or ahead of the clock.
    ///
    /// The URL must be https, or http to a loopback host, and a redirect it answers is not
    /// followed: it is a failed read.
    ///
    /// Without a list URL, the desks given to [`Self::with_approved_desks`] are the whole set, and
    /// they rule.
    pub fn with_approved_desks_url(mut self, url: impl Into<String>) -> Self {
        self.approved_desks_url = Some(url.into());
        self
    }

    /// How old the read of [`Self::with_approved_desks_url`]'s list may be while the list rules.
    /// Ten minutes by default.
    pub fn with_approved_desks_max_age(mut self, max_age: Duration) -> Self {
        self.approved_desks_max_age = max_age;
        self
    }

    /// Pins the listing doors' creation code hash. Without it the factory's own `DOOR_CODEHASH`
    /// answer is taken each poll, and a door's code is only as trusted as the configured factory
    /// address; with it, a poll that finds the factory answering another hash ends the feed.
    pub fn with_door_code_hash(mut self, hash: Bytes) -> Self {
        self.door_code_hash = Some(hash);
        self
    }

    /// Pins the runtime code hashes the front's implementation may have, replacing any pinned
    /// before; none by default, where the implementation is checked by its address alone
    /// ([`EfficientPropDeployment::implementations`]). With them, each implementation a poll
    /// finds on the allow-list has its code read once (`eth_getCode` at the poll's block, the
    /// first time it is found), and code hashing to none of these ends the feed: an address
    /// holds the same code on one chain for good, while one deployer's address may hold other
    /// code on another chain. Each preset pins the hash of every implementation it names.
    pub fn with_implementation_code_hashes(
        mut self,
        hashes: impl IntoIterator<Item = Bytes>,
    ) -> Self {
        self.implementation_code_hashes = hashes.into_iter().collect();
        self
    }

    /// Binds the builder to `chain`, as a preset of its deployment: it fails to build for another.
    fn preset_for(mut self, chain: Chain) -> Self {
        self.preset_chain = Some(chain);
        self
    }

    /// Settles the listings' swaps through Tycho's `PropAMMFallbackRouter`, the default on
    /// Ethereum: the router quotes the door in the block the swap lands in and runs the pool the
    /// solver names in the swap's `user_data` where the door quotes less or cannot fill, as in a
    /// block without the maker's update, where the direct path reverts the route. Components then
    /// carry [`FALLBACK_PROTOCOL_SYSTEM`] rather than [`PROTOCOL_SYSTEM`], which is what selects
    /// the fallback encoder, and every swap is charged the cheaper of the router's two branches.
    /// On Ethereum only: its figures were measured through Ethereum's router, so a feed on another
    /// chain given it does not build. A feed through the router also builds only for a front whose
    /// implementations its figures were measured on (`FALLBACK_MEASURED_ON`, none yet): any
    /// other is refused at build, so the Ethereum default needs [`Self::without_fallback_router`]
    /// until then.
    ///
    /// The books are the direct path's, and tycho-execution adds the router's own work to a
    /// `fallback:` swap. A listing with a credit mode is published direct whatever this says,
    /// under [`PROTOCOL_SYSTEM`] and charged the gas [`Self::credit_listing`] names: the router's
    /// quote runs the listing's route once more, which no figure named for the direct path covers.
    pub fn with_fallback_router(mut self) -> Self {
        self.fallback_router = Some(true);
        self
    }

    /// Sends every listing's swaps direct to its door under [`PROTOCOL_SYSTEM`], as on Base and BNB
    /// Chain, where it is the default: a route that lands in a block without the maker's update
    /// reverts whole. For a caller that names no fallback pool in a swap's `user_data`, which the
    /// fallback encoder requires.
    pub fn without_fallback_router(mut self) -> Self {
        self.fallback_router = Some(false);
        self
    }

    /// The USD stablecoins a book's liquidity is valued in, replacing the chain's curated set: a
    /// listing quoted in one is valued at its notional, one quoted in another token through a
    /// listing that trades that token, or its own base, for one. A listing none of them values
    /// clears only a zero `min_tvl_usd`.
    pub fn usd_quote_tokens(mut self, usd_quote_tokens: HashSet<Bytes>) -> Self {
        self.usd_quote_tokens = usd_quote_tokens;
        self
    }

    /// How long a route priced from a book may take to land after the book stops being served:
    /// a side is published only while its word and depth stand that long past the snapshot's
    /// life. Two seconds by default on Base, ten of its blocks.
    ///
    /// On Ethereum a side quotes until its life's last block's time less this, one second by
    /// default: a shorter allowance quotes a block's book for longer, and leaves a route sent
    /// after a builder sealed the block to land in a later one, where the maker's next update
    /// prices it (or none does and it reverts), held only by the route's minimum output; a longer
    /// one serves each book for less of its slot. On BNB Chain the same, 100 ms by default, before
    /// the next block's milliseconds (the head's and 450 ms), or the block after's where the
    /// listing carries: a route must reach the BAP-710 block door's builder before it seals the
    /// block. A host clock running behind the chain's by as much as this serves a side past its
    /// block's seal (see the module doc of `efficient_prop`, "On BNB Chain").
    pub fn landing_allowance(mut self, landing_allowance: Duration) -> Self {
        self.landing_allowance = Some(landing_allowance);
        self
    }

    /// The state endpoints to read the next block's state map from, on Ethereum and BNB Chain
    /// (required there, refused on Base): URLs answering the JSON-RPC method
    /// `titan_getPammStateOverrides` for the chain: a builder's data hosts, or the protocol api's
    /// `/v1/<chain id>/state` where it serves the chain. On BNB Chain a map names its block
    /// (`blockNumber`) and no slot, and until a URL answers one the feed serves nothing there.
    /// Every poll asks each and keeps only the maps for the block after the latest one. Each
    /// listing is quoted from one answer, the first URL's in this order that writes its quote's
    /// stamp slot with a stamp that block fills, and only when that answer also writes the price
    /// contract it reads. Name the fastest URL first: where two answers for the block carry
    /// different updates, the first URL's is quoted even if the other's is newer. A URL may carry a
    /// key, in its query or its userinfo; it is never logged, nor is any part of it.
    ///
    /// Each URL must be https, or http to a loopback host (a local proxy), and a redirect it
    /// answers is not followed: it is a failed read.
    pub fn state_urls(mut self, state_urls: impl IntoIterator<Item = String>) -> Self {
        self.state_urls = state_urls.into_iter().collect();
        self
    }

    /// Tune the poll loop (poll cadence, request timeout, failure limit).
    pub fn feed_config(mut self, feed_config: HttpFeedConfig) -> Self {
        self.feed_config = feed_config;
        self
    }

    /// The feed tuning a new builder starts from, set by how often operators post. An operator
    /// posts a listing's price every few seconds, and its quotes move with each post, so the feed
    /// polls every 250 ms, gives a poll's requests 2 s, and withdraws a snapshot 4 s
    /// (`MAX_READ_LAG_SECS`) after its last refresh. A poll slower than the interval is followed by
    /// the next as soon as it answers, so a slow node is read as often as it answers and no more.
    ///
    /// # The load on the node
    ///
    /// A poll is three HTTP requests (four where a print lapses within the book's life), more where
    /// one would carry over 50 JSON-RPC calls (they then go out at once), but a node
    /// meters each JSON-RPC call inside them. For `n` listings, each side sampled at about 16 sizes
    /// (32 door quotes a listing; a side on a depth post adds one for each rung boundary its walk
    /// crosses, at most ten, twenty where a standing word may refill it), a poll makes:
    /// - `2 + 7n` `eth_getStorageAt` calls: the front's implementation slot twice, and each
    ///   listing's settings, controls, session, source, live-source and two board words;
    /// - `eth_call`s of `Multicall3.aggregate3`: `ceil((n + 24) / 48)` reading the listings,
    ///   `ceil(5n / 48)` asking each door's front, listing, base and fills, and for the quotes
    ///   `ceil(32n / 48)` at the read's block and `ceil(32n / 45)` under each block override: the
    ///   life's end, and for each distinct moment a premium window closes within the life two, the
    ///   last block before it and the first at or after it (only the sides it closes on);
    /// - where `p` of the listings read a price print, `ceil(4p / 45)` more under each block
    ///   override at the last block of each second of the life between the read's block and its
    ///   last, asking each of their sides two quotes: `4p` quotes for each second asked. That is
    ///   seven or eight such seconds where the poll starts at the read block's time, as the read
    ///   lands in its second, and about one more for each second the poll starts after it (a node's
    ///   latest block trails the wall clock by a few hundred milliseconds on Base), at most twelve,
    ///   since a read more than four seconds behind fails at the first request: so 7 to 12 more
    ///   `eth_call`s a poll for up to 11 such listings, and 28 to 48 more quotes a poll for each.
    ///   At eight, one such listing adds 32 calls and 128 quotes a second at 250 ms. A listing that
    ///   reads no print adds none;
    /// - where `g` of those listings read a guarded source, `ceil(32g / 45)` more under each block
    ///   override at each block of its lane's hold after the read's block, through the first at or
    ///   past its end, asking every size of both sides: two blocks where the lane holds 400 ms on a
    ///   front stepping 200 ms, or 2 s on one stepping a second, and ten on the first poll of a
    ///   front stepping 200 ms, which samples 2 s until the lane answers its `HOLD_MS`, asked once
    ///   a lane in the at-block call;
    /// - where `q` of those listings' prints lapse within the life, a fourth request: `ceil(32q /
    ///   45)` under each block override at the last second's ask the print lived through and at
    ///   each block between it and the next ask, five blocks where the front's clock steps 200 ms
    ///   and one where it steps a second, each asking every size of their sides.
    ///
    /// A credit listing served asks the front's plan beside each of its quotes, twice its calls,
    /// and where a side of it may route, a request before the doors' asks its door at the read's
    /// block across its token's scale, how far the route reaches. Every listing's pool is asked
    /// its two balances, its code version, its compliance hook and its safety hooks beside the
    /// at-block quotes: five calls a listing in the `eth_call`s that carry those quotes, which
    /// are then `ceil(37n / 48)` at 32 quotes a listing, and no request more. The pool of a credit
    /// listing charged by its lenders is asked nine more there, for them.
    ///
    /// One listing with a premium window closing within the life, reading no print, makes 13 calls
    /// a poll, 7 `eth_getStorageAt` and 6 `eth_call`, which
    /// run 128 door quotes of about 70k to 110k gas each: at 250 ms, 52 calls and 512 quotes a
    /// second; reading a print, at eight seconds asked, 21 calls a poll (84 a second, 640 quotes).
    /// Ten listings make 70 calls a poll (280 a second, 2,560 quotes), and up to 90 (360 a second,
    /// 5,120 quotes) when each has its own premium window closing; 98 (392 a second, 6,400 quotes)
    /// when each also reads a print. A print living four seconds and posted every second lapses
    /// within each poll's life: such a listing makes 26 calls a poll on Base (104 a second, 1,280
    /// quotes). The default therefore needs a node that allows that rate: a rate-limited endpoint
    /// answers with errors, the polls fail, and the snapshots are withdrawn 4 s after the last
    /// refresh. For such an endpoint, set a longer `poll_interval` with [`Self::feed_config`].
    ///
    /// On Ethereum a poll that samples is four requests to the node and one POST to each state
    /// URL, sent with the first: four POSTs a second to each URL at 250 ms. The first request is
    /// the latest header (`eth_getBlockByNumber`), and every request after it names its block by
    /// that header's hash where the node answers it (EIP-1898), at the latest block or by its
    /// number where it does not. The node is asked as on Base, less
    /// BaseTime, and, before the doors, each listing's quote contract (`ceil(n / 48)` `eth_call`s)
    /// and its settings and live-source words (`2n` `eth_getStorageAt` calls, and one for each desk
    /// contract and two a listing from it) at the
    /// latest block, from which the accounts each listing is asked under are picked. Every quote
    /// is asked at one block, the next, and again at the block after for the listings that carry:
    /// `ceil(32n / 46)` `eth_call`s for the quotes, and `ceil(32c / 46)` more for `c` carrying
    /// listings. No premium, print or hold asks are made. A credit listing served asks the front's
    /// plan beside each of its quotes, twice its calls. Every listing's pool is asked its five
    /// calls, or the fourteen of a credit listing charged by its lenders, beside its quotes in the
    /// next block, at each time that block is asked at. On BNB
    /// Chain the second request also reads the head's parent's header (`eth_getBlockByNumber`),
    /// for the time between the two.
    ///
    /// What the node answered at a head by its hash with no override is not asked again there:
    /// the listings, the implementation and every storage word are read once a head, the
    /// listings' words in the listings' request at a head not read yet. A poll that finds nothing
    /// the doors read changed since the last poll that sampled them asks no door: it is the
    /// header alone, one call, and the POSTs, and publishes that poll's samples (see the module
    /// doc of `efficient_prop`, "On Ethereum"); so is a poll finding no state map for the next
    /// block. Between two blocks that is every poll but the ones a state URL answers a new update
    /// on, and each of those is the header and the doors' `eth_call`s alone.
    pub fn default_feed_config() -> HttpFeedConfig {
        HttpFeedConfig {
            poll_interval: Duration::from_millis(250),
            request_timeout: Duration::from_secs(2),
            max_snapshot_age: Some(Duration::from_secs(MAX_READ_LAG_SECS)),
            ..default_http_feed_config()
        }
    }

    /// The feed of the chain's own path.
    ///
    /// Fails for a chain other than Ethereum, Base, BNB Chain, Arbitrum and Robinhood, for a
    /// preset given another chain than its own, for Ethereum or BNB Chain without a state URL or
    /// Base, Arbitrum or Robinhood with one, for a quote layout other than
    /// [`QUOTE_LAYOUT_BUILDER`] on Ethereum and BNB Chain or any on Base, Arbitrum or Robinhood,
    /// for an RPC URL, a state URL or a desk list URL that is not one, for a state URL or a desk
    /// list URL that is neither https nor http to a loopback host, for a front, factory or
    /// implementation that is not an address or is the zero address, for a desk contract code hash
    /// missing or not 32 bytes, one other than the builder desks' on Ethereum and BNB Chain or zero
    /// on Base, Arbitrum and Robinhood, for an implementation code hash not 32 bytes, for an empty
    /// allow-list, for a feed config that never withdraws a snapshot, for a number of sizes
    /// outside 1 to 64, for the fallback router off Ethereum or on a front its figures were not
    /// measured on, and for a credit listing of an id the front cannot hand out, or named twice.
    /// The node's chain is checked on every poll, which fails fatally when the node serves another
    /// one.
    pub fn build(self) -> Result<EfficientPropFeed, FeedError> {
        self.build_path()
    }

    /// [`Self::build`]'s body.
    pub(super) fn build_path(self) -> Result<EfficientPropFeed, FeedError> {
        telemetry::init();
        let chain = self.book_config.chain;
        if let Some(preset) = self
            .preset_chain
            .filter(|preset| *preset != chain)
        {
            return Err(FeedError::InvalidInput(format!(
                "Efficient PropAMM's {preset} preset names {preset}'s deployment, not {chain}'s: \
                 the front's addresses are the same there, its implementation's code and its \
                 price sources are not"
            )));
        }
        let (gas_chain, default_landing_allowance) = match chain {
            Chain::Base => (GasChain::Base, DEFAULT_LANDING_ALLOWANCE),
            Chain::Ethereum => (GasChain::Ethereum, ETHEREUM_LANDING_ALLOWANCE),
            Chain::Bsc => (GasChain::Bnb, BNB_LANDING_ALLOWANCE),
            Chain::Arbitrum => (GasChain::Arbitrum, DEFAULT_LANDING_ALLOWANCE),
            Chain::Robinhood => (GasChain::Robinhood, DEFAULT_LANDING_ALLOWANCE),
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
        let next_block = match (gas_chain, self.state_urls.is_empty()) {
            (GasChain::Base | GasChain::Arbitrum | GasChain::Robinhood, true) => None,
            (GasChain::Base | GasChain::Arbitrum | GasChain::Robinhood, false) => {
                return Err(FeedError::InvalidInput(
                    "Efficient PropAMM state URLs are read on Ethereum and BNB Chain only".into(),
                ))
            }
            (GasChain::Ethereum | GasChain::Bnb, true) => {
                return Err(FeedError::InvalidInput(format!(
                    "Efficient PropAMM on {chain} needs a state URL: its makers' quotes are in \
                         the next block's state map"
                )))
            }
            (GasChain::Ethereum | GasChain::Bnb, false) => {
                let urls = self
                    .state_urls
                    .iter()
                    .enumerate()
                    .map(|(i, url)| checked_url(url, &format!("state URL {}", i + 1)))
                    .collect::<Result<Vec<_>, _>>()?;
                // Half the poll's own timeout at most, so a URL that hangs leaves the poll time
                // to read the doors from the others' maps; the reader gives less on short blocks.
                let cadence =
                    if gas_chain == GasChain::Bnb { Cadence::BNB } else { Cadence::Slots };
                Some(NextBlockReader::new_in(urls, self.feed_config.request_timeout / 2, cadence)?)
            }
        };
        if self.fallback_router == Some(true) && gas_chain != GasChain::Ethereum {
            return Err(FeedError::InvalidInput(format!(
                "Efficient PropAMM through the fallback router is served on Ethereum only, where \
                 its gas was measured, not {chain}"
            )));
        }
        let through_fallback = self
            .fallback_router
            .unwrap_or(gas_chain == GasChain::Ethereum);
        let mut credit = BTreeMap::new();
        for (listing, gas) in self.credit_listings {
            if !(1..=MAX_LISTING).contains(&listing) {
                return Err(FeedError::InvalidInput(format!(
                    "Efficient PropAMM credit listing {listing} is not an id the front hands out"
                )));
            }
            if credit.insert(listing, gas).is_some() {
                return Err(FeedError::InvalidInput(format!(
                    "Efficient PropAMM credit listing {listing} is named twice"
                )));
            }
        }
        let mut versions = BTreeSet::from(POOL_VERSIONS);
        for version in self.versions_read_as_5 {
            if version == 0 || !versions.insert(version) {
                return Err(FeedError::InvalidInput(format!(
                    "Efficient PropAMM pool code version {version} cannot be read as 5: it is 0, \
                     one the feed reads already, or named twice"
                )));
            }
        }
        let class_gas = class_gas_rows(CLASS_GAS_TABLE, self.class_gas, gas_chain, &versions)?;
        let credit_by_lender =
            credit_gas_rows(CREDIT_GAS_TABLE, self.class_credit_gas, gas_chain, &versions)?;
        let mut safety_hooks = BTreeMap::new();
        for (hook, gas) in &self.safety_hooks {
            let hook = address(hook, "approved safety hook")?;
            let refused = |reason: &str| {
                Err(FeedError::InvalidInput(format!(
                    "Efficient PropAMM approved safety hook {hook} {reason}"
                )))
            };
            if hook == Address::ZERO {
                return refused("is the zero address");
            }
            if gas.get() > MAX_NAMED_GAS {
                return refused("adds a gas figure over 8,000,000");
            }
            if safety_hooks
                .insert(hook, gas.get())
                .is_some()
            {
                return refused("is named twice");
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
        )?;
        let landing_allowance = self
            .landing_allowance
            .unwrap_or(default_landing_allowance);
        let rpc_url = Url::parse(&self.rpc_url)
            .map_err(|e| FeedError::InvalidInput(format!("Efficient PropAMM RPC URL: {e}")))?;
        if !(1..=MAX_RUNGS).contains(&self.rungs) {
            return Err(FeedError::InvalidInput(format!(
                "Efficient PropAMM sizes per side must be 1 to {MAX_RUNGS}, not {}",
                self.rungs
            )));
        }
        let EfficientPropDeployment {
            quote_layout,
            front,
            factory,
            cell_codehash,
            implementations,
        } = &self.deployment;
        let chain_label = match gas_chain {
            GasChain::Base => "Base",
            GasChain::Arbitrum => "Arbitrum",
            GasChain::Robinhood => "Robinhood",
            GasChain::Ethereum => "Ethereum",
            GasChain::Bnb => "BNB Chain",
        };
        match (gas_chain, quote_layout.as_deref()) {
            (GasChain::Base | GasChain::Arbitrum | GasChain::Robinhood, None) => {}
            (GasChain::Base | GasChain::Arbitrum | GasChain::Robinhood, Some(layout)) => {
                return Err(FeedError::InvalidInput(format!(
                    "Efficient PropAMM quote contract layout {layout:?} is set on {chain_label}, \
                     where the feed samples the doors and reads no quote contract: leave it unset"
                )))
            }
            (GasChain::Ethereum | GasChain::Bnb, Some(QUOTE_LAYOUT_BUILDER)) => {}
            (GasChain::Ethereum | GasChain::Bnb, other) => {
                return Err(FeedError::InvalidInput(format!(
                    "Efficient PropAMM quote contract layout {other:?} is not one this \
                     integration reads: {chain} needs {QUOTE_LAYOUT_BUILDER:?}, the layout on \
                     Ethereum and BNB Chain"
                )))
            }
        }
        // Every chain's front places each maker's desk contract by this hash: a listing is
        // served only where that contract is approved, and on Ethereum it also places the quote.
        let Some(cell_codehash) = cell_codehash else {
            return Err(FeedError::InvalidInput(
                "Efficient PropAMM needs the desk contract code hash: it places each maker's desk \
                 contract, which a listing is served by only where approved"
                    .into(),
            ));
        };
        let cell_codehash = B256::try_from(cell_codehash.as_ref()).map_err(|e| {
            FeedError::InvalidInput(format!(
                "Efficient PropAMM desk contract code hash {cell_codehash} is not 32 bytes: {e}"
            ))
        })?;
        // Every poll holds the front's own `CELL_CODEHASH` to this hash. On Ethereum and BNB Chain
        // it must be the builder desks', whose layout the next block's quotes are read in. On
        // Base, Arbitrum and Robinhood it is the deployment's own setting: any hash but zero.
        let builder_desks = match gas_chain {
            GasChain::Ethereum | GasChain::Bnb => true,
            GasChain::Base | GasChain::Arbitrum | GasChain::Robinhood => false,
        };
        if builder_desks && cell_codehash != BUILDER_DESK_CODEHASH {
            return Err(FeedError::InvalidInput(format!(
                "Efficient PropAMM desk contract code hash {cell_codehash} is not a desk code hash \
                 this integration reads on {chain} (expected {BUILDER_DESK_CODEHASH}): its front \
                 is another build"
            )));
        }
        if !builder_desks && cell_codehash == B256::ZERO {
            return Err(FeedError::InvalidInput(format!(
                "Efficient PropAMM desk contract code hash is zero on {chain_label}: name the hash \
                 its front's `CELL_CODEHASH` answers"
            )));
        }
        let cell_codehash = Some(cell_codehash);
        if implementations.is_empty() {
            return Err(FeedError::InvalidInput(
                "Efficient PropAMM has no front implementation on its allow-list".into(),
            ));
        }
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
        // The fallback router's figures were measured on builds of the front listed in
        // `FALLBACK_MEASURED_ON`: a feed through the router for any other front does not build,
        // whoever names the deployment, because every swap would be charged a figure whose
        // relation to its cost is unknown.
        if through_fallback {
            if let Some(unmeasured) = implementations
                .iter()
                .find(|implementation| !fallback_measured_on(implementation))
            {
                return Err(FeedError::InvalidInput(format!(
                    "Efficient PropAMM fallback charge is unmeasured for this build: the fallback \
                     router's gas figures were not measured on the front implementation \
                     {unmeasured}, so a feed through the router does not build; \
                     `without_fallback_router` sends every listing direct, charged the gas \
                     `credit_listing` names"
                )));
            }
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
        let served = max_snapshot_age + landing_allowance;
        let millis = |duration: Duration| u64::try_from(duration.as_millis()).unwrap_or(u64::MAX);
        let hold_ms = millis(self.feed_config.request_timeout + served);
        let door_codehash = self
            .door_code_hash
            .map(|hash| {
                B256::try_from(hash.as_ref()).map_err(|e| {
                    FeedError::InvalidInput(format!(
                        "Efficient PropAMM door code hash {hash} is not a hash of 32 bytes: {e}"
                    ))
                })
            })
            .transpose()?;
        let implementation_codehashes = self
            .implementation_code_hashes
            .iter()
            .map(|hash| {
                B256::try_from(hash.as_ref()).map_err(|e| {
                    FeedError::InvalidInput(format!(
                        "Efficient PropAMM implementation code hash {hash} is not a hash of 32 \
                         bytes: {e}"
                    ))
                })
            })
            .collect::<Result<_, _>>()?;
        let mut reader = DoorsReader::new(
            rpc_url,
            self.book_config.chain,
            front,
            factory,
            cell_codehash,
            implementations,
            self.rungs,
            self.min_tip_cap_wei,
            self.price_sources,
            credit,
            desks,
            next_block,
        );
        reader.unnamed_places = (!through_fallback).then(|| {
            class_gas
                .iter()
                .map(|&(_, _, pair, _)| pair)
                .collect()
        });
        reader.credit_by_lender = credit_by_lender;
        reader.safety_hooks = safety_hooks;
        reader.pool_versions = versions;
        reader.door_codehash = door_codehash;
        reader.implementation_codehashes = implementation_codehashes;
        Ok(EfficientPropFeed {
            feed_config: self.feed_config,
            source: EfficientPropBookSource {
                reader,
                assembler: EfficientPropBookAssembler {
                    through_fallback,
                    book_config: self.book_config,
                    usd_quote_tokens: Arc::new(self.usd_quote_tokens),
                    landing_ms: millis(landing_allowance),
                    gas_chain,
                    class_gas,
                },
                hold_ms,
                served_ms: millis(served),
                clock: Arc::new(unix_now_ms),
                last_block: Arc::new(AtomicU64::new(0)),
                clock_behind: Arc::new(AtomicBool::new(false)),
                #[cfg(test)]
                clock_behind_warnings: Arc::default(),
            },
        })
    }
}

/// The class gas figures of `chain`: the rows of `built_in`, then those the caller `named`, so
/// that a lookup, which takes the first row of a class, finds the built-in one where there is one.
/// `versions` are the pool code versions the feed reads.
fn class_gas_rows(
    built_in: &[ClassGasEntry],
    named: Vec<(u32, PairPlace, DirectionGas)>,
    chain: GasChain,
    versions: &BTreeSet<u32>,
) -> Result<Vec<ClassGasEntry>, FeedError> {
    let mut rows: Vec<ClassGasEntry> = Vec::with_capacity(named.len());
    for (version, pair, gas) in named {
        let refused = |reason: &str| {
            Err(FeedError::InvalidInput(format!(
                "Efficient PropAMM class gas of pool code version {version}, {pair:?}, {reason}"
            )))
        };
        if !versions.contains(&version) {
            return refused("is of a version that is not one this feed reads");
        }
        if gas.sell_base.max(gas.buy_base).get() > MAX_NAMED_GAS {
            return refused("is over 8,000,000");
        }
        if class_gas_in(&rows, Some(version), chain, pair).is_some() {
            return refused("is named twice");
        }
        rows.push((version, chain, pair, gas));
    }
    Ok(built_in
        .iter()
        .copied()
        .filter(|&(_, on, ..)| on == chain)
        .chain(rows)
        .collect())
}

/// The credit gas figures of `chain` by pool code version and kind of lender: those the caller
/// `named`, each replaced whole by `built_in`'s of the same lender where there are any. `versions`
/// are the pool code versions the feed reads.
fn credit_gas_rows(
    built_in: &[CreditGasEntry],
    named: Vec<(u32, u8, CreditGas)>,
    chain: GasChain,
    versions: &BTreeSet<u32>,
) -> Result<BTreeMap<(u32, u8), CreditGas>, FeedError> {
    let mut rows = BTreeMap::new();
    for (version, kind, gas) in named {
        let refused = |reason: &str| {
            Err(FeedError::InvalidInput(format!(
                "Efficient PropAMM credit gas of pool code version {version}, lender kind {kind}, \
                 {reason}"
            )))
        };
        if !versions.contains(&version) {
            return refused("is of a version that is not one this feed reads");
        }
        let most = gas
            .most_before_refunds
            .map(NonZeroU64::get);
        if most.max(Some(gas.dearest_charge())) > Some(MAX_NAMED_GAS) {
            return refused("is over 8,000,000");
        }
        if most.is_some_and(|most| most < gas.least_before_refunds()) {
            return refused(
                "names a dearest fill before refunds under its dearest charge and the 19,900 every \
                 fill is refunded",
            );
        }
        if rows
            .insert((version, kind), gas)
            .is_some()
        {
            return refused("is named twice");
        }
    }
    rows.extend(
        built_in
            .iter()
            .filter(|&&(_, on, ..)| on == chain)
            .map(|&(version, _, kind, gas)| ((version, kind), gas)),
    );
    Ok(rows)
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

/// A hash as the builder takes it.
fn bytes32(hash: B256) -> Bytes {
    Bytes::from(hash.0.to_vec())
}

/// The runtime code hashes of the implementations a preset names.
fn code_hashes(implementations: &[(Address, B256)]) -> Vec<Bytes> {
    implementations
        .iter()
        .map(|(_, hash)| bytes32(*hash))
        .collect()
}

fn address(bytes: &Bytes, what: &str) -> Result<Address, FeedError> {
    Address::try_from(bytes.as_ref()).map_err(|e| {
        FeedError::InvalidInput(format!("Efficient PropAMM {what} {bytes} is not an address: {e}"))
    })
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
    /// The newest block a poll has read, so that a node answering from an older one is caught.
    pub(super) last_block: Arc<AtomicU64>,
    /// Whether the last poll found the wall clock behind the chain's (see
    /// [`Self::clock_behind`]): its warning is logged when a poll first finds it so.
    pub(super) clock_behind: Arc<AtomicBool>,
    /// How many times that warning was logged.
    #[cfg(test)]
    pub(super) clock_behind_warnings: Arc<std::sync::atomic::AtomicUsize>,
}

impl HttpSource for EfficientPropBookSource {
    type Snapshot = BookSnapshot<ReceivedAt>;

    /// A read that fails fails the poll, and so does one from a block older than a previous
    /// poll's or more than [`MAX_READ_LAG_SECS`] behind the wall clock, at the poll's start (at
    /// the read's first request, before any door is asked) or at its end: a load-balanced or
    /// lagging node would otherwise roll the books back or publish quotes of replaced words. On
    /// Ethereum, where a poll with no map for the next block serves nothing without failing, a
    /// node whose latest block is more than two slots and that lag behind the poll's start fails
    /// it too, so a stalled node is warned of rather than silent. Doors whose sides quoted nothing
    /// are left out, so a poll where no listing fills publishes no book; so does a front with no
    /// door open yet. The read samples the doors for the books' whole life, [`Self::hold_ms`] from
    /// the poll's start; a poll that ends too late for its books to be served and land within it
    /// fails.
    async fn fetch(&self) -> Result<BookSnapshot<ReceivedAt>, FeedError> {
        let polled = self.poll().await;
        telemetry::record_poll(match &polled {
            Ok((_, outcome)) => *outcome,
            Err(_) => PollOutcome::Failed,
        });
        polled.map(|(snapshot, _)| snapshot)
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
        let mut read = read;
        let now_ms = (self.clock)();
        let now = now_ms / 1000;
        let timestamp = read.timestamp;
        if now > timestamp.saturating_add(MAX_READ_LAG_SECS) {
            return Err(lagging(now, read.block_number, read.timestamp));
        }
        // A builder chain's poll that found no map for the next block serves nothing: its block
        // is the node's latest, which may lag a block served before, and is not counted as read.
        let newest = if read.answered_at_block {
            self.last_block
                .fetch_max(read.block_number, Ordering::Relaxed)
        } else {
            read.block_number
        };
        if read.block_number < newest {
            return Err(FeedError::Connection(format!(
                "Efficient PropAMM node answered from block {}, older than block {newest} already \
                 read",
                read.block_number
            )));
        }
        if self.clock_behind(&read, now_ms) {
            read.doors.clear();
            read.outcome = PollOutcome::ClockBehind;
        }
        if !read.block_lives && now_ms.saturating_add(self.served_ms) > read.until_ms {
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
    /// unseen. Logs a warning the first poll that finds it so, until a poll finds it caught up.
    fn clock_behind(&self, read: &DoorsRead, now_ms: u64) -> bool {
        let Some(head_ms) = read.head_ms else {
            return false;
        };
        let behind = now_ms < head_ms;
        let changed = self
            .clock_behind
            .swap(behind, Ordering::Relaxed) !=
            behind;
        if behind && changed {
            warn!(
                front = %self.reader.front(),
                head_ms,
                now_ms,
                "serving no listing while the host's clock runs behind the chain's: it reads \
                 earlier than the head's milliseconds"
            );
            #[cfg(test)]
            self.clock_behind_warnings
                .fetch_add(1, Ordering::Relaxed);
        } else if changed {
            info!(
                front = %self.reader.front(),
                "serving this front's listings again: the host's clock reads past the head's \
                 milliseconds"
            );
        }
        behind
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
    /// Whether the listings settle through the fallback router: the default on Ethereum. A
    /// listing with a credit mode is published direct whatever this says.
    pub(super) through_fallback: bool,
    pub(super) book_config: BookFeedConfig,
    pub(super) usd_quote_tokens: Arc<HashSet<Bytes>>,
    /// The landing allowance, ms: how long a route sent takes to land.
    pub(super) landing_ms: u64,
    /// The chain whose measured gas the states charge.
    pub(super) gas_chain: GasChain,
    /// The class gas figures of that chain ([`class_gas_rows`]).
    pub(super) class_gas: Vec<ClassGasEntry>,
}

impl EfficientPropBookAssembler {
    /// The least time a side is served for on this chain ([`MIN_SIDE_SERVED_MS`],
    /// [`BNB_MIN_SIDE_SERVED_MS`]).
    pub(super) fn min_side_ms(&self) -> u64 {
        if self.gas_chain == GasChain::Bnb {
            BNB_MIN_SIDE_SERVED_MS
        } else {
            MIN_SIDE_SERVED_MS
        }
    }

    /// The books of `read`, each side judged against the life its samples were read for, the wall
    /// clock reading `now_ms`.
    pub(super) fn books(&self, read: &DoorsRead, now_ms: u64) -> Books {
        let states: Vec<_> = read
            .doors
            .iter()
            .filter_map(|door| self.state(door, read, now_ms))
            .collect();
        let mut books = Books::new();
        for state in &states {
            let (base, quote) = (&state.base_token.address, &state.quote_token.address);
            let system = protocol_system(state);
            let component_id = component_id(system, base, quote, &state.door);
            let usd_per_quote = self
                .usd_per_token(quote, &states)
                .or_else(|| self.usd_per_quote_through_base(state, &states));
            let clears_min_tvl = match usd_per_quote {
                Some(usd_per_quote) => {
                    let notional =
                        sim::to_human(&state.notional_in_quote(), state.quote_token.decimals);
                    self.book_config
                        .clears_min_tvl(notional * usd_per_quote, &component_id)
                }
                // Of no known worth: only a floor of zero asks for none.
                None if self.book_config.min_tvl_usd <= 0.0 => true,
                None => {
                    debug!(
                        %component_id,
                        "skipping listing, no listing prices its quote token or its base in a USD \
                         quote token"
                    );
                    false
                }
            };
            if !clears_min_tvl {
                continue;
            }
            let door = state.door.clone();
            let door_read = read
                .doors
                .iter()
                .find(|read| read.door.as_slice() == door.as_ref());
            let tip_cap_wei = door_read.and_then(|read| read.tip_cap_wei);
            // What its fills are measured to cost, beside each swap's charge: each figure only
            // where one measured on the listing states it. By the listing's credit mode, not by
            // the sizes this book serves: a credit listing cut to its custody sizes (it shares
            // its pool) still fills through the route where custody falls short at the fill.
            let outlook = state.gas_outlook(door_read.is_some_and(|read| read.credit.is_some()));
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
                .insert(PAMM_ADDRESS_ATTRIBUTE.to_string(), door);
            if let Some(cap) = tip_cap_wei {
                book.component.static_attributes.insert(
                    TIP_CAP_WEI_ATTRIBUTE.to_string(),
                    Bytes::from(cap.to_be_bytes_trimmed_vec()),
                );
            }
            let number = |number: u64| Bytes::from(U256::from(number).to_be_bytes_trimmed_vec());
            // On a builder chain the read's block is the one its quotes were sampled for: the
            // block after the node's latest.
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
            for (attribute, gas) in [
                (EXPECTED_GAS_ATTRIBUTE, outlook.expected),
                (GAS_LIMIT_ADDITION_ATTRIBUTE, outlook.limit),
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
    /// quotes nothing when its word or depth runs out before the end of its life on the front's
    /// clock (the book's, or sooner where its print lapses within it), since a route priced from
    /// it could not land before the listing stops filling; or when its samples do not hold until
    /// then.
    ///
    /// A side whose print lapses within the book's life quotes only until the last moment a route
    /// sent then lands while the print lives: its life's end, less the landing allowance and how
    /// far the front's clock leads the wall clock. A side that would quote for less than
    /// [`MIN_SIDE_SERVED_MS`] from now quotes nothing.
    fn state(&self, door: &DoorRead, read: &DoorsRead, now_ms: u64) -> Option<EfficientPropState> {
        let base = Bytes::from(door.base.to_vec());
        let quote = Bytes::from(door.quote.to_vec());
        let (base_token, quote_token) = self
            .book_config
            .pair_tokens(&base, &quote)?;
        let side = |samples: &Samples,
                    route_from: Option<U256>,
                    walk: Option<SideWalk>,
                    runs_out_ms: u64,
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
                    return (Ladder::from_samples(&[], None), None);
                }
                deadline = Some(Deadline::at_unix_ms(deadline_ms, now_ms));
            }
            if quotes && runs_out_ms < until_ms {
                debug!(
                    listing = door.listing,
                    door = %door.door,
                    side = name,
                    runs_out_ms,
                    until_ms,
                    "skipping side whose word or depth runs out before a route could land"
                );
                return (Ladder::from_samples(&[], None), None);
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
            let ladder = Ladder::from_samples(samples, route_from);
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
            door.bid_walk,
            door.runs_out_ms,
            door.bid_holds,
            door.bid_until_ms,
            "bid",
        );
        let (ask, ask_until) = side(
            &door.ask,
            credit.and_then(|credit| credit.ask_route_from),
            door.ask_walk,
            door.runs_out_ms,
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
        let state = EfficientPropState::new(
            base_token.clone(),
            quote_token.clone(),
            Bytes::from(door.door.to_vec()),
            bid,
            ask,
            door.reads,
            door.pair,
            self.gas_chain,
            credit
                .map(|credit| credit.gas)
                .or(door.named_gas)
                .or_else(|| self.class_gas(door)),
        )
        .with_pool_lacking(door.pool_lacks.0, door.pool_lacks.1)
        .with_pool_code_version(door.pool_code_version)
        // A listing with a credit mode is sent direct: the router's quote of its door would run
        // its route once more, which the gas named for it does not count.
        .with_fallback_router(self.through_fallback && credit.is_none())
        .with_deadlines(bid_until, ask_until)
        .with_priced_block(read.priced.clone());
        if !state.has_gas() {
            debug!(
                listing = door.listing,
                door = %door.door,
                "skipping listing whose pair's gas was not measured, with no gas configured"
            );
            return None;
        }
        Some(state)
    }

    /// What a fill of `door` costs by its class, all of them inside custody, and the most its
    /// pool's safety hooks add: the gas of a listing named none. `None` where its class has no
    /// figure.
    fn class_gas(&self, door: &DoorRead) -> Option<CreditGas> {
        class_gas_in(&self.class_gas, door.pool_code_version, self.gas_chain, door.pair).map(
            |class| CreditGas {
                custody: class.plus(door.hooks_gas),
                route: None,
                most_before_refunds: None,
            },
        )
    }

    /// What one whole `token` is worth in USD: one when it is a USD quote token, else
    /// the rate at which a listing among `states` trades it for one ([`quote_per_base`]).
    fn usd_per_token(&self, token: &Bytes, states: &[EfficientPropState]) -> Option<f64> {
        if self.usd_quote_tokens.contains(token) {
            return Some(1.0);
        }
        states
            .iter()
            .filter(|state| {
                state.base_token.address == *token &&
                    self.usd_quote_tokens
                        .contains(&state.quote_token.address)
            })
            .find_map(quote_per_base)
    }

    /// What one whole quote token of `state` is worth in USD where no listing prices it: its
    /// base's worth ([`Self::usd_per_token`]) over the rate `state` itself trades the two at
    /// ([`quote_per_base`]). A listing quoted in a token no listing trades for a USD quote token
    /// (wstETH/WETH beside wstETH/USDC) is priced so.
    fn usd_per_quote_through_base(
        &self,
        state: &EfficientPropState,
        states: &[EfficientPropState],
    ) -> Option<f64> {
        let usd_per_base = self.usd_per_token(&state.base_token.address, states)?;
        Some(usd_per_base / quote_per_base(state)?)
    }
}

/// How many whole quote tokens `state` trades a whole base token for: its bid's rate where it
/// quotes, else its ask's; `None` where neither gives a rate above zero.
fn quote_per_base(state: &EfficientPropState) -> Option<f64> {
    // The bid sells the quote token, so its spot price is that of buying it, in base per quote;
    // the ask's is that of buying the base, in quote per base already.
    state
        .spot_price(&state.quote_token, &state.base_token)
        .ok()
        .map(|base_per_quote| 1.0 / base_per_quote)
        .or_else(|| {
            state
                .spot_price(&state.base_token, &state.quote_token)
                .ok()
        })
        .filter(|rate| *rate > 0.0 && rate.is_finite())
}

/// The protocol system a listing's book is published under: the fallback router's where its
/// state is charged as settling through it, the listings' own where it is sent direct.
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
        sync::{atomic::AtomicU32, Mutex},
    };

    use num_bigint::BigUint;
    use rstest::rstest;
    use tycho_common::simulation::errors::SimulationError;

    use super::*;
    use crate::{
        book::{
            chain_without_id, component::PairState as _, sim::SwapDirection, Book,
            SWAP_DIRECTIONS_ATTRIBUTE,
        },
        pamm::protocols::efficient_prop::{
            desks::READ_EVERY,
            test_support::{
                approved_storage_desks, book_config, bytes, cbbtc_address, credit_gas, deployment,
                desk_cell_with, direction_gas, door_of, named_gas, storage_deployment, token, usdc,
                usdc_address, weth, weth_address, FakeAging, FakeClock, FakeHold, FakeLender,
                FakeListing, FakeNode, FakeSide, Overrides, PoolView, APPROVED_SOURCE, FACTORY,
                FENCE_PRINT, FENCE_SESSION, FENCE_WORD, FRONT, MAX_TTL_MS, NODE_TIMESTAMP,
                STORAGE_DESK_CODEHASH,
            },
        },
        snapshot_feed::http::test_support::spawn_http_server,
    };

    /// A source polling `node_url`, its wall clock stopped at `now_ms`, Unix milliseconds, with
    /// the fake front's price source approved.
    fn source(node_url: &str, book_config: BookFeedConfig, now_ms: u64) -> EfficientPropBookSource {
        source_approving(node_url, book_config, now_ms, &[APPROVED_SOURCE])
    }

    /// The same, approving the price sources `approved`.
    fn source_approving(
        node_url: &str,
        book_config: BookFeedConfig,
        now_ms: u64,
        approved: &[u32],
    ) -> EfficientPropBookSource {
        let mut source = base_builder(book_config, node_url.to_string())
            .approved_price_sources(approved.iter().copied())
            .build_path()
            .unwrap()
            .source;
        source.clock = Arc::new(move || now_ms);
        known(&source);
        source
    }

    /// Leaves `source` as earlier polls would have: its front's first eight desk ids placed, and
    /// its first sixteen listing ids known, which its next poll asks the front for.
    fn known(source: &EfficientPropBookSource) {
        source.reader.finder.known(8, 16);
    }

    /// A builder of the fake front on Base approving the desk contracts of its first 64 desk
    /// ids and naming [`named_gas`] for its first 64 listings: on Base a listing is served only
    /// with its desk approved and its gas named.
    fn base_builder(book_config: BookFeedConfig, node_url: String) -> EfficientPropFeedBuilder {
        (1..=64).fold(
            EfficientPropFeedBuilder::new(book_config, node_url, deployment())
                .with_approved_desks(approved_storage_desks()),
            |builder, listing| builder.credit_listing(listing, named_gas()),
        )
    }

    /// A source polling `node_url` on Base that has polled nothing yet, as a restart leaves it: it
    /// approves the desk contracts `desks` and names [`named_gas`] for `listings`.
    fn unpolled(
        node_url: &str,
        desks: Vec<Bytes>,
        listings: impl IntoIterator<Item = u32>,
    ) -> EfficientPropBookSource {
        let builder =
            EfficientPropFeedBuilder::new(book_config(), node_url.to_string(), deployment())
                .with_approved_desks(desks);
        let mut source = listings
            .into_iter()
            .fold(builder, |builder, listing| builder.credit_listing(listing, named_gas()))
            .build_path()
            .unwrap()
            .source;
        source.clock = Arc::new(|| NODE_TIMESTAMP * 1000);
        source
    }

    /// The desk contracts of the fake front's desk ids `desks`.
    fn cells(desks: impl IntoIterator<Item = u32>) -> Vec<Bytes> {
        desks
            .into_iter()
            .map(|desk| bytes(desk_cell_with(desk, STORAGE_DESK_CODEHASH)))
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

    /// The fallback router's figures were measured through Ethereum's router alone, so a feed on
    /// Base refuses it.
    #[test]
    fn the_builder_refuses_the_fallback_router_on_base() {
        let error = base_builder(book_config(), "http://node".to_string())
            .with_fallback_router()
            .build_path()
            .unwrap_err();

        assert!(
            matches!(&error, FeedError::InvalidInput(m) if m.contains("Ethereum only")),
            "{error}"
        );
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
    /// at 2,990, 1,003,344,481,605,352 wei. Each side is sampled from there up, however deep the
    /// listing, so the state quotes from there; one unit less the door refuses, and so does the
    /// state.
    #[rstest]
    #[case::one_weth_deep(1)]
    #[case::a_thousand_weth_deep(1_000)]
    #[tokio::test]
    async fn a_side_is_quoted_from_the_listings_least_fill(#[case] weth_deep: u64) {
        let mut listing = FakeListing::weth_usdc(1);
        listing.bid.max_in = U256::from(weth_deep) * U256::from(10u64).pow(U256::from(18));
        listing.ask.max_in = U256::from(weth_deep * 3_010_000_000);
        let books = books(FakeNode::new(vec![listing])).await;
        let state = &books[&id(1).to_string()].state;

        let bid_floor = BigUint::from(1_003_344_481_605_352u64);
        assert!(state
            .get_amount_out(bid_floor.clone(), &weth(), &usdc())
            .is_ok());
        assert!(state
            .get_amount_out(bid_floor - 1u8, &weth(), &usdc())
            .is_err());
        let ask_floor = BigUint::from(3_000_000u64);
        assert!(state
            .get_amount_out(ask_floor.clone(), &usdc(), &weth())
            .is_ok());
        assert!(state
            .get_amount_out(ask_floor - 1u8, &usdc(), &weth())
            .is_err());
    }

    /// A poll may take two seconds, a published snapshot may then be served for four, and a route
    /// priced from it needs two more to land, so a word that stops standing sooner than eight
    /// seconds after the wall clock at the poll's start publishes no book; one that stands
    /// exactly that long does. The wall clock counts to the millisecond, however far into the
    /// block's second the read lands.
    #[rstest]
    #[case::standing_past_the_books_life(0, 0, true)]
    #[case::running_out_within_it(0, 1, false)]
    #[case::read_late_in_the_second_standing(999, 0, true)]
    #[case::read_late_in_the_second_running_out(999, 1, false)]
    #[tokio::test]
    async fn a_word_running_out_before_a_route_could_land_is_left_out(
        #[case] into_the_second_ms: u64,
        #[case] older_ms: u64,
        #[case] served: bool,
    ) {
        let now_ms = NODE_TIMESTAMP * 1000 + into_the_second_ms;
        let mut listing = FakeListing::weth_usdc(1);
        // The word's first millisecond out is its maker time plus its life plus one.
        listing.maker_ms = now_ms + BOOK_LIFE_MS - MAX_TTL_MS - 1 - older_ms;
        let server = FakeNode::new(vec![listing])
            .spawn()
            .await;

        let books = source(&server.url(), book_config(), now_ms)
            .fetch()
            .await
            .unwrap()
            .books;

        assert_eq!(books.len(), usize::from(served));
    }

    /// How long past the read, by default, a book must hold: a poll's request timeout, the
    /// snapshot's age limit and the landing allowance, 2 + 4 + 2 seconds.
    const BOOK_LIFE_MS: u64 = 8_000;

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

    /// The book of `listing`, of any pair, that `books` publishes.
    fn state_for<'a>(
        books: &'a HashMap<String, Book>,
        listing: &FakeListing,
    ) -> &'a EfficientPropState {
        let id = door_component_id(
            &bytes(listing.base),
            &bytes(listing.quote),
            &bytes(door_of(listing.id)),
        );
        books[&id.to_string()]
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
    /// refilling bucket has less room. Such a front serves no book, whatever the node shows.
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

        let books = books(node).await;

        assert!(books.is_empty());
    }

    /// A front whose clock may step back is warned of when the poll first finds it so, and not
    /// on the polls after while it stays so; once its clock is found not to step back, the next
    /// poll that finds it may is warned of again.
    #[tokio::test]
    async fn a_front_whose_clock_may_step_back_is_warned_of_once_until_that_changes() {
        let mut stepping = FakeNode::new(vec![FakeListing::weth_usdc(1)]);
        stepping.clock = FakeClock::behind_its_anchor(600, 200);
        let mut steady = FakeNode::new(vec![FakeListing::weth_usdc(1)]);
        steady.clock = FakeClock::counted(200);
        let now = stepping.timestamp * 1000;
        let (stepping, steady) = (stepping.spawn().await, steady.spawn().await);
        let stepping = source(&stepping.url(), book_config(), now);

        for _ in 0..3 {
            assert!(stepping
                .fetch()
                .await
                .unwrap()
                .books
                .is_empty());
        }

        let warnings = Arc::clone(&stepping.reader.step_back_warnings);
        assert_eq!(warnings.load(Ordering::SeqCst), 1);
        let mut steady = source(&steady.url(), book_config(), now);
        steady.reader.stepping_back = Arc::clone(&stepping.reader.stepping_back);
        assert_eq!(
            steady
                .fetch()
                .await
                .unwrap()
                .books
                .len(),
            1
        );
        for _ in 0..2 {
            assert!(stepping
                .fetch()
                .await
                .unwrap()
                .books
                .is_empty());
        }
        assert_eq!(warnings.load(Ordering::SeqCst), 2);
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
    /// door refuses later in the book's life is served only until its deadline, and a SESSION
    /// listing with a closed phase not at all, though the door fills at the read and at the
    /// life's end. Here the print lapses 3 s after the read, and the SESSION listing's closed phase
    /// starts 5 s after it. A node that hides later blocks cannot show the print's life at all.
    #[rstest]
    #[case::a_session_listing_refusing_until_its_closed_phase(FENCE_SESSION, Some(5_000))]
    #[case::a_print_listing_going_stale(FENCE_PRINT, None)]
    #[tokio::test]
    async fn a_listing_whose_print_refuses_within_the_books_life_is_left_out(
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

        // A PRINT listing is served for as long as its print lives, which the node shows only
        // under its overrides; a SESSION listing with a closed phase never.
        let served = fence == FENCE_PRINT && overrides == Overrides::Honoured;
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

    /// A SESSION listing with a closed phase (a nonzero `closedAfter` in its session word) is not
    /// served, whichever phase the read and the book's life fall in: its open phase, the gap
    /// between its print's lapse and its closed phase, its closed phase, or a switch from the open
    /// phase straight to the closed one. In its closed phase the band eases as the print ages
    /// while the word's levels tighten, so the door may quote less between two samples than at
    /// either, and the gap may be shorter than a second. Here the print lapses and the closed
    /// phase starts at the given offsets from the read, ms; in the open and closed phases and
    /// across the switch the door fills at every block of the life.
    #[rstest]
    #[case::in_its_open_phase(60_000, 120_000, true)]
    #[case::in_its_gap(-1_000, 3_000, false)]
    #[case::in_its_closed_phase(-10_000, -5_000, true)]
    #[case::switching_from_open_to_closed(3_000, 3_001, true)]
    #[tokio::test]
    async fn a_session_listing_with_a_closed_phase_is_left_out(
        #[case] print_ends_ms: i64,
        #[case] closed_from_ms: i64,
        #[case] fills_throughout: bool,
        #[values(FakeClock::counted(0), FakeClock::base_time_blocks(1, 200), FakeClock::seal())]
        clock: FakeClock,
        // `closedAfter` is 16 bits: 256 s and 3,840 s are nonzero only past its low 8 bits.
        #[values(60, 256, 3_840)] closed_after_s: u64,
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
        listing.closed_after_s = closed_after_s;
        node.listings = vec![listing.clone()];
        let life = node.life(node.timestamp * 1000, BOOK_LIFE_MS);
        assert_eq!(!fills_over(&listing, &life).contains(&false), fills_throughout);

        let books = books(node).await;

        assert!(books.is_empty());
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

    /// A listing reading a price print fills at its source's answer, read in the fill itself, and
    /// anyone may register a source and bind it to a listing of their own: one answering well where
    /// the transaction carries no gas price, as every quote here does, and worse in a real fill.
    /// So such a listing is served only where every source it is bound to, its primary and its
    /// backup, is one the integration's operator approved; a listing reading no print reads no
    /// source, whatever it is bound to.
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

    /// A tied listing is not served, its source approved or not: it walks its maker's ladder from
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
    /// the read's block or the block before, and one that moved it down holds the ask, on a poll
    /// after the one that asked the lane its hold, and on that first poll too. A lane on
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
    /// for it, and later polls sample the hold it answered.
    #[tokio::test]
    async fn a_lanes_hold_is_read_once() {
        let mut node = FakeNode::new(Vec::new());
        node.clock = FakeClock::counted(0);
        let listing = guarded_listing_on(&mut node, 400, Some(400), 0, (300, 0), 250);
        let life = node.life(node.timestamp * 1000, BOOK_LIFE_MS);
        let (reads, calls) = (Arc::clone(&node.hold_ms_reads), Arc::clone(&node.eth_calls));
        let now = node.timestamp * 1000;
        let server = node.spawn().await;
        let source = source(&server.url(), book_config(), now);

        source.fetch().await.unwrap();
        let first = calls.swap(0, Ordering::SeqCst);
        let books = source.fetch().await.unwrap().books;

        assert_eq!(reads.load(Ordering::SeqCst), 1);
        assert!(calls.load(Ordering::SeqCst) < first);
        let books = Arc::try_unwrap(books).unwrap();
        assert_holds(&listing, state_of(&books, 1), &life);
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

    /// A fill reading a price print spends more than one reading only the word, and a print from
    /// a guarded source more again, but no class of the deployed build was measured on Base: each
    /// listing is charged the gas named for it, whatever it reads, 95,825 selling base and 96,239
    /// buying it here.
    #[rstest]
    #[case::word(FENCE_WORD, false, false)]
    #[case::print(FENCE_PRINT, false, false)]
    #[case::session(FENCE_SESSION, false, false)]
    #[case::word_with_a_guarded_copy(FENCE_WORD, true, false)]
    #[case::print_on_a_guarded_source(FENCE_PRINT, true, false)]
    #[case::session_on_a_guarded_source(FENCE_SESSION, true, false)]
    #[case::print_on_a_guarded_source_past_the_hook_pair(FENCE_PRINT, true, true)]
    #[tokio::test]
    async fn a_listing_reading_a_source_is_charged_its_named_gas(
        #[case] fence: u64,
        #[case] guarded: bool,
        #[case] past_hook_pair: bool,
    ) {
        let (sell, buy) = (95_825u64, 96_239u64);
        let mut node = FakeNode::new(Vec::new());
        node.clock = FakeClock::counted(0);
        let mut listing = print_listing_on(&mut node, fence, 60_000, None);
        listing.guarded = guarded;
        // Past the hook pair: the pool's asset, its token 0, still the base.
        if past_hook_pair {
            listing.quote_index = Some(2);
        }
        node.listings = vec![listing.clone()];

        let books = books(node).await;

        use tycho_common::models::token::Token;

        use crate::{book::sim::SwapDirection, evm::protocol::u256_num::u256_to_biguint};

        let state = state_for(&books, &listing);
        let gas = |direction, token_in: &Token, token_out: &Token| {
            let (smallest, _) = state.side(direction).first().unwrap();
            state
                .get_amount_out(u256_to_biguint(smallest), token_in, token_out)
                .unwrap()
                .gas
        };
        assert_eq!(gas(SwapDirection::BaseToQuote, &weth(), &usdc()), BigUint::from(sell));
        assert_eq!(gas(SwapDirection::QuoteToBase, &usdc(), &weth()), BigUint::from(buy));
    }

    /// A listing of an asset-module pair (a stock token) runs its module's rules inside every fill,
    /// the token's own reads, which no figure holds: with no gas configured for it it is left
    /// out, and with gas configured it is served and charged that.
    #[rstest]
    #[case::reading_only_its_word(FENCE_WORD)]
    #[case::reading_a_print(FENCE_PRINT)]
    #[tokio::test]
    async fn a_listing_of_an_asset_module_pair_is_served_with_its_gas_alone(
        #[case] fence: u64,
        #[values(true, false)] named: bool,
    ) {
        let mut node = FakeNode::new(Vec::new());
        node.clock = FakeClock::counted(0);
        let mut listing = print_listing_on(&mut node, fence, 60_000, None);
        listing.asset_module = true;
        node.listings = vec![listing.clone()];
        let now = node.timestamp * 1000;
        let server = node.spawn().await;
        let builder = EfficientPropFeedBuilder::new(book_config(), server.url(), deployment())
            .with_approved_desks(approved_storage_desks())
            .approved_price_sources([APPROVED_SOURCE]);
        let builder = if named { builder.credit_listing(listing.id, named_gas()) } else { builder };
        let mut source = builder.build_path().unwrap().source;
        source.clock = Arc::new(move || now);
        known(&source);

        let books = source.fetch().await.unwrap().books;

        assert_eq!(books.len(), usize::from(named));
    }

    /// A listing's pair is past its pool's hook pair wherever `doorView` places it at other indices
    /// than base 0 and quote 1, the pool's first listing's: a WETH/USDC listing of a USDC pool,
    /// WETH its token 1, a WETH/USDC listing of a pool whose token 0 is WETH and token 2 USDC, both
    /// with the pool's asset (its token 0), and a cbBTC/USDC listing of a pool holding cbBTC as its
    /// token 2 and USDC as its token 1, with neither token the asset. Such a fill settles past the
    /// pool's hook pair. On Base no fill of the deployed build was measured, so every listing is
    /// charged the gas its caller names for it, wherever its pair sits and whatever it reads.
    #[rstest]
    #[case::the_hook_pair(weth_address(), 0, None, PairPlace::HookPair)]
    #[case::weth_a_usdc_pools_token_1(weth_address(), 1, None, PairPlace::PastWithAssetAsQuote)]
    #[case::cbbtc_a_pools_token_2_beside_usdc_its_token_1(
        cbbtc_address(),
        2,
        Some(1),
        PairPlace::PastWithoutAsset
    )]
    #[case::usdc_a_pools_token_2(weth_address(), 0, Some(2), PairPlace::PastWithAsset)]
    #[tokio::test]
    async fn a_listing_on_base_is_charged_its_named_gas_wherever_its_pair_sits(
        #[case] base: Address,
        #[case] base_index: u8,
        #[case] quote_index: Option<u8>,
        #[case] pair: PairPlace,
        #[values(FENCE_WORD, FENCE_PRINT)] fence: u64,
    ) {
        use crate::book::sim::SwapDirection;
        let mut node = FakeNode::new(Vec::new());
        node.clock = FakeClock::counted(0);
        let mut listing = print_listing_on(&mut node, fence, 60_000, None);
        listing.base = base;
        listing.base_index = base_index;
        listing.quote_index = quote_index;
        node.listings = vec![listing.clone()];

        let books = books(node).await;

        let state = state_for(&books, &listing);
        assert_eq!(state.pair, pair);
        for (direction, token_in, token_out) in [
            (SwapDirection::BaseToQuote, token(listing.base), token(listing.quote)),
            (SwapDirection::QuoteToBase, token(listing.quote), token(listing.base)),
        ] {
            let (smallest, _) = state.side(direction).first().unwrap();
            let gas = state
                .get_amount_out(
                    BigUint::from_bytes_be(&smallest.to_be_bytes::<32>()),
                    &token_in,
                    &token_out,
                )
                .unwrap()
                .gas;
            let named = named_gas().custody;
            let expected = if direction == SwapDirection::BaseToQuote {
                named.sell_base
            } else {
                named.buy_base
            };
            assert_eq!(gas, BigUint::from(expected.get()));
        }
    }

    /// On Base a listing whose gas the caller does not name is left out, whatever it reads: no
    /// figure of this crate's charges it.
    #[tokio::test]
    async fn a_listing_on_base_with_no_gas_named_is_left_out() {
        let node = FakeNode::new(vec![FakeListing::weth_usdc(1), FakeListing::weth_usdc(2)]);
        let now = node.timestamp * 1000;
        let server = node.spawn().await;
        let mut source = EfficientPropFeedBuilder::new(book_config(), server.url(), deployment())
            .with_approved_desks(approved_storage_desks())
            .credit_listing(2, named_gas())
            .build_path()
            .unwrap()
            .source;
        source.clock = Arc::new(move || now);
        known(&source);

        let books = source.fetch().await.unwrap().books;

        assert_eq!(books.keys().collect::<Vec<_>>(), [&id(2).to_string()]);
    }

    /// A listing with no gas named is no book, so the node is asked nothing of it past the front's
    /// view: a poll reads as many storage words with it as without it.
    #[tokio::test]
    async fn a_listing_with_no_gas_named_costs_the_node_no_read() {
        let mut reads = Vec::new();
        for listings in [vec![2], vec![1, 2]] {
            let node = FakeNode::new(
                listings
                    .into_iter()
                    .map(FakeListing::weth_usdc)
                    .collect(),
            );
            let now = node.timestamp * 1000;
            let storage_reads = Arc::clone(&node.storage_reads);
            let server = node.spawn().await;
            let mut source =
                EfficientPropFeedBuilder::new(book_config(), server.url(), deployment())
                    .with_approved_desks(approved_storage_desks())
                    .credit_listing(2, named_gas())
                    .build_path()
                    .unwrap()
                    .source;
            source.clock = Arc::new(move || now);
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

            reads.push(storage_reads.load(Ordering::SeqCst));
        }

        assert_eq!(reads[1], reads[0]);
    }

    /// A builder of the fake front on Base approving its desks and naming no listing's gas.
    fn unnamed_builder(node_url: String) -> EfficientPropFeedBuilder {
        EfficientPropFeedBuilder::new(book_config(), node_url, deployment())
            .with_approved_desks(approved_storage_desks())
    }

    /// The source `builder` gives, its clock at the fake node's block and its front's listings
    /// known.
    fn known_source(builder: EfficientPropFeedBuilder) -> EfficientPropBookSource {
        let mut source = builder.build_path().unwrap().source;
        source.clock = Arc::new(|| NODE_TIMESTAMP * 1000);
        known(&source);
        source
    }

    /// Holds that `builder` does not build, for `reason`.
    fn assert_refused(builder: EfficientPropFeedBuilder, reason: &str) {
        let error = builder.build_path().unwrap_err();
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

    /// The class gas figure of a pool of version `version`'s hook pair: 100,000 selling base and
    /// 102,000 buying it.
    fn class_of(version: u32) -> (u32, PairPlace, DirectionGas) {
        (version, PairPlace::HookPair, direction_gas(100_000, 102_000))
    }

    /// A listing named no gas is charged its class's figure where the caller names one, and is
    /// left out where its class has none, as every such listing is with no figure named. One
    /// named its own gas is charged that, and one with a credit mode, which no class figure can
    /// charge, is left out still.
    #[tokio::test]
    async fn a_listing_named_no_gas_is_charged_its_classes_named_figure() {
        let other_class = FakeListing { pool_code_version: Some(3), ..FakeListing::weth_usdc(2) };
        let credit = FakeListing { credit_mode: 1, ..FakeListing::weth_usdc(4) };
        let listings =
            vec![FakeListing::weth_usdc(1), other_class, FakeListing::weth_usdc(3), credit];
        let server = FakeNode::new(listings).spawn().await;
        let builder = || unnamed_builder(server.url()).credit_listing(3, named_gas());

        assert_eq!(quoted_by(&known_source(builder())).await, ids([3]));

        let source = known_source(builder().class_gas([class_of(5)]));
        let books = source.fetch().await.unwrap().books;

        assert_eq!(ids_of(&books), ids([1, 3]));
        assert_eq!(least_charges(state_of(&books, 1)), [100_000u64, 102_000].map(BigUint::from));
        assert_eq!(least_charges(state_of(&books, 3)), [95_825u64, 96_239].map(BigUint::from));
    }

    /// A class this crate has a figure of is charged it whatever the caller names, and one it has
    /// none of is charged the caller's, on the feed's own chain alone.
    #[test]
    fn a_built_in_class_figure_wins_over_a_named_one() {
        let built_in = direction_gas(90_000, 91_000);
        let table: [ClassGasEntry; 2] = [
            (5, GasChain::Base, PairPlace::HookPair, built_in),
            (3, GasChain::Arbitrum, PairPlace::HookPair, built_in),
        ];

        let named = vec![class_of(5), class_of(3)];
        let versions = BTreeSet::from([3, 5]);

        let rows = class_gas_rows(&table, named, GasChain::Base, &versions).unwrap();

        let figure =
            |version| class_gas_in(&rows, Some(version), GasChain::Base, PairPlace::HookPair);
        assert_eq!(figure(5), Some(built_in));
        assert_eq!(figure(3), Some(direction_gas(100_000, 102_000)));
        assert_eq!(figure(2), None);
    }

    /// The builder refuses a class gas figure it cannot charge: one over 8,000,000 either
    /// direction, a class named twice, and a pool version the feed does not read. A zero figure
    /// cannot be written at all ([`DirectionGas`] holds none).
    #[rstest]
    #[case::over_the_most_selling(vec![(5, PairPlace::HookPair, direction_gas(8_000_001, 1))], "over")]
    #[case::over_the_most_buying(vec![(5, PairPlace::HookPair, direction_gas(1, 8_000_001))], "over")]
    #[case::a_class_named_twice(vec![class_of(5), class_of(5)], "named twice")]
    #[case::version_zero(vec![class_of(0)], "not one this feed reads")]
    #[case::version_4(vec![class_of(4)], "not one this feed reads")]
    #[case::version_6(vec![class_of(6)], "not one this feed reads")]
    fn the_builder_refuses_a_class_figure_it_cannot_charge(
        #[case] figures: Vec<(u32, PairPlace, DirectionGas)>,
        #[case] reason: &str,
    ) {
        assert_refused(unnamed_builder("http://node".to_string()).class_gas(figures), reason);
    }

    /// On Base too a listing is served only where its maker's desk contract is approved, the
    /// front's CREATE2 child under the desk contracts' code hash.
    #[tokio::test]
    async fn a_listing_on_base_of_a_desk_not_approved_is_left_out() {
        let mut other = FakeListing::weth_usdc(2);
        other.desk = 7;
        let node = FakeNode::new(vec![FakeListing::weth_usdc(1), other]);
        let now = node.timestamp * 1000;
        let server = node.spawn().await;
        let mut source = (1..=2)
            .fold(
                EfficientPropFeedBuilder::new(book_config(), server.url(), deployment())
                    .with_approved_desks([bytes(desk_cell_with(1, STORAGE_DESK_CODEHASH))]),
                |builder, listing| builder.credit_listing(listing, named_gas()),
            )
            .build_path()
            .unwrap()
            .source;
        source.clock = Arc::new(move || now);
        known(&source);

        let books = source.fetch().await.unwrap().books;

        assert_eq!(books.keys().collect::<Vec<_>>(), [&id(1).to_string()]);
    }

    /// No price source is approved unless the caller names one: then only the listings reading no
    /// print are served. One whose binding the node does not answer is left out too.
    #[rstest]
    #[case::none_approved(&[], false)]
    #[case::the_word_unread(&[APPROVED_SOURCE], true)]
    #[tokio::test]
    async fn without_an_approved_source_only_listings_reading_no_print_are_served(
        #[case] approved: &[u32],
        #[case] unread: bool,
    ) {
        let mut node = FakeNode::new(Vec::new());
        node.clock = FakeClock::counted(0);
        let mut print = print_listing_on(&mut node, FENCE_PRINT, 60_000, None);
        print.id = 2;
        print.door_listing = 2;
        let unread_words = if unread { vec![10] } else { Vec::new() };
        print.unread_words = unread_words.clone();
        let mut word = FakeListing::weth_usdc(1);
        word.unread_words = unread_words;
        node.listings = vec![word, print];
        let now = node.timestamp * 1000;
        let server = node.spawn().await;
        let built = base_builder(book_config(), server.url())
            .build_path()
            .unwrap();
        assert!(built.source.reader.approves_none());

        let books = source_approving(&server.url(), book_config(), now, approved)
            .fetch()
            .await
            .unwrap()
            .books;

        assert_eq!(books.keys().collect::<Vec<_>>(), [&id(1).to_string()]);
    }

    /// An operator may rebind a listing's source: each poll reads the binding at its own block, so
    /// a listing rebound to a source not approved is left out from the next poll.
    #[tokio::test]
    async fn a_listing_rebound_to_a_source_not_approved_is_left_out_from_the_next_poll() {
        let mut node = FakeNode::new(Vec::new());
        node.clock = FakeClock::counted(0);
        let listing = print_listing_on(&mut node, FENCE_PRINT, 60_000, None);
        let mut rebound = node.clone();
        rebound.listings[0].sources = (9, 0);
        let now = node.timestamp * 1000;
        let (before, after) = (node.spawn().await, rebound.spawn().await);
        let first = source(&before.url(), book_config(), now);
        assert_eq!(first.fetch().await.unwrap().books.len(), 1);
        let mut second = source(&after.url(), book_config(), now);
        second.last_block = Arc::clone(&first.last_block);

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
    /// premium of 100 ppm, closing 500 ms after the read, takes the bid's least fill under the
    /// listing's minimum at the read alone. The bid is served from its larger sizes.
    #[tokio::test]
    async fn a_print_is_shown_by_its_smallest_size_where_the_read_alone_refuses_it() {
        let mut node = FakeNode::new(Vec::new());
        node.clock = FakeClock::counted(0);
        let mut listing = print_listing_on(&mut node, FENCE_PRINT, 60_000, None);
        listing.aging = FakeAging { premium: 100, window_ms: 500, ..FakeAging::default() };
        node.listings = vec![listing.clone()];
        let life = node.life(node.timestamp * 1000, BOOK_LIFE_MS);
        let floor = U256::from(1_003_344_481_605_352u64);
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

    /// A gap between a print's lapse and a SESSION listing's closed phase within the read's own
    /// second is asked at that second's last block: the print lapses 500 ms after the read and the
    /// closed phase starts 900 ms after it, the door refusing the blocks between.
    #[rstest]
    #[tokio::test]
    async fn a_session_listing_refusing_within_the_reads_second_is_left_out(
        #[values(FakeClock::counted(0), FakeClock::base_time_blocks(1, 200))] clock: FakeClock,
    ) {
        let mut node = FakeNode::new(Vec::new());
        node.clock = clock;
        let listing = print_listing_on(&mut node, FENCE_SESSION, 500, Some(900));
        let life = node.life(node.timestamp * 1000, BOOK_LIFE_MS);
        let fills = fills_over(&listing, &life);
        assert!(fills[0] && fills[fills.len() - 1] && fills.contains(&false));

        let books = books(node).await;

        assert!(books.is_empty());
    }

    /// The front refuses every size while it refuses a print, so a side is left out only where
    /// the door refuses both its smallest and its largest size at an ask. A side whose least fill
    /// drifts under the listing's minimum within the life drops that size alone: here the bid's
    /// least fill, on stepped depth, fills until its drift takes its output under the minimum, at
    /// 14 ppm a second in the life's last second, past the last ask, and at 25 ppm a second from
    /// about 4.2 s, refused at the asks after.
    #[rstest]
    #[case::reading_no_print(FENCE_WORD, 14)]
    #[case::reading_a_print(FENCE_PRINT, 14)]
    #[case::reading_a_print_refused_at_the_asks(FENCE_PRINT, 25)]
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
        // The bid's least fill, 3 USDC at the full fill's average price, 105 ppm under the top
        // rung's; the asks fall 800 ms into each second after the read's, the last 6.8 s after
        // it, and the life's last block 7.8 s.
        let floor = U256::from(1_003_449_843_838_955u64);
        let read = node.timestamp * 1000;
        let refused_from = if drift == 14 { 7_800 } else { 4_800 };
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
        assert!(bid[0].0 > floor, "the bid quotes its least fill");
        assert_holds(&listing, state, &life);
    }

    /// A size the door refuses at any ask is not quoted, though the door fills it at the read and
    /// at the life's end: here the bid's least fill, or its largest size (1 WETH, its halving 0.5
    /// WETH not refused), is refused from 2 s to 3 s after the read, across the ask 2.8 s after
    /// it, while the other fills throughout.
    #[rstest]
    #[case::the_smallest(1_003_344_481_605_352, 1_003_344_481_605_352)]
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
    /// every other second's ask.
    #[rstest]
    #[case::refused(Overrides::Refused)]
    #[case::ignored(Overrides::Ignored)]
    #[case::time_only(Overrides::TimeOnly)]
    #[case::some_answered(Overrides::OddBlocksOnly)]
    #[tokio::test]
    async fn without_overrides_a_listing_reading_a_print_is_left_out(#[case] overrides: Overrides) {
        let word = FakeListing::weth_usdc(1);
        let mut node = FakeNode::new(Vec::new());
        node.clock = FakeClock::counted(0);
        let mut print = print_listing_on(&mut node, FENCE_PRINT, 60_000, None);
        print.id = 2;
        print.door_listing = 2;
        let mut session = print_listing_on(&mut node, FENCE_SESSION, 60_000, Some(120_000));
        session.id = 3;
        session.door_listing = 3;
        node.listings = vec![word.clone(), print, session];
        node.overrides = overrides;
        let life = node.life(node.timestamp * 1000, BOOK_LIFE_MS);

        let books = books(node).await;

        assert_eq!(
            books
                .keys()
                .cloned()
                .collect::<Vec<_>>(),
            [id(1).to_string()]
        );
        assert_holds(&word, state_of(&books, 1), &life);
    }

    /// A listing reading a print is probed at the last block of each second of the book's life
    /// after the read's and before its last, in the third request: on Base's clock, read at the
    /// start of a second, seven more `eth_call`s, and eight read 400 ms into it, its life then
    /// ending 400 ms into its eighth second after. One reading none adds nothing: four, the
    /// listings, the doors, and the quotes at the read and at the life's end. The listing's pool
    /// is asked its code version, its compliance hook and its safety hooks once, in the
    /// `eth_call` that asks the quotes at the read: three calls, and no `eth_call` of their own.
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
        assert_eq!(views.load(Ordering::SeqCst), 3);
    }

    /// The landing allowance is the caller's to set: with none, a word standing six seconds past
    /// the poll's start, its request timeout and the snapshot's age limit, is served.
    #[tokio::test]
    async fn the_landing_allowance_is_configurable() {
        let mut listing = FakeListing::weth_usdc(1);
        listing.maker_ms = NODE_TIMESTAMP * 1000 + 6_000 - MAX_TTL_MS - 1;
        let node = FakeNode::new(vec![listing]);
        let server = node.spawn().await;
        let mut source = base_builder(book_config(), server.url())
            .landing_allowance(Duration::ZERO)
            .build_path()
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

    /// The word's life is capped at the front's: a word posted with a longer one runs out as
    /// if it had the cap.
    #[tokio::test]
    async fn a_word_lives_no_longer_than_the_fronts_cap() {
        let mut listing = FakeListing::weth_usdc(1);
        listing.maker_ms = NODE_TIMESTAMP * 1000 - MAX_TTL_MS + 3_000;
        listing.life_s = 600;

        assert!(books(FakeNode::new(vec![listing]))
            .await
            .is_empty());
    }

    /// The books one poll of `node` publishes on Base with its desks approved and `named` each
    /// configured with its gas, the wall clock at the node's block timestamp.
    async fn base_books_naming(
        node: FakeNode,
        named: &[(u32, CreditGas)],
    ) -> HashMap<String, Book> {
        let now = node.timestamp * 1000;
        let server = node.spawn().await;
        let mut source = named
            .iter()
            .fold(
                EfficientPropFeedBuilder::new(book_config(), server.url(), deployment())
                    .with_approved_desks(approved_storage_desks())
                    .approved_price_sources([APPROVED_SOURCE]),
                |builder, &(listing, gas)| builder.credit_listing(listing, gas),
            )
            .build_path()
            .unwrap()
            .source;
        source.clock = Arc::new(move || now);
        known(&source);
        Arc::try_unwrap(source.fetch().await.unwrap().books).unwrap()
    }

    /// The gas a state charges a swap of `amount` in `direction` on WETH/USDC, or its refusal.
    fn charged(
        state: &EfficientPropState,
        direction: SwapDirection,
        amount: U256,
    ) -> Result<BigUint, SimulationError> {
        let (token_in, token_out) = match direction {
            SwapDirection::BaseToQuote => (weth(), usdc()),
            SwapDirection::QuoteToBase => (usdc(), weth()),
        };
        state
            .get_amount_out(
                BigUint::from_bytes_be(&amount.to_be_bytes::<32>()),
                &token_in,
                &token_out,
            )
            .map(|result| result.gas)
    }

    /// A credit listing fills an input inside its cheap prefix at the ladder's price and a larger
    /// one whole at the pool's preview, which may pay less than a smaller input: the samples' chord
    /// across that step quotes more than the door fills. Such a listing is not served on Base
    /// unless its gas is named, or its pool's lender's is.
    #[rstest]
    #[case::the_pool_route(1)]
    #[case::the_venue_route(2)]
    #[tokio::test]
    async fn a_listing_with_a_credit_mode_and_no_gas_named_is_not_served(#[case] credit_mode: u8) {
        let mut credit = FakeListing::weth_usdc(2);
        credit.credit_mode = credit_mode;
        credit.bid = FakeSide::credit_weth_bid();
        let node = FakeNode::new(vec![FakeListing::weth_usdc(1), credit]);

        let books = base_books_naming(node, &[(1, named_gas())]).await;

        assert_eq!(books.keys().collect::<Vec<_>>(), [&id(1).to_string()]);
    }

    /// A credit listing named with its gas is served on Base, its words standing in storage: each
    /// size is asked the door's quote and the front's plan at the read's block and at every later
    /// moment of the life sampled, and quoted at the least output where every moment agrees on
    /// its path. The bid's sizes inside the 0.1 WETH prefix fill from custody and those above it
    /// through the route, each charged its path's gas, nothing quoted between them; the ask, all
    /// custody, the custody figure buying base.
    #[rstest]
    #[case::the_pool_route(1)]
    #[case::the_venue_route(2)]
    #[case::every_size_the_switches_let(3)]
    #[tokio::test]
    async fn a_named_credit_listing_on_base_is_served_with_its_route_and_its_gas(
        #[case] credit_mode: u8,
    ) {
        let mut listing = FakeListing::weth_usdc(1);
        listing.credit_mode = credit_mode;
        listing.bid = FakeSide::credit_weth_bid();
        let node = FakeNode::new(vec![listing.clone()]);

        let books = base_books_naming(node, &[(1, credit_gas())]).await;

        let state = state_for(&books, &listing);
        assert_eq!(state.credit, Some(credit_gas()));
        let prefix = U256::from(100_000_000_000_000_000u64);
        let bid = state
            .side(SwapDirection::BaseToQuote)
            .points()
            .to_vec();
        for &(amount, output) in &bid {
            assert_eq!(Some(output), listing.bid.quote(amount), "the door's own answer");
        }
        let (custody, routed): (Vec<_>, Vec<_>) = bid
            .iter()
            .partition(|&&(amount, _)| amount <= prefix);
        let (Some(&(custody_most, custody_out)), Some(&(route_least, _))) =
            (custody.last(), routed.first())
        else {
            panic!("expected both paths in {bid:?}");
        };
        let gas = |amount| charged(state, SwapDirection::BaseToQuote, amount);
        assert_eq!(gas(custody[0].0).unwrap(), BigUint::from(160_877u64));
        // The largest custody size may empty the pool: charged less what that earns back.
        assert_eq!(gas(custody_most).unwrap(), BigUint::from(151_277u64));
        assert_eq!(gas(route_least).unwrap(), BigUint::from(610_501u64));
        let across = gas(custody_most + U256::from(1u8)).unwrap_err();
        let SimulationError::InvalidInput(_, Some(partial)) = across else {
            panic!("expected the custody's fill handed back, got {across}");
        };
        // 100 parts per million under the custody's most.
        let (handed_back, _) = state
            .side(SwapDirection::BaseToQuote)
            .quote(custody_most - custody_most.div_ceil(U256::from(10_000u64)))
            .unwrap();
        assert!(handed_back < custody_out);
        assert_eq!(partial.amount, BigUint::from_bytes_be(&handed_back.to_be_bytes::<32>()));
        let ask = state
            .side(SwapDirection::QuoteToBase)
            .points()
            .to_vec();
        assert_eq!(
            charged(state, SwapDirection::QuoteToBase, ask[0].0).unwrap(),
            BigUint::from(158_340u64)
        );
    }

    /// A size the front's plan routes at the read and fills from custody later in the life (the
    /// pool's custody grew past it) bounds neither its gas nor its output over the life: it is
    /// not quoted, and the run of the bid ends there, its custody sizes below it still served.
    #[tokio::test]
    async fn a_size_whose_path_changes_within_the_life_is_not_quoted_on_base() {
        let mut listing = FakeListing::weth_usdc(1);
        listing.credit_mode = 2;
        listing.bid = FakeSide::credit_weth_bid();
        listing.bid_prefix_from =
            Some((NODE_TIMESTAMP * 1000 + 3_000, U256::from(300_000_000_000_000_000u64)));
        let node = FakeNode::new(vec![listing.clone()]);

        let books = base_books_naming(node, &[(1, credit_gas())]).await;

        let state = state_for(&books, &listing);
        let bid = state
            .side(SwapDirection::BaseToQuote)
            .points()
            .to_vec();
        assert!(!bid.is_empty());
        assert!(
            bid.iter()
                .all(|&(amount, _)| amount <= U256::from(100_000_000_000_000_000u64)),
            "{bid:?}"
        );
    }

    /// A credit listing named with no route figures is served the sizes the front's plan pays from
    /// its pool's balance at every moment of the life sampled, each charged the custody's gas, and
    /// no other: its bid ends below the first size that routes at any of them.
    #[rstest]
    #[case::the_balance_pays_the_same_throughout(None, 100_000_000_000_000_000)]
    #[case::the_balance_pays_less_later(Some(50_000_000_000_000_000), 50_000_000_000_000_000)]
    #[case::the_balance_pays_more_later(Some(300_000_000_000_000_000), 100_000_000_000_000_000)]
    #[tokio::test]
    async fn a_credit_listing_with_no_route_figures_is_served_its_custody_alone_on_base(
        #[case] pays_later: Option<u64>,
        #[case] most: u64,
    ) {
        let mut listing = FakeListing::weth_usdc(1);
        listing.credit_mode = 2;
        listing.bid = FakeSide::credit_weth_bid();
        listing.bid_prefix_from =
            pays_later.map(|most| (NODE_TIMESTAMP * 1000 + 3_000, U256::from(most)));
        let node = FakeNode::new(vec![listing.clone()]);
        let gas = CreditGas { route: None, ..credit_gas() };

        let books = base_books_naming(node, &[(1, gas)]).await;

        let state = state_for(&books, &listing);
        let bid = state
            .side(SwapDirection::BaseToQuote)
            .points()
            .to_vec();
        assert!(!bid.is_empty());
        assert!(
            bid.iter()
                .all(|&(amount, _)| amount <= U256::from(most)),
            "{bid:?}"
        );
        for &(amount, output) in &bid[..bid.len() - 1] {
            assert_eq!(Some(output), listing.bid.quote(amount), "the door's own answer");
            assert_eq!(
                charged(state, SwapDirection::BaseToQuote, amount).unwrap(),
                BigUint::from(160_877u64)
            );
        }
        let above = U256::from(most) + U256::from(1u8);
        assert!(charged(state, SwapDirection::BaseToQuote, above).is_err());
    }

    /// How far a credit listing's route reaches is asked only where its gas names the route's
    /// figures: without them no routed size is served, and the node is not asked those quotes.
    #[tokio::test]
    async fn a_route_with_no_figures_is_not_asked_how_far_it_reaches() {
        let mut asked = Vec::new();
        for route in [credit_gas().route, None] {
            let mut listing = FakeListing::weth_usdc(1);
            listing.credit_mode = 2;
            listing.bid = FakeSide::credit_weth_bid();
            let node = FakeNode::new(vec![listing]);
            let quotes = Arc::clone(&node.door_quotes);

            let books = base_books_naming(node, &[(1, CreditGas { route, ..credit_gas() })]).await;

            assert_eq!(books.len(), 1);
            asked.push(quotes.load(Ordering::SeqCst));
        }

        assert!(asked[1] < asked[0], "{asked:?}");
    }

    /// A credit listing sharing its pool with a door trading the token its route may leave owed
    /// is served on Base its custody sizes alone, as on Ethereum.
    #[tokio::test]
    async fn a_credit_listing_sharing_what_its_route_owes_is_served_custody_alone_on_base() {
        let mut listing = FakeListing::weth_usdc(1);
        listing.credit_mode = 2;
        listing.bid = FakeSide::credit_weth_bid();
        let mut other = FakeListing::weth_usdc(2);
        other.pool = listing.pool;
        let node = FakeNode::new(vec![listing.clone(), other]);

        let books = base_books_naming(node, &[(1, credit_gas()), (2, named_gas())]).await;

        let state = state_for(&books, &listing);
        let bid = state
            .side(SwapDirection::BaseToQuote)
            .points()
            .to_vec();
        assert!(!bid.is_empty());
        assert!(
            bid.iter()
                .all(|&(amount, _)| amount <= U256::from(100_000_000_000_000_000u64)),
            "{bid:?}"
        );
        assert_eq!(books.len(), 2);
    }

    /// On Base too, a custody fill paying into its pool a token the pool holds none of is charged
    /// the first write of the pool's balance on top of its named figure: each door's pool is
    /// asked its two balances at the read's block.
    #[rstest]
    #[case::holding_both((false, false), 0, 0)]
    #[case::no_base((true, false), 16_964, 0)]
    #[case::no_quote((false, true), 0, 16_964)]
    #[tokio::test]
    async fn a_fill_into_a_pool_holding_none_of_its_token_is_charged_the_first_write_on_base(
        #[case] pool_lacks: (bool, bool),
        #[case] custody_sell: u64,
        #[case] custody_buy: u64,
    ) {
        let mut listing = FakeListing::weth_usdc(1);
        listing.credit_mode = 2;
        listing.bid = FakeSide::credit_weth_bid();
        listing.pool_lacks = pool_lacks;
        let node = FakeNode::new(vec![listing.clone()]);

        let books = base_books_naming(node, &[(1, credit_gas())]).await;

        let state = state_for(&books, &listing);
        let first = |direction| state.side(direction).points()[0].0;
        assert_eq!(
            charged(state, SwapDirection::BaseToQuote, first(SwapDirection::BaseToQuote)).unwrap(),
            BigUint::from(160_877 + custody_sell)
        );
        assert_eq!(
            charged(state, SwapDirection::QuoteToBase, first(SwapDirection::QuoteToBase)).unwrap(),
            BigUint::from(158_340 + custody_buy)
        );
    }

    /// A book on Base carries what its fills cost beside each swap's charge, from the gas named
    /// for its listing: the custody fill selling or buying base, the dearer, and a gas limit's
    /// addition over it and its refund.
    #[tokio::test]
    async fn a_base_book_carries_its_gas_outlook() {
        let node = FakeNode::new(vec![FakeListing::weth_usdc(1)]);

        let books = base_books_naming(node, &[(1, named_gas())]).await;

        assert_named_gas_outlook(books.values().next().unwrap());
    }

    /// Holds `book`, of a listing named [`named_gas`] in no credit mode, to the gas outlook it
    /// carries: 96,239 gas expected, the dearer custody figure, and a limit's addition of that, the
    /// custody fill's refund (19,900), an empty receiver's write (19,200) and a quarter on top.
    fn assert_named_gas_outlook(book: &Book) {
        let attribute = |name: &str| {
            book.component
                .static_attributes
                .get(name)
                .cloned()
        };
        let gas = |gas: u64| Some(Bytes::from(U256::from(gas).to_be_bytes_trimmed_vec()));
        assert_eq!(attribute(EXPECTED_GAS_ATTRIBUTE), gas(96_239));
        assert_eq!(attribute(GAS_LIMIT_ADDITION_ATTRIBUTE), gas(169_174));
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
        let node = FakeNode::new(vec![listing.clone()]);

        let books = base_books_naming(node, &[(1, credit_gas())]).await;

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
                BigUint::from(610_501u64)
            );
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

        let books = base_books_naming(node, &[(1, credit_gas())]).await;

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
        let mut source = base_builder(book_config(), server.url())
            .min_tip_cap_wei(U256::from(200_000_000u64))
            .build_path()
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
    /// A listing whose quotes cost so much that such a call runs out is served or left out on its
    /// own: a default listing beside it is served.
    #[rstest]
    // 22 quotes each: 66M gas together, 33M a listing.
    #[case::two_that_fit_only_apart(1_500_000, 1_500_000, &[1, 2])]
    // 110M gas for the second listing's quotes alone.
    #[case::one_past_the_grant_with_all_its_quotes(110_000, 5_000_000, &[1])]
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

        let books = base_books_naming(node, &[(1, named_gas()), (2, credit_gas())]).await;

        assert_eq!(books.len(), 1);
        state_for(&books, &listing);
    }

    /// The blocks a lapsing print lives through are asked of the listings whose print lapses alone,
    /// so where one is dear no other answers in that read. Its asks are read as refused: its sides
    /// live to the read alone, which no book serves, and the default listings are served still.
    /// Here the print lapses 3.1 s after the read.
    #[rstest]
    // 110M gas for its 22 quotes, and 20M for the four that show the print lapsing.
    #[case::its_samples_out_of_gas_too(5_000_000)]
    // 50.6M gas for its 22 quotes asked in one call. Its samples answer: the two listings before it
    // take 44 of a call's 48, so no call asks more than 21 of them.
    #[case::its_samples_answered(2_300_000)]
    #[tokio::test]
    async fn a_lapsing_print_dear_to_ask_leaves_the_others_served(#[case] quote_gas: u64) {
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

        assert_eq!(books.len(), listings.len());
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
        source.reader.finder.known(8, 64);

        let error = source.fetch().await.unwrap_err();

        assert!(matches!(error, FeedError::Connection(_)), "{error}");
    }

    /// A node takes no more than so many requests in one JSON-RPC batch. The records of eight
    /// listings alone are 56 storage words, past the 50 requests the tycho indexer sends in one by
    /// default, and every listing is served all the same.
    #[tokio::test]
    async fn a_node_taking_fifty_requests_a_batch_serves_every_listing() {
        let mut node = FakeNode::new(
            (1..=8)
                .map(FakeListing::weth_usdc)
                .collect(),
        );
        node.batch_limit = Some(50);

        assert_eq!(books(node).await.len(), 8);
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

    /// Doors the factory has not opened, and contracts at a door's address that name another
    /// front or listing, are not served; the rest are.
    #[rstest]
    #[case::not_opened(|listing: &mut FakeListing| listing.opened = false)]
    #[case::naming_another_front(|listing: &mut FakeListing| listing.door_front = FACTORY)]
    #[case::naming_another_listing(|listing: &mut FakeListing| listing.door_listing = 9)]
    #[tokio::test]
    async fn only_the_doors_of_the_front_and_listing_are_served(
        #[case] change: fn(&mut FakeListing),
    ) {
        let mut other = FakeListing::weth_usdc(2);
        change(&mut other);

        let books = books(FakeNode::new(vec![FakeListing::weth_usdc(1), other])).await;

        assert_eq!(books.keys().collect::<Vec<_>>(), [&id(1).to_string()]);
    }

    /// A hook of a pool in the tests.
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

    /// A fill asks its pool's hooks what the door's quote does not: every safety hook, which may
    /// refuse or cap it, and a compliance hook of the full type whose mask screens a swap's
    /// caller or its recipient. So a listing whose pool has any of them is not quoted, and
    /// another listing of the front is.
    #[rstest]
    #[case::a_safety_hook(|listing: &mut FakeListing| listing.safety_hooks = vec![HOOK])]
    #[case::four_safety_hooks(|listing: &mut FakeListing| listing.safety_hooks = vec![HOOK; 4])]
    #[case::a_hook_screening_the_caller(|listing: &mut FakeListing| {
        listing.compliance = (HOOK, SWAP_CALLER, FULL);
    })]
    #[case::a_hook_screening_the_recipient(|listing: &mut FakeListing| {
        listing.compliance = (HOOK, SWAP_RECIPIENT, FULL);
    })]
    #[case::a_hook_screening_every_action(|listing: &mut FakeListing| {
        listing.compliance = (HOOK, 0x3f, FULL);
    })]
    #[tokio::test]
    async fn a_listing_whose_pool_has_a_hook_a_fill_asks_is_not_quoted(
        #[case] hook: fn(&mut FakeListing),
    ) {
        let mut hooked = FakeListing::weth_usdc(2);
        hook(&mut hooked);

        let books = books(FakeNode::new(vec![FakeListing::weth_usdc(1), hooked])).await;

        assert_eq!(books.keys().collect::<Vec<_>>(), [&id(1).to_string()]);
    }

    /// A pool of the current code version with no hook a swap asks is quoted: one with no hook,
    /// one whose full hook screens actions that are no swap, one whose hook is a list of
    /// depositors whatever its mask says, and one whose mask names a swap with no hook set.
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

    /// A pool of code version 1, 2 or 3 is quoted as before its hooks were read: such a pool
    /// has neither view, and what it answers to them is not read.
    #[rstest]
    #[case(1)]
    #[case(2)]
    #[case(3)]
    #[tokio::test]
    async fn a_listing_whose_pool_is_of_version_1_to_3_is_quoted(#[case] version: u32) {
        let mut listing = FakeListing::weth_usdc(1);
        listing.pool_code_version = Some(version);
        listing.pool_answers =
            vec![(PoolView::ComplianceConfig, None), (PoolView::SafetyHooks, None)];

        let books = books(FakeNode::new(vec![listing])).await;

        assert_eq!(books.keys().collect::<Vec<_>>(), [&id(1).to_string()]);
    }

    /// A pool of any other code version is not quoted, whatever its hook views answer: what a
    /// fill of it asks, and of which contract, is not known here. Another listing of the front
    /// is quoted.
    #[rstest]
    #[case(0)]
    #[case(4)]
    #[case(6)]
    #[case(u32::MAX)]
    #[tokio::test]
    async fn a_listing_whose_pool_is_of_an_unknown_version_is_not_quoted(#[case] version: u32) {
        let mut unknown = FakeListing::weth_usdc(2);
        unknown.pool_code_version = Some(version);

        let books = books(FakeNode::new(vec![FakeListing::weth_usdc(1), unknown])).await;

        assert_eq!(books.keys().collect::<Vec<_>>(), [&id(1).to_string()]);
    }

    /// A pool is quoted only where its code version and, on the current version, both its hook
    /// views answered whole and clean: a call that failed, an answer shorter or longer than the
    /// view's own, or one whose words are not the view's (an address, a mask or a type out of
    /// range, an array placed or counted otherwise) is no answer, and the listing is not quoted
    /// at that poll. It costs no other listing its quote, and never fails the poll.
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
    #[case::the_safety_hooks_failing(PoolView::SafetyHooks, None)]
    #[case::the_safety_hooks_empty(PoolView::SafetyHooks, Some(Vec::new()))]
    #[case::the_safety_hooks_short(PoolView::SafetyHooks, Some(answer(&[word(32)])))]
    #[case::the_safety_hooks_over_long(
        PoolView::SafetyHooks,
        Some(answer(&[word(32), word(0), word(0)]))
    )]
    #[case::the_safety_hooks_placed_elsewhere(
        PoolView::SafetyHooks,
        Some(answer(&[word(64), word(0), word(0)]))
    )]
    #[case::fewer_safety_hooks_than_counted(PoolView::SafetyHooks, Some(answer(&[word(32), word(1)])))]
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

    /// A pool's hooks are read at every poll, at the block its door's quotes are: a listing
    /// quoted at one poll is not at the next, once its pool's owner has set a hook, and is
    /// again once the hook is gone. The other listing is quoted at each.
    #[rstest]
    #[case::a_safety_hook(|listing: &mut FakeListing| listing.safety_hooks = vec![HOOK])]
    #[case::a_hook_screening_the_recipient(|listing: &mut FakeListing| {
        listing.compliance = (HOOK, SWAP_RECIPIENT, FULL);
    })]
    #[tokio::test]
    async fn a_hook_set_between_two_polls_ends_the_listings_quote(
        #[case] hook: fn(&mut FakeListing),
    ) {
        let node = FakeNode::new(vec![FakeListing::weth_usdc(1), FakeListing::weth_usdc(2)]);
        let now = node.timestamp * 1000;
        let node = Arc::new(std::sync::Mutex::new(node));
        let server = FakeNode::spawn_shared(Arc::clone(&node)).await;
        let source = source(&server.url(), book_config(), now);
        let (other, both) = (
            BTreeSet::from([id(1).to_string()]),
            BTreeSet::from([id(1).to_string(), id(2).to_string()]),
        );

        assert_eq!(quoted_by(&source).await, both);

        hook(&mut node.lock().unwrap().listings[1]);
        assert_eq!(quoted_by(&source).await, other);

        node.lock().unwrap().listings[1] = FakeListing::weth_usdc(2);
        assert_eq!(quoted_by(&source).await, both);
    }

    /// Three safety hooks of a pool in the tests, which [`approved_hooks`] approves.
    const HOOKS: [Address; 3] =
        [Address::repeat_byte(0x51), Address::repeat_byte(0x52), Address::repeat_byte(0x53)];

    /// [`HOOKS`], adding 10,000, 20,000 and 30,000 gas to a fill at the most.
    fn approved_hooks() -> [(Bytes, NonZeroU64); 3] {
        let [first, second, third] = HOOKS;
        [(first, 10_000), (second, 20_000), (third, 30_000)].map(hook_gas)
    }

    /// `hook` adding `gas` to a fill, as the builder takes it.
    fn hook_gas((hook, gas): (Address, u64)) -> (Bytes, NonZeroU64) {
        (bytes(hook), gas.try_into().unwrap())
    }

    /// Listing `id` on a pool of the current version with the safety hooks `hooks`.
    fn hooked(id: u32, hooks: &[Address]) -> FakeListing {
        FakeListing { safety_hooks: hooks.to_vec(), ..FakeListing::weth_usdc(id) }
    }

    /// A builder of the fake front on Base approving [`HOOKS`], which charges a pool of the
    /// current version by its class.
    fn hooks_builder(node_url: String) -> EfficientPropFeedBuilder {
        unnamed_builder(node_url)
            .class_gas([class_of(5)])
            .approved_safety_hooks(approved_hooks())
    }

    /// A pool of the current version with three safety hooks, none screening a swap, is left out
    /// with no setting and with either of the two it needs alone. It is quoted once its three
    /// hooks and its class's figure are named, charged that figure and the three hooks' on top.
    /// Its book's gas limit is sized from that sum, its refund and an empty receiver's write,
    /// with a quarter on top.
    #[tokio::test]
    async fn a_pool_of_three_safety_hooks_is_quoted_once_they_and_its_class_are_named() {
        let server = FakeNode::new(vec![hooked(1, &HOOKS)])
            .spawn()
            .await;
        let unnamed = || unnamed_builder(server.url());

        for short in [
            unnamed(),
            unnamed().class_gas([class_of(5)]),
            unnamed().approved_safety_hooks(approved_hooks()),
        ] {
            assert_eq!(quoted_by(&known_source(short)).await, ids([]));
        }

        let source = known_source(hooks_builder(server.url()));
        let books = source.fetch().await.unwrap().books;

        assert_eq!(ids_of(&books), ids([1]));
        assert_eq!(least_charges(state_of(&books, 1)), [160_000u64, 162_000].map(BigUint::from));
        let attributes = &books[&id(1).to_string()]
            .component
            .static_attributes;
        for (attribute, gas) in
            [(EXPECTED_GAS_ATTRIBUTE, 162_000u64), (GAS_LIMIT_ADDITION_ATTRIBUTE, 251_375)]
        {
            assert_eq!(
                attributes.get(attribute),
                Some(&Bytes::from(U256::from(gas).to_be_bytes_trimmed_vec())),
                "{attribute}"
            );
        }
    }

    /// Every safety hook a pool names must be approved: with one of three that is not, its
    /// listing is left out, its gas named or not. A listing named its own gas is charged that and
    /// nothing for its pool's hooks, and a hook a pool names twice is charged once.
    #[tokio::test]
    async fn a_listing_is_quoted_only_where_every_safety_hook_of_its_pool_is_approved() {
        let [first, second, _] = HOOKS;
        let node = FakeNode::new(vec![
            hooked(1, &[first, first]),
            hooked(2, &[first, second, HOOK]),
            hooked(3, &[first, second, HOOK]),
            hooked(4, &HOOKS),
        ]);
        let server = node.spawn().await;
        let builder = hooks_builder(server.url())
            .credit_listing(3, named_gas())
            .credit_listing(4, named_gas());

        let books = known_source(builder)
            .fetch()
            .await
            .unwrap()
            .books;

        assert_eq!(ids_of(&books), ids([1, 4]));
        assert_eq!(least_charges(state_of(&books, 1)), [110_000u64, 112_000].map(BigUint::from));
        assert_eq!(least_charges(state_of(&books, 4)), [95_825u64, 96_239].map(BigUint::from));
    }

    /// A compliance hook that screens a swap leaves a pool's listing out though every safety hook
    /// of the pool is approved, and the compliance hook with them.
    #[rstest]
    #[case::the_caller(SWAP_CALLER)]
    #[case::the_recipient(SWAP_RECIPIENT)]
    #[tokio::test]
    async fn a_hook_screening_swaps_is_refused_whatever_hooks_are_approved(#[case] mask: u8) {
        let mut screened = hooked(2, &HOOKS);
        screened.compliance = (HOOK, mask, FULL);
        let server = FakeNode::new(vec![hooked(1, &HOOKS), screened])
            .spawn()
            .await;
        let approved = approved_hooks()
            .into_iter()
            .chain([hook_gas((HOOK, 1))]);

        let source = known_source(hooks_builder(server.url()).approved_safety_hooks(approved));

        assert_eq!(quoted_by(&source).await, ids([1]));
    }

    /// With hooks approved, a pool is still quoted only where its `safetyHooks()` answers whole:
    /// a call that failed, fewer or more words than its count says, an array placed elsewhere or
    /// a hook that is no address leaves its listing out, and no other.
    #[rstest]
    #[case::failing(None)]
    #[case::empty(Some(Vec::new()))]
    #[case::fewer_than_counted(Some(answer(&[word(32), word(2), hook_word(0)])))]
    #[case::more_than_counted(Some(answer(&[word(32), word(1), hook_word(0), hook_word(1)])))]
    #[case::counted_past_any_answer(Some(answer(&[word(32), U256::MAX, hook_word(0)])))]
    #[case::placed_elsewhere(Some(answer(&[word(64), word(0), word(1), hook_word(0)])))]
    #[case::no_address(Some(answer(&[word(32), word(1), hook_word(0) | (word(1) << 160)])))]
    #[tokio::test]
    async fn an_approved_hook_is_read_only_from_a_whole_answer(#[case] answered: Option<Vec<u8>>) {
        let mut odd = hooked(2, &HOOKS);
        odd.pool_answers = vec![(PoolView::SafetyHooks, answered)];
        let server = FakeNode::new(vec![hooked(1, &HOOKS), odd])
            .spawn()
            .await;

        let source = known_source(hooks_builder(server.url()));

        assert_eq!(quoted_by(&source).await, ids([1]));
    }

    /// The word of the hook at `index` of [`HOOKS`], as a pool answers it.
    fn hook_word(index: usize) -> U256 {
        U256::from_be_slice(HOOKS[index].as_slice())
    }

    /// A pool's hooks are read at every poll though they are approved: a hook its owner adds
    /// that is not approved ends its listing's quote at the next poll, until it is gone.
    #[tokio::test]
    async fn a_hook_added_to_an_approved_pool_ends_the_listings_quote_at_the_next_poll() {
        let node = Arc::new(Mutex::new(FakeNode::new(vec![hooked(1, &HOOKS)])));
        let server = FakeNode::spawn_shared(Arc::clone(&node)).await;
        let source = known_source(hooks_builder(server.url()));

        assert_eq!(quoted_by(&source).await, ids([1]));

        node.lock().unwrap().listings[0]
            .safety_hooks
            .push(HOOK);
        assert_eq!(quoted_by(&source).await, ids([]));

        node.lock().unwrap().listings[0]
            .safety_hooks
            .pop();
        assert_eq!(quoted_by(&source).await, ids([1]));
    }

    /// The builder refuses an approved safety hook it cannot read or charge: the zero address, no
    /// address, one named twice and a figure over 8,000,000. A zero figure cannot be written.
    #[rstest]
    #[case::the_zero_address(vec![hook_gas((Address::ZERO, 1))], "zero address")]
    #[case::no_address(vec![(Bytes::from(vec![0x51; 19]), NonZeroU64::MIN)], "not an address")]
    #[case::named_twice(vec![hook_gas((HOOK, 1)), hook_gas((HOOK, 2))], "named twice")]
    #[case::over_the_most(vec![hook_gas((HOOK, 8_000_001))], "over 8,000,000")]
    fn the_builder_refuses_a_safety_hook_it_cannot_charge(
        #[case] hooks: Vec<(Bytes, NonZeroU64)>,
        #[case] reason: &str,
    ) {
        let builder = unnamed_builder("http://node".to_string()).approved_safety_hooks(hooks);

        assert_refused(builder, reason);
    }

    /// Listing `id` on a pool of version 6 with the safety hooks [`HOOKS`].
    fn version_6(id: u32) -> FakeListing {
        FakeListing { pool_code_version: Some(6), ..hooked(id, &HOOKS) }
    }

    /// The class gas figure of a pool of version 6's hook pair: 110,000 selling base and 112,000
    /// buying it.
    fn class_of_6() -> (u32, PairPlace, DirectionGas) {
        (6, PairPlace::HookPair, direction_gas(110_000, 112_000))
    }

    /// A pool of a later version is dark, its hooks approved and its listing's gas named, until
    /// the caller has its version read as 5 is. It is then quoted, charged its own version's
    /// class figure and its hooks' on top, and a pool of a version not named stays dark.
    #[tokio::test]
    async fn a_pool_of_a_later_version_is_quoted_once_it_is_read_as_5() {
        let other = FakeListing { pool_code_version: Some(7), ..version_6(3) };
        let server = FakeNode::new(vec![hooked(1, &HOOKS), version_6(2), other])
            .spawn()
            .await;
        let builder = || hooks_builder(server.url()).credit_listing(3, named_gas());

        let unnamed = builder().credit_listing(2, named_gas());
        assert_eq!(quoted_by(&known_source(unnamed)).await, ids([1]));

        let source = known_source(
            builder()
                .class_gas([class_of(5), class_of_6()])
                .pool_versions_read_as_5([6]),
        );
        let books = source.fetch().await.unwrap().books;

        assert_eq!(ids_of(&books), ids([1, 2]));
        assert_eq!(least_charges(state_of(&books, 2)), [170_000u64, 172_000].map(BigUint::from));
    }

    /// A pool of a version read as 5 is refused by version 5's rule: where a hook view does not
    /// answer whole, a compliance hook screens swaps or a safety hook is not approved.
    #[rstest]
    #[case::the_compliance_hook_failing(|pool: &mut FakeListing| {
        pool.pool_answers = vec![(PoolView::ComplianceConfig, None)];
    })]
    #[case::the_safety_hooks_failing(|pool: &mut FakeListing| {
        pool.pool_answers = vec![(PoolView::SafetyHooks, None)];
    })]
    #[case::the_safety_hooks_over_long(|pool: &mut FakeListing| {
        pool.pool_answers =
            vec![(PoolView::SafetyHooks, Some(answer(&[word(32), word(0), word(0)])))];
    })]
    #[case::a_hook_screening_swaps(|pool: &mut FakeListing| {
        pool.compliance = (HOOK, SWAP_CALLER, FULL);
    })]
    #[case::a_safety_hook_not_approved(|pool: &mut FakeListing| pool.safety_hooks.push(HOOK))]
    #[tokio::test]
    async fn a_pool_read_as_5_is_refused_as_version_5_is(#[case] change: fn(&mut FakeListing)) {
        let mut refused = version_6(2);
        change(&mut refused);
        let server = FakeNode::new(vec![version_6(1), refused])
            .spawn()
            .await;

        let source = known_source(
            hooks_builder(server.url())
                .class_gas([class_of_6()])
                .pool_versions_read_as_5([6]),
        );

        assert_eq!(quoted_by(&source).await, ids([1]));
    }

    /// The builder refuses to read as 5 a version it reads already, 0, and one named twice.
    #[rstest]
    #[case::version_0(vec![0])]
    #[case::version_1(vec![1])]
    #[case::version_2(vec![2])]
    #[case::version_3(vec![3])]
    #[case::version_5(vec![5])]
    #[case::named_twice(vec![6, 6])]
    fn the_builder_refuses_a_version_it_cannot_read_as_5(#[case] versions: Vec<u32>) {
        let builder = unnamed_builder("http://node".to_string()).pool_versions_read_as_5(versions);

        assert_refused(builder, "read as 5");
    }

    /// A credit listing on Base of credit mode 2, named no gas by the tests, on a pool of
    /// `lenders`. Its bid fills up to 0.1 WETH inside its pool's custody, all its door reports, and
    /// a larger input whole through the credit route, at 2,980: every size asked past custody pays
    /// more than the largest inside it.
    fn unnamed_credit(id: u32, lenders: Vec<FakeLender>) -> FakeListing {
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

    /// Credit gas of two custody figures and two route figures, each selling base then buying it,
    /// and of a dearest fill before refunds, none where it is 0.
    fn lender_gas(custody: (u64, u64), route: (u64, u64), most: u64) -> CreditGas {
        CreditGas {
            custody: direction_gas(custody.0, custody.1),
            route: Some(direction_gas(route.0, route.1)),
            most_before_refunds: NonZeroU64::new(most),
        }
    }

    /// What the tests name for a pool of version 5's lenders of kinds 0 and 2.
    fn lenders_gas() -> Vec<(u32, u8, CreditGas)> {
        vec![
            (5, 0, lender_gas((100_000, 102_000), (500_000, 520_000), 700_000)),
            (5, 2, lender_gas((104_000, 98_000), (510_000, 505_000), 900_000)),
        ]
    }

    /// What [`lenders_gas`] charges a listing its pool's custody alone fills: the least of its
    /// custody figures.
    fn custody_gas() -> CreditGas {
        CreditGas {
            custody: direction_gas(100_000, 98_000),
            route: None,
            most_before_refunds: None,
        }
    }

    /// A builder of the fake front on Base naming [`lenders_gas`] and no listing's gas.
    fn lenders_builder(node_url: String) -> EfficientPropFeedBuilder {
        unnamed_builder(node_url).class_credit_gas(lenders_gas())
    }

    /// The largest bid `state` quotes.
    fn most_sold(state: &EfficientPropState) -> U256 {
        let bid = state
            .side(SwapDirection::BaseToQuote)
            .points();
        bid[bid.len() - 1].0
    }

    /// What `books` charge the credit listing `listing`, and what its book adds to a gas limit. Its
    /// bid is held to quote the door's own answers, over the 0.1 WETH its pool's custody pays only
    /// where it is charged for its route, and its sizes to be charged their paths' figures.
    fn credit_charged(
        books: &HashMap<String, Book>,
        listing: &FakeListing,
    ) -> (CreditGas, Option<u64>) {
        let state = state_for(books, listing);
        let gas = state.credit.unwrap();
        for &(amount, output) in state
            .side(SwapDirection::BaseToQuote)
            .points()
        {
            assert_eq!(Some(output), listing.bid.quote(amount), "the door's own answer");
        }
        let most = most_sold(state);
        assert_eq!(most > U256::from(100_000_000_000_000_000u64), gas.route.is_some(), "{most}");
        // The largest custody size may empty the pool: charged less what that earns back.
        let most_gas = gas
            .route
            .map_or_else(|| gas.custody.sell_base.get() - 9_600, |route| route.sell_base.get());
        assert_eq!(
            charged(state, SwapDirection::BaseToQuote, most).unwrap(),
            BigUint::from(most_gas)
        );
        assert_eq!(
            least_charges(state),
            [gas.custody.sell_base, gas.custody.buy_base].map(|gas| BigUint::from(gas.get()))
        );
        let limit = books[&id(listing.id).to_string()]
            .component
            .static_attributes
            .get(GAS_LIMIT_ADDITION_ATTRIBUTE)
            .map(|limit| U256::from_be_slice(limit).to());
        (gas, limit)
    }

    /// A credit listing of its pool's hook pair named no gas is charged by the lenders to that
    /// pair, whichever of its tokens they lend: a custody fill the least figure of its pool's
    /// version, a routed one the least of its lenders', and its book's gas limit is sized from the
    /// dearest of theirs. Where the pair has no lender or one of a kind with no figure, or the pool
    /// counts more than eight, it is quoted what its pool's custody pays alone, and its book names
    /// no limit.
    #[rstest]
    #[case::one_lender(
        vec![FakeLender::of(0)],
        lender_gas((100_000, 98_000), (500_000, 520_000), 700_000),
        Some(899_000)
    )]
    #[case::one_lending_the_base(
        vec![FakeLender { tokens: (1, 0), kind: 0 }],
        lender_gas((100_000, 98_000), (500_000, 520_000), 700_000),
        Some(899_000)
    )]
    #[case::one_of_another_kind(
        vec![FakeLender::of(2)],
        lender_gas((100_000, 98_000), (510_000, 505_000), 900_000),
        Some(1_149_000)
    )]
    #[case::two_lenders(
        vec![FakeLender::of(0), FakeLender::of(2)],
        lender_gas((100_000, 98_000), (500_000, 505_000), 900_000),
        Some(1_149_000)
    )]
    #[case::one_beside_two_of_other_pairs(
        vec![
            FakeLender { tokens: (0, 2), kind: 3 },
            FakeLender::of(0),
            FakeLender { tokens: (2, 1), kind: 2 },
        ],
        lender_gas((100_000, 98_000), (500_000, 520_000), 700_000),
        Some(899_000)
    )]
    #[case::eight_lenders(
        vec![FakeLender::of(0); 8],
        lender_gas((100_000, 98_000), (500_000, 520_000), 700_000),
        Some(899_000)
    )]
    #[case::nine_lenders(vec![FakeLender::of(0); 9], custody_gas(), None)]
    #[case::no_lender(Vec::new(), custody_gas(), None)]
    #[case::one_of_another_pair_alone(
        vec![FakeLender { tokens: (0, 2), kind: 0 }],
        custody_gas(),
        None
    )]
    #[case::one_of_a_kind_with_no_figure(vec![FakeLender::of(3)], custody_gas(), None)]
    #[case::two_one_of_a_kind_with_no_figure(
        vec![FakeLender::of(0), FakeLender::of(3)],
        custody_gas(),
        None
    )]
    #[tokio::test]
    async fn an_unnamed_credit_listing_is_charged_by_its_pools_lenders(
        #[case] lenders: Vec<FakeLender>,
        #[case] gas: CreditGas,
        #[case] limit: Option<u64>,
        #[values(1, 2)] credit_mode: u8,
    ) {
        let listing = FakeListing { credit_mode, ..unnamed_credit(1, lenders) };
        let server = FakeNode::new(vec![listing.clone()])
            .spawn()
            .await;

        let books = known_source(lenders_builder(server.url()))
            .fetch()
            .await
            .unwrap()
            .books;

        assert_eq!(credit_charged(&books, &listing), (gas, limit));
    }

    /// A pool's lenders are known from whole answers alone. Where its count, or one it counts,
    /// fails, is shorter or longer than the view's own words or holds one out of its type's range,
    /// its credit listing is quoted what the pool's custody pays alone, at that path's figures,
    /// never at none.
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
        let mut listing = unnamed_credit(1, vec![FakeLender::of(0), FakeLender::of(2)]);
        listing.pool_answers = vec![(view, answered)];
        let server = FakeNode::new(vec![listing.clone()])
            .spawn()
            .await;

        let books = known_source(lenders_builder(server.url()))
            .fetch()
            .await
            .unwrap()
            .books;

        assert_eq!(credit_charged(&books, &listing), (custody_gas(), None));
    }

    /// A pool's answer to `venueInfo(uint8)` of a lender of kind 2 to its hook pair, bit `bit` of
    /// its word `word` set besides.
    fn stray_bit(word: usize, bit: usize) -> Vec<u8> {
        let mut words = FakeLender::of(2).words();
        words[word] |= U256::from(1u8) << bit;
        answer(&words)
    }

    /// A credit listing its pool's lenders cannot charge is left out until its own gas is named:
    /// one of credit mode 3, whose routed fills may touch no lender; one of an asset-module pair;
    /// one past its pool's hook pair, which the figures were measured on; and one on a pool of a
    /// version with no figure. Another listing's lenders charge it all the same.
    #[rstest]
    #[case::of_credit_mode_3(|listing: &mut FakeListing| listing.credit_mode = 3)]
    #[case::of_an_asset_module_pair(|listing: &mut FakeListing| listing.asset_module = true)]
    #[case::past_the_hook_pair(|listing: &mut FakeListing| {
        listing.quote_index = Some(2);
        listing.lenders = vec![FakeLender { tokens: (0, 2), kind: 0 }];
    })]
    #[case::of_the_hook_pairs_tokens_the_other_way(|listing: &mut FakeListing| {
        listing.base_index = 1;
    })]
    #[case::of_a_version_with_no_figure(|listing: &mut FakeListing| {
        listing.pool_code_version = Some(3);
    })]
    #[tokio::test]
    async fn a_credit_listing_its_pools_lenders_cannot_charge_needs_its_own_gas(
        #[case] change: fn(&mut FakeListing),
    ) {
        let mut other = unnamed_credit(2, vec![FakeLender::of(0)]);
        change(&mut other);
        let server = FakeNode::new(vec![unnamed_credit(1, vec![FakeLender::of(0)]), other])
            .spawn()
            .await;
        let builder = || lenders_builder(server.url());

        assert_eq!(quoted_by(&known_source(builder())).await, ids([1]));

        let named = builder().credit_listing(2, credit_gas());
        assert_eq!(quoted_by(&known_source(named)).await, ids([1, 2]));
    }

    /// A credit listing named its own gas is charged that, neither its lenders' figures nor its
    /// pool's hooks on top, and its pool is asked for no lender: its three views alone. One charged
    /// by its lenders takes its pool's hooks on top of its custody and route figures and of the
    /// fill its gas limit is sized from, its pool asked nine calls more.
    #[tokio::test]
    async fn a_credit_listings_own_gas_wins_and_its_pools_hooks_add_to_its_lenders_alone() {
        let on_hooks = |id| FakeListing {
            safety_hooks: HOOKS.to_vec(),
            ..unnamed_credit(id, vec![FakeLender::of(0)])
        };
        let (own, unnamed) = (on_hooks(1), on_hooks(2));
        let node = FakeNode::new(vec![own.clone(), unnamed.clone()]);
        let views = Arc::clone(&node.pool_views);
        let server = node.spawn().await;
        let builder = lenders_builder(server.url())
            .approved_safety_hooks(approved_hooks())
            .credit_listing(1, credit_gas());

        let books = known_source(builder)
            .fetch()
            .await
            .unwrap()
            .books;

        assert_eq!(credit_charged(&books, &own), (credit_gas(), None));
        assert_eq!(
            credit_charged(&books, &unnamed),
            (lender_gas((160_000, 158_000), (560_000, 580_000), 760_000), Some(974_000))
        );
        assert_eq!(views.load(Ordering::SeqCst), 3 + 3 + 9);
    }

    /// A credit listing charged by its lenders takes the routed sizes off one named its own gas on
    /// the same pool, as a second one so named does, and its own with them: the route of either may
    /// leave the pool owing what the other pays out. On a pool each, both are quoted their route.
    #[rstest]
    #[tokio::test]
    async fn an_unnamed_credit_listing_takes_the_routed_sizes_off_a_named_one_of_its_pool(
        #[values(false, true)] sharing: bool,
    ) {
        let named = unnamed_credit(1, vec![FakeLender::of(0)]);
        let mut unnamed = unnamed_credit(2, vec![FakeLender::of(0)]);
        if sharing {
            unnamed.pool = named.pool;
        }
        let server = FakeNode::new(vec![named.clone(), unnamed.clone()])
            .spawn()
            .await;
        let builder = lenders_builder(server.url()).credit_listing(1, credit_gas());

        let books = known_source(builder)
            .fetch()
            .await
            .unwrap()
            .books;

        for listing in [named, unnamed] {
            let most = most_sold(state_for(&books, &listing));
            assert_eq!(most > U256::from(100_000_000_000_000_000u64), !sharing, "{most}");
        }
    }

    /// A pool's lenders are read at every poll. Its credit listing's routed sizes are quoted at
    /// one, not at the next, the pool having taken a lender of a kind with no figure, and again
    /// once that lender is gone.
    #[tokio::test]
    async fn a_lender_added_between_two_polls_takes_its_listings_routed_sizes_off() {
        let listing = unnamed_credit(1, vec![FakeLender::of(0)]);
        let node = Arc::new(Mutex::new(FakeNode::new(vec![listing.clone()])));
        let server = FakeNode::spawn_shared(Arc::clone(&node)).await;
        let source = known_source(lenders_builder(server.url()));
        let routed = (lender_gas((100_000, 98_000), (500_000, 520_000), 700_000), Some(899_000));
        let poll = || async { credit_charged(&source.fetch().await.unwrap().books, &listing) };

        assert_eq!(poll().await, routed);

        node.lock().unwrap().listings[0]
            .lenders
            .push(FakeLender::of(3));
        assert_eq!(poll().await, (custody_gas(), None));

        node.lock().unwrap().listings[0]
            .lenders
            .pop();
        assert_eq!(poll().await, routed);
    }

    /// The builder refuses a lender's gas it cannot charge: of a pool version the feed does not
    /// read, of a lender named twice, over 8,000,000 in any figure, and with a dearest fill under
    /// its dearest charge and the least refund. A zero figure cannot be written at all
    /// ([`DirectionGas`] holds none).
    #[rstest]
    #[case::version_zero(vec![(0, 0, custody_gas())], "not one this feed reads")]
    #[case::version_4(vec![(4, 0, custody_gas())], "not one this feed reads")]
    #[case::version_6(vec![(6, 0, custody_gas())], "not one this feed reads")]
    #[case::named_twice(vec![(5, 0, custody_gas()), (5, 0, credit_gas())], "named twice")]
    #[case::custody_selling(vec![(5, 0, lender_gas((8_000_001, 1), (1, 1), 0))], "over 8,000,000")]
    #[case::custody_buying(vec![(5, 0, lender_gas((1, 8_000_001), (1, 1), 0))], "over 8,000,000")]
    #[case::route_selling(vec![(5, 0, lender_gas((1, 1), (8_000_001, 1), 0))], "over 8,000,000")]
    #[case::route_buying(vec![(5, 0, lender_gas((1, 1), (1, 8_000_001), 0))], "over 8,000,000")]
    #[case::the_dearest_fill(vec![(5, 0, lender_gas((1, 1), (1, 1), 8_000_001))], "over 8,000,000")]
    #[case::a_dearest_fill_under_its_route(
        vec![(5, 0, lender_gas((1, 1), (500_000, 520_000), 539_899))],
        "dearest charge"
    )]
    fn the_builder_refuses_a_lenders_gas_it_cannot_charge(
        #[case] figures: Vec<(u32, u8, CreditGas)>,
        #[case] reason: &str,
    ) {
        let builder = unnamed_builder("http://node".to_string()).class_credit_gas(figures);

        assert_refused(builder, reason);
    }

    /// The builder takes each lender's gas once a version, the least dearest fill a route can have,
    /// and one with no route's figures, which leaves its listings what their pools' custody pays.
    #[test]
    fn the_builder_takes_a_lenders_gas_at_its_bounds() {
        let least = lender_gas((1, 1), (500_000, 520_000), 539_900);
        let builder = unnamed_builder("http://node".to_string())
            .pool_versions_read_as_5([6])
            .class_credit_gas([(5, 0, least), (6, 0, least), (5, 2, custody_gas())]);

        assert!(builder.build_path().is_ok());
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

    /// A floor above zero that every listing with a value clears: the test cbBTC, sold at WETH's
    /// raw price, is worth millionths of a cent.
    fn least_floor() -> BookFeedConfig {
        BookFeedConfig { min_tvl_usd: 1e-9, ..book_config() }
    }

    /// A book is valued in USD through its quote token: USDC at par, cbBTC through a listing
    /// that sells it for USDC. One with no such listing has no value: it is published at a floor
    /// of zero, which asks for none, and left out at any above.
    #[tokio::test]
    async fn a_book_needs_a_usd_value_to_clear_the_floor() {
        let mut weth_cbbtc = FakeListing::weth_usdc(1);
        weth_cbbtc.quote = cbbtc_address();
        let alone = || FakeNode::new(vec![weth_cbbtc.clone()]);

        assert_eq!(books(alone()).await.len(), 1);
        assert!(fetch(alone(), least_floor())
            .await
            .unwrap()
            .is_empty());

        let mut cbbtc_usdc = FakeListing::weth_usdc(2);
        cbbtc_usdc.base = cbbtc_address();
        let priced = FakeNode::new(vec![weth_cbbtc.clone(), cbbtc_usdc]);
        assert_eq!(
            fetch(priced, least_floor())
                .await
                .unwrap()
                .len(),
            2
        );

        let mut config = book_config();
        config.min_tvl_usd = 1e12;
        let books = fetch(FakeNode::new(vec![FakeListing::weth_usdc(1)]), config)
            .await
            .unwrap();
        assert!(books.is_empty());
    }

    /// A listing that sells cbBTC for USDC values it with its ask where its bid fills nothing, so
    /// a maker who stops buying cbBTC does not take another listing's WETH/cbBTC book down.
    #[tokio::test]
    async fn a_book_is_valued_through_a_listing_that_quotes_one_side_only() {
        let mut weth_cbbtc = FakeListing::weth_usdc(1);
        weth_cbbtc.quote = cbbtc_address();
        let mut ask_only = FakeListing::weth_usdc(2);
        ask_only.base = cbbtc_address();
        ask_only.bid = FakeSide::closed();

        let books = fetch(FakeNode::new(vec![weth_cbbtc, ask_only]), least_floor())
            .await
            .unwrap();

        assert_eq!(books.len(), 2);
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
            let source = unpolled(&node.url(), cells([1]), [201]);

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
        let source = unpolled(&node.url(), cells([1, 2]), [3, 150]);
        after_polls(&source, 3).await;
        views.lock().unwrap().clear();

        let published = after_polls(&source, 1).await;

        assert_eq!(*views.lock().unwrap(), [3, 150]);
        assert_eq!(published, ids([3, 150]));
    }

    /// What a poll asks the front of its listings costs the same at ten reserved ids and at four
    /// thousand: with one approved desk and its one listing, eleven calls in one `eth_call`. The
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
        let source = unpolled(&node.url(), cells([1]), [reserved]);
        after_polls(&source, 3).await;
        let (before, requests) = (counts(), node.request_count());

        after_polls(&source, 1).await;

        let after = counts();
        assert_eq!([after[0] - before[0], after[1] - before[1]], [11, 1], "calls, `eth_call`s");
        assert_eq!(after[2] - before[2], 2, "storage words");
        assert_eq!(node.request_count() - requests, 2);
    }

    /// What a poll asks the front of its listings, each approved desk holding one: its own eight
    /// calls, one view a listing, its last desk id, and the slot words of at most eight desks. At
    /// three hundred desks that is seven `eth_call`s, still in one request; the poll's other is
    /// the implementation slot's second read, as no listing's token is the feed's.
    #[rstest]
    #[case::one(1, 11, 1)]
    #[case::eight(8, 25, 1)]
    #[case::three_hundred(300, 317, 7)]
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
        let source = unpolled(&node.url(), cells(1..=desks), 1..=desks);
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
        let source = unpolled(&server.url(), cells(1..=desks), 1..=desks + 1);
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
        let source = unpolled(&server.url(), cells([1, 2]), 1..=3);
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
        let source = unpolled(&node.url(), cells([1, 2]), [1]);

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
        let source = unpolled(&server.url(), cells([1, 2]), [1, 2]);
        assert_eq!(after_polls(&source, 3).await, ids([1, 2]));
        {
            let mut node = node.lock().unwrap();
            node.block += 1;
            node.listings[0] = stranger(1);
            node.left_slots = vec![(1, 0, 1)];
        }

        assert_eq!(after_polls(&source, 1).await, ids([2]));
        assert_eq!(
            source
                .last_block
                .load(Ordering::Relaxed),
            node.lock().unwrap().block
        );
    }

    /// A desk the list of approved desks names later has its listing served by the second poll
    /// after the one that reads the list so. A desk it drops has its own dropped by that poll.
    #[tokio::test]
    async fn a_desk_approved_later_is_served_and_one_dropped_is_not() {
        let node = FakeNode::new(vec![FakeListing::weth_usdc(1), FakeListing::weth_usdc(2)])
            .spawn()
            .await;
        let approved = Arc::new(Mutex::new(1));
        let listed = Arc::clone(&approved);
        let list = spawn_http_server(move |_| {
            let desk = desk_cell_with(*listed.lock().unwrap(), STORAGE_DESK_CODEHASH);
            let list = serde_json::json!({
                "chainId": Chain::Base.id(), "updatedAt": 1, "desks": [desk],
            });
            Some(("200 OK", list.to_string()))
        })
        .await;
        let mut source = [1, 2]
            .into_iter()
            .fold(
                EfficientPropFeedBuilder::new(book_config(), node.url(), deployment()),
                |builder, listing| builder.credit_listing(listing, named_gas()),
            )
            .with_approved_desks_url(list.url())
            .build_path()
            .unwrap()
            .source;
        source.clock = Arc::new(|| NODE_TIMESTAMP * 1000);
        let seconds = Arc::new(AtomicU64::new(NODE_TIMESTAMP));
        let now = Arc::clone(&seconds);
        source.reader.desks.clock = Arc::new(move || now.load(Ordering::Relaxed));
        assert_eq!(after_polls(&source, 3).await, ids([1]));

        *approved.lock().unwrap() = 2;
        seconds.fetch_add(READ_EVERY.as_secs(), Ordering::Relaxed);
        assert!(!after_polls(&source, 1)
            .await
            .contains(&id(1).to_string()));
        assert_eq!(after_polls(&source, 2).await, ids([2]));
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
    #[case::a_reverting_door_view(|node: &mut FakeNode| node.door_view_reverts = true, "doorView")]
    #[case::a_clock_mode_a_base_front_does_not_run(
        |node: &mut FakeNode| node.clock.mode = 3,
        "clock mode 3"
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

    /// A node still syncing answers the front's implementation slot with zero, at a block before
    /// the front was deployed: no upgrade writes a zero there, so polls fail and retry until the
    /// node has caught up.
    #[rstest]
    #[case::at_the_latest_block(|node: &mut FakeNode| node.implementation = Address::ZERO)]
    #[case::at_the_listings_block(
        |node: &mut FakeNode| node.pinned_implementation = Address::ZERO
    )]
    #[tokio::test]
    async fn a_front_naming_no_implementation_fails_only_the_poll(
        #[case] change: fn(&mut FakeNode),
    ) {
        let mut node = FakeNode::new(vec![FakeListing::weth_usdc(1)]);
        change(&mut node);

        let error = fetch(node, book_config())
            .await
            .unwrap_err();

        assert!(!error.is_fatal(), "{error}");
        assert!(
            error
                .to_string()
                .contains("names no implementation"),
            "{error}"
        );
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
    /// its start when the read is back) fails, and one ending at the timeout publishes.
    #[rstest]
    #[case::at_the_timeout(2_000, true)]
    #[case::past_it(2_001, false)]
    #[tokio::test]
    async fn a_poll_ending_too_late_for_its_books_to_be_served_fails(
        #[case] took_ms: u64,
        #[case] served: bool,
    ) {
        let node = FakeNode::new(vec![FakeListing::weth_usdc(1)]);
        let start = node.timestamp * 1000;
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
        replica.last_block = Arc::clone(&primary.last_block);

        let error = replica.fetch().await.unwrap_err();

        assert!(matches!(error, FeedError::Connection(_)), "{error}");
    }

    /// A new feed polls every 250 ms, which the caller may change.
    #[test]
    fn the_feed_polls_every_250_ms_by_default() {
        let builder =
            EfficientPropFeedBuilder::new(book_config(), "http://node".to_string(), deployment());
        assert_eq!(builder.feed_config.poll_interval, Duration::from_millis(250));

        let feed = builder
            .feed_config(HttpFeedConfig {
                poll_interval: Duration::from_secs(1),
                ..EfficientPropFeedBuilder::default_feed_config()
            })
            .build_path()
            .unwrap();

        assert_eq!(feed.feed_config.poll_interval, Duration::from_secs(1));
    }

    /// A poll reads the chain three times, each read one HTTP request for every 50 JSON-RPC
    /// requests it makes. Its second makes seven storage reads a listing and one of the
    /// implementation slot, beside a multicall for every 48 of its five calls a listing: 44 for
    /// six listings, 51 for seven, 87 for twelve and 101 for fourteen. Its first and third stay
    /// under 50 here.
    #[rstest]
    #[case::the_most_listings_in_three(6, 3)]
    #[case::one_listing_more(7, 4)]
    #[case::twelve_listings(12, 4)]
    #[case::past_a_hundred_in_one_read(14, 5)]
    #[tokio::test]
    async fn a_poll_reads_the_chain_in_three_reads_of_fifty_a_request(
        #[case] listings: u32,
        #[case] requests: usize,
    ) {
        let node = FakeNode::new(
            (1..=listings)
                .map(FakeListing::weth_usdc)
                .collect(),
        );
        let now = node.timestamp * 1000;
        let server = node.spawn().await;

        let books = source(&server.url(), book_config(), now)
            .fetch()
            .await
            .unwrap()
            .books;

        assert_eq!(books.len(), usize::try_from(listings).unwrap());
        assert_eq!(server.request_count(), requests);
    }

    #[rstest]
    #[case::another_chain(|builder: EfficientPropFeedBuilder| {
        let mut config = book_config();
        config.chain = Chain::Ethereum;
        EfficientPropFeedBuilder::new(config, builder.rpc_url, builder.deployment)
    })]
    #[case::a_chain_with_no_id(|builder: EfficientPropFeedBuilder| {
        let mut config = book_config();
        config.chain = chain_without_id();
        EfficientPropFeedBuilder::new(config, builder.rpc_url, builder.deployment)
    })]
    #[case::not_a_url(|builder: EfficientPropFeedBuilder| {
        EfficientPropFeedBuilder::new(builder.book_config, "node".into(), builder.deployment)
    })]
    #[case::an_empty_allow_list(|mut builder: EfficientPropFeedBuilder| {
        builder.deployment.implementations.clear();
        builder
    })]
    #[case::a_front_that_is_not_an_address(|mut builder: EfficientPropFeedBuilder| {
        builder.deployment.front = Bytes::from(vec![1u8; 4]);
        builder
    })]
    #[case::a_quote_layout_on_base(|mut builder: EfficientPropFeedBuilder| {
        builder.deployment.quote_layout = Some(QUOTE_LAYOUT_BUILDER.to_string());
        builder
    })]
    #[case::no_desk_code_hash(|mut builder: EfficientPropFeedBuilder| {
        builder.deployment.cell_codehash = None;
        builder
    })]
    #[case::a_desk_code_hash_not_32_bytes(|mut builder: EfficientPropFeedBuilder| {
        builder.deployment.cell_codehash = Some(Bytes::from(vec![1u8; 20]));
        builder
    })]
    #[case::the_fallback_router(EfficientPropFeedBuilder::with_fallback_router)]
    #[case::no_sizes(|builder: EfficientPropFeedBuilder| builder.rungs(0))]
    #[case::snapshots_never_withdrawn(|builder: EfficientPropFeedBuilder| {
        builder.feed_config(HttpFeedConfig {
            max_snapshot_age: None,
            ..EfficientPropFeedBuilder::default_feed_config()
        })
    })]
    #[case::too_many_sizes(|builder: EfficientPropFeedBuilder| builder.rungs(MAX_RUNGS + 1))]
    fn the_builder_refuses_what_it_cannot_run(
        #[case] change: fn(EfficientPropFeedBuilder) -> EfficientPropFeedBuilder,
    ) {
        let builder =
            EfficientPropFeedBuilder::new(book_config(), "http://node".to_string(), deployment());

        let error = change(builder)
            .build_path()
            .unwrap_err();

        assert!(matches!(error, FeedError::InvalidInput(_)), "{error}");
    }

    #[test]
    fn debug_output_omits_the_rpc_url() {
        let feed = EfficientPropFeedBuilder::new(
            book_config(),
            "https://base.example/secret_key".to_string(),
            deployment(),
        )
        .build_path()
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

        use tycho_common::simulation::errors::SimulationError;

        use super::*;
        use crate::{
            book::sim::SwapDirection,
            pamm::protocols::efficient_prop::{
                overrides::{MERGE_WINDOW, SLOT_SECS},
                state::{GasChain, CREDIT_GAS_TABLE},
                test_support::{
                    approved_desks, credit_gas, desk_cell, ethereum_deployment, left_out_of_a_poll,
                    named_gas, price_contract, quote_word, spawn_shared_state_server,
                    spawn_state_server, state_map, state_map_of, with_account, FakeAging, HashPins,
                    ETHEREUM_BLOCK, ETHEREUM_NEXT_TIME, ETHEREUM_SLOT, FENCE_NONE, HEAD_HASH,
                    IMPLEMENTATION, QUOTE_BASE, VECTOR_WORDS,
                },
            },
            protocol::models::ProtocolComponent,
            snapshot_feed::http::test_support::{
                spawn_http_server, MockHttpServer, MockRequest, MockResponse,
            },
        };

        /// The wall clock of the tests: six seconds before the next block.
        const NOW_MS: u64 = (ETHEREUM_NEXT_TIME - 6) * 1000;

        /// The next block's map: for the block after the fake node's latest, its quote contracts'
        /// entries.
        fn next_map(desks: &[(u32, bool)]) -> serde_json::Value {
            state_map(ETHEREUM_BLOCK + 1, ETHEREUM_SLOT, desks)
        }

        fn ethereum_config() -> BookFeedConfig {
            BookFeedConfig { chain: Chain::Ethereum, ..book_config() }
        }

        /// A source polling `node_url` on Ethereum, reading its maps from `state_urls`, its wall
        /// clock stopped at `now_ms`.
        fn ethereum_source(
            node_url: &str,
            state_urls: Vec<String>,
            now_ms: u64,
        ) -> EfficientPropBookSource {
            ethereum_source_of(node_url, state_urls, now_ms, ethereum_deployment())
        }

        /// As [`ethereum_source`], of the front `deployment` names. Its listings are sent direct,
        /// whose figures these tests check: the fallback router's default is checked on its own
        /// ([`an_ethereum_feed_sends_a_credit_listing_direct_and_the_rest_through_the_router`]).
        fn ethereum_source_of(
            node_url: &str,
            state_urls: Vec<String>,
            now_ms: u64,
            deployment: EfficientPropDeployment,
        ) -> EfficientPropBookSource {
            let source =
                EfficientPropFeedBuilder::new(ethereum_config(), node_url.to_string(), deployment)
                    .without_fallback_router()
                    .approved_price_sources([APPROVED_SOURCE])
                    .with_approved_desks(approved_desks())
                    .usd_quote_tokens(HashSet::from([bytes(usdc_address())]))
                    .state_urls(state_urls);
            // The fake listings trade test tokens, which no figure was measured for.
            let mut source = (1..=64)
                .fold(source, |builder, listing| builder.credit_listing(listing, named_gas()))
                .build()
                .unwrap()
                .source;
            source.clock = Arc::new(move || now_ms);
            known(&source);
            source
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
        /// door's own answers in that block, both ways, and each side quotes until that block's
        /// time less the landing allowance, a second on Ethereum by default. The node never reads
        /// BaseTime, and asks no door without the next block's number, time and state map (the
        /// fake node asserts both).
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
            let deadline = ETHEREUM_NEXT_TIME * 1000 + 1 - 1000;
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

        /// Through the fallback router, an Ethereum feed's default, every swap is charged that
        /// path's one figure, the least either of the router's branches costs less the
        /// estimator's own overhead: a listing of a pair no figure was measured for is served
        /// without its gas named.
        #[rstest]
        #[case::by_default(|builder| builder)]
        #[case::named(EfficientPropFeedBuilder::with_fallback_router)]
        #[tokio::test]
        async fn a_fallback_feed_charges_the_fallback_paths_gas(
            #[case] path: fn(EfficientPropFeedBuilder) -> EfficientPropFeedBuilder,
        ) {
            let listing = FakeListing { quote_index: Some(2), ..FakeListing::ethereum(1) };
            let node = FakeNode::ethereum(vec![listing.clone()])
                .spawn()
                .await;
            let state = spawn_state_server(next_map(&[(1, false)])).await;
            let builder =
                EfficientPropFeedBuilder::new(ethereum_config(), node.url(), ethereum_deployment())
                    .with_approved_desks(approved_desks())
                    .usd_quote_tokens(HashSet::from([bytes(usdc_address())]))
                    .state_urls([state.url()]);
            let mut source = path(builder).build().unwrap().source;
            source.clock = Arc::new(|| NOW_MS);
            known(&source);

            let books = source.fetch().await.unwrap().books;

            let book = books.values().next().unwrap();
            assert_eq!(book.component.protocol_system, "fallback:pamm:efficient_prop");
            let state = book
                .state
                .as_any()
                .downcast_ref::<EfficientPropState>()
                .unwrap();
            for (direction, token_in, token_out) in [
                (SwapDirection::BaseToQuote, weth(), usdc()),
                (SwapDirection::QuoteToBase, usdc(), weth()),
            ] {
                let (smallest, _) = state.side(direction).first().unwrap();
                let gas = state
                    .get_amount_out(
                        BigUint::from_bytes_be(&smallest.to_be_bytes::<32>()),
                        &token_in,
                        &token_out,
                    )
                    .unwrap()
                    .gas;
                assert_eq!(gas, BigUint::from(35_181u64));
            }
            // Beside that floor the book names neither what a fill at the door is expected to
            // cost nor what its call adds to a gas limit: the listing has no figure of its own to
            // state either from.
            let attributes = &book.component.static_attributes;
            assert!(!attributes.contains_key("expected_gas"));
            assert!(!attributes.contains_key("gas_limit_addition"));
        }

        /// A book sent direct names beside its swaps' charges what a fill its pool's custody pays
        /// is measured to cost, the dearer direction's figure, and what its call adds to a gas
        /// limit: that figure and the custody fill's refund of 19,900, or the dearest fill its gas
        /// names where that is more, then 19,200 for a receiver holding none of the output, and a
        /// quarter on top. A listing with a credit mode names no expected gas, and an addition only
        /// where its gas names the dearest fill measured on the listing: that fill, the 19,200 and
        /// a quarter on top. So does one sharing its pool, served its custody sizes alone: the
        /// front sends such a fill through the credit route where custody falls short at the fill,
        /// so the custody figures (160,877, and 249,972 for a limit) are not this book's.
        #[rstest]
        #[case::a_listing_in_no_credit_mode(
            FakeListing::ethereum(1),
            named_gas(),
            false,
            Some(96_239),
            Some(169_174)
        )]
        #[case::a_listing_in_no_credit_mode_naming_its_dearest_fill(
            FakeListing::ethereum(1),
            CreditGas { most_before_refunds: std::num::NonZeroU64::new(150_000), ..named_gas() },
            false,
            Some(96_239),
            Some(211_500)
        )]
        #[case::a_credit_listing_naming_four_figures(
            FakeListing::ethereum_credit(1),
            credit_gas(),
            false,
            None,
            None
        )]
        #[case::a_credit_listing_naming_its_dearest_fill(
            FakeListing::ethereum_credit(1),
            CreditGas { most_before_refunds: std::num::NonZeroU64::new(700_000), ..credit_gas() },
            false,
            None,
            Some(899_000)
        )]
        #[case::a_credit_listing_served_its_custody_alone_naming_four_figures(
            FakeListing::ethereum_credit(1),
            credit_gas(),
            true,
            None,
            None
        )]
        #[case::a_credit_listing_served_its_custody_alone_naming_its_dearest_fill(
            FakeListing::ethereum_credit(1),
            CreditGas { most_before_refunds: std::num::NonZeroU64::new(700_000), ..credit_gas() },
            true,
            None,
            Some(899_000)
        )]
        #[tokio::test]
        async fn a_book_names_its_expected_gas_and_its_gas_limit_addition(
            #[case] listing: FakeListing,
            #[case] gas: CreditGas,
            #[case] shares_its_pool: bool,
            #[case] expected_gas: Option<u64>,
            #[case] gas_limit_addition: Option<u64>,
        ) {
            // A second listing of the pair on the listing's pool cuts a credit listing to the
            // sizes its pool's custody fills.
            let sibling = FakeListing { pool: listing.pool, ..FakeListing::ethereum(2) };
            let (listings, desks, named) = if shares_its_pool {
                (
                    vec![listing.clone(), sibling],
                    vec![(1, false), (2, false)],
                    vec![(1, gas), (2, named_gas())],
                )
            } else {
                (vec![listing.clone()], vec![(1, false)], vec![(1, gas)])
            };
            let books = books_naming(listings, vec![next_map(&desks)], &named).await;

            let id = door_component_id(
                &bytes(listing.base),
                &bytes(listing.quote),
                &bytes(door_of(listing.id)),
            );
            let state = state_for(&books, &listing);
            let serves_a_routed_size = state.bid.routes() || state.ask.routes();
            assert_eq!(serves_a_routed_size, listing.credit_mode != 0 && !shares_its_pool);
            let attributes = &books[&id.to_string()]
                .component
                .static_attributes;
            let number = |number: u64| Bytes::from(U256::from(number).to_be_bytes_trimmed_vec());
            assert_eq!(attributes.get("expected_gas"), expected_gas.map(number).as_ref());
            assert_eq!(
                attributes.get("gas_limit_addition"),
                gas_limit_addition.map(number).as_ref()
            );
        }

        /// The books of two polls of listings 1 and 2, each with its update in the map, by a feed
        /// the builder was given `desks` and, where `list` is one, a desk list answering it.
        async fn books_approving(desks: Vec<Bytes>, list: Option<serde_json::Value>) -> Vec<Bytes> {
            let node = FakeNode::ethereum(vec![FakeListing::ethereum(1), FakeListing::ethereum(2)])
                .spawn()
                .await;
            let state = spawn_state_server(next_map(&[(1, false), (2, false)])).await;
            let mut builder =
                EfficientPropFeedBuilder::new(ethereum_config(), node.url(), ethereum_deployment())
                    .approved_price_sources([APPROVED_SOURCE])
                    .with_approved_desks(desks)
                    .credit_listing(1, named_gas())
                    .credit_listing(2, named_gas())
                    .usd_quote_tokens(HashSet::from([bytes(usdc_address())]))
                    .state_urls([state.url()]);
            let server = match list {
                Some(list) => {
                    Some(spawn_http_server(move |_| Some(("200 OK", list.to_string()))).await)
                }
                None => None,
            };
            if let Some(server) = &server {
                builder = builder.with_approved_desks_url(server.url());
            }
            let mut source = builder.build().unwrap().source;
            source.clock = Arc::new(|| NOW_MS);
            known(&source);
            let books = source.fetch().await.unwrap().books;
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

        /// A list from the desks URL rules in place of the builder's set, however long ago it
        /// last changed, and one for another chain leaves the builder's set ruling.
        #[tokio::test]
        async fn a_desk_list_rules_and_a_refused_one_falls_back() {
            let now = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_secs();
            let list = |chain: u64, updated_at: u64| {
                Some(serde_json::json!({
                    "chainId": chain, "updatedAt": updated_at, "desks": [desk_cell(2)],
                }))
            };
            let own = vec![bytes(desk_cell(1))];

            assert_eq!(books_approving(own.clone(), list(1, now)).await, [bytes(door_of(2))]);
            assert_eq!(
                books_approving(own.clone(), list(1, now - 86_400)).await,
                [bytes(door_of(2))]
            );
            assert_eq!(books_approving(own, list(8453, now)).await, [bytes(door_of(1))]);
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

        /// A front whose desk contract code hash is not the configured one ends the feed with
        /// nothing listed: no maker's quote could be placed.
        #[tokio::test]
        async fn a_front_of_another_desk_code_hash_ends_the_feed() {
            let mut node = FakeNode::ethereum(vec![FakeListing::ethereum(1)]);
            node.front_cell_codehash = B256::repeat_byte(0x99);

            let error = fetch_with(node, vec![next_map(&[(1, false)])], NOW_MS)
                .await
                .unwrap_err();

            assert!(error.is_fatal(), "{error}");
            assert!(
                error
                    .to_string()
                    .contains("desk contracts of code hash"),
                "{error}"
            );
        }

        /// A pinned door code hash holds the factory to it: a factory answering another ends the
        /// feed, the pinned one's is served, and a pin that is no hash does not build.
        #[tokio::test]
        async fn a_factory_of_another_door_code_hash_than_the_pinned_ends_the_feed() {
            let node = FakeNode::ethereum(vec![FakeListing::ethereum(1)])
                .spawn()
                .await;
            let state = spawn_state_server(next_map(&[(1, false)])).await;
            let source = |pinned: B256| {
                let mut source = ethereum_source(&node.url(), vec![state.url()], NOW_MS);
                source.reader.door_codehash = Some(pinned);
                source
            };

            let error = source(B256::repeat_byte(0x99))
                .fetch()
                .await
                .unwrap_err();
            let served =
                source(crate::pamm::protocols::efficient_prop::test_support::DOOR_CODEHASH)
                    .fetch()
                    .await
                    .unwrap();
            let unbuilt =
                EfficientPropFeedBuilder::new(ethereum_config(), node.url(), ethereum_deployment())
                    .state_urls([state.url()])
                    .with_door_code_hash(Bytes::from(vec![1u8; 31]))
                    .build()
                    .unwrap_err();

            assert!(error.is_fatal(), "{error}");
            assert!(
                error
                    .to_string()
                    .contains("doors of code hash"),
                "{error}"
            );
            assert_eq!(served.books.len(), 1);
            assert!(
                unbuilt
                    .to_string()
                    .contains("not a hash of 32 bytes"),
                "{unbuilt}"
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
                    ETHEREUM_NEXT_TIME * 1000 + 1 - 1000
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
        /// not carry, or the listing's fence is NONE, the side lives through the next block only.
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
            // The bid drifts 10 ppm a second: it quotes less in the block after.
            let listing = FakeListing {
                carry: listing_carries,
                fence,
                aging: FakeAging { bid_drift: 10, ..FakeAging::default() },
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
                last * 1000 + 1 - 1000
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

        /// A book on Ethereum of a pair no figure was measured for charges the gas named for its
        /// listing, not a class's.
        #[tokio::test]
        async fn a_book_on_ethereum_charges_its_gas() {
            let listing = FakeListing::ethereum(1);

            let books = ethereum_books(vec![listing.clone()], vec![next_map(&[(1, false)])]).await;

            let state = state_for(&books, &listing);
            assert_eq!(state.gas_chain, GasChain::Ethereum);
            let (smallest, _) = state
                .side(SwapDirection::BaseToQuote)
                .first()
                .unwrap();
            let gas = state
                .get_amount_out(
                    BigUint::from_bytes_be(&smallest.to_be_bytes::<32>()),
                    &weth(),
                    &usdc(),
                )
                .unwrap()
                .gas;
            assert_eq!(gas, BigUint::from(named_gas().custody.sell_base.get()));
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

        /// Everything the feed and the HTTP client log, at every level, on this test's thread.
        #[derive(Clone, Default)]
        struct Logs(Arc<std::sync::Mutex<Vec<u8>>>);

        impl std::io::Write for Logs {
            fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
                self.0
                    .lock()
                    .map_err(|e| std::io::Error::other(e.to_string()))?
                    .extend_from_slice(buf);
                Ok(buf.len())
            }

            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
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
            let source = unpolled(&node.url(), desks, [1]);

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

        /// Base builds through the public build with its desks approved and no state URL.
        #[test]
        fn the_build_serves_base() {
            assert_eq!(book_config().chain, Chain::Base);

            let built = EfficientPropFeedBuilder::new(
                book_config(),
                "http://node".to_string(),
                deployment(),
            )
            .with_approved_desks(approved_storage_desks())
            .credit_listing(1, credit_gas())
            .build();

            assert!(built.is_ok());
        }

        /// On Ethereum and BNB Chain the feed needs a state URL that is one; on storage chains
        /// (Base, Arbitrum, Robinhood) none is taken; other chains are refused.
        #[rstest]
        #[case::ethereum_without_a_state_url(Chain::Ethereum, &[])]
        #[case::ethereum_with_a_state_url_that_is_not_one(Chain::Ethereum, &["state"])]
        #[case::base_with_a_state_url(Chain::Base, &["https://state"])]
        #[case::arbitrum_with_a_state_url(Chain::Arbitrum, &["https://state"])]
        #[case::robinhood_with_a_state_url(Chain::Robinhood, &["https://state"])]
        #[case::another_chain(Chain::Polygon, &["https://state"])]
        fn the_builder_refuses_a_chain_and_state_urls_that_do_not_fit(
            #[case] chain: Chain,
            #[case] urls: &[&str],
        ) {
            let config = BookFeedConfig { chain, ..book_config() };

            let error = EfficientPropFeedBuilder::new(
                config,
                "http://node".to_string(),
                ethereum_deployment(),
            )
            .state_urls(urls.iter().map(ToString::to_string))
            .build_path()
            .unwrap_err();

            assert!(matches!(error, FeedError::InvalidInput(_)), "{error}");
        }

        /// The desk contract code hash places each maker's desk contract on every chain, and each
        /// maker's quote on Ethereum and BNB Chain, so it is required and must be 32 bytes. On
        /// Ethereum and BNB Chain it must be the builder desks': a front of another build, the one
        /// deployed before among them, is refused by name, never read in a layout it is not in. On
        /// Base, Arbitrum and Robinhood it is the deployment's own setting, and only zero, a hash
        /// left unset, is refused. The doors' code hash is no setting at all.
        #[rstest]
        #[case::ethereum_without_it(Chain::Ethereum, None, "needs the desk contract code hash")]
        #[case::ethereum_not_32_bytes(Chain::Ethereum, Some(vec![1u8; 20]), "not 32 bytes")]
        #[case::ethereum_another_build(
            Chain::Ethereum,
            Some(
                alloy::primitives::hex::decode(
                    "b4f7512e65eee793ac5939d62b8383d8544eb1ca850c276fd706e97a0b7938de"
                )
                .unwrap()
            ),
            "not a desk code hash this integration reads"
        )]
        #[case::ethereum_storage_desk_hash(
            Chain::Ethereum,
            Some(STORAGE_DESK_CODEHASH.to_vec()),
            "not a desk code hash this integration reads"
        )]
        #[case::ethereum_zero(
            Chain::Ethereum,
            Some(vec![0; 32]),
            "not a desk code hash this integration reads"
        )]
        #[case::bnb_without_it(Chain::Bsc, None, "needs the desk contract code hash")]
        #[case::bnb_another_build(
            Chain::Bsc,
            Some(vec![0xcc; 32]),
            "not a desk code hash this integration reads"
        )]
        #[case::bnb_storage_desk_hash(
            Chain::Bsc,
            Some(STORAGE_DESK_CODEHASH.to_vec()),
            "not a desk code hash this integration reads"
        )]
        #[case::bnb_zero(
            Chain::Bsc,
            Some(vec![0; 32]),
            "not a desk code hash this integration reads"
        )]
        #[case::base_without_it(Chain::Base, None, "needs the desk contract code hash")]
        #[case::base_not_32_bytes(Chain::Base, Some(vec![1u8; 20]), "not 32 bytes")]
        #[case::base_zero(Chain::Base, Some(vec![0; 32]), "desk contract code hash is zero")]
        #[case::arbitrum_without_it(Chain::Arbitrum, None, "needs the desk contract code hash")]
        #[case::arbitrum_not_32_bytes(Chain::Arbitrum, Some(vec![1u8; 20]), "not 32 bytes")]
        #[case::arbitrum_zero(
            Chain::Arbitrum,
            Some(vec![0; 32]),
            "desk contract code hash is zero"
        )]
        #[case::robinhood_without_it(Chain::Robinhood, None, "needs the desk contract code hash")]
        #[case::robinhood_not_32_bytes(Chain::Robinhood, Some(vec![1u8; 20]), "not 32 bytes")]
        #[case::robinhood_zero(
            Chain::Robinhood,
            Some(vec![0; 32]),
            "desk contract code hash is zero"
        )]
        fn the_builder_needs_the_desk_code_hash(
            #[case] chain: Chain,
            #[case] cell_codehash: Option<Vec<u8>>,
            #[case] reason: &str,
        ) {
            let config = BookFeedConfig { chain, ..book_config() };
            let mut deployment = ethereum_deployment();
            deployment.cell_codehash = cell_codehash.map(Bytes::from);
            let storage_chain = matches!(chain, Chain::Base | Chain::Arbitrum | Chain::Robinhood);
            if storage_chain {
                // Storage chains read no quote contract: only the layout setting, which they
                // refuse, differs.
                deployment.quote_layout = None;
            }

            let error =
                EfficientPropFeedBuilder::new(config, "http://node".to_string(), deployment)
                    .state_urls(
                        ["https://state".to_string()]
                            .into_iter()
                            .filter(|_| !storage_chain),
                    )
                    .build_path()
                    .unwrap_err();

            assert!(
                matches!(&error, FeedError::InvalidInput(message) if message.contains(reason)),
                "{error}"
            );
        }

        /// On Base, Arbitrum and Robinhood a deployment names its front's own desk contract code
        /// hash: any 32 bytes but zero build, the builder desks' hash among them.
        #[rstest]
        #[case::base_another(Chain::Base, B256::repeat_byte(0xcc))]
        #[case::base_builder_desk_hash(Chain::Base, BUILDER_DESK_CODEHASH)]
        #[case::arbitrum_another(Chain::Arbitrum, B256::repeat_byte(0xcc))]
        #[case::arbitrum_builder_desk_hash(Chain::Arbitrum, BUILDER_DESK_CODEHASH)]
        #[case::robinhood_another(Chain::Robinhood, B256::repeat_byte(0xcc))]
        #[case::robinhood_builder_desk_hash(Chain::Robinhood, BUILDER_DESK_CODEHASH)]
        fn a_storage_chain_builds_with_the_desk_code_hash_its_deployment_names(
            #[case] chain: Chain,
            #[case] cell_codehash: B256,
        ) {
            let config = BookFeedConfig { chain, ..book_config() };
            let mut named = deployment();
            named.cell_codehash = Some(bytes32(cell_codehash));

            let built = EfficientPropFeedBuilder::new(config, "http://node".to_string(), named)
                .build_path();

            assert!(built.is_ok(), "{:?}", built.err());
        }

        /// The quote contract's layout is read only on Ethereum and BNB Chain, where the per-desk
        /// rule runs: it is required there and must be "builder"; on Base, Arbitrum and Robinhood,
        /// whose storage-lane path samples the doors and reads no quote contract, it is refused if
        /// set.
        #[rstest]
        #[case::ethereum_without_it(Chain::Ethereum, None, "is not one this integration reads")]
        #[case::ethereum_another_layout(
            Chain::Ethereum,
            Some("storage"),
            "is not one this integration reads"
        )]
        #[case::ethereum_empty(Chain::Ethereum, Some(""), "is not one this integration reads")]
        #[case::base_with_builder(Chain::Base, Some("builder"), "reads no quote contract")]
        #[case::base_with_another(Chain::Base, Some("storage"), "reads no quote contract")]
        #[case::arbitrum_with_builder(Chain::Arbitrum, Some("builder"), "reads no quote contract")]
        #[case::robinhood_with_builder(
            Chain::Robinhood,
            Some("builder"),
            "reads no quote contract"
        )]
        fn the_builder_reads_a_quote_layout_on_ethereum_only(
            #[case] chain: Chain,
            #[case] layout: Option<&str>,
            #[case] reason: &str,
        ) {
            let config = BookFeedConfig { chain, ..book_config() };
            let mut deployment = ethereum_deployment();
            deployment.quote_layout = layout.map(str::to_string);
            let storage_chain = matches!(chain, Chain::Base | Chain::Arbitrum | Chain::Robinhood);
            if storage_chain {
                deployment.cell_codehash = None;
            }

            let error =
                EfficientPropFeedBuilder::new(config, "http://node".to_string(), deployment)
                    .state_urls(
                        ["https://state".to_string()]
                            .into_iter()
                            .filter(|_| !storage_chain),
                    )
                    .build_path()
                    .unwrap_err();

            assert!(
                matches!(&error, FeedError::InvalidInput(message) if message.contains(reason)),
                "{error}"
            );
        }

        /// A credit listing is named once, and only of an id the front hands out, on every
        /// supported chain. A zero gas figure cannot be written at all ([`DirectionGas`] holds
        /// none).
        ///
        /// [`DirectionGas`]: crate::pamm::protocols::efficient_prop::DirectionGas
        #[rstest]
        #[case::named_twice_on_base(Chain::Base, &[1, 1], "named twice")]
        #[case::past_the_last_id_on_base(Chain::Base, &[MAX_LISTING + 1], "not an id")]
        #[case::named_twice_on_arbitrum(Chain::Arbitrum, &[1, 1], "named twice")]
        #[case::named_twice_on_robinhood(Chain::Robinhood, &[1, 1], "named twice")]
        #[case::named_twice(Chain::Ethereum, &[1, 1], "named twice")]
        #[case::listing_zero(Chain::Ethereum, &[0], "not an id")]
        #[case::past_the_last_id(Chain::Ethereum, &[MAX_LISTING + 1], "not an id")]
        fn the_builder_refuses_a_credit_listing_it_cannot_serve(
            #[case] chain: Chain,
            #[case] listings: &[u32],
            #[case] reason: &str,
        ) {
            let storage_chain = matches!(chain, Chain::Base | Chain::Arbitrum | Chain::Robinhood);
            let (deployment, urls) = if storage_chain {
                (storage_deployment(), Vec::new())
            } else {
                (ethereum_deployment(), vec!["https://state".to_string()])
            };
            let builder = listings.iter().fold(
                EfficientPropFeedBuilder::new(
                    BookFeedConfig { chain, ..book_config() },
                    "http://node".to_string(),
                    deployment,
                ),
                |builder, &listing| builder.credit_listing(listing, credit_gas()),
            );

            let error = builder
                .state_urls(urls)
                .build_path()
                .unwrap_err();

            assert!(
                matches!(&error, FeedError::InvalidInput(message) if message.contains(reason)),
                "{error}"
            );
        }

        /// On Ethereum every listing settles through the fallback router unless the builder is
        /// told otherwise, and a listing with a credit mode is sent direct whatever it is told:
        /// the router's quote of its door would run its route once more, which the gas named for
        /// it does not count. Each book carries its path's protocol system, in its id too, and
        /// each swap is charged its path's figure: the router's cheaper branch, else the gas
        /// named for the listing.
        #[rstest]
        #[case::by_default(|builder| builder, true)]
        #[case::with_the_router(EfficientPropFeedBuilder::with_fallback_router, true)]
        #[case::without_it(EfficientPropFeedBuilder::without_fallback_router, false)]
        #[tokio::test]
        async fn an_ethereum_feed_sends_a_credit_listing_direct_and_the_rest_through_the_router(
            #[case] path: fn(EfficientPropFeedBuilder) -> EfficientPropFeedBuilder,
            #[case] through_the_router: bool,
        ) {
            let listings = vec![FakeListing::ethereum(1), FakeListing::ethereum_credit(2)];
            let node = FakeNode::ethereum(listings.clone())
                .spawn()
                .await;
            let state = spawn_state_server(next_map(&[(1, false), (2, false)])).await;
            let builder =
                EfficientPropFeedBuilder::new(ethereum_config(), node.url(), ethereum_deployment())
                    .with_approved_desks(approved_desks())
                    .credit_listing(1, named_gas())
                    .credit_listing(2, credit_gas())
                    .usd_quote_tokens(HashSet::from([bytes(usdc_address())]))
                    .state_urls([state.url()]);
            let mut source = path(builder).build().unwrap().source;
            source.clock = Arc::new(|| NOW_MS);
            known(&source);

            let books = source.fetch().await.unwrap().books;

            assert_eq!(books.len(), 2);
            for listing in &listings {
                let direct = listing.credit_mode != 0 || !through_the_router;
                let system = if direct { PROTOCOL_SYSTEM } else { FALLBACK_PROTOCOL_SYSTEM };
                let id = component_id(
                    system,
                    &bytes(listing.base),
                    &bytes(listing.quote),
                    &bytes(door_of(listing.id)),
                );
                let book = books
                    .get(&id.to_string())
                    .unwrap_or_else(|| {
                        panic!("listing {} is not published as {system}", listing.id)
                    });
                assert_eq!(book.component.protocol_system, system);
                let state = book
                    .state
                    .as_any()
                    .downcast_ref::<EfficientPropState>()
                    .unwrap();
                assert_eq!(state.through_fallback, !direct);
                // The smallest ask, inside custody: the router's figure less its overhead, else
                // the named gas buying base (96,239 the listing in no credit mode, 158,340 the
                // credit listing).
                let ask = samples(state, SwapDirection::QuoteToBase);
                let gas = match (direct, listing.credit_mode) {
                    (false, _) => 35_181u64,
                    (true, 0) => 96_239,
                    (true, _) => 158_340,
                };
                assert_eq!(
                    charged(state, SwapDirection::QuoteToBase, ask[0].0).unwrap(),
                    BigUint::from(gas),
                    "listing {}",
                    listing.id
                );
            }
        }

        /// The books one poll of an Ethereum node of `listings` publishes, its maps from
        /// `maps`, serving the credit listings `credit` at [`credit_gas`].
        /// The books one poll publishes with `credit` named at [`credit_gas`] and every listing
        /// in no credit mode at [`named_gas`]: the fake listings trade test tokens, which no
        /// figure was measured for.
        async fn credit_books(
            listings: Vec<FakeListing>,
            maps: Vec<serde_json::Value>,
            credit: &[u32],
        ) -> HashMap<String, Book> {
            let named: Vec<_> = credit
                .iter()
                .map(|&listing| (listing, credit_gas()))
                .chain(
                    listings
                        .iter()
                        .filter(|listing| listing.credit_mode == 0 && !credit.contains(&listing.id))
                        .map(|listing| (listing.id, named_gas())),
                )
                .collect();
            books_naming(listings, maps, &named).await
        }

        /// The books one poll publishes with each of `named` configured with its gas, every
        /// listing sent direct.
        async fn books_naming(
            listings: Vec<FakeListing>,
            maps: Vec<serde_json::Value>,
            named: &[(u32, CreditGas)],
        ) -> HashMap<String, Book> {
            books_at_floor(0.0, listings, maps, named).await
        }

        /// As [`books_naming`], of the books worth `min_tvl_usd` and over.
        async fn books_at_floor(
            min_tvl_usd: f64,
            listings: Vec<FakeListing>,
            maps: Vec<serde_json::Value>,
            named: &[(u32, CreditGas)],
        ) -> HashMap<String, Book> {
            let config = BookFeedConfig { min_tvl_usd, ..ethereum_config() };
            let node = FakeNode::ethereum(listings)
                .spawn()
                .await;
            let mut servers = Vec::new();
            for map in maps {
                servers.push(spawn_state_server(map).await);
            }
            let builder = named.iter().fold(
                EfficientPropFeedBuilder::new(config, node.url(), ethereum_deployment())
                    .without_fallback_router(),
                |builder, &(listing, gas)| builder.credit_listing(listing, gas),
            );
            let mut source = builder
                .with_approved_desks(approved_desks())
                .usd_quote_tokens(HashSet::from([bytes(usdc_address())]))
                .state_urls(
                    servers
                        .iter()
                        .map(|server| server.url()),
                )
                .build()
                .unwrap()
                .source;
            source.clock = Arc::new(|| NOW_MS);
            known(&source);
            let snapshot = source.fetch().await.unwrap();
            Arc::try_unwrap(snapshot.books).unwrap()
        }

        /// The least bid the credit listing's route fills: 0.1 WETH and over.
        fn credit_prefix() -> U256 {
            U256::from(100_000_000_000_000_000u64)
        }

        /// The gas a state charges a swap of `amount` in `direction`, or its refusal.
        fn charged(
            state: &EfficientPropState,
            direction: SwapDirection,
            amount: U256,
        ) -> Result<BigUint, SimulationError> {
            let (token_in, token_out) = match direction {
                SwapDirection::BaseToQuote => (weth(), usdc()),
                SwapDirection::QuoteToBase => (usdc(), weth()),
            };
            state
                .get_amount_out(
                    BigUint::from_bytes_be(&amount.to_be_bytes::<32>()),
                    &token_in,
                    &token_out,
                )
                .map(|result| result.gas)
        }

        /// A credit listing named with its gas is served on Ethereum: its bid quotes the door's
        /// own answers in the next block, the sizes inside custody and those its credit route
        /// fills alike, each charged its path's configured gas, and nothing between the largest
        /// custody size and the smallest routed one; its ask, all inside custody, the custody
        /// figure buying base. The front's plan is asked beside each quote (the fake front
        /// asserts it is asked at no tip, with the door as the taker).
        #[tokio::test]
        async fn a_named_credit_listing_is_served_with_its_route_and_its_gas() {
            let listing = FakeListing::ethereum_credit(1);

            let books =
                credit_books(vec![listing.clone()], vec![next_map(&[(1, false)])], &[1]).await;

            let state = state_for(&books, &listing);
            assert_eq!(state.credit, Some(credit_gas()));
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
            if custody.len() > 1 {
                assert_eq!(bid_gas(custody[0].0).unwrap(), BigUint::from(160_877u64));
            }
            // The largest custody size may empty the pool: charged less what that earns back.
            assert_eq!(bid_gas(custody_most).unwrap(), BigUint::from(151_277u64));
            assert_eq!(bid_gas(route_least).unwrap(), BigUint::from(610_501u64));
            assert_eq!(bid_gas(bid.last().unwrap().0).unwrap(), BigUint::from(610_501u64));
            let across = bid_gas(custody_most + U256::from(1u8)).unwrap_err();
            let SimulationError::InvalidInput(_, Some(partial)) = across else {
                panic!("expected the custody's fill handed back, got {across}");
            };
            // 100 parts per million under the custody's most, so none of the refund it may earn.
            let (handed_back, _) = state
                .side(SwapDirection::BaseToQuote)
                .quote(custody_most - custody_most.div_ceil(U256::from(10_000u64)))
                .unwrap();
            assert!(handed_back < custody.last().unwrap().1);
            assert_eq!(partial.amount, BigUint::from_bytes_be(&handed_back.to_be_bytes::<32>()));
            assert_eq!(partial.gas, BigUint::from(160_877u64), "a custody fill's gas");
            let ask = samples(state, SwapDirection::QuoteToBase);
            assert_eq!(ask, door_quotes(&listing, &ask, false, ETHEREUM_NEXT_TIME));
            assert_eq!(
                charged(state, SwapDirection::QuoteToBase, ask[0].0).unwrap(),
                BigUint::from(158_340u64)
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

            let books =
                credit_books(vec![listing.clone()], vec![next_map(&[(1, false)])], &[1]).await;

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
                    BigUint::from(610_501u64)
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

            let books =
                credit_books(vec![listing.clone()], vec![next_map(&[(1, false)])], &[1]).await;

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
            // The largest custody size, charged less what emptying the pool earns back.
            assert_eq!(ask_gas(custody), BigUint::from(148_740u64));
            assert_eq!(ask_gas(custody + step), BigUint::from(187_000u64));
            assert_eq!(ask_gas(most), BigUint::from(187_000u64));
        }

        /// A credit listing's ask is served past its custody only in a state where its route
        /// fills there. The first pool's route on this side repays what the pool owes: while it
        /// owes nothing the door refuses every size above the custody's most (`NotEnoughDepth`
        /// in the fill, as measured on a fork of the deployed build), so the side is its custody
        /// sizes alone, each charged the custody's gas, and nothing is quoted above them.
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

            let books =
                credit_books(vec![listing.clone()], vec![next_map(&[(1, false)])], &[1]).await;

            let state = state_for(&books, &listing);
            let ask = samples(state, SwapDirection::QuoteToBase);
            assert_eq!(ask, door_quotes(&listing, &ask, false, ETHEREUM_NEXT_TIME));
            assert_eq!(ask.last().map(|&(amount, _)| amount), Some(custody));
            for &(amount, _) in &ask[..ask.len() - 1] {
                assert_eq!(
                    charged(state, SwapDirection::QuoteToBase, amount).unwrap(),
                    BigUint::from(158_340u64)
                );
            }
            assert!(charged(state, SwapDirection::QuoteToBase, custody + U256::from(1u8)).is_err());
        }

        /// A credit listing named with no route figures, on a pool of its own, is served the sizes
        /// the front's plan pays from its pool's balance, each the door's own answer at the
        /// custody's gas, and nothing above them. Its book names the gas limit of the dearest fill
        /// measured on it, and none where none is named.
        #[rstest]
        #[case::no_dearest_fill(None, None)]
        #[case::its_dearest_fill_named(Some(180_777), Some(249_972))]
        #[tokio::test]
        async fn a_credit_listing_with_no_route_figures_is_served_its_custody_alone(
            #[case] most_before_refunds: Option<u64>,
            #[case] gas_limit_addition: Option<u64>,
        ) {
            let listing = FakeListing::ethereum_credit(1);
            let gas = CreditGas {
                route: None,
                most_before_refunds: most_before_refunds.and_then(std::num::NonZeroU64::new),
                ..credit_gas()
            };

            let books =
                books_naming(vec![listing.clone()], vec![next_map(&[(1, false)])], &[(1, gas)])
                    .await;

            let state = state_for(&books, &listing);
            assert_eq!(state.credit, Some(gas));
            let bid = samples(state, SwapDirection::BaseToQuote);
            assert!(!bid.is_empty());
            assert!(
                bid.iter()
                    .all(|&(amount, _)| amount <= credit_prefix()),
                "{bid:?}"
            );
            assert_eq!(bid, door_quotes(&listing, &bid, true, ETHEREUM_NEXT_TIME));
            for &(amount, _) in &bid[..bid.len() - 1] {
                assert_eq!(
                    charged(state, SwapDirection::BaseToQuote, amount).unwrap(),
                    BigUint::from(160_877u64)
                );
            }
            let above = credit_prefix() + U256::from(1u8);
            assert!(charged(state, SwapDirection::BaseToQuote, above).is_err());
            let ask = samples(state, SwapDirection::QuoteToBase);
            assert!(!ask.is_empty());
            assert_eq!(ask, door_quotes(&listing, &ask, false, ETHEREUM_NEXT_TIME));
            let attributes = &books
                .values()
                .next()
                .unwrap()
                .component
                .static_attributes;
            assert_eq!(
                attributes.get("gas_limit_addition"),
                gas_limit_addition
                    .map(|gas| Bytes::from(U256::from(gas).to_be_bytes_trimmed_vec()))
                    .as_ref()
            );
        }

        /// A side whose pool holds none of what it pays routes at every size, whether its door
        /// reports nothing fillable or the whole of what its route reaches. With no route figures
        /// it quotes nothing, and the listing is served its other side alone.
        #[rstest]
        #[case::its_door_reports_nothing_fillable(Some(U256::ZERO))]
        #[case::its_door_reports_what_its_route_reaches(None)]
        #[tokio::test]
        async fn a_side_its_pool_cannot_pay_quotes_nothing_with_no_route_figures(
            #[case] custody_most: Option<U256>,
        ) {
            let bid = FakeSide {
                credit_route: Some((U256::ZERO, U256::from(2_700_000_000u64))),
                custody_most,
                ..FakeSide::weth_bid()
            };
            let listing = FakeListing { bid, ..FakeListing::ethereum_credit(1) };
            let gas = CreditGas { route: None, ..credit_gas() };

            let books =
                books_naming(vec![listing.clone()], vec![next_map(&[(1, false)])], &[(1, gas)])
                    .await;

            let state = state_for(&books, &listing);
            let bid = samples(state, SwapDirection::BaseToQuote);
            assert!(bid.is_empty(), "{bid:?}");
            assert!(!samples(state, SwapDirection::QuoteToBase).is_empty());
        }

        /// A custody fill that pays into its pool a token the pool holds none of is charged the
        /// first write of the pool's balance on top of its figure. A routed fill is charged
        /// nothing more: its tokens pass through the pool and the write is mostly refunded.
        #[rstest]
        #[case::holding_both((false, false), 0, 0, 0)]
        #[case::no_base((true, false), 16_964, 0, 0)]
        #[case::no_quote((false, true), 0, 16_964, 0)]
        #[case::neither((true, true), 16_964, 16_964, 0)]
        #[tokio::test]
        async fn a_fill_into_a_pool_holding_none_of_its_token_is_charged_the_first_write(
            #[case] pool_lacks: (bool, bool),
            #[case] custody_sell: u64,
            #[case] custody_buy: u64,
            #[case] routed: u64,
        ) {
            let listing = FakeListing { pool_lacks, ..FakeListing::ethereum_credit(1) };

            let books =
                credit_books(vec![listing.clone()], vec![next_map(&[(1, false)])], &[1]).await;

            let state = state_for(&books, &listing);
            let bid = samples(state, SwapDirection::BaseToQuote);
            let ask = samples(state, SwapDirection::QuoteToBase);
            assert_eq!(
                charged(state, SwapDirection::BaseToQuote, bid[0].0).unwrap(),
                BigUint::from(160_877 + custody_sell)
            );
            assert_eq!(
                charged(state, SwapDirection::BaseToQuote, bid.last().unwrap().0).unwrap(),
                BigUint::from(610_501 + routed)
            );
            assert_eq!(
                charged(state, SwapDirection::QuoteToBase, ask[0].0).unwrap(),
                BigUint::from(158_340 + custody_buy)
            );
        }

        /// A listing of an asset-module pair with no credit mode is served only where it is named
        /// with its gas, and its fills are then charged that figure's custody pair: its module's
        /// reads are its token's own, so its pair's class figure would charge less than it spends.
        #[rstest]
        #[case::named(&[1], true)]
        #[case::not_named(&[], false)]
        #[tokio::test]
        async fn a_listing_of_an_asset_module_pair_is_charged_its_configured_gas(
            #[case] named: &[u32],
            #[case] served: bool,
        ) {
            let listing = FakeListing { asset_module: true, ..FakeListing::ethereum(1) };
            let named: Vec<_> = named
                .iter()
                .map(|&listing| (listing, credit_gas()))
                .collect();

            let books =
                books_naming(vec![listing.clone()], vec![next_map(&[(1, false)])], &named).await;

            assert_eq!(books.len(), usize::from(served));
            if served {
                let state = state_for(&books, &listing);
                let bid = samples(state, SwapDirection::BaseToQuote);
                let ask = samples(state, SwapDirection::QuoteToBase);
                assert_eq!(
                    charged(state, SwapDirection::BaseToQuote, bid[0].0).unwrap(),
                    BigUint::from(160_877u64)
                );
                assert_eq!(
                    charged(state, SwapDirection::QuoteToBase, ask[0].0).unwrap(),
                    BigUint::from(158_340u64)
                );
            }
        }

        /// A listing quoted in a token no listing sells for a USD quote token is priced through
        /// its own base where another listing sells that for one, and served; with no listing
        /// pricing its base either, it is served at a floor of zero alone.
        #[rstest]
        #[case::its_base_priced_beside_it(true, 1.0, 2)]
        #[case::alone(false, 1.0, 0)]
        #[case::alone_at_a_floor_of_zero(false, 0.0, 1)]
        #[tokio::test]
        async fn a_listing_quoted_in_an_unpriced_token_is_priced_through_its_base(
            #[case] beside: bool,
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
            let unpriced = FakeListing {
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
            let mut listings = vec![unpriced.clone()];
            let mut desks = vec![(1, false)];
            if beside {
                listings.push(FakeListing::ethereum(2));
                desks.push((2, false));
            }

            let books = books_at_floor(
                min_tvl_usd,
                listings,
                vec![next_map(&desks)],
                &[(1, named_gas()), (2, named_gas())],
            )
            .await;

            assert_eq!(books.len(), served);
            if beside {
                let bid = samples(state_for(&books, &unpriced), SwapDirection::BaseToQuote);
                assert_eq!(bid, door_quotes(&unpriced, &bid, true, ETHEREUM_NEXT_TIME));
            }
        }

        /// A credit listing of mode 3 is left out where it is not named, and so is one whose
        /// credit mode the front does not know; a listing without a credit mode beside it is
        /// served at the gas named for it. One of mode 1 or 2 not named is served, charged by its
        /// pool's lenders ([`an_unnamed_credit_listing_is_charged_its_lenders_measured_gas`]).
        #[rstest]
        #[case::not_named(3, &[])]
        #[case::another_named(3, &[3])]
        #[case::a_mode_the_front_does_not_know(4, &[1])]
        #[tokio::test]
        async fn a_credit_listing_not_named_is_not_served(
            #[case] credit_mode: u8,
            #[case] named: &[u32],
        ) {
            let credit = FakeListing { credit_mode, ..FakeListing::ethereum_credit(1) };
            let plain = FakeListing::ethereum(2);

            let books = credit_books(
                vec![credit, plain.clone()],
                vec![next_map(&[(1, false), (2, false)])],
                named,
            )
            .await;

            assert_eq!(books.len(), 1);
            assert_eq!(state_for(&books, &plain).credit, Some(named_gas()));
        }

        /// A builder of the fake front on `config`'s chain approving its desks and naming no gas.
        fn builder_naming_no_gas(
            config: BookFeedConfig,
            node_url: String,
            state_url: String,
        ) -> EfficientPropFeedBuilder {
            EfficientPropFeedBuilder::new(config, node_url, ethereum_deployment())
                .with_approved_desks(approved_desks())
                .usd_quote_tokens(HashSet::from([bytes(usdc_address())]))
                .state_urls([state_url])
        }

        /// What this crate's table charges a credit listing on a pool of version 5 whose one lender
        /// is of `kind` on `chain`, and what its book adds to a gas limit.
        fn measured_gas(chain: GasChain, kind: u8) -> (CreditGas, Option<u64>) {
            let (.., gas) = *CREDIT_GAS_TABLE
                .iter()
                .find(|&&(version, on, lender, _)| (version, on, lender) == (5, chain, kind))
                .unwrap();
            let most = gas.most_before_refunds.unwrap().get() + 19_200;
            (gas, Some(most + most.div_ceil(4)))
        }

        /// A credit listing on Ethereum named no gas is charged what its pool's lender, Morpho
        /// Blue, was measured to cost, read with its door's quotes in the next block, whatever the
        /// caller names for that lender and whichever path the listings with no credit mode take.
        #[rstest]
        #[case::naming_no_lenders_gas(Vec::new())]
        #[case::naming_less_for_its_lender(vec![(5, 0, lender_gas((1, 1), (1, 1), 19_901))])]
        #[tokio::test]
        async fn an_unnamed_credit_listing_is_charged_its_lenders_measured_gas(
            #[case] named: Vec<(u32, u8, CreditGas)>,
            #[values(
                EfficientPropFeedBuilder::with_fallback_router,
                EfficientPropFeedBuilder::without_fallback_router
            )]
            path: fn(EfficientPropFeedBuilder) -> EfficientPropFeedBuilder,
        ) {
            let listing = FakeListing::ethereum_credit(1);
            let node = FakeNode::ethereum(vec![listing.clone()])
                .spawn()
                .await;
            let state = spawn_state_server(next_map(&[(1, false)])).await;
            let builder = builder_naming_no_gas(ethereum_config(), node.url(), state.url())
                .class_credit_gas(named);
            let mut source = path(builder).build().unwrap().source;
            source.clock = Arc::new(|| NOW_MS);
            known(&source);

            let books = source.fetch().await.unwrap().books;

            assert_eq!(credit_charged(&books, &listing), measured_gas(GasChain::Ethereum, 0));
        }

        /// A credit listing sharing its pool keeps its route beside listings its route cannot
        /// move, and is served its custody alone beside one it can: a listing trading the token
        /// its bids borrow (its quote, the pool's token 1), which the pool's cheap lane refuses to
        /// pay while owed, or one with a credit mode of its own. A listing sharing only the
        /// pool's asset, or trading two other tokens, leaves the route served.
        #[rstest]
        #[case::sharing_only_the_pools_asset(cbbtc_address(), None, Some(2), 0, true)]
        #[case::trading_the_token_its_bids_borrow(
            usdc_address(),
            Some(cbbtc_address()),
            Some(1),
            0,
            false
        )]
        #[case::a_second_credit_listing(cbbtc_address(), None, Some(2), 2, false)]
        #[tokio::test]
        async fn a_credit_listing_keeps_its_route_beside_listings_it_cannot_move(
            #[case] quote: Address,
            #[case] base: Option<Address>,
            #[case] quote_index: Option<u8>,
            #[case] credit_mode: u8,
            #[case] routed: bool,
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
            let named: &[u32] = if credit_mode == 0 { &[1] } else { &[1, 2] };

            let books = credit_books(
                vec![credit.clone(), sibling],
                vec![next_map(&[(1, false), (2, false)])],
                named,
            )
            .await;

            assert_eq!(books.len(), 2);
            let bid = samples(state_for(&books, &credit), SwapDirection::BaseToQuote);
            assert!(!bid.is_empty());
            assert_eq!(
                bid.iter()
                    .any(|&(amount, _)| amount > credit_prefix()),
                routed,
                "{bid:?}"
            );
            assert_eq!(bid, door_quotes(&credit, &bid, true, ETHEREUM_NEXT_TIME));
        }

        /// A credit listing sharing its pool with another listing of the same pair is served only
        /// the sizes its pool's custody fills, at the custody's gas: its route borrows the pair's
        /// quote, which the other listing pays out, so that listing's fill reverts behind it in
        /// the same transaction. On a pool of its own it is served its route too.
        #[tokio::test]
        async fn a_credit_listing_sharing_its_pool_is_served_its_custody_alone() {
            let credit = FakeListing::ethereum_credit(1);
            let sibling = FakeListing { pool: credit.pool, ..FakeListing::ethereum(2) };

            let books = credit_books(
                vec![credit.clone(), sibling.clone()],
                vec![next_map(&[(1, false), (2, false)])],
                &[1],
            )
            .await;

            assert_eq!(books.len(), 2);
            let state = state_for(&books, &credit);
            assert_eq!(state.credit, Some(credit_gas()));
            let bid = samples(state, SwapDirection::BaseToQuote);
            assert!(!bid.is_empty());
            assert!(
                bid.iter()
                    .all(|&(amount, _)| amount <= credit_prefix()),
                "{bid:?}"
            );
            assert_eq!(bid, door_quotes(&credit, &bid, true, ETHEREUM_NEXT_TIME));
            let most = bid.last().unwrap().0;
            assert_eq!(
                charged(state, SwapDirection::BaseToQuote, most).unwrap(),
                BigUint::from(151_277u64)
            );
            let past =
                charged(state, SwapDirection::BaseToQuote, most + U256::from(1u8)).unwrap_err();
            assert!(matches!(past, SimulationError::InvalidInput(_, Some(_))), "{past}");
            assert_eq!(state_for(&books, &sibling).credit, Some(named_gas()));

            let apart = FakeListing::ethereum(2);
            let books = credit_books(
                vec![credit.clone(), apart],
                vec![next_map(&[(1, false), (2, false)])],
                &[1],
            )
            .await;

            let bid = samples(state_for(&books, &credit), SwapDirection::BaseToQuote);
            assert!(
                bid.iter()
                    .any(|&(amount, _)| amount > credit_prefix()),
                "{bid:?}"
            );
        }

        /// A size the front's plan answers otherwise than the door (untagged and another output)
        /// is no sample: a middle custody size so answered ends the bid's run below it, and where
        /// every custody size is, the bid starts at the route, every point of it routed.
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

            let books =
                credit_books(vec![listing.clone()], vec![next_map(&[(1, false)])], &[1]).await;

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
                    BigUint::from(610_501u64)
                );
            } else {
                assert!(
                    bid.iter()
                        .all(|&(amount, _)| amount < least),
                    "{bid:?}"
                );
                assert_eq!(
                    charged(state, SwapDirection::BaseToQuote, bid.last().unwrap().0).unwrap(),
                    BigUint::from(151_277u64)
                );
            }
        }

        /// A carried credit listing whose route takes over at a smaller size in the block after
        /// (0.05 WETH there, 0.1 WETH in the next block) samples the sizes between inside custody
        /// in the next block and routed in the one after: those are no sample, which ends the
        /// bid's run below them; the side still lives through the block after.
        #[tokio::test]
        async fn a_size_whose_path_changes_in_the_block_after_is_not_quoted() {
            let after_ms = (ETHEREUM_NEXT_TIME + SLOT_SECS) * 1000;
            let moved = U256::from(50_000_000_000_000_000u64);
            let listing = FakeListing {
                carry: true,
                bid_prefix_from: Some((after_ms, moved)),
                ..FakeListing::ethereum_credit(1)
            };

            let books =
                credit_books(vec![listing.clone()], vec![next_map(&[(1, true)])], &[1]).await;

            let state = state_for(&books, &listing);
            let bid = samples(state, SwapDirection::BaseToQuote);
            assert!(!bid.is_empty());
            assert!(
                bid.iter()
                    .all(|&(amount, _)| amount <= moved),
                "{bid:?}"
            );
            assert_eq!(
                charged(state, SwapDirection::BaseToQuote, bid.last().unwrap().0).unwrap(),
                BigUint::from(151_277u64)
            );
            assert_eq!(
                state
                    .side_until(SwapDirection::BaseToQuote)
                    .unwrap()
                    .unix_ms,
                after_ms + 1 - 1000
            );
        }

        /// The fallback router's gas figures were measured on an earlier build of the front,
        /// through an executor and a router config has since replaced. A feed through the router
        /// builds only for a front whose implementations the figures were measured on, so one
        /// the caller names itself is refused too, and sending every listing direct still builds.
        #[rstest]
        #[case::by_default(|builder| builder, false)]
        #[case::with_the_router(EfficientPropFeedBuilder::with_fallback_router, false)]
        #[case::without_it(EfficientPropFeedBuilder::without_fallback_router, true)]
        fn an_ethereum_feed_through_the_router_needs_its_fronts_build_measured(
            #[case] path: fn(EfficientPropFeedBuilder) -> EfficientPropFeedBuilder,
            #[case] builds: bool,
        ) {
            let deployment = EfficientPropDeployment {
                implementations: vec![bytes(Address::repeat_byte(0x77))],
                ..ethereum_deployment()
            };
            let builder = EfficientPropFeedBuilder::new(
                ethereum_config(),
                "http://node".to_string(),
                deployment,
            )
            .state_urls(["https://state".to_string()]);

            let built = path(builder).build();

            match (builds, built) {
                (true, Ok(_)) => {}
                (false, Err(FeedError::InvalidInput(message))) => {
                    assert!(
                        message.contains("fallback charge is unmeasured for this build"),
                        "{message}"
                    );
                }
                (_, other) => panic!("builds is {builds}, the builder gave {:?}", other.err()),
            }
        }

        /// One implementation the figures were not measured on is enough: a front the proxy may
        /// be upgraded to is as much a build as the one it runs.
        #[test]
        fn an_ethereum_feed_through_the_router_needs_every_implementation_measured() {
            let deployment = EfficientPropDeployment {
                implementations: vec![bytes(IMPLEMENTATION), bytes(Address::repeat_byte(0x77))],
                ..ethereum_deployment()
            };

            let error = EfficientPropFeedBuilder::new(
                ethereum_config(),
                "http://node".to_string(),
                deployment,
            )
            .state_urls(["https://state".to_string()])
            .build()
            .err()
            .unwrap();

            assert!(
                matches!(&error, FeedError::InvalidInput(m) if m.contains("is unmeasured")),
                "{error}"
            );
        }

        #[test]
        fn the_builder_takes_ethereum_with_a_state_url() {
            let feed = EfficientPropFeedBuilder::new(
                ethereum_config(),
                "http://node".to_string(),
                ethereum_deployment(),
            )
            .state_urls(["https://state/secret_key".to_string()])
            .build()
            .unwrap();

            assert!(!format!("{feed:?}").contains("secret_key"));
            assert_eq!(feed.source.assembler.landing_ms, 1_000);
        }

        /// A state URL and the desk list's URL are read over https, or over http from a loopback
        /// host alone. A URL refused is not repeated in the error, as it may hold a key.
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
            let builder = EfficientPropFeedBuilder::new(
                ethereum_config(),
                "http://node".to_string(),
                ethereum_deployment(),
            );
            let (builder, named) = if desk_list {
                let builder = builder
                    .state_urls(["https://state".to_string()])
                    .with_approved_desks_url(url);
                (builder, "approved desks URL")
            } else {
                (builder.state_urls([url.to_string()]), "state URL 1")
            };

            let built = builder.build_path();

            match built {
                Ok(_) => assert!(taken, "{url} is taken"),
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
        /// latest block's is read, whichever URL answers it: the book lives until that block.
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
                ETHEREUM_NEXT_TIME * 1000 + 1 - 1000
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
        /// served the next block: that poll serves nothing and does not fail, so the feed does not
        /// back off, and the next poll, answered the next block's map, serves again.
        #[tokio::test]
        async fn a_state_url_ahead_of_the_node_serves_nothing_and_the_next_poll_serves() {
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

            let first = source.fetch().await.unwrap();
            let second = source.fetch().await.unwrap();
            let third = source.fetch().await.unwrap();

            assert_eq!(first.books.len(), 1);
            assert!(second.books.is_empty());
            assert_eq!(third.books.len(), 1);
        }

        /// A load-balanced pair of nodes, one a block behind the other, after a served poll: the
        /// newer node's poll serves the map for its next block, and the older node's, answered a
        /// lagging URL's map for its own next block within the lag allowance, fails as a rollback,
        /// so a block older than one served is never published. The listing carries, so the older
        /// map's book would otherwise still be live, through the block after its own.
        #[tokio::test]
        async fn a_lagging_node_after_a_served_poll_fails_the_poll() {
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
            let ahead =
                spawn_state_server(state_map(ETHEREUM_BLOCK + 2, ETHEREUM_SLOT + 1, &[(1, true)]))
                    .await;
            let behind = spawn_state_server(next_map(&[(1, true)])).await;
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
            replica.last_block = Arc::clone(&primary.last_block);

            let error = replica.fetch().await.unwrap_err();

            assert!(
                error
                    .to_string()
                    .contains("older than block"),
                "{error}"
            );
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
        /// block's samples and quotes until that block alone.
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
                    ETHEREUM_NEXT_TIME * 1000 + 1 - 1000
                );
            }
        }

        /// What a poll that names no credit listing leaves out whatever its maker's update writes:
        /// the rule the fork poll holds its served listings to. A listing of credit mode 1 or 2 is
        /// not left out: its pool's lenders charge it.
        #[rstest]
        #[case::a_word_listing(0, FENCE_WORD, 0, (0, 0), None)]
        #[case::no_fence(0, FENCE_NONE, 0, (0, 0), None)]
        #[case::a_print_on_an_approved_source(0, FENCE_PRINT, 0, (APPROVED_SOURCE, 0), None)]
        #[case::a_print_with_an_approved_backup(0, FENCE_PRINT, 0, (APPROVED_SOURCE, 2), None)]
        #[case::a_session_on_an_approved_source(0, FENCE_SESSION, 0, (APPROVED_SOURCE, 0), None)]
        #[case::credit_mode_1(1, FENCE_WORD, 0, (0, 0), None)]
        #[case::credit_mode_2_on_an_approved_source(
            2,
            FENCE_PRINT,
            0,
            (APPROVED_SOURCE, 0),
            None
        )]
        #[case::credit_mode_3(3, FENCE_NONE, 0, (0, 0), Some("credit mode"))]
        #[case::a_print_on_another_source(0, FENCE_PRINT, 0, (9, 0), Some("not approved"))]
        #[case::a_print_with_another_backup(0, FENCE_PRINT, 0, (APPROVED_SOURCE, 9), Some("not approved"))]
        #[case::a_session_on_another_source(0, FENCE_SESSION, 0, (9, 0), Some("not approved"))]
        #[case::a_word_listing_naming_another_source(0, FENCE_WORD, 0, (9, 0), None)]
        #[case::a_tied_print(0, FENCE_PRINT, 2, (APPROVED_SOURCE, 0), Some("tied"))]
        fn a_poll_naming_no_credit_listing_leaves_out(
            #[case] credit_mode: u8,
            #[case] fence: u64,
            #[case] scopes_high: u64,
            #[case] sources: (u32, u32),
            #[case] why: Option<&str>,
        ) {
            // The settings word's bits 228-229 hold the fence kind and 230-231 the rest of the
            // nibble a tied listing sets to 8 with a fence kind of 0.
            let settings = (U256::from(fence) | (U256::from(scopes_high) << 2usize)) << 228usize;
            let sources = U256::from(sources.0) | (U256::from(sources.1) << 32usize);

            let left_out =
                left_out_of_a_poll(credit_mode, settings, sources, &[APPROVED_SOURCE, 2]);

            match why {
                Some(why) => assert!(
                    left_out.is_some_and(|reason| reason.contains(why)),
                    "left out for {left_out:?}, not for {why}"
                ),
                None => assert_eq!(left_out, None),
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
                let deployment = EfficientPropDeployment {
                    implementations: vec![bytes(IMPLEMENTATION), bytes(OTHER_IMPLEMENTATION)],
                    ..ethereum_deployment()
                };
                let mut source =
                    ethereum_source_of(&self.urls.0, vec![self.urls.1.clone()], NOW_MS, deployment);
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

        /// What one poll of `source` publishes, by component id.
        async fn published(source: &EfficientPropBookSource) -> BTreeMap<String, Published> {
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

        /// A node that names its latest block by no hash has its listings read at the latest
        /// block, as before the header was read first, and is not asked that header again until a
        /// poll has read a head 32 past the one it named none at.
        #[tokio::test]
        async fn a_node_naming_no_latest_hash_is_read_at_the_latest_block_for_32_heads() {
            let (listings, map) = reuse_fixture();
            let node = FakeNode { head_hash: None, ..FakeNode::ethereum(listings) };
            let polled = Polled::new(node, map).await;
            let headers = || {
                polled
                    .node
                    .lock()
                    .unwrap()
                    .latest_headers
                    .load(Ordering::SeqCst)
            };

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
        /// and has no hook a fill asks, and another listing is quoted beside it. Each pool is
        /// asked its three views in the next block, with its door's quotes.
        #[rstest]
        #[case::a_safety_hook(|listing: &mut FakeListing| listing.safety_hooks = vec![HOOK])]
        #[case::a_hook_screening_the_caller(|listing: &mut FakeListing| {
            listing.compliance = (HOOK, SWAP_CALLER, FULL);
        })]
        #[case::an_unknown_version(|listing: &mut FakeListing| {
            listing.pool_code_version = Some(6);
        })]
        #[case::hooks_that_do_not_answer(|listing: &mut FakeListing| {
            listing.pool_answers = vec![(PoolView::SafetyHooks, None)];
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
            assert_eq!(views.load(Ordering::SeqCst), 6);
        }

        /// A pool whose safety hooks are approved is quoted on Ethereum too, sent direct, and
        /// charged its class's measured figure and its hooks' on top.
        #[tokio::test]
        async fn an_ethereum_listing_whose_pools_hooks_are_approved_is_charged_their_gas() {
            let listing = FakeListing { safety_hooks: HOOKS.to_vec(), ..FakeListing::ethereum(1) };
            let node = FakeNode::ethereum(vec![listing.clone()])
                .spawn()
                .await;
            let state = spawn_state_server(next_map(&[(1, false)])).await;
            let mut source =
                EfficientPropFeedBuilder::new(ethereum_config(), node.url(), ethereum_deployment())
                    .without_fallback_router()
                    .with_approved_desks(approved_desks())
                    .approved_safety_hooks(approved_hooks())
                    .state_urls([state.url()])
                    .build()
                    .unwrap()
                    .source;
            source.clock = Arc::new(|| NOW_MS);
            known(&source);

            let books = source.fetch().await.unwrap().books;

            assert_eq!(books.len(), 1);
            assert_eq!(
                least_charges(state_for(&books, &listing)),
                [169_596u64, 167_457].map(BigUint::from)
            );
        }

        /// A pool's hooks are read with its door's quotes at every head: a listing quoted at one
        /// head is not at the next, where its pool's owner has set a hook, nor at the polls
        /// after it at that head, which ask no door. It is quoted again at the head the hook is
        /// gone at. The other listings are quoted at each.
        #[tokio::test]
        async fn a_hook_set_at_a_new_head_ends_the_listings_quote() {
            let (listings, map) = reuse_fixture();
            let polled = Polled::new(FakeNode::ethereum(listings), map).await;
            let first = id(1).to_string();

            let sampled = published(&polled.source).await;
            assert!(sampled.contains_key(&first));

            head_moves_on(&polled, 1);
            polled.node.lock().unwrap().listings[0].safety_hooks = vec![HOOK];
            let hooked = published(&polled.source).await;
            assert!(!hooked.contains_key(&first), "quoted with a safety hook on its pool");
            assert_eq!(hooked.len(), sampled.len() - 1);
            let reuses = polled.reuses();
            assert_eq!(published(&polled.source).await, hooked);
            assert_eq!(polled.reuses(), reuses + 1, "a poll at the head it read asked a door");

            head_moves_on(&polled, 1);
            polled.node.lock().unwrap().listings[0].safety_hooks = Vec::new();
            let again = published(&polled.source).await;
            assert!(again.contains_key(&first));
            assert_eq!(again.len(), sampled.len());
        }

        /// A pool's lenders are read with its door's quotes at every head. Its credit listing's
        /// routed sizes are quoted at one head and not at the next, where its pool has a lender of
        /// a kind with no figure, nor at the poll after it at that head, which asks no door. They
        /// are quoted again at the head that lender is gone at.
        #[tokio::test]
        async fn a_lender_added_at_a_new_head_takes_its_listings_routed_sizes_off() {
            let (listings, map) = reuse_fixture();
            let listing = listings[3].clone();
            let mut polled = Polled::new(FakeNode::ethereum(listings), map).await;
            let (node_url, state_url) = polled.urls.clone();
            let mut source = builder_naming_no_gas(ethereum_config(), node_url, state_url)
                .without_fallback_router()
                .build()
                .unwrap()
                .source;
            source.clock = Arc::clone(&polled.source.clock);
            known(&source);
            polled.source = source;
            let poll = || async {
                credit_charged(
                    &polled
                        .source
                        .fetch()
                        .await
                        .unwrap()
                        .books,
                    &listing,
                )
            };
            let routed = measured_gas(GasChain::Ethereum, 0);
            let custody = (CreditGas { route: None, most_before_refunds: None, ..routed.0 }, None);

            assert_eq!(poll().await, routed);

            head_moves_on(&polled, 1);
            polled.node.lock().unwrap().listings[3]
                .lenders
                .push(FakeLender::of(3));
            assert_eq!(poll().await, custody);
            assert_eq!(poll().await, custody);
            assert_eq!(polled.reuses(), 1, "a poll at the head it read asked a door");

            head_moves_on(&polled, 1);
            polled.node.lock().unwrap().listings[3]
                .lenders
                .pop();
            assert_eq!(poll().await, routed);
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
        /// the hash does. The reader asks by hash first on three polls, one request more each,
        /// finds the form refused and the number form answered every time, and sets the hash
        /// form aside for 32 heads. Then it tries once, is refused, and sets it aside as long
        /// again.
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
            assert_eq!(a_poll, [6, 6, 5, 5]);

            let mut a_poll = Vec::new();
            for blocks in [31, 1, 0, 32] {
                head_moves_on(&polled, blocks);
                let before = polled._servers.0.request_count();
                published(&polled.source).await;
                a_poll.push(polled._servers.0.request_count() - before);
            }
            assert_eq!(a_poll, [5, 6, 5, 6]);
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
        /// by number and tries the hash on the next. A poll so met sends eight requests: the
        /// latest header, the listings by its hash and again at the latest block, their words
        /// by number with the header, the doors' first request by hash, and the doors' two by
        /// number. Once a backend knows the hash, that read is
        /// kept and the poll after it asks no door. Before, three such polls in a row switched
        /// the hash form off for good.
        #[tokio::test]
        async fn a_backend_that_knows_no_block_of_the_heads_hash_sets_nothing_aside() {
            let (listings, map) = reuse_fixture();
            let node = FakeNode { hash_pins: HashPins::Unknown, ..FakeNode::ethereum(listings) };
            let polled = Polled::new(node, map).await;

            for poll in 1..=5 {
                let before = polled._servers.0.request_count();
                published(&polled.source).await;
                assert_eq!(polled._servers.0.request_count() - before, 8, "poll {poll}");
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
        /// front found on an implementation outside the allow-list at the block named by its
        /// hash fails the poll at that request, its second, the listings' read after the latest
        /// header.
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

        /// The feed counts by its own reason a listing whose `doorView` names a credit mode above
        /// the front's three. The deployed front keeps the mode in two bits, so the reason stays
        /// at zero there; the view's field is a whole byte, and a listing left out by it is
        /// counted, not dropped from both counts.
        #[test]
        fn the_feed_counts_a_listing_of_a_credit_mode_the_front_does_not_know() {
            use crate::pamm::protocols::efficient_prop::telemetry::{
                LISTINGS_COVERED, LISTINGS_NOT_COVERED,
            };

            let counter = counted(async {
                let unknown = FakeListing { credit_mode: 4, ..FakeListing::ethereum_credit(1) };
                let books = credit_books(
                    vec![unknown, FakeListing::ethereum(2)],
                    vec![next_map(&[(1, false), (2, false)])],
                    &[1],
                )
                .await;
                assert_eq!(books.len(), 1);
            });

            assert_eq!(counter(LISTINGS_NOT_COVERED, Some(("reason", "credit_mode"))), 1);
            assert_eq!(counter(LISTINGS_NOT_COVERED, Some(("reason", "no_gas"))), 0);
            assert_eq!(counter(LISTINGS_COVERED, None), 1);
        }

        /// The feed counts a listing in no credit mode, sent direct with no gas named and none
        /// measured for its class, as left out for its gas, and not among those it covers.
        #[test]
        fn the_feed_counts_a_listing_with_no_gas_named() {
            use crate::pamm::protocols::efficient_prop::telemetry::{
                LISTINGS_COVERED, LISTINGS_NOT_COVERED,
            };

            let counter = counted(async {
                let past = FakeListing { quote_index: Some(2), ..FakeListing::ethereum(1) };
                let books = books_naming(
                    vec![past, FakeListing::ethereum(2)],
                    vec![next_map(&[(1, false), (2, false)])],
                    &[(2, named_gas())],
                )
                .await;
                assert_eq!(books.len(), 1);
            });

            assert_eq!(counter(LISTINGS_NOT_COVERED, Some(("reason", "no_gas"))), 1);
            assert_eq!(counter(LISTINGS_COVERED, None), 1);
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
        /// new block, which moves its numbers, its time and the words' stamps together (each of
        /// those alone is another read in
        /// `a_read_differing_in_one_thing_its_doors_read_is_asked_on_another`).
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
        /// and how old the node's answer was. Three polls here: one samples, one finds nothing
        /// changed, and one finds no state map for the next block (the node has moved on a
        /// block). Each of the first two holds three doors, finds no update for the fourth
        /// listing, no door open for the fifth, which the state answer covers, and no token of
        /// the feed's for the seventh; all three leave out the sixth, bound to a desk not approved
        /// since an approved one held it, in their first request. The third poll's block is ahead
        /// of the wall clock, and its age is recorded as zero. Every outcome and reason is
        /// registered at zero from the build.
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
                    assert!(published(&polled.source)
                        .await
                        .is_empty());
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
            for (outcome, polls) in
                [("sampled", 1), ("reused", 1), ("no_state_map", 1), ("failed", 0)]
            {
                assert_eq!(counter(POLLS, Some(("outcome", outcome))), polls, "{outcome}");
            }
            assert_eq!(counter(LISTINGS_COVERED, None), 6);
            let left_out = [
                (NotCovered::DeskNotApproved, 3),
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
            // The wall clock stands six seconds before the next block: six after the node's
            // latest on the first two polls, and six before it once the node has moved on, which
            // is recorded as zero.
            let ages = &recorded[&(MetricKind::Histogram, ANSWER_AGE.to_string(), Vec::new())];
            let DebugValue::Histogram(ages) = ages else {
                panic!("{ANSWER_AGE} is not a histogram: {ages:?}");
            };
            let ages: Vec<f64> = ages
                .iter()
                .map(|age| age.into_inner())
                .collect();
            assert_eq!(ages, [6.0, 6.0, 0.0]);
        }

        /// BNB Chain: the builder build of the front, whose makers' updates land in the block
        /// that fills them, read as on Ethereum with BNB Chain's clock.
        mod bnb {
            use super::*;
            use crate::pamm::protocols::efficient_prop::test_support::{
                FakePrecompile, BNB_GAS_PRICE_WEI, BNB_HEAD_SUB_MS, PARENT_HASH,
            };

            /// The fake node's latest block's milliseconds.
            const HEAD_MS: u64 = ETHEREUM_NEXT_TIME * 1000 + BNB_HEAD_SUB_MS;

            /// The wall clock of the tests: 50 ms after the latest block was made.
            const NOW_MS: u64 = HEAD_MS + 50;

            fn bnb_config() -> BookFeedConfig {
                BookFeedConfig { chain: Chain::Bsc, ..book_config() }
            }

            /// A builder of the fake front on BNB Chain reading its maps from `state_urls`, with
            /// every desk of the first 64 approved and the first 64 listings named the tests' gas.
            fn bnb_builder(node_url: &str, state_urls: Vec<String>) -> EfficientPropFeedBuilder {
                let builder = EfficientPropFeedBuilder::new(
                    bnb_config(),
                    node_url.to_string(),
                    ethereum_deployment(),
                )
                .approved_price_sources([APPROVED_SOURCE])
                .with_approved_desks(approved_desks())
                .usd_quote_tokens(HashSet::from([bytes(usdc_address())]))
                .state_urls(state_urls);
                (1..=64)
                    .fold(builder, |builder, listing| builder.credit_listing(listing, named_gas()))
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
                    .map(|server| server.url())
                    .collect();
                let mut source = bnb_builder(&node.url(), urls)
                    .build()
                    .unwrap()
                    .source;
                source.clock = Arc::new(move || now_ms);
                known(&source);
                let snapshot = source.fetch().await?;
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
            /// and quotes the least, valid for the next block, until that block's 450 ms less
            /// the 100 ms landing allowance, or where the listing and the word carry, the block
            /// after's too. Sent direct, BNB Chain's default: the fallback router's figures are
            /// Ethereum's. Its pool is asked its code version, its compliance hook and its
            /// safety hooks with the quotes at each of the next block's two seconds: six calls.
            #[rstest]
            #[case::the_next_block(false, HEAD_MS + 450 + 1 - 100)]
            #[case::through_the_block_after(true, HEAD_MS + 900 + 1 - 100)]
            #[tokio::test]
            async fn a_bnb_listing_quotes_its_next_block_at_either_second(
                #[case] carries: bool,
                #[case] until_ms: u64,
            ) {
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
                    until_ms
                );
                assert_eq!(views.load(Ordering::SeqCst), 6);
                assert_eq!(state.gas_chain, GasChain::Bnb);
                assert!(!state.through_fallback);
                let book = books.values().next().unwrap();
                assert_eq!(book.component.protocol_system, PROTOCOL_SYSTEM);
                assert_eq!(
                    book.component.static_attributes[VALID_FROM_BLOCK_ATTRIBUTE],
                    Bytes::from(U256::from(ETHEREUM_BLOCK + 1).to_be_bytes_trimmed_vec())
                );
            }

            /// A URL that hangs beside one answering does not hold a BNB Chain poll for long:
            /// the poll quotes the listing, and ends before 300 ms, which the wait on Ethereum
            /// alone would take. The shortest of three polls is held to it, as a busy host may
            /// slow any one of them.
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
                let mut shortest = Duration::MAX;
                for _ in 0..3 {
                    let mut source = bnb_builder(&node.url(), vec![answering.url(), hung.url()])
                        .build()
                        .unwrap()
                        .source;
                    source.clock = Arc::new(|| NOW_MS);
                    known(&source);

                    let started = std::time::Instant::now();
                    let snapshot = source.fetch().await.unwrap();
                    shortest = shortest.min(started.elapsed());

                    assert_eq!(snapshot.books.len(), 1);
                    state_for(&snapshot.books, &listing);
                }

                assert!(shortest < Duration::from_millis(300), "{shortest:?}");
            }

            /// A poll ending too late for a route to land before the next block is sealed serves
            /// no side of a listing that does not carry.
            #[tokio::test]
            async fn a_bnb_poll_too_late_for_the_next_block_serves_nothing() {
                let listing = FakeListing::ethereum(1);

                let books = bnb_fetch(
                    FakeNode::bnb(vec![listing]),
                    vec![bnb_map(&[(1, false)])],
                    HEAD_MS + 320,
                )
                .await
                .unwrap();

                assert!(books.is_empty());
            }

            /// A side's life is timed from the head's milliseconds by the chain's 450 ms blocks, so
            /// the read checks both against the chain: the head's header must name its
            /// milliseconds, and its parent's, of the hash the head names, must be 450 ms before
            /// them. A chain whose blocks come faster seals the next block before such a side
            /// ends; one whose head came later than that (a missed turn) serves nothing for that
            /// head alone.
            #[rstest]
            #[case::on_its_cadence(Some(HEAD_MS), Some(450), PARENT_HASH, true)]
            #[case::faster_blocks(Some(HEAD_MS), Some(400), PARENT_HASH, false)]
            #[case::a_later_head(Some(HEAD_MS), Some(900), PARENT_HASH, false)]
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

            /// A chain found off its block time is warned of once, at the first poll that finds
            /// it so, and served again the first poll that finds it back on it.
            #[tokio::test]
            async fn a_bnb_chain_off_its_block_time_is_warned_of_once() {
                let listing = FakeListing::ethereum(1);
                let mut node = FakeNode::bnb(vec![listing]);
                node.head_spacing_ms = Some(400);
                let node = Arc::new(Mutex::new(node));
                let server = FakeNode::spawn_shared(Arc::clone(&node)).await;
                let state = spawn_state_server(bnb_map(&[(1, false)])).await;
                let mut source = bnb_builder(&server.url(), vec![state.url()])
                    .build()
                    .unwrap()
                    .source;
                source.clock = Arc::new(|| NOW_MS);
                known(&source);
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
                assert_eq!(
                    source
                        .reader
                        .off_cadence_warnings
                        .load(Ordering::Relaxed),
                    2
                );
            }

            /// Each side is served until its life's end on the host's clock: one running behind
            /// the chain's serves it past its block's seal. A poll ending on a clock that reads
            /// earlier than the head's milliseconds serves nothing, and is warned of once.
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
                let mut source = bnb_builder(&node.url(), vec![state.url()])
                    .build()
                    .unwrap()
                    .source;
                source.clock = Arc::new(move || now_ms);
                known(&source);

                for _ in 0..2 {
                    let books = source.fetch().await.unwrap().books;
                    assert_eq!(books.len(), usize::from(served));
                }

                assert_eq!(
                    source
                        .clock_behind_warnings
                        .load(Ordering::Relaxed),
                    usize::from(!served)
                );
            }

            /// BNB Chain's base fee is zero, so a swap's whole gas price is its tip, and a listing
            /// capping the tip under the price a swap is sent at refuses every swap: a listing
            /// whose cap is under the node's gas price is not served, nor one under the caller's
            /// floor where that is higher. A listing with no cap is.
            #[rstest]
            #[case::under_the_gas_price(1 | (7 << 12), BNB_GAS_PRICE_WEI, 0, false)]
            #[case::at_the_gas_price(5 | (7 << 12), BNB_GAS_PRICE_WEI, 0, true)]
            #[case::under_a_higher_gas_price(5 | (7 << 12), 60_000_000, 0, false)]
            #[case::under_the_callers_floor(5 | (7 << 12), BNB_GAS_PRICE_WEI, 60_000_000, false)]
            #[case::no_cap(0, 60_000_000, 0, true)]
            #[tokio::test]
            async fn a_bnb_listing_capping_the_tip_under_the_gas_price_is_not_served(
                #[case] tip_cap: u16,
                #[case] gas_price_wei: u64,
                #[case] min_tip_cap_wei: u64,
                #[case] served: bool,
            ) {
                let listing = FakeListing { tip_cap, ..FakeListing::ethereum(1) };
                let mut node = FakeNode::bnb(vec![listing]);
                node.gas_price_wei = gas_price_wei;
                let node = node.spawn().await;
                let state = spawn_state_server(bnb_map(&[(1, false)])).await;
                let mut source = bnb_builder(&node.url(), vec![state.url()])
                    .min_tip_cap_wei(U256::from(min_tip_cap_wei))
                    .build()
                    .unwrap()
                    .source;
                source.clock = Arc::new(|| NOW_MS);
                known(&source);

                let books = source.fetch().await.unwrap().books;

                assert_eq!(books.len(), usize::from(served));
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
            /// at both. Were a carried word to fill
            /// only within the head's second (a rule the fake front adds here; the deployed one
            /// counts a carry in blocks alone), the carry would end at the next block.
            #[rstest]
            #[case::carried_through_both_seconds(None, HEAD_MS + 900 + 1 - 100)]
            #[case::carried_in_the_heads_second_alone(
                Some((ETHEREUM_NEXT_TIME + 1) * 1000 - 1),
                HEAD_MS + 450 + 1 - 100
            )]
            #[tokio::test]
            async fn a_bnb_carry_is_asked_at_each_second_the_block_after_may_land_in(
                #[case] carried_until_ms: Option<u64>,
                #[case] until_ms: u64,
            ) {
                let listing =
                    FakeListing { carry: true, carried_until_ms, ..FakeListing::ethereum(1) };

                let books = bnb_fetch(
                    FakeNode::bnb_second(vec![listing.clone()]),
                    vec![bnb_map(&[(1, true)])],
                    NOW_MS,
                )
                .await
                .unwrap();

                let state = state_for(&books, &listing);
                assert_eq!(
                    state
                        .side_until(SwapDirection::BaseToQuote)
                        .unwrap()
                        .unix_ms,
                    until_ms
                );
            }

            /// A book on BNB Chain carries what its fills cost beside each swap's charge, from the
            /// gas named for its listing: the custody fill selling or buying base, the dearer, and
            /// a gas limit's addition over it and its refund.
            #[tokio::test]
            async fn a_bnb_book_carries_its_gas_outlook() {
                let books = bnb_fetch(
                    FakeNode::bnb(vec![FakeListing::ethereum(1)]),
                    vec![bnb_map(&[(1, false)])],
                    NOW_MS,
                )
                .await
                .unwrap();

                assert_named_gas_outlook(books.values().next().unwrap());
            }

            /// A credit listing on BNB Chain named no gas is charged what its pool's lender, Venus,
            /// was measured to cost there.
            #[tokio::test]
            async fn an_unnamed_credit_listing_is_charged_what_venus_was_measured_to_cost() {
                let listing = FakeListing {
                    lenders: vec![FakeLender::of(2)],
                    ..FakeListing::ethereum_credit(1)
                };
                let node = FakeNode::bnb(vec![listing.clone()])
                    .spawn()
                    .await;
                let state = spawn_state_server(bnb_map(&[(1, false)])).await;
                let mut source = builder_naming_no_gas(bnb_config(), node.url(), state.url())
                    .build()
                    .unwrap()
                    .source;
                source.clock = Arc::new(|| NOW_MS);
                known(&source);

                let books = source.fetch().await.unwrap().books;

                assert_eq!(credit_charged(&books, &listing), measured_gas(GasChain::Bnb, 2));
            }

            /// A credit listing named with its gas is served on BNB Chain as on Ethereum: its
            /// bid's custody and routed sizes each charged their path's gas.
            #[tokio::test]
            async fn a_named_credit_listing_is_served_on_bnb() {
                let listing = FakeListing::ethereum_credit(1);
                let node = FakeNode::bnb(vec![listing.clone()])
                    .spawn()
                    .await;
                let server = spawn_state_server(bnb_map(&[(1, false)])).await;
                let mut source =
                    EfficientPropFeedBuilder::new(bnb_config(), node.url(), ethereum_deployment())
                        .with_approved_desks(approved_desks())
                        .usd_quote_tokens(HashSet::from([bytes(usdc_address())]))
                        .credit_listing(1, credit_gas())
                        .state_urls([server.url()])
                        .build()
                        .unwrap()
                        .source;
                source.clock = Arc::new(|| NOW_MS);
                known(&source);

                let books = Arc::try_unwrap(source.fetch().await.unwrap().books).unwrap();

                let state = state_for(&books, &listing);
                assert_eq!(state.credit, Some(credit_gas()));
                let bid = samples(state, SwapDirection::BaseToQuote);
                let route_least = bid
                    .iter()
                    .find(|(amount, _)| *amount > credit_prefix())
                    .unwrap()
                    .0;
                assert_eq!(
                    charged(state, SwapDirection::BaseToQuote, route_least).unwrap(),
                    BigUint::from(610_501u64)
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
            #[case::the_next_block(false, HEAD_MS + 450, HEAD_MS + 450 + 1 - 100)]
            #[case::through_the_block_after(true, HEAD_MS + 900, HEAD_MS + 900 + 1 - 100)]
            #[tokio::test]
            async fn a_bnb_front_reading_the_precompile_quotes_each_block_at_its_milliseconds(
                #[case] carries: bool,
                #[case] least_ms: u64,
                #[case] until_ms: u64,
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
                    until_ms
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

            /// BNB Chain needs a state URL and the builder layout, as Ethereum does, and is not
            /// served through the fallback router.
            #[rstest]
            #[case::no_state_url(false, Some(QUOTE_LAYOUT_BUILDER), false, "needs a state URL")]
            #[case::no_layout(true, None, false, "is not one this integration reads")]
            #[case::the_fallback_router(true, Some(QUOTE_LAYOUT_BUILDER), true, "Ethereum only")]
            fn the_builder_refuses_what_bnb_cannot_run(
                #[case] state_url: bool,
                #[case] layout: Option<&str>,
                #[case] fallback: bool,
                #[case] reason: &str,
            ) {
                let mut deployment = ethereum_deployment();
                deployment.quote_layout = layout.map(str::to_string);
                let builder = EfficientPropFeedBuilder::new(
                    bnb_config(),
                    "http://node".to_string(),
                    deployment,
                )
                .state_urls(
                    ["https://state".to_string()]
                        .into_iter()
                        .filter(|_| state_url),
                );
                let builder = if fallback { builder.with_fallback_router() } else { builder };

                let error = builder.build().unwrap_err();

                assert!(
                    matches!(&error, FeedError::InvalidInput(message) if message.contains(reason)),
                    "{error}"
                );
            }
        }
    }

    /// The Ethereum and BNB Chain presets, held to their deployments, and the fronts of Arbitrum
    /// and Robinhood, built from the deployment a caller names.
    mod presets {
        use alloy::primitives::{address, b256, keccak256};

        use super::*;
        use crate::pamm::protocols::efficient_prop::{
            state::GasChain, test_support::IMPLEMENTATION_CODE,
        };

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
            let built =
                EfficientPropFeedBuilder::new(book_config(), "http://node".into(), unset).build();

            assert!(
                matches!(&built, Err(FeedError::InvalidInput(m)) if m.contains("zero address")),
                "{:?}",
                built.err()
            );
        }

        /// The Ethereum and BNB Chain presets name their chain's deployment whole: the front's
        /// proxy, its listing-door factory, each implementation with its runtime code hash (on BNB
        /// Chain two, the second the one that replaces the first), the builder desk contracts' code
        /// hash and the builder quote layout.
        #[rstest]
        #[case::ethereum(
            EfficientPropFeedBuilder::ethereum as Preset,
            Chain::Ethereum,
            address!("96aff8335B2Ad024557885e76338A519DE788e95"),
            vec![(
                address!("846F1436b049bbA0631B8CE17F9FDb7d47468a26"),
                b256!("bc9a2a3b2eb0e4d085c64e29f336ad9d5efc26434400d23cbdba5c05077993cf")
            )]
        )]
        #[case::bnb(
            EfficientPropFeedBuilder::bnb as Preset,
            Chain::Bsc,
            address!("96aff8335B2Ad024557885e76338A519DE788e95"),
            vec![
                (
                    address!("B375Cd472B8a13Ef11446F5b28D4fE7723C204a3"),
                    b256!("a9a805ee7e6aebb3c8ad7da45b4c65f26c3da58ace6cf7eee05f66175a6bee91")
                ),
                (
                    address!("b7F96016603788C16ed05E580B7c32B98a9e0ae5"),
                    b256!("5e13aa46e522ffd99d61110f3a98a0543b7220308cd1e4a47059c3dad0d76c98")
                ),
            ]
        )]
        fn a_preset_names_its_chains_deployment(
            #[case] preset: Preset,
            #[case] chain: Chain,
            #[case] factory: Address,
            #[case] implementations: Vec<(Address, B256)>,
        ) {
            let builder = preset(BookFeedConfig { chain, ..book_config() }, "http://node".into());

            let (named, pinned): (Vec<_>, Vec<_>) = implementations
                .into_iter()
                .map(|(implementation, code_hash)| (bytes(implementation), bytes32(code_hash)))
                .unzip();
            assert_eq!(
                builder.deployment,
                EfficientPropDeployment {
                    quote_layout: Some(QUOTE_LAYOUT_BUILDER.to_string()),
                    front: bytes(address!("0000000000aA12e24c43369A03A4b916D3Cd7CED")),
                    factory: bytes(factory),
                    cell_codehash: Some(bytes32(BUILDER_DESK_CODEHASH)),
                    implementations: named,
                }
            );
            assert_eq!(builder.implementation_code_hashes, pinned);
        }

        /// The presets build as their docs tell a caller to use them: with a state URL, and on
        /// Ethereum sent direct. Ethereum's default, the fallback router, is refused by name
        /// while its gas figures are measured on no build the preset names.
        #[rstest]
        #[case::ethereum_sent_direct(
            EfficientPropFeedBuilder::ethereum as Preset,
            Chain::Ethereum,
            EfficientPropFeedBuilder::without_fallback_router,
            None
        )]
        #[case::ethereum_by_default(
            EfficientPropFeedBuilder::ethereum as Preset,
            Chain::Ethereum,
            |builder| builder,
            Some("fallback charge is unmeasured for this build")
        )]
        #[case::bnb(EfficientPropFeedBuilder::bnb as Preset, Chain::Bsc, |builder| builder, None)]
        fn a_preset_builds_as_its_docs_say(
            #[case] preset: Preset,
            #[case] chain: Chain,
            #[case] path: fn(EfficientPropFeedBuilder) -> EfficientPropFeedBuilder,
            #[case] refused: Option<&str>,
        ) {
            let builder = preset(BookFeedConfig { chain, ..book_config() }, "http://node".into())
                .state_urls(["https://state".to_string()]);

            let built = path(builder).build();

            match (refused, built) {
                (None, Ok(_)) => {}
                (Some(reason), Err(FeedError::InvalidInput(message))) => {
                    assert!(message.contains(reason), "{message}");
                }
                (_, other) => panic!("refused is {refused:?}, the builder gave {:?}", other.err()),
            }
        }

        /// A preset of one chain does not build for another.
        #[rstest]
        #[case::ethereum_on_base(EfficientPropFeedBuilder::ethereum as Preset, Chain::Base)]
        #[case::ethereum_on_bnb(EfficientPropFeedBuilder::ethereum as Preset, Chain::Bsc)]
        #[case::ethereum_on_arbitrum(EfficientPropFeedBuilder::ethereum as Preset, Chain::Arbitrum)]
        #[case::ethereum_on_robinhood(
            EfficientPropFeedBuilder::ethereum as Preset,
            Chain::Robinhood
        )]
        #[case::bnb_on_ethereum(EfficientPropFeedBuilder::bnb as Preset, Chain::Ethereum)]
        #[case::bnb_on_base(EfficientPropFeedBuilder::bnb as Preset, Chain::Base)]
        #[case::bnb_on_arbitrum(EfficientPropFeedBuilder::bnb as Preset, Chain::Arbitrum)]
        #[case::bnb_on_robinhood(EfficientPropFeedBuilder::bnb as Preset, Chain::Robinhood)]
        fn a_preset_does_not_build_for_another_chain(#[case] preset: Preset, #[case] chain: Chain) {
            let config = BookFeedConfig { chain, ..book_config() };
            let state_urls = ["https://state".to_string()]
                .into_iter()
                .filter(|_| matches!(chain, Chain::Ethereum | Chain::Bsc));

            let error = preset(config, "http://node".into())
                .state_urls(state_urls)
                .build()
                .unwrap_err();

            assert!(
                matches!(&error, FeedError::InvalidInput(message) if message.contains("preset")),
                "{error}"
            );
        }

        /// A storage-lane front this crate names nowhere is served from the caller's settings
        /// alone, here on Arbitrum: its deployment, one approved desk contract and one class gas
        /// figure. The feed finds that desk's listing itself, and quotes it at that figure.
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
                quote_layout: None,
                front: bytes(front),
                factory: bytes(factory),
                cell_codehash: Some(bytes32(desk_codehash)),
                implementations: vec![bytes(implementation)],
            };
            let config = BookFeedConfig { chain: Chain::Arbitrum, ..book_config() };
            let mut source = EfficientPropFeedBuilder::new(config, server.url(), deployment)
                .with_approved_desks([bytes(desk)])
                .class_gas([class_of(5)])
                .build()
                .unwrap()
                .source;
            source.clock = Arc::new(|| NODE_TIMESTAMP * 1000);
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
            assert_eq!(half.gas, BigUint::from(100_000u64));
        }

        /// Arbitrum and Robinhood run storage-lane fronts, served from the deployment a caller
        /// names, and whole-second `clockMode == 0` without reading BaseTime.
        #[rstest]
        #[case::arbitrum(Chain::Arbitrum, GasChain::Arbitrum)]
        #[case::robinhood(Chain::Robinhood, GasChain::Robinhood)]
        #[tokio::test]
        async fn arbitrum_and_robinhood_storage_fronts_serve_listings_in_clock_mode_zero(
            #[case] chain: Chain,
            #[case] expected_gas_chain: GasChain,
        ) {
            let listing = FakeListing::weth_usdc(1);
            let node = if chain == Chain::Arbitrum {
                FakeNode::arbitrum(vec![listing.clone()])
            } else {
                assert_eq!(chain, Chain::Robinhood, "unexpected storage chain {chain}");
                FakeNode::robinhood(vec![listing.clone()])
            };
            let now = node.timestamp * 1000;
            let server = node.spawn().await;
            let config = BookFeedConfig { chain, ..book_config() };
            let mut source =
                EfficientPropFeedBuilder::new(config, server.url(), storage_deployment())
                    .with_approved_desks(approved_storage_desks())
                    .usd_quote_tokens(HashSet::from([bytes(usdc_address())]))
                    .credit_listing(1, named_gas())
                    .build()
                    .unwrap()
                    .source;
            source.clock = Arc::new(move || now);
            known(&source);

            let snapshot = source.fetch().await.unwrap();
            let books = Arc::try_unwrap(snapshot.books).unwrap();
            assert_eq!(books.len(), 1);
            let book = books.values().next().unwrap();
            assert_eq!(book.component.chain, chain);
            assert_eq!(book.component.protocol_system, PROTOCOL_SYSTEM);
            let state = book
                .state
                .as_any()
                .downcast_ref::<EfficientPropState>()
                .unwrap();
            assert_eq!(state.gas_chain, expected_gas_chain);
            assert!(state.priced_block().is_none());
        }

        /// On Arbitrum and Robinhood `block.number` is the parent chain's block, which names no
        /// block of their own to the node. Every read after the first is pinned to the chain's
        /// own height, the one later polls are held to, and the reads of the book's later blocks
        /// are held to theirs, so a listing reading a print is served for its life. The book names
        /// no first block, which only a builder chain's does.
        #[rstest]
        #[case::arbitrum(Chain::Arbitrum)]
        #[case::robinhood(Chain::Robinhood)]
        #[tokio::test]
        async fn arbitrum_and_robinhood_doors_are_read_at_the_chains_own_block(
            #[case] chain: Chain,
        ) {
            let mut node = if chain == Chain::Arbitrum {
                FakeNode::arbitrum(Vec::new())
            } else {
                assert_eq!(chain, Chain::Robinhood, "unexpected storage chain {chain}");
                FakeNode::robinhood(Vec::new())
            };
            let listing = print_listing_on(&mut node, FENCE_PRINT, 60_000, None);
            let block = node.block;
            assert!(node
                .parent_block
                .is_some_and(|parent| parent != block));
            let now = node.timestamp * 1000;
            let life = node.life(now, BOOK_LIFE_MS);
            let server = node.spawn().await;
            let config = BookFeedConfig { chain, ..book_config() };
            let mut source =
                EfficientPropFeedBuilder::new(config, server.url(), storage_deployment())
                    .with_approved_desks(approved_storage_desks())
                    .approved_price_sources([APPROVED_SOURCE])
                    .usd_quote_tokens(HashSet::from([bytes(usdc_address())]))
                    .credit_listing(1, named_gas())
                    .build()
                    .unwrap()
                    .source;
            source.clock = Arc::new(move || now);
            known(&source);

            let snapshot = source.fetch().await.unwrap();

            let books = Arc::try_unwrap(snapshot.books).unwrap();
            let book = &books[&id(1).to_string()];
            assert_eq!(source.last_block.load(Ordering::SeqCst), block);
            assert!(!book
                .component
                .static_attributes
                .contains_key(VALID_FROM_BLOCK_ATTRIBUTE));
            assert_holds(&listing, state_of(&books, 1), &life);
        }

        /// On Arbitrum and Robinhood only `clockMode == 0` (whole-second timestamp) is valid; a
        /// front advertising Base's block-count mode (`clockMode == 2`) ends the feed fatally.
        #[rstest]
        #[case::arbitrum(Chain::Arbitrum)]
        #[case::robinhood(Chain::Robinhood)]
        #[tokio::test]
        async fn arbitrum_and_robinhood_reject_non_seal_clock_modes(#[case] chain: Chain) {
            let listing = FakeListing::weth_usdc(1);
            let mut node = if chain == Chain::Arbitrum {
                FakeNode::arbitrum(vec![listing])
            } else {
                assert_eq!(chain, Chain::Robinhood, "unexpected storage chain {chain}");
                FakeNode::robinhood(vec![listing])
            };
            node.clock.mode = 2;
            let now = node.timestamp * 1000;
            let server = node.spawn().await;
            let config = BookFeedConfig { chain, ..book_config() };
            let mut source =
                EfficientPropFeedBuilder::new(config, server.url(), storage_deployment())
                    .with_approved_desks(approved_storage_desks())
                    .usd_quote_tokens(HashSet::from([bytes(usdc_address())]))
                    .credit_listing(1, named_gas())
                    .build()
                    .unwrap()
                    .source;
            source.clock = Arc::new(move || now);
            known(&source);

            let error = source.fetch().await.unwrap_err();
            assert!(matches!(error, FeedError::Fatal(_)), "{error}");
        }

        /// How many books one poll of `node` publishes on `chain`, to a feed whose deployment
        /// names the desk contract code hash `named` and which approves desk 1 under it.
        async fn books_under(
            chain: Chain,
            node: FakeNode,
            named: B256,
        ) -> Result<usize, FeedError> {
            let now = node.timestamp * 1000;
            let server = node.spawn().await;
            let config = BookFeedConfig { chain, ..book_config() };
            let mut deployment = storage_deployment();
            deployment.cell_codehash = Some(bytes32(named));
            let mut source = EfficientPropFeedBuilder::new(config, server.url(), deployment)
                .with_approved_desks([bytes(desk_cell_with(1, named))])
                .usd_quote_tokens(HashSet::from([bytes(usdc_address())]))
                .credit_listing(1, named_gas())
                .build()
                .unwrap()
                .source;
            source.clock = Arc::new(move || now);
            known(&source);

            source
                .fetch()
                .await
                .map(|snapshot| snapshot.books.len())
        }

        /// On Base, Arbitrum and Robinhood the desk contract code hash is the deployment's own
        /// setting: a front answering the hash its deployment names is served, whatever the hash,
        /// its makers' desk contracts placed under it.
        #[rstest]
        #[case::base(Chain::Base, FakeNode::new)]
        #[case::arbitrum(Chain::Arbitrum, FakeNode::arbitrum)]
        #[case::robinhood(Chain::Robinhood, FakeNode::robinhood)]
        #[tokio::test]
        async fn a_storage_front_answering_the_desk_code_hash_its_deployment_names_is_served(
            #[case] chain: Chain,
            #[case] node_of: fn(Vec<FakeListing>) -> FakeNode,
        ) {
            let named = B256::repeat_byte(0xcc);
            let mut node = node_of(vec![FakeListing::weth_usdc(1)]);
            node.front_cell_codehash = named;

            let books = books_under(chain, node, named)
                .await
                .unwrap();

            assert_eq!(books, 1);
        }

        /// A front there answering another desk contract code hash than its deployment names
        /// ends the feed with nothing listed, as on Ethereum and BNB Chain.
        #[rstest]
        #[case::base(Chain::Base, FakeNode::new)]
        #[case::arbitrum(Chain::Arbitrum, FakeNode::arbitrum)]
        #[case::robinhood(Chain::Robinhood, FakeNode::robinhood)]
        #[tokio::test]
        async fn a_storage_front_answering_another_desk_code_hash_ends_the_feed(
            #[case] chain: Chain,
            #[case] node_of: fn(Vec<FakeListing>) -> FakeNode,
        ) {
            let named = B256::repeat_byte(0xcc);
            let mut node = node_of(vec![FakeListing::weth_usdc(1)]);
            node.front_cell_codehash = B256::repeat_byte(0x99);

            let error = books_under(chain, node, named)
                .await
                .unwrap_err();

            assert!(error.is_fatal(), "{error}");
            assert!(
                error
                    .to_string()
                    .contains("desk contracts of code hash"),
                "{error}"
            );
        }

        /// A preset builder.
        type Preset = fn(BookFeedConfig, String) -> EfficientPropFeedBuilder;

        /// A pinned set of code hashes holds both builds: code hashing to either passes, any
        /// other code is fatal.
        #[test]
        fn pinned_code_hashes_hold_both_builds_and_refuse_a_third() {
            let (standing, upgraded, third) =
                (&[1u8, 2, 3][..], &[4u8, 5, 6][..], &[7u8, 8, 9][..]);
            let reader =
                EfficientPropFeedBuilder::new(book_config(), "http://node".into(), deployment())
                    .with_implementation_code_hashes([
                        bytes32(keccak256(standing)),
                        bytes32(keccak256(upgraded)),
                    ])
                    .build()
                    .unwrap()
                    .source
                    .reader;
            let found = Address::repeat_byte(0x11);

            assert!(reader
                .check_implementation_code(found, standing)
                .is_ok());
            assert!(reader
                .check_implementation_code(found, upgraded)
                .is_ok());
            let error = reader
                .check_implementation_code(found, third)
                .unwrap_err();
            assert!(matches!(error, FeedError::Fatal(_)), "{error}");
        }

        /// A feed naming the implementation its front runs and the next one, each one's code hash
        /// pinned as a preset pins them, runs on when the front changes from the first to the
        /// second, and ends when it changes to a third.
        #[tokio::test]
        async fn a_feed_naming_two_implementations_runs_on_to_the_second_and_ends_on_a_third() {
            use std::sync::Mutex;

            use crate::pamm::protocols::efficient_prop::test_support::IMPLEMENTATION;

            const NEXT: Address = Address::repeat_byte(0x1b);
            const NEXT_CODE: &[u8] = b"the next front implementation";
            let node = FakeNode::new(vec![FakeListing::weth_usdc(1)]);
            let now = node.timestamp * 1000;
            let node = Arc::new(Mutex::new(node));
            let server = FakeNode::spawn_shared(Arc::clone(&node)).await;
            let named = EfficientPropDeployment {
                implementations: vec![bytes(IMPLEMENTATION), bytes(NEXT)],
                ..deployment()
            };
            let mut source = EfficientPropFeedBuilder::new(book_config(), server.url(), named)
                .with_approved_desks(approved_storage_desks())
                .credit_listing(1, named_gas())
                .with_implementation_code_hashes([
                    bytes32(keccak256(IMPLEMENTATION_CODE)),
                    bytes32(keccak256(NEXT_CODE)),
                ])
                .build()
                .unwrap()
                .source;
            source.clock = Arc::new(move || now);
            known(&source);
            let runs = |implementation: Address| {
                let mut node = node.lock().unwrap();
                node.implementation = implementation;
                node.pinned_implementation = implementation;
                node.implementation_code = NEXT_CODE.to_vec();
            };

            let on_the_first = source.fetch().await.unwrap().books;
            runs(NEXT);
            let on_the_second = source.fetch().await.unwrap().books;
            runs(Address::repeat_byte(0x99));
            let error = source.fetch().await.unwrap_err();

            assert_eq!((on_the_first.len(), on_the_second.len()), (1, 1));
            assert!(error.is_fatal(), "{error}");
            assert!(
                error
                    .to_string()
                    .contains("implementation"),
                "{error}"
            );
        }

        /// With code hashes pinned, the implementation a poll finds has its code read the first
        /// time, and the feed serves where it hashes to one of them, reading it no more; code
        /// hashing to none ends the feed, as a preset given a node of another chain does. With
        /// none pinned, no code is read.
        #[rstest]
        #[case::its_code(Some(keccak256(IMPLEMENTATION_CODE)), true, 1)]
        #[case::other_code(Some(B256::repeat_byte(0xed)), false, 1)]
        #[case::none_pinned(None, true, 0)]
        #[tokio::test]
        async fn a_pinned_implementation_code_is_read_once_and_held(
            #[case] pinned: Option<B256>,
            #[case] served: bool,
            #[case] reads: usize,
        ) {
            let node = FakeNode::new(vec![FakeListing::weth_usdc(1)]);
            let code_reads = Arc::clone(&node.code_reads);
            let now = node.timestamp * 1000;
            let server = node.spawn().await;
            let mut source =
                EfficientPropFeedBuilder::new(book_config(), server.url(), deployment())
                    .with_approved_desks(approved_storage_desks())
                    .credit_listing(1, named_gas())
                    .with_implementation_code_hashes(pinned.map(bytes32))
                    .build()
                    .unwrap()
                    .source;
            source.clock = Arc::new(move || now);
            known(&source);

            for _ in 0..2 {
                match source.fetch().await {
                    Ok(snapshot) => {
                        assert!(served);
                        assert_eq!(snapshot.books.len(), 1);
                    }
                    Err(error) => {
                        assert!(!served, "{error}");
                        assert!(matches!(error, FeedError::Fatal(_)), "{error}");
                        break;
                    }
                }
            }

            assert_eq!(code_reads.load(Ordering::SeqCst), reads);
        }

        /// A pinned implementation code hash must be one.
        #[test]
        fn an_implementation_code_hash_of_another_length_does_not_build() {
            let error =
                EfficientPropFeedBuilder::new(book_config(), "http://node".into(), deployment())
                    .with_implementation_code_hashes([Bytes::from(vec![0xed; 31])])
                    .build()
                    .unwrap_err();

            assert!(
                matches!(&error, FeedError::InvalidInput(message) if message.contains("code hash")),
                "{error}"
            );
        }

        /// A feed from the BNB Chain preset needs a state URL, approves no price source, and values
        /// books in USD1 beside the chain's curated stablecoins.
        #[test]
        fn a_feed_from_the_bnb_preset_needs_a_state_url_and_values_usd1() {
            let config = BookFeedConfig { chain: Chain::Bsc, ..book_config() };
            let builder = || EfficientPropFeedBuilder::bnb(config.clone(), "http://node".into());

            assert!(builder().price_sources.is_empty());
            let mut usd = usd_stablecoins_for_chain(Chain::Bsc).unwrap();
            assert!(usd.insert(bytes(BNB_USD1)));
            assert_eq!(builder().usd_quote_tokens, usd);
            let error = builder().build().unwrap_err();
            assert!(
                matches!(&error, FeedError::InvalidInput(message) if message.contains("state URL")),
                "{error}"
            );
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
            use crate::pamm::protocols::efficient_prop::state::FillReads;

            let now_ms = NODE_TIMESTAMP * 1000;
            let assembler = EfficientPropBookAssembler {
                through_fallback: false,
                book_config: book_config(),
                usd_quote_tokens: Arc::new(HashSet::from([bytes(usdc_address())])),
                landing_ms: 2_000,
                gas_chain: GasChain::Base,
                class_gas: Vec::new(),
            };
            let read = DoorsRead {
                block_number: 100,
                timestamp: NODE_TIMESTAMP,
                until_ms: now_ms + 30_000,
                lead_ms: 0,
                block_lives: false,
                head_ms: None,
                answered_at_block: true,
                outcome: PollOutcome::Sampled,
                priced: None,
                doors: vec![DoorRead {
                    listing: 1,
                    door: door_of(1),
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
                    runs_out_ms: now_ms + 30_000,
                    bid_holds,
                    ask_holds: true,
                    bid_until_ms: now_ms + 10_000,
                    ask_until_ms: now_ms + 30_000,
                    reads: FillReads::Word,
                    pair: PairPlace::HookPair,
                    pool_code_version: None,
                    hooks_gas: 0,
                    credit: None,
                    named_gas: Some(named_gas()),
                    pool_lacks: (false, false),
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
}
