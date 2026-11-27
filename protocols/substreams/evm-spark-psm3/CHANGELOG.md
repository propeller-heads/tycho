# Changelog

## v0.1.0

- Index Spark's PSM3 (USDC/USDS/sUSDS) on Base and Arbitrum as protocol system `spark_psm3`.
  Each chain has one component, created from params with seeded state.
- Emit the oracle's `ssr`, `chi` and `rho` as attributes, updated from `SetSUSDSData`, and the
  PSM's `pocket`, updated from `PocketSet`.
- Track USDS and sUSDS at the PSM and USDC at the current pocket from ERC-20 transfers. On
  `PocketSet`, set the USDC balance to the new pocket's balance.
