pragma solidity ^0.8.26;

import {
    ExecutorDeployment,
    ExecutorDeployments,
    executorAddress
} from "../ExecutorDeployment.sol";

// Aerodrome Slipstreams on Base
address constant SLIPSTREAMS_WETH_USDC_POOL =
    0xb2cc224c1c9feE385f8ad6a55b4d94E92359DC59;

string constant SLIPSTREAMS_PROTOCOL_SYSTEM = "aerodrome_slipstreams";

abstract contract SlipstreamsDeployment is ExecutorDeployments {
    address internal immutable _slipstreamsExecutor =
        executorAddress(SLIPSTREAMS_PROTOCOL_SYSTEM);

    constructor() {
        _deploymentHooks.push(_slipstreamsDeployment);
    }

    function _slipstreamsDeployment()
        private
        pure
        returns (ExecutorDeployment memory)
    {
        return ExecutorDeployment(
            SLIPSTREAMS_PROTOCOL_SYSTEM, "SlipstreamsExecutor", ""
        );
    }
}
