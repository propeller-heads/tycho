# Changelog

## v0.4.0

- Add `arbitrum-fluid.yaml` for the Arbitrum deployment, indexed without DCI (see README).
- `map_protocol_changes` takes an optional `resolver_calls` parameter. When set, it reads every
  pool with `eth_call` on blocks that change Liquidity or a pool, initialize a pool, or are a
  multiple of `resolver_calls[refresh_blocks]`, and emits `pool_reserves_adjusted`,
  `block_timestamp` and `liquidity_storage` instead of contract storage and entrypoints. It reads
  through the resolver current at the block. Only the Arbitrum manifest sets it.
- `map_dex_deployed` takes the same optional `resolver_calls` parameter. When set, components
  list no contracts, since the module emits no contract state for them.
- The module params refuse unknown fields, and `resolver_calls[refresh_blocks]` must be nonzero.
- Add the `store_pool_list` store, which lists the initialized pools for those reads.
- `map_initialized_components` takes the transaction that emits the pools created before the
  first resolver as the `deploy_tx` parameter. The mainnet manifest passes the transaction the
  module had built in, so its output is unchanged. The module fails on `deploy_block` when
  `deploy_tx` is not one of its successful transactions.

## v0.3.2

- Update `tycho-substreams` from `0.8.0` to `0.8.1`. Contract changes carrying only
  token balance updates are no longer dropped by `TransactionChangesBuilder` (#1056).

## v0.3.1

- Update `tycho-substreams` from `0.5.1` to `0.8.0`. `get_block_storage_changes` now
  emits native balance changes in the block storage output consumed by the DCI.
  Earlier builds never emitted them, so native balances of DCI-tracked contracts
  stayed frozen at their initial snapshot.
- Align `Cargo.toml` version (`0.2.0`) with the manifest version (`v0.3.0`); both are
  now `0.3.1`.
