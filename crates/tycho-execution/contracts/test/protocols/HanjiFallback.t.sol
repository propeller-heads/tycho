// SPDX-License-Identifier: LicenseRef-Fynd-License-1.1
pragma solidity ^0.8.26;

import {IERC20} from "@openzeppelin/contracts/token/ERC20/IERC20.sol";
import {IPoolManager} from "@uniswap/v4-core/src/interfaces/IPoolManager.sol";
import {IUniswapV3StaticQuoter} from "@interfaces/IUniswapV3StaticQuoter.sol";
import {TestUtils} from "../TestUtils.sol";
import {TychoRouterTestSetup} from "../TychoRouterTestSetup.sol";
import {TransferManager} from "../../src/TransferManager.sol";
import {FallbackRouterAssertions, FallbackSwaps} from "./Fallback.t.sol";
import {
    HANJI_FORK_BLOCK,
    ETH_USDC,
    CBBTC_USDC,
    CBBTC_ETH,
    IHanjiWhitelist
} from "./Hanji.t.sol";
import {IHanjiOrderbook} from "../../src/executors/HanjiOrders.sol";
import {
    FallbackExecutor__InvalidDataLength
} from "../../src/executors/FallbackExecutor.sol";
import {
    HanjiFallbackExecutor
} from "../../src/executors/HanjiFallbackExecutor.sol";
import {TychoFallbackRouter} from "../../src/fallback/TychoFallbackRouter.sol";
import {
    HanjiFallbackRouter,
    HanjiFallbackRouter__AddressZero,
    HanjiFallbackRouter__UnexpectedEth
} from "../../src/fallback/HanjiFallbackRouter.sol";

/// @dev An orderbook the swap data names that is not Hanji's: its config is WETH/USDC at Hanji's
///      ETH/USDC scaling, and its sell pulls the input, reports every share filled and pays
///      `payout` USDC from its own balance. With `reenter`, it first calls the router's `swap`
///      from inside the fill, funded with one share of the input, for a swap the router can only
///      fill through the fallback; a revert there reverts the fill.
contract HostileOrderbook {
    address immutable weth;
    address immutable usdc;
    HanjiFallbackRouter immutable router;
    address immutable pool;
    bool immutable reenter;
    uint256 immutable payout;

    constructor(
        address weth_,
        address usdc_,
        HanjiFallbackRouter router_,
        address pool_,
        bool reenter_,
        uint256 payout_
    ) {
        (weth, usdc, router, pool, reenter, payout) =
        (weth_, usdc_, router_, pool_, reenter_, payout_);
    }

    function getConfig()
        external
        view
        returns (
            uint256,
            uint256,
            address,
            address,
            bool,
            bool,
            address,
            address,
            uint64,
            uint64,
            uint64,
            uint64,
            bool
        )
    {
        return (
            1e14,
            1,
            weth,
            usdc,
            false,
            false,
            address(0),
            address(0),
            0,
            0,
            0,
            0,
            false
        );
    }

    function placeOrder(
        bool,
        uint128 quantity,
        uint72,
        uint128,
        bool,
        bool,
        bool,
        uint256
    ) external payable returns (uint64, uint128, uint128, uint128) {
        IERC20(weth)
            .transferFrom(msg.sender, address(this), uint256(quantity) * 1e14);
        if (reenter) {
            IERC20(weth).transfer(address(router), 1e14);
            // No orderbook at address(0), so only the fallback can fill this swap.
            router.swap(
                FallbackSwaps.swap(weth, usdc, 1e14, address(this)),
                address(0),
                FallbackSwaps.uniswapV3(pool)
            );
        }
        IERC20(usdc).transfer(msg.sender, payout);
        return (0, quantity, 0, 0);
    }
}

/// @dev The Base deployment the Hanji fallback tests share: the router as
/// `deploy-fallback-router.js` deploys it, and each pair's Uniswap V3 pool as fallback.
abstract contract HanjiFallbackBase is FallbackRouterAssertions {
    address internal constant BASE_POOL_MANAGER =
        0x498581fF718922c3f8e6A244956aF099B2652b2b;
    address internal constant BASE_STATIC_QUOTER =
        0x28aF629a9F3ECE3c8D9F0b7cCf6349708CeC8cFb;
    address internal constant BASE_USDC_WETH_USV3 =
        0xd0b53D9277642d899DF5C87A3966A349A798F224;
    address internal constant BASE_CBBTC_USDC_USV3 =
        0xfBB6Eed8e7aa03B138556eeDaF5D271A5E1e43ef;
    address internal constant BASE_CBBTC_WETH_USV3 =
        0x7AeA2E8A3843516afa07293a10Ac8E49906dabD1;

    function _deployRouter(address weth)
        internal
        returns (HanjiFallbackRouter)
    {
        return new HanjiFallbackRouter(
            IPoolManager(BASE_POOL_MANAGER),
            address(0),
            IUniswapV3StaticQuoter(BASE_STATIC_QUOTER),
            weth
        );
    }
}

/// @notice Runs the router against Hanji's proxy orderbooks. The router is not on the
/// orderbooks' whitelist, so it fills against the book Hanji gives other contracts.
contract HanjiFallbackRouterTest is HanjiFallbackBase, TestUtils {
    uint72 constant MIN_PRICE = 1;
    uint72 constant MAX_PRICE = 999_999e15;

    /// One leg: the orderbook, the swap's ERC20s, the amount and the pair's fallback pool.
    struct Leg {
        address orderbook;
        address tokenIn;
        address tokenOut;
        uint256 amountIn;
        address pool;
    }

    /// What a fill took and paid.
    struct Fill {
        uint256 spent;
        uint256 received;
    }

    HanjiFallbackRouter router;
    HanjiFallbackExecutor executor;
    /// Stands in for the TychoRouter, which funds the router and gets the remainder back. A fresh
    /// address, since the test contract's own holds dust on Base.
    address caller = makeAddr("caller");

    function setUp() public {
        vm.createSelectFork(vm.rpcUrl("base"), HANJI_FORK_BLOCK);
        router = _deployRouter(BASE_WETH);
        executor = new HanjiFallbackExecutor(address(router));
    }

    function testRejectsZeroWeth() public {
        vm.expectRevert(HanjiFallbackRouter__AddressZero.selector);
        _deployRouter(address(0));
    }

    /// ETH sent outside a swap would be locked in the router, so it is refused.
    function testRejectsEthOutsideASwap() public {
        vm.deal(BOB, 1 ether);
        vm.prank(BOB);
        vm.expectRevert(HanjiFallbackRouter__UnexpectedEth.selector);
        payable(address(router)).transfer(1 ether);
    }

    /// The orderbook fills every direction of every market as it fills any contract that is not
    /// on its whitelist. On a native side the router pays in WETH and the direct fill in native
    /// ETH, and both fill the same.
    function testOrderbookFillsEveryDirection() public {
        Leg[6] memory legs = _legs();
        for (uint256 i; i < legs.length; ++i) {
            uint256 snapshot = vm.snapshotState();
            _assertOrderbookFills(legs[i]);
            vm.revertToState(snapshot);
        }
    }

    /// A sell of a part share fills the whole shares and returns the rest to the caller: WETH on
    /// a native side (1e14 wei a share), the ERC20 otherwise (100 cbBTC atoms a share).
    function testSellRemainderGoesBack() public {
        Leg[2] memory legs = [
            Leg(
                ETH_USDC,
                BASE_WETH,
                BASE_USDC,
                0.5 ether + 7,
                BASE_USDC_WETH_USV3
            ),
            Leg(
                CBBTC_USDC,
                BASE_cbBTC,
                BASE_USDC,
                1e6 + 42,
                BASE_CBBTC_USDC_USV3
            )
        ];
        uint256[2] memory remainders = [uint256(7), 42];
        for (uint256 i; i < legs.length; ++i) {
            uint256 snapshot = vm.snapshotState();
            assertEq(_assertOrderbookFills(legs[i]), remainders[i]);
            vm.revertToState(snapshot);
        }
    }

    /// Once the orderbook whitelists the router, it fills the router as it fills the
    /// transaction's sender.
    function testWhitelistedRouterFillsAsTheSender() public {
        Leg memory leg = _legs()[0];
        vm.prank(IHanjiWhitelist(leg.orderbook).owner());
        IHanjiWhitelist(leg.orderbook).setWhitelisted(address(router), true);
        Fill memory sender = _directFill(leg, false);
        Fill memory contractTaker = _directFill(leg, true);
        assertGt(sender.received, contractTaker.received);

        _swap(leg, FallbackSwaps.uniswapV3(address(0xdead)));

        assertEq(IERC20(leg.tokenOut).balanceOf(BOB), sender.received);
    }

    /// A few seconds after the keepers' last price the book is empty: a sell fills nothing and a
    /// buy reverts in the orderbook. Either way the fallback fills the whole input.
    function testStaleBookFallsBack() public {
        vm.warp(block.timestamp + 10);
        Leg[6] memory legs = _legs();
        for (uint256 i; i < legs.length; ++i) {
            uint256 snapshot = vm.snapshotState();
            _assertFallbackFills(legs[i]);
            vm.revertToState(snapshot);
        }
    }

    /// Selling more than the bids hold, or buying with more than the asks cost, would leave
    /// input unfilled: the fallback fills the whole input instead.
    function testPartialFillFallsBack() public {
        _assertFallbackFills(
            Leg(CBBTC_USDC, BASE_cbBTC, BASE_USDC, 1000e8, BASE_CBBTC_USDC_USV3)
        );
        _assertFallbackFills(
            Leg(
                CBBTC_USDC,
                BASE_USDC,
                BASE_cbBTC,
                100_000_000e6,
                BASE_CBBTC_USDC_USV3
            )
        );
    }

    /// An input under one share fills nothing on the orderbook, so the fallback fills it.
    function testDustInputFallsBack() public {
        _assertFallbackFills(
            Leg(ETH_USDC, BASE_WETH, BASE_USDC, 1e13, BASE_USDC_WETH_USV3)
        );
    }

    /// An orderbook that takes the input and pays nothing delivers no output, so its fill is
    /// undone, its allowance ends at zero and the fallback fills the whole input.
    function testOrderbookThatPaysNothingFallsBack() public {
        HostileOrderbook orderbook = new HostileOrderbook(
            BASE_WETH, BASE_USDC, router, BASE_USDC_WETH_USV3, false, 0
        );
        _assertFallbackFills(
            Leg(
                address(orderbook),
                BASE_WETH,
                BASE_USDC,
                0.5 ether,
                BASE_USDC_WETH_USV3
            )
        );
        assertEq(IERC20(BASE_WETH).balanceOf(address(orderbook)), 0);
    }

    /// An orderbook that calls the router's `swap` from inside its fill hits the reentrancy
    /// guard, so its fill reverts, though it would pay, and the fallback fills the whole input.
    function testReentrantOrderbookFallsBack() public {
        HostileOrderbook orderbook = new HostileOrderbook(
            BASE_WETH, BASE_USDC, router, BASE_USDC_WETH_USV3, true, 1000e6
        );
        deal(BASE_USDC, address(orderbook), 1000e6);
        _assertFallbackFills(
            Leg(
                address(orderbook),
                BASE_WETH,
                BASE_USDC,
                0.5 ether,
                BASE_USDC_WETH_USV3
            )
        );
        assertEq(IERC20(BASE_WETH).balanceOf(address(orderbook)), 0);
        assertEq(IERC20(BASE_USDC).balanceOf(address(orderbook)), 1000e6);
    }

    /// Tokens that are not the orderbook's pair, with `weth` on its native side, fail the
    /// orderbook leg: native ETH is never a swap token, and another market's pair falls back.
    function testTokensOutsideThePairFallBack() public {
        _assertFallbackFills(
            Leg(ETH_USDC, BASE_cbBTC, BASE_USDC, 1e6, BASE_CBBTC_USDC_USV3)
        );
        _assertFallbackFills(
            Leg(
                CBBTC_USDC,
                BASE_WETH,
                BASE_USDC,
                0.01 ether,
                BASE_USDC_WETH_USV3
            )
        );
    }

    function testExecutorGetTransferData() public view {
        bytes memory data = abi.encodePacked(
            BASE_WETH,
            BASE_USDC,
            ETH_USDC,
            FallbackSwaps.uniswapV3(BASE_USDC_WETH_USV3)
        );
        (
            TransferManager.TransferType transferType,
            address receiver,
            address tokenIn,
            address tokenOut,
            bool outputToRouter
        ) = executor.getTransferData(data);

        assertEq(
            uint8(transferType), uint8(TransferManager.TransferType.Transfer)
        );
        assertEq(receiver, address(router));
        assertEq(tokenIn, BASE_WETH);
        assertEq(tokenOut, BASE_USDC);
        assertFalse(outputToRouter);
        assertEq(executor.fundsExpectedAddress(data), address(router));
    }

    function testExecutorRejectsDataWithoutFallback() public {
        bytes memory data = abi.encodePacked(BASE_WETH, BASE_USDC, ETH_USDC);
        vm.expectRevert(
            abi.encodeWithSelector(
                FallbackExecutor__InvalidDataLength.selector, data.length
            )
        );
        executor.getTransferData(data);
    }

    /// The swap data comes from the Rust encoder's `test_encode_hanji_with_uniswap_v3_fallback`:
    /// both directions of ETH/USDC fill on the orderbook as any contract off its whitelist.
    function testExecutorSwapsRustEncodedData() public {
        string[2] memory names = [
            "test_encode_hanji_fallback_sell_base_for_solidity",
            "test_encode_hanji_fallback_buy_base_for_solidity"
        ];
        Leg[6] memory legs = _legs();
        for (uint256 i; i < names.length; ++i) {
            uint256 snapshot = vm.snapshotState();
            Leg memory leg = legs[i];
            Fill memory direct = _directFill(leg, true);
            deal(leg.tokenIn, address(router), leg.amountIn);

            executor.swap(leg.amountIn, loadCallDataFromFile(names[i]), BOB);

            assertEq(IERC20(leg.tokenOut).balanceOf(BOB), direct.received);
            _assertDrained(leg);
            vm.revertToState(snapshot);
        }
    }

    /// The router's fill pays what the orderbook pays a contract off its whitelist called directly,
    /// the input the orderbook does not take goes back to the caller, and the router keeps
    /// nothing. Returns what went back.
    function _assertOrderbookFills(Leg memory leg)
        internal
        returns (uint256 remainder)
    {
        Fill memory direct = _directFill(leg, true);
        assertGt(direct.received, 0);

        vm.recordLogs();
        _swap(leg, FallbackSwaps.uniswapV3(address(0xdead)));

        remainder = IERC20(leg.tokenIn).balanceOf(caller);
        assertEq(IERC20(leg.tokenOut).balanceOf(BOB), direct.received);
        assertEq(remainder, leg.amountIn - direct.spent);
        _assertNoFallbackSwap(address(router), vm.getRecordedLogs());
        _assertDrained(leg);
    }

    /// The orderbook leg fails and the fallback fills all of `leg.amountIn` at its quote.
    function _assertFallbackFills(Leg memory leg) internal {
        bytes memory v3 = FallbackSwaps.uniswapV3(leg.pool);
        uint256 v3Out = _quoteFallback(leg, v3);
        assertGt(v3Out, 0);

        _expectFallbackSwap(
            address(router),
            leg.orderbook,
            leg.tokenIn,
            leg.tokenOut,
            leg.amountIn,
            TychoFallbackRouter.FallbackProtocol.UniswapV3,
            TychoFallbackRouter.FallbackReason.PrimaryFailed
        );
        uint256 receivedBefore = IERC20(leg.tokenOut).balanceOf(BOB);
        _swap(leg, v3);

        assertEq(IERC20(leg.tokenOut).balanceOf(BOB) - receivedBefore, v3Out);
        assertEq(IERC20(leg.tokenIn).balanceOf(caller), 0);
        _assertDrained(leg);
    }

    function _assertDrained(Leg memory leg) internal view {
        _assertRouterDrained(address(router), leg.tokenIn, leg.tokenOut);
        assertEq(address(router).balance, 0);
        assertEq(
            IERC20(leg.tokenIn).allowance(address(router), leg.orderbook), 0
        );
    }

    /// Every direction of the three markets with a book, at amounts each book fills.
    function _legs() internal pure returns (Leg[6] memory) {
        return [
            Leg(ETH_USDC, BASE_WETH, BASE_USDC, 0.5 ether, BASE_USDC_WETH_USV3),
            Leg(ETH_USDC, BASE_USDC, BASE_WETH, 1000e6, BASE_USDC_WETH_USV3),
            Leg(CBBTC_USDC, BASE_cbBTC, BASE_USDC, 1e6, BASE_CBBTC_USDC_USV3),
            Leg(
                CBBTC_USDC, BASE_USDC, BASE_cbBTC, 1000e6, BASE_CBBTC_USDC_USV3
            ),
            Leg(CBBTC_ETH, BASE_cbBTC, BASE_WETH, 1e6, BASE_CBBTC_WETH_USV3),
            Leg(
                CBBTC_ETH,
                BASE_WETH,
                BASE_cbBTC,
                0.5 ether,
                BASE_CBBTC_WETH_USV3
            )
        ];
    }

    /// Funds the router and swaps through it, as the executor does after the TychoRouter's
    /// transfer.
    function _swap(Leg memory leg, bytes memory fallbackSwap) internal {
        deal(leg.tokenIn, address(router), leg.amountIn);
        vm.prank(caller);
        router.swap(_swapStruct(leg), leg.orderbook, fallbackSwap);
    }

    function _swapStruct(Leg memory leg)
        internal
        view
        returns (TychoFallbackRouter.Swap memory)
    {
        return FallbackSwaps.swap(leg.tokenIn, leg.tokenOut, leg.amountIn, BOB);
    }

    function _quoteFallback(Leg memory leg, bytes memory fallbackSwap)
        internal
        returns (uint256)
    {
        vm.prank(address(router));
        return router.quoteFallback(_swapStruct(leg), fallbackSwap);
    }

    /// What the orderbook fills for the leg when called directly in native ETH where the market
    /// trades it, measured on a snapshot that is rolled back: by a contract that is not on its
    /// whitelist when `asContract`, by the transaction's sender otherwise.
    function _directFill(Leg memory leg, bool asContract)
        internal
        returns (Fill memory fill)
    {
        uint256 snapshot = vm.snapshotState();
        address taker = makeAddr(
            asContract ? "hanji contract taker" : "hanji sender taker"
        );
        (
            uint256 scalingX,
            uint256 scalingY,
            address tokenX,,
            bool supportsNativeEth,,,,,,,,
        ) = IHanjiOrderbook(leg.orderbook).getConfig();
        bool nativeIn = supportsNativeEth && leg.tokenIn == BASE_WETH;
        bool nativeOut = supportsNativeEth && leg.tokenOut == BASE_WETH;
        bool sellBase = leg.tokenIn == tokenX;
        uint256 value;
        if (nativeIn) {
            deal(taker, leg.amountIn);
            value = leg.amountIn;
        } else {
            deal(leg.tokenIn, taker, leg.amountIn);
            vm.prank(taker);
            IERC20(leg.tokenIn).approve(leg.orderbook, leg.amountIn);
        }
        uint256 inBefore = _balance(leg.tokenIn, taker, nativeIn);
        uint256 outBefore = _balance(leg.tokenOut, taker, nativeOut);
        if (asContract) {
            vm.etch(taker, hex"00");
            vm.prank(taker);
        } else {
            vm.prank(taker, taker);
        }
        if (sellBase) {
            IHanjiOrderbook(leg.orderbook).placeOrder{value: value}(
                true,
                uint128(leg.amountIn / scalingX),
                MIN_PRICE,
                type(uint128).max,
                true,
                false,
                true,
                vm.getBlockTimestamp() + 1
            );
        } else {
            IHanjiOrderbook(leg.orderbook)
            .placeMarketOrderWithTargetValue{value: value}(
                false,
                uint128(leg.amountIn / scalingY),
                MAX_PRICE,
                type(uint128).max,
                true,
                vm.getBlockTimestamp() + 1
            );
        }
        fill.spent = inBefore - _balance(leg.tokenIn, taker, nativeIn);
        fill.received = _balance(leg.tokenOut, taker, nativeOut) - outBefore;
        vm.revertToState(snapshot);
    }

    function _balance(address token, address owner, bool native)
        internal
        view
        returns (uint256)
    {
        return native ? owner.balance : IERC20(token).balanceOf(owner);
    }
}

/// @notice The Rust-encoded router calls through `HanjiFallbackExecutor`, on the same fork: the
/// TychoRouter funds the fallback router, which fills on the orderbook or falls back.
contract TychoRouterForHanjiFallbackTest is
    TychoRouterTestSetup,
    HanjiFallbackBase
{
    /// Derived from its name, so deployments the shared setup adds do not move it, and the
    /// Rust-encoded calldata (config/test_executor_addresses.json) keeps addressing it.
    address constant HANJI_FALLBACK_EXECUTOR = address(
        uint160(uint256(keccak256("tycho.test.HanjiFallbackExecutor")))
    );
    HanjiFallbackRouter hanjiRouter;

    function setUp() public override {
        super.setUp();
        hanjiRouter = _deployRouter(BASE_WETH);
        deployExecutorAt(
            "HanjiFallbackExecutor.sol:HanjiFallbackExecutor",
            abi.encode(address(hanjiRouter)),
            HANJI_FALLBACK_EXECUTOR
        );
    }

    function getChain() public pure override returns (string memory) {
        return "base";
    }

    function getForkBlock() public pure override returns (uint256) {
        return HANJI_FORK_BLOCK;
    }

    /// Selling WETH: the orderbook pulls it from the fallback router as an ERC20.
    function testRouterSellsWeth() public {
        vm.recordLogs();
        (uint256 received, uint256 unspent) = _routerSwap(
            "test_single_encoding_strategy_hanji_fallback_sell_weth",
            BASE_WETH,
            BASE_USDC,
            0.5 ether
        );
        assertEq(received, 849_919_999);
        // 0.5 ether is a whole number of shares (1e14 wei each), so the sell spends all of it.
        assertEq(unspent, 0);
        _assertNoFallbackSwap();
    }

    /// Buying WETH: the fallback router wraps the native ETH the orderbook pays. The USDC the
    /// orderbook does not spend ends up at the TychoRouter, where the user loses it: less than the
    /// cost of two shares at the fill's average price.
    function testRouterBuysWeth() public {
        vm.recordLogs();
        uint256 amount = 1000e6;
        (uint256 received, uint256 unspent) = _routerSwap(
            "test_single_encoding_strategy_hanji_fallback_buy_weth",
            BASE_USDC,
            BASE_WETH,
            amount
        );
        assertEq(received, 587_900_000_000_000_000);
        assertEq(unspent, 164_318);
        _assertNoFallbackSwap();
    }

    /// The first leg's USDC goes to the fallback router, which the second leg names as its
    /// funds address, and funds the second leg. Both legs fill on the orderbook; the second, a
    /// buy, returns the USDC it does not spend to the TychoRouter.
    function testSequentialRoute() public {
        vm.recordLogs();
        (uint256 received,) = _routerSwap(
            "test_sequential_encoding_strategy_hanji_fallback",
            BASE_WETH,
            BASE_cbBTC,
            0.5 ether
        );
        assertEq(received, 1_402_000);
        assertEq(IERC20(BASE_USDC).balanceOf(tychoRouterAddr), 40_759);
        _assertNoFallbackSwap();
    }

    /// With the book stale, the route still fills, through the fallback pool at its quote.
    function testStaleBookFillsThroughTheFallback() public {
        vm.warp(block.timestamp + 10);
        vm.prank(address(hanjiRouter));
        uint256 v3Out = hanjiRouter.quoteFallback(
            FallbackSwaps.swap(BASE_WETH, BASE_USDC, 0.5 ether, BOB),
            FallbackSwaps.uniswapV3(BASE_USDC_WETH_USV3)
        );

        (uint256 received, uint256 unspent) = _routerSwap(
            "test_single_encoding_strategy_hanji_fallback_sell_weth",
            BASE_WETH,
            BASE_USDC,
            0.5 ether
        );

        assertEq(received, v3Out);
        assertEq(unspent, 0);
    }

    /// Bob's swap through the Rust-encoded calldata `name`: what Bob receives is what the router
    /// reports, and the fallback router keeps none of either token. `unspent` is the input left
    /// at the TychoRouter.
    function _routerSwap(
        string memory name,
        address input,
        address output,
        uint256 amount
    ) internal returns (uint256 received, uint256 unspent) {
        deal(input, BOB, amount);
        uint256 before = IERC20(output).balanceOf(BOB);
        uint256 inputAtRouter = IERC20(input).balanceOf(tychoRouterAddr);
        vm.startPrank(BOB);
        IERC20(input).approve(tychoRouterAddr, amount);
        (bool success, bytes memory result) =
            tychoRouterAddr.call(loadCallDataFromFile(name));
        vm.stopPrank();
        assertTrue(success, "Rust-encoded Hanji fallback swap failed");
        received = abi.decode(result, (uint256));
        assertEq(IERC20(output).balanceOf(BOB) - before, received);
        assertEq(IERC20(output).balanceOf(address(hanjiRouter)), 0);
        assertEq(IERC20(input).balanceOf(address(hanjiRouter)), 0);
        assertEq(address(hanjiRouter).balance, 0);
        unspent = IERC20(input).balanceOf(tychoRouterAddr) - inputAtRouter;
    }

    function _assertNoFallbackSwap() internal {
        _assertNoFallbackSwap(address(hanjiRouter), vm.getRecordedLogs());
    }
}
