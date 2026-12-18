// SPDX-License-Identifier: LicenseRef-Fynd-License-1.1
pragma solidity ^0.8.26;

import {LibBytes} from "@solady/utils/LibBytes.sol";
import {TransientSlot} from "@openzeppelin/contracts/utils/TransientSlot.sol";
import {
    ReentrancyGuardTransient
} from "@openzeppelin/contracts/utils/ReentrancyGuardTransient.sol";
import {
    SafeERC20,
    IERC20
} from "@openzeppelin/contracts/token/ERC20/utils/SafeERC20.sol";
import {
    IUniswapV2Pair
} from "@uniswap-v2/contracts/interfaces/IUniswapV2Pair.sol";
import {
    IUniswapV3Pool
} from "@uniswap/v3-core/contracts/interfaces/IUniswapV3Pool.sol";
import {IPoolManager} from "@uniswap/v4-core/src/interfaces/IPoolManager.sol";
import {
    IUnlockCallback
} from "@uniswap/v4-core/src/interfaces/callback/IUnlockCallback.sol";
import {SwapParams} from "@uniswap/v4-core/src/types/PoolOperation.sol";
import {Currency} from "@uniswap/v4-core/src/types/Currency.sol";
import {PoolKey} from "@uniswap/v4-core/src/types/PoolKey.sol";
import {BalanceDelta} from "@uniswap/v4-core/src/types/BalanceDelta.sol";
import {TickMath} from "@uniswap/v4-core/src/libraries/TickMath.sol";
import {IHooks} from "@uniswap/v4-core/src/interfaces/IHooks.sol";
import {IUniswapV3StaticQuoter} from "@interfaces/IUniswapV3StaticQuoter.sol";
import {
    ICurveCryptoPool,
    ICurveStablePool,
    isCurveStablePool
} from "@interfaces/ICurvePool.sol";
import {IFluidV1Dex, FluidDexSwapResult} from "@interfaces/IFluidV1Dex.sol";
import {IAerodromeV1Pool} from "@interfaces/IAerodromeV1Pool.sol";
import {UniswapV2Math} from "../../lib/UniswapV2Math.sol";

error TychoFallbackRouter__CallbackTokenMismatch(
    address requested, address expected
);
error TychoFallbackRouter__InvalidCallback();
error TychoFallbackRouter__InvalidSwapLength(uint256 length);
error TychoFallbackRouter__InvalidUniswapV2Fee(uint256 feeBps);
error TychoFallbackRouter__NoOutput();
error TychoFallbackRouter__NotPoolManager();
error TychoFallbackRouter__NotSelf();
error TychoFallbackRouter__ProtocolUnavailable(uint8 protocol);
/// @notice Not a failure: carries the amount `simulateFallback` measured, so the swap it ran
/// rolls back.
error TychoFallbackRouter__SimulatedAmountOut(uint256 amountOut);
error TychoFallbackRouter__UnknownProtocol(uint8 protocol);

// forge-lint: disable-next-item(missing-inheritance) Only the poolManager() getter matches Uniswap V4's IImmutableState.
/// @title TychoFallbackRouter
/// @notice Quotes a primary venue against the caller's chosen fallback protocol and runs whichever
/// quotes more `tokenOut`. A primary that wins the quote but fails still falls through to the
/// fallback.
/// @dev Exists because an executor cannot fall back: the Dispatcher transfers a swap's input before
/// it delegatecalls `swap()`, so a reverting primary has already been paid and a Uniswap V3 retry,
/// which pays in a callback, cannot be funded. Here the tokens stay in this contract.
///
/// One build serves every chain. The PoolManager, Fluid liquidity layer and Uniswap V3 static
/// quoter are constructor immutables; a chain without one passes `address(0)`. Uniswap V4 and
/// Fluid V1 then revert `ProtocolUnavailable`, and Uniswap V3 is quoted by simulation.
///
/// Holds no funds between transactions. A balance that does end up here (Curve rounding dust, a
/// mistaken transfer) is claimable by anyone through a router's `swap` and is considered lost, which is also
/// why a Curve approval is left in place rather than revoked. Native ETH, fee-on-transfer and
/// rebasing tokens are unsupported. This contract pays each protocol itself, outside the
/// Dispatcher's balance-diff, so a fee-on-transfer or rebasing input tells a protocol more than
/// it receives.
abstract contract TychoFallbackRouter is
    ReentrancyGuardTransient,
    IUnlockCallback
{
    // One directive per slot type: Slither 0.11.6 can fail to analyse a
    // contract that uses `using TransientSlot for *`.
    using TransientSlot for TransientSlot.AddressSlot;
    using TransientSlot for TransientSlot.Uint256Slot;
    using SafeERC20 for IERC20;

    /// @notice The protocols a fallback may use. A fallback swap is `[protocol: 1][protocol data]`,
    /// where the first byte is the enum value. The protocol data runs to the end, so any
    /// protocol's data may be variable-length.
    enum FallbackProtocol {
        // [pair: 20][feeBps: 1], feeBps <= 30. The fee travels with each swap, so one byte serves
        // Uniswap V2 forks with different fees.
        UniswapV2,
        // [pool: 20]. Swaps any Uniswap V3-style pool: the catch-all `fallback` pays the pool's
        // callback under whatever name the pool calls it.
        UniswapV3,
        // [fee: 3][tickSpacing: 3][hook: 20][hookData: rest]
        UniswapV4,
        // [pool: 20][poolType: 1][i: 1][j: 1]
        Curve,
        // [dex: 20][zero2one: 1]
        FluidV1,
        // [pool: 20]. The pool prices the trade itself through `getAmountOut`, fee and stable
        // curve included, so it cannot use UniswapV2's constant-fee formula.
        AerodromeV1,
        // [pool: 20]. Swaps as UniswapV3, but always quotes by simulation: the static quoter
        // decodes `slot0()` as seven words, and these pools return six.
        Slipstreams
    }

    /// @notice Why the fallback ran instead of the primary.
    enum FallbackReason {
        // The fallback quoted more `tokenOut` than the primary, or the primary could not quote at
        // all and its swap was never attempted.
        FallbackQuotedHigher,
        // The primary quoted at least as much as the fallback, then reverted or delivered nothing.
        PrimaryFailed
    }

    /// @notice One swap: what goes in, what comes out, and who receives it.
    struct Swap {
        address tokenIn;
        address tokenOut;
        uint256 amountIn;
        address receiver;
    }

    /// @notice The `poolManager.unlock` payload, decoded back in `unlockCallback`.
    struct UniswapV4Swap {
        Swap swap;
        uint24 fee;
        int24 tickSpacing;
        address hook;
        bytes hookData;
    }

    // pool (20) + feeBps (1)
    uint256 private constant _UNISWAP_V2_SWAP_LEN = 21;
    // pool (20)
    uint256 private constant _UNISWAP_V3_SWAP_LEN = 20;
    // dex (20) + zero2one (1)
    uint256 private constant _FLUID_V1_SWAP_LEN = 21;
    // pool (20)
    uint256 private constant _AERODROME_V1_SWAP_LEN = 20;

    TransientSlot.AddressSlot private constant _CALLBACK_SOURCE_SLOT =
        TransientSlot.AddressSlot
            .wrap(keccak256("TychoFallbackRouter#CALLBACK_SOURCE"));
    TransientSlot.AddressSlot private constant _CALLBACK_TOKEN_SLOT =
        TransientSlot.AddressSlot
            .wrap(keccak256("TychoFallbackRouter#CALLBACK_TOKEN"));
    TransientSlot.Uint256Slot private constant _CALLBACK_AMOUNT_SLOT =
        TransientSlot.Uint256Slot
            .wrap(keccak256("TychoFallbackRouter#CALLBACK_AMOUNT"));

    /// @notice Uniswap V4's PoolManager, or `address(0)` on a chain without Uniswap V4.
    IPoolManager public immutable poolManager;
    /// @notice Where `dexCallback` pays a Fluid dex, or `address(0)` on a chain without Fluid.
    address public immutable fluidLiquidity;
    /// @notice Prices a Uniswap V3 fallback without running it, or `address(0)` on a chain
    /// without one, where a Uniswap V3 fallback is quoted by simulation.
    IUniswapV3StaticQuoter public immutable uniswapV3StaticQuoter;

    /// @notice `protocol` filled instead of the `primary` venue, for `reason`. Absence of this
    /// event on a filled swap means the primary served it, which is the primary fill rate.
    /// @dev The primary's revert reason is deliberately not carried: reading it would copy
    /// caller-controlled returndata of any size into this frame.
    event FallbackSwap(
        address indexed primary,
        address indexed tokenIn,
        address indexed tokenOut,
        uint256 amountIn,
        FallbackProtocol protocol,
        FallbackReason reason
    );

    /// @param poolManager_ Uniswap V4's PoolManager; `address(0)` disables the protocol.
    /// @param fluidLiquidity_ Fluid's liquidity layer; `address(0)` disables the protocol.
    /// @param uniswapV3StaticQuoter_ The Uniswap V3 static quoter; `address(0)` quotes Uniswap
    /// V3 fallbacks by simulation.
    constructor(
        IPoolManager poolManager_,
        // forge-lint: disable-next-line(missing-zero-check) address(0) deploys without Fluid.
        address fluidLiquidity_,
        IUniswapV3StaticQuoter uniswapV3StaticQuoter_
    ) {
        poolManager = poolManager_;
        fluidLiquidity = fluidLiquidity_;
        uniswapV3StaticQuoter = uniswapV3StaticQuoter_;
    }

    /// @notice Runs whichever of the best primary and `fallbackSwap` quotes more; equal quotes
    /// keep the primary.
    function _swap(
        Swap calldata swap_,
        address primary,
        bytes calldata primaryData,
        bytes calldata fallbackSwap
    ) internal nonReentrant {
        FallbackReason reason = FallbackReason.FallbackQuotedHigher;
        bool runsPrimary = true;
        address venue = primary;
        if (!_runsPrimaryFirst()) {
            (runsPrimary, venue) =
                _primaryQuotesHigher(swap_, primary, primaryData, fallbackSwap);
        }
        if (runsPrimary) {
            try this.executePrimary(swap_, venue, primaryData) {
                return;
            } catch {}
            reason = FallbackReason.PrimaryFailed;
        }

        FallbackProtocol protocol = _executeFallback(swap_, fallbackSwap);
        emit FallbackSwap(
            venue,
            swap_.tokenIn,
            swap_.tokenOut,
            swap_.amountIn,
            protocol,
            reason
        );
    }

    /// @dev Whether the best primary quotes at least as much as the fallback, and that primary.
    /// A fallback quote that reverts counts as zero.
    function _primaryQuotesHigher(
        Swap calldata swap_,
        address primary,
        bytes calldata primaryData,
        bytes calldata fallbackSwap
    ) internal returns (bool, address venue) {
        uint256 primaryAmountOut;
        (primaryAmountOut, venue) =
            _quoteBestPrimary(swap_, primary, primaryData);
        // A primary that cannot quote skips the fallback quote, which for Uniswap V4 is a
        // simulated swap.
        if (primaryAmountOut == 0) {
            return (false, venue);
        }
        try this.quoteFallback(swap_, fallbackSwap) returns (
            uint256 fallbackAmountOut
        ) {
            return (fallbackAmountOut <= primaryAmountOut, venue);
        } catch {
            return (true, venue);
        }
    }

    /// @notice True for a primary that runs first, unquoted, with the fallback running only when
    /// it fails: one whose price is signed off-chain, or one with no quote that takes an amount.
    function _runsPrimaryFirst() internal pure virtual returns (bool) {
        return false;
    }

    /// @notice The primary's `tokenOut` for `swap_`, zero when it cannot fill. Must not revert.
    /// A router that runs its primary first needs no quote.
    function _quotePrimary(
        Swap calldata, /* swap_ */
        address, /* primary */
        bytes calldata /* primaryData */
    )
        internal
        virtual
        returns (uint256 amountOut)
    {
        return 0;
    }

    /// @notice The primary to run and its quote: `primary` itself, unless a router asks another
    /// contract which venue quotes the most.
    function _quoteBestPrimary(
        Swap calldata swap_,
        address primary,
        bytes calldata primaryData
    ) internal virtual returns (uint256 amountOut, address venue) {
        return (_quotePrimary(swap_, primary, primaryData), primary);
    }

    /// @notice Pays the primary and delivers `swap_.tokenOut` to `swap_.receiver`.
    function _swapPrimary(
        Swap calldata swap_,
        address primary,
        bytes calldata primaryData
    ) internal virtual;

    /// @notice Runs the primary. External only so `_swap` can try/catch it.
    function executePrimary(
        Swap calldata swap_,
        address primary,
        bytes calldata primaryData
    ) external {
        _requireSelf();
        uint256 balanceBefore = IERC20(swap_.tokenOut).balanceOf(swap_.receiver);

        _swapPrimary(swap_, primary, primaryData);

        // Reverts on zero delivered, so a primary that fills with nothing still falls through
        // to the fallback.
        if (IERC20(swap_.tokenOut).balanceOf(swap_.receiver) <= balanceBefore) {
            revert TychoFallbackRouter__NoOutput();
        }
    }

    /// @notice Quotes the fallback protocol. External only so `_swap` can try/catch it: it
    /// reverts with the protocol's own error, or the decoder's, when it cannot quote.
    function quoteFallback(Swap calldata swap_, bytes calldata fallbackSwap)
        external
        returns (uint256 amountOut)
    {
        _requireSelf();
        (FallbackProtocol protocol, bytes calldata protocolData) =
            _decodeFallback(fallbackSwap);

        if (protocol == FallbackProtocol.UniswapV2) {
            (IUniswapV2Pair pair, uint256 feeBps) =
                _decodeUniswapV2(protocolData);
            return _quoteUniswapV2(swap_, pair, feeBps);
        } else if (protocol == FallbackProtocol.UniswapV3) {
            // Without a static quoter the pool cannot be priced in a view call.
            if (address(uniswapV3StaticQuoter) == address(0)) {
                return _quoteBySimulation(swap_, fallbackSwap);
            }
            return _quoteUniswapV3(swap_, protocolData);
        } else if (protocol == FallbackProtocol.UniswapV4) {
            // Uniswap V4 has no quote function.
            return _quoteBySimulation(swap_, fallbackSwap);
        } else if (protocol == FallbackProtocol.Curve) {
            return _quoteCurve(swap_, protocolData);
        } else if (protocol == FallbackProtocol.FluidV1) {
            return _quoteFluidV1(swap_, protocolData);
        } else if (protocol == FallbackProtocol.AerodromeV1) {
            return _quoteAerodromeV1(swap_, protocolData);
        } else if (protocol == FallbackProtocol.Slipstreams) {
            return _quoteBySimulation(swap_, fallbackSwap);
        } else {
            revert TychoFallbackRouter__UnknownProtocol(uint8(protocol));
        }
    }

    /// @notice Runs the fallback, then reverts `TychoFallbackRouter__SimulatedAmountOut` with
    /// the amount it delivered so the swap rolls back. External only so `quoteFallback` can
    /// try/catch it.
    function simulateFallback(Swap calldata swap_, bytes calldata fallbackSwap)
        external
    {
        _requireSelf();
        uint256 balanceBefore = IERC20(swap_.tokenOut).balanceOf(swap_.receiver);
        _executeFallback(swap_, fallbackSwap);
        revert TychoFallbackRouter__SimulatedAmountOut(IERC20(swap_.tokenOut)
                    .balanceOf(swap_.receiver) - balanceBefore);
    }

    /// @dev Runs the fallback and reads the output off `simulateFallback`'s revert. Costs a full
    /// swap, so only for protocols with no cheaper quote.
    function _quoteBySimulation(
        Swap calldata swap_,
        bytes calldata fallbackSwap
    ) internal returns (uint256 amountOut) {
        try this.simulateFallback(swap_, fallbackSwap) {
            return 0;
        } catch (bytes memory revertData) {
            return _amountOutFromRevert(
                revertData, TychoFallbackRouter__SimulatedAmountOut.selector
            );
        }
    }

    /// @dev Same arguments as `_swapUniswapV3`, priced by the static quoter's own tick walk
    /// rather than by the pool.
    function _quoteUniswapV3(Swap calldata swap_, bytes calldata data)
        internal
        view
        returns (uint256 amountOut)
    {
        address pool = _decodeUniswapV3(data);
        (bool zeroForOne, uint160 sqrtPriceLimit) = _uniswapV3Params(swap_);
        (int256 amount0, int256 amount1) = uniswapV3StaticQuoter.quote(
            pool,
            zeroForOne,
            // forge-lint: disable-next-line(unsafe-typecast) Only a hostile token reaches 2^255, and it already controls its own balances; the effect stays on that token.
            int256(swap_.amountIn),
            sqrtPriceLimit
        );
        // forge-lint: disable-next-line(unsafe-typecast) Exact-input V3 swap math never yields a positive output delta.
        return uint256(-(zeroForOne ? amount1 : amount0));
    }

    /// @dev The direction and price limit `_quoteUniswapV3` and `_swapUniswapV3` share, so the
    /// quote always describes the swap that runs.
    function _uniswapV3Params(Swap calldata swap_)
        internal
        pure
        returns (bool zeroForOne, uint160 sqrtPriceLimit)
    {
        zeroForOne = swap_.tokenIn < swap_.tokenOut;
        sqrtPriceLimit = zeroForOne
            ? TickMath.MIN_SQRT_PRICE + 1
            : TickMath.MAX_SQRT_PRICE - 1;
    }

    function _quoteCurve(Swap calldata swap_, bytes calldata data)
        internal
        view
        returns (uint256 amountOut)
    {
        (address pool, uint8 poolType, uint8 i, uint8 j) = _decodeCurve(data);
        if (isCurveStablePool(poolType)) {
            return ICurveStablePool(pool)
                .get_dy(int128(uint128(i)), int128(uint128(j)), swap_.amountIn);
        }
        return ICurveCryptoPool(pool).get_dy(i, j, swap_.amountIn);
    }

    /// @dev Paying `0xdEaD` makes the dex revert `FluidDexSwapResult` with the amount before it
    /// pulls any token.
    function _quoteFluidV1(Swap calldata swap_, bytes calldata data)
        internal
        returns (uint256 amountOut)
    {
        (address dex, bool zero2one) = _decodeFluidV1(data);
        // slither-disable-next-line unused-return The dex quotes by reverting with the amount; a call that returns quotes zero.
        try IFluidV1Dex(dex)
            .swapIn(zero2one, swap_.amountIn, 0, address(0xdEaD)) {
            return 0;
        } catch (bytes memory revertData) {
            return _amountOutFromRevert(revertData, FluidDexSwapResult.selector);
        }
    }

    /// @dev The `uint256` a `selector(uint256)` revert carries, or zero for any other revert.
    function _amountOutFromRevert(bytes memory revertData, bytes4 selector)
        internal
        pure
        returns (uint256 amountOut)
    {
        // forge-lint: disable-next-line(unsafe-typecast) Reads the selector of a 36-byte revert.
        if (revertData.length != 36 || bytes4(revertData) != selector) {
            return 0;
        }
        amountOut = uint256(LibBytes.load(revertData, 4));
    }

    /// @dev Runs the tagged protocol, which pays or forwards to `swap_.receiver`. No output
    /// measurement here: the Dispatcher's balance-diff at the receiver is the single source of
    /// truth.
    function _executeFallback(Swap calldata swap_, bytes calldata fallbackSwap)
        internal
        returns (FallbackProtocol protocol)
    {
        bytes calldata protocolData;
        (protocol, protocolData) = _decodeFallback(fallbackSwap);

        if (protocol == FallbackProtocol.UniswapV2) {
            _swapUniswapV2(swap_, protocolData);
        } else if (
            protocol == FallbackProtocol.UniswapV3
                || protocol == FallbackProtocol.Slipstreams
        ) {
            _swapUniswapV3(swap_, protocolData);
        } else if (protocol == FallbackProtocol.UniswapV4) {
            _swapUniswapV4(swap_, protocolData);
        } else if (protocol == FallbackProtocol.Curve) {
            _swapCurve(swap_, protocolData);
        } else if (protocol == FallbackProtocol.FluidV1) {
            _swapFluidV1(swap_, protocolData);
        } else if (protocol == FallbackProtocol.AerodromeV1) {
            _swapAerodromeV1(swap_, protocolData);
        } else {
            revert TychoFallbackRouter__UnknownProtocol(uint8(protocol));
        }
    }

    /// @dev Reverts `ProtocolUnavailable` for a protocol whose singleton is `address(0)`.
    function _decodeFallback(bytes calldata fallbackSwap)
        internal
        view
        returns (FallbackProtocol protocol, bytes calldata protocolData)
    {
        if (fallbackSwap.length == 0) {
            revert TychoFallbackRouter__InvalidSwapLength(fallbackSwap.length);
        }

        uint8 protocolByte = uint8(fallbackSwap[0]);
        if (protocolByte > uint8(type(FallbackProtocol).max)) {
            revert TychoFallbackRouter__UnknownProtocol(protocolByte);
        }
        protocol = FallbackProtocol(protocolByte);
        protocolData = fallbackSwap[1:];

        bool unavailable = protocol == FallbackProtocol.UniswapV4
            ? address(poolManager) == address(0)
            : protocol == FallbackProtocol.FluidV1
                && fluidLiquidity == address(0);
        if (unavailable) {
            revert TychoFallbackRouter__ProtocolUnavailable(protocolByte);
        }
    }

    /// @dev Uniswap V2's `swap` takes explicit output amounts, so this computes the output from
    /// the reserves.
    function _swapUniswapV2(Swap calldata swap_, bytes calldata data) internal {
        (IUniswapV2Pair pair, uint256 feeBps) = _decodeUniswapV2(data);
        bool zeroForOne = swap_.tokenIn < swap_.tokenOut;
        uint256 calculatedAmount = _quoteUniswapV2(swap_, pair, feeBps);

        IERC20(swap_.tokenIn).safeTransfer(address(pair), swap_.amountIn);
        if (zeroForOne) {
            pair.swap(0, calculatedAmount, swap_.receiver, "");
        } else {
            pair.swap(calculatedAmount, 0, swap_.receiver, "");
        }
    }

    function _quoteUniswapV2(
        Swap calldata swap_,
        IUniswapV2Pair pair,
        uint256 feeBps
    ) internal view returns (uint256 amountOut) {
        bool zeroForOne = swap_.tokenIn < swap_.tokenOut;
        // slither-disable-next-line unused-return Pricing needs only the reserves, not their timestamp.
        (uint112 reserve0, uint112 reserve1,) = pair.getReserves();
        return UniswapV2Math.getAmountOut(
            swap_.amountIn,
            zeroForOne ? reserve0 : reserve1,
            zeroForOne ? reserve1 : reserve0,
            feeBps
        );
    }

    function _decodeUniswapV2(bytes calldata data)
        internal
        pure
        returns (IUniswapV2Pair pair, uint256 feeBps)
    {
        if (data.length != _UNISWAP_V2_SWAP_LEN) {
            revert TychoFallbackRouter__InvalidSwapLength(data.length);
        }
        pair = IUniswapV2Pair(address(bytes20(data[0:20])));
        feeBps = uint8(data[20]);
        if (feeBps > 30) {
            revert TychoFallbackRouter__InvalidUniswapV2Fee(feeBps);
        }
    }

    function _swapUniswapV3(Swap calldata swap_, bytes calldata data) internal {
        address pool = _decodeUniswapV3(data);
        (bool zeroForOne, uint160 sqrtPriceLimit) = _uniswapV3Params(swap_);

        _setCallbackContext(pool, swap_.tokenIn, swap_.amountIn);
        // slither-disable-next-line unused-return The Dispatcher measures the output at the receiver.
        IUniswapV3Pool(pool)
            .swap(
                swap_.receiver,
                zeroForOne,
                // forge-lint: disable-next-line(unsafe-typecast) Only a hostile token reaches 2^255, and it already controls its own balances; the effect stays on that token.
                int256(swap_.amountIn),
                sqrtPriceLimit,
                ""
            );
        _clearCallbackContext();
    }

    function _decodeUniswapV3(bytes calldata data)
        internal
        pure
        returns (address pool)
    {
        if (data.length != _UNISWAP_V3_SWAP_LEN) {
            revert TychoFallbackRouter__InvalidSwapLength(data.length);
        }
        pool = address(bytes20(data[0:20]));
    }

    /// @dev One pool, never a path: the currencies come from the sort order of `tokenIn` and
    /// `tokenOut`. Any hook the caller names is used -- there is no allowlist, so a hook that
    /// takes a fee or refuses the swap is the caller's problem to price into `minAmountOut`.
    function _swapUniswapV4(Swap calldata swap_, bytes calldata data) internal {
        if (data.length < 26) {
            revert TychoFallbackRouter__InvalidSwapLength(data.length);
        }

        UniswapV4Swap memory v4Swap = UniswapV4Swap({
            swap: swap_,
            fee: uint24(bytes3(data[0:3])),
            tickSpacing: int24(uint24(bytes3(data[3:6]))),
            hook: address(bytes20(data[6:26])),
            hookData: data[26:]
        });

        // slither-disable-next-line unused-return The Dispatcher measures the output at the receiver.
        poolManager.unlock(abi.encode(v4Swap));
    }

    /// @dev Curve pays the caller, so this forwards to `receiver`.
    function _swapCurve(Swap calldata swap_, bytes calldata data) internal {
        (address pool, uint8 poolType, uint8 i, uint8 j) = _decodeCurve(data);

        uint256 balanceBefore = IERC20(swap_.tokenOut).balanceOf(address(this));

        IERC20(swap_.tokenIn).forceApprove(pool, swap_.amountIn);
        if (isCurveStablePool(poolType)) {
            ICurveStablePool(pool)
                .exchange(
                    int128(uint128(i)), int128(uint128(j)), swap_.amountIn, 0
                );
        } else {
            // crypto or llamma
            ICurveCryptoPool(pool).exchange(i, j, swap_.amountIn, 0);
        }

        uint256 received =
            IERC20(swap_.tokenOut).balanceOf(address(this)) - balanceBefore;
        IERC20(swap_.tokenOut).safeTransfer(swap_.receiver, received);
    }

    function _decodeCurve(bytes calldata data)
        internal
        pure
        returns (address pool, uint8 poolType, uint8 i, uint8 j)
    {
        if (data.length != 23) {
            revert TychoFallbackRouter__InvalidSwapLength(data.length);
        }
        pool = address(bytes20(data[0:20]));
        poolType = uint8(data[20]);
        i = uint8(data[21]);
        j = uint8(data[22]);
    }

    /// @dev `zero2one` is the dex's token order, not the address sort order, so it cannot be
    /// derived.
    function _swapFluidV1(Swap calldata swap_, bytes calldata data) internal {
        (address dex, bool zero2one) = _decodeFluidV1(data);

        _setCallbackContext(dex, swap_.tokenIn, swap_.amountIn);
        // slither-disable-next-line unused-return The Dispatcher measures the output at the receiver.
        IFluidV1Dex(dex)
            .swapInWithCallback(zero2one, swap_.amountIn, 0, swap_.receiver);
        _clearCallbackContext();
    }

    function _decodeFluidV1(bytes calldata data)
        internal
        pure
        returns (address dex, bool zero2one)
    {
        if (data.length != _FLUID_V1_SWAP_LEN) {
            revert TychoFallbackRouter__InvalidSwapLength(data.length);
        }
        dex = address(bytes20(data[0:20]));
        zero2one = uint8(data[20]) > 0;
    }

    /// @dev The pool prices the trade itself through `getAmountOut`, fee and stable curve
    /// included. Token order is the address sort order.
    function _swapAerodromeV1(Swap calldata swap_, bytes calldata data)
        internal
    {
        IAerodromeV1Pool pool = _decodeAerodromeV1(data);
        bool zeroForOne = swap_.tokenIn < swap_.tokenOut;
        uint256 amountOut = _quoteAerodromeV1(swap_, data);

        IERC20(swap_.tokenIn).safeTransfer(address(pool), swap_.amountIn);
        if (zeroForOne) {
            pool.swap(0, amountOut, swap_.receiver, "");
        } else {
            pool.swap(amountOut, 0, swap_.receiver, "");
        }
    }

    function _quoteAerodromeV1(Swap calldata swap_, bytes calldata data)
        internal
        view
        returns (uint256 amountOut)
    {
        return
            _decodeAerodromeV1(data).getAmountOut(swap_.amountIn, swap_.tokenIn);
    }

    function _decodeAerodromeV1(bytes calldata data)
        internal
        pure
        returns (IAerodromeV1Pool pool)
    {
        if (data.length != _AERODROME_V1_SWAP_LEN) {
            revert TychoFallbackRouter__InvalidSwapLength(data.length);
        }
        pool = IAerodromeV1Pool(address(bytes20(data[0:20])));
    }

    /// @notice Pays the pool that armed the callback context: a Uniswap V3-style pool or a Metric
    /// pool.
    /// @dev Catch-all so it answers to every callback name. Token and amount come from the
    /// context, which `_consumeCallbackContext` ties to the pool `_setCallbackContext` armed.
    fallback() external {
        (address tokenIn, uint256 amountIn) = _consumeCallbackContext();
        IERC20(tokenIn).safeTransfer(msg.sender, amountIn);
    }

    /// @notice Pays the Fluid liquidity layer. The requested token must match the callback
    /// context -- a mismatch means the encoded `zero2one` contradicts the swap -- but the paid
    /// amount comes from the context, never from the dex.
    function dexCallback(
        address token_,
        uint256 /* amount_ */
    )
        external
    {
        (address tokenIn, uint256 amountIn) = _consumeCallbackContext();
        if (token_ != tokenIn) {
            revert TychoFallbackRouter__CallbackTokenMismatch(token_, tokenIn);
        }
        IERC20(tokenIn).safeTransfer(fluidLiquidity, amountIn);
    }

    /// @notice Runs the Uniswap V4 swap inside the PoolManager's unlock: decodes `data`, pays the
    /// encoded `amountIn`, swaps the single pool the encoded protocol data names, and sends the
    /// output to the encoded receiver.
    /// @dev The pool key's currencies come from the sort order of the encoded `tokenIn` and
    /// `tokenOut`, so the protocol data carries no direction.
    function unlockCallback(bytes calldata data)
        external
        returns (bytes memory)
    {
        if (msg.sender != address(poolManager)) {
            revert TychoFallbackRouter__NotPoolManager();
        }
        UniswapV4Swap memory v4Swap = abi.decode(data, (UniswapV4Swap));
        Swap memory swap_ = v4Swap.swap;
        bool zeroForOne = swap_.tokenIn < swap_.tokenOut;

        PoolKey memory key = PoolKey({
            currency0: Currency.wrap(
                zeroForOne ? swap_.tokenIn : swap_.tokenOut
            ),
            currency1: Currency.wrap(
                zeroForOne ? swap_.tokenOut : swap_.tokenIn
            ),
            fee: v4Swap.fee,
            tickSpacing: v4Swap.tickSpacing,
            hooks: IHooks(v4Swap.hook)
        });

        poolManager.sync(Currency.wrap(swap_.tokenIn));
        IERC20(swap_.tokenIn).safeTransfer(address(poolManager), swap_.amountIn);
        // slither-disable-next-line unused-return settle returns the amount paid, which is the amount just transferred.
        poolManager.settle();

        BalanceDelta delta = poolManager.swap(
            key,
            SwapParams({
                zeroForOne: zeroForOne,
                // forge-lint: disable-next-line(unsafe-typecast) Only a hostile token reaches 2^255, and it already controls its own balances; the effect stays on that token.
                amountSpecified: -int256(swap_.amountIn),
                sqrtPriceLimitX96: zeroForOne
                    ? TickMath.MIN_SQRT_PRICE + 1
                    : TickMath.MAX_SQRT_PRICE - 1
            }),
            v4Swap.hookData
        );

        int128 amountOut = zeroForOne ? delta.amount1() : delta.amount0();
        // A negative delta (hostile hook) wraps to an amount `take` cannot pay, so it reverts
        // there; a zero delta fails the route-level minAmountOut like any other fallback
        // that pays nothing.
        poolManager.take(
            Currency.wrap(swap_.tokenOut),
            swap_.receiver,
            // forge-lint: disable-next-line(unsafe-typecast) A negative delta exceeds int128 after the cast, so PoolManager.take reverts.
            uint256(uint128(amountOut))
        );
        return "";
    }

    function _requireSelf() internal view {
        if (msg.sender != address(this)) {
            revert TychoFallbackRouter__NotSelf();
        }
    }

    function _clearCallbackContext() internal {
        _setCallbackContext(address(0), address(0), 0);
    }

    function _setCallbackContext(address source, address token, uint256 amount)
        internal
    {
        _CALLBACK_SOURCE_SLOT.tstore(source);
        _CALLBACK_TOKEN_SLOT.tstore(token);
        _CALLBACK_AMOUNT_SLOT.tstore(amount);
    }

    /// @dev Rejects a `msg.sender` that is not the stored source, and clears the context so one
    /// callback cannot pay twice.
    function _consumeCallbackContext()
        internal
        returns (address token, uint256 amount)
    {
        address source;
        source = _CALLBACK_SOURCE_SLOT.tload();
        token = _CALLBACK_TOKEN_SLOT.tload();
        amount = _CALLBACK_AMOUNT_SLOT.tload();
        _CALLBACK_SOURCE_SLOT.tstore(address(0));
        _CALLBACK_TOKEN_SLOT.tstore(address(0));
        _CALLBACK_AMOUNT_SLOT.tstore(0);
        // An unset context has source == address(0), which no real sender matches.
        if (msg.sender != source) {
            revert TychoFallbackRouter__InvalidCallback();
        }
    }
}
