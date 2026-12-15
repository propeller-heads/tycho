# LunarBase V2 on BNB Smart Chain

Use `lunarbase_v2` alongside the existing `lunarbase` integration. Each V2
component trades one BASE asset against USDT (CASH). The BSC Core is
`0x00008a130e1a6b9195c17818cacf5d9990aa1b99`. A component ID is the hex
encoding of the 20-byte Core address followed by the zero-based lane ID as
an 8-byte big-endian integer. Static attributes are `core`, `lane_id`,
`base` and `cash`. Native BNB uses address zero in Tycho and the all-`ee`
sentinel in Core calls.

## Indexing and verification

The manifest starts at block 139501270. The parent snapshot in
[bootstrap.json](bootstrap.json) contains lanes 0 (BNB), 1 (NVDAB) and
2 (BTCB). Core and all three lanes were paused. The indexer verifies the
parent hash and binds the seed to the manifest's Core, CASH and router.
The first replayed block's last successful transaction anchors the initial
components. To reproduce the parent with Python 3, pycryptodome and a BSC
archive endpoint, run `BSC_RPC="$BSC_ARCHIVE_URL" python3 bootstrap.py 139501269`.
The capture script checks storage version 5, CASH, the lane count, the
one-based IDs and the block hash. Zero storage words are omitted.

Use full BSC traces with storage and native balance changes. `LaneAdded`
identifies new assets. Their config writes provide the IDs. Removal clears
the config, retires the component with zero balances and disables quoting.
A later registration gets a new ID. The map publishes the final state for
each changed component at the last relevant transaction in each block.
Oracle updates affect both halves of a pair. Global settings, CASH ledgers
and router membership affect every lane.

ERC-20 balances follow standard Transfer events, including direct donations.
Each newly registered ERC-20 gets one end-of-block balanceOf read in a batch.
That seed includes that block's transfers. Native balances follow absolute
balance changes. Rebasing and tokens that change balances without Transfer
events require a different balance source.

For TVL, each component reports its BASE balance and
`floor(Core CASH balance × principalTargetBps / 1_000_000)`.
At the seed each target is 300,000. The three components attribute 900 USDT
in total, leaving the 100 USDT CASH target unassigned. The strict test
lens reads these targets from Core. Simulation always uses the **full**
`cash_balance`, then accounts for LP liabilities, escrow and fees.

## Simulation and execution

Register `LunarBaseV2State` on a BSC stream with
`exchange::<LunarBaseV2State>("lunarbase_v2", filter, None)`.
The simulator uses [lunarbase-v2-math](https://crates.io/crates/lunarbase-v2-math)
0.1.0. Apply the execution block number and Unix timestamp using
`ProtocolSim::apply_block`, including on blocks with no relevant events.
Expiry is inclusive, specific to the selected half of the oracle pair,
and age 255 always expires. The spot estimate probes a small executable
amount. Trade limits compare the actual rounded output in raw token units.
The gas estimate covers one router hop on the funded BSC fork.

The Tycho router delegates to the executor. Core sees router
`0xee7ece626064bda1c6afdb8a281afe44eabd3242` as `msg.sender`.
The adapter reads global router membership and the output asset's markup,
share, accumulated fees and carried remainder separately. It assumes a
non-blacklisted `tx.origin`. If the origin may be blacklisted, preflight
the final route with the real caller and gas settings. A router change
requires a fresh bootstrap and manifest. The initial router has no partner
assets and the effective multiplier is one.

**Shared liquidity.** Separate Tycho components share one CASH inventory.
A standalone `get_amount_out` advances only its own cloned state. For routes
using more than one lane, call `first.shared_core(&[&second])` on states
from the same block and apply each fill sequentially with
`LBCore::swap_exact_in`. Revalidate the final transaction before sending.
Solvers that cannot propagate shared state should restrict a plan to one
V2 lane per Core. Encode BASE-to-BASE as two explicit CASH hops.

**Upgrade boundary.** The event ABI, ERC-7201 offsets, packing and oracle
decoder follow Core v5. A Core upgrade event disables quoting pending a
layout, facet and math review and a fresh snapshot. A configured MEV tax,
Pancake guard or Moolah guard also disables affected routes. Global and
lane pauses both prevent execution even if a view returns a quote.

## Checks and activation

From the repository root run the following checks.

```sh
cargo test --locked -p tycho-simulation --lib lunarbase
RPC_URL="$ETH_ARCHIVE_URL" cargo test --locked -p protocol-testing
cd protocols/substreams
cargo test --locked -p bsc-lunarbase-v2
cargo build --locked --release --target wasm32-unknown-unknown -p bsc-lunarbase-v2
substreams pack bsc-lunarbase-v2/bsc-lunarbase-v2.yaml
```

The simulation fixtures include a funded partner fork at 139489029 and
the projected indexer output for a local BSC fork at 139502385. The latter
was funded with BASE inventory and had both pauses cleared, curves set,
and quotes refreshed locally. All six expected amounts came from direct
Core calls with the Tycho router as caller. The strict historical replay
checks the paused bootstrap and the balance lens separately.

To activate, publish the package and configure a BSC extractor for
`map_protocol_changes`, system `lunarbase_v2`, type `lunarbase_v2_pool`.
Deploy and register the BSC executor with Tycho, add its production
address to the executor registry, and confirm the intended router fee
policy with LunarBase. Test the live caller, funding, pause flags and
fresh oracle updates before enabling solver traffic. The test executor
address is only for local simulation.
