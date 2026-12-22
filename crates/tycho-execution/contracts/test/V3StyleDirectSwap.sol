pragma solidity ^0.8.26;

import {IERC20} from "@openzeppelin/contracts/token/ERC20/IERC20.sol";
import {
    IUniswapV3Pool
} from "@uniswap/v3-core/contracts/interfaces/IUniswapV3Pool.sol";
import {TestUtils} from "./TestUtils.sol";

/// Swaps directly on a pool with Uniswap V3's `swap` and pays from its own balance in the
/// callback: the reference for what an executor or the router must deliver. Uniswap V3 forks
/// (AERO CL among them) call `uniswapV3SwapCallback`, Algebra Integral pools
/// `algebraSwapCallback`, so one swapper serves a route through both.
contract V3StyleDirectSwapper {
    uint160 constant MIN_SQRT_PRICE_LIMIT = 4295128740;
    uint160 constant MAX_SQRT_PRICE_LIMIT =
        1461446703485210103287273052203988822378723970341;

    function swap(address pool, bool zeroForOne, uint256 amountIn)
        external
        returns (uint256 amountOut)
    {
        (int256 amount0, int256 amount1) = IUniswapV3Pool(pool)
            .swap(
                address(this),
                zeroForOne,
                int256(amountIn),
                zeroForOne ? MIN_SQRT_PRICE_LIMIT : MAX_SQRT_PRICE_LIMIT,
                ""
            );
        amountOut = uint256(-(zeroForOne ? amount1 : amount0));
    }

    function uniswapV3SwapCallback(
        int256 amount0Delta,
        int256 amount1Delta,
        bytes calldata
    ) external {
        _payPool(amount0Delta, amount1Delta);
    }

    function algebraSwapCallback(
        int256 amount0Delta,
        int256 amount1Delta,
        bytes calldata
    ) external {
        _payPool(amount0Delta, amount1Delta);
    }

    function _payPool(int256 amount0Delta, int256 amount1Delta) internal {
        if (amount0Delta > 0) {
            uint256 amount = uint256(amount0Delta);
            require(
                IERC20(IUniswapV3Pool(msg.sender).token0())
                    .transfer(msg.sender, amount)
            );
        }
        if (amount1Delta > 0) {
            uint256 amount = uint256(amount1Delta);
            require(
                IERC20(IUniswapV3Pool(msg.sender).token1())
                    .transfer(msg.sender, amount)
            );
        }
    }
}

abstract contract V3StyleDirectSwapReference is TestUtils {
    /// What a direct swap on `pool` pays out, without changing the fork's state.
    function _directSwapOutput(
        address pool,
        address tokenIn,
        bool zeroForOne,
        uint256 amountIn
    ) internal returns (uint256 amountOut) {
        uint256 snapshot = vm.snapshotState();
        V3StyleDirectSwapper swapper = new V3StyleDirectSwapper();
        deal(tokenIn, address(swapper), amountIn);
        amountOut = swapper.swap(pool, zeroForOne, amountIn);
        vm.revertToState(snapshot);
    }
}
