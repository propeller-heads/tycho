pragma solidity ^0.8.26;

import {
    ExecutorDeployment,
    ExecutorDeployments,
    executorAddress
} from "../ExecutorDeployment.sol";

// Ekubo V3 LimitOrders, the book the executor takes from, on mainnet
address constant EKUBO_V3_LIMIT_ORDERS =
    0x4595274Bb18Aaa81FEFCF9e4dbCB018dd0D4b05A;

string constant EKUBO_V3_LIMIT_ORDERS_PROTOCOL_SYSTEM = "ekubo_v3_limit_orders";

abstract contract EkuboV3LimitOrdersDeployment is ExecutorDeployments {
    address internal immutable _ekuboV3LimitOrdersExecutor =
        executorAddress(EKUBO_V3_LIMIT_ORDERS_PROTOCOL_SYSTEM);

    constructor() {
        _deploymentHooks.push(_ekuboV3LimitOrdersDeployment);
    }

    function _ekuboV3LimitOrdersDeployment()
        private
        pure
        returns (ExecutorDeployment memory)
    {
        return ExecutorDeployment(
            EKUBO_V3_LIMIT_ORDERS_PROTOCOL_SYSTEM,
            "EkuboV3LimitOrdersExecutor",
            abi.encode(EKUBO_V3_LIMIT_ORDERS)
        );
    }
}
