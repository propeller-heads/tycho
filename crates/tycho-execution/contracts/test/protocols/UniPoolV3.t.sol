// SPDX-License-Identifier: LicenseRef-Fynd-License-1.1
pragma solidity ^0.8.26;

import {IERC20} from "@openzeppelin/contracts/token/ERC20/IERC20.sol";
import {
    SafeERC20
} from "@openzeppelin/contracts/token/ERC20/utils/SafeERC20.sol";
import {Constants} from "../Constants.sol";
import {TestUtils} from "../TestUtils.sol";
import {TychoRouterTestSetup} from "../TychoRouterTestSetup.sol";
import {
    ClientFeeParams,
    TychoRouter__NegativeSlippage
} from "@src/TychoRouterV3.sol";
import {TransferManager} from "@src/TransferManager.sol";
import {
    IUniPoolV3Pair,
    UniPoolV3Executor,
    UniPoolV3Executor__InvalidDataLength,
    UniPoolV3Executor__InvalidPair,
    UniPoolV3Executor__ZeroFactory
} from "@src/executors/UniPoolV3Executor.sol";

contract UniPoolV3ExecutorExposed is UniPoolV3Executor {
    constructor(address factory_) UniPoolV3Executor(factory_) {}

    function decodeData(bytes calldata data)
        external
        pure
        returns (address pair, bool isToken0Out, uint16 kStar)
    {
        return _decodeData(data);
    }
}

/// @dev USDC/USDT on Ethereum, token0 USDC.
address constant USDC_USDT_PAIR = 0x61E35fAbdd47d136d8684Aa7886C435979C5a5f9;
/// @dev The Ethereum block the swaps below are checked at.
uint256 constant ETHEREUM_FORK_BLOCK = 26542967;

contract UniPoolV3ExecutorTest is Constants, TestUtils {
    using SafeERC20 for IERC20;

    UniPoolV3ExecutorExposed internal executor;

    function setUp() public {
        vm.createSelectFork(vm.rpcUrl("ethereum"), ETHEREUM_FORK_BLOCK);
        executor = new UniPoolV3ExecutorExposed(
            executorDeploymentArgs("ethereum", "unipool_v3")[0]
        );
    }

    function testConstructorRejectsZeroFactory() public {
        vm.expectRevert(UniPoolV3Executor__ZeroFactory.selector);
        new UniPoolV3Executor(address(0));
    }

    function testDecodeData() public view {
        (address pair, bool isToken0Out, uint16 kStar) = executor.decodeData(
            abi.encodePacked(USDC_USDT_PAIR, true, uint16(0x0102))
        );
        assertEq(pair, USDC_USDT_PAIR);
        assertTrue(isToken0Out);
        assertEq(kStar, 0x0102);
    }

    /// The swap data the Rust encoder writes (`swap_encoder/unipool_v3.rs`) decodes to what it
    /// encoded: the pair, the direction and the big-endian hint.
    function testDecodeIntegration() public view {
        (address pair, bool isToken0Out, uint16 kStar) = executor.decodeData(
            loadCallDataFromFile("test_encode_unipool_v3_token0_out")
        );
        assertEq(pair, USDC_USDT_PAIR);
        assertTrue(isToken0Out);
        assertEq(kStar, 0);

        (pair, isToken0Out, kStar) = executor.decodeData(
            loadCallDataFromFile("test_encode_unipool_v3_token1_out_with_hint")
        );
        assertEq(pair, USDC_USDT_PAIR);
        assertFalse(isToken0Out);
        assertEq(kStar, 0x0103);
    }

    function testDecodeDataTooShort() public {
        vm.expectRevert(UniPoolV3Executor__InvalidDataLength.selector);
        executor.decodeData(abi.encodePacked(USDC_USDT_PAIR, true));
    }

    function testDecodeDataTooLong() public {
        vm.expectRevert(UniPoolV3Executor__InvalidDataLength.selector);
        executor.decodeData(
            abi.encodePacked(USDC_USDT_PAIR, true, uint16(0), uint8(0))
        );
    }

    function testGetTransferDataTakesTheTokensFromThePair() public view {
        (
            TransferManager.TransferType transferType,
            address receiver,
            address tokenIn,
            address tokenOut,
            bool outputToRouter
        ) = executor.getTransferData(
            abi.encodePacked(USDC_USDT_PAIR, true, uint16(0))
        );
        assertEq(
            uint8(transferType),
            uint8(TransferManager.TransferType.ProtocolWillDebit)
        );
        assertEq(receiver, USDC_USDT_PAIR);
        assertEq(tokenIn, USDT_ADDR);
        assertEq(tokenOut, USDC_ADDR);
        assertFalse(outputToRouter);

        (,, tokenIn, tokenOut,) = executor.getTransferData(
            abi.encodePacked(USDC_USDT_PAIR, false, uint16(0))
        );
        assertEq(tokenIn, USDC_ADDR);
        assertEq(tokenOut, USDT_ADDR);
    }

    function testGetTransferDataRejectsANonPair() public {
        vm.expectRevert(
            abi.encodeWithSelector(
                UniPoolV3Executor__InvalidPair.selector, USDC_ADDR
            )
        );
        executor.getTransferData(abi.encodePacked(USDC_ADDR, true, uint16(0)));
    }

    function testFundsExpectedAddress() public view {
        assertEq(
            executor.fundsExpectedAddress(
                abi.encodePacked(USDC_USDT_PAIR, true, uint16(0))
            ),
            address(this)
        );
    }

    /// Swaps as the router does after `ProtocolWillDebit`: the executor holds the input and has
    /// approved the pair, which pulls it. `expected` is the output of an eth_call of the same
    /// `swapWithHint` on the same block.
    function _checkSwap(
        address tokenIn,
        address tokenOut,
        uint256 amountIn,
        uint16 kStar,
        uint256 expected
    ) internal {
        bool isToken0Out = tokenOut == USDC_ADDR;
        deal(tokenIn, address(executor), amountIn);
        vm.prank(address(executor));
        IERC20(tokenIn).forceApprove(USDC_USDT_PAIR, amountIn);
        vm.expectCall(
            USDC_USDT_PAIR,
            abi.encodeCall(
                IUniPoolV3Pair.swapWithHint,
                (
                    IUniPoolV3Pair.SwapParams({
                        amountIn: uint128(amountIn),
                        amountOut: 0,
                        isToken0Out: isToken0Out,
                        to: BOB,
                        callBackData: ""
                    }),
                    kStar
                )
            )
        );
        executor.swap(
            amountIn, abi.encodePacked(USDC_USDT_PAIR, isToken0Out, kStar), BOB
        );
        assertEq(IERC20(tokenOut).balanceOf(BOB), expected);
        assertEq(IERC20(tokenIn).balanceOf(address(executor)), 0);
    }

    function testSwapUsdcForUsdt() public {
        _checkSwap(USDC_ADDR, USDT_ADDR, 100_000_000, 0, 100_090_691);
    }

    function testSwapUsdtForUsdcThroughOrders() public {
        _checkSwap(USDT_ADDR, USDC_ADDR, 2_500_000_000, 0, 2_497_613_149);
    }

    /// The hint reaches the pair as given and leaves the output as it is.
    function testSwapUsdtForUsdcThroughOrdersWithHint() public {
        _checkSwap(USDT_ADDR, USDC_ADDR, 2_500_000_000, 1, 2_497_613_149);
    }
}

/// @dev Bob's swaps through the router, with the executor config/executor_deployments.json deploys
/// on the test's chain, placed where config/test_executor_addresses.json names it for the calldata
/// the Rust encoder writes.
abstract contract TychoRouterForUniPoolV3TestBase is TychoRouterTestSetup {
    using SafeERC20 for IERC20;

    address internal executorAddr;

    function setUp() public override {
        super.setUp();
        string memory chain = getChain();
        executorAddr = testExecutorAddress(chain, "unipool_v3");
        deployExecutorAt(
            "UniPoolV3Executor.sol:UniPoolV3Executor",
            abi.encode(executorDeploymentArgs(chain, "unipool_v3")[0]),
            executorAddr
        );
    }

    function _checkRoute(
        string memory name,
        address tokenIn,
        address tokenOut,
        uint256 amountIn,
        uint256 expected
    ) internal {
        deal(tokenIn, BOB, amountIn);
        vm.startPrank(BOB);
        IERC20(tokenIn).forceApprove(tychoRouterAddr, amountIn);
        (bool success, bytes memory result) =
            tychoRouterAddr.call(loadCallDataFromFile(name));
        vm.stopPrank();

        assertTrue(success, "Call Failed");
        assertEq(abi.decode(result, (uint256)), expected);
        assertEq(IERC20(tokenOut).balanceOf(BOB), expected);
        assertEq(IERC20(tokenIn).balanceOf(tychoRouterAddr), 0);
        assertEq(IERC20(tokenOut).balanceOf(tychoRouterAddr), 0);
    }

    /// @dev The router keeps none of `token` and no allowance of it to `pair`, which pulled
    /// exactly what the router approved.
    function _assertNothingLeft(address token, address pair) internal view {
        assertEq(IERC20(token).allowance(tychoRouterAddr, pair), 0);
        assertEq(IERC20(token).balanceOf(tychoRouterAddr), 0);
    }

    function _fundBob(address token, uint256 amount) internal {
        deal(token, BOB, amount);
        vm.startPrank(BOB);
        IERC20(token).forceApprove(tychoRouterAddr, amount);
    }
}

contract TychoRouterForUniPoolV3Test is TychoRouterForUniPoolV3TestBase {
    using SafeERC20 for IERC20;

    /// @dev USDC/USDT on Uniswap V3 at 0.01%, token0 USDC.
    address internal constant USDC_USDT_USV3 =
        0x3416cF6C708Da44DB2624D63ea0AAef7113527C6;
    /// @dev Half the input of a split, as the router's split fraction.
    uint24 internal constant HALF = 0x7fffff;
    uint256 internal constant AMOUNT_IN = 2_500_000_000;
    /// @dev What the pair pays for `AMOUNT_IN` of USDT at the fork block, the output of an
    /// eth_call of `swapWithHint` there.
    uint256 internal constant FILLED = 2_497_613_149;
    /// @dev What Uniswap V3's pool pays for the USDT `AMOUNT_IN` leaves after the split's half, at
    /// the fork block: the output of its QuoterV2's `quoteExactInputSingle` there.
    uint256 internal constant USV3_FILLED = 1_248_642_367;

    function getChain() public pure override returns (string memory) {
        return "ethereum";
    }

    function getForkBlock() public pure override returns (uint256) {
        return ETHEREUM_FORK_BLOCK;
    }

    /// @dev USDT for USDC on the pair.
    function _sellUsdt() internal view returns (bytes memory) {
        return encodeSingleSwap(
            executorAddr, abi.encodePacked(USDC_USDT_PAIR, true, uint16(0))
        );
    }

    /// @dev What the pair pays for `amountIn` of USDT, swapped directly on the fork's state.
    function _pairFill(uint256 amountIn) internal returns (uint256 amountOut) {
        uint256 snapshot = vm.snapshotState();
        deal(USDT_ADDR, address(this), amountIn);
        IERC20(USDT_ADDR).forceApprove(USDC_USDT_PAIR, amountIn);
        amountOut = IUniPoolV3Pair(USDC_USDT_PAIR)
            .swapWithHint(
                IUniPoolV3Pair.SwapParams({
                    amountIn: uint128(amountIn),
                    amountOut: 0,
                    isToken0Out: true,
                    to: address(this),
                    callBackData: ""
                }),
                0
            );
        vm.revertToState(snapshot);
    }

    function testSingleEncodingStrategyUniPoolV3() public {
        _checkRoute(
            "test_single_encoding_strategy_unipool_v3",
            USDT_ADDR,
            USDC_ADDR,
            AMOUNT_IN,
            FILLED
        );
        _assertNothingLeft(USDT_ADDR, USDC_USDT_PAIR);
    }

    /// @dev USDT split in half between the pair and Uniswap V3's USDC/USDT pool: the pair takes
    /// its half, which the router approved alone, and pays what it pays for that half on its own.
    function testSplitRouteWithUniswapV3() public {
        uint256 half = AMOUNT_IN * HALF / 0xffffff;
        uint256 pairOut = _pairFill(half);
        bytes[] memory swaps = new bytes[](2);
        swaps[0] = encodeSplitSwap(
            0,
            1,
            HALF,
            executorAddr,
            abi.encodePacked(USDC_USDT_PAIR, true, uint16(0))
        );
        swaps[1] = encodeSplitSwap(
            0,
            1,
            0,
            address(usv3Executor),
            encodeUniswapV3Swap(USDT_ADDR, USDC_ADDR, USDC_USDT_USV3, false)
        );
        uint256 pairUsdt = IERC20(USDT_ADDR).balanceOf(USDC_USDT_PAIR);
        uint256 pairUsdc = IERC20(USDC_ADDR).balanceOf(USDC_USDT_PAIR);
        uint256 poolUsdc = IERC20(USDC_ADDR).balanceOf(USDC_USDT_USV3);
        _fundBob(USDT_ADDR, AMOUNT_IN);

        uint256 received = tychoRouter.splitSwap(
            AMOUNT_IN,
            USDT_ADDR,
            USDC_ADDR,
            1,
            1,
            2,
            BOB,
            noClientFee(),
            pleEncode(swaps)
        );
        vm.stopPrank();

        assertEq(IERC20(USDT_ADDR).balanceOf(USDC_USDT_PAIR) - pairUsdt, half);
        assertEq(
            pairUsdc - IERC20(USDC_ADDR).balanceOf(USDC_USDT_PAIR), pairOut
        );
        uint256 poolOut = poolUsdc - IERC20(USDC_ADDR).balanceOf(USDC_USDT_USV3);
        assertEq(poolOut, USV3_FILLED);
        assertEq(received, pairOut + poolOut);
        assertEq(IERC20(USDC_ADDR).balanceOf(BOB), received);
        assertEq(IERC20(USDC_ADDR).balanceOf(tychoRouterAddr), 0);
        _assertNothingLeft(USDT_ADDR, USDC_USDT_PAIR);
    }

    /// @dev A 1% client fee is taken from the pair's output into the fee receiver's vault, and Bob
    /// receives the rest.
    function testClientFee() public {
        uint256 fee = FILLED * 1_000_000 / 100_000_000;
        bytes memory swap = _sellUsdt();
        ClientFeeParams memory feeParams = makeClientFeeParams(
            1_000_000,
            0,
            AMOUNT_IN,
            USDT_ADDR,
            USDC_ADDR,
            FILLED,
            1,
            BOB,
            swap,
            tychoRouterAddr,
            CLIENT_FEE_RECEIVER_PK
        );
        _fundBob(USDT_ADDR, AMOUNT_IN);

        uint256 received = tychoRouter.singleSwap(
            AMOUNT_IN, USDT_ADDR, USDC_ADDR, FILLED, 1, BOB, feeParams, swap
        );
        vm.stopPrank();

        assertEq(received, FILLED - fee);
        assertEq(IERC20(USDC_ADDR).balanceOf(BOB), FILLED - fee);
        assertEq(
            tychoRouter.balanceOf(
                clientFeeReceiver, uint256(uint160(USDC_ADDR))
            ),
            fee
        );
        _assertNothingLeft(USDT_ADDR, USDC_USDT_PAIR);
    }

    /// @dev A minimum output one unit above what the pair pays reverts the route; the exact output
    /// passes.
    function testMinAmountOut() public {
        bytes memory swap = _sellUsdt();
        _fundBob(USDT_ADDR, AMOUNT_IN);

        vm.expectRevert(
            abi.encodeWithSelector(
                TychoRouter__NegativeSlippage.selector, FILLED, FILLED + 1
            )
        );
        tychoRouter.singleSwap(
            AMOUNT_IN,
            USDT_ADDR,
            USDC_ADDR,
            FILLED + 1,
            FILLED + 1,
            BOB,
            noClientFee(),
            swap
        );
        uint256 received = tychoRouter.singleSwap(
            AMOUNT_IN,
            USDT_ADDR,
            USDC_ADDR,
            FILLED,
            FILLED,
            BOB,
            noClientFee(),
            swap
        );
        vm.stopPrank();

        assertEq(received, FILLED);
        _assertNothingLeft(USDT_ADDR, USDC_USDT_PAIR);
    }
}

contract TychoRouterForUniPoolV3ArbitrumTest is
    TychoRouterForUniPoolV3TestBase
{
    address internal constant USDT0 =
        0xFd086bC7CD5C481DCC9C85ebE478A1C0b69FCbb9;
    address internal constant WETH = 0x82aF49447D8a07e3bd95BD0d56f35241523fBab1;
    address internal constant EV = 0xE7E7E741C23a4767831A56A8C99F522c5aC1E7E7;
    address internal constant USDT0_WETH_PAIR =
        0xD3c4Fb4C2e5d7B833d1CDD13414bc9Ee8B0e2341;
    address internal constant EV_WETH_PAIR =
        0x701733B745c5313512331CB5dc42da3db657E625;

    function getChain() public pure override returns (string memory) {
        return "arbitrum";
    }

    function getForkBlock() public pure override returns (uint256) {
        return 529476092;
    }

    /// @dev USD₮0 for WETH on one pair, then that WETH for EV on the other: the router approves
    /// each pair for its hop's input alone and keeps none of the WETH in between.
    function testSequentialEncodingStrategyUniPoolV3() public {
        _checkRoute(
            "test_sequential_encoding_strategy_unipool_v3_arbitrum",
            USDT0,
            EV,
            1_000_000,
            6_442_954_842_767_087_985_551
        );
        _assertNothingLeft(USDT0, USDT0_WETH_PAIR);
        _assertNothingLeft(WETH, EV_WETH_PAIR);
    }
}
