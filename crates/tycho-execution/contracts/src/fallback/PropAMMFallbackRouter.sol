// SPDX-License-Identifier: LicenseRef-Fynd-License-1.1
pragma solidity ^0.8.26;

import {
    SafeERC20,
    IERC20
} from "@openzeppelin/contracts/token/ERC20/utils/SafeERC20.sol";
import {IPoolManager} from "@uniswap/v4-core/src/interfaces/IPoolManager.sol";
import {IPropAMM} from "@interfaces/IPropAMM.sol";
import {IPropAMMRouter} from "@interfaces/IPropAMMRouter.sol";
import {IUniswapV3StaticQuoter} from "@interfaces/IUniswapV3StaticQuoter.sol";
import {TychoFallbackRouter} from "./TychoFallbackRouter.sol";

/// @title PropAMMFallbackRouter
/// @notice A `TychoFallbackRouter` whose primary is the `IPropAMM` that quotes the most on
/// lambdaclass's `PropAMMRouter`. This contract swaps on that pAMM itself.
contract PropAMMFallbackRouter is TychoFallbackRouter {
    using SafeERC20 for IERC20;

    /// @notice lambdaclass's `PropAMMRouter`, or `address(0)` on a chain without one, where
    /// the solver's pAMM is quoted alone.
    IPropAMMRouter public immutable pammQuoter;

    /// @param pammQuoter_ lambdaclass's `PropAMMRouter`; `address(0)` quotes only the solver's
    /// pAMM.
    constructor(
        IPoolManager poolManager_,
        address fluidLiquidity_,
        IUniswapV3StaticQuoter uniswapV3StaticQuoter_,
        IPropAMMRouter pammQuoter_
    )
        TychoFallbackRouter(
            poolManager_, fluidLiquidity_, uniswapV3StaticQuoter_
        )
    {
        pammQuoter = pammQuoter_;
    }

    /// @notice Asks `pammQuoter` which pAMM quotes the most. Runs that pAMM or `fallbackSwap`,
    /// whichever quotes more; a pAMM that fails falls through to `fallbackSwap`.
    /// @param pamm The solver's pAMM. It is quoted only when `pammQuoter` is `address(0)`. When
    /// `pammQuoter` names no pAMM, the `FallbackSwap` event names `pamm`.
    /// @dev The caller MUST transfer `swap_.amountIn` of `swap_.tokenIn` here first.
    function swap(
        Swap calldata swap_,
        address pamm,
        bytes calldata fallbackSwap
    ) external {
        // A pAMM needs no data beyond its address.
        _swap(swap_, pamm, fallbackSwap[0:0], fallbackSwap);
    }

    /// @dev `pammQuoter` quotes its own venue list and one Uniswap V3 pool. When it reverts, or
    /// when its Uniswap V3 pool quotes the most, no pAMM runs and `fallbackSwap` does.
    function _quoteBestPrimary(
        Swap calldata swap_,
        address pamm,
        bytes calldata primaryData
    ) internal override returns (uint256 amountOut, address venue) {
        if (address(pammQuoter) == address(0)) {
            return (_quotePrimary(swap_, pamm, primaryData), pamm);
        }
        try pammQuoter.quoteV1(
            swap_.tokenIn, swap_.tokenOut, swap_.amountIn
        ) returns (
            uint256 bestQuote, address bestVenue
        ) {
            if (bestVenue == pammQuoter.fallbackSwapRouter()) {
                return (0, pamm);
            }
            return (bestQuote, bestVenue);
        } catch {
            return (0, pamm);
        }
    }

    function _quotePrimary(
        Swap calldata swap_,
        address pamm,
        bytes calldata /* primaryData */
    )
        internal
        override
        returns (uint256 amountOut)
    {
        // Low-level so a `pamm` without code, or one returning nothing decodable, quotes zero
        // instead of reverting `swap`. That covers `pamm == address(0)`, so no zero check.
        // forge-lint: disable-next-item(low-level-calls) A pAMM that cannot quote must quote zero, not revert, see above.
        (bool quoted, bytes memory quote) = pamm.call(
            abi.encodeCall(
                IPropAMM.quote, (swap_.tokenIn, swap_.tokenOut, swap_.amountIn)
            )
        );
        return quoted && quote.length >= 32 ? abi.decode(quote, (uint256)) : 0;
    }

    function _swapPrimary(
        Swap calldata swap_,
        address pamm,
        bytes calldata /* primaryData */
    )
        internal
        override
    {
        IERC20(swap_.tokenIn).safeTransfer(pamm, swap_.amountIn);
        // slither-disable-next-line unused-return The Dispatcher measures the output at the receiver.
        IPropAMM(pamm)
            .swap(
                swap_.tokenIn,
                swap_.tokenOut,
                swap_.amountIn,
                0,
                swap_.receiver,
                block.timestamp
            );
    }
}
