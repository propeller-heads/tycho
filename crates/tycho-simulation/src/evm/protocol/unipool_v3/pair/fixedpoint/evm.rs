// SPDX-License-Identifier: LicenseRef-Fynd-License-1.1
//! The EVM's word operators, for the ports of assembly blocks and `unchecked` code: every operation
//! wraps modulo 2^256, a division or modulo by zero is zero, a shift of 256 or more is zero (all
//! ones for a negative `sar`), and a comparison is the word 0 or 1. Each function is the opcode it
//! is named after, operands in the opcode's order (`shl(n, x)` shifts `x` by `n`).

use super::super::U256;

/// `2^255`, the sign bit; as an int256 word, `type(int256).min`.
pub(super) const MIN_INT256: U256 = U256::from_limbs([0, 0, 0, 0x8000_0000_0000_0000]);

/// `ADD`.
pub(in crate::evm::protocol::unipool_v3::pair) const fn add(a: U256, b: U256) -> U256 {
    a.wrapping_add(b)
}

/// `SUB`.
pub(in crate::evm::protocol::unipool_v3::pair) const fn sub(a: U256, b: U256) -> U256 {
    a.wrapping_sub(b)
}

/// `MUL`.
pub(in crate::evm::protocol::unipool_v3::pair) const fn mul(a: U256, b: U256) -> U256 {
    a.wrapping_mul(b)
}

/// `DIV`: zero for a zero divisor.
pub(in crate::evm::protocol::unipool_v3::pair) fn div(a: U256, b: U256) -> U256 {
    a.checked_div(b).unwrap_or(U256::ZERO)
}

/// `MOD`: zero for a zero modulus.
pub(in crate::evm::protocol::unipool_v3::pair) fn rem(a: U256, b: U256) -> U256 {
    a.checked_rem(b).unwrap_or(U256::ZERO)
}

/// `MULMOD`: the 512-bit product modulo `n`, zero for a zero `n`.
pub(in crate::evm::protocol::unipool_v3::pair) fn mulmod(a: U256, b: U256, n: U256) -> U256 {
    a.mul_mod(b, n)
}

/// The shift amount `n` as a `usize` when it is below 256 (a shift of 256 or more clears the word).
fn shift_amount(n: U256) -> Option<usize> {
    let [low, ..] = n.into_limbs();
    if n < U256::from_limbs([256, 0, 0, 0]) {
        usize::try_from(low).ok()
    } else {
        None
    }
}

/// `SHL(n, x)`.
pub(in crate::evm::protocol::unipool_v3::pair) fn shl(n: U256, x: U256) -> U256 {
    shift_amount(n).map_or(U256::ZERO, |s| x.wrapping_shl(s))
}

/// `SHR(n, x)`.
pub(in crate::evm::protocol::unipool_v3::pair) fn shr(n: U256, x: U256) -> U256 {
    shift_amount(n).map_or(U256::ZERO, |s| x.wrapping_shr(s))
}

/// `SHL(n, x)` by a small shift amount (`n` as a machine integer; 256 or more clears the word).
pub(in crate::evm::protocol::unipool_v3::pair) const fn shl_u(n: usize, x: U256) -> U256 {
    x.wrapping_shl(n)
}

/// `SHR(n, x)` by a small shift amount.
pub(in crate::evm::protocol::unipool_v3::pair) const fn shr_u(n: usize, x: U256) -> U256 {
    x.wrapping_shr(n)
}

/// `SAR(n, x)` by a small shift amount.
pub(super) const fn sar_u(n: usize, x: U256) -> U256 {
    x.arithmetic_shr(n)
}

/// A boolean as the EVM's word: 1 or 0.
pub(in crate::evm::protocol::unipool_v3::pair) const fn word(b: bool) -> U256 {
    if b {
        U256::ONE
    } else {
        U256::ZERO
    }
}

/// `LT(a, b)`.
pub(in crate::evm::protocol::unipool_v3::pair) fn lt(a: U256, b: U256) -> U256 {
    word(a < b)
}

/// `GT(a, b)`.
pub(in crate::evm::protocol::unipool_v3::pair) fn gt(a: U256, b: U256) -> U256 {
    word(a > b)
}

/// `EQ(a, b)`.
pub(in crate::evm::protocol::unipool_v3::pair) fn eq(a: U256, b: U256) -> U256 {
    word(a == b)
}

/// `ISZERO(a)`.
pub(in crate::evm::protocol::unipool_v3::pair) fn iszero(a: U256) -> U256 {
    word(a.is_zero())
}

/// `AND`.
pub(in crate::evm::protocol::unipool_v3::pair) fn and(a: U256, b: U256) -> U256 {
    a & b
}

/// `OR`.
pub(in crate::evm::protocol::unipool_v3::pair) fn or(a: U256, b: U256) -> U256 {
    a | b
}

/// `XOR`.
pub(super) fn xor(a: U256, b: U256) -> U256 {
    a ^ b
}

/// `BYTE(n, x)`: the `n`-th byte of `x` counting from the most significant, zero for `n` of 32 or
/// more.
pub(super) fn byte(n: U256, x: U256) -> U256 {
    match shift_amount(n) {
        Some(i) if i < 32 => and(
            x.wrapping_shr(248usize.wrapping_sub(i.wrapping_mul(8))),
            U256::from_limbs([0xff, 0, 0, 0]),
        ),
        _ => U256::ZERO,
    }
}

/// Whether the int256 word `x` is negative (its sign bit).
pub(in crate::evm::protocol::unipool_v3::pair) const fn is_neg(x: U256) -> bool {
    x.bit(255)
}

/// `SLT(a, b)` as a boolean: the signed comparison of two int256 words.
pub(in crate::evm::protocol::unipool_v3::pair) fn slt(a: U256, b: U256) -> bool {
    match (is_neg(a), is_neg(b)) {
        (true, false) => true,
        (false, true) => false,
        _ => a < b,
    }
}

/// `SGT(a, b)` as a boolean.
pub(in crate::evm::protocol::unipool_v3::pair) fn sgt(a: U256, b: U256) -> bool {
    slt(b, a)
}

/// The magnitude of the int256 word `x` as a uint256 (`type(int256).min` gives 2^255).
pub(super) const fn abs(x: U256) -> U256 {
    if is_neg(x) {
        x.wrapping_neg()
    } else {
        x
    }
}

/// `SDIV(a, b)`: the quotient truncated toward zero, zero for a zero divisor, `min / -1 = min`.
pub(super) fn sdiv(a: U256, b: U256) -> U256 {
    let q = div(abs(a), abs(b));
    if is_neg(a) == is_neg(b) {
        q
    } else {
        q.wrapping_neg()
    }
}

/// The 512-bit product `a·b` as its high and low words: the `[p1 p0]` an assembly block builds from
/// `mul(a, b)` and `mulmod(a, b, not(0))`.
pub(super) fn full_mul(a: U256, b: U256) -> (U256, U256) {
    let p: ruint::Uint<512, 8> = a.widening_mul(b);
    let [l0, l1, l2, l3, h0, h1, h2, h3] = p.into_limbs();
    (U256::from_limbs([h0, h1, h2, h3]), U256::from_limbs([l0, l1, l2, l3]))
}

/// The 512-bit `[hi lo]` divided by `d`, for `hi < d` (so the quotient fits a word): the quotient
/// and the remainder.
pub(super) fn div_rem_wide(hi: U256, lo: U256, d: U256) -> (U256, U256) {
    if d <= hi {
        // outside the contract: no caller divides by zero or past a word (they revert first)
        return (U256::ZERO, U256::ZERO);
    }
    let [l0, l1, l2, l3] = lo.into_limbs();
    let [h0, h1, h2, h3] = hi.into_limbs();
    let [d0, d1, d2, d3] = d.into_limbs();
    let n = ruint::Uint::<512, 8>::from_limbs([l0, l1, l2, l3, h0, h1, h2, h3]);
    let (q, r) = n.div_rem(ruint::Uint::<512, 8>::from_limbs([d0, d1, d2, d3, 0, 0, 0, 0]));
    let [q0, q1, q2, q3, ..] = q.into_limbs();
    let [r0, r1, r2, r3, ..] = r.into_limbs();
    (U256::from_limbs([q0, q1, q2, q3]), U256::from_limbs([r0, r1, r2, r3]))
}
