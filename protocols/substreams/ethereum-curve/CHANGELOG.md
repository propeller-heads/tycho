# Changelog

## v0.6.0

- Add the required `dci_enabled` protocol param. When it is false, `map_components` drops every
  pool whose simulation needs a contract only Dynamic Contract Indexing tracks: pools with
  `rebase_tokens`, metapools, `set_oracle` pools, StableSwap-NG pools with an oracle, rebasing or
  ERC4626 coin, and pools holding rUSDY or stETH. Ethereum and Unichain set it to true, so their
  output does not change.
- Add the `tricrypto_no_native_eth_implementation_ids` protocol param: Tricrypto factory
  implementations whose pools have no native-ETH `exchange` overload. Their pools keep WETH as a
  token instead of listing it as ETH, so a swap no longer routes them through the native-ETH call
  they lack. Base lists implementation 1 and Unichain implementation 0; Ethereum's output does not
  change. This changes the Unichain output for Tricrypto pools holding WETH.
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
