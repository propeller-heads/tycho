// SPDX-License-Identifier: LicenseRef-Fynd-License-1.1
pragma solidity ^0.8.26;

import {IExecutor} from "@interfaces/IExecutor.sol";
import {ICallback} from "@interfaces/ICallback.sol";
import {ICore} from "@ekubo-v3/interfaces/ICore.sol";
import {
    IFlashAccountant,
    ILocker
} from "@ekubo-v3/interfaces/IFlashAccountant.sol";
import {FlashAccountantLib} from "@ekubo-v3/libraries/FlashAccountantLib.sol";
import {NATIVE_TOKEN_ADDRESS} from "@ekubo-v3/math/constants.sol";
import {PoolBalanceUpdate} from "@ekubo-v3/types/poolBalanceUpdate.sol";
import {SafeTransferLib} from "@solady/utils/SafeTransferLib.sol";
import {LibCall} from "@solady/utils/LibCall.sol";
import {SafeCastLib} from "@solady/utils/SafeCastLib.sol";
import {TransferManager} from "../../TransferManager.sol";
import {ETH_ADDRESS} from "../../../lib/NativeETH.sol";
import {CORE, CORE_ADDRESS} from "./EkuboV3Executor.sol";

using FlashAccountantLib for ICore;

error EkuboV3LimitOrdersExecutor__ZeroLimitOrdersAddress();
error EkuboV3LimitOrdersExecutor__InvalidDataLength();
error EkuboV3LimitOrdersExecutor__NoOutput();
error EkuboV3LimitOrdersExecutor__CoreOnly();
error EkuboV3LimitOrdersExecutor__UnknownCallback();

/// Takes resting orders from an Ekubo V3 limit order book (`LimitOrders`, a
/// constructor immutable).
///
/// The book holds no tokens: its orders are saved balances in Core, and a take
/// is an action forwarded to it through `Core.forward` inside a lock of the
/// router. The executor follows `EkuboV3Executor`'s settlement: it locks Core,
/// and in the callback takes, pays Core the input the Dispatcher transferred
/// and withdraws the output to the receiver.
///
/// A take walks the levels from `startLevel` to `limitLevel` of the side that
/// sells `tokenOut`, the best price first, and fills at each level's price.
/// The swap is an exact input the book consumes in full (`consumeAll`): what
/// is left of the input once it pays for no more whole unit at the level the
/// take ends in stays with the book, so the take charges exactly `amountIn`.
/// An input the levels of the window cannot use up is not charged by the
/// book, and Core then reverts the lock on the debt the payment leaves, so a
/// swap fills its whole input or reverts. The executor also reverts if the
/// input no longer buys a single unit at the best available level.
///
/// Swap data: tokenIn(20) | tokenOut(20) | startLevel(int24) |
/// limitLevel(int24), with `ETH_ADDRESS` for the native token.
contract EkuboV3LimitOrdersExecutor is IExecutor, ICallback {
    /// The book this executor takes from. Core only forwards to the address
    /// the locker names, and the book only accepts calls from its Core.
    address public immutable limitOrders;

    uint256 private constant _SWAP_DATA_LEN = 46;

    // `TakeParameters`, the word a take is described by: amount (int128, bits
    // 255..128, positive for an exact input), consumeAll (bit 49), isToken1
    // (bit 48, whether the amount is in token1), startLevel (int24, bits
    // 47..24) and limitLevel (int24, bits 23..0).
    uint256 private constant _TAKE_AMOUNT_SHIFT = 128;
    uint256 private constant _TAKE_CONSUME_ALL = 1 << 49;
    uint256 private constant _TAKE_IS_TOKEN1 = 1 << 48;

    constructor(address limitOrders_) {
        if (limitOrders_ == address(0)) {
            revert EkuboV3LimitOrdersExecutor__ZeroLimitOrdersAddress();
        }
        limitOrders = limitOrders_;
    }

    modifier coreOnly() {
        if (msg.sender != CORE_ADDRESS) {
            revert EkuboV3LimitOrdersExecutor__CoreOnly();
        }
        _;
    }

    function getTransferData(bytes calldata data)
        external
        pure
        returns (
            TransferManager.TransferType transferType,
            address receiver,
            address tokenIn,
            address tokenOut,
            bool outputToRouter
        )
    {
        (tokenIn, tokenOut) = _decodeTokens(data);
        // Core is paid during the lock callback, and pays the output to the
        // swap's receiver itself.
        transferType = TransferManager.TransferType.None;
        receiver = address(0);
        outputToRouter = false;
    }

    function fundsExpectedAddress(
        bytes calldata /* data */
    )
        external
        view
        returns (address receiver)
    {
        // Callback-based protocol: funds stay in the router between swaps.
        return msg.sender;
    }

    // slither-disable-next-line locked-ether The router delegatecalls swap, so any ETH it receives is held by the router.
    function swap(uint256 amountIn, bytes calldata data, address receiver)
        external
        payable
    {
        (address tokenIn,) = _decodeTokens(data);
        // startPayments has to be called before the input reaches Core, which
        // happens in the callback.
        // slither-disable-next-line unused-return startPayments returns token balances the executor does not need.
        LibCall.callContract(
            CORE_ADDRESS,
            abi.encodeWithSelector(
                IFlashAccountant.startPayments.selector, _ekuboToken(tokenIn)
            )
        );

        // A take names its amount as an int128.
        // slither-disable-next-line unused-return The Dispatcher derives the output from balance diffs, not from return values.
        LibCall.callContract(
            CORE_ADDRESS,
            abi.encodePacked(
                IFlashAccountant.lock.selector,
                SafeCastLib.toInt128(amountIn),
                bytes20(receiver),
                data
            )
        );
    }

    function handleCallback(bytes calldata raw) public returns (bytes memory) {
        verifyCallback(raw);

        // Without selector and locker id
        _locked(raw[36:]);
        return "";
    }

    function verifyCallback(bytes calldata raw) public view coreOnly {
        bytes4 selector = bytes4(raw[:4]);
        if (selector != ILocker.locked_6416899205.selector) {
            revert EkuboV3LimitOrdersExecutor__UnknownCallback();
        }
    }

    function getCallbackTransferData(
        bytes calldata, /* data */
        address tokenIn,
        address /* caller */
    )
        external
        pure
        returns (TransferManager.TransferType transferType, address receiver)
    {
        receiver = CORE_ADDRESS;

        if (tokenIn == ETH_ADDRESS) {
            // Native ETH: Dispatcher updates delta accounting; actual transfer
            // happens inside _pay() via safeTransferETH.
            transferType = TransferManager.TransferType.TransferNativeInExecutor;
        } else {
            transferType = TransferManager.TransferType.Transfer;
        }
    }

    /// @dev `lockData` is what `swap` passed to the lock: amountIn(16) |
    /// receiver(20) | swap data.
    function _locked(bytes calldata lockData) private {
        uint128 amountIn = uint128(bytes16(lockData[0:16]));
        address receiver = address(bytes20(lockData[16:36]));
        address tokenIn = _ekuboToken(address(bytes20(lockData[36:56])));
        address tokenOut = _ekuboToken(address(bytes20(lockData[56:76])));
        // startLevel and limitLevel, already laid out as the low 48 bits of
        // the take's parameters.
        uint256 levels = uint48(bytes6(lockData[76:82]));

        // The book's tokens are sorted. The taker pays token1 to take the
        // asks, which sell token0, and token0 to take the bids.
        bool isToken1 = tokenIn > tokenOut;
        (address token0, address token1) =
            isToken1 ? (tokenOut, tokenIn) : (tokenIn, tokenOut);

        // `swap` packed amountIn with toInt128, so the amount is positive: an
        // exact input.
        uint256 takeParameters = (uint256(amountIn) << _TAKE_AMOUNT_SHIFT)
            | _TAKE_CONSUME_ALL | (isToken1 ? _TAKE_IS_TOKEN1 : 0) | levels;

        // The book checks the tokens and levels, and reports what the locker
        // owes (positive) and is owed (negative) of each token.
        PoolBalanceUpdate update = abi.decode(
            CORE.forward(
                limitOrders, abi.encode(token0, token1, takeParameters)
            ),
            (PoolBalanceUpdate)
        );

        int128 owed = -(isToken1 ? update.delta0() : update.delta1());
        // With consumeAll the book can charge the input for zero output.
        // A split's other legs could still meet the router's minimum.
        if (owed <= 0) revert EkuboV3LimitOrdersExecutor__NoOutput();

        _pay(tokenIn, amountIn);
        // Core reverts the lock unless what was paid and withdrawn settles
        // exactly what the take recorded.
        // forge-lint: disable-next-line(unsafe-typecast) The check above requires owed to be positive.
        CORE.withdraw(tokenOut, receiver, uint128(owed));
    }

    function _pay(address token, uint128 amount) private {
        if (token == NATIVE_TOKEN_ADDRESS) {
            // forge-lint: disable-next-line(arbitrary-send-eth) CORE_ADDRESS is a file-level constant.
            SafeTransferLib.safeTransferETH(CORE_ADDRESS, amount);
            return;
        }
        // slither-disable-next-line unused-return completePayments returns the payment, which Core has already credited.
        LibCall.callContract(
            CORE_ADDRESS,
            abi.encodeWithSelector(
                IFlashAccountant.completePayments.selector, token
            )
        );
    }

    function _decodeTokens(bytes calldata data)
        private
        pure
        returns (address tokenIn, address tokenOut)
    {
        if (data.length != _SWAP_DATA_LEN) {
            revert EkuboV3LimitOrdersExecutor__InvalidDataLength();
        }
        tokenIn = address(bytes20(data[0:20]));
        tokenOut = address(bytes20(data[20:40]));
    }

    /// @dev Swap data names the native token `ETH_ADDRESS`; Ekubo V3 names it
    /// the zero address.
    function _ekuboToken(address token) private pure returns (address) {
        return token == ETH_ADDRESS ? NATIVE_TOKEN_ADDRESS : token;
    }
}
