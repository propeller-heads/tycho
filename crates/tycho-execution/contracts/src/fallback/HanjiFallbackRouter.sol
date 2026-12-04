// SPDX-License-Identifier: LicenseRef-Fynd-License-1.1
pragma solidity ^0.8.26;

import {
    SafeERC20,
    IERC20
} from "@openzeppelin/contracts/token/ERC20/utils/SafeERC20.sol";
import {IPoolManager} from "@uniswap/v4-core/src/interfaces/IPoolManager.sol";
import {IUniswapV3StaticQuoter} from "@interfaces/IUniswapV3StaticQuoter.sol";
import {HanjiOrders, IHanjiOrderbook} from "../executors/HanjiOrders.sol";
import {IWrapped} from "../executors/NativeWrapExecutor.sol";
import {TychoFallbackRouter} from "./TychoFallbackRouter.sol";

error HanjiFallbackRouter__AddressZero();
error HanjiFallbackRouter__UnexpectedEth();

/// @title HanjiFallbackRouter
/// @notice A `TychoFallbackRouter` whose primary is a Hanji proxy orderbook. The orderbook runs
/// first, unquoted, and the fallback runs when it fails or fills too little.
/// @dev The orderbook runs first (`_runsPrimaryFirst`) rather than against a quote, because:
/// - Hanji has no quote function that takes an amount. Its quoter helper returns only the
///   levels of the book whitelisted callers get. A quote would mean re-implementing Hanji's fill
///   rules here (whole shares, the market's scaling, the fee), and Hanji changes its quoting logic
///   behind unverified implementations.
/// - Simulating the fill instead costs about as much as the fill.
/// - The book's usual failure is going empty after its keepers stop pushing prices. The fill then
///   reverts or fails the fill checks inside `executePrimary`, and the fallback runs anyway.
///
/// The cost: the orderbook fills even when the fallback pays more. Until Hanji whitelists this
/// router, it also fills on the wider book Hanji gives other contracts. Revisit if Hanji ships a
/// quote function that takes an input amount.
///
/// The swap is in ERC20s on both sides: where a market trades native ETH, the swap names `weth`,
/// and the router unwraps an input and wraps an output. The swap's tokens must be the market's
/// pair, in either direction, with `weth` on the native side.
///
/// The order and its fill checks are `HanjiOrders`'. A fill that fails them reverts inside
/// `executePrimary`, so the fallback gets the whole input. Input the orderbook does not spend goes
/// back to the caller. Called through `FallbackExecutor`, the caller is the TychoRouter, which
/// does not account for it, so the user loses it: less than one share of a sell's input, and less
/// than the cost of two shares of a buy's.
contract HanjiFallbackRouter is TychoFallbackRouter {
    using SafeERC20 for IERC20;

    /// @notice The wrapped native token the swap names in place of a market's native ETH.
    IWrapped public immutable weth;

    constructor(
        IPoolManager poolManager_,
        address fluidLiquidity_,
        IUniswapV3StaticQuoter uniswapV3StaticQuoter_,
        address weth_
    )
        TychoFallbackRouter(
            poolManager_, fluidLiquidity_, uniswapV3StaticQuoter_
        )
    {
        if (weth_ == address(0)) {
            revert HanjiFallbackRouter__AddressZero();
        }
        weth = IWrapped(weth_);
    }

    /// @notice Native ETH comes from the orderbook, which pays a native output and refunds a
    /// native input it does not spend, and from `weth`, which unwraps a native input. Both happen
    /// during a swap; ETH sent at any other time would be locked here, so it reverts.
    receive() external payable {
        if (!_reentrancyGuardEntered()) {
            revert HanjiFallbackRouter__UnexpectedEth();
        }
    }

    /// @notice Runs `orderbook`, and `fallbackSwap` when the orderbook fails. Input the
    /// orderbook does not spend goes back to the caller.
    /// @dev The caller MUST transfer `swap_.amountIn` of `swap_.tokenIn` here first.
    function swap(
        Swap calldata swap_,
        address orderbook,
        bytes calldata fallbackSwap
    ) external {
        // An orderbook needs no data beyond its address.
        _swap(swap_, orderbook, fallbackSwap[0:0], fallbackSwap);

        // A fallback swaps all of `amountIn`, so only an orderbook fill leaves a remainder.
        IERC20 tokenIn = IERC20(swap_.tokenIn);
        uint256 remainder = tokenIn.balanceOf(address(this));
        if (remainder > 0) {
            tokenIn.safeTransfer(msg.sender, remainder);
        }
    }

    /// @dev Hanji has no quote to compare with the fallback's: see the contract's notes.
    function _runsPrimaryFirst() internal pure override returns (bool) {
        return true;
    }

    function _swapPrimary(
        Swap calldata swap_,
        address orderbook,
        bytes calldata /* primaryData */
    ) internal override {
        HanjiOrders.Order memory o = HanjiOrders.order(
            IHanjiOrderbook(orderbook),
            swap_.tokenIn,
            swap_.tokenOut,
            address(weth)
        );
        uint256 units = HanjiOrders.units(o, swap_.amountIn);
        // The input the orderbook can take: whole units.
        uint256 spendable = units * o.scaling;
        uint256 ethBefore = address(this).balance;
        if (o.nativeIn) {
            weth.withdraw(spendable);
        } else {
            IERC20(swap_.tokenIn).forceApprove(orderbook, spendable);
        }

        IERC20 tokenOut = IERC20(swap_.tokenOut);
        uint256 outBefore =
            o.nativeOut ? ethBefore : tokenOut.balanceOf(address(this));
        HanjiOrders.placeOrder(o, units);
        if (o.nativeIn) {
            // A buy refunds the native input it does not spend; wrapped again, it goes back to
            // the caller with the rest of the remainder.
            uint256 refund = address(this).balance - ethBefore;
            if (refund > 0) weth.deposit{value: refund}();
        } else {
            IERC20(swap_.tokenIn).forceApprove(orderbook, 0);
        }

        if (o.nativeOut) {
            uint256 received = address(this).balance - outBefore;
            weth.deposit{value: received}();
            tokenOut.safeTransfer(swap_.receiver, received);
        } else {
            tokenOut.safeTransfer(
                swap_.receiver, tokenOut.balanceOf(address(this)) - outBefore
            );
        }
    }
}
