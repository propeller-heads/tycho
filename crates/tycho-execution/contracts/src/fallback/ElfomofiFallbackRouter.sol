// SPDX-License-Identifier: LicenseRef-Fynd-License-1.1
pragma solidity ^0.8.26;

import {
    SafeERC20,
    IERC20
} from "@openzeppelin/contracts/token/ERC20/utils/SafeERC20.sol";
import {IPoolManager} from "@uniswap/v4-core/src/interfaces/IPoolManager.sol";
import {IUniswapV3StaticQuoter} from "@interfaces/IUniswapV3StaticQuoter.sol";
import {
    ELFOMOFI_PARTNER_ID,
    IElfomofiRouter,
    elfomofiFloor
} from "../executors/ElfomofiExecutor.sol";
import {TychoFallbackRouter} from "./TychoFallbackRouter.sol";

error ElfomofiFallbackRouter__AddressZero();
error ElfomofiFallbackRouter__InvalidPrimaryData();
error ElfomofiFallbackRouter__InputPastMax(
    uint256 amountIn, uint256 maxAmountIn
);

/// @title ElfomofiFallbackRouter
/// @notice A `TychoFallbackRouter` whose primary is ElFomoFi's router. ElFomoFi runs first,
/// unquoted, and the fallback runs when it reverts.
/// @dev ElFomoFi's quote costs about as much as its swap (its pricing contract reads the
/// oracle, the vault and the fee registry), so the router does not quote it. Its usual failures
/// all revert inside `executePrimary`, which hands the whole input to the fallback:
/// - a book that has gone stale since the solver read it quotes below the swap's floor, and the
///   venue reverts `InsufficientAmount`;
/// - a vault that cannot pay the output reverts, or pays what it holds, which reverts on the floor
///   when it is below it;
/// - an input past `maxAmountIn`, the input limit the swap names, reverts here, since past the end
///   of its book the venue would keep the excess and pay only the book's last output.
///
/// The floor is `ElfomofiExecutor`'s: priced for `referenceIn`, absolute at or above it and
/// scaled down, rounding up, below it. The venue swaps its own whole balance of the input, so no
/// input stays here.
///
/// Primary data, 96 bytes: referenceIn (32) | referenceMinOut (32) | maxAmountIn (32).
contract ElfomofiFallbackRouter is TychoFallbackRouter {
    using SafeERC20 for IERC20;

    /// referenceIn (32) + referenceMinOut (32) + maxAmountIn (32)
    uint256 private constant _PRIMARY_DATA_LEN = 96;

    /// @notice ElFomoFi's router on the deployment chain.
    IElfomofiRouter public immutable elfomofiRouter;

    constructor(
        IPoolManager poolManager_,
        address fluidLiquidity_,
        IUniswapV3StaticQuoter uniswapV3StaticQuoter_,
        address elfomofiRouter_
    )
        TychoFallbackRouter(
            poolManager_, fluidLiquidity_, uniswapV3StaticQuoter_
        )
    {
        if (elfomofiRouter_ == address(0)) {
            revert ElfomofiFallbackRouter__AddressZero();
        }
        elfomofiRouter = IElfomofiRouter(elfomofiRouter_);
    }

    /// @notice Runs ElFomoFi with the floor and input limit in `primaryData`, and
    /// `fallbackSwap` when ElFomoFi fails.
    /// @dev The caller MUST transfer `swap_.amountIn` of `swap_.tokenIn` here first.
    function swap(
        Swap calldata swap_,
        bytes calldata primaryData,
        bytes calldata fallbackSwap
    ) external {
        // Malformed data is an encoding error, not a venue failure: it reverts the swap rather
        // than falling back.
        _decodePrimaryData(primaryData);
        _swap(swap_, address(elfomofiRouter), primaryData, fallbackSwap);
    }

    function _runsPrimaryFirst() internal pure override returns (bool) {
        return true;
    }

    function _swapPrimary(
        Swap calldata swap_,
        address, /* primary */
        bytes calldata primaryData
    ) internal override {
        (uint256 referenceIn, uint256 referenceMinOut, uint256 maxAmountIn) =
            _decodePrimaryData(primaryData);
        if (swap_.amountIn > maxAmountIn) {
            revert ElfomofiFallbackRouter__InputPastMax(
                swap_.amountIn, maxAmountIn
            );
        }
        IERC20(swap_.tokenIn)
            .safeTransfer(address(elfomofiRouter), swap_.amountIn);
        elfomofiRouter.swapWithContractBalance(
            swap_.tokenIn,
            swap_.tokenOut,
            elfomofiFloor(swap_.amountIn, referenceIn, referenceMinOut),
            swap_.receiver,
            ELFOMOFI_PARTNER_ID
        );
    }

    function _decodePrimaryData(bytes calldata primaryData)
        internal
        pure
        returns (
            uint256 referenceIn,
            uint256 referenceMinOut,
            uint256 maxAmountIn
        )
    {
        if (primaryData.length != _PRIMARY_DATA_LEN) {
            revert ElfomofiFallbackRouter__InvalidPrimaryData();
        }
        referenceIn = uint256(bytes32(primaryData[0:32]));
        referenceMinOut = uint256(bytes32(primaryData[32:64]));
        maxAmountIn = uint256(bytes32(primaryData[64:96]));
        if (
            referenceIn == 0 || referenceMinOut == 0
                || maxAmountIn < referenceIn
        ) {
            revert ElfomofiFallbackRouter__InvalidPrimaryData();
        }
    }
}
