// SPDX-License-Identifier: LicenseRef-Fynd-License-1.1
//! The stored-D reuse of `CryptoSwapMath.sol` (:1039-:1198): a checkpoint of D is served when a
//! staged residual of the invariant brackets it inside Newton's own window, so a swap's answer
//! depends on the checkpoint it finds.

use ruint::uint;

use super::{
    super::{
        fixedpoint::{
            self as fp,
            evm::{add, and, div, gt, iszero, lt, mul, mulmod, or, rem, shl, shl_u, shr, sub},
            WAD,
        },
        Result, Revert, U256,
    },
    cryptoswap::{below_ratio, check_params, classify_d, sort_desc, try_get_d, FOUR, ZERO},
    types::{A_MULTIPLIER, MAX_X, MIN_X},
};

/// `ROOT_K_MAX` (CryptoSwapMath.sol:41).
const ROOT_K_MAX: u64 = 195;
/// `ROOT_WINDOW_SHIFT` (CryptoSwapMath.sol:44).
const ROOT_WINDOW_SHIFT: usize = 60;
/// `ROOT_WINDOW_WEI` (CryptoSwapMath.sol:47).
const ROOT_WINDOW_WEI: u64 = 16;
/// `1 << 128`.
const TWO_POW_128: U256 = uint!(0x100000000000000000000000000000000_U256);
/// `0x400…0`, 2^250: the residual outside the bracket.
const TWO_POW_250: U256 =
    uint!(0x400000000000000000000000000000000000000000000000000000000000000_U256);

/// [`try_get_d`] served from `d_candidate` when [`d_within`] accepts it inside the root window
/// `(dCandidate >> 60) + 16`; any other candidate solves cold. Same verdict, same failure surface.
///
/// port of CryptoSwapMath._tryGetDVerified (CryptoSwapMath.sol:1039).
pub(in crate::evm::protocol::unipool_v3::pair) fn try_get_d_verified(
    ann: U256,
    gamma: U256,
    x0: U256,
    x1: U256,
    d_candidate: U256,
) -> Result<(U256, bool)> {
    if !d_candidate.is_zero() {
        check_params(ann, gamma)?;
        let (hi, lo) = sort_desc(x0, x1);
        if hi < MIN_X || hi > MAX_X {
            return Err(Revert::CryptoSwapInvalidInput);
        }
        if below_ratio(hi, lo)? {
            return Ok((ZERO, false));
        }
        // slack = (dCandidate >> ROOT_WINDOW_SHIFT) + ROOT_WINDOW_WEI
        let slack = fp::add_u(fp::evm::shr_u(ROOT_WINDOW_SHIFT, d_candidate), ROOT_WINDOW_WEI)?;
        if d_within(ann, gamma, hi, lo, d_candidate, slack, slack)? {
            return classify_d(gamma, hi, lo, d_candidate);
        }
    }
    try_get_d(ann, gamma, x0, x1)
}

/// Whether `d` lies in `[D* − below, D* + above]` around the exact invariant `D*` of `(x0, x1)`, on
/// the one-sided staged residual: an accepted `d` always does; a true one may still be refused.
///
/// port of CryptoSwapMath._dWithin (CryptoSwapMath.sol:1066).
pub(super) fn d_within(
    ann: U256,
    gamma: U256,
    x0: U256,
    x1: U256,
    d: U256,
    below: U256,
    above: U256,
) -> Result<bool> {
    // if (d <= above || d + below >= 1 << 128 || x0 > MAX_X || x1 > MAX_X || x0 == 0 || x1 == 0)
    // return false
    if d <= above ||
        fp::add(d, below)? >= TWO_POW_128 ||
        x0 > MAX_X ||
        x1 > MAX_X ||
        x0.is_zero() ||
        x1.is_zero()
    {
        return Ok(false);
    }
    let k = root_k(fp::add(x0, x1)?)?;
    // within_ = _rootResidual(.., d + below, true, k) <= 0 && _rootResidual(.., d - above, false,
    // k) >= 0
    let r_hi = root_residual(ann, gamma, x0, x1, fp::add(d, below)?, true, k);
    if fp::sgt(r_hi, ZERO) {
        return Ok(false);
    }
    let r_lo = root_residual(ann, gamma, x0, x1, fp::sub(d, above)?, false, k);
    Ok(!fp::slt(r_lo, ZERO))
}

/// The staging exponent of [`root_residual`] for balances bounded by `bound`: `253 − log2(bound)`
/// (checked), capped at 195.
///
/// port of CryptoSwapMath._rootK (CryptoSwapMath.sol:1109).
pub(super) fn root_k(bound: U256) -> Result<u64> {
    let k = fp::sub(uint!(253_U256), fp::log2(bound))?;
    let [low, ..] = k.into_limbs();
    Ok(if low > ROOT_K_MAX { ROOT_K_MAX } else { low })
}

/// The assembly's `add(or(shl(sub(256, k), hi), shr(k, lo)), and(up, iszero(iszero(and(lo, sub(one,
/// 1))))))`: the 512-bit `[hi lo]` shifted right by `k`, one more when rounding up and a
/// shifted-out bit was set.
fn staged_shr(hi: U256, lo: U256, k: U256, one: U256, up: U256) -> U256 {
    add(
        or(shl(sub(uint!(256_U256), k), hi), shr(k, lo)),
        and(up, iszero(iszero(and(lo, sub(one, U256::ONE))))),
    )
}

/// The assembly's `add(div(a, b), and(up, iszero(iszero(mod(a, b)))))` (EVM `div` and `mod`: zero
/// by zero).
fn div_up_w(a: U256, b: U256, up: U256) -> U256 {
    add(div(a, b), and(up, iszero(iszero(rem(a, b)))))
}

/// The 512-bit product's high word as the assembly builds it from `[x0 x1] := [mul(a, b), mulmod(a,
/// b, not(0))]`: `sub(sub(mm, lo), lt(mm, lo))`.
fn high_word(a: U256, b: U256) -> (U256, U256) {
    let lo = mul(a, b);
    let mm = mulmod(a, b, U256::MAX);
    (sub(sub(mm, lo), lt(mm, lo)), lo)
}

/// The normalised invariant residual `H = 16·A·p·(σ − 1) − v·(1 + v/γ)²` (`p = x0·x1/D²`, `σ =
/// S/D`, `v = 1 − 4p`), the sign of Curve's `F`, staged at `2^k` with every rounding toward `up`:
/// decreasing in `d`, increasing in each balance, `±2^250` outside the bracket. An int256 word.
///
/// port of CryptoSwapMath._rootResidual (CryptoSwapMath.sol:1125), its assembly word for word
/// (every operation wraps; shifts of 256 or more are zero; `div` and `mod` by zero are zero).
pub(super) fn root_residual(
    ann: U256,
    gamma: U256,
    x0: U256,
    x1: U256,
    d: U256,
    up_in: bool,
    k: u64,
) -> U256 {
    let k = U256::from(k);
    let mut up = fp::evm::word(up_in);
    {
        let s = add(x0, x1);
        // past S (≥ 2√P): σ < 1 and v > 0, so H < 0
        if d > s {
            return TWO_POW_250.wrapping_neg();
        }
        let p4 = mul(FOUR, mul(x0, x1));
        let d2 = mul(d, d);
        // at or under 2√P: v ≤ 0 and σ ≥ 1, so H ≥ 0, zero only at the balanced root D = S = 2√P
        if d2 <= p4 {
            return mul(iszero(and(fp::evm::eq(d2, p4), fp::evm::eq(d, s))), TWO_POW_250);
        }
        // at S: σ = 1 and v > 0, so H < 0
        if d == s {
            return TWO_POW_250.wrapping_neg();
        }
    }
    let one = shl(k, U256::ONE);
    // u_i = x_i·2^k / D, rounded toward up
    let mut u0 = div_up_w(shl(k, x0), d, up);
    let mut u1 = div_up_w(shl(k, x1), d, up);
    // p = u0·u1 / 2^k from the 512-bit product (lo in x0, hi in x1), toward up
    let (h, l) = high_word(u0, u1);
    let p = staged_shr(h, l, k, one, up);
    // σ − 1, floored at 0: u0 := add(u0, u1); u0 := mul(gt(u0, one), sub(u0, one))
    u0 = add(u0, u1);
    u0 = mul(gt(u0, one), sub(u0, one));
    // T1 = (p·(σ − 1)/2^k)·4·ann / A_MULTIPLIER (10 000), toward up
    let (h, l) = high_word(p, u0);
    u1 = mul(staged_shr(h, l, k, one, up), shl_u(2, ann));
    let t1 = div_up_w(u1, A_MULTIPLIER, up);
    // v = 1 − 4p on the SAME p (an upper p pairs with a lower v), floored at 0
    let p4 = shl_u(2, p);
    u0 = mul(gt(one, p4), sub(one, p4));
    // T2 = (v·rr/2^k)·rr/2^k with rr = 2^k + v·WAD/gamma, rounded AGAINST up
    up = iszero(up);
    u1 = mul(u0, WAD);
    u1 = add(one, div_up_w(u1, gamma, up));
    let (h, l) = high_word(u0, u1);
    u0 = staged_shr(h, l, k, one, up);
    let (h, l) = high_word(u0, u1);
    u0 = staged_shr(h, l, k, one, up);
    sub(t1, u0)
}
