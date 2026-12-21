pragma solidity ^0.8.26;

import {
    IERC20,
    SafeERC20
} from "@openzeppelin/contracts/token/ERC20/utils/SafeERC20.sol";
import {IPSM3, SparkPsm3Executor} from "@src/executors/SparkPsm3Executor.sol";
import {SparkPsm3Deployments} from "./SparkPsm3.t.sol";

/// Measures the PSM call's gas per direction on each chain. `Direction::gas` in
/// crates/tycho-simulation/src/evm/protocol/spark_psm3/state.rs takes the larger of these figures
/// and the largest swap observed on chain, plus headroom; update it when these change.
contract SparkPsm3GasProbe {
    using SafeERC20 for IERC20;

    /// Does what a route does in the swap's transaction before the executor calls the PSM: reads
    /// the input token's balance of the probe and the output token's balance of the receiver,
    /// and approves the PSM for exactly `amountIn` (`TransferManager._approveIfNeeded`). Returns
    /// the gas of the PSM call alone, its cold access to the PSM included.
    function measure(
        IPSM3 psm,
        address tokenIn,
        address tokenOut,
        uint256 amountIn,
        address receiver
    ) external returns (uint256 gasUsed) {
        IERC20(tokenIn).balanceOf(address(this));
        IERC20(tokenOut).balanceOf(receiver);
        IERC20(tokenIn).forceApprove(address(psm), amountIn);
        uint256 before = gasleft();
        psm.swapExactIn(tokenIn, tokenOut, amountIn, 0, receiver, 0);
        gasUsed = before - gasleft();
    }
}

/// Each test is its own transaction after `setUp`, which funds the probe and gives the receiver
/// some of the token out. The swap therefore finds the PSM, the oracle and every slot the probe
/// does not touch first cold, and the receiver's balance nonzero. The figures depend on the fork
/// block's state; re-measure when the PSM, the oracle or a token changes.
abstract contract SparkPsm3GasTestBase is SparkPsm3Deployments {
    SparkPsm3GasProbe internal _probe;
    address internal constant RECEIVER = address(0xBEEF);

    function _fork() internal virtual;

    function setUp() public {
        _fork();
        _probe = new SparkPsm3GasProbe();
        for (uint8 i; i < 3; ++i) {
            uint256 unit = _unit(SparkPsm3Executor.Asset(i));
            deal(_tokens[i], address(_probe), 1000 * unit);
            deal(_tokens[i], RECEIVER, unit);
        }
    }

    /// One whole token: USDC has 6 decimals, USDS and sUSDS 18.
    function _unit(SparkPsm3Executor.Asset asset)
        internal
        pure
        returns (uint256)
    {
        return asset == SparkPsm3Executor.Asset.Usdc ? 1e6 : 1e18;
    }

    /// The gas of swapping 1000 tokens from `assetIn` to `assetOut`.
    function _gas(
        SparkPsm3Executor.Asset assetIn,
        SparkPsm3Executor.Asset assetOut
    ) internal returns (uint256) {
        return _probe.measure(
            IPSM3(_psm),
            _token(assetIn),
            _token(assetOut),
            1000 * _unit(assetIn),
            RECEIVER
        );
    }
}

contract SparkPsm3GasBaseTest is SparkPsm3GasTestBase {
    function _fork() internal override {
        vm.createSelectFork(vm.rpcUrl("base"), BASE_FORK_BLOCK);
        _selectBase();
    }

    function testGasUsdcToUsds() public {
        assertEq(
            _gas(SparkPsm3Executor.Asset.Usdc, SparkPsm3Executor.Asset.Usds),
            37_461
        );
    }

    function testGasUsdcToSusds() public {
        assertEq(
            _gas(SparkPsm3Executor.Asset.Usdc, SparkPsm3Executor.Asset.Susds),
            47_250
        );
    }

    function testGasUsdsToUsdc() public {
        assertEq(
            _gas(SparkPsm3Executor.Asset.Usds, SparkPsm3Executor.Asset.Usdc),
            39_283
        );
    }

    function testGasUsdsToSusds() public {
        assertEq(
            _gas(SparkPsm3Executor.Asset.Usds, SparkPsm3Executor.Asset.Susds),
            43_058
        );
    }

    function testGasSusdsToUsdc() public {
        assertEq(
            _gas(SparkPsm3Executor.Asset.Susds, SparkPsm3Executor.Asset.Usdc),
            49_072
        );
    }

    function testGasSusdsToUsds() public {
        assertEq(
            _gas(SparkPsm3Executor.Asset.Susds, SparkPsm3Executor.Asset.Usds),
            43_117
        );
    }
}

contract SparkPsm3GasArbitrumTest is SparkPsm3GasTestBase {
    function _fork() internal override {
        vm.createSelectFork(vm.rpcUrl("arbitrum"), ARBITRUM_FORK_BLOCK);
        _selectArbitrum();
    }

    function testGasUsdcToUsds() public {
        assertEq(
            _gas(SparkPsm3Executor.Asset.Usdc, SparkPsm3Executor.Asset.Usds),
            37_417
        );
    }

    function testGasUsdcToSusds() public {
        assertEq(
            _gas(SparkPsm3Executor.Asset.Usdc, SparkPsm3Executor.Asset.Susds),
            47_988
        );
    }

    function testGasUsdsToUsdc() public {
        assertEq(
            _gas(SparkPsm3Executor.Asset.Usds, SparkPsm3Executor.Asset.Usdc),
            39_235
        );
    }

    function testGasUsdsToSusds() public {
        assertEq(
            _gas(SparkPsm3Executor.Asset.Usds, SparkPsm3Executor.Asset.Susds),
            43_780
        );
    }

    function testGasSusdsToUsdc() public {
        assertEq(
            _gas(SparkPsm3Executor.Asset.Susds, SparkPsm3Executor.Asset.Usdc),
            49_806
        );
    }

    function testGasSusdsToUsds() public {
        assertEq(
            _gas(SparkPsm3Executor.Asset.Susds, SparkPsm3Executor.Asset.Usds),
            43_839
        );
    }
}

/// Measures a USDC payout in its coldest form: the swap is the first thing its transaction does,
/// so the PSM, the oracle, both tokens and every slot the swap touches start cold, and the
/// receiver holds no USDC. The input and its approval are set up in an earlier transaction,
/// `setUp`. No swap had paid USDC out of an external pocket up to Base block 73384132 and
/// Arbitrum block 535399447 (neither PSM emitted a `PocketSet` before them), so `Direction::gas`
/// adds the external-pocket increment these figures measure to the largest swap observed.
contract SparkPsm3ColdGasProbe {
    function approve(IPSM3 psm, address token, uint256 amount) external {
        IERC20(token).approve(address(psm), amount);
    }

    /// The gas of the PSM call alone, its cold access to the PSM included.
    function measure(
        IPSM3 psm,
        address tokenIn,
        address tokenOut,
        uint256 amountIn,
        address receiver
    ) external returns (uint256 gasUsed) {
        uint256 before = gasleft();
        psm.swapExactIn(tokenIn, tokenOut, amountIn, 0, receiver, 0);
        gasUsed = before - gasleft();
    }
}

/// USDS -> USDC and sUSDS -> USDC on the cold basis, with the pocket either the PSM, which pays
/// with `transfer`, or an external address, from which the PSM pays with `transferFrom(pocket)`.
/// That reads and spends the pocket's allowance, 8,083 gas more in both directions on both chains.
abstract contract SparkPsm3ColdGasTestBase is SparkPsm3Deployments {
    SparkPsm3ColdGasProbe internal _probe;
    /// Holds no USDC on either chain at the fork blocks.
    address internal constant FRESH_RECEIVER = address(0xF7E5);

    function _fork() internal virtual;

    function _externalPocket() internal pure virtual returns (bool);

    function setUp() public {
        _fork();
        if (_externalPocket()) {
            uint256 balance =
                IERC20(_token(SparkPsm3Executor.Asset.Usdc)).balanceOf(_psm);
            _moveThePocketTo(EXTERNAL_POCKET, balance);
        }
        _probe = new SparkPsm3ColdGasProbe();
        for (uint8 i = 1; i < 3; ++i) {
            deal(_tokens[i], address(_probe), 1000e18);
            _probe.approve(IPSM3(_psm), _tokens[i], 1000e18);
        }
        assertEq(
            IERC20(_token(SparkPsm3Executor.Asset.Usdc))
                .balanceOf(FRESH_RECEIVER),
            0
        );
    }

    /// The gas of swapping 1000 of `assetIn` to USDC.
    function _gas(SparkPsm3Executor.Asset assetIn) internal returns (uint256) {
        return _probe.measure(
            IPSM3(_psm),
            _token(assetIn),
            _token(SparkPsm3Executor.Asset.Usdc),
            1000e18,
            FRESH_RECEIVER
        );
    }
}

abstract contract SparkPsm3ColdGasBase is SparkPsm3ColdGasTestBase {
    function _fork() internal override {
        vm.createSelectFork(vm.rpcUrl("base"), BASE_FORK_BLOCK);
        _selectBase();
    }
}

abstract contract SparkPsm3ColdGasArbitrum is SparkPsm3ColdGasTestBase {
    function _fork() internal override {
        vm.createSelectFork(vm.rpcUrl("arbitrum"), ARBITRUM_FORK_BLOCK);
        _selectArbitrum();
    }
}

contract SparkPsm3ColdGasBasePsmPocketTest is SparkPsm3ColdGasBase {
    function _externalPocket() internal pure override returns (bool) {
        return false;
    }

    function testGasUsdsToUsdc() public {
        assertEq(_gas(SparkPsm3Executor.Asset.Usds), 81_225);
    }

    function testGasSusdsToUsdc() public {
        assertEq(_gas(SparkPsm3Executor.Asset.Susds), 91_014);
    }
}

contract SparkPsm3ColdGasBaseExternalPocketTest is SparkPsm3ColdGasBase {
    function _externalPocket() internal pure override returns (bool) {
        return true;
    }

    function testGasUsdsToUsdc() public {
        assertEq(_gas(SparkPsm3Executor.Asset.Usds), 89_308);
    }

    function testGasSusdsToUsdc() public {
        assertEq(_gas(SparkPsm3Executor.Asset.Susds), 99_097);
    }
}

contract SparkPsm3ColdGasArbitrumPsmPocketTest is SparkPsm3ColdGasArbitrum {
    function _externalPocket() internal pure override returns (bool) {
        return false;
    }

    function testGasUsdsToUsdc() public {
        assertEq(_gas(SparkPsm3Executor.Asset.Usds), 81_177);
    }

    function testGasSusdsToUsdc() public {
        assertEq(_gas(SparkPsm3Executor.Asset.Susds), 91_748);
    }
}

contract SparkPsm3ColdGasArbitrumExternalPocketTest is
    SparkPsm3ColdGasArbitrum
{
    function _externalPocket() internal pure override returns (bool) {
        return true;
    }

    function testGasUsdsToUsdc() public {
        assertEq(_gas(SparkPsm3Executor.Asset.Usds), 89_260);
    }

    function testGasSusdsToUsdc() public {
        assertEq(_gas(SparkPsm3Executor.Asset.Susds), 99_831);
    }
}
