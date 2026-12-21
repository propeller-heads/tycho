pragma solidity ^0.8.26;

// Eden Network's view quoters for Uniswap V3 pools, the `uniswapV3StaticQuoter` every fallback
// router takes. `scripts/deploy-fallback-router.js` deploys with the same addresses.
address constant ETHEREUM_STATIC_QUOTER =
    0xc80f61d1bdAbD8f5285117e1558fDDf8C64870FE;
address constant BASE_STATIC_QUOTER =
    0x28aF629a9F3ECE3c8D9F0b7cCf6349708CeC8cFb;
address constant POLYGON_STATIC_QUOTER =
    0x7637Aaeb5BD58269B782726680d83f72C651aE74;
