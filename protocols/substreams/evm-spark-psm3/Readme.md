# evm-spark-psm3

Indexes Spark's PSM3 as protocol system `spark_psm3`. PSM3 (`sparkdotfi/spark-psm@6a5a579`,
`src/PSM3.sol`) is a feeless, fixed-rate swap venue between USDC, USDS and sUSDS that holds its own
inventory. The deployed code matches that source outside immutables. USDC and USDS trade 1:1 after
decimal rescaling. The PSM prices legs with sUSDS through its rate provider, an SSRAuthOracle
(`sparkdotfi/xchain-ssr-oracle@dc9fc30`, `src/SSRAuthOracle.sol` and `src/SSROracleBase.sol`). The
oracle extrapolates `chi` from `(ssr, chi, rho)` to the block timestamp. The PSM has no pause, fee
or upgrade path.

| Manifest | Chain | Integration test |
|---|---|---|
| `base-spark-psm3.yaml` | Base | — |
| `arbitrum-spark-psm3.yaml` | Arbitrum | — |
| `test-base-spark-psm3.yaml` | Base, test-only (see Anchors) | `integration_test_base_spark_psm3.tycho.yaml` |
| `test-arbitrum-spark-psm3.yaml` | Arbitrum, test-only | `integration_test_arbitrum_spark_psm3.tycho.yaml` |

Each manifest's params hold its PSM, oracle and token addresses, its anchor and its seeds. The
test runner reaches the package through the clone names `base-spark-psm3` and
`arbitrum-spark-psm3`, so their chain prefixes select the chain.

## Component

Each manifest creates one component from its params, with no factory:

- The id is the PSM's lowercase address.
- The tokens are `[USDC, USDS, sUSDS]`, in that order. Tycho stores the order
  (`crates/tycho-storage/migrations/2026-02-18_pc_token_ordering`), so a simulation may read the
  tokens by position.
- The implementation type is `Custom` and the financial type `Swap`.

The PSM is not a proxy. Its tokens and rate provider are immutables.

State attributes:

- `ssr` (ray per second), `chi` (ray) and `rho` (seconds) hold the oracle's `SUSDSData`, as
  minimal big-endian unsigned integers. The oracle emits the whole struct in every
  `SetSUSDSData((uint96,uint120,uint40))`, and the package updates all three attributes from
  each event.
- The oracle's `setSUSDSData` is the only writer of the struct. It accepts an unchanged `rho`
  (`require(nextData.rho >= previousData.rho)`), and the package emits such a re-set like any
  other update.
- The oracle's deployer revoked its own `DEFAULT_ADMIN_ROLE` at deployment (`RoleRevoked` at Base
  block 20237206 and Arbitrum block 302345226). So the `DATA_PROVIDER_ROLE` holder cannot change.
- `pocket` (20-byte address) holds the PSM's `pocket()`, the holder of its USDC
  (`_getAssetCustodian`). `PocketSet` updates it, and `setPocket` is its only writer after the
  constructor.
- `usdc_pocket_allowance` (minimal big-endian unsigned integer) holds USDC
  `allowance(pocket, PSM)` while the pocket is not the PSM, and zero while it is. While the
  pocket is not the PSM, the PSM pays USDC with `transferFrom(pocket)`, so the smaller of the
  pocket's USDC balance and this allowance bounds USDC payouts. While the pocket is the PSM, it
  pays its own USDC with `transfer`, and the attribute is zero and means nothing.
- The package derives the allowance from logs, except in the anchor block and in a block with a
  `PocketSet`:
  - In those blocks it reads the allowance of the pocket after the block, once, by eth_call (see
    Balances). The read includes the block's allowance logs, so the package ignores them. A
    pocket that is the PSM gives zero without a read. Both production anchors have the PSM as
    pocket, so they make no read.
  - In any other block while the pocket is not the PSM, a USDC `Approval(pocket, PSM, value)`
    sets the allowance to `value`. Each PSM log that spends the allowance subtracts the amount
    spent, in log order.
  - The PSM logs each of its USDC `transferFrom`s from the pocket just after making it. A `Swap`
    to USDC spends `amountOut`, and a `Withdraw` of USDC spends `assetsWithdrawn`: these are the
    payouts (`_pushAsset`). A `Swap` from USDC whose `sender` is the pocket spends `amountIn`, and
    a `Deposit` of USDC whose `user` is the pocket spends `assetsDeposited`: there the pocket pays
    itself (`_pullAsset`).
  - In any other block while the pocket is the PSM, the allowance stays zero.
- Those logs cover every writer of `allowed[pocket][PSM]` in USDC's implementation, FiatTokenV2_2
  (`version()` "2"; Base `0x2ce6311ddae708829bc0784c967b7d77d19fd779`, Arbitrum
  `0x86e721b43d4ecfa71119dd38c0f938a75fdb57b3`, both at the integration's fork blocks):
  - `_approve` logs `Approval` with the new value. `approve`, `increaseAllowance`,
    `decreaseAllowance` and both `permit`s reach it.
  - `transferFrom` subtracts the amount, with no special case for the maximum and no `Approval`.
    Only the PSM spends this allowance.
  - The PSM's `transferFrom`s from the pocket are the four above, and `setPocket`'s move of the
    old pocket's USDC, which falls in a `PocketSet` block.
  - `transferFrom` never spends more than the allowance. So a negative allowance means a missed
    write, and `map_protocol_changes` fails on it.
- The allowance shares `store_component_balances` with the balances, under the key
  `<component id>:<hex of "usdc_pocket_allowance">`. The attribute name stands in for a token
  address in the maps' `BalanceDelta.token`; at 21 bytes it matches no 20-byte token. Both maps
  write it, in ordinal order as for the balances: `map_absolute_balances` sets it (reads and
  `Approval`s), and `map_balance_deltas` subtracts the spends.
- `map_protocol_changes` emits the attribute in every transaction of the anchor block or of a
  `PocketSet` block that holds the read, changed or not, so a moved pocket always comes with its
  allowance. The anchor block's value is the created component's too. In any other block, it
  emits the attribute in each transaction where the value changes.
- USDC is a `FiatTokenProxy`, so its admin can swap the implementation. The writer list holds for
  FiatTokenV2_2 only: after an upgrade, re-check it against the new implementation before
  trusting the attribute. The package does not watch the implementation slot.

## Balances

All three balances are payable inventory, since the PSM keeps no internal accounting. The PSM
holds USDS and sUSDS, and its pocket holds USDC (`_getAssetCustodian`). The package follows
ERC-20 `Transfer` logs of the three tokens into and out of those holders, so donations count. A
self-transfer nets to zero. None of the three tokens rebases.

All three tokens are upgradeable proxies, so this model holds for their current implementations
only. USDC is a `FiatTokenProxy` (see Component). USDS and sUSDS are UUPS ERC-1967 proxies whose
`_authorizeUpgrade` is `auth`: Base USDS `0x820c…21dc` and sUSDS `0x5875…467a` (implementations
`0x191c…ad5e` and `0x982f…dec8`), Arbitrum USDS `0x6491…876b` and sUSDS `0xddb4…7610`
(implementations `0x8479…bec3` and `0x5aee…28e7`), all checked at Base block 73384093 and Arbitrum
block 535399413. Their implementations move balances only with a `Transfer` log; after an upgrade,
re-check that before trusting the balances.

While the pocket is not the PSM, the PSM pays USDC with `transferFrom(pocket)`, so it can pay out
at most the smaller of the pocket's USDC balance and `usdc_pocket_allowance`. The USDC component
balance is then that minimum: `map_protocol_changes` emits it in each transaction that changes
either value. While the pocket is the PSM, the USDC balance is the PSM's own.

`setPocket` moves the old pocket's whole USDC balance to the new pocket, which may already hold
USDC. So in a block with a `PocketSet`, the package skips USDC transfers and sets the USDC balance
to the new pocket's post-block `balanceOf`, read by eth_call. No `PocketSet` was emitted on
either chain up to Base block 73384132 and Arbitrum block 535399447.

The package makes eth_calls in two kinds of block only, and they need eth_call support on the
chain's Substreams endpoint:

- a block with a `PocketSet`: this `balanceOf`, and the new pocket's allowance when it is not the
  PSM;
- the anchor block: the allowance, when the pocket is not the PSM.

The balance store is a `set_sum` store: the seeds and the `PocketSet` read set a balance, and
transfers add to it. The store holds the pocket's full USDC balance; only the emitted balance is
bounded by the allowance.

## Anchors

The anchor is the transaction that creates the component, given by the params `creation_block`
and `creation_tx`. Each manifest's `initialBlock` is its anchor block. The seeds in the params
(`pocket`, `ssr`, `chi`, `rho`, `usdc_balance`, `usds_balance`, `susds_balance`) are the state
just before the anchor transaction. The package applies every tracked event from the anchor
transaction on. This is exact when no tracked event precedes the anchor transaction in its
block: a transfer touching the PSM or pocket, an oracle log or a PSM log.

- The production manifests anchor at the PSM's deployment transaction. Before it, the PSM holds
  no tokens and is its own pocket.
- A range test sets every module's `initialBlock` to its start block. The test manifests
  therefore anchor at a transaction in their test range's first block, with the state of the
  block before as seeds.

A request that starts later than `initialBlock` works, since Substreams builds the stores from
`initialBlock`. When `initialBlock` itself is past the anchor block, `store_pocket` never sees the
anchor, and the modules that read it fail.

## Module graph

The file prefix is the module's depth in the graph.

- `1_map_protocol_components`: the component, in the anchor transaction.
- `1_store_pocket`: the pocket per component id, set at the anchor and by each `PocketSet`.
- `2_map_absolute_balances`: the seeds, the new pocket's USDC at the block's last `PocketSet`,
  and the allowance's absolute values (the reads and the pocket's `Approval`s).
- `2_map_balance_deltas`: transfer deltas at the PSM (USDS, sUSDS) and the pocket (USDC), and the
  PSM's spends of the allowance.
- `3_store_component_balances`: applies the absolute values and deltas in ordinal order.
- `4_map_protocol_changes`: the component and its attributes, the oracle and pocket updates, the
  allowance, and the absolute balances per transaction. It reads `store_component_balances` both
  as deltas and by value, and `store_pocket`, for the USDC balance while the pocket is not the
  PSM.

`build.rs` generates `src/abi/` from `abi/` when a file is missing.

## Release

The directory name names no chain, so `release.sh` cannot infer a manifest from it. Release each
chain with its manifest name as `config_file`: `base-spark-psm3` and `arbitrum-spark-psm3`. Never
release the `test-*` manifests.

## Known limitations

- While the pocket is not the PSM, the USDC component balance is min(pocket balance, allowance),
  not the pocket's `balanceOf`. The integration tests' balance check reads `balanceOf(PSM)`, so it
  holds only while the pocket is the PSM, as it is at both test ranges.
- The package does not index USDC's own controls. A USDC blacklisting of the PSM or pocket, or a
  USDC-wide pause (`whenNotPaused` on `transfer` and `transferFrom`), halts every USDC leg.
