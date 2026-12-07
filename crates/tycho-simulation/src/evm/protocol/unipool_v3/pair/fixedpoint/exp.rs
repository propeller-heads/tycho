// SPDX-License-Identifier: LicenseRef-Fynd-License-1.1
//! solady 0.1.17's `expWad` and `lnWad`. Both run in an `unchecked` block or in assembly: every
//! operation below wraps on the int256 word, `>>` of a signed value is the arithmetic shift
//! (`SAR`), `/` of signed values is `SDIV`.

use ruint::uint;

use super::{
    super::{Result, Revert, U256},
    evm::{add, and, byte, lt, mul, or, sar_u, sdiv, sgt, shl, shl_u, shr, shr_u, slt, sub, xor},
};

const EXP_MIN_X: U256 = uint!(41446531673892822313_U256).wrapping_neg();
const EXP_MAX_X: U256 = uint!(135305999368893231589_U256);
const FIVE_POW_18: U256 = uint!(3814697265625_U256);
const LN2_X96: U256 = uint!(54916777467707473351141471128_U256);
const TWO_POW_95: U256 = uint!(39614081257132168796771975168_U256);
const EXP_Y0: U256 = uint!(1346386616545796478920950773328_U256);
const EXP_Y1: U256 = uint!(57155421227552351082224309758442_U256);
const EXP_P0: U256 = uint!(94201549194550492254356042504812_U256);
const EXP_P1: U256 = uint!(28719021644029726153956944680412240_U256);
const EXP_P2: U256 = uint!(4385272521454847904659076985693276_U256);
const EXP_Q0: U256 = uint!(2855989394907223263936484059900_U256);
const EXP_Q1: U256 = uint!(50020603652535783019961831881945_U256);
const EXP_Q2: U256 = uint!(533845033583426703283633433725380_U256);
const EXP_Q3: U256 = uint!(3604857256930695427073651918091429_U256);
const EXP_Q4: U256 = uint!(14423608567350463180887372962807573_U256);
const EXP_Q5: U256 = uint!(26449188498355588339934803723976023_U256);
const EXP_SCALE: U256 = uint!(3822833074963236453042738258902158003155416615667_U256);

/// `exp(x)` for an int256 WAD `x`, as an int256 WAD (two's-complement words in and out): 0 at or
/// below −41.446…·1e18, `ExpOverflow()` at or above 135.305…·1e18.
///
/// port of FixedPointMathLib.expWad (FixedPointMathLib.sol:207).
pub(in crate::evm::protocol::unipool_v3::pair) fn exp_wad(x: U256) -> Result<U256> {
    // if (x <= -41446531673892822313) return r;
    if !sgt(x, EXP_MIN_X) {
        return Ok(U256::ZERO);
    }
    // if iszero(slt(x, 135305999368893231589)) revert ExpOverflow()
    if !slt(x, EXP_MAX_X) {
        return Err(Revert::ExpOverflow);
    }
    // x = (x << 78) / 5 ** 18;
    let x = sdiv(shl_u(78, x), FIVE_POW_18);
    // int256 k = ((x << 96) / 54916777467707473351141471128 + 2 ** 95) >> 96;
    let k = sar_u(96, add(sdiv(shl_u(96, x), LN2_X96), TWO_POW_95));
    // x = x - k * 54916777467707473351141471128;
    let x = sub(x, mul(k, LN2_X96));
    // int256 y = x + 1346386616545796478920950773328;
    let mut y = add(x, EXP_Y0);
    // y = ((y * x) >> 96) + 57155421227552351082224309758442;
    y = add(sar_u(96, mul(y, x)), EXP_Y1);
    // int256 p = y + x - 94201549194550492254356042504812;
    let mut p = sub(add(y, x), EXP_P0);
    // p = ((p * y) >> 96) + 28719021644029726153956944680412240;
    p = add(sar_u(96, mul(p, y)), EXP_P1);
    // p = p * x + (4385272521454847904659076985693276 << 96);
    p = add(mul(p, x), shl_u(96, EXP_P2));
    // int256 q = x - 2855989394907223263936484059900;
    let mut q = sub(x, EXP_Q0);
    // q = ((q * x) >> 96) + 50020603652535783019961831881945; … five times, alternating signs
    q = add(sar_u(96, mul(q, x)), EXP_Q1);
    q = sub(sar_u(96, mul(q, x)), EXP_Q2);
    q = add(sar_u(96, mul(q, x)), EXP_Q3);
    q = sub(sar_u(96, mul(q, x)), EXP_Q4);
    q = add(sar_u(96, mul(q, x)), EXP_Q5);
    // r := sdiv(p, q)
    let r = sdiv(p, q);
    // r = int256((uint256(r) * 3822833074963236453042738258902158003155416615667) >> uint256(195 -
    // k));
    Ok(shr(sub(uint!(195_U256), k), mul(r, EXP_SCALE)))
}

const LN_DEBRUIJN: U256 = uint!(0x8421084210842108cc6318c6db6d54be_U256);
const LN_TABLE: U256 =
    uint!(0xf8f9f9faf9fdfafbf9fdfcfdfafbfcfef9fafdfafcfcfbfefafafcfbffffffff_U256);
const LN_P0: U256 = uint!(43456485725739037958740375743393_U256);
const LN_P1: U256 = uint!(24828157081833163892658089445524_U256);
const LN_P2: U256 = uint!(3273285459638523848632254066296_U256);
const LN_P3: U256 = uint!(11111509109440967052023855526967_U256);
const LN_P4: U256 = uint!(45023709667254063763336534515857_U256);
const LN_P5: U256 = uint!(14706773417378608786704636184526_U256);
const LN_P6: U256 = uint!(795164235651350426258249787498_U256);
const LN_Q0: U256 = uint!(5573035233440673466300451813936_U256);
const LN_Q1: U256 = uint!(71694874799317883764090561454958_U256);
const LN_Q2: U256 = uint!(283447036172924575727196451306956_U256);
const LN_Q3: U256 = uint!(401686690394027663651624208769553_U256);
const LN_Q4: U256 = uint!(204048457590392012362485061816622_U256);
const LN_Q5: U256 = uint!(31853899698501571402653359427138_U256);
const LN_Q6: U256 = uint!(909429971244387300277376558375_U256);
const LN_SCALE: U256 = uint!(1677202110996718588342820967067443963516166_U256);
const LN_LN2: U256 =
    uint!(16597577552685614221487285958193947469193820559219878177908093499208371_U256);
const LN_BASE: U256 =
    uint!(600920179829731861736702779321621459595472258049074101567377883020018308_U256);

/// `ln(x)` for an int256 WAD `x > 0`, as an int256 WAD; `LnWadUndefined()` when `x <= 0`.
///
/// port of FixedPointMathLib.lnWad (FixedPointMathLib.sol:277), its assembly word for word.
pub(in crate::evm::protocol::unipool_v3::pair) fn ln_wad(x: U256) -> Result<U256> {
    // r := shl(7, lt(0xff…ff (128 bits), x)), then the 64-, 32-, 16- and 8-bit steps, on x as
    // unsigned
    let mut r = shl_u(7, lt(uint!(0xffffffffffffffffffffffffffffffff_U256), x));
    r = or(r, shl_u(6, lt(uint!(0xffffffffffffffff_U256), shr(r, x))));
    r = or(r, shl_u(5, lt(uint!(0xffffffff_U256), shr(r, x))));
    r = or(r, shl_u(4, lt(uint!(0xffff_U256), shr(r, x))));
    r = or(r, shl_u(3, lt(uint!(0xff_U256), shr(r, x))));
    // if iszero(sgt(x, 0)) revert LnWadUndefined()
    if !sgt(x, U256::ZERO) {
        return Err(Revert::LnWadUndefined);
    }
    // r := xor(r, byte(and(0x1f, shr(shr(r, x), 0x8421…54be)), 0xf8f9…ffff))
    r = xor(r, byte(and(uint!(0x1f_U256), shr(shr(r, x), LN_DEBRUIJN)), LN_TABLE));
    // x := shr(159, shl(r, x))
    let x = shr_u(159, shl(r, x));
    // p := sub(sar(96, mul(add(P0, sar(96, mul(add(P1, sar(96, mul(add(P2, x), x))), x))), x)), P3)
    let mut p = sub(
        sar_u(
            96,
            mul(add(LN_P0, sar_u(96, mul(add(LN_P1, sar_u(96, mul(add(LN_P2, x), x))), x))), x),
        ),
        LN_P3,
    );
    // p := sub(sar(96, mul(p, x)), P4); p := sub(sar(96, mul(p, x)), P5); p := sub(mul(p, x),
    // shl(96, P6))
    p = sub(sar_u(96, mul(p, x)), LN_P4);
    p = sub(sar_u(96, mul(p, x)), LN_P5);
    p = sub(mul(p, x), shl_u(96, LN_P6));
    // q := add(Q0, x), then q := add(Qi, sar(96, mul(x, q))) six times
    let mut q = add(LN_Q0, x);
    for c in [LN_Q1, LN_Q2, LN_Q3, LN_Q4, LN_Q5, LN_Q6] {
        q = add(c, sar_u(96, mul(x, q)));
    }
    // p := sdiv(p, q); p := mul(scale, p); p := add(mul(ln2, sub(159, r)), p); p := add(base, p); r
    // := sar(174, p)
    p = sdiv(p, q);
    p = mul(LN_SCALE, p);
    p = add(mul(LN_LN2, sub(uint!(159_U256), r)), p);
    p = add(LN_BASE, p);
    Ok(sar_u(174, p))
}
