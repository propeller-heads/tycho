// SPDX-License-Identifier: LicenseRef-Fynd-License-1.1
//! solady 0.1.17's multiply-divide family and the pair's `MathUtils` (`MathUtils.sol`).

use super::{
    super::{Result, Revert, U256},
    evm::{self, add, and, div, gt, iszero, mul, mulmod, or, rem, sub, xor},
    units::MAX_UINT128,
};

/// `floor(x·y/d)` and whether `x·y mod d` is nonzero, on the 512-bit product.
///
/// The body of FixedPointMathLib.fullMulDiv (FixedPointMathLib.sol:455): when `x·y` fits a word and
/// `d != 0` the assembly's `z := div(z, d)`; otherwise its 512-bit branch, which reverts
/// `FullMulDivFailed` unless `d > p1` (the high word of the product: exactly "d != 0 and the
/// quotient fits a word") and else computes the floor quotient by an exact division (remainder
/// subtracted, inverse of `d`'s odd part), the same number a 512-by-256 division gives. The
/// assembly's overflow test `or(iszero(x), eq(div(z, x), y))` is exactly "x·y fits a word".
fn full_mul_div_rem(x: U256, y: U256, d: U256) -> Result<(U256, bool)> {
    let (z, overflow) = x.overflowing_mul(y);
    if !overflow && !d.is_zero() {
        let (q, r) = z.div_rem(d);
        return Ok((q, !r.is_zero()));
    }
    let (p1, p0) = evm::full_mul(x, y);
    // if iszero(gt(d, p1)) revert FullMulDivFailed(): also refuses d == 0
    if d <= p1 {
        return Err(Revert::FullMulDivFailed);
    }
    let (q, r) = evm::div_rem_wide(p1, p0, d);
    Ok((q, !r.is_zero()))
}

/// `floor(x·y/d)` on the 512-bit product; `FullMulDivFailed` when `d == 0` or the quotient does not
/// fit a word.
///
/// port of FixedPointMathLib.fullMulDiv (FixedPointMathLib.sol:455).
pub(in crate::evm::protocol::unipool_v3::pair) fn full_mul_div(
    x: U256,
    y: U256,
    d: U256,
) -> Result<U256> {
    full_mul_div_rem(x, y, d).map(|(q, _)| q)
}

/// `ceil(x·y/d)` on the 512-bit product: [`full_mul_div`], then one more when `mulmod(x, y, d)` is
/// nonzero, `FullMulDivFailed` if that increment wraps.
///
/// port of FixedPointMathLib.fullMulDivUp (FixedPointMathLib.sol:548).
pub(in crate::evm::protocol::unipool_v3::pair) fn full_mul_div_up(
    x: U256,
    y: U256,
    d: U256,
) -> Result<U256> {
    let (z, inexact) = full_mul_div_rem(x, y, d)?;
    if inexact {
        // z := add(z, 1); if iszero(z) revert FullMulDivFailed()
        let z = add(z, U256::ONE);
        if z.is_zero() {
            return Err(Revert::FullMulDivFailed);
        }
        return Ok(z);
    }
    Ok(z)
}

/// `floor(x·y/d)` modulo 2^256 with no check (behaviour undefined when `d == 0` or the quotient
/// does not fit).
///
/// port of FixedPointMathLib.fullMulDivUnchecked (FixedPointMathLib.sol:517), its assembly word for
/// word.
pub(super) fn full_mul_div_unchecked(x: U256, y: U256, d: U256) -> U256 {
    let z = mul(x, y);
    let mm = mulmod(x, y, U256::MAX);
    let p1 = sub(mm, add(z, evm::lt(mm, z)));
    let t = and(d, sub(U256::ZERO, d));
    let r = mulmod(x, y, d);
    let d = div(d, t);
    let two = U256::from_limbs([2, 0, 0, 0]);
    let mut inv = xor(two, mul(U256::from_limbs([3, 0, 0, 0]), d));
    inv = mul(inv, sub(two, mul(d, inv)));
    inv = mul(inv, sub(two, mul(d, inv)));
    inv = mul(inv, sub(two, mul(d, inv)));
    inv = mul(inv, sub(two, mul(d, inv)));
    inv = mul(inv, sub(two, mul(d, inv)));
    mul(
        or(mul(sub(p1, gt(r, z)), add(div(sub(U256::ZERO, t), t), U256::ONE)), div(sub(z, r), t)),
        mul(sub(two, mul(d, inv)), inv),
    )
}

/// `floor(x·y/d)` on a 256-bit product; `MulDivFailed` when `x·y` overflows or `d == 0`.
///
/// port of FixedPointMathLib.mulDiv (FixedPointMathLib.sol:595):
/// `if iszero(mul(or(iszero(x), eq(div(z, x), y)), d)) revert MulDivFailed(); z := div(z, d)`.
fn mul_div(x: U256, y: U256, d: U256) -> Result<U256> {
    let (z, overflow) = x.overflowing_mul(y);
    if overflow || d.is_zero() {
        return Err(Revert::MulDivFailed);
    }
    Ok(div(z, d))
}

/// `ceil(x·y/d)` on a 256-bit product; `MulDivFailed` when `x·y` overflows or `d == 0`.
///
/// port of FixedPointMathLib.mulDivUp (FixedPointMathLib.sol:610): `z := add(iszero(iszero(mod(z,
/// d))), div(z, d))`.
pub(in crate::evm::protocol::unipool_v3::pair) fn mul_div_up(
    x: U256,
    y: U256,
    d: U256,
) -> Result<U256> {
    let (z, overflow) = x.overflowing_mul(y);
    if overflow || d.is_zero() {
        return Err(Revert::MulDivFailed);
    }
    Ok(add(iszero(iszero(rem(z, d))), div(z, d)))
}

/// `ceil(x/d)`; `DivFailed` when `d == 0`.
///
/// port of FixedPointMathLib.divUp (FixedPointMathLib.sol:645): `z := add(iszero(iszero(mod(x,
/// d))), div(x, d))`.
pub(in crate::evm::protocol::unipool_v3::pair) fn div_up(x: U256, d: U256) -> Result<U256> {
    if d.is_zero() {
        return Err(Revert::DivFailed);
    }
    Ok(add(iszero(iszero(rem(x, d))), div(x, d)))
}

/// [`mul_div`], then the result truncated to its low 128 bits (`uint128(...)`, no check).
///
/// port of MathUtils.mulDivUnchecked (MathUtils.sol:35).
pub(in crate::evm::protocol::unipool_v3::pair) fn mul_div_unchecked(
    x: U256,
    y: U256,
    d: U256,
) -> Result<U256> {
    Ok(and(mul_div(x, y, d)?, MAX_UINT128))
}

/// The `uint128` `x − y` of an `unchecked` block: wrapping modulo 2^128.
///
/// port of MathUtils.rawSub (MathUtils.sol:43).
pub(in crate::evm::protocol::unipool_v3::pair) fn raw_sub128(x: U256, y: U256) -> U256 {
    and(sub(x, y), MAX_UINT128)
}
