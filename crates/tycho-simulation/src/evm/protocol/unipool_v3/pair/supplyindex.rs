// SPDX-License-Identifier: LicenseRef-Fynd-License-1.1
//! `UniPoolPairSupplyIndex`: what a supply share is worth, and the fee the interest pays.

use ruint::uint;

use super::{
    fixedpoint::{self, evm, CUT_FRACTION_SCALE, MAX_UINT128, PIPS, RAY},
    Result, Revert, U256,
};

/// Supply shares as underlying at the supply index `l`: `shares·L/RAY`, rounded down.
///
/// port of UniPoolPairSupplyIndex._toUnderlying (UniPoolPairSupplyIndex.sol:51).
pub(super) fn to_underlying(shares: U256, l: U256) -> Result<U256> {
    fixedpoint::full_mul_div(shares, l, RAY)
}

/// The protocol fee pot's physically present slice: `protocolFeesAccumulated −
/// unrealizedInterestCut`, clamped at zero.
///
/// port of UniPoolPairSupplyIndex._realizedFeeReserve (UniPoolPairSupplyIndex.sol:324).
pub(super) fn realized_fee_reserve(
    protocol_fees_accumulated: U256,
    unrealized_interest_cut: U256,
) -> U256 {
    fixedpoint::zero_floor_sub(protocol_fees_accumulated, unrealized_interest_cut)
}

/// The supplier-net outstanding unpaid interest: `scaledBorrow·M/RAY` rounded down (one less when
/// the carried cut fraction exceeds the product's remainder), less `totalBorrowed`, less
/// `unrealizedInterestCut`, each clamped at zero.
///
/// port of UniPoolPairSupplyIndex._supplierUnpaidInterest (UniPoolPairSupplyIndex.sol:426).
pub(super) fn supplier_unpaid_interest(
    scaled_borrow: U256,
    m: U256,
    total_borrowed: U256,
    unrealized_interest_cut: U256,
    cut_fraction: U256,
) -> Result<U256> {
    // aggregate debt DOWN: this value caps the outstanding front
    let mut unpaid_interest = fixedpoint::full_mul_div(scaled_borrow, m, RAY)?;
    // if (cutFraction * (RAY / CUT_FRACTION_SCALE) > mulmod(scaledBorrow, M, RAY)): two constants a
    // checked division apart (1e27 / 1e21), then a checked product, compared with the 512-bit
    // remainder
    let carry = fixedpoint::mul(cut_fraction, fixedpoint::div(RAY, CUT_FRACTION_SCALE)?)?;
    if carry > evm::mulmod(scaled_borrow, m, RAY) {
        unpaid_interest = fixedpoint::zero_floor_sub(unpaid_interest, U256::ONE);
    }
    // supplierUnpaid_ =
    // unpaidInterest.zeroFloorSub(totalBorrowed).zeroFloorSub(unrealizedInterestCut)
    Ok(fixedpoint::zero_floor_sub(
        fixedpoint::zero_floor_sub(unpaid_interest, total_borrowed),
        unrealized_interest_cut,
    ))
}

/// The reserve's value `(reserveShares·L + fraction)/RAY + dust`, split at the raw unit: `(basis,
/// fraction)`, the whole raw units (the LP basis) and the sub-unit part left under them (RAY, below
/// RAY).
///
/// port of UniPoolPairSupplyIndex._reserveValue (UniPoolPairSupplyIndex.sol:94).
fn reserve_value(
    reserve_shares: U256,
    l: U256,
    dust: U256,
    fraction: U256,
) -> Result<(U256, U256)> {
    // uint256 subUnit = reserveShares * (L % RAY) + fraction: checked (no unchecked block)
    let sub_unit =
        fixedpoint::add(fixedpoint::mul(reserve_shares, fixedpoint::rem(l, RAY)?)?, fraction)?;
    // basis_ = reserveShares * (L / RAY) + subUnit / RAY + dust
    let whole = fixedpoint::mul(reserve_shares, fixedpoint::div(l, RAY)?)?;
    let basis = fixedpoint::add(fixedpoint::add(whole, fixedpoint::div(sub_unit, RAY)?)?, dust)?;
    Ok((basis, fixedpoint::rem(sub_unit, RAY)?))
}

/// Folds a pricing-reserve inflow (`amount` whole raw units and `added_fraction`, RAY) into shares
/// at the supply index `l`, the banked remainder (`dust`, `fraction`) carried: `(shares, newDust,
/// newFraction)`.
///
/// port of UniPoolPairSupplyIndex._foldReserveInflow (UniPoolPairSupplyIndex.sol:115).
pub(super) fn fold_reserve_inflow(
    amount: U256,
    added_fraction: U256,
    dust: U256,
    fraction: U256,
    l: U256,
) -> Result<(U256, U256, U256)> {
    // if ((amount | addedFraction | dust | fraction) >> 128 != 0) revert SafeCastLib.Overflow()
    if !evm::shr_u(128, evm::or(evm::or(evm::or(amount, added_fraction), dust), fraction)).is_zero()
    {
        return Err(Revert::Overflow);
    }
    // unchecked: remainderRay = (dust + amount) * RAY + fraction + addedFraction, wrapping (it
    // cannot: four uint128-bounded terms)
    let mut remainder_ray =
        evm::add(evm::add(evm::mul(evm::add(dust, amount), RAY), fraction), added_fraction);
    // round DOWN: shares_ = remainderRay / L; remainderRay %= L
    let shares = fixedpoint::div(remainder_ray, l)?;
    remainder_ray = fixedpoint::rem(remainder_ray, l)?;
    Ok((shares, evm::div(remainder_ray, RAY), evm::rem(remainder_ray, RAY)))
}

/// `fold_reserve_inflow`'s dual: the banked remainder pays first, the rest burns up to
/// `reserve_shares`, the over-burn banks: `(shares, newDust, newFraction)`.
///
/// port of UniPoolPairSupplyIndex._foldReserveOutflow (UniPoolPairSupplyIndex.sol:142).
pub(super) fn fold_reserve_outflow(
    amount: U256,
    reserve_shares: U256,
    dust: U256,
    fraction: U256,
    l: U256,
) -> Result<(U256, U256, U256)> {
    if amount <= dust {
        // the banked remainder covers the outflow: no share burns (unchecked `dust - amount`,
        // `amount <= dust`)
        return Ok((U256::ZERO, evm::sub(dust, amount), fraction));
    }
    // unchecked: amount > dust
    let deficit = evm::sub(amount, dust);
    let mut shares;
    let mut over_burn = U256::ZERO;
    // round UP: burn at least the departed whole units the banked dust does not cover
    if evm::shr_u(128, deficit).is_zero() {
        // unchecked: a uint128 deficit times RAY stays under 2^218, and `rem < L`; a zero `L` still
        // panics
        let deficit_ray = evm::mul(deficit, RAY);
        shares = fixedpoint::div(deficit_ray, l)?;
        let rem = fixedpoint::rem(deficit_ray, l)?;
        if !rem.is_zero() {
            shares = evm::add(shares, U256::ONE);
            over_burn = evm::sub(l, rem);
        }
    } else {
        // a write-down's loss is unbounded: the 512-bit product
        shares = fixedpoint::full_mul_div_up(deficit, RAY, l)?;
        // overBurn = (L - mulmod(deficit, RAY, L)) % L: checked, outside the unchecked blocks
        over_burn = fixedpoint::rem(fixedpoint::sub(l, evm::mulmod(deficit, RAY, l))?, l)?;
    }
    // unchecked: when the banked fraction fills the rest of a share, the burn rounded up to at
    // least one share and that share is the one the fraction already paid for
    let remainder_ray;
    if fraction >= evm::sub(l, over_burn) {
        shares = evm::sub(shares, U256::ONE);
        remainder_ray = evm::sub(fraction, evm::sub(l, over_burn));
    } else {
        remainder_ray = evm::add(over_burn, fraction);
    }
    if shares > reserve_shares {
        // depletion: the outflow takes the whole value, every share burns
        return Ok((reserve_shares, U256::ZERO, U256::ZERO));
    }
    Ok((shares, evm::div(remainder_ray, RAY), evm::rem(remainder_ray, RAY)))
}

/// What a lent principal carries above its shares' image at `l`: `(whole, fraction)`, the whole raw
/// units of `lentPrincipal − shares·L/RAY` (zero when the image covers it) and its sub-unit part
/// (RAY).
///
/// port of UniPoolPairSupplyIndex._unrepresented (UniPoolPairSupplyIndex.sol:203).
pub(super) fn unrepresented(lent_principal: U256, shares: U256, l: U256) -> Result<(U256, U256)> {
    let (image, image_fraction) = reserve_value(shares, l, U256::ZERO, U256::ZERO)?;
    if lent_principal <= image {
        return Ok((U256::ZERO, U256::ZERO));
    }
    let mut whole = fixedpoint::sub(lent_principal, image)?;
    let mut fraction = U256::ZERO;
    if !image_fraction.is_zero() {
        // the image's sub-unit part comes off the excess: one whole unit borrowed into the fraction
        // (checked `--`)
        whole = fixedpoint::sub(whole, U256::ONE)?;
        fraction = fixedpoint::sub(RAY, image_fraction)?;
    }
    Ok((whole, fraction))
}

/// One step of borrower interest (`m_old` to `m_new`) into the supply index `l` and the protocol's
/// exact share: `(newL, protocolCut, cutFraction)`.
///
/// port of UniPoolPairSupplyIndex._accrueSupplyIndex (UniPoolPairSupplyIndex.sol:233).
pub(super) fn accrue_supply_index(
    l: U256,
    m_old: U256,
    m_new: U256,
    scaled_borrow: U256,
    total_supply_shares: U256,
    protocol_interest_fee_pips: U256,
    cut_fraction: U256,
) -> Result<(U256, U256, U256)> {
    // uint256 deltaM = mNew - mOld: reverts on a (forbidden) decrease
    let delta_m = fixedpoint::sub(m_new, m_old)?;
    if delta_m.is_zero() || scaled_borrow.is_zero() {
        return Ok((l, U256::ZERO, cut_fraction));
    }
    let cut_move = fixedpoint::mul(delta_m, protocol_interest_fee_pips)?;
    // round DOWN at the carry's scale: protocolCut_ = scaledBorrow.fullMulDiv(cutMove, RAY * PIPS)
    let mut protocol_cut = fixedpoint::full_mul_div(scaled_borrow, cut_move, RAY_PIPS)?;
    // cutFraction_ = cutFraction + mulmod(scaledBorrow, cutMove, RAY * PIPS) / (RAY * PIPS /
    // CUT_FRACTION_SCALE)
    let carried =
        fixedpoint::div(evm::mulmod(scaled_borrow, cut_move, RAY_PIPS), RAY_PIPS_PER_CUT_UNIT)?;
    let mut new_cut_fraction = fixedpoint::add(cut_fraction, carried)?;
    // protocolCut_ += cutFraction_ / CUT_FRACTION_SCALE; cutFraction_ %= CUT_FRACTION_SCALE
    protocol_cut =
        fixedpoint::add(protocol_cut, fixedpoint::div(new_cut_fraction, CUT_FRACTION_SCALE)?)?;
    new_cut_fraction = fixedpoint::rem(new_cut_fraction, CUT_FRACTION_SCALE)?;
    if total_supply_shares.is_zero() {
        // zero-supply guard: nobody holds shares, so the index cannot move
        return Ok((l, protocol_cut, new_cut_fraction));
    }
    // round DOWN at RAY precision: newL_ = L + scaledBorrow.fullMulDiv(deltaM * (PIPS - fee), PIPS
    // * totalSupplyShares), the arguments left to right
    let supplier_move =
        fixedpoint::mul(delta_m, fixedpoint::sub(PIPS, protocol_interest_fee_pips)?)?;
    let denominator = fixedpoint::mul(PIPS, total_supply_shares)?;
    let new_l =
        fixedpoint::add(l, fixedpoint::full_mul_div(scaled_borrow, supplier_move, denominator)?)?;
    Ok((new_l, protocol_cut, new_cut_fraction))
}

/// Caps the lent shares' part of one index step at the lend budget: `(lentStep, reserveCredit,
/// reserveCreditFraction)`, the step after the cap and what the reserve's value takes on top of its
/// shares' step.
///
/// port of UniPoolPairSupplyIndex._capLentAccrual (UniPoolPairSupplyIndex.sol:275).
pub(super) fn cap_lent_accrual(
    step: U256,
    reserve_shares: U256,
    total_supply_shares: U256,
    lend_budget: U256,
    lent_total: U256,
) -> Result<(U256, U256, U256)> {
    // without a reserve share to credit, the step stays spread over every share
    if lent_total <= lend_budget || step.is_zero() || reserve_shares.is_zero() {
        return Ok((step, U256::ZERO, U256::ZERO));
    }
    // round UP: counted = totalSupplyShares.zeroFloorSub(reserveShares).fullMulDivUp(lendBudget,
    // lentTotal)
    let counted = fixedpoint::full_mul_div_up(
        fixedpoint::zero_floor_sub(total_supply_shares, reserve_shares),
        lend_budget,
        lent_total,
    )?;
    // round DOWN twice: countedStep = step.fullMulDiv(totalSupplyShares, reserveShares + counted),
    // then the lent part
    let counted_step = fixedpoint::full_mul_div(
        step,
        total_supply_shares,
        fixedpoint::add(reserve_shares, counted)?,
    )?;
    let lent_step = fixedpoint::full_mul_div(counted_step, lend_budget, lent_total)?;
    let reserve_step = fixedpoint::sub(counted_step, lent_step)?;
    // reserveCredit_ = reserveShares.fullMulDiv(reserveStep, RAY).min(type(uint128).max): saturates
    // at the fold's domain
    let reserve_credit =
        fixedpoint::min(fixedpoint::full_mul_div(reserve_shares, reserve_step, RAY)?, MAX_UINT128);
    Ok((lent_step, reserve_credit, evm::mulmod(reserve_shares, reserve_step, RAY)))
}

/// The aggregate debt `scaledBorrow·M/RAY`, rounded up.
///
/// port of UniPoolPairSupplyIndex._aggregateDebt (UniPoolPairSupplyIndex.sol:313).
pub(super) fn aggregate_debt(scaled_borrow: U256, m: U256) -> Result<U256> {
    // debt_ = scaledBorrow.fullMulDivUp(M, RAY): UP, debt to the pool
    fixedpoint::full_mul_div_up(scaled_borrow, m, RAY)
}

/// One accrual step's protocol cut into the fee pot, saturating at `uint128`, the tracked cut
/// following what the pot took: `(pot, cut)`.
///
/// port of UniPoolPairSupplyIndex._bookInterestCut (UniPoolPairSupplyIndex.sol:338).
pub(super) fn book_interest_cut(
    protocol_fees_accumulated: U256,
    unrealized_interest_cut: U256,
    protocol_cut: U256,
) -> Result<(U256, U256)> {
    // pot_ = FixedPointMathLib.min(protocolFeesAccumulated + protocolCut, type(uint128).max)
    let pot =
        fixedpoint::min(fixedpoint::add(protocol_fees_accumulated, protocol_cut)?, MAX_UINT128);
    // cut_ = pot_ - _realizedFeeReserve(protocolFeesAccumulated, unrealizedInterestCut)
    let cut = fixedpoint::sub(
        pot,
        realized_fee_reserve(protocol_fees_accumulated, unrealized_interest_cut),
    )?;
    Ok((pot, cut))
}

/// The unrealized cut still backed by the surviving unpaid interest after a write-off shrank it
/// from `unpaid_before` to `unpaid_after`.
///
/// port of UniPoolPairSupplyIndex._survivingInterestCut (UniPoolPairSupplyIndex.sol:380).
pub(super) fn surviving_interest_cut(
    unrealized_interest_cut: U256,
    unpaid_before: U256,
    unpaid_after: U256,
) -> Result<U256> {
    if unpaid_after.is_zero() || unpaid_before.is_zero() {
        return Ok(U256::ZERO);
    }
    // round DOWN: min(unrealizedInterestCut, unrealizedInterestCut.fullMulDiv(unpaidAfter,
    // unpaidBefore))
    let share = fixedpoint::full_mul_div(unrealized_interest_cut, unpaid_after, unpaid_before)?;
    Ok(fixedpoint::min(unrealized_interest_cut, share))
}

/// A write-off's split of the tracked cut into the survivors' slice and the dead one: `(surviving,
/// dead)`.
///
/// port of UniPoolPairSupplyIndex._splitInterestCut (UniPoolPairSupplyIndex.sol:401).
pub(super) fn split_interest_cut(
    unrealized_interest_cut: U256,
    unpaid_before: U256,
    unpaid_after: U256,
) -> Result<(U256, U256)> {
    let surviving = surviving_interest_cut(unrealized_interest_cut, unpaid_before, unpaid_after)?;
    let mut dead = fixedpoint::sub(unrealized_interest_cut, surviving)?;
    // round DOWN the dead slice too; the operands short-circuit left to right: the mulmod runs only
    // on a nonzero dead slice and modulus
    if !dead.is_zero() &&
        !unpaid_before.is_zero() &&
        !evm::mulmod(unrealized_interest_cut, unpaid_after, unpaid_before).is_zero()
    {
        // --dead_: checked, `dead_ != 0`
        dead = fixedpoint::sub(dead, U256::ONE)?;
    }
    Ok((surviving, dead))
}

/// One side's LP claim basis: the whole raw units of the reserve's value, rounded down.
///
/// port of UniPoolPairSupplyIndex._lpPricingBasis (UniPoolPairSupplyIndex.sol:456).
pub(super) fn lp_pricing_basis(
    reserve_shares: U256,
    l: U256,
    reserve_dust: U256,
    dust_fraction: U256,
) -> Result<U256> {
    let (basis, _) = reserve_value(reserve_shares, l, reserve_dust, dust_fraction)?;
    Ok(basis)
}

/// `RAY * PIPS` = 1e33 (UniPoolPairSupplyIndex.sol:251-252): a constant expression of two nonzero
/// constants.
const RAY_PIPS: U256 = uint!(1000000000000000000000000000000000_U256);

/// `RAY * PIPS / CUT_FRACTION_SCALE` = 1e33 / 1e21 = 1e12 (UniPoolPairSupplyIndex.sol:252).
const RAY_PIPS_PER_CUT_UNIT: U256 = uint!(1000000000000_U256);
