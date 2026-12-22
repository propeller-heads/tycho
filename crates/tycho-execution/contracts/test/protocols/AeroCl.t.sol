pragma solidity ^0.8.26;

import "../TychoRouterTestSetup.sol";
import {SlipstreamsExecutorExposed} from "./Slipstreams.t.sol";
import {ALICE, BASE_WETH, BASE_cbBTC} from "../Constants.sol";
import {SlipstreamsDeployment} from "../deployments/Slipstreams.sol";
import {
    V3StyleDirectSwapper,
    V3StyleDirectSwapReference
} from "../V3StyleDirectSwap.sol";

abstract contract AeroClReference is V3StyleDirectSwapReference {
    /// Base block with AERO v1.1 CL pools trading; the aero_cl simulation fixture uses it too.
    uint256 internal constant AERO_CL_FORK_BLOCK = 52924436;
    address internal constant AERO_CL_WETH_CBBTC_POOL =
        0xbB5507DaaE822ba89C4dA61BbfDf4b49a1666BAc;
    address internal constant AERO_CL_WETH_USDC_POOL =
        0x4A7af46bC8aBc00048c6c7920a1488DAF568366c;
    address internal constant AERO_CL_USDC_CBBTC_POOL =
        0x784E539F15Ca2D19449a6311c5dAb6cF37d8f1ba;
}

contract AeroClExecutorTest is Constants, AeroClReference {
    SlipstreamsExecutorExposed slipstreamsExposed;

    function setUp() public {
        vm.createSelectFork(vm.rpcUrl("base"), AERO_CL_FORK_BLOCK);
        slipstreamsExposed = new SlipstreamsExecutorExposed();
    }

    function _wethToCbBtc() internal pure returns (bytes memory) {
        return abi.encodePacked(
            BASE_WETH, BASE_cbBTC, uint24(10), AERO_CL_WETH_CBBTC_POOL, true
        );
    }

    /// The pool's swap hook charges its fee inside the swap; the executor receives exactly what
    /// a direct swap would, and the pool takes the whole input.
    function testSwapDeliversThePoolsOutput() public {
        uint256 amountIn = 0.01 ether;
        uint256 expectedAmountOut = _directSwapOutput(
            AERO_CL_WETH_CBBTC_POOL, BASE_WETH, true, amountIn
        );
        deal(BASE_WETH, address(slipstreamsExposed), amountIn);

        uint256 balanceBefore = IERC20(BASE_cbBTC).balanceOf(BOB);
        slipstreamsExposed.swap(amountIn, _wethToCbBtc(), BOB);

        assertEq(
            IERC20(BASE_cbBTC).balanceOf(BOB) - balanceBefore, expectedAmountOut
        );
        assertEq(IERC20(BASE_WETH).balanceOf(address(slipstreamsExposed)), 0);
    }

    function testSwapIntegration() public {
        bytes memory protocolData = loadCallDataFromFile("test_encode_aero_cl");
        assertEq(protocolData, _wethToCbBtc());
        uint256 amountIn = 0.01 ether;
        uint256 expectedAmountOut = _directSwapOutput(
            AERO_CL_WETH_CBBTC_POOL, BASE_WETH, true, amountIn
        );
        deal(BASE_WETH, address(slipstreamsExposed), amountIn);

        uint256 balanceBefore = IERC20(BASE_cbBTC).balanceOf(BOB);
        slipstreamsExposed.swap(amountIn, protocolData, BOB);

        assertEq(
            IERC20(BASE_cbBTC).balanceOf(BOB) - balanceBefore, expectedAmountOut
        );
    }
}

contract TychoRouterForAeroClTest is
    TychoRouterTestSetup,
    AeroClReference,
    SlipstreamsDeployment
{
    function getChain() public pure override returns (string memory) {
        return "base";
    }

    function getForkBlock() public pure override returns (uint256) {
        return AERO_CL_FORK_BLOCK;
    }

    function testSingleAeroClIntegration() public {
        uint256 amountIn = 0.01 ether;
        uint256 expectedAmountOut = _directSwapOutput(
            AERO_CL_WETH_CBBTC_POOL, BASE_WETH, true, amountIn
        );
        deal(BASE_WETH, ALICE, amountIn);
        uint256 balanceBefore = IERC20(BASE_cbBTC).balanceOf(ALICE);

        vm.startPrank(ALICE);
        IERC20(BASE_WETH).approve(tychoRouterAddr, type(uint256).max);
        (bool success,) = tychoRouterAddr.call(
            loadCallDataFromFile("test_single_encoding_strategy_aero_cl")
        );
        vm.stopPrank();

        assertTrue(success, "Call Failed");
        assertEq(IERC20(BASE_WETH).balanceOf(tychoRouterAddr), 0);
        assertEq(
            IERC20(BASE_cbBTC).balanceOf(ALICE) - balanceBefore,
            expectedAmountOut
        );
    }

    /// WETH -> USDC -> cbBTC through two AERO CL pools. The second hop's input is the first
    /// hop's output, so the reference runs both hops in order on one snapshot.
    function testSequentialAeroClIntegration() public {
        uint256 amountIn = 0.01 ether;
        uint256 snapshot = vm.snapshotState();
        V3StyleDirectSwapper swapper = new V3StyleDirectSwapper();
        deal(BASE_WETH, address(swapper), amountIn);
        uint256 usdcOut = swapper.swap(AERO_CL_WETH_USDC_POOL, true, amountIn);
        uint256 expectedAmountOut =
            swapper.swap(AERO_CL_USDC_CBBTC_POOL, true, usdcOut);
        vm.revertToState(snapshot);
        deal(BASE_WETH, ALICE, amountIn);
        uint256 balanceBefore = IERC20(BASE_cbBTC).balanceOf(ALICE);

        vm.startPrank(ALICE);
        IERC20(BASE_WETH).approve(tychoRouterAddr, type(uint256).max);
        (bool success,) = tychoRouterAddr.call(
            loadCallDataFromFile("test_sequential_encoding_strategy_aero_cl")
        );
        vm.stopPrank();

        assertTrue(success, "Call Failed");
        assertEq(IERC20(BASE_WETH).balanceOf(tychoRouterAddr), 0);
        assertEq(
            IERC20(BASE_cbBTC).balanceOf(ALICE) - balanceBefore,
            expectedAmountOut
        );
    }
}
