// SPDX-License-Identifier: LicenseRef-Fynd-License-1.1
pragma solidity ^0.8.26;

import {IExecutor} from "@interfaces/IExecutor.sol";
import {Math} from "@openzeppelin/contracts/utils/math/Math.sol";
import {TransferManager} from "../TransferManager.sol";
import {ETH_ADDRESS} from "../../lib/NativeETH.sol";

/// @dev ElFomoFi's router (`ElfomoFi`, the same non-upgradeable deployment
///      on Base, BSC and Robinhood). The function swaps the router's whole
///      balance of `fromToken`, pays `toToken` from the venue's vault to
///      `receiver`, and reverts when that falls below `minAmountOut`.
interface IElfomofiRouter {
    function swapWithContractBalance(
        address fromToken,
        address toToken,
        uint256 minAmountOut,
        address receiver,
        uint256 partnerId
    ) external;
}

/// @dev The partner id ElFomoFi assigned to Tycho, for every contract of
/// Tycho's that calls its router. The router hands it, with the caller, to the
/// venue's pricing contract when it quotes and settles the swap, and logs it
/// in its swap events.
uint256 constant ELFOMOFI_PARTNER_ID = 299;

/// @dev The minimum output for `amountIn`, from the floor `referenceMinOut`
/// priced for `referenceIn`: absolute at or above `referenceIn`, scaled down
/// and rounded up below it.
function elfomofiFloor(
    uint256 amountIn,
    uint256 referenceIn,
    uint256 referenceMinOut
) pure returns (uint256) {
    return amountIn >= referenceIn
        ? referenceMinOut
        : Math.mulDiv(
            amountIn, referenceMinOut, referenceIn, Math.Rounding.Ceil
        );
}

/// @title ElfomofiExecutor
/// @notice Swaps through ElFomoFi's router, which the TychoRouter funds with
/// the input before this executor runs.
/// @dev The venue caps its output at the end of its book and keeps the whole
/// input when a swap exceeds the book, so the protocol-level minimum is not
/// neutral: the swap carries the floor the encoder priced for
/// `referenceIn`, and this executor scales it to the actual `amountIn`,
/// rounding up, when the input is smaller (a split or an earlier hop that paid
/// less than estimated). An input at or above `referenceIn` keeps the absolute
/// floor, and an input above `maxAmountIn`, the most the book took when the
/// encoder quoted it, reverts: past the end of the book the venue would keep
/// the excess and the floor would still pass.
///
/// Data, 136 bytes: tokenIn (20) | tokenOut (20) | referenceIn (32) |
/// referenceMinOut (32) | maxAmountIn (32).
contract ElfomofiExecutor is IExecutor {
    error ElfomofiExecutor__InvalidDataLength();
    error ElfomofiExecutor__InvalidToken();
    error ElfomofiExecutor__ZeroAmount();
    error ElfomofiExecutor__ZeroAddress();
    error ElfomofiExecutor__MaxBelowReference();
    error ElfomofiExecutor__InputPastBook(
        uint256 amountIn, uint256 maxAmountIn
    );

    uint256 public constant PARTNER_ID = ELFOMOFI_PARTNER_ID;

    IElfomofiRouter public immutable elfomofiRouter;

    /// @param elfomofiRouter_ ElFomoFi's router on the deployment chain.
    constructor(address elfomofiRouter_) {
        if (elfomofiRouter_ == address(0)) {
            revert ElfomofiExecutor__ZeroAddress();
        }
        elfomofiRouter = IElfomofiRouter(elfomofiRouter_);
    }

    /// @inheritdoc IExecutor
    function fundsExpectedAddress(bytes calldata)
        external
        view
        returns (address)
    {
        return address(elfomofiRouter);
    }

    /// @inheritdoc IExecutor
    // IExecutor is payable for delegatecall from the router; ElFomoFi swaps use
    // ERC20s only.
    // slither-disable-next-line locked-ether
    function swap(uint256 amountIn, bytes calldata data, address receiver)
        external
        payable
    {
        if (amountIn == 0) revert ElfomofiExecutor__ZeroAmount();
        (
            address tokenIn,
            address tokenOut,
            uint256 referenceIn,
            uint256 referenceMinOut,
            uint256 maxAmountIn
        ) = _decode(data);
        if (amountIn > maxAmountIn) {
            revert ElfomofiExecutor__InputPastBook(amountIn, maxAmountIn);
        }
        elfomofiRouter.swapWithContractBalance(
            tokenIn,
            tokenOut,
            elfomofiFloor(amountIn, referenceIn, referenceMinOut),
            receiver,
            PARTNER_ID
        );
    }

    /// @inheritdoc IExecutor
    function getTransferData(bytes calldata data)
        external
        view
        returns (
            TransferManager.TransferType transferType,
            address receiver,
            address tokenIn,
            address tokenOut,
            bool outputToRouter
        )
    {
        (tokenIn, tokenOut,,,) = _decode(data);
        return (
            TransferManager.TransferType.Transfer,
            address(elfomofiRouter),
            tokenIn,
            tokenOut,
            false
        );
    }

    function _decode(bytes calldata data)
        internal
        pure
        returns (
            address tokenIn,
            address tokenOut,
            uint256 referenceIn,
            uint256 referenceMinOut,
            uint256 maxAmountIn
        )
    {
        if (data.length != 136) {
            revert ElfomofiExecutor__InvalidDataLength();
        }
        tokenIn = address(bytes20(data[0:20]));
        tokenOut = address(bytes20(data[20:40]));
        referenceIn = uint256(bytes32(data[40:72]));
        referenceMinOut = uint256(bytes32(data[72:104]));
        maxAmountIn = uint256(bytes32(data[104:136]));
        if (
            tokenIn == tokenOut || tokenIn == address(0)
                || tokenOut == address(0) || tokenIn == ETH_ADDRESS
                || tokenOut == ETH_ADDRESS
        ) {
            revert ElfomofiExecutor__InvalidToken();
        }
        if (referenceIn == 0 || referenceMinOut == 0) {
            revert ElfomofiExecutor__ZeroAmount();
        }
        if (maxAmountIn < referenceIn) {
            revert ElfomofiExecutor__MaxBelowReference();
        }
    }
}
