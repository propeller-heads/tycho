pragma solidity ^0.8.26;

import {
    ExecutorDeployment,
    ExecutorDeployments,
    executorAddress
} from "../ExecutorDeployment.sol";

string constant DODO_AMM_V2_PROTOCOL_SYSTEM = "dodo_amm_v2";
// The DODO AMM V2 factory on Base, the executor's first constructor argument.
address constant BASE_DODO_FACTORY = 0x1909B6842964030aF3897bdf8ba760bD91439463;
// keccak256 of the pair creation code embedded in the factory's runtime code; every pair's
// address on Base matches CREATE2 with it (UniswapV2Factory.sol:29-33, commit 54887d9f).
bytes32 constant DODO_INIT_CODE_HASH =
    0x2ebf1082215ab683deab4ee8ff50d42205db2059829b641717ab3f61f18d481a;

abstract contract DodoAmmV2Deployment is ExecutorDeployments {
    address internal immutable _dodoAmmV2Executor =
        executorAddress(DODO_AMM_V2_PROTOCOL_SYSTEM);

    constructor() {
        _deploymentHooks.push(_dodoAmmV2Deployment);
    }

    function _dodoAmmV2Deployment()
        private
        pure
        returns (ExecutorDeployment memory)
    {
        return ExecutorDeployment(
            DODO_AMM_V2_PROTOCOL_SYSTEM,
            "DodoAmmV2Executor",
            abi.encode(BASE_DODO_FACTORY, DODO_INIT_CODE_HASH)
        );
    }
}
