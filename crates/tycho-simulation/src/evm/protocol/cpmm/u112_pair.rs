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
    dto::ProtocolStateDelta,
    models::token::Token,
    simulation::{
        errors::{SimulationError, TransitionError},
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

/// Reads a reserve attribute, refusing one wider than the pair's `uint112`. The
/// `ethereum-uniswap-v2` Substreams package's `map_pool_events` writes it as
/// `BigInt::to_signed_bytes_be`, which prefixes a zero sign byte to a reserve whose top bit is set,
/// so leading zeros are skipped.
fn decode_reserve(name: &str, value: &Bytes) -> Result<U112, String> {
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
    /// - `InvalidInput` when `amount_in` is zero.
    /// - `RecoverableError` when either reserve is zero.
    /// - `InvalidInput` when the input reserve would pass uint112, where the pair reverts
    ///   `UniswapV2: OVERFLOW`, or when the output is zero, where it reverts `UniswapV2:
    ///   INSUFFICIENT_OUTPUT_AMOUNT`.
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
        // (`map_pool_events` indexes `Sync` events), so with such an excess the limit is too high
        // by it, and `get_amount_out` accepts amounts the pair refuses with `UniswapV2: OVERFLOW`.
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
    /// its output. If that input would take the input reserve past `U112::MAX`, it is capped at
    /// `U112::MAX - reserve_in`, where the price stays above the target. `None` when the target is
    /// above the current price, the input reserve is already at `U112::MAX`, or the input buys no
    /// output.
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
        ) else {
            return Ok(None);
        };
        // The pair reverts if the new input reserve exceeds `U112::MAX`.
        let amount_in = amount_in.min(U256::from(U112::MAX - self.reserve_in));
        if amount_in.is_zero() {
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
    /// - `FatalError` when either reserve is zero.
    /// - `InvalidInput` when the pair's price is already past `price`, which selling the input only
    ///   moves further away from.
    /// - The errors of the constant-product math on the price.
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

/// `ProtocolSim::delta_transition`: the reserves the delta carries. `map_pool_events` writes both
/// on every `Sync`, and nothing else changes the pair's price, so any other attribute is ignored.
///
/// # Errors
///
/// `MissingAttribute` when the delta lacks either reserve, and `DecodeError` when one does not fit
/// `uint112`.
pub fn delta_transition<S: U112PairState>(
    state: &mut S,
    delta: &ProtocolStateDelta,
) -> Result<(), TransitionError> {
    let reserve = |name: &str| {
        let value = delta
            .updated_attributes
            .get(name)
            .ok_or_else(|| TransitionError::MissingAttribute(name.to_string()))?;
        decode_reserve(name, value).map_err(TransitionError::DecodeError)
    };
    let (reserve0, reserve1) = (reserve("reserve0")?, reserve("reserve1")?);
    state.set_reserves(reserve0, reserve1);
    Ok(())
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
/// pair is already at is a swap of zero; one it is already past is an `InvalidInput`, from
/// `OrientedPair::swap_to_price`.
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

/// The two tokens of a pair the u112 pair states' tests trade: token 0 has the lower address.
#[cfg(test)]
pub mod test_tokens {
    use std::str::FromStr;

    use tycho_common::{
        models::{token::Token, Chain},
        Bytes,
    };

    pub fn token_0() -> Token {
        Token::new(
            &Bytes::from_str("0x0000000000000000000000000000000000000000").unwrap(),
            "T0",
            18,
            0,
            &[Some(10_000)],
            Chain::Ethereum,
            100,
        )
    }

    pub fn token_1() -> Token {
        Token::new(
            &Bytes::from_str("0x0000000000000000000000000000000000000001").unwrap(),
            "T1",
            18,
            0,
            &[Some(10_000)],
            Chain::Ethereum,
            100,
        )
    }
}

/// The functions above, run on a `UniswapV2State`, whose fee is 30 bps.
#[cfg(test)]
mod tests {
    use std::str::FromStr;

    use num_traits::One;
    use rstest::rstest;

    use super::{
        test_tokens::{token_0, token_1},
        *,
    };
    use crate::evm::protocol::uniswap_v2::state::UniswapV2State;

    fn pool_target_price(target: Price) -> QueryPoolSwapParams {
        QueryPoolSwapParams::new(
            token_0(),
            token_1(),
            SwapConstraint::PoolTargetPrice {
                target,
                tolerance: 0f64,
                min_amount_in: None,
                max_amount_in: None,
            },
        )
    }

    fn reserve_attributes(reserve0: Vec<u8>) -> HashMap<String, Bytes> {
        HashMap::from([("reserve0".to_string(), Bytes::from(reserve0))])
    }

    #[rstest]
    #[case::zero(vec![0x00], "0")]
    #[case::zero_word(vec![0x00; 32], "0")]
    // 2^112 - 1 as to_signed_bytes_be writes it: a zero sign byte, then 14 bytes of 0xff.
    #[case::uint112_max_with_sign_byte(
        [vec![0x00], vec![0xff; 14]].concat(),
        "5192296858534827628530496329220095"
    )]
    #[case::zero_padded_word([vec![0x00; 29], vec![0x01, 0x00, 0x00]].concat(), "65536")]
    fn test_snapshot_reserve_reads_reserve(#[case] reserve0: Vec<u8>, #[case] expected: &str) {
        let reserve = snapshot_reserve(&reserve_attributes(reserve0), "reserve0").unwrap();

        assert_eq!(reserve, U112::from_str(expected).unwrap());
    }

    #[rstest]
    // 2^112: 0x01 followed by 14 zero bytes.
    #[case::past_uint112(
        [vec![0x01], vec![0x00; 14]].concat(),
        "reserve0 0x010000000000000000000000000000 does not fit the pair's uint112 reserve"
    )]
    // 2^256: 0x01 followed by 32 zero bytes.
    #[case::past_uint256(
        [vec![0x01], vec![0x00; 32]].concat(),
        "reserve0 0x010000000000000000000000000000000000000000000000000000000000000000 does not fit \
         the pair's uint112 reserve"
    )]
    fn test_snapshot_reserve_refuses_reserve_the_pair_cannot_store(
        #[case] reserve0: Vec<u8>,
        #[case] message: &str,
    ) {
        let result = snapshot_reserve(&reserve_attributes(reserve0), "reserve0");

        assert!(
            matches!(&result, Err(InvalidSnapshotError::ValueError(e)) if e == message),
            "{result:?}"
        );
    }

    #[test]
    fn test_snapshot_reserve_missing_attribute() {
        let result = snapshot_reserve(&reserve_attributes(vec![0x01]), "reserve1");

        assert!(
            matches!(&result, Err(InvalidSnapshotError::MissingAttribute(name)) if name == "reserve1"),
            "{result:?}"
        );
    }

    #[rstest]
    // The smallest amount wider than uint112, which no reserve has room for.
    #[case::two_pow_112(BigUint::one() << 112)]
    #[case::two_pow_256(BigUint::one() << 256)]
    fn test_get_amount_out_refuses_amount_wider_than_uint112(#[case] amount_in: BigUint) {
        let state = UniswapV2State::new(U112::ZERO, U112::from(2000u32));

        let res = get_amount_out(&state, &amount_in, &token_0(), &token_1());

        assert!(matches!(res, Err(SimulationError::InvalidInput(..))));
    }

    #[test]
    fn test_get_limits_is_zero_when_a_reserve_is_empty_or_full() {
        let max = U112::from_str("5192296858534827628530496329220095").unwrap();
        for (reserve0, reserve1) in [(U112::ZERO, U112::from(2000u32)), (max, U112::from(2000u32))]
        {
            let state = UniswapV2State::new(reserve0, reserve1);

            let limits = get_limits(&state, &token_0().address, &token_1().address).unwrap();

            assert_eq!(limits, (BigUint::ZERO, BigUint::ZERO), "{reserve0} / {reserve1}");
        }
    }

    #[test]
    fn test_get_limits_is_zero_when_no_amount_buys_output() {
        // An output of reserve_out = 1 or more needs the whole reserve, and the pair pays less
        // than its reserve, so nothing can be bought.
        let state = UniswapV2State::new(U112::from(1000u32), U112::from(1u32));

        let limits = get_limits(&state, &token_0().address, &token_1().address).unwrap();

        assert_eq!(limits, (BigUint::ZERO, BigUint::ZERO));
    }

    #[test]
    fn test_swap_to_price_below_spot() {
        // Price: reserve1 / reserve0 = 1000000 / 2000000 = 0.5 token 1 per token 0. Selling token
        // 0 lowers it, down to the target of 2 / 5 = 0.4.
        let state = UniswapV2State::new(U112::from(2_000_000u32), U112::from(1_000_000u32));
        let target_price = Price::new(BigUint::from(2u32), BigUint::from(5u32));

        let pool_swap = query_pool_swap(&state, &pool_target_price(target_price)).unwrap();

        assert_eq!(*pool_swap.amount_in(), BigUint::from(232711u32));
        assert_eq!(*pool_swap.amount_out(), BigUint::from(103947u32));
        // At a price of 0.4, reserve0 / reserve1 is 2.5, up to the fee and rounding.
        let new_state = pool_swap
            .new_state()
            .as_any()
            .downcast_ref::<UniswapV2State>()
            .unwrap();
        let new_reserve_ratio =
            new_state.reserve0.to::<u128>() as f64 / new_state.reserve1.to::<u128>() as f64;
        assert!(
            (new_reserve_ratio - 2.5).abs() < 0.01,
            "New reserve ratio {new_reserve_ratio} should be close to 2.5"
        );
    }

    #[test]
    fn test_swap_to_price_unreachable() {
        // Selling token 0 lowers the price of 0.5 token 1 per token 0, so it never reaches 1.
        let state = UniswapV2State::new(U112::from(2_000_000u32), U112::from(1_000_000u32));
        let target_price = Price::new(BigUint::from(1u32), BigUint::from(1u32));

        let result = query_pool_swap(&state, &pool_target_price(target_price));

        assert!(
            matches!(
                &result,
                Err(SimulationError::InvalidInput(msg, None))
                    if msg == "Target price is unreachable (already below current spot price)"
            ),
            "{result:?}"
        );
    }

    #[rstest]
    // Starting from a reserve of 2^111, reaching 2^-60 would take the input reserve past
    // `U112::MAX`. The input is capped at a = 2^111 - 1, which buys
    // floor(a * 9970 * 10^18 / (2^111 * 10000 + a * 9970)).
    #[case::reserve_below_max(
        U112::from(1u8) << 111,
        Some(("2596148429267413814265248164610047", "499248873309964947"))
    )]
    #[case::reserve_at_max(U112::MAX, None)]
    fn test_query_supply_to_price_past_uint112(
        #[case] reserve0: U112,
        #[case] expected: Option<(&str, &str)>,
    ) {
        let state = UniswapV2State::new(reserve0, U112::from(10u64.pow(18)));
        let target_den = U256::from(1u64) << 60usize;
        let expected = expected.map(|(amount_in, amount_out)| {
            (
                *U256::from_str(amount_in)
                    .unwrap()
                    .as_limbs(),
                *U256::from_str(amount_out)
                    .unwrap()
                    .as_limbs(),
            )
        });

        let supply = query_supply_to_price(
            &state,
            &token_0(),
            &token_1(),
            *U256::from(1u64).as_limbs(),
            *target_den.as_limbs(),
        )
        .unwrap();

        assert_eq!(supply, expected);
    }

    fn delta(attributes: &[(&str, Bytes)]) -> ProtocolStateDelta {
        ProtocolStateDelta {
            component_id: "State1".to_owned(),
            updated_attributes: attributes
                .iter()
                .map(|(name, value)| (name.to_string(), value.clone()))
                .collect(),
            deleted_attributes: Default::default(),
        }
    }

    #[test]
    fn test_delta_transition_sets_the_reserves() {
        let mut state = UniswapV2State::new(U112::from(1000u32), U112::from(1000u32));

        // The decoder adds the block number and timestamp to every delta; they are ignored.
        delta_transition(
            &mut state,
            &delta(&[
                ("reserve0", Bytes::from(1500u64.to_be_bytes().to_vec())),
                ("reserve1", Bytes::from(2000u64.to_be_bytes().to_vec())),
                ("block_number", Bytes::from(64979499u64.to_be_bytes().to_vec())),
                ("block_timestamp", Bytes::from(1_700_000_000u64.to_be_bytes().to_vec())),
            ]),
        )
        .unwrap();

        assert_eq!(state, UniswapV2State::new(U112::from(1500u32), U112::from(2000u32)));
    }

    #[rstest]
    #[case::only_reserve0(&["reserve0"], "reserve1")]
    #[case::only_reserve1(&["reserve1"], "reserve0")]
    #[case::neither(&["block_number"], "reserve0")]
    fn test_delta_transition_without_a_reserve_errors(
        #[case] names: &[&str],
        #[case] missing: &str,
    ) {
        let mut state = UniswapV2State::new(U112::from(1000u32), U112::from(1000u32));
        let attributes: Vec<_> = names
            .iter()
            .map(|name| (*name, Bytes::from(1500u64.to_be_bytes().to_vec())))
            .collect();

        let res = delta_transition(&mut state, &delta(&attributes));

        assert!(
            matches!(&res, Err(TransitionError::MissingAttribute(x)) if x == missing),
            "{res:?}"
        );
        assert_eq!(state, UniswapV2State::new(U112::from(1000u32), U112::from(1000u32)));
    }

    #[test]
    fn test_delta_transition_refuses_reserve_past_uint112() {
        let mut state = UniswapV2State::new(U112::from(1000u32), U112::from(1000u32));
        // 2^112: 0x01 followed by 14 zero bytes.
        let too_wide = delta(&[
            ("reserve0", Bytes::from([vec![0x01], vec![0x00; 14]].concat())),
            ("reserve1", Bytes::from(vec![0x01])),
        ]);

        let res = delta_transition(&mut state, &too_wide);

        assert!(
            matches!(
                &res,
                Err(TransitionError::DecodeError(msg))
                    if msg == "reserve0 0x010000000000000000000000000000 does not fit the pair's uint112 reserve"
            ),
            "{res:?}"
        );
    }
}
