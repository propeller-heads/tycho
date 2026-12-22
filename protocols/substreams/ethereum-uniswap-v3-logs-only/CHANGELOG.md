# Changelog

## v0.1.6

- Add Lista V3 manifests for BSC (`bsc-lista-v3.yaml`, factory
  `0xcb010ed373523942706f730b89792aa1c1597b20`, initial block 105678407) and Ethereum
  (`ethereum-lista-v3.yaml`, factory `0x956920f97690bdd76a6a10c7ba931dec14f61169`, initial block
  26254054), emitting `lista_v3_pool` components. Lista V3 pools have the runtime code of Uniswap
  V3 v3-core@5ea68a77 (solc 0.7.6, optimizer runs=50) apart from immutables. Besides the canonical
  tiers, the factories enable these fees with tick spacing 1: 2, 10, 15 and 50 on BSC; 1, 2 and 50
  on Ethereum. The wasm is unchanged.

## v0.1.5

- Add Elysium manifests for three Uniswap V3 copies: `elysium-kleos-v3.yaml` (`kleos_v3`),
  `elysium-elyspump-v3.yaml` (`elyspump_v3`) and `elysium-stockiumswap-v3.yaml`
  (`stockiumswap_v3`). The wasm is unchanged.

## v0.1.4

- Take `protocol_type_name` as a `map_pools_created` parameter instead of hardcoding
  `uniswap_v3_pool`, so a fork indexed by this package emits its own protocol type. Every manifest
  now passes its parameters as a query string.
- Fix the declared `map_pools_created` output type in the Arbitrum, BSC, and Robinhood manifests.
  They said `BlockChanges` while the module returns `BlockEntityChanges`, so `substreams run` and
  `substreams gui` could not decode that module's output. The three manifests also omitted
  `tycho/evm/v1/entity.proto`, which is why they could not name the right type; it is now imported.
  The wire data was always `BlockEntityChanges` — only the declaration was wrong, and
  `map_protocol_changes`, the module the indexer consumes, was unaffected.
- Add the Robinhood Chain SushiSwap V3 manifest, `robinhood-sushiswap-v3.yaml` (factory
  `0xe51960f1b45f1c9fb6d166e6a884f866fc70433b`, first pool at block `6606213`). The deployment is
  canonical Uniswap V3: same factory and pool event layouts, immutable per-pool fee, and the
  `uniswapV3SwapCallback` family. The wasm is unchanged, so this manifest ships on the v0.1.4 build
  and needs its `protocol_type_name` parameter; components are emitted as `sushiswap_v3_pool`.
- Add the Robinhood Chain RobinSwap V3 manifest, `robinhood-robinswap-v3.yaml` (factory
  `0xea561e058313b96011e5070ca7d0f027a44e3748`, first pool at block `6066330`). The deployment uses
  canonical Uniswap V3 events and swap mathematics. Pools initialize `feeProtocol` to
  `7 + (7 << 4)`, which splits the configured swap fee differently between LPs and the protocol but
  leaves the trader's amount out and the event-derived balances unchanged. The wasm is unchanged,
  so this manifest ships on the v0.1.4 build and needs its `protocol_type_name` parameter;
  components are emitted as `robinswap_v3_pool`.


## v0.1.3

- Add the Robinhood Chain Uniswap V3 logs-only manifest.
- Remove a redundant reference in a store-key format argument.
