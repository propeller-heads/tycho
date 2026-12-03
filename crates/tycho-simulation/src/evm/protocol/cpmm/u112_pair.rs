//! The math of a Uniswap V2 pair, whose reserves are `uint112`, at any fee. Every function takes
//! the reserves already ordered as input and output, and the fee as the share of the input the
//! pair prices.

use alloy::primitives::{aliases::U112, U256};
use num_bigint::BigUint;
use ruint::UintTryFrom;
use tycho_common::{
    simulation::{errors::SimulationError, protocol_sim::U256Limbs},
    Bytes,
};

use crate::evm::protocol::{
    cpmm::protocol::{cpmm_get_amount_out, cpmm_swap_to_price_u256, ProtocolFee},
    u256_num::u256_to_biguint,
};

/// Reads a reserve attribute, refusing one wider than the pair's `uint112`. The package writes
/// it as `BigInt::to_signed_bytes_be`, which prefixes a zero sign byte to a reserve whose top
/// bit is set, so leading zeros are skipped.
pub fn decode_reserve(name: &str, value: &Bytes) -> Result<U112, String> {
    let magnitude = &value[value
        .iter()
        .take_while(|byte| **byte == 0)
        .count()..];
    U112::try_from_be_slice(magnitude)
        .ok_or_else(|| format!("{name} {value} does not fit the pair's uint112 reserve"))
}

/// What the pair pays for `amount_in`, with the input and output reserves after the swap.
///
/// # Errors
///
/// `InvalidInput` when the input reserve would pass uint112, where the pair reverts
/// `UniswapV2: OVERFLOW`, or when the output is zero, where it reverts
/// `UniswapV2: INSUFFICIENT_OUTPUT_AMOUNT`.
pub fn swap(
    amount_in: U112,
    reserve_in: U112,
    reserve_out: U112,
    fee: ProtocolFee,
) -> Result<(U256, U112, U112), SimulationError> {
    let new_reserve_in = reserve_in
        .checked_add(amount_in)
        .ok_or_else(|| {
            SimulationError::InvalidInput(
                format!(
                    "Amount in {amount_in} takes reserve {reserve_in} past uint112, where the \
                     pair reverts"
                ),
                None,
            )
        })?;
    let amount_out = cpmm_get_amount_out(
        U256::from(amount_in),
        U256::from(reserve_in),
        U256::from(reserve_out),
        fee,
    )?;
    if amount_out.is_zero() {
        // The pair's swap requires a non-zero output: 'UniswapV2: INSUFFICIENT_OUTPUT_AMOUNT'.
        return Err(SimulationError::InvalidInput(
            format!("Amount in {amount_in} is too small to buy any output"),
            None,
        ));
    }
    // The constant-product output is below `reserve_out`, so it fits and the subtraction
    // cannot underflow.
    let new_reserve_out = U112::uint_try_from(amount_out)
        .ok()
        .and_then(|amount_out| reserve_out.checked_sub(amount_out))
        .ok_or_else(|| {
            SimulationError::FatalError(format!(
                "Amount out {amount_out} exceeds reserve {reserve_out}"
            ))
        })?;
    Ok((amount_out, new_reserve_in, new_reserve_out))
}

/// The largest input and its output: the room left below uint112 in the input reserve.
pub fn limits(
    reserve_in: U112,
    reserve_out: U112,
    fee: ProtocolFee,
) -> Result<(BigUint, BigUint), SimulationError> {
    // The pair takes any input until the input reserve would pass uint112, so the limit is the
    // room left below it. A limit that buys no output is zero: output grows with input, so no
    // smaller amount buys any either.
    // FIXME: the pair checks its token balances against uint112, not its reserves, so tokens
    // sent to it without a `sync` take up part of this room. The state holds only the reserves
    // (the package indexes `Sync` events), so with such an excess the limit is too high by it,
    // and `get_amount_out` accepts amounts the pair refuses with `UniswapV2: OVERFLOW`.
    let room = U112::MAX - reserve_in;
    if reserve_in.is_zero() || reserve_out.is_zero() || room.is_zero() {
        return Ok((BigUint::ZERO, BigUint::ZERO));
    }
    let room = U256::from(room);
    let max_out = cpmm_get_amount_out(room, U256::from(reserve_in), U256::from(reserve_out), fee)?;
    if max_out.is_zero() {
        return Ok((BigUint::ZERO, BigUint::ZERO));
    }
    Ok((u256_to_biguint(room), u256_to_biguint(max_out)))
}

/// The input that moves the pair's price to `target_num / target_den` (output per input), and
/// its output. `None` when the target is unreachable: below the current price, past uint112, or
/// buying nothing.
pub fn supply_to_price(
    reserve_in: U112,
    reserve_out: U112,
    target_num: U256Limbs,
    target_den: U256Limbs,
    fee: ProtocolFee,
) -> Result<Option<(U256Limbs, U256Limbs)>, SimulationError> {
    let (reserve_in, reserve_out) = (U256::from(reserve_in), U256::from(reserve_out));
    let Some(amount_in) = cpmm_swap_to_price_u256(
        reserve_in,
        reserve_out,
        U256::from_limbs(target_num),
        U256::from_limbs(target_den),
        fee,
    )?
    else {
        return Ok(None);
    };
    // The pair reverts when the new reserve passes uint112, so that target is unreachable.
    if reserve_in + amount_in > U256::from(U112::MAX) {
        return Ok(None);
    }
    let amount_out = cpmm_get_amount_out(amount_in, reserve_in, reserve_out, fee)?;
    if amount_out.is_zero() {
        return Ok(None);
    }
    Ok(Some((*amount_in.as_limbs(), *amount_out.as_limbs())))
}

/// The smallest input that buys any output, and one unit around it, where quoting turns from an
/// error into a quote of 1. For an input `a`, reserves `R_in` and `R_out`, and the fee `F / P`,
/// the pair pays `floor(F a R_out / (P R_in + F a))`. That is at least 1 exactly when
/// `F a (R_out - 1) >= P R_in`, so with `R_out <= 1`, or `F = 0`, no input buys any output.
pub fn smallest_amounts(reserve_in: U112, reserve_out: U112, fee: ProtocolFee) -> Vec<BigUint> {
    let (reserve_in, reserve_out) = (U256::from(reserve_in), U256::from(reserve_out));
    if reserve_out <= U256::ONE || fee.numerator.is_zero() {
        return Vec::new();
    }
    // Both products fit a `U256`: the reserves are `uint112`, and a pair's `F` and `P` are at
    // most `10000`, below `2^14`.
    let smallest = (reserve_in * fee.precision).div_ceil((reserve_out - U256::ONE) * fee.numerator);
    let mut amounts = vec![smallest + U256::ONE, smallest];
    if !smallest.is_zero() {
        amounts.push(smallest - U256::ONE);
    }
    amounts
        .into_iter()
        .map(u256_to_biguint)
        .collect()
}
