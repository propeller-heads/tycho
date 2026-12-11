// SPDX-License-Identifier: LicenseRef-Fynd-License-1.1
//! `UniPoolPairAvailability`: how much of a side's reserve its loans leave, and the surcharge that
//! follows from it.

use super::{
    call::word,
    fixedpoint::{self as fp, BPS},
    state::Side,
    Call, Result, U256,
};

/// The reserve-only borrow cap `reserve·borrowLimitBps/BPS`.
///
/// port of UniPoolPairAvailability._calcMaxBorrowable (UniPoolPairAvailability.sol:41).
pub(super) fn calc_max_borrowable(reserve: U256, borrow_limit_bps: U256) -> Result<U256> {
    fp::full_mul_div(reserve, borrow_limit_bps, BPS)
}

/// The lent underlying that counts: `lentTotal` up to the lend budget `lendFactorBps·reserve/BPS`.
///
/// port of UniPoolPairAvailability._calcCountedLent (UniPoolPairAvailability.sol:59).
pub(super) fn calc_counted_lent(
    reserve: U256,
    lend_factor_bps: U256,
    lent_total: U256,
) -> Result<U256> {
    Ok(fp::min(lent_total, fp::full_mul_div(lend_factor_bps, reserve, BPS)?))
}

/// `utilizationKinkBps·borrowLimitBps/BPS` as a `uint16`: the out-side depletion where the
/// surcharge ramp starts.
///
/// port of UniPoolPairAvailability._utilizationStartBps (UniPoolPairAvailability.sol:144).
pub(super) fn utilization_start_bps(
    utilization_kink_bps: U256,
    borrow_limit_bps: U256,
) -> Result<u16> {
    fp::to_uint16(fp::div(fp::mul(utilization_kink_bps, borrow_limit_bps)?, BPS)?)
}

/// The surcharge ramp at one out-side state: 0 up to `startBps` of depletion, `maxPips` at full
/// depletion, linear between, rounded up.
///
/// port of UniPoolPairAvailability._utilizationFeePipsAt (UniPoolPairAvailability.sol:160).
pub(super) fn utilization_fee_pips_at(
    attributed: U256,
    reserve: U256,
    start_bps: U256,
    max_pips: U256,
) -> Result<U256> {
    // if (attributed * BPS <= startBps * reserve) return 0
    if fp::mul(attributed, BPS)? <= fp::mul(start_bps, reserve)? {
        return Ok(U256::ZERO);
    }
    if attributed >= reserve {
        return Ok(max_pips);
    }
    // maxPips.fullMulDivUp(attributed * BPS - startBps * reserve, reserve * (BPS - startBps))
    let num = fp::sub(fp::mul(attributed, BPS)?, fp::mul(start_bps, reserve)?)?;
    let den = fp::mul(reserve, fp::sub(BPS, start_bps)?)?;
    fp::full_mul_div_up(max_pips, num, den)
}

/// The debt slice attributed to the lent escrows: the pro-rata share `debt·capLent/capTotal`,
/// floored at `debt − reserve`, capped at the lendable total.
///
/// port of UniPoolPairAvailability._calcEscrowAttribution (UniPoolPairAvailability.sol:770).
pub(super) fn calc_escrow_attribution(
    debt: U256,
    pricing_reserve: U256,
    borrow_limit_bps: U256,
    lend_borrow_bps: U256,
    lent_total: U256,
    lendable_total: U256,
) -> Result<U256> {
    let cap_lent = fp::full_mul_div(lent_total, lend_borrow_bps, BPS)?;
    // capTotal = _calcMaxBorrowable(pricingReserve, borrowLimitBps, false) + capLent
    let cap_total = fp::add(calc_max_borrowable(pricing_reserve, borrow_limit_bps)?, cap_lent)?;
    // share = capTotal == 0 ? 0 : debt.fullMulDiv(capLent, capTotal)
    let share =
        if cap_total.is_zero() { U256::ZERO } else { fp::full_mul_div(debt, cap_lent, cap_total)? };
    Ok(fp::min(lendable_total, fp::max(share, fp::zero_floor_sub(debt, pricing_reserve))))
}

impl Call<'_> {
    /// `max(frontedYield, 0)`: the debt-like slice of the signed front ledger.
    ///
    /// port of UniPoolPairAvailability._posFront (UniPoolPairAvailability.sol:105).
    pub(super) fn pos_front(&self, side: Side) -> U256 {
        // the int128 is held as its sign-extended two's-complement word: `fronted > 0` iff its sign
        // bit is clear and it is not zero
        let fronted = self.token(side).fronted_yield;
        if !fp::evm::is_neg(fronted) && !fronted.is_zero() {
            fronted
        } else {
            U256::ZERO
        }
    }

    /// The side's total borrow capacity `borrowLimitBps·reserve + lendBorrowBps·counted lent`,
    /// rounded down.
    ///
    /// port of UniPoolPairAvailability._sideCap (UniPoolPairAvailability.sol:118) and _calcSideCap
    /// (:79).
    pub(super) fn side_cap(&self, side: Side) -> Result<U256> {
        let t = self.token(side);
        let p = &self.s.pair;
        let cap = calc_max_borrowable(t.pricing_reserve, word(p.borrow_limit_bps))?;
        let lent = calc_counted_lent(
            t.pricing_reserve,
            word(t.lend_factor_bps),
            fp::add(fp::add(t.lent_order_total, t.lent_collat_total)?, t.supply_balance)?,
        )?;
        fp::add(cap, fp::full_mul_div(lent, word(p.lend_borrow_bps), BPS)?)
    }

    /// Whether `totalBorrowed + max(frontedYield, 0)` fits the side cap rounded down.
    ///
    /// port of UniPoolPairAvailability._withinSideCap (UniPoolPairAvailability.sol:135).
    pub(super) fn within_side_cap(&self, side: Side) -> Result<bool> {
        // uint256(token.totalBorrowed) + _posFront(token) <= _sideCap(token, false)
        let debt = fp::add(self.token(side).total_borrowed, self.pos_front(side))?;
        Ok(debt <= self.side_cap(side)?)
    }

    /// The side's shared lend budget `lendFactorBps·pricingReserve/BPS`.
    ///
    /// port of UniPoolPairAvailability._lendBudget (UniPoolPairAvailability.sol:651).
    pub(super) fn lend_budget(&self, side: Side, pricing_reserve: U256) -> Result<U256> {
        fp::full_mul_div(word(self.token(side).lend_factor_bps), pricing_reserve, BPS)
    }

    /// [`calc_escrow_attribution`] of the side's `totalBorrowed + max(frontedYield, 0)`.
    ///
    /// port of UniPoolPairAvailability._escrowAttribution (UniPoolPairAvailability.sol:793).
    fn escrow_attribution(&self, side: Side) -> Result<U256> {
        let t = self.token(side);
        // uint256 debt = uint256(token.totalBorrowed) + _posFront(token)
        let debt = fp::add(t.total_borrowed, self.pos_front(side))?;
        if debt.is_zero() {
            return Ok(U256::ZERO);
        }
        let lent_order_total = t.lent_order_total;
        let lent_collat_total = t.lent_collat_total;
        let supply_balance = t.supply_balance;
        let p = &self.s.pair;
        // _calcCountedLent(token.pricingReserve, token.lendFactorBps, lentOrderTotal +
        // lentCollatTotal + supplyBalance)
        let counted = calc_counted_lent(
            t.pricing_reserve,
            word(t.lend_factor_bps),
            fp::add(fp::add(lent_order_total, lent_collat_total)?, supply_balance)?,
        )?;
        // min(lentOrderTotal, token.orderBalance) + min(lentCollatTotal, token.collateralBalance) +
        // supplyBalance
        let lendable = fp::add(
            fp::add(
                fp::min(lent_order_total, t.order_balance),
                fp::min(lent_collat_total, t.collateral_balance),
            )?,
            supply_balance,
        )?;
        calc_escrow_attribution(
            debt,
            t.pricing_reserve,
            word(p.borrow_limit_bps),
            word(p.lend_borrow_bps),
            counted,
            lendable,
        )
    }

    /// The side's pricing reserve not attributed to debt: the depth a curve residual may draw.
    ///
    /// port of UniPoolPairAvailability._freeReserve (UniPoolPairAvailability.sol:970).
    pub(super) fn free_reserve(&self, side: Side) -> Result<U256> {
        self.free_reserve_from_spill(side, self.escrow_attribution(side)?)
    }

    /// `pricingReserve − (totalBorrowed + max(frontedYield, 0) − escrowSpill)`, floored at zero.
    ///
    /// port of UniPoolPairAvailability._freeReserveFromSpill (UniPoolPairAvailability.sol:979).
    fn free_reserve_from_spill(&self, side: Side, escrow_spill: U256) -> Result<U256> {
        let t = self.token(side);
        // uint256(token.pricingReserve).zeroFloorSub(uint256(token.totalBorrowed) +
        // _posFront(token) - escrowSpill)
        let attributed = fp::sub(fp::add(t.total_borrowed, self.pos_front(side))?, escrow_spill)?;
        Ok(fp::zero_floor_sub(t.pricing_reserve, attributed))
    }
}
