// SPDX-License-Identifier: LicenseRef-Fynd-License-1.1
pragma solidity ^0.8.26;

import {IExecutor} from "@interfaces/IExecutor.sol";
import {TransferManager} from "../TransferManager.sol";
import {ETH_ADDRESS} from "../../lib/NativeETH.sol";
import {HanjiOrders, IHanjiOrderbook} from "./HanjiOrders.sol";

/// @notice Executes exact-input swaps on a Hanji proxy orderbook: selling token X (the base) with
///         `placeOrder` and buying it with `placeMarketOrderWithTargetValue`.
/// @dev Data is the proxy orderbook, the token in and the token out (20 bytes each, ETH_ADDRESS
///      for native ETH). The caller chooses the orderbook, so the executor trusts its `getConfig()`
///      with nothing that moves the router's funds: the tokens and whether the input is native
///      come from the data alone, and both `getTransferData` and `swap` revert unless the config
///      names the same pair (with native ETH on the side the data has it). The config only
///      supplies the input's scaling and the direction. The orderbook pulls what it fills from the
///      router, which approves it (`ProtocolWillDebit`), or takes native ETH as `msg.value`, and
///      sends the output to its caller, the router.
///
///      The order and its fill checks are `HanjiOrders`'. The executor runs by delegatecall, so
///      the input the orderbook does not spend stays at the router, where the user loses it,
///      within the bound `HanjiOrders` states.
contract HanjiExecutor is IExecutor {
    error HanjiExecutor__InvalidDataLength();
    error HanjiExecutor__ZeroOrderbook();

    /// @dev One swap as the data and the orderbook's config describe it.
    struct Swap {
        address tokenIn;
        address tokenOut;
        HanjiOrders.Order order;
    }

    /// @inheritdoc IExecutor
    function fundsExpectedAddress(bytes calldata)
        external
        view
        returns (address)
    {
        return msg.sender;
    }

    /// @inheritdoc IExecutor
    function swap(uint256 amountIn, bytes calldata data, address)
        external
        payable
    {
        HanjiOrders.Order memory o = _decodeData(data).order;
        HanjiOrders.fill(o, HanjiOrders.toUnits(o, amountIn));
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
        Swap memory s = _decodeData(data);
        transferType = s.tokenIn == ETH_ADDRESS
            ? TransferManager.TransferType.TransferNativeInExecutor
            : TransferManager.TransferType.ProtocolWillDebit;
        receiver = address(s.order.orderbook);
        tokenIn = s.tokenIn;
        tokenOut = s.tokenOut;
        outputToRouter = true;
    }

    /// @dev The swap the data describes, checked against the orderbook's config: the data's pair
    ///      must be the market's, in either direction, with native ETH on the same side.
    function _decodeData(bytes calldata data)
        internal
        view
        returns (Swap memory s)
    {
        if (data.length != 60) revert HanjiExecutor__InvalidDataLength();
        IHanjiOrderbook orderbook = IHanjiOrderbook(address(bytes20(data[:20])));
        s.tokenIn = address(bytes20(data[20:40]));
        s.tokenOut = address(bytes20(data[40:60]));
        if (address(orderbook) == address(0)) {
            revert HanjiExecutor__ZeroOrderbook();
        }
        s.order =
            HanjiOrders.order(orderbook, s.tokenIn, s.tokenOut, ETH_ADDRESS);
        // The transfer type follows the data's ETH_ADDRESS and the native value the config: a
        // config that lists ETH_ADDRESS as an ERC20 would make them disagree.
        if (
            (s.tokenIn == ETH_ADDRESS) != s.order.nativeIn
                || (s.tokenOut == ETH_ADDRESS) != s.order.nativeOut
        ) {
            revert HanjiOrders.HanjiOrders__InvalidConfig();
        }
    }
}
