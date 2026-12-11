// SPDX-License-Identifier: LicenseRef-Fynd-License-1.1
//! The port of `UniPoolPairEffectiveState.sol`: the price → reserves inversion on the live
//! invariant (the fast closed-probe tier, the canonical lattice, the bisection tier). No
//! `unchecked` block: every `+ − * /` is checked, in the source's order.

use ruint::uint;

use super::{
    super::{
        fixedpoint::{self as fp, WAD},
        Result, U256,
    },
    cryptoswap::{
        cardano_y_seed, get_p, get_y, get_y_seeded, lim_mul, try_get_y, try_get_y_analytic,
        try_get_y_seeded, FOUR, ONE, THREE_WAD, TWO, WAD_SQ, WAD_SQ_HALF, ZERO,
    },
    types::{Bracket, A_MULTIPLIER, MAX_A, MAX_D, MAX_GAMMA, MIN_A, MIN_D, MIN_GAMMA},
};

/// `BRACKET_LO_DIV` (UniPoolPairEffectiveState.sol:20).
const BRACKET_LO_DIV: U256 = uint!(64_U256);
/// `BRACKET_HI_MUL` (UniPoolPairEffectiveState.sol:22).
const BRACKET_HI_MUL: U256 = uint!(4_U256);
/// `BRACKET_FLOOR_NUM` (UniPoolPairEffectiveState.sol:24).
const BRACKET_FLOOR_NUM: U256 = uint!(3_U256);
/// `MAX_BISECT` (UniPoolPairEffectiveState.sol:28).
const MAX_BISECT: usize = 256;
/// `PRICE_TOL_WAD`, 1e-12 (UniPoolPairEffectiveState.sol:30).
const PRICE_TOL_WAD: U256 = uint!(1000000_U256);
/// `POSITIONING_TOL_WAD`, 1e-9 (UniPoolPairEffectiveState.sol:33).
const POSITIONING_TOL_WAD: U256 = uint!(1000000000_U256);
/// `FAST_WALK_CAP` (UniPoolPairEffectiveState.sol:35).
const FAST_WALK_CAP: usize = 32;
/// `FAST_BRACKET_CAP` (UniPoolPairEffectiveState.sol:37).
const FAST_BRACKET_CAP: usize = 32;
/// `FAST_WALK_RETRY_CAP` (UniPoolPairEffectiveState.sol:40).
const FAST_WALK_RETRY_CAP: usize = 64;
/// `FAST_BACKOFF_CAP` (UniPoolPairEffectiveState.sol:43).
const FAST_BACKOFF_CAP: usize = 64;
/// `FAST_FALSI_CAP` (UniPoolPairEffectiveState.sol:45).
const FAST_FALSI_CAP: usize = 64;
/// `FAST_TOL_DIV`, 1e14 (UniPoolPairEffectiveState.sol:47).
const FAST_TOL_DIV: U256 = uint!(100000000000000_U256);
/// `CANON_GUESS_TOL_DIV`, 1e10 (UniPoolPairEffectiveState.sol:49).
const CANON_GUESS_TOL_DIV: U256 = uint!(10000000000_U256);
/// `FAST_NUDGE_CAP` (UniPoolPairEffectiveState.sol:51).
const FAST_NUDGE_CAP: usize = 6;
/// `CANON_SHIFT` (UniPoolPairEffectiveState.sol:614).
const CANON_SHIFT: usize = 28;
/// `BRACKET_FLOOR_DEN * WAD` (UniPoolPairEffectiveState.sol:26, `BRACKET_FLOOR_DEN = 2`), folded by
/// the compiler.
const BRACKET_FLOOR_DEN_WAD: U256 = uint!(2000000000000000000_U256);
/// `4 * A_MULTIPLIER`, folded by the compiler.
const FOUR_A_MUL: U256 = uint!(40000_U256);
/// The nudge step's `1e9` (UniPoolPairEffectiveState.sol:359).
const BILLION: U256 = uint!(1000000000_U256);
const FORTY_NINETY_SIX: U256 = uint!(4096_U256);
const FIVE_TWELVE: U256 = uint!(512_U256);
const FIVE: U256 = uint!(5_U256);
const TWO_HUNDRED: U256 = uint!(200_U256);

/// The effective reserves on the live D at `get_p = target_p`, clamped so the implied price is `>=
/// target_p`; an unbracketed target is `ok == false`.
///
/// port of UniPoolPairEffectiveState._tryReconstructForCredit (UniPoolPairEffectiveState.sol:62).
pub(super) fn try_reconstruct_for_credit(
    ann: U256,
    gamma: U256,
    d: U256,
    target_p: U256,
) -> Result<(bool, U256, U256)> {
    try_reconstruct(ann, gamma, d, target_p, true)
}

/// [`try_reconstruct_for_credit`] clamped the other way (implied price `<= target_p`).
///
/// port of UniPoolPairEffectiveState._tryReconstructForDebt (UniPoolPairEffectiveState.sol:79).
pub(super) fn try_reconstruct_for_debt(
    ann: U256,
    gamma: U256,
    d: U256,
    target_p: U256,
) -> Result<(bool, U256, U256)> {
    try_reconstruct(ann, gamma, d, target_p, false)
}

/// [`bracket`]'s lower end alone, computed as `bracket` computes it: `(lo, y_lo, p_lo)`.
///
/// port of UniPoolPairEffectiveState.bracketLo (UniPoolPairEffectiveState.sol:141).
pub(in crate::evm::protocol::unipool_v3::pair) fn bracket_lo(
    ann: U256,
    gamma: U256,
    d: U256,
) -> Result<(U256, U256, U256)> {
    let lo = fp::max(fp::div(d, BRACKET_LO_DIV)?, bracket_floor(gamma, d)?);
    let y_lo = get_y_seeded(ann, gamma, lo, d, cardano_y_seed(ann, gamma, lo, d)?)?;
    let p_lo = get_p(ann, gamma, lo, y_lo, d)?;
    Ok((lo, y_lo, p_lo))
}

/// [`bracket`]'s upper end alone, computed as `bracket` computes it: `(hi, y_hi, p_hi)`.
///
/// port of UniPoolPairEffectiveState.bracketHi (UniPoolPairEffectiveState.sol:158).
pub(in crate::evm::protocol::unipool_v3::pair) fn bracket_hi(
    ann: U256,
    gamma: U256,
    d: U256,
) -> Result<(U256, U256, U256)> {
    let floor = bracket_floor(gamma, d)?;
    let mut hi = fp::mul(d, BRACKET_HI_MUL)?;
    let (mut y_hi, ok) = try_get_y_analytic(ann, gamma, hi, d)?;
    if !ok || y_hi < floor {
        hi = get_y_seeded(ann, gamma, floor, d, cardano_y_seed(ann, gamma, floor, d)?)?;
        y_hi = get_y_seeded(ann, gamma, hi, d, cardano_y_seed(ann, gamma, hi, d)?)?;
    }
    let p_hi = get_p(ann, gamma, hi, y_hi, d)?;
    Ok((hi, y_hi, p_hi))
}

/// [`bracket`] priced on the cold `get_y` the canonical bisection probes with: `(lo, hi, p_lo,
/// p_hi)`.
///
/// port of UniPoolPairEffectiveState._canonicalBracket (UniPoolPairEffectiveState.sol:184).
pub(super) fn canonical_bracket(
    ann: U256,
    gamma: U256,
    d: U256,
) -> Result<(U256, U256, U256, U256)> {
    let floor = bracket_floor(gamma, d)?;
    let lo = fp::max(fp::div(d, BRACKET_LO_DIV)?, floor);
    let p_lo = price_at(ann, gamma, d, lo)?;
    let mut hi = fp::mul(d, BRACKET_HI_MUL)?;
    let (mut y_hi, ok) = try_get_y(ann, gamma, hi, d)?;
    if !ok || y_hi < floor {
        hi = get_y(ann, gamma, floor, d)?;
        y_hi = get_y(ann, gamma, hi, d)?;
    }
    let p_hi = get_p(ann, gamma, hi, y_hi, d)?;
    Ok((lo, hi, p_lo, p_hi))
}

/// `try_get_y`'s balance floor `D·1e36/2/limMul` widened by 3/2.
///
/// port of UniPoolPairEffectiveState._bracketFloor (UniPoolPairEffectiveState.sol:206):
/// `d.fullMulDiv(BRACKET_FLOOR_NUM * (10 ** 36 / 2 / CryptoSwapMath._limMul(gamma)),
/// BRACKET_FLOOR_DEN * WAD)`.
pub(in crate::evm::protocol::unipool_v3::pair) fn bracket_floor(
    gamma: U256,
    d: U256,
) -> Result<U256> {
    let f = fp::mul(BRACKET_FLOOR_NUM, fp::div(WAD_SQ_HALF, lim_mul(gamma)?)?)?;
    fp::full_mul_div(d, f, BRACKET_FLOOR_DEN_WAD)
}

/// Narrows a caller-supplied valid bracket to the `x0` where `get_p = target_p` (Illinois regula
/// falsi, every 4th step a bisection), to `POSITIONING_TOL`. The weight subtractions underflow
/// (`Panic(0x11)`) on an invalid bracket.
///
/// port of UniPoolPairEffectiveState.solvePositioning (UniPoolPairEffectiveState.sol:219).
pub(in crate::evm::protocol::unipool_v3::pair) fn solve_positioning(
    ann: U256,
    gamma: U256,
    d: U256,
    target_p: U256,
    b: Bracket,
) -> Result<Bracket> {
    let mut b = b;
    b.f_lo = fp::sub(target_p, b.p_lo)?;
    b.f_hi = fp::sub(b.p_hi, target_p)?;
    b.side = 0;
    let tol = fp::full_mul_div(target_p, POSITIONING_TOL_WAD, WAD)?;
    // for (uint256 i; i < MAX_BISECT && b_.hi - b_.lo > 1; ++i)
    for i in 0..MAX_BISECT {
        if fp::sub(b.hi, b.lo)? <= ONE {
            break;
        }
        illinois_step(ann, gamma, d, target_p, &mut b, i % 4 == 3)?;
        if fp::sub(b.p_hi, b.p_lo)? <= tol {
            break;
        }
    }
    Ok(b)
}

/// One safeguarded falsi step: probe the secant (or the midpoint), replace the endpoint on its
/// side.
///
/// port of UniPoolPairEffectiveState._illinoisStep (UniPoolPairEffectiveState.sol:247).
fn illinois_step(
    ann: U256,
    gamma: U256,
    d: U256,
    target_p: U256,
    b: &mut Bracket,
    bisect: bool,
) -> Result<()> {
    let mut mid = if bisect || b.f_lo.is_zero() || b.f_hi.is_zero() {
        // mid = b.lo + (b.hi - b.lo) / 2
        fp::add(b.lo, fp::div(fp::sub(b.hi, b.lo)?, TWO)?)?
    } else {
        // mid = b.lo + b.fLo.fullMulDiv(b.hi - b.lo, b.fLo + b.fHi)
        fp::add(b.lo, fp::full_mul_div(b.f_lo, fp::sub(b.hi, b.lo)?, fp::add(b.f_lo, b.f_hi)?)?)?
    };
    // clamp strictly inside the bracket
    if mid <= b.lo {
        mid = fp::add(b.lo, ONE)?;
    } else if mid >= b.hi {
        mid = fp::sub(b.hi, ONE)?;
    }
    let mut y_seed = interp_y(b, mid)?;
    if y_seed.is_zero() {
        y_seed = cardano_y_seed(ann, gamma, mid, d)?;
    }
    let y_mid = get_y_seeded(ann, gamma, mid, d, y_seed)?;
    let p_mid = get_p(ann, gamma, mid, y_mid, d)?;
    if p_mid <= target_p {
        b.lo = mid;
        b.p_lo = p_mid;
        b.f_lo = fp::sub(target_p, p_mid)?;
        b.y_lo = y_mid;
        if b.side == 1 {
            b.f_hi = fp::div(fp::add(b.f_hi, ONE)?, TWO)?;
        }
        b.side = 1;
    } else {
        b.hi = mid;
        b.p_hi = p_mid;
        b.f_hi = fp::sub(p_mid, target_p)?;
        b.y_hi = y_mid;
        if b.side == 2 {
            b.f_lo = fp::div(fp::add(b.f_lo, ONE)?, TWO)?;
        }
        b.side = 2;
    }
    Ok(())
}

/// The probe's Newton seed, `get_y(mid)` interpolated from the endpoints' `y`; 0 (cold) when
/// degenerate.
///
/// port of UniPoolPairEffectiveState._interpY (UniPoolPairEffectiveState.sol:288).
fn interp_y(b: &Bracket, mid: U256) -> Result<U256> {
    if b.y_lo.is_zero() || b.y_hi.is_zero() || b.y_lo < b.y_hi {
        return Ok(ZERO);
    }
    // ySeed_ = b.yHi + (b.yLo - b.yHi).fullMulDiv(b.hi - mid, b.hi - b.lo)
    let t = fp::full_mul_div(fp::sub(b.y_lo, b.y_hi)?, fp::sub(b.hi, mid)?, fp::sub(b.hi, b.lo)?)?;
    fp::add(b.y_hi, t)
}

/// The tier-1 closed-probe fast solve, re-anchored canonically: `(ok, x0, x1, p)`; `ok == false` is
/// a miss (the caller falls back), never out-of-range. `p` is the anchored point's canonical
/// `get_p`.
///
/// port of UniPoolPairEffectiveState.tryFastReconstruct (UniPoolPairEffectiveState.sol:306).
pub(in crate::evm::protocol::unipool_v3::pair) fn try_fast_reconstruct(
    ann: U256,
    gamma: U256,
    d: U256,
    target_p: U256,
    favor_credit: bool,
    u_warm: U256,
) -> Result<(bool, U256, U256, U256)> {
    let (found, x0) = fast_solve(ann, gamma, d, target_p, u_warm, FAST_TOL_DIV)?;
    if !found {
        return Ok((false, ZERO, ZERO, ZERO));
    }
    let floor = bracket_floor(gamma, d)?;
    // if (x0 < max(d / BRACKET_LO_DIV, floor) || x0 > d * BRACKET_HI_MUL) return (false, 0, 0, 0)
    if x0 < fp::max(fp::div(d, BRACKET_LO_DIV)?, floor) || x0 > fp::mul(d, BRACKET_HI_MUL)? {
        return Ok((false, ZERO, ZERO, ZERO));
    }
    let a = Anchor { ann, gamma, d, target_p, favor_credit };
    let (ok, ax0, ax1, p) = anchor_side(&a, x0)?;
    if ax1 < floor {
        return Ok((false, ZERO, ZERO, ZERO));
    }
    Ok((ok, ax0, ax1, p))
}

/// `UniPoolPairEffectiveState.Anchor` (UniPoolPairEffectiveState.sol:332).
struct Anchor {
    ann: U256,
    gamma: U256,
    d: U256,
    target_p: U256,
    favor_credit: bool,
}

/// Re-anchors a fast root canonically: `x1 = get_y(x0)`, nudged (1e-9 of `x0` per step) to the
/// solvency side of the target.
///
/// port of UniPoolPairEffectiveState._anchorSide (UniPoolPairEffectiveState.sol:347).
fn anchor_side(a: &Anchor, x0_in: U256) -> Result<(bool, U256, U256, U256)> {
    let mut x0 = x0_in;
    let mut y_seed = cardano_y_seed(a.ann, a.gamma, x0, a.d)?;
    for _ in 0..FAST_NUDGE_CAP {
        let (y, ok_y) = try_get_y_seeded(a.ann, a.gamma, x0, a.d, y_seed)?;
        if !ok_y {
            return Ok((false, ZERO, ZERO, ZERO));
        }
        let p_c = get_p(a.ann, a.gamma, x0, y, a.d)?;
        if if a.favor_credit { p_c >= a.target_p } else { p_c <= a.target_p } {
            return Ok((true, x0, y, p_c));
        }
        let step = fp::max(fp::div(x0, BILLION)?, ONE);
        x0 = if a.favor_credit { fp::add(x0, step)? } else { fp::sub(x0, step)? };
        y_seed = y;
    }
    Ok((false, ZERO, ZERO, ZERO))
}

/// `UniPoolPairEffectiveState.FastCtx` (UniPoolPairEffectiveState.sol:374).
struct FastCtx {
    gamma: U256,
    d: U256,
    d_sq4: U256,
    nnag2: U256,
    kw1: U256,
    target_p: U256,
    tol_div: U256,
}

/// `UniPoolPairEffectiveState.FastPt` (UniPoolPairEffectiveState.sol:388); `h` is an int256 word.
#[derive(Clone, Copy, Default)]
struct FastPt {
    valid: bool,
    x0: U256,
    h: U256,
}

/// `UniPoolPairEffectiveState.FastSolve` (UniPoolPairEffectiveState.sol:401); `ha`, `hb` are int256
/// words.
#[derive(Default)]
struct FastSolve {
    ua: U256,
    ha: U256,
    ub: U256,
    hb: U256,
    stick_a: U256,
    stick_b: U256,
}

/// The scalar root-find `H(u) = x0(u)·x1(u) − u = 0`: walk-down, geometric bracketing, Illinois
/// regula falsi.
///
/// port of UniPoolPairEffectiveState._fastSolve (UniPoolPairEffectiveState.sol:421).
fn fast_solve(
    ann: U256,
    gamma: U256,
    d: U256,
    target_p: U256,
    u_warm: U256,
    tol_div: U256,
) -> Result<(bool, U256)> {
    if ann < MIN_A ||
        ann > MAX_A ||
        gamma < MIN_GAMMA ||
        gamma > MAX_GAMMA ||
        d < MIN_D ||
        d > MAX_D
    {
        return Ok((false, ZERO));
    }
    let d_sq4 = fp::full_mul_div(d, d, FOUR)?;
    let nnag2 = fp::full_mul_div(ann, fp::mul(gamma, gamma)?, A_MULTIPLIER)?;
    let kw1 = fp::full_mul_div(ann, fp::mul(gamma, gamma)?, FOUR_A_MUL)?;
    let c = FastCtx { gamma, d, d_sq4, nnag2, kw1, target_p, tol_div };
    let mut w = FastSolve::default();
    // w.ua = uWarm == 0 || uWarm > c.dSq4 ? c.dSq4 / 2 : uWarm
    let warm_start = |c: &FastCtx| -> Result<U256> {
        if u_warm.is_zero() || u_warm > c.d_sq4 {
            fp::div(c.d_sq4, TWO)
        } else {
            Ok(u_warm)
        }
    };
    w.ua = warm_start(&c)?;

    {
        let mut a = FastPt::default();
        let mut step = fp::max(fp::div(w.ua, FORTY_NINETY_SIX)?, ONE);
        for _ in 0..FAST_WALK_CAP {
            a = fast_point(&c, w.ua)?;
            if a.valid {
                break;
            }
            w.ua = if w.ua > step { fp::sub(w.ua, step)? } else { ONE };
            step = fp::mul(step, TWO)?;
        }
        if !a.valid {
            // a doubling step can jump from above the valid range to below it: walk again from the
            // warm start
            w.ua = warm_start(&c)?;
            step = fp::max(fp::div(w.ua, FORTY_NINETY_SIX)?, ONE);
            for _ in 0..FAST_WALK_RETRY_CAP {
                a = fast_point(&c, w.ua)?;
                if a.valid || w.ua == ONE {
                    break;
                }
                w.ua = if w.ua > step { fp::sub(w.ua, step)? } else { ONE };
                // step += step / 4 + 1
                step = fp::add(step, fp::add(fp::div(step, FOUR)?, ONE)?)?;
            }
            if !a.valid {
                return Ok((false, ZERO));
            }
        }
        if a.h.is_zero() {
            return Ok((true, a.x0));
        }
        w.ha = a.h;
    }

    // bracket: walk geometrically in the direction sign(H) suggests until H changes sign
    {
        let mut step = fp::max(fp::div(w.ua, FIVE_TWELVE)?, ONE);
        let go_up = fp::sgt(w.ha, ZERO);
        let mut u = w.ua;
        let mut bracketed = false;
        for _ in 0..FAST_BRACKET_CAP + FAST_BACKOFF_CAP {
            let last = u;
            if go_up {
                // u = u + step > c.dSq4 ? c.dSq4 : u + step
                u = if fp::add(u, step)? > c.d_sq4 { c.d_sq4 } else { fp::add(u, step)? };
            } else {
                u = if u > step { fp::sub(u, step)? } else { ONE };
            }
            let b = fast_point(&c, u)?;
            if !b.valid {
                // the step jumped past the root and out of the valid range at once: back to the
                // last valid point, a quarter of the step
                if step < FOUR {
                    return Ok((false, ZERO));
                }
                u = last;
                step = fp::div(step, FOUR)?;
                continue;
            }
            if b.h.is_zero() {
                return Ok((true, b.x0));
            }
            if fp::slt(b.h, ZERO) != fp::slt(w.ha, ZERO) {
                w.ub = u;
                w.hb = b.h;
                bracketed = true;
                break;
            }
            step = fp::mul(step, TWO)?;
            if (go_up && u == c.d_sq4) || (!go_up && u == ONE) {
                break;
            }
        }
        if !bracketed {
            return Ok((false, ZERO));
        }
    }

    // illinois regula falsi: convergence is ON-CURVE consistency |H| → 0
    for _ in 0..FAST_FALSI_CAP {
        let um = falsi(&w)?;
        let m = fast_point(&c, um)?;
        if !m.valid {
            return Ok((false, ZERO));
        }
        if m.h.is_zero() {
            return Ok((true, m.x0));
        }
        if fp::slt(m.h, ZERO) == fp::slt(w.ha, ZERO) {
            w.ua = um;
            w.ha = m.h;
            w.stick_a = ZERO;
            w.stick_b = fp::add(w.stick_b, ONE)?;
        } else {
            w.ub = um;
            w.hb = m.h;
            w.stick_b = ZERO;
            w.stick_a = fp::add(w.stick_a, ONE)?;
        }
        // width = max(w.ua, w.ub) - min(w.ua, w.ub); if (width <= max(um / c.tolDiv, 4)) return
        // (true, m.x0)
        let width = fp::sub(fp::max(w.ua, w.ub), fp::min(w.ua, w.ub))?;
        if width <= fp::max(fp::div(um, c.tol_div)?, FOUR) {
            return Ok((true, m.x0));
        }
    }
    Ok((false, ZERO))
}

/// `uint256(h < 0 ? -h : h)` with the checked negation.
fn abs_int(h: U256) -> Result<U256> {
    if fp::slt(h, ZERO) {
        fp::neg(h)
    } else {
        Ok(h)
    }
}

/// The falsi step `um = ua + |ha|·(ub − ua)/(|ha| + |hb|)`, the stalled endpoint's weight halved
/// per retention (Illinois); the midpoint on degenerate weights.
///
/// port of UniPoolPairEffectiveState._falsi (UniPoolPairEffectiveState.sol:532).
fn falsi(w: &FastSolve) -> Result<U256> {
    let lo_b = fp::min(w.ua, w.ub);
    let hi_b = fp::max(w.ua, w.ub);
    let mut abs_a = abs_int(w.ha)?;
    let mut abs_b = abs_int(w.hb)?;
    // if (w.stickB > 1 && absB > 1) absB >>= FixedPointMathLib.min(w.stickB - 1, 200)
    if w.stick_b > ONE && abs_b > ONE {
        abs_b = fp::evm::shr(fp::min(fp::sub(w.stick_b, ONE)?, TWO_HUNDRED), abs_b);
    }
    if w.stick_a > ONE && abs_a > ONE {
        abs_a = fp::evm::shr(fp::min(fp::sub(w.stick_a, ONE)?, TWO_HUNDRED), abs_a);
    }
    let den = fp::add(abs_a, abs_b)?;
    if den.is_zero() {
        return fp::add(lo_b, fp::div(fp::sub(hi_b, lo_b)?, TWO)?);
    }
    let span = if w.ua < w.ub { fp::sub(w.ub, w.ua)? } else { fp::sub(w.ua, w.ub)? };
    let step = fp::full_mul_div(abs_a, span, den)?;
    let mut um = if w.ua < w.ub { fp::add(w.ua, step)? } else { fp::sub(w.ua, step)? };
    if um <= lo_b || um >= hi_b {
        um = fp::add(lo_b, fp::div(fp::sub(hi_b, lo_b)?, TWO)?)?;
    }
    Ok(um)
}

/// The target-price point at balance product `u`: on the invariant only when `h == 0`.
///
/// port of UniPoolPairEffectiveState._fastPoint (UniPoolPairEffectiveState.sol:552).
fn fast_point(c: &FastCtx, u: U256) -> Result<FastPt> {
    crate::evm::protocol::unipool_v3::gas::count(|work| &mut work.target_points);
    let r = FastPt::default();
    if u.is_zero() || u > c.d_sq4 {
        return Ok(r);
    }
    // k36 = (4 * u).fullMulDiv(1e36, c.d) / c.d
    let k36 = fp::div(fp::full_mul_div(fp::mul(FOUR, u)?, WAD_SQ, c.d)?, c.d)?;
    if k36.is_zero() || k36 > WAD_SQ {
        return Ok(r);
    }

    let gk0 = {
        let gw = fp::add(c.gamma, WAD)?;
        // cube = (2 * k36).fullMulDiv(k36, 1e36).fullMulDiv(k36, 1e36)
        let cube =
            fp::full_mul_div(fp::full_mul_div(fp::mul(TWO, k36)?, k36, WAD_SQ)?, k36, WAD_SQ)?;
        // sq = k36.fullMulDiv(k36, 1e36).fullMulDiv(2 * c.gamma + 3 * WAD, WAD)
        let sq = fp::full_mul_div(
            fp::full_mul_div(k36, k36, WAD_SQ)?,
            fp::add(fp::mul(TWO, c.gamma)?, THREE_WAD)?,
            WAD,
        )?;
        // add = cube + gw * gw
        let add = fp::add(cube, fp::mul(gw, gw)?)?;
        if add <= sq {
            return Ok(r);
        }
        fp::sub(add, sq)?
    };

    // m = c.nnag2.fullMulDiv(u, c.d).fullMulDiv(k36, 1e36)
    let m = fp::full_mul_div(fp::full_mul_div(c.nnag2, u, c.d)?, k36, WAD_SQ)?;

    let s = {
        let k18 = fp::div(k36, WAD)?;
        let gw = fp::add(c.gamma, WAD)?;
        let g1k0 = if gw > k18 {
            fp::add(fp::sub(gw, k18)?, ONE)?
        } else {
            fp::add(fp::sub(k18, gw)?, ONE)?
        };
        let kwad = fp::full_mul_div(c.kw1, k18, fp::mul(g1k0, g1k0)?)?;
        if kwad.is_zero() {
            return Ok(r);
        }
        // s = c.d + (c.dSq4 - u).fullMulDiv(WAD, kwad * c.d)
        fp::add(c.d, fp::full_mul_div(fp::sub(c.d_sq4, u)?, WAD, fp::mul(kwad, c.d)?)?)?
    };
    if s > fp::mul(FIVE, c.d)? {
        return Ok(r);
    }

    let x1 = {
        let mg = fp::full_mul_div(m, WAD, gk0)?;
        let sw = fp::mul(s, WAD)?;
        if c.target_p >= WAD {
            let dp = fp::sub(c.target_p, WAD)?;
            // if (dp != 0 && mg >= type(uint256).max / dp) return r_
            if !dp.is_zero() && mg >= fp::div(U256::MAX, dp)? {
                return Ok(r);
            }
            let term = fp::full_mul_div(mg, dp, WAD)?;
            if term >= sw {
                return Ok(r);
            }
            fp::div(fp::sub(sw, term)?, fp::add(WAD, c.target_p)?)?
        } else {
            // x1 = (sw + mg.fullMulDiv(WAD - c.targetP, WAD)) / (WAD + c.targetP)
            fp::div(
                fp::add(sw, fp::full_mul_div(mg, fp::sub(WAD, c.target_p)?, WAD)?)?,
                fp::add(WAD, c.target_p)?,
            )?
        }
    };
    if x1.is_zero() || x1 >= s {
        return Ok(r);
    }
    let x0 = fp::sub(s, x1)?;
    // r_.h = int256(r_.x0 * x1) - int256(u): the product is checked, the casts are not, the
    // subtraction is
    let h = fp::ssub(fp::mul(x0, x1)?, u)?;
    Ok(FastPt { valid: true, x0, h })
}

/// The clamp side's lattice point `j·q` (`q = max(D >> 28, 1)`) next to the root: credit the least
/// `j` priced `>=` the target, debt the greatest `j` priced `<=` it. `(ok, x0, x1)`.
///
/// port of UniPoolPairEffectiveState.canonicalPoint (UniPoolPairEffectiveState.sol:627).
pub(in crate::evm::protocol::unipool_v3::pair) fn canonical_point(
    ann: U256,
    gamma: U256,
    d: U256,
    target_p: U256,
    favor_credit: bool,
    x_guess: U256,
) -> Result<(bool, U256, U256)> {
    let mut l = Lattice {
        ann,
        gamma,
        d,
        target_p,
        favor_credit,
        q: fp::max(fp::evm::shr_u(CANON_SHIFT, d), ONE),
        j_min: ZERO,
        j_max: ZERO,
    };
    // l.jMin = divUp(max(d / BRACKET_LO_DIV, _bracketFloor(gamma, d)), l.q); l.jMax = d *
    // BRACKET_HI_MUL / l.q
    l.j_min = fp::div_up(fp::max(fp::div(d, BRACKET_LO_DIV)?, bracket_floor(gamma, d)?), l.q)?;
    l.j_max = fp::div(fp::mul(d, BRACKET_HI_MUL)?, l.q)?;
    if l.j_min > l.j_max {
        return Ok((false, ZERO, ZERO));
    }
    let mut j = if favor_credit { fp::div(x_guess, l.q)? } else { fp::div_up(x_guess, l.q)? };
    if j < l.j_min {
        j = l.j_min;
    }
    if j > l.j_max {
        j = l.j_max;
    }
    let (mut on, mut y, mut priced) = on_side(&l, j)?;
    if !priced {
        return Ok((false, ZERO, ZERO));
    }
    let mut good;
    let mut bad;
    let mut y_good;
    let mut step = ONE;
    if on {
        good = j;
        y_good = y;
        loop {
            let c = lattice_step(&l, good, step, false)?;
            if c == good {
                return Ok((true, fp::mul(good, l.q)?, y_good));
            }
            (on, y, priced) = on_side(&l, c)?;
            if !priced {
                return Ok((false, ZERO, ZERO));
            }
            if !on {
                bad = c;
                break;
            }
            good = c;
            y_good = y;
            step = fp::evm::shl_u(1, step);
        }
    } else {
        bad = j;
        loop {
            let c = lattice_step(&l, bad, step, true)?;
            // a lattice end off the clamp side: no canonical point
            if c == bad {
                return Ok((false, ZERO, ZERO));
            }
            (on, y, priced) = on_side(&l, c)?;
            if !priced {
                return Ok((false, ZERO, ZERO));
            }
            if on {
                good = c;
                y_good = y;
                break;
            }
            bad = c;
            step = fp::evm::shl_u(1, step);
        }
    }
    // while (good > bad ? good - bad > 1 : bad - good > 1)
    while if good > bad { fp::sub(good, bad)? > ONE } else { fp::sub(bad, good)? > ONE } {
        // mid = good > bad ? bad + (good - bad) / 2 : good + (bad - good) / 2
        let mid = if good > bad {
            fp::add(bad, fp::div(fp::sub(good, bad)?, TWO)?)?
        } else {
            fp::add(good, fp::div(fp::sub(bad, good)?, TWO)?)?
        };
        (on, y, priced) = on_side(&l, mid)?;
        if !priced {
            return Ok((false, ZERO, ZERO));
        }
        if on {
            good = mid;
            y_good = y;
        } else {
            bad = mid;
        }
    }
    Ok((true, fp::mul(good, l.q)?, y_good))
}

/// [`canonical_point`] of the tier-1 fast root, in place of its anchor: `(ok, x0, x1)`.
///
/// port of UniPoolPairEffectiveState.tryFastCanonical (UniPoolPairEffectiveState.sol:707).
pub(in crate::evm::protocol::unipool_v3::pair) fn try_fast_canonical(
    ann: U256,
    gamma: U256,
    d: U256,
    target_p: U256,
    favor_credit: bool,
    u_warm: U256,
) -> Result<(bool, U256, U256)> {
    let (found, x0) = fast_solve(ann, gamma, d, target_p, u_warm, CANON_GUESS_TOL_DIV)?;
    if !found {
        return Ok((false, ZERO, ZERO));
    }
    canonical_point(ann, gamma, d, target_p, favor_credit, x0)
}

/// `UniPoolPairEffectiveState.Lattice` (UniPoolPairEffectiveState.sol:727).
struct Lattice {
    ann: U256,
    gamma: U256,
    d: U256,
    target_p: U256,
    favor_credit: bool,
    q: U256,
    j_min: U256,
    j_max: U256,
}

/// Whether lattice point `j` prices on the clamp side: `(on, y, priced)`.
///
/// port of UniPoolPairEffectiveState._onSide (UniPoolPairEffectiveState.sol:744).
fn on_side(l: &Lattice, j: U256) -> Result<(bool, U256, bool)> {
    let (p, y, priced) = lattice_price(l.ann, l.gamma, l.d, fp::mul(j, l.q)?)?;
    let on = priced && if l.favor_credit { p >= l.target_p } else { p <= l.target_p };
    Ok((on, y, priced))
}

/// A lattice point's price `get_p(x0, get_y(x0))`, `get_y` polished from the Cardano seed: `(p, y,
/// priced)`.
///
/// port of UniPoolPairEffectiveState._latticePrice (UniPoolPairEffectiveState.sol:758).
pub(super) fn lattice_price(
    ann: U256,
    gamma: U256,
    d: U256,
    x0: U256,
) -> Result<(U256, U256, bool)> {
    let (y, priced) = try_get_y_analytic(ann, gamma, x0, d)?;
    let p = if priced { get_p(ann, gamma, x0, y, d)? } else { ZERO };
    Ok((p, y, priced))
}

/// `j` moved `step` lattice points onto (`to_clamp_side`) or off the clamp side, clamped to the
/// lattice.
///
/// port of UniPoolPairEffectiveState._latticeStep (UniPoolPairEffectiveState.sol:773).
fn lattice_step(l: &Lattice, j: U256, step: U256, to_clamp_side: bool) -> Result<U256> {
    if l.favor_credit != to_clamp_side {
        // c_ = j > l.jMin + step ? j - step : l.jMin
        return if j > fp::add(l.j_min, step)? { fp::sub(j, step) } else { Ok(l.j_min) };
    }
    // c_ = j + step < l.jMax ? j + step : l.jMax
    if fp::add(j, step)? < l.j_max {
        fp::add(j, step)
    } else {
        Ok(l.j_max)
    }
}

/// The canonical bisection: `ok == false` when `target_p` is not bracketed.
///
/// port of UniPoolPairEffectiveState._tryReconstruct (UniPoolPairEffectiveState.sol:792).
fn try_reconstruct(
    ann: U256,
    gamma: U256,
    d: U256,
    target_p: U256,
    favor_credit: bool,
) -> Result<(bool, U256, U256)> {
    let (mut lo, mut hi, mut p_lo, mut p_hi) = canonical_bracket(ann, gamma, d)?;
    if target_p < p_lo || target_p > p_hi {
        return Ok((false, ZERO, ZERO));
    }
    // for (uint256 i; i < MAX_BISECT && hi - lo > 1; ++i)
    for _ in 0..MAX_BISECT {
        if fp::sub(hi, lo)? <= ONE {
            break;
        }
        let mid = fp::add(lo, fp::div(fp::sub(hi, lo)?, TWO)?)?;
        let p_mid = price_at(ann, gamma, d, mid)?;
        if p_mid <= target_p {
            lo = mid;
            p_lo = p_mid;
        } else {
            hi = mid;
            p_hi = p_mid;
        }
        // if (pHi - pLo <= targetP.fullMulDiv(PRICE_TOL_WAD, WAD)) break
        if fp::sub(p_hi, p_lo)? <= fp::full_mul_div(target_p, PRICE_TOL_WAD, WAD)? {
            break;
        }
    }
    let x0 = if favor_credit { hi } else { lo };
    let x1 = get_y(ann, gamma, x0, d)?;
    Ok((true, x0, x1))
}

/// The canonical spot `get_p` at `(x0, get_y(x0))` on the fixed-D curve.
///
/// port of UniPoolPairEffectiveState._priceAt (UniPoolPairEffectiveState.sol:830).
fn price_at(ann: U256, gamma: U256, d: U256, x0: U256) -> Result<U256> {
    let x1 = get_y(ann, gamma, x0, d)?;
    get_p(ann, gamma, x0, x1, d)
}
