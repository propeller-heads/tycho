// SPDX-License-Identifier: LicenseRef-Fynd-License-1.1
//! solady 0.1.17's roots, ported from their assembly word for word (EVM semantics: a division by
//! zero is zero, an addition or multiplication wraps), so the answer is the one the bytecode
//! computes whatever the proof of its rounding says.

use ruint::uint;

use super::{
    super::U256,
    evm::{add, div, gt, iszero, lt, mul, mulmod, or, rem, shl, shl_u, shr, shr_u, sub, xor},
    muldiv::full_mul_div_unchecked,
};

const WAD: U256 = uint!(1000000000000000000_U256);
const TEN_POW_9: U256 = uint!(1000000000_U256);
const TEN_POW_12: U256 = uint!(1000000000000_U256);
const TEN_POW_36: U256 = uint!(1000000000000000000000000000000000000_U256);
const THREE: U256 = uint!(3_U256);

/// `floor(√x)`.
///
/// port of FixedPointMathLib.sqrt (FixedPointMathLib.sol:775).
pub(in crate::evm::protocol::unipool_v3::pair) fn sqrt(x: U256) -> U256 {
    // z := 181
    let mut z = uint!(181_U256);
    // r := shl(7, lt(0xff…ff (136 bits), x)), then the 72-, 40- and 24-bit steps
    let mut r = shl_u(7, lt(uint!(0xffffffffffffffffffffffffffffffffff_U256), x));
    r = or(r, shl_u(6, lt(uint!(0xffffffffffffffffff_U256), shr(r, x))));
    r = or(r, shl_u(5, lt(uint!(0xffffffffff_U256), shr(r, x))));
    r = or(r, shl_u(4, lt(uint!(0xffffff_U256), shr(r, x))));
    // z := shl(shr(1, r), z)
    z = shl(shr_u(1, r), z);
    // z := shr(18, mul(z, add(shr(r, x), 65536)))
    z = shr_u(18, mul(z, add(shr(r, x), uint!(65536_U256))));
    // seven Babylonian steps: z := shr(1, add(z, div(x, z)))
    for _ in 0..7 {
        z = shr_u(1, add(z, div(x, z)));
    }
    // z := sub(z, lt(div(x, z), z))
    sub(z, lt(div(x, z), z))
}

/// `floor(∛x)`.
///
/// port of FixedPointMathLib.cbrt (FixedPointMathLib.sol:833).
fn cbrt(x: U256) -> U256 {
    let mut r = shl_u(7, lt(uint!(0xffffffffffffffffffffffffffffffff_U256), x));
    r = or(r, shl_u(6, lt(uint!(0xffffffffffffffff_U256), shr(r, x))));
    r = or(r, shl_u(5, lt(uint!(0xffffffff_U256), shr(r, x))));
    r = or(r, shl_u(4, lt(uint!(0xffff_U256), shr(r, x))));
    r = or(r, shl_u(3, lt(uint!(0xff_U256), shr(r, x))));
    // z := div(shl(div(r, 3), shl(lt(0xf, shr(r, x)), 0xf)), xor(7, mod(r, 3)))
    let mut z = div(
        shl(div(r, THREE), shl(lt(uint!(0xf_U256), shr(r, x)), uint!(0xf_U256))),
        xor(uint!(7_U256), rem(r, THREE)),
    );
    // seven Newton steps: z := div(add(add(div(x, mul(z, z)), z), z), 3)
    for _ in 0..7 {
        z = div(add(add(div(x, mul(z, z)), z), z), THREE);
    }
    // z := sub(z, lt(div(x, mul(z, z)), z))
    sub(z, lt(div(x, mul(z, z)), z))
}

/// `floor(√x)` denominated in WAD: `floor(√(x·10^18))`.
///
/// port of FixedPointMathLib.sqrtWad (FixedPointMathLib.sol:857).
pub(in crate::evm::protocol::unipool_v3::pair) fn sqrt_wad(x: U256) -> U256 {
    // unchecked { if (x <= type(uint256).max / 10 ** 18) return sqrt(x * 10 ** 18);
    if x <= div(U256::MAX, WAD) {
        return sqrt(mul(x, WAD));
    }
    // z = (1 + sqrt(x)) * 10 ** 9; z = (fullMulDivUnchecked(x, 10 ** 18, z) + z) >> 1; }
    let mut z = mul(add(U256::ONE, sqrt(x)), TEN_POW_9);
    z = shr_u(1, add(full_mul_div_unchecked(x, WAD, z), z));
    // z := sub(z, gt(999999999999999999, sub(mulmod(z, z, x), 1)))
    sub(z, gt(uint!(999999999999999999_U256), sub(mulmod(z, z, x), U256::ONE)))
}

/// `floor(∛x)` denominated in WAD: `floor(∛(x·10^36))`.
///
/// port of FixedPointMathLib.cbrtWad (FixedPointMathLib.sol:872).
pub(in crate::evm::protocol::unipool_v3::pair) fn cbrt_wad(x: U256) -> U256 {
    // unchecked { if (x <= type(uint256).max / 10 ** 36) return cbrt(x * 10 ** 36);
    if x <= div(U256::MAX, TEN_POW_36) {
        return cbrt(mul(x, TEN_POW_36));
    }
    // z = (1 + cbrt(x)) * 10 ** 12; z = (fullMulDivUnchecked(x, 10 ** 36, z * z) + z + z) / 3; }
    let mut z = mul(add(U256::ONE, cbrt(x)), TEN_POW_12);
    z = div(add(add(full_mul_div_unchecked(x, TEN_POW_36, mul(z, z)), z), z), THREE);
    // let p := x; scaled by 10^17, 10^8 or 100 so it sits in the top bits
    let mut p = x;
    if shr_u(229, p).is_zero() {
        if shr_u(199, p).is_zero() {
            p = mul(p, uint!(100000000000000000_U256));
        } else {
            p = mul(p, uint!(100000000_U256));
        }
    } else if shr_u(249, p).is_zero() {
        p = mul(p, uint!(100_U256));
    }
    // let t := mulmod(mul(z, z), z, p); z := sub(z, gt(lt(t, shr(1, p)), iszero(t)))
    let t = mulmod(mul(z, z), z, p);
    sub(z, gt(lt(t, shr_u(1, p)), iszero(t)))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `cbrt` alone, as the deployed library answers (its callers reach it through `cbrt_wad`, on
    /// other inputs): just below a cube, and a 120-bit input.
    #[test]
    fn test_cbrt_as_the_deployed_library() {
        for (x, root) in
            [("7", "1"), ("26", "2"), ("1547421036951111970322408282530517055", "1156652317226")]
        {
            assert_eq!(cbrt(x.parse().unwrap()), root.parse::<U256>().unwrap(), "cbrt({x})");
        }
    }
}
