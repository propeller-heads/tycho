// SPDX-License-Identifier: AGPL-3.0-or-later
pragma solidity ^0.8.13;

import {BalanceLens} from "./BalanceLens.sol";

interface ILunarBaseV2Views {
    function cash() external view returns (address);
    function exists(address asset) external view returns (bool);
    function laneId(address asset) external view returns (uint64);
    function lanePrincipalTargetBps(address asset)
        external
        view
        returns (uint256);
}

/// @notice BASE is held by Core. A lane's TVL share of CASH follows its
/// on-chain principal target, expressed in millionths.
contract LunarBaseV2Balances is BalanceLens {
    address private constant NATIVE =
        0xEeeeeEeeeEeEeeEeEeEeeEEEeeeeEeeeeeeeEEeE;
    uint256 private constant UNIT = 1_000_000;

    error InvalidComponent();

    function balances(
        bytes calldata id,
        address[] calldata tokens,
        Attribute[] calldata attributes
    ) external view returns (uint256[] memory amounts) {
        if (id.length != 28 || tokens.length != 2) revert InvalidComponent();
        address core = address(bytes20(id[:20]));
        address base = toAddress(attribute(attributes, "base"));
        address asset = base == address(0) ? NATIVE : base;
        ILunarBaseV2Views venue = ILunarBaseV2Views(core);
        amounts = new uint256[](2);
        if (
            !venue.exists(asset)
                || venue.laneId(asset) != uint64(bytes8(id[20:]))
        ) {
            return amounts;
        }
        address cash = venue.cash();
        uint256 target = venue.lanePrincipalTargetBps(asset);
        for (uint256 i = 0; i < 2; i++) {
            uint256 balance = balanceOf(tokens[i], core);
            if (tokens[i] == cash) {
                amounts[i] =
                    balance / UNIT * target + (balance % UNIT) * target / UNIT;
            } else if (tokens[i] == base) {
                amounts[i] = balance;
            } else {
                revert InvalidComponent();
            }
        }
    }
}
