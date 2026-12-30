use alloy::primitives::{aliases::U1024, U256, U512};
use num_bigint::BigUint;
use num_traits::Zero;
use ruint::UintTryFrom;
use tycho_client::feed::synchronizer::ComponentWithState;
use tycho_common::{
    dto::ProtocolStateDelta,
    models::token::Token,
    simulation::{
        errors::{SimulationError, TransitionError},
        protocol_sim::Price,
    },
    Bytes,
};

use super::reserve_price::spot_price_from_reserves;
use crate::{
    evm::protocol::{
        safe_math::{safe_add_u256, safe_div_u256, safe_mul_u256, sqrt_u512},
        u256_num::{biguint_to_uint, u256_to_biguint},
        utils::solidity_math::mul_div,
    },
    protocol::errors::InvalidSnapshotError,
};

pub fn cpmm_try_from_with_header(
    snapshot: &ComponentWithState,
) -> Result<(U256, U256), InvalidSnapshotError> {
    let reserve0 = U256::from_be_slice(
        snapshot
            .state
            .attributes
            .get("reserve0")
            .ok_or(InvalidSnapshotError::MissingAttribute("reserve0".to_string()))?,
    );

    let reserve1 = U256::from_be_slice(
        snapshot
            .state
            .attributes
            .get("reserve1")
            .ok_or(InvalidSnapshotError::MissingAttribute("reserve1".to_string()))?,
    );
    Ok((reserve0, reserve1))
}

pub fn cpmm_fee(fee_bps: u32) -> f64 {
    fee_bps as f64 / 10000.0
}

pub fn cpmm_spot_price(
    base: &Token,
    quote: &Token,
    reserve0: U256,
    reserve1: U256,
) -> Result<f64, SimulationError> {
    if base < quote {
        spot_price_from_reserves(reserve0, reserve1, base.decimals, quote.decimals)
    } else {
        spot_price_from_reserves(reserve1, reserve0, base.decimals, quote.decimals)
    }
}

pub fn cpmm_get_amount_out(
    amount_in: U256,
    reserve_in: U256,
    reserve_out: U256,
    fee: ProtocolFee,
) -> Result<U256, SimulationError> {
    if amount_in == U256::from(0u64) {
        return Err(SimulationError::InvalidInput("Amount in cannot be zero".to_string(), None));
    }

    if reserve_in == U256::from(0u64) || reserve_out == U256::from(0u64) {
        return Err(SimulationError::RecoverableError("No liquidity".to_string()));
    }

    let amount_in_with_fee = safe_mul_u256(amount_in, fee.numerator)?;
    let numerator = safe_mul_u256(amount_in_with_fee, reserve_out)?;
    let denominator = safe_add_u256(safe_mul_u256(reserve_in, fee.precision)?, amount_in_with_fee)?;

    safe_div_u256(numerator, denominator)
}

/// Returns the soft limit for amount_in to achieve approximately 90% price impact.
///
/// This calculation assumes a fee-less constant product formula:
/// - 90% price impact: `(reserve_out - y) / (reserve_in + x) = 0.1 × (reserve_out / reserve_in)`
/// - Constant product: `(reserve_in + x) × (reserve_out - y) = reserve_in × reserve_out`
///
/// However, in practice, swaps apply fees to the input amount, with the fee portion then added to
/// the pool's liquidity. So the constant formula becomes:
/// - `(reserve_in + x × (1 - fee)) × (reserve_out - y) = reserve_in × reserve_out`
///
/// This asymmetry (full `x` added to reserves, but `y` based on fee-adjusted input) causes
/// the actual price impact to be slightly less than 90%. For typical fees (0.25%-0.3%), the
/// actual price impact is approximately 89.9% instead of exactly 90%.
pub fn cpmm_get_limits(
    sell_token: &Bytes,
    buy_token: &Bytes,
    reserve0: U256,
    reserve1: U256,
    fee_bps: u32,
) -> Result<(BigUint, BigUint), SimulationError> {
    if reserve0 == U256::from(0u64) || reserve1 == U256::from(0u64) {
        return Ok((BigUint::zero(), BigUint::zero()));
    }

    let zero_for_one = sell_token < buy_token;
    let (reserve_in, reserve_out) =
        if zero_for_one { (reserve0, reserve1) } else { (reserve1, reserve0) };

    // Soft limit for amount in is the amount to get approximately 90% price impact.
    // Solving the fee-less equations yields: x = (√10 - 1) × reserve_in ≈ 2.162 × reserve_in
    let amount_in = mul_div(reserve_in, U256::from(2162u128), U256::from(1e3))?;

    // Calculate amount_out using the actual swap formula that accounts for fees:
    // amount_in_with_fee = amount_in * (10_000 - fee_bps)
    // amount_out = (amount_in_with_fee * reserve_out) / (reserve_in * 10_000 + amount_in_with_fee)
    let fee_precision = U256::from(10_000u64);
    let fee_multiplier = U256::from(10_000 - fee_bps);
    let amount_in_with_fee = safe_mul_u256(amount_in, fee_multiplier)?;
    let denominator = safe_add_u256(safe_mul_u256(reserve_in, fee_precision)?, amount_in_with_fee)?;

    let amount_out = mul_div(reserve_out, amount_in_with_fee, denominator)?;

    Ok((u256_to_biguint(amount_in), u256_to_biguint(amount_out)))
}

pub fn cpmm_delta_transition(
    delta: &ProtocolStateDelta,
    reserve0_mut: &mut U256,
    reserve1_mut: &mut U256,
) -> Result<(), TransitionError> {
    // reserve0 and reserve1 are considered required attributes and are expected in every delta
    // we process
    let reserve0 = U256::from_be_slice(
        delta
            .updated_attributes
            .get("reserve0")
            .ok_or(TransitionError::MissingAttribute("reserve0".to_string()))?,
    );
    let reserve1 = U256::from_be_slice(
        delta
            .updated_attributes
            .get("reserve1")
            .ok_or(TransitionError::MissingAttribute("reserve1".to_string()))?,
    );
    *reserve0_mut = reserve0;
    *reserve1_mut = reserve1;
    Ok(())
}

/// Represents a protocol fee as a numerator and precision.
#[derive(Clone, Copy)]
pub struct ProtocolFee {
    pub numerator: U256,
    pub precision: U256,
}

impl ProtocolFee {
    pub fn new(numerator: U256, precision: U256) -> Self {
        ProtocolFee { numerator, precision }
    }
}

/// Calculates the exact amount of token_in required to move the pool's marginal price down to
/// a target price.
///
/// # Algorithm
///
/// Derives how much to swap to reach a target price using the constant product formula.
/// **Note**: This method assumes k remains constant, but in reality fees accrue to the pool,
/// causing k to increase slightly. This simplification leads to a conservative
/// underestimation of the pool's supply capacity.
///
/// ## Base equations
/// 1. Constant product: `x * y = k` where x = reserve_in, y = reserve_out
/// 2. Swap with 0.3% fee: Only 99.7% of input affects price
/// 3. Marginal price after swap: `price = (x' * 10000) / (y' * 9970)`
///
/// ## Derivation
/// We want the pool to reach target price: `price = sell_price / buy_price`
///
/// From marginal price formula:
/// ```text,no_run
/// x' / y' = (sell_price * 9970) / (buy_price * 10000)  [call this target_price_w_fee]
/// ```
///
/// From constant product:
/// ```text,no_run
/// x' * y' = k
/// ```
///
///
/// Substituting the first into the second:
/// ```text,no_run
/// x' = target_price_w_fee * y'
/// (target_price_w_fee * y') * y' = k
/// y'^2 = k / target_price_w_fee
/// y' = sqrt(k / target_price_w_fee)
/// ```
///
/// Therefore:
/// ```text,no_run
/// x' = target_price_w_fee * y'
///    = target_price_w_fee * sqrt(k / target_price_w_fee)
///    = sqrt(k * target_price_w_fee)
/// ```
///
/// Amount to swap in:
/// ```text,no_run
/// amount_in = x' - x = sqrt(k * target_price_w_fee) - reserve_in
/// ```
///
/// where `target_price_w_fee = (sell_price * 9970) / (buy_price * 10000)`
/// Then swap to get amount_out.
///
/// # Returns
/// * `Ok((amount_in, implied_amount_out))` - The implied amount out is computed analytically and
///   will be smaller than actually swapping against the pool. Caps the input at `U256::MAX -
///   reserve_in` to keep the new input reserve within `U256`.
/// * `Err(SimulationError)` - If an error occurs during calculation.
pub fn cpmm_swap_to_price(
    reserve_in: U256,
    reserve_out: U256,
    target_price: &Price,
    fee: ProtocolFee,
) -> Result<(BigUint, BigUint), SimulationError> {
    if reserve_in == U256::ZERO || reserve_out == U256::ZERO {
        return Err(SimulationError::FatalError("Reserves cannot be zero".to_string()));
    }

    // Flip target pool price to swap price
    let swap_price = SwapPrice {
        numerator: biguint_to_uint(&target_price.denominator)?,
        denominator: biguint_to_uint(&target_price.numerator)?,
    };
    if !swap_price.is_reachable(reserve_in, reserve_out, fee) {
        return Err(SimulationError::InvalidInput(
            "Target price is unreachable (already below current spot price)".to_string(),
            None,
        ));
    }

    let new_reserve_in = swap_price.reserve_in_at_price(reserve_in, reserve_out, fee);
    if new_reserve_in <= reserve_in {
        return Ok((BigUint::ZERO, BigUint::ZERO));
    }

    let amount_in = new_reserve_in - reserve_in;
    let implied_amount_out = mul_div(amount_in, swap_price.denominator, swap_price.numerator)?;

    Ok((u256_to_biguint(amount_in), u256_to_biguint(implied_amount_out)))
}

/// Zero-allocation variant of [`cpmm_swap_to_price`] operating directly on `U256` target price
/// limbs (`target_num / target_den` = `token_out / token_in`). Returns `None` when a reserve is
/// zero, the target price is unreachable, or it yields zero input.
///
/// Caps the input at `U256::MAX - reserve_in` to keep the new input reserve within `U256`.
pub fn cpmm_swap_to_price_u256(
    reserve_in: U256,
    reserve_out: U256,
    target_num: U256,
    target_den: U256,
    fee: ProtocolFee,
) -> Option<U256> {
    if reserve_in == U256::ZERO || reserve_out == U256::ZERO {
        return None;
    }

    let swap_price = SwapPrice { numerator: target_den, denominator: target_num };
    if !swap_price.is_reachable(reserve_in, reserve_out, fee) {
        return None;
    }

    let new_reserve_in = swap_price.reserve_in_at_price(reserve_in, reserve_out, fee);
    (new_reserve_in > reserve_in).then(|| new_reserve_in - reserve_in)
}

/// The reciprocal of the target pool price, as `numerator / denominator` input tokens per output
/// token.
#[derive(Clone, Copy)]
struct SwapPrice {
    numerator: U256,
    denominator: U256,
}

impl SwapPrice {
    /// Whether selling the input can move the pair to this price: the pair's marginal price after
    /// the fee, `reserve_in * fee.precision / (reserve_out * fee.numerator)`, is at or below it.
    /// The comparison uses 1024 bits, where each product of three `U256` values fits.
    fn is_reachable(self, reserve_in: U256, reserve_out: U256, fee: ProtocolFee) -> bool {
        let target =
            U1024::from(self.numerator) * U1024::from(reserve_out) * U1024::from(fee.numerator);
        let current =
            U1024::from(self.denominator) * U1024::from(reserve_in) * U1024::from(fee.precision);
        target >= current
    }

    /// The input reserve that brings the pair's marginal price after the fee to this price. For a
    /// constant `k = reserve_in * reserve_out`, it is
    /// `sqrt(k * numerator * fee.numerator / (denominator * fee.precision))`, rounded down and
    /// computed in 1024 bits, where the product of four `U256` values fits. Returns `U256::MAX` if
    /// the root does not fit a `U256` or the price denominator is zero.
    fn reserve_in_at_price(self, reserve_in: U256, reserve_out: U256, fee: ProtocolFee) -> U256 {
        let scaled_k = U1024::from(reserve_in) *
            U1024::from(reserve_out) *
            U1024::from(self.numerator) *
            U1024::from(fee.numerator);
        let Some(k_times_price) =
            scaled_k.checked_div(U1024::from(self.denominator) * U1024::from(fee.precision))
        else {
            return U256::MAX;
        };
        // The square root fits a `U256` exactly when `k_times_price` fits a `U512`.
        U512::uint_try_from(k_times_price).map_or(U256::MAX, |radicand| sqrt_u512(radicand).to())
    }
}

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::*;

    /// A 0.25% fee.
    fn fee() -> ProtocolFee {
        ProtocolFee::new(U256::from(9975u64), U256::from(10_000u64))
    }

    #[rstest]
    // Both cases are a pool price of 1/4. Scaling both terms by 2^250 makes the product
    // `k * swap_price.numerator * fee.numerator` 522 bits wide.
    #[case::reduced_fraction(U256::from(1u64), U256::from(4u64))]
    #[case::wide_terms(U256::from(1u64) << 250, U256::from(1u64) << 252)]
    fn test_cpmm_swap_to_price_u256_wide_product(
        #[case] target_num: U256,
        #[case] target_den: U256,
    ) {
        let reserve = U256::from(1u64) << 128;

        let amount_in = cpmm_swap_to_price_u256(reserve, reserve, target_num, target_den, fee());

        // sqrt(2^128 * 2^128 * 4 * 9975 / 10000) - 2^128, rounded down.
        assert_eq!(
            amount_in,
            Some(U256::from(339_431_128_646_783_525_356_149_987_703_324_952_269u128))
        );
    }

    #[rstest]
    // The new input reserve, about 2^377, does not fit a U256.
    #[case::input_reserve_overflow(U256::from(1u64), U256::from(1u64) << 255)]
    #[case::zero_target_price(U256::ZERO, U256::from(1u64))]
    fn test_cpmm_swap_to_price_u256_reserve_overflow_or_zero_target(
        #[case] target_num: U256,
        #[case] target_den: U256,
    ) {
        let reserve = U256::from(1u64) << 250;

        let amount_in = cpmm_swap_to_price_u256(reserve, reserve, target_num, target_den, fee());

        assert_eq!(amount_in, Some(U256::MAX - reserve));
    }
}

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::*;

    #[rstest]
    #[case::zero_fee(1_000_000u128, 2_000_000u128, 0u32, true)]
    #[case::pancakeswap_v2_25bps(1_000_000u128, 100_000_000u128, 25u32, true)]
    #[case::aerodrome_volatile_30bps_reverse(5_000_000u128, 1_000_000u128, 30u32, false)]
    #[case::large_reserves(
        10_000_000_000_000_000_000_000u128,
        5_000_000_000_000_000_000_000u128,
        25u32,
        true
    )]
    fn test_cpmm_get_limits_matches_swap_amount_out(
        #[case] reserve0: u128,
        #[case] reserve1: u128,
        #[case] fee_bps: u32,
        #[case] zero_for_one: bool,
    ) {
        let token0 = Bytes::from(vec![0u8; 20]);
        let mut token1_bytes = vec![0u8; 20];
        token1_bytes[19] = 1;
        let token1 = Bytes::from(token1_bytes);

        let (sell_token, buy_token, reserve_in, reserve_out) = if zero_for_one {
            (&token0, &token1, U256::from(reserve0), U256::from(reserve1))
        } else {
            (&token1, &token0, U256::from(reserve1), U256::from(reserve0))
        };

        let (amount_in, amount_out) = cpmm_get_limits(
            sell_token,
            buy_token,
            U256::from(reserve0),
            U256::from(reserve1),
            fee_bps,
        )
        .expect("cpmm_get_limits should succeed");

        let amount_in_u256 = biguint_to_uint(&amount_in).expect("amount_in fits U256");
        let expected_out = cpmm_get_amount_out(
            amount_in_u256,
            reserve_in,
            reserve_out,
            ProtocolFee::new(U256::from(10_000 - fee_bps), U256::from(10_000u64)),
        )
        .expect("cpmm_get_amount_out should succeed");

        assert!(amount_out < u256_to_biguint(reserve_out));
        assert_eq!(amount_out, u256_to_biguint(expected_out));
    }

    #[test]
    fn test_cpmm_get_limits_zero_reserve_returns_zero() {
        let token0 = Bytes::from(vec![0u8; 20]);
        let token1 = Bytes::from(vec![1u8; 20]);

        let limits =
            cpmm_get_limits(&token0, &token1, U256::ZERO, U256::from(1_000u64), 25).unwrap();
        assert_eq!(limits, (BigUint::zero(), BigUint::zero()));
    }
}
