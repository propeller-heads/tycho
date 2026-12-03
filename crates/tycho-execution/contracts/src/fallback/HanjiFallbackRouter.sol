// SPDX-License-Identifier: LicenseRef-Fynd-License-1.1
pragma solidity ^0.8.26;

import {
    SafeERC20,
    IERC20
} from "@openzeppelin/contracts/token/ERC20/utils/SafeERC20.sol";
import {IPoolManager} from "@uniswap/v4-core/src/interfaces/IPoolManager.sol";
import {IUniswapV3StaticQuoter} from "@interfaces/IUniswapV3StaticQuoter.sol";
import {IHanjiOrderbook} from "../executors/HanjiExecutor.sol";
import {IWrapped} from "../executors/NativeWrapExecutor.sol";
import {TychoFallbackRouter} from "./TychoFallbackRouter.sol";

error HanjiFallbackRouter__AddressZero();
error HanjiFallbackRouter__InvalidConfig();
error HanjiFallbackRouter__TokenMismatch();
error HanjiFallbackRouter__AmountTooLarge();
error HanjiFallbackRouter__NothingFilled();
error HanjiFallbackRouter__PartialFill(uint256 filled, uint256 requested);

/// @title HanjiFallbackRouter
/// @notice A `TychoFallbackRouter` whose primary is a Hanji proxy orderbook. The orderbook runs
/// first, unquoted, and the fallback runs when it fails or fills too little.
/// @dev The fallback routers quote their primary on chain and run whichever of primary and
/// fallback pays more. This router is the exception: it runs the orderbook first
/// (`_runsPrimaryFirst`), for three reasons.
/// - Hanji has no quote function that takes an amount. Its quoter helper returns only the
///   levels of the book whitelisted callers get. A quote would mean re-implementing Hanji's fill
///   rules here (whole shares, the market's scaling, a 1 bp fee rounded up), and Hanji changes its
///   quoting logic from time to time behind unverified implementations.
/// - Simulating the fill instead costs about as much as the fill: 840k to 1.29M gas.
/// - The book's usual failure is going empty about 3 seconds after its keepers stop pushing
///   prices. The fill then reverts or fails the fill checks below inside `executePrimary`, and
///   the fallback runs anyway.
///
/// The cost: the orderbook fills even when the fallback pays more. Until Hanji whitelists this
/// router, it also fills on the book for other contracts, which is about 2 bps wider on ETH/USDC
/// and cbBTC/USDC and about 6 bps wider on cbBTC/ETH. Whitelisting the router removes that
/// spread. Revisit if Hanji ships a quote function that takes an input amount.
///
/// The swap is in ERC20s on both sides: where a market trades native ETH, the swap names `weth`,
/// and the router unwraps an input and wraps an output. The swap's tokens must be the market's
/// pair, in either direction, with `weth` on the native side.
///
/// The orderbook fills whole shares, so the fill checks are `HanjiExecutor`'s: a sell must fill
/// every share, and a buy must leave unspent less than the cost of `_MAX_UNSPENT_SHARES` more
/// shares at the fill's average price. A fill that fails them reverts inside `executePrimary`,
/// so the fallback gets the whole input. Input the orderbook does not take goes back to the
/// caller.
contract HanjiFallbackRouter is TychoFallbackRouter {
    using SafeERC20 for IERC20;

    /// @dev The lowest price a sell accepts: any bid fills.
    uint72 private constant _MIN_PRICE = 1;
    /// @dev The highest price a buy accepts: any ask fills. See `HanjiExecutor._MAX_PRICE`.
    uint72 private constant _MAX_PRICE = 999_999e15;
    /// @dev How many shares' cost, at the fill's average price, a buy may leave unspent.
    uint256 private constant _MAX_UNSPENT_SHARES = 2;

    /// @notice The wrapped native token the swap names in place of a market's native ETH.
    IWrapped public immutable weth;

    /// @dev One orderbook swap as the swap and the orderbook's config describe it.
    struct OrderbookSwap {
        IHanjiOrderbook orderbook;
        bool sellBase;
        /// Atoms of the input token per unit the orderbook takes for it.
        uint256 scaling;
        bool nativeIn;
        bool nativeOut;
    }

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
    /// native input it does not spend, and from `weth`, which unwraps a native input.
    receive() external payable {}

    /// @notice Runs `orderbook`, and `fallbackSwap` when the orderbook fails. Input the
    /// orderbook does not take goes back to the caller.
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
        OrderbookSwap memory s = _orderbookSwap(swap_, orderbook);
        // The input in the units the orderbook counts it in: shares of token X when selling,
        // units of token Y value when buying.
        uint256 units = swap_.amountIn / s.scaling;
        if (units > type(uint128).max) {
            revert HanjiFallbackRouter__AmountTooLarge();
        }
        // forge-lint: disable-next-item(divide-before-multiply) The rounding to whole units is intended.
        // slither-disable-next-line divide-before-multiply The rounding to whole units is intended.
        uint256 spendable = units * s.scaling;
        uint256 nativeValue = s.nativeIn ? spendable : 0;
        uint256 ethBefore = address(this).balance;
        if (s.nativeIn) {
            weth.withdraw(spendable);
        } else {
            IERC20(swap_.tokenIn).forceApprove(orderbook, spendable);
        }

        IERC20 tokenOut = IERC20(swap_.tokenOut);
        uint256 outBefore =
            s.nativeOut ? ethBefore : tokenOut.balanceOf(address(this));
        _placeOrder(s, units, nativeValue);
        if (s.nativeIn) {
            // A buy refunds the native input it does not spend; wrapped again, it goes back to
            // the caller with the rest of the remainder.
            uint256 refund = address(this).balance - ethBefore;
            if (refund > 0) weth.deposit{value: refund}();
        } else {
            IERC20(swap_.tokenIn).forceApprove(orderbook, 0);
        }

        if (s.nativeOut) {
            uint256 received = address(this).balance - outBefore;
            weth.deposit{value: received}();
            tokenOut.safeTransfer(swap_.receiver, received);
        } else {
            tokenOut.safeTransfer(
                swap_.receiver, tokenOut.balanceOf(address(this)) - outBefore
            );
        }
    }

    /// @dev Places the market order and reverts unless it fills the input (see the contract's
    /// notes). The orderbook sends the output here.
    function _placeOrder(
        OrderbookSwap memory s,
        uint256 units,
        uint256 nativeValue
    ) internal {
        // The orderbook requires expires > block.timestamp, so this is "now"; the TychoRouter's
        // minAmountOut is the price check.
        uint256 expires = block.timestamp + 1;
        if (s.sellBase) {
            // forge-lint: disable-next-item(arbitrary-send-eth) Sends the native input to the orderbook the swap names; the TychoRouter's minAmountOut checks what comes back.
            // slither-disable-next-line unused-return Only the executed shares are checked; the receiver's balance is the output.
            (, uint128 executedShares,,) = s.orderbook
            .placeOrder{value: nativeValue}(
                true,
                // forge-lint: disable-next-line(unsafe-typecast) Checked against uint128 by the caller.
                uint128(units),
                _MIN_PRICE,
                type(uint128).max,
                true,
                false,
                true,
                expires
            );
            if (executedShares == 0) {
                revert HanjiFallbackRouter__NothingFilled();
            }
            if (executedShares < units) {
                revert HanjiFallbackRouter__PartialFill(executedShares, units);
            }
        } else {
            // forge-lint: disable-next-item(arbitrary-send-eth) Sends the native input to the orderbook the swap names; the TychoRouter's minAmountOut checks what comes back.
            (
                uint128 executedShares,
                uint128 executedValue,
                uint128 aggressiveFee
            ) = s.orderbook.placeMarketOrderWithTargetValue{value: nativeValue}(
                false,
                // forge-lint: disable-next-line(unsafe-typecast) Checked against uint128 by the caller.
                uint128(units),
                _MAX_PRICE,
                type(uint128).max,
                true,
                expires
            );
            _requireBuyFilled(
                executedShares, uint256(executedValue) + aggressiveFee, units
            );
        }
    }

    /// @dev See `HanjiExecutor._requireBuyFilled`.
    function _requireBuyFilled(
        uint256 executedShares,
        uint256 spent,
        uint256 target
    ) internal pure {
        if (executedShares == 0) {
            revert HanjiFallbackRouter__NothingFilled();
        }
        // An orderbook that reports spending more than the target reverts here.
        uint256 unspent = target - spent;
        if (unspent * executedShares >= _MAX_UNSPENT_SHARES * spent) {
            revert HanjiFallbackRouter__PartialFill(spent, target);
        }
    }

    /// @dev The orderbook swap `swap_` describes, checked against the orderbook's config: the
    /// swap's pair must be the market's, in either direction, with `weth` on the native side.
    function _orderbookSwap(Swap calldata swap_, address orderbook)
        internal
        view
        returns (OrderbookSwap memory s)
    {
        s.orderbook = IHanjiOrderbook(orderbook);
        // slither-disable-next-line unused-return The pair, native side and scaling are all a swap needs.
        (
            uint256 scalingX,
            uint256 scalingY,
            address tokenX,
            address tokenY,
            bool supportsNativeEth,
            bool isTokenXWeth,,,,,,,
        ) = s.orderbook.getConfig();
        if (scalingX == 0 || scalingY == 0) {
            revert HanjiFallbackRouter__InvalidConfig();
        }
        bool nativeX = supportsNativeEth && isTokenXWeth;
        bool nativeY = supportsNativeEth && !isTokenXWeth;
        if (nativeX) tokenX = address(weth);
        if (nativeY) tokenY = address(weth);
        if (swap_.tokenIn == tokenX && swap_.tokenOut == tokenY) {
            (s.sellBase, s.scaling) = (true, scalingX);
            (s.nativeIn, s.nativeOut) = (nativeX, nativeY);
        } else if (swap_.tokenIn == tokenY && swap_.tokenOut == tokenX) {
            (s.sellBase, s.scaling) = (false, scalingY);
            (s.nativeIn, s.nativeOut) = (nativeY, nativeX);
        } else {
            revert HanjiFallbackRouter__TokenMismatch();
        }
    }
}
