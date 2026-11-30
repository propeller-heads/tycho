# Changelog

## v0.1.0

- Index Spark's PSM3 (USDC/USDS/sUSDS) on Base and Arbitrum as protocol system `spark_psm3`.
  Each chain has one component, created from params with seeded state.
- Emit the oracle's `ssr`, `chi` and `rho` as attributes, updated from `SetSUSDSData`, the
  PSM's `pocket`, updated from `PocketSet`, and USDC `allowance(pocket, PSM)` as
  `usdc_pocket_allowance`, read by eth_call while the pocket is not the PSM.
- Track USDS and sUSDS at the PSM and USDC at the current pocket from ERC-20 transfers. On
  `PocketSet`, set the USDC balance to the new pocket's balance.
