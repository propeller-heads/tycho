pragma solidity ^0.8.26;

import {
    ExecutorDeployment,
    ExecutorDeployments,
    executorAddress
} from "../ExecutorDeployment.sol";

string constant BAIBAI_PROTOCOL_SYSTEM = "pamm:baibai";
// BaiBai's entrypoint on Base, the executor's constructor argument.
address constant BAIBAI_ENTRYPOINT = 0x98c1D9E102Eb2806D902b13186BDc7892aC4fFBa;

abstract contract BaibaiDeployment is ExecutorDeployments {
    address internal immutable _baibaiExecutor =
        executorAddress(BAIBAI_PROTOCOL_SYSTEM);

    constructor() {
        _deploymentHooks.push(_baibaiDeployment);
    }

    function _baibaiDeployment()
        private
        pure
        returns (ExecutorDeployment memory)
    {
        return ExecutorDeployment(
            BAIBAI_PROTOCOL_SYSTEM,
            "BaibaiExecutor",
            abi.encode(BAIBAI_ENTRYPOINT)
        );
    }
}
