# Tycho Integration Test

A comprehensive integration test that validates the Tycho system by performing end-to-end testing.
This test runs continuously in the cluster but it can also be run locally for debugging.

1. **Stream Processing**: Connects to Tycho indexer and receives live protocol state updates
2. **State Validation**: For each tested protocol update (every `--test-every-n-updates`-th,
   never the first), it tests the first `--max-simulations` updated states, the
   `--always-test-components`, and up to `--max-simulations-stale` random stale components of each
   ready protocol, in every direction between a component's tokens (for a component with a
   swap-directions attribute, at most `--max-simulations` of its listed directions, sampled):
    1. **Get Limits**: `ProtocolSim::get_limits`; a failure is counted and the direction skipped
    2. **Simulate Swap**: `get_amount_out` at the max input, capped at 5 ETH worth of the token (a
       token missing from the price snapshot is not capped by value) and at 2^96 - 1, and raised to
       Hashflow's minimum quote size for Hashflow; a failure is counted, and a zero amount in or out
       skips the direction
    3. **Encode Transaction**: Builds the swap transaction for TychoRouterV3
    4. **Execute Simulation**: Runs `debug_traceCall` with balance and allowance overrides; a revert
       or failure is counted by error category
    5. **Calculate Slippage**: Records the slippage of a successful swap against the fee-deducted
       quote, in percent, and logs an error outside ±0.2%. This swap has no pass or fail; the limit
       probes of strict packages (below) do

## Supported Protocols

- **On-chain Protocols**: All DEX protocols supported by Tycho (Uniswap V2/V3, Curve, Balancer, etc.)
- **RFQ Protocols**: Request-for-Quote venues (Bebop, Hashflow, Liquorice, Native), each run when its credentials are set, and Euclid, whose gateway is public and which runs on Ethereum without credentials.
- **pAMM Book Feeds**: venues selected by `--pamm` (default: Metric; BaiBai and Hanji on Base, ElFomoFi on Base, BSC and Robinhood, and LiquidFi on BSC and Base when listed). Hanji's and LiquidFi's swaps are simulated, but fail to encode and are skipped with a warning until their executors are deployed and listed in `executor_addresses.json`.
- **Efficient PropAMM listing doors**: `--pamm efficient-prop`, Ethereum, Base, BSC, Arbitrum and Robinhood; one book per listing door, sampled from the door's own quotes over `RPC_URL` (on Ethereum and BSC at the next block, under the state map of the protocol's URL or of `EFFICIENT_PROP_STATE_URLS`), executed through the generic `PropAMMExecutor`, which is configured on Ethereum and Base and awaits its deployment on BSC, Arbitrum and Robinhood. On Ethereum each book is priced for the block after the node's latest, and its swaps run where it was priced: on the state after the block the feed read (fetched by the hash the feed named it by, or by its number where it named none, whatever the head is by then), in the next block's context at the time the feed's block override set, under the state override of every listing its poll took from the state map (the feed asked each pool's doors under their own listings' part of it). A book priced under a `prevRandao` (BSC) is left out, since the harness sets none. A door refusal (`NoWord`) there is a failure of the book or the map, not of the block
- **Price Level Stream**: Titan pAMM price level stream venues (`pricelevelstream:*`, Ethereum only)

## Configuration

### Environment Variables

| Variable        | Description                | Example                                    |
|-----------------|----------------------------|--------------------------------------------|
| `RUST_LOG`      | Logging configuration      | `tycho_integration_test=info,error`        |
| `TYCHO_URL`     | Tycho indexer endpoint     | `tycho-dev.propellerheads.xyz`             |
| `RPC_URL`       | Blockchain RPC endpoint; the BaiBai, ElFomoFi, Hanji, LiquidFi and listing-door feeds poll it too, so it must be a node of the chain they run on (Base for `--pamm baibai` or `--pamm hanji`); for `--pamm liquidfi` it must also apply block overrides on `eth_call`, and for `--pamm efficient-prop` block and state overrides | `https://eth-mainnet.alchemyapi.io/v2/...` |
| `TYCHO_API_KEY` | API key for Tycho services; defaults to `sampletoken` | `your-api-key`                             |
| `TYCHO_NO_TLS`  | Connect to Tycho over plain HTTP/WS (a local instance) | `true`                     |
| `BEBOP_KEY`, `HASHFLOW_USER` + `HASHFLOW_KEY`, `LIQUORICE_USER` + `LIQUORICE_KEY`, `NATIVE_API_KEY` | RFQ venue credentials; a venue without them is skipped. Euclid needs none and runs on Ethereum | |
| `METRIC_API_KEY` | Metric (pAMM) credentials; required when `--pamm` lists `metric` | |
| `EFFICIENT_PROP_STATE_URLS` | Comma-separated URLs answering `titan_getPammStateOverrides` with the next block's state map, read every poll; each listing is quoted from the answer for the block after the latest that covers it, of several the one with its maker's newest word: such an answer writes the listing's quote word with a stamp that block fills (or one carried from the latest block, which the latest block's own word must equal), under the desk epoch and on a desk the latest block shows not stopped, writes no slot of the maker's desk contract but the pairs' words, and has no two entries disagreeing on a slot of it or of the price contract the listing reads. A listing is served only where that answer also writes the price contract it reads (its live source's). An answer that arrives after the other URLs' merge window is not used. Optional: unset, the protocol's URL for the chain. Refused on Base, Arbitrum and Robinhood. A route that lands in a block without the maker's update reverts `NoWord`, and the taker pays the gas | `https://<api host>/v1/<chain id>/state` |
| `EFFICIENT_PROP_APPROVED_DESKS` | Comma-separated desk contracts (one per maker, the front's `deskCellOf` of a desk id) whose listings are served, in place of the protocol's list for the chain. Optional. Anyone can reserve a listing and post quotes to it, so a listing of any other desk is left out | `0x7B5E145257eCb84Aa35c748b9941df564750a1d0` (the first maker's, on Ethereum) |
| `LIQUIDFI_VOUCHER_API_KEY` | Optional: PancakeSwap LiquidFi voucher service key; with `--pamm liquidfi`, quotes with the discount vouchers issued to the chain's TychoRouter | |

The front and its listing-door factory have one address on every chain, which the feed knows: `0x0000000000aA12e24c43369A03A4b916D3Cd7CED` and `0x96aff8335B2Ad024557885e76338A519DE788e95`. They are live on all five chains. Swaps are encoded on the chains whose `PropAMMExecutor` is in `executor_addresses.json`, today Ethereum (`0xc196f22d69d41A2B1DbF6ef8d28C09bc2CA4E4fa`) and Base (`0xF30f4c985fCA63913f421F78058031FA6514eF7f`); on the others they are simulated and skipped at encoding.

### Command Line Arguments

| Argument                   | Default    | Description                                                                                                      |
|----------------------------|------------|------------------------------------------------------------------------------------------------------------------|
| `--chain`                  | `ethereum` | Blockchain to test against                                                                                       |
| `--protocols`              | -          | Comma-separated list of protocols to test. Defaults to all protocols                                             |
| `--max-simulations`        | `10`       | Maximum simulations (of updated states) per update                                                               |
| `--max-simulations-stale`  | `10`       | Maximum simulations (of stale states) per update per protocol                                                    |
| `--parallel-simulations`   | `5`        | Number of concurrent simulations                                                                                 |
| `--parallel-updates`       | `5`        | Number of concurrent update processors                                                                           |
| `--tvl-threshold`          | chain's medium tier | TVL threshold in native tokens for filtering; without it, the chain's default for about $200K |
| `--tvl-buffer-ratio`       | `1.1`      | A component is removed when its TVL drops below `--tvl-threshold` divided by this                                |
| `--protocol-tvl-thresholds` | -         | Comma-separated `protocol=threshold` pairs. Each one replaces `--tvl-threshold` for its protocol. Every named protocol must be enabled |
| `--metrics-port`           | `9898`     | Port for Prometheus metrics server                                                                               |
| `--disable-onchain`        | `false`    | Skip on-chain protocol testing                                                                                   |
| `--disable-rfq`            | `false`    | Skip the RFQ book feeds (Bebop, Hashflow, Liquorice, Native, Euclid)                                             |
| `--disable-pamm`           | `false`    | Skip the pAMM book feeds. Conflicts with `--pamm`                                                                |
| `--pamm`                   | `metric`   | Comma-separated pAMM venues to run (`metric`, `baibai`, `elfomofi`, `hanji`, `liquidfi`, `efficient-prop`); replaces the default list. `baibai` and `hanji` run on Base only, `elfomofi` on Base, BSC and Robinhood, and `liquidfi` on BSC and Base; all four read their books over `RPC_URL`; `efficient-prop` (the listing doors) reads its books over `RPC_URL` on Ethereum, Base, BSC, Arbitrum and Robinhood and needs no variable (`EFFICIENT_PROP_APPROVED_DESKS`, and `EFFICIENT_PROP_STATE_URLS` on Ethereum and BSC, replace the protocol's defaults). A listed venue missing its credentials, or whose feed fails to build, fails the run |
| `--rfq-all-pairs`          | `false`    | Publish each RFQ venue as one component for every pair it prices                                                 |
| `--disable-price-level-stream` | `false` | Skip Titan pAMM price level stream testing (only active on Ethereum)                                            |
| `--price-level-stream-block-interval` | `1` | Emit one sampled price level update per this many blocks                                                    |
| `--price-level-stream-stale-threshold-secs` | `10` | Seconds without a Titan message before marking served pAMMs stale in metrics (0 disables)              |
| `--skip-messages-duration` | `600`      | Book stream skip duration (seconds) after processing a message                                                   |
| `--rpc-poll-attempts`      | `10`       | Attempts to poll the RPC when the update's block is ahead of it                                                  |
| `--rpc-poll-interval-ms`   | `500`      | Milliseconds between those attempts                                                                              |
| `--test-every-n-updates`   | `1`        | Test every Nth protocol update (alias `--test-every-n-blocks`); every update's state is ingested either way    |
| `--partial-blocks`         | `false`    | Stream partial block updates (flashblocks)                                                                       |
| `--stale-threshold-secs`   | `30`       | Seconds without a protocol update before every known protocol is marked stale in metrics (0 disables)            |
| `--min-token-quality`      | -          | Minimum token quality to load (100 when not given)                                                               |
| `--max-days-since-last-trade` | -       | Maximum days since a token last traded (chain-specific default when not given)                                   |
| `--disable-execution`      | `false`    | Simulate only: no swap encoding or execution                                                                     |
| `--bypass-executor-timelock` | `false`  | Mark every known executor as activated in the simulation's state overrides                                       |
| `--always-test-components` | -          | Comma-separated list of component IDs to test every block                                                        |
| `--max-blocks`             | `0`        | Maximum number of blocks to process before exiting (0 = run indefinitely). When set, prints a summary at the end |

## Running Locally

```bash
# Set required environment variables
export RUST_LOG=tycho_integration_test=info,tycho_test=debug,error
export TYCHO_URL=tycho-dev.propellerheads.xyz
export TYCHO_API_KEY=<your-tycho-key>
export RPC_URL=https://your-rpc-endpoint

# Run with default settings
cargo run --package tycho-integration-test

# Run with custom parameters
cargo run --package tycho-integration-test -- \
  --chain ethereum \
  --disable-rfq \
  --disable-pamm \
  --protocols uniswap_v2 \
  --max-simulations 20 \
  --parallel-simulations 10

# Run with specific components to always test
cargo run --package tycho-integration-test -- \
  --always-test-components component_id_1,component_id_2,component_id_3

# Test low-TVL pools of some protocols without lowering the threshold for the others
cargo run --package tycho-integration-test -- \
  --chain base \
  --protocol-tvl-thresholds lunarbase=10,pancakeswap_infinity_cl=3

# Run for a specific number of blocks and get a summary
cargo run --package tycho-integration-test -- \
  --chain ethereum \
  --max-blocks 10 \
  --protocols uniswap_v2,uniswap_v3
```

## Strict packages

A protocol whose package sets `harness: strict` in its `integration_test.tycho.yaml`
(`protocols/testing/README.md`, "Strict mode") gets limit probes on top of the swap above; every
other protocol gets only that swap. The yamls are embedded at build time. For each direction the
swap above tests, the probe swaps one size relative to the limit, in turn: 0.1%, 1%, 10%, then the
limit (`ProbeSize::ALL`), and one unit past a hard or under-cap limit, in the same batch
(`checks::limits`). A soft limit's claim, that twice the limit quotes, is checked in simulation.

| Check | Passes when |
|---|---|
| `sim.ladder` | a fraction quotes |
| `exec.ladder` | a fraction executes for its quote, less the router fee, within the tolerance the component declares, else the package's (exact without either) |
| `limits.at_limit` | the limit quotes, and executes as the fractions must |
| `limits.past_limit` | past the limit, the venue behaves as the declared kind claims: one unit past a hard limit the quote errors and, once the limit executed, the swap reverts (fails `past_limit_executed` otherwise); one unit past an under-cap limit the quote and the swap succeed (fails `past_limit_reverted` otherwise); twice a soft limit quotes |
| `limits.max_output` | the quote at the limit pays no more than `get_limits`' max output |

The limit comes from the component's `limits` when a test lists it, else the package's. The probes
size from `get_limits` as protocol-testing's `range` does, capped at `int128::MAX`
(`executable_max_input`); past a capped limit nothing is probed (`execution_cap`).

Each turn records each of its checks exactly once (`limit_probes::Turn`). A check that cannot run
is `not_run`, with a reason from `limit_probes::NotRun`; a failure has a reason from
`limit_probes::Fail`; their docs say what each means. Outcomes go to
`tycho_integration_check_total{protocol, check, outcome, reason, size}` and executed drift to
`tycho_integration_probe_drift_bps{protocol, size}`, never to the realistic swap's metrics; a
failure is also logged with `event_type="check_failure"` and the component.

## Dashboards

`grafana/integration-test.json` (the Integration test dashboard, with its "Strict checks" row) and
`grafana/pamm-simulation-quality.json` (the price level swaps this service checks, and the stream's
own `price_level_stream_*` series) are imported into Grafana by hand after an edit.
