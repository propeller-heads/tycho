# Changelog

## v0.1.0

- Index Spark's PSM3 (USDC/USDS/sUSDS) on Base and Arbitrum as protocol system `spark_psm3`.
  Each chain has one component, created from params with seeded state.
- Emit the oracle's `ssr`, `chi` and `rho` as attributes, updated from `SetSUSDSData`, the
  PSM's `pocket`, updated from `PocketSet`, and USDC `allowance(pocket, PSM)` as
  `usdc_pocket_allowance`. The allowance is read by eth_call only in the anchor block and in a
  `PocketSet` block, and emitted in every such block, changed or not. Otherwise it follows the
  pocket's USDC `Approval`s to the PSM and the PSM's `Swap`, `Withdraw` and `Deposit` logs that
  spend it.
- Track USDS and sUSDS at the PSM and USDC at the current pocket from ERC-20 transfers. On
  `PocketSet`, set the USDC balance to the new pocket's balance. While the pocket is not the
  PSM, emit the USDC balance as min(pocket balance, allowance).
