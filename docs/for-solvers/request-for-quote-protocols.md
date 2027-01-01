# Off-Chain Priced Venues

Some venues price off the chain. Instead of pool state Tycho reads from the chain and simulates against, they publish a complete **book** — the price levels they will trade at — over a WebSocket or an API, and republish it whenever it changes. Tycho streams those books, simulates against them, and executes them as part of multi-protocol swaps. Their components carry the protocol systems in the table below.

Two kinds share that shape, and the difference shows at execution:

* **RFQ market makers** — Aqua0, Bebop, Euclid, Hashflow, Liquorice and Native. The streamed book prices **indicatively**, for simulation; at encoding time the maker signs a **binding** quote, firm for a few seconds (longer for Aqua0, see below), and may decline the trade.
* **Off-chain-priced pAMMs** — Metric, ElFomoFi, Hanji, BaiBai, LiquidFi and Efficient PropAMM. The book prices a pool you execute against directly: there is no quote to request and nothing to sign. The ElFomoFi, Hanji, BaiBai, LiquidFi and Efficient PropAMM feeds read their books from the chain over JSON-RPC rather than from a venue API, so they need an RPC node of the chain and no credentials. On Ethereum and BNB Chain the Efficient PropAMM feed also reads the next block's state, from the protocol's URL by default.

| Protocol    | Kind | Simulation Time | Credentials | Chains                                            | Protocol system  |
|-------------|------|-----------------|-------------|---------------------------------------------------|------------------|
| `aqua0`     | RFQ  | -               | None        | Base, Arbitrum, Polygon, Robinhood, Arc           | `rfq:aqua0`      |
| `bebop`     | RFQ  | 0.5 µs          | Required    | Ethereum, BSC, Polygon, Base, Arbitrum, Robinhood | `rfq:bebop`      |
| `euclid`    | RFQ  | -               | None        | Ethereum                                          | `rfq:euclid`     |
| `hashflow`  | RFQ  | 0.4 µs          | Required    | Ethereum, BSC, Polygon, Base, Arbitrum            | `rfq:hashflow`   |
| `liquorice` | RFQ  | 0.4 µs          | Required    | Ethereum, Arbitrum                                | `rfq:liquorice`  |
| `native`    | RFQ  | 0.4 µs          | Required    | Ethereum, Base, Arbitrum, BSC, Robinhood          | `rfq:native`     |
| `metric`    | pAMM | -               | Required    | Ethereum, BSC, Polygon, Base, Arbitrum, Robinhood | `rfq:metric`     |
| `elfomofi`  | pAMM | -               | None        | Base, BSC, Robinhood                              | `pamm:elfomofi`  |
| `hanji`     | pAMM | -               | None        | Base                                              | `pamm:hanji`     |
| `baibai`    | pAMM | -               | None        | Base                                              | `pamm:baibai`    |
| `liquidfi`  | pAMM | -               | None        | BSC, Base                                         | `pamm:liquidfi`  |
| `efficient_prop` | pAMM | -          | None        | Ethereum, BSC, Base, Arbitrum, Robinhood; serves the makers on the protocol's list, and if you name a set only those in both | `pamm:efficient_prop` |

A feed runs wherever its venue prices, which is what the table lists. Settling a swap against one additionally needs a Tycho executor for that venue on that chain; `config/executor_addresses.json` in tycho-execution lists the deployments.

On Ethereum, Metric is also available as a pAMM venue on the [pAMM price level stream](price-level-stream.md).

## Quickstart

The book-feed quickstart is similar to the other protocols [quickstart](../).

See the code <a href="https://github.com/propeller-heads/tycho-indexer/tree/main/crates/tycho-simulation/examples/book_quickstart" target="_blank" rel="noopener noreferrer">here</a>. As of now, <a href="https://docs.aqua0.xyz/docs/developers/tycho-rfq" target="_blank" rel="noopener noreferrer">Aqua0</a>, <a href="https://docs.bebop.xyz/bebop/bebop-api-pmm-rfq/pmm-rfq-api-intro" target="_blank" rel="noopener noreferrer">Bebop</a>, <a href="https://www.euclidprotocol.io/" target="_blank" rel="noopener noreferrer">Euclid</a>, <a href="https://docs.hashflow.com/hashflow/taker/getting-started-api-v3" target="_blank" rel="noopener noreferrer">Hashflow</a>, <a href="https://liquorice.tech/" target="_blank" rel="noopener noreferrer">Liquorice</a>, <a href="https://docs.native.org/" target="_blank" rel="noopener noreferrer">Native</a>, <a href="https://docs.metric.xyz/" target="_blank" rel="noopener noreferrer">Metric</a>, <a href="https://elfomo.fi/" target="_blank" rel="noopener noreferrer">ElFomoFi</a> and <a href="https://pancakeswap.notion.site/LiquidFi-Integration-Guide-3c1b1792f902807aa000e22c3fec8638" target="_blank" rel="noopener noreferrer">LiquidFi</a> are the only supported providers.

The feed builders take credentials as plain arguments; how you obtain them is up to your application. The example reads them from the environment, so set the ones for the providers you want, plus your private key if you wish to execute against the Tycho Router:

```bash
unset HISTFILE # to not save your credentials to your shell history
export BEBOP_KEY=<your-bebop-api-key>
export HASHFLOW_USER=<your-hashflow-api-username>
export HASHFLOW_KEY=<your-hashflow-api-key>
export LIQUORICE_USER=<your-liquorice-api-username>
export LIQUORICE_KEY=<your-liquorice-api-key>
export NATIVE_API_KEY=<your-native-api-key>
export AQUA0_ENABLED=true # Aqua0's API is public and needs no key
export METRIC_API_KEY=<your-metric-trading-key>
export EUCLID_ENABLED=true # Euclid needs no credentials; this opts the example in
export PRIVATE_KEY=<your-wallet-private-key>
```

Metric's feed talks to Metric's public endpoint (`MetricFeedBuilder::base_url` points it elsewhere) and sends the trading key as a Bearer token with every request: the `bid_ask` endpoint requires it, and so does the metadata endpoint on the chains Metric serves only to partners. The example registers Metric by default; `--disable-pamm` leaves it out.

The Metric feed serves a pool only while Metric reports its price provider `healthy`, and only in the directions where the pool quotes a price and its depth holds volume. It quotes a swap by walking that depth, and a swap larger than the depth fails. The feed refreshes quotes on every poll and the pool list every 15 seconds, so a pool Metric adds or unpauses reaches the books up to 15 seconds later. A paused pool leaves them on the next poll, since its quote reports `pool_paused`. If a list refresh fails, the feed retries it 15 seconds later and keeps quoting the pools of the last list until that list is 90 seconds old.

ElFomoFi needs no credentials. Its feed reads every book from ElFomoFi's helper contract with one `eth_call` a second over an RPC node of the chain, which you pass to `ElfomofiFeedBuilder::new`; the example takes it from `RPC_URL` and adds the feed when you pass `--elfomofi` on Base, BSC or Robinhood. ElFomoFi's prices worsen a few seconds after its operator's last update, so the feed refuses a read whose block is more than 2 seconds behind your clock and withdraws its books when they go 2 seconds without a refresh. Size ElFomoFi swaps within the book's `get_limits`: the venue keeps input past the end of its book; [ElFomoFi swaps](execution/encoding/README.md#elfomofi-swaps) covers this and the fallback router.

LiquidFi (PancakeSwap's pAMM) needs no credentials. Its feed reads the venue over an RPC node of the chain, which you pass to `LiquidfiFeedBuilder::new`. Each second it reads every pair's capacity, cumulative input and vault balances in one `eth_call`, then quotes 16 sizes per direction through the venue's entry in a second; the first poll, and the one after the venue changes its pairs or contracts, makes three. The quotes are read for the block after the latest, so the node must apply block overrides on `eth_call`, and the feed stops with an error when it rejects or ignores them. The example takes the node from `RPC_URL` and adds the feed when you pass `--liquidfi` on BSC or Base. The feed refuses a read whose block is more than 2 seconds behind your clock and withdraws its books when they go 2 seconds without a refresh. A swap past a pair's `get_limits` reverts; [LiquidFi swaps](execution/encoding/README.md#liquidfi-swaps) covers what to expect at execution.

With an API key from PancakeSwap, `LiquidfiFeedBuilder::with_discount_vouchers` makes the feed quote with LiquidFi's discount vouchers. Pass the key and the router your swaps settle through, which PancakeSwap registers for the key: the feed holds one reusable voucher per direction for that router, renews it before its deadline (about 100 seconds after issue), and quotes that direction with it, so the states price the discount. The component carries the voucher for the encoder. The voucher changes about once a minute under the same component id, so encode a route with the component from the snapshot that priced it, not one kept from an earlier snapshot. A direction without a voucher trades at the standard price.

Then run the example:

```rust
cargo run --release --example book_quickstart
```

Aqua0 serves only the chains in the table above, not the example's default `ethereum`, so with `AQUA0_ENABLED=true` pick one of them:

```rust
cargo run --release --example book_quickstart -- --chain base
```

{% hint style="info" %}
You’ll need to request credentials directly from each provider.
{% endhint %}

### What it does

The quickstart:

* Connects to the book feeds and fetches live price updates.
* Simulates the best available amount out for a given pair (default: 10 USDC → WETH on mainnet).
* Encodes the swap and prepares calldata to execute it via the Tycho Router.

If you want to see results for a different token, amount, minimum TVL, or chain, you can set additional flags:

```bash
cargo run --release --example book_quickstart -- --sell-token "0x833589fCD6eDb6E08f4c7C32D4f71b54bdA02913" --buy-token "0x4200000000000000000000000000000000000006" --sell-amount 10 --tvl-threshold 1000 --chain "base"
```

This example would seek the best swap for 10 USDC -> WETH on Base.

### Set up

You’ll need to configure:

* Tycho URL (by default `"tycho-beta.propellerheads.xyz"`)
* Tycho API key
* Provider API keys (the example's `Readme.md` lists the environment variables it reads for each provider; the library itself takes credentials as builder arguments)
* Private key if you wish to execute the swap against the Tycho Router

To get token information from Tycho Indexer RPC please use [load\_all\_tokens](simulation.md#step-1-fetch-tokens).

### Book feeds

Each venue has its own feed type (`Aqua0Feed`, `BebopFeed`, `EuclidFeed`, `HashflowFeed`, `LiquoriceFeed`, `NativeFeed`, `MetricFeed`, `ElfomofiFeed`, `HanjiFeed`, `BaibaiFeed`, `LiquidfiFeed`, `EfficientPropFeed`), built from a shared `BookFeedConfig` plus provider-specific credentials and options. Every feed implements the `SnapshotFeed` trait — a live price feed that publishes the provider's latest complete set of books, or withdraws when nothing is servable (before the first set arrives, and after one goes stale). You read it through `BookFeedStreams`, which owns the channels and the feed tasks: each feed runs in its own task and hands you the newest set through a watch channel, so falling behind costs you skipped snapshots rather than a stalled venue connection. Binding quotes are not part of the feed — for the RFQ venues, the states it emits request them at encoding time through their embedded client.

Example setup for Bebop:

```rust
let config = BookFeedConfig { chain, tokens: Arc::new(rfq_tokens), min_tvl_usd };
let usd_quote_tokens = usd_stablecoins_for_chain(chain).expect("chain has curated USD stablecoins");

let bebop_feed = BebopFeedBuilder::new(config.clone(), usd_quote_tokens.clone(), bebop_key)
    .build()
    .expect("Failed to create Bebop feed");
```

`BookFeedConfig` carries what every book feed needs whatever transport it runs on — the chain, the tradable tokens with their metadata, and the minimum book TVL in USD. Each feed builder takes it by value (clone it when building several feeds); the builders' own setters cover only provider-specific options such as credentials, poll cadence, or Bebop's origin fields. To give one provider a different token set or threshold, build it from a different `BookFeedConfig`.

**Minimum TVL** (`min_tvl_usd`) counts in USD. This setting filters out token pairs whose book is thin on the venue's side, helping avoid illiquid quotes.

**USD quote tokens:** The Aqua0, Bebop, Hashflow, Liquorice and Native builders take a set of USD-priced tokens that their feeds normalize book TVL into before applying `min_tvl_usd`. The feeds use the set only to filter by TVL, never for quote requests or trade execution. Metric's API reports USD TVL directly, so its builder takes none, and Metric applies `min_tvl_usd` itself, leaving out pools whose TVL it cannot compute unless the floor is 0. ElFomoFi's and LiquidFi's builders take none either: they value each book in Tycho's curated stablecoins for the chain.

You should specify USD-priced stablecoins (e.g., USDC, USDT, DAI) as quote tokens, since the supported venues price most of their liquidity in USD stablecoins. This ensures the feed calculates TVL accurately when comparing pairs with different quote tokens. For instance, if you receive price levels for an ETH/WBTC pair where WBTC is the quote token, the feed will look up the WBTC price in one of your approved quote tokens (USD stablecoins) to properly calculate the TVL in dollar terms. `usd_stablecoins_for_chain` returns the curated set for a chain Tycho has one for, and `None` for the rest; an empty set filters out every pair, so always pass a non-empty one. Aqua0 differs here: a pair with neither token in the set clears only a zero `min_tvl_usd`. The Efficient PropAMM feed holds `min_tvl_usd` against a listing only where its quote token is in the set. Any other, such as a wstETH/WETH listing, clears every floor: you approved its desk, so the feed keeps it.

**Note:** Some venues may support tokens that Tycho does not. Because execution happens through the Tycho Router, it’s important to ensure that every token you trade out of these books is also supported by Tycho.

### Stream: Real-Time Price Updates

Each feed publishes its complete set of books as a `BookSnapshot` over a `tokio::sync::watch` channel: one `Book` — a component, the state that prices it and the provider's `updated_at` where it reports one — for each book the venue publishes, anchored by the feed's receipt time (`anchor: ReceivedAt`, a `DateTime<Utc>`). What a book is depends on the venue: a pair for Bebop, Native and Metric, a pair and one market maker for Hashflow and Liquorice, since a firm quote comes from the maker you ask it of and so fills against that maker's depth alone.

**A feed withdraws its snapshot** — the watch goes back to `None` — when nobody is refreshing it: once the published book is older than `max_snapshot_age`, and whenever the feed itself ends, because it gave up or because you dropped the stream or watch running it. So `None` means "nothing servable right now", not only "nothing yet", and you should stop quoting a provider whose snapshot has gone away. The knob lives on both feed configs, and `None` keeps the last snapshot until the feed ends. Setting it above the poll interval keeps a book servable from one poll to the next; setting it below turns it into a duty cycle — the book is servable for `max_snapshot_age` and gone until the next poll — which is what you want when a venue's rate limit fixes the cadence and you would rather decline than quote an old book. Zero is the one value no feed takes: it ends with `FeedError::InvalidInput` as soon as it runs, which reaches you as `BookFeedOutcome::Failed`. While a provider keeps failing its feed retries with growing gaps rather than hammering it, so a book that a long outage withdrew can take a while to come back after the provider recovers.

The feed configs have no `Default`: start from the builder's `default_feed_config()`, whose documentation states the values it begins with, and change fields with struct-update syntax.

Add every feed you built to a `BookFeedStreams` under its `PROTOCOL_SYSTEM` — `add` spawns it in its own task, and hands it back in an `Err` if that label already holds a feed — then read events until the set runs dry. The set is a `Stream`, so `StreamExt` applies to all of its feeds at once, and each event arrives with the provider it happened on:

```rust
let mut feeds = BookFeedStreams::new();
feeds.add(bebop::PROTOCOL_SYSTEM, bebop_feed).expect("one feed per protocol system");
// … one `add` per provider you have credentials for

while let Some((provider, event)) = feeds.next().await {
    match event {
        BookFeedEvent::Published(snapshot) => {
            // snapshot.books is the provider's complete current set of books
        }
        BookFeedEvent::Withdrawn => {
            // the provider has nothing servable: stop quoting it until it publishes again
        }
        BookFeedEvent::Ended(BookFeedOutcome::Failed(error)) => {
            // the feed gave up and is gone for good; `error` says why
        }
        BookFeedEvent::Ended(outcome) => {
            // it ran out of books to serve, or its task panicked
        }
    }
}
// every provider has ended
```

A single feed reads the same way through `BookFeedStream::spawn(provider, feed)`. Dropping a `BookFeedStreams` or a `BookFeedStream` aborts the feed tasks it holds.

If you price on demand rather than reacting to every update, read the feed as a `BookFeedWatch` instead: `BookFeedWatch::spawn(provider, feed)` runs it the same way and `receiver()` hands out `watch::Receiver` clones you read with `borrow()`, without awaiting and without slowing the venue's connection. `None` in the channel means nothing is servable — nothing yet, gone stale, or the feed is over — and since those look alike to a reader, `ended()` is what tells the last one apart: it resolves when the feed stops, with a `BookFeedOutcome` saying whether it gave up (and why), ran out, or panicked. Until then the venue is only quiet. `ended()` reports the outcome once and then stays pending, so it sits in a `select!` loop beside your other work without ever firing twice.

Book snapshots are **timestamped**, not block-based: the snapshot's `anchor` is the feed's receipt time (`ReceivedAt`) and each `Book` carries the provider's `updated_at` where the provider reports one (Bebop, Liquorice, Metric). Every snapshot is the provider's full current state, so a pair missing from the current snapshot is one the provider has stopped serving. Because a watch channel only keeps the latest value, a consumer that falls behind skips straight to the freshest prices instead of working through a backlog. To track additions and removals, compare the snapshot's book ids against your previous view.

### Venue components

A component names the directions it quotes in its `swap_directions` static attribute, 40 bytes each, the token sold followed by the token bought. It carries one where its token list does not already say which way round it trades: a book with levels on one side only quotes one direction, and one the venue has stopped pricing quotes none. Build your graph edges from that attribute where a component has it and from both orderings of its two tokens where it does not, and rebuild them when a snapshot changes it. `tycho_simulation::book::{SWAP_DIRECTIONS_ATTRIBUTE, decode_swap_directions}` read it.

By default a feed publishes a component per book — per pair, or per market maker and pair on the two venues that name their makers. Carry the state a swap returns into the next leg of the route: on a pAMM it holds the fill (see [Simulation](#simulation)), an Aqua0 book quotes nothing after one, and the other RFQ venues return it unchanged. `.all_pairs()` on the Bebop and Native builders, and `.all_pairs(rule)` on Hashflow's and Liquorice's, publishes the venue as a single component covering every pair it prices instead, which is what lets a route stay within the number of quotes the venue will sign for it. Only venues that name their market makers take a rule, because only there is there a choice to make; `QuoteRule` lives in `tycho_simulation::book::all_pairs`. Metric has no quote to sign and keeps one component per pool.

```rust
let hashflow_feed = HashflowFeedBuilder::new(config, usd_quote_tokens, user, key)
    .all_pairs(QuoteRule::OncePerMaker)
    .build()
    .expect("Failed to create Hashflow feed");
```

Such a component carries every token the venue quotes, and the pairs it prices are far fewer than every pair of those tokens, which is what makes `swap_directions` worth reading on it. Its state prices and quotes exactly as the per-pair states do — the books behind it are the same ones.

A swap records the book it used in the `new_state` it returns, and how often one route may quote the venue is its quote rule, carried as the `quote_rule` static attribute:

* Hashflow and Liquorice name their market makers, so their builders take the rule: `QuoteRule::OncePerMaker` lets every maker quote once per route, since a maker's second quote prices as if the first had not happened, and `QuoteRule::OncePerVenue` holds the whole venue to one quote where that independence is not worth relying on.
* Bebop and Native pick the makers behind a quote themselves and sign once per route (`once_per_venue`), so their builders take no rule.

The rule takes effect wherever your algorithm threads `new_state` from one use of the component to the next; a swap it refuses returns a recoverable error saying every book pricing it has already quoted in this route.

Request the firm quote on the state you simulated the swap on, with the simulated amount: that state picks the same book the swap went to, and asks the market maker behind it. On the `new_state` the swap returned, that book's turn is spent.

### Simulation

You can simulate a swap against a book state using:

```rust
state.get_amount_out(amount_in, &sell_token, &buy_token)
```

This returns an indicative output amount, which you can use to decide if this swap is worth including.

On a Metric pool the swap returns the pool after it: a later swap in the same direction walks on through the depth from where the earlier ones stopped, at the gas of one swap, and a swap in the other direction is refused. The doc comment on `MetricState::get_amount_out` lists where this model differs from the pool.

### Encoding

After choosing the best swap, you can use Tycho Execution to encode it. This is very similar to the encoding done in the general [quickstart](../#id-4.-encode-a-swap).

#### Create a solution object

The key parameters are the quoted **expected amount out** and the **min amount out** you accept below it. The router uses both as guardrails, protecting you against slippage and MEV. The quickstart sets the min amount out 0.25% below the quote.

{% hint style="warning" %}
For maximum security, you should determine the quoted amount from a **third-party source.**
{% endhint %}

Build the Swap and Solution:

<pre class="language-rust"><code class="lang-rust">let swap =
    Swap::new(component, sell_token.clone(), buy_token.clone(), gas_usage)
        .with_protocol_state(state)
        .with_estimated_amount_in(sell_amount.clone());

// 0.25% below the quote
let min_amount_out = &expected_amount * BigUint::from(9975u64) / BigUint::from(10_000u64);

<strong>let solution = Solution::new(
</strong>    user_address.clone(),
    user_address,
    sell_token.address,
    buy_token.address,
    sell_amount,
    expected_amount, // the quoted output
    min_amount_out,  // the smallest acceptable output
    vec![simple_swap],
    )
    .with_user_transfer_type(UserTransferType::TransferFromPermit2);
</code></pre>

For the RFQ venues, Swap **requires** two fields (Metric needs neither — its encoder works from the component and the tokens alone, because there is no quote to request):

*   `protocol_state`: This is needed to enable the runtime generation of a binding quote at encoding time—for example:

    ```rust
    state
        .as_indicatively_priced()?
        .request_signed_quote(GetAmountOutParams { ... })
        .await
    ```
* `estimated_amount_in` : This represents the estimaed input amount for the quote request. It’s especially important when the swap path is complex (e.g., involving multiple hops), where the actual input amount may differ slightly because of slippage. We recommend setting `estimated_amount_in` a bit higher than your expected value. Many RFQs enforce that execution can only occur for amounts **less than or equal to** the quoted base amount—so setting it conservatively helps avoid dropping funds. If the actual required input exceeds your estimate, any leftover tokens will remain in the Tycho Router.

This mechanism also makes RFQs composable with other on-chain swaps. That enables hybrid routing strategies, such as a path like **Uniswap → RFQ → Curve**, seamlessly combining RFQ-based and traditional on-chain routes.

{% hint style="warning" %}
After encoding, a signed RFQ quote is valid for only 1–3 seconds (Aqua0's for longer, see below). Execution must follow immediately, otherwise the transaction will revert.
{% endhint %}

{% hint style="info" %}
**Aqua0 is different.** Its quote binds the exact input. The Aqua0 encoder checks only what it sees in its own swap: it is the first swap of its group, it is not split, and its `estimated_amount_in` is non-zero. The rest is up to the solver:

* The Aqua0 swap is the first hop of the solution. A path like Uniswap → Aqua0 → Curve does not fill.
* The route has one Aqua0 swap and no splits.
* Its `estimated_amount_in` is exactly the solution's input, not a padded amount.

A route that breaks one of these still reserves Aqua0 liquidity. Most such routes encode and then revert on chain. When two Aqua0 markets split one input, the encoder refuses the split one and the call fails, but Tycho encodes a route's swap groups in parallel, so the other market's quote is still requested and holds its liquidity.

An Aqua0 quote can be filled for longer than the other venues' quotes, and its liquidity stays reserved a little past that, or until it fills. Aqua0's <a href="https://docs.aqua0.xyz/docs/developers/tycho-rfq#quotes" target="_blank" rel="noopener noreferrer">Tycho RFQ docs</a> give both times. Encode an Aqua0 route only to execute it.

Aqua0 prices each new quote on a market as if the open quotes before it in the same direction fill, so it prices a later quote past the earlier ones. Same-direction quotes from separate `encode_solutions` calls, made one after another, all fill when they land in the order they were signed. Two cases revert in the hook's `beforeSwap`: an earlier same-direction quote that lands after a later one, and a quote in the other direction that lands after a fill it was signed before.

Within one `encode_solutions` call, put at most one solution through a given Aqua0 market. Tycho quotes the solutions of one call in parallel, and `EncodedSolution` does not say which quote was signed first, so you cannot land them in signing order. Two quotes in opposite directions from one call are both signed before either fills, so the second to land reverts.

Quotes also compete for liquidity, also from the same caller. Aqua0 declines a quote that does not fit the liquidity the open quotes leave, and then the whole call fails. A quote that reverts or goes unused keeps its liquidity held until its hold ends.

Because Aqua0 prices a later quote past the open ones, it can come in below the price of the snapshot you simulated on. If it lands below your min amount out (0.25% under the simulated amount in the example above), the swap reverts at the router's slippage check, after Aqua0 reserved its liquidity. Set `with_max_signed_quote_shortfall_bps` on the swap: the Aqua0 encoder then refuses a quote that comes in further below the price levels than that, before anything goes on chain. A quote the encoder refuses still holds its liquidity until its hold ends.

The Aqua0 module's README lists the hook's errors, and `aqua0::revert::decode_revert` names the error in a failed fill's revert data, given the market's hook address (the component's `hooks` attribute).

Set the gas limit from `eth_estimateGas` on the encoded transaction, not from Tycho's gas estimate. The fill adds and removes its liquidity inside the swap, so it needs more gas while it runs than it is billed for after the refund, and a limit at Tycho's estimate can run out of gas.
{% endhint %}

#### Encode solution

```rust
let swap_encoder_registry = SwapEncoderRegistry::new_with_defaults(Chain::Ethereum)
    .expect("Failed to get default SwapEncoderRegistry");
    
let encoder = TychoRouterEncoderBuilder::new()
    .chain(chain)
    .swap_encoder_registry(swap_encoder_registry)
    .build()
    .expect("Failed to build encoder");

let encoded_solution = encoder
    .encode_solutions(vec![solution.clone()])
    .expect("Failed to encode router calldata")[0]
```

#### Encode full method calldata

You need to build the full calldata for the router. Tycho handles the swap encoding, but you control the full input to the router method. This quickstart provides helper functions (`encode_tycho_router_call` and `sign_permit`)

Use it as follows:

```rust
let tx = encode_tycho_router_call(
    named_chain.into(),
    encoded_solution.clone(),
    &solution,
    chain.native_token().address,
    signer.clone(),
)
.expect("Failed to encode router call");
```

{% hint style="danger" %}
These functions are only examples intended for use within the quickstart. **Do not use them in production.** You must write your own logic to:

* Control parameters like `expectedAmountOut`, `minAmountOut` and `receiver`
* Sign the permit2 object safely and correctly.

This gives you full control over execution. And it protects you from MEV and slippage risks.
{% endhint %}

### Execution

This step allows you to test or perform real transactions based on the best available swap options. It needs the `PRIVATE_KEY` environment variable from [Quickstart](#quickstart). Handle that key securely and never expose it publicly.

```bash
cargo run --release --example book_quickstart
```

Once the best swap is found you can:

1. **Simulate the swap:** Tests the swap without executing it on-chain. It simulates an approval (for permit2) and a swap transaction on the node. If the status is `false`, the simulation has failed. You can print the full simulation output for detailed failure information. An Aqua0 swap is not simulated on chain, because encoding it requests a binding quote that holds Aqua0 liquidity, so the example shows only its book price.
2. **Execute the swap:** Performs the swap on-chain using your real funds. The process performs an approval (for permit2) and a swap transaction. You'll receive transaction hashes and statuses. After a successful execution, the program will exit. If the transaction fails, the program continues to stream new price updates.
3. **Skip this swap:** Ignores this swap. Then the program resumes listening for price updates.

{% hint style="warning" %}
**Important Note**

Market conditions can change rapidly. Delays in your decision-making can lead to transaction reverts, especially if you've set parameters like minimum amount out or slippage. Always ensure you're comfortable with the potential risks before executing swaps.
{% endhint %}

{% hint style="info" %}
Because the RFQ will only let you swap up to the amount of tokens specified in the quote, when the RFQ swap happens after another protocol in a sequential swap, if positive slippage occurs during the preceding swap, any additional input tokens beyond the permitted quote amount will remain in the Tycho Router and not be sent to the RFQ protocol.
{% endhint %}

{% hint style="warning" %}
**BaiBai: priority-fee surcharge and age fee**

BaiBai v2.2 vaults apply two execution-time fees on top of the quoted side fee:

* **Priority-fee surcharge:** No surcharge is charged for a transaction priority fee (`tx.gasprice - block.basefee`) up to 25 Mwei (0.025 gwei). Above 25 Mwei, the vault adds 1 bp (100 pips) per extra Mwei, capped at 25 bps (reached at 50 Mwei / 0.050 gwei). BaiBai books assume a priority tip at or below 25 Mwei because normal Base tips sit well below that floor and the priority fee is chosen when the transaction is sent. A route through BaiBai sent with a tip above 25 Mwei receives up to 25 bps less than simulated, and reverts if `minAmountOut` is tighter than that — keep the priority fee at or below 25 Mwei, or widen slippage tolerance accordingly.
* **Block-based age fee:** Books are priced for the next block (`read.block_number + 1`), the earliest block a swap can execute. If a swap lands in a later block, once the quote's block age reaches `effCliff` the vault adds `ageStepPips` plus `ageSlope` (`ageSlopePipsPerBlock`) for each additional block of delay until `maxAgeBlocks`, after which the quote expires and reverts (`QuoteExpired`).
* **Shared quote account per vault:** Inside a `PropVault`, USDC balance, the USDC outflow bucket, and `protocolFeesOwed` are shared across all bases that vault lists. Today each deployed vault lists a single base; if a vault later lists multiple bases, two base-selling legs hitting that same vault in one transaction share its USDC liquidity.

The priority-fee values above were measured on Base at block 64,740,000. `PropVault` enforces a protocol floor of at least 25 Mwei whenever the priority schedule is active, while vault owners can change the priority slope/cap and age-fee parameters per pair without an upgrade (Tycho reads the age-fee parameters on every poll).
{% endhint %}

{% hint style="warning" %}
**Hanji: what to expect**

`HanjiFeedBuilder` takes a Base RPC URL and needs no credentials. Keep these in mind when you route through Hanji:

* **The book depends on the caller.** A Hanji orderbook fills the transaction's sender and the contracts it whitelists against a narrower book than other contracts, about 2 to 6 bps tighter. Hanji whitelists Tycho's router, and the feed publishes the book the orderbook fills the router against. If your swaps reach Hanji through another contract, set `HanjiFeedBuilder::taker` to it.
* **A swap costs about a million gas or more.** Hanji's quoter computes and places its orders inside each swap. Hanji's documentation quotes about 90k, which covers the order match alone. Use the gas the simulation reports: it includes the quoter's work.
* **Books go stale within seconds.** Hanji's books empty about 3 seconds after its keepers last pushed a price, and the feed withdraws them on that schedule. A swap that lands after the book emptied, or that the book cannot fill in full, reverts. The orderbook fills whole shares and leaves the rest of your input in the router, where you lose it: less than one share of a sell's input, and less than two shares' cost of a buy's.
* **A market can disappear after an upgrade.** Hanji changes its contracts from time to time. The feed checks every poll that each market still runs the contracts Tycho measured, and stops publishing a market that does not until Tycho has checked the change.
* **Three markets share one inventory.** After every fill, Hanji re-prices ETH/USDC, cbBTC/USDC and cbBTC/ETH, worse for a second fill that takes the same token out. The simulation stops a route from using one market twice in the same direction, but it does not model the effect on the other two. Give a route that takes the same token out of two of them a slippage tolerance that covers about 0.75 bps per $1k the first hop took.
{% endhint %}

{% hint style="warning" %}
**Efficient PropAMM: approved makers, settings and gas**

Anyone can reserve a listing and post quotes to it, so the feed serves a listing only when its maker's desk contract is approved. By default the feed reads the protocol's list for the chain, `https://api.efficientdex.com/v1/<chain id>/approved-desks`, every 15 s, and whoever serves the list decides whose listings you quote. A set of your own (`with_approved_desks`) bounds the list: the feed then serves only the desks in both. To serve a desk the list doesn't name, call `without_approved_desks_url` too: the feed reads no list and serves the desks you name. `EfficientPropFeedBuilder::with_approved_desks_url` names a list of your own (`{"chainId": 1, "updatedAt": <Unix seconds>, "desks": ["0x…"]}`). A URL that answers 404 has no list for the chain, so no desk is approved there. After a day without a good read (`with_approved_desks_max_age`) the feed serves only the desks that stood in both your set and the last list, and none if you gave no set. Before the first read, after a restart too, your own set rules alone, so remove a desk the list drops from your own set as well.

Approving a desk means trusting the pools it binds to. A pool's operator can change its hook or price source after a delay. A fill may then revert, at the cost of its gas, or pay less than quoted, never less than the taker's minimum.

A new pool, pair, lender, price source or safety hook, and an upgrade of a front that keeps its storage layout and views, need no change on your side. Three things do:

* **A new token:** add it to the tokens of the feed's `BookFeedConfig`. The feed skips a listing of a token it was not given.
* **A maker outside the list you read:** approve its desk contract and read no list (`with_approved_desks` and `without_approved_desks_url`), on each chain by itself: the same address can be another party's desk on another chain. If you also run the [price level stream](price-level-stream.md) with `auto_detect`, pass the desk contract to `deny_pamm` there: it takes no swap. Pass it every door over these listings that the stream carries too, or it offers the same liquidity a second time. `with_known_pamms` denies one desk contract (`0x7b5e145257ecb84aa35c748b9941df564750a1d0`) and one door (`0xbb19377f3481b3c47ac946f9ecb339a60895d2c6`) by itself: on a stream built without it, deny those two as well. A desk on the list that the stream carries needs the same. `EfficientPropFeed::approved_desks` names them, and is empty until the feed's first good read, so build the stream after that, and again when the list changes.
* **A later version of the pool contract:** the feed serves pools of version 5. The pool raises this number only when an integrator has to change something. Name a later version with `pool_versions_read_as_5` where it keeps version 5's views and swap interface; otherwise it needs a new release of the crate.

The feed runs on Ethereum, BNB Chain, Base, Arbitrum and Robinhood. The front and its listing-door factory have one address on every chain, which the feed knows, so you set the chain in the book configuration and an RPC URL of that chain, and nothing else:

```rust
let feed = EfficientPropFeedBuilder::new(book_config, rpc_url)
    .state_urls([builder_url]) // optional, on Ethereum and BNB Chain only
    .build()?;
```

On Ethereum and BNB Chain the feed reads the next block's state from a state URL, an endpoint that answers `titan_getPammStateOverrides` over `https`, or `http` on a loopback host. By default that is the protocol's, `https://api.efficientdex.com/v1/<chain id>/state`. You can name several, a builder's own among them. The feed asks all of them on every poll and takes each listing from the answer with its maker's newest update, so their order only settles a tie. On the other chains the builder refuses a state URL.

The protocol's API takes 20 requests a second from one address for each chain. The feed asks it for the state once a poll, ten times a second on Ethereum and BNB Chain by default. Copies behind one address share the 20. Two feeds of one chain at that pace use it up, so give a second one five a second with `feed_config`. A URL that answers an HTTP error is left alone for the seconds its `Retry-After` header names, 300 at most, or for one second, doubled with each further error up to 30. `user_agent` sets the `User-Agent` those requests carry: put a name and an address there where you can be reached.

The node must apply block and state overrides on `eth_call`. The feed's calls grow with your listings: on Base, ten listings of one pool that only pay from its own tokens take 75 `eth_call`s and storage reads on a poll that asks their doors. On Base, Arbitrum and Robinhood that is every 500 ms while nothing moves, and at once when a price does. The polls between, up to 18 a second, take one `eth_call` each. Ten listings that can borrow take about 120, and about 210 on a poll that asks every size everything.

The builder refuses a negative or non-finite `min_tvl_usd` and a `with_approved_desks_max_age` under 30 s. On Base, Arbitrum and Robinhood it also refuses a `request_timeout`, `max_snapshot_age` and `landing_allowance` that come to 30 s or more together, the longest a maker's quote stands there. Don't set `request_timeout` above about 6 s there: a poll that ends more than 4 s after its block's second fails, and no listing is quoted.

`PropAMMFront` (`0x0000000000aA12e24c43369A03A4b916D3Cd7CED`) is live on Ethereum, BNB Chain, Base, Arbitrum and Robinhood. An approved desk gives books once a version 5 pool lists on it.

Two lists narrow what the feed serves, and restrict nothing when left empty: the `implementations` of an `EfficientPropDeployment` given to `with_deployment` names the front implementations you accept, and a front on another ends the feed; `approved_price_sources` names the price sources a listing may read.

The feed always skips listings of credit mode 3, tied listings, SESSION listings whose closed phase can begin less than two seconds after their maximum print age (see the note on tokenized stocks and closed markets below), and pools whose compliance hook screens who swaps. On Ethereum and BNB Chain it also skips listings that read a guarded price source, or one that keeps its price at another address than its own. On every chain but Ethereum it also skips listings whose tip cap is under 0.1 gwei, unless you set another floor (`min_tip_cap_wei`).

Tycho configures `PropAMMExecutor` on Ethereum (`0xc196f22d69d41A2B1DbF6ef8d28C09bc2CA4E4fa`) and Base (`0xF30f4c985fCA63913f421F78058031FA6514eF7f`). BNB Chain, Arbitrum, and Robinhood await its deployment and their `executor_addresses.json` entries: until then Tycho simulates those books without encoding swaps.
{% endhint %}

{% hint style="warning" %}
**Efficient PropAMM: taker tip cap**

Each listing door reverts any swap whose priority fee (gas price minus base fee) exceeds the listing's taker tip cap. The listing's operator controls that cap and can lower it at once, and raise it after the pool's delay, while you choose the priority fee after pricing the route.

Each book reports the listing's cap at the read in the `tip_cap_wei` static attribute (wei per gas) and omits the attribute when the listing sets no cap. Submit routes through listing doors at or below the lowest cap on the route. On Arbitrum a listing door also refuses any swap run inside a retryable ticket's redeem, at any tip. If your solver always bids above some priority fee, pass it to `EfficientPropFeedBuilder::min_tip_cap_wei` to drop listings with lower caps (0 by default on Ethereum, 0.1 gwei on the other chains).
{% endhint %}

{% hint style="warning" %}
**Efficient PropAMM: a door fills the whole input or reverts**

A listing door never takes part of an input. If you send more than the listing has left, the door reverts and your whole route reverts with it. Unlike a signed RFQ quote, no extra input stays in the Tycho Router. After a fill the returned state quotes nothing: use each door once per route.

`get_limits`, `query_pool_swap` and the partial result of an amount past the limit all stop 100 parts per million under the largest size the door quoted. This keeps a split leg sized to the limit inside it after the encoder rounds the shares, as long as the leg is at least 0.03% of the route for each other leg of the split: 0.12% in a split of five. The last leg takes what the others leave, so it collects the rounding of each. The smallest size a book quotes stands the same 100 parts per million above the listing's minimum, or about 0.8% where a credit-mode listing borrows for every size it buys, so a leg the encoder rounds down still fills.

A listing door used as a later hop receives whatever the previous hop pays. If that hop pays more than you planned, the amount can exceed what the listing has left. Size such a hop below the limit by at least the positive slippage you expect. Size it above the smallest size the book quotes by at least the negative slippage you expect, since the door refuses less than the listing's minimum.

Listings of one pool share what the pool holds and what it can borrow. Each listing has its own book, and no book shows another's claim on the pool. The `pool_address` static attribute names the pool. Use one book per pool in a route, or leave room for the others: a second fill can revert your route, or pay less than quoted, down to your route's minimum. Two pools that borrow at the same lender market share that market's cash in the same way, and no attribute names that market.

A pool can have safety hooks, which every fill runs. The pool asks each for a limit inside the view the quote rests on, so a tripped hook makes the door quote nothing, and so does a pause of the pool. One exception: where the pool owes a token at its lender, a credit-mode listing still quotes fills that repay it. A fill can still revert after a good quote: a hook trips, or other fills use up its limit, after the read, a hook refuses a fill its own view allows, or a stopped pool refuses a repayment priced too far from the print. Each such fill costs you a reverted transaction, never funds.
{% endhint %}

{% hint style="warning" %}
**Efficient PropAMM: tokenized stocks and closed markets**

A SESSION listing quotes in two phases. In the open phase its last price print is fresh. In the closed phase, as over a night or a weekend, that print is old and the listing's operator lets the maker fill around it at a wider spread. The feed serves both phases, and it serves a listing of a tokenized stock like any other. The front checks the stock inside every quote and every fill, so plan for a listing that stops or reprices:

* **A stock can stop between quote and fill.** The door refuses every size while the listing is halted, around a split or another change of the token's multiplier, and during a pause of the token that the front's stock check reads. A listing that reads a fresh print also refuses outside the trading sessions it allows, for the first 30 to 120 seconds of each session, and after a price jump that its operator has not acknowledged. If one of these comes after the quote, your swap reverts and you pay its gas.
* **Some stops do not show in the quote.** An issuer can stop a token's transfers, or block an account, where the stock check does not read it. The book then stays up while every swap reverts, so drop a stock whose swaps keep reverting.
* **Quotes are wider while the market is closed.** For the closed phase the operator sets a least spread and a size cap for each side, so expect wider quotes and smaller sizes. On Ethereum and BNB Chain the feed has a book in this phase only while a state map still writes the listing's price contract. Any other listing that reads a print has no quote once the print is too old.
* **Between the two phases there is no quote.** From the moment the last print grows too old until the closed phase begins, the door refuses every size and the side has no quote.
* **The first fresh print ends the closed phase.** A swap you priced before it can revert, or pay less than quoted, down to your route's minimum.
* **The same gas figures apply.** The simulator charges a stock's fill what it charges any other. That leaves out the stock check and what its transfers cost over a plain token's, so a stock's fill costs more. The book's `gas_limit_addition` counts both, by reckoning.
* **Name the stock in your token list.** A default token load can leave a stock out: it takes tokens of quality 100 that traded in the last days or weeks.
{% endhint %}

{% hint style="warning" %}
**Efficient PropAMM: fills that borrow, and gas limits**

A credit-mode listing fills sizes past its pool's own tokens through the pool's lender, which borrows or repays inside the swap. The simulator charges each swap by what pays its fill. Each charge is the least gas a fill of its kind was measured to cost in a fresh block, alone in its transaction, after refunds, rounded down: on its own chain where one was measured there, else on another. So a swap can cost more than its charge: on Arbitrum One it usually does, since its gas has a part for Ethereum's data, and the very first loan at a lender costs up to about a sixth more. It can cost less where its lender's market or tokens were already touched, in its block or by hops of your route, and by up to about a seventh at a lender its pool has used before.

| A fill that | Ethereum | Base | BNB Chain, Arbitrum, Robinhood |
|---|---:|---:|---:|
| the pool pays from its own tokens, by its direct lane | 91,000 | 91,000 | 91,000 |
| the same, on a credit-mode listing | 110,000 | 130,000 | 105,000 |
| goes through the pool's own swap, paid from its own tokens | 255,000 | 210,000 | 210,000 |
| takes one step at Morpho Blue | 420,000 to 550,000 | 390,000 to 455,000 | 390,000 to 455,000 |
| takes one step at Aave V3 | 675,000 to 755,000 | 675,000 to 755,000 | 675,000 to 755,000 |
| takes one step at Aave V4 | 735,000 to 940,000 | 735,000 to 940,000 | 735,000 to 940,000 |
| takes one step at Lista (BNB Chain) | | | 655,000 to 780,000 |
| takes one step at Venus (BNB Chain) | | | 1,250,000 to 1,700,000 |
| takes two steps, one at Morpho Blue and one at Aave V3 | 850,000 to 1,195,000 | 850,000 to 1,195,000 | 850,000 to 1,195,000 |

`crates/tycho-simulation/src/pamm/protocols/efficient_prop/README.md` has the figure for each step (a payback, a release of collateral, a loan) and for two steps in one swap, and the source names the fill behind each. A pool that doesn't answer `swapSteps` doesn't say which step a size takes, so it is charged the least of its lender's. A new pool, pair or price source needs no figure of its own. Neither does a new lender: until it is measured its steps are charged as those of the lender it is built like, or as Venus's, the dearest, where its kind isn't known.

A pool's safety hooks add 150,000 for the first by the direct lane, 60,000 through the pool's swap, and 20,000 for each further one. Three kinds of fill cost far more than a swap from the pool's own tokens is charged. One within the pool's price band (1% on the pools measured) of all it holds reads the lender though it borrows nothing: a pool that answers `swapSteps` says so, and the swap is charged for it. One a little past all it holds borrows, where its quote, drawn between two samples, is not above what the pool holds: on a pool that answers `swapSteps` nothing is quoted there. And a pool that owes has its lender pay while it is paused or a safety hook caps what it pays.

**Never size a gas limit from those figures.** A fill uses its refund before the transaction ends, and each nested call holds back 1/64 of the gas it is given. Every book names what one swap adds to a transaction's gas limit in the static attribute `gas_limit_addition`: what the dearest call needs in hand with the lenders open to it, and more, with room for what reading a lender's account can take. That is 550,000 with no lender. With one it goes by the dearest lender and by how many steps the pool takes: from 1,650,000 for one step at Morpho Blue to 5,650,000 for two at Venus. Each further lender on a pair, one fenced off too, safety hooks and a tokenized stock add to it. A lender added or opened again after the book was read isn't in it, and a swap that lands before the next poll can then run out of gas and revert. A lender that a step reads beside its own is in the limit and not in the charge, so a swap on a pair with several lenders can cost more than it is charged. A book whose swaps are all charged the same also reports a figure under the least such a fill costs as `expected_gas`; a credit-mode listing omits it. A credit-mode listing sent through the fallback router names twice its figure, since the router's quote runs the route once more. The Tycho Router's own transfer of the input and its checks are not in it. If a limit is above what the chain lets one transaction use, leave that route out: with less gas the swap can fail. Neither attribute covers your fallback pool.

The feed quotes past the pool's own tokens only where the pool has an open lender for the pair, and only as far as the door answers at the read:

* **Some sizes in between are not quoted.** Nothing is quoted between the largest size read from the pool's own tokens and the smallest read through its lender. The same holds between two sizes read where one takes a lender step more than the other, or where a size between them was left out as its steps changed within the book's life. Each poll that asks the doors asks such a gap closer: within a few of them it is about 1% wide, or at most three times the stretch the door itself refuses there. The largest size quoted comes within about 1% of the most the door fills in the same way. On Ethereum and BNB Chain a poll asks the doors once a block, and again when a maker updates. For a size in such a gap, `get_amount_out` returns an error with the smaller fill attached.
* **Another fill can come first.** If it takes the pool's own tokens before your swap lands, your swap goes through the lender at more gas, or reverts if the listing's credit path is off. If it repays the debt your swap would have repaid, the door can refuse the size (`NotEnoughDepth`) and your swap reverts.
* **Lista's Moolah market gives no loan under a least size**, 15 dollars today. The door refuses a size that would take a smaller one, and the feed quotes the sizes above and below that gap. With such a lender open for the pair, one of a kind this module does not know, or two that give loans on it, the feed also quotes nothing between two sizes of which one takes another lender step. On a pool that does not answer `swapSteps`, the feed quotes only the sizes the direct lane pays where a lender is Lista's, or where the pool may borrow from two lenders on one pair, since the door can refuse a size between two it fills. On a pool that answers it, both of a pair's lenders are quoted. Sizes that only the second one gives can stay unquoted, where no size the feed asks falls among them.
{% endhint %}

{% hint style="warning" %}
**Efficient PropAMM on Ethereum and BNB Chain: `NoWord`**

On Ethereum, makers land updates only inside builder blocks. A listing door fills only in the block carrying its maker's update (or the next block when both the listing and update carry); in any other block the door reverts `NoWord` and the taker pays gas. The feed reads next-block `/state` maps (`EfficientPropFeedBuilder::state_urls`) and samples only listings present in those maps, but cannot predict which builder wins the block. With several URLs, the feed quotes each listing from the map with its maker's newest update. Two books of one poll can come from the answers of two URLs: a route through both fills only in a block that carries both updates.

Send Ethereum listing-door routes only to builders carrying the makers' updates. Makers send their updates for the next block some time after a block is made. Until a listing's own is in, the feed keeps its last book, so that the listing doesn't drop out at every block. That book shows the maker's last price and size, whatever a fill has taken since. A swap sent then is priced by the maker's next update, and your minimum output holds it. Each side stops quoting 12 s past the block it was read for, less `landing_allowance`: 11 s by default (`bid_valid_until_ms` and `ask_valid_until_ms`). While its update is in the maps, a side whose listing and update carry quotes until the block after, less the same allowance. The last book stops sooner once a poll sees that the listing or its maker has stopped, or that the maker withdrew its update from the map for that block. A pause of the pool or of the whole front, another safety or compliance hook, a halt of a tokenized stock or a change at a lender shows only in the next book. A route sent straight to a door behind such a stop or pause, before the feed shows it, reverts. Isolate listing doors in dedicated routes whenever you cannot absorb `NoWord` reverts.

BNB Chain follows the same builder model: send a route only to the builder that carries the makers' updates. Blocks arrive every 450 ms, and each side quotes until 2.1 s past the block it was read for, less the landing allowance: 2 s by default.

{% endhint %}

{% hint style="warning" %}
**Efficient PropAMM: falling back on another pool**

The feed publishes every listing direct, as `pamm:efficient_prop`, and a door that refuses reverts your route. `EfficientPropFeedBuilder::with_fallback_router` publishes them as `fallback:pamm:efficient_prop` instead: `PropAMMFallbackRouter` quotes the door in the block your swap lands in, and swaps on the pool you supply in `user_data` where the door refuses or quotes less. Tycho configures that executor on Ethereum and Base today; on the other chains the books are simulated without being encoded.

The simulator charges the fill at the door, and 150,000 more where a lender step pays it, since the router's quote runs that step once more. A fill through the pool's own swap isn't charged for the quote's run of that swap's preview, which wasn't measured. The encoder adds 40,000 gas for the router and its budget for the router's quote of your pool (8,000 for a Uniswap V2 pair, 30,000 for a V3 pool). Simulated on Base on 28 December 2026, the router added 50,484 beside a V2 pair and 69,664 beside a V3 pool to a fill from the pool's own tokens. To a first loan at Morpho Blue beside a V3 pool it added 243,262. A loan at Venus through the router was not measured.
{% endhint %}

## pAMM Price Level Stream

Besides the book feeds above, Tycho Simulation consumes <a href="https://docs.titanbuilder.xyz/propamms/takers#pamm-price-level" target="_blank" rel="noopener noreferrer">Titan Builder's pAMM price level stream</a>: a WebSocket of per-pair quote ladders for the pAMMs Titan builds blocks with, on Ethereum Mainnet. `PriceLevelStreamBuilder` turns those frames into the same `Update` messages the protocol stream emits, so you consume it like any other stream, and it quotes venues no book feed above covers. The [pAMM Price Level Stream](price-level-stream.md) page covers its configuration, freshness contract, message format and metrics.
