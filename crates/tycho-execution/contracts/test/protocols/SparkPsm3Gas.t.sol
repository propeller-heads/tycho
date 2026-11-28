pragma solidity ^0.8.26;

import {IERC20} from "@openzeppelin/contracts/token/ERC20/IERC20.sol";
import {Test} from "forge-std/Test.sol";
import {IPSM3} from "@src/executors/SparkPsm3Executor.sol";

/// Measures what tycho-simulation's `SparkPsm3State` charges per direction
/// (`Direction::gas` in crates/tycho-simulation/src/evm/protocol/spark_psm3/state.rs).
contract SparkPsm3GasProbe {
    /// Reads the input token's balance of the probe and the output token's balance of the
    /// receiver, as a route does before its swap, then returns the gas of the PSM call alone,
    /// its cold access to the PSM included.
    function measure(
        IPSM3 psm,
        address tokenIn,
        address tokenOut,
        uint256 amountIn,
        address receiver
    ) external returns (uint256 gasUsed) {
        IERC20(tokenIn).balanceOf(address(this));
        IERC20(tokenOut).balanceOf(receiver);
        uint256 before = gasleft();
        // slither-disable-next-line unused-return The probe measures gas only.
        psm.swapExactIn(tokenIn, tokenOut, amountIn, 0, receiver, 0);
        gasUsed = before - gasleft();
    }

    function approve(address token, address spender, uint256 amount) external {
        IERC20(token).approve(spender, amount);
    }
}

/// Each test is its own transaction after `setUp`, which funds the probe, approves the PSM and
/// gives the receiver some of the token out, so the swap finds every account and slot cold, the
/// allowance set and the receiver's balance nonzero. The figures depend on the fork block's
/// state; re-measure when the PSM, the oracle or a token changes.
abstract contract SparkPsm3GasTestBase is Test {
    SparkPsm3GasProbe internal _probe;
    address internal _psm;
    address[3] internal _tokens;
    uint256[3] internal _units;
    address internal constant RECEIVER = address(0xBEEF);

    function _fork() internal virtual;

    function setUp() public {
        _fork();
        _probe = new SparkPsm3GasProbe();
        for (uint256 i; i < 3; ++i) {
            deal(_tokens[i], address(_probe), 1000 * _units[i]);
            _probe.approve(_tokens[i], _psm, type(uint256).max);
            deal(_tokens[i], RECEIVER, _units[i]);
        }
    }

    function _gas(uint256 assetIn, uint256 assetOut)
        internal
        returns (uint256)
    {
        return _probe.measure(
            IPSM3(_psm),
            _tokens[assetIn],
            _tokens[assetOut],
            1000 * _units[assetIn],
            RECEIVER
        );
    }
}

contract SparkPsm3GasBaseTest is SparkPsm3GasTestBase {
    function _fork() internal override {
        vm.createSelectFork(vm.rpcUrl("base"), 62_711_900);
        _psm = 0x1601843c5E9bC251A3272907010AFa41Fa18347E;
        _tokens = [
            0x833589fCD6eDb6E08f4c7C32D4f71b54bdA02913,
            0x820C137fa70C8691f0e44Dc420a5e53c168921Dc,
            0x5875eEE11Cf8398102FdAd704C9E96607675467a
        ];
        _units = [uint256(1e6), 1e18, 1e18];
    }

    function testGasUsdcToUsds() public {
        assertEq(_gas(0, 1), 44_267);
    }

    function testGasUsdcToSusds() public {
        assertEq(_gas(0, 2), 54_056);
    }

    function testGasUsdsToUsdc() public {
        assertEq(_gas(1, 0), 40_990);
    }

    function testGasUsdsToSusds() public {
        assertEq(_gas(1, 2), 44_765);
    }

    function testGasSusdsToUsdc() public {
        assertEq(_gas(2, 0), 50_779);
    }

    function testGasSusdsToUsds() public {
        assertEq(_gas(2, 1), 44_824);
    }
}

contract SparkPsm3GasArbitrumTest is SparkPsm3GasTestBase {
    function _fork() internal override {
        vm.createSelectFork(vm.rpcUrl("arbitrum"), 527_850_000);
        _psm = 0x2B05F8e1cACC6974fD79A673a341Fe1f58d27266;
        _tokens = [
            0xaf88d065e77c8cC2239327C5EDb3A432268e5831,
            0x6491c05A82219b8D1479057361ff1654749b876b,
            0xdDb46999F8891663a8F2828d25298f70416d7610
        ];
        _units = [uint256(1e6), 1e18, 1e18];
    }

    function testGasUsdcToUsds() public {
        assertEq(_gas(0, 1), 44_223);
    }

    function testGasUsdcToSusds() public {
        assertEq(_gas(0, 2), 54_804);
    }

    function testGasUsdsToUsdc() public {
        assertEq(_gas(1, 0), 40_943);
    }

    function testGasUsdsToSusds() public {
        assertEq(_gas(1, 2), 45_498);
    }

    function testGasSusdsToUsdc() public {
        assertEq(_gas(2, 0), 51_524);
    }

    function testGasSusdsToUsds() public {
        assertEq(_gas(2, 1), 45_557);
    }
}
