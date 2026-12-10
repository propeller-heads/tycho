// SPDX-License-Identifier: LicenseRef-Fynd-License-1.1
pragma solidity ^0.8.26;

import {console} from "forge-std/console.sol";
import {MockERC20} from "forge-std/mocks/MockERC20.sol";
import {IERC20} from "@openzeppelin/contracts/token/ERC20/IERC20.sol";
import {TychoRouterTestSetup} from "../TychoRouterTestSetup.sol";
import {TestUtils} from "../TestUtils.sol";
import {ALICE_PK, Constants} from "../Constants.sol";
import {
    LiquidfiExecutor,
    ILiquidfiEntry
} from "@src/executors/LiquidfiExecutor.sol";
import {TransferManager} from "@src/TransferManager.sol";
import {
    ClientFeeParams,
    TychoRouterV3,
    TychoRouter__NegativeSlippage
} from "@src/TychoRouterV3.sol";
import {LIQUIDFI_ENTRY, LiquidfiDeployment} from "../deployments/Liquidfi.sol";

/// @dev Records the call it gets and pays a fixed output from its own
/// balance, like LiquidFi's entry paying from its vault.
contract MockLiquidfiEntry is ILiquidfiEntry {
    address public fromToken;
    address public toToken;
    uint256 public minAmountOut;
    address public receiver;
    bytes public data;
    uint256 public amountIn;
    uint256 public payout;

    function setPayout(uint256 payout_) external {
        payout = payout_;
    }

    function swapWithContractBalance(
        address fromToken_,
        address toToken_,
        uint256 minAmountOut_,
        address receiver_,
        bytes calldata data_
    ) external returns (uint256, uint256) {
        fromToken = fromToken_;
        toToken = toToken_;
        minAmountOut = minAmountOut_;
        receiver = receiver_;
        data = data_;
        amountIn = IERC20(fromToken_).balanceOf(address(this));
        IERC20(toToken_).transfer(receiver_, payout);
        return (amountIn, payout);
    }
}

contract LiquidfiExecutorTest is TestUtils, Constants {
    LiquidfiExecutor internal executor;
    MockLiquidfiEntry internal entry;
    address internal constant TOKEN_IN = address(0x1111);
    address internal constant TOKEN_OUT = address(0x2222);
    address internal constant NATIVE =
        0xEeeeeEeeeEeEeeEeEeEeeEEEeeeeEeeeeeeeEEeE;

    function setUp() public {
        deployCodeTo("MockERC20.sol:MockERC20", TOKEN_IN);
        MockERC20(TOKEN_IN).initialize("In", "IN", 18);
        deployCodeTo("MockERC20.sol:MockERC20", TOKEN_OUT);
        MockERC20(TOKEN_OUT).initialize("Out", "OUT", 6);
        entry = new MockLiquidfiEntry();
        executor = new LiquidfiExecutor(address(entry));
        deal(TOKEN_OUT, address(entry), 1e30);
    }

    function _data(address tokenIn, address tokenOut)
        internal
        pure
        returns (bytes memory)
    {
        return abi.encodePacked(tokenIn, tokenOut);
    }

    function testZeroEntryIsRefused() public {
        vm.expectRevert(LiquidfiExecutor.LiquidfiExecutor__ZeroAddress.selector);
        new LiquidfiExecutor(address(0));
    }

    function testTransferData() public view {
        (
            TransferManager.TransferType kind,
            address receiver,
            address tokenIn,
            address tokenOut,
            bool outputToRouter
        ) = executor.getTransferData(_data(TOKEN_IN, TOKEN_OUT));
        assertEq(uint8(kind), uint8(TransferManager.TransferType.Transfer));
        assertEq(receiver, address(entry));
        assertEq(tokenIn, TOKEN_IN);
        assertEq(tokenOut, TOKEN_OUT);
        assertFalse(outputToRouter);
        assertEq(executor.fundsExpectedAddress(""), address(entry));
    }

    function testTooShortDataIsRefused() public {
        bytes memory data = abi.encodePacked(TOKEN_IN, bytes19(0));
        vm.expectRevert(
            LiquidfiExecutor.LiquidfiExecutor__InvalidDataLength.selector
        );
        executor.getTransferData(data);
        vm.expectRevert(
            LiquidfiExecutor.LiquidfiExecutor__InvalidDataLength.selector
        );
        executor.swap(1, data, BOB);
    }

    function testInvalidTokens() public {
        bytes[5] memory invalid = [
            _data(TOKEN_IN, TOKEN_IN),
            _data(address(0), TOKEN_OUT),
            _data(TOKEN_IN, address(0)),
            _data(NATIVE, TOKEN_OUT),
            _data(TOKEN_IN, NATIVE)
        ];
        for (uint256 i; i < invalid.length; ++i) {
            vm.expectRevert(
                LiquidfiExecutor.LiquidfiExecutor__InvalidToken.selector
            );
            executor.swap(1, invalid[i], BOB);
        }
    }

    function testZeroAmountIsRefused() public {
        vm.expectRevert(LiquidfiExecutor.LiquidfiExecutor__ZeroAmount.selector);
        executor.swap(0, _data(TOKEN_IN, TOKEN_OUT), BOB);
    }

    /// @dev The entry gets the swap's tokens, the receiver, no minimum (the
    /// route's `minAmountOut` is the price check) and empty data.
    function testForwardsTheSwap() public {
        entry.setPayout(7);
        deal(TOKEN_IN, address(entry), 3);
        executor.swap(3, _data(TOKEN_IN, TOKEN_OUT), BOB);
        assertEq(entry.fromToken(), TOKEN_IN);
        assertEq(entry.toToken(), TOKEN_OUT);
        assertEq(entry.receiver(), BOB);
        assertEq(entry.minAmountOut(), 0);
        assertEq(entry.data(), "");
        assertEq(entry.amountIn(), 3);
        assertEq(IERC20(TOKEN_OUT).balanceOf(BOB), 7);
    }

    /// @dev Bytes after the tokens reach the entry unchanged as its `data`.
    function testForwardsTrailingBytesAsData() public {
        bytes memory voucher = hex"0badc0ffee";
        deal(TOKEN_IN, address(entry), 3);
        executor.swap(
            3, abi.encodePacked(_data(TOKEN_IN, TOKEN_OUT), voucher), BOB
        );
        assertEq(entry.data(), voucher);
    }

    /// @dev The Rust encoder's bytes decode to its tokens: WBNB for USDT.
    function testDecodesRustEncodedData() public view {
        (,, address tokenIn, address tokenOut,) = executor.getTransferData(
            loadCallDataFromFile("test_encode_liquidfi")
        );
        assertEq(tokenIn, 0xbb4CdB9CBd36B01bD1cBaEBF2De08d9173bc095c);
        assertEq(tokenOut, 0x55d398326f99059fF775485246999027B3197955);
    }
}

/// @dev The entry's quote view.
interface ILiquidfiQuoter {
    function quoteExactInput(address fromToken, address toToken, uint256 amount)
        external
        view
        returns (uint256);
}

/// @dev Swaps through a TychoRouter on a fork, the shared setup's fresh one or
/// the chain's production one, and checks each output against the entry's
/// quote at the fork block, which the simulation samples.
abstract contract LiquidfiForkTest is TychoRouterTestSetup, LiquidfiDeployment {
    /// @dev Pays every pair's output; the entry draws on it with an allowance.
    address internal constant VAULT =
        0x8d6fCF96253cD9C828b7C5D37eBcC1E1F0D7aA5e;
    /// @dev Holds EXECUTOR_SETTER_ROLE on the production TychoRouter of each
    /// chain these tests fork, at their fork blocks.
    address internal constant PRODUCTION_EXECUTOR_SETTER =
        0x613112ACD43d95d4bE257Dae562Fb8Ea4d7ED455;
    bytes4 internal constant EXCEEDS_CAPACITY =
        bytes4(keccak256("ExceedsCapacity()"));

    /// @dev The router the swaps go through.
    TychoRouterV3 internal router;

    /// @dev The chain's TychoRouter, as config/router_addresses.json lists it.
    function productionRouter() internal pure virtual returns (address);

    function setUp() public virtual override {
        super.setUp();
        router = TychoRouterV3(payable(tychoRouterAddr));
    }

    function _data(address tokenIn, address tokenOut)
        internal
        pure
        returns (bytes memory)
    {
        return abi.encodePacked(tokenIn, tokenOut);
    }

    /// @dev Adds `amount` of `token` to the vault, which at the fork blocks
    /// holds too little of some outputs to fill a test-sized swap.
    function _stock(address token, uint256 amount) internal {
        deal(token, VAULT, IERC20(token).balanceOf(VAULT) + amount);
    }

    function _quote(address tokenIn, address tokenOut, uint256 amountIn)
        internal
        view
        returns (uint256)
    {
        return ILiquidfiQuoter(LIQUIDFI_ENTRY)
            .quoteExactInput(tokenIn, tokenOut, amountIn);
    }

    /// @dev Registers the executor on the chain's production router, before the
    /// fork's timestamp so its activation delay has passed when the tests swap
    /// at it, and swaps through that router from then on: it is the caller the
    /// entry sees in production.
    function _useProductionRouter() internal {
        router = TychoRouterV3(payable(productionRouter()));
        address[] memory executors = new address[](1);
        executors[0] = _liquidfiExecutor;
        vm.warp(forkTimestamp - _SETUP_TIME_OFFSET_NEW_EXECUTOR);
        vm.prank(PRODUCTION_EXECUTOR_SETTER);
        router.setExecutors(executors);
        vm.warp(forkTimestamp);
    }

    /// @dev Sells `amountIn` through `router` with a signed 1% client fee, the
    /// path most routes take, and returns what the venue paid out of its vault.
    /// Checks BOB got that less the fee, the router kept only the fee, and none
    /// of the input stayed with it.
    function _routerSwap(
        address tokenIn,
        address tokenOut,
        uint256 amountIn,
        uint256 expected
    ) internal returns (uint256 paid) {
        bytes memory swap = encodeSingleSwap(
            _liquidfiExecutor, _data(tokenIn, tokenOut)
        );
        uint256 minAmountOut = expected * 98 / 100;
        ClientFeeParams memory feeParams = makeClientFeeParams(
            1_000_000,
            0,
            amountIn,
            tokenIn,
            tokenOut,
            expected,
            minAmountOut,
            BOB,
            swap,
            address(router),
            ALICE_PK
        );
        deal(tokenIn, BOB, amountIn);
        uint256 vaultBefore = IERC20(tokenOut).balanceOf(VAULT);
        uint256 bobBefore = IERC20(tokenOut).balanceOf(BOB);
        uint256 routerInBefore = IERC20(tokenIn).balanceOf(address(router));
        uint256 routerOutBefore = IERC20(tokenOut).balanceOf(address(router));
        vm.startPrank(BOB);
        IERC20(tokenIn).approve(address(router), amountIn);
        uint256 received = router.singleSwap(
            amountIn,
            tokenIn,
            tokenOut,
            expected,
            minAmountOut,
            BOB,
            feeParams,
            swap
        );
        vm.stopPrank();

        paid = vaultBefore - IERC20(tokenOut).balanceOf(VAULT);
        assertEq(IERC20(tokenOut).balanceOf(BOB) - bobBefore, received);
        assertLt(received, paid);
        assertGe(received, minAmountOut);
        assertEq(
            IERC20(tokenOut).balanceOf(address(router)) - routerOutBefore,
            paid - received
        );
        assertEq(IERC20(tokenIn).balanceOf(address(router)), routerInBefore);
    }

    /// @dev Both directions of a pair pay exactly the entry's quote at the
    /// fork block, the value the simulation samples.
    function _assertBothDirections(
        address tokenA,
        address tokenB,
        uint256 sellA,
        uint256 sellB
    ) internal {
        uint256 expectedB = _quote(tokenA, tokenB, sellA);
        assertEq(_routerSwap(tokenA, tokenB, sellA, expectedB), expectedB);
        uint256 expectedA = _quote(tokenB, tokenA, sellB);
        assertEq(_routerSwap(tokenB, tokenA, sellB, expectedA), expectedA);
    }

    /// @dev A route minimum one unit above the quote reverts the whole swap on
    /// the router's slippage check, and the input stays with the user.
    function _assertRouteMinimumReverts(
        address tokenIn,
        address tokenOut,
        uint256 amountIn
    ) internal {
        uint256 minAmountOut =
            _quote(tokenIn, tokenOut, amountIn) + 1;
        deal(tokenIn, BOB, amountIn);
        vm.startPrank(BOB);
        IERC20(tokenIn).approve(address(router), amountIn);
        bytes memory swap =
            encodeSingleSwap(_liquidfiExecutor, _data(tokenIn, tokenOut));
        vm.expectRevert(
            abi.encodeWithSelector(
                TychoRouter__NegativeSlippage.selector,
                minAmountOut - 1,
                minAmountOut
            )
        );
        router.singleSwap(
            amountIn,
            tokenIn,
            tokenOut,
            minAmountOut,
            minAmountOut,
            BOB,
            noClientFee(),
            swap
        );
        vm.stopPrank();
        assertEq(IERC20(tokenIn).balanceOf(BOB), amountIn);
    }

    /// @dev An input past the pair's capacity for this price push reverts the
    /// swap instead of filling part of it, and the input stays with the user.
    function _assertPastCapacityReverts(
        address tokenIn,
        address tokenOut,
        uint256 amountIn
    ) internal {
        vm.expectRevert(EXCEEDS_CAPACITY);
        _quote(tokenIn, tokenOut, amountIn);

        deal(tokenIn, BOB, amountIn);
        vm.startPrank(BOB);
        IERC20(tokenIn).approve(address(router), amountIn);
        bytes memory swap =
            encodeSingleSwap(_liquidfiExecutor, _data(tokenIn, tokenOut));
        vm.expectRevert(EXCEEDS_CAPACITY);
        router.singleSwap(
            amountIn, tokenIn, tokenOut, 1, 1, BOB, noClientFee(), swap
        );
        vm.stopPrank();
        assertEq(IERC20(tokenIn).balanceOf(BOB), amountIn);
    }

    /// @dev Gas of the executor's swap alone (the entry call and the executor
    /// around it), the protocol part the simulation reports, with the input
    /// already at the entry as the TychoRouter leaves it. It stays within
    /// `budget`, the chain's `swap_gas` in the simulation.
    function _assertGas(
        address tokenIn,
        address tokenOut,
        uint256 amountIn,
        uint256 budget
    ) internal {
        deal(
            tokenIn,
            LIQUIDFI_ENTRY,
            IERC20(tokenIn).balanceOf(LIQUIDFI_ENTRY) + amountIn
        );
        bytes memory data = _data(tokenIn, tokenOut);
        uint256 start = gasleft();
        LiquidfiExecutor(_liquidfiExecutor).swap(amountIn, data, BOB);
        uint256 used = start - gasleft();
        console.log("LiquidFi protocol gas", used);
        assertLe(used, budget);
    }
}

contract LiquidfiBscTest is LiquidfiForkTest {
    /// @dev The simulation's `swap_gas` on BSC; change both together.
    uint256 internal constant BSC_SWAP_GAS = 187_000;
    address internal constant USDT = 0x55d398326f99059fF775485246999027B3197955;
    address internal constant WBNB = 0xbb4CdB9CBd36B01bD1cBaEBF2De08d9173bc095c;
    address internal constant USDC = 0x8AC76a51cc950d9822D68b83fE1Ad97B32Cd580d;

    function getChain() public pure override returns (string memory) {
        return "bsc";
    }

    /// @dev After the pricing upgrade of 2026-11-24 (135,443,491), with both
    /// pairs priced. The vault holds almost no USDT here, so `setUp` adds some.
    function getForkBlock() public pure override returns (uint256) {
        return 138509000;
    }

    function productionRouter() internal pure override returns (address) {
        return 0xEe7eCe626064BDA1c6aFDb8A281afe44Eabd3242;
    }

    function setUp() public override {
        super.setUp();
        _stock(USDT, 10_000 ether);
    }

    function testBothDirectionsWbnb() public {
        _assertBothDirections(USDT, WBNB, 50 ether, 0.05 ether);
    }

    function testBothDirectionsUsdc() public {
        _assertBothDirections(USDT, USDC, 100 ether, 100 ether);
    }

    function testProductionRouterBothDirections() public {
        _useProductionRouter();
        _assertBothDirections(USDT, WBNB, 50 ether, 0.05 ether);
    }

    function testRouteMinimumAboveTheQuoteReverts() public {
        _assertRouteMinimumReverts(WBNB, USDT, 0.05 ether);
    }

    /// @dev USDT/USDC takes at most 10,000 USDT per price push.
    function testPastCapacityReverts() public {
        _assertPastCapacityReverts(USDT, USDC, 20_000 ether);
    }

    /// @dev The Rust-encoded router call sells 0.1 WBNB at the entry's quote.
    function testRustEncodedRouterCall() public {
        uint256 expected = _quote(WBNB, USDT, 0.1 ether);
        deal(WBNB, BOB, 0.1 ether);
        vm.startPrank(BOB);
        IERC20(WBNB).approve(tychoRouterAddr, 0.1 ether);
        (bool success, bytes memory result) = tychoRouterAddr.call(
            loadCallDataFromFile("test_single_encoding_strategy_liquidfi")
        );
        vm.stopPrank();
        assertTrue(success, "Rust-encoded LiquidFi swap failed");
        assertEq(abi.decode(result, (uint256)), expected);
        assertEq(IERC20(USDT).balanceOf(BOB), expected);
        assertEq(IERC20(WBNB).balanceOf(tychoRouterAddr), 0);
    }

    /// @dev The Rust-encoded route sells 100 USDC for USDT on the USDC pair and
    /// that USDT for WBNB on the WBNB pair, the second hop funded only by the
    /// first one's output. BOB gets the second pair's quote for that output,
    /// the USDT the vault pays on the first hop comes straight back on the
    /// second, and the router keeps nothing.
    function testRustEncodedSequentialRoute() public {
        uint256 usdt = _quote(USDC, USDT, 100 ether);
        uint256 expected = _quote(USDT, WBNB, usdt);
        uint256 vaultUsdt = IERC20(USDT).balanceOf(VAULT);
        uint256 bobWbnb = IERC20(WBNB).balanceOf(BOB);
        deal(USDC, BOB, 100 ether);
        vm.startPrank(BOB);
        IERC20(USDC).approve(tychoRouterAddr, 100 ether);
        (bool success, bytes memory result) = tychoRouterAddr.call(
            loadCallDataFromFile("test_sequential_encoding_strategy_liquidfi")
        );
        vm.stopPrank();
        assertTrue(success, "Rust-encoded LiquidFi route failed");
        assertEq(abi.decode(result, (uint256)), expected);
        assertEq(IERC20(WBNB).balanceOf(BOB) - bobWbnb, expected);
        assertEq(IERC20(USDT).balanceOf(VAULT), vaultUsdt);
        assertEq(IERC20(USDC).balanceOf(tychoRouterAddr), 0);
        assertEq(IERC20(USDT).balanceOf(tychoRouterAddr), 0);
        assertEq(IERC20(WBNB).balanceOf(tychoRouterAddr), 0);
    }

    /// @dev Each direction in its own test, so each starts cold; `swap_gas`
    /// for BSC is the highest of the four, rounded up.
    function testGasSellWbnb() public {
        _assertGas(WBNB, USDT, 0.05 ether, BSC_SWAP_GAS);
    }

    function testGasBuyWbnb() public {
        _assertGas(USDT, WBNB, 50 ether, BSC_SWAP_GAS);
    }

    function testGasSellUsdc() public {
        _assertGas(USDC, USDT, 50 ether, BSC_SWAP_GAS);
    }

    function testGasBuyUsdc() public {
        _assertGas(USDT, USDC, 50 ether, BSC_SWAP_GAS);
    }
}

contract LiquidfiBaseTest is LiquidfiForkTest {
    /// @dev The simulation's `swap_gas` on Base; change both together.
    uint256 internal constant BASE_SWAP_GAS = 189_000;
    address internal constant WETH = 0x4200000000000000000000000000000000000006;
    address internal constant USDC = 0x833589fCD6eDb6E08f4c7C32D4f71b54bdA02913;

    function getChain() public pure override returns (string memory) {
        return "base";
    }

    /// @dev After the pricing upgrade of 2026-11-24 (61,621,146), with WETH
    /// priced both ways.
    function getForkBlock() public pure override returns (uint256) {
        return 68500000;
    }

    function productionRouter() internal pure override returns (address) {
        return 0xd374c00614f95492D816b5957E3797ce3f0c445C;
    }

    function testBothDirections() public {
        _assertBothDirections(WETH, USDC, 0.1 ether, 100e6);
    }

    function testProductionRouterBothDirections() public {
        _useProductionRouter();
        _assertBothDirections(WETH, USDC, 0.1 ether, 100e6);
    }

    function testRouteMinimumAboveTheQuoteReverts() public {
        _assertRouteMinimumReverts(WETH, USDC, 0.1 ether);
    }

    /// @dev WETH/USDC takes at most 2.2 WETH per price push.
    function testPastCapacityReverts() public {
        _assertPastCapacityReverts(WETH, USDC, 5 ether);
    }

    /// @dev Each direction in its own test, so each starts cold; `swap_gas`
    /// for Base is the higher of the two, rounded up.
    function testGasSellWeth() public {
        _assertGas(WETH, USDC, 0.1 ether, BASE_SWAP_GAS);
    }

    function testGasBuyWeth() public {
        _assertGas(USDC, WETH, 100e6, BASE_SWAP_GAS);
    }
}
