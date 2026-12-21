use alloy::primitives::{U256, U512};
use tycho_common::simulation::errors::SimulationError;

use crate::{
    evm::protocol::{
        safe_math::{
            div_mod_u256, safe_add_u256, safe_div_u256, safe_div_u512, safe_mul_u256,
            safe_sub_u256, sqrt_u512,
        },
        u256_num::u256_to_f64,
        utils::{
            solidity_math::{mul_div, mul_div_q96_rounding_up, mul_div_rounding_up},
            uniswap::{
                tick_math::{MAX_SQRT_RATIO, MIN_SQRT_RATIO},
                FEE_PIPS_DENOMINATOR,
            },
        },
    },
    utils::decimals_exponent,
};

/// One in a square-root price's fixed point (2^96).
pub const Q96: U256 = U256::from_limbs([0, 4294967296, 0, 0]);
const RESOLUTION: U256 = U256::from_limbs([96, 0, 0, 0]);
const U160_MAX: U256 = U256::from_limbs([u64::MAX, u64::MAX, 4294967295, 0]);

fn maybe_flip_ratios(a: U256, b: U256) -> (U256, U256) {
    if a > b {
        (b, a)
    } else {
        (a, b)
    }
}

fn div_rounding_up(a: U256, b: U256) -> Result<U256, SimulationError> {
    let (result, rest) = div_mod_u256(a, b)?;
    if rest > U256::from(0u64) {
        let res = safe_add_u256(result, U256::from(1u64))?;
        Ok(res)
    } else {
        Ok(result)
    }
}

pub fn get_amount0_delta(
    a: U256,
    b: U256,
    liquidity: u128,
    round_up: bool,
) -> Result<U256, SimulationError> {
    let (sqrt_ratio_a, sqrt_ratio_b) = maybe_flip_ratios(a, b);

    if sqrt_ratio_a == U256::ZERO {
        return Err(SimulationError::FatalError(
            "sqrt_ratio_a must be greater than zero".to_string(),
        ));
    }

    let numerator1 = U256::from(liquidity) << RESOLUTION;
    let numerator2 = sqrt_ratio_b - sqrt_ratio_a;

    if round_up {
        div_rounding_up(mul_div_rounding_up(numerator1, numerator2, sqrt_ratio_b)?, sqrt_ratio_a)
    } else {
        safe_div_u256(mul_div(numerator1, numerator2, sqrt_ratio_b)?, sqrt_ratio_a)
    }
}

pub fn get_amount1_delta(
    a: U256,
    b: U256,
    liquidity: u128,
    round_up: bool,
) -> Result<U256, SimulationError> {
    let (sqrt_ratio_a, sqrt_ratio_b) = maybe_flip_ratios(a, b);
    if round_up {
        mul_div_q96_rounding_up(U256::from(liquidity), sqrt_ratio_b - sqrt_ratio_a)
    } else {
        Ok(safe_mul_u256(U256::from(liquidity), safe_sub_u256(sqrt_ratio_b, sqrt_ratio_a)?)? >> 96)
    }
}

pub(super) fn get_next_sqrt_price_from_input(
    sqrt_price: U256,
    liquidity: u128,
    amount_in: U256,
    zero_for_one: bool,
) -> Result<U256, SimulationError> {
    if sqrt_price == U256::ZERO {
        return Err(SimulationError::FatalError("sqrt_price must be greater than zero".to_string()));
    }

    if zero_for_one {
        Ok(get_next_sqrt_price_from_amount0_rounding_up(sqrt_price, liquidity, amount_in, true)?)
    } else {
        Ok(get_next_sqrt_price_from_amount1_rounding_down(sqrt_price, liquidity, amount_in, true)?)
    }
}

pub(super) fn get_next_sqrt_price_from_output(
    sqrt_price: U256,
    liquidity: u128,
    amount_in: U256,
    zero_for_one: bool,
) -> Result<U256, SimulationError> {
    if sqrt_price == U256::ZERO {
        return Err(SimulationError::FatalError("sqrt_price must be greater than zero".to_string()));
    }
    if liquidity == 0 {
        return Err(SimulationError::FatalError("liquidity must be greater than zero".to_string()));
    }

    if zero_for_one {
        Ok(get_next_sqrt_price_from_amount1_rounding_down(sqrt_price, liquidity, amount_in, false)?)
    } else {
        Ok(get_next_sqrt_price_from_amount0_rounding_up(sqrt_price, liquidity, amount_in, false)?)
    }
}

fn get_next_sqrt_price_from_amount0_rounding_up(
    sqrt_price: U256,
    liquidity: u128,
    amount: U256,
    add: bool,
) -> Result<U256, SimulationError> {
    if amount == U256::from(0u64) {
        return Ok(sqrt_price);
    }
    let numerator1 = U256::from(liquidity) << RESOLUTION;

    // `amount != 0`, so `checked_mul` fails exactly when the Solidity divide-back check does.
    if add {
        if let Some(product) = amount.checked_mul(sqrt_price) {
            // No overflow case: liquidity * sqrtPX96 / (liquidity +- amount * sqrtPX96)
            let denominator = safe_add_u256(numerator1, product)?;
            if denominator >= numerator1 {
                return mul_div_rounding_up(numerator1, sqrt_price, denominator);
            }
        }
        // Overflow: liquidity / (liquidity / sqrtPX96 +- amount)
        div_rounding_up(numerator1, safe_add_u256(safe_div_u256(numerator1, sqrt_price)?, amount)?)
    } else {
        let Some(product) = amount
            .checked_mul(sqrt_price)
            .filter(|product| numerator1 > *product)
        else {
            return Err(SimulationError::FatalError(
                "sqrt_price_math: overflow in get_next_sqrt_price_from_amount0".to_string(),
            ));
        };
        let denominator = safe_sub_u256(numerator1, product)?;
        // No overflow case: liquidity * sqrtPX96 / (liquidity +- amount * sqrtPX96)
        mul_div_rounding_up(numerator1, sqrt_price, denominator)
    }
}

fn get_next_sqrt_price_from_amount1_rounding_down(
    sqrt_price: U256,
    liquidity: u128,
    amount: U256,
    add: bool,
) -> Result<U256, SimulationError> {
    if add {
        let quotient = if amount <= U160_MAX {
            safe_div_u256(amount << RESOLUTION, U256::from(liquidity))
        } else {
            mul_div(amount, Q96, U256::from(liquidity))
        };

        safe_add_u256(sqrt_price, quotient?)
    } else {
        let quotient = if amount <= U160_MAX {
            div_rounding_up(amount << RESOLUTION, U256::from(liquidity))?
        } else {
            mul_div_rounding_up(amount, Q96, U256::from(liquidity))?
        };

        if sqrt_price <= quotient {
            return Err(SimulationError::FatalError(
                "sqrt_price_math: sqrt_price underflow in get_next_sqrt_price_from_amount1"
                    .to_string(),
            ));
        }
        safe_sub_u256(sqrt_price, quotient)
    }
}

/// Converts a sqrt price in Q96 representation to its approximate f64 representation
///
/// # Panics
/// Will panic if the `x` is bigger than U160.
pub fn sqrt_price_q96_to_f64(
    x: U256,
    token_0_decimals: u32,
    token_1_decimals: u32,
) -> Result<f64, SimulationError> {
    if x >= U160_MAX {
        return Err(SimulationError::FatalError(format!(
            "sqrt_price_q96_to_f64: x value {x} exceeds U160 max"
        )));
    }
    let token_correction = 10f64.powi(decimals_exponent(token_0_decimals, token_1_decimals)?);

    let price = u256_to_f64(x)? / 2.0f64.powi(96);
    Ok(price.powi(2) * token_correction)
}

/// Computes `sqrt(price_0 / price_1) * 2^96`, rounded down.
///
/// The ratio is scaled by `2^192` in 512-bit arithmetic before the square root, so a ratio above
/// `2^64` does not overflow.
///
/// # Errors
///
/// `FatalError` when `price_1` is zero.
#[cfg(test)]
pub fn get_sqrt_price_q96(price_0: U256, price_1: U256) -> Result<U256, SimulationError> {
    sqrt_price_q96_u512(U512::from(price_0), U512::from(price_1))
}

/// Computes `sqrt(numerator / denominator) * 2^96`, rounded down. Uses 512 bits for
/// `numerator * 2^192 / denominator` before taking the square root, so `numerator` must be below
/// 2^320.
///
/// # Errors
///
/// `FatalError` when `denominator` is zero.
fn sqrt_price_q96_u512(numerator: U512, denominator: U512) -> Result<U256, SimulationError> {
    let root = sqrt_u512(safe_div_u512(numerator << 192, denominator)?);
    // The square root of a value below 2^512 is below 2^256.
    Ok(root.to::<U256>())
}

/// Returns `(price_0, price_1)` for a swap to the target price `target_num / target_den`
/// (`token_out / token_in`), after taking the fee of `fee_tier` pips from the sell price.
///
/// Multiplies the sell price by `1_000_000 - fee_tier` and the buy price by `1_000_000`, which
/// keeps the fee factor `(1_000_000 - fee_tier) / 1_000_000` exact. Both products fit 512 bits.
///
/// # Errors
///
/// `FatalError` when `fee_tier` is above 1_000_000 pips.
fn fee_adjusted_token_prices(
    zero_for_one: bool,
    target_num: U256,
    target_den: U256,
    fee_tier: U256,
) -> Result<(U512, U512), SimulationError> {
    let fee_precision = U256::from(FEE_PIPS_DENOMINATOR);
    let fee_complement = fee_precision
        .checked_sub(fee_tier)
        .ok_or_else(|| {
            SimulationError::FatalError(format!(
                "Fee of {fee_tier} pips exceeds the maximum of {fee_precision} pips"
            ))
        })?;
    // The swap price (`token_in / token_out`) is the reciprocal of the target price.
    let sell_price_after_fee = U512::from(target_den) * U512::from(fee_complement);
    let buy_price = U512::from(target_num) * U512::from(fee_precision);
    Ok(if zero_for_one {
        (sell_price_after_fee, buy_price)
    } else {
        (buy_price, sell_price_after_fee)
    })
}

/// Converts a raw U256 target price (`target_num / target_den` = `token_out / token_in`) to
/// `sqrt_price_x96` format with fee adjustment, returning `Ok(None)` if the target price is
/// already on the unreachable side of `current_sqrt_price` without computing a 512-bit square root.
///
/// A target of zero gives the extreme price limit in the swap's direction, and a target with a
/// zero denominator is unreachable.
///
/// # Errors
///
/// `FatalError` when `fee_tier` is above 1_000_000 pips, or is 1_000_000 pips on a zero-for-one
/// swap.
pub fn get_reachable_sqrt_price_limit_u256(
    zero_for_one: bool,
    current_sqrt_price: U256,
    target_num: U256,
    target_den: U256,
    fee_tier: U256,
) -> Result<Option<U256>, SimulationError> {
    if target_den.is_zero() {
        return Ok(None);
    }
    if target_num.is_zero() {
        let extreme_price_limit =
            if zero_for_one { MIN_SQRT_RATIO + U256::ONE } else { MAX_SQRT_RATIO - U256::ONE };
        return Ok(Some(extreme_price_limit));
    }
    let (price_0, price_1) =
        fee_adjusted_token_prices(zero_for_one, target_num, target_den, fee_tier)?;

    if price_0.is_zero() {
        return Err(SimulationError::FatalError("Division by zero".to_string()));
    }

    // Exact pre-sqrt reachability check using U512:
    //   sqrt_price_limit = floor(sqrt(floor(price_1 * 2^192 / price_0)))
    // - zero_for_one rejects when limit >= current_sqrt_price <=> price_1 * 2^192 >=
    //   current_sqrt_price^2 * price_0
    // - !zero_for_one rejects when limit <= current_sqrt_price <=> price_1 * 2^192 <
    //   (current_sqrt_price + 1)^2 * price_0
    // Both prices are below 2^276, so `price_1 * 2^192` is below 2^468.
    let lhs = price_1 << 192;
    let bound = if zero_for_one {
        U512::from(current_sqrt_price)
    } else {
        U512::from(current_sqrt_price) + U512::from(1u64)
    };
    let bound_sq = bound * bound;
    match bound_sq.checked_mul(price_0) {
        Some(rhs) => {
            if (zero_for_one && lhs >= rhs) || (!zero_for_one && lhs < rhs) {
                return Ok(None);
            }
        }
        None => {
            // rhs >= 2^512 > lhs, so limit < bound.
            // For !zero_for_one that means limit <= current_sqrt_price (unreachable).
            if !zero_for_one {
                return Ok(None);
            }
        }
    }

    sqrt_price_q96_u512(price_1, price_0).map(Some)
}

/// Converts a raw U256 target price (`target_num / target_den` = `token_out / token_in`) to
/// `sqrt_price_x96` format with fee adjustment, without `BigUint` conversions.
#[cfg(test)]
pub fn get_sqrt_price_limit_u256(
    zero_for_one: bool,
    target_num: U256,
    target_den: U256,
    fee_tier: U256,
) -> Result<U256, SimulationError> {
    let (price_0, price_1) =
        fee_adjusted_token_prices(zero_for_one, target_num, target_den, fee_tier)?;
    // For Uniswap V3, sqrt_price_x96 = sqrt(token1/token0) * 2^96
    sqrt_price_q96_u512(price_1, price_0)
}

#[cfg(test)]
mod tests {
    use std::str::FromStr;

    use approx::assert_ulps_eq;
    use rstest::rstest;

    use super::*;

    fn u256(s: &str) -> U256 {
        U256::from_str(s).unwrap()
    }

    #[test]
    fn test_maybe_flip() {
        let a = U256::from_str("646922711029656030980122427077").unwrap();
        let b = U256::from_str("78833030112140176575862854579").unwrap();
        let (a1, b1) = maybe_flip_ratios(a, b);

        assert_eq!(b, a1);
        assert_eq!(a, b1);
    }

    #[rstest]
    #[case(
        u256("646922711029656030980122427077"),
        u256("78833030112140176575862854579"),
        1000000000000u128,
        true,
        u256("882542983628")
    )]
    #[case(
        u256("646922711029656030980122427077"),
        u256("78833030112140176575862854579"),
        1000000000000u128,
        false,
        u256("882542983627")
    )]
    #[case(
        u256("79224201403219477170569942574"),
        u256("79394708140106462983274643745"),
        10000000u128,
        true,
        u256("21477")
    )]
    #[case(
        u256("79224201403219477170569942574"),
        u256("79394708140106462983274643745"),
        10000000u128,
        false,
        u256("21476")
    )]
    fn test_get_amount0_delta(
        #[case] a: U256,
        #[case] b: U256,
        #[case] liquidity: u128,
        #[case] round_up: bool,
        #[case] exp: U256,
    ) {
        let res = get_amount0_delta(a, b, liquidity, round_up).unwrap();
        assert_eq!(res, exp);
    }

    #[test]
    fn test_get_amount0_delta_matches_v4_core_rounding() {
        let sqrt_ratio_a = u256("10000000000");
        let sqrt_ratio_b = u256("10000000001");
        let liquidity = 79228162514348525941343550741u128;
        let rounded_down = u256("62771017347656406784604995046984784712");
        let rounded_up = u256("62771017347656406784604995046984784713");

        assert_eq!(
            get_amount0_delta(sqrt_ratio_a, sqrt_ratio_b, liquidity, false).unwrap(),
            rounded_down
        );
        assert_eq!(
            get_amount0_delta(sqrt_ratio_a, sqrt_ratio_b, liquidity, true).unwrap(),
            rounded_up
        );
        assert!(rounded_down < rounded_up);
        assert_eq!(
            get_amount0_delta(sqrt_ratio_b, sqrt_ratio_a, liquidity, false).unwrap(),
            rounded_down
        );
        assert_eq!(
            get_amount0_delta(sqrt_ratio_b, sqrt_ratio_a, liquidity, true).unwrap(),
            rounded_up
        );
        assert_eq!(
            get_amount0_delta(sqrt_ratio_a, sqrt_ratio_a, liquidity, false).unwrap(),
            U256::ZERO
        );
        assert_eq!(
            get_amount0_delta(sqrt_ratio_a, sqrt_ratio_a, liquidity, true).unwrap(),
            U256::ZERO
        );
    }

    #[rstest]
    #[case(
        u256("79224201403219477170569942574"),
        u256("79394708140106462983274643745"),
        10000000u128,
        true,
        u256("21521")
    )]
    #[case(
        u256("79224201403219477170569942574"),
        u256("79394708140106462983274643745"),
        10000000u128,
        false,
        u256("21520")
    )]
    #[case(
        u256("646922711029656030980122427077"),
        u256("78833030112140176575862854579"),
        1000000000000u128,
        true,
        u256("7170299838965")
    )]
    #[case(
        u256("646922711029656030980122427077"),
        u256("78833030112140176575862854579"),
        1000000000000u128,
        false,
        u256("7170299838964")
    )]
    fn test_get_amount1_delta(
        #[case] a: U256,
        #[case] b: U256,
        #[case] liquidity: u128,
        #[case] round_up: bool,
        #[case] exp: U256,
    ) {
        let res = get_amount1_delta(a, b, liquidity, round_up).unwrap();
        assert_eq!(res, exp);
    }

    #[rstest]
    #[case(
        u256("79224201403219477170569942574"),
        1000000000000u128,
        u256("1000000"),
        true,
        u256("79224122183058203155816882540")
    )]
    #[case(
        u256("79224201403219477170569942574"),
        1000000000000u128,
        u256("1000000"),
        false,
        u256("79224280631381991434907536117")
    )]
    fn test_get_next_sqrt_price_from_input(
        #[case] sqrt_price: U256,
        #[case] liquidity: u128,
        #[case] amount_in: U256,
        #[case] zero_for_one: bool,
        #[case] exp: U256,
    ) {
        let res =
            get_next_sqrt_price_from_input(sqrt_price, liquidity, amount_in, zero_for_one).unwrap();
        assert_eq!(res, exp);
    }

    #[rstest]
    #[case(
        u256("79224201403219477170569942574"),
        1000000000000u128,
        u256("1000000"),
        true,
        u256("79224122175056962906232349030")
    )]
    #[case(
        u256("79224201403219477170569942574"),
        1000000000000u128,
        u256("1000000"),
        false,
        u256("79224280623539183744873644932")
    )]
    fn test_get_next_sqrt_price_from_output(
        #[case] sqrt_price: U256,
        #[case] liquidity: u128,
        #[case] amount_in: U256,
        #[case] zero_for_one: bool,
        #[case] exp: U256,
    ) {
        let res = get_next_sqrt_price_from_output(sqrt_price, liquidity, amount_in, zero_for_one)
            .unwrap();
        assert_eq!(res, exp);
    }

    #[rstest]
    #[case::usdc_eth(u256("2209221051636112667296733914466103"), 6, 18, 0.0007775336231174711f64)]
    #[case::wbtc_eth(u256("29654479368916176338227069900580738"), 8, 18, 14.00946143160293f64)]
    #[case::wdoge_eth(u256("672045190479078414067608947"), 18, 18, 7.195115788867147e-5)]
    #[case::shib_usdc(u256("231479673319799999440"), 18, 6, 8.536238764169166e-6)]
    #[case::min_price(u256("4295128740"), 18, 18, 2.9389568087743114e-39f64)]
    #[case::max_price(
        u256("1461446703485210103287273052203988822378723970341"),
        18,
        18,
        3.402_567_868_363_881e38_f64
    )]
    fn test_q96_to_f64(
        #[case] sqrt_price: U256,
        #[case] t0d: u32,
        #[case] t1d: u32,
        #[case] exp: f64,
    ) {
        let res = sqrt_price_q96_to_f64(sqrt_price, t0d, t1d).expect("convert sqrt price");

        assert_ulps_eq!(res, exp, epsilon = f64::EPSILON);
    }

    #[test]
    fn test_get_amount0_delta_zero_sqrt_ratio_returns_error() {
        let result = get_amount0_delta(U256::ZERO, U256::from(1u64), 1_000_000, true);
        assert!(
            matches!(result, Err(SimulationError::FatalError(ref msg)) if msg.contains("sqrt_ratio_a")),
            "expected FatalError about sqrt_ratio_a, got {result:?}"
        );
    }

    #[test]
    fn test_get_next_sqrt_price_from_input_zero_price_returns_error() {
        let result =
            get_next_sqrt_price_from_input(U256::ZERO, 1_000_000, U256::from(100u64), true);
        assert!(matches!(result, Err(SimulationError::FatalError(_))));
    }

    #[test]
    fn test_get_next_sqrt_price_from_output_zero_price_returns_error() {
        let result =
            get_next_sqrt_price_from_output(U256::ZERO, 1_000_000, U256::from(100u64), true);
        assert!(matches!(result, Err(SimulationError::FatalError(_))));
    }

    #[test]
    fn test_get_next_sqrt_price_from_output_zero_liquidity_returns_error() {
        let result = get_next_sqrt_price_from_output(
            u256("79224201403219477170569942574"),
            0,
            U256::from(100u64),
            true,
        );
        assert!(matches!(result, Err(SimulationError::FatalError(_))));
    }

    #[test]
    fn test_get_next_sqrt_price_from_amount0_overflow_returns_error() {
        let result = get_next_sqrt_price_from_output(
            u256("79224201403219477170569942574"),
            1,
            U256::MAX / U256::from(2u64),
            false,
        );
        assert!(matches!(result, Err(SimulationError::FatalError(_))));
    }

    #[test]
    fn test_get_next_sqrt_price_from_amount1_underflow_returns_error() {
        let result = get_next_sqrt_price_from_output(
            U256::from(1u64),
            1,
            U256::from(10u64).pow(U256::from(30u64)),
            true,
        );
        assert!(matches!(result, Err(SimulationError::FatalError(_))));
    }

    #[test]
    fn test_reachable_sqrt_price_limit_at_boundaries() {
        let fee = U256::from(3000u64);
        let target_num = U256::from(2_500_000_000u64);
        let target_den = U256::from(1_000_000_000_000_000_000u128);

        for zero_for_one in [true, false] {
            let exact =
                get_sqrt_price_limit_u256(zero_for_one, target_num, target_den, fee).unwrap();
            for offset in [-2i64, -1, 0, 1, 2] {
                let current = if offset < 0 {
                    exact - U256::from(offset.unsigned_abs())
                } else {
                    exact + U256::from(offset.unsigned_abs())
                };
                let expected =
                    if (zero_for_one && exact >= current) || (!zero_for_one && exact <= current) {
                        None
                    } else {
                        Some(exact)
                    };
                let got = get_reachable_sqrt_price_limit_u256(
                    zero_for_one,
                    current,
                    target_num,
                    target_den,
                    fee,
                )
                .unwrap();
                assert_eq!(got, expected, "zfo={zero_for_one} offset={offset}");
            }
        }
    }

    #[rstest]
    #[case::reduced_fraction(101, 5100)]
    #[case::one_to_one(1, 1)]
    fn test_sqrt_price_limit_reduced_fraction(
        #[case] target_num: u64,
        #[case] target_den: u64,
        #[values(true, false)] zero_for_one: bool,
    ) {
        let fee = U256::from(3000u64);
        let scale = U256::from(10u64).pow(U256::from(18u64));
        let (num, den) = (U256::from(target_num), U256::from(target_den));
        let scaled =
            get_sqrt_price_limit_u256(zero_for_one, num * scale, den * scale, fee).unwrap();

        let reduced = get_sqrt_price_limit_u256(zero_for_one, num, den, fee).unwrap();

        assert_eq!(reduced, scaled);
    }

    #[test]
    fn test_reachable_sqrt_price_limit_reduced_fraction() {
        // 101/5100 with a 0.3% fee: sqrt(101 * 1e6 / (5100 * 997000)) * 2^96, rounded down.
        let limit = get_reachable_sqrt_price_limit_u256(
            true,
            Q96,
            U256::from(101u64),
            U256::from(5100u64),
            U256::from(3000u64),
        )
        .unwrap();

        assert_eq!(limit, Some(u256("11166256593183210214191171596")));
    }

    #[test]
    fn test_sqrt_price_q96_u512_ratio_above_two_pow_64() {
        // sqrt(2^255) * 2^96 = 2^223.5, rounded down.
        let expected = u256("19063561108769878656033240617946635072004849200892084525390959717509");

        let sqrt_price = sqrt_price_q96_u512(U512::from(1u64) << 255, U512::from(1u64)).unwrap();

        assert_eq!(sqrt_price, expected);
    }

    #[test]
    fn test_reachable_sqrt_price_limit_ratio_above_two_pow_64() {
        // Selling token 1 for token 0 without a fee gives the sqrt price limit
        // sqrt(target_den / target_num) * 2^96 = 2^50 * 2^96.
        let limit = get_reachable_sqrt_price_limit_u256(
            false,
            Q96,
            U256::from(1u64),
            U256::from(1u64) << 100,
            U256::ZERO,
        )
        .unwrap();

        assert_eq!(limit, Some(U256::from(1u64) << 146));
    }

    #[test]
    fn test_sqrt_price_limit_full_width_target() {
        // The numerator and denominator each use 256 bits, and their ratio is just below 1.
        let limit =
            get_sqrt_price_limit_u256(true, U256::MAX - U256::from(1u64), U256::MAX, U256::ZERO)
                .unwrap();

        assert_eq!(limit, Q96 - U256::from(1u64));
    }

    #[test]
    fn test_sqrt_price_limit_fee_above_one_hundred_percent() {
        let result = get_sqrt_price_limit_u256(
            true,
            U256::from(1u64),
            U256::from(1u64),
            U256::from(1_000_001u64),
        );

        assert!(matches!(result, Err(SimulationError::FatalError(_))), "{result:?}");
    }
}
