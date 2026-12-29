//! Swap-to-price for CryptoSwap pools. The price is the one the numerical search in
//! `query_pool_swap` uses: the spot price of the pool after a balance-only swap update.

use alloy_primitives::U256;

use super::{
    check_coins, false_position, fraction_cmp, Bracket, CoinAmounts, Exchange, Fraction,
    PricedExchange, SwapToPriceError, TargetBand, TargetPriceSwap, MAX_BOUND_HALVINGS,
};
use crate::evm::protocol::curve::{
    math::Pool,
    pool_memo::{PairMemo, UpperProbe},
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
    Some(Exchange { amount_out: amount, balances })
}

/// Whether a swap on the CryptoSwap pool can pay a fee.
pub(in crate::evm::protocol::curve) fn charges_fee(pool: &Pool) -> bool {
    pool.crypto_fees()
        .is_some_and(|(mid_fee, out_fee, _)| !mid_fee.is_zero() || !out_fee.is_zero())
}

/// Returns the exchange for `dx` and the spot price of the pool after it.
fn priced_after(pool: &Pool, i: usize, j: usize, dx: U256) -> Option<PricedExchange> {
    let exchange = crypto_exchange(pool, i, j, dx)?;
    let mut next = pool.clone();
    next.set_balance(i, exchange.balances[i])
        .ok()?;
    next.set_balance(j, exchange.balances[j])
        .ok()?;
    let price = next.spot_price(i, j)?;
    Some(PricedExchange { price, exchange })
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
/// equal to spot returns zero. `memo` memoizes the pre-swap spot price and the upper probe.
///
/// # Errors
///
/// Returns [`SwapToPriceError::InvalidInput`] for equal or out-of-range coin indices,
/// [`SwapToPriceError::TargetAboveSpot`] when the target exceeds the spot price,
/// [`SwapToPriceError::PostSwapPriceNotModelled`] for a target below spot in a pool with a fee,
/// [`SwapToPriceError::TargetBelowLimit`] when the price after selling the whole balance of coin
/// `i` is still above the band, and [`SwapToPriceError::MathFailed`] when the pool math fails.
pub(in crate::evm::protocol::curve) fn swap_to_price_crypto(
    pool: &Pool,
    i: usize,
    j: usize,
    band: TargetBand,
    memo: &PairMemo,
) -> Result<TargetPriceSwap, SwapToPriceError> {
    check_coins(pool.balances().len(), i, j)?;
    let band = band.with_nearest_above();
    let spot: Fraction = memo
        .spot(|| pool.spot_price(i, j))
        .ok_or(SwapToPriceError::MathFailed)?;
    match fraction_cmp(&spot, band.num, band.den) {
        std::cmp::Ordering::Less => return Err(SwapToPriceError::TargetAboveSpot),
        std::cmp::Ordering::Equal => {
            let balances = CoinAmounts::from_slice(pool.balances())
                .ok_or(SwapToPriceError::UnsupportedVariant)?;
            let exchange = Exchange { amount_out: U256::ZERO, balances };
            return Ok(TargetPriceSwap { amount_in: U256::ZERO, exchange });
        }
        std::cmp::Ordering::Greater => {}
    }
    if charges_fee(pool) {
        return Err(SwapToPriceError::PostSwapPriceNotModelled);
    }
    let upper = memo
        .upper_probe(|| upper_probe(pool, i, j))
        .ok_or(SwapToPriceError::MathFailed)?;
    let upper_excess = band.excess(&upper.price);
    if upper_excess > band.width() {
        return Err(SwapToPriceError::TargetBelowLimit);
    }
    let price_at = |amount_in| priced_after(pool, i, j, amount_in);
    if upper_excess >= 0.0 {
        let priced = price_at(upper.amount_in).ok_or(SwapToPriceError::MathFailed)?;
        return Ok(TargetPriceSwap { amount_in: upper.amount_in, exchange: priced.exchange });
    }
    let bracket = Bracket::new(
        U256::ZERO,
        upper.amount_in,
        band.excess(&spot) - band.aim_excess(),
        upper_excess - band.aim_excess(),
    );
    false_position(price_at, &band, bracket)
}

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::*;

    const WAD: u128 = 1_000_000_000_000_000_000;
    const MAINNET_MID_FEE: u64 = 3_000_000;
    const MAINNET_OUT_FEE: u64 = 30_000_000;

    fn wad(whole: u64) -> U256 {
        U256::from(whole) * U256::from(WAD)
    }

    /// A two-coin pool at its price scale of 2, so `D` is the sum of the normalized balances.
    fn two_crypto(variant: &str, fee: Option<u64>) -> Pool {
        let (mid_fee, out_fee) = match fee {
            Some(fee) => (U256::from(fee), U256::from(fee)),
            None => (U256::from(MAINNET_MID_FEE), U256::from(MAINNET_OUT_FEE)),
        };
        let balances = [wad(5_000_000), wad(2_500_000)];
        let precisions = [U256::from(1u64), U256::from(1u64)];
        let price_scale = wad(2);
        let d = wad(10_000_000);
        let fee_gamma = U256::from(230_000_000_000_000u64);
        let gamma = U256::from(11_809_167_828_997u64);
        let ann = U256::from(540_000u64) * U256::from(10_000u64);
        match variant {
            "v1" => Pool::TwoCryptoV1 {
                balances,
                precisions,
                price_scale,
                d,
                ann,
                gamma,
                mid_fee,
                out_fee,
                fee_gamma,
                eth_variant: true,
            },
            "ng" => Pool::TwoCryptoNG {
                balances,
                precisions,
                price_scale,
                d,
                ann,
                gamma,
                mid_fee,
                out_fee,
                fee_gamma,
            },
            _ => Pool::TwoCryptoStable {
                balances,
                precisions,
                price_scale,
                d,
                ann: U256::from(25_000u64),
                mid_fee,
                out_fee,
                fee_gamma,
            },
        }
    }

    /// A three-coin pool at its price scales of 2 and 4.
    fn tri_crypto(variant: &str, fee: Option<u64>) -> Pool {
        let (mid_fee, out_fee) = match fee {
            Some(fee) => (U256::from(fee), U256::from(fee)),
            None => (U256::from(MAINNET_MID_FEE), U256::from(MAINNET_OUT_FEE)),
        };
        let balances = [wad(5_000_000), wad(2_500_000), wad(1_250_000)];
        let precisions = [U256::from(1u64); 3];
        let price_scale = [wad(2), wad(4)];
        let d = wad(15_000_000);
        let ann = U256::from(1_707_629u64);
        let gamma = U256::from(11_809_167_828_997u64);
        let fee_gamma = U256::from(500_000_000_000_000u64);
        if variant == "v1" {
            Pool::TriCryptoV1 {
                balances,
                precisions,
                price_scale,
                d,
                ann,
                gamma,
                mid_fee,
                out_fee,
                fee_gamma,
            }
        } else {
            Pool::TriCryptoNG {
                balances,
                precisions,
                price_scale,
                d,
                ann,
                gamma,
                mid_fee,
                out_fee,
                fee_gamma,
            }
        }
    }

    fn target(pool: &Pool, multiplier: f64) -> Fraction {
        let spot = pool
            .spot_price(0, 1)
            .expect("spot price");
        #[expect(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "test multipliers are small and positive"
        )]
        let ppb = U256::from((multiplier * 1e9) as u64);
        (spot.0 * ppb, spot.1 * U256::from(1_000_000_000u64))
    }

    fn solve(pool: &Pool, target: Fraction) -> Result<TargetPriceSwap, SwapToPriceError> {
        let band = TargetBand::new(target.0, target.1, 1e-9)?;
        swap_to_price_crypto(pool, 0, 1, band, &PairMemo::default())
    }

    #[rstest]
    #[case::two_crypto_v1(two_crypto("v1", Some(0)))]
    #[case::two_crypto_ng(two_crypto("ng", Some(0)))]
    #[case::two_crypto_stable(two_crypto("stable", Some(0)))]
    #[case::tri_crypto_v1(tri_crypto("v1", Some(0)))]
    #[case::tri_crypto_ng(tri_crypto("ng", Some(0)))]
    fn test_swap_to_price_crypto_zero_fee(
        #[case] pool: Pool,
        #[values(0.9999, 0.999, 0.95)] multiplier: f64,
    ) {
        let target = target(&pool, multiplier);

        let swap = solve(&pool, target).expect("a zero-fee pool reaches the target");

        let mut post = pool.clone();
        for (index, balance) in swap
            .exchange
            .balances
            .iter()
            .enumerate()
        {
            post.set_balance(index, *balance)
                .unwrap();
        }
        let post_price = post.spot_price(0, 1).unwrap();
        assert_ne!(fraction_cmp(&post_price, target.0, target.1), std::cmp::Ordering::Less);
        assert_eq!(Some(swap.exchange.amount_out), pool.get_amount_out(0, 1, swap.amount_in));
    }

    #[rstest]
    #[case::two_crypto_v1(two_crypto("v1", Some(0)))]
    #[case::two_crypto_ng(two_crypto("ng", Some(0)))]
    #[case::two_crypto_stable(two_crypto("stable", Some(0)))]
    #[case::tri_crypto_v1(tri_crypto("v1", Some(0)))]
    #[case::tri_crypto_ng(tri_crypto("ng", Some(0)))]
    #[case::pool_with_fee(two_crypto("ng", None))]
    fn test_swap_to_price_crypto_target_above_spot(#[case] pool: Pool) {
        let result = solve(&pool, target(&pool, 1.001));

        assert_eq!(result, Err(SwapToPriceError::TargetAboveSpot));
    }

    #[rstest]
    #[case::two_crypto_v1(two_crypto("v1", None))]
    #[case::two_crypto_ng(two_crypto("ng", None))]
    #[case::two_crypto_stable(two_crypto("stable", None))]
    #[case::tri_crypto_v1(tri_crypto("v1", None))]
    #[case::tri_crypto_ng(tri_crypto("ng", None))]
    fn test_swap_to_price_crypto_refuses_pool_with_fee(#[case] pool: Pool) {
        let result = solve(&pool, target(&pool, 0.999));

        assert_eq!(result, Err(SwapToPriceError::PostSwapPriceNotModelled));
    }

    #[rstest]
    #[case::only_mid_fee(MAINNET_MID_FEE, 0)]
    #[case::only_out_fee(0, MAINNET_OUT_FEE)]
    fn test_swap_to_price_crypto_refuses_pool_with_one_fee(#[case] mid: u64, #[case] out: u64) {
        let mut pool = two_crypto("ng", Some(0));
        let Pool::TwoCryptoNG { mid_fee, out_fee, .. } = &mut pool else {
            panic!("two_crypto(\"ng\") builds a TwoCryptoNG pool");
        };
        (*mid_fee, *out_fee) = (U256::from(mid), U256::from(out));

        let result = solve(&pool, target(&pool, 0.999));

        assert_eq!(result, Err(SwapToPriceError::PostSwapPriceNotModelled));
    }

    #[test]
    fn test_swap_to_price_crypto_target_below_limit() {
        let pool = two_crypto("ng", Some(0));

        let result = solve(&pool, target(&pool, 0.01));

        assert_eq!(result, Err(SwapToPriceError::TargetBelowLimit));
    }

    #[test]
    fn test_swap_to_price_crypto_target_at_the_whole_balance_price() {
        let pool = two_crypto("ng", Some(0));
        let probe = upper_probe(&pool, 0, 1).expect("upper probe");

        let swap = solve(&pool, probe.price).expect("the whole balance reaches the target");

        assert_eq!(swap.amount_in, pool.balances()[0]);
    }

    #[rstest]
    #[case::zero_fee(two_crypto("ng", Some(0)))]
    #[case::pool_with_fee(two_crypto("ng", None))]
    fn test_swap_to_price_crypto_target_equal_to_spot(#[case] pool: Pool) {
        let spot = pool.spot_price(0, 1).unwrap();

        let swap = solve(&pool, spot).expect("equal target");

        assert_eq!(swap.amount_in, U256::ZERO);
        assert_eq!(swap.exchange.amount_out, U256::ZERO);
    }

    #[test]
    fn test_swap_to_price_crypto_invalid_coins() {
        let pool = two_crypto("ng", Some(0));
        let band = TargetBand::new(U256::from(1), U256::from(2), 1e-9).unwrap();

        let result = swap_to_price_crypto(&pool, 0, 0, band, &PairMemo::default());

        assert!(matches!(result, Err(SwapToPriceError::InvalidInput(_))));
    }

    #[test]
    fn test_swap_to_price_crypto_memoizes_the_upper_probe() {
        let pool = two_crypto("ng", Some(0));
        let memo = PairMemo::default();
        let target = target(&pool, 0.999);
        let band = TargetBand::new(target.0, target.1, 1e-9).unwrap();

        swap_to_price_crypto(&pool, 0, 1, band, &memo).expect("a zero-fee pool reaches the target");

        let probe = memo
            .upper_probe(|| None)
            .expect("probe was memoized");
        assert_eq!(probe.amount_in, pool.balances()[0]);
    }
}
