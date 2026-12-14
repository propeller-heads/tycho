pragma solidity ^0.8.26;

import {
    ExecutorDeployment,
    ExecutorDeployments,
    executorAddress
} from "../ExecutorDeployment.sol";

string constant HANJI_PROTOCOL_SYSTEM = "pamm:hanji";

abstract contract HanjiDeployment is ExecutorDeployments {
    address internal immutable _hanjiExecutor =
        executorAddress(HANJI_PROTOCOL_SYSTEM);

    constructor() {
        _deploymentHooks.push(_hanjiDeployment);
    }

    function _hanjiDeployment()
        private
        pure
        returns (ExecutorDeployment memory)
    {
        return ExecutorDeployment(HANJI_PROTOCOL_SYSTEM, "HanjiExecutor", "");
    }
}
