pragma solidity ^0.8.26;

import {
    ExecutorDeployment,
    ExecutorDeployments,
    executorAddress
} from "../ExecutorDeployment.sol";

// Kipseli's router on Base
address constant KIPSELI_ROUTER = 0x71C2Ed90CC288229Be59F26b8B3EEF3C07d7ab99;

string constant KIPSELI_PROTOCOL_SYSTEM = "pamm:kipseli";

abstract contract KipseliDeployment is ExecutorDeployments {
    address internal immutable _kipseliExecutor =
        executorAddress(KIPSELI_PROTOCOL_SYSTEM);

    constructor() {
        _deploymentHooks.push(_kipseliDeployment);
    }

    function _kipseliDeployment()
        private
        pure
        returns (ExecutorDeployment memory)
    {
        return ExecutorDeployment(
            KIPSELI_PROTOCOL_SYSTEM,
            "KipseliExecutor",
            abi.encode(KIPSELI_ROUTER)
        );
    }
}
