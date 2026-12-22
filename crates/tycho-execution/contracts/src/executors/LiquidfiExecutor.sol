// SPDX-License-Identifier: LicenseRef-Fynd-License-1.1
pragma solidity ^0.8.26;

import {LowLevelCall} from "@openzeppelin/contracts/utils/LowLevelCall.sol";
import {IExecutor} from "@interfaces/IExecutor.sol";
import {TransferManager} from "../TransferManager.sol";
import {ETH_ADDRESS} from "../../lib/NativeETH.sol";

/// @dev PancakeSwap LiquidFi's entry (`LiquidFiEntry`, a beacon proxy at the
///      same address on BSC and Base). The function swaps the entry's whole
///      balance of `fromToken` and pays `toToken` from the venue's vault to
///      `receiver`. `data` is a discount voucher's `pricingData`, or empty for
///      the standard price.
interface ILiquidfiEntry {
    function swapWithContractBalance(
        address fromToken,
        address toToken,
        uint256 minAmountOut,
        address receiver,
        bytes calldata data
    ) external returns (uint256 fromAmount, uint256 toAmount);
}

/// @dev The errors LiquidFi's pricing contract raises for a discount voucher
/// it refuses (verified `ILiquidFiPricing`). A revoked voucher reverts with
/// `VoucherAlreadyUsed`.
interface ILiquidfiVoucherErrors {
    error DiscountExpired();
    error DiscountExceedsCap();
    error DiscountCallerMismatch();
    error DiscountOriginMismatch();
    error DiscountTokenMismatch();
    error VoucherAlreadyUsed();
    error SingleUseVoucherRequiresOrigin();
    error InvalidDiscountSignature();
}

/// @title LiquidfiExecutor
/// @notice Swaps through LiquidFi's entry, which the TychoRouter funds with the
/// input before this executor runs.
/// @dev The venue reverts a swap past its capacity instead of filling part of
/// it, and reverts one that pays nothing, so the swap carries no minimum of its
/// own: the route's `minAmountOut` is the price check.
///
/// Data, at least 40 bytes: tokenIn (20) | tokenOut (20) | pricingData (rest,
/// forwarded unchanged as the entry's `data`; empty for the standard price).
///
/// A discount voucher is optional: when the venue refuses the one a swap
/// carries (expired in flight, revoked, signed by a signer it no longer trusts,
/// above a lowered cap), the swap is made again at the standard price instead
/// of reverting the route, and `LiquidfiVoucherRefused` records why. The
/// refused attempt reverts inside the entry, so the input is still there for
/// the second one. Any other revert, such as one past the pair's capacity or on
/// an expired price, reverts the swap as it is.
contract LiquidfiExecutor is IExecutor {
    error LiquidfiExecutor__InvalidDataLength();
    error LiquidfiExecutor__InvalidToken();
    error LiquidfiExecutor__ZeroAmount();
    error LiquidfiExecutor__ZeroAddress();

    /// @notice The venue refused a swap's discount voucher with the error
    ///         `reason`, and the swap was made again at the standard price.
    ///         Emitted from the router's address, since the router
    ///         delegatecalls swap.
    event LiquidfiVoucherRefused(bytes4 indexed reason);

    ILiquidfiEntry public immutable liquidfiEntry;

    /// @param liquidfiEntry_ LiquidFi's entry on the deployment chain.
    constructor(address liquidfiEntry_) {
        if (liquidfiEntry_ == address(0)) {
            revert LiquidfiExecutor__ZeroAddress();
        }
        liquidfiEntry = ILiquidfiEntry(liquidfiEntry_);
    }

    /// @inheritdoc IExecutor
    function fundsExpectedAddress(bytes calldata)
        external
        view
        returns (address)
    {
        return address(liquidfiEntry);
    }

    /// @inheritdoc IExecutor
    // slither-disable-next-line locked-ether IExecutor is payable for delegatecall from the router; LiquidFi swaps use ERC20s only.
    function swap(uint256 amountIn, bytes calldata data, address receiver)
        external
        payable
    {
        if (amountIn == 0) revert LiquidfiExecutor__ZeroAmount();
        (address tokenIn, address tokenOut) = _decodeTokens(data);
        bytes calldata voucher = data[40:];
        // slither-disable-next-line unused-return The Dispatcher derives the output from balance diffs, not from return values.
        try liquidfiEntry.swapWithContractBalance(
            tokenIn, tokenOut, 0, receiver, voucher
        ) {}
        catch (bytes memory reason) {
            bytes4 refusal = _voucherRefusal(reason);
            if (refusal == bytes4(0)) {
                LowLevelCall.bubbleRevert(reason);
            }
            // slither-disable-next-line reentrancy-events Reentrancy cannot happen: every router entry point is nonReentrant.
            emit LiquidfiVoucherRefused(refusal);
            // slither-disable-next-line unused-return The Dispatcher derives the output from balance diffs, not from return values.
            liquidfiEntry.swapWithContractBalance(
                tokenIn, tokenOut, 0, receiver, ""
            );
        }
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
        (tokenIn, tokenOut) = _decodeTokens(data);
        return (
            TransferManager.TransferType.Transfer,
            address(liquidfiEntry),
            tokenIn,
            tokenOut,
            false
        );
    }

    /// @dev The error selector of `reason` when it is one of the venue's
    /// voucher refusals, which take no arguments; zero otherwise.
    function _voucherRefusal(bytes memory reason)
        internal
        pure
        returns (bytes4)
    {
        if (reason.length != 4) return bytes4(0);
        // forge-lint: disable-next-line(unsafe-typecast) reason is exactly 4 bytes, checked above.
        bytes4 selector = bytes4(reason);
        bool refused =
            selector == ILiquidfiVoucherErrors.DiscountExpired.selector
                || selector
                    == ILiquidfiVoucherErrors.DiscountExceedsCap.selector
                || selector
                    == ILiquidfiVoucherErrors.DiscountCallerMismatch.selector
                || selector
                    == ILiquidfiVoucherErrors.DiscountOriginMismatch.selector
                || selector
                    == ILiquidfiVoucherErrors.DiscountTokenMismatch.selector
                || selector
                    == ILiquidfiVoucherErrors.VoucherAlreadyUsed.selector
                || selector
                    == ILiquidfiVoucherErrors.SingleUseVoucherRequiresOrigin
                        .selector
                || selector
                    == ILiquidfiVoucherErrors.InvalidDiscountSignature.selector;
        return refused ? selector : bytes4(0);
    }

    function _decodeTokens(bytes calldata data)
        internal
        pure
        returns (address tokenIn, address tokenOut)
    {
        if (data.length < 40) {
            revert LiquidfiExecutor__InvalidDataLength();
        }
        tokenIn = address(bytes20(data[0:20]));
        tokenOut = address(bytes20(data[20:40]));
        if (
            tokenIn == tokenOut || tokenIn == address(0)
                || tokenOut == address(0) || tokenIn == ETH_ADDRESS
                || tokenOut == ETH_ADDRESS
        ) {
            revert LiquidfiExecutor__InvalidToken();
        }
    }
}
