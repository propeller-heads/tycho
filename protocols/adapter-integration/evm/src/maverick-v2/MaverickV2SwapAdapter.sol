// SPDX-License-Identifier: AGPL-3.0-or-later
pragma solidity ^0.8.13;

import {ISwapAdapter} from "src/interfaces/ISwapAdapter.sol";
import {
    IERC20,
    SafeERC20
} from "openzeppelin-contracts/contracts/token/ERC20/utils/SafeERC20.sol";
import {Math} from "openzeppelin-contracts/contracts/utils/math/Math.sol";
import {TickMath} from "v4-core/src/libraries/TickMath.sol";

error MaverickV2SwapAdapter__NotFactoryPool(address caller);

/// @title MaverickV2SwapAdapter
/// @notice Adapter for swapping tokens on MaverickV2 pools.
contract MaverickV2SwapAdapter is ISwapAdapter {
    using SafeERC20 for IERC20;

    /// @dev How far from the active tick a trade may go, in ticks. Bounds the
    /// gas of a swap. Liquidity beyond it is not offered, which is rare: see
    /// `limits` in the package's integration_test.tycho.yaml.
    int32 internal constant TICK_RANGE = 100;
    /// @dev A sell amount no pool can fill, small enough for the quoter to
    /// scale to 18 decimals.
    uint256 internal constant UNFILLABLE_AMOUNT = 1 << 127;
    /// @dev The current price is quoted from this fraction of what the pool can
    /// fill: small enough to stay near the price before a trade.
    uint256 internal constant PRICE_PROBE_DIVISOR = 1000;
    /// @dev The units a quote needs on each side to be used as a price. The
    /// pool rounds the output down and, when it runs out of liquidity, the
    /// input up, which then costs at most 0.1%.
    uint256 internal constant MIN_PRICE_UNITS = 1000;
    /// @dev The output over which a marginal price is measured. Rounding both
    /// ends of it costs about 0.0001%.
    uint256 internal constant PRICE_STEP_OUTPUT = 1e6;
    uint256 internal constant ONE = 1e18;

    IMaverickV2Factory public immutable factory;
    IMaverickV2Quoter public immutable quoter;

    /// @param factory_ The address of the MaverickV2 factory.
    /// @param _quoter The address of the MaverickV2 quoter.
    constructor(address factory_, address _quoter) {
        factory = IMaverickV2Factory(factory_);
        quoter = IMaverickV2Quoter(_quoter);
    }

    receive() external payable {}

    /// @inheritdoc ISwapAdapter
    /// @dev At amount zero, or one that buys too little for a price of its own,
    /// this is the pool's current price. It exists also in a direction without
    /// liquidity. A small amount gets its average price instead of the marginal
    /// one, see `priceAt`. Reverts with `LimitExceeded` for an amount the pool
    /// cannot fill.
    function price(
        bytes32 poolId,
        address sellToken,
        address,
        uint256[] memory specifiedAmounts
    ) external override returns (Fraction[] memory calculatedPrices) {
        calculatedPrices = new Fraction[](specifiedAmounts.length);

        IMaverickV2Pool pool = IMaverickV2Pool(address(bytes20(poolId)));
        bool isTokenAIn = sellToken == address(pool.tokenA());

        for (uint256 i = 0; i < specifiedAmounts.length; i++) {
            calculatedPrices[i] = priceAt(pool, isTokenAIn, specifiedAmounts[i]);
        }
        return calculatedPrices;
    }

    /// @notice The marginal price after selling an amount: what the last part
    /// of it bought. The average price of an amount that buys too little to
    /// measure
    /// a part of it.
    /// @param pool The pool to calculate the price for.
    /// @param isTokenAIn Whether token A is the token sold.
    /// @param sellAmount The amount of the token to calculate the price for.
    function priceAt(IMaverickV2Pool pool, bool isTokenAIn, uint256 sellAmount)
        internal
        returns (Fraction memory)
    {
        if (sellAmount == 0) {
            return currentPrice(pool, isTokenAIn);
        }
        (uint256 amountIn, uint256 amountOut) =
            quoteSell(pool, isTokenAIn, sellAmount);
        if (amountIn < sellAmount) {
            revert LimitExceeded(settleable(pool, isTokenAIn, amountIn));
        }
        if (amountOut < MIN_PRICE_UNITS) {
            return currentPrice(pool, isTokenAIn);
        }

        // Downwards from the amount, so that it is filled also at the limit.
        uint256 step = Math.max(
            sellAmount / 100, sellAmount * PRICE_STEP_OUTPUT / amountOut
        );
        if (step > 0 && step < sellAmount) {
            (, uint256 outputBefore) =
                quoteSell(pool, isTokenAIn, sellAmount - step);
            if (amountOut >= outputBefore + MIN_PRICE_UNITS) {
                return Fraction(amountOut - outputBefore, step);
            }
        }
        return Fraction(amountOut, sellAmount);
    }

    /// @notice The pool's current price after its fee, in units of the bought
    /// token per unit of the sold token.
    /// @dev Quoted. In a direction with too little liquidity for that it is the
    /// inverse of the other direction's or, when that has too little as well,
    /// the price the pool stores.
    function currentPrice(IMaverickV2Pool pool, bool isTokenAIn)
        internal
        returns (Fraction memory)
    {
        (uint256 amountIn, uint256 amountOut) = quoteProbe(pool, isTokenAIn);
        if (amountOut > 0) {
            return Fraction(amountOut, amountIn);
        }
        (amountIn, amountOut) = quoteProbe(pool, !isTokenAIn);
        if (amountOut == 0) {
            return storedPrice(pool, isTokenAIn);
        }
        // The quote has the other direction's fee in it. Its inverse is above
        // the pool's price by that fee, so both fees are taken off.
        uint256 afterFees =
            (ONE - pool.fee(true)) * (ONE - pool.fee(false)) / ONE;
        return Fraction(amountIn * afterFees, amountOut * ONE);
    }

    /// @notice Quotes a small part of what the pool can fill, large enough for
    /// `MIN_PRICE_UNITS` on both sides. Returns zeros when all of it is not.
    function quoteProbe(IMaverickV2Pool pool, bool isTokenAIn)
        internal
        returns (uint256 amountIn, uint256 amountOut)
    {
        (uint256 capacity, uint256 capacityOut) =
            quoteSell(pool, isTokenAIn, UNFILLABLE_AMOUNT);
        uint256 divisor = Math.min(
            Math.min(capacity, capacityOut) / MIN_PRICE_UNITS,
            PRICE_PROBE_DIVISOR
        );
        if (divisor == 0) {
            return (0, 0);
        }
        // Rounded up, so that it buys no less than its share.
        return quoteSell(pool, isTokenAIn, capacity / divisor + 1);
    }

    /// @notice The price the pool stores, after its fee.
    /// @dev It is the price before the last swap, and a logarithm: token A per
    /// token B, both scaled to 18 decimals, is `1.0001 ** (tickSpacing *
    /// lastLogPriceD8 / 1e8)`.
    /// Derived from the state of the deployed pools;
    /// `testStoredPriceMatchesQuotes` checks it against their quotes.
    function storedPrice(IMaverickV2Pool pool, bool isTokenAIn)
        internal
        view
        returns (Fraction memory)
    {
        int256 logPriceD8 = int256(pool.getState().lastLogPriceD8)
            * int256(pool.tickSpacing());
        (uint256 scaleIn, uint256 scaleOut) = isTokenAIn
            ? (pool.tokenAScale(), pool.tokenBScale())
            : (pool.tokenBScale(), pool.tokenAScale());
        // The logarithm is of A per B, so selling A takes the inverse.
        uint256 ratioX96 = powX96(isTokenAIn ? -logPriceD8 : logPriceD8);
        uint256 afterFee = ONE - pool.fee(isTokenAIn);
        return Fraction(scaleIn * (ratioX96 * afterFee / ONE), scaleOut << 96);
    }

    /// @notice `1.0001 ** (exponentD8 / 1e8)`, with 96 fractional bits.
    /// @dev A pool's price stays within `1.0001 ** 322378` and its inverse, so
    /// the square of its root fits.
    function powX96(int256 exponentD8) internal pure returns (uint256) {
        uint256 sqrtPriceX96 =
            TickMath.getSqrtPriceAtTick(int24(exponentD8 / 1e8));
        // The fractional part, linear in the exponent: ln(1.0001) = 9.9995e-5.
        // Within one step of 0.01% the error is under 1e-8.
        uint256 fraction = uint256(int256(ONE) + (exponentD8 % 1e8) * 999950);
        return ((sqrtPriceX96 * sqrtPriceX96) >> 96) * fraction / ONE;
    }

    /// @notice What selling `amount` consumes and returns within `TICK_RANGE`.
    /// @dev `amountIn` is less than `amount` when the pool runs out of
    /// liquidity.
    function quoteSell(IMaverickV2Pool pool, bool isTokenAIn, uint256 amount)
        internal
        returns (uint256 amountIn, uint256 amountOut)
    {
        (amountIn, amountOut,) = quoter.calculateSwap(
            pool,
            uint128(Math.min(amount, UNFILLABLE_AMOUNT)),
            isTokenAIn,
            false,
            tickLimitFor(pool, isTokenAIn)
        );
    }

    /// @notice The largest amount that is filled entirely, given what the pool
    /// consumed of a larger one.
    /// @dev The pool counts in 18 decimals. For a token with fewer it rounds
    /// the consumed amount up, so that amount itself leaves a remainder.
    function settleable(IMaverickV2Pool pool, bool isTokenAIn, uint256 consumed)
        internal
        view
        returns (uint256)
    {
        uint256 scale = isTokenAIn ? pool.tokenAScale() : pool.tokenBScale();
        return scale > 1 && consumed > 0 ? consumed - 1 : consumed;
    }

    function tickLimitFor(IMaverickV2Pool pool, bool isTokenAIn)
        internal
        view
        returns (int32)
    {
        int32 activeTick = pool.getState().activeTick;
        return isTokenAIn ? activeTick + TICK_RANGE : activeTick - TICK_RANGE;
    }

    /// @inheritdoc ISwapAdapter
    /// @dev Reverts with `LimitExceeded` when the pool cannot fill the whole
    /// amount: the pool itself fills what it can and reports success, while a
    /// swap without a tick limit reverts. Of a token with fewer than 18
    /// decimals one unit above the sell limit is still accepted here, see
    /// `settleable`.
    function swap(
        bytes32 poolId,
        address sellToken,
        address,
        OrderSide side,
        uint256 specifiedAmount
    ) external override returns (Trade memory trade) {
        if (specifiedAmount == 0) {
            return trade;
        }

        IMaverickV2Pool pool = IMaverickV2Pool(address(bytes20(poolId)));
        bool isTokenAIn = sellToken == address(pool.tokenA());
        bool isBuy = side == OrderSide.Buy;
        uint256 gasBefore = gasleft();

        (uint256 amountIn, uint256 amountOut) = pool.swap(
            msg.sender,
            IMaverickV2Pool.SwapParams({
                amount: specifiedAmount,
                tokenAIn: isTokenAIn,
                exactOutput: isBuy,
                tickLimit: tickLimitFor(pool, isTokenAIn)
            }),
            // Who pays, read by the callback.
            abi.encode(msg.sender)
        );
        trade.gasUsed = gasBefore - gasleft();

        if (isBuy && amountOut < specifiedAmount) {
            revert LimitExceeded(amountOut);
        }
        if (!isBuy && amountIn < specifiedAmount) {
            revert LimitExceeded(settleable(pool, isTokenAIn, amountIn));
        }
        trade.calculatedAmount = isBuy ? amountIn : amountOut;
        trade.price = priceAfterSwap(pool, isTokenAIn, amountIn);
        return trade;
    }

    /// @notice The current price after a swap that sold `amountSold`.
    /// @dev Quoted from a part of that amount: measuring first what the pool
    /// can still fill would walk its ticks once more on every simulated swap.
    function priceAfterSwap(
        IMaverickV2Pool pool,
        bool isTokenAIn,
        uint256 amountSold
    ) internal returns (Fraction memory) {
        uint256 probe = amountSold / PRICE_PROBE_DIVISOR;
        if (probe > 0) {
            (uint256 amountIn, uint256 amountOut) =
                quoteSell(pool, isTokenAIn, probe);
            // Of a probe filled in part the consumed input is rounded up.
            if (amountIn == probe && amountOut >= MIN_PRICE_UNITS) {
                return Fraction(amountOut, amountIn);
            }
        }
        return currentPrice(pool, isTokenAIn);
    }

    /// @notice MaverickV2SwapCallback is the callback function for MaverickV2
    /// pools.
    /// @param tokenIn The token being swapped.
    /// @param amountIn The amount of the token being swapped.
    /// @param data The data passed to the callback.
    function maverickV2SwapCallback(
        IERC20 tokenIn,
        uint256 amountIn,
        uint256,
        bytes calldata data
    ) external {
        if (!factory.isFactoryPool(IMaverickV2Pool(msg.sender))) {
            revert MaverickV2SwapAdapter__NotFactoryPool(msg.sender);
        }
        address payer = abi.decode(data, (address));
        tokenIn.safeTransferFrom(payer, msg.sender, amountIn);
    }

    /// @inheritdoc ISwapAdapter
    /// @dev The sell limit is the largest amount the pool fills within
    /// `TICK_RANGE`. All of it settles without a tick limit too, which is how
    /// the executor swaps. When no liquidity lies further out, a larger amount
    /// makes the pool search empty ticks until it runs out of gas. Both limits
    /// are zero in a direction the pool has no liquidity for.
    function getLimits(bytes32 poolId, address sellToken, address)
        external
        override
        returns (uint256[] memory limits)
    {
        limits = new uint256[](2);
        IMaverickV2Pool pool = IMaverickV2Pool(address(bytes20(poolId)));
        bool isTokenAIn = sellToken == address(pool.tokenA());

        // Of an amount it cannot fill the pool consumes all it can.
        (uint256 consumed,) = quoteSell(pool, isTokenAIn, UNFILLABLE_AMOUNT);
        uint256 sellLimit = settleable(pool, isTokenAIn, consumed);
        if (sellLimit == 0) {
            return limits;
        }
        (, uint256 buyLimit) = quoteSell(pool, isTokenAIn, sellLimit);
        if (buyLimit == 0) {
            return limits;
        }
        limits[0] = sellLimit;
        limits[1] = buyLimit;
    }

    /// @inheritdoc ISwapAdapter
    /// @dev Without `MarginalPrice`: the price at zero is itself quoted from a
    /// small amount, so it is not strictly above the price of a small trade.
    function getCapabilities(bytes32, address, address)
        external
        pure
        override
        returns (Capability[] memory capabilities)
    {
        capabilities = new Capability[](4);
        capabilities[0] = Capability.SellOrder;
        capabilities[1] = Capability.BuyOrder;
        capabilities[2] = Capability.PriceFunction;
        capabilities[3] = Capability.HardLimits;
    }

    /// @inheritdoc ISwapAdapter
    function getTokens(bytes32 poolId)
        external
        view
        override
        returns (address[] memory tokens)
    {
        tokens = new address[](2);
        IMaverickV2Pool pool = IMaverickV2Pool(address(bytes20(poolId)));
        tokens[0] = address(pool.tokenA());
        tokens[1] = address(pool.tokenB());
    }

    /// @inheritdoc ISwapAdapter
    function getPoolIds(uint256 offset, uint256 limit)
        external
        view
        override
        returns (bytes32[] memory ids)
    {
        IMaverickV2Pool[] memory pools = factory.lookup(offset, offset + limit);
        ids = new bytes32[](pools.length);
        for (uint256 i = 0; i < pools.length; i++) {
            ids[i] = bytes20((address(pools[i])));
        }
    }
}

interface IMaverickV2Pool {
    struct SwapParams {
        uint256 amount;
        bool tokenAIn;
        bool exactOutput;
        int32 tickLimit;
    }

    struct State {
        uint128 reserveA;
        uint128 reserveB;
        int64 lastTwaD8;
        int64 lastLogPriceD8;
        uint40 lastTimestamp;
        int32 activeTick;
        bool isLocked;
        uint32 binCounter;
        uint8 protocolFeeRatioD3;
    }

    function fee(bool tokenAIn) external view returns (uint256);
    function tickSpacing() external view returns (uint256);
    function tokenAScale() external view returns (uint256);
    function tokenBScale() external view returns (uint256);
    function tokenA() external view returns (IERC20);
    function tokenB() external view returns (IERC20);
    function getState() external view returns (State memory);
    function swap(
        address recipient,
        SwapParams memory params,
        bytes calldata data
    ) external returns (uint256 amountIn, uint256 amountOut);
}

interface IMaverickV2Factory {
    function isFactoryPool(IMaverickV2Pool pool) external view returns (bool);

    function lookup(uint256 startIndex, uint256 endIndex)
        external
        view
        returns (IMaverickV2Pool[] memory pools);
}

interface IMaverickV2Quoter {
    function calculateSwap(
        IMaverickV2Pool pool,
        uint128 amount,
        bool tokenAIn,
        bool exactOutput,
        int32 tickLimit
    )
        external
        returns (uint256 amountIn, uint256 amountOut, uint256 gasEstimate);
}
