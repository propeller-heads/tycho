// SPDX-License-Identifier: LicenseRef-Fynd-License-1.1
pragma solidity ^0.8.26;

/// @dev From Hanji's aggregator documentation
///      (docs.hanji.io/for-developers/liquidity-source-integration). The proxy orderbooks' shells
///      are verified on Sourcify; the implementations behind them are not.
///      Prices are `uint72`: the contract-API page's `uint56 price` is stale, and only the
///      `uint72` selectors (0xf513ef4c, 0xad73d32e) exist on the Base implementations.
interface IHanjiOrderbook {
    function getConfig()
        external
        view
        returns (
            uint256 scalingFactorTokenX,
            uint256 scalingFactorTokenY,
            address tokenX,
            address tokenY,
            bool supportsNativeEth,
            bool isTokenXWeth,
            address askTrie,
            address bidTrie,
            uint64 adminCommissionRate,
            uint64 totalAggressiveCommissionRate,
            uint64 totalPassiveCommissionRate,
            uint64 passiveOrderPayoutRate,
            bool shouldInvokeOnTrade
        );

    function placeOrder(
        bool isAsk,
        uint128 quantity,
        uint72 price,
        uint128 maxCommission,
        bool marketOnly,
        bool postOnly,
        bool transferExecutedTokens,
        uint256 expires
    )
        external
        payable
        returns (
            uint64 orderId,
            uint128 executedShares,
            uint128 executedValue,
            uint128 aggressiveFee
        );

    function placeMarketOrderWithTargetValue(
        bool isAsk,
        uint128 targetTokenYValue,
        uint72 price,
        uint128 maxCommission,
        bool transferExecutedTokens,
        uint256 expires
    )
        external
        payable
        returns (
            uint128 executedShares,
            uint128 executedValue,
            uint128 aggressiveFee
        );
}

/// @title HanjiOrders
/// @notice An exact-input market order on a Hanji proxy orderbook: selling token X (the base) with
/// the orderbook's `placeOrder`, buying it with its `placeMarketOrderWithTargetValue`.
/// @dev The orderbook fills whole shares: selling X spends the input rounded down to a multiple of
/// `scalingFactorTokenX`, and buying X spends the value of the shares it buys plus their fee, at
/// most the input rounded down to a multiple of `scalingFactorTokenY`. It pulls only what it
/// fills, refunds native ETH it does not spend to its caller, and sends the output to its caller.
/// It does not revert when its book cannot fill the input, so `fill` does: a sell must fill every
/// share, and a buy must leave unspent less than the cost of `_MAX_UNSPENT_SHARES` more shares at
/// the fill's average price. What a fill leaves unspent is therefore less than one share of a
/// sell's input, and less than the cost of two shares of a buy's.
library HanjiOrders {
    error HanjiOrders__InvalidConfig();
    error HanjiOrders__TokenMismatch();
    error HanjiOrders__AmountTooLarge();
    error HanjiOrders__NothingFilled();
    /// @param executedShares The shares the sell filled.
    /// @param shares The shares the sell asked for.
    error HanjiOrders__PartialSell(uint256 executedShares, uint256 shares);
    /// @param spent The token Y value the buy spent, fee included.
    /// @param target The token Y value the buy could spend.
    error HanjiOrders__PartialBuy(uint256 spent, uint256 target);

    /// @dev The lowest price a sell accepts: any bid fills.
    uint72 private constant _MIN_PRICE = 1;
    /// @dev The highest price a buy accepts: any ask fills. Prices carry at most six significant
    ///      digits, and the largest the orderbooks accept is 999,999e15: 1e21 reverts with
    ///      InvalidPriceRange (0x47ebe172). The price range check is the CLOB's, shared by every
    ///      market.
    uint72 private constant _MAX_PRICE = 999_999e15;
    /// @dev How many shares' cost, at the fill's average price, a buy may leave unspent: see
    ///      `_requireBuyFilled`.
    uint256 private constant _MAX_UNSPENT_SHARES = 2;

    /// @dev One order as the swap's tokens and the orderbook's config describe it.
    struct Order {
        IHanjiOrderbook orderbook;
        bool sellBase;
        /// Atoms of the input token per unit the orderbook takes for it.
        uint256 scaling;
        bool nativeIn;
        bool nativeOut;
    }

    /// @dev The order that swaps `tokenIn` for `tokenOut` on `orderbook`, checked against the
    ///      orderbook's config: the tokens must be the market's pair, in either direction, with
    ///      `nativeToken` naming the side that trades native ETH.
    function order(
        IHanjiOrderbook orderbook,
        address tokenIn,
        address tokenOut,
        address nativeToken
    ) internal view returns (Order memory o) {
        o.orderbook = orderbook;
        // slither-disable-next-line unused-return The pair, native side and scaling are all an order needs.
        (
            uint256 scalingX,
            uint256 scalingY,
            address tokenX,
            address tokenY,
            bool supportsNativeEth,
            bool isTokenXWeth,,,,,,,
        ) = orderbook.getConfig();
        if (scalingX == 0 || scalingY == 0) {
            revert HanjiOrders__InvalidConfig();
        }
        bool nativeX = supportsNativeEth && isTokenXWeth;
        bool nativeY = supportsNativeEth && !isTokenXWeth;
        if (nativeX) tokenX = nativeToken;
        if (nativeY) tokenY = nativeToken;
        if (tokenIn == tokenX && tokenOut == tokenY) {
            (o.sellBase, o.scaling) = (true, scalingX);
            (o.nativeIn, o.nativeOut) = (nativeX, nativeY);
        } else if (tokenIn == tokenY && tokenOut == tokenX) {
            (o.sellBase, o.scaling) = (false, scalingY);
            (o.nativeIn, o.nativeOut) = (nativeY, nativeX);
        } else {
            revert HanjiOrders__TokenMismatch();
        }
    }

    /// @dev `amountIn` in the units the orderbook counts it in: shares of token X when selling,
    ///      units of token Y value when buying.
    function toUnits(Order memory o, uint256 amountIn)
        internal
        pure
        returns (uint256 units)
    {
        units = amountIn / o.scaling;
        if (units > type(uint128).max) revert HanjiOrders__AmountTooLarge();
    }

    /// @dev The input `units` whole units are, in atoms: what the orderbook can take.
    function spendable(Order memory o, uint256 units)
        internal
        pure
        returns (uint256)
    {
        return units * o.scaling;
    }

    /// @dev Places the market order for `units` and reverts unless its fill passes the checks: a
    ///      sell must fill all `units` shares, and a buy must spend all but less than two shares'
    ///      cost of `units` value. A native input goes along as `msg.value`, rounded down to
    ///      whole units, so the orderbook refunds nothing for the rounding. The orderbook pulls an
    ///      ERC20 input from, and sends the output to, the calling contract.
    function fill(Order memory o, uint256 units) internal {
        // The orderbook is the one the swap names; the TychoRouter's minAmountOut checks what
        // comes back for the native input sent to it.
        uint256 nativeValue = o.nativeIn ? spendable(o, units) : 0;
        // The orderbook requires expires > block.timestamp, so this is "now"; the TychoRouter's
        // minAmountOut is the price check.
        uint256 expires = block.timestamp + 1;
        if (o.sellBase) {
            // The commission is uncapped: the simulation prices it from the orderbook's rate.
            // slither-disable-next-line unused-return Only the executed shares are checked; the caller measures the output.
            (, uint128 executedShares,,) = o.orderbook
            .placeOrder{value: nativeValue}(
                true,
                // forge-lint: disable-next-line(unsafe-typecast) `toUnits` checks it against uint128.
                uint128(units),
                _MIN_PRICE,
                type(uint128).max,
                true,
                false,
                true,
                expires
            );
            _requireSellFilled(executedShares, units);
        } else {
            (
                uint128 executedShares,
                uint128 executedValue,
                uint128 aggressiveFee
            ) = o.orderbook.placeMarketOrderWithTargetValue{value: nativeValue}(
                false,
                // forge-lint: disable-next-line(unsafe-typecast) `toUnits` checks it against uint128.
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

    /// @dev A sell must fill every share it asked for.
    function _requireSellFilled(uint256 executedShares, uint256 shares)
        private
        pure
    {
        if (executedShares == 0) revert HanjiOrders__NothingFilled();
        if (executedShares < shares) {
            revert HanjiOrders__PartialSell(executedShares, shares);
        }
    }

    /// @dev A buy must leave unspent less than the cost of `_MAX_UNSPENT_SHARES` more shares at
    ///      the fill's average price. Whole-share rounding leaves less than one share at the
    ///      marginal price, which within a book's spread stays under two at the average; a book
    ///      that ran out leaves more.
    function _requireBuyFilled(
        uint256 executedShares,
        uint256 spent,
        uint256 target
    ) private pure {
        if (executedShares == 0) {
            revert HanjiOrders__NothingFilled();
        }
        // Hanji's orderbook spends at most the target; one that reports more reverts here.
        uint256 unspent = target - spent;
        // Both sides of `unspent < _MAX_UNSPENT_SHARES * (spent / executedShares)`, multiplied by
        // the share count to keep the division out.
        uint256 unspentTimesShares = unspent * executedShares;
        uint256 allowedTimesShares = _MAX_UNSPENT_SHARES * spent;
        if (unspentTimesShares >= allowedTimesShares) {
            revert HanjiOrders__PartialBuy(spent, target);
        }
    }
}
