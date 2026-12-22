// SPDX-License-Identifier: LicenseRef-Fynd-License-1.1
//! `UniPoolPairGetters`: a side's interest multiplier ahead of its accrual.

use super::{
    fixedpoint::{self as fp, RAY},
    interest::{self, MAX_INTEREST_MULTIPLIER},
    Call, Result, Side, U256,
};

impl Call<'_> {
    /// The side's interest multiplier after `elapsed` seconds with no action: RAY without debt, the
    /// stored one at `elapsed` 0, `MAX_INTEREST_MULTIPLIER` once saturated, else compounded at the
    /// side's utilization rate (gross borrowed over the side cap rounded down).
    ///
    /// port of UniPoolPairGetters._previewInterestMultiplierElapsed (UniPoolPairGetters.sol:87),
    /// whose `bool isToken0` is the side.
    pub(super) fn preview_interest_multiplier_elapsed(
        &self,
        side: Side,
        elapsed: U256,
    ) -> Result<U256> {
        let t = self.token(side);
        let total_borrowed = t.total_borrowed;
        // mirrors _calcInterestMultiplier's first three branches, returning before the reads that
        // price the rate
        if total_borrowed.is_zero() {
            return Ok(RAY);
        }
        let interest_multiplier = t.interest_multiplier;
        if elapsed.is_zero() {
            return Ok(interest_multiplier);
        }
        if interest_multiplier >= MAX_INTEREST_MULTIPLIER {
            return Ok(MAX_INTEREST_MULTIPLIER);
        }
        // the arguments left to right: uint256(totalBorrowed) + Availability._posFront(token), then
        // Availability._sideCap(token, false)
        let gross_borrowed = fp::add(total_borrowed, self.pos_front(side))?;
        let max_borrowable = self.side_cap(side)?;
        interest::calc_interest_multiplier(
            elapsed,
            total_borrowed,
            gross_borrowed,
            max_borrowable,
            t,
            interest_multiplier,
        )
    }
}
