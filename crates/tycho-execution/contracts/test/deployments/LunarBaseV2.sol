pragma solidity ^0.8.26;

import {
    ExecutorDeployment,
    ExecutorDeployments,
    executorAddress
} from "../ExecutorDeployment.sol";

address constant LUNARBASE_V2_CORE = 0x00008A130e1a6B9195c17818cACF5d9990AA1B99;
string constant LUNARBASE_V2_PROTOCOL_SYSTEM = "lunarbase_v2";

abstract contract LunarBaseV2Deployment is ExecutorDeployments {
    address internal immutable _lunarBaseV2Executor =
        executorAddress(LUNARBASE_V2_PROTOCOL_SYSTEM);

    constructor() {
        _deploymentHooks.push(_lunarBaseV2Deployment);
    }

    function _lunarBaseV2Deployment()
        private
        pure
        returns (ExecutorDeployment memory)
    {
        return ExecutorDeployment(
            LUNARBASE_V2_PROTOCOL_SYSTEM,
            "LunarBaseV2Executor",
            abi.encode(LUNARBASE_V2_CORE)
        );
    }
}
