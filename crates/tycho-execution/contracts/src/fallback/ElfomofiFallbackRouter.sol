// SPDX-License-Identifier: LicenseRef-Fynd-License-1.1
pragma solidity ^0.8.26;

import {
    SafeERC20,
    IERC20
} from "@openzeppelin/contracts/token/ERC20/utils/SafeERC20.sol";
import {IPoolManager} from "@uniswap/v4-core/src/interfaces/IPoolManager.sol";
import {IUniswapV3StaticQuoter} from "@interfaces/IUniswapV3StaticQuoter.sol";
import {
    ELFOMOFI_MIN_AMOUNT_OUT,
    ELFOMOFI_PARTNER_ID,
    IElfomofiRouter
} from "../executors/ElfomofiExecutor.sol";
import {TychoFallbackRouter} from "./TychoFallbackRouter.sol";

error ElfomofiFallbackRouter__AddressZero();

/// @dev ElFomoFi's router quote, which prices a swap as `swapWithContractBalance`
/// fills it for any caller: an input past the end of the book quotes the book's
/// last output, and a book past its freshness quotes zero.
interface IElfomofiQuoter {
    function getAmountOut(address fromToken, address toToken, uint256 amountIn)
        external
        view
        returns (uint256 amountOut);
}

/// @title ElfomofiFallbackRouter
/// @notice A `TychoFallbackRouter` whose primary is ElFomoFi's router. It quotes ElFomoFi and
/// `fallbackSwap` for the input that arrived and runs whichever quotes more; an ElFomoFi swap
/// that fails falls through to `fallbackSwap`.
/// @dev The quote and the fill come from the same pricing in the same transaction, so a book
/// that went stale, a vault another fill drained, or an input past the book's end shows in the
/// quote, and the fallback wins whenever it pays more. The venue swaps its whole balance of the
/// input, so no input stays here.
contract ElfomofiFallbackRouter is TychoFallbackRouter {
    using SafeERC20 for IERC20;

    /// `getAmountOut` returns one word.
    uint256 private constant _QUOTE_LENGTH = 32;

    /// @notice ElFomoFi's router on the deployment chain.
    IElfomofiRouter public immutable elfomofiRouter;

    constructor(
        IPoolManager poolManager_,
        address fluidLiquidity_,
        IUniswapV3StaticQuoter uniswapV3StaticQuoter_,
        address elfomofiRouter_
    )
        TychoFallbackRouter(
            poolManager_, fluidLiquidity_, uniswapV3StaticQuoter_
        )
    {
        if (elfomofiRouter_ == address(0)) {
            revert ElfomofiFallbackRouter__AddressZero();
        }
        elfomofiRouter = IElfomofiRouter(elfomofiRouter_);
    }

    /// @notice Quotes ElFomoFi and `fallbackSwap` and runs whichever quotes more; an ElFomoFi
    /// swap that fails falls through to `fallbackSwap`.
    /// @dev The caller MUST transfer `swap_.amountIn` of `swap_.tokenIn` here first.
    function swap(Swap calldata swap_, bytes calldata fallbackSwap) external {
        // ElFomoFi needs no data beyond the swap's tokens.
        _swap(swap_, address(elfomofiRouter), fallbackSwap[0:0], fallbackSwap);
    }

    /// @dev Low-level so a router that reverts, or returns nothing decodable after an upgrade,
    /// quotes zero instead of reverting `swap`.
    function _quotePrimary(
        Swap calldata swap_,
        address, /* primary */
        bytes calldata /* primaryData */
    )
        internal
        view
        override
        returns (uint256 amountOut)
    {
        // forge-lint: disable-next-item(low-level-calls) A router that cannot quote must quote zero, not revert, see above.
        (bool quoted, bytes memory quote) = address(elfomofiRouter)
            .staticcall(
                abi.encodeCall(
                    IElfomofiQuoter.getAmountOut,
                    (swap_.tokenIn, swap_.tokenOut, swap_.amountIn)
                )
            );
        if (!quoted || quote.length < _QUOTE_LENGTH) {
            return 0;
        }
        amountOut = abi.decode(quote, (uint256));
    }

    function _swapPrimary(
        Swap calldata swap_,
        address, /* primary */
        bytes calldata /* primaryData */
    )
        internal
        override
    {
        IERC20(swap_.tokenIn)
            .safeTransfer(address(elfomofiRouter), swap_.amountIn);
        elfomofiRouter.swapWithContractBalance(
            swap_.tokenIn,
            swap_.tokenOut,
            ELFOMOFI_MIN_AMOUNT_OUT,
            swap_.receiver,
            ELFOMOFI_PARTNER_ID
        );
    }
}
