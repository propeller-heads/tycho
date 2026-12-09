pragma solidity ^0.8.26;

import {IPoolManager} from "@uniswap/v4-core/src/interfaces/IPoolManager.sol";
import {IUniswapV3StaticQuoter} from "@interfaces/IUniswapV3StaticQuoter.sol";
import {ElfomofiFallbackRouter} from "@src/fallback/ElfomofiFallbackRouter.sol";
import {
    ExecutorDeployment,
    ExecutorDeployments,
    executorAddress
} from "../ExecutorDeployment.sol";
import {ELFOMOFI_ROUTER} from "./Elfomofi.sol";
import {BASE_POOL_MANAGER} from "./UniswapV4.sol";
import {BASE_STATIC_QUOTER} from "./TychoFallbackRouter.sol";

string constant ELFOMOFI_FALLBACK_PROTOCOL_SYSTEM = "fallback:pamm:elfomofi";

/// Deploys the router on Base, the chain the ElFomoFi fallback tests fork.
function deployElfomofiFallbackRouter(address elfomofiRouter)
    returns (ElfomofiFallbackRouter)
{
    return new ElfomofiFallbackRouter(
        IPoolManager(BASE_POOL_MANAGER),
        address(0),
        IUniswapV3StaticQuoter(BASE_STATIC_QUOTER),
        elfomofiRouter
    );
}

abstract contract ElfomofiFallbackDeployment is ExecutorDeployments {
    address internal immutable _elfomofiFallbackExecutor =
        executorAddress(ELFOMOFI_FALLBACK_PROTOCOL_SYSTEM);
    ElfomofiFallbackRouter internal _elfomofiFallbackRouter;

    constructor() {
        _deploymentHooks.push(_elfomofiFallbackDeployment);
    }

    function _elfomofiFallbackDeployment()
        private
        returns (ExecutorDeployment memory)
    {
        _elfomofiFallbackRouter = deployElfomofiFallbackRouter(ELFOMOFI_ROUTER);
        return ExecutorDeployment(
            ELFOMOFI_FALLBACK_PROTOCOL_SYSTEM,
            "ElfomofiFallbackExecutor",
            abi.encode(address(_elfomofiFallbackRouter))
        );
    }
}
