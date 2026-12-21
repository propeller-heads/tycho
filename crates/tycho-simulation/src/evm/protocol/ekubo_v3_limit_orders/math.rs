//! The level prices of the LimitOrders contract and its rounding (`math/levels.sol`).
use alloy::primitives::{U256, U512};
use ekubo_sdk::{chain::evm::Evm, math::tick::to_sqrt_ratio};
use ruint::UintTryFrom;
use tycho_common::simulation::errors::SimulationError;

use crate::evm::protocol::safe_math::{safe_add_u256, safe_div_u512, safe_mul_u512};

/// `LEVEL_TICK_SPACING`: a level is this many ticks, so adjacent levels are a basis point apart.
const LEVEL_TICK_SPACING: i32 = 100;
/// `MIN_LEVEL` and `MAX_LEVEL`: a take reverts on a window that names a level outside them.
pub(super) const MIN_LEVEL: i32 = -887228;
pub(super) const MAX_LEVEL: i32 = 887228;
/// `LimitOrdersStorageLayout.LEVEL_INDEX_OFFSET`: bitmap word `(level + this) >> 8` holds a
/// level's bit.
pub(super) const LEVEL_INDEX_OFFSET: i32 = 0x800000;
/// The largest size of a cohort (`MAX_SIZE`), a `uint112`.
pub(super) const MAX_SIZE: U256 = U256::from_limbs([u64::MAX, (1 << 48) - 1, 0, 0]);

/// A component and its gas estimate cover a single bitmap word. The first
/// and last words are clipped to the range of levels the contract accepts.
pub(super) fn validate_band(min: i32, max: i32) -> Result<(), String> {
    if min < MIN_LEVEL || max > MAX_LEVEL || min > max {
        return Err(format!(
            "the levels {min} to {max} are not a window within {MIN_LEVEL} to {MAX_LEVEL}"
        ));
    }
    if (min + LEVEL_INDEX_OFFSET) >> 8 != (max + LEVEL_INDEX_OFFSET) >> 8 {
        return Err(format!("levels {min} to {max} span more than one bitmap word"));
    }
    Ok(())
}

fn narrow(value: U512) -> Result<U256, SimulationError> {
    U256::uint_try_from(value)
        .map_err(|e| SimulationError::FatalError(format!("{value} does not fit uint256: {e}")))
}

/// `levelToPriceX128`: the price `1.000001^(100 * level)` of token0 in token1 as a Q128.128
/// number, rounded down. It is the square of the level's tick's sqrt ratio, a 64.128 number at
/// the precision of the contract's 96-bit `SqrtRatio`.
pub(super) fn level_to_price_x128(level: i32) -> Result<U256, SimulationError> {
    let sqrt_ratio = level
        .checked_mul(LEVEL_TICK_SPACING)
        .and_then(to_sqrt_ratio::<Evm>)
        .map(U512::from)
        .ok_or_else(|| SimulationError::FatalError(format!("level {level} has no price")))?;
    narrow(safe_mul_u512(sqrt_ratio, sqrt_ratio)? >> 128_usize)
}

/// `mulPriceX128Up`: `ceil(amount * priceX128 / 2^128)`, what `amount` of the makers' sell token
/// costs a taker.
pub(super) fn mul_price_x128_up(amount: U256, price_x128: U256) -> Result<U256, SimulationError> {
    let product = safe_mul_u512(U512::from(amount), U512::from(price_x128))?;
    let has_remainder = !(product << 384_usize).is_zero();
    safe_add_u256(narrow(product >> 128_usize)?, U256::from(has_remainder))
}

/// `divPriceX128Down`: `floor(amount * 2^128 / priceX128)`, the most of the makers' sell token
/// that `amount` pays for. Zero for a zero price, as the EVM divides, which no level has.
pub(super) fn div_price_x128_down(amount: U256, price_x128: U256) -> Result<U256, SimulationError> {
    if price_x128.is_zero() {
        return Ok(U256::ZERO);
    }
    narrow(safe_div_u512(U512::from(amount) << 128_usize, U512::from(price_x128))?)
}

/// What one unit of the makers' sell token costs, `mulPriceX128Up(1, priceX128)`: the contract
/// ends an exact-input take once what is left of the input is below it
/// (`(priceX128 >> 128) + (priceX128 << 128 == 0 ? 0 : 1)`).
pub(super) fn min_cost_for_one(price_x128: U256) -> Result<U256, SimulationError> {
    let has_remainder = !(price_x128 << 128_usize).is_zero();
    safe_add_u256(price_x128 >> 128_usize, U256::from(has_remainder))
}

#[cfg(test)]
mod tests {
    use std::str::FromStr;

    use rstest::rstest;

    use super::*;

    fn u256(value: &str) -> U256 {
        U256::from_str(value).unwrap()
    }

    #[test]
    fn test_level_zero_is_a_price_of_one() {
        assert_eq!(level_to_price_x128(0).unwrap(), U256::from(1u8) << 128);
    }

    #[test]
    fn test_prices_rise_with_the_level_and_end_at_the_valid_range() {
        let prices: Vec<U256> = [MIN_LEVEL, -204355, -1, 0, 1, 204355, MAX_LEVEL]
            .into_iter()
            .map(|level| level_to_price_x128(level).unwrap())
            .collect();
        assert!(prices
            .windows(2)
            .all(|pair| pair[0] < pair[1]));
        assert!(!prices[0].is_zero());
        // One level is a basis point: 1.000001^100 = 1.0001000049...
        let one = U256::from(1u8) << 128;
        let level_one = prices[4];
        assert!(level_one > one + one / U256::from(10_000u32));
        assert!(level_one < one + one / U256::from(9_999u32));
        // A tick past the contract's range has no sqrt ratio.
        assert!(level_to_price_x128(MAX_LEVEL + 1).is_err());
        assert!(level_to_price_x128(MIN_LEVEL - 1).is_err());
        assert!(level_to_price_x128(i32::MAX).is_err());
    }

    /// The contract's rounding on small numbers, with a price of 1.5 and one of exactly 2.
    #[rstest]
    #[case::one_and_a_half(3, 3, 5, 2, 2)]
    #[case::exact(4, 3, 6, 1, 2)]
    fn test_rounding_is_against_the_taker(
        #[case] halves: u8,
        #[case] amount: u8,
        #[case] cost: u8,
        #[case] bought_with_amount: u8,
        #[case] one_costs: u8,
    ) {
        let price = U256::from(halves) << 127;
        let amount = U256::from(amount);
        assert_eq!(mul_price_x128_up(amount, price).unwrap(), U256::from(cost));
        assert_eq!(div_price_x128_down(amount, price).unwrap(), U256::from(bought_with_amount));
        assert_eq!(min_cost_for_one(price).unwrap(), U256::from(one_costs));
    }

    #[test]
    fn test_the_largest_take_amount_and_size_do_not_overflow() {
        let price = level_to_price_x128(MAX_LEVEL).unwrap();
        assert!(mul_price_x128_up(MAX_SIZE, price).is_ok());
        let largest_amount = U256::from(i128::MAX as u128);
        assert!(div_price_x128_down(largest_amount, U256::from(1u8)).is_ok());
        assert_eq!(div_price_x128_down(largest_amount, U256::ZERO).unwrap(), U256::ZERO);
        assert_eq!(MAX_SIZE, u256("5192296858534827628530496329220095"));
    }
}
