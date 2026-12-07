# Changelog

## v0.4.0

- Add the DODO AMM V2 manifests (`dodo_amm_v2`) for Base, Ethereum, Arbitrum, BSC and Polygon,
  each with an integration test.
- `map_pools_created` takes an optional param for it:
  - `pair_created_kind=dodo` decodes DODO's PairCreated (ABI from DODOEX/Uniswap-v2-core,
    feat/protocol-fee, commit 54887d9f). It sets the static `fee` from the event's feeRate and
    emits no `pool_address`.
- Manifests without this param produce the same output as before.
- Every manifest names the package version, v0.4.0.
- `map_pools_created` rejects unknown params keys and a `factory_address` that is not an
  address, naming the params, when it parses them.

## v0.3.3

- Add the Base SushiSwap V2 manifest, with an integration test.

## v0.3.2

- Add the Robinhood Chain Uniswap V2 manifest.
