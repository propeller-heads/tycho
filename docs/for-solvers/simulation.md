---
description: Simulate interactions with any protocol.
---

# Simulation

<figure><img src="../.gitbook/assets/image (3).png" alt=""><figcaption></figcaption></figure>

Tycho Simulation is a Rust crate that provides powerful tools for **interacting with protocol states**, **calculating spot prices**, and **simulating token swaps**.

The crate lives at <a href="https://github.com/propeller-heads/tycho-indexer/tree/main/crates/tycho-simulation" target="_blank" rel="noopener noreferrer">`crates/tycho-simulation`</a> inside the <a href="https://github.com/propeller-heads/tycho-indexer" target="_blank" rel="noopener noreferrer">Tycho monorepo</a>.

## Installation

The `tycho-simulation` package is available on <a href="https://crates.io/crates/tycho-simulation" target="_blank" rel="noopener noreferrer">crates.io</a>.

Add it to your project's `Cargo.toml`:

```toml
tycho-simulation = "x.y.z"
```

{% hint style="info" %}
**Note:** Replace `x.y.z` with the latest version number from <a href="https://crates.io/crates/tycho-simulation" target="_blank" rel="noopener noreferrer">crates.io</a>. Using the latest release ensures you have the most up-to-date features and bug fixes.
{% endhint %}

## Main Interface

All protocols implement the `ProtocolSim` trait (see definition <a href="https://github.com/propeller-heads/tycho-indexer/blob/main/crates/tycho-common/src/simulation/protocol_sim.rs" target="_blank" rel="noopener noreferrer">here</a>). It has the main methods:

#### Spot price

`spot_price` returns the pool's current marginal price.

```rust
fn spot_price(&self, base: &Token, quote: &Token) -> Result<f64, SimulationError>;
```

#### Get amount out

`get_amount_out` simulates token swaps.

```rust
fn get_amount_out(
    &self,
    amount_in: BigUint,
    token_in: &Token,
    token_out: &Token,
) -> Result<GetAmountOutResult, SimulationError>;
```

You receive a `GetAmountOutResult` , which is defined as follows:

```rust
pub struct GetAmountOutResult {
    pub amount: BigUint, // token_out amount you receive
    pub gas: BigUint, // gas cost
    pub new_state: Box<dyn ProtocolSim>, // state of the protocol after the swap
}
```

`new state` allows you to, for example, simulate consecutive swaps in the same protocol.

Please refer to the <a href="https://github.com/propeller-heads/tycho-indexer/blob/main/crates/tycho-common/src/simulation/protocol_sim.rs" target="_blank" rel="noopener noreferrer">in-code documentation</a> of the `ProtocolSim` trait and its methods for more in-depth information.

#### Fee

`fee` returns the fee of the protocol as a ratio.\
For example if the fee is 1%, the value returned would be 0.01.

{% hint style="info" %}
If the fee is dynamic, it returns the minimal fee.
{% endhint %}

```rust
fn fee(&self) -> f64;
```

#### Get limits

`get_limits` returns a tuple containing the maximum amount in and out that can be traded between two tokens.

{% hint style="info" %}
If a venue has no hard limit (for example Aerodrome V1 volatile pools, whose reserves have no bound below uint256), `get_limits` returns a "soft" limit: the venue accepts more, but we advise you not to exceed it.
{% endhint %}

```rust
fn get_limits(
        &self,
        sell_token: Bytes,
        buy_token: Bytes,
    ) -> Result<(BigUint, BigUint), SimulationError>;
```

#### Query pool swap

`query_pool_swap` returns the swap volume that achieves a price goal on the pool, together with the pool's state after that swap.

```rust
fn query_pool_swap(&self, params: &QueryPoolSwapParams) -> Result<PoolSwap, SimulationError>;
```

The `SwapConstraint` you pass in `QueryPoolSwapParams` sets the goal:

* `SwapConstraint::TradeLimitPrice` — maximise the trade while keeping `amount_out / amount_in` at or above a limit price.
* `SwapConstraint::PoolTargetPrice` — move the pool's marginal price down to a target price. Curve CryptoSwap pools that charge a fee return `SimulationError::InvalidInput` for a target below their spot price.

Both variants take a `tolerance` fraction that loosens the search, and optional `min_amount_in` / `max_amount_in` bounds. Prices use `token_out` (numerator) per `token_in` (denominator), net of all fees.

`Price` represents a price as a rational fraction (numerator / denominator).

```rust
pub struct Price {
    pub numerator: BigUint,
    pub denominator: BigUint,
}
```

`PoolSwap` holds the resulting trade, read through its accessors:

```rust
pool_swap.amount_in();     // &BigUint — token_in sold to the pool
pool_swap.amount_out();    // &BigUint — token_out bought from the pool
pool_swap.new_state();     // &dyn ProtocolSim — the pool after the swap
pool_swap.price_points();  // &Option<Vec<PricePoint>>
```

`price_points` are the points on the price curve the search passed through. Reuse them as bounds for subsequent searches on the same pool.

{% hint style="info" %}
Not every protocol implements `query_pool_swap`. Those that don't return a `SimulationError`.
{% endhint %}

Please refer to the <a href="https://github.com/propeller-heads/tycho-indexer/blob/main/crates/tycho-common/src/simulation/protocol_sim.rs" target="_blank" rel="noopener noreferrer">in-code documentation</a> of the `ProtocolSim` trait and its methods for more in-depth information.

## Streaming Protocol States

To maintain up-to-date states of the protocols you wish to simulate over, you can use a Tycho Indexer stream. Such a stream can be set up in 2 easy steps:

#### Step 1: Fetch tokens

Collect token metadata up front and pass it to the stream builder in step 2. This token set is used to decode startup snapshots and initialize protocol states correctly. To simplify this, a util function called `load_all_tokens` is supplied and can be used as follows:

```rust
use tycho_simulation::utils::load_all_tokens;
use tycho_common::models::Chain;

let all_tokens = load_all_tokens(
            "tycho-beta.propellerheads.xyz",  // tycho url
            false,                            // no_tls (this flag disables tls)
            Some("your-api-token"),           // auth key
            true,                             // compression
            Chain::Ethereum,                  // chain
            None,                             // min quality (defaults to 100: ERC20-like tokens only) 
            None,                             // days since last trade (has chain specific defaults)
        ).await;
```

#### Step 2: Create a stream

You can use the <a href="https://github.com/propeller-heads/tycho-indexer/blob/main/crates/tycho-simulation/src/evm/stream.rs" target="_blank" rel="noopener noreferrer">ProtocolStreamBuilder</a> to easily set up and manage multiple protocols within one stream. An example of creating such a stream with Uniswap V2 and Balancer V2 protocols is as follows:

```rust
use tycho_simulation::evm::{
    engine_db::tycho_db::PreCachedDB,
    protocol::{uniswap_v2::state::UniswapV2State, vm::state::EVMPoolState},
    stream::ProtocolStreamBuilder,
};
use tycho_common::models::Chain;
use tycho_client::feed::component_tracker::ComponentFilter;

let tvl_filter = ComponentFilter::with_tvl_range(9, 10); // filter buffer of 9-10ETH
let mut protocol_stream = ProtocolStreamBuilder::new("tycho-beta.propellerheads.xyz", Chain::Ethereum)
    .exchange::<UniswapV2State>("uniswap_v2", tvl_filter.clone(), None)
    // add other protocols here
    .auth_key(Some("your-api-token"))
    .skip_state_decode_failures(true) // skips the pool instead of panicking if it errors on decode
    .set_tokens(all_tokens.clone())
    .await
    .build()
    .await
    .expect("Failed building protocol stream");
```

`set_tokens(...)` does **not** act as an ongoing stream filter. New snapshots/components streamed later include the token metadata required for decoding.

Some protocols, such as Balancer V2 and Curve, require a pool filter to be defined to filter out unsupported pools. If a protocol needs a pool filter and the user does not provide one, a warning will be raised during the stream setup process.

`ProtocolStreamBuilder` applies a curated blocklist of pools that are known to break simulation (for example, rebasing-token and insolvent pools) by default, so the stream excludes them automatically. To exclude additional components, pass their IDs to `blocklist_components(...)`.

The stream created emits `Update` messages which consist of:

* `block_number`- the block this update message refers to
* `new_pairs`- new components witnessed (recently created, newly meeting filter criteria, or [unpaused](../concepts.md#paused-components))
* `removed_pairs`- components no longer tracked (deleted due to a reorg, no longer meeting filter criteria, or [paused](../concepts.md#paused-components))
* `states`- the updated `ProtocolSim` states for all components modified in this block
* `sync_states`- the synchronization state of every protocol (see SynchronizerState in [Tycho Client](indexer/tycho-client/README.md))
* `execution_block`- the block (number and timestamp) the states are priced for, which a quote from them targets. For a full block, it is the next block, with a projected timestamp. For a partial block, it is the block being built. When a revert drops only partials, it is the block still open after the sealed block the update names, again with a projected timestamp. The projection follows the chain's block timing. The decoder projects a block on schedule at most a second off, a block that comes late (a missed slot, a halt) early by its delay, and the first block after a chain with variable timing speeds up late by up to the slower block time, rounded up to whole seconds. In a round in which no synchronizer is Ready, it keeps the previous execution block, and before the first block it has none. Updates of the price level stream, and serialized updates that do not carry the field, leave it out.

When the next full block's header names the block the decoder projected, the decoder scores the projection against it in the `execution_block_projections_total` counter, labelled by `chain` and by `outcome`: `exact`, `early` or `late`. When that header names another block (a reorg, a repeated header), the decoder skips the projection. The counter reaches the recorder your application installs for the <a href="https://docs.rs/metrics" target="_blank" rel="noopener noreferrer">metrics</a> crate; each chain's three series start at zero only if you install the recorder before building the decoder.

The first message received will contain states for all protocol components registered to. Thereafter, further block updates will only contain data for updated or new components.

### When no block arrives

The stream emits an `Update` only for rounds that carry a block. Each round waits up to the block time plus the latency buffer for the protocols' next block. When that wait runs out before any protocol delivers a block, the stream skips the round, so you receive nothing rather than an error. Chains that only produce a block when someone transacts reach this point whenever they go quiet for longer than the wait. The next `Update` carries the current `sync_states` of every protocol, including any that fell behind in the meantime.

A quiet chain and a stalled upstream look the same from the stream: no `Update` arrives. To tell when your state has gone stale, track how long ago the last `Update` arrived, or compare the timestamp of the newest `Ready` header in `sync_states` with the clock, and stop quoting once it passes your limit.

The stream counts every round it skips in the `protocol_stream_rounds_without_block_total` counter, which starts at zero. If your application installs a recorder for the <a href="https://docs.rs/metrics" target="_blank" rel="noopener noreferrer">metrics</a> crate, the counter reaches it with no further setup. At `DEBUG` level, `tycho_simulation::evm::stream` also logs each skipped round with its `sync_states`.

If you want to restrict processing to specific tokens (for example USDC/WETH only), apply that filter in your own consumer logic when reading `new_pairs` and `states`.

> Note: For efficiency, `ProtocolSim` states contain simulation-critical data only. Reference data such as protocol names and token information is provided in the `ProtocolComponent` objects within the `new_pairs` field. Consider maintaining a store of these components if you need this metadata.

For a full list of supported protocols and the simulation state implementations they use, see [Supported Protocols](supported-protocols.md).

{% hint style="info" %}
`ProtocolStreamBuilder` supports the same <a href="https://docs.propellerheads.xyz/tycho/for-solvers/indexer/tycho-client#streaming-options" target="_blank" rel="noopener noreferrer">streaming options</a> as the Tycho Client, with one difference: TVL estimates are **always included** in the simulation package and cannot be disabled.
{% endhint %}

### Partial Blocks

Some chains make _partial blocks_: pre-confirmation updates that contain parts of a block before the chain seals it. Enable this option on your stream to receive these updates as they arrive. Do not enable this option on a chain that does not have partial blocks.

```rust
let mut protocol_stream = ProtocolStreamBuilder::new(&tycho_url, chain)
    // ... other builder options ...
    .enable_partial_blocks()
    .await
    .build()
    .await
    .expect("Failed building protocol stream");
```

{% hint style="warning" %}
Block hashes in partial block messages are **unstable** — they change between partial updates and will differ from the final block hash. Do not use them as persistent identifiers or cache keys. See the <a href="https://docs.substreams.dev/reference-material/chain-support/flashblocks#developing-for-partial-blocks" target="_blank" rel="noopener noreferrer">Substreams documentation</a> for details.
{% endhint %}

<details>

<summary>Example: Consuming the Stream and Simulating</summary>

This simplified example shows how to process the stream created above and run simulations on the updated pools. Since the first message of the stream contains all pools, this means the first iteration of the loop will simulate on everything.

In this example we choose 2 tokens: a buy and a sell token, and simulate only on pools that contain those tokens.

<pre class="language-rust"><code class="lang-rust"> // SIMULATION PARAMS
 // Set sell and buy tokens to USDC and USDT respectively
 // Token::new(address, symbol, decimals, tax, gas, chain, quality)
 let sell_token = Token::new(&#x26;Bytes::from_str("0xa0b86991c6218b36c1d19d4a2e9eb0ce3606eb48").unwrap(), "USDC", 6, 0, &#x26;[Some(10_000)], Chain::Ethereum, 100);
 let buy_token = Token::new(&#x26;Bytes::from_str("0xdac17f958d2ee523a2206206994597c13d831ec7").unwrap(), "USDT", 6, 0, &#x26;[Some(10_000)], Chain::Ethereum, 100);
 let sell_amount = BigUint::from(1000000000u64); // 1000 USDC

// PERSIST DATA BETWEEN BLOCKS
// track all witnessed ProtocolComponents from the stream
let mut all_pools = HashMap::new();
// track all amount_outs for each pool simulated
let mut amount_out = HashMap::new()

<strong>// loop through stream messages
</strong><strong>while let Some(stream_message) = protocol_stream.next().await {
</strong>     let message = match stream_message {
        Ok(msg) => msg,
        Err(err) => {
            eprintln!("Error receiving message: {err}");
            break; // Exit loop on stream error
        }
    };
    
    // Store any new protocol components we haven't seen before
    for (id, comp) in message.new_pairs.iter() {
        all_pools
            .entry(id.clone())
            .or_insert_with(|| comp.clone());
    }
    
    // Simulate swaps on any updated pools that contain our token pair
    for (id, state) in message.states.iter() {
        if let Some(component) = all_pools.get(id) {
            // Skip if this pool doesn't contain both of our tokens
            let tokens = &#x26;component.tokens;
            if !tokens.contains(&#x26;sell_token) || !tokens.contains(&#x26;buy_token) {
                continue;
            }
            
            // Calculate the amount out for our swap
            match state.get_amount_out(sell_amount.clone(), &#x26;sell_token, &#x26;buy_token) {
                Ok(result) => {
                    amounts_out.insert(id.clone(), result.amount);
                },
                Err(err) => {
                    eprintln!("Error calculating amount out for pool {id}: {err}");
                }
            }
        }
    }
}
</code></pre>

</details>

## Example Use Case: Token Price Printer

You can find an example of a **price printer** <a href="https://github.com/propeller-heads/tycho-indexer/tree/main/crates/tycho-simulation/examples" target="_blank" rel="noopener noreferrer">here</a>.

Clone the repo, then run:

```bash
export RPC_URL=<your-eth-rpc-url>
cargo run --release --example price_printer -- --tvl-threshold 1000
```

{% hint style="info" %}
You'll need an RPC to fetch some static protocol info. You can use any RPC provider – e.g. set one up with <a href="https://www.infura.io/" target="_blank" rel="noopener noreferrer">Infura</a>.
{% endhint %}

You will see a UI where you can select any pool, press enter, and simulate different trade amounts on the pool.

The program prints logs automatically to a file in the `logs` directory in the repo.

<figure><img src="../.gitbook/assets/CLIGIF2_compressed.gif" alt=""><figcaption></figcaption></figure>
