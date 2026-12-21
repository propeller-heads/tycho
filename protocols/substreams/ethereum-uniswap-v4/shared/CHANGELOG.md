# Changelog

## v0.6.0

- `map_events` takes the `PoolManager` address as its parameter and decodes only logs that
  contract emitted. A `PoolId` hashes the `PoolKey` and not the contract, so a log from any other
  emitter (a `PoolManager` fork, or a contract emitting the event signature) carrying an indexed
  pool's id changed that pool's tick liquidity, active liquidity, price, tick, fee and balances.

## v0.5.2

- Remove redundant references in format arguments to retain compatibility with current Clippy.
