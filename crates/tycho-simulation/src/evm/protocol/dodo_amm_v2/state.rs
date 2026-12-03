use std::{any::Any, collections::HashMap};

use alloy::primitives::{aliases::U112, U256};
use num_bigint::BigUint;
use num_traits::Zero;
use ruint::UintTryFrom;
use serde::{Deserialize, Serialize};
use tycho_common::{
    dto::ProtocolStateDelta,
    models::token::Token,
    simulation::{
        errors::{SimulationError, TransitionError},
        protocol_sim::{
            Balances, GetAmountOutResult, PoolSwap, ProtocolSim, QueryPoolSwapParams,
            SwapConstraint, U256Limbs,
        },
    },
    Bytes,
};

#[cfg(feature = "proptest")]
use crate::evm::protocol::checkable::generator::{
    proptest::prelude::{prop_oneof, Strategy},
    AnyTokens, AnyUint, Case, Domain, DomainExt, StateCases,
};
use crate::evm::protocol::{
    checkable::{CheckableState, LimitKind},
    cpmm::protocol::{
        cpmm_fee, cpmm_get_amount_out, cpmm_spot_price, cpmm_swap_to_price,
        cpmm_swap_to_price_u256, ProtocolFee,
    },
    u256_num::{biguint_to_uint, u256_to_biguint},
    utils::add_fee_markup,
};

/// Gas of one swap on the pair, the larger of the two directions: 106,338 (1→0) plus 5%, rounded
/// up to the next hundred. Measured from the `swap` frame gas of the 25 latest empty-data swaps
/// per direction on Base up to block 65314935, plus the pair's account access (the 0→1 maximum
/// is 76,699, 80,600 with the margin). The executor calls `getReserves` first, so the pair is warm
/// by the swap, as in most of the measured swaps. Re-measure if the executor's call sequence
/// changes.
const SWAP_BASE_GAS: u64 = 111_700;
/// The pair's fee denominator: `feeRate` is in basis points, and `createPair` accepts 0 to 10000.
pub const FEE_PRECISION_BPS: u32 = 10_000;
const FEE_PRECISION: U256 = U256::from_limbs([FEE_PRECISION_BPS as u64, 0, 0, 0]);

/// A DODO AMM V2 pair: a Uniswap V2 pair whose fee is set per pair at creation (`feeRate`, in basis
/// points) rather than fixed at 30.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DodoAmmV2State {
    reserve0: U112,
    reserve1: U112,
    fee_bps: u32,
}

impl DodoAmmV2State {
    /// Creates a new instance of `DodoAmmV2State` with the given reserves and fee.
    ///
    /// # Arguments
    ///
    /// * `reserve0` - Reserve of token 0.
    /// * `reserve1` - Reserve of token 1.
    /// * `fee_bps` - The pair's `feeRate`, in basis points.
    ///
    /// # Errors
    ///
    /// When `fee_bps` is above 10000, which no pair can have: `createPair` reverts
    /// `UniswapV2: FEE_RATE_OVERFLOW`.
    pub fn new(reserve0: U112, reserve1: U112, fee_bps: u32) -> Result<Self, String> {
        if fee_bps > FEE_PRECISION_BPS {
            return Err(format!(
                "Fee {fee_bps} bps is above {FEE_PRECISION_BPS}, which no pair can have"
            ));
        }
        Ok(DodoAmmV2State { reserve0, reserve1, fee_bps })
    }

    /// Reserve of token 0.
    pub fn reserve0(&self) -> U112 {
        self.reserve0
    }

    /// Reserve of token 1.
    pub fn reserve1(&self) -> U112 {
        self.reserve1
    }

    /// The pair's `feeRate`, in basis points.
    pub fn fee_bps(&self) -> u32 {
        self.fee_bps
    }

    fn reserves(&self, zero_for_one: bool) -> (U112, U112) {
        if zero_for_one {
            (self.reserve0, self.reserve1)
        } else {
            (self.reserve1, self.reserve0)
        }
    }

    /// The share of the input the pair prices, `(10000 - feeRate) / 10000`. `new` keeps the fee at
    /// most 10000; a deserialized state above it saturates to a pair that keeps the whole input.
    fn protocol_fee(&self) -> ProtocolFee {
        ProtocolFee::new(U256::from(FEE_PRECISION_BPS.saturating_sub(self.fee_bps)), FEE_PRECISION)
    }

    /// What the pair pays for `amount_in`, after its fee.
    fn amount_out(
        &self,
        amount_in: U256,
        reserve_in: U256,
        reserve_out: U256,
    ) -> Result<U256, SimulationError> {
        cpmm_get_amount_out(amount_in, reserve_in, reserve_out, self.protocol_fee())
    }
}

/// Reads a reserve attribute, refusing one wider than the pair's `uint112`. The package writes
/// it as `BigInt::to_signed_bytes_be`, which prefixes a zero sign byte to a reserve whose top
/// bit is set, so leading zeros are skipped.
pub(super) fn decode_reserve(name: &str, value: &Bytes) -> Result<U112, String> {
    let magnitude = &value[value
        .iter()
        .take_while(|byte| **byte == 0)
        .count()..];
    U112::try_from_be_slice(magnitude)
        .ok_or_else(|| format!("{name} {value} does not fit the pair's uint112 reserve"))
}

#[typetag::serde]
impl ProtocolSim for DodoAmmV2State {
    fn fee(&self) -> f64 {
        cpmm_fee(self.fee_bps)
    }

    fn spot_price(&self, base: &Token, quote: &Token) -> Result<f64, SimulationError> {
        if self.fee_bps >= FEE_PRECISION_BPS {
            // The pair keeps the whole input, so no amount buys anything.
            return Err(SimulationError::InvalidInput(
                format!("Fee {} bps keeps the whole input, so nothing can be bought", self.fee_bps),
                None,
            ));
        }
        let price =
            cpmm_spot_price(base, quote, U256::from(self.reserve0), U256::from(self.reserve1))?;
        Ok(add_fee_markup(price, self.fee()))
    }

    fn get_amount_out(
        &self,
        amount_in: BigUint,
        token_in: &Token,
        token_out: &Token,
    ) -> Result<GetAmountOutResult, SimulationError> {
        let amount_in: U112 = biguint_to_uint(&amount_in)?;
        let zero2one = token_in.address < token_out.address;
        let (reserve_in, reserve_out) = self.reserves(zero2one);
        let new_reserve_in = reserve_in
            .checked_add(amount_in)
            .ok_or_else(|| {
                SimulationError::InvalidInput(
                    format!(
                        "Amount in {amount_in} takes reserve {reserve_in} past uint112, where \
                         the pair reverts"
                    ),
                    None,
                )
            })?;
        let amount_out = self.amount_out(
            U256::from(amount_in),
            U256::from(reserve_in),
            U256::from(reserve_out),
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
        let mut new_state = self.clone();
        if zero2one {
            new_state.reserve0 = new_reserve_in;
            new_state.reserve1 = new_reserve_out;
        } else {
            new_state.reserve0 = new_reserve_out;
            new_state.reserve1 = new_reserve_in;
        };
        Ok(GetAmountOutResult::new(
            u256_to_biguint(amount_out),
            BigUint::from(SWAP_BASE_GAS),
            Box::new(new_state),
        ))
    }

    fn get_limits(
        &self,
        sell_token: Bytes,
        buy_token: Bytes,
    ) -> Result<(BigUint, BigUint), SimulationError> {
        // The pair takes any input until the input reserve would pass uint112, so the limit is the
        // room left below it. A limit that buys no output is zero: output grows with input, so no
        // smaller amount buys any either.
        let (reserve_in, reserve_out) = self.reserves(sell_token < buy_token);
        // FIXME: the pair checks its token balances against uint112, not its reserves, so tokens
        // sent to it without a `sync` take up part of this room. The state holds only the reserves
        // (the package indexes `Sync` events), so with such an excess the limit is too high by it,
        // and `get_amount_out` accepts amounts the pair refuses with `UniswapV2: OVERFLOW`.
        let room = U112::MAX - reserve_in;
        if reserve_in.is_zero() || reserve_out.is_zero() || room.is_zero() {
            return Ok((BigUint::ZERO, BigUint::ZERO));
        }
        let room = U256::from(room);
        let max_out = self.amount_out(room, U256::from(reserve_in), U256::from(reserve_out))?;
        if max_out.is_zero() {
            return Ok((BigUint::ZERO, BigUint::ZERO));
        }
        Ok((u256_to_biguint(room), u256_to_biguint(max_out)))
    }

    fn delta_transition(
        &mut self,
        delta: ProtocolStateDelta,
        _tokens: &HashMap<Bytes, Token>,
        _balances: &Balances,
    ) -> Result<(), TransitionError> {
        // The package writes both reserves on every `Sync`, and nothing else changes the price.
        // A delta without either is a block that changed only balances (the decoder then sends
        // just the block number and timestamp), so it leaves the state as it is. Any other
        // attribute is ignored.
        let attributes = &delta.updated_attributes;
        let (reserve0, reserve1) = match (attributes.get("reserve0"), attributes.get("reserve1")) {
            (None, None) => return Ok(()),
            (Some(reserve0), Some(reserve1)) => (reserve0, reserve1),
            (Some(_), None) => return Err(TransitionError::MissingAttribute("reserve1".into())),
            (None, Some(_)) => return Err(TransitionError::MissingAttribute("reserve0".into())),
        };
        let reserve0 =
            decode_reserve("reserve0", reserve0).map_err(TransitionError::DecodeError)?;
        let reserve1 =
            decode_reserve("reserve1", reserve1).map_err(TransitionError::DecodeError)?;
        self.reserve0 = reserve0;
        self.reserve1 = reserve1;
        Ok(())
    }

    fn query_pool_swap(&self, params: &QueryPoolSwapParams) -> Result<PoolSwap, SimulationError> {
        match params.swap_constraint() {
            SwapConstraint::PoolTargetPrice {
                target: price,
                tolerance: _,
                min_amount_in: _,
                max_amount_in: _,
            } => {
                let zero2one = params.token_in().address < params.token_out().address;
                let (reserve_in, reserve_out) = self.reserves(zero2one);
                let (reserve_in, reserve_out) = (U256::from(reserve_in), U256::from(reserve_out));

                let (amount_in, _) =
                    cpmm_swap_to_price(reserve_in, reserve_out, price, self.protocol_fee())?;
                if amount_in.is_zero() {
                    return Ok(PoolSwap::new(
                        BigUint::ZERO,
                        BigUint::ZERO,
                        Box::new(self.clone()),
                        None,
                    ));
                }

                let res =
                    self.get_amount_out(amount_in.clone(), params.token_in(), params.token_out())?;
                Ok(PoolSwap::new(amount_in, res.amount, res.new_state, None))
            }
            SwapConstraint::TradeLimitPrice { .. } => Err(SimulationError::InvalidInput(
                "DodoAmmV2State does not support TradeLimitPrice constraint in query_pool_swap"
                    .to_string(),
                None,
            )),
        }
    }

    fn query_supply_to_price(
        &self,
        token_in: &Token,
        token_out: &Token,
        target_num: U256Limbs,
        target_den: U256Limbs,
    ) -> Result<Option<(U256Limbs, U256Limbs)>, SimulationError> {
        let (reserve_in, reserve_out) = self.reserves(token_in.address < token_out.address);
        let (reserve_in, reserve_out) = (U256::from(reserve_in), U256::from(reserve_out));
        let fee = self.protocol_fee();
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

    fn clone_box(&self) -> Box<dyn ProtocolSim> {
        Box::new(self.clone())
    }

    fn as_any(&self) -> &dyn Any {
        self
    }

    fn as_any_mut(&mut self) -> &mut dyn Any {
        self
    }

    fn eq(&self, other: &dyn ProtocolSim) -> bool {
        other
            .as_any()
            .downcast_ref::<Self>()
            .is_some_and(|other_state| self == other_state)
    }
}

impl CheckableState for DodoAmmV2State {
    /// The limit is the room left below uint112, and one unit more overflows the pair.
    fn limit_kind(&self, _sell_token: &Bytes, _buy_token: &Bytes) -> LimitKind {
        LimitKind::Hard
    }

    /// Valid when the fee is one `createPair` accepts. Any reserves are: `sync` writes the pair's
    /// token balances into its reserves whenever both fit `uint112`, and before the first mint
    /// anyone can send the pair any amounts and call it.
    fn check_valid(&self) -> Result<(), String> {
        if self.fee_bps > FEE_PRECISION_BPS {
            return Err(format!("Fee {} bps is above {FEE_PRECISION_BPS}", self.fee_bps));
        }
        Ok(())
    }

    /// The smallest input that buys any output, and one unit around it, where quoting turns from
    /// an error into a quote of 1. For an input `a`, reserves `R_in` and `R_out`, and the fee
    /// `F / P` (`(10000 - feeRate) / 10000`), the pair pays `floor(F a R_out / (P R_in + F a))`.
    /// That is at least 1 exactly when `F a (R_out - 1) >= P R_in`, so with `R_out <= 1`, or
    /// `F = 0` (a fee of 10000), no input buys any output.
    fn amounts(&self, sell_token: &Bytes, buy_token: &Bytes) -> Vec<BigUint> {
        let (reserve_in, reserve_out) = self.reserves(sell_token < buy_token);
        let (reserve_in, reserve_out) = (U256::from(reserve_in), U256::from(reserve_out));
        let fee = self.protocol_fee();
        if reserve_out <= U256::ONE || fee.numerator.is_zero() {
            return Vec::new();
        }
        // Both products fit a `U256`: the reserves are `uint112`, and `F` and `P` are at most
        // `10000`, below `2^14`.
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
}

/// Fees a pair can have, in basis points. The corners are no fee, the smallest, the common 30,
/// and the two largest; random fees are any `createPair` accepts.
#[cfg(feature = "proptest")]
#[derive(Debug, Clone, Copy)]
struct AnyFeeBps;

#[cfg(feature = "proptest")]
impl Domain for AnyFeeBps {
    type Value = u32;

    fn corners(&self) -> Vec<u32> {
        vec![0, 1, 30, FEE_PRECISION_BPS - 1, FEE_PRECISION_BPS]
    }

    fn random(&self) -> impl Strategy<Value = u32> {
        prop_oneof![0u32..=1000, 0u32..=FEE_PRECISION_BPS]
    }
}

#[cfg(feature = "proptest")]
impl StateCases for DodoAmmV2State {
    type Tokens = [Token; 2];

    /// Reserves anywhere in uint112, either of them possibly 0, at any fee a pair can have.
    fn cases() -> impl Domain<Value = Case<Self, Self::Tokens>> {
        (AnyUint, AnyUint, AnyFeeBps, AnyTokens).map(|(reserve0, reserve1, fee_bps, tokens)| Case {
            state: Self { reserve0, reserve1, fee_bps },
            tokens,
        })
    }
}

#[cfg(test)]
mod tests {
    use std::{
        collections::{HashMap, HashSet},
        str::FromStr,
    };

    use approx::assert_ulps_eq;
    use num_bigint::BigUint;
    use num_traits::One;
    use rstest::rstest;
    use tycho_common::{
        dto::ProtocolStateDelta,
        hex_bytes::Bytes,
        models::{token::Token, Chain},
        simulation::{
            errors::{SimulationError, TransitionError},
            protocol_sim::{Balances, Price, ProtocolSim},
        },
    };

    use super::*;
    use crate::evm::protocol::u256_num::biguint_to_uint;

    /// The fee-5 pair 0x4c02826fb6b8c385074ca959eea42bebee322231 on Base, at its `Sync` before
    /// block 64979499 (block 64909392).
    const GOLDEN_RESERVE0: &str = "7539105581721969097570";
    const GOLDEN_RESERVE1: &str = "3032232526433641449284424267";

    /// A state at the fee uniswap_v2 has, so the tests copied from it keep their numbers.
    fn fee_30(reserve0: U112, reserve1: U112) -> DodoAmmV2State {
        DodoAmmV2State::new(reserve0, reserve1, 30).unwrap()
    }

    fn golden(fee_bps: u32) -> DodoAmmV2State {
        DodoAmmV2State::new(
            U112::from_str(GOLDEN_RESERVE0).unwrap(),
            U112::from_str(GOLDEN_RESERVE1).unwrap(),
            fee_bps,
        )
        .unwrap()
    }

    fn token_0() -> Token {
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

    fn token_1() -> Token {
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

    fn big(value: &str) -> BigUint {
        BigUint::from_str(value).unwrap()
    }

    /// `floor(a (10000 - f) R_out / (R_in 10000 + a (10000 - f)))`, the pair's formula, in
    /// `BigUint` so it shares no code with the state.
    fn formula(amount_in: &BigUint, reserve_in: U112, reserve_out: U112, fee_bps: u32) -> BigUint {
        let with_fee = amount_in * BigUint::from(10_000 - fee_bps);
        &with_fee * BigUint::from(reserve_out) /
            (BigUint::from(reserve_in) * BigUint::from(10_000u32) + &with_fee)
    }

    /// The real swap 0x72d31a3a34a1d07c5b6a3edf7134f9e932794823575b165880e755ad6a3f0074 on Base
    /// (block 64979499): 384769192114777304869 token0 into the fee-5 pair 0x4c02826f… paid
    /// 147169743483625412082524086 token1, and its `Sync` left the reserves at the sum and the
    /// difference.
    #[test]
    fn test_golden_fee_5_swap() {
        let state = golden(5);

        let res = state
            .get_amount_out(big("384769192114777304869"), &token_0(), &token_1())
            .unwrap();

        assert_eq!(res.amount, big("147169743483625412082524086"));
        let new_state = res
            .new_state
            .as_any()
            .downcast_ref::<DodoAmmV2State>()
            .unwrap();
        assert_eq!(new_state.reserve0, U112::from_str("7923874773836746402439").unwrap());
        assert_eq!(new_state.reserve1, U112::from_str("2885062782950016037201900181").unwrap());
        assert_eq!(new_state.fee_bps(), 5);
        // At uniswap_v2's 30 bps the same swap pays less, so the fee is the pair's own.
        let at_30 = golden(30)
            .get_amount_out(big("384769192114777304869"), &token_0(), &token_1())
            .unwrap();
        assert!(at_30.amount < res.amount);
    }

    #[rstest]
    #[case::fee_1(1, "402107014355531566450066", "2485253555075270696")]
    #[case::fee_5(5, "401946176787006492653037", "2484259681838737826")]
    #[case::fee_30(30, "400940941597101270942622", "2478047968171538522")]
    #[case::fee_100(100, "398126279519091173712838", "2460655115429439928")]
    #[case::fee_1000(1000, "361937301532744018985025", "2237025571555822344")]
    fn test_get_amount_out_at_fee(
        #[case] fee_bps: u32,
        #[case] exp_zero_for_one: &str,
        #[case] exp_one_for_zero: &str,
    ) {
        let state = golden(fee_bps);
        // 1e18 token0 in, and 1e24 token1 in. The expected outputs are the formula, computed
        // outside this crate.
        let (in_0, in_1) = (big("1000000000000000000"), big("1000000000000000000000000"));

        let out_0 = state
            .get_amount_out(in_0.clone(), &token_0(), &token_1())
            .unwrap();
        let out_1 = state
            .get_amount_out(in_1.clone(), &token_1(), &token_0())
            .unwrap();

        assert_eq!(out_0.amount, big(exp_zero_for_one));
        assert_eq!(out_1.amount, big(exp_one_for_zero));
        assert_eq!(out_0.amount, formula(&in_0, state.reserve0, state.reserve1, fee_bps));
        assert_eq!(out_1.amount, formula(&in_1, state.reserve1, state.reserve0, fee_bps));
        assert_eq!(out_0.gas, BigUint::from(111_700u32));
    }

    #[test]
    fn test_get_amount_out_at_fee_10000_buys_nothing() {
        let state = golden(10_000);

        let res = state.get_amount_out(big("1000000000000000000"), &token_0(), &token_1());

        assert!(matches!(res, Err(SimulationError::InvalidInput(..))));
    }

    #[rstest]
    #[case::fee_1(1, "3032232526429238271259601400", "7539101178543944531868")]
    #[case::fee_5(5, "3032232526429236509107315330", "7539101176781793275487")]
    #[case::fee_30(30, "3032232526429225463620411864", "7539101165736312845058")]
    #[case::fee_100(100, "3032232526429194239479353236", "7539101134512190259924")]
    #[case::fee_1000(1000, "3032232526428749518498846850", "7539100689791500944090")]
    fn test_get_limits_is_hard_at_fee(
        #[case] fee_bps: u32,
        #[case] max_out_zero_for_one: &str,
        #[case] max_out_one_for_zero: &str,
    ) {
        let state = golden(fee_bps);
        // uint112 max (5192296858534827628530496329220095) minus the input reserve.
        for (token_in, token_out, max_in, max_out) in [
            (token_0(), token_1(), "5192296858527288522948774360122525", max_out_zero_for_one),
            (token_1(), token_0(), "5192293826302301194889047044795828", max_out_one_for_zero),
        ] {
            let limits = state
                .get_limits(token_in.address.clone(), token_out.address.clone())
                .unwrap();
            assert_eq!(limits, (big(max_in), big(max_out)), "fee {fee_bps}");

            let at_limit = state
                .get_amount_out(big(max_in), &token_in, &token_out)
                .unwrap();
            assert_eq!(at_limit.amount, big(max_out), "fee {fee_bps}");

            let past = state.get_amount_out(big(max_in) + 1u32, &token_in, &token_out);
            assert!(matches!(past, Err(SimulationError::InvalidInput(..))), "fee {fee_bps}");
        }
        assert_eq!(state.limit_kind(&token_0().address, &token_1().address), LimitKind::Hard);
    }

    #[test]
    fn test_get_limits_at_fee_10000_is_zero() {
        let state = golden(10_000);

        for (sell, buy) in [(token_0(), token_1()), (token_1(), token_0())] {
            let limits = state
                .get_limits(sell.address.clone(), buy.address.clone())
                .unwrap();
            assert_eq!(limits, (BigUint::ZERO, BigUint::ZERO));
            assert!(state
                .amounts(&sell.address, &buy.address)
                .is_empty());
            assert!(matches!(
                state.spot_price(&sell, &buy),
                Err(SimulationError::InvalidInput(..))
            ));
        }
    }

    #[rstest]
    #[case::fee_1(1, 1002)]
    #[case::fee_5(5, 1002)]
    #[case::fee_30(30, 1005)]
    #[case::fee_100(100, 1012)]
    #[case::fee_1000(1000, 1113)]
    fn test_get_amount_out_refuses_amount_that_buys_no_output_at_fee(
        #[case] fee_bps: u32,
        #[case] smallest: u32,
    ) {
        let state =
            DodoAmmV2State::new(U112::from(1_000_000u32), U112::from(1000u32), fee_bps).unwrap();

        let dust = state.get_amount_out(BigUint::from(smallest - 1), &token_0(), &token_1());
        assert!(matches!(dust, Err(SimulationError::InvalidInput(..))), "fee {fee_bps}");

        let bought = state
            .get_amount_out(BigUint::from(smallest), &token_0(), &token_1())
            .unwrap();
        assert_eq!(bought.amount, BigUint::one(), "fee {fee_bps}");
        assert_eq!(
            state.amounts(&token_0().address, &token_1().address),
            vec![BigUint::from(smallest + 1), BigUint::from(smallest), BigUint::from(smallest - 1)]
        );
    }

    #[test]
    fn test_new_refuses_fee_no_pair_can_have() {
        assert!(DodoAmmV2State::new(U112::ZERO, U112::ZERO, 10_000).is_ok());
        assert!(DodoAmmV2State::new(U112::ZERO, U112::ZERO, 10_001).is_err());
    }

    #[test]
    fn test_fee() {
        assert_ulps_eq!(golden(5).fee(), 0.0005);
        assert_ulps_eq!(golden(1000).fee(), 0.1);
    }

    #[rstest]
    #[case(true, 0.000823442321727627)] // 0.0008209719947624441 / 0.997
    #[case(false, 1221.7335469177287)] // 1218.0683462769755 / 0.997
    fn test_spot_price(#[case] zero_to_one: bool, #[case] exp: f64) {
        let state = fee_30(
            U112::from_str("36925554990922").unwrap(),
            U112::from_str("30314846538607556521556").unwrap(),
        );
        let usdc = Token::new(
            &Bytes::from_str("0xA0b86991c6218b36c1d19D4a2e9Eb0cE3606eB48").unwrap(),
            "USDC",
            6,
            0,
            &[Some(10_000)],
            Chain::Ethereum,
            100,
        );
        let weth = Token::new(
            &Bytes::from_str("0xC02aaA39b223FE8D0A0e5C4F27eAD9083C756Cc2").unwrap(),
            "WETH",
            18,
            0,
            &[Some(10_000)],
            Chain::Ethereum,
            100,
        );

        let res = if zero_to_one {
            state.spot_price(&usdc, &weth).unwrap()
        } else {
            state.spot_price(&weth, &usdc).unwrap()
        };

        assert_ulps_eq!(res, exp);
    }

    #[test]
    fn test_spot_price_marks_up_by_the_pair_fee() {
        let fee_free = golden(0)
            .spot_price(&token_0(), &token_1())
            .unwrap();

        let at_fee_5 = golden(5)
            .spot_price(&token_0(), &token_1())
            .unwrap();

        assert_ulps_eq!(at_fee_5, fee_free / 0.9995);
    }

    fn delta(attributes: &[(&str, u64)]) -> ProtocolStateDelta {
        ProtocolStateDelta {
            component_id: "State1".to_owned(),
            updated_attributes: attributes
                .iter()
                .map(|(name, value)| (name.to_string(), Bytes::from(value.to_be_bytes().to_vec())))
                .collect(),
            deleted_attributes: HashSet::new(),
        }
    }

    #[test]
    fn test_delta_transition() {
        let mut state = DodoAmmV2State::new(U112::from(1000u32), U112::from(1000u32), 5).unwrap();

        // The decoder adds the block number and timestamp to every delta; they are ignored.
        let res = state.delta_transition(
            delta(&[
                ("reserve0", 1500),
                ("reserve1", 2000),
                ("block_number", 64979499),
                ("block_timestamp", 1_700_000_000),
            ]),
            &HashMap::new(),
            &Balances::default(),
        );

        assert!(res.is_ok());
        assert_eq!(
            state,
            DodoAmmV2State::new(U112::from(1500u32), U112::from(2000u32), 5).unwrap()
        );
    }

    #[test]
    fn test_delta_transition_without_reserves_changes_nothing() {
        let mut state = DodoAmmV2State::new(U112::from(1000u32), U112::from(1000u32), 5).unwrap();
        let before = state.clone();

        let res = state.delta_transition(
            delta(&[("block_number", 64979499), ("block_timestamp", 1_700_000_000)]),
            &HashMap::new(),
            &Balances::default(),
        );

        assert!(res.is_ok());
        assert_eq!(state, before);
    }

    #[rstest]
    #[case::only_reserve0("reserve0", "reserve1")]
    #[case::only_reserve1("reserve1", "reserve0")]
    fn test_delta_transition_with_one_reserve_errors(#[case] present: &str, #[case] missing: &str) {
        let mut state = DodoAmmV2State::new(U112::from(1000u32), U112::from(1000u32), 5).unwrap();

        let res = state.delta_transition(
            delta(&[(present, 1500)]),
            &HashMap::new(),
            &Balances::default(),
        );

        assert!(matches!(res, Err(TransitionError::MissingAttribute(ref x)) if x == missing));
    }

    #[test]
    fn test_delta_transition_refuses_reserve_past_uint112() {
        let mut state = DodoAmmV2State::new(U112::from(1000u32), U112::from(1000u32), 5).unwrap();
        let mut too_wide = delta(&[("reserve1", 1)]);
        too_wide
            .updated_attributes
            .insert("reserve0".to_string(), Bytes::from([vec![0x01], vec![0x00; 14]].concat()));

        let res = state.delta_transition(too_wide, &HashMap::new(), &Balances::default());

        assert!(matches!(res, Err(TransitionError::DecodeError(_))));
    }

    #[rstest]
    // The smallest amount wider than uint112, which no reserve has room for.
    #[case::two_pow_112(BigUint::one() << 112)]
    #[case::two_pow_256(BigUint::one() << 256)]
    fn test_get_amount_out_refuses_amount_wider_than_uint112(#[case] amount_in: BigUint) {
        let state = fee_30(U112::ZERO, U112::from(2000u32));

        let res = state.get_amount_out(amount_in, &token_0(), &token_1());

        assert!(matches!(res, Err(SimulationError::InvalidInput(..))));
    }

    #[test]
    fn test_get_limits_is_zero_when_a_reserve_is_empty_or_full() {
        let max = U112::from_str("5192296858534827628530496329220095").unwrap();
        for (reserve0, reserve1) in [(U112::ZERO, U112::from(2000u32)), (max, U112::from(2000u32))]
        {
            let limits = fee_30(reserve0, reserve1)
                .get_limits(token_0().address, token_1().address)
                .unwrap();
            assert_eq!(limits, (BigUint::ZERO, BigUint::ZERO), "{reserve0} / {reserve1}");
        }
    }

    #[test]
    fn test_get_limits_is_zero_when_no_amount_buys_output() {
        // An output of reserve_out = 1 or more needs the whole reserve, and the pair pays less
        // than its reserve, so nothing can be bought.
        let state = fee_30(U112::from(1000u32), U112::from(1u32));

        let limits = state
            .get_limits(token_0().address, token_1().address)
            .unwrap();

        assert_eq!(limits, (BigUint::ZERO, BigUint::ZERO));
    }

    #[test]
    fn test_swap_to_price_below_spot() {
        // Pool with reserve0=2000000, reserve1=1000000
        // Current price: reserve1/reserve0 = 1000000/2000000 = 0.5 token_out per token_in
        let state = fee_30(U112::from(2_000_000u32), U112::from(1_000_000u32));

        // Target price: 2/5 = 0.4 token_out per token_in (lower than current 0.5)
        // Selling token_in decreases price from 0.5 down to 0.4
        let target_price = Price::new(BigUint::from(2u32), BigUint::from(5u32));
        let params = &QueryPoolSwapParams::new(
            token_0(),
            token_1(),
            SwapConstraint::PoolTargetPrice {
                target: target_price,
                tolerance: 0f64,
                min_amount_in: None,
                max_amount_in: None,
            },
        );
        let pool_swap = state.query_pool_swap(params).unwrap();

        // The same as uniswap_v2 at its 30 bps.
        assert_eq!(*pool_swap.amount_in(), BigUint::from(232711u32));
        assert_eq!(*pool_swap.amount_out(), BigUint::from(103947u32));
    }

    #[test]
    fn test_swap_to_price_uses_the_pair_fee() {
        let target_price = Price::new(BigUint::from(2u32), BigUint::from(5u32));
        let query = |fee_bps| {
            DodoAmmV2State::new(U112::from(2_000_000u32), U112::from(1_000_000u32), fee_bps)
                .unwrap()
                .query_pool_swap(&QueryPoolSwapParams::new(
                    token_0(),
                    token_1(),
                    SwapConstraint::PoolTargetPrice {
                        target: target_price.clone(),
                        tolerance: 0f64,
                        min_amount_in: None,
                        max_amount_in: None,
                    },
                ))
                .unwrap()
        };

        // The target is a price after the fee, and a lower fee starts the pair's price after it
        // higher, so more input is needed to bring it down to the target.
        assert!(query(5).amount_in() > query(30).amount_in());
        assert!(query(30).amount_in() > query(1000).amount_in());
    }

    #[test]
    fn test_swap_to_price_unreachable() {
        let state = fee_30(U112::from(2_000_000u32), U112::from(1_000_000u32));
        // Selling token_in decreases pool price, so 1.0 cannot be reached from 0.5.
        let target_price = Price::new(BigUint::from(1u32), BigUint::from(1u32));

        let result = state.query_pool_swap(&QueryPoolSwapParams::new(
            token_0(),
            token_1(),
            SwapConstraint::PoolTargetPrice {
                target: target_price,
                tolerance: 0f64,
                min_amount_in: None,
                max_amount_in: None,
            },
        ));

        assert!(result.is_err(), "Should return error when target price is unreachable");
    }

    #[rstest]
    #[case::fee_5(5)]
    #[case::fee_30(30)]
    #[case::fee_1000(1000)]
    fn test_swap_to_price_at_spot_price_is_zero(#[case] fee_bps: u32) {
        let state =
            DodoAmmV2State::new(U112::from(2_000_000u32), U112::from(1_000_000u32), fee_bps)
                .unwrap();
        // The marginal price after the fee: (10000 - f) * reserve_out / (10000 * reserve_in).
        let spot_price_num = U256::from(1_000_000u32) * U256::from(10_000 - fee_bps);
        let spot_price_den = U256::from(2_000_000u32) * FEE_PRECISION;
        let target_price =
            Price::new(u256_to_biguint(spot_price_num), u256_to_biguint(spot_price_den));

        let pool_swap = state
            .query_pool_swap(&QueryPoolSwapParams::new(
                token_0(),
                token_1(),
                SwapConstraint::PoolTargetPrice {
                    target: target_price,
                    tolerance: 0f64,
                    min_amount_in: None,
                    max_amount_in: None,
                },
            ))
            .unwrap();

        assert_eq!(*pool_swap.amount_in(), BigUint::ZERO);
        assert_eq!(*pool_swap.amount_out(), BigUint::ZERO);
    }

    #[rstest]
    #[case::fee_5(5)]
    #[case::fee_30(30)]
    #[case::fee_1000(1000)]
    fn test_query_supply_to_price_matches_get_amount_out(#[case] fee_bps: u32) {
        let state = golden(fee_bps);
        // 80% of the current reserve price, token1 per token0: below the price after even the
        // 10% fee, so reachable at every fee here.
        let target_num = U256::from(state.reserve1) * U256::from(8u32);
        let target_den = U256::from(state.reserve0) * U256::from(10u32);

        let (amount_in, amount_out) = state
            .query_supply_to_price(
                &token_0(),
                &token_1(),
                *target_num.as_limbs(),
                *target_den.as_limbs(),
            )
            .unwrap()
            .unwrap();

        let quote = state
            .get_amount_out(u256_to_biguint(U256::from_limbs(amount_in)), &token_0(), &token_1())
            .unwrap();
        assert_eq!(biguint_to_uint::<256, 4>(&quote.amount).unwrap(), U256::from_limbs(amount_out));
    }
}
