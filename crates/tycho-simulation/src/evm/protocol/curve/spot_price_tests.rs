//! Spot prices of CryptoSwap pools whose coins have fewer than 18 decimals.
use alloy_primitives::U256;

use super::math::{core, Pool};
use crate::evm::protocol::u256_num::u256_to_f64;

fn u(value: &str) -> U256 {
    value.parse().expect("literal")
}

struct Case {
    name: &'static str,
    pool: Pool,
    /// `(i, j, dx, get_dy(i, j, dx))` read from the pool contract at the same block.
    quotes: Vec<(usize, usize, u128, u128)>,
}

#[expect(clippy::too_many_arguments, reason = "mirrors the pool's getters")]
fn tricrypto(
    v1: bool,
    balances: [&str; 3],
    price_scale: [&str; 2],
    d: &str,
    ann: u64,
    gamma: u64,
    mid: u64,
    out: u64,
    fee_gamma: u64,
) -> Pool {
    let balances = balances.map(u);
    let price_scale = price_scale.map(u);
    let precisions = [U256::from(10u64.pow(12)), U256::from(10u64.pow(10)), U256::from(1u64)];
    let (d, ann, gamma) = (u(d), U256::from(ann), U256::from(gamma));
    let (mid_fee, out_fee, fee_gamma) = (U256::from(mid), U256::from(out), U256::from(fee_gamma));
    if v1 {
        Pool::TriCryptoV1 {
            balances,
            precisions,
            price_scale,
            d,
            ann,
            gamma,
            mid_fee,
            out_fee,
            fee_gamma,
        }
    } else {
        Pool::TriCryptoNG {
            balances,
            precisions,
            price_scale,
            d,
            ann,
            gamma,
            mid_fee,
            out_fee,
            fee_gamma,
        }
    }
}

fn cases() -> Vec<Case> {
    vec![
        Case {
            name: "tricrypto2@12831387",
            pool: tricrypto(
                true,
                ["3053182685489", "9740566106", "1640870800761289355255"],
                ["32537261771137564468647", "1957972387056858140435"],
                "9434383184362897155579396",
                54000,
                3500000000000000,
                11000000,
                45000000,
                500000000000000,
            ),
            quotes: vec![
                (0, 1, 1000000000, 3116376),
                (0, 2, 100000000, 52115060888059671),
                (1, 0, 1000000, 318844302),
                (1, 2, 1000000, 166683954544867415),
                (2, 0, 10000000000000000, 19070061),
                (2, 1, 100000000000000000, 596209),
            ],
        },
        Case {
            name: "TricryptoUSDC@17374457",
            pool: tricrypto(
                false,
                ["104463912656", "360182336", "52526043372966562615"],
                ["42275439920223259087787", "3284352188877072033333"],
                "420116855882470289755244",
                1707629,
                11809167828997,
                3000000,
                30000000,
                500000000000000,
            ),
            quotes: vec![
                (0, 1, 1000000000, 3400365),
                (0, 2, 100000000, 49984385670138041),
                (1, 0, 1000000, 288769439),
                (1, 2, 1000000, 144911084527751359),
                (2, 0, 10000000000000000, 19864433),
                (2, 1, 100000000000000000, 682788),
            ],
        },
        Case {
            name: "tricrypto2@26702232",
            pool: tricrypto(
                true,
                ["2461062346459", "5099929179", "1609060814922568480105"],
                ["48860562862719341910581", "1566056380509462474686"],
                "7472630920713136679003420",
                1707629,
                11809167828997,
                3000000,
                30000000,
                500000000000000,
            ),
            quotes: vec![
                (0, 1, 1000000000, 2062384),
                (0, 2, 100000000, 64877237467704941),
                (1, 0, 1000000, 483778281),
                (1, 2, 1000000, 314161214435761219),
                (2, 0, 10000000000000000, 15385565),
                (2, 1, 100000000000000000, 317678),
            ],
        },
        Case {
            name: "TricryptoUSDC@26702232",
            pool: tricrypto(
                false,
                ["1207582202809", "2469240794", "783974475376298957147"],
                ["48048233753467711240948", "1545838962870510558581"],
                "3605856728434584231720667",
                821254,
                33227107850500,
                26505000,
                37920000,
                43116156504900,
            ),
            quotes: vec![
                (0, 1, 1000000000, 2052636),
                (0, 2, 100000000, 64584085039188699),
                (1, 0, 1000000, 483238957),
                (1, 2, 1000000, 313189911137238541),
                (2, 0, 10000000000000000, 15374498),
                (2, 1, 100000000000000000, 316893),
            ],
        },
        Case {
            name: "TricryptoUSDT@26702232",
            pool: tricrypto(
                false,
                ["2979218324508", "6206787078", "1952133515739312161461"],
                ["49106511305273443859437", "1560302492288688727766"],
                "9072943624529443351766841",
                344520,
                126562100000000,
                207000,
                69314000,
                4920000000000,
            ),
            quotes: vec![
                (0, 1, 1000000000, 2041065),
                (0, 2, 100000000, 64234631606873490),
                (1, 0, 1000000, 483180630),
                (1, 2, 1000000, 312500618366431035),
                (2, 0, 10000000000000000, 15358931),
                (2, 1, 100000000000000000, 315677),
            ],
        },
    ]
}

/// A two-coin pool of a 6-decimal and an 18-decimal coin, away from its price scale of 2000. The
/// balance of the second coin is solved from the invariant.
fn two_crypto(variant: &str) -> Pool {
    let precisions = [U256::from(10u64.pow(12)), U256::from(1u64)];
    let price_scale = u("2000000000000000000000");
    let d = u("10090000000000000000000000");
    let ann = U256::from(400_000u64);
    let gamma = U256::from(145_000_000_000_000u64);
    let (mid_fee, out_fee) = (U256::from(26_000_000u64), U256::from(45_000_000u64));
    let fee_gamma = U256::from(230_000_000_000_000u64);
    let x = u("5300000000000") * precisions[0];
    let y = if variant == "stable" {
        core::twocrypto_stable::get_y(0, 1, x, &[x, x], d, ann)
    } else {
        core::twocrypto_v1::newton_y_2(ann, gamma, [x, x], d, 1, true)
    }
    .expect("invariant");
    let balances = [u("5300000000000"), y * u("1000000000000000000") / price_scale];
    match variant {
        "v1" => Pool::TwoCryptoV1 {
            balances,
            precisions,
            price_scale,
            d,
            ann,
            gamma,
            mid_fee,
            out_fee,
            fee_gamma,
            eth_variant: true,
        },
        "ng" => Pool::TwoCryptoNG {
            balances,
            precisions,
            price_scale,
            d,
            ann,
            gamma,
            mid_fee,
            out_fee,
            fee_gamma,
        },
        _ => Pool::TwoCryptoStable {
            balances,
            precisions,
            price_scale,
            d,
            ann,
            mid_fee,
            out_fee,
            fee_gamma,
        },
    }
}

/// The same pool with every coin rescaled to 18 decimals, and the factor of each coin.
fn with_18_decimals(pool: &Pool) -> (Pool, Vec<U256>) {
    let mut wide = pool.clone();
    let factors = match &mut wide {
        Pool::TwoCryptoV1 { precisions, .. } |
        Pool::TwoCryptoNG { precisions, .. } |
        Pool::TwoCryptoStable { precisions, .. } => {
            std::mem::replace(precisions, [U256::from(1u64); 2]).to_vec()
        }
        Pool::TriCryptoV1 { precisions, .. } | Pool::TriCryptoNG { precisions, .. } => {
            std::mem::replace(precisions, [U256::from(1u64); 3]).to_vec()
        }
        Pool::StableSwapV0 { .. } |
        Pool::StableSwapV1 { .. } |
        Pool::StableSwapV2 { .. } |
        Pool::StableSwapSTETH { .. } |
        Pool::StableSwapALend { .. } |
        Pool::StableSwapNG { .. } |
        Pool::StableSwapMeta { .. } => panic!("not a CryptoSwap pool"),
    };
    for (k, factor) in factors.iter().enumerate() {
        wide.set_balance(k, pool.balances()[k] * factor)
            .expect("balance");
    }
    (wide, factors)
}

fn f(value: U256) -> f64 {
    u256_to_f64(value).expect("f64")
}

/// The marginal price at zero input, extrapolated from the exact swap math of the 18-decimal pool.
/// Differences between swaps cancel any distance of the stored balances from the invariant.
fn extrapolated_price(pool: &Pool, i: usize, j: usize) -> f64 {
    let (wide, factors) = with_18_decimals(pool);
    let h = wide.balances()[i] / U256::from(1_000_000u64);
    let out = |steps: u64| {
        wide.get_amount_out(i, j, h * U256::from(steps))
            .expect("swap")
    };
    let near = f(out(2) - out(1)) / f(h);
    let far = f(out(3) - out(2)) / f(h);
    (2.5 * near - 1.5 * far) * f(factors[i]) / f(factors[j])
}

#[test]
fn test_spot_price_of_mainnet_pools() {
    for case in cases() {
        for (i, j, dx, dy) in &case.quotes {
            let label = format!("{} {i}->{j}", case.name);
            assert_eq!(
                case.pool
                    .get_amount_out(*i, *j, U256::from(*dx)),
                Some(U256::from(*dy)),
                "{label}"
            );

            let (num, den) = case
                .pool
                .spot_price(*i, *j)
                .unwrap_or_else(|| panic!("{label}: no spot price"));

            // The quote is a finite swap, so it is below the spot price by the price impact. The
            // stored balances of a live pool can sit slightly above the invariant, which adds a
            // fixed amount to the output of any swap.
            let ratio = f(num) / f(den) / (f(U256::from(*dy)) / f(U256::from(*dx)));
            assert!((0.9999..1.01).contains(&ratio), "{label}: spot / get_dy = {ratio}");
        }
    }
}

#[test]
fn test_spot_price_is_the_limit_of_the_swap_price() {
    let two = ["v1", "ng", "stable"].map(|v| (v, two_crypto(v)));
    let pools = cases()
        .into_iter()
        .map(|c| (c.name, c.pool))
        .chain(two);
    for (name, pool) in pools {
        let coins = pool.balances().len();
        for (i, j) in (0..coins)
            .flat_map(|i| (0..coins).map(move |j| (i, j)))
            .filter(|(i, j)| i != j)
        {
            let expected = extrapolated_price(&pool, i, j);

            let (num, den) = pool
                .spot_price(i, j)
                .unwrap_or_else(|| panic!("{name} {i}->{j}: no spot price"));

            let error = f(num) / f(den) / expected - 1.0;
            assert!(error.abs() < 1e-6, "{name} {i}->{j}: relative error {error:e}");
        }
    }
}

/// One pool of each CryptoSwap variant.
fn one_pool_per_variant() -> Vec<(&'static str, Pool)> {
    let mut mainnet = cases().into_iter();
    let tricrypto_v1 = mainnet.next().expect("tricrypto2");
    let tricrypto_ng = mainnet.next().expect("TricryptoUSDC");
    vec![
        ("tricrypto_v1", tricrypto_v1.pool),
        ("tricrypto_ng", tricrypto_ng.pool),
        ("twocrypto_v1", two_crypto("v1")),
        ("twocrypto_ng", two_crypto("ng")),
        ("twocrypto_stable", two_crypto("stable")),
    ]
}

/// A swap in the simulation leaves its fee in the balances and keeps `D`, so the pool holds more
/// than its invariant asks for.
#[test]
fn test_spot_price_ignores_a_surplus_of_the_coin_bought() {
    for (name, pool) in one_pool_per_variant() {
        let mut surplus = pool.clone();
        surplus
            .set_balance(1, pool.balances()[1] * U256::from(1001) / U256::from(1000))
            .expect("balance");

        assert!(pool.spot_price(0, 1).is_some(), "{name}");
        assert_eq!(surplus.spot_price(0, 1), pool.spot_price(0, 1), "{name}");
    }
}

#[test]
fn test_spot_price_when_the_coin_bought_is_short_of_the_invariant() {
    for (name, pool) in one_pool_per_variant() {
        let mut short = pool.clone();
        short
            .set_balance(1, pool.balances()[1] * U256::from(999) / U256::from(1000))
            .expect("balance");

        assert_eq!(short.spot_price(0, 1), None, "{name}");
    }
}

#[test]
fn test_spot_price_of_equal_or_unknown_coins() {
    for (name, pool) in one_pool_per_variant() {
        let coins = pool.balances().len();
        for (i, j) in [(0, 0), (1, 1), (0, coins), (coins, 0)] {
            assert_eq!(pool.spot_price(i, j), None, "{name} {i}->{j}");
        }
    }
}

/// `0x7163e1d13793cd8a5d967567f0a0529af0079be9` at block 26702232: `A` and `gamma` finished ramping
/// after the last exchange, so the stored `D` is out of date. This version of the pool keeps using
/// it, and `get_dy` reverts up to 1/200 of the balance.
#[test]
fn test_spot_price_of_mainnet_pool_with_stale_d() {
    let pool = Pool::TwoCryptoNG {
        balances: [u("414666668033605733121535"), u("380256568906406558435362")],
        precisions: [U256::from(1u64); 2],
        price_scale: u("254488161013088893"),
        d: u("416273303711608447183631"),
        ann: U256::from(4_000_000u64),
        gamma: U256::from(1_990_000_000_000_000u64),
        mid_fee: U256::from(15_000_000u64),
        out_fee: U256::from(40_000_000u64),
        fee_gamma: U256::from(5_000_000_000_000_000u64),
    };

    for (i, j) in [(0, 1), (1, 0)] {
        let small = pool.balances()[i] / U256::from(200u64);
        assert_eq!(pool.get_amount_out(i, j, small), None, "{i}->{j}");
        assert_eq!(pool.spot_price(i, j), None, "{i}->{j}");
    }
}
