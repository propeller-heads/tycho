pragma solidity ^0.8.26;

import {
    ExecutorDeployment,
    ExecutorDeployments,
    executorAddress
} from "../ExecutorDeployment.sol";

// ElFomoFi's router, at the same address on every chain it runs on
address constant ELFOMOFI_ROUTER = 0xf0f0F0F0FB0d738452EfD03A28e8be14C76d5f73;

string constant ELFOMOFI_PROTOCOL_SYSTEM = "pamm:elfomofi";

abstract contract ElfomofiDeployment is ExecutorDeployments {
    address internal immutable _elfomofiExecutor =
        executorAddress(ELFOMOFI_PROTOCOL_SYSTEM);

    constructor() {
        _deploymentHooks.push(_elfomofiDeployment);
    }

    function _elfomofiDeployment()
        private
        pure
        returns (ExecutorDeployment memory)
    {
        return ExecutorDeployment(
            ELFOMOFI_PROTOCOL_SYSTEM,
            "ElfomofiExecutor",
            abi.encode(ELFOMOFI_ROUTER)
        );
    }
}
