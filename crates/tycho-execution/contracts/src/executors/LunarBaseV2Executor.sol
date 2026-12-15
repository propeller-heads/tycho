// SPDX-License-Identifier: LicenseRef-Fynd-License-1.1
pragma solidity ^0.8.26;

import {IExecutor} from "@interfaces/IExecutor.sol";
import {TransferManager} from "../TransferManager.sol";
import {ETH_ADDRESS} from "../../lib/NativeETH.sol";

interface ILunarBaseV2 {
    struct ExactInputParams {
        address assetIn;
        address assetOut;
        address recipient;
        uint256 amountIn;
        uint256 amountOutMinimum;
        uint256 deadline;
    }

    function cash() external view returns (address);
    function laneId(address asset) external view returns (uint64);
    function swapExactIn(ExactInputParams calldata params)
        external
        payable
        returns (uint256 amountOut);
}

error LunarBaseV2Executor__InvalidCore();
error LunarBaseV2Executor__InvalidDataLength();
error LunarBaseV2Executor__InvalidPair();
error LunarBaseV2Executor__InvalidLane();

/// @notice Exact-input swaps on a single LunarBase V2 core.
/// @dev Data: laneId (8 bytes) | tokenIn (20) | tokenOut (20).
/// The router and the core both use ETH_ADDRESS for native BNB.
contract LunarBaseV2Executor is IExecutor {
    uint256 internal constant DATA_LENGTH = 48;
    ILunarBaseV2 internal immutable _core;
    address internal immutable _cash;

    constructor(address core) {
        if (core == address(0)) revert LunarBaseV2Executor__InvalidCore();
        _core = ILunarBaseV2(core);
        _cash = ILunarBaseV2(core).cash();
    }

    function fundsExpectedAddress(bytes calldata)
        external
        view
        returns (address)
    {
        return msg.sender;
    }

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
        (tokenIn, tokenOut) = _decodeData(data);
        if (tokenIn == ETH_ADDRESS) {
            transferType = TransferManager.TransferType.TransferNativeInExecutor;
            receiver = address(0);
        } else {
            transferType = TransferManager.TransferType.ProtocolWillDebit;
            receiver = address(_core);
        }
        outputToRouter = false;
    }

    function swap(uint256 amountIn, bytes calldata data, address receiver)
        external
        payable
    {
        (address tokenIn, address tokenOut) = _decodeData(data);
        // The router enforces the route minimum. In a multi-hop swap msg.value
        // can differ from the exact input of this hop.
        // slither-disable-next-line unused-return The Dispatcher measures the receiver's balance delta.
        _core.swapExactIn{value: tokenIn == ETH_ADDRESS ? amountIn : 0}(
            ILunarBaseV2.ExactInputParams({
                assetIn: tokenIn,
                assetOut: tokenOut,
                recipient: receiver,
                amountIn: amountIn,
                amountOutMinimum: 0,
                deadline: block.timestamp
            })
        );
    }

    function _decodeData(bytes calldata data)
        internal
        view
        returns (address tokenIn, address tokenOut)
    {
        if (data.length != DATA_LENGTH) {
            revert LunarBaseV2Executor__InvalidDataLength();
        }
        uint64 lane = uint64(bytes8(data[:8]));
        tokenIn = address(bytes20(data[8:28]));
        tokenOut = address(bytes20(data[28:48]));
        if (
            tokenIn == address(0) || tokenOut == address(0)
                || (tokenIn == _cash) == (tokenOut == _cash)
        ) {
            revert LunarBaseV2Executor__InvalidPair();
        }
        address asset = tokenIn == _cash ? tokenOut : tokenIn;
        if (_core.laneId(asset) != lane) {
            revert LunarBaseV2Executor__InvalidLane();
        }
    }
}
