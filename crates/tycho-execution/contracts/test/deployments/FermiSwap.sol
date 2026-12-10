pragma solidity ^0.8.26;

import {
    ExecutorDeployment,
    ExecutorDeployments,
    executorAddress
} from "../ExecutorDeployment.sol";

// FermiSwap
address constant FERMI_SWAPPER = 0xF6d5b2FefeC7B420d9990b95790ADFD3D4c4F977;

string constant FERMI_SWAP_PROTOCOL_SYSTEM = "vm:fermiswap";

abstract contract FermiSwapDeployment is ExecutorDeployments {
    address internal immutable _fermiSwapExecutor =
        executorAddress(FERMI_SWAP_PROTOCOL_SYSTEM);

    constructor() {
        _deploymentHooks.push(_fermiSwapDeployment);
    }

    function _fermiSwapDeployment()
        private
        pure
        returns (ExecutorDeployment memory)
    {
        return ExecutorDeployment(
            FERMI_SWAP_PROTOCOL_SYSTEM,
            "FermiSwapExecutor",
            abi.encode(FERMI_SWAPPER)
        );
    }
}
