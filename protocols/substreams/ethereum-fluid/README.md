# Arbitrum

`arbitrum-fluid.yaml` indexes the Arbitrum deployment with the same modules as mainnet. Three
parameters differ in kind, not only in value:

- `resolvers` lists the three Arbitrum reserves resolvers by deployment block. The oldest
  (`0xce6f4e40152a1df97ae95a7e4f60d944871a4060`) reverts in `getAllPoolsReservesAdjusted()` at the
  head, on pool `0xc6fdfc08401113d02280e27f53f4f38a19fbccc9`; the newer ones answer for every pool,
  and the TVL query uses the resolver current at the block. Two older resolver deployments
  (`0xE8a07a32489BD9d5a00f01A55749Cf5cB854Fd13`, `0xb8f526718FF58758E256D9aD86bC194a9ff5986D`) return
  no `centerPrice` and are not listed.
- `map_initialized_components`' `deploy_tx` is the transaction that deployed the first resolver,
  in which the two pools created before it are emitted.
- `resolver_calls`, on `map_dex_deployed` and `map_protocol_changes`, makes the module read each
  pool's state itself.

The Arbitrum indexer runs without DCI: Arbitrum nodes do not serve the full storage snapshots DCI
takes of the Liquidity layer. With `resolver_calls` set, `map_protocol_changes` reads every pool
with `eth_call` at the end of the block and emits, on the block's last transaction:

- `pool_reserves_adjusted`: the resolver's raw `getPoolReservesAdjusted` answer;
- `block_timestamp`: the block's timestamp, as an eight-byte big-endian `u64`;
- `liquidity_storage`: the storage words Liquidity's swap checks read for the pool, as 84-byte
  records of account, slot and value. They are the dex's `dexVariables` and `dexVariables2`, and
  for each token Liquidity's `_exchangePricesAndConfig`, `_totalAmounts` and `_configs2` and the
  dex's `_userSupplyData` and `_userBorrowData`, all read through `readFromStorage` in one
  Multicall3 call.

The simulation builds the pool from these attributes instead of running the resolver and reading
Liquidity in its local VM. The module reads every pool on blocks at or after
`resolver_calls[start_block]` that:

- write storage of the Liquidity layer or of a pool (swaps, deposits, borrows, admin changes),
- initialize a pool, or
- are a multiple of `resolver_calls[refresh_blocks]`: center price oracles change without
  touching either contract.

A pool whose resolver call reverts is left out and keeps the state it last had. With
`resolver_calls` set, the module emits no contract storage, no entrypoints and no block storage
changes, and its components list no contracts: the indexer refuses a component linked to an
account it does not hold.
