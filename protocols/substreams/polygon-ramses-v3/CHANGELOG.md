# Changelog

## v0.2.0

- Follow the pools' balances through the tokens' `Transfer` events (and WETH's `Deposit` and
  `Withdrawal`) instead of the amounts in the pools' events. A pool can receive more than its `Swap`
  reports, and tokens sent to it directly emit no pool event, so the balances drifted from
  `balanceOf`. Balances that change without a `Transfer`, such as a rebase, are still missed.

  **Requires a full resync** on every chain: the balances accumulate from the first block.

## v0.1.2

- Add Arbitrum support via a third manifest, `arbitrum-ramses-v3.yaml`. The wasm is
  reused unchanged: the Arbitrum deployment (factory
  `0xd0019e86edB35E1fedaaB03aED5c3c60f115d28b`, first pool at block `421077300`) emits
  events byte-identical to the Polygon deployment this package was built for, including
  the Ramses-specific `Mint` with its extra `uint256 index` parameter.

  The version bump is required to release the manifest at all: `polygon-ramses-v3-0.1.1`
  already exists, pointing at a commit that predates this manifest.
- Set `package.version` to `v0.1.2` in all three manifests, so each spkg carries the version
  it is released under.

## v0.1.1

- Add Robinhood Chain support via a second manifest, `robinhood-ramses-v3.yaml` (factory
  `0xE0c4ceb92d08CA985bB70fe0a22fEb121A9854A8`, first pool at block `16079383`). The wasm is reused
  unchanged: the Robinhood deployment emits the same events as the Polygon deployment this package
  was built for, including the Ramses-specific `Mint` with its extra `uint256 index` parameter, and
  keys pools by tick spacing with a governance-mutable fee.

  The version bump is required to release the manifest at all: `release.sh` takes the version from
  a `polygon-ramses-v3-<semver>` git tag and `polygon-ramses-v3-0.1.0` already exists, pointing at a
  commit that predates this manifest.

## v0.1.0

- Initial release: Ramses V3 indexing on Polygon (factory
  `0x2Bef16A0081565E72100D73CBe19B1Bd2d802380`).
