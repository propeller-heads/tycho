pragma solidity ^0.8.26;

import {IERC20} from "@openzeppelin/contracts/token/ERC20/IERC20.sol";
import {Constants} from "../Constants.sol";
import {TestUtils} from "../TestUtils.sol";
import {TychoRouterTestSetup} from "../TychoRouterTestSetup.sol";
import {
    ClientFeeParams,
    TychoRouter__NegativeSlippage
} from "@src/TychoRouterV3.sol";
import {TransferManager} from "@src/TransferManager.sol";
import {
    SparkPsm3Executor,
    SparkPsm3Executor__InvalidAsset,
    SparkPsm3Executor__InvalidDataLength,
    SparkPsm3Executor__SameAsset
} from "@src/executors/SparkPsm3Executor.sol";

interface IPSM3Preview {
    function previewSwapExactIn(
        address assetIn,
        address assetOut,
        uint256 amountIn
    ) external view returns (uint256);
    function pocket() external view returns (address);
}

/// The PSM3 deployments and their tokens, and the blocks the tests fork at: the pinned blocks of
/// the integration's research, where both PSMs hold inventory of every token and `pocket()` is
/// the PSM itself.
abstract contract SparkPsm3Deployments {
    address internal constant BASE_PSM =
        0x1601843c5E9bC251A3272907010AFa41Fa18347E;
    address internal constant BASE_PSM_USDC =
        0x833589fCD6eDb6E08f4c7C32D4f71b54bdA02913;
    address internal constant BASE_PSM_USDS =
        0x820C137fa70C8691f0e44Dc420a5e53c168921Dc;
    address internal constant BASE_PSM_SUSDS =
        0x5875eEE11Cf8398102FdAd704C9E96607675467a;
    uint256 internal constant BASE_FORK_BLOCK = 62_711_900;

    address internal constant ARBITRUM_PSM =
        0x2B05F8e1cACC6974fD79A673a341Fe1f58d27266;
    address internal constant ARBITRUM_PSM_USDC =
        0xaf88d065e77c8cC2239327C5EDb3A432268e5831;
    address internal constant ARBITRUM_PSM_USDS =
        0x6491c05A82219b8D1479057361ff1654749b876b;
    address internal constant ARBITRUM_PSM_SUSDS =
        0xdDb46999F8891663a8F2828d25298f70416d7610;
    uint256 internal constant ARBITRUM_FORK_BLOCK = 527_845_000;

    /// @dev Where the router tests place the executor: derived from its name, so the deployments
    ///      the shared setup adds do not move it, and the Rust-encoded calldata
    ///      (config/test_executor_addresses.json) keeps addressing it.
    address internal constant SPARK_PSM3_EXECUTOR =
        address(uint160(uint256(keccak256("tycho.test.SparkPsm3Executor"))));

    function _data(
        SparkPsm3Executor.Asset assetIn,
        SparkPsm3Executor.Asset assetOut
    ) internal pure returns (bytes memory) {
        return abi.encodePacked(uint8(assetIn), uint8(assetOut));
    }
}

contract SparkPsm3ExecutorExposed is SparkPsm3Executor {
    constructor(address psm_) SparkPsm3Executor(psm_) {}

    function decodeData(bytes calldata data)
        external
        pure
        returns (Asset assetIn, Asset assetOut)
    {
        return _decodeData(data);
    }
}

/// Executor-level tests against a real PSM: the executor is called directly, holding the input
/// and its approval the way the router would after its `ProtocolWillDebit` transfer.
abstract contract SparkPsm3ExecutorTestBase is
    Constants,
    TestUtils,
    SparkPsm3Deployments
{
    SparkPsm3ExecutorExposed internal executor;
    address internal psm;
    address[3] internal tokens;

    function _fork() internal virtual;

    function setUp() public {
        _fork();
        executor = new SparkPsm3ExecutorExposed(psm);
        assertEq(IPSM3Preview(psm).pocket(), psm);
    }

    /// @dev Swaps `amountIn` of `tokens[assetIn]` through the executor and checks the receiver
    ///      gets exactly the PSM's own quote and the executor keeps nothing.
    function _swap(
        SparkPsm3Executor.Asset assetIn,
        SparkPsm3Executor.Asset assetOut,
        uint256 amountIn
    ) internal returns (uint256 received) {
        address tokenIn = tokens[uint8(assetIn)];
        address tokenOut = tokens[uint8(assetOut)];
        uint256 expected =
            IPSM3Preview(psm).previewSwapExactIn(tokenIn, tokenOut, amountIn);
        deal(tokenIn, address(executor), amountIn);
        vm.prank(address(executor));
        IERC20(tokenIn).approve(psm, amountIn);

        uint256 before = IERC20(tokenOut).balanceOf(BOB);
        executor.swap(amountIn, _data(assetIn, assetOut), BOB);
        received = IERC20(tokenOut).balanceOf(BOB) - before;

        assertEq(received, expected);
        assertEq(IERC20(tokenIn).balanceOf(address(executor)), 0);
        assertEq(IERC20(tokenOut).balanceOf(address(executor)), 0);
    }

    function testConstructorReadsThePsmTokens() public view {
        for (uint8 i; i < 3; ++i) {
            SparkPsm3Executor.Asset assetIn = SparkPsm3Executor.Asset(i);
            SparkPsm3Executor.Asset assetOut =
                SparkPsm3Executor.Asset((i + 1) % 3);
            (,, address tokenIn, address tokenOut,) =
                executor.getTransferData(_data(assetIn, assetOut));
            assertEq(tokenIn, tokens[i]);
            assertEq(tokenOut, tokens[(i + 1) % 3]);
        }
    }

    function testGetTransferDataEveryDirection() public view {
        for (uint8 i; i < 3; ++i) {
            for (uint8 j; j < 3; ++j) {
                if (i == j) continue;
                (
                    TransferManager.TransferType transferType,
                    address receiver,
                    address tokenIn,
                    address tokenOut,
                    bool outputToRouter
                ) = executor.getTransferData(
                    _data(
                        SparkPsm3Executor.Asset(i), SparkPsm3Executor.Asset(j)
                    )
                );
                assertEq(
                    uint8(transferType),
                    uint8(TransferManager.TransferType.ProtocolWillDebit)
                );
                assertEq(receiver, psm);
                assertEq(tokenIn, tokens[i]);
                assertEq(tokenOut, tokens[j]);
                assertFalse(outputToRouter);
            }
        }
    }

    function testFundsExpectedAddressIsTheCaller() public view {
        assertEq(
            executor.fundsExpectedAddress(
                _data(
                    SparkPsm3Executor.Asset.Usdc, SparkPsm3Executor.Asset.Susds
                )
            ),
            address(this)
        );
    }

    function testUsdcToUsds() public {
        _swap(
            SparkPsm3Executor.Asset.Usdc, SparkPsm3Executor.Asset.Usds, 1000e6
        );
    }

    function testUsdcToSusds() public {
        _swap(
            SparkPsm3Executor.Asset.Usdc, SparkPsm3Executor.Asset.Susds, 1000e6
        );
    }

    function testUsdsToUsdc() public {
        _swap(
            SparkPsm3Executor.Asset.Usds, SparkPsm3Executor.Asset.Usdc, 1000e18
        );
    }

    function testUsdsToSusds() public {
        _swap(
            SparkPsm3Executor.Asset.Usds, SparkPsm3Executor.Asset.Susds, 1000e18
        );
    }

    function testSusdsToUsdc() public {
        _swap(
            SparkPsm3Executor.Asset.Susds, SparkPsm3Executor.Asset.Usdc, 1000e18
        );
    }

    function testSusdsToUsds() public {
        _swap(
            SparkPsm3Executor.Asset.Susds, SparkPsm3Executor.Asset.Usds, 1000e18
        );
    }

    /// @dev The PSM pays from its own inventory, so one unit past the custodian's balance of the
    ///      token out reverts the swap.
    function testSwapPastTheInventoryReverts() public {
        uint256 inventory = IERC20(tokens[0]).balanceOf(psm);
        uint256 amountIn = (inventory + 1) * 1e12;
        deal(tokens[1], address(executor), amountIn);
        vm.prank(address(executor));
        IERC20(tokens[1]).approve(psm, amountIn);
        vm.expectRevert(bytes("SafeERC20/transfer-failed"));
        executor.swap(
            amountIn,
            _data(SparkPsm3Executor.Asset.Usds, SparkPsm3Executor.Asset.Usdc),
            BOB
        );
    }
}

contract SparkPsm3ExecutorBaseTest is SparkPsm3ExecutorTestBase {
    function _fork() internal override {
        vm.createSelectFork(vm.rpcUrl("base"), BASE_FORK_BLOCK);
        psm = BASE_PSM;
        tokens = [BASE_PSM_USDC, BASE_PSM_USDS, BASE_PSM_SUSDS];
    }

    /// @dev The asset ordinals are the wire format the Rust encoder writes.
    function testAssetOrdinals() public pure {
        assertEq(uint8(SparkPsm3Executor.Asset.Usdc), 0);
        assertEq(uint8(SparkPsm3Executor.Asset.Usds), 1);
        assertEq(uint8(SparkPsm3Executor.Asset.Susds), 2);
    }

    function testDecodeData() public view {
        (SparkPsm3Executor.Asset assetIn, SparkPsm3Executor.Asset assetOut) = executor.decodeData(
            _data(SparkPsm3Executor.Asset.Susds, SparkPsm3Executor.Asset.Usdc)
        );
        assertEq(uint8(assetIn), uint8(SparkPsm3Executor.Asset.Susds));
        assertEq(uint8(assetOut), uint8(SparkPsm3Executor.Asset.Usdc));
    }

    function testDecodeDataInvalidLength() public {
        vm.expectRevert(SparkPsm3Executor__InvalidDataLength.selector);
        executor.decodeData(hex"00");
        vm.expectRevert(SparkPsm3Executor__InvalidDataLength.selector);
        executor.decodeData(hex"000102");
    }

    function testDecodeDataInvalidAsset() public {
        vm.expectRevert(SparkPsm3Executor__InvalidAsset.selector);
        executor.decodeData(hex"0300");
        vm.expectRevert(SparkPsm3Executor__InvalidAsset.selector);
        executor.decodeData(hex"00ff");
    }

    function testDecodeDataSameAsset() public {
        vm.expectRevert(SparkPsm3Executor__SameAsset.selector);
        executor.decodeData(hex"0202");
    }

    function testGetTransferDataRejectsInvalidData() public {
        vm.expectRevert(SparkPsm3Executor__SameAsset.selector);
        executor.getTransferData(hex"0101");
        vm.expectRevert(SparkPsm3Executor__InvalidAsset.selector);
        executor.getTransferData(hex"0003");
    }

    /// @dev Cross-language check: decodes the exact bytes the Rust encoder wrote for each
    ///      direction.
    function testDecodeRustEncodedData() public view {
        string[6] memory names = [
            "spark_psm3_usdc_to_usds",
            "spark_psm3_usdc_to_susds",
            "spark_psm3_usds_to_usdc",
            "spark_psm3_usds_to_susds",
            "spark_psm3_susds_to_usdc",
            "spark_psm3_susds_to_usds"
        ];
        uint8[2][6] memory expected =
            [[0, 1], [0, 2], [1, 0], [1, 2], [2, 0], [2, 1]];
        for (uint256 k; k < names.length; ++k) {
            (
                SparkPsm3Executor.Asset assetIn,
                SparkPsm3Executor.Asset assetOut
            ) = executor.decodeData(loadCallDataFromFile(names[k]));
            assertEq(uint8(assetIn), expected[k][0]);
            assertEq(uint8(assetOut), expected[k][1]);
        }
    }
}

contract SparkPsm3ExecutorArbitrumTest is SparkPsm3ExecutorTestBase {
    function _fork() internal override {
        vm.createSelectFork(vm.rpcUrl("arbitrum"), ARBITRUM_FORK_BLOCK);
        psm = ARBITRUM_PSM;
        tokens = [ARBITRUM_PSM_USDC, ARBITRUM_PSM_USDS, ARBITRUM_PSM_SUSDS];
    }
}

/// Router tests on Base: the router approves the PSM for each hop's input, the PSM pulls it and
/// pays the receiver, and the router revokes what the PSM did not pull.
contract TychoRouterForSparkPsm3BaseTest is
    TychoRouterTestSetup,
    SparkPsm3Deployments
{
    function getChain() public pure override returns (string memory) {
        return "base";
    }

    function getForkBlock() public pure override returns (uint256) {
        return BASE_FORK_BLOCK;
    }

    function setUp() public override {
        super.setUp();
        deployExecutorAt(
            "SparkPsm3Executor.sol:SparkPsm3Executor",
            abi.encode(BASE_PSM),
            SPARK_PSM3_EXECUTOR
        );
    }

    function _preview(address tokenIn, address tokenOut, uint256 amountIn)
        internal
        view
        returns (uint256)
    {
        return
            IPSM3Preview(BASE_PSM)
                .previewSwapExactIn(tokenIn, tokenOut, amountIn);
    }

    function _assertNothingAtTheRouter() internal view {
        address[3] memory tokens =
            [BASE_PSM_USDC, BASE_PSM_USDS, BASE_PSM_SUSDS];
        for (uint256 i; i < 3; ++i) {
            assertEq(IERC20(tokens[i]).balanceOf(tychoRouterAddr), 0);
            assertEq(IERC20(tokens[i]).allowance(tychoRouterAddr, BASE_PSM), 0);
        }
    }

    function _fundBob(address token, uint256 amount) internal {
        deal(token, BOB, amount);
        vm.prank(BOB);
        IERC20(token).approve(tychoRouterAddr, amount);
    }

    function testSingleSwapRustCalldata() public {
        // 1000 USDC -> sUSDS
        uint256 amountIn = 1000e6;
        uint256 expected = _preview(BASE_PSM_USDC, BASE_PSM_SUSDS, amountIn);
        assertEq(expected, 894670955000000000000);
        _fundBob(BASE_PSM_USDC, amountIn);

        vm.prank(BOB);
        (bool success, bytes memory result) = tychoRouterAddr.call(
            loadCallDataFromFile(
                "test_single_encoding_strategy_spark_psm3_base"
            )
        );

        assertTrue(success, "Rust-encoded Spark PSM3 swap failed");
        assertEq(abi.decode(result, (uint256)), expected);
        assertEq(IERC20(BASE_PSM_SUSDS).balanceOf(BOB), expected);
        assertEq(IERC20(BASE_PSM_USDC).balanceOf(BOB), 0);
        _assertNothingAtTheRouter();
    }

    /// @dev The second hop is funded only by the first hop's sUSDS, which the PSM paid to the
    ///      router: the router approves the PSM for exactly that amount.
    function testSequentialSwapRustCalldata() public {
        // 1000 USDS -> sUSDS -> USDC
        uint256 amountIn = 1000e18;
        uint256 susds = _preview(BASE_PSM_USDS, BASE_PSM_SUSDS, amountIn);
        uint256 expected = _preview(BASE_PSM_SUSDS, BASE_PSM_USDC, susds);
        // Each hop rounds down: 1000 USDS come back as 1 unit short of 1000 USDC.
        assertEq(expected, 999999999);
        _fundBob(BASE_PSM_USDS, amountIn);

        vm.prank(BOB);
        (bool success, bytes memory result) = tychoRouterAddr.call(
            loadCallDataFromFile("test_sequential_encoding_strategy_spark_psm3")
        );

        assertTrue(success, "Rust-encoded Spark PSM3 route failed");
        assertEq(abi.decode(result, (uint256)), expected);
        assertEq(IERC20(BASE_PSM_USDC).balanceOf(BOB), expected);
        _assertNothingAtTheRouter();
    }

    /// @dev 60% of the USDC goes straight to sUSDS; the rest becomes USDS first and then sUSDS,
    ///      a hop funded by a fraction-sized output held at the router.
    function testSplitSwap() public {
        uint256 amountIn = 1000e6;
        uint256 direct = (amountIn * ((0xffffff * 60) / 100)) / 0xffffff;
        uint256 viaUsds = _preview(
            BASE_PSM_USDS,
            BASE_PSM_SUSDS,
            _preview(BASE_PSM_USDC, BASE_PSM_USDS, amountIn - direct)
        );
        uint256 expected =
            _preview(BASE_PSM_USDC, BASE_PSM_SUSDS, direct) + viaUsds;

        bytes[] memory swaps = new bytes[](3);
        swaps[0] = encodeSplitSwap(
            0,
            2,
            (0xffffff * 60) / 100,
            SPARK_PSM3_EXECUTOR,
            _data(SparkPsm3Executor.Asset.Usdc, SparkPsm3Executor.Asset.Susds)
        );
        swaps[1] = encodeSplitSwap(
            0,
            1,
            0,
            SPARK_PSM3_EXECUTOR,
            _data(SparkPsm3Executor.Asset.Usdc, SparkPsm3Executor.Asset.Usds)
        );
        swaps[2] = encodeSplitSwap(
            1,
            2,
            0,
            SPARK_PSM3_EXECUTOR,
            _data(SparkPsm3Executor.Asset.Usds, SparkPsm3Executor.Asset.Susds)
        );
        _fundBob(BASE_PSM_USDC, amountIn);

        vm.prank(BOB);
        uint256 amountOut = tychoRouter.splitSwap(
            amountIn,
            BASE_PSM_USDC,
            BASE_PSM_SUSDS,
            expected,
            (expected * 99) / 100,
            3,
            BOB,
            noClientFee(),
            pleEncode(swaps)
        );

        assertEq(amountOut, expected);
        assertEq(IERC20(BASE_PSM_SUSDS).balanceOf(BOB), expected);
        _assertNothingAtTheRouter();
    }

    /// @dev A client fee makes the output land at the router, which pays the receiver the rest
    ///      and credits the fee to the client's vault balance.
    function testSingleSwapWithClientFee() public {
        uint256 amountIn = 1000e18;
        uint32 clientFeeBps = 1_000_000; // 1% in fee units
        uint256 total = _preview(BASE_PSM_SUSDS, BASE_PSM_USDC, amountIn);
        bytes memory swap = encodeSingleSwap(
            SPARK_PSM3_EXECUTOR,
            _data(SparkPsm3Executor.Asset.Susds, SparkPsm3Executor.Asset.Usdc)
        );
        ClientFeeParams memory clientFee = makeClientFeeParams(
            clientFeeBps,
            0,
            amountIn,
            BASE_PSM_SUSDS,
            BASE_PSM_USDC,
            total,
            (total * 98) / 100,
            BOB,
            swap,
            tychoRouterAddr,
            CLIENT_FEE_RECEIVER_PK
        );
        _fundBob(BASE_PSM_SUSDS, amountIn);

        vm.prank(BOB);
        uint256 amountOut = tychoRouter.singleSwap(
            amountIn,
            BASE_PSM_SUSDS,
            BASE_PSM_USDC,
            total,
            (total * 98) / 100,
            BOB,
            clientFee,
            swap
        );

        uint256 fee = (total * clientFeeBps) / 100_000_000;
        assertEq(amountOut, total - fee);
        assertEq(IERC20(BASE_PSM_USDC).balanceOf(BOB), total - fee);
        assertEq(
            tychoRouter.balanceOf(
                clientFeeReceiver, uint256(uint160(BASE_PSM_USDC))
            ),
            fee
        );
        // The fee stays at the router as the client's vault balance.
        assertEq(IERC20(BASE_PSM_USDC).balanceOf(tychoRouterAddr), fee);
        assertEq(IERC20(BASE_PSM_SUSDS).allowance(tychoRouterAddr, BASE_PSM), 0);
    }

    /// @dev The executor passes the PSM a zero minimum, so the route's minimum output is the
    ///      price check: one unit above what the PSM pays reverts the swap.
    function testRouteMinAmountOutBinds() public {
        uint256 amountIn = 1000e6;
        uint256 expected = _preview(BASE_PSM_USDC, BASE_PSM_USDS, amountIn);
        bytes memory swap = encodeSingleSwap(
            SPARK_PSM3_EXECUTOR,
            _data(SparkPsm3Executor.Asset.Usdc, SparkPsm3Executor.Asset.Usds)
        );
        _fundBob(BASE_PSM_USDC, amountIn);

        vm.prank(BOB);
        vm.expectRevert(
            abi.encodeWithSelector(
                TychoRouter__NegativeSlippage.selector, expected, expected + 1
            )
        );
        tychoRouter.singleSwap(
            amountIn,
            BASE_PSM_USDC,
            BASE_PSM_USDS,
            expected + 1,
            expected + 1,
            BOB,
            noClientFee(),
            swap
        );
    }
}

contract TychoRouterForSparkPsm3ArbitrumTest is
    TychoRouterTestSetup,
    SparkPsm3Deployments
{
    function getChain() public pure override returns (string memory) {
        return "arbitrum";
    }

    function getForkBlock() public pure override returns (uint256) {
        return ARBITRUM_FORK_BLOCK;
    }

    function setUp() public override {
        super.setUp();
        deployExecutorAt(
            "SparkPsm3Executor.sol:SparkPsm3Executor",
            abi.encode(ARBITRUM_PSM),
            SPARK_PSM3_EXECUTOR
        );
    }

    function testSingleSwapRustCalldata() public {
        // 1000 sUSDS -> USDC
        uint256 amountIn = 1000e18;
        uint256 expected = IPSM3Preview(ARBITRUM_PSM)
            .previewSwapExactIn(ARBITRUM_PSM_SUSDS, ARBITRUM_PSM_USDC, amountIn);
        assertEq(expected, 1117729302);
        deal(ARBITRUM_PSM_SUSDS, BOB, amountIn);
        vm.startPrank(BOB);
        IERC20(ARBITRUM_PSM_SUSDS).approve(tychoRouterAddr, amountIn);
        (bool success, bytes memory result) = tychoRouterAddr.call(
            loadCallDataFromFile(
                "test_single_encoding_strategy_spark_psm3_arbitrum"
            )
        );
        vm.stopPrank();

        assertTrue(success, "Rust-encoded Spark PSM3 swap failed");
        assertEq(abi.decode(result, (uint256)), expected);
        assertEq(IERC20(ARBITRUM_PSM_USDC).balanceOf(BOB), expected);
        assertEq(IERC20(ARBITRUM_PSM_SUSDS).balanceOf(tychoRouterAddr), 0);
        assertEq(IERC20(ARBITRUM_PSM_USDC).balanceOf(tychoRouterAddr), 0);
        assertEq(
            IERC20(ARBITRUM_PSM_SUSDS).allowance(tychoRouterAddr, ARBITRUM_PSM),
            0
        );
    }
}
