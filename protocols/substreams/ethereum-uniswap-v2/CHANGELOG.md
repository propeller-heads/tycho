# Changelog

## v0.4.0

- Add the Base DODO AMM V2 manifest (`dodo_amm_v2`), with an integration test. Two optional
  `map_pools_created` params select it: `pair_created_kind=dodo` decodes DODO's PairCreated and
  sets the static `fee` from its feeRate, without `pool_address`; `max_fee` skips pairs whose
  feeRate is above it. Manifests without them produce the same output as before.

## v0.3.3

- Add the Base SushiSwap V2 manifest, with an integration test.

## v0.3.2

- Add the Robinhood Chain Uniswap V2 manifest.
