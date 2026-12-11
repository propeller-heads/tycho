// SPDX-License-Identifier: LicenseRef-Fynd-License-1.1
//! `UniPoolPairSweepPlan`: how many of the orders in a swap's path fill whole, and what the curve
//! takes before the one they stop at. The exact-out walk is left out.

use ruint::uint;

use super::{
    curve::{self, Bracket},
    fixedpoint::{self as fp, WAD},
    revert::PANIC_ARRAY_INDEX,
    sweep::{
        self, add_idx, at, sub_idx, target_pwad, Ctx, OrderFill, Pass, SweepResult, BRACKET_HI_MUL,
        BRACKET_LO_DIV, CERT_MARGIN_DIV, STOP_SHORT_MARGIN_DIV, UNBOUNDED_FLOW,
    },
    tickmath, Call, Result, Revert, Side, U256,
};

/// The literal `2`.
const TWO: U256 = uint!(2_U256);

/// `1e45`: `_uWarm`'s price-scale cap (UniPoolPairSweepPlan.sol:993).
const WARM_PRICE_SCALE_CAP: U256 = uint!(1000000000000000000000000000000000000000000000_U256);

/// `1e33`: `_uWarm`'s balance cap (UniPoolPairSweepPlan.sol:993-997).
const WARM_BALANCE_CAP: U256 = uint!(1000000000000000000000000000000000_U256);

/// The memory array write `a[i] = v` (its value computed first, as via-IR evaluates an assignment's
/// right-hand side before its left): `Panic(0x32)` past its length.
fn put(a: &mut [U256], i: u64, v: U256) -> Result<()> {
    let slot = usize::try_from(i)
        .ok()
        .and_then(|i| a.get_mut(i))
        .ok_or(Revert::Panic(PANIC_ARRAY_INDEX))?;
    *slot = v;
    Ok(())
}

/// `UniPoolPairSweepPlan.POS_SOLVE` (UniPoolPairSweepPlan.sol:64): `SplitPlan.mode`'s positioning
/// solve.
const POS_SOLVE: u8 = 0;

/// `UniPoolPairSweepPlan.POS_SNAP` (UniPoolPairSweepPlan.sol:66): the solve, then its canonical
/// lattice point.
const POS_SNAP: u8 = 1;

/// `UniPoolPairSweepPlan.SplitPlan` (UniPoolPairSweepPlan.sol:43): the split plan's working state.
#[derive(Clone, Debug, Default)]
struct SplitPlan {
    /// Index of the first in-path tick in the collected walk.
    start: u64,
    /// The candidate count.
    count: u64,
    /// How many candidates the lazy full-fill projection has covered so far.
    projected: u64,
    /// `cumW[j]`: the cumulative taker-flow consumption of candidates `0..j` filling fully.
    cum_w: Vec<U256>,
    /// The projection pass.
    proj: Pass,
    /// The positioning solver's warm-start memo.
    memo: curve::Bracket,
    /// The largest candidate count a deciding probe reached (0: none yet).
    good: u64,
    /// The deciding positioning input at `good`.
    good_need: U256,
    /// The smallest candidate count a deciding probe missed (`count + 1`: none yet).
    bad: u64,
    /// How the next probe positions: [`POS_SOLVE`] or [`POS_SNAP`].
    mode: u8,
    /// `prices[j]`: candidate `j`'s static price `B`.
    prices: Vec<U256>,
    /// Whether the list ended at a bracketed candidate no budget split reaches.
    truncated: bool,
    /// The leading candidates priced past the bracket's near end.
    near: u64,
    /// Whether the planning curve already lies past them.
    near_behind: bool,
}

/// `UniPoolPairSweepPlan.Locator` (UniPoolPairSweepPlan.sol:318): the boundary lies in `[k0, bad)`
/// as far as the curve's reach tells.
#[derive(Clone, Copy, Debug, Default)]
struct Locator {
    /// The deepest count located so far.
    k0: u64,
    /// The shallowest count located out of reach so far.
    bad: u64,
    /// The coin0 value balance where the last priced probe's curve ended (0 before one).
    x0: U256,
    /// Its `get_y`.
    x1: U256,
    /// That end's spot price (WAD; 0 before one).
    reach: U256,
}

impl Call<'_> {
    /// The in-path split: how many in-path walls fill (`kStar`), the curve input positioning the
    /// spot at the boundary one, and, when the whole book fills, the final residual's `get_y` and
    /// the residual it was solved for. `(kStar, posInput, yFinal, netFinal)`.
    ///
    /// port of UniPoolPairSweepPlan.planSplit (UniPoolPairSweepPlan.sol:79).
    pub(super) fn plan_split(
        &self,
        ctx: Ctx,
        input_side: Side,
        ticks: &[i32],
        start: u64,
        n_ticks: u64,
        p: Pass,
    ) -> Result<(u64, U256, U256, U256)> {
        crate::evm::protocol::unipool_v3::gas::count(|work| &mut work.books);
        let mut ctx = ctx;
        let mut plan = open_plan(&mut ctx, ticks, start, n_ticks, &p)?;
        if plan.count == 0 {
            return Ok((0, U256::ZERO, U256::ZERO, U256::ZERO));
        }
        let mut loc = Locator { k0: 1, bad: plan.bad, ..Locator::default() };
        let k0 = self.locate(&ctx, input_side, ticks, &mut plan, &p, &mut loc)?;
        if k0 == plan.count {
            let (y_final, net_final) =
                self.fills_whole_book(&ctx, input_side, ticks, &mut plan, &p)?;
            if !y_final.is_zero() {
                return Ok((k0, U256::ZERO, y_final, net_final));
            }
        }
        let (k_star, pos_input) =
            self.boundary_from(&mut ctx, input_side, ticks, &mut plan, &p, k0)?;
        // yFinal_ and netFinal_ are zero past the shortcut: _fillsWholeBook zeroes netFinal_ with
        // yFinal_
        Ok((k_star, pos_input, U256::ZERO, U256::ZERO))
    }

    /// Whether the budget fills every candidate whole and still moves the planning curve past the
    /// last `B` by the margin: the final residual's `get_y` (zero otherwise) and that residual.
    /// `(yFinal, netFinal)`.
    ///
    /// port of UniPoolPairSweepPlan._fillsWholeBook (UniPoolPairSweepPlan.sol:147).
    fn fills_whole_book(
        &self,
        ctx: &Ctx,
        input_side: Side,
        ticks: &[i32],
        plan: &mut SplitPlan,
        p: &Pass,
    ) -> Result<(U256, U256)> {
        let c = &p.curve;
        // the residual prices on reserveD, the positioning on c.d: one curve, or no shortcut
        if p.reserve_d.is_zero() || p.reserve_d != c.d {
            return Ok((U256::ZERO, U256::ZERO));
        }
        let last = sub_idx(plan.count, 1)?;
        self.project_to(ctx, input_side, ticks, plan, last)?;
        if plan.projected != last {
            return Ok((U256::ZERO, U256::ZERO));
        }
        let coin0 = ctx.in_coin == 0;
        {
            let funded = if last == 0 { U256::ZERO } else { at(&plan.cum_w, sub_idx(last, 1)?)? };
            if p.in_remaining <= funded {
                return Ok((U256::ZERO, U256::ZERO));
            }
            let mut left = fp::sub(p.in_remaining, funded)?;
            if last != 0 {
                left = fp::zero_floor_sub(left, fp::div(funded, U256::from(last))?);
            }
            if end_balance(c, coin0, left)? > fp::mul(c.d, BRACKET_HI_MUL)? {
                return Ok((U256::ZERO, U256::ZERO));
            }
        }
        let b = at(&plan.prices, last)?;
        plan.proj.under_filled = false;
        let tick = at(ticks, add_idx(plan.start, last)?)?;
        self.quote_fill_tick(ctx, input_side, tick, b, &mut plan.proj)?;
        let w = fp::sub(UNBOUNDED_FLOW, plan.proj.in_remaining)?;
        put(&mut plan.cum_w, last, w)?;
        plan.projected = plan.count;
        if plan.proj.under_filled || p.in_remaining <= at(&plan.cum_w, last)? {
            return Ok((U256::ZERO, U256::ZERO));
        }
        let mut net_final = fp::sub(p.in_remaining, at(&plan.cum_w, last)?)?;
        let y_final = ends_past(ctx, c, net_final, b)?;
        if y_final.is_zero() {
            net_final = U256::ZERO;
        }
        Ok((y_final, net_final))
    }

    /// Locates the boundary from count 2 (a gallop, then bisection) on the curve's reach alone; it
    /// decides nothing, and arms the memo at the last priced curve end.
    ///
    /// port of UniPoolPairSweepPlan._locate (UniPoolPairSweepPlan.sol:336).
    fn locate(
        &self,
        ctx: &Ctx,
        input_side: Side,
        ticks: &[i32],
        plan: &mut SplitPlan,
        p: &Pass,
        loc: &mut Locator,
    ) -> Result<u64> {
        let mut c = 2;
        let mut step = TWO;
        while add_idx(loc.k0, 1)? < loc.bad {
            let verdict = self.located(ctx, input_side, ticks, plan, p, loc, c)?;
            if verdict == 2 {
                if jumps_to_last(ctx, plan, p, loc, c)? {
                    step = U256::from(loc.bad);
                }
            } else if verdict == 0 {
                step = U256::ZERO;
            }
            c = if step.is_zero() {
                // loc.k0 + (loc.bad - loc.k0) / 2
                add_idx(loc.k0, sub_idx(loc.bad, loc.k0)? / 2)?
            } else {
                // min(loc.k0 + step, loc.bad - 1): the minimum fits a count
                let reach = fp::add(U256::from(loc.k0), step)?;
                let top = sub_idx(loc.bad, 1)?;
                if reach < U256::from(top) {
                    reach.as_limbs()[0]
                } else {
                    top
                }
            };
            step = fp::evm::shl_u(1, step);
        }
        let k0 = loc.k0;
        // the last curve end lies next to the boundary: the first deciding solve starts there, its
        // point canonical
        if !loc.x0.is_zero() {
            arm_point(&mut plan.memo, loc.x0, loc.x1);
        }
        Ok(k0)
    }

    /// Probes count `k` on the curve's reach: 0 when `k` is out of reach, 1 when located, 2 when
    /// every deeper count of the bracket is too.
    ///
    /// port of UniPoolPairSweepPlan._located (UniPoolPairSweepPlan.sol:399).
    #[expect(clippy::too_many_arguments, reason = "the source's parameters")]
    fn located(
        &self,
        ctx: &Ctx,
        input_side: Side,
        ticks: &[i32],
        plan: &mut SplitPlan,
        p: &Pass,
        loc: &mut Locator,
        k: u64,
    ) -> Result<u8> {
        self.project_to(ctx, input_side, ticks, plan, sub_idx(k, 1)?)?;
        let (left, rem) = plan_left(plan, p, k)?;
        if !left {
            loc.bad = k;
            return Ok(0);
        }
        let (priced, reach) = plan_reach(ctx, &p.curve, rem, loc)?;
        if !priced {
            loc.k0 = k;
            return Ok(1);
        }
        loc.reach = reach;
        plan_bound(ctx, plan, loc, k, reach)
    }

    /// The deciding boundary: the largest count the deciding probes reach, galloped out of `k0` and
    /// bisected, with its positioning input. `(kStar, posInput)`.
    ///
    /// port of UniPoolPairSweepPlan._boundaryFrom (UniPoolPairSweepPlan.sol:561).
    fn boundary_from(
        &self,
        ctx: &mut Ctx,
        input_side: Side,
        ticks: &[i32],
        plan: &mut SplitPlan,
        p: &Pass,
        k0: u64,
    ) -> Result<(u64, U256)> {
        crate::evm::protocol::unipool_v3::gas::count(|work| &mut work.boundaries);
        if k0 > plan.good && k0 < plan.bad {
            self.probe_det(ctx, input_side, ticks, plan, p, k0, false)?;
        }
        let mut step = U256::ONE;
        if plan.good >= k0 {
            while add_idx(plan.good, 1)? < plan.bad {
                // c = k0 + step, clamped into (good, bad)
                let sum = fp::add(U256::from(k0), step)?;
                let mut c = u64::try_from(sum).unwrap_or(u64::MAX);
                if c <= plan.good {
                    c = add_idx(plan.good, 1)?;
                }
                if c >= plan.bad {
                    c = sub_idx(plan.bad, 1)?;
                }
                if !self.probe_det(ctx, input_side, ticks, plan, p, c, true)? {
                    break;
                }
                step = fp::evm::shl_u(1, step);
            }
        } else {
            while add_idx(plan.good, 1)? < plan.bad {
                // c = k0 > step ? k0 - step : 0, clamped into (good, bad)
                let k0w = U256::from(k0);
                let mut c = if k0w > step { fp::sub(k0w, step)?.as_limbs()[0] } else { 0 };
                if c <= plan.good {
                    c = add_idx(plan.good, 1)?;
                }
                if c >= plan.bad {
                    c = sub_idx(plan.bad, 1)?;
                }
                if self.probe_det(ctx, input_side, ticks, plan, p, c, false)? {
                    break;
                }
                step = fp::evm::shl_u(1, step);
            }
        }
        while sub_idx(plan.bad, plan.good)? > 1 {
            let c = add_idx(plan.good, sub_idx(plan.bad, plan.good)? / 2)?;
            self.probe_det(ctx, input_side, ticks, plan, p, c, false)?;
        }
        Ok((plan.good, plan.good_need))
    }

    /// One deciding probe at `k`, recorded into the plan: a quick miss without positioning, or the
    /// reachability predicate positioned cold (the first and last counts) or on the canonical point
    /// (the others).
    ///
    /// port of UniPoolPairSweepPlan._probeDet (UniPoolPairSweepPlan.sol:605).
    #[expect(clippy::too_many_arguments, reason = "the source's parameters")]
    fn probe_det(
        &self,
        ctx: &mut Ctx,
        input_side: Side,
        ticks: &[i32],
        plan: &mut SplitPlan,
        p: &Pass,
        k: u64,
        quick: bool,
    ) -> Result<bool> {
        // a miss decided without positioning is the same miss at the last count too
        if quick && k >= 2 && self.misses_past_good(ctx, input_side, ticks, plan, p, k)? {
            if k < plan.bad {
                plan.bad = k;
            }
            return Ok(false);
        }
        // the first and last counts position cold, every other one on its canonical point
        let positioned = positioned_at(plan, k)?;
        if positioned == 1 || (positioned == plan.count && !plan.truncated) {
            plan.memo = Bracket::default();
        } else {
            plan.mode = POS_SNAP;
        }
        let (ok, need_in) = self.reachable(ctx, input_side, ticks, plan, p, k)?;
        plan.mode = POS_SOLVE;
        record(plan, k, ok, need_in);
        Ok(ok)
    }

    /// A miss at `k` decided without positioning: the budget under the good count's need past its
    /// full fills, or a curve end stopping short of `B_k`.
    ///
    /// port of UniPoolPairSweepPlan._missesPastGood (UniPoolPairSweepPlan.sol:641).
    fn misses_past_good(
        &self,
        ctx: &Ctx,
        input_side: Side,
        ticks: &[i32],
        plan: &mut SplitPlan,
        p: &Pass,
        k: u64,
    ) -> Result<bool> {
        self.project_to(ctx, input_side, ticks, plan, sub_idx(k, 1)?)?;
        // k == plan.good + 1 && p.inRemaining < plan.cumW[k - 2] + plan.goodNeed, short-circuit
        if k == add_idx(plan.good, 1)? &&
            p.in_remaining < fp::add(at(&plan.cum_w, sub_idx(k, 2)?)?, plan.good_need)?
        {
            return Ok(true);
        }
        self.quick_short(ctx, input_side, ticks, plan, p, k)
    }

    /// Whether the budget left past candidates `0..k−2`'s full fills provably stops short of `B_k`.
    ///
    /// port of UniPoolPairSweepPlan._quickShort (UniPoolPairSweepPlan.sol:662).
    fn quick_short(
        &self,
        ctx: &Ctx,
        input_side: Side,
        ticks: &[i32],
        plan: &mut SplitPlan,
        p: &Pass,
        k: u64,
    ) -> Result<bool> {
        self.project_to(ctx, input_side, ticks, plan, sub_idx(k, 1)?)?;
        let funded = at(&plan.cum_w, sub_idx(k, 2)?)?;
        if p.in_remaining < funded {
            return Ok(true);
        }
        let budget = fp::sub(p.in_remaining, funded)?;
        sweep::stops_short_at(ctx, &p.curve, budget, at(&plan.prices, sub_idx(k, 1)?)?)
    }

    /// The reachability predicate at count `k`: the budget covers the first `k − 1` candidates'
    /// full fills plus the curve input positioning the spot at the count [`positioned_at`] names;
    /// with that positioning input (zero out of the bracket). `(ok, needIn)`.
    ///
    /// port of UniPoolPairSweepPlan._reachable (UniPoolPairSweepPlan.sol:687).
    fn reachable(
        &self,
        ctx: &mut Ctx,
        input_side: Side,
        ticks: &[i32],
        plan: &mut SplitPlan,
        p: &Pass,
        k: u64,
    ) -> Result<(bool, U256)> {
        self.project_to(ctx, input_side, ticks, plan, sub_idx(k, 1)?)?;
        let mut in_range = true;
        let mut need_in = U256::ZERO;
        // a near candidate the planning curve already lies past needs no positioning
        if k > plan.near || !plan.near_behind {
            let b = at(&plan.prices, sub_idx(positioned_at(plan, k)?, 1)?)?;
            (need_in, in_range) =
                curve_input_to_price(ctx, &p.curve, b, &mut plan.memo, plan.mode)?;
        }
        if !in_range {
            return Ok((false, need_in));
        }
        let funded = if k >= 2 { at(&plan.cum_w, sub_idx(k, 2)?)? } else { U256::ZERO };
        Ok((p.in_remaining >= fp::add(funded, need_in)?, need_in))
    }

    /// Extends the full-fill projection to `count` candidates through [`Call::quote_fill_tick`]
    /// under the unbounded flow: every wall's budget-capped full consumption joins `cumW`.
    ///
    /// port of UniPoolPairSweepPlan._projectTo (UniPoolPairSweepPlan.sol:742).
    fn project_to(
        &self,
        ctx: &Ctx,
        input_side: Side,
        ticks: &[i32],
        plan: &mut SplitPlan,
        count: u64,
    ) -> Result<()> {
        while plan.projected < count {
            let j = plan.projected;
            let tick = at(ticks, add_idx(plan.start, j)?)?;
            let b = at(&plan.prices, j)?;
            self.quote_fill_tick(ctx, input_side, tick, b, &mut plan.proj)?;
            let w = fp::sub(UNBOUNDED_FLOW, plan.proj.in_remaining)?;
            put(&mut plan.cum_w, j, w)?;
            plan.projected = add_idx(plan.projected, 1)?;
        }
        Ok(())
    }

    /// The view twin of the sweep's tick fill: the same reads and pass bookkeeping, no state write.
    ///
    /// port of UniPoolPairSweepPlan._quoteFillTick (UniPoolPairSweepPlan.sol:765).
    fn quote_fill_tick(
        &self,
        ctx: &Ctx,
        input_side: Side,
        tick: i32,
        b: U256,
        p: &mut Pass,
    ) -> Result<()> {
        // NON-LENT sub-bucket first, then LENT, each capped by its OWN delivery sub-budget,
        // threading the SAME flow
        self.quote_sub_bucket(ctx, input_side, tick, b, p, false)?;
        self.quote_sub_bucket(ctx, input_side, tick, b, p, true)
    }

    /// The view twin of the sweep's sub-bucket fill: the shared [`Call::price_sub_bucket`]
    /// decisions, then the pass bookkeeping alone.
    ///
    /// port of UniPoolPairSweepPlan._quoteSubBucket (UniPoolPairSweepPlan.sol:788).
    fn quote_sub_bucket(
        &self,
        ctx: &Ctx,
        input_side: Side,
        tick: i32,
        b: U256,
        p: &mut Pass,
        is_lent: bool,
    ) -> Result<()> {
        let mut o = OrderFill::default();
        let (f, _) = self.price_sub_bucket(ctx, input_side, tick, b, p, is_lent, &mut o)?;
        // a sub-bucket filled whole, or empty, fills alike under any flow at or above its cost
        if !f.filled {
            if !f.empty {
                p.under_filled = true;
            }
            return Ok(());
        }
        if o.filled_input != o.combined {
            p.under_filled = true;
        }
        // consume the pass budgets IDENTICALLY to the fill's legs, storage-write-free
        let sub = self
            .s
            .exec(input_side)
            .sub(tick, is_lent);
        let (custody_debit, yield_principal_filled, growth_booked, _) =
            sweep::consume_fill_budgets(&sub.bucket, &o, p, is_lent)?;
        p.res.custody_debit = fp::add(p.res.custody_debit, custody_debit)?;
        p.res.lent_principal_filled = fp::add(p.res.lent_principal_filled, yield_principal_filled)?;
        p.res.growth_booked = fp::add(p.res.growth_booked, growth_booked)?;
        p.res.taker_out = fp::add(p.res.taker_out, o.filled_input)?;
        p.in_remaining = fp::sub(p.in_remaining, f.flow_used)?;
        p.res.maker_fee_reserved = fp::add(p.res.maker_fee_reserved, o.maker_fee)?;
        Ok(())
    }
}

/// Whether `net` alone moves the planning curve past `b` by the stop-short margin, on the
/// residual's solve: the end's `get_y` when it lies past `b` by the margin, else 0.
///
/// port of UniPoolPairSweepPlan._endsPast (UniPoolPairSweepPlan.sol:185).
fn ends_past(ctx: &Ctx, c: &curve::State, net: U256, b: U256) -> Result<U256> {
    let coin0 = ctx.in_coin == 0;
    // tryGetDyOn's own IN balance and get_y for this input: the solve the residual reuses
    let x_in = end_balance(c, coin0, net)?;
    if x_in < fp::div(c.d, BRACKET_LO_DIV)? || x_in > fp::mul(c.d, BRACKET_HI_MUL)? {
        return Ok(U256::ZERO);
    }
    let (y, ok) = curve::try_get_y(c.ann, c.gamma, x_in, c.d)?;
    if !ok {
        return Ok(U256::ZERO);
    }
    let target = target_pwad(b, c.price_scale)?;
    // a positioning lands within POSITIONING_TOL_WAD of its root: an end past b by the margin funds
    // it
    if coin0 {
        let p_end = curve::get_p(c.ann, c.gamma, x_in, y, c.d)?;
        if p_end > target && fp::sub(p_end, target)? > fp::div(target, STOP_SHORT_MARGIN_DIV)? {
            return Ok(y);
        }
    } else {
        let p_end = curve::get_p(c.ann, c.gamma, y, x_in, c.d)?;
        if p_end < target && fp::sub(target, p_end)? > fp::div(target, STOP_SHORT_MARGIN_DIV)? {
            return Ok(y);
        }
    }
    Ok(U256::ZERO)
}

/// Opens the split plan: the candidate cutoff, the prefix sums and the projection pass (the bracket
/// it solves written into `ctx`).
///
/// port of UniPoolPairSweepPlan._openPlan (UniPoolPairSweepPlan.sol:215).
fn open_plan(
    ctx: &mut Ctx,
    ticks: &[i32],
    start: u64,
    n_ticks: u64,
    p: &Pass,
) -> Result<SplitPlan> {
    // each bracket end is solved at most once per pass
    live_cert(ctx, p)?;
    let mut plan = SplitPlan { start, ..SplitPlan::default() };
    // plan_.prices = new uint256[](nTicks - start)
    let n = usize::try_from(sub_idx(n_ticks, start)?)
        .map_err(|_too_long| Revert::Panic(PANIC_ALLOC))?;
    plan.prices = vec![U256::ZERO; n];
    while add_idx(start, plan.count)? < n_ticks {
        let b = tickmath::price_at_tick(at(ticks, add_idx(start, plan.count)?)?, ctx.grid)?;
        put(&mut plan.prices, plan.count, b)?;
        // bridge WAD spot → WAD pre-scale get_p for the bracket range gate
        let target = target_pwad(b, p.curve.price_scale)?;
        // past the whole budget's own curve end by the stop-short margin: every count misses it and
        // the ones after
        if beyond_reach(ctx, target)? {
            plan.truncated = in_bracket(ctx, &p.curve, target)?;
            break;
        }
        if !in_bracket(ctx, &p.curve, target)? {
            // past the NEAR end the tick lies between the spot and the bracket: these candidates
            // form the prefix
            if !past_near_end(ctx, target) {
                break;
            }
            plan.near = add_idx(plan.near, 1)?;
        }
        plan.count = add_idx(plan.count, 1)?;
    }
    if plan.near != 0 {
        plan.near_behind = ctx.anchored && inside_near_end(ctx, &p.curve)?;
        // a near prefix the curve has not passed positions at the first candidate inside the
        // bracket: none, no fill
        if !plan.near_behind && plan.count == plan.near {
            plan.count = 0;
        }
    }
    if plan.count == 0 {
        return Ok(plan);
    }

    let count = usize::try_from(plan.count).map_err(|_too_long| Revert::Panic(PANIC_ALLOC))?;
    plan.cum_w = vec![U256::ZERO; count];
    plan.bad = add_idx(plan.count, 1)?;
    plan.proj = Pass {
        in_remaining: UNBOUNDED_FLOW,
        dead_budget: p.dead_budget,
        lent_budget: p.lent_budget,
        surplus_budget: p.surplus_budget,
        front_budget: p.front_budget,
        capacity_budget: p.capacity_budget,
        uncounted_budget: p.uncounted_budget,
        counted_lent: p.counted_lent,
        headroom: p.headroom,
        unbooked_budget: p.unbooked_budget,
        receivable_room: p.receivable_room,
        front_credit: p.front_credit,
        lend_borrow_bps: p.lend_borrow_bps,
        curve: p.curve,
        reserve_d: p.reserve_d,
        res: SweepResult::default(),
        front_booked: U256::ZERO,
        under_filled: false,
    };
    Ok(plan)
}

/// `Panic(0x41)`: a memory allocation past the EVM's limit (a length that does not fit the
/// platform's `usize`).
const PANIC_ALLOC: u64 = 0x41;

/// Whether the walls up to the bracket's last count, at the projected mean, and the curve fit what
/// is left, so the last count is the next probe.
///
/// port of UniPoolPairSweepPlan._jumpsToLast (UniPoolPairSweepPlan.sol:368).
fn jumps_to_last(ctx: &Ctx, plan: &SplitPlan, p: &Pass, loc: &Locator, k: u64) -> Result<bool> {
    if k < 2 || loc.reach.is_zero() {
        return Ok(true);
    }
    let top = sub_idx(loc.bad, 1)?;
    let funded = at(&plan.cum_w, sub_idx(k, 2)?)?;
    let left = fp::sub(p.in_remaining, funded)?;
    // walls = funded * (top - k + 1) / (k - 1)
    let span = fp::add(fp::sub(U256::from(top), U256::from(k))?, U256::ONE)?;
    let walls = fp::div(fp::mul(funded, span)?, U256::from(sub_idx(k, 1)?))?;
    let last = at(&plan.prices, sub_idx(top, 1)?)?;
    let spot = ctx.spot0;
    let to_last = if spot > last { fp::sub(spot, last)? } else { fp::sub(last, spot)? };
    let to_reach =
        if spot > loc.reach { fp::sub(spot, loc.reach)? } else { fp::sub(loc.reach, spot)? };
    if to_reach.is_zero() {
        return Ok(true);
    }
    // past this reach the last price leaves nothing for the walls, and below it the scaling stays
    // under `left`
    if to_last > to_reach {
        return Ok(false);
    }
    Ok(left >= walls && fp::sub(left, walls)? >= fp::full_mul_div(left, to_last, to_reach)?)
}

/// What the first `k − 1` full fills leave of the budget, and whether anything is left. `(left,
/// rem)`.
///
/// port of UniPoolPairSweepPlan._left (UniPoolPairSweepPlan.sol:428).
fn plan_left(plan: &SplitPlan, p: &Pass, k: u64) -> Result<(bool, U256)> {
    let funded = if k >= 2 { at(&plan.cum_w, sub_idx(k, 2)?)? } else { U256::ZERO };
    if p.in_remaining >= funded {
        Ok((true, fp::sub(p.in_remaining, funded)?))
    } else {
        Ok((false, U256::ZERO))
    }
}

/// Narrows the locator by probe `k`'s reach, widened by the stop-short margin.
///
/// port of UniPoolPairSweepPlan._bound (UniPoolPairSweepPlan.sol:445).
fn plan_bound(ctx: &Ctx, plan: &SplitPlan, loc: &mut Locator, k: u64, reach: U256) -> Result<u8> {
    // widened by the stop-short margin: a count priced inside it may be reached, one priced past it
    // is not
    let margin = fp::div(reach, STOP_SHORT_MARGIN_DIV)?;
    let reach = if ctx.is_token0_out { fp::sub(reach, margin)? } else { fp::add(reach, margin)? };
    if !within(ctx, at(&plan.prices, sub_idx(k, 1)?)?, reach) {
        loc.bad = k;
        // a shallower count is left more for the curve: one priced inside this reach is located as
        // well
        let mut j = sub_idx(k, 1)?;
        while j > loc.k0 {
            if within(ctx, at(&plan.prices, sub_idx(j, 1)?)?, reach) {
                loc.k0 = j;
                break;
            }
            j = sub_idx(j, 1)?;
        }
        return Ok(0);
    }
    loc.k0 = k;
    // a deeper count is left less for the curve: the first priced past this reach is out of it
    let mut j = add_idx(k, 1)?;
    while j < loc.bad {
        if !within(ctx, at(&plan.prices, sub_idx(j, 1)?)?, reach) {
            loc.bad = j;
            return Ok(1);
        }
        j = add_idx(j, 1)?;
    }
    Ok(2)
}

/// Whether `b` sits at or before `reach` in the sweep direction.
///
/// port of UniPoolPairSweepPlan._within (UniPoolPairSweepPlan.sol:479).
fn within(ctx: &Ctx, b: U256, reach: U256) -> bool {
    if ctx.is_token0_out {
        b >= reach
    } else {
        b <= reach
    }
}

/// The spot where the planning curve ends when `amount` alone is fed, its end point recorded on
/// `loc`; false where the end leaves the bracket's caps or `get_y` refuses it. `(ok, spot)`.
///
/// port of UniPoolPairSweepPlan._reach (UniPoolPairSweepPlan.sol:491).
fn plan_reach(
    ctx: &Ctx,
    c: &curve::State,
    amount: U256,
    loc: &mut Locator,
) -> Result<(bool, U256)> {
    let coin0 = ctx.in_coin == 0;
    let x = end_balance(c, coin0, amount)?;
    if x < fp::div(c.d, BRACKET_LO_DIV)? || x > fp::mul(c.d, BRACKET_HI_MUL)? {
        return Ok((false, U256::ZERO));
    }
    let (y, in_domain) = curve::try_get_y_analytic(c.ann, c.gamma, x, c.d)?;
    if !in_domain {
        return Ok((false, U256::ZERO));
    }
    (loc.x0, loc.x1) = if coin0 { (x, y) } else { (y, x) };
    Ok((true, end_spot(c, loc)?))
}

/// The moved coin's value balance after `amount` is fed: 2^256 − 1 past the bracket's ceiling
/// (coin1).
///
/// port of UniPoolPairSweepPlan._endBalance (UniPoolPairSweepPlan.sol:512).
fn end_balance(c: &curve::State, coin0: bool, amount: U256) -> Result<U256> {
    let raw = fp::add(if coin0 { c.reserve0 } else { c.reserve1 }, amount)?;
    if coin0 {
        return fp::mul(raw, c.precision0);
    }
    // the bracket ceiling is checked before the scale-up
    if fp::mul(raw, c.precision1)? >
        fp::full_mul_div(fp::mul(c.d, BRACKET_HI_MUL)?, WAD, c.price_scale)?
    {
        return Ok(U256::MAX);
    }
    fp::full_mul_div(fp::mul(raw, c.precision1)?, c.price_scale, WAD)
}

/// The locator's end point's spot price (WAD, coin0/coin1).
///
/// port of UniPoolPairSweepPlan._endSpot (UniPoolPairSweepPlan.sol:535).
fn end_spot(c: &curve::State, loc: &Locator) -> Result<U256> {
    fp::full_mul_div(curve::get_p(c.ann, c.gamma, loc.x0, loc.x1, c.d)?, c.price_scale, WAD)
}

/// Narrows the plan's deciding bounds by one verdict.
///
/// port of UniPoolPairSweepPlan._record (UniPoolPairSweepPlan.sol:544).
fn record(plan: &mut SplitPlan, k: u64, ok: bool, need_in: U256) {
    if ok {
        if k > plan.good {
            (plan.good, plan.good_need) = (k, need_in);
        }
    } else if k < plan.bad {
        plan.bad = k;
    }
}

/// The count the probe at `k` positions at: `k`, or the first count past a near prefix not yet
/// passed.
///
/// port of UniPoolPairSweepPlan._positionedAt (UniPoolPairSweepPlan.sol:715).
fn positioned_at(plan: &SplitPlan, k: u64) -> Result<u64> {
    if k <= plan.near && !plan.near_behind {
        add_idx(plan.near, 1)
    } else {
        Ok(k)
    }
}

/// The net raw IN input that moves the planning curve's spot to `b` (zero when already past it),
/// and whether `b` is inside the reconstruction bracket: the fast closed-probe solve warm-started
/// from the memo, else the bracketed Illinois solve seeded from it; on the canonical point in
/// `POS_SNAP` mode. `(netIn, ok)`.
///
/// port of UniPoolPairSweepPlan._curveInputToPrice (UniPoolPairSweepPlan.sol:837).
fn curve_input_to_price(
    ctx: &mut Ctx,
    c: &curve::State,
    b: U256,
    memo: &mut Bracket,
    mode: u8,
) -> Result<(U256, bool)> {
    // bridge WAD spot → WAD pre-scale get_p
    let target = target_pwad(b, c.price_scale)?;
    // hoisted range gate: outside the bracket the sweep cannot POSITION the wall
    if !in_bracket(ctx, c, target)? {
        return Ok((U256::ZERO, false));
    }

    let mut mode = mode;
    let (fast_ok, mut x0, mut x1);
    if mode == POS_SNAP {
        (fast_ok, x0, x1) = try_fast_canonical(ctx, c, memo, target)?;
        if fast_ok {
            mode = POS_SOLVE;
        }
    } else {
        (fast_ok, x0, x1) = try_fast_positioning(ctx, c, memo, target)?;
    }
    if !fast_ok {
        // TIER 2: the bracketed Illinois solver seeded from the memo, its bracket adopted back into
        // it
        if ctx.p_lo_pwad.is_zero() {
            set_bracket_lo(ctx, c)?;
        }
        if ctx.p_hi_pwad.is_zero() {
            set_bracket_hi(ctx, c)?;
        }
        seed_positioning(ctx, memo, target);
        *memo = curve::solve_positioning(c.ann, c.gamma, c.d, target, *memo)?;
        x0 = if ctx.is_token0_out { memo.lo } else { memo.hi };
        // the chosen endpoint's y when the bracket carries it; 0 ⇒ cold-solved in the conversion
        // below
        x1 = if ctx.is_token0_out { memo.y_lo } else { memo.y_hi };
    }
    if mode != POS_SOLVE {
        // the canonical point is a function of the target alone
        if !snap(ctx, c, memo, target, x0)? {
            return Ok((U256::ZERO, false));
        }
        (x0, x1) = (memo.lo, memo.y_lo);
    }

    // the IN coin's value-unit target back to a RAW reserve, diffed against the current reserve (0
    // if reached)
    let net_in = if ctx.in_coin == 0 {
        let target_raw0 = fp::div(x0, c.precision0)?;
        if target_raw0 > c.reserve0 {
            fp::sub(target_raw0, c.reserve0)?
        } else {
            U256::ZERO
        }
    } else {
        if x1.is_zero() {
            x1 = curve::get_y_analytic(c.ann, c.gamma, x0, c.d)?;
        }
        let target_raw1 = fp::div(fp::full_mul_div(x1, WAD, c.price_scale)?, c.precision1)?;
        if target_raw1 > c.reserve1 {
            fp::sub(target_raw1, c.reserve1)?
        } else {
            U256::ZERO
        }
    };
    Ok((net_in, true))
}

/// Arms the memo with the canonical lattice point of a solve's landing; false when the lattice
/// holds none on the clamp side inside the bracket.
///
/// port of UniPoolPairSweepPlan._snap (UniPoolPairSweepPlan.sol:905).
fn snap(
    ctx: &Ctx,
    c: &curve::State,
    memo: &mut Bracket,
    target: U256,
    x_landing: U256,
) -> Result<bool> {
    let (ok, x0, x1) =
        curve::canonical_point(c.ann, c.gamma, c.d, target, !ctx.is_token0_out, x_landing)?;
    arm_point(memo, x0, x1);
    Ok(ok)
}

/// The fast tier snapped to its canonical point; a hit arms the memo. `(ok, x0, x1)`.
///
/// port of UniPoolPairSweepPlan._tryFastCanonical (UniPoolPairSweepPlan.sol:926).
fn try_fast_canonical(
    ctx: &Ctx,
    c: &curve::State,
    memo: &mut Bracket,
    target: U256,
) -> Result<(bool, U256, U256)> {
    let warm = u_warm(c, memo)?;
    let (ok, x0, x1) =
        curve::try_fast_canonical(c.ann, c.gamma, c.d, target, !ctx.is_token0_out, warm)?;
    if ok {
        arm_point(memo, x0, x1);
    }
    Ok((ok, x0, x1))
}

/// Arms the memo with a point as a degenerate bracket.
///
/// port of UniPoolPairSweepPlan._armPoint (UniPoolPairSweepPlan.sol:942).
fn arm_point(memo: &mut Bracket, x0: U256, x1: U256) {
    memo.lo = x0;
    memo.hi = x0;
    memo.y_lo = x1;
    memo.y_hi = x1;
    memo.p_lo = U256::ZERO;
    memo.p_hi = U256::ZERO;
}

/// The fast tier (`EffectiveState.tryFastReconstruct`); a hit re-arms the memo as a degenerate
/// bracket at the anchored point. `(ok, x0, x1)`.
///
/// port of UniPoolPairSweepPlan._tryFastPositioning (UniPoolPairSweepPlan.sol:960).
fn try_fast_positioning(
    ctx: &Ctx,
    c: &curve::State,
    memo: &mut Bracket,
    target: U256,
) -> Result<(bool, U256, U256)> {
    // the arguments left to right: the warm start is computed before the call
    let warm = u_warm(c, memo)?;
    let (ok, x0, x1, price) =
        curve::try_fast_reconstruct(c.ann, c.gamma, c.d, target, !ctx.is_token0_out, warm)?;
    if !ok {
        return Ok((false, U256::ZERO, U256::ZERO));
    }
    (memo.lo, memo.hi) = (x0, x0);
    (memo.p_lo, memo.p_hi) = (price, price);
    (memo.y_lo, memo.y_hi) = (x1, x1);
    Ok((true, x0, x1))
}

/// The fast tier's warm start: the memo's root product when armed, else the live on-curve balance
/// product in value units when every factor is in range; zero (cold) otherwise.
///
/// port of UniPoolPairSweepPlan._uWarm (UniPoolPairSweepPlan.sol:981).
fn u_warm(c: &curve::State, memo: &Bracket) -> Result<U256> {
    // memo products are on-curve, so bounded by the curve domain
    if !memo.lo.is_zero() && !memo.y_lo.is_zero() {
        return fp::mul(memo.lo, memo.y_lo);
    }
    let (p0, p1) = (c.precision0, c.precision1);
    // p0 != 0 && p1 != 0 && priceScale != 0 && priceScale <= 1e45 && reserve0 <= 1e33 / p0 &&
    // reserve1 <= 1e33 / p1
    if !p0.is_zero() &&
        !p1.is_zero() &&
        !c.price_scale.is_zero() &&
        c.price_scale <= WARM_PRICE_SCALE_CAP &&
        c.reserve0 <= fp::div(WARM_BALANCE_CAP, p0)? &&
        c.reserve1 <= fp::div(WARM_BALANCE_CAP, p1)?
    {
        let x1v = fp::full_mul_div(fp::mul(c.reserve1, p1)?, c.price_scale, WAD)?;
        if x1v <= WARM_BALANCE_CAP {
            return fp::mul(fp::mul(c.reserve0, p0)?, x1v);
        }
    }
    Ok(U256::ZERO)
}

/// Assembles a valid solver bracket for `target` into the memo: an end survives only when its
/// recorded price sits on its own side of the target and strictly inside the global bracket, else
/// it falls back to the global end.
///
/// port of UniPoolPairSweepPlan._seedPositioning (UniPoolPairSweepPlan.sol:1006).
fn seed_positioning(ctx: &Ctx, memo: &mut Bracket, target: U256) {
    let (g_lo, g_hi) = (ctx.bracket_lo, ctx.bracket_hi);
    if memo.p_lo.is_zero() || memo.p_lo > target || memo.lo <= g_lo || memo.lo >= g_hi {
        memo.lo = g_lo;
        memo.p_lo = ctx.p_lo_pwad;
        memo.y_lo = U256::ZERO; // the endpoint moved without a solve: its Newton seed is unknown
                                // (cold)
    }
    if memo.p_hi.is_zero() || memo.p_hi < target || memo.hi >= g_hi || memo.hi <= g_lo {
        memo.hi = g_hi;
        memo.p_hi = ctx.p_hi_pwad;
        memo.y_hi = U256::ZERO;
    }
}

/// Writes the bracket's lower end and its price into `ctx`.
///
/// port of UniPoolPairSweepPlan._setBracketLo (UniPoolPairSweepPlan.sol:1051).
fn set_bracket_lo(ctx: &mut Ctx, c: &curve::State) -> Result<()> {
    (ctx.bracket_lo, _, ctx.p_lo_pwad) = curve::bracket_lo(c.ann, c.gamma, c.d)?;
    Ok(())
}

/// Writes the bracket's upper end and its price into `ctx`.
///
/// port of UniPoolPairSweepPlan._setBracketHi (UniPoolPairSweepPlan.sol:1058).
fn set_bracket_hi(ctx: &mut Ctx, c: &curve::State) -> Result<()> {
    (ctx.bracket_hi, _, ctx.p_hi_pwad) = curve::bracket_hi(c.ann, c.gamma, c.d)?;
    Ok(())
}

/// Whether `pLo <= target <= pHi`, a bracket end solved only when no certificate places the target
/// past it.
///
/// port of UniPoolPairSweepPlan._inBracket (UniPoolPairSweepPlan.sol:1067).
fn in_bracket(ctx: &mut Ctx, c: &curve::State, target: U256) -> Result<bool> {
    if ctx.cert_above.is_zero() || target < ctx.cert_above {
        if ctx.p_lo_pwad.is_zero() {
            set_bracket_lo(ctx, c)?;
        }
        if target < ctx.p_lo_pwad {
            return Ok(false);
        }
    }
    if ctx.cert_below.is_zero() || target > ctx.cert_below {
        if ctx.p_hi_pwad.is_zero() {
            set_bracket_hi(ctx, c)?;
        }
        if target > ctx.p_hi_pwad {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Whether a target [`in_bracket`] refused lies past the bracket's near end (between the spot and
/// the bracket), not its far one.
///
/// port of UniPoolPairSweepPlan._pastNearEnd (UniPoolPairSweepPlan.sol:1087).
fn past_near_end(ctx: &Ctx, target: U256) -> bool {
    // a refusal at the far end may leave the near end unsolved (zero): only a solved end places the
    // target
    if ctx.is_token0_out {
        !ctx.p_hi_pwad.is_zero() && target > ctx.p_hi_pwad
    } else {
        target < ctx.p_lo_pwad
    }
}

/// Whether the planning curve's own price lies inside the bracket's near end, which is then behind
/// it.
///
/// port of UniPoolPairSweepPlan._insideNearEnd (UniPoolPairSweepPlan.sol:1096).
fn inside_near_end(ctx: &Ctx, c: &curve::State) -> Result<bool> {
    let x1 = fp::full_mul_div(fp::mul(c.reserve1, c.precision1)?, c.price_scale, WAD)?;
    let p_curve = curve::get_p(c.ann, c.gamma, fp::mul(c.reserve0, c.precision0)?, x1, c.d)?;
    Ok(if ctx.is_token0_out { p_curve <= ctx.p_hi_pwad } else { p_curve >= ctx.p_lo_pwad })
}

/// Whether `target` lies past the whole budget's own curve end by the stop-short margin.
///
/// port of UniPoolPairSweepPlan._beyondReach (UniPoolPairSweepPlan.sol:1110).
fn beyond_reach(ctx: &Ctx, target: U256) -> Result<bool> {
    if ctx.is_token0_out {
        let end = ctx.cert_above;
        Ok(!end.is_zero() &&
            target < end &&
            fp::sub(end, target)? > fp::div(end, STOP_SHORT_MARGIN_DIV)?)
    } else {
        let end = ctx.cert_below;
        Ok(!end.is_zero() &&
            target > end &&
            fp::sub(target, end)? > fp::div(end, STOP_SHORT_MARGIN_DIV)?)
    }
}

/// The near side's certificate: the spot's own target, when the planning curve is the residual's
/// solve and its point sits inside the bracket by the margin.
///
/// port of UniPoolPairSweepPlan._liveCert (UniPoolPairSweepPlan.sol:1123).
fn live_cert(ctx: &mut Ctx, p: &Pass) -> Result<()> {
    let c = &p.curve;
    if p.reserve_d.is_zero() || p.reserve_d != c.d || ctx.spot0.is_zero() || ctx.spot0 == U256::MAX
    {
        return Ok(());
    }
    let x0 = fp::mul(c.reserve0, c.precision0)?;
    let x1 = fp::full_mul_div(fp::mul(c.reserve1, c.precision1)?, c.price_scale, WAD)?;
    let floor = curve::bracket_floor(c.gamma, c.d)?;
    // in-path targets lie past spot0 in the travel direction: its own target bounds them on the
    // near side
    let spot_target = target_pwad(ctx.spot0, c.price_scale)?;
    if ctx.is_token0_out {
        let hi = fp::mul(c.d, BRACKET_HI_MUL)?;
        // x0 <= hi - hi / CERT_MARGIN_DIV && x1 >= floor + floor / CERT_MARGIN_DIV, short-circuit
        if x0 <= fp::sub(hi, fp::div(hi, CERT_MARGIN_DIV)?)? &&
            x1 >= fp::add(floor, fp::div(floor, CERT_MARGIN_DIV)?)?
        {
            ctx.cert_below = spot_target;
        }
    } else {
        let lo = fp::max(fp::div(c.d, BRACKET_LO_DIV)?, floor);
        if x0 >= fp::add(lo, fp::div(lo, CERT_MARGIN_DIV)?)? {
            ctx.cert_above = spot_target;
        }
    }
    Ok(())
}
