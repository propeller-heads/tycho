// SPDX-License-Identifier: LicenseRef-Fynd-License-1.1
//! `UniPoolPairLiquidatePreview.planLiquidation`: whether the curve still prices the reserves the
//! liquidation would leave.

use super::{
    curve::Priceability,
    lending_ticks::INT24_MAX,
    liquidate::{EntryTicks, LiquidationResult, PlanSolves, PreviewPass},
    state_accrual::UpdatedState,
    Call, Result, Side, U256,
};

impl Call<'_> {
    /// Previews the walk within `budget` ticks per side and classifies every projected commit:
    /// `(planned, admits, work0, work1, solves)`.
    ///
    /// port of UniPoolPairLiquidatePreview.planLiquidation (UniPoolPairLiquidatePreview.sol:40).
    pub(super) fn plan_liquidation(
        &self,
        budget: U256,
        state: &UpdatedState,
        entry: EntryTicks,
    ) -> Result<(bool, bool, bool, bool, PlanSolves)> {
        let (_, pass, planned, admits, work0, work1) = self.plan_walk(budget, state, entry)?;
        Ok((planned, admits, work0, work1, pass.solves))
    }

    /// The preview the plan classifies, from the storage reserves: the walk's result and
    /// projections, the verdict, and on a refusal the parked sides at the untouched reserves with
    /// the projections re-seeded unwalked. `(result, pass, planned, admits, work0, work1)`.
    ///
    /// port of UniPoolPairLiquidatePreview._planWalk (UniPoolPairLiquidatePreview.sol:166).
    fn plan_walk(
        &self,
        budget: U256,
        state: &UpdatedState,
        entry: EntryTicks,
    ) -> Result<(LiquidationResult, PreviewPass, bool, bool, bool, bool)> {
        let mut entry = entry;
        let mut result = LiquidationResult {
            reserve0: self.token(Side::Token0).pricing_reserve,
            reserve1: self.token(Side::Token1).pricing_reserve,
            ..LiquidationResult::default()
        };
        if !entry.known {
            (entry, _) = self.entry_ticks(state, &result)?;
        }
        let mut pass = self.compute_stable_liquidation(budget, state, &mut result, entry)?;
        let planned = pass.armed_work;
        // a DISARMED walk keeps its terminal settle; an armed one is refused when any pass's commit
        // leaves the domain
        let admits =
            !planned || (!pass.left_domain && self.settles_priced(&result, &mut pass.solves)?);
        let (mut work0, mut work1) = (false, false);
        if !admits {
            let mut parked = LiquidationResult {
                reserve0: self.token(Side::Token0).pricing_reserve,
                reserve1: self.token(Side::Token1).pricing_reserve,
                ..LiquidationResult::default()
            };
            // a refusal commits nothing, so it parks a side only on work of its own
            self.park_ticks_due(state, &mut parked, INT24_MAX, INT24_MAX)?;
            work0 = pass.last0 != INT24_MAX || parked.parked0;
            work1 = pass.last1 != INT24_MAX || parked.parked1;
            (parked.parked0, parked.parked1) = (work0, work1);
            result = parked;
            pass = self.seed_preview(state)?;
        }
        Ok((result, pass, planned, admits, work0, work1))
    }

    /// Whether the walk's final reserves solve inside the priceable domain, off the walk's latest
    /// solve when it priced those reserves, else a projected solve recorded as the latest.
    ///
    /// port of UniPoolPairLiquidatePreview._settlesPriced (UniPoolPairLiquidatePreview.sol:216).
    fn settles_priced(&self, result: &LiquidationResult, solves: &mut PlanSolves) -> Result<bool> {
        let mut settled = solves.settled;
        if !settled.known ||
            settled.reserve0 != result.reserve0 ||
            settled.reserve1 != result.reserve1
        {
            // a library call, not the inlined solve
            settled = self.projected_solve(result.reserve0, result.reserve1)?;
            solves.settled = settled;
        }
        Ok(settled.status == Priceability::Priced)
    }
}
