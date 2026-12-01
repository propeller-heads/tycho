# tycho-simulation

Off-chain DeFi protocol simulation library. Computes swap outputs, spot prices, and price impact
for any protocol indexed by Tycho.

## Key Modules (`src/`)

- **`protocol/`**: Consumer-facing models — `ProtocolComponent`, `Update`, and the crate's error
  types. The `ProtocolSim` trait itself lives in `tycho-common` (`simulation/protocol_sim.rs`)
- **`evm/simulation.rs`**: `SimulationEngine` — runs EVM transactions via `revm`
- **`evm/engine_db/`**: Database backends (`SimulationDB` in-memory, `TychoDB` RPC-backed)
- **`evm/decoder.rs`**: `TychoStreamDecoder` — turns feed snapshots into `ProtocolSim` instances.
  **A new protocol must be registered here** to be decodable
- **`evm/stream.rs`**: Tycho feed integration — wires the decoder onto a live `FeedMessage` stream.
  Rounds that carry no block (empty `state_msgs`) are skipped after the `StreamEndPolicy` check
  and never reach the decoder, which fails on them
- **`evm/pending.rs`**: `TxDeltaIndexer` implementation — replays in-flight blocks to produce
  pending-state deltas
- **`evm/protocol/filters.rs`**: Public pool filters consumers pass when registering protocols
- **`evm/override_stream/`**: live per-block VM state overrides for pAMMs — generic
  `StateOverrideProvider`/`OverrideSnapshot` core plus the Titan quote-stream provider; pools
  resolve the latest snapshot on every simulation and can fall back to indexed state per the
  snapshot's `FailurePolicy`
- **`evm/protocol/`**: Protocol implementations
  - **Native** (`uniswap_v2/`, `uniswap_v3/`, `uniswap_v4/`, `ekubo/`, `ekubo_v3/`, `cowamm/`,
    `aero_basic/`, `aerodrome_v1/`, `aerodrome_slipstreams/`, `velodrome_slipstreams/`,
    `pancakeswap_v2/`,
    `ramses_v3/`, `ring_swap_v2/`, `lunarbase/`, `native_wrapper/`, `sky/`, `etherfi/`,
    `erc4626/`, `rocketpool/`, `pancakeswap_infinity_bin/`): Pure Rust math, no EVM execution.
    `aerodrome_slipstreams/` also serves Robinhood `up_v3` and AERO v1.1 `aero_cl` pools; for
    `aero_cl` the fee comes from the pool's swap hook (`utils/slipstreams/aero_hook_fee.rs`)
    instead of a dynamic fee module.
    `cpmm.rs` / `clmm.rs` / `safe_math.rs` / `u256_num.rs` / `utils.rs` are shared math helpers,
    not protocols. Uniswap V4 hook handlers register per `(Chain, hook address)` in
    `uniswap_v4/hooks/hook_handler_creator.rs`; the generic VM fallback covers only Ethereum and
    Unichain, Pons V2 is the native handler for Robinhood, PancakeSwap Infinity's
    `CLAlphaHook` (`pancakeswap_clalpha/`) is the native handler on BSC, and Montra's
    `LaunchHook` (`montra/`, `uniswap_v4_hooks` pools of the with-hooks package's Elysium
    manifest) is a native handler on Elysium, as is the Ascend launchpad hook (`ascend/`).
    A handler can price itself without simulation
    through the optional `HookHandler` methods `spot_fees`, `max_amount_in`, `check_swap_outcome`
    and `swaps_from_empty_range`; their contracts, and which of them must be answered together,
    are in `hooks/hook_handler.rs`, as is `handler_after_swap`, which carries a hook's own
    storage writes into the state a quote returns. A registered handler is
    instantiated whatever the hook address bits say, and decides which callbacks run through
    `HookHandler::has_permission`, because Infinity keeps permissions in the pool key. The
    `pancakeswap_infinity_cl_hooks` system skips the address-bit check entirely, so its pools fail
    to decode without a chain or registered handler. Hooks whose
    behavior depends on time get the execution block through `HookHandler::apply_block`, which
    `UniswapV4State::apply_block` forwards. The Uniswap v3 and v4 states and
    the v3 forks (`ramses_v3/`, `aerodrome_slipstreams/`, `velodrome_slipstreams/`) cache the swap
    steps they already took (`utils/uniswap/swap_step_cache.rs`), shared by their clones: code
    that changes a state's price, tick, liquidity, fee or ticks must start an empty step cache,
    and changes ticks only through `Arc::make_mut`
  - **Hybrid** (`fluid/`, `balancer_v3/`, `curve/`): native Rust quote math over VM-indexed pool
    state (each has both `state.rs` and `vm.rs`)
  - **VM** (`vm/`): Generic Solidity adapter (`TychoSimulationContract`) executed in `revm` for
    protocols without a native implementation
  - `ProtocolStreamBuilder::via_fallback_router(name)` publishes a registered exchange's
    components as `fallback:{name}` (id, attributes and decoder unchanged), so a natively indexed
    `IPropAMM` venue executes through the PropAMM fallback router. A stream publishes each venue
    on one path only; `build` fails when `name` is not a registered exchange.
- **`snapshot_feed/`**: latest-value snapshot feeds, both ends, generic in the snapshot and the
  error.
  - `SnapshotFeed` is the contract: `run(publisher)` consumes the source and publishes through a
    `Publisher<Self::Snapshot>` until it ends with `Result<(), Self::Error>`. Its associated
    types carry the bounds every consumer needs (`Snapshot: Send + Sync + 'static`, `Error:
    Send + 'static`)
  - `Publisher` has one public method, `publishing(max_age, snapshots)`, and a crate-private
    constructor only the three consumer types call, so reading a feed is the only way to run
    one. Its `Drop` withdraws whatever a feed leaves behind, and `publisher.rs` withdraws a
    snapshot that goes `max_snapshot_age` without a refresh
  - the consumer types spawn the feed — hence `spawn`, not `new` — and abort it when dropped.
    `SnapshotFeedStream` yields `Published` / `Withdrawn` and, last, `Ended(SnapshotFeedOutcome)`
    (`RanOut`, `Failed(E)`, `Panicked(String)`); `SnapshotFeedStreams` keys any number of those
    by label, is itself a `Stream` of `(label, event)`, and hands a feed back from `add` when the
    label is taken; `SnapshotFeedWatch` hands out `watch::Receiver` clones for a consumer that
    prices on demand, with `ended()` for the outcome a bare `None` cannot express — reported
    once, then pending forever, so it sits in a `select!` arm. `Ended` is an event because the
    keyed set needs it per feed
  - behind the `book-feeds` feature, the transport loops that build a feed from a provider's
    source, with `snapshot_feed::errors::FeedError` as their error: `ws::run_ws_feed` drives a
    `WsSource` (`request` + `decode`), `http::run_http_poll_feed` an `HttpSource` (`fetch`),
    each with its tuning type beside it (`WsFeedConfig`, `HttpFeedConfig`; no `Default` — spread
    from the builder's `default_feed_config()`). They publish what the source yields, count
    failures and back off (`failures.rs`), and name no venue: the `snapshot_feed{provider}` span
    comes from `SnapshotFeedStream::spawn(provider, feed)`, so a venue is spelled once
  - both loops are public, so a crate outside Tycho implements a source and gets the shared
    reconnect or poll, backoff and staleness handling: `run_ws_feed`, `WsSource`, `WsPayload` and
    `default_ws_feed_config` in `snapshot_feed/ws.rs`; `run_http_poll_feed`, `HttpSource`,
    `default_http_feed_config`, `fetch_json` and `RefusalCheck` in `snapshot_feed/http.rs`. Each
    source trait's contract is documented in its module
- **`book/`**: the shared layer for off-chain market-maker venues, whose pricing arrives as a
  complete book rather than as chain state. A feed publishes `BookSnapshot<A>` (a provider's whole
  set of `Book`s at one anchor — `ReceivedAt` for every feed here; a block-anchored feed would pick
  another `A`), and a `Book` is one book's simulate-ready component + state, plus the provider's
  `updated_at` where it reports one: a pair for Bebop, Euclid, Native, Metric and BaiBai, a pair and one
  market maker for Hashflow and Liquorice, whose firm quote comes from the maker it is asked of. A
  provider's `*Feed` implements `SnapshotFeed` directly, with a `run` that calls one of the two
  loops and nothing else. `BookFeedConfig` (chain, tokens, minimum book TVL in USD) is what every
  book feed needs whatever transport it runs on, and is the first argument of every feed builder;
  `BookFeedStreams`/`BookFeedEvent` are `SnapshotFeedStreams`/`SnapshotFeedEvent` with the book
  types filled in
  - **`book::{levels,sim,component,tvl,wire,all_pairs}`**: what level-based venues share —
    `Levels`, the validated ladder every venue decodes its wire format into at ingestion (`fill`,
    `invert`, `notional`, `average_price`), the direction/scaling/limit pieces every such
    `ProtocolSim` impl needs, the component ids and builders (per pair, and per maker and pair),
    pricing a book's notional in USD through the other pairs the same response carried, and `wire`'s
    `SkipInvalidEntries` and `EntryReader`, which drop a venue's bad entries and fail only when none
    survive. `PairState` is what a book's state answers with: its two tokens and the directions it
    has levels on, which a component carries as its `swap_directions` static attribute
    (`book::{SWAP_DIRECTIONS_ATTRIBUTE, decode_swap_directions}`) wherever its token list does not
    already read as them — one side of a book, or neither, and every all-pairs component.
    `all_pairs` is the opt-in layout (`all_pairs()` on the five RFQ builders, taking the `QuoteRule`
    on the two that name their makers) that publishes a venue as one component for every pair it
    prices: `AllPairs<P, T>` holds the per-pair states the other layout would publish, picks the
    best book still allowed to quote under the component's `QuoteRule` (`once_per_maker`,
    `once_per_venue`), and records a `PairFill` (signer, total input and output of the pair and
    direction) in the state the swap returns. A caller that splits an order merges all swaps on
    one pair and direction into one swap and one firm quote, so a swap on a filled pair is priced
    as the continuation of that merged swap (the best book for the merged input, less the output
    already paid, at zero gas), while any other pair or direction has the fills' signers spent
    under the rule. `PricesAfterFill` (backed by `Levels::marginal_price`) gives the price of the
    next unit after a fill. `T` is how the venue counts turns — `SignedByMakers` where it names
    the maker behind each book, `SignedByVenue` where it signs its own quotes and so has no rule
    to pick, which is why only the first pair of builders takes one. A venue's `<Venue>AllPairsState` is a newtype over `AllPairs<P, T>`,
    because `#[typetag::serde]` registers concrete types; the `all_pairs_state!` macro declares it
    from those two types, so the five differ only in them and in what a venue refuses before a
    book is picked (`RefusesQuote::check_amount`). A book reporting no direction is left out of
    the state, so its tokens and its directions agree
  - **Prices feed and book assembler (Bebop, Euclid, Hashflow, Metric)**: `<Venue>PricesFeed` in
    `feed.rs`, built by `<Venue>PricesFeedBuilder`, streams or polls the venue and publishes
    `<Venue>Prices` (`models.rs`, serde), needing only the chain and credentials.
    `<Venue>BookAssembler::books(prices)` in `source.rs` turns prices into the books the `*Feed`
    publishes; `<Venue>BookAssemblerBuilder` in `feed.rs` makes it from the book settings, and
    `<Venue>FeedBuilder::with_assembler` hands it to a feed. The `*Feed`'s book source holds both
    halves. `Levels` and `PriceLevel` are re-exported from `book` because the price types expose
    them
  - Per provider: `feed.rs` (the `*Feed`, the `*PricesFeed` and the `*BookAssemblerBuilder`
    where there are ones, and their builders), `client.rs` (everything that talks to the venue —
    its endpoints, its credentials, one pooled `reqwest::Client`, and every request:
    the book poll or WebSocket handshake the feed needs and, where the venue signs quotes, the
    binding-quote request the states make), `source.rs` (what to make of the answers — decoding,
    orientation, TVL normalization, building components and states), `state.rs`, `models.rs` and
    a module-level `PROTOCOL_SYSTEM` constant. No source holds a credential or builds a request:
    it asks its client. A venue that names the chain in its requests lists the ones it serves as a
    `<Venue>SupportedChain` in its `models.rs`, which `build()` resolves the configured `Chain`
    into, failing `Fatal` when it is not one of them; a venue addressed by a chain id alone keeps
    no such list, and its client instead recognises that venue's own refusal in the body of a
    failing response (`snapshot_feed::http::RefusalCheck`, passed to the fetch), which makes it
    the `Fatal` that ends the feed rather than a failure worth retrying. Feeds that price book TVL
    off their own levels also take the USD quote-token set
    (`book::quote_tokens::usd_stablecoins_for_chain` is the curated default); how a venue's books
    are oriented and deduplicated is that provider's business, decided in its `source.rs`
- **`rfq/`**: the book feeds that need binding quotes at execution time (Bebop, Euclid, Hashflow,
  Liquorice, Native) — their clients are shared via `Arc` by the emitted states, which request
  signed quotes through `IndicativelyPriced`; the crate-private `RFQError` covers the quoting layer
  and never reaches a public signature. Credentials are constructor arguments of the feed builders;
  the library never reads the environment. `with_fallback_router()` on the Bebop, Hashflow,
  Liquorice and Native builders (and Metric's, in `pamm/`) stamps components
  `fallback:rfq:{venue}` instead, so tycho-execution routes their swaps through that venue's
  fallback router; off by default. The Native and Liquorice routers are not deployed yet. The
  fallback routers trade ERC20s only, so Native's fallback feed offers no native-token books
- **`pamm/`**: book feeds for pAMMs — venues priced off-chain but executed directly against
  the pool, no binding quote (Metric and BaiBai; their states do not implement
  `IndicativelyPriced`, and each client is held by the feed alone rather than by every state).
  Metric polls the venue's API; BaiBai reads its on-chain curve over JSON-RPC (one batch per
  poll: a Multicall3 call, and each proxy's implementation slot, checked against the
  implementation it is pinned to) and prices it with the contract's arithmetic, at the fee the
  entrypoint reports for the taker, read every poll: Tycho's Base router unless
  `BaibaiFeedBuilder::taker` sets another. BaiBai has no venue API, so instead of the
  per-provider `client.rs`/`source.rs`/`models.rs` split it has `reader.rs` (the batch read and
  its decoding), `math.rs` (the CurveBook's arithmetic) and `feed.rs` (the feed, its builder and
  the book assembly), beside `state.rs`; its tests run on `test_support.rs` (the recordings and a
  fake node) and `testdata/` (the recordings and `record_fixture.py`, which makes them).
  `efficient_prop/` serves the Efficient PropAMM listing doors on Ethereum, Base and BNB Chain (Base
  samples the doors at the head, Ethereum and BNB Chain at the next block): one `IPropAMM` door per
  listing and one book per door (the door in `pamm_address`, the listing's tip cap in
  `tip_cap_wei`), filled by the generic `PropAMMSwapEncoder` and `PropAMMExecutor`, or on Ethereum
  by default through `PropAMMFallbackRouter` (`fallback:pamm:efficient_prop`). Nothing of the
  venue's pricing is ported: `reader.rs` finds the doors (the front's `doorView` scan, each door the
  factory's CREATE2 child) and samples each door's own `quote`; `overrides.rs` reads the next
  block's state maps (`titan_getPammStateOverrides`), since a maker's update lands only in a
  builder's block (`Cadence`: Ethereum's slots, BNB Chain's 450 ms blocks); `slots.rs` is the quote
  contract's slot rule; `ladder.rs` quotes the samples exactly and along floored chords, nothing
  outside them; `state.rs` holds the gas and each side's deadline; `desks.rs` the approved makers;
  `telemetry.rs` the feed's metrics (polls by outcome, listings covered or not by reason, the node's
  answer age). `mod.rs` documents every rule; what a change must keep:
  - a listing is served only where its maker's desk contract is approved (`with_approved_desks`,
    or the list at `with_approved_desks_url` while its last read is fresh; neither: nothing is
    served, and a read that fails brings no desk in), its price sources are in
    `approved_price_sources`, and the front runs an allow-listed implementation
  - a swap is never charged above what its fill costs its transaction: sent direct, on Ethereum
    only figures measured on the listing's own pair (`ETHEREUM_MEASURED`), or the gas
    `credit_listing` names for it (required for a credit listing, a stock listing and any other
    pair); on Base and BNB Chain only the gas `credit_listing` names; a listing with neither is
    left out (`has_gas`). On Ethereum every listing settles through the fallback router by
    default and is charged its cheaper branch (`FALLBACK_SWAP_GAS`), needing no figure of its own
    but a stock listing's named gas; a listing with a credit mode is always sent direct
    (`pamm:efficient_prop`, its named gas), since the router's quote runs its route again;
    `without_fallback_router()` sends every listing direct, and Base and BNB Chain refuse the
    router (its figures are Ethereum's). The charge stays that floor: what a fill is expected to
    cost and what its call adds to a gas limit go out as data beside it (`expected_gas`,
    `gas_limit_addition`, `GasOutlook`), each only where a figure measured on the listing states
    it, never under and never over: a listing with a credit mode names no expected gas, and an
    addition only from the dearest fill `credit_listing` names (`CreditGas::most_before_refunds`),
    not from a charge
  - a size is quoted only where the door answered it at the read, in every block of the book's
    life; a component names that life in `valid_from_block`, `bid_valid_until_ms` and
    `ask_valid_until_ms`. A side on a depth post is also asked at each rung boundary its walk
    crosses (`RungPost`, record words 8 and 9 for the fill memory): sizes only, never prices; a
    credit listing keeps the grid
  - a poll asks no door only where everything the doors' answers are read from equals the last
    sampled poll's (`SampledOn` in `reader.rs`): the head's hash and number, the next block's
    number and second, the whole state override sent, each listing taken with its `doorView`
    bytes and its record's and desk's words, the implementation. Whatever a door's calls are
    newly derived from joins that key. The doors' requests name their block by the head's hash
    (EIP-1898), and a read is kept only where they did and the node answered all of it
    (`Answered`); a node that names no block hash, or refuses one, is asked every door by number.
    Only a refusal of the form itself (JSON-RPC -32602 or -32601) counts against the hash form,
    and never for the reader's life: three in a row set it aside for 32 heads (`HashForm`)
  - a next-block poll reads the latest header first and its listings and words at that hash
    (`read_head`); `batch` answers a request naming a block by hash with no override from what
    the node answered there before (`HeadAnswers`, one block), so a poll at a head already read
    sends the header alone, or the doors' requests alone. Never key it by number or a tag, and
    never keep a request under an override; a node naming no latest hash, or refusing one, reads
    its listings at the latest block for 32 heads
  - the quote layout, front, factory, desk contract code hash and allow-list are builder
    arguments (`EfficientPropDeployment`); the one place that writes them down is the chain's
    preset: `EfficientPropDeployment::ethereum()`, the deployed front as `testdata/`'s recordings
    hold it (a test holds the two equal), `base()` from Base's deployment record and `bnb()` from
    BNB Chain's protocol record (a test holds each desk contract code hash to its record's first desk),
    which `EfficientPropFeedBuilder::ethereum`, `base` and `bnb` build on with the deployment's
    price sources (none on BNB Chain, whose one registered source is the caller's to approve).
    No other code reads them as constants; `with_door_code_hash` pins the doors'
  - BNB Chain has no `PropAMMExecutor`, so its books are simulated and cannot be encoded. The
    Base and BNB Chain paths run in the offline tests, and against the deployed fronts in ignored
    tests
  Its tests run on `test_support.rs` (a fake node, and a node replaying `testdata/`'s polls
  recorded from local forks of Ethereum holding the deployed contracts, checked wei for wei).
  The line to `rfq/` is the counterparty: a maker who can decline a specific trade after pricing
  it makes an RFQ, a pool that fills any taker with fresh price data makes a pAMM
  - **`pamm/protocols/flamm/`**: Efficient pools, read from the chain instead of a venue API.
    `FlammFeed` polls the configured factories' pools over JSON-RPC and quotes each pool's hook
    pair as a ladder of the pool's own `previewSwap` answers at one block, asked as Tycho's
    router, by one `eth_call` per pool of a sampler the node runs by state override
    (`assets/FlammSampler.sol`, never deployed, never reverts). It publishes one `flamm_pair`
    book per pool with the pool as `pamm_address`, for the generic `PropAMMSwapEncoder` and
    `PropAMMExecutor`. Nothing of the pools' pricing is ported; `mod.rs` and each file's module
    docs hold the rules. What a change must keep:
    - a pool is served only where its hook class and price feed are listed (`hook_classes`,
      `price_feeds`, `price_feed_code_hashes`) or it is named (`pools`); a builder without lists
      refuses to build, and a pool a front prices is never served
    - `ladder::settle` turns a direction's answers into rungs by their route labels; a rung is
      the pool's answer less the haircut; a swap leaves its own side empty until the next poll.
      `guard.rs` keeps one piece of a ladder whose output a venue holding a minimum position
      lends. Both rules have shared vectors in `testdata/`, pinned by hash
    - gas is never over what a fill costs inside the pool's `swap()` net of its refund: the least
      base of `gas_table.rs` (generated from measured fills, never edited) over the cells the
      reads allow, the legs read on every walk among them; a pool is served only on the two
      tokens its venues' kinds were measured on (`MEASURED_POOLS`)
    - `reader.rs` classes a node's error as not run, skipped or missed, never as the pool's; a
      pool that reverts a view is set aside with a growing backoff; books are reused only for
      the same block hash
    - the sampler's runtime and the fake pool's (`testdata/MaxOfTwoPool.sol`) come from
      `assets/build_sampler.py` (solc 0.8.33, via IR, paris, no metadata; `--check` verifies the
      committed bytes); `sampler_run.rs` runs the sampler's bytes on revm against the fake pool
      and pins both runtimes' and sources' keccaks
- **`price_level_stream/`**: Titan pAMM price level stream — `PriceLevelStreamBuilder` turns the
  Titan WebSocket's price level messages directly into `Update`s (no indexer feed
  round-trip); `PriceLevelStreamState` quotes by interpolating its quotes, records each swap's
  fill so a later swap on the same direction continues it (the caller merges swaps on one
  direction into one; the other direction is refused), and refuses to quote
  once its message is one slot old (`quotable_until`, monotonic, never serialized, ignored by
  `eq`; `without_quote_guard` on the builder turns it off for slow quoters). A message carries one
  flat `books` list — one book per venue and pair, priced in human units as float
  `price`/`cumVolume` levels, with both assets named by address in `token1Address`/`token2Address`
  — so `convert.rs` derives the integer quotes the states serve: `resolve_book_tokens` looks the
  two addresses up and `quotes_for_book`
  turns the bids into the `token1 -> token2` quotes and the asks into the reverse, converting the
  sides independently so a rejected one never costs the other. `tracker.rs` groups the books per
  venue and feeds the freshness machinery below unchanged. Resolution is fail-closed: a pair
  prices only if both addresses are in the consumer's token map, which also supplies the decimals.
  The book's `token1`/`token2` symbols are display labels read for the DEBUG logs alone, never
  resolved — so a token calling itself `WBTC` neither captures another asset's quotes nor keeps
  it from being served. Messages are best
  effort, so `tracker.rs` never removes a component because a message omits it. It gives every
  component its own deadline and emits `removed_pairs` only when the component's data is
  `stale_after` old; the next accepted message carrying the component re-adds it. Messages are
  accepted only if their stream `ts` is younger than `stale_after`, not more than one slot
  in the future, not older than the newest accepted one (equal allowed), and their block neither
  regresses nor jumps more than one block per elapsed slot plus 2; the block frontier lives in
  `ServingState::Serving`, so it exists only while something is served. The message's beacon
  `slot` carries no freshness decision, so a message without it is judged like one carrying it.
  The windows and their defaults are listed under `# Freshness contract` in
  `price_level_stream/mod.rs`; every window is a multiple of `SLOT` in `mod.rs`; the
  `stale_after` setter caps its value at `MAX_STALE_AFTER` (one hour). `build()` is an
  `async_stream` loop that selects over messages and a timer set to the earliest component
  deadline, and the only place that reads a clock: the tracker gets both clocks injected through
  `Now`. `titan.rs` reconnects when no message parses within the idle timeout; pings,
  unparsable text and the consumer's own pauses between polls do not count. `telemetry.rs` emits
  `price_level_stream_*` metrics through the `metrics` facade, with label values as enums
  (`BufferEvent` in `overrides.rs`, `EntryRejection` in `titan.rs`, the rest in `telemetry.rs`)
  and a message-age histogram (`frame_age_seconds`) at acceptance;
  `skipped_books_total{reason}` counts the books left unpriced
  (`unadmitted_token`, `malformed_address`, `one_asset_pair`) and `rejected_sides_total{reason}` the
  sides dropped whole (`unsupported_level`, `non_finite_amount`, `zero_amount`,
  `conflicting_knots`). Per-venue series and every one of those reasons start at zero, and no
  label carries a streamed value except the address of an auto-detected venue — a token address
  or symbol never becomes a label, only a DEBUG log field. Components are identified as
  `pricelevelstream:{pamm}`, where `{pamm}` names the venue's **canonical public identity**: the
  address a swap goes to. `config.rs`'s `PAMM_ADDRESS_ALIASES` normalizes every boundary onto it —
  incoming book `quoteAddress`es as well as the addresses handed to `add_pamm`/`deny_pamm`, either
  of which may name either address (today's two entries are Kipseli, streamed under `0xc9a9…` and
  executed at `0x71e7…`, and Metric, streamed under `0xe844…` and executed at `0x99ab…`).
  Component ids, venue names, gas costs, denial and the `pamm_address`
  attribute therefore always carry the public identity, never the streamed one; `maker` is
  recorded nowhere. A
  new builder serves nothing: `with_known_pamms` registers the known-good venues and denies
  known-unexecutable ones, `add_pamm` registers individual ones, `deny_pamm` excludes one
  (dropping any registration and blocking auto-detection), and opt-in auto-detection
  additionally serves unknown venues under their address (`pricelevelstream:{0xaddress}`), at
  most 64 per process. Precedence: between `add_pamm` and `deny_pamm` for the same venue the
  later call wins, whichever of its addresses each named; `with_known_pamms` defaults never
  override either, regardless of call order.
  By default `build` emits every venue under `fallback:{pamm}`, so tycho-execution routes their
  swaps through `TychoFallbackRouter` (retry on a solver-named fallback pool when the venue
  reverts); `without_fallback_router` keeps every venue on the direct `pricelevelstream:` path.
  Consumers cannot tell a stale removal from a retired venue. Venues may overlap with other
  integration paths of the same liquidity (e.g. `vm:fermiswap`) — consumers must deduplicate by
  venue where double-counting matters.
  `build` also opens a **second Titan socket** by default, the quote stream
  (`pamm_quote_stream_v2`), carrying the account state Titan simulated each venue on:
  - `quote_stream_endpoint` or `TITAN_PAMM_QUOTE_STREAM_URL` sets its endpoint, and
    `without_simulation_overrides` turns it off.
  - `titan.rs` validates each venue entry on its own and refuses it whole (`EntryRejection`).
    `overrides.rs`'s `OverrideBuffer` stores accepted entries under the venues the tracker serves
    and matches them to books by quote sequence; its module doc states the matching rule and the
    slot window. `tracker.rs` attaches the match to the state as
    `Option<Arc<PammSimulationOverrides>>` (`simulation_overrides()`), serialized as `overrides`.
  - Invariants: quoting never reads the overrides; nothing on this path removes a component or
    shortens a quote's validity, and the stream never waits on the quote stream socket; both
    sockets normalize venue addresses through `PAMM_ADDRESS_ALIASES`; quote sequences (`u128`)
    are never serialized; `eq` compares the overrides' block and account addresses, never their
    values.
  - `telemetry.rs` documents every metric of this path, and the solver page
    (`docs/for-solvers/price-level-stream.md`) lists them with their baselines.

  This path is the price level stream's own; `evm/override_stream/` is the separate
  per-simulation override path of the `vm:` protocols.

## Simulation Approaches

**Always prefer native.** If a protocol's behaviour can be ported to Rust, it should be. VM is a
fallback for protocols too complex to port, not a default.

1. **Native** — pure Rust math; fastest. Use whenever the protocol logic can be expressed in Rust.
2. **Hybrid** — native Rust math for swap calculation, but reads/updates pool state via the local
   VM (`SimulationDB`). Use when the swap logic can be ported but state is complex to track
   independently. Examples: Fluid V1, Balancer V3, Curve. A hybrid keeps VM-shaped indexing (the
   indexer tracks full contract storage); only the quote path changes. The `vm:` prefix of a
   `protocol_system` tells users that quotes run through the VM, so a new hybrid that quotes
   natively takes a key without it. An existing `vm:` protocol whose quotes move to native keeps
   its key until a deliberate rename, which ships as a deployment-breaking change of its own.
3. **VM** — Solidity adapter in `revm`; works for any EVM protocol but is slower and requires an
   adapter contract in `protocols/adapter-integration/`. Use only when native is not feasible.
4. **RFQ** — off-chain quotes via API; for protocols that cannot be simulated on-chain at all.

## Pending-block state for hybrid/VM protocols

Nothing on the pending path writes to the VM database, so a protocol whose `delta_transition`
re-reads the VM quotes a pending block against confirmed state. Fluid and Curve close that gap
the same way:

1. A `TxDeltaIndexer` implementation — which lives in the consuming repo, not here — builds
   `evm::simulation::PendingOverrides` (storage, native balances and block environment) from the
   accounts a `PendingBlock` carries.
2. It reads the protocol's state under those overrides (`fluid::call_resolver`,
   `curve::read_pool_readings`) and puts the result in a state-delta attribute
   (`pool_reserves_adjusted`, `pool_state_adjusted`).
3. `delta_transition` branches on that attribute and rebuilds from it, falling back to the VM read
   when it is absent.

Reading under the pending block's own number and timestamp matters: anything with on-chain time
math (Fluid's expanding limits, Curve's ramping `A()`) is wrong under the parent block's clock.

`apply_deltas_ephemeral` also sets each extractor's account deltas as `PendingOverrides` on the
pools linked to a written account through `contracts_map`. Only Uniswap V4 states read them: a
hooked pool prices from its hook's storage. It sets them only on pools whose protocol system is
the extractor's key in `pending_deltas`, so the extractor's indexer must emit the writes to every
account those pools read. Without this rule, a write to a token contract linked to Curve, V4 hooks
and Fluid pools would make the decoder rebuild every Fluid pool from confirmed state, one EVM call
per pool. Another extractor's override set would also replace a V4 pool's own.

## Features

| Feature | Default | Contents |
|---------|---------|----------|
| `evm` | yes | `revm`, `SimulationEngine`, all EVM protocol impls |
| `book-feeds` | yes | The off-chain book feeds: `snapshot_feed`'s transport loops, `book/`, `rfq/`, `pamm/` (implies `evm`). The `SnapshotFeed` trait is unconditional |
| `price-level-stream` | yes | Titan pAMM price level stream client |
| `network_tests` | no | Gates tests that require live network access |
| `proptest` | no | The generators of `evm::protocol::checkable`, built on proptest: `StateCases`, the `Domain` trait with the shared domains, and each state's `StateCases` implementation. `LimitKind` and `CheckableState` sit beside them without the feature. `tycho-test/tests/state_properties.rs` checks the states its `state_properties!` call names |

## Conventions

- `fmt` and `clippy` run on `+$RUST_NIGHTLY`, builds and tests on the `rust-toolchain.toml` stable
- `rstest`: name each parametrised case with `#[case::descriptive_name(...)]`
- A `tracing` span whose fields identify what an event is about (`snapshot_feed{provider}`,
  `quote_request{...}`) is `error`-level: a span the subscriber's filter rejects is never entered,
  so its fields attach to nothing and a `warn!` inside it prints bare. Spans that only time work
  stay fieldless at `debug`
- Mark every test that hits external services `#[ignore = "Requires RPC_URL ..."]`. CI runs
  `--all-features`, so `#[cfg_attr(not(feature = "network_tests"), ignore)]` does not exclude the
  test and it fails without `RPC_URL`
