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
- **pAMM Book Feeds**: venues selected by `--pamm` (default: Metric; BaiBai and Hanji on Base and ElFomoFi on Base, BSC and Robinhood when listed). ElFomoFi's and Hanji's swaps are simulated, but fail to encode and are skipped with a warning until their executors are deployed and listed in `executor_addresses.json`.
- **Efficient PropAMM listing doors**: `--pamm efficient-prop`, Ethereum, Base, BSC, Arbitrum and Robinhood (Base, BSC, Arbitrum and Robinhood serve a listing only with its gas named in `EFFICIENT_PROP_CREDIT_LISTINGS`; `PropAMMExecutor` is live on Ethereum and Base and pending PropellerHeads confirmation/deployment on BSC, Arbitrum and Robinhood); one book per listing door, sampled from the door's own quotes over `RPC_URL` (on Ethereum and BSC at the next block, under the state map `EFFICIENT_PROP_STATE_URLS` serves), executed through the generic `PropAMMExecutor` (the test builds the feed `without_fallback_router()`, the default on Ethereum being the fallback router, whose swaps need a fallback pool the test does not name). On Ethereum each book is priced for the block after the node's latest, and its swaps run where it was priced: on the state after the block the feed read (fetched by the hash the feed named it by, or by its number where it named none, whatever the head is by then), in the next block's context at the time the feed's block override set, under the state map's state override the doors were asked under. A book priced under a `prevRandao` (BSC) is left out, since the harness sets none. A door refusal (`NoWord`) there is a failure of the book or the map, not of the block
- **Efficient pools**: `--pamm flamm`, Ethereum, Base, BSC, Arbitrum and Robinhood; one book per pool's hook pair, a ladder of the pool's own `previewSwap` answers read over `RPC_URL`, served for the hooks and price feeds the `FLAMM_*` variables name, executed through the generic `PropAMMExecutor` on Ethereum (`0xc196f22d69d41A2B1DbF6ef8d28C09bc2CA4E4fa`) and Base (`0xF30f4c985fCA63913f421F78058031FA6514eF7f`). BSC, Arbitrum and Robinhood await PropellerHeads confirmation/deployment of `PropAMMExecutor` (`PropAMMSwapEncoder` already accepts all five chains once configured), so swaps on those three chains are simulated, fail to encode and are skipped with a warning until listed in `executor_addresses.json` (existing `flamm` gas-table rows cover prior-generation Ethereum, Base and BSC hook classes only without bundled receipt files; newly deployed `poolCodeVersion() == 5` pools, Arbitrum and Robinhood fail closed in the gas table until live-fork fills are recorded with receipts)
- **Price Level Stream**: Titan pAMM price level stream venues (`pricelevelstream:*`, Ethereum only)

## Configuration

### Environment Variables

| Variable        | Description                | Example                                    |
|-----------------|----------------------------|--------------------------------------------|
| `RUST_LOG`      | Logging configuration      | `tycho_integration_test=info,error`        |
| `TYCHO_URL`     | Tycho indexer endpoint     | `tycho-dev.propellerheads.xyz`             |
| `RPC_URL`       | Blockchain RPC endpoint; the BaiBai, ElFomoFi, Hanji, listing-door and Efficient pools feeds poll it too, so it must be a node of the chain they run on (Base for `--pamm baibai` or `--pamm hanji`) | `https://eth-mainnet.alchemyapi.io/v2/...` |
| `TYCHO_API_KEY` | API key for Tycho services; defaults to `sampletoken` | `your-api-key`                             |
| `TYCHO_NO_TLS`  | Connect to Tycho over plain HTTP/WS (a local instance) | `true`                     |
| `BEBOP_KEY`, `HASHFLOW_USER` + `HASHFLOW_KEY`, `LIQUORICE_USER` + `LIQUORICE_KEY`, `NATIVE_API_KEY` | RFQ venue credentials; a venue without them is skipped. Euclid needs none and runs on Ethereum | |
| `METRIC_API_KEY` | Metric (pAMM) credentials; required when `--pamm` lists `metric` | |
| `EFFICIENT_PROP_FRONT` | The Efficient PropAMM front proxy; required when `--pamm` lists `efficient-prop` | |
| `EFFICIENT_PROP_FACTORY` | The listing-door factory serving that front; required when `--pamm` lists `efficient-prop` | |
| `EFFICIENT_PROP_QUOTE_LAYOUT` | The layout of the quote contract the makers' updates write, read on Ethereum and BSC: the only value is `builder`, the layout on both. Required with `efficient-prop` on Ethereum and BSC, refused on Base, Arbitrum and Robinhood, whose storage-lane path samples the doors and reads no quote contract | `builder` |
| `EFFICIENT_PROP_CELL_CODEHASH` | The creation code hash of the desk contracts (the front's `CELL_CODEHASH`): a maker's desk contract is the front's CREATE2 child at salt `(1 << 252) \| desk` under it, which the front's `deskCellOf` must confirm. Required with `efficient-prop` on every chain: a listing is served only where its desk contract is approved. No door code hash is configured: the feed reads it from the factory | `<filled at the deploy>` |
| `EFFICIENT_PROP_IMPLEMENTATIONS` | Comma-separated front implementations the feed accepts; a poll that finds the front on another ends the feed. Required when `--pamm` lists `efficient-prop` | |
| `EFFICIENT_PROP_STATE_URLS` | Comma-separated URLs answering `titan_getPammStateOverrides` with the next block's state map, read every poll; each listing is quoted from the first URL whose answer for the block after the latest covers it: the answer writes the listing's quote word with a stamp that block fills (or one carried from the latest block, which the latest block's own word must equal), under the desk epoch and on a desk the latest block shows not stopped, writes no slot of the maker's desk contract but the pairs' words, and has no two entries disagreeing on a slot of it or of the price contract the listing reads. A listing is served only where that answer also writes the price contract it reads (its live source's). Answers that arrive after the other URLs' merge window are not seen until the next poll. Required with `efficient-prop` on Ethereum and BSC, refused on Base, Arbitrum and Robinhood. A route that lands in a block without the maker's update reverts `NoWord`, and the taker pays the gas | `https://<api host>/v1/1/state` |
| `EFFICIENT_PROP_DOOR_CODEHASH` | Optional. The listing doors' creation code hash: a poll that finds the factory answering another ends the feed. Unset, the factory's own answer is taken | |
| `EFFICIENT_PROP_PRICE_SOURCES` | Comma-separated ids of the front's price sources a listing reading a price print may be bound to and be served; unset, only listings reading no print are served. A source's code runs inside the quote and again inside the fill and can tell the two apart, by what the call reads of its transaction and block and by state the fill has already changed when the source runs (the front's lock, the input already at the door), so approve a source only where its code cannot change and its answer comes from its own stored prices and the clock alone; a guarded source needs approval as any other. The same holds of a listing's two tokens, which are not screened: name only tokens in the book configuration whose code cannot change and moves exactly the amounts asked | `<source ids>` |
| `EFFICIENT_PROP_APPROVED_DESKS` | Comma-separated desk contracts (one per maker, the front's `deskCellOf` of a desk id) whose listings are served. Anyone can reserve a listing and post quotes to it, so a listing of any other desk is left out. Unset, nothing is served but what the list below names | |
| `EFFICIENT_PROP_APPROVED_DESKS_URL` | Not served at any URL yet: until a list is, leave it unset and name the desks in `EFFICIENT_PROP_APPROVED_DESKS`, which then rule alone. A URL answering a GET with `{"chainId": 1, "updatedAt": <Unix seconds>, "desks": ["0x…"]}`. The last list read replaces `EFFICIENT_PROP_APPROVED_DESKS` (an empty one approves nobody) until its read is ten minutes old, after which those desks rule less the ones the list left out; a failed read, any status but 200, another chain's answer or an older one changes nothing | |
| `EFFICIENT_PROP_CREDIT_LISTINGS` | The listings with a credit mode, the listings of a stock token's pair (an asset-module pair, whose module's rules run inside every fill), and the listings of any other pair and place (the crate holds no gas figure of its own), to serve, each with the gas its fills are charged, comma-separated `listing=custody sell:custody buy:route sell:route buy`: a fill its pool's custody pays, selling the base and buying it, then a fill through the pool's credit route, which borrows or repays at the pool's lender inside the swap. Measure the four on the listing's own pool while it holds some of both tokens, through the chain's `PropAMMExecutor`, taking the gas of its `swap` frame (the door's `swap` call and what it calls), not the router call and not the transaction (Ethereum's, or Base's at `0xF30f4c985fCA63913f421F78058031FA6514eF7f`; BSC lists none), each less the refund its transaction earns as a single fill (trace it: 19,900 on a custody fill, more on a route), and name the least seen of each over the pool's states: a charge must not be over what a first fill in a fresh block spends, and where a route may draw at more than one lender, name the cheaper one's figure. A listing in no credit mode is charged the custody pair alone: give those two again as its route pair. A fifth figure, optional, is the dearest fill measured on the listing before refunds, on any path and pool state (`...:route buy:dearest before refunds`). The feed refuses one under the dearest of the four plus 19,900: a charge is net of its refund, and every fill traced refunds at least 19,900. The book of a listing with a credit mode names what a swap's call adds to a gas limit (`gas_limit_addition`, that figure with 25% on top) only where you give it, on a pool of its own or on one it shares; the book of a listing in no credit mode sizes that addition from the fifth figure where it is over the custody fill plus 19,900 (`95825:96239:95825:96239:150000` gives 187,500, not 145,174). Unset, no listing with a credit mode, no stock listing and no listing of another pair is served | |
| `FLAMM_FACTORIES` | Efficient pools factories, comma-separated; required when `--pamm` lists `flamm`. Deterministic CREATE3 addresses: `FLAMMFactory` (`0x3a3c16fc371CE630Dd4E672b7fDEC632DAD7Ea69`), `MMRouter` (`0x45B01A518de2742F21f7083ef6A8cd90622f249b`), `PriceFeed` (`0x45f0A880759A4F8dc15e3d7840A44C07Afa82dC6`) and `PropAMMLauncher` (`0x2E95bEe8dC99C8d3B39960b18692F618de3becc9`) are live on all five chains (Ethereum `1`, Base `8453`, BNB Chain `56`, Arbitrum `42161`, Robinhood `4663`); `PropAMMSwapDoor` (`0x2602b4eCe95f2c2Eb39b11012Bd9E90320280cb1`) is live on Ethereum (`1`) and BNB Chain (`56`) and deterministic not yet deployed on Base (`8453`), Arbitrum (`42161`) and Robinhood (`4663`). Pools launched on a listed `PropAMMFront` are excluded from passive `pamm:flamm` routing. Existing rows in `flamm/gas_table.rs` cover prior-generation hook-class hashes only (Ethereum, Base, BSC; no receipt file bundled); newly deployed `poolCodeVersion() == 5` pools, unpinned token pairs, and Arbitrum/Robinhood pools strictly fail closed until live-fork fills are recorded with receipts. `PropAMMExecutor` compatibility for `pamm:flamm` is inferred from the `PropAMMExecutor` interface and awaiting PropellerHeads confirmation (BNB Chain, Arbitrum and Robinhood also await `PropAMMExecutor` deployment and `executor_addresses.json` entries). Verify or rebuild the committed `FlammSampler.sol` runtime with `solc 0.8.33` (`0.8.33+commit.64118f21`, via-IR, optimizer 1 run, `paris`, no CBOR metadata) via `python3 crates/tycho-simulation/src/pamm/protocols/flamm/assets/build_sampler.py --check`. A pool is served where its hook class and price feed are listed | |
| `FLAMM_POOLS` | The Efficient pools to serve, comma-separated, whatever their hook and price feed; replaces the lists below | |
| `FLAMM_HOOK_CLASSES` | The hook classes an Efficient pool may run on, comma-separated | |
| `FLAMM_PRICE_FEEDS`, `FLAMM_PRICE_FEED_CODE_HASHES` | The price feeds an Efficient pool may read, by address or by code hash, comma-separated | |

The deterministic cross-chain `PropAMMFront` proxy is `0x0000000000aA12e24c43369A03A4b916D3Cd7CED` across all five chains (live on Ethereum and BNB Chain, with storage fronts not yet deployed on Base, Arbitrum and Robinhood; Ethereum's current implementation is `0xB375Cd472B8a13Ef11446F5b28D4fE7723C204a3`, and `0x846F1436b049bbA0631B8CE17F9FDb7d47468a26` with verified runtime codehash `0xbc9a2a3b2eb0e4d085c64e29f336ad9d5efc26434400d23cbdba5c05077993cf` is scheduled, not yet executed — `payPoolOf` returns a credit listing's pool only from the upgrade's execution; `EFFICIENT_PROP_FACTORY=0x96aff8335B2Ad024557885e76338A519DE788e95`, `EFFICIENT_PROP_APPROVED_DESKS=0x7B5E145257eCb84Aa35c748b9941df564750a1d0`, and BNB BAP-710 block door `0x5c763d9c322ab8E6e5EF550d4B9793aE67b9E93d`). Block cadence is 200 ms on Base (`clockMode == 2` via BaseTime), 450 ms on BNB Chain (reads whole seconds until BEP-706 is active), and sub-second blocks (variable cadence, whole-second timestamp, `clockMode == 0`) on Arbitrum and Robinhood. The crate's built-in presets (`EfficientPropDeployment::ethereum()`, `base()`, `bnb()`, `arbitrum()` and `robinhood()`) carry `PropAMMFront` and their chain's desk code hash while still holding zero factory/implementation placeholders until each chain's implementation code hashes are pinned (Arbitrum and Robinhood implementation hashes are not configured (zero placeholder refuses)), so they refuse to build until filled. Fill every `EFFICIENT_PROP_*` variable from the deployment you test. `EFFICIENT_PROP_CELL_CODEHASH` must be one of the two desk code hashes the feed reads: `0x531dbe74be7f7326b30d9d2bf030853193a26aadf59185a30b26f4a3c17a9e07` (`BUILDER_DESK_CODEHASH`, the desks of Ethereum and BNB Chain) or `0xade6bed471ff001d34bbcfe90483318afba0d247129f26795e32f0c9817daef0` (`STORAGE_DESK_CODEHASH`, provisional packed storage desks for Base, Arbitrum and Robinhood until those storage fronts deploy and read back on-chain). The feed refuses any other with "is not a desk code hash this integration reads". Name each listing's gas in `EFFICIENT_PROP_CREDIT_LISTINGS`, measured on its pool through the chain's `PropAMMExecutor` (live at `0xc196f22d69d41A2B1DbF6ef8d28C09bc2CA4E4fa` on Ethereum and `0xF30f4c985fCA63913f421F78058031FA6514eF7f` on Base; pending PropellerHeads confirmation/deployment on BNB Chain, Arbitrum and Robinhood, where swaps are simulated and skipped at encoding until listed in `executor_addresses.json`).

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
| `--pamm`                   | `metric`   | Comma-separated pAMM venues to run (`metric`, `baibai`, `elfomofi`, `hanji`, `efficient-prop`, `flamm`); replaces the default list. `baibai` and `hanji` run on Base only, `elfomofi` on Base, BSC and Robinhood, and all three read their books over `RPC_URL`; `efficient-prop` (the listing doors) reads its books over `RPC_URL` on Ethereum, Base, BSC, Arbitrum and Robinhood and needs the `EFFICIENT_PROP_*` variables (`EFFICIENT_PROP_STATE_URLS` on Ethereum and BSC; the test checks the front's implementation by its address alone, where the crate's presets also pin its chain's code hash); `flamm` (the pools' own curves) runs on Ethereum, Base, BSC, Arbitrum and Robinhood, reads its books over `RPC_URL` and serves what the `FLAMM_*` variables name. A listed venue missing its credentials, or whose feed fails to build, fails the run |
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
