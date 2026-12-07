// SPDX-License-Identifier: LicenseRef-Fynd-License-1.1
//! What a call of the pair reverts with.

use core::fmt;

/// The errors a swap can revert with, named as the contract names them.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(in crate::evm::protocol::unipool_v3) enum Revert {
    // IUniPoolPairCore.sol
    /// The `pausedMask` bit that pauses the call.
    UniPoolPairPaused(u64),
    UniPoolPairInvalidAmount,
    UniPoolPairLiquidationParked,
    UniPoolPairLiquidationUnpriceable,
    UniPoolPairFeeExceedsMax,
    UniPoolPairInsufficientOutput,
    UniPoolPairInsufficientSwapLiquidity,
    UniPoolPairCollateralReserveOverflow,
    UniPoolPairFeeCommitUnpriceable,
    UniPoolPairExcessiveSpread,
    UniPoolPairVirtualPriceDecreased,
    // CryptoSwapMath.sol
    CryptoSwapConvergence,
    CryptoSwapInvalidInput,
    CryptoSwapInvalidCoin,
    // TickMath.sol
    TickMathInvalidTick,
    TickMathInvalidPrice,
    // solady 0.1.17, FixedPointMathLib.sol and SafeCastLib.sol
    FullMulDivFailed,
    MulDivFailed,
    DivFailed,
    ExpOverflow,
    LnWadUndefined,
    Overflow,
    /// Solidity's `Panic(uint256)`.
    Panic(u64),
    /// Not an error of the pair: the output token refuses a transfer past the pair's balance,
    /// which is under the pair's own ledger once the token's issuer destroyed tokens the pair
    /// held.
    OutputNotHeld,
}

/// `Panic(0x01)`: a failed `assert`.
pub(super) const PANIC_ASSERT: u64 = 0x01;
/// `Panic(0x11)`: a checked arithmetic over- or underflow.
pub(super) const PANIC_OVERFLOW: u64 = 0x11;
/// `Panic(0x12)`: a division or modulo by zero.
pub(super) const PANIC_DIV_BY_ZERO: u64 = 0x12;
/// `Panic(0x32)`: an array index out of bounds.
pub(super) const PANIC_ARRAY_INDEX: u64 = 0x32;

impl fmt::Display for Revert {
    /// The error as Solidity writes it: `Panic(17)`, `CryptoSwapInvalidInput()`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let arguments =
            if matches!(self, Self::UniPoolPairPaused(_) | Self::Panic(_)) { "" } else { "()" };
        write!(f, "{self:?}{arguments}")
    }
}
