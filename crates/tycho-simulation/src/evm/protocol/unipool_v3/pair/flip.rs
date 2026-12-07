// SPDX-License-Identifier: LicenseRef-Fynd-License-1.1
//! `UniPoolPairFlip.flipOnFill`: the share of a filled order's proceeds that belongs to a liquidity
//! cell rests again on the other side of the same tick.

use super::{
    execmath::{self, SLOT_DRAINED, SLOT_FRESH, SLOT_OPEN, SLOT_POT},
    fixedpoint::{self as fp, RAY},
    Call, ExecBucket, Result, Side, U256,
};

/// `UniPoolPairFlip.Leg` (UniPoolPairFlip.sol:48): one cell leg as a flip books into it.
#[derive(Clone, Copy, Debug, Default)]
struct Leg {
    pot_norm: U256,
    /// The factor a booking normalizes at.
    factor: U256,
    /// Whether the leg opens at RAY.
    fresh_open: bool,
    tag: u8,
    is_token0: bool,
}

impl Call<'_> {
    /// Splits a dead fill's reserved output (`makerOutput + makerFee`) by norm and re-rests the
    /// pot's tranche as the other leg: books it into the cell's leg on the other grid at `tick`
    /// (its pot, or its idle under the minimum). `bucket` is the filled dead sub-bucket before the
    /// fill. `(flipped, kept)`.
    ///
    /// port of UniPoolPairFlip.flipOnFill (UniPoolPairFlip.sol:323).
    pub(super) fn flip_on_fill(
        &mut self,
        bucket: &ExecBucket,
        is_token0_out: bool,
        tick: i32,
        reserved_output: U256,
        fresh: bool,
    ) -> Result<(U256, U256)> {
        let (flipped, kept);
        if fresh {
            // a FRESH slot's plain norm is zero: the pot's tranche is the whole output
            (flipped, kept) = (reserved_output, U256::ZERO);
        } else {
            let fixed_norm = bucket.live_norm(false, true)?;
            let pot_norm = bucket.pot_norm;
            // round down both tranches: what neither takes stays in the pair, unreserved
            flipped = fp::full_mul_div(reserved_output, pot_norm, fixed_norm)?;
            kept = fp::full_mul_div(reserved_output, fp::sub(fixed_norm, pot_norm)?, fixed_norm)?;
        }
        if flipped.is_zero() {
            return Ok((U256::ZERO, kept));
        }
        let leg = self.read_pot_leg(!is_token0_out, tick);
        let norm = self.norm_for(&leg, flipped)?;
        self.book(tick, &leg, flipped, norm)?;
        // uint128 value = flipped_.toUint128(): the OrderFlipped event's, checked
        fp::to_uint128(flipped)?;
        Ok((flipped, kept))
    }

    /// The pot norm `amount` books on `leg` at its factor; zero parks it in idle: a pot opened
    /// below the side's minimum (a leg kept idle is a deposit's, never a flip's).
    ///
    /// port of UniPoolPairFlip._normFor (UniPoolPairFlip.sol:585).
    fn norm_for(&self, leg: &Leg, amount: U256) -> Result<U256> {
        // if (leg.keepIdle) return 0: never set on a flip
        // round down: the pot never rests above what entered
        let mut norm = execmath::normalize(amount, leg.factor)?;
        if leg.pot_norm.is_zero() && amount < self.min_token_amount(leg.is_token0) {
            norm = U256::ZERO;
        }
        Ok(norm)
    }

    /// Reads one cell leg's pot (on the side's dead sub-bucket at its current version) and the
    /// factor a booking would normalize at.
    ///
    /// port of UniPoolPairFlip._readPotLeg (UniPoolPairFlip.sol:663).
    fn read_pot_leg(&self, is_token0: bool, tick: i32) -> Leg {
        let side = Side::of(is_token0);
        let mut leg = Leg { is_token0, ..Leg::default() };
        let sub = self.s.exec(side).sub(tick, false);
        leg.tag = sub.tag;
        // an untagged slot registered nothing at its version, a drained one holds no member nor
        // pot: both open at RAY
        if leg.tag == 0 || leg.tag & SLOT_DRAINED != 0 {
            (leg.fresh_open, leg.factor) = (true, RAY);
            return leg;
        }
        let bucket = &sub.bucket;
        if leg.tag & SLOT_POT != 0 {
            leg.pot_norm = bucket.pot_norm;
        }
        if leg.tag & SLOT_FRESH != 0 {
            (leg.fresh_open, leg.factor) = (leg.pot_norm.is_zero(), RAY);
        } else if leg.pot_norm.is_zero() && bucket.count == 0 {
            (leg.fresh_open, leg.factor) = (true, RAY);
        } else {
            leg.factor = bucket.remaining_factor;
        }
        leg
    }

    /// Books `amount` into the leg's pot (`norm`) on its side's dead sub-bucket, or into the cell's
    /// idle when `norm` is zero, with its custody in `orderBalance`; a pot booking re-tags the slot
    /// and sets the tick's bitmap bit.
    ///
    /// port of UniPoolPairFlip._book (UniPoolPairFlip.sol:690).
    fn book(&mut self, tick: i32, leg: &Leg, amount: U256, norm: U256) -> Result<()> {
        crate::evm::protocol::unipool_v3::gas::booking(self.s, leg.is_token0, tick, norm.is_zero());
        if amount.is_zero() {
            return Ok(());
        }
        let side = Side::of(leg.is_token0);
        let t = self.s.token_mut(side);
        t.order_balance = fp::to_uint128(fp::add(t.order_balance, amount)?)?;
        if norm.is_zero() {
            let cell = self.s.cell_mut(tick);
            if leg.is_token0 {
                cell.idle0 = fp::to_uint128(fp::add(cell.idle0, amount)?)?;
            } else {
                cell.idle1 = fp::to_uint128(fp::add(cell.idle1, amount)?)?;
            }
            return Ok(());
        }
        // an untagged or drained slot opens FRESH and a FRESH one stays so: at RAY the norm booked
        // is `amount`
        let fresh = leg.tag == 0 || leg.tag & (SLOT_DRAINED | SLOT_FRESH) != 0;
        let grid = self.s.exec_mut(side);
        let sub = grid.sub_mut(tick, false);
        let bucket = &mut sub.bucket;
        if !fresh && leg.fresh_open {
            bucket.remaining_factor = fp::to_uint128(leg.factor)?;
        }
        // `leg.potNorm` is this transaction's read of the same slot, and no fill (so no rescale)
        // runs in between
        let pot_norm = fp::add(leg.pot_norm, norm)?;
        bucket.pot_norm = pot_norm;
        if fresh {
            bucket.assert_live_slot()?;
            // a drained slot's stale accumulator and plain norm are zeroed, unless it drained
            // FRESH: both are zero
            if leg.tag == SLOT_DRAINED {
                bucket.clear_drained();
            }
        } else {
            bucket.join_pot(amount)?;
            // State.emitExecBucket's reads that can revert (UniPoolPairSlot._bucketData): the
            // live-slot assert and the checked sum
            bucket.assert_live_slot()?;
            fp::add(bucket.order_fixed_norm, bucket.pot_norm)?;
        }
        sub.tag = SLOT_OPEN | SLOT_POT | if fresh { SLOT_FRESH } else { 0 };
        grid.set_populated(tick, true);
        Ok(())
    }

    /// The side's raw native-unit minimum position size (`minTokenAmount0` or `minTokenAmount1`).
    ///
    /// port of UniPoolPairLimitOrder._minTokenAmount (UniPoolPairLimitOrder.sol:709).
    fn min_token_amount(&self, input_is_token0: bool) -> U256 {
        let p = &self.s.pair;
        if input_is_token0 {
            p.min_token_amount0
        } else {
            p.min_token_amount1
        }
    }
}
