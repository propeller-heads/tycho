# LunarBase Substreams

Indexes LunarBase Prop AMM state on Base and BNB Smart Chain into Tycho-compatible
`BlockChanges`. Both manifests use `base_lunarbase.wasm`. Changes carry absolute
values at transaction level, so consumers can apply partial-block updates and
Substreams rollback messages consistently.

## Configured pools

These addresses match `LunarBaseIntegrations/mainnet/addresses.json` version 0.4.1.
Implementation addresses are upgradeable and must be verified at the validation block.

| Setting | Base | BNB Smart Chain |
|---|---|---|
| Manifest | `base-lunarbase.yaml` | `bsc-lunarbase.yaml` |
| Network / chain ID | `base` / 8453 | `bsc` / 56 |
| Pair | Native ETH / USDC | Native BNB / USDT |
| Pool proxy | `0x0000eFC4ec03a7c47D3a38A9Be7Ff1d52dD01b99` | `0x00007904d186680C709519e71f4Dc3e2DF8f1b99` |
| `token_x` | `0x0000000000000000000000000000000000000000` | `0x0000000000000000000000000000000000000000` |
| `token_y` | `0x833589fCD6eDb6E08f4c7C32D4f71b54bdA02913` | `0x55d398326f99059fF775485246999027B3197955` |
| Token decimals X / Y | 18 / 6 | 18 / 18 |
| Configured start / bootstrap block | 51297755 | 121835899 |

Singleton parameters have this form:

```text
pool=0x...&token_x=0x...&token_y=0x...&bootstrap_block=51297755
```

For multiple known pools, use:

```text
pools=0xpool:0xtokenX:0xtokenY:bootstrapBlock,0xpool2:0xtokenX2:0xtokenY2:bootstrapBlock2
```

Both `map_protocol_components` and `map_protocol_changes` must receive the same
parameters. Each pool becomes a component keyed by its proxy address.

Tycho partner quotes always use fee multiplier one; directional fees and immediate
punishment still apply. This is a fixed integration rule, with no caller-policy
setting or alternative quote mode. The feed contains no router address or caller
fee policy, so changing the Tycho router does not require reindexing. On-chain
partner execution assumes that the Pool has whitelisted the Tycho router.

## State schema and quote compatibility

Package 0.2.0 and later require the corresponding Tycho simulator using
`lunarbase-pmm-math` 0.4.1. The Pool's v0.4 punishment affects the current trade;
successful swaps also change stored directional fees for subsequent quotes.

- `anchor_price_x96` now contains the complete uint160 anchor as 20 big-endian bytes.
- `max_punishment_x24` replaces `concentration_k` and uses four big-endian bytes.
  `MaxPunishmentX24Set` updates it; its deployment default is zero.
- `PunishmentApplied` sets absolute directional fees without changing
  `latest_update_block`. Only `StateUpdated` refreshes the operator update block.
- `Sync` supplies active reserves. These differ from raw contract balances, which
  can include pending deposits and fee buckets.

Historical quotes from implementations before v0.4 are unsupported by the new
simulator. Replaying their events to reconstruct later state does not make those
earlier quotes compatible. This package does not identify the v0.4 activation block
or automatically gate historical quote requests by implementation version.

The current deployed Pool implementations also check `blacklist[tx.origin]`.
Partner routing does not bypass that check: a blacklisted origin can receive less
than the simulator quotes. Tycho's simulator has no transaction-origin input; this
integration does not index the origin blacklist or model its fees. Partner quotes
assume a non-blacklisted origin.

Package 0.3.0 adds `twap_guard_enabled` (one byte) and `twap_threshold_ppm` (four
big-endian bytes). With the guard enabled, the Pool prices any input above a threshold
with a helper that reads a Uniswap V3 TWAP and pool liquidity
([#2030](https://github.com/propeller-heads/tycho/issues/2030)). The helper is not
modelled, so the simulator refuses those inputs and caps `get_limits` there. An input
crosses the threshold when its value in `token_y` exceeds
`floor(wealth * twap_threshold_ppm / 1e6)`. `wealth` is `reserve_y` plus `reserve_x`
valued in `token_y` at the anchor with two Q96 floors.

Since implementation `0xeb6f8848…` at block 138750940, the BSC Pool also adds the value
already swapped in the same direction in the current block, kept in slot `…0303`, before
comparing with the threshold. The simulator counts the volume of its own simulated swaps
in the state returned by `get_amount_out`, and a new block resets it; it applies this on
both chains, which on Base can only refuse fills. Volume from other transactions earlier in
the same block is not indexed, so a quote can still exceed what the Pool pays there: in BSC
blocks 140641298–140651298, 2 of 845 swaps crossed the threshold only with such earlier
volume. The same holds for swaps already in a partial block; BSC streams have no partial
blocks, and Base keeps no total.

The Pool emits an event with the unpublished topic `0x2ff7b839…966d` when it writes
the guard configuration. Its data words are the Uniswap pool, the helper, the reference
token, the window, a tolerance and the threshold. The slot packs the reference token (bits
0–159), the window (uint32, bits 160–191), the tolerance (uint32, bits 192–223) and the
threshold (bits 224–255). The tolerance only changes the helper's output, which the
simulator never uses, so it is not indexed; it is zero on both chains. Every observed write of the guard
slot `0x3bf4445d…0302` came with this event: Base 61189172 and 64132080, BSC 134946027
and 136557773. Read-only `eth_call` overrides at Base 63929152 show that quotes stay
native when the window or the reference token is zero, and that a zero threshold with both
set applies the helper's adjustment to every input. The package derives `twap_guard_enabled` from those two
fields. Before the guard upgrades (Base 61189172, BSC 134946027) the slot is zero, and both
chains' bootstrap snapshots predate them. After any upgrade, check the event topic and the
slot again.

The threshold formula matches historical quote boundaries on Base at 63929152
(both directions) and 64500032. Read-only traces at Base 73316800 and BSC 140636133
show the helper first runs one unit above the formula's cap, in both directions. The cap
is conservative and gives up sizes the helper would still price natively. At Base 64132080
it stops USDC inputs at 1,498.672771 USDC, while read-only quotes continue without a break
to 15,235.294227 USDC and return zero above. BSC's threshold at block 140633401 is 1.8693%.

Fee-accounting buckets remain unindexed. Reserve transitions assume standard
tokens and sufficient capacity for all fees to be credited to their buckets.

`get_limits` derives its upper bound from output liquidity using the exact nested
quote floors and caps it by remaining uint112 input-reserve capacity. It checks
the minimum positive-output input and bisects if punishment saturates before the
upper bound, returning the last executable input rather than a reserve-in heuristic.

Price-constrained queries first quote the full liquidity/amount-capped input.
`TradeLimitPrice` checks the actual rounded output/input ratio; `PoolTargetPrice`
checks the post-swap directional price including punishment. If this full fill
stays above the requested price, it is returned even when limited liquidity
prevents reaching that price. Interior crossings retain Tycho's numerical search;
returned fills must respect the caller's amount bounds and exact trade limit price.
If floating-point search returns a fill below that limit, the query rejects it.

The simulator uses a **100,000 gas** pool-call estimate for routing. This follows
the [PR review measurements](https://github.com/propeller-heads/tycho/pull/1445#discussion_r4280512284),
which report approximately 65,000–102,000 gas on Base/BSC including the pool's
token transfer. It is an estimate, not a transaction gas limit or an upper bound.
These trace measurements were supplied by the reviewer; local public RPCs did
not expose the tracing methods needed to reproduce them.

## Bootstrap and historical replay

The component is created only on its exact `bootstrap_block`, which must contain
a successful transaction with a log from that pool. Every map/store must start no
later than that block. Choosing a later start also requires updating the bootstrap
parameter; changing only `initialBlock` loses component discovery.

For an existing pool, `bootstrap_states` supplies the complete state at the end of
the parent block. Its value is a JSON object keyed by lowercase pool address; each
entry contains `block_number`, `block_hash` and all eleven fixed-width
`attributes`. The exact JSON is embedded in both module parameter strings. The WASM
does not read a fixture file or make a runtime snapshot request.

The fixtures below retain the snapshot object plus its capture evidence. To derive
the parameter value from a fixture before packing, use
`json.dumps({capture["pool"]: capture["snapshot"]}, separators=(",", ":"))` and append
it as `&bootstrap_states=<JSON>` to both module parameter strings. Passing a file
path as `bootstrap_states` is unsupported.

The parser requires `block_number == bootstrap_block - 1`, all attributes and their
expected byte widths. At bootstrap it verifies the actual parent block hash once
when consuming each pool's snapshot, seeds the complete
attributes and active reserve balances, then applies the bootstrap block's events.
A mismatched parent hash stops indexing.

Since the guard upgrades, a snapshot must take both guard attributes from slot
`0x3bf4445d…0302` at the parent block. Set `twap_guard_enabled` to `0x01` when the window
and the reference token are both non-zero, and `twap_threshold_ppm` to bits 224–255. A
snapshot that leaves the guard off for a guarded pool over-quotes large inputs.

Without `bootstrap_states`, initialization starts paused with zero price, reserves,
fees and maximum punishment, and block delay two. These defaults are appropriate
for a replay from verified deployment, not for an already operating pool after an upgrade.

The Base manifest starts at **51297755** with a complete snapshot from parent block
**51297754**, hash
`0x206fa0a273e401dd2eea44d9a2fae97bb3aeff4e15e3a9a6e85d5fae96810a27`.
[The Base capture fixture](bootstrap/base.json) records the first pool-log transaction
`0x89f3ab2178d63f32a9b15caf7c53225f1dca3bef15e147a2f393487712fff7e6`
at the replay start.

The BSC manifest starts at **121835899** with a complete snapshot from parent block
**121835898**, hash
`0x723d5311d9e312cf0040da3dca6b056a80814889cc6abc23b3c27f68b734d461`.
[The BSC capture fixture](bootstrap/bsc.json) records the first pool-log transaction
`0x8cc377be7958278c637c45419c2754c5ed953914cb375294bb9fa4fbcdefcc97`
at the replay start. These transactions identify component discovery during replay,
not the original pool deployments or the v0.4 upgrade transactions.

Both fixtures record the RPC source, checked block hashes, implementation, caller
policy and six observed quote results in both directions. Snapshot bytes encode
block-pinned getter results; quotes are observed `eth_call` responses, not generated
expectations from the Rust simulator. Each parent hash was checked again after
capture. The captured Base caller has multiplier 100, while the BSC caller has
multiplier one; neither caller was whitelisted at its snapshot block. These historical
observations are retained in `observed_caller_policy`, outside the indexed snapshot.
The Base observations are not expected partner quote outputs. The native math
regression derives partner fees from a separate Base capture by dividing its
observed fee by 100; this is not a new on-chain parity check.

## Validation and release

The Base execution fixture uses `test-base-lunarbase.yaml`, a test-only
manifest with a complete parent snapshot for blocks **59015523–59015569**, read
from the Pool's getters at block 59015522. The Pool whitelisted the router in
`router_addresses.json` at block 59015475; a range before that executes at the
non-partner fee, so a redeployed router needs a new range and snapshot.

`bootstrap/base-execution.json` is a separate capture for the native regressions,
of blocks **52636221–52636230**. It records the parent/stop getters, range logs and
six observed quotes for the router of that time in both directions, without state
overrides. That router's
partner activation transaction is `0xb9cc388195cedcf714d5d308a826f1031144b75bc34e6cafdfda9caf2f1dd04c`
at Base block **52636217**. Native regressions replay the captured events to the
stop-state getters and compare simulator outputs/fees with the six RPC quotes.
These checks do not establish a full Substreams/indexer/router execution pass.

The production manifest and `bootstrap/base.json` keep their original snapshot block;
package 0.3.0 only adds the two guard attributes, which were off at every snapshot.
The separate manifest is needed because bootstrap parameters belong to the
manifest, while the shared harness only configures the replay range.

The BSC range remains **121835899–121835909**. Both fixtures keep component checks,
snapshot decoding, simulation and execution enabled, with the existing **0.5%**
execution tolerance. No caller-policy option or pool storage override is added
to the shared harness. The test-only manifest must not be published as a feed.

For the complete range tests, from `protocols/testing`, run:

```bash
cargo run -- range --package base-lunarbase --chain base
cargo run -- range --package bsc-lunarbase --chain bsc
```

The BSC harness uses `https://bnb.streamingfast.io:443`, listed in the
[official Substreams endpoints](https://docs.substreams.dev/reference-material/chain-support/chains-and-endpoints).
This authenticated Substreams endpoint is separate from the archive JSON-RPC URL
used to validate state and execute simulated swaps.

See [the test harness instructions](../../testing/README.md) for RPC, Substreams and
isolated database requirements; the harness resets its configured database.
The complete Substreams/RPC/database end-to-end range tests have not been run as
part of preparing these captures; the presence of their configurations does not
establish passing integration tests.

Before publishing or enabling either updated feed:

1. Verify the active implementation and compare all indexed quote inputs against
   block-pinned getters after the v0.4 upgrade.
2. Compare quotes and simulated swaps in both directions with on-chain execution,
   using the partner router. Include fee changes after a swap, punishment
   cap boundaries, reserve limits and the exact freshness boundary.
3. Publish the matching Substreams feed first, rebuilding snapshots by replay and
   using a complete verified parent snapshot when starting after deployment, then
   release the simulator. The previous simulator ignores the new attributes, but the
   new simulator rejects snapshots without them. Version 0.2 snapshots lack
   `twap_guard_enabled` and `twap_threshold_ppm`; version 0.1 snapshots also lack the
   punishment field and encode the anchor at the old width.
4. Release each manifest separately using package `base-lunarbase` and config file
   `base-lunarbase` or `bsc-lunarbase`, following the package release instructions.

For the release workflow, select the `base-lunarbase-0.3.0` tag and dispatch
the `Release Substreams` workflow once with `package=base-lunarbase,
config_file=base-lunarbase`, and once with `package=base-lunarbase,
config_file=bsc-lunarbase`. The release script's default manifest search uses the
package's `base` prefix, so BSC requires the explicit second argument. The equivalent
script commands, run from `protocols/substreams` at that tag, are:

```bash
./release.sh base-lunarbase base-lunarbase
./release.sh base-lunarbase bsc-lunarbase
```

These release commands upload to the configured S3 repository. For a local
validation without publishing, build with the committed lockfile and pack each
manifest to a local file:

```bash
cargo build --locked --package base-lunarbase --target wasm32-unknown-unknown --release
substreams pack base-lunarbase/base-lunarbase.yaml -o /tmp/base-lunarbase-v0.3.0.spkg
substreams pack base-lunarbase/bsc-lunarbase.yaml -o /tmp/bsc-lunarbase-v0.3.0.spkg
```

The BSC manifest enables indexing configuration only. The repository has no
registered BSC LunarBase executor address or default live LunarBase subscription.
Verify the deployed executor, router registration and partner fee policy before
adding those production registrations. The generic execution test harness uses
the existing LunarBase runtime fixture through a local bytecode override.
