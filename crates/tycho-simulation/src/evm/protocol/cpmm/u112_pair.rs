//! The math of a Uniswap V2 pair, whose reserves are `uint112`, at a fee the caller bounds to at
//! most its precision. `OrientedPair` holds the reserves ordered as input and output with the
//! fee, and prices one swap direction. `U112PairState` is a state built on it: the functions
//! after it implement that state's `ProtocolSim` and `CheckableState` methods once.

use std::collections::HashMap;

use alloy::primitives::{aliases::U112, U256};
use num_bigint::BigUint;
use num_traits::Zero;
use ruint::UintTryFrom;
use tycho_common::{
    models::token::Token,
    simulation::{
        errors::SimulationError,
        protocol_sim::{
            GetAmountOutResult, PoolSwap, Price, ProtocolSim, QueryPoolSwapParams, SwapConstraint,
            U256Limbs,
        },
    },
    Bytes,
};

use crate::{
    evm::protocol::{
        cpmm::protocol::{
            cpmm_get_amount_out, cpmm_swap_to_price, cpmm_swap_to_price_u256, ProtocolFee,
        },
        u256_num::{biguint_to_uint, u256_to_biguint},
    },
    protocol::errors::InvalidSnapshotError,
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

/// Reads the snapshot's reserve attribute `name` with `decode_reserve`.
///
/// # Errors
///
/// `MissingAttribute` when the snapshot has no such attribute, and `ValueError` when it does not
/// fit `uint112`.
pub fn snapshot_reserve(
    attributes: &HashMap<String, Bytes>,
    name: &str,
) -> Result<U112, InvalidSnapshotError> {
    let value = attributes
        .get(name)
        .ok_or_else(|| InvalidSnapshotError::MissingAttribute(name.to_string()))?;
    decode_reserve(name, value).map_err(InvalidSnapshotError::ValueError)
}

/// A pair's reserves ordered for one swap direction, with its fee as the share of the input the
/// pair prices. Holding them together keeps the input and output reserves, which share a type,
/// from being passed in the wrong order.
#[derive(Clone, Copy)]
pub struct OrientedPair {
    reserve_in: U112,
    reserve_out: U112,
    fee: ProtocolFee,
}

impl OrientedPair {
    /// The pair selling token 0 for token 1 when `zero_for_one`, and token 1 for token 0
    /// otherwise.
    pub fn new(reserve0: U112, reserve1: U112, zero_for_one: bool, fee: ProtocolFee) -> Self {
        let (reserve_in, reserve_out) =
            if zero_for_one { (reserve0, reserve1) } else { (reserve1, reserve0) };
        Self { reserve_in, reserve_out, fee }
    }

    /// What the pair pays for `amount_in`, with the input and output reserves after the swap.
    ///
    /// # Errors
    ///
    /// `InvalidInput` when the input reserve would pass uint112, where the pair reverts
    /// `UniswapV2: OVERFLOW`, or when the output is zero, where it reverts
    /// `UniswapV2: INSUFFICIENT_OUTPUT_AMOUNT`.
    pub fn swap(&self, amount_in: U112) -> Result<(U256, U112, U112), SimulationError> {
        let Self { reserve_in, reserve_out, fee } = *self;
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
    ///
    /// # Errors
    ///
    /// When the constant-product math fails on the reserves.
    pub fn limits(&self) -> Result<(BigUint, BigUint), SimulationError> {
        let Self { reserve_in, reserve_out, fee } = *self;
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
        let max_out =
            cpmm_get_amount_out(room, U256::from(reserve_in), U256::from(reserve_out), fee)?;
        if max_out.is_zero() {
            return Ok((BigUint::ZERO, BigUint::ZERO));
        }
        Ok((u256_to_biguint(room), u256_to_biguint(max_out)))
    }

    /// The input that moves the pair's price to `target_num / target_den` (output per input), and
    /// its output. `None` when the target is unreachable: below the current price, past uint112, or
    /// buying nothing.
    ///
    /// # Errors
    ///
    /// When the constant-product math fails on the reserves or the target.
    pub fn supply_to_price(
        &self,
        target_num: U256Limbs,
        target_den: U256Limbs,
    ) -> Result<Option<(U256Limbs, U256Limbs)>, SimulationError> {
        let fee = self.fee;
        let (reserve_in, reserve_out) = (U256::from(self.reserve_in), U256::from(self.reserve_out));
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
    pub fn smallest_amounts(&self) -> Vec<BigUint> {
        let fee = self.fee;
        let (reserve_in, reserve_out) = (U256::from(self.reserve_in), U256::from(self.reserve_out));
        if reserve_out <= U256::ONE || fee.numerator.is_zero() {
            return Vec::new();
        }
        // Both products fit a `U256`: the reserves are `uint112`, and a pair's `F` and `P` are at
        // most `10000`, below `2^14`.
        let smallest =
            (reserve_in * fee.precision).div_ceil((reserve_out - U256::ONE) * fee.numerator);
        let mut amounts = vec![smallest + U256::ONE, smallest];
        if !smallest.is_zero() {
            amounts.push(smallest - U256::ONE);
        }
        amounts
            .into_iter()
            .map(u256_to_biguint)
            .collect()
    }

    /// The input that moves the pair's price to `price`, and its output, from the constant-product
    /// formula.
    ///
    /// # Errors
    ///
    /// When either reserve is zero, or the math fails on the price.
    pub fn swap_to_price(&self, price: &Price) -> Result<(BigUint, BigUint), SimulationError> {
        cpmm_swap_to_price(
            U256::from(self.reserve_in),
            U256::from(self.reserve_out),
            price,
            self.fee,
        )
    }
}

/// The state of a Uniswap V2-style pair with `uint112` reserves: its reserves and the fee it
/// prices with. The functions below implement its `ProtocolSim` and `CheckableState` methods.
pub trait U112PairState: ProtocolSim + Clone + 'static {
    /// The state's type name, in errors.
    const NAME: &'static str;
    /// The gas `get_amount_out` reports for a swap.
    fn swap_gas(&self) -> u64;

    /// Reserves of token 0 and token 1.
    fn reserves(&self) -> (U112, U112);

    /// Replaces the reserves of token 0 and token 1.
    fn set_reserves(&mut self, reserve0: U112, reserve1: U112);

    /// The share of the input the pair prices.
    fn protocol_fee(&self) -> ProtocolFee;

    /// The pair selling token 0 for token 1 when `zero_for_one`, and the reverse otherwise.
    fn oriented(&self, zero_for_one: bool) -> OrientedPair {
        let (reserve0, reserve1) = self.reserves();
        OrientedPair::new(reserve0, reserve1, zero_for_one, self.protocol_fee())
    }
}

/// `ProtocolSim::get_amount_out`: the swap's output, and a copy of the state with the reserves
/// after it. Token 0 has the lower address.
///
/// # Errors
///
/// When `amount_in` does not fit `uint112`, and the errors of `OrientedPair::swap`.
pub fn get_amount_out<S: U112PairState>(
    state: &S,
    amount_in: &BigUint,
    token_in: &Token,
    token_out: &Token,
) -> Result<GetAmountOutResult, SimulationError> {
    let amount_in: U112 = biguint_to_uint(amount_in)?;
    let zero_for_one = token_in.address < token_out.address;
    let (amount_out, new_reserve_in, new_reserve_out) = state
        .oriented(zero_for_one)
        .swap(amount_in)?;
    let mut new_state = state.clone();
    if zero_for_one {
        new_state.set_reserves(new_reserve_in, new_reserve_out);
    } else {
        new_state.set_reserves(new_reserve_out, new_reserve_in);
    }
    Ok(GetAmountOutResult::new(
        u256_to_biguint(amount_out),
        BigUint::from(state.swap_gas()),
        Box::new(new_state),
    ))
}

/// `ProtocolSim::get_limits`, from `OrientedPair::limits`.
///
/// # Errors
///
/// The errors of `OrientedPair::limits`.
pub fn get_limits<S: U112PairState>(
    state: &S,
    sell_token: &Bytes,
    buy_token: &Bytes,
) -> Result<(BigUint, BigUint), SimulationError> {
    state
        .oriented(sell_token < buy_token)
        .limits()
}

/// `ProtocolSim::query_pool_swap` for a `PoolTargetPrice` constraint: the input that moves the
/// pair's price to the target, swapped through the state's own `get_amount_out`. A target the
/// pair is already at or past is a swap of zero.
///
/// # Errors
///
/// `InvalidInput` for a `TradeLimitPrice` constraint, which the pair does not support, and the
/// errors of `OrientedPair::swap_to_price` and of the state's `get_amount_out`.
pub fn query_pool_swap<S: U112PairState>(
    state: &S,
    params: &QueryPoolSwapParams,
) -> Result<PoolSwap, SimulationError> {
    match params.swap_constraint() {
        SwapConstraint::PoolTargetPrice {
            target: price,
            tolerance: _,
            min_amount_in: _,
            max_amount_in: _,
        } => {
            let zero_for_one = params.token_in().address < params.token_out().address;
            let (amount_in, _) = state
                .oriented(zero_for_one)
                .swap_to_price(price)?;
            if amount_in.is_zero() {
                return Ok(PoolSwap::new(
                    BigUint::ZERO,
                    BigUint::ZERO,
                    Box::new(state.clone()),
                    None,
                ));
            }

            let res =
                state.get_amount_out(amount_in.clone(), params.token_in(), params.token_out())?;
            Ok(PoolSwap::new(amount_in, res.amount, res.new_state, None))
        }
        SwapConstraint::TradeLimitPrice { .. } => Err(SimulationError::InvalidInput(
            format!("{} does not support TradeLimitPrice constraint in query_pool_swap", S::NAME),
            None,
        )),
    }
}

/// `ProtocolSim::query_supply_to_price`, from `OrientedPair::supply_to_price`.
///
/// # Errors
///
/// The errors of `OrientedPair::supply_to_price`.
pub fn query_supply_to_price<S: U112PairState>(
    state: &S,
    token_in: &Token,
    token_out: &Token,
    target_num: U256Limbs,
    target_den: U256Limbs,
) -> Result<Option<(U256Limbs, U256Limbs)>, SimulationError> {
    state
        .oriented(token_in.address < token_out.address)
        .supply_to_price(target_num, target_den)
}

/// `CheckableState::amounts`: `OrientedPair::smallest_amounts` for the direction.
pub fn amounts<S: U112PairState>(state: &S, sell_token: &Bytes, buy_token: &Bytes) -> Vec<BigUint> {
    state
        .oriented(sell_token < buy_token)
        .smallest_amounts()
}
