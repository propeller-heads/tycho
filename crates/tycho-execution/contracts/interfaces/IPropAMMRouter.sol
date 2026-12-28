// SPDX-License-Identifier: LicenseRef-Fynd-License-1.1
pragma solidity ^0.8.26;

/// @title IPropAMMRouter
/// @notice The part of lambdaclass's `PropAMMRouter` that `PropAMMFallbackRouter` calls.
/// @dev Source: https://github.com/lambdaclass/propamm-router-contracts. Ethereum:
/// 0x4ddf368080cd7946db5b459ad591c350158175e1.
interface IPropAMMRouter {
    /// @notice Quotes every pAMM on the router's venue list and one Uniswap V3 pool.
    /// @dev Reverts `NoQuotesAvailable` when no venue quotes.
    /// @return bestQuote The highest `tokenOut` amount.
    /// @return venue The pAMM that quoted it, or `fallbackSwapRouter()` for the Uniswap V3 pool.
    function quoteV1(address tokenIn, address tokenOut, uint256 amount)
        external
        returns (uint256 bestQuote, address venue);

    /// @notice The venue address that stands for the router's Uniswap V3 pool.
    function fallbackSwapRouter() external view returns (address);
}
