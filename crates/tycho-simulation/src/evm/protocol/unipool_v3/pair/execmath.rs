// SPDX-License-Identifier: LicenseRef-Fynd-License-1.1
//! `UniPoolPairExecMath`: the factor a bucket's shares rest at, and its tag bits.

use ruint::uint;

use super::{
    fixedpoint::{self, RAY},
    Result, U256,
};

/// `UniPoolPairExecMath.MIN_ENTRY_FACTOR` (UniPoolPairExecMath.sol:31), `RAY / 1e9`.
pub(super) const MIN_ENTRY_FACTOR: U256 = uint!(1000000000000000000_U256);

/// `UniPoolPairExecMath.RESCALE_FLOOR` (UniPoolPairExecMath.sol:34), `RAY / SCALE_STEP`.
pub(super) const RESCALE_FLOOR: U256 = uint!(1000000000000000000000_U256);

/// `UniPoolPairExecMath.SCALE_STEP` (UniPoolPairExecMath.sol:37).
pub(super) const SCALE_STEP: U256 = uint!(1000000_U256);

/// `UniPoolPairExecMath.SLOT_OPEN` (UniPoolPairExecMath.sol:43): the sub-bucket holds norm at its
/// version.
pub(super) const SLOT_OPEN: u8 = 1;

/// `UniPoolPairExecMath.SLOT_DRAINED` (UniPoolPairExecMath.sol:46).
pub(super) const SLOT_DRAINED: u8 = 2;

/// `UniPoolPairExecMath.SLOT_POT` (UniPoolPairExecMath.sol:49): the slot carries a flip pot.
pub(super) const SLOT_POT: u8 = 4;

/// `UniPoolPairExecMath.SLOT_FRESH` (UniPoolPairExecMath.sol:52): the pot is the slot's whole norm.
pub(super) const SLOT_FRESH: u8 = 8;

/// A quantity joining a bucket whose remaining factor is `entry_factor`, normalized to the full
/// factor: `shares·RAY/entryFactor`, rounded down.
///
/// port of UniPoolPairExecMath._normalize (UniPoolPairExecMath.sol:58).
pub(super) fn normalize(shares: U256, entry_factor: U256) -> Result<U256> {
    fixedpoint::full_mul_div(shares, RAY, entry_factor)
}

/// A bucket's resting quantity: `normShares·remainingFactor/RAY`, rounded down.
///
/// port of UniPoolPairExecMath._bucketResting (UniPoolPairExecMath.sol:117).
pub(super) fn bucket_resting(norm_shares: U256, remaining_factor: U256) -> Result<U256> {
    fixedpoint::full_mul_div(norm_shares, remaining_factor, RAY)
}

/// A fill of `consume` out of the bucket's `resting`: the post-fill factor and whether the fill
/// consumed the bucket whole (`consume >= resting`, or a factor that floors to zero).
/// `(newRemainingFactor, fullyConsumed)`.
///
/// port of UniPoolPairExecMath._applyFill (UniPoolPairExecMath.sol:143).
pub(super) fn apply_fill(
    remaining_factor: U256,
    resting: U256,
    consume: U256,
) -> Result<(U256, bool)> {
    if consume >= resting {
        // fully consumed: the caller bumps the tick version (O(1) mass-close)
        return Ok((U256::ZERO, true));
    }
    // newRemainingFactor_ = remainingFactor.fullMulDiv(resting - consume, resting): round down
    let new_remaining_factor =
        fixedpoint::full_mul_div(remaining_factor, fixedpoint::sub(resting, consume)?, resting)?;
    // a remainder that rounds to a zero factor would be un-claimable: mass-close instead
    let fully_consumed = new_remaining_factor.is_zero();
    Ok((new_remaining_factor, fully_consumed))
}

/// The smallest residual whose floored post-fill factor stays at or above `floor_factor`:
/// `resting·floorFactor/remainingFactor`, rounded up.
///
/// port of UniPoolPairExecMath._residualKeep (UniPoolPairExecMath.sol:168).
pub(super) fn residual_keep(
    floor_factor: U256,
    remaining_factor: U256,
    resting: U256,
) -> Result<U256> {
    fixedpoint::full_mul_div_up(resting, floor_factor, remaining_factor)
}
