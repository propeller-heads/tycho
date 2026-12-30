// SPDX-License-Identifier: LicenseRef-Fynd-License-1.1
pragma solidity ^0.8.26;

/// @notice A contract that sends swaps to the router for its own callers, so
///         the router sees the contract as its caller.
interface ISwapForwarder {
    /// @notice The caller of the swap that this contract is sending to the
    ///         router, or the zero address outside a swap.
    function swapSender() external view returns (address);
}
