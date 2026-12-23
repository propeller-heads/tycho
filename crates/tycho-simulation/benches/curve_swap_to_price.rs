//! Latency of `query_supply_to_price` and `query_pool_swap` on every Curve pool variant, for
//! targets from above spot down to 5% below spot.
use std::{hint::black_box, str::FromStr, time::Duration};

use alloy::primitives::U256;
use criterion::{criterion_group, criterion_main, BenchmarkId, Criterion};
use num_bigint::BigUint;
use num_traits::FromPrimitive;
use tycho_common::{
    models::{token::Token, Chain},
    simulation::protocol_sim::{
        Price, ProtocolSim, QueryPoolSwapParams, SwapConstraint, U256Limbs,
    },
    Bytes,
};
use tycho_simulation::evm::protocol::curve::{
    adapter::{build_pool, CurveVariant, RawPoolState},
    CurveState,
};

const WAD: u128 = 1_000_000_000_000_000_000;
const TARGET_SCALE: f64 = 1e24;
const MEASUREMENT_TIME: Duration = Duration::from_secs(1);
const WARM_UP_TIME: Duration = Duration::from_millis(300);
const SAMPLE_SIZE: usize = 20;

/// Query targets as a multiple of the pool's spot price.
const SHAPES: [(&str, f64); 4] =
    [("above_spot", 1.001), ("shallow", 0.9999), ("medium", 0.999), ("deep", 0.95)];

struct Scenario {
    name: &'static str,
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

fn scenario(name: &'static str, raw: RawPoolState, coin_in: usize, coin_out: usize) -> Scenario {
    let pool = build_pool(&raw).expect("benchmark pool builds");
    let tokens = raw
        .token_decimals
        .iter()
        .enumerate()
        .map(|(index, decimals)| {
            token(u8::try_from(index).expect("few coins"), u32::from(*decimals))
        })
        .collect::<Vec<_>>();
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
    Scenario { name, state, token_in: tokens[coin_in].clone(), token_out: tokens[coin_out].clone() }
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

fn stable_ng(balances: Vec<U256>, amp: u64) -> RawPoolState {
    RawPoolState {
        offpeg_fee_multiplier: Some(U256::from(20_000_000_000u64)),
        ..stable(CurveVariant::StableSwapNG, balances, vec![18, 18], amp, 4_000_000)
    }
}

/// A two-coin CryptoSwap pool whose balances sit exactly at its price scale, so `D` is the sum
/// of the two normalized balances.
fn balanced_two_crypto(variant: CurveVariant, amp: u64) -> RawPoolState {
    let price_scale = U256::from(2 * WAD);
    RawPoolState {
        variant,
        balances: vec![wad(5_000_000), wad(2_500_000)],
        token_decimals: vec![18, 18],
        amp: U256::from(amp),
        mid_fee: Some(U256::from(3_000_000u64)),
        out_fee: Some(U256::from(30_000_000u64)),
        fee_gamma: Some(U256::from(230_000_000_000_000u64)),
        price_scale: Some(vec![price_scale]),
        d: Some(wad(10_000_000)),
        gamma: Some(U256::from(11_809_167_828_997u64)),
        eth_variant: Some(true),
        ..Default::default()
    }
}

/// A CryptoSwap pool without fees. The balance-only swap update leaves the fee in the pool, so
/// any fee makes the post-swap price jump above spot and no target below spot is reachable.
fn zero_fee(raw: RawPoolState) -> RawPoolState {
    let fee = Some(U256::ZERO);
    RawPoolState { mid_fee: fee, out_fee: fee, ..raw }
}

fn tri_crypto_ng() -> RawPoolState {
    let value = |text: &str| U256::from_str(text).expect("valid integer");
    RawPoolState {
        variant: CurveVariant::TriCryptoNG,
        balances: vec![
            value("2466241139205"),
            value("4200057336"),
            value("1595469030050811720465"),
        ],
        token_decimals: vec![6, 8, 18],
        amp: value("1707629"),
        mid_fee: Some(value("3000000")),
        out_fee: Some(value("30000000")),
        fee_gamma: Some(value("500000000000000")),
        d: Some(value("7457948167729606869978625")),
        gamma: Some(value("11809167828997")),
        price_scale: Some(vec![value("59372627314351316239076"), value("1565715369034455123313")]),
        ..Default::default()
    }
}

fn scenarios() -> Vec<Scenario> {
    let two_coin = || vec![wad(50_000_000), wad(48_000_000)];
    let three_pool = vec![
        U256::from(63_975_337_809_806_329_031_583_135u128),
        U256::from(61_219_263_170_093u128),
        U256::from(37_832_425_459_809u128),
    ];
    let mut meta = stable(
        CurveVariant::StableSwapMeta,
        vec![wad(500_000), wad(480_000)],
        vec![18, 18],
        50_000,
        4_000_000,
    );
    meta.dynamic_rates = Some(vec![None, Some(U256::from(1_030_000_000_000_000_000u128))]);
    let alend = RawPoolState {
        offpeg_fee_multiplier: Some(U256::from(20_000_000_000u64)),
        ..stable(
            CurveVariant::StableSwapALend,
            vec![wad(20_000_000), U256::from(18_000_000_000_000u128)],
            vec![18, 6],
            20_000,
            2_000_000,
        )
    };
    vec![
        scenario(
            "v0",
            stable(CurveVariant::StableSwapV0, two_coin(), vec![18, 18], 2_000, 1_000_000),
            0,
            1,
        ),
        scenario(
            "v1_two_coin",
            stable(CurveVariant::StableSwapV1, two_coin(), vec![18, 18], 2_000, 1_000_000),
            0,
            1,
        ),
        scenario(
            "v1_three_coin",
            stable(CurveVariant::StableSwapV1, three_pool, vec![18, 6, 6], 4_000, 1_500_000),
            0,
            1,
        ),
        scenario(
            "v2",
            stable(CurveVariant::StableSwapV2, two_coin(), vec![18, 18], 200_000, 4_000_000),
            0,
            1,
        ),
        scenario(
            "steth",
            stable(CurveVariant::StableSwapSTETH, two_coin(), vec![18, 18], 5_000, 1_000_000),
            0,
            1,
        ),
        scenario("alend", alend, 0, 1),
        scenario("ng_imbalanced_a400", stable_ng(vec![wad(1_500_000), wad(700_000)], 40_000), 0, 1),
        scenario("ng_deep_a2000", stable_ng(two_coin(), 200_000), 0, 1),
        scenario("ng_flat_a5000", stable_ng(two_coin(), 500_000), 0, 1),
        scenario("meta", meta, 0, 1),
        scenario(
            "two_crypto_stable",
            balanced_two_crypto(CurveVariant::TwoCryptoStable, 25_000),
            0,
            1,
        ),
        scenario(
            "two_crypto_ng",
            balanced_two_crypto(CurveVariant::TwoCryptoNG, 5_400_000_000),
            0,
            1,
        ),
        scenario(
            "two_crypto_v1",
            balanced_two_crypto(CurveVariant::TwoCryptoV1, 5_400_000_000),
            0,
            1,
        ),
        scenario("tri_crypto_ng", tri_crypto_ng(), 2, 0),
        scenario(
            "two_crypto_stable_zero_fee",
            zero_fee(balanced_two_crypto(CurveVariant::TwoCryptoStable, 25_000)),
            0,
            1,
        ),
        scenario(
            "two_crypto_ng_zero_fee",
            zero_fee(balanced_two_crypto(CurveVariant::TwoCryptoNG, 5_400_000_000)),
            0,
            1,
        ),
        scenario(
            "two_crypto_v1_zero_fee",
            zero_fee(balanced_two_crypto(CurveVariant::TwoCryptoV1, 5_400_000_000)),
            0,
            1,
        ),
        scenario("tri_crypto_ng_zero_fee", zero_fee(tri_crypto_ng()), 2, 0),
    ]
}

/// The target as `(numerator, denominator)` in atomic units, at `multiplier` times spot.
fn target_price(scenario: &Scenario, multiplier: f64) -> (BigUint, BigUint) {
    let spot = scenario
        .state
        .spot_price(&scenario.token_in, &scenario.token_out)
        .expect("benchmark pool has a spot price");
    let decimals_gap = scenario
        .token_out
        .decimals
        .cast_signed() -
        scenario.token_in.decimals.cast_signed();
    let atomic_price = spot * multiplier * 10f64.powi(decimals_gap);
    (
        BigUint::from_f64(atomic_price * TARGET_SCALE).expect("finite target"),
        BigUint::from_f64(TARGET_SCALE).expect("finite scale"),
    )
}

fn to_limbs(value: &BigUint) -> U256Limbs {
    let mut limbs = [0u64; 4];
    for (slot, digit) in limbs
        .iter_mut()
        .zip(value.iter_u64_digits())
    {
        *slot = digit;
    }
    limbs
}

fn configure(group: &mut criterion::BenchmarkGroup<'_, criterion::measurement::WallTime>) {
    group
        .sample_size(SAMPLE_SIZE)
        .warm_up_time(WARM_UP_TIME)
        .measurement_time(MEASUREMENT_TIME);
}

fn bench_query_supply_to_price(c: &mut Criterion) {
    let mut group = c.benchmark_group("query_supply_to_price");
    configure(&mut group);
    for scenario in scenarios() {
        for (shape, multiplier) in SHAPES {
            let (numerator, denominator) = target_price(&scenario, multiplier);
            let (numerator, denominator) = (to_limbs(&numerator), to_limbs(&denominator));
            group.bench_function(BenchmarkId::new(scenario.name, shape), |b| {
                b.iter(|| {
                    black_box(scenario.state.query_supply_to_price(
                        &scenario.token_in,
                        &scenario.token_out,
                        numerator,
                        denominator,
                    ))
                })
            });
        }
    }
    group.finish();
}

fn bench_query_pool_swap(c: &mut Criterion, group_name: &str, tolerance: f64) {
    let mut group = c.benchmark_group(group_name);
    configure(&mut group);
    for scenario in scenarios() {
        for (shape, multiplier) in SHAPES {
            let (numerator, denominator) = target_price(&scenario, multiplier);
            let params = QueryPoolSwapParams::new(
                scenario.token_in.clone(),
                scenario.token_out.clone(),
                SwapConstraint::PoolTargetPrice {
                    target: Price::new(numerator, denominator),
                    tolerance,
                    min_amount_in: None,
                    max_amount_in: None,
                },
            );
            group.bench_function(BenchmarkId::new(scenario.name, shape), |b| {
                b.iter(|| black_box(scenario.state.query_pool_swap(&params)))
            });
        }
    }
    group.finish();
}

fn bench_query_pool_swap_zero_tolerance(c: &mut Criterion) {
    bench_query_pool_swap(c, "query_pool_swap_tol_0", 0.0);
}

fn bench_query_pool_swap_micro_tolerance(c: &mut Criterion) {
    bench_query_pool_swap(c, "query_pool_swap_tol_1e-6", 1e-6);
}

criterion_group!(
    benches,
    bench_query_supply_to_price,
    bench_query_pool_swap_zero_tolerance,
    bench_query_pool_swap_micro_tolerance
);
criterion_main!(benches);
