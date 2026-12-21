// SPDX-License-Identifier: LicenseRef-Fynd-License-1.1
pragma solidity ^0.8.26;

import {IExecutor} from "@interfaces/IExecutor.sol";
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

/// @dev The minimum output every Tycho call passes to ElFomoFi's router: one
/// unit, so a swap that pays nothing reverts. The route's `minAmountOut` is the
/// price check, as for the other pAMMs.
uint256 constant ELFOMOFI_MIN_AMOUNT_OUT = 1;

/// @title ElfomofiExecutor
/// @notice Swaps through ElFomoFi's router, which the TychoRouter funds with
/// the input before this executor runs.
/// @dev The venue pays at most the output at the end of its book and keeps the
/// whole input, so an input past the end of the book buys nothing more. The
/// solver sizes each swap within the book's limit; the route's `minAmountOut`
/// covers an input that grows past it, or a book that shrinks, before the swap
/// lands.
///
/// Data, 40 bytes: tokenIn (20) | tokenOut (20).
contract ElfomofiExecutor is IExecutor {
    error ElfomofiExecutor__InvalidDataLength();
    error ElfomofiExecutor__InvalidToken();
    error ElfomofiExecutor__ZeroAmount();
    error ElfomofiExecutor__ZeroAddress();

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
        (address tokenIn, address tokenOut) = _decode(data);
        elfomofiRouter.swapWithContractBalance(
            tokenIn, tokenOut, ELFOMOFI_MIN_AMOUNT_OUT, receiver, PARTNER_ID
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
        (tokenIn, tokenOut) = _decode(data);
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
        returns (address tokenIn, address tokenOut)
    {
        if (data.length != 40) {
            revert ElfomofiExecutor__InvalidDataLength();
        }
        tokenIn = address(bytes20(data[0:20]));
        tokenOut = address(bytes20(data[20:40]));
        if (
            tokenIn == tokenOut || tokenIn == address(0)
                || tokenOut == address(0) || tokenIn == ETH_ADDRESS
                || tokenOut == ETH_ADDRESS
        ) {
            revert ElfomofiExecutor__InvalidToken();
        }
    }
}
