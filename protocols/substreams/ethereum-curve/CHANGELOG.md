# Changelog

## v0.7.0

- Trace `balanceOf(pool)` for every coin of a StableSwap-NG pool with a rebasing coin (asset type
  2). Such a pool reads the balance of all its coins this way, but the package traced only the
  rebasing ones. The indexed storage had no balance for the others, so the pool failed to decode in
  a simulation. On Ethereum this affects, for example, LINK/stLINK
  (`0x7e13876b92f1a62c599c231f783f682e96b91761`).
  - Entrypoints are emitted in the pool's creation transaction, so existing pools need a full
    resync. Static attributes do not change.
  - The Unichain core StableSwap factory follows the same rule now. It sets `rebase_tokens` from the
    implementation index, so a rebasing coin could have no balance traced. None of its 30 pools has
    a rebasing coin on 2026-12-26, so the Unichain output does not change for them.
  - Base emits no entrypoints, so its output does not change.

## v0.6.1

- Update `tycho-substreams` to `0.8.3`, which emits no balance delta for a token transfer from a
  pool to itself. `store_balances` used to panic on the repeated ordinal of such a transfer. A
  pool receiving its own swap output (`exchange_received` with the pool as receiver) halted the
  Base package at block 60070463.

## v0.6.0

- Add the required `dci_enabled` protocol param. When it is false, `map_components` drops every
  pool whose simulation needs a contract only Dynamic Contract Indexing tracks: pools with
  `rebase_tokens`, metapools, `set_oracle` pools, StableSwap-NG pools with an oracle, rebasing or
  ERC4626 coin, and pools holding rUSDY or stETH. It also leaves the block's `storage_changes`
  empty, since only DCI reads them. Ethereum and Unichain set it to true, so their output does not
  change.
- Add the `tricrypto_native_eth_blueprints` protocol param: the Tricrypto blueprints whose pools
  have the native-ETH `exchange(..., use_eth)` overload. At creation the package reads the
  blueprint behind the deploy call's implementation id with one `pool_implementations` eth_call.
  Pools from a listed blueprint list WETH as ETH; every other pool keeps WETH, which all Tricrypto
  pools trade through their four-argument `exchange`, so an unlisted or newly deployed blueprint
  costs the native-ETH route but never makes a swap revert. The list is per blueprint, not per
  implementation id, because the factory can re-point an id (Base re-pointed id 0 at block
  3236921). Ethereum lists `0x66442B0C5260B92cAa9c234ECf2408CBf6b19a6f`, Base
  `0x27c9fea200ba19fd75dd6c5714aa280f9d8089c2` and `0xa274c88e09fDF1798a7517096557e6c1bEa1f65A`,
  and Unichain none. Ethereum's output does not change. This changes the Unichain output for
  Tricrypto pools holding WETH, whose only blueprint
  (`0x635742dCC8313DCf8c904206037d962c042EAfBd`) lacks the overload.
- Index the Twocrypto factory's storage. `contracts_to_index` listed the Tricrypto factory twice
  and the Twocrypto factory not at all, yet Twocrypto pools resolve their views contract with
  `call:<twocrypto factory>:views_implementation()`, so the factory account never reached the
  indexer and never updated. This changes the output on every chain: the factory's storage writes
  are now emitted.
  - **Check before releasing this version for Ethereum or Unichain.** An existing database must
    already hold the factory account (Ethereum `0x98EE851a00abeE0d95D08cF4CA2BdCE32aeaAF7F`,
    Unichain `0xc9Fe0C63Af9A39402e8a5514f9c43Af0322b665F`). Otherwise the indexer stops with
    `Could not find Account` at the factory's next storage write, unless the extractor initializes
    the account first.
- Add the `base-curve.yaml` manifest for Base, with `dci_enabled=false`.

## v0.5.0

- Add the `policy` state attribute to Twocrypto pools: the pool's policy contract, or the zero
  address if it has none. This changes the output.
- Add the `policy_version`, `policy_controller`, `policy_router`, `policy_killed` and
  `policy_min_fee` state attributes to Twocrypto pools: the grant terms of a policy that emits
  `FyndPolicyCreated`, or zero values. This changes the output.

## v0.4.0

- Report a negative balance tally as zero. The tally sums `Transfer` deltas, so it goes negative
  when a pool's rebasing-token balance grew without a `Transfer` and the pool is then drained; the
  two's-complement bytes were read back by Tycho as a huge balance (a drained STRCx/USDC pool
  showed 18.4 STRCx instead of 0). This changes the output for those balances.

## v0.3.10

- Update `tycho-substreams` from `0.8.1` to `0.8.2`. Native balance changes recorded on the
  callee's call frame are now emitted, so the ETH a pool pays out of a swap no longer leaves its
  VM balance stale (#1544).

## v0.3.9

- Update `tycho-substreams` from `0.8.0` to `0.8.1`. Contract changes carrying only
  token balance updates are no longer dropped by `TransactionChangesBuilder` (#1056).
- Remove the dead `SerializableVecBigInt` trait. Its `as_chunks` call required
  Rust 1.88+, breaking builds with the package's pinned 1.83.0 toolchain.

## v0.3.8

- Update `tycho-substreams` from git rev `655fae7` (2025-09-05, pre-0.6.0) to `0.8.0`.
  `get_block_storage_changes` now emits native balance changes in the block storage
  output consumed by the DCI. Earlier builds never emitted them, so native balances
  of DCI-tracked contracts stayed frozen at their initial snapshot.
- Picks up the `previous_value` fix for storage slots written multiple times in one
  transaction, and drops intra-transaction no-op slot changes (tycho-substreams 0.5.1).
