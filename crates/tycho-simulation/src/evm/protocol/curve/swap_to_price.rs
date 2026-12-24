//! Native swap-to-price solver for Curve pools. Not part of the vendored `curve-math` tree.
//!
//! A StableSwap pool is solved by estimating the answer in f64 ([`estimate`]) and settling it
//! with the pool's exact integer math; Illinois false position on the exact math is the fallback.
//! A CryptoSwap pool runs Illinois false position directly ([`crypto`]).

mod crypto;
mod estimate;

use std::{
    borrow::Cow,
    cmp::Ordering,
    ops::{Deref, DerefMut},
};

use alloy_primitives::{U256, U512};

pub(super) use self::crypto::{charges_fee, crypto_exchange, swap_to_price_crypto};
use self::estimate::PriceEstimator;
use crate::evm::{
    protocol::{
        curve::{
            math::{core, Pool},
            pool_memo::{Fraction, PairMemo},
        },
        u256_num::u256_to_f64,
    },
    query_pool_swap::tolerance_width,
};

const PRECISION: U256 = U256::from_limbs([1_000_000_000_000_000_000, 0, 0, 0]);
const FEE_DENOMINATOR: U256 = U256::from_limbs([10_000_000_000, 0, 0, 0]);
const MAX_ITERATIONS: usize = 32;
/// Maximum halvings of the upper search bound when the pool math fails at the full balance.
const MAX_BOUND_HALVINGS: usize = 4;
/// Maximum doublings of the upper search bound while the price there stays above the band.
const MAX_BOUND_DOUBLINGS: usize = 4;
/// Maximum exact correction steps after the first exact evaluation of an f64 estimate.
const MAX_REFINEMENTS: usize = 4;
/// The most coins one Curve pool holds.
const MAX_COINS: usize = 8;
/// The narrowest price band a pool with a dynamic fee can hit. The fee moves in whole units of
/// `1 / FEE_DENOMINATOR`, so the price jumps by 1e-10 of itself at each unit, and a band narrower
/// than one jump may lie between two reachable prices.
const DYNAMIC_FEE_BAND_WIDTH: f64 = 3e-10;

/// Error returned by the swap-to-price solvers.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SwapToPriceError {
    /// The solver holds no such pool: a CryptoSwap pool given to the StableSwap solver, a pool
    /// with more than eight coins, or one with fewer rates than balances.
    #[error("no native swap-to-price solver for this pool variant")]
    UnsupportedVariant,
    /// Selling coin `i` only lowers the price, so no swap reaches a target above spot.
    #[error("target price is above the current spot price")]
    TargetAboveSpot,
    /// Selling the largest input that the search tries does not lower the price to the target.
    #[error("target price is below the pool's reachable limit")]
    TargetBelowLimit,
    /// The pool is a CryptoSwap pool with a fee. After a swap the contract updates `D` and
    /// `price_scale` from the fee it earned (`tweak_price`), which this solver does not model, so
    /// it cannot tell which swap leaves the pool at the target.
    #[error("the price after a swap is not modelled for a CryptoSwap pool with a fee")]
    PostSwapPriceNotModelled,
    /// The pool math overflowed or failed, or the search ended outside the tolerance band.
    #[error("pool math failed or the search did not reach the tolerance band")]
    MathFailed,
    /// The coin indices are equal or out of range, or the target fraction has a zero part.
    #[error("invalid swap-to-price input: {0}")]
    InvalidInput(String),
}

type GetDFromFn = fn(&[U256], U256, Option<U256>) -> Option<U256>;
type GetYFn = fn(usize, usize, U256, &[U256], U256, U256) -> Option<U256>;
type DynamicFeeFn = fn(U256, U256, U256, U256) -> U256;

/// One amount per pool coin, stored inline.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct CoinAmounts {
    amounts: [U256; MAX_COINS],
    len: usize,
}

impl CoinAmounts {
    /// Returns `None` when `amounts` holds more than [`MAX_COINS`] values.
    pub(super) fn from_slice(amounts: &[U256]) -> Option<Self> {
        let mut inline = [U256::ZERO; MAX_COINS];
        inline
            .get_mut(..amounts.len())?
            .copy_from_slice(amounts);
        Some(Self { amounts: inline, len: amounts.len() })
    }

    fn zeroed(len: usize) -> Option<Self> {
        (len <= MAX_COINS).then_some(Self { amounts: [U256::ZERO; MAX_COINS], len })
    }
}

impl Deref for CoinAmounts {
    type Target = [U256];

    fn deref(&self) -> &[U256] {
        &self.amounts[..self.len]
    }
}

impl DerefMut for CoinAmounts {
    fn deref_mut(&mut self) -> &mut [U256] {
        &mut self.amounts[..self.len]
    }
}

/// The output of one swap and the pool balances after it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Exchange {
    pub amount_out: U256,
    pub balances: CoinAmounts,
}

/// An exchange and the pool's marginal price after it.
pub(super) struct PricedExchange {
    pub price: Fraction,
    pub exchange: Exchange,
}

/// The input that moves a pool's price to the target, and the exchange it makes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct TargetPriceSwap {
    pub amount_in: U256,
    pub exchange: Exchange,
}

/// The `get_d` and `get_y` functions and the quote rules of one StableSwap variant.
struct VariantMath {
    /// `get_d_from(xp, amp, start)` returns the invariant, iterating from `start` when given.
    get_d_from: GetDFromFn,
    /// `get_y(i, j, x_new, xp, d, amp)` returns the new normalized balance of coin `j`.
    get_y: GetYFn,
    a_precision: U256,
    /// Whether the variant subtracts 1 wei from `xp[j] - y_new` (V1/V2/STETH/NG/Meta).
    minus_one_offset: bool,
    /// `(xp_i, xp_j, fee, offpeg_fee_multiplier) -> fee` for NG/ALend.
    dynamic_fee: Option<DynamicFeeFn>,
}

const V0_MATH: VariantMath = VariantMath {
    get_d_from: core::stableswap_v0::get_d_from,
    get_y: core::stableswap_v0::get_y,
    a_precision: core::stableswap_v0::A_PRECISION,
    minus_one_offset: false,
    dynamic_fee: None,
};

const V1_MATH: VariantMath = VariantMath {
    get_d_from: core::stableswap_v1::get_d_from,
    get_y: core::stableswap_v1::get_y,
    a_precision: core::stableswap_v1::A_PRECISION,
    minus_one_offset: true,
    dynamic_fee: None,
};

const V2_MATH: VariantMath = VariantMath {
    get_d_from: core::stableswap_v2::get_d_from,
    get_y: core::stableswap_v2::get_y,
    a_precision: core::stableswap_v2::A_PRECISION,
    minus_one_offset: true,
    dynamic_fee: None,
};

const STETH_MATH: VariantMath = VariantMath {
    get_d_from: core::stableswap_steth::get_d_from,
    get_y: core::stableswap_steth::get_y,
    a_precision: core::stableswap_steth::A_PRECISION,
    minus_one_offset: true,
    dynamic_fee: None,
};

const ALEND_MATH: VariantMath = VariantMath {
    get_d_from: core::stableswap_alend::get_d_from,
    get_y: core::stableswap_alend::get_y,
    a_precision: core::stableswap_alend::A_PRECISION,
    minus_one_offset: false,
    dynamic_fee: Some(core::stableswap_alend::dynamic_fee),
};

const NG_MATH: VariantMath = VariantMath {
    get_d_from: core::stableswap_ng::get_d_from,
    get_y: core::stableswap_ng::get_y,
    a_precision: core::stableswap_ng::A_PRECISION,
    minus_one_offset: true,
    dynamic_fee: Some(core::stableswap_ng::dynamic_fee),
};

const META_MATH: VariantMath = VariantMath {
    get_d_from: core::stableswap_meta::get_d_from,
    get_y: core::stableswap_meta::get_y,
    a_precision: core::stableswap_meta::A_PRECISION,
    minus_one_offset: true,
    dynamic_fee: None,
};

/// A StableSwap pool in one layout for every variant, with its pre-swap normalized balances and
/// invariant. `rates` are 1e18-scaled, so ALend's `precision_mul` becomes
/// `precision_mul * PRECISION`.
pub(super) struct NormalizedStablePool<'p> {
    balances: &'p [U256],
    rates: Cow<'p, [U256]>,
    amp: U256,
    fee: U256,
    offpeg_fee_multiplier: U256,
    math: VariantMath,
    admin_fee: U256,
    legacy_balance_rounding: bool,
    /// Normalized balances `balances[k] * rates[k] / PRECISION`.
    xp: CoinAmounts,
    /// The invariant `D` at `xp`.
    d: U256,
}

/// Returns the invariant `D` of a StableSwap pool, or `None` for a CryptoSwap pool or when the
/// pool math fails.
pub(super) fn stable_invariant(pool: &Pool) -> Option<U256> {
    NormalizedStablePool::new(pool, U256::ZERO, None)
        .ok()
        .map(|normalized| normalized.d)
}

impl<'p> NormalizedStablePool<'p> {
    /// Builds the solver view of `pool`, with `admin_fee` as the admin share of the output fee
    /// scaled by 1e10. `cached_invariant` is the pool's invariant when the caller already holds it.
    ///
    /// # Errors
    ///
    /// Returns [`SwapToPriceError::UnsupportedVariant`] for a CryptoSwap pool, a pool with more
    /// than [`MAX_COINS`] coins or a pool with fewer rates than balances,
    /// [`SwapToPriceError::InvalidInput`] when `admin_fee` exceeds the fee denominator, and
    /// [`SwapToPriceError::MathFailed`] when the pool math fails.
    pub(super) fn new(
        pool: &'p Pool,
        admin_fee: U256,
        cached_invariant: Option<U256>,
    ) -> Result<Self, SwapToPriceError> {
        if admin_fee > FEE_DENOMINATOR {
            return Err(SwapToPriceError::InvalidInput(format!(
                "admin fee {admin_fee} exceeds the fee denominator"
            )));
        }
        let mut normalized = Self::from_pool(pool).ok_or(SwapToPriceError::UnsupportedVariant)?;
        normalized.admin_fee = admin_fee;
        normalized.xp = normalized
            .normalize(normalized.balances)
            .ok_or(SwapToPriceError::MathFailed)?;
        normalized.d = match cached_invariant {
            Some(d) => d,
            None => (normalized.math.get_d_from)(&normalized.xp, normalized.amp, None)
                .ok_or(SwapToPriceError::MathFailed)?,
        };
        Ok(normalized)
    }

    /// Returns `None` for CryptoSwap variants, pools with more than [`MAX_COINS`] coins and pools
    /// with fewer rates than balances.
    fn from_pool(pool: &'p Pool) -> Option<Self> {
        let borrowed = |rates: &'p Vec<U256>| Cow::Borrowed(rates.as_slice());
        let (balances, rates, amp, fee, offpeg_fee_multiplier, math) = match pool {
            Pool::StableSwapV0 { balances, rates, amp, fee } => {
                (balances, borrowed(rates), amp, fee, U256::ZERO, V0_MATH)
            }
            Pool::StableSwapV1 { balances, rates, amp, fee } => {
                (balances, borrowed(rates), amp, fee, U256::ZERO, V1_MATH)
            }
            Pool::StableSwapV2 { balances, rates, amp, fee } => {
                (balances, borrowed(rates), amp, fee, U256::ZERO, V2_MATH)
            }
            Pool::StableSwapSTETH { balances, rates, amp, fee } => {
                (balances, borrowed(rates), amp, fee, U256::ZERO, STETH_MATH)
            }
            Pool::StableSwapALend { balances, precision_mul, amp, fee, offpeg_fee_multiplier } => {
                let rates = precision_mul
                    .iter()
                    .map(|p| *p * PRECISION)
                    .collect();
                (balances, Cow::Owned(rates), amp, fee, *offpeg_fee_multiplier, ALEND_MATH)
            }
            Pool::StableSwapNG { balances, rates, amp, fee, offpeg_fee_multiplier } => {
                (balances, borrowed(rates), amp, fee, *offpeg_fee_multiplier, NG_MATH)
            }
            Pool::StableSwapMeta { balances, rates, amp, fee } => {
                (balances, borrowed(rates), amp, fee, U256::ZERO, META_MATH)
            }
            Pool::TwoCryptoV1 { .. } |
            Pool::TwoCryptoNG { .. } |
            Pool::TwoCryptoStable { .. } |
            Pool::TriCryptoV1 { .. } |
            Pool::TriCryptoNG { .. } => return None,
        };
        if balances.len() > MAX_COINS || rates.len() < balances.len() {
            return None;
        }
        Some(NormalizedStablePool {
            balances,
            rates,
            amp: *amp,
            fee: *fee,
            offpeg_fee_multiplier,
            math,
            admin_fee: U256::ZERO,
            legacy_balance_rounding: matches!(pool, Pool::StableSwapV0 { .. }),
            xp: CoinAmounts::zeroed(0)?,
            d: U256::ZERO,
        })
    }

    /// Returns the amount of coin `i` to sell so that the price of `i` in coin `j` lands in `band`.
    /// A target equal to spot returns zero. `memo` memoizes the pre-swap spot price of the pair.
    ///
    /// # Errors
    ///
    /// Returns [`SwapToPriceError::InvalidInput`] for equal or out-of-range coin indices,
    /// [`SwapToPriceError::TargetAboveSpot`] when the target exceeds the spot price,
    /// [`SwapToPriceError::TargetBelowLimit`] when no tried input lowers the price to the band, and
    /// [`SwapToPriceError::MathFailed`] when the pool math fails or the search ends outside the
    /// band.
    pub(super) fn swap_to_price(
        &self,
        i: usize,
        j: usize,
        band: &TargetBand,
        memo: &PairMemo,
    ) -> Result<TargetPriceSwap, SwapToPriceError> {
        check_coins(self.balances.len(), i, j)?;
        let band = &self.widen(*band);
        let spot = memo
            .spot(|| self.spot_price(i, j))
            .ok_or(SwapToPriceError::MathFailed)?;
        match fraction_cmp(&spot, band.num, band.den) {
            Ordering::Less => return Err(SwapToPriceError::TargetAboveSpot),
            Ordering::Equal => {
                let exchange = self
                    .exchange(i, j, U256::ZERO)
                    .ok_or(SwapToPriceError::MathFailed)?;
                return Ok(TargetPriceSwap { amount_in: U256::ZERO, exchange });
            }
            Ordering::Greater => {}
        }
        if let Some(swap) = self.estimate_and_refine(i, j, band, &spot) {
            return Ok(swap);
        }
        self.search_exactly(i, j, band, &spot)
    }

    /// Returns `band`, widened to the narrowest band this pool's price can land in. Only a fee
    /// that varies with the pool balances makes the price jump.
    fn widen(&self, band: TargetBand) -> TargetBand {
        if self.offpeg_fee_multiplier > FEE_DENOMINATOR {
            TargetBand { min_width: DYNAMIC_FEE_BAND_WIDTH, ..band }
        } else {
            band
        }
    }

    /// Estimates the answer in f64, then moves it onto the band with exact evaluations. Returns
    /// `None` when the estimate fails or does not settle.
    fn estimate_and_refine(
        &self,
        i: usize,
        j: usize,
        band: &TargetBand,
        spot: &Fraction,
    ) -> Option<TargetPriceSwap> {
        let estimator = PriceEstimator::new(self)?;
        let aim_price = fraction_to_f64(&(band.num, band.den))? * (1.0 + band.aim_excess());
        let estimate = estimator.estimate_amount_in(i, j, aim_price, fraction_to_f64(spot)?)?;
        let mut amount_in = f64_to_amount(estimate.amount_in)?;
        for _ in 0..=MAX_REFINEMENTS {
            let invariant_hint = u256_to_f64(amount_in)
                .ok()
                .and_then(|amount| estimator.invariant_after(i, j, amount))
                .and_then(|d| U256::try_from(d).ok());
            let priced = self.post_swap_price(i, j, amount_in, invariant_hint)?;
            let excess = band.excess(&priced.price);
            if !priced.exchange.amount_out.is_zero() &&
                excess >= 0.0 &&
                excess <= band.max_accepted_excess()
            {
                return Some(TargetPriceSwap { amount_in, exchange: priced.exchange });
            }
            let relative_step = -(excess - band.aim_excess()) / estimate.slope;
            amount_in = step_amount(amount_in, relative_step)?;
        }
        None
    }

    /// Searches the exact math from the pool balance: probes an upper bound, widens it while the
    /// price stays above the band, then runs false position.
    fn search_exactly(
        &self,
        i: usize,
        j: usize,
        band: &TargetBand,
        spot: &Fraction,
    ) -> Result<TargetPriceSwap, SwapToPriceError> {
        let price_at = |amount_in| self.post_swap_price(i, j, amount_in, None);
        let (hi, priced) = self
            .upper_bound(i, j)
            .ok_or(SwapToPriceError::MathFailed)?;
        let spot_residual = band.excess(spot) - band.aim_excess();
        match expand_bound(price_at, band, spot_residual, hi, priced)? {
            SearchStart::InBand(swap) => Ok(swap),
            SearchStart::Bracket(bracket) => false_position(price_at, band, bracket),
        }
    }

    /// Returns the first upper search bound and the post-swap price there. The bound starts at
    /// the balance of coin `i`, the soft limit of `get_limits`, and halves while the math fails.
    fn upper_bound(&self, i: usize, j: usize) -> Option<(U256, PricedExchange)> {
        let mut hi = self.balances[i];
        for _ in 0..MAX_BOUND_HALVINGS {
            if hi.is_zero() {
                return None;
            }
            if let Some(priced) = self.post_swap_price(i, j, hi, None) {
                return Some((hi, priced));
            }
            hi /= U256::from(2);
        }
        None
    }

    /// Normalized balances `xp[k] = balances[k] * rates[k] / PRECISION`.
    fn normalize(&self, balances: &[U256]) -> Option<CoinAmounts> {
        let mut xp = CoinAmounts::zeroed(balances.len())?;
        for ((slot, balance), rate) in xp
            .iter_mut()
            .zip(balances)
            .zip(self.rates.iter())
        {
            *slot = balance.checked_mul(*rate)? / PRECISION;
        }
        Some(xp)
    }

    /// Returns the output of selling `dx` of coin `i` for coin `j`, and the pricing balances
    /// after it, which exclude the admin share of the output fee.
    pub(super) fn exchange(&self, i: usize, j: usize, dx: U256) -> Option<Exchange> {
        check_coins(self.balances.len(), i, j).ok()?;
        let mut balances = CoinAmounts::from_slice(self.balances)?;
        if dx.is_zero() {
            return Some(Exchange { amount_out: U256::ZERO, balances });
        }
        let xp = &self.xp;
        let x_new = xp[i].checked_add(dx.checked_mul(self.rates[i])? / PRECISION)?;
        let y_new = (self.math.get_y)(i, j, x_new, xp, self.d, self.amp)?;
        let offset = if self.math.minus_one_offset { U256::ONE } else { U256::ZERO };
        let gross = xp[j]
            .checked_sub(y_new)?
            .checked_sub(offset)?;
        let fee_rate = match self.math.dynamic_fee {
            Some(dynamic_fee) => dynamic_fee(
                xp[i].checked_add(x_new)? / U256::from(2),
                xp[j].checked_add(y_new)? / U256::from(2),
                self.fee,
                self.offpeg_fee_multiplier,
            ),
            None => self.fee,
        };
        // exchange charges fees in normalized units, even where get_dy denormalizes first.
        let fee = fee_rate.checked_mul(gross)? / FEE_DENOMINATOR;
        let admin = fee.checked_mul(self.admin_fee)? / FEE_DENOMINATOR;
        let amount = gross
            .checked_sub(fee)?
            .checked_mul(PRECISION)? /
            self.rates[j];
        if self.legacy_balance_rounding {
            balances[i] = x_new.checked_mul(PRECISION)? / self.rates[i];
            balances[j] = y_new
                .checked_add(fee.checked_sub(admin)?)?
                .checked_mul(PRECISION)? /
                self.rates[j];
        } else {
            let admin = admin.checked_mul(PRECISION)? / self.rates[j];
            balances[i] = balances[i].checked_add(dx)?;
            balances[j] = balances[j]
                .checked_sub(amount)?
                .checked_sub(admin)?;
        }
        Some(Exchange { amount_out: amount, balances })
    }

    /// Returns the exchange for `dx` and the post-exchange marginal price, using balances net of
    /// admin fees. `invariant_hint` is a guess of the invariant after the exchange, which saves
    /// Newton iterations when it is near.
    fn post_swap_price(
        &self,
        i: usize,
        j: usize,
        dx: U256,
        invariant_hint: Option<U256>,
    ) -> Option<PricedExchange> {
        let exchange = self.exchange(i, j, dx)?;
        let post_xp = self.normalize(&exchange.balances)?;
        let post_d =
            (self.math.get_d_from)(&post_xp, self.amp, Some(invariant_hint.unwrap_or(self.d)))?;
        let price = self.price_fraction(&post_xp, &exchange.balances, post_d, i, j)?;
        Some(PricedExchange { price, exchange })
    }

    /// Returns the spot price of the pool before any swap.
    pub(super) fn spot_price(&self, i: usize, j: usize) -> Option<Fraction> {
        self.price_fraction(&self.xp, self.balances, self.d, i, j)
    }

    /// Returns the spot price dy/dx, fee included, as `(numerator, denominator)`.
    fn price_fraction(
        &self,
        xp: &[U256],
        balances: &[U256],
        d: U256,
        i: usize,
        j: usize,
    ) -> Option<Fraction> {
        let n = U256::from(xp.len());
        let ann_eff = self.amp.checked_mul(n)? / self.math.a_precision;
        let mut d_p = d;
        for x_k in xp {
            d_p = d_p
                .checked_mul(d)?
                .checked_div(x_k.checked_mul(n)?)?;
        }
        let num_xp = ann_eff
            .checked_mul(xp[i])?
            .checked_add(d_p)?;
        let den_xp = ann_eff
            .checked_mul(xp[j])?
            .checked_add(d_p)?;
        let effective_fee = match self.math.dynamic_fee {
            Some(dynamic_fee) => dynamic_fee(xp[i], xp[j], self.fee, self.offpeg_fee_multiplier),
            None => self.fee,
        };
        let numerator = num_xp
            .checked_mul(balances[j])?
            .checked_mul(FEE_DENOMINATOR - effective_fee)?;
        let denominator = den_xp
            .checked_mul(balances[i])?
            .checked_mul(FEE_DENOMINATOR)?;
        (!denominator.is_zero()).then_some((numerator, denominator))
    }
}

/// Checks that `i` and `j` are different coins of an `n`-coin pool.
pub(super) fn check_coins(n: usize, i: usize, j: usize) -> Result<(), SwapToPriceError> {
    if i >= n || j >= n || i == j {
        return Err(SwapToPriceError::InvalidInput(format!(
            "coin indices {i} and {j} must differ and be below {n}"
        )));
    }
    Ok(())
}

/// Converts an f64 input estimate to an amount of at least 1 wei.
fn f64_to_amount(amount: f64) -> Option<U256> {
    U256::try_from(amount.floor().max(1.0)).ok()
}

/// Moves `amount_in` by the fraction `relative_step`, by at least 1 wei and never to zero.
fn step_amount(amount_in: U256, relative_step: f64) -> Option<U256> {
    let offset = U256::try_from((u256_to_f64(amount_in).ok()? * relative_step.abs()).floor())
        .ok()?
        .max(U256::ONE);
    if relative_step >= 0.0 {
        amount_in.checked_add(offset)
    } else {
        amount_in
            .checked_sub(offset)
            .filter(|next| !next.is_zero())
    }
}

/// Where the search starts after [`expand_bound`].
#[expect(
    clippy::large_enum_variant,
    reason = "InBand is the rare early exit, and boxing it would allocate on the hot path"
)]
enum SearchStart {
    /// The price at this probed input is already in the band.
    InBand(TargetPriceSwap),
    Bracket(Bracket),
}

/// Doubles the upper bound `hi` while the price there stays above the band, because the balance
/// of coin `i` is a search start and not a protocol limit. Stops at the first bound whose price
/// is in the band or below the target, or where the pool math fails. `spot_residual` is the
/// residual of the pre-swap price.
///
/// # Errors
///
/// Returns [`SwapToPriceError::TargetBelowLimit`] when the price stays above the band after
/// [`MAX_BOUND_DOUBLINGS`] doublings, or when the bound overflows.
fn expand_bound(
    price_at: impl Fn(U256) -> Option<PricedExchange>,
    band: &TargetBand,
    spot_residual: f64,
    mut hi: U256,
    mut priced: PricedExchange,
) -> Result<SearchStart, SwapToPriceError> {
    let mut lo = U256::ZERO;
    let mut g_lo = spot_residual;
    let mut doublings = 0;
    loop {
        if band.contains(&priced.price) {
            let swap = TargetPriceSwap { amount_in: hi, exchange: priced.exchange };
            return Ok(SearchStart::InBand(swap));
        }
        let excess = band.excess(&priced.price);
        let g_hi = excess - band.aim_excess();
        if excess < 0.0 {
            return Ok(SearchStart::Bracket(Bracket::new(lo, hi, g_lo, g_hi)));
        }
        if doublings == MAX_BOUND_DOUBLINGS {
            return Err(SwapToPriceError::TargetBelowLimit);
        }
        doublings += 1;
        (lo, g_lo) = (hi, g_hi);
        hi = hi
            .checked_mul(U256::from(2))
            .ok_or(SwapToPriceError::TargetBelowLimit)?;
        let Some(next) = price_at(hi) else {
            // The crossing can still lie between the last priced bound and this one.
            return Ok(SearchStart::Bracket(Bracket::new(lo, hi, g_lo, f64::NAN)));
        };
        priced = next;
    }
}

/// Illinois false position on `g(dx) = excess(dx) - aim`, with `g(lo) > 0` and `g(hi) < 0`.
fn false_position(
    price_at: impl Fn(U256) -> Option<PricedExchange>,
    band: &TargetBand,
    mut bracket: Bracket,
) -> Result<TargetPriceSwap, SwapToPriceError> {
    let mut best: Option<BestPoint> = None;
    for _ in 0..MAX_ITERATIONS {
        if bracket.is_closed() {
            break;
        }
        let dx = next_dx(bracket.lo, bracket.hi, bracket.g_lo, bracket.g_hi);
        let Some(priced) = price_at(dx) else {
            bracket.move_hi_unpriced(dx);
            continue;
        };
        let excess = band.excess(&priced.price);
        if excess < 0.0 {
            bracket.move_hi(dx, excess - band.aim_excess());
            continue;
        }
        if !priced.exchange.amount_out.is_zero() {
            if excess <= band.max_accepted_excess() {
                return Ok(TargetPriceSwap { amount_in: dx, exchange: priced.exchange });
            }
            best = Some(BestPoint {
                swap: TargetPriceSwap { amount_in: dx, exchange: priced.exchange },
                excess,
            });
        }
        bracket.move_lo(dx, excess - band.aim_excess());
    }
    BestPoint::accept(best, band, bracket.is_closed())
}

/// The target price as an exact fraction, with the caller's tolerance.
#[derive(Clone, Copy)]
pub(super) struct TargetBand {
    num: U256,
    den: U256,
    tolerance: f64,
    /// The narrowest band width the pool's price can land in.
    min_width: f64,
    /// Whether a search that ends outside the band returns its nearest point above the target.
    nearest_above: bool,
    /// Whether a bracket that closed to 1 wei returns its point above the target, even outside
    /// the band. Tolerance 0 always does.
    accept_closed_bracket: bool,
}

impl TargetBand {
    /// The band `[num / den, num / den * (1 + width)]`, where `width` is `tolerance` or the
    /// widths that [`TargetBand::width`] substitutes.
    ///
    /// # Errors
    ///
    /// Returns [`SwapToPriceError::InvalidInput`] when `num` or `den` is zero.
    pub(super) fn new(num: U256, den: U256, tolerance: f64) -> Result<Self, SwapToPriceError> {
        if num.is_zero() || den.is_zero() {
            return Err(SwapToPriceError::InvalidInput(format!(
                "target fraction {num}/{den} has a zero part"
            )));
        }
        Ok(Self {
            num,
            den,
            tolerance,
            min_width: 0.0,
            nearest_above: false,
            accept_closed_bracket: false,
        })
    }

    /// Returns the band with the nearest-point fallback of [`BestPoint::accept`] switched on.
    pub(super) fn with_nearest_above(self) -> Self {
        Self { nearest_above: true, ..self }
    }

    /// Returns the band with `accept_closed_bracket` switched on.
    pub(super) fn with_closed_bracket(self) -> Self {
        Self { accept_closed_bracket: true, ..self }
    }

    /// The band width as a fraction of the target. Tolerance 0 gets the width of
    /// [`tolerance_width`].
    fn width(&self) -> f64 {
        tolerance_width(self.tolerance).max(self.min_width)
    }

    /// The price's distance above the target as a fraction of the target, negative below it.
    /// The subtraction is exact, so the result keeps its precision next to the target.
    fn excess(&self, price: &Fraction) -> f64 {
        let lhs = U512::from(price.0) * U512::from(self.den);
        let rhs = U512::from(self.num) * U512::from(price.1);
        if lhs >= rhs {
            u512_to_f64(lhs - rhs) / u512_to_f64(rhs)
        } else {
            -(u512_to_f64(rhs - lhs) / u512_to_f64(rhs))
        }
    }

    fn contains(&self, price: &Fraction) -> bool {
        let excess = self.excess(price);
        (0.0..=self.width()).contains(&excess)
    }

    /// Accepts only the lower half of the band, so caller-side f64 rounding stays in the band.
    fn max_accepted_excess(&self) -> f64 {
        0.5 * self.width()
    }

    fn aim_excess(&self) -> f64 {
        0.25 * self.width()
    }
}

/// The bracket endpoint that the last false-position step moved.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum LastMoved {
    Neither,
    Lo,
    Hi,
}

/// The search interval `[lo, hi]` and the residuals g(lo) > 0 and g(hi) < 0. `g_hi` is NaN when
/// the pool math fails at `hi`.
struct Bracket {
    lo: U256,
    hi: U256,
    g_lo: f64,
    g_hi: f64,
    last_moved: LastMoved,
}

impl Bracket {
    /// A bracket from `lo` to `hi` that has not moved yet.
    fn new(lo: U256, hi: U256, g_lo: f64, g_hi: f64) -> Self {
        Self { lo, hi, g_lo, g_hi, last_moved: LastMoved::Neither }
    }

    fn is_closed(&self) -> bool {
        self.hi.saturating_sub(self.lo) <= U256::from(1)
    }

    /// When the same endpoint moves twice in a row, halves the other residual (Illinois step).
    fn move_lo(&mut self, dx: U256, g: f64) {
        if self.last_moved == LastMoved::Lo {
            self.g_hi *= 0.5;
        }
        self.lo = dx;
        self.g_lo = g;
        self.last_moved = LastMoved::Lo;
    }

    fn move_hi(&mut self, dx: U256, g: f64) {
        if self.last_moved == LastMoved::Hi {
            self.g_lo *= 0.5;
        }
        self.hi = dx;
        self.g_hi = g;
        self.last_moved = LastMoved::Hi;
    }

    /// Moves `hi` to an unquotable input. The NaN residual makes `next_dx` bisect.
    fn move_hi_unpriced(&mut self, dx: U256) {
        self.hi = dx;
        self.g_hi = f64::NAN;
        self.last_moved = LastMoved::Neither;
    }
}

/// The evaluated input with the smallest price at or above the target.
struct BestPoint {
    swap: TargetPriceSwap,
    excess: f64,
}

impl BestPoint {
    /// Returns the best point when its price is in the band, when the bracket closed to 1 wei and
    /// the tolerance is zero or the band accepts a closed bracket, or when the band asks for its
    /// nearest point above the target.
    /// Otherwise returns [`SwapToPriceError::MathFailed`].
    fn accept(
        best: Option<Self>,
        band: &TargetBand,
        bracket_closed: bool,
    ) -> Result<TargetPriceSwap, SwapToPriceError> {
        let Some(best) = best else {
            return Err(SwapToPriceError::MathFailed);
        };
        let in_band = best.excess <= band.width();
        let exact_limit = bracket_closed && (band.tolerance == 0.0 || band.accept_closed_bracket);
        if !(in_band || exact_limit || band.nearest_above) {
            return Err(SwapToPriceError::MathFailed);
        }
        Ok(best.swap)
    }
}

/// Compares the fraction `frac.0 / frac.1` against `num / den` without loss of precision.
fn fraction_cmp(frac: &Fraction, num: U256, den: U256) -> Ordering {
    let lhs = U512::from(frac.0) * U512::from(den);
    let rhs = U512::from(num) * U512::from(frac.1);
    lhs.cmp(&rhs)
}

fn fraction_to_f64(frac: &Fraction) -> Option<f64> {
    let num = u256_to_f64(frac.0).ok()?;
    let den = u256_to_f64(frac.1).ok()?;
    if den == 0.0 {
        return None;
    }
    Some(num / den)
}

#[expect(
    clippy::cast_precision_loss,
    reason = "each 64-bit limb rounds to the nearest f64, a relative error of 1e-16"
)]
fn u512_to_f64(value: U512) -> f64 {
    const LIMB_SCALE: f64 = 18_446_744_073_709_551_616.0;
    value
        .as_limbs()
        .iter()
        .rev()
        .fold(0.0, |acc, limb| acc * LIMB_SCALE + *limb as f64)
}

/// Returns the false-position step clamped to `[lo + 1, hi - 1]`, or the midpoint when the
/// residuals give no usable ratio.
fn next_dx(lo: U256, hi: U256, g_lo: f64, g_hi: f64) -> U256 {
    let width = hi - lo;
    let mid = lo + width / U256::from(2);
    if !g_lo.is_finite() || !g_hi.is_finite() || g_lo <= 0.0 || g_hi >= 0.0 {
        return mid;
    }
    let ratio = g_lo / (g_lo - g_hi);
    if !ratio.is_finite() || ratio <= 0.0 || ratio >= 1.0 {
        return mid;
    }
    // f64 keeps a small ratio. A fixed-point ratio rounds it to zero and forces 1 wei steps.
    let Ok(width_f) = u256_to_f64(width) else {
        return mid;
    };
    let Ok(offset) = U256::try_from((width_f * ratio).floor()) else {
        return mid;
    };
    let dx = lo.saturating_add(offset);
    let min_dx = lo + U256::from(1);
    let max_dx = hi - U256::from(1);
    dx.clamp(min_dx, max_dx)
}

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::*;

    const WAD: u128 = 1_000_000_000_000_000_000;
    const RATE_6_DEC: u128 = 1_000_000_000_000_000_000_000_000_000_000;

    fn v1_two_coin() -> Pool {
        Pool::StableSwapV1 {
            balances: vec![U256::from(50_000_000u128 * WAD), U256::from(48_000_000u128 * WAD)],
            rates: vec![U256::from(WAD), U256::from(WAD)],
            amp: U256::from(2000u64),
            fee: U256::from(1_000_000u64),
        }
    }

    fn v0_two_coin() -> Pool {
        Pool::StableSwapV0 {
            balances: vec![U256::from(50_000_000u128 * WAD), U256::from(48_000_000u128 * WAD)],
            rates: vec![U256::from(WAD), U256::from(WAD)],
            amp: U256::from(2000u64),
            fee: U256::from(1_000_000u64),
        }
    }

    fn v2_two_coin() -> Pool {
        Pool::StableSwapV2 {
            balances: vec![U256::from(50_000_000u128 * WAD), U256::from(48_000_000u128 * WAD)],
            rates: vec![U256::from(WAD), U256::from(WAD)],
            amp: U256::from(200_000u64),
            fee: U256::from(4_000_000u64),
        }
    }

    fn steth_two_coin() -> Pool {
        Pool::StableSwapSTETH {
            balances: vec![U256::from(50_000_000u128 * WAD), U256::from(48_000_000u128 * WAD)],
            rates: vec![U256::from(WAD), U256::from(WAD)],
            amp: U256::from(5000u64),
            fee: U256::from(1_000_000u64),
        }
    }

    fn v1_three_coin_mixed_decimals() -> Pool {
        // 3pool state at block 24669924 (DAI 18 dec, USDC 6 dec, USDT 6 dec).
        Pool::StableSwapV1 {
            balances: vec![
                U256::from(63_975_337_809_806_329_031_583_135u128),
                U256::from(61_219_263_170_093u128),
                U256::from(37_832_425_459_809u128),
            ],
            rates: vec![U256::from(WAD), U256::from(RATE_6_DEC), U256::from(RATE_6_DEC)],
            amp: U256::from(4000u64),
            fee: U256::from(1_500_000u64),
        }
    }

    fn ng_dynamic_fee() -> Pool {
        // The pool is imbalanced so the offpeg fee multiplier raises the fee.
        Pool::StableSwapNG {
            balances: vec![U256::from(1_500_000u128 * WAD), U256::from(700_000u128 * WAD)],
            rates: vec![U256::from(WAD), U256::from(WAD)],
            amp: U256::from(40_000u64),
            fee: U256::from(4_000_000u64),
            offpeg_fee_multiplier: U256::from(20_000_000_000u64),
        }
    }

    fn ng_flat_curve() -> Pool {
        Pool::StableSwapNG {
            balances: vec![U256::from(50_000_000u128 * WAD), U256::from(48_000_000u128 * WAD)],
            rates: vec![U256::from(WAD), U256::from(WAD)],
            amp: U256::from(500_000u64),
            fee: U256::from(4_000_000u64),
            offpeg_fee_multiplier: U256::from(20_000_000_000u64),
        }
    }

    fn meta_with_virtual_price() -> Pool {
        // rates[1] carries the base pool's virtual price (1.03).
        Pool::StableSwapMeta {
            balances: vec![U256::from(500_000u128 * WAD), U256::from(480_000u128 * WAD)],
            rates: vec![U256::from(WAD), U256::from(1_030_000_000_000_000_000u128)],
            amp: U256::from(50_000u64),
            fee: U256::from(4_000_000u64),
        }
    }

    fn alend_precision_mul() -> Pool {
        Pool::StableSwapALend {
            balances: vec![
                U256::from(20_000_000u128 * WAD),
                U256::from(18_000_000_000_000u128), // 6 decimals
            ],
            precision_mul: vec![U256::from(1u64), U256::from(1_000_000_000_000u128)],
            amp: U256::from(20_000u64),
            fee: U256::from(2_000_000u64),
            offpeg_fee_multiplier: U256::from(20_000_000_000u64),
        }
    }

    fn stable(pool: &Pool) -> NormalizedStablePool<'_> {
        NormalizedStablePool::new(pool, U256::ZERO, None).expect("StableSwap pool")
    }

    fn solve(
        pool: &Pool,
        i: usize,
        j: usize,
        target: &Fraction,
        tolerance: f64,
    ) -> Result<TargetPriceSwap, SwapToPriceError> {
        let band = TargetBand::new(target.0, target.1, tolerance)?;
        stable(pool).swap_to_price(i, j, &band, &PairMemo::default())
    }

    fn spot(pool: &Pool, i: usize, j: usize) -> Fraction {
        pool.spot_price(i, j)
            .expect("spot price")
    }

    /// The spot price of `pool` after selling `dx`, from the pool's own `get_d`.
    fn post_swap_spot(pool: &Pool, i: usize, j: usize, dx: U256) -> Fraction {
        let exchange = stable(pool)
            .exchange(i, j, dx)
            .expect("exchange");
        let mut post = pool.clone();
        for (index, balance) in exchange.balances.iter().enumerate() {
            post.set_balance(index, *balance)
                .unwrap();
        }
        spot(&post, i, j)
    }

    fn scaled_target(spot: &Fraction, multiplier: f64) -> Fraction {
        #[expect(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "test multipliers are small and positive"
        )]
        let ppb = U256::from((multiplier * 1e9) as u64);
        (spot.0 * ppb, spot.1 * U256::from(1_000_000_000u64))
    }

    /// Fails unless `price` is in `[target, target * (1 + tolerance)]`, compared exactly.
    fn assert_in_band(price: &Fraction, target: &Fraction, tolerance: f64) {
        let band = TargetBand::new(target.0, target.1, tolerance).expect("target band");
        let excess = band.excess(price);
        assert!(excess >= 0.0, "post-swap price is {excess} below the target");
        assert!(
            excess <= band.width(),
            "post-swap price is {excess} above the target, band is {}",
            band.width()
        );
    }

    fn exchange_of(amount: u64) -> Exchange {
        Exchange {
            amount_out: U256::from(amount),
            balances: CoinAmounts::from_slice(&[]).expect("empty balances"),
        }
    }

    /// Price `1 / (1 + dx)` that the math cannot quote above `max_dx`.
    fn capped_price(max_dx: u64) -> impl Fn(U256) -> Option<PricedExchange> {
        move |dx| {
            (dx <= U256::from(max_dx)).then(|| PricedExchange {
                price: (U256::ONE, U256::ONE + dx),
                exchange: exchange_of(1),
            })
        }
    }

    fn band(num: u64, den: u64, tolerance: f64) -> TargetBand {
        TargetBand::new(U256::from(num), U256::from(den), tolerance).expect("target band")
    }

    #[test]
    fn test_search_accepts_endpoint_inside_full_tolerance_band() {
        let pool = Pool::StableSwapV1 {
            balances: vec![U256::from(10u64).pow(U256::from(24)); 2],
            rates: vec![U256::from(WAD); 2],
            amp: U256::from(2000),
            fee: U256::from(1_000_000),
        };
        let target = (U256::from(499), U256::from(1000));
        let band = TargetBand::new(target.0, target.1, 0.001).unwrap();
        let solver = stable(&pool);

        // The price at dx = the entire input balance is ~0.49907778: above target, in band.
        let swap = solver
            .search_exactly(0, 1, &band, &spot(&pool, 0, 1))
            .unwrap();

        assert_eq!(swap.amount_in, pool.balances()[0]);
        assert_in_band(&post_swap_spot(&pool, 0, 1, swap.amount_in), &target, 0.001);
    }

    fn flat_pool_with_input_balance_above_the_target() -> (Pool, Fraction, TargetBand) {
        let pool = Pool::StableSwapV1 {
            balances: vec![U256::from(10u64).pow(U256::from(24)); 2],
            rates: vec![U256::from(WAD); 2],
            amp: U256::from(2000),
            fee: U256::from(1_000_000),
        };
        // The price at dx = the entire input balance is ~0.49907778: above the band.
        let target = (U256::from(45), U256::from(100));
        let band = TargetBand::new(target.0, target.1, 0.001).unwrap();
        (pool, target, band)
    }

    #[test]
    fn test_swap_to_price_past_input_balance() {
        let (pool, target, band) = flat_pool_with_input_balance_above_the_target();

        let swap = stable(&pool)
            .swap_to_price(0, 1, &band, &PairMemo::default())
            .unwrap();

        assert!(swap.amount_in > pool.balances()[0], "expected an input above the balance");
        assert_in_band(&post_swap_spot(&pool, 0, 1, swap.amount_in), &target, 0.001);
    }

    #[test]
    fn test_search_exactly_past_input_balance() {
        let (pool, target, band) = flat_pool_with_input_balance_above_the_target();

        let swap = stable(&pool)
            .search_exactly(0, 1, &band, &spot(&pool, 0, 1))
            .unwrap();

        assert!(swap.amount_in > pool.balances()[0], "expected an input above the balance");
        assert_in_band(&post_swap_spot(&pool, 0, 1, swap.amount_in), &target, 0.001);
    }

    #[test]
    fn test_expand_bound_searches_up_to_a_math_failure() {
        // The first bound is 100. The math fails above 350, and the target 1/301 is at dx = 300.
        let price_at = capped_price(350);
        let band = band(1, 301, 0.001);
        let first = price_at(U256::from(100)).unwrap();
        let spot_residual = band.excess(&(U256::ONE, U256::ONE)) - band.aim_excess();

        let SearchStart::Bracket(bracket) =
            expand_bound(&price_at, &band, spot_residual, U256::from(100), first).unwrap()
        else {
            panic!("expected a bracket");
        };

        assert_eq!((bracket.lo, bracket.hi), (U256::from(200), U256::from(400)));
        assert!(bracket.g_hi.is_nan());
        assert_eq!(
            false_position(price_at, &band, bracket)
                .unwrap()
                .amount_in,
            U256::from(300)
        );
    }

    #[rstest]
    #[case::reachable(17, Some(16))]
    #[case::unreachable(18, None)]
    fn test_expand_bound_stops_after_max_doublings(
        #[case] target_den: u64,
        #[case] in_band_amount: Option<u64>,
    ) {
        // The first bound is 1, so the last bound is 2^MAX_BOUND_DOUBLINGS = 16.
        let price_at = capped_price(u64::MAX);
        let first = price_at(U256::ONE).unwrap();

        let expanded = expand_bound(&price_at, &band(1, target_den, 0.0), 0.0, U256::ONE, first);

        match in_band_amount {
            Some(amount) => assert!(
                matches!(expanded, Ok(SearchStart::InBand(swap)) if swap.amount_in == U256::from(amount))
            ),
            None => assert!(matches!(expanded, Err(SwapToPriceError::TargetBelowLimit))),
        }
    }

    #[test]
    fn test_exchange_deducts_admin_share_from_pricing_balance() {
        let wad24 = U256::from(10u64).pow(U256::from(24));
        let pool = Pool::StableSwapNG {
            balances: vec![wad24, wad24 * U256::from(2)],
            rates: vec![U256::from(WAD); 2],
            amp: U256::from(100000),
            fee: U256::from(50_000_000),
            offpeg_fee_multiplier: U256::from(1_000_000_000_000u64),
        };
        let dx = U256::from(5_000u64) * U256::from(WAD);
        let with_admin = NormalizedStablePool::new(&pool, U256::from(5_000_000_000u64), None)
            .unwrap()
            .exchange(0, 1, dx)
            .unwrap();

        let no_admin = stable(&pool)
            .exchange(0, 1, dx)
            .unwrap();

        // Independent NG review vector: floor(floor(gross * dynamic_fee / 1e10) / 2).
        let admin = U256::from(14_039_380_074_488_993_917u128);
        assert_eq!(with_admin.balances[0], wad24 + dx);
        assert_eq!(with_admin.balances[1], wad24 * U256::from(2) - with_admin.amount_out - admin);
        assert_eq!(no_admin.amount_out, with_admin.amount_out);
        assert_eq!(no_admin.balances[1] - with_admin.balances[1], admin);
    }

    #[rstest]
    #[case::v0_two_coin(v0_two_coin(), 0, 1)]
    #[case::v0_two_coin_reverse(v0_two_coin(), 1, 0)]
    #[case::v1_two_coin(v1_two_coin(), 0, 1)]
    #[case::v1_two_coin_reverse(v1_two_coin(), 1, 0)]
    #[case::v1_mixed_decimals_18_to_6(v1_three_coin_mixed_decimals(), 0, 1)]
    #[case::v1_mixed_decimals_6_to_18(v1_three_coin_mixed_decimals(), 1, 0)]
    #[case::v1_mixed_decimals_6_to_6(v1_three_coin_mixed_decimals(), 2, 1)]
    #[case::v2_two_coin(v2_two_coin(), 0, 1)]
    #[case::steth_two_coin(steth_two_coin(), 0, 1)]
    #[case::alend_precision_mul(alend_precision_mul(), 0, 1)]
    #[case::alend_precision_mul_reverse(alend_precision_mul(), 1, 0)]
    #[case::ng_dynamic_fee(ng_dynamic_fee(), 0, 1)]
    #[case::ng_dynamic_fee_reverse(ng_dynamic_fee(), 1, 0)]
    #[case::ng_flat_curve(ng_flat_curve(), 0, 1)]
    #[case::meta_virtual_price(meta_with_virtual_price(), 0, 1)]
    #[case::meta_virtual_price_reverse(meta_with_virtual_price(), 1, 0)]
    fn test_swap_to_price_stableswap_variants(
        #[case] pool: Pool,
        #[case] i: usize,
        #[case] j: usize,
        #[values(0.0, 1e-11, 1e-6, 1e-3)] tolerance: f64,
        #[values(0.998, 0.99, 0.95)] multiplier: f64,
    ) {
        let current = spot(&pool, i, j);
        let target = scaled_target(&current, multiplier);
        let solver = stable(&pool);
        let band = solver.widen(TargetBand::new(target.0, target.1, tolerance).unwrap());

        let swap = solver
            .estimate_and_refine(i, j, &band, &current)
            .expect("the f64 estimate settles without the exact search");

        assert!(swap.amount_in > U256::ZERO);
        assert!(swap.exchange.amount_out > U256::ZERO);
        assert_in_band(&post_swap_spot(&pool, i, j, swap.amount_in), &target, band.width());
    }

    #[rstest]
    #[case::flat_fee(U256::ZERO, 1e-11)]
    #[case::offpeg_multiplier_at_one(U256::from(10_000_000_000u64), 1e-11)]
    #[case::dynamic_fee(U256::from(20_000_000_000u64), DYNAMIC_FEE_BAND_WIDTH)]
    fn test_widen_by_fee_kind(#[case] offpeg_fee_multiplier: U256, #[case] expected_width: f64) {
        let pool = Pool::StableSwapNG {
            balances: vec![U256::from(1_500_000u128 * WAD), U256::from(700_000u128 * WAD)],
            rates: vec![U256::from(WAD), U256::from(WAD)],
            amp: U256::from(40_000u64),
            fee: U256::from(4_000_000u64),
            offpeg_fee_multiplier,
        };
        let band = TargetBand::new(U256::ONE, U256::ONE, 1e-11).unwrap();

        let widened = stable(&pool).widen(band);

        assert_eq!(widened.width(), expected_width);
    }

    #[test]
    fn test_swap_to_price_spot_inside_band() {
        let pool = v1_two_coin();
        let target = scaled_target(&spot(&pool, 0, 1), 0.9999);

        let swap = solve(&pool, 0, 1, &target, 0.001).expect("spot is in the band");

        assert!(swap.amount_in > U256::ZERO);
        assert_in_band(&post_swap_spot(&pool, 0, 1, swap.amount_in), &target, 0.001);
    }

    /// Fails when the solver's copy of the quote and spot-price rules drifts from `Pool`.
    #[rstest]
    #[case::v0(v0_two_coin())]
    #[case::v1(v1_two_coin())]
    #[case::v1_mixed_decimals(v1_three_coin_mixed_decimals())]
    #[case::v2(v2_two_coin())]
    #[case::steth(steth_two_coin())]
    #[case::ng(ng_dynamic_fee())]
    #[case::meta(meta_with_virtual_price())]
    #[case::alend(alend_precision_mul())]
    fn test_normalized_pool_matches_pool_math(#[case] pool: Pool) {
        let normalized = stable(&pool);
        let n = pool.balances().len();
        for i in 0..n {
            for j in (0..n).filter(|&j| j != i) {
                assert_eq!(
                    normalized.spot_price(i, j),
                    pool.spot_price(i, j),
                    "spot price differs for {i} -> {j}"
                );
                for divisor in [1_000_000u64, 1_000, 10] {
                    let dx = pool.balances()[i] / U256::from(divisor);
                    let priced = normalized
                        .post_swap_price(i, j, dx, None)
                        .expect("post-swap price");
                    // Some get_dy variants denormalize before taking fees; exchange does it after.
                    let quoted = pool.get_amount_out(i, j, dx).unwrap();
                    assert!(
                        quoted.abs_diff(priced.exchange.amount_out) <= U256::ONE,
                        "quote differs for {i} -> {j}"
                    );
                    // The solver warm-starts `get_d`, which may end 1 wei from the cold start.
                    let cold = post_swap_spot(&pool, i, j, dx);
                    let drift = TargetBand::new(cold.0, cold.1, 0.0)
                        .unwrap()
                        .excess(&priced.price);
                    assert!(drift.abs() < 1e-15, "post-swap price differs by {drift}");
                }
            }
        }
    }

    #[rstest]
    #[case::v0(v0_two_coin())]
    #[case::v1(v1_two_coin())]
    #[case::v1_mixed_decimals(v1_three_coin_mixed_decimals())]
    #[case::v2(v2_two_coin())]
    #[case::steth(steth_two_coin())]
    #[case::ng(ng_dynamic_fee())]
    #[case::meta(meta_with_virtual_price())]
    #[case::alend(alend_precision_mul())]
    fn test_get_d_from_warm_and_cold_start(
        #[case] pool: Pool,
        #[values(1001, 999, 0)] start_per_mille: u64,
    ) {
        let solver = stable(&pool);
        let cold = solver.d;
        let start = if start_per_mille == 0 {
            solver.xp.iter().sum()
        } else {
            cold * U256::from(start_per_mille) / U256::from(1000)
        };

        let warm = (solver.math.get_d_from)(&solver.xp, solver.amp, Some(start)).unwrap();

        assert!(warm.abs_diff(cold) <= U256::from(2), "warm D {warm} differs from cold D {cold}");
    }

    /// Fails when the f64 price model drifts from the integer pool math.
    #[rstest]
    #[case::v0(v0_two_coin())]
    #[case::v1(v1_two_coin())]
    #[case::v1_mixed_decimals(v1_three_coin_mixed_decimals())]
    #[case::v2(v2_two_coin())]
    #[case::steth(steth_two_coin())]
    #[case::ng(ng_dynamic_fee())]
    #[case::meta(meta_with_virtual_price())]
    #[case::alend(alend_precision_mul())]
    fn test_price_estimator_against_exact_price(
        #[case] pool: Pool,
        #[values(1_000_000u64, 1_000, 10)] divisor: u64,
    ) {
        let solver = NormalizedStablePool::new(&pool, U256::from(5_000_000_000u64), None).unwrap();
        let estimator = PriceEstimator::new(&solver).expect("estimator");
        let dx = pool.balances()[0] / U256::from(divisor);
        let exact = solver
            .post_swap_price(0, 1, dx, None)
            .map(|priced| fraction_to_f64(&priced.price).unwrap())
            .unwrap();

        let modelled = estimator
            .price_after(0, 1, u256_to_f64(dx).unwrap())
            .unwrap();

        assert!(((modelled - exact) / exact).abs() < 1e-9, "model {modelled}, exact {exact}");
    }

    #[rstest]
    #[case::v1(v1_two_coin())]
    #[case::ng(ng_dynamic_fee())]
    fn test_swap_to_price_target_above_spot(#[case] pool: Pool) {
        let target = scaled_target(&spot(&pool, 0, 1), 1.01);

        let result = solve(&pool, 0, 1, &target, 0.001);

        assert_eq!(result, Err(SwapToPriceError::TargetAboveSpot));
    }

    #[test]
    fn test_swap_to_price_target_below_limit() {
        let pool = v1_two_coin();
        let current = spot(&pool, 0, 1);
        let target = (current.0, current.1 * U256::from(10u64).pow(U256::from(12)));

        let result = solve(&pool, 0, 1, &target, 0.001);

        assert_eq!(result, Err(SwapToPriceError::TargetBelowLimit));
    }

    #[rstest]
    #[case::same_coin(0, 0, U256::from(1u64), U256::from(1u64))]
    #[case::index_out_of_range(0, 2, U256::from(1u64), U256::from(1u64))]
    #[case::zero_numerator(0, 1, U256::ZERO, U256::from(1u64))]
    #[case::zero_denominator(0, 1, U256::from(1u64), U256::ZERO)]
    fn test_swap_to_price_invalid_input(
        #[case] i: usize,
        #[case] j: usize,
        #[case] target_num: U256,
        #[case] target_den: U256,
    ) {
        let result = solve(&v1_two_coin(), i, j, &(target_num, target_den), 0.001);

        assert!(
            matches!(result, Err(SwapToPriceError::InvalidInput(_))),
            "expected InvalidInput, got {result:?}"
        );
    }

    #[test]
    fn test_pool_with_more_coins_than_the_solver_holds() {
        let pool = Pool::StableSwapV1 {
            balances: vec![U256::from(1_000_000u128 * WAD); MAX_COINS + 1],
            rates: vec![U256::from(WAD); MAX_COINS + 1],
            amp: U256::from(2000u64),
            fee: U256::from(1_000_000u64),
        };

        let result = NormalizedStablePool::new(&pool, U256::ZERO, None);

        assert_eq!(result.err(), Some(SwapToPriceError::UnsupportedVariant));
    }

    #[test]
    fn test_stable_invariant_of_crypto_pool() {
        let wad = U256::from(WAD);
        let pool = Pool::TwoCryptoNG {
            balances: [U256::from(5000u64) * wad, U256::from(5000u64) * wad],
            precisions: [U256::from(1u64), U256::from(1u64)],
            price_scale: wad,
            d: U256::from(10000u64) * wad,
            ann: U256::from(540_000u64) * U256::from(10_000u64),
            gamma: U256::from(11_809_167_828_997u64),
            mid_fee: U256::from(3_000_000u64),
            out_fee: U256::from(30_000_000u64),
            fee_gamma: U256::from(230_000_000_000_000u64),
        };

        assert_eq!(stable_invariant(&pool), None);
    }

    #[rstest]
    #[case::in_band(Some(7), 5e-4, 0.001, false, Ok(7))]
    #[case::zero_tolerance_closed_bracket(Some(7), 5e-4, 0.0, true, Ok(7))]
    #[case::zero_tolerance_open_bracket(
        Some(7),
        5e-4,
        0.0,
        false,
        Err(SwapToPriceError::MathFailed)
    )]
    #[case::above_band(Some(7), 1e-2, 0.001, true, Err(SwapToPriceError::MathFailed))]
    #[case::no_point_above_the_target(None, 0.0, 0.001, true, Err(SwapToPriceError::MathFailed))]
    fn test_best_point_accept(
        #[case] amount_in: Option<u64>,
        #[case] excess: f64,
        #[case] tolerance: f64,
        #[case] bracket_closed: bool,
        #[case] expected: Result<u64, SwapToPriceError>,
    ) {
        let best = amount_in.map(|amount_in| BestPoint {
            swap: TargetPriceSwap { amount_in: U256::from(amount_in), exchange: exchange_of(1) },
            excess,
        });

        let accepted = BestPoint::accept(best, &band(1, 1, tolerance), bracket_closed);

        assert_eq!(accepted.map(|swap| swap.amount_in), expected.map(U256::from));
    }

    #[test]
    fn test_best_point_accept_nearest_above_target() {
        let swap = TargetPriceSwap { amount_in: U256::from(7), exchange: exchange_of(1) };
        let best = BestPoint { swap, excess: 1e-2 };

        let accepted =
            BestPoint::accept(Some(best), &band(1, 1, 0.001).with_nearest_above(), false);

        assert_eq!(accepted.map(|swap| swap.amount_in), Ok(U256::from(7)));
    }

    #[test]
    fn test_next_dx_small_ratio_on_wide_bracket() {
        let hi = U256::from(1u64) << 80;
        let dx = next_dx(U256::ZERO, hi, 1e-12, -1.0);
        let expected = 2f64.powi(80) * 1e-12;
        let dx_f = u256_to_f64(dx).expect("failed to convert dx to f64");
        assert!(
            ((dx_f - expected) / expected).abs() < 1e-9,
            "next_dx gave {dx_f}, expected about {expected}"
        );
    }

    #[test]
    fn test_swap_to_price_target_equal_to_spot() {
        let pool = v1_two_coin();
        let current = spot(&pool, 0, 1);

        let swap = solve(&pool, 0, 1, &current, 0.001).expect("equal target");

        assert_eq!(swap.amount_in, U256::ZERO);
        assert_eq!(swap.exchange.amount_out, U256::ZERO);
        assert_eq!(&swap.exchange.balances[..], pool.balances());
    }

    #[test]
    fn test_swap_to_price_with_empty_memo() {
        let pool = v1_two_coin();
        let current = spot(&pool, 0, 1);
        let target = scaled_target(&current, 0.999);
        let memo = PairMemo::default();
        let band = TargetBand::new(target.0, target.1, 0.001).unwrap();

        stable(&pool)
            .swap_to_price(0, 1, &band, &memo)
            .unwrap();

        assert_eq!(memo.spot(|| None), Some(current));
    }

    #[test]
    fn test_excess_just_above_target() {
        let band = band(1, 1, 0.0);
        let just_above = (
            U256::from(10u64).pow(U256::from(30)) + U256::ONE,
            U256::from(10u64).pow(U256::from(30)),
        );

        assert!((band.excess(&just_above) - 1e-30).abs() < 1e-40);
    }
}
