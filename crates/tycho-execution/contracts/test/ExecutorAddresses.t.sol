pragma solidity ^0.8.26;

import {Test} from "forge-std/Test.sol";
import {executorAddress} from "./ExecutorDeployment.sol";

/// Checks that every address in `config/test_executor_addresses.json` is the address the tests
/// would deploy that protocol's executor at. A protocol `config/executor_deployments.json` deploys
/// on that chain must pin its own protocol system's address. Any other protocol may also pin the address of a protocol deployed
/// on that chain, as one that runs on another's instance does (`sushiswap_v2` on `uniswap_v2`'s).
/// Without this check a wrong pin shows up only as `Dispatcher__UnapprovedExecutor` in every test
/// of that protocol.
contract ExecutorAddressesTest is Test {
    function testConfiguredAddressesAreDeployedExecutors() public view {
        string memory addresses =
            vm.readFile("../config/test_executor_addresses.json");
        string memory deployments =
            vm.readFile("../config/executor_deployments.json");
        string[] memory chains = vm.parseJsonKeys(addresses, "$");
        for (uint256 i = 0; i < chains.length; i++) {
            string memory chainKey = string.concat("$['", chains[i], "']");
            string[] memory protocols = vm.parseJsonKeys(addresses, chainKey);
            for (uint256 j = 0; j < protocols.length; j++) {
                address pinned = vm.parseJsonAddress(
                    addresses, string.concat(chainKey, "['", protocols[j], "']")
                );
                if (pinned == executorAddress(protocols[j])) continue;
                bool deployed = vm.keyExistsJson(
                    deployments,
                    string.concat(chainKey, "['", protocols[j], "']")
                );
                assertTrue(
                    !deployed && _isDeployedOn(deployments, chainKey, pinned),
                    string.concat(
                        chains[i],
                        ".",
                        protocols[j],
                        deployed
                            ? " must be "
                            : " pins no deployed executor: add it to executor_deployments.json and pin ",
                        vm.toString(executorAddress(protocols[j])),
                        deployed ? "" : ", or pin the instance it runs on"
                    )
                );
            }
        }
    }

    /// Each chain's protocols stay sorted in both config files, so branches adding protocols touch
    /// different lines.
    function testEachChainsProtocolsAreSorted() public view {
        _assertSorted("../config/executor_deployments.json");
        _assertSorted("../config/test_executor_addresses.json");
    }

    function _assertSorted(string memory path) private view {
        string memory json = vm.readFile(path);
        string[] memory chains = vm.parseJsonKeys(json, "$");
        for (uint256 i = 0; i < chains.length; i++) {
            string[] memory protocols =
                vm.parseJsonKeys(json, string.concat("$['", chains[i], "']"));
            for (uint256 j = 1; j < protocols.length; j++) {
                assertTrue(
                    _precedes(protocols[j - 1], protocols[j]),
                    string.concat(
                        path,
                        ": ",
                        chains[i],
                        ".",
                        protocols[j],
                        " belongs before ",
                        protocols[j - 1]
                    )
                );
            }
        }
    }

    /// Whether `a` sorts strictly before `b`, comparing bytes.
    function _precedes(string memory a, string memory b)
        private
        pure
        returns (bool)
    {
        bytes memory x = bytes(a);
        bytes memory y = bytes(b);
        uint256 shorter = x.length < y.length ? x.length : y.length;
        for (uint256 i = 0; i < shorter; i++) {
            if (x[i] != y[i]) return x[i] < y[i];
        }
        return x.length < y.length;
    }

    function _isDeployedOn(
        string memory deployments,
        string memory chainKey,
        address executor
    ) internal view returns (bool) {
        if (!vm.keyExistsJson(deployments, chainKey)) {
            return false;
        }
        string[] memory deployed = vm.parseJsonKeys(deployments, chainKey);
        for (uint256 i = 0; i < deployed.length; i++) {
            if (executor == executorAddress(deployed[i])) return true;
        }
        return false;
    }
}
