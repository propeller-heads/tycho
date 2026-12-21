//! Price-target queries on a pool of every Curve variant.

use std::str::FromStr;

use alloy::primitives::U256;
use num_bigint::BigUint;
use num_traits::{FromPrimitive, ToPrimitive};
use rstest::rstest;
use tycho_common::{
    models::{token::Token, Chain},
    simulation::protocol_sim::{
        Price, ProtocolSim, QueryPoolSwapParams, SwapConstraint, U256Limbs,
    },
    Bytes,
};

use crate::evm::{
    protocol::{
        curve::{
            adapter::{build_pool, CurveVariant, RawPoolState},
            CurveState,
        },
        u256_num::u256_to_biguint,
    },
    query_pool_swap::tolerance_width,
};

const WAD: u128 = 1_000_000_000_000_000_000;
const TARGET_SCALE: f64 = 1e40;
/// The band that `query_supply_to_price` solves a StableSwap pool to.
const STABLE_BAND: f64 = 1e-11;
/// The most that a zero-fee CryptoSwap pool lands above the target. Its numerical spot price
/// carries noise of about 1e-6, so the solver often ends on its nearest point above the target
/// instead of inside the 1e-9 band.
const CRYPTO_BAND: f64 = 1e-5;
/// The narrowest band a pool with a dynamic fee can land in.
const DYNAMIC_FEE_BAND: f64 = 3e-10;
/// Slack for the f64 spot price that the tests compare with.
const F64_SLACK: f64 = 1e-13;

struct Fixture {
    state: CurveState,
    token_in: Token,
    token_out: Token,
}

fn wad(whole: u128) -> U256 {
    U256::from(whole * WAD)
}

fn token(index: u8, decimals: u32) -> Token {
    let address = Bytes::from_str(&format!("0x00000000000000000000000000000000000000{index:02x}"))
        .expect("valid address");
    Token::new(&address, &format!("T{index}"), decimals, 0, &[Some(10_000)], Chain::Ethereum, 100)
}

fn fixture(raw: RawPoolState, coin_in: usize, coin_out: usize) -> Fixture {
    let pool = build_pool(&raw).expect("pool builds");
    let tokens: Vec<Token> = raw
        .token_decimals
        .iter()
        .enumerate()
        .map(|(index, decimals)| {
            token(u8::try_from(index).expect("few coins"), u32::from(*decimals))
        })
        .collect();
    let state = CurveState::new(
        Bytes::from_str("0x00000000000000000000000000000000000000ff").expect("valid address"),
        tokens
            .iter()
            .map(|t| t.address.clone())
            .collect(),
        raw.token_decimals,
        raw.variant,
        pool,
        raw.admin_fee,
    );
    Fixture { state, token_in: tokens[coin_in].clone(), token_out: tokens[coin_out].clone() }
}

fn stable(
    variant: CurveVariant,
    balances: Vec<U256>,
    token_decimals: Vec<u8>,
    amp: u64,
    fee: u64,
) -> RawPoolState {
    RawPoolState {
        variant,
        balances,
        token_decimals,
        amp: U256::from(amp),
        fee: Some(U256::from(fee)),
        admin_fee: Some(U256::from(5_000_000_000u64)),
        ..Default::default()
    }
}

fn two_coin(variant: CurveVariant, amp: u64, fee: u64) -> Fixture {
    let balances = vec![wad(50_000_000), wad(48_000_000)];
    fixture(stable(variant, balances, vec![18, 18], amp, fee), 0, 1)
}

fn three_pool_mixed_decimals() -> Fixture {
    let balances = vec![
        U256::from(63_975_337_809_806_329_031_583_135u128),
        U256::from(61_219_263_170_093u128),
        U256::from(37_832_425_459_809u128),
    ];
    fixture(stable(CurveVariant::StableSwapV1, balances, vec![18, 6, 6], 4_000, 1_500_000), 0, 1)
}

fn alend() -> Fixture {
    let raw = RawPoolState {
        offpeg_fee_multiplier: Some(U256::from(20_000_000_000u64)),
        ..stable(
            CurveVariant::StableSwapALend,
            vec![wad(20_000_000), U256::from(18_000_000_000_000u128)],
            vec![18, 6],
            20_000,
            2_000_000,
        )
    };
    fixture(raw, 0, 1)
}

fn ng(balances: Vec<U256>, amp: u64) -> Fixture {
    let raw = RawPoolState {
        offpeg_fee_multiplier: Some(U256::from(20_000_000_000u64)),
        ..stable(CurveVariant::StableSwapNG, balances, vec![18, 18], amp, 4_000_000)
    };
    fixture(raw, 0, 1)
}

fn meta_with_virtual_price() -> Fixture {
    let raw = RawPoolState {
        dynamic_rates: Some(vec![None, Some(U256::from(1_030_000_000_000_000_000u128))]),
        ..stable(
            CurveVariant::StableSwapMeta,
            vec![wad(500_000), wad(480_000)],
            vec![18, 18],
            50_000,
            4_000_000,
        )
    };
    fixture(raw, 0, 1)
}

/// A CryptoSwap pool with `fee` as both its mid and out fee. A pool with a fee keeps it in the
/// balances of a balance-only swap update, so its post-swap price rises and no target below spot
/// is reachable.
fn two_crypto(variant: CurveVariant, amp: u64, fee: u64) -> Fixture {
    let raw = RawPoolState {
        variant,
        balances: vec![wad(5_000_000), wad(2_500_000)],
        token_decimals: vec![18, 18],
        amp: U256::from(amp),
        mid_fee: Some(U256::from(fee)),
        out_fee: Some(U256::from(fee)),
        fee_gamma: Some(U256::from(230_000_000_000_000u64)),
        price_scale: Some(vec![wad(2)]),
        d: Some(wad(10_000_000)),
        gamma: Some(U256::from(11_809_167_828_997u64)),
        eth_variant: Some(true),
        ..Default::default()
    };
    fixture(raw, 0, 1)
}

fn tri_crypto(variant: CurveVariant, fee: u64) -> Fixture {
    let raw = RawPoolState {
        variant,
        balances: vec![wad(5_000_000), wad(2_500_000), wad(1_250_000)],
        token_decimals: vec![18, 18, 18],
        amp: U256::from(1_707_629u64),
        mid_fee: Some(U256::from(fee)),
        out_fee: Some(U256::from(fee)),
        fee_gamma: Some(U256::from(500_000_000_000_000u64)),
        price_scale: Some(vec![wad(2), wad(4)]),
        d: Some(wad(15_000_000)),
        gamma: Some(U256::from(11_809_167_828_997u64)),
        ..Default::default()
    };
    fixture(raw, 0, 1)
}

fn v0() -> Fixture {
    two_coin(CurveVariant::StableSwapV0, 2_000, 1_000_000)
}
fn v1() -> Fixture {
    two_coin(CurveVariant::StableSwapV1, 2_000, 1_000_000)
}
fn v2() -> Fixture {
    two_coin(CurveVariant::StableSwapV2, 200_000, 4_000_000)
}
fn steth() -> Fixture {
    two_coin(CurveVariant::StableSwapSTETH, 5_000, 1_000_000)
}
fn ng_imbalanced() -> Fixture {
    ng(vec![wad(1_500_000), wad(700_000)], 40_000)
}
fn ng_flat() -> Fixture {
    ng(vec![wad(50_000_000), wad(48_000_000)], 500_000)
}

impl Fixture {
    fn clone_fixture(&self) -> Self {
        Self {
            state: self.state.clone(),
            token_in: self.token_in.clone(),
            token_out: self.token_out.clone(),
        }
    }

    /// The target `spot * multiplier` as raw-unit limbs, and in whole-token units.
    fn target(&self, multiplier: f64) -> (U256Limbs, U256Limbs, f64) {
        let spot = self
            .state
            .spot_price(&self.token_in, &self.token_out)
            .expect("spot price");
        let decimals_gap =
            self.token_out.decimals.cast_signed() - self.token_in.decimals.cast_signed();
        let atomic = spot * multiplier * 10f64.powi(decimals_gap);
        let limbs = |value: f64| {
            let mut limbs = [0u64; 4];
            for (slot, digit) in limbs.iter_mut().zip(
                BigUint::from_f64(value)
                    .expect("finite")
                    .iter_u64_digits(),
            ) {
                *slot = digit;
            }
            limbs
        };
        (limbs(atomic * TARGET_SCALE), limbs(TARGET_SCALE), spot * multiplier)
    }

    fn query_supply(&self, multiplier: f64) -> Option<(U256Limbs, U256Limbs)> {
        let (numerator, denominator, _) = self.target(multiplier);
        self.state
            .query_supply_to_price(&self.token_in, &self.token_out, numerator, denominator)
            .expect("query_supply_to_price")
    }

    /// The pool's spot price after selling `amount_in` of the input coin.
    fn spot_price_after(&self, amount_in: U256Limbs) -> f64 {
        let amount = u256_to_biguint(U256::from_limbs(amount_in));
        self.state
            .get_amount_out(amount, &self.token_in, &self.token_out)
            .expect("get_amount_out")
            .new_state
            .spot_price(&self.token_in, &self.token_out)
            .expect("post-swap spot")
    }
}

/// Fails unless `price` is in `[target, target * (1 + band)]`, give or take f64 rounding.
fn assert_in_band(price: f64, target: f64, band: f64) {
    let excess = (price - target) / target;
    assert!(excess >= -F64_SLACK, "post-swap price is {excess} below the target");
    assert!(excess <= band + F64_SLACK, "post-swap price is {excess} above the target");
}

fn price_of(numerator: U256Limbs, denominator: U256Limbs) -> Price {
    Price::new(
        u256_to_biguint(U256::from_limbs(numerator)),
        u256_to_biguint(U256::from_limbs(denominator)),
    )
}

#[rstest]
#[case::v0(v0(), STABLE_BAND)]
#[case::v1(v1(), STABLE_BAND)]
#[case::v1_three_coin_mixed_decimals(three_pool_mixed_decimals(), STABLE_BAND)]
#[case::v2(v2(), STABLE_BAND)]
#[case::steth(steth(), STABLE_BAND)]
#[case::alend(alend(), DYNAMIC_FEE_BAND)]
#[case::ng_imbalanced(ng_imbalanced(), DYNAMIC_FEE_BAND)]
#[case::ng_flat(ng_flat(), DYNAMIC_FEE_BAND)]
#[case::meta(meta_with_virtual_price(), STABLE_BAND)]
fn test_query_supply_to_price_stableswap(
    #[case] pool: Fixture,
    #[case] band: f64,
    #[values(0.9999, 0.999, 0.95)] multiplier: f64,
) {
    let (_, _, target) = pool.target(multiplier);

    let (amount_in, amount_out) = pool
        .query_supply(multiplier)
        .expect("the target is reachable");

    let executed = pool
        .state
        .get_amount_out(
            u256_to_biguint(U256::from_limbs(amount_in)),
            &pool.token_in,
            &pool.token_out,
        )
        .unwrap();
    assert_eq!(u256_to_biguint(U256::from_limbs(amount_out)), executed.amount);
    assert_in_band(pool.spot_price_after(amount_in), target, band);
}

#[rstest]
#[case::two_crypto_v1(two_crypto(CurveVariant::TwoCryptoV1, 5_400_000_000, 0))]
#[case::two_crypto_ng(two_crypto(CurveVariant::TwoCryptoNG, 5_400_000_000, 0))]
#[case::two_crypto_stable(two_crypto(CurveVariant::TwoCryptoStable, 25_000, 0))]
#[case::tri_crypto_v1(tri_crypto(CurveVariant::TriCryptoV1, 0))]
#[case::tri_crypto_ng(tri_crypto(CurveVariant::TriCryptoNG, 0))]
fn test_query_supply_to_price_zero_fee_cryptoswap(
    #[case] pool: Fixture,
    #[values(0.9999, 0.999, 0.95)] multiplier: f64,
) {
    let (_, _, target) = pool.target(multiplier);

    let (amount_in, amount_out) = pool
        .query_supply(multiplier)
        .expect("a zero-fee pool reaches the target");

    assert_in_band(pool.spot_price_after(amount_in), target, CRYPTO_BAND);
    assert_ne!(amount_out, [0; 4]);
}

#[rstest]
#[case::v0(v0())]
#[case::v1(v1())]
#[case::v2(v2())]
#[case::steth(steth())]
#[case::alend(alend())]
#[case::ng(ng_imbalanced())]
#[case::meta(meta_with_virtual_price())]
#[case::two_crypto_v1(two_crypto(CurveVariant::TwoCryptoV1, 5_400_000_000, 0))]
#[case::two_crypto_ng(two_crypto(CurveVariant::TwoCryptoNG, 5_400_000_000, 0))]
#[case::two_crypto_stable(two_crypto(CurveVariant::TwoCryptoStable, 25_000, 0))]
#[case::tri_crypto_v1(tri_crypto(CurveVariant::TriCryptoV1, 0))]
#[case::tri_crypto_ng(tri_crypto(CurveVariant::TriCryptoNG, 0))]
fn test_query_supply_to_price_target_above_spot(#[case] pool: Fixture) {
    assert_eq!(pool.query_supply(1.001), None);
}

#[rstest]
#[case::two_crypto_v1(two_crypto(CurveVariant::TwoCryptoV1, 5_400_000_000, 3_000_000))]
#[case::two_crypto_ng(two_crypto(CurveVariant::TwoCryptoNG, 5_400_000_000, 3_000_000))]
#[case::two_crypto_stable(two_crypto(CurveVariant::TwoCryptoStable, 25_000, 3_000_000))]
#[case::tri_crypto_v1(tri_crypto(CurveVariant::TriCryptoV1, 3_000_000))]
#[case::tri_crypto_ng(tri_crypto(CurveVariant::TriCryptoNG, 3_000_000))]
fn test_query_supply_to_price_crypto_with_fee_below_limit(#[case] pool: Fixture) {
    assert_eq!(pool.query_supply(0.999), None);
}

#[rstest]
#[case::zero_numerator([0; 4], [1, 0, 0, 0])]
#[case::zero_denominator([1, 0, 0, 0], [0; 4])]
fn test_query_supply_to_price_zero_numerator_or_denominator(
    #[case] numerator: U256Limbs,
    #[case] denominator: U256Limbs,
    #[values(ng_imbalanced(), two_crypto(CurveVariant::TwoCryptoNG, 5_400_000_000, 0))]
    pool: Fixture,
) {
    let supply = pool
        .state
        .query_supply_to_price(&pool.token_in, &pool.token_out, numerator, denominator)
        .unwrap();

    assert_eq!(supply, None);
}

#[test]
fn test_query_supply_to_price_unknown_token() {
    let pool = v1();
    let (numerator, denominator, _) = pool.target(0.999);

    let supply = pool
        .state
        .query_supply_to_price(&token(9, 18), &pool.token_out, numerator, denominator)
        .unwrap();

    assert_eq!(supply, None);
}

#[rstest]
#[case::v0(v0(), 0.0)]
#[case::v1(v1(), 0.0)]
#[case::v1_three_coin_mixed_decimals(three_pool_mixed_decimals(), 0.0)]
#[case::v2(v2(), 0.0)]
#[case::steth(steth(), 0.0)]
#[case::alend(alend(), DYNAMIC_FEE_BAND)]
#[case::ng_imbalanced(ng_imbalanced(), DYNAMIC_FEE_BAND)]
#[case::meta(meta_with_virtual_price(), 0.0)]
fn test_query_pool_swap_native_stableswap(
    #[case] pool: Fixture,
    #[case] min_band: f64,
    #[values(0.0, 1e-11, 1e-6, 1e-3)] tolerance: f64,
    #[values(0.999, 0.95)] multiplier: f64,
) {
    let (numerator, denominator, target) = pool.target(multiplier);
    let params = QueryPoolSwapParams::new(
        pool.token_in.clone(),
        pool.token_out.clone(),
        SwapConstraint::PoolTargetPrice {
            target: price_of(numerator, denominator),
            tolerance,
            min_amount_in: None,
            max_amount_in: None,
        },
    );

    let swap = pool
        .state
        .query_pool_swap(&params)
        .unwrap();

    assert!(
        swap.price_points().is_none(),
        "the numerical search answered instead of the native solver"
    );
    let price = swap
        .new_state()
        .spot_price(&pool.token_in, &pool.token_out)
        .unwrap();
    assert_in_band(price, target, tolerance_width(tolerance).max(min_band));
}

#[rstest]
#[case::two_crypto_ng(two_crypto(CurveVariant::TwoCryptoNG, 5_400_000_000, 0))]
#[case::tri_crypto_ng(tri_crypto(CurveVariant::TriCryptoNG, 0))]
fn test_query_pool_swap_native_cryptoswap(#[case] pool: Fixture) {
    let (numerator, denominator, target) = pool.target(0.999);
    let params = QueryPoolSwapParams::new(
        pool.token_in.clone(),
        pool.token_out.clone(),
        SwapConstraint::PoolTargetPrice {
            target: price_of(numerator, denominator),
            tolerance: 1e-6,
            min_amount_in: None,
            max_amount_in: None,
        },
    );

    let swap = pool
        .state
        .query_pool_swap(&params)
        .unwrap();

    assert!(
        swap.price_points().is_none(),
        "the numerical search answered instead of the native solver"
    );
    let price = swap
        .new_state()
        .spot_price(&pool.token_in, &pool.token_out)
        .unwrap();
    assert_in_band(price, target, CRYPTO_BAND);
    assert!(swap.amount_in().to_f64().unwrap() > 0.0);
}

#[rstest]
#[case::stableswap(ng_imbalanced())]
#[case::cryptoswap(two_crypto(CurveVariant::TwoCryptoNG, 5_400_000_000, 0))]
fn test_query_supply_to_price_two_targets_on_one_state(
    #[case] pool: Fixture,
    #[values(0.999, 0.95)] first: f64,
    #[values(0.9999, 0.99)] second: f64,
) {
    let cold = pool.clone_fixture();
    pool.query_supply(first);

    let warm_answer = pool.query_supply(second);

    assert_eq!(warm_answer, cold.query_supply(second));
}
