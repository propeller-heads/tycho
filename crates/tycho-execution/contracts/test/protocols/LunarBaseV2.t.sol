pragma solidity ^0.8.26;

import {IERC20} from "@openzeppelin/contracts/token/ERC20/IERC20.sol";
import {LunarBaseDeployment} from "../deployments/LunarBase.sol";
import {TestUtils} from "../TestUtils.sol";
import {TychoRouter__NegativeSlippage} from "@src/TychoRouterV3.sol";
import {TransferManager} from "@src/TransferManager.sol";
import {ETH_ADDRESS} from "../../lib/NativeETH.sol";
import {TychoRouterTestSetup} from "../TychoRouterTestSetup.sol";
import {
    LUNARBASE_V2_CORE,
    LunarBaseV2Deployment
} from "../deployments/LunarBaseV2.sol";
import {
    LunarBaseV2Executor,
    LunarBaseV2Executor__InvalidCore,
    LunarBaseV2Executor__InvalidDataLength,
    LunarBaseV2Executor__InvalidPair,
    LunarBaseV2Executor__InvalidLane
} from "@src/executors/LunarBaseV2Executor.sol";

/// The BSC deployment is paused at this block. Only on the fork, supply inventory
/// and fresh synthetic quotes so all three lanes can execute in both directions.
interface ILunarBaseV2Fixture {
    error EnforcedPause();
    error QuoteUnavailable();

    struct Curve {
        uint32 gEqPpm;
        uint32 gImbPpm;
        uint32 qMaxBps;
        uint32 sMaxBps;
        uint32 dMinBps;
        int32 dMaxBps;
    }

    struct Update {
        address asset;
        Curve config;
        uint8 fields;
        uint256 pushDeadline;
    }

    struct Price {
        address asset;
        uint40 price;
    }

    function owner() external view returns (address);
    function OPERATOR_1() external view returns (address);
    function unpause() external;
    function setLanePaused(address asset, bool paused) external;
    function setPartnerInfo(
        address router,
        address asset,
        uint24 share,
        uint24 markup,
        address operator
    ) external;
    function sync(address asset) external;
    function updateCurves_0x01b3aa9c(
        uint40 deadline,
        Update[] calldata curves,
        Price[] calldata prices
    ) external;
    function update_0x102f01b9f(uint40 deadline, Price[] calldata prices)
        external;
    function quoteExactIn(uint256 amountIn, address tokenIn, address tokenOut)
        external
        view
        returns (uint256);
}

abstract contract LunarBaseV2Constants {
    uint256 internal constant FORK_BLOCK = 139_494_000;
    ILunarBaseV2Fixture internal constant CORE =
        ILunarBaseV2Fixture(LUNARBASE_V2_CORE);
    address internal constant CASH = 0x55d398326f99059fF775485246999027B3197955;
    address internal constant BTCB = 0x7130d2A12B9BCbFAe4f2634d864A1Ee1Ce3Ead9c;
    address internal constant NVDAB =
        0x02Fca66C1D1aFB4E2A7884261eB00F63598a7436;
}

contract LunarBaseV2ExecutorTest is TestUtils, LunarBaseV2Constants {
    LunarBaseV2Executor internal executor;

    function setUp() public {
        vm.createSelectFork(vm.rpcUrl("bsc"), FORK_BLOCK);
        executor = new LunarBaseV2Executor(address(CORE));
    }

    function testZeroCoreReverts() public {
        vm.expectRevert(LunarBaseV2Executor__InvalidCore.selector);
        new LunarBaseV2Executor(address(0));
    }

    function testRustEncodedNativeInput() public view {
        bytes memory data = loadCallDataFromFile("test_encode_lunarbase_v2");
        assertEq(executor.fundsExpectedAddress(data), address(this));
        (
            TransferManager.TransferType kind,
            address receiver,
            address tokenIn,
            address tokenOut,
            bool outputToRouter
        ) = executor.getTransferData(data);
        assertEq(
            uint8(kind),
            uint8(TransferManager.TransferType.TransferNativeInExecutor)
        );
        assertEq(receiver, address(0));
        assertEq(tokenIn, ETH_ADDRESS);
        assertEq(tokenOut, CASH);
        assertFalse(outputToRouter);
    }

    function testCashInputOnlyApprovesCore() public view {
        (
            TransferManager.TransferType kind,
            address receiver,
            address tokenIn,
            address tokenOut,
            bool outputToRouter
        ) = executor.getTransferData(abi.encodePacked(uint64(2), CASH, BTCB));
        assertEq(
            uint8(kind), uint8(TransferManager.TransferType.ProtocolWillDebit)
        );
        assertEq(receiver, address(CORE));
        assertEq(tokenIn, CASH);
        assertEq(tokenOut, BTCB);
        assertFalse(outputToRouter);
    }

    function testRejectsLegacyDataAndInvalidPairs() public {
        vm.expectRevert(LunarBaseV2Executor__InvalidDataLength.selector);
        executor.getTransferData(abi.encodePacked(address(CORE), BTCB, CASH));
        vm.expectRevert(LunarBaseV2Executor__InvalidPair.selector);
        executor.getTransferData(abi.encodePacked(uint64(0), address(0), CASH));
        vm.expectRevert(LunarBaseV2Executor__InvalidPair.selector);
        executor.getTransferData(abi.encodePacked(uint64(1), BTCB, NVDAB));
        vm.expectRevert(LunarBaseV2Executor__InvalidPair.selector);
        executor.getTransferData(abi.encodePacked(uint64(0), CASH, CASH));
        vm.expectRevert(LunarBaseV2Executor__InvalidLane.selector);
        executor.getTransferData(abi.encodePacked(uint64(1), BTCB, CASH));
    }
}

contract TychoRouterForLunarBaseV2Test is
    TychoRouterTestSetup,
    LunarBaseDeployment,
    LunarBaseV2Deployment,
    LunarBaseV2Constants
{
    address[3] internal assets = [ETH_ADDRESS, NVDAB, BTCB];

    function getChain() public pure override returns (string memory) {
        return "bsc";
    }

    function getForkBlock() public pure override returns (uint256) {
        return FORK_BLOCK;
    }

    function _activateLanes() private {
        deal(address(CORE), 3 ether);
        deal(BTCB, address(CORE), 0.1 ether);
        deal(NVDAB, address(CORE), 10 ether);
        uint40 deadline = uint40(block.number + 120);
        ILunarBaseV2Fixture.Update[] memory curves =
            new ILunarBaseV2Fixture.Update[](3);
        ILunarBaseV2Fixture.Price[] memory prices =
            new ILunarBaseV2Fixture.Price[](3);
        uint40[3] memory anchors =
            [uint40(650_000_000), 180_000_000, 95_000_000_000];
        for (uint256 i; i < assets.length; ++i) {
            CORE.sync(assets[i]);
            curves[i] = ILunarBaseV2Fixture.Update(
                assets[i],
                ILunarBaseV2Fixture.Curve(1000, 2000, 5000, 5000, 25, 4975),
                63,
                deadline
            );
            prices[i] = ILunarBaseV2Fixture.Price(assets[i], anchors[i]);
        }
        vm.startPrank(CORE.owner());
        CORE.unpause();
        for (uint256 i; i < assets.length; ++i) {
            CORE.setLanePaused(assets[i], false);
        }
        vm.stopPrank();

        vm.startPrank(CORE.OPERATOR_1());
        CORE.updateCurves_0x01b3aa9c(deadline, curves, prices);
        CORE.update_0x102f01b9f(deadline, prices);
        vm.stopPrank();
    }

    function testGloballyPausedCoreRejectsNativeInput() public {
        _expectNativeRevert(ILunarBaseV2Fixture.EnforcedPause.selector);
    }

    function testPausedLaneLeavesAnotherLaneTradable() public {
        _activateLanes();
        vm.prank(CORE.owner());
        CORE.setLanePaused(ETH_ADDRESS, true);
        _expectNativeRevert(ILunarBaseV2Fixture.QuoteUnavailable.selector);
        _swap(2, BTCB, CASH, 0.00005 ether);
    }

    function _expectNativeRevert(bytes4 reason) private {
        bytes memory data = encodeSingleSwap(
            _lunarBaseV2Executor,
            loadCallDataFromFile("test_encode_lunarbase_v2")
        );
        uint256 amount = 0.01 ether;
        deal(BOB, amount);
        vm.prank(BOB);
        vm.expectRevert(reason);
        tychoRouter.singleSwap{value: amount}(
            amount, ETH_ADDRESS, CASH, 1, 1, BOB, noClientFee(), data
        );
        assertEq(BOB.balance, amount);
    }

    /// Both hops run under one msg.value. The second hop must debit USDT and
    /// forward zero BNB, even though the first hop consumed native BNB.
    function testRustEncodedNativeToCashToBTCBThroughRouter() public {
        _activateLanes();
        uint256 amountIn = 0.01 ether;
        deal(BOB, amountIn);
        uint256 beforeOut = IERC20(BTCB).balanceOf(BOB);
        bytes memory data = loadCallDataFromFile(
            "test_sequential_encoding_strategy_lunarbase_v2"
        );
        vm.prank(BOB);
        (bool success, bytes memory result) =
            tychoRouterAddr.call{value: amountIn}(data);
        assertTrue(success);
        uint256 amountOut = abi.decode(result, (uint256));
        assertGt(amountOut, 0);
        assertEq(IERC20(BTCB).balanceOf(BOB) - beforeOut, amountOut);
        assertEq(BOB.balance, 0);
        assertEq(tychoRouterAddr.balance, 0);
        assertEq(IERC20(CASH).balanceOf(tychoRouterAddr), 0);
        assertEq(IERC20(BTCB).balanceOf(tychoRouterAddr), 0);
    }

    function testSplitNativeAcrossV1AndV2WithRouterFeeAndBindingMinimum()
        public
    {
        _activateLanes();
        vm.prank(FEE_SETTER);
        feeCalculator.setRouterFeeOnOutput(1_000_000); // 1%

        // Both legs see the full msg.value, but each may spend only its share.
        bytes memory data = loadCallDataFromFile("test_encode_lunarbase_v2");
        bytes[] memory legs = new bytes[](2);
        legs[0] = encodeSplitSwap(0, 1, 0x7fffff, _lunarBaseV2Executor, data);
        address v1 = 0x00007904d186680C709519e71f4Dc3e2DF8f1b99;
        legs[1] = encodeSplitSwap(
            0, 1, 0, _lunarBaseExecutor, abi.encodePacked(v1, ETH_ADDRESS, CASH)
        );
        bytes memory swaps = pleEncode(legs);
        uint256 amountIn = 0.01 ether;
        deal(BOB, amountIn);
        uint256 beforeOut = IERC20(CASH).balanceOf(BOB);
        uint256 beforeV1 = v1.balance;
        uint256 beforeV2 = address(CORE).balance;
        uint256 snapshot = vm.snapshotState();
        vm.prank(BOB);
        uint256 received = tychoRouter.splitSwap{value: amountIn}(
            amountIn, ETH_ADDRESS, CASH, 1, 1, 2, BOB, noClientFee(), swaps
        );
        uint256 fee =
            tychoRouter.balanceOf(routerFeeReceiver, uint256(uint160(CASH)));
        uint256 inputV2 = amountIn * 0x7fffff / 0xffffff;
        assertEq(address(CORE).balance - beforeV2, inputV2);
        assertEq(v1.balance - beforeV1, amountIn - inputV2);
        assertGt(fee, 0);
        assertEq(fee, (received + fee) / 100);
        assertEq(IERC20(CASH).balanceOf(BOB) - beforeOut, received);
        assertEq(IERC20(CASH).balanceOf(tychoRouterAddr), fee);
        assertEq(tychoRouterAddr.balance, 0);

        vm.revertToState(snapshot);
        vm.prank(BOB);
        vm.expectPartialRevert(TychoRouter__NegativeSlippage.selector);
        tychoRouter.splitSwap{value: amountIn}(
            amountIn,
            ETH_ADDRESS,
            CASH,
            received + 1,
            received + 1,
            2,
            BOB,
            noClientFee(),
            swaps
        );
        assertEq(BOB.balance, amountIn);
        assertEq(IERC20(CASH).balanceOf(BOB), beforeOut);
    }

    function testQuoteUsesRouterAsThePartner() public {
        _activateLanes();
        uint256 amountIn = 0.01 ether;
        address owner = CORE.owner();
        vm.prank(owner);
        CORE.setPartnerInfo(tychoRouterAddr, CASH, 500_000, 10_000, owner);
        vm.prank(_lunarBaseV2Executor);
        uint256 executorQuote = CORE.quoteExactIn(amountIn, ETH_ADDRESS, CASH);
        vm.prank(tychoRouterAddr);
        uint256 routerQuote = CORE.quoteExactIn(amountIn, ETH_ADDRESS, CASH);
        assertLt(routerQuote, executorQuote);
        _swap(0, ETH_ADDRESS, CASH, amountIn);
    }

    function testAllLanesBothDirectionsThroughRouter() public {
        _activateLanes();
        uint256[3] memory sizes =
            [uint256(0.01 ether), 0.03 ether, 0.00005 ether];
        for (uint64 lane; lane < assets.length; ++lane) {
            _swap(lane, assets[lane], CASH, sizes[lane]);
            _swap(lane, CASH, assets[lane], 5 ether);
        }
    }

    function _swap(
        uint64 lane,
        address tokenIn,
        address tokenOut,
        uint256 amountIn
    ) private {
        vm.prank(tychoRouterAddr);
        uint256 quote = CORE.quoteExactIn(amountIn, tokenIn, tokenOut);
        assertGt(quote, 0);

        uint256 value;
        if (tokenIn == ETH_ADDRESS) {
            deal(BOB, amountIn);
            value = amountIn;
        } else {
            deal(tokenIn, BOB, amountIn);
            vm.prank(BOB);
            IERC20(tokenIn).approve(tychoRouterAddr, amountIn);
        }

        bytes memory swap = encodeSingleSwap(
            _lunarBaseV2Executor,
            tokenIn == ETH_ADDRESS
                ? loadCallDataFromFile("test_encode_lunarbase_v2")
                : abi.encodePacked(lane, tokenIn, tokenOut)
        );
        uint256 beforeOut = _balanceOf(tokenOut, BOB);
        vm.prank(BOB);
        uint256 received = tychoRouter.singleSwap{value: value}(
            amountIn, tokenIn, tokenOut, quote, quote, BOB, noClientFee(), swap
        );
        assertEq(received, quote);
        assertEq(_balanceOf(tokenOut, BOB) - beforeOut, quote);
        assertEq(_balanceOf(tokenIn, tychoRouterAddr), 0);
    }

    function _balanceOf(address token, address account)
        private
        view
        returns (uint256)
    {
        return token == ETH_ADDRESS
            ? account.balance
            : IERC20(token).balanceOf(account);
    }
}
