// SPDX-License-Identifier: LicenseRef-Fynd-License-1.1
pragma solidity ^0.8.26;

import {
    SafeERC20,
    IERC20
} from "@openzeppelin/contracts/token/ERC20/utils/SafeERC20.sol";
import {IPoolManager} from "@uniswap/v4-core/src/interfaces/IPoolManager.sol";
import {IUniswapV3StaticQuoter} from "@interfaces/IUniswapV3StaticQuoter.sol";
import {HanjiOrders, IHanjiOrderbook} from "../executors/HanjiOrders.sol";
import {IWETH} from "../../lib/IWETH.sol";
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
/// The router does not compare the fill with the fallback's quote either. That quote would cost
/// every orderbook leg gas, a whole swap for a fallback quoted by simulation, and the gas estimate
/// that ranks routes would carry it; a fill that lost would be paid for twice. It would guard only
/// against a fill that pays less than the fallback, yet the route chose the orderbook over the
/// fallback at simulation, and the TychoRouter's minAmountOut bounds what the user receives.
///
/// A contract off Hanji's whitelist fills on the wider book Hanji gives other contracts.
///
/// The swap is in ERC20s on both sides: where a market trades native ETH, the swap names `weth`.
/// The orderbook takes `weth` as an ERC20 on a native side, so the router approves every input
/// alike; a native output arrives as ETH, which the router wraps. The swap's tokens must be the
/// market's pair, in either direction, with `weth` on the native side.
///
/// The order and its fill checks are `HanjiOrders`'. A fill that fails them reverts inside
/// `executePrimary`, so the fallback gets the whole input. Input the orderbook does not spend goes
/// back to the caller. Called through `FallbackExecutor`, the caller is the TychoRouter, which
/// does not account for it, so the user loses it, within the bound `HanjiOrders` states.
contract HanjiFallbackRouter is TychoFallbackRouter {
    using SafeERC20 for IERC20;

    /// @notice The wrapped native token the swap names in place of a market's native ETH.
    IWETH public immutable weth;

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
        weth = IWETH(weth_);
    }

    /// @notice Native ETH comes from the orderbook, which pays a native output during a swap; ETH
    /// sent at any other time would be locked here, so it reverts.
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
        // The router pays a native side's input in `weth`, which the orderbook pulls like any
        // ERC20, so the order carries no native value.
        o.nativeIn = false;
        uint256 units = HanjiOrders.toUnits(o, swap_.amountIn);
        IERC20 tokenIn = IERC20(swap_.tokenIn);
        tokenIn.forceApprove(orderbook, HanjiOrders.spendable(o, units));

        IERC20 tokenOut = IERC20(swap_.tokenOut);
        uint256 outBefore = _outBalance(tokenOut, o.nativeOut);
        HanjiOrders.fill(o, units);
        tokenIn.forceApprove(orderbook, 0);

        uint256 received = _outBalance(tokenOut, o.nativeOut) - outBefore;
        if (o.nativeOut) weth.deposit{value: received}();
        tokenOut.safeTransfer(swap_.receiver, received);
    }

    /// @dev The router's balance of the output: native ETH where the market pays it.
    function _outBalance(IERC20 tokenOut, bool native)
        private
        view
        returns (uint256)
    {
        return
            native ? address(this).balance : tokenOut.balanceOf(address(this));
    }
}
