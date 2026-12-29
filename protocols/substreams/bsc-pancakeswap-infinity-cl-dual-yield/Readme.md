# bsc-pancakeswap-infinity-cl-dual-yield

Substreams package for PancakeSwap Infinity concentrated-liquidity pools with the `DualYieldHook`,
which keeps a pool's liquidity in a vault that earns yield and adds it just in time for each swap.
Emits protocol system `pancakeswap_infinity_cl_dual_yield` with component type
`pancakeswap_infinity_cl_pool`. BSC only.

`../base-pancakeswap-infinity-cl` skips every pool with a swap hook, and
`../bsc-pancakeswap-infinity-cl-hooks` indexes only `CLAlphaHook` pools. This package builds on
the CL package's crate (its pool manager ABI, component builder and CL math) and keeps its
attribute schema, so `UniswapV4State` decodes these pools as it decodes the CL ones.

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
are zero, or hold deferred positions. The package never reads them and publishes the bucket table
instead:

- `store_dual_yield_pools` lists the pools from the hook's `PoolRegistered(poolId, poolVault)`;
- `store_dual_yield_state` follows each pool's price (`Initialize`, `Swap`) and, from storage, the
  pause flags and the bucket table (`modules::dual_yield` names the slots). Every writer of these
  runs inside a call to the hook (the vault's setters are `onlyHook`), so only transactions that
  call the hook are read;
- `map_dual_yield_changes` compares each touched pool at the start and end of the transaction and
  emits the ticks (`L` added at each `tickLower`, removed at each `tickUpper`; a tick where
  buckets cancel out is left out, as the simulation drops it), the in-range `liquidity`, the price,
  the balances (what the buckets hold at the pool price, rounded down), `paused` and, from the
  pool manager's `ProtocolFeeUpdated`, `protocol_fees/zero2one` and `protocol_fees/one2zero`;
- `map_dual_yield_protocol_changes` merges the new pools and their changes into the output.

Neither contract is upgradeable: the hook has no proxy, and the vault implementation is an
immutable of the hook. The storage slots come from their verified sources.

## Pauses

`paused` is set while the pool vault's `inflowPaused` or the hook's `globalInflowPaused` is set:
every swap pays tokens into the vault, so either flag makes every swap revert with
`InflowPaused`. The outflow flags are not indexed. Neither is the `CLPoolManager`'s own pause,
which the CL package's Readme describes: simulation keeps quoting through it and execution
reverts with `EnforcedPause`.

## Not modelled

- A swap whose output the vault's idle funds cannot pay redeems the shortfall from Venus inside
  the swap, with no fallback: if Venus refuses (a paused Hub, for example), the swap reverts with
  Venus's error. Swaps that pay that token in, rather than out, still work. Margin pays only
  what idle and invested principal together cannot, and a swap reverts with `InsufficientMargin`
  when that runs out too.
- A swap needs gas left above the vault's `yieldMoveGas` (default 3,000,000) for each yield move,
  or it reverts with `InsufficientYieldMoveGas`.
- Gas grows with the table: both callbacks loop over every bucket a swap can reach, about 108k to
  139k gas per bucket beyond the first. The simulation charges a one-bucket table's gas, which is
  what every open pool has today.

## Attributes

The CL package's, with these differences:

- static `hooks` is the real hook address (the CL package writes zero), so `UniswapV4State`
  attaches the native `DualYieldHook` handler registered for it on BSC;
- `ticks/*`, `liquidity` and the balances come from the bucket table;
- `paused` marks a pool whose inflows are paused.

## Hook

| Address | Hook |
| --- | --- |
| `0x8be8c1ee2a0a401e89d681c4db05da60e49f2bac` | `DualYieldHook` |

Every pool of the hook is indexed: the hook registers a pool only through `registerPool`, which
rejects a dynamic fee, and its callbacks are fixed in code. The manifest passes the hook, the
`CLPoolManager` and the Infinity `Vault` to every module as one params string. Another deployment
needs its own manifest and a handler registration in `tycho-simulation`
(`uniswap_v4/hooks/pancakeswap_dual_yield`).

## Build

```bash
cd protocols/substreams
cargo build --package bsc-pancakeswap-infinity-cl-dual-yield --target wasm32-unknown-unknown --release
cargo test --package bsc-pancakeswap-infinity-cl-dual-yield
cd bsc-pancakeswap-infinity-cl-dual-yield
substreams run bsc-pancakeswap-infinity-cl-dual-yield.yaml map_dual_yield_protocol_changes -e bnb.streamingfast.io:443 --start-block 138486170 -t +100
```
