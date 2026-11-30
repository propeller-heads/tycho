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
