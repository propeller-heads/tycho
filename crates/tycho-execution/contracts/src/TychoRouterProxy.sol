// SPDX-License-Identifier: LicenseRef-Fynd-License-1.1
pragma solidity ^0.8.26;

import {
    TransparentUpgradeableProxy
} from "@openzeppelin/contracts/proxy/transparent/TransparentUpgradeableProxy.sol";

/**
 * @title TychoRouterProxy
 * @notice The router's address. It forwards every call to the TychoRouterV3
 *  implementation with `DELEGATECALL`, except calls from its `ProxyAdmin`,
 *  which can only upgrade it. `TychoUpgradeTimelock` owns the `ProxyAdmin`.
 * @dev Hardhat only writes artifacts for contracts under `src` and their
 *  imports, so this subclass gives the deploy script one.
 */
contract TychoRouterProxy is TransparentUpgradeableProxy {
    /**
     * @param implementation The TychoRouterV3 implementation.
     * @param upgradeTimelock Owner of the `ProxyAdmin` that this constructor
     *  deploys.
     * @param initializeCall The encoded `TychoRouterV3.initialize` call. The
     *  proxy runs it in this constructor and rejects empty data.
     */
    constructor(
        address implementation,
        address upgradeTimelock,
        bytes memory initializeCall
    )
        TransparentUpgradeableProxy(
            implementation, upgradeTimelock, initializeCall
        )
    {}
}
