# bsc-pancakeswap-infinity-cl-hooks

Substreams package for PancakeSwap Infinity concentrated-liquidity pools with one of two hooks:
`CLAlphaHook`, the hook Binance Alpha listings launch their pools with, and `DualYieldHook`, which
keeps a pool's liquidity in a vault that earns yield and adds it just in time for each swap. Emits
protocol system `pancakeswap_infinity_cl_hooks` with component type `pancakeswap_infinity_cl_pool`.
BSC only.

`../base-pancakeswap-infinity-cl` skips every pool with a swap hook. This package indexes these
ones with that package's modules and attribute schema. For `CLAlphaHook` pools it swaps pool
creation for its own and adds the hook's start time; for `DualYieldHook` pools it derives the
liquidity from the hook's vault (see below).

## What `CLAlphaHook` does

`CLAlphaHook` registers `beforeSwap` and no other swap callback. Its `_beforeSwap` reverts
`PoolNotStarted` unless `poolStartedTimestamp[id] > 0 && poolStartedTimestamp[id] <=
block.timestamp`, and otherwise returns a zero delta and no fee override on a static-fee pool. Once
a pool is open, a swap is exactly a hookless swap.

The owner sets the start time before the pool is initialized and can move it until the pool opens.
The first version (`0x9a9b…`, `0x72e0…`) lets the owner move it after launch too, which pauses the
pool; on BSC that has happened six times.

## What `DualYieldHook` does

Each pool has a `DualYieldPoolVault` (an EIP-1167 clone) that holds the LP funds, puts the idle
part in an ERC-4626 vault (Venus) and stores a table of up to 48 buckets
(`tickLower`, `tickUpper`, `L`). `beforeSwap` adds every bucket the swap's price path reaches at
its full `L`; `afterSwap` checks that the swap ended at
`sqrtPrice(lowest tickLower) <= price < sqrtPrice(highest tickUpper)` (else `PriceOutsideTable`),
removes the buckets and settles with the vault. Neither callback returns a delta or a fee
override, so a swap is the pool's own CL math over the bucket table. When the Infinity Vault cannot
cover a removal yet, positions stay in the pool until the next swap; the table already counts them.

So the pool manager's ticks and liquidity say nothing about the pool: between transactions they
are zero, or hold deferred positions. The package ignores them for these pools (they never enter
the CL package's `store_pools`) and publishes the bucket table instead:

- `store_dual_yield_pools` lists the pools from the hook's `PoolRegistered(poolId, poolVault)`;
- `store_dual_yield_state` follows each pool's price (`Initialize`, `Swap`), and from storage the
  vault's `inflowPaused` (slot 5, byte 0), bucket count (slot 9) and buckets
  (`keccak256(9) + i`), and the hook's `globalInflowPaused` (slot 3, byte 0). Every writer of
  these runs inside a call to the hook (the vault's setters are `onlyHook`), so only transactions
  that call the hook are read;
- `map_dual_yield_changes` compares each touched pool at the start and end of the transaction and
  emits the ticks (`L` added at each `tickLower`, removed at each `tickUpper`; a tick where
  buckets cancel out is left out, as the simulation drops it), the in-range `liquidity`, the price,
  the balances (what the buckets hold at the pool price, rounded down) and `paused` while either
  inflow pause is set.

Neither contract is upgradeable: the hook has no proxy, and the vault implementation is an
immutable of the hook. The storage slots above come from their verified sources.

Not modelled: a swap whose output the vault cannot pay from idle funds, a Venus redemption and
its margin reverts with `InsufficientMargin`, and a swap needs gas left above the vault's
`yieldMoveGas` (default 3,000,000) for each yield move or it reverts with
`InsufficientYieldMoveGas`.

## Attributes

The CL package's, with these differences:

- static `hooks` is the real hook address (the CL package writes zero), so `UniswapV4State`
  attaches the native `CLAlphaHook` handler registered for these addresses on BSC;
- state `alpha_start_timestamp` is `poolStartedTimestamp[id]` in seconds, zero for a disabled
  pool. It is read from the hook's `PoolStartedAtUpdated` event: at pool creation from
  `store_alpha_start_times`, as of the `Initialize` log, and after that as an update on every event.
- for `DualYieldHook` pools, `ticks/*`, `liquidity` and the balances come from the bucket table,
  and `paused` marks a pool whose inflows are paused.

## Hooks

The hook addresses are manifest params. A `CLAlphaHook` pool is indexed when its hook is listed, its
`parameters` register `beforeSwap` and none of `afterSwap`, `beforeSwapReturnsDelta`,
`afterSwapReturnsDelta`, and its LP fee is static.

| Address | Version |
| --- | --- |
| `0x9a9b5331ce8d74b2b721291d57de696e878353fd` | v1 |
| `0x72e09ebd9b24f47730b651889a4ed984cba53d90` | v1 (same bytecode) |
| `0xb0baa371b899950b4ef6a27c21baf5ef7c434d0f` | v2 |
| `0xb0bb171d333569cfd28a37f5c5dddaaa90ad46af` | v3 |

Every `DualYieldHook` pool is indexed: the hook registers a pool only through `registerPool`,
which rejects a dynamic fee, and its callbacks are fixed in code.

| Address | Hook |
| --- | --- |
| `0x8be8c1ee2a0a401e89d681c4db05da60e49f2bac` | `DualYieldHook` |

A new deployment needs both its address here and a handler registration in
`tycho-simulation` (`uniswap_v4/hooks/pancakeswap_clalpha` or `pancakeswap_dual_yield`).

## Build

```bash
cd protocols/substreams
cargo build --package bsc-pancakeswap-infinity-cl-hooks --target wasm32-unknown-unknown --release
cargo test --package bsc-pancakeswap-infinity-cl-hooks
cd bsc-pancakeswap-infinity-cl-hooks
substreams run bsc-pancakeswap-infinity-cl-hooks.yaml map_protocol_changes -e bnb.streamingfast.io:443 --start-block 58349512 -t +100
```
