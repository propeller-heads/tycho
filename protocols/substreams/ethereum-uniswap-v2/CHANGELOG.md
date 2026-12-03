# Changelog

## v0.4.0

- Add the DODO AMM V2 manifests (`dodo_amm_v2`) for Base, Ethereum, Arbitrum, BSC and Polygon,
  each with an integration test.
- `map_pools_created` takes two optional params for it:
  - `pair_created_kind=dodo` decodes DODO's PairCreated (ABI from DODOEX/Uniswap-v2-core,
    feat/protocol-fee, commit 54887d9f). It sets the static `fee` from the event's feeRate and
    emits no `pool_address`.
  - `max_fee` skips pairs whose feeRate is above it. It is valid only with
    `pair_created_kind=dodo`.
- Manifests without these params produce the same output as before.
- `map_pools_created` rejects unknown params keys.

## v0.3.3

- Add the Base SushiSwap V2 manifest, with an integration test.

## v0.3.2

- Add the Robinhood Chain Uniswap V2 manifest.
