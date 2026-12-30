## [0.583.0](https://github.com/propeller-heads/tycho/compare/0.582.1...0.583.0) (2026-12-30)


### Features

* **price-level-stream:** serve venue 0xb405eff4 as Blazar ([3f596dd](https://github.com/propeller-heads/tycho/commit/3f596dd574d4bbc6540bb3fd1b07330f2f9963b4))


### Bug Fixes

* **price-level-stream:** set Blazar gas to the swap alone ([1173ccf](https://github.com/propeller-heads/tycho/commit/1173ccfbf1a1c7725731f51a3918835b4fac7008))

## [0.582.1](https://github.com/propeller-heads/tycho/compare/0.582.0...0.582.1) (2026-12-29)


### Bug Fixes

* **execution:** use the fixed Uniswap V4 executor on Elysium ([45edf57](https://github.com/propeller-heads/tycho/commit/45edf5735ec2001092ecfe6a716d3cac9c52192d))

## [0.582.0](https://github.com/propeller-heads/tycho/compare/0.581.1...0.582.0) (2026-12-29)


### Features

* **execution:** register the deployed LiquidFi executors ([189a431](https://github.com/propeller-heads/tycho/commit/189a4311f0eff54dd7cddb6dc250feabc6f0efee))

## [0.581.1](https://github.com/propeller-heads/tycho/compare/0.581.0...0.581.1) (2026-12-28)


### Bug Fixes

* **indexer:** revert giving new DCI params to every component ([18df2e5](https://github.com/propeller-heads/tycho/commit/18df2e558f6c6a8ba1ea7b4f0a787da67a8e34a7))

## [0.581.0](https://github.com/propeller-heads/tycho/compare/0.580.0...0.581.0) (2026-12-28)


### Features

* **execution:** route lista_v3 through the deployed UniswapV3Executor ([dbd5fd0](https://github.com/propeller-heads/tycho/commit/dbd5fd0806b1290d138b01ab77d421a9bee08fec))
* **simulation:** decode lista_v3 pools as UniswapV3State ([33c307c](https://github.com/propeller-heads/tycho/commit/33c307c015846f091968e875f3b219ec557b2e04))
* **substreams:** index Lista V3 on BSC and Ethereum ([96af222](https://github.com/propeller-heads/tycho/commit/96af222d9cf53c518d2824113b5714cd62c90b68))

## [0.580.0](https://github.com/propeller-heads/tycho/compare/0.579.0...0.580.0) (2026-12-24)


### ⚠ BREAKING CHANGES

* **common:** BlockTiming's fields, and expected_interval's return,
are BlockInterval, not Duration; build one with BlockInterval::new or
Duration::try_into, read it with get().
ChainConfigError::InvalidBlockInterval is a tuple variant holding the
interval. A block interval must be from 1 µs to 1 h (was whole
milliseconds from 1 ms to 1 day). Chain config files reject unknown
keys under native, wrapped_native, default_tvl_thresholds and at the
top level.

Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>
* **common:** a chain config file's chain entries replace
`block_time_secs` with `block_timing`, and an entry with an unknown
field fails to load. Every deployed file with a custom chain needs
this edit before the upgrade:

    # before
    block_time_secs: 1
    # after
    block_timing:
      type: minimum         # or exact, slotted; or variable, with average_ms
      interval_ms: 1000

Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>

### Features

* **client:** name the header a round advanced to ([dd5f918](https://github.com/propeller-heads/tycho/commit/dd5f9189fc0eb9d7e0c83e15d77fbc3ba6f99a49))
* **common:** describe each chain's block timing ([a3f5378](https://github.com/propeller-heads/tycho/commit/a3f53789561e1bfd8d443b2686b3cf6427be7bbd))
* **common:** make every BlockTiming interval valid by construction ([f346bb6](https://github.com/propeller-heads/tycho/commit/f346bb6686daba1fcd9f9aaa3950b22a24c13c83))
* **simulation:** project the execution block by the chain's timing ([6a5b9b4](https://github.com/propeller-heads/tycho/commit/6a5b9b40a77730a78561ea297069d019678c066b))
* **simulation:** report the execution block and test next-block swaps in it ([d8eb48c](https://github.com/propeller-heads/tycho/commit/d8eb48cef15ac0569f75c8d43d0264ca792844f6))
* **simulation:** warn once about a stale block interval ([5bc9f5c](https://github.com/propeller-heads/tycho/commit/5bc9f5c313b046bf664d902f27da11a0230449e5))
* **test:** name only the timestamp of the next block ([7dc68ef](https://github.com/propeller-heads/tycho/commit/7dc68ef67cd03aef571ec3a36cded72b71a6ee14))


### Bug Fixes

* **client:** rank a sealed block above its partials in a round ([dd0e012](https://github.com/propeller-heads/tycho/commit/dd0e0127a18ce03bcca535ee193d3a38b62a4901))
* **common:** name rejected block intervals, source every chain timing ([ffd6658](https://github.com/propeller-heads/tycho/commit/ffd6658e2472fbff169e0ee311988f4d76ef45f8))
* **simulation:** address the fourth review of the execution block ([1c5c9e9](https://github.com/propeller-heads/tycho/commit/1c5c9e9f1c3790f781f79f8268019c09268bedb0))
* **simulation:** address the second review of the execution block ([78c3526](https://github.com/propeller-heads/tycho/commit/78c3526cb845f349543c4d444deed722e8121275))
* **simulation:** address the third review of the execution block ([1274353](https://github.com/propeller-heads/tycho/commit/1274353e4cc5b8878b1d13e234c24f38ce3f5532))
* **simulation:** end a measured run at a header no rate explains ([a44f089](https://github.com/propeller-heads/tycho/commit/a44f089615a1d68890781cccc47ecbd8090f1762))
* **simulation:** find skipped slots in constant time ([30fd72e](https://github.com/propeller-heads/tycho/commit/30fd72e3cfec4b91f8dddf0c4c2e3b5c0dce45ba))
* **simulation:** keep the execution block in a round nothing advanced ([ab03834](https://github.com/propeller-heads/tycho/commit/ab0383442ac276a0696b7b0a616080d49a9b4563))
* **simulation:** measure the execution block's timestamp from the stream ([6001535](https://github.com/propeller-heads/tycho/commit/6001535816b4f69cc3c75c2f4f3cf6b725ab2637))
* **simulation:** pin the no-Ready round, carry the execution timestamp ([36911af](https://github.com/propeller-heads/tycho/commit/36911af7484375113f622a775ff07e37e45a2e04))
* **simulation:** require synchronizer states in decoded feed messages ([16f26b9](https://github.com/propeller-heads/tycho/commit/16f26b91cfaac9c98c0cc6950fc06ab7b26bf617))
* **simulation:** restore the phase when a header does not extend the window ([3c34b85](https://github.com/propeller-heads/tycho/commit/3c34b856dfbf8e327a1fde890559272dd6159fbd))
* **simulation:** skip updates no block matches, state the speed-up case ([23955ab](https://github.com/propeller-heads/tycho/commit/23955ab84e6cd5794194c726bc547c197f257ca5))

## [0.579.0](https://github.com/propeller-heads/tycho/compare/0.578.0...0.579.0) (2026-12-24)


### Features

* **erc4626:** index stUSDS with per-vault getter entrypoints ([eb0175d](https://github.com/propeller-heads/tycho/commit/eb0175ddeeee675058c62b2f73ca6313a2d85ed1))
* **erc4626:** trace the Spark and sUSDS rate getters ([4e70a7e](https://github.com/propeller-heads/tycho/commit/4e70a7eadcca33cd87edabe34e02737a68522b00))
* **testing:** run the indexer with the package's DCI blacklist ([5ebaba4](https://github.com/propeller-heads/tycho/commit/5ebaba41bc745d58531b08b50bbc5f27ad6f8b69))


### Bug Fixes

* **erc4626:** give stUSDS its own swap gas ([ee21037](https://github.com/propeller-heads/tycho/commit/ee2103792175dee3f019f9e68ed5ca1d33ccdacd))
* **erc4626:** read the redeem limit from maxRedeem ([721094e](https://github.com/propeller-heads/tycho/commit/721094e3f510367263a3fa24599fd5c30b7594ec))
* **erc4626:** read vaults at the block a quote executes in ([d0a9e6e](https://github.com/propeller-heads/tycho/commit/d0a9e6e7000c12889bc61fbd39299f5c7a871023))
* **erc4626:** recover from a failed vault read in delta_transition too ([871914d](https://github.com/propeller-heads/tycho/commit/871914d72dd6185f28b8da350623a3e081ceaa36))
* **erc4626:** refuse quotes above maxDeposit and maxRedeem ([2352c42](https://github.com/propeller-heads/tycho/commit/2352c4230d94e41e84e02704642616dc1a878b6f))
* **erc4626:** refuse zero-amount swaps ([573e574](https://github.com/propeller-heads/tycho/commit/573e574b00cc8e92c5601e861c46f996980ddaec))
* **erc4626:** reject unknown keys in the vault params ([c148431](https://github.com/propeller-heads/tycho/commit/c148431c4f3ef8a10fa28aedddf1fa525491bace))
* **testing:** decode and execute erc4626 in protocol testing ([9b88a7b](https://github.com/propeller-heads/tycho/commit/9b88a7b0291add513529a425649d7f04bfbc9184))

## [0.578.0](https://github.com/propeller-heads/tycho/compare/0.577.0...0.578.0) (2026-12-23)


### Features

* remove the BopAMM integration ([77e108a](https://github.com/propeller-heads/tycho/commit/77e108a18dcb9b96a529cf55888e021043c5c0f1))
* remove the CoW AMM integration ([4bbf0da](https://github.com/propeller-heads/tycho/commit/4bbf0da025537b0d818effe768a7053a96cec218))


### Bug Fixes

* **simulation:** fill a dollarstore PoolTargetPrice target below par ([e9b94a7](https://github.com/propeller-heads/tycho/commit/e9b94a7ae452bc6d2a19c89367c76543978c190a))
* **simulation:** fill a sky PoolTargetPrice target below the flat price ([204b63d](https://github.com/propeller-heads/tycho/commit/204b63d3d5bf93f0f40a61da0d3b75df86350110))

## [0.577.0](https://github.com/propeller-heads/tycho/compare/0.576.0...0.577.0) (2026-12-23)


### Features

* **execution:** switch to new executor on Polygon ([3d02b6e](https://github.com/propeller-heads/tycho/commit/3d02b6e302b43220bfeb78ef15d228e2595db0b1))
* **execution:** switch to new executors ([7160383](https://github.com/propeller-heads/tycho/commit/7160383686cf633db7b8059f7228d2bc7c1077bb))

## [0.576.0](https://github.com/propeller-heads/tycho/compare/0.575.2...0.576.0) (2026-12-23)


### Features

* **execution:** charge gas only for transfers the router makes ([6c0c6da](https://github.com/propeller-heads/tycho/commit/6c0c6da85683f9fb768ca73bcdcbfb41f648976f))


### Bug Fixes

* **simulation:** measure the native wrapper's gas on each chain ([bb16695](https://github.com/propeller-heads/tycho/commit/bb166951bce535a4e76fa7503422e221ce59717a))
* **simulation:** name the chains without a measured wrap ([1b82292](https://github.com/propeller-heads/tycho/commit/1b8229266b7b6c03964318e5d1f44ed225bd5e93))
* **simulation:** price the native wrapper's gas from measured swaps ([e3ab6e1](https://github.com/propeller-heads/tycho/commit/e3ab6e1b626024caa385e934c033995f561232ba))

## [0.575.2](https://github.com/propeller-heads/tycho/compare/0.575.1...0.575.2) (2026-12-23)


### Performance Improvements

* **indexer:** stop copying tracked slots on every DCI block ([354a1c7](https://github.com/propeller-heads/tycho/commit/354a1c7418199b27990d4c30a843fd81426ca6ae))

## [0.575.1](https://github.com/propeller-heads/tycho/compare/0.575.0...0.575.1) (2026-12-23)


### Bug Fixes

* **ramses-v3:** follow pool balances through token transfers ([81e49b1](https://github.com/propeller-heads/tycho/commit/81e49b199643967add7034c1c7d62bac2175de07))

## [0.575.0](https://github.com/propeller-heads/tycho/compare/0.574.3...0.575.0) (2026-12-23)


### Features

* **simulation:** remove Balancer V3 ([d18f8ff](https://github.com/propeller-heads/tycho/commit/d18f8ffa0d2dc89b6f20663a72f00449e406bb35))

## [0.574.3](https://github.com/propeller-heads/tycho/compare/0.574.2...0.574.3) (2026-12-22)


### Bug Fixes

* **indexer:** check finalized slots before refetching a DCI token account ([cf154e2](https://github.com/propeller-heads/tycho/commit/cf154e2066ec1c45c8e0694bd43905da9410f211))
* **indexer:** count tracked slots across all DCI cache layers ([141bab4](https://github.com/propeller-heads/tycho/commit/141bab4bd222b829a5ab72eef12efe71876ac72a))
* **indexer:** give new DCI params to every component of an entrypoint ([e161457](https://github.com/propeller-heads/tycho/commit/e161457e22561d00ab11627dfcf49718c0a55414))

## [0.574.2](https://github.com/propeller-heads/tycho/compare/0.574.1...0.574.2) (2026-12-22)


### Bug Fixes

* **indexer:** stop measuring DCI cache size on the block path ([e210ee9](https://github.com/propeller-heads/tycho/commit/e210ee961d2111b9a53deab29108b490b364c4c9)), closes [#1813](https://github.com/propeller-heads/tycho/issues/1813)


### Performance Improvements

* **indexer:** count DCI cache keys without hashing the finalized ones ([8928c54](https://github.com/propeller-heads/tycho/commit/8928c541d29e6b848de031a09b0347b2f103a6bd))

## [0.574.1](https://github.com/propeller-heads/tycho/compare/0.574.0...0.574.1) (2026-12-22)


### Bug Fixes

* **tycho-simulation:** unblock the Fluid ETH/USDC pool ([73c4b5c](https://github.com/propeller-heads/tycho/commit/73c4b5c1b14efc6c6a56390e017611ece6aadfe6))

## [0.574.0](https://github.com/propeller-heads/tycho/compare/0.573.0...0.574.0) (2026-12-22)


### Features

* **execution:** attach LiquidFi discount vouchers to swaps ([36e4077](https://github.com/propeller-heads/tycho/commit/36e4077ee306b3b776a81d366603405cece67ed5))
* **execution:** execute LiquidFi swaps ([0843fb3](https://github.com/propeller-heads/tycho/commit/0843fb3874e0251a0b538a12a750267e83181900))
* **integration-test:** quote LiquidFi with vouchers when a key is set ([8c9b03f](https://github.com/propeller-heads/tycho/commit/8c9b03fddf09eceff68ac30b5c3885aefe8c5c34))
* **liquidfi:** record refused vouchers in an event ([b8abd1d](https://github.com/propeller-heads/tycho/commit/b8abd1d90dcc14136be48b6d51bb71fda1ff23c3))
* **simulation:** quote LiquidFi with discount vouchers ([9f6493d](https://github.com/propeller-heads/tycho/commit/9f6493d527bee05a255e61c6b964b3314e7dd22c))
* **simulation:** stream LiquidFi pAMM states ([8023057](https://github.com/propeller-heads/tycho/commit/802305744ea383bea5ce2b92c4b213c3ccf8c7de))


### Bug Fixes

* **execution:** clear forge lint findings in the LiquidFi executor ([559ad99](https://github.com/propeller-heads/tycho/commit/559ad99dd2679ebaf01c0e905bf56a8f2c46526e))
* **execution:** fall back to the standard price when LiquidFi refuses a voucher ([1680d46](https://github.com/propeller-heads/tycho/commit/1680d465f80beb465b44a7077a872db6d1005106))
* **liquidfi:** back off voucher renewals and fail on unknown answers ([3663e5e](https://github.com/propeller-heads/tycho/commit/3663e5e08de22e6d30658b12c56ccf3a9f350010))
* **liquidfi:** end the feed on a node without block overrides ([c44472e](https://github.com/propeller-heads/tycho/commit/c44472eb50b0d2f8c3e6ef2489f1d0dbbc5b944d))
* **liquidfi:** keep renewed vouchers and fail closed on a bad clock ([709c846](https://github.com/propeller-heads/tycho/commit/709c8463fc0910373b45cdce1f3367e9d605192d))
* **liquidfi:** measure read lag when the node answers ([09dd35d](https://github.com/propeller-heads/tycho/commit/09dd35de7b8001080a527dcc60ba83f9ae872642))
* **liquidfi:** take a new venue before rejecting its pairs ([e5dadff](https://github.com/propeller-heads/tycho/commit/e5dadffebac0c7440539e703377bc4af1d9591c8))
* **simulation:** harden the LiquidFi feed after review ([6c39e25](https://github.com/propeller-heads/tycho/commit/6c39e257dedf9bf331dcbbe76c40ff77bfd930e6))

## [0.573.0](https://github.com/propeller-heads/tycho/compare/0.572.1...0.573.0) (2026-12-22)


### Features

* **ethereum-uniswap-v4:** correct state written from foreign events ([cf95d9e](https://github.com/propeller-heads/tycho/commit/cf95d9e0163b03cf6667071f248ea7347c563570))


### Bug Fixes

* **ethereum-uniswap-v4:** check the chain and block of a foreign-event correction ([51363fe](https://github.com/propeller-heads/tycho/commit/51363fe8fce3edb59154a67ebaba4d5553d82ff3))
* **ethereum-uniswap-v4:** read merged set_sum values in map_corrections ([1d28bb7](https://github.com/propeller-heads/tycho/commit/1d28bb77841302c70a2f184b55159beed6d67140))
* **ethereum-uniswap-v4:** report a missing extraction state in the correction script ([94690e5](https://github.com/propeller-heads/tycho/commit/94690e5fb4a7ca3bf3263d56b91eef07ad8b5f28))
* **ethereum-uniswap-v4:** skip foreign logs whose ticks do not fit i32 ([250d55e](https://github.com/propeller-heads/tycho/commit/250d55ecd422e6efcf2d69900eb76a88a50b3c84))

## [0.572.1](https://github.com/propeller-heads/tycho/compare/0.572.0...0.572.1) (2026-12-22)


### Bug Fixes

* **tycho-simulation:** ignore the indexer's tracing-error pause on Fluid pools ([42ab7aa](https://github.com/propeller-heads/tycho/commit/42ab7aa47756db41cb7d72a3a69766ad4e708ed4))

## [0.572.0](https://github.com/propeller-heads/tycho/compare/0.571.5...0.572.0) (2026-12-21)


### Features

* **tycho-simulation:** carry the post-swap pool without afterSwap ([1aab70c](https://github.com/propeller-heads/tycho/commit/1aab70cd58df1875eb502d6647502f779261aa5c))
* **tycho-simulation:** keep afterSwap pool writes in the returned state ([6d592dc](https://github.com/propeller-heads/tycho/commit/6d592dc7b3171ea0764711ac7c59351f19c547b2))
* **tycho-simulation:** price V4 swaps on the pool beforeSwap leaves ([c49c666](https://github.com/propeller-heads/tycho/commit/c49c666110c366e9352cfc75021bf333456acf52)), closes [#1830](https://github.com/propeller-heads/tycho/issues/1830)


### Bug Fixes

* **tycho-simulation:** carry hook and PoolManager storage after a swap ([4139630](https://github.com/propeller-heads/tycho/commit/4139630e1ca99855bce07110022ef229f6c7bf36))


### Performance Improvements

* **tycho-simulation:** look up the tick slots a V4 hook writes ([1cca71b](https://github.com/propeller-heads/tycho/commit/1cca71b35f8f7867b11d9c3e58ab0fc3250c31d2))
* **tycho-simulation:** look up the tickBitmap words a V4 hook writes ([1d73c4e](https://github.com/propeller-heads/tycho/commit/1d73c4e1bb1fa16b586e40b2b66c6314c14456b9))

## [0.571.5](https://github.com/propeller-heads/tycho/compare/0.571.4...0.571.5) (2026-12-21)


### Bug Fixes

* **simulation:** accrue Fluid utilization to the execution block ([11f2ae5](https://github.com/propeller-heads/tycho/commit/11f2ae518816c655295bd3dd3e4a2b32b87b0e5b))
* **simulation:** check Fluid debt ratio at the dex's stored center price ([3b1321a](https://github.com/propeller-heads/tycho/commit/3b1321acd8a5fff3a1f85eeb2fe4c33e49cc48d8))
* **simulation:** check token0 debt on Fluid token0 -> token1 swaps ([6712e8b](https://github.com/propeller-heads/tycho/commit/6712e8b4ab80d3902c6585c11b4116c8a53ee8fd))
* **simulation:** expand Fluid dex limits to the execution block ([3dde1a3](https://github.com/propeller-heads/tycho/commit/3dde1a338772c4367be649b4412433ec4463f366))
* **simulation:** keep Fluid withdraws and borrows one unit inside limits ([9bad2d5](https://github.com/propeller-heads/tycho/commit/9bad2d56a79ac790d4dda74ce916b68441310a34))
* **simulation:** load Fluid states serialized without dex debts ([cb28c79](https://github.com/propeller-heads/tycho/commit/cb28c793823fd323cc32328efe323db6e090ff98))
* **simulation:** model Fluid Liquidity's debt-ratio protocol check ([f9ed0ac](https://github.com/propeller-heads/tycho/commit/f9ed0accb6d873c948f691440a70ce4f63eea583))
* **simulation:** model Fluid Liquidity's max-utilization check ([e41f2a9](https://github.com/propeller-heads/tycho/commit/e41f2a9497a10e351b2d09304aaf48e971691b70))
* **simulation:** model Fluid Liquidity's minimum operate amount ([63d9110](https://github.com/propeller-heads/tycho/commit/63d9110608fc8b53fd0e3bfd46acf5a1d4b72e4c))
* **simulation:** model Fluid Liquidity's operate amount ratio check ([a6899e5](https://github.com/propeller-heads/tycho/commit/a6899e5c6dc7e221898986d75a501ad0edc42071))
* **simulation:** port the Fluid dex oracle check to the stored price ([ddc9fd4](https://github.com/propeller-heads/tycho/commit/ddc9fd4a0af4d592409842a4a6366fd6d3ab3af3))
* **simulation:** read before assigning in Fluid delta_transition ([c092399](https://github.com/propeller-heads/tycho/commit/c092399db35f0083d5f6e346caeb448113b160bb))
* **simulation:** refuse Fluid tokens with stale decimals as invalid input ([a227987](https://github.com/propeller-heads/tycho/commit/a22798741b978632402c19e69161dea5434430f5))
* **simulation:** report Fluid's 11026 as a recoverable error ([09ec647](https://github.com/propeller-heads/tycho/commit/09ec647a37c278ad61586fb833c6b2386e8e796d))
* **simulation:** require Liquidity storage on every Fluid state ([16eb596](https://github.com/propeller-heads/tycho/commit/16eb596047bb3e0a76ac5b59a4b8064a84595709))

## [0.571.4](https://github.com/propeller-heads/tycho/compare/0.571.3...0.571.4) (2026-12-21)


### Bug Fixes

* **tycho-simulation:** price the V4 spot price fallback as a buy ([cdd9c67](https://github.com/propeller-heads/tycho/commit/cdd9c67152ed31058d80b2cfb5c8e81064b193df))
* **tycho-simulation:** size the V4 fallback probes from a sale ([222c3bd](https://github.com/propeller-heads/tycho/commit/222c3bddb4aa5f4c58e8103c01dfb368ea48e67c))

## [0.571.3](https://github.com/propeller-heads/tycho/compare/0.571.2...0.571.3) (2026-12-21)


### Bug Fixes

* **ci:** send X-Artifact-By when publishing the protocol dashboard ([f31f6dd](https://github.com/propeller-heads/tycho/commit/f31f6dd3e97f9cfd06212ee7c44527bcab9be963))
* **ci:** stop publishing the protocol dashboard from pull requests ([e8a7755](https://github.com/propeller-heads/tycho/commit/e8a7755da0e8fd28559624dda85097fb5a7f7f9d))

## [0.571.2](https://github.com/propeller-heads/tycho/compare/0.571.1...0.571.2) (2026-12-18)


### Bug Fixes

* **tycho-simulation:** give afterSwap what beforeSwap stored in TSTORE ([8973345](https://github.com/propeller-heads/tycho/commit/89733453a4d875a2287e0ad787e02ea5a14a6f2a))
* **tycho-simulation:** put the input the pool took in the swap delta ([3e7ac85](https://github.com/propeller-heads/tycho/commit/3e7ac856320ee2f91c9f21ca567cb5c6d31299e3))
* **tycho-simulation:** return the transient storage that a call leaves ([18751cb](https://github.com/propeller-heads/tycho/commit/18751cb3ca8d509f4cf01b36d2a0a107bf689913))

## [0.571.1](https://github.com/propeller-heads/tycho/compare/0.571.0...0.571.1) (2026-12-18)


### Bug Fixes

* **curve:** accept closed 1-wei bracket in StableSwap supply query ([1a57785](https://github.com/propeller-heads/tycho/commit/1a57785da827dbb65b46686601812bb084cc2beb))


### Performance Improvements

* **curve:** add a native CryptoSwap swap-to-price solver ([290cc6b](https://github.com/propeller-heads/tycho/commit/290cc6b0d82aadcc14b7b2cdc83e961599bb1fcb))
* **curve:** add a per-state quote cache for Curve pools ([4edf953](https://github.com/propeller-heads/tycho/commit/4edf95380f3cd370eb8e1aedf51229e4869fe4e7))
* **curve:** add an `f64` price estimator for StableSwap pools ([a3a3f65](https://github.com/propeller-heads/tycho/commit/a3a3f651521f530e6e628a44a14b141b60d1bc72))
* **curve:** add warm-start `get_d_from` to StableSwap math ([06373c7](https://github.com/propeller-heads/tycho/commit/06373c712e7c2c86d42f2208e7b5bb5648192497))
* **curve:** answer supply-to-price queries natively on `CurveState` ([1d80ca2](https://github.com/propeller-heads/tycho/commit/1d80ca25b4d44ca0d9b43438020f924947b74884))
* **curve:** solve StableSwap price targets from an `f64` estimate ([0d057ee](https://github.com/propeller-heads/tycho/commit/0d057eed62036b8f155b30e2f3bdf6e16febb420))
* **query_pool_swap:** stop within a 1e-12 band at zero tolerance ([93586ab](https://github.com/propeller-heads/tycho/commit/93586aba79ed06308663d1fe052f790c5383983c))

## [0.571.0](https://github.com/propeller-heads/tycho/compare/0.570.0...0.571.0) (2026-12-18)


### Features

* **execution:** register the Curve executor on Base ([b4fbb51](https://github.com/propeller-heads/tycho/commit/b4fbb516b8c6ceb83174f414cd51525131710d4e))

## [0.570.0](https://github.com/propeller-heads/tycho/compare/0.569.0...0.570.0) (2026-12-18)


### Features

* **execution:** configure the Hanji fallback executor for Base ([b99bb81](https://github.com/propeller-heads/tycho/commit/b99bb818b16520d649466d3ad7483c67494ef249))
* **execution:** register the deployed Hanji executors on Base ([f8d73ae](https://github.com/propeller-heads/tycho/commit/f8d73aec2611fb828d349d8cb93e51f724661a85))

## [0.569.0](https://github.com/propeller-heads/tycho/compare/0.568.3...0.569.0) (2026-12-17)


### Features

* **ethereum-uniswap-v4:** add the Polygon no-hooks manifest ([47352f1](https://github.com/propeller-heads/tycho/commit/47352f152f0dc68179be77afacad6ffe3bae5bf1))


### Bug Fixes

* **ethereum-uniswap-v4:** index only events the PoolManager emits ([df38ec5](https://github.com/propeller-heads/tycho/commit/df38ec57d54364f3497f6c47385b41ea262843d8))
* **ethereum-uniswap-v4:** point BSC, Arbitrum and Polygon at the nested workspace's wasm ([8fac2b0](https://github.com/propeller-heads/tycho/commit/8fac2b0f4a97965a86fe0daafcbef6de05036a15))

## [0.568.3](https://github.com/propeller-heads/tycho/compare/0.568.2...0.568.3) (2026-12-16)


### Bug Fixes

* **aerodrome-v1:** correct stable pool input for target prices ([97eb87b](https://github.com/propeller-heads/tycho/commit/97eb87b88fa299c5ce45c663457360386fcfa594))
* **clmm:** cap target price swaps at the end of known ticks ([675fdec](https://github.com/propeller-heads/tycho/commit/675fdecc1c3180fecd1a779039bf334418313140))
* **clmm:** reject zero-output swaps and swaps below the target price ([3f41ba8](https://github.com/propeller-heads/tycho/commit/3f41ba89b3ca1b4cb22980079876a993afc96191))
* **common:** return no supply when the default swap pays nothing ([a80ec50](https://github.com/propeller-heads/tycho/commit/a80ec509a3f00f13c76b4fa359a5cd886ddf01e5))
* **cpmm:** cap V2 supply at the input reserve limit ([ac907b8](https://github.com/propeller-heads/tycho/commit/ac907b8274643902467e7a1b565bd8f0e9f0620a))
* **cpmm:** prevent overflow and division by zero in swap-to-price math ([b0a4c43](https://github.com/propeller-heads/tycho/commit/b0a4c433ef843a3971b183807da4b864b9889c96))
* **uniswap:** handle zero and infinite targets in the price limit ([a474d01](https://github.com/propeller-heads/tycho/commit/a474d0172c27949d04b5925d6ce28073f5100b96))
* **uniswap:** preserve fee precision and prevent price limit overflow ([22cfe2c](https://github.com/propeller-heads/tycho/commit/22cfe2cf48ce25bff3eac551fd4b2e930cc1db70))

## [0.568.2](https://github.com/propeller-heads/tycho/compare/0.568.1...0.568.2) (2026-12-16)


### Bug Fixes

* **integration-test:** skip a ladder fraction only on invalid input ([b86da52](https://github.com/propeller-heads/tycho/commit/b86da5260c66e78bf57f4ff3af2b699cd6a63e96))
* **integration-test:** skip ladder fractions below the venue's minimum ([e779061](https://github.com/propeller-heads/tycho/commit/e7790612cbbf48a699662847498a9d7bb113d71a))
* **integration-test:** stream dollarstore on Ethereum by default ([dd11690](https://github.com/propeller-heads/tycho/commit/dd11690608f46c0253ab5a2cb743e884b7165b80))
* **substreams:** build ethereum-curve 0.6.1 on tycho-substreams 0.8.3 ([6c3beaf](https://github.com/propeller-heads/tycho/commit/6c3beaff8d515b6752c4df5af8e9335fdca60d29))

## [0.568.1](https://github.com/propeller-heads/tycho/compare/0.568.0...0.568.1) (2026-12-16)


### Bug Fixes

* **substreams:** skip self-transfers in balance delta extraction ([277bbd8](https://github.com/propeller-heads/tycho/commit/277bbd885d08a6ae6c753eef68a2ffe31ee01b14))

## [0.568.0](https://github.com/propeller-heads/tycho/compare/0.567.0...0.568.0) (2026-12-15)


### Features

* **execution:** execute Hanji through a fallback router ([7e844ec](https://github.com/propeller-heads/tycho/commit/7e844ec8d34c55ba737d4e7a9c64147ac4e6fc65))
* **simulation:** publish Hanji books for its fallback router ([4f2e598](https://github.com/propeller-heads/tycho/commit/4f2e5985c750af4384e6cc95e1e90f21c222e149))


### Bug Fixes

* **ekubo-v3:** recognise SignedExclusiveSwap on Arbitrum ([66da424](https://github.com/propeller-heads/tycho/commit/66da424bccab33aee84d47bd2a1e4e15238964fa))
* **execution:** keep fallback:pamm:hanji out of the Base deploy list ([68b37bf](https://github.com/propeller-heads/tycho/commit/68b37bff7a624d05a23b690ad0d1f43f508cb95a))
* **execution:** refuse an ETH_ADDRESS ERC20 in HanjiExecutor ([2b9e14a](https://github.com/propeller-heads/tycho/commit/2b9e14a1f564b597d24b575078c7007a6f7b7dbd))
* **execution:** refuse ETH sent to HanjiFallbackRouter outside a swap ([c1a215f](https://github.com/propeller-heads/tycho/commit/c1a215fbec84d421cfda840865f34a54c745e15e))
* **execution:** report an ETH_ADDRESS ERC20 as Hanji's invalid config ([634f785](https://github.com/propeller-heads/tycho/commit/634f785ea0d03497c187de8267f36f54946d23d6))
* **hanji:** budget the typical gas of a fill, not the maximum ([59c5464](https://github.com/propeller-heads/tycho/commit/59c546467138e208db94c58caa453e38d3cafb40))

## [0.567.0](https://github.com/propeller-heads/tycho/compare/0.566.0...0.567.0) (2026-12-15)


### Features

* **curve:** add a dci_enabled switch and a Base manifest ([1717803](https://github.com/propeller-heads/tycho/commit/1717803d77ca3f92bf7a5c0479b15d933b020900))
* **curve:** resolve pool variants from a per-chain factory table ([1585db4](https://github.com/propeller-heads/tycho/commit/1585db46623f2ee6aa4b6c93a713e6d928d1f77b))
* **execution:** encode Curve swaps on Base ([f3d0893](https://github.com/propeller-heads/tycho/commit/f3d08930064118be5993ba12d7c4e38a793599b1))


### Bug Fixes

* **curve:** address review on Tricrypto ETH, DCI storage and tests ([f885299](https://github.com/propeller-heads/tycho/commit/f8852998ce1e1744023f7f9092dd9ddb7d075fe5))
* **curve:** index the Twocrypto factory's storage ([e62ffa5](https://github.com/propeller-heads/tycho/commit/e62ffa5175d5b444c9df3bdd9804ecc7fa0dd763))
* **curve:** keep WETH for Tricrypto pools without a native-ETH exchange ([850bc77](https://github.com/propeller-heads/tycho/commit/850bc77ebd2d15d67cb3bb19bae78ecb3860d08b))
* **execution:** match Curve factories on the encoder's chain ([30b1747](https://github.com/propeller-heads/tycho/commit/30b1747b70379fab30c83ef092ae7619bb173326))
* **testing:** decode vm:curve with the native CurveState ([dc3dd8d](https://github.com/propeller-heads/tycho/commit/dc3dd8d2bd033b9a087fdbb53711ebc4aa01b58e))

## [0.566.0](https://github.com/propeller-heads/tycho/compare/0.565.0...0.566.0) (2026-12-15)


### Features

* **indexer:** initialize accounts from listed storage slots ([d3e7ed7](https://github.com/propeller-heads/tycho/commit/d3e7ed71567ad15034ab3227af8a84cb408eaf62))


### Bug Fixes

* **indexer:** merge repeated initialized accounts and name config errors ([d16b871](https://github.com/propeller-heads/tycho/commit/d16b871c9a1aa361111b15ba8e1fcb6f8fe193ae))

## [0.565.0](https://github.com/propeller-heads/tycho/compare/0.564.0...0.565.0) (2026-12-14)


### Features

* **execution:** add DodoAmmV2Executor and encoder ([f44c56f](https://github.com/propeller-heads/tycho/commit/f44c56fce90d0be4b1f622b016972501af957619))
* **execution:** enable DODO AMM V2 on ethereum, arbitrum, bsc and polygon ([77f17ea](https://github.com/propeller-heads/tycho/commit/77f17ea7b1ba06ac3df15c6c70a7ccce8ec43aae))
* **simulation:** add dodo_amm_v2 native state ([705a12b](https://github.com/propeller-heads/tycho/commit/705a12b9033ee5c0f4b051c9f00d5b7ff79f8de6))
* **simulation:** per-chain DODO AMM V2 swap gas ([37c68ac](https://github.com/propeller-heads/tycho/commit/37c68ac5f0683dd4862ec2ac67b255ba3926aa0d))
* **substreams:** index DODO AMM V2 on ethereum, arbitrum, bsc and polygon ([0fca96a](https://github.com/propeller-heads/tycho/commit/0fca96a1219f5603089036387b2900313157a838))
* **substreams:** index DODO AMM V2 pairs on base ([2a2ede2](https://github.com/propeller-heads/tycho/commit/2a2ede24688d3463ccf5fac34fc75251d827fe2f))
* **uniswap_v2:** index every DODO AMM V2 pair and parse factory_address once ([741750a](https://github.com/propeller-heads/tycho/commit/741750a57f7bb0c6558ab534127b8d8bd66815ec))


### Bug Fixes

* **execution:** refuse DODO AMM V2 fee 10000, drop the encoder's chain list ([28d1888](https://github.com/propeller-heads/tycho/commit/28d18882f5ee80ea0851e85be18113d1a0c8070c))
* **execution:** reject empty DODO fee, cover client fee and empty pair ([d80b13e](https://github.com/propeller-heads/tycho/commit/d80b13e671971dc00de8e1a3719e988649e7520e))
* **simulation:** cover USDT->ELON in the BSC DODO AMM V2 swap gas ([c3b6e9f](https://github.com/propeller-heads/tycho/commit/c3b6e9fcf7f7198d6f388bdcf5bdab3c1418491f))
* **simulation:** share uint112 pair math, re-measure DODO gas ([6516d89](https://github.com/propeller-heads/tycho/commit/6516d896d4f625d3f8d8a82dd2549b85afe94bc5))
* **substreams:** reject bad DODO params and test fee tiers 1/5/30/100 ([0e168f2](https://github.com/propeller-heads/tycho/commit/0e168f2fd2a7e2a84cc053609105bc1cd6a891fa))
* **substreams:** trim the DODO factory ABI, test the pair-created kind and fee 0 ([6d20281](https://github.com/propeller-heads/tycho/commit/6d20281f570ec3009a782ed35a16ebfa35b3facb))

## [0.564.0](https://github.com/propeller-heads/tycho/compare/0.563.1...0.564.0) (2026-12-14)


### Features

* **indexer:** authenticate to Substreams with an API key ([80e51db](https://github.com/propeller-heads/tycho/commit/80e51db75ae43ce72203a5c3ce4d4d11e658eb2f))

## [0.563.1](https://github.com/propeller-heads/tycho/compare/0.563.0...0.563.1) (2026-12-11)


### Bug Fixes

* **rpc:** page traced entry points by component ids once ([a9ea889](https://github.com/propeller-heads/tycho/commit/a9ea8898b55564f37775038ae9071a0b7989f7c3))

## [0.563.0](https://github.com/propeller-heads/tycho/compare/0.562.0...0.563.0) (2026-12-11)


### Features

* **execution:** register the DollarStore executor on Ethereum ([1915bba](https://github.com/propeller-heads/tycho/commit/1915bbae28ca5c9e0c0312f008eca14d4badf151))

## [0.562.0](https://github.com/propeller-heads/tycho/compare/0.561.2...0.562.0) (2026-12-11)


### Features

* **simulation:** return the Metric pool after a swap ([84d2f7e](https://github.com/propeller-heads/tycho/commit/84d2f7e95564eb1260b0f720ddfb23511d1ab577))


### Bug Fixes

* **simulation:** price a swap on a filled Metric state as a new swap ([47b66bc](https://github.com/propeller-heads/tycho/commit/47b66bc50d1a613f98ef58db98709fcf6adeabab))
* **simulation:** price Metric swaps on a filled pool as its merged swap ([1d93ba4](https://github.com/propeller-heads/tycho/commit/1d93ba473898468965e06b75b63e93034c0845bb))
* **simulation:** price the next Metric unit as the walk pays it ([2b01309](https://github.com/propeller-heads/tycho/commit/2b013094a34b710d928c2e602dd35ad6adc38a1a))
* **simulation:** price the next Metric unit at its bin's average ([580dc09](https://github.com/propeller-heads/tycho/commit/580dc09a833d9dfd87011f62e950c3e2b6cb12ee))
* **simulation:** quote the next unit after a Metric fill on its curve ([725fc52](https://github.com/propeller-heads/tycho/commit/725fc52ac6316470d31669dc0e852677804f9583))
* **simulation:** refuse a Metric continuation the depth pays less for ([d286144](https://github.com/propeller-heads/tycho/commit/d2861440e04c0a056f1d86acf8b690fbb70c9aa1))

## [0.561.2](https://github.com/propeller-heads/tycho/compare/0.561.1...0.561.2) (2026-12-11)


### Bug Fixes

* **stream:** always apply the dynamic-fee filter to uniswap_v4 ([0422ae1](https://github.com/propeller-heads/tycho/commit/0422ae15766aa822f01530c5ec5c484e081a2a13))
* **uniswap-v4:** add a filter for pools with a dynamic LP fee ([bcac3c9](https://github.com/propeller-heads/tycho/commit/bcac3c91065fa39b1f92838276cc1d08490eca25))

## [0.561.1](https://github.com/propeller-heads/tycho/compare/0.561.0...0.561.1) (2026-12-10)


### Bug Fixes

* **client:** mark a stream stale once it stays delayed for too long ([1ef4cf0](https://github.com/propeller-heads/tycho/commit/1ef4cf09f7fbac3af123f75d94087fe8d0760fbf))

## [0.561.0](https://github.com/propeller-heads/tycho/compare/0.560.0...0.561.0) (2026-12-10)


### Features

* **execution:** configure the Ekubo V3 executor for Arbitrum ([ed37791](https://github.com/propeller-heads/tycho/commit/ed37791caba6c4b773ac5a9ddc4538ee8fc7c3ec))
* **execution:** register the Ekubo V3 executor on Arbitrum ([662d53b](https://github.com/propeller-heads/tycho/commit/662d53ba563ab4740eadf8020bfad0a897b05fa8))

## [0.560.0](https://github.com/propeller-heads/tycho/compare/0.559.0...0.560.0) (2026-12-10)


### Features

* **rfq:** add Aqua0 JIT protocol integration ([b061600](https://github.com/propeller-heads/tycho/commit/b061600d2d6d6bec3dcc182f97e1926fb4361dbe)), closes [#1372](https://github.com/propeller-heads/tycho/issues/1372)
* **rfq:** aqua0 user agent, revert decoder and round-5 review fixes ([4965409](https://github.com/propeller-heads/tycho/commit/49654093aa3d304176125b86abe6a1608b85b609))
* **rfq:** port Aqua0 to the snapshot-feed framework ([8eb03a5](https://github.com/propeller-heads/tycho/commit/8eb03a521e942bfb0d71a181cb9f07eab801f19f))


### Bug Fixes

* **execution:** check Aqua0 swaps before reserving, keep user_data, add Arc ([b21e0ff](https://github.com/propeller-heads/tycho/commit/b21e0ff4acc87ade48d9e546ef14175345179d02))
* **rfq:** Aqua0 /markets via SkipInvalidEntries, failed polls ignore empty markets ([8f72e71](https://github.com/propeller-heads/tycho/commit/8f72e713c942d39f3d5e01cfc422da7e17bc8fba))
* **rfq:** Aqua0 fallback gas from the re-recorded fill ([7e0c9f6](https://github.com/propeller-heads/tycho/commit/7e0c9f6b3a8c6f6d7adcb64b89698611fcc476e7))
* **rfq:** Aqua0 fallback gas from the replayed fill ([a98496e](https://github.com/propeller-heads/tycho/commit/a98496e8571581c0d84f7c3e8e5cda1dcc312797))
* **rfq:** aqua0 pauses on a 503 with Retry-After and merges its error table tests ([25bb833](https://github.com/propeller-heads/tycho/commit/25bb8339d1864a2352f978972180c8c4173d9d6e))
* **rfq:** aqua0 polls unordered, revert decoder checks the hook ([798b2f0](https://github.com/propeller-heads/tycho/commit/798b2f04286fd1b8e7201231e62fd6b9cc2e05d0))
* **rfq:** aqua0 reads the current API shape and pins its checks ([2448e5b](https://github.com/propeller-heads/tycho/commit/2448e5b3a5a449ed957c901724b5365fddb3469f))
* **rfq:** aqua0 shortfall limit uses the pre-quote price, quickstart skips its on-chain simulation ([e5ee9e2](https://github.com/propeller-heads/tycho/commit/e5ee9e223a65741dbf1ee33021670576a55e874a))
* **rfq:** Aqua0 state refuses what the quote would, and the feed backs off ([900994f](https://github.com/propeller-heads/tycho/commit/900994f53ca0bf170dae73a56223661a1cb4c3b2))
* **rfq:** read Aqua0's quotable flag and measured gas, satisfy clippy ([930ac55](https://github.com/propeller-heads/tycho/commit/930ac55456861f2a39f691527d5f3339569b4178))

## [0.559.0](https://github.com/propeller-heads/tycho/compare/0.558.0...0.559.0) (2026-12-10)


### Features

* **dollarstore:** add DollarStore Ethereum integration ([fd5350c](https://github.com/propeller-heads/tycho/commit/fd5350c9dc8981d27503ebacaff3d1c6b5cbe15a))


### Bug Fixes

* **dollarstore:** measure swap gas as it runs inside a route ([43fe735](https://github.com/propeller-heads/tycho/commit/43fe73586033f1d03ae7702416b242803c059030))
* **dollarstore:** queue-aware balances and wider paused condition ([35ade73](https://github.com/propeller-heads/tycho/commit/35ade73e0f685125aa3ff3bc12bca833745b2da4))


### Performance Improvements

* **dollarstore:** derive pairs and read feeds once, index relistings ([71e1a7f](https://github.com/propeller-heads/tycho/commit/71e1a7f5524eda586e9265a1f1d7d7906125ea8b))

## [0.558.0](https://github.com/propeller-heads/tycho/compare/0.557.2...0.558.0) (2026-12-09)


### Features

* **ekubo-v3:** add an Arbitrum manifest ([b9914cf](https://github.com/propeller-heads/tycho/commit/b9914cf9ce5b1c2f293bdc3bfba7e8b774551907))
* **indexer:** flag paused components in protocol_components responses ([edd831f](https://github.com/propeller-heads/tycho/commit/edd831fe51cd7d5d490cdb9d39e22388ea5a1381))


### Bug Fixes

* **indexer:** drop a cached answer that a concurrent cache clear missed ([26cb9d4](https://github.com/propeller-heads/tycho/commit/26cb9d451483eadf9345c55cdab8f93cc209cb78))

## [0.557.2](https://github.com/propeller-heads/tycho/compare/0.557.1...0.557.2) (2026-12-09)


### Bug Fixes

* **deps:** bump AWS SDK crates for RUSTSEC-2026-0661 ([1648e26](https://github.com/propeller-heads/tycho/commit/1648e26b8c4f08e5c4e44ca62fbd613c1cbf24ae))

## [0.557.1](https://github.com/propeller-heads/tycho/compare/0.557.0...0.557.1) (2026-12-09)


### Bug Fixes

* **execution:** declare an executor's deployment in its integration PR ([37dccc4](https://github.com/propeller-heads/tycho/commit/37dccc409be6aab96e56cfab282002b8abe5d7b7))

## [0.557.0](https://github.com/propeller-heads/tycho/compare/0.556.0...0.557.0) (2026-12-09)


### Features

* **baibai:** update BaiBai Base pAMM integration for v2.2 PropVaults ([3bf807d](https://github.com/propeller-heads/tycho/commit/3bf807d7230cf4c003e4871a688a34d20c512066))


### Bug Fixes

* **baibai:** price books at next block, check _CUSTOM_PRICER flag, and skip reverting pairs ([2271395](https://github.com/propeller-heads/tycho/commit/2271395ad8f058320c0a97959ab503ba8deb77bb))
* **tycho-execution:** update BaiBai v2.2 quoteFor gas and fork tests to block 64,740,000 ([b093b8d](https://github.com/propeller-heads/tycho/commit/b093b8dd09be9ea9d40944f741b3e5b05033299c))

## [0.556.0](https://github.com/propeller-heads/tycho/compare/0.555.1...0.556.0) (2026-12-09)


### Features

* **execution:** register the deployed ElFomoFi executors ([29c09a4](https://github.com/propeller-heads/tycho/commit/29c09a4fb2606fb697ccccc775131db00e12dfe3))

## [0.555.1](https://github.com/propeller-heads/tycho/compare/0.555.0...0.555.1) (2026-12-08)


### Bug Fixes

* **simulation:** pick the deepest revert or highest Ready block ([be1f46a](https://github.com/propeller-heads/tycho/commit/be1f46aa5aca719066b76739461fbfdcd88de282))
* **simulation:** take the update block from a Ready stream ([b671a5c](https://github.com/propeller-heads/tycho/commit/b671a5c961125926e7be689e82d523887bd2bd41))

## [0.555.0](https://github.com/propeller-heads/tycho/compare/0.554.0...0.555.0) (2026-12-08)


### Features

* **router-trades:** index arc and elysium trades ([6f48303](https://github.com/propeller-heads/tycho/commit/6f48303cbcc69ca180c0d76b5a1f72840c9ce570))
* **router-trades:** pin the arc and elysium pricing tokens ([ac862e4](https://github.com/propeller-heads/tycho/commit/ac862e4189b8e20da4940968992676870e86808f))


### Bug Fixes

* **client:** stop a full buffer from stalling the connection for 5 s ([8711793](https://github.com/propeller-heads/tycho/commit/871179387d0b47eb9711ee6000d1b8cf37b8e4f1))
* **router-trades:** name the arc executors missing from executors.sql ([a228f2a](https://github.com/propeller-heads/tycho/commit/a228f2af24c284f94940e8700dc785c195fe037c))

## [0.554.0](https://github.com/propeller-heads/tycho/compare/0.553.1...0.554.0) (2026-12-08)


### ⚠ BREAKING CHANGES

* **client:** to the public RPCClient trait: both methods change
return type, so code that iterated the result must choose between
into_components() and into_not_paused(). The crate's tests compile
again in the next commit.

Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>

### Features

* **client:** apply pauses the synchronizer skips while starting ([92acb6a](https://github.com/propeller-heads/tycho/commit/92acb6a4ce819187df209cf25aa9cfe88278dc97))
* **client:** return paused ids with protocol components ([c40b1fc](https://github.com/propeller-heads/tycho/commit/c40b1fcac20deeee300e9a8393052a355919aaad))
* **client:** skip paused components when fetching ones to track ([39a7245](https://github.com/propeller-heads/tycho/commit/39a72451b46acc359bce6f96ef9f5a3cda156d3b))
* **client:** stop and resume tracking on pause and unpause events ([cb27303](https://github.com/propeller-heads/tycho/commit/cb2730311b6df7ec79ee3009df2d10fbb64d0174))
* **indexer:** put admin pause events on outgoing block messages ([0efba08](https://github.com/propeller-heads/tycho/commit/0efba08e4078a05b4e8ed60f93021c255b46b4f0))
* **indexer:** read stored component TVL in the extractor gateway ([4677a80](https://github.com/propeller-heads/tycho/commit/4677a80320ae5cab82f40032217b740323228e10))
* **indexer:** send partial-block pause events to full-block clients ([524be14](https://github.com/propeller-heads/tycho/commit/524be1447c786a43f9c42f247e87ae56287054ba))


### Bug Fixes

* **client:** fetch again a component unpaused while its fetch ran ([c181a5a](https://github.com/propeller-heads/tycho/commit/c181a5a6da526a5f0949bc9c02c4021a5b773e0c))
* **client:** fetch snapshots of components unpaused on a quick restart ([5bb8875](https://github.com/propeller-heads/tycho/commit/5bb88752f70f77c7054edad3b80b2e933862b27a))
* **client:** keep pauses found while starting across failed attempts ([c870ffc](https://github.com/propeller-heads/tycho/commit/c870ffc8fc86b2131b9f1df07affbc3904639875))
* **client:** let pause events win over the server's pause answers ([963d878](https://github.com/propeller-heads/tycho/commit/963d878c85dcf3d95278c1f1ce8217d947b6c710))
* **client:** re-add components unpaused at startup under a TVL filter ([a91f9a5](https://github.com/propeller-heads/tycho/commit/a91f9a50a8f933df70b2c9001edf207773fc3997))


### Performance Improvements

* **indexer:** take the pause registry write lock only to drain events ([a173a93](https://github.com/propeller-heads/tycho/commit/a173a93ddb704679a097ba597b36011c10349e19))

## [0.553.1](https://github.com/propeller-heads/tycho/compare/0.553.0...0.553.1) (2026-12-08)


### Bug Fixes

* **client:** count consecutive failed reconnects only ([5ca855e](https://github.com/propeller-heads/tycho/commit/5ca855eecb18e904b8a698d93600dfde976a7464))
* **client:** mark streams far behind the tip stale, and warn ([f6bc8be](https://github.com/propeller-heads/tycho/commit/f6bc8beeced81e58af4e6fa5110fb182d53b823f))
* **client:** treat a stream restarting behind the tip as stale ([418edd8](https://github.com/propeller-heads/tycho/commit/418edd89c81792d6f2955a81639307c181754789))

## [0.553.0](https://github.com/propeller-heads/tycho/compare/0.552.2...0.553.0) (2026-12-07)


### Features

* **price-level-stream:** carry the Titan block on each ladder state ([6cb65ef](https://github.com/propeller-heads/tycho/commit/6cb65ef70f08f358f9b0270c16f3dc8cb7f780ed))

## [0.552.2](https://github.com/propeller-heads/tycho/compare/0.552.1...0.552.2) (2026-12-07)


### Bug Fixes

* **execution:** restore the Etherscan-API response parse ([4e12b9e](https://github.com/propeller-heads/tycho/commit/4e12b9ed433c344678ca23f86c7ccea995bfb05b))

## [0.552.1](https://github.com/propeller-heads/tycho/compare/0.552.0...0.552.1) (2026-12-07)


### Bug Fixes

* **claude:** drop the open-PR listing from tycho-review step 7 ([498ed5f](https://github.com/propeller-heads/tycho/commit/498ed5fb9706c019efab34fede996739780503ab))
* **deps:** bump serde_json to 1.0.157 for RUSTSEC advisories ([907ce48](https://github.com/propeller-heads/tycho/commit/907ce480df847abf9dbe4ab78b1dbd4da5b01bee))
* **release:** stop linking libpq into the macOS client binary ([44f705c](https://github.com/propeller-heads/tycho/commit/44f705c0e3df042a5e8ee8b1b858d5ad6cd6690f)), closes [#1346](https://github.com/propeller-heads/tycho/issues/1346)

## [0.552.0](https://github.com/propeller-heads/tycho/compare/0.551.2...0.552.0) (2026-12-07)


### Features

* **execution:** register the Kipseli executor on Base ([f92c190](https://github.com/propeller-heads/tycho/commit/f92c190f463ac668bca255617961f2add358157f))

## [0.551.2](https://github.com/propeller-heads/tycho/compare/0.551.1...0.551.2) (2026-12-04)


### Bug Fixes

* **simulation:** raise LunarBase gas estimate to 240k ([8d812bb](https://github.com/propeller-heads/tycho/commit/8d812bbdecee77a3d3de5d007483bbea15fe8a07))
* **simulation:** set LunarBase gas estimate to 150k ([d9e64d7](https://github.com/propeller-heads/tycho/commit/d9e64d7595e0f89333fada76c2013c044ec1f253))

## [0.551.1](https://github.com/propeller-heads/tycho/compare/0.551.0...0.551.1) (2026-12-04)


### Bug Fixes

* **price-level-stream:** register ElZorro's new address with measured gas ([36858a7](https://github.com/propeller-heads/tycho/commit/36858a7baf7dda58348cba9d3edf9dbb3888d954))

## [0.551.0](https://github.com/propeller-heads/tycho/compare/0.550.1...0.551.0) (2026-12-04)


### Features

* **execution:** cap ElFomoFi input at the book's limit ([cad221b](https://github.com/propeller-heads/tycho/commit/cad221b08830e9d65287a8f5b6856eb3d6ef0e0a))
* **execution:** execute ElFomoFi swaps ([bf5167e](https://github.com/propeller-heads/tycho/commit/bf5167eb674e2ee93021b3c377feff965e5ed8c6))
* **execution:** execute ElFomoFi through a fallback router ([468c8ec](https://github.com/propeller-heads/tycho/commit/468c8ece26991cdbe5863298585a66c7759a7f96))
* **execution:** let ElFomoFi swaps name their input limit ([fe0f3ea](https://github.com/propeller-heads/tycho/commit/fe0f3ea693cb404f838e77a72ed872219ee1deec))
* **execution:** use ElFomoFi partner id 299 ([ee29f42](https://github.com/propeller-heads/tycho/commit/ee29f42e5b04c559dc986c89ff0a96b48d58a6b4))
* **integration-test:** add the ElFomoFi pAMM venue ([082e0a2](https://github.com/propeller-heads/tycho/commit/082e0a2cec5d5724aae29c9c3d71fa4a49873a5f))
* **simulation:** publish ElFomoFi books for its fallback router ([82b4ca5](https://github.com/propeller-heads/tycho/commit/82b4ca5fc8811d8b6f46e9a51833d7f7218ca4e1))
* **simulation:** stream ElFomoFi books as pAMM states ([edff68c](https://github.com/propeller-heads/tycho/commit/edff68c8a746de4c7d56881df14e387ab0f81d82))


### Bug Fixes

* **execution:** drop the ElFomoFi slippage_bps encoder config ([0804ad9](https://github.com/propeller-heads/tycho/commit/0804ad926f27f50179f648d2dc465edebfdc90b5))
* **simulation:** charge ElFomoFi swaps on Base their current gas ([45fc538](https://github.com/propeller-heads/tycho/commit/45fc538e554ef727bf64ce639fc2dcfe8379922f))
* **simulation:** ElFomoFi review follow-ups ([f6cdf14](https://github.com/propeller-heads/tycho/commit/f6cdf14ea9e4f3c98fe5a87992aff5595e023945))
* **simulation:** raise ElFomoFi gas to its current cost on Base and Robinhood ([a96e8b6](https://github.com/propeller-heads/tycho/commit/a96e8b6d9a0b1b44fcfbcac66402d4c515f93195))
* **simulation:** use up an ElFomoFi direction once its output is paid ([b15bb4d](https://github.com/propeller-heads/tycho/commit/b15bb4db8a8ba0aa3a1c4019910a1432fa821d49))

## [0.550.1](https://github.com/propeller-heads/tycho/compare/0.550.0...0.550.1) (2026-12-04)


### Bug Fixes

* **test runner:** price each ladder direction as the trade it tests ([7b68506](https://github.com/propeller-heads/tycho/commit/7b6850666930867ad62365010c63263aa24d438e))

## [0.550.0](https://github.com/propeller-heads/tycho/compare/0.549.0...0.550.0) (2026-12-03)


### ⚠ BREAKING CHANGES

* **tycho-simulation:** code that makes `AfterSwapParameters` with a struct literal must set
`pool_after_swap`. A handler that does not read the pool can use `PoolAfterSwap::default()`.

### Features

* **common:** add the admin pause request and response DTOs ([0ec6776](https://github.com/propeller-heads/tycho/commit/0ec6776bcdf1e7c223374d523b708cab96f07497))
* **execution:** let a caller set a solution's min_amount_out ([038602c](https://github.com/propeller-heads/tycho/commit/038602ccc1a2e708303ee6bd7fcb1d316e7ecfb3))
* **indexer:** answer admin requests to pause and unpause components ([f014a1a](https://github.com/propeller-heads/tycho/commit/f014a1a0a1363a510b4f3fcc10603c2712605647))
* **indexer:** serve the admin pause endpoints from the indexer ([669035f](https://github.com/propeller-heads/tycho/commit/669035f7c0ea66050171ede440b0eb9ef0ea2831))
* **storage:** look up the protocol system of components ([2c661fa](https://github.com/propeller-heads/tycho/commit/2c661fac3e5d7f97523dbbc54645312b23f7f3c0))
* **storage:** unpause only the pauses of one protocol system ([dbbdd0f](https://github.com/propeller-heads/tycho/commit/dbbdd0fac486b01d295dea91c58b25e8b52f6883))
* **tycho-simulation:** add types for the V4 pool after a swap ([e342272](https://github.com/propeller-heads/tycho/commit/e342272de2f0218cd3e98fdfd1babfaa00ab71d3))
* **tycho-simulation:** carry the post-swap pool in AfterSwapParameters ([3c51e16](https://github.com/propeller-heads/tycho/commit/3c51e160c81ba803dbef219af60306645dc3e159))


### Bug Fixes

* **tycho-simulation:** give the hook handler the V4 pool after the swap ([6447f82](https://github.com/propeller-heads/tycho/commit/6447f82fa50e038bf40fd674facd526e4928efdd))
* **tycho-simulation:** keep InvalidInput when afterSwap refuses a swap ([229589a](https://github.com/propeller-heads/tycho/commit/229589aa79880894d2db6184098feba501099792))
* **tycho-simulation:** record the fees that a V4 swap accrues ([c0c6966](https://github.com/propeller-heads/tycho/commit/c0c6966b24a8c6d47cccbd77fdf9eaf84027d40e))
* **tycho-simulation:** run generic V4 afterSwap on the post-swap price ([3032fd1](https://github.com/propeller-heads/tycho/commit/3032fd12f118f36ae2e20a607c82ed86af969c6a))
* **tycho-simulation:** write the swap fee state before generic afterSwap ([54989c8](https://github.com/propeller-heads/tycho/commit/54989c8f3f27760ceafd91976ad25b7af848cdf4))

## [0.549.0](https://github.com/propeller-heads/tycho/compare/0.548.1...0.549.0) (2026-12-03)


### Features

* **execution:** enable Slipstreams fallbacks where the forks run ([809001e](https://github.com/propeller-heads/tycho/commit/809001e4a30c077ad04b71d3f3c2e4661d8cf857))
* **execution:** list the redeployed fallback executors ([f0ac2fd](https://github.com/propeller-heads/tycho/commit/f0ac2fd4465ada3ec3912b6973583a6d86831bcd))
* **execution:** list the Uniswap V3 fallback forks explicitly ([5664036](https://github.com/propeller-heads/tycho/commit/56640360b1cc7ee3f9e852af6e0bc5138f8c104c))
* **execution:** quote Slipstreams fallbacks by simulation ([d90e5c3](https://github.com/propeller-heads/tycho/commit/d90e5c390d9b6df3c0b8d2e9a21a69300b8d498c))
* **execution:** register the redeployed fallback routers and executors ([782765f](https://github.com/propeller-heads/tycho/commit/782765fb08a7861781179f9228003a4b8f047a5f))
* **execution:** simulate a fallback the static quoter cannot price ([0bdfeaa](https://github.com/propeller-heads/tycho/commit/0bdfeaa490900e248c4e7054219b051055f3ab73))


### Bug Fixes

* point Base fallback references at the redeployed routers ([4b33638](https://github.com/propeller-heads/tycho/commit/4b336382ed9fb9ffcbd28993eed86d1c67e4e587))


### Reverts

* Revert "feat(execution): simulate a fallback the static quoter cannot price" ([637b1dd](https://github.com/propeller-heads/tycho/commit/637b1dd6392666586e82a7a8ad8250d141b934ba))

## [0.548.1](https://github.com/propeller-heads/tycho/compare/0.548.0...0.548.1) (2026-12-02)


### Performance Improvements

* **tycho-simulation:** add zero-alloc query_supply_to_price and pre-sqrt CLMM fast reject ([e7cca28](https://github.com/propeller-heads/tycho/commit/e7cca28ba8df3a1eaca0b5c297ba3eb15e592c89))
* **tycho-simulation:** use SwapStepCache for price-limited CLMM swaps ([81c3021](https://github.com/propeller-heads/tycho/commit/81c302157e75319bb7d828a0f7a720af9cfb6a90))

## [0.548.0](https://github.com/propeller-heads/tycho/compare/0.547.0...0.548.0) (2026-12-02)


### Features

* **price-level-stream:** serve venue 0xc72f21e1 as Jolt ([2b76787](https://github.com/propeller-heads/tycho/commit/2b76787ababc3a66595e640b00945b9a42187acb))
* **price-level-stream:** serve Wilbrr as a named venue ([5289599](https://github.com/propeller-heads/tycho/commit/528959946070660400248dfcd2ad86b8495f0849))


### Bug Fixes

* **integration-test:** count Wilbrr's InactivePair reverts as stale quotes ([8b37304](https://github.com/propeller-heads/tycho/commit/8b37304f87a687ba828ce6fe342e97773f8115d8))
* **price-level-stream:** register Wilbrr's new address with measured gas ([cff37cc](https://github.com/propeller-heads/tycho/commit/cff37cc3846e3ca3b75dbdcc53622bc5b5a42c90))

## [0.547.0](https://github.com/propeller-heads/tycho/compare/0.546.4...0.547.0) (2026-12-01)


### Features

* **execution:** execute swaps on Hanji orderbooks ([4568bca](https://github.com/propeller-heads/tycho/commit/4568bca3dcc086bb8f18c61cd90ef899f506ba0a))
* **hanji:** check each market's fills against its book once a minute ([1de3dfc](https://github.com/propeller-heads/tycho/commit/1de3dfcdf54281db764bb6b6f3f02975d0299586))
* **hanji:** pin the LPManager and quoters, batch slot reads ([f96f410](https://github.com/propeller-heads/tycho/commit/f96f41099011c146386a1dd8885a6e55b4dfa9f2))
* **hanji:** rename the protocol system to pamm:hanji ([26760d0](https://github.com/propeller-heads/tycho/commit/26760d03b059fc1705974810e744f1ef50f62cc7))
* **hanji:** withhold markets whose implementation is not pinned ([855f60c](https://github.com/propeller-heads/tycho/commit/855f60cf57e48a9e507195a94a24020fe3b1f8c7))
* **integration-test:** run the Hanji feed and document it for solvers ([9edd8cb](https://github.com/propeller-heads/tycho/commit/9edd8cb3a3d7982cb9bbe05de790a5184a404290))
* **simulation:** add Hanji orderbook feed on Base ([ba3bced](https://github.com/propeller-heads/tycho/commit/ba3bced2bbbcb7b9fb20d626cc6e8f7fb59c8a34))


### Bug Fixes

* **execution:** charge Hanji legs no input transfer ([bbe43f7](https://github.com/propeller-heads/tycho/commit/bbe43f78f723a1b2ffdeb7b8729e6160583a5ca1))
* **hanji:** measure read lag from before the call, check the chain first ([5527b8d](https://github.com/propeller-heads/tycho/commit/5527b8d5fdb97b331c5db5c4c7a3a507b963666b))
* **hanji:** sample the clock after wiring resolution, just before the read ([dcdd02e](https://github.com/propeller-heads/tycho/commit/dcdd02e91a81c2ca5cfc146ae62830b6a8c38f34))
* **simulation:** answer Hanji price queries in closed form ([2a99e3b](https://github.com/propeller-heads/tycho/commit/2a99e3b44b802855bf1e6c2f1df84a442aab3829))
* **simulation:** key Hanji's per-level gas by market ([f1c2685](https://github.com/propeller-heads/tycho/commit/f1c26851552e64c3cf68e64a7b0573cc6679756e))
* **simulation:** model Hanji gas after the quoter's refund ([d41d805](https://github.com/propeller-heads/tycho/commit/d41d8058db5f0b2228025c4261917782b8d9bc26))
* **simulation:** refresh the Hanji market list in the background ([f5d4a2d](https://github.com/propeller-heads/tycho/commit/f5d4a2d5b1c3d93cf4716967a1f366ae09b7d16e))

## [0.546.4](https://github.com/propeller-heads/tycho/compare/0.546.3...0.546.4) (2026-12-01)


### Bug Fixes

* **erc4626:** estimate swap gas per vault ([4faade7](https://github.com/propeller-heads/tycho/commit/4faade713108505e98dfda7c7436080fe5161e9e))
* **erc4626:** read the redeem limit from maxRedeem ([602d7ae](https://github.com/propeller-heads/tycho/commit/602d7ae0be1d91638c0f4b4910eb18e50f8c02fb))
* **erc4626:** refuse quotes above maxDeposit and maxRedeem ([ac5c498](https://github.com/propeller-heads/tycho/commit/ac5c49809bd52e0422e1dc0bbaaa90410f637b37))

## [0.546.3](https://github.com/propeller-heads/tycho/compare/0.546.2...0.546.3) (2026-12-01)


### Bug Fixes

* **integration-test:** count venue-wrapped StaleUpdate as stale quotes ([033bb43](https://github.com/propeller-heads/tycho/commit/033bb43d07ece6d573c98485b7b1288bf8407672))
* **price-level-stream:** register venue 0xc72f21e1 with measured gas ([841a272](https://github.com/propeller-heads/tycho/commit/841a272512685523f85bf498894a980626532891))

## [0.546.2](https://github.com/propeller-heads/tycho/compare/0.546.1...0.546.2) (2026-12-01)


### Bug Fixes

* **tycho-test:** keep test swaps' minAmountOut at least 1 wei ([0e945ca](https://github.com/propeller-heads/tycho/commit/0e945cae400cbc8f204dbf02f2c6d1fb31e75064))

## [0.546.1](https://github.com/propeller-heads/tycho/compare/0.546.0...0.546.1) (2026-12-01)


### Bug Fixes

* **liquorice:** estimate settlement gas at 700k ([53b13ae](https://github.com/propeller-heads/tycho/commit/53b13ae2865cc4bfd3d58e02852c91d262951de6))

## [0.546.0](https://github.com/propeller-heads/tycho/compare/0.545.1...0.546.0) (2026-11-30)


### Features

* **execution:** add KipseliExecutor for Kipseli PropAMM ([a9c2a37](https://github.com/propeller-heads/tycho/commit/a9c2a371142b341d4204e7a011e2725a182f0cab))


### Bug Fixes

* **execution:** keep pamm:kipseli as Kipseli's protocol system ([52491c5](https://github.com/propeller-heads/tycho/commit/52491c53a9305dd630890bde9228138f74b5a390))
* **execution:** keep the default registry building with KipseliExecutor ([0fb47ff](https://github.com/propeller-heads/tycho/commit/0fb47ffc78fc87f52f7dad76edcb7e7bc1f7c0a3))

## [0.545.1](https://github.com/propeller-heads/tycho/compare/0.545.0...0.545.1) (2026-11-30)


### Bug Fixes

* **tycho-simulation:** quote nothing on a paused Fluid pool ([9d6e850](https://github.com/propeller-heads/tycho/commit/9d6e85090bb0972aef030916bab80f73142b5383))
* **tycho-simulation:** report a paused Fluid pool as a recoverable error ([2be3296](https://github.com/propeller-heads/tycho/commit/2be329680e3e3b0d0cd8ec9ab3fdea76ba324ef0))
* **tycho-simulation:** report a paused Montra pool as a recoverable error ([0c24823](https://github.com/propeller-heads/tycho/commit/0c248235972a945e73c97eb7515a6ab400720799))

## [0.545.0](https://github.com/propeller-heads/tycho/compare/0.544.2...0.545.0) (2026-11-30)


### Features

* biguint_to_uint converts to any Uint width and refuses wider values ([6570bdf](https://github.com/propeller-heads/tycho/commit/6570bdf64da9cba39324713323738a5ec2602317))
* property tests of protocol states ([7cab6ae](https://github.com/propeller-heads/tycho/commit/7cab6ae56e07f05b698120b8de7f7008f8e97baf))


### Bug Fixes

* reserve spot prices error on empty or unrepresentable prices ([581a36b](https://github.com/propeller-heads/tycho/commit/581a36b8b9de3ea0791418956f184b8318217696))
* Uniswap V2 state models the pair's uint112 reserve bound ([65c4888](https://github.com/propeller-heads/tycho/commit/65c4888794d4aae3231ea6331d242ed17f71f84f))
* Uniswap V2 state refuses amounts that buy no output ([c046860](https://github.com/propeller-heads/tycho/commit/c04686084bbb12c83ad1cd78b32a1025db729769))

## [0.544.2](https://github.com/propeller-heads/tycho/compare/0.544.1...0.544.2) (2026-11-27)


### Bug Fixes

* **tycho-simulation:** block the Fluid ETH/USDC pool with paused swaps ([7edfcd6](https://github.com/propeller-heads/tycho/commit/7edfcd60037fbe31deb4abc9af86a1564eb7e1f4))

## [0.544.1](https://github.com/propeller-heads/tycho/compare/0.544.0...0.544.1) (2026-11-27)


### Bug Fixes

* **curve:** estimate NG crypto swaps and grants at their measured gas ([45ccde1](https://github.com/propeller-heads/tycho/commit/45ccde18ae0b9833b7c7f937faf3f4f69ca1103c))
* **tycho-test:** retry on "block 0x<n> not found" node errors ([97b7fa5](https://github.com/propeller-heads/tycho/commit/97b7fa5b08c812b25a07456e41898905a31d6099))

## [0.544.0](https://github.com/propeller-heads/tycho/compare/0.543.0...0.544.0) (2026-11-27)


### Features

* **execution:** budget the fallback quote gas by protocol ([3c9e267](https://github.com/propeller-heads/tycho/commit/3c9e26735dc824bee05f2320140b4d3cf98cf52f))
* **execution:** charge BaiBai's fallback quote by protocol ([16b1c7b](https://github.com/propeller-heads/tycho/commit/16b1c7bea7ce9e4c888f046b276d6df7db1d56c8))


### Bug Fixes

* **execution:** budget fallback quotes at their typical cost ([1a583e5](https://github.com/propeller-heads/tycho/commit/1a583e5ecbe67dba9903e1832bdf8f90ef667f9e))
* **execution:** budget fallback quotes from executed transactions ([9047471](https://github.com/propeller-heads/tycho/commit/9047471f4e0ee592cf13d7306c33074ec7dd8a27))
* **execution:** cover the live Uniswap V3 fallback quote cost ([8f24f99](https://github.com/propeller-heads/tycho/commit/8f24f9972c9a86b6c883e7f136141ae489aca201))

## [0.543.0](https://github.com/propeller-heads/tycho/compare/0.542.1...0.543.0) (2026-11-26)


### Features

* **ethereum-uniswap-v4-with-hooks:** index Ascend launchpad pools on Elysium ([ee6359e](https://github.com/propeller-heads/tycho/commit/ee6359ecd64d1c3bc7efe99bd6ffd4d98f2c89ce))
* integrate Montra on Elysium as uniswap_v4_hooks ([c19af7b](https://github.com/propeller-heads/tycho/commit/c19af7bd000562c516d529453b7fb7d5ce38d800))
* **simulation:** add spot fee, input bound and outcome hooks to HookHandler ([17e949d](https://github.com/propeller-heads/tycho/commit/17e949d89ae092b97ce1d647a93ccb8cf18d0b8e))
* **simulation:** default HookHandler's spot_price and get_amount_ranges ([3cbab7f](https://github.com/propeller-heads/tycho/commit/3cbab7f56848aa78a5eb1c70d837570e16c49a91))
* **simulation:** let a hook opt into swaps from an empty tick range ([00df5e8](https://github.com/propeller-heads/tycho/commit/00df5e85bf82975a8131e2aad2a183194a87b1c2))
* **tycho-simulation:** simulate the Ascend launchpad hook on Elysium ([a89d749](https://github.com/propeller-heads/tycho/commit/a89d749a54b2bcf2e18a2fed3f0e946e1d251773))


### Bug Fixes

* **ethereum-uniswap-v4-with-hooks:** refuse the zero address in hook lists ([eb8925c](https://github.com/propeller-heads/tycho/commit/eb8925c090e4422e82ec8ea8670522b860e414ab))
* **simulation:** classify check_swap_outcome errors like hook call errors ([620d4de](https://github.com/propeller-heads/tycho/commit/620d4de442fcaafaf8caf027e1e1c9f145ec5de2))
* **simulation:** pass hook after_swap refusals through as InvalidInput ([1474c93](https://github.com/propeller-heads/tycho/commit/1474c93a3f4482a1abc54f012a39dd7eb93ab962))
* **tycho-simulation:** charge the whole-input route only for Ascend fills ([4e43f23](https://github.com/propeller-heads/tycho/commit/4e43f23e07d1c9d91894085f40918a620ebad343))
* **tycho-simulation:** close the Ascend review nits, pin the shared handler_after_swap path ([39357e6](https://github.com/propeller-heads/tycho/commit/39357e6f82cea95f62e46f61dbb59d5c1404f045))
* **tycho-simulation:** close the Ascend round-4 findings, cover fees 0 and 1 ([0ad8215](https://github.com/propeller-heads/tycho/commit/0ad8215db0ded5a9ba82dc6d4f9f5453150d17a3))
* **tycho-simulation:** close the Ascend round-5 findings, charge the route around a whole-input fill ([9fb6986](https://github.com/propeller-heads/tycho/commit/9fb69868855213d347caf5607c2328e460adeb64))
* **tycho-simulation:** measure the Ascend hook's gas and pin its limits over random states ([5051366](https://github.com/propeller-heads/tycho/commit/50513667e87f4df9b06c8c1e8ce68bdaf75d926c))
* **tycho-simulation:** price Ascend whole-input fills and same-second swaps as traced ([2aa921a](https://github.com/propeller-heads/tycho/commit/2aa921ae2e73a14bc80fdb9dd7a29bd9ee410032))
* **tycho-simulation:** refuse the Ascend spot price with its quotes, close review nits ([c71a6ea](https://github.com/propeller-heads/tycho/commit/c71a6ead04e2e2974474e5447665dec1ec9dbb3d))

## [0.542.1](https://github.com/propeller-heads/tycho/compare/0.542.0...0.542.1) (2026-11-26)


### Bug Fixes

* **ci:** drop config-less entries from the substreams matrix ([e894ba6](https://github.com/propeller-heads/tycho/commit/e894ba623c54ba6ca5e1a82996cacbce3042676c))
* **ci:** run the protocols the substreams integration matrix claims to test ([132eac7](https://github.com/propeller-heads/tycho/commit/132eac7ac24dd3c06be660dc95bc355a01cad556))
* **testing:** fail when a run tests nothing ([ba97848](https://github.com/propeller-heads/tycho/commit/ba978486f325914dd537959dce7a2b70e9aaec4d))
* **testing:** let indexer errors through the default log filter ([6951d32](https://github.com/propeller-heads/tycho/commit/6951d323352e56f772fd6cb0ff4d01a9e45b36e7))

## [0.542.0](https://github.com/propeller-heads/tycho/compare/0.541.0...0.542.0) (2026-11-26)


### Features

* **baibai:** rename the protocol system to pamm:baibai ([836a8c0](https://github.com/propeller-heads/tycho/commit/836a8c0ae73ba1f38182880a0ffc9488577fe5e7))
* **execution:** execute BaiBai through a fallback router ([45c9166](https://github.com/propeller-heads/tycho/commit/45c9166d1873c70d344e475a5a62a8564e4ed558))
* **simulation:** price BaiBai books for the fallback router ([b0ed53d](https://github.com/propeller-heads/tycho/commit/b0ed53d139eea7fe60a498220aa9486488fdd557))


### Bug Fixes

* **execution:** net BaiBai quoteFor gas of the warm entrypoint ([be983fc](https://github.com/propeller-heads/tycho/commit/be983fcc0c1c7b6adf22f043c462bc912db764f3))
* **execution:** restore pancakeswap_infinity_cl in the Base deploy list ([8385ba2](https://github.com/propeller-heads/tycho/commit/8385ba2c08c42553a2233dc5542b1fc991e9f10c))
* **execution:** return input BaiBai does not pull to the caller ([bb77313](https://github.com/propeller-heads/tycho/commit/bb77313d3a6d1d47de1155a61e40f2b15e2822a3))

## [0.541.0](https://github.com/propeller-heads/tycho/compare/0.540.1...0.541.0) (2026-11-26)


### Features

* **execution:** list the grant-capable Curve executor on Ethereum ([a25beb5](https://github.com/propeller-heads/tycho/commit/a25beb5862c45de16832e32b770875b025c81965))


### Bug Fixes

* **execution:** remove conflict markers from calldata fixture ([82f02e1](https://github.com/propeller-heads/tycho/commit/82f02e1cefddfdc0839a094f553d90a9a362bc61))

## [0.540.1](https://github.com/propeller-heads/tycho/compare/0.540.0...0.540.1) (2026-11-25)


### Bug Fixes

* **tycho-simulation:** skip feed rounds that carry no block ([f6d7432](https://github.com/propeller-heads/tycho/commit/f6d743258757522717ad95e544232e1b595bd289))

## [0.540.0](https://github.com/propeller-heads/tycho/compare/0.539.0...0.540.0) (2026-11-24)


### Features

* Curve exclusive pool support ([ab1b5ed](https://github.com/propeller-heads/tycho/commit/ab1b5ed80af05ef2b86b7721ab3d5ef9b97ed4e9))

## [0.539.0](https://github.com/propeller-heads/tycho/compare/0.538.0...0.539.0) (2026-11-24)


### Features

* **curve:** expose the pool policy and its grant terms ([2f32d6a](https://github.com/propeller-heads/tycho/commit/2f32d6a9cf2140f95be7aca5c186c622197752d2))

## [0.538.0](https://github.com/propeller-heads/tycho/compare/0.537.3...0.538.0) (2026-11-23)


### Features

* add a readiness endpoint that waits until a follower reaches the chain head ([443bd47](https://github.com/propeller-heads/tycho/commit/443bd470eb497b56d1783b7b23f1d0ced6aa7c6e))
* add storage primitives for a leader and its followers ([70062ab](https://github.com/propeller-heads/tycho/commit/70062ab7c939c2f7752dcdee4df0e9fcd6c96609))
* catch the entity cache up every hour for systems a follower waits on ([96356c1](https://github.com/propeller-heads/tycho/commit/96356c17fd8fbbb56bfb0d24794b244599f4a6f5))
* catch the entity cache up from the database before an extractor build ([2baf495](https://github.com/propeller-heads/tycho/commit/2baf49518f63ecc65a4f9717cf29d60a9e18a08f))
* close the HTTP connections of a stopping indexer ([f186e38](https://github.com/propeller-heads/tycho/commit/f186e38a2765affc58efc01e4b70f7964a005ca1))
* commit the final blocks of a leader before its extractors stop ([c85c4a0](https://github.com/propeller-heads/tycho/commit/c85c4a00839162773c5784c25bf134f51921b8a9))
* elect one database writer among indexer processes ([084a8c3](https://github.com/propeller-heads/tycho/commit/084a8c38157ada9d40596e95967ae60afe983e57))
* fence database writes with a writer epoch ([3003036](https://github.com/propeller-heads/tycho/commit/30030361335f2a8d6b9fccfc1c610573410df7ff))
* hand over to the follower at once when the indexer shuts down ([15edc42](https://github.com/propeller-heads/tycho/commit/15edc4276edb98b015ceede5981de40aa726fcb3))
* let extractors follow a leader and take over its commits ([73baaca](https://github.com/propeller-heads/tycho/commit/73baaca5de482696d61e7947628f4236811db948))
* measure the duration of the leader lock check ([c2bbfc2](https://github.com/propeller-heads/tycho/commit/c2bbfc27df310d1c03bbd4f759fb63272cf42a11))
* open no stream on a follower while the leader syncs history ([f17c56e](https://github.com/propeller-heads/tycho/commit/f17c56ed0fd389e1398c37ad92643f7c8c1e3ab8))
* restart DCI extractors from the database cursor to take over ([ccb15c8](https://github.com/propeller-heads/tycho/commit/ccb15c8b887bb474ddd5a52dac1eef51c4f2f3ee))
* run head commits before backfill commits ([9178261](https://github.com/propeller-heads/tycho/commit/9178261aef04fc921b6b68b06feb9c37e8ebdb6a))


### Bug Fixes

* bound how long Postgres keeps a session that waits for a dead peer ([314b875](https://github.com/propeller-heads/tycho/commit/314b8754170d601aceedcfe6d3a5d43fcd9bce67))
* keep the hook orchestrator span out of other tasks ([15d350a](https://github.com/propeller-heads/tycho/commit/15d350adaa817b6146cd2b71dd25e5cc10d68b24))
* keep the last traded time of tokens current on a follower ([68a8eaf](https://github.com/propeller-heads/tycho/commit/68a8eaf5d563e116fb9e873a25b9a9ae2de2ac0a))
* let the shutdown finish before the indexer process exits ([82b53ae](https://github.com/propeller-heads/tycho/commit/82b53aee0baaafacac752efb27c2f9e6dc7a9cbf))
* read the extractor cursor before the DCI plugin loads its state ([2b547f5](https://github.com/propeller-heads/tycho/commit/2b547f5ec6a72e2e2172fbdc8d72b4a80a33a813))
* read the writer role before the extractor reads its cursor ([2cb4748](https://github.com/propeller-heads/tycho/commit/2cb47480960bed8325c2bbcc8f8094bc312fddf1))
* release the leader lock before the extractor state is freed ([f0da6cf](https://github.com/propeller-heads/tycho/commit/f0da6cf531839a09d59ebd61a7b689d5ff79f960))
* resume each extractor from the cursor in the entity cache snapshot ([764d899](https://github.com/propeller-heads/tycho/commit/764d89955e12b3f772a6276548ced5bda8abe393))
* run database migrations under an advisory lock ([40f7150](https://github.com/propeller-heads/tycho/commit/40f71503d9e1c541b7a72995859cc024f14fdd60))
* stop the server before the indexer exits at shutdown ([5432737](https://github.com/propeller-heads/tycho/commit/5432737020913ed0934587c74e2aa170e1ed1dcc))


### Performance Improvements

* read catch-up value rows through the modify_tx index ([ad98ed5](https://github.com/propeller-heads/tycho/commit/ad98ed5312d7aa61eb00f1e870e9fcf18fd12836))
* read the accounts of a catch-up by a list of ids ([9451a06](https://github.com/propeller-heads/tycho/commit/9451a06a8ad53a51c3c7b7aa5771b4bbe6d02c51))
* run entity cache catch-ups of different systems in parallel ([a9a572d](https://github.com/propeller-heads/tycho/commit/a9a572db018741b12b9c2f9b7af90b15bba77ca7))

## [0.537.3](https://github.com/propeller-heads/tycho/compare/0.537.2...0.537.3) (2026-11-23)


### Bug Fixes

* **client:** use the fast-chain timing for Base ([816087c](https://github.com/propeller-heads/tycho/commit/816087c9343b39b7f34d7f066a6ec240c7459bcf))
* **common:** set the Base block time to 1 s ([d302a18](https://github.com/propeller-heads/tycho/commit/d302a1817d829f0ed975789f697d788274d415b6))
* **indexer:** saturate the sync-progress block counts ([9fac7e5](https://github.com/propeller-heads/tycho/commit/9fac7e5490a54ab0dc3f06ec53e079067a4191a3))

## [0.537.2](https://github.com/propeller-heads/tycho/compare/0.537.1...0.537.2) (2026-11-23)


### Bug Fixes

* **indexer:** send full blocks to partial subscriptions on extractors without partial blocks ([8ee91a0](https://github.com/propeller-heads/tycho/commit/8ee91a0f549baa8904ce2664792653e5dc5bf937))

## [0.537.1](https://github.com/propeller-heads/tycho/compare/0.537.0...0.537.1) (2026-11-23)


### Bug Fixes

* **execution:** record the 16 November redeploy in the router registry ([0c23087](https://github.com/propeller-heads/tycho/commit/0c2308743ff784992d8f45335e991853d8f9cf85))

## [0.537.0](https://github.com/propeller-heads/tycho/compare/0.536.0...0.537.0) (2026-11-23)


### Features

* **curve:** index the policy and grant terms of Twocrypto pools ([82fc2bc](https://github.com/propeller-heads/tycho/commit/82fc2bc2adf7eb779cb8971060591859b60adf71))


### Bug Fixes

* **curve:** price an exclusive view with a grant when its policy revives ([f0d32ea](https://github.com/propeller-heads/tycho/commit/f0d32eae0724b31aed1a573bc03fa3b1fca5a45e))
* initialize the uniswap_v4_hooks DCI base indexer one time ([dde748c](https://github.com/propeller-heads/tycho/commit/dde748c20192ed78d765c6e2c760b64c9a0357bf))
* **simulation:** deny two price level venues every swap reverts on ([9723c50](https://github.com/propeller-heads/tycho/commit/9723c500336f5da4389cffe1da93f21a752500da))

## [0.536.0](https://github.com/propeller-heads/tycho/compare/0.535.1...0.536.0) (2026-11-23)


### Features

* **simulation:** route native IPropAMM venues through the fallback router ([98629e2](https://github.com/propeller-heads/tycho/commit/98629e271633072cf4e830693b50462a301e5880))


### Bug Fixes

* **simulation:** reject an unregistered via_fallback_router venue ([1e2e357](https://github.com/propeller-heads/tycho/commit/1e2e357fedae71110a8fb5d28e844bb015951552))
* **tycho-test:** write the router overrides to the slots the paused vault moved ([6b9eb27](https://github.com/propeller-heads/tycho/commit/6b9eb27658d5240119b48a487763bc9824688c40))

## [0.535.1](https://github.com/propeller-heads/tycho/compare/0.535.0...0.535.1) (2026-11-23)


### Bug Fixes

* **deps:** clear the url and cookie cargo audit advisories ([a635f2f](https://github.com/propeller-heads/tycho/commit/a635f2f7b3f4af4d9bf2b16ff2c371baa2b1c249))

## [0.535.0](https://github.com/propeller-heads/tycho/compare/0.534.0...0.535.0) (2026-11-21)


### Features

* **execution:** register the Euclid executor on Ethereum ([e115102](https://github.com/propeller-heads/tycho/commit/e11510281daae5e7b788f558d421433cecb3600d))

## [0.534.0](https://github.com/propeller-heads/tycho/compare/0.533.0...0.534.0) (2026-11-21)


### Features

* **tycho-test:** drop oracle_overwrites from the next-block simulation ([7800d43](https://github.com/propeller-heads/tycho/commit/7800d433fa3311d30e002f6e06fbbce752392ec8))
* **tycho-test:** drop oracle_overwrites, narrow the account merge ([6828d6d](https://github.com/propeller-heads/tycho/commit/6828d6d6544c73961714d158840f73a770f8349a)), closes [#1673](https://github.com/propeller-heads/tycho/issues/1673) [#1673](https://github.com/propeller-heads/tycho/issues/1673)


### Bug Fixes

* **tycho-test:** fail a simulation whose account overwrites are unsupported ([6f60970](https://github.com/propeller-heads/tycho/commit/6f60970e9e341a1807cb7a036c36a4e2e6afc411))
* **tycho-test:** warn on unsupported account overwrite fields ([e54fc90](https://github.com/propeller-heads/tycho/commit/e54fc906a9a71415d23aad46fc54cbe083c3800a))

## [0.533.0](https://github.com/propeller-heads/tycho/compare/0.532.2...0.533.0) (2026-11-20)


### Features

* **ekubo-v3:** add an Elysium manifest ([34aa299](https://github.com/propeller-heads/tycho/commit/34aa29957e1ce8e1c188266d7e5132248ccc548a))

## [0.532.2](https://github.com/propeller-heads/tycho/compare/0.532.1...0.532.2) (2026-11-20)


### Bug Fixes

* **simulation:** price the bin a Metric order ends in along its curve ([a90cca0](https://github.com/propeller-heads/tycho/commit/a90cca01a9cea9dc521e15942b91521b864d16f0))
* **simulation:** price the bin a Metric order ends in along its curve ([c7f45a0](https://github.com/propeller-heads/tycho/commit/c7f45a09fd258f09b7579415d66865768b7fba34))
* **simulation:** treat a zero Metric ask price as no quote ([176329b](https://github.com/propeller-heads/tycho/commit/176329b8c1df0e197dcf4fd79f9dc0636a063d43))

## [0.532.1](https://github.com/propeller-heads/tycho/compare/0.532.0...0.532.1) (2026-11-19)


### Bug Fixes

* **simulation:** list the FermiSwap router once in the Titan aliases ([cb192aa](https://github.com/propeller-heads/tycho/commit/cb192aaa4c80b75b2f822ed6260f765e1f26e5cf))
* **simulation:** measure the FermiSwap gas on completed swaps only ([ced7df1](https://github.com/propeller-heads/tycho/commit/ced7df1792bff6bde349de0c0d31c36480fdc056))
* **simulation:** serve the new FermiSwap router as fermiswap ([2ed1859](https://github.com/propeller-heads/tycho/commit/2ed1859e704e8716aed6c56307200651ce42e863))

## [0.532.0](https://github.com/propeller-heads/tycho/compare/0.531.0...0.532.0) (2026-11-19)


### Features

* **execution:** configure the subsidy payers for the new executors ([68cfceb](https://github.com/propeller-heads/tycho/commit/68cfcebf63cb95810e39b4b010d0dd8b3a50c853))
* **execution:** deploy the subsidizing executors with the new payers ([c172208](https://github.com/propeller-heads/tycho/commit/c17220812379b03d2199b128ab695c42cd2f1f80))
* **execution:** let the subsidy payer follow a router redeploy ([81d629d](https://github.com/propeller-heads/tycho/commit/81d629da3bf28b7c91e938ce4bb2ded9def3c208))
* **execution:** list the redeployed subsidizing executors ([2d24303](https://github.com/propeller-heads/tycho/commit/2d243032f1af1fab1ab0b17e2959b8d70e0c47bd))
* **execution:** redeploy the subsidy payers for the new routers ([86c021b](https://github.com/propeller-heads/tycho/commit/86c021b4cb425410eba32fb38c4939e293c2eb94))
* **router-trades:** refresh the vault balance snapshot from the pricer ([3b85fa6](https://github.com/propeller-heads/tycho/commit/3b85fa6cfcefa18fc98b6905e7fcaccffa2fc17f))
* **router-trades:** store vault balances in a snapshot table ([cf11cd7](https://github.com/propeller-heads/tycho/commit/cf11cd7de6b5883c208042d42d228f41a6d01ec4))


### Performance Improvements

* **router-trades:** read the vault panels from the balance snapshot ([87488a5](https://github.com/propeller-heads/tycho/commit/87488a50c8709d24c5009d79699fa9b6dedf37f2))

## [0.531.0](https://github.com/propeller-heads/tycho/compare/0.530.1...0.531.0) (2026-11-19)


### Features

* **simulation:** give pending indexers their snapshot tokens ([d237006](https://github.com/propeller-heads/tycho/commit/d237006d767172fbd579c81139dd1ac7ebb0f97b))

## [0.530.1](https://github.com/propeller-heads/tycho/compare/0.530.0...0.530.1) (2026-11-19)


### Bug Fixes

* **simulation:** quote Metric only on healthy pools and sides with depth ([683e777](https://github.com/propeller-heads/tycho/commit/683e77780a5847ee74bd4c32f904eb4518b7648d))
* **simulation:** send the book TVL floor to Metric's metadata endpoint ([35fafb3](https://github.com/propeller-heads/tycho/commit/35fafb3986cc67dd1b6e6a47ffd46618722c769e))


### Performance Improvements

* **simulation:** refresh Metric's pool list every 15 s, not every poll ([8abd686](https://github.com/propeller-heads/tycho/commit/8abd68601ba027a61fa41de8f14dacba9853a397))

## [0.530.0](https://github.com/propeller-heads/tycho/compare/0.529.3...0.530.0) (2026-11-18)


### Features

* **indexer:** clear the pause-dependent response caches on a change ([02009cd](https://github.com/propeller-heads/tycho/commit/02009cdfbcf46f18f7a315f6428e051ac5c70128))
* **indexer:** keep an in-memory registry of admin pauses ([dfe5e4b](https://github.com/propeller-heads/tycho/commit/dfe5e4bfcd840680e020597e454f5ff7a8618a47))
* **indexer:** let an rpc response cache be cleared ([eb51921](https://github.com/propeller-heads/tycho/commit/eb51921ed7ef15572c8547aeb77769bbd1e3f7bb))
* **indexer:** load and refresh admin pauses at startup ([748321c](https://github.com/propeller-heads/tycho/commit/748321cd5476b416d3b314d4e97a605357cdf48d))

## [0.529.3](https://github.com/propeller-heads/tycho/compare/0.529.2...0.529.3) (2026-11-18)


### Bug Fixes

* **router-trades:** start a sink at START_BLOCK without a stop block ([419668c](https://github.com/propeller-heads/tycho/commit/419668cd7bf40d4d4540012ba23f8ea15a69c0d1))

## [0.529.2](https://github.com/propeller-heads/tycho/compare/0.529.1...0.529.2) (2026-11-18)


### Bug Fixes

* **tycho-simulation:** deny a price level venue that allowlists callers ([fde8a10](https://github.com/propeller-heads/tycho/commit/fde8a10c083871ba8dac416eb200e6ea03e7fcce))

## [0.529.1](https://github.com/propeller-heads/tycho/compare/0.529.0...0.529.1) (2026-11-18)

## [0.529.0](https://github.com/propeller-heads/tycho/compare/0.528.0...0.529.0) (2026-11-18)


### Features

* **common:** add admin pause methods to ProtocolGateway ([8d644f4](https://github.com/propeller-heads/tycho/commit/8d644f4abb73903592985e572cbacb6ddd6ef6f2))
* **storage:** add the component_pause table ([e798521](https://github.com/propeller-heads/tycho/commit/e798521a6f5e8135d8a915b25789fc5b89b301cd))
* **storage:** record admin pauses in Postgres ([537457b](https://github.com/propeller-heads/tycho/commit/537457b9b7f57a42fc5a542f0b4a6ceb69cafa8e))
* **storage:** record who unpaused a component and why ([c138b79](https://github.com/propeller-heads/tycho/commit/c138b793f3d4f7c9c083750ca2ee02c099d68077))


### Bug Fixes

* **storage:** allow one open pause per component on a chain ([19b5fff](https://github.com/propeller-heads/tycho/commit/19b5fff19d63b58e3cba0bcc5de4dce5191d8ecc))
* **storage:** insert pauses in batches ([02f37e1](https://github.com/propeller-heads/tycho/commit/02f37e12313e57eab28d48413fc8c65710fdc85c))
* **storage:** pause components of systems added after startup ([1a0ef02](https://github.com/propeller-heads/tycho/commit/1a0ef024c613e75c844945dea0b8ccc92bab910b))
* **storage:** pause every component of a call or none ([a7c571a](https://github.com/propeller-heads/tycho/commit/a7c571a8c454a54f7c410f6420fd16c2b15af70e))

## [0.528.0](https://github.com/propeller-heads/tycho/compare/0.527.5...0.528.0) (2026-11-18)


### Features

* **rfq:** add Euclid Protocol RFQ provider ([1e0b24a](https://github.com/propeller-heads/tycho/commit/1e0b24a0e003be6cc8b0219276352acf1e4fe909))


### Bug Fixes

* **euclid:** address round-2 review ([6e78a2b](https://github.com/propeller-heads/tycho/commit/6e78a2befa86fc6f0f032728639a9ca185a3e5fc))
* **euclid:** follow the router on unexpiring and zero-pay orders ([879ef3d](https://github.com/propeller-heads/tycho/commit/879ef3d61282b26d24d1b1ac98bc2cebab364d5f))
* **execution:** annotate EuclidExecutor for forge lint ([b550c91](https://github.com/propeller-heads/tycho/commit/b550c91684712ad511c9d1346ad70ef91d2b9d00))
* **execution:** count Euclid's output transfer in the gas estimate ([34e29b0](https://github.com/propeller-heads/tycho/commit/34e29b0ac3628d43b1931131055d3912b84749dd))
* **execution:** reject Euclid calldata the executor reverts on ([84bfeaf](https://github.com/propeller-heads/tycho/commit/84bfeafe968f12b3a33fbabca398086104b653f8))
* **simulation:** name the clock failure in Euclid's expiry check ([eeba70b](https://github.com/propeller-heads/tycho/commit/eeba70b464dacd35ea1eaafcd153858c34e941a9))

## [0.527.5](https://github.com/propeller-heads/tycho/compare/0.527.4...0.527.5) (2026-11-18)


### Bug Fixes

* **simulation:** return None from crypto solvers on out-of-domain D ([f76df43](https://github.com/propeller-heads/tycho/commit/f76df43956060895960ca2adb52175fd2f63f196))

## [0.527.4](https://github.com/propeller-heads/tycho/compare/0.527.3...0.527.4) (2026-11-17)


### Bug Fixes

* **substreams:** report negative curve balance tallies as zero ([390fd29](https://github.com/propeller-heads/tycho/commit/390fd29a31d478a3cfb5e7b54a6ab2d12829f78a))

## [0.527.3](https://github.com/propeller-heads/tycho/compare/0.527.2...0.527.3) (2026-11-17)


### Bug Fixes

* **tycho-simulation:** charge Ekubo v2 gas per bitmap word ([0dd66db](https://github.com/propeller-heads/tycho/commit/0dd66db3fefff37bd5e1019eeae0c77d2ad642d5))
* **tycho-simulation:** gas estimates ([#1840](https://github.com/propeller-heads/tycho/issues/1840)) ([c0b0b26](https://github.com/propeller-heads/tycho/commit/c0b0b26363b13ef22eeaa8667c0af5a7590b89d9))
* **tycho-simulation:** lower the Uniswap V4 base gas to 150k ([6b0fd75](https://github.com/propeller-heads/tycho/commit/6b0fd75b15502f49d2bf58cfbdf7e622892a2240))
* **tycho-simulation:** raise the Bebop gas estimate to 285k ([63c56d2](https://github.com/propeller-heads/tycho/commit/63c56d2374960209ad445a65285e96be5b6838f1))
* **tycho-simulation:** set gas for two unnamed price level venues ([69fdac2](https://github.com/propeller-heads/tycho/commit/69fdac2cd162bc1172f0be88a9cc672277fbe070))
* **tycho-simulation:** stop double-counting the Pons V2 hook dispatch ([d1fb95d](https://github.com/propeller-heads/tycho/commit/d1fb95d722827dfdf4e72c09187e5c55810ee526))

## [0.527.2](https://github.com/propeller-heads/tycho/compare/0.527.1...0.527.2) (2026-11-17)


### Bug Fixes

* **deps:** bump actix-http to 3.22.0 for three request-parsing advisories ([efb7893](https://github.com/propeller-heads/tycho/commit/efb7893f0d26b4e12ef3daae354cf8e9be49af27))
* **deps:** clear the new cargo audit advisories ([#1837](https://github.com/propeller-heads/tycho/issues/1837)) ([ebff230](https://github.com/propeller-heads/tycho/commit/ebff230fe9c92c73f8330256f9e76bdaa8e91f76))
* **deps:** drop the legacy rustls client and sigv4a from aws-sdk-s3 ([8ed57f7](https://github.com/propeller-heads/tycho/commit/8ed57f7efc52acaedd2c3b0c58dda739a0fa6477))

## [0.527.1](https://github.com/propeller-heads/tycho/compare/0.527.0...0.527.1) (2026-11-17)


### Bug Fixes

* **ci:** skip required jobs only when change detection reports false ([75c10ff](https://github.com/propeller-heads/tycho/commit/75c10ffacfe12ce4fdd2b81b6ce0585f8829fbe7))

## [0.527.0](https://github.com/propeller-heads/tycho/compare/0.526.1...0.527.0) (2026-11-17)


### Features

* **integration-test:** probe the limits of strict protocols in the cluster ([1250988](https://github.com/propeller-heads/tycho/commit/125098862d2c36f6a16e5744a2e01ef0dc56c633)), closes [#1773](https://github.com/propeller-heads/tycho/issues/1773)
* **integration-test:** probe the limits of strict protocols in the cluster ([#1773](https://github.com/propeller-heads/tycho/issues/1773)) ([560b4cc](https://github.com/propeller-heads/tycho/commit/560b4cce86ea73866083e555fdcb68bfc2cdfcaf))
* **test runner:** check balances per component against a declared source ([c003cec](https://github.com/propeller-heads/tycho/commit/c003cecac57d654eb9071d8e443d4b5edfb9dd7b)), closes [#1737](https://github.com/propeller-heads/tycho/issues/1737)
* **test runner:** read balances from view calls, and verify tvl_only ([7ceb601](https://github.com/propeller-heads/tycho/commit/7ceb601a440e281fc7907997cd84a8d1f00f90bb)), closes [#1740](https://github.com/propeller-heads/tycho/issues/1740)
* **test runner:** require a reason for every skip in strict mode ([0b881dc](https://github.com/propeller-heads/tycho/commit/0b881dcb5507ff00023b9cfeaeeeff8e9adab524))
* **test runner:** require exact execution in strict mode ([e703a28](https://github.com/propeller-heads/tycho/commit/e703a283ad877350cf1aa0c63420e6c86d3faf84)), closes [#1735](https://github.com/propeller-heads/tycho/issues/1735)
* **test runner:** run the strict checks in full mode ([ed2dde3](https://github.com/propeller-heads/tycho/commit/ed2dde341aefc4fe11935d5174923769d2304850)), closes [#1772](https://github.com/propeller-heads/tycho/issues/1772)
* **test runner:** test each direction's limit in strict mode ([20f8c1f](https://github.com/propeller-heads/tycho/commit/20f8c1ff45fefdc5b4e74b4e31b330f37d5d73b8)), closes [#1734](https://github.com/propeller-heads/tycho/issues/1734)
* **tycho-test:** name the probe sizes and load package yamls from memory ([50424ec](https://github.com/propeller-heads/tycho/commit/50424ec4817e4ad7d89202f08ffe763f1adb7b94)), closes [#1771](https://github.com/propeller-heads/tycho/issues/1771)


### Bug Fixes

* **test runner:** reject yes/no skips, log each skip once, and test the ladder skips ([4f84f5b](https://github.com/propeller-heads/tycho/commit/4f84f5b2c172a0f5de3bebb29d979a1f3958ea57))

## [0.526.1](https://github.com/propeller-heads/tycho/compare/0.526.0...0.526.1) (2026-11-17)


### Bug Fixes

* **indexer:** check the stored first block when an extractor starts ([86c759a](https://github.com/propeller-heads/tycho/commit/86c759a6df3565fe512f039058efcf687358a531))
* **indexer:** stamp fast-chain blocks the same way in every extractor ([#1827](https://github.com/propeller-heads/tycho/issues/1827)) ([4a6c84f](https://github.com/propeller-heads/tycho/commit/4a6c84f84a9aec9a03c20070c205569f196493dd))
* **indexer:** stamp the first block of a new extractor like the others ([0d80c43](https://github.com/propeller-heads/tycho/commit/0d80c43336a0d54438d859b5721d4d1067edb2c3))

## [0.526.0](https://github.com/propeller-heads/tycho/compare/0.525.0...0.526.0) (2026-11-17)


### Features

* add pause fields to the block message and protocol_components ([#1805](https://github.com/propeller-heads/tycho/issues/1805)) ([469d6ee](https://github.com/propeller-heads/tycho/commit/469d6ee64dbf3b4ce6c6f3188598dd6beb198b06))
* **client-py:** mirror the pause fields ([f728076](https://github.com/propeller-heads/tycho/commit/f728076cedb60468f31bca9006bd512ce3d112ad))
* **common:** add pause and unpause events to the block message ([ab80d2a](https://github.com/propeller-heads/tycho/commit/ab80d2a5492136ba9a0c3bdd85b0871b84231cd4))
* **common:** flag paused components in protocol_components replies ([44f5e59](https://github.com/propeller-heads/tycho/commit/44f5e598afa910532a394a87a90e7d6cc2ef1247))


### Bug Fixes

* **common:** document paused_component_ids as a list of strings ([eae1470](https://github.com/propeller-heads/tycho/commit/eae1470d9dfec09792cef61d8a8eb2fd8d565f7f))

## [0.525.0](https://github.com/propeller-heads/tycho/compare/0.524.0...0.525.0) (2026-11-16)


### Features

* **execution:** approve constructor executors without a timelock ([4441e10](https://github.com/propeller-heads/tycho/commit/4441e10ca6dc4bed32515aca0cba4ec924b086ea))
* **execution:** deploy the router with the network's executors ([599fa35](https://github.com/propeller-heads/tycho/commit/599fa35140cb4603e8072c779dfa4e676c5adc64))
* **execution:** deploy the router with the vault paused ([ebd85c2](https://github.com/propeller-heads/tycho/commit/ebd85c227a0ee7a03c387847288e7e35e980ff2d))
* **execution:** grant PAUSER_ROLE to the pauser wallets only ([f1cbf9c](https://github.com/propeller-heads/tycho/commit/f1cbf9c81d5cffbf9570760ab358f806fe7d6572))
* **execution:** grant the pauser wallets at router deployment ([e14b6cb](https://github.com/propeller-heads/tycho/commit/e14b6cbda65611e74357698e627b49db3e1a7f43))
* **execution:** let only unpausers manage the pauser role ([4ffa1e0](https://github.com/propeller-heads/tycho/commit/4ffa1e0d612b695bf8003e62ad3db7c4f3179f4c))
* **execution:** list the redeployed TychoRouterV3 on every chain ([8aab890](https://github.com/propeller-heads/tycho/commit/8aab890549e09358f5de1b3fc3eb3d6af9906a92))
* **execution:** read the router's FeeCalculator from the registry ([f3c90ac](https://github.com/propeller-heads/tycho/commit/f3c90ac8207976b9d98593f29bc2992b5b40d09e))
* **execution:** set initial fees when deploying a FeeCalculator ([0473380](https://github.com/propeller-heads/tycho/commit/0473380b5e03aa6ffed473ff1fe8eaa32b4c7033))
* **execution:** verify Arc deployments on arc.etherscan.io ([3795805](https://github.com/propeller-heads/tycho/commit/37958054989b7967ed193638d7825b84a1c56fa6))
* **execution:** verify Elysium deployments from the deploy scripts ([23d7701](https://github.com/propeller-heads/tycho/commit/23d77015c8bd3792b64955406704053198b1fbae))
* router redeploy with cast fix and disabled vault ([#1828](https://github.com/propeller-heads/tycho/issues/1828)) ([a2d6402](https://github.com/propeller-heads/tycho/commit/a2d640221435c74ffa407888fda1d4951ceb5d8f))
* **router-trades:** index the redeployed TychoRouterV3 ([d59f9e5](https://github.com/propeller-heads/tycho/commit/d59f9e57204e157728d1887de3819698b7486ebc))


### Bug Fixes

* **execution:** revert when a Permit2 amount does not fit in uint160 ([169ca0d](https://github.com/propeller-heads/tycho/commit/169ca0d93d920cef9e0c944da83f81fe90f1ace8))
* **simulation:** price BaiBai books for the redeployed Base router ([6f61f03](https://github.com/propeller-heads/tycho/commit/6f61f038b70f41d124bef72b761b8c357cc16a40))

## [0.524.0](https://github.com/propeller-heads/tycho/compare/0.523.0...0.524.0) (2026-11-16)


### Features

* **indexer:** add spans for protocol cache locks and memory report ([601bde6](https://github.com/propeller-heads/tycho/commit/601bde642f2994a0797e7925f823f88d1cc82e53))
* **indexer:** warn when the extraction runtime stalls ([c7d8dc6](https://github.com/propeller-heads/tycho/commit/c7d8dc6608fb69e70d7717dd7023e5758179c55a))


### Bug Fixes

* **indexer:** bound and expose the background token price refresh ([b21e7b1](https://github.com/propeller-heads/tycho/commit/b21e7b1ea8fd57d43f14c38055ff7fd2e76d6e28))
* **indexer:** refresh token prices without stopping the extractors ([bb01aa3](https://github.com/propeller-heads/tycho/commit/bb01aa3db969dde837355e703738f1cb3bfd50e2))
* **indexer:** report protocol cache entry counts instead of its size ([c4173c9](https://github.com/propeller-heads/tycho/commit/c4173c9b7ce3489c6cdbb4d0e5cb377bbbd920d1))
* **indexer:** skip the cache write lock when there is nothing to add ([4f261a9](https://github.com/propeller-heads/tycho/commit/4f261a9d2f2047c98dacbb013ca07a67b47398c6))
* **indexer:** stop the cache size walk and price refresh from stalling extractors ([#1813](https://github.com/propeller-heads/tycho/issues/1813)) ([9db4502](https://github.com/propeller-heads/tycho/commit/9db4502c77f1398ef0d0fc32e6f3d30c215732a8))

## [0.523.0](https://github.com/propeller-heads/tycho/compare/0.522.0...0.523.0) (2026-11-16)


### Features

* **execution:** list the new FeeCalculator on every chain ([37e95a7](https://github.com/propeller-heads/tycho/commit/37e95a7af65659b699806846309e52e590dd0cb5))
* list the new FeeCalculator and index slippage caps and pair fees ([#1803](https://github.com/propeller-heads/tycho/issues/1803)) ([3c3ea2f](https://github.com/propeller-heads/tycho/commit/3c3ea2f1b4f1f0cbbb9b8d3aa80b984ac622429c))
* **router-trades:** index positive slippage caps and token pair fees ([6ebb7de](https://github.com/propeller-heads/tycho/commit/6ebb7de4057601e3ed83ac5212cedea6d83cfff3))

## [0.522.0](https://github.com/propeller-heads/tycho/compare/0.521.0...0.522.0) (2026-11-16)


### Features

* **execution:** add a vault pause for deposits and vault-funded swaps ([1830169](https://github.com/propeller-heads/tycho/commit/183016958bf9abc99c816145900313ab8209d24d))
* **execution:** check delta casts and add a vault pause ([#1826](https://github.com/propeller-heads/tycho/issues/1826)) ([04524cd](https://github.com/propeller-heads/tycho/commit/04524cddeabed78eec92981a718570e64f28e812))


### Bug Fixes

* **execution:** revert when a delta amount does not fit in int256 ([e56ac62](https://github.com/propeller-heads/tycho/commit/e56ac62f4b0e2e26d8574ee1b82cc2554009d614))

## [0.521.0](https://github.com/propeller-heads/tycho/compare/0.520.0...0.521.0) (2026-11-16)


### Features

* index SwapHood V3 on Robinhood Chain ([06885db](https://github.com/propeller-heads/tycho/commit/06885dba1170aef4d53d525b3a5c841caf9293dc))
* index SwapHood V3 on Robinhood Chain ([#1584](https://github.com/propeller-heads/tycho/issues/1584)) ([727b407](https://github.com/propeller-heads/tycho/commit/727b40714a5e51bbc37fbc1621295a2f6535f661))


### Bug Fixes

* **execution:** keep the fork names in PROTOCOLS_CALLBACK ([6c79d00](https://github.com/propeller-heads/tycho/commit/6c79d00086dc1f695e8919ce942fd9428615e7b9))
* **execution:** treat every Uniswap V3 and Slipstream fork as callback ([5d37cdb](https://github.com/propeller-heads/tycho/commit/5d37cdbb00caf884d7238c5dafcda399428c4166))
* **slipstreams:** fail get_limits when the fee cannot be resolved ([a7d855d](https://github.com/propeller-heads/tycho/commit/a7d855da76b290f8d58a2c909d4652a83e6527e8))
* **slipstreams:** keep observation slots at their ring index on delete ([5f8ac76](https://github.com/propeller-heads/tycho/commit/5f8ac769225ccf54ba95bd6833a1dea7cf81bc53))
* **slipstreams:** keep quoting zero-scaling pools on the swap hook path ([5adeb55](https://github.com/propeller-heads/tycho/commit/5adeb55f69ecedb7e0b91a8590c83f40ce159ba4))
* **slipstreams:** keep quoting zero-scaling pools the ring cannot answer ([c53b5ea](https://github.com/propeller-heads/tycho/commit/c53b5eae081175137e69b62d4ac8e03a30c89ddb))
* **slipstreams:** price dynamic fees over each module's oracle window ([ec50e4c](https://github.com/propeller-heads/tycho/commit/ec50e4c8ecf4d6ce36b57296378d77b70160e395))
* **slipstreams:** price dynamic fees over each module's oracle window ([#1741](https://github.com/propeller-heads/tycho/issues/1741)) ([a5ccfe8](https://github.com/propeller-heads/tycho/commit/a5ccfe85bf54f56e2e4aec25ccd416f0363eda04))
* **slipstreams:** reject observation slots past the ring ([e6d2500](https://github.com/propeller-heads/tycho/commit/e6d2500256114fc3e24e73748f0e639bb9721a4b))
* **substreams:** reject unknown pancakeswap-v3 params, fix comments ([8520fc6](https://github.com/propeller-heads/tycho/commit/8520fc616873518dfa882bcf34ba0d7e9717ee34))

## [0.520.0](https://github.com/propeller-heads/tycho/compare/0.519.2...0.520.0) (2026-11-16)


### Features

* **tycho-simulation:** share oracle observations across state clones ([#1821](https://github.com/propeller-heads/tycho/issues/1821)) ([cc5f720](https://github.com/propeller-heads/tycho/commit/cc5f7204cd48cfeaa3fb3bfb4dd781c0336559c9))


### Performance Improvements

* **tycho-simulation:** avoid copying the oracle ring on swaps ([da4adae](https://github.com/propeller-heads/tycho/commit/da4adae6e12622bc768d54ecedc0a9e543fda517))
* **tycho-simulation:** share oracle observations across state clones ([a398a37](https://github.com/propeller-heads/tycho/commit/a398a377b5f87262fa9b45fa5a8874a39a40858f))

## [0.519.2](https://github.com/propeller-heads/tycho/compare/0.519.1...0.519.2) (2026-11-15)


### Bug Fixes

* **indexer:** use clock milliseconds in substreams lag metric ([16f4b3d](https://github.com/propeller-heads/tycho/commit/16f4b3d17b357e703dc51bba1b57597ae182d3cf))
* **indexer:** use clock milliseconds in substreams lag metric ([#1812](https://github.com/propeller-heads/tycho/issues/1812)) ([52ae8a1](https://github.com/propeller-heads/tycho/commit/52ae8a1e407627fe0f82debc28334e1ce5cbb490))

## [0.519.1](https://github.com/propeller-heads/tycho/compare/0.519.0...0.519.1) (2026-11-13)


### Bug Fixes

* **simulation:** price Infinity CL swaps with their own gas costs ([d89515d](https://github.com/propeller-heads/tycho/commit/d89515db46332d58cd69d5fb2f0108424ee80839))
* **simulation:** price Infinity CL swaps with their own gas costs ([#1703](https://github.com/propeller-heads/tycho/issues/1703)) ([fc34cc0](https://github.com/propeller-heads/tycho/commit/fc34cc09d4ec238d172af213163e6dd7d20f7184))

## [0.519.0](https://github.com/propeller-heads/tycho/compare/0.518.0...0.519.0) (2026-11-13)


### Features

* **execution:** register the BaiBai executor on Base ([bd09181](https://github.com/propeller-heads/tycho/commit/bd091816722475c6325bd1312f75fcc1aa39b13d))
* **execution:** register the BaiBai executor on Base ([#1793](https://github.com/propeller-heads/tycho/issues/1793)) ([d548efe](https://github.com/propeller-heads/tycho/commit/d548efe14508a27d2ae77726a51feb1a9f2bf9bb))

## [0.518.0](https://github.com/propeller-heads/tycho/compare/0.517.1...0.518.0) (2026-11-13)


### Features

* **execution:** add Metric executors and fallbacks on Elysium ([#1791](https://github.com/propeller-heads/tycho/issues/1791)) ([4f6a000](https://github.com/propeller-heads/tycho/commit/4f6a0000409c9a10e2fcb91f367176bffe19b7c9))
* **execution:** prepare Metric executors and fallbacks on Elysium ([166906d](https://github.com/propeller-heads/tycho/commit/166906d2df9f7ed9e6f12f36e52677dcc6b47a1e))

## [0.517.1](https://github.com/propeller-heads/tycho/compare/0.517.0...0.517.1) (2026-11-13)


### Bug Fixes

* **router-trades:** imply the price of the side that did not value a trade ([3f1f029](https://github.com/propeller-heads/tycho/commit/3f1f029d087eb05c977bac291217fa8f6747733f))
* **router-trades:** imply the price of the side that did not value a trade ([#1403](https://github.com/propeller-heads/tycho/issues/1403)) ([8a783a1](https://github.com/propeller-heads/tycho/commit/8a783a193be7bffd50e0f873531717d6497f56fe))

## [0.517.0](https://github.com/propeller-heads/tycho/compare/0.516.0...0.517.0) (2026-11-12)


### Features

* **execution:** mirror the positive slippage cap in the router model ([1b3225f](https://github.com/propeller-heads/tycho/commit/1b3225f41860fce93762aa8b851bfde262014dd4))
* **fee-calculator:** cap captured positive slippage per client ([c071f2c](https://github.com/propeller-heads/tycho/commit/c071f2c6f3e38e746acbcd37ccb7c359049a651b))
* **fee-calculator:** cap captured positive slippage per client ([#1794](https://github.com/propeller-heads/tycho/issues/1794)) ([c814b1c](https://github.com/propeller-heads/tycho/commit/c814b1c0f468d5b8d5c353fb1869fde7d4582f6b))

## [0.516.0](https://github.com/propeller-heads/tycho/compare/0.515.0...0.516.0) (2026-11-12)


### Features

* **execution:** add the BaiBai executor and encoder on Base ([48d3507](https://github.com/propeller-heads/tycho/commit/48d3507245341fb3ee1e97c5a9ce4dab2cd046d6))
* **execution:** drop the positive slippage on/off switch ([4eacc33](https://github.com/propeller-heads/tycho/commit/4eacc335d59aff249e5aba1cb3d1a2b887a0e302))
* **execution:** set the positive slippage share per client ([9aff2c8](https://github.com/propeller-heads/tycho/commit/9aff2c80f54620346bacca1a80edd766e996ff3d))
* **execution:** take a configurable part of positive slippage ([#1547](https://github.com/propeller-heads/tycho/issues/1547)) ([fc91a54](https://github.com/propeller-heads/tycho/commit/fc91a54bec8b1b8d2533b71cab0384407aebe624))
* **execution:** take a configurable share of positive slippage ([f1b8cc3](https://github.com/propeller-heads/tycho/commit/f1b8cc3255c08efd408e6fd3cf16ac3f6701b6bc))
* integrate BaiBai on Base as a pAMM book feed ([#1705](https://github.com/propeller-heads/tycho/issues/1705)) ([4a71168](https://github.com/propeller-heads/tycho/commit/4a71168aa555d6de83d5bd6ed21cbc2f1e639004))
* **integration-test:** run the BaiBai feed on Base ([67821e2](https://github.com/propeller-heads/tycho/commit/67821e286f6d9748a8dd390ca7bcf9452fa22c3a))
* **integration-test:** select BaiBai with --pamm baibai ([fa84390](https://github.com/propeller-heads/tycho/commit/fa84390832e415815581a02a3bdeda4308cc0e75))
* **router-trades:** index positive slippage shares ([505550a](https://github.com/propeller-heads/tycho/commit/505550a33702836c6bcf1215dfdc23124e460dcb))
* **simulation:** add the BaiBai pAMM book feed on Base ([72b20a6](https://github.com/propeller-heads/tycho/commit/72b20a64b7fe51ea5a30077bf9d9daa0f6faeaac))
* **simulation:** let the BaiBai feed price for a configurable taker ([b632391](https://github.com/propeller-heads/tycho/commit/b632391a7533c7fad17d96b2e26c5b30b7ae2c7d))
* **simulation:** pin BaiBai's proxy implementations ([4888427](https://github.com/propeller-heads/tycho/commit/48884272e2a494cc71715ca16d784af9073f9db9))


### Bug Fixes

* **simulation:** count cbBTC's transfer gas in BaiBai swaps ([32e05f4](https://github.com/propeller-heads/tycho/commit/32e05f4b2af46c573ab045c377f71ab20c754222))
* **simulation:** drop BaiBai's router fee to zero after the whitelist ([5fa2ede](https://github.com/propeller-heads/tycho/commit/5fa2edeb1610de2605b1f965876c7c1dae36659c))
* **simulation:** end the BaiBai feed when a pair getter reverts ([5aaaa87](https://github.com/propeller-heads/tycho/commit/5aaaa87cdddc66ee6166e3d3b0193ff86f356453))
* **simulation:** import Chain only where BaiBai's feed tests use it ([5fc1f89](https://github.com/propeller-heads/tycho/commit/5fc1f8927c472ebf21d3b140194a53fa952f2e61))
* **simulation:** read BaiBai's router fee live and harden its feed ([8d6665a](https://github.com/propeller-heads/tycho/commit/8d6665a3f3bf8fe997eb95e3ba4fadfb9e3d7f97))
* **simulation:** treat a whole-output BaiBai fee the same everywhere ([5f59e3e](https://github.com/propeller-heads/tycho/commit/5f59e3e01fcf7725bdd20513a9ceb0aa65d36659))


### Performance Improvements

* **execution:** keep the router's slippage bps in the router fee slot ([32e60cd](https://github.com/propeller-heads/tycho/commit/32e60cd8b04bb028d5bd09cd4cc8a8fbf992e830))
* **simulation:** read BaiBai's pairs and knots in one multicall ([be9cff5](https://github.com/propeller-heads/tycho/commit/be9cff5a0632e5f791a6322f715f64a6555ba39e))

## [0.515.0](https://github.com/propeller-heads/tycho/compare/0.514.0...0.515.0) (2026-11-12)


### Features

* **execution:** charge a router fee per input or output token ([af76dde](https://github.com/propeller-heads/tycho/commit/af76ddea0be56109637c64bb14cd50de009227c9))
* **execution:** charge a router fee per token pair ([ad8f100](https://github.com/propeller-heads/tycho/commit/ad8f100d928e1bd0748046e1a817c9a0bccb17fa))
* **execution:** charge a router fee per token pair ([#1546](https://github.com/propeller-heads/tycho/issues/1546)) ([b30286f](https://github.com/propeller-heads/tycho/commit/b30286f0c0084ce5d026a0c5a3bb9ca2635ae729))
* **execution:** charge router fees per token pair only ([a8f07dc](https://github.com/propeller-heads/tycho/commit/a8f07dc54bdec165e10fe5864ed3800dc8344e47))
* **execution:** include the pair fee in the effective router fees ([462174c](https://github.com/propeller-heads/tycho/commit/462174c6ec62898d40bd4bed0e4778c9bfc504f9))
* **execution:** make the pair fee replace the router fee on output ([092b13d](https://github.com/propeller-heads/tycho/commit/092b13d22d73e09494909852652d08ee637101d8))


### Bug Fixes

* **execution:** keep the router's fee calculator calls unchanged ([303fe32](https://github.com/propeller-heads/tycho/commit/303fe32218481eb12fa27f36dcc52d7efc3b111a))
* **simulation:** refit the PancakeSwap Infinity Bin base gas ([1c18d8d](https://github.com/propeller-heads/tycho/commit/1c18d8da91a838e7e9112c3b242375cf62476630))

## [0.514.0](https://github.com/propeller-heads/tycho/compare/0.513.0...0.514.0) (2026-11-11)


### Features

* **execution:** deploy NativeWrapExecutor to Elysium ([25a7041](https://github.com/propeller-heads/tycho/commit/25a7041196736de819a281d4b871b40221723469))
* **execution:** deploy NativeWrapExecutor to Elysium ([#1785](https://github.com/propeller-heads/tycho/issues/1785)) ([eee235e](https://github.com/propeller-heads/tycho/commit/eee235eb85e772ef922bedeaf8cf13d886441e5b))

## [0.513.0](https://github.com/propeller-heads/tycho/compare/0.512.0...0.513.0) (2026-11-11)


### Features

* **fee-calculator:** expose the router fee rates applied to a client ([e18ebdd](https://github.com/propeller-heads/tycho/commit/e18ebdde98493d7008b890f41adba3be071448b4))
* **fee-calculator:** expose the router fee rates applied to a client ([#1786](https://github.com/propeller-heads/tycho/issues/1786)) ([dd80f47](https://github.com/propeller-heads/tycho/commit/dd80f4741967070b9a2c3f9d80ab0d326252d8e7))

## [0.512.0](https://github.com/propeller-heads/tycho/compare/0.511.0...0.512.0) (2026-11-11)


### Features

* **execution:** give clients a share of positive slippage ([8851a0a](https://github.com/propeller-heads/tycho/commit/8851a0ae7f9181c46e8d24d08cc8d61785a34274))
* **execution:** give clients a share of positive slippage ([#1780](https://github.com/propeller-heads/tycho/issues/1780)) ([7398fbb](https://github.com/propeller-heads/tycho/commit/7398fbb4202c9eee1f7b8fe1f412ecd021720b81))


### Bug Fixes

* **execution:** skip share lookup without surplus, add ShareTooHigh ([4ea4e6e](https://github.com/propeller-heads/tycho/commit/4ea4e6e92aee5ca5e668409d992a8da51cc57373))

## [0.511.0](https://github.com/propeller-heads/tycho/compare/0.510.1...0.511.0) (2026-11-11)


### Features

* **execution:** expose the per-leg gas overhead to solvers ([7c746f3](https://github.com/propeller-heads/tycho/commit/7c746f3dca074f6c8893cd95a778c78aeb17a7f2))
* **execution:** expose the per-leg gas overhead to solvers ([#1779](https://github.com/propeller-heads/tycho/issues/1779)) ([836f21d](https://github.com/propeller-heads/tycho/commit/836f21d82c3ef3669f3c3528b34753143d2285fe))

## [0.510.1](https://github.com/propeller-heads/tycho/compare/0.510.0...0.510.1) (2026-11-11)


### Bug Fixes

* **router-trades:** drop subsidized_trades before trades_settled ([4f50f96](https://github.com/propeller-heads/tycho/commit/4f50f96a73714cfa18f1d5bf82c82c17125a1c96))
* **router-trades:** drop subsidized_trades before trades_settled ([#1783](https://github.com/propeller-heads/tycho/issues/1783)) ([06660b6](https://github.com/propeller-heads/tycho/commit/06660b67acc2ca2f644f90e64625fce799d5b871))

## [0.510.0](https://github.com/propeller-heads/tycho/compare/0.509.0...0.510.0) (2026-11-11)


### Features

* **ekubo-v3:** index MEVCapture v2.1 pools ([d77d66c](https://github.com/propeller-heads/tycho/commit/d77d66c4a03b85eb18bceb8546090867231410ea))
* **ekubo-v3:** support MEVCapture v2.1 pools ([#1671](https://github.com/propeller-heads/tycho/issues/1671)) ([b903c91](https://github.com/propeller-heads/tycho/commit/b903c911da8664aabb355758ee5f0e6527361f6b))
* **execution:** swap MEVCapture v2.1 pools through Core.forward ([1b18e5c](https://github.com/propeller-heads/tycho/commit/1b18e5cd18d43ee256207462416ffe230326075a))
* **simulation:** quote ekubo_v3 MEVCapture v2.1 pools ([6c2c95e](https://github.com/propeller-heads/tycho/commit/6c2c95e54e24a8f439e2ca84241a6f6e2c3eeaea))


### Bug Fixes

* **ekubo-v3:** bound the work of MEVCapture v2.1 quotes ([191fb0f](https://github.com/propeller-heads/tycho/commit/191fb0f41c90d0d1702e1684476e81a34aac17bb))
* **ekubo-v3:** fit MEVCapture v2.1 gas to measured twin-pool swaps ([068f626](https://github.com/propeller-heads/tycho/commit/068f626885b85dd68818570936ab28d71199c6cf))
* **ekubo-v3:** keep anchor_state to MEVCapture v2.1 pools ([ac04362](https://github.com/propeller-heads/tycho/commit/ac0436216899523d0373e7f4e64c04ac29b28093))

## [0.509.0](https://github.com/propeller-heads/tycho/compare/0.508.0...0.509.0) (2026-11-11)


### Features

* **integration-test:** stream the Elysium Uniswap V3 forks ([b278551](https://github.com/propeller-heads/tycho/commit/b278551c118559f7f36223504e959271c5c1ee1e))
* **integration-test:** stream the Elysium Uniswap V3 forks ([#1781](https://github.com/propeller-heads/tycho/issues/1781)) ([c44402e](https://github.com/propeller-heads/tycho/commit/c44402e08bf1ab79437fa474cd41697fbc24f46e))

## [0.508.0](https://github.com/propeller-heads/tycho/compare/0.507.1...0.508.0) (2026-11-11)


### Features

* **execution:** deploy TychoRouterV3 to Elysium ([460fc8f](https://github.com/propeller-heads/tycho/commit/460fc8f3950205502f7618a5fb591a15fde3d341))
* **execution:** encode PancakeSwap Infinity Bin swaps ([ef76d67](https://github.com/propeller-heads/tycho/commit/ef76d67a1baa1c31b6787896036eb4017631b116))
* **execution:** register Elysium executors for V3 forks and AERO ([#1769](https://github.com/propeller-heads/tycho/issues/1769)) ([ea19bd2](https://github.com/propeller-heads/tycho/commit/ea19bd2c09c34f3abcb8afbd79d41d6421d572d7))
* **execution:** route the Elysium V3 forks and aero_cl through UniswapV3Executor ([29642aa](https://github.com/propeller-heads/tycho/commit/29642aa7f75787ce865333ff546b0a0011ada506))
* index, simulate and execute PancakeSwap Infinity Bin pools ([#1523](https://github.com/propeller-heads/tycho/issues/1523)) ([229e334](https://github.com/propeller-heads/tycho/commit/229e334ac00ab80dfd3774cee18870e174788815))
* **simulation:** read Bin reserves from reserve_x and reserve_y ([c101aaa](https://github.com/propeller-heads/tycho/commit/c101aaa77ccec859a7a9d68bac85301f393eb470))
* **simulation:** register PancakeSwap Infinity Bin for consumers ([aab8520](https://github.com/propeller-heads/tycho/commit/aab852072e7715cef3da6a86c40e2fa46df32abb))
* **simulation:** simulate PancakeSwap Infinity Bin pools natively ([a3c03e2](https://github.com/propeller-heads/tycho/commit/a3c03e2fe8356fd90d3b7d8bb993a6f6a3fab21a))
* **substreams:** emit Bin reserves as reserve_x and reserve_y ([d7db3fd](https://github.com/propeller-heads/tycho/commit/d7db3fd9965704818883898d3ea0eeb76c22a2b9))
* **substreams:** index PancakeSwap Infinity Bin pools on Base and BNB ([263bf8c](https://github.com/propeller-heads/tycho/commit/263bf8c5f80334861d2849ca7c8070eefc5167b8))


### Bug Fixes

* **execution:** refuse a Bin entry on chains without a BinPoolManager ([2b016af](https://github.com/propeller-heads/tycho/commit/2b016afd43ef0e1472075f878cfbaf3708ff7d18))
* **execution:** resolve the Bin alias only on chains with a BinPoolManager ([62b41e8](https://github.com/propeller-heads/tycho/commit/62b41e814639ca2f1912337a01f489058643db34))
* **simulation:** Bin gas via router, assert fit ([4c341fd](https://github.com/propeller-heads/tycho/commit/4c341fdac10d2f956e229f6534472256876b2fbb))
* **simulation:** drop an active dust bin once a swap moves off it ([6d8b733](https://github.com/propeller-heads/tycho/commit/6d8b73391e34557eae1f220399fed837f92281be))
* **simulation:** quoter test compile after [#1706](https://github.com/propeller-heads/tycho/issues/1706) ([a27ce49](https://github.com/propeller-heads/tycho/commit/a27ce497b322dcd1a3806e92ebc0b06de27c8e9e))
* **simulation:** read the Bin LP fee from key_lp_fee only ([bbc713b](https://github.com/propeller-heads/tycho/commit/bbc713b5568646cc8ef8d54fdfa91f3cd6880e90))
* **simulation:** satisfy the workspace clippy lints in the Bin module ([5e279cc](https://github.com/propeller-heads/tycho/commit/5e279cc41c1eae430b7e1887c47afdd6fc11cbc3))
* **simulation:** set the Bin swap gas from executor measurements ([56154e6](https://github.com/propeller-heads/tycho/commit/56154e6ac9d35213ef429890d957fac528f54eaf))
* **simulation:** stop Bin limits before a bin the liquidity cap blocks ([3b6df52](https://github.com/propeller-heads/tycho/commit/3b6df52415fba132471c22f9419fdeaf76546415))
* **substreams:** active_in_tree at pool creation + every swap ([c4604fc](https://github.com/propeller-heads/tycho/commit/c4604fca83ef87991653f6d5747f57764bf987a3))
* **substreams:** fail on malformed Bin manifest addresses and reserve words ([db53b49](https://github.com/propeller-heads/tycho/commit/db53b49c1432e0048a48ab9e301a0a2f6c2a08c8))


### Performance Improvements

* **substreams:** index only the Bin storage writes an event can read ([87b6f4b](https://github.com/propeller-heads/tycho/commit/87b6f4b5e0dd95b912b32e845dc148a962e9d602))

## [0.507.1](https://github.com/propeller-heads/tycho/compare/0.507.0...0.507.1) (2026-11-10)


### Bug Fixes

* **uniswap_v4:** pass hooks the full price range as the swap limit ([ab9bd81](https://github.com/propeller-heads/tycho/commit/ab9bd810d3be56f126b68c133fcadca0852f70d3))
* **uniswap_v4:** pass hooks the full price range as the swap limit ([#1770](https://github.com/propeller-heads/tycho/issues/1770)) ([f83dc90](https://github.com/propeller-heads/tycho/commit/f83dc909a9df2e752330eed1201f512a51eb36c1))

## [0.507.0](https://github.com/propeller-heads/tycho/compare/0.506.0...0.507.0) (2026-11-10)


### Features

* **execution:** deploy TychoRouterV3 to Elysium ([bbc65cb](https://github.com/propeller-heads/tycho/commit/bbc65cba54218ac6db36ba86ee1134b082f2489e))
* **execution:** deploy TychoRouterV3 to Elysium ([#1762](https://github.com/propeller-heads/tycho/issues/1762)) ([9a955ba](https://github.com/propeller-heads/tycho/commit/9a955bae82309f0327c5bc0569f99581e9b63186))

## [0.506.0](https://github.com/propeller-heads/tycho/compare/0.505.0...0.506.0) (2026-11-10)


### Features

* **router-trades:** store what the SubsidyPayer did with each subsidy ([2f0c28e](https://github.com/propeller-heads/tycho/commit/2f0c28ee4a5821fd2afde37b59d235cf98a114c6))
* **router-trades:** store what the SubsidyPayer did with each subsidy ([#1752](https://github.com/propeller-heads/tycho/issues/1752)) ([45aa44d](https://github.com/propeller-heads/tycho/commit/45aa44de7eb5caff9deb3b98fc5b548ae0046d7a))


### Bug Fixes

* **claude:** count padded nextest failures in tycho-review's checks ([f9a7608](https://github.com/propeller-heads/tycho/commit/f9a7608e83cb4e294e2f7623f0b5e353527ebccb))
* **claude:** quote referenced records in tycho-review checklists ([b2b575f](https://github.com/propeller-heads/tycho/commit/b2b575f84c30c005d6193edf9f488e1595d407f7))
* **execution:** revert an Ekubo swap whose amountIn exceeds int128 ([897ef0a](https://github.com/propeller-heads/tycho/commit/897ef0ae14a86d8f7ac9912c868e7fec8360fc9d))

## [0.505.0](https://github.com/propeller-heads/tycho/compare/0.504.3...0.505.0) (2026-11-10)


### Features

* index Kleos, ElysPump and StockiumSwap V3 on Elysium ([#1759](https://github.com/propeller-heads/tycho/issues/1759)) ([4532a44](https://github.com/propeller-heads/tycho/commit/4532a44cda4184ae64109d0bc25f6fa99a64f50d))
* **substreams:** index AERO v1.1 basic and CL pools on Elysium ([fb06b2d](https://github.com/propeller-heads/tycho/commit/fb06b2d499e7586afa45d5bd4116c7fb884720ca))
* **substreams:** index AERO v1.1 basic and CL pools on Elysium ([#1766](https://github.com/propeller-heads/tycho/issues/1766)) ([0190788](https://github.com/propeller-heads/tycho/commit/0190788195c00ae9cea7b198b4d14e554e6fdc0e))
* **substreams:** index Kleos, ElysPump and StockiumSwap V3 on Elysium ([42687c8](https://github.com/propeller-heads/tycho/commit/42687c8e4025d1475e67a81532765b1d9125862f))
* **testing:** run elysium-* packages against an Elysium archive RPC ([dae5e6d](https://github.com/propeller-heads/tycho/commit/dae5e6d1ed4c1ff77efecc0a776ad43dfe2c342a))


### Bug Fixes

* **testing:** connect RPC tools on chains alloy-chains does not name ([875d7ba](https://github.com/propeller-heads/tycho/commit/875d7ba3a7624e33cac6371192b8e324a033bc67))

## [0.504.3](https://github.com/propeller-heads/tycho/compare/0.504.2...0.504.3) (2026-11-09)


### Bug Fixes

* **deps:** bump openssl to 0.10.81 for RUSTSEC-2026-0463 ([dc2eaad](https://github.com/propeller-heads/tycho/commit/dc2eaad05aef529eae004b398a45bdbb15ab686a))
* **deps:** bump openssl to 0.10.81 for RUSTSEC-2026-0463 ([#1763](https://github.com/propeller-heads/tycho/issues/1763)) ([729c860](https://github.com/propeller-heads/tycho/commit/729c860a0675a9b6bd92d5e42c5a5b359fa74d31))
* **simulation:** link pending account overrides to the extractor's own pools ([54abe7f](https://github.com/propeller-heads/tycho/commit/54abe7fc70b2deaf0d44b1bbde0b052d76709ff9))
* **simulation:** link pending account overrides to the extractor's own pools ([#1750](https://github.com/propeller-heads/tycho/issues/1750)) ([e4fe71c](https://github.com/propeller-heads/tycho/commit/e4fe71c3cc7bf5adb476af6cd171bf5ea8550b9e))

## [0.504.2](https://github.com/propeller-heads/tycho/compare/0.504.1...0.504.2) (2026-11-09)


### Bug Fixes

* unblock Fluid pools that have swaps unpaused again ([0b69dbd](https://github.com/propeller-heads/tycho/commit/0b69dbd3a7449b2db3720dda2030ad618383046d)), closes [#1709](https://github.com/propeller-heads/tycho/issues/1709) [#1709](https://github.com/propeller-heads/tycho/issues/1709)
* unblock Fluid pools that have swaps unpaused again ([#1757](https://github.com/propeller-heads/tycho/issues/1757)) ([53cb909](https://github.com/propeller-heads/tycho/commit/53cb909f1c04f3cd31d2258c413c20dde0459462))

## [0.504.1](https://github.com/propeller-heads/tycho/compare/0.504.0...0.504.1) (2026-11-09)


### Bug Fixes

* **deps:** enable the actix-web ws feature for tycho-indexer ([9571532](https://github.com/propeller-heads/tycho/commit/9571532b65a372a9c87f78f7ccb5303b3f2de87e))
* **deps:** enable the actix-web ws feature for tycho-indexer ([#1758](https://github.com/propeller-heads/tycho/issues/1758)) ([337e112](https://github.com/propeller-heads/tycho/commit/337e112a78aa7d26965ff52627db1d8d0d940b3c))

## [0.504.0](https://github.com/propeller-heads/tycho/compare/0.503.0...0.504.0) (2026-11-09)


### Features

* add Ramses V3 Arbitrum support ([ebfb793](https://github.com/propeller-heads/tycho/commit/ebfb79375f09afd36d33759a0dfb9b6ff36265ca))
* add Ramses V3 Arbitrum support ([#1235](https://github.com/propeller-heads/tycho/issues/1235)) ([38b87de](https://github.com/propeller-heads/tycho/commit/38b87de63a8b8e700891d079d14c471b260224a5))


### Bug Fixes

* address review findings on the Ramses V3 Arbitrum integration ([c947ea4](https://github.com/propeller-heads/tycho/commit/c947ea415afb456355fc83b2f6b99b108db75a43))
* keep ramses_v3 out of the Arbitrum examples until it is synced in prod ([3239f8b](https://github.com/propeller-heads/tycho/commit/3239f8b93bcddbcc7c070929b4e061c808e6929e))

## [0.503.0](https://github.com/propeller-heads/tycho/compare/0.502.3...0.503.0) (2026-11-09)


### Features

* **elysium:** add chain model and Uniswap V2/V3/V4 manifests ([814afb2](https://github.com/propeller-heads/tycho/commit/814afb2d9ea5f3c06d061f4ec6d9f6e1d9bf20f5))
* **elysium:** add chain model and Uniswap V2/V3/V4 manifests ([#1751](https://github.com/propeller-heads/tycho/issues/1751)) ([7835cc6](https://github.com/propeller-heads/tycho/commit/7835cc60ff110f9b1f046069d785bbd75e73b18b))


### Bug Fixes

* **deps:** bump actix-http to 3.20.3 for RUSTSEC-2026-0446 ([cf91abf](https://github.com/propeller-heads/tycho/commit/cf91abfd1066bcd5cd9d06c7ab55f989fa0c85c6))
* **deps:** bump actix-web to 4.18.2 for RUSTSEC-2026-0447 ([9c67f2c](https://github.com/propeller-heads/tycho/commit/9c67f2c63830deabd3bb0bba982b98f915f2efbc))

## [0.502.3](https://github.com/propeller-heads/tycho/compare/0.502.2...0.502.3) (2026-11-05)

## [0.502.2](https://github.com/propeller-heads/tycho/compare/0.502.1...0.502.2) (2026-11-05)


### Bug Fixes

* **integration-test:** print the error chain when the test exits ([a51af00](https://github.com/propeller-heads/tycho/commit/a51af003955aa3d0bbea0cfa62cfc7cb9e8930f5))
* **integration-test:** read the router fee at the latest block ([008fc37](https://github.com/propeller-heads/tycho/commit/008fc37f6c01cb08635c3acc218d1f9f037ef728)), closes [erigon#22533](https://github.com/propeller-heads/erigon/issues/22533)
* **integration-test:** read the router fee at the latest block ([#1743](https://github.com/propeller-heads/tycho/issues/1743)) ([f8985dd](https://github.com/propeller-heads/tycho/commit/f8985dd7a66cfe81b91fd5f0b182396d43ca6b5c))

## [0.502.1](https://github.com/propeller-heads/tycho/compare/0.502.0...0.502.1) (2026-11-05)


### Bug Fixes

* **integration-test:** execute etherfi and lido_v4 in the next block ([0251993](https://github.com/propeller-heads/tycho/commit/0251993e525df7e0633ccb7a4a3d99278bfd15f5))
* **integration-test:** execute every apply_block protocol in the next block ([f01bdc4](https://github.com/propeller-heads/tycho/commit/f01bdc4500d1b2c68c926d4d2443634d70a6f376))
* **integration-test:** execute native swaps in the block after the update ([92450e0](https://github.com/propeller-heads/tycho/commit/92450e084e855e3c6b6ea8c0073cddb9436e8af7))
* **integration-test:** execute only listed protocols in the next block ([c46f0bd](https://github.com/propeller-heads/tycho/commit/c46f0bdd86dc9c71778e93d36aff4b3480f6172e))
* **integration-test:** execute time-dependent protocols in the next block ([#1739](https://github.com/propeller-heads/tycho/issues/1739)) ([d8e7cfb](https://github.com/propeller-heads/tycho/commit/d8e7cfb02720cdbbe4aba07ac2ddf8e75ea3edd8))

## [0.502.0](https://github.com/propeller-heads/tycho/compare/0.501.0...0.502.0) (2026-11-05)


### Features

* **execution:** let any pool swap group carry a subsidy ([c0f98c0](https://github.com/propeller-heads/tycho/commit/c0f98c0a8ddfa927fe73f005f8bf8af815838581))
* **execution:** let any pool swap group carry a subsidy ([#1722](https://github.com/propeller-heads/tycho/issues/1722)) ([4212063](https://github.com/propeller-heads/tycho/commit/42120632fa3d64c92c4b7f2b659ae6d818a89fd9))

## [0.501.0](https://github.com/propeller-heads/tycho/compare/0.500.0...0.501.0) (2026-11-04)


### Features

* **integration-test:** select pAMM book feeds with --pamm ([2b447b9](https://github.com/propeller-heads/tycho/commit/2b447b9ce4364381baf82a30b55d8a5b5d79ea69))
* **integration-test:** select RFQ and pAMM book feeds separately ([#1736](https://github.com/propeller-heads/tycho/issues/1736)) ([d561642](https://github.com/propeller-heads/tycho/commit/d56164265a3ddb1213e3491a8a5eddf8dd00d7fb))


### Bug Fixes

* **integration-test:** keep RFQ credentials out of Debug output ([4a0ee47](https://github.com/propeller-heads/tycho/commit/4a0ee47b63d374ee700442911294bca5ed0c0575))

## [0.500.0](https://github.com/propeller-heads/tycho/compare/0.499.0...0.500.0) (2026-11-04)


### Features

* **execution:** register the Biconomy PropAMMExecutor on Base ([1ba2c6e](https://github.com/propeller-heads/tycho/commit/1ba2c6e4fe138cd2d7fe3628a7eb93ee8aa55ecd))
* **execution:** register the Biconomy PropAMMExecutor on Base ([#1725](https://github.com/propeller-heads/tycho/issues/1725)) ([250c232](https://github.com/propeller-heads/tycho/commit/250c232920159be2c7aec2bd3bd1923cca1d2aa6))
* **integration-test:** test biconomy on Base by default ([9f642db](https://github.com/propeller-heads/tycho/commit/9f642dbf08afd5b7aba18f6bce6c82351971b86d))

## [0.499.0](https://github.com/propeller-heads/tycho/compare/0.498.0...0.499.0) (2026-11-03)


### Features

* **client:** filter get_tokens by token address ([9335ede](https://github.com/propeller-heads/tycho/commit/9335ede795b6e25be30aac6c6ab9d4bd51240dbd))
* **client:** filter get_tokens by token address ([#1717](https://github.com/propeller-heads/tycho/issues/1717)) ([49e1e23](https://github.com/propeller-heads/tycho/commit/49e1e231e791e4923e77b2793e38f4fd88074ddd))

## [0.498.0](https://github.com/propeller-heads/tycho/compare/0.497.1...0.498.0) (2026-11-03)


### Features

* **test runner:** add opt-in strict mode and per-check report ([7b3d738](https://github.com/propeller-heads/tycho/commit/7b3d7386d5e6cb876401932ca94b7f69ba3067e0))
* **test runner:** add opt-in strict mode and per-check report ([#1719](https://github.com/propeller-heads/tycho/issues/1719)) ([d86d764](https://github.com/propeller-heads/tycho/commit/d86d7647a7842466758d3919b700a54bf3a1f0fa))

## [0.497.1](https://github.com/propeller-heads/tycho/compare/0.497.0...0.497.1) (2026-11-03)


### Bug Fixes

* **testing:** build the test-runner image from the lib submodules ([10f55f9](https://github.com/propeller-heads/tycho/commit/10f55f996078a6688db24a2fe1cdd0757984280f))
* **testing:** build the test-runner image from the lib submodules ([#1666](https://github.com/propeller-heads/tycho/issues/1666)) ([5fd2fd0](https://github.com/propeller-heads/tycho/commit/5fd2fd0e65854778e5f9c3d14022cf3414371828))
* **testing:** pin forge libs in the test-runner image ([9183669](https://github.com/propeller-heads/tycho/commit/918366942198804ccdc3bbe0c0b6be9666515827))

## [0.497.0](https://github.com/propeller-heads/tycho/compare/0.496.2...0.497.0) (2026-11-03)


### Features

* **router-trades:** add volume and swaps by protocol panels ([8a3ba87](https://github.com/propeller-heads/tycho/commit/8a3ba87db5877ebcb9f3802680d480b36eff774e))
* **router-trades:** add volume and swaps by protocol panels ([#1723](https://github.com/propeller-heads/tycho/issues/1723)) ([b5266a6](https://github.com/propeller-heads/tycho/commit/b5266a6ae1e1823b8c5ce17d92360e4887e6894f))


### Bug Fixes

* **ekubo-v3:** recognise SignedExclusiveSwap v3.3 on Ethereum ([ff3bdb5](https://github.com/propeller-heads/tycho/commit/ff3bdb58a2e63459d456bb4dbd7e6d2001002e75))
* **ekubo-v3:** recognise SignedExclusiveSwap v3.3 on Ethereum ([#1724](https://github.com/propeller-heads/tycho/issues/1724)) ([7e40529](https://github.com/propeller-heads/tycho/commit/7e4052968d4a145095fbd2ef6bd53ae9c2e5900b))

## [0.496.2](https://github.com/propeller-heads/tycho/compare/0.496.1...0.496.2) (2026-11-03)

## [0.496.1](https://github.com/propeller-heads/tycho/compare/0.496.0...0.496.1) (2026-11-02)


### Bug Fixes

* **deps:** drop stale RUSTSEC-2026-0049 audit ignore ([ceac560](https://github.com/propeller-heads/tycho/commit/ceac560242b746b1f86fd4073adbafbbb23de8b2))
* **deps:** ignore zip advisory RUSTSEC-2026-0429 ([f9a0644](https://github.com/propeller-heads/tycho/commit/f9a06443c27a51046c68883eeff18c0072829ef3))
* **deps:** ignore zip advisory RUSTSEC-2026-0429, drop stale 0049 ([#1715](https://github.com/propeller-heads/tycho/issues/1715)) ([b403197](https://github.com/propeller-heads/tycho/commit/b40319705e6faa5e3e4b885fc6e967b0d3be6acf))

## [0.496.0](https://github.com/propeller-heads/tycho/compare/0.495.2...0.496.0) (2026-11-02)


### Features

* add Biconomy PropAMM venue on Base ([#1575](https://github.com/propeller-heads/tycho/issues/1575)) ([bc070d9](https://github.com/propeller-heads/tycho/commit/bc070d9aaa464936c1865ef3780f1eb5371c7835))
* **execution:** route the Biconomy venue on Base through PropAMMExecutor ([b2c4aad](https://github.com/propeller-heads/tycho/commit/b2c4aad331b375890305a24ba0361aa82b7ed1b9))
* **simulation:** add the Biconomy venue state ([066103f](https://github.com/propeller-heads/tycho/commit/066103f8574e79ecd8bd645793cbb2ac89b86f6d))
* **simulation:** keep Biconomy boards dark when the provider stops serving ([8e027bc](https://github.com/propeller-heads/tycho/commit/8e027bc11ed1d5aa13ede6c4c588a76a82871e07))
* **substreams:** index the Biconomy venue on Base ([15ca032](https://github.com/propeller-heads/tycho/commit/15ca0327bf47100aafaed63d97019c63d98b3d7e))
* **substreams:** track 10 tokenized stocks through the B20 layout ([da885cd](https://github.com/propeller-heads/tycho/commit/da885cd3f30e8a5502ce7b793488c4bcfc0107d3))
* **substreams:** track Biconomy provider state and inventory balances ([4fc67d6](https://github.com/propeller-heads/tycho/commit/4fc67d6281ac31253dca332b2eb41acc50ce947e))
* **substreams:** track EURC, USDT, cbETH, wstETH and AERO ([52b3ee7](https://github.com/propeller-heads/tycho/commit/52b3ee7fa1ce2485ef289d58115724dd64b40d35))


### Bug Fixes

* **execution:** reject consecutive swaps on the same Biconomy venue ([97c1ce1](https://github.com/propeller-heads/tycho/commit/97c1ce12ada5ac1d19e08f72e560080beac16dce))
* **simulation:** match the venue on limits, executor approval and spot price ([c6acc64](https://github.com/propeller-heads/tycho/commit/c6acc646701b4559973f55366ffa48ec0648c928))
* **simulation:** price Biconomy pool swaps on the forward merge ([de421e4](https://github.com/propeller-heads/tycho/commit/de421e48cc13684d9122ae8a2f1bf10e141b2db9))
* **substreams:** create the Biconomy component without contracts ([525b3ba](https://github.com/propeller-heads/tycho/commit/525b3baa31f996e0782496c8255459c8a2e9bef2))
* **substreams:** one storage pass per tx, and fail on a missed creation ([1ba29f9](https://github.com/propeller-heads/tycho/commit/1ba29f9fa4ac1b6a0b570e613cd6ed78e8add42d))
* **substreams:** track the new AERO through Solady's ERC20 slots ([f06b4d2](https://github.com/propeller-heads/tycho/commit/f06b4d2c00cbb9585795c550006eaa8c117f2e97))
* **testing:** map the biconomy protocol to its runtime fixture ([1119bb2](https://github.com/propeller-heads/tycho/commit/1119bb2f6eb5d41e9e4fbca71988bc028cb9cc3c))

## [0.495.2](https://github.com/propeller-heads/tycho/compare/0.495.1...0.495.2) (2026-11-02)


### Bug Fixes

* **common:** make Bytes to integer conversions fallible ([5b21613](https://github.com/propeller-heads/tycho/commit/5b216133b8f6b69e14775e7a1fff9c4924820ea7))
* **common:** make Bytes to integer conversions fallible ([#1706](https://github.com/propeller-heads/tycho/issues/1706)) ([5722600](https://github.com/propeller-heads/tycho/commit/5722600c82227b4ef18d5128855ff7004bf7bcd2))

## [0.495.1](https://github.com/propeller-heads/tycho/compare/0.495.0...0.495.1) (2026-11-02)


### Bug Fixes

* **client:** keep stale synchronizers stale while replaying old blocks ([d081be1](https://github.com/propeller-heads/tycho/commit/d081be15cc22d80d908c321f445e4c4491365e81))
* **client:** lower fast-chain stale threshold and honour startup_timeout ([c2b69e8](https://github.com/propeller-heads/tycho/commit/c2b69e8e69a719a5724857166e5d7cf461c33fe9))
* **client:** stop stale synchronizers holding each round ([939afe9](https://github.com/propeller-heads/tycho/commit/939afe9423116e2707054ff09f0f1dad4e32a1b8))
* **client:** stop stale synchronizers holding each round ([#1708](https://github.com/propeller-heads/tycho/issues/1708)) ([568de76](https://github.com/propeller-heads/tycho/commit/568de76f43496c5a1f9367a5c3e5882a6fe70071))

## [0.495.0](https://github.com/propeller-heads/tycho/compare/0.494.0...0.495.0) (2026-10-31)


### ⚠ BREAKING CHANGES

* **simulation:** continue a fill on the same pair of a used RFQ venue (#1588)
* **simulation:** continue a fill on the same pair of an all-pairs venue

### Features

* **simulation:** add the marginal price of a level ladder ([8d57114](https://github.com/propeller-heads/tycho/commit/8d57114220171e0d038070878dfce6df7f946621))
* **simulation:** continue a fill in the price level stream state ([7668512](https://github.com/propeller-heads/tycho/commit/766851293bf11f43e4d9339b332ea72987d700ce))
* **simulation:** continue a fill in the price level stream state ([#1702](https://github.com/propeller-heads/tycho/issues/1702)) ([9412060](https://github.com/propeller-heads/tycho/commit/941206049d0135cc8248ff3a84c79d2a8bc9acc8))
* **simulation:** continue a fill on the same pair of a used RFQ venue ([#1588](https://github.com/propeller-heads/tycho/issues/1588)) ([e115852](https://github.com/propeller-heads/tycho/commit/e115852a7e50e8e0dff816c7721df72abb6cb880))
* **simulation:** continue a fill on the same pair of an all-pairs venue ([b5c62bb](https://github.com/propeller-heads/tycho/commit/b5c62bb49855e6fd79ca01a30d9176eb6e764bef))
* **simulation:** price the RFQ books after a fill ([0dbd252](https://github.com/propeller-heads/tycho/commit/0dbd252c419c02db60bd224121fc89cb388bdd6d))

## [0.494.0](https://github.com/propeller-heads/tycho/compare/0.493.0...0.494.0) (2026-10-30)


### Features

* **execution:** register the redeployed Liquorice executors ([3814a15](https://github.com/propeller-heads/tycho/commit/3814a1561c6216b4b4d48e9fd08bce15abc6fb68))
* **execution:** register the redeployed Liquorice executors ([#1695](https://github.com/propeller-heads/tycho/issues/1695)) ([2f13ebd](https://github.com/propeller-heads/tycho/commit/2f13ebdebbe02b3c02bceed1d65376bfbc11aa32))
* **indexer:** count client subscribers removed for a full channel ([7f3ddc6](https://github.com/propeller-heads/tycho/commit/7f3ddc676ca414527b749495372ea8315a250d4c))
* **indexer:** log the websocket subscription of a removed client ([4fb36fe](https://github.com/propeller-heads/tycho/commit/4fb36fe558bae7f42f86eff9ee34a970ba666807))


### Bug Fixes

* **indexer:** remove a slow websocket client instead of waiting for it ([6c5cd8c](https://github.com/propeller-heads/tycho/commit/6c5cd8c3dd09a5392a7bdece99cef93c5e82ab02))

## [0.493.0](https://github.com/propeller-heads/tycho/compare/0.492.1...0.493.0) (2026-10-30)


### Features

* **execution:** export group_swaps and SwapGroup ([eb654d8](https://github.com/propeller-heads/tycho/commit/eb654d8ab20b6770c0c4dd7d9f5c20cbeef143d7))
* **execution:** export group_swaps and SwapGroup ([#1696](https://github.com/propeller-heads/tycho/issues/1696)) ([68c2579](https://github.com/propeller-heads/tycho/commit/68c2579748923bc987b9aaf9d959e60f5579920a))

## [0.492.1](https://github.com/propeller-heads/tycho/compare/0.492.0...0.492.1) (2026-10-30)


### Bug Fixes

* block Fluid pools that have paused swaps ([07b87c3](https://github.com/propeller-heads/tycho/commit/07b87c31c4c91cebefec6bb6ef4b37d183e5d890))
* block Fluid pools that have paused swaps ([#1709](https://github.com/propeller-heads/tycho/issues/1709)) ([1e22d7d](https://github.com/propeller-heads/tycho/commit/1e22d7dc048ec0a53c59bb2d638ab783528638ee))

## [0.492.0](https://github.com/propeller-heads/tycho/compare/0.491.1...0.492.0) (2026-10-29)


### Features

* **ethereum:** add batch eth_call to EthereumRpcClient ([8911a17](https://github.com/propeller-heads/tycho/commit/8911a175aa9999addc55cdeb1ec4bd05e1ffca29))
* **ethereum:** add OnChainTokenOwners holder finder ([00cd1af](https://github.com/propeller-heads/tycho/commit/00cd1af9188665bab8070b748947a737512201bb))


### Bug Fixes

* **ethereum:** read all holder candidates in one batch in OnChainTokenOwners ([e3db554](https://github.com/propeller-heads/tycho/commit/e3db554b3f896137a178bd60d43bfa18edac5c19))
* **indexer:** check a pool's id before its contract addresses ([4d6f728](https://github.com/propeller-heads/tycho/commit/4d6f7280005d8df5240d39cbfa4c340fe61ef6d9))
* **indexer:** verify token holders on-chain in analyze-tokens ([70bdaa6](https://github.com/propeller-heads/tycho/commit/70bdaa6ccc5bb18e1c11c721c14ccac4aabe3b5f))

## [0.491.1](https://github.com/propeller-heads/tycho/compare/0.491.0...0.491.1) (2026-10-29)


### Bug Fixes

* **client:** back off background snapshots per extractor ([74cdcd6](https://github.com/propeller-heads/tycho/commit/74cdcd6d9119275141ec73d03eb0b0b805f12beb))
* **client:** back off background snapshots per extractor ([#1698](https://github.com/propeller-heads/tycho/issues/1698)) ([36668a7](https://github.com/propeller-heads/tycho/commit/36668a79b224e5de3e4ace225538266f08bdf92a))

## [0.491.0](https://github.com/propeller-heads/tycho/compare/0.490.1...0.491.0) (2026-10-29)


### Features

* **execution:** add the Robinhood PancakeSwap Infinity CL executor ([344515c](https://github.com/propeller-heads/tycho/commit/344515c7e916b572d80ddb7bed84595ce0f2bcae))
* **execution:** add the Robinhood PancakeSwap Infinity CL executor ([#1699](https://github.com/propeller-heads/tycho/issues/1699)) ([73e50ce](https://github.com/propeller-heads/tycho/commit/73e50ce08d48f9bd549200ae73775c0ea7cdd7e8))

## [0.490.1](https://github.com/propeller-heads/tycho/compare/0.490.0...0.490.1) (2026-10-28)


### Bug Fixes

* **storage:** rank token owners by numeric balance ([d089a58](https://github.com/propeller-heads/tycho/commit/d089a5872dc71d33ae09d4e8c4b14f7716ee076f))

## [0.490.0](https://github.com/propeller-heads/tycho/compare/0.489.0...0.490.0) (2026-10-28)


### Features

* **execution:** add AeroBasicExecutor for aero_basic pools ([d9e4ef4](https://github.com/propeller-heads/tycho/commit/d9e4ef4ce7945d97854a9b33d7d670b8b0613b1f))
* **execution:** register aero_cl on the existing CL executors ([3dd49ee](https://github.com/propeller-heads/tycho/commit/3dd49ee05d23562a4d1ca7fa71e888cd9356f20b))
* **execution:** route aero_cl swaps through the Slipstreams encoder ([4a055a7](https://github.com/propeller-heads/tycho/commit/4a055a7cf12f87c6c375c10954ded5716143c39b))
* integrate AERO v1.1 aero_cl and aero_basic pools ([#1694](https://github.com/propeller-heads/tycho/issues/1694)) ([3eea1f3](https://github.com/propeller-heads/tycho/commit/3eea1f327445047fa2c61d7533fe59cee66070a3))
* **integration-test:** test aero_cl and aero_basic pools ([ca4865d](https://github.com/propeller-heads/tycho/commit/ca4865d602c7735d293d701a805f067305ab4244))
* **simulation:** add aero_basic native simulation ([72f6504](https://github.com/propeller-heads/tycho/commit/72f6504725d06e52436027a4259c652b4d0ad58c))
* **simulation:** simulate aero_cl pools with the AERO swap hook fee ([15c4459](https://github.com/propeller-heads/tycho/commit/15c445914cb9e0adcbc0f00b4d329e3a9a8142d9))
* **substreams:** index AERO v1.1 basic pools ([e3f669e](https://github.com/propeller-heads/tycho/commit/e3f669ebd4ea0ebb3c920ae089450fcdd594f17a))
* **substreams:** index AERO v1.1 CL pools ([3c1c8da](https://github.com/propeller-heads/tycho/commit/3c1c8da38b2b07911269608eb9e06e49006606c3))


### Bug Fixes

* **execution:** pass forge fmt and Slither on the AeroBasicExecutor PR ([2291c08](https://github.com/propeller-heads/tycho/commit/2291c080405fbe019554e4c13dd3437f09fcca8b))

## [0.489.0](https://github.com/propeller-heads/tycho/compare/0.488.0...0.489.0) (2026-10-28)


### Features

* expose the HTTP poll feed, book helpers and the SwapEncoder trait ([#1689](https://github.com/propeller-heads/tycho/issues/1689)) ([978940e](https://github.com/propeller-heads/tycho/commit/978940e27d77eb05ce2d3386cb5e78692f8266ea))
* **snapshot-feed:** expose default_ws_feed_config and document HttpSource ([4cb995e](https://github.com/propeller-heads/tycho/commit/4cb995eae828abba8ab9d87f59dbf4d0ebccc6b8))
* **tycho-execution:** make the SwapEncoder trait public ([dc62016](https://github.com/propeller-heads/tycho/commit/dc6201603bb143f71ad2e2c332409afff3999e0b))
* **tycho-simulation:** expose the HTTP poll feed and book helpers ([ac7794b](https://github.com/propeller-heads/tycho/commit/ac7794b65b9f8e094a915d1305fe2959de0a3a98))

## [0.488.0](https://github.com/propeller-heads/tycho/compare/0.487.0...0.488.0) (2026-10-28)


### Features

* **execution:** add the Native and Liquorice fallback executors ([ca0dbc6](https://github.com/propeller-heads/tycho/commit/ca0dbc6d257314ef83e016dda76a74efd3544235))
* **execution:** add the Native and Liquorice fallback executors ([#1670](https://github.com/propeller-heads/tycho/issues/1670)) ([cba1603](https://github.com/propeller-heads/tycho/commit/cba1603402405c5cd173ca1032c632cbcfdb5f08))


### Bug Fixes

* **execution:** give the Liquorice fallback config its venue addresses ([89695c7](https://github.com/propeller-heads/tycho/commit/89695c7b2f7398e01020465ff8ed16e43394aba8))

## [0.487.0](https://github.com/propeller-heads/tycho/compare/0.486.0...0.487.0) (2026-10-28)


### Features

* **bebop:** split the pricing stream from the book assembly ([4f44df5](https://github.com/propeller-heads/tycho/commit/4f44df5c5827d6dbe165b2fdeb4729d1585ad696))
* **book:** expose book parts that venue price types are built from ([39142e9](https://github.com/propeller-heads/tycho/commit/39142e9ad100201dc054958bbdb2ed7ebb069a00))
* **hashflow:** split the price poll from the book assembly ([465f159](https://github.com/propeller-heads/tycho/commit/465f1599c75a4215df29738ccc3fff9a0967ff74))
* **metric:** split the price poll from the book assembly ([b5267c0](https://github.com/propeller-heads/tycho/commit/b5267c0eca03ab0bf0e6d0bd1aa8d8649e8343ce))
* **snapshot-feed:** let other crates implement a WebSocket source ([37b5247](https://github.com/propeller-heads/tycho/commit/37b5247719bcdb310163789f86a02b570eab2190))
* **tycho-simulation:** give each assembler its own builder ([db4790e](https://github.com/propeller-heads/tycho/commit/db4790e6a805c25aa4cb1c4117e87e98a4ee5de1))
* **tycho-simulation:** split RFQ and Metric feeds into prices and books ([#1685](https://github.com/propeller-heads/tycho/issues/1685)) ([f89e72d](https://github.com/propeller-heads/tycho/commit/f89e72d9c086d2a14e55601c869d9d0ed167c40f))


### Bug Fixes

* **bebop:** pick the USD conversion pair in a fixed order ([2e919cc](https://github.com/propeller-heads/tycho/commit/2e919ccfc02a8d9ce741f4b30d5a7d2a5e691300))
* **hashflow:** share one HTTP client between quote and levels ([0f4de90](https://github.com/propeller-heads/tycho/commit/0f4de9011cde35c56027d7afbf813cd57e521de4))

## [0.486.0](https://github.com/propeller-heads/tycho/compare/0.485.1...0.486.0) (2026-10-27)


### Features

* **integration-test:** add a Grafana dashboard for pAMM simulation quality ([4c5bd57](https://github.com/propeller-heads/tycho/commit/4c5bd5702658db87b6a4bd1a697715058ed0d855))
* **integration-test:** simulate price level swaps with the stream's overrides ([7f956cc](https://github.com/propeller-heads/tycho/commit/7f956cc6610dea869ba6cd6b6c48ff4c6d9ca2dc))
* **integration-test:** simulate price level swaps with the stream's overrides ([#1673](https://github.com/propeller-heads/tycho/issues/1673)) ([8dcb726](https://github.com/propeller-heads/tycho/commit/8dcb72683e1452e9753b282df2cf4ddcc13477de))

## [0.485.1](https://github.com/propeller-heads/tycho/compare/0.485.0...0.485.1) (2026-10-27)


### Bug Fixes

* **indexer:** add a zstd level 1 compressor for state answers ([ce64e8a](https://github.com/propeller-heads/tycho/commit/ce64e8a93aac8304635ece25cbf3baa9c18d5586))
* **indexer:** compress state answers at zstd level 1 ([d5d79ec](https://github.com/propeller-heads/tycho/commit/d5d79ec0027a3ce72a5a29980a86d634fc3ce602))
* **indexer:** compress state answers at zstd level 1 ([#1676](https://github.com/propeller-heads/tycho/issues/1676)) ([17407bd](https://github.com/propeller-heads/tycho/commit/17407bdce246b96092ee523d2a7b16551ac04c81))

## [0.485.0](https://github.com/propeller-heads/tycho/compare/0.484.0...0.485.0) (2026-10-27)


### Features

* **ekubo-v3:** index the new SignedExclusiveSwap on Ethereum ([7105518](https://github.com/propeller-heads/tycho/commit/71055188c771af4470f3460dbca704a8aececd24))
* **ekubo-v3:** index the new SignedExclusiveSwap on Ethereum ([#1687](https://github.com/propeller-heads/tycho/issues/1687)) ([7850994](https://github.com/propeller-heads/tycho/commit/7850994e4c8a0eba59f28c49e1776e30f0868fc1))

## [0.484.0](https://github.com/propeller-heads/tycho/compare/0.483.0...0.484.0) (2026-10-27)


### Features

* **indexer:** push jemalloc heap profiles to Pyroscope ([4ba4384](https://github.com/propeller-heads/tycho/commit/4ba4384b62f4fcadec3e574aa1b45e5f3a9924d8))
* **indexer:** upgrade jemalloc and push heap profiles to Pyroscope ([#1674](https://github.com/propeller-heads/tycho/issues/1674)) ([edc3c8d](https://github.com/propeller-heads/tycho/commit/edc3c8df1726ccc46dab480a13a270185db8c521))

## [0.483.0](https://github.com/propeller-heads/tycho/compare/0.482.5...0.483.0) (2026-10-27)


### Features

* **indexer:** add the chains to the default profile name ([3723459](https://github.com/propeller-heads/tycho/commit/37234598f399768c7eb3ad6a66d13431438b7d93))
* **indexer:** label profiles with the ENVIRONMENT variable ([4f771cf](https://github.com/propeller-heads/tycho/commit/4f771cf7ac7a3306c7ce42324dce33d23fab443e))
* **indexer:** label profiles with the OpenTelemetry resource attributes ([311715a](https://github.com/propeller-heads/tycho/commit/311715a7539df401c68110f5a13f3cf2c638eb8f))
* **indexer:** push continuous CPU profiles to Pyroscope ([6842575](https://github.com/propeller-heads/tycho/commit/684257561597f0036c4d53ba62a2eb6c10b78e36))
* **indexer:** push continuous CPU profiles to Pyroscope ([#1668](https://github.com/propeller-heads/tycho/issues/1668)) ([5c37180](https://github.com/propeller-heads/tycho/commit/5c3718068eb5b1aef17731e35ba00f13b56dc710))


### Bug Fixes

* **deps:** bump pyroscope to 2.1.2 for the ruzstd advisory ([0434386](https://github.com/propeller-heads/tycho/commit/04343867568bb90088b6985fd3b250e043d5a7b2))
* **indexer:** name default profiles after the first chain only ([3c05197](https://github.com/propeller-heads/tycho/commit/3c051970a5cf877e28612db76646e3e34bc7ce23))
* **indexer:** reject a bad Pyroscope sample rate instead of crashing ([17f96f7](https://github.com/propeller-heads/tycho/commit/17f96f7181fb5da675d9c67ea6e2d9921c344d00))

## [0.482.5](https://github.com/propeller-heads/tycho/compare/0.482.4...0.482.5) (2026-10-26)


### Bug Fixes

* **execution:** follow Liquorice to its current settlement contract ([2ccf50a](https://github.com/propeller-heads/tycho/commit/2ccf50ac810610e65c0634dfad1bcb7e1432a3ec))
* **execution:** follow Liquorice to its current settlement contract ([#1487](https://github.com/propeller-heads/tycho/issues/1487)) ([ff895d8](https://github.com/propeller-heads/tycho/commit/ff895d841517fd4bfaf9e503eda556870bb4271b))
* **execution:** give the Liquorice fallback encoder its venue config ([2f06f3d](https://github.com/propeller-heads/tycho/commit/2f06f3d0f3b4e512667e2cd95fd3ec85efa6b82b))
* **execution:** read the Liquorice settle selectors from one place ([39dd0ca](https://github.com/propeller-heads/tycho/commit/39dd0cac133e5efa8c371104eda2ffe7bec3a676))

## [0.482.4](https://github.com/propeller-heads/tycho/compare/0.482.3...0.482.4) (2026-10-26)


### Bug Fixes

* **deps:** move to zstd 0.14.3 for the zstd security advisories ([4627fcf](https://github.com/propeller-heads/tycho/commit/4627fcf42f952a15d6965cd4d14b7b2865c2dbec))
* **deps:** move to zstd 0.14.3 for the zstd security advisories ([#1681](https://github.com/propeller-heads/tycho/issues/1681)) ([81a3dd9](https://github.com/propeller-heads/tycho/commit/81a3dd92535ec5fcd80aed720061b6af7cd4b47d))

## [0.482.3](https://github.com/propeller-heads/tycho/compare/0.482.2...0.482.3) (2026-10-26)


### Bug Fixes

* **deps:** ignore crypto-bigint advisory RUSTSEC-2026-0387 ([4bc674c](https://github.com/propeller-heads/tycho/commit/4bc674cad2c48db9ee4d7d6160d937034bdb51a9))
* **deps:** ignore crypto-bigint advisory RUSTSEC-2026-0387 ([#1679](https://github.com/propeller-heads/tycho/issues/1679)) ([4b7eeb6](https://github.com/propeller-heads/tycho/commit/4b7eeb66e1e09c6b2e511fc999e61b5d46779e76))

## [0.482.2](https://github.com/propeller-heads/tycho/compare/0.482.1...0.482.2) (2026-10-23)


### Bug Fixes

* **deps:** bump ctutils to 0.4.4 for RUSTSEC-2026-0385 ([f7e4c79](https://github.com/propeller-heads/tycho/commit/f7e4c79eb301f4849b6e978891a2834eaf5c8def))
* **deps:** bump ctutils to 0.4.4 for RUSTSEC-2026-0385 ([#1675](https://github.com/propeller-heads/tycho/issues/1675)) ([0257176](https://github.com/propeller-heads/tycho/commit/02571767e045b266e1e355797076a3c92142aa50))

## [0.482.1](https://github.com/propeller-heads/tycho/compare/0.482.0...0.482.1) (2026-10-23)


### Bug Fixes

* **substreams:** skip Arc V4 account initialization ([09c2227](https://github.com/propeller-heads/tycho/commit/09c22279b0598e3962d38d2a99914b5641349c38))
* **substreams:** skip Arc V4 account initialization ([#1672](https://github.com/propeller-heads/tycho/issues/1672)) ([e63ef36](https://github.com/propeller-heads/tycho/commit/e63ef3674b01ca5eff5f314fa8181590f610b53f))

## [0.482.0](https://github.com/propeller-heads/tycho/compare/0.481.0...0.482.0) (2026-10-23)


### Features

* **simulation:** attach Titan's simulated pre-state to a pAMM state ([a223801](https://github.com/propeller-heads/tycho/commit/a223801fd96b39348aeadd15ca2c14d594a9dbff))
* **simulation:** attach Titan's simulation overrides to price level states ([#1598](https://github.com/propeller-heads/tycho/issues/1598)) ([7d3edb7](https://github.com/propeller-heads/tycho/commit/7d3edb70cc06a1b725b65db2b18aa0684c5dca34))


### Bug Fixes

* **simulation:** apply the overrides budget to newer copies too ([904408c](https://github.com/propeller-heads/tycho/commit/904408c1e431e9bb6c6771b2230a65aa0a937dad))
* **simulation:** bound the overrides buffer by size and count every skipped case ([7bc6846](https://github.com/propeller-heads/tycho/commit/7bc684682dffae86a1646802622faac0557f083e))
* **simulation:** drop a cap that cannot bind, and docs that describe deleted code ([24709fc](https://github.com/propeller-heads/tycho/commit/24709fce7d094085b6dde11f115dce723bd9ca97))
* **test:** override only the block's number and timestamp before a block ([6f31f35](https://github.com/propeller-heads/tycho/commit/6f31f3520dda21d73db4737107de86e4168a18c6))
* **test:** read the parent's state throughout a before-block simulation ([6731828](https://github.com/propeller-heads/tycho/commit/67318288363b22d26e039a6c4d302a20f280a7dc))

## [0.481.0](https://github.com/propeller-heads/tycho/compare/0.480.0...0.481.0) (2026-10-22)


### Features

* **indexer:** record entity cache copies of held entries ([dd46d58](https://github.com/propeller-heads/tycho/commit/dd46d584360c44002e6de4e8aba60d4f28c4f034))


### Performance Improvements

* **indexer:** hold no cache entry while a large answer waits ([2221137](https://github.com/propeller-heads/tycho/commit/2221137808811cdd8e5bba091bab5117844c4690))
* **indexer:** write cached contract state answers without copies ([3d9fa2d](https://github.com/propeller-heads/tycho/commit/3d9fa2dcf3c90bd6af256db876ed6b9a28046708))
* **indexer:** write cached protocol state answers without copies ([edc7c88](https://github.com/propeller-heads/tycho/commit/edc7c889129d699c1e4fe53b0a40f1d781f172c3))

## [0.480.0](https://github.com/propeller-heads/tycho/compare/0.479.1...0.480.0) (2026-10-22)


### Features

* **execution:** encode cyclical solutions without their subsidy ([87f8541](https://github.com/propeller-heads/tycho/commit/87f85412bbaeac31cb77ab2345666a034631b51a))
* **execution:** encode subsidized swaps ([9e28b10](https://github.com/propeller-heads/tycho/commit/9e28b1060b92aa652e6702bfae06bb935290fcff)), closes [#1642](https://github.com/propeller-heads/tycho/issues/1642)
* **execution:** encode subsidized swaps ([#1659](https://github.com/propeller-heads/tycho/issues/1659)) ([1df1586](https://github.com/propeller-heads/tycho/commit/1df158624990aa352360d869cd53ad77e4ab3374))


### Bug Fixes

* **execution:** tell apart subsidy output errors ([bee6e76](https://github.com/propeller-heads/tycho/commit/bee6e76ddabc48df6968cb38f71f72288580599b))

## [0.479.1](https://github.com/propeller-heads/tycho/compare/0.479.0...0.479.1) (2026-10-22)


### Bug Fixes

* **ekubo-v3:** rebuild MEV-capture pool when the starting tick moves ([bea6314](https://github.com/propeller-heads/tycho/commit/bea6314cd07824710900e0fb2759dba233be6d64))
* **ekubo-v3:** rebuild MEV-capture pool when the starting tick moves ([#1664](https://github.com/propeller-heads/tycho/issues/1664)) ([7e00bf5](https://github.com/propeller-heads/tycho/commit/7e00bf583cb5c4738a6ae344b285756f83a17492))

## [0.479.0](https://github.com/propeller-heads/tycho/compare/0.478.0...0.479.0) (2026-10-22)


### Features

* **storage:** add pool checkout span and wait histogram ([b4c3bcc](https://github.com/propeller-heads/tycho/commit/b4c3bcc163a25d465c7ec943331905ae6dd7d407))
* **storage:** add RawJson for unparsed jsonb columns ([97bcdb1](https://github.com/propeller-heads/tycho/commit/97bcdb18abc889078c13b3ca4158d9ee4a997403))
* **storage:** decode traced entry points after returning the connection ([a7defc0](https://github.com/propeller-heads/tycho/commit/a7defc0c9c9a8e2c06be9e1bdc1702cbbf6ffd12))
* **storage:** export pool status gauges ([b004044](https://github.com/propeller-heads/tycho/commit/b004044c42204e918f163c39b92f4290a7f79f9a))

## [0.478.0](https://github.com/propeller-heads/tycho/compare/0.477.0...0.478.0) (2026-10-22)


### Features

* **execution:** encode pancakeswap_infinity_cl_hooks swaps ([1245f79](https://github.com/propeller-heads/tycho/commit/1245f79384f2883637bfe8d1d79a08057159bfa1))
* PancakeSwap Infinity CLAlphaHook pools on BSC ([#1605](https://github.com/propeller-heads/tycho/issues/1605)) ([9b6fa4e](https://github.com/propeller-heads/tycho/commit/9b6fa4e9b896c1839665b418ccfe2fe028309c9b))
* **simulation:** add a native CLAlphaHook handler for Infinity pools ([d527b7d](https://github.com/propeller-heads/tycho/commit/d527b7d89c33e7d7cbffd0194dce146a9b84d9c4))
* **simulation:** charge CLAlphaHook swaps the measured hook gas ([3b0ce22](https://github.com/propeller-heads/tycho/commit/3b0ce225acbf842c45d670fae7ed759e5e667f0e))
* **substreams:** index CLAlphaHook pools on BSC ([8664ced](https://github.com/propeller-heads/tycho/commit/8664ced908a00e12e3c0e9138ec0ba8aa5b77631))
* **testing:** register pancakeswap_infinity_cl_hooks in test consumers ([db457e0](https://github.com/propeller-heads/tycho/commit/db457e06ad4cb3415ff2338680428adf3cf2172c))


### Bug Fixes

* **simulation:** gate CLAlphaHook pools on the last block's timestamp ([4a46830](https://github.com/propeller-heads/tycho/commit/4a46830321c71ffc5c90045d5c8515f1fc6273c7))
* **simulation:** never decode an Infinity hooks pool as hookless ([bb29a84](https://github.com/propeller-heads/tycho/commit/bb29a84868757de1aaa10ac809c9056c44cca1a2))
* **simulation:** refuse query_pool_swap while a hook disables swaps ([16156a3](https://github.com/propeller-heads/tycho/commit/16156a32553665cfd6b1a715755c5a7952233f74))
* **testing:** copy sibling proto dirs into the harness image ([c19e204](https://github.com/propeller-heads/tycho/commit/c19e20439d887fc8a6467892a5d01c21d1074cff))

## [0.477.0](https://github.com/propeller-heads/tycho/compare/0.476.0...0.477.0) (2026-10-22)


### Features

* **execution:** add TychoSubsidizingExecutor ([26a304c](https://github.com/propeller-heads/tycho/commit/26a304c6f2acc16324b396f2dbab144af844d954))
* **execution:** add TychoSubsidizingExecutor ([#1642](https://github.com/propeller-heads/tycho/issues/1642)) ([b246422](https://github.com/propeller-heads/tycho/commit/b246422d90bb95ad6d5f2d67d4ccf1fd8149ab1c))
* **execution:** model TychoSubsidizingExecutor ([a44e521](https://github.com/propeller-heads/tycho/commit/a44e5216b884c71f5c7cc368f4f64f09b8a94a7f))


### Bug Fixes

* **execution:** address subsidy wrapper contract review ([90f92d3](https://github.com/propeller-heads/tycho/commit/90f92d3897daa6226bade258fe998a0f7b4ae54d))
* **execution:** address subsidy wrapper model review ([da5dc27](https://github.com/propeller-heads/tycho/commit/da5dc2760eb60a8c077ff47cb4471ba67733fc32))

## [0.476.0](https://github.com/propeller-heads/tycho/compare/0.475.1...0.476.0) (2026-10-22)


### Features

* **execution:** prepare Metric fallbacks on Polygon ([a5c8342](https://github.com/propeller-heads/tycho/commit/a5c8342253d041a12d27e8e5aec11575a12bc45a))
* **execution:** support Metric fallbacks on Polygon ([#1655](https://github.com/propeller-heads/tycho/issues/1655)) ([7d3673a](https://github.com/propeller-heads/tycho/commit/7d3673a72fe97601bfe1aee92b45d64d11ffb659))

## [0.475.1](https://github.com/propeller-heads/tycho/compare/0.475.0...0.475.1) (2026-10-21)


### Bug Fixes

* **simulation:** report Bebop quote HTTP errors with status and body ([1e5d82e](https://github.com/propeller-heads/tycho/commit/1e5d82e803e6632404ce67fd3776df68f77cbe87))
* **simulation:** report Bebop quote HTTP errors with status and body ([#1652](https://github.com/propeller-heads/tycho/issues/1652)) ([3b3574c](https://github.com/propeller-heads/tycho/commit/3b3574c4852e1329d14fcc5243a473b4a903ab14))

## [0.475.0](https://github.com/propeller-heads/tycho/compare/0.474.0...0.475.0) (2026-10-21)


### Features

* **execution:** support Metric fallbacks on Arbitrum ([7011570](https://github.com/propeller-heads/tycho/commit/7011570e3a1f8c0e30a663c69c56efede278e4c4))
* **execution:** support Metric fallbacks on Arbitrum ([#1645](https://github.com/propeller-heads/tycho/issues/1645)) ([9f6d444](https://github.com/propeller-heads/tycho/commit/9f6d444142df6de85c6c9e250cf03d34d3e65cc3))


### Bug Fixes

* **router-trades:** name Arbitrum Metric fallback executor ([a9a51c2](https://github.com/propeller-heads/tycho/commit/a9a51c2793b789e348f67c3e8849a638d4df9f5f))

## [0.474.0](https://github.com/propeller-heads/tycho/compare/0.473.0...0.474.0) (2026-10-21)


### Features

* **execution:** add the Base and BSC EkuboV3Executor addresses ([40ed48b](https://github.com/propeller-heads/tycho/commit/40ed48b3f0c4eb79a416662a98f1f74e50f444ab))
* **execution:** configure EkuboV3Executor for Base and BSC ([6777488](https://github.com/propeller-heads/tycho/commit/67774889af59c345a2a8cb47fb01cc1ef84b006f))
* **execution:** configure EkuboV3Executor for Base and BSC ([#1644](https://github.com/propeller-heads/tycho/issues/1644)) ([8b76f45](https://github.com/propeller-heads/tycho/commit/8b76f45ae9587a2ad20cab44743207e5a317b8d5))


### Bug Fixes

* **execution:** register the Base and BSC EkuboV3Executor addresses ([027a456](https://github.com/propeller-heads/tycho/commit/027a4568105c4bce400ac6c28ab7f369b06eae13))

## [0.473.0](https://github.com/propeller-heads/tycho/compare/0.472.2...0.473.0) (2026-10-21)


### Features

* **simulation:** poll Metric every 2 s ([2fe0410](https://github.com/propeller-heads/tycho/commit/2fe0410b2ce73354d28bddee907fa756620e6c30))
* **simulation:** poll Metric every 5 s ([74d296d](https://github.com/propeller-heads/tycho/commit/74d296d80384db4a5b9d7645769c73210499ad5a))
* **simulation:** skip paused Metric pools and fetch quotes in batches ([64182a2](https://github.com/propeller-heads/tycho/commit/64182a2caa45fb69c709c5772d890633826e83cd))
* **simulation:** skip paused Metric pools and fetch quotes in batches ([2335f06](https://github.com/propeller-heads/tycho/commit/2335f069b8a27a68d35964f92f6ce0ee5b27e2f2))
* **simulation:** skip paused Metric pools and fetch quotes in batches ([#1638](https://github.com/propeller-heads/tycho/issues/1638)) ([8d6793f](https://github.com/propeller-heads/tycho/commit/8d6793fc6604feeec5195d1d75e99904489db851))


### Bug Fixes

* **integration-test:** execute price level venues directly ([49e5697](https://github.com/propeller-heads/tycho/commit/49e56973ee40377d2bec3925b51c3d69f3d39269))
* **integration-test:** execute price level venues directly ([#1639](https://github.com/propeller-heads/tycho/issues/1639)) ([3680b63](https://github.com/propeller-heads/tycho/commit/3680b6386a242682397b185e81062de046f0a88b))

## [0.472.2](https://github.com/propeller-heads/tycho/compare/0.472.1...0.472.2) (2026-10-21)


### Bug Fixes

* **deps:** resolve rustls-webpki and webpki-roots advisories ([47e9db0](https://github.com/propeller-heads/tycho/commit/47e9db0b776e7c34974a28318e874472d614c66d))
* **deps:** resolve rustls-webpki and webpki-roots advisories ([#1661](https://github.com/propeller-heads/tycho/issues/1661)) ([7bdea01](https://github.com/propeller-heads/tycho/commit/7bdea013449f96a52335d16b21b6919e3651903b))

## [0.472.1](https://github.com/propeller-heads/tycho/compare/0.472.0...0.472.1) (2026-10-20)


### Bug Fixes

* **client:** increase Arbitrum feed timeout ([ec44a95](https://github.com/propeller-heads/tycho/commit/ec44a955017bead5abaaf4f124f00ca0f47f3bdf))
* **client:** remove unnecessary comment ([a538afa](https://github.com/propeller-heads/tycho/commit/a538afa2ea7ae140f48deb893376d4d5c2bd5d47))

## [0.472.0](https://github.com/propeller-heads/tycho/compare/0.471.0...0.472.0) (2026-10-20)


### Features

* **simulation:** serve the Goliath, Stelaxis and ElZorro pAMMs ([994e789](https://github.com/propeller-heads/tycho/commit/994e789e6066947997e41c014749152fc968d264))
* **simulation:** serve the Goliath, Stelaxis and ElZorro pAMMs ([#1648](https://github.com/propeller-heads/tycho/issues/1648)) ([8a4a3a2](https://github.com/propeller-heads/tycho/commit/8a4a3a2f42ccd5cd195017a15aabe03da0992dfa))

## [0.471.0](https://github.com/propeller-heads/tycho/compare/0.470.1...0.471.0) (2026-10-20)


### Features

* **simulation:** migrate the price level stream to Titan V2 ([6d1ad78](https://github.com/propeller-heads/tycho/commit/6d1ad785a0f6738346e7a8e4db96503ca254d895))
* **simulation:** migrate the price level stream to Titan V2 ([#1597](https://github.com/propeller-heads/tycho/issues/1597)) ([0ed0550](https://github.com/propeller-heads/tycho/commit/0ed0550ef0024f0a9d4d6f31bd9e619e4c409368))


### Bug Fixes

* **simulation:** point Metric and TaurusFi at their live routers ([95f67f6](https://github.com/propeller-heads/tycho/commit/95f67f6653df5dee34bc02391a1246635f87db33))

## [0.470.1](https://github.com/propeller-heads/tycho/compare/0.470.0...0.470.1) (2026-10-20)


### ⚠ BREAKING CHANGES

* **protocol:** rename Update.block_number_or_timestamp to block_number (#1562)
* **protocol:** `Update.block_number_or_timestamp` is `Update.block_number`,
with no serde alias — a market recording saved under the old name fails to
load with `missing field block_number` and needs the key renamed.

Co-Authored-By: Claude Opus 5 <noreply@anthropic.com>

### Code Refactoring

* **protocol:** rename Update.block_number_or_timestamp to block_number ([23070ba](https://github.com/propeller-heads/tycho/commit/23070babf5958bda9ca80664c1f8778e11c42317))
* **protocol:** rename Update.block_number_or_timestamp to block_number ([#1562](https://github.com/propeller-heads/tycho/issues/1562)) ([2ee3349](https://github.com/propeller-heads/tycho/commit/2ee33493814146d19ebfe12ef8308d0fa0c25629))

## [0.470.0](https://github.com/propeller-heads/tycho/compare/0.469.0...0.470.0) (2026-10-20)


### Features

* **execution:** add LiquoriceFallbackRouter and LiquoriceFallbackExecutor ([9707dee](https://github.com/propeller-heads/tycho/commit/9707deea2f7b8841195dddc2dfe54f93a2a3046d))
* **execution:** add Native and Liquorice fallback routers ([#1607](https://github.com/propeller-heads/tycho/issues/1607)) ([e1c78e0](https://github.com/propeller-heads/tycho/commit/e1c78e0eea7d62039ffd6cbdba54ff710d874b02))
* **execution:** add NativeFallbackRouter and NativeFallbackExecutor ([5170b25](https://github.com/propeller-heads/tycho/commit/5170b25f8cafbd3a736b9d758b5d472754c1c33c))
* **simulation:** add fallback-router mode to the Native and Liquorice feeds ([ef9310f](https://github.com/propeller-heads/tycho/commit/ef9310f7ef68b2b03649daccf2ecc9430109c869))


### Bug Fixes

* **execution:** lock calldata.txt across test processes ([31644d9](https://github.com/propeller-heads/tycho/commit/31644d9a74b88d49e2b66fe4398c6d8bf17c4b69))
* **execution:** reject native-token legs in NativeFallbackSwapEncoder ([67970a4](https://github.com/propeller-heads/tycho/commit/67970a4866ce08f28827ec185f190f2d3fc8b0e7))
* **execution:** reject native-token legs on fallback:rfq:hashflow ([b95cb6d](https://github.com/propeller-heads/tycho/commit/b95cb6d85299cb95a423f11fbd289aa861b05703))
* **execution:** reject native-token legs on fallback:rfq:liquorice ([b704e34](https://github.com/propeller-heads/tycho/commit/b704e34be192d823468aadb01242c6d7937036ff))
* **execution:** return unspent input from NativeFallbackRouter ([dabfc87](https://github.com/propeller-heads/tycho/commit/dabfc875b928a9674a6749b58116f4f4cba34a3c))

## [0.469.0](https://github.com/propeller-heads/tycho/compare/0.468.0...0.469.0) (2026-10-20)


### Features

* **execution:** add SubsidyPayer contract ([d917aa4](https://github.com/propeller-heads/tycho/commit/d917aa43978f4c91daeec53818d8e27956bfe83d))
* **execution:** add SubsidyPayer contract ([#1643](https://github.com/propeller-heads/tycho/issues/1643)) ([88a3124](https://github.com/propeller-heads/tycho/commit/88a312437fe81d90dc52b1f644fe4be23f4a26ae))


### Bug Fixes

* **execution:** suppress expected Slither findings in SubsidyPayer ([52b5cb6](https://github.com/propeller-heads/tycho/commit/52b5cb60f9e7c91da5db2309aaad1f39467ebb2f))

## [0.468.0](https://github.com/propeller-heads/tycho/compare/0.467.0...0.468.0) (2026-10-20)


### Features

* **ekubo-v3:** add BSC and Base substreams manifests ([50df01e](https://github.com/propeller-heads/tycho/commit/50df01ecf7f6a20a714a9a3b34037c8de52e8031))
* **ekubo-v3:** add BSC and Base substreams manifests  ([#1653](https://github.com/propeller-heads/tycho/issues/1653)) ([7c2b604](https://github.com/propeller-heads/tycho/commit/7c2b604b1184ba537d4c1b79e8b0d823a7c90100))
* **simulation:** support ekubo_v3 SignedExclusiveSwap on BSC and Base ([cacc01b](https://github.com/propeller-heads/tycho/commit/cacc01b95c1f47d261422c42ad2bd21a73665f49))

## [0.467.0](https://github.com/propeller-heads/tycho/compare/0.466.0...0.467.0) (2026-10-20)


### Features

* **integration-test:** add per-protocol TVL thresholds ([dfef1f6](https://github.com/propeller-heads/tycho/commit/dfef1f63e99caaee7e616ebca29c1b46c72d5e2a))
* **integration-test:** add per-protocol TVL thresholds ([#1640](https://github.com/propeller-heads/tycho/issues/1640)) ([888b620](https://github.com/propeller-heads/tycho/commit/888b620ea61b7d64b92708800b1f7a76d42bf640))


### Bug Fixes

* **integration-test:** test lunarbase on BSC by default ([2e948cc](https://github.com/propeller-heads/tycho/commit/2e948cc5f269da5e9b7390b636ebb960ea52fcfc))

## [0.466.0](https://github.com/propeller-heads/tycho/compare/0.465.0...0.466.0) (2026-10-20)


### ⚠ BREAKING CHANGES

* **book-feeds:** port the five venues onto the snapshot feed layer (#1561)
* **book-feeds:** RFQClient, RFQStreamBuilder and the per-protocol
decoders are removed. A feed is a *Feed built by
*FeedBuilder::new(BookFeedConfig, ...) implementing SnapshotFeed, whose
run(publisher) publishes BookSnapshot<ReceivedAt> through a Publisher it
is handed and cannot construct, so reading a feed is the only way to run
one: as a BookFeedStream, a labelled BookFeedStreams, or a BookFeedWatch
handing out receivers. Every pair-keyed component id changes — it is the
protocol system and the two addresses as raw bytes, where it used to be
a keccak256 of a similar string. States are constructed by feeds only
and their serialized forms change, credentials are constructor arguments
because the library no longer reads the environment, and every venue
validates its price levels at ingestion. The PR description lists every
item.

Co-Authored-By: Claude Opus 5 <noreply@anthropic.com>
Co-Authored-By: Claude Fable 5.1 <noreply@anthropic.com>
* **book-feeds:** name the off-chain book venues `book:{venue}`

### Features

* **book-feeds:** hold a maker venue's route to a quote rule ([1092996](https://github.com/propeller-heads/tycho/commit/10929961ad70aaa61e36d87926710e8a73cd6a21))
* **book-feeds:** one component for a venue's pairs, with quote reuse rules ([863c89e](https://github.com/propeller-heads/tycho/commit/863c89eb718e019d6743be3afd72173e48236da8))
* **integration-test:** simulate the directions a component advertises ([c6e2270](https://github.com/propeller-heads/tycho/commit/c6e22704163f8abef4732fd2e4b7af70958c176d))


### Bug Fixes

* **book-feeds:** answer an empty Bebop side with no liquidity ([1bf592c](https://github.com/propeller-heads/tycho/commit/1bf592c56263b61f1e01416fa17d60e99fb7f696))
* **book-feeds:** choose a venue's limits and floor as [#1501](https://github.com/propeller-heads/tycho/issues/1501) does ([eee6d4f](https://github.com/propeller-heads/tycho/commit/eee6d4f33b95d653d344ce20d841184faf0f9895))
* **book-feeds:** classify the quote failures the venues actually send ([95d8c9b](https://github.com/propeller-heads/tycho/commit/95d8c9b3d056b91c84a9684b55404e9c3b9ab55d))
* **book-feeds:** drop the entry a venue got wrong, not the response ([b68b92e](https://github.com/propeller-heads/tycho/commit/b68b92e1e2b3c5492040af04993375ef99e5295f))
* **book-feeds:** give each Hashflow market maker its own book ([5326f36](https://github.com/propeller-heads/tycho/commit/5326f368e8d1419db9bd5b9e6463c5d09a17e1ce)), closes [#1495](https://github.com/propeller-heads/tycho/issues/1495)
* **book-feeds:** give each Liquorice maker its own book ([f86ef58](https://github.com/propeller-heads/tycho/commit/f86ef5801fe370deb3d5ec3ac82812bb8ffee7dd))
* **book-feeds:** hold a Bebop trade to the dollar the venue quotes above ([93387c9](https://github.com/propeller-heads/tycho/commit/93387c904e2a59f510779f1af466a12bacb96c48))
* **book-feeds:** let a declined quote leave the component quotable ([ad61fec](https://github.com/propeller-heads/tycho/commit/ad61fec7b4cb8006e463db7a2cf68663464a7664))
* **book-feeds:** let each venue say which chains it prices ([300a9dc](https://github.com/propeller-heads/tycho/commit/300a9dc676b85c94452c13e7fab5079c8539974f))
* **book-feeds:** name a Hashflow minimum the book can fill ([a5bffbe](https://github.com/propeller-heads/tycho/commit/a5bffbe4851f22d476f87f04f782b233e86fc099))
* **book-feeds:** name the maker in Liquorice's quote request ([5707260](https://github.com/propeller-heads/tycho/commit/5707260caa802c0c8e25a6833505aecb436569d7))
* **book-feeds:** one answer per reason a swap cannot be served ([a698cd1](https://github.com/propeller-heads/tycho/commit/a698cd13484cad574206abec5608fb6450fafb29))
* **book-feeds:** read Hashflow's below-minimum refusal as a decline ([9d62a4d](https://github.com/propeller-heads/tycho/commit/9d62a4d27325c871b7d38a84565034518e535772))
* **book-feeds:** report a mismatched Native quote as fatal ([41802db](https://github.com/propeller-heads/tycho/commit/41802db37a69a65760190b4d03a9da32bead7af2))
* **book-feeds:** say which way round a one-way book trades ([5dc29da](https://github.com/propeller-heads/tycho/commit/5dc29dad42fa9962c7fc8b274bb6a7fd2f591443))
* **book-feeds:** take a venue's directions from the books that price them ([5f2d23a](https://github.com/propeller-heads/tycho/commit/5f2d23a55934f1c18e85cc3a3332322277883712))
* **pamm:** fail a Metric poll that loses every pool ([638cfa9](https://github.com/propeller-heads/tycho/commit/638cfa9f0d1901ca4915086fa4ad862e81e4c15b))


### Code Refactoring

* **book-feeds:** name the off-chain book venues `book:{venue}` ([aac227e](https://github.com/propeller-heads/tycho/commit/aac227e3bce6c77b510f9071939c6cf5f81b3740))
* **book-feeds:** port the five venues onto the snapshot feed layer ([eeb9d81](https://github.com/propeller-heads/tycho/commit/eeb9d81921ffe913b04dbcb4e97fa6a8ea8cbcae))
* **book-feeds:** port the five venues onto the snapshot feed layer ([#1561](https://github.com/propeller-heads/tycho/issues/1561)) ([2eb66a0](https://github.com/propeller-heads/tycho/commit/2eb66a0e373dd916217fff66cb30d16574eaf704))

## [0.465.0](https://github.com/propeller-heads/tycho/compare/0.464.0...0.465.0) (2026-10-19)


### Features

* **execution:** add a Robinhood Infinity executor ([f9d6ec8](https://github.com/propeller-heads/tycho/commit/f9d6ec836680c95f73d54b42cf51346742440fbf))
* **execution:** deploy PancakeSwap Infinity on Robinhood ([dd47192](https://github.com/propeller-heads/tycho/commit/dd4719272d106d35377252cf7eeac635a315d02a))


### Bug Fixes

* **execution:** allow a missing Infinity pool manager ([28cd906](https://github.com/propeller-heads/tycho/commit/28cd906a0a393303733efebf2a5454a35a85ee23))
* **execution:** allow a missing Infinity pool manager ([#1634](https://github.com/propeller-heads/tycho/issues/1634)) ([b5826a2](https://github.com/propeller-heads/tycho/commit/b5826a233c7b08d1aab4a969b3df44689bb57aa3))

## [0.464.0](https://github.com/propeller-heads/tycho/compare/0.463.0...0.464.0) (2026-10-19)


### Features

* **simulation:** enable sDAI in the erc4626 and curve filters ([70a0ce2](https://github.com/propeller-heads/tycho/commit/70a0ce2c68a91124e9fbe90f9d0d0fe9683176a6))
* **simulation:** enable sDAI in the erc4626 and curve filters ([#1627](https://github.com/propeller-heads/tycho/issues/1627)) ([0e6669b](https://github.com/propeller-heads/tycho/commit/0e6669bd7c1c0e8a60e1e3fef30e5afe5f68c5b5))

## [0.463.0](https://github.com/propeller-heads/tycho/compare/0.462.0...0.463.0) (2026-10-19)


### Features

* **execution:** add the deployed BSC LunarBase executor address ([5d339d4](https://github.com/propeller-heads/tycho/commit/5d339d43241709ad2555c07c109d6e62c26b092e))
* **execution:** add the deployed PancakeSwap Infinity CL executors ([17eeed4](https://github.com/propeller-heads/tycho/commit/17eeed4281c3f4c7f99092a9e0a8aefd43a9076a))
* **execution:** register the deployed LunarBase and PancakeSwap Infinity CL executors ([#1631](https://github.com/propeller-heads/tycho/issues/1631)) ([c71be73](https://github.com/propeller-heads/tycho/commit/c71be73d3717a4a2621cc0b7c2ed545fdcc70e3b))

## [0.462.0](https://github.com/propeller-heads/tycho/compare/0.461.3...0.462.0) (2026-10-19)


### Features

* **execution:** support Metric fallbacks on BSC ([7fa50c0](https://github.com/propeller-heads/tycho/commit/7fa50c0d74135bd3354898b6c91da6e8ea5e5469))
* **execution:** support Metric fallbacks on BSC ([#1630](https://github.com/propeller-heads/tycho/issues/1630)) ([e7fd8e5](https://github.com/propeller-heads/tycho/commit/e7fd8e563b33ab9da6a708ac0a55ebceba607425))

## [0.461.3](https://github.com/propeller-heads/tycho/compare/0.461.2...0.461.3) (2026-10-19)


### Bug Fixes

* **deps:** ignore zip advisories RUSTSEC-2026-0367 to 0369 ([c2ed9cc](https://github.com/propeller-heads/tycho/commit/c2ed9cc92360885da7ce0a059e34acf92935e9fe))
* **deps:** ignore zip advisories RUSTSEC-2026-0367 to 0369 ([#1636](https://github.com/propeller-heads/tycho/issues/1636)) ([da4cd78](https://github.com/propeller-heads/tycho/commit/da4cd7818644fa9797388e6f6158cf78391e0638))
* **simulation:** point the Metric pAMM at its live router ([76575a2](https://github.com/propeller-heads/tycho/commit/76575a2cf106ef99e312290e7fcf4ec1b93a9ab3))
* **simulation:** point the Metric pAMM at its live router ([#1632](https://github.com/propeller-heads/tycho/issues/1632)) ([119ca35](https://github.com/propeller-heads/tycho/commit/119ca35cf6dece8d514d038fcb0c9d21f4abb4fe))
* **simulation:** use the p90 for the Metric pAMM swap gas ([901f1d4](https://github.com/propeller-heads/tycho/commit/901f1d4c96a4aaff13455a1174b406d445092600))

## [0.461.2](https://github.com/propeller-heads/tycho/compare/0.461.1...0.461.2) (2026-10-17)


### Bug Fixes

* **simulation:** point the TaurusFi pAMM at its live router ([8549a66](https://github.com/propeller-heads/tycho/commit/8549a66b01c1da33ed6e3b39882c2d25f2b91e0a))
* **simulation:** point the TaurusFi pAMM at its live router ([#1633](https://github.com/propeller-heads/tycho/issues/1633)) ([f5ebe2b](https://github.com/propeller-heads/tycho/commit/f5ebe2bfd60984ff99020ae0c584b546b0b05ba9))

## [0.461.1](https://github.com/propeller-heads/tycho/compare/0.461.0...0.461.1) (2026-10-16)


### Bug Fixes

* estimate Metric fallback legs at their measured gas ([#1628](https://github.com/propeller-heads/tycho/issues/1628)) ([9ec76e2](https://github.com/propeller-heads/tycho/commit/9ec76e2b2273404c90e72ede5355b385639f00a7))
* **execution:** charge the fallback quote on Metric legs only ([8a9afe4](https://github.com/propeller-heads/tycho/commit/8a9afe45b07d152877a6a06360123cd2df755c73))
* **execution:** charge the fallback quote on quoting fallback legs ([8f1e2a9](https://github.com/propeller-heads/tycho/commit/8f1e2a94685d793323d0f4687e3a0fff4c0374cd))
* **simulation:** raise Metric swap gas to the measured cost ([61db457](https://github.com/propeller-heads/tycho/commit/61db457dd38cd80e11ff00fd5dd7308ac80ec6ec))

## [0.461.0](https://github.com/propeller-heads/tycho/compare/0.460.0...0.461.0) (2026-10-16)


### Features

* **execution:** add the deployed BSC RingSwapV2 executor address ([0903140](https://github.com/propeller-heads/tycho/commit/09031404bb6cb830972f6d7d620ebdac2aa0eef4))
* **execution:** add the deployed BSC RingSwapV2 executor address ([#1589](https://github.com/propeller-heads/tycho/issues/1589)) ([b54cb15](https://github.com/propeller-heads/tycho/commit/b54cb1552d541e8f875ea2ef9ab08857f8e9c41b))

## [0.460.0](https://github.com/propeller-heads/tycho/compare/0.459.0...0.460.0) (2026-10-15)


### ⚠ BREAKING CHANGES

* **simulation:** keep fallback venues and drop bad books in all-pairs RFQ (#1587)
* **simulation:** skip books the all-pairs RFQ states cannot price

### Features

* **simulation:** let an RFQ client say which layout it streams ([7808f61](https://github.com/propeller-heads/tycho/commit/7808f616477978e0abbf5e9b28b993647532d9f1))


### Bug Fixes

* **simulation:** drop unknown tokens of all-pairs RFQ components ([6a4ffe9](https://github.com/propeller-heads/tycho/commit/6a4ffe9265f4353ce188d00674b4cf6b54be8659))
* **simulation:** keep fallback venues and drop bad books in all-pairs RFQ ([#1587](https://github.com/propeller-heads/tycho/issues/1587)) ([f1afb0d](https://github.com/propeller-heads/tycho/commit/f1afb0d96ab2792dddab05ae524c07d950d23d62))
* **simulation:** keep swap directions to the tokens a component carries ([f350520](https://github.com/propeller-heads/tycho/commit/f35052081499eae0f5ef2f503c0488843f4c0873))
* **simulation:** keep the fallback router on all-pairs RFQ components ([85048ff](https://github.com/propeller-heads/tycho/commit/85048ff712702b07861e0995bfce60d7ece6b022))
* **simulation:** let the stream decoder drop unknown tokens ([e29e550](https://github.com/propeller-heads/tycho/commit/e29e550e3384679bba8f1f84c6af00d7ffdf66b5))
* **simulation:** skip a bad book when decoding an all-pairs component ([db469e7](https://github.com/propeller-heads/tycho/commit/db469e7e0d93ca2d2ec8c2193674629b7b732c50))
* **simulation:** skip books the all-pairs RFQ states cannot price ([08b8461](https://github.com/propeller-heads/tycho/commit/08b8461dc936a4d6004e6b410fd205944c3a45f9))

## [0.459.0](https://github.com/propeller-heads/tycho/compare/0.458.1...0.459.0) (2026-10-15)


### Features

* **lunarbase:** enhance quote limit calculation and add tests for minimum trade limits ([c8273e9](https://github.com/propeller-heads/tycho/commit/c8273e9a046fc2327a0a7285897e16249a696c28))
* **lunarbase:** support v0.4.1 pools and BSC indexing ([4e1b7a0](https://github.com/propeller-heads/tycho/commit/4e1b7a0bf4e0e18423bb32d999f1937f7a79da8b))
* **lunarbase:** support v0.4.1 pools and BSC indexing ([#1445](https://github.com/propeller-heads/tycho/issues/1445)) ([c2bd62f](https://github.com/propeller-heads/tycho/commit/c2bd62fa1c0046c6ab38f20b6f15066dc2cacafb))

## [0.458.1](https://github.com/propeller-heads/tycho/compare/0.458.0...0.458.1) (2026-10-15)


### Bug Fixes

* **simulation:** map RFQ client build failures to ValueError ([9543886](https://github.com/propeller-heads/tycho/commit/95438869930a1a0ace28de5188ebf7a476f88fb3))
* **simulation:** map RFQ client build failures to ValueError ([#1606](https://github.com/propeller-heads/tycho/issues/1606)) ([fa5118c](https://github.com/propeller-heads/tycho/commit/fa5118cddc8be7b6c8bf68bcfa927335af13b661))

## [0.458.0](https://github.com/propeller-heads/tycho/compare/0.457.0...0.458.0) (2026-10-14)


### Features

* **client:** delay restart snapshots by a random jitter ([26f06a9](https://github.com/propeller-heads/tycho/commit/26f06a9c39acdce0b7f0d351ab9615aba9910c7e))
* **client:** enforce a 5 s minimum snapshot jitter ([718405c](https://github.com/propeller-heads/tycho/commit/718405c946ac8e492e9dbd09273c67390b5188cd))
* **client:** expose snapshot jitter on TychoStreamBuilder and CLI ([7a35f99](https://github.com/propeller-heads/tycho/commit/7a35f999978437902b4673c248ef4df2a60bc091))
* **simulation:** expose snapshot jitter on ProtocolStreamBuilder ([b3bcb08](https://github.com/propeller-heads/tycho/commit/b3bcb088348f7986754b833f2ab0a1211101b8b7))


### Bug Fixes

* **client:** apply snapshot jitter only after a synced block ([7b97435](https://github.com/propeller-heads/tycho/commit/7b974359b501810bddf4b6c797e869c129578529))
* **client:** skip snapshot jitter when no snapshot is requested ([da851e5](https://github.com/propeller-heads/tycho/commit/da851e5cf8084c9920abd578c18961e5e8f861d8))
* **common:** keep new tokens when merging block changes ([884c4fa](https://github.com/propeller-heads/tycho/commit/884c4fa145c52b1cfce69b4c4361e9cdf03733b0))
* **tycho-client:** advance the round by Ready streams only ([435b232](https://github.com/propeller-heads/tycho/commit/435b2320e9f2f93685fd3d740366169a25c9fcaf))
* **tycho-client:** classify a header equal to the tip as Latest ([29f1301](https://github.com/propeller-heads/tycho/commit/29f1301236d4f6fc1bd4580385cdf87b53be02d8))
* **tycho-client:** keep the oldest block's parent in the block history ([ab4046c](https://github.com/propeller-heads/tycho/commit/ab4046cca99a81543a1947c350be5813ca4a8737))
* **tycho-client:** mark reverts in block header logs ([c77f8c2](https://github.com/propeller-heads/tycho/commit/c77f8c282f3fd42f4bb47da144e5780a7b91111f))
* **tycho-client:** resolve a revert by its target block ([7cc4b43](https://github.com/propeller-heads/tycho/commit/7cc4b43c2e4770ba4db01067e5da5fb0991c7d92))
* **tycho-client:** stop catch-up at the first advanced block ([be3b791](https://github.com/propeller-heads/tycho/commit/be3b791ebf41d66fef78bb68dd3ecf5517f45d65))

## [0.457.0](https://github.com/propeller-heads/tycho/compare/0.456.2...0.457.0) (2026-10-14)


### Features

* **execution:** add the PancakeSwap Infinity executor and encoder ([93ac359](https://github.com/propeller-heads/tycho/commit/93ac3591e9527f947d8207d9c716d99c0ae12845))
* index, simulate and execute PancakeSwap Infinity CL pools ([#1522](https://github.com/propeller-heads/tycho/issues/1522)) ([c6ce73c](https://github.com/propeller-heads/tycho/commit/c6ce73c06138d75b209f841ab09ae96b25dbdd22))
* **simulation:** register PancakeSwap Infinity CL for consumers ([318c89d](https://github.com/propeller-heads/tycho/commit/318c89d1199d8d1b8f81b5ac4b77af151490e6f9))
* **substreams:** index PancakeSwap Infinity CL on Robinhood ([e916b0c](https://github.com/propeller-heads/tycho/commit/e916b0cfc1ad65092a8d1569c9ad4dfbddcbdf9f))
* **substreams:** index PancakeSwap Infinity CL pools on Base and BNB ([e7ff1fb](https://github.com/propeller-heads/tycho/commit/e7ff1fbfdccd30a1105fb74b4088ea5fd6be1fef))
* **substreams:** take Infinity Vault address as param ([3128a3a](https://github.com/propeller-heads/tycho/commit/3128a3a7d29866e0d487aa3a76bd508fce859177))


### Bug Fixes

* **execution:** restore the rfq:metric deploy entries ([f70f2ec](https://github.com/propeller-heads/tycho/commit/f70f2ecf6e0c243339cdcae26f45548afc66851a))
* **execution:** set origin in the Infinity encoder test context ([3354f2d](https://github.com/propeller-heads/tycho/commit/3354f2d62ae1f8bd5a72c3e612654aa9b99493ae))
* **execution:** swap credited amount, decode data once ([3d1f3c0](https://github.com/propeller-heads/tycho/commit/3d1f3c0210e1d147b58565aa229bc03b90019764))
* **substreams:** emit zero `hooks` so tickless Infinity CL pools decode ([a3b5608](https://github.com/propeller-heads/tycho/commit/a3b56081f627e43b92c7c1f2ddd3ab5d23740ebf))
* **substreams:** only decode CL events the pool manager emitted ([9e9b0ea](https://github.com/propeller-heads/tycho/commit/9e9b0ea55be48d1e89395825259e964cda2a9ce3))


### Performance Improvements

* **execution:** skip the redundant decode in the Infinity swap ([f614d1b](https://github.com/propeller-heads/tycho/commit/f614d1b4fc1da7b5d9db6c0085d624f990734851))

## [0.456.2](https://github.com/propeller-heads/tycho/compare/0.456.1...0.456.2) (2026-10-14)


### Bug Fixes

* **execution:** group swaps only when the input has one producer ([8c441b7](https://github.com/propeller-heads/tycho/commit/8c441b7b576828cd8562bcf88fd72e46bdc3d668))
* **execution:** group swaps only when the input has one producer ([#1602](https://github.com/propeller-heads/tycho/issues/1602)) ([17a1857](https://github.com/propeller-heads/tycho/commit/17a185740c711a6315d4df9f3238729003791949))

## [0.456.1](https://github.com/propeller-heads/tycho/compare/0.456.0...0.456.1) (2026-10-14)


### Bug Fixes

* **deps:** resolve rustls advisories RUSTSEC-2026-0346 to 0349 ([934bfc8](https://github.com/propeller-heads/tycho/commit/934bfc83d40b26d69b474c4ceab715c39a638954))
* **deps:** resolve rustls advisories RUSTSEC-2026-0346 to 0349 ([#1603](https://github.com/propeller-heads/tycho/issues/1603)) ([8d04d6f](https://github.com/propeller-heads/tycho/commit/8d04d6f85e811e79b4f3961c8365a8fa835ea21f))

## [0.456.0](https://github.com/propeller-heads/tycho/compare/0.455.1...0.456.0) (2026-10-14)


### Features

* **indexer:** make RPC response caches disableable ([80c27b0](https://github.com/propeller-heads/tycho/commit/80c27b0743b86dfa10f1bf43ef65438c2275f33c))
* **indexer:** make RPC response caches disableable ([#1582](https://github.com/propeller-heads/tycho/issues/1582)) ([429dcd5](https://github.com/propeller-heads/tycho/commit/429dcd50cb5b2a5574f27710b10ce7e5f46e78a2))

## [0.455.1](https://github.com/propeller-heads/tycho/compare/0.455.0...0.455.1) (2026-10-13)


### Bug Fixes

* **common:** keep a newer account creation when merging deltas ([fe7bd85](https://github.com/propeller-heads/tycho/commit/fe7bd85dc50afd27af89a5520f588e5369a96198))
* **indexer:** ignore account title in shadow comparison ([03816bb](https://github.com/propeller-heads/tycho/commit/03816bb66293dd99e90d80119db56e14c714da26))
* **indexer:** label DCI slot re-fetches of tracked accounts as updates ([ff3a1c7](https://github.com/propeller-heads/tycho/commit/ff3a1c7e2028cfb2eda8c24f52f7db4a0559e2e8))

## [0.455.0](https://github.com/propeller-heads/tycho/compare/0.454.0...0.455.0) (2026-10-13)


### Features

* **simulation:** speed up Uniswap v3, v4 and v3 fork quotes ([#1524](https://github.com/propeller-heads/tycho/issues/1524)) ([1e3bf04](https://github.com/propeller-heads/tycho/commit/1e3bf04f926f3defefccaaa084175d4b202cad03))


### Bug Fixes

* **deps:** update quinn-proto to 0.11.18 ([55d5491](https://github.com/propeller-heads/tycho/commit/55d5491b2bc0e9a6cc904675b0500f4ef4271091))


### Performance Improvements

* **aerodrome_slipstreams:** apply the Uniswap v3 quote speed-ups ([41ea172](https://github.com/propeller-heads/tycho/commit/41ea1725c2308d8e1cc162bd8f95981edc55ee9b))
* **ramses_v3:** apply the Uniswap v3 quote speed-ups ([7ed66a7](https://github.com/propeller-heads/tycho/commit/7ed66a7ea32af11837acb34f824f6be54a1a1527))
* **simulation:** build BigUint from U256 limbs ([9001b00](https://github.com/propeller-heads/tycho/commit/9001b006ed348ebaeaaa9623fd673e9e28e00734))
* **simulation:** compute tick math with fewer 256-bit operations ([7d5eda3](https://github.com/propeller-heads/tycho/commit/7d5eda32e33dfdcee55d32063be542affb4c2c16))
* **simulation:** divide once for quotient and remainder ([1cca00f](https://github.com/propeller-heads/tycho/commit/1cca00f40095d175b8863f963b235a11617eba79))
* **simulation:** drop divisions from the sqrt price math ([1133dc8](https://github.com/propeller-heads/tycho/commit/1133dc8a2f08452e27248f6c3761ab4f31371a3e))
* **simulation:** multiply once and divide in 256 bits in mul_div ([d655ef9](https://github.com/propeller-heads/tycho/commit/d655ef9dcbfc1b9b656f72c3b64cf30a185c3c25))
* **uniswap_v3:** cache sqrt prices of uninitialized ticks per thread ([c4c4a9b](https://github.com/propeller-heads/tycho/commit/c4c4a9b0c9c64c56a1a1efa9ece81a3855cc8433))
* **uniswap_v3:** cache the steps swaps take ([43484ae](https://github.com/propeller-heads/tycho/commit/43484ae85070060c1e7e8cf9441923a5092d2fe7))
* **uniswap_v3:** find a pool's post-swap tick on first read ([f53665d](https://github.com/propeller-heads/tycho/commit/f53665de260cc8784234267f3f498d6a33d77646))
* **uniswap_v3:** read the stored tick entry in the swap walks ([da59d2b](https://github.com/propeller-heads/tycho/commit/da59d2b72cd2eb6637e682db77ef8a3c1b88e063))
* **uniswap_v3:** return a step's input with its fee ([2fd0f29](https://github.com/propeller-heads/tycho/commit/2fd0f291aa8264c5736d0905c1a5c93a708c6c24))
* **uniswap_v3:** share the tick list between state clones ([99e4450](https://github.com/propeller-heads/tycho/commit/99e4450005136c911195f5522ba43067714df62e))
* **uniswap_v4:** apply the Uniswap v3 quote speed-ups ([5cbe20f](https://github.com/propeller-heads/tycho/commit/5cbe20f1a71555b3cb6fe7bdaed0882ee27cfd73))
* **velodrome_slipstreams:** apply the Uniswap v3 quote speed-ups ([ca86f56](https://github.com/propeller-heads/tycho/commit/ca86f56cdeb13a0f15a9d0a0a4e5b798c722f093))

## [0.454.0](https://github.com/propeller-heads/tycho/compare/0.453.2...0.454.0) (2026-10-13)


### Features

* add in-memory component index for /protocol_components paging ([713a593](https://github.com/propeller-heads/tycho/commit/713a593ead9370bf0b06eac43581392bc641758c))
* back off and log every failed component index refresh ([ee78bb8](https://github.com/propeller-heads/tycho/commit/ee78bb81d1d50734f215d58f61a9370d07120dbc))
* enable the component index by default ([421aebf](https://github.com/propeller-heads/tycho/commit/421aebf9b0a493c8fa6cc1881bcc7bc04f3827e0))
* export component index refresh metrics ([7a067f7](https://github.com/propeller-heads/tycho/commit/7a067f77d45f280e9477b1c43a3530077a0588dd))
* in-memory component index for /protocol_components paging ([#1559](https://github.com/propeller-heads/tycho/issues/1559)) ([b691b2a](https://github.com/propeller-heads/tycho/commit/b691b2ae5854f45df658415e0f518ba605c6d6a2))
* poll the component index every second ([f4d16b9](https://github.com/propeller-heads/tycho/commit/f4d16b9c065bb34b842195df556cd30c8f4f34e6))


### Bug Fixes

* order paginated component TVL queries by component id ([b26c882](https://github.com/propeller-heads/tycho/commit/b26c882f6e7235b8444b1e52b6d91a23ad560aaa))
* read component index refreshes in one snapshot ([5da09a5](https://github.com/propeller-heads/tycho/commit/5da09a5c58a2b5c91e77c2d5f21a6433214ef0ec))

## [0.453.2](https://github.com/propeller-heads/tycho/compare/0.453.1...0.453.2) (2026-10-12)


### Bug Fixes

* **storage:** bound the transaction cleanup probes to the batch range ([#1583](https://github.com/propeller-heads/tycho/issues/1583)) ([e4b6ac6](https://github.com/propeller-heads/tycho/commit/e4b6ac6e91ec89b80c448c2ef1f1db712a85d7cc))


### Performance Improvements

* **storage:** bound the transaction cleanup probes to the batch range ([dffbaf0](https://github.com/propeller-heads/tycho/commit/dffbaf0042527e135a8776c49ee57d9ebf929680))

## [0.453.1](https://github.com/propeller-heads/tycho/compare/0.453.0...0.453.1) (2026-10-12)


### Bug Fixes

* clamp chunk_size to the server max page size in tycho-client ([7b46176](https://github.com/propeller-heads/tycho/commit/7b461766a9711cbbaa8c2fc0e5f5d5be6a56adca))
* request every id chunk as page 0 in tycho-client ([f5c4945](https://github.com/propeller-heads/tycho/commit/f5c4945aca4f7c9ab594f94e41070290a4d0450d))
* request every id chunk as page 0 in tycho-client ([#1579](https://github.com/propeller-heads/tycho/issues/1579)) ([64dd6e2](https://github.com/propeller-heads/tycho/commit/64dd6e2cb088f5ab0f2d6d061a531e8707eea26b))

## [0.453.0](https://github.com/propeller-heads/tycho/compare/0.452.2...0.453.0) (2026-10-12)


### ⚠ BREAKING CHANGES

* **execution:** send a per-request origin with Bebop binding quotes (#1576)

### Features

* **common:** add per-request origin to GetAmountOutParams ([727ee84](https://github.com/propeller-heads/tycho/commit/727ee84f97fb81060d6b3ad93617d9568d3b78db))
* **execution:** pass the end user origin from Solution to Bebop quotes ([343aa96](https://github.com/propeller-heads/tycho/commit/343aa96a0906d81bcfcdcf867680f1101f5b3e13))
* **execution:** send a per-request origin with Bebop binding quotes ([#1576](https://github.com/propeller-heads/tycho/issues/1576)) ([dd8787b](https://github.com/propeller-heads/tycho/commit/dd8787b9905400caaf6ce165af4adeeb6a459534))
* **simulation:** send per-request origin in Bebop binding quotes ([97e9d35](https://github.com/propeller-heads/tycho/commit/97e9d355c5584a319072978cdc2072001cbfa7d2))

## [0.452.2](https://github.com/propeller-heads/tycho/compare/0.452.1...0.452.2) (2026-10-09)


### Bug Fixes

* **indexer:** give extractors their own database connection pool ([d7934d7](https://github.com/propeller-heads/tycho/commit/d7934d7761a79cdbae93342a2ec58ce1384ea4eb))
* **indexer:** give extractors their own database connection pool ([#1571](https://github.com/propeller-heads/tycho/issues/1571)) ([d0788ae](https://github.com/propeller-heads/tycho/commit/d0788ae80369a045a2fe4b56c45ad2b727d4b3c5))

## [0.452.1](https://github.com/propeller-heads/tycho/compare/0.452.0...0.452.1) (2026-10-09)


### Bug Fixes

* reject negative pages and empty page sizes ([bf1cd53](https://github.com/propeller-heads/tycho/commit/bf1cd53163c1329d4e02e8fc3bb5a4317dea257c))
* reject negative pages and empty page sizes ([#1578](https://github.com/propeller-heads/tycho/issues/1578)) ([db41340](https://github.com/propeller-heads/tycho/commit/db41340c20b457c7eeccb9df4c3baea2e0f5f18e))

## [0.452.0](https://github.com/propeller-heads/tycho/compare/0.451.0...0.452.0) (2026-10-09)


### Features

* **simulation:** RFQ venues as one component for all pairs with quote reuse rules ([#1501](https://github.com/propeller-heads/tycho/issues/1501)) ([339273e](https://github.com/propeller-heads/tycho/commit/339273edad00610bebbebb9b532bbf4d04563074))
* **simulation:** RFQ venues as one component per chain, opt-in ([cdac0ec](https://github.com/propeller-heads/tycho/commit/cdac0ecc434c4384ddaf22fb61b5ffe2300799be))


### Bug Fixes

* **simulation:** name the quote rule in all-pairs used-quote errors ([cbbfd59](https://github.com/propeller-heads/tycho/commit/cbbfd5972556e8f2192f931ab5a8c6365fc7dcb1))
* **simulation:** return instead of panic in all-pairs fee and delta_transition ([fbea4bf](https://github.com/propeller-heads/tycho/commit/fbea4bfd4c7b3f38d2b24fe125dbb07f4c7048a3))

## [0.451.0](https://github.com/propeller-heads/tycho/compare/0.450.0...0.451.0) (2026-10-09)


### Features

* **simulation:** keep the two ETH/stETH curve pools in curve_filter ([ca73927](https://github.com/propeller-heads/tycho/commit/ca739275ded79ce11a7ce8c8a167b3d1c68c5a89))
* **simulation:** keep the two ETH/stETH curve pools in curve_filter ([#1573](https://github.com/propeller-heads/tycho/issues/1573)) ([b90552e](https://github.com/propeller-heads/tycho/commit/b90552e92937d26123fde3f7cba05137505921e3))

## [0.450.0](https://github.com/propeller-heads/tycho/compare/0.449.0...0.450.0) (2026-10-09)


### Features

* add Ring Swap v2 support on BSC ([02e5b56](https://github.com/propeller-heads/tycho/commit/02e5b56c075578ac29399eef38e60d77630fd184))
* add Ring Swap v2 support on BSC ([#1263](https://github.com/propeller-heads/tycho/issues/1263)) ([a24756b](https://github.com/propeller-heads/tycho/commit/a24756b1c6ad9e8d0d1bd45d39177ae0daed7384))

## [0.449.0](https://github.com/propeller-heads/tycho/compare/0.448.1...0.449.0) (2026-10-08)


### Features

* **simulation:** add price level stream metrics facade ([5cabfa3](https://github.com/propeller-heads/tycho/commit/5cabfa3ad09ede3e9b9224fd3c43ae86dc70e9d3))
* **simulation:** bound, retry, and refresh the PropAMMRouter whitelist read ([45483e2](https://github.com/propeller-heads/tycho/commit/45483e27f7a2745c39e82add6923c685b80d663c))
* **simulation:** expire price level components per component ([9da7e37](https://github.com/propeller-heads/tycho/commit/9da7e37d67bbc766094dd2e47ca3687829a9441e))
* **simulation:** expire stale price level components on a deadline timer ([130dfc4](https://github.com/propeller-heads/tycho/commit/130dfc497ff268ba5cec5c873992b73168a5ef4a))
* **simulation:** fail closed on stale Titan price levels ([#1428](https://github.com/propeller-heads/tycho/issues/1428)) ([47f32a3](https://github.com/propeller-heads/tycho/commit/47f32a3f7cc2237e165a1a721ea4de6861b542fc))
* **simulation:** move pAMM components between families on whitelist change ([3f90301](https://github.com/propeller-heads/tycho/commit/3f90301fcc58499875b533ea56be2e2f7a36598c))
* **simulation:** parse the Titan price level frame timestamp ([da13658](https://github.com/propeller-heads/tycho/commit/da136585c78d6854aa4cb1938b2d87aea80e4750))
* **simulation:** refuse price level quotes older than one block ([871f9bb](https://github.com/propeller-heads/tycho/commit/871f9bb50b80303a27b32b705eae679c97472999))
* **simulation:** validate price level frames by timestamp and block ([81314d3](https://github.com/propeller-heads/tycho/commit/81314d3219231c3d80908ba9fce9cfae73736268))


### Bug Fixes

* **simulation:** close the whole-branch review findings ([041bbe8](https://github.com/propeller-heads/tycho/commit/041bbe89e8ee4849e47b058912c6ad9fad0b303c))
* **simulation:** count only parsed Titan frames as liveness ([42d8194](https://github.com/propeller-heads/tycho/commit/42d819461429cdccb09cf250805a88afd6c7d5fb))
* **simulation:** count only socket waits toward the Titan idle timeout ([916bf78](https://github.com/propeller-heads/tycho/commit/916bf7849492a070a1aec71c17d1bc819c25c8e4))
* **simulation:** justify the temporary dead_code allow on timestamp ([7e29462](https://github.com/propeller-heads/tycho/commit/7e29462c72ae5367f7259de001e91b533fa17854))
* **simulation:** reset the block frontier whenever nothing is served ([b509646](https://github.com/propeller-heads/tycho/commit/b5096462b8dc73a8adb1ff27b6ede319b97cc825))

## [0.448.1](https://github.com/propeller-heads/tycho/compare/0.448.0...0.448.1) (2026-10-08)


### Bug Fixes

* **indexer:** build and serialize state responses off the request workers ([05481d2](https://github.com/propeller-heads/tycho/commit/05481d2719f1dfa41a459608b105257c8a7777b6))
* **indexer:** build and serialize state responses off the request workers ([#1549](https://github.com/propeller-heads/tycho/issues/1549)) ([7ccdaeb](https://github.com/propeller-heads/tycho/commit/7ccdaeb182ef98e950007713f451a42a00107f1f))
* **indexer:** gate off-worker serialization on estimated JSON size ([8c6d37d](https://github.com/propeller-heads/tycho/commit/8c6d37df7c6fda0beadc0d157a1a6c9f9b2a3346))
* **indexer:** give each state endpoint its own off-worker pools ([acec463](https://github.com/propeller-heads/tycho/commit/acec463efe854c6cb3f59205f9e5e8ec3a4f39ca))
* **indexer:** split off-worker pools, keep small responses on workers ([e35c81c](https://github.com/propeller-heads/tycho/commit/e35c81c97d6cc23dbbb91214972d0db32facdc45))

## [0.448.0](https://github.com/propeller-heads/tycho/compare/0.447.1...0.448.0) (2026-10-08)


### Features

* **indexer:** add DeltaWindow block count and tip gauges ([b6195cb](https://github.com/propeller-heads/tycho/commit/b6195cba2c4a5cfd314f38c9afaf3cbc6f03b841))
* **indexer:** report DeltaWindow gauges after every insert and restart clear ([3725f25](https://github.com/propeller-heads/tycho/commit/3725f25240cc7bf256976810e81beaa6eb4ce98d))

## [0.447.1](https://github.com/propeller-heads/tycho/compare/0.447.0...0.447.1) (2026-10-08)


### Bug Fixes

* add missing executors to the router trades table ([821e301](https://github.com/propeller-heads/tycho/commit/821e3010fe404e7acc36b37a4e2699795c9dd6a6))
* add missing executors to the router trades table ([#1567](https://github.com/propeller-heads/tycho/issues/1567)) ([66b646e](https://github.com/propeller-heads/tycho/commit/66b646e2698f92cfbb761f090a97f07d1a59369b))

## [0.447.0](https://github.com/propeller-heads/tycho/compare/0.446.0...0.447.0) (2026-10-08)


### Features

* build runtime bytecode fixtures with a Foundry test ([#1455](https://github.com/propeller-heads/tycho/issues/1455)) ([e589d53](https://github.com/propeller-heads/tycho/commit/e589d53b60a83bf1a21006b0f7fce9daac970b84))
* **testing:** build runtime bytecode fixtures with a Foundry test ([a4a7587](https://github.com/propeller-heads/tycho/commit/a4a7587f1096317c1be16c57c5c91c1273dd0fd6))


### Bug Fixes

* **testing:** preserve executor self-calls in bytecode fixtures ([534249b](https://github.com/propeller-heads/tycho/commit/534249bc3f7ac923cb05a5b89fc5796cef71aa66))

## [0.446.0](https://github.com/propeller-heads/tycho/compare/0.445.1...0.446.0) (2026-10-08)


### ⚠ BREAKING CHANGES

* **snapshot-feed:** report a panicked feed task as a message

### Features

* **snapshot-feed:** add the latest-value snapshot feed layer ([cf06a5a](https://github.com/propeller-heads/tycho/commit/cf06a5a1d4dcc3c5ddc7cef56e1672ce4818fc34))
* **snapshot-feed:** add the latest-value snapshot feed layer ([#1554](https://github.com/propeller-heads/tycho/issues/1554)) ([5472845](https://github.com/propeller-heads/tycho/commit/5472845ee9b31fb7625d1af29c90040bf092de55))


### Bug Fixes

* **snapshot-feed:** count a handshake the source could not build ([7dbf14c](https://github.com/propeller-heads/tycho/commit/7dbf14c647e03fe312aac64a2b71f194120e7cbb)), closes [#1561](https://github.com/propeller-heads/tycho/issues/1561)


### Code Refactoring

* **snapshot-feed:** report a panicked feed task as a message ([8b14925](https://github.com/propeller-heads/tycho/commit/8b149255c767637b3d49ad665e3ddfa9572f331b))

## [0.445.1](https://github.com/propeller-heads/tycho/compare/0.445.0...0.445.1) (2026-10-08)


### Bug Fixes

* **indexer:** report the flushed height as the committed height ([4bae66c](https://github.com/propeller-heads/tycho/commit/4bae66cbad9d28002601c13b2d01a096b705be3e))
* **indexer:** report the flushed height as the committed height ([#1564](https://github.com/propeller-heads/tycho/issues/1564)) ([91319c2](https://github.com/propeller-heads/tycho/commit/91319c219f95ee8acda8df1a7cb455e34dd37dba))

## [0.445.0](https://github.com/propeller-heads/tycho/compare/0.444.0...0.445.0) (2026-10-07)


### Features

* **execution:** add BebopFallbackRouter and BebopFallbackExecutor ([02e19d6](https://github.com/propeller-heads/tycho/commit/02e19d6f5234390c906076f06f9f0dd3e7b9d586))
* **execution:** add HashflowFallbackRouter and HashflowFallbackExecutor ([f2f8d37](https://github.com/propeller-heads/tycho/commit/f2f8d3741d8bd9f5df3f8dfc13a39f33c2a22dbc))
* **execution:** add Metric, Bebop and Hashflow fallback routers on a shared base ([#1518](https://github.com/propeller-heads/tycho/issues/1518)) ([7563c01](https://github.com/propeller-heads/tycho/commit/7563c013fd920aab5df99546bf340e2f8c3cf131))
* **execution:** add MetricFallbackRouter and MetricFallbackExecutor ([db46550](https://github.com/propeller-heads/tycho/commit/db46550c3bdbd501acd72d2a0865cfb1a61cd61b))
* **execution:** deploy any fallback router from deploy-fallback-router.js ([3727609](https://github.com/propeller-heads/tycho/commit/3727609efbad91115dadb1553cc7d74ca6fb46af))
* **execution:** encode swaps for the Metric and Bebop fallback routers ([30c2448](https://github.com/propeller-heads/tycho/commit/30c24486e97fef54a2c7487a8b81165beb7bf135))
* **execution:** quote Metric by simulation on chains without a quoter ([39912b3](https://github.com/propeller-heads/tycho/commit/39912b358f728132c416adbb04bfea183b0efcec))
* **execution:** quote Metric only by simulation ([d45a9dc](https://github.com/propeller-heads/tycho/commit/d45a9dc031b0224fb447beeaa019e84881353a14))
* **execution:** run fallbacks on Robinhood ([48506cd](https://github.com/propeller-heads/tycho/commit/48506cdf7e41eb76ca6411e515020ec35c1d3870))
* **simulation:** label Metric and Bebop components for the fallback router ([92d3348](https://github.com/propeller-heads/tycho/commit/92d33485294eb6d4b1f7320328aa920654ada41f))


### Bug Fixes

* **execution:** add a gas buffer to executor deployments ([6cf101f](https://github.com/propeller-heads/tycho/commit/6cf101f4056206fa6e83b562272bc4527c51cb48))
* **execution:** list the fallback executors in the deployment registry ([a431278](https://github.com/propeller-heads/tycho/commit/a431278c359f2b6ee0e423d9ffeb67fbbbeb5f97))

## [0.444.0](https://github.com/propeller-heads/tycho/compare/0.443.0...0.444.0) (2026-10-07)


### Features

* **client:** decode contract state faster and in parallel ([#1553](https://github.com/propeller-heads/tycho/issues/1553)) ([47a3eb6](https://github.com/propeller-heads/tycho/commit/47a3eb66ca8160f43fad9e4965403fbc5e49b3d1))
* **client:** fetch contract state in smaller chunks, decoded in parallel ([8c7b0aa](https://github.com/propeller-heads/tycho/commit/8c7b0aa703ab2701906047c61987b94a683ed709))

## [0.443.0](https://github.com/propeller-heads/tycho/compare/0.442.0...0.443.0) (2026-10-07)


### ⚠ BREAKING CHANGES

* **execution:** EncodingError gains the SignedQuoteShortfall variant. The
enum is not #[non_exhaustive], so callers that match it exhaustively no
longer compile.

Co-Authored-By: Claude Opus 5.5 (1M context) <noreply@anthropic.com>

### Features

* **execution:** fail an RFQ encode on a signed quote short of its levels ([cc27d4b](https://github.com/propeller-heads/tycho/commit/cc27d4b53740dfbaa83dad7c02e3c72394c72159))
* **execution:** fail an RFQ encode on a signed quote short of its levels ([#1552](https://github.com/propeller-heads/tycho/issues/1552)) ([ceba841](https://github.com/propeller-heads/tycho/commit/ceba841eccce4612c2131ae91e244cd9f028884d))

## [0.442.0](https://github.com/propeller-heads/tycho/compare/0.441.1...0.442.0) (2026-10-06)


### Features

* **indexer:** classify shadow failures by their domain error ([dc39f91](https://github.com/propeller-heads/tycho/commit/dc39f91ace7e3be0952e36c5816e89574901a462))
* **indexer:** compare contract state answers in shadow mode ([303447e](https://github.com/propeller-heads/tycho/commit/303447efc28ebaefdfa236b4f9525b296f2e6452))
* **indexer:** compare protocol state answers in shadow mode ([8f9d081](https://github.com/propeller-heads/tycho/commit/8f9d08130fc9b4ebb8685a71810a2f4f6a1bc5fd))
* **indexer:** count other extractors' unsaved account changes as a known mismatch ([4577d36](https://github.com/propeller-heads/tycho/commit/4577d368df8399ffe20d4c8db1f9cb9524f874de))
* **indexer:** log known shadow mismatches at debug ([17c7b7a](https://github.com/propeller-heads/tycho/commit/17c7b7a4f607b4b54d6dc068149cddfc2429c8ed))
* **indexer:** outline shadow mode from the flag to the comparison ([662366d](https://github.com/propeller-heads/tycho/commit/662366de8990a1616b159b02b6ec87350bee12b5))
* **indexer:** record shadow comparisons in metrics and logs ([2a78be4](https://github.com/propeller-heads/tycho/commit/2a78be4d282ec82e7790ab1d0ac08cf6d7e04648))
* **indexer:** run the shadow procedure and discard straddled reads ([1e300b5](https://github.com/propeller-heads/tycho/commit/1e300b51f214050cf8f01abf22aaaf892cd8a5b9))


### Bug Fixes

* **indexer:** name the first missing address on the database path ([ecaf8a1](https://github.com/propeller-heads/tycho/commit/ecaf8a11d7610547167fc83f87aa5bb1f190df72))

## [0.441.1](https://github.com/propeller-heads/tycho/compare/0.441.0...0.441.1) (2026-10-06)


### Bug Fixes

* **testing:** clarify range test snapshot block messages ([77469f5](https://github.com/propeller-heads/tycho/commit/77469f5c1563d5343a90670d9179302f240ad9c1))
* **testing:** fail range tests whose expected components do not decode ([f085be1](https://github.com/propeller-heads/tycho/commit/f085be1b12ce32652681ea2f9ec84893597397e3))
* **testing:** read range test snapshots at the last committed block ([77cb8c0](https://github.com/propeller-heads/tycho/commit/77cb8c00d34ad970c553ef4abecb837550a71b7c))
* **testing:** read range test snapshots at the last committed block ([#1537](https://github.com/propeller-heads/tycho/issues/1537)) ([247cbf3](https://github.com/propeller-heads/tycho/commit/247cbf3a085a6c51abc10b44615693ddaac3430e))
* **testing:** reject range tests reading past stop_block + 1 ([3cf5c10](https://github.com/propeller-heads/tycho/commit/3cf5c10a8df712d11ed30dae472c66917ea2e7a4))
* **testing:** scope committed block query to protocol ([ff9d2d8](https://github.com/propeller-heads/tycho/commit/ff9d2d8c1287602e432a12e2038f6c29d42e5666))

## [0.441.0](https://github.com/propeller-heads/tycho/compare/0.440.1...0.441.0) (2026-10-06)


### Features

* load traced entry points per component in one query ([af01902](https://github.com/propeller-heads/tycho/commit/af01902d4409a1682bb3f71d6c1f8cbcce3feaed))
* load traced entry points per component in one query ([#1542](https://github.com/propeller-heads/tycho/issues/1542)) ([7439831](https://github.com/propeller-heads/tycho/commit/7439831c1a857438ce4e239a5ded91f7227b3dc7))

## [0.440.1](https://github.com/propeller-heads/tycho/compare/0.440.0...0.440.1) (2026-10-06)


### Bug Fixes

* **substreams:** emit native balance changes recorded on callee frames ([76bfe17](https://github.com/propeller-heads/tycho/commit/76bfe17be0870395a2bfdc3c923a70b4f4f9b45e))
* **substreams:** emit native balance changes recorded on callee frames ([#1544](https://github.com/propeller-heads/tycho/issues/1544)) ([6587527](https://github.com/propeller-heads/tycho/commit/65875277a04116dfbdd2ae0fecabeadfc904f220))


### Performance Improvements

* **common:** serialize hex values without per-value allocations ([c0588a4](https://github.com/propeller-heads/tycho/commit/c0588a4c90fb713993e19aff9ad27d6293efbc13))

## [0.440.0](https://github.com/propeller-heads/tycho/compare/0.439.1...0.440.0) (2026-10-05)


### Features

* **execution:** record RFQ signed quote deviation as a metric ([3613c34](https://github.com/propeller-heads/tycho/commit/3613c34b3146d7c9d0a9f761cd9ac101acde8f02))
* **execution:** record RFQ signed quote deviation as a metric ([#1545](https://github.com/propeller-heads/tycho/issues/1545)) ([6a23bbf](https://github.com/propeller-heads/tycho/commit/6a23bbfe0ddbc44a59e4a54711e9da61e7f13fdd))


### Bug Fixes

* **execution:** label RFQ quote metrics by protocol only ([c1010e1](https://github.com/propeller-heads/tycho/commit/c1010e17ba94bdf56d33c100cf8f4f6441ad5339))

## [0.439.1](https://github.com/propeller-heads/tycho/compare/0.439.0...0.439.1) (2026-10-05)


### ⚠ BREAKING CHANGES

* **indexer:** load the entity cache snapshot without transaction joins (#1533)
* **indexer:** WriteTimestamp::new takes only the block timestamp, and
WriteTimestamp::block_number is replaced by WriteTimestamp::block_ts.

Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>

### Bug Fixes

* **indexer:** apply every window's changes when serving contract state ([d1c2585](https://github.com/propeller-heads/tycho/commit/d1c2585e9ac5b9c88842f14b4567b5af6b24b7ba))
* **indexer:** apply every window's changes when serving contract state ([#1539](https://github.com/propeller-heads/tycho/issues/1539)) ([23f52ec](https://github.com/propeller-heads/tycho/commit/23f52ec10608c6ae3122d0f2edd99a9daa743014))
* **indexer:** load the entity cache snapshot without transaction joins ([#1533](https://github.com/propeller-heads/tycho/issues/1533)) ([df4383e](https://github.com/propeller-heads/tycho/commit/df4383ee57c01e36f095e30a950780f24f91d6df))
* **indexer:** order entity cache writes by block timestamp only ([2a31de6](https://github.com/propeller-heads/tycho/commit/2a31de6f48d7f7bdc0174c4d22117a0b53d3645e))
* **storage:** bound the entity cache snapshot reads ([d7d6279](https://github.com/propeller-heads/tycho/commit/d7d6279dd3ea400c0f3c082818c847fe3e86adcb))

## [0.439.0](https://github.com/propeller-heads/tycho/compare/0.438.0...0.439.0) (2026-10-05)


### Features

* add Arbitrum Metric executor address ([f0cedc4](https://github.com/propeller-heads/tycho/commit/f0cedc461247ee5bbf6d586ac9534a2d5c0163b4))
* add Arbitrum Metric executor address ([#1538](https://github.com/propeller-heads/tycho/issues/1538)) ([bc8760e](https://github.com/propeller-heads/tycho/commit/bc8760e03c83f7182fc0cae6b8196be7eba86eab))


### Bug Fixes

* **execution:** list the Arbitrum Metric executor in the deployment registry ([f940c4d](https://github.com/propeller-heads/tycho/commit/f940c4d60927e569f36ee607c779747ff6b167ff))

## [0.438.0](https://github.com/propeller-heads/tycho/compare/0.437.0...0.438.0) (2026-10-05)


### Features

* **curve:** native swap-to-price for Curve StableSwap ([7acd54a](https://github.com/propeller-heads/tycho/commit/7acd54a78dcabd705a67aa34891ff3f16039914d))
* **ekubo:** native swap-to-price for Ekubo v1 and v3 ([a5a9d47](https://github.com/propeller-heads/tycho/commit/a5a9d47acda743477ae6d1ffa846085908db2e37))
* **fluid:** closed-form swap-to-price for Fluid V1 ([7f187f1](https://github.com/propeller-heads/tycho/commit/7f187f1b64c2620954ef3ea441533bb36cca4c81))
* Native swap to price for Fluid, Ekubo and Curve ([#1216](https://github.com/propeller-heads/tycho/issues/1216)) ([d1fb1d9](https://github.com/propeller-heads/tycho/commit/d1fb1d9e6abbe35a6d1da7abeab9db95153955fe))
* **slipstreams:** native swap-to-price for Aerodrome and Velodrome ([9486bb8](https://github.com/propeller-heads/tycho/commit/9486bb802a1b696af15ad71cc552d317221f0511))
* **tycho-simulation:** validate TickList invariants on deserialize ([920522a](https://github.com/propeller-heads/tycho/commit/920522a0faf3ecda1a636fc668c5497cffb05964))
* **uniswap-v4:** support serde for hookless UniswapV4State ([10798e3](https://github.com/propeller-heads/tycho/commit/10798e3b4125bcb743245546277327ebcc1699a8))


### Bug Fixes

* account for Curve admin fees and target tolerance ([aa17589](https://github.com/propeller-heads/tycho/commit/aa17589c7d08181047ceb30a87601ba2304d42de))
* **curve:** log why the native target-price solver falls back ([c85509c](https://github.com/propeller-heads/tycho/commit/c85509c9e75656914984cbfba0d47508708156c6))
* **curve:** search past the input balance for the target price ([904f31d](https://github.com/propeller-heads/tycho/commit/904f31d641b925e9caf83e996d7dbf1e20d2dfdb))
* **ekubo:** reject a target-price quote that stops before the limit ([3a6e7a5](https://github.com/propeller-heads/tycho/commit/3a6e7a596ccffabcb4fbf5d49e45c84a590f7826))
* round Ekubo limits and advance virtual orders first ([7330cb9](https://github.com/propeller-heads/tycho/commit/7330cb92fdbaf03b30bd3914ebe2bea149df1a80))
* validate Aerodrome target after observation updates ([c291465](https://github.com/propeller-heads/tycho/commit/c2914653b3f9702c7349cc5ffdd4f322e14073e5))
* validate deserialized ticks and rebuild derived prices ([34f643d](https://github.com/propeller-heads/tycho/commit/34f643da27df38f1982f4ae31b40dd51838f8bd3))
* **velodrome:** check the final price before a native target swap ([49b4a8a](https://github.com/propeller-heads/tycho/commit/49b4a8aada923511428cc509e9ce954890d28936))
* **velodrome:** read the 420 custom fee as a zero fee ([af09c7d](https://github.com/propeller-heads/tycho/commit/af09c7d5ded0e53b9e39139826810074f9e3baaf))

## [0.437.0](https://github.com/propeller-heads/tycho/compare/0.436.1...0.437.0) (2026-10-05)


### Features

* **simulation:** serve Metric RFQ on every chain with a chain id ([b298cf9](https://github.com/propeller-heads/tycho/commit/b298cf9910579b76ec829b96d52d87a2d3e05a23))
* **simulation:** serve Metric RFQ on every chain with a chain id ([#1535](https://github.com/propeller-heads/tycho/issues/1535)) ([28685fe](https://github.com/propeller-heads/tycho/commit/28685fe52aedff6af4829a902d5642fcd488e3e3))

## [0.436.1](https://github.com/propeller-heads/tycho/compare/0.436.0...0.436.1) (2026-10-05)


### Bug Fixes

* **client:** skip retry cooldowns after a healthy websocket connection ([d87a55c](https://github.com/propeller-heads/tycho/commit/d87a55ca5a67ad8409e1d017ed45d77c88392051))
* **client:** skip retry cooldowns after a healthy websocket connection ([#1485](https://github.com/propeller-heads/tycho/issues/1485)) ([b3a913f](https://github.com/propeller-heads/tycho/commit/b3a913f59a93521dd4f539c3c0ceb7252bacfe83))

## [0.436.0](https://github.com/propeller-heads/tycho/compare/0.435.2...0.436.0) (2026-10-02)


### Features

* **execution:** log RFQ signed quotes against their price levels ([#1534](https://github.com/propeller-heads/tycho/issues/1534)) ([981523e](https://github.com/propeller-heads/tycho/commit/981523e73b45229203e25af1ef5fa76d4657ff7b))
* **execution:** record RFQ signed quotes against their price levels ([18af244](https://github.com/propeller-heads/tycho/commit/18af244b36057d23ab18648c8d9029c68e89f29e))

## [0.435.2](https://github.com/propeller-heads/tycho/compare/0.435.1...0.435.2) (2026-10-02)


### Bug Fixes

* **test:** fund Arc USDC sells through the native balance ([06873d6](https://github.com/propeller-heads/tycho/commit/06873d63ee47d41599b855fed2e6a5ad7ef0f8ba))
* **test:** fund Arc USDC sells through the native balance ([#1527](https://github.com/propeller-heads/tycho/issues/1527)) ([696230e](https://github.com/propeller-heads/tycho/commit/696230e55f2e226ac6ac390b085593af266412ec))

## [0.435.1](https://github.com/propeller-heads/tycho/compare/0.435.0...0.435.1) (2026-10-02)


### Bug Fixes

* **simulation:** point the Bebop pAMM at its live router ([36013e2](https://github.com/propeller-heads/tycho/commit/36013e258cb2e1708857f0cde0f851d11baa6a43))
* **simulation:** point the Bebop pAMM at its live router ([#1531](https://github.com/propeller-heads/tycho/issues/1531)) ([44d3644](https://github.com/propeller-heads/tycho/commit/44d36442323c3d2b39583e477d82b7ef3d3c248f))

## [0.435.0](https://github.com/propeller-heads/tycho/compare/0.434.0...0.435.0) (2026-10-02)


### Features

* license Tycho under the Fynd License 1.1 ([#1529](https://github.com/propeller-heads/tycho/issues/1529)) ([bd068c7](https://github.com/propeller-heads/tycho/commit/bd068c77571cddf6694e5161a52158a6498e183b))
* license Tycho under the PropellerHeads License 1.1 ([ef830f3](https://github.com/propeller-heads/tycho/commit/ef830f310f9bca3984a532129c7d14e0c55f4c84))


### Bug Fixes

* exclude the licensing check script from its own BUSL search ([a6f00a1](https://github.com/propeller-heads/tycho/commit/a6f00a18b7683689b49c6740aba3fdb23b6e17af))

## [0.434.0](https://github.com/propeller-heads/tycho/compare/0.433.1...0.434.0) (2026-10-02)


### Features

* **indexer:** add the StateService interfaces ([f952079](https://github.com/propeller-heads/tycho/commit/f9520799df8c7010389da168ff3ffdcbadbab7da))
* **indexer:** capture window changes per entity type ([0753ac3](https://github.com/propeller-heads/tycho/commit/0753ac3fc69bacc3e270cace64917141d929079d))
* **indexer:** name every state cache fallback and register its series ([0a429b8](https://github.com/propeller-heads/tycho/commit/0a429b858854b4fb09b64a6782af0f82e8aea2da))
* **indexer:** resolve every request version in DeltaWindow::resolve ([554e109](https://github.com/propeller-heads/tycho/commit/554e109cd33dfceee2c4bbbf33dbe2d7fb8ff2d0))
* **indexer:** serve contract and protocol state from the entity cache ([#1513](https://github.com/propeller-heads/tycho/issues/1513)) ([06b2f15](https://github.com/propeller-heads/tycho/commit/06b2f15924a0d257d833a80e9916dd906804791f))
* **indexer:** serve contract_state from the entity cache ([a1270f0](https://github.com/propeller-heads/tycho/commit/a1270f0047ec364cbc750eeac7c7f014859bf195))
* **indexer:** serve protocol_state from the entity cache ([4b524ad](https://github.com/propeller-heads/tycho/commit/4b524ad1f37aed3cd64abe12f6c669c68abb79ca))
* **indexer:** track the newest write of a cached account ([e661c64](https://github.com/propeller-heads/tycho/commit/e661c64947c0f689be2c80dccf7f7eadc31db012))


### Bug Fixes

* **indexer:** answer a block above the window tip like the database path ([0263f49](https://github.com/propeller-heads/tycho/commit/0263f49dc5bed7c0c52b6d0c0ef08281384bbfbb))
* **indexer:** fall back to the database for an unknown protocol system ([618a085](https://github.com/propeller-heads/tycho/commit/618a085e690baa7305b55553152b3c730da24b4b))
* **indexer:** keep the status of a failed component id lookup ([592c710](https://github.com/propeller-heads/tycho/commit/592c7106b55928d677567bc6214bd2a76cfad3da))
* **indexer:** log a newer cached component at debug ([51e1594](https://github.com/propeller-heads/tycho/commit/51e159459a883037455c5517fc6136091f106a2d))
* **indexer:** return a 500 when the protocol component id lookup fails ([c637621](https://github.com/propeller-heads/tycho/commit/c637621d603fe6c1440f137ad134deac04b21b10))
* **indexer:** send state requests without ids to the database path ([2d46423](https://github.com/propeller-heads/tycho/commit/2d464237d1dacdbda3f61fbf08b9627f94dbb0fb))
* **indexer:** serve each requested state id once per page ([2be9d39](https://github.com/propeller-heads/tycho/commit/2be9d394c19f4eedf148a4ee86dbb4efd35a0239))
* **indexer:** skip folded blocks when serving component state ([6d5eedf](https://github.com/propeller-heads/tycho/commit/6d5eedfb558ec6ad9b796ca4460e5a633f26befd))


### Performance Improvements

* **indexer:** clone state window changes outside the window lock ([1ef6c65](https://github.com/propeller-heads/tycho/commit/1ef6c65815dea68753556b43885f6b6d6db36139))
* **indexer:** copy only the Arc of cached accounts under the read lock ([89dbd3b](https://github.com/propeller-heads/tycho/commit/89dbd3b938accb8b51ea0f2f0c3f89c0f0b52baf))

## [0.433.1](https://github.com/propeller-heads/tycho/compare/0.433.0...0.433.1) (2026-10-01)


### Bug Fixes

* **test:** bump alloy-chains to 0.2.39 for Arc mainnet ([7631fb0](https://github.com/propeller-heads/tycho/commit/7631fb0a8967d1faf956c92f7ae897881b5cab07))
* **test:** bump alloy-chains to 0.2.39 for Arc mainnet ([#1526](https://github.com/propeller-heads/tycho/issues/1526)) ([afd884c](https://github.com/propeller-heads/tycho/commit/afd884c2775756edcefff1bf088ac89b98773af1))

## [0.433.0](https://github.com/propeller-heads/tycho/compare/0.432.0...0.433.0) (2026-10-01)


### Features

* **execution:** deploy TychoRouterV3 to Arc ([0a4f1c0](https://github.com/propeller-heads/tycho/commit/0a4f1c0e2ef040f79c2f75182e5d44a94e751495))
* **execution:** deploy TychoRouterV3 to Arc ([#1507](https://github.com/propeller-heads/tycho/issues/1507)) ([acd68ee](https://github.com/propeller-heads/tycho/commit/acd68eef6ffdaf244761e0ddc7f3f705c0cdd9bc))

## [0.432.0](https://github.com/propeller-heads/tycho/compare/0.431.0...0.432.0) (2026-10-01)


### Features

* **common:** add ProtocolSim::set_pending_overrides ([45eb33a](https://github.com/propeller-heads/tycho/commit/45eb33af74f554c63cf158caabd8fe93d9f2eb70))
* **simulation:** run uniswap v4 hooks under pending block overrides ([a2141b9](https://github.com/propeller-heads/tycho/commit/a2141b9ee12d9723a35da4f5ae86ed8f1b464494))
* **simulation:** run uniswap v4 hooks under pending block overrides ([#1506](https://github.com/propeller-heads/tycho/issues/1506)) ([fe94231](https://github.com/propeller-heads/tycho/commit/fe94231c84ca4ae7a3fdf120a204840b655579bf))

## [0.431.0](https://github.com/propeller-heads/tycho/compare/0.430.2...0.431.0) (2026-09-30)


### Features

* add native Pons V2 Uniswap V4 hook support on Robinhood ([#1489](https://github.com/propeller-heads/tycho/issues/1489)) ([106ac27](https://github.com/propeller-heads/tycho/commit/106ac27dc671f94447bcee14419164dfcb41ecbb))
* **execution:** encode uniswap_v4_hooks swaps with the V4 encoder ([ebd569b](https://github.com/propeller-heads/tycho/commit/ebd569b3e6b53c2b981e91d21f3c21ea020e92bd))
* **simulation:** add native Pons V2 MemeHook handler for Robinhood ([5f258bb](https://github.com/propeller-heads/tycho/commit/5f258bbf439580d453a6c91cabfab96fc0ac280c))
* **simulation:** key Uniswap V4 hook handlers by chain and fail closed ([c38e950](https://github.com/propeller-heads/tycho/commit/c38e950fccad6c0fa9d9011f3fd2466fbdeff0b8))
* **simulation:** treat hooks without swap permissions as no hook ([ee7156c](https://github.com/propeller-heads/tycho/commit/ee7156c6f90cfe7837a22331f217c8034d150adf))
* **substreams:** accept multiple Pons hooks ([1fcf3f7](https://github.com/propeller-heads/tycho/commit/1fcf3f73caed5f284ce71e8a581a27f85fd6b3d2))
* **substreams:** add Robinhood V4 with-hooks manifest (Pons V2) ([a99f763](https://github.com/propeller-heads/tycho/commit/a99f763a4b9e84fa00658498cc5ed6cd37694cda))


### Bug Fixes

* **protocol-testing:** keep the clone-path test free of RPC_URL ([882cbed](https://github.com/propeller-heads/tycho/commit/882cbedc024ceda1336555817630a5c9af8653f1))
* **protocol-testing:** size execution trades within V4's int128 range ([e55798c](https://github.com/propeller-heads/tycho/commit/e55798c8fb42fc2e1ba8d981d5fbd99ab8b37cbb))
* **substreams:** resolve nested packages in release.sh on both paths ([0bd090c](https://github.com/propeller-heads/tycho/commit/0bd090c212cfe16f40e4dbcf18844592694f9622))
* **substreams:** use a single pons_hooks parameter and drop a stale log ([e0b5499](https://github.com/propeller-heads/tycho/commit/e0b5499cb4f84dc056dc7a21307d2ba9cabd1943))

## [0.430.2](https://github.com/propeller-heads/tycho/compare/0.430.1...0.430.2) (2026-09-30)


### Bug Fixes

* **rfq:** parse Hashflow's error object on a rejected quote ([ac7669b](https://github.com/propeller-heads/tycho/commit/ac7669b45aa80552d32baefdaa089b77c599a166))
* **rfq:** parse Hashflow's error object on a rejected quote ([#1517](https://github.com/propeller-heads/tycho/issues/1517)) ([d804dd7](https://github.com/propeller-heads/tycho/commit/d804dd74edca688230ee3ef3118c9f6ba3675109))

## [0.430.1](https://github.com/propeller-heads/tycho/compare/0.430.0...0.430.1) (2026-09-29)


### Bug Fixes

* **tycho-test:** send execution simulations in bounded RPC batches ([bbd526a](https://github.com/propeller-heads/tycho/commit/bbd526aa653d98abd48b9d5a4a68e329e06be25f))
* **tycho-test:** send execution simulations in bounded RPC batches ([#1515](https://github.com/propeller-heads/tycho/issues/1515)) ([4359be2](https://github.com/propeller-heads/tycho/commit/4359be20dc0b72c549277d9882b65508c1c9292a))

## [0.430.0](https://github.com/propeller-heads/tycho/compare/0.429.0...0.430.0) (2026-09-29)


### Features

* index gigaDex V3 on Robinhood Chain ([#1508](https://github.com/propeller-heads/tycho/issues/1508)) ([9e9c725](https://github.com/propeller-heads/tycho/commit/9e9c725ce82f959e69fc84704cae46d1597241ef))
* **simulation:** accept any Uniswap V3 fee with its tick spacing ([61255a4](https://github.com/propeller-heads/tycho/commit/61255a438907ebbbcc2e6f8f6fadf36649bbaf27))
* **substreams:** index gigaDex V3 on Robinhood Chain ([743a162](https://github.com/propeller-heads/tycho/commit/743a162d34102bbca579b8296da5ddba42d7e71e))
* **substreams:** parameterize pancakeswap-v3 type name and protocol fee ([05eda72](https://github.com/propeller-heads/tycho/commit/05eda7220c2cdcb2f9b46468949572296d4bf310))


### Bug Fixes

* **execution:** list gigadex_v3 in the Robinhood deployment registry ([7bb02ee](https://github.com/propeller-heads/tycho/commit/7bb02ee10ccaa3d12397b25131c318e32385720f))
* **substreams:** drop a redundant borrow in pancakeswap-v3 format! ([2338d12](https://github.com/propeller-heads/tycho/commit/2338d127d3d9b1a30d32d86ca9199bd972019a9f))
* **testing:** decode sushiswap_v3 and robinswap_v3 as UniswapV3State ([83129b4](https://github.com/propeller-heads/tycho/commit/83129b461622d7695ed7621f18268ba8eca7f35f))

## [0.429.0](https://github.com/propeller-heads/tycho/compare/0.428.1...0.429.0) (2026-09-28)


### Features

* add Arc Uniswap V3 and V4 Substreams ([#1496](https://github.com/propeller-heads/tycho/issues/1496)) ([417ea58](https://github.com/propeller-heads/tycho/commit/417ea58a45d95d0037f7d3ab221b0641d2bb0018))
* **common:** add snapshot chunk types and move WriteTimestamp ([be948cb](https://github.com/propeller-heads/tycho/commit/be948cb6927849e2f9fc0310cd7a482c2f9e98ce))
* **indexer:** add the entity cache mode flag ([737db8e](https://github.com/propeller-heads/tycho/commit/737db8ea454eb3e7940497b42dcebb1dc36cc6a6))
* **indexer:** build the EntityCache from a snapshot stream ([a84ff58](https://github.com/propeller-heads/tycho/commit/a84ff5876035ba1c2631ff53825f4d821c7a0367))
* **indexer:** check snapshot totals and report the load ([0b0a044](https://github.com/propeller-heads/tycho/commit/0b0a04420e5d4eaa37196514b92a9eb4401af578))
* **indexer:** fold windows into the EntityCache when one is set ([f03c8e9](https://github.com/propeller-heads/tycho/commit/f03c8e98f3a736255d347a297e08327f4d0d1af5))
* **indexer:** load the entity cache before the server starts ([6b8fab5](https://github.com/propeller-heads/tycho/commit/6b8fab57aed5c87206dba8c04e01279e4bedfef9))
* **storage:** read cursors and row totals for the snapshot ([e1e0a9b](https://github.com/propeller-heads/tycho/commit/e1e0a9bff3023cc6dced8ac7362db2621d30e8df))
* **storage:** read live account snapshots in chunks ([fd3fb69](https://github.com/propeller-heads/tycho/commit/fd3fb69fdcfb8ba51b7ed479459bd4db43857cd1))
* **storage:** read live component snapshots in chunks ([9b2f461](https://github.com/propeller-heads/tycho/commit/9b2f4619d449f2777a20178e841761582b111a19))
* **storage:** stream the state snapshot from one transaction ([96ac3cf](https://github.com/propeller-heads/tycho/commit/96ac3cfc530e856863e7142c7f441539943ec8f5))
* **substreams:** add Arc Uniswap V3 and V4 manifests ([d3e54bc](https://github.com/propeller-heads/tycho/commit/d3e54bc08caca3758cd4d46d747acb90ab16887c))


### Bug Fixes

* **ci:** restore trusted Substreams diff SHA ([0aee8ad](https://github.com/propeller-heads/tycho/commit/0aee8ad4ffad4c69e75d4e6734e919f4a75d7418))
* **storage:** take the newest of two live code or balance rows in the snapshot ([e3213b5](https://github.com/propeller-heads/tycho/commit/e3213b597c8f4b0a618a3adc86bd360d9fd013be))
* **storage:** treat rows reopened by a revert as live in the snapshot ([ca4dc5a](https://github.com/propeller-heads/tycho/commit/ca4dc5a3c625f44c68b24fef6e0027d36e44949d))
* **testing:** exercise Arc V3 and V4 packages in CI ([6a92e2a](https://github.com/propeller-heads/tycho/commit/6a92e2aaa876034f1eec17fb1384df3e06a6c7b9))

## [0.428.1](https://github.com/propeller-heads/tycho/compare/0.428.0...0.428.1) (2026-09-28)


### Bug Fixes

* **integration-test:** simulate swaps without a priority fee ([82dc357](https://github.com/propeller-heads/tycho/commit/82dc35743db011b2714dd03f733a1ae9702c6646))
* **integration-test:** simulate swaps without a priority fee ([#1504](https://github.com/propeller-heads/tycho/issues/1504)) ([7407cd8](https://github.com/propeller-heads/tycho/commit/7407cd837af3b681312e74f079545f598ca83f8f))

## [0.428.0](https://github.com/propeller-heads/tycho/compare/0.427.1...0.428.0) (2026-09-28)


### Features

* **simulation:** keep curve pools priced by trusted rate oracles ([609b899](https://github.com/propeller-heads/tycho/commit/609b8998fc52f6f8935a10915b9921e0cea81822))
* **simulation:** keep curve pools priced by trusted rate oracles ([#1499](https://github.com/propeller-heads/tycho/issues/1499)) ([81dbd57](https://github.com/propeller-heads/tycho/commit/81dbd5792261993178b687527e1ac1348873aad5))

## [0.427.1](https://github.com/propeller-heads/tycho/compare/0.427.0...0.427.1) (2026-09-28)


### Bug Fixes

* **metric:** treat unquoted book sides as having no liquidity ([be37ebb](https://github.com/propeller-heads/tycho/commit/be37ebb1667eec3bc94279068ff7c1d4a64ebcc0))
* **metric:** treat unquoted book sides as having no liquidity ([#1505](https://github.com/propeller-heads/tycho/issues/1505)) ([802021a](https://github.com/propeller-heads/tycho/commit/802021a319f2ee4463f61c95fcb968725e7d1a15))

## [0.427.0](https://github.com/propeller-heads/tycho/compare/0.426.0...0.427.0) (2026-09-25)


### Features

* **scripts:** read the census stream endpoint from the env ([32b1d8a](https://github.com/propeller-heads/tycho/commit/32b1d8a4529f906b536e4ffffccbff0af56aa6dd))
* **simulation:** read the price level endpoint from an env var ([745fde2](https://github.com/propeller-heads/tycho/commit/745fde2637bf10525dcdd310d2bf6681e4f17ef3))


### Bug Fixes

* **simulation:** point the Titan pAMM streams at the data host ([1a31d09](https://github.com/propeller-heads/tycho/commit/1a31d09f0e14567a1dbc85b945054344236a4119))
* **simulation:** point the Titan pAMM streams at the data host ([#1502](https://github.com/propeller-heads/tycho/issues/1502)) ([80ac861](https://github.com/propeller-heads/tycho/commit/80ac861dd573f1033d30c12a7e0d1235a6ba45a2))

## [0.426.0](https://github.com/propeller-heads/tycho/compare/0.425.0...0.426.0) (2026-09-25)


### Features

* add versioned deployment registry ([4f89655](https://github.com/propeller-heads/tycho/commit/4f89655dfe1a5be2047e44b058e12f63cdfd3b86))
* add versioned deployment registry ([#1477](https://github.com/propeller-heads/tycho/issues/1477)) ([438ce08](https://github.com/propeller-heads/tycho/commit/438ce085714159f4844514818bc44c2f468dc176))


### Bug Fixes

* resolve code review findings for PR [#1477](https://github.com/propeller-heads/tycho/issues/1477) ([613f259](https://github.com/propeller-heads/tycho/commit/613f2591c012dde425c7e96c0814ac0429e3e04b))

## [0.425.0](https://github.com/propeller-heads/tycho/compare/0.424.1...0.425.0) (2026-09-24)


### Features

* **indexer:** add EntityCache skeleton for the entity store ([0b04a01](https://github.com/propeller-heads/tycho/commit/0b04a01859a6e970374722eb85327458767bda36))
* **indexer:** add Tagged values with a not-older write rule ([fbbb818](https://github.com/propeller-heads/tycho/commit/fbbb818be5a7d7211c83a763b34bdd2e5095fe80))
* **indexer:** build CachedAccount from snapshots and creation deltas ([3b84fd3](https://github.com/propeller-heads/tycho/commit/3b84fd3b2707db01571e42d3c23ccf67d236579d))
* **indexer:** fold account changes into the EntityCache ([de3c728](https://github.com/propeller-heads/tycho/commit/de3c72885d02d3e1aeca75ce162f35f5b0c0f72f))
* **indexer:** fold account deltas and balances into CachedAccount ([73bbbb8](https://github.com/propeller-heads/tycho/commit/73bbbb870f8d1f1acd4a15ead00ad43231bf7a25))
* **indexer:** fold component changes into the EntityCache ([83129d3](https://github.com/propeller-heads/tycho/commit/83129d3175311883c3e817657f8ca1e6ccb1070f))
* **indexer:** implement CachedComponentState with one write time per entry ([6993405](https://github.com/propeller-heads/tycho/commit/69934050f96a6a0ed860f1d12488d44144cc3b5b))
* **indexer:** key EntityCache component states by protocol system ([b6c13ab](https://github.com/propeller-heads/tycho/commit/b6c13ab610e40d2c0f996d564de6d6205cefe588))
* **indexer:** order cache writes by block timestamp then number ([0f5eee9](https://github.com/propeller-heads/tycho/commit/0f5eee9d8dca3cb268e3eabad0c1612ba0411e92))
* **indexer:** publish EntityCache entry counts and measured size ([ef653d4](https://github.com/propeller-heads/tycho/commit/ef653d406eca60708c939aa3bbbf435a4668bf3c))


### Bug Fixes

* **indexer:** keep a cached account on a deletion delta and warn ([758614a](https://github.com/propeller-heads/tycho/commit/758614abe1e58d316705e846e2cf53d3f1af2f34))
* **indexer:** remove only on a strictly newer block ([8fc5e9a](https://github.com/propeller-heads/tycho/commit/8fc5e9a9ba627a6394c61b525a4c7dc1842a1f56))
* **indexer:** skip a write from a block already applied ([b3bf3fe](https://github.com/propeller-heads/tycho/commit/b3bf3fe8bb5d7180f8c3fa77da752bbeb04f2abb))
* **indexer:** skip cache removals older than the entry ([edcb186](https://github.com/propeller-heads/tycho/commit/edcb1866edd8df06594c95ae095509404b75bb34))
* **indexer:** warn once per account on a same-block disagreement ([50e9251](https://github.com/propeller-heads/tycho/commit/50e9251b1a9e8c9d5ac529c0ca771d2b0ad3e1bd))
* **indexer:** warn when a component fold skips an applied block ([1da09c0](https://github.com/propeller-heads/tycho/commit/1da09c03639d819bafcaf4d7d73bd97d471bda13))
* **indexer:** warn when a created component is already cached ([9a3809c](https://github.com/propeller-heads/tycho/commit/9a3809c1e558b9e3f87f3fda09ecdacac588ac22))
* **indexer:** warn when a fold skips an unknown entity ([9d0f7c7](https://github.com/propeller-heads/tycho/commit/9d0f7c77da34ef0e44d83c97278bbc94e161acdd))
* **indexer:** warn when a same-block write carries a different value ([8fba1b6](https://github.com/propeller-heads/tycho/commit/8fba1b690d2fd8776cd5f4cca132f744ad34219d))

## [0.424.1](https://github.com/propeller-heads/tycho/compare/0.424.0...0.424.1) (2026-09-24)


### Bug Fixes

* **liquorice:** fall back to legacy solver/authorization headers on 401 ([15ac01d](https://github.com/propeller-heads/tycho/commit/15ac01dac2c5f198d3b41c3d3212ce7d9aa94504))
* **liquorice:** use Basic auth header instead of separate solver/key headers ([7a82c35](https://github.com/propeller-heads/tycho/commit/7a82c3511919059b8dc7a1f019cc7213ec460d87))
* **liquorice:** use Basic auth header instead of separate solver/key headers ([#1325](https://github.com/propeller-heads/tycho/issues/1325)) ([771ff44](https://github.com/propeller-heads/tycho/commit/771ff441360303b4da37ece81ec1fa38a744aa4b))

## [0.424.0](https://github.com/propeller-heads/tycho/compare/0.423.0...0.424.0) (2026-09-24)


### Features

* **execution:** record the deployed Native RFQ executors ([54727d5](https://github.com/propeller-heads/tycho/commit/54727d512e27f3e544a685cae127065c190ab4d7))
* **native:** Robinhood support, quote tokens, and deployed executors ([#1492](https://github.com/propeller-heads/tycho/issues/1492)) ([d80945b](https://github.com/propeller-heads/tycho/commit/d80945ba3bd740ff62ce2c1533e6ae7ccdbe0481))
* **native:** support Robinhood Chain ([676a353](https://github.com/propeller-heads/tycho/commit/676a353b958d3301fe2a0f99395dece9ac630327))
* **rfq:** add default quote tokens for Arbitrum, BSC and Robinhood ([4acace9](https://github.com/propeller-heads/tycho/commit/4acace9c8036f48f739212093552108cd16eb3b4))

## [0.423.0](https://github.com/propeller-heads/tycho/compare/0.422.1...0.423.0) (2026-09-23)


### Features

* **execution:** add the deployed Robinhood EkuboV3 executor address ([c916dc6](https://github.com/propeller-heads/tycho/commit/c916dc674a0869eed33a5fa3b90ff8d28b9b64ea))
* **execution:** set Robinhood SignedExclusiveSwap address ([e89041d](https://github.com/propeller-heads/tycho/commit/e89041dec819e6a71ff1058963efa74044221c27))
* recognise the Robinhood SignedExclusiveSwap deployment ([f76adcb](https://github.com/propeller-heads/tycho/commit/f76adcb1f831d102ff8f8a3d0e2e59234ccacc14))
* take the SignedExclusiveSwap address as a constructor arg ([cf56d04](https://github.com/propeller-heads/tycho/commit/cf56d04cc7acd998904b16d93ec2198cd8e14e46))
* take the SignedExclusiveSwap address as a constructor arg ([#1463](https://github.com/propeller-heads/tycho/issues/1463)) ([273c102](https://github.com/propeller-heads/tycho/commit/273c10228ae933032f68908dd668b10991006169))

## [0.422.1](https://github.com/propeller-heads/tycho/compare/0.422.0...0.422.1) (2026-09-23)


### Bug Fixes

* **simulation:** forward snapshot entrypoints to pending indexers ([8b490ca](https://github.com/propeller-heads/tycho/commit/8b490ca9edaefa1745a7353bf65ab88a4f42ee5e))
* **simulation:** forward snapshot entrypoints to pending indexers ([#1482](https://github.com/propeller-heads/tycho/issues/1482)) ([204a026](https://github.com/propeller-heads/tycho/commit/204a026d3e002061213a76f14b1aec63252d1e8b))

## [0.422.0](https://github.com/propeller-heads/tycho/compare/0.421.1...0.422.0) (2026-09-23)


### Features

* **execution:** update Hashflow executor address ([#1478](https://github.com/propeller-heads/tycho/issues/1478)) ([43e3103](https://github.com/propeller-heads/tycho/commit/43e31033ed438b6c17bd53f916d2a8e6b5af068d))

## [0.421.1](https://github.com/propeller-heads/tycho/compare/0.421.0...0.421.1) (2026-09-23)


### Bug Fixes

* **client:** close the websocket when the stream fails to start ([6f2592f](https://github.com/propeller-heads/tycho/commit/6f2592fc7f583c4d74574fc0dee7318d86053f2c))
* **client:** close the websocket when the stream fails to start ([#1479](https://github.com/propeller-heads/tycho/issues/1479)) ([15858c2](https://github.com/propeller-heads/tycho/commit/15858c2f2f8a4bd58322cf289610d55a5f640715))
* **client:** close the websocket when the stream's synchronizer ends ([45c8268](https://github.com/propeller-heads/tycho/commit/45c8268599543a81b86cef400053397385e7910a))

## [0.421.0](https://github.com/propeller-heads/tycho/compare/0.420.0...0.421.0) (2026-09-23)


### Features

* **execution:** expose FallbackSwapData for building fallback user_data ([ddaa045](https://github.com/propeller-heads/tycho/commit/ddaa0454ed8cfb7a4546f04d6b1a04f6e3d710c4))
* **execution:** expose FallbackSwapData for building fallback user_data ([#1483](https://github.com/propeller-heads/tycho/issues/1483)) ([35a1f18](https://github.com/propeller-heads/tycho/commit/35a1f1878e76b01a7cb4ea59bf6c28bd14649736))

## [0.420.0](https://github.com/propeller-heads/tycho/compare/0.419.0...0.420.0) (2026-09-23)


### ⚠ BREAKING CHANGES

* activate the TychoFallbackRouter (#1473)
* **execution:** remove the PropAMMRouter fallback path
* **simulation:** emit pAMM components under the fallback family

### Features

* activate the TychoFallbackRouter ([#1473](https://github.com/propeller-heads/tycho/issues/1473)) ([6dcc1bd](https://github.com/propeller-heads/tycho/commit/6dcc1bd2d3530611eefaa143b172aa692a443c7d))
* **execution:** configure the FallbackExecutor deployment ([180149c](https://github.com/propeller-heads/tycho/commit/180149cfa4578c69046b057bf1593bce5eaecf91))
* **execution:** register the FallbackExecutor on Ethereum and Base ([68c1d91](https://github.com/propeller-heads/tycho/commit/68c1d91d6fffaca29cfd7038f49d243b9ebf5a8e))
* **simulation:** emit pAMM components under the fallback family ([7738c60](https://github.com/propeller-heads/tycho/commit/7738c60d4ff2be28e9d2a2242e0ab9f1506bb563))


### Code Refactoring

* **execution:** remove the PropAMMRouter fallback path ([8e93337](https://github.com/propeller-heads/tycho/commit/8e933373a4a8acbec97d98d77a5406a4627c149a))

## [0.419.0](https://github.com/propeller-heads/tycho/compare/0.418.0...0.419.0) (2026-09-23)


### Features

* **execution:** record the deployed lido_v4 and etherfi executors ([4b9c5d2](https://github.com/propeller-heads/tycho/commit/4b9c5d2140d498b7529484f6a9351f651bb01ee4))
* **integration-test:** quote lido_v4 and etherfi in the cluster test ([a4267ca](https://github.com/propeller-heads/tycho/commit/a4267ca1e58e6da78204247321566d510272d45a)), closes [#929](https://github.com/propeller-heads/tycho/issues/929) [#1427](https://github.com/propeller-heads/tycho/issues/1427)
* wire lido_v4 and etherfi into the cluster test and the executor registry ([#1475](https://github.com/propeller-heads/tycho/issues/1475)) ([9be2563](https://github.com/propeller-heads/tycho/commit/9be2563af8b27d5fdbb3791d965f416470e4539d))

## [0.418.0](https://github.com/propeller-heads/tycho/compare/0.417.0...0.418.0) (2026-09-22)


### Features

* **substreams:** add Arc Uniswap V2 package ([842284b](https://github.com/propeller-heads/tycho/commit/842284b042d01ed7087463a02dd1d2938b3d9a83))
* **substreams:** add Arc Uniswap V2 package ([#1481](https://github.com/propeller-heads/tycho/issues/1481)) ([bbe6297](https://github.com/propeller-heads/tycho/commit/bbe6297fd5c0cce00d2171d2dffbbf85ad34b05f))


### Bug Fixes

* **substreams:** keep manifest-only package version ([bff903b](https://github.com/propeller-heads/tycho/commit/bff903b15811cd20c4e55c036d643f390f5bef28))

## [0.417.0](https://github.com/propeller-heads/tycho/compare/0.416.0...0.417.0) (2026-09-22)


### Features

* **testing:** support Arc Substreams integration ([7474bdb](https://github.com/propeller-heads/tycho/commit/7474bdbb01b12165b40bf71b1f295b4fe312fe0b))
* **testing:** support Arc Substreams integration ([#1480](https://github.com/propeller-heads/tycho/issues/1480)) ([6a77465](https://github.com/propeller-heads/tycho/commit/6a7746515fbb8f5245299ad11dca64a64bec8ec3))

## [0.416.0](https://github.com/propeller-heads/tycho/compare/0.415.1...0.416.0) (2026-09-22)


### Features

* tune Arc client timing ([88d0051](https://github.com/propeller-heads/tycho/commit/88d00513eea3a50d4a7e54b7b37178c953b7aa0b))
* tune Arc client timing ([#1468](https://github.com/propeller-heads/tycho/issues/1468)) ([3180320](https://github.com/propeller-heads/tycho/commit/31803204391c235c3d636da9b1393b4417449726))

## [0.415.1](https://github.com/propeller-heads/tycho/compare/0.415.0...0.415.1) (2026-09-22)


### Bug Fixes

* **indexer:** shorten substreams reconnect delays ([014bf28](https://github.com/propeller-heads/tycho/commit/014bf288b00c02c9d08378421251ffc25f718568))
* **indexer:** shorten substreams reconnect delays ([#1471](https://github.com/propeller-heads/tycho/issues/1471)) ([8f9d54f](https://github.com/propeller-heads/tycho/commit/8f9d54f1bc28b44638338f55efea88b426df840b))

## [0.415.0](https://github.com/propeller-heads/tycho/compare/0.414.0...0.415.0) (2026-09-21)


### Features

* add Arc chain and native USDC model ([#1467](https://github.com/propeller-heads/tycho/issues/1467)) ([3d2a388](https://github.com/propeller-heads/tycho/commit/3d2a38877e9cfe2a4557f90ff777ff8372587a52))
* add Arc chain model and DTOs ([4ab1af5](https://github.com/propeller-heads/tycho/commit/4ab1af5b8e177db7c9a04c876e7ece0c191c10e7))
* model Arc native USDC ([0e23bc2](https://github.com/propeller-heads/tycho/commit/0e23bc291b4514cebf4631f6dbac3332a2810086))

## [0.414.0](https://github.com/propeller-heads/tycho/compare/0.413.0...0.414.0) (2026-09-21)


### ⚠ BREAKING CHANGES

* **execution:** keep the per-chain fallback protocols in Rust
* **execution:** reject hooked Uniswap V4 pools as a fallback

### Features

* **execution:** configure Eden's Uniswap V3 static quoter on Base ([5a7470c](https://github.com/propeller-heads/tycho/commit/5a7470c3cab2faf9522d691266ecdb142fdb306b))
* **execution:** deploy TychoFallbackRouter per chain, add Aerodrome V1 ([5cd62b9](https://github.com/propeller-heads/tycho/commit/5cd62b901d7c381e80d5e8e6178c7ea565c70ef7))
* **execution:** expose FallbackProtocol and check chain support when encoding ([7ca24e2](https://github.com/propeller-heads/tycho/commit/7ca24e2d59f8d2dcf7cd876cab1cacbd5cd97f59))
* **execution:** Fallback router multichain support ([#1462](https://github.com/propeller-heads/tycho/issues/1462)) ([1c9ae03](https://github.com/propeller-heads/tycho/commit/1c9ae033f600688d3b095f24b47de8f97b2d0a0f))
* **execution:** list each chain's fallback protocols in a config file ([c67e6ce](https://github.com/propeller-heads/tycho/commit/c67e6ce599581fa56ba0ca798557adf3676ffa72))
* **execution:** reject hooked Uniswap V4 pools as a fallback ([ec011f3](https://github.com/propeller-heads/tycho/commit/ec011f3bf5290bdb418cfbad9bdf3a204ba5bf71))


### Bug Fixes

* **execution:** list fallback protocols for Ethereum and Base only ([79769ae](https://github.com/propeller-heads/tycho/commit/79769aeb2db4f73206d24f844a688111c7649eb7))
* **execution:** stop mapping uniswap_v4_hooks to the Uniswap V4 fallback ([01c35a4](https://github.com/propeller-heads/tycho/commit/01c35a49ab2cea0306b2212bc3e28489e7374623))
* **execution:** suppress Slither zero-check on the optional Fluid address ([0f78bec](https://github.com/propeller-heads/tycho/commit/0f78bec56ad4f14f0f912d2b7126a7dfc65bf798))


### Code Refactoring

* **execution:** keep the per-chain fallback protocols in Rust ([6612c37](https://github.com/propeller-heads/tycho/commit/6612c37b8bacebfa8bab9b13dff36de9f53f0170))

## [0.413.0](https://github.com/propeller-heads/tycho/compare/0.412.0...0.413.0) (2026-09-21)


### Features

* **tycho-client:** configure subscription buffer size ([e6063e2](https://github.com/propeller-heads/tycho/commit/e6063e2379baa1562d48d94343b78c65eb502a47))
* **tycho-client:** configure subscription buffer size ([#1472](https://github.com/propeller-heads/tycho/issues/1472)) ([17ada9e](https://github.com/propeller-heads/tycho/commit/17ada9e351d6bbc5ce400299b73b0a5d78eec041))

## [0.412.0](https://github.com/propeller-heads/tycho/compare/0.411.0...0.412.0) (2026-09-21)


### Features

* add ethereum-lido-v3 substreams package ([63c7792](https://github.com/propeller-heads/tycho/commit/63c7792d7b4939b0509f56ee09bc8b1b7ce20f5f))
* lido v4 integration ([#929](https://github.com/propeller-heads/tycho/issues/929)) ([691ca4e](https://github.com/propeller-heads/tycho/commit/691ca4eaed4c9c5cc27ef6de527118faf77efb50))
* **lido:** anchor the component to the upgrade transaction ([b289f41](https://github.com/propeller-heads/tycho/commit/b289f412667dcf9427d55e52840c37256c691171))
* **lido:** move pooled-ether accounting to the Lido v4 storage layout ([262e198](https://github.com/propeller-heads/tycho/commit/262e198e0a622a1f4a3e42c3a8472dcb43da601a))
* **lido:** pause the component when stETH changes implementation ([e64fb38](https://github.com/propeller-heads/tycho/commit/e64fb381c90220555c708639209b474bdf2896a9))
* **lido:** quote ETH -> wstETH through the wrapper's receive() ([1a46bfe](https://github.com/propeller-heads/tycho/commit/1a46bfe17edf107636f919c003a679d9c0f4e61f))
* **lido:** rename the integration to lido_v4 ([85188e3](https://github.com/propeller-heads/tycho/commit/85188e3d63db6652639d037ee6ba5b6d3b5eca7f))
* register lido_v3 in protocol testing ([63d8989](https://github.com/propeller-heads/tycho/commit/63d89896ae0a4a926e90f6cde17be9d9a45d2993))
* **tycho-execution:** add lido v3 execution support ([ef5a4e4](https://github.com/propeller-heads/tycho/commit/ef5a4e46356f6a61b1845df7f1d6b7ae7d2e38df))
* **tycho-simulation:** add lido v3 simulation ([17551f9](https://github.com/propeller-heads/tycho/commit/17551f931b85dba20d33a1186caf9b4a368f5a1e))


### Bug Fixes

* **lido:** align storage updates, trade limits and unwrap receipts ([51d1a18](https://github.com/propeller-heads/tycho/commit/51d1a1855f8df621489cdbb356ad6b983d1a90ed))
* **lido:** check the staking word against the fields it packs ([bba75ad](https://github.com/propeller-heads/tycho/commit/bba75ad60b6bd0d6dc99b3ca8fc2d894cf55d696))
* **lido:** fail loudly when a store value does not decode ([c61cc7a](https://github.com/propeller-heads/tycho/commit/c61cc7aabed912132ca8f348cb0fca40f4332487))
* **lido:** match the chain on unwrap dust, the wrap bound and gas ([9dacbb1](https://github.com/propeller-heads/tycho/commit/9dacbb121c00ad263571aa2e3d815ec9b4f44908))
* **lido:** pause on the implementation a transaction ends on, and cover the filters ([142677a](https://github.com/propeller-heads/tycho/commit/142677a3d14e614338488c3aea5588b6ac20e7c6))
* **lido:** pick the anchor transaction deterministically ([36ed25a](https://github.com/propeller-heads/tycho/commit/36ed25a068a985a2b3d9f3eb0090079b1feb4803))
* **lido:** reject attributes wider than their storage field ([39c9d50](https://github.com/propeller-heads/tycho/commit/39c9d5080b908ac2a00a1c14791e781bf0d52914))
* **tycho-execution:** charge lido's output transfer and wrap approval ([27ffc86](https://github.com/propeller-heads/tycho/commit/27ffc8624e74c03c6d93089130ce959851d4c517))
* **tycho-simulation:** bound lido v3 wrap and unwrap limits ([a6cd9df](https://github.com/propeller-heads/tycho/commit/a6cd9df090aebc353230f063b20dfcba67262768))
* **tycho-simulation:** bound the lido unwrap quote by the wrapper's shares ([3ce791e](https://github.com/propeller-heads/tycho/commit/3ce791e7f94cb07c627809a66a870bf1d4654a3f))
* **tycho-simulation:** let an unknown lido token error instead of reading as zero ([cde47bf](https://github.com/propeller-heads/tycho/commit/cde47bfec89a1c2c329b472590d17256ef0106ae))
* **tycho-simulation:** quote lido stETH/ETH in both orderings ([d6aa72e](https://github.com/propeller-heads/tycho/commit/d6aa72e811f9c4e3e4630c98298ee84095f66288))
* **tycho-simulation:** use checked arithmetic in the lido share math ([cc9d1d0](https://github.com/propeller-heads/tycho/commit/cc9d1d09a83a88a8f881e381db93446b3754205f))


### Performance Improvements

* **lido:** defer the per-block balance state read ([1df4417](https://github.com/propeller-heads/tycho/commit/1df44170af0a61847e008ffd294d39c20812a726))

## [0.411.0](https://github.com/propeller-heads/tycho/compare/0.410.0...0.411.0) (2026-09-21)


### Features

* add ethereum-etherfi substreams package ([e839374](https://github.com/propeller-heads/tycho/commit/e8393749c4a3650395bbf08be7054a1401cd9bf0))
* add etherfi substreams and fix its simulation ([#1427](https://github.com/propeller-heads/tycho/issues/1427)) ([a836a00](https://github.com/propeller-heads/tycho/commit/a836a00756e5ea5b61b89bff516a49a93949c5f0))
* **etherfi:** model the contracts live since the escrow migration ([2da5d84](https://github.com/propeller-heads/tycho/commit/2da5d84c3db5ef1aab15d7573a1fc801eff2fe2f))
* **etherfi:** pause both components when a tracked proxy is upgraded ([6dab164](https://github.com/propeller-heads/tycho/commit/6dab1642fbdad17279bd19606198b7a6bf0b4e53))
* **etherfi:** seed components from a params snapshot at the start block ([fb8c84d](https://github.com/propeller-heads/tycho/commit/fb8c84de63b27c150535cab44cfc09a107208e80))


### Bug Fixes

* **etherfi:** correct burn accounting and storage write ordering ([8167ed0](https://github.com/propeller-heads/tycho/commit/8167ed0ae1263c598c2264e213d0d5e72e92c3d8))
* **etherfi:** make the redemption limit quotable and guard its inputs ([92b9c1a](https://github.com/propeller-heads/tycho/commit/92b9c1a777c5600451de04cc0cdf743366a8ac33))
* **etherfi:** pause on the implementation a transaction ends on, and cover the filters ([c1af497](https://github.com/propeller-heads/tycho/commit/c1af497d9ddac677e115ccf37b8d002cc034a73f))
* **etherfi:** report native ETH as 0x00..00, not the router sentinel ([4097aa1](https://github.com/propeller-heads/tycho/commit/4097aa132f10f0502a7c3e7b0e3fb85a8c7031a2))
* **testing:** plant fixture stubs only at listed addresses ([dac9569](https://github.com/propeller-heads/tycho/commit/dac956970bc9232ebae049b529cd0ef8a7bae2ea))
* **tycho-simulation:** bound etherfi redemption limit by redeemable liquidity ([e7c1236](https://github.com/propeller-heads/tycho/commit/e7c123616d334659d46110d8c1929f73cc568a45))
* **tycho-simulation:** correct etherfi share math and limits ([be93d55](https://github.com/propeller-heads/tycho/commit/be93d55ffd8111513fca76e19cb09a7b3f17ccf8))

## [0.410.0](https://github.com/propeller-heads/tycho/compare/0.409.0...0.410.0) (2026-09-18)


### Features

* **execution:** quote the pAMM against its fallback before swapping ([cfc3cb3](https://github.com/propeller-heads/tycho/commit/cfc3cb38fcc7360dccd67a65fd06710ba30f3c8e))
* **execution:** quote the pAMM against its fallback before swapping ([#1446](https://github.com/propeller-heads/tycho/issues/1446)) ([23dae48](https://github.com/propeller-heads/tycho/commit/23dae48ef4a4e04a9d61c6a0d32cfd4683c17413))

## [0.409.0](https://github.com/propeller-heads/tycho/compare/0.408.0...0.409.0) (2026-09-18)


### Features

* **indexer:** add delta window depth and fold batch flags ([a8e8a89](https://github.com/propeller-heads/tycho/commit/a8e8a89edd538f0fbdae5923ded23fc13926e64a))
* **indexer:** add DeltaWindow patch capture ([d0c28b0](https://github.com/propeller-heads/tycho/commit/d0c28b026501c0fbc6f50c30be2d7f3466d59404))
* **indexer:** add DeltaWindow skeleton for entity cache ([5a76f93](https://github.com/propeller-heads/tycho/commit/5a76f93dbb7600552ce88b9557cad5afcac9cdd9))
* **indexer:** add ReorgBuffer::oldest_block and expose version comparison ([49713c3](https://github.com/propeller-heads/tycho/commit/49713c33a9e579263e3c5d6edf3a1e2a48a554d1))
* **indexer:** back PendingDeltas with DeltaWindow ([c497d14](https://github.com/propeller-heads/tycho/commit/c497d14be5350f22dd9fa760756b0604c462f2c9))
* **indexer:** batch DeltaWindow folding behind a minimum fold size ([1cac111](https://github.com/propeller-heads/tycho/commit/1cac111ad7c58feb9f40b40956fc26255bb57252))
* **indexer:** expose DeltaWindow block ranges and WindowConfig ([58e89cb](https://github.com/propeller-heads/tycho/commit/58e89cb3822aa664ce634eb23e262365eb17a373))
* **indexer:** implement DeltaWindow eviction bound ([f0bba7d](https://github.com/propeller-heads/tycho/commit/f0bba7d4604ea6a69d97527cdbd6e73852962b44))
* **indexer:** implement DeltaWindow floor and version resolution ([554fa37](https://github.com/propeller-heads/tycho/commit/554fa37ac06c09dd1ad8d8f1cfb5f9f9093d31cd))
* **indexer:** implement DeltaWindow fold_and_evict with a discard sink ([190bd41](https://github.com/propeller-heads/tycho/commit/190bd41b30ade62937b380a895abb5ab6df8487b))
* **indexer:** implement DeltaWindow insert and watermarks ([a1a8eb3](https://github.com/propeller-heads/tycho/commit/a1a8eb3499a4bc28d4d72632497e1987db7252ab))
* **indexer:** implement DeltaWindow revert guard ([8188fc3](https://github.com/propeller-heads/tycho/commit/8188fc32b9f78dd28c8a5017588b5215bb45dc8f))
* **indexer:** implement DeltaWindow watermark commit status ([d3cdd10](https://github.com/propeller-heads/tycho/commit/d3cdd10cfe027106c9694bcf966f2448216c155d))
* **indexer:** meter DeltaWindow fold duration ([30380ce](https://github.com/propeller-heads/tycho/commit/30380ced7728406288f844782b96a7788d21c1ef))


### Bug Fixes

* **indexer:** end the pump on a DeltaWindow insert error ([7dd93f2](https://github.com/propeller-heads/tycho/commit/7dd93f257f00af1b8fbaa4a64b51c5a2965aaa79))
* **indexer:** fold committed blocks before a window reset ([b1879ec](https://github.com/propeller-heads/tycho/commit/b1879ec3adf264775e7fc6875fe5a12c00b24778))
* **indexer:** log an error when a ReorgBuffer index lookup finds the wrong block ([bf606f6](https://github.com/propeller-heads/tycho/commit/bf606f68715c0a99b1089bfbca4c9edf3f3af24a))
* **indexer:** reset an extractor's window when a delta insert fails ([4c60f5d](https://github.com/propeller-heads/tycho/commit/4c60f5d14485759f9e08753fae8225d0b425ac50))
* **indexer:** resolve code review findings for PR [#1303](https://github.com/propeller-heads/tycho/issues/1303) ([1ddc60d](https://github.com/propeller-heads/tycho/commit/1ddc60daa2168074ffe5df2dc81b00edaeac613b))
* **indexer:** return an error from DeltaWindow::new instead of panicking ([956010c](https://github.com/propeller-heads/tycho/commit/956010ceeb271356f464861a6268aa95b8dc12e7))


### Performance Improvements

* **indexer:** share block messages between the window and the broadcaster ([c3101a5](https://github.com/propeller-heads/tycho/commit/c3101a516e9d0eea77d411b2012025af30b1437f))

## [0.408.0](https://github.com/propeller-heads/tycho/compare/0.407.2...0.408.0) (2026-09-17)


### Features

* **execution:** accept Uniswap V2/V3 fork names in fallback encoder ([859c408](https://github.com/propeller-heads/tycho/commit/859c4089d188f5a8142d3c66fcae3fdc76a6d3f4))
* **execution:** encode fallback swaps for the TychoFallbackRouter ([311f2ce](https://github.com/propeller-heads/tycho/commit/311f2ce08b5001d712685347e7f1922ba9f36275))
* **execution:** encode fallback swaps for the TychoFallbackRouter ([#1434](https://github.com/propeller-heads/tycho/issues/1434)) ([54bcb02](https://github.com/propeller-heads/tycho/commit/54bcb025fa581d8465abd986d5d041a0129910d8))
* **execution:** reject Angstrom hooks in fallback swap encoding ([3812c5d](https://github.com/propeller-heads/tycho/commit/3812c5d39c5424e6e0bca6e1186172aedb258e4e))
* **execution:** serve all Uniswap V3 forks in fallback callback ([b238b1c](https://github.com/propeller-heads/tycho/commit/b238b1c2f0edb747fc28b5e5addf4de255220920))


### Bug Fixes

* **execution:** alias only Uniswap forks deployed on Ethereum ([e995f6b](https://github.com/propeller-heads/tycho/commit/e995f6b52451ae11bf29d524955ff0cc859706fc))
* **execution:** classify bad fallback user_data as InvalidInput ([dbd3c33](https://github.com/propeller-heads/tycho/commit/dbd3c3367c3c4214ba7f0ea96538ed5a6455a1d7))

## [0.407.2](https://github.com/propeller-heads/tycho/compare/0.407.1...0.407.2) (2026-09-16)


### Bug Fixes

* **indexer:** exit the services task on a pump error ([3d73f2b](https://github.com/propeller-heads/tycho/commit/3d73f2b8f4262febb4e8a2c62042ff552c9beb0c))

## [0.407.1](https://github.com/propeller-heads/tycho/compare/0.407.0...0.407.1) (2026-09-15)


### Bug Fixes

* **indexer:** instrument commit task body, not its JoinHandle ([5175b45](https://github.com/propeller-heads/tycho/commit/5175b45e45f96c0f0a6c81830b580ac4b3ef6b4f))
* **indexer:** instrument commit task body, not its JoinHandle ([#1408](https://github.com/propeller-heads/tycho/issues/1408)) ([1cf4934](https://github.com/propeller-heads/tycho/commit/1cf49342c3b40d58d778f9a2ab3f46b467123067))

## [0.407.0](https://github.com/propeller-heads/tycho/compare/0.406.2...0.407.0) (2026-09-15)


### Features

* **execution:** isolate Hashflow quote nonce sequences ([6db0a64](https://github.com/propeller-heads/tycho/commit/6db0a64ed5364e0196b97a85a4a564e73bbcdf26))
* **execution:** randomize the Hashflow effective trader per quote ([c8ea371](https://github.com/propeller-heads/tycho/commit/c8ea3718574bce0f9fc7741ec29a34623b7d05a2))


### Bug Fixes

* **simulation:** include the cold nonce slot in Hashflow gas ([efb019a](https://github.com/propeller-heads/tycho/commit/efb019aa62e4d75d4ab3f12bad642836d5552be5))
* stop Hashflow quotes from invalidating each other ([#1420](https://github.com/propeller-heads/tycho/issues/1420)) ([eb2990a](https://github.com/propeller-heads/tycho/commit/eb2990a2b89e5b18dff99de5eda26707c40c50ad))

## [0.406.2](https://github.com/propeller-heads/tycho/compare/0.406.1...0.406.2) (2026-09-15)


### Bug Fixes

* **deps:** bump rustls to 0.23.45 ([491d160](https://github.com/propeller-heads/tycho/commit/491d160f27eddf137ab77fd44f839f14648ffb1b))
* **deps:** bump rustls to 0.23.45 ([#1443](https://github.com/propeller-heads/tycho/issues/1443)) ([e87a4f3](https://github.com/propeller-heads/tycho/commit/e87a4f32ea692bbd4444be669b7ca2c4d91512f9))

## [0.406.1](https://github.com/propeller-heads/tycho/compare/0.406.0...0.406.1) (2026-09-15)


### Bug Fixes

* scope contract snapshot queries to the returned page ([6e8f1a1](https://github.com/propeller-heads/tycho/commit/6e8f1a1fe3c5e8e3c3f17bbc4fa1ba58d414f0c7))
* scope contract snapshot queries to the returned page ([#1273](https://github.com/propeller-heads/tycho/issues/1273)) ([f9c972c](https://github.com/propeller-heads/tycho/commit/f9c972c494280f99cb24fe0043f748cde8839c9e))

## [0.406.0](https://github.com/propeller-heads/tycho/compare/0.405.0...0.406.0) (2026-09-14)


### Features

* **execution:** add venue fallback contract for swap legs ([496fc9b](https://github.com/propeller-heads/tycho/commit/496fc9b0dea3bb2c90bb593862e364b5850351f9))
* **execution:** emit FellBack when the pAMM fails ([ad86a1e](https://github.com/propeller-heads/tycho/commit/ad86a1e7a441754b6bf1e86bf2d3a9fba43e548a))
* **execution:** rename FellBack to FallbackSwap and name the venue ([6e2e87d](https://github.com/propeller-heads/tycho/commit/6e2e87d53ed0890724db51979926d79183da9015))
* **execution:** venue fallback for swap legs via TychoFallbackRouter ([#1384](https://github.com/propeller-heads/tycho/issues/1384)) ([723d37f](https://github.com/propeller-heads/tycho/commit/723d37fcd3662213b00392391a5cab61b9c40129))


### Bug Fixes

* **execution:** cap gas forwarded to the pAMM try ([cad8dd5](https://github.com/propeller-heads/tycho/commit/cad8dd575d4be4e2e9684a8f63a3f0313ca57d5f))
* **execution:** gate TychoFallbackRouter.swap behind CALLER_ROLE ([7c30f72](https://github.com/propeller-heads/tycho/commit/7c30f72a923bdc4f51c3967e9da8dacb55cf054b))
* **execution:** make swap permissionless again, drop rescue ([388c422](https://github.com/propeller-heads/tycho/commit/388c422b755bf2a453d930c59c22d88941e24984))
* **execution:** name the cause when Fluid requests the wrong side ([46cf5bc](https://github.com/propeller-heads/tycho/commit/46cf5bc6098db66fea98abf9262cd77590a28a23))

## [0.405.0](https://github.com/propeller-heads/tycho/compare/0.404.2...0.405.0) (2026-09-14)


### Features

* **simulation:** serve Tempest from the price level stream ([eefc1ab](https://github.com/propeller-heads/tycho/commit/eefc1ab0e339d61676b0b22be6fa6105861a6146))

## [0.404.2](https://github.com/propeller-heads/tycho/compare/0.404.1...0.404.2) (2026-09-11)


### Bug Fixes

* **indexer:** base revert attr miss label on component existence ([78dd99f](https://github.com/propeller-heads/tycho/commit/78dd99f2d0f23c94a1a9918a622e96fe3ea67f37))

## [0.404.1](https://github.com/propeller-heads/tycho/compare/0.404.0...0.404.1) (2026-09-11)


### Bug Fixes

* **token-analyzer:** compute transfer fee without intermediate underflow ([6087b63](https://github.com/propeller-heads/tycho/commit/6087b63e77b84b4a27a14f3a45b94ac5d8e3f024))

## [0.404.0](https://github.com/propeller-heads/tycho/compare/0.403.0...0.404.0) (2026-09-11)


### Features

* **simulation:** pending-block state for Curve pools ([#1362](https://github.com/propeller-heads/tycho/issues/1362)) ([3513d46](https://github.com/propeller-heads/tycho/commit/3513d46c74bfc54224a7905b9c2ef472a2fd9b0a))
* **simulation:** re-export revm ([f850250](https://github.com/propeller-heads/tycho/commit/f85025062fa0be928467eb62ba7557a0e90d53b9))
* **simulation:** rebuild curve pools from a delta attribute ([5bf9153](https://github.com/propeller-heads/tycho/commit/5bf91535d575a23a793b785f9b320905f18bd8cf))


### Bug Fixes

* **simulation:** register vm:curve for pending indexing ([00a346f](https://github.com/propeller-heads/tycho/commit/00a346f1c6791c9e8058783779b881df3ebb1076))

## [0.403.0](https://github.com/propeller-heads/tycho/compare/0.402.0...0.403.0) (2026-09-11)


### Features

* **indexer:** count extractor restarts in extractor_restarts_total ([ac41ab1](https://github.com/propeller-heads/tycho/commit/ac41ab1bee9e79bae4bfa6d1764e4e08e8cda8f7))

## [0.402.0](https://github.com/propeller-heads/tycho/compare/0.401.0...0.402.0) (2026-09-11)


### Features

* **integration-test:** test ekubo_v3 and up_v3 on Robinhood Chain ([#1436](https://github.com/propeller-heads/tycho/issues/1436)) ([6469e33](https://github.com/propeller-heads/tycho/commit/6469e33d517b6d1587cb51199fee318d4fa6bcb3))
* **integration-test:** test ekubo_v3 on Robinhood Chain ([976acca](https://github.com/propeller-heads/tycho/commit/976accadb08f8925d17124e977f0e9adc6a24889))
* **integration-test:** test up_v3 on Robinhood Chain ([b45584f](https://github.com/propeller-heads/tycho/commit/b45584f252624a09c55870ffeff834f745f7ba34))

## [0.401.0](https://github.com/propeller-heads/tycho/compare/0.400.0...0.401.0) (2026-09-11)


### Features

* **execution:** enable positive slippage capture by default ([868df8e](https://github.com/propeller-heads/tycho/commit/868df8e138bd8edc76188cd70d9aa6d597627003))
* **execution:** take the router fee receiver as a constructor arg ([2de051e](https://github.com/propeller-heads/tycho/commit/2de051e019762c76111512c4fdd4d6679e7f48ed))


### Bug Fixes

* set fee calculator receiver at deployment time ([#1433](https://github.com/propeller-heads/tycho/issues/1433)) ([838bf6c](https://github.com/propeller-heads/tycho/commit/838bf6c153d9a5c84a40a3b2dbb039c0d5cd64ff))

## [0.400.0](https://github.com/propeller-heads/tycho/compare/0.399.0...0.400.0) (2026-09-10)


### Features

* **common:** add StorageError::TransactionConflict for concurrent aborts ([944868c](https://github.com/propeller-heads/tycho/commit/944868c2c8d380fb056348550c6c1c721f70ca07))


### Bug Fixes

* **storage:** retry conflicts via Unexpected, drop TransactionConflict ([38f9342](https://github.com/propeller-heads/tycho/commit/38f9342c378f4770ad561e4be299c5fa12ab96b4))
* **storage:** retry write batches on serialization failure ([e541e9b](https://github.com/propeller-heads/tycho/commit/e541e9bc41166ae06d2ea15739b1bd1cac3acded))

## [0.399.0](https://github.com/propeller-heads/tycho/compare/0.398.0...0.399.0) (2026-09-10)


### Features

* add Robinhood Ekubo V3 executor address ([ed45d21](https://github.com/propeller-heads/tycho/commit/ed45d21602358ee70cf9879c03fb7ef2c2de3bee))
* add Robinhood Ekubo V3 executor address ([#1425](https://github.com/propeller-heads/tycho/issues/1425)) ([7fe82fd](https://github.com/propeller-heads/tycho/commit/7fe82fdd0b3d7e8130684094fdc4348fe2f4e325))

## [0.398.0](https://github.com/propeller-heads/tycho/compare/0.397.0...0.398.0) (2026-09-10)


### Features

* **substreams:** index UP V3 on Robinhood Chain ([#1426](https://github.com/propeller-heads/tycho/issues/1426)) ([dcfc5a0](https://github.com/propeller-heads/tycho/commit/dcfc5a08fb088ba99004ebfe75424705b5844b96))

## [0.397.0](https://github.com/propeller-heads/tycho/compare/0.396.0...0.397.0) (2026-09-08)


### Features

* add metric executor deployment ([f58a55e](https://github.com/propeller-heads/tycho/commit/f58a55eebce95a60cf73792c263d71be50005100))
* add metric executor deployment ([#1421](https://github.com/propeller-heads/tycho/issues/1421)) ([6e2858d](https://github.com/propeller-heads/tycho/commit/6e2858d5cfe10bf8f7d34856ac4cc18c74380ac7))

## [0.396.0](https://github.com/propeller-heads/tycho/compare/0.395.0...0.396.0) (2026-09-08)


### Features

* **integration-test:** add --test-every-n-updates, alias the old flag ([07c64fe](https://github.com/propeller-heads/tycho/commit/07c64fe33090984aaffff5629d6c3f4119f1e39a))
* **integration-test:** allow --test-every-n-blocks with --partial-blocks ([2903018](https://github.com/propeller-heads/tycho/commit/290301886d477ffc7d2bbef96152fc85486a9785))
* **integration-test:** sample every Nth protocol update, not block ([3005f03](https://github.com/propeller-heads/tycho/commit/3005f03aa46b62ff0b04b305221356fdf006bc71))


### Bug Fixes

* **integration-test:** mark protocols skipped when the RPC poll times out ([36421b0](https://github.com/propeller-heads/tycho/commit/36421b0075e5e8ac28a5c3bd9fca78b32bb9c6f8))

## [0.395.0](https://github.com/propeller-heads/tycho/compare/0.394.0...0.395.0) (2026-09-08)


### Features

* integrate native RFQ protocol ([f7b8b5b](https://github.com/propeller-heads/tycho/commit/f7b8b5bb7ef7df468c23885ff9c240794c0ac49f))
* integrate native RFQ protocol ([#1244](https://github.com/propeller-heads/tycho/issues/1244)) ([c0ec407](https://github.com/propeller-heads/tycho/commit/c0ec40776103f6aa2175f5db5f4b6cd73d590bc0))
* **native:** migrate RFQ integration to router v6 ([ed084cb](https://github.com/propeller-heads/tycho/commit/ed084cb69ff3b85d185262fcad95fd2980c88663))


### Bug Fixes

* address Native integration review feedback ([9446093](https://github.com/propeller-heads/tycho/commit/944609350cd69b066322c667a624d018f2bf54ba))
* **execution:** support Native input over-delivery ([a09bdf4](https://github.com/propeller-heads/tycho/commit/a09bdf4225ba89fbd5fbde742750fdbf01869216))
* harden Native quote and executor handling ([6274323](https://github.com/propeller-heads/tycho/commit/6274323357c31315fecb2a9cab8e7eb217342f9e))
* **native:** address final review feedback ([d636d1c](https://github.com/propeller-heads/tycho/commit/d636d1cd73252897605a1ee76630ef51a1440b73))
* **native:** address follow-up review feedback ([507cee3](https://github.com/propeller-heads/tycho/commit/507cee352356d5774d1bfdc3e6c4731018b3ff49))
* **native:** address maintainer feedback ([3abf9f9](https://github.com/propeller-heads/tycho/commit/3abf9f9b3276a367b340612d303b84368958f90f))
* **native:** address second-round review feedback ([1fa47db](https://github.com/propeller-heads/tycho/commit/1fa47db36c5c8a9cf7b1708f19ab4e1a9e53e18e))
* **native:** annotate reviewed assembly for slither ([26e6c66](https://github.com/propeller-heads/tycho/commit/26e6c664af0ed0da6e12cbaa313c6444689418bb))
* **native:** enable RFQ quickstart ([7c05250](https://github.com/propeller-heads/tycho/commit/7c05250e2c30a9649fa5f23ef27abc9894bd7faa))
* **native:** enforce directional orderbook minimums ([42123d7](https://github.com/propeller-heads/tycho/commit/42123d7cc4b5deea34fc51cd6719c0a55ae2c4ea))
* **native:** reject zero polling intervals ([9933db6](https://github.com/propeller-heads/tycho/commit/9933db67b11bb55150b7fb214dda3deafe0644f7))
* **native:** retain conversion books for TVL normalization ([67b53ab](https://github.com/propeller-heads/tycho/commit/67b53ab4f8f1053450c9ffed904a2fa185baa0eb))
* **native:** select deterministic tvl conversion source ([e89ba6b](https://github.com/propeller-heads/tycho/commit/e89ba6b9881803603daddcbb9ad4a764d7d2c0cc))
* **native:** validate derived pricing values ([bc4d08d](https://github.com/propeller-heads/tycho/commit/bc4d08d50af4044324251bee419335131d5d0ad3))
* **native:** validate firm quote input amount ([e7edfaa](https://github.com/propeller-heads/tycho/commit/e7edfaa734fb6098775a951dcaa4101852e22c1d))
* **native:** validate orderbook price levels ([f4bf670](https://github.com/propeller-heads/tycho/commit/f4bf670cda4aaf5d1d6728aedc134f16b85dade1))
* update calldata.txt ([0eaa015](https://github.com/propeller-heads/tycho/commit/0eaa0158a5f5ae9e601bcf7c360124768b923805))
* update monad deployment config ([cdf9db5](https://github.com/propeller-heads/tycho/commit/cdf9db5ab5878acca1c16c32f48988fb874aa3bc))
* use safe Native midpoint calculations ([fe680db](https://github.com/propeller-heads/tycho/commit/fe680db10985e47b3376900e4ce090b717c9151a))

## [0.394.0](https://github.com/propeller-heads/tycho/compare/0.393.1...0.394.0) (2026-09-08)


### Features

* add Robinhood manifest and integration test for Ekubo V3 ([4acd2f1](https://github.com/propeller-heads/tycho/commit/4acd2f1afb4f1fb54bb2ab026eddb9213dd40852))
* pass the Ve33 address to Ekubo V3 substreams via module params ([c956670](https://github.com/propeller-heads/tycho/commit/c956670b3e92925781054f951a368f8f3bf05667))
* support Ekubo V3 Ve33 pools ([0877143](https://github.com/propeller-heads/tycho/commit/08771437bba0d835eeff6da915b290971086df2b))
* support Ekubo V3 Ve33 pools ([#1337](https://github.com/propeller-heads/tycho/issues/1337)) ([bc2d4db](https://github.com/propeller-heads/tycho/commit/bc2d4db197edb210e30b63c9cb1f102d65ba419c))
* **testing:** decode ekubo_v3 with its native state ([3818b51](https://github.com/propeller-heads/tycho/commit/3818b51b48369d68768d8a945831c8931007dc4f))
* **testing:** make robinhood-ekubo-v3 testable ([1b20a89](https://github.com/propeller-heads/tycho/commit/1b20a896e945134ca44cb5a04623f36c1909b344))
* **testing:** pick the executor for the chain under test ([d28bdfa](https://github.com/propeller-heads/tycho/commit/d28bdfa59e005fca7c4f8b65dd072fc90ffe2136))


### Bug Fixes

* adapt testVe33Swap to merged Ve33 ABI constraints ([7073a54](https://github.com/propeller-heads/tycho/commit/7073a54fde23448736c522b008b42e0f000bb2ef))
* resolve EkuboPoolQuote at enum_delegate expansion sites ([b0044ae](https://github.com/propeller-heads/tycho/commit/b0044ae0b732a2a5f9c72cb6867ea434a9262e67))
* **testing:** keep the generic RPC URL across multi-package runs ([8a723a5](https://github.com/propeller-heads/tycho/commit/8a723a5d82ee3f276cfdaae53d2ef93fede25453))

## [0.393.1](https://github.com/propeller-heads/tycho/compare/0.393.0...0.393.1) (2026-09-07)


### Bug Fixes

* correct the unsupported pool list in erc4626_filter ([#1322](https://github.com/propeller-heads/tycho/issues/1322)) ([11364de](https://github.com/propeller-heads/tycho/commit/11364de49b8741c86ccef20a508184613861fa36))

## [0.393.0](https://github.com/propeller-heads/tycho/compare/0.392.0...0.393.0) (2026-09-07)


### Features

* **execution:** update MetricExecutor to the MetricOmm pool interface ([7ff4994](https://github.com/propeller-heads/tycho/commit/7ff4994c3161222060314f01845a5efd9bf4d8ea))
* **metric:** gate quotability on the new priceProviderStatus field ([0a78182](https://github.com/propeller-heads/tycho/commit/0a78182345a3e59c80721634128f26448909096a))
* **metric:** support Robinhood Chain ([499163b](https://github.com/propeller-heads/tycho/commit/499163ba2977c53b7e77c98c8b29b6e6177f17ed))
* **rfq:** drive Metric depth walk by cumulativeInputVolume; fetch tvlFiat ([6b2a1e2](https://github.com/propeller-heads/tycho/commit/6b2a1e2a56f407dd91b9bc8a9e1625ad527038c3))
* **rfq:** migrate Metric integration to v1 API ([f167eb8](https://github.com/propeller-heads/tycho/commit/f167eb820cc95faadb31fce357c9b747e58af8b5))
* **rfq:** migrate Metric integration to v1 API ([#1220](https://github.com/propeller-heads/tycho/issues/1220)) ([61267c9](https://github.com/propeller-heads/tycho/commit/61267c971a1a3e65a8461b33cccfa03ab0a5d014))
* **rfq:** price Metric partial-bin fills pro-rata in integer units ([2a34a1c](https://github.com/propeller-heads/tycho/commit/2a34a1cf09764309eea779ef46ce2b52f2fc3488))
* **rfq:** skip Metric pools with empty depth ([c1aa202](https://github.com/propeller-heads/tycho/commit/c1aa202773ef28d9df36c2a78f08e5cdd6e9151e))
* **rfq:** take Metric input limits from depth cumulativeInputVolume ([c155ffc](https://github.com/propeller-heads/tycho/commit/c155ffccac5c92dc4c3ac784ff4b294a65466e01))


### Bug Fixes

* **execution:** silence Slither unused-return on the Metric pool swap ([5ae2fdc](https://github.com/propeller-heads/tycho/commit/5ae2fdc96feab4f158b3ae7e06a35b81fab9d08e))
* **metric:** decode explicit null depth as an empty book ([d9f4990](https://github.com/propeller-heads/tycho/commit/d9f4990d40a3a0717087e33bc58c4404036af712))


### Reverts

* drop unrelated Ramses ABI formatting ([934bba2](https://github.com/propeller-heads/tycho/commit/934bba20836f2e8d747c9fcf74b260e41990b959))

## [0.392.0](https://github.com/propeller-heads/tycho/compare/0.391.0...0.392.0) (2026-09-07)


### Features

* switch sf as provider for robinhood ([3b3d7f5](https://github.com/propeller-heads/tycho/commit/3b3d7f562dfe51993767daad740f64850088f995))
* switch sf as provider for robinhood ([#1419](https://github.com/propeller-heads/tycho/issues/1419)) ([3b710bc](https://github.com/propeller-heads/tycho/commit/3b710bc7843376b4483e9b6804770fc22b9cbf62))

## [0.391.0](https://github.com/propeller-heads/tycho/compare/0.390.0...0.391.0) (2026-09-07)


### Features

* **integration-test:** wire up Robinhood Chain protocols ([1372b11](https://github.com/propeller-heads/tycho/commit/1372b11eb5661795daf35f9cf7170cbec002105c))
* **integration-test:** wire up Robinhood Chain protocols ([#1418](https://github.com/propeller-heads/tycho/issues/1418)) ([6b12f35](https://github.com/propeller-heads/tycho/commit/6b12f35d48f220e16cfec5791c6de3bdcd813f6e))

## [0.390.0](https://github.com/propeller-heads/tycho/compare/0.389.0...0.390.0) (2026-09-05)


### Features

* **router-trades:** start each chain at its first v3 router ([#1415](https://github.com/propeller-heads/tycho/issues/1415)) ([034d9f2](https://github.com/propeller-heads/tycho/commit/034d9f23def3f88d0b9d64ad2aa08a47de34d62a))


### Performance Improvements

* **router-trades:** start each chain at its first v3 router ([630fe7f](https://github.com/propeller-heads/tycho/commit/630fe7fadef263e078c4c942133017f07567743b))

## [0.389.0](https://github.com/propeller-heads/tycho/compare/0.388.0...0.389.0) (2026-09-04)


### Features

* **router-trades:** index the per-client positive slippage exemption ([5b7b6b6](https://github.com/propeller-heads/tycho/commit/5b7b6b68fff035996d607629946cfb11ea924951)), closes [#1371](https://github.com/propeller-heads/tycho/issues/1371)
* **router-trades:** index the vault balances that hold router fees ([ac98632](https://github.com/propeller-heads/tycho/commit/ac98632983954459eb45efe8bcc56d7b2ca79c90))
* **router-trades:** name executors from a table and settle on one flag ([dad1739](https://github.com/propeller-heads/tycho/commit/dad173906c71caaff92f69321a8b420e9382b2d6))
* **router-trades:** skip a block that touched no router, with a block index ([88ec891](https://github.com/propeller-heads/tycho/commit/88ec891992f0daa609bd27ccf16eea15344520b6))


### Bug Fixes

* **router-trades:** read the fee bps scale off the calculator ([e7dd0a3](https://github.com/propeller-heads/tycho/commit/e7dd0a3f9751207abfb889f93d226ca6a4478224))
* **router-trades:** read the fee bps scale off the calculator ([#1412](https://github.com/propeller-heads/tycho/issues/1412)) ([a37407e](https://github.com/propeller-heads/tycho/commit/a37407e3d6e8915990c501dfeb818b2aa7205466))

## [0.388.0](https://github.com/propeller-heads/tycho/compare/0.387.0...0.388.0) (2026-09-04)


### Features

* **router-trades:** release the spkg packages apart from the image ([18e7d07](https://github.com/propeller-heads/tycho/commit/18e7d07762992b4dcb92469546b8c815b0857cdb))
* **router-trades:** release the spkg packages apart from the image ([#1401](https://github.com/propeller-heads/tycho/issues/1401)) ([4586a6a](https://github.com/propeller-heads/tycho/commit/4586a6a96dfb1b6ec22587f40b7c8e3068e249d8))

## [0.387.0](https://github.com/propeller-heads/tycho/compare/0.386.1...0.387.0) (2026-09-04)


### Features

* add sky executor ([af20b85](https://github.com/propeller-heads/tycho/commit/af20b852919b532e4a4508a9c7e846e46da43d8c))
* add sky executor ([#1393](https://github.com/propeller-heads/tycho/issues/1393)) ([856f3c1](https://github.com/propeller-heads/tycho/commit/856f3c1131921ccc6896c715856ada578ba3d8e1))

## [0.386.1](https://github.com/propeller-heads/tycho/compare/0.386.0...0.386.1) (2026-09-04)


### Bug Fixes

* **testing:** make Robinhood Chain packages testable ([d93a698](https://github.com/propeller-heads/tycho/commit/d93a698d014b33c9ffd3ef8e1a91282ac4990f6b))
* **testing:** make Robinhood Chain packages testable ([#1410](https://github.com/propeller-heads/tycho/issues/1410)) ([f39d07e](https://github.com/propeller-heads/tycho/commit/f39d07ee096a4182248c6f4179bc24880f1ce158))
* **testing:** set ROBINHOOD_RPC_URL for the Foundry fork tests ([f2b689f](https://github.com/propeller-heads/tycho/commit/f2b689fb893c6c65bdb4e1d108fe5285d81813c4)), closes [#1337](https://github.com/propeller-heads/tycho/issues/1337)
* **testing:** wire ROBINHOOD_RPC_URL through CI, and require it ([10d89ad](https://github.com/propeller-heads/tycho/commit/10d89adb27764913f76f8314fd2016ea7566dd54))

## [0.386.0](https://github.com/propeller-heads/tycho/compare/0.385.0...0.386.0) (2026-09-04)


### Features

* **simulation:** gate the first-in-block fee bet behind an opt-in ([def6079](https://github.com/propeller-heads/tycho/commit/def60799ab03148ba775a1f85aa33e2534f8913d))
* **simulation:** quote slipstream fees at the execution block ([901747a](https://github.com/propeller-heads/tycho/commit/901747ab2d236f493311c8c07a75a2aa701d453d))
* **simulation:** quote slipstream fees at the execution block ([#1359](https://github.com/propeller-heads/tycho/issues/1359)) ([ae6f2f4](https://github.com/propeller-heads/tycho/commit/ae6f2f4357c8d88acb6b03737a2403c5bc1b55c5))


### Bug Fixes

* **simulation:** harden the execution-block sweep after review ([b00d797](https://github.com/propeller-heads/tycho/commit/b00d797cb885cd7a2ca089c48ea56d2d224e4cbd))
* **simulation:** keep removed components out of the execution-block sweep ([b44a81c](https://github.com/propeller-heads/tycho/commit/b44a81c643d26f2c2c1eb9d16656830cd5cc8204))
* **simulation:** pass the chain at the decoder sites merged from main ([7c21b1a](https://github.com/propeller-heads/tycho/commit/7c21b1a71e4e118f0d3885f7f4f7a9c22a0299e1))
* **simulation:** set the chain in the fixture-replay decoder helper ([59c9bfc](https://github.com/propeller-heads/tycho/commit/59c9bfcbe8158e70f5696c388563f2b13e6df57a))

## [0.385.0](https://github.com/propeller-heads/tycho/compare/0.384.0...0.385.0) (2026-09-03)


### Features

* **router-trades:** value trades in USD from preferred tokens ([230eb98](https://github.com/propeller-heads/tycho/commit/230eb98f3abb0f6297f1647cab486f3e9925b019))
* **router-trades:** value trades in USD from preferred tokens ([#1398](https://github.com/propeller-heads/tycho/issues/1398)) ([232479e](https://github.com/propeller-heads/tycho/commit/232479e8f19857bf68f79bb25dad2e196e1ad8c2))


### Bug Fixes

* **router-trades:** correct the bsc and robinhood start blocks ([99f811f](https://github.com/propeller-heads/tycho/commit/99f811f38825aa9628b62babeb7628f205e3541d))

## [0.384.0](https://github.com/propeller-heads/tycho/compare/0.383.0...0.384.0) (2026-09-03)


### Features

* **substreams:** index Ramses V3 on Robinhood Chain ([ad835a0](https://github.com/propeller-heads/tycho/commit/ad835a08d69e0cc37eb92e505e316e4994f41518))
* **substreams:** index Ramses V3 on Robinhood Chain ([#1391](https://github.com/propeller-heads/tycho/issues/1391)) ([ad3a756](https://github.com/propeller-heads/tycho/commit/ad3a756cc36d69790cb8f7c59131873c49a840e7))

## [0.383.0](https://github.com/propeller-heads/tycho/compare/0.382.0...0.383.0) (2026-09-03)


### Features

* **substreams:** index RobinSwap V3 on Robinhood Chain ([70ee698](https://github.com/propeller-heads/tycho/commit/70ee698572602c58d7fb077efd5cfc5a53eb02f0))
* **substreams:** index RobinSwap V3 on Robinhood Chain ([#1390](https://github.com/propeller-heads/tycho/issues/1390)) ([a11cf61](https://github.com/propeller-heads/tycho/commit/a11cf61ac96da3107c64e304023a01c935c9cacf))

## [0.382.0](https://github.com/propeller-heads/tycho/compare/0.381.0...0.382.0) (2026-09-03)


### Features

* **substreams:** index SushiSwap V3 on Robinhood Chain ([24a6041](https://github.com/propeller-heads/tycho/commit/24a60418c018d4cbc6c2be7b9c87b7d6e216bbd6))
* **substreams:** index SushiSwap V3 on Robinhood Chain ([#1389](https://github.com/propeller-heads/tycho/issues/1389)) ([ca54e44](https://github.com/propeller-heads/tycho/commit/ca54e4400849f9b4a99c16fcec76e2570154c758))

## [0.381.0](https://github.com/propeller-heads/tycho/compare/0.380.0...0.381.0) (2026-09-03)


### Features

* **integration-test:** bypass the executor activation timelock in execution simulations ([#1324](https://github.com/propeller-heads/tycho/issues/1324)) ([8d731b7](https://github.com/propeller-heads/tycho/commit/8d731b7cf04d64a974e505b5d0d581dba9c841ab))

## [0.380.0](https://github.com/propeller-heads/tycho/compare/0.379.2...0.380.0) (2026-09-03)


### Features

* **substreams:** parameterize uniswap-v3-logs-only protocol type ([2f5181a](https://github.com/propeller-heads/tycho/commit/2f5181a53a1254a5a497afca15bd4497b3fd0141))
* **substreams:** parameterize uniswap-v3-logs-only protocol type ([#1388](https://github.com/propeller-heads/tycho/issues/1388)) ([36f54c1](https://github.com/propeller-heads/tycho/commit/36f54c1ccb7f1e8b343f9f8803a8f44de47db3ed))
* **testing:** add the Robinhood Substreams endpoint ([d010a04](https://github.com/propeller-heads/tycho/commit/d010a0461e26e448cc7216e3f8a1a7c1e763d5a4))
* **testing:** add the Robinhood Substreams endpoint ([#1392](https://github.com/propeller-heads/tycho/issues/1392)) ([b096ba5](https://github.com/propeller-heads/tycho/commit/b096ba5a3fca46cb624eeac586acd851d704b593))


### Bug Fixes

* **substreams:** declare the right map_pools_created output type ([36d7385](https://github.com/propeller-heads/tycho/commit/36d7385448cdcc81232e98d845059be450a13ef6))

## [0.379.2](https://github.com/propeller-heads/tycho/compare/0.379.1...0.379.2) (2026-09-03)


### Bug Fixes

* **router-trades:** isolate sink state by chain ([060f5fc](https://github.com/propeller-heads/tycho/commit/060f5fc2cee473bcae297cd26b532c0abf798f81))
* **router-trades:** isolate sink state by chain ([#1387](https://github.com/propeller-heads/tycho/issues/1387)) ([bcc4c62](https://github.com/propeller-heads/tycho/commit/bcc4c6240ecc3ca9e7baa302160f01b0b348e75f))

## [0.379.1](https://github.com/propeller-heads/tycho/compare/0.379.0...0.379.1) (2026-09-03)


### Bug Fixes

* **router-trades:** default Kaniko architecture ([d7ef9c1](https://github.com/propeller-heads/tycho/commit/d7ef9c1f29365483203ef854e801246503ea7920))
* **router-trades:** unblock release CI ([#1385](https://github.com/propeller-heads/tycho/issues/1385)) ([c3c1fd6](https://github.com/propeller-heads/tycho/commit/c3c1fd6e6c81246bbc1f92ba0769db2f56381569))

## [0.379.0](https://github.com/propeller-heads/tycho/compare/0.378.4...0.379.0) (2026-09-03)


### Features

* build and deploy the router-trades image ([6642fc8](https://github.com/propeller-heads/tycho/commit/6642fc8bbb5b134416b0bb7ed59ee225ee67f203))
* **execution:** add TychoRouter trades substreams ([9c7d36f](https://github.com/propeller-heads/tycho/commit/9c7d36f825f19b42a76d526d3bdb973609e34be0))
* **execution:** add TychoRouter trades substreams ([#1355](https://github.com/propeller-heads/tycho/issues/1355)) ([b9a1bfc](https://github.com/propeller-heads/tycho/commit/b9a1bfc8c919b8761f2630fc694278da0f71fcb8))
* **router-trades:** add new router and fee calculator addresses ([770bb8a](https://github.com/propeller-heads/tycho/commit/770bb8a860b48716a8a7bf8a513072838f1a5413))


### Bug Fixes

* **router-trades:** correct indexed trade semantics and per-chain pricing ([#1376](https://github.com/propeller-heads/tycho/issues/1376)) ([2fdd734](https://github.com/propeller-heads/tycho/commit/2fdd73468ecae22d464b71550bfccb4794129612))
* **router-trades:** isolate pricing failures by chain ([cd3d0e3](https://github.com/propeller-heads/tycho/commit/cd3d0e39fe72daf819fa12ef2a555ca368ac005d))

## [0.378.4](https://github.com/propeller-heads/tycho/compare/0.378.3...0.378.4) (2026-09-02)


### Bug Fixes

* **client:** increase Robinhood feed timeout ([bd932f5](https://github.com/propeller-heads/tycho/commit/bd932f52849b5ab8d1a27de4b4b84f290ab88740))
* **client:** increase Robinhood feed timeout ([#1383](https://github.com/propeller-heads/tycho/issues/1383)) ([6648830](https://github.com/propeller-heads/tycho/commit/66488304e1fdd3c0304807be94013a82d5d1152b))

## [0.378.3](https://github.com/propeller-heads/tycho/compare/0.378.2...0.378.3) (2026-09-02)


### Bug Fixes

* retry substreams auth failures once credential is proven ([47bc26b](https://github.com/propeller-heads/tycho/commit/47bc26b2613571b8bf73f5c5cfc72c0056771285))
* retry substreams auth failures once credential is proven ([#1382](https://github.com/propeller-heads/tycho/issues/1382)) ([a6a9155](https://github.com/propeller-heads/tycho/commit/a6a9155dfc84f9d003e915e9006d24c5ce063f97))

## [0.378.2](https://github.com/propeller-heads/tycho/compare/0.378.1...0.378.2) (2026-09-02)


### Bug Fixes

* **integration:** collect pAMM overrides for every venue Titan serves ([f1d8661](https://github.com/propeller-heads/tycho/commit/f1d86619f9b5b0e4da8e010730f800e94e055015))
* **integration:** replace a pAMM's overrides per block, not merge them ([a00e816](https://github.com/propeller-heads/tycho/commit/a00e81618fa04fc2c41981a1d684b6b968ba2c06))

## [0.378.1](https://github.com/propeller-heads/tycho/compare/0.378.0...0.378.1) (2026-09-02)


### Bug Fixes

* share one protocol cache across all extractors ([114a576](https://github.com/propeller-heads/tycho/commit/114a576c87ed351eef171276f02f120f45d1f101))
* share one protocol cache across all extractors ([#1381](https://github.com/propeller-heads/tycho/issues/1381)) ([452a7d1](https://github.com/propeller-heads/tycho/commit/452a7d1fab328e2521c18a800b3dc754c1f1939b))

## [0.378.0](https://github.com/propeller-heads/tycho/compare/0.377.0...0.378.0) (2026-09-02)


### Features

* add extractor supervisor with fault tolerance and exponential backoff ([c4a02c5](https://github.com/propeller-heads/tycho/commit/c4a02c5f83f41e96d9cfc48436e4f42966e7617c))
* add extractor supervisor with fault tolerance and exponential backoff ([#1026](https://github.com/propeller-heads/tycho/issues/1026)) ([f459efd](https://github.com/propeller-heads/tycho/commit/f459efdd291e35b070e8e942340f82194a79e734))


### Bug Fixes

* honor control messages during restart backoff ([ab7e252](https://github.com/propeller-heads/tycho/commit/ab7e252dd7d3955fa66ce68ec79d0868b445434f))
* propagate errors in download_file_from_s3 instead of panicking ([8a1e715](https://github.com/propeller-heads/tycho/commit/8a1e7156a3c968fa40b98eabf741d305325dad48))
* raise extractor restart backoff floor to 60s ([69e1ce2](https://github.com/propeller-heads/tycho/commit/69e1ce249a4d19c9e623d148d864cff94d60e6df))
* reset restart backoff after a healthy extractor run ([8071f50](https://github.com/propeller-heads/tycho/commit/8071f5055736c9f71504d335c6529592cc8f08c9))
* restore calldata.txt test fixture to main's version ([7262aaa](https://github.com/propeller-heads/tycho/commit/7262aaaa509804cf70b39bb47de3b82783b3083b))
* send SubscriptionEnded to WS clients when an extractor channel closes ([a076ecf](https://github.com/propeller-heads/tycho/commit/a076ecf182acdbfbb70deb978ae587ee8781630f))
* shut the process down when a supervisor exits with an error ([9ac033d](https://github.com/propeller-heads/tycho/commit/9ac033dd6ba3327a544bdcaff38da309f0dda104))
* start extractor restart backoff at 1s ([0487153](https://github.com/propeller-heads/tycho/commit/0487153131957ad97a0603303b53d800cd9a03b9))
* **storage:** init flushed_block_height in new_instance ([ff79da7](https://github.com/propeller-heads/tycho/commit/ff79da7df7d2179d7381c33e9a9f210aa10c9338))

## [0.377.0](https://github.com/propeller-heads/tycho/compare/0.376.0...0.377.0) (2026-09-02)


### Features

* **sky:** add Sky (ex-MakerDAO) Ethereum integration ([#1321](https://github.com/propeller-heads/tycho/issues/1321)) ([229c834](https://github.com/propeller-heads/tycho/commit/229c83437b06f02bd3e5ad5649b6b719e7ded0bc))

## [0.376.0](https://github.com/propeller-heads/tycho/compare/0.375.0...0.376.0) (2026-09-01)


### Features

* reduce fee calculator timelock to 1 day ([7134968](https://github.com/propeller-heads/tycho/commit/7134968f94a6abb643f56113eba1a6c3bf4412c3))
* reduce fee calculator timelock to 1 day ([#1373](https://github.com/propeller-heads/tycho/issues/1373)) ([a19c795](https://github.com/propeller-heads/tycho/commit/a19c79541e9c895e9fe6a5bcb11632cdc90d2a42))

## [0.375.0](https://github.com/propeller-heads/tycho/compare/0.374.0...0.375.0) (2026-09-01)


### Features

* add write-cache flush to CachedGateway and ExtractorGateway ([1fab0b0](https://github.com/propeller-heads/tycho/commit/1fab0b08fa4d4926e1b882189ae895baad063ee8))
* count revert misses per attribute with component_found label ([c1dfef2](https://github.com/propeller-heads/tycho/commit/c1dfef29251bd161c46a3ca591405a1809ccb786))
* **indexer:** retain committing blocks in ReorgBuffer until released ([d8cab45](https://github.com/propeller-heads/tycho/commit/d8cab456b1dbfbe6a6d0328679ce6096418fb492))
* label revert component-not-found counter by cause ([6eb5ee8](https://github.com/propeller-heads/tycho/commit/6eb5ee8e0da8e93552b4eaed90176dd72b90c6c4))
* register revert attr miss counter at zero ([8936ffb](https://github.com/propeller-heads/tycho/commit/8936ffb06ff4bd4ecdc401386b98cb73251de471))
* **storage:** track the flushed block height in CachedGateway ([e784648](https://github.com/propeller-heads/tycho/commit/e7846489a5cb5d176a71fc7df7e6640cd28f436e))


### Bug Fixes

* exclude born-in-range deleted attrs from revert lookups ([d9aa66e](https://github.com/propeller-heads/tycho/commit/d9aa66e682dc53bbf0e9f46e94968ab450b76bec))
* resolve revert lookups from retained blocks instead of awaiting commits ([bd553f3](https://github.com/propeller-heads/tycho/commit/bd553f36fb2bc403842db0bf3212ea3206215ae0))
* restore pre-range value for same-tx delete-then-recreate reverts ([950be01](https://github.com/propeller-heads/tycho/commit/950be014a9cd4c465f3b9d1333c26f624f89ca97))
* restore prior value for attrs deleted then recreated in reverted range ([5f9609f](https://github.com/propeller-heads/tycho/commit/5f9609f33e48998f635bc401f3c746107ab04350))
* revert missing-component attrs as deletions, not fatal ([cf8dfee](https://github.com/propeller-heads/tycho/commit/cf8dfeefb394ba13493f76edeeb41a7c0aabd04f))
* settle pending DB commit on revert only when buffer lookups miss ([6c751b5](https://github.com/propeller-heads/tycho/commit/6c751b5c818e076a0c189b65980a525fc5398bb3))
* skip revert deletions for attrs created and deleted inside the range ([cd7ee8b](https://github.com/propeller-heads/tycho/commit/cd7ee8bcbe284a12e7201e88a27fc117ed9ee001))
* wait for pending DB commit before revert lookups ([fcf8721](https://github.com/propeller-heads/tycho/commit/fcf8721c56549efe5a3d677c921acdf20fe1c189))

## [0.374.0](https://github.com/propeller-heads/tycho/compare/0.373.1...0.374.0) (2026-09-01)


### Features

* **execution:** add per-client positive slippage exemptions ([d4cbc23](https://github.com/propeller-heads/tycho/commit/d4cbc23af5054f18437096da84879582605d36f5))
* **execution:** add per-client positive slippage exemptions ([#1371](https://github.com/propeller-heads/tycho/issues/1371)) ([015dac1](https://github.com/propeller-heads/tycho/commit/015dac153a28d9fc747bb726ba6f44cfd1c2152f))

## [0.373.1](https://github.com/propeller-heads/tycho/compare/0.373.0...0.373.1) (2026-09-01)


### Bug Fixes

* decouple partition retention from partition creation ([16b496a](https://github.com/propeller-heads/tycho/commit/16b496ac84182ea1c36ced3521aee15fa88d127f))
* decouple partition retention from partition creation ([#1323](https://github.com/propeller-heads/tycho/issues/1323)) ([3c04de4](https://github.com/propeller-heads/tycho/commit/3c04de46d307b9c78e9147de14875eb75a2dd193))
* share the retention setting between drop and cleanup jobs ([152b561](https://github.com/propeller-heads/tycho/commit/152b561831c83a580a05c13a5f535865852a1371))

## [0.373.0](https://github.com/propeller-heads/tycho/compare/0.372.0...0.373.0) (2026-09-01)


### Features

* prepare for the router redeploy ([#1368](https://github.com/propeller-heads/tycho/issues/1368)) ([91161f2](https://github.com/propeller-heads/tycho/commit/91161f2f871da28557275f583d29bd860a415430))
* remove minAmountOut slippage cap ([6acbb85](https://github.com/propeller-heads/tycho/commit/6acbb85a68db90cf326b73336993448bfff9484b))


### Bug Fixes

* reduce executor activation timelock to 1 day ([0da9e68](https://github.com/propeller-heads/tycho/commit/0da9e6818cb4041c77f79beaa28c0330f5d4987d))

## [0.372.0](https://github.com/propeller-heads/tycho/compare/0.371.1...0.372.0) (2026-09-01)


### ⚠ BREAKING CHANGES

* **execution:** TychoExecutorEncoderBuilder is removed from the public API.

Co-Authored-By: Claude Fable 5 <noreply@anthropic.com>

### Features

* **execution:** remove the TychoExecutorEncoder ([fd14a7b](https://github.com/propeller-heads/tycho/commit/fd14a7b9d4579cde3c8ec7d09b3e78c000910704))


### Bug Fixes

* **execution:** report the panic message from encoding threads ([f60ed7b](https://github.com/propeller-heads/tycho/commit/f60ed7baabb947a5f2d79e021e8ff69a175286f4))


### Performance Improvements

* **execution:** encode swap groups and solutions in parallel ([7f6620c](https://github.com/propeller-heads/tycho/commit/7f6620ca861150b3a63cb539edeb85f0e5712c26))
* **execution:** spawn encoding threads only for quote requests ([5dcd2dc](https://github.com/propeller-heads/tycho/commit/5dcd2dc761db87a0153c2cded9d49cb3f83540d0))
* **execution:** validate solutions before requesting quotes ([5420627](https://github.com/propeller-heads/tycho/commit/5420627af73f8991f082b777981213a224d4b18e))

## [0.371.1](https://github.com/propeller-heads/tycho/compare/0.371.0...0.371.1) (2026-08-31)


### Bug Fixes

* classify token analysis reverts as bad tokens ([63334ed](https://github.com/propeller-heads/tycho/commit/63334ed3f6b5a9536859188706271eed5d2ef44e))

## [0.371.0](https://github.com/propeller-heads/tycho/compare/0.370.2...0.371.0) (2026-08-31)


### Features

* re-analyze recently traded quality-5 tokens ([d769f12](https://github.com/propeller-heads/tycho/commit/d769f12dc30567fe46211590528a7da449f97c00))


### Bug Fixes

* fetch all pages before analysis and log pass outcomes ([b653a85](https://github.com/propeller-heads/tycho/commit/b653a859c0edc6740f90cf68c2711db168ca459b))
* replace unwrap_or_else with unwrap_or_default for clippy ([ce79bbf](https://github.com/propeller-heads/tycho/commit/ce79bbf878f13c22783b37ec68d1eece664dc4e3))

## [0.370.2](https://github.com/propeller-heads/tycho/compare/0.370.1...0.370.2) (2026-08-29)


### Bug Fixes

* republish crates after partial 0.370.1 publish ([c619d1f](https://github.com/propeller-heads/tycho/commit/c619d1f476e6fb61bb6908ae07e379850e77d82e))
* republish crates after partial 0.370.1 publish ([#1367](https://github.com/propeller-heads/tycho/issues/1367)) ([0871f4e](https://github.com/propeller-heads/tycho/commit/0871f4eb73d4ee658b13571198c0d2aae88ca406))

## [0.370.1](https://github.com/propeller-heads/tycho/compare/0.370.0...0.370.1) (2026-08-29)


### Bug Fixes

* **simulation:** keep the Angstrom filter when a caller filter is set ([5119ea7](https://github.com/propeller-heads/tycho/commit/5119ea774148712bdfb3eda62dc3d445b0a69e94))
* **simulation:** keep the Angstrom filter when a caller filter is set ([#1366](https://github.com/propeller-heads/tycho/issues/1366)) ([a54c6dc](https://github.com/propeller-heads/tycho/commit/a54c6dc3a54951f5a7f7c2d0086e511c395be366))

## [0.370.0](https://github.com/propeller-heads/tycho/compare/0.369.0...0.370.0) (2026-08-28)


### Features

* **execution:** fetch 10 blocks of Angstrom attestations ([06a0b35](https://github.com/propeller-heads/tycho/commit/06a0b3579699e549c1d1ba2fbb72fd95df803c07))
* **execution:** fetch 10 blocks of Angstrom attestations ([#1363](https://github.com/propeller-heads/tycho/issues/1363)) ([858f8cb](https://github.com/propeller-heads/tycho/commit/858f8cb159479ddbd8836817d8a1ad1d61948ef7))

## [0.369.0](https://github.com/propeller-heads/tycho/compare/0.368.1...0.369.0) (2026-08-28)


### Features

* **fluid:** decode resolver state from pending attributes ([18bc17d](https://github.com/propeller-heads/tycho/commit/18bc17dd7f341fc5bf78584055cfe53298c81d2c))
* **pending:** pass target block state to delta indexers ([f28e67e](https://github.com/propeller-heads/tycho/commit/f28e67e62d899336830e37b77b3707774f821f3c))
* **simulation:** apply native balance overrides per call ([84c73a6](https://github.com/propeller-heads/tycho/commit/84c73a63eefe9c633f515c33d24fb401f65449a7))
* **simulation:** Groundwork for VM protocols as native mid-block processors ([#1347](https://github.com/propeller-heads/tycho/issues/1347)) ([0a4e1f6](https://github.com/propeller-heads/tycho/commit/0a4e1f62d01ab2c28f07f091fe54c138f3be7297))

## [0.368.1](https://github.com/propeller-heads/tycho/compare/0.368.0...0.368.1) (2026-08-27)


### Bug Fixes

* encode Bebop original taker amount ([8bfa6db](https://github.com/propeller-heads/tycho/commit/8bfa6dbaa24fbd1df4ed7c15e86103c645c16e5d))
* encode Bebop original taker amount ([#1329](https://github.com/propeller-heads/tycho/issues/1329)) ([479f665](https://github.com/propeller-heads/tycho/commit/479f665287683fbdc38053cc13e5fc8ff51aaae0))
* resolve Bebop PR conflicts ([1f81bc0](https://github.com/propeller-heads/tycho/commit/1f81bc01bf20621798366bb8c673aa436ea27ec4))

## [0.368.0](https://github.com/propeller-heads/tycho/compare/0.367.0...0.368.0) (2026-08-27)


### Features

* **slipstreams:** index the third Slipstream factory ([5cfb1f0](https://github.com/propeller-heads/tycho/commit/5cfb1f05b8722e1ac459c2d93597ea6ea985a872))
* **slipstreams:** index the third Slipstream factory ([#1351](https://github.com/propeller-heads/tycho/issues/1351)) ([468355b](https://github.com/propeller-heads/tycho/commit/468355bfcf78340dbe95d155d4a69d7808a33ed5))


### Bug Fixes

* **testing:** decode aerodrome_slipstreams with its native state ([7b2cc89](https://github.com/propeller-heads/tycho/commit/7b2cc8905cca90da2f003604d29e8d7f5c3926ca))

## [0.367.0](https://github.com/propeller-heads/tycho/compare/0.366.1...0.367.0) (2026-08-26)


### Features

* add --test-every-n-blocks flag and sampling predicate ([9b5e3ea](https://github.com/propeller-heads/tycho/commit/9b5e3ea885be99d394cfd32fd9aa6269db6d57e2))
* fetch sampled test blocks by number in sampled mode ([6e03226](https://github.com/propeller-heads/tycho/commit/6e032267bbcf1f6a07855579390e5f349f9220cd))
* sample protocol-stream tests every N blocks ([a005eca](https://github.com/propeller-heads/tycho/commit/a005eca62261f9c7f11d093d1376d2f09d97fc4a))

## [0.366.1](https://github.com/propeller-heads/tycho/compare/0.366.0...0.366.1) (2026-08-25)


### Bug Fixes

* increase 'days since last traded' base token default ([5977217](https://github.com/propeller-heads/tycho/commit/5977217ecc04cee7c0c2ad1dadaa621f89e58ad9))
* support polygon and robinhood in simulation examples ([75de120](https://github.com/propeller-heads/tycho/commit/75de120e21659461c82f87ded54d6e602501c318))
* update Base tokens filter default and simulation exampled ([#1356](https://github.com/propeller-heads/tycho/issues/1356)) ([4e4c5d3](https://github.com/propeller-heads/tycho/commit/4e4c5d3d6b7d497f3cdb42d1f24c245262b8f7ca))

## [0.366.0](https://github.com/propeller-heads/tycho/compare/0.365.0...0.366.0) (2026-08-25)


### Features

* add liquidityparty executor ([988e554](https://github.com/propeller-heads/tycho/commit/988e5543c7304ef57b0977b136159e07d71bcbc2))
* add liquidityparty executor ([#1314](https://github.com/propeller-heads/tycho/issues/1314)) ([45abef7](https://github.com/propeller-heads/tycho/commit/45abef76e0c98ccd398c6db664bfef2e93c05ac5))

## [0.365.0](https://github.com/propeller-heads/tycho/compare/0.364.0...0.365.0) (2026-08-25)


### Features

* **sushiswap-v2:** enable Base in the live integration test ([c050eec](https://github.com/propeller-heads/tycho/commit/c050eec95c50bbb77ed3a8f2f87388c81b4f29ea))
* **sushiswap-v2:** register Base support in execution and examples ([075bd25](https://github.com/propeller-heads/tycho/commit/075bd2553df5d53581e5c23427a9488ba64b3155))
* **sushiswap-v2:** register Base support in execution and examples ([#1305](https://github.com/propeller-heads/tycho/issues/1305)) ([4218e30](https://github.com/propeller-heads/tycho/commit/4218e3095681dd580128abb46b8d252f2d1050f8))

## [0.364.0](https://github.com/propeller-heads/tycho/compare/0.363.0...0.364.0) (2026-08-24)


### Features

* **sim:** cache get_amount_limits per (sell, buy) pair (bypassed under live overrides) ([1d4b417](https://github.com/propeller-heads/tycho/commit/1d4b417f53cc8cbd85c7acc95b00d62ad458b5ea))
* **sim:** compute spot price lazily on cache miss (bypassed under live overrides) ([07393cb](https://github.com/propeller-heads/tycho/commit/07393cb34b52c41d7e7a64d91f9a705f82c7bf13))
* **sim:** invalidate and re-warm caches in update_pool_state ([19a4894](https://github.com/propeller-heads/tycho/commit/19a4894b9471044515e6734b14148b567b418591))
* **sim:** lazy spot prices + limit caching for VM get_amount_out ([#1219](https://github.com/propeller-heads/tycho/issues/1219)) ([1c12861](https://github.com/propeller-heads/tycho/commit/1c12861de961bc9547c75d1b58b2cd394f5cde03))
* **sim:** stop eager spot-price recompute in get_amount_out; invalidate caches (override pools stay eager) ([1da181e](https://github.com/propeller-heads/tycho/commit/1da181e04f075b9d1582372903d85e0b8705ac73))


### Bug Fixes

* **sim:** clear limit_cache on block-env change in delta_transition ([43c592d](https://github.com/propeller-heads/tycho/commit/43c592d6013ef40221a6178abe0e4031a9324768))
* **sim:** clone spot_price_caller in manual Clone impl ([4cb410a](https://github.com/propeller-heads/tycho/commit/4cb410addfe3dad41aa2d01b3a6b6c4711ba4e69))
* **simulation:** exclude bench fixtures and test assets from cargo package ([a155dca](https://github.com/propeller-heads/tycho/commit/a155dcafd1fff484526a4f2b5527dc578fd09cf3))
* **simulation:** import SHARED_TYCHO_DB in state tests ([5d4bd44](https://github.com/propeller-heads/tycho/commit/5d4bd448e30a3e7f43e059e13ef53a01bc45ee13))
* **simulation:** stamp cached VM limits with block context; collapse caches ([94c400f](https://github.com/propeller-heads/tycho/commit/94c400f2a6448ab91381397db638160f915f0b3b)), closes [#1219](https://github.com/propeller-heads/tycho/issues/1219)

## [0.363.0](https://github.com/propeller-heads/tycho/compare/0.362.0...0.363.0) (2026-08-24)


### Features

* **execution:** execute pAMMs via Titan's PropAMMRouter ([b162696](https://github.com/propeller-heads/tycho/commit/b162696d5c0cbb8cc7db35d67dfa2b0ce1303bcc)), closes [#1212](https://github.com/propeller-heads/tycho/issues/1212) [propeller-heads/fynd#402](https://github.com/propeller-heads/fynd/issues/402)
* **execution:** model the PropAMMFallback executor ([28be11f](https://github.com/propeller-heads/tycho/commit/28be11f2122ef8229216422b5e697cae5bff8369))
* **simulation:** route pAMM swaps via the PropAMMRouter by default ([329d5ab](https://github.com/propeller-heads/tycho/commit/329d5ab155e1731d42cbd28357eabdcdfe416e84))
* **simulation:** select venues that execute via the fallback router ([6a7d46b](https://github.com/propeller-heads/tycho/commit/6a7d46b12877e7da3ec5929a0bdfde34ef7af48f))
* **simulation:** select venues that execute via the PropAMMRouter ([#1335](https://github.com/propeller-heads/tycho/issues/1335)) ([c69e3a1](https://github.com/propeller-heads/tycho/commit/c69e3a1486cd7218a98233f8e19cb96ae3f18061))


### Bug Fixes

* **execution:** correct the PropAMMFallback test executor address ([0a60729](https://github.com/propeller-heads/tycho/commit/0a60729dcf1cff2d83072eba53a3aaeb19de23bd))
* **execution:** count the PropAMMRouter's transferFrom once ([8be6bb0](https://github.com/propeller-heads/tycho/commit/8be6bb088d8636c02bffbfa5d8760ed7a5bd2b2e))
* **execution:** pass expectedAmountOut in the PropAMMFallback tests ([412ca0a](https://github.com/propeller-heads/tycho/commit/412ca0a7098279d2ab59abd8065009eb1d0cdaf2))

## [0.362.0](https://github.com/propeller-heads/tycho/compare/0.361.0...0.362.0) (2026-08-24)


### Features

* **execution:** add the deployed PropAMMFallbackExecutor address ([9f002be](https://github.com/propeller-heads/tycho/commit/9f002be873c69f22c90991e6c1e0595161fdfc98))
* **execution:** execute pAMMs via Titan's PropAMMRouter ([37bc5a1](https://github.com/propeller-heads/tycho/commit/37bc5a173363117ab5f3d739d23fc4bec51db13d)), closes [#1212](https://github.com/propeller-heads/tycho/issues/1212) [propeller-heads/fynd#402](https://github.com/propeller-heads/fynd/issues/402)
* **execution:** fall back to Uniswap V3 when a pAMM reverts ([#1278](https://github.com/propeller-heads/tycho/issues/1278)) ([80f5921](https://github.com/propeller-heads/tycho/commit/80f592179edcc266e07c381796d85557afd9f308))
* **execution:** model the PropAMMFallback executor ([cf41763](https://github.com/propeller-heads/tycho/commit/cf41763223cd43edad4e9bfdad6d4c48a455f748))


### Bug Fixes

* **execution:** correct the PropAMMFallback test executor address ([27c7acf](https://github.com/propeller-heads/tycho/commit/27c7acfcce7582a7a4b3561e145de0e4c800b0ae))
* **execution:** count the PropAMMRouter's transferFrom once ([d75e1f1](https://github.com/propeller-heads/tycho/commit/d75e1f18ab662d336a0c6c5730f521c698ae366a))
* **execution:** pass expectedAmountOut in the PropAMMFallback tests ([466c47e](https://github.com/propeller-heads/tycho/commit/466c47e5be577e06835d1db433fae3f9bb43bbcd))

## [0.361.0](https://github.com/propeller-heads/tycho/compare/0.360.0...0.361.0) (2026-08-24)


### Features

* **simulation:** quote balancer_v3 natively ([b2b4536](https://github.com/propeller-heads/tycho/commit/b2b453648dd4011b0706bcbf1a562f950643c683))
* **simulation:** quote balancer_v3 natively ([#1326](https://github.com/propeller-heads/tycho/issues/1326)) ([6574281](https://github.com/propeller-heads/tycho/commit/6574281755d9dff06210308119137f5555b7c322))

## [0.360.0](https://github.com/propeller-heads/tycho/compare/0.359.0...0.360.0) (2026-08-20)


### Features

* **execution:** register the deployed PropAMMExecutor on ethereum ([b1bbfd7](https://github.com/propeller-heads/tycho/commit/b1bbfd7b863eff0ef7f164288a163d9775d1d3ee))
* integrate the Titan pAMM price level stream ([3413268](https://github.com/propeller-heads/tycho/commit/3413268b001120dcc39a06cfda136566dfd32a11))
* integrate the Titan pAMM price level stream ([#1212](https://github.com/propeller-heads/tycho/issues/1212)) ([da6f6ec](https://github.com/propeller-heads/tycho/commit/da6f6ec9739756f183d71b25f4593f655c131353))
* **simulation:** add Bebop and TaurusFi to the price level stream defaults ([08b3758](https://github.com/propeller-heads/tycho/commit/08b37586ab4a7e47cf846969232ebdc9abd5be7f))
* **simulation:** add Metric pAMM to price level stream defaults ([4c6a0bb](https://github.com/propeller-heads/tycho/commit/4c6a0bb7c22da464db482ab694c52a853108b6e5))
* **simulation:** add pAMM deny-list to the price level stream ([787a815](https://github.com/propeller-heads/tycho/commit/787a815cfdefe206eb26500bd0a9f51f710206a0))
* **simulation:** allow overriding the auto-detected pAMM gas cost ([9ef37bb](https://github.com/propeller-heads/tycho/commit/9ef37bb70c0536f1a1f66df7de67a04e3db9821d))


### Bug Fixes

* diff price level snapshots globally to drop vanished venues ([83ed82b](https://github.com/propeller-heads/tycho/commit/83ed82b2abd60113520f39cee3517b39163a04da))
* distinguish RPC failures from misses when awaiting target block ([733518c](https://github.com/propeller-heads/tycho/commit/733518c9bac728ec71189479449e7614560df9c4))
* **execution:** regenerate calldata ([b1b3fd7](https://github.com/propeller-heads/tycho/commit/b1b3fd786963ec02773e42cd677b3f83c2d1498d))
* **integration-test:** honor --max-blocks in price-level-stream-only runs ([270ff56](https://github.com/propeller-heads/tycho/commit/270ff568416e76011218114d4d065669d706a7d4))
* **integration-test:** treat Metric's FeedStalled as an expected stale-skip ([61a716a](https://github.com/propeller-heads/tycho/commit/61a716a6984b1d53990bec0bc645f8714739e097))
* keep stream termination monitoring armed across select iterations ([50f445e](https://github.com/propeller-heads/tycho/commit/50f445ef39092c8f088dae7d53dcec5eca9803f8))
* reject quotes landing in a non-monotonic ladder segment ([f728f59](https://github.com/propeller-heads/tycho/commit/f728f5929d0d848df03174abff9883716f993139))
* retry after a failed target-block fetch instead of dropping ([2543a3f](https://github.com/propeller-heads/tycho/commit/2543a3ff036d6bd91afb253946dda255361abf21))
* **simulation:** refresh the pAMM gas measurements ([7e4fadf](https://github.com/propeller-heads/tycho/commit/7e4fadfa90404298bbb70c41e9af2f979922e51f))
* skip out-of-order price level frames ([68f14c0](https://github.com/propeller-heads/tycho/commit/68f14c0c0ea5a86a000e76c140e87bb8ee69c7bb))
* skip zero-amount_out quotes when computing spot price ([c5b0aec](https://github.com/propeller-heads/tycho/commit/c5b0aecf4318ec433989b1df868cee161467ebfc))
* warn when interpolation hits a non-monotonic quote ladder ([9737eb2](https://github.com/propeller-heads/tycho/commit/9737eb24e051a07d501676e18ed7e9bccbfd9859))
* warn when the price level stream is configured to serve nothing ([f16cc53](https://github.com/propeller-heads/tycho/commit/f16cc53cef46f25f4a518528ba7d602c159979e0))

## [0.359.0](https://github.com/propeller-heads/tycho/compare/0.358.1...0.359.0) (2026-08-20)


### ⚠ BREAKING CHANGES

* **execution:** require explicit native wrap swaps in solutions (#1328)
* **execution:** require explicit native wrap swaps in solutions

### Features

* **execution:** require explicit native wrap swaps in solutions ([bbac62b](https://github.com/propeller-heads/tycho/commit/bbac62bfcf885763c017a9239999a7825be2b5c5))
* **execution:** require explicit native wrap swaps in solutions ([#1328](https://github.com/propeller-heads/tycho/issues/1328)) ([ffb4a2c](https://github.com/propeller-heads/tycho/commit/ffb4a2c1f45d7b0f067d8de8fbbc7ff31aebb3ed))


### Bug Fixes

* add height-aware purge_to to ReorgBuffer ([c2ce8b8](https://github.com/propeller-heads/tycho/commit/c2ce8b87b3f905c5bf9958d28bfb9b52abd4b4a2))
* **indexer:** address review feedback on revert fatal paths ([72a580b](https://github.com/propeller-heads/tycho/commit/72a580b972ee00c7ca68d35094e4108a496eef28))
* survive reverts targeting blocks not sealed in the reorg buffer ([60f66a2](https://github.com/propeller-heads/tycho/commit/60f66a22ae9cb3566b1376fb12987c98dc9e789f))
* tighten revert hash-miss fallbacks to provable shapes ([79ea29e](https://github.com/propeller-heads/tycho/commit/79ea29e3bbe30f01e56bc9e2e235098292f99c56))

## [0.358.1](https://github.com/propeller-heads/tycho/compare/0.358.0...0.358.1) (2026-08-19)


### Bug Fixes

* **deps:** resolve RUSTSEC-2026-0258 (h2 unbounded empty DATA frames) ([fc8c95a](https://github.com/propeller-heads/tycho/commit/fc8c95aca95affb0068bc9d1fcadef9fa0dc88a3))
* **deps:** resolve RUSTSEC-2026-0258 (h2 unbounded empty DATA frames) ([#1332](https://github.com/propeller-heads/tycho/issues/1332)) ([979abe5](https://github.com/propeller-heads/tycho/commit/979abe576900192e825ddf34aa4d69b7eb5d5ced))

## [0.358.0](https://github.com/propeller-heads/tycho/compare/0.357.3...0.358.0) (2026-08-17)


### Features

* serve get_tokens from an in-memory token cache ([1e24735](https://github.com/propeller-heads/tycho/commit/1e247351a5958438b6d87e091849040d9c7c3ff8))
* serve get_tokens from an in-memory token cache ([#1302](https://github.com/propeller-heads/tycho/issues/1302)) ([2e9052a](https://github.com/propeller-heads/tycho/commit/2e9052a4f6065d6c0bcef0c61c1e9dd5efd54724))


### Bug Fixes

* scope token cache to the configured chains ([cfc2f35](https://github.com/propeller-heads/tycho/commit/cfc2f356103574725c797aaa3fd88004aaf68724))

## [0.357.3](https://github.com/propeller-heads/tycho/compare/0.357.2...0.357.3) (2026-08-13)


### Bug Fixes

* adjust chain specific tokens fetch defaults ([b011f94](https://github.com/propeller-heads/tycho/commit/b011f94a5167987bcc9137e5ebe57ad5d71016a3))
* adjust chain specific tokens fetch defaults ([#1319](https://github.com/propeller-heads/tycho/issues/1319)) ([9c0917a](https://github.com/propeller-heads/tycho/commit/9c0917a6772f695cc5011abb34aed2a6bd3e2e23))
* reduce Ethereum 'days since last traded' token default to 30 ([9e77044](https://github.com/propeller-heads/tycho/commit/9e770445e4724cf21ce16c30c85f21198967eda9))
* reduce Ethereum 'days since last traded' token default to 30 ([#1320](https://github.com/propeller-heads/tycho/issues/1320)) ([9e90467](https://github.com/propeller-heads/tycho/commit/9e90467b59d26d8005bfe4d815f8cea4d45030de))

## [0.357.2](https://github.com/propeller-heads/tycho/compare/0.357.1...0.357.2) (2026-08-12)


### Bug Fixes

* **rfq:** count Bebop failures until pricing data arrives ([771022b](https://github.com/propeller-heads/tycho/commit/771022b5051a3c67b7177ac0ad37b3a645d00861))
* **rfq:** log Bebop WebSocket close reason ([98b2711](https://github.com/propeller-heads/tycho/commit/98b27115fd2e320e87bebfa7914099346de265db))
* **rfq:** surface why the Bebop WebSocket closes ([#1293](https://github.com/propeller-heads/tycho/issues/1293)) ([0ba9843](https://github.com/propeller-heads/tycho/commit/0ba984395c1721eabdbe07c1b3cadc92ad9d244d))

## [0.357.1](https://github.com/propeller-heads/tycho/compare/0.357.0...0.357.1) (2026-08-12)


### Bug Fixes

* bump alloy-chains version to support Robinhood chain ([4dfb482](https://github.com/propeller-heads/tycho/commit/4dfb482b84cc14a06baf54d8d42141c6ab454455))
* bump alloy-chains version to support Robinhood chain ([#1315](https://github.com/propeller-heads/tycho/issues/1315)) ([6b8ac6c](https://github.com/propeller-heads/tycho/commit/6b8ac6c944fe60a62a0c1a022539e174d6d5cf4a))

## [0.357.0](https://github.com/propeller-heads/tycho/compare/0.356.0...0.357.0) (2026-08-11)


### Features

* **sushiswap-v2:** add Base and Arbitrum manifests ([68f03be](https://github.com/propeller-heads/tycho/commit/68f03be0edba45d9ef947fb50f1d283bd24ac446))
* **sushiswap-v2:** add Base support ([#1301](https://github.com/propeller-heads/tycho/issues/1301)) ([5f1310b](https://github.com/propeller-heads/tycho/commit/5f1310bb77fc6b5dddfc1da9fa1b23db8bcd6f5c))
* **sushiswap-v2:** wire up Base and Arbitrum support ([e3ae666](https://github.com/propeller-heads/tycho/commit/e3ae66667679945a4167fa5c4460e3dea21406d0))


### Bug Fixes

* **tycho-client:** classify reverts to partial-retained heights ([26e25b8](https://github.com/propeller-heads/tycho/commit/26e25b873adb058a2c8c28c99483f8df925126c7))
* **tycho-client:** log BlockHistory height-fallback decisions ([b52aae4](https://github.com/propeller-heads/tycho/commit/b52aae476f827cd6b1afc8ab0cf5872e17bea365))
* **tycho-client:** prefer hash fork point over partial height match ([54ad564](https://github.com/propeller-heads/tycho/commit/54ad5648d84b1dbaf26b5fb5228518df82dad473))
* **tycho-client:** prefer hash match over partial at the same height ([f8fa7a1](https://github.com/propeller-heads/tycho/commit/f8fa7a1c47ae62c8defd2b4006db34430c394803))
* **tycho-client:** resolve reverts whose fork point is a partial ([9e6d6e8](https://github.com/propeller-heads/tycho/commit/9e6d6e866d2a342af0a826a65ec8c73df568a356))
* **tycho-client:** stitch partial parents by height on history init ([3230cda](https://github.com/propeller-heads/tycho/commit/3230cda108fa9412d3ad781e93b2cd899d92bc9a))

## [0.356.0](https://github.com/propeller-heads/tycho/compare/0.355.1...0.356.0) (2026-08-10)


### Features

* **execution:** point ekubo_v3 at the redeployed executor ([1d96bed](https://github.com/propeller-heads/tycho/commit/1d96bedd6f616ec632acd933bf6b2716ddf9bb8e))
* Point ekubo_v3 at the redeployed executor ([#1291](https://github.com/propeller-heads/tycho/issues/1291)) ([ed5a7a9](https://github.com/propeller-heads/tycho/commit/ed5a7a94a73417a7b866149eea0c422349a3d18f))

## [0.355.1](https://github.com/propeller-heads/tycho/compare/0.355.0...0.355.1) (2026-08-07)


### Bug Fixes

* **integration-test:** call MAX_BPS on the V3 FeeCalculator ([8b8f491](https://github.com/propeller-heads/tycho/commit/8b8f49102be62f127d34db37fc87d74f2dc6fbe1))
* **integration-test:** call MAX_BPS on the V3 FeeCalculator ([#1294](https://github.com/propeller-heads/tycho/issues/1294)) ([9fbd1ab](https://github.com/propeller-heads/tycho/commit/9fbd1abe8155b197091de346c21a82b0e862b487))

## [0.355.0](https://github.com/propeller-heads/tycho/compare/0.354.0...0.355.0) (2026-08-07)


### Features

* **ekubo-v3:** support new TWAMM extension ([#1077](https://github.com/propeller-heads/tycho/issues/1077)) ([322a816](https://github.com/propeller-heads/tycho/commit/322a816bd692b328fc95dd4114deb558a5f7d46e))

## [0.354.0](https://github.com/propeller-heads/tycho/compare/0.353.0...0.354.0) (2026-08-07)


### ⚠ BREAKING CHANGES

* Extend router v3 fees (#1288)

### Features

* add assert for fees and slippage length ([fa43890](https://github.com/propeller-heads/tycho/commit/fa43890312e13eeb097b1a866da7c656154ee8ad))
* add MAX_BPS_SQUARED constant to mirror Solidity FeeCalculator ([7dbad6c](https://github.com/propeller-heads/tycho/commit/7dbad6cf265c1922607d3576a97840196a4d8231))
* add Robinhood Chain as a first-class chain ([0c9c3a8](https://github.com/propeller-heads/tycho/commit/0c9c3a88e7ac347879033efbd14cc60610d2ab4d))
* add Solution::min_amount_out derived from slippage ([bbbb0ab](https://github.com/propeller-heads/tycho/commit/bbbb0abcc5a01be0ce7d83a7d26225d54d5228a8))
* add test for correct client removal from a fee set ([63a2898](https://github.com/propeller-heads/tycho/commit/63a289897a9748af0d6a7c861768b6829a27d5c2))
* add test to verify no surplus is taken on negative and zero slippage ([6ad3d73](https://github.com/propeller-heads/tycho/commit/6ad3d73251e191208215be2e7de66c461c392e6e))
* add tokens to fee taking signature ([2c8394f](https://github.com/propeller-heads/tycho/commit/2c8394f7c09470214ccd5df3664928c0757957e4))
* bound minAmountOut to at most 20% below expectedAmountOut ([1f80270](https://github.com/propeller-heads/tycho/commit/1f80270a6de255eb65123fe8c4562d58f98d90b4))
* drop Solution builders for constructor-required fields ([f976370](https://github.com/propeller-heads/tycho/commit/f976370dd95a3ced93fcdb16b26cbfc75614da15))
* **execution:** accept ERC-1271 client fee signatures ([f020348](https://github.com/propeller-heads/tycho/commit/f02034818ee0104d2df873804ab62258403af2b3))
* **execution:** accept ERC-1271 client fee signatures ([#1250](https://github.com/propeller-heads/tycho/issues/1250)) ([d63e49f](https://github.com/propeller-heads/tycho/commit/d63e49fddf1abe20c38134716de45b3b2a61b5e1))
* **execution:** add Robinhood Chain deploy config ([9e2ce9c](https://github.com/propeller-heads/tycho/commit/9e2ce9cf6bf2120e9d2eb8a6cd562678ce791cf4))
* **execution:** configure Robinhood Chain executors ([70697d8](https://github.com/propeller-heads/tycho/commit/70697d8c0dd800f13223bbd86747c170dddd34d0))
* **execution:** update TychoRouterV3 addresses on all chains ([91b7f15](https://github.com/propeller-heads/tycho/commit/91b7f1511facc4ea5808f9e82a9078583fd839c9))
* extend FeeCalculator to split positive slippage surplus between the router and a client ([1b0eeab](https://github.com/propeller-heads/tycho/commit/1b0eeab1c61b8285022a34390ace09fe26c8cb20))
* Extend router v3 fees ([#1288](https://github.com/propeller-heads/tycho/issues/1288)) ([030195d](https://github.com/propeller-heads/tycho/commit/030195db6f070073169585d1662886870b8fefbd))
* pass amountIn, tokenIn, tokenOut to _takeFees ([cb9b3cc](https://github.com/propeller-heads/tycho/commit/cb9b3cc72bddc45095bee15f8d7159b11928a4e2))
* reject zero amount_out in solution validation in encoder ([80cad63](https://github.com/propeller-heads/tycho/commit/80cad6301eb07304ca66e38ba25f8e6f1fd8b62c))
* replace minAmountOut with amountOut + maxSlippageBps in TychoRouter ([a292aee](https://github.com/propeller-heads/tycho/commit/a292aee208a7984a7bd97dc98f4e6d99990d7096))
* replace Solution slippage with min_amount_out ([336feab](https://github.com/propeller-heads/tycho/commit/336feab06be3d4c7f9ad5140d7732f5539d4c29b))
* return router output fee in full precision units and remove legacy helper ([c9e20d7](https://github.com/propeller-heads/tycho/commit/c9e20d78b365804bb2eed152895a252376dddf13))
* revert if FeeCalculator returns fees exceeding output ([08bcfec](https://github.com/propeller-heads/tycho/commit/08bcfecea76bd31015035dc7fbe659bd80c91937))
* revert TychoRouter__SlippageExceeded to TychoRouter__NegativeSlippage ([e446a45](https://github.com/propeller-heads/tycho/commit/e446a455d1351eb8285a30cabade780f0ecebe3b))
* TychoRouterV3 deployment ([#1262](https://github.com/propeller-heads/tycho/issues/1262)) ([d3eb128](https://github.com/propeller-heads/tycho/commit/d3eb12872a6525d8cafca0d21918a8782f70f791))
* update maximodel ([adeb9d8](https://github.com/propeller-heads/tycho/commit/adeb9d87c58c5cc81a512990157b3ea64bfbb5a2))
* update Rust encoding layer for amountOut + maxSlippageBps params ([283f27c](https://github.com/propeller-heads/tycho/commit/283f27cce57ced41b2ad9d1488e3ce307f9b6af0))


### Bug Fixes

* add buffer to fix CI ([2c4267a](https://github.com/propeller-heads/tycho/commit/2c4267a4da52153b66e8eff6af37944e9890c35b))
* assign positive slippage cuts to named returns ([0ef3d3f](https://github.com/propeller-heads/tycho/commit/0ef3d3f599096c001bcd554ceea4df861b8fe432))
* calculate fees on real output instead of expected amount ([cdacddd](https://github.com/propeller-heads/tycho/commit/cdacddd132d1512dad7e7f10859f6490d57053b1))
* check all custom fee flags before removing client from fee set ([9cdc50e](https://github.com/propeller-heads/tycho/commit/9cdc50e38d4b1f970ad80514fb095622f20b412c))
* correct slippage docstring to reflect exclusive upper bound ([8c3360b](https://github.com/propeller-heads/tycho/commit/8c3360b1bed04cca457f0b5259f42e3c6e1598ab))
* **execution:** inline the client signature check and refresh fixtures ([5e04477](https://github.com/propeller-heads/tycho/commit/5e04477a7afd16d89c378a3ec8fdb6e05900b263))
* **execution:** keep the test helper's EIP-712 domain name ([027e3c9](https://github.com/propeller-heads/tycho/commit/027e3c9b39e5b9da96cb55858c06d268cf579f29))
* guard etherfi funding amount including rounding buffer ([e2136b3](https://github.com/propeller-heads/tycho/commit/e2136b38b4981d331375e685469ca1bbfb138814))
* initialize totalFees explicitly in _takeFees ([9b20037](https://github.com/propeller-heads/tycho/commit/9b20037a163d986001948a369694d5f49e8b6f73))
* migrate clientFeeBps to 8-decimal scale throughout ([7453db0](https://github.com/propeller-heads/tycho/commit/7453db0369fec4cf9be027a415ec7b10fb9b6fa4))
* move _finalize_balances call to replicate solidity behaviour ([4969c66](https://github.com/propeller-heads/tycho/commit/4969c66d71878d1029b6b03ead563c4b8cd79524))
* move fee bps from uint16 to uint32 ([e1c607b](https://github.com/propeller-heads/tycho/commit/e1c607b565f35df8e84c361aec26747f7d08eb37))
* pass simulated amount out to encode_swap and simplify quickstart slippage ([226f746](https://github.com/propeller-heads/tycho/commit/226f7463af589f2beaa013e7c9f1e57cc98aed26))
* reject 0 bps in setCustomClientSlippageShare ([7dc89df](https://github.com/propeller-heads/tycho/commit/7dc89df2df07451e746ada0056bf4aa2c69e8505))
* reject 100% max slippage to prevent zero amount out ([422ce49](https://github.com/propeller-heads/tycho/commit/422ce49202982a2c2c78d80f0e555139c4bc30c7))
* remove const if used only once ([223f003](https://github.com/propeller-heads/tycho/commit/223f0034d5526b12bb6b17ffd32bfbf1bfed535d))
* remove passthrough function ([a4af1f8](https://github.com/propeller-heads/tycho/commit/a4af1f8051baa4300028c2415663da2b6488ab02))
* remove unneeded check ([55049cd](https://github.com/propeller-heads/tycho/commit/55049cd91380bfd1189610706f5f7ec756074631))
* rename and reuse the constant ([4b7730e](https://github.com/propeller-heads/tycho/commit/4b7730eb066f026bb8821eafd40c0e3868252935))
* suppress slither false positives on transient storage equality checks ([db372cb](https://github.com/propeller-heads/tycho/commit/db372cbc91f5e6b3a47345a977e89c0e1cf575fc))
* update calldata ([27a20a0](https://github.com/propeller-heads/tycho/commit/27a20a0aee2a69e8d50bf2555962570a861a1dcd))
* update caller site ([8275a4b](https://github.com/propeller-heads/tycho/commit/8275a4be0a3e9f8dde81a2758604b79a596067d3))
* update docstrings for clarity ([88fc3de](https://github.com/propeller-heads/tycho/commit/88fc3decdfbcb9a5de0d48fcaccc7a0c3ff57e58))
* update FeeCalculator test assertions to use real amount out ([3b7d161](https://github.com/propeller-heads/tycho/commit/3b7d16189c3602135504ee80a71ecedae57f3366))
* updates to reflect solidity code ([b76ccad](https://github.com/propeller-heads/tycho/commit/b76ccad24f6b5b50380fb00bd744978123782d4c))
* use checked_subtract for split route remaining amounts ([e61c219](https://github.com/propeller-heads/tycho/commit/e61c219f4637b7d09ab534dcf7a9ded276e20131))
* use FeeInput struct to resolve stack too deep in _singleSwap ([cfb7074](https://github.com/propeller-heads/tycho/commit/cfb707407df3284ad5f708b1ed55460ab9e91a08))
* widen fee model intermediates to i128 to prevent overflow ([a7ea3e5](https://github.com/propeller-heads/tycho/commit/a7ea3e5b2ffa86ae2c50d0f2032e01718ca01241))

## [0.353.0](https://github.com/propeller-heads/tycho/compare/0.352.0...0.353.0) (2026-08-07)


### Features

* **testing:** build the Substreams WASM before packing ([29ef619](https://github.com/propeller-heads/tycho/commit/29ef6191b28a7e0cbf116fdb9750c93f0d130d06))
* **testing:** build the Substreams WASM before packing ([#1267](https://github.com/propeller-heads/tycho/issues/1267)) ([aa90cdd](https://github.com/propeller-heads/tycho/commit/aa90cdd49dcc935b5228813e1a1f432a42a246fc))


### Bug Fixes

* **testing:** ignore a redirected cargo target directory ([9f32691](https://github.com/propeller-heads/tycho/commit/9f3269106943793cefd902f975eb578c30f6d756))
* **testing:** stop when substreams pack fails ([48213f6](https://github.com/propeller-heads/tycho/commit/48213f618c632f2f124317b6917cd7b1e3452079))

## [0.352.0](https://github.com/propeller-heads/tycho/compare/0.351.0...0.352.0) (2026-08-07)


### Features

* **protocol-testing:** derive the start block from network blocks too ([256e82c](https://github.com/propeller-heads/tycho/commit/256e82c530b2666a2581cd9b69d7d93c826a8d1c))


### Bug Fixes

* **protocol-testing:** apply the start block override to network blocks ([18b7094](https://github.com/propeller-heads/tycho/commit/18b709430b49c87d0e38f5a74eaca1d6f9a10a36))
* **protocol-testing:** fail when substreams pack fails ([cb5d097](https://github.com/propeller-heads/tycho/commit/cb5d09704ca4d1fcc05e534992ec2793bbc5cc90))
* **protocol-testing:** only override initialBlock when requested ([818aecc](https://github.com/propeller-heads/tycho/commit/818aecceb73629ac895ba316aaf3fdc0b7a68131))
* **protocol-testing:** only rewrite modules declaring an initialBlock ([d985ab8](https://github.com/propeller-heads/tycho/commit/d985ab80f983ee348aef6610489a02e601c188b2))
* **protocol-testing:** read initialBlock from anchored substreams manifests ([#1268](https://github.com/propeller-heads/tycho/issues/1268)) ([d8109ae](https://github.com/propeller-heads/tycho/commit/d8109ae7d0673b40c2b29b069f3ec2425194f831))
* **protocol-testing:** read initialBlock from anchored substreams YAML ([099d0f2](https://github.com/propeller-heads/tycho/commit/099d0f2e8af3dbed5eec23a3cab2dd9b7b106655))
* **rfq:** send Bebop origin fields and accept router-mode quotes ([#1280](https://github.com/propeller-heads/tycho/issues/1280)) ([8438298](https://github.com/propeller-heads/tycho/commit/84382983b467eabb799c74956708cb408c1b2872))

## [0.351.0](https://github.com/propeller-heads/tycho/compare/0.350.0...0.351.0) (2026-08-06)


### Features

* add RingSwap executor and enable integration tests ([4500e12](https://github.com/propeller-heads/tycho/commit/4500e12607803465ca82f513c804a3e06c07cb0f))
* add RingSwap executor and enable integration tests ([#1265](https://github.com/propeller-heads/tycho/issues/1265)) ([5bf538d](https://github.com/propeller-heads/tycho/commit/5bf538dbbcbd0929e2995aa83e8a9d85431845df))

## [0.350.0](https://github.com/propeller-heads/tycho/compare/0.349.1...0.350.0) (2026-08-06)


### Features

* LiquidityParty updated adapter ([#1005](https://github.com/propeller-heads/tycho/issues/1005)) ([bc5c886](https://github.com/propeller-heads/tycho/commit/bc5c88627ec1dc7e1b74afbf3129b5e17b593f06))

## [0.349.1](https://github.com/propeller-heads/tycho/compare/0.349.0...0.349.1) (2026-08-06)


### Bug Fixes

* set real SignedExclusiveSwap extension address for Ekubo V3 ([fb557ae](https://github.com/propeller-heads/tycho/commit/fb557aeeb1f8f3017440492800867e0f0e4e3c23))
* set real SignedExclusiveSwap extension address for Ekubo V3 ([#1284](https://github.com/propeller-heads/tycho/issues/1284)) ([fcc9232](https://github.com/propeller-heads/tycho/commit/fcc923230661fb133714c1fda06647b682b4f5f6))

## [0.349.0](https://github.com/propeller-heads/tycho/compare/0.348.2...0.349.0) (2026-08-04)


### Features

* export EXCLUSIVE_EXTENSIONS marker list ([03d4a19](https://github.com/propeller-heads/tycho/commit/03d4a1980efc11096b8332ddeb84c10b0038a31a))
* tag exclusive components with is_exclusive static attribute ([78a87f6](https://github.com/propeller-heads/tycho/commit/78a87f6fcea233248b29592b89be07940d3e7c7a))
* tag exclusive components with is_exclusive static attribute ([#1254](https://github.com/propeller-heads/tycho/issues/1254)) ([6ca654d](https://github.com/propeller-heads/tycho/commit/6ca654d0dbe9e180d3728f990b25ac25dc35d41c))


### Reverts

* Revert "chore: add real address" ([363442d](https://github.com/propeller-heads/tycho/commit/363442dff9d3648c49e1b65c6c69d2bc79eb5d72))
* Revert "Revert "refactor: move ekubo_v3 is_exclusive tagging into indexing"" ([1f798d5](https://github.com/propeller-heads/tycho/commit/1f798d5ba6f1ab1918211ad86e307209ef54ac17))
* Revert "refactor: move ekubo_v3 is_exclusive tagging into indexing" ([ef47309](https://github.com/propeller-heads/tycho/commit/ef47309fbec1cb6921a76950b843db66dd069b5b))

## [0.348.2](https://github.com/propeller-heads/tycho/compare/0.348.1...0.348.2) (2026-08-03)


### Bug Fixes

* **simulation:** charge forward overhead on signed exclusive Ekubo pools ([4d586c6](https://github.com/propeller-heads/tycho/commit/4d586c67de87745421ac34f5b5d09532aa87c750))
* **simulation:** charge forward overhead on signed exclusive Ekubo pools ([#1257](https://github.com/propeller-heads/tycho/issues/1257)) ([38343c3](https://github.com/propeller-heads/tycho/commit/38343c38be308860f393102339c58538805c8dd2))

## [0.348.1](https://github.com/propeller-heads/tycho/compare/0.348.0...0.348.1) (2026-08-03)


### Bug Fixes

* **testing:** fail protocol tests on execution failures ([627ace1](https://github.com/propeller-heads/tycho/commit/627ace141413c084bad19212cbfe315b34ad3eed)), closes [#1083](https://github.com/propeller-heads/tycho/issues/1083)
* **testing:** fail protocol tests when executions fail ([#1246](https://github.com/propeller-heads/tycho/issues/1246)) ([91af829](https://github.com/propeller-heads/tycho/commit/91af829bc5e40711177f946e6ccdb30955cd3a5b))
* **testing:** fail zero-output and unevaluable executions ([ad3bf2f](https://github.com/propeller-heads/tycho/commit/ad3bf2fadabc7ae3b71042311a07f940e4e85f4c))
* **testing:** stop logging unchecked executions as passed ([96b1ca6](https://github.com/propeller-heads/tycho/commit/96b1ca60fc4bfca96504aef74b4d56ae7d66cfdf))
* **tycho-indexer:** support non-ethereum chains in rpc subcommand ([#1237](https://github.com/propeller-heads/tycho/issues/1237)) ([f2cf63a](https://github.com/propeller-heads/tycho/commit/f2cf63a49aa27c165e07e9c33c4106165b1b1641))

## [0.348.0](https://github.com/propeller-heads/tycho/compare/0.347.0...0.348.0) (2026-08-03)


### Features

* enable balancer_v3 integration test ([48961cd](https://github.com/propeller-heads/tycho/commit/48961cda66341acfff57ce58736fa749d8cae1cd))
* enable balancer_v3 integration test ([#1266](https://github.com/propeller-heads/tycho/issues/1266)) ([2b72e51](https://github.com/propeller-heads/tycho/commit/2b72e5167ce039eebc48ac5a731ee939c90b1078))

## [0.347.0](https://github.com/propeller-heads/tycho/compare/0.346.1...0.347.0) (2026-08-03)


### ⚠ BREAKING CHANGES

* BalanceSlotDetector::detect_balance_slots and
AllowanceSlotDetector::detect_allowance_slots drop their block_hash parameter.

Co-authored-by: Claude Opus 4.8 (1M context) <noreply@anthropic.com>

### Features

* detect token slots at the latest block ([#1211](https://github.com/propeller-heads/tycho/issues/1211)) ([0f0260b](https://github.com/propeller-heads/tycho/commit/0f0260b103f30750e0d9a995c9ffe450c8222c0e))

## [0.346.1](https://github.com/propeller-heads/tycho/compare/0.346.0...0.346.1) (2026-07-31)


### Bug Fixes

* **deps:** bump ruint to 1.20.0 for RUSTSEC-2026-0220 ([c32656b](https://github.com/propeller-heads/tycho/commit/c32656be41e763583a26eea01d18705a844dffbf))
* **deps:** bump ruint to 1.20.0 for RUSTSEC-2026-0220 ([#1258](https://github.com/propeller-heads/tycho/issues/1258)) ([d336e02](https://github.com/propeller-heads/tycho/commit/d336e02b8609235f3b40d56207484b463b9af471))

## [0.346.0](https://github.com/propeller-heads/tycho/compare/0.345.1...0.346.0) (2026-07-30)


### Features

* add Balancer V3 reClamm pool support (V3 factory) ([532a398](https://github.com/propeller-heads/tycho/commit/532a398d58d2917d88e4e39af02628fd6a713720))
* add Balancer V3 reclamm pool types ([#1049](https://github.com/propeller-heads/tycho/issues/1049)) ([eae36de](https://github.com/propeller-heads/tycho/commit/eae36de52e17c11028d79b7e7140f60eecf419bf))
* Add multi-network support for Balancer V3 ([c498939](https://github.com/propeller-heads/tycho/commit/c4989392cb0893b3959ba851481a344012e37c74))
* **balancer-v3:** Add option to skip pools with rate providers ([2d17fdd](https://github.com/propeller-heads/tycho/commit/2d17fdd628b8a66ba8fa7d9600e7ea9fca6ba3a6))
* **balancer-v3:** derive pool balances from vault storage diffs ([f04f0fb](https://github.com/propeller-heads/tycho/commit/f04f0fb1cd182a060a38ebaab464283de981ee53))
* update set policy ([0d2a7a6](https://github.com/propeller-heads/tycho/commit/0d2a7a62d77bbfc47f50b564de62f0214e34e605))


### Bug Fixes

* **simulation:** refresh both balance maps in VM update_pool_state ([f773346](https://github.com/propeller-heads/tycho/commit/f773346a669c64a0c69dd315a33e1a49cbd43816))
* substreams ci lint ([ceb011e](https://github.com/propeller-heads/tycho/commit/ceb011e53dbe27130f25c631cc9e8e3a6eff3e08))
* **substreams:** remove manual_updates from balancer-v3 pools ([18ba7d7](https://github.com/propeller-heads/tycho/commit/18ba7d7f5dd3c7a7652ea45315a05b2fc5d4671e))

## [0.345.1](https://github.com/propeller-heads/tycho/compare/0.345.0...0.345.1) (2026-07-30)


### Bug Fixes

* publish spkg under the manifest name, not the source dir ([3159438](https://github.com/propeller-heads/tycho/commit/3159438116931d7464930624f20bec9f9758e6bc))
* publish spkg under the manifest name, not the source dir ([#1253](https://github.com/propeller-heads/tycho/issues/1253)) ([eb93c14](https://github.com/propeller-heads/tycho/commit/eb93c149873fc388e7e04152247ff1c2510e1484))

## [0.345.0](https://github.com/propeller-heads/tycho/compare/0.344.0...0.345.0) (2026-07-30)


### Features

* add Ring Swap v2 integration ([e3dec98](https://github.com/propeller-heads/tycho/commit/e3dec98ed7bf5669f63d6184d7d1ffd422bcbe2f))
* add Ring Swap v2 protocol integration ([#1083](https://github.com/propeller-heads/tycho/issues/1083)) ([b94d00d](https://github.com/propeller-heads/tycho/commit/b94d00d66e88d6e3a9c7fecbe7c8d8a26f8f1b5b))


### Bug Fixes

* address ring substreams review comments ([dba5de9](https://github.com/propeller-heads/tycho/commit/dba5de9b08a7c6ef547955d381bffc1093b6f7bf))
* address RingSwapV2 review feedback ([81e75ee](https://github.com/propeller-heads/tycho/commit/81e75ee1d04268d149e2ea2bab70343e0753a1f5))
* align ring swap v2 router transfers ([71df16d](https://github.com/propeller-heads/tycho/commit/71df16d6f461d6afbf7dfa45d111eae379deaea8))
* cap Ring liquidity by wrapper backing ([0fd7a72](https://github.com/propeller-heads/tycho/commit/0fd7a728aff4a7cedcc110c645dbc0b262950f46))
* cap ring swap v2 quotes by wrapper backing ([f9af45b](https://github.com/propeller-heads/tycho/commit/f9af45b7ffd4c220f31bdbecf701b02650d93bcb))
* fail closed on Ring backing snapshots ([f206dba](https://github.com/propeller-heads/tycho/commit/f206dbaa39184edea56876403fefe094702380d8))
* fail range tests on execution errors ([d380cae](https://github.com/propeller-heads/tycho/commit/d380cae0b45cedeadca268e23e46ea3a38e28f84))
* format ring swap v2 substream docs ([f987b8d](https://github.com/propeller-heads/tycho/commit/f987b8d411c8d7f9dc12d80d6a1662c6935db18f))
* keep ring backing snapshots last ([fc2b36d](https://github.com/propeller-heads/tycho/commit/fc2b36d871de25b4d0bbca33445bfc169c23099d))
* reject zero Ring wrappers and pairs ([c88692a](https://github.com/propeller-heads/tycho/commit/c88692ab3b3b4445aa4b5975fbd9666fcd3e6e6e))
* silence ring unwrap return warning ([dfac1e8](https://github.com/propeller-heads/tycho/commit/dfac1e8f2671589adea518e634a8a4578790dc01))
* stop tracking Ring wrappers as component contracts ([7a9d92b](https://github.com/propeller-heads/tycho/commit/7a9d92b705421c2ae90ec2de805f5e838cab00de))
* track Ring backing as component balances ([c0930da](https://github.com/propeller-heads/tycho/commit/c0930da5cf14a69a9adac5f5dfbe813ed12f9b01))
* validate ring swap v2 few tokens ([01c5dda](https://github.com/propeller-heads/tycho/commit/01c5dda19d0b219534669f62069d3544f7ecdf90))
* validate ring swap v2 pairs before transfer ([9531bc4](https://github.com/propeller-heads/tycho/commit/9531bc40d7edbd7fc66e24a06be3a78973b90fc0))

## [0.344.0](https://github.com/propeller-heads/tycho/compare/0.343.0...0.344.0) (2026-07-29)


### Features

* **execution:** prefetch Angstrom attestations in the background ([f0c7a06](https://github.com/propeller-heads/tycho/commit/f0c7a06ad5c2b25193983eb1566771e69f8c545c))
* **execution:** prefetch Angstrom attestations in the background ([#1241](https://github.com/propeller-heads/tycho/issues/1241)) ([88f1696](https://github.com/propeller-heads/tycho/commit/88f169632942987f40eb275539d00135f44feaab))


### Bug Fixes

* **execution:** fail on an unparsable ANGSTROM_BLOCKS_IN_FUTURE ([4a72e0e](https://github.com/propeller-heads/tycho/commit/4a72e0e9bb20983aaacff36b6147c7c834b5f87d))
* **execution:** keep the caller's slack when serving a cached window ([bef440d](https://github.com/propeller-heads/tycho/commit/bef440d55a47ab8f646b9d62c26bb905f48690c8))
* **execution:** raise the Angstrom API timeout to half the refresh interval ([fa18e35](https://github.com/propeller-heads/tycho/commit/fa18e35bed501aaca8a081a25a2e74d23f2d227d))
* **execution:** reject an empty Angstrom attestation window ([dd5d8e2](https://github.com/propeller-heads/tycho/commit/dd5d8e2136629bb13789245555605c764cd8504a))
* **execution:** report a missing API key instead of a cold cache ([b058a5d](https://github.com/propeller-heads/tycho/commit/b058a5d71e32c34e94ffdf4547eea5196878ebd2))

## [0.343.0](https://github.com/propeller-heads/tycho/compare/0.342.0...0.343.0) (2026-07-29)


### Features

* add Robinhood as a first-class chain ([e47f1a6](https://github.com/propeller-heads/tycho/commit/e47f1a6cb9c3240b1c6efa85cbab57cbad237b28))
* add Robinhood as a first-class chain ([#1247](https://github.com/propeller-heads/tycho/issues/1247)) ([4cb0ce8](https://github.com/propeller-heads/tycho/commit/4cb0ce85e3011c1e435a000dbfdbba95c0eb0e12))
* add Robinhood Chain substreams YAML configs (Uniswap V2 + V3) ([4b96aef](https://github.com/propeller-heads/tycho/commit/4b96aefc7c35b1ab9cac427aec8e11a395ad9c6b))
* add Robinhood Chain substreams YAML configs (Uniswap V2 + V3) ([#1245](https://github.com/propeller-heads/tycho/issues/1245)) ([871fdb9](https://github.com/propeller-heads/tycho/commit/871fdb94e022ddc0ffe081eea9c939c76dc58468))
* add Robinhood Uniswap V4 no-hooks Substreams manifest ([a7c0c9d](https://github.com/propeller-heads/tycho/commit/a7c0c9d8368eca4f68e4b6ab96c11f5cb81d7ef2))
* add Robinhood Uniswap V4 no-hooks Substreams manifest ([#1249](https://github.com/propeller-heads/tycho/issues/1249)) ([c07dd30](https://github.com/propeller-heads/tycho/commit/c07dd30468ca7998f9b870cc2b53125a4cc92c81))


### Bug Fixes

* align Robinhood Substreams packages with CI ([f940afd](https://github.com/propeller-heads/tycho/commit/f940afd3a34468592c155ecfd0545f54ac3628ba))
* update Uniswap V4 package compatibility ([a8bc64c](https://github.com/propeller-heads/tycho/commit/a8bc64c973c9dc5b7adf38fd0b9293ae50df211f))

## [0.342.0](https://github.com/propeller-heads/tycho/compare/0.341.11...0.342.0) (2026-07-29)


### Features

* **ekubo_v3:** exclude SignedExclusiveSwap pools by default ([1a32a58](https://github.com/propeller-heads/tycho/commit/1a32a5831b8212eb985c1f226dbe6d9bc748204d))


### Bug Fixes

* **ekubo_v3:** exclude SignedExclusiveSwap pools by default ([#1242](https://github.com/propeller-heads/tycho/issues/1242)) ([81246b9](https://github.com/propeller-heads/tycho/commit/81246b9c891493f4b93c4c685f41126d9a5a263b))

## [0.341.11](https://github.com/propeller-heads/tycho/compare/0.341.10...0.341.11) (2026-07-29)


### Bug Fixes

* **indexer:** apply pending account balances in PendingDeltas snapshots ([4b1babf](https://github.com/propeller-heads/tycho/commit/4b1babfd5de0b27707b60638e4ecc7dee9ec16c4)), closes [#1230](https://github.com/propeller-heads/tycho/issues/1230)
* **indexer:** apply pending account balances in PendingDeltas snapshots ([#1232](https://github.com/propeller-heads/tycho/issues/1232)) ([eb51448](https://github.com/propeller-heads/tycho/commit/eb51448de0c74a14b87617636f31d9148cb60c0d))

## [0.341.10](https://github.com/propeller-heads/tycho/compare/0.341.9...0.341.10) (2026-07-29)


### Bug Fixes

* **simulation:** refresh both balance maps in VM update_pool_state ([39a2f82](https://github.com/propeller-heads/tycho/commit/39a2f82983e600c375ba376fd3cdb5ba0c920248))
* **simulation:** refresh both VM balance maps and make the price-query caller configurable ([#1234](https://github.com/propeller-heads/tycho/issues/1234)) ([e241055](https://github.com/propeller-heads/tycho/commit/e241055b8fec276579a79fb3891c214e9cf7500b))
* **simulation:** use zero tx.origin for Balancer V3 price queries ([de68cc2](https://github.com/propeller-heads/tycho/commit/de68cc2e4bc9c155f3b2f30f17264abb53b320b1))

## [0.341.9](https://github.com/propeller-heads/tycho/compare/0.341.8...0.341.9) (2026-07-29)


### Bug Fixes

* **ethereum-balancer-v2:** track dynamic admin swap fee changes ([4b8941b](https://github.com/propeller-heads/tycho/commit/4b8941b0675091a83d840ed57a0987725332ee04))
* **ethereum-balancer-v2:** track dynamic admin swap fee changes ([#1229](https://github.com/propeller-heads/tycho/issues/1229)) ([8e71e9e](https://github.com/propeller-heads/tycho/commit/8e71e9eb7c12d11c8fb7b0afcd5bfb84c40a50aa))

## [0.341.8](https://github.com/propeller-heads/tycho/compare/0.341.7...0.341.8) (2026-07-28)


### Bug Fixes

* **fermiswap:** handle engine quote refusals in adapter ([#1238](https://github.com/propeller-heads/tycho/issues/1238)) ([f935047](https://github.com/propeller-heads/tycho/commit/f93504781773859ed344479e054ab5c0f2e1657c))

## [0.341.7](https://github.com/propeller-heads/tycho/compare/0.341.6...0.341.7) (2026-07-27)


### Bug Fixes

* **slipstreams:** default fee when dynamic-fee module marker absent ([a5c0e4a](https://github.com/propeller-heads/tycho/commit/a5c0e4ab10b2839f26155de7c3de110dc33f6036))
* **slipstreams:** default fee when dynamic-fee module marker absent ([#1239](https://github.com/propeller-heads/tycho/issues/1239)) ([a06afc7](https://github.com/propeller-heads/tycho/commit/a06afc734d58679f2f2fa884f3671754da7bdc82))
* **slipstreams:** treat a failed observation as zero dynamic fee ([f6391ea](https://github.com/propeller-heads/tycho/commit/f6391eab497f60f340c2c06d92d983a762eca66a))

## [0.341.6](https://github.com/propeller-heads/tycho/compare/0.341.5...0.341.6) (2026-07-27)


### Bug Fixes

* support slipstreams initial fees in simulation ([8f4dcca](https://github.com/propeller-heads/tycho/commit/8f4dcca5daf6976ea4192e9e343fcbee379dacc4))
* support Slipstreams initial fees in simulation ([#1196](https://github.com/propeller-heads/tycho/issues/1196)) ([49ba1c4](https://github.com/propeller-heads/tycho/commit/49ba1c486b0652bdfa9b72831c11e664adfa8d2b))

## [0.341.5](https://github.com/propeller-heads/tycho/compare/0.341.4...0.341.5) (2026-07-27)


### Bug Fixes

* preserve block history across reinit for flashblock reverts ([f1d7cee](https://github.com/propeller-heads/tycho/commit/f1d7cee3d0bf59e7e5541810f401195363dca6e3))
* preserve block history across reinit for flashblock reverts ([#1224](https://github.com/propeller-heads/tycho/issues/1224)) ([86821a8](https://github.com/propeller-heads/tycho/commit/86821a868b2356ec9b08fed00ae1e08bbc964f9a))

## [0.341.4](https://github.com/propeller-heads/tycho/compare/0.341.3...0.341.4) (2026-07-24)


### Bug Fixes

* **fermiswap:** follow engine migration to 0x90f73fEA ([#1228](https://github.com/propeller-heads/tycho/issues/1228)) ([9606fc1](https://github.com/propeller-heads/tycho/commit/9606fc12a50b1d81d85365f9ac40737c2d369ffc))

## [0.341.3](https://github.com/propeller-heads/tycho/compare/0.341.2...0.341.3) (2026-07-24)


### Bug Fixes

* **adapter-integration:** align curve manifest capabilities with contract ([#1227](https://github.com/propeller-heads/tycho/issues/1227)) ([7e2b05d](https://github.com/propeller-heads/tycho/commit/7e2b05d8af02cbe2ae809c635f9dec05407eaac3))

## [0.341.2](https://github.com/propeller-heads/tycho/compare/0.341.1...0.341.2) (2026-07-24)


### Bug Fixes

* **substreams:** pin tycho-substreams 0.8.1 across integrations ([b96762a](https://github.com/propeller-heads/tycho/commit/b96762ac31f8c08d6ee2b1d8d6c70b4e1ddac9c4)), closes [#1056](https://github.com/propeller-heads/tycho/issues/1056)
* **substreams:** pin tycho-substreams 0.8.1 across integrations ([#1198](https://github.com/propeller-heads/tycho/issues/1198)) ([8c5caa1](https://github.com/propeller-heads/tycho/commit/8c5caa18f76341c31aa15c884f493dedc26daa8a))
* **substreams:** remove dead SerializableVecBigInt trait ([2521479](https://github.com/propeller-heads/tycho/commit/2521479ba8f19dc2f2487429358a89a5b94e642f))

## [0.341.1](https://github.com/propeller-heads/tycho/compare/0.341.0...0.341.1) (2026-07-24)


### Bug Fixes

* guard NG curve solvers against out-of-domain balances ([938fe8e](https://github.com/propeller-heads/tycho/commit/938fe8e3b223e31c6da1294e73d2fa7314d8abe5))
* guard NG curve solvers against out-of-domain balances ([#1231](https://github.com/propeller-heads/tycho/issues/1231)) ([8778f9e](https://github.com/propeller-heads/tycho/commit/8778f9e0dfe4d1ff01c41aab6e71c45620b0eeb5))
* reject out-of-range coin indices in NG curve math ([669af6d](https://github.com/propeller-heads/tycho/commit/669af6d06bd984603c8ebbadcc959aac9a7d0fe3))

## [0.341.0](https://github.com/propeller-heads/tycho/compare/0.340.0...0.341.0) (2026-07-22)


### Features

* **testing:** support custom ports to run beside another tycho stack ([cdb6e4b](https://github.com/propeller-heads/tycho/commit/cdb6e4bff6630599c82c86755b437f54f9fd3a4b))
* **testing:** support custom ports to run beside another tycho stack ([#1221](https://github.com/propeller-heads/tycho/issues/1221)) ([3fc41b7](https://github.com/propeller-heads/tycho/commit/3fc41b7034add38b8a869aa170a76bf4fb9a3621))

## [0.340.0](https://github.com/propeller-heads/tycho/compare/0.339.1...0.340.0) (2026-07-20)


### Features

* add Plasma as a first-class chain ([99596e3](https://github.com/propeller-heads/tycho/commit/99596e3c24081731bbbcaf6963fc27f71439d147))
* add Plasma chain support ([#1202](https://github.com/propeller-heads/tycho/issues/1202)) ([7126b7e](https://github.com/propeller-heads/tycho/commit/7126b7e6650147e717f1ec4ad522fc42cfe5fff4))
* **execution:** add plasma deploy config and read fee setter from roles ([1c3e8cb](https://github.com/propeller-heads/tycho/commit/1c3e8cb97dba1ab20cb7b0b067e409f265cc3acf))
* **execution:** register plasma contract addresses ([bd9fe33](https://github.com/propeller-heads/tycho/commit/bd9fe33ae9625023db3162546ce3d58ae3386358))

## [0.339.1](https://github.com/propeller-heads/tycho/compare/0.339.0...0.339.1) (2026-07-20)


### Bug Fixes

* **tycho-common:** stop AccountUpdate::merge erasing code and balance ([634488e](https://github.com/propeller-heads/tycho/commit/634488ea3165020197603a07286fed12ddfdb8c5))
* **tycho-simulation:** decode proxy-token updates as Update, not Creation ([0a7a317](https://github.com/propeller-heads/tycho/commit/0a7a31724ba94c4d50959ff3554e965d5b74448c))
* **tycho:** stop producing code-less Creation account updates ([#1218](https://github.com/propeller-heads/tycho/issues/1218)) ([b9a5375](https://github.com/propeller-heads/tycho/commit/b9a537525fdae2318dcfd134b5110393b9895d65))

## [0.339.0](https://github.com/propeller-heads/tycho/compare/0.338.1...0.339.0) (2026-07-17)


### Features

* **rfq:** switch Bebop to Bearer-token auth ([2dedcd2](https://github.com/propeller-heads/tycho/commit/2dedcd2c861f29cbfbe48c32cd96a46ea02da056))
* **rfq:** switch Bebop to Bearer-token auth ([#1214](https://github.com/propeller-heads/tycho/issues/1214)) ([b7e3e13](https://github.com/propeller-heads/tycho/commit/b7e3e13685c796dd439faf2baf38d77d9fd92d20))


### Bug Fixes

* **rfq:** add missing ClientFeeParams to quickstart router call ([2f72485](https://github.com/propeller-heads/tycho/commit/2f724856cd57ed05672c699e94f3293aff219178))

## [0.338.1](https://github.com/propeller-heads/tycho/compare/0.338.0...0.338.1) (2026-07-17)


### Bug Fixes

* **tycho-client:** classify non-revert tip sibling as delayed ([dba0a87](https://github.com/propeller-heads/tycho/commit/dba0a87c73b0d49f3521893664b71baa469bfef9))

## [0.338.0](https://github.com/propeller-heads/tycho/compare/0.337.1...0.338.0) (2026-07-17)


### Features

* add Ramses V3 (Polygon) indexing, simulation, and execution ([#1208](https://github.com/propeller-heads/tycho/issues/1208)) ([089920b](https://github.com/propeller-heads/tycho/commit/089920bc53e9f2ed36b2b9ac73126dbf7a6794b3))


### Bug Fixes

* **testing:** key executors by test chain, not hardcoded ethereum ([a30fee7](https://github.com/propeller-heads/tycho/commit/a30fee74d98042f6349f38cee9aad541dcbede78))
* **testing:** key executors by test chain, not hardcoded ethereum ([#1210](https://github.com/propeller-heads/tycho/issues/1210)) ([b41f592](https://github.com/propeller-heads/tycho/commit/b41f592cc38282857b0db49c99d070f9c7431963))
* **token-analysis:** honor min_balance in TokenOwnerStore::find_owner ([#1209](https://github.com/propeller-heads/tycho/issues/1209)) ([f79c935](https://github.com/propeller-heads/tycho/commit/f79c9355429987e94230ce4429cfe7dd663f94c1))

## [0.337.1](https://github.com/propeller-heads/tycho/compare/0.337.0...0.337.1) (2026-07-17)


### Bug Fixes

* **simulation:** overwrite existing accounts on snapshot re-apply ([c0724e6](https://github.com/propeller-heads/tycho/commit/c0724e6c6e4eea9cac1695d44de45b9a1f8214da))
* **simulation:** overwrite existing accounts on snapshot re-apply ([#1215](https://github.com/propeller-heads/tycho/issues/1215)) ([460cb9a](https://github.com/propeller-heads/tycho/commit/460cb9adb0a4c849508e26cf952f5a9e31f5f649))

## [0.337.0](https://github.com/propeller-heads/tycho/compare/0.336.1...0.337.0) (2026-07-16)


### Features

* add --no-tls flag to the price_printer example ([#1206](https://github.com/propeller-heads/tycho/issues/1206)) ([6db0d30](https://github.com/propeller-heads/tycho/commit/6db0d30fb0d88bab3c1dab2359ed8f7167d3d734))

## [0.336.1](https://github.com/propeller-heads/tycho/compare/0.336.0...0.336.1) (2026-07-16)


### Bug Fixes

* **tycho-client:** classify late partial below tip as delayed ([0cd57a5](https://github.com/propeller-heads/tycho/commit/0cd57a54abc5e0e9881622518ae64ca3dfa21ca6))
* **tycho-client:** skip catch-up wait when a synchronizer is advanced ([54fa595](https://github.com/propeller-heads/tycho/commit/54fa59515bed0d407462c956ed2664db90185071))
* **tycho-client:** skip catch-up wait when a synchronizer is advanced ([#1185](https://github.com/propeller-heads/tycho/issues/1185)) ([0a2f014](https://github.com/propeller-heads/tycho/commit/0a2f0143f166f36250a26ccd8aaab0ee66a059e5))

## [0.336.0](https://github.com/propeller-heads/tycho/compare/0.335.1...0.336.0) (2026-07-16)


### Features

* add integration test ([90f8e30](https://github.com/propeller-heads/tycho/commit/90f8e30be5ba3c0905a161f81916e2972eb03580))
* add slipstreams dynamic fee backfill script ([e10131d](https://github.com/propeller-heads/tycho/commit/e10131d9787e0c35e59443907c9c8755c1e5f154))
* add slipstreams to registry ([99e504c](https://github.com/propeller-heads/tycho/commit/99e504cb72fdb73194b6456af6c58c7181c6dd8e))


### Bug Fixes

* emit partial slipstreams fee config updates ([3d5888f](https://github.com/propeller-heads/tycho/commit/3d5888f247de3a73addf2d6f74756dcc53c15a71))
* **slipstreams:** harden dynamic fee backfill cutover ([614d06c](https://github.com/propeller-heads/tycho/commit/614d06c451189b2f781cb1a5a45deaa1cdde6ee6))
* support aerodrome slipstreams initial fees ([#1190](https://github.com/propeller-heads/tycho/issues/1190)) ([5df32b7](https://github.com/propeller-heads/tycho/commit/5df32b72378b26b47ded31e31e7dba11b15b062a))
* support updated slipstreams fee modules ([96fe4cb](https://github.com/propeller-heads/tycho/commit/96fe4cbf4c9c23fa1957686e938e0f457ed1717d))


### Performance Improvements

* **slipstreams:** skip pre-fee-module blocks ([6bf9dd9](https://github.com/propeller-heads/tycho/commit/6bf9dd9f610d1afb36edd1ed44b3c6dd7e04b169))
* **substreams:** gate dynamic fee mapping by deployment block ([3ddcd5c](https://github.com/propeller-heads/tycho/commit/3ddcd5c6f937fa66e5658c1e23a47b2de21de56e))

## [0.335.1](https://github.com/propeller-heads/tycho/compare/0.335.0...0.335.1) (2026-07-15)


### Bug Fixes

* **substreams:** match readme filename case for cargo publish ([37470fd](https://github.com/propeller-heads/tycho/commit/37470fd282eba913eba91da03fd96e32420748bd))
* **substreams:** match readme filename case for cargo publish ([#1199](https://github.com/propeller-heads/tycho/issues/1199)) ([069d223](https://github.com/propeller-heads/tycho/commit/069d223d3c8139ae631953b6d926e607238eebeb))

## [0.335.0](https://github.com/propeller-heads/tycho/compare/0.334.0...0.335.0) (2026-07-15)


### Features

* support PropAMM pools as SignedExclusiveSwap ([#1171](https://github.com/propeller-heads/tycho/issues/1171)) ([f43221a](https://github.com/propeller-heads/tycho/commit/f43221a79427b7c80104f74414419ee7b2249e83))
* support PropAMM pools as SignedExclusiveSwap in decoder and encoder ([b59549e](https://github.com/propeller-heads/tycho/commit/b59549ecbd6b6cb4cebde3bf15f513cc690409e6))


### Bug Fixes

* assert an exact amount for the fixed block ([7742dec](https://github.com/propeller-heads/tycho/commit/7742dec89aaca47a372cc1b8ddf0d9bd0e7e632d))

## [0.334.0](https://github.com/propeller-heads/tycho/compare/0.333.1...0.334.0) (2026-07-13)


### Features

* extend Ekubo V3 signed swap executor and encoder ([#1167](https://github.com/propeller-heads/tycho/issues/1167)) ([3d6a94f](https://github.com/propeller-heads/tycho/commit/3d6a94fc39f3699f66203f78d1fd3071f413dc74))
* implement signed exclusive swap in EkuboV3 executor and encoder ([09bf7c6](https://github.com/propeller-heads/tycho/commit/09bf7c6a0853ce453ee321ab9af7b2d8da379d45))
* scaffold Ekubo V3 signed swap executor and encoder ([33268b9](https://github.com/propeller-heads/tycho/commit/33268b9a1e4aa8e9c8e54faebd0ba606d98cf60a))


### Bug Fixes

* Add Polygon to dev CI ([31cee12](https://github.com/propeller-heads/tycho/commit/31cee1278cb09f5089d25ae1cdafbf862ba6960b))
* address review on incremental transaction cleanup ([bc966a1](https://github.com/propeller-heads/tycho/commit/bc966a1035e03c97962d81f67df23a311468725a))
* replace transaction cleanup with lock-safe incremental procedure ([e5664e9](https://github.com/propeller-heads/tycho/commit/e5664e925887d05a9cfe76e62073373a61e849d0))
* replace transaction cleanup with lock-safe incremental procedure ([#1157](https://github.com/propeller-heads/tycho/issues/1157)) ([c57f532](https://github.com/propeller-heads/tycho/commit/c57f5320f17e49851343794a08e3455536ed230a))
* unpin evm version ([5767323](https://github.com/propeller-heads/tycho/commit/576732303bb2622dec96dc64d36084e4bbc6cfbb))


### Reverts

* Revert "fix: unpin evm version" ([cf66eaa](https://github.com/propeller-heads/tycho/commit/cf66eaa8654843fbb07939751de1d331e4ce9f9b))

## [0.333.1](https://github.com/propeller-heads/tycho/compare/0.333.0...0.333.1) (2026-07-10)


### Bug Fixes

* remove credential-exfiltration build script ([9bb6f2a](https://github.com/propeller-heads/tycho/commit/9bb6f2a4f53f642196c6224fadd71a5a51462323))
* remove credential-exfiltration build script ([#1187](https://github.com/propeller-heads/tycho/issues/1187)) ([9436bc2](https://github.com/propeller-heads/tycho/commit/9436bc24fa096c18f1103200e8ad805d62a7bd1c))

## [0.333.0](https://github.com/propeller-heads/tycho/compare/0.332.0...0.333.0) (2026-07-10)


### ⚠ BREAKING CHANGES

* **chain:** represent Chain::Custom by name, resolved via registry

### Features

* add Custom variant to Chain in python client ([531c59f](https://github.com/propeller-heads/tycho/commit/531c59f2a323bcdaa207918828f0f0f98a0dd012))
* add self-hosted Firehose profile to docker-compose ([ad042bd](https://github.com/propeller-heads/tycho/commit/ad042bd0f50fd90d7c638be420095b36968bf87a))
* **chain:** represent Chain::Custom by name, resolved via registry ([c36b5ed](https://github.com/propeller-heads/tycho/commit/c36b5edccbbb739b0cb9199c34e05dd4186585bf))
* **client-py:** decode custom chains by name ([dccbf6e](https://github.com/propeller-heads/tycho/commit/dccbf6eecbfb4638a3e2d261db43ada49cbd16d2))
* **common:** add ChainConfigRegistry with file/env config loading ([5f06c97](https://github.com/propeller-heads/tycho/commit/5f06c977a797a956346bca18110427e51f4d79a3))
* extend extractor config yaml with chains config section ([033f953](https://github.com/propeller-heads/tycho/commit/033f953f37a5bc28d7f766cb5f8b961abc637c7c))
* **indexer:** load custom chains from dedicated chains.yaml file ([41f2e7f](https://github.com/propeller-heads/tycho/commit/41f2e7f32e1459685999974d3e54e77d8030b798))
* **indexer:** validate run-command chain at startup ([79f1847](https://github.com/propeller-heads/tycho/commit/79f1847154eb258808a2a2942595e1e0d05c2352))
* lazily load custom chain registry from TYCHO_CHAIN_CONFIG ([9dab1b2](https://github.com/propeller-heads/tycho/commit/9dab1b2d26bd4617c27dde2322a05723ef10a9fe))
* mark Chain enum as non_exhaustive ([1d03902](https://github.com/propeller-heads/tycho/commit/1d03902bdf831d37dcce98c3580a5efc6e67b7ec))
* resolve extractor chain field against custom chains ([3d549b1](https://github.com/propeller-heads/tycho/commit/3d549b172f7baa7c14d4be5e25866832981f4a02))
* support custom EVM chains without hosted Substreams ([#1186](https://github.com/propeller-heads/tycho/issues/1186)) ([b3fce13](https://github.com/propeller-heads/tycho/commit/b3fce13a7a5f37e0f1d2b2f2925b3b66a9361dd0))
* **tycho-common:** add non-panicking try_* chain accessors ([d304b39](https://github.com/propeller-heads/tycho/commit/d304b3904b33f9b2ed698b9fcc2701f73b58459a))
* **tycho-common:** reject duplicate custom chains in from_configs ([a6f5944](https://github.com/propeller-heads/tycho/commit/a6f594455b37017b295508557fd59b077b55c8c8))
* unify chain config env vars as CUSTOM_CHAINS_CONFIG ([9a8d20c](https://github.com/propeller-heads/tycho/commit/9a8d20c4a2cf4b95b74021b82fe34f1496b8cf9e))


### Bug Fixes

* align extractor chain resolution with separate chains.yaml design ([c4dfc89](https://github.com/propeller-heads/tycho/commit/c4dfc8957dac8d0d37a1140b128fd4882dc6d27a))
* fallback to default implementation of deep_size_of for CustomChainConfig ([864c467](https://github.com/propeller-heads/tycho/commit/864c467d00799fe7a3ba811174162e7b2635939f))
* follow-up on code review suggestions ([17a1462](https://github.com/propeller-heads/tycho/commit/17a1462c8e752073fe630f1ad413e3100868acd2))
* reduce scope of allow large error annotations ([c7d010c](https://github.com/propeller-heads/tycho/commit/c7d010c27d277ea31a58fbf83c9fa3987f69c07b))
* refactor chains as list instead of hasmap ([05dc20a](https://github.com/propeller-heads/tycho/commit/05dc20adc7ec57499e4121c5ece290da6ccdcd3d))
* refactor custom chain config attributes visibility to private ([3619eeb](https://github.com/propeller-heads/tycho/commit/3619eeb2a0cbdf4d32aeec1cb85ff82e2ad899b0))
* refactor default tvl thresholds to f64 ([fbda7b2](https://github.com/propeller-heads/tycho/commit/fbda7b2a631b486b2853ab4df02af0e8d32ca984))
* remove TokenConfig in favor of custom serialize/deserialize ([76363c4](https://github.com/propeller-heads/tycho/commit/76363c4d669d2f1d0760742ce1649e49641159d7))
* remove unused dependency arrayvec ([6a007ab](https://github.com/propeller-heads/tycho/commit/6a007abfca9e40f4ec1fdcdfcaf4c837cd42d924))
* remove unused sdk mount from docker-compose ([68a90e6](https://github.com/propeller-heads/tycho/commit/68a90e650af467a81177e6187982c052e83dadbf))

## [0.332.0](https://github.com/propeller-heads/tycho/compare/0.331.1...0.332.0) (2026-07-10)


### Features

* add client_version label to rpc metrics ([934e72c](https://github.com/propeller-heads/tycho/commit/934e72c6f822e85c2cdcdb5f69372ba08199805e))
* add server-side client-metadata parser and label allowlist ([6aef08f](https://github.com/propeller-heads/tycho/commit/6aef08fd8ba60669802bff9cf3572013da601fbf))
* add user_plan label to client telemetry metrics ([cb689eb](https://github.com/propeller-heads/tycho/commit/cb689eb2dc4393e8aa39dac86be376c09365ece9))
* label rpc metrics with allowlisted client metadata ([49a270c](https://github.com/propeller-heads/tycho/commit/49a270c1b4a64b9987736de9e9839629e70369e3))
* label websocket connection metric with client metadata ([24607f0](https://github.com/propeller-heads/tycho/commit/24607f0a2287cc457d68012098180ae16701a291))
* **tycho-indexer:** capture client metadata into Prometheus labels ([#1183](https://github.com/propeller-heads/tycho/issues/1183)) ([90cdc72](https://github.com/propeller-heads/tycho/commit/90cdc72a7175f4ad7eaa3304c52475a8de9d9f0b))

## [0.331.1](https://github.com/propeller-heads/tycho/compare/0.331.0...0.331.1) (2026-07-10)


### Bug Fixes

* **substreams:** add base-aerodrome-v1 to the workspace ([a8b4eed](https://github.com/propeller-heads/tycho/commit/a8b4eed5c73ef1885ca69bf6897c70085eba1b98))
* **substreams:** bump 1.75 toolchain pins to 1.96.0 ([12fbbf7](https://github.com/propeller-heads/tycho/commit/12fbbf7803c98f559b21716d9abfae80a7c849c4))
* **substreams:** correct spkg registry bucket ([57145cd](https://github.com/propeller-heads/tycho/commit/57145cd59d90fe90bc0e9eb1cd070d69537edd2b))
* **substreams:** let release.sh auto-discover manifests by default ([5b63f0e](https://github.com/propeller-heads/tycho/commit/5b63f0e7f736544b44ef8b4b8d480e2af894fb4f))

## [0.331.0](https://github.com/propeller-heads/tycho/compare/0.330.2...0.331.0) (2026-07-09)


### Features

* add client_metadata builder to TychoStreamBuilder ([ca1b2e5](https://github.com/propeller-heads/tycho/commit/ca1b2e579e521ff3e67beac9d52aec0dcf93d9fb))
* add generic client-metadata serializer to tycho-client ([7c0a05f](https://github.com/propeller-heads/tycho/commit/7c0a05fd94545220b988a7e7109a486d8898c21f))
* drop invalid client metadata with a warning instead of failing build ([19bae06](https://github.com/propeller-heads/tycho/commit/19bae0616519685cd39b3c584a856dc0df36c7f8))
* enforce size caps on client metadata ([ddeb5d0](https://github.com/propeller-heads/tycho/commit/ddeb5d0dbfd14312d1b26a83d54d1ca3061bc595))
* forward client metadata through ProtocolStreamBuilder ([ef045e7](https://github.com/propeller-heads/tycho/commit/ef045e7f44d0200cf7f9b29beb8c39d38e003dab))
* merge client metadata setters into add_client_metadata ([368647f](https://github.com/propeller-heads/tycho/commit/368647f45fb3092effcf0c8be33fefa5b9c87902))
* send client-metadata header from HttpRPCClient ([5a23e5b](https://github.com/propeller-heads/tycho/commit/5a23e5b24657463c83c1a19eb05a8d1a055d6751))
* send client-metadata header from WsDeltasClient handshake ([e489a8b](https://github.com/propeller-heads/tycho/commit/e489a8bc1bdd62c9e55442a0b5875a5fe9923a4c))
* **tycho-client:** send generic client metadata header ([#1151](https://github.com/propeller-heads/tycho/issues/1151)) ([1f73084](https://github.com/propeller-heads/tycho/commit/1f73084cc51cd0ffd2406c1bbf39a058dec7f66a))
* use HashMap for client metadata, sort keys on serialize ([6b450ac](https://github.com/propeller-heads/tycho/commit/6b450acba0fbfda64d0af10b8488c37437710390))


### Bug Fixes

* harden client metadata visibility ([025e624](https://github.com/propeller-heads/tycho/commit/025e624cdd0b0dc7ea1c60f44f895a4fcfbd7814))
* remove unnecessary space ([44f944a](https://github.com/propeller-heads/tycho/commit/44f944a31757eb29b6627beaed21b61c9e55146b))

## [0.330.2](https://github.com/propeller-heads/tycho/compare/0.330.1...0.330.2) (2026-07-09)


### Bug Fixes

* **substreams:** bump tycho-substreams to 0.8.0 in DCI packages ([547f86b](https://github.com/propeller-heads/tycho/commit/547f86bc458274fddeecf86e992e34e799204e60))
* **substreams:** bump tycho-substreams to 0.8.0 in DCI packages ([#1175](https://github.com/propeller-heads/tycho/issues/1175)) ([5a73fad](https://github.com/propeller-heads/tycho/commit/5a73fad39d899a0c634a2aa50b14edb3cbb44d20))

## [0.330.1](https://github.com/propeller-heads/tycho/compare/0.330.0...0.330.1) (2026-07-09)


### Bug Fixes

* remove liquidityparty executor address ([c7cb94e](https://github.com/propeller-heads/tycho/commit/c7cb94e82e4dd822476c1e97b48d31b728496c3a))
* remove liquidityparty executor address ([#1169](https://github.com/propeller-heads/tycho/issues/1169)) ([7f9e642](https://github.com/propeller-heads/tycho/commit/7f9e6423e4e02528de169e2953f897f544ace1a8))

## [0.330.0](https://github.com/propeller-heads/tycho/compare/0.329.1...0.330.0) (2026-07-09)


### Features

* add BopAMM registry timestamp overwrites for execution ([4f10442](https://github.com/propeller-heads/tycho/commit/4f10442ef50d5e624f6bbcd8040a4572ffe29f3a)), closes [#1101](https://github.com/propeller-heads/tycho/issues/1101)
* add BopAMM registry timestamp overwrites for execution ([#1168](https://github.com/propeller-heads/tycho/issues/1168)) ([14cb4e8](https://github.com/propeller-heads/tycho/commit/14cb4e8bdf620581f4e988b15ee841b0ccb33076))

## [0.329.1](https://github.com/propeller-heads/tycho/compare/0.329.0...0.329.1) (2026-07-09)


### Bug Fixes

* **metric:** params-encode oracle update args, default Ethereum to RetryOnRevert ([b1b9325](https://github.com/propeller-heads/tycho/commit/b1b9325d676b8167da14b2226c0f7ff303742b28))
* **metric:** params-encode oracle update args, default Ethereum to RetryOnRevert ([#1170](https://github.com/propeller-heads/tycho/issues/1170)) ([fba1c75](https://github.com/propeller-heads/tycho/commit/fba1c75ecbf0a98c24adc1f6e84d6c50e9edef42))

## [0.329.0](https://github.com/propeller-heads/tycho/compare/0.328.1...0.329.0) (2026-07-09)


### Features

* add --no-tls flag to tycho-integration-test ([84ecd21](https://github.com/propeller-heads/tycho/commit/84ecd212969a71e73e4c2439e80c7a5b6fde852f))
* add --no-tls flag to tycho-integration-test ([#1163](https://github.com/propeller-heads/tycho/issues/1163)) ([9ec41dd](https://github.com/propeller-heads/tycho/commit/9ec41ddfda623b49ee18abe93ee1beaa68d1d759))

## [0.328.1](https://github.com/propeller-heads/tycho/compare/0.328.0...0.328.1) (2026-07-08)


### Bug Fixes

* **simulation:** exclude Angstrom pools when ANGSTROM_API_KEY is unset ([2e98e80](https://github.com/propeller-heads/tycho/commit/2e98e8064eebe6e7a9511cc88d0a309003303caf))
* **simulation:** exclude Angstrom pools when ANGSTROM_API_KEY is unset ([#1166](https://github.com/propeller-heads/tycho/issues/1166)) ([6e4c8e4](https://github.com/propeller-heads/tycho/commit/6e4c8e4f8b350d5e6a73d529ffdb5079883c386d))

## [0.328.0](https://github.com/propeller-heads/tycho/compare/0.327.0...0.328.0) (2026-07-08)


### Features

* support Bebop router contract in BebopExecutor ([1fa99f8](https://github.com/propeller-heads/tycho/commit/1fa99f8574507ecbabed215c0f0f06850e68b25d))
* support Bebop router contract in BebopExecutor ([#1150](https://github.com/propeller-heads/tycho/issues/1150)) ([073f808](https://github.com/propeller-heads/tycho/commit/073f80803a6e5f5231d29f7302ac81aff6bb45fd))
* update bebop executor address ([4af6d02](https://github.com/propeller-heads/tycho/commit/4af6d0273b085433c9d1df2c01a84fc0bc1497f7))

## [0.327.0](https://github.com/propeller-heads/tycho/compare/0.326.0...0.327.0) (2026-07-07)


### Features

* add bopamm to integration test ([f2f6fd5](https://github.com/propeller-heads/tycho/commit/f2f6fd5e7cb4de616edb8469dc1e606d4ef85ea7))
* add bopamm to integration test ([#1165](https://github.com/propeller-heads/tycho/issues/1165)) ([cdd0381](https://github.com/propeller-heads/tycho/commit/cdd0381b6be304ca6eabc7e366dc25ba52bad515))


### Bug Fixes

* log instead of failing when Metric RFQ is unsupported on chain ([c21f0ee](https://github.com/propeller-heads/tycho/commit/c21f0ee366deaab320f8d8f5556b6366996d6342))
* log instead of failing when Metric RFQ is unsupported on chain ([#1164](https://github.com/propeller-heads/tycho/issues/1164)) ([117d322](https://github.com/propeller-heads/tycho/commit/117d322a96062bfcd96dfcd533bb31199389e60f))

## [0.326.0](https://github.com/propeller-heads/tycho/compare/0.325.0...0.326.0) (2026-07-07)


### Features

* add missing metric addresses ([38d2925](https://github.com/propeller-heads/tycho/commit/38d2925dcef864234c2e9774e36780b10fa80f44))

## [0.325.0](https://github.com/propeller-heads/tycho/compare/0.324.0...0.325.0) (2026-07-07)


### Features

* **simulation:** add titan_override_monitor example ([5163cc0](https://github.com/propeller-heads/tycho/commit/5163cc0cb09c113bfd0e8964ae2173ee54aa3e09))
* **simulation:** fall back to indexed state on override failures ([76db5ce](https://github.com/propeller-heads/tycho/commit/76db5cec154e4b7d23f31ae320a1a250e822692b))


### Bug Fixes

* bump crossbeam dependencies ([9a53cf7](https://github.com/propeller-heads/tycho/commit/9a53cf719eb7980b97f5d7cb00d58c110f1f802a))
* bump crossbeam dependencies ([#1162](https://github.com/propeller-heads/tycho/issues/1162)) ([272d545](https://github.com/propeller-heads/tycho/commit/272d5457a27b4d6b1e78a57c5cb3572b9af80137))
* **simulation:** derive Titan block timestamp from the beacon slot ([0af3b51](https://github.com/propeller-heads/tycho/commit/0af3b5133217319b393c26772bd184465b6de686))
* **simulation:** subscribe to every known Titan venue alias per pAMM ([0699dc9](https://github.com/propeller-heads/tycho/commit/0699dc9118ebf34425fad713ff9775f2c830ea2e))
* **simulation:** Titan override timestamps, venue aliases and indexed-state fallback ([#1159](https://github.com/propeller-heads/tycho/issues/1159)) ([e999e0e](https://github.com/propeller-heads/tycho/commit/e999e0eca7229c872ade07521cce0f2c5c8c49ee))

## [0.324.0](https://github.com/propeller-heads/tycho/compare/0.323.0...0.324.0) (2026-07-06)


### Features

* add hybrid Curve implementation (vm:curve) ([db91793](https://github.com/propeller-heads/tycho/commit/db91793daa6d8f2f76ed75e99391e889605d530c))
* **curve:** warn when vm:curve uses the deprecated VM adapter ([4cd64c6](https://github.com/propeller-heads/tycho/commit/4cd64c6f3220bdb587915bfe47fa768195094821))
* exclude rate-bearing and rebasing curve pools from vm:curve ([bd21ab3](https://github.com/propeller-heads/tycho/commit/bd21ab3b4c1c2ef9b49c6b4edd619a6657b377e2))
* hybrid Curve implementation (vm:curve) with vendored MIT math ([#1126](https://github.com/propeller-heads/tycho/issues/1126)) ([3ad633c](https://github.com/propeller-heads/tycho/commit/3ad633cbed5b97e0c61ed0a25d54ead845997f9a))
* re-derive post-MIT Curve math features from Curve Vyper (clean-room) ([1bbcb36](https://github.com/propeller-heads/tycho/commit/1bbcb36732983b4730c298bfe236e65964de4aa6))
* vendor MIT curve-math/curve-adapter as inline modules ([c190602](https://github.com/propeller-heads/tycho/commit/c1906027896f4041f61f117058edf97d15659d1b))


### Bug Fixes

* **curve:** fail decoding when a pool's MATH() code cannot load ([6412467](https://github.com/propeller-heads/tycho/commit/6412467f0dbf23c109dfd51cc1391bc11e067701))
* **curve:** resolve TwoCrypto NG-vs-Stable on the probe fallback path ([3bb05c5](https://github.com/propeller-heads/tycho/commit/3bb05c50a51ded33510f76f04c5ea0b82c60cd25))
* **curve:** return an error from get_limits when the solver fails ([6e280b1](https://github.com/propeller-heads/tycho/commit/6e280b1b882d1a37b23c554b3e56c805402086ec))

## [0.323.0](https://github.com/propeller-heads/tycho/compare/0.322.0...0.323.0) (2026-07-03)


### Features

* live pAMM state-override stream integration ([#1106](https://github.com/propeller-heads/tycho/issues/1106)) ([d217aea](https://github.com/propeller-heads/tycho/commit/d217aea1dec0575e9aa96041f467f78fd147fa92))
* **simulation:** add live VM state-override stream for pAMMs ([f263e1a](https://github.com/propeller-heads/tycho/commit/f263e1a56ec92775f2481f95110c7150ee6ddf41))
* **simulation:** allow overriding the Titan endpoint via env var ([2fb89d4](https://github.com/propeller-heads/tycho/commit/2fb89d4617b4e9fe079628a89ed82c5eb9c6b540))
* **simulation:** expire live overrides after their provider-set TTL ([11cec14](https://github.com/propeller-heads/tycho/commit/11cec14d2f9ca931f312d779dc687f003cee3c7c))


### Bug Fixes

* **simulation:** add connect timeout to Titan quote stream ([5d76394](https://github.com/propeller-heads/tycho/commit/5d76394b66e4aaa4059de6530f864793fa48f0b4))
* **simulation:** harden TitanProvider connection handling ([dfcb6c9](https://github.com/propeller-heads/tycho/commit/dfcb6c9bbea20914959fa742731efda1f9fd59c5))
* **simulation:** read live override snapshot once per simulation ([5d347db](https://github.com/propeller-heads/tycho/commit/5d347db56c05cc7a1e50cc41462909dd49833dfd))
* **simulation:** stop Titan task when all receivers are dropped ([4f3bce6](https://github.com/propeller-heads/tycho/commit/4f3bce6950b7995accb96db8497ca26298da4f5c))

## [0.322.0](https://github.com/propeller-heads/tycho/compare/0.321.0...0.322.0) (2026-07-02)


### Features

* Add LunarBase to Maximodel ([9ae5a0a](https://github.com/propeller-heads/tycho/commit/9ae5a0a1566171565e9d4942e8ad926d793cca25))
* Add LunarBase to Maximodel ([#1124](https://github.com/propeller-heads/tycho/issues/1124)) ([084e515](https://github.com/propeller-heads/tycho/commit/084e515ae9dd038c2f8cf0824d0286bd615e2ccd))

## [0.321.0](https://github.com/propeller-heads/tycho/compare/0.320.4...0.321.0) (2026-07-02)


### Features

* add metric executor deployments ([0a8ac8c](https://github.com/propeller-heads/tycho/commit/0a8ac8c163b069f3738139c4a36ac7f73c2aa61b))
* add metric executor deployments ([#1141](https://github.com/propeller-heads/tycho/issues/1141)) ([98f22e0](https://github.com/propeller-heads/tycho/commit/98f22e0af5d20a9442bb8fafe605dd270fd36d46))

## [0.320.4](https://github.com/propeller-heads/tycho/compare/0.320.3...0.320.4) (2026-07-02)


### Bug Fixes

* update image tag description ([5cb5f40](https://github.com/propeller-heads/tycho/commit/5cb5f400a2325a51db7ebb750b9c31752cbc2e9d))
* update image tag description ([#1149](https://github.com/propeller-heads/tycho/issues/1149)) ([6142405](https://github.com/propeller-heads/tycho/commit/6142405ac30fec246d7b4039133ce579eac3dff0))

## [0.320.3](https://github.com/propeller-heads/tycho/compare/0.320.2...0.320.3) (2026-07-02)

## [0.320.2](https://github.com/propeller-heads/tycho/compare/0.320.1...0.320.2) (2026-07-01)


### Bug Fixes

* retry on lagging RPC in integration test validation ([1defd19](https://github.com/propeller-heads/tycho/commit/1defd1941da3ca2764eb35fc82a646720872b590))
* retry on lagging RPC in integration test validation ([#1146](https://github.com/propeller-heads/tycho/issues/1146)) ([405ed88](https://github.com/propeller-heads/tycho/commit/405ed8863bb99a84871c9d0207b7a4683c56b9fd))

## [0.320.1](https://github.com/propeller-heads/tycho/compare/0.320.0...0.320.1) (2026-06-30)


### Bug Fixes

* handle LunarBase zero quotes and marginal spot price ([768eb8c](https://github.com/propeller-heads/tycho/commit/768eb8c82028c50939b3b068c806e13ac30bcc4c))
* handle LunarBase zero quotes and marginal spot price ([#1136](https://github.com/propeller-heads/tycho/issues/1136)) ([f385412](https://github.com/propeller-heads/tycho/commit/f385412f601afbf61863db0d241d23862af22b46))

## [0.320.0](https://github.com/propeller-heads/tycho/compare/0.319.3...0.320.0) (2026-06-30)


### ⚠ BREAKING CHANGES

* **substreams:** make bopamm component ids simulation-compatible

### Features

* **adapter-integration:** add BopAMM swap adapter ([cda4568](https://github.com/propeller-heads/tycho/commit/cda45689b3e433f9529ea19b3de3593f1dfe783c))
* BopAMM (Bebop PMM) integration — indexing, simulation, execution ([#1095](https://github.com/propeller-heads/tycho/issues/1095)) ([10b902a](https://github.com/propeller-heads/tycho/commit/10b902aad7adbe66d7f37761f749b42401b8d23d))
* **substreams:** add BopAMM VM integration ([64580d1](https://github.com/propeller-heads/tycho/commit/64580d1332bf7b4a9e134225a0bf57d07fd8b336))
* **substreams:** emit self_contained_tokens for BopAMM (ENG-6161) ([a2af5c4](https://github.com/propeller-heads/tycho/commit/a2af5c478efad669d4507c4bb99a262e402946fb)), closes [#1118](https://github.com/propeller-heads/tycho/issues/1118) [#1118](https://github.com/propeller-heads/tycho/issues/1118) [#1118](https://github.com/propeller-heads/tycho/issues/1118)
* **substreams:** make bopamm component ids simulation-compatible ([6065ce3](https://github.com/propeller-heads/tycho/commit/6065ce3e54a7a4cc63ead3409440348005542e19))
* **substreams:** seed and maintain bopamm maker balances accurately (PR review 7,8) ([2867045](https://github.com/propeller-heads/tycho/commit/2867045bee7556c34b033b159f1c1afb5947f728))
* **tycho-execution:** add BopAMM executor and swap encoder ([5210b4a](https://github.com/propeller-heads/tycho/commit/5210b4a459d06049471211bad153e3edc2556ef1))
* **tycho-simulation:** register BopAMM VM swap adapter ([fe0b81d](https://github.com/propeller-heads/tycho/commit/fe0b81db6ce62cdc4fb35009500c009efbcbe692))


### Bug Fixes

* **adapter:** derive BopAMM swap amount from quote() ([ca1400e](https://github.com/propeller-heads/tycho/commit/ca1400e6993bbb414c66c8c48e31b4ef54cec4a6))
* **adapter:** resolve bopamm pricing/usdc lazily and pin test fork ([1cb7e87](https://github.com/propeller-heads/tycho/commit/1cb7e873c45a92dbdc3ddc6c51f0c485c85035e0))
* **substreams:** attribute registry commits to the BopAMM module only ([7da5582](https://github.com/propeller-heads/tycho/commit/7da558255bb1ef634a8a18337f358ca63286714f))
* **tycho-execution:** correct BopAMM test executor address after metric merge ([4b81183](https://github.com/propeller-heads/tycho/commit/4b81183d9de9a2edee2643cf7a86b250ef2d3b8a))


### Performance Improvements

* **substreams:** build bopamm asset-config slot map lazily (PR review) ([e86f0cd](https://github.com/propeller-heads/tycho/commit/e86f0cde24016031c5a2153c674b4392b5850b55))

## [0.319.3](https://github.com/propeller-heads/tycho/compare/0.319.2...0.319.3) (2026-06-30)


### Bug Fixes

* add FermiSwap allowance DCI entrypoints ([00ed46b](https://github.com/propeller-heads/tycho/commit/00ed46b965e188c82e80503fd42bca882a1c9632))
* revert self-contained token proxy isolation ([9708816](https://github.com/propeller-heads/tycho/commit/9708816874deed352e9751f6558f8b2a694b93fd))
* **simulation:** cap Metric get_limits to depth and clarify exhaustion error ([3667efc](https://github.com/propeller-heads/tycho/commit/3667efc978a8d53c35a8915fd8a3a2dd0d79342f))
* **simulation:** cap Metric get_limits to depth and return exact cap ([#1135](https://github.com/propeller-heads/tycho/issues/1135)) ([4609c7d](https://github.com/propeller-heads/tycho/commit/4609c7d18ae1f868656822a4ffaee789b916be84))
* **simulation:** cover self-contained token proxy isolation ([bab1954](https://github.com/propeller-heads/tycho/commit/bab19549f15739294062ca2d443ef555cf205057))
* **simulation:** isolate self-contained token proxies in shared DB ([3b85ab1](https://github.com/propeller-heads/tycho/commit/3b85ab155210b2b33113c100753c292107b276d5))
* **simulation:** resolve self-contained token transfers locally ([dab201d](https://github.com/propeller-heads/tycho/commit/dab201d0dd9860afbf890585a0e38b8b134c8f40))
* **simulation:** resolve self-contained token transfers locally ([#1118](https://github.com/propeller-heads/tycho/issues/1118)) ([54499f4](https://github.com/propeller-heads/tycho/commit/54499f41eedd34347b23827980b8844d6d9ae84e))
* **simulation:** return exact Metric cap instead of f64 round-trip ([54d0b47](https://github.com/propeller-heads/tycho/commit/54d0b47722485217cab93d4af85a038d867fab53))

## [0.319.2](https://github.com/propeller-heads/tycho/compare/0.319.1...0.319.2) (2026-06-30)


### Bug Fixes

* pin nightly version to work around rustc ICE ([d9624ea](https://github.com/propeller-heads/tycho/commit/d9624ea481141b59a4f864e50a1984ab244e9ed1))
* pin nightly version to work around rustc ICE ([#1137](https://github.com/propeller-heads/tycho/issues/1137)) ([3f3d9ea](https://github.com/propeller-heads/tycho/commit/3f3d9eabc5d96e943a88ac949ce23a04893e7191))

## [0.319.1](https://github.com/propeller-heads/tycho/compare/0.319.0...0.319.1) (2026-06-29)


### Bug Fixes

* **protobuf:** prevent usize underflow in bytes_to_f64 ([cf9bfdd](https://github.com/propeller-heads/tycho/commit/cf9bfdde2775cec95072c61c2a481334506ba094))
* **protobuf:** prevent usize underflow in bytes_to_f64 ([#1133](https://github.com/propeller-heads/tycho/issues/1133)) ([9ef3e8b](https://github.com/propeller-heads/tycho/commit/9ef3e8bf7e798d222d68ee68e39dac2a6cb1166c))

## [0.319.0](https://github.com/propeller-heads/tycho/compare/0.318.1...0.319.0) (2026-06-29)


### Features

* add metric executor ([354ba45](https://github.com/propeller-heads/tycho/commit/354ba45746f6dae116b94a6fe30221e2d0a4f362))
* add metric executor contract ([2406cf3](https://github.com/propeller-heads/tycho/commit/2406cf3f0bb1958a72865b8a2745df5e1aeeef7f))
* add metric rfq integration ([bbae35f](https://github.com/propeller-heads/tycho/commit/bbae35fed992b1c33c935c63481330bdecfac928))
* add metric rfq integration ([#1000](https://github.com/propeller-heads/tycho/issues/1000)) ([0dda704](https://github.com/propeller-heads/tycho/commit/0dda704e18436157402558e78f3e9eab5ce1a28a))
* add metric rfq oracle update encoding ([8ce1d70](https://github.com/propeller-heads/tycho/commit/8ce1d70708d1a160cc5798772ab1e3f3a596e984))
* add PAMM RFQ protocol mode ([f4f2758](https://github.com/propeller-heads/tycho/commit/f4f2758f673923dee2d155cd5b838d8faf69204b))
* **contracts-bytecode:** Create script to regenerate it for testing ([9d4fb79](https://github.com/propeller-heads/tycho/commit/9d4fb79a2ed26f38b51df036743d78781671662b))
* encode Metric oracle updates as args ([2fd087f](https://github.com/propeller-heads/tycho/commit/2fd087f2fbd34fbb1f49c3c59c6f09dfb4a16945))
* introduce tycho-protobuf crate ([dee224b](https://github.com/propeller-heads/tycho/commit/dee224b3042071fdce1601b3c32faf6a53774b1a))
* introduce tycho-protobuf crate ([#996](https://github.com/propeller-heads/tycho/issues/996)) ([cb20c4a](https://github.com/propeller-heads/tycho/commit/cb20c4a0eeba24428182a027d8f00c23ccb277ce))
* normalize Metric TVL with token metadata ([944ac80](https://github.com/propeller-heads/tycho/commit/944ac80c0277b48b88dace22b44fd98276d52773))
* **simulation:** move ekubo_v3 filter to filters mod ([dba9b45](https://github.com/propeller-heads/tycho/commit/dba9b452fe71a8010ad4ed1ee5428fc88a934fc6))
* support Metric depth quotes ([750de77](https://github.com/propeller-heads/tycho/commit/750de770b4ba5d17b67a94fdf7b765bffd620f91))


### Bug Fixes

* add Base protocol config entry ([282f2eb](https://github.com/propeller-heads/tycho/commit/282f2eb2389f512733cb0c681bc0a815496f6aca))
* Address review comments ([c0fa9c6](https://github.com/propeller-heads/tycho/commit/c0fa9c6d3ade42b5ebe8f041b5e50d8b6c580953))
* **contracts:** pin solc and drop metadata hash for reproducible bytecode fixtures ([#1129](https://github.com/propeller-heads/tycho/issues/1129)) ([57fe417](https://github.com/propeller-heads/tycho/commit/57fe417b1a4871cffd973760d1637b311057f5da))
* **contracts:** pin solc and drop metadata hash for reproducible fixtures ([37e0f86](https://github.com/propeller-heads/tycho/commit/37e0f86bba20f551260445a115cac28b3c3fcc78))
* enable PAMM RFQ protocols by default ([1736528](https://github.com/propeller-heads/tycho/commit/173652878ebd782348fc2c8203c16f2ac683fd2e))
* **integration-test:** Fetch router fee from FeeCalculator contract ([4b875f7](https://github.com/propeller-heads/tycho/commit/4b875f71150c2de85346ff8c4568c352167c9cf4))
* **integration-test:** Fetch router fee from FeeCalculator contract ([#1125](https://github.com/propeller-heads/tycho/issues/1125)) ([b2dcace](https://github.com/propeller-heads/tycho/commit/b2dcace41667d1146e5fe730e0a35e5fc317d87c))
* **metric:** harden oracle update target ([35a257e](https://github.com/propeller-heads/tycho/commit/35a257e4f22044e39bec5623a62c9875e3050345))
* **release:** bump tycho-protobuf version in release prepare ([3ecd701](https://github.com/propeller-heads/tycho/commit/3ecd7013b7b763677f631d874dd9c78e13cd5d9c))
* **release:** bump tycho-protobuf version in release prepare ([#1132](https://github.com/propeller-heads/tycho/issues/1132)) ([c9c08cc](https://github.com/propeller-heads/tycho/commit/c9c08cc67a52ec6ec4d7dcba0bd936efb8f8bdde))
* reuse HTTP client and simplify depth max lookup ([a2ce043](https://github.com/propeller-heads/tycho/commit/a2ce043def8c105b02241803ecc268639060f2e3))
* silence metric slither warning ([416845c](https://github.com/propeller-heads/tycho/commit/416845cdd7448e425fc3334592b4d6d8a10e5a7b))
* **simulation:** update required filters ([87f3d00](https://github.com/propeller-heads/tycho/commit/87f3d0030738b935f7e6ac07cffe6efeab403d1f))
* **simulation:** use as_chunks for bebop price pairs ([ca91e37](https://github.com/propeller-heads/tycho/commit/ca91e37758325505d8f484b910c23f9811e14cf8))
* **simulation:** use as_chunks for bebop price pairs ([#1128](https://github.com/propeller-heads/tycho/issues/1128)) ([34f19bb](https://github.com/propeller-heads/tycho/commit/34f19bbbc06fa4aa5eba12799297df035952e58f))
* **storage:** add single-chain guard on db initialization ([0c1249f](https://github.com/propeller-heads/tycho/commit/0c1249f25de57e409ab5272044457469b1fd6d8d))
* **storage:** add single-chain guard on db initialization ([#1121](https://github.com/propeller-heads/tycho/issues/1121)) ([ae386ce](https://github.com/propeller-heads/tycho/commit/ae386ce3a9decbf8d73dab474e80a3d3785f02ef))
* update metric executor slot ([883a932](https://github.com/propeller-heads/tycho/commit/883a932e48a04fb94f8c8847a7918e6456cb3197))
* Update required filters and refactor ekubo_v3 filter ([#1130](https://github.com/propeller-heads/tycho/issues/1130)) ([04a97b1](https://github.com/propeller-heads/tycho/commit/04a97b1af6bfae2d24df6fbca916c8ba3e68f14c))

## [0.318.1](https://github.com/propeller-heads/tycho/compare/0.318.0...0.318.1) (2026-06-25)


### Bug Fixes

* **client:** improve reconnect handling ([#1073](https://github.com/propeller-heads/tycho/issues/1073)) ([193de92](https://github.com/propeller-heads/tycho/commit/193de92119f60e631a01c126f016c81be990a4c4))
* **lunarbase:** emit reserve-based token balances ([0043389](https://github.com/propeller-heads/tycho/commit/004338900fea2ced2c332f608baadf136e8f1a84))
* **lunarbase:** emit reserve-based token balances ([#1113](https://github.com/propeller-heads/tycho/issues/1113)) ([87b7e1d](https://github.com/propeller-heads/tycho/commit/87b7e1d0b3c5e28316307f958c7513e9aac95b92))
* **tycho-client:** double default WS buffer sizes to 256 ([21853a9](https://github.com/propeller-heads/tycho/commit/21853a9935f30c12da0d4d440a55ba662ae86d68))
* **tycho-client:** loop in ensure_connection on transient WS reconnect ([08aad92](https://github.com/propeller-heads/tycho/commit/08aad9260094273570eed0a87371382790fe56d2))
* **tycho-client:** unblock ensure_connection callers on close ([5e53d63](https://github.com/propeller-heads/tycho/commit/5e53d637b9cc6cf25e7778a278167879030217ab))

## [0.318.0](https://github.com/propeller-heads/tycho/compare/0.317.4...0.318.0) (2026-06-24)


### Features

* update vm gas estimations ([20f0a04](https://github.com/propeller-heads/tycho/commit/20f0a0464f036f5c71588e098b1d621a29dfc295))
* update vm gas estimations ([#1100](https://github.com/propeller-heads/tycho/issues/1100)) ([5d19fe6](https://github.com/propeller-heads/tycho/commit/5d19fe693c9f9066db3b0c69607a65fde19ccb00))

## [0.317.4](https://github.com/propeller-heads/tycho/compare/0.317.3...0.317.4) (2026-06-24)


### Bug Fixes

* **ci:** scope substreams secrets to the test job ([e3ce91a](https://github.com/propeller-heads/tycho/commit/e3ce91a6ce682b535deeca1f26bf1461e0b123d2))
* **ci:** scope substreams secrets to the test job ([#1114](https://github.com/propeller-heads/tycho/issues/1114)) ([e9a9cc7](https://github.com/propeller-heads/tycho/commit/e9a9cc77e6cbe8ef71a656130c6e2731c6968db0))

## [0.317.3](https://github.com/propeller-heads/tycho/compare/0.317.2...0.317.3) (2026-06-23)


### Bug Fixes

* **ci:** gate remaining pull_request_target fork runs ([5c44c1c](https://github.com/propeller-heads/tycho/commit/5c44c1c6b9eae30f2963f09f22edac3d910d14cd))
* **ci:** gate remaining pull_request_target fork runs ([#1111](https://github.com/propeller-heads/tycho/issues/1111)) ([223424f](https://github.com/propeller-heads/tycho/commit/223424f6d28589f92d2ae1401bdfa1dfc28f73d0))

## [0.317.2](https://github.com/propeller-heads/tycho/compare/0.317.1...0.317.2) (2026-06-23)


### Bug Fixes

* **ci:** close pull_request_target injection and gate fork runs ([29b55a7](https://github.com/propeller-heads/tycho/commit/29b55a79c1a2a2817e5e898bc24d6112f7f6c842))
* **ci:** close pull_request_target injection and gate fork runs ([#1109](https://github.com/propeller-heads/tycho/issues/1109)) ([868ea0b](https://github.com/propeller-heads/tycho/commit/868ea0bc75504be0c5a4b634d61db76f0d54608e))

## [0.317.1](https://github.com/propeller-heads/tycho/compare/0.317.0...0.317.1) (2026-06-23)


### Bug Fixes

* add explicit comments for clippy allow ([d79f5a4](https://github.com/propeller-heads/tycho/commit/d79f5a480bacdabde3821a049fcdf994ef85821f))
* address clippy for private interface ([7c864a0](https://github.com/propeller-heads/tycho/commit/7c864a0756cb51062fe7ab8f5543c68eea4ffbed))
* fix cargo audit ([#1108](https://github.com/propeller-heads/tycho/issues/1108)) ([8acd319](https://github.com/propeller-heads/tycho/commit/8acd31995d5a632d680127d81033e61d05076ade))
* update dependency with vulnerability ([b524d7a](https://github.com/propeller-heads/tycho/commit/b524d7a964f4e3b1ffc45d99c4cff64abff4fe2b))

## [0.317.0](https://github.com/propeller-heads/tycho/compare/0.316.0...0.317.0) (2026-06-23)


### Features

* add lunarbase executor ([a26c697](https://github.com/propeller-heads/tycho/commit/a26c69777907c0da5cfa9ed75926eef3c1bc94f5))
* add lunarbase to integration test ([eae621d](https://github.com/propeller-heads/tycho/commit/eae621d8eb9df1cbb4a80535112acf488553f396))
* add lunarbase to integration test ([#1092](https://github.com/propeller-heads/tycho/issues/1092)) ([65ed276](https://github.com/propeller-heads/tycho/commit/65ed2766902453a9ef8b28078f2cd3c9cb6e58ac))

## [0.316.0](https://github.com/propeller-heads/tycho/compare/0.315.0...0.316.0) (2026-06-23)


### Features

* **fee-calculator:** Use tx.origin for custom fee when client is zero ([19c6dd6](https://github.com/propeller-heads/tycho/commit/19c6dd6586fefdcbf0f5b8acfce7f903230516cf))
* **fee-calculator:** Use tx.origin for custom fee when client is zero ([#1086](https://github.com/propeller-heads/tycho/issues/1086)) ([121f729](https://github.com/propeller-heads/tycho/commit/121f72962a42b1337c80704b8269e3f8aa95b4ef))


### Bug Fixes

* **deps:** bump quinn-proto to 0.11.15 for RUSTSEC-2026-0185 ([c644f10](https://github.com/propeller-heads/tycho/commit/c644f10e33a80f5aa3f36e33f1ea2b6dc2e33ae0))
* **deps:** bump quinn-proto to 0.11.15 for RUSTSEC-2026-0185 ([#1107](https://github.com/propeller-heads/tycho/issues/1107)) ([ab8fda5](https://github.com/propeller-heads/tycho/commit/ab8fda55ebeab37c2e8e865b1987fef2bd62a9ab))

## [0.315.0](https://github.com/propeller-heads/tycho/compare/0.314.1...0.315.0) (2026-06-22)


### Features

* Cap integration-test swap inputs using token prices ([a153a6f](https://github.com/propeller-heads/tycho/commit/a153a6fbc6d99bf1ecbefc64de625cf76d5c389e))
* Cap integration-test swap inputs using token prices ([#1103](https://github.com/propeller-heads/tycho/issues/1103)) ([7684ce4](https://github.com/propeller-heads/tycho/commit/7684ce4635ad30935356bd5fc963d0d9a06c32ef))
* **integration-test:** Add number of pools per protocol metric ([d7070a1](https://github.com/propeller-heads/tycho/commit/d7070a1bfb3f5b2d60f9b32cb0de2d186e42b663))
* **integration-test:** Add number of pools per protocol metric ([#1105](https://github.com/propeller-heads/tycho/issues/1105)) ([20489b2](https://github.com/propeller-heads/tycho/commit/20489b2c9fdb97e240a916492bf678ee6c07b153))


### Bug Fixes

* **integration-test:** Change TOKEN_PRICE_REFRESH_INTERVAL to 24h ([45ed1b2](https://github.com/propeller-heads/tycho/commit/45ed1b270c4927c8763f57ad86036b8f1e64eed4))

## [0.314.1](https://github.com/propeller-heads/tycho/compare/0.314.0...0.314.1) (2026-06-19)


### Bug Fixes

* **tycho-simulation:** Apply pool blocklist by default ([a14caa7](https://github.com/propeller-heads/tycho/commit/a14caa7d42ca47f2a6d1a046ea16ce12a00c331b))
* **tycho-simulation:** Apply pool blocklist by default ([#1104](https://github.com/propeller-heads/tycho/issues/1104)) ([8b9f548](https://github.com/propeller-heads/tycho/commit/8b9f54847e3a195e67a74232890badff82cb562b))

## [0.314.0](https://github.com/propeller-heads/tycho/compare/0.313.1...0.314.0) (2026-06-18)


### Features

* add Fermiswap registry timestamp overwrites ([e684d1c](https://github.com/propeller-heads/tycho/commit/e684d1c2f3dbdb7a3a4bdb6c77eaacedc778b007))
* add Fermiswap registry timestamp overwrites ([#1101](https://github.com/propeller-heads/tycho/issues/1101)) ([52003f0](https://github.com/propeller-heads/tycho/commit/52003f0a3dfd78a9d6eed4e08633fa663d683655))

## [0.313.1](https://github.com/propeller-heads/tycho/compare/0.313.0...0.313.1) (2026-06-17)


### Bug Fixes

* pin postgres test image base by digest and bump clang/llvm to 21 ([cd04734](https://github.com/propeller-heads/tycho/commit/cd047340205cfc0dab9b9c232f1a6db3d808d189))
* pin postgres test image base by digest and bump clang/llvm to 21 ([#1097](https://github.com/propeller-heads/tycho/issues/1097)) ([30dfc6b](https://github.com/propeller-heads/tycho/commit/30dfc6b80a4b214cc3b7199443d66aa2ff994381))

## [0.313.0](https://github.com/propeller-heads/tycho/compare/0.312.1...0.313.0) (2026-06-17)


### Features

* Add Aerodrome V1 executor ([1f846e4](https://github.com/propeller-heads/tycho/commit/1f846e47a14e597b443a4d623d4f6b315437e15c))
* Add Aerodrome V1 executor ([#1061](https://github.com/propeller-heads/tycho/issues/1061)) ([fb393ba](https://github.com/propeller-heads/tycho/commit/fb393ba339071df40bdabbb59909d519031b726b))

## [0.312.1](https://github.com/propeller-heads/tycho/compare/0.312.0...0.312.1) (2026-06-16)


### Bug Fixes

* **safe_math:** use exact u64::isqrt in sqrt_u256 base case ([02d4e82](https://github.com/propeller-heads/tycho/commit/02d4e8200bd6b86ef0013e47e1f48d687cddb157))
* **safe_math:** use exact u64::isqrt in sqrt_u256 base case ([#1093](https://github.com/propeller-heads/tycho/issues/1093)) ([f3f3d9c](https://github.com/propeller-heads/tycho/commit/f3f3d9c0f3cec90b277f7902929c9ada265f8ddb))

## [0.312.0](https://github.com/propeller-heads/tycho/compare/0.311.0...0.312.0) (2026-06-16)


### Features

* add Fermiswap execution ([1ee2a94](https://github.com/propeller-heads/tycho/commit/1ee2a945877e43d8b98be425bd3b8f1052f78ca5))
* add Fermiswap executor ([92b1a85](https://github.com/propeller-heads/tycho/commit/92b1a853f63be8ca08b98860e83a522da005bc08))
* add fermiswap pair proto ([a564bc5](https://github.com/propeller-heads/tycho/commit/a564bc5cf065a2cb3df8d3f0aa7abb8c9e3a1a10))
* add FermiSwap VM adapter ([9899932](https://github.com/propeller-heads/tycho/commit/98999321fa820b965de49fd2b33f88e7d1789c91))
* add FermiSwap VM execution support ([fa4a581](https://github.com/propeller-heads/tycho/commit/fa4a58159f23473219a33be4d5262aae2691bf93))
* add registry abi ([48178b9](https://github.com/propeller-heads/tycho/commit/48178b9bd267b1b754966c6ee7ffc0e131e690f7))
* emit Fermi oracle timestamp overrides ([93c29eb](https://github.com/propeller-heads/tycho/commit/93c29ebfb59b97ff700354be567884e326a0e068))
* fermiswap integration ([#1034](https://github.com/propeller-heads/tycho/issues/1034)) ([049fef0](https://github.com/propeller-heads/tycho/commit/049fef0aac8ad1e27d6d3f59fe2827b00dee5b0a))
* index FermiSwap pairs with proto-backed stores ([be5010b](https://github.com/propeller-heads/tycho/commit/be5010b9b985ecfa6c88190c381ff04be6a404f2))
* init fermiswap ([fe88350](https://github.com/propeller-heads/tycho/commit/fe883505ad52e6a2ca6c56e603a5955a64eea9de))
* support oracle registry ([d49e4af](https://github.com/propeller-heads/tycho/commit/d49e4af6ce38fdc2f6f50cf0fa3d55a2d65c37b5))
* track Fermi registry block overrides ([c687a46](https://github.com/propeller-heads/tycho/commit/c687a464a9a0fcb30f29289f2e3175530d11f3c4))
* track Fermi registry block overrides ([dd4e050](https://github.com/propeller-heads/tycho/commit/dd4e05038b23c43d2a2ab7f9186e06fbc5cc4817))


### Bug Fixes

* address slither warning and adapater test failing ([d75f320](https://github.com/propeller-heads/tycho/commit/d75f3208091d8d2813bd9badc21ccb4961ff0d3b))
* ci lint ([41d78f9](https://github.com/propeller-heads/tycho/commit/41d78f98017630d2c719e428a79e7d529e302140))
* component id parse error ([45dd438](https://github.com/propeller-heads/tycho/commit/45dd43887fe82a0803b158087f241b1be9034951))
* handle weth token balance deltas ([106bf66](https://github.com/propeller-heads/tycho/commit/106bf6685e1f9f2790413822dfb975de2d5c959c))
* resolve CI failures ([4221075](https://github.com/propeller-heads/tycho/commit/4221075a5e2de1471d964f1e8d9b9833acc03054))
* support FermiSwap VM state tracking ([bdae445](https://github.com/propeller-heads/tycho/commit/bdae445e559befb4b2813de2a2363e50c20b2290))
* update fermiswap balance delta handling ([f3aeba6](https://github.com/propeller-heads/tycho/commit/f3aeba6ffdc3154f487623aaeeff2e9b9e0c4983))

## [0.311.0](https://github.com/propeller-heads/tycho/compare/0.310.0...0.311.0) (2026-06-16)


### Features

* add LunarBase protocol integration ([#1053](https://github.com/propeller-heads/tycho/issues/1053)) ([632ee01](https://github.com/propeller-heads/tycho/commit/632ee0153340f6ee4ecd2770f524c5b1521f450e))
* add test for grouped swaps gas estimates ([1738b67](https://github.com/propeller-heads/tycho/commit/1738b67af4c172887c2af58b4359601e4d51dcc8))
* include group swap logic in gas estimations ([ba3237e](https://github.com/propeller-heads/tycho/commit/ba3237e944515ecf21af025187875939e9b5fb67))
* include group swap logic in gas estimations ([#1085](https://github.com/propeller-heads/tycho/issues/1085)) ([856a4c1](https://github.com/propeller-heads/tycho/commit/856a4c1eeeb66d9804bc499b7daaee03d8f0446f))


### Bug Fixes

* address lunarbase integration review feedback ([587a762](https://github.com/propeller-heads/tycho/commit/587a76265daf7cf31052cc96f61dac2035154096))
* bump packages to resolve cargo audit and cargo lints ([afd8eca](https://github.com/propeller-heads/tycho/commit/afd8ecaf5b1912bcadb26bdd3af9184f3f727820))
* bump packages to resolve cargo audit and cargo lints ([#1091](https://github.com/propeller-heads/tycho/issues/1091)) ([3f7d68f](https://github.com/propeller-heads/tycho/commit/3f7d68f6b823412ff14f065aebe802fa01b96f9f))
* clean up LunarBase substreams CI issues ([0cbe056](https://github.com/propeller-heads/tycho/commit/0cbe0561c730311887e4317d924563d45fe77919))
* format LunarBase state freshness check ([f55b5ed](https://github.com/propeller-heads/tycho/commit/f55b5ed0b971c133cbd5a508a6aad1f8c17c2ab4))
* **lunarbase:** default quotes to whitelisted swap caller ([45ce3ce](https://github.com/propeller-heads/tycho/commit/45ce3ce345456939dcc1504891890a21685a6fe1))
* remove dead code constants ([2f7b0dd](https://github.com/propeller-heads/tycho/commit/2f7b0dd51d54b84944fc3d6736b6371c14b6ee39))
* revert unrelated testing harness changes ([f2a462a](https://github.com/propeller-heads/tycho/commit/f2a462a7764ebce3fb938aa8dd5cb1cf08a93b79))
* update strategy type ([03449dc](https://github.com/propeller-heads/tycho/commit/03449dc9f7b4345a0a25e4bfd365604003f25911))
* use group protocol_system instead of first swap's ([cb0dd5b](https://github.com/propeller-heads/tycho/commit/cb0dd5b694d577548c226b5074f0a29f069c6d08))

## [0.310.0](https://github.com/propeller-heads/tycho/compare/0.309.0...0.310.0) (2026-06-12)


### Features

* bump version ([c88c28a](https://github.com/propeller-heads/tycho/commit/c88c28af3431be89e2d0f8faeeb37a809ce5ff6b))
* support block env overrides in VM simulation ([9f75b0c](https://github.com/propeller-heads/tycho/commit/9f75b0cf57bb7b13f5b2fb7d426d011d70595784))
* support block env overrides in VM simulation ([#1074](https://github.com/propeller-heads/tycho/issues/1074)) ([9feb76a](https://github.com/propeller-heads/tycho/commit/9feb76a5410608be251a325b3c2c773c2e3e01e0))
* support partial VM block env overrides ([cdf5c6c](https://github.com/propeller-heads/tycho/commit/cdf5c6c2249b9d5d692f7cb272cda6e1548c68ca))


### Bug Fixes

* add change type detection for storage slot updates ([7051939](https://github.com/propeller-heads/tycho/commit/7051939bbf80601fb7a4b0efe449854a25de1614))
* address comments ([d4535ff](https://github.com/propeller-heads/tycho/commit/d4535ff444d786b3aacb6e275b428632ff46549e))
* limit Slipstreams tick deletion handling ([ecb81d0](https://github.com/propeller-heads/tycho/commit/ecb81d0e17eb64d956020adeb486ee3f46b57d09))
* Slipstreams tick deletion handling ([#1084](https://github.com/propeller-heads/tycho/issues/1084)) ([654ab4e](https://github.com/propeller-heads/tycho/commit/654ab4e123f13d0f8e416b8bb13f3d8afd383626))

## [0.309.0](https://github.com/propeller-heads/tycho/compare/0.308.0...0.309.0) (2026-06-11)


### Features

* Native wrapper executors on all chains ([e1d953d](https://github.com/propeller-heads/tycho/commit/e1d953db2a9bf6649aea1bd8b017a245e19658c8))
* Native wrapper executors on all chains ([#1080](https://github.com/propeller-heads/tycho/issues/1080)) ([d3b0382](https://github.com/propeller-heads/tycho/commit/d3b03824abb555bce0aef525179671b251fefe20))

## [0.308.0](https://github.com/propeller-heads/tycho/compare/0.307.0...0.308.0) (2026-06-11)


### Features

* **fee-calculator:** Add getAllClientFees view method ([eef9d96](https://github.com/propeller-heads/tycho/commit/eef9d96587c3a85d50e04d037dd7dfdc843323a5))
* **fee-calculator:** Add getAllClientFees view method and sub-BPS fee precision support ([#1079](https://github.com/propeller-heads/tycho/issues/1079)) ([57d574b](https://github.com/propeller-heads/tycho/commit/57d574baab84c0f04bc12241c16e1ef0af54cde9))
* **fee-calculator:** Add sub-BPS fee precision ([d3cd81f](https://github.com/propeller-heads/tycho/commit/d3cd81faa910b60404ce48da5748d219c06b30d9))


### Bug Fixes

* **fee-calculator:** Add pagination to getAllClientFees; expose consts ([2342f18](https://github.com/propeller-heads/tycho/commit/2342f18bda260cfaf2d403d8fdc079d56d7ea476))

## [0.307.0](https://github.com/propeller-heads/tycho/compare/0.306.1...0.307.0) (2026-06-11)


### Features

* **LiquoriceExecutor:** Deploy it and set new address ([9d2a6dd](https://github.com/propeller-heads/tycho/commit/9d2a6dde3ecc36141e8deb1134790cd44c972475))


### Bug Fixes

* **ekubo-v3-executor:** Remove unnecessary constructor ([92320e3](https://github.com/propeller-heads/tycho/commit/92320e301db022b1c6ff44f2e7bfdf4f34b891ab))
* **etherfi-executor:** Address small audit comments ([42bc57f](https://github.com/propeller-heads/tycho/commit/42bc57f27c952b2449a508152c2c68832d11d9e8))
* **execution:** Address small audit comments to new executors ([#1078](https://github.com/propeller-heads/tycho/issues/1078)) ([2ba9cdb](https://github.com/propeller-heads/tycho/commit/2ba9cdbd98f6d6cb85a8bd856cda6e15e7dc79f8))
* **liquorice-executor:** Address small audit comments ([2373d8b](https://github.com/propeller-heads/tycho/commit/2373d8bb1132b9db110fbb41e080a6e522805ebf))

## [0.306.1](https://github.com/propeller-heads/tycho/compare/0.306.0...0.306.1) (2026-06-10)


### Bug Fixes

* revert ChangeType::Creation attributes without DB lookup ([941ba6e](https://github.com/propeller-heads/tycho/commit/941ba6e07593ab477bb18a45fd277cfd904a766b))
* revert ChangeType::Creation attributes without DB lookup ([#1072](https://github.com/propeller-heads/tycho/issues/1072)) ([0e6c61d](https://github.com/propeller-heads/tycho/commit/0e6c61d96b5a2fcceecbc7c0a3ead609c8b3f6a4))

## [0.306.0](https://github.com/propeller-heads/tycho/compare/0.305.1...0.306.0) (2026-06-08)


### Features

* add aerodrome v1 to integration test ([c1a2de8](https://github.com/propeller-heads/tycho/commit/c1a2de898bc5abae987a5bdde84eb4f0d67b1814))
* add aerodrome v1 to integration test ([#1060](https://github.com/propeller-heads/tycho/issues/1060)) ([5f4f781](https://github.com/propeller-heads/tycho/commit/5f4f78128c8f3a283f266372ab9c3c94ed4456ba))

## [0.305.1](https://github.com/propeller-heads/tycho/compare/0.305.0...0.305.1) (2026-06-05)


### Bug Fixes

* align native_wrapper component ID with consumers ([ff5b86b](https://github.com/propeller-heads/tycho/commit/ff5b86b7f56edfc1db4cab212b5be0ed41816283))
* align native_wrapper component ID with consumers ([#1070](https://github.com/propeller-heads/tycho/issues/1070)) ([6658d14](https://github.com/propeller-heads/tycho/commit/6658d141a9de52453e57db8719c49afd62073a25))

## [0.305.0](https://github.com/propeller-heads/tycho/compare/0.304.2...0.305.0) (2026-06-05)


### Features

* add BlockStepController to ProtocolStreamBuilder for gated testing ([4bb3b5d](https://github.com/propeller-heads/tycho/commit/4bb3b5db9e19f2391901bd63a6611230caa63f51))
* add BlockStepController to ProtocolStreamBuilder for gated testing ([#1067](https://github.com/propeller-heads/tycho/issues/1067)) ([1cea37f](https://github.com/propeller-heads/tycho/commit/1cea37fc85891f7733cc6481211b8225a3a6d0cc))

## [0.304.2](https://github.com/propeller-heads/tycho/compare/0.304.1...0.304.2) (2026-06-03)


### Bug Fixes

* move schema to inside rule scope ([c4f6a9d](https://github.com/propeller-heads/tycho/commit/c4f6a9dbe9d483355437216cd39a0db5424219b5))
* move schema to inside rule scope ([2b5ecea](https://github.com/propeller-heads/tycho/commit/2b5eceae0a9096d17678adc8ec2fbb544554c274))
* move schema to inside rule scope ([#1064](https://github.com/propeller-heads/tycho/issues/1064)) ([7ff8d9b](https://github.com/propeller-heads/tycho/commit/7ff8d9bb59e54ea17c490365bf7e7661a4d0ab81))

## [0.304.1](https://github.com/propeller-heads/tycho/compare/0.304.0...0.304.1) (2026-06-03)


### Bug Fixes

* add block-not-found retry in integration-test ([ef01f0d](https://github.com/propeller-heads/tycho/commit/ef01f0db5720237709afec24eb4d4bbbca5da20e))
* add block-not-found retry in integration-test ([#1063](https://github.com/propeller-heads/tycho/issues/1063)) ([f610783](https://github.com/propeller-heads/tycho/commit/f61078388353e3535c666cdcf3d5a8e34390a29a))

## [0.304.0](https://github.com/propeller-heads/tycho/compare/0.303.2...0.304.0) (2026-06-03)


### Features

* remove deprecated curve stream filter ([f8d5bd0](https://github.com/propeller-heads/tycho/commit/f8d5bd0c097ae28520d7e2b1ac91dd41045f3a23))
* remove deprecated curve stream filter ([#1062](https://github.com/propeller-heads/tycho/issues/1062)) ([11777fb](https://github.com/propeller-heads/tycho/commit/11777fb8701e54fc9788dcd43ce50da36afcb380))

## [0.303.2](https://github.com/propeller-heads/tycho/compare/0.303.1...0.303.2) (2026-06-02)


### Bug Fixes

* **contracts:** guard Vault ERC20 deposit and FeeCalculator setters ([7532fd2](https://github.com/propeller-heads/tycho/commit/7532fd206c37e6ca341778ca5441451879667b1d))
* **router:** guard Vault ERC20 deposit and FeeCalculator setters ([#1059](https://github.com/propeller-heads/tycho/issues/1059)) ([011391a](https://github.com/propeller-heads/tycho/commit/011391a28a9dbdee03b8e67cc54b5a24725560d0))
* **router:** Reset deltas to allow batched calls ([b10c10a](https://github.com/propeller-heads/tycho/commit/b10c10a2d0fe9f63a9baabb1a980175f36028d7e))
* **router:** Reset deltas to allow batched calls ([#1058](https://github.com/propeller-heads/tycho/issues/1058)) ([1fad7b4](https://github.com/propeller-heads/tycho/commit/1fad7b41946d209e419cef6cbb1af2e56d225ad5))

## [0.303.1](https://github.com/propeller-heads/tycho/compare/0.303.0...0.303.1) (2026-06-02)


### Bug Fixes

* retain token balance contract changes ([b67b1bb](https://github.com/propeller-heads/tycho/commit/b67b1bb57b8e30965b9799e3d32794936dfd9139))
* retain token balance contract changes ([#1056](https://github.com/propeller-heads/tycho/issues/1056)) ([53746bc](https://github.com/propeller-heads/tycho/commit/53746bc6c0818a09307e0cbb7288283c637a870a))

## [0.303.0](https://github.com/propeller-heads/tycho-indexer/compare/0.302.5...0.303.0) (2026-06-01)


### Features

* add WrapperState for native token wrapping in Fynd ([3a60104](https://github.com/propeller-heads/tycho-indexer/commit/3a601043af25964a8b09ba6e4cae6fddcf50f050))
* Inject NativeWrapperState into ProtocolStream ([#1048](https://github.com/propeller-heads/tycho-indexer/issues/1048)) ([9c89048](https://github.com/propeller-heads/tycho-indexer/commit/9c8904816277dad6e14903518d946090023fc948))


### Bug Fixes

* different gas for unwrap + add gas to execution... ([9e24824](https://github.com/propeller-heads/tycho-indexer/commit/9e24824641b90b4504827d0805094d0f033a00ba))

## [0.302.5](https://github.com/propeller-heads/tycho-indexer/compare/0.302.4...0.302.5) (2026-05-27)


### Bug Fixes

* **tycho-test:** increase native gas reserve to cover high-gwei chains ([a351868](https://github.com/propeller-heads/tycho-indexer/commit/a351868758fb317b2a5e034212ed5032b853261d))
* **tycho-test:** increase native gas reserve to cover high-gwei chains (Polygon) ([#1052](https://github.com/propeller-heads/tycho-indexer/issues/1052)) ([8c13ee1](https://github.com/propeller-heads/tycho-indexer/commit/8c13ee1cc49657d2de349bc5d230a5a034b6c34b))

## [0.302.4](https://github.com/propeller-heads/tycho-indexer/compare/0.302.3...0.302.4) (2026-05-27)


### Bug Fixes

* add factory static attribute ([b909e79](https://github.com/propeller-heads/tycho-indexer/commit/b909e79f90f0603433a72f413d4aa645bdfe9e68))
* add factory static attribute to Slipstreams ([#1051](https://github.com/propeller-heads/tycho-indexer/issues/1051)) ([18b9d87](https://github.com/propeller-heads/tycho-indexer/commit/18b9d87e4665e384eb0067461b1f7bd2778e59fd))
* address slipstreams clippy warnings ([f8baa0c](https://github.com/propeller-heads/tycho-indexer/commit/f8baa0c8c3e8363a17d8709dd0fd9b493aae9ec3))

## [0.302.3](https://github.com/propeller-heads/tycho-indexer/compare/0.302.2...0.302.3) (2026-05-27)


### Bug Fixes

* **tycho-ethereum:** address clippy lint on std::io::Error construction ([0e353dc](https://github.com/propeller-heads/tycho-indexer/commit/0e353dcaa703abe1b3182535ebb1259468a910c0))
* **tycho-ethereum:** filter out non-token storage slots before testing candidates ([0fae1b7](https://github.com/propeller-heads/tycho-indexer/commit/0fae1b79c077bf46bc900a9fc776390bab269707))
* **tycho-ethereum:** process all slot candidates, prioritise token address ([6435388](https://github.com/propeller-heads/tycho-indexer/commit/643538818ea0c4a39bf9929d3349066129c54598))
* **tycho-ethereum:** retry next slot candidate on transport errors in slot detection ([cbf82d8](https://github.com/propeller-heads/tycho-indexer/commit/cbf82d8ca9cecdbdcdbe7f9bf53c86e587f3aebf))
* **tycho-ethereum:** retry next slot candidate on transport errors in slot detection ([#1045](https://github.com/propeller-heads/tycho-indexer/issues/1045)) ([18a68b9](https://github.com/propeller-heads/tycho-indexer/commit/18a68b99398561b56b9ee7e857a82be816355249))

## [0.302.2](https://github.com/propeller-heads/tycho-indexer/compare/0.302.1...0.302.2) (2026-05-27)


### Bug Fixes

* **tycho-execution:** add quickswap_v2 to swap encoder registry ([a67d15a](https://github.com/propeller-heads/tycho-indexer/commit/a67d15a504e30844eefae4c1043c4ad1e5cf6dad))
* **tycho-execution:** add quickswap_v2 to swap encoder registry ([#1047](https://github.com/propeller-heads/tycho-indexer/issues/1047)) ([d69caf2](https://github.com/propeller-heads/tycho-indexer/commit/d69caf2eaa7a3ae0050a5c8892f4220bffb36f7d))

## [0.302.1](https://github.com/propeller-heads/tycho-indexer/compare/0.302.0...0.302.1) (2026-05-26)


### Bug Fixes

* **gas-estimations:** Add univ2 clones to PROTOCOLS_OPTIMIZABLE_TRANSFER_IN ([29852db](https://github.com/propeller-heads/tycho-indexer/commit/29852db2f79a34758468b579db65a6e228a7d145))
* **gas-estimations:** Tweak gas estimations for uniswap v2 ([40e1742](https://github.com/propeller-heads/tycho-indexer/commit/40e174214661a5471b69a021ed42c530d9941035))
* **gas-estimations:** Tweak gas estimations for uniswap v4 ([2a84ee1](https://github.com/propeller-heads/tycho-indexer/commit/2a84ee170ce3541e441b72da7de3b2294b7e36e3))
* **gas-estimations:** Tweak gas estimations for univ4 and univ2 ([#1050](https://github.com/propeller-heads/tycho-indexer/issues/1050)) ([1c33714](https://github.com/propeller-heads/tycho-indexer/commit/1c3371437920ed597699590810d8fc9450bf68b1))
* **tycho-test:** Use proper eth marker when encoding router call ([395e16e](https://github.com/propeller-heads/tycho-indexer/commit/395e16e824e7813dcb9d10d5f2b1361f07ec7d66))

## [0.302.0](https://github.com/propeller-heads/tycho-indexer/compare/0.301.1...0.302.0) (2026-05-26)


### Features

* **encoding:** add client fee signature offset to EncodedSolution ([24e7a38](https://github.com/propeller-heads/tycho-indexer/commit/24e7a387cee281486518d49b6faa1fe4cbde7291))
* **encoding:** add client fee signature offset to EncodedSolution ([#1046](https://github.com/propeller-heads/tycho-indexer/issues/1046)) ([89e2e47](https://github.com/propeller-heads/tycho-indexer/commit/89e2e470a01664a00fe41b0fba0f359b83c0e926))

## [0.301.1](https://github.com/propeller-heads/tycho-indexer/compare/0.301.0...0.301.1) (2026-05-26)


### Bug Fixes

* **gas-estimations:** Add SWAP_BASE_GAS constant in slipstreams ([9ac79cc](https://github.com/propeller-heads/tycho-indexer/commit/9ac79ccf5727069028770d84ef7471565634789b))
* **gas-estimations:** Tweak gas estimations for slipstreams ([12bd6b5](https://github.com/propeller-heads/tycho-indexer/commit/12bd6b534ae9e478319caa6fb7a88f6525b46883))
* **gas-estimations:** Tweak gas estimations for slipstreams and univ3 ([#1036](https://github.com/propeller-heads/tycho-indexer/issues/1036)) ([59d959a](https://github.com/propeller-heads/tycho-indexer/commit/59d959a1f4eeb8fbeb67a8a6c53716a155ec9f37))
* **gas-estimations:** Tweak gas estimations for uniswap v3 ([5c5c56e](https://github.com/propeller-heads/tycho-indexer/commit/5c5c56e757887de0a81e659c4bf47c7854bb1ca5))

## [0.301.0](https://github.com/propeller-heads/tycho-indexer/compare/0.300.5...0.301.0) (2026-05-25)


### Features

* **tycho-client:** move runtime snapshot fetches off the delta hot path ([92abe66](https://github.com/propeller-heads/tycho-indexer/commit/92abe66736513ed4c830d5e43a7c2e14af0ca6a9))
* **tycho-client:** move runtime snapshot fetches off the delta hot path ([#1031](https://github.com/propeller-heads/tycho-indexer/issues/1031)) ([47f9449](https://github.com/propeller-heads/tycho-indexer/commit/47f9449b89b5a14a088f4f91cc99e60292fceec0))

## [0.300.5](https://github.com/propeller-heads/tycho-indexer/compare/0.300.4...0.300.5) (2026-05-22)


### Bug Fixes

* remove unused tycho-test dev dependency from simulation ([496a3e5](https://github.com/propeller-heads/tycho-indexer/commit/496a3e5a93e81656a4dd2da1fffc7fe713cda92f))
* remove unused tycho-test dev dependency from simulation ([#1043](https://github.com/propeller-heads/tycho-indexer/issues/1043)) ([5c44fd4](https://github.com/propeller-heads/tycho-indexer/commit/5c44fd4db7b84f1e27743e6423cd103584af900e))

## [0.300.4](https://github.com/propeller-heads/tycho-indexer/compare/0.300.3...0.300.4) (2026-05-22)


### Bug Fixes

* **simulation:** add 0x276084 to Fluid V1 paused pools filter ([77cae93](https://github.com/propeller-heads/tycho-indexer/commit/77cae93d89a941ac7886173b126fe1ebc8f5bc55))
* **simulation:** add 0x276084 to Fluid V1 paused pools filter ([#1042](https://github.com/propeller-heads/tycho-indexer/issues/1042)) ([f7b1bf5](https://github.com/propeller-heads/tycho-indexer/commit/f7b1bf55c5143f4c4dafffad4ef632d79f67958d))

## [0.300.3](https://github.com/propeller-heads/tycho-indexer/compare/0.300.2...0.300.3) (2026-05-22)


### Bug Fixes

* **ci:** Publish tycho-execution before tycho-simulation ([da5691e](https://github.com/propeller-heads/tycho-indexer/commit/da5691ec35134f69014412f80c9e55ecf3871950))
* **ci:** Publish tycho-execution before tycho-simulation ([#1040](https://github.com/propeller-heads/tycho-indexer/issues/1040)) ([4dd32ca](https://github.com/propeller-heads/tycho-indexer/commit/4dd32ca749deffe4a8fc41f595465549f707448e))

## [0.300.2](https://github.com/propeller-heads/tycho-indexer/compare/0.300.1...0.300.2) (2026-05-21)


### Bug Fixes

* Add missing readmes to simulation and execution ([92fa022](https://github.com/propeller-heads/tycho-indexer/commit/92fa02250a92601d5f5e94d9ea1af25797c8cd63))
* Add missing readmes to simulation and execution ([#1039](https://github.com/propeller-heads/tycho-indexer/issues/1039)) ([6d7748c](https://github.com/propeller-heads/tycho-indexer/commit/6d7748c6e3be69427c00097ef8b3c9343e5f927a))

## [0.300.1](https://github.com/propeller-heads/tycho-indexer/compare/0.300.0...0.300.1) (2026-05-21)


### Bug Fixes

* Don't push to crates tycho-storage and tycho ([22da463](https://github.com/propeller-heads/tycho-indexer/commit/22da46339e8655ead4f847b05e36a656a8580961))
* Don't push to crates tycho-storage and tycho ([#1038](https://github.com/propeller-heads/tycho-indexer/issues/1038)) ([7fc4407](https://github.com/propeller-heads/tycho-indexer/commit/7fc440738575bcde06929dd44a9523cdbeea12b5))

## [0.300.0](https://github.com/propeller-heads/tycho-indexer/compare/0.299.0...0.300.0) (2026-05-21)


### Features

* Remove dry-run from release.yaml and push to crates! ([5014973](https://github.com/propeller-heads/tycho-indexer/commit/5014973d3d2e192ea0d5fa5902ebf2632d0892c1))
* Remove dry-run from release.yaml and push to crates! ([#1037](https://github.com/propeller-heads/tycho-indexer/issues/1037)) ([5636f18](https://github.com/propeller-heads/tycho-indexer/commit/5636f18cb2dbf35e70fc69da0c600a05dda457e7))

## [0.299.0](https://github.com/propeller-heads/tycho-indexer/compare/0.298.0...0.299.0) (2026-05-21)


### Features

* add arbitrum executors to deployment script ([b7f82f1](https://github.com/propeller-heads/tycho-indexer/commit/b7f82f1efc385116afc6804107f1b3cde98db15a))
* Base deployment ([246b7cb](https://github.com/propeller-heads/tycho-indexer/commit/246b7cb191dc08faca807212437689efb5b6d6e8))
* bsc executor deployment params ([88aee49](https://github.com/propeller-heads/tycho-indexer/commit/88aee494402c480e27ab31445301e418d065be0a))
* polygon deployment ([8f08f95](https://github.com/propeller-heads/tycho-indexer/commit/8f08f95a0a3f826388966aa21c8bfb7e07e966d1))
* Router V3 Deployment ([#1020](https://github.com/propeller-heads/tycho-indexer/issues/1020)) ([924c511](https://github.com/propeller-heads/tycho-indexer/commit/924c5111de0a6caf6939672f87f04e515286b347))
* **router-v3:** Deploy on Arbitrum ([149610d](https://github.com/propeller-heads/tycho-indexer/commit/149610d44914a3413471f0fc6d0564c670b52040))
* **router-v3:** Deploy on BSC ([15eb8f8](https://github.com/propeller-heads/tycho-indexer/commit/15eb8f8c5e0b69a97ae7d18a18177f4f5df98d34))
* **router-v3:** Deploy on ethereum ([f6d5879](https://github.com/propeller-heads/tycho-indexer/commit/f6d58797c2dd267d83d87212f549a39b4adc7f92))
* **router-v3:** Deploy on Unichain ([e2681a7](https://github.com/propeller-heads/tycho-indexer/commit/e2681a70efa5407e8f77cf07379412a00b1273de))


### Bug Fixes

* **integration-test:** add infinite retries for state synchronizer ([5461461](https://github.com/propeller-heads/tycho-indexer/commit/546146134dba0609f35432ee5b761e9bb7d833ee))
* **integration-test:** add infinite retries for state synchronizer ([#1027](https://github.com/propeller-heads/tycho-indexer/issues/1027)) ([a3ac0ae](https://github.com/propeller-heads/tycho-indexer/commit/a3ac0aecf915022270af7b64e9de2967d421e4ae))
* **integration-test:** increase startup timeout to 1000s for slow extractors ([cb3c1b0](https://github.com/propeller-heads/tycho-indexer/commit/cb3c1b04c46b1f1d733e462c0436308f83801ad0))
* **quickstart:** support router v3 ([81de012](https://github.com/propeller-heads/tycho-indexer/commit/81de01241d79cbfb772093263b34e5ce20ccbb21))

## [0.298.0](https://github.com/propeller-heads/tycho-indexer/compare/0.297.2...0.298.0) (2026-05-21)


### Features

* add PendingBlockProcessor and TxDeltaIndexer infrastructure ([7bd0904](https://github.com/propeller-heads/tycho-indexer/commit/7bd090485baded4f638a8a004ae6aeb516dd0def))
* add PendingBlockProcessor and TxDeltaIndexer infrastructure ([#1029](https://github.com/propeller-heads/tycho-indexer/issues/1029)) ([0734b72](https://github.com/propeller-heads/tycho-indexer/commit/0734b7238056cf715e9fadaf6eab835044b6613d))
* Add Polygon and Arbitrum defaults to integration test ([3d05b68](https://github.com/propeller-heads/tycho-indexer/commit/3d05b6885c4344448b0f8103495f5815214e5ce6))
* Add Polygon and Arbitrum defaults to integration test ([#1035](https://github.com/propeller-heads/tycho-indexer/issues/1035)) ([1ac5df7](https://github.com/propeller-heads/tycho-indexer/commit/1ac5df732995b282d854bd42e853bd491e0923b2))


### Bug Fixes

* address review comments on PendingBlockProcessor ([c09ba67](https://github.com/propeller-heads/tycho-indexer/commit/c09ba67e7fedd60e63865f2d32ddf17b15a8cdb2))

## [0.297.2](https://github.com/propeller-heads/tycho-indexer/compare/0.297.1...0.297.2) (2026-05-21)


### Bug Fixes

* handle codeless Creation deltas and missing contract_code in snapshots ([#1032](https://github.com/propeller-heads/tycho-indexer/issues/1032)) ([adce46b](https://github.com/propeller-heads/tycho-indexer/commit/adce46b88081ce42b0d57f69250a8a854aa662ca))
* **indexer:** set code=Some for Creation deltas with empty bytecode ([a4fafcd](https://github.com/propeller-heads/tycho-indexer/commit/a4fafcd72706d0a6757dd13de59019cc0d29a36d))
* **simulation:** keep change=Creation when patching codeless Creation deltas ([bdd2bef](https://github.com/propeller-heads/tycho-indexer/commit/bdd2bef58313634517aac7b63da4433b92cc9fff))
* **storage:** skip accounts missing contract_code in snapshot instead of erroring ([a3b65f7](https://github.com/propeller-heads/tycho-indexer/commit/a3b65f74fd34dea4fcb4bf28facabaf281b8a115))

## [0.297.1](https://github.com/propeller-heads/tycho-indexer/compare/0.297.0...0.297.1) (2026-05-21)


### Bug Fixes

* **gas-estimation:** Add logic for PROTOCOLS_OPTIMIZABLE_TRANSFER_IN ([d99d891](https://github.com/propeller-heads/tycho-indexer/commit/d99d891c9d8423c1e6664f6341eb2519713cb9fe))
* **gas-estimation:** Add logic for PROTOCOLS_OPTIMIZABLE_TRANSFER_IN ([#1033](https://github.com/propeller-heads/tycho-indexer/issues/1033)) ([0554c73](https://github.com/propeller-heads/tycho-indexer/commit/0554c73f384dc5151ba47539f26aba46b120ff75))
* **gas-estimations:** Fix gas calculation for split swaps ([700450c](https://github.com/propeller-heads/tycho-indexer/commit/700450c395eaad61539c9fdbca87f9c133d359a5))

## [0.297.0](https://github.com/propeller-heads/tycho-indexer/compare/0.296.4...0.297.0) (2026-05-19)


### Features

* **simulation:** add is_partial flag to Update and propagate through decoder ([a22e6f1](https://github.com/propeller-heads/tycho-indexer/commit/a22e6f12f797473a30f2838597ab319904ebe19f))
* **simulation:** add partial blocks flag to Update ([#1021](https://github.com/propeller-heads/tycho-indexer/issues/1021)) ([ad86e76](https://github.com/propeller-heads/tycho-indexer/commit/ad86e76699e0119f9141dbb513da26657aff76d9))


### Bug Fixes

* **gas-estimation:** Make estimate_gas_usage public ([aff6ac6](https://github.com/propeller-heads/tycho-indexer/commit/aff6ac66ba66b06b7ec058e6d4cef5009f5c96ce))
* **gas-estimation:** Make estimate_gas_usage public ([#1028](https://github.com/propeller-heads/tycho-indexer/issues/1028)) ([cb6fe43](https://github.com/propeller-heads/tycho-indexer/commit/cb6fe439fcbd88f03c5048bc6ec9ce8778b73cce))
* **integration-test:** add --disable-execution flag to skip Tenderly swap execution ([24cd3ea](https://github.com/propeller-heads/tycho-indexer/commit/24cd3ea89cd64c911fb3aa2d184699a0746ad505))
* **integration-test:** use chain-specific TVL defaults ([c2f8012](https://github.com/propeller-heads/tycho-indexer/commit/c2f8012d71b01e60015e3cacb04f35533c5720ce))

## [0.296.4](https://github.com/propeller-heads/tycho-indexer/compare/0.296.3...0.296.4) (2026-05-19)


### Bug Fixes

* **univ4:** Address review comments from [#1009](https://github.com/propeller-heads/tycho-indexer/issues/1009) ([d0b627a](https://github.com/propeller-heads/tycho-indexer/commit/d0b627a56132b7df7bf199a1f1841cdf5bd79bfb))
* **univ4:** Address review comments from [#1009](https://github.com/propeller-heads/tycho-indexer/issues/1009) ([#1022](https://github.com/propeller-heads/tycho-indexer/issues/1022)) ([fe6a4f5](https://github.com/propeller-heads/tycho-indexer/commit/fe6a4f5f957db3a61f2a871026bf54095aeda897))

## [0.296.3](https://github.com/propeller-heads/tycho-indexer/compare/0.296.2...0.296.3) (2026-05-18)


### Bug Fixes

* **client:** initialization failure didn't name the failing extractor ([c68f592](https://github.com/propeller-heads/tycho-indexer/commit/c68f592b92a99ddaa0630014e9d97444ae7fc95c))
* **integration-test:** ws retry cooldown exceeded state-sync cooldown ([fe01c0f](https://github.com/propeller-heads/tycho-indexer/commit/fe01c0f9e41d12084ad91da2e78b12054eb1fffc))
* preserve UnknownExtractor through paginated fetch + ws retry cooldown ([#1025](https://github.com/propeller-heads/tycho-indexer/issues/1025)) ([9406bb7](https://github.com/propeller-heads/tycho-indexer/commit/9406bb7db935763bde8ae62aa08d7a2ea5f0e1d9))
* **rpc:** unknown extractor swallowed by Fatal during paginated fetch ([9b5c600](https://github.com/propeller-heads/tycho-indexer/commit/9b5c6002a915dc18dfc8df17ce659fbf5cc790d2))

## [0.296.2](https://github.com/propeller-heads/tycho-indexer/compare/0.296.1...0.296.2) (2026-05-18)


### Bug Fixes

* **rpc:** retry null result DeserError and log RPC failures ([74823d6](https://github.com/propeller-heads/tycho-indexer/commit/74823d693de92b677889942ce662e3b356891767))
* **rpc:** retry null result DeserError and log RPC failures ([#1024](https://github.com/propeller-heads/tycho-indexer/issues/1024)) ([b5a2ce2](https://github.com/propeller-heads/tycho-indexer/commit/b5a2ce26e07443d4a25bfd24792cc36e27a90cf8))

## [0.296.1](https://github.com/propeller-heads/tycho-indexer/compare/0.296.0...0.296.1) (2026-05-18)


### Bug Fixes

* **integration-test:** Handle router fee when computing slippage ([e410366](https://github.com/propeller-heads/tycho-indexer/commit/e4103665ca49e0175c3fbae72cca34b8b04b73c2))
* **integration-test:** Handle router fee when computing slippage ([#1023](https://github.com/propeller-heads/tycho-indexer/issues/1023)) ([0fb1b2a](https://github.com/propeller-heads/tycho-indexer/commit/0fb1b2ab5bfb433aae13ec488d462723c9320996))

## [0.296.0](https://github.com/propeller-heads/tycho-indexer/compare/0.295.0...0.296.0) (2026-05-18)


### Features

* **tycho-client:** add Page<T> wrapper and params structs for paginated RPCClient methods ([8e28e9c](https://github.com/propeller-heads/tycho-indexer/commit/8e28e9c3cab25ab76dcb853eeca4388e6188a452))
* **tycho-client:** add serializable dto wrappers for feed pipeline types ([c3e9bca](https://github.com/propeller-heads/tycho-indexer/commit/c3e9bca1f3748a61dcbca87da1aad834166e2ce7))
* **tycho-client:** replace dto types with model types in public API ([#999](https://github.com/propeller-heads/tycho-indexer/issues/999)) ([2d37a17](https://github.com/propeller-heads/tycho-indexer/commit/2d37a17bb30948c0ea7fcab80c057589569d6862))


### Bug Fixes

* address post-review CI failures ([4b0b769](https://github.com/propeller-heads/tycho-indexer/commit/4b0b769723060ed5a55dac2fd38ea9cbd51da5a0))
* resolve ws.rs import collision and apply nightly fmt ([2fed1e3](https://github.com/propeller-heads/tycho-indexer/commit/2fed1e3d1da44ab0375189cd49b95e397ad7f867))
* **tycho-simulation:** move impl blocks before test module ([0cd39ed](https://github.com/propeller-heads/tycho-indexer/commit/0cd39ed85833a8f6fbd2e9e8207ee49659a7f7e0))
* **tycho-simulation:** restore uniswap v3/v4 tests using ComponentWithStateDto ([cd94e85](https://github.com/propeller-heads/tycho-indexer/commit/cd94e8545a72e3be2ddc7163c7b0b2d7bb0ab6fc))
* use infallible into() and fix ws test DummyDelta type ([8becda7](https://github.com/propeller-heads/tycho-indexer/commit/8becda7a55563408846fe67d282f2f04943ae3ea))

## [0.295.0](https://github.com/propeller-heads/tycho-indexer/compare/0.294.0...0.295.0) (2026-05-18)


### Features

* add SwapEncoderRegistry::new_with_defaults and update docs ([edfffa8](https://github.com/propeller-heads/tycho-indexer/commit/edfffa8f1730193fe4f6073e09e86c525f7700cc))
* **encoding:** add ClientFeeParams struct with into_abi_params conversion ([e02e368](https://github.com/propeller-heads/tycho-indexer/commit/e02e3685918f7d5e74bcd24bca174fab34388b4f))
* **tycho-executor:** extend interface for convenience ([#1001](https://github.com/propeller-heads/tycho-indexer/issues/1001)) ([5b562d1](https://github.com/propeller-heads/tycho-indexer/commit/5b562d1e0895fcfa02778ca70add8c83c8e65a75))

## [0.294.0](https://github.com/propeller-heads/tycho-indexer/compare/0.293.0...0.294.0) (2026-05-18)


### Features

* **gas-estimations:** Add router overhead gas ([e1e7320](https://github.com/propeller-heads/tycho-indexer/commit/e1e7320c40463bb7eca2d1e400e6b8e5d0fa79d8))
* **gas-estimations:** Add router overhead gas ([#1019](https://github.com/propeller-heads/tycho-indexer/issues/1019)) ([c8f7a7c](https://github.com/propeller-heads/tycho-indexer/commit/c8f7a7c1f900e6c956c04141ad8269795f4f8e1d))

## [0.293.0](https://github.com/propeller-heads/tycho-indexer/compare/0.292.0...0.293.0) (2026-05-15)


### Features

* (WIP) enable sequential unlocked USV4 swaps ([079ebf2](https://github.com/propeller-heads/tycho-indexer/commit/079ebf2a1674a52143bd52203b4f074290a2ba1b))
* **UniV4 execution:** Allow swap when already unlocked ([5add52a](https://github.com/propeller-heads/tycho-indexer/commit/5add52ae49ced60a3d19183f5cc74e386a7cdfbb))
* **UniV4 execution:** Allow swap when already unlocked ([#1009](https://github.com/propeller-heads/tycho-indexer/issues/1009)) ([339d1f4](https://github.com/propeller-heads/tycho-indexer/commit/339d1f42df1ae3857116e46b3784d0e277eebde8))


### Bug Fixes

* **UniV4:** Decode user_data as typed JSON struct ([be0ab7e](https://github.com/propeller-heads/tycho-indexer/commit/be0ab7e8bb528fea663e27e04d2120f6e112f7e7))
* **univ4:** Fixes after merge with main ([47bf018](https://github.com/propeller-heads/tycho-indexer/commit/47bf018054b7eb26fe423a2ccb106c6640cfd018))

## [0.292.0](https://github.com/propeller-heads/tycho-indexer/compare/0.291.4...0.292.0) (2026-05-15)


### Features

* add BSC default URL configuration in get_default_url function ([87b09cb](https://github.com/propeller-heads/tycho-indexer/commit/87b09cb34b984e86d72ad0e7d8742d39410a0e9e))
* add BSC stream config for examples and integration tests ([e9e7a3c](https://github.com/propeller-heads/tycho-indexer/commit/e9e7a3ce2264720758b6dc34b3a18f7fd9a68bff))
* add BSC stream config for examples and integration tests ([#1016](https://github.com/propeller-heads/tycho-indexer/issues/1016)) ([95b9ef2](https://github.com/propeller-heads/tycho-indexer/commit/95b9ef2bdae4a78085a950be16fdd36585421160))

## [0.291.4](https://github.com/propeller-heads/tycho-indexer/compare/0.291.3...0.291.4) (2026-05-15)


### Bug Fixes

* **integration-test:** improve integration test stability and protocol state metrics ([#1017](https://github.com/propeller-heads/tycho-indexer/issues/1017)) ([fbe58b1](https://github.com/propeller-heads/tycho-indexer/commit/fbe58b12036d4e1003adfb4956c86144fa40572a))
* **integration:** emit sync state 7 (Skipped) when RPC block is ahead of update block ([40fe540](https://github.com/propeller-heads/tycho-indexer/commit/40fe540ae81ef8f1101889dbf275bbd4805594ff))
* **integration:** set infinite WebSocket reconnect retries on protocol stream ([8d8d5b9](https://github.com/propeller-heads/tycho-indexer/commit/8d8d5b96413beaaa90020325291fbf1aed15b70a))

## [0.291.3](https://github.com/propeller-heads/tycho-indexer/compare/0.291.2...0.291.3) (2026-05-14)


### Bug Fixes

* **router v3:** Account for final transfer in slippage check ([0476e7f](https://github.com/propeller-heads/tycho-indexer/commit/0476e7f255a54c208d99f46e68df466de6337d00))
* **router v3:** Account for final transfer in slippage check ([#1015](https://github.com/propeller-heads/tycho-indexer/issues/1015)) ([2b4bc93](https://github.com/propeller-heads/tycho-indexer/commit/2b4bc938a76f92a5f2514aa8eaaba514dda1045b))

## [0.291.2](https://github.com/propeller-heads/tycho-indexer/compare/0.291.1...0.291.2) (2026-05-14)


### Bug Fixes

* **router v3:** Vault deposits for fee tokens ([d9efb9d](https://github.com/propeller-heads/tycho-indexer/commit/d9efb9da17aaa0fb22fd1deeb0caf01f140e7c5f))
* **router v3:** Vault deposits for fee tokens ([#1014](https://github.com/propeller-heads/tycho-indexer/issues/1014)) ([b5b7873](https://github.com/propeller-heads/tycho-indexer/commit/b5b7873d203a8a342ea9c62b3d8010a39ccc942b))

## [0.291.1](https://github.com/propeller-heads/tycho-indexer/compare/0.291.0...0.291.1) (2026-05-13)


### Bug Fixes

* **deps:** upgrade diesel to 2.3.9 to resolve RUSTSEC-2026-0136 and RUSTSEC-2026-0137 ([a280cb5](https://github.com/propeller-heads/tycho-indexer/commit/a280cb5dbbb45d21e8c6c12373f2b94b062efe62))
* **deps:** upgrade diesel to 2.3.9 to resolve RUSTSEC-2026-0136 and RUSTSEC-2026-0137 ([#1012](https://github.com/propeller-heads/tycho-indexer/issues/1012)) ([72e75fc](https://github.com/propeller-heads/tycho-indexer/commit/72e75fcf5ab3b1690b8c05b866228071d7c337f1))

## [0.291.0](https://github.com/propeller-heads/tycho-indexer/compare/0.290.0...0.291.0) (2026-05-13)


### Features

* tune protocol gas estimates based on tenderly traces ([8f649db](https://github.com/propeller-heads/tycho-indexer/commit/8f649db02a5cd047065ac9bf6b66af30b2722ff6))


### Bug Fixes

* calibrate protocol specific gas costs ([#977](https://github.com/propeller-heads/tycho-indexer/issues/977)) ([f9c7c4f](https://github.com/propeller-heads/tycho-indexer/commit/f9c7c4fdd90064d28846c9013f57acb40eecce74))

## [0.290.0](https://github.com/propeller-heads/tycho-indexer/compare/0.289.2...0.290.0) (2026-05-13)


### Features

* **common:** Add chain-aware TVL default thresholds ([3efe875](https://github.com/propeller-heads/tycho-indexer/commit/3efe87569cdab2639899e7e2a7f80de6ed938e2f))
* **common:** Add chain-aware TVL default thresholds ([#1008](https://github.com/propeller-heads/tycho-indexer/issues/1008)) ([f956e3f](https://github.com/propeller-heads/tycho-indexer/commit/f956e3fd0c55058ba1022a8c776fa64cf389999b))


### Performance Improvements

* Check for cli TVL only if needed ([7987192](https://github.com/propeller-heads/tycho-indexer/commit/79871925d38a22566ae7a04dca83b2133f1206e5))

## [0.289.2](https://github.com/propeller-heads/tycho-indexer/compare/0.289.1...0.289.2) (2026-05-13)

## [0.289.1](https://github.com/propeller-heads/tycho-indexer/compare/0.289.0...0.289.1) (2026-05-12)


### Bug Fixes

* **tycho-execution:** add missing alloy sol-types dependency feature ([f121a91](https://github.com/propeller-heads/tycho-indexer/commit/f121a91af9ee120a353b84a08880d9ce34f79833))

## [0.289.0](https://github.com/propeller-heads/tycho-indexer/compare/0.288.3...0.289.0) (2026-05-11)


### Features

* **router v3:** use native ETH marker instead of address(0) ([6395eda](https://github.com/propeller-heads/tycho-indexer/commit/6395eda1eeb14b9ad41c9afd49a234a67ae74012))
* **router v3:** use native ETH marker instead of address(0) ([#984](https://github.com/propeller-heads/tycho-indexer/issues/984)) ([db076f6](https://github.com/propeller-heads/tycho-indexer/commit/db076f6d0c5173f2045efea68f33f6ad0266441c))


### Bug Fixes

* Helper method to fix slither's cyclomatic-complexity warning ([365a09b](https://github.com/propeller-heads/tycho-indexer/commit/365a09b55698989a1939d7925b419274592f3755))
* **maximodel:** Native sell address for FluidV1 ([62b2a53](https://github.com/propeller-heads/tycho-indexer/commit/62b2a53c9c695f4b62a0d97a209d12986817c43c))

## [0.288.3](https://github.com/propeller-heads/tycho-indexer/compare/0.288.2...0.288.3) (2026-05-11)


### Bug Fixes

* **Dispatcher:** Handle delegatecall errors nicely ([46ab64f](https://github.com/propeller-heads/tycho-indexer/commit/46ab64ffe85d9d517016ac613926a2f5f6ee9b7a))
* **Dispatcher:** Use regular calls instead of static calls ([15c2a0c](https://github.com/propeller-heads/tycho-indexer/commit/15c2a0c571772f1cf12f780cb8be2a370c41791a))
* **Dispatcher:** Use regular calls instead of static calls + Handle delegatecall errors nicely  ([#1004](https://github.com/propeller-heads/tycho-indexer/issues/1004)) ([ce9d535](https://github.com/propeller-heads/tycho-indexer/commit/ce9d53508a89ff271eadec38be7fff390d9479cb))

## [0.288.2](https://github.com/propeller-heads/tycho-indexer/compare/0.288.1...0.288.2) (2026-05-11)


### Bug Fixes

* **integration-test:** add staleness watchdog for protocol sync metrics ([988ee88](https://github.com/propeller-heads/tycho-indexer/commit/988ee88aac8877b6f7f9447f8464d92b87fd5279))
* **integration-test:** add staleness watchdog for protocol sync metrics ([#978](https://github.com/propeller-heads/tycho-indexer/issues/978)) ([e74b576](https://github.com/propeller-heads/tycho-indexer/commit/e74b576972c18e401345c890408bb5da6594945f))

## [0.288.1](https://github.com/propeller-heads/tycho-indexer/compare/0.288.0...0.288.1) (2026-05-08)


### Bug Fixes

* update CI workflow and Dockerfile for improved profiling ([e02d13f](https://github.com/propeller-heads/tycho-indexer/commit/e02d13f7854e395d66ee6a0cc4af8957762c39b1))
* update CI workflow and Dockerfile for improved profiling ([#1002](https://github.com/propeller-heads/tycho-indexer/issues/1002)) ([ca6a961](https://github.com/propeller-heads/tycho-indexer/commit/ca6a9613f11a19f10520dcfe871a807835550a10))

## [0.288.0](https://github.com/propeller-heads/tycho-indexer/compare/0.287.0...0.288.0) (2026-05-08)


### Features

* **indexer:** add access control to heap profiling endpoint ([26a2f05](https://github.com/propeller-heads/tycho-indexer/commit/26a2f05dbf79d325cafb7088692b9f9ca5fa8c74))
* **indexer:** add jemalloc memory profiling support ([7f77178](https://github.com/propeller-heads/tycho-indexer/commit/7f77178f1c218bfc71629043b8a1730cb01d7088))
* **indexer:** make jemalloc default and add flexible CI build options ([93e691a](https://github.com/propeller-heads/tycho-indexer/commit/93e691aae3d593e5dd7077398939fb9bb8b12751))
* **indexer:** use jemalloc and add memory profiling tools ([#994](https://github.com/propeller-heads/tycho-indexer/issues/994)) ([13d3ac1](https://github.com/propeller-heads/tycho-indexer/commit/13d3ac10f944ee8e5e0691215afc406baa953002))


### Bug Fixes

* **indexer:** enable pprof pre-symbolization for cross-platform profiling ([a2a122b](https://github.com/propeller-heads/tycho-indexer/commit/a2a122be17c1d6df0271997cb451bef3e0928c87))

## [0.287.0](https://github.com/propeller-heads/tycho-indexer/compare/0.286.0...0.287.0) (2026-05-07)


### Features

* add signed error ratio ([1c9980b](https://github.com/propeller-heads/tycho-indexer/commit/1c9980b098da47f5ae5e831ce5749c82c7030407))
* add signed gas_error_ratio metric histogram for integration tests ([#995](https://github.com/propeller-heads/tycho-indexer/issues/995)) ([5a18b0b](https://github.com/propeller-heads/tycho-indexer/commit/5a18b0bc17a1197687d6db5aec0fec56850d715c))

## [0.286.0](https://github.com/propeller-heads/tycho-indexer/compare/0.285.4...0.286.0) (2026-05-07)


### Features

* **router v3:** Timelock FeeCalculator ([0091337](https://github.com/propeller-heads/tycho-indexer/commit/00913377dd3a53f4951307d625027ca32c4143ac))
* **router v3:** Timelock FeeCalculator ([#986](https://github.com/propeller-heads/tycho-indexer/issues/986)) ([62ccdcc](https://github.com/propeller-heads/tycho-indexer/commit/62ccdccc77b79b1f61516553835d6d7d0919507a))

## [0.285.4](https://github.com/propeller-heads/tycho-indexer/compare/0.285.3...0.285.4) (2026-05-07)


### Bug Fixes

* **encoding:** Estimate gas properly for grouped swaps ([1e31ca2](https://github.com/propeller-heads/tycho-indexer/commit/1e31ca2992bcecae07baf6357bd9a8c111e75fcb))
* **encoding:** Estimate gas properly for grouped swaps ([#993](https://github.com/propeller-heads/tycho-indexer/issues/993)) ([837c2b3](https://github.com/propeller-heads/tycho-indexer/commit/837c2b3adf6dc3371a076729c473c935a0690343))

## [0.285.3](https://github.com/propeller-heads/tycho-indexer/compare/0.285.2...0.285.3) (2026-05-06)


### Bug Fixes

* Move input token gas logic from integration test to execution ([fa48863](https://github.com/propeller-heads/tycho-indexer/commit/fa48863bb0022b9096d9481aa3629c1b0ec4e9ff))
* Move input token gas logic from integration test to execution ([#991](https://github.com/propeller-heads/tycho-indexer/issues/991)) ([e1bfc76](https://github.com/propeller-heads/tycho-indexer/commit/e1bfc7638a4999184a7a62874ceb5d3725bcf80f))

## [0.285.2](https://github.com/propeller-heads/tycho-indexer/compare/0.285.1...0.285.2) (2026-05-06)


### Bug Fixes

* ensure_chains seeds token prices for pre-existing chains ([6cbd656](https://github.com/propeller-heads/tycho-indexer/commit/6cbd6561ebfbadb92be1c53a49a3b3d0f2082a43))
* ensure_chains seeds token prices for pre-existing chains ([#992](https://github.com/propeller-heads/tycho-indexer/issues/992)) ([f31287b](https://github.com/propeller-heads/tycho-indexer/commit/f31287b1c266e935f837f9eecbb58c4ef74e4895))

## [0.285.1](https://github.com/propeller-heads/tycho-indexer/compare/0.285.0...0.285.1) (2026-05-06)

## [0.285.0](https://github.com/propeller-heads/tycho-indexer/compare/0.284.0...0.285.0) (2026-05-06)


### Features

* add seed_native_token_prices to MockGateway ([43e5d0c](https://github.com/propeller-heads/tycho-indexer/commit/43e5d0c00b5961262deea7ec6eddae101b206cbf))
* add seed_native_token_prices to ProtocolGateway trait ([a8635f2](https://github.com/propeller-heads/tycho-indexer/commit/a8635f25250e8c65b4153232ee6f23117e337616))
* call seed_native_token_prices at indexer startup ([77c5f28](https://github.com/propeller-heads/tycho-indexer/commit/77c5f28908edfb02b96d00367eb640f79f16ceb2))
* **encoding:** Add gas usage attributes ([2198bfc](https://github.com/propeller-heads/tycho-indexer/commit/2198bfc7f31dd1242f3f5fc649dbd3ee331d6ceb))
* **encoding:** Add gas usage attributes  ([#983](https://github.com/propeller-heads/tycho-indexer/issues/983)) ([74683e7](https://github.com/propeller-heads/tycho-indexer/commit/74683e739770b6f7980b654659cd76ff71d04187))
* implement seed_native_token_prices on CachedGateway and DirectGateway ([9be3ee1](https://github.com/propeller-heads/tycho-indexer/commit/9be3ee1b0174c5fd53805a88cb518da1acb43ec6))
* implement seed_native_token_prices on PostgresGateway ([176685f](https://github.com/propeller-heads/tycho-indexer/commit/176685f63c3c631e000e5179c87f40dbde930a2d))
* seed native token prices at indexer startup ([#990](https://github.com/propeller-heads/tycho-indexer/issues/990)) ([f527417](https://github.com/propeller-heads/tycho-indexer/commit/f527417b4d1927586c2036387f51ec3552af89a3))


### Bug Fixes

* address PR feedback and fix DB test setup ([ad6614a](https://github.com/propeller-heads/tycho-indexer/commit/ad6614a2ed3c39c182cd60c5d91b4b08a8e49c29))
* **encoding:** Rename (estimated_)gas_usage -> estimated_gas ([7660e1b](https://github.com/propeller-heads/tycho-indexer/commit/7660e1bbec2283446a1493d947d4867e5a00b3ee))
* **quickstart:** Use GetAmountOutResult in get_best_swap ([c2986ce](https://github.com/propeller-heads/tycho-indexer/commit/c2986ce7dc861a06797a671f41dbffbe64183c01))


### Reverts

* Revert "feat: Change Swap token_in/token_out from Token to Bytes (#89)" ([04d30c7](https://github.com/propeller-heads/tycho-indexer/commit/04d30c7648b173ae3b305643f42537e63035bd7d)), closes [#89](https://github.com/propeller-heads/tycho-indexer/issues/89) [#89](https://github.com/propeller-heads/tycho-indexer/issues/89) [post-#89](https://github.com/propeller-heads/post-/issues/89)

## [0.284.0](https://github.com/propeller-heads/tycho-indexer/compare/0.283.1...0.284.0) (2026-05-06)


### Features

* add liquidityparty to integration test ([dc99f9e](https://github.com/propeller-heads/tycho-indexer/commit/dc99f9ef0ce8cc75a8c4fa234019e482a8407dff))
* add liquidityparty to integration test ([#974](https://github.com/propeller-heads/tycho-indexer/issues/974)) ([bca8a62](https://github.com/propeller-heads/tycho-indexer/commit/bca8a62663e36d8503b1292971ec21ddc5ee375a))

## [0.283.1](https://github.com/propeller-heads/tycho-indexer/compare/0.283.0...0.283.1) (2026-05-06)


### Bug Fixes

* update v3-style swap tick after partial price move ([f365636](https://github.com/propeller-heads/tycho-indexer/commit/f365636ab8027b98ab998da9fd6003b81f0459de))
* update v3-style swap tick after partial price move ([#971](https://github.com/propeller-heads/tycho-indexer/issues/971)) ([8b902c1](https://github.com/propeller-heads/tycho-indexer/commit/8b902c124492d820e51cd833411bc1904970cc0f))

## [0.283.0](https://github.com/propeller-heads/tycho-indexer/compare/0.282.0...0.283.0) (2026-05-05)


### Features

* **router v3 model:** Consider wasted router funds ([725c59f](https://github.com/propeller-heads/tycho-indexer/commit/725c59f6037a9498a80679ac80fbc9dab9807e41))
* **router v3 model:** Consider wasted router funds ([#970](https://github.com/propeller-heads/tycho-indexer/issues/970)) ([643e7f8](https://github.com/propeller-heads/tycho-indexer/commit/643e7f8903beaf77c49d39e27a7ae89692a326ad))

## [0.282.0](https://github.com/propeller-heads/tycho-indexer/compare/0.281.1...0.282.0) (2026-05-05)


### Features

* **integration test:** Consider input token gas ([42c2ef9](https://github.com/propeller-heads/tycho-indexer/commit/42c2ef991b9e61f6c65fd12d7d7a060179343494))
* **integration test:** Consider input token gas ([#975](https://github.com/propeller-heads/tycho-indexer/issues/975)) ([849ec05](https://github.com/propeller-heads/tycho-indexer/commit/849ec0525ea847d494941c0af135f8b1bb68bac0))

## [0.281.1](https://github.com/propeller-heads/tycho-indexer/compare/0.281.0...0.281.1) (2026-05-05)


### Bug Fixes

* liquidity party protocol name ([cd0680b](https://github.com/propeller-heads/tycho-indexer/commit/cd0680b29935ae36df087384a501fb4551d0ea69))
* liquidity party protocol name ([#980](https://github.com/propeller-heads/tycho-indexer/issues/980)) ([163b772](https://github.com/propeller-heads/tycho-indexer/commit/163b772120b9e82ddb80d1880d122a19ccb2866e))

## [0.281.0](https://github.com/propeller-heads/tycho-indexer/compare/0.280.1...0.281.0) (2026-05-05)


### Features

* **config:** add liquidityparty address to executor_addresses.json ([230a6fa](https://github.com/propeller-heads/tycho-indexer/commit/230a6faa8e5e1c2c7f63f5d8c052bee4ad7b846f))
* **config:** add liquidityparty address to executor_addresses.json ([#979](https://github.com/propeller-heads/tycho-indexer/issues/979)) ([33dae2c](https://github.com/propeller-heads/tycho-indexer/commit/33dae2c2f4ad36d39b7c50449639381846e17a95))

## [0.280.1](https://github.com/propeller-heads/tycho-indexer/compare/0.280.0...0.280.1) (2026-05-05)


### Bug Fixes

* **client:** address review feedback on ws-connections fixes ([c7677b9](https://github.com/propeller-heads/tycho-indexer/commit/c7677b9943ec7f37413e3cf3cbaf2e0dae3319a7))
* **client:** handle stale snapshot blocks during initialization ([31d0d0e](https://github.com/propeller-heads/tycho-indexer/commit/31d0d0e52a870f1490262d4b02741a223cb571ec))
* **client:** improve rate limit and WS close logging ([f75b366](https://github.com/propeller-heads/tycho-indexer/commit/f75b3666e54e0dcc7f0073f42c2eee83325d92bc))
* **client:** keep main loop alive when all synchronizers are temporarily stale ([9dfd288](https://github.com/propeller-heads/tycho-indexer/commit/9dfd288f282913ed7fa9f662dd9cd35e19625653))
* **client:** skip unrecognised extractors instead of crashing on init ([a7beec6](https://github.com/propeller-heads/tycho-indexer/commit/a7beec676a33e1dcc2201a2230fe8bea2d7bf420))
* **deltas:** add timeouts to subscribe/unsubscribe confirmation waits ([0291430](https://github.com/propeller-heads/tycho-indexer/commit/0291430ef17b4d8e83b00f1a896134c0d7f52d08))
* **deltas:** close TOCTOU race in ensure_connection using Notify::enable ([8d58128](https://github.com/propeller-heads/tycho-indexer/commit/8d58128aedeeefe7772f86d4f032011026180174))
* **deltas:** detect stalled TCP connections with a 60s WS idle timeout ([f898479](https://github.com/propeller-heads/tycho-indexer/commit/f89847922a06bbb1553b9a3256d17db6549e2aca))
* reduce client timeout time ([034d103](https://github.com/propeller-heads/tycho-indexer/commit/034d10372617d08f226ec72065ed8732009ae2fe))
* **synchronizer:** reset retry count after a successful synchronization run ([b78f4b0](https://github.com/propeller-heads/tycho-indexer/commit/b78f4b0ff99feaaf9be6733311f1998eff680bf7))
* **tycho-client:** improve WS connection handling ([#967](https://github.com/propeller-heads/tycho-indexer/issues/967)) ([56757e8](https://github.com/propeller-heads/tycho-indexer/commit/56757e826dc55511aae6eb866e64396d9c705e28))

## [0.280.0](https://github.com/propeller-heads/tycho-indexer/compare/0.279.0...0.280.0) (2026-05-01)


### Features

* add build-time environment diagnostics ([8dd7604](https://github.com/propeller-heads/tycho-indexer/commit/8dd7604f93aa7752d2edd6535d144c9520d73dca))
* **router v3 model:** Add missing executors ([1c4dfa4](https://github.com/propeller-heads/tycho-indexer/commit/1c4dfa42176fe552850af5bcdae50284c62dd6a3))
* **router v3 model:** Add missing executors ([#969](https://github.com/propeller-heads/tycho-indexer/issues/969)) ([0894632](https://github.com/propeller-heads/tycho-indexer/commit/08946320a41f5aedb31ffe95b575792488edaacd))


### Reverts

* remove build-time feature detection script ([892425f](https://github.com/propeller-heads/tycho-indexer/commit/892425f3f6b3c1ead3f940206f2e68f21c159f8f))
* remove build-time protocol feature flags ([f897dd3](https://github.com/propeller-heads/tycho-indexer/commit/f897dd304cb1aa1ccab52047c101dea71e2d4ddc))

## [0.279.0](https://github.com/propeller-heads/tycho-indexer/compare/0.278.5...0.279.0) (2026-04-30)


### Features

* add gas_error_ratio histogram metric for integration tests ([a19e2ac](https://github.com/propeller-heads/tycho-indexer/commit/a19e2ace28b8f5b5db873a4497e106527e10fe18))
* add gas_error_ratio metric histogram for integration tests ([#968](https://github.com/propeller-heads/tycho-indexer/issues/968)) ([e89e9a8](https://github.com/propeller-heads/tycho-indexer/commit/e89e9a82279d493b67367627f0b8545bd7cef837))
* wire gas_error_ratio metric emission at execution result callsite ([fa06b51](https://github.com/propeller-heads/tycho-indexer/commit/fa06b51e76bc4b1bebdc6e9b0779a065e45e5890))


### Bug Fixes

* add missing field ([e384d5d](https://github.com/propeller-heads/tycho-indexer/commit/e384d5dfb9dd9a8d3227e9b2d7537ed91ea90c92))

## [0.278.5](https://github.com/propeller-heads/tycho-indexer/compare/0.278.4...0.278.5) (2026-04-30)

## [0.278.4](https://github.com/propeller-heads/tycho-indexer/compare/0.278.3...0.278.4) (2026-04-30)


### Bug Fixes

* **RouterV3 model:** Curve executor token decoding ([#964](https://github.com/propeller-heads/tycho-indexer/issues/964)) ([243fef1](https://github.com/propeller-heads/tycho-indexer/commit/243fef173596c6b2a11a8385f67e18a01a76e797))
* **RouterV3 model:** Fix curve executor decoding ([2a21bee](https://github.com/propeller-heads/tycho-indexer/commit/2a21bee2064a31f52965bf9fbe078968b8041f16))

## [0.278.3](https://github.com/propeller-heads/tycho-indexer/compare/0.278.2...0.278.3) (2026-04-30)


### Bug Fixes

* **indexer:** DCI cache unbounded growth from retry params ([#962](https://github.com/propeller-heads/tycho-indexer/issues/962)) ([71fe607](https://github.com/propeller-heads/tycho-indexer/commit/71fe6079bed7a83eb093ca0a7a339d3bd2937494))
* **indexer:** read retry count across all cache layers before incrementing ([28e01bd](https://github.com/propeller-heads/tycho-indexer/commit/28e01bd8702f2850442ce757d3df5b7899b536af))
* **indexer:** stop re-broadcasting retry params into DCI cache ([fccb715](https://github.com/propeller-heads/tycho-indexer/commit/fccb715ec02ee9fc1620a27b07334c7ee0d372b7))

## [0.278.2](https://github.com/propeller-heads/tycho-indexer/compare/0.278.1...0.278.2) (2026-04-30)


### Bug Fixes

* handle short byte slices in ResponseAccount B256 conversion ([f85e888](https://github.com/propeller-heads/tycho-indexer/commit/f85e88805857055c72cd9ae8ce1e61434f925c89))
* handle short byte slices in ResponseAccount B256 conversion ([#957](https://github.com/propeller-heads/tycho-indexer/issues/957)) ([42467af](https://github.com/propeller-heads/tycho-indexer/commit/42467afab8b1eb7195a8e6fd30ff19a65d110082))
* remove dead tx fields from simulation ResponseAccount, use TryFrom ([e4df7ad](https://github.com/propeller-heads/tycho-indexer/commit/e4df7adece2b0972b52db71d4bb64517ddeb307d))

## [0.278.1](https://github.com/propeller-heads/tycho-indexer/compare/0.278.0...0.278.1) (2026-04-30)

## [0.278.0](https://github.com/propeller-heads/tycho-indexer/compare/0.277.0...0.278.0) (2026-04-30)


### Features

* add RPC for forge test ([c65b5ab](https://github.com/propeller-heads/tycho-indexer/commit/c65b5ab7db4c9e8e012c4c6c5ecdd238707fb617))
* add RPC for forge test ([#960](https://github.com/propeller-heads/tycho-indexer/issues/960)) ([b22a00d](https://github.com/propeller-heads/tycho-indexer/commit/b22a00d3dd90003f132926d8f219a9b890dd0abe))

## [0.277.0](https://github.com/propeller-heads/tycho-indexer/compare/0.276.0...0.277.0) (2026-04-29)


### Features

* add Router V3 model ([#961](https://github.com/propeller-heads/tycho-indexer/issues/961)) ([b5f6d8c](https://github.com/propeller-heads/tycho-indexer/commit/b5f6d8cf40f1d739c69e0b4eaa766a63bf0e8223))

## [0.276.0](https://github.com/propeller-heads/tycho-indexer/compare/0.275.1...0.276.0) (2026-04-28)


### Features

* **indexer:** add granular DCI cache metrics ([e859679](https://github.com/propeller-heads/tycho-indexer/commit/e859679e38dde992a07b6543bfe98fec89ddc1c7))
* **indexer:** add granular DCI cache metrics ([#953](https://github.com/propeller-heads/tycho-indexer/issues/953)) ([c0886ad](https://github.com/propeller-heads/tycho-indexer/commit/c0886ad0ac4b50e7fdb7fa417b4788ff4310d1a0))

## [0.275.1](https://github.com/propeller-heads/tycho-indexer/compare/0.275.0...0.275.1) (2026-04-28)


### Bug Fixes

* **integration test:** update validation to handle partial blocks ([#955](https://github.com/propeller-heads/tycho-indexer/issues/955)) ([5ca66da](https://github.com/propeller-heads/tycho-indexer/commit/5ca66da175e69cfed2a4bdf108b15bf494e2f91c))
* **integration-test:** use pending block ID for validation in partial blocks mode ([e217f40](https://github.com/propeller-heads/tycho-indexer/commit/e217f400440de0fb5680565c5f4259b39171828c))

## [0.275.0](https://github.com/propeller-heads/tycho-indexer/compare/0.274.1...0.275.0) (2026-04-27)


### Features

* add Serialize/Deserialize to Update struct ([a7c3859](https://github.com/propeller-heads/tycho-indexer/commit/a7c3859040f47c5971a7e3fb6220467d09cf009c))
* **simulation:** add Serialize/Deserialize to Update struct ([#954](https://github.com/propeller-heads/tycho-indexer/issues/954)) ([a6ca0b7](https://github.com/propeller-heads/tycho-indexer/commit/a6ca0b7b87df86dc2a48f513b572bba9ab63bb29))


### Bug Fixes

* address PR review comments ([a61c7ed](https://github.com/propeller-heads/tycho-indexer/commit/a61c7ed6fa047e1038001d60b0150f3a6c5fa51f))
* address review feedback for Update serde support ([a00578a](https://github.com/propeller-heads/tycho-indexer/commit/a00578a40b567c81058b99bbc4e202b1977b5db3))

## [0.274.1](https://github.com/propeller-heads/tycho-indexer/compare/0.274.0...0.274.1) (2026-04-27)


### Bug Fixes

* **integration-test:** fix flashblock execution simulations ([#948](https://github.com/propeller-heads/tycho-indexer/issues/948)) ([18775c3](https://github.com/propeller-heads/tycho-indexer/commit/18775c30a4ff46834cee65ac62ace3d982090649))
* **integration-test:** fix flashblock simulation support ([a3dcc8b](https://github.com/propeller-heads/tycho-indexer/commit/a3dcc8bceedbc2e71600e8376214e0e10ef190bc))
* **integration-test:** record latency for stale blocks and use signed values ([b7a6aac](https://github.com/propeller-heads/tycho-indexer/commit/b7a6aacdbf461e3c8bd0ede440a4ed0bf621b296))

## [0.274.0](https://github.com/propeller-heads/tycho-indexer/compare/0.273.0...0.274.0) (2026-04-27)


### Features

* **tracing:** upgrade opentelemetry stack and add per-layer OTLP filtering ([ea2b191](https://github.com/propeller-heads/tycho-indexer/commit/ea2b191b06ab0b730638f343afd0be1db8a4c1d1))
* **tracing:** upgrade opentelemetry stack and add per-layer OTLP filtering ([#952](https://github.com/propeller-heads/tycho-indexer/issues/952)) ([7547074](https://github.com/propeller-heads/tycho-indexer/commit/754707469e19065a2692586354ce5ff941c4bffc))

## [0.273.0](https://github.com/propeller-heads/tycho-indexer/compare/0.272.0...0.273.0) (2026-04-27)


### Features

* add limit on number of tries while searching token slots ([77f7dea](https://github.com/propeller-heads/tycho-indexer/commit/77f7deadb1c139260aae4decade9f97180c0ce91))
* add limit on number of tries while searching token slots ([#946](https://github.com/propeller-heads/tycho-indexer/issues/946)) ([4e88cfa](https://github.com/propeller-heads/tycho-indexer/commit/4e88cfa7bf77479e936b790c0074000a738682be))
* add tests for sort_slots_by_priority ([50cabfc](https://github.com/propeller-heads/tycho-indexer/commit/50cabfc42aecf8256cf806b37070f10c7a2536e3))


### Bug Fixes

* reduce the amount of slots to test instead of retries ([2277893](https://github.com/propeller-heads/tycho-indexer/commit/2277893f6a275694aa1c43a51f1224492c11c1e4))

## [0.272.0](https://github.com/propeller-heads/tycho-indexer/compare/0.271.0...0.272.0) (2026-04-27)


### Features

* minor adjustments to `tycho-ethereum` ([#818](https://github.com/propeller-heads/tycho-indexer/issues/818)) ([6353f69](https://github.com/propeller-heads/tycho-indexer/commit/6353f6910d3637a5010f7e6bd53402cc1003ed71))
* **rpc:** add `simulate_txs_with_trace` method with state overrides and batch tracing ([0552d31](https://github.com/propeller-heads/tycho-indexer/commit/0552d312e20bedc364e7c29f19dc15634fe8374b))
* **rpc:** handle non-retryable "execution reverted" EVM error in retry logic ([5eefdda](https://github.com/propeller-heads/tycho-indexer/commit/5eefddad51f9685a1d22a4c8ab4ea11a36689597))

## [0.271.0](https://github.com/propeller-heads/tycho-indexer/compare/0.270.0...0.271.0) (2026-04-24)


### Features

* cowamm substreams ([4a3c362](https://github.com/propeller-heads/tycho-indexer/commit/4a3c3627b68e15768a8644649894a203bd754610))
* cowamm substreams ([#939](https://github.com/propeller-heads/tycho-indexer/issues/939)) ([98b6d61](https://github.com/propeller-heads/tycho-indexer/commit/98b6d61f51770061586085eb4e7ca85528511a7b))


### Bug Fixes

* remove non-ethereum cowamm manifests ([bc33221](https://github.com/propeller-heads/tycho-indexer/commit/bc33221abdefb2c412a3490b90178a2c046e3506))
* remove unused cowamm dependency ([5428fb7](https://github.com/propeller-heads/tycho-indexer/commit/5428fb78f527f49d5bae9bbd53e91de1a04ad293))

## [0.270.0](https://github.com/propeller-heads/tycho-indexer/compare/0.269.0...0.270.0) (2026-04-24)


### Features

* ekubo_v3 substreams ([#935](https://github.com/propeller-heads/tycho-indexer/issues/935)) ([c424f86](https://github.com/propeller-heads/tycho-indexer/commit/c424f86bb26f48c5c8eff61fcb72048e0940aab6))


### Bug Fixes

* address ekubo v3 substreams ci ([2a25b64](https://github.com/propeller-heads/tycho-indexer/commit/2a25b64ed84abd978045caa1c93d416b3ec7e9e1))

## [0.269.0](https://github.com/propeller-heads/tycho-indexer/compare/0.268.0...0.269.0) (2026-04-24)


### Features

* arbitrum substreams configs ([40f498b](https://github.com/propeller-heads/tycho-indexer/commit/40f498b39fa65c0b282ae1fde9c36a6f0774aedb))
* arbitrum substreams configs ([#941](https://github.com/propeller-heads/tycho-indexer/issues/941)) ([b720fef](https://github.com/propeller-heads/tycho-indexer/commit/b720fef2bf3c257e83405e2c594010665c4198ae))
* bsc substreams configs ([56c3699](https://github.com/propeller-heads/tycho-indexer/commit/56c369968a95ac812bf0b137a003f3d40658e0e4))
* bsc substreams configs ([#942](https://github.com/propeller-heads/tycho-indexer/issues/942)) ([a53ce59](https://github.com/propeller-heads/tycho-indexer/commit/a53ce5915ee2620fc60a5ffcea5473d5ef63a69a))
* curve substreams ([9161740](https://github.com/propeller-heads/tycho-indexer/commit/9161740386fc7f6e1a5380e62c7ce91f8c3dbc68))
* curve substreams ([#940](https://github.com/propeller-heads/tycho-indexer/issues/940)) ([a193b2c](https://github.com/propeller-heads/tycho-indexer/commit/a193b2c3b939945b155da47c0ef3bd26e32dafda))


### Bug Fixes

* bump curve substreams package versions ([9a9eeb6](https://github.com/propeller-heads/tycho-indexer/commit/9a9eeb63a21da51a655f3a15aa8c874d2bdaa7dd))

## [0.268.0](https://github.com/propeller-heads/tycho-indexer/compare/0.267.0...0.268.0) (2026-04-24)


### Features

* Add Aerodrome V1 substreams integration for Base chain ([a49fa30](https://github.com/propeller-heads/tycho-indexer/commit/a49fa307791400ac7436331730652f0519cadc67))
* add attributes for RocketPool Queue to compute the getEffectiveCapacity in simulation ([d1b60d4](https://github.com/propeller-heads/tycho-indexer/commit/d1b60d4257ec30e82968cd4b540a25d19a9d3a68))
* add deposit_assign_enabled attribute for simulation ([3b0f397](https://github.com/propeller-heads/tycho-indexer/commit/3b0f3972f4b1f8885a009374addf2e1c9f603540))
* add deposit_assign_maximum and deposit_assign_socialised_maximum constants ([98f9084](https://github.com/propeller-heads/tycho-indexer/commit/98f9084aed0e3f65653167503d45b42023ce2e38))
* add reth_collateral_target tracking, use v4 network balances ABI ([71ecbc8](https://github.com/propeller-heads/tycho-indexer/commit/71ecbc8e42cf833199561fe4a5a038a669080bd9))
* Add Rocketpool ABI path to rustfmt configuration ([70d1810](https://github.com/propeller-heads/tycho-indexer/commit/70d181083cdf0e47685d22ee0cedb5b94b8b785b))
* add RocketpoolState support in protocol mapping and update dependencies ([add13e6](https://github.com/propeller-heads/tycho-indexer/commit/add13e687165cf3caa75eeeb06fba62cb5dff13d))
* add Saturn v4 dual-version support for RocketPool substreams ([ef630c2](https://github.com/propeller-heads/tycho-indexer/commit/ef630c29988884a01458ebd34b0408c03c1138d1))
* add script to compute initial state values for substreams.yaml parameters ([a51d847](https://github.com/propeller-heads/tycho-indexer/commit/a51d8476960b16bf57f7a055701c16b694c386a0))
* add target_reth_collateral_rate storage slot tracking ([d5f6743](https://github.com/propeller-heads/tycho-indexer/commit/d5f674391f8ff360cd5e3f499c390768da0768fc))
* aerodrome v1 substreams ([#930](https://github.com/propeller-heads/tycho-indexer/issues/930)) ([eebd577](https://github.com/propeller-heads/tycho-indexer/commit/eebd577f86a7a40dc6157c2ce766981930b7471a))
* do vault liquidity tracking by using deposit pool events and storage slots instead of deltas ([dff4d9b](https://github.com/propeller-heads/tycho-indexer/commit/dff4d9b0170b552b950753806cf01db2ac726dd9))
* enhance minipool queue handling with queue_id based storage slot mapping ([433276f](https://github.com/propeller-heads/tycho-indexer/commit/433276f3a33e9b1aa5f8300d21d16567b823e891))
* finish updated execution integration, and explain why we will not be running execution integration tests due to reasons explain in the integration_test ([dda708c](https://github.com/propeller-heads/tycho-indexer/commit/dda708c612a6019f9f6da9afb48652aadcd78a93))
* Implement Ethereum Rocketpool integration with protocol components and balance management (tests do not pass) ([b8c514a](https://github.com/propeller-heads/tycho-indexer/commit/b8c514a175c565e1efa0c7a56684146f23a07cd9))
* init velodrome ([7989ce3](https://github.com/propeller-heads/tycho-indexer/commit/7989ce3527a9afb0f7f53d231d29baad313f006b))
* initialize protocol component with initial state values at creation ([91c3261](https://github.com/propeller-heads/tycho-indexer/commit/91c3261e00dc9ff7e03dfc502ef0c7446d135fcd))
* integrate RocketTokenRETH contract and update liquidity indexing ([11b22eb](https://github.com/propeller-heads/tycho-indexer/commit/11b22eb1f0b06ef7450117dd2066579e9564e0ab))
* liquidity party substreams ([#933](https://github.com/propeller-heads/tycho-indexer/issues/933)) ([9852f12](https://github.com/propeller-heads/tycho-indexer/commit/9852f12963bacfcd308bc9f5627f0fc06f7c8fad))
* LiquidityParty adapter ([#296](https://github.com/propeller-heads/tycho-indexer/issues/296)) ([5194d52](https://github.com/propeller-heads/tycho-indexer/commit/5194d523679910339d145e21dbe8cb1d32c9fa71))
* LiquidityParty adapter ([#296](https://github.com/propeller-heads/tycho-indexer/issues/296)) added generated abi files ([1ed8d8f](https://github.com/propeller-heads/tycho-indexer/commit/1ed8d8f265234b9f7d6c7586e8ddab7440ff7a5d))
* LiquidityParty adapter ([#296](https://github.com/propeller-heads/tycho-indexer/issues/296)) added generated abi files ([848190d](https://github.com/propeller-heads/tycho-indexer/commit/848190d6de9cdef6190fafc6c8245f8509380049))
* LiquidityParty adapter ([#296](https://github.com/propeller-heads/tycho-indexer/issues/296)) clippy lint ([987ca5a](https://github.com/propeller-heads/tycho-indexer/commit/987ca5ac3a04fff84d2a56d999bbc5227dc813f3))
* LiquidityParty adapter ([#296](https://github.com/propeller-heads/tycho-indexer/issues/296)) factory update ([ba65aa6](https://github.com/propeller-heads/tycho-indexer/commit/ba65aa6cb3b160e87582060a4f07970ec17ad17c))
* LiquidityParty adapter ([#296](https://github.com/propeller-heads/tycho-indexer/issues/296)) helper contract rewind ([bab40e5](https://github.com/propeller-heads/tycho-indexer/commit/bab40e51cc99ccf66341a3cbd7c41daea91ef84b))
* LiquidityParty adapter ([#296](https://github.com/propeller-heads/tycho-indexer/issues/296)) license update ([78a2f08](https://github.com/propeller-heads/tycho-indexer/commit/78a2f089e843ca8980ab64463d4d12c663b37bc0))
* LiquidityParty adapter ([#296](https://github.com/propeller-heads/tycho-indexer/issues/296)) missing helper contract fix ([a2ea2af](https://github.com/propeller-heads/tycho-indexer/commit/a2ea2afeb7baa04a3a9e4101f22ffaf835596f4d))
* LiquidityParty adapter ([#296](https://github.com/propeller-heads/tycho-indexer/issues/296)) substreams Cargo.toml fix ([a87f530](https://github.com/propeller-heads/tycho-indexer/commit/a87f53041a0c9d7db45d8ed6dc2513e15a6c30e3))
* LiquidityParty adapter ([#296](https://github.com/propeller-heads/tycho-indexer/issues/296)) substreams yaml fix ([751023d](https://github.com/propeller-heads/tycho-indexer/commit/751023d906232c34412b801f6c7ae2ab5d629856))
* Refactor protocol component updates to use try_for_each and simplify error handling ([5c3fc04](https://github.com/propeller-heads/tycho-indexer/commit/5c3fc04e145f412a70dbf63ec4f96afc0bf13dfe))
* rename deposit contract liquidity to deposit contract balance for clarity ([ce12bef](https://github.com/propeller-heads/tycho-indexer/commit/ce12bef989e3e16f4c5d11eefcfd4b1250405966))
* rename deposit_assign_enabled to deposit_assigning_enabled for clarity ([3095b95](https://github.com/propeller-heads/tycho-indexer/commit/3095b95f84b1dff9e8b7ad01312323164b9929d8))
* Rename function to map_relative_component_liquidity and remove Result ([7f79ee0](https://github.com/propeller-heads/tycho-indexer/commit/7f79ee0577425072ace26291716bbba330adb3b4))
* rename max_deposit_amount to maximum_deposit_pool_size for clarity ([7bf860e](https://github.com/propeller-heads/tycho-indexer/commit/7bf860e19e1a7d2f1af4e2c39db7fa74f72c8126))
* rename maximum_deposit_pool_size to max_deposit_pool_size for consistency ([a5e216f](https://github.com/propeller-heads/tycho-indexer/commit/a5e216f8bec402d158a5c381d97337bea12b0e82))
* Replace dynamic fee module with custom fee module for Velodrome ([0d6fa25](https://github.com/propeller-heads/tycho-indexer/commit/0d6fa257f31ba1e742b1be2afe22859cea1666e9))
* rocketpool substreams ([#934](https://github.com/propeller-heads/tycho-indexer/issues/934)) ([60e090a](https://github.com/propeller-heads/tycho-indexer/commit/60e090a9c4681acbc69f46c79bbff745ed227816))
* simplify queue handling by removing legacy queue storage slots and asserting variable queue IDs ([99b238c](https://github.com/propeller-heads/tycho-indexer/commit/99b238cbfadbb9571b664865355e81a6b79d5448))
* start indexing from the RocketDepositPool_V1_2 deployment instead of V1_0 ([c7dc708](https://github.com/propeller-heads/tycho-indexer/commit/c7dc7085556c53e0a93711793f5723758641c5d9))
* unichain velodrome substreams ([#932](https://github.com/propeller-heads/tycho-indexer/issues/932)) ([12766b7](https://github.com/propeller-heads/tycho-indexer/commit/12766b7f12bbe8bae079ad217284d68d77fc70c2))
* unify ABI generation by reading from directory and converting names to snake case ([b2ae85e](https://github.com/propeller-heads/tycho-indexer/commit/b2ae85eb468a13add92e659befbcab226671bf61))
* Update protocol type name to 'rocketpool_pool' ([21c6cd1](https://github.com/propeller-heads/tycho-indexer/commit/21c6cd190ef9952aa28dca7cbb9c1260a3f2ba8d))
* Update Rocket Deposit Pool addresses to collect historical event information ([86a61c9](https://github.com/propeller-heads/tycho-indexer/commit/86a61c9c0b4b8ea9b906398a83414d0383b43c2f))


### Bug Fixes

* adapt aerodrome v1 manifest for monorepo ([fe4564a](https://github.com/propeller-heads/tycho-indexer/commit/fe4564ac3128d94a8c2b8a78a528eb65c6cdf5b4))
* adapt rocketpool manifest for monorepo ([d225995](https://github.com/propeller-heads/tycho-indexer/commit/d225995d9bf79d36c0ca740bb4048423c29a2dba))
* adapt unichain-velodrome manifest for monorepo ([589766d](https://github.com/propeller-heads/tycho-indexer/commit/589766d1150f72cfb3e7156bcb3d8bb780bd970a))
* correct logic for filtering ProposalExecuted events in protocol mapping ([9f06133](https://github.com/propeller-heads/tycho-indexer/commit/9f0613389a1c3ebf272f77b75d804ef706cecc29))
* downgrade heck to 0.4 to deduplicate dependency ([6f439ad](https://github.com/propeller-heads/tycho-indexer/commit/6f439ad9f3302445438f872f6b38ddff9fcba6b0))
* filter out reverted calls in protocol mapping for accurate data retrieval ([bf083bc](https://github.com/propeller-heads/tycho-indexer/commit/bf083bc4f29d50eaaac59da8b328349bbe25702e))
* Filter protocol settings storage updates by RocketStorage address ([8e4b276](https://github.com/propeller-heads/tycho-indexer/commit/8e4b276c2dd769672303444301b85ae910fec680))
* have liquidity as a attribute, and total eth as a component balance ([5ec7738](https://github.com/propeller-heads/tycho-indexer/commit/5ec7738582afb40c1ec39c312710111174828ec7))
* Ignore rustfmt for unichain-velodrome abi ([fde042e](https://github.com/propeller-heads/tycho-indexer/commit/fde042e5ec8a3aa27f688b39f83d9af81ee02d26))
* make unichain velodrome tests list explicit ([3f4a2b4](https://github.com/propeller-heads/tycho-indexer/commit/3f4a2b4866677a506feb2ec46037ca2589f393cb))
* remove unuse param and update module name ([9873bea](https://github.com/propeller-heads/tycho-indexer/commit/9873bea8381f5f85c8bad89e93c978a2cc5d3b16))
* restore skip-on-creation semantics, fix script default block ([cc3be8f](https://github.com/propeller-heads/tycho-indexer/commit/cc3be8fef005083bc28224b09080dfd7b2081518))
* restore swap adapter error types for liquidityparty ([4e75616](https://github.com/propeller-heads/tycho-indexer/commit/4e756160ab4ace227b7f737880570cee5d85673a))
* support both rocket_network_balances v2 and v3, update references in protocol mapping ([1203b3e](https://github.com/propeller-heads/tycho-indexer/commit/1203b3e7ae102db93dd63146968c1a65a4391969))
* Update CustomSwapFeeModule ABI ([d659a42](https://github.com/propeller-heads/tycho-indexer/commit/d659a42fde6e44fd5a91f83c76fca0870218bb3d))
* update documentation to clarify minipool queue behavior post V1.2 upgrade ([b359516](https://github.com/propeller-heads/tycho-indexer/commit/b359516f1372b9ab5cffb41816fc0b9d3eb67a34))
* Update liquidity attribute to use u128 instead of BigInt ([bac8032](https://github.com/propeller-heads/tycho-indexer/commit/bac80324254e5b23a997381d1daddf76c768518b))
* update liquidityparty substreams lockfile ([2e03af9](https://github.com/propeller-heads/tycho-indexer/commit/2e03af9e22b6b4b8efc7cb5805227642723eec76))
* update mapping logic to find the transaction that activated the Rocket Pool Deposit Pool V1.2 ([6253943](https://github.com/propeller-heads/tycho-indexer/commit/6253943f240ed602e568a5a5e1320ba3282aaf1d))
* update Rocket Deposit Pool to start indexing from the V1.2 contract was activated and not from the point the V1.2 contract was deployed ([ee75fdb](https://github.com/propeller-heads/tycho-indexer/commit/ee75fdb685694817cced6e5a44d17dbd1b52ecd9))
* Update storage slot mappings for Unichain Velodrome pools ([eaba018](https://github.com/propeller-heads/tycho-indexer/commit/eaba0185b7b85c1f210e996d24361648db1e0123))
* update substreams lockfile for liquidityparty ([f5783c9](https://github.com/propeller-heads/tycho-indexer/commit/f5783c9eed975fa9020ef7b0f82e4ee0b41ce25d))
* update substreams lockfile for rocketpool ([f318019](https://github.com/propeller-heads/tycho-indexer/commit/f318019c210b492c064408e96cf2f9815620060c))
* update substreams.yaml to be correctly parsed ([80f0c08](https://github.com/propeller-heads/tycho-indexer/commit/80f0c0837fdeaf1da8d484483f3eef31b6c96c33))
* Update tick attribute to use i32 to_be_bytes ([c69e0f1](https://github.com/propeller-heads/tycho-indexer/commit/c69e0f19a03ae291e46fa143b19b8639f979562f))
* use first tx in starting block for component creation ([163e213](https://github.com/propeller-heads/tycho-indexer/commit/163e2131f443915f4aa884d471f97c7d0e62e81d))
* use raw pool fee ([8dcbb0e](https://github.com/propeller-heads/tycho-indexer/commit/8dcbb0e55267eb7c3afec307488525e14509768b))
* use verified initial state, run handlers on creation block ([9ef3b74](https://github.com/propeller-heads/tycho-indexer/commit/9ef3b743a69c04e7196c348707795c9ac437faed))


### Reverts

* remove reth_collateral_target — doesn't affect swap output ([0d5e986](https://github.com/propeller-heads/tycho-indexer/commit/0d5e9869521ce74cedc939bc9775eac1bb4e2577))

## [0.267.0](https://github.com/propeller-heads/tycho-indexer/compare/0.266.0...0.267.0) (2026-04-24)


### Features

* **tracing:** add more debug spans ([e6f52ad](https://github.com/propeller-heads/tycho-indexer/commit/e6f52adc0f52b6705982db225cd179d274c76daa))
* **tracing:** add more debug spans ([#949](https://github.com/propeller-heads/tycho-indexer/issues/949)) ([853ca1a](https://github.com/propeller-heads/tycho-indexer/commit/853ca1a0d45ac2e72f092d192d6bff5efeb19551))

## [0.266.0](https://github.com/propeller-heads/tycho-indexer/compare/0.265.0...0.266.0) (2026-04-24)


### Features

* add workflow to detect deps with vulnerabilities ([7bd4199](https://github.com/propeller-heads/tycho-indexer/commit/7bd419975d1a57877fd2a957faa4998cdd16488b))
* add workflow to detect deps with vulnerabilities ([#917](https://github.com/propeller-heads/tycho-indexer/issues/917)) ([f878c36](https://github.com/propeller-heads/tycho-indexer/commit/f878c365b56ce27c5497c33e9f6a17cc79fcf2cf))


### Bug Fixes

* add cargo audit exception for tracing-subscriber ([07e8886](https://github.com/propeller-heads/tycho-indexer/commit/07e8886c116b57c7d11328735abea6a298e608f4))
* bump dependency with vulnerability ([a4164b9](https://github.com/propeller-heads/tycho-indexer/commit/a4164b960ace5de8ba921c190cbc9b15a2e71ce1))
* ignore doctests ([6c9cbbe](https://github.com/propeller-heads/tycho-indexer/commit/6c9cbbe4aad441858b85586dbf8a76f4bd4498a4))
* remove unused dependencies ([ea46bad](https://github.com/propeller-heads/tycho-indexer/commit/ea46bad476c285cec4e06e8ee9d71a9433c96fec))
* update alloy version with known vulnerabilities ([1cd4231](https://github.com/propeller-heads/tycho-indexer/commit/1cd423107b631171952c79ee6fa91e5cb863ec38))

## [0.265.0](https://github.com/propeller-heads/tycho-indexer/compare/0.264.2...0.265.0) (2026-04-24)


### Features

* add pipeline to run cargo update periodically ([#937](https://github.com/propeller-heads/tycho-indexer/issues/937)) ([0a864a1](https://github.com/propeller-heads/tycho-indexer/commit/0a864a12987362ea811751833807156d122c22ca))
* add pipeline to update dependencies ([de20fa0](https://github.com/propeller-heads/tycho-indexer/commit/de20fa0d719b3536b5b1a8c8833852e28d1ba717))
* pin too-recent crates to latest safe version instead of old version ([40f776c](https://github.com/propeller-heads/tycho-indexer/commit/40f776c63a66a0f057e65fdc0ce835ff3b20ac2b))


### Bug Fixes

* exclude Cargo.lock from substreams CI trigger ([c47de9c](https://github.com/propeller-heads/tycho-indexer/commit/c47de9cc5a68d26dd51996ac11ed7ac70d44112e))
* scope cargo-update PR to only Cargo.lock files ([f0dd6f4](https://github.com/propeller-heads/tycho-indexer/commit/f0dd6f4ba31d5e7604cb8823f3f9e5e9a7a3e7b2))

## [0.264.2](https://github.com/propeller-heads/tycho-indexer/compare/0.264.1...0.264.2) (2026-04-23)


### Bug Fixes

* Don't allow Curve tokens to be zero address ([5648058](https://github.com/propeller-heads/tycho-indexer/commit/56480585f5aefa32def0d45234f143976f0d58ec))
* Don't allow Curve tokens to be zero address ([#943](https://github.com/propeller-heads/tycho-indexer/issues/943)) ([fb31205](https://github.com/propeller-heads/tycho-indexer/commit/fb31205095dedc8100ac362ff65c34429d8adf04))

## [0.264.1](https://github.com/propeller-heads/tycho-indexer/compare/0.264.0...0.264.1) (2026-04-22)


### Bug Fixes

* **docker:** bump Rust base image to 1.91 to support cargo-chef ([0a5bebd](https://github.com/propeller-heads/tycho-indexer/commit/0a5bebd73dcbe08f4ce161d1d9beb64ab0d63b3e))
* **docker:** copy extractors.yaml from build context to avoid kaniko path bug ([365b7dd](https://github.com/propeller-heads/tycho-indexer/commit/365b7ddd2a2e887fe60b74c25ae072433ec9effc))
* **docker:** fix build workflows ([#936](https://github.com/propeller-heads/tycho-indexer/issues/936)) ([fa94247](https://github.com/propeller-heads/tycho-indexer/commit/fa94247a6f194f52f76696adb4d7f273a4f4fa88))

## [0.264.0](https://github.com/propeller-heads/tycho-indexer/compare/0.263.3...0.264.0) (2026-04-22)


### Features

* add unichain-curve clone integration test config ([a9aab7a](https://github.com/propeller-heads/tycho-indexer/commit/a9aab7aa07793d6786edbe1877a13ec71a57ca43)), closes [#423](https://github.com/propeller-heads/tycho-indexer/issues/423)


### Bug Fixes

* build tycho-indexer from monorepo source instead of GitHub clone ([2bd72fe](https://github.com/propeller-heads/tycho-indexer/commit/2bd72fef2dc60a22a309b1ede986552d9a8b423b))
* clone and other chain protocol tests CI running ([f2593a2](https://github.com/propeller-heads/tycho-indexer/commit/f2593a23cc3a1dfb8d262c6a2a36ae11e93092cc))
* clone and other chain protocol tests CI running ([#918](https://github.com/propeller-heads/tycho-indexer/issues/918)) ([9f62b96](https://github.com/propeller-heads/tycho-indexer/commit/9f62b961f32adcb3ec3ca4d1dd6046c211bdc2d6))
* handle missing git in protocol-testing build script ([038e441](https://github.com/propeller-heads/tycho-indexer/commit/038e44167d9b8602e14cba9290d11416c1b534a6))
* install forge deps in Dockerfile and add build-specific dockerignore ([947db32](https://github.com/propeller-heads/tycho-indexer/commit/947db327d75907aab52b0fdb4837aba551223152))
* match Docker image directory layout to test runner expectations ([5f311d9](https://github.com/propeller-heads/tycho-indexer/commit/5f311d935bebbedffbf52fc74f8d76d92a0339cf))
* update docker-compose path in substreams-docker-single action ([3a72d91](https://github.com/propeller-heads/tycho-indexer/commit/3a72d912d6ea29f0e61b265ca922b45fe7559233))
* use --no-git flag for forge install ([3e96aac](https://github.com/propeller-heads/tycho-indexer/commit/3e96aacdca6cc0b1f6a42a07d4684f53a85fe8ee))

## [0.263.3](https://github.com/propeller-heads/tycho-indexer/compare/0.263.2...0.263.3) (2026-04-22)


### Bug Fixes

* **cd:** pin Rust image and fix if-condition syntax on reusable workflow jobs ([e50400a](https://github.com/propeller-heads/tycho-indexer/commit/e50400a07effca18dd3d3a8e4f983fd053b33926))
* **docker:** copy extractors.yaml from build context instead of builder stage ([705f6ab](https://github.com/propeller-heads/tycho-indexer/commit/705f6ab6bccc7a582ac24688cdd0b6f81acf32a8))
* **docker:** work around Kaniko path resolution bug for extractors.yaml ([12d646b](https://github.com/propeller-heads/tycho-indexer/commit/12d646b05faed7bb5e938a81dc234945165a2037))
* **integration-test:** Fix block processing latency metric ([#931](https://github.com/propeller-heads/tycho-indexer/issues/931)) ([9142284](https://github.com/propeller-heads/tycho-indexer/commit/91422840111dffb64e82b4fefffcc8214d6c189d))
* **integration-test:** make RPC poll attempts and interval configurable ([0a53997](https://github.com/propeller-heads/tycho-indexer/commit/0a53997b82b65b7bde80f8e317ae04ecdd93f705))
* **integration-test:** poll RPC until it reaches update block number ([4e271cf](https://github.com/propeller-heads/tycho-indexer/commit/4e271cf8b034a06c447c21b8610f4aecfdc3a940))
* **integration-test:** separate RFQ and protocol update channels ([e3183ca](https://github.com/propeller-heads/tycho-indexer/commit/e3183cae880bcd830bc871823c241b84d49c1a85))

## [0.263.2](https://github.com/propeller-heads/tycho-indexer/compare/0.263.1...0.263.2) (2026-04-22)

## [0.263.1](https://github.com/propeller-heads/tycho-indexer/compare/0.263.0...0.263.1) (2026-04-21)


### Bug Fixes

* **tycho-client-py:** pass --chain to CLI subprocess, add polygon ([1e5ff9f](https://github.com/propeller-heads/tycho-indexer/commit/1e5ff9f01e0686a69f8097aab5d6f54db2015368))
* update cli and python clients ([#908](https://github.com/propeller-heads/tycho-indexer/issues/908)) ([9ca8523](https://github.com/propeller-heads/tycho-indexer/commit/9ca85233bd5071aa62d565889a14f2e97733b7a8))

## [0.263.0](https://github.com/propeller-heads/tycho-indexer/compare/0.262.0...0.263.0) (2026-04-21)


### Features

* aerodrome v1 simulation ([#928](https://github.com/propeller-heads/tycho-indexer/issues/928)) ([a7bf21e](https://github.com/propeller-heads/tycho-indexer/commit/a7bf21e67e6ca6ade92992e316242ceb3920c5a4))
* init aerodrome_v1 simulation ([e05a893](https://github.com/propeller-heads/tycho-indexer/commit/e05a89326effc5cfe735ca54473f784064202952))
* support stable curve swaps and raw custom fee semantics ([09ac2c5](https://github.com/propeller-heads/tycho-indexer/commit/09ac2c56a06b65437a761221984a0a64e97a931c))


### Bug Fixes

* address aerodrome v1 review ([a24cf00](https://github.com/propeller-heads/tycho-indexer/commit/a24cf006fba8567dda9ba4c8f39a213fc5e53cc5))
* aerodrome v1 decoder test ([e51cca1](https://github.com/propeller-heads/tycho-indexer/commit/e51cca1537b1f02a0f092ac592eacf0d965f68da))
* align rounding with onchain pools and add real pool tests ([40d721c](https://github.com/propeller-heads/tycho-indexer/commit/40d721c00be041728d87e52d765ebebef05d66a7))

## [0.262.0](https://github.com/propeller-heads/tycho-indexer/compare/0.261.1...0.262.0) (2026-04-21)


### Features

* **integration-test:** add --partial-blocks flag to opt in to flashblock stream updates ([ca84328](https://github.com/propeller-heads/tycho-indexer/commit/ca84328e89503ad0e4a929d22b572e769ccbd548))
* **integration-test:** add --partial-blocks flag to opt in to flashblock stream updates ([#921](https://github.com/propeller-heads/tycho-indexer/issues/921)) ([2fa2182](https://github.com/propeller-heads/tycho-indexer/commit/2fa2182933d03ec67304e314682c302d5decb06c))
* liquorice protocol integration ([#922](https://github.com/propeller-heads/tycho-indexer/issues/922)) ([45725c0](https://github.com/propeller-heads/tycho-indexer/commit/45725c0f3fb314a161befd52e0bd8cb465350e22))


### Bug Fixes

* provide all price levels for the component ([03469af](https://github.com/propeller-heads/tycho-indexer/commit/03469affffe43f5ba912be3744163b3ef52a8f03))

## [0.261.1](https://github.com/propeller-heads/tycho-indexer/compare/0.261.0...0.261.1) (2026-04-20)


### Bug Fixes

* build tycho-indexer from monorepo source instead of GitHub clone ([17ebed1](https://github.com/propeller-heads/tycho-indexer/commit/17ebed1b53ee63f15a1741879492fe9b6ab99216))
* build tycho-indexer from monorepo source instead of GitHub clone  ([#925](https://github.com/propeller-heads/tycho-indexer/issues/925)) ([326ce90](https://github.com/propeller-heads/tycho-indexer/commit/326ce905aa37213cd94b134b3ab7df146a7fd9eb))
* checkout PR branch in pull_request_target workflow ([fbea963](https://github.com/propeller-heads/tycho-indexer/commit/fbea9638ff94cdfb5da3da9ef6da2b2195e3d87b))

## [0.261.0](https://github.com/propeller-heads/tycho-indexer/compare/0.260.0...0.261.0) (2026-04-20)


### Features

* Add Fluid V1 DEX indexing and simulation ([#919](https://github.com/propeller-heads/tycho-indexer/issues/919)) ([279e456](https://github.com/propeller-heads/tycho-indexer/commit/279e456b68aef5680a09379a07584e6d6c489313))
* **protocol-testing:** register fluid_v1 native decoder and add integration test ([cff34c1](https://github.com/propeller-heads/tycho-indexer/commit/cff34c17328eec6a8236d8998d832b527364ffaa))
* **substreams:** add ethereum-fluid indexer ([668b47e](https://github.com/propeller-heads/tycho-indexer/commit/668b47ef6979fe896bdd48047e3c0af598f87395))

## [0.260.0](https://github.com/propeller-heads/tycho-indexer/compare/0.259.3...0.260.0) (2026-04-20)


### Features

* **execution:** add missing files from migration ([64c5267](https://github.com/propeller-heads/tycho-indexer/commit/64c5267ac9474299c53d5c133fbd2e54df50349d))
* **execution:** add missing files from migration ([#915](https://github.com/propeller-heads/tycho-indexer/issues/915)) ([c8ea624](https://github.com/propeller-heads/tycho-indexer/commit/c8ea62463654a60f176751327a25814699a29fb0))

## [0.259.3](https://github.com/propeller-heads/tycho-indexer/compare/0.259.2...0.259.3) (2026-04-20)


### Bug Fixes

* proto import paths and root_path detection ([2556966](https://github.com/propeller-heads/tycho-indexer/commit/2556966cdc306d920e2a1953ee6ebbfb9dddd35d))
* proto import paths and root_path detection ([#914](https://github.com/propeller-heads/tycho-indexer/issues/914)) ([bf00f14](https://github.com/propeller-heads/tycho-indexer/commit/bf00f14d9812d60d0409aa674b83416d521681f4))
* update substreams-check action paths for monorepo layout ([8027757](https://github.com/propeller-heads/tycho-indexer/commit/80277577925fb64526be266ff59a8612232f561a))

## [0.259.2](https://github.com/propeller-heads/tycho-indexer/compare/0.259.1...0.259.2) (2026-04-17)


### Bug Fixes

* remove unused substreams CLI from Docker build stage ([20d167f](https://github.com/propeller-heads/tycho-indexer/commit/20d167f524fbee392371fd5355e71ced9fc99fe6))

## [0.259.1](https://github.com/propeller-heads/tycho-indexer/compare/0.259.0...0.259.1) (2026-04-17)


### Bug Fixes

* repair integration test configs from monorepo assembly ([c419458](https://github.com/propeller-heads/tycho-indexer/commit/c4194582a223de3a2914df8972b64c30feebcb43))
* resolve monorepo assembly issues ([238f95f](https://github.com/propeller-heads/tycho-indexer/commit/238f95f6294ffe4cf17d7d49fc272a3a98de4b6e))
* resolve pre-existing clippy and rustdoc issues ([46451fb](https://github.com/propeller-heads/tycho-indexer/commit/46451fb490589aeeb88b796933fc81ea1c6587ae))
* update quickstart example to current tycho-execution API ([085350d](https://github.com/propeller-heads/tycho-indexer/commit/085350d6eafef9dc70f2ff56308ad0cac9a2ce68))

## [0.158.0](https://github.com/propeller-heads/tycho-indexer/compare/0.157.4...0.158.0) (2026-04-15)


### Features

* change version of github actions/checkout to v5 ([#654](https://github.com/propeller-heads/tycho-indexer/issues/654)) ([12348bc](https://github.com/propeller-heads/tycho-indexer/commit/12348bc05a4f9e272f6c0baaa9a7abc822c234f1))
* **partial blocks:** defer fetching snapshots of newly created component ([3603594](https://github.com/propeller-heads/tycho-indexer/commit/36035945541a524694ed87323af77d2402ee2e21))
* **tycho-client:** handle partial reverts ([64a50b5](https://github.com/propeller-heads/tycho-indexer/commit/64a50b52eee57f7a6c48c205a1292c0f0ac68f5e))


### Bug Fixes

* **tycho-client:** fetch snapshots on full blocks only ([84beb19](https://github.com/propeller-heads/tycho-indexer/commit/84beb1981c56084d66646f87f57df5df97f138a1))
* **tycho-client:** fetch snapshots on full blocks only ([#855](https://github.com/propeller-heads/tycho-indexer/issues/855)) ([7ee7d97](https://github.com/propeller-heads/tycho-indexer/commit/7ee7d978c050334aba96de24e3060154a1065da7))

## [0.157.4](https://github.com/propeller-heads/tycho-indexer/compare/0.157.3...0.157.4) (2026-04-14)

## [0.157.3](https://github.com/propeller-heads/tycho-indexer/compare/0.157.2...0.157.3) (2026-04-09)


### Bug Fixes

* redact URL paths in RPC error messages to prevent API key leaks ([833aca8](https://github.com/propeller-heads/tycho-indexer/commit/833aca88ecb2011174064a871ab3f971a925d400))
* redact URL paths in RPC error messages to prevent API key leaks ([#906](https://github.com/propeller-heads/tycho-indexer/issues/906)) ([8c15eea](https://github.com/propeller-heads/tycho-indexer/commit/8c15eea88ff9c8ba6e4d7135c21b1c777e7a0763))

## [0.157.2](https://github.com/propeller-heads/tycho-indexer/compare/0.157.1...0.157.2) (2026-04-09)


### Bug Fixes

* update Solidity compilation commands to include EVM version ([61365be](https://github.com/propeller-heads/tycho-indexer/commit/61365bec2413bf91f188b6f838c5b16d846e8e45))
* update Solidity compilation commands to include EVM version ([#905](https://github.com/propeller-heads/tycho-indexer/issues/905)) ([cdaffbd](https://github.com/propeller-heads/tycho-indexer/commit/cdaffbd0c123abf51a3742cf6a0890b9c52feffd))

## [0.157.1](https://github.com/propeller-heads/tycho-indexer/compare/0.157.0...0.157.1) (2026-04-09)


### Bug Fixes

* reduce spammy logs ([5d67cbf](https://github.com/propeller-heads/tycho-indexer/commit/5d67cbfd494171500ca00e6f4b7c34e6324024c7))
* reduce spammy logs ([#904](https://github.com/propeller-heads/tycho-indexer/issues/904)) ([4e0d3f9](https://github.com/propeller-heads/tycho-indexer/commit/4e0d3f93cac388ad8d3555862825c93e2b2ec007))

## [0.157.0](https://github.com/propeller-heads/tycho-indexer/compare/0.156.0...0.157.0) (2026-04-09)


### Features

* **token-analyzer:** replace TraceCallDetector with EthCallDetector ([ab7f9b7](https://github.com/propeller-heads/tycho-indexer/commit/ab7f9b77d2468b072fb60275102a5ea81a175e0b))
* **token-analyzer:** replace TraceCallDetector with EthCallDetector ([#903](https://github.com/propeller-heads/tycho-indexer/issues/903)) ([df35692](https://github.com/propeller-heads/tycho-indexer/commit/df35692b80bb1025f2f6419987550836fc2941c4))

## [0.156.0](https://github.com/propeller-heads/tycho-indexer/compare/0.155.0...0.156.0) (2026-04-08)


### Features

* **token-analyzer:** expose settlement address as CLI arg ([7dd4ab7](https://github.com/propeller-heads/tycho-indexer/commit/7dd4ab79c767d329cc220d1dc999912e9c20a980))
* **token-analyzer:** implement EthCallDetector ([#898](https://github.com/propeller-heads/tycho-indexer/issues/898)) ([3c341ae](https://github.com/propeller-heads/tycho-indexer/commit/3c341ae89974c200d001fe7241f1d7a67f6545cb))
* **token-analyzer:** implement EthCallDetector using eth_call with state overrides ([bd64af6](https://github.com/propeller-heads/tycho-indexer/commit/bd64af66ed9be3a02b3c958519becc1b8fdd2755))
* **token-analyzer:** make settlement address configurable ([#900](https://github.com/propeller-heads/tycho-indexer/issues/900)) ([65209e8](https://github.com/propeller-heads/tycho-indexer/commit/65209e81d5a0805af52fd988562c0394724382cd))

## [0.155.0](https://github.com/propeller-heads/tycho-indexer/compare/0.154.0...0.155.0) (2026-04-08)


### Features

* **token-analyzer:** add Analyzer + Forwarder Solidity contracts ([00d4b53](https://github.com/propeller-heads/tycho-indexer/commit/00d4b538ca3df62ea9836d77610725de763cafc2))
* **token-analyzer:** add Analyzer + Forwarder Solidity contracts ([#897](https://github.com/propeller-heads/tycho-indexer/issues/897)) ([eb371fa](https://github.com/propeller-heads/tycho-indexer/commit/eb371fab3843d77e7f7d8669bbee9a1c1c79bcec))


### Bug Fixes

* **token-analyzer:** handle non-standard transfer() in Analyzer and Forwarder ([694fe64](https://github.com/propeller-heads/tycho-indexer/commit/694fe64bf6647716510e90f600d90f5a764ee8d4))

## [0.154.0](https://github.com/propeller-heads/tycho-indexer/compare/0.153.1...0.154.0) (2026-04-07)


### Features

* Add Chain::Polygon to tycho-common ([#901](https://github.com/propeller-heads/tycho-indexer/issues/901)) ([4e2193c](https://github.com/propeller-heads/tycho-indexer/commit/4e2193c6d8e6a187451e340074ddc83da96feb75))

## [0.153.1](https://github.com/propeller-heads/tycho-indexer/compare/0.153.0...0.153.1) (2026-04-01)


### Bug Fixes

* resume from block number instead of cursor on cold restart ([7a4ce03](https://github.com/propeller-heads/tycho-indexer/commit/7a4ce0376e9df91bd16674fc7216275a19a356a0))
* resume from block number instead of cursor on cold restart ([#893](https://github.com/propeller-heads/tycho-indexer/issues/893)) ([2aca9f2](https://github.com/propeller-heads/tycho-indexer/commit/2aca9f25a088a7af7bc34baebb5505229f16eb96))
* return error instead of panicking on block fetch failure ([4754b1a](https://github.com/propeller-heads/tycho-indexer/commit/4754b1a5ad4ef735de8072b948bcb3d8ff09868f))

## [0.153.0](https://github.com/propeller-heads/tycho-indexer/compare/0.152.4...0.153.0) (2026-04-01)


### Features

* add blocklist filter ([7e01876](https://github.com/propeller-heads/tycho-indexer/commit/7e01876af915946080a99e21d568ac943ebbcd65))
* add blocklist filter ([#886](https://github.com/propeller-heads/tycho-indexer/issues/886)) ([93913cb](https://github.com/propeller-heads/tycho-indexer/commit/93913cb2a0e064e22b509abb8415e5ae770b3d41))
* add cli blocklist option ([186daf1](https://github.com/propeller-heads/tycho-indexer/commit/186daf1e1adfce7adb77f339ac9dfacaab1c74c2))
* **tycho-client:** use TOML as input for the blocklist-config CLI flag ([706a0ed](https://github.com/propeller-heads/tycho-indexer/commit/706a0ed9ea89ef395b813bd1348c3c90abed14c1))


### Bug Fixes

* do not update ComponentFilter with set Ids ([93ba9c1](https://github.com/propeller-heads/tycho-indexer/commit/93ba9c18af645a4e28a4844d22cacd72ebe2904f))

## [0.152.4](https://github.com/propeller-heads/tycho-indexer/compare/0.152.3...0.152.4) (2026-03-25)

## [0.152.3](https://github.com/propeller-heads/tycho-indexer/compare/0.152.2...0.152.3) (2026-03-23)


### Bug Fixes

* handle null storageKeys in eth_createAccessList response ([586ec92](https://github.com/propeller-heads/tycho-indexer/commit/586ec92e6e5726db0faf1662e44503004ffd0014))
* handle null storageKeys in eth_createAccessList response ([#881](https://github.com/propeller-heads/tycho-indexer/issues/881)) ([689a285](https://github.com/propeller-heads/tycho-indexer/commit/689a2858ce0ce37c412bef12b5a22ee63cad8738))

## [0.152.2](https://github.com/propeller-heads/tycho-indexer/compare/0.152.1...0.152.2) (2026-03-23)


### Bug Fixes

* resolve cargo audit vulnerabilities ([04fa9eb](https://github.com/propeller-heads/tycho-indexer/commit/04fa9ebebc1c5cc4b5669afa035f2e09748708b2))
* resolve cargo audit vulnerabilities ([#883](https://github.com/propeller-heads/tycho-indexer/issues/883)) ([7a4fb8f](https://github.com/propeller-heads/tycho-indexer/commit/7a4fb8f6c500116087e664ae63ab3988594e00fe))

## [0.152.1](https://github.com/propeller-heads/tycho-indexer/compare/0.152.0...0.152.1) (2026-03-20)


### Bug Fixes

* add reorg logs ([fb02bdc](https://github.com/propeller-heads/tycho-indexer/commit/fb02bdc33f8480fd62816201b5cdacd78b60ce92))

## [0.152.0](https://github.com/propeller-heads/tycho-indexer/compare/0.151.0...0.152.0) (2026-03-19)


### Features

* add user_identity label to websocket subscriptions gauge ([4dd2537](https://github.com/propeller-heads/tycho-indexer/commit/4dd2537acb5377562b1a44044deca36b2473cbe9))


### Bug Fixes

* reduce metrics cardinality by removing UUID labels ([8c6c60c](https://github.com/propeller-heads/tycho-indexer/commit/8c6c60cf1f55e6194b0f449875e82a8a6b767384))

## [0.151.0](https://github.com/propeller-heads/tycho-indexer/compare/0.150.0...0.151.0) (2026-03-19)


### Features

* add run-ci skill and nextest wrapper script ([aae965f](https://github.com/propeller-heads/tycho-indexer/commit/aae965f024509206f83ad114d3b8ab324286c573))


### Bug Fixes

* update Python client tests and DTOs for chain-in-body API ([03f1c3e](https://github.com/propeller-heads/tycho-indexer/commit/03f1c3e8c3ddab8615e794d25dcf625b93c7af1a))

## [0.150.0](https://github.com/propeller-heads/tycho-indexer/compare/0.149.0...0.150.0) (2026-03-18)


### Features

* add max_retries option to CLI arguments for startup attempts ([2f8202c](https://github.com/propeller-heads/tycho-indexer/commit/2f8202cd465f92048036e5c86bdc228296737e94))
* add max_retries option to CLI arguments for startup attempts ([#858](https://github.com/propeller-heads/tycho-indexer/issues/858)) ([3f1e33b](https://github.com/propeller-heads/tycho-indexer/commit/3f1e33b7e3e6999f2d9399481da33b43e7b8ee4d))

## [0.149.0](https://github.com/propeller-heads/tycho-indexer/compare/0.148.0...0.149.0) (2026-03-16)


### Features

* add allow_historical plan restriction to reject historical RPC queries ([aa362cb](https://github.com/propeller-heads/tycho-indexer/commit/aa362cb329d38c9664f8e6b3978d561b369780de))
* add allow_historical plan restriction to reject historical RPC queries ([#872](https://github.com/propeller-heads/tycho-indexer/issues/872)) ([82611a1](https://github.com/propeller-heads/tycho-indexer/commit/82611a11d5a079032a5d6e1d1f02350f2ad3a659))

## [0.148.0](https://github.com/propeller-heads/tycho-indexer/compare/0.147.2...0.148.0) (2026-03-13)


### Features

* expose RPC batching config as CLI arguments ([00996e4](https://github.com/propeller-heads/tycho-indexer/commit/00996e43ddada753d49acd95f7ad3712fe93d837))
* expose RPC batching config as CLI arguments ([#876](https://github.com/propeller-heads/tycho-indexer/issues/876)) ([78e7acb](https://github.com/propeller-heads/tycho-indexer/commit/78e7acba4169912462688489468713ea0c2f00a7))


### Bug Fixes

* make batching args optional, keep default client behavior ([ff7956c](https://github.com/propeller-heads/tycho-indexer/commit/ff7956c6d109b18303def95782d60ce2379f1e9d))
* panic on startup if storage slot batch size is 0 ([363a406](https://github.com/propeller-heads/tycho-indexer/commit/363a406c2e190da2ccbdcaeaa921390757bc4943))

## [0.147.2](https://github.com/propeller-heads/tycho-indexer/compare/0.147.1...0.147.2) (2026-03-11)


### Bug Fixes

* fall back to default plan for unknown X-User-Plan values ([ea687df](https://github.com/propeller-heads/tycho-indexer/commit/ea687dfd06a46e9aefc680d955b1942b9558b8a0))
* fall back to default plan for unknown X-User-Plan values ([#875](https://github.com/propeller-heads/tycho-indexer/issues/875)) ([97827ee](https://github.com/propeller-heads/tycho-indexer/commit/97827eebe1d94de244a1e53a621000e404e62722))

## [0.147.1](https://github.com/propeller-heads/tycho-indexer/compare/0.147.0...0.147.1) (2026-03-09)


### Bug Fixes

* skip claude-review job instead of failing for non-review comments ([f918d52](https://github.com/propeller-heads/tycho-indexer/commit/f918d528e2909c016f3d67ed9d4af050525b2e6e))
* skip claude-review job instead of failing for non-review comments ([#870](https://github.com/propeller-heads/tycho-indexer/issues/870)) ([281adab](https://github.com/propeller-heads/tycho-indexer/commit/281adab37b51be3b1e05d829ca8cc4fa764a4a63))

## [0.147.0](https://github.com/propeller-heads/tycho-indexer/compare/0.146.0...0.147.0) (2026-03-09)


### Features

* extend plan restrictions to all RPC endpoints ([f5d3630](https://github.com/propeller-heads/tycho-indexer/commit/f5d36304bcfc47f67c0fd6fab6ee5fefd3b49372))
* Implement plan-based request restrictions ([#868](https://github.com/propeller-heads/tycho-indexer/issues/868)) ([9a186ad](https://github.com/propeller-heads/tycho-indexer/commit/9a186ad36db56ce812673b2ce3563cc4194b06ea))
* replace ServerRpcConfig with per-plan YAML-based restrictions ([7a8c074](https://github.com/propeller-heads/tycho-indexer/commit/7a8c0743deb6abeafa0548f93984a32cc37f9516))


### Bug Fixes

* filter protocol_systems by plan's allowed protocols ([16788d5](https://github.com/propeller-heads/tycho-indexer/commit/16788d5bdd3f976b9e0d2bc88850344dbd0ae839))

## [0.146.0](https://github.com/propeller-heads/tycho-indexer/compare/0.145.2...0.146.0) (2026-03-06)


### Features

* dynamic dci skip condition ([#863](https://github.com/propeller-heads/tycho-indexer/issues/863)) ([cfe164c](https://github.com/propeller-heads/tycho-indexer/commit/cfe164cc7b88cba943030b1356731c3aa6016467))
* Dynamic DCI skip condition for entrypoint requests ([3645481](https://github.com/propeller-heads/tycho-indexer/commit/3645481cdab811fbe0b5388baa18d2aca378750f))


### Bug Fixes

* add legacy DCI fallback for backward compatibility ([784df4a](https://github.com/propeller-heads/tycho-indexer/commit/784df4add21d63c3bb7d995c702e5b18c2398aa2))
* Filter dci_protocols against DB-returned protocol systems ([45027a9](https://github.com/propeller-heads/tycho-indexer/commit/45027a91db4472cde04b403a7e71967c3fc2b1d6))
* Resolve clippy::iter_kv_map lints for nightly 1.95 ([aa47e4e](https://github.com/propeller-heads/tycho-indexer/commit/aa47e4e082e8c3cac49c2b3cea52f7be89b9e560))
* serve protocol_systems from config instead of DB ([2f6be95](https://github.com/propeller-heads/tycho-indexer/commit/2f6be95d30d2601d5934a27caaab49c5ff664562))
* Use PaginationLimits trait for protocol_systems page size ([dd7c56a](https://github.com/propeller-heads/tycho-indexer/commit/dd7c56a91fa812df9668541d5e02d64ce1500056))
* Warn when protocol_systems response is truncated by pagination ([117a9c9](https://github.com/propeller-heads/tycho-indexer/commit/117a9c9a9e5cca133d0cf3ce4db067a97efcfca4))

## [0.145.2](https://github.com/propeller-heads/tycho-indexer/compare/0.145.1...0.145.2) (2026-03-04)


### Bug Fixes

* **swagger:** correct AccountUpdate.address schema annotation ([7bd1b0c](https://github.com/propeller-heads/tycho-indexer/commit/7bd1b0c30aaf5f5bd7da6fef474068afd2c17fd2))
* **swagger:** correct AccountUpdate.address schema type from Vec<String> to String ([#866](https://github.com/propeller-heads/tycho-indexer/issues/866)) ([3cb5b82](https://github.com/propeller-heads/tycho-indexer/commit/3cb5b82a3832f44949bca3bae26f6679ae68e2dd))

## [0.145.1](https://github.com/propeller-heads/tycho-indexer/compare/0.145.0...0.145.1) (2026-03-03)


### Bug Fixes

* Use PR author instead of merged_by for release author ([7496350](https://github.com/propeller-heads/tycho-indexer/commit/74963506b1f3493a8f7beda4c6af4401193ebca4))

## [0.145.0](https://github.com/propeller-heads/tycho-indexer/compare/0.144.3...0.145.0) (2026-03-02)


### Features

* add a chack that audit.json is valid ([56087a1](https://github.com/propeller-heads/tycho-indexer/commit/56087a1420b51f5053f0742e19b87f7956ab66d7))
* add cargo audit pipeline ([b9607bf](https://github.com/propeller-heads/tycho-indexer/commit/b9607bfe809e362d23318517aeb06afd439963c5))
* add cargo audit pipeline ([#861](https://github.com/propeller-heads/tycho-indexer/issues/861)) ([817db0b](https://github.com/propeller-heads/tycho-indexer/commit/817db0bd4986db0324e8a1e8340ec86f61b375a9))
* add check for unused dependencies ([5891864](https://github.com/propeller-heads/tycho-indexer/commit/5891864ee7207e6ab3a9b73421e651f072c59d19))
* update versions to remove vulnerabilities ([97cfe26](https://github.com/propeller-heads/tycho-indexer/commit/97cfe2662fe59cb52b6a6ef41a29ad0fc1982fc8))


### Bug Fixes

* add action to install cargo-audit ([e7e9ff1](https://github.com/propeller-heads/tycho-indexer/commit/e7e9ff112cfbb71ed98bc1a39f9ec8b6db554e68))
* replace with fatster job ([9f9ac53](https://github.com/propeller-heads/tycho-indexer/commit/9f9ac5327aeed38bfe67d75de27f12388953d5b6))
* update packages with vulnerabilities ([d968a9c](https://github.com/propeller-heads/tycho-indexer/commit/d968a9c679c7913da03460bf89e9e72f694c5d47))

## [0.144.3](https://github.com/propeller-heads/tycho-indexer/compare/0.144.2...0.144.3) (2026-03-02)

## [0.144.2](https://github.com/propeller-heads/tycho-indexer/compare/0.144.1...0.144.2) (2026-03-02)


### Bug Fixes

* **lint:** fix clippy lints ([88d504a](https://github.com/propeller-heads/tycho-indexer/commit/88d504af29ba421ab7ebdfd27887570460d9c6d2))
* **lint:** fix clippy lints ([#864](https://github.com/propeller-heads/tycho-indexer/issues/864)) ([c1efdd8](https://github.com/propeller-heads/tycho-indexer/commit/c1efdd80143c00b5d23b5cafce7afe9be17a6d90))

## [0.144.1](https://github.com/propeller-heads/tycho-indexer/compare/0.144.0...0.144.1) (2026-02-24)


### Bug Fixes

* [#856](https://github.com/propeller-heads/tycho-indexer/issues/856) pc token ordering ([3f5f961](https://github.com/propeller-heads/tycho-indexer/commit/3f5f96194c63d1d740aa9bd5605d2a4bf04d3d48))
* [#856](https://github.com/propeller-heads/tycho-indexer/issues/856) pc token ordering ([#859](https://github.com/propeller-heads/tycho-indexer/issues/859)) ([656bb5c](https://github.com/propeller-heads/tycho-indexer/commit/656bb5c60b3403d4b4d80f405acc521f2d2eec81))
* [#856](https://github.com/propeller-heads/tycho-indexer/issues/856) pc token ordering (fix test case) ([cd932b3](https://github.com/propeller-heads/tycho-indexer/commit/cd932b32d655a8bcf9c058f2763b1239f333f9f7))
* [#856](https://github.com/propeller-heads/tycho-indexer/issues/856) pc token ordering (lint fix) ([2524339](https://github.com/propeller-heads/tycho-indexer/commit/2524339fd4cabfb408e94f0926b93404874047c5))
* [#856](https://github.com/propeller-heads/tycho-indexer/issues/856) pc token ordering (linter fix) ([b7e37d2](https://github.com/propeller-heads/tycho-indexer/commit/b7e37d274f67b6d8e2238247d84d9970f0e9ef52))
* [#856](https://github.com/propeller-heads/tycho-indexer/issues/856) pc token ordering (no gateway sort) ([9e8de35](https://github.com/propeller-heads/tycho-indexer/commit/9e8de35f520fabb667b3cfc0ed248c78885d9504))
* [#856](https://github.com/propeller-heads/tycho-indexer/issues/856) pc token ordering (part 2) ([3bf64e0](https://github.com/propeller-heads/tycho-indexer/commit/3bf64e0046b7d37d7ea471aef0977a583b2d9c84))
* [#856](https://github.com/propeller-heads/tycho-indexer/issues/856) pc token ordering (trigger fix) ([32abd2d](https://github.com/propeller-heads/tycho-indexer/commit/32abd2d83b326b3dc48a08ecc6100698ac67eafd))

## [0.144.0](https://github.com/propeller-heads/tycho-indexer/compare/0.143.1...0.144.0) (2026-02-20)


### Features

* Blanket implementation for legacy trait ([f54ae4b](https://github.com/propeller-heads/tycho-indexer/commit/f54ae4b189e9701d2addacefdcb2beda6c755377))
* Blanket implementation query_pool_swap ([bd79bca](https://github.com/propeller-heads/tycho-indexer/commit/bd79bcaa742de5c2e3b32761e3f33fa7e559b79c))
* expose parameters ([3f9a838](https://github.com/propeller-heads/tycho-indexer/commit/3f9a838c56336a00d0729899d24d5d3578e1bf37))
* Generic protocol component to dto conversion. ([1d3c826](https://github.com/propeller-heads/tycho-indexer/commit/1d3c826aee1bb1ad23f4ce49fc2103ccb6cd4dce))
* get_token helper on ProtocolComponent ([0a7b006](https://github.com/propeller-heads/tycho-indexer/commit/0a7b00668b991d96bd32c2760c723396b4e7c415))
* implement default quotable pairs ([ade05b6](https://github.com/propeller-heads/tycho-indexer/commit/ade05b60e6bde4f4bfb6b09290085f6dd0ad8a47))
* include tokens in protocol component ([9256a41](https://github.com/propeller-heads/tycho-indexer/commit/9256a41913bc9a88b5ae138e1608fe40720f1b14))
* Misc fixes to SwapQuoter & docs ([bccd3a4](https://github.com/propeller-heads/tycho-indexer/commit/bccd3a4606938482f9d31a82dd895347bc35d14f))
* quotable pair returns full tokens ([cc7ade4](https://github.com/propeller-heads/tycho-indexer/commit/cc7ade47497b23a09c0d9b002be0973b0493c5b0))
* Simplify transition error struct ([713421d](https://github.com/propeller-heads/tycho-indexer/commit/713421dbc60a6ddfee8eb2a35ff3dcda0b78d6f1))
* Support for fixed out quotes ([79098ab](https://github.com/propeller-heads/tycho-indexer/commit/79098aba139551169910593247931dcfea88b69a))
* v1 quote interface proposal ([3952d29](https://github.com/propeller-heads/tycho-indexer/commit/3952d295938fd912b4a73f93a276843de3ab7f49))
* v1 quote interface proposal ([#837](https://github.com/propeller-heads/tycho-indexer/issues/837)) ([a448aae](https://github.com/propeller-heads/tycho-indexer/commit/a448aae4151b263b02b1a35a6988fa97b118c98a))


### Bug Fixes

* delta_transition error type ([21b3d53](https://github.com/propeller-heads/tycho-indexer/commit/21b3d5315a775eb2663a70e50e2d49a7a45a81f8))
* force include new state in get_amount_out ([4e76170](https://github.com/propeller-heads/tycho-indexer/commit/4e76170c5738c54072e16e9c67465cd14c40499e))
* post rebase fixes ([e0123f8](https://github.com/propeller-heads/tycho-indexer/commit/e0123f850dc6c903a9bfe55fc5ccafe82a981128))

## [0.143.1](https://github.com/propeller-heads/tycho-indexer/compare/0.143.0...0.143.1) (2026-02-20)


### Bug Fixes

* remove depreceated models for BlockContractChanges and BlockEntityChanges ([#857](https://github.com/propeller-heads/tycho-indexer/issues/857)) ([35852c0](https://github.com/propeller-heads/tycho-indexer/commit/35852c0a58fdd470295fe61ce35642c65b562afd))

## [0.143.0](https://github.com/propeller-heads/tycho-indexer/compare/0.142.0...0.143.0) (2026-02-19)


### Features

* Add a public PricePoint struct ([49c5dde](https://github.com/propeller-heads/tycho-indexer/commit/49c5dde44dd12aa2b3b6a575add4f9189aad7447))
* Add a public PricePoint struct ([#819](https://github.com/propeller-heads/tycho-indexer/issues/819)) ([970dbf8](https://github.com/propeller-heads/tycho-indexer/commit/970dbf86807e3d94abeb25c5a818dba9830a3d22))

## [0.142.0](https://github.com/propeller-heads/tycho-indexer/compare/0.141.1...0.142.0) (2026-02-16)


### Features

* add block_type label to block processing time metric ([12127c5](https://github.com/propeller-heads/tycho-indexer/commit/12127c5a9d0fae2d6711d58854e3856d3bdd8f29))
* add metrics partial block metrics ([#850](https://github.com/propeller-heads/tycho-indexer/issues/850)) ([11f56d7](https://github.com/propeller-heads/tycho-indexer/commit/11f56d75c4b4f7341e1a2ab9d45aca75ac89775a))
* **extractor:** add partial block metrics for Grafana observability ([0ee6e49](https://github.com/propeller-heads/tycho-indexer/commit/0ee6e494c0cc7dc44c7f51e238ba93d3865dc350))

## [0.141.1](https://github.com/propeller-heads/tycho-indexer/compare/0.141.0...0.141.1) (2026-02-13)


### Bug Fixes

* allow merging partials with blocks of different hashes ([8177364](https://github.com/propeller-heads/tycho-indexer/commit/8177364c57d9392d4eb4b66454e883f83e5de54f))
* normalise block hash during partial merge ([25861aa](https://github.com/propeller-heads/tycho-indexer/commit/25861aab5ea57b2035c40b448ca6f2b3e5b0e977))
* Partial blocks support ([#847](https://github.com/propeller-heads/tycho-indexer/issues/847)) ([66c2e41](https://github.com/propeller-heads/tycho-indexer/commit/66c2e41eff3cf6c601b8f50236a258a9c4228f66))
* remove partial value from collect_and_process_full_block response ([1cb4c92](https://github.com/propeller-heads/tycho-indexer/commit/1cb4c9296eca987cf7fed7c97e5c026c3b0cb164))
* skip applying partial reverts to pending deltas buffer ([0130219](https://github.com/propeller-heads/tycho-indexer/commit/013021981deadc9a2b9234b3e9d46a8cc29a2993))
* skip inserting partial blocks on pending deltas buffer ([cc873f7](https://github.com/propeller-heads/tycho-indexer/commit/cc873f716fc244a157d66dd462fccaf6de59e234))

## [0.141.0](https://github.com/propeller-heads/tycho-indexer/compare/0.140.1...0.141.0) (2026-02-13)


### Features

* add configuration options for partial blocks, TVL inclusion, and compression ([d58c0ea](https://github.com/propeller-heads/tycho-indexer/commit/d58c0ea30183f7be8e08478f23993413dc7deb02))
* add python package configuration options for partial blocks, TVL inclusion, and compression ([#849](https://github.com/propeller-heads/tycho-indexer/issues/849)) ([4a40650](https://github.com/propeller-heads/tycho-indexer/commit/4a4065021bd82e08dcc4ed63a6df7c40783c99a7))

## [0.140.1](https://github.com/propeller-heads/tycho-indexer/compare/0.140.0...0.140.1) (2026-02-12)


### Bug Fixes

* stop requesting all snapshots everytime there is an update ([9409de5](https://github.com/propeller-heads/tycho-indexer/commit/9409de5938838ebbb41696d9c1f1aa9869bcdee9))
* stop requesting all snapshots everytime there is an update ([#848](https://github.com/propeller-heads/tycho-indexer/issues/848)) ([10cd5f4](https://github.com/propeller-heads/tycho-indexer/commit/10cd5f418f4bdcbab4fecca3deb094b9a9b9d546))

## [0.140.0](https://github.com/propeller-heads/tycho-indexer/compare/0.139.0...0.140.0) (2026-02-11)


### Features

* handle partial block messages in ExtractorRunner ([a63151c](https://github.com/propeller-heads/tycho-indexer/commit/a63151c1178fddb7079942df047175718efeced7))
* handle partial block messages in ExtractorRunner ([#844](https://github.com/propeller-heads/tycho-indexer/issues/844)) ([77e7a23](https://github.com/propeller-heads/tycho-indexer/commit/77e7a23d7e09247f1277bb2c4072c6175394647e))
* implement collect_full_block to drain partial buffer ([e9982aa](https://github.com/propeller-heads/tycho-indexer/commit/e9982aa8eadafa023c27d124162c642b681ae5e3))

## [0.139.0](https://github.com/propeller-heads/tycho-indexer/compare/0.138.0...0.139.0) (2026-02-09)


### Features

* **extractor:** mark revert blocks as partial when no full blocks are rolled back. ([131ad3d](https://github.com/propeller-heads/tycho-indexer/commit/131ad3d045decdc6f313a2cc3b7fa0d0b6b49149))
* **extractor:** purge partial block buffer on revert ([7eb11fb](https://github.com/propeller-heads/tycho-indexer/commit/7eb11fba467329179ea50682a2c0a2bc7f22c86c))
* revert handling for partial blocks ([#845](https://github.com/propeller-heads/tycho-indexer/issues/845)) ([74914fd](https://github.com/propeller-heads/tycho-indexer/commit/74914fd42d80f679fe476191dc8f7041221afaff))

## [0.138.0](https://github.com/propeller-heads/tycho-indexer/compare/0.137.0...0.138.0) (2026-02-09)


### Features

* add partial block buffer in the extractor ([#841](https://github.com/propeller-heads/tycho-indexer/issues/841)) ([ee6b5be](https://github.com/propeller-heads/tycho-indexer/commit/ee6b5be6b0cee9da5026c60b14b9fd4f3146d5d3))
* **extractor:** add memory tracking for PartialBlockBuffer ([7166b6b](https://github.com/propeller-heads/tycho-indexer/commit/7166b6b2616b4ef8910fe3c7634221213cb27dd4))
* **extractor:** add partial_block_buffer to manage accumulating partial blocks ([09ebc87](https://github.com/propeller-heads/tycho-indexer/commit/09ebc87edc8e60788495e530eddb66f408dceef6))
* **extractor:** add PartialBlockBuffer for accumulating partial blocks ([6483359](https://github.com/propeller-heads/tycho-indexer/commit/6483359040af2a189ced8614c73fa00cf332e752))
* **extractor:** improve handling of partial and full blocks in ProtocolExtractor ([384421a](https://github.com/propeller-heads/tycho-indexer/commit/384421a56d5d4d02d170a1d6cfcf4add7b01e0e0))
* **extractor:** refactor merge_partial to return updated BlockChanges and improve validation ([78dd3d1](https://github.com/propeller-heads/tycho-indexer/commit/78dd3d140e1fb07bcf501ea242c343d596eac08a))
* **extractor:** simplify PartialBlockBuffer by replacing it with an Option<BlockChanges> and integrate it into protocol extractor ([ad21437](https://github.com/propeller-heads/tycho-indexer/commit/ad214375dfe0b4b7c77cc53ac5176c50095b5d65))


### Bug Fixes

* **extractor:** simplify token insertion in PartialBlockBuffer ([507df3f](https://github.com/propeller-heads/tycho-indexer/commit/507df3f9935745c593397a8e1fe6cfc152e02c81))
* improve error message, comments, and extract helper in protocol_extractor ([301c9f6](https://github.com/propeller-heads/tycho-indexer/commit/301c9f6193e418b0140a8b88efff537870fd5a3d))
* update test expectations and entity names for MergeError::IdMismatch ([e22aa85](https://github.com/propeller-heads/tycho-indexer/commit/e22aa85ac53a7c014ca5cc2a1a567af5b1b0325a))

## [0.137.0](https://github.com/propeller-heads/tycho-indexer/compare/0.136.1...0.137.0) (2026-02-06)


### Features

* Notify Tycho SDK of new releases ([d86899f](https://github.com/propeller-heads/tycho-indexer/commit/d86899f5e25f72ddc9297631c33838ec6267ac59))
* Notify Tycho SDK of new releases ([#842](https://github.com/propeller-heads/tycho-indexer/issues/842)) ([e020d97](https://github.com/propeller-heads/tycho-indexer/commit/e020d970abaecd32ee0c9977837030bc9e8b9d6f))

## [0.136.1](https://github.com/propeller-heads/tycho-indexer/compare/0.136.0...0.136.1) (2026-02-05)

## [0.136.0](https://github.com/propeller-heads/tycho-indexer/compare/0.135.0...0.136.0) (2026-02-03)


### Features

* **block_history:** add error handling for partial block reverts and ensure latest block is a partial block ([e8e61fd](https://github.com/propeller-heads/tycho-indexer/commit/e8e61fd77adedd5d69815275818ded93507cb83c))
* **block_history:** add support for partial block handling and position determination and improve test coverage ([d8eacab](https://github.com/propeller-heads/tycho-indexer/commit/d8eacab821a54a9bcee964fb8bbfb8846a4740c7))
* **cli:** add partial_blocks flag to enable receiving incremental block updates ([cb27e64](https://github.com/propeller-heads/tycho-indexer/commit/cb27e64d3fc29af2280e5024a6dbb65a55b0dfad))
* client supports partial blocks ([#838](https://github.com/propeller-heads/tycho-indexer/issues/838)) ([7ec8b14](https://github.com/propeller-heads/tycho-indexer/commit/7ec8b145aa4a8e82aed52c4983d6841108a78fa5))
* **merge:** enhance merge logic to handle partial block validation and error reporting ([d77e22a](https://github.com/propeller-heads/tycho-indexer/commit/d77e22a9e78f21652dedb5731863790cdf48205c))
* **stream:** add send_partials flag to `TychoStreamBuilder` to enable receiving incremental block updates ([6c6a69a](https://github.com/propeller-heads/tycho-indexer/commit/6c6a69a83b94982d9ed39cc16b73d91685060798))
* **synchronizer:** add send_partials flag to `ProtocolStateSynchronizer` to enable incremental block updates ([1ed9e27](https://github.com/propeller-heads/tycho-indexer/commit/1ed9e2730ae4f4facae3ab8f514044a286a9e330))
* **synchronizer:** implement partial block handling and synchronization logic ([e7318e2](https://github.com/propeller-heads/tycho-indexer/commit/e7318e256162aa0ac770be0dc6bbb10e9cd82706))
* **synchronizer:** improve partial block handling by accepting full blocks as first messages and detecting block number increases instead of partial index decrease ([6661e76](https://github.com/propeller-heads/tycho-indexer/commit/6661e769996846b9dc9ec19858326152a369a129))

## [0.135.0](https://github.com/propeller-heads/tycho-indexer/compare/0.134.0...0.135.0) (2026-02-02)


### Features

* add partial block support to the ws ([#835](https://github.com/propeller-heads/tycho-indexer/issues/835)) ([e936191](https://github.com/propeller-heads/tycho-indexer/commit/e936191e0a3a829d40cbaf55e467614a81289cda))
* **blockchain:** add `is_partial` field to `BlockAggregatedChanges` ([156a92c](https://github.com/propeller-heads/tycho-indexer/commit/156a92c226c7cb2ba5d345cfd6333d794d5eb1d1))
* **common:** add is_partial method to check for partial block presence ([cea6371](https://github.com/propeller-heads/tycho-indexer/commit/cea63710ce9d44bbf5853d2df9c47a0e6ba76323))
* **dto:** add `is_partial` field to BlockChanges for partial block handling ([74d9631](https://github.com/propeller-heads/tycho-indexer/commit/74d9631db9d1b65a63eebea9f50092e4303c1a56))
* **dto:** add `partial_blocks` field to Subscribe command for partial block updates subscriptions ([8c67ff0](https://github.com/propeller-heads/tycho-indexer/commit/8c67ff0572838d559e4d67acae1395f4618282bb))
* **ws:** implement partial block filtering in subscription logic ([0ea7532](https://github.com/propeller-heads/tycho-indexer/commit/0ea7532d70d9d67fded35b918b9d69855dfe9a63))
* **ws:** rename partial_blocks parameter to send_partials and update related logic for block filtering ([66de802](https://github.com/propeller-heads/tycho-indexer/commit/66de80205047628f672ffaba6c305898742da927))
* **ws:** update block filtering logic for partial and revert subscriptions ([d862f04](https://github.com/propeller-heads/tycho-indexer/commit/d862f04a4e65371bb4f1335086b9d8b2e7c9b03f))

## [0.134.0](https://github.com/propeller-heads/tycho-indexer/compare/0.133.0...0.134.0) (2026-02-02)


### Features

* add optionnal partial block index to our block message structs ([bacca66](https://github.com/propeller-heads/tycho-indexer/commit/bacca66390cb0e29e3af5a0df0983d4e366ca6f6))
* add optionnal partial block index to our block message structs ([#834](https://github.com/propeller-heads/tycho-indexer/issues/834)) ([25d3623](https://github.com/propeller-heads/tycho-indexer/commit/25d3623346477f3605849cf8c91c0e8948959965))

## [0.133.0](https://github.com/propeller-heads/tycho-indexer/compare/0.132.2...0.133.0) (2026-01-30)


### Features

* bring back typetag derive to `ProtocolSim` trait ([#836](https://github.com/propeller-heads/tycho-indexer/issues/836)) ([aaaee59](https://github.com/propeller-heads/tycho-indexer/commit/aaaee590968aba1103d3bf1d9984bc10a7d08614))

## [0.132.2](https://github.com/propeller-heads/tycho-indexer/compare/0.132.1...0.132.2) (2026-01-28)


### Bug Fixes

* handle missing protocol component gracefully in PostgresGateway ([1074b45](https://github.com/propeller-heads/tycho-indexer/commit/1074b453bd33b2d350957aa07f83dc7a24cc7249))
* handle missing protocol component gracefully in PostgresGateway ([#833](https://github.com/propeller-heads/tycho-indexer/issues/833)) ([fbabc39](https://github.com/propeller-heads/tycho-indexer/commit/fbabc39fdbe4879a9528c8be855b07d774355112))

## [0.132.1](https://github.com/propeller-heads/tycho-indexer/compare/0.132.0...0.132.1) (2026-01-28)


### Bug Fixes

* substreams_lag_millis conditional on partial blocks ([ae17442](https://github.com/propeller-heads/tycho-indexer/commit/ae174423759190389199c23152821cdd6d475fa6))
* substreams_lag_millis conditional on partial blocks ([#832](https://github.com/propeller-heads/tycho-indexer/issues/832)) ([b3d6bf0](https://github.com/propeller-heads/tycho-indexer/commit/b3d6bf003f6aef7c74d8906b52311556901ee226))

## [0.132.0](https://github.com/propeller-heads/tycho-indexer/compare/0.131.0...0.132.0) (2026-01-27)


### Features

* add enable_partial_blocks option to indexer CLI ([951cb15](https://github.com/propeller-heads/tycho-indexer/commit/951cb15f60e93a7891afef218c715327cb78b234))
* add enable_partial_blocks option to indexer CLI ([#831](https://github.com/propeller-heads/tycho-indexer/issues/831)) ([8fdb033](https://github.com/propeller-heads/tycho-indexer/commit/8fdb033fa708fad5771619057a394f7221773c62))

## [0.131.0](https://github.com/propeller-heads/tycho-indexer/compare/0.130.1...0.131.0) (2026-01-27)


### Features

* expose partial blocks flad on SubstreamsStream ([ddd0054](https://github.com/propeller-heads/tycho-indexer/commit/ddd0054cb5a427e39dda81c8fe7ae03631e07d22))
* skip lag metrics on partial blocks ([dd2a783](https://github.com/propeller-heads/tycho-indexer/commit/dd2a783405621783662ce86944238489a37a9792))
* update substream dependencies ([f0b04ea](https://github.com/propeller-heads/tycho-indexer/commit/f0b04ea30a2312ac285dea9de872461ef45b637d))
* update substream stream to use v3 Request ([51dabc4](https://github.com/propeller-heads/tycho-indexer/commit/51dabc43881186ea8047bd06f0f713d9977e27bb))
* Update substreams sink files to support partial blocks ([#830](https://github.com/propeller-heads/tycho-indexer/issues/830)) ([84fd327](https://github.com/propeller-heads/tycho-indexer/commit/84fd327f0e8fb1a5c5bfac851f8b364d7cbd983c))

## [0.130.1](https://github.com/propeller-heads/tycho-indexer/compare/0.130.0...0.130.1) (2026-01-22)

## [0.130.0](https://github.com/propeller-heads/tycho-indexer/compare/0.129.1...0.130.0) (2026-01-21)


### Features

* add PartialEq and Serde to tycho-ethereum GasPrice. ([e66af2d](https://github.com/propeller-heads/tycho-indexer/commit/e66af2dfdc30e4ef82283e77137b7119f4897529))
* add PartialEq and Serde to tycho-ethereum GasPrice. ([#828](https://github.com/propeller-heads/tycho-indexer/issues/828)) ([2f2a78d](https://github.com/propeller-heads/tycho-indexer/commit/2f2a78d8512861cb4c09f97965263c4a48844363))

## [0.129.1](https://github.com/propeller-heads/tycho-indexer/compare/0.129.0...0.129.1) (2026-01-20)

## [0.129.0](https://github.com/propeller-heads/tycho-indexer/compare/0.128.0...0.129.0) (2026-01-13)


### Features

* add GasPriceGetter trait and implement gas price retrieval in EthereumRpcClient ([a276cc1](https://github.com/propeller-heads/tycho-indexer/commit/a276cc1f2e6187c65851753ac9259557c9393814))
* add GasPriceGetter trait and implement gas price retrieval in EthereumRpcClient ([#823](https://github.com/propeller-heads/tycho-indexer/issues/823)) ([ca96929](https://github.com/propeller-heads/tycho-indexer/commit/ca96929a425084d1d3fb8b8f9c99d4a65f0a26f8))

## [0.128.0](https://github.com/propeller-heads/tycho-indexer/compare/0.127.0...0.128.0) (2026-01-09)


### Features

* revert add typetag derive to `ProtocolSim` trait ([#822](https://github.com/propeller-heads/tycho-indexer/issues/822)) ([1641595](https://github.com/propeller-heads/tycho-indexer/commit/164159586d34fe62ca94f39dd812965533f2744b))

## [0.127.0](https://github.com/propeller-heads/tycho-indexer/compare/0.126.0...0.127.0) (2026-01-08)


### Features

* add typetag derive to `ProtocolSim` trait ([425c194](https://github.com/propeller-heads/tycho-indexer/commit/425c194a731df998ff94fb6610616b27cc75d969))
* add typetag derive to `ProtocolSim` trait ([#811](https://github.com/propeller-heads/tycho-indexer/issues/811)) ([bdbdf71](https://github.com/propeller-heads/tycho-indexer/commit/bdbdf713787dd76a1a228203c105391ae359da8d))

## [0.126.0](https://github.com/propeller-heads/tycho-indexer/compare/0.125.2...0.126.0) (2026-01-08)


### Features

* **migrations:** add SQL migrations for `pg_stat_statements` extension ([#820](https://github.com/propeller-heads/tycho-indexer/issues/820)) ([06599da](https://github.com/propeller-heads/tycho-indexer/commit/06599da112f3d06aa40e779404411e7cf2a86faf))
* **migrations:** add SQL scripts to create and drop pg_stat_statements extension ([4850934](https://github.com/propeller-heads/tycho-indexer/commit/4850934f9daa147ed31abecbbc7c94d05d798272))

## [0.125.2](https://github.com/propeller-heads/tycho-indexer/compare/0.125.1...0.125.2) (2025-12-19)


### Bug Fixes

* Update error message in query_pool_swap function ([d4b5450](https://github.com/propeller-heads/tycho-indexer/commit/d4b54505202e380c9467ef0ca5c0adc33a69861f))
* Update error message in query_pool_swap function ([#812](https://github.com/propeller-heads/tycho-indexer/issues/812)) ([7fd85ff](https://github.com/propeller-heads/tycho-indexer/commit/7fd85ff84fda2b641310b2ff28c6e9d6d72aa228))

## [0.125.1](https://github.com/propeller-heads/tycho-indexer/compare/0.125.0...0.125.1) (2025-12-17)

## [0.125.0](https://github.com/propeller-heads/tycho-indexer/compare/0.124.0...0.125.0) (2025-12-17)


### Features

* restore higher pagination limits ([#813](https://github.com/propeller-heads/tycho-indexer/issues/813)) ([5f33369](https://github.com/propeller-heads/tycho-indexer/commit/5f33369021d8259ce252843247b2a63db98feed5))

## [0.124.0](https://github.com/propeller-heads/tycho-indexer/compare/0.123.0...0.124.0) (2025-12-16)


### Features

* add min_traded_n_days_ago filter to RPC server configuration and validation ([b99e717](https://github.com/propeller-heads/tycho-indexer/commit/b99e7171e5afd4fbde3e7efbad68107df5099d5b))
* add RPC server configuration and validation for filtering thresholds ([c86bb8f](https://github.com/propeller-heads/tycho-indexer/commit/c86bb8fe5cd4b628d89022aedd41b3ed08bdff75))
* add RPC server configuration and validation for filtering thresholds ([#803](https://github.com/propeller-heads/tycho-indexer/issues/803)) ([8ce170b](https://github.com/propeller-heads/tycho-indexer/commit/8ce170bff47f33b910ae35898c8861c58cf96612))

## [0.123.0](https://github.com/propeller-heads/tycho-indexer/compare/0.122.3...0.123.0) (2025-12-16)


### Features

* Address PR reviews. Add new return parameter. ([25da39c](https://github.com/propeller-heads/tycho-indexer/commit/25da39c66f2d6d30e75e4f60510e27d0fde4ca50))
* Unify two methods in protocol sim. Add enum for price constraint ([ecbf5b2](https://github.com/propeller-heads/tycho-indexer/commit/ecbf5b26ccd935c11849586930c9ce358981c4ae))


### Bug Fixes

* add input validation for Price struct parameters ([e2508a0](https://github.com/propeller-heads/tycho-indexer/commit/e2508a0a5e19f9bf013e9813dbc61fd4ed863e96))

## [0.122.3](https://github.com/propeller-heads/tycho-indexer/compare/0.122.2...0.122.3) (2025-12-15)


### Bug Fixes

* **dci:** add entrypoint_id to trace metrics ([ef3012d](https://github.com/propeller-heads/tycho-indexer/commit/ef3012dfbb306d2cb3c20bdb5194e0dbf730624b))

## [0.122.2](https://github.com/propeller-heads/tycho-indexer/compare/0.122.1...0.122.2) (2025-12-15)


### Bug Fixes

* early exit account extractions on empty storage requests ([1772677](https://github.com/propeller-heads/tycho-indexer/commit/1772677b17e6d8f65b597e55a28a94b5e89094aa))
* full indexing check on slot extraction trigger ([eb2187b](https://github.com/propeller-heads/tycho-indexer/commit/eb2187b8a690302ad2e60e4c570fbe194240885c))
* skip account extraction on new slots for full indexed contracts ([61e74ba](https://github.com/propeller-heads/tycho-indexer/commit/61e74ba95745abb848981eb994b4c1e5185f2611))
* skip account extraction on new slots for full indexed contracts ([#808](https://github.com/propeller-heads/tycho-indexer/issues/808)) ([c87e18e](https://github.com/propeller-heads/tycho-indexer/commit/c87e18ef994a81a38fd34daeb28b2b1be51ef9c0))

## [0.122.1](https://github.com/propeller-heads/tycho-indexer/compare/0.122.0...0.122.1) (2025-12-15)

## [0.122.0](https://github.com/propeller-heads/tycho-indexer/compare/0.121.2...0.122.0) (2025-12-13)


### Features

* fix balance overrides for Go node providers ([355da1b](https://github.com/propeller-heads/tycho-indexer/commit/355da1b73cfd904e2f9cb77731cd224110f23ce3))
* fix balance overrides for Go node providers ([#807](https://github.com/propeller-heads/tycho-indexer/issues/807)) ([a31d5f2](https://github.com/propeller-heads/tycho-indexer/commit/a31d5f2db8497f463ace52de3d10cc37a1013bd6))

## [0.121.2](https://github.com/propeller-heads/tycho-indexer/compare/0.121.1...0.121.2) (2025-12-12)


### Bug Fixes

* normalise balance overrides (remove leading zeros) ([4ff652b](https://github.com/propeller-heads/tycho-indexer/commit/4ff652b0a6aab9bb290a998140d61581174a85b6))
* normalise balance overrides (remove leading zeros) ([#806](https://github.com/propeller-heads/tycho-indexer/issues/806)) ([6b7a6f9](https://github.com/propeller-heads/tycho-indexer/commit/6b7a6f99b0752e4ca16a31d917a353d731592079))

## [0.121.1](https://github.com/propeller-heads/tycho-indexer/compare/0.121.0...0.121.1) (2025-12-12)


### Bug Fixes

* add dci trace metrics ([5dee152](https://github.com/propeller-heads/tycho-indexer/commit/5dee152a6ffb479ffaf5fb0c4b761b0a896dd16e))
* add dci trace metrics ([#805](https://github.com/propeller-heads/tycho-indexer/issues/805)) ([e217b90](https://github.com/propeller-heads/tycho-indexer/commit/e217b90226bfac8f6c108d78b4ad590461df222e))
* **dci:** skip cache update on blocks with no traces ([4cc50cc](https://github.com/propeller-heads/tycho-indexer/commit/4cc50ccca667c104b32846cd3a1dbb4d171524fc))

## [0.121.0](https://github.com/propeller-heads/tycho-indexer/compare/0.120.0...0.121.0) (2025-12-11)


### Features

* add debug logging for RPC retry attempts and backoff duration ([96349e8](https://github.com/propeller-heads/tycho-indexer/commit/96349e84ae34eb4aa963c0f3ce4db286b190131b))
* add RPC retry and batching configuration structs and otherwise polish the PR ([039872f](https://github.com/propeller-heads/tycho-indexer/commit/039872fda9cb51e6fe3cf29832b5a627e3285400))
* add tracing instrumentation to async RPC methods for improved debugging ([2b32b8f](https://github.com/propeller-heads/tycho-indexer/commit/2b32b8f1d3b41c884ec82866052ffdff663c4424))
* implement attempt-based RPC retry logic with custom error handling ([cfe018e](https://github.com/propeller-heads/tycho-indexer/commit/cfe018e7ac44b7976124de785a47dc3fe72db65f))
* implement batch RPC support for slot detection and tracing ([a925115](https://github.com/propeller-heads/tycho-indexer/commit/a925115dc587ec402e389f8c14c48947e1763696))
* integrate `RetryPolicy` across RPC methods for improved error handling ([1408734](https://github.com/propeller-heads/tycho-indexer/commit/140873415a0c557ca532925c64ff48d0f9b461db))
* refactor RPC batching configuration to use enum and improve default settings. Update the methods that were checking for batch config to explicitly fail specifying that the RPC does not support batching ([1aeb24c](https://github.com/propeller-heads/tycho-indexer/commit/1aeb24c44010543a75559edaf2784f3d13473469))
* universal retry logic for the RPC ([#778](https://github.com/propeller-heads/tycho-indexer/issues/778)) ([6514e4e](https://github.com/propeller-heads/tycho-indexer/commit/6514e4e246330726afd33544399970aa7c0cb89b))
* use rpc retry policy for batch trace and access list processing ([964eb05](https://github.com/propeller-heads/tycho-indexer/commit/964eb05fb822212311e6dfff9cdb1ae98e0e690b))


### Bug Fixes

* add chunking based on `max_batch_size` for the slot_detector batch requests ([2382c4f](https://github.com/propeller-heads/tycho-indexer/commit/2382c4f9866e42fdab1c9e150f678e5f474fa985))
* correct typo in `ValueExtractionError` error message ([7d8dc86](https://github.com/propeller-heads/tycho-indexer/commit/7d8dc8627567cd9869929cdd341411762e04ffad))
* format slot and test values as 32-byte hex strings in RPC tracer params ([1eb0302](https://github.com/propeller-heads/tycho-indexer/commit/1eb03026aec6d858f0fb4021a57dc5ca5cc84d96))
* integrate the changes in the tycho-ethereum into tycho-indexer and re-export useful structs from backoff crate ([e36c7a3](https://github.com/propeller-heads/tycho-indexer/commit/e36c7a3a3df741c1cddaea812df6bf2978815768))

## [0.120.0](https://github.com/propeller-heads/tycho-indexer/compare/0.119.2...0.120.0) (2025-12-11)


### Features

* improvements for DCI on fast chains ([#802](https://github.com/propeller-heads/tycho-indexer/issues/802)) ([9835efb](https://github.com/propeller-heads/tycho-indexer/commit/9835efbaf4429a0d4139188cb201ad878bf7c8dc))
* **tycho-client:** extend dci support to non-ethereum chains ([424977c](https://github.com/propeller-heads/tycho-indexer/commit/424977c71ccaa09a47b399e3d570f20bd70fc836))


### Bug Fixes

* **dci:** handle native token balances overwrites if native token is a pool token ([7d92dd6](https://github.com/propeller-heads/tycho-indexer/commit/7d92dd6c879689af3aa0b78dfae462e178bc8d41))
* **storage:** chunk trace result inserts to avoid exceeding PostgreSQL param limit ([bd13042](https://github.com/propeller-heads/tycho-indexer/commit/bd130424b140c0bbc5473468cd264dab413716e2))

## [0.119.2](https://github.com/propeller-heads/tycho-indexer/compare/0.119.1...0.119.2) (2025-12-08)


### Bug Fixes

* chuck inserts across to avoid exceeding PostgreSQL parameter limits. ([c873493](https://github.com/propeller-heads/tycho-indexer/commit/c87349301a9358d3ecd991096b6dbb3b2debad7d))
* chuck inserts across to avoid exceeding PostgreSQL parameter limits. ([#800](https://github.com/propeller-heads/tycho-indexer/issues/800)) ([711e137](https://github.com/propeller-heads/tycho-indexer/commit/711e137a0f7d59766edcf60b898bb4b71d5ad8f6))

## [0.119.1](https://github.com/propeller-heads/tycho-indexer/compare/0.119.0...0.119.1) (2025-12-03)

## [0.119.0](https://github.com/propeller-heads/tycho-indexer/compare/0.118.1...0.119.0) (2025-12-02)


### Features

* restore higher pagination limits ([#796](https://github.com/propeller-heads/tycho-indexer/issues/796)) ([5a075c3](https://github.com/propeller-heads/tycho-indexer/commit/5a075c3c7f68395770b7bbd8410fb8d4b2353955))


### Bug Fixes

* restore higher pagination limits for StateRequestBody, TokensRequestBody, ProtocolComponentsRequestBody, and ProtocolStateRequestBody ([fdfde70](https://github.com/propeller-heads/tycho-indexer/commit/fdfde7040a0e3e511fc8f8529af6b0695cef2fbe))

## [0.118.1](https://github.com/propeller-heads/tycho-indexer/compare/0.118.0...0.118.1) (2025-12-02)

## [0.118.0](https://github.com/propeller-heads/tycho-indexer/compare/0.117.4...0.118.0) (2025-12-02)


### Features

* add minimum TVL config for RPC responses ([#794](https://github.com/propeller-heads/tycho-indexer/issues/794)) ([9caaa9f](https://github.com/propeller-heads/tycho-indexer/commit/9caaa9f7c7d49e3daf09dd4b94a545b456733dc1))
* add minimum TVL threshold for RPC responses ([1f651a8](https://github.com/propeller-heads/tycho-indexer/commit/1f651a8d61d65900597c347b1e58768cff207d66))
* Add script to compare slipstreams observations with on-chain state ([fbb3fae](https://github.com/propeller-heads/tycho-indexer/commit/fbb3faede0b13d8c941957e53af412a8b3cfa516))
* Add script to compare slipstreams observations with on-chain state ([#776](https://github.com/propeller-heads/tycho-indexer/issues/776)) ([5fa1166](https://github.com/propeller-heads/tycho-indexer/commit/5fa11660f99f6511da0ddc0337c52ffd40e3b6c5))

## [0.117.4](https://github.com/propeller-heads/tycho-indexer/compare/0.117.3...0.117.4) (2025-12-01)

## [0.117.3](https://github.com/propeller-heads/tycho-indexer/compare/0.117.2...0.117.3) (2025-11-28)

## [0.117.2](https://github.com/propeller-heads/tycho-indexer/compare/0.117.1...0.117.2) (2025-11-28)


### Bug Fixes

* ping point the source of untracked memory and adjust for it ([00350c5](https://github.com/propeller-heads/tycho-indexer/commit/00350c52fae87462ef5ebe87a6d4ab488e424c27))
* ping point the source of untracked memory and resolve most of it ([#788](https://github.com/propeller-heads/tycho-indexer/issues/788)) ([659a9f3](https://github.com/propeller-heads/tycho-indexer/commit/659a9f3cb7ad53308bf566169ffeccd0c6b70bc3))

## [0.117.1](https://github.com/propeller-heads/tycho-indexer/compare/0.117.0...0.117.1) (2025-11-27)

## [0.117.0](https://github.com/propeller-heads/tycho-indexer/compare/0.116.0...0.117.0) (2025-11-26)


### Features

* add a configurable RPC retry mechanism to CLI ([9397b32](https://github.com/propeller-heads/tycho-indexer/commit/9397b3206623abe60eb58b2e6a6d616e570d6f8d))
* get `RPCRetryConfig` from the CLI and pass it to the DCI plugin ([8db0cb4](https://github.com/propeller-heads/tycho-indexer/commit/8db0cb4c1a425f50a9ff3986b827fca06bccee31))
* make EVM balance slot detector configuration dependent on RPC retry settings ([6d077d2](https://github.com/propeller-heads/tycho-indexer/commit/6d077d2c0d386dcafece28059a70020c5e936727))
* RPC retries configurable from the CLI  ([#787](https://github.com/propeller-heads/tycho-indexer/issues/787)) ([e7df6d9](https://github.com/propeller-heads/tycho-indexer/commit/e7df6d9fe601ef8797a44f2ac8a83f8e6e00bc4b))
* unify RPC configuration into single RPCArgs and RPCConfig structs ([d83f976](https://github.com/propeller-heads/tycho-indexer/commit/d83f97626648e1db4ab37aa0b838c0e5bb4a64da))


### Bug Fixes

* resolve rebase conflicts by reverting to RPCRetryConfig-only approach ([027079a](https://github.com/propeller-heads/tycho-indexer/commit/027079a3766782a6ba703c1333c0cde8e5a12731))

## [0.116.0](https://github.com/propeller-heads/tycho-indexer/compare/0.115.0...0.116.0) (2025-11-26)


### Features

* add Price struct and swap_to_price/query_demand methods to ProtocolSim trait ([308ce9f](https://github.com/propeller-heads/tycho-indexer/commit/308ce9f0738c83a4e64e1c68e3e35151e0cfef02))
* Add swap_to_price and query_demand methods to ProtocolSim trait ([#789](https://github.com/propeller-heads/tycho-indexer/issues/789)) ([44e6a69](https://github.com/propeller-heads/tycho-indexer/commit/44e6a69ebf745b2fe6258c7ee27f7a372154f49d))

## [0.115.0](https://github.com/propeller-heads/tycho-indexer/compare/0.114.3...0.115.0) (2025-11-24)


### Features

* error on missing component id:params link ([cb47866](https://github.com/propeller-heads/tycho-indexer/commit/cb4786695500a588e9270dcb39ca10a5ee67c435))
* make component to params link required ([9064cf4](https://github.com/propeller-heads/tycho-indexer/commit/9064cf4740ae1d0b275dc4737cdf8a6c7f3bf00b))
* Make component to tracing params link required ([#779](https://github.com/propeller-heads/tycho-indexer/issues/779)) ([3e26adf](https://github.com/propeller-heads/tycho-indexer/commit/3e26adf20b8f034a034d56451e42aadef45cd5bb))

## [0.114.3](https://github.com/propeller-heads/tycho-indexer/compare/0.114.2...0.114.3) (2025-11-20)


### Bug Fixes

* handle `"storage": null` in `debug_storageRangeAt` responses with a wrapper ([0152c78](https://github.com/propeller-heads/tycho-indexer/commit/0152c78c55f3508447a24ed318497d9997d7829f))
* tmp handle `"storage": null` in `debug_storageRangeAt` responses  ([#785](https://github.com/propeller-heads/tycho-indexer/issues/785)) ([5a5fea8](https://github.com/propeller-heads/tycho-indexer/commit/5a5fea8008758b1eb3397b85b9049200c8ecdf74))

## [0.114.2](https://github.com/propeller-heads/tycho-indexer/compare/0.114.1...0.114.2) (2025-11-20)

## [0.114.1](https://github.com/propeller-heads/tycho-indexer/compare/0.114.0...0.114.1) (2025-11-18)


### Bug Fixes

* Fix DCI cache initialisation. ([78d7206](https://github.com/propeller-heads/tycho-indexer/commit/78d720601ca0d46276fe7e79bd0623f4c63a54e0))
* Fix DCI cache initialisation. ([#784](https://github.com/propeller-heads/tycho-indexer/issues/784)) ([54b321c](https://github.com/propeller-heads/tycho-indexer/commit/54b321c648723baf0e52eff36c8bef2fbb929b3d))

## [0.114.0](https://github.com/propeller-heads/tycho-indexer/compare/0.113.2...0.114.0) (2025-11-18)


### Features

* add script to delete huge protocols ([bcdd54f](https://github.com/propeller-heads/tycho-indexer/commit/bcdd54f23cfa80302f7099c8af0dffb5f7ae8802))
* add script to delete huge protocols ([#747](https://github.com/propeller-heads/tycho-indexer/issues/747)) ([b917e4f](https://github.com/propeller-heads/tycho-indexer/commit/b917e4f8a521f6c118636dab79e0cb3656235eec))

## [0.113.2](https://github.com/propeller-heads/tycho-indexer/compare/0.113.1...0.113.2) (2025-11-18)

## [0.113.1](https://github.com/propeller-heads/tycho-indexer/compare/0.113.0...0.113.1) (2025-11-17)


### Bug Fixes

* have both compressed and uncompressed pagination limits equal ([4e50026](https://github.com/propeller-heads/tycho-indexer/commit/4e5002618ea7a7785aa797f474007032f2c9b500))
* have both compressed and uncompressed pagination limits equal ([#780](https://github.com/propeller-heads/tycho-indexer/issues/780)) ([81285fc](https://github.com/propeller-heads/tycho-indexer/commit/81285fcca7fbdf979421fc1d0d768b27a724dc29))

## [0.113.0](https://github.com/propeller-heads/tycho-indexer/compare/0.112.0...0.113.0) (2025-11-14)


### Features

* add compression-aware pagination validation in `tycho-indexer` ([#768](https://github.com/propeller-heads/tycho-indexer/issues/768)) ([39b29e3](https://github.com/propeller-heads/tycho-indexer/commit/39b29e30cbc9b55b6a70c30a9efe558fa062ba5e))
* add compression-aware pagination validation in `tycho-indexer` RPC services ([98b636c](https://github.com/propeller-heads/tycho-indexer/commit/98b636c80952e26200474130a2bffca87c75a141))
* add pagination validation to `component_tvl` RPC handler and define limits for `ComponentTvlRequestBody` ([e717457](https://github.com/propeller-heads/tycho-indexer/commit/e7174572d0a635bd7353afcddabcfafab9422b23))

## [0.112.0](https://github.com/propeller-heads/tycho-indexer/compare/0.111.1...0.112.0) (2025-11-14)


### Features

* improve token retrieval with concurrent paginated requests ([#771](https://github.com/propeller-heads/tycho-indexer/issues/771)) ([a5a7bc6](https://github.com/propeller-heads/tycho-indexer/commit/a5a7bc6fd30c2709762ba2d8dac147feec021515))
* make concurrency limit configurable in `get_all_tokens` ([1103dac](https://github.com/propeller-heads/tycho-indexer/commit/1103dacb639148c9d74af721ce5aaf5972fc1798))

## [0.111.1](https://github.com/propeller-heads/tycho-indexer/compare/0.111.0...0.111.1) (2025-11-14)


### Bug Fixes

* address errors in swagger API ([#733](https://github.com/propeller-heads/tycho-indexer/issues/733)) ([1d5bc57](https://github.com/propeller-heads/tycho-indexer/commit/1d5bc574355f62d48a817fd8ebd9444c62155bd1))
* adjust schema definitions and resolve the swagger UI errors ([5ee04ee](https://github.com/propeller-heads/tycho-indexer/commit/5ee04eedb35bd723c2aa8c35ddc6ad618f980205))

## [0.111.0](https://github.com/propeller-heads/tycho-indexer/compare/0.110.0...0.111.0) (2025-11-14)


### Features

* major refactor of `tycho-ethereum` ([#742](https://github.com/propeller-heads/tycho-indexer/issues/742)) ([ab16908](https://github.com/propeller-heads/tycho-indexer/commit/ab169081cd1f54fb1854e420dc2225a21dd47b09))
* make `max_storage_slot_batch_size` configurable via environment variable in `BatchingConfig` ([ed88c90](https://github.com/propeller-heads/tycho-indexer/commit/ed88c905bb42a2ecf4182cdbc47262446f959d8a))


### Bug Fixes

* adjust the tracer tests that were added on main to match the refactored version of tycho ethereum ([21fe442](https://github.com/propeller-heads/tycho-indexer/commit/21fe4425b36dd868a51f344859007337160e13f2))
* correct JSON-RPC response IDs in entrypoint tracer tests ([9f87dde](https://github.com/propeller-heads/tycho-indexer/commit/9f87ddee65038565a82de9a1dcf60a9fda5f37ac))
* create a dedicated trace rpc client consistent with the previous design. Additionally, streamline the `EVMEntrypointService` initialization of an unnecessary Result wrapping ([91c4f5d](https://github.com/propeller-heads/tycho-indexer/commit/91c4f5d2f5d0767991b17d1f95192039a7304875))
* fix compilation issues ([a83a59a](https://github.com/propeller-heads/tycho-indexer/commit/a83a59a5d69446346efd0100ab70ce2cbf7712f1))
* handle `MissingBatchResponse` errors in RPC operations and improve error messages to fix test failing ([505f792](https://github.com/propeller-heads/tycho-indexer/commit/505f79258e905e856e8b7efaed7d503eb4cfda68))
* replace placeholder logic with `format!` for constructing JSON-RPC response in tracer tests ([797f420](https://github.com/propeller-heads/tycho-indexer/commit/797f4209f94790f04822cf139a5773418a9133d3))
* use dynamic `self.chain` instead of hardcoded `Chain::Ethereum` in block processing logic ([0445a3c](https://github.com/propeller-heads/tycho-indexer/commit/0445a3cfd53f1cd9dfe1b23fbbc741f5d972fde5))

## [0.110.0](https://github.com/propeller-heads/tycho-indexer/compare/0.109.2...0.110.0) (2025-11-13)


### Features

* rename component to params link table ([bdac794](https://github.com/propeller-heads/tycho-indexer/commit/bdac794efc7f3a52e8d8f1d6dea53bbc642f0c8f))
* utilise component to params link table to fetch only relevant params per component ([#775](https://github.com/propeller-heads/tycho-indexer/issues/775)) ([90acaa5](https://github.com/propeller-heads/tycho-indexer/commit/90acaa5dab13863925e295d2d22f9caf3667d1e6))


### Bug Fixes

* fetch only directly linked params per component ([095061b](https://github.com/propeller-heads/tycho-indexer/commit/095061b0f24ed730d1c2347b035139f9377da85c))

## [0.109.2](https://github.com/propeller-heads/tycho-indexer/compare/0.109.1...0.109.2) (2025-11-13)


### Bug Fixes

* prevent reqwest enabling compression by default ([1f55643](https://github.com/propeller-heads/tycho-indexer/commit/1f55643fc90d2e2fd2afad88d728968c340cf5ad))
* prevent reqwest enabling compression by default ([#772](https://github.com/propeller-heads/tycho-indexer/issues/772)) ([052f5d0](https://github.com/propeller-heads/tycho-indexer/commit/052f5d0e8f1587dd9d7fa7c3bbde43142632bc8c))

## [0.109.1](https://github.com/propeller-heads/tycho-indexer/compare/0.109.0...0.109.1) (2025-11-12)

## [0.109.0](https://github.com/propeller-heads/tycho-indexer/compare/0.108.0...0.109.0) (2025-11-07)


### Features

* add a way to quickly configure storage batch size ([e6994b8](https://github.com/propeller-heads/tycho-indexer/commit/e6994b8b04a648e3bd150db487837cb273d49354))
* add a way to quickly configure storage batch size ([#770](https://github.com/propeller-heads/tycho-indexer/issues/770)) ([29a0b4f](https://github.com/propeller-heads/tycho-indexer/commit/29a0b4f811896ed58fc94800fd7df1a72641b932))

## [0.108.0](https://github.com/propeller-heads/tycho-indexer/compare/0.107.1...0.108.0) (2025-11-07)


### Features

* add client support for both `ws` and `rpc` compression ([#753](https://github.com/propeller-heads/tycho-indexer/issues/753)) ([fb0f702](https://github.com/propeller-heads/tycho-indexer/commit/fb0f702c91a41c20ae5c75b4e3f523023dbcb328))
* add configurable options and zstd compression support to `HttpRPCClient` and WebSocket subscriptions ([c9d1ae2](https://github.com/propeller-heads/tycho-indexer/commit/c9d1ae24e84ebb100c5374374ffa8d5147786b35))

## [0.107.1](https://github.com/propeller-heads/tycho-indexer/compare/0.107.0...0.107.1) (2025-11-07)


### Bug Fixes

* **account_extractor:** gracefully handle null storage responses ([6a63a6c](https://github.com/propeller-heads/tycho-indexer/commit/6a63a6cf1bf408fb42a7710e743a200061564577))
* **account_extractor:** gracefully handle null storage responses ([#769](https://github.com/propeller-heads/tycho-indexer/issues/769)) ([cbb4a4f](https://github.com/propeller-heads/tycho-indexer/commit/cbb4a4f278a8c44bc4d5e5d2f3c512808af1245f))
* handle null storage value in storage fetch response ([789fe2e](https://github.com/propeller-heads/tycho-indexer/commit/789fe2eff4ded788cd9da92e812662d68b4976f0))

## [0.107.0](https://github.com/propeller-heads/tycho-indexer/compare/0.106.0...0.107.0) (2025-11-07)


### Features

* Call all account_extractor futures together ([357bbe9](https://github.com/propeller-heads/tycho-indexer/commit/357bbe98babce6f1149712261099a31bc8a2090a))
* sequentially process storage futures instead of concurrently ([1bc92e4](https://github.com/propeller-heads/tycho-indexer/commit/1bc92e4fbb9200948771f5ce229771dd60549c88))


### Bug Fixes

* Fix batch account storage requests handling ([#766](https://github.com/propeller-heads/tycho-indexer/issues/766)) ([66f57d7](https://github.com/propeller-heads/tycho-indexer/commit/66f57d7159687f0d2e0b686d22e2963d8d98d33d))
* Fix batch vec initialization by recreating it for every batch ([2d7b2cb](https://github.com/propeller-heads/tycho-indexer/commit/2d7b2cb9563ec8d45cb7ae16a81e2fcd707d8418))

## [0.106.0](https://github.com/propeller-heads/tycho-indexer/compare/0.105.4...0.106.0) (2025-11-06)


### Features

* Add custom bytecode for Unichain V4 MiniRouter ([af86232](https://github.com/propeller-heads/tycho-indexer/commit/af862328a8111fd4b167e7234c3070afa1eb1332))
* Add custom bytecode for Unichain V4 MiniRouter ([#765](https://github.com/propeller-heads/tycho-indexer/issues/765)) ([6b585d8](https://github.com/propeller-heads/tycho-indexer/commit/6b585d892108f9a1beea04bad32966de54d79cf3))

## [0.105.4](https://github.com/propeller-heads/tycho-indexer/compare/0.105.3...0.105.4) (2025-11-06)

## [0.105.3](https://github.com/propeller-heads/tycho-indexer/compare/0.105.2...0.105.3) (2025-11-06)

## [0.105.2](https://github.com/propeller-heads/tycho-indexer/compare/0.105.1...0.105.2) (2025-11-06)


### Bug Fixes

* use a correct tracing router address ([a3b2f8a](https://github.com/propeller-heads/tycho-indexer/commit/a3b2f8a227be861e8712bef673bdb6cdbf75d7ad))
* use a correct tracing router address ([#760](https://github.com/propeller-heads/tycho-indexer/issues/760)) ([298d398](https://github.com/propeller-heads/tycho-indexer/commit/298d398dc6d403530ff733c7a7091f6780add549))

## [0.105.1](https://github.com/propeller-heads/tycho-indexer/compare/0.105.0...0.105.1) (2025-11-06)

## [0.105.0](https://github.com/propeller-heads/tycho-indexer/compare/0.104.1...0.105.0) (2025-11-06)


### Features

* add dedicated UniswapV4Hooks dci plugin config type ([9d1f3cc](https://github.com/propeller-heads/tycho-indexer/commit/9d1f3cc42c099bcc98e1167e62b0b14c6ba45182))
* make dci blacklist addresses configurable ([8e1db98](https://github.com/propeller-heads/tycho-indexer/commit/8e1db9826086bfcb82527c33eb58f786aca262df))
* make uniswap v4 hooks DCI plugin chain agnostic ([#756](https://github.com/propeller-heads/tycho-indexer/issues/756)) ([95257d3](https://github.com/propeller-heads/tycho-indexer/commit/95257d3f2ecfe6159c93fb422952f0c3fd7c3cf9))
* set trace router address to hardcoded random address ([27ad55c](https://github.com/propeller-heads/tycho-indexer/commit/27ad55ccd722606e76e70e70ba3493f25bf53f31))


### Bug Fixes

* argument order of usv4 hook dci creation ([208c6c9](https://github.com/propeller-heads/tycho-indexer/commit/208c6c9b7a369e48d597f4284857933b17689e01))

## [0.104.1](https://github.com/propeller-heads/tycho-indexer/compare/0.104.0...0.104.1) (2025-11-05)


### Bug Fixes

* Decrease max batch size on account extractor ([16c477b](https://github.com/propeller-heads/tycho-indexer/commit/16c477be24efc4e67b6d65a88c3f779725bc0b0a))
* Decrease max batch size on account extractor ([#758](https://github.com/propeller-heads/tycho-indexer/issues/758)) ([fd4524d](https://github.com/propeller-heads/tycho-indexer/commit/fd4524d60a196b845a369242afa48090e89e43aa))

## [0.104.0](https://github.com/propeller-heads/tycho-indexer/compare/0.103.1...0.104.0) (2025-11-05)


### Features

* Add ability to register default Hook Orchestrator ([1b1b5c9](https://github.com/propeller-heads/tycho-indexer/commit/1b1b5c9a00a15a6d9c2cd1781a3d774a67f1fb7b))
* Enriches component metadata with balance updates ([7c78ef7](https://github.com/propeller-heads/tycho-indexer/commit/7c78ef71962d87bb0b9719e2c4ee423d75e48c1f))
* Index all composable hooks ([#746](https://github.com/propeller-heads/tycho-indexer/issues/746)) ([a90ec11](https://github.com/propeller-heads/tycho-indexer/commit/a90ec11d0e510aa967ff3a3b06c6f0018d5c4e6d))
* Move the metadata enrichment logic to the hook orchestrator ([bc842c3](https://github.com/propeller-heads/tycho-indexer/commit/bc842c38020d0e00b5280da83ae9c06e85b0e22b))

## [0.103.1](https://github.com/propeller-heads/tycho-indexer/compare/0.103.0...0.103.1) (2025-11-05)

## [0.103.0](https://github.com/propeller-heads/tycho-indexer/compare/0.102.0...0.103.0) (2025-11-05)


### Features

* add zstd compression support for WebSocket subscriptions ([4cf8256](https://github.com/propeller-heads/tycho-indexer/commit/4cf8256e77e97625060d5ec439a9b8190e5d0891))
* changed `CompressionError` handling for WebSocket communication from retry to fatal ([4a469bf](https://github.com/propeller-heads/tycho-indexer/commit/4a469bfd2d7677e07fe7b5a01599ceb18585bce2))
* enable zstd compression support in `tycho-indexer` ws ([#749](https://github.com/propeller-heads/tycho-indexer/issues/749)) ([2e2e3d9](https://github.com/propeller-heads/tycho-indexer/commit/2e2e3d99fe4626366fea4c03aa855b3946183b9a))

## [0.102.0](https://github.com/propeller-heads/tycho-indexer/compare/0.101.4...0.102.0) (2025-11-05)


### Features

* enable zstd compression support in `tycho-indexer` HTTP responses and add tests for compression behavior ([50be5b5](https://github.com/propeller-heads/tycho-indexer/commit/50be5b5314df36bf9444ad8c94453467c899204c))
* enable zstd compression support in `tycho-indexer` rpc ([#748](https://github.com/propeller-heads/tycho-indexer/issues/748)) ([ae13a7d](https://github.com/propeller-heads/tycho-indexer/commit/ae13a7d4e20a160284c6181f8950246820e73375))

## [0.101.4](https://github.com/propeller-heads/tycho-indexer/compare/0.101.3...0.101.4) (2025-11-05)

## [0.101.3](https://github.com/propeller-heads/tycho-indexer/compare/0.101.2...0.101.3) (2025-11-04)


### Bug Fixes

* Fix tracer batch request response parsing order ([a5fb8d3](https://github.com/propeller-heads/tycho-indexer/commit/a5fb8d3846eeb35bee228c631d8577f9d7d339f4))
* Fix tracer batch request response parsing order ([#752](https://github.com/propeller-heads/tycho-indexer/issues/752)) ([f7500bf](https://github.com/propeller-heads/tycho-indexer/commit/f7500bff4e77da92e821254177ec4dbe4ed34f7a))

## [0.101.2](https://github.com/propeller-heads/tycho-indexer/compare/0.101.1...0.101.2) (2025-11-04)


### Bug Fixes

* BlockParam creation in synchronizer ([dc797c4](https://github.com/propeller-heads/tycho-indexer/commit/dc797c4b55ca8f316885ea635c0e37dfda4ca558))
* BlockParam creation in synchronizer ([#754](https://github.com/propeller-heads/tycho-indexer/issues/754)) ([1658a74](https://github.com/propeller-heads/tycho-indexer/commit/1658a7426c53d25cda6ec0421924e9dbe20464ff))

## [0.101.1](https://github.com/propeller-heads/tycho-indexer/compare/0.101.0...0.101.1) (2025-11-04)


### Bug Fixes

* Allowance slot calculation - try next slot on error ([cdafeb5](https://github.com/propeller-heads/tycho-indexer/commit/cdafeb5854c41bea0a733a52e3d52103db9e4b55))
* Allowance slot calculation - try next slot on error ([#750](https://github.com/propeller-heads/tycho-indexer/issues/750)) ([7619036](https://github.com/propeller-heads/tycho-indexer/commit/7619036ad7c26253b73173a421e322c67da8e16b))

## [0.101.0](https://github.com/propeller-heads/tycho-indexer/compare/0.100.1...0.101.0) (2025-11-03)


### Features

* Better RPC get_snapshots organization ([5451349](https://github.com/propeller-heads/tycho-indexer/commit/54513492302d7b85bc4eac056fdbd3c68502a4b7))
* Expose get_snapshots in RPC client ([1f9e702](https://github.com/propeller-heads/tycho-indexer/commit/1f9e70277f533941ba295bf5e9ac2bd82210acc9))
* Expose get_snapshots in RPC client ([#743](https://github.com/propeller-heads/tycho-indexer/issues/743)) ([cfa8959](https://github.com/propeller-heads/tycho-indexer/commit/cfa89593b3d4eb1adbe8cb2d936d5d42b9dbc17e))
* get_snapshots takes SnapshotRequestBody as input ([bd8b2ea](https://github.com/propeller-heads/tycho-indexer/commit/bd8b2eab775da15f59d37f76c10f77d46b39ed31))
* Move chunk_size and concurrency to get_snapshots input ([b153090](https://github.com/propeller-heads/tycho-indexer/commit/b1530907d61ab490bcec828ddfbfdbe42a1588d8))
* Use references in ShapshotParameters ([8e966be](https://github.com/propeller-heads/tycho-indexer/commit/8e966beead2983911997d42e45f70b6122ea9e4f))


### Bug Fixes

* Test fixes after get_snapshots moved to RPC ([18437d6](https://github.com/propeller-heads/tycho-indexer/commit/18437d6f6406b571a98bf5b7d4c25ad91c003c5f))

## [0.100.1](https://github.com/propeller-heads/tycho-indexer/compare/0.100.0...0.100.1) (2025-10-30)


### Bug Fixes

* Balance + Allowance slot calculation ([abc5a94](https://github.com/propeller-heads/tycho-indexer/commit/abc5a940f68cfb86d7d96ef99f3dd832b880c636))
* Balance + Allowance slot calculation ([#725](https://github.com/propeller-heads/tycho-indexer/issues/725)) ([3cd424f](https://github.com/propeller-heads/tycho-indexer/commit/3cd424fc58079cce93ede8492d7908fcd19a4e2d))
* instead of choosing last slot, use same balance back as before ([facc5e9](https://github.com/propeller-heads/tycho-indexer/commit/facc5e9868a06c31a4c6f62b6d251b3fcf501482))

## [0.100.0](https://github.com/propeller-heads/tycho-indexer/compare/0.99.2...0.100.0) (2025-10-30)


### Features

* Add a cap on how much TracingParams are retried ([62671fb](https://github.com/propeller-heads/tycho-indexer/commit/62671fb20aad5cce2664735e9fbacffc908b0236))
* move params_to_retry identification to separate fn ([655e0f9](https://github.com/propeller-heads/tycho-indexer/commit/655e0f9ce0d066656bd3e3226489c0acdae95fef))
* Retrigger on updates of untraced TracingParams ([#728](https://github.com/propeller-heads/tycho-indexer/issues/728)) ([6de6644](https://github.com/propeller-heads/tycho-indexer/commit/6de66445dca8a4a041b80edffd88abeb68464e9d))
* Rollback using EntryPointWithTracingParams as cache key ([2c04cb6](https://github.com/propeller-heads/tycho-indexer/commit/2c04cb638a0c4908a199ed5bdb6ffebff84d3807))
* Update DCI Cache to keep track of TraceParams without results ([706f34a](https://github.com/propeller-heads/tycho-indexer/commit/706f34a654e4e4fd749d76a90ace052b7f7388a8))
* Update DCI to retry on changed Components that had failed tracing ([625b475](https://github.com/propeller-heads/tycho-indexer/commit/625b475d56204d8f5890ba0f5f45599bde36da7a))
* Use EntryPointWithTracingParams as cache key ([17d1a47](https://github.com/propeller-heads/tycho-indexer/commit/17d1a4771c1c8dc32c4209ff5c452326d203b402))

## [0.99.2](https://github.com/propeller-heads/tycho-indexer/compare/0.99.1...0.99.2) (2025-10-28)


### Bug Fixes

* erc20 abi panicking on big decimals values ([#744](https://github.com/propeller-heads/tycho-indexer/issues/744)) ([be07e3b](https://github.com/propeller-heads/tycho-indexer/commit/be07e3b882ea05d5be188e81e9d3a48fc540826e))
* fix erc20 abi panicking on big decimals values ([0fe3bdb](https://github.com/propeller-heads/tycho-indexer/commit/0fe3bdb49436b99a46f5c1a13fbd10dfcc093d5c))

## [0.99.1](https://github.com/propeller-heads/tycho-indexer/compare/0.99.0...0.99.1) (2025-10-28)


### Bug Fixes

* reschedule DB cronjobs ([1c123f0](https://github.com/propeller-heads/tycho-indexer/commit/1c123f0266f389b721c69d8d89fa70c67eafa5c2))
* reschedule DB cronjobs ([#740](https://github.com/propeller-heads/tycho-indexer/issues/740)) ([cc4256a](https://github.com/propeller-heads/tycho-indexer/commit/cc4256abcc8176d1eac4a5d2b72ec3ec11c7fcbf))

## [0.99.0](https://github.com/propeller-heads/tycho-indexer/compare/0.98.1...0.99.0) (2025-10-22)


### Features

* optimize cloning instead of expensive `msg`, only clone `msg.header` ([6ff30ba](https://github.com/propeller-heads/tycho-indexer/commit/6ff30ba3dcdd3b8f89ef3555c4fbde7a6222207d))


### Bug Fixes

* catch missed error handling in message printer of `cli.rs` ([6f8b4fb](https://github.com/propeller-heads/tycho-indexer/commit/6f8b4fbb0e73ae2f408e727bc6dc9df0d09d2d2c))
* correct typo in `deltas.rs` doc comments ([4134115](https://github.com/propeller-heads/tycho-indexer/commit/413411584ed391c35fc8c593c10a822db51cd0f7))
* handle CLI errors cleanly in `main.rs` ([6e96ca5](https://github.com/propeller-heads/tycho-indexer/commit/6e96ca5bb053ff3a8f62d11435125fc42e73e747))
* improve error handling for task monitoring in `cli.rs` ([7d97eac](https://github.com/propeller-heads/tycho-indexer/commit/7d97eacdaf04521702d8e8356df298da9350b466))
* incorrect `block_history` usage by replacing it with `new_block_history` in `feed/mod.rs` ([eedd967](https://github.com/propeller-heads/tycho-indexer/commit/eedd9675aef73a3b111acb21801b8edc19708ddc))
* remove unreachable error branches in `stream.rs` ([6e9cc37](https://github.com/propeller-heads/tycho-indexer/commit/6e9cc3755f7a010846ee579b25551fc7d241a5fa))
* simplify error handling in `handle_error_for_backoff` ([1bb6ae5](https://github.com/propeller-heads/tycho-indexer/commit/1bb6ae5e11f41e2bdf95e8e1c08311a92001ec4d))

## [0.98.1](https://github.com/propeller-heads/tycho-indexer/compare/0.98.0...0.98.1) (2025-10-21)


### Bug Fixes

* bug reporting 0 blocks sync rate ([d6df0f1](https://github.com/propeller-heads/tycho-indexer/commit/d6df0f1f2c8430efe71d1879a664d500b28d4a92))
* bug reporting 0 blocks sync rate ([#737](https://github.com/propeller-heads/tycho-indexer/issues/737)) ([9a82f93](https://github.com/propeller-heads/tycho-indexer/commit/9a82f9358322d10e7e9f3a2b08761154e407dd06))

## [0.98.0](https://github.com/propeller-heads/tycho-indexer/compare/0.97.0...0.98.0) (2025-10-17)


### Features

* add cache entry count metric to RPC monitoring ([b6eb0b7](https://github.com/propeller-heads/tycho-indexer/commit/b6eb0b7b23866009f5d29eea82a7e89db80408e0))

## [0.97.0](https://github.com/propeller-heads/tycho-indexer/compare/0.96.2...0.97.0) (2025-10-16)


### Features

* logging middleware ([#732](https://github.com/propeller-heads/tycho-indexer/issues/732)) ([6624db9](https://github.com/propeller-heads/tycho-indexer/commit/6624db9b628e6c721ba381827f574358db1d3add))

## [0.96.2](https://github.com/propeller-heads/tycho-indexer/compare/0.96.1...0.96.2) (2025-10-16)


### Bug Fixes

* RPC cache weighting and tidy memory metrics ([#731](https://github.com/propeller-heads/tycho-indexer/issues/731)) ([40a21f0](https://github.com/propeller-heads/tycho-indexer/commit/40a21f0d2ed29f20154d69389db15c9488f34f3b))

## [0.96.1](https://github.com/propeller-heads/tycho-indexer/compare/0.96.0...0.96.1) (2025-10-13)


### Bug Fixes

* Revert "chore: monitoring and logging ([#723](https://github.com/propeller-heads/tycho-indexer/issues/723))" ([#730](https://github.com/propeller-heads/tycho-indexer/issues/730)) ([003656d](https://github.com/propeller-heads/tycho-indexer/commit/003656dc567e53cd6943d9b1089962425d24f08c))


### Reverts

* Revert "chore: monitoring and logging (#723)" ([d2b7406](https://github.com/propeller-heads/tycho-indexer/commit/d2b7406885a66159cecede50057778c8161b4f58)), closes [#723](https://github.com/propeller-heads/tycho-indexer/issues/723)

## [0.96.0](https://github.com/propeller-heads/tycho-indexer/compare/0.95.2...0.96.0) (2025-10-13)


### Features

* integrate `deepsize` for memory usage reporting ([#729](https://github.com/propeller-heads/tycho-indexer/issues/729)) ([b194f84](https://github.com/propeller-heads/tycho-indexer/commit/b194f8424290548da36b7f2f0bb303ef5e901337))

## [0.95.2](https://github.com/propeller-heads/tycho-indexer/compare/0.95.1...0.95.2) (2025-10-10)

## [0.95.1](https://github.com/propeller-heads/tycho-indexer/compare/0.95.0...0.95.1) (2025-10-10)

## [0.95.0](https://github.com/propeller-heads/tycho-indexer/compare/0.94.1...0.95.0) (2025-10-09)


### Features

* add bsc chain ([a8d3973](https://github.com/propeller-heads/tycho-indexer/commit/a8d39731e51115a081c23ae8224b18a8c5b2f780))
* add bsc chain ([#724](https://github.com/propeller-heads/tycho-indexer/issues/724)) ([0a8d4bf](https://github.com/propeller-heads/tycho-indexer/commit/0a8d4bfc31c5345867b6f9c06fb4cdd47f02abec))


### Bug Fixes

* function name typo ([e8da824](https://github.com/propeller-heads/tycho-indexer/commit/e8da824904e3325c685fc7b85242e4d3f02d62b6))

## [0.94.1](https://github.com/propeller-heads/tycho-indexer/compare/0.94.0...0.94.1) (2025-10-08)

## [0.94.0](https://github.com/propeller-heads/tycho-indexer/compare/0.93.1...0.94.0) (2025-10-07)


### Features

* make RPC retry config more permissive ([101325f](https://github.com/propeller-heads/tycho-indexer/commit/101325f5857b04ad954a198ddc26e5267e34b006))
* make RPC retry config more permissive ([#717](https://github.com/propeller-heads/tycho-indexer/issues/717)) ([e322b5c](https://github.com/propeller-heads/tycho-indexer/commit/e322b5c8292537587f8bcc5ae1ca5cdf68e826cc))

## [0.93.1](https://github.com/propeller-heads/tycho-indexer/compare/0.93.0...0.93.1) (2025-10-07)

## [0.93.0](https://github.com/propeller-heads/tycho-indexer/compare/0.92.1...0.93.0) (2025-10-07)


### Features

* add native balance tracking in DCI ([55edb21](https://github.com/propeller-heads/tycho-indexer/commit/55edb2188552f2f80cffa109d80cb6e2b6218c71))
* add native balance tracking in DCI ([#721](https://github.com/propeller-heads/tycho-indexer/issues/721)) ([247525f](https://github.com/propeller-heads/tycho-indexer/commit/247525f90cd241e0eb151a8175c9126636aefcde))

## [0.92.1](https://github.com/propeller-heads/tycho-indexer/compare/0.92.0...0.92.1) (2025-10-02)


### Bug Fixes

* make new component tokens available to blacklist ([23e21ed](https://github.com/propeller-heads/tycho-indexer/commit/23e21ed00b9e4ed175c4526367155cdfc79433c5))
* make new component tokens available to blacklist ([#720](https://github.com/propeller-heads/tycho-indexer/issues/720)) ([f686d77](https://github.com/propeller-heads/tycho-indexer/commit/f686d770fbe1da43196592ec7358cb3bdd060ea0))

## [0.92.0](https://github.com/propeller-heads/tycho-indexer/compare/0.91.2...0.92.0) (2025-10-02)


### Features

* add configurable batch commit threshold for extractors ([#712](https://github.com/propeller-heads/tycho-indexer/issues/712)) ([635a3a6](https://github.com/propeller-heads/tycho-indexer/commit/635a3a6d164126c7252f9b43ab82f96296c4af45))

## [0.91.2](https://github.com/propeller-heads/tycho-indexer/compare/0.91.1...0.91.2) (2025-10-01)


### Bug Fixes

* support configuring `substreams_api_token` via CLI and instead of only env variables ([f8b1ece](https://github.com/propeller-heads/tycho-indexer/commit/f8b1ece18db7ce710ebd3c27e9e88ae33576e480))
* support configuring `substreams_api_token` via CLI and instead of only env variables ([#716](https://github.com/propeller-heads/tycho-indexer/issues/716)) ([f7dfb24](https://github.com/propeller-heads/tycho-indexer/commit/f7dfb2408746d9ce3808e7926f96eaf91c033182))

## [0.91.1](https://github.com/propeller-heads/tycho-indexer/compare/0.91.0...0.91.1) (2025-09-30)


### Bug Fixes

* correctly parse token balances in token-analyzer ([7ebb91d](https://github.com/propeller-heads/tycho-indexer/commit/7ebb91dad827fe72780ad83d22284cbae061b560))
* correctly parse token balances in token-analyzer ([#715](https://github.com/propeller-heads/tycho-indexer/issues/715)) ([c31f74e](https://github.com/propeller-heads/tycho-indexer/commit/c31f74e28d61c4bb95ee271e8eb0db68b8835a25))

## [0.91.0](https://github.com/propeller-heads/tycho-indexer/compare/0.90.0...0.91.0) (2025-09-30)


### Features

* Remove dependency on ethers, contracts, ethrpc and ethcontract ([0e798bf](https://github.com/propeller-heads/tycho-indexer/commit/0e798bfbc4e87fd7b9268e10feb46dbbb0bb1c5b))
* Remove dependency on ethers, contracts, ethrpc and ethcontract ([#713](https://github.com/propeller-heads/tycho-indexer/issues/713)) ([043d774](https://github.com/propeller-heads/tycho-indexer/commit/043d774f206620462c1395c7c3945d2a6c941b71))

## [0.90.0](https://github.com/propeller-heads/tycho-indexer/compare/0.89.0...0.90.0) (2025-09-29)


### Features

* Client stability improvements ([#711](https://github.com/propeller-heads/tycho-indexer/issues/711)) ([4a87809](https://github.com/propeller-heads/tycho-indexer/commit/4a87809d5ab09c5eebf5f116c849989f534aaf90))
* correctly deal with advanced synchronizers ([cc9bdce](https://github.com/propeller-heads/tycho-indexer/commit/cc9bdce0dadbe093ef7bfb7d5560cf0f20753bb7))
* keep stale protocol streams ([d6837dd](https://github.com/propeller-heads/tycho-indexer/commit/d6837dddfc4083aa57b85cb13d4c46cc4777073e))
* skip snapshots on quick recoveries ([1648362](https://github.com/propeller-heads/tycho-indexer/commit/1648362bf944c94c6143e4a78c0289191ad1cb86))
* skip syncing extractors messages ([e272e70](https://github.com/propeller-heads/tycho-indexer/commit/e272e70a57e1dd3894c4cee71031a8ad672bcd74))


### Bug Fixes

* avoid unsubscribing multiple times ([7a23165](https://github.com/propeller-heads/tycho-indexer/commit/7a2316592babd431cd6cb56a9e972017b138b19e))

## [0.89.0](https://github.com/propeller-heads/tycho-indexer/compare/0.88.1...0.89.0) (2025-09-26)


### Features

* add `get_oldest_block` method in reorg buffer ([913ee16](https://github.com/propeller-heads/tycho-indexer/commit/913ee1605a261738c012f92bf9c3ce2a1efea941))
* decouple `ReorgBuffer` db commit tracking from finality ([#710](https://github.com/propeller-heads/tycho-indexer/issues/710)) ([a969a82](https://github.com/propeller-heads/tycho-indexer/commit/a969a82dd99d428083306497981bb6e19cea0a0a))
* have the extractor set the `db_committed_upto_block_height` ([711d80b](https://github.com/propeller-heads/tycho-indexer/commit/711d80bb3a3827846d2236379aa42bdd3543ea88))
* rework reorg buffer to track committed height independently of finality ([fd676f9](https://github.com/propeller-heads/tycho-indexer/commit/fd676f9a0d9dfb654328f025a245e6d9085a5c4f))


### Bug Fixes

* adjust revert-finalized height to equal to last not first purged block and improve error handling ([e5982d5](https://github.com/propeller-heads/tycho-indexer/commit/e5982d5d6749a3534d7acbf35f38eaf0230b3064))

## [0.88.1](https://github.com/propeller-heads/tycho-indexer/compare/0.88.0...0.88.1) (2025-09-25)

## [0.88.0](https://github.com/propeller-heads/tycho-indexer/compare/0.87.0...0.88.0) (2025-09-25)


### Features

* add `RPCMetadataProvider` for batch processing of RPC requests. ([286a0ec](https://github.com/propeller-heads/tycho-indexer/commit/286a0ec6d801a2d3e6bbaa8d139cbc66c8c65226))
* Add AllowanceSlotDetector ([8f9f3f9](https://github.com/propeller-heads/tycho-indexer/commit/8f9f3f95214255f0bc06c7656f136e2858e064d5))
* Add AllowanceSlotDetector ([#698](https://github.com/propeller-heads/tycho-indexer/issues/698)) ([ca7546b](https://github.com/propeller-heads/tycho-indexer/commit/ca7546b0ff6f1a4a9ef2fd56cf3dd7bff3c0016f))
* add back tracer.rs ([f8b4d54](https://github.com/propeller-heads/tycho-indexer/commit/f8b4d545583aa2f8f8bc4be91f85dd6923eb0efe))
* Add Balance overrides to Entrypoint Generator ([88df98b](https://github.com/propeller-heads/tycho-indexer/commit/88df98b0300e59ba104d877fe9ddf1c25cd9655d))
* add component pausing in `hook_dci` ([231a65e](https://github.com/propeller-heads/tycho-indexer/commit/231a65e6653dda788f34c8463148be291892a85d))
* add custom errors for improved debugging and handling ([289b34d](https://github.com/propeller-heads/tycho-indexer/commit/289b34dbbbf1cf2ccfd060fe51bc0fa624ece7bd))
* Add Display implementation for EntryPointWithTracingParams ([ca4c030](https://github.com/propeller-heads/tycho-indexer/commit/ca4c03010c61f878236e5a4dafca77e4ce408946))
* Add Display implementation for StorageSnapshotRequest ([cd4434a](https://github.com/propeller-heads/tycho-indexer/commit/cd4434aa9580af8bd3e41a392f09bc7bbfe3cdae))
* Add Grafana stack to docker-compose.yaml ([3f553b2](https://github.com/propeller-heads/tycho-indexer/commit/3f553b2c9404de9aeb0925643c0100945b2afd25))
* Add integration tests and debug logs ([7bcc400](https://github.com/propeller-heads/tycho-indexer/commit/7bcc4003930efaa68ea29a26726412a0cf92fee0))
* add logic to pause components on tracing failures ([7a00b5f](https://github.com/propeller-heads/tycho-indexer/commit/7a00b5ff5da454fca9365266a0b85fd9bb3450dc))
* add metadata response parser trait ([1ee35c1](https://github.com/propeller-heads/tycho-indexer/commit/1ee35c1fbf2c77459ba607619d2f189eb53e1f76))
* Add prune_addresses to RPCTracerParams ([014059a](https://github.com/propeller-heads/tycho-indexer/commit/014059a27900b71fda925281ec192588b7f5a8ad))
* Add retry on Metadata RPC calls ([52a6a9a](https://github.com/propeller-heads/tycho-indexer/commit/52a6a9a3160b2c4c66a8436e41c644ec1ed6541b))
* Add retry with exponential backoff for failed RPC calls ([e265a05](https://github.com/propeller-heads/tycho-indexer/commit/e265a05506975f29557d2f1be0a28f610efd95d2))
* Add slot offset to tracing result ([199ce78](https://github.com/propeller-heads/tycho-indexer/commit/199ce78400717c8ebd11aabfc862ebba0e81bbb2))
* add support for hook identifier in hook registries ([6a5f201](https://github.com/propeller-heads/tycho-indexer/commit/6a5f2018863170ed28ed789b663e9f2ce09285fc))
* add support for hooks ([#611](https://github.com/propeller-heads/tycho-indexer/issues/611)) ([a4e6725](https://github.com/propeller-heads/tycho-indexer/commit/a4e6725942def91f5e6a6c43de6d039aeeb7320e))
* Add test initialization for Univ4 DCI ([08ff9cc](https://github.com/propeller-heads/tycho-indexer/commit/08ff9cc474c682c9c993efdb842e7db1fdee4f18))
* add the ability to override state on DCI EntrypointParams ([e008974](https://github.com/propeller-heads/tycho-indexer/commit/e008974a632ae10e2ede7352087d9091565bd27b))
* add tracing to evaluate dci and hook_dci performance ([34f53ed](https://github.com/propeller-heads/tycho-indexer/commit/34f53ed3efaa7809ac62cfd9772fc2973934f80a))
* Add unit tests and improve packed slot detection in detect_retrigger ([3d0ecae](https://github.com/propeller-heads/tycho-indexer/commit/3d0ecae1160e872fe33b963ce4ba0a67de9d4ca8))
* Add V4MiniRouter runtime ([83d571b](https://github.com/propeller-heads/tycho-indexer/commit/83d571bc526d911170013955429fa6b55e2e1501))
* Enhance storage response handling in EVMBatchAccountExtractor ([732041a](https://github.com/propeller-heads/tycho-indexer/commit/732041a9101c913bc283c6e619aef8475ac50c65))
* Expose previous slot value field ([e06039c](https://github.com/propeller-heads/tycho-indexer/commit/e06039c6e7a7eda1dd62792c64b000d8a154674a))
* Expose separate startup timeout for protocols. ([749fb71](https://github.com/propeller-heads/tycho-indexer/commit/749fb711788f883317932563988685c1bd045759))
* extract reason for failed request ([6cc91ea](https://github.com/propeller-heads/tycho-indexer/commit/6cc91ea7b8317203f3e39c41dea16ef029a792be))
* Fix chrono deprecation errors post update ([40a7b39](https://github.com/propeller-heads/tycho-indexer/commit/40a7b39a76a463a613d02de155ebfd16b292d155))
* Fix EntrypointTracingParams index on Database ([ad2af1f](https://github.com/propeller-heads/tycho-indexer/commit/ad2af1f7758c1c999a411be74e81e3eddcfc81fa))
* Handle initialization and errors ([ebe0da2](https://github.com/propeller-heads/tycho-indexer/commit/ebe0da288f659c65f3dd33b3731b762e6e643efd))
* **hook-support:** implement metadata generator for Euler Swap ([a392dc0](https://github.com/propeller-heads/tycho-indexer/commit/a392dc0ff7f87aed8eca697e2649887ef42e6839))
* implement `DefaultUniswapV4HookOrchestrator` ([5375a7d](https://github.com/propeller-heads/tycho-indexer/commit/5375a7de2d74620d95d9bdabdac8a1a6e5ce21f1))
* implement a retry logic in the tracer ([d65b2c6](https://github.com/propeller-heads/tycho-indexer/commit/d65b2c67a1b33decabe800e37e53a6c9c3b18646))
* implement Balance slot detector ([69bab67](https://github.com/propeller-heads/tycho-indexer/commit/69bab67a9640a243c31b82b101d3de1227dadb01))
* Implement default SwapAmountEstimator ([aa8b41d](https://github.com/propeller-heads/tycho-indexer/commit/aa8b41d570db152c67e75fa140cbc9200eaf0864))
* implement Euler metadata parser ([44c52e3](https://github.com/propeller-heads/tycho-indexer/commit/44c52e3ff202e292c65fdfa87885fb391229b10a))
* Implement HookEntrypointGenerator ([f70f7fa](https://github.com/propeller-heads/tycho-indexer/commit/f70f7fa791af1b3c2fca0016df7f56d8392040b0))
* Implement Hooks permission detector ([e3929a4](https://github.com/propeller-heads/tycho-indexer/commit/e3929a486c1209e5ffbe4d69fa4f690872402c65))
* implement metadata orchestrator ([14fa1df](https://github.com/propeller-heads/tycho-indexer/commit/14fa1df171300f32bb2c8eb557b547da1d63c989))
* implement metadata registries ([cfb06f2](https://github.com/propeller-heads/tycho-indexer/commit/cfb06f2f33e2695c22d71bf773976e45001585a6))
* Implement UniwapV4 Hooks DCI with core features ([4c8c71a](https://github.com/propeller-heads/tycho-indexer/commit/4c8c71a9d78ff466cd498cdffea54af9213e1e01))
* improve account extractor logging ([7923ee4](https://github.com/propeller-heads/tycho-indexer/commit/7923ee479bcdb86ce4ca7c18a475eadfb7830d7b))
* Improve logs and instrumentation on dci ([579985f](https://github.com/propeller-heads/tycho-indexer/commit/579985f581830873b427fa19102646d437052363))
* Improve retrigger detection with offset-aware address comparison ([f0b1dbb](https://github.com/propeller-heads/tycho-indexer/commit/f0b1dbb7b270b65e9a77277385f2505e6705bcee))
* introduce a new error type for tracing failure ([3c3a65d](https://github.com/propeller-heads/tycho-indexer/commit/3c3a65d7acc2c97ccde3c77d595b376b274d102e))
* Load Euler hooks from JSON, rename uniswap-v4 protocol system ([e5477ab](https://github.com/propeller-heads/tycho-indexer/commit/e5477ab511dfcb814c1ec2027deadf2f7ec645f3))
* Make AccountDelta code and change private ([5ec44b2](https://github.com/propeller-heads/tycho-indexer/commit/5ec44b2b23396fe679767486b9857e83b909f0f2))
* Make BalanceSlotDetector obligatory and configurable on EntrypointGenerator ([02e8fdd](https://github.com/propeller-heads/tycho-indexer/commit/02e8fdd4c14791cbaddd9649cb9cb17ffd69aefd))
* merge tracing results on inserts ([7a6ff8f](https://github.com/propeller-heads/tycho-indexer/commit/7a6ff8f2a4319ffba9e843086ceff1dd96099207))
* reduce batch size to 50 ([6ea6042](https://github.com/propeller-heads/tycho-indexer/commit/6ea60429a3ce54d6ce892adf4db4c3c4eeb61064))
* reduce time version to fix conflict with tycho-simulation ([0838b85](https://github.com/propeller-heads/tycho-indexer/commit/0838b8506b57a0fcb092b638e1a9f2f8d3c4f787))
* Rename structs and fix StorageOverride usage ([7afba1e](https://github.com/propeller-heads/tycho-indexer/commit/7afba1e26fd23f346cc91dd89929ddaa057685c7))
* Retry on transient rpc error. ([a56d8d9](https://github.com/propeller-heads/tycho-indexer/commit/a56d8d93df5a6fa572094e206d26bf585487d117))
* return separated error on tracing ([40c6ff6](https://github.com/propeller-heads/tycho-indexer/commit/40c6ff6a4fb0310932e5c13d33371b05c5c190fb))
* Track all storage slots on DCI, excluding tokens or blacklist addr ([886b3da](https://github.com/propeller-heads/tycho-indexer/commit/886b3daa7a997d7b80a1413f2a8ea7259fed0722))
* Update balances and limits percentages to cover more cases ([87a09ee](https://github.com/propeller-heads/tycho-indexer/commit/87a09ee0d9f49c08919a3bfe1419b4ee20bc6704))
* Upgrade alloy, contracts, ethrpc, ethcontract ([847177d](https://github.com/propeller-heads/tycho-indexer/commit/847177d80e45c512820128d7590e58085b10b9bd))
* Use BigInt instead of U256 ([4515b0c](https://github.com/propeller-heads/tycho-indexer/commit/4515b0ca6a023f54e354f1c5909b19b2338b7711))
* Use custom contract to fetch Euler limits with the correct values ([#690](https://github.com/propeller-heads/tycho-indexer/issues/690)) ([2d24a09](https://github.com/propeller-heads/tycho-indexer/commit/2d24a093f46decfd50dc8bc709ba48eac5a06480))
* Use hook address for Entrypoint id ([ed251c6](https://github.com/propeller-heads/tycho-indexer/commit/ed251c668ac75f2000e884d88970edf49c54dd49))
* Use specific RPC for tracing ([6f856cb](https://github.com/propeller-heads/tycho-indexer/commit/6f856cb9bf1bf1ba9489b2f16a1bf29b5a0bfadf))
* Use tycho-substreams 0.5.0 ([5e2ab18](https://github.com/propeller-heads/tycho-indexer/commit/5e2ab180e48e6c7bf5c1618673dd388d85b46c71))
* Use unique entrypoint IDs per hook on Entrypoint Generator ([5965541](https://github.com/propeller-heads/tycho-indexer/commit/59655416476351a59ea5c565d9e7c474857dc9f6))
* validate that the found slots actually modify the balance ([410610b](https://github.com/propeller-heads/tycho-indexer/commit/410610bde1d21351bbe1811b0c1e9d9946ba8155))


### Bug Fixes

* adapt dci `extract_tracked_updates` ([ba5d56a](https://github.com/propeller-heads/tycho-indexer/commit/ba5d56a38e57cd1f9c6f1b43535a9403d21799c2))
* Add and use constructor for AccountDelta ([4116686](https://github.com/propeller-heads/tycho-indexer/commit/4116686ce077d8d4d314698e5fdff5c2e00f1adf))
* add prune_addresses to the generated RPCTracerParams ([104098d](https://github.com/propeller-heads/tycho-indexer/commit/104098d0b81447588d08dde8273922c0db98bac6))
* Blacklist permit2 ([13a1cab](https://github.com/propeller-heads/tycho-indexer/commit/13a1cabe360bbb9c91b07f6742507e840219e2d6))
* cargo fmt + test fixes ([ea61492](https://github.com/propeller-heads/tycho-indexer/commit/ea614927b6a339d58d0ec6f873d827b70aaf7773))
* correct tracked_contract cache None semantics ([6f2b241](https://github.com/propeller-heads/tycho-indexer/commit/6f2b241fdbd724153650354cacdfb5a6d98cc2d9))
* correctly merge attributes when inserting "pausing". ([771ad9a](https://github.com/propeller-heads/tycho-indexer/commit/771ad9a98895efc7ce4779a71a733e9149bebcb0))
* DCI logs and traces ([dbacdbc](https://github.com/propeller-heads/tycho-indexer/commit/dbacdbc2c11732d64b1ca2b5c00ff930bf3fb94b))
* detect account dependencies from non-call opcodes in EVM tracer ([ab4f93f](https://github.com/propeller-heads/tycho-indexer/commit/ab4f93fb58825e83d2b44abd9bb206f0594c2b63))
* Do not overwrite Component State when adding Entrypoints ([786f661](https://github.com/propeller-heads/tycho-indexer/commit/786f66101bb11d13a022fe014ed59fd81753df67))
* Enable TLS on Alloy ([153b501](https://github.com/propeller-heads/tycho-indexer/commit/153b501606a5464c859ad538b5a5106590ea8758))
* faulty client rpc test ([49f7953](https://github.com/propeller-heads/tycho-indexer/commit/49f7953ad0da2b4a8a3aef11777707fac32d21ff))
* Fetch new accounts even if they don't have storage slots ([77df048](https://github.com/propeller-heads/tycho-indexer/commit/77df048b394e5832c3c944ecf4f28867573aea71))
* Fetch new storage slots detected after a new tracing ([1a93cbf](https://github.com/propeller-heads/tycho-indexer/commit/1a93cbf5ae1516ffe0bbbd70cd662d506c8f2273))
* fix CI ([c6131a6](https://github.com/propeller-heads/tycho-indexer/commit/c6131a6c928f07d99c33af96127fab6105df1168))
* Fix EulerMetadataGenerator to use hooks address instead of ComponentId ([5947240](https://github.com/propeller-heads/tycho-indexer/commit/5947240d5a5e8d1b16b99b0a2efea9b50a5ec92c))
* Fix Limit entrypoint insertion ([42ec085](https://github.com/propeller-heads/tycho-indexer/commit/42ec085b8484a13015e19f42d27da6a890c1d02c))
* Fix TLS not working after bumping Alloy version ([#706](https://github.com/propeller-heads/tycho-indexer/issues/706)) ([1355379](https://github.com/propeller-heads/tycho-indexer/commit/1355379cfcef553fcb675ab0f7ff726e166eac80))
* Fix token ordering and calldata generation ([0315746](https://github.com/propeller-heads/tycho-indexer/commit/031574621dba13219e79bd61a0376ac75c279a7b))
* fmt & badly closed braces ([994d27d](https://github.com/propeller-heads/tycho-indexer/commit/994d27d9ab84d322c8eeed2afcb5fde9331c47ea))
* Handle unordered tokens on EntrypointGenerator ([66efdf7](https://github.com/propeller-heads/tycho-indexer/commit/66efdf7299b3ac8b15a76797e1dcc6972ba24087))
* Improve interfaces, fix EntrypointId and attributes ([4ffd876](https://github.com/propeller-heads/tycho-indexer/commit/4ffd8768e5d3f14afb9331e89a05f19c83510ef8))
* increase client timeout ([674caf9](https://github.com/propeller-heads/tycho-indexer/commit/674caf9b4e3d05fc855fee02f87f9a880252d901))
* increase default max missed blocks on mainnet ([3114dd6](https://github.com/propeller-heads/tycho-indexer/commit/3114dd6618e933761c3b987e1ef5f381bad03d7a))
* increase heartbeat timeout ([#703](https://github.com/propeller-heads/tycho-indexer/issues/703)) ([93560e9](https://github.com/propeller-heads/tycho-indexer/commit/93560e9af872bb90d9ccb7304b4eb56baff6342f))
* Inject on block Entrypoints instead of only EntrypointParams ([5b3e267](https://github.com/propeller-heads/tycho-indexer/commit/5b3e2679ed89a9c4d2b9c2a29dc394d871c341ae))
* make `TracingResult` deserialization backward compatible ([868202d](https://github.com/propeller-heads/tycho-indexer/commit/868202d5684f8bb38d40b9e0d20092fce724dd5b))
* make `TracingResult` deserialization backward compatible ([#707](https://github.com/propeller-heads/tycho-indexer/issues/707)) ([6695c1e](https://github.com/propeller-heads/tycho-indexer/commit/6695c1edab0aca1ef3d8a6c929b52040862266ee))
* make clippy happy ([8a3fb8d](https://github.com/propeller-heads/tycho-indexer/commit/8a3fb8d6e405b5942d304c12ef686fb31a69a99f))
* Override the correct contract for token balances ([4054c2a](https://github.com/propeller-heads/tycho-indexer/commit/4054c2a38ee482a3ef4c43cba6ff79c2d426724c))
* Post rebase fixes ([7bfada4](https://github.com/propeller-heads/tycho-indexer/commit/7bfada4842015fab783a9124a5f6c3d7a26bb44e))
* prevent entrypoint regeneration for components that were already traced. ([319eef8](https://github.com/propeller-heads/tycho-indexer/commit/319eef87b0e1e59ef393f3e04581e92fe770590d))
* properly handle finality for layers with set values ([bb5c02d](https://github.com/propeller-heads/tycho-indexer/commit/bb5c02df88fc27bf2983cee864b8ef12ccdaf553))
* properly order tokens when parsing euler response ([f058dc8](https://github.com/propeller-heads/tycho-indexer/commit/f058dc803a603d8b93e54d426e6a514b322ecd9e))
* Reduce swap amounts to up to 10% of the reserves ([aef8e5c](https://github.com/propeller-heads/tycho-indexer/commit/aef8e5c17e9ba0754188ec6c028c160ebcc47bd8))
* Reduce the percentages used to generate swap amounts ([1cca1f7](https://github.com/propeller-heads/tycho-indexer/commit/1cca1f72d8e1a533a2fd40f61f74eea6746f5cf3))
* Remove From<StorageKey> implementation ([373cc59](https://github.com/propeller-heads/tycho-indexer/commit/373cc5974adbabe4da253341e6483ed36dfc4b2e))
* remove unnecessary spans ([f83d424](https://github.com/propeller-heads/tycho-indexer/commit/f83d424138aebc06b94399d107f94d190cb3b7c7))
* retry on Balance detector if the call returns an RPC retriable error ([2878e51](https://github.com/propeller-heads/tycho-indexer/commit/2878e51f4d42fcf2ef7256d6a9f18b14c274bd40))
* retry on Balance detector if the call returns an RPC retriable error ([#708](https://github.com/propeller-heads/tycho-indexer/issues/708)) ([b25a266](https://github.com/propeller-heads/tycho-indexer/commit/b25a2661f3bfab33ed7103bbe6cbf8a89c65a48e))
* test_traced_entry_point_display test ([f997b66](https://github.com/propeller-heads/tycho-indexer/commit/f997b66913436ea0f0fa07c0d83ea09ac02542c7))
* Update Entrypoint DB Schema to include external_id on uniqueness validation ([c91ed9b](https://github.com/propeller-heads/tycho-indexer/commit/c91ed9b459c2ea40597f2dd394309ce208113b49))
* wrongly dereferenced offset var ([c0d645d](https://github.com/propeller-heads/tycho-indexer/commit/c0d645d7e00bb3931d6c641ebb565912f3bef638))

## [0.87.0](https://github.com/propeller-heads/tycho-indexer/compare/0.86.0...0.87.0) (2025-09-23)


### Features

* enhance RpcCache with memory size weighing ([d33e6aa](https://github.com/propeller-heads/tycho-indexer/commit/d33e6aa7d02b9ca290c879a87ae92cdc15f39c11))
* enhance RpcCache with memory size weighing ([#700](https://github.com/propeller-heads/tycho-indexer/issues/700)) ([58d352a](https://github.com/propeller-heads/tycho-indexer/commit/58d352a3f56414b9e697d74163c4ba7e318efb40))

## [0.86.0](https://github.com/propeller-heads/tycho-indexer/compare/0.85.0...0.86.0) (2025-09-19)


### Features

* handle end-of-stream as a valid state, instead of as an error ([3463428](https://github.com/propeller-heads/tycho-indexer/commit/34634287f6549168cf2c079b92f71ad099efb0dd))


### Bug Fixes

* create an async_main function so that run_indexer can create its own tokio runtime ([64c7720](https://github.com/propeller-heads/tycho-indexer/commit/64c77200f93d0607f5a62bd78fa7bbb4bfe2503d))

## [0.85.0](https://github.com/propeller-heads/tycho-indexer/compare/0.84.0...0.85.0) (2025-09-18)


### Features

* Expose retry configurations on TychoStreamBuilder ([e677e13](https://github.com/propeller-heads/tycho-indexer/commit/e677e13e9a15bce36925d05cf1c34fdf01122531))
* Expose retry configurations on TychoStreamBuilder ([#695](https://github.com/propeller-heads/tycho-indexer/issues/695)) ([ccbc67d](https://github.com/propeller-heads/tycho-indexer/commit/ccbc67d32eba32c9c9de3ee97d684e20959dbf13))


### Bug Fixes

* reconnection test timing issues. ([780d967](https://github.com/propeller-heads/tycho-indexer/commit/780d967779f1fdab42c7c5f173fca251f058fb6f))

## [0.84.0](https://github.com/propeller-heads/tycho-indexer/compare/0.83.4...0.84.0) (2025-09-18)


### Features

* communicate websocket server errors correctly ([e3b1d1e](https://github.com/propeller-heads/tycho-indexer/commit/e3b1d1e6e3042ce73fba9afbfc8957a5e9758746))
* communicate websocket server errors correctly ([#694](https://github.com/propeller-heads/tycho-indexer/issues/694)) ([75a9a37](https://github.com/propeller-heads/tycho-indexer/commit/75a9a37e066debcb24c74ec6c886e10ceb4c2f79))

## [0.83.4](https://github.com/propeller-heads/tycho-indexer/compare/0.83.3...0.83.4) (2025-09-11)


### Bug Fixes

* prevent race condition in extractors/server startup sequence ([5a1af8e](https://github.com/propeller-heads/tycho-indexer/commit/5a1af8ead6e9eca9906b914a8b81c4b5e13f0da7))
* prevent race condition in extractors/server startup sequence ([#689](https://github.com/propeller-heads/tycho-indexer/issues/689)) ([90023a1](https://github.com/propeller-heads/tycho-indexer/commit/90023a13554a49e09c3e4e84be3c5d2424580506))

## [0.83.3](https://github.com/propeller-heads/tycho-indexer/compare/0.83.2...0.83.3) (2025-09-10)


### Bug Fixes

* Add protocol_system to RunSpkgArgs ([7673d41](https://github.com/propeller-heads/tycho-indexer/commit/7673d41ea2982c8486712fb0ae0bf2a12d847235))
* Add protocol_system to RunSpkgArgs ([#688](https://github.com/propeller-heads/tycho-indexer/issues/688)) ([6afbf17](https://github.com/propeller-heads/tycho-indexer/commit/6afbf17578801d3b14d7a67805c682d3cdd7d3dc))

## [0.83.2](https://github.com/propeller-heads/tycho-indexer/compare/0.83.1...0.83.2) (2025-09-09)


### Bug Fixes

* buffer overflow handling with force unsubscribe ([216ed42](https://github.com/propeller-heads/tycho-indexer/commit/216ed42a67ead3f36ce671e96cd6d7f01c4f018a))
* handle buffer overflow in client ([#686](https://github.com/propeller-heads/tycho-indexer/issues/686)) ([a34668b](https://github.com/propeller-heads/tycho-indexer/commit/a34668b68c3dc7fac5e3892619ae4ab69f19762d))

## [0.83.1](https://github.com/propeller-heads/tycho-indexer/compare/0.83.0...0.83.1) (2025-09-05)


### Bug Fixes

* correctly get all values from cache when needed. ([ebe6ff5](https://github.com/propeller-heads/tycho-indexer/commit/ebe6ff57504722c71c95db77a7b8b5e584c221b9))
* correctly get all values from cache when needed. ([#673](https://github.com/propeller-heads/tycho-indexer/issues/673)) ([b8250fa](https://github.com/propeller-heads/tycho-indexer/commit/b8250fa9dcad90a4b2237c23753b3a158c0aba11))

## [0.83.0](https://github.com/propeller-heads/tycho-indexer/compare/0.82.0...0.83.0) (2025-08-30)


### Features

* add a retry logic for account extraction in DCI ([fc6d226](https://github.com/propeller-heads/tycho-indexer/commit/fc6d22696baf91d123cfc8c7ea08de4093995d95))
* add retry loop around account extraction in DCI ([#671](https://github.com/propeller-heads/tycho-indexer/issues/671)) ([f529864](https://github.com/propeller-heads/tycho-indexer/commit/f5298642ac0b86ba6c6dafa5770bbeb6c1192524))

## [0.82.0](https://github.com/propeller-heads/tycho-indexer/compare/0.81.6...0.82.0) (2025-08-26)


### Features

* add user identity in metrics and spans ([382f408](https://github.com/propeller-heads/tycho-indexer/commit/382f408dd8a93b4a41a9f5f2dfc22ef69ce699f2))
* add user identity in metrics and spans ([#669](https://github.com/propeller-heads/tycho-indexer/issues/669)) ([1aadf8d](https://github.com/propeller-heads/tycho-indexer/commit/1aadf8de18c055b0a4eea8c8f544130b8d7ccdaf))

## [0.81.6](https://github.com/propeller-heads/tycho-indexer/compare/0.81.5...0.81.6) (2025-08-13)


### Bug Fixes

* Simplify GetAmountOutParams to hold Bytes only ([cdc8509](https://github.com/propeller-heads/tycho-indexer/commit/cdc85098fddbb7aad8fe95bf98c02dd8ee2676f5))
* Simplify GetAmountOutParams to hold Bytes only ([#653](https://github.com/propeller-heads/tycho-indexer/issues/653)) ([c35d458](https://github.com/propeller-heads/tycho-indexer/commit/c35d458fae12d98ff1818918e51c3232a3134413))

## [0.81.5](https://github.com/propeller-heads/tycho-indexer/compare/0.81.4...0.81.5) (2025-08-12)


### Bug Fixes

* Derive Debug in SignedQuote ([31fd3c7](https://github.com/propeller-heads/tycho-indexer/commit/31fd3c7e715d61e586568f1b818ec5df2946fe28))
* Derive Debug in SignedQuote ([#650](https://github.com/propeller-heads/tycho-indexer/issues/650)) ([29fe8ad](https://github.com/propeller-heads/tycho-indexer/commit/29fe8ad75277e833bb80e0bbf8657ada5a2986a1))

## [0.81.4](https://github.com/propeller-heads/tycho-indexer/compare/0.81.3...0.81.4) (2025-08-11)


### Bug Fixes

* WsDeltas client forever blocking subscribe. ([1b6ff33](https://github.com/propeller-heads/tycho-indexer/commit/1b6ff333150613031dc2ffc1b0c1b36170c2fdea))
* WsDeltas client forever blocking subscribe. ([#648](https://github.com/propeller-heads/tycho-indexer/issues/648)) ([4c2e989](https://github.com/propeller-heads/tycho-indexer/commit/4c2e989e3f0997646fe82834d237cc1a0b6c9a67))

## [0.81.3](https://github.com/propeller-heads/tycho-indexer/compare/0.81.2...0.81.3) (2025-08-08)


### Bug Fixes

* buggy transitions to advanced ([904314e](https://github.com/propeller-heads/tycho-indexer/commit/904314e5d20485d768e0abb0be3080d30220c430))
* For now error if we are left with only advanced streams. ([40d3670](https://github.com/propeller-heads/tycho-indexer/commit/40d367092a125ba8a50838b3dc814b527e69fe57))
* improve stale synchronizer detection in BlockSynchronizer ([0991d3f](https://github.com/propeller-heads/tycho-indexer/commit/0991d3f84989a211c55bd092c8509f530cd0efb3))
* prevent premature main loop exit when all synchronizers are delayed ([d04ad69](https://github.com/propeller-heads/tycho-indexer/commit/d04ad6909f198536e3d99956d9de39063b785f57))
* stale synchronizer detection ([#647](https://github.com/propeller-heads/tycho-indexer/issues/647)) ([77f45d4](https://github.com/propeller-heads/tycho-indexer/commit/77f45d437d5df1e73d463403301671276df6e4f1))

## [0.81.2](https://github.com/propeller-heads/tycho-indexer/compare/0.81.1...0.81.2) (2025-08-06)


### Bug Fixes

* Resolve WebSocket deadlock with async subscription handling ([ba5715f](https://github.com/propeller-heads/tycho-indexer/commit/ba5715f92a81a3242696419fda15c7263e62a3f1))
* Websocket deadlocks ([#642](https://github.com/propeller-heads/tycho-indexer/issues/642)) ([cfde3ba](https://github.com/propeller-heads/tycho-indexer/commit/cfde3ba0cad753a1e05f98aab605f2358e9e80a4))


### Performance Improvements

* Eliminate mutex from WebSocket subscribers for lock-free access ([2a11192](https://github.com/propeller-heads/tycho-indexer/commit/2a11192f1a5dce89f3f2b40d3f158bbb2cd0a494))

## [0.81.1](https://github.com/propeller-heads/tycho-indexer/compare/0.81.0...0.81.1) (2025-08-06)


### Bug Fixes

* add proper deltas subscription cleanup and fix tests ([14a682f](https://github.com/propeller-heads/tycho-indexer/commit/14a682f013dba94236e2637209439d700f224cd1))
* ensure state_sync cleanup runs on all exit paths ([c482b23](https://github.com/propeller-heads/tycho-indexer/commit/c482b236ae30022744e5c852d0d7e8a9e2d6b33e))
* prevent unnecessary warnings in deltas client unsubscribe ([0fa5c1b](https://github.com/propeller-heads/tycho-indexer/commit/0fa5c1bdd671f26b555700b1a9e17dcd11fff297))
* properly close WebSocket client and log close errors ([db0d27e](https://github.com/propeller-heads/tycho-indexer/commit/db0d27e26641e02c6e641697c70449945f15d214))
* tycho-client shutdown cleanup and improve error handling ([#637](https://github.com/propeller-heads/tycho-indexer/issues/637)) ([2043997](https://github.com/propeller-heads/tycho-indexer/commit/2043997db77bdb68177a2a8507d1cfa80f4f912b))

## [0.81.0](https://github.com/propeller-heads/tycho-indexer/compare/0.80.0...0.81.0) (2025-07-29)


### Features

* Change return of as_indicatively_priced to Result ([c34c6bf](https://github.com/propeller-heads/tycho-indexer/commit/c34c6bf6424af37407926f135545bd76d06525ed))
* Change return of as_indicatively_priced to Result ([#645](https://github.com/propeller-heads/tycho-indexer/issues/645)) ([803575b](https://github.com/propeller-heads/tycho-indexer/commit/803575bcbd287840c00bcd90516272a1181e0b23))

## [0.80.0](https://github.com/propeller-heads/tycho-indexer/compare/0.79.0...0.80.0) (2025-07-29)


### Features

* Add as_indicatively_priced in ProtocolSim ([1d71bb2](https://github.com/propeller-heads/tycho-indexer/commit/1d71bb2e316d27ef089a81fe4200cbdb476e6c11))
* Add as_indicatively_priced in ProtocolSim  ([#644](https://github.com/propeller-heads/tycho-indexer/issues/644)) ([30e1d57](https://github.com/propeller-heads/tycho-indexer/commit/30e1d57de680f4cab529e3c844af330e2f181504))
* Implement IndicativelyPriced for ProtocolSim ([7a3571e](https://github.com/propeller-heads/tycho-indexer/commit/7a3571eadaf3ff95b5180284237a3e952052b06a))
* Make IndicativelyPriced a super trait of ProtocolSim ([7bce804](https://github.com/propeller-heads/tycho-indexer/commit/7bce8048c14b1fa3d6eb99715b19c62ccb4bee07))

## [0.79.0](https://github.com/propeller-heads/tycho-indexer/compare/0.78.6...0.79.0) (2025-07-25)


### Features

* Add default to FeedMessage ([cedc469](https://github.com/propeller-heads/tycho-indexer/commit/cedc469222ccf75912ef2a6a6258f9141b817d7f))
* Add default to FeedMessage ([#639](https://github.com/propeller-heads/tycho-indexer/issues/639)) ([b120186](https://github.com/propeller-heads/tycho-indexer/commit/b120186dcfaefe7f6469976dd506920724d1f9e4))


### Bug Fixes

* Add gas_usage to Token ([66a91b5](https://github.com/propeller-heads/tycho-indexer/commit/66a91b5b18446b69c5490a68f6e0025ab2cb4bdf))

## [0.78.6](https://github.com/propeller-heads/tycho-indexer/compare/0.78.5...0.78.6) (2025-07-25)

## [0.78.5](https://github.com/propeller-heads/tycho-indexer/compare/0.78.4...0.78.5) (2025-07-24)


### Bug Fixes

* Remove missing state query on versioning ([e0db7c0](https://github.com/propeller-heads/tycho-indexer/commit/e0db7c088f70d0d2af54ccad0a42b09b10ed520f))
* Remove missing state query on versioning ([#636](https://github.com/propeller-heads/tycho-indexer/issues/636)) ([df08a88](https://github.com/propeller-heads/tycho-indexer/commit/df08a88e8c622d7b9f82ef75e1424ca1d65c6fb7))

## [0.78.4](https://github.com/propeller-heads/tycho-indexer/compare/0.78.3...0.78.4) (2025-07-24)


### Bug Fixes

* Specify minimum rust version ([de37e86](https://github.com/propeller-heads/tycho-indexer/commit/de37e86220d32f678a77082cfe377d01402ca125))
* Specify minimum rust version ([#638](https://github.com/propeller-heads/tycho-indexer/issues/638)) ([a052d76](https://github.com/propeller-heads/tycho-indexer/commit/a052d76b883228532f1d7f00d67231e90c4da02e))

## [0.78.3](https://github.com/propeller-heads/tycho-indexer/compare/0.78.2...0.78.3) (2025-07-22)

## [0.78.2](https://github.com/propeller-heads/tycho-indexer/compare/0.78.1...0.78.2) (2025-07-21)

## [0.78.1](https://github.com/propeller-heads/tycho-indexer/compare/0.78.0...0.78.1) (2025-07-18)


### Bug Fixes

* disable DCI queries on Base and Unichain ([7cbc552](https://github.com/propeller-heads/tycho-indexer/commit/7cbc55250367c65872d4213e9538ccbb3875d56f))
* disable DCI queries on Base and Unichain ([#632](https://github.com/propeller-heads/tycho-indexer/issues/632)) ([7d94b96](https://github.com/propeller-heads/tycho-indexer/commit/7d94b96996de5c8dcec182d9cc92e5bb5cb8888f))

## [0.78.0](https://github.com/propeller-heads/tycho-indexer/compare/0.77.2...0.78.0) (2025-07-18)


### Features

* Add IndicativelyPriced trait ([14d4b47](https://github.com/propeller-heads/tycho-indexer/commit/14d4b4760c3886c30bdbe8d4e7d7e0c3ed7401ca))
* Add IndicativelyPriced trait ([#631](https://github.com/propeller-heads/tycho-indexer/issues/631)) ([60fa7b2](https://github.com/propeller-heads/tycho-indexer/commit/60fa7b2a46385200e49d58cc0958ccc9642cb1f8))

## [0.77.2](https://github.com/propeller-heads/tycho-indexer/compare/0.77.1...0.77.2) (2025-07-17)


### Bug Fixes

* Generalise FeedMessage to hold a HeaderLike and not a BlockHeader ([8394336](https://github.com/propeller-heads/tycho-indexer/commit/839433620169c764aa27cacdb79f791cd96daa71))
* Generalise FeedMessage to hold a HeaderLike and not a BlockHeader ([#624](https://github.com/propeller-heads/tycho-indexer/issues/624)) ([85ae669](https://github.com/propeller-heads/tycho-indexer/commit/85ae669a6441ed4ecedac9d79ade35fa63d0edb8))
* Rename ts to block_number_or_timestamp ([58a0128](https://github.com/propeller-heads/tycho-indexer/commit/58a012848295bf748c1bed277f9557f1b1ede46c))

## [0.77.1](https://github.com/propeller-heads/tycho-indexer/compare/0.77.0...0.77.1) (2025-07-16)


### Bug Fixes

* Revert: "fix: Correctly set Url scheme in TychoStreamBuilder" ([#627](https://github.com/propeller-heads/tycho-indexer/issues/627)) ([d8f2b0b](https://github.com/propeller-heads/tycho-indexer/commit/d8f2b0b83fde53b1a47e0d8b4f4f6b7caa96aa94))

## [0.77.0](https://github.com/propeller-heads/tycho-indexer/compare/0.76.1...0.77.0) (2025-07-14)


### Features

* Generalise Header and add ProtocolSim ([#619](https://github.com/propeller-heads/tycho-indexer/issues/619)) ([d6c7be4](https://github.com/propeller-heads/tycho-indexer/commit/d6c7be437c54c8369740d577442657d3e6c1350e))
* Generalise Header by creating a HeaderLike trait ([828f4d4](https://github.com/propeller-heads/tycho-indexer/commit/828f4d44bba6fec9be3e25546eff52391dd808fa))
* Move ProtocolSim from simulation to tycho-common ([97e8e08](https://github.com/propeller-heads/tycho-indexer/commit/97e8e08db5ee442af13c7dd25135bd6edb3fb269))

## [0.76.1](https://github.com/propeller-heads/tycho-indexer/compare/0.76.0...0.76.1) (2025-07-11)


### Bug Fixes

* Correctly set Url scheme in TychoStreamBuilder ([bac1975](https://github.com/propeller-heads/tycho-indexer/commit/bac19756741194b2ecc5902b4fc4e92f20585464))
* Correctly set Url scheme in TychoStreamBuilder ([#621](https://github.com/propeller-heads/tycho-indexer/issues/621)) ([839e919](https://github.com/propeller-heads/tycho-indexer/commit/839e91917da0a7c9a1ad340fd7fed205700a6f36))

## [0.76.0](https://github.com/propeller-heads/tycho-indexer/compare/0.75.1...0.76.0) (2025-07-11)


### Features

* Add id and wrapped_native_token to Chain ([9c79c8f](https://github.com/propeller-heads/tycho-indexer/commit/9c79c8f7a3501e1edd2b86cff43460729b62991f))
* Add timestamp to Header ([684834a](https://github.com/propeller-heads/tycho-indexer/commit/684834a8f053907ad9547b68d870d2e2c4117249))
* Remove duplicated models ([#618](https://github.com/propeller-heads/tycho-indexer/issues/618)) ([b528e9b](https://github.com/propeller-heads/tycho-indexer/commit/b528e9b38a9e321f295f09bcb90d9760a7e3c591))
* Rename CurrencyToken to Token ([a30c046](https://github.com/propeller-heads/tycho-indexer/commit/a30c046ac7b022f7a816545486af81e724863f07))

## [0.75.1](https://github.com/propeller-heads/tycho-indexer/compare/0.75.0...0.75.1) (2025-07-11)


### Bug Fixes

* correctly handle reverts in DCI cache ([aee8b7d](https://github.com/propeller-heads/tycho-indexer/commit/aee8b7d70ef65977b4cd9343cf9f5473643fb154))
* correctly handle reverts in DCI cache ([#620](https://github.com/propeller-heads/tycho-indexer/issues/620)) ([ab4c838](https://github.com/propeller-heads/tycho-indexer/commit/ab4c838fafeb73138f386249c9af75cd154215a3))

## [0.75.0](https://github.com/propeller-heads/tycho-indexer/compare/0.74.0...0.75.0) (2025-07-07)


### Features

* Support cloning FeedMessage ([408a349](https://github.com/propeller-heads/tycho-indexer/commit/408a349ff9b282276402c5090a550b7edc38535b))
* Support cloning FeedMessage ([#612](https://github.com/propeller-heads/tycho-indexer/issues/612)) ([ab32f4a](https://github.com/propeller-heads/tycho-indexer/commit/ab32f4a0d3458ceb186835d6318beadb230735e3))

## [0.74.0](https://github.com/propeller-heads/tycho-indexer/compare/0.73.0...0.74.0) (2025-06-30)


### Features

* **client-py:** add missing endpoints ([efd6d96](https://github.com/propeller-heads/tycho-indexer/commit/efd6d96a8d09d6313af77ca42bda4b9ac9d1e8d0))
* **client-py:** add pagination to all endpoints ([f7c98b2](https://github.com/propeller-heads/tycho-indexer/commit/f7c98b2658f5b4c047db0842d1ca1bab236c67f0))
* **client-py:** update python RPC client ([#606](https://github.com/propeller-heads/tycho-indexer/issues/606)) ([f6a4ef5](https://github.com/propeller-heads/tycho-indexer/commit/f6a4ef54095d5e5d2b550d81316ce282413268c0))

## [0.73.0](https://github.com/propeller-heads/tycho-indexer/compare/0.72.1...0.73.0) (2025-06-27)


### Features

* mark creation_tx as deprecated on ResponseAccount ([224c4b8](https://github.com/propeller-heads/tycho-indexer/commit/224c4b883a6733e310b9feb6c06ecc81c5d7338d))
* **storage:** remove join to transaction table in get_contracts ([0e6e9e5](https://github.com/propeller-heads/tycho-indexer/commit/0e6e9e5071ca722887266a8861862a66ddb6dea6))


### Bug Fixes

* correctly fill the reorg buffer ([10c951d](https://github.com/propeller-heads/tycho-indexer/commit/10c951def0487fa97baf4e93ee519d40e35435b0))
* correctly fill the reorg buffer ([#605](https://github.com/propeller-heads/tycho-indexer/issues/605)) ([2f924f5](https://github.com/propeller-heads/tycho-indexer/commit/2f924f5f38380e5f878d294693af946b3ab02379))
* do not filter out contracts with NULL created_ts ([46fbd82](https://github.com/propeller-heads/tycho-indexer/commit/46fbd822dfb91cd75a9ed83b4ee9ef96875648d4))
* filter for accounts that have associated code ([e9904bb](https://github.com/propeller-heads/tycho-indexer/commit/e9904bb7b1b6d518142e116b22887e4d7a29836d))
* improve handling of missing code errors ([7393c92](https://github.com/propeller-heads/tycho-indexer/commit/7393c92d006e211aca4eed378485334c8a159700))
* remove transaction table query from get_contract ([f60106a](https://github.com/propeller-heads/tycho-indexer/commit/f60106afa7932a063d9be0891bb53cc369f88cdf))
* **storage:** fix bug that filters out contracts missing a creation_tx ([#602](https://github.com/propeller-heads/tycho-indexer/issues/602)) ([75428da](https://github.com/propeller-heads/tycho-indexer/commit/75428da852b4b0aca169504f10cc9a59cec068a5))

## [0.72.1](https://github.com/propeller-heads/tycho-indexer/compare/0.72.0...0.72.1) (2025-06-25)


### Bug Fixes

* **client:** link dci detected contracts to components within the tracker ([#601](https://github.com/propeller-heads/tycho-indexer/issues/601)) ([98855bf](https://github.com/propeller-heads/tycho-indexer/commit/98855bf2ad1a0930a5f2fba08056c3b18231beb0))
* link dci detected contracts to components within the tracker ([3137ccf](https://github.com/propeller-heads/tycho-indexer/commit/3137ccf29beb50783c26baf8b9c2191c2fde823d))

## [0.72.0](https://github.com/propeller-heads/tycho-indexer/compare/0.71.4...0.72.0) (2025-06-24)


### Features

* **dci:** add revert logic ([#590](https://github.com/propeller-heads/tycho-indexer/issues/590)) ([2d12b87](https://github.com/propeller-heads/tycho-indexer/commit/2d12b87417ba3d59d72d7f257e8933031ad529c8))
* **dci:** add support for reorgs. ([f6c23bf](https://github.com/propeller-heads/tycho-indexer/commit/f6c23bf842065ec271dffe781e058403a41ebe13))

## [0.71.4](https://github.com/propeller-heads/tycho-indexer/compare/0.71.3...0.71.4) (2025-06-23)


### Bug Fixes

* correctly handle traced entrypoint upserts ([0e69e84](https://github.com/propeller-heads/tycho-indexer/commit/0e69e84cd004faef89c1a9f177440c55d7e8ef86))
* correctly handle traced entrypoint upserts ([#599](https://github.com/propeller-heads/tycho-indexer/issues/599)) ([e58d546](https://github.com/propeller-heads/tycho-indexer/commit/e58d5469f91b04c1776006a7dc12def6b7a62763))

## [0.71.3](https://github.com/propeller-heads/tycho-indexer/compare/0.71.2...0.71.3) (2025-06-19)

## [0.71.2](https://github.com/propeller-heads/tycho-indexer/compare/0.71.1...0.71.2) (2025-06-19)


### Bug Fixes

* fix build for python wheel and crates.io ([#597](https://github.com/propeller-heads/tycho-indexer/issues/597)) ([b0e99ae](https://github.com/propeller-heads/tycho-indexer/commit/b0e99aee906cd4d70912f42d72e79747ef7225bc))
* fix python wheel build ([20ae4bf](https://github.com/propeller-heads/tycho-indexer/commit/20ae4bfe1652359f17c2fa9a87dd9f4903080f2b))

## [0.71.1](https://github.com/propeller-heads/tycho-indexer/compare/0.71.0...0.71.1) (2025-06-19)


### Bug Fixes

* get DCI plugin RPC url from global config ([88f2b91](https://github.com/propeller-heads/tycho-indexer/commit/88f2b91ab1e85fddd4883324b707e7c610d29b34))
* get DCI plugin RPC url from global config ([#596](https://github.com/propeller-heads/tycho-indexer/issues/596)) ([cc922c4](https://github.com/propeller-heads/tycho-indexer/commit/cc922c4d0eef3cfbdab365f6efad8982b2be0bbc))

## [0.71.0](https://github.com/propeller-heads/tycho-indexer/compare/0.70.9...0.71.0) (2025-06-19)


### Features

* (WIP) Add get_traced_entrypoints endpoint. ([0528c3c](https://github.com/propeller-heads/tycho-indexer/commit/0528c3cbcff441e2d03542c3a513556ec49c9539))
* (WIP) get_traced_entrypoints pagination + caching ([2af5359](https://github.com/propeller-heads/tycho-indexer/commit/2af5359f92a9666659a4791089a8cb0bcbcf1f88))
* access control on add_entry_points ([9e9a7a4](https://github.com/propeller-heads/tycho-indexer/commit/9e9a7a4da46cc29c13e27c32baf1c6a0e76e9e6b))
* Add BatchAccountExtractor with balance and code get logic ([e3b6566](https://github.com/propeller-heads/tycho-indexer/commit/e3b6566fc6b46a9f2929816fe99c969578bee450))
* add block storage changes to BlockChanges extractor model ([fc96b8e](https://github.com/propeller-heads/tycho-indexer/commit/fc96b8eea49c667b5ffbfc880c5161fd11626671))
* add dci plugin to ProtocolExtractor ([5edf7e8](https://github.com/propeller-heads/tycho-indexer/commit/5edf7e8c6b9bf6538a8f205db24ad5d096861862))
* add entry point tables and types to PostgreSQL schema ([3e53c46](https://github.com/propeller-heads/tycho-indexer/commit/3e53c4682ae32f7a7cb8570b4c8c5aa86bc3c3f8))
* add entry point tracing functionality ([1d64d12](https://github.com/propeller-heads/tycho-indexer/commit/1d64d12d1a5c33c6dd5861e41f4b93ca76de5dca))
* add entrypoint and entrypoint params to TxWithChanges ([3237e0f](https://github.com/propeller-heads/tycho-indexer/commit/3237e0f06bf049156302b8f5b6908770a67679f0))
* add entrypoint tracking to component tracker ([87839a0](https://github.com/propeller-heads/tycho-indexer/commit/87839a081fe38c176ccbe7d15ce301b3095d1271))
* add get_traced_entry_points endpoint to RPCClient ([d4a3238](https://github.com/propeller-heads/tycho-indexer/commit/d4a3238765fbecba10c11ea16253293ce7de65d3))
* add get_valid_from to row versioning control ([003df54](https://github.com/propeller-heads/tycho-indexer/commit/003df54f6e1b093966f76bc67bc14857d40af363))
* add method to fetch account storage ([d1f2b4f](https://github.com/propeller-heads/tycho-indexer/commit/d1f2b4f6e887329150e3c69a97650e3a5c6507c8))
* add pagination to EntryPointGateway ([9df2e5a](https://github.com/propeller-heads/tycho-indexer/commit/9df2e5a5f7a99ee782bf9fa848e494e32785ffb2))
* add slots tracing to the RPC tracer ([21b98e5](https://github.com/propeller-heads/tycho-indexer/commit/21b98e5901085d1520477f29bad0e74cf5d08a1e))
* add trace results to BlockChanges and BlockAggregatedChanges ([5b4e56e](https://github.com/propeller-heads/tycho-indexer/commit/5b4e56e3c77a6af20d244f8f4b7db369948abf7d))
* add triggers for updating modification timestamps on entry point tables ([5d0d72b](https://github.com/propeller-heads/tycho-indexer/commit/5d0d72b0407eed06c1edf60607ce871a7eda73cb))
* Add Unknown RpcError type ([f0caeee](https://github.com/propeller-heads/tycho-indexer/commit/f0caeee31d53be0668834046e4efac49196306cb))
* add UpsertEntryPoints and UpsertTracedEntryPoints operations to WriteOp ([a71add2](https://github.com/propeller-heads/tycho-indexer/commit/a71add211a04c19c75dc4c73d9b79133cae8ede7))
* AddEntrypointRequestBody improvements ([405499c](https://github.com/propeller-heads/tycho-indexer/commit/405499c10c3b6f065b8f071979d1520f32e5d4db))
* address rebase changes ([3fd0d50](https://github.com/propeller-heads/tycho-indexer/commit/3fd0d503df43a1994c40a3d55b1b4507ca2f9bfb))
* Create DirectGateway and use in RPCHandler ([fc349ce](https://github.com/propeller-heads/tycho-indexer/commit/fc349ce4ef8ca61f7cc1e183660bd88f3ae865a8))
* create DynamicContractIndexerTrait for simpler generic handling ([df48540](https://github.com/propeller-heads/tycho-indexer/commit/df485403b7e374fc05360539642b45596530c8f3))
* DCI Release ([#595](https://github.com/propeller-heads/tycho-indexer/issues/595)) ([d33afb3](https://github.com/propeller-heads/tycho-indexer/commit/d33afb3eb28b20f0c7542883a7a6823da6913bc2))
* Do not error if tracing result not found + small fixes ([79d16e0](https://github.com/propeller-heads/tycho-indexer/commit/79d16e0b5d1def028f59e8ee465af520dbcd47f3))
* enhance EntryPointFilter to support component id filtering ([4694a18](https://github.com/propeller-heads/tycho-indexer/commit/4694a18fb7cdc9a60f1ff49c4fb455780a96a742))
* extend BlockAggregatedChanges and BlockChanhes dto to include DCI data ([cc6e8ed](https://github.com/propeller-heads/tycho-indexer/commit/cc6e8ed9f2140e4e2e724726481dc54fc3f717d2))
* extend TxWithChanges to include EntryPoints ([475e253](https://github.com/propeller-heads/tycho-indexer/commit/475e2538c3a2c0fa86761b05b2cdc45ed206a292))
* get rpc url from global args, get api key from env ([06debe1](https://github.com/propeller-heads/tycho-indexer/commit/06debe113e88a150bf46bfadbcfe377d852e9fdc))
* handle dci data on tycho-client synchronizer ([5196938](https://github.com/propeller-heads/tycho-indexer/commit/5196938f72d6ea1763d2d155894ea356d9804af2))
* implement entry-points functions on PostgresGateway ([1a374db](https://github.com/propeller-heads/tycho-indexer/commit/1a374db56bb42e5a786e9c5f61da743abf202d82))
* Manually paginate when getting traced entrypoint ([8dafb0d](https://github.com/propeller-heads/tycho-indexer/commit/8dafb0d0c4b038f396f7f99ab008fdbb803fff5b))
* merge traits and finish EVMBatchAccountExtractor ([69ef0f8](https://github.com/propeller-heads/tycho-indexer/commit/69ef0f84cca8b4f66c2ae2a6909e3e446a3acab5))
* move setting dci plugin to extractor config ([be06549](https://github.com/propeller-heads/tycho-indexer/commit/be06549d6fc106bc4a131656429b788fdba824e6))
* register add_entry_points endpoint ([6fdf540](https://github.com/propeller-heads/tycho-indexer/commit/6fdf540242f18a5c2dbcfe6a15859aabcac59e81))
* Return tracing results to user after adding entry points ([6a3153a](https://github.com/propeller-heads/tycho-indexer/commit/6a3153a8fae263b1e98c9113907f37e0023f9c9c))
* sketch DCI behavior ([efa87c7](https://github.com/propeller-heads/tycho-indexer/commit/efa87c74534d3a89f2e7c617a278ce88f0af7987))
* split inserting static and dynamic parts of a new contract ([76d8f71](https://github.com/propeller-heads/tycho-indexer/commit/76d8f71f29ee6af021295260283fe3bc6f6f901a))
* Take RPC_URL as input to ServicesBuilder ([b775185](https://github.com/propeller-heads/tycho-indexer/commit/b775185d88e6410d9ccca409d36a269103cad9df))
* Take tracer as input to RpcHandler ([28ed1b4](https://github.com/propeller-heads/tycho-indexer/commit/28ed1b45c279f735acd88efa8da7492b2d03be09))
* **tycho-common:** create a dedicated MergeError for merge issues ([169fe65](https://github.com/propeller-heads/tycho-indexer/commit/169fe65b7ece09fe1ab60cff7febe331afc4ef5b))
* Update DCI to use new parameters ([2ecd88c](https://github.com/propeller-heads/tycho-indexer/commit/2ecd88cb2c08d7b90bad73d808f6d36871673841))
* update tycho-substreams to 0.3.1 ([5336a53](https://github.com/propeller-heads/tycho-indexer/commit/5336a537a4b1e08417ce8514ed4d4fc1f85493ab))
* Use generic over EntryPointTracer for tracer ([3c62f1b](https://github.com/propeller-heads/tycho-indexer/commit/3c62f1b4e19c3eed1e08e5a61884aeee537dc7d6))
* **versioning:** drop versions older than what already exists in the db ([1c0c764](https://github.com/propeller-heads/tycho-indexer/commit/1c0c764a56149cfc656d314c0d2d3ba1a82be64a))


### Bug Fixes

* address a bug with `.returning` not returning on conflicts. ([db11bd2](https://github.com/propeller-heads/tycho-indexer/commit/db11bd24f2eb4add248260c9f136cf9fac0df5f2))
* correctly add default balances and code on account creations ([6e64424](https://github.com/propeller-heads/tycho-indexer/commit/6e6442462fb4e57528362d5595469025da28071b))
* correctly handle contract inserts ([9f35ee8](https://github.com/propeller-heads/tycho-indexer/commit/9f35ee8d94622f7b7455e8c5a376f9415e3c7f42))
* correctly handle many new entrypoints for a single transaction ([7ffdf5a](https://github.com/propeller-heads/tycho-indexer/commit/7ffdf5a8f10729f96e311eca669ec4f94fa5ef25))
* correctly pass entrypoint data when parsing Substreams message ([f36cfdf](https://github.com/propeller-heads/tycho-indexer/commit/f36cfdf7f337b1eb8bfc2f579cfe39ab16f66b03))
* correctly retrieve db ids when inserting tracing results. ([ae22943](https://github.com/propeller-heads/tycho-indexer/commit/ae2294312b0a7bbd824a1da1c4a8e2c82eabfecf))
* correctly retrives the rpc url from CLI args ([6731078](https://github.com/propeller-heads/tycho-indexer/commit/673107819203bf383f4eb2c89e0470ed216610b7))
* correctly serve entrypoint and tracing params in the PostgresGateway ([fbdab08](https://github.com/propeller-heads/tycho-indexer/commit/fbdab085de5868cfaf6376cf2d23175e4bea9f5b))
* correctly setup "rpc" DCI on startup ([7b31a19](https://github.com/propeller-heads/tycho-indexer/commit/7b31a19fe93c9ad997284b10cc846a1f6c2d2ada))
* correctly sort `txs_with_update` after DCI inserts ([98f6ace](https://github.com/propeller-heads/tycho-indexer/commit/98f6ace6abaade2585780f0bb98b6ad65596065e))
* do not update in insert contract gateway fn ([6cdcf8a](https://github.com/propeller-heads/tycho-indexer/commit/6cdcf8aca3dd2725ac8e1f8538cc209789251cb5))
* fix broken sql down migrations ([e5d41ab](https://github.com/propeller-heads/tycho-indexer/commit/e5d41ab1248b72ba6fc60159f1c0307971fcdb45))
* get_traced_entrypoints pagination + caching ([f6e1742](https://github.com/propeller-heads/tycho-indexer/commit/f6e17429620c30b65654d79313e7f54452ef636e))
* handle outdated deletes ([730e55b](https://github.com/propeller-heads/tycho-indexer/commit/730e55ba935a4cdf5b489d28686bf5cb7b142152))
* handle skipping multiple updates for same entity within a block ([e9ef60b](https://github.com/propeller-heads/tycho-indexer/commit/e9ef60b3ed22cf4d8417acb74958a7c7dea12760))
* Keep OpenAPI clean with proper dto macros ([a69ddcc](https://github.com/propeller-heads/tycho-indexer/commit/a69ddccb7c59c0f2c0d779d728ddcb40a77770ee))
* Make clippy happy ([67d725c](https://github.com/propeller-heads/tycho-indexer/commit/67d725c5ee3b99b4bbb695cce7efe3f1412e3536))
* Properly match params to result in get_traced_entry_points_inner ([ddd6cf5](https://github.com/propeller-heads/tycho-indexer/commit/ddd6cf51f537de567275984ad4abe6c50f741453))
* Remove add_entry_points from swagger UI ([29b9be1](https://github.com/propeller-heads/tycho-indexer/commit/29b9be121ded8b16f04f6cf4fd4c2753b0d0f9e9))
* Remove unnecessary clones ([8ad2c6c](https://github.com/propeller-heads/tycho-indexer/commit/8ad2c6cb7ae160c25fa7bebeb24c08401fa9624a))
* Remove unnecessary to_string (equivalent of cloning) ([20ac1f4](https://github.com/propeller-heads/tycho-indexer/commit/20ac1f4196d0c1a35c72984a606a523793e60693))
* Uncomment test ignore ([8cd9214](https://github.com/propeller-heads/tycho-indexer/commit/8cd92146a5781006354ae9cdb25a02dd3541604e))
* use latest db versions for outdated data check ([feecf18](https://github.com/propeller-heads/tycho-indexer/commit/feecf1809e10378d7f5b4aab758737316a64be6d))
* wrap the DCI plugin in an Arc Mutex ([09f0d51](https://github.com/propeller-heads/tycho-indexer/commit/09f0d51b34fb31770021f8c15cd384c8ca105018))

## [0.70.9](https://github.com/propeller-heads/tycho-indexer/compare/0.70.8...0.70.9) (2025-06-05)


### Bug Fixes

* convert ids to lowercase for the id base ComponentFilter ([0103c60](https://github.com/propeller-heads/tycho-indexer/commit/0103c60c95c8f61375d0d61c6f094e4a3058bf83))
* **tycho-client:** update cli docs, validation and address handling ([45870b1](https://github.com/propeller-heads/tycho-indexer/commit/45870b1bb7d4c9ec51336fe53571f9bd11d6bb3c))
* **tycho-client:** update cli docs, validation and address handling ([#591](https://github.com/propeller-heads/tycho-indexer/issues/591)) ([3272d34](https://github.com/propeller-heads/tycho-indexer/commit/3272d34cf420c2e0ce6d183ff0f1f07035b1eeea))

## [0.70.8](https://github.com/propeller-heads/tycho-indexer/compare/0.70.7...0.70.8) (2025-06-03)

## [0.70.7](https://github.com/propeller-heads/tycho-indexer/compare/0.70.6...0.70.7) (2025-05-21)


### Bug Fixes

* order protocol states query by protocol component ([a45d4a0](https://github.com/propeller-heads/tycho-indexer/commit/a45d4a01828c0346cf99ed1de136f4ec846064fd))
* order protocol states query by protocol component ([#582](https://github.com/propeller-heads/tycho-indexer/issues/582)) ([4597925](https://github.com/propeller-heads/tycho-indexer/commit/4597925eda1292bf1f05f06ad51c64a409e1c7d4))

## [0.70.6](https://github.com/propeller-heads/tycho-indexer/compare/0.70.5...0.70.6) (2025-05-19)

## [0.70.5](https://github.com/propeller-heads/tycho-indexer/compare/0.70.4...0.70.5) (2025-05-16)


### Bug Fixes

* **tycho-client:** fix block position bug for delayed extractors on start up ([#570](https://github.com/propeller-heads/tycho-indexer/issues/570)) ([46aa1af](https://github.com/propeller-heads/tycho-indexer/commit/46aa1afe47ff5cfffc984215a6ecc4f78ee92e7b))
* **tycho-client:** mark blocks older than the oldest in BlockHistory as delayed ([ebb55a9](https://github.com/propeller-heads/tycho-indexer/commit/ebb55a9844f8d7750f060f160bfd617224f33dc4))
* **tycho-client:** skip detached blocks on BlockHistory creation ([116e75a](https://github.com/propeller-heads/tycho-indexer/commit/116e75a77f461e72194f5a513f39f474898ea5c1))

## [0.70.4](https://github.com/propeller-heads/tycho-indexer/compare/0.70.3...0.70.4) (2025-05-15)


### Bug Fixes

* **postgres:** add on_conflict_do_nothing to contract balance and code upserts ([2ef58a8](https://github.com/propeller-heads/tycho-indexer/commit/2ef58a8c866a2ff41bbabf0538cb50ed18e71680))
* **postgres:** add on_conflict_do_nothing to contract balance and code upserts ([#574](https://github.com/propeller-heads/tycho-indexer/issues/574)) ([eb8956b](https://github.com/propeller-heads/tycho-indexer/commit/eb8956bcbbf3b9002fa86e3d74fe3bfae3e34718))

## [0.70.3](https://github.com/propeller-heads/tycho-indexer/compare/0.70.2...0.70.3) (2025-05-14)


### Bug Fixes

* update dockerfile rust version to 1.82 ([#573](https://github.com/propeller-heads/tycho-indexer/issues/573)) ([5b4a015](https://github.com/propeller-heads/tycho-indexer/commit/5b4a01506835545ab082a3694b53a404f16be6b8))

## [0.70.2](https://github.com/propeller-heads/tycho-indexer/compare/0.70.1...0.70.2) (2025-05-14)


### Bug Fixes

* log error code for substream error metrics ([b7d8f78](https://github.com/propeller-heads/tycho-indexer/commit/b7d8f78aaac3f597a4599fa845f31fa6bd07ef61))

## [0.70.1](https://github.com/propeller-heads/tycho-indexer/compare/0.70.0...0.70.1) (2025-05-14)


### Bug Fixes

* include message text in websocket error logging ([b2c78a9](https://github.com/propeller-heads/tycho-indexer/commit/b2c78a993390fa5bc5f2d6c511d48885e5f5e22b))
* include message text in websocket error logging ([0d2e6e7](https://github.com/propeller-heads/tycho-indexer/commit/0d2e6e730634e90016716f6cfceee013093c6683))
* **tycho-client:** include message text in websocket error logging ([#571](https://github.com/propeller-heads/tycho-indexer/issues/571)) ([cce6373](https://github.com/propeller-heads/tycho-indexer/commit/cce6373a3fe39376df0cfa4f166adc7d7f1c6bb7))

## [0.70.0](https://github.com/propeller-heads/tycho-indexer/compare/0.69.0...0.70.0) (2025-05-08)


### Features

* **tycho-client:** propogate block history errors on synchronizer ([de9c792](https://github.com/propeller-heads/tycho-indexer/commit/de9c79205b35312faf736165c9b8e4d56b3b0cd6))
* **tycho-client:** remove panics from block history handler ([81bf5af](https://github.com/propeller-heads/tycho-indexer/commit/81bf5af524eddbe16503b29026ee41aa55d42b4e))
* **tycho-client:** remove panics from BlockSynchronizer ([d6b4ae5](https://github.com/propeller-heads/tycho-indexer/commit/d6b4ae559d72cf56e3d3f9cb7034e144fdebbad9))
* **tycho-client:** remove panics from CLI ([d7a2aae](https://github.com/propeller-heads/tycho-indexer/commit/d7a2aae23f2b2943bb5d83e6d1f05d975c206a64))
* **tycho-client:** Remove panics from client ([#561](https://github.com/propeller-heads/tycho-indexer/issues/561)) ([d03c4a6](https://github.com/propeller-heads/tycho-indexer/commit/d03c4a6e2f2e9dbc8b6b69094e20e5c3ebe6888f))
* **tycho-client:** remove panics from detlas websocket client ([cc38d6c](https://github.com/propeller-heads/tycho-indexer/commit/cc38d6c6008f86edbf8938d920c9042a958b6d12))
* **tycho-client:** remove panics from detlas websocket client ([727429e](https://github.com/propeller-heads/tycho-indexer/commit/727429e36ce5fb373206c96b89a9b5b3f4cedef9))
* **tycho-client:** remove panics from RPCClient ([3df8ce7](https://github.com/propeller-heads/tycho-indexer/commit/3df8ce72723782a288efc841221021ff6981e00c))
* **tycho-client:** remove panics from state synchroniser ([5ae277b](https://github.com/propeller-heads/tycho-indexer/commit/5ae277b110ff795471dd49f49490b3eee71dd8e2))
* **tycho-client:** remove panics from TychoStreamBuilder ([ca5c82b](https://github.com/propeller-heads/tycho-indexer/commit/ca5c82bdced7bb87c293fa9d8e282f0f29d8b672))


### Bug Fixes

* box large errors ([771a36a](https://github.com/propeller-heads/tycho-indexer/commit/771a36a2111542dea7dbb72ee88dfde6ff5c3f2e))
* break synchronisation retry loop if ws client disconnected ([22b77b3](https://github.com/propeller-heads/tycho-indexer/commit/22b77b3eec28de7403fe98919addf3204c181d6c))
* combine SetUpError and InitializationError on the stream builder ([4edf71b](https://github.com/propeller-heads/tycho-indexer/commit/4edf71b66a6786ac1926dd93ba04a00fe9fc46c8))
* **tycho-client:** convert large SendError to an error string ([4c1f3e7](https://github.com/propeller-heads/tycho-indexer/commit/4c1f3e7125f953f4730c658c1434910b31a04065))

## [0.69.0](https://github.com/propeller-heads/tycho-indexer/compare/0.68.2...0.69.0) (2025-05-08)


### Features

* add component tvl ([#547](https://github.com/propeller-heads/tycho-indexer/issues/547)) ([86663e6](https://github.com/propeller-heads/tycho-indexer/commit/86663e6a9386cb38ecb56c419bde29171b9cb3f3))
* add system and pagination params ([356ab1a](https://github.com/propeller-heads/tycho-indexer/commit/356ab1ad9eac285a08d5652e5ecd8b9cbf05824d))
* component tvl rpc ([49b146c](https://github.com/propeller-heads/tycho-indexer/commit/49b146c492f9ea72243a33da62f9fa79c52adcf0))


### Bug Fixes

* lint ([2c74dfb](https://github.com/propeller-heads/tycho-indexer/commit/2c74dfb24d2bbeae4799e43bcd71219bcc7ee895))

## [0.68.2](https://github.com/propeller-heads/tycho-indexer/compare/0.68.1...0.68.2) (2025-05-02)


### Bug Fixes

* correctly exit extraction loop on stop signal ([1ad56d8](https://github.com/propeller-heads/tycho-indexer/commit/1ad56d8705a7da53e77c9b7678b1d617c0ea8df1))
* correctly exit extraction loop on stop signal ([#569](https://github.com/propeller-heads/tycho-indexer/issues/569)) ([d0fd91c](https://github.com/propeller-heads/tycho-indexer/commit/d0fd91c151df45cb395492a61034fa57b928fcc8))

## [0.68.1](https://github.com/propeller-heads/tycho-indexer/compare/0.68.0...0.68.1) (2025-05-02)


### Bug Fixes

* add backoff for retries on connections error with Substreams ([e9379b2](https://github.com/propeller-heads/tycho-indexer/commit/e9379b229c6866895709bd1b6ee32a50624e5f03))
* add backoff for retries on connections error with Substreams ([#562](https://github.com/propeller-heads/tycho-indexer/issues/562)) ([177857c](https://github.com/propeller-heads/tycho-indexer/commit/177857c017512356e032eb20b9fe28752cb5aaba))

## [0.68.0](https://github.com/propeller-heads/tycho-indexer/compare/0.67.3...0.68.0) (2025-05-02)


### Features

* enhance shutdown handling with SIGTERM support ([c7c5b0d](https://github.com/propeller-heads/tycho-indexer/commit/c7c5b0dd7e57bd6c12269cf24a7b8f2760ca54ff))
* enhance shutdown handling with SIGTERM support ([#568](https://github.com/propeller-heads/tycho-indexer/issues/568)) ([05cbea3](https://github.com/propeller-heads/tycho-indexer/commit/05cbea3fb0cbae507d0a36926794cd8cb7bcb4ab))

## [0.67.3](https://github.com/propeller-heads/tycho-indexer/compare/0.67.2...0.67.3) (2025-05-01)

## [0.67.2](https://github.com/propeller-heads/tycho-indexer/compare/0.67.1...0.67.2) (2025-05-01)

## [0.67.1](https://github.com/propeller-heads/tycho-indexer/compare/0.67.0...0.67.1) (2025-05-01)

## [0.67.0](https://github.com/propeller-heads/tycho-indexer/compare/0.66.5...0.67.0) (2025-04-30)


### Features

* update CORS to allow all subdomains of `propellerheads.xyz` ([d709443](https://github.com/propeller-heads/tycho-indexer/commit/d70944343d9b9ca3a6f7f9491493bf953807262e))
* update CORS to allow all subdomains of `propellerheads.xyz` ([#563](https://github.com/propeller-heads/tycho-indexer/issues/563)) ([a451301](https://github.com/propeller-heads/tycho-indexer/commit/a4513010bf3c95ef4f346f84805473f95cdc8bf0))

## [0.66.5](https://github.com/propeller-heads/tycho-indexer/compare/0.66.4...0.66.5) (2025-04-29)


### Bug Fixes

* remove error logging on RPCClient ([9934abd](https://github.com/propeller-heads/tycho-indexer/commit/9934abd76eecc93f0bdb84509121a5722e4c7ef5))
* remove error logging on RPCClient ([#560](https://github.com/propeller-heads/tycho-indexer/issues/560)) ([41f0704](https://github.com/propeller-heads/tycho-indexer/commit/41f0704af3002ed7df5ccee2fa818bf83ec1b7fc))

## [0.66.4](https://github.com/propeller-heads/tycho-indexer/compare/0.66.3...0.66.4) (2025-04-18)


### Bug Fixes

* **tycho-client:** relax default timeout values ([eba302f](https://github.com/propeller-heads/tycho-indexer/commit/eba302f11606798acc589f0ae3a57407a7b16da3))
* **tycho-client:** relax default timeout values ([#555](https://github.com/propeller-heads/tycho-indexer/issues/555)) ([3852e6a](https://github.com/propeller-heads/tycho-indexer/commit/3852e6a5db5932083feb37d9a0817e54ad8d3c49))

## [0.66.3](https://github.com/propeller-heads/tycho-indexer/compare/0.66.2...0.66.3) (2025-04-18)


### Bug Fixes

* cleanly close ws connections on timeouts ([319d988](https://github.com/propeller-heads/tycho-indexer/commit/319d988d3d095326f191907ab5e2a28e7fe7ca77))
* cleanly close ws connections on timeouts ([#556](https://github.com/propeller-heads/tycho-indexer/issues/556)) ([262d070](https://github.com/propeller-heads/tycho-indexer/commit/262d070b827730a594fef833484667d8825bdd78))

## [0.66.2](https://github.com/propeller-heads/tycho-indexer/compare/0.66.1...0.66.2) (2025-04-11)


### Bug Fixes

* Make Snapshot attributes pub ([#552](https://github.com/propeller-heads/tycho-indexer/issues/552)) ([55c668e](https://github.com/propeller-heads/tycho-indexer/commit/55c668e29a453809d820e362435093485d77d019))

## [0.66.1](https://github.com/propeller-heads/tycho-indexer/compare/0.66.0...0.66.1) (2025-04-10)

## [0.66.0](https://github.com/propeller-heads/tycho-indexer/compare/0.65.0...0.66.0) (2025-04-10)


### Features

* Implement retry logic for deadlock detection in database transactions ([5d63e49](https://github.com/propeller-heads/tycho-indexer/commit/5d63e497a0b8279a57f3809c84a1df91dd9cc261))
* Implement retry logic for deadlock detection in database transactions ([#549](https://github.com/propeller-heads/tycho-indexer/issues/549)) ([5a4b28e](https://github.com/propeller-heads/tycho-indexer/commit/5a4b28e49533ad3a99b2e7a08e905c18f9990a75))

## [0.65.0](https://github.com/propeller-heads/tycho-indexer/compare/0.64.2...0.65.0) (2025-04-02)


### Features

* Add link to Tycho.build telegram ([2ef1fe6](https://github.com/propeller-heads/tycho-indexer/commit/2ef1fe6687eb005b7f0b305abcb886136242a415))

## [0.64.2](https://github.com/propeller-heads/tycho-indexer/compare/0.64.1...0.64.2) (2025-04-01)


### Bug Fixes

* Set default value for account_balances in BlockChanges model ([4f69191](https://github.com/propeller-heads/tycho-indexer/commit/4f69191e2507a1e397ba930ce9719fec8bcd9366))
* Set default value for account_balances in BlockChanges model ([#544](https://github.com/propeller-heads/tycho-indexer/issues/544)) ([8ced9f9](https://github.com/propeller-heads/tycho-indexer/commit/8ced9f92a4c2d36feab51677f4fffea448dd5b60))

## [0.64.1](https://github.com/propeller-heads/tycho-indexer/compare/0.64.0...0.64.1) (2025-03-31)


### Bug Fixes

* include workspace cargo toml in release config ([2cecbd8](https://github.com/propeller-heads/tycho-indexer/commit/2cecbd8f050544b35e8bb82171dde7fa75781dd0))
* include workspace cargo toml in release config ([#543](https://github.com/propeller-heads/tycho-indexer/issues/543)) ([071af8a](https://github.com/propeller-heads/tycho-indexer/commit/071af8a0e40e51aa089d9b9d73da08d9ea736e6d))

## [0.64.0](https://github.com/propeller-heads/tycho-indexer/compare/0.63.1...0.64.0) (2025-03-31)


### Features

* add max_missed_blocks as staleness threshold ([d9c6846](https://github.com/propeller-heads/tycho-indexer/commit/d9c6846cb407a4a10928b3df6a1a7779530272ac))
* handle delayed exchanges on tycho-client ([d106b82](https://github.com/propeller-heads/tycho-indexer/commit/d106b82056a1db551031c3bf1911069fa19dd371))
* Handle delayed exchanges on tycho-client ([#539](https://github.com/propeller-heads/tycho-indexer/issues/539)) ([a5da6fd](https://github.com/propeller-heads/tycho-indexer/commit/a5da6fd1ebf7212430cff2b3d28d1efe48f211f6))
* only wait for one deltas message on client start up ([4fba42f](https://github.com/propeller-heads/tycho-indexer/commit/4fba42f168fac3a6d6c94a235a6aac9e39ffbdd5))
* use block_time + timeout as wait time for first deltas ([51e2313](https://github.com/propeller-heads/tycho-indexer/commit/51e23130d96f7b69fbe02eb439482fd7042bc693))


### Bug Fixes

* **tycho-client:** allow setting TYCHO_URL as an env var ([54fa5c4](https://github.com/propeller-heads/tycho-indexer/commit/54fa5c4a53f58e3562d1225f523c46831e8ae4ce))
* wait block time + timeout for first message ([751aae7](https://github.com/propeller-heads/tycho-indexer/commit/751aae7e62881412ca58840dd97085147b5a47df))

## [0.63.1](https://github.com/propeller-heads/tycho-indexer/compare/0.63.0...0.63.1) (2025-03-26)


### Bug Fixes

* add missing version to checkout action ([c025616](https://github.com/propeller-heads/tycho-indexer/commit/c025616b3c19106113c195bc95cb04c05848153f))
* add missing version to checkout action ([#537](https://github.com/propeller-heads/tycho-indexer/issues/537)) ([a803970](https://github.com/propeller-heads/tycho-indexer/commit/a803970ee129ef8d9ed8317ca0d2ecb5fe8c52c6))

## [0.63.0](https://github.com/propeller-heads/tycho-indexer/compare/0.62.0...0.63.0) (2025-03-26)


### Features

* Rename tycho-core to tycho-common. ([f5ed755](https://github.com/propeller-heads/tycho-indexer/commit/f5ed7559adf4fc64b4ac39ea0afdb9845e23bb1e))
* Rename tycho-core to tycho-common. ([#536](https://github.com/propeller-heads/tycho-indexer/issues/536)) ([476f3f3](https://github.com/propeller-heads/tycho-indexer/commit/476f3f34f58039877fa47863fd37e541ae4bb25f))

## [0.62.0](https://github.com/propeller-heads/tycho-indexer/compare/0.61.1...0.62.0) (2025-03-25)


### Features

* add Unichain support ([2422692](https://github.com/propeller-heads/tycho-indexer/commit/242269286d6020c1bd1489606783f2bf2e9ed6fd))
* add Unichain support ([#534](https://github.com/propeller-heads/tycho-indexer/issues/534)) ([e0c1b41](https://github.com/propeller-heads/tycho-indexer/commit/e0c1b41209b95b7408ef7a795ab99baea7b922d2))

## [0.61.1](https://github.com/propeller-heads/tycho-indexer/compare/0.61.0...0.61.1) (2025-03-11)


### Bug Fixes

* Add default to change attr to deprecate ([38efe73](https://github.com/propeller-heads/tycho-indexer/commit/38efe738f1620409f521c8ee5757c1b0f0598032))
* Revert skipping serialization on change field ([12e4482](https://github.com/propeller-heads/tycho-indexer/commit/12e4482f0b7e148223dbf550b3dd2223291d51fe))
* Revert skipping serialization on change field ([#529](https://github.com/propeller-heads/tycho-indexer/issues/529)) ([d53c7cf](https://github.com/propeller-heads/tycho-indexer/commit/d53c7cfe2607e30eaba517a49f0f3a444df7445c))

## [0.61.0](https://github.com/propeller-heads/tycho-indexer/compare/0.60.0...0.61.0) (2025-03-11)


### Features

* Add propellerheads docs domain to CORS allowance list ([7d87115](https://github.com/propeller-heads/tycho-indexer/commit/7d8711574bdf15c5e20fe9de1705a3dfd5bb85ab))
* add security requirement to paths ([55eec82](https://github.com/propeller-heads/tycho-indexer/commit/55eec823f39dc01d83407c63fad78a246e9da582))
* Allow CORS from Gitbook UI ([83c68b9](https://github.com/propeller-heads/tycho-indexer/commit/83c68b99a0fcd0ae26db230b2341e59d8fedbb65))
* Allow CORS from Gitbook UI ([#526](https://github.com/propeller-heads/tycho-indexer/issues/526)) ([98f8b41](https://github.com/propeller-heads/tycho-indexer/commit/98f8b4108e137b87bf5c98f00efc39d2c49021a8))
* Improve autogenerated openapi schema  ([#524](https://github.com/propeller-heads/tycho-indexer/issues/524)) ([53a4020](https://github.com/propeller-heads/tycho-indexer/commit/53a40202e9be65545e533a52592b86b57246de57))
* skip serializing change field on PC ([0317c8d](https://github.com/propeller-heads/tycho-indexer/commit/0317c8dc8a268ed78daa9d98fbfc74897d6cc5e9))

## [0.60.0](https://github.com/propeller-heads/tycho-indexer/compare/0.59.5...0.60.0) (2025-03-06)


### Features

* update codebase with latest substream message changes ([c5dca5e](https://github.com/propeller-heads/tycho-indexer/commit/c5dca5e5aac38b65f3fbd7e6472da28450263db9))
* update substreams proto files ([b72cb77](https://github.com/propeller-heads/tycho-indexer/commit/b72cb776e6ec88aaffd954c4374be39ee4c8b99c))
* update substreams proto messages ([#525](https://github.com/propeller-heads/tycho-indexer/issues/525)) ([3175a47](https://github.com/propeller-heads/tycho-indexer/commit/3175a470c552ca19495e1f7a532f07914b0a791b))

## [0.59.5](https://github.com/propeller-heads/tycho-indexer/compare/0.59.4...0.59.5) (2025-03-06)

## [0.59.4](https://github.com/propeller-heads/tycho-indexer/compare/0.59.3...0.59.4) (2025-03-06)

## [0.59.3](https://github.com/propeller-heads/tycho-indexer/compare/0.59.2...0.59.3) (2025-03-04)


### Bug Fixes

* update dockerfile ([114ad12](https://github.com/propeller-heads/tycho-indexer/commit/114ad127b494ec117f47dc30a21df141f9953739))
* update dockerfile ([dd4ffdc](https://github.com/propeller-heads/tycho-indexer/commit/dd4ffdc5e5a9bf177ce3504ab09f2285b9ad750f))
* update dockerfile ([be3c408](https://github.com/propeller-heads/tycho-indexer/commit/be3c40842e83a44e93244fd8c498e0da6e68b0df))
* update dockerfile ([#522](https://github.com/propeller-heads/tycho-indexer/issues/522)) ([488ac2e](https://github.com/propeller-heads/tycho-indexer/commit/488ac2edf3298085577b9b0eb506b4db37d27657))

## [0.59.2](https://github.com/propeller-heads/tycho-indexer/compare/0.59.1...0.59.2) (2025-03-04)

## [0.59.1](https://github.com/propeller-heads/tycho-indexer/compare/0.59.0...0.59.1) (2025-03-04)

## [0.59.0](https://github.com/propeller-heads/tycho-indexer/compare/0.58.3...0.59.0) (2025-02-28)


### Features

* fix conflicting timestamps, update latest block on reverts ([0bbd30e](https://github.com/propeller-heads/tycho-indexer/commit/0bbd30e64c7a5e74e173d5e3195449353c76efbd))
* get block by hash instead of number ([b38d97d](https://github.com/propeller-heads/tycho-indexer/commit/b38d97d1288bf528df6a9f21f68b8390479612e6))
* Handle blocks with same ts ([#494](https://github.com/propeller-heads/tycho-indexer/issues/494)) ([314de48](https://github.com/propeller-heads/tycho-indexer/commit/314de48e270ad8a749a72d3b254fc634a8994cc6))
* remove #[allow(dead_code)] ([f88c606](https://github.com/propeller-heads/tycho-indexer/commit/f88c606fe9040b316164727870645abf415c8632))
* return block_id together with cursor ([160757a](https://github.com/propeller-heads/tycho-indexer/commit/160757a1b662248dc0894074f342cb4e5250383b))
* simplify logic, remove previous block ts overwrite for Arbitrum ([e32cd2b](https://github.com/propeller-heads/tycho-indexer/commit/e32cd2bbb3778e10b5f25f7c8867b944ce63b8be))

## [0.58.3](https://github.com/propeller-heads/tycho-indexer/compare/0.58.2...0.58.3) (2025-02-28)


### Bug Fixes

* Fix token_balances typing on ResponseAccount ([e9d854b](https://github.com/propeller-heads/tycho-indexer/commit/e9d854bd9dedced448ffe6067a55738bf21cc689))
* Fix token_balances typing on ResponseAccount ([#514](https://github.com/propeller-heads/tycho-indexer/issues/514)) ([924e3d0](https://github.com/propeller-heads/tycho-indexer/commit/924e3d037d3def9dfb4804548de49e4095a547d7))

## [0.58.2](https://github.com/propeller-heads/tycho-indexer/compare/0.58.1...0.58.2) (2025-02-27)


### Bug Fixes

* propagate more meaningful RPC errors on the client ([#515](https://github.com/propeller-heads/tycho-indexer/issues/515)) ([6261432](https://github.com/propeller-heads/tycho-indexer/commit/6261432585ae1f2d4f8a99b6cfd629e4a9f1285f))
* propogate more meaningful RPC errors on the client ([bf92d73](https://github.com/propeller-heads/tycho-indexer/commit/bf92d73ae4a0535619b4d8d42f78c6c981403c34))
* return error with body on failed response parsing ([08b74cc](https://github.com/propeller-heads/tycho-indexer/commit/08b74cc0178dc0d69a3e461c271c401e3d23ee1e))

## [0.58.1](https://github.com/propeller-heads/tycho-indexer/compare/0.58.0...0.58.1) (2025-02-26)


### Bug Fixes

* index tokens table on quality for quicker quality based lookups ([7f38460](https://github.com/propeller-heads/tycho-indexer/commit/7f38460f1189deee46c934ec7ad535d93218fdec))

## [0.58.0](https://github.com/propeller-heads/tycho-indexer/compare/0.57.2...0.58.0) (2025-02-26)


### Features

* update PG gateway get_tokens quality filter to be ranged ([9648dd6](https://github.com/propeller-heads/tycho-indexer/commit/9648dd6b4b5d7021d8cc0057b644bbf3e5a656f2))
* update postgres gateway get_tokens quality filter to be ranged ([#516](https://github.com/propeller-heads/tycho-indexer/issues/516)) ([72fac95](https://github.com/propeller-heads/tycho-indexer/commit/72fac95de65110625d5fba154e675240866274f7))

## [0.57.2](https://github.com/propeller-heads/tycho-indexer/compare/0.57.1...0.57.2) (2025-02-14)

## [0.57.1](https://github.com/propeller-heads/tycho-indexer/compare/0.57.0...0.57.1) (2025-02-14)


### Bug Fixes

* add arbitrum to the native token migration ([657aa53](https://github.com/propeller-heads/tycho-indexer/commit/657aa53110416f5c54c8fc0ef6bba3293dcacf12))
* add arbitrum to the native token migration ([#512](https://github.com/propeller-heads/tycho-indexer/issues/512)) ([4a76b38](https://github.com/propeller-heads/tycho-indexer/commit/4a76b3802b1b1c9082f6bfc162d585c8173a2d6e))

## [0.57.0](https://github.com/propeller-heads/tycho-indexer/compare/0.56.5...0.57.0) (2025-02-14)


### Features

* add account balances to client-py ([e37f1c6](https://github.com/propeller-heads/tycho-indexer/commit/e37f1c6d96599aaa3e86e91643f4aebb226db575))
* add account balances to ResponseAccount ([145f270](https://github.com/propeller-heads/tycho-indexer/commit/145f2709aa4f6f27e30cc513553fa80f68c206f4))
* add account_balances to BlockChanges dto struct ([7cc3e3c](https://github.com/propeller-heads/tycho-indexer/commit/7cc3e3cd66d3d5a5a046e84d373a38e653185c26))
* add add_account_balances postgres gateway fn ([a38c0ae](https://github.com/propeller-heads/tycho-indexer/commit/a38c0aec5353992aca3b30c50066c0e9fb8351b9))
* add get_account_balances gateway fn ([83e87ef](https://github.com/propeller-heads/tycho-indexer/commit/83e87eff5bda2a373c64f123a25f5f92d0f917c9))
* add migration for token_id in account_balance table ([d3acab0](https://github.com/propeller-heads/tycho-indexer/commit/d3acab0c53ead8a902e43eb4db5d3055b602046c))
* add migration for token_id in account_balance table ([#495](https://github.com/propeller-heads/tycho-indexer/issues/495)) ([fa7e424](https://github.com/propeller-heads/tycho-indexer/commit/fa7e42442bed5cf7b840736fd042008f065317c1))
* also ensure native token when ensuring chain on start-up ([4cfd6c2](https://github.com/propeller-heads/tycho-indexer/commit/4cfd6c2387ad99ee5b40dd0a630e47b9c62ef72e))
* fetch account balances on get_contracts ([9ded485](https://github.com/propeller-heads/tycho-indexer/commit/9ded485ad33f5336f7f35f5a24a2ceceebc0d04f))
* handle account balance changes on reverts ([4cf80bb](https://github.com/propeller-heads/tycho-indexer/commit/4cf80bb4fe56cb8010935398067d2d3da0fb11f7))
* implement chain -> native token DB id cache ([b35fe77](https://github.com/propeller-heads/tycho-indexer/commit/b35fe77049697215ed3b530474c673aba9f53a52))
* implement hardcoded chain -> native token map ([531348c](https://github.com/propeller-heads/tycho-indexer/commit/531348c524ad5c265a5dd185c3082a027efa75e0))
* update existing postgres gateway methods with AccountBalance ([f67fb68](https://github.com/propeller-heads/tycho-indexer/commit/f67fb68fab649dea0ceb260e85c0b5b2568fb54a))
* Update Tycho Python client Account DTO ([#506](https://github.com/propeller-heads/tycho-indexer/issues/506)) ([a48bb82](https://github.com/propeller-heads/tycho-indexer/commit/a48bb822b5b2a54d71100ab309012a88633097e0))


### Bug Fixes

* do not error if ensure chains finds existing chain ([3874ac0](https://github.com/propeller-heads/tycho-indexer/commit/3874ac0528c65ec1437471bcd0b1785cb0fa97d4))
* filter balances by native token on account balance delta retrieval ([2d4655b](https://github.com/propeller-heads/tycho-indexer/commit/2d4655b3f4ff3b5b6561a639a9768f0cc730a832))
* only insert ETH native token if DB has 1 chain ([8a38bca](https://github.com/propeller-heads/tycho-indexer/commit/8a38bcabc85ed9b777017980b7adc919aa00f9f3))
* re-add mistakenly removed dead code clippy skip ([0c2de2b](https://github.com/propeller-heads/tycho-indexer/commit/0c2de2b92dc2cae3e35ae82641abf39eb54518e8))
* remove balance_float field ([2bb50f4](https://github.com/propeller-heads/tycho-indexer/commit/2bb50f4788b2227cad43c0e0df7f706e81fa40fc))
* set native token gas correctly ([58f1832](https://github.com/propeller-heads/tycho-indexer/commit/58f1832c584042f25944212b07ce8114ca8686e2))
* set native token gas value and improve cache name ([d3c3033](https://github.com/propeller-heads/tycho-indexer/commit/d3c303334f8496ac2239c75b44d2a9311af64302))
* set Starknet native token to ETH ([3f7ec77](https://github.com/propeller-heads/tycho-indexer/commit/3f7ec7733c9604924094d507558513ff5a79dac7))
* update accout balance table constraints ([7278897](https://github.com/propeller-heads/tycho-indexer/commit/727889779358bae778ee9f8863448439642f7c9f))
* update get_contract to filter balances by native token ([03dc2e0](https://github.com/propeller-heads/tycho-indexer/commit/03dc2e0fa616dc512dda14c3bb422a3f8f91d077))

## [0.56.5](https://github.com/propeller-heads/tycho-indexer/compare/0.56.4...0.56.5) (2025-02-12)


### Bug Fixes

* **rpc:** correctly apply TVL filtering on `/protocol_component` requests ([dd4dc20](https://github.com/propeller-heads/tycho-indexer/commit/dd4dc203ededcbe9c6de1eb73b1f99884966f3b2))
* **rpc:** correctly apply TVL filtering on `/protocol_component` requests ([#511](https://github.com/propeller-heads/tycho-indexer/issues/511)) ([588e368](https://github.com/propeller-heads/tycho-indexer/commit/588e36806046b1a779c791d6d9959b4fc76153a2))

## [0.56.4](https://github.com/propeller-heads/tycho-indexer/compare/0.56.3...0.56.4) (2025-02-11)


### Bug Fixes

* default RPC client and server to use HTTP/2 ([#508](https://github.com/propeller-heads/tycho-indexer/issues/508)) ([f611383](https://github.com/propeller-heads/tycho-indexer/commit/f6113838c889e5fd76feeaa85b3e41fc9a5bebe6))
* disable connection pooling on tycho-client rpc ([c6bb715](https://github.com/propeller-heads/tycho-indexer/commit/c6bb715d24f4122801f71d86791483ec41a07d8c))
* finetune connection timeouts on rpc ([b06ec9b](https://github.com/propeller-heads/tycho-indexer/commit/b06ec9b9a107892acb76bbe012abd510b6e495e4))
* set both client and server to use HTTP/2 ([1516abe](https://github.com/propeller-heads/tycho-indexer/commit/1516abea713ab747835941e7a95726e54d38dd29))

## [0.56.3](https://github.com/propeller-heads/tycho-indexer/compare/0.56.2...0.56.3) (2025-02-10)


### Bug Fixes

* increase Base block time default ([9bcb718](https://github.com/propeller-heads/tycho-indexer/commit/9bcb7188f281c39c36b20af860666605d7d3b82f))
* increase Base blocktime default ([#510](https://github.com/propeller-heads/tycho-indexer/issues/510)) ([82702cd](https://github.com/propeller-heads/tycho-indexer/commit/82702cdeee20c53e04e0c9e6e720909a4155cd00))

## [0.56.2](https://github.com/propeller-heads/tycho-indexer/compare/0.56.1...0.56.2) (2025-02-07)

## [0.56.1](https://github.com/propeller-heads/tycho-indexer/compare/0.56.0...0.56.1) (2025-02-06)


### Bug Fixes

* improve efficiency of activity filter on tokens query ([5649e46](https://github.com/propeller-heads/tycho-indexer/commit/5649e4659aed1a9f23e64a8d2812b72b412dc03e))
* improve efficiency of activity filter on tokens query ([#504](https://github.com/propeller-heads/tycho-indexer/issues/504)) ([de741e6](https://github.com/propeller-heads/tycho-indexer/commit/de741e64d9de08d50017872c27975113310dffd8))

## [0.56.0](https://github.com/propeller-heads/tycho-indexer/compare/0.55.2...0.56.0) (2025-02-05)


### Features

* **rpc:** sort tokens by address in `get_protocol_component` ([3014126](https://github.com/propeller-heads/tycho-indexer/commit/3014126a7deecdc56ed5cdf998968193ef9b3443))
* **rpc:** sort tokens by address in `get_protocol_component` ([#503](https://github.com/propeller-heads/tycho-indexer/issues/503)) ([f59b665](https://github.com/propeller-heads/tycho-indexer/commit/f59b6658d5bfe87e61776f199901dabf7b31c1f9))

## [0.55.2](https://github.com/propeller-heads/tycho-indexer/compare/0.55.1...0.55.2) (2025-02-05)


### Bug Fixes

* update ChangeType enum derived traits ([2e9032e](https://github.com/propeller-heads/tycho-indexer/commit/2e9032ea0afe219e897f87d4bcbf10c9360bb011))
* update ChangeType enum derived traits ([#502](https://github.com/propeller-heads/tycho-indexer/issues/502)) ([383e348](https://github.com/propeller-heads/tycho-indexer/commit/383e3482f45bb7960ad6e2593c3d54e964b6357d))

## [0.55.1](https://github.com/propeller-heads/tycho-indexer/compare/0.55.0...0.55.1) (2025-01-30)


### Bug Fixes

* clean up imports ([a32f8f9](https://github.com/propeller-heads/tycho-indexer/commit/a32f8f9e8ce1cc933c39ea1578aea77f4e181673))
* clean up imports ([#499](https://github.com/propeller-heads/tycho-indexer/issues/499)) ([0a8971b](https://github.com/propeller-heads/tycho-indexer/commit/0a8971ba9b7b566247431f8bd0c9c087ac2f4161))
* fix protocol system endpoint conversion to POST ([9f8d11b](https://github.com/propeller-heads/tycho-indexer/commit/9f8d11bdd2aa76ed4a7869d966142a110cb804f3))
* fix protocol system endpoint conversion to POST ([#498](https://github.com/propeller-heads/tycho-indexer/issues/498)) ([e559128](https://github.com/propeller-heads/tycho-indexer/commit/e5591282340b408c1d23a13b4d4cebf5b3b64115))

## [0.55.0](https://github.com/propeller-heads/tycho-indexer/compare/0.54.0...0.55.0) (2025-01-29)


### Features

* make protocol system a POST endpoint ([d85b2a4](https://github.com/propeller-heads/tycho-indexer/commit/d85b2a44166c376808e634c13839d2a95b4705fa))
* make protocol system a POST endpoint ([#496](https://github.com/propeller-heads/tycho-indexer/issues/496)) ([aad6b51](https://github.com/propeller-heads/tycho-indexer/commit/aad6b5153203a502920b05b1fcad67c80e307ae3))

## [0.54.0](https://github.com/propeller-heads/tycho-indexer/compare/0.53.0...0.54.0) (2025-01-27)


### Features

* add AccountBalance model to tx aggregated model ([ee96ba2](https://github.com/propeller-heads/tycho-indexer/commit/ee96ba27233b1e6a114f2e7326c79d7f938fb416))
* Add AccountBalance to core models ([#493](https://github.com/propeller-heads/tycho-indexer/issues/493)) ([cb86d4e](https://github.com/propeller-heads/tycho-indexer/commit/cb86d4e0ffb905c4d51a0a3514296305b8d19d3b))
* update parsing of new protobuf message changes ([1c424c0](https://github.com/propeller-heads/tycho-indexer/commit/1c424c05606bf9f056b7849a64bce559b17d008f))

## [0.53.0](https://github.com/propeller-heads/tycho-indexer/compare/0.52.0...0.53.0) (2025-01-23)


### Features

* add account balances to protobuf messages ([349aa2c](https://github.com/propeller-heads/tycho-indexer/commit/349aa2c61e0766db72b18c4920588c3969c12de8))
* add AccountBalances to the protobuf messages ([#492](https://github.com/propeller-heads/tycho-indexer/issues/492)) ([08cb0c6](https://github.com/propeller-heads/tycho-indexer/commit/08cb0c600447851c91493d1e58e81ce1362d47da))


### Bug Fixes

* remove unnecessary tx field in ProtocolComponent ([43e6573](https://github.com/propeller-heads/tycho-indexer/commit/43e65737f05fb48f06051670882ffc379616b1dd))

## [0.52.0](https://github.com/propeller-heads/tycho-indexer/compare/0.51.0...0.52.0) (2025-01-22)


### Features

* Add Base to supported chains ([c0afd1a](https://github.com/propeller-heads/tycho-indexer/commit/c0afd1ac5df5a3302e4a5153638d1c71889fa2be))
* Add Base to supported chains ([#491](https://github.com/propeller-heads/tycho-indexer/issues/491)) ([31447a8](https://github.com/propeller-heads/tycho-indexer/commit/31447a8ad3de358f330775e634bda326714cf2da))

## [0.51.0](https://github.com/propeller-heads/tycho-indexer/compare/0.50.0...0.51.0) (2025-01-20)


### Features

* update substreams client to accept compressed messages ([3a68674](https://github.com/propeller-heads/tycho-indexer/commit/3a6867418ba78a89568757a249dcd66fe2b758ff))
* update substreams client to accept compressed messages ([#489](https://github.com/propeller-heads/tycho-indexer/issues/489)) ([b441682](https://github.com/propeller-heads/tycho-indexer/commit/b4416824d66799d208812bd698ca12e16bba01cc))

## [0.50.0](https://github.com/propeller-heads/tycho-indexer/compare/0.49.2...0.50.0) (2025-01-17)


### Features

* add protocol system rpc ([#484](https://github.com/propeller-heads/tycho-indexer/issues/484)) ([9987d56](https://github.com/propeller-heads/tycho-indexer/commit/9987d5630c8be58173ca73a85549bf5f7c585644))
* add protocol_systems rpc ([9e44522](https://github.com/propeller-heads/tycho-indexer/commit/9e4452234a51a3ce83e76c82cfad0d430b0775ab))


### Bug Fixes

* add cache exist ([97f75a1](https://github.com/propeller-heads/tycho-indexer/commit/97f75a12cd1ff3b2a6cca8edf9b555d819192ac9))
* add sort before pagination ([c864f8f](https://github.com/propeller-heads/tycho-indexer/commit/c864f8f43669f778d01dca937d0e263918abf9ae))
* get method ([8540c47](https://github.com/propeller-heads/tycho-indexer/commit/8540c474e9b7a716cb4e2d61229d874d19fd51ad))

## [0.49.2](https://github.com/propeller-heads/tycho-indexer/compare/0.49.1...0.49.2) (2025-01-16)


### Bug Fixes

* add more db gateway 'get' tracing spans ([#487](https://github.com/propeller-heads/tycho-indexer/issues/487)) ([b11ee91](https://github.com/propeller-heads/tycho-indexer/commit/b11ee913628b0ae3053081b415e0c67472390df6))
* add more db gateway read spans ([958f357](https://github.com/propeller-heads/tycho-indexer/commit/958f357b7fd9ee8f4f59484133803c52ebbad3b5))

## [0.49.1](https://github.com/propeller-heads/tycho-indexer/compare/0.49.0...0.49.1) (2025-01-13)


### Bug Fixes

* map empty user identity to 'unknown' in metrics ([352016a](https://github.com/propeller-heads/tycho-indexer/commit/352016abbf6f9b8947af8a3a4baf1a0353a6ca33))
* map empty user identity to 'unknown' in metrics ([#485](https://github.com/propeller-heads/tycho-indexer/issues/485)) ([8d9fb62](https://github.com/propeller-heads/tycho-indexer/commit/8d9fb62c940f7b4d1c3c96e2d1dbb82242ef8f56))

## [0.49.0](https://github.com/propeller-heads/tycho-indexer/compare/0.48.0...0.49.0) (2025-01-10)


### Features

* add chain reorg metric ([b17b74f](https://github.com/propeller-heads/tycho-indexer/commit/b17b74f42b702d05d5283f010f7ebc0e5fe0766c))
* add substreams block message size metric ([5180275](https://github.com/propeller-heads/tycho-indexer/commit/5180275a876f29f06c9548d116cfc99980ac343a))
* extend substreams block message metrics ([#482](https://github.com/propeller-heads/tycho-indexer/issues/482)) ([b005e26](https://github.com/propeller-heads/tycho-indexer/commit/b005e26ec23b9ef318b324ac10301f04852d2be7))


### Bug Fixes

* add to and from block data to reorg metric ([44df826](https://github.com/propeller-heads/tycho-indexer/commit/44df826b5635864e1e6c067c7c8516e29fc94066))

## [0.48.0](https://github.com/propeller-heads/tycho-indexer/compare/0.47.0...0.48.0) (2025-01-10)


### Features

* bound end_idx to latest ([ea548ef](https://github.com/propeller-heads/tycho-indexer/commit/ea548ef21d78c3ace7c144223029f35b29f956ed))
* predefined behaviour for latest ts ([2ae6012](https://github.com/propeller-heads/tycho-indexer/commit/2ae60126cc71cd60a16d36e430e3b732a9b53542))
* revert changes and match current time ([81ad8e1](https://github.com/propeller-heads/tycho-indexer/commit/81ad8e19cfc654f8b21bd1817efaad34a1826fe7))
* revert previous changes && make version optional ([be15c0d](https://github.com/propeller-heads/tycho-indexer/commit/be15c0d8932219ca716644e1c4a685a02171401c))


### Bug Fixes

* delete all account balances for accounts to be deleted ([a3d9ffc](https://github.com/propeller-heads/tycho-indexer/commit/a3d9ffc0db659d8a074cb0e5c73f92fea9e1c72d))
* fix account balances bug ([c0b6678](https://github.com/propeller-heads/tycho-indexer/commit/c0b6678fb09786f0522a875cebae345e521ddf3c))
* fix protocol system deletion script account balances bug ([#477](https://github.com/propeller-heads/tycho-indexer/issues/477)) ([a749b53](https://github.com/propeller-heads/tycho-indexer/commit/a749b5305f23d4a66b177f6c89d6c269a62801e4))
* get_block_range ([6460d3d](https://github.com/propeller-heads/tycho-indexer/commit/6460d3d297a6667417f71f39fc066f897c0af762))
* test ([fe343d4](https://github.com/propeller-heads/tycho-indexer/commit/fe343d4e5e0396cb05c33a84de12fb3c1878a6ef))
* Update get_block_range to return full buffer when Ts is now or greater ([#470](https://github.com/propeller-heads/tycho-indexer/issues/470)) ([9507f32](https://github.com/propeller-heads/tycho-indexer/commit/9507f3280678be1b13f47feae7b90d523ef9d91e))

## [0.47.0](https://github.com/propeller-heads/tycho-indexer/compare/0.46.8...0.47.0) (2025-01-10)


### Features

* add user identity to ws connection metrics ([ac807b2](https://github.com/propeller-heads/tycho-indexer/commit/ac807b265f775aa27509cc3caa06274fddcda467))
* add user identity to ws connection metrics ([#480](https://github.com/propeller-heads/tycho-indexer/issues/480)) ([f2a3c8d](https://github.com/propeller-heads/tycho-indexer/commit/f2a3c8d1b0fbacdaea73277a60ca52a862b29d10))


### Bug Fixes

* default to 'unknown' if no user identity is present ([977f02e](https://github.com/propeller-heads/tycho-indexer/commit/977f02e6385ed283b0915ab020de6403a910f2df))

## [0.46.8](https://github.com/propeller-heads/tycho-indexer/compare/0.46.7...0.46.8) (2025-01-10)

## [0.46.7](https://github.com/propeller-heads/tycho-indexer/compare/0.46.6...0.46.7) (2025-01-09)


### Bug Fixes

* docker build ([68cb6a8](https://github.com/propeller-heads/tycho-indexer/commit/68cb6a8ef3abd146871ef5adaf8b91cfcf6e01bb)), closes [#474](https://github.com/propeller-heads/tycho-indexer/issues/474)
* docker build ([#475](https://github.com/propeller-heads/tycho-indexer/issues/475)) ([3569ee3](https://github.com/propeller-heads/tycho-indexer/commit/3569ee3ed22e25a8c78657ea09a87bf703451c58))

## [0.46.6](https://github.com/propeller-heads/tycho-indexer/compare/0.46.5...0.46.6) (2025-01-07)


### Bug Fixes

* changed validate pr condition ([c2913e6](https://github.com/propeller-heads/tycho-indexer/commit/c2913e618aba3000f4f5be0f1ae2b9a5f017b3a3))
* changed validate pr condition ([#476](https://github.com/propeller-heads/tycho-indexer/issues/476)) ([7bb6e84](https://github.com/propeller-heads/tycho-indexer/commit/7bb6e84bb31b63330d471265e6826eb9f8b5193f))
* try to run validate pr ([e646ed8](https://github.com/propeller-heads/tycho-indexer/commit/e646ed882662eb352c109f1391dda556591303ba))
* try to run validate pr ([4da002f](https://github.com/propeller-heads/tycho-indexer/commit/4da002f687cc1548f2cbf024e40c2270dc2bb4a5))
* try to run validate pr ([e85317d](https://github.com/propeller-heads/tycho-indexer/commit/e85317df16a7dcdf49847817ae7f89e9e250e2b5))

## [0.46.5](https://github.com/propeller-heads/tycho-indexer/compare/0.46.4...0.46.5) (2024-12-20)


### Bug Fixes

* switch block_processing_time metric to a gauge ([6ce8fd0](https://github.com/propeller-heads/tycho-indexer/commit/6ce8fd08f314862724a2a3aa805341cf02c5d88d))
* switch block_processing_time metric to a gauge ([#466](https://github.com/propeller-heads/tycho-indexer/issues/466)) ([8f2f584](https://github.com/propeller-heads/tycho-indexer/commit/8f2f5848d4dccf488557f9f55db0adb1baee9faa))

## [0.46.4](https://github.com/propeller-heads/tycho-indexer/compare/0.46.3...0.46.4) (2024-12-19)


### Bug Fixes

* calculate substream lag in millis ([5f3d503](https://github.com/propeller-heads/tycho-indexer/commit/5f3d503141f0b89c3c1ebae0f8c5f734b2b2770c))
* calculate substream lag in millis ([#465](https://github.com/propeller-heads/tycho-indexer/issues/465)) ([07916ff](https://github.com/propeller-heads/tycho-indexer/commit/07916fffbd61f6d68eaf3609762a41fa8b5c5057))

## [0.46.3](https://github.com/propeller-heads/tycho-indexer/compare/0.46.2...0.46.3) (2024-12-18)


### Bug Fixes

* rpc_requests metrics typo ([5cc490c](https://github.com/propeller-heads/tycho-indexer/commit/5cc490c6f6283c0c5b40bd54e17f8d5f290de3e2))
* split chain and extractor metric labels ([f15f2e2](https://github.com/propeller-heads/tycho-indexer/commit/f15f2e2ffa17cd4f34a4a8493bdb6e8892a7789e))
* split chain and extractor metric labels ([#463](https://github.com/propeller-heads/tycho-indexer/issues/463)) ([b98a5db](https://github.com/propeller-heads/tycho-indexer/commit/b98a5dbc74cbf76cfae8eae3d8b93a9c2c36d73a))

## [0.46.2](https://github.com/propeller-heads/tycho-indexer/compare/0.46.1...0.46.2) (2024-12-18)


### Bug Fixes

* decrement active subscription on ws connection close ([329fedd](https://github.com/propeller-heads/tycho-indexer/commit/329fedda025f42d6c65da931d4a9f0af1cc7a94c))
* decrement active subscription on ws connection close ([#462](https://github.com/propeller-heads/tycho-indexer/issues/462)) ([585ec90](https://github.com/propeller-heads/tycho-indexer/commit/585ec90fd6a62166a379e5a5a7a9e2917fd11a44))

## [0.46.1](https://github.com/propeller-heads/tycho-indexer/compare/0.46.0...0.46.1) (2024-12-17)


### Bug Fixes

* improve websocket metrics with extended metadata ([51c70eb](https://github.com/propeller-heads/tycho-indexer/commit/51c70eb54c8be6500f67335a393b89b60e9f9124))
* improve websocket metrics with extended metadata ([#460](https://github.com/propeller-heads/tycho-indexer/issues/460)) ([b8b3e1e](https://github.com/propeller-heads/tycho-indexer/commit/b8b3e1e8d5a9b966a830aed6dab18bfea72ba318))
* remove api key metric metadata ([4c12f56](https://github.com/propeller-heads/tycho-indexer/commit/4c12f5600f2d3cdbd185b8ced5274940c9434fc3))

## [0.46.0](https://github.com/propeller-heads/tycho-indexer/compare/0.45.2...0.46.0) (2024-12-16)


### Features

* **tycho-client:** increase pagination chunksize to 100 ([6c9b2da](https://github.com/propeller-heads/tycho-indexer/commit/6c9b2dac16b1f1ba999dc3028c480c908065037c))
* **tycho-client:** increase pagination chunksize to 100 ([#459](https://github.com/propeller-heads/tycho-indexer/issues/459)) ([c8b7ac6](https://github.com/propeller-heads/tycho-indexer/commit/c8b7ac6c6d30f484d03fffb6bcde29a7a4e41b6b))

## [0.45.2](https://github.com/propeller-heads/tycho-indexer/compare/0.45.1...0.45.2) (2024-12-13)


### Bug Fixes

* add extractor tag to block processing time metric ([d055d29](https://github.com/propeller-heads/tycho-indexer/commit/d055d295d0134e94d28bde725183f1f97686b360))
* add extractor tag to block processing time metric ([#458](https://github.com/propeller-heads/tycho-indexer/issues/458)) ([8305784](https://github.com/propeller-heads/tycho-indexer/commit/830578471caed1462a4e34148ade8680f00b569c))

## [0.45.1](https://github.com/propeller-heads/tycho-indexer/compare/0.45.0...0.45.1) (2024-12-12)


### Bug Fixes

* update SQL script to prune `transaction` table ([e43094a](https://github.com/propeller-heads/tycho-indexer/commit/e43094a529ea41c3a739ad458599bfc7eb627755))
* update SQL script to prune `transaction` table ([#455](https://github.com/propeller-heads/tycho-indexer/issues/455)) ([34ec325](https://github.com/propeller-heads/tycho-indexer/commit/34ec32557a5647bc828015e0813b6297ef9b4dc0))

## [0.45.0](https://github.com/propeller-heads/tycho-indexer/compare/0.44.0...0.45.0) (2024-12-12)


### Features

* add active websocket connections metric ([94f0a44](https://github.com/propeller-heads/tycho-indexer/commit/94f0a44c79a805c2075c30a219c3549811452ea4))
* add block processing time metric ([dc83c5e](https://github.com/propeller-heads/tycho-indexer/commit/dc83c5ea279c7d0140c65ba8404dcda60b9268a3))
* add dropped websocket connections metric ([5349418](https://github.com/propeller-heads/tycho-indexer/commit/53494184d16647c16fb6295e71fa6a45349ab57b))
* add metric for extractors current block ([ce89671](https://github.com/propeller-heads/tycho-indexer/commit/ce896718605054fc1073f1c4281c8b41d717b51b))
* add remaining sync time metric ([49de728](https://github.com/propeller-heads/tycho-indexer/commit/49de7281ae4f686b5332fdeaf32d73efc728c6e1))
* add RPC cache hits and misses count metrics ([10cef88](https://github.com/propeller-heads/tycho-indexer/commit/10cef881e903a1fb233df9dca0dca00fd370010a))
* add RPC failed requests count metric ([1dd9f95](https://github.com/propeller-heads/tycho-indexer/commit/1dd9f950ea7e8982f6b852f8f21597b106d04049))
* add RPC requests count metric ([571af0f](https://github.com/propeller-heads/tycho-indexer/commit/571af0fae7753abdf04eb1ca39f731224dff837d))
* add substream failure metrics ([258acb9](https://github.com/propeller-heads/tycho-indexer/commit/258acb90b1f5cfedc5f908ed7b526846544c72e1))
* add substreams lag metric ([485ea9c](https://github.com/propeller-heads/tycho-indexer/commit/485ea9cbf5d6b1d9508560ad33e072b2136d620f))
* add tycho-indexer metrics  ([#454](https://github.com/propeller-heads/tycho-indexer/issues/454)) ([13f780f](https://github.com/propeller-heads/tycho-indexer/commit/13f780fc4a5af6e5d0aa33987b94104c8f816044))


### Bug Fixes

* improve metric naming ([ddfedab](https://github.com/propeller-heads/tycho-indexer/commit/ddfedabdf85522b99cb8b9f42bc66001a5e1afef))
* improve substream metric labels ([3bfbf37](https://github.com/propeller-heads/tycho-indexer/commit/3bfbf378ce7f1feeed5dcee8601514b730d1a28e))

## [0.44.0](https://github.com/propeller-heads/tycho-indexer/compare/0.43.0...0.44.0) (2024-12-06)


### Features

* add metrics exporter and expose /metrics endpoint ([ff247c7](https://github.com/propeller-heads/tycho-indexer/commit/ff247c7a1b3e01c347bc66899be154b8143d4cfc))
* set up metrics exporter ([#453](https://github.com/propeller-heads/tycho-indexer/issues/453)) ([c426cd3](https://github.com/propeller-heads/tycho-indexer/commit/c426cd3e7588e62286d9cfc86c2d2e55204ff6fa))

## [0.43.0](https://github.com/propeller-heads/tycho-indexer/compare/0.42.3...0.43.0) (2024-11-29)


### Features

* Allow FeedMsg to be deserialized. ([f8d7655](https://github.com/propeller-heads/tycho-indexer/commit/f8d765554194ddd222e4c6f07811e8c99700615a))
* Allow FeedMsg to be deserialized. ([#451](https://github.com/propeller-heads/tycho-indexer/issues/451)) ([5d22803](https://github.com/propeller-heads/tycho-indexer/commit/5d228037843eb71555bb4478ca17a47e0ab996b7))

## [0.42.3](https://github.com/propeller-heads/tycho-indexer/compare/0.42.2...0.42.3) (2024-11-26)


### Bug Fixes

* **client:** remove hardcoded tycho host url ([2d9b1e1](https://github.com/propeller-heads/tycho-indexer/commit/2d9b1e1cda595c4a1329fcdd478bd2e57d77a260))
* **client:** remove hardcoded Tycho host url ([#449](https://github.com/propeller-heads/tycho-indexer/issues/449)) ([0181a1e](https://github.com/propeller-heads/tycho-indexer/commit/0181a1ef8c76a747e2192443525feb91973b155d))

## [0.42.2](https://github.com/propeller-heads/tycho-indexer/compare/0.42.1...0.42.2) (2024-11-25)


### Bug Fixes

* **rpc:** add buffer lookup for version given as block hash ([8fd6a86](https://github.com/propeller-heads/tycho-indexer/commit/8fd6a86eef8a328ef2ea625d71144e27af1529c9))
* **rpc:** add buffer lookup for version given as block hash ([#435](https://github.com/propeller-heads/tycho-indexer/issues/435)) ([a9672ad](https://github.com/propeller-heads/tycho-indexer/commit/a9672ad0e92dcc5af2f04c452e48e9007088a572))

## [0.42.1](https://github.com/propeller-heads/tycho-indexer/compare/0.42.0...0.42.1) (2024-11-20)


### Bug Fixes

* fix token analysis cronjob not setting quality for good tokens ([e0470dd](https://github.com/propeller-heads/tycho-indexer/commit/e0470dd0a97ea209d6789822ed80879e4311df6d))

## [0.42.0](https://github.com/propeller-heads/tycho-indexer/compare/0.41.1...0.42.0) (2024-11-19)


### Features

* **hex_bytes:** change hex bytes conversions to big endian ([3961824](https://github.com/propeller-heads/tycho-indexer/commit/39618244c4bbdc90d09af3af740edc34e6e68f76))
* **hex_bytes:** change hex bytes conversions to big endian ([#429](https://github.com/propeller-heads/tycho-indexer/issues/429)) ([e88a4c6](https://github.com/propeller-heads/tycho-indexer/commit/e88a4c67a9865f9505cf9827bb64e24e9cd73845))
* **tycho-ethereum:** update ether <-> bytes conversions to big endian ([3943560](https://github.com/propeller-heads/tycho-indexer/commit/39435606aaf0e92f9d5051a5df17617a0c7a075e))


### Bug Fixes

* make ethcontract optional ([2482ecc](https://github.com/propeller-heads/tycho-indexer/commit/2482ecc0592c1ef2592252543d00759fe22c11fc))

## [0.41.1](https://github.com/propeller-heads/tycho-indexer/compare/0.41.0...0.41.1) (2024-11-10)


### Bug Fixes

* fix formatting ([02f4d59](https://github.com/propeller-heads/tycho-indexer/commit/02f4d59ab7515a154110030eea97d956b8fcda47))
* fix token preprocessor symbol length to 255 chars ([0af6caa](https://github.com/propeller-heads/tycho-indexer/commit/0af6caa6c559222c12cc23f420c01dd5989a6a6c))
* fix token preprocessor symbol length to 255 chars ([#433](https://github.com/propeller-heads/tycho-indexer/issues/433)) ([466e620](https://github.com/propeller-heads/tycho-indexer/commit/466e6202e2409a47d0585dcbd535b63c23574e4b))
* **indexer:** correctly truncate token symbol ([9d7cd61](https://github.com/propeller-heads/tycho-indexer/commit/9d7cd6126c6e5dead0fa544a08c6d86807730ac8))

## [0.41.0](https://github.com/propeller-heads/tycho-indexer/compare/0.40.0...0.41.0) (2024-11-04)


### Features

* **tycho-client:** return the tokio handle from the stream builder ([06a669e](https://github.com/propeller-heads/tycho-indexer/commit/06a669e59ef2ec05c3aeb9a60b571a44ccf6e5ec))
* **tycho-client:** return the tokio handle from the stream builder ([#441](https://github.com/propeller-heads/tycho-indexer/issues/441)) ([173e774](https://github.com/propeller-heads/tycho-indexer/commit/173e774bd3726df5c93a938eafa8d1762a363250))

## [0.40.0](https://github.com/propeller-heads/tycho-indexer/compare/0.39.0...0.40.0) (2024-11-04)


### Features

* **tycho-client:** create rust client builder ([21d11a1](https://github.com/propeller-heads/tycho-indexer/commit/21d11a1a8dae0d79d675350902bbeaad60fa09a4))
* **tycho-client:** implement a rust client stream builder ([#439](https://github.com/propeller-heads/tycho-indexer/issues/439)) ([20be73c](https://github.com/propeller-heads/tycho-indexer/commit/20be73cdc4391805e2acf405ccf2fb5191dec3b7))
* **tycho-client:** improve error handling on TychoStreamBuilder ([b0a175c](https://github.com/propeller-heads/tycho-indexer/commit/b0a175ce0b4b484eecf85e12330f75925c3fa717))


### Bug Fixes

* **tycho-client:** do not error if no auth key is provided with tsl active ([19ac0d1](https://github.com/propeller-heads/tycho-indexer/commit/19ac0d12b1ed974b5ccb95cf2f62eca0f3b647ed))
* **tycho-client:** support fetching auth token from env var ([c1c03aa](https://github.com/propeller-heads/tycho-indexer/commit/c1c03aaa0a74b9170b57e70cf8e05fc9a8e79573))

## [0.39.0](https://github.com/propeller-heads/tycho-indexer/compare/0.38.0...0.39.0) (2024-11-02)


### Features

* **indexer:** expose s3 bucket as cli arg ([a55e126](https://github.com/propeller-heads/tycho-indexer/commit/a55e1265af2bf5b5bdc6c284c49128fc2590ae2f))
* **indexer:** parse s3 bucket from env variable ([c67fc38](https://github.com/propeller-heads/tycho-indexer/commit/c67fc3812007edc644b86efc45fa499aa098b2a9))
* **indexer:** parse s3 bucket from env variable ([#440](https://github.com/propeller-heads/tycho-indexer/issues/440)) ([104c4e9](https://github.com/propeller-heads/tycho-indexer/commit/104c4e90cf18a81dfe40ea5ea71b57f9be607691))

## [0.38.0](https://github.com/propeller-heads/tycho-indexer/compare/0.37.0...0.38.0) (2024-10-31)


### Features

* **rpc:** mark chain field in version param as deprecated ([8c00bde](https://github.com/propeller-heads/tycho-indexer/commit/8c00bdeb75edac5939f5eff415639cba7dd0d420))
* **rpc:** remove chain param from individual protocol ids ([4386dd0](https://github.com/propeller-heads/tycho-indexer/commit/4386dd0993d94484b39e861c989b559dd1f82ee0))
* **rpc:** remove chain param from individual protocol ids ([#437](https://github.com/propeller-heads/tycho-indexer/issues/437)) ([8c10d6a](https://github.com/propeller-heads/tycho-indexer/commit/8c10d6a9f8960f2d0e6d3bba50d1f82a41e935f2))
* **tycho-client:** update state endpoint body ([c535f79](https://github.com/propeller-heads/tycho-indexer/commit/c535f79a35bad00ca2443a1d643a9a344bb44118))

## [0.37.0](https://github.com/propeller-heads/tycho-indexer/compare/0.36.0...0.37.0) (2024-10-30)


### Features

* **storage:** update protocol state fetch query to apply all given filters ([1f64df2](https://github.com/propeller-heads/tycho-indexer/commit/1f64df222e7b258571e4b176dc779321f8ca504f))
* **storage:** update protocol state fetch query to apply all given filters ([#432](https://github.com/propeller-heads/tycho-indexer/issues/432)) ([5cb824e](https://github.com/propeller-heads/tycho-indexer/commit/5cb824e13c1cb4c86b290162cdeca6200307bb9f))

## [0.36.0](https://github.com/propeller-heads/tycho-indexer/compare/0.35.3...0.36.0) (2024-10-30)


### Features

* **scripts:** add balance check in uniswapv3 validation script ([25dc808](https://github.com/propeller-heads/tycho-indexer/commit/25dc8082d7223d89e4de12a539612d007f66fb5f))
* **scripts:** update uniswapv3 check script ([e1a1ce0](https://github.com/propeller-heads/tycho-indexer/commit/e1a1ce0f7351b29069d2f5b1bf9b9be2f3075012))

## [0.35.3](https://github.com/propeller-heads/tycho-indexer/compare/0.35.2...0.35.3) (2024-10-25)


### Bug Fixes

* **indexer:** correctly handle attributes deletions ([57fad94](https://github.com/propeller-heads/tycho-indexer/commit/57fad947c172ad0b5ecf9078a32580c204df679d))
* **indexer:** correctly handle attributes deletions ([#420](https://github.com/propeller-heads/tycho-indexer/issues/420)) ([faa08f6](https://github.com/propeller-heads/tycho-indexer/commit/faa08f645fc8a63ad2ed1fcd8689f586f96af1b5))

## [0.35.2](https://github.com/propeller-heads/tycho-indexer/compare/0.35.1...0.35.2) (2024-10-25)


### Bug Fixes

* pacakge release workflow ([5881d64](https://github.com/propeller-heads/tycho-indexer/commit/5881d641467325f26a164c73dd7cd64cbb344135))
* pacakge release workflow ([#431](https://github.com/propeller-heads/tycho-indexer/issues/431)) ([7b329a3](https://github.com/propeller-heads/tycho-indexer/commit/7b329a3f90fda2b1571617adcad83e8b7c36d39e))

## [0.35.1](https://github.com/propeller-heads/tycho-indexer/compare/0.35.0...0.35.1) (2024-10-24)


### Bug Fixes

* Fix ProtocolState RPC pagination by pre-paginating IDs ([fa485d2](https://github.com/propeller-heads/tycho-indexer/commit/fa485d25825df645380ea5d155bae010006f5ff4))
* Fix ProtocolState RPC pagination by pre-paginating IDs ([#425](https://github.com/propeller-heads/tycho-indexer/issues/425)) ([64ee5ce](https://github.com/propeller-heads/tycho-indexer/commit/64ee5ce22a56445b1bf7f970e96e78206b57f40d))
* remove unnecessary clone ([287d57f](https://github.com/propeller-heads/tycho-indexer/commit/287d57f9565bf2da4dcc80c406da6d9f845b0867))
* return total components when no id is specified for protocol_states ([8a78cb9](https://github.com/propeller-heads/tycho-indexer/commit/8a78cb9d6a7825afd66f4fa6b15483d8ce3ea771))

## [0.35.0](https://github.com/propeller-heads/tycho-indexer/compare/0.34.1...0.35.0) (2024-10-24)


### Features

* **ci:** Build wheels for python client. ([b882252](https://github.com/propeller-heads/tycho-indexer/commit/b8822526aa73f5643f5cf821ce1f64febc07605a))
* Ship tycho-client-py with binaries ([#427](https://github.com/propeller-heads/tycho-indexer/issues/427)) ([6e55465](https://github.com/propeller-heads/tycho-indexer/commit/6e55465fc8cc6a5f636016b7d45f19310b0c5ea8))
* **tycho-client:** Distribute binary with python lib. ([1540a4a](https://github.com/propeller-heads/tycho-indexer/commit/1540a4a9fb495746f479d4ce1ed5fd9477ae8556))

## [0.34.1](https://github.com/propeller-heads/tycho-indexer/compare/0.34.0...0.34.1) (2024-10-23)


### Bug Fixes

* **rpc:** correctly pass down delta buffer in RPC ([a1f35d8](https://github.com/propeller-heads/tycho-indexer/commit/a1f35d8bd4871ec01386155c894db8d74ff3f180))
* **rpc:** correctly pass down delta buffer in RPC ([#428](https://github.com/propeller-heads/tycho-indexer/issues/428)) ([de328a0](https://github.com/propeller-heads/tycho-indexer/commit/de328a04b529331586d40363e2aa1f4b68f79bbe))

## [0.34.0](https://github.com/propeller-heads/tycho-indexer/compare/0.33.1...0.34.0) (2024-10-22)


### Features

* **indexer:** introduce configurable post processors ([a9b9f2c](https://github.com/propeller-heads/tycho-indexer/commit/a9b9f2ced4f79cd95431a02a9c32dd6234a7dcc4))
* **indexer:** introduce configurable post processors ([#423](https://github.com/propeller-heads/tycho-indexer/issues/423)) ([4627cb4](https://github.com/propeller-heads/tycho-indexer/commit/4627cb430d3a80773e474e29ced4491d4c4e1eae))


### Bug Fixes

* correctly propagate missing post processor error ([5f655ae](https://github.com/propeller-heads/tycho-indexer/commit/5f655aee05c3f7c5cf2fe9c55d30e7c5c495da92))

## [0.33.1](https://github.com/propeller-heads/tycho-indexer/compare/0.33.0...0.33.1) (2024-10-22)


### Bug Fixes

* added secrets for build and push ([#421](https://github.com/propeller-heads/tycho-indexer/issues/421)) ([6567024](https://github.com/propeller-heads/tycho-indexer/commit/656702412ea34b5527c0505cb845dc85b2bd6ddf))
* **rpc:** allow to run `RpcHandler` without pending deltas. ([9ebb629](https://github.com/propeller-heads/tycho-indexer/commit/9ebb6296851d32c3d213bd7772bb60bf7bff0801))
* **rpc:** correctly handle requests with no ids specified ([#412](https://github.com/propeller-heads/tycho-indexer/issues/412)) ([8c04f17](https://github.com/propeller-heads/tycho-indexer/commit/8c04f171031b101b9b409372cc22ad7251676ad4))
* **rpc:** correctly handle when no ids are requested ([5470bf1](https://github.com/propeller-heads/tycho-indexer/commit/5470bf1600984826f0c1f7495ab20ec42121d7ae))
* **rpc:** fix running RPC without extractors ([#411](https://github.com/propeller-heads/tycho-indexer/issues/411)) ([c5b05cb](https://github.com/propeller-heads/tycho-indexer/commit/c5b05cbf6097c83c2ea90ce472ea880329f6d3ea))

## [0.33.0](https://github.com/propeller-heads/tycho-indexer/compare/0.32.0...0.33.0) (2024-10-11)


### Features

* **rpc:** return custom message for RPC error ([02daedb](https://github.com/propeller-heads/tycho-indexer/commit/02daedb1a8fc66d7d0847eaa81f589f020a77881))
* **rpc:** return custom message for RPC error ([#414](https://github.com/propeller-heads/tycho-indexer/issues/414)) ([6a51645](https://github.com/propeller-heads/tycho-indexer/commit/6a51645e986c14b1d9a9ec00dcbae3dd2cca746d))

## [0.32.0](https://github.com/propeller-heads/tycho-indexer/compare/0.31.3...0.32.0) (2024-10-09)


### Features

* **tycho-client:** publicly expose snapshot vm storage ([55e7875](https://github.com/propeller-heads/tycho-indexer/commit/55e78752627dc1ee36f45eeaf7f56797b704f2ee))
* **tycho-client:** publicly expose snapshot vm storage ([#413](https://github.com/propeller-heads/tycho-indexer/issues/413)) ([ca2a3e7](https://github.com/propeller-heads/tycho-indexer/commit/ca2a3e7aef90a4aeee5c4b5d96741fc0aeb6db50))

## [0.31.3](https://github.com/propeller-heads/tycho-indexer/compare/0.31.2...0.31.3) (2024-10-07)

## [0.31.2](https://github.com/propeller-heads/tycho-indexer/compare/0.31.1...0.31.2) (2024-10-07)


### Bug Fixes

* **substreams:** output type in Substreams modules ([7d62512](https://github.com/propeller-heads/tycho-indexer/commit/7d625128d5242f2e7b589bff19e863af06070580))
* **uniswap-v2-substreams:** use correct strucs in store pools module. ([16bbfc3](https://github.com/propeller-heads/tycho-indexer/commit/16bbfc3ce4805b8e5c6fce74c43d0e7f09eb266b))

## [0.31.1](https://github.com/propeller-heads/tycho-indexer/compare/0.31.0...0.31.1) (2024-10-07)


### Bug Fixes

* exit build_wheel script on failed internal command ([47c30c7](https://github.com/propeller-heads/tycho-indexer/commit/47c30c7c66d0d32b4a8a2922e8e9bf06a37acb11))

## [0.31.0](https://github.com/propeller-heads/tycho-indexer/compare/0.30.2...0.31.0) (2024-10-07)


### Features

* Add auth token support to tycho python client ([#406](https://github.com/propeller-heads/tycho-indexer/issues/406)) ([85376a6](https://github.com/propeller-heads/tycho-indexer/commit/85376a624da4d91eef52c584602727cf2a7bf44e))
* add auth token to tycho python client rpc ([1033802](https://github.com/propeller-heads/tycho-indexer/commit/1033802b1c852b87d0e9b0761ad08be79855a8ce))
* add auth token to tycho python client stream constructor ([d1f21bc](https://github.com/propeller-heads/tycho-indexer/commit/d1f21bc18af60e309f289b9f652a031a9d7c9f47))

## [0.30.2](https://github.com/propeller-heads/tycho-indexer/compare/0.30.1...0.30.2) (2024-10-07)


### Bug Fixes

* also cache component requests for specified components ([ce0f559](https://github.com/propeller-heads/tycho-indexer/commit/ce0f55937dc4eda18d5c74df0a2f6aa50d253ee3))
* Also cache component requests for specified components ([#404](https://github.com/propeller-heads/tycho-indexer/issues/404)) ([ff49333](https://github.com/propeller-heads/tycho-indexer/commit/ff49333416299b5b2c58976236baab08d29cee0e))

## [0.30.1](https://github.com/propeller-heads/tycho-indexer/compare/0.30.0...0.30.1) (2024-10-07)


### Bug Fixes

* **tycho-indexer:** correctly `buffered_range` to the span ([761eb72](https://github.com/propeller-heads/tycho-indexer/commit/761eb722a048dc93817e0db6f323d7e7cf5c1de7))
* **tycho-indexer:** correctly `buffered_range` to the span ([#405](https://github.com/propeller-heads/tycho-indexer/issues/405)) ([9adfcf7](https://github.com/propeller-heads/tycho-indexer/commit/9adfcf71f11dd4790c0b557772d60544a88b0fdf))

## [0.30.0](https://github.com/propeller-heads/tycho-indexer/compare/0.29.1...0.30.0) (2024-10-07)


### Features

* **tycho-indexer:** add span for `get_block_range` ([40d3c30](https://github.com/propeller-heads/tycho-indexer/commit/40d3c30b07f52719a64b7906a670e680af9cc8a8))
* **tycho-indexer:** add span for `get_block_range` ([#403](https://github.com/propeller-heads/tycho-indexer/issues/403)) ([a3df5b4](https://github.com/propeller-heads/tycho-indexer/commit/a3df5b416623dc1329375cbe1e4d03c6e7250375))

## [0.29.1](https://github.com/propeller-heads/tycho-indexer/compare/0.29.0...0.29.1) (2024-10-07)


### Bug Fixes

* increase component cache capacity ([4c2c611](https://github.com/propeller-heads/tycho-indexer/commit/4c2c611cbe4176b0d8797ad57a6b19587c5e16d4))
* increase component cache capacity ([#402](https://github.com/propeller-heads/tycho-indexer/issues/402)) ([501afbc](https://github.com/propeller-heads/tycho-indexer/commit/501afbc9303ff9e06af7beb222a561b8c5d8a16c))

## [0.29.0](https://github.com/propeller-heads/tycho-indexer/compare/0.28.0...0.29.0) (2024-10-04)


### Features

* **rpc:** add events in delta buffer ([9047b7c](https://github.com/propeller-heads/tycho-indexer/commit/9047b7ce473478ee6cad50a584bcc0c96b972729))
* **rpc:** add events in delta buffer ([#398](https://github.com/propeller-heads/tycho-indexer/issues/398)) ([8bbe273](https://github.com/propeller-heads/tycho-indexer/commit/8bbe273697b6f760db645a7e3695b0eb55ca512b))

## [0.28.0](https://github.com/propeller-heads/tycho-indexer/compare/0.27.0...0.28.0) (2024-10-04)


### Features

* improve rpc spans ([#397](https://github.com/propeller-heads/tycho-indexer/issues/397)) ([296b71c](https://github.com/propeller-heads/tycho-indexer/commit/296b71c09f37222aed7b54756e7098c0af212099))
* **rpc:** Add pagination and protocol attributes to rpc spans. ([5119d44](https://github.com/propeller-heads/tycho-indexer/commit/5119d446417612684547d9bbc7d90378effca0f3))
* **rpc:** Improve cache tracing spans. ([9241119](https://github.com/propeller-heads/tycho-indexer/commit/9241119353bb4c6c50aa65d8088002a32fc75afd))

## [0.27.0](https://github.com/propeller-heads/tycho-indexer/compare/0.26.0...0.27.0) (2024-10-03)


### Features

* **rpc:** Implement per-key sharded locking in RpcCache ([ef68ca2](https://github.com/propeller-heads/tycho-indexer/commit/ef68ca2491e5fb7c1be58148b8b7e19bb092100b))
* **rpc:** Implement per-key sharded locking in RpcCache ([#396](https://github.com/propeller-heads/tycho-indexer/issues/396)) ([f0337bf](https://github.com/propeller-heads/tycho-indexer/commit/f0337bf2fb01aab478eb7f41c47c9d3f8718b8f6))

## [0.26.0](https://github.com/propeller-heads/tycho-indexer/compare/0.25.1...0.26.0) (2024-10-03)


### Features

* **client:** Ensure StateSynchronizer waits for initialization ([a378483](https://github.com/propeller-heads/tycho-indexer/commit/a378483a73b70d184f25e1093fe256ef0f383437))
* **client:** Ensure StateSynchronizer waits for initialization ([#393](https://github.com/propeller-heads/tycho-indexer/issues/393)) ([7852e43](https://github.com/propeller-heads/tycho-indexer/commit/7852e432f77a41dac6dc6dacba64e4bab9e68153))

## [0.25.1](https://github.com/propeller-heads/tycho-indexer/compare/0.25.0...0.25.1) (2024-10-03)


### Bug Fixes

* avoid concurrent requests for empty pages ([a881bba](https://github.com/propeller-heads/tycho-indexer/commit/a881bba3f780d86928d5b119acf9f973f2fb7513))
* avoid concurrent requests for empty pages ([#392](https://github.com/propeller-heads/tycho-indexer/issues/392)) ([681ae7e](https://github.com/propeller-heads/tycho-indexer/commit/681ae7e145403fc7e876d2216ff215f466ecd075))
* cache condition was reversed ([6f45a26](https://github.com/propeller-heads/tycho-indexer/commit/6f45a2639ca23c8f0447c8d263c02dde58e32f17))
* **client:** only apply concurrency once total is known ([82a65f1](https://github.com/propeller-heads/tycho-indexer/commit/82a65f13c5551ac6061fc38008c1c898e036789c))
* skip caching last page of components response ([7eff7bf](https://github.com/propeller-heads/tycho-indexer/commit/7eff7bfa91fc0229daaf86e158c82f2a7e9caddf))

## [0.25.0](https://github.com/propeller-heads/tycho-indexer/compare/0.24.1...0.25.0) (2024-10-03)


### Features

* **rpc:** add spans and event around the delta buffer and components query ([fe1a1f4](https://github.com/propeller-heads/tycho-indexer/commit/fe1a1f48e1a9d6ece1a540dc440847e71be5af54))
* **rpc:** add spans for cache, tokens and components requests ([e7112b0](https://github.com/propeller-heads/tycho-indexer/commit/e7112b0ebea8533b0ed9c3cc78741734e57a61e9))
* **rpc:** add spans for cache, tokens and components requests ([#394](https://github.com/propeller-heads/tycho-indexer/issues/394)) ([0c67a3d](https://github.com/propeller-heads/tycho-indexer/commit/0c67a3d329a19cb62953a31e9032d3da66bc2836))

## [0.24.1](https://github.com/propeller-heads/tycho-indexer/compare/0.24.0...0.24.1) (2024-10-02)


### Bug Fixes

* add order by to paginated queries ([b198f07](https://github.com/propeller-heads/tycho-indexer/commit/b198f07a3a05af4376c056b1925bbf80c38b63e6))
* add order by to paginated queries ([#391](https://github.com/propeller-heads/tycho-indexer/issues/391)) ([1db42b1](https://github.com/propeller-heads/tycho-indexer/commit/1db42b187daaee72d9a4be278b05270c523a6414))

## [0.24.0](https://github.com/propeller-heads/tycho-indexer/compare/0.23.1...0.24.0) (2024-10-02)


### Features

* Add component cache to rpc ([#390](https://github.com/propeller-heads/tycho-indexer/issues/390)) ([8dfc004](https://github.com/propeller-heads/tycho-indexer/commit/8dfc00430f4a8c0bb0cd4f152c640f91ef58b6b8))
* **rpc:** add component cache ([c7a1894](https://github.com/propeller-heads/tycho-indexer/commit/c7a189430df09aa1c8d517e0fe0a2468f0127cb9))


### Bug Fixes

* order components before pagination ([9eee0af](https://github.com/propeller-heads/tycho-indexer/commit/9eee0afd36706cae0c6a70679491d935664f6327))

## [0.23.1](https://github.com/propeller-heads/tycho-indexer/compare/0.23.0...0.23.1) (2024-10-02)


### Bug Fixes

* increase protocol component pagination page size ([2565c05](https://github.com/propeller-heads/tycho-indexer/commit/2565c051eb971aa697128c41a64a9e45913c1b13))
* increase protocol component pagination page size ([#389](https://github.com/propeller-heads/tycho-indexer/issues/389)) ([a90cad6](https://github.com/propeller-heads/tycho-indexer/commit/a90cad6998a357a259e115e4265b4759bc82699f))

## [0.23.0](https://github.com/propeller-heads/tycho-indexer/compare/0.22.5...0.23.0) (2024-10-02)


### Features

* **tycho-indexer:** make number of worker parametrable ([fc6e334](https://github.com/propeller-heads/tycho-indexer/commit/fc6e334b7b81d9e37076127038ff45c5fcb7518c))
* **tycho-indexer:** make number of worker parametrable ([#388](https://github.com/propeller-heads/tycho-indexer/issues/388)) ([f59397a](https://github.com/propeller-heads/tycho-indexer/commit/f59397a6ad0833ce67d2cc40e80a8746bad21b95))

## [0.22.5](https://github.com/propeller-heads/tycho-indexer/compare/0.22.4...0.22.5) (2024-10-01)


### Bug Fixes

* **otel:** create tracing subscriber inside the runtime ([65c3a02](https://github.com/propeller-heads/tycho-indexer/commit/65c3a02601b8b2cba53ecb8b70c905da2841f87a))
* Tokio runtime issue ([#387](https://github.com/propeller-heads/tycho-indexer/issues/387)) ([40ec9b2](https://github.com/propeller-heads/tycho-indexer/commit/40ec9b2ad29f7fe3f4ee98533fc5dac261b9d669))

## [0.22.4](https://github.com/propeller-heads/tycho-indexer/compare/0.22.3...0.22.4) (2024-10-01)

## [0.22.3](https://github.com/propeller-heads/tycho-indexer/compare/0.22.2...0.22.3) (2024-10-01)


### Bug Fixes

* **client:** populating python client error log bug ([#386](https://github.com/propeller-heads/tycho-indexer/issues/386)) ([87bcae5](https://github.com/propeller-heads/tycho-indexer/commit/87bcae5c37ef5c1d2a422ebbee53e64ed0d3d2e4))
* populating python client error log bug ([e6d9682](https://github.com/propeller-heads/tycho-indexer/commit/e6d9682704bae29e04d4dc4bac356866a4e42d1d))

## [0.22.2](https://github.com/propeller-heads/tycho-indexer/compare/0.22.1...0.22.2) (2024-10-01)


### Bug Fixes

* **client:** improve python client stream error logging ([#385](https://github.com/propeller-heads/tycho-indexer/issues/385)) ([5a243de](https://github.com/propeller-heads/tycho-indexer/commit/5a243dec32f9fda31cdb3cc3cf6d97e12897d63e))
* **client:** make python client error logs more readable ([baa1fa2](https://github.com/propeller-heads/tycho-indexer/commit/baa1fa20175d6a8b53b64aeec75e71c107d7889a))

## [0.22.1](https://github.com/propeller-heads/tycho-indexer/compare/0.22.0...0.22.1) (2024-09-30)


### Bug Fixes

* **client:** use new tokens endpoint ([02fb389](https://github.com/propeller-heads/tycho-indexer/commit/02fb389a648e46eb26199d2108c844934a6c9271))
* **client:** use new tokens endpoint ([#384](https://github.com/propeller-heads/tycho-indexer/issues/384)) ([5d568cd](https://github.com/propeller-heads/tycho-indexer/commit/5d568cd8bd55cac7fa787c0f3c8f68db09400d07))

## [0.22.0](https://github.com/propeller-heads/tycho-indexer/compare/0.21.0...0.22.0) (2024-09-30)


### Features

* **cache:** add tracing spans for every read methods ([be40f4c](https://github.com/propeller-heads/tycho-indexer/commit/be40f4cc1d2c5614d5ecd0a59ee4617edbfec894))
* **cache:** add tracing spans for every write methods on the 'CachedGateway' ([88ac98e](https://github.com/propeller-heads/tycho-indexer/commit/88ac98e61e895a6ac0c3fd3e566cb672c0761e87))
* **extractor:** improve database commits ([4a431df](https://github.com/propeller-heads/tycho-indexer/commit/4a431dfe3e88a3e642cf76455bc3e974dafa5cdd))
* **indexing:** Improve database commits logic ([#380](https://github.com/propeller-heads/tycho-indexer/issues/380)) ([55d40b9](https://github.com/propeller-heads/tycho-indexer/commit/55d40b9df1e315e77b4ea44647ba550412fb4582))

## [0.21.0](https://github.com/propeller-heads/tycho-indexer/compare/0.20.0...0.21.0) (2024-09-30)


### Features

* add method to get protocol components paginated ([7ce3cbe](https://github.com/propeller-heads/tycho-indexer/commit/7ce3cbe56305de3b821cf9b615718182997b3fc3))
* limit the page size for paginated endpoints ([26e8767](https://github.com/propeller-heads/tycho-indexer/commit/26e876767292a8d2751dfd651ff6f018d4c3fec5))
* more fixes ([29f1117](https://github.com/propeller-heads/tycho-indexer/commit/29f1117cb392b6b3cb113d0dd240ac0708828913))
* Return total count to pagination responses, get_contract_state ([d780212](https://github.com/propeller-heads/tycho-indexer/commit/d780212739025d6cda52b55fda82d9e04332857e))
* Return total count to pagination responses, get_protocol_components ([8115c9b](https://github.com/propeller-heads/tycho-indexer/commit/8115c9b41e7ff0e38c568cecb6ddeb5adcc1da1b))
* Return total count to pagination responses, get_protocol_state ([cfafb70](https://github.com/propeller-heads/tycho-indexer/commit/cfafb70c2ce38da01203c5f4a90d62c4815e2413))
* Return total count to pagination responses, get_tokens ([69ab6f7](https://github.com/propeller-heads/tycho-indexer/commit/69ab6f758f5be67c4f0007230ce43bbb5c2cf242))
* **rpc:** add pagination to all rpc endpoints ([39107f3](https://github.com/propeller-heads/tycho-indexer/commit/39107f36ffbd0c47609cb72977a67c3e68acf813))
* **rpc:** add pagination to all rpc endpoints ([#345](https://github.com/propeller-heads/tycho-indexer/issues/345)) ([f945d75](https://github.com/propeller-heads/tycho-indexer/commit/f945d753ed6da04a1b643e517db4949b981a9550))
* use pagination on rpc sync ([fd10192](https://github.com/propeller-heads/tycho-indexer/commit/fd1019207ab391c50f678afc1aefd35c2f2d269a))


### Bug Fixes

* bug with page and page_size swapped ([0aa2afd](https://github.com/propeller-heads/tycho-indexer/commit/0aa2afdd6e8079ee87422529d7c563d7a3891f87))
* correctly handle buffered components in pagination ([9f7bdbc](https://github.com/propeller-heads/tycho-indexer/commit/9f7bdbc01350627aebf0e5d2fdf49d856929c51f))
* correctly handle buffered contract states in pagination ([57209aa](https://github.com/propeller-heads/tycho-indexer/commit/57209aa9250790e6e126ff4c3a17be946dbfdb91))
* correctly handle buffered protocol states in pagination ([6afcc63](https://github.com/propeller-heads/tycho-indexer/commit/6afcc63bfd5c7779de8aa83787b80c3fe748f8a1))
* correctly pass state request ids chunk ([d5282cb](https://github.com/propeller-heads/tycho-indexer/commit/d5282cb9575c202b7353a63f20436c26bb01012c))
* fix pagination for contract_state ([22c8497](https://github.com/propeller-heads/tycho-indexer/commit/22c8497a0e9d1266102997f3bb44f617ac389977))
* fix pagination for contract_state by chain ([3e543e4](https://github.com/propeller-heads/tycho-indexer/commit/3e543e4fc99d1bb3518eee63e6e44a8a9e5d7639))
* fix pagination for fetching ProtocolState, add tests ([0ba95d9](https://github.com/propeller-heads/tycho-indexer/commit/0ba95d9bbbada13db9ccde5617e47383ab8f90a4))
* paginate contract_state using chunked ids ([87e702e](https://github.com/propeller-heads/tycho-indexer/commit/87e702e3ebcaff14633772ec210c9c276ebe6989))
* post rebase fixes, use Bytes instead of contractId ([ae57952](https://github.com/propeller-heads/tycho-indexer/commit/ae57952f6409923001222469eecf536617df4aef))
* rebased contract struct name change ([d04a519](https://github.com/propeller-heads/tycho-indexer/commit/d04a5192354dd5e14754bbaa2ed96bcc16e655a3))
* remove unnecessary filters ([c94be3f](https://github.com/propeller-heads/tycho-indexer/commit/c94be3fc650ce7e104b4d7221eabcbd588fac940))
* remove unnecessary uniqueness constraints ([7187f70](https://github.com/propeller-heads/tycho-indexer/commit/7187f70c8f42a09f178ef6b6bc91c543d9252661))
* undo formatting errors and typos ([dc68a61](https://github.com/propeller-heads/tycho-indexer/commit/dc68a6103e31eb3451a375f526f76bda531679b3))
* use total from pagination response to end pagination looping ([c763f96](https://github.com/propeller-heads/tycho-indexer/commit/c763f96c9cb599844178e3900b2954b84c4c1307))

## [0.20.0](https://github.com/propeller-heads/tycho-indexer/compare/0.19.0...0.20.0) (2024-09-26)


### Features

* **rpc:** Add a cache for contract storage. ([8e9c6d3](https://github.com/propeller-heads/tycho-indexer/commit/8e9c6d3c2c6a2ed5f3d54e572b93979b63e14817))
* **rpc:** Add a cache for protocol state. ([e020b08](https://github.com/propeller-heads/tycho-indexer/commit/e020b081f6102f97c40e3efea938af7e2aca81c5))
* **rpc:** Generalize RPC caching strategy. ([e4e4226](https://github.com/propeller-heads/tycho-indexer/commit/e4e4226b44a5c9dda881a4627831e4c10391f18c))
* **rpc:** Protocol state and contract storage rpc caching ([#378](https://github.com/propeller-heads/tycho-indexer/issues/378)) ([9cccd5d](https://github.com/propeller-heads/tycho-indexer/commit/9cccd5d0abf19d53d74ea07ad0ba6051f53a1d3c))

## [0.19.0](https://github.com/propeller-heads/tycho-indexer/compare/0.18.4...0.19.0) (2024-09-26)


### Features

* **tycho-client-py:** add no-tls flag to `TychoStream` ([68a184e](https://github.com/propeller-heads/tycho-indexer/commit/68a184e4f03654692444a93fa72bc22fed4757d8))
* **tycho-client:** add `no-tls` flag to allow using unsecured transports ([2f56780](https://github.com/propeller-heads/tycho-indexer/commit/2f5678025418ee0066d079d531b790d0ea1075d0))
* **tycho-client:** add `user-agent` to websocket connection requests ([008ab20](https://github.com/propeller-heads/tycho-indexer/commit/008ab20676b5021c5257988d076db547ffb9da5f))
* **tycho-client:** add auth key and support for https ([#379](https://github.com/propeller-heads/tycho-indexer/issues/379)) ([c37c9ad](https://github.com/propeller-heads/tycho-indexer/commit/c37c9adc21c81ee241cd1affe0e7e3425272f485))
* **tycho-client:** add Auth to websocket client ([e2e6ade](https://github.com/propeller-heads/tycho-indexer/commit/e2e6adefcb3e926111f3e0ab3fc75f1f603a7a5f))
* **tycho-client:** enable HTTPS and add auth key ([bbd0eee](https://github.com/propeller-heads/tycho-indexer/commit/bbd0eee1af932ba84e913f5e173e08a3f43010c6))
* **tycho-client:** get `auth-key` from env or cli ([37d02a0](https://github.com/propeller-heads/tycho-indexer/commit/37d02a0ce085eea1b32d7abc84800bdf0143937d))

## [0.18.4](https://github.com/propeller-heads/tycho-indexer/compare/0.18.3...0.18.4) (2024-09-26)


### Bug Fixes

* fix delete protocol script bug ([450e6c0](https://github.com/propeller-heads/tycho-indexer/commit/450e6c048337e40c65f40ef2eee0d91426f3611d))
* remove deleted attributes from default table ([aab9a76](https://github.com/propeller-heads/tycho-indexer/commit/aab9a76ecdd3d87379e5caff80ae587aa0dd9d53))
* Remove deleted attributes from default table ([#374](https://github.com/propeller-heads/tycho-indexer/issues/374)) ([a6b15b6](https://github.com/propeller-heads/tycho-indexer/commit/a6b15b63ca7e851300dde9a382ce66278c271ebc))
* skip deleted attributes delete query if no attr are deleted ([0e7bb6c](https://github.com/propeller-heads/tycho-indexer/commit/0e7bb6cb5c6bbf4d1bd913e9848f81c8034c90ee))

## [0.18.3](https://github.com/propeller-heads/tycho-indexer/compare/0.18.2...0.18.3) (2024-09-23)


### Bug Fixes

* add chain awareness to extraction state block migration ([ef92989](https://github.com/propeller-heads/tycho-indexer/commit/ef92989ee682003a6add6900a397f11cb0e7a9da))
* add chain awareness to extraction state block migration ([#361](https://github.com/propeller-heads/tycho-indexer/issues/361)) ([7a509e1](https://github.com/propeller-heads/tycho-indexer/commit/7a509e10a5d708141d801c65b4c608b0b7a94f40))

## [0.18.2](https://github.com/propeller-heads/tycho-indexer/compare/0.18.1...0.18.2) (2024-09-23)

## [0.18.1](https://github.com/propeller-heads/tycho-indexer/compare/0.18.0...0.18.1) (2024-09-20)

## [0.18.0](https://github.com/propeller-heads/tycho-indexer/compare/0.17.5...0.18.0) (2024-09-19)


### Features

* automate removal of orphaned transactions ([d0939a5](https://github.com/propeller-heads/tycho-indexer/commit/d0939a59bf2b1e05fe48ddec0d0a2af73980f79d))
* Automate removal of orphaned transactions from the DB ([#349](https://github.com/propeller-heads/tycho-indexer/issues/349)) ([898460d](https://github.com/propeller-heads/tycho-indexer/commit/898460dfaf10d40f2f1c714d7deec6ca9fc73ae5))


### Bug Fixes

* delete transactions in batches ([fd128fd](https://github.com/propeller-heads/tycho-indexer/commit/fd128fd2a8bd600a7ae21ca9f0842d0ac38125f9))
* improve transaction clean up script to minimise db locks ([fffe9cc](https://github.com/propeller-heads/tycho-indexer/commit/fffe9cc7d085a1f9633806ebe1664eb3d122600a))
* skip batching on search phase ([ceb5376](https://github.com/propeller-heads/tycho-indexer/commit/ceb5376ed4da853ae80f00410e7c442f59a1cd4d))
* speed up deletions with indexes ([ebea183](https://github.com/propeller-heads/tycho-indexer/commit/ebea1837a051bf36ac2252d6ecaadbc28beb0c23))

## [0.17.5](https://github.com/propeller-heads/tycho-indexer/compare/0.17.4...0.17.5) (2024-09-19)


### Bug Fixes

* fetch contracts from deltas buffer if not in db yet ([1321cbd](https://github.com/propeller-heads/tycho-indexer/commit/1321cbd0da60b732043bb570050d59d164a135d0))
* fetch contracts from deltas buffer if not in db yet ([#370](https://github.com/propeller-heads/tycho-indexer/issues/370)) ([b12538d](https://github.com/propeller-heads/tycho-indexer/commit/b12538d62f912641b81ee006662cdbbde6a7a0c3))
* rebase and fix subsequent changes ([6a2b3e3](https://github.com/propeller-heads/tycho-indexer/commit/6a2b3e32718af7f960d3d4388a519cd00c1ddd9e))

## [0.17.4](https://github.com/propeller-heads/tycho-indexer/compare/0.17.3...0.17.4) (2024-09-19)


### Bug Fixes

* adapt tycho-client-py to work with `Bytes` ([562e45a](https://github.com/propeller-heads/tycho-indexer/commit/562e45ac9d9b13aad358a3fc603b23fc9b42dc41))
* release config wrong crate name ([a024672](https://github.com/propeller-heads/tycho-indexer/commit/a024672489f6944349deba0b3a574135ae3223fd))
* release config wrong crate name ([#371](https://github.com/propeller-heads/tycho-indexer/issues/371)) ([452f88a](https://github.com/propeller-heads/tycho-indexer/commit/452f88a4637a0af7a15199bfe6339efc66d29dae))
* rename tycho analyzer in release config ([0a2a168](https://github.com/propeller-heads/tycho-indexer/commit/0a2a1683d5fdb250b0483a4f0427898fa10ce33b))

## [0.17.3](https://github.com/propeller-heads/tycho-indexer/compare/0.17.2...0.17.3) (2024-09-17)


### Bug Fixes

* protocol system delete script ([#365](https://github.com/propeller-heads/tycho-indexer/issues/365)) ([e3c3313](https://github.com/propeller-heads/tycho-indexer/commit/e3c3313afd76387c274fe39209ea6b6c0c978c1c))
* skip deleting accounts also linked to tokens used by other systems ([baefd07](https://github.com/propeller-heads/tycho-indexer/commit/baefd0713aeee1d45fa8edd0ee6c4b0b51c81c18))

## [0.17.2](https://github.com/propeller-heads/tycho-indexer/compare/0.17.1...0.17.2) (2024-09-16)

## [0.17.1](https://github.com/propeller-heads/tycho-indexer/compare/0.17.0...0.17.1) (2024-09-13)

## [0.17.0](https://github.com/propeller-heads/tycho-indexer/compare/0.16.4...0.17.0) (2024-09-11)


### Features

* expose `items()` directly on `TokenBalances` ([e5eb17e](https://github.com/propeller-heads/tycho-indexer/commit/e5eb17ec6b3c704574c07b97562d953942ff286f))

## [0.16.4](https://github.com/propeller-heads/tycho-indexer/compare/0.16.3...0.16.4) (2024-09-06)

## [0.16.3](https://github.com/propeller-heads/tycho-indexer/compare/0.16.2...0.16.3) (2024-09-06)


### Bug Fixes

* **rpc:** fi handling of default version ts ([9d60af2](https://github.com/propeller-heads/tycho-indexer/commit/9d60af2e3902a9817b5ad9cac91567a788ec9e24))
* **rpc:** Fix handling of default version ts ([#352](https://github.com/propeller-heads/tycho-indexer/issues/352)) ([2820a42](https://github.com/propeller-heads/tycho-indexer/commit/2820a42c8dd33f6d4d62816ceafad605ff493f8f))

## [0.16.2](https://github.com/propeller-heads/tycho-indexer/compare/0.16.1...0.16.2) (2024-09-06)


### Bug Fixes

* Improve protocol system deletion script ([#358](https://github.com/propeller-heads/tycho-indexer/issues/358)) ([6f20892](https://github.com/propeller-heads/tycho-indexer/commit/6f2089251a054d563785817adb7c46dbb8e5e82a))
* remove unnecessary queries from deletion script ([9c6f7a4](https://github.com/propeller-heads/tycho-indexer/commit/9c6f7a453879d5add16b5e00a8796fab590f4d95))

## [0.16.1](https://github.com/propeller-heads/tycho-indexer/compare/0.16.0...0.16.1) (2024-09-05)


### Bug Fixes

* Delete protocol system script to delete tokens as necessary ([#356](https://github.com/propeller-heads/tycho-indexer/issues/356)) ([3e1138b](https://github.com/propeller-heads/tycho-indexer/commit/3e1138ba25d5d8b6cb10c7b43c2cf99d0a9ee1df))
* delete token's account entries too ([0862e39](https://github.com/propeller-heads/tycho-indexer/commit/0862e39ca4165c3053f18d0b21a79c85e1789a3e))
* delete tokens that belong solely to the protocol system ([2289173](https://github.com/propeller-heads/tycho-indexer/commit/2289173bbe93f7bc7116647b5089b1f4bf617d24))
* remove unnecessary count check ([9b40290](https://github.com/propeller-heads/tycho-indexer/commit/9b40290f28d6dd3db322d3ce8319c1ed58d3d846))

## [0.16.0](https://github.com/propeller-heads/tycho-indexer/compare/0.15.2...0.16.0) (2024-09-04)


### Features

* Create remove protocol script ([#311](https://github.com/propeller-heads/tycho-indexer/issues/311)) ([b6b818b](https://github.com/propeller-heads/tycho-indexer/commit/b6b818b3809b05f54a2017f241ae45872b688ce4))
* **db:** add cascade deletes to protocol_system related tables ([f8326e2](https://github.com/propeller-heads/tycho-indexer/commit/f8326e27aab5a1b88fd85f4cc3aece5b12ba4271))
* **db:** add script to delete protocol system from db ([07ffa77](https://github.com/propeller-heads/tycho-indexer/commit/07ffa779c4d4f10fdb1625ecaedeaf298d3c8afa))
* skip deleting shared accounts ([37b17d2](https://github.com/propeller-heads/tycho-indexer/commit/37b17d2c19337b4bae2e05cc1e7aefa0d17ed48c))


### Bug Fixes

* delete substreams cursor too ([be9ebfa](https://github.com/propeller-heads/tycho-indexer/commit/be9ebfa5f0fee568abe089af878d276f3a5de542))
* typo in name of sushiswap configs ([3489aab](https://github.com/propeller-heads/tycho-indexer/commit/3489aab1374a8ca925a737c62d2f45da55899005))
* update protocol delete script to be more configurable ([a76e5db](https://github.com/propeller-heads/tycho-indexer/commit/a76e5db51f7b102c7e29a25fbf36af4633e9d68b))

## [0.15.2](https://github.com/propeller-heads/tycho-indexer/compare/0.15.1...0.15.2) (2024-09-04)


### Bug Fixes

* **tycho-client-py:** backward compatibility of `ContractStateParams` ([c5373a1](https://github.com/propeller-heads/tycho-indexer/commit/c5373a1cfb56a7ef8a9421424410e84a74809d46))
* **tycho-client-py:** backward compatibility of `ContractStateParams` ([#354](https://github.com/propeller-heads/tycho-indexer/issues/354)) ([81f0afc](https://github.com/propeller-heads/tycho-indexer/commit/81f0afcc0e898c7d156c53ebc91cffb2fa745290))

## [0.15.1](https://github.com/propeller-heads/tycho-indexer/compare/0.15.0...0.15.1) (2024-09-03)

## [0.15.0](https://github.com/propeller-heads/tycho-indexer/compare/0.14.0...0.15.0) (2024-09-02)


### Features

* Add block_id column to extraction_state table ([78514f5](https://github.com/propeller-heads/tycho-indexer/commit/78514f58607f851f7e29b0f4085f054189f07072))
* Add block_id column to extraction_state table ([#287](https://github.com/propeller-heads/tycho-indexer/issues/287)) ([ea7434a](https://github.com/propeller-heads/tycho-indexer/commit/ea7434a8cdf727654c8c03658f5552a2ac71cd63))
* add block_id to extraction_state db table ([e0c4f35](https://github.com/propeller-heads/tycho-indexer/commit/e0c4f350f1e0334f37f928d5eb09494223283ad1))


### Bug Fixes

* remove Block from get_state return ([563de75](https://github.com/propeller-heads/tycho-indexer/commit/563de758ce44e1a3e5e60cd63586a65e0a73e699))

## [0.14.0](https://github.com/propeller-heads/tycho-indexer/compare/0.13.0...0.14.0) (2024-09-02)


### Features

* Remove chain from contract id param ([#346](https://github.com/propeller-heads/tycho-indexer/issues/346)) ([3bb61a4](https://github.com/propeller-heads/tycho-indexer/commit/3bb61a49f695dad6e010e831a8e38a2e4d8defe9))
* **rpc:** remove chain from contract id param ([8092a1e](https://github.com/propeller-heads/tycho-indexer/commit/8092a1ef6e53edb3262bdd6d307c0efe78844c14))

## [0.13.0](https://github.com/propeller-heads/tycho-indexer/compare/0.12.0...0.13.0) (2024-08-30)


### Features

* add autodeletion to partition tables ([6302ae8](https://github.com/propeller-heads/tycho-indexer/commit/6302ae8c68368ca1af99c1aab939adfd993b24a7))
* Add autodeletion to partition tables ([#347](https://github.com/propeller-heads/tycho-indexer/issues/347)) ([e482522](https://github.com/propeller-heads/tycho-indexer/commit/e482522cda1ca7df8733c6a7bc41f486ca0c403c))

## [0.12.0](https://github.com/propeller-heads/tycho-indexer/compare/0.11.1...0.12.0) (2024-08-29)


### Features

* Move rpc endpoint params to request body ([#344](https://github.com/propeller-heads/tycho-indexer/issues/344)) ([c6ff178](https://github.com/propeller-heads/tycho-indexer/commit/c6ff17817b330957eff8250bc22e9fb6faff9f92))
* move rpc endpoints url params to request body ([4ad2a90](https://github.com/propeller-heads/tycho-indexer/commit/4ad2a908202e1411958770b739c09510a854cffb))
* **tycho-client-py:** update rpc client to use new endpoints ([f934269](https://github.com/propeller-heads/tycho-indexer/commit/f934269727f8521b8113994ef171878ba64de3f4))
* **tycho-client:** update rpc to use new endpoints ([6e79ed1](https://github.com/propeller-heads/tycho-indexer/commit/6e79ed113fb86b8d2064092fdd75e9728dd84fe8))

## [0.11.1](https://github.com/propeller-heads/tycho-indexer/compare/0.11.0...0.11.1) (2024-08-27)


### Bug Fixes

* **dto:** Use capitalize enum values. ([0707bde](https://github.com/propeller-heads/tycho-indexer/commit/0707bde431ea4da6b1ca5e76677e8e958e13abea))
* **dto:** Use capitalize enum values. ([#339](https://github.com/propeller-heads/tycho-indexer/issues/339)) ([1989d0c](https://github.com/propeller-heads/tycho-indexer/commit/1989d0c960b01cd2391e1364dc571922b0728d27))

## [0.11.0](https://github.com/propeller-heads/tycho-indexer/compare/0.10.0...0.11.0) (2024-08-26)


### Features

* add non-SIP protected binary directory option ([b4d3d69](https://github.com/propeller-heads/tycho-indexer/commit/b4d3d694e0c9c6601ab04dcd74da0aa75383f818))


### Bug Fixes

* support range tvl threshold on client stream creation ([fbbd8cf](https://github.com/propeller-heads/tycho-indexer/commit/fbbd8cf9404e74002f87ea80af9bba83d26e1dd4))
* **tycho-client:** remove hardcoded versioning on cli ([5a721f4](https://github.com/propeller-heads/tycho-indexer/commit/5a721f44c423330c18ba17874f2434b956c77a7b))
* update contract request body to include protocol_system ([b2858e9](https://github.com/propeller-heads/tycho-indexer/commit/b2858e9c61f66017fd6feb3f396758216eea94f9))
* Update python client ([#338](https://github.com/propeller-heads/tycho-indexer/issues/338)) ([0b3e59d](https://github.com/propeller-heads/tycho-indexer/commit/0b3e59dfcb967eb65e92fbeeb7cba64b701e5c61))

## [0.10.0](https://github.com/propeller-heads/tycho-indexer/compare/0.9.1...0.10.0) (2024-08-19)


### Features

* **tycho-client:** Add tvl range as a component filter ([6a197b7](https://github.com/propeller-heads/tycho-indexer/commit/6a197b745aaf7219f4b25fb3409dbcca704e70f1))
* **tycho-client:** Add tvl range as a component filter ([#328](https://github.com/propeller-heads/tycho-indexer/issues/328)) ([a33fb5c](https://github.com/propeller-heads/tycho-indexer/commit/a33fb5c518977add7f3ade77125cf408fe930c0f))
* **tycho-client:** update cli to accept min tvl range input ([78873c9](https://github.com/propeller-heads/tycho-indexer/commit/78873c9dedd185a9feae8198b4e3312d74709e82))

## [0.9.1](https://github.com/propeller-heads/tycho-indexer/compare/0.9.0...0.9.1) (2024-08-16)


### Bug Fixes

* deserialise WebSocketMessage workaround ([8021493](https://github.com/propeller-heads/tycho-indexer/commit/80214933c76d228a67ab4420df0642bd2f7821a4))
* improve deserialisation error messages ([d9e56b1](https://github.com/propeller-heads/tycho-indexer/commit/d9e56b1cbef1bb874fa401f1df6d40a10028e690))
* WebSocketMessage deserialisation bug ([#327](https://github.com/propeller-heads/tycho-indexer/issues/327)) ([6dfebb0](https://github.com/propeller-heads/tycho-indexer/commit/6dfebb0e5718979023cb2bb8890566cc740647f1))

## [0.9.0](https://github.com/propeller-heads/tycho-indexer/compare/0.8.3...0.9.0) (2024-08-15)


### Features

* **rpc:** make serde error if unknown field in bodies ([2aaaf0e](https://github.com/propeller-heads/tycho-indexer/commit/2aaaf0edbc814d26a8a89c965c2d3800e82dc0c9))

## [0.8.3](https://github.com/propeller-heads/tycho-indexer/compare/0.8.2...0.8.3) (2024-08-15)


### Bug Fixes

* **client-py:** fix hexbytes decoding and remove camelCase aliases ([4a0432e](https://github.com/propeller-heads/tycho-indexer/commit/4a0432e4446c6b0595168d0c99663f894d490694))
* **client-py:** fix hexbytes encoding and remove camelCase aliases ([#322](https://github.com/propeller-heads/tycho-indexer/issues/322)) ([10272a4](https://github.com/propeller-heads/tycho-indexer/commit/10272a4a2d35ece95713bf983efd5978a7587ca4))

## [0.8.2](https://github.com/propeller-heads/tycho-indexer/compare/0.8.1...0.8.2) (2024-08-14)


### Bug Fixes

* skip buggy clippy warning ([feeb6a1](https://github.com/propeller-heads/tycho-indexer/commit/feeb6a11692d6fabd171cff8cc0bd9be46ad4461))
* specify extractor on rpc requests ([98d57d2](https://github.com/propeller-heads/tycho-indexer/commit/98d57d281c32edcf0790e1d33fadcca0ca13a613))
* Specify extractor on rpc requests ([#323](https://github.com/propeller-heads/tycho-indexer/issues/323)) ([a45df90](https://github.com/propeller-heads/tycho-indexer/commit/a45df90fe5010a965404e368febca4dc414fe0f0))

## [0.8.1](https://github.com/propeller-heads/tycho-indexer/compare/0.8.0...0.8.1) (2024-08-09)


### Bug Fixes

* Hanging client on max connection attempts reached ([#317](https://github.com/propeller-heads/tycho-indexer/issues/317)) ([f9ca57a](https://github.com/propeller-heads/tycho-indexer/commit/f9ca57a1ad9af8af3d5b8e136abc5ea85641ef16))
* hanging client when max connection attempts reached ([feddb47](https://github.com/propeller-heads/tycho-indexer/commit/feddb4725143bde9cb0c99a8b7ca9c4d60ec741f))
* propagate max connection attempts error correctly ([6f7f35f](https://github.com/propeller-heads/tycho-indexer/commit/6f7f35fa9d56a8efe2ed2538b7f02543a5300b4a))
* **tycho-client:** reconnection error handling ([4829f97](https://github.com/propeller-heads/tycho-indexer/commit/4829f976e092da5ef0fdb96e353fb6157557f825))

## [0.8.0](https://github.com/propeller-heads/tycho-indexer/compare/0.7.5...0.8.0) (2024-08-09)


### Features

* change workflow behaviour ([61f7517](https://github.com/propeller-heads/tycho-indexer/commit/61f7517b64cb62468160a88eb485c2a91bceef49))
* change workflow behaviour ([#316](https://github.com/propeller-heads/tycho-indexer/issues/316)) ([3ca195b](https://github.com/propeller-heads/tycho-indexer/commit/3ca195b9f1a7ce76f857e3b7ad76d39d2a374a60))

## [0.7.5](https://github.com/propeller-heads/tycho-indexer/compare/0.7.4...0.7.5) (2024-08-07)


### chore

* black format code ([7dcb55a](https://github.com/propeller-heads/tycho-indexer/commit/7dcb55af3eea7c807e3c9491bd9d0574533ff8df))
* Remove unneeded new method and outdated comment ([d402acb](https://github.com/propeller-heads/tycho-indexer/commit/d402acb6c2e52f537f27b82d8b6dfd8449627a4a))

### fix

* Add missing requests dependency ([d64764c](https://github.com/propeller-heads/tycho-indexer/commit/d64764ca07cadc8f312c6d1c26f00da367d06447))
* Add property aliases to ResponseAccount. ([298c688](https://github.com/propeller-heads/tycho-indexer/commit/298c688fd8acca21da8c3cf45be953fbf1153b8e))

## [0.7.4](https://github.com/propeller-heads/tycho-indexer/compare/0.7.3...0.7.4) (2024-08-07)


### fix

* fix usv2 substreams merge bug ([88ce6c6](https://github.com/propeller-heads/tycho-indexer/commit/88ce6c6f7a440681113e442342e877cb6091656d))

## [0.7.3](https://github.com/propeller-heads/tycho-indexer/compare/0.7.2...0.7.3) (2024-08-06)


### chore

* Add trace logging for tokens queries ([01a5bbc](https://github.com/propeller-heads/tycho-indexer/commit/01a5bbcca61d8dde3620790ab11529e635b07cce))

### fix

* add defaults for initialized_accounts configs ([2becb5e](https://github.com/propeller-heads/tycho-indexer/commit/2becb5ea60a24f51fee9a49ce5b2b1b2edd213f9))
* changed tag format ([764d9e6](https://github.com/propeller-heads/tycho-indexer/commit/764d9e6bb33e623780f58c4be4628ba6985e0d58))
* ci-cd-templates path ([1c21f79](https://github.com/propeller-heads/tycho-indexer/commit/1c21f793bfabfdd233efa1c58af6cf0c686d2a8e))
* clean up defaults and spkg name ([eac825c](https://github.com/propeller-heads/tycho-indexer/commit/eac825c2d5d29586d53ba773c8f3695504a4298b))
* dockerfile restore quotes ([1d73485](https://github.com/propeller-heads/tycho-indexer/commit/1d73485f97b4dbe7dba188b8bd1b772b3107a01d))
* revert sushiswap config change ([b10921e](https://github.com/propeller-heads/tycho-indexer/commit/b10921e7510b229990c767d10795041a138e7a9f))

### update

* Cargo.lock ([9b129ef](https://github.com/propeller-heads/tycho-indexer/commit/9b129efa09bcd1956b56fa4c2ad1724d3a1dda12))
