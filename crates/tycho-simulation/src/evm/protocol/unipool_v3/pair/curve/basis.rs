// SPDX-License-Identifier: LicenseRef-Fynd-License-1.1
//! `UniPoolPairPriceEma`'s math on the curve: the reserves a swap prices on once the band holds its
//! price, the price it ends at, and the classified solve.

use super::{
    super::{
        fixedpoint::{self as fp, MAX_UINT128, WAD},
        Result, U256,
    },
    cryptoswap::{get_p, try_get_d, ZERO},
    cryptoswap_verified::try_get_d_verified,
    effective_state::{try_fast_reconstruct, try_reconstruct_for_credit, try_reconstruct_for_debt},
    types::{Priceability, State, MAX_D, MAX_X, MIN_D, MIN_X},
};

/// The marginal spot in the band's orientation, `getP·priceScale/WAD`, rounded up or down.
///
/// port of UniPoolPairPriceEma._spotFromGetP (UniPoolPairPriceEma.sol:252).
pub(in crate::evm::protocol::unipool_v3) fn spot_from_get_p(
    get_p_wad: U256,
    price_scale: U256,
    round_up: bool,
) -> Result<U256> {
    if round_up {
        fp::full_mul_div_up(get_p_wad, price_scale, WAD)
    } else {
        fp::full_mul_div(get_p_wad, price_scale, WAD)
    }
}

/// The marginal spot where an anchored leg on `curve` stopped, on its cached `d`, rounded outward
/// in the walk's direction (up for a token1-out leg).
///
/// port of UniPoolPairPriceEma._walkEndSpot (UniPoolPairPriceEma.sol:263).
pub(in crate::evm::protocol::unipool_v3) fn walk_end_spot(
    curve: &State,
    is_token0_out: bool,
) -> Result<U256> {
    spot_from_get_p(get_p_on_cached_d(curve)?, curve.price_scale, !is_token0_out)
}

/// `walk_end` when it lies outside both the anchor and the committed spot, else the anchor
/// unchanged; outward only, never zero.
///
/// port of UniPoolPairPriceEma._walkedAnchor (UniPoolPairPriceEma.sol:278).
pub(in crate::evm::protocol::unipool_v3) fn walked_anchor(
    anchor: U256,
    walk_end: U256,
    spot: U256,
    is_token0_out: bool,
) -> U256 {
    if is_token0_out {
        return if !walk_end.is_zero() && walk_end < anchor && walk_end < spot {
            walk_end
        } else {
            anchor
        };
    }
    if walk_end > anchor && walk_end > spot {
        walk_end
    } else {
        anchor
    }
}

/// Whether the cached `d` and the reserves admit a basis at all (`d` in `[MIN_D, MAX_D]`, both
/// reserves nonzero); false prices the leg raw.
///
/// port of UniPoolPairPriceEma._basisInDomain (UniPoolPairPriceEma.sol:409).
pub(in crate::evm::protocol::unipool_v3) fn basis_in_domain(curve: &State) -> bool {
    curve.d >= MIN_D && curve.d <= MAX_D && !curve.reserve0.is_zero() && !curve.reserve1.is_zero()
}

/// The value-unit `get_p` of `curve`'s raw reserves on its cached `d`.
///
/// port of UniPoolPairPriceEma._getPOnCachedD (UniPoolPairPriceEma.sol:423).
pub(in crate::evm::protocol::unipool_v3) fn get_p_on_cached_d(curve: &State) -> Result<U256> {
    let (value0, value1) = value_balances(curve)?;
    get_p(curve.ann, curve.gamma, value0, value1, curve.d)
}

/// The consumed-side anchor when it is displaced beyond the floored spot, else zero.
///
/// port of UniPoolPairPriceEma._executionPick (UniPoolPairPriceEma.sol:435).
pub(in crate::evm::protocol::unipool_v3) fn execution_pick(
    get_p: U256,
    price_scale: U256,
    is_token0_out: bool,
    anchor: U256,
) -> Result<U256> {
    if get_p.is_zero() {
        return Ok(ZERO);
    }
    let spot = spot_from_get_p(get_p, price_scale, false)?;
    if is_token0_out {
        if anchor >= spot {
            return Ok(ZERO);
        }
        return Ok(anchor);
    }
    if anchor <= spot {
        return Ok(ZERO);
    }
    Ok(anchor)
}

/// Writes the effective reserves at `pick` into `curve` in place; a failed solve, or a zero or
/// `uint128`-overflowing reserve, leaves it raw. Returns whether `curve` now carries the effective
/// reserves.
///
/// port of UniPoolPairPriceEma._applyExecutionBasis (UniPoolPairPriceEma.sol:461).
pub(in crate::evm::protocol::unipool_v3) fn apply_execution_basis(
    curve: &mut State,
    is_token0_out: bool,
    pick: U256,
) -> Result<bool> {
    // targetP = isToken0Out ? pick.fullMulDiv(WAD, priceScale) : pick.fullMulDivUp(WAD, priceScale)
    let target_p = if is_token0_out {
        fp::full_mul_div(pick, WAD, curve.price_scale)?
    } else {
        fp::full_mul_div_up(pick, WAD, curve.price_scale)?
    };
    let (ok, x0, x1) = reconstruct_basis(curve, !is_token0_out, target_p)?;
    if !ok {
        return Ok(false);
    }
    let r0 = fp::div(x0, curve.precision0)?;
    let r1 = fp::div(fp::full_mul_div(x1, WAD, curve.price_scale)?, curve.precision1)?;
    if r0.is_zero() || r1.is_zero() || r0 > MAX_UINT128 || r1 > MAX_UINT128 {
        return Ok(false);
    }
    // curve_.reserve0 = uint128(r0); curve_.reserve1 = uint128(r1)
    curve.reserve0 = r0 & MAX_UINT128;
    curve.reserve1 = r1 & MAX_UINT128;
    Ok(true)
}

/// The effective value-unit reserves at `target_p` on the live D: the fast tier warm-started from
/// the live balance product, the canonical bisection on a miss. `(ok, x0, x1)`.
///
/// port of UniPoolPairPriceEma._reconstructBasis (UniPoolPairPriceEma.sol:493).
fn reconstruct_basis(
    curve: &State,
    favor_credit: bool,
    target_p: U256,
) -> Result<(bool, U256, U256)> {
    // uWarm = (reserve0 * precision0) * (reserve1 * precision1).fullMulDiv(priceScale, WAD)
    let a = fp::mul(curve.reserve0, curve.precision0)?;
    let b = fp::full_mul_div(fp::mul(curve.reserve1, curve.precision1)?, curve.price_scale, WAD)?;
    let u_warm = fp::mul(a, b)?;
    let (ok, x0, x1, _) =
        try_fast_reconstruct(curve.ann, curve.gamma, curve.d, target_p, favor_credit, u_warm)?;
    if ok {
        return Ok((ok, x0, x1));
    }
    if favor_credit {
        try_reconstruct_for_credit(curve.ann, curve.gamma, curve.d, target_p)
    } else {
        try_reconstruct_for_debt(curve.ann, curve.gamma, curve.d, target_p)
    }
}

/// `curve`'s reserves in the value unit: `(reserve0·precision0,
/// reserve1·precision1·priceScale/WAD)`.
///
/// port of UniPoolPairPriceEma._valueBalances (UniPoolPairPriceEma.sol:1133).
pub(in crate::evm::protocol::unipool_v3) fn value_balances(curve: &State) -> Result<(U256, U256)> {
    let value0 = fp::mul(curve.reserve0, curve.precision0)?;
    let value1 =
        fp::full_mul_div(fp::mul(curve.reserve1, curve.precision1)?, curve.price_scale, WAD)?;
    Ok((value0, value1))
}

/// D re-solved from value-unit balances (verifying `d_candidate` when nonzero) and the pre-scale
/// spot `get_p`; any domain failure is a status: `OutOfBounds` for absolute scale, `OutOfRatio` for
/// relative geometry. `(status, d, live_spot_wad)`.
///
/// port of UniPoolPairPriceEma._solveDAndSpot (UniPoolPairPriceEma.sol:1178).
pub(in crate::evm::protocol::unipool_v3) fn solve_d_and_spot(
    ann: U256,
    gamma: U256,
    value0: U256,
    value1: U256,
    d_candidate: U256,
) -> Result<(Priceability, U256, U256)> {
    let hi = fp::max(value0, value1);
    if hi < MIN_X || hi > MAX_X {
        return Ok((Priceability::OutOfBounds, ZERO, ZERO));
    }
    let (d, ok) = if d_candidate.is_zero() {
        try_get_d(ann, gamma, value0, value1)?
    } else {
        try_get_d_verified(ann, gamma, value0, value1, d_candidate)?
    };
    if !ok {
        return Ok((
            if d.is_zero() { Priceability::OutOfRatio } else { Priceability::OutOfBounds },
            ZERO,
            ZERO,
        ));
    }
    Ok((Priceability::Priced, d, get_p(ann, gamma, value0, value1, d)?))
}
