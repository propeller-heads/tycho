pragma solidity ^0.8.26;

import {
    ExecutorDeployment,
    ExecutorDeployments,
    executorAddress
} from "../ExecutorDeployment.sol";

// Spark PSM3, one instance per chain
address constant SPARK_PSM3_BASE = 0x1601843c5E9bC251A3272907010AFa41Fa18347E;
address constant SPARK_PSM3_ARBITRUM =
    0x2B05F8e1cACC6974fD79A673a341Fe1f58d27266;

string constant SPARK_PSM3_PROTOCOL_SYSTEM = "spark_psm3";

abstract contract SparkPsm3Deployment is ExecutorDeployments {
    address internal immutable _sparkPsm3Executor =
        executorAddress(SPARK_PSM3_PROTOCOL_SYSTEM);

    constructor() {
        _deploymentHooks.push(_sparkPsm3Deployment);
    }

    function _sparkPsm3Deployment()
        private
        view
        returns (ExecutorDeployment memory)
    {
        return ExecutorDeployment(
            SPARK_PSM3_PROTOCOL_SYSTEM,
            "SparkPsm3Executor",
            abi.encode(sparkPsm3())
        );
    }
}

/// The PSM3 of the forked chain, the executor's constructor argument.
function sparkPsm3() view returns (address psm) {
    if (block.chainid == 8453) psm = SPARK_PSM3_BASE;
    if (block.chainid == 42161) psm = SPARK_PSM3_ARBITRUM;
    require(psm != address(0), "No Spark PSM3 is configured for this chain");
}
