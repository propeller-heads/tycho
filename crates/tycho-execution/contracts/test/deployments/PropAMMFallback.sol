pragma solidity ^0.8.26;

import {IPoolManager} from "@uniswap/v4-core/src/interfaces/IPoolManager.sol";
import {IPropAMMRouter} from "@interfaces/IPropAMMRouter.sol";
import {IUniswapV3StaticQuoter} from "@interfaces/IUniswapV3StaticQuoter.sol";
import {PropAMMFallbackRouter} from "@src/fallback/PropAMMFallbackRouter.sol";
import {
    ExecutorDeployment,
    ExecutorDeployments,
    executorAddress
} from "../ExecutorDeployment.sol";
import {FLUIDV1_LIQUIDITY} from "./FluidV1.sol";
import {ETHEREUM_STATIC_QUOTER} from "./TychoFallbackRouter.sol";
import {ETHEREUM_POOL_MANAGER} from "./UniswapV4.sol";

string constant PROP_AMM_FALLBACK_PROTOCOL_SYSTEM = "fallback";

abstract contract PropAMMFallbackDeployment is ExecutorDeployments {
    address internal immutable _propAMMFallbackExecutor =
        executorAddress(PROP_AMM_FALLBACK_PROTOCOL_SYSTEM);
    PropAMMFallbackRouter internal _propAMMFallbackRouter;

    constructor() {
        _deploymentHooks.push(_propAMMFallbackDeployment);
    }

    function _propAMMFallbackDeployment()
        private
        returns (ExecutorDeployment memory)
    {
        _propAMMFallbackRouter = new PropAMMFallbackRouter(
            IPoolManager(ETHEREUM_POOL_MANAGER),
            FLUIDV1_LIQUIDITY,
            IUniswapV3StaticQuoter(ETHEREUM_STATIC_QUOTER),
            IPropAMMRouter(address(0))
        );
        return ExecutorDeployment(
            PROP_AMM_FALLBACK_PROTOCOL_SYSTEM,
            "PropAMMFallbackExecutor",
            abi.encode(address(_propAMMFallbackRouter))
        );
    }
}
