//! Marginal prices of CryptoSwap pools, by implicit differentiation of the invariant at constant
//! `D`. Not part of upstream `curve-math`, which prices a fixed swap of 10^15 raw units: 0.001 of
//! an 18-decimal coin, but 10^9 of a 6-decimal one.

use alloy_primitives::U256;

const WAD: U256 = U256::from_limbs([1_000_000_000_000_000_000, 0, 0, 0]);
const A_MULTIPLIER: U256 = U256::from_limbs([10_000, 0, 0, 0]);
const FEE_DENOMINATOR: U256 = U256::from_limbs([10_000_000_000, 0, 0, 0]);

/// The factor that converts raw units of each coin to normalized units, scaled by 1e18.
pub fn coin_scales<const N: usize>(
    precisions: &[U256; N],
    price_scale: &[U256],
) -> Option<[U256; N]> {
    let mut scales = [U256::ZERO; N];
    for (k, scale) in scales.iter_mut().enumerate() {
        let price = if k == 0 { WAD } else { *price_scale.get(k - 1)? };
        *scale = precisions[k].checked_mul(price)?;
    }
    Some(scales)
}

/// The normalized balances (`xp` in the contracts).
pub fn normalize<const N: usize>(balances: &[U256; N], scales: &[U256; N]) -> Option<[U256; N]> {
    let mut xp = [U256::ZERO; N];
    for (k, x) in xp.iter_mut().enumerate() {
        *x = balances[k].checked_mul(scales[k])? / WAD;
    }
    Some(xp)
}

/// Returns `solved`, the balance of the coin bought that puts the pool on its invariant, or `None`
/// when the pool holds less of that coin.
///
/// A pool holds less when its stored `D` is out of date: `A` or `gamma` is ramping, or ramped, and
/// no exchange has stored a new `D` since. `get_amount_out` finds no output for a small swap then,
/// so there is no price either. The contract may still trade: every version recomputes `D` during
/// a ramp, and some do so at the first exchange after it. This code does not.
///
/// A shortfall of up to 1e-6 of the stored balance counts as rounding. Of the funded mainnet
/// CryptoSwap pools at block 26702711, the largest shortfall of a pool with a current `D` was
/// 8.1e-9 (`0x8c6ed02dc829fb6e60408ea693872f41e8b6db96`). Shortfalls from an out-of-date `D`
/// started at 7.8e-5, except in one dust pool.
pub fn balance_on_invariant(stored: U256, solved: U256) -> Option<U256> {
    let rounding = stored / U256::from(1_000_000u64);
    (solved <= stored.checked_add(rounding)?).then_some(solved)
}

/// `D * dF/dx_k` of the CryptoSwap invariant `F`, up to a factor common to all coins and scaled by
/// 1e18, for coins `i` and `j`. `xp` must lie on the invariant.
///
/// With `K0 = N^N * prod(x) / D^N` and `g = gamma + 1 - K0`, the invariant is
/// `K0 - 1 + ANN * K0 * (gamma / g)^2 * (S / D - 1) = 0`. Differentiating it and substituting the
/// invariant for `S / D - 1` gives
/// `(1 + 2 * K0 * (1 - K0) / g) * D / x_k + ANN * K0 * (gamma / g)^2`.
pub fn cryptoswap_slopes<const N: usize>(
    xp: &[U256; N],
    d: U256,
    ann: U256,
    gamma: U256,
    i: usize,
    j: usize,
) -> Option<(U256, U256)> {
    let n = U256::from(N);
    let mut k0 = WAD;
    for x in xp {
        k0 = k0
            .checked_mul(n)?
            .checked_mul(*x)?
            .checked_div(d)?;
    }
    // K0 is at most 1 on the invariant. Rounding can put it a few units above.
    let k0 = k0.min(WAD);
    let g = gamma.checked_add(WAD - k0)?;
    let curvature = U256::from(2u64)
        .checked_mul(k0)?
        .checked_mul(WAD - k0)?
        .checked_div(g)?;
    let product_term = WAD.checked_add(curvature)?;
    let gamma_ratio = gamma.checked_mul(WAD)?.checked_div(g)?;
    let sum_term = ann
        .checked_mul(gamma_ratio)?
        .checked_mul(gamma_ratio)?
        .checked_div(WAD)?
        .checked_mul(k0)?
        .checked_div(WAD * A_MULTIPLIER)?;
    let slope = |x: U256| {
        product_term
            .checked_mul(d)?
            .checked_div(x)?
            .checked_add(sum_term)
    };
    Some((slope(xp[i])?, slope(xp[j])?))
}

/// `dF/dx_k` of the StableSwap invariant used by the TwoCrypto `v0.1.0` math, scaled by 1e18, for
/// coins `i` and `j`: `ANN + D_P / x_k`, where `D_P = D^(N+1) / (N^N * prod(x))`.
pub fn stableswap_slopes<const N: usize>(
    xp: &[U256; N],
    d: U256,
    amp: U256,
    i: usize,
    j: usize,
) -> Option<(U256, U256)> {
    let n = U256::from(N);
    let mut d_p = d;
    for x in xp {
        d_p = d_p
            .checked_mul(d)?
            .checked_div(x.checked_mul(n)?)?;
    }
    let sum_term = amp
        .checked_mul(n)?
        .checked_mul(WAD)?
        .checked_div(A_MULTIPLIER)?;
    let slope = |x: U256| {
        d_p.checked_mul(WAD)?
            .checked_div(x)?
            .checked_add(sum_term)
    };
    Some((slope(xp[i])?, slope(xp[j])?))
}

/// The price of coin `i` in coin `j` in raw units, net of `fee`, as `(numerator, denominator)`.
pub fn price_from_slopes<const N: usize>(
    (slope_i, slope_j): (U256, U256),
    scales: &[U256; N],
    fee: U256,
    i: usize,
    j: usize,
) -> Option<(U256, U256)> {
    let numerator = slope_i
        .checked_mul(scales[i])?
        .checked_mul(FEE_DENOMINATOR.checked_sub(fee)?)?;
    let denominator = slope_j
        .checked_mul(scales[j])?
        .checked_mul(FEE_DENOMINATOR)?;
    if numerator.is_zero() || denominator.is_zero() {
        return None;
    }
    Some((numerator, denominator))
}

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::*;

    /// The shortfall is in units of 1e-24 of the stored balance.
    #[rstest]
    #[case::largest_of_a_current_pool(8_100_000_000_000_000, true)]
    #[case::at_the_limit(1_000_000_000_000_000_000, true)]
    #[case::past_the_limit(1_000_000_000_000_000_001, false)]
    #[case::smallest_of_a_stale_pool(78_000_000_000_000_000_000, false)]
    fn test_balance_on_invariant_shortfall(#[case] shortfall: u128, #[case] accepted: bool) {
        let stored = U256::from(10u64).pow(U256::from(24u64));
        let solved = stored + U256::from(shortfall);

        assert_eq!(balance_on_invariant(stored, solved), accepted.then_some(solved));
    }
}
