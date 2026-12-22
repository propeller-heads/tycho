//! Algebra Integral 1.2 swap-step math (`PriceMovementMath` and `TokenDeltaMath`), ported line
//! by line.
//!
//! The shared `utils::uniswap` port deviates from both Algebra and Uniswap V3's own libraries in
//! three places that change results by a few wei: exact output decides the target is reached with
//! `>` instead of `>=`, the rounded-down token0 delta is not a floor `mulDiv`, and an overflowing
//! product errors where the contracts fall back to a second formula. This port matches the
//! contracts. `AlgebraIntegralState` only ever swaps exact input; the exact-output branches stay so
//! the port stays whole, and tests pin them to values worked from the contracts.
use alloy::primitives::{I256, U256};
use tycho_common::simulation::errors::SimulationError;

use crate::evm::protocol::utils::{
    solidity_math::{mul_div, mul_div_rounding_up},
    uniswap::FEE_PIPS_DENOMINATOR,
};

/// Fee denominator: fees are expressed in hundredths of a bip (1e-6), as in Uniswap V3.
pub(super) const FEE_DENOMINATOR: u32 = FEE_PIPS_DENOMINATOR;
const RESOLUTION: usize = 96;
/// 2^96.
const Q96: U256 = U256::from_limbs([0, 1 << (RESOLUTION - 64), 0, 0]);
/// 2^160 - 1.
const MAX_U160: U256 = U256::from_limbs([u64::MAX, u64::MAX, u32::MAX as u64, 0]);

fn revert(reason: &str) -> SimulationError {
    SimulationError::RecoverableError(format!("Algebra math revert: {reason}"))
}

fn div_rounding_up(x: U256, y: U256) -> Result<U256, SimulationError> {
    if y.is_zero() {
        return Err(revert("division by zero"));
    }
    Ok(x.div_ceil(y))
}

fn to_u160(value: U256) -> Result<U256, SimulationError> {
    if value > MAX_U160 {
        return Err(revert("uint160 overflow"));
    }
    Ok(value)
}

/// Amount of token0 between two sqrt prices (`TokenDeltaMath.getToken0Delta`).
///
/// Errors when `price_lower` is zero or above `price_upper`.
pub(super) fn get_token0_delta(
    price_lower: U256,
    price_upper: U256,
    liquidity: u128,
    round_up: bool,
) -> Result<U256, SimulationError> {
    let price_delta = price_upper.wrapping_sub(price_lower);
    if price_delta >= price_upper {
        return Err(revert("token0 delta: invalid price range"));
    }
    let liquidity_shifted = U256::from(liquidity) << RESOLUTION;

    if round_up {
        div_rounding_up(
            mul_div_rounding_up(price_delta, liquidity_shifted, price_upper)?,
            price_lower,
        )
    } else {
        Ok(mul_div(price_delta, liquidity_shifted, price_upper)? / price_lower)
    }
}

/// Amount of token1 between two sqrt prices (`TokenDeltaMath.getToken1Delta`).
///
/// Errors when `price_upper` is below `price_lower`.
pub(super) fn get_token1_delta(
    price_lower: U256,
    price_upper: U256,
    liquidity: u128,
    round_up: bool,
) -> Result<U256, SimulationError> {
    if price_upper < price_lower {
        return Err(revert("token1 delta: invalid price range"));
    }
    let price_delta = price_upper - price_lower;
    if round_up {
        mul_div_rounding_up(price_delta, U256::from(liquidity), Q96)
    } else {
        mul_div(price_delta, U256::from(liquidity), Q96)
    }
}

/// Sqrt price after adding `amount` of input or removing `amount` of output
/// (`PriceMovementMath.getNewPrice`).
fn get_new_price(
    price: U256,
    liquidity: u128,
    amount: U256,
    zero_to_one: bool,
    from_input: bool,
) -> Result<U256, SimulationError> {
    if price.is_zero() || liquidity == 0 {
        return Err(revert("new price: zero price or liquidity"));
    }
    if amount.is_zero() {
        return Ok(price);
    }

    if zero_to_one == from_input {
        let liquidity_shifted = U256::from(liquidity) << RESOLUTION;
        if from_input {
            if let Some(product) = amount.checked_mul(price) {
                if let Some(denominator) = liquidity_shifted.checked_add(product) {
                    return mul_div_rounding_up(liquidity_shifted, price, denominator);
                }
            }
            let denominator = (liquidity_shifted / price)
                .checked_add(amount)
                .ok_or_else(|| revert("new price: denominator overflow"))?;
            // Solidity casts with `uint160(...)`; the quotient is below `price`, so it always fits.
            div_rounding_up(liquidity_shifted, denominator)
        } else {
            let product = amount
                .checked_mul(price)
                .ok_or_else(|| revert("new price: product overflow"))?;
            if liquidity_shifted <= product {
                return Err(revert("new price: denominator underflow"));
            }
            to_u160(mul_div_rounding_up(liquidity_shifted, price, liquidity_shifted - product)?)
        }
    } else if from_input {
        let quotient = if amount <= MAX_U160 {
            (amount << RESOLUTION) / U256::from(liquidity)
        } else {
            mul_div(amount, Q96, U256::from(liquidity))?
        };
        to_u160(
            price
                .checked_add(quotient)
                .ok_or_else(|| revert("new price: price overflow"))?,
        )
    } else {
        let quotient = if amount <= MAX_U160 {
            div_rounding_up(amount << RESOLUTION, U256::from(liquidity))?
        } else {
            mul_div_rounding_up(amount, Q96, U256::from(liquidity))?
        };
        if price <= quotient {
            return Err(revert("new price: price underflow"));
        }
        Ok(price - quotient)
    }
}

fn input_token_delta(
    zero_to_one: bool,
    to: U256,
    from: U256,
    liquidity: u128,
) -> Result<U256, SimulationError> {
    if zero_to_one {
        get_token0_delta(to, from, liquidity, true)
    } else {
        get_token1_delta(from, to, liquidity, true)
    }
}

fn output_token_delta(
    zero_to_one: bool,
    to: U256,
    from: U256,
    liquidity: u128,
) -> Result<U256, SimulationError> {
    if zero_to_one {
        get_token1_delta(to, from, liquidity, false)
    } else {
        get_token0_delta(from, to, liquidity, false)
    }
}

/// Result of one swap step.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct PriceMovement {
    /// Sqrt price reached by the step.
    pub(super) result_price: U256,
    /// Input consumed, excluding the fee.
    pub(super) input: U256,
    /// Output produced.
    pub(super) output: U256,
    /// Fee charged on the input.
    pub(super) fee_amount: U256,
}

/// Moves the price from `current_price` towards `target_price` with at most `amount_available`
/// (positive: exact input, negative: exact output), charging `fee` in hundredths of a bip
/// (`PriceMovementMath.movePriceTowardsTarget`).
pub(super) fn move_price_towards_target(
    zero_to_one: bool,
    current_price: U256,
    target_price: U256,
    liquidity: u128,
    amount_available: I256,
    fee: u32,
) -> Result<PriceMovement, SimulationError> {
    let Some(fee_complement) = FEE_DENOMINATOR
        .checked_sub(fee)
        .filter(|complement| *complement > 0)
    else {
        return Err(SimulationError::RecoverableError(format!(
            "swap fee {fee} is not below 100%; the pool would revert"
        )));
    };
    let fee_u256 = U256::from(fee);
    let fee_complement = U256::from(fee_complement);

    if !amount_available.is_negative() {
        let amount_available = amount_available.into_raw();
        let amount_after_fee =
            mul_div(amount_available, fee_complement, U256::from(FEE_DENOMINATOR))?;
        let mut input = input_token_delta(zero_to_one, target_price, current_price, liquidity)?;
        let result_price;
        let fee_amount;
        if amount_after_fee >= input {
            result_price = target_price;
            fee_amount = mul_div_rounding_up(input, fee_u256, fee_complement)?;
        } else {
            result_price =
                get_new_price(current_price, liquidity, amount_after_fee, zero_to_one, true)?;
            if result_price == target_price {
                return Err(revert("price movement: target reached with partial input"));
            }
            input = input_token_delta(zero_to_one, result_price, current_price, liquidity)?;
            // The target was not reached, so the rest of the available input is the fee.
            fee_amount = amount_available - input;
        }
        let output = output_token_delta(zero_to_one, result_price, current_price, liquidity)?;
        return Ok(PriceMovement { result_price, input, output, fee_amount });
    }

    if amount_available == I256::MIN {
        return Err(revert("price movement: invalid amount required"));
    }
    let amount_requested = amount_available.unsigned_abs();
    let mut output = output_token_delta(zero_to_one, target_price, current_price, liquidity)?;
    let result_price = if amount_requested >= output {
        target_price
    } else {
        let price = get_new_price(current_price, liquidity, amount_requested, zero_to_one, false)?;
        if target_price != price {
            output = output_token_delta(zero_to_one, price, current_price, liquidity)?;
        }
        output = output.min(amount_requested);
        price
    };
    let input = input_token_delta(zero_to_one, result_price, current_price, liquidity)?;
    let fee_amount = mul_div_rounding_up(input, fee_u256, fee_complement)?;
    Ok(PriceMovement { result_price, input, output, fee_amount })
}

/// Converts a step amount to `I256`, erroring like Solidity's `SafeCast.toInt256`.
pub(super) fn amount_to_i256(value: U256) -> Result<I256, SimulationError> {
    I256::try_from(value).map_err(|error| {
        SimulationError::RecoverableError(format!("Algebra math revert: int256 overflow: {error}"))
    })
}

#[cfg(test)]
mod tests {
    use std::str::FromStr;

    use rstest::rstest;

    use super::*;
    use crate::evm::protocol::u256_num::u256_to_biguint;

    // sqrt(1) in Q64.96
    fn price_one() -> U256 {
        Q96
    }

    #[test]
    fn token_deltas_round_in_the_pools_favor() {
        let lower = price_one();
        let upper = U256::from_str("87150978765690771352898345369").unwrap(); // ~sqrt(1.21)
        let liquidity = 1_000_000_000_000_000_000u128;

        let token0_up = get_token0_delta(lower, upper, liquidity, true).unwrap();
        let token0_down = get_token0_delta(lower, upper, liquidity, false).unwrap();
        let token1_up = get_token1_delta(lower, upper, liquidity, true).unwrap();
        let token1_down = get_token1_delta(lower, upper, liquidity, false).unwrap();

        assert!(token0_up > token0_down && token0_up - token0_down <= U256::ONE);
        assert!(token1_up > token1_down && token1_up - token1_down <= U256::ONE);
    }

    #[test]
    fn token0_delta_rejects_zero_lower_price() {
        assert!(get_token0_delta(U256::ZERO, price_one(), 1, true).is_err());
    }

    #[test]
    fn exact_input_reaching_target_charges_fee_on_input() {
        let current = price_one();
        let target = current - (current >> 10);
        let step = move_price_towards_target(
            true,
            current,
            target,
            1_000_000_000_000_000_000u128,
            I256::try_from(10u128.pow(30)).unwrap(),
            3_000,
        )
        .unwrap();

        assert_eq!(step.result_price, target);
        // The fee on an input that is 99.7% of what the trader pays, rounded up.
        let input = u256_to_biguint(step.input);
        let expected_fee = (input * 3_000u32 + 996_999u32) / 997_000u32;
        assert_eq!(u256_to_biguint(step.fee_amount), expected_fee);
    }

    #[test]
    fn exact_input_partial_step_keeps_the_remainder_as_fee() {
        let current = price_one();
        let target = current >> 1;
        let amount = U256::from(1_000_000u64);
        let step = move_price_towards_target(
            true,
            current,
            target,
            1_000_000_000_000_000_000u128,
            I256::from_raw(amount),
            3_000,
        )
        .unwrap();

        assert!(step.result_price < current && step.result_price > target);
        assert_eq!(step.input + step.fee_amount, amount);
    }

    #[test]
    fn exact_output_equal_to_step_output_reaches_the_target() {
        // Algebra treats `amount == output` as reaching the target, as Uniswap V3 does; the
        // shared `utils::uniswap` port uses `>`.
        let current = price_one();
        let target = current - (current >> 20);
        let liquidity = 1_000_000_000_000_000_000u128;
        let output_to_target = output_token_delta(true, target, current, liquidity).unwrap();

        let step = move_price_towards_target(
            true,
            current,
            target,
            liquidity,
            -I256::from_raw(output_to_target),
            500,
        )
        .unwrap();

        assert_eq!(step.result_price, target);
        assert_eq!(step.output, output_to_target);
    }

    // The expected values below are worked from `PriceMovementMath` and `TokenDeltaMath` of
    // Algebra Integral 1.2 in exact integer arithmetic, outside this port.

    #[rstest]
    #[case::zero_to_one(
        true,
        price_one() >> 1,
        U256::from_str("79228162514185109431029685998").unwrap()
    )]
    #[case::one_to_zero(
        false,
        price_one() << 1,
        U256::from_str("79228162514343565756058293902").unwrap()
    )]
    fn exact_output_partial_step_pays_exactly_the_request(
        #[case] zero_to_one: bool,
        #[case] target: U256,
        #[case] result_price: U256,
    ) {
        let step = move_price_towards_target(
            zero_to_one,
            price_one(),
            target,
            1_000_000_000_000_000_000u128,
            I256::try_from(-1_000_000i64).unwrap(),
            3_000,
        )
        .unwrap();

        assert_eq!(
            step,
            PriceMovement {
                result_price,
                input: U256::from(1_000_001u64),
                output: U256::from(1_000_000u64),
                fee_amount: U256::from(3_010u64),
            }
        );
    }

    /// Above 2^96 liquidity the smallest price move is worth more than one unit of output, so
    /// the step would pay 4294967295 for a request of 1; the contract caps it at the request.
    #[test]
    fn exact_output_step_never_pays_more_than_the_request() {
        let step = move_price_towards_target(
            true,
            price_one(),
            price_one() >> 1,
            u128::MAX,
            I256::MINUS_ONE,
            3_000,
        )
        .unwrap();

        assert_eq!(
            step,
            PriceMovement {
                result_price: U256::from_str("79228162514264337593543950335").unwrap(),
                input: U256::from(4_294_967_297u64),
                output: U256::ONE,
                fee_amount: U256::from(12_923_673u64),
            }
        );
    }

    #[rstest]
    // `amount * price` overflows, so the price comes from the contract's second formula, rounded
    // up: rounding down would give ...888.
    #[case::input_product_overflows(
        price_one(),
        u128::MAX,
        U256::ONE << 170,
        true,
        true,
        "18014398509477889"
    )]
    #[case::input_above_160_bits(
        price_one(),
        u128::MAX,
        U256::ONE << 161,
        false,
        true,
        "680564733921105089441013552457080373250"
    )]
    #[case::output_above_160_bits(
        U256::ONE << 150,
        u128::MAX,
        U256::ONE << 161,
        true,
        false,
        "1427247012141226039181359042700280272846323709"
    )]
    #[case::output_one_to_zero(
        price_one(),
        10u128.pow(18),
        U256::from(1_000_000u64),
        false,
        false,
        "79228162514343565756058293902"
    )]
    fn new_price_matches_the_contract(
        #[case] price: U256,
        #[case] liquidity: u128,
        #[case] amount: U256,
        #[case] zero_to_one: bool,
        #[case] from_input: bool,
        #[case] expected: &str,
    ) {
        let result = get_new_price(price, liquidity, amount, zero_to_one, from_input).unwrap();

        assert_eq!(result, U256::from_str(expected).unwrap());
    }

    /// An exact-input step whose `amount * price` overflows still quotes, where the shared
    /// `utils::uniswap` port errors.
    #[test]
    fn exact_input_partial_step_through_the_overflow_formula() {
        let step = move_price_towards_target(
            true,
            price_one(),
            U256::from(4_295_128_740u64),
            u128::MAX,
            I256::from_raw(U256::ONE << 170),
            3_000,
        )
        .unwrap();

        let value = |digits: &str| U256::from_str(digits).unwrap();
        assert_eq!(
            step,
            PriceMovement {
                result_price: value("18068604322445212"),
                input: value("1492087943596963997409767618434345459249898022813177"),
                output: value("340282366920860859398725341007476424703"),
                fee_amount: value("4489733029880590830805650267128352877776901194247"),
            }
        );
    }

    #[test]
    fn zero_liquidity_jumps_to_target_without_fee() {
        let current = price_one();
        let target = current >> 1;
        let step = move_price_towards_target(
            true,
            current,
            target,
            0,
            I256::from_raw(U256::from(5)),
            3_000,
        )
        .unwrap();

        assert_eq!(
            step,
            PriceMovement {
                result_price: target,
                input: U256::ZERO,
                output: U256::ZERO,
                fee_amount: U256::ZERO,
            }
        );
    }
}
