# evm-spark-psm3

Indexes Spark's PSM3 as protocol system `spark_psm3`. PSM3 is a feeless, fixed-rate swap venue
between USDC, USDS and sUSDS that holds its own inventory. USDC and USDS trade 1:1 after decimal
rescaling. Legs with sUSDS are priced by the PSM's rate provider, an SSRAuthOracle. The oracle
extrapolates `chi` from `(ssr, chi, rho)` to the block timestamp.

| Manifest | Chain |
|---|---|
| `base-spark-psm3.yaml` | Base |
| `arbitrum-spark-psm3.yaml` | Arbitrum |
| `test-base-spark-psm3.yaml`, `test-arbitrum-spark-psm3.yaml` | test-only (see Anchors); not published |

Each manifest's params hold its PSM, oracle and token addresses, its anchor and its seeds.

## Component

Each manifest creates one component from its params, with no factory:

- The id is the PSM's lowercase address.
- The tokens are `[USDC, USDS, sUSDS]`, in that order. Tycho stores the order
  (`crates/tycho-storage/migrations/2026-02-18_pc_token_ordering`), and the simulation reads the
  tokens by position.
- The implementation type is `Custom` and the financial type `Swap`, the type the indexer
  registers for every protocol type of an extractor.

The PSM is not a proxy. Its tokens and rate provider are immutables.

State attributes:

- `ssr` (ray per second), `chi` (ray) and `rho` (seconds) hold the oracle's `SUSDSData`, as
  minimal big-endian unsigned integers. The oracle emits the whole struct in every
  `SetSUSDSData((uint96,uint120,uint40))`, and the package updates all three attributes from
  each event. The oracle's `setSUSDSData` is the only writer of the struct. It accepts an
  unchanged `rho`, and the package emits such a re-set like any other update. The oracle's
  deployer revoked its own `DEFAULT_ADMIN_ROLE` at deployment (`RoleRevoked` at Base block
  20237206 and Arbitrum block 302345226), so the `DATA_PROVIDER_ROLE` holder cannot change.
- `pocket` (20-byte address) holds the PSM's `pocket()`, the holder of its USDC. `PocketSet` updates
  it, and `setPocket` is its only writer after the constructor. The simulation reads it: while
  the pocket is not the PSM, USDC payouts use `transferFrom(pocket)`, bounded by an allowance the
  package does not index, so the simulation flags or refuses USDC-out directions.

## Balances

All three balances are payable inventory, since the PSM keeps no internal accounting. The PSM
holds USDS and sUSDS, and its pocket holds USDC (`_getAssetCustodian`). The package follows
ERC-20 `Transfer` logs of the three tokens into and out of those holders, so donations count. A
self-transfer nets to zero. None of the three tokens rebases.

`setPocket` moves the old pocket's whole USDC balance to the new pocket, which may already hold
USDC. So in a block with a `PocketSet`, the package skips USDC transfers and sets the USDC balance
to the new pocket's post-block `balanceOf`, read by eth_call. This is the package's only RPC
call. No `PocketSet` was emitted on either chain up to Base block 62724798 and Arbitrum block
527853203.

The balance store is a `set_sum` store: the seeds and the `PocketSet` read set a balance, and
transfers add to it.

## Anchors

The anchor is the transaction that creates the component, given by the params `creation_block`
and `creation_tx`. Each manifest's `initialBlock` is its anchor block. The seeds in the params
(`pocket`, `ssr`, `chi`, `rho`, `usdc_balance`, `usds_balance`, `susds_balance`) are the state
just before the anchor transaction. The package applies every tracked event from the anchor
transaction on. This is exact when no tracked event precedes the anchor transaction in its
block: a transfer touching the PSM or pocket, an oracle log or a PSM log.

- The production manifests anchor at the PSM's deployment transaction. Before it, the PSM holds
  no tokens and is its own pocket.
- A range test starts indexing at its start block. The test manifests therefore anchor at a
  transaction in their test range's first block, with the state of the block before as seeds.

A run that starts after its manifest's anchor block fails in `map_balance_deltas`.

## Module graph

The file prefix is the module's depth in the graph.

- `1_map_protocol_components`: the component, in the anchor transaction.
- `1_map_absolute_balances`: the seeds, and the new pocket's USDC at a `PocketSet`.
- `1_store_pocket`: the pocket per component id, set at the anchor and by each `PocketSet`.
- `2_map_balance_deltas`: transfer deltas at the PSM (USDS, sUSDS) and the pocket (USDC).
- `3_store_component_balances`: applies the absolute balances and deltas in ordinal order.
- `4_map_protocol_changes`: the component and its attributes, the oracle and pocket updates, and
  the absolute balances per transaction.

`build.rs` generates `src/abi/` from `abi/` when a file is missing. It replaces Abigen's
`.as_ref()` topic comparison with `.as_slice()`, because `alloy-primitives` makes `.as_ref()`
ambiguous.

## Known limitations

- While the pocket is not the PSM, the USDC balance can overstate what the PSM can pay out, since
  the pocket's allowance to the PSM is not indexed.
- The `PocketSet` read needs eth_call support on the chain's Substreams endpoint.
- A USDC blacklisting of the PSM or pocket halts every USDC leg and is not indexed. The PSM has no
  pause, fee or upgrade path.
