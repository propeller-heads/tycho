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
    SparkPsm3Executor__InvalidDataLength
} from "@src/executors/SparkPsm3Executor.sol";

interface IPSM3Preview {
    function previewSwapExactIn(
        address assetIn,
        address assetOut,
        uint256 amountIn
    ) external view returns (uint256);
    function pocket() external view returns (address);
    function owner() external view returns (address);
    function setPocket(address newPocket) external;
}

/// The PSM3 deployments and their tokens, and the blocks the tests fork at, where both PSMs hold
/// inventory of every token and `pocket()` is the PSM itself.
abstract contract SparkPsm3Deployments is Constants {
    address internal constant BASE_PSM =
        0x1601843c5E9bC251A3272907010AFa41Fa18347E;
    address internal constant BASE_PSM_USDS =
        0x820C137fa70C8691f0e44Dc420a5e53c168921Dc;
    address internal constant BASE_PSM_SUSDS =
        0x5875eEE11Cf8398102FdAd704C9E96607675467a;
    uint256 internal constant BASE_FORK_BLOCK = 62_711_900;

    address internal constant ARBITRUM_PSM =
        0x2B05F8e1cACC6974fD79A673a341Fe1f58d27266;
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

    /// The external pocket the tests move the pocket to: an address with no code and, on either
    /// chain at the fork blocks, no USDC.
    address internal constant EXTERNAL_POCKET =
        0x00000000000000000000000000000000000fE7E1;

    /// The PSM of the test's chain and its `[USDC, USDS, sUSDS]`, indexed by `Asset`.
    address internal _psm;
    address[3] internal _tokens;

    function _selectBase() internal {
        _psm = BASE_PSM;
        _tokens = [BASE_USDC, BASE_PSM_USDS, BASE_PSM_SUSDS];
    }

    function _selectArbitrum() internal {
        _psm = ARBITRUM_PSM;
        _tokens = [ARBITRUM_USDC, ARBITRUM_PSM_USDS, ARBITRUM_PSM_SUSDS];
    }

    function _token(SparkPsm3Executor.Asset asset)
        internal
        view
        returns (address)
    {
        return _tokens[uint8(asset)];
    }

    function _preview(
        SparkPsm3Executor.Asset assetIn,
        SparkPsm3Executor.Asset assetOut,
        uint256 amountIn
    ) internal view returns (uint256) {
        return IPSM3Preview(_psm)
            .previewSwapExactIn(_token(assetIn), _token(assetOut), amountIn);
    }

    function _data(
        SparkPsm3Executor.Asset assetIn,
        SparkPsm3Executor.Asset assetOut
    ) internal pure returns (bytes memory) {
        return abi.encodePacked(uint8(assetIn), uint8(assetOut));
    }

    /// Moves the pocket to `pocket` as the PSM's owner does (`setPocket`, which moves the PSM's
    /// USDC there) and has it approve the PSM for `allowance`. The PSM then pays USDC with
    /// `transferFrom(pocket, receiver)`. Returns the pocket's USDC balance.
    function _moveThePocketTo(address pocket, uint256 allowance)
        internal
        returns (uint256 balance)
    {
        IPSM3Preview psm = IPSM3Preview(_psm);
        vm.prank(psm.owner());
        psm.setPocket(pocket);
        assertEq(psm.pocket(), pocket);
        vm.prank(pocket);
        IERC20(_token(SparkPsm3Executor.Asset.Usdc)).approve(_psm, allowance);
        balance = IERC20(_token(SparkPsm3Executor.Asset.Usdc)).balanceOf(pocket);
    }
}

/// Executor-level tests against a real PSM: the executor is called directly, holding the input
/// and its approval the way the router would after its `ProtocolWillDebit` transfer.
abstract contract SparkPsm3ExecutorTestBase is TestUtils, SparkPsm3Deployments {
    SparkPsm3Executor internal _executor;

    function _fork() internal virtual;

    function setUp() public {
        _fork();
        _executor = new SparkPsm3Executor(_psm);
        assertEq(IPSM3Preview(_psm).pocket(), _psm);
    }

    /// @dev Gives the executor `amountIn` of the token in and approves the PSM for it, as the
    ///      router does before it calls the executor.
    function _fundExecutor(SparkPsm3Executor.Asset assetIn, uint256 amountIn)
        internal
    {
        deal(_token(assetIn), address(_executor), amountIn);
        vm.prank(address(_executor));
        IERC20(_token(assetIn)).approve(_psm, amountIn);
    }

    /// @dev Swaps `amountIn` through the executor and checks the receiver gets exactly the PSM's
    ///      own quote, the PSM gets the whole input and the executor keeps nothing.
    function _swap(
        SparkPsm3Executor.Asset assetIn,
        SparkPsm3Executor.Asset assetOut,
        uint256 amountIn
    ) internal {
        address tokenIn = _token(assetIn);
        address tokenOut = _token(assetOut);
        uint256 expected = _preview(assetIn, assetOut, amountIn);
        _fundExecutor(assetIn, amountIn);
        uint256 outBefore = IERC20(tokenOut).balanceOf(BOB);
        uint256 psmInBefore = IERC20(tokenIn).balanceOf(_psm);

        _executor.swap(amountIn, _data(assetIn, assetOut), BOB);

        assertEq(IERC20(tokenOut).balanceOf(BOB) - outBefore, expected);
        assertEq(IERC20(tokenIn).balanceOf(_psm) - psmInBefore, amountIn);
        assertEq(IERC20(tokenIn).balanceOf(address(_executor)), 0);
        assertEq(IERC20(tokenOut).balanceOf(address(_executor)), 0);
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
                ) = _executor.getTransferData(
                    _data(
                        SparkPsm3Executor.Asset(i), SparkPsm3Executor.Asset(j)
                    )
                );
                assertEq(
                    uint8(transferType),
                    uint8(TransferManager.TransferType.ProtocolWillDebit)
                );
                assertEq(receiver, _psm);
                assertEq(tokenIn, _tokens[i]);
                assertEq(tokenOut, _tokens[j]);
                assertFalse(outputToRouter);
            }
        }
    }

    function testFundsExpectedAddressIsTheCaller() public view {
        assertEq(
            _executor.fundsExpectedAddress(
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

    /// @dev USDS below 1e12 wei is worth less than one USDC unit: the PSM pulls the whole input
    ///      and pays nothing, and the executor passes that on. The router's minAmountOut, which
    ///      may not be zero, is what rejects such a swap.
    function testUsdsDustToUsdcPaysZero() public {
        uint256 amountIn = 1e12 - 1;
        assertEq(
            _preview(
                SparkPsm3Executor.Asset.Usds,
                SparkPsm3Executor.Asset.Usdc,
                amountIn
            ),
            0
        );
        _swap(
            SparkPsm3Executor.Asset.Usds, SparkPsm3Executor.Asset.Usdc, amountIn
        );
    }

    function testZeroInputReverts() public {
        vm.expectRevert(bytes("PSM3/invalid-amountIn"));
        _executor.swap(
            0,
            _data(SparkPsm3Executor.Asset.Usdc, SparkPsm3Executor.Asset.Usds),
            BOB
        );
    }

    /// @dev The PSM pays from its own inventory, so one unit past the custodian's balance of the
    ///      token out reverts the swap.
    function testSwapPastTheInventoryReverts() public {
        uint256 inventory =
            IERC20(_token(SparkPsm3Executor.Asset.Usdc)).balanceOf(_psm);
        uint256 amountIn = (inventory + 1) * 1e12;
        _fundExecutor(SparkPsm3Executor.Asset.Usds, amountIn);
        vm.expectRevert(bytes("SafeERC20/transfer-failed"));
        _executor.swap(
            amountIn,
            _data(SparkPsm3Executor.Asset.Usds, SparkPsm3Executor.Asset.Usdc),
            BOB
        );
    }
}

contract SparkPsm3ExecutorBaseTest is SparkPsm3ExecutorTestBase {
    function _fork() internal override {
        vm.createSelectFork(vm.rpcUrl("base"), BASE_FORK_BLOCK);
        _selectBase();
    }

    function testInvalidDataLengthReverts() public {
        vm.expectRevert(SparkPsm3Executor__InvalidDataLength.selector);
        _executor.getTransferData(hex"00");
        vm.expectRevert(SparkPsm3Executor__InvalidDataLength.selector);
        _executor.getTransferData(hex"000102");
    }

    function testInvalidAssetReverts() public {
        vm.expectRevert(SparkPsm3Executor__InvalidAsset.selector);
        _executor.getTransferData(hex"0300");
        vm.expectRevert(SparkPsm3Executor__InvalidAsset.selector);
        _executor.getTransferData(hex"00ff");
    }

    /// @dev Cross-language check: the exact bytes the Rust encoder wrote for each direction name
    ///      the tokens of that direction.
    function testRustEncodedDataNamesItsTokens() public view {
        string[6] memory names = [
            "spark_psm3_usdc_to_usds",
            "spark_psm3_usdc_to_susds",
            "spark_psm3_usds_to_usdc",
            "spark_psm3_usds_to_susds",
            "spark_psm3_susds_to_usdc",
            "spark_psm3_susds_to_usds"
        ];
        address[2][6] memory expected = [
            [BASE_USDC, BASE_PSM_USDS],
            [BASE_USDC, BASE_PSM_SUSDS],
            [BASE_PSM_USDS, BASE_USDC],
            [BASE_PSM_USDS, BASE_PSM_SUSDS],
            [BASE_PSM_SUSDS, BASE_USDC],
            [BASE_PSM_SUSDS, BASE_PSM_USDS]
        ];
        for (uint256 k; k < names.length; ++k) {
            (,, address tokenIn, address tokenOut,) =
                _executor.getTransferData(loadCallDataFromFile(names[k]));
            assertEq(tokenIn, expected[k][0]);
            assertEq(tokenOut, expected[k][1]);
        }
    }
}

contract SparkPsm3ExecutorArbitrumTest is SparkPsm3ExecutorTestBase {
    function _fork() internal override {
        vm.createSelectFork(vm.rpcUrl("arbitrum"), ARBITRUM_FORK_BLOCK);
        _selectArbitrum();
    }
}

/// Router tests: the router approves the PSM for each hop's input, the PSM pulls it and pays the
/// receiver, and the router revokes what the PSM did not pull.
abstract contract SparkPsm3RouterTestBase is
    TychoRouterTestSetup,
    SparkPsm3Deployments
{
    function _select() internal virtual;

    function setUp() public override {
        _select();
        super.setUp();
        deployExecutorAt(
            "SparkPsm3Executor.sol:SparkPsm3Executor",
            abi.encode(_psm),
            SPARK_PSM3_EXECUTOR
        );
    }

    function _assertNothingAtTheRouter() internal view {
        for (uint256 i; i < 3; ++i) {
            assertEq(IERC20(_tokens[i]).balanceOf(tychoRouterAddr), 0);
            assertEq(IERC20(_tokens[i]).allowance(tychoRouterAddr, _psm), 0);
        }
    }

    function _fundBob(SparkPsm3Executor.Asset asset, uint256 amount) internal {
        deal(_token(asset), BOB, amount);
        vm.prank(BOB);
        IERC20(_token(asset)).approve(tychoRouterAddr, amount);
    }

    /// @dev Runs the Rust-encoded calldata `name` as BOB and checks BOB receives `expected` of
    ///      `assetOut`, spends all of `assetIn`, and nothing stays at the router.
    function _runRustCalldata(
        string memory name,
        SparkPsm3Executor.Asset assetIn,
        SparkPsm3Executor.Asset assetOut,
        uint256 amountIn,
        uint256 expected
    ) internal {
        _fundBob(assetIn, amountIn);

        vm.prank(BOB);
        (bool success, bytes memory result) =
            tychoRouterAddr.call(loadCallDataFromFile(name));

        assertTrue(success, "Rust-encoded Spark PSM3 route failed");
        assertEq(abi.decode(result, (uint256)), expected);
        assertEq(IERC20(_token(assetOut)).balanceOf(BOB), expected);
        assertEq(IERC20(_token(assetIn)).balanceOf(BOB), 0);
        _assertNothingAtTheRouter();
    }
}

contract TychoRouterForSparkPsm3BaseTest is SparkPsm3RouterTestBase {
    function getChain() public pure override returns (string memory) {
        return "base";
    }

    function getForkBlock() public pure override returns (uint256) {
        return BASE_FORK_BLOCK;
    }

    function _select() internal override {
        _selectBase();
    }

    function testSingleSwapRustCalldata() public {
        // 1000 USDC -> sUSDS
        uint256 amountIn = 1000e6;
        uint256 expected = _preview(
            SparkPsm3Executor.Asset.Usdc,
            SparkPsm3Executor.Asset.Susds,
            amountIn
        );
        assertEq(expected, 894670955000000000000);
        _runRustCalldata(
            "test_single_encoding_strategy_spark_psm3_base",
            SparkPsm3Executor.Asset.Usdc,
            SparkPsm3Executor.Asset.Susds,
            amountIn,
            expected
        );
    }

    /// @dev The second hop is funded only by the first hop's sUSDS, which the PSM paid to the
    ///      router: the router approves the PSM for exactly that amount.
    function testSequentialSwapRustCalldata() public {
        // 1000 USDS -> sUSDS -> USDC
        uint256 amountIn = 1000e18;
        uint256 susds = _preview(
            SparkPsm3Executor.Asset.Usds,
            SparkPsm3Executor.Asset.Susds,
            amountIn
        );
        uint256 expected = _preview(
            SparkPsm3Executor.Asset.Susds, SparkPsm3Executor.Asset.Usdc, susds
        );
        // Each hop rounds down: 1000 USDS come back as 1 unit short of 1000 USDC.
        assertEq(expected, 999999999);
        _runRustCalldata(
            "test_sequential_encoding_strategy_spark_psm3",
            SparkPsm3Executor.Asset.Usds,
            SparkPsm3Executor.Asset.Usdc,
            amountIn,
            expected
        );
    }

    /// @dev 60% of the USDC goes straight to sUSDS; the rest becomes USDS first and then sUSDS,
    ///      a hop funded by a fraction-sized output held at the router.
    function testSplitSwap() public {
        uint256 amountIn = 1000e6;
        uint256 direct = (amountIn * ((0xffffff * 60) / 100)) / 0xffffff;
        uint256 viaUsds = _preview(
            SparkPsm3Executor.Asset.Usds,
            SparkPsm3Executor.Asset.Susds,
            _preview(
                SparkPsm3Executor.Asset.Usdc,
                SparkPsm3Executor.Asset.Usds,
                amountIn - direct
            )
        );
        uint256 expected = _preview(
            SparkPsm3Executor.Asset.Usdc, SparkPsm3Executor.Asset.Susds, direct
        ) + viaUsds;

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
        _fundBob(SparkPsm3Executor.Asset.Usdc, amountIn);

        vm.prank(BOB);
        uint256 amountOut = tychoRouter.splitSwap(
            amountIn,
            BASE_USDC,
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
        uint256 total = _preview(
            SparkPsm3Executor.Asset.Susds,
            SparkPsm3Executor.Asset.Usdc,
            amountIn
        );
        bytes memory swap = encodeSingleSwap(
            SPARK_PSM3_EXECUTOR,
            _data(SparkPsm3Executor.Asset.Susds, SparkPsm3Executor.Asset.Usdc)
        );
        ClientFeeParams memory clientFee = makeClientFeeParams(
            clientFeeBps,
            0,
            amountIn,
            BASE_PSM_SUSDS,
            BASE_USDC,
            total,
            (total * 98) / 100,
            BOB,
            swap,
            tychoRouterAddr,
            CLIENT_FEE_RECEIVER_PK
        );
        _fundBob(SparkPsm3Executor.Asset.Susds, amountIn);

        vm.prank(BOB);
        uint256 amountOut = tychoRouter.singleSwap(
            amountIn,
            BASE_PSM_SUSDS,
            BASE_USDC,
            total,
            (total * 98) / 100,
            BOB,
            clientFee,
            swap
        );

        uint256 fee = (total * clientFeeBps) / 100_000_000;
        assertEq(amountOut, total - fee);
        assertEq(IERC20(BASE_USDC).balanceOf(BOB), total - fee);
        assertEq(
            tychoRouter.balanceOf(
                clientFeeReceiver, uint256(uint160(BASE_USDC))
            ),
            fee
        );
        // The fee stays at the router as the client's vault balance.
        assertEq(IERC20(BASE_USDC).balanceOf(tychoRouterAddr), fee);
        assertEq(IERC20(BASE_PSM_SUSDS).allowance(tychoRouterAddr, BASE_PSM), 0);
    }

    /// @dev The executor passes the PSM a zero minimum, so the route's minimum output is the
    ///      price check: one unit above what the PSM pays reverts the swap.
    function testRouteMinAmountOutBinds() public {
        uint256 amountIn = 1000e6;
        uint256 expected = _preview(
            SparkPsm3Executor.Asset.Usdc, SparkPsm3Executor.Asset.Usds, amountIn
        );
        bytes memory swap = encodeSingleSwap(
            SPARK_PSM3_EXECUTOR,
            _data(SparkPsm3Executor.Asset.Usdc, SparkPsm3Executor.Asset.Usds)
        );
        _fundBob(SparkPsm3Executor.Asset.Usdc, amountIn);

        vm.prank(BOB);
        vm.expectRevert(
            abi.encodeWithSelector(
                TychoRouter__NegativeSlippage.selector, expected, expected + 1
            )
        );
        tychoRouter.singleSwap(
            amountIn,
            BASE_USDC,
            BASE_PSM_USDS,
            expected + 1,
            expected + 1,
            BOB,
            noClientFee(),
            swap
        );
    }
}

contract TychoRouterForSparkPsm3ArbitrumTest is SparkPsm3RouterTestBase {
    function getChain() public pure override returns (string memory) {
        return "arbitrum";
    }

    function getForkBlock() public pure override returns (uint256) {
        return ARBITRUM_FORK_BLOCK;
    }

    function _select() internal override {
        _selectArbitrum();
    }

    function testSingleSwapRustCalldata() public {
        // 1000 sUSDS -> USDC
        uint256 amountIn = 1000e18;
        uint256 expected = _preview(
            SparkPsm3Executor.Asset.Susds,
            SparkPsm3Executor.Asset.Usdc,
            amountIn
        );
        assertEq(expected, 1117729302);
        _runRustCalldata(
            "test_single_encoding_strategy_spark_psm3_arbitrum",
            SparkPsm3Executor.Asset.Susds,
            SparkPsm3Executor.Asset.Usdc,
            amountIn,
            expected
        );
    }
}
