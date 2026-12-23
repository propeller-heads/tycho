pragma solidity ^0.8.26;

import {IERC20} from "@openzeppelin/contracts/token/ERC20/IERC20.sol";
import {IPSM3, SparkPsm3Executor} from "@src/executors/SparkPsm3Executor.sol";
import {SparkPsm3Forks} from "./SparkPsm3.t.sol";

/// Measures a USDC payout in its coldest form: the swap is the first thing its transaction does,
/// so the PSM, the oracle, both tokens and every slot the swap touches start cold, and the
/// receiver holds no USDC. The input and its approval are set up in an earlier transaction,
/// `setUp`.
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

/// USDS -> USDC and sUSDS -> USDC, with the pocket either the PSM, which pays with `transfer`, or
/// an external address, from which the PSM pays with `transferFrom(pocket)`. That reads and spends
/// the pocket's allowance, 8,083 gas more in both directions on both chains.
///
/// `Direction::gas` in crates/tycho-simulation/src/evm/protocol/spark_psm3/state.rs adds this
/// increment to the gas of swaps traced on chain, which all paid out of the PSM: neither PSM has
/// moved its pocket (protocols/substreams/evm-spark-psm3/Readme.md names the blocks this was
/// checked up to). The figures depend on the fork block's state; re-measure them when the PSM, the
/// oracle or a token changes.
abstract contract SparkPsm3ColdGasFixture is SparkPsm3Forks {
    SparkPsm3ColdGasProbe internal _probe;
    /// Holds no USDC on either chain at the fork blocks.
    address internal constant FRESH_RECEIVER = address(0xF7E5);

    function _fork() internal virtual;

    function _pocketIsExternal() internal pure virtual returns (bool);

    function setUp() public {
        _fork();
        if (_pocketIsExternal()) {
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

abstract contract SparkPsm3ColdGasOnBase is SparkPsm3ColdGasFixture {
    function _fork() internal override {
        vm.createSelectFork(vm.rpcUrl("base"), BASE_FORK_BLOCK);
        _selectBase();
    }
}

abstract contract SparkPsm3ColdGasOnArbitrum is SparkPsm3ColdGasFixture {
    function _fork() internal override {
        vm.createSelectFork(vm.rpcUrl("arbitrum"), ARBITRUM_FORK_BLOCK);
        _selectArbitrum();
    }
}

contract SparkPsm3ColdGasBasePsmPocketTest is SparkPsm3ColdGasOnBase {
    function _pocketIsExternal() internal pure override returns (bool) {
        return false;
    }

    function testGasUsdsToUsdc() public {
        assertEq(_gas(SparkPsm3Executor.Asset.Usds), 81_225);
    }

    function testGasSusdsToUsdc() public {
        assertEq(_gas(SparkPsm3Executor.Asset.Susds), 91_014);
    }
}

contract SparkPsm3ColdGasBaseExternalPocketTest is SparkPsm3ColdGasOnBase {
    function _pocketIsExternal() internal pure override returns (bool) {
        return true;
    }

    function testGasUsdsToUsdc() public {
        assertEq(_gas(SparkPsm3Executor.Asset.Usds), 89_308);
    }

    function testGasSusdsToUsdc() public {
        assertEq(_gas(SparkPsm3Executor.Asset.Susds), 99_097);
    }
}

contract SparkPsm3ColdGasArbitrumPsmPocketTest is SparkPsm3ColdGasOnArbitrum {
    function _pocketIsExternal() internal pure override returns (bool) {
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
    SparkPsm3ColdGasOnArbitrum
{
    function _pocketIsExternal() internal pure override returns (bool) {
        return true;
    }

    function testGasUsdsToUsdc() public {
        assertEq(_gas(SparkPsm3Executor.Asset.Usds), 89_260);
    }

    function testGasSusdsToUsdc() public {
        assertEq(_gas(SparkPsm3Executor.Asset.Susds), 99_831);
    }
}
