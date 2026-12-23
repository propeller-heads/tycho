# Off-Chain Book QuickStart

This quickstart guide enables you to:

1. Open a live feed per off-chain book venue — the RFQ market makers and the pAMMs — and read
   each venue's complete current book.
2. Use Tycho Simulation to find the best quoted price across them.

## How to run

The example loads the chain's token list from Tycho, and each venue but Euclid and Aqua0 needs its
own credentials to serve live pricing data:

```bash
export TYCHO_URL=<tycho-api-url-for-chain>
export TYCHO_API_KEY=<your-tycho-api-key>

export BEBOP_KEY=<your-bebop-api-key>

export HASHFLOW_USER=<your-hashflow-username>
export HASHFLOW_KEY=<your-hashflow-key>

export LIQUORICE_USER=<your-liquorice-solver>
export LIQUORICE_KEY=<your-liquorice-key>

export NATIVE_API_KEY=<your-native-api-key>

# Euclid's gateway is public and needs no key
export EUCLID_ENABLED=true

# Aqua0's API is public and needs no key. Run it with --chain base (see Credentials below).
export AQUA0_ENABLED=true

export METRIC_API_KEY=<your-metric-trading-key>
```

`TYCHO_URL` defaults to the hosted endpoint for the chain and `TYCHO_API_KEY` to `sampletoken`,
which works against a local dev instance.

Then, you can run the example with:

```bash
cargo run --release --example book_quickstart
```

The pAMM feeds (Metric) run alongside the RFQ venues by default, and need only `METRIC_API_KEY` —
so the example works with no RFQ credentials at all. Pass `--disable-pamm` to leave them out:

```bash
cargo run --release --example book_quickstart -- --disable-pamm
```

`--elfomofi` adds ElFomoFi's pAMM feed on Base, BSC or Robinhood. It needs no credentials but
reads its books over `RPC_URL`, which must be a node of the chosen chain; it cannot be combined
with `--disable-pamm`:

```bash
RPC_URL=<base-rpc-url> cargo run --release --example book_quickstart -- --chain base --elfomofi
```

`--liquidfi` adds PancakeSwap LiquidFi's pAMM feed on BSC or Base. It needs no credentials but
samples the venue's quotes over `RPC_URL`, which must be a node of the chosen chain that accepts
block overrides on `eth_call`; it cannot be combined with `--disable-pamm`. It quotes, but its swaps
cannot be encoded or executed until LiquidFi's executor is deployed. The example has no default
tokens on BSC, so name them (USDT to WBNB here):

```bash
RPC_URL=<bsc-rpc-url> cargo run --release --example book_quickstart -- --chain bsc --liquidfi \
  --sell-token 0x55d398326f99059fF775485246999027B3197955 \
  --buy-token 0xbb4CdB9CBd36B01bD1cBaEBF2De08d9173bc095c
```

`--all-pairs` builds Bebop, Euclid, Hashflow, Liquorice and Native as one component per venue
instead of one per book, which is the layout a router uses to hold a route to the quotes a venue
will sign for it. Aqua0 stays one component per market:

```bash
cargo run --release --example book_quickstart -- --all-pairs
```

By default, the example requests price levels for 10 USDC -> WETH. Where it knows no default tokens for a chain it
says so and stops, so pass `--sell-token` and `--buy-token` there. To pick your own trade and chain, replace the values
below with the tokens and chain you want:

```bash
cargo run --release --example book_quickstart -- --sell-token "0x833589fCD6eDb6E08f4c7C32D4f71b54bdA02913" --buy-token "0x4200000000000000000000000000000000000006" --sell-amount 10 --chain "base"
```

for 10 USDC -> WETH on Base.

To be able to execute or simulate the best swap, you need to set your private key as an environment variable before
running the quickstart. Be sure not to save it to your terminal history:

```bash
unset HISTFILE
export PRIVATE_KEY=<your-private-key>
export RPC_URL=<your-rpc-url>
...
```

## Important Notes

- **Credentials**: Contact each venue directly to obtain API credentials for accessing its live
  book. Euclid's is public: `EUCLID_ENABLED=true` turns it on, and `EUCLID_API_URL` points it
  at another gateway. Aqua0's is public too: `AQUA0_ENABLED=true` turns it on, and
  `AQUA0_API_URL` points it at another deployment. Aqua0 serves the chains in the solver docs
  table, not the default `ethereum`, where its feed stops after the first poll. Run it with
  `--chain base`, which has default tokens. On Arbitrum and Robinhood, also pass `--sell-token`
  and `--buy-token` for a pair Aqua0 lists, such as USDC
  (`0xaf88d065e77c8cC2239327C5EDb3A432268e5831`) to DAI
  (`0xDA10009cBd5D07dd0CeCc66161FC93D7c9000da1`) on Arbitrum. Polygon and Arc have no curated USD
  stablecoins, so the example skips every RFQ feed there. Which Aqua0 markets can fill, and how
  much, changes with LP backing; a lower `--tvl-threshold` shows the thin ones. The pAMM feeds
  need only `METRIC_API_KEY`; `--disable-pamm` leaves them out.

## What you'll see

The example will:

1. Open a feed per venue you have credentials for, Euclid's when `EUCLID_ENABLED=true`, and
   Aqua0's when `AQUA0_ENABLED=true`
2. Stream each venue's complete book for your specified token pair, republished whenever it
   changes
3. Display the best available quotes with pricing information
4. Allow you to simulate or execute swaps when a private key is provided. An Aqua0 swap is not
   simulated on chain, because encoding it requests a binding quote that holds Aqua0 liquidity
   (see the solver docs for how long). Its simulation is the book's price, and executing it sets
   the gas limit from `eth_estimateGas`

See [here](https://docs.propellerheads.xyz/tycho/for-solvers/request-for-quote-protocols) a complete guide to the
book feeds.
