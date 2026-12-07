// SPDX-License-Identifier: LicenseRef-Fynd-License-1.1
//! `UniPoolPairSlot`: what a fill writes to a bucket.
//!
//! A close bumps its leg's version before it parks the bucket, so the bucket at the current version
//! is never parked: the source's parked layout is left out, its asserts that a bucket is live are
//! kept.

use ruint::uint;

use super::{
    execmath::SCALE_STEP,
    fixedpoint::{self, evm, ACC_SCALE},
    revert::PANIC_ASSERT,
    ExecBucket, Result, Revert, Token, U256,
};

/// `UniPoolPairSlot.PARKED` (UniPoolPairSlot.sol:18), `1 << 255`: the tag of a parked custody word.
const PARKED: U256 =
    uint!(57896044618658097711785492504343953926634992332820282019728792003956564819968_U256);

/// `type(uint128).max`: an explicit `uint128(x)` keeps these bits.
const MASK_128: U256 = U256::from_limbs([u64::MAX, u64::MAX, 0, 0]);

/// Whether a custody word carries the tag: `word & PARKED != 0`.
///
/// port of UniPoolPairSlot._parked (UniPoolPairSlot.sol:23).
fn parked(word: U256) -> bool {
    !evm::and(word, PARKED).is_zero()
}

/// Asserts a custody word is untagged: `assert(!_parked(word))`, `Panic(0x01)` on a parked word.
///
/// port of UniPoolPairSlot._assertLive (UniPoolPairSlot.sol:29).
fn assert_live(word: U256) -> Result<()> {
    if parked(word) {
        return Err(Revert::Panic(PANIC_ASSERT));
    }
    Ok(())
}

/// `uint128(uint256(x).zeroFloorSub(y))`: an `orderBalance` (a `uint128`) less a residue, floored
/// at zero, the explicit cast keeping the low 128 bits (the value is at most `x`, which a `uint128`
/// field holds).
fn order_balance_less(x: U256, y: U256) -> U256 {
    evm::and(fixedpoint::zero_floor_sub(x, y), MASK_128)
}

impl ExecBucket {
    /// The accumulator advance one fill books on the slot: its kept proceeds per unit of the
    /// members' norm, rounded down (lent: per `orderNormShares`, which a landed lent fill keeps
    /// nonzero; non-lent: per the plain norm `orderFixedNorm`, 0 when it or the proceeds are).
    ///
    /// port of UniPoolPairSlot._advance (UniPoolPairSlot.sol:144).
    fn advance(&self, kept_proceeds: U256, is_lent: bool) -> Result<U256> {
        if is_lent {
            return fixedpoint::full_mul_div(kept_proceeds, ACC_SCALE, self.order_norm_shares);
        }
        let plain_norm = self.order_fixed_norm;
        if !plain_norm.is_zero() && !kept_proceeds.is_zero() {
            return fixedpoint::full_mul_div(kept_proceeds, ACC_SCALE, plain_norm);
        }
        Ok(U256::ZERO)
    }

    /// The slot's custody mirror, on either layout (0 once parked).
    ///
    /// port of UniPoolPairSlot._custody (UniPoolPairSlot.sol:54).
    pub(super) fn custody(&self) -> U256 {
        let word = self.filled_yield_value;
        if parked(word) {
            U256::ZERO
        } else {
            word
        }
    }

    /// The slot's norm on its leg: `orderNormShares` lent, `orderFixedNorm` (plus `potNorm` when
    /// `has_pot`) non-lent.
    ///
    /// port of UniPoolPairSlot._liveNorm (UniPoolPairSlot.sol:271).
    pub(super) fn live_norm(&self, is_lent: bool, has_pot: bool) -> Result<U256> {
        if is_lent {
            return Ok(self.order_norm_shares);
        }
        if has_pot {
            fixedpoint::add(self.order_fixed_norm, self.pot_norm)
        } else {
            Ok(self.order_fixed_norm)
        }
    }

    /// Asserts the slot's custody word is untagged (not parked).
    ///
    /// port of UniPoolPairSlot._assertLiveSlot (UniPoolPairSlot.sol:341).
    pub(super) fn assert_live_slot(&self) -> Result<()> {
        assert_live(self.filled_yield_value)
    }

    /// Books a fill that leaves its slot at its version: custody, pot and accumulator move in
    /// place.
    ///
    /// port of UniPoolPairSlot._bookFill (UniPoolPairSlot.sol:170).
    pub(super) fn book_fill(
        &mut self,
        kept_proceeds: U256,
        custody_debit: U256,
        is_lent: bool,
    ) -> Result<()> {
        crate::evm::protocol::unipool_v3::gas::filling(self, kept_proceeds, is_lent);
        crate::evm::protocol::unipool_v3::gas::count(|work| &mut work.partials);
        assert_live(self.filled_yield_value)?;
        self.filled_yield_value =
            fixedpoint::zero_floor_sub(self.filled_yield_value, custody_debit);
        self.output_owed = fixedpoint::add(self.output_owed, kept_proceeds)?;
        let advance = self.advance(kept_proceeds, is_lent)?;
        self.yield_fill_acc = fixedpoint::add(self.yield_fill_acc, advance)?;
        Ok(())
    }

    /// Writes a FRESH slot's custody, its pot norm less `custody_debit`, over its unwritten word.
    ///
    /// port of UniPoolPairSlot._writeFreshCustody (UniPoolPairSlot.sol:182).
    pub(super) fn write_fresh_custody(&mut self, custody_debit: U256) -> Result<()> {
        crate::evm::protocol::unipool_v3::gas::fresh_custody(self, custody_debit);
        crate::evm::protocol::unipool_v3::gas::count(|work| &mut work.partials);
        assert_live(self.filled_yield_value)?;
        self.filled_yield_value = fixedpoint::zero_floor_sub(self.pot_norm, custody_debit);
        Ok(())
    }

    /// Registers a pot booking's custody on the slot.
    ///
    /// port of UniPoolPairSlot._joinPot (UniPoolPairSlot.sol:295).
    pub(super) fn join_pot(&mut self, custody: U256) -> Result<()> {
        crate::evm::protocol::unipool_v3::gas::count(|work| &mut work.joins);
        assert_live(self.filled_yield_value)?;
        self.filled_yield_value = fixedpoint::add(self.filled_yield_value, custody)?;
        Ok(())
    }

    /// Zeroes a drained slot's stale accumulator and plain norm as a FRESH pot booking reopens it.
    ///
    /// port of UniPoolPairSlot._clearDrained (UniPoolPairSlot.sol:303).
    pub(super) fn clear_drained(&mut self) {
        self.yield_fill_acc = U256::ZERO;
        self.order_fixed_norm = U256::ZERO;
    }

    /// Floors a rescaled slot's norms by [`SCALE_STEP`].
    ///
    /// port of UniPoolPairSlot._rescaleNorms (UniPoolPairSlot.sol:349).
    pub(super) fn rescale_norms(&mut self, is_lent: bool) -> Result<()> {
        assert_live(self.filled_yield_value)?;
        if is_lent {
            self.order_norm_shares = fixedpoint::div(self.order_norm_shares, SCALE_STEP)?;
            self.order_yield_principal_norm =
                fixedpoint::div(self.order_yield_principal_norm, SCALE_STEP)?;
            return Ok(());
        }
        // the total floors whole, so the plain part keeps the unit the two floors of its parts
        // would drop
        let fixed_norm =
            fixedpoint::div(fixedpoint::add(self.order_fixed_norm, self.pot_norm)?, SCALE_STEP)?;
        self.pot_norm = fixedpoint::div(self.pot_norm, SCALE_STEP)?;
        self.order_fixed_norm = fixedpoint::sub(fixed_norm, self.pot_norm)?;
        Ok(())
    }
}

/// Closes a slot a fill consumed whole: releases a non-lent slot's custody residue from
/// `input_side.orderBalance` and, with no member, its pot from `output_side.fillClaimsOwed`. What
/// the source writes to the slot itself is at a version no swap reads again; its live-slot assert
/// and the checked pot and accumulator it parks are kept.
///
/// port of UniPoolPairSlot._close (UniPoolPairSlot.sol:194).
pub(super) fn close(
    input_side: &mut Token,
    output_side: &mut Token,
    bucket: &ExecBucket,
    kept_proceeds: U256,
    custody_debit: U256,
    is_lent: bool,
) -> Result<()> {
    crate::evm::protocol::unipool_v3::gas::count(|work| &mut work.closes);
    assert_live(bucket.filled_yield_value)?;
    let pot = fixedpoint::add(bucket.output_owed, kept_proceeds)?;
    // acc = accBefore + _advance(bucket, keptProceeds, isLent)
    fixedpoint::add(bucket.yield_fill_acc, bucket.advance(kept_proceeds, is_lent)?)?;
    if !is_lent {
        let custody_residue = fixedpoint::zero_floor_sub(bucket.filled_yield_value, custody_debit);
        input_side.order_balance = order_balance_less(input_side.order_balance, custody_residue);
        if bucket.count == 0 {
            output_side.fill_claims_owed =
                fixedpoint::zero_floor_sub(output_side.fill_claims_owed, pot);
        }
    }
    Ok(())
}

/// Books a memberless non-lent slot's drain in place: its custody residue off
/// `input_side.orderBalance`, its accumulator advanced and its pot residue off
/// `output_side.fillClaimsOwed` (a FRESH slot: its custody is its pot norm, nothing else to book).
///
/// port of UniPoolPairSlot._drain (UniPoolPairSlot.sol:243).
pub(super) fn drain(
    input_side: &mut Token,
    output_side: &mut Token,
    bucket: &mut ExecBucket,
    kept_proceeds: U256,
    custody_debit: U256,
    fresh: bool,
) -> Result<()> {
    crate::evm::protocol::unipool_v3::gas::count(|work| &mut work.drains);
    assert_live(bucket.filled_yield_value)?;
    let custody = if fresh { bucket.pot_norm } else { bucket.filled_yield_value };
    let residue = fixedpoint::zero_floor_sub(custody, custody_debit);
    input_side.order_balance = order_balance_less(input_side.order_balance, residue);
    if fresh {
        return Ok(());
    }
    let advance = bucket.advance(kept_proceeds, false)?;
    bucket.yield_fill_acc = fixedpoint::add(bucket.yield_fill_acc, advance)?;
    let pot_residue = fixedpoint::add(bucket.output_owed, kept_proceeds)?;
    bucket.output_owed = U256::ZERO;
    output_side.fill_claims_owed =
        fixedpoint::zero_floor_sub(output_side.fill_claims_owed, pot_residue);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{
        super::{fixedpoint::WAD, ExecGrid},
        *,
    };

    /// What recorded swaps leave out: a parked slot, fills without members, rescales, a last
    /// version.
    #[test]
    fn test_rare_bookings() {
        let word = |n: u64| U256::from(n);
        // a parked custody word holds no custody, and every booking on it asserts
        let parked = ExecBucket { filled_yield_value: PARKED | word(5), ..Default::default() };
        let assert = Err(Revert::Panic(PANIC_ASSERT));
        assert_eq!(parked.custody(), U256::ZERO);
        assert_eq!(parked.assert_live_slot(), assert);
        let mut copies = [parked; 5];
        assert_eq!(copies[0].book_fill(word(1), word(1), false), assert);
        assert_eq!(copies[1].write_fresh_custody(word(1)), assert);
        assert_eq!(copies[2].join_pot(word(1)), assert);
        assert_eq!(copies[3].rescale_norms(false), assert);
        let (mut input, mut output) = (Token::default(), Token::default());
        assert_eq!(close(&mut input, &mut output, &parked, word(1), word(1), true), assert);
        assert_eq!(drain(&mut input, &mut output, &mut copies[4], word(1), word(1), true), assert);
        let live = ExecBucket { filled_yield_value: PARKED - U256::ONE, ..Default::default() };
        assert_eq!((live.custody(), live.assert_live_slot()), (PARKED - U256::ONE, Ok(())));

        // a lent advance on a slot without norm reverts (the swap with it)
        let mut normless = ExecBucket { output_owed: word(4), ..Default::default() };
        assert_eq!(normless.book_fill(word(7), word(3), true), Err(Revert::FullMulDivFailed));

        // no plain member: the proceeds join the pot, the accumulator stays
        let mut pot = ExecBucket { pot_norm: WAD, ..Default::default() };
        pot.book_fill(word(7), word(3), false)
            .unwrap();
        assert_eq!((pot.output_owed, pot.yield_fill_acc), (word(7), U256::ZERO));

        let norms = ExecBucket {
            order_norm_shares: SCALE_STEP * word(5),
            order_yield_principal_norm: SCALE_STEP * word(6),
            order_fixed_norm: SCALE_STEP * word(9) - U256::ONE,
            pot_norm: SCALE_STEP * word(2) + U256::ONE,
            ..Default::default()
        };
        let mut lent = norms;
        lent.rescale_norms(true).unwrap();
        assert_eq!((lent.order_norm_shares, lent.order_yield_principal_norm), (word(5), word(6)));
        assert_eq!(lent.order_fixed_norm, norms.order_fixed_norm);
        // a principal norm just below the next step floors as a whole one
        let mut odd = norms;
        odd.order_yield_principal_norm += SCALE_STEP - U256::ONE;
        odd.rescale_norms(true).unwrap();
        assert_eq!(odd.order_yield_principal_norm, word(6));
        let mut dead = norms;
        dead.rescale_norms(false).unwrap();
        assert_eq!((dead.order_fixed_norm, dead.pot_norm), (word(9), word(2)));

        // a memberless slot releases its pot, whole when it closes and when it drains
        let slot = ExecBucket {
            filled_yield_value: word(9),
            output_owed: word(4),
            order_fixed_norm: ACC_SCALE,
            ..Default::default()
        };
        input.order_balance = word(100);
        output.fill_claims_owed = word(100);
        close(&mut input, &mut output, &slot, word(2), word(5), false).unwrap();
        assert_eq!((input.order_balance, output.fill_claims_owed), (word(96), word(94)));
        let mut drained = slot;
        drain(&mut input, &mut output, &mut drained, word(2), word(5), false).unwrap();
        assert_eq!((input.order_balance, output.fill_claims_owed), (word(92), word(88)));
        assert_eq!((drained.output_owed, drained.yield_fill_acc), (U256::ZERO, word(2)));
        drained.clear_drained();
        assert_eq!((drained.yield_fill_acc, drained.order_fixed_norm), (U256::ZERO, U256::ZERO));

        // a leg closes until its last version
        let mut grid = ExecGrid::default();
        grid.sub_mut(-1, true).version = (1 << 60) - 2;
        assert_eq!(grid.bump(-1, true), Ok(()));
        assert_eq!(grid.bump(-1, true), Err(Revert::Overflow));

        // a fresh slot holds its pot norm alone
        let mut fresh =
            ExecBucket { pot_norm: word(9), output_owed: word(4), ..Default::default() };
        drain(&mut input, &mut output, &mut fresh, word(2), word(5), true).unwrap();
        assert_eq!((input.order_balance, output.fill_claims_owed), (word(88), word(88)));
        assert_eq!(fresh.output_owed, word(4));
    }
}
