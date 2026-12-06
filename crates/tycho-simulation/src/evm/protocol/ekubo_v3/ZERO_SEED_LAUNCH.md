# Zero-seed launch extension

The final zero-seed launch extension is deployed with the deterministic CREATE2
deployer at the same address on every chain with Ekubo V3 Core
(`0x00000000000014aA86C5d3c41765bb24e11bd701`):

- extension `ZeroSeedLaunch`: `0x517621Ea1bf51F31826819b118fa4dfEb4D198D2`
- periphery `ZeroSeedLaunchPeriphery`: `0x52378E3Cf26554bc83bBA4fa9ADe6d70Cfa23921`

Launch pools are recognised by `poolKey.extension` alone, with no chain gate.
Source: [evm-contracts 1d74ed414a5a91100440b128ef07fbe15acf37a5](https://github.com/EkuboProtocol/evm-contracts/tree/1d74ed414a5a91100440b128ef07fbe15acf37a5),
tree-equivalent to canonical main `fac9631e8fad77271f241733177060fc98be3545`.
Deployment blocks of the chains Tycho indexes Ekubo V3 on: Ethereum 26572476,
Base 66928056, BNB 137798202, Robinhood 106030313, Elysium 18632184. Each
manifest's initial block precedes its chain's deployment, so the extractor sees
every launch.

## Extraction

`map_events` joins the extension's `LaunchCreated` event to Core's
initialization by pool ID within the transaction and emits it as the
`launch_config` static attribute: four big-endian u64s (tradingStart,
decayRateX32, initialFee, finalFee) followed by two big-endian i32s (installed
lower/upper ticks). Missing or malformed configuration fails decoding. Optional
logo metadata is not fetched.

## Simulation

Snapshot pricing uses its header timestamp. `apply_block(BlockContext)` lets a
caller explicitly pin an execution timestamp, including rollback, without a
wall-clock fallback. Fee decay uses the contract's rounded tick ratio and
saturation order. The creator fee is rounded up on actual output for exact
input, or grosses up actual input for internal exact-output quotes. Tycho's
public API and executor expose exact input only. An input beyond the launch
range is a partial fill. The gas estimate is the concentrated pool's plus
25,000 for the extension, measured on an Ethereum fork.

## Execution

The chain-agnostic `EkuboV3Executor` (and so `EkuboV3RobinhoodExecutor`, which
defers to it) forwards the ordinary 52-byte hop through `Core.forward` to the
extension, as for MEVCapture. The extension clamps the price limit to the launch
range. No encoding tail is added. A partial fill leaves the executor's payment
unsettled, so the swap reverts atomically.

## Verification

- Simulation: twelve sequential frozen trades (both orders, 18/18 and 18/6,
  native and ERC-20 quotes: exact-input buy, exact-output buy, exact-input
  sell), the four maximum-fee sequences, five fee-curve digests, timestamp
  rollback, serialization, saturation and partial fills; launch snapshots decode
  identically on every chain.
- Extractor: the exact final Solidity event fixture, the same event re-keyed to
  the deployed address, optional logo, address mismatch, truncated data and
  noncanonical integer encodings.
- `EkuboV3Launch.t.sol` runs the same frozen trades, maximum-fee sequences and
  partial-fill rejection through the executor against locally compiled contracts
  and against the deployed Core, extension and periphery on Ethereum, Base, BNB
  Smart Chain and Robinhood forks (launches created on the fork through the
  periphery), checking
  amounts, creator-fee ledgers and the `LaunchSwapped` event.
  `TychoRouterForEkuboV3LaunchTest` executes the Rust encoder's ETH -> launch
  token route through TychoRouter on the Ethereum fork, with the frozen amount
  as the minimum out.

The updated executor must be deployed through the provider's normal process
before launch routes execute; existing deployed executors predate this change.
