pragma solidity ^0.8.26;

import {
    ExecutorDeployment,
    ExecutorDeployments,
    executorAddress
} from "../ExecutorDeployment.sol";

/// @dev The UniPool V3 factory, at the same address on Ethereum and Arbitrum.
address constant UNIPOOL_V3_FACTORY =
    0x4bD8A625EcF080Ba815bAeC7107CCc0021A25b85;

string constant UNIPOOL_V3_PROTOCOL_SYSTEM = "unipool_v3";

abstract contract UniPoolV3Deployment is ExecutorDeployments {
    address internal immutable _uniPoolV3Executor =
        executorAddress(UNIPOOL_V3_PROTOCOL_SYSTEM);

    constructor() {
        _deploymentHooks.push(_uniPoolV3Deployment);
    }

    function _uniPoolV3Deployment()
        private
        pure
        returns (ExecutorDeployment memory)
    {
        return ExecutorDeployment(
            UNIPOOL_V3_PROTOCOL_SYSTEM,
            "UniPoolV3Executor",
            abi.encode(UNIPOOL_V3_FACTORY)
        );
    }
}
