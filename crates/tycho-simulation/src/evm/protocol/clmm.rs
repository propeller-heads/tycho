use alloy::primitives::{Sign, I256, U256, U512};
use num_bigint::BigUint;
use tycho_common::simulation::{errors::SimulationError, protocol_sim::Price};

use crate::evm::protocol::{
    u256_num::{biguint_to_uint, u256_to_biguint},
    utils::uniswap::{
        sqrt_price_math::get_reachable_sqrt_price_limit_u256, tick_list::TickList, SwapResults,
    },
};

// U160_MAX = 2^160 - 1, used for "infinite" swap amounts in swap_to_price
const U160_MAX: U256 = U256::from_limbs([u64::MAX, u64::MAX, u64::MAX >> 32, 0]); // 2^160 - 1

/// Abstracted swap_to_price implementation for Concentrated Liquidity Market Makers (CLMM).
///
/// This function encapsulates the common logic for swap_to_price across UniswapV3 and UniswapV4,
/// handling differences through the provided closure.
///
/// # Arguments
/// * `sqrt_price` - Current sqrt price of the pool in Q96 format
/// * `ticks` - The pool's initialized ticks. If the target price lies past the end of the known
///   ticks, the swap stops there and returns the amounts in and out up to that point.
/// * `zero_for_one` - Whether the swap sells token 0 for token 1
/// * `target_price` - Target price as token_out/token_in (tycho convention)
/// * `fee_pips` - Total fee in pips (1/1_000_000)
/// * `amount_sign` - Sign for the amount_specified (Positive for V3, Negative for V4)
/// * `swap_fn` - Closure that swaps `amount_specified` in the direction `zero_for_one`, stopping at
///   `sqrt_price_limit`
///
/// # Returns
/// A tuple containing (amount_in, amount_out, SwapResults)
pub fn clmm_swap_to_price<F>(
    sqrt_price: U256,
    ticks: &TickList,
    zero_for_one: bool,
    target_price: &Price,
    fee_pips: u32,
    amount_sign: Sign,
    swap_fn: F,
) -> Result<(BigUint, BigUint, SwapResults), SimulationError>
where
    F: FnOnce(I256, U256) -> Result<SwapResults, SimulationError>,
{
    let Some(target_sqrt_price) = get_reachable_sqrt_price_limit_u256(
        zero_for_one,
        sqrt_price,
        biguint_to_uint(&target_price.numerator)?,
        biguint_to_uint(&target_price.denominator)?,
        U256::from(fee_pips),
    )?
    else {
        return Err(SimulationError::InvalidInput(
            "Target price is unreachable (already below current spot price)".to_string(),
            None,
        ));
    };
    let Some(sqrt_price_limit) =
        sqrt_price_limit_within_ticks(sqrt_price, ticks, zero_for_one, target_sqrt_price)?
    else {
        return Err(SimulationError::InvalidInput(
            "Target price is unreachable (the current price is at or past the end of the known ticks)".to_string(),
            None,
        ));
    };

    // Use U160_MAX as "infinite" amount to find maximum available liquidity
    let amount_specified =
        I256::checked_from_sign_and_abs(amount_sign, U160_MAX).ok_or_else(|| {
            SimulationError::InvalidInput("I256 overflow: U160_MAX".to_string(), None)
        })?;

    // Call the provided swap function
    // The swap function should already ensure that the sqrt price result is on the correct side of
    // the sqrt_price_limit
    let result = swap_fn(amount_specified, sqrt_price_limit)?;

    // Calculate amount_in from amount consumed: amount_in = amount_specified - amount_remaining
    let amount_in = (result.amount_specified - result.amount_remaining)
        .abs()
        .into_raw();

    if amount_in == U256::ZERO {
        return Ok((BigUint::ZERO, BigUint::ZERO, SwapResults::default()));
    }

    // Use the accumulated amount_calculated for output
    let amount_out = result
        .amount_calculated
        .abs()
        .into_raw();

    Ok((u256_to_biguint(amount_in), u256_to_biguint(amount_out), result))
}

/// Zero-allocation variant of [`clmm_swap_to_price`] operating directly on `U256` target price
/// (`target_num / target_den` = `token_out / token_in`). Returns `Ok(None)` if the target price
/// is unreachable, either amount is zero, or `amount_out / amount_in` is below the target price.
#[expect(
    clippy::too_many_arguments,
    reason = "matches clmm_swap_to_price with split U256 target price limbs"
)]
pub fn clmm_swap_to_price_u256<F>(
    sqrt_price: U256,
    ticks: &TickList,
    zero_for_one: bool,
    target_num: U256,
    target_den: U256,
    fee_pips: u32,
    amount_sign: Sign,
    swap_fn: F,
) -> Result<Option<(U256, U256)>, SimulationError>
where
    F: FnOnce(I256, U256) -> Result<SwapResults, SimulationError>,
{
    let Some(target_sqrt_price) = get_reachable_sqrt_price_limit_u256(
        zero_for_one,
        sqrt_price,
        target_num,
        target_den,
        U256::from(fee_pips),
    )?
    else {
        return Ok(None);
    };
    let Some(sqrt_price_limit) =
        sqrt_price_limit_within_ticks(sqrt_price, ticks, zero_for_one, target_sqrt_price)?
    else {
        return Ok(None);
    };

    let amount_specified =
        I256::checked_from_sign_and_abs(amount_sign, U160_MAX).ok_or_else(|| {
            SimulationError::InvalidInput("I256 overflow: U160_MAX".to_string(), None)
        })?;

    let result = swap_fn(amount_specified, sqrt_price_limit)?;

    let amount_in = (result.amount_specified - result.amount_remaining)
        .abs()
        .into_raw();

    let amount_out = result
        .amount_calculated
        .abs()
        .into_raw();

    // Compares `amount_out / amount_in >= target_num / target_den` without rounding. Both
    // cross-products fit 512 bits.
    let pays_target_price = U512::from(amount_out) * U512::from(target_den) >=
        U512::from(amount_in) * U512::from(target_num);
    if amount_in.is_zero() || amount_out.is_zero() || !pays_target_price {
        return Ok(None);
    }

    Ok(Some((amount_in, amount_out)))
}

/// The price limit of a swap from `sqrt_price` toward `target_sqrt_price`, moved back to the end of
/// the known ticks when the target lies past it. Past that end the swap either fails with
/// `Ticks exceeded` or swaps nothing more, so stopping there keeps the amounts swapped across
/// every known tick.
///
/// Returns `None` if the swap would refuse the limit because it equals `sqrt_price` or lies in the
/// opposite direction.
fn sqrt_price_limit_within_ticks(
    sqrt_price: U256,
    ticks: &TickList,
    zero_for_one: bool,
    target_sqrt_price: U256,
) -> Result<Option<U256>, SimulationError> {
    let end_sqrt_price = ticks.sqrt_price_at_safe_tick(zero_for_one)?;
    let (limit, moves_price) = if zero_for_one {
        let limit = target_sqrt_price.max(end_sqrt_price);
        (limit, limit < sqrt_price)
    } else {
        let limit = target_sqrt_price.min(end_sqrt_price);
        (limit, limit > sqrt_price)
    };
    Ok(moves_price.then_some(limit))
}

#[cfg(test)]
mod tests {
    use std::str::FromStr;

    use alloy::primitives::U256;
    use num_bigint::BigUint;
    use rstest::rstest;
    use tycho_common::{
        models::token::Token,
        simulation::{
            errors::SimulationError,
            protocol_sim::{Price, ProtocolSim, QueryPoolSwapParams, SwapConstraint, U256Limbs},
        },
        Bytes,
    };

    use crate::evm::protocol::{
        ramses_v3::state::RamsesV3State,
        u256_num::u256_to_biguint,
        uniswap_v3::{enums::FeeAmount, state::UniswapV3State},
        uniswap_v4::state::{UniswapV4Fees, UniswapV4State},
        utils::uniswap::{
            sqrt_price_math::Q96, tick_list::TickInfo, tick_math::get_sqrt_ratio_at_tick,
        },
        velodrome_slipstreams::state::VelodromeSlipstreamsState,
    };

    type Pool = Box<dyn ProtocolSim>;

    const LIQUIDITY: u128 = 1_000_000_000_000_000_000;

    /// A position with `liquidity` between ticks -600 and 600, at a tick spacing of 60.
    fn ticks(liquidity: u128) -> Vec<TickInfo> {
        let liquidity = i128::try_from(liquidity).unwrap();
        vec![TickInfo::new(-600, liquidity).unwrap(), TickInfo::new(600, -liquidity).unwrap()]
    }

    fn uniswap_v3() -> Pool {
        let pool = UniswapV3State::new(LIQUIDITY, Q96, FeeAmount::Medium, 0, ticks(LIQUIDITY));
        Box::new(pool.unwrap())
    }

    fn uniswap_v4(liquidity: u128, lp_fee: u32) -> Pool {
        let fees = UniswapV4Fees::new(0, 0, lp_fee);
        Box::new(UniswapV4State::new(liquidity, Q96, fees, 0, 60, ticks(liquidity)).unwrap())
    }

    fn ramses_v3() -> Pool {
        Box::new(RamsesV3State::new(LIQUIDITY, Q96, 3000, 60, 0, ticks(LIQUIDITY)).unwrap())
    }

    fn velodrome_slipstreams() -> Pool {
        let pool = VelodromeSlipstreamsState::new(LIQUIDITY, Q96, 3000, 0, 60, 0, ticks(LIQUIDITY));
        Box::new(pool.unwrap())
    }

    fn token(address: &str) -> Token {
        Token::new(&Bytes::from_str(address).unwrap(), "T", 18, 0, &[], Default::default(), 100)
    }

    /// Tokens 0 and 1 as `(token_in, token_out)`.
    fn swap_tokens(zero_for_one: bool) -> (Token, Token) {
        let token_0 = token("0x0000000000000000000000000000000000000001");
        let token_1 = token("0x0000000000000000000000000000000000000002");
        if zero_for_one {
            (token_0, token_1)
        } else {
            (token_1, token_0)
        }
    }

    fn query_supply_to_price(
        pool: &dyn ProtocolSim,
        zero_for_one: bool,
        target: (U256, U256),
    ) -> Option<(U256Limbs, U256Limbs)> {
        let (token_in, token_out) = swap_tokens(zero_for_one);
        pool.query_supply_to_price(
            &token_in,
            &token_out,
            *target.0.as_limbs(),
            *target.1.as_limbs(),
        )
        .unwrap()
    }

    fn limbs(value: u64) -> U256Limbs {
        *U256::from(value).as_limbs()
    }

    fn scale_by_1e18(value: u64) -> U256 {
        U256::from(value) * U256::from(10u64).pow(U256::from(18u64))
    }

    /// The input and output of a swap from price 1 to tick -600, or to tick 600 the other way,
    /// with a 0.3% fee. With liquidity `L` and `s` the sqrt price at tick -600, Uniswap's tick and
    /// swap math gives in = ceil(ceil(L (1 - s) / s) * 1e6 / 997000) and out = floor(L (1 - s)).
    const SUPPLY_OF_KNOWN_TICKS: (u64, u64) = (30_544_622_242_640_681, 29_553_010_879_137_169);

    #[rstest]
    fn test_query_supply_to_price_past_known_ticks(
        #[values(uniswap_v3(), uniswap_v4(LIQUIDITY, 3000), ramses_v3(), velodrome_slipstreams())]
        pool: Pool,
        #[values(true, false)] zero_for_one: bool,
        // Tick -1054 or 1054, past the end of the known ticks at tick -660 or 660, as a scaled and
        // a reduced fraction; and prices far below the pool's whole range, the last one 2^-100.
        #[values(
            (scale_by_1e18(9), scale_by_1e18(10)),
            (U256::from(9u64), U256::from(10u64)),
            (U256::from(1u64), U256::from(1u64) << 60),
            (U256::from(1u64), U256::from(1u64) << 100)
        )]
        target: (U256, U256),
    ) {
        let supply = query_supply_to_price(pool.as_ref(), zero_for_one, target);

        let (amount_in, amount_out) = SUPPLY_OF_KNOWN_TICKS;
        assert_eq!(supply, Some((limbs(amount_in), limbs(amount_out))));
    }

    /// The input and output of a swap from price 1 to the target 97/100 with a 0.3% fee, inside the
    /// known ticks. With liquidity `L`, the price limit `s = floor(sqrt(97e6 / 99.7e6) * 2^96)` and
    /// `Q = 2^96`, Uniswap's swap math gives the net input ceil(ceil(L Q (Q - s) / Q) / s), the fee
    /// on top, and out = floor(L (Q - s) / Q).
    const SUPPLY_TO_97_100: (u64, u64) = (13_863_592_682_915_553, 13_633_558_828_765_495);

    #[rstest]
    fn test_query_supply_to_price_within_known_ticks(
        #[values(uniswap_v3(), uniswap_v4(LIQUIDITY, 3000), ramses_v3())] pool: Pool,
        #[values(true, false)] zero_for_one: bool,
        #[values((scale_by_1e18(97), scale_by_1e18(100)), (U256::from(97u64), U256::from(100u64)))]
        target: (U256, U256),
    ) {
        let supply = query_supply_to_price(pool.as_ref(), zero_for_one, target);

        let (amount_in, amount_out) = SUPPLY_TO_97_100;
        assert_eq!(supply, Some((limbs(amount_in), limbs(amount_out))));
    }

    #[rstest]
    #[case::zero_target((U256::ZERO, U256::from(1u64)), Some(SUPPLY_OF_KNOWN_TICKS))]
    #[case::infinite_target((U256::from(1u64), U256::ZERO), None)]
    fn test_query_supply_to_price_zero_or_infinite_target(
        #[values(uniswap_v3(), uniswap_v4(LIQUIDITY, 3000), ramses_v3())] pool: Pool,
        #[values(true, false)] zero_for_one: bool,
        #[case] target: (U256, U256),
        #[case] expected: Option<(u64, u64)>,
    ) {
        let expected =
            expected.map(|(amount_in, amount_out)| (limbs(amount_in), limbs(amount_out)));

        let supply = query_supply_to_price(pool.as_ref(), zero_for_one, target);

        assert_eq!(supply, expected);
    }

    #[rstest]
    fn test_query_pool_swap_past_known_ticks(
        #[values(uniswap_v3(), uniswap_v4(LIQUIDITY, 3000), ramses_v3(), velodrome_slipstreams())]
        pool: Pool,
    ) {
        let (token_in, token_out) = swap_tokens(true);
        let target = Price::new(BigUint::from(9u64) << 64, BigUint::from(10u64) << 64);
        let params = QueryPoolSwapParams::new(
            token_in,
            token_out,
            SwapConstraint::PoolTargetPrice {
                target,
                tolerance: 0.0,
                min_amount_in: None,
                max_amount_in: None,
            },
        );

        let swap = pool.query_pool_swap(&params).unwrap();

        let (amount_in, amount_out) = SUPPLY_OF_KNOWN_TICKS;
        assert_eq!(
            (swap.amount_in(), swap.amount_out(), swap.price_points().is_none()),
            (&BigUint::from(amount_in), &BigUint::from(amount_out), true)
        );
    }

    #[test]
    fn test_swap_to_price_at_end_of_known_ticks() {
        // Tick 700 lies past the end of the known ticks at tick 660, in the direction that raises
        // the price.
        let sqrt_price = get_sqrt_ratio_at_tick(700).unwrap();
        let pool =
            UniswapV3State::new(LIQUIDITY, sqrt_price, FeeAmount::Medium, 700, ticks(LIQUIDITY))
                .unwrap();
        let (token_in, token_out) = swap_tokens(false);
        let target = (scale_by_1e18(1), scale_by_1e18(2));
        let params = QueryPoolSwapParams::new(
            token_in,
            token_out,
            SwapConstraint::PoolTargetPrice {
                target: Price::new(u256_to_biguint(target.0), u256_to_biguint(target.1)),
                tolerance: 0.0,
                min_amount_in: None,
                max_amount_in: None,
            },
        );

        let supply = query_supply_to_price(&pool, false, target);
        let swap = pool.query_pool_swap(&params);

        assert_eq!(supply, None);
        assert!(matches!(swap, Err(SimulationError::InvalidInput(..))), "{swap:?}");
    }

    #[rstest]
    // With the sqrt price limit one Q96 unit below the current sqrt price, the pool takes 1 and
    // pays nothing.
    #[case::no_output(LIQUIDITY)]
    // With the sqrt price limit one Q96 unit below the current sqrt price, the pool takes 2 and
    // pays 1. The price paid is 1/2, below the target of almost 1.
    #[case::below_target_price(3 * (1u128 << 95))]
    fn test_query_supply_to_price_tiny_swap(#[case] liquidity: u128) {
        let pool = uniswap_v4(liquidity, 0);
        let target_sqrt_price = Q96 - U256::from(1u64);
        let target = (target_sqrt_price * target_sqrt_price, U256::from(1u64) << 192);

        let supply = query_supply_to_price(pool.as_ref(), true, target);

        assert_eq!(supply, None);
    }
}
