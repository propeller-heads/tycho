// SPDX-License-Identifier: LicenseRef-Fynd-License-1.1
pragma solidity ^0.8.26;

import {IExecutor} from "@interfaces/IExecutor.sol";
import {TransferManager} from "../TransferManager.sol";
import {SafeCast} from "@openzeppelin/contracts/utils/math/SafeCast.sol";

/// @dev The UniPool V3 pair's swap entry and token getter. Pairs are beacon proxies the factory
/// creates: `getTransferData` asks the factory's `isPair` before reading a pair's tokens.
interface IUniPoolV3Pair {
    struct SwapParams {
        uint128 amountIn;
        uint128 amountOut;
        bool isToken0Out;
        address to;
        bytes callBackData;
    }

    function swapWithHint(SwapParams calldata params, uint16 kStar)
        external
        returns (uint128 amountOut);

    function getTokens() external view returns (address token0, address token1);
}

interface IUniPoolV3Factory {
    function isPair(address pair) external view returns (bool);
}

error UniPoolV3Executor__InvalidDataLength();
error UniPoolV3Executor__InvalidPair(address pair);
error UniPoolV3Executor__ZeroFactory();

/// @notice Swaps through a UniPool V3 pair.
/// @dev The pair pays the output to the receiver, then pulls the input from its caller with
/// `transferFrom`: the router (which delegatecalls this executor) declares no
/// `IUniPoolSwapCallback`, so the pair never calls back, and a balance pushed before the call is
/// not counted (the pair measures its balance around its own pull). Hence `ProtocolWillDebit`.
/// Swap data: `[pair: 20][isToken0Out: 1][kStar: 2]`. `kStar` is the pair's hint: how many of the
/// ticks holding orders on the swap's path the swap fills, leaving out those whose price the pair's
/// price has already reached or passed, which it fills first (the pair's `quoteSwapPlan` returns
/// it). It changes the gas, never the output nor the state, and 0 asks the pair to search.
contract UniPoolV3Executor is IExecutor {
    uint256 private constant _DATA_LENGTH = 23;

    /// @notice The factory whose pairs this executor swaps through.
    address public immutable factory;

    constructor(address factory_) {
        if (factory_ == address(0)) revert UniPoolV3Executor__ZeroFactory();
        factory = factory_;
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
        (address pair, bool isToken0Out, uint16 kStar) = _decodeData(data);
        // slither-disable-next-line unused-return The Dispatcher derives the output from balance diffs, not from return values.
        IUniPoolV3Pair(pair)
            .swapWithHint(
                IUniPoolV3Pair.SwapParams({
                    amountIn: SafeCast.toUint128(amountIn),
                    amountOut: 0,
                    isToken0Out: isToken0Out,
                    to: receiver,
                    callBackData: ""
                }),
                kStar
            );
    }

    /// @dev The tokens come from the pair, which the factory must have created: the router
    /// approves the returned receiver for the returned input token before the swap.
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
        (address pair, bool isToken0Out,) = _decodeData(data);
        if (!IUniPoolV3Factory(factory).isPair(pair)) {
            revert UniPoolV3Executor__InvalidPair(pair);
        }
        (address token0, address token1) = IUniPoolV3Pair(pair).getTokens();
        (tokenIn, tokenOut) = isToken0Out ? (token1, token0) : (token0, token1);
        transferType = TransferManager.TransferType.ProtocolWillDebit;
        receiver = pair;
        outputToRouter = false;
    }

    function _decodeData(bytes calldata data)
        internal
        pure
        returns (address pair, bool isToken0Out, uint16 kStar)
    {
        if (data.length != _DATA_LENGTH) {
            revert UniPoolV3Executor__InvalidDataLength();
        }
        pair = address(bytes20(data[0:20]));
        isToken0Out = data[20] != 0;
        kStar = uint16(bytes2(data[21:23]));
    }
}
