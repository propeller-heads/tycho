pragma solidity ^0.8.26;

import {
    ExecutorDeployment,
    ExecutorDeployments,
    executorAddress
} from "../ExecutorDeployment.sol";

// Angstrom hook address
address constant ANGSTROM_HOOK = 0x0000000aa232009084Bd71A5797d089AA4Edfad4;

// Uniswap v4 pool managers
address constant ETHEREUM_POOL_MANAGER =
    0x000000000004444c5dc75cB358380D2e3dE08A90;
address constant BASE_POOL_MANAGER = 0x498581fF718922c3f8e6A244956aF099B2652b2b;
address constant ELYSIUM_POOL_MANAGER =
    0xE2e105d3F7209A9DA11f83cCf3E7398a753823F1;

string constant UNISWAP_V4_PROTOCOL_SYSTEM = "uniswap_v4";

abstract contract UniswapV4Deployment is ExecutorDeployments {
    address internal immutable _uniswapV4Executor =
        executorAddress(UNISWAP_V4_PROTOCOL_SYSTEM);

    constructor() {
        _deploymentHooks.push(_uniswapV4Deployment);
    }

    function _uniswapV4Deployment()
        private
        view
        returns (ExecutorDeployment memory)
    {
        return ExecutorDeployment(
            UNISWAP_V4_PROTOCOL_SYSTEM,
            "UniswapV4Executor",
            abi.encode(uniswapV4PoolManager(), ANGSTROM_HOOK)
        );
    }
}

function uniswapV4PoolManager() view returns (address poolManager) {
    if (block.chainid == 1) poolManager = ETHEREUM_POOL_MANAGER;
    if (block.chainid == 99901) poolManager = ELYSIUM_POOL_MANAGER;
    require(
        poolManager != address(0),
        "No Uniswap V4 pool manager is configured for this chain"
    );
}
