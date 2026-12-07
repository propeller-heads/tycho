// SPDX-License-Identifier: LicenseRef-Fynd-License-1.1
pragma solidity ^0.8.26;

import {
    SafeERC20,
    IERC20
} from "@openzeppelin/contracts/token/ERC20/utils/SafeERC20.sol";
import {IExecutor} from "@interfaces/IExecutor.sol";
import {ICallback} from "@interfaces/ICallback.sol";
import {ICore} from "@ekubo-v3/interfaces/ICore.sol";
import {
    IFlashAccountant,
    ILocker
} from "@ekubo-v3/interfaces/IFlashAccountant.sol";
import {CoreLib} from "@ekubo-v3/libraries/CoreLib.sol";
import {FlashAccountantLib} from "@ekubo-v3/libraries/FlashAccountantLib.sol";
import {SafeTransferLib} from "@solady/utils/SafeTransferLib.sol";
import {LibBytes} from "@solady/utils/LibBytes.sol";
import {LibCall} from "@solady/utils/LibCall.sol";
import {SafeCastLib} from "@solady/utils/SafeCastLib.sol";
import {
    SqrtRatio,
    MIN_SQRT_RATIO,
    MAX_SQRT_RATIO
} from "@ekubo-v3/types/sqrtRatio.sol";
import {TransferManager} from "../../TransferManager.sol";
import {ETH_ADDRESS} from "../../../lib/NativeETH.sol";
import {PoolKey} from "@ekubo-v3/types/poolKey.sol";
import {PoolConfig} from "@ekubo-v3/types/poolConfig.sol";
import {NATIVE_TOKEN_ADDRESS} from "@ekubo-v3/math/constants.sol";
import {PoolBalanceUpdate} from "@ekubo-v3/types/poolBalanceUpdate.sol";
import {PoolState} from "@ekubo-v3/types/poolState.sol";
import {
    createSwapParameters,
    SwapParameters
} from "@ekubo-v3/types/swapParameters.sol";

using CoreLib for ICore;
using FlashAccountantLib for ICore;

address payable constant CORE_ADDRESS =
    payable(0x00000000000014aA86C5d3c41765bb24e11bd701);
ICore constant CORE = ICore(CORE_ADDRESS);
address constant MEV_CAPTURE_ADDRESS =
    0x5555fF9Ff2757500BF4EE020DcfD0210CFfa41Be;
// MEVCapture v2.1, deployed with the deterministic CREATE2 deployer, so any
// chain that gets it (only Ethereum so far) gets it at this address. Like
// MEVCapture, it only accepts swaps forwarded through Core with
// `abi.encode(poolKey, params)` and returns `abi.encode(balanceUpdate,
// stateAfter)`. Core only initializes pools on an extension that registered
// itself, which the extension's constructor does, so no pool matches this
// address on a chain without the deployment.
address constant MEV_CAPTURE_V21_ADDRESS =
    0x51f831c23fa4051862881Ef8EfC0c3C37905Ce49;
// The final zero-seed launch extension, deployed with the deterministic CREATE2
// deployer at this address on every chain with Core. It only accepts swaps
// forwarded through Core with `abi.encode(poolKey, params)`, clamps the price
// limit to the launch range and returns `abi.encode(balanceUpdate,
// stateAfter)`. A partially filled hop leaves an unpaid debt, so the lock
// reverts instead of settling it.
address constant ZERO_SEED_LAUNCH_ADDRESS =
    0x517621Ea1bf51F31826819b118fa4dfEb4D198D2;

/// Chain-agnostic Ekubo V3 executor. MEVCapture, MEVCapture v2.1 and the
/// zero-seed launch extension, each at one deterministic address on every chain
/// it is deployed to, are handled here.
/// SignedExclusiveSwap is deployed per chain, so its address is a constructor
/// argument. Extensions whose address differs per deployment (Ve33) live in
/// per-chain executors, which override `_swapHop` — and `_hopEnd` when their
/// hops carry a self-describing tail — so a deployed executor only contains
/// extra code reachable on its chain.
contract EkuboV3Executor is IExecutor, ICallback {
    error EkuboV3Executor__InvalidDataLength();
    error EkuboV3Executor__CoreOnly();
    error EkuboV3Executor__UnknownCallback();
    error EkuboV3Executor__ZeroSignedExclusiveSwapAddress();

    /// Signed Ekubo V3 (SignedExclusiveSwap) pools set their pool config
    /// extension to this address; the executor detects a signed hop by
    /// comparing each hop's poolConfig.extension() against it and routes that
    /// hop through the signed path.
    address public immutable signedExclusiveSwap;

    uint256 private constant _ADDRESS_LEN = 20;
    uint256 private constant _WORD_LEN = 32;
    uint256 private constant _POOL_DATA_OFFSET = 56;
    uint256 internal constant _HOP_BYTE_LEN = 52;

    uint256 private constant _SKIP_AHEAD = 0;

    // A signed hop appends meta(32) | minBalanceUpdate(32) | sigLen(2) | sig.
    // These name the fixed-width parts of that tail; the signature length is
    // read from the 2-byte big-endian `sigLen` field.
    uint256 private constant _SIGNED_FIXED_TAIL_LEN = 64;
    uint256 private constant _SIG_LEN_BYTES = 2;

    using SafeERC20 for IERC20;

    constructor(address signedExclusiveSwap_) {
        if (signedExclusiveSwap_ == address(0)) {
            revert EkuboV3Executor__ZeroSignedExclusiveSwapAddress();
        }
        signedExclusiveSwap = signedExclusiveSwap_;
    }

    modifier coreOnly() {
        if (msg.sender != CORE_ADDRESS) revert EkuboV3Executor__CoreOnly();
        _;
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
        tokenIn = address(bytes20(data[0:20]));

        // Length-aware walk to find the last hop's tokenOut (the group
        // output). Here `data` is tokenIn(20) followed by the hops, so the
        // first hop starts at offset 20. Hops with a self-describing tail
        // advance past it via `_hopEnd`; fixed-size hops advance by 52.
        uint256 offset = _ADDRESS_LEN;
        uint256 lastHopOffset = offset;
        while (offset < data.length) {
            if (offset + _HOP_BYTE_LEN > data.length) {
                // forge-lint: disable-next-line(require-revert-in-loop) Malformed swap data fails the swap.
                revert EkuboV3Executor__InvalidDataLength();
            }
            lastHopOffset = offset;
            PoolConfig poolConfig = PoolConfig.wrap(
                bytes32(data[offset + _ADDRESS_LEN:offset + _HOP_BYTE_LEN])
            );
            offset = _hopEnd(data, offset + _HOP_BYTE_LEN, poolConfig);
        }
        tokenOut =
            address(bytes20(data[lastHopOffset:lastHopOffset + _ADDRESS_LEN]));
        // Ekubo uses flash accounting: no pre-swap transfer needed.
        // Tokens are paid during the callback in the Dispatcher
        return (
            TransferManager.TransferType.None,
            address(0),
            tokenIn,
            tokenOut,
            false
        );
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

    function swap(uint256 amountIn, bytes calldata data, address receiver)
        external
        payable
    {
        if (data.length < 72) revert EkuboV3Executor__InvalidDataLength();

        address tokenIn = address(bytes20(data[0:20]));
        // Swap data uses ETH_ADDRESS for native ETH; translate to
        // address(0) for Ekubo V3 protocol interaction.
        if (tokenIn == ETH_ADDRESS) tokenIn = address(0);
        // startPayments needs to be called in CORE before we transfer the token IN (which happens during callback)
        // slither-disable-next-line unused-return startPayments returns token balances the executor does not need.
        LibCall.callContract(
            CORE_ADDRESS,
            abi.encodeWithSelector(
                IFlashAccountant.startPayments.selector, tokenIn
            )
        );

        // amountIn must be at most type(int128).max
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
            revert EkuboV3Executor__UnknownCallback();
        }
    }

    function getCallbackTransferData(
        bytes calldata, /* data */
        address tokenIn,
        address /* caller */
    )
        external
        view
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

    /// @dev Executes one hop against Core and returns its balance update and
    /// the offset of the next hop. `offset` points just past the hop's fixed
    /// 52-byte header (tokenOut | poolConfig), which the loop has already
    /// parsed and bounds-checked. Implementations whose hops carry a
    /// self-describing tail (e.g. signed hops) read it from `swapData`
    /// starting at `offset`, must bounds-check it against `swapData.length`,
    /// and return the advanced offset; fixed-size hops return `offset`
    /// unchanged.
    function _swapHop(
        PoolKey memory poolKey,
        SwapParameters swapParameters,
        bytes calldata swapData,
        uint256 offset
    )
        internal
        virtual
        returns (PoolBalanceUpdate balanceUpdate, uint256 nextOffset)
    {
        address extension = poolKey.config.extension();
        if (extension == signedExclusiveSwap) {
            // Signed hop tail: meta(32) | minBU(32) | sigLen(2) | sig(sigLen).
            // _hopEnd bounds-checks the tail and returns the offset past it.
            nextOffset = _hopEnd(swapData, offset, poolKey.config);
            uint256 sigStart = offset + _SIGNED_FIXED_TAIL_LEN + _SIG_LEN_BYTES;

            (balanceUpdate,) = abi.decode(
                CORE.forward(
                    signedExclusiveSwap,
                    abi.encode(
                        poolKey,
                        swapParameters,
                        // SignedSwapMeta (uint256)
                        uint256(bytes32(swapData[offset:offset + _WORD_LEN])),
                        // minBalanceUpdate
                        PoolBalanceUpdate.wrap(
                            bytes32(
                                swapData[offset
                                        + _WORD_LEN:offset
                                            + _SIGNED_FIXED_TAIL_LEN
                                ]
                            )
                        ),
                        // signature
                        bytes(swapData[sigStart:nextOffset])
                    )
                ),
                (PoolBalanceUpdate, PoolState)
            );
        } else if (
            extension == MEV_CAPTURE_ADDRESS
                || extension == MEV_CAPTURE_V21_ADDRESS
                || extension == ZERO_SEED_LAUNCH_ADDRESS
        ) {
            (balanceUpdate,) = abi.decode(
                CORE.forward(extension, abi.encode(poolKey, swapParameters)),
                (PoolBalanceUpdate, PoolState)
            );
            nextOffset = offset;
        } else {
            PoolState _stateAfter;
            (balanceUpdate, _stateAfter) = CORE.swap(0, poolKey, swapParameters);
            nextOffset = offset;
        }
    }

    /// @dev Returns the offset just past a hop's tail. `offset` points just
    /// past the hop's fixed 52-byte header. Signed hops carry a
    /// self-describing signature tail; other fixed-size hops return `offset`
    /// unchanged. Overrides handling further tailed hop kinds must
    /// bounds-check them against `data.length`.
    function _hopEnd(bytes calldata data, uint256 offset, PoolConfig poolConfig)
        internal
        view
        virtual
        returns (uint256)
    {
        if (poolConfig.extension() != signedExclusiveSwap) {
            return offset;
        }

        uint256 sigLenOff = offset + _SIGNED_FIXED_TAIL_LEN;
        if (sigLenOff + _SIG_LEN_BYTES > data.length) {
            // forge-lint: disable-next-line(require-revert-in-loop) Malformed swap data fails the swap.
            revert EkuboV3Executor__InvalidDataLength();
        }
        uint256 sigLen =
            uint256(uint16(bytes2(data[sigLenOff:sigLenOff + _SIG_LEN_BYTES])));
        uint256 sigEnd = sigLenOff + _SIG_LEN_BYTES + sigLen;
        if (sigEnd > data.length) {
            // forge-lint: disable-next-line(require-revert-in-loop) Malformed swap data fails the swap.
            revert EkuboV3Executor__InvalidDataLength();
        }
        return sigEnd;
    }

    function _locked(bytes calldata swapData) private {
        uint128 amountIn = uint128(bytes16(swapData[0:16]));
        // forge-lint: disable-next-line(unsafe-typecast) swap packs amountIn with toInt128, so it fits int128.
        int128 nextAmountIn = int128(amountIn);
        address receiver = address(bytes20(swapData[16:36]));
        address tokenIn = address(bytes20(swapData[36:56]));
        // Swap data uses ETH_ADDRESS for native ETH; translate to
        // address(0) for Ekubo V3 protocol interaction.
        if (tokenIn == ETH_ADDRESS) tokenIn = address(0);
        address nextTokenOut = address(0);

        address nextTokenIn = tokenIn;

        // Length-aware walk over the hops. Each hop begins with a fixed
        // 52-byte header (tokenOut + poolConfig); `_swapHop` consumes any
        // chain-specific tail and returns the offset of the next hop.
        uint256 offset = _POOL_DATA_OFFSET;

        while (offset < swapData.length) {
            if (offset + _HOP_BYTE_LEN > swapData.length) {
                // forge-lint: disable-next-line(require-revert-in-loop) Malformed swap data fails the swap.
                revert EkuboV3Executor__InvalidDataLength();
            }

            // forge-lint: disable-next-item(unsafe-typecast) Reads the address at the front of the loaded word.
            nextTokenOut =
                address(bytes20(LibBytes.loadCalldata(swapData, offset)));
            if (nextTokenOut == ETH_ADDRESS) nextTokenOut = address(0);
            PoolConfig poolConfig = PoolConfig.wrap(
                LibBytes.loadCalldata(swapData, offset + _ADDRESS_LEN)
            );

            (
                address token0,
                address token1,
                bool isToken1,
                SqrtRatio sqrtRatioLimit
            ) = nextTokenIn > nextTokenOut
                ? (nextTokenOut, nextTokenIn, true, MAX_SQRT_RATIO)
                : (nextTokenIn, nextTokenOut, false, MIN_SQRT_RATIO);

            PoolKey memory pk =
                PoolKey({token0: token0, token1: token1, config: poolConfig});

            SwapParameters swapParameters = createSwapParameters({
                _sqrtRatioLimit: sqrtRatioLimit,
                _amount: nextAmountIn,
                _isToken1: isToken1,
                _skipAhead: _SKIP_AHEAD
            });

            PoolBalanceUpdate balanceUpdate;
            (balanceUpdate, offset) =
                _swapHop(pk, swapParameters, swapData, offset + _HOP_BYTE_LEN);

            nextTokenIn = nextTokenOut;
            nextAmountIn =
            -(isToken1 ? balanceUpdate.delta0() : balanceUpdate.delta1());
        }

        _pay(tokenIn, amountIn);
        // forge-lint: disable-next-line(unsafe-typecast) The core's exact-input swap returns a non-positive output delta, so nextAmountIn is non-negative.
        CORE.withdraw(nextTokenIn, receiver, uint128(nextAmountIn));
    }

    function _pay(address token, uint128 amount) private {
        if (token == NATIVE_TOKEN_ADDRESS) {
            // forge-lint: disable-next-line(arbitrary-send-eth) CORE_ADDRESS is a file-level constant.
            SafeTransferLib.safeTransferETH(CORE_ADDRESS, amount);
            return;
        }
        bytes memory _result = LibCall.callContract(
            CORE_ADDRESS,
            abi.encodeWithSelector(
                IFlashAccountant.completePayments.selector, token
            )
        );
    }
}
