// SPDX-License-Identifier: AGPL-3.0-or-later
pragma solidity ^0.8.13;

import "./AdapterTest.sol";
import "forge-std/Test.sol";
import "src/interfaces/ISwapAdapterTypes.sol";
import "src/libraries/FractionMath.sol";
import "src/maverick-v2/MaverickV2SwapAdapter.sol";

/// Exposes the price a pool stores, which `price` reaches only for empty pools.
contract MaverickV2SwapAdapterExposed is MaverickV2SwapAdapter {
    constructor(address factory_, address quoter_)
        MaverickV2SwapAdapter(factory_, quoter_)
    {}

    function exposedStoredPrice(address pool, bool isTokenAIn)
        external
        view
        returns (Fraction memory)
    {
        return storedPrice(IMaverickV2Pool(pool), isTokenAIn);
    }

    function exposedPowD18(int256 exponentD8) external pure returns (uint256) {
        return powX96(exponentD8) * 1e18 >> 96;
    }
}

contract MaverickV2SwapAdapterTest is AdapterTest {
    using FractionMath for Fraction;
    using EfficientERC20 for IERC20;

    MaverickV2SwapAdapterExposed adapter;
    address constant WETH = 0xC02aaA39b223FE8D0A0e5C4F27eAD9083C756Cc2;
    address constant QUOTER = 0xb40AfdB85a07f37aE217E7D6462e609900dD8D7A;
    address constant FACTORY = 0x0A7e848Aca42d879EF06507Fca0E7b33A0a63c1e;
    address constant USDC = 0xA0b86991c6218b36c1d19D4a2e9Eb0cE3606eB48;
    address constant GHO = 0x40D16FC0246aD3160Ccc09B8D0D3A2cD28aE6C2f;
    address constant GHO_USDC_POOL = 0x14Cf6D2Fe3E1B326114b07d22A6F6bb59e346c67;

    address constant USDC_WETH_POOL =
        0xEB1da432D5C1a9FDF52aA5D37698f34706F91397;
    address constant ONE_SIDED_POOL =
        0x42681C71e1DDe3214EC618d971F03F7B5B322c5c;
    address constant EMPTY_POOL = 0x944cd6142D2834bE243c773e1Da7d40A2e25D0eA;

    address constant EZETH_WETH_POOL =
        0xb72D7B30e7C1B1b002c1D400b8cbf1D16Fb12942;

    uint256 constant TEST_ITERATIONS = 10;

    uint256 constant GHO_BALANCE = 100_000 * 1e18;
    uint256 constant USDC_BALANCE = 100_000 * 1e6;

    /// The gas the simulation engine gives one call of the adapter.
    uint256 constant ENGINE_GAS = 8_000_000;
    uint256 constant LATE_BLOCK = 26580089;

    function forkAt(uint256 blockNumber) internal {
        vm.createSelectFork(vm.rpcUrl("mainnet"), blockNumber);
        adapter = new MaverickV2SwapAdapterExposed(FACTORY, QUOTER);
    }

    function setUp() public {
        forkAt(22096000);

        vm.label(address(adapter), "MaverickV2SwapAdapter");
        vm.label(WETH, "WETH");
        vm.label(QUOTER, "Quoter");
        vm.label(FACTORY, "Factory");
        vm.label(USDC, "USDC");
        vm.label(GHO, "GHO");
        vm.label(GHO_USDC_POOL, "GHO_USDC_POOL");
    }

    function testPriceFuzz(uint256 amount0, uint256 amount1) public {
        bytes32 pair = bytes32(bytes20(GHO_USDC_POOL));
        uint256[] memory limits = adapter.getLimits(pair, GHO, USDC);
        vm.assume(amount0 < limits[0]);
        vm.assume(amount1 < limits[0]);
        vm.assume(amount0 > 1e16);
        vm.assume(amount1 > 1e16);

        uint256[] memory amounts = new uint256[](2);
        amounts[0] = amount0;
        amounts[1] = amount1;

        Fraction[] memory prices = adapter.price(pair, GHO, USDC, amounts);

        for (uint256 i = 0; i < prices.length; i++) {
            assertGt(prices[i].numerator, 0);
            assertGt(prices[i].denominator, 0);
        }
    }

    function testPrice() public {
        bytes32 pair = bytes32(bytes20(GHO_USDC_POOL));
        uint256[] memory amounts = new uint256[](1);
        amounts[0] = 10e18; // 10 GHO

        Fraction[] memory prices = adapter.price(pair, GHO, USDC, amounts);

        assertEq(prices.length, 1);
        assertGt(
            prices[0].numerator, 0, "Price numerator should be greater than 0"
        );
        assertGt(
            prices[0].denominator,
            0,
            "Price denominator should be greater than 0"
        );
    }

    function testPriceDecreasing() public {
        bytes32 pair = bytes32(bytes20(GHO_USDC_POOL));
        uint256 limit = adapter.getLimits(pair, GHO, USDC)[0];
        uint256[] memory amounts = new uint256[](TEST_ITERATIONS);

        for (uint256 i = 0; i < TEST_ITERATIONS; i++) {
            amounts[i] = limit * (i + 1) / TEST_ITERATIONS;
        }

        Fraction[] memory prices = adapter.price(pair, GHO, USDC, amounts);

        for (uint256 i = 0; i < TEST_ITERATIONS - 1; i++) {
            assertGe(prices[i].compareFractions(prices[i + 1]), 1); // same bin
            // price are same
            assertGt(prices[i].denominator, 0);
            assertGt(prices[i + 1].denominator, 0);
        }
    }

    function testSwapSell() public {
        bytes32 pair = bytes32(bytes20(GHO_USDC_POOL));
        uint256 amount = 10e18; // 10 GHO

        deal(GHO, address(this), GHO_BALANCE);
        deal(USDC, address(this), USDC_BALANCE);

        // Approve adapter to spend WETH
        vm.prank(address(this));
        IERC20(GHO).approve(address(adapter), amount);

        Trade memory trade =
            adapter.swap(pair, GHO, USDC, OrderSide.Sell, amount);

        assertGt(
            trade.calculatedAmount,
            0,
            "Calculated amount should be greater than 0"
        );
        assertGt(
            trade.price.numerator, 0, "Price numerator should be greater than 0"
        );
        assertGt(
            trade.price.denominator,
            0,
            "Price denominator should be greater than 0"
        );
        assertGt(trade.gasUsed, 0, "Gas used should be greater than 0");
    }

    function testSwapBuy() public {
        bytes32 pair = bytes32(bytes20(GHO_USDC_POOL));
        uint256 amount = 100e18; // buy 100 GHO

        deal(GHO, address(this), GHO_BALANCE);
        deal(USDC, address(this), USDC_BALANCE);

        // Approve adapter to spend USDC
        vm.prank(address(this));
        IERC20(USDC).approve(address(adapter), USDC_BALANCE);

        Trade memory trade =
            adapter.swap(pair, USDC, GHO, OrderSide.Buy, amount);

        assertGt(
            trade.calculatedAmount,
            0,
            "Calculated amount should be greater than 0"
        );
        assertGt(
            trade.price.numerator, 0, "Price numerator should be greater than 0"
        );
        assertGt(
            trade.price.denominator,
            0,
            "Price denominator should be greater than 0"
        );
        assertGt(trade.gasUsed, 0, "Gas used should be greater than 0");
    }

    function testSwapFuzz(uint256 specifiedAmount, bool isBuy) public {
        OrderSide side = isBuy ? OrderSide.Buy : OrderSide.Sell;

        bytes32 pair = bytes32(bytes20(GHO_USDC_POOL));
        uint256[] memory limits = adapter.getLimits(pair, GHO, USDC);

        if (side == OrderSide.Buy) {
            // specify buy usdc amount
            vm.assume(specifiedAmount < limits[1]);

            deal(GHO, address(this), type(uint256).max);
            IERC20(GHO).approve(address(adapter), type(uint256).max);
        } else {
            // specify sell gho amount
            vm.assume(specifiedAmount < limits[0]);

            deal(GHO, address(this), specifiedAmount);
            IERC20(GHO).approve(address(adapter), specifiedAmount);
        }

        uint256 usdc_balance = IERC20(USDC).balanceOf(address(this));
        uint256 gho_balance = IERC20(GHO).balanceOf(address(this));

        Trade memory trade =
            adapter.swap(pair, GHO, USDC, side, specifiedAmount);

        if (trade.calculatedAmount > 0) {
            if (side == OrderSide.Buy) {
                assertEq(
                    specifiedAmount,
                    IERC20(USDC).balanceOf(address(this)) - usdc_balance
                );
                assertEq(
                    trade.calculatedAmount,
                    gho_balance - IERC20(GHO).balanceOf(address(this))
                );
            } else {
                assertEq(
                    specifiedAmount,
                    gho_balance - IERC20(GHO).balanceOf(address(this))
                );
                assertEq(
                    trade.calculatedAmount,
                    IERC20(USDC).balanceOf(address(this)) - usdc_balance
                );
            }
        }
    }

    function testSwapSellIncreasing() public {
        executeIncreasingSwaps(OrderSide.Sell);
    }

    function testSwapBuyIncreasing() public {
        executeIncreasingSwaps(OrderSide.Buy);
    }

    function executeIncreasingSwaps(OrderSide side) internal {
        bytes32 pair = bytes32(bytes20(GHO_USDC_POOL));

        uint256[] memory amounts = new uint256[](TEST_ITERATIONS);
        for (uint256 i = 0; i < TEST_ITERATIONS; i++) {
            if (side == OrderSide.Sell) {
                amounts[i] = 100 * (i + 1) * 10 ** 6; // specify sell usdc
            } else {
                amounts[i] = 100 * (i + 1) * 10 ** 18; // specify buy gho
            }
        }

        deal(GHO, address(this), GHO_BALANCE);
        deal(USDC, address(this), USDC_BALANCE);

        Trade[] memory trades = new Trade[](TEST_ITERATIONS);
        uint256 beforeSwap;
        for (uint256 i = 0; i < TEST_ITERATIONS; i++) {
            beforeSwap = vm.snapshot();

            IERC20(USDC).approve(address(adapter), USDC_BALANCE);

            trades[i] = adapter.swap(pair, USDC, GHO, side, amounts[i]);
            vm.revertTo(beforeSwap);
        }

        for (uint256 i = 1; i < TEST_ITERATIONS - 1; i++) {
            assertLe(trades[i].calculatedAmount, trades[i + 1].calculatedAmount);
            assertLe(trades[i].gasUsed, trades[i + 1].gasUsed);
            assertEq(trades[i].price.compareFractions(trades[i + 1].price), 1);
        }
    }

    function testGetCapabilities() public view {
        bytes32 pair = bytes32(bytes20(GHO_USDC_POOL));
        Capability[] memory capabilities =
            adapter.getCapabilities(pair, GHO, USDC);

        assertEq(capabilities.length, 4);
        assertEq(uint256(capabilities[0]), uint256(Capability.SellOrder));
        assertEq(uint256(capabilities[1]), uint256(Capability.BuyOrder));
        assertEq(uint256(capabilities[2]), uint256(Capability.PriceFunction));
        assertEq(uint256(capabilities[3]), uint256(Capability.HardLimits));
    }

    function testGetTokens() public view {
        bytes32 pair = bytes32(bytes20(GHO_USDC_POOL));
        address[] memory tokens = adapter.getTokens(pair);

        assertEq(tokens.length, 2);
        assertEq(tokens[0], GHO);
        assertEq(tokens[1], USDC);
    }

    function testGetPoolIds() public view {
        uint256 offset = 0;
        uint256 limit = 10;
        bytes32[] memory poolIds = adapter.getPoolIds(offset, limit);

        assertLe(
            poolIds.length,
            limit,
            "Number of pool IDs should be less than or equal to limit"
        );
        if (poolIds.length > 0) {
            assertGt(uint256(poolIds[0]), 0, "Pool ID should be greater than 0");
        }
    }

    function testMavV2PoolBehaviour() public {
        bytes32[] memory poolIds = new bytes32[](1);
        poolIds[0] = bytes32(bytes20(GHO_USDC_POOL));
        runPoolBehaviourTest(adapter, poolIds);
    }

    // ------------------------------------------------------------- the limits

    function idOf(address pool) internal pure returns (bytes32) {
        return bytes32(bytes20(pool));
    }

    function tokensOf(address pool, bool isTokenAIn)
        internal
        view
        returns (address sellToken, address buyToken)
    {
        address tokenA = address(IMaverickV2Pool(pool).tokenA());
        address tokenB = address(IMaverickV2Pool(pool).tokenB());
        return isTokenAIn ? (tokenA, tokenB) : (tokenB, tokenA);
    }

    function priceOf(address pool, bool isTokenAIn, uint256 amount)
        internal
        returns (uint256)
    {
        (address sellToken, address buyToken) = tokensOf(pool, isTokenAIn);
        uint256[] memory amounts = new uint256[](1);
        amounts[0] = amount;
        return fractionToInt(
            adapter.price{gas: ENGINE_GAS}(
                idOf(pool), sellToken, buyToken, amounts
            )[0]
        );
    }

    function limitsOf(address pool, bool isTokenAIn)
        internal
        returns (uint256[] memory)
    {
        (address sellToken, address buyToken) = tokensOf(pool, isTokenAIn);
        return
            adapter.getLimits{gas: ENGINE_GAS}(idOf(pool), sellToken, buyToken);
    }

    function sell(address pool, bool isTokenAIn, uint256 amount)
        internal
        returns (Trade memory)
    {
        (address sellToken, address buyToken) = tokensOf(pool, isTokenAIn);
        deal(sellToken, address(this), amount);
        IERC20(sellToken).forceApprove(address(adapter), amount);
        return adapter.swap{gas: ENGINE_GAS}(
            idOf(pool), sellToken, buyToken, OrderSide.Sell, amount
        );
    }

    /// Without the fees the prices of the two directions are inverse.
    function assertInverse(
        address pool,
        uint256 priceA,
        uint256 priceB,
        uint256 tolerance
    ) internal view {
        uint256 afterFees =
            (1e18 - IMaverickV2Pool(pool).fee(true))
                * (1e18 - IMaverickV2Pool(pool).fee(false)) / 1e18;
        assertApproxEqRel(
            priceA * priceB / pricePrecision,
            afterFees * pricePrecision / 1e18,
            tolerance
        );
    }

    /// What a pool does with an amount when nothing but its liquidity stops the
    /// swap, which is how MaverickV2Executor calls it.
    function quoteWithoutTickLimit(
        address pool,
        bool isTokenAIn,
        uint256 amount
    ) internal returns (uint256 amountIn, uint256 amountOut) {
        (amountIn, amountOut,) = IMaverickV2Quoter(QUOTER)
        .calculateSwap{gas: 30_000_000}(
            IMaverickV2Pool(pool),
            uint128(amount),
            isTokenAIn,
            false,
            isTokenAIn ? type(int32).max : type(int32).min
        );
    }

    /// A swap of the sell limit settles for the quoted amount, also without a
    /// tick limit, and more than the pool consumes is refused by `swap` and
    /// `price`. Every call fits the gas the engine gives it.
    function checkLimit(address pool, bool isTokenAIn)
        internal
        returns (uint256 sellLimit)
    {
        bytes32 id = idOf(pool);
        (address sellToken, address buyToken) = tokensOf(pool, isTokenAIn);
        uint256[] memory limits = limitsOf(pool, isTokenAIn);
        sellLimit = limits[0];
        assertGt(priceOf(pool, isTokenAIn, 0), 0, "no price at zero");
        if (sellLimit == 0) {
            assertEq(limits[1], 0, "one limit without the other");
            return 0;
        }

        (uint256 amountIn, uint256 amountOut) =
            quoteWithoutTickLimit(pool, isTokenAIn, sellLimit);
        assertEq(amountIn, sellLimit, "the pool does not fill the limit");
        assertEq(amountOut, limits[1], "the buy limit is not what is received");

        // For a token with fewer than 18 decimals the pool consumes one unit
        // more, by rounding up. Anything above is more than it can fill.
        uint256 scale = isTokenAIn
            ? IMaverickV2Pool(pool).tokenAScale()
            : IMaverickV2Pool(pool).tokenBScale();
        uint256 tooMuch = sellLimit + (scale > 1 ? 2 : 1);
        deal(sellToken, address(this), tooMuch);
        IERC20(sellToken).forceApprove(address(adapter), type(uint256).max);

        uint256 state = vm.snapshot();
        uint256 balance = IERC20(buyToken).balanceOf(address(this));
        Trade memory trade = adapter.swap{gas: ENGINE_GAS}(
            id, sellToken, buyToken, OrderSide.Sell, sellLimit
        );
        assertEq(trade.calculatedAmount, amountOut, "quote differs");
        assertEq(
            IERC20(buyToken).balanceOf(address(this)) - balance,
            amountOut,
            "received differs"
        );
        assertGt(trade.price.numerator, 0, "no price after the swap");
        assertGt(trade.price.denominator, 0, "no price after the swap");
        vm.revertTo(state);

        bytes memory refusal =
            abi.encodeWithSelector(LimitExceeded.selector, sellLimit);
        vm.expectRevert(refusal);
        adapter.swap{gas: ENGINE_GAS}(
            id, sellToken, buyToken, OrderSide.Sell, tooMuch
        );
        uint256[] memory amounts = new uint256[](1);
        amounts[0] = tooMuch;
        vm.expectRevert(refusal);
        adapter.price{gas: ENGINE_GAS}(id, sellToken, buyToken, amounts);
    }

    function testLimitAtSeveralBlocks() public {
        uint256[4] memory blocks =
            [uint256(20534419), 22096000, 24106173, LATE_BLOCK];
        for (uint256 i = 0; i < blocks.length; i++) {
            forkAt(blocks[i]);
            assertGt(checkLimit(GHO_USDC_POOL, true), 0);
            assertGt(checkLimit(GHO_USDC_POOL, false), 0);
            assertGt(checkLimit(USDC_WETH_POOL, true), 0);
            // At the second block the pool holds 0.003 USDC but pays out none
            // of it: it takes a little WETH for nothing.
            uint256 limit = checkLimit(USDC_WETH_POOL, false);
            assertEq(limit == 0, i == 1);
        }
    }

    /// 162 WETH against 10 ezETH, and a hundred blocks later no ezETH at all.
    function testLargePool() public {
        forkAt(20332370);
        assertGt(checkLimit(EZETH_WETH_POOL, true), 160 ether);
        assertGt(checkLimit(EZETH_WETH_POOL, false), 9 ether);

        forkAt(20332470);
        assertGt(checkLimit(EZETH_WETH_POOL, true), 170 ether);
        assertEq(checkLimit(EZETH_WETH_POOL, false), 0);
    }

    /// The pools whose quotes walk the most liquidity.
    function testDensePoolsFitTheEngineGas() public {
        forkAt(LATE_BLOCK);
        assertGt(
            checkLimit(0x6efaD5F7EC1D267c66B1b582b89B2EC32a36d57a, true), 0
        );
        assertGt(
            checkLimit(0x31373595F40Ea48a7aAb6CBCB0d377C6066E2dCA, true), 0
        );
        assertGt(
            checkLimit(0x31373595F40Ea48a7aAb6CBCB0d377C6066E2dCA, false), 0
        );
    }

    function testAmountUpToTheLimitSettles(uint256 amount, bool isTokenAIn)
        public
    {
        amount = bound(amount, 1, limitsOf(GHO_USDC_POOL, isTokenAIn)[0]);
        (uint256 amountIn, uint256 amountOut) =
            quoteWithoutTickLimit(GHO_USDC_POOL, isTokenAIn, amount);
        assertEq(amountIn, amount);
        assertEq(
            sell(GHO_USDC_POOL, isTokenAIn, amount).calculatedAmount, amountOut
        );
    }

    function testBuyOfMoreThanThePoolHoldsIsRefused() public {
        bytes32 id = idOf(GHO_USDC_POOL);
        uint256 amount = 2 * limitsOf(GHO_USDC_POOL, false)[1];
        deal(USDC, address(this), amount);
        IERC20(USDC).forceApprove(address(adapter), type(uint256).max);
        (bool success, bytes memory reason) = address(adapter)
            .call(
                abi.encodeCall(
                    adapter.swap, (id, USDC, GHO, OrderSide.Buy, amount)
                )
            );
        assertFalse(success);
        assertEq(bytes4(reason), LimitExceeded.selector);
    }

    // ------------------------------------------------------------- the price

    /// An amount above 128 bits is refused, not cut to its low bits: those of
    /// this one are a small amount the pool would fill.
    function testPriceOfAmountAbove128BitsIsRefused() public {
        uint256[] memory amounts = new uint256[](1);
        amounts[0] = (uint256(1) << 128) + 1e18;
        uint256 limit = limitsOf(GHO_USDC_POOL, true)[0];
        vm.expectRevert(abi.encodeWithSelector(LimitExceeded.selector, limit));
        adapter.price(idOf(GHO_USDC_POOL), GHO, USDC, amounts);
    }

    /// One wei of GHO buys no USDC, and a price of zero would be a free token.
    function testPriceOfAmountThatBuysNothing() public {
        assertEq(
            priceOf(GHO_USDC_POOL, true, 1), priceOf(GHO_USDC_POOL, true, 0)
        );
    }

    /// The price after an amount is what a little more would get, so below the
    /// average of the amount, and it matches the pool a swap of it leaves.
    function testPriceIsMarginal() public {
        forkAt(20332370);
        uint256 amount = limitsOf(EZETH_WETH_POOL, true)[0] / 2;
        uint256 marginal = priceOf(EZETH_WETH_POOL, true, amount);
        Trade memory trade = sell(EZETH_WETH_POOL, true, amount);
        assertLt(marginal, trade.calculatedAmount * pricePrecision / amount);
        assertApproxEqRel(marginal, fractionToInt(trade.price), 0.0001e18);
    }

    /// This pool pays out up to 33 USDC. Measured over too few units of it the
    /// price would jump up and down between amounts this close.
    function testPriceOfSmallPoolIsSmooth() public {
        forkAt(24380425);
        uint256 limit = limitsOf(USDC_WETH_POOL, false)[0];
        uint256 last = type(uint256).max;
        for (uint256 i = 0; i < 20; i++) {
            uint256 current =
                priceOf(USDC_WETH_POOL, false, limit / 100 + i * limit / 1000);
            assertLt(current, last);
            last = current;
        }
    }

    /// The price at zero is the price of a small trade.
    function testCurrentPriceMatchesSmallTrade() public {
        assertApproxEqRel(
            priceOf(GHO_USDC_POOL, true, 0),
            priceOf(GHO_USDC_POOL, true, 1e18),
            0.0002e18
        );
        assertApproxEqRel(
            priceOf(GHO_USDC_POOL, false, 0),
            priceOf(GHO_USDC_POOL, false, 1e6),
            0.0002e18
        );
    }

    /// The price after a swap is that of the pool the swap left behind, not the
    /// one the pool stores, which is from before the swap.
    function testPriceAfterSwapIsCurrent() public {
        uint256 amount = limitsOf(GHO_USDC_POOL, false)[0] / 2;
        Trade memory trade = sell(GHO_USDC_POOL, false, amount);
        assertApproxEqRel(
            fractionToInt(trade.price), priceOf(GHO_USDC_POOL, false, 1e6), 1e13
        );
    }

    /// A swap of the limit of a token with 6 decimals leaves the pool less than
    /// one unit of it to buy, which says nothing about the price.
    function testPriceAfterSwapOfTheLimit() public {
        checkPriceAfterLimit(GHO_USDC_POOL, 22096000);
        checkPriceAfterLimit(USDC_WETH_POOL, 20396881);
    }

    function checkPriceAfterLimit(address pool, uint256 blockNumber) internal {
        for (uint256 side = 0; side < 2; side++) {
            forkAt(blockNumber);
            bool isTokenAIn = side == 0;
            Trade memory trade =
                sell(pool, isTokenAIn, limitsOf(pool, isTokenAIn)[0]);
            uint256 other = priceOf(pool, !isTokenAIn, 0);
            assertInverse(pool, fractionToInt(trade.price), other, 0.002e18);
            assertInverse(pool, priceOf(pool, isTokenAIn, 0), other, 0.002e18);
        }
    }

    /// Token A is worth more than B in one of these pools and less in the
    /// others, their tokens differ in decimals, and two have wide ticks. Each
    /// is at a block where it is liquid and its last swap was small.
    function testStoredPriceMatchesQuotes() public {
        checkStoredPrice(GHO_USDC_POOL, LATE_BLOCK);
        checkStoredPrice(0x61dBcEd93fD5e38b1c55b8451fe8d4c55C42E72C, LATE_BLOCK);
        checkStoredPrice(EZETH_WETH_POOL, 20332370);
        checkStoredPrice(USDC_WETH_POOL, 20396881);
    }

    function checkStoredPrice(address pool, uint256 blockNumber) internal {
        forkAt(blockNumber);
        for (uint256 side = 0; side < 2; side++) {
            assertApproxEqRel(
                fractionToInt(adapter.exposedStoredPrice(pool, side == 0)),
                priceOf(pool, side == 0, 0),
                0.02e18
            );
        }

        assertInverse(
            pool,
            fractionToInt(adapter.exposedStoredPrice(pool, true)),
            fractionToInt(adapter.exposedStoredPrice(pool, false)),
            2e10
        );
    }

    /// Expected values from `Decimal("1.0001") ** exponent` in Python.
    function testPowD18() public view {
        assertEq(adapter.exposedPowD18(0), 1e18);
        assertApproxEqRel(adapter.exposedPowD18(1e8), 1.0001e18, 1e8);
        assertApproxEqRel(adapter.exposedPowD18(-1e8), 999900009999000099, 1e8);
        assertApproxEqRel(
            adapter.exposedPowD18(0.5e8), 1000049998750062496, 1e10
        );
        assertApproxEqRel(
            adapter.exposedPowD18(73620.12345678e8),
            1574423212024091423752,
            1e10
        );
        assertApproxEqRel(
            adapter.exposedPowD18(322378e8),
            99999691553939191018692651608760,
            1e10
        );
    }

    /// A pool with half a dollar left is priced from a part of it, so the price
    /// stays above the average of selling to it all it can take.
    function testNearlyEmptyPoolHasCurrentPrice() public {
        forkAt(21908200);
        uint256[] memory limits = limitsOf(USDC_WETH_POOL, false);
        assertLt(limits[1], 1e6);
        assertGt(
            priceOf(USDC_WETH_POOL, false, 0),
            limits[1] * pricePrecision / limits[0]
        );
    }

    /// A pool with one token left sells only that one. The other direction has
    /// no limit but still a price, which the simulation reads for every pool.
    function testOneSidedPool() public {
        forkAt(LATE_BLOCK);
        assertEq(checkLimit(ONE_SIDED_POOL, true), 0);
        assertGt(checkLimit(ONE_SIDED_POOL, false), 0);

        assertInverse(
            ONE_SIDED_POOL,
            priceOf(ONE_SIDED_POOL, true, 0),
            priceOf(ONE_SIDED_POOL, false, 0),
            1e13
        );
    }

    /// Too little is left of this pool to quote either direction, so its price
    /// is the stored one. Without a price the simulation drops the pool.
    function testEmptyPoolHasStoredPrice() public {
        forkAt(LATE_BLOCK);
        for (uint256 side = 0; side < 2; side++) {
            assertEq(checkLimit(EMPTY_POOL, side == 0), 0);
            assertEq(
                priceOf(EMPTY_POOL, side == 0, 0),
                fractionToInt(adapter.exposedStoredPrice(EMPTY_POOL, side == 0))
            );
        }
    }
}
