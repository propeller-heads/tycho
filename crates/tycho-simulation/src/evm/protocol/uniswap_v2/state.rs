use std::{any::Any, collections::HashMap};

use alloy::primitives::{aliases::U112, U256};
use num_bigint::BigUint;
use serde::{Deserialize, Serialize};
use tycho_common::{
    dto::ProtocolStateDelta,
    models::token::Token,
    simulation::{
        errors::{SimulationError, TransitionError},
        protocol_sim::{
            Balances, GetAmountOutResult, PoolSwap, ProtocolSim, QueryPoolSwapParams, U256Limbs,
        },
    },
    Bytes,
};

#[cfg(feature = "proptest")]
use crate::evm::protocol::checkable::generator::{
    AnyTokens, AnyUint, Case, Domain, DomainExt, StateCases,
};
use crate::evm::protocol::{
    checkable::{CheckableState, LimitKind},
    cpmm::{
        protocol::{cpmm_fee, cpmm_spot_price, ProtocolFee},
        u112_pair::{self, U112PairState},
    },
    utils::add_fee_markup,
};

const SWAP_BASE_GAS: u64 = 90_000;
const UNISWAP_V2_FEE_BPS: u32 = 30; // 0.3% fee
const FEE_PRECISION: U256 = U256::from_limbs([10000, 0, 0, 0]);
const FEE_NUMERATOR: U256 = U256::from_limbs([9970, 0, 0, 0]);

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct UniswapV2State {
    pub reserve0: U112,
    pub reserve1: U112,
}

impl UniswapV2State {
    /// Creates a new instance of `UniswapV2State` with the given reserves.
    ///
    /// # Arguments
    ///
    /// * `reserve0` - Reserve of token 0.
    /// * `reserve1` - Reserve of token 1.
    pub fn new(reserve0: U112, reserve1: U112) -> Self {
        UniswapV2State { reserve0, reserve1 }
    }
}

impl U112PairState for UniswapV2State {
    const NAME: &'static str = "UniswapV2State";

    fn swap_gas(&self) -> u64 {
        SWAP_BASE_GAS
    }

    fn reserves(&self) -> (U112, U112) {
        (self.reserve0, self.reserve1)
    }

    fn set_reserves(&mut self, reserve0: U112, reserve1: U112) {
        self.reserve0 = reserve0;
        self.reserve1 = reserve1;
    }

    /// The share of the input the pair prices: `FEE_NUMERATOR / FEE_PRECISION`.
    fn protocol_fee(&self) -> ProtocolFee {
        ProtocolFee::new(FEE_NUMERATOR, FEE_PRECISION)
    }
}

#[typetag::serde]
impl ProtocolSim for UniswapV2State {
    fn fee(&self) -> f64 {
        cpmm_fee(UNISWAP_V2_FEE_BPS)
    }

    fn spot_price(&self, base: &Token, quote: &Token) -> Result<f64, SimulationError> {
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
        u112_pair::get_amount_out(self, &amount_in, token_in, token_out)
    }

    fn get_limits(
        &self,
        sell_token: Bytes,
        buy_token: Bytes,
    ) -> Result<(BigUint, BigUint), SimulationError> {
        u112_pair::get_limits(self, &sell_token, &buy_token)
    }

    fn delta_transition(
        &mut self,
        delta: ProtocolStateDelta,
        _tokens: &HashMap<Bytes, Token>,
        _balances: &Balances,
    ) -> Result<(), TransitionError> {
        u112_pair::delta_transition(self, &delta)
    }

    fn query_pool_swap(&self, params: &QueryPoolSwapParams) -> Result<PoolSwap, SimulationError> {
        u112_pair::query_pool_swap(self, params)
    }

    fn query_supply_to_price(
        &self,
        token_in: &Token,
        token_out: &Token,
        target_num: U256Limbs,
        target_den: U256Limbs,
    ) -> Result<Option<(U256Limbs, U256Limbs)>, SimulationError> {
        u112_pair::query_supply_to_price(self, token_in, token_out, target_num, target_den)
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
        if let Some(other_state) = other.as_any().downcast_ref::<Self>() {
            let (self_reserve0, self_reserve1) = (self.reserve0, self.reserve1);
            let (other_reserve0, other_reserve1) = (other_state.reserve0, other_state.reserve1);
            self_reserve0 == other_reserve0 &&
                self_reserve1 == other_reserve1 &&
                self.fee() == other_state.fee()
        } else {
            false
        }
    }
}

impl CheckableState for UniswapV2State {
    /// The limit is the room left below uint112, and one unit more overflows the pair.
    fn limit_kind(&self, _sell_token: &Bytes, _buy_token: &Bytes) -> LimitKind {
        LimitKind::Hard
    }

    /// Always valid: `sync` writes the pair's token balances into its reserves whenever both fit
    /// `uint112`, and before the first mint anyone can send the pair any amounts and call it.
    fn check_valid(&self) -> Result<(), String> {
        Ok(())
    }

    /// The smallest input that buys any output, and one unit around it, where quoting turns from
    /// an error into a quote of 1. Empty when the output reserve is at most 1, where no input buys
    /// any output.
    fn amounts(&self, sell_token: &Bytes, buy_token: &Bytes) -> Vec<BigUint> {
        u112_pair::amounts(self, sell_token, buy_token)
    }
}

#[cfg(feature = "proptest")]
impl StateCases for UniswapV2State {
    type Tokens = [Token; 2];

    /// Reserves anywhere in uint112, either of them possibly 0.
    fn cases() -> impl Domain<Value = Case<Self, Self::Tokens>> {
        (AnyUint, AnyUint, AnyTokens).map(|(reserve0, reserve1, tokens)| Case {
            state: Self::new(reserve0, reserve1),
            tokens,
        })
    }
}

#[cfg(test)]
mod tests {
    use std::str::FromStr;

    use approx::assert_ulps_eq;
    use num_bigint::BigUint;
    use rstest::rstest;
    use tycho_common::{
        hex_bytes::Bytes,
        models::{token::Token, Chain},
        simulation::{
            errors::SimulationError,
            protocol_sim::{Price, ProtocolSim, SwapConstraint},
        },
    };

    use super::*;
    use crate::evm::protocol::{
        cpmm::u112_pair::test_tokens::{token_0, token_1},
        u256_num::{biguint_to_uint, u256_to_biguint},
    };

    #[rstest]
    #[case::same_dec(
        U112::from_str("6770398782322527849696614").unwrap(),
        U112::from_str("5124813135806900540214").unwrap(),
        18,
        18,
    BigUint::from_str("10000000000000000000000").unwrap(),
    BigUint::from_str("7535635391574243447").unwrap()
    )]
    #[case::diff_dec(
        U112::from_str("33372357002392258830279").unwrap(),
        U112::from_str("43356945776493").unwrap(),
        18,
        6,
    BigUint::from_str("10000000000000000000").unwrap(),
    BigUint::from_str("12949029867").unwrap()
    )]
    fn test_get_amount_out(
        #[case] r0: U112,
        #[case] r1: U112,
        #[case] token_0_decimals: u32,
        #[case] token_1_decimals: u32,
        #[case] amount_in: BigUint,
        #[case] exp: BigUint,
    ) {
        let t0 = Token::new(
            &Bytes::from_str("0x0000000000000000000000000000000000000000").unwrap(),
            "T0",
            token_0_decimals,
            0,
            &[Some(10_000)],
            Chain::Ethereum,
            100,
        );
        let t1 = Token::new(
            &Bytes::from_str("0x0000000000000000000000000000000000000001").unwrap(),
            "T0",
            token_1_decimals,
            0,
            &[Some(10_000)],
            Chain::Ethereum,
            100,
        );
        let state = UniswapV2State::new(r0, r1);

        let res = state
            .get_amount_out(amount_in.clone(), &t0, &t1)
            .unwrap();

        assert_eq!(res.amount, exp);
        let new_state = res
            .new_state
            .as_any()
            .downcast_ref::<UniswapV2State>()
            .unwrap();
        assert_eq!(new_state.reserve0, r0 + biguint_to_uint(&amount_in).unwrap());
        assert_eq!(new_state.reserve1, r1 - biguint_to_uint(&exp).unwrap());
        // Assert that the old state is unchanged
        assert_eq!(state.reserve0, r0);
        assert_eq!(state.reserve1, r1);
    }

    #[rstest]
    #[case(true, 0.000823442321727627)] // 0.0008209719947624441 / 0.997
    #[case(false, 1221.7335469177287)] // 1218.0683462769755 / 0.997
    fn test_spot_price(#[case] zero_to_one: bool, #[case] exp: f64) {
        let state = UniswapV2State::new(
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
    fn test_fee() {
        let state = UniswapV2State::new(
            U112::from_str("36925554990922").unwrap(),
            U112::from_str("30314846538607556521556").unwrap(),
        );

        let res = state.fee();

        assert_ulps_eq!(res, 0.003);
    }

    #[test]
    fn test_get_amount_out_refuses_reserve_past_uint112() {
        // uint112 max is 5192296858534827628530496329220095; 1000 units of room are left.
        let state = UniswapV2State::new(
            U112::from_str("5192296858534827628530496329219095").unwrap(),
            U112::from_str("2596148429267413814265248164610048").unwrap(),
        );

        // floor(1000 * 9970 * 2^111 / (reserve0 * 10000 + 1000 * 9970))
        //   = floor(25883599839796115728224524201162178560000
        //           / 51922968585348276285304963292200920000) = 498
        let at_room = state
            .get_amount_out(BigUint::from(1000u32), &token_0(), &token_1())
            .unwrap();
        assert_eq!(at_room.amount, BigUint::from(498u32));

        let past_room = state.get_amount_out(BigUint::from(1001u32), &token_0(), &token_1());
        assert!(matches!(past_room, Err(SimulationError::InvalidInput(..))));
    }

    #[test]
    fn test_get_limits_is_room_below_uint112() {
        let state = UniswapV2State::new(U112::from(1000u32), U112::from(2000u32));

        // uint112 max is 5192296858534827628530496329220095.
        // token 0 -> token 1, reserve_in = 1000, reserve_out = 2000:
        // max_in = uint112 max - 1000 = 5192296858534827628530496329219095
        // max_out = floor(max_in * 9970 * 2000 / (1000 * 10000 + max_in * 9970))
        //         = floor(103534399359184462912898096804628754300000
        //                 / 51767199679592231456449048402324377150) = 1999
        let max_in = BigUint::from_str("5192296858534827628530496329219095").unwrap();
        let limits = state
            .get_limits(token_0().address, token_1().address)
            .unwrap();
        assert_eq!(limits, (max_in.clone(), BigUint::from(1999u32)));
        let quote = state
            .get_amount_out(max_in.clone(), &token_0(), &token_1())
            .unwrap();
        assert_eq!(quote.amount, BigUint::from(1999u32));
        let past = state.get_amount_out(max_in + 1u32, &token_0(), &token_1());
        assert!(matches!(past, Err(SimulationError::InvalidInput(..))));

        // token 1 -> token 0, reserve_in = 2000, reserve_out = 1000:
        // max_in = uint112 max - 2000 = 5192296858534827628530496329218095
        // max_out = floor(max_in * 9970 * 1000 / (2000 * 10000 + max_in * 9970))
        //         = floor(51767199679592231456449048402304407150000
        //                 / 51767199679592231456449048402324407150) = 999
        let max_in = BigUint::from_str("5192296858534827628530496329218095").unwrap();
        let limits = state
            .get_limits(token_1().address, token_0().address)
            .unwrap();
        assert_eq!(limits, (max_in.clone(), BigUint::from(999u32)));
        let past = state.get_amount_out(max_in + 1u32, &token_1(), &token_0());
        assert!(matches!(past, Err(SimulationError::InvalidInput(..))));
    }

    #[test]
    fn test_get_amount_out_refuses_amount_that_buys_no_output() {
        let state = UniswapV2State::new(U112::from(1_000_000u32), U112::from(1000u32));

        // floor(1004 * 997 * 1000 / (1_000_000 * 1000 + 1004 * 997))
        //   = floor(1_000_988_000 / 1_001_000_988) = 0
        let dust = state.get_amount_out(BigUint::from(1004u32), &token_0(), &token_1());
        assert!(matches!(dust, Err(SimulationError::InvalidInput(..))));

        // floor(1005 * 997 * 1000 / (1_000_000 * 1000 + 1005 * 997))
        //   = floor(1_001_985_000 / 1_001_001_985) = 1
        let smallest = state
            .get_amount_out(BigUint::from(1005u32), &token_0(), &token_1())
            .unwrap();
        assert_eq!(smallest.amount, BigUint::from(1u32));
    }

    #[test]
    fn test_swap_to_price_at_spot_price() {
        let state = UniswapV2State::new(U112::from(2_000_000u32), U112::from(1_000_000u32));

        let token_in = token_0();
        let token_out = token_1();

        // Calculate spot price with fee (token_out/token_in):
        // Marginal price = (FEE_NUMERATOR * reserve_out) / (FEE_PRECISION * reserve_in)
        let spot_price_num = U256::from(1_000_000u32) * FEE_NUMERATOR;
        let spot_price_den = U256::from(2_000_000u32) * FEE_PRECISION;

        let target_price =
            Price::new(u256_to_biguint(spot_price_num), u256_to_biguint(spot_price_den));

        let pool_swap = state
            .query_pool_swap(&QueryPoolSwapParams::new(
                token_in,
                token_out,
                SwapConstraint::PoolTargetPrice {
                    target: target_price,
                    tolerance: 0f64,
                    min_amount_in: None,
                    max_amount_in: None,
                },
            ))
            .unwrap();

        // At exact spot price, we should return zero amount
        assert_eq!(
            *pool_swap.amount_in(),
            BigUint::ZERO,
            "At spot price should require zero input amount"
        );
        assert_eq!(
            *pool_swap.amount_out(),
            BigUint::ZERO,
            "At spot price should return zero output amount"
        );
    }

    #[test]
    fn test_swap_to_price_slightly_below_spot() {
        let state = UniswapV2State::new(U112::from(2_000_000u32), U112::from(1_000_000u32));

        let token_in = token_0();
        let token_out = token_1();

        // Calculate spot price with fee and subtract small amount to move slightly below
        // Current spot (token_out/token_in with fees): (FEE_NUMERATOR * reserve_out) /
        // (FEE_PRECISION * reserve_in) Target: slightly below current spot (multiply numerator by
        // 99999/100000)
        let spot_price_num = U256::from(1_000_000u32) * FEE_NUMERATOR * U256::from(99_999u32);
        let spot_price_den = U256::from(2_000_000u32) * FEE_PRECISION * U256::from(100_000u32);

        let target_price =
            Price::new(u256_to_biguint(spot_price_num), u256_to_biguint(spot_price_den));

        let pool_swap = state
            .query_pool_swap(&QueryPoolSwapParams::new(
                token_in,
                token_out,
                SwapConstraint::PoolTargetPrice {
                    target: target_price,
                    tolerance: 0f64,
                    min_amount_in: None,
                    max_amount_in: None,
                },
            ))
            .unwrap();

        assert!(
            *pool_swap.amount_in() > BigUint::ZERO,
            "Should return non-zero amount for target slightly below spot"
        );
    }

    #[test]
    fn test_swap_to_price_large_pool() {
        // Test with realistic large reserves
        let state = UniswapV2State::new(
            U112::from_str("6770398782322527849696614").unwrap(),
            U112::from_str("5124813135806900540214").unwrap(),
        );

        let token_in = token_0();
        let token_out = token_1();

        // Current price (token_out/token_in) = reserve1/reserve0
        // To target a slightly lower price (move price down 10%), we can use:
        // target_price = (reserve1 * 9) / (reserve0 * 10)
        // This avoids floating point precision issues with large numbers
        let price_numerator = BigUint::from(state.reserve1) * BigUint::from(9u32);
        let price_denominator = BigUint::from(state.reserve0) * BigUint::from(10u32);

        let target_price = Price::new(price_numerator, price_denominator);

        let pool_swap = state
            .query_pool_swap(&QueryPoolSwapParams::new(
                token_in,
                token_out,
                SwapConstraint::PoolTargetPrice {
                    target: target_price,
                    tolerance: 0f64,
                    min_amount_in: None,
                    max_amount_in: None,
                },
            ))
            .unwrap();

        assert!(pool_swap.amount_in().clone() > BigUint::ZERO, "Should require some input amount");
        assert!(pool_swap.amount_out().clone() > BigUint::ZERO, "Should get some output");
    }

    #[test]
    fn test_swap_to_price_basic() {
        let state = UniswapV2State::new(U112::from(1_000_000u32), U112::from(2_000_000u32));

        let token_in = token_0();
        let token_out = token_1();

        let target_price = Price::new(BigUint::from(2u32), BigUint::from(3u32));

        let pool_swap = state
            .query_pool_swap(&QueryPoolSwapParams::new(
                token_in,
                token_out,
                SwapConstraint::PoolTargetPrice {
                    target: target_price,
                    tolerance: 0f64,
                    min_amount_in: None,
                    max_amount_in: None,
                },
            ))
            .unwrap();
        assert!(*pool_swap.amount_in() > BigUint::ZERO, "Amount in should be non-zero");
        assert!(*pool_swap.amount_out() > BigUint::ZERO, "Amount out should be non-zero");
    }

    #[test]
    fn test_swap_to_price_validates_actual_output() {
        // Test that query_supply validates actual_output >= expected_output
        let state = UniswapV2State::new(
            U112::from(1_000_000u128) * U112::from(1_000_000_000_000_000_000u128),
            U112::from(2_000_000u128) * U112::from(1_000_000_000_000_000_000u128),
        );

        let token_in = token_0();
        let token_out = token_1();

        // Current pool price: 2M/1M = 2.0 token_out per token_in
        // Target: slightly lower (e.g., 1.95:1 = 1_950_000/1_000_000)
        // This is reachable by selling token_in
        let target_price = Price::new(BigUint::from(1_950_000u128), BigUint::from(1_000_000u128));

        let pool_swap = state
            .query_pool_swap(&QueryPoolSwapParams::new(
                token_in,
                token_out,
                SwapConstraint::PoolTargetPrice {
                    target: target_price,
                    tolerance: 0f64,
                    min_amount_in: None,
                    max_amount_in: None,
                },
            ))
            .unwrap();
        assert!(
            *pool_swap.amount_out() > BigUint::ZERO,
            "Should return amount out for valid price"
        );
        assert!(*pool_swap.amount_in() > BigUint::ZERO, "Should return amount in for valid price");
    }

    #[test]
    fn test_swap_around_spot_price() {
        let usdc = Token::new(
            &Bytes::from_str("0xA0b86991c6218b36c1d19D4a2e9Eb0cE3606eB48").unwrap(),
            "USDC",
            6,
            0,
            &[Some(10_000)],
            Chain::Ethereum,
            100,
        );
        let dai = Token::new(
            &Bytes::from_str("0x6b175474e89094c44da98b954eedeac495271d0f").unwrap(),
            "DAI",
            18,
            0,
            &[Some(10_000)],
            Chain::Ethereum,
            100,
        );

        let reserve_0 = U112::from_str("735952457913070155214197").unwrap();
        let reserve_1 = U112::from_str("735997725943000000000000").unwrap();

        let pool = UniswapV2State::new(reserve_0, reserve_1);

        // Reserves: reserve_0 = DAI, reserve_1 = USDC (DAI address < USDC address)
        let reserve_usdc = reserve_1;
        let reserve_dai = reserve_0;

        // Calculate spot price (USDC/DAI with fee)
        let spot_price_dai_per_usdc_num = reserve_dai
            .checked_mul(U112::from(1000u32))
            .unwrap();
        let spot_price_dai_per_usdc_den = reserve_usdc
            .checked_mul(U112::from(1003u32))
            .unwrap();

        // Test 1: Price above reachable limit (more DAI per USDC than pool can provide) -should
        // return error Multiply by 1001/1000 to go above reachable limit
        let above_limit_num = spot_price_dai_per_usdc_num
            .checked_mul(U112::from(1001u32))
            .unwrap();
        let above_limit_den = spot_price_dai_per_usdc_den
            .checked_mul(U112::from(1000u32))
            .unwrap();
        let target_price =
            Price::new(BigUint::from(above_limit_num), BigUint::from(above_limit_den));

        let swap_above_limit = pool.query_pool_swap(&QueryPoolSwapParams::new(
            usdc.clone(),
            dai.clone(),
            SwapConstraint::PoolTargetPrice {
                target: target_price,
                tolerance: 0f64,
                min_amount_in: None,
                max_amount_in: None,
            },
        ));
        assert!(swap_above_limit.is_err(), "Should return error for price above reachable limit");

        // Test 2: Price just below reachable limit - should return non-zero
        // Multiply by 100_000/100_001 to go slightly below (more reachable)
        let below_limit_num = spot_price_dai_per_usdc_num
            .checked_mul(U112::from(100_000u32))
            .unwrap();
        let below_limit_den = spot_price_dai_per_usdc_den
            .checked_mul(U112::from(100_001u32))
            .unwrap();
        let target_price =
            Price::new(BigUint::from(below_limit_num), BigUint::from(below_limit_den));

        let swap_below_limit = pool
            .query_pool_swap(&QueryPoolSwapParams::new(
                usdc.clone(),
                dai.clone(),
                SwapConstraint::PoolTargetPrice {
                    target: target_price,
                    tolerance: 0f64,
                    min_amount_in: None,
                    max_amount_in: None,
                },
            ))
            .unwrap();

        assert!(
            swap_below_limit.amount_out().clone() > BigUint::ZERO,
            "Should return non-zero for reachable price"
        );

        // Verify with actual swap
        let actual_result = pool
            .get_amount_out(swap_below_limit.amount_in().clone(), &usdc, &dai)
            .unwrap();

        assert_eq!(
            biguint_to_uint(&actual_result.amount).unwrap(),
            U112::from(366839007208379339u128),
            "Should return non-zero amount"
        );
        assert!(
            actual_result.amount >= swap_below_limit.amount_out().clone(),
            "Actual swap should give at least predicted amount"
        );
    }
}
