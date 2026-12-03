// SPDX-License-Identifier: LicenseRef-Fynd-License-1.1
pragma solidity ^0.8.26;

import {IExecutor} from "@interfaces/IExecutor.sol";
import {
    IUniswapV2Pair
} from "@uniswap-v2/contracts/interfaces/IUniswapV2Pair.sol";
import {TransferManager} from "../TransferManager.sol";

error DodoAmmV2Executor__InvalidDataLength();
error DodoAmmV2Executor__InvalidTarget();
error DodoAmmV2Executor__InsufficientLiquidity();
error DodoAmmV2Executor__ZeroFactory();
error DodoAmmV2Executor__ZeroInitCodeHash();

/// @title DodoAmmV2Executor
/// @notice Swaps on a DODO AMM V2 pair: a Uniswap V2 pair whose fee (`feeRate`, in basis points)
/// is set per pair when the factory creates it.
/// @dev Follows UniswapV2Executor's flow: the router transfers the input to the pair, and the
/// executor asks the pair for the Uniswap V2 formula's output, sent straight to the receiver.
/// The fee comes from the swap data instead of an immutable. The executor checks that the pair
/// is the factory's CREATE2 address for the two tokens and that fee. The factory salts each pair
/// with `keccak256(abi.encodePacked(token0, token1, feeRate))` and sets `feeRate` only in
/// `createPair` (DODOEX/Uniswap-v2-core commit 54887d9f, UniswapV2Factory.sol:23-40; the pair's
/// `setFeeRate` is `onlyFactory`, UniswapV2Pair.sol:85-89). So a pair that verifies proves the
/// data's fee is the pair's fee. The factory is unverified on Sourcify; `initCodeHash` and
/// `testPairForMatchesFactory` tie the deployed factory to that source.
contract DodoAmmV2Executor is IExecutor {
    // pool (20) + tokenIn (20) + tokenOut (20) + feeBps (2)
    uint256 private constant _DATA_LENGTH = 62;
    uint256 private constant _BPS_DENOMINATOR = 10000;

    /// @notice The DODO AMM V2 factory whose pairs this executor swaps on.
    address public immutable factory;
    /// @notice keccak256 of the pair creation code the factory deploys with CREATE2.
    bytes32 public immutable initCodeHash;

    constructor(address factory_, bytes32 initCodeHash_) {
        if (factory_ == address(0)) {
            revert DodoAmmV2Executor__ZeroFactory();
        }
        if (initCodeHash_ == bytes32(0)) {
            revert DodoAmmV2Executor__ZeroInitCodeHash();
        }
        factory = factory_;
        initCodeHash = initCodeHash_;
    }

    function fundsExpectedAddress(bytes calldata data)
        external
        pure
        returns (address receiver)
    {
        if (data.length != _DATA_LENGTH) {
            revert DodoAmmV2Executor__InvalidDataLength();
        }
        return address(bytes20(data[0:20]));
    }

    // slither-disable-next-line locked-ether The router delegatecalls swap, so any ETH it receives is held by the router.
    function swap(uint256 amountIn, bytes calldata data, address receiver)
        external
        payable
    {
        (address target, address tokenIn, address tokenOut, uint16 feeBps) =
            _decodeData(data);

        bool zeroForOne = tokenIn < tokenOut;
        (address token0, address token1) =
            zeroForOne ? (tokenIn, tokenOut) : (tokenOut, tokenIn);
        if (target != _pairFor(token0, token1, feeBps)) {
            revert DodoAmmV2Executor__InvalidTarget();
        }

        _swap(IUniswapV2Pair(target), amountIn, zeroForOne, feeBps, receiver);
    }

    function _swap(
        IUniswapV2Pair pool,
        uint256 amountIn,
        bool zeroForOne,
        uint256 feeBps,
        address receiver
    ) internal {
        // slither-disable-next-line unused-return Pricing needs only the reserves, not their timestamp.
        (uint112 reserve0, uint112 reserve1,) = pool.getReserves();
        uint112 reserveIn = zeroForOne ? reserve0 : reserve1;
        uint112 reserveOut = zeroForOne ? reserve1 : reserve0;

        uint256 calculatedAmount =
            _getAmountOut(amountIn, reserveIn, reserveOut, feeBps);

        if (zeroForOne) {
            pool.swap(0, calculatedAmount, receiver, "");
        } else {
            pool.swap(calculatedAmount, 0, receiver, "");
        }
    }

    /// @dev The factory's CREATE2 address for the sorted tokens and the fee.
    function _pairFor(address token0, address token1, uint256 feeBps)
        internal
        view
        returns (address)
    {
        bytes32 salt = keccak256(abi.encodePacked(token0, token1, feeBps));
        return address(
            uint160(
                uint256(
                    keccak256(
                        abi.encodePacked(hex"ff", factory, salt, initCodeHash)
                    )
                )
            )
        );
    }

    function _decodeData(bytes calldata data)
        internal
        pure
        returns (
            address target,
            address tokenIn,
            address tokenOut,
            uint16 feeBps
        )
    {
        if (data.length != _DATA_LENGTH) {
            revert DodoAmmV2Executor__InvalidDataLength();
        }
        target = address(bytes20(data[0:20]));
        tokenIn = address(bytes20(data[20:40]));
        tokenOut = address(bytes20(data[40:60]));
        feeBps = uint16(bytes2(data[60:62]));
    }

    /// @dev The pair's exact-input output: Uniswap V2's formula with `feeBps` in place of 30.
    /// Reverts `DodoAmmV2Executor__InsufficientLiquidity` if either reserve is 0, and underflows
    /// for a fee above 10000. It keeps its own copy of `UniswapV2Math.getAmountOut`: calling the
    /// library after this zero-reserve check costs about 70 gas more per swap.
    function _getAmountOut(
        uint256 amountIn,
        uint112 reserveIn,
        uint112 reserveOut,
        uint256 feeBps
    ) internal pure returns (uint256 amount) {
        require(
            reserveIn > 0 && reserveOut > 0,
            DodoAmmV2Executor__InsufficientLiquidity()
        );
        uint256 amountInWithFee = amountIn * (_BPS_DENOMINATOR - feeBps);
        uint256 numerator = amountInWithFee * uint256(reserveOut);
        uint256 denominator =
            (uint256(reserveIn) * _BPS_DENOMINATOR) + amountInWithFee;
        amount = numerator / denominator;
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
        if (data.length != _DATA_LENGTH) {
            revert DodoAmmV2Executor__InvalidDataLength();
        }
        receiver = address(bytes20(data[0:20]));
        tokenIn = address(bytes20(data[20:40]));
        tokenOut = address(bytes20(data[40:60]));
        transferType = TransferManager.TransferType.Transfer;
        outputToRouter = false;
    }
}
