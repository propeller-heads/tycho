# Changelog

## v0.1.0

- Index PancakeSwap Infinity CL pools with the `DualYieldHook` (`0x8be8…2bac`) on BSC as protocol
  system `pancakeswap_infinity_cl_dual_yield`. Ticks, liquidity and balances come from each pool
  vault's bucket table; `paused` follows the pool's and the hook's inflow pause; `protocol_fees/*`
  follow `ProtocolFeeUpdated`.
