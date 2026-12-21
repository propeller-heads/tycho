pragma solidity ^0.8.26;

import {IPoolManager} from "@uniswap/v4-core/src/interfaces/IPoolManager.sol";
import {IUniswapV3StaticQuoter} from "@interfaces/IUniswapV3StaticQuoter.sol";
import {HanjiFallbackRouter} from "@src/fallback/HanjiFallbackRouter.sol";
import {
    ExecutorDeployment,
    ExecutorDeployments,
    executorAddress
} from "../ExecutorDeployment.sol";
import {BASE_WETH} from "../Constants.sol";
import {BASE_POOL_MANAGER} from "./UniswapV4.sol";
import {BASE_STATIC_QUOTER} from "./TychoFallbackRouter.sol";

string constant HANJI_FALLBACK_PROTOCOL_SYSTEM = "fallback:pamm:hanji";

/// Deploys the router on Base, the chain the Hanji fallback tests fork, as
/// `deploy-fallback-router.js` deploys it.
function deployHanjiFallbackRouter(address weth) returns (HanjiFallbackRouter) {
    return new HanjiFallbackRouter(
        IPoolManager(BASE_POOL_MANAGER),
        address(0),
        IUniswapV3StaticQuoter(BASE_STATIC_QUOTER),
        weth
    );
}

abstract contract HanjiFallbackDeployment is ExecutorDeployments {
    address internal immutable _hanjiFallbackExecutor =
        executorAddress(HANJI_FALLBACK_PROTOCOL_SYSTEM);
    HanjiFallbackRouter internal _hanjiFallbackRouter;

    constructor() {
        _deploymentHooks.push(_hanjiFallbackDeployment);
    }

    function _hanjiFallbackDeployment()
        private
        returns (ExecutorDeployment memory)
    {
        _hanjiFallbackRouter = deployHanjiFallbackRouter(BASE_WETH);
        return ExecutorDeployment(
            HANJI_FALLBACK_PROTOCOL_SYSTEM,
            "HanjiFallbackExecutor",
            abi.encode(address(_hanjiFallbackRouter))
        );
    }
}
