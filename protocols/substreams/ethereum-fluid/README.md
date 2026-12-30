# Arbitrum

`arbitrum-fluid.yaml` indexes the Arbitrum deployment with the same modules as mainnet. Three
parameters differ in kind, not only in value:

- `resolvers` lists the three Arbitrum reserves resolvers by deployment block. The oldest
  (`0xce6f4e40152a1df97ae95a7e4f60d944871a4060`) reverts in `getPoolReservesAdjusted` on pool
  `0xc6fdfc08401113d02280e27f53f4f38a19fbccc9` at block 536392372, where the pool's borrow
  exceeds its borrow limit; the newer ones clamp that limit to zero and answer for every pool.
  Pool reads and the TVL query use the resolver current at the block. Two older resolver
  deployments (`0xE8a07a32489BD9d5a00f01A55749Cf5cB854Fd13`,
  `0xb8f526718FF58758E256D9aD86bC194a9ff5986D`) return no `centerPrice` and are not listed.
- `map_initialized_components`' `deploy_tx` is the transaction that deployed the first resolver,
  in which the two pools created before it are emitted.
- `resolver_calls`, on `map_dex_deployed` and `map_protocol_changes`, makes the module read each
  pool's state itself. Both modules must set it, with the same value.

The Arbitrum indexer runs without DCI: Arbitrum nodes do not serve the full storage snapshots DCI
takes of the Liquidity layer. With `resolver_calls` set, `map_protocol_changes` reads every pool
with `eth_call` at the end of the block and emits, on the block's last transaction:

- `pool_reserves_adjusted`: the resolver's raw `getPoolReservesAdjusted` answer;
- `block_timestamp`: the block's timestamp, as an eight-byte big-endian `u64`;
- `liquidity_storage`: the storage words Liquidity's swap checks read for the pool, as 84-byte
  records of account (20 bytes), slot (32, big-endian) and value (32, big-endian). They are the
  dex's `dexVariables` and `dexVariables2`, and for each token Liquidity's
  `_exchangePricesAndConfig`, `_totalAmounts` and `_configs2` and the dex's `_userSupplyData` and
  `_userBorrowData`, all read through `readFromStorage` in one Multicall3 call.

The simulation builds the pool from these attributes instead of running the resolver and reading
Liquidity in its local VM. The module reads every pool on blocks at or after
`resolver_calls[start_block]` that:

- write storage of the Liquidity layer or of a pool (swaps, deposits, borrows, admin changes),
- initialize a pool, or
- are a multiple of `resolver_calls[refresh_blocks]`: center price oracles and time-based price
  shifts change prices without touching either contract.

A pool whose resolver call reverts is left out and keeps the state it last had. With
`resolver_calls` set, the module emits no contract storage, no entrypoints and no block storage
changes, and its components list no contracts: the indexer refuses a component linked to an
account it does not hold.

## Start blocks

- The extractor starts at or before block 293225939, where the first pools are emitted. Pools are
  emitted once, when they are initialized; a later start leaves pools the module reads but the
  indexer does not know, and the indexer fails on their state.
- `resolver_calls[start_block]` (535300000) is where pool state begins. Earlier blocks emit none,
  which keeps the module from making `eth_call`s over the chain's history. Clients subscribe only
  once the indexer reaches the chain head, so every pool has been read by then.
- `resolver_calls[start_block]` must stay at or after block 531228184. Before that block, the
  bits of Liquidity's `_exchangePricesAndConfig` that the simulation reads as token decimals hold
  10 or 30, and the simulation rejects every swap on such a token.

## How stale a price can be

`resolver_calls[refresh_blocks]` is 240 blocks, about 70 seconds at 0.28 to 0.29 seconds per
block. A write to Liquidity or a pool triggers an earlier read, but on Arbitrum blocks with such
writes are rare (10 in the 10,000 blocks before 537976941), so the refresh is what usually bounds
the gap. Between reads:

- 13 of the 23 pools use a center price oracle (10 not paused). Their center price steps by 0.3
  to 2.1 bps, once to a few times a day, and the step is seen at the next read.
- USDC/ETH (`0xde632c3a214d5f14c1d8ddf0b92f8bcd188fee45`), the only pool with rebalance
  thresholds, moves its center price with time once the price leaves the 20% threshold: about
  0.06 to 0.08 bps per second, 4 to 5 bps over 240 blocks, against a 5 bps fee. This needs a
  move of about 20% from the center price.
- Range, threshold and center price shifts set by governance move prices with time for up to
  their configured duration. The transaction that starts one writes the pool, which triggers a
  read; the drift after it is seen at the next read.
