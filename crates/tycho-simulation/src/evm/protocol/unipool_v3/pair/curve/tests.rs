// SPDX-License-Identifier: LicenseRef-Fynd-License-1.1
//! The curve's, the ticks' and the pair's pure math against the deployed code's answers, on steps
//! that recorded swaps rarely take.

use super::{
    super::{
        fixedpoint::{
            cbrt_wad, div_up, exp_wad, full_mul_div_up, ln_wad, log2, mul_div_unchecked,
            mul_div_up, raw_sub128, saturating_add, saturating_mul, sqrt_wad, to_int128, to_int256,
            to_uint128, to_uint16, to_uint24, to_uint256, to_uint40, to_uint64,
        },
        tickmath::{tick_at_price, tick_at_price_adjusted},
        Pair, Result, TickGrid, Token, U256,
    },
    basis::{
        apply_execution_basis, basis_in_domain, execution_pick, get_p_on_cached_d,
        solve_d_and_spot, walk_end_spot, walked_anchor,
    },
    cryptoswap::{
        cardano_y_seed, get_dynamic_fee_pips, get_fee_rate, get_p, get_xcp, get_y, get_y_analytic,
        get_y_seeded, try_dy_at_y, try_get_d, try_get_dy, try_get_dy_on, try_get_y,
        try_get_y_analytic, try_get_y_seeded, try_solve_reserve_d,
    },
    cryptoswap_verified::{d_within, root_k, root_residual, try_get_d_verified},
    effective_state::{
        bracket_hi, bracket_lo, canonical_bracket, canonical_point, lattice_price,
        solve_positioning, try_fast_canonical, try_fast_reconstruct, try_reconstruct_for_credit,
        try_reconstruct_for_debt,
    },
    Bracket, State,
};

/// A pair holding what its ramp and its committed spot read.
fn pair(a: &[U256]) -> super::super::State {
    let uint = |i: usize| a[i].to::<u64>();
    let pair = Pair {
        initial_ann: uint(0),
        initial_gamma: uint(1),
        initial_a_gamma_time: uint(2),
        future_ann: uint(3),
        future_gamma: uint(4),
        future_a_gamma_time: uint(5),
        invariant_d: a[6],
        invariant_d_ann: uint(7),
        invariant_d_gamma: uint(8),
        precision0: uint(11),
        precision1: uint(12),
        price_scale: a[13],
        ..Default::default()
    };
    let token =
        [a[9], a[10]].map(|pricing_reserve| Token { pricing_reserve, ..Default::default() });
    super::super::State { pair, token, ..Default::default() }
}

/// The outputs of a function of the source, every argument and output a word, structs field by
/// field, a grid as its three fields, an `int24` as its `int256` word.
fn answer(function: &str, a: &[U256]) -> Result<Vec<U256>> {
    let flag = |i: usize| !a[i].is_zero();
    let int24 = |i: usize| i32::try_from(a[i].as_limbs()[0].cast_signed()).unwrap();
    let grid =
        |i: usize| TickGrid { ln_base: a[i].to(), min_tick: int24(i + 1), max_tick: int24(i + 2) };
    let tick = |t: i32| {
        let magnitude = U256::from(t.unsigned_abs());
        vec![if t < 0 { magnitude.wrapping_neg() } else { magnitude }]
    };
    let solved = |(x, ok): (U256, bool)| vec![x, U256::from(ok)];
    let curve = || State {
        ann: a[0],
        gamma: a[1],
        price_scale: a[2],
        d: a[3],
        precision0: a[4],
        precision1: a[5],
        reserve0: a[6],
        reserve1: a[7],
    };
    let point = |(ok, x0, x1): (bool, U256, U256)| vec![U256::from(ok), x0, x1];
    Ok(match function {
        "cbrtWad" => vec![cbrt_wad(a[0])],
        "divUp" => vec![div_up(a[0], a[1])?],
        "expWad" => vec![exp_wad(a[0])?],
        "fullMulDivUp" => vec![full_mul_div_up(a[0], a[1], a[2])?],
        "lnWad" => vec![ln_wad(a[0])?],
        "log2" => vec![log2(a[0])],
        "mulDivUp" => vec![mul_div_up(a[0], a[1], a[2])?],
        "mulDivUnchecked" => vec![mul_div_unchecked(a[0], a[1], a[2])?],
        "rawSub" => vec![raw_sub128(a[0], a[1])],
        "saturatingAdd" => vec![saturating_add(a[0], a[1])],
        "saturatingMul" => vec![saturating_mul(a[0], a[1])],
        "toUint16" => vec![U256::from(to_uint16(a[0])?)],
        "sqrtWad" => vec![sqrt_wad(a[0])],
        "toInt128" => vec![to_int128(a[0])?],
        "toInt256" => vec![to_int256(a[0])?],
        "toUint24" => vec![U256::from(to_uint24(a[0])?)],
        "toUint40" => vec![U256::from(to_uint40(a[0])?)],
        "toUint256" => vec![to_uint256(a[0])?],
        "toUint64" => vec![U256::from(to_uint64(a[0])?)],
        "toUint128" => vec![to_uint128(a[0])?],
        "_cardanoYSeed" => vec![cardano_y_seed(a[0], a[1], a[2], a[3])?],
        "_getFeeRate" => vec![get_fee_rate(a[0], a[1], a[2], a[3], a[4])?],
        "_getDynamicFeePips" => {
            vec![get_dynamic_fee_pips(&curve(), a[8].to(), a[9], a[10], a[11], a[12])?]
        }
        "_getY" => vec![get_y(a[0], a[1], a[2], a[3])?],
        "_getYSeeded" => vec![get_y_seeded(a[0], a[1], a[2], a[3], a[4])?],
        "getYAnalytic" => vec![get_y_analytic(a[0], a[1], a[2], a[3])?],
        "tryGetYAnalytic" => solved(try_get_y_analytic(a[0], a[1], a[2], a[3])?),
        "_getP" => vec![get_p(a[0], a[1], a[2], a[3], a[4])?],
        "_rootK" => vec![U256::from(root_k(a[0])?)],
        "_rootResidual" => {
            vec![root_residual(a[0], a[1], a[2], a[3], a[4], flag(5), a[6].to::<u64>())]
        }
        "_tryGetD" => solved(try_get_d(a[0], a[1], a[2], a[3])?),
        "_tryGetDVerified" => solved(try_get_d_verified(a[0], a[1], a[2], a[3], a[4])?),
        "_dWithin" => vec![U256::from(d_within(a[0], a[1], a[2], a[3], a[4], a[5], a[6])?)],
        "_tryGetY" => solved(try_get_y(a[0], a[1], a[2], a[3])?),
        "_tryGetYSeeded" => solved(try_get_y_seeded(a[0], a[1], a[2], a[3], a[4])?),
        "_trySolveReserveD" => solved(try_solve_reserve_d(&curve())?),
        "tryGetDy" => solved(try_get_dy(&curve(), a[8].to(), a[9].to(), a[10])?),
        "tryGetDyOn" => solved(try_get_dy_on(&curve(), a[8].to(), a[9].to(), a[10], a[11])?),
        "_tryDyAtY" => solved(try_dy_at_y(&curve(), a[8].to(), a[9].to(), a[10], a[11])?),
        "_getXcp" => vec![get_xcp(a[0], a[1])?],
        "_solveDAndSpot" => {
            let (status, d, spot) = solve_d_and_spot(a[0], a[1], a[2], a[3], U256::ZERO)?;
            vec![U256::from(status as u8), d, spot]
        }
        "_walkEndSpot" => vec![walk_end_spot(&curve(), flag(8))?],
        "_walkedAnchor" => vec![walked_anchor(a[0], a[1], a[2], flag(3))],
        "_executionPick" => vec![execution_pick(a[0], a[1], flag(2), a[3])?],
        "executionBasisAtSolvedD" => {
            // executionBasis on the caller's solve: its D nonzero is the freshness probe
            let mut c = curve();
            let is_token0_out = flag(8);
            let anchor = if is_token0_out { a[10] } else { a[9] };
            if basis_in_domain(&c) && !a[11].is_zero() {
                let get_p = get_p_on_cached_d(&c)?;
                let pick = execution_pick(get_p, c.price_scale, is_token0_out, anchor)?;
                if !pick.is_zero() {
                    apply_execution_basis(&mut c, is_token0_out, pick)?;
                }
            }
            vec![
                c.ann,
                c.gamma,
                c.price_scale,
                c.d,
                c.precision0,
                c.precision1,
                c.reserve0,
                c.reserve1,
            ]
        }
        "executionBasis" => {
            // the basis the swap's curve leg prices on (`sweepBasis` runs these steps inline): the
            // domain, the solve, the pick, then the basis at the picked price
            let mut c = curve();
            let is_token0_out = flag(8);
            if basis_in_domain(&c) && try_solve_reserve_d(&c)?.1 {
                let anchor = if is_token0_out { a[10] } else { a[9] };
                let get_p = get_p_on_cached_d(&c)?;
                let pick = execution_pick(get_p, c.price_scale, is_token0_out, anchor)?;
                if !pick.is_zero() {
                    apply_execution_basis(&mut c, is_token0_out, pick)?;
                }
            }
            vec![
                c.ann,
                c.gamma,
                c.price_scale,
                c.d,
                c.precision0,
                c.precision1,
                c.reserve0,
                c.reserve1,
            ]
        }
        "_canonicalBracket" => {
            let (lo, hi, p_lo, p_hi) = canonical_bracket(a[0], a[1], a[2])?;
            vec![lo, hi, p_lo, p_hi]
        }
        "bracketLo" => {
            let (lo, y_lo, p_lo) = bracket_lo(a[0], a[1], a[2])?;
            vec![lo, y_lo, p_lo]
        }
        "bracketHi" => {
            let (hi, y_hi, p_hi) = bracket_hi(a[0], a[1], a[2])?;
            vec![hi, y_hi, p_hi]
        }
        "solvePositioning" => {
            let b = Bracket {
                lo: a[4],
                hi: a[5],
                p_lo: a[6],
                p_hi: a[7],
                f_lo: a[8],
                f_hi: a[9],
                side: a[10].to::<u64>(),
                y_lo: a[11],
                y_hi: a[12],
            };
            let b = solve_positioning(a[0], a[1], a[2], a[3], b)?;
            let side = U256::from(b.side);
            vec![b.lo, b.hi, b.p_lo, b.p_hi, b.f_lo, b.f_hi, side, b.y_lo, b.y_hi]
        }
        "canonicalPoint" => point(canonical_point(a[0], a[1], a[2], a[3], flag(4), a[5])?),
        "tryFastCanonical" => point(try_fast_canonical(a[0], a[1], a[2], a[3], flag(4), a[5])?),
        "tryFastReconstruct" => {
            let (ok, x0, x1, p) = try_fast_reconstruct(a[0], a[1], a[2], a[3], flag(4), a[5])?;
            vec![U256::from(ok), x0, x1, p]
        }
        "TickMath._calcTickAtPrice" => tick(tick_at_price(a[0], grid(1))?),
        "UniPoolPairTicks._calcTickAtPrice" => tick(tick_at_price_adjusted(a[0], a[1], grid(2))?),
        "_tryReconstructForCredit" => point(try_reconstruct_for_credit(a[0], a[1], a[2], a[3])?),
        "_latticePrice" => {
            let (x, y, ok) = lattice_price(a[0], a[1], a[2], a[3])?;
            vec![x, y, U256::from(ok)]
        }
        "_tryReconstructForDebt" => point(try_reconstruct_for_debt(a[0], a[1], a[2], a[3])?),
        "_solvedCheckpoint" => {
            let pair = Pair {
                invariant_d: a[0],
                invariant_d_ann: a[1].to(),
                invariant_d_gamma: a[2].to(),
                ..Default::default()
            };
            let state = super::super::State { pair, ..Default::default() };
            let (d, _) = state.call(0, |call| Ok(call.solved_checkpoint(a[3], a[4])))?;
            vec![d]
        }
        "currentAGammaAndD" => {
            let ((ann, gamma, d), _) =
                pair(a).call(a[14].to(), |call| call.current_a_gamma_and_d())?;
            vec![ann, gamma, d]
        }
        "spotWadAndD" => {
            let ((spot, d), _) = pair(a).call(a[15].to(), |call| call.spot_wad_and_d(flag(14)))?;
            vec![spot, d]
        }
        "_accrueSupplyIndex" => {
            let (l, cut, fraction) = super::super::supplyindex::accrue_supply_index(
                a[0], a[1], a[2], a[3], a[4], a[5], a[6],
            )?;
            vec![l, cut, fraction]
        }
        "_applyFill" => {
            let (factor, whole) = super::super::execmath::apply_fill(a[0], a[1], a[2])?;
            vec![factor, U256::from(whole)]
        }
        "_calcDecayedPrice" => {
            vec![super::super::price_ema::calc_decayed_price(a[3], a[2], a[1], a[0])?]
        }
        "_calcEscrowAttribution" => vec![super::super::availability::calc_escrow_attribution(
            a[1], a[5], a[0], a[2], a[4], a[3],
        )?],
        "_supplierUnpaidInterest" => {
            vec![super::super::supplyindex::supplier_unpaid_interest(a[0], a[1], a[2], a[3], a[4])?]
        }
        "_utilizationFeePipsAt" => {
            vec![super::super::availability::utilization_fee_pips_at(a[0], a[2], a[3], a[1])?]
        }
        _ => vec![],
    })
}

#[test]
fn test_answers_as_the_deployed_code() {
    let vectors: Vec<[String; 3]> =
        serde_json::from_str(include_str!("../../assets/curve.json")).unwrap();
    for [function, input, expected] in vectors {
        let words: Vec<U256> = input
            .split(' ')
            .map(|word| word.parse().unwrap())
            .collect();
        let got = match answer(&function, &words) {
            Ok(output) => output
                .iter()
                .map(U256::to_string)
                .collect::<Vec<_>>()
                .join(" "),
            Err(revert) => revert.to_string(),
        };
        assert_eq!(got, expected, "{function}({input})");
    }
}
