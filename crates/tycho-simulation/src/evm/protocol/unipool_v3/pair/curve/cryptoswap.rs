// SPDX-License-Identifier: LicenseRef-Fynd-License-1.1
//! The port of `CryptoSwapMath.sol`: D and y solvers, the Cardano seed, `get_p`, the fee rates, the
//! exact-in legs and the value units. CryptoSwapMath has no `unchecked` block: every `+ − * /`
//! below is checked (`fp::add` … `fp::div`), in the source's operation order, a binary operator's
//! left operand first (via-IR).

use ruint::uint;

use super::{
    super::{
        fixedpoint::{self as fp, WAD},
        revert::PANIC_ARRAY_INDEX,
        Result, Revert, U256,
    },
    types::{
        State, A_MULTIPLIER, MAX_A, MAX_D, MAX_GAMMA, MAX_GAMMA_SMALL, MAX_ITER, MAX_X, MIN_A,
        MIN_D, MIN_GAMMA, MIN_X, MIN_X_RATIO, SEEDED_MAX_ITER,
    },
};

/// `CryptoSwapMath.WAD_SQ`, 1e36 (CryptoSwapMath.sol:37).
pub(super) const WAD_SQ: U256 = uint!(1000000000000000000000000000000000000_U256);
pub(super) const ZERO: U256 = U256::ZERO;
pub(super) const ONE: U256 = U256::ONE;
pub(super) const TWO: U256 = uint!(2_U256);
const THREE: U256 = uint!(3_U256);
pub(super) const FOUR: U256 = uint!(4_U256);
const SIXTEEN: U256 = uint!(16_U256);
const TWENTY_SEVEN: U256 = uint!(27_U256);
const TWO_WAD: U256 = uint!(2000000000000000000_U256);
pub(super) const THREE_WAD: U256 = uint!(3000000000000000000_U256);
const FOUR_WAD: U256 = uint!(4000000000000000000_U256);
const EIGHT_WAD: U256 = uint!(8000000000000000000_U256);
const FOUR_WAD_SQ: U256 = uint!(4000000000000000000000000000000000000_U256);
const HUNDRED_WAD: U256 = uint!(100000000000000000000_U256);
const WAD_OVER_128: U256 = uint!(7812500000000000_U256);
const TEN_POW_14: U256 = uint!(100000000000000_U256);
const TEN_POW_16: U256 = uint!(10000000000000000_U256);
const HUNDRED: U256 = uint!(100_U256);
/// `10 ** 36 / 2`, folded by the compiler.
pub(super) const WAD_SQ_HALF: U256 = uint!(500000000000000000000000000000000000_U256);
/// `A_MULTIPLIER * WAD`, folded by the compiler.
const A_MUL_WAD: U256 = uint!(10000000000000000000000_U256);
/// `IWAD`, the int256 WAD (CryptoSwapConstants.sol:48), as its word.
const IWAD: U256 = WAD;
/// The Cardano `p` floor, `1e6` (CryptoSwapMath.sol:512).
const CARDANO_P_FLOOR: U256 = uint!(1000000_U256);

/// The `ann`/`gamma` gate every solver opens with: `CryptoSwapInvalidInput` outside the domain.
pub(super) fn check_params(ann: U256, gamma: U256) -> Result<()> {
    crate::evm::protocol::unipool_v3::gas::count(|work| &mut work.solves);
    if ann < MIN_A || ann > MAX_A || gamma < MIN_GAMMA || gamma > MAX_GAMMA {
        return Err(Revert::CryptoSwapInvalidInput);
    }
    Ok(())
}

/// `(hi, lo) = x0 >= x1 ? (x0, x1) : (x1, x0)`.
pub(super) fn sort_desc(x0: U256, x1: U256) -> (U256, U256) {
    if x0 >= x1 {
        (x0, x1)
    } else {
        (x1, x0)
    }
}

/// `lo * WAD / hi < MIN_X_RATIO` (checked; `hi` is at least `MIN_X` here).
pub(super) fn below_ratio(hi: U256, lo: U256) -> Result<bool> {
    Ok(fp::div(fp::mul(lo, WAD)?, hi)? < MIN_X_RATIO)
}

/// `a > b ? a - b : b - a`.
fn abs_diff(a: U256, b: U256) -> Result<U256> {
    if a > b {
        fp::sub(a, b)
    } else {
        fp::sub(b, a)
    }
}

/// The cold Newton solve of D. Relative geometry fails as `(0, false)`, the `[MIN_D, MAX_D]` band
/// as `(d, false)`; the parameter range, the largest balance's scale and non-convergence revert.
///
/// port of CryptoSwapMath._tryGetD (CryptoSwapMath.sol:132).
pub(in crate::evm::protocol::unipool_v3::pair) fn try_get_d(
    ann: U256,
    gamma: U256,
    x0: U256,
    x1: U256,
) -> Result<(U256, bool)> {
    check_params(ann, gamma)?;
    let (hi, lo) = sort_desc(x0, x1);
    if hi < MIN_X || hi > MAX_X {
        return Err(Revert::CryptoSwapInvalidInput);
    }
    if below_ratio(hi, lo)? {
        return Ok((ZERO, false));
    }
    // d_ = 2 * FixedPointMathLib.sqrt(hi * lo)
    let mut d = fp::mul(TWO, fp::sqrt(fp::mul(hi, lo)?))?;
    for _ in 0..MAX_ITER {
        let d_prev = d;
        if d.is_zero() {
            return Ok((ZERO, false));
        }
        d = newton_d_step(ann, gamma, hi, lo, d)?;
        if converged(d, d_prev)? {
            return classify_d(gamma, hi, lo, d);
        }
    }
    // below MIN_D the tolerance floors at 100 wei, which a high-gamma step's rounding can cycle
    // around: classified
    if !d.is_zero() && d < MIN_D {
        return classify_d(gamma, hi, lo, d);
    }
    Err(Revert::CryptoSwapConvergence)
}

/// The D loop's test `diff * 10 ** 14 < FixedPointMathLib.max(10 ** 16, d_)`.
fn converged(d: U256, d_prev: U256) -> Result<bool> {
    let diff = abs_diff(d, d_prev)?;
    Ok(fp::mul(diff, TEN_POW_14)? < fp::max(TEN_POW_16, d))
}

/// The verdict on a settled iterate: the `x/D` band `(0, false)`, then the `[MIN_D, MAX_D]` band
/// `(d, false)`.
///
/// port of CryptoSwapMath._classifyD (CryptoSwapMath.sol:210).
pub(super) fn classify_d(gamma: U256, hi: U256, lo: U256, d: U256) -> Result<(U256, bool)> {
    let lim_mul = lim_mul(gamma)?;
    // lower = 10 ** 36 / 2 / limMul; upper = limMul / 2
    let lower = fp::div(WAD_SQ_HALF, lim_mul)?;
    let upper = fp::div(lim_mul, TWO)?;
    let f0 = fp::div(fp::mul(hi, WAD)?, d)?;
    let f1 = fp::div(fp::mul(lo, WAD)?, d)?;
    if f0 < lower || f0 > upper || f1 < lower || f1 > upper {
        return Ok((ZERO, false));
    }
    if d < MIN_D || d > MAX_D {
        return Ok((d, false));
    }
    Ok((d, true))
}

/// One `newton_D` step, K0 carried at WAD².
///
/// port of CryptoSwapMath._newtonDStep (CryptoSwapMath.sol:235).
fn newton_d_step(ann: U256, gamma: U256, hi: U256, lo: U256, d: U256) -> Result<U256> {
    crate::evm::protocol::unipool_v3::gas::count(|work| &mut work.d_steps);
    let s = fp::add(hi, lo)?;
    // k0 = (4 * WAD_SQ).fullMulDiv(hi, d).fullMulDiv(lo, d)
    let k0 = fp::full_mul_div(fp::full_mul_div(FOUR_WAD_SQ, hi, d)?, lo, d)?;

    // g1k0Base = (gamma + WAD) * WAD; g1k0 = g1k0Base > k0 ? g1k0Base - k0 + 1 : k0 - g1k0Base + 1
    let g1k0_base = fp::mul(fp::add(gamma, WAD)?, WAD)?;
    let g1k0 = if g1k0_base > k0 {
        fp::add(fp::sub(g1k0_base, k0)?, ONE)?
    } else {
        fp::add(fp::sub(k0, g1k0_base)?, ONE)?
    };

    // mul1 = WAD.fullMulDiv(d, gamma); mul1 = mul1.fullMulDiv(g1k0, gamma * WAD);
    // mul1 = mul1.fullMulDiv(g1k0 * A_MULTIPLIER, ann * WAD)
    let mut mul1 = fp::full_mul_div(WAD, d, gamma)?;
    mul1 = fp::full_mul_div(mul1, g1k0, fp::mul(gamma, WAD)?)?;
    mul1 = fp::full_mul_div(mul1, fp::mul(g1k0, A_MULTIPLIER)?, fp::mul(ann, WAD)?)?;

    // mul2 = (4 * WAD).fullMulDiv(k0, g1k0)
    let mul2 = fp::full_mul_div(FOUR_WAD, k0, g1k0)?;
    // negFPrime = s + s.fullMulDiv(mul2, WAD) + mul1.fullMulDiv(2 * WAD, k0) - mul2.fullMulDiv(d,
    // WAD)
    let mut neg_f_prime = fp::add(s, fp::full_mul_div(s, mul2, WAD)?)?;
    neg_f_prime = fp::add(neg_f_prime, fp::full_mul_div(mul1, TWO_WAD, k0)?)?;
    neg_f_prime = fp::sub(neg_f_prime, fp::full_mul_div(mul2, d, WAD)?)?;

    // dPlus = d.fullMulDiv(negFPrime + s, negFPrime); dMinus = d.fullMulDiv(d, negFPrime)
    let d_plus = fp::full_mul_div(d, fp::add(neg_f_prime, s)?, neg_f_prime)?;
    let mut d_minus = fp::full_mul_div(d, d, neg_f_prime)?;
    // corr = d.fullMulDiv(mul1, negFPrime) / WAD
    let corr = fp::div(fp::full_mul_div(d, mul1, neg_f_prime)?, WAD)?;
    if WAD_SQ > k0 {
        d_minus = fp::add(d_minus, fp::full_mul_div(corr, fp::sub(WAD_SQ, k0)?, k0)?)?;
    } else {
        d_minus = fp::sub(d_minus, fp::full_mul_div(corr, fp::sub(k0, WAD_SQ)?, k0)?)?;
    }
    // dNext_ = dPlus > dMinus ? dPlus - dMinus : (dMinus - dPlus) / 2
    if d_plus > d_minus {
        fp::sub(d_plus, d_minus)
    } else {
        fp::div(fp::sub(d_minus, d_plus)?, TWO)
    }
}

/// The balance y on the invariant `d` given the other balance `x`; `CryptoSwapInvalidInput` where
/// [`try_get_y`] fails as a value.
///
/// port of CryptoSwapMath._getY (CryptoSwapMath.sol:289).
pub(super) fn get_y(ann: U256, gamma: U256, x: U256, d: U256) -> Result<U256> {
    let (y, ok) = try_get_y(ann, gamma, x, d)?;
    if !ok {
        return Err(Revert::CryptoSwapInvalidInput);
    }
    Ok(y)
}

/// The cold Newton `get_y`: the `d` range, the `k0i` drift bound and the `y/D` band fail as `(0,
/// false)`; the parameter range and non-convergence revert.
///
/// port of CryptoSwapMath._tryGetY (CryptoSwapMath.sol:303).
pub(in crate::evm::protocol::unipool_v3::pair) fn try_get_y(
    ann: U256,
    gamma: U256,
    x: U256,
    d: U256,
) -> Result<(U256, bool)> {
    check_params(ann, gamma)?;
    if d < MIN_D || d > MAX_D {
        return Ok((ZERO, false));
    }
    let lim_mul = lim_mul(gamma)?;
    // k0i = (2 * WAD).fullMulDiv(x, d)
    let k0i = fp::full_mul_div(TWO_WAD, x, d)?;
    if k0i_out(k0i, lim_mul)? {
        return Ok((ZERO, false));
    }
    // y_ = d.fullMulDiv(d, x * 4)
    let mut y = cold_y_seed(x, d)?;
    let convergence_limit = convergence_limit_of(x, d)?;
    for _ in 0..MAX_ITER {
        let y_prev = y;
        let (next, skip) = newton_y_step(ann, gamma, x, d, k0i, y)?;
        y = next;
        if skip {
            continue;
        }
        if let Some(accepted) = y_converged(y, y_prev, convergence_limit, d, lim_mul)? {
            return Ok(if accepted { (y, true) } else { (ZERO, false) });
        }
    }
    Err(Revert::CryptoSwapConvergence)
}

/// The drift gate `k0i < 10 ** 36 / limMul || k0i > limMul`.
fn k0i_out(k0i: U256, lim_mul: U256) -> Result<bool> {
    Ok(k0i < fp::div(WAD_SQ, lim_mul)? || k0i > lim_mul)
}

/// The post-Newton band `frac < 10 ** 36 / 2 / limMul || frac > limMul / 2`.
fn y_band_out(frac: U256, lim_mul: U256) -> Result<bool> {
    Ok(frac < fp::div(WAD_SQ_HALF, lim_mul)? || frac > fp::div(lim_mul, TWO)?)
}

/// `max(max(x / 10 ** 14, d / 10 ** 14), 100)`.
fn convergence_limit_of(x: U256, d: U256) -> Result<U256> {
    Ok(fp::max(fp::max(fp::div(x, TEN_POW_14)?, fp::div(d, TEN_POW_14)?), HUNDRED))
}

/// The `get_y` loop's test `diff < max(convergenceLimit, y_ / 10 ** 14)`: `None` while it fails,
/// then the `y/D` band's verdict on `y` (`frac = y_ * WAD / d`).
fn y_converged(
    y: U256,
    y_prev: U256,
    convergence_limit: U256,
    d: U256,
    lim_mul: U256,
) -> Result<Option<bool>> {
    let diff = abs_diff(y, y_prev)?;
    if diff >= fp::max(convergence_limit, fp::div(y, TEN_POW_14)?) {
        return Ok(None);
    }
    let frac = fp::div(fp::mul(y, WAD)?, d)?;
    Ok(Some(!y_band_out(frac, lim_mul)?))
}

/// `get_y`'s drift limit: `100·WAD`, tightened by `MAX_GAMMA_SMALL/gamma` above `MAX_GAMMA_SMALL`.
///
/// port of CryptoSwapMath._limMul (CryptoSwapMath.sol:337).
pub(super) fn lim_mul(gamma: U256) -> Result<U256> {
    let mut lim = HUNDRED_WAD;
    if gamma > MAX_GAMMA_SMALL {
        lim = fp::div(fp::mul(lim, MAX_GAMMA_SMALL)?, gamma)?;
    }
    Ok(lim)
}

/// [`try_get_y_seeded`] reverting `CryptoSwapInvalidInput` where it fails as a value.
///
/// port of CryptoSwapMath._getYSeeded (CryptoSwapMath.sol:351).
pub(super) fn get_y_seeded(ann: U256, gamma: U256, x: U256, d: U256, y_seed: U256) -> Result<U256> {
    let (y, ok) = try_get_y_seeded(ann, gamma, x, d, y_seed)?;
    if !ok {
        return Err(Revert::CryptoSwapInvalidInput);
    }
    Ok(y)
}

/// [`try_get_y`] warm-started at `y_seed` (0: cold); a miss within `SEEDED_MAX_ITER`, or a seed
/// above `K0 = 1 + gamma/2`, re-solves cold.
///
/// port of CryptoSwapMath._tryGetYSeeded (CryptoSwapMath.sol:369).
pub(super) fn try_get_y_seeded(
    ann: U256,
    gamma: U256,
    x: U256,
    d: U256,
    y_seed: U256,
) -> Result<(U256, bool)> {
    check_params(ann, gamma)?;
    if d < MIN_D || d > MAX_D {
        return Ok((ZERO, false));
    }
    if !y_seed.is_zero() {
        let lim_mul = lim_mul(gamma)?;
        let k0i = fp::full_mul_div(TWO_WAD, x, d)?;
        if k0i_out(k0i, lim_mul)? {
            return Ok((ZERO, false));
        }
        let convergence_limit = convergence_limit_of(x, d)?;
        // if ((k0i * 2).fullMulDiv(ySeed, d) > WAD + gamma / 2) return _tryGetY(ann, gamma, x, d)
        let k0 = fp::full_mul_div(fp::mul(k0i, TWO)?, y_seed, d)?;
        if k0 > half_gamma_cap(gamma)? {
            return try_get_y(ann, gamma, x, d);
        }
        let mut y = y_seed;
        for _ in 0..SEEDED_MAX_ITER {
            let y_prev = y;
            let (next, skip) = newton_y_step(ann, gamma, x, d, k0i, y)?;
            y = next;
            if skip {
                continue;
            }
            if let Some(accepted) = y_converged(y, y_prev, convergence_limit, d, lim_mul)? {
                return Ok(if accepted { (y, true) } else { (ZERO, false) });
            }
        }
    }
    try_get_y(ann, gamma, x, d)
}

/// `WAD + gamma / 2`, the K0 ceiling of a `get_y` iterate.
fn half_gamma_cap(gamma: U256) -> Result<U256> {
    fp::add(WAD, fp::div(gamma, TWO)?)
}

/// [`get_y_seeded`] from the Cardano analytic root.
///
/// port of CryptoSwapMath.getYAnalytic (CryptoSwapMath.sol:415).
pub(in crate::evm::protocol::unipool_v3::pair) fn get_y_analytic(
    ann: U256,
    gamma: U256,
    x: U256,
    d: U256,
) -> Result<U256> {
    let seed = cardano_y_seed(ann, gamma, x, d)?;
    get_y_seeded(ann, gamma, x, d, seed)
}

/// [`try_get_y_seeded`] from the Cardano analytic root.
///
/// port of CryptoSwapMath.tryGetYAnalytic (CryptoSwapMath.sol:426) and _tryGetYAnalytic
/// (CryptoSwapMath.sol:441).
pub(in crate::evm::protocol::unipool_v3::pair) fn try_get_y_analytic(
    ann: U256,
    gamma: U256,
    x: U256,
    d: U256,
) -> Result<(U256, bool)> {
    let seed = cardano_y_seed(ann, gamma, x, d)?;
    try_get_y_seeded(ann, gamma, x, d, seed)
}

/// The Cardano root of the fixed-D `get_y` cubic as a Newton seed, 0 on any gate.
///
/// port of CryptoSwapMath._cardanoYSeed (CryptoSwapMath.sol:457).
pub(super) fn cardano_y_seed(ann: U256, gamma: U256, x: U256, d: U256) -> Result<U256> {
    if x.is_zero() || d < MIN_D || d > MAX_D {
        return Ok(ZERO);
    }
    let xr = fp::full_mul_div(x, WAD, d)?;
    if xr < WAD_OVER_128 || xr > EIGHT_WAD {
        return Ok(ZERO);
    }
    let (b, c, e) = cardano_coeffs(ann, gamma, xr)?;
    let y_wad = cardano_root(b, c, e)?;
    // if (yWad <= 0) return 0
    if !fp::sgt(y_wad, ZERO) {
        return Ok(ZERO);
    }
    fp::full_mul_div(fp::to_uint256(y_wad)?, d, WAD)
}

/// The monic cubic `Y³ + b·Y² + c·Y + e`, signed WAD words.
///
/// port of CryptoSwapMath._cardanoCoeffs (CryptoSwapMath.sol:477).
fn cardano_coeffs(ann: U256, gamma: U256, xr: U256) -> Result<(U256, U256, U256)> {
    crate::evm::protocol::unipool_v3::gas::count(|work| &mut work.cubic_seeds);
    let g1 = fp::add(WAD, gamma)?;
    // n4a = ann * (gamma * gamma) / (A_MULTIPLIER * WAD)
    let n4a = fp::div(fp::mul(ann, fp::mul(gamma, gamma)?)?, A_MUL_WAD)?;
    // den2 = 16 * xr.fullMulDiv(xr, WAD); den3 = den2.fullMulDiv(4 * xr, WAD)
    let den2 = fp::mul(SIXTEEN, fp::full_mul_div(xr, xr, WAD)?)?;
    let den3 = fp::full_mul_div(den2, fp::mul(FOUR, xr)?, WAD)?;

    // numB = toInt256(n4a) - toInt256(4 * xr.fullMulDiv(WAD + 2 * g1, WAD))
    let n4a_i = fp::to_int256(n4a)?;
    let xg4 = fp::mul(FOUR, fp::full_mul_div(xr, fp::add(WAD, fp::mul(TWO, g1)?)?, WAD)?)?;
    let num_b = fp::ssub(n4a_i, fp::to_int256(xg4)?)?;
    // b_ = numB * IWAD / toInt256(den2)
    let b = fp::sdiv(fp::smul(num_b, IWAD)?, fp::to_int256(den2)?)?;

    // numC = toInt256(g1.fullMulDiv(2 * WAD + g1, WAD))
    let mut num_c = fp::to_int256(fp::full_mul_div(g1, fp::add(TWO_WAD, g1)?, WAD)?)?;
    // numC = numC + toInt256(n4a) * (toInt256(xr) - IWAD) / IWAD
    let t = fp::smul(fp::to_int256(n4a)?, fp::ssub(fp::to_int256(xr)?, IWAD)?)?;
    num_c = fp::sadd(num_c, fp::sdiv(t, IWAD)?)?;
    // c_ = numC * IWAD / toInt256(den2)
    let c = fp::sdiv(fp::smul(num_c, IWAD)?, fp::to_int256(den2)?)?;

    // e_ = -toInt256(g1.fullMulDiv(g1, den3))
    let e = fp::neg(fp::to_int256(fp::full_mul_div(g1, g1, den3)?)?)?;
    Ok((b, c, e))
}

/// Cardano on the depressed cubic, gated on `p > 0` (`≤ 0`: gated), signed WAD words.
///
/// port of CryptoSwapMath._cardanoRoot (CryptoSwapMath.sol:508).
fn cardano_root(b: U256, c: U256, e: U256) -> Result<U256> {
    // bSq = b * b / IWAD; p = c - bSq / 3
    let b_sq = fp::sdiv(fp::smul(b, b)?, IWAD)?;
    let p = fp::ssub(c, fp::sdiv(b_sq, THREE)?)?;
    // if (p < 1e6) return 0
    if fp::slt(p, CARDANO_P_FLOOR) {
        return Ok(ZERO);
    }
    // q = 2 * (bSq * b / IWAD) / 27 - (b * c / IWAD) / 3 + e
    let t = fp::sdiv(fp::smul(TWO, fp::sdiv(fp::smul(b_sq, b)?, IWAD)?)?, TWENTY_SEVEN)?;
    let bc = fp::sdiv(fp::sdiv(fp::smul(b, c)?, IWAD)?, THREE)?;
    let q = fp::sadd(fp::ssub(t, bc)?, e)?;

    // pAbs = toUint256(p); qAbs = toUint256(q < 0 ? -q : q)
    let p_abs = fp::to_uint256(p)?;
    let q_abs = fp::to_uint256(if fp::slt(q, ZERO) { fp::neg(q)? } else { q })?;
    // delta = (qAbs * qAbs / WAD) / 4 + (pAbs * pAbs / 27).fullMulDiv(pAbs, 1e36)
    let qq = fp::div(fp::div(fp::mul(q_abs, q_abs)?, WAD)?, FOUR)?;
    let pp = fp::full_mul_div(fp::div(fp::mul(p_abs, p_abs)?, TWENTY_SEVEN)?, p_abs, WAD_SQ)?;
    let delta = fp::add(qq, pp)?;
    let s = fp::sqrt_wad(delta);

    // u = toInt256(cbrtWad(qAbs / 2 + s)); if (q > 0) u = -u; if (u == 0) return 0
    let mut u = fp::to_int256(fp::cbrt_wad(fp::add(fp::div(q_abs, TWO)?, s)?))?;
    if fp::sgt(q, ZERO) {
        u = fp::neg(u)?;
    }
    if u.is_zero() {
        return Ok(ZERO);
    }
    // t = u + (-p * IWAD) / (3 * u); yWad_ = t - b / 3
    let v = fp::sdiv(fp::smul(fp::neg(p)?, IWAD)?, fp::smul(THREE, u)?)?;
    let tt = fp::sadd(u, v)?;
    fp::ssub(tt, fp::sdiv(b, THREE)?)
}

/// One `newton_y` step: the next iterate and whether the round moved `y` without a Newton step (the
/// caller skips its convergence check).
///
/// port of CryptoSwapMath._newtonYStep (CryptoSwapMath.sol:543).
fn newton_y_step(
    ann: U256,
    gamma: U256,
    x: U256,
    d: U256,
    k0i: U256,
    y: U256,
) -> Result<(U256, bool)> {
    crate::evm::protocol::unipool_v3::gas::count(|work| &mut work.y_steps);
    // k0 = (k0i * 2).fullMulDiv(y, d)
    let k0 = fp::full_mul_div(fp::mul(k0i, TWO)?, y, d)?;
    if k0 > half_gamma_cap(gamma)? {
        return Ok((cold_y_seed(x, d)?, true));
    }
    let s = fp::add(x, y)?;

    // g1k0 = gamma + WAD - k0 + 1
    let g1k0 = fp::add(fp::sub(fp::add(gamma, WAD)?, k0)?, ONE)?;
    // mul1 = WAD.fullMulDiv(d, gamma).fullMulDiv(g1k0, gamma).fullMulDiv(g1k0 * A_MULTIPLIER, ann)
    let mut mul1 = fp::full_mul_div(WAD, d, gamma)?;
    mul1 = fp::full_mul_div(mul1, g1k0, gamma)?;
    mul1 = fp::full_mul_div(mul1, fp::mul(g1k0, A_MULTIPLIER)?, ann)?;
    // mul2 = WAD + (2 * WAD).fullMulDiv(k0, g1k0)
    let mul2 = fp::add(WAD, fp::full_mul_div(TWO_WAD, k0, g1k0)?)?;

    // yfPrime = WAD * y + s * mul2 + mul1; dyfPrime = d * mul2
    let mut yf_prime = fp::add(fp::add(fp::mul(WAD, y)?, fp::mul(s, mul2)?)?, mul1)?;
    let dyf_prime = fp::mul(d, mul2)?;
    if yf_prime < dyf_prime {
        return Ok((fp::div(y, TWO)?, true));
    }
    yf_prime = fp::sub(yf_prime, dyf_prime)?;
    if yf_prime < y {
        return Ok((cold_y_seed(x, d)?, true));
    }
    let f_prime = fp::div(yf_prime, y)?;

    // yMinus = mul1 / fPrime; yPlus = (yfPrime + WAD * d) / fPrime + yMinus.fullMulDiv(WAD, k0)
    let mut y_minus = fp::div(mul1, f_prime)?;
    let y_plus = fp::add(
        fp::div(fp::add(yf_prime, fp::mul(WAD, d)?)?, f_prime)?,
        fp::full_mul_div(y_minus, WAD, k0)?,
    )?;
    // yMinus += WAD * s / fPrime
    y_minus = fp::add(y_minus, fp::div(fp::mul(WAD, s)?, f_prime)?)?;

    // yNext_ = yPlus < yMinus ? y / 2 : yPlus - yMinus
    if y_plus < y_minus {
        Ok((fp::div(y, TWO)?, false))
    } else {
        Ok((fp::sub(y_plus, y_minus)?, false))
    }
}

/// `get_y`'s cold seed `d.fullMulDiv(d, x * 4)`.
fn cold_y_seed(x: U256, d: U256) -> Result<U256> {
    fp::full_mul_div(d, d, fp::mul(x, FOUR)?)
}

/// The spot price of coin 1 in coin 0 (WAD, before the price scale): Curve `get_p`.
///
/// port of CryptoSwapMath._getP (CryptoSwapMath.sol:593).
pub(in crate::evm::protocol::unipool_v3::pair) fn get_p(
    ann: U256,
    gamma: U256,
    x0: U256,
    x1: U256,
    d: U256,
) -> Result<U256> {
    if d < MIN_D || d > MAX_D {
        return Err(Revert::CryptoSwapInvalidInput);
    }
    // k0 = (4 * x0).fullMulDiv(x1, d).fullMulDiv(10 ** 36, d)
    let k0 = fp::full_mul_div(fp::full_mul_div(fp::mul(FOUR, x0)?, x1, d)?, WAD_SQ, d)?;
    // gk0 = (2 * k0).fullMulDiv(k0, 10 ** 36).fullMulDiv(k0, 10 ** 36) + (gamma + WAD) * (gamma +
    // WAD)
    //       - k0.fullMulDiv(k0, 10 ** 36).fullMulDiv(2 * gamma + 3 * WAD, WAD)
    let cube = fp::full_mul_div(fp::full_mul_div(fp::mul(TWO, k0)?, k0, WAD_SQ)?, k0, WAD_SQ)?;
    let g_sq = fp::mul(fp::add(gamma, WAD)?, fp::add(gamma, WAD)?)?;
    let sum = fp::add(cube, g_sq)?;
    let sq = fp::full_mul_div(
        fp::full_mul_div(k0, k0, WAD_SQ)?,
        fp::add(fp::mul(TWO, gamma)?, THREE_WAD)?,
        WAD,
    )?;
    let gk0 = fp::sub(sum, sq)?;
    // nnag2 = ann.fullMulDiv(gamma * gamma, A_MULTIPLIER)
    let nnag2 = fp::full_mul_div(ann, fp::mul(gamma, gamma)?, A_MULTIPLIER)?;
    // denominator = gk0 + nnag2.fullMulDiv(x0, d).fullMulDiv(k0, 10 ** 36)
    let denominator = fp::add(gk0, fp::full_mul_div(fp::full_mul_div(nnag2, x0, d)?, k0, WAD_SQ)?)?;
    // numeratorInner = gk0 + nnag2.fullMulDiv(x1, d).fullMulDiv(k0, 10 ** 36)
    let numerator_inner =
        fp::add(gk0, fp::full_mul_div(fp::full_mul_div(nnag2, x1, d)?, k0, WAD_SQ)?)?;
    // p_ = x0.fullMulDiv(numeratorInner, x1).fullMulDiv(WAD, denominator)
    fp::full_mul_div(fp::full_mul_div(x0, numerator_inner, x1)?, WAD, denominator)
}

/// `D / (2·√priceScale)` in WAD: Curve `get_xcp`.
///
/// port of CryptoSwapMath._getXcp (CryptoSwapMath.sol:640).
pub(in crate::evm::protocol::unipool_v3::pair) fn get_xcp(
    d: U256,
    price_scale: U256,
) -> Result<U256> {
    if price_scale.is_zero() {
        return Err(Revert::CryptoSwapInvalidInput);
    }
    // xcp_ = d * WAD / 2 / sqrt(WAD * priceScale)
    let x = fp::div(fp::div(fp::mul(d, WAD)?, TWO)?, fp::sqrt(fp::mul(WAD, price_scale)?))?;
    Ok(x)
}

/// twocrypto-ng's imbalance-scaled fee in pips, rounded up.
///
/// port of CryptoSwapMath._getFeeRate (CryptoSwapMath.sol:654).
pub(super) fn get_fee_rate(
    mid_fee_pips: U256,
    out_fee_pips: U256,
    fee_gamma: U256,
    x0: U256,
    x1: U256,
) -> Result<U256> {
    let b = fp::add(x0, x1)?;
    if b.is_zero() {
        return Err(Revert::CryptoSwapInvalidInput);
    }
    // k = (4 * WAD).fullMulDiv(x0, b).fullMulDiv(x1, b)
    let k = fp::full_mul_div(fp::full_mul_div(FOUR_WAD, x0, b)?, x1, b)?;
    // f = feeGamma.fullMulDiv(WAD, feeGamma + (WAD - k))
    let f = fp::full_mul_div(fee_gamma, WAD, fp::add(fee_gamma, fp::sub(WAD, k)?)?)?;
    // feePips_ = (midFeePips * f + outFeePips * (WAD - f) + WAD - 1) / WAD
    let n = fp::add(fp::mul(mid_fee_pips, f)?, fp::mul(out_fee_pips, fp::sub(WAD, f)?)?)?;
    fp::div(fp::sub(fp::add(n, WAD)?, ONE)?, WAD)
}

/// A `uint256[2] memory` element: `Panic(0x32)` past the array.
fn bal_at(bal: &[U256; 2], i: usize) -> Result<U256> {
    bal.get(i)
        .copied()
        .ok_or(Revert::Panic(PANIC_ARRAY_INDEX))
}

/// `bal[i] += dx` on a `uint256[2] memory`: the index checked (`Panic(0x32)`), then the checked
/// addition.
fn bal_add(bal: &mut [U256; 2], i: usize, dx: U256) -> Result<()> {
    let slot = bal
        .get_mut(i)
        .ok_or(Revert::Panic(PANIC_ARRAY_INDEX))?;
    *slot = fp::add(*slot, dx)?;
    Ok(())
}

/// The dynamic fee for a gross exact-in `dx` of coin `i`, on the fee-free post-swap balances at the
/// cached `d`; an unpriceable post-state is `outFeePips`.
///
/// port of CryptoSwapMath._getDynamicFeePips (CryptoSwapMath.sol:681).
pub(in crate::evm::protocol::unipool_v3::pair) fn get_dynamic_fee_pips(
    st: &State,
    i: usize,
    dx: U256,
    mid_fee_pips: U256,
    out_fee_pips: U256,
    fee_gamma: U256,
) -> Result<U256> {
    if i > 1 {
        return Err(Revert::CryptoSwapInvalidCoin);
    }
    let mut bal = [st.reserve0, st.reserve1];
    bal_add(&mut bal, i, dx)?;
    let xi = to_value_unit(bal_at(&bal, i)?, i, st)?;
    let (y, ok) = try_get_y(st.ann, st.gamma, xi, st.d)?;
    if !ok {
        return Ok(out_fee_pips);
    }
    get_fee_rate(mid_fee_pips, out_fee_pips, fee_gamma, xi, y)
}

/// `if (i == j || i > 1 || j > 1) revert CryptoSwapInvalidCoin()`.
fn check_coins(i: usize, j: usize) -> Result<()> {
    if i == j || i > 1 || j > 1 {
        return Err(Revert::CryptoSwapInvalidCoin);
    }
    Ok(())
}

/// The fee-free exact-in leg priced on a D freshly solved from `st`'s reserves (never `st.d`).
///
/// port of CryptoSwapMath.tryGetDy (CryptoSwapMath.sol:724).
pub(in crate::evm::protocol::unipool_v3::pair) fn try_get_dy(
    st: &State,
    i: usize,
    j: usize,
    dx: U256,
) -> Result<(U256, bool)> {
    check_coins(i, j)?;
    let (d, solved) = try_solve_reserve_d(st)?;
    if !solved {
        return Ok((ZERO, false));
    }
    try_get_dy_at_d(st, i, j, dx, d)
}

/// [`try_get_dy`] on an invariant the caller already solved from `st`'s reserves.
///
/// port of CryptoSwapMath.tryGetDyOn (CryptoSwapMath.sol:750).
pub(in crate::evm::protocol::unipool_v3::pair) fn try_get_dy_on(
    st: &State,
    i: usize,
    j: usize,
    dx: U256,
    reserve_d: U256,
) -> Result<(U256, bool)> {
    check_coins(i, j)?;
    try_get_dy_at_d(st, i, j, dx, reserve_d)
}

/// [`try_get_dy`]'s pricing on a caller-solved `d`.
///
/// port of CryptoSwapMath._tryGetDyAtD (CryptoSwapMath.sol:932).
fn try_get_dy_at_d(st: &State, i: usize, j: usize, dx: U256, d: U256) -> Result<(U256, bool)> {
    let mut bal = [st.reserve0, st.reserve1];
    bal_add(&mut bal, i, dx)?;
    let xi = to_value_unit(bal_at(&bal, i)?, i, st)?;
    let xj = to_value_unit(bal_at(&bal, j)?, j, st)?;
    let (y, ok_y) = try_get_y(st.ann, st.gamma, xi, d)?;
    if !ok_y {
        return Ok((ZERO, false));
    }
    if y > xj {
        return Ok((ZERO, false));
    }
    let diff = fp::sub(xj, y)?;
    // dy_ = diff == 0 ? 0 : _fromValueUnit(diff - 1, j, st)
    if diff.is_zero() {
        return Ok((ZERO, true));
    }
    Ok((from_value_unit(fp::sub(diff, ONE)?, j, st)?, true))
}

/// [`try_get_dy`]'s pricing on a `y` the caller solved for the post-leg IN balance and invariant.
///
/// port of CryptoSwapMath._tryDyAtY (CryptoSwapMath.sol:968).
pub(in crate::evm::protocol::unipool_v3::pair) fn try_dy_at_y(
    st: &State,
    i: usize,
    j: usize,
    dx: U256,
    y: U256,
) -> Result<(U256, bool)> {
    let mut bal = [st.reserve0, st.reserve1];
    bal_add(&mut bal, i, dx)?;
    let xj = to_value_unit(bal_at(&bal, j)?, j, st)?;
    if y > xj {
        return Ok((ZERO, false));
    }
    let diff = fp::sub(xj, y)?;
    if diff.is_zero() {
        return Ok((ZERO, true));
    }
    Ok((from_value_unit(fp::sub(diff, ONE)?, j, st)?, true))
}

/// D for `st`'s current reserves; outside `[MIN_X, MAX_X]` or the solve's domain it fails as a
/// value.
///
/// port of CryptoSwapMath._trySolveReserveD (CryptoSwapMath.sol:989).
pub(super) fn try_solve_reserve_d(st: &State) -> Result<(U256, bool)> {
    let x0 = to_value_unit(st.reserve0, 0, st)?;
    let x1 = to_value_unit(st.reserve1, 1, st)?;
    let hi = fp::max(x0, x1);
    if hi < MIN_X || hi > MAX_X {
        return Ok((ZERO, false));
    }
    try_get_d(st.ann, st.gamma, x0, x1)
}

/// A raw balance of `coin` in the WAD value unit (coin 1 by the price scale; floor).
///
/// port of CryptoSwapMath._toValueUnit (CryptoSwapMath.sol:1205).
fn to_value_unit(bal: U256, coin: usize, st: &State) -> Result<U256> {
    if coin == 0 {
        return fp::mul(bal, st.precision0);
    }
    fp::full_mul_div(fp::mul(bal, st.precision1)?, st.price_scale, WAD)
}

/// A WAD value-unit amount of `coin` back in raw units (floor).
///
/// port of CryptoSwapMath._fromValueUnit (CryptoSwapMath.sol:1218).
fn from_value_unit(value: U256, coin: usize, st: &State) -> Result<U256> {
    if coin == 0 {
        return fp::div(value, st.precision0);
    }
    fp::div(fp::full_mul_div(value, WAD, st.price_scale)?, st.precision1)
}
