// SPDX-License-Identifier: LicenseRef-Fynd-License-1.1
pragma solidity ^0.8.26;

import {console} from "forge-std/console.sol";
import {Vm} from "forge-std/Vm.sol";
import {IERC20} from "@openzeppelin/contracts/token/ERC20/IERC20.sol";
import {IPoolManager} from "@uniswap/v4-core/src/interfaces/IPoolManager.sol";
import {IUniswapV3StaticQuoter} from "@interfaces/IUniswapV3StaticQuoter.sol";
import {TestUtils} from "../TestUtils.sol";
import {TychoRouterTestSetup} from "../TychoRouterTestSetup.sol";
import {TransferManager} from "../../src/TransferManager.sol";
import {FallbackRouterAssertions, FallbackSwaps} from "./Fallback.t.sol";
import {IElfomofiHelper} from "./Elfomofi.t.sol";
import {ElfomofiExecutor} from "../../src/executors/ElfomofiExecutor.sol";
import {
    FallbackExecutor__InvalidDataLength
} from "../../src/executors/FallbackExecutor.sol";
import {
    ElfomofiFallbackExecutor
} from "../../src/executors/ElfomofiFallbackExecutor.sol";
import {TychoFallbackRouter} from "../../src/fallback/TychoFallbackRouter.sol";
import {
    ElfomofiFallbackRouter,
    ElfomofiFallbackRouter__AddressZero,
    ElfomofiFallbackRouter__InvalidPrimaryData
} from "../../src/fallback/ElfomofiFallbackRouter.sol";

/// @dev The Base deployment and fork the ElFomoFi fallback tests share: `ElfomofiBaseTest`'s
/// block, with WETH and cbBTC books quoted both ways.
abstract contract ElfomofiFallbackBase is FallbackRouterAssertions {
    uint256 internal constant FORK_BLOCK = 61817000;
    address internal constant ELFOMOFI_ROUTER =
        0xf0f0F0F0FB0d738452EfD03A28e8be14C76d5f73;
    address internal constant HELPER =
        0xc1b13606FC7227f2554067aFb3fb12De75C02d81;
    /// @dev The Safe holding every pair's inventory.
    address internal constant VAULT =
        0xBb1b19F138dB3925883a96FF7a304277460E0C99;
    address internal constant BASE_POOL_MANAGER =
        0x498581fF718922c3f8e6A244956aF099B2652b2b;
    address internal constant BASE_STATIC_QUOTER =
        0x28aF629a9F3ECE3c8D9F0b7cCf6349708CeC8cFb;
    address internal constant BASE_USDC_WETH_USV3 =
        0xd0b53D9277642d899DF5C87A3966A349A798F224;
    address internal constant BASE_CBBTC_USDC_USV3 =
        0xfBB6Eed8e7aa03B138556eeDaF5D271A5E1e43ef;

    function _deployRouter(address elfomofiRouter)
        internal
        returns (ElfomofiFallbackRouter)
    {
        return new ElfomofiFallbackRouter(
            IPoolManager(BASE_POOL_MANAGER),
            address(0),
            IUniswapV3StaticQuoter(BASE_STATIC_QUOTER),
            elfomofiRouter
        );
    }

    /// @dev What the simulation quotes for `amountIn` of `tokenIn` on the `base`/USDC book.
    function _bookQuote(address base, address tokenIn, uint256 amountIn)
        internal
        view
        returns (uint256)
    {
        (IElfomofiHelper.PairOrderbook memory book,,) =
            IElfomofiHelper(HELPER).getOrderbook(base, BASE_USDC);
        IElfomofiHelper.CumulativeLevel[] memory levels = tokenIn == base
            ? book.bidCumulativeLevels
            : book.askCumulativeLevels;
        uint256 startIn;
        uint256 startOut;
        for (uint256 i; i < levels.length; ++i) {
            if (amountIn <= levels[i].amountIn) {
                return startOut + (amountIn - startIn)
                    * (levels[i].amountOut - startOut)
                    / (levels[i].amountIn - startIn);
            }
            startIn = levels[i].amountIn;
            startOut = levels[i].amountOut;
        }
        revert("past the ladder");
    }
}

/// @notice Runs the router as `deploy-fallback-router.js` deploys it on Base, against ElFomoFi's
/// router with the pair's Uniswap V3 pool as fallback.
contract ElfomofiFallbackRouterTest is ElfomofiFallbackBase, TestUtils {
    /// One leg: the swap's tokens, the book they trade on, the amount, and the pair's fallback
    /// pool.
    struct Leg {
        address base;
        address tokenIn;
        address tokenOut;
        uint256 amountIn;
        address pool;
    }

    ElfomofiFallbackRouter router;
    ElfomofiFallbackExecutor executor;
    /// Stands in for the TychoRouter, which funds the router.
    address caller = makeAddr("caller");

    function setUp() public {
        vm.createSelectFork(vm.rpcUrl("base"), FORK_BLOCK);
        router = _deployRouter(ELFOMOFI_ROUTER);
        executor = new ElfomofiFallbackExecutor(address(router));
    }

    function testRejectsZeroElfomofiRouter() public {
        vm.expectRevert(ElfomofiFallbackRouter__AddressZero.selector);
        _deployRouter(address(0));
    }

    /// ElFomoFi fills every direction of both books at the book's quote, to the wei; the venue
    /// takes the whole input and the router keeps nothing.
    function testElfomofiFillsEveryDirection() public {
        Leg[4] memory legs = _legs();
        for (uint256 i; i < legs.length; ++i) {
            uint256 snapshot = vm.snapshotState();
            Leg memory leg = legs[i];
            uint256 expected = _bookQuote(leg.base, leg.tokenIn, leg.amountIn);
            uint256 vaultIn = IERC20(leg.tokenIn).balanceOf(VAULT);

            vm.recordLogs();
            _swap(leg, _primaryData(leg.amountIn, expected, leg.amountIn));

            assertEq(IERC20(leg.tokenOut).balanceOf(BOB), expected);
            assertEq(
                IERC20(leg.tokenIn).balanceOf(VAULT) - vaultIn, leg.amountIn
            );
            _assertNoFallbackSwap(address(router), vm.getRecordedLogs());
            _assertRouterDrained(address(router), leg.tokenIn, leg.tokenOut);
            vm.revertToState(snapshot);
        }
    }

    /// A smaller input than the floor was priced for scales the floor down, as
    /// `ElfomofiExecutor` does, so ElFomoFi still fills it.
    function testFloorScalesWithTheInput() public {
        Leg memory leg = _legs()[0];
        uint256 referenceIn = leg.amountIn * 2;
        uint256 floor = _bookQuote(leg.base, leg.tokenIn, referenceIn);
        uint256 expected = _bookQuote(leg.base, leg.tokenIn, leg.amountIn);

        vm.recordLogs();
        _swap(leg, _primaryData(referenceIn, floor, referenceIn));

        assertEq(IERC20(leg.tokenOut).balanceOf(BOB), expected);
        _assertNoFallbackSwap(address(router), vm.getRecordedLogs());
    }

    /// A floor one unit above the book's quote reverts the venue: the fallback fills the whole
    /// input instead, in every direction.
    function testFloorAboveTheBookFallsBack() public {
        Leg[4] memory legs = _legs();
        for (uint256 i; i < legs.length; ++i) {
            uint256 snapshot = vm.snapshotState();
            Leg memory leg = legs[i];
            uint256 floor = _bookQuote(leg.base, leg.tokenIn, leg.amountIn) + 1;
            _assertFallbackFills(
                leg, _primaryData(leg.amountIn, floor, leg.amountIn)
            );
            vm.revertToState(snapshot);
        }
    }

    /// An input past `maxAmountIn` would be past the book the encoder quoted: the fallback fills
    /// it instead of the venue keeping the excess.
    function testInputPastTheBookFallsBack() public {
        Leg memory leg = _legs()[0];
        uint256 limit = leg.amountIn - 1;
        _assertFallbackFills(leg, _primaryData(limit, 1, limit));
    }

    /// Well after the operator's last price push the book has decayed below the floor priced on
    /// it, or died: the fallback fills.
    function testStaleBookFallsBack() public {
        Leg memory leg = _legs()[0];
        uint256 floor = _bookQuote(leg.base, leg.tokenIn, leg.amountIn);
        vm.warp(block.timestamp + 60);
        _assertFallbackFills(
            leg, _primaryData(leg.amountIn, floor * 995 / 1000, leg.amountIn)
        );
    }

    /// Data the encoder never writes reverts the swap rather than falling back.
    function testMalformedPrimaryDataReverts() public {
        Leg memory leg = _legs()[0];
        bytes[4] memory malformed = [
            abi.encodePacked(leg.amountIn, uint256(1)),
            _primaryData(0, 1, leg.amountIn),
            _primaryData(leg.amountIn, 0, leg.amountIn),
            _primaryData(leg.amountIn, 1, leg.amountIn - 1)
        ];
        deal(leg.tokenIn, address(router), leg.amountIn);
        for (uint256 i; i < malformed.length; ++i) {
            vm.expectRevert(ElfomofiFallbackRouter__InvalidPrimaryData.selector);
            vm.prank(caller);
            router.swap(
                _swapStruct(leg),
                malformed[i],
                FallbackSwaps.uniswapV3(leg.pool)
            );
        }
    }

    function testExecutorGetTransferData() public view {
        bytes memory data = abi.encodePacked(
            BASE_WETH,
            BASE_USDC,
            _primaryData(1 ether, 1, 1 ether),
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
        bytes memory data = abi.encodePacked(
            BASE_WETH, BASE_USDC, _primaryData(1 ether, 1, 1 ether)
        );
        vm.expectRevert(
            abi.encodeWithSelector(
                FallbackExecutor__InvalidDataLength.selector, data.length
            )
        );
        executor.getTransferData(data);
    }

    /// The swap data comes from the Rust encoder's
    /// `test_encode_elfomofi_with_uniswap_v3_fallback`: both directions of the WETH book fill
    /// on ElFomoFi at the book's quote.
    function testExecutorSwapsRustEncodedData() public {
        string[2] memory names = [
            "test_encode_elfomofi_fallback_sell_weth",
            "test_encode_elfomofi_fallback_buy_weth"
        ];
        Leg[2] memory legs = [
            Leg(
                BASE_WETH, BASE_WETH, BASE_USDC, 0.1 ether, BASE_USDC_WETH_USV3
            ),
            Leg(BASE_WETH, BASE_USDC, BASE_WETH, 300e6, BASE_USDC_WETH_USV3)
        ];
        for (uint256 i; i < names.length; ++i) {
            uint256 snapshot = vm.snapshotState();
            Leg memory leg = legs[i];
            uint256 expected = _bookQuote(leg.base, leg.tokenIn, leg.amountIn);
            deal(leg.tokenIn, address(router), leg.amountIn);

            vm.recordLogs();
            executor.swap(leg.amountIn, loadCallDataFromFile(names[i]), BOB);

            assertEq(IERC20(leg.tokenOut).balanceOf(BOB), expected);
            _assertNoFallbackSwap(address(router), vm.getRecordedLogs());
            _assertRouterDrained(address(router), leg.tokenIn, leg.tokenOut);
            vm.revertToState(snapshot);
        }
    }

    /// What the router adds to an ElFomoFi fill: the gas of a fill through the fallback executor
    /// less the same fill through `ElfomofiExecutor`, each from a cold state and funded as the
    /// TychoRouter funds it. 38k to 42k across the four legs.
    function testRouterGasOverhead() public {
        ElfomofiExecutor direct = new ElfomofiExecutor(ELFOMOFI_ROUTER);
        Leg[4] memory legs = _legs();
        for (uint256 i; i < legs.length; ++i) {
            Leg memory leg = legs[i];
            bytes memory primary = _primaryData(leg.amountIn, 1, leg.amountIn);

            uint256 snapshot = vm.snapshotState();
            deal(leg.tokenIn, ELFOMOFI_ROUTER, leg.amountIn);
            uint256 start = gasleft();
            direct.swap(
                leg.amountIn,
                abi.encodePacked(leg.tokenIn, leg.tokenOut, primary),
                BOB
            );
            uint256 directGas = start - gasleft();
            vm.revertToState(snapshot);

            deal(leg.tokenIn, address(router), leg.amountIn);
            start = gasleft();
            executor.swap(
                leg.amountIn,
                abi.encodePacked(
                    leg.tokenIn,
                    leg.tokenOut,
                    primary,
                    FallbackSwaps.uniswapV3(leg.pool)
                ),
                BOB
            );
            uint256 routerGas = start - gasleft();
            vm.revertToState(snapshot);

            console.log(
                "ElFomoFi fallback router overhead", i, routerGas - directGas
            );
            // `FALLBACK_ROUTER_OVERHEAD_GAS` in the Rust gas estimator budgets this.
            assertApproxEqAbs(routerGas - directGas, 40_000, 5000);
        }
    }

    /// ElFomoFi fails and the fallback fills all of `leg.amountIn` at its quote.
    function _assertFallbackFills(Leg memory leg, bytes memory primaryData)
        internal
    {
        bytes memory v3 = FallbackSwaps.uniswapV3(leg.pool);
        vm.prank(address(router));
        uint256 v3Out = router.quoteFallback(_swapStruct(leg), v3);
        assertGt(v3Out, 0);
        uint256 vaultIn = IERC20(leg.tokenIn).balanceOf(VAULT);

        _expectFallbackSwap(
            address(router),
            ELFOMOFI_ROUTER,
            leg.tokenIn,
            leg.tokenOut,
            leg.amountIn,
            TychoFallbackRouter.FallbackProtocol.UniswapV3,
            TychoFallbackRouter.FallbackReason.PrimaryFailed
        );
        _swap(leg, primaryData);

        assertEq(IERC20(leg.tokenOut).balanceOf(BOB), v3Out);
        assertEq(IERC20(leg.tokenIn).balanceOf(VAULT), vaultIn);
        _assertRouterDrained(address(router), leg.tokenIn, leg.tokenOut);
    }

    /// Both directions of both books, inside each book's first level.
    function _legs() internal pure returns (Leg[4] memory) {
        return [
            Leg(
                BASE_WETH, BASE_WETH, BASE_USDC, 0.1 ether, BASE_USDC_WETH_USV3
            ),
            Leg(BASE_WETH, BASE_USDC, BASE_WETH, 300e6, BASE_USDC_WETH_USV3),
            Leg(BASE_cbBTC, BASE_cbBTC, BASE_USDC, 1e6, BASE_CBBTC_USDC_USV3),
            Leg(BASE_cbBTC, BASE_USDC, BASE_cbBTC, 300e6, BASE_CBBTC_USDC_USV3)
        ];
    }

    function _primaryData(
        uint256 referenceIn,
        uint256 referenceMinOut,
        uint256 maxAmountIn
    ) internal pure returns (bytes memory) {
        return abi.encodePacked(referenceIn, referenceMinOut, maxAmountIn);
    }

    /// Funds the router and swaps through it, as the executor does after the TychoRouter's
    /// transfer.
    function _swap(Leg memory leg, bytes memory primaryData) internal {
        deal(leg.tokenIn, address(router), leg.amountIn);
        vm.prank(caller);
        router.swap(
            _swapStruct(leg), primaryData, FallbackSwaps.uniswapV3(leg.pool)
        );
    }

    function _swapStruct(Leg memory leg)
        internal
        view
        returns (TychoFallbackRouter.Swap memory)
    {
        return FallbackSwaps.swap(leg.tokenIn, leg.tokenOut, leg.amountIn, BOB);
    }
}

/// @notice The Rust-encoded router calls through `ElfomofiFallbackExecutor`, on the same fork:
/// the TychoRouter funds the fallback router, which fills on ElFomoFi or falls back.
contract TychoRouterForElfomofiFallbackTest is
    TychoRouterTestSetup,
    ElfomofiFallbackBase
{
    /// Derived from its name, so deployments the shared setup adds do not move it, and the
    /// Rust-encoded calldata (config/test_executor_addresses.json) keeps addressing it.
    address constant ELFOMOFI_FALLBACK_EXECUTOR = address(
        uint160(uint256(keccak256("tycho.test.ElfomofiFallbackExecutor")))
    );

    ElfomofiFallbackRouter elfomofiRouter;

    function setUp() public override {
        super.setUp();
        elfomofiRouter = _deployRouter(ELFOMOFI_ROUTER);
        deployExecutorAt(
            "ElfomofiFallbackExecutor.sol:ElfomofiFallbackExecutor",
            abi.encode(address(elfomofiRouter)),
            ELFOMOFI_FALLBACK_EXECUTOR
        );
    }

    function getChain() public pure override returns (string memory) {
        return "base";
    }

    function getForkBlock() public pure override returns (uint256) {
        return FORK_BLOCK;
    }

    function testRouterSellsWeth() public {
        uint256 expected = _bookQuote(BASE_WETH, BASE_WETH, 0.1 ether);
        vm.recordLogs();
        uint256 received = _routerSwap(
            "test_single_encoding_strategy_elfomofi_fallback_sell_weth",
            BASE_WETH,
            BASE_USDC,
            0.1 ether
        );
        assertEq(received, expected);
        _assertNoFallbackSwap(address(elfomofiRouter), vm.getRecordedLogs());
    }

    function testRouterBuysWeth() public {
        uint256 expected = _bookQuote(BASE_WETH, BASE_USDC, 300e6);
        vm.recordLogs();
        uint256 received = _routerSwap(
            "test_single_encoding_strategy_elfomofi_fallback_buy_weth",
            BASE_USDC,
            BASE_WETH,
            300e6
        );
        assertEq(received, expected);
        _assertNoFallbackSwap(address(elfomofiRouter), vm.getRecordedLogs());
    }

    /// The second hop is funded only by the first hop's output, above its 590 USDC estimate and
    /// under its 700 USDC limit; both hops fill on ElFomoFi.
    function testSequentialRoute() public {
        uint256 usdc = _bookQuote(BASE_cbBTC, BASE_cbBTC, 1e6);
        assertGt(usdc, 590e6);
        uint256 expected = _bookQuote(BASE_WETH, BASE_USDC, usdc);
        vm.recordLogs();
        uint256 received = _routerSwap(
            "test_sequential_encoding_strategy_elfomofi_fallback",
            BASE_cbBTC,
            BASE_WETH,
            1e6
        );
        assertEq(received, expected);
        _assertNoFallbackSwap(address(elfomofiRouter), vm.getRecordedLogs());
        assertEq(IERC20(BASE_USDC).balanceOf(tychoRouterAddr), 0);
    }

    /// With the book stale, the route still fills, through the fallback pool at its quote.
    function testStaleBookFillsThroughTheFallback() public {
        vm.warp(block.timestamp + 60);
        vm.prank(address(elfomofiRouter));
        uint256 v3Out = elfomofiRouter.quoteFallback(
            FallbackSwaps.swap(BASE_WETH, BASE_USDC, 0.1 ether, BOB),
            FallbackSwaps.uniswapV3(BASE_USDC_WETH_USV3)
        );

        uint256 received = _routerSwap(
            "test_single_encoding_strategy_elfomofi_fallback_sell_weth",
            BASE_WETH,
            BASE_USDC,
            0.1 ether
        );

        assertEq(received, v3Out);
    }

    /// Bob's swap through the Rust-encoded calldata `name`: what Bob receives is what the router
    /// reports, and neither router keeps any of either token.
    function _routerSwap(
        string memory name,
        address input,
        address output,
        uint256 amount
    ) internal returns (uint256 received) {
        deal(input, BOB, amount);
        uint256 before = IERC20(output).balanceOf(BOB);
        vm.startPrank(BOB);
        IERC20(input).approve(tychoRouterAddr, amount);
        (bool success, bytes memory result) =
            tychoRouterAddr.call(loadCallDataFromFile(name));
        vm.stopPrank();
        assertTrue(success, "Rust-encoded ElFomoFi fallback swap failed");
        received = abi.decode(result, (uint256));
        assertEq(IERC20(output).balanceOf(BOB) - before, received);
        _assertRouterDrained(address(elfomofiRouter), input, output);
        assertEq(IERC20(input).balanceOf(tychoRouterAddr), 0);
        assertEq(IERC20(output).balanceOf(tychoRouterAddr), 0);
    }
}
