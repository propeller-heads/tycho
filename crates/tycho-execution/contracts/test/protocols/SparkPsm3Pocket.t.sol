pragma solidity ^0.8.26;

import {IERC20} from "@openzeppelin/contracts/token/ERC20/IERC20.sol";
import {TestUtils} from "../TestUtils.sol";
import {TychoRouterTestSetup} from "../TychoRouterTestSetup.sol";
import {SparkPsm3Executor} from "@src/executors/SparkPsm3Executor.sol";
import {IPSM3Preview, SparkPsm3Deployments} from "./SparkPsm3.t.sol";

/// The blocks the external-pocket tests fork at, which the `spark_psm3` state tests pin
/// (`BASE_PIN` and `ARB_PIN` in crates/tycho-simulation/src/evm/protocol/spark_psm3/state.rs).
abstract contract SparkPsm3PocketForks is SparkPsm3Deployments {
    uint256 internal constant BASE_POCKET_FORK_BLOCK = 62_720_000;
    uint256 internal constant ARBITRUM_POCKET_FORK_BLOCK = 527_850_000;
}

/// USDC paid out of an external pocket, through the executor. No PSM has moved its pocket on
/// chain, so each test moves it as the owner can (`setPocket`, which moves the PSM's USDC to the
/// pocket) and has the pocket approve the PSM. The PSM then pays USDC with
/// `transferFrom(pocket, receiver)`, which FiatToken bounds by both the pocket's balance and its
/// allowance to the PSM. Each test swaps 1000 tokens, the largest input that pays at most
/// min(balance, allowance) (`atBound`), and one unit more, which reverts.
///
/// The `spark_psm3` state's test `test_usdc_out_of_an_external_pocket_matches_the_fork_replay`
/// quotes the same states and asserts the same amounts; change both together.
abstract contract SparkPsm3PocketExecutorTestBase is
    TestUtils,
    SparkPsm3PocketForks
{
    SparkPsm3Executor internal _executor;
    /// The PSM's USDC at the fork block, which `setPocket` moves to the pocket.
    uint256 internal _pocketBalance;

    function _fork() internal virtual;

    function setUp() public {
        _fork();
        _executor = new SparkPsm3Executor(_psm);
        assertEq(IPSM3Preview(_psm).pocket(), _psm);
        _pocketBalance =
            IERC20(_token(SparkPsm3Executor.Asset.Usdc)).balanceOf(_psm);
    }

    /// @dev Swaps `amountIn` of `assetIn` to USDC through the executor and checks the receiver
    ///      gets `expected`, which is the PSM's own preview, and that the payout spends as much
    ///      of the pocket's allowance and balance.
    function _swapToUsdc(
        SparkPsm3Executor.Asset assetIn,
        uint256 amountIn,
        uint256 expected
    ) internal {
        IERC20 usdc = IERC20(_token(SparkPsm3Executor.Asset.Usdc));
        assertEq(
            _preview(assetIn, SparkPsm3Executor.Asset.Usdc, amountIn), expected
        );
        uint256 allowance = usdc.allowance(EXTERNAL_POCKET, _psm);
        uint256 balance = usdc.balanceOf(EXTERNAL_POCKET);
        _fund(assetIn, amountIn);

        _executor.swap(
            amountIn, _data(assetIn, SparkPsm3Executor.Asset.Usdc), BOB
        );

        assertEq(usdc.balanceOf(BOB), expected);
        assertEq(usdc.allowance(EXTERNAL_POCKET, _psm), allowance - expected);
        assertEq(usdc.balanceOf(EXTERNAL_POCKET), balance - expected);
    }

    function _fund(SparkPsm3Executor.Asset assetIn, uint256 amountIn) internal {
        deal(_token(assetIn), address(_executor), amountIn);
        vm.prank(address(_executor));
        IERC20(_token(assetIn)).approve(_psm, amountIn);
    }

    /// @dev Moves the pocket out with `allowance`, then from that same state swaps 1000 tokens
    ///      of `assetIn` for `outOfThousand`, `atBound` for `outAtBound` and `atBound + 1`, which
    ///      reverts.
    function _checkBound(
        uint256 pocketBalance,
        uint256 allowance,
        SparkPsm3Executor.Asset assetIn,
        uint256 outOfThousand,
        uint256 atBound,
        uint256 outAtBound
    ) internal {
        assertEq(_pocketBalance, pocketBalance);
        assertEq(_moveThePocketTo(EXTERNAL_POCKET, allowance), pocketBalance);
        assertEq(
            outAtBound, allowance < pocketBalance ? allowance : pocketBalance
        );
        uint256 moved = vm.snapshotState();

        _swapToUsdc(assetIn, 1000e18, outOfThousand);
        vm.revertToState(moved);

        _swapToUsdc(assetIn, atBound, outAtBound);
        vm.revertToState(moved);

        // The PSM itself would pay one unit more: the token refuses it.
        assertEq(
            _preview(assetIn, SparkPsm3Executor.Asset.Usdc, atBound + 1),
            outAtBound + 1
        );
        _fund(assetIn, atBound + 1);
        vm.expectRevert(bytes("SafeERC20/transfer-from-failed"));
        _executor.swap(
            atBound + 1, _data(assetIn, SparkPsm3Executor.Asset.Usdc), BOB
        );
    }
}

contract SparkPsm3PocketExecutorBaseTest is SparkPsm3PocketExecutorTestBase {
    uint256 internal constant BALANCE = 999_981_318_284;

    function _fork() internal override {
        vm.createSelectFork(vm.rpcUrl("base"), BASE_POCKET_FORK_BLOCK);
        _selectBase();
    }

    function testUsdsToUsdcAllowanceBinds() public {
        _checkBound(
            BALANCE,
            399_992_527_313,
            SparkPsm3Executor.Asset.Usds,
            1_000_000_000,
            399_992_527_313_999_999_999_999,
            399_992_527_313
        );
    }

    function testSusdsToUsdcAllowanceBinds() public {
        _checkBound(
            BALANCE,
            399_992_527_313,
            SparkPsm3Executor.Asset.Susds,
            1_117_731_507,
            357_861_010_957_564_897_693_580,
            399_992_527_313
        );
    }

    function testUsdsToUsdcLowerAllowanceBinds() public {
        _checkBound(
            BALANCE,
            99_998_131_828,
            SparkPsm3Executor.Asset.Usds,
            1_000_000_000,
            99_998_131_828_999_999_999_999,
            99_998_131_828
        );
    }

    function testSusdsToUsdcLowerAllowanceBinds() public {
        _checkBound(
            BALANCE,
            99_998_131_828,
            SparkPsm3Executor.Asset.Susds,
            1_117_731_507,
            89_465_252_739_838_559_044_069,
            99_998_131_828
        );
    }

    function testUsdsToUsdcBalanceBinds() public {
        _checkBound(
            BALANCE,
            1_999_962_636_568,
            SparkPsm3Executor.Asset.Usds,
            1_000_000_000,
            999_981_318_284_999_999_999_999,
            BALANCE
        );
    }

    function testSusdsToUsdcBalanceBinds() public {
        _checkBound(
            BALANCE,
            1_999_962_636_568,
            SparkPsm3Executor.Asset.Susds,
            1_117_731_507,
            894_652_527_393_912_244_233_951,
            BALANCE
        );
    }
}

contract SparkPsm3PocketExecutorArbitrumTest is
    SparkPsm3PocketExecutorTestBase
{
    uint256 internal constant BALANCE = 9_999_595_653_470;

    function _fork() internal override {
        vm.createSelectFork(vm.rpcUrl("arbitrum"), ARBITRUM_POCKET_FORK_BLOCK);
        _selectArbitrum();
    }

    function testUsdsToUsdcAllowanceBinds() public {
        _checkBound(
            BALANCE,
            3_999_838_261_388,
            SparkPsm3Executor.Asset.Usds,
            1_000_000_000,
            3_999_838_261_388_999_999_999_999,
            3_999_838_261_388
        );
    }

    function testSusdsToUsdcAllowanceBinds() public {
        _checkBound(
            BALANCE,
            3_999_838_261_388,
            SparkPsm3Executor.Asset.Susds,
            1_117_731_374,
            3_578_532_690_282_643_404_526_481,
            3_999_838_261_388
        );
    }

    function testUsdsToUsdcLowerAllowanceBinds() public {
        _checkBound(
            BALANCE,
            999_959_565_347,
            SparkPsm3Executor.Asset.Usds,
            1_000_000_000,
            999_959_565_347_999_999_999_999,
            999_959_565_347
        );
    }

    function testSusdsToUsdcLowerAllowanceBinds() public {
        _checkBound(
            BALANCE,
            999_959_565_347,
            SparkPsm3Executor.Asset.Susds,
            1_117_731_374,
            894_633_172_571_331_853_142_781,
            999_959_565_347
        );
    }

    function testUsdsToUsdcBalanceBinds() public {
        _checkBound(
            BALANCE,
            19_999_191_306_940,
            SparkPsm3Executor.Asset.Usds,
            1_000_000_000,
            9_999_595_653_470_999_999_999_999,
            BALANCE
        );
    }

    function testSusdsToUsdcBalanceBinds() public {
        _checkBound(
            BALANCE,
            19_999_191_306_940,
            SparkPsm3Executor.Asset.Susds,
            1_117_731_374,
            8_946_331_725_705_266_507_293_880,
            BALANCE
        );
    }
}

/// The router pays USDC out of an external pocket: a single swap at the allowance bound fills,
/// and one unit past it reverts.
abstract contract SparkPsm3PocketRouterTestBase is
    TychoRouterTestSetup,
    SparkPsm3PocketForks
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

    /// @dev Swaps `amountIn` USDS to USDC through `singleSwap` as BOB, with the pocket external
    ///      and its allowance `allowance`.
    function _routeUsdsToUsdc(uint256 allowance, uint256 amountIn)
        internal
        returns (bool success, bytes memory result)
    {
        _moveThePocketTo(EXTERNAL_POCKET, allowance);
        address usds = _token(SparkPsm3Executor.Asset.Usds);
        address usdc = _token(SparkPsm3Executor.Asset.Usdc);
        deal(usds, BOB, amountIn);
        vm.startPrank(BOB);
        IERC20(usds).approve(tychoRouterAddr, amountIn);
        (success, result) = tychoRouterAddr.call(
            abi.encodeCall(
                tychoRouter.singleSwap,
                (
                    amountIn,
                    usds,
                    usdc,
                    1,
                    1,
                    BOB,
                    noClientFee(),
                    encodeSingleSwap(
                        SPARK_PSM3_EXECUTOR,
                        _data(
                            SparkPsm3Executor.Asset.Usds,
                            SparkPsm3Executor.Asset.Usdc
                        )
                    )
                )
            )
        );
        vm.stopPrank();
    }

    function _checkRoute(uint256 allowance) internal {
        IERC20 usdc = IERC20(_token(SparkPsm3Executor.Asset.Usdc));
        uint256 moved = vm.snapshotState();
        (bool success, bytes memory result) =
            _routeUsdsToUsdc(allowance, (allowance + 1) * 1e12 - 1);
        assertTrue(success, "route at the allowance bound failed");
        assertEq(abi.decode(result, (uint256)), allowance);
        assertEq(usdc.balanceOf(BOB), allowance);
        assertEq(usdc.allowance(EXTERNAL_POCKET, _psm), 0);
        assertEq(usdc.balanceOf(tychoRouterAddr), 0);
        vm.revertToState(moved);

        (success,) = _routeUsdsToUsdc(allowance, (allowance + 1) * 1e12);
        assertFalse(success, "route past the allowance bound filled");
    }
}

contract TychoRouterForSparkPsm3PocketBaseTest is
    SparkPsm3PocketRouterTestBase
{
    function getChain() public pure override returns (string memory) {
        return "base";
    }

    function getForkBlock() public pure override returns (uint256) {
        return BASE_POCKET_FORK_BLOCK;
    }

    function _select() internal override {
        _selectBase();
    }

    function testUsdsToUsdcAtTheAllowanceBound() public {
        _checkRoute(399_992_527_313);
    }
}

contract TychoRouterForSparkPsm3PocketArbitrumTest is
    SparkPsm3PocketRouterTestBase
{
    function getChain() public pure override returns (string memory) {
        return "arbitrum";
    }

    function getForkBlock() public pure override returns (uint256) {
        return ARBITRUM_POCKET_FORK_BLOCK;
    }

    function _select() internal override {
        _selectArbitrum();
    }

    function testUsdsToUsdcAtTheAllowanceBound() public {
        _checkRoute(3_999_838_261_388);
    }
}
