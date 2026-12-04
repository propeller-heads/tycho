# Changelog

## v0.1.0

### Added

- Index DollarStore on Ethereum as the native protocol `dollarstore`: one component per hub-hub
  and hub-spoke pair, created by the listing that first pairs its assets, a relisting in another
  kind of pool included. The proxy's storage is
  decoded into the attributes the native simulation quotes from, each asset's Chainlink round
  follows its aggregator's `AnswerUpdated` events, and each pair's balances are what it can pay
  out, derived from the same state, including the reserve a waiting same-direction queue keeps
  from a swap. Pairs carry Tycho's `paused` attribute while they cannot trade in either direction:
  the store is paused, the proxy points at an implementation not in `reviewed_implementations`, or
  the store's listing, pool and deposit state refuses both directions.
