use std::{any::Any, collections::HashMap};

use alloy::primitives::{aliases::U112, U256};
use num_bigint::BigUint;
use serde::{Deserialize, Serialize};
use tycho_common::{
    dto::ProtocolStateDelta,
    models::{token::Token, Chain},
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
    proptest::{
        prelude::{prop_oneof, Strategy},
        sample::select,
    },
    AnyTokens, AnyUint, Case, Domain, DomainExt, StateCases,
};
use crate::evm::protocol::{
    checkable::{CheckableState, LimitKind},
    cpmm::{
        protocol::{cpmm_fee, cpmm_spot_price, ProtocolFee},
        u112_pair::{self, decode_reserve, U112PairState},
    },
    utils::add_fee_markup,
};

/// Gas of the router's call into `DodoAmmV2Executor.swap` with the input already at the pair, on
/// each chain DODO AMM V2 is deployed on: the cold executor access, the executor's decoding and
/// CREATE2 check, the pair's `getReserves` (cold pair) and its `swap`, which sends the output. It
/// leaves out the 21,000 intrinsic transaction gas and the input transfer, which the gas estimator
/// charges separately (`dodo_amm_v2` is in `PROTOCOLS_OPTIMIZABLE_TRANSFER_IN`).
///
/// Measured per chain with `debug_traceCall` from a TychoRouter address, the executor's runtime
/// code (`DodoAmmV2.runtime.json`, its factory and init code hash immutables set to the chain's)
/// placed by state override, the input credited to the pair's balance slot, the input token cold
/// and the receiver's output balance zero (the costliest case), gross of the 2,800 lock refund.
/// Each constant is the chain's worst ordinary-token case rounded up to the next thousand. Tokens
/// whose own transfer is far costlier than the rest (a phantom-balance, multi-contract or
/// fee-on-transfer token) are left out, so that a single token does not raise every DODO hop's
/// price on the chain. Re-measure when the executor's or the pair's call sequence changes, or when
/// a chain reprices storage access.
///
/// Base, block 65371474: 5 pairs, 7 tokens, both directions, cold or warm input and zero or funded
/// receiver; ordinary tokens 82,150 to 97,987 (USDC -> AETX), xAI's output leg (101,279, a balance
/// written for a recipient it has never touched) left out.
const BASE_SWAP_GAS: u64 = 98_000;
/// Ethereum, block 26549405: 4 pairs, both directions, 82,473 to 94,493 (DODO -> USDT); LINA's legs
/// (105,425 and 115,897, a proxy token whose state lives in a second contract) left out.
const ETHEREUM_SWAP_GAS: u64 = 95_000;
/// Arbitrum, block 529757651: 3 pairs, 91,027 to 100,142 (WETH -> USD₮0); ZQ's output leg
/// (126,698) left out.
const ARBITRUM_SWAP_GAS: u64 = 101_000;
/// BSC, blocks 137184379, 137244659 and 60381810: 9 pairs, both directions, 82,347 to 103,430
/// (USDT -> ELON, the token of the BSC integration test); DRW, which burned 10% of each transfer
/// out of its pair early in its history, and the legs of token 0x46d15a80… (119,342 and 155,150)
/// left out.
const BSC_SWAP_GAS: u64 = 104_000;
/// Polygon, block 98395274: 7 pairs, 114,547 to 135,145 (BUSD/amilamini, fee 5). Polygon charges
/// 5,460 gas for a cold `SLOAD` since block 87218600 (2,100 on the other chains), which puts every
/// swap above the other chains' figures. The fee-on-transfer "POL" 0x94b95024… and EV charger
/// 0x883eff2e… legs (up to 160,278) are left out.
const POLYGON_SWAP_GAS: u64 = 136_000;

/// The gas `get_amount_out` reports for a swap on `chain` (see `BASE_SWAP_GAS` for the method), or
/// `None` on a chain DODO AMM V2 is not deployed on, where no gas has been measured.
pub fn swap_gas(chain: Chain) -> Option<u64> {
    match chain {
        Chain::Ethereum => Some(ETHEREUM_SWAP_GAS),
        Chain::Arbitrum => Some(ARBITRUM_SWAP_GAS),
        Chain::Base => Some(BASE_SWAP_GAS),
        Chain::Bsc => Some(BSC_SWAP_GAS),
        Chain::Polygon => Some(POLYGON_SWAP_GAS),
        Chain::Starknet |
        Chain::ZkSync |
        Chain::Unichain |
        Chain::Plasma |
        Chain::Robinhood |
        Chain::Arc |
        Chain::Elysium |
        Chain::Custom(_) |
        // `Chain` is `#[non_exhaustive]`: a chain added later has no measurement until its
        // explicit arm is added here.
        _ => None,
    }
}
/// The pair's fee denominator: `feeRate` is in basis points, and `createPair` accepts 0 to 10000.
const FEE_PRECISION_BPS: u32 = 10_000;
const FEE_PRECISION: U256 = U256::from_limbs([FEE_PRECISION_BPS as u64, 0, 0, 0]);

/// A DODO AMM V2 pair: a Uniswap V2 pair whose fee is set per pair at creation (`feeRate`, in basis
/// points) rather than fixed at 30.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "DodoAmmV2StateData")]
pub struct DodoAmmV2State {
    reserve0: U112,
    reserve1: U112,
    fee_bps: u32,
    chain: Chain,
    /// `swap_gas(chain)`, which `try_new` checks exists. Derived, so not serialized.
    #[serde(skip_serializing)]
    swap_gas: u64,
}

/// The serialized fields of a `DodoAmmV2State`, deserialized through `DodoAmmV2State::try_new`.
#[derive(Deserialize)]
struct DodoAmmV2StateData {
    reserve0: U112,
    reserve1: U112,
    fee_bps: u32,
    chain: Chain,
}

impl TryFrom<DodoAmmV2StateData> for DodoAmmV2State {
    type Error = String;

    fn try_from(data: DodoAmmV2StateData) -> Result<Self, Self::Error> {
        Self::try_new(data.reserve0, data.reserve1, data.fee_bps, data.chain)
    }
}

impl DodoAmmV2State {
    /// Creates a new instance of `DodoAmmV2State` with the given reserves and fee.
    ///
    /// # Arguments
    ///
    /// * `reserve0` - Reserve of token 0.
    /// * `reserve1` - Reserve of token 1.
    /// * `fee_bps` - The pair's `feeRate`, in basis points.
    /// * `chain` - The chain the pair is on, which sets the swap gas (`swap_gas`).
    ///
    /// # Errors
    ///
    /// When `fee_bps` is above 10000, which no pair can have (`createPair` reverts
    /// `UniswapV2: FEE_RATE_OVERFLOW`), or when DODO AMM V2 is not deployed on `chain`.
    pub fn try_new(
        reserve0: U112,
        reserve1: U112,
        fee_bps: u32,
        chain: Chain,
    ) -> Result<Self, String> {
        if fee_bps > FEE_PRECISION_BPS {
            return Err(format!(
                "Fee {fee_bps} bps is above {FEE_PRECISION_BPS}, which no pair can have"
            ));
        }
        let swap_gas = swap_gas(chain)
            .ok_or_else(|| format!("DODO AMM V2 is not supported on chain {chain}"))?;
        Ok(DodoAmmV2State { reserve0, reserve1, fee_bps, chain, swap_gas })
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

    /// The chain the pair is on.
    pub fn chain(&self) -> Chain {
        self.chain
    }

    /// Refuses a fee of 10000, at which the pair keeps the whole input and no amount buys
    /// anything.
    fn check_fee_buys(&self) -> Result<(), SimulationError> {
        if self.fee_bps >= FEE_PRECISION_BPS {
            return Err(SimulationError::InvalidInput(
                format!("Fee {} bps keeps the whole input, so nothing can be bought", self.fee_bps),
                None,
            ));
        }
        Ok(())
    }
}

impl U112PairState for DodoAmmV2State {
    const NAME: &'static str = "DodoAmmV2State";

    fn swap_gas(&self) -> u64 {
        self.swap_gas
    }

    fn reserves(&self) -> (U112, U112) {
        (self.reserve0, self.reserve1)
    }

    fn set_reserves(&mut self, reserve0: U112, reserve1: U112) {
        self.reserve0 = reserve0;
        self.reserve1 = reserve1;
    }

    /// The share of the input the pair prices, `(10000 - feeRate) / 10000`. `try_new` keeps the
    /// fee at most 10000.
    fn protocol_fee(&self) -> ProtocolFee {
        ProtocolFee::new(U256::from(FEE_PRECISION_BPS - self.fee_bps), FEE_PRECISION)
    }
}

#[typetag::serde]
impl ProtocolSim for DodoAmmV2State {
    fn fee(&self) -> f64 {
        cpmm_fee(self.fee_bps)
    }

    fn spot_price(&self, base: &Token, quote: &Token) -> Result<f64, SimulationError> {
        self.check_fee_buys()?;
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
        self.check_fee_buys()?;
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

    /// Valid when the fee is one `createPair` accepts and the swap gas is the one measured for the
    /// state's chain, both of which `try_new` and deserialization enforce. Any reserves are:
    /// `sync` writes the pair's
    /// token balances into its reserves whenever both fit `uint112`, and before the first mint
    /// anyone can send the pair any amounts and call it.
    fn check_valid(&self) -> Result<(), String> {
        if self.fee_bps > FEE_PRECISION_BPS {
            return Err(format!("Fee {} bps is above {FEE_PRECISION_BPS}", self.fee_bps));
        }
        if swap_gas(self.chain) != Some(self.swap_gas) {
            return Err(format!(
                "Swap gas {} is not the gas measured on chain {}",
                self.swap_gas, self.chain
            ));
        }
        Ok(())
    }

    /// The smallest input that buys any output, and one unit around it, where quoting turns from
    /// an error into a quote of 1 (see `OrientedPair::smallest_amounts`). At a fee of 10000 no
    /// input buys any output.
    fn amounts(&self, sell_token: &Bytes, buy_token: &Bytes) -> Vec<BigUint> {
        u112_pair::amounts(self, sell_token, buy_token)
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

/// The chains DODO AMM V2 is deployed on. The chain sets only the reported gas, never the maths,
/// so one chain is the corner.
#[cfg(feature = "proptest")]
#[derive(Debug, Clone, Copy)]
struct AnySupportedChain;

#[cfg(feature = "proptest")]
impl Domain for AnySupportedChain {
    type Value = Chain;

    fn corners(&self) -> Vec<Chain> {
        vec![Chain::Base]
    }

    fn random(&self) -> impl Strategy<Value = Chain> {
        select(vec![Chain::Ethereum, Chain::Arbitrum, Chain::Base, Chain::Bsc, Chain::Polygon])
    }
}

#[cfg(feature = "proptest")]
impl StateCases for DodoAmmV2State {
    type Tokens = [Token; 2];

    /// Reserves anywhere in uint112, either of them possibly 0, at any fee a pair can have, on any
    /// chain the venue is deployed on.
    fn cases() -> impl Domain<Value = Case<Self, Self::Tokens>> {
        (AnyUint, AnyUint, (AnyFeeBps, AnySupportedChain), AnyTokens).map(
            |(reserve0, reserve1, (fee_bps, chain), tokens)| Case {
                state: Self::try_new(reserve0, reserve1, fee_bps, chain)
                    .expect("the domains hold only fees and chains a pair can have"),
                tokens,
            },
        )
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
            protocol_sim::{Balances, Price, ProtocolSim, SwapConstraint},
        },
    };

    use super::*;
    use crate::evm::protocol::u256_num::{biguint_to_uint, u256_to_biguint};

    /// The fee-5 pair 0x4c02826fb6b8c385074ca959eea42bebee322231 on Base, at its `Sync` before
    /// block 64979499 (block 64909392).
    const GOLDEN_RESERVE0: &str = "7539105581721969097570";
    const GOLDEN_RESERVE1: &str = "3032232526433641449284424267";

    /// A state at fee 30, the fee the fixed expected numbers of several tests are worked at.
    fn fee_30(reserve0: U112, reserve1: U112) -> DodoAmmV2State {
        DodoAmmV2State::try_new(reserve0, reserve1, 30, Chain::Base).unwrap()
    }

    fn golden(fee_bps: u32) -> DodoAmmV2State {
        DodoAmmV2State::try_new(
            U112::from_str(GOLDEN_RESERVE0).unwrap(),
            U112::from_str(GOLDEN_RESERVE1).unwrap(),
            fee_bps,
            Chain::Base,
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
        assert_eq!(out_0.gas, BigUint::from(98_000u32));
    }

    #[test]
    fn test_get_amount_out_at_fee_10000_buys_nothing() {
        let state = golden(10_000);

        let res = state.get_amount_out(big("1000000000000000000"), &token_0(), &token_1());

        assert!(
            matches!(&res, Err(SimulationError::InvalidInput(msg, _)) if msg.contains("Fee 10000 bps")),
            "{res:?}"
        );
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
        let state = DodoAmmV2State::try_new(
            U112::from(1_000_000u32),
            U112::from(1000u32),
            fee_bps,
            Chain::Base,
        )
        .unwrap();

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
    fn test_try_new_refuses_fee_no_pair_can_have() {
        assert!(DodoAmmV2State::try_new(U112::ZERO, U112::ZERO, 10_000, Chain::Base).is_ok());
        assert!(DodoAmmV2State::try_new(U112::ZERO, U112::ZERO, 10_001, Chain::Base).is_err());
    }

    #[test]
    fn test_deserialize_checks_the_fee() {
        let state: Box<dyn ProtocolSim> = Box::new(golden(10_000));
        let mut json = serde_json::to_value(&state).unwrap();
        let round_trip: Box<dyn ProtocolSim> = serde_json::from_value(json.clone()).unwrap();
        assert!(round_trip.eq(state.as_ref()));

        assert_eq!(json["protocol"], "DodoAmmV2State");
        json["state"]["fee_bps"] = serde_json::json!(10_001);
        let Err(err) = serde_json::from_value::<Box<dyn ProtocolSim>>(json) else {
            panic!("a fee above 10000 deserialized");
        };
        assert!(
            err.to_string()
                .contains("Fee 10001 bps is above 10000"),
            "{err}"
        );
    }

    #[rstest]
    #[case::fee_10000(10_000, true)]
    #[case::fee_10001(10_001, false)]
    fn test_check_valid_refuses_fee_above_10000(#[case] fee_bps: u32, #[case] valid: bool) {
        // Built field by field: `try_new` refuses the fee `check_valid` must catch.
        let state = DodoAmmV2State {
            reserve0: U112::ONE,
            reserve1: U112::ONE,
            fee_bps,
            chain: Chain::Base,
            swap_gas: BASE_SWAP_GAS,
        };

        assert_eq!(state.check_valid().is_ok(), valid);
    }

    #[test]
    fn test_check_valid_refuses_gas_not_measured_on_the_chain() {
        // Built field by field: `try_new` always derives the gas from the chain.
        let state = DodoAmmV2State {
            reserve0: U112::ONE,
            reserve1: U112::ONE,
            fee_bps: 30,
            chain: Chain::Polygon,
            swap_gas: BASE_SWAP_GAS,
        };

        assert!(state.check_valid().is_err());
    }

    /// Each chain's measured figure (see the constants' docs) is what `get_amount_out` reports.
    #[rstest]
    #[case::ethereum(Chain::Ethereum, 95_000)]
    #[case::arbitrum(Chain::Arbitrum, 101_000)]
    #[case::base(Chain::Base, 98_000)]
    #[case::bsc(Chain::Bsc, 104_000)]
    #[case::polygon(Chain::Polygon, 136_000)]
    fn test_get_amount_out_reports_the_chain_gas(#[case] chain: Chain, #[case] gas: u32) {
        let state = DodoAmmV2State::try_new(
            U112::from_str(GOLDEN_RESERVE0).unwrap(),
            U112::from_str(GOLDEN_RESERVE1).unwrap(),
            5,
            chain,
        )
        .unwrap();

        let out = state
            .get_amount_out(big("1000000000000000000"), &token_0(), &token_1())
            .unwrap();

        assert_eq!(state.chain(), chain);
        assert_eq!(out.gas, BigUint::from(gas));
        assert_eq!(
            out.amount,
            golden(5)
                .get_amount_out(big("1000000000000000000"), &token_0(), &token_1())
                .unwrap()
                .amount,
            "the chain changes the gas only"
        );
    }

    /// Chains without a DODO AMM V2 deployment have no measured gas, so no state.
    #[rstest]
    #[case::starknet(Chain::Starknet)]
    #[case::zksync(Chain::ZkSync)]
    #[case::unichain(Chain::Unichain)]
    #[case::plasma(Chain::Plasma)]
    #[case::robinhood(Chain::Robinhood)]
    #[case::arc(Chain::Arc)]
    #[case::elysium(Chain::Elysium)]
    fn test_try_new_refuses_unsupported_chain(#[case] chain: Chain) {
        let result = DodoAmmV2State::try_new(U112::ONE, U112::ONE, 30, chain);

        assert!(
            result
                .as_ref()
                .is_err_and(|e| e.contains("not supported on chain")),
            "{result:?}"
        );
        assert_eq!(swap_gas(chain), None);
    }

    #[test]
    fn test_deserialize_derives_the_gas_from_the_chain() {
        let state: Box<dyn ProtocolSim> = Box::new(golden(30));
        let mut json = serde_json::to_value(&state).unwrap();
        assert!(json["state"].get("swap_gas").is_none(), "{json}");

        json["state"]["chain"] = serde_json::json!("polygon");
        let polygon: Box<dyn ProtocolSim> = serde_json::from_value(json.clone()).unwrap();
        let polygon = polygon
            .as_any()
            .downcast_ref::<DodoAmmV2State>()
            .unwrap();
        assert_eq!(polygon.chain(), Chain::Polygon);
        assert_eq!(polygon.swap_gas, POLYGON_SWAP_GAS);

        json["state"]["chain"] = serde_json::json!("unichain");
        assert!(serde_json::from_value::<Box<dyn ProtocolSim>>(json).is_err());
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
        let mut state =
            DodoAmmV2State::try_new(U112::from(1000u32), U112::from(1000u32), 5, Chain::Base)
                .unwrap();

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
            DodoAmmV2State::try_new(U112::from(1500u32), U112::from(2000u32), 5, Chain::Base)
                .unwrap()
        );
    }

    #[test]
    fn test_delta_transition_without_reserves_changes_nothing() {
        let mut state =
            DodoAmmV2State::try_new(U112::from(1000u32), U112::from(1000u32), 5, Chain::Base)
                .unwrap();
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
        let mut state =
            DodoAmmV2State::try_new(U112::from(1000u32), U112::from(1000u32), 5, Chain::Base)
                .unwrap();

        let res = state.delta_transition(
            delta(&[(present, 1500)]),
            &HashMap::new(),
            &Balances::default(),
        );

        assert!(matches!(res, Err(TransitionError::MissingAttribute(ref x)) if x == missing));
    }

    #[test]
    fn test_delta_transition_refuses_reserve_past_uint112() {
        let mut state =
            DodoAmmV2State::try_new(U112::from(1000u32), U112::from(1000u32), 5, Chain::Base)
                .unwrap();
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
            DodoAmmV2State::try_new(
                U112::from(2_000_000u32),
                U112::from(1_000_000u32),
                fee_bps,
                Chain::Base,
            )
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
        let state = DodoAmmV2State::try_new(
            U112::from(2_000_000u32),
            U112::from(1_000_000u32),
            fee_bps,
            Chain::Base,
        )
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
    fn test_query_supply_to_price_reaches_the_target(#[case] fee_bps: u32) {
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

        // The input that takes the constant-product price after the fee, (10000 - f) y' /
        // (10000 x'), to the target: x' = sqrt(x y (10000 - f) target_den / (10000 target_num)),
        // worked here in BigUint arithmetic.
        let (x, y) = (
            u256_to_biguint(U256::from(state.reserve0)),
            u256_to_biguint(U256::from(state.reserve1)),
        );
        let new_x = (&x * &y * BigUint::from(10_000 - fee_bps) * u256_to_biguint(target_den) /
            (BigUint::from(10_000u32) * u256_to_biguint(target_num)))
        .sqrt();
        assert_eq!(u256_to_biguint(U256::from_limbs(amount_in)), new_x - x);
        let quote = state
            .get_amount_out(u256_to_biguint(U256::from_limbs(amount_in)), &token_0(), &token_1())
            .unwrap();
        assert_eq!(biguint_to_uint::<256, 4>(&quote.amount).unwrap(), U256::from_limbs(amount_out));
    }
}
