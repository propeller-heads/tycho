// SPDX-License-Identifier: LicenseRef-Fynd-License-1.1
//! `UniPoolPairLiquidate.stabilizeEntryFencedOut`, which runs before every swap: accrue the
//! interest, liquidate the loans due, and refuse to take out a side left with loans due.
//!
//! The walk is planned on a projection first (the `compute_*`, `preview_*` and `project_*`
//! functions, the source's view twins), then settled on the state.

use super::{
    call::word,
    curve::{Priceability, MAX_X, MIN_X, MIN_X_RATIO},
    fixedpoint::{self as fp, evm, MAX_UINT128, RAY, WAD},
    lending_ticks::{INT24_MAX, INT24_MIN},
    price_ema::CurveSolve,
    revert::PANIC_OVERFLOW,
    state_accrual::UpdatedState,
    supplyindex, Call, Result, Revert, Side, TickData, U256,
};

/// `UniPoolPairConstants.PREAMBLE_LIQUIDATION_ITER` (UniPoolPairConstants.sol:27): the tick budget
/// of the preamble's settle.
const PREAMBLE_LIQUIDATION_ITER: u64 = 64;

/// `UniPoolPairConstants.PREAMBLE_LIQUIDATION_PASSES` (UniPoolPairConstants.sol:45): the passes of
/// the bounded convergence.
const PREAMBLE_LIQUIDATION_PASSES: u64 = 8;

/// `type(uint96).max`.
const MAX_UINT96: U256 = U256::from_limbs([u64::MAX, 0xffff_ffff, 0, 0]);

/// `type(int128).min` as an `int256` word.
pub(super) const MIN_INT128: U256 =
    U256::from_limbs([0, 0x8000_0000_0000_0000, u64::MAX, u64::MAX]);

/// `UniPoolTypes.LiquidationResult` (UniPoolTypes.sol:696): one liquidation's totals per side, the
/// reserves it leaves, the debt before it, the front loss and the park verdict.
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct LiquidationResult {
    pub(super) liquidated_ticks0: U256,
    pub(super) liquidated_ticks1: U256,
    pub(super) total_positions0: U256,
    pub(super) total_positions1: U256,
    pub(super) total_amount0: U256,          // uint128
    pub(super) total_amount1: U256,          // uint128
    pub(super) total_collateral0: U256,      // uint128
    pub(super) total_collateral1: U256,      // uint128
    pub(super) total_lent_collateral0: U256, // uint128
    pub(super) total_lent_collateral1: U256, // uint128
    pub(super) collateral_shares0: U256,     // uint128
    pub(super) collateral_shares1: U256,     // uint128
    pub(super) reserve0: U256,               // uint128
    pub(super) reserve1: U256,               // uint128
    pub(super) debt_before0: U256,
    pub(super) debt_before1: U256,
    pub(super) front_loss0: U256, // uint128
    pub(super) front_loss1: U256, // uint128
    pub(super) parked0: bool,
    pub(super) parked1: bool,
}

/// `UniPoolPairLiquidate.EntryTicks` (UniPoolPairLiquidate.sol:181): both sides' walk-entry
/// thresholds.
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct EntryTicks {
    pub(super) known: bool,
    tick0: i32, // int24
    tick1: i32, // int24
    priced0: bool,
    priced1: bool,
}

/// `UniPoolPairLiquidate.PlanSolves` (UniPoolPairLiquidate.sol:197): what the walk plan solved,
/// handed to the commit it admits.
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct PlanSolves {
    pub(super) settled: CurveSolve,
    rebased: EntryTicks,
    rebased_reserve0: U256, // uint128
    rebased_reserve1: U256, // uint128
}

/// `UniPoolPairLiquidate.SideProjection` (UniPoolPairLiquidate.sol:79): one side's projected
/// post-settle ledger in the view twin, every field a `uint256`.
#[derive(Clone, Copy, Debug, Default)]
struct SideProjection {
    scaled_borrow: U256,
    total_borrowed: U256,
    reserve_shares: U256,
    total_supply_shares: U256,
    fronted_yield: U256,
    reserve_dust: U256,
    reserve_dust_fraction: U256,
    supply_index: U256,
    interest_multiplier: U256,
    unrealized_interest_cut: U256,
    interest_cut_fraction: U256,
    senior_principal: U256,
    lent_collat_total: U256,
}

/// `UniPoolPairLiquidate.PreviewPass` (UniPoolPairLiquidate.sol:109): the preview's cross-pass
/// state.
#[expect(clippy::struct_excessive_bools, reason = "the source's memory struct")]
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct PreviewPass {
    p0: SideProjection,
    p1: SideProjection,
    pub(super) last0: i32, // int24
    pub(super) last1: i32, // int24
    pub(super) armed_work: bool,
    pub(super) left_domain: bool,
    liq0: bool,
    liq1: bool,
    pub(super) solves: PlanSolves,
}

/// `UniPoolPairLiquidate.LiquidationEffects` (UniPoolPairLiquidate.sol:47): one walk's accumulator.
#[derive(Clone, Copy, Debug, Default)]
struct LiquidationEffects {
    total_loans: U256,
    decrease_borrowed_reserve: U256,        // uint128
    increase_collateral_reserve: U256,      // uint128
    increase_lent_collateral_reserve: U256, // uint128
    seized_collateral_shares: U256,         // uint128
    realized_fee_before: U256,
    unrealized_cut_before: U256,
    unpaid_before: U256,
    scaled_debt_removed: U256,
    scaled_borrow: U256,
    total_borrowed_before: U256,
    interest_multiplier: U256,
    protocol_fees_accumulated: U256, // uint128
}

/// `UniPoolPairLiquidate.GateBasis` (UniPoolPairLiquidate.sol:132): the walk-entry ledger the
/// gate's front-loss projection prices off.
#[derive(Clone, Copy, Debug, Default)]
struct GateBasis {
    front: U256,
    scaled_borrow: U256,
    total_borrowed: U256,
    interest_cut: U256,
    interest_cut_fraction: U256,
    multiplier: U256,
    senior_book: bool,
}

/// `UniPoolPairLiquidate.GateContext` (UniPoolPairLiquidate.sol:160): one side's domain-gate
/// context.
#[derive(Clone, Copy, Debug, Default)]
struct GateContext {
    armed: bool,
    is_token0: bool,
    base_borrowed: U256,   // uint128
    base_collateral: U256, // uint128
    precision0: U256,
    precision1: U256,
    price_scale: U256,
    senior_book: bool,
    consumed_dead: U256,
    consumed_scaled_debt: U256,
    basis: GateBasis,
}

/// The explicit `uint128(x)`: the low 128 bits.
pub(super) fn low128(x: U256) -> U256 {
    x & MAX_UINT128
}

/// The explicit `uint96(x)`: the low 96 bits.
pub(super) fn low96(x: U256) -> U256 {
    x & MAX_UINT96
}

/// The explicit `int128(x)` of an `int256` or `uint128` word: its low 128 bits, sign-extended to
/// the `int256` word the state holds an `int128` in.
pub(super) fn int128_of(x: U256) -> U256 {
    let low = x & MAX_UINT128;
    if x.bit(127) {
        low | !MAX_UINT128
    } else {
        low
    }
}

/// Whether the `int256` word `x` is above zero (`frontSigned > 0`).
pub(super) fn positive(x: U256) -> bool {
    !evm::is_neg(x) && !x.is_zero()
}

/// An `int24` result of unchecked arithmetic: the low 24 bits, sign-extended.
const fn wrap_int24(v: i32) -> i32 {
    v.wrapping_shl(8).wrapping_shr(8)
}

impl Call<'_> {
    /// The swap's preamble: the accrual, the bounded settle, and the fence that refuses a swap
    /// taking OUT a side the walk left parked (`UniPoolPairLiquidationParked`). A first pass whose
    /// summed spend reaches the budget re-reads each side's due ticks at the commit, so the other
    /// side's spend never opens this side's fence.
    ///
    /// port of UniPoolPairLiquidate.stabilizeEntryFencedOut (UniPoolPairLiquidate.sol:286).
    pub(in crate::evm::protocol::unipool_v3) fn stabilize_entry_fenced_out(
        &mut self,
        is_token0_out: bool,
    ) -> Result<()> {
        let state = self.update_state()?;
        let mut res = self.liquidate_until_stable(&state)?;
        // the budget stop parks both sides blind: re-read each side at the commit
        if fp::add(res.liquidated_ticks0, res.liquidated_ticks1)? >=
            U256::from(PREAMBLE_LIQUIDATION_ITER)
        {
            (res.parked0, res.parked1) = (false, false);
            self.park_ticks_due_at_commit(&mut res, &state)?;
        }
        let parked = if is_token0_out { res.parked0 } else { res.parked1 };
        if parked {
            return Err(Revert::UniPoolPairLiquidationParked);
        }
        Ok(())
    }

    /// One liquidation pass over both sides at the entry thresholds (`entry`; unknown ones priced
    /// here), off the plan's latest solve (`settled`); commits storage and re-baselines the curve
    /// checkpoint: `(result, unpriceable)`.
    ///
    /// port of UniPoolPairLiquidate._liquidate (UniPoolPairLiquidate.sol:317).
    fn liquidate(
        &mut self,
        max_iter: U256,
        state: &UpdatedState,
        entry: EntryTicks,
        settled: &CurveSolve,
    ) -> Result<(LiquidationResult, bool)> {
        let mut entry = entry;
        let mut result = LiquidationResult {
            reserve0: self.token(Side::Token0).pricing_reserve,
            reserve1: self.token(Side::Token1).pricing_reserve,
            ..LiquidationResult::default()
        };
        let mut unpriceable = false;
        // BOTH thresholds priced at the ENTRY reserves, before either walk mutates `result_`
        if !entry.known {
            (entry, _) = self.entry_ticks(state, &result)?;
        }
        let last_liq_tick0 =
            self.process_liquidation(true, max_iter, entry.tick0, entry.priced0, &mut result)?;
        let last_liq_tick1 =
            self.process_liquidation(false, max_iter, entry.tick1, entry.priced1, &mut result)?;
        if last_liq_tick0 != INT24_MAX || last_liq_tick1 != INT24_MAX {
            self.commit_liquidation(last_liq_tick0, last_liq_tick1, &mut result)?;
            // the plan solved the reserves this commit leaves: its cold solve serves the checkpoint
            // re-solve
            if self.token(Side::Token0).pricing_reserve == settled.reserve0 &&
                self.token(Side::Token1).pricing_reserve == settled.reserve1
            {
                self.seed_spot_cache(settled);
            }
            unpriceable = !self.refresh_curve_checkpoint()?;
        }
        Ok((result, unpriceable))
    }

    /// Re-baselines `D`, the virtual price, the profit checkpoint and the repeg oracle to the
    /// committed reserves; false when they are outside the priceable domain (the checkpoint kept,
    /// flagged unsolved).
    ///
    /// port of UniPoolPairLiquidate._refreshCurveCheckpoint (UniPoolPairLiquidate.sol:353).
    fn refresh_curve_checkpoint(&mut self) -> Result<bool> {
        let supply = self.lp_supply();
        self.refresh_checkpoint(supply)
    }

    /// The bounded convergence: the idle check, the plan, up to `PREAMBLE_LIQUIDATION_PASSES`
    /// passes within `PREAMBLE_LIQUIDATION_ITER` ticks, the park verdict recorded for the
    /// transaction; the aggregated result.
    ///
    /// port of UniPoolPairLiquidate.liquidateUntilStable (UniPoolPairLiquidate.sol:379).
    fn liquidate_until_stable(&mut self, state: &UpdatedState) -> Result<LiquidationResult> {
        let mut result = LiquidationResult::default();
        // with no tick due on either side neither the plan nor the settle previews or settles
        // anything: skip both
        let (status, tick0, tick1) = self.park_ticks_due_at_commit(&mut result, state)?;
        if !result.parked0 && !result.parked1 {
            self.s.tx.parked = [false, false];
            return Ok(result);
        }
        let entry = self.seeded_entry_ticks(status, tick0, tick1);
        self.settle_until_stable(state, entry)
    }

    /// `liquidateUntilStable` once a tick is due: the plan (a refused one parks the sides it names
    /// and commits nothing), the first walk, then fold passes while a pass admits something and
    /// both bounds hold.
    ///
    /// port of UniPoolPairLiquidate._settleUntilStable (UniPoolPairLiquidate.sol:396).
    fn settle_until_stable(
        &mut self,
        state: &UpdatedState,
        entry: EntryTicks,
    ) -> Result<LiquidationResult> {
        let budget = U256::from(PREAMBLE_LIQUIDATION_ITER);
        let (planned, admits, work0, work1, solves) = self.plan(budget, state, entry)?;
        if planned && !admits {
            // plan-first park: a walk the reserves cannot absorb without leaving the domain is
            // refused before any tick settles
            self.s.tx.parked = [work0, work1];
            return Ok(self.parked_result(work0, work1));
        }
        let (mut result, mut unpriceable) =
            self.liquidate(budget, state, entry, &solves.settled)?;
        let mut spent = fp::add(result.liquidated_ticks0, result.liquidated_ticks1)?;
        if spent >= budget {
            // summed spend on the FIRST pass: no room for a further pass, so park both sides
            (result.parked0, result.parked1) = (true, true);
        } else if !spent.is_zero() {
            // keep re-basing while a pass still admits something
            let mut idle = false;
            let mut pass = 1u64;
            while pass < PREAMBLE_LIQUIDATION_PASSES {
                let admitted = spent;
                let pass_unpriceable =
                    self.fold_pass(&mut result, fp::sub(budget, spent)?, state, &solves)?;
                spent = fp::add(result.liquidated_ticks0, result.liquidated_ticks1)?;
                if spent == admitted {
                    idle = true;
                    break;
                }
                // the verdict follows the LAST commit: an idle pass re-solves nothing
                unpriceable = pass_unpriceable;
                if spent >= budget {
                    break;
                }
                // ++pass: a checked uint256 increment below PREAMBLE_LIQUIDATION_PASSES
                pass = pass
                    .checked_add(1)
                    .ok_or(Revert::Panic(PANIC_OVERFLOW))?;
            }
            // a bound stopped the loop right after a commit: re-check the committed threshold
            if !idle {
                self.park_ticks_due_at_commit(&mut result, state)?;
            }
        }
        // COMMITTED reserves, not the last pass's walk accumulator
        result.reserve0 = self.token(Side::Token0).pricing_reserve;
        result.reserve1 = self.token(Side::Token1).pricing_reserve;
        // the verdict outlives this frame: the front ceilings and the repeg read it
        self.s.tx.parked = [result.parked0, result.parked1];
        // require(!planned || !unpriceable, UniPoolPairLiquidationUnpriceable())
        if planned && unpriceable {
            return Err(Revert::UniPoolPairLiquidationUnpriceable);
        }
        Ok(result)
    }

    /// One further settle pass at the plan's second-pass thresholds (where the commit holds their
    /// reserves), folded into the running accumulator; the park flags are the last walk's. Whether
    /// that pass's committed state failed the re-solve (meaningful only when it settled a tick).
    ///
    /// port of UniPoolPairLiquidate._foldPass (UniPoolPairLiquidate.sol:483).
    fn fold_pass(
        &mut self,
        result: &mut LiquidationResult,
        max_iter: U256,
        state: &UpdatedState,
        solves: &PlanSolves,
    ) -> Result<bool> {
        // (second, unpriceable_) = _liquidate(maxIter, state, _rebasedEntry(solves),
        // solves.settled): the arguments first, on the committed reserves
        let entry = self.rebased_entry(solves);
        let (second, unpriceable) = self.liquidate(max_iter, state, entry, &solves.settled)?;
        result.liquidated_ticks0 = fp::add(result.liquidated_ticks0, second.liquidated_ticks0)?;
        result.liquidated_ticks1 = fp::add(result.liquidated_ticks1, second.liquidated_ticks1)?;
        result.total_positions0 = fp::add(result.total_positions0, second.total_positions0)?;
        result.total_positions1 = fp::add(result.total_positions1, second.total_positions1)?;
        result.total_amount0 = fp::add128(result.total_amount0, second.total_amount0)?;
        result.total_amount1 = fp::add128(result.total_amount1, second.total_amount1)?;
        result.total_collateral0 = fp::add128(result.total_collateral0, second.total_collateral0)?;
        result.total_collateral1 = fp::add128(result.total_collateral1, second.total_collateral1)?;
        result.total_lent_collateral0 =
            fp::add128(result.total_lent_collateral0, second.total_lent_collateral0)?;
        result.total_lent_collateral1 =
            fp::add128(result.total_lent_collateral1, second.total_lent_collateral1)?;
        result.collateral_shares0 =
            fp::add128(result.collateral_shares0, second.collateral_shares0)?;
        result.collateral_shares1 =
            fp::add128(result.collateral_shares1, second.collateral_shares1)?;
        result.front_loss0 = fp::add128(result.front_loss0, second.front_loss0)?;
        result.front_loss1 = fp::add128(result.front_loss1, second.front_loss1)?;
        // the LAST walk's outcome, not the OR
        result.parked0 = second.parked0;
        result.parked1 = second.parked1;
        Ok(unpriceable)
    }

    /// Parks each side whose next walk, priced at the committed reserves, finds a due tick, after
    /// caching the committed solve; it writes the committed reserves into `result`. With no loan on
    /// either side it solves nothing and returns the zero status and ticks. `(status, tick0,
    /// tick1)`.
    ///
    /// port of UniPoolPairLiquidate._parkTicksDueAtCommit (UniPoolPairLiquidate.sol:522).
    fn park_ticks_due_at_commit(
        &mut self,
        result: &mut LiquidationResult,
        state: &UpdatedState,
    ) -> Result<(Priceability, i32, i32)> {
        crate::evm::protocol::unipool_v3::gas::loan_sides(
            self.has_loans(Side::Token0),
            self.has_loans(Side::Token1),
        );
        result.reserve0 = self.token(Side::Token0).pricing_reserve;
        result.reserve1 = self.token(Side::Token1).pricing_reserve;
        let loans0 = self.has_loans(Side::Token0);
        let loans1 = self.has_loans(Side::Token1);
        // a pool with no open loan has no tick to find due, so it pays no solve
        if !loans0 && !loans1 {
            return Ok((Priceability::Priced, 0, 0));
        }
        // the cache write and both lending ticks in one delegatecall
        let (status, mut tick0, mut tick1) = self.cache_committed_lending_ticks(
            if loans0 { state.interest_multiplier0 } else { U256::ZERO },
            if loans1 { state.interest_multiplier1 } else { U256::ZERO },
        )?;
        if status == Priceability::OutOfRatio {
            (tick0, tick1) = self.out_of_ratio_ticks(result, loans0, loans1)?;
        }
        let start0 = self.resume_tick(Side::Token0, INT24_MAX)?;
        if self.tick_due(Side::Token0, start0, tick0) {
            result.parked0 = true;
        }
        let start1 = self.resume_tick(Side::Token1, INT24_MAX)?;
        if self.tick_due(Side::Token1, start1, tick1) {
            result.parked1 = true;
        }
        Ok((status, tick0, tick1))
    }

    /// The thresholds `_entryTicks` prices at the committed reserves, from the due check's solve: a
    /// side's gate arms only with a loan open and the reserves `Priced`.
    ///
    /// port of UniPoolPairLiquidate._seededEntryTicks (UniPoolPairLiquidate.sol:549).
    fn seeded_entry_ticks(&self, status: Priceability, tick0: i32, tick1: i32) -> EntryTicks {
        EntryTicks {
            known: true,
            tick0,
            tick1,
            priced0: self.has_loans(Side::Token0) && status == Priceability::Priced,
            priced1: self.has_loans(Side::Token1) && status == Priceability::Priced,
        }
    }

    /// The walk plan's verdict (`planLiquidation`); a pool with no open loan plans nothing.
    /// `(planned, admits, work0, work1, solves)`.
    ///
    /// port of UniPoolPairLiquidate._plan (UniPoolPairLiquidate.sol:572).
    fn plan(
        &self,
        budget: U256,
        state: &UpdatedState,
        entry: EntryTicks,
    ) -> Result<(bool, bool, bool, bool, PlanSolves)> {
        if !self.has_loans(Side::Token0) && !self.has_loans(Side::Token1) {
            return Ok((false, true, false, false, PlanSolves::default()));
        }
        self.plan_liquidation(budget, state, entry)
    }

    /// The plan's second-pass thresholds when the commit holds the reserves they priced (a side the
    /// commit emptied prices as `_entryTicks` prices a loan-free side), else unknown ones.
    ///
    /// port of UniPoolPairLiquidate._rebasedEntry (UniPoolPairLiquidate.sol:588).
    fn rebased_entry(&self, solves: &PlanSolves) -> EntryTicks {
        let rebased = solves.rebased;
        if !rebased.known ||
            self.token(Side::Token0).pricing_reserve != solves.rebased_reserve0 ||
            self.token(Side::Token1).pricing_reserve != solves.rebased_reserve1
        {
            return EntryTicks::default();
        }
        let mut entry = EntryTicks { known: true, ..Default::default() };
        (entry.tick0, entry.priced0) = if self.has_loans(Side::Token0) {
            (rebased.tick0, rebased.priced0)
        } else {
            (INT24_MIN, false)
        };
        (entry.tick1, entry.priced1) = if self.has_loans(Side::Token1) {
            (rebased.tick1, rebased.priced1)
        } else {
            (INT24_MIN, false)
        };
        entry
    }

    /// A refused plan's result: the named sides parked at the untouched committed reserves.
    ///
    /// port of UniPoolPairLiquidate._parkedResult (UniPoolPairLiquidate.sol:609).
    fn parked_result(&self, park0: bool, park1: bool) -> LiquidationResult {
        LiquidationResult {
            parked0: park0,
            parked1: park1,
            reserve0: self.token(Side::Token0).pricing_reserve,
            reserve1: self.token(Side::Token1).pricing_reserve,
            ..LiquidationResult::default()
        }
    }

    /// Both sides' liquidation thresholds at the shared entry-state reserves (`result`'s),
    /// `int24.min` for a side without loans: `(entry, solve)`, the raw solve they priced off.
    ///
    /// port of UniPoolPairLiquidate._entryTicks (UniPoolPairLiquidate.sol:625).
    pub(super) fn entry_ticks(
        &self,
        state: &UpdatedState,
        result: &LiquidationResult,
    ) -> Result<(EntryTicks, CurveSolve)> {
        let mut entry = EntryTicks { known: true, ..Default::default() };
        let loans0 = self.has_loans(Side::Token0);
        let loans1 = self.has_loans(Side::Token1);
        if !loans0 && !loans1 {
            (entry.tick0, entry.tick1) = (INT24_MIN, INT24_MIN);
            return Ok((entry, CurveSolve::default()));
        }
        let (status, tick0, tick1, solve) = self.lending_ticks(
            result.reserve0,
            result.reserve1,
            if loans0 { state.interest_multiplier0 } else { U256::ZERO },
            if loans1 { state.interest_multiplier1 } else { U256::ZERO },
        )?;
        (entry.tick0, entry.tick1) = (tick0, tick1);
        // drained-curve attempt-then-classify: only OutOfRatio carries orientation
        if status == Priceability::OutOfRatio {
            (entry.tick0, entry.tick1) = self.out_of_ratio_ticks(result, loans0, loans1)?;
            return Ok((entry, solve));
        }
        // the gate arms only on a priced threshold
        entry.priced0 = loans0 && status == Priceability::Priced;
        entry.priced1 = loans1 && status == Priceability::Priced;
        Ok((entry, solve))
    }

    /// Liquidates one side's underwater ticks up to the entry-state threshold `current_tick`, at
    /// most `max_iter`, accumulating into `result`; the last tick it liquidated (`int24.max` when
    /// none).
    ///
    /// port of UniPoolPairLiquidate._processLiquidation (UniPoolPairLiquidate.sol:877).
    fn process_liquidation(
        &mut self,
        is_token0: bool,
        max_iter: U256,
        current_tick: i32,
        armed: bool,
        result: &mut LiquidationResult,
    ) -> Result<i32> {
        let mut last_liquidated_tick = INT24_MAX;
        let side = Side::of(is_token0);
        if !self.has_loans(side) {
            return Ok(last_liquidated_tick);
        }
        let t = *self.token(side);
        let i_tick = t.lowest_tick;
        if i_tick > current_tick {
            return Ok(last_liquidated_tick);
        }
        // PRE-pass aggregate: the dead-interest basis
        let debt_before = supplyindex::aggregate_debt(t.scaled_borrow, t.interest_multiplier)?;
        if is_token0 {
            result.debt_before0 = debt_before;
        } else {
            result.debt_before1 = debt_before;
        }
        let mut effects = LiquidationEffects {
            unrealized_cut_before: t.unrealized_interest_cut,
            ..Default::default()
        };
        effects.realized_fee_before = supplyindex::realized_fee_reserve(
            t.protocol_fees_accumulated,
            effects.unrealized_cut_before,
        );
        effects.unpaid_before = fp::zero_floor_sub(
            if is_token0 { result.debt_before0 } else { result.debt_before1 },
            t.total_borrowed,
        );
        // the walk's ledger, read once here and written once at its end
        effects.scaled_borrow = t.scaled_borrow;
        effects.total_borrowed_before = t.total_borrowed;
        effects.interest_multiplier = t.interest_multiplier;
        effects.protocol_fees_accumulated = t.protocol_fees_accumulated;
        let basis = self.storage_gate_basis(side);
        let mut gate = self.build_gate_context(is_token0, armed, result, basis);
        last_liquidated_tick = self.liquidate_ticks_loop(
            side,
            &mut gate,
            max_iter,
            current_tick,
            i_tick,
            &mut effects,
            result,
        )?;
        // token0 loans posted token1 collateral: the walk releases it from the other side's
        // collateralBalance
        if last_liquidated_tick != INT24_MAX {
            self.write_walk_ledger(side, Side::of(!is_token0), &effects);
        }
        Ok(last_liquidated_tick)
    }

    /// The exec walk's front-loss basis, read off the live ledger (the positive front only).
    ///
    /// port of UniPoolPairLiquidate._storageGateBasis (UniPoolPairLiquidate.sol:934).
    fn storage_gate_basis(&self, side: Side) -> GateBasis {
        let t = self.token(side);
        GateBasis {
            front: if positive(t.fronted_yield) { t.fronted_yield } else { U256::ZERO },
            scaled_borrow: t.scaled_borrow,
            total_borrowed: t.total_borrowed,
            interest_cut: t.unrealized_interest_cut,
            interest_cut_fraction: t.interest_cut_fraction,
            multiplier: t.interest_multiplier,
            senior_book: t.total_supply_shares > t.reserve_shares,
        }
    }

    /// One walk's domain-gate context at `result`'s reserves; zero but `is_token0` while disarmed.
    ///
    /// port of UniPoolPairLiquidate._buildGateContext (UniPoolPairLiquidate.sol:973).
    fn build_gate_context(
        &self,
        is_token0: bool,
        armed: bool,
        result: &LiquidationResult,
        basis: GateBasis,
    ) -> GateContext {
        let mut gate = GateContext { is_token0, ..GateContext::default() };
        if !armed {
            return gate;
        }
        gate.armed = true;
        gate.basis = basis;
        (gate.base_borrowed, gate.base_collateral) = if is_token0 {
            (result.reserve0, result.reserve1)
        } else {
            (result.reserve1, result.reserve0)
        };
        let p = &self.s.pair;
        gate.precision0 = word(p.precision0);
        gate.precision1 = word(p.precision1);
        gate.price_scale = p.price_scale;
        gate.senior_book = basis.senior_book;
        gate
    }

    /// The exec walk's per-tick loop: from `start_tick` up to `current_tick` it settles each
    /// populated tick the gate admits, stopping at the budget (checked only once a due tick is in
    /// hand, the first always processed) or at the gate's refusal, either of which parks the side;
    /// then it folds the walk into `result`.
    ///
    /// port of UniPoolPairLiquidate._liquidateTicksLoop (UniPoolPairLiquidate.sol:1111).
    #[expect(clippy::too_many_arguments, reason = "the source's parameters one for one")]
    fn liquidate_ticks_loop(
        &mut self,
        side: Side,
        gate: &mut GateContext,
        max_iter: U256,
        current_tick: i32,
        start_tick: i32,
        effects: &mut LiquidationEffects,
        result: &mut LiquidationResult,
    ) -> Result<i32> {
        let mut last_liquidated_tick = INT24_MAX;
        let mut parked = false;
        let mut iterations = U256::ZERO;
        let mut i_tick = start_tick;
        // the threshold bounds the search: no populated tick above it is due. Its exhaustion means
        // the backlog is DRAINED at this threshold
        while let Some(found) = self
            .s
            .loans(side)
            .lowest_populated(i_tick, current_tick)
        {
            i_tick = found.tick;
            // budget checked BEFORE the commit and only once a due tick is in hand
            if !iterations.is_zero() && iterations >= max_iter {
                parked = true;
                break;
            }
            if !self.process_tick_liquidation(side, gate, i_tick, effects)? {
                parked = true;
                break;
            }
            last_liquidated_tick = i_tick;
            iterations = evm::add(iterations, U256::ONE);
        }
        if parked {
            if gate.is_token0 {
                result.parked0 = true;
            } else {
                result.parked1 = true;
            }
        }
        update_state_and_result(gate.is_token0, iterations, effects, result)?;
        Ok(last_liquidated_tick)
    }

    /// The view twin of [`Call::liquidate_until_stable`]: one full pass at the entry-state
    /// thresholds, then the bounded re-based passes, projected; the last pass's state, `result`
    /// accumulating the walks.
    ///
    /// port of UniPoolPairLiquidate._computeStableLiquidation (UniPoolPairLiquidate.sol:1170).
    pub(super) fn compute_stable_liquidation(
        &self,
        max_iter: U256,
        state: &UpdatedState,
        result: &mut LiquidationResult,
        entry: EntryTicks,
    ) -> Result<PreviewPass> {
        let mut pass = self.seed_preview(state)?;
        self.compute_preview_pass(max_iter, &entry, result, &mut pass)?;
        if pass.last0 == INT24_MAX && pass.last1 == INT24_MAX {
            return Ok(pass);
        }
        let mut spent = fp::add(result.liquidated_ticks0, result.liquidated_ticks1)?;
        if spent >= max_iter {
            // the door's FIRST-pass rule
            (result.parked0, result.parked1) = (true, true);
            return Ok(pass);
        }
        // each side resumes ABOVE its last previewed tick, pass for pass as the door's loop
        let mut idle = false;
        let mut p = 1u64;
        while p < PREAMBLE_LIQUIDATION_PASSES {
            let admitted = spent;
            // the LAST walk's flags, not the OR
            (result.parked0, result.parked1) = (false, false);
            // _computePreviewPass(maxIter - spent, _rebasedEntryTicks(state, result, pass_, pass ==
            // 1), result, pass_)
            let left = fp::sub(max_iter, spent)?;
            let rebased = self.rebased_entry_ticks(state, result, &mut pass, p == 1)?;
            self.compute_preview_pass(left, &rebased, result, &mut pass)?;
            spent = fp::add(result.liquidated_ticks0, result.liquidated_ticks1)?;
            if spent == admitted {
                idle = true;
                break;
            }
            if spent >= max_iter {
                break;
            }
            // ++pass: a checked uint256 increment below PREAMBLE_LIQUIDATION_PASSES
            p = p
                .checked_add(1)
                .ok_or(Revert::Panic(PANIC_OVERFLOW))?;
        }
        // the door's bound-stop re-check, priced at the projected commit
        if !idle {
            pass.solves.settled = self.park_ticks_due(state, result, pass.last0, pass.last1)?;
        }
        Ok(pass)
    }

    /// A re-based pass's thresholds at `result`'s reserves; the solve they priced off is recorded
    /// as the plan's latest, and on the first re-based pass the thresholds and their reserves too.
    ///
    /// port of UniPoolPairLiquidate._rebasedEntryTicks (UniPoolPairLiquidate.sol:1218).
    fn rebased_entry_ticks(
        &self,
        state: &UpdatedState,
        result: &LiquidationResult,
        pass: &mut PreviewPass,
        first: bool,
    ) -> Result<EntryTicks> {
        let entry;
        (entry, pass.solves.settled) = self.entry_ticks(state, result)?;
        if first {
            pass.solves.rebased = entry;
            (pass.solves.rebased_reserve0, pass.solves.rebased_reserve1) =
                (result.reserve0, result.reserve1);
        }
        Ok(entry)
    }

    /// Both sides' storage-seeded projections, each walk starting at its `lowestTick`
    /// (`int24.max`): the first pass's walk entry.
    ///
    /// port of UniPoolPairLiquidate._seedPreview (UniPoolPairLiquidate.sol:1271).
    pub(super) fn seed_preview(&self, state: &UpdatedState) -> Result<PreviewPass> {
        let p0 = self.seed_projection(Side::Token0, state.interest_multiplier0)?;
        let p1 = self.seed_projection(Side::Token1, state.interest_multiplier1)?;
        Ok(PreviewPass { p0, p1, last0: INT24_MAX, last1: INT24_MAX, ..Default::default() })
    }

    /// One previewed pass: both walks, then the commit's twin (seizure credits, then junior
    /// write-downs).
    ///
    /// port of UniPoolPairLiquidate._computePreviewPass (UniPoolPairLiquidate.sol:1284).
    fn compute_preview_pass(
        &self,
        max_iter: U256,
        entry: &EntryTicks,
        result: &mut LiquidationResult,
        pass: &mut PreviewPass,
    ) -> Result<()> {
        let (effects0, effects1) = self.compute_preview_walks(max_iter, entry, result, pass)?;
        preview_commit(result, pass, &effects0, &effects1)
    }

    /// One pass's two walks. An armed walk never steps through an unpriceable commit: once armed
    /// work was previewed, a pass whose thresholds both priced unarmed marks the walk as leaving
    /// the domain and previews nothing. A side previewing nothing carries its resume point.
    /// `(effects0, effects1)`.
    ///
    /// port of UniPoolPairLiquidate._computePreviewWalks (UniPoolPairLiquidate.sol:1302).
    fn compute_preview_walks(
        &self,
        max_iter: U256,
        entry: &EntryTicks,
        result: &mut LiquidationResult,
        pass: &mut PreviewPass,
    ) -> Result<(LiquidationEffects, LiquidationEffects)> {
        if pass.armed_work && !entry.priced0 && !entry.priced1 {
            pass.left_domain = true;
            (pass.liq0, pass.liq1) = (false, false);
            return Ok((LiquidationEffects::default(), LiquidationEffects::default()));
        }
        let (last0, effects0) =
            self.compute_liquidation(true, max_iter, entry.tick0, entry.priced0, result, pass)?;
        let (last1, effects1) =
            self.compute_liquidation(false, max_iter, entry.tick1, entry.priced1, result, pass)?;
        // per-pass, never the carried resume point
        pass.liq0 = last0 != INT24_MAX;
        pass.liq1 = last1 != INT24_MAX;
        if pass.liq0 {
            pass.last0 = last0;
        }
        if pass.liq1 {
            pass.last1 = last1;
        }
        // latched across passes
        if (entry.priced0 && pass.liq0) || (entry.priced1 && pass.liq1) {
            pass.armed_work = true;
        }
        Ok((effects0, effects1))
    }

    /// One side's projection on the state the accrual leaves at `interest_multiplier`: the
    /// previewed supply index and cut, the residual scaled debt a multiplier reset wipes, the
    /// accrual's reserve credit folded in, the positive front only.
    ///
    /// port of UniPoolPairLiquidate._seedProjection (UniPoolPairLiquidate.sol:1377).
    fn seed_projection(&self, side: Side, interest_multiplier: U256) -> Result<SideProjection> {
        let t = self.token(side);
        let (
            supply_index,
            unrealized_interest_cut,
            interest_cut_fraction,
            reserve_credit,
            reserve_credit_fraction,
        ) = self.preview_supply_accrual(side, interest_multiplier)?;
        let mut p = SideProjection {
            supply_index,
            unrealized_interest_cut,
            interest_cut_fraction,
            ..SideProjection::default()
        };
        // multiplier reset: the accrual wipes the residual scaled debt it could never cash
        p.scaled_borrow =
            if interest_multiplier < t.interest_multiplier { U256::ZERO } else { t.scaled_borrow };
        p.total_borrowed = t.total_borrowed;
        p.reserve_shares = t.reserve_shares;
        p.total_supply_shares = t.total_supply_shares;
        // the POSITIVE (debt-like) slice of the signed ledger
        p.fronted_yield = if positive(t.fronted_yield) { t.fronted_yield } else { U256::ZERO };
        p.reserve_dust = t.reserve_dust;
        p.reserve_dust_fraction = t.reserve_dust_fraction;
        if !(reserve_credit | reserve_credit_fraction).is_zero() {
            // view twin of the accrual's reserve credit, at the index it leaves
            let shares;
            (shares, p.reserve_dust, p.reserve_dust_fraction) = supplyindex::fold_reserve_inflow(
                reserve_credit,
                reserve_credit_fraction,
                p.reserve_dust,
                p.reserve_dust_fraction,
                p.supply_index,
            )?;
            p.reserve_shares = fp::add(p.reserve_shares, shares)?;
            p.total_supply_shares = fp::add(p.total_supply_shares, shares)?;
        }
        p.interest_multiplier = interest_multiplier;
        p.lent_collat_total = t.lent_collat_total;
        // uint256(token.supplyBalance) + token.lentOrderTotal + p_.lentCollatTotal, left to right
        p.senior_principal =
            fp::add(fp::add(t.supply_balance, t.lent_order_total)?, p.lent_collat_total)?;
        Ok(p)
    }

    /// A side's next walk start: its `lowestTick` until it has previewed a tick, then past the last
    /// one.
    ///
    /// port of UniPoolPairLiquidate._resumeTick (UniPoolPairLiquidate.sol:1568).
    fn resume_tick(&self, side: Side, last_tick: i32) -> Result<i32> {
        if last_tick == INT24_MAX {
            return Ok(self.token(side).lowest_tick);
        }
        // lastTick + 1: a checked int24 addition
        let next = last_tick
            .checked_add(1)
            .ok_or(Revert::Panic(PANIC_OVERFLOW))?;
        if next > INT24_MAX {
            return Err(Revert::Panic(PANIC_OVERFLOW));
        }
        Ok(next)
    }

    /// Parks each side whose next walk, priced at `result`'s reserves from `last0`/`last1`
    /// (`int24.max`: from `lowestTick`), would find a due tick in hand, writing the flags into
    /// `result`; the raw solve the thresholds priced off.
    ///
    /// port of UniPoolPairLiquidate._parkTicksDue (UniPoolPairLiquidate.sol:1581).
    pub(super) fn park_ticks_due(
        &self,
        state: &UpdatedState,
        result: &mut LiquidationResult,
        last0: i32,
        last1: i32,
    ) -> Result<CurveSolve> {
        let (entry, solve) = self.entry_ticks(state, result)?;
        let start0 = self.resume_tick(Side::Token0, last0)?;
        if self.tick_due(Side::Token0, start0, entry.tick0) {
            result.parked0 = true;
        }
        let start1 = self.resume_tick(Side::Token1, last1)?;
        if self.tick_due(Side::Token1, start1, entry.tick1) {
            result.parked1 = true;
        }
        Ok(solve)
    }

    /// Whether the side's first populated loan tick at or above `start_tick` sits at or below
    /// `current_tick`.
    ///
    /// port of UniPoolPairLiquidate._tickDue (UniPoolPairLiquidate.sol:1598).
    fn tick_due(&self, side: Side, start_tick: i32, current_tick: i32) -> bool {
        if !self.has_loans(side) || start_tick > current_tick {
            return false;
        }
        // the threshold bounds the search: a populated tick above it is not due
        self.s
            .loans(side)
            .lowest_populated(start_tick, current_tick)
            .is_some()
    }

    /// The view twin of [`Call::process_liquidation`]: one side's previewed walk from its resume
    /// point, its last previewed tick (`int24.max` when none) and its effects.
    ///
    /// port of UniPoolPairLiquidate._computeLiquidation (UniPoolPairLiquidate.sol:1614).
    fn compute_liquidation(
        &self,
        is_token0: bool,
        max_iter: U256,
        current_tick: i32,
        armed: bool,
        result: &mut LiquidationResult,
        pass: &PreviewPass,
    ) -> Result<(i32, LiquidationEffects)> {
        let mut last_tick = INT24_MAX;
        let mut effects = LiquidationEffects::default();
        let side = Side::of(is_token0);
        if !self.has_loans(side) {
            return Ok((last_tick, effects));
        }
        let i_tick = self.resume_tick(side, if is_token0 { pass.last0 } else { pass.last1 })?;
        if i_tick > current_tick {
            return Ok((last_tick, effects));
        }
        let basis = projected_gate_basis(pass, is_token0);
        let mut gate = self.build_gate_context(is_token0, armed, result, basis);
        last_tick = self.compute_ticks_loop(
            side,
            &mut gate,
            max_iter,
            current_tick,
            i_tick,
            &mut effects,
            result,
        )?;
        Ok((last_tick, effects))
    }

    /// The view twin of the exec walk's loop, stop for stop; the walk leaves the bitmap untouched,
    /// so it steps past each previewed tick.
    ///
    /// port of UniPoolPairLiquidate._computeTicksLoop (UniPoolPairLiquidate.sol:1648).
    #[expect(clippy::too_many_arguments, reason = "the source's parameters one for one")]
    fn compute_ticks_loop(
        &self,
        side: Side,
        gate: &mut GateContext,
        max_iter: U256,
        current_tick: i32,
        start_tick: i32,
        effects: &mut LiquidationEffects,
        result: &mut LiquidationResult,
    ) -> Result<i32> {
        let mut last_tick = INT24_MAX;
        let mut parked = false;
        let mut iterations = U256::ZERO;
        let mut i_tick = start_tick;
        while let Some(found) = self
            .s
            .loans(side)
            .lowest_populated(i_tick, current_tick)
        {
            i_tick = found.tick;
            if !iterations.is_zero() && iterations >= max_iter {
                parked = true;
                break;
            }
            if !compute_tick_liquidation(&found.data, gate, effects)? {
                parked = true;
                break;
            }
            last_tick = i_tick;
            // unchecked { iterations++; iTick++; }: both wrap
            iterations = evm::add(iterations, U256::ONE);
            i_tick = wrap_int24(i_tick.wrapping_add(1));
        }
        if parked {
            if gate.is_token0 {
                result.parked0 = true;
            } else {
                result.parked1 = true;
            }
        }
        update_state_and_result(gate.is_token0, iterations, effects, result)?;
        Ok(last_tick)
    }

    /// A drained curve's thresholds: each loan-holding side's orientation sentinel, `int24.min` for
    /// a side without loans. `(tick0, tick1)`.
    ///
    /// port of UniPoolPairLiquidate._outOfRatioTicks (UniPoolPairLiquidate.sol:1698).
    fn out_of_ratio_ticks(
        &self,
        result: &LiquidationResult,
        loans0: bool,
        loans1: bool,
    ) -> Result<(i32, i32)> {
        let tick0 =
            if loans0 { self.out_of_ratio_orientation_tick(true, result)? } else { INT24_MIN };
        let tick1 =
            if loans1 { self.out_of_ratio_orientation_tick(false, result)? } else { INT24_MIN };
        Ok((tick0, tick1))
    }

    /// `int24.max` (sweep all) when the borrowed side is the smaller one in value units at
    /// `result`'s reserves, else `int24.min` (skip).
    ///
    /// port of UniPoolPairLiquidate._outOfRatioOrientationTick (UniPoolPairLiquidate.sol:1712).
    fn out_of_ratio_orientation_tick(
        &self,
        is_token0: bool,
        result: &LiquidationResult,
    ) -> Result<i32> {
        let p = &self.s.pair;
        let value0 = fp::mul(result.reserve0, word(p.precision0))?;
        let value1 =
            fp::full_mul_div(fp::mul(result.reserve1, word(p.precision1))?, p.price_scale, WAD)?;
        let (value_borrowed, value_collateral) =
            if is_token0 { (value0, value1) } else { (value1, value0) };
        Ok(if value_borrowed < value_collateral { INT24_MAX } else { INT24_MIN })
    }

    /// Settles one tick once the gate admits it: its version bumped (its `TickData` orphaned, the
    /// new version's never written), its bit cleared, its effects accumulated and its scaled debt
    /// and phantom fee settled on the walk's running ledger. A refused tick stays untouched.
    ///
    /// port of UniPoolPairLiquidate._processTickLiquidation (UniPoolPairLiquidate.sol:1814).
    fn process_tick_liquidation(
        &mut self,
        side: Side,
        gate: &mut GateContext,
        tick: i32,
        effects: &mut LiquidationEffects,
    ) -> Result<bool> {
        crate::evm::protocol::unipool_v3::gas::count(|work| &mut work.loan_ticks);
        let loan = self.s.loans_mut(side).tick_mut(tick);
        // ONE storage->memory copy of the closing tick
        let td = loan.data;
        // check-then-process: the refused tick's storage is untouched
        if gate.armed && !gate_admits_tick(gate, effects, &td)? {
            return Ok(false);
        }
        // the next version, whose data no one wrote yet: token.tickVersion[tick] = tickVersion + 1,
        // a checked uint232 addition
        let version = fp::add(loan.version, U256::ONE)?;
        if version.bit_len() > 232 {
            return Err(Revert::Panic(PANIC_OVERFLOW));
        }
        loan.version = version;
        loan.data = TickData::default();
        loan.populated = false;
        effects.total_loans = fp::add(effects.total_loans, word(td.loans))?;
        effects.decrease_borrowed_reserve =
            fp::add128(effects.decrease_borrowed_reserve, td.amount)?;
        effects.increase_collateral_reserve =
            fp::add128(effects.increase_collateral_reserve, td.collateral)?;
        effects.increase_lent_collateral_reserve =
            fp::add128(effects.increase_lent_collateral_reserve, td.lent_collateral)?;
        effects.seized_collateral_shares =
            fp::add128(effects.seized_collateral_shares, td.collateral_shares)?;
        // STEP 1: the scaled-debt removal and the phantom-fee write-off; its return is the
        // LiquidatedTick event's
        settle_tick_ledger(td.scaled_debt, effects)?;
        Ok(true)
    }

    /// Stores the walk's running ledger once, at its end: the borrowed side's `scaledBorrow` and
    /// fee pot, and the collateral side's escrow release, clamped at zero.
    ///
    /// port of UniPoolPairLiquidate._writeWalkLedger (UniPoolPairLiquidate.sol:1893).
    fn write_walk_ledger(
        &mut self,
        side: Side,
        collateral_side: Side,
        effects: &LiquidationEffects,
    ) {
        let t = self.s.token_mut(side);
        t.scaled_borrow = effects.scaled_borrow;
        t.protocol_fees_accumulated = effects.protocol_fees_accumulated;
        let c = self.s.token_mut(collateral_side);
        // uint128(uint256(collateralSide.collateralBalance).zeroFloorSub(...))
        c.collateral_balance =
            low128(fp::zero_floor_sub(c.collateral_balance, effects.increase_collateral_reserve));
    }
}

/// Absorbs a realized loss on the junior claim (the LP basis), then caps the curve reserve at the
/// post-loss claim: `(absorbed, reserveDust, reserveDustFraction, pricingReserve)`.
///
/// port of UniPoolPairLiquidate._juniorLoss (UniPoolPairLiquidate.sol:669).
pub(super) fn junior_loss(
    reserve_shares: U256,
    total_supply_shares: U256,
    reserve_dust: U256,
    reserve_dust_fraction: U256,
    pricing_reserve: U256,
    loss: U256,
    supply_index: U256,
) -> Result<(U256, U256, U256, U256)> {
    let claim = supplyindex::lp_pricing_basis(
        reserve_shares,
        supply_index,
        reserve_dust,
        reserve_dust_fraction,
    )?;
    let mut loss = loss;
    if total_supply_shares <= reserve_shares {
        // a senior-less claim: the reserve is the floor
        loss = fp::min(loss, fp::zero_floor_sub(claim, pricing_reserve));
    }
    let (absorbed, dust, fraction) = supplyindex::fold_reserve_outflow(
        loss,
        reserve_shares,
        reserve_dust,
        reserve_dust_fraction,
        supply_index,
    )?;
    // a burn pays max(claim, principal), so a reserve above the claim would pay the LP out of
    // senior backing
    let capped = fp::min(pricing_reserve, fp::zero_floor_sub(claim, loss));
    Ok((absorbed, dust, fraction, capped))
}

/// The front a write-down may keep: the cash-anchored receivable rounded down, not the valuation
/// basis rounded up.
///
/// port of UniPoolPairLiquidate._retainableFront (UniPoolPairLiquidate.sol:707).
pub(super) fn retainable_front(
    surviving_supplier_interest: U256,
    scaled_borrow: U256,
    interest_multiplier: U256,
    total_borrowed: U256,
    unrealized_interest_cut: U256,
    cut_fraction: U256,
) -> Result<U256> {
    Ok(fp::min(
        surviving_supplier_interest,
        supplyindex::supplier_unpaid_interest(
            scaled_borrow,
            interest_multiplier,
            total_borrowed,
            unrealized_interest_cut,
            cut_fraction,
        )?,
    ))
}

/// The surviving loans' supplier-net accrued interest: the receivable a retained front can still
/// back.
///
/// port of UniPoolPairLiquidate._survivingSupplierInterest (UniPoolPairLiquidate.sol:728).
pub(super) fn surviving_supplier_interest(
    debt_after: U256,
    total_borrowed: U256,
    surviving_cut: U256,
) -> U256 {
    // surviving interest backs the reserve only while debt is open
    let surviving_interest = if total_borrowed.is_zero() {
        U256::ZERO
    } else {
        fp::zero_floor_sub(debt_after, total_borrowed)
    };
    fp::zero_floor_sub(surviving_interest, surviving_cut)
}

/// The value a pass takes out of one side's claims: the receivable it removes, net of the fee pot's
/// own dead cut.
///
/// port of UniPoolPairLiquidate._passLoss (UniPoolPairLiquidate.sol:757).
pub(super) fn pass_loss(
    debt_before: U256,
    debt_after: U256,
    total_borrowed: U256,
    principal_removed: U256,
    dead_cut: U256,
) -> Result<U256> {
    // a fully-unwound side's residual scaled dust is written-off interest, never a surviving
    // receivable
    let surviving_debt = if total_borrowed.is_zero() { U256::ZERO } else { debt_after };
    fp::add(
        principal_removed,
        fp::zero_floor_sub(
            fp::zero_floor_sub(fp::zero_floor_sub(debt_before, surviving_debt), principal_removed),
            dead_cut,
        ),
    )
}

/// A pass's split of one side's tracked unrealized cut: `(cutAfter, deadCut)`.
///
/// port of UniPoolPairLiquidate._splitPassCut (UniPoolPairLiquidate.sol:783).
pub(super) fn split_pass_cut(
    cut_before: U256,
    debt_after: U256,
    debt_before: U256,
    total_borrowed: U256,
    principal_removed: U256,
) -> Result<(U256, U256)> {
    if cut_before.is_zero() {
        return Ok((U256::ZERO, U256::ZERO));
    }
    if total_borrowed.is_zero() {
        return Ok((U256::ZERO, cut_before));
    }
    // pre-pass unpaid = debtBefore − pre-pass tb; the settled mirror plus the removed principal
    // rebuilds it
    supplyindex::split_interest_cut(
        cut_before,
        fp::zero_floor_sub(debt_before, fp::add(total_borrowed, principal_removed)?),
        fp::zero_floor_sub(debt_after, total_borrowed),
    )
}

/// The pass's senior dead-interest charge: the written-off interest's senior, supplier-net slice,
/// capped at what the front write-off left of it.
///
/// port of UniPoolPairLiquidate._deadSupplierCharge (UniPoolPairLiquidate.sol:812).
pub(super) fn dead_supplier_charge(
    debt_before: U256,
    debt_after: U256,
    principal_removed: U256,
    reserve_shares: U256,
    total_supply_shares: U256,
    dead_cut: U256,
    front_loss: U256,
) -> Result<U256> {
    if debt_before.is_zero() || total_supply_shares.is_zero() {
        return Ok(U256::ZERO);
    }
    let dead_interest =
        fp::zero_floor_sub(fp::zero_floor_sub(debt_before, debt_after), principal_removed);
    if dead_interest.is_zero() {
        return Ok(U256::ZERO);
    }
    // SENIOR-scoped by the share split, capped at what the front write-off left of the dead
    // interest
    Ok(fp::min(
        senior_dead_slice(
            dead_interest,
            dead_cut,
            fp::zero_floor_sub(total_supply_shares, reserve_shares),
            total_supply_shares,
        )?,
        fp::zero_floor_sub(fp::zero_floor_sub(dead_interest, dead_cut), front_loss),
    ))
}

/// The senior slice of a pass's written-off dead interest, rounded down.
///
/// port of UniPoolPairLiquidate._seniorDeadSlice (UniPoolPairLiquidate.sol:844).
fn senior_dead_slice(dead_interest: U256, dead_cut: U256, senior: U256, tss: U256) -> Result<U256> {
    // slice_ = deadInterest.zeroFloorSub(deadCut).fullMulDiv(senior, tss)
    fp::full_mul_div(fp::zero_floor_sub(dead_interest, dead_cut), senior, tss)
}

/// The senior book's growth over its principal at the supply index, rounded down.
///
/// port of UniPoolPairLiquidate._seniorGrowth (UniPoolPairLiquidate.sol:859).
pub(super) fn senior_growth(
    reserve_shares: U256,
    total_supply_shares: U256,
    supply_index: U256,
    senior_principal: U256,
) -> Result<U256> {
    Ok(fp::zero_floor_sub(
        fp::full_mul_div(
            fp::zero_floor_sub(total_supply_shares, reserve_shares),
            supply_index,
            RAY,
        )?,
        senior_principal,
    ))
}

/// The view twin's front-loss basis, read off the pass projection.
///
/// port of UniPoolPairLiquidate._projectedGateBasis (UniPoolPairLiquidate.sol:951).
fn projected_gate_basis(pass: &PreviewPass, is_token0: bool) -> GateBasis {
    let p = if is_token0 { &pass.p0 } else { &pass.p1 };
    GateBasis {
        front: p.fronted_yield,
        scaled_borrow: p.scaled_borrow,
        total_borrowed: p.total_borrowed,
        interest_cut: p.unrealized_interest_cut,
        interest_cut_fraction: p.interest_cut_fraction,
        multiplier: p.interest_multiplier,
        senior_book: p.total_supply_shares > p.reserve_shares,
    }
}

/// Whether the domain gate admits settling one more tick: the projected write-down fits the
/// reserve, and the projected balances clear the solve's cheap acceptance (`MIN_X`, `MAX_X`,
/// `MIN_X_RATIO`).
///
/// port of UniPoolPairLiquidate._gateAdmitsTick (UniPoolPairLiquidate.sol:1001).
fn gate_admits_tick(
    gate: &mut GateContext,
    effects: &LiquidationEffects,
    td: &TickData,
) -> Result<bool> {
    let (decrease, absorbs) = absorbs_tick(gate, effects, td)?;
    if !absorbs {
        return Ok(false);
    }
    let borrowed_after = fp::sub(gate.base_borrowed, decrease)?;
    // uint256(gate.baseCollateral) + effects.increaseCollateralReserve + td.collateral, left to
    // right
    let collateral_after = fp::add(
        fp::add(gate.base_collateral, effects.increase_collateral_reserve)?,
        td.collateral,
    )?;
    let (amount0, amount1) = if gate.is_token0 {
        (borrowed_after, collateral_after)
    } else {
        (collateral_after, borrowed_after)
    };
    let value0 = fp::mul(amount0, gate.precision0)?;
    let value1 = fp::full_mul_div(fp::mul(amount1, gate.precision1)?, gate.price_scale, WAD)?;
    let (hi, lo) = if value0 >= value1 { (value0, value1) } else { (value1, value0) };
    // the classifier's cheap stages, margin-free, short-circuit: the ratio is divided only by an hi
    // in range
    Ok(hi >= MIN_X && hi <= MAX_X && fp::full_mul_div(lo, WAD, hi)? >= MIN_X_RATIO)
}

/// The gate's absorption stage: whether the walk-entry reserve covers the admitted prefix's
/// projected write-down with this tick (principal, dead interest where a senior book carries it,
/// and the front write-off). On admission it credits the gate with the tick's dead interest and
/// scaled debt. `(decrease, absorbs)`, the projected reserve decrease through this tick.
///
/// port of UniPoolPairLiquidate._absorbsTick (UniPoolPairLiquidate.sol:1031).
fn absorbs_tick(
    gate: &mut GateContext,
    effects: &LiquidationEffects,
    td: &TickData,
) -> Result<(U256, bool)> {
    // dead interest reaches the reserve ONLY through the senior charge
    let dead = if gate.senior_book {
        fp::zero_floor_sub(
            fp::full_mul_div_up(td.scaled_debt, gate.basis.multiplier, RAY)?,
            td.amount,
        )
    } else {
        U256::ZERO
    };
    let principal_removed = fp::add(effects.decrease_borrowed_reserve, td.amount)?;
    // decrease_ = principalRemoved + gate.consumedDead + dead, left to right
    let mut decrease = fp::add(fp::add(principal_removed, gate.consumed_dead)?, dead)?;
    let front_loss = projected_front_loss(
        gate,
        principal_removed,
        fp::add(gate.consumed_scaled_debt, td.scaled_debt)?,
    )?;
    if fp::add(decrease, front_loss)? > gate.base_borrowed {
        return Ok((U256::ZERO, false));
    }
    gate.consumed_dead = fp::add(gate.consumed_dead, dead)?;
    gate.consumed_scaled_debt = fp::add(gate.consumed_scaled_debt, td.scaled_debt)?;
    // the front leg rides into the domain stage's borrowedAfter too
    decrease = fp::add(decrease, front_loss)?;
    Ok((decrease, true))
}

/// The front a write-down would realize as a junior loss when the walk stops with this tick
/// admitted, priced off the walk-entry basis and its entry cut.
///
/// port of UniPoolPairLiquidate._projectedFrontLoss (UniPoolPairLiquidate.sol:1074).
fn projected_front_loss(
    gate: &GateContext,
    principal_removed: U256,
    scaled_debt_removed: U256,
) -> Result<U256> {
    let b = &gate.basis;
    if b.front.is_zero() {
        return Ok(U256::ZERO);
    }
    let scaled_borrow_after = fp::zero_floor_sub(b.scaled_borrow, scaled_debt_removed);
    let total_borrowed_after = fp::zero_floor_sub(b.total_borrowed, principal_removed);
    let debt_after = supplyindex::aggregate_debt(scaled_borrow_after, b.multiplier)?;
    // the ENTRY cut stands in for the surviving one the commit nets
    let surviving = surviving_supplier_interest(debt_after, total_borrowed_after, b.interest_cut);
    let retainable = retainable_front(
        surviving,
        scaled_borrow_after,
        b.multiplier,
        total_borrowed_after,
        b.interest_cut,
        b.interest_cut_fraction,
    )?;
    Ok(fp::zero_floor_sub(b.front, retainable))
}

/// The view twin of the commit's phases 2 and 3: both sides' settle and seizure credits, then both
/// junior write-downs, on the previewed reserves and the carried projections; the front write-offs
/// land in `result`.
///
/// port of UniPoolPairLiquidate._previewCommit (UniPoolPairLiquidate.sol:1341).
fn preview_commit(
    result: &mut LiquidationResult,
    pass: &mut PreviewPass,
    effects0: &LiquidationEffects,
    effects1: &LiquidationEffects,
) -> Result<()> {
    let liq0 = pass.liq0;
    let liq1 = pass.liq1;
    // the charge's basis is the PRE-pass aggregate, read before the settle projection
    let debt_before0 = if liq0 {
        supplyindex::aggregate_debt(pass.p0.scaled_borrow, pass.p0.interest_multiplier)?
    } else {
        U256::ZERO
    };
    let debt_before1 = if liq1 {
        supplyindex::aggregate_debt(pass.p1.scaled_borrow, pass.p1.interest_multiplier)?
    } else {
        U256::ZERO
    };
    // phased exactly as the commit: BOTH sides settle and credit before EITHER write-down burns its
    // loss
    if liq0 {
        project_settled_side(&mut pass.p0, effects0);
        project_seized_collateral(&mut pass.p1, effects0)?;
    }
    if liq1 {
        project_settled_side(&mut pass.p1, effects1);
        project_seized_collateral(&mut pass.p0, effects1)?;
    }
    if liq0 {
        let front_loss;
        (result.reserve0, front_loss) = preview_write_down(
            &mut pass.p0,
            result.reserve0,
            debt_before0,
            effects0.decrease_borrowed_reserve,
        )?;
        result.front_loss0 = fp::add128(result.front_loss0, front_loss)?;
    }
    if liq1 {
        let front_loss;
        (result.reserve1, front_loss) = preview_write_down(
            &mut pass.p1,
            result.reserve1,
            debt_before1,
            effects1.decrease_borrowed_reserve,
        )?;
        result.front_loss1 = fp::add128(result.front_loss1, front_loss)?;
    }
    Ok(())
}

/// The view twin of the walk's and the commit's debt legs on the borrowed side.
///
/// port of UniPoolPairLiquidate._projectSettledSide (UniPoolPairLiquidate.sol:1416).
fn project_settled_side(p: &mut SideProjection, effects: &LiquidationEffects) {
    p.scaled_borrow = fp::zero_floor_sub(p.scaled_borrow, effects.scaled_debt_removed);
    p.total_borrowed = fp::zero_floor_sub(p.total_borrowed, effects.decrease_borrowed_reserve);
}

/// The view twin of the seizure credit's share legs on the collateral side: the non-lent seizure
/// and the lent shares' unrepresented remainder folded in, the lent shares re-homed, the lent
/// principal out of the senior book.
///
/// port of UniPoolPairLiquidate._projectSeizedCollateral (UniPoolPairLiquidate.sol:1424).
fn project_seized_collateral(p: &mut SideProjection, effects: &LiquidationEffects) -> Result<()> {
    let non_lent_seized = fp::zero_floor_sub(
        effects.increase_collateral_reserve,
        effects.increase_lent_collateral_reserve,
    );
    let (unrepresented, unrepresented_fraction) = supplyindex::unrepresented(
        effects.increase_lent_collateral_reserve,
        effects.seized_collateral_shares,
        p.supply_index,
    )?;
    let shares;
    (shares, p.reserve_dust, p.reserve_dust_fraction) = supplyindex::fold_reserve_inflow(
        fp::add(non_lent_seized, unrepresented)?,
        unrepresented_fraction,
        p.reserve_dust,
        p.reserve_dust_fraction,
        p.supply_index,
    )?;
    // p.reserveShares += shares + effects.seizedCollateralShares
    p.reserve_shares =
        fp::add(p.reserve_shares, fp::add(shares, effects.seized_collateral_shares)?)?;
    p.total_supply_shares = fp::add(p.total_supply_shares, shares)?;
    // mirrors the commit's lentCollatTotal debit
    let lent_after =
        fp::zero_floor_sub(p.lent_collat_total, effects.increase_lent_collateral_reserve);
    p.senior_principal = fp::sub(p.senior_principal, fp::sub(p.lent_collat_total, lent_after)?)?;
    p.lent_collat_total = lent_after;
    Ok(())
}

/// The view twin of the commit's junior write-down: the reserve after the dead-interest charge, the
/// front write-off and the claim cap, and the front written off (`(reserve, frontLoss)`, two
/// `uint128`s); it settles the projection's cut, shares, dust and front for the next pass.
///
/// port of UniPoolPairLiquidate._previewWriteDown (UniPoolPairLiquidate.sol:1452).
fn preview_write_down(
    p: &mut SideProjection,
    reserve: U256,
    debt_before: U256,
    principal_removed: U256,
) -> Result<(U256, U256)> {
    let (pricing_reserve, surviving_supplier_interest, loss) =
        preview_charge(p, reserve, debt_before, principal_removed)?;
    let fronted_after =
        fp::min(p.fronted_yield, projected_retainable_front(p, surviving_supplier_interest)?);
    let front_loss = fp::to_uint128(fp::sub(p.fronted_yield, fronted_after)?)?;
    // reserve_ = _projectJuniorLoss(p, pricingReserve.zeroFloorSub(frontLoss_), loss).toUint128()
    let reserve_out = fp::to_uint128(project_junior_loss(
        p,
        fp::zero_floor_sub(pricing_reserve, front_loss),
        loss,
    )?)?;
    // the projection carries the positive front only: the held reserve's credit nets it
    p.fronted_yield = fp::zero_floor_sub(
        fronted_after,
        fp::zero_floor_sub(fp::sub(reserve, reserve_out)?, front_loss),
    );
    Ok((reserve_out, front_loss))
}

/// `_retainableFront` off a side projection.
///
/// port of UniPoolPairLiquidate._projectedRetainableFront (UniPoolPairLiquidate.sol:1471).
fn projected_retainable_front(
    p: &SideProjection,
    surviving_supplier_interest: U256,
) -> Result<U256> {
    retainable_front(
        surviving_supplier_interest,
        p.scaled_borrow,
        p.interest_multiplier,
        p.total_borrowed,
        p.unrealized_interest_cut,
        p.interest_cut_fraction,
    )
}

/// The cut settle, the dead-interest charge and the pass loss of `_previewWriteDown`, in the order
/// the commit applies them; it writes the projection's surviving cut. `(pricingReserve,
/// survivingSupplierInterest, loss)`.
///
/// port of UniPoolPairLiquidate._previewCharge (UniPoolPairLiquidate.sol:1495).
fn preview_charge(
    p: &mut SideProjection,
    reserve: U256,
    debt_before: U256,
    principal_removed: U256,
) -> Result<(U256, U256, U256)> {
    let debt_after = supplyindex::aggregate_debt(p.scaled_borrow, p.interest_multiplier)?;
    // settle the projected cut FIRST
    let (cut_after, dead_cut) = split_pass_cut(
        p.unrealized_interest_cut,
        debt_after,
        debt_before,
        p.total_borrowed,
        principal_removed,
    )?;
    p.unrealized_interest_cut = cut_after;
    let surviving = surviving_supplier_interest(debt_after, p.total_borrowed, cut_after);
    let pricing_reserve = fp::zero_floor_sub(
        reserve,
        projected_charge(p, debt_before, debt_after, principal_removed, dead_cut, surviving)?,
    );
    let loss = pass_loss(debt_before, debt_after, p.total_borrowed, principal_removed, dead_cut)?;
    Ok((pricing_reserve, surviving, loss))
}

/// The commit's dead-interest charge off a side projection: the senior dead slice, capped at the
/// senior growth it still holds.
///
/// port of UniPoolPairLiquidate._projectedCharge (UniPoolPairLiquidate.sol:1523).
fn projected_charge(
    p: &SideProjection,
    debt_before: U256,
    debt_after: U256,
    principal_removed: U256,
    dead_cut: U256,
    surviving_supplier_interest: U256,
) -> Result<U256> {
    let front_loss = fp::zero_floor_sub(
        p.fronted_yield,
        projected_retainable_front(p, surviving_supplier_interest)?,
    );
    Ok(fp::min(
        dead_supplier_charge(
            debt_before,
            debt_after,
            principal_removed,
            p.reserve_shares,
            p.total_supply_shares,
            dead_cut,
            front_loss,
        )?,
        senior_growth(p.reserve_shares, p.total_supply_shares, p.supply_index, p.senior_principal)?,
    ))
}

/// The share and dust legs of `_previewWriteDown`: the junior loss applied to the projection; the
/// reserve capped at the post-loss claim.
///
/// port of UniPoolPairLiquidate._projectJuniorLoss (UniPoolPairLiquidate.sol:1545).
fn project_junior_loss(p: &mut SideProjection, pricing_reserve: U256, loss: U256) -> Result<U256> {
    let (absorbed, dust, fraction, capped) = junior_loss(
        p.reserve_shares,
        p.total_supply_shares,
        p.reserve_dust,
        p.reserve_dust_fraction,
        pricing_reserve,
        loss,
        p.supply_index,
    )?;
    (p.reserve_dust, p.reserve_dust_fraction) = (dust, fraction);
    p.reserve_shares = fp::sub(p.reserve_shares, absorbed)?;
    p.total_supply_shares = fp::sub(p.total_supply_shares, absorbed)?;
    Ok(capped)
}

/// Folds one side's walk into `result`: the totals, the borrowed reserve clamped at zero, the
/// collateral reserve credited (checked), the tick and position counts.
///
/// port of UniPoolPairLiquidate._updateStateAndResult (UniPoolPairLiquidate.sol:1748).
fn update_state_and_result(
    is_token0: bool,
    liquidated_ticks: U256,
    effects: &LiquidationEffects,
    result: &mut LiquidationResult,
) -> Result<()> {
    if is_token0 {
        result.total_amount0 = fp::add128(result.total_amount0, effects.decrease_borrowed_reserve)?;
        result.total_collateral1 =
            fp::add128(result.total_collateral1, effects.increase_collateral_reserve)?;
        result.total_lent_collateral1 =
            fp::add128(result.total_lent_collateral1, effects.increase_lent_collateral_reserve)?;
        result.collateral_shares1 =
            fp::add128(result.collateral_shares1, effects.seized_collateral_shares)?;
        // uint128(uint256(result.reserve0).zeroFloorSub(effects.decreaseBorrowedReserve))
        result.reserve0 =
            low128(fp::zero_floor_sub(result.reserve0, effects.decrease_borrowed_reserve));
        result.reserve1 = fp::add128(result.reserve1, effects.increase_collateral_reserve)?;
        result.liquidated_ticks0 = fp::add(result.liquidated_ticks0, liquidated_ticks)?;
        result.total_positions0 = fp::add(result.total_positions0, effects.total_loans)?;
    } else {
        result.total_amount1 = fp::add128(result.total_amount1, effects.decrease_borrowed_reserve)?;
        result.total_collateral0 =
            fp::add128(result.total_collateral0, effects.increase_collateral_reserve)?;
        result.total_lent_collateral0 =
            fp::add128(result.total_lent_collateral0, effects.increase_lent_collateral_reserve)?;
        result.collateral_shares0 =
            fp::add128(result.collateral_shares0, effects.seized_collateral_shares)?;
        result.reserve1 =
            low128(fp::zero_floor_sub(result.reserve1, effects.decrease_borrowed_reserve));
        result.reserve0 = fp::add128(result.reserve0, effects.increase_collateral_reserve)?;
        result.liquidated_ticks1 = fp::add(result.liquidated_ticks1, liquidated_ticks)?;
        result.total_positions1 = fp::add(result.total_positions1, effects.total_loans)?;
    }
    Ok(())
}

/// Accumulates one tick's effects once the gate admits it (the view twin of
/// `_processTickLiquidation`); a refused tick adds nothing.
///
/// port of UniPoolPairLiquidate._computeTickLiquidation (UniPoolPairLiquidate.sol:1785).
fn compute_tick_liquidation(
    tick_data: &TickData,
    gate: &mut GateContext,
    effects: &mut LiquidationEffects,
) -> Result<bool> {
    if gate.armed && !gate_admits_tick(gate, effects, tick_data)? {
        return Ok(false);
    }
    effects.total_loans = fp::add(effects.total_loans, word(tick_data.loans))?;
    effects.decrease_borrowed_reserve =
        fp::add128(effects.decrease_borrowed_reserve, tick_data.amount)?;
    effects.increase_collateral_reserve =
        fp::add128(effects.increase_collateral_reserve, tick_data.collateral)?;
    effects.increase_lent_collateral_reserve =
        fp::add128(effects.increase_lent_collateral_reserve, tick_data.lent_collateral)?;
    effects.seized_collateral_shares =
        fp::add128(effects.seized_collateral_shares, tick_data.collateral_shares)?;
    // the live twin removes this from its running scaledBorrow per tick; the view carries it into
    // the projection
    effects.scaled_debt_removed = fp::add(effects.scaled_debt_removed, tick_data.scaled_debt)?;
    Ok(true)
}

/// Removes the tick's exact scaled debt from the walk's running `scaledBorrow` and writes off its
/// share of the phantom fee cut: the pot is netted to the pre-pass realized floor plus the cut the
/// surviving unpaid interest still carries, never above what it holds. The pot's decrement (a
/// `uint128`).
///
/// port of UniPoolPairLiquidate._settleTickLedger (UniPoolPairLiquidate.sol:1855).
fn settle_tick_ledger(tick_scaled_debt: U256, effects: &mut LiquidationEffects) -> Result<U256> {
    let scaled_borrow_after = fp::zero_floor_sub(effects.scaled_borrow, tick_scaled_debt);
    effects.scaled_borrow = scaled_borrow_after;
    let total_borrowed_after =
        fp::zero_floor_sub(effects.total_borrowed_before, effects.decrease_borrowed_reserve);
    let unpaid_interest_after = fp::zero_floor_sub(
        supplyindex::aggregate_debt(scaled_borrow_after, effects.interest_multiplier)?,
        total_borrowed_after,
    );
    // a fully-unwound side carries no surviving cut
    let unrealized_cut_after = if total_borrowed_after.is_zero() {
        U256::ZERO
    } else {
        supplyindex::surviving_interest_cut(
            effects.unrealized_cut_before,
            effects.unpaid_before,
            unpaid_interest_after,
        )?
    };
    let fee_before = effects.protocol_fees_accumulated;
    // uint128(min(uint256(feeBefore), effects.realizedFeeBefore + unrealizedCutAfter))
    effects.protocol_fees_accumulated =
        low128(fp::min(fee_before, fp::add(effects.realized_fee_before, unrealized_cut_after)?));
    // protocolFeeWriteOff_ = feeBefore - effects.protocolFeesAccumulated: a checked uint128
    // subtraction
    fp::sub(fee_before, effects.protocol_fees_accumulated)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The explicit conversions at the ends of their types, which no recorded swap reaches.
    #[test]
    fn test_explicit_conversions() {
        let two = |n: usize| U256::ONE << n;
        assert_eq!(low128(two(128) + U256::from(5)), U256::from(5));
        assert_eq!(low96(two(96) + U256::from(5)), U256::from(5));
        // int128(x): the low 128 bits, sign-extended
        assert_eq!(int128_of(two(127) - U256::ONE), two(127) - U256::ONE);
        assert_eq!(int128_of(two(126)), two(126));
        assert_eq!(int128_of(two(127)), MIN_INT128);
        assert_eq!(int128_of(MIN_INT128 + two(126)), MIN_INT128 + two(126));
        assert_eq!(int128_of(two(128) + U256::ONE), U256::ONE);
        assert_eq!(wrap_int24(INT24_MAX), INT24_MAX);
        assert_eq!(wrap_int24(INT24_MAX + 1), INT24_MIN);
    }
}
