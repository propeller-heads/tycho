//! An f64 model of a StableSwap pool's price after a swap. It starts the exact search close to
//! the answer, so the exact integer math runs a few times instead of dozens.

use alloy_primitives::U256;

use super::{NormalizedStablePool, MAX_BOUND_DOUBLINGS, MAX_BOUND_HALVINGS, MAX_COINS};
use crate::evm::protocol::u256_num::u256_to_f64;

const FEE_SCALE: f64 = 1e10;
const RATE_SCALE: f64 = 1e18;
const MAX_ESTIMATE_ITERATIONS: usize = 60;
/// The residual, as a fraction of the aim price, below which the estimate counts as converged.
const CONVERGED_RESIDUAL: f64 = 1e-14;
/// The relative input step that measures the price slope.
const SLOPE_STEP: f64 = 1e-4;
/// Newton steps from the invariant before a swap to the invariant after it. The fee moves the
/// invariant by far less than 1e-4, and each step squares the relative error.
const INVARIANT_STEPS: usize = 2;
/// The share of the input balance that probes the price slope.
const PROBE_SHARE: f64 = 1e-6;

/// An input amount whose modelled price is at the aim, and the price slope there.
pub(super) struct Estimate {
    pub amount_in: f64,
    /// The change in the price, as a fraction of the aim, per relative change of `amount_in`.
    /// Negative.
    pub slope: f64,
}

/// The bracket endpoint that the last false-position step moved.
#[derive(PartialEq)]
enum Moved {
    Neither,
    Lo,
    Hi,
}

/// A StableSwap pool in f64, in the units of [`NormalizedStablePool`].
pub(super) struct PriceEstimator {
    coins: usize,
    coins_f: f64,
    xp: [f64; MAX_COINS],
    rates: [f64; MAX_COINS],
    balances: [f64; MAX_COINS],
    d: f64,
    /// `amp * coins / a_precision`.
    ann: f64,
    fee: f64,
    /// The off-peg fee multiplier as a ratio. Values of 1 or below leave the fee flat.
    fee_multiplier: f64,
    has_dynamic_fee: bool,
    admin_fee: f64,
}

impl PriceEstimator {
    /// Returns `None` when a pool value does not fit f64.
    pub(super) fn new(pool: &NormalizedStablePool<'_>) -> Option<Self> {
        let coins = pool.balances.len();
        let to_f64 = |value: U256| u256_to_f64(value).ok();
        let mut estimator = Self {
            coins,
            coins_f: f64::from(u32::try_from(coins).ok()?),
            xp: [0.0; MAX_COINS],
            rates: [0.0; MAX_COINS],
            balances: [0.0; MAX_COINS],
            d: to_f64(pool.d)?,
            ann: to_f64(pool.amp)? * f64::from(u32::try_from(coins).ok()?) /
                to_f64(pool.math.a_precision)?,
            fee: to_f64(pool.fee)? / FEE_SCALE,
            fee_multiplier: to_f64(pool.offpeg_fee_multiplier)? / FEE_SCALE,
            has_dynamic_fee: pool.math.dynamic_fee.is_some(),
            admin_fee: to_f64(pool.admin_fee)? / FEE_SCALE,
        };
        for k in 0..coins {
            estimator.xp[k] = to_f64(pool.xp[k])?;
            estimator.rates[k] = to_f64(pool.rates[k])? / RATE_SCALE;
            estimator.balances[k] = to_f64(pool.balances[k])?;
        }
        Some(estimator)
    }

    /// Finds the input of coin `i` that brings the price of `i` in coin `j` to `aim_price`,
    /// starting from the pre-swap price `spot_price`. Returns `None` when the model does not
    /// bracket the aim.
    pub(super) fn estimate(
        &self,
        i: usize,
        j: usize,
        aim_price: f64,
        spot_price: f64,
    ) -> Option<Estimate> {
        let residual = |amount_in: f64| {
            self.price_after(i, j, amount_in)
                .map(|price| price / aim_price - 1.0)
        };
        let g_spot = spot_price / aim_price - 1.0;
        if g_spot <= 0.0 {
            return None;
        }
        let ((mut lo, mut g_lo), (mut hi, mut g_hi)) = self.bracket(i, g_spot, residual)?;

        let mut moved = Moved::Neither;
        let mut amount_in = hi;
        let mut g_at_amount = g_hi;
        for _ in 0..MAX_ESTIMATE_ITERATIONS {
            let ratio = g_lo / (g_lo - g_hi);
            amount_in =
                if ratio > 0.0 && ratio < 1.0 { lo + (hi - lo) * ratio } else { 0.5 * (lo + hi) };
            if amount_in <= lo || amount_in >= hi {
                break;
            }
            g_at_amount = residual(amount_in)?;
            if g_at_amount.abs() <= CONVERGED_RESIDUAL {
                break;
            }
            if g_at_amount > 0.0 {
                if moved == Moved::Lo {
                    g_hi *= 0.5;
                }
                (lo, g_lo, moved) = (amount_in, g_at_amount, Moved::Lo);
            } else {
                if moved == Moved::Hi {
                    g_lo *= 0.5;
                }
                (hi, g_hi, moved) = (amount_in, g_at_amount, Moved::Hi);
            }
        }
        let stepped = residual(amount_in * (1.0 + SLOPE_STEP))?;
        let slope = (stepped - g_at_amount) / SLOPE_STEP;
        (slope.is_finite() && slope < 0.0).then_some(Estimate { amount_in, slope })
    }

    /// Returns two inputs `(lo, g_lo)` and `(hi, g_hi)` whose residuals `g` straddle zero. A
    /// probe near the spot price gives the slope of the price, which places `hi` close to the
    /// answer. `hi` starts at most at the balance of coin `i` and doubles while the residual
    /// there stays positive.
    fn bracket(
        &self,
        i: usize,
        g_spot: f64,
        residual: impl Fn(f64) -> Option<f64>,
    ) -> Option<((f64, f64), (f64, f64))> {
        let balance = self.balances[i];
        let probe = balance * PROBE_SHARE;
        let g_probe = residual(probe)?;
        if g_probe <= 0.0 {
            return Some(((0.0, g_spot), (probe, g_probe)));
        }
        let (mut lo, mut g_lo) = (probe, g_probe);
        let guess = g_probe * probe / (g_spot - g_probe);
        let mut hi =
            if guess.is_finite() && guess > probe { (2.0 * guess).min(balance) } else { balance };
        let mut halvings = 0;
        let mut g_hi = loop {
            if let Some(g) = residual(hi) {
                break g;
            }
            halvings += 1;
            if halvings > MAX_BOUND_HALVINGS {
                return None;
            }
            hi = 0.5 * (lo + hi);
        };
        let mut doublings = 0;
        while g_hi > 0.0 {
            if doublings == MAX_BOUND_DOUBLINGS {
                return None;
            }
            doublings += 1;
            (lo, g_lo) = (hi, g_hi);
            hi *= 2.0;
            g_hi = residual(hi)?;
        }
        Some(((lo, g_lo), (hi, g_hi)))
    }

    /// The marginal price, fee included, after selling `amount_in` of coin `i` for coin `j`.
    pub(super) fn price_after(&self, i: usize, j: usize, amount_in: f64) -> Option<f64> {
        let (post_xp, post_d) = self.after_swap(i, j, amount_in)?;
        let post_xp = &post_xp[..self.coins];
        let d_p = self.d_product(post_xp, post_d);
        let marginal = (self.ann * post_xp[i] + d_p) / (self.ann * post_xp[j] + d_p);
        let balance_ratio = (post_xp[j] / self.rates[j]) / (post_xp[i] / self.rates[i]);
        let price = marginal * balance_ratio * (1.0 - self.fee_rate(post_xp[i], post_xp[j]));
        (price.is_finite() && price > 0.0).then_some(price)
    }

    /// The invariant after selling `amount_in` of coin `i` for coin `j`.
    pub(super) fn invariant_after(&self, i: usize, j: usize, amount_in: f64) -> Option<f64> {
        self.after_swap(i, j, amount_in)
            .map(|(_, post_d)| post_d)
    }

    /// The normalized balances and the invariant after selling `amount_in` of coin `i` for coin
    /// `j`, with the admin share of the fee left out of the balance of `j`.
    fn after_swap(&self, i: usize, j: usize, amount_in: f64) -> Option<([f64; MAX_COINS], f64)> {
        let x_new = self.xp[i] + amount_in * self.rates[i];
        let y_new = self.balance_after(i, j, x_new)?;
        let gross = self.xp[j] - y_new;
        if gross <= 0.0 || gross.is_nan() {
            return None;
        }
        let fee = gross * self.fee_rate(0.5 * (self.xp[i] + x_new), 0.5 * (self.xp[j] + y_new));
        let mut post_xp = self.xp;
        post_xp[i] = x_new;
        post_xp[j] = y_new + fee * (1.0 - self.admin_fee);
        let post_d = self.invariant(&post_xp[..self.coins])?;
        Some((post_xp, post_d))
    }

    /// The normalized balance of coin `j` that keeps the invariant when coin `i` holds `x_new`.
    fn balance_after(&self, i: usize, j: usize, x_new: f64) -> Option<f64> {
        let mut c = self.d;
        let mut others = 0.0;
        for k in (0..self.coins).filter(|&k| k != j) {
            let x = if k == i { x_new } else { self.xp[k] };
            others += x;
            c = c * self.d / (x * self.coins_f);
        }
        c = c * self.d / (self.ann * self.coins_f);
        let gap = others + self.d / self.ann - self.d;
        let root = (gap * gap + 4.0 * c).sqrt();
        let y = if gap >= 0.0 { 2.0 * c / (gap + root) } else { 0.5 * (root - gap) };
        (y.is_finite() && y > 0.0).then_some(y)
    }

    /// The invariant at `post_xp`, by Newton steps from the invariant before the swap.
    fn invariant(&self, post_xp: &[f64]) -> Option<f64> {
        let sum: f64 = post_xp.iter().sum();
        let mut d = self.d;
        for _ in 0..INVARIANT_STEPS {
            let d_p = self.d_product(post_xp, d);
            d = (self.ann * sum + d_p * self.coins_f) * d /
                ((self.ann - 1.0) * d + (self.coins_f + 1.0) * d_p);
        }
        d.is_finite().then_some(d)
    }

    /// `d^(coins + 1) / (coins^coins * prod(xs))`.
    fn d_product(&self, xs: &[f64], d: f64) -> f64 {
        xs.iter()
            .fold(d, |acc, x| acc * d / (x * self.coins_f))
    }

    /// The fee rate for a swap between normalized balances `xi` and `xj`. A dynamic fee rounds
    /// down to a whole unit of `1 / FEE_SCALE`, as the pool's integer math does.
    fn fee_rate(&self, xi: f64, xj: f64) -> f64 {
        if !self.has_dynamic_fee || self.fee_multiplier <= 1.0 {
            return self.fee;
        }
        let sum = xi + xj;
        let rate = self.fee_multiplier * self.fee /
            ((self.fee_multiplier - 1.0) * 4.0 * xi * xj / (sum * sum) + 1.0);
        (rate * FEE_SCALE).floor() / FEE_SCALE
    }
}
