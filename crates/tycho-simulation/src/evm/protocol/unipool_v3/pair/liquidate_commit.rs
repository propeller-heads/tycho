// SPDX-License-Identifier: LicenseRef-Fynd-License-1.1
//! `UniPoolPairLiquidateCommit`: a liquidation written to the pair's ledgers, both sides settled
//! and credited before either is written down.

use super::{
    fixedpoint as fp,
    lending_ticks::INT24_MAX,
    liquidate::{
        dead_supplier_charge, int128_of, low128, low96, pass_loss, positive, retainable_front,
        senior_growth, split_pass_cut, surviving_supplier_interest, LiquidationResult, MIN_INT128,
    },
    supplyindex, Call, Result, Side, U256,
};

impl Call<'_> {
    /// Commits a finished liquidation walk to storage (the last tick it liquidated per side,
    /// `int24.max` when idle): both sides' reserves, then each walking side's settled ledger and
    /// the seizure credit on the other side, then each walking side's junior write-down.
    ///
    /// port of UniPoolPairLiquidateCommit.commit (UniPoolPairLiquidateCommit.sol:44).
    pub(super) fn commit_liquidation(
        &mut self,
        last_liq_tick0: i32,
        last_liq_tick1: i32,
        result: &mut LiquidationResult,
    ) -> Result<()> {
        let liq0 = last_liq_tick0 != INT24_MAX;
        let liq1 = last_liq_tick1 != INT24_MAX;
        // phased commit: BOTH sides' reserves first, seizure share credits second, junior
        // write-downs LAST
        self.s
            .token_mut(Side::Token0)
            .pricing_reserve = result.reserve0;
        self.s
            .token_mut(Side::Token1)
            .pricing_reserve = result.reserve1;
        if liq0 {
            self.settle_borrowed_side(Side::Token0, result.total_amount0, last_liq_tick0);
            self.credit_seized_collateral(
                Side::Token1,
                result.total_collateral1,
                result.total_lent_collateral1,
                result.collateral_shares1,
            )?;
        }
        if liq1 {
            self.settle_borrowed_side(Side::Token1, result.total_amount1, last_liq_tick1);
            self.credit_seized_collateral(
                Side::Token0,
                result.total_collateral0,
                result.total_lent_collateral0,
                result.collateral_shares0,
            )?;
        }
        // STEP 3: junior write-downs off the SETTLED ledger
        if liq0 {
            let front_loss = self.commit_junior_write_down(Side::Token0, true, result)?;
            result.front_loss0 = fp::add128(result.front_loss0, front_loss)?;
        }
        if liq1 {
            let front_loss = self.commit_junior_write_down(Side::Token1, false, result)?;
            result.front_loss1 = fp::add128(result.front_loss1, front_loss)?;
        }
        Ok(())
    }

    /// Settles one borrowed side's loan ledger for a pass: `totalBorrowed` less the removed
    /// principal, clamped at zero, and the lowest populated tick from the last one liquidated up.
    ///
    /// port of UniPoolPairLiquidateCommit._settleBorrowedSide (UniPoolPairLiquidateCommit.sol:114).
    fn settle_borrowed_side(&mut self, side: Side, total_amount: U256, last_liquidated_tick: i32) {
        let t = self.s.token_mut(side);
        // uint128(uint256(token.totalBorrowed).zeroFloorSub(totalAmount))
        t.total_borrowed = low128(fp::zero_floor_sub(t.total_borrowed, total_amount));
        self.s.token_mut(side).lowest_tick = self.find_lowest_tick(side, last_liquidated_tick);
    }

    /// STEP 2: credits one side's seized collateral into its reserve share ledger: the lent
    /// principal out of `lentCollatTotal`, the non-lent part and the lent shares' unrepresented
    /// remainder folded in like a deposit, the lent shares re-homed into `reserveShares`.
    ///
    /// port of UniPoolPairLiquidateCommit._creditSeizedCollateral
    /// (UniPoolPairLiquidateCommit.sol:126).
    fn credit_seized_collateral(
        &mut self,
        side: Side,
        seized_collateral: U256,
        lent_seized: U256,
        seized_shares: U256,
    ) -> Result<()> {
        let t = self.s.token_mut(side);
        t.lent_collat_total = low128(fp::zero_floor_sub(t.lent_collat_total, lent_seized));
        let non_lent_seized = low128(fp::zero_floor_sub(seized_collateral, lent_seized));
        let (unrepresented, unrepresented_fraction) =
            supplyindex::unrepresented(lent_seized, seized_shares, self.token(side).supply_index)?;
        // State._creditReserveInflow(collateralToken, uint256(nonLentSeized) + unrepresented,
        // unrepresentedFraction)
        self.credit_reserve_inflow(
            side,
            fp::add(non_lent_seized, unrepresented)?,
            unrepresented_fraction,
        )?;
        // collateralToken.reserveShares += seizedShares: a checked uint128 addition
        let t = self.s.token_mut(side);
        t.reserve_shares = fp::add128(t.reserve_shares, seized_shares)?;
        Ok(())
    }

    /// One side's phase-3 commit on the settled ledger: the cut settled first, then the front
    /// write-off, the dead-interest charge and the junior write-down. The front written off
    /// (`frontLoss`, a `uint128`).
    ///
    /// port of UniPoolPairLiquidateCommit._commitJuniorWriteDown
    /// (UniPoolPairLiquidateCommit.sol:156).
    fn commit_junior_write_down(
        &mut self,
        side: Side,
        is_token0: bool,
        result: &LiquidationResult,
    ) -> Result<U256> {
        let debt_before = if is_token0 { result.debt_before0 } else { result.debt_before1 };
        let principal_removed = if is_token0 { result.total_amount0 } else { result.total_amount1 };
        // one post-settle aggregate for every leg
        let t = self.token(side);
        let debt_after = supplyindex::aggregate_debt(t.scaled_borrow, t.interest_multiplier)?;
        // settle the tracked cut FIRST
        let dead_cut =
            self.settle_unrealized_cut(side, debt_after, debt_before, principal_removed)?;
        self.charge_and_write_down(side, debt_after, debt_before, principal_removed, dead_cut)
    }

    /// The front write-off, the dead-interest charge and the junior write-down, then the booking of
    /// the reserve they moved off the curve beyond the front loss. The front written off.
    ///
    /// port of UniPoolPairLiquidateCommit._chargeAndWriteDown (UniPoolPairLiquidateCommit.sol:182).
    fn charge_and_write_down(
        &mut self,
        side: Side,
        debt_after: U256,
        debt_before: U256,
        principal_removed: U256,
        dead_cut: U256,
    ) -> Result<U256> {
        let reserve_before = self.token(side).pricing_reserve;
        // front first: the charge is capped at the dead interest the front write-off leaves
        let front_loss = self.write_off_front(side, debt_after)?;
        self.charge_dead_supplier_interest(
            side,
            debt_after,
            debt_before,
            principal_removed,
            dead_cut,
            front_loss,
        )?;
        // _absorbJuniorLoss(token, uint256(token.pricingReserve).zeroFloorSub(frontLoss_),
        //     Liquidate._passLoss(debtBefore, debtAfter, token.totalBorrowed, principalRemoved,
        // deadCut)): left to right
        let t = self.token(side);
        let pricing_reserve = fp::zero_floor_sub(t.pricing_reserve, front_loss);
        let loss =
            pass_loss(debt_before, debt_after, t.total_borrowed, principal_removed, dead_cut)?;
        self.absorb_junior_loss(side, pricing_reserve, loss)?;
        // (reserveBefore - token.pricingReserve).zeroFloorSub(frontLoss_)
        let held = fp::zero_floor_sub(
            fp::sub(reserve_before, self.token(side).pricing_reserve)?,
            front_loss,
        );
        self.book_held_reserve(side, held)?;
        Ok(front_loss)
    }

    /// Commits `_juniorLoss` to one side's reserve, share and dust ledgers.
    ///
    /// port of UniPoolPairLiquidateCommit._absorbJuniorLoss (UniPoolPairLiquidateCommit.sol:213).
    fn absorb_junior_loss(&mut self, side: Side, pricing_reserve: U256, loss: U256) -> Result<()> {
        let t = self.token(side);
        let (absorbed, reserve_dust, reserve_dust_fraction, capped_reserve) =
            super::liquidate::junior_loss(
                t.reserve_shares,
                t.total_supply_shares,
                t.reserve_dust,
                t.reserve_dust_fraction,
                pricing_reserve,
                loss,
                t.supply_index,
            )?;
        let t = self.s.token_mut(side);
        t.pricing_reserve = low128(capped_reserve);
        let absorbed = low128(absorbed);
        // checked subtractions (uint128, uint160)
        t.reserve_shares = fp::sub(t.reserve_shares, absorbed)?;
        t.total_supply_shares = fp::sub(t.total_supply_shares, absorbed)?;
        t.reserve_dust = low128(reserve_dust);
        t.reserve_dust_fraction = low96(reserve_dust_fraction);
        Ok(())
    }

    /// Books reserve a write-down moved off the curve while its cash stayed in the pair: it first
    /// returns the advance the write-down abandons (with the credit earlier passes booked), then
    /// the rest becomes a prepaid credit (the front ledger lowered, saturated at `int128.min`).
    ///
    /// port of UniPoolPairLiquidateCommit._bookHeldReserve (UniPoolPairLiquidateCommit.sol:247).
    fn book_held_reserve(&mut self, side: Side, held_reserve: U256) -> Result<()> {
        let mut held_reserve = held_reserve;
        let mut credit_returned = false;
        if self.token(side).surplus_advanced {
            let released;
            (released, credit_returned) = self.release_abandoned_advance(side, held_reserve)?;
            held_reserve = fp::sub(held_reserve, released)?;
        }
        if held_reserve.is_zero() && !credit_returned {
            return Ok(());
        }
        let fronted = self.token(side).fronted_yield;
        let mut fronted_after = fp::ssub(fronted, fp::to_int256(held_reserve)?)?;
        // saturate, never revert
        if fp::slt(fronted_after, MIN_INT128) {
            fronted_after = MIN_INT128;
        }
        self.s.token_mut(side).fronted_yield = fp::to_int128(fronted_after)?;
        // emit FrontingUnwound(isToken0, heldReserve.toUint128(), token.frontedYield, false): its
        // cast is checked
        fp::to_uint128(held_reserve)?;
        Ok(())
    }

    /// Moves the senior slice of the pass's written-off supplier-net interest out of the curve
    /// reserve, at most the growth the senior book still holds, floored at zero.
    ///
    /// port of UniPoolPairLiquidateCommit._chargeDeadSupplierInterest
    /// (UniPoolPairLiquidateCommit.sol:272).
    fn charge_dead_supplier_interest(
        &mut self,
        side: Side,
        debt_after: U256,
        debt_before: U256,
        principal_removed: U256,
        dead_cut: U256,
        front_loss: U256,
    ) -> Result<()> {
        let t = self.token(side);
        // a senior book is charged at most the growth it still holds
        let senior_net = fp::min(
            dead_supplier_charge(
                debt_before,
                debt_after,
                principal_removed,
                t.reserve_shares,
                t.total_supply_shares,
                dead_cut,
                front_loss,
            )?,
            senior_growth(
                t.reserve_shares,
                t.total_supply_shares,
                t.supply_index,
                // uint256(token.supplyBalance) + token.lentOrderTotal + token.lentCollatTotal,
                // left to right
                fp::add(fp::add(t.supply_balance, t.lent_order_total)?, t.lent_collat_total)?,
            )?,
        );
        if senior_net.is_zero() {
            return Ok(());
        }
        // clamp chain: one depleting reserve across every charge
        let t = self.s.token_mut(side);
        t.pricing_reserve = low128(fp::zero_floor_sub(t.pricing_reserve, senior_net));
        Ok(())
    }

    /// Writes off the positive front the surviving supplier-net receivable no longer backs and
    /// returns the loss (a `uint128`); a prepaid credit (a negative front) is untouched.
    ///
    /// port of UniPoolPairLiquidateCommit._writeOffFront (UniPoolPairLiquidateCommit.sol:311).
    fn write_off_front(&mut self, side: Side, debt_after: U256) -> Result<U256> {
        let t = self.token(side);
        let front_signed = t.fronted_yield;
        let front = if positive(front_signed) { front_signed } else { U256::ZERO };
        // the surviving cut is the TRACKED one, already settled for this pass
        let retainable = retainable_front(
            surviving_supplier_interest(debt_after, t.total_borrowed, t.unrealized_interest_cut),
            t.scaled_borrow,
            t.interest_multiplier,
            t.total_borrowed,
            t.unrealized_interest_cut,
            t.interest_cut_fraction,
        )?;
        let front_loss = low128(fp::zero_floor_sub(front, retainable));
        let fronted_after = low128(fp::min(front, retainable));
        if positive(front_signed) {
            // token.frontedYield = int128(frontedAfter)
            self.s.token_mut(side).fronted_yield = int128_of(fronted_after);
        }
        Ok(front_loss)
    }

    /// Releases the surplus advance the surviving receivable no longer backs past the front the
    /// held cash leaves; the held cash past the front returns it first, and a standing credit (a
    /// negative front) returns the rest. `(released, creditReturned)`.
    ///
    /// port of UniPoolPairLiquidateCommit._releaseAbandonedAdvance
    /// (UniPoolPairLiquidateCommit.sol:352).
    fn release_abandoned_advance(
        &mut self,
        side: Side,
        held_reserve: U256,
    ) -> Result<(U256, bool)> {
        let front = self.token(side).fronted_yield;
        let pos_front = if positive(front) { front } else { U256::ZERO };
        // the held cash reimburses the front first, as a repay's would
        let room =
            self.liquidation_advance_room(side, fp::zero_floor_sub(pos_front, held_reserve))?;
        let abandoned = self.clamp_surplus_advance(side, room)?;
        let released = fp::min(abandoned, fp::zero_floor_sub(held_reserve, pos_front));
        let mut credit_returned = false;
        // an earlier pass booked its held cash as credit while the advance still stood: that cash
        // returns the rest
        if fp::slt(front, U256::ZERO) && abandoned > released {
            // min(abandoned - released_, uint256(-int256(front)))
            let from_credit = fp::min(fp::sub(abandoned, released)?, fp::neg(front)?);
            // token.frontedYield = int128(int256(front) + int256(fromCredit))
            self.s.token_mut(side).fronted_yield = int128_of(fp::sadd(front, from_credit)?);
            credit_returned = true;
        }
        Ok((released, credit_returned))
    }

    /// The surviving supplier-net receivable a surplus advance may keep past `pos_front`.
    ///
    /// port of UniPoolPairLiquidateCommit._advanceRoom (UniPoolPairLiquidateCommit.sol:377).
    fn liquidation_advance_room(&self, side: Side, pos_front: U256) -> Result<U256> {
        let t = self.token(side);
        let retainable = retainable_front(
            surviving_supplier_interest(
                supplyindex::aggregate_debt(t.scaled_borrow, t.interest_multiplier)?,
                t.total_borrowed,
                t.unrealized_interest_cut,
            ),
            t.scaled_borrow,
            t.interest_multiplier,
            t.total_borrowed,
            t.unrealized_interest_cut,
            t.interest_cut_fraction,
        )?;
        Ok(fp::zero_floor_sub(retainable, pos_front))
    }

    /// Settles one side's tracked unrealized cut for the pass, storing the survivors' slice; the
    /// dead slice.
    ///
    /// port of UniPoolPairLiquidateCommit._settleUnrealizedCut
    /// (UniPoolPairLiquidateCommit.sol:400).
    fn settle_unrealized_cut(
        &mut self,
        side: Side,
        debt_after: U256,
        debt_before: U256,
        principal_removed: U256,
    ) -> Result<U256> {
        let t = self.token(side);
        let cut_before = t.unrealized_interest_cut;
        if cut_before.is_zero() {
            return Ok(U256::ZERO);
        }
        let (cut_after, dead_cut) = split_pass_cut(
            cut_before,
            debt_after,
            debt_before,
            t.total_borrowed,
            principal_removed,
        )?;
        // token.unrealizedInterestCut = uint128(cutAfter)
        self.s
            .token_mut(side)
            .unrealized_interest_cut = low128(cut_after);
        Ok(dead_cut)
    }
}
