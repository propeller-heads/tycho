pragma solidity ^0.8.26;

import "../TychoRouterTestSetup.sol";
import {AeroClReference} from "./AeroCl.t.sol";
import {ALICE, BASE_USDC, BASE_WETH, BASE_cbBTC} from "../Constants.sol";
import {SlipstreamsDeployment} from "../deployments/Slipstreams.sol";
import {UniswapV3Deployment} from "../deployments/UniswapV3.sol";
import {V3StyleDirectSwapper} from "../V3StyleDirectSwap.sol";

/// The two getters this test reads from Algebra Integral 1.2's `IAlgebraPoolState`
/// (cryptoalgebra/Algebra, `src/core/contracts/interfaces/pool/IAlgebraPoolState.sol`).
interface INamiPool {
    function plugin() external view returns (address);

    function globalState()
        external
        view
        returns (
            uint160 price,
            int24 tick,
            uint16 lastFee,
            uint8 pluginConfig,
            uint16 communityFee,
            bool unlocked
        );
}

/// A getter of Nami's plugin (`NamiPluginV1Diamond`) for the router its `MevxModule` stores. No
/// verified source declares it; the call succeeds on the fork block.
interface INamiPlugin {
    function getMevxRouter() external view returns (address);
}

/// Swaps on Nami's live Base WETH/USDC pool (an Algebra Integral pool with the Nami plugin)
/// through TychoRouterV3 with the Uniswap V3 executor: Algebra's `swap` shares Uniswap V3's
/// selector and the router answers `algebraSwapCallback` through its fallback. `nami_v4` runs on
/// the Uniswap V3 executor's instance, and the sequential test's first hop on AERO CL's. The
/// calldata comes from the Rust encoder through `test/assets/calldata/`, and every output is
/// checked against a direct swap on the same fork.
contract TychoRouterForNamiV4Test is
    TychoRouterTestSetup,
    AeroClReference,
    UniswapV3Deployment,
    SlipstreamsDeployment
{
    address constant NAMI_WETH_USDC_POOL =
        0x0E8AF367DbA0c9CB4674D38539eF3465A25a7237;
    /// `beforeSwap` flag of the pool's plugin config.
    uint8 constant BEFORE_SWAP_FLAG = 1;
    /// The fee (in hundredths of a bip) the plugin sets for this swap at the fork block.
    uint256 constant PLUGIN_FEE_AT_FORK_BLOCK = 646;
    bytes32 constant SWAP_FEE_TOPIC =
        keccak256("SwapFee(address,uint24,uint24)");

    function getChain() public pure override returns (string memory) {
        return "base";
    }

    /// The AERO CL fork block, after the plugin's MEVX router was set on this pool, so the
    /// plugin's `afterSwap` runs its full path.
    function getForkBlock() public pure override returns (uint256) {
        return AERO_CL_FORK_BLOCK;
    }

    /// The Rust encoder's bytes are the Uniswap V3 executor's layout with a zero fee field.
    function testEncoderLayout() public view {
        assertEq(
            loadCallDataFromFile("test_encode_nami_v4"),
            abi.encodePacked(
                BASE_WETH, BASE_USDC, uint24(0), NAMI_WETH_USDC_POOL, true
            )
        );
    }

    function testSingleNamiV4Integration() public {
        INamiPool pool = INamiPool(NAMI_WETH_USDC_POOL);
        (,,, uint8 pluginConfig,,) = pool.globalState();
        assertEq(pluginConfig & BEFORE_SWAP_FLAG, BEFORE_SWAP_FLAG);
        assertTrue(
            INamiPlugin(pool.plugin()).getMevxRouter() != address(0),
            "the fork block must have the MEVX router set"
        );

        uint256 amountIn = 0.01 ether;
        uint256 expectedAmountOut =
            _directSwapOutput(NAMI_WETH_USDC_POOL, BASE_WETH, true, amountIn);
        deal(BASE_WETH, ALICE, amountIn);
        uint256 balanceBefore = IERC20(BASE_USDC).balanceOf(ALICE);

        vm.startPrank(ALICE);
        IERC20(BASE_WETH).approve(tychoRouterAddr, type(uint256).max);
        vm.recordLogs();
        (bool success,) = tychoRouterAddr.call(
            loadCallDataFromFile("test_single_encoding_strategy_nami_v4")
        );
        vm.stopPrank();

        assertTrue(success, "Call Failed");
        assertEq(IERC20(BASE_WETH).balanceOf(tychoRouterAddr), 0);
        assertEq(IERC20(BASE_USDC).balanceOf(tychoRouterAddr), 0);
        assertEq(
            IERC20(BASE_USDC).balanceOf(ALICE) - balanceBefore,
            expectedAmountOut
        );
        assertEq(_pluginOverrideFee(), PLUGIN_FEE_AT_FORK_BLOCK);
    }

    /// cbBTC -> WETH on AERO CL, then WETH -> USDC on Nami: the Nami hop's input is the first
    /// hop's output, so the reference runs both hops in order on one snapshot.
    function testSequentialNamiV4Integration() public {
        uint256 amountIn = 0.001e8;
        uint256 snapshot = vm.snapshotState();
        V3StyleDirectSwapper swapper = new V3StyleDirectSwapper();
        deal(BASE_cbBTC, address(swapper), amountIn);
        uint256 wethOut = swapper.swap(AERO_CL_WETH_CBBTC_POOL, false, amountIn);
        uint256 expectedAmountOut =
            swapper.swap(NAMI_WETH_USDC_POOL, true, wethOut);
        vm.revertToState(snapshot);
        deal(BASE_cbBTC, ALICE, amountIn);
        uint256 balanceBefore = IERC20(BASE_USDC).balanceOf(ALICE);

        vm.startPrank(ALICE);
        IERC20(BASE_cbBTC).approve(tychoRouterAddr, type(uint256).max);
        (bool success,) = tychoRouterAddr.call(
            loadCallDataFromFile("test_sequential_encoding_strategy_nami_v4")
        );
        vm.stopPrank();

        assertTrue(success, "Call Failed");
        assertEq(IERC20(BASE_cbBTC).balanceOf(tychoRouterAddr), 0);
        assertEq(IERC20(BASE_WETH).balanceOf(tychoRouterAddr), 0);
        assertEq(
            IERC20(BASE_USDC).balanceOf(ALICE) - balanceBefore,
            expectedAmountOut
        );
    }

    /// The `overrideFee` of the pool's `SwapFee` event in the recorded logs.
    function _pluginOverrideFee() internal returns (uint256) {
        Vm.Log[] memory logs = vm.getRecordedLogs();
        for (uint256 i = 0; i < logs.length; i++) {
            if (
                logs[i].emitter == NAMI_WETH_USDC_POOL
                    && logs[i].topics[0] == SWAP_FEE_TOPIC
            ) {
                (uint24 overrideFee,) =
                    abi.decode(logs[i].data, (uint24, uint24));
                return overrideFee;
            }
        }
        revert("pool emitted no SwapFee");
    }
}
