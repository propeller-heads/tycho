// SPDX-License-Identifier: LicenseRef-Fynd-License-1.1
//! `UniPoolPairClaim`: what an order may be paid from, and the yield it is paid ahead of the
//! interest that funds it (the "front"). An `int256` is its two's-complement [`U256`] word.

use super::{
    execmath::{MIN_ENTRY_FACTOR, SCALE_STEP},
    fixedpoint::{self as fp, MAX_UINT128, RAY},
    revert::{PANIC_ASSERT, PANIC_OVERFLOW},
    state::ExecBucket,
    supplyindex, Call, Result, Revert, Side, U256,
};

/// `type(int128).max` as an `int256` word, and `uint256(uint128(type(int128).max))`.
const MAX_INT128: U256 = U256::from_limbs([u64::MAX, u64::MAX >> 1, 0, 0]);

/// The `int128` an `int256` word converts to: its low 128 bits, sign-extended (Solidity's explicit
/// narrowing, `int128(x)`).
fn to_int128_truncating(x: U256) -> U256 {
    let low = x & MAX_UINT128;
    if x.bit(127) {
        low | !MAX_UINT128
    } else {
        low
    }
}

impl Call<'_> {
    /// A sweep pass's delivery budgets off one balance read, each what the matching hand exit may
    /// draw. `(deadBudget, lentBudget, surplus, frontable, headroom, receivableRoom)`.
    ///
    /// port of UniPoolPairClaim.sweepBudgets (UniPoolPairClaim.sol:73).
    pub(super) fn sweep_budgets(&self, side: Side) -> Result<(U256, U256, U256, U256, U256, U256)> {
        let t = self.token(side);
        // no flash loan of the pair is out during a route: its balance is what backs the claims
        let backing = t.balance_of;
        let non_lent_order = fp::zero_floor_sub(t.order_balance, t.lent_order_total);
        let fixed_claims = fp::add(t.fill_claims_owed, self.realized_fee_reserve(side))?;
        // seniorFloors = uint256(side.collateralBalance).zeroFloorSub(side.lentCollatTotal) +
        // fixedClaims
        let senior_floors =
            fp::add(fp::zero_floor_sub(t.collateral_balance, t.lent_collat_total), fixed_claims)?;
        let (surplus, dead_cover) =
            self.backing_surplus(side, backing, non_lent_order, fixed_claims)?;
        // the non-lent floors and the senior claims are never drawn by a lent exit
        let lent_budget = fp::zero_floor_sub(backing, fp::add(non_lent_order, senior_floors)?);
        let dead_budget = fp::min(
            non_lent_order,
            fp::min(fp::zero_floor_sub(backing, senior_floors), dead_cover),
        );
        let (mut frontable, mut headroom, mut receivable_room) =
            (U256::ZERO, U256::ZERO, U256::ZERO);
        if !lent_budget.is_zero() {
            (frontable, headroom, receivable_room) =
                self.frontable_and_headroom(side, lent_budget)?;
        }
        Ok((dead_budget, lent_budget, surplus, frontable, headroom, receivable_room))
    }

    /// Books an interest leg onto the signed front ledger: a negative ledger absorbs it whole, a
    /// positive excursion stops at the positive front ceiling, the `int128` edge saturates; growth
    /// paid past the booking, or a rising front while a surplus advance stands, settles the
    /// advance. The ledger's increase (`legBooked`, a `uint128`).
    ///
    /// port of UniPoolPairClaim._bookInterestLeg (UniPoolPairClaim.sol:211).
    fn book_interest_leg(&mut self, side: Side, leg: U256, paid: U256) -> Result<U256> {
        let current = self.token(side).fronted_yield;
        let mut booked = current;
        let mut advance_stands = false;
        // a zero leg reads no ceiling: a fill whose pass books none of its growth still settles the
        // advance
        if !leg.is_zero() {
            (booked, advance_stands) = self.front_after(side, leg)?;
        }
        // frontedAfter_ = int128(booked)
        self.s.token_mut(side).fronted_yield = to_int128_truncating(booked);
        // legBooked_ = uint128(uint256(booked - current)): a checked int256 subtraction, then its
        // low 128 bits
        let leg_booked = fp::ssub(booked, current)? & MAX_UINT128;
        // growth paid past the booking came out of the surplus; a rising front draws on the
        // receivable the advance does
        if paid > leg_booked || (advance_stands && fp::sgt(booked, current)) {
            self.settle_surplus_advance(side, fp::sub(paid, leg_booked)?, booked)?;
        }
        Ok(leg_booked)
    }

    /// Grows the side's surplus advance by `unbooked`, then keeps it inside the receivable the
    /// front leaves (`fronted_after`, an `int256` word).
    ///
    /// port of UniPoolPairClaim.settleSurplusAdvance (UniPoolPairClaim.sol:237).
    fn settle_surplus_advance(
        &mut self,
        side: Side,
        unbooked: U256,
        fronted_after: U256,
    ) -> Result<()> {
        let before = self.surplus_advance_of(side);
        // a parked side advances too: the write-down that erases its dead interest drops the part
        // that interest backed
        let advance = fp::saturating_add(before, unbooked);
        let pos_front = if fp::sgt(fronted_after, U256::ZERO) { fronted_after } else { U256::ZERO };
        let room = self.advance_room(side, self.token(side).interest_multiplier, pos_front)?;
        self.set_surplus_advance(side, before, fp::min(advance, room));
        Ok(())
    }

    /// Lowers the side's surplus advance to `room` and returns what it dropped (the liquidation
    /// commit's write-down, `UniPoolPairLiquidateCommit._releaseAbandonedAdvance`, calls it).
    ///
    /// port of UniPoolPairClaim.clampSurplusAdvance (UniPoolPairClaim.sol:276).
    pub(super) fn clamp_surplus_advance(&mut self, side: Side, room: U256) -> Result<U256> {
        let advance = self.surplus_advance_of(side);
        let mut dropped = U256::ZERO;
        if advance > room {
            dropped = fp::sub(advance, room)?;
            self.set_surplus_advance(side, advance, room);
        }
        Ok(dropped)
    }

    /// The side's surplus advance: zero unless its `surplusAdvanced` flag is set.
    ///
    /// port of UniPoolPairClaim._surplusAdvanceOf (UniPoolPairClaim.sol:288).
    fn surplus_advance_of(&self, side: Side) -> U256 {
        if !self.token(side).surplus_advanced {
            return U256::ZERO;
        }
        match side {
            Side::Token0 => self.s.pair.surplus_advance0,
            Side::Token1 => self.s.pair.surplus_advance1,
        }
    }

    /// Stores the side's surplus advance, saturated at `uint128`, and its flag; an unchanged
    /// advance writes nothing.
    ///
    /// port of UniPoolPairClaim._setSurplusAdvance (UniPoolPairClaim.sol:298).
    fn set_surplus_advance(&mut self, side: Side, before: U256, advance: U256) {
        if advance == before {
            return;
        }
        // saturate, never revert: uint128(min(advance, type(uint128).max))
        let stored = fp::min(advance, MAX_UINT128);
        match side {
            Side::Token0 => self.s.pair.surplus_advance0 = stored,
            Side::Token1 => self.s.pair.surplus_advance1 = stored,
        }
        self.s.token_mut(side).surplus_advanced = !stored.is_zero();
    }

    /// The supplier-net receivable at `interest_multiplier` past `pos_front`; zero once the side
    /// has no debt.
    ///
    /// port of UniPoolPairClaim._advanceRoom (UniPoolPairClaim.sol:315).
    fn advance_room(&self, side: Side, interest_multiplier: U256, pos_front: U256) -> Result<U256> {
        let t = self.token(side);
        if t.total_borrowed.is_zero() {
            return Ok(U256::ZERO);
        }
        // round DOWN: the advance is never kept past the cash a repay brings
        Ok(fp::zero_floor_sub(
            supplyindex::supplier_unpaid_interest(
                t.scaled_borrow,
                interest_multiplier,
                t.total_borrowed,
                t.unrealized_interest_cut,
                t.interest_cut_fraction,
            )?,
            pos_front,
        ))
    }

    /// The front ledger a booking of `leg` would leave (an `int256` word inside `int128`), and
    /// whether a surplus advance stands where it leaves a positive front. `(booked,
    /// advanceStands)`.
    ///
    /// port of UniPoolPairClaim._frontAfter (UniPoolPairClaim.sol:344).
    fn front_after(&self, side: Side, leg: U256) -> Result<(U256, bool)> {
        let current = self.token(side).fronted_yield;
        // booked_ = current + int256(min(leg, uint256(uint128(type(int128).max)))): a checked
        // int256 addition
        let mut booked = fp::sadd(current, fp::min(leg, MAX_INT128))?;
        let mut advance_stands = false;
        if fp::sgt(booked, U256::ZERO) {
            let pos_ceiling = self.positive_front_ceiling(side, current)?;
            if fp::sgt(booked, pos_ceiling) {
                booked = pos_ceiling;
            }
            advance_stands = self.token(side).surplus_advanced;
        }
        if fp::sgt(booked, MAX_INT128) {
            booked = MAX_INT128;
        }
        Ok((booked, advance_stands))
    }

    /// The ceiling a positive fronted-yield booking may not cross: the supplier receivable and the
    /// borrow envelope, never below what is already booked (`current`, an `int256` word); the
    /// ceiling is an `int256` word.
    ///
    /// port of UniPoolPairClaim._positiveFrontCeiling (UniPoolPairClaim.sol:443).
    fn positive_front_ceiling(&self, side: Side, current: U256) -> Result<U256> {
        let receivable = self.supplier_receivable(side)?;
        // round the cap DOWN (borrow-gate side): the envelope never overstates the headroom
        let envelope = fp::zero_floor_sub(self.side_cap(side)?, self.token(side).total_borrowed);
        // ceiling_ = int256(min(receivable, envelope)): the explicit conversion keeps the word
        let mut ceiling = fp::min(receivable, envelope);
        if fp::slt(ceiling, current) {
            ceiling = current;
        }
        Ok(ceiling)
    }

    /// The supplier-net unpaid interest a front may be booked against: zero while this
    /// transaction's walk left the side parked.
    ///
    /// port of UniPoolPairClaim._supplierReceivable (UniPoolPairClaim.sol:457).
    fn supplier_receivable(&self, side: Side) -> Result<U256> {
        if self.s.tx.parked[side as usize] {
            return Ok(U256::ZERO);
        }
        let t = self.token(side);
        supplyindex::supplier_unpaid_interest(
            t.scaled_borrow,
            t.interest_multiplier,
            t.total_borrowed,
            t.unrealized_interest_cut,
            t.interest_cut_fraction,
        )
    }

    /// What the front may still pay out of `physical`, the borrow envelope and the supplier
    /// receivable past the front. `(frontable, envelope, receivable)`.
    ///
    /// port of UniPoolPairClaim._frontableAndHeadroom (UniPoolPairClaim.sol:718).
    fn frontable_and_headroom(&self, side: Side, physical: U256) -> Result<(U256, U256, U256)> {
        let pos_front = self.pos_front(side);
        let gross_borrowed = fp::add(self.token(side).total_borrowed, pos_front)?;
        // fronting shares the two-bucket borrow cap: the swap floors are never eaten by an advance
        let envelope = fp::zero_floor_sub(self.side_cap(side)?, gross_borrowed);
        // supplier-net
        let receivable = fp::zero_floor_sub(self.supplier_receivable(side)?, pos_front);
        let frontable = fp::min(envelope, fp::min(receivable, physical));
        Ok((frontable, envelope, receivable))
    }

    /// The physically present slice of the side's protocol fee pot: the tracked unrealized cut
    /// netted out.
    ///
    /// port of UniPoolPairClaim._realizedFeeReserve (UniPoolPairClaim.sol:646).
    fn realized_fee_reserve(&self, side: Side) -> U256 {
        let t = self.token(side);
        supplyindex::realized_fee_reserve(t.protocol_fees_accumulated, t.unrealized_interest_cut)
    }

    /// One fill's custody legs: the delivered growth's booking, then the `orderBalance` and
    /// `lentOrderTotal` debits, each floored at zero. The booking's ledger increase.
    ///
    /// port of UniPoolPairClaim._applyFillCustody (UniPoolPairClaim.sol:683).
    pub(super) fn apply_fill_custody(
        &mut self,
        side: Side,
        growth_paid: U256,
        growth: U256,
        custody_debit: U256,
        yield_principal_filled: U256,
    ) -> Result<U256> {
        let mut leg_booked = U256::ZERO;
        if !growth_paid.is_zero() {
            leg_booked = self.book_interest_leg(side, growth, growth_paid)?;
        }
        let t = self.s.token_mut(side);
        // uint128(uint256(side.orderBalance).zeroFloorSub(custodyDebit)): never above the uint128
        // it came from
        t.order_balance = fp::zero_floor_sub(t.order_balance, custody_debit) & MAX_UINT128;
        t.lent_order_total =
            fp::zero_floor_sub(t.lent_order_total, yield_principal_filled) & MAX_UINT128;
        Ok(leg_booked)
    }

    /// Backing plus gross debt less every booked claim on the side, zero-floored, and the same with
    /// the non-lent order floor counted as an asset (the dead cover). `(surplus, deadCover)`.
    ///
    /// port of UniPoolPairClaim._backingSurplus (UniPoolPairClaim.sol:701).
    fn backing_surplus(
        &self,
        side: Side,
        backing: U256,
        non_lent_order: U256,
        fixed_claims: U256,
    ) -> Result<(U256, U256)> {
        let t = self.token(side);
        // assets = backing + side.totalBorrowed + Availability._posFront(side), left to right
        let assets = fp::add(fp::add(backing, t.total_borrowed)?, self.pos_front(side))?;
        // claims = pricingReserve + orderBalance + collateralBalance + supplyBalance + fixedClaims,
        // left to right
        let claims = fp::add(
            fp::add(
                fp::add(fp::add(t.pricing_reserve, t.order_balance)?, t.collateral_balance)?,
                t.supply_balance,
            )?,
            fixed_claims,
        )?;
        let surplus = fp::zero_floor_sub(assets, claims);
        let dead_cover = fp::zero_floor_sub(fp::add(assets, non_lent_order)?, claims);
        Ok((surplus, dead_cover))
    }
}

/// Lifts a partially filled sub-bucket whose factor fell under `RESCALE_FLOOR` by `SCALE_STEP`,
/// opens its next scale and floors its norms by the step. The ended scale's accumulator goes to
/// `execScaleAcc`, which no swap reads: that write and the event are not modelled, the read of the
/// accumulator kept.
///
/// port of UniPoolPairClaim.rescaleBucket (UniPoolPairClaim.sol:655).
pub(super) fn rescale_bucket(bucket: &mut ExecBucket, is_lent: bool) -> Result<()> {
    let factor = fp::mul(bucket.remaining_factor, SCALE_STEP)?;
    // assert(factor >= ExecMath.MIN_ENTRY_FACTOR * ExecMath.SCALE_STEP && factor < RAY)
    if factor < fp::mul(MIN_ENTRY_FACTOR, SCALE_STEP)? || factor >= RAY {
        return Err(Revert::Panic(PANIC_ASSERT));
    }
    let ended = bucket.scale;
    // d.scale = ended + 1: a checked uint64 addition
    let next = ended
        .checked_add(1)
        .ok_or(Revert::Panic(PANIC_OVERFLOW))?;
    bucket.remaining_factor = fp::to_uint128(factor)?;
    bucket.scale = next;
    bucket.rescale_norms(is_lent)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `int128(x)` keeps the low 128 bits, sign-extended.
    #[test]
    fn test_int128_truncation() {
        let two = |n: usize| U256::ONE << n;
        assert_eq!(to_int128_truncating(MAX_INT128), MAX_INT128);
        assert_eq!(to_int128_truncating(two(126)), two(126));
        assert_eq!(to_int128_truncating(MAX_INT128 + U256::ONE), !MAX_INT128);
        assert_eq!(to_int128_truncating(!MAX_INT128 + two(126)), !MAX_INT128 + two(126));
        assert_eq!(to_int128_truncating(two(128) + U256::ONE), U256::ONE);
    }
}
