// SPDX-License-Identifier: LicenseRef-Fynd-License-1.1
pragma solidity ^0.8.26;

import {
    SafeERC20,
    IERC20
} from "@openzeppelin/contracts/token/ERC20/utils/SafeERC20.sol";
import {Address} from "@openzeppelin/contracts/utils/Address.sol";
import {BASE_USDC, BASE_WETH, Constants} from "../Constants.sol";
import {TestUtils} from "../TestUtils.sol";
import {TychoRouterTestSetup} from "../TychoRouterTestSetup.sol";
import {IExecutor} from "@interfaces/IExecutor.sol";
import {IPropAMM} from "@interfaces/IPropAMM.sol";
import {BASE_FORK_BLOCK} from "./Biconomy.t.sol";
import {MockPropAMM} from "./PropAMM.t.sol";
import {BiconomyDeployment} from "../deployments/Biconomy.sol";

// The door the Rust encoding tests write the calldata for, a placeholder.
address constant PLACEHOLDER_DOOR =
    address(uint160(uint256(keccak256("efficient-prop-door"))));

contract EfficientPropCalldataTest is TestUtils {
    /// The encoder's layout: the door, then the two tokens.
    function testEncodedLayout() public view {
        assertEq(
            loadCallDataFromFile("test_encode_efficient_prop_weth_usdc"),
            abi.encodePacked(PLACEHOLDER_DOOR, BASE_WETH, BASE_USDC)
        );
        assertEq(
            loadCallDataFromFile("test_encode_efficient_prop_usdc_weth"),
            abi.encodePacked(PLACEHOLDER_DOOR, BASE_USDC, BASE_WETH)
        );
    }
}

/// @notice Swaps through the TychoRouter at a mock listing door, with the
/// calldata the Rust encoder writes for `pamm:efficient_prop`. On Base that
/// system runs on Biconomy's `PropAMMExecutor`
/// (`config/test_executor_addresses.json`).
contract EfficientPropRouterTest is TychoRouterTestSetup, BiconomyDeployment {
    function getChain() public pure override returns (string memory) {
        return "base";
    }

    function getForkBlock() public pure override returns (uint256) {
        return BASE_FORK_BLOCK;
    }

    function testSingleSwap() public {
        uint256 amountIn = 1 ether;
        bytes memory callData = loadCallDataFromFile(
            "test_single_encoding_strategy_efficient_prop_weth_usdc"
        );
        deployCodeTo("PropAMM.t.sol:MockPropAMM", PLACEHOLDER_DOOR);
        MockPropAMM(PLACEHOLDER_DOOR).setPrice(BASE_WETH, BASE_USDC, 2000e6);
        deal(BASE_USDC, PLACEHOLDER_DOOR, 2000e6);
        deal(BASE_WETH, BOB, amountIn);
        uint256 usdcBefore = IERC20(BASE_USDC).balanceOf(BOB);

        vm.startPrank(BOB);
        IERC20(BASE_WETH).approve(tychoRouterAddr, amountIn);
        (bool success,) = tychoRouterAddr.call(callData);
        vm.stopPrank();

        assertTrue(success, "Call Failed");
        assertEq(IERC20(BASE_WETH).balanceOf(BOB), 0);
        assertEq(IERC20(BASE_USDC).balanceOf(BOB) - usdcBefore, 2000e6);
        assertEq(IERC20(BASE_WETH).balanceOf(tychoRouterAddr), 0);
        assertEq(IERC20(BASE_USDC).balanceOf(tychoRouterAddr), 0);
    }
}

/// @notice Fills an Efficient PropAMM listing door on Base through the
/// PropAMMExecutor deployed there, both directions: each fill pays exactly the
/// door's quote. The gas a fill costs is logged, not asserted.
///
/// Runs against `EFFICIENT_PROP_RPC`, a Base node or fork on which
/// `EFFICIENT_PROP_DOOR` is a WETH/USDC listing door quoting a live price, and
/// is skipped without either. A listing's price lives at most 30 s, so the
/// operator's post must be that recent.
contract EfficientPropDoorBaseForkTest is TestUtils, Constants {
    using SafeERC20 for IERC20;

    /// The PropAMMExecutor `executor_addresses.json` lists for Base.
    address constant EXECUTOR = 0xF30f4c985fCA63913f421F78058031FA6514eF7f;

    /// A taker no earlier call in a test touched.
    address constant RECEIVER =
        address(uint160(uint256(keccak256("efficient-prop-receiver"))));

    /// The listing door filled, `EFFICIENT_PROP_DOOR`.
    address door;

    function setUp() public {
        string memory rpc = vm.envOr("EFFICIENT_PROP_RPC", string(""));
        door = vm.envOr("EFFICIENT_PROP_DOOR", address(0));
        if (bytes(rpc).length == 0 || door == address(0)) {
            vm.skip(true);
            return;
        }
        vm.createSelectFork(rpc);
    }

    function testExecutorIsDeployed() public view {
        assertGt(EXECUTOR.code.length, 0);
        assertGt(door.code.length, 0);
    }

    function testSwapWethToUsdcMatchesQuote() public {
        _assertSwapMatchesQuote(BASE_WETH, BASE_USDC, 1 ether);
    }

    function testSwapUsdcToWethMatchesQuote() public {
        _assertSwapMatchesQuote(BASE_USDC, BASE_WETH, 2000e6);
    }

    function _assertSwapMatchesQuote(
        address tokenIn,
        address tokenOut,
        uint256 amountIn
    ) internal {
        bytes memory data = abi.encodePacked(door, tokenIn, tokenOut);
        // The router holds the input, and the receiver already holds some of
        // the output, as a returning taker does.
        deal(tokenIn, address(this), amountIn);
        deal(tokenOut, RECEIVER, 1);

        // The fill first, so that it runs on accounts and slots no earlier
        // call in this transaction touched, as a route's first fill does.
        uint256 beforeFill = vm.snapshotState();
        (uint256 amountOut, uint256 swapGas) = this.hop(data, amountIn);
        vm.revertToState(beforeFill);
        uint256 quoted = IPropAMM(door).quote(tokenIn, tokenOut, amountIn);

        emit log_named_uint("executor swap gas", swapGas);
        assertGt(quoted, 0);
        assertEq(amountOut, quoted);
    }

    /// The router's hop around the executor, as `Dispatcher` makes it: the
    /// executor's transfer data, the receiver's output balance, the input sent
    /// to the address the executor names, then a delegatecall of the
    /// executor's `swap`. Only that delegatecall is metered: the part of a
    /// swap tycho-simulation charges for, the router's own transfers being
    /// charged on top of it. A test calls it through `this`, so that it runs
    /// in a fresh frame, as the router's does.
    function hop(bytes calldata data, uint256 amountIn)
        external
        returns (uint256 amountOut, uint256 swapGas)
    {
        (, address funded, address tokenIn, address tokenOut,) =
            IExecutor(EXECUTOR).getTransferData(data);
        uint256 balanceBefore = IERC20(tokenOut).balanceOf(RECEIVER);
        IERC20(tokenIn).safeTransfer(funded, amountIn);

        uint256 gasBefore = gasleft();
        // forge-lint: disable-next-item(low-level-calls) Solidity has no high-level delegatecall.
        (bool success, bytes memory result) = EXECUTOR.delegatecall(
            abi.encodeCall(IExecutor.swap, (amountIn, data, RECEIVER))
        );
        swapGas = gasBefore - gasleft();
        Address.verifyCallResult(success, result);
        amountOut = IERC20(tokenOut).balanceOf(RECEIVER) - balanceBefore;
    }
}
