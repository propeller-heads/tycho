pragma solidity ^0.8.26;

import "../TestUtils.sol";
import "../TychoRouterTestSetup.sol";
import {ALICE, Constants, USDC_ADDR, USDS_ADDR} from "../Constants.sol";
import {
    DOLLARSTORE,
    DollarStoreDeployment
} from "../deployments/DollarStore.sol";
import {SkyDeployment} from "../deployments/Sky.sol";
import {IERC20} from "@openzeppelin/contracts/token/ERC20/IERC20.sol";
import {
    IERC20Metadata
} from "@openzeppelin/contracts/token/ERC20/extensions/IERC20Metadata.sol";
import {Math} from "@openzeppelin/contracts/utils/math/Math.sol";
import {
    DollarStoreExecutor,
    DollarStoreExecutor__InvalidDataLength,
    DollarStoreExecutor__ZeroStoreAddress,
    IDollarStore
} from "../../src/executors/DollarStoreExecutor.sol";
import {TransferManager} from "../../src/TransferManager.sol";
import {TychoRouter__NegativeSlippage} from "@src/TychoRouterV3.sol";

address constant USDG_ADDR =
    address(0xe343167631d89B6Ffc58B88d6b7fB0228795491D);

contract DollarStoreExecutorExposed is DollarStoreExecutor {
    constructor(address store_) DollarStoreExecutor(store_) {}

    function decodeParams(bytes calldata data)
        external
        pure
        returns (address tokenIn, address tokenOut)
    {
        return _decodeData(data);
    }

    /// Approves the store for `amount` of `token`, as the Dispatcher does
    /// for a `ProtocolWillDebit` executor before it runs.
    function approveStore(address token, uint256 amount) external {
        IERC20(token).approve(address(store), amount);
    }
}

/// The store as the tests use it: the executor's `swapExactInput`, and the
/// quote, errors and queueing swap the tests check it against.
interface IDollarStoreTested is IDollarStore {
    error AssetNotListed(address asset);
    error InsufficientLiquidity(
        address wantAsset, uint256 fillableAmountOut, uint256 requestedAmountOut
    );

    function getSwapQuote(address offerAsset, address wantAsset, uint256 amount)
        external
        view
        returns (uint256);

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
}

/// Stands in for TychoRouter around one `executor.swap`: in one external
/// call, it does what the router has done by the time the executor runs, then
/// measures the swap. With `isolate` on, as `testGasOfSettledPositions` pins
/// it, forge runs each call from a test contract as its own transaction, so
/// the meter's call starts cold.
contract RoutedSwapMeter {
    /// Gas of `executor.swap(amountIn, tokenIn -> tokenOut)` paying
    /// `receiver`, after the steps a routed swap takes before it, in the same
    /// transaction:
    /// - unless `fromVault`, the input reaches the router (here a transfer
    ///   from the meter; in a route the user's `transferFrom` or the previous
    ///   hop's payout), which writes the router's balance of the input token.
    ///   A first hop funded from the router's vault moves no token in, so the
    ///   store's debit is the first write to that balance: for it the caller
    ///   funds the executor beforehand instead;
    /// - the Dispatcher calls the executor (`getTransferData`), which warms
    ///   it, and approves the store (`forceApprove`), which writes the
    ///   router's allowance; here `approveStore` does both;
    /// - the Dispatcher reads the receiver's balance of the output token.
    /// The gas estimator charges the transfer and the approval on their own;
    /// the store's own balances stay cold.
    function measure(
        DollarStoreExecutorExposed executor,
        address tokenIn,
        address tokenOut,
        uint256 amountIn,
        address receiver,
        bool fromVault
    ) external returns (uint256 gasUsed) {
        if (!fromVault) {
            IERC20(tokenIn).transfer(address(executor), amountIn);
        }
        executor.approveStore(tokenIn, amountIn);
        IERC20(tokenOut).balanceOf(receiver);
        uint256 before = gasleft();
        executor.swap(amountIn, abi.encodePacked(tokenIn, tokenOut), receiver);
        gasUsed = before - gasleft();
    }
}

/// A line of queued positions offering `offer` for `want`, and the swap of
/// `refillIn` for `refillOut` that refills what a same-direction swap settles
/// them from: the reserve of `want` on a line that pays from it, or, on a
/// spoke-to-hub line, the spoke's DLRS reserve, which caps what it pays.
struct SettleLine {
    address offer;
    address want;
    address refillIn;
    address refillOut;
}

/// Foundry's `cool` cheatcode, which marks an account and all its storage slots
/// cold. A stopgap: the vendored forge-std's `Vm` does not declare it yet;
/// remove this once it does and call `vm.cool`.
interface IVmCool {
    function cool(address target) external;
}

// The gas `DollarStoreState` charges (`SWAP_GAS` for a swap that settles no
// queued position, `SETTLE_GAS` for each position it settles). A test in
// tycho-simulation checks its constants against this file.
// `testGasOfSettledPositions` fails if either is below what it measures, or
// more than `GAS_SLACK` above.
string constant DOLLARSTORE_GAS_FILE = "test/assets/dollarstore_gas.json";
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
        uint256 max = IDollarStoreTested(DOLLARSTORE)
            .getSwapQuote(USDC_ADDR, USDG_ADDR, type(uint256).max);
        _fund(USDC_ADDR, max + 1);
        // swapExactInput never queues: it fills everything or reverts.
        vm.expectRevert(
            abi.encodeWithSelector(
                IDollarStoreTested.InsufficientLiquidity.selector,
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
                IDollarStoreTested.AssetNotListed.selector, WETH_ADDR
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
    /// position is paid on, on three lines: the hub's USDS -> USDC, which pays
    /// USDC, and the USDG spoke's USDC -> USDG and USDG -> USDC. A USDG payout
    /// costs more than a USDC one, and a spoke settle from reserves writes the
    /// spoke's DLRS reserve. Positions are queued behind a drained reserve
    /// (`_queue`); a swap the other way fills them as the opposite queue, and
    /// a swap the same way settles them from reserves, after a refill, before
    /// its own fill. Each swap is measured as it runs inside a route
    /// (`_routedGas`).
    /// forge-config: default.isolate = true
    function testGasOfSettledPositions() public {
        string memory gasJson = vm.readFile(DOLLARSTORE_GAS_FILE);
        uint256 swapGas = vm.parseJsonUint(gasJson, ".swap_gas");
        uint256 settleGas = vm.parseJsonUint(gasJson, ".settle_gas");
        vm.startStateDiffRecording();
        // No queued position, on each route kind: hub to spoke, spoke to hub
        // (which also reads the spoke's minimum DLRS reserve), and hub to hub
        // both ways, each with its input transferred in and as a first hop
        // funded from the vault. The base is the dearest.
        address[2][4] memory kinds = [
            [USDC_ADDR, USDG_ADDR],
            [USDG_ADDR, USDC_ADDR],
            [USDS_ADDR, USDC_ADDR],
            [USDC_ADDR, USDS_ADDR]
        ];
        uint256 dearest;
        for (uint256 i = 0; i < kinds.length; i++) {
            (address tokenIn, address tokenOut) = (kinds[i][0], kinds[i][1]);
            uint256 amountIn = _tokens(tokenIn, 1_000);
            uint256 transferred = _routedGas(tokenIn, tokenOut, amountIn, false);
            uint256 fromVault = _routedGas(tokenIn, tokenOut, amountIn, true);
            emit log_named_address("reserve only, from", tokenIn);
            emit log_named_address("  to", tokenOut);
            emit log_named_uint("  input transferred in", transferred);
            emit log_named_uint("  first hop from the vault", fromVault);
            dearest = Math.max(dearest, Math.max(transferred, fromVault));
        }
        emit log_named_uint("dearest", dearest);
        assertLe(dearest, swapGas);
        assertGe(dearest + GAS_SLACK, swapGas);
        SettleLine[3] memory lines = [
            SettleLine(USDS_ADDR, USDC_ADDR, USDC_ADDR, USDG_ADDR),
            SettleLine(USDC_ADDR, USDG_ADDR, USDG_ADDR, USDS_ADDR),
            SettleLine(USDG_ADDR, USDC_ADDR, USDS_ADDR, USDG_ADDR)
        ];
        uint256 mostPerPosition;
        for (uint256 l = 0; l < lines.length; l++) {
            uint256 most = _settleGas(lines[l], swapGas, settleGas);
            if (most > mostPerPosition) mostPerPosition = most;
        }
        emit log_named_uint("most per position", mostPerPosition);
        assertGe(mostPerPosition + GAS_SLACK, settleGas);
    }

    /// Measures swaps settling 1, 2, 4 and 8 positions of `line` on both
    /// paths, checks each against `swapGas + k * settleGas`, and returns the
    /// most a position cost above `swapGas`.
    function _settleGas(
        SettleLine memory line,
        uint256 swapGas,
        uint256 settleGas
    ) internal returns (uint256 mostPerPosition) {
        (address offer, address want) = (line.offer, line.want);
        emit log_named_address("line offering", offer);
        emit log_named_address("  for", want);
        uint8[4] memory counts = [1, 2, 4, 8];
        for (uint256 i = 0; i < counts.length; i++) {
            uint256 k = counts[i];
            uint256 snapshot = vm.snapshotState();
            _queue(offer, want, k);
            uint256 opposite =
                _routedGas(want, offer, _tokens(want, k * 1_000), false);
            vm.revertToState(snapshot);
            _queue(offer, want, k);
            _swap(
                line.refillIn,
                line.refillOut,
                _tokens(line.refillIn, k * 1_000 + 10_000)
            );
            uint256 same = _routedGas(offer, want, _tokens(offer, 1_000), false);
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
    }

    /// Drains what the store pays out for `offer` -> `want`, then queues `k`
    /// positions of 1,000 `offer` for `want`, each from its own owner.
    function _queue(address offer, address want, uint256 k) internal {
        // Every line pays out at the fork block, so there is always one.
        uint256 fillable = IDollarStoreTested(DOLLARSTORE)
            .getSwapQuote(offer, want, type(uint256).max);
        _swap(
            offer,
            want,
            fillable * 10 ** _decimals(offer) / 10 ** _decimals(want)
        );
        for (uint256 i = 0; i < k; i++) {
            address owner = address(uint160(0xA000 + i));
            uint256 amount = _tokens(offer, 1_000);
            _pay(owner, offer, amount);
            vm.prank(owner);
            (,, uint256 queued, uint256 positionId) = IDollarStoreTested(
                    DOLLARSTORE
                )
                .swapOrQueue(offer, want, amount, 0, vm.getBlockTimestamp());
            assertEq(queued, amount);
            assertTrue(positionId != 0);
        }
    }

    /// Swaps `amount` of `tokenIn` for `tokenOut` on the store, outside any
    /// measurement: it pays `tokenIn` into the store's reserve.
    function _swap(address tokenIn, address tokenOut, uint256 amount) internal {
        address swapper = address(0xF111);
        _pay(swapper, tokenIn, amount);
        vm.prank(swapper);
        IDollarStoreTested(DOLLARSTORE)
            .swapExactInput(
                tokenIn, tokenOut, amount, 0, swapper, vm.getBlockTimestamp()
            );
    }

    /// `whole` tokens of `token`, in its smallest unit.
    function _tokens(address token, uint256 whole)
        internal
        view
        returns (uint256)
    {
        return whole * 10 ** _decimals(token);
    }

    function _decimals(address token) internal view returns (uint256) {
        return IERC20Metadata(token).decimals();
    }

    function _pay(address to, address token, uint256 amount) internal {
        deal(token, to, amount);
        vm.prank(to);
        IERC20(token).approve(DOLLARSTORE, amount);
    }

    /// Gas of `executor.swap(amountIn, tokenIn -> tokenOut)` as it runs inside
    /// a routed swap (`RoutedSwapMeter`), `fromVault` as a first hop funded
    /// from the router's vault. It cools every account recorded since the
    /// previous measurement, as a solver's first swap on the store finds
    /// them; with `isolate` pinned, forge also starts the meter's call cold.
    /// Recording resumes after.
    function _routedGas(
        address tokenIn,
        address tokenOut,
        uint256 amountIn,
        bool fromVault
    ) internal returns (uint256 gasUsed) {
        // The router holds a vault-funded input already; otherwise `measure`
        // moves it to the executor before it reads `gasleft()`.
        deal(tokenIn, fromVault ? address(executor) : address(meter), amountIn);
        Vm.AccountAccess[] memory accesses = vm.stopAndReturnStateDiff();
        for (uint256 i = 0; i < accesses.length; i++) {
            _cool(accesses[i].account);
            for (uint256 j = 0; j < accesses[i].storageAccesses.length; j++) {
                _cool(accesses[i].storageAccesses[j].account);
            }
        }
        gasUsed = meter.measure(
            executor, tokenIn, tokenOut, amountIn, BOB, fromVault
        );
        vm.startStateDiffRecording();
    }

    function _cool(address account) internal {
        if (account != address(vm) && account != address(this)) {
            IVmCool(address(vm)).cool(account);
        }
    }

    /// Mirrors ProtocolWillDebit: the router holds the input and approves the
    /// store; here the executor plays the router.
    function _fund(address token, uint256 amount) internal {
        _pay(address(executor), token, amount);
    }
}

contract DollarStoreRouterTest is
    TychoRouterTestSetup,
    DollarStoreDeployment,
    SkyDeployment
{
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
