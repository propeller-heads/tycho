//! Swap-to-price for CryptoSwap pools, on the same price the generic numerical search uses: the
//! spot price of the pool after a balance-only swap update.

use alloy_primitives::U256;

use super::{
    check_coins, false_position, fraction_cmp, Bracket, CoinAmounts, Exchange, Fraction, PriceSwap,
    Priced, SwapToPriceError, TargetBand, MAX_BOUND_HALVINGS,
};
use crate::evm::protocol::curve::{
    math::Pool,
    quote_cache::{PairQuote, UpperProbe},
};

/// Returns the output of selling `dx` of coin `i` for coin `j`, and the pool balances after it.
/// CryptoSwap holds `D` and the price scale fixed, so only the two balances move.
pub(in crate::evm::protocol::curve) fn crypto_exchange(
    pool: &Pool,
    i: usize,
    j: usize,
    dx: U256,
) -> Option<Exchange> {
    let amount = pool.get_amount_out(i, j, dx)?;
    let mut balances = CoinAmounts::from_slice(pool.balances())?;
    balances[i] = balances[i].checked_add(dx)?;
    balances[j] = balances[j].saturating_sub(amount);
    Some(Exchange { amount, balances })
}

/// Returns the exchange for `dx` and the spot price of the pool after it.
fn priced_after(pool: &Pool, i: usize, j: usize, dx: U256) -> Option<Priced> {
    let exchange = crypto_exchange(pool, i, j, dx)?;
    let mut next = pool.clone();
    next.set_balance(i, exchange.balances[i])
        .ok()?;
    next.set_balance(j, exchange.balances[j])
        .ok()?;
    let price = next.spot_price(i, j)?;
    Some(Priced { price, exchange })
}

/// Probes the price after selling the balance of coin `i`, the soft limit of `get_limits`. The
/// input halves while the pool math fails there.
fn upper_probe(pool: &Pool, i: usize, j: usize) -> Option<UpperProbe> {
    let mut amount_in = pool.balances()[i];
    for _ in 0..MAX_BOUND_HALVINGS {
        if amount_in.is_zero() {
            return None;
        }
        if let Some(priced) = priced_after(pool, i, j, amount_in) {
            return Some(UpperProbe { amount_in, price: priced.price });
        }
        amount_in /= U256::from(2);
    }
    None
}

/// Returns the amount of coin `i` to sell so that the price of `i` in coin `j` lands in `band`,
/// or the nearest amount above the target when the search does not reach the band. A target
/// equal to spot returns zero. `quote` memoizes the pre-swap spot price and the upper probe.
///
/// # Errors
///
/// Returns [`SwapToPriceError::InvalidInput`] for equal or out-of-range coin indices,
/// [`SwapToPriceError::TargetAboveSpot`] when the target exceeds the spot price,
/// [`SwapToPriceError::TargetBelowLimit`] when the price after selling the whole balance of coin
/// `i` is still above the band, and [`SwapToPriceError::MathFailed`] when the pool math fails.
pub(in crate::evm::protocol::curve) fn swap_to_price_crypto(
    pool: &Pool,
    i: usize,
    j: usize,
    band: TargetBand,
    quote: &PairQuote,
) -> Result<PriceSwap, SwapToPriceError> {
    check_coins(pool.balances().len(), i, j)?;
    let band = band.with_nearest_above();
    let spot: Fraction = quote
        .spot(|| pool.spot_price(i, j))
        .ok_or(SwapToPriceError::MathFailed)?;
    match fraction_cmp(&spot, band.num, band.den) {
        std::cmp::Ordering::Less => return Err(SwapToPriceError::TargetAboveSpot),
        std::cmp::Ordering::Equal => {
            let balances = CoinAmounts::from_slice(pool.balances())
                .ok_or(SwapToPriceError::UnsupportedVariant)?;
            let exchange = Exchange { amount: U256::ZERO, balances };
            return Ok(PriceSwap { amount_in: U256::ZERO, exchange });
        }
        std::cmp::Ordering::Greater => {}
    }
    let upper = quote
        .upper_probe(|| upper_probe(pool, i, j))
        .ok_or(SwapToPriceError::MathFailed)?;
    let upper_excess = band.excess(&upper.price);
    if upper_excess > band.width() {
        return Err(SwapToPriceError::TargetBelowLimit);
    }
    let price_at = |amount_in| priced_after(pool, i, j, amount_in);
    if upper_excess >= 0.0 {
        let priced = price_at(upper.amount_in).ok_or(SwapToPriceError::MathFailed)?;
        return Ok(PriceSwap { amount_in: upper.amount_in, exchange: priced.exchange });
    }
    let bracket = Bracket::new(
        U256::ZERO,
        upper.amount_in,
        band.excess(&spot) - band.aim(),
        upper_excess - band.aim(),
    );
    false_position(price_at, &band, bracket)
}

