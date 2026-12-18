pragma solidity ^0.8.26;

import {
    ExecutorDeployment,
    ExecutorDeployments,
    executorAddress
} from "../ExecutorDeployment.sol";

// DollarStore
address constant DOLLARSTORE = 0x825e1e13D804816b8ccdA405F1a7B7915461dDc4;

string constant DOLLARSTORE_PROTOCOL_SYSTEM = "dollarstore";

abstract contract DollarStoreDeployment is ExecutorDeployments {
    address internal immutable _dollarStoreExecutor =
        executorAddress(DOLLARSTORE_PROTOCOL_SYSTEM);

    constructor() {
        _deploymentHooks.push(_dollarStoreDeployment);
    }

    function _dollarStoreDeployment()
        private
        pure
        returns (ExecutorDeployment memory)
    {
        return ExecutorDeployment(
            DOLLARSTORE_PROTOCOL_SYSTEM,
            "DollarStoreExecutor",
            abi.encode(DOLLARSTORE)
        );
    }
}
