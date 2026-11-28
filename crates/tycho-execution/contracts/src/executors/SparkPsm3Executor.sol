// SPDX-License-Identifier: LicenseRef-Fynd-License-1.1
pragma solidity ^0.8.26;

import {IExecutor} from "@interfaces/IExecutor.sol";
import {TransferManager} from "../TransferManager.sol";

error SparkPsm3Executor__InvalidDataLength();
error SparkPsm3Executor__InvalidAsset();
error SparkPsm3Executor__UnhandledAsset();

/// The subset of Spark's PSM3 (sparkdotfi/spark-psm, src/PSM3.sol) the executor uses.
interface IPSM3 {
    function usdc() external view returns (address);
    function usds() external view returns (address);
    function susds() external view returns (address);
    function swapExactIn(
        address assetIn,
        address assetOut,
        uint256 amountIn,
        uint256 minAmountOut,
        address receiver,
        uint256 referralCode
    ) external returns (uint256 amountOut);
}

/// Swaps through one Spark PSM3 instance, which trades USDC, USDS and sUSDS in all six
/// directions: USDC and USDS one to one after decimal scaling, and sUSDS at the rate the PSM reads
/// from its rate provider.
///
/// Each chain deploys the executor with its one PSM, so the swap data does not name it; the
/// encoder relies on the per-chain executor config to route `spark_psm3` here. The constructor
/// reads the PSM's three tokens and stores them as immutables. The swap data is two bytes, the
/// `Asset` of the token in and of the token out, whose ordinals are the positions of the tokens in
/// the indexed component's token list. The PSM, the tokens and the approved spender never come
/// from the swap data; the only address the router passes on is the receiver of the output.
///
/// The PSM pulls the input with `transferFrom(msg.sender)`, so the router approves the PSM
/// (`ProtocolWillDebit`) and nothing can be transferred in first. It pays the output to the
/// receiver it is given.
contract SparkPsm3Executor is IExecutor {
    enum Asset {
        Usdc,
        Usds,
        Susds
    }

    // asset in (1) + asset out (1)
    uint256 private constant _DATA_LENGTH = 2;

    IPSM3 private immutable _psm;
    address private immutable _usdc;
    address private immutable _usds;
    address private immutable _susds;

    constructor(address psm_) {
        _psm = IPSM3(psm_);
        _usdc = _psm.usdc();
        _usds = _psm.usds();
        _susds = _psm.susds();
    }

    function fundsExpectedAddress(
        bytes calldata /* data */
    )
        external
        view
        returns (address receiver)
    {
        return msg.sender;
    }

    // slither-disable-next-line locked-ether The router delegatecalls swap, so any ETH it receives is held by the router.
    function swap(uint256 amountIn, bytes calldata data, address receiver)
        external
        payable
    {
        (Asset assetIn, Asset assetOut) = _decodeData(data);
        // A zero minimum: the router checks the route's minimum output. The PSM fills the whole
        // input or reverts.
        // slither-disable-next-line unused-return The Dispatcher derives the output from balance diffs, not from return values.
        _psm.swapExactIn(
            _token(assetIn), _token(assetOut), amountIn, 0, receiver, 0
        );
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
        (Asset assetIn, Asset assetOut) = _decodeData(data);
        transferType = TransferManager.TransferType.ProtocolWillDebit;
        receiver = address(_psm);
        tokenIn = _token(assetIn);
        tokenOut = _token(assetOut);
        outputToRouter = false;
    }

    function _token(Asset asset) internal view returns (address) {
        if (asset == Asset.Usdc) return _usdc;
        if (asset == Asset.Usds) return _usds;
        if (asset == Asset.Susds) return _susds;
        // Unreachable while `_asset` bounds-checks against `type(Asset).max`: a variant added to
        // `Asset` without a branch here.
        revert SparkPsm3Executor__UnhandledAsset();
    }

    function _decodeData(bytes calldata data)
        internal
        pure
        returns (Asset assetIn, Asset assetOut)
    {
        if (data.length != _DATA_LENGTH) {
            revert SparkPsm3Executor__InvalidDataLength();
        }
        assetIn = _asset(uint8(data[0]));
        assetOut = _asset(uint8(data[1]));
    }

    function _asset(uint8 raw) internal pure returns (Asset) {
        if (raw > uint8(type(Asset).max)) {
            revert SparkPsm3Executor__InvalidAsset();
        }
        return Asset(raw);
    }
}
