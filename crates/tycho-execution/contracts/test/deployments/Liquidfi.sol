pragma solidity ^0.8.26;

import {
    ExecutorDeployment,
    ExecutorDeployments,
    executorAddress
} from "../ExecutorDeployment.sol";

// LiquidFi's entry, at the same address on BSC and Base
address constant LIQUIDFI_ENTRY = 0x114B11ae066A7785452c4570b42Fff1b7fa5b001;

string constant LIQUIDFI_PROTOCOL_SYSTEM = "pamm:liquidfi";

abstract contract LiquidfiDeployment is ExecutorDeployments {
    address internal immutable _liquidfiExecutor =
        executorAddress(LIQUIDFI_PROTOCOL_SYSTEM);

    constructor() {
        _deploymentHooks.push(_liquidfiDeployment);
    }

    function _liquidfiDeployment()
        private
        pure
        returns (ExecutorDeployment memory)
    {
        return ExecutorDeployment(
            LIQUIDFI_PROTOCOL_SYSTEM,
            "LiquidfiExecutor",
            abi.encode(LIQUIDFI_ENTRY)
        );
    }
}
