// SPDX-License-Identifier: LicenseRef-Fynd-License-1.1
//! Solidity 0.8's checked operators. A checked uint256 or int256 operation that leaves its type
//! reverts with `Panic(0x11)`; a division or modulo by zero reverts with `Panic(0x12)`. Each
//! function is one operator of one expression: a Solidity expression `a * b / c` is `div(mul(a,
//! b)?, c)?`, in that order, never fused. The deployment is compiled through via-IR, which
//! evaluates a binary operator's left operand before its right one: a port writes the `?` of the
//! left operand first.
//!
//! An `unchecked` block wraps instead: its operators are [`super::evm`]'s, and the porting code
//! says so.

use super::{
    super::{
        revert::{PANIC_DIV_BY_ZERO, PANIC_OVERFLOW},
        Result, Revert, U256,
    },
    evm,
    units::MAX_UINT128,
};

const OVERFLOW: Revert = Revert::Panic(PANIC_OVERFLOW);
const DIV_BY_ZERO: Revert = Revert::Panic(PANIC_DIV_BY_ZERO);

/// The checked uint256 `x + y`.
pub(in crate::evm::protocol::unipool_v3::pair) fn add(x: U256, y: U256) -> Result<U256> {
    x.checked_add(y).ok_or(OVERFLOW)
}

/// The checked `uint128` `x + y`.
pub(in crate::evm::protocol::unipool_v3::pair) fn add128(x: U256, y: U256) -> Result<U256> {
    let z = add(x, y)?;
    if z > MAX_UINT128 {
        return Err(OVERFLOW);
    }
    Ok(z)
}

/// The checked uint256 `x - y`.
pub(in crate::evm::protocol::unipool_v3::pair) fn sub(x: U256, y: U256) -> Result<U256> {
    x.checked_sub(y).ok_or(OVERFLOW)
}

/// The checked uint256 `x * y`.
pub(in crate::evm::protocol::unipool_v3::pair) fn mul(x: U256, y: U256) -> Result<U256> {
    x.checked_mul(y).ok_or(OVERFLOW)
}

/// The checked uint256 `x / y` (floor).
pub(in crate::evm::protocol::unipool_v3::pair) fn div(x: U256, y: U256) -> Result<U256> {
    x.checked_div(y).ok_or(DIV_BY_ZERO)
}

/// The checked uint256 `x % y`.
pub(in crate::evm::protocol::unipool_v3::pair) fn rem(x: U256, y: U256) -> Result<U256> {
    x.checked_rem(y).ok_or(DIV_BY_ZERO)
}

/// [`add`] with a small constant right operand (`x + 1`).
pub(in crate::evm::protocol::unipool_v3::pair) fn add_u(x: U256, y: u64) -> Result<U256> {
    add(x, U256::from(y))
}

/// [`div`] with a small constant divisor.
pub(in crate::evm::protocol::unipool_v3::pair) fn div_u(x: U256, y: u64) -> Result<U256> {
    div(x, U256::from(y))
}

/// The checked int256 `x + y` on two's-complement words.
pub(in crate::evm::protocol::unipool_v3::pair) fn sadd(x: U256, y: U256) -> Result<U256> {
    let z = x.wrapping_add(y);
    // overflow iff both operands share a sign the result does not
    if evm::is_neg(x) == evm::is_neg(y) && evm::is_neg(z) != evm::is_neg(x) {
        return Err(OVERFLOW);
    }
    Ok(z)
}

/// The checked int256 `x - y`.
pub(in crate::evm::protocol::unipool_v3::pair) fn ssub(x: U256, y: U256) -> Result<U256> {
    let z = x.wrapping_sub(y);
    // overflow iff the operands differ in sign and the result's sign is not x's
    if evm::is_neg(x) != evm::is_neg(y) && evm::is_neg(z) != evm::is_neg(x) {
        return Err(OVERFLOW);
    }
    Ok(z)
}

/// The checked int256 `x * y`.
pub(in crate::evm::protocol::unipool_v3::pair) fn smul(x: U256, y: U256) -> Result<U256> {
    // the magnitudes' product must fit 2^255 (2^255 exactly only for a negative result)
    let p = evm::abs(x)
        .checked_mul(evm::abs(y))
        .ok_or(OVERFLOW)?;
    let negative = evm::is_neg(x) != evm::is_neg(y);
    if evm::is_neg(p) && !(negative && p == evm::MIN_INT256) {
        return Err(OVERFLOW);
    }
    Ok(if negative { p.wrapping_neg() } else { p })
}

/// The checked int256 `x / y`, truncated toward zero: `Panic(0x12)` on a zero divisor,
/// `Panic(0x11)` on `type(int256).min / -1`.
pub(in crate::evm::protocol::unipool_v3::pair) fn sdiv(x: U256, y: U256) -> Result<U256> {
    if y.is_zero() {
        return Err(DIV_BY_ZERO);
    }
    if x == evm::MIN_INT256 && y == U256::MAX {
        return Err(OVERFLOW);
    }
    Ok(evm::sdiv(x, y))
}

/// The checked int256 `-x`: `Panic(0x11)` on `type(int256).min`.
pub(in crate::evm::protocol::unipool_v3::pair) fn neg(x: U256) -> Result<U256> {
    if x == evm::MIN_INT256 {
        return Err(OVERFLOW);
    }
    Ok(x.wrapping_neg())
}

/// The signed `x < y` on int256 words.
pub(in crate::evm::protocol::unipool_v3::pair) fn slt(x: U256, y: U256) -> bool {
    evm::slt(x, y)
}

/// The signed `x > y` on int256 words.
pub(in crate::evm::protocol::unipool_v3::pair) fn sgt(x: U256, y: U256) -> bool {
    evm::sgt(x, y)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What no recorded swap overflows. `type(int256).min` has no opposite.
    #[test]
    fn test_the_ends_of_the_types() {
        assert_eq!(add128(MAX_UINT128 - U256::ONE, U256::ONE), Ok(MAX_UINT128));
        assert_eq!(add128(MAX_UINT128, U256::ONE), Err(OVERFLOW));
        let (min, minus_one) = (evm::MIN_INT256, U256::MAX);
        assert_eq!(neg(min), Err(OVERFLOW));
        assert_eq!(sadd(min, minus_one), Err(OVERFLOW));
        assert_eq!(ssub(min, U256::ONE), Err(OVERFLOW));
        assert_eq!(sdiv(min, U256::ZERO), Err(DIV_BY_ZERO));
        assert_eq!(smul(min, U256::ONE), Ok(min));
        assert_eq!(smul(min, minus_one), Err(OVERFLOW));
        assert_eq!(sdiv(min, U256::ONE), Ok(min));
        assert_eq!(sdiv(min, minus_one), Err(OVERFLOW));
        assert_eq!(sdiv(U256::ONE, minus_one), Ok(minus_one));
    }
}
