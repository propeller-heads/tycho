# base-spark-psm3

Indexes Spark's PSM3 on Base and Arbitrum as protocol system `spark_psm3`: a feeless,
fixed-rate swap venue between USDC, USDS and sUSDS that holds its own inventory. USDC and USDS
trade 1:1 after decimal rescaling; legs with sUSDS are priced by the PSM's rate provider, an
SSRAuthOracle that extrapolates `chi` from `(ssr, chi, rho)` to the block timestamp.

| Manifest | Chain | PSM3 (component id) | Oracle | Anchor block |
|---|---|---|---|---|
| `base-spark-psm3.yaml` | Base | `0x1601843c5e9bc251a3272907010afa41fa18347e` | `0x65d946e533748a998b1f0e430803e39a6388f7a1` | 21452622 |
| `arbitrum-spark-psm3.yaml` | Arbitrum | `0x2b05f8e1cacc6974fd79a673a341fe1f58d27266` | `0xee2816c1e1eed14d444552654ed3027abc033a36` | 302358827 |

`test-base-spark-psm3.yaml` and `test-arbitrum-spark-psm3.yaml` are test-only manifests (see
Anchors); do not publish them.

## Component

One component per manifest, created from params (no factory): id the PSM's lowercase address,
tokens USDC, USDS and sUSDS, `ImplementationType::Custom`, `FinancialType::Psm`. The PSM is not a
proxy, and its tokens and rate provider are immutables.

- Static attribute `susds` (address): the token priced through the oracle rate. Tycho does not
  keep the order of a component's tokens, so the role is named.
- State attributes, integers as minimal big-endian unsigned bytes:
  - `ssr`, `chi` (ray) and `rho` (seconds): the oracle's `SUSDSData`. Every
    `SetSUSDSData((uint96,uint120,uint40))` event of the oracle carries the whole struct and
    updates all three; re-sets with an unchanged `rho` are emitted too. `setSUSDSData` is the
    only writer of the struct; its deployer revoked its own admin role at deployment (`RoleRevoked`
    at Base block 20237206 and Arbitrum block 302345226), so the data provider cannot change.
  - `pocket` (20-byte address): the holder of the PSM's USDC, from `PocketSet`. `setPocket` is
    its only writer after the constructor.

## Balances

All three balances are payable inventory (the PSM has no internal accounting): USDS and sUSDS
held by the PSM, USDC held by its pocket (`_getAssetCustodian`). They are tracked from ERC-20
`Transfer` logs of the three tokens into and out of those holders, so donations count; a
self-transfer nets to zero. None of the three tokens rebases.

When `PocketSet` fires, `setPocket` moves the old pocket's whole USDC to the new pocket, which may
already hold USDC. In that block the package does not track USDC transfers and instead sets the
USDC balance to the new pocket's post-block `balanceOf`, read with an eth_call. This is the only
RPC call the package makes, and `PocketSet` has never been emitted on either chain.

The balance store is a `set_sum` store: the seeds and that snapshot set the balance, transfers add
to it.

## Anchors

The component is created in an anchor transaction, and its params carry the state just before it
(the seeds: `ssr`, `chi`, `rho`, `pocket` and the three balances). The package follows every
event from the anchor transaction on. This is exact when no tracked event (a transfer touching the
PSM or pocket, an oracle or PSM log) precedes the anchor transaction in its block.

- Production manifests anchor at the PSM's deployment: Base tx
  `0x8c26f8f3e655ee78ed291b5ddccc5ec5e3634d98dded06c63a536042da319c3a` (index 87, the receipt's
  `contractAddress` is the PSM), Arbitrum tx
  `0xda081744e96d58dac502f64e214eb97750e67074fbc580f143b739db24efa1f1` (index 3). Checked with
  `cast` at the creation block and the one before:
  - `getSUSDSData()` on the oracle returns the seeded triple at both blocks, and the oracle emitted
    no log in the creation block. The PSM's constructor sets `pocket = address(this)`.
  - `balanceOf(psm)` is 0 for all three tokens at both blocks, and no transfer of the three
    tokens touched the PSM in the creation block.
- A range test starts indexing at its start block, so the test manifests anchor at the test
  ranges' start with the state of the block before (`cast call -b <start - 1>`):
  - Base block 28017700, anchor tx
    `0xb16335041c06ad59cb8a0a644c68c4ec10e680e5482d3085d68663319f814ced` (index 1); the block has
    no PSM log, oracle log or transfer touching the PSM.
  - Arbitrum block 525335273, anchor tx
    `0x8a2bbfb97b6242ca6455d78eb3d0d3ca56b5a90366864749630629282f4c560b` (index 1, a PSM swap);
    nothing tracked precedes it in the block.
  - Replaying the ranges' transfer logs onto these seeds gives `balanceOf` at the stop blocks
    exactly, for all three tokens on both chains.

## Module graph

1. `map_protocol_components`: the component, in its anchor transaction.
1. `store_pocket`: the pocket per component id, set at the anchor and by each `PocketSet`. A key's
   presence also marks that the component exists in the run.
2. `map_balance_deltas`: transfer deltas at the PSM (USDS, sUSDS) and the pocket (USDC).
2. `map_absolute_balances`: the seeds, and the new pocket's USDC on `PocketSet`.
3. `store_component_balances`: sets and adds them in ordinal order.
4. `map_protocol_changes`: the component and its attributes, oracle and pocket updates, and the
   absolute balances per transaction.

`src/abi/` is generated by `build.rs` from `abi/`; the topic comparison in the generated files is
patched from `.as_ref()` to `.as_slice()`, as in `ethereum-sky`, since `alloy-primitives` makes
the former ambiguous.

## Known limitations

- With a pocket other than the PSM, USDC payouts use `transferFrom(pocket)`, bounded by the
  pocket's allowance to the PSM, which is not indexed: the USDC balance can overstate what the
  PSM can pay out.
- The `PocketSet` snapshot needs eth_call support on the chain's Substreams endpoint.
- A USDC blacklisting of the PSM or pocket halts every USDC leg and is not indexed. The PSM has
  no pause, fee or upgrade path.
