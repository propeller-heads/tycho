pragma solidity ^0.8.26;

import {
    TychoRouterV3,
    ClientFeeParams,
    TychoRouter__InvalidClientSignature,
    TychoRouter__InvalidRouteSelector,
    TychoRouter__NegativeSlippage
} from "@src/TychoRouterV3.sol";
import {Pausable} from "@openzeppelin/contracts/utils/Pausable.sol";
import {
    ReentrancyGuard
} from "@openzeppelin/contracts/utils/ReentrancyGuard.sol";
import {Vm} from "forge-std/Vm.sol";
import {
    FixedFeeCalculator,
    ReenteringFeeRecipient
} from "./TychoRouterFees.t.sol";
import "./TychoRouterTestSetup.sol";
import {NativeWrapDeployment} from "./deployments/NativeWrap.sol";
import {
    DAI_USDC_POOL,
    DAI_WETH_UNIV2_POOL,
    UniswapV2Deployment
} from "./deployments/UniswapV2.sol";
import {UniswapV3Deployment, USDC_WETH_USV3} from "./deployments/UniswapV3.sol";

contract TychoRouterFallbackRouteTest is
    TychoRouterTestSetup,
    NativeWrapDeployment,
    UniswapV2Deployment,
    UniswapV3Deployment
{
    uint256 constant AMOUNT_IN = 1 ether;
    // What each route pays for AMOUNT_IN of WETH at the fork block.
    uint256 constant PRIMARY_OUT = 2005810530;
    uint256 constant FALLBACK_OUT = 2021750881;
    // ETH the router holds that belongs to no swap.
    uint256 constant ROUTER_ETH = 2 ether;

    // WETH -> DAI -> USDC on Uniswap V2.
    function _primarySwaps() internal view returns (bytes memory) {
        bytes[] memory swaps = new bytes[](2);
        swaps[0] = encodeSequentialSwap(
            _uniswapV2Executor,
            encodeUniswapV2Swap(DAI_WETH_UNIV2_POOL, WETH_ADDR, DAI_ADDR)
        );
        swaps[1] = encodeSequentialSwap(
            _uniswapV2Executor,
            encodeUniswapV2Swap(DAI_USDC_POOL, DAI_ADDR, USDC_ADDR)
        );
        return pleEncode(swaps);
    }

    // WETH -> USDC on Uniswap V3 0.05%.
    function _fallbackSwap() internal view returns (bytes memory) {
        return encodeSingleSwap(
            _uniswapV3Executor,
            encodeUniswapV3Swap(WETH_ADDR, USDC_ADDR, USDC_WETH_USV3, false)
        );
    }

    function _primaryExpected(uint256 minAmountOut)
        internal
        pure
        returns (uint256)
    {
        return minAmountOut > PRIMARY_OUT ? minAmountOut : PRIMARY_OUT;
    }

    function _fallbackExpected(uint256 minAmountOut)
        internal
        pure
        returns (uint256)
    {
        return minAmountOut > FALLBACK_OUT ? minAmountOut : FALLBACK_OUT;
    }

    function _primaryRoute(
        uint256 minAmountOut,
        ClientFeeParams memory clientFeeParams
    ) internal view returns (bytes memory) {
        return abi.encodeCall(
            TychoRouterV3.sequentialSwap,
            (
                AMOUNT_IN,
                WETH_ADDR,
                USDC_ADDR,
                _primaryExpected(minAmountOut),
                minAmountOut,
                ALICE,
                clientFeeParams,
                _primarySwaps()
            )
        );
    }

    function _fallbackRoute(
        uint256 minAmountOut,
        ClientFeeParams memory clientFeeParams
    ) internal view returns (bytes memory) {
        return abi.encodeCall(
            TychoRouterV3.singleSwap,
            (
                AMOUNT_IN,
                WETH_ADDR,
                USDC_ADDR,
                _fallbackExpected(minAmountOut),
                minAmountOut,
                ALICE,
                clientFeeParams,
                _fallbackSwap()
            )
        );
    }

    // Wraps AMOUNT_IN of ETH. The output is always AMOUNT_IN of WETH.
    function _wrapRoute(uint256 minAmountOut, address receiver)
        internal
        view
        returns (bytes memory)
    {
        return abi.encodeCall(
            TychoRouterV3.singleSwap,
            (
                AMOUNT_IN,
                ETH_ADDR,
                WETH_ADDR,
                minAmountOut,
                minAmountOut,
                receiver,
                noClientFee(),
                encodeSingleSwap(
                    _nativeWrapExecutor, abi.encodePacked(uint8(1))
                )
            )
        );
    }

    // A client that takes no fee but signs the route.
    function _signClient(
        uint256 expectedAmountOut,
        uint256 minAmountOut,
        bytes memory swaps
    ) internal view returns (ClientFeeParams memory) {
        return makeClientFeeParams(
            0,
            AMOUNT_IN,
            WETH_ADDR,
            USDC_ADDR,
            expectedAmountOut,
            minAmountOut,
            ALICE,
            swaps,
            tychoRouterAddr,
            CLIENT_FEE_RECEIVER_PK
        );
    }

    function _approveWeth() internal {
        deal(WETH_ADDR, ALICE, AMOUNT_IN);
        vm.prank(ALICE);
        IERC20(WETH_ADDR).approve(tychoRouterAddr, AMOUNT_IN);
    }

    function _fundEth() internal {
        deal(ALICE, AMOUNT_IN);
        deal(tychoRouterAddr, ROUTER_ETH);
    }

    // Every swap pays a 1 wei fee to a recipient that calls the router with
    // `reentryCall` when it receives ETH.
    function _setReenteringFeeRecipient(bytes memory reentryCall) internal {
        address recipient =
            address(new ReenteringFeeRecipient(tychoRouterAddr, reentryCall));
        vm.startPrank(FEE_SETTER);
        tychoRouter.setFeeCalculator(
            address(new FixedFeeCalculator(recipient, 1))
        );
        vm.warp(block.timestamp + tychoRouter.DELAY_FEE_CALCULATOR_ACTIVATION());
        tychoRouter.activateFeeCalculator();
        vm.stopPrank();
    }

    // ALICE unwraps WETH, which pays the fee in ETH.
    function _unwrapWethExpectRevert(bytes memory revertData) internal {
        _approveWeth();
        bytes memory swap =
            encodeSingleSwap(_nativeWrapExecutor, abi.encodePacked(uint8(0)));

        vm.prank(ALICE);
        vm.expectRevert(revertData);
        tychoRouter.singleSwap(
            AMOUNT_IN,
            WETH_ADDR,
            ETH_ADDR,
            AMOUNT_IN,
            AMOUNT_IN,
            ALICE,
            noClientFee(),
            swap
        );
    }

    function _assertNoFallbackEvent() internal {
        Vm.Log[] memory logs = vm.getRecordedLogs();
        for (uint256 i = 0; i < logs.length; i++) {
            assertTrue(
                logs[i].topics.length == 0
                    || logs[i].topics[0]
                        != TychoRouterV3.FallbackRouteUsed.selector
            );
        }
    }

    function testSwapWithFallbackPrimaryAboveMin() public {
        bytes memory primaryRoute = _primaryRoute(PRIMARY_OUT, noClientFee());
        bytes memory fallbackRoute = _fallbackRoute(PRIMARY_OUT, noClientFee());
        _approveWeth();

        vm.recordLogs();
        vm.prank(ALICE);
        uint256 amountOut =
            tychoRouter.swapWithFallback(primaryRoute, fallbackRoute);

        assertEq(amountOut, PRIMARY_OUT);
        assertEq(IERC20(USDC_ADDR).balanceOf(ALICE), PRIMARY_OUT);
        _assertNoFallbackEvent();
    }

    function testSwapWithFallbackPrimaryBelowMin() public {
        uint256 minAmountOut = PRIMARY_OUT + 1;
        bytes memory primaryRoute = _primaryRoute(minAmountOut, noClientFee());
        bytes memory fallbackRoute = _fallbackRoute(minAmountOut, noClientFee());
        _approveWeth();

        vm.expectEmit(tychoRouterAddr);
        emit TychoRouterV3.FallbackRouteUsed(abi.encodeWithSelector(
                TychoRouter__NegativeSlippage.selector,
                PRIMARY_OUT,
                minAmountOut
            ));
        vm.prank(ALICE);
        uint256 amountOut =
            tychoRouter.swapWithFallback(primaryRoute, fallbackRoute);

        assertEq(amountOut, FALLBACK_OUT);
        assertEq(IERC20(USDC_ADDR).balanceOf(ALICE), FALLBACK_OUT);
        assertEq(IERC20(WETH_ADDR).balanceOf(ALICE), 0);
        assertEq(IERC20(WETH_ADDR).balanceOf(tychoRouterAddr), 0);
    }

    function testSwapWithFallbackPrimaryUnknownExecutor() public {
        bytes memory primaryRoute = abi.encodeCall(
            TychoRouterV3.singleSwap,
            (
                AMOUNT_IN,
                WETH_ADDR,
                USDC_ADDR,
                PRIMARY_OUT,
                PRIMARY_OUT,
                ALICE,
                noClientFee(),
                encodeSingleSwap(address(0xdead), "")
            )
        );
        bytes memory fallbackRoute = _fallbackRoute(PRIMARY_OUT, noClientFee());
        _approveWeth();

        vm.prank(ALICE);
        uint256 amountOut =
            tychoRouter.swapWithFallback(primaryRoute, fallbackRoute);

        assertEq(amountOut, FALLBACK_OUT);
    }

    function testSwapWithFallbackBothBelowMin() public {
        uint256 minAmountOut = FALLBACK_OUT + 1;
        bytes memory primaryRoute = _primaryRoute(minAmountOut, noClientFee());
        bytes memory fallbackRoute = _fallbackRoute(minAmountOut, noClientFee());
        _approveWeth();

        vm.prank(ALICE);
        vm.expectRevert(
            abi.encodeWithSelector(
                TychoRouter__NegativeSlippage.selector,
                FALLBACK_OUT,
                minAmountOut
            )
        );
        tychoRouter.swapWithFallback(primaryRoute, fallbackRoute);
    }

    // Both routes carry the same permit: the primary route's revert undoes
    // its use of the permit's nonce.
    function testSwapWithFallbackSamePermit2Permit() public {
        uint256 minAmountOut = PRIMARY_OUT + 1;
        deal(WETH_ADDR, ALICE, AMOUNT_IN);
        vm.startPrank(ALICE);
        (
            IAllowanceTransfer.PermitSingle memory permitSingle,
            bytes memory signature
        ) = handlePermit2Approval(WETH_ADDR, tychoRouterAddr, AMOUNT_IN);
        bytes memory primaryRoute = abi.encodeCall(
            TychoRouterV3.sequentialSwapPermit2,
            (
                AMOUNT_IN,
                WETH_ADDR,
                USDC_ADDR,
                minAmountOut,
                minAmountOut,
                ALICE,
                noClientFee(),
                permitSingle,
                signature,
                _primarySwaps()
            )
        );
        bytes memory fallbackRoute = abi.encodeCall(
            TychoRouterV3.singleSwapPermit2,
            (
                AMOUNT_IN,
                WETH_ADDR,
                USDC_ADDR,
                FALLBACK_OUT,
                minAmountOut,
                ALICE,
                noClientFee(),
                permitSingle,
                signature,
                _fallbackSwap()
            )
        );

        uint256 amountOut =
            tychoRouter.swapWithFallback(primaryRoute, fallbackRoute);
        vm.stopPrank();

        assertEq(amountOut, FALLBACK_OUT);
        assertEq(IERC20(WETH_ADDR).balanceOf(ALICE), 0);
    }

    function testSwapWithFallbackClientSignedRoutes() public {
        uint256 minAmountOut = PRIMARY_OUT + 1;
        bytes memory primaryRoute = _primaryRoute(
            minAmountOut,
            _signClient(
                _primaryExpected(minAmountOut), minAmountOut, _primarySwaps()
            )
        );
        bytes memory fallbackRoute = _fallbackRoute(
            minAmountOut,
            _signClient(
                _fallbackExpected(minAmountOut), minAmountOut, _fallbackSwap()
            )
        );
        _approveWeth();

        vm.prank(ALICE);
        uint256 amountOut =
            tychoRouter.swapWithFallback(primaryRoute, fallbackRoute);

        assertEq(amountOut, FALLBACK_OUT);
    }

    function testSwapWithFallbackFallbackSignedForPrimarySwaps() public {
        uint256 minAmountOut = PRIMARY_OUT + 1;
        bytes memory primaryRoute = _primaryRoute(minAmountOut, noClientFee());
        bytes memory fallbackRoute = _fallbackRoute(
            minAmountOut,
            _signClient(
                _fallbackExpected(minAmountOut), minAmountOut, _primarySwaps()
            )
        );
        _approveWeth();

        vm.prank(ALICE);
        vm.expectRevert(TychoRouter__InvalidClientSignature.selector);
        tychoRouter.swapWithFallback(primaryRoute, fallbackRoute);
    }

    function testSwapWithFallbackNativeInputPrimaryBelowMin() public {
        bytes memory primaryRoute = _wrapRoute(AMOUNT_IN + 1, ALICE);
        bytes memory fallbackRoute = _wrapRoute(AMOUNT_IN, ALICE);
        _fundEth();

        vm.prank(ALICE);
        uint256 amountOut = tychoRouter.swapWithFallback{value: AMOUNT_IN}(
            primaryRoute, fallbackRoute
        );

        assertEq(amountOut, AMOUNT_IN);
        assertEq(IERC20(WETH_ADDR).balanceOf(ALICE), AMOUNT_IN);
        assertEq(ALICE.balance, 0);
        assertEq(tychoRouterAddr.balance, ROUTER_ETH);
    }

    function testSwapWithFallbackNativeInputBothRoutesValid() public {
        bytes memory primaryRoute = _wrapRoute(AMOUNT_IN, ALICE);
        bytes memory fallbackRoute = _wrapRoute(AMOUNT_IN, BOB);
        _fundEth();

        vm.prank(ALICE);
        tychoRouter.swapWithFallback{value: AMOUNT_IN}(
            primaryRoute, fallbackRoute
        );

        assertEq(IERC20(WETH_ADDR).balanceOf(ALICE), AMOUNT_IN);
        assertEq(IERC20(WETH_ADDR).balanceOf(BOB), 0);
        assertEq(tychoRouterAddr.balance, ROUTER_ETH);
    }

    // BOB holds no WETH. ALICE has approved the router for hers.
    function testSwapWithFallbackCallerWithoutFunds() public {
        bytes memory primaryRoute = _primaryRoute(PRIMARY_OUT, noClientFee());
        bytes memory fallbackRoute = _fallbackRoute(PRIMARY_OUT, noClientFee());
        _approveWeth();

        vm.prank(BOB);
        vm.expectRevert();
        tychoRouter.swapWithFallback(primaryRoute, fallbackRoute);

        assertEq(IERC20(WETH_ADDR).balanceOf(ALICE), AMOUNT_IN);
    }

    function testSwapWithFallbackReentersSwap() public {
        bytes memory route = _fallbackRoute(PRIMARY_OUT, noClientFee());
        _setReenteringFeeRecipient(
            abi.encodeCall(TychoRouterV3.swapWithFallback, (route, route))
        );

        _unwrapWethExpectRevert(
            abi.encodeWithSelector(
                ReentrancyGuard.ReentrancyGuardReentrantCall.selector
            )
        );
    }

    function testSwapWithFallbackPrimaryNotASwap() public {
        bytes memory primaryRoute = abi.encodeCall(TychoRouterV3.pause, ());
        bytes memory fallbackRoute = _fallbackRoute(PRIMARY_OUT, noClientFee());

        vm.prank(PAUSER);
        vm.expectRevert(
            abi.encodeWithSelector(
                TychoRouter__InvalidRouteSelector.selector,
                TychoRouterV3.pause.selector
            )
        );
        tychoRouter.swapWithFallback(primaryRoute, fallbackRoute);
    }

    // The primary route is valid. The fallback route is itself a
    // `swapWithFallback` call.
    function testSwapWithFallbackFallbackNotASwap() public {
        bytes memory primaryRoute = _primaryRoute(PRIMARY_OUT, noClientFee());
        bytes memory fallbackRoute = abi.encodeCall(
            TychoRouterV3.swapWithFallback, (primaryRoute, primaryRoute)
        );
        _approveWeth();

        vm.prank(ALICE);
        vm.expectRevert(
            abi.encodeWithSelector(
                TychoRouter__InvalidRouteSelector.selector,
                TychoRouterV3.swapWithFallback.selector
            )
        );
        tychoRouter.swapWithFallback(primaryRoute, fallbackRoute);
    }

    // The primary route is the first 3 bytes of the `singleSwap` selector.
    function testSwapWithFallbackRouteShorterThanSelector() public {
        bytes memory fallbackRoute = _fallbackRoute(PRIMARY_OUT, noClientFee());

        vm.prank(ALICE);
        vm.expectRevert();
        tychoRouter.swapWithFallback(hex"4ea220", fallbackRoute);
    }

    function testSwapWithFallbackPausedRouter() public {
        bytes memory primaryRoute = _primaryRoute(PRIMARY_OUT, noClientFee());
        bytes memory fallbackRoute = _fallbackRoute(PRIMARY_OUT, noClientFee());
        _approveWeth();
        vm.prank(PAUSER);
        tychoRouter.pause();

        vm.prank(ALICE);
        vm.expectRevert(Pausable.EnforcedPause.selector);
        tychoRouter.swapWithFallback(primaryRoute, fallbackRoute);
    }
}
