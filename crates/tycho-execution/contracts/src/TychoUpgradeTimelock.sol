// SPDX-License-Identifier: LicenseRef-Fynd-License-1.1
pragma solidity ^0.8.26;

import {
    TimelockController
} from "@openzeppelin/contracts/governance/TimelockController.sol";

/**
 * @title TychoUpgradeTimelock
 * @notice Owns the router proxy's `ProxyAdmin`, so each router upgrade is a
 *  public scheduled call that runs at least 3 days later. The delay is longer
 *  than a weekend. Proposers schedule and execute upgrades, cancellers cancel
 *  them, and the canceller admin grants and revokes cancellers with no delay.
 * @dev `TimelockController` with one change: `CANCELLER_ADMIN_ROLE`
 *  administers `CANCELLER_ROLE`. In `TimelockController`, only a scheduled
 *  call can change a role, so a compromised canceller could cancel its own
 *  revocation.
 */
contract TychoUpgradeTimelock is TimelockController {
    bytes32 public constant CANCELLER_ADMIN_ROLE =
        keccak256("CANCELLER_ADMIN_ROLE");

    /**
     * @param proposers Each chain's executor setter. They are also the
     *  executors, so `TimelockController` gives each one `PROPOSER_ROLE`,
     *  `CANCELLER_ROLE` and `EXECUTOR_ROLE`.
     * @param cancellers Each chain's pausers.
     * @param cancellerAdmin Each chain's unpauser.
     */
    constructor(
        address[] memory proposers,
        address[] memory cancellers,
        address cancellerAdmin
    ) TimelockController(3 days, proposers, proposers, address(0)) {
        _setRoleAdmin(CANCELLER_ROLE, CANCELLER_ADMIN_ROLE);
        _setRoleAdmin(CANCELLER_ADMIN_ROLE, CANCELLER_ADMIN_ROLE);
        _grantRole(CANCELLER_ADMIN_ROLE, cancellerAdmin);
        for (uint256 i = 0; i < cancellers.length; i++) {
            _grantRole(CANCELLER_ROLE, cancellers[i]);
        }
    }
}
