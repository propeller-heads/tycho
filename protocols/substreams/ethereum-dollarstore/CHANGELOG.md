# Changelog

## v0.1.0

### Added

- Index DollarStore on Ethereum as the native protocol `dollarstore`: one component per hub-hub
  and hub-spoke pair, created when the pair's second asset is listed. The proxy's storage is
  decoded into the attributes the native simulation quotes from, each asset's Chainlink round
  follows its aggregator's `AnswerUpdated` events, and each pair's balances are what it can pay
  out, derived from the same state. Pairs carry Tycho's `paused` attribute while the store is paused or the proxy points
  at an implementation not in `reviewed_implementations`.
