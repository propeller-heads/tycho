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
- **Efficient PropAMM listing doors**: `--pamm efficient-prop`, Ethereum, Base, BSC, Arbitrum and Robinhood (the test runs `without_fallback_router()`, so a listing is served only at a gas figure: on the hook pair of a version 5 pool the crate holds one in no credit mode on Ethereum (`CLASS_GAS_TABLE`), and in credit mode 1 or 2 its pool's lenders', Morpho Blue on Ethereum and Venus on BSC (`CREDIT_GAS_TABLE`); any other listing needs its gas named in `EFFICIENT_PROP_CREDIT_LISTINGS`; `PropAMMExecutor` is live on Ethereum and Base and pending PropellerHeads confirmation/deployment on BSC, Arbitrum and Robinhood); one book per listing door, sampled from the door's own quotes over `RPC_URL` (on Ethereum and BSC at the next block, under the state map `EFFICIENT_PROP_STATE_URLS` serves), executed through the generic `PropAMMExecutor` (the test builds the feed `without_fallback_router()`, the default on Ethereum being the fallback router, whose swaps need a fallback pool the test does not name). On Ethereum each book is priced for the block after the node's latest, and its swaps run where it was priced: on the state after the block the feed read (fetched by the hash the feed named it by, or by its number where it named none, whatever the head is by then), in the next block's context at the time the feed's block override set, under the state map's state override the doors were asked under. A book priced under a `prevRandao` (BSC) is left out, since the harness sets none. A door refusal (`NoWord`) there is a failure of the book or the map, not of the block
- **Price Level Stream**: Titan pAMM price level stream venues (`pricelevelstream:*`, Ethereum only)

## Configuration

### Environment Variables

| Variable        | Description                | Example                                    |
|-----------------|----------------------------|--------------------------------------------|
| `RUST_LOG`      | Logging configuration      | `tycho_integration_test=info,error`        |
| `TYCHO_URL`     | Tycho indexer endpoint     | `tycho-dev.propellerheads.xyz`             |
| `RPC_URL`       | Blockchain RPC endpoint; the BaiBai, ElFomoFi, Hanji, LiquidFi and listing-door feeds poll it too, so it must be a node of the chain they run on (Base for `--pamm baibai` or `--pamm hanji`); for `--pamm liquidfi` it must also apply block overrides on `eth_call` | `https://eth-mainnet.alchemyapi.io/v2/...` |
| `TYCHO_API_KEY` | API key for Tycho services; defaults to `sampletoken` | `your-api-key`                             |
| `TYCHO_NO_TLS`  | Connect to Tycho over plain HTTP/WS (a local instance) | `true`                     |
| `BEBOP_KEY`, `HASHFLOW_USER` + `HASHFLOW_KEY`, `LIQUORICE_USER` + `LIQUORICE_KEY`, `NATIVE_API_KEY` | RFQ venue credentials; a venue without them is skipped. Euclid needs none and runs on Ethereum | |
| `METRIC_API_KEY` | Metric (pAMM) credentials; required when `--pamm` lists `metric` | |
| `EFFICIENT_PROP_FRONT` | The Efficient PropAMM front proxy; required when `--pamm` lists `efficient-prop` | |
| `EFFICIENT_PROP_FACTORY` | The listing-door factory serving that front; required when `--pamm` lists `efficient-prop` | |
| `EFFICIENT_PROP_QUOTE_LAYOUT` | The layout of the quote contract the makers' updates write, read on Ethereum and BSC: the only value is `builder`, the layout on both. Required with `efficient-prop` on Ethereum and BSC, refused on Base, Arbitrum and Robinhood, whose storage-lane path samples the doors and reads no quote contract | `builder` |
| `EFFICIENT_PROP_CELL_CODEHASH` | The creation code hash of the desk contracts (the front's `CELL_CODEHASH`): a maker's desk contract is the front's CREATE2 child at salt `(1 << 252) \| desk` under it, which the front's `deskCellOf` must confirm. Required with `efficient-prop` on every chain (the builder desk hash on Ethereum and BSC; what the front's `CELL_CODEHASH()` answers on Base, Arbitrum and Robinhood): a listing is served only where its desk contract is approved. To pin the doors' creation code hash too, set `EFFICIENT_PROP_DOOR_CODEHASH` below | `0x531dbe74be7f7326b30d9d2bf030853193a26aadf59185a30b26f4a3c17a9e07` |
| `EFFICIENT_PROP_IMPLEMENTATIONS` | Comma-separated front implementations the feed accepts; a poll that finds the front on another ends the feed. Required when `--pamm` lists `efficient-prop` | |
| `EFFICIENT_PROP_STATE_URLS` | Comma-separated URLs answering `titan_getPammStateOverrides` with the next block's state map, read every poll; each listing is quoted from the first URL whose answer for the block after the latest covers it: the answer writes the listing's quote word with a stamp that block fills (or one carried from the latest block, which the latest block's own word must equal), under the desk epoch and on a desk the latest block shows not stopped, writes no slot of the maker's desk contract but the pairs' words, and has no two entries disagreeing on a slot of it or of the price contract the listing reads. A listing is served only where that answer also writes the price contract it reads (its live source's). Answers that arrive after the other URLs' merge window are not seen until the next poll. Required with `efficient-prop` on Ethereum and BSC, refused on Base, Arbitrum and Robinhood. A route that lands in a block without the maker's update reverts `NoWord`, and the taker pays the gas | `https://<api host>/v1/1/state` |
| `EFFICIENT_PROP_DOOR_CODEHASH` | Optional. The listing doors' creation code hash: a poll that finds the factory answering another ends the feed. Unset, the factory's own answer is taken | |
| `EFFICIENT_PROP_PRICE_SOURCES` | Comma-separated ids of the front's price sources a listing reading a price print may be bound to and be served; unset, only listings reading no print are served. A source's code runs inside the quote and again inside the fill and can tell the two apart, by what the call reads of its transaction and block and by state the fill has already changed when the source runs (the front's lock, the input already at the door), so approve a source only where its code cannot change and its answer comes from its own stored prices and the clock alone; a guarded source needs approval as any other. The same holds of a listing's two tokens, which are not screened: name only tokens in the book configuration whose code cannot change and moves exactly the amounts asked | `<source ids>` |
| `EFFICIENT_PROP_APPROVED_DESKS` | Comma-separated desk contracts (one per maker, the front's `deskCellOf` of a desk id) whose listings are served. Anyone can reserve a listing and post quotes to it, so a listing of any other desk is left out. Unset, nothing is served but what the list below names | |
| `EFFICIENT_PROP_APPROVED_DESKS_URL` | Not served at any URL yet: until a list is, leave it unset and name the desks in `EFFICIENT_PROP_APPROVED_DESKS`, which then rule alone. A URL answering a GET with `{"chainId": 1, "updatedAt": <Unix seconds>, "desks": ["0x…"]}`. The last list read replaces `EFFICIENT_PROP_APPROVED_DESKS` (an empty one approves nobody) until its read is ten minutes old, after which those desks rule less the ones the list left out; a failed read, any status but 200, another chain's answer or an older one changes nothing | |
| `EFFICIENT_PROP_CREDIT_LISTINGS` | The gas of the listings to serve that the crate holds no figure for: those of credit mode 3, of a pair past the pool's hook pair, of a stock token's pair (an asset-module pair, whose module's rules run inside every fill), of a pool of any version but 5, in no credit mode off Ethereum, and with a credit mode off Ethereum and BSC. A listing of credit mode 1 or 2 on the hook pair of a version 5 pool needs none there: it is charged by its pool's lenders, Morpho Blue on Ethereum and Venus on BSC, and quoted only the sizes its pool's own tokens pay where another lends to its pair. Gas named here wins. Comma-separated `listing=custody sell:custody buy:route sell:route buy`: a fill its pool's custody pays, selling the base and buying it, then a fill through the pool's credit route, which borrows or repays at the pool's lender inside the swap. Measure the four on the listing's own pool while it holds some of both tokens, through the chain's `PropAMMExecutor`, taking the gas of its `swap` frame (the door's `swap` call and what it calls), not the router call and not the transaction (Ethereum's, or Base's at `0xF30f4c985fCA63913f421F78058031FA6514eF7f`; BSC, Arbitrum and Robinhood list none yet), each less the refund its transaction earns as a single fill (trace it: 19,900 on a custody fill, more on a route), and name the least seen of each over the pool's states: a charge must not be over what a first fill in a fresh block spends, and where a route may draw at more than one lender, name the cheaper one's figure. A listing in no credit mode is charged the custody pair alone: give those two again as its route pair, or `-` for both. Give `-` for both as well on a listing with a credit mode whose route was never measured, as none can be while its credit path is off (`117990:113508:-:-`): it is then served only the sizes its pool's balance pays. A fifth figure, optional, is the dearest fill measured on the listing before refunds, on any path and pool state (`...:route buy:dearest before refunds`). The feed refuses one under the dearest of the four plus 19,900: a charge is net of its refund, and every fill traced refunds at least 19,900. The book of a listing with a credit mode named here names what a swap's call adds to a gas limit (`gas_limit_addition`, that figure with 25% on top) only where you give it, on a pool of its own or on one it shares; the book of a listing in no credit mode sizes that addition from the fifth figure where it is over the custody fill plus 19,900 (`95825:96239:95825:96239:150000` gives 187,500, not 145,174). Unset, only the listings the crate holds a figure for are served, none on Base, Arbitrum and Robinhood | |
| `LIQUIDFI_VOUCHER_API_KEY` | Optional: PancakeSwap LiquidFi voucher service key; with `--pamm liquidfi`, quotes with the discount vouchers issued to the chain's TychoRouter | |

`PropAMMFront` is live on Ethereum and BNB Chain, behind the proxy `0x0000000000aA12e24c43369A03A4b916D3Cd7CED` and the listing-door factory `0x96aff8335B2Ad024557885e76338A519DE788e95` on both. The proxy runs the implementation `0x846F1436b049bbA0631B8CE17F9FDb7d47468a26` on Ethereum (runtime code hash `0xbc9a2a3b2eb0e4d085c64e29f336ad9d5efc26434400d23cbdba5c05077993cf`). On BNB Chain, `0xb7F96016603788C16ed05E580B7c32B98a9e0ae5` (`0x5e13aa46e522ffd99d61110f3a98a0543b7220308cd1e4a47059c3dad0d76c98`) replaces `0xB375Cd472B8a13Ef11446F5b28D4fE7723C204a3` (`0xa9a805ee7e6aebb3c8ad7da45b4c65f26c3da58ace6cf7eee05f66175a6bee91`): name both in `EFFICIENT_PROP_IMPLEMENTATIONS` and the feed runs on when the front changes from one to the other. `EFFICIENT_PROP_APPROVED_DESKS=0x7B5E145257eCb84Aa35c748b9941df564750a1d0`, and the BNB BAP-710 block door is `0x5c763d9c322ab8E6e5EF550d4B9793aE67b9E93d`. The storage fronts of Base, Arbitrum and Robinhood are not deployed yet. Block cadence is 200 ms on Base (`clockMode == 2` via BaseTime), 450 ms on BNB Chain (supporting `clockMode == 0` whole seconds and BEP-706 `0x70` millisecond precompile `clockMode == 3`), and sub-second blocks (variable cadence, whole-second timestamp, `clockMode == 0`) on Arbitrum and Robinhood. The crate's presets (`EfficientPropFeedBuilder::ethereum` and `bnb`) hold those two deployments; Base, Arbitrum and Robinhood have none. This harness uses no preset: on every chain, fill every `EFFICIENT_PROP_*` variable from the deployment you test. `EFFICIENT_PROP_CELL_CODEHASH` is `0x531dbe74be7f7326b30d9d2bf030853193a26aadf59185a30b26f4a3c17a9e07` (`BUILDER_DESK_CODEHASH`) on Ethereum and BNB Chain, where the feed refuses any other with "is not a desk code hash this integration reads". On Base, Arbitrum and Robinhood it is what the front's `CELL_CODEHASH()` answers, any 32 bytes but zero: unset or zero, the feed does not build, and a front answering another hash ends it. A front whose desks use another storage layout needs a release of the crate, whatever the hash says. Name the gas of each listing the crate holds no figure for in `EFFICIENT_PROP_CREDIT_LISTINGS`, measured on its pool through the chain's `PropAMMExecutor` (live at `0xc196f22d69d41A2B1DbF6ef8d28C09bc2CA4E4fa` on Ethereum and `0xF30f4c985fCA63913f421F78058031FA6514eF7f` on Base; pending PropellerHeads confirmation/deployment on BNB Chain, Arbitrum and Robinhood, where swaps are simulated and skipped at encoding until listed in `executor_addresses.json`).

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
| `--pamm`                   | `metric`   | Comma-separated pAMM venues to run (`metric`, `baibai`, `elfomofi`, `hanji`, `liquidfi`, `efficient-prop`); replaces the default list. `baibai` and `hanji` run on Base only, `elfomofi` on Base, BSC and Robinhood, and `liquidfi` on BSC and Base; all four read their books over `RPC_URL`; `efficient-prop` (the listing doors) reads its books over `RPC_URL` on Ethereum, Base, BSC, Arbitrum and Robinhood and needs the `EFFICIENT_PROP_*` variables (`EFFICIENT_PROP_STATE_URLS` on Ethereum and BSC; the test checks the front's implementation by its address alone, where the crate's presets also pin its chain's code hash). A listed venue missing its credentials, or whose feed fails to build, fails the run |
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
