// SPDX-License-Identifier: LicenseRef-Fynd-License-1.1
pragma solidity ^0.8.26;

import {IERC20} from "@openzeppelin/contracts/token/ERC20/IERC20.sol";
import {
    SafeERC20
} from "@openzeppelin/contracts/token/ERC20/utils/SafeERC20.sol";
import {ERC20Mock} from "@openzeppelin/contracts/mocks/token/ERC20Mock.sol";
import {
    IUniswapV2Pair
} from "@uniswap-v2/contracts/interfaces/IUniswapV2Pair.sol";
import {Test} from "forge-std/Test.sol";
import {TestUtils} from "../TestUtils.sol";
import {TychoRouterTestSetup} from "../TychoRouterTestSetup.sol";
import {BaseConstants} from "../Constants.sol";
import {
    ClientFeeParams,
    TychoRouter__NegativeSlippage
} from "@src/TychoRouterV3.sol";
import {TransferManager} from "@src/TransferManager.sol";
import {
    DodoAmmV2Executor,
    DodoAmmV2Executor__InsufficientLiquidity,
    DodoAmmV2Executor__InvalidDataLength,
    DodoAmmV2Executor__InvalidTarget,
    DodoAmmV2Executor__ZeroFactory,
    DodoAmmV2Executor__ZeroInitCodeHash
} from "@src/executors/DodoAmmV2Executor.sol";

/// @dev The DODO AMM V2 factory's own entrypoints (DODOEX/Uniswap-v2-core, feat/protocol-fee).
interface IDodoAmmV2Factory {
    function createPair(address tokenA, address tokenB, uint256 feeRate)
        external
        returns (address pair);
    function getPair(address tokenA, address tokenB, uint256 feeRate)
        external
        view
        returns (address pair);
}

/// @dev The pair's per-pair fee getter.
interface IDodoAmmV2Pair {
    function feeRate() external view returns (uint256);
}

/// @dev Base addresses and the fork block shared by the executor and router tests.
abstract contract DodoAmmV2Base is BaseConstants {
    address constant DODO_FACTORY = 0x1909B6842964030aF3897bdf8ba760bD91439463;
    /// keccak256 of the pair creation code embedded in the factory's runtime code; every pair's
    /// address on Base matches CREATE2 with it (UniswapV2Factory.sol:29-33, commit 54887d9f).
    bytes32 constant DODO_INIT_CODE_HASH =
        0x2ebf1082215ab683deab4ee8ff50d42205db2059829b641717ab3f61f18d481a;

    address constant ZBTC = 0xA4Ec5895bdcD4b48A86839AAF0A263125eAb997d;
    address constant POLYMARKET = 0xC8C247C166a25972EC0F6f8c1Ea04a2141073B07;

    /// ZBTC/Polymarket pairs at fees 1, 5, 30 and 100 bps.
    address constant PAIR_FEE_1 = 0x9B2Ed2B8578e105D94D1DF36C5D836d54AbDfAA9;
    address constant PAIR_FEE_5 = 0x4c02826fB6b8c385074cA959eEA42BebEE322231;
    address constant PAIR_FEE_30 = 0xbe62183C9879254e501EcaF4A6AB45397D634d22;
    address constant PAIR_FEE_100 = 0xEE68226A772b1d0d514D01F346De279748880bfd;
    /// WETH/ZBTC at fee 30, with 1000 wei of each.
    address constant PAIR_WETH_ZBTC_FEE_30 =
        0x49412f7a4d33367a8101d3dF2A94f0E84D987CcF;
    /// A Uniswap V2 pair (WETH/USDC), from another factory.
    address constant UNISWAP_V2_WETH_USDC =
        0x88A43bbDF9D098eEC7bCEda4e2494615dfD9bB9C;

    /// The DODO AMM V2 factory and pairs emit no log between blocks 65268827 and this one.
    uint256 constant DODO_FORK_BLOCK = 65314935;

    /// @dev The pair's exact-input output, written out from the K check
    ///      `(balIn * 10000 - amountIn * fee) * balOut * 10000 >= rIn * rOut * 10000^2`
    ///      (UniswapV2Pair.sol:201-207, commit 54887d9f), independently of the executor.
    function _formula(
        uint256 amountIn,
        uint256 reserveIn,
        uint256 reserveOut,
        uint256 fee
    ) internal pure returns (uint256) {
        uint256 inWithFee = amountIn * (10000 - fee);
        return (inWithFee * reserveOut) / (reserveIn * 10000 + inWithFee);
    }

    function _quote(
        address pair,
        address tokenIn,
        uint256 amountIn,
        uint256 fee
    ) internal view returns (uint256) {
        (uint112 reserve0, uint112 reserve1,) =
            IUniswapV2Pair(pair).getReserves();
        bool zeroForOne = tokenIn == IUniswapV2Pair(pair).token0();
        return zeroForOne
            ? _formula(amountIn, reserve0, reserve1, fee)
            : _formula(amountIn, reserve1, reserve0, fee);
    }
}

contract DodoAmmV2ExecutorExposed is DodoAmmV2Executor {
    constructor(address factory_, bytes32 initCodeHash_)
        DodoAmmV2Executor(factory_, initCodeHash_)
    {}

    function decodeParams(bytes calldata data)
        external
        pure
        returns (
            address target,
            address tokenIn,
            address tokenOut,
            uint16 feeBps
        )
    {
        return _decodeData(data);
    }

    function pairFor(address token0, address token1, uint256 feeBps)
        external
        view
        returns (address)
    {
        return _pairFor(token0, token1, feeBps);
    }
}

/// @dev Executor tests without the router, on a Base fork.
contract DodoAmmV2ExecutorTest is Test, TestUtils, DodoAmmV2Base {
    DodoAmmV2ExecutorExposed executor;
    address constant RECEIVER = address(0xB0B);

    function setUp() public {
        vm.createSelectFork(vm.rpcUrl("base"), DODO_FORK_BLOCK);
        executor =
            new DodoAmmV2ExecutorExposed(DODO_FACTORY, DODO_INIT_CODE_HASH);
    }

    function testConstructorRejectsZeroFactory() public {
        vm.expectRevert(DodoAmmV2Executor__ZeroFactory.selector);
        new DodoAmmV2Executor(address(0), DODO_INIT_CODE_HASH);
    }

    function testConstructorRejectsZeroInitCodeHash() public {
        vm.expectRevert(DodoAmmV2Executor__ZeroInitCodeHash.selector);
        new DodoAmmV2Executor(DODO_FACTORY, bytes32(0));
    }

    /// @dev 60 bytes is Uniswap V2's layout, without the fee; 61 and 63 are one byte off.
    function testInvalidDataLength() public {
        bytes[3] memory invalid = [
            abi.encodePacked(PAIR_FEE_5, ZBTC, POLYMARKET),
            abi.encodePacked(PAIR_FEE_5, ZBTC, POLYMARKET, uint8(5)),
            abi.encodePacked(PAIR_FEE_5, ZBTC, POLYMARKET, uint24(5))
        ];
        for (uint256 i; i < invalid.length; ++i) {
            vm.expectRevert(DodoAmmV2Executor__InvalidDataLength.selector);
            executor.getTransferData(invalid[i]);
            vm.expectRevert(DodoAmmV2Executor__InvalidDataLength.selector);
            executor.fundsExpectedAddress(invalid[i]);
            vm.expectRevert(DodoAmmV2Executor__InvalidDataLength.selector);
            executor.swap(1e15, invalid[i], RECEIVER);
        }
    }

    function testGetTransferData() public view {
        bytes memory data =
            abi.encodePacked(PAIR_FEE_5, POLYMARKET, ZBTC, uint16(5));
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
        assertEq(receiver, PAIR_FEE_5);
        assertEq(tokenIn, POLYMARKET);
        assertEq(tokenOut, ZBTC);
        assertFalse(outputToRouter);
        assertEq(executor.fundsExpectedAddress(data), PAIR_FEE_5);
    }

    /// @dev The executor's CREATE2 address agrees with the factory's own registry for every
    ///      fee, and each pair reports that fee.
    function testPairForMatchesFactory() public view {
        address[4] memory pairs =
            [PAIR_FEE_1, PAIR_FEE_5, PAIR_FEE_30, PAIR_FEE_100];
        uint16[4] memory fees = [uint16(1), 5, 30, 100];
        for (uint256 i; i < pairs.length; ++i) {
            assertEq(
                IDodoAmmV2Factory(DODO_FACTORY)
                    .getPair(ZBTC, POLYMARKET, fees[i]),
                pairs[i]
            );
            assertEq(executor.pairFor(ZBTC, POLYMARKET, fees[i]), pairs[i]);
            assertEq(IDodoAmmV2Pair(pairs[i]).feeRate(), fees[i]);
        }
        assertEq(executor.pairFor(BASE_WETH, ZBTC, 30), PAIR_WETH_ZBTC_FEE_30);
    }

    /// @dev Sends `amountIn` to the pair as the router would, swaps through the executor and
    ///      checks the receiver got the formula's output at the pair's fee. Asserts the amount
    ///      is one where a fee one bps higher or lower floors to a different output, so the
    ///      check proves the executor priced with this fee.
    function _swapAndCheck(
        address pair,
        uint16 fee,
        address tokenIn,
        address tokenOut,
        uint256 amountIn
    ) internal returns (uint256 amountOut) {
        uint256 expected = _quote(pair, tokenIn, amountIn, fee);
        assertGt(expected, 0);
        assertNotEq(expected, _quote(pair, tokenIn, amountIn, fee + 1));
        if (fee > 0) {
            assertNotEq(expected, _quote(pair, tokenIn, amountIn, fee - 1));
        }

        deal(tokenIn, address(this), amountIn);
        IERC20(tokenIn).transfer(pair, amountIn);
        uint256 before = IERC20(tokenOut).balanceOf(RECEIVER);
        executor.swap(
            amountIn, abi.encodePacked(pair, tokenIn, tokenOut, fee), RECEIVER
        );
        amountOut = IERC20(tokenOut).balanceOf(RECEIVER) - before;
        assertEq(amountOut, expected);
    }

    function testSwapFee1BothDirections() public {
        _swapAndCheck(PAIR_FEE_1, 1, ZBTC, POLYMARKET, 1e15);
        _swapAndCheck(PAIR_FEE_1, 1, POLYMARKET, ZBTC, 1e22);
    }

    function testSwapFee5BothDirections() public {
        _swapAndCheck(PAIR_FEE_5, 5, ZBTC, POLYMARKET, 1e15);
        _swapAndCheck(PAIR_FEE_5, 5, POLYMARKET, ZBTC, 1e22);
    }

    function testSwapFee30BothDirections() public {
        _swapAndCheck(PAIR_FEE_30, 30, ZBTC, POLYMARKET, 1e15);
        _swapAndCheck(PAIR_FEE_30, 30, POLYMARKET, ZBTC, 1e22);
    }

    function testSwapFee100BothDirections() public {
        _swapAndCheck(PAIR_FEE_100, 100, ZBTC, POLYMARKET, 1e15);
        _swapAndCheck(PAIR_FEE_100, 100, POLYMARKET, ZBTC, 1e22);
    }

    /// @dev The executor asks for the largest output the pair accepts: one more fails the
    ///      pair's K check, in both directions.
    function testFormulaIsThePairsMaximum() public {
        _assertFormulaPlusOneReverts(ZBTC, 1e15, true);
        _assertFormulaPlusOneReverts(POLYMARKET, 1e22, false);
    }

    /// @dev Sends `amountIn` to the pair and checks that asking for one more than the formula
    ///      reverts K and the formula itself succeeds. Runs from a snapshot, because an input left
    ///      in the pair by a reverted swap would count as input to the next one.
    function _assertFormulaPlusOneReverts(
        address tokenIn,
        uint256 amountIn,
        bool zeroForOne
    ) internal {
        uint256 snapshot = vm.snapshotState();
        uint256 out = _quote(PAIR_FEE_5, tokenIn, amountIn, 5);
        deal(tokenIn, address(this), amountIn);
        IERC20(tokenIn).transfer(PAIR_FEE_5, amountIn);
        vm.expectRevert("UniswapV2: K");
        if (zeroForOne) {
            IUniswapV2Pair(PAIR_FEE_5).swap(0, out + 1, RECEIVER, "");
        } else {
            IUniswapV2Pair(PAIR_FEE_5).swap(out + 1, 0, RECEIVER, "");
        }
        // The formula's output succeeds.
        if (zeroForOne) {
            IUniswapV2Pair(PAIR_FEE_5).swap(0, out, RECEIVER, "");
        } else {
            IUniswapV2Pair(PAIR_FEE_5).swap(out, 0, RECEIVER, "");
        }
        vm.revertToState(snapshot);
    }

    /// @dev A fee other than the pair's names another CREATE2 address. A lower fee would ask
    ///      for more than the pair pays and a higher one for less; both are refused before the
    ///      pair is called.
    function testWrongFeeRevertsInvalidTarget() public {
        uint16[4] memory wrongFees = [uint16(0), 4, 6, 30];
        for (uint256 i; i < wrongFees.length; ++i) {
            vm.expectRevert(DodoAmmV2Executor__InvalidTarget.selector);
            executor.swap(
                1e15,
                abi.encodePacked(PAIR_FEE_5, ZBTC, POLYMARKET, wrongFees[i]),
                RECEIVER
            );
        }
    }

    /// @dev A fee above the factory's bound of 10000 names no pair the factory can create, so
    ///      the CREATE2 check refuses it before the fee reaches the formula.
    function testFeeAboveFactoryBoundRevertsInvalidTarget() public {
        uint16[2] memory fees = [uint16(10001), type(uint16).max];
        for (uint256 i; i < fees.length; ++i) {
            vm.expectRevert(DodoAmmV2Executor__InvalidTarget.selector);
            executor.swap(
                1e15,
                abi.encodePacked(PAIR_FEE_5, ZBTC, POLYMARKET, fees[i]),
                RECEIVER
            );
        }
    }

    /// @dev Real pairs, but tokens that are not theirs, also fail the CREATE2 check.
    function testWrongTokensRevertInvalidTarget() public {
        vm.expectRevert(DodoAmmV2Executor__InvalidTarget.selector);
        executor.swap(
            1e15,
            abi.encodePacked(PAIR_FEE_5, BASE_WETH, POLYMARKET, uint16(5)),
            RECEIVER
        );
    }

    /// @dev A Uniswap V2 pair has the same interface but another factory, so it is refused.
    function testPoolNotFromFactoryRevertsInvalidTarget() public {
        deal(BASE_WETH, address(this), 1e15);
        IERC20(BASE_WETH).transfer(UNISWAP_V2_WETH_USDC, 1e15);
        vm.expectRevert(DodoAmmV2Executor__InvalidTarget.selector);
        executor.swap(
            1e15,
            abi.encodePacked(
                UNISWAP_V2_WETH_USDC, BASE_WETH, BASE_USDC, uint16(30)
            ),
            RECEIVER
        );
    }

    /// @dev The indexer's largest fee (`max_fee=1000` in base-dodo-amm-v2.yaml) and fees no
    ///      existing pair has: pairs created
    ///      through the real factory on the fork, with liquidity added, swap at the formula in
    ///      both directions.
    function testSwapOnPairsCreatedByTheFactory() public {
        ERC20Mock tokenA = new ERC20Mock();
        ERC20Mock tokenB = new ERC20Mock();
        uint16[3] memory fees = [uint16(1000), 0, 777];
        for (uint256 i; i < fees.length; ++i) {
            address pair = IDodoAmmV2Factory(DODO_FACTORY)
                .createPair(address(tokenA), address(tokenB), fees[i]);
            assertEq(
                executor.pairFor(
                    IUniswapV2Pair(pair).token0(),
                    IUniswapV2Pair(pair).token1(),
                    fees[i]
                ),
                pair
            );
            deal(address(tokenA), pair, 3e24);
            deal(address(tokenB), pair, 7e23);
            IUniswapV2Pair(pair).mint(address(this));

            _swapAndCheck(pair, fees[i], address(tokenA), address(tokenB), 1e21);
            _swapAndCheck(pair, fees[i], address(tokenB), address(tokenA), 3e20);
        }
    }

    /// @dev Anyone can create a pair, so a pair the factory created but nobody funded passes
    ///      the CREATE2 check with reserves (0, 0), and the executor refuses it.
    function testUnfundedPairRevertsInsufficientLiquidity() public {
        ERC20Mock tokenA = new ERC20Mock();
        ERC20Mock tokenB = new ERC20Mock();
        address pair = IDodoAmmV2Factory(DODO_FACTORY)
            .createPair(address(tokenA), address(tokenB), 30);
        deal(address(tokenA), pair, 1e18);

        vm.expectRevert(DodoAmmV2Executor__InsufficientLiquidity.selector);
        executor.swap(
            1e18,
            abi.encodePacked(
                pair, address(tokenA), address(tokenB), uint16(30)
            ),
            RECEIVER
        );
    }

    /// @dev The Rust encoder's calldata decodes to the pair, tokens and fee, and swaps.
    function testDecodeEncoderCalldata() public view {
        (address target, address tokenIn, address tokenOut, uint16 fee) = executor.decodeParams(
            loadCallDataFromFile("test_encode_dodo_amm_v2_zero_for_one")
        );
        assertEq(target, PAIR_FEE_5);
        assertEq(tokenIn, ZBTC);
        assertEq(tokenOut, POLYMARKET);
        assertEq(fee, 5);

        (target, tokenIn, tokenOut, fee) = executor.decodeParams(
            loadCallDataFromFile("test_encode_dodo_amm_v2_one_for_zero")
        );
        assertEq(target, PAIR_FEE_5);
        assertEq(tokenIn, POLYMARKET);
        assertEq(tokenOut, ZBTC);
        assertEq(fee, 5);
    }

    function testSwapEncoderCalldata() public {
        bytes memory data =
            loadCallDataFromFile("test_encode_dodo_amm_v2_zero_for_one");
        uint256 expected = _quote(PAIR_FEE_5, ZBTC, 1e15, 5);
        deal(ZBTC, address(this), 1e15);
        IERC20(ZBTC).transfer(PAIR_FEE_5, 1e15);
        executor.swap(1e15, data, RECEIVER);
        assertEq(IERC20(POLYMARKET).balanceOf(RECEIVER), expected);

        data = loadCallDataFromFile("test_encode_dodo_amm_v2_one_for_zero");
        expected = _quote(PAIR_FEE_5, POLYMARKET, 1e22, 5);
        deal(POLYMARKET, address(this), 1e22);
        IERC20(POLYMARKET).transfer(PAIR_FEE_5, 1e22);
        executor.swap(1e22, data, RECEIVER);
        assertEq(IERC20(ZBTC).balanceOf(RECEIVER), expected);
    }
}

/// @dev Router tests: calldata from the Rust encoder (tests/protocol_integration_tests.rs) runs
///      through TychoRouterV3, the Dispatcher and the executor on a Base fork.
contract DodoAmmV2RouterTest is TychoRouterTestSetup, DodoAmmV2Base {
    /// @dev Where the executor is placed: derived from its name, so deployments the shared
    ///      setup adds do not move it, and the Rust-encoded calldata
    ///      (config/test_executor_addresses.json) keeps addressing it.
    address constant DODO_EXECUTOR =
        address(uint160(uint256(keccak256("tycho.test.DodoAmmV2Executor"))));

    function setUp() public override {
        super.setUp();
        deployExecutorAt(
            "DodoAmmV2Executor.sol:DodoAmmV2Executor",
            abi.encode(DODO_FACTORY, DODO_INIT_CODE_HASH),
            DODO_EXECUTOR
        );
    }

    function getChain() public pure override returns (string memory) {
        return "base";
    }

    function getForkBlock() public pure override returns (uint256) {
        return DODO_FORK_BLOCK;
    }

    /// @dev Runs the Rust calldata `name` for BOB, selling `amountIn` of `tokenIn`, and checks
    ///      BOB received `expected` and the router holds nothing.
    function _runRoute(
        string memory name,
        address tokenIn,
        address tokenOut,
        uint256 amountIn,
        uint256 expected
    ) internal {
        deal(tokenIn, BOB, amountIn);
        uint256 before = IERC20(tokenOut).balanceOf(BOB);
        vm.startPrank(BOB);
        IERC20(tokenIn).approve(tychoRouterAddr, amountIn);
        (bool success, bytes memory result) =
            tychoRouterAddr.call(loadCallDataFromFile(name));
        vm.stopPrank();
        assertTrue(success, "Rust-encoded DODO AMM V2 route failed");
        assertEq(abi.decode(result, (uint256)), expected);
        assertEq(IERC20(tokenOut).balanceOf(BOB) - before, expected);
        assertEq(IERC20(tokenIn).balanceOf(BOB), 0);
        assertEq(IERC20(tokenIn).balanceOf(tychoRouterAddr), 0);
        assertEq(IERC20(tokenOut).balanceOf(tychoRouterAddr), 0);
    }

    function testSingleSwapZeroForOne() public {
        _runRoute(
            "test_single_encoding_strategy_dodo_amm_v2_zero_for_one",
            ZBTC,
            POLYMARKET,
            1e15,
            _quote(PAIR_FEE_5, ZBTC, 1e15, 5)
        );
    }

    function testSingleSwapOneForZero() public {
        _runRoute(
            "test_single_encoding_strategy_dodo_amm_v2_one_for_zero",
            POLYMARKET,
            ZBTC,
            1e22,
            _quote(PAIR_FEE_5, POLYMARKET, 1e22, 5)
        );
    }

    function testSingleSwapFee1() public {
        _runRoute(
            "test_single_encoding_strategy_dodo_amm_v2_fee_1",
            ZBTC,
            POLYMARKET,
            1e15,
            _quote(PAIR_FEE_1, ZBTC, 1e15, 1)
        );
    }

    function testSingleSwapFee100() public {
        _runRoute(
            "test_single_encoding_strategy_dodo_amm_v2_fee_100",
            POLYMARKET,
            ZBTC,
            1e22,
            _quote(PAIR_FEE_100, POLYMARKET, 1e22, 100)
        );
    }

    /// @dev The second hop is funded only by the first: the first pair pays the second pair
    ///      directly (fundsExpectedAddress), which then counts it as input.
    function testSequentialSwap() public {
        uint256 hop1 = _quote(PAIR_WETH_ZBTC_FEE_30, BASE_WETH, 1e15, 30);
        // The second pair's reserves are unchanged by the first hop.
        uint256 expected = _quote(PAIR_FEE_5, ZBTC, hop1, 5);
        _runRoute(
            "test_sequential_encoding_strategy_dodo_amm_v2",
            BASE_WETH,
            POLYMARKET,
            1e15,
            expected
        );
        assertEq(IERC20(ZBTC).balanceOf(tychoRouterAddr), 0);
    }

    /// @dev 40% (0.4 * 0xffffff, rounded, of the input) to the fee 5 pair, the rest to the fee 1
    ///      pair.
    function testSplitSwap() public {
        uint256 amountIn = 1e15;
        uint256 first = (amountIn * 6710886) / 0xffffff;
        uint256 expected = _quote(PAIR_FEE_5, ZBTC, first, 5)
            + _quote(PAIR_FEE_1, ZBTC, amountIn - first, 1);
        _runRoute(
            "test_split_encoding_strategy_dodo_amm_v2",
            ZBTC,
            POLYMARKET,
            amountIn,
            expected
        );
    }

    /// @dev A client fee makes the router the pair's receiver: the router keeps 1% of the
    ///      output, rounded down, as the client's vault credit and sends the rest to BOB.
    function testSingleSwapWithClientFee() public {
        uint256 amountIn = 1e15;
        uint256 expected = _quote(PAIR_FEE_5, ZBTC, amountIn, 5);
        uint256 clientFeeAmount = expected / 100;
        bytes memory swapData = encodeSingleSwap(
            DODO_EXECUTOR,
            abi.encodePacked(PAIR_FEE_5, ZBTC, POLYMARKET, uint16(5))
        );
        ClientFeeParams memory clientFee = makeClientFeeParams(
            1_000_000, // 1%
            0,
            amountIn,
            ZBTC,
            POLYMARKET,
            expected,
            1,
            BOB,
            swapData,
            tychoRouterAddr,
            CLIENT_FEE_RECEIVER_PK
        );
        deal(ZBTC, ALICE, amountIn);
        vm.startPrank(ALICE);
        IERC20(ZBTC).approve(tychoRouterAddr, amountIn);
        uint256 amountOut = tychoRouter.singleSwap(
            amountIn, ZBTC, POLYMARKET, expected, 1, BOB, clientFee, swapData
        );
        vm.stopPrank();

        assertEq(amountOut, expected - clientFeeAmount);
        assertEq(IERC20(POLYMARKET).balanceOf(BOB), amountOut);
        assertEq(
            tychoRouter.balanceOf(
                clientFeeReceiver, uint256(uint160(POLYMARKET))
            ),
            clientFeeAmount
        );
        assertEq(IERC20(POLYMARKET).balanceOf(tychoRouterAddr), clientFeeAmount);
        assertEq(IERC20(ZBTC).balanceOf(tychoRouterAddr), 0);
    }

    /// @dev A minAmountOut one above what the pair pays reverts the route.
    function testMinAmountOutBinds() public {
        uint256 amountIn = 1e15;
        uint256 expected = _quote(PAIR_FEE_5, ZBTC, amountIn, 5);
        deal(ZBTC, ALICE, amountIn);
        vm.startPrank(ALICE);
        IERC20(ZBTC).approve(tychoRouterAddr, amountIn);
        bytes memory swap = encodeSingleSwap(
            DODO_EXECUTOR,
            abi.encodePacked(PAIR_FEE_5, ZBTC, POLYMARKET, uint16(5))
        );
        vm.expectRevert(
            abi.encodeWithSelector(
                TychoRouter__NegativeSlippage.selector, expected, expected + 1
            )
        );
        tychoRouter.singleSwap(
            amountIn,
            ZBTC,
            POLYMARKET,
            expected + 1,
            expected + 1,
            ALICE,
            noClientFee(),
            swap
        );
        vm.stopPrank();
    }

    /// @dev Through the router, a wrong fee and a pool from another factory revert.
    function testInvalidTargetRevertsThroughRouter() public {
        uint256 amountIn = 1e15;
        deal(ZBTC, ALICE, amountIn);
        deal(BASE_WETH, ALICE, amountIn);
        vm.startPrank(ALICE);
        IERC20(ZBTC).approve(tychoRouterAddr, amountIn);
        IERC20(BASE_WETH).approve(tychoRouterAddr, amountIn);

        vm.expectRevert(DodoAmmV2Executor__InvalidTarget.selector);
        tychoRouter.singleSwap(
            amountIn,
            ZBTC,
            POLYMARKET,
            1,
            1,
            ALICE,
            noClientFee(),
            encodeSingleSwap(
                DODO_EXECUTOR,
                abi.encodePacked(PAIR_FEE_5, ZBTC, POLYMARKET, uint16(4))
            )
        );

        vm.expectRevert(DodoAmmV2Executor__InvalidTarget.selector);
        tychoRouter.singleSwap(
            amountIn,
            BASE_WETH,
            BASE_USDC,
            1,
            1,
            ALICE,
            noClientFee(),
            encodeSingleSwap(
                DODO_EXECUTOR,
                abi.encodePacked(
                    UNISWAP_V2_WETH_USDC, BASE_WETH, BASE_USDC, uint16(30)
                )
            )
        );
        vm.stopPrank();
    }
}

/// @dev The executor on the other chains DODO AMM V2 is deployed on, built with the constructor
///      arguments `config/executor_deployments.json` deploys it with on that chain: one real pair
///      per chain, on a fork where it holds reserves, swapped in both directions at the formula,
///      and refused with any other fee.
contract DodoAmmV2OtherChainsTest is Test, DodoAmmV2Base {
    // Ethereum's USDT returns nothing from `transfer`.
    using SafeERC20 for IERC20;

    address constant RECEIVER = address(0xB0B);
    string constant DEPLOYMENTS = "../config/executor_deployments.json";

    /// @dev A pair, its fee, its two tokens and an input of each that the test sells.
    struct ChainPair {
        string chain;
        uint256 forkBlock;
        address pair;
        uint16 fee;
        address token0;
        address token1;
        uint256 amountIn0;
        uint256 amountIn1;
    }

    DodoAmmV2ExecutorExposed executor;

    /// @dev Forks `p.chain` at `p.forkBlock` and deploys the executor with that chain's
    ///      `dodo_amm_v2` constructor arguments, then checks them against the factory: its
    ///      registry returns the pair for the tokens and fee, and so does the executor's CREATE2.
    function _deployOn(ChainPair memory p) internal {
        vm.createSelectFork(vm.rpcUrl(p.chain), p.forkBlock);
        string memory deployments = vm.readFile(DEPLOYMENTS);
        string memory key = string.concat("$['", p.chain, "']['dodo_amm_v2']");
        assertEq(
            vm.parseJsonString(deployments, string.concat(key, ".contract")),
            "DodoAmmV2Executor"
        );
        address factory =
            vm.parseJsonAddress(deployments, string.concat(key, ".args[0]"));
        bytes32 initCodeHash =
            vm.parseJsonBytes32(deployments, string.concat(key, ".args[1]"));
        assertEq(initCodeHash, DODO_INIT_CODE_HASH);
        executor = new DodoAmmV2ExecutorExposed(factory, initCodeHash);

        assertEq(
            IDodoAmmV2Factory(factory).getPair(p.token0, p.token1, p.fee),
            p.pair
        );
        assertEq(executor.pairFor(p.token0, p.token1, p.fee), p.pair);
        assertEq(IDodoAmmV2Pair(p.pair).feeRate(), p.fee);
        assertEq(IUniswapV2Pair(p.pair).token0(), p.token0);
        assertEq(IUniswapV2Pair(p.pair).token1(), p.token1);
    }

    /// @dev Sends `amountIn` to the pair as the router would, swaps through the executor and
    ///      checks the receiver got the formula's output at the pair's fee, an amount where one
    ///      bps more or less floors to a different output.
    function _swapAndCheck(
        ChainPair memory p,
        address tokenIn,
        address tokenOut,
        uint256 amountIn
    ) internal {
        uint256 expected = _quote(p.pair, tokenIn, amountIn, p.fee);
        assertGt(expected, 0);
        assertNotEq(expected, _quote(p.pair, tokenIn, amountIn, p.fee + 1));
        assertNotEq(expected, _quote(p.pair, tokenIn, amountIn, p.fee - 1));

        deal(tokenIn, address(this), amountIn);
        IERC20(tokenIn).safeTransfer(p.pair, amountIn);
        uint256 before = IERC20(tokenOut).balanceOf(RECEIVER);
        executor.swap(
            amountIn,
            abi.encodePacked(p.pair, tokenIn, tokenOut, p.fee),
            RECEIVER
        );
        assertEq(IERC20(tokenOut).balanceOf(RECEIVER) - before, expected);
    }

    /// @dev Both directions at the formula, then the fees 0, the pair's fee minus and plus one, and
    ///      10001 (above the factory's bound) are refused before the pair is called.
    function _checkChain(ChainPair memory p) internal {
        _deployOn(p);
        _swapAndCheck(p, p.token0, p.token1, p.amountIn0);
        _swapAndCheck(p, p.token1, p.token0, p.amountIn1);

        uint16[4] memory wrongFees = [uint16(0), p.fee - 1, p.fee + 1, 10001];
        for (uint256 i; i < wrongFees.length; ++i) {
            vm.expectRevert(DodoAmmV2Executor__InvalidTarget.selector);
            executor.swap(
                p.amountIn0,
                abi.encodePacked(p.pair, p.token0, p.token1, wrongFees[i]),
                RECEIVER
            );
        }
    }

    /// @dev DODO/USDT, fee 30, at the stop block of the ethereum `test_dodo_usdt` range.
    function testEthereumDodoUsdtFee30() public {
        _checkChain(
            ChainPair({
                chain: "ethereum",
                forkBlock: 22_948_000,
                pair: 0xB5B61Dadc56539B162b4f1a5E89D454282ab934d,
                fee: 30,
                token0: 0x43Dfc4159D86F3A37A5A4B3D4580b888ad7d4DDd,
                token1: 0xdAC17F958D2ee523a2206206994597C13D831ec7,
                amountIn0: 1000e18,
                amountIn1: 100e6
            })
        );
    }

    /// @dev UXLINK/WETH, fee 1000 (the indexer's largest), at the stop block of the arbitrum
    ///      range.
    function testArbitrumUxlinkWethFee1000() public {
        _checkChain(
            ChainPair({
                chain: "arbitrum",
                forkBlock: 382_081_000,
                pair: 0x83f838015B6760efBb95c93e00cb4C9f5b0663FC,
                fee: 1000,
                token0: 0x1A6B3A62391ECcaaa992ade44cd4AFe6bEC8CfF1,
                token1: 0x82aF49447D8a07e3bd95BD0d56f35241523fBab1,
                amountIn0: 1e25,
                amountIn1: 1e15
            })
        );
    }

    /// @dev BINA/NPW, fee 500, at the stop block of the bsc `test_bina_npw_fee500` range.
    function testBscBinaNpwFee500() public {
        _checkChain(
            ChainPair({
                chain: "bsc",
                forkBlock: 63_847_267,
                pair: 0x87726702af1aBac2bB6e2a6C13000586FDba9aC7,
                fee: 500,
                token0: 0x0c5429E9dd1362bfb55c31c01B7f0f38f5f64444,
                token1: 0xf160A74B5F38DF9B9f33aBf982D5Ca0e33024444,
                amountIn0: 10e18,
                amountIn1: 100e18
            })
        );
    }

    /// @dev KVL/KIVOT, fee 30, at the stop block of the polygon `test_kivot_fee30` range.
    function testPolygonKvlKivotFee30() public {
        _checkChain(
            ChainPair({
                chain: "polygon",
                forkBlock: 82_521_395,
                pair: 0x4B51877f0e3AA2f9EB20F3ebFF1117E2ACc5b2C2,
                fee: 30,
                token0: 0xa7C33E20c03E811363d42f659cc9B42a30245736,
                token1: 0xCE31C9ff421187da7A74B1aFa52ECFC2950b585A,
                amountIn0: 1e18,
                amountIn1: 1e18
            })
        );
    }
}
