pragma solidity ^0.8.26;

import "../TychoRouterTestSetup.sol";
import {IERC20} from "@openzeppelin/contracts/token/ERC20/IERC20.sol";
import {
    DollarStoreExecutor,
    DollarStoreExecutor__InvalidDataLength,
    DollarStoreExecutor__ZeroStoreAddress
} from "../../src/executors/DollarStoreExecutor.sol";
import {TransferManager} from "../../src/TransferManager.sol";
import {TychoRouter__NegativeSlippage} from "@src/TychoRouterV3.sol";

contract DollarStoreExecutorExposed is DollarStoreExecutor {
    constructor(address store_) DollarStoreExecutor(store_) {}

    function decodeParams(bytes calldata data)
        external
        pure
        returns (address tokenIn, address tokenOut)
    {
        return _decodeData(data);
    }
}

interface IDollarStoreView {
    error AssetNotListed(address asset);
    error InsufficientLiquidity(
        address wantAsset, uint256 fillableAmountOut, uint256 requestedAmountOut
    );

    function getSwapQuote(address offerAsset, address wantAsset, uint256 amount)
        external
        view
        returns (uint256);
}

/// What the gas test needs from the store beyond the quote.
interface IDollarStoreQueue {
    function swapOrQueue(
        address offerAsset,
        address wantAsset,
        uint256 amount,
        uint256 minAmountOut,
        uint256 deadline
    )
        external
        returns (
            uint256 amountIn,
            uint256 amountOut,
            uint256 amountInQueued,
            uint256 positionId
        );

    function swapExactInput(
        address offerAsset,
        address wantAsset,
        uint256 amount,
        uint256 minAmountOut,
        address recipient,
        uint256 deadline
    ) external returns (uint256 amountIn, uint256 amountOut);
}

/// Stands in for TychoRouter around one `executor.swap`: it touches what the
/// router has touched by the time the executor runs, then measures the swap.
/// Both happen in one external call. Forge runs each call from a test contract
/// as its own transaction: `isolate` is on by default, and foundry.toml leaves
/// it. So accounts warmed by one call are cold again in the next.
contract RoutedSwapMeter {
    /// Gas of `executor.swap(amountIn, tokenIn -> tokenOut)` paying
    /// `receiver`. The router's `transferFrom` of the user's input (or, on a
    /// later hop, the previous hop's output check) has warmed the input token
    /// and the router's balance in it, its approval of the store the
    /// allowance, and the Dispatcher's balance check the output token and the
    /// receiver's balance. A vault-funded first hop leaves the router's input
    /// balance cold, but its approval wrote the allowance in the same
    /// transaction, which makes the store's allowance update cheaper by about
    /// as much. The gas estimator charges the transfer and the approval on
    /// their own. The store's own balances stay cold.
    function measure(
        DollarStoreExecutor executor,
        address tokenIn,
        address tokenOut,
        uint256 amountIn,
        address receiver
    ) external returns (uint256 gasUsed) {
        IERC20(tokenIn).balanceOf(address(executor));
        IERC20(tokenIn).allowance(address(executor), address(executor.store()));
        IERC20(tokenOut).balanceOf(receiver);
        uint256 before = gasleft();
        executor.swap(amountIn, abi.encodePacked(tokenIn, tokenOut), receiver);
        gasUsed = before - gasleft();
    }
}

/// Foundry's `cool` cheatcode, which this forge-std's `Vm` does not declare:
/// marks an account and all its storage slots cold.
interface IVmCool {
    function cool(address target) external;
}

// The gas `DollarStoreState` charges (`SWAP_GAS` for a swap that settles no
// queued position, `SETTLE_GAS` for each position it settles), from the file
// the simulation's own test checks its constants against.
// `testGasOfSettledPositions` fails if either is below what it measures, or
// more than `GAS_SLACK` above.
string constant DOLLARSTORE_GAS_FILE =
    "../../tycho-simulation/src/evm/protocol/dollarstore/assets/gas.json";
uint256 constant GAS_SLACK = 5_000;

// Hub: ~1.46M USDC, ~0.62M USDS. USDG spoke: ~1.93M USDG. Every feed fresh
// and on peg.
uint256 constant DOLLARSTORE_FORK_BLOCK = 26424000;

contract DollarStoreExecutorTest is TestUtils, Constants {
    DollarStoreExecutorExposed executor;
    RoutedSwapMeter meter;

    function setUp() public {
        vm.createSelectFork(vm.rpcUrl("mainnet"), DOLLARSTORE_FORK_BLOCK);
        executor = new DollarStoreExecutorExposed(DOLLARSTORE);
        meter = new RoutedSwapMeter();
    }

    function testConstructorConfig() public view {
        assertEq(address(executor.store()), DOLLARSTORE);
    }

    function testConstructorRevertsOnZeroAddress() public {
        vm.expectRevert(DollarStoreExecutor__ZeroStoreAddress.selector);
        new DollarStoreExecutorExposed(address(0));
    }

    function testDecodeParams() public view {
        (address tokenIn, address tokenOut) =
            executor.decodeParams(abi.encodePacked(USDC_ADDR, USDG_ADDR));
        assertEq(tokenIn, USDC_ADDR);
        assertEq(tokenOut, USDG_ADDR);
    }

    function testDecodeParamsRejectsShortData() public {
        vm.expectRevert(DollarStoreExecutor__InvalidDataLength.selector);
        executor.decodeParams(abi.encodePacked(USDC_ADDR));
    }

    function testDecodeParamsRejectsLongData() public {
        vm.expectRevert(DollarStoreExecutor__InvalidDataLength.selector);
        executor.decodeParams(abi.encodePacked(USDC_ADDR, USDG_ADDR, uint8(0)));
    }

    function testGetTransferData() public view {
        (
            TransferManager.TransferType transferType,
            address receiver,
            address tokenIn,
            address tokenOut,
            bool outputToRouter
        ) = executor.getTransferData(abi.encodePacked(USDC_ADDR, USDG_ADDR));
        assertEq(
            uint8(transferType),
            uint8(TransferManager.TransferType.ProtocolWillDebit)
        );
        assertEq(receiver, DOLLARSTORE);
        assertEq(tokenIn, USDC_ADDR);
        assertEq(tokenOut, USDG_ADDR);
        assertFalse(outputToRouter);
    }

    function testFundsExpectedAddress() public view {
        assertEq(
            executor.fundsExpectedAddress(
                abi.encodePacked(USDC_ADDR, USDG_ADDR)
            ),
            address(this)
        );
    }

    function testSwapUsdcToUsdg() public {
        uint256 amountIn = 10_000e6;
        _fund(USDC_ADDR, amountIn);
        executor.swap(amountIn, abi.encodePacked(USDC_ADDR, USDG_ADDR), BOB);
        assertEq(IERC20(USDG_ADDR).balanceOf(BOB), amountIn);
        assertEq(IERC20(USDC_ADDR).balanceOf(address(executor)), 0);
    }

    function testSwapUsdsToUsdcLeavesSubUnitDust() public {
        uint256 amountIn = 10_000e18 + 123;
        _fund(USDS_ADDR, amountIn);
        uint256 before = IERC20(USDC_ADDR).balanceOf(BOB);
        executor.swap(amountIn, abi.encodePacked(USDS_ADDR, USDC_ADDR), BOB);
        assertEq(IERC20(USDC_ADDR).balanceOf(BOB) - before, 10_000e6);
        assertEq(IERC20(USDS_ADDR).balanceOf(address(executor)), 123);
    }

    function testSwapRevertsWhenNotFullyFillable() public {
        uint256 max = IDollarStoreView(DOLLARSTORE)
            .getSwapQuote(USDC_ADDR, USDG_ADDR, type(uint256).max);
        _fund(USDC_ADDR, max + 1);
        // swapExactInput never queues: it fills everything or reverts.
        vm.expectRevert(
            abi.encodeWithSelector(
                IDollarStoreView.InsufficientLiquidity.selector,
                USDG_ADDR,
                max,
                max + 1
            )
        );
        executor.swap(max + 1, abi.encodePacked(USDC_ADDR, USDG_ADDR), BOB);
    }

    function testSwapRevertsForUnlistedToken() public {
        _fund(WETH_ADDR, 1 ether);
        vm.expectRevert(
            abi.encodeWithSelector(
                IDollarStoreView.AssetNotListed.selector, WETH_ADDR
            )
        );
        executor.swap(1 ether, abi.encodePacked(WETH_ADDR, USDC_ADDR), BOB);
    }

    function testDecodeIntegration() public view {
        (address tokenIn, address tokenOut) = executor.decodeParams(
            loadCallDataFromFile("test_encode_dollarstore_usdc_usdg")
        );
        assertEq(tokenIn, USDC_ADDR);
        assertEq(tokenOut, USDG_ADDR);
    }

    /// Measures the gas `DollarStoreState` charges: a swap that settles no
    /// queued position, then swaps that settle 1, 2, 4 and 8, on both paths a
    /// position is paid on. USDS -> USDC positions are queued behind a drained
    /// hub USDC reserve; a USDC -> USDS swap fills them as the opposite queue,
    /// and a USDS -> USDC swap settles them from reserves (after a USDC -> USDG
    /// swap refills the hub's USDC) before its own fill. Each swap is measured
    /// as it runs inside a route (`_routedGas`).
    function testGasOfSettledPositions() public {
        string memory gasJson = vm.readFile(DOLLARSTORE_GAS_FILE);
        uint256 swapGas = vm.parseJsonUint(gasJson, ".swap_gas");
        uint256 settleGas = vm.parseJsonUint(gasJson, ".settle_gas");
        vm.startStateDiffRecording();
        // No queued position, on each route kind: hub to spoke, spoke to hub
        // (which also reads the spoke's minimum DLRS reserve), and hub to hub
        // both ways. The base is the dearest.
        uint256 toSpoke = _routedGas(USDC_ADDR, USDG_ADDR, 1_000e6);
        uint256 toHub = _routedGas(USDG_ADDR, USDC_ADDR, 1_000e6);
        uint256 hubUsdc = _routedGas(USDS_ADDR, USDC_ADDR, 1_000e18);
        uint256 hubUsds = _routedGas(USDC_ADDR, USDS_ADDR, 1_000e6);
        emit log_named_uint("reserve only, hub to spoke", toSpoke);
        emit log_named_uint("reserve only, spoke to hub", toHub);
        emit log_named_uint("reserve only, USDS to USDC", hubUsdc);
        emit log_named_uint("reserve only, USDC to USDS", hubUsds);
        uint256 dearest = _max(_max(toSpoke, toHub), _max(hubUsdc, hubUsds));
        assertLe(dearest, swapGas);
        assertGe(dearest + GAS_SLACK, swapGas);
        uint256 mostPerPosition;
        uint8[4] memory counts = [1, 2, 4, 8];
        for (uint256 i = 0; i < counts.length; i++) {
            uint256 k = counts[i];
            uint256 snapshot = vm.snapshotState();
            _queueUsdsForUsdc(k);
            uint256 opposite = _routedGas(USDC_ADDR, USDS_ADDR, k * 1_000e6);
            vm.revertToState(snapshot);
            _queueUsdsForUsdc(k);
            _refillHubUsdc(k * 1_000e6 + 10_000e6);
            uint256 same = _routedGas(USDS_ADDR, USDC_ADDR, 1_000e18);
            vm.revertToState(snapshot);
            emit log_named_uint("positions", k);
            emit log_named_uint("  opposite queue", opposite);
            emit log_named_uint("  same direction", same);
            for (uint256 j = 0; j < 2; j++) {
                uint256 measured = j == 0 ? opposite : same;
                assertLe(measured, swapGas + k * settleGas);
                // What each position costs above the base the simulation
                // charges, so `SWAP_GAS + k * SETTLE_GAS` covers the swap.
                assertGt(measured, swapGas, "settling cost nothing");
                uint256 perPosition = (measured - swapGas) / k;
                if (perPosition > mostPerPosition) {
                    mostPerPosition = perPosition;
                }
            }
        }
        emit log_named_uint("most per position", mostPerPosition);
        assertGe(mostPerPosition + GAS_SLACK, settleGas);
    }

    /// Drains the hub's USDC, then queues `k` positions of 1,000 USDS for
    /// USDC, each from its own owner.
    function _queueUsdsForUsdc(uint256 k) internal {
        uint256 hubUsdc = IDollarStoreView(DOLLARSTORE)
            .getSwapQuote(USDS_ADDR, USDC_ADDR, type(uint256).max);
        address drainer = address(0xD4A1);
        _pay(drainer, USDS_ADDR, hubUsdc * 1e12);
        vm.prank(drainer);
        IDollarStoreQueue(DOLLARSTORE)
            .swapExactInput(
                USDS_ADDR,
                USDC_ADDR,
                hubUsdc * 1e12,
                0,
                drainer,
                block.timestamp
            );
        for (uint256 i = 0; i < k; i++) {
            address owner = address(uint160(0xA000 + i));
            _pay(owner, USDS_ADDR, 1_000e18);
            vm.prank(owner);
            (,, uint256 queued, uint256 positionId) = IDollarStoreQueue(
                    DOLLARSTORE
                )
                .swapOrQueue(USDS_ADDR, USDC_ADDR, 1_000e18, 0, block.timestamp);
            assertEq(queued, 1_000e18);
            assertTrue(positionId != 0);
        }
    }

    /// Adds `amount` of USDC to the hub reserve: a USDC -> USDG swap pays the
    /// USDG spoke and leaves the USDC in the hub.
    function _refillHubUsdc(uint256 amount) internal {
        address refiller = address(0xF111);
        _pay(refiller, USDC_ADDR, amount);
        vm.prank(refiller);
        IDollarStoreQueue(DOLLARSTORE)
            .swapExactInput(
                USDC_ADDR, USDG_ADDR, amount, 0, refiller, block.timestamp
            );
    }

    function _pay(address to, address token, uint256 amount) internal {
        deal(token, to, amount);
        vm.prank(to);
        IERC20(token).approve(DOLLARSTORE, amount);
    }

    /// Gas of `executor.swap(amountIn, tokenIn -> tokenOut)` as it runs inside
    /// a routed swap (`RoutedSwapMeter`), with every account the setup touched
    /// cold, as a solver's first swap on the store would find it. The accounts
    /// are cooled explicitly too, so the measurement does not depend on forge
    /// starting each call cold. Recording resumes after.
    function _routedGas(address tokenIn, address tokenOut, uint256 amountIn)
        internal
        returns (uint256 gasUsed)
    {
        _fund(tokenIn, amountIn);
        Vm.AccountAccess[] memory accesses = vm.stopAndReturnStateDiff();
        for (uint256 i = 0; i < accesses.length; i++) {
            _cool(accesses[i].account);
            for (uint256 j = 0; j < accesses[i].storageAccesses.length; j++) {
                _cool(accesses[i].storageAccesses[j].account);
            }
        }
        gasUsed = meter.measure(executor, tokenIn, tokenOut, amountIn, BOB);
        vm.startStateDiffRecording();
    }

    function _max(uint256 a, uint256 b) internal pure returns (uint256) {
        return a > b ? a : b;
    }

    function _cool(address account) internal {
        if (account != address(vm) && account != address(this)) {
            IVmCool(address(vm)).cool(account);
        }
    }

    /// Mirrors ProtocolWillDebit: the router holds the input and approves the
    /// store; here the executor plays the router.
    function _fund(address token, uint256 amount) internal {
        deal(token, address(executor), amount);
        vm.prank(address(executor));
        IERC20(token).approve(DOLLARSTORE, amount);
    }
}

contract DollarStoreRouterTest is TychoRouterTestSetup {
    function getForkBlock() public pure override returns (uint256) {
        return DOLLARSTORE_FORK_BLOCK;
    }

    function testSingleSwapUsdcToUsdg() public {
        uint256 amountIn = 10_000e6;
        bytes memory callData = loadCallDataFromFile(
            "test_single_encoding_strategy_dollarstore_usdc_usdg"
        );
        deal(USDC_ADDR, ALICE, amountIn);
        vm.startPrank(ALICE);
        IERC20(USDC_ADDR).approve(tychoRouterAddr, amountIn);
        (bool success,) = tychoRouterAddr.call(callData);
        vm.stopPrank();

        assertTrue(success, "Call Failed");
        assertEq(IERC20(USDG_ADDR).balanceOf(ALICE), amountIn);
        assertEq(IERC20(USDC_ADDR).balanceOf(ALICE), 0);
        assertEq(IERC20(USDC_ADDR).balanceOf(tychoRouterAddr), 0);
        assertEq(IERC20(USDG_ADDR).balanceOf(tychoRouterAddr), 0);
    }

    /// An 18-decimal input that is not whole units: the store takes the whole
    /// units, the remainder stays at the router, and the Dispatcher revokes
    /// the unused allowance.
    function testSingleSwapUsdsToUsdcWithSubUnitInput() public {
        uint256 amountIn = 10_000e18 + 123;
        bytes memory callData = loadCallDataFromFile(
            "test_single_encoding_strategy_dollarstore_usds_usdc_sub_unit"
        );
        deal(USDS_ADDR, ALICE, amountIn);
        uint256 usdcBefore = IERC20(USDC_ADDR).balanceOf(ALICE);
        vm.startPrank(ALICE);
        IERC20(USDS_ADDR).approve(tychoRouterAddr, amountIn);
        (bool success,) = tychoRouterAddr.call(callData);
        vm.stopPrank();

        assertTrue(success, "Call Failed");
        assertEq(IERC20(USDC_ADDR).balanceOf(ALICE) - usdcBefore, 10_000e6);
        assertEq(IERC20(USDS_ADDR).balanceOf(tychoRouterAddr), 123);
        assertEq(IERC20(USDS_ADDR).allowance(tychoRouterAddr, DOLLARSTORE), 0);
    }

    /// USDS -> USDC on the hub, then USDC -> USDG on the spoke: the second
    /// hop is funded only by the first hop's output.
    function testSequentialSwapUsdsToUsdcToUsdg() public {
        uint256 amountIn = 10_000e18;
        bytes memory callData = loadCallDataFromFile(
            "test_sequential_encoding_strategy_dollarstore_usds_usdc_usdg"
        );
        deal(USDS_ADDR, ALICE, amountIn);
        vm.startPrank(ALICE);
        IERC20(USDS_ADDR).approve(tychoRouterAddr, amountIn);
        (bool success,) = tychoRouterAddr.call(callData);
        vm.stopPrank();

        assertTrue(success, "Call Failed");
        assertEq(IERC20(USDG_ADDR).balanceOf(ALICE), 10_000e6);
        assertEq(IERC20(USDC_ADDR).balanceOf(tychoRouterAddr), 0);
        assertEq(IERC20(USDG_ADDR).balanceOf(tychoRouterAddr), 0);
    }

    /// The client takes 1% of the output into the router's vault, so the
    /// executor pays the router rather than Alice. Alice's minimum output is
    /// exactly what is left, so the slippage check binds.
    function testSingleSwapUsdcToUsdgWithClientFee() public {
        uint256 amountIn = 10_000e6;
        deal(USDC_ADDR, ALICE, amountIn);
        vm.startPrank(ALICE);
        IERC20(USDC_ADDR).approve(tychoRouterAddr, amountIn);
        (bool success,) = tychoRouterAddr.call(
            loadCallDataFromFile(
                "test_single_encoding_strategy_dollarstore_usdc_usdg_with_client_fee"
            )
        );
        vm.stopPrank();

        assertTrue(success, "Call Failed");
        assertEq(IERC20(USDG_ADDR).balanceOf(ALICE), 9_900e6);
        assertEq(
            tychoRouter.balanceOf(
                clientFeeReceiver, uint256(uint160(USDG_ADDR))
            ),
            100e6
        );
        assertEq(IERC20(USDC_ADDR).balanceOf(ALICE), 0);
        assertEq(IERC20(USDC_ADDR).balanceOf(tychoRouterAddr), 0);
    }

    /// 10,000 USDC -> USDS, 60% through the DollarStore hub and the rest
    /// through Sky's UsdsPsmWrapper: each leg is funded with its share of the
    /// input, and both pay 1:1.
    function testSplitSwapUsdcToUsdsWithSky() public {
        uint256 amountIn = 10_000e6;
        deal(USDC_ADDR, ALICE, amountIn);
        uint256 storeUsdc = IERC20(USDC_ADDR).balanceOf(DOLLARSTORE);
        uint256 usdsBefore = IERC20(USDS_ADDR).balanceOf(ALICE);
        vm.startPrank(ALICE);
        IERC20(USDC_ADDR).approve(tychoRouterAddr, amountIn);
        (bool success,) = tychoRouterAddr.call(
            loadCallDataFromFile(
                "test_split_encoding_strategy_dollarstore_sky_usdc_usds"
            )
        );
        vm.stopPrank();

        assertTrue(success, "Call Failed");
        assertEq(IERC20(USDS_ADDR).balanceOf(ALICE) - usdsBefore, 10_000e18);
        assertEq(IERC20(USDC_ADDR).balanceOf(DOLLARSTORE) - storeUsdc, 6_000e6);
        assertEq(IERC20(USDC_ADDR).balanceOf(ALICE), 0);
        assertEq(IERC20(USDC_ADDR).balanceOf(tychoRouterAddr), 0);
        assertEq(IERC20(USDS_ADDR).balanceOf(tychoRouterAddr), 0);
    }

    /// The same trade asking for one unit more than it delivers after the
    /// client fee.
    function testSingleSwapUsdcToUsdgRefusesOneUnitMore() public {
        uint256 amountIn = 10_000e6;
        deal(USDC_ADDR, ALICE, amountIn);
        vm.startPrank(ALICE);
        IERC20(USDC_ADDR).approve(tychoRouterAddr, amountIn);
        vm.expectRevert(
            abi.encodeWithSelector(
                TychoRouter__NegativeSlippage.selector, 9_900e6, 9_900e6 + 1
            )
        );
        (bool success,) = tychoRouterAddr.call(
            loadCallDataFromFile(
                "test_single_encoding_strategy_dollarstore_usdc_usdg_min_out_one_above"
            )
        );
        vm.stopPrank();
        // With an expected revert, the low-level call reports success once the
        // revert matched.
        assertTrue(success, "Call did not revert as expected");
    }
}
