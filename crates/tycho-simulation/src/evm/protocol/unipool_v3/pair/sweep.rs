// SPDX-License-Identifier: LicenseRef-Fynd-License-1.1
//! `UniPoolPairSweep`: the orders ("walls") a swap fills, then the curve for what is left. The
//! events and the functions only a quote view or an exact-out swap reaches are left out.

use ruint::uint;

use super::{
    availability,
    call::word,
    claim::rescale_bucket,
    curve,
    execmath::{
        self, MIN_ENTRY_FACTOR, RESCALE_FLOOR, SLOT_DRAINED, SLOT_FRESH, SLOT_OPEN, SLOT_POT,
    },
    fixedpoint::{self as fp, BPS, MAX_UINT160, PIPS, RAY, WAD},
    revert::{PANIC_ARRAY_INDEX, PANIC_OVERFLOW},
    slot, supplyindex, tickmath, Call, ExecBucket, Result, Revert, Side, TickGrid, U256,
};

/// `UniPoolPairSweep.SweepResult` (UniPoolPairSweep.sol:55): one forward-pass sweep's result, which
/// the swap commits.
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct SweepResult {
    /// Total OUT-token the taker receives: the walls' `filledInput` at `B` plus the curve
    /// residual's output.
    pub(super) taker_out: U256,
    /// The NET IN-token that moved the curve: `net = Σ flowUsed + residualNetIn`.
    pub(super) residual_net_in: U256,
    /// The OUT-token the curve paid for the residual.
    pub(super) residual_out: U256,
    /// The LP-fee share redirected to the filled makers.
    pub(super) maker_fee_reserved: U256,
    /// The spot where an anchored curve leg stopped (WAD); 0 when the leg priced raw or did not
    /// run.
    pub(super) walk_end: U256,
    /// The maker-input custody the fills consume (quote-only: zero on the swap).
    pub(super) custody_debit: U256,
    /// The admitted-lent order principal the fills consume (quote-only).
    pub(super) lent_principal_filled: U256,
    /// The growth the fills book onto `frontedYield` (quote-only).
    pub(super) growth_booked: U256,
}

/// `UniPoolPairSweep.Pass` (UniPoolPairSweep.sol:87): the single mutable pass state.
#[derive(Clone, Copy, Debug, Default)]
pub(in crate::evm::protocol::unipool_v3) struct Pass {
    /// The taker's remaining NET IN budget.
    pub(super) in_remaining: U256,
    /// The non-lent delivery sub-budget.
    pub(super) dead_budget: U256,
    /// The lent delivery sub-budget.
    pub(super) lent_budget: U256,
    /// The backing surplus funding the lent fills' delivered growth.
    pub(super) surplus_budget: U256,
    /// The advance sub-budget (`UniPoolPairClaim.frontableCeiling`).
    pub(super) front_budget: U256,
    /// The principal-unit room the side cap leaves lent exits.
    pub(super) capacity_budget: U256,
    /// The lent principal past the lend budget, which the side cap does not count.
    pub(super) uncounted_budget: U256,
    /// The lent total the side cap counts, less the counted principal the fills took.
    pub(super) counted_lent: U256,
    /// The side cap less the gross debt, in tokens, after the fills so far.
    pub(super) headroom: U256,
    /// The backing surplus the growth no front books may still draw.
    pub(super) unbooked_budget: U256,
    /// The supplier-net receivable less the positive front.
    pub(super) receivable_room: U256,
    /// The prepaid credit a booking absorbs first, `max(−frontedYield, 0)`.
    pub(super) front_credit: U256,
    /// The pair's lent-escrow borrow fraction.
    pub(super) lend_borrow_bps: U256,
    /// The moving Curve V2 memory reserves.
    pub(in crate::evm::protocol::unipool_v3) curve: curve::State,
    /// The invariant solved from `curve`'s current reserves; zero once they move or when none is
    /// held.
    pub(super) reserve_d: U256,
    /// The accumulating result.
    pub(super) res: SweepResult,
    /// The fills' ledger increases on `frontedYield`.
    pub(super) front_booked: U256,
    /// Whether a quoted sub-bucket filled short of its whole resting since the flag was cleared.
    pub(super) under_filled: bool,
}

/// `UniPoolPairSweep.Ctx` (UniPoolPairSweep.sol:138): the per-sweep context.
#[derive(Clone, Copy, Debug, Default)]
pub(in crate::evm::protocol::unipool_v3) struct Ctx {
    /// Whether token0 is the taker OUT token.
    pub(super) is_token0_out: bool,
    /// The taker IN token's Curve coin index, 0 or 1.
    pub(super) in_coin: usize,
    /// The taker OUT token's Curve coin index, 0 or 1.
    out_coin: usize,
    /// The raw WAD spot captured once pre-pass: the stale classifier.
    pub(super) spot0: U256,
    /// The reconstruction bracket's `x0` floor.
    pub(super) bracket_lo: U256,
    /// The bracket's `x0` ceiling.
    pub(super) bracket_hi: U256,
    /// The bracket's price floor (`get_p` at `bracketLo`, WAD pre-scale).
    pub(super) p_lo_pwad: U256,
    /// The bracket's price ceiling (`get_p` at `bracketHi`, WAD pre-scale).
    pub(super) p_hi_pwad: U256,
    /// The token0 raw → 18-decimal value multiplier.
    precision0: U256,
    /// The token1 raw → 18-decimal value multiplier.
    precision1: U256,
    /// The static mid LP rate driving the maker-fee split.
    lp_swap_fee_pips_resolved: U256,
    /// The share of a lent fill's mid-rate LP fee redirected to the maker.
    maker_fee_lent_pips: U256,
    /// The share of a non-lent fill's mid-rate LP fee redirected to the maker.
    maker_fee_non_lent_pips: U256,
    /// The maker-input side's placement minimum (raw units).
    min_residual: U256,
    /// The pair's tick grid pricing every collected tick's `B`.
    pub(in crate::evm::protocol::unipool_v3) grid: TickGrid,
    /// A `get_p` target at or above it is at or above `pLoPwad` (0 when none).
    pub(super) cert_above: U256,
    /// A `get_p` target at or below it is at or below `pHiPwad` (0 when none).
    pub(super) cert_below: U256,
    /// Whether the pass's curve leg prices on the consumed band anchor's effective reserves.
    pub(super) anchored: bool,
}

/// `UniPoolTypes.OrderFill` (UniPoolTypes.sol:429): one sub-bucket fill's order-leg working
/// amounts.
#[derive(Clone, Copy, Debug, Default)]
pub(in crate::evm::protocol::unipool_v3) struct OrderFill {
    /// The bucket's pre-fill resting yield-leg shares.
    pub(in crate::evm::protocol::unipool_v3) yield_shares: U256,
    /// `toUnderlying(yieldShares, L)`.
    pub(in crate::evm::protocol::unipool_v3) yield_value: U256,
    /// The bucket's pre-fill resting dead-leg principal.
    pub(in crate::evm::protocol::unipool_v3) fixed_resting: U256,
    /// `yieldValue + fixedResting`.
    pub(in crate::evm::protocol::unipool_v3) combined: U256,
    /// The order-leg maker input consumed this fill.
    pub(in crate::evm::protocol::unipool_v3) filled_input: U256,
    /// The order-leg reserved output.
    pub(in crate::evm::protocol::unipool_v3) maker_output: U256,
    /// The LP-fee share redirected to this sub-bucket's makers.
    pub(in crate::evm::protocol::unipool_v3) maker_fee: U256,
    /// The dead leg's consumed principal.
    pub(in crate::evm::protocol::unipool_v3) fixed_filled: U256,
    /// The yield leg's consumed value.
    pub(in crate::evm::protocol::unipool_v3) yield_filled: U256,
    /// The yield leg's consumed supply shares.
    pub(in crate::evm::protocol::unipool_v3) shares_consumed: U256,
    /// The `orderBalance` decrement.
    pub(in crate::evm::protocol::unipool_v3) custody_debit: U256,
    /// The reserved-output share the flip re-routed to the flip cell.
    pub(in crate::evm::protocol::unipool_v3) flipped_proceeds: U256,
    /// The reserved output the claim pot keeps.
    pub(in crate::evm::protocol::unipool_v3) kept_proceeds: U256,
}

/// `UniPoolPairSweep.WallFill` (UniPoolPairSweep.sol:787): one wall fill's amount split.
#[derive(Clone, Copy, Debug, Default)]
struct WallFill {
    /// Total maker input consumed (the taker's OUT at the wall).
    filled_input: U256,
    /// The maker's reserved output: the fill's value at `B`, rounded down.
    maker_output: U256,
    /// The taker NET IN flow the fill consumes.
    flow_used: U256,
}

/// `UniPoolPairSweep.SubBucketFill` (UniPoolPairSweep.sol:804): one sub-bucket fill's decisions.
#[expect(clippy::struct_excessive_bools, reason = "the source's memory struct")]
#[derive(Clone, Copy, Debug, Default)]
pub(in crate::evm::protocol::unipool_v3) struct SubBucketFill {
    /// Whether the sub-bucket carries no resting value, or one worth under one raw IN unit at `B`.
    pub(super) empty: bool,
    /// Whether a fill lands.
    pub(in crate::evm::protocol::unipool_v3) filled: bool,
    /// Whether the fill consumes the whole sub-bucket.
    fully_consumed: bool,
    /// Whether the tag carries `SLOT_FRESH`.
    fresh: bool,
    /// The pre-fill remaining factor.
    factor: U256,
    /// The post-fill remaining factor.
    new_factor: U256,
    /// The taker flow the fill consumes.
    pub(super) flow_used: U256,
}

/// `UniPoolPairSweep.UNBOUNDED_FLOW` (UniPoolPairSweep.sol:530), `1 << 200`: the projection's flow
/// sentinel.
pub(super) const UNBOUNDED_FLOW: U256 = U256::from_limbs([0, 0, 0, 1 << 8]);

/// `UniPoolPairSweep.STOP_SHORT_MARGIN_DIV` (UniPoolPairSweep.sol:534), 1e6.
pub(super) const STOP_SHORT_MARGIN_DIV: U256 = uint!(1000000_U256);

/// `UniPoolPairSweep.CERT_MARGIN_DIV` (UniPoolPairSweep.sol:537), 1e6.
pub(super) const CERT_MARGIN_DIV: U256 = uint!(1000000_U256);

/// `UniPoolPairEffectiveState.BRACKET_LO_DIV` (UniPoolPairEffectiveState.sol:20).
pub(super) const BRACKET_LO_DIV: U256 = uint!(64_U256);

/// `UniPoolPairEffectiveState.BRACKET_HI_MUL` (UniPoolPairEffectiveState.sol:22).
pub(super) const BRACKET_HI_MUL: U256 = uint!(4_U256);

/// `type(uint16).max`: `_lentValueCharge`'s per-fill ceil allowance (UniPoolPairSweep.sol:1688).
const UINT16_MAX: U256 = uint!(65535_U256);

/// `2 * BPS`: `_headroomGrowthCap`'s two-unit margin (UniPoolPairSweep.sol:1762).
const TWO_BPS: U256 = uint!(20000_U256);

/// The memory array read `a[i]`: `Panic(0x32)` past its length.
pub(super) fn at<T: Copy>(a: &[T], i: u64) -> Result<T> {
    usize::try_from(i)
        .ok()
        .and_then(|i| a.get(i))
        .copied()
        .ok_or(Revert::Panic(PANIC_ARRAY_INDEX))
}

/// The checked `uint256` sum of two counts: `Panic(0x11)` past 2^64 (where the source's word would
/// not overflow, a count past 2^64 indexes no memory array the walk can hold).
pub(super) fn add_idx(a: u64, b: u64) -> Result<u64> {
    a.checked_add(b)
        .ok_or(Revert::Panic(PANIC_OVERFLOW))
}

/// The checked `uint256` difference of two counts: `Panic(0x11)` below zero.
pub(super) fn sub_idx(a: u64, b: u64) -> Result<u64> {
    a.checked_sub(b)
        .ok_or(Revert::Panic(PANIC_OVERFLOW))
}

impl Call<'_> {
    /// Fills the better-priced resting walls of the OUT grid at their static `B` (the stale prefix,
    /// then the in-path walls the split plan picks) on the taker's net budget, and prices the rest
    /// on the curve; writes the fills into the state and returns the result the swap commits.
    ///
    /// port of UniPoolPairSweep.sweep (UniPoolPairSweep.sol:175).
    pub(super) fn sweep(
        &mut self,
        is_token0_out: bool,
        net_amount_in: U256,
    ) -> Result<SweepResult> {
        // the crossed exec grid is the taker OUT side (== the maker INPUT side): token0-out fills
        // token0-sellers
        let input_side = Side::of(is_token0_out);
        let mut ctx = Ctx::default();
        let mut p = Pass::default();
        let mut ticks = Vec::new();
        let n_ticks = self.prepare_pass(
            input_side,
            is_token0_out,
            net_amount_in,
            &mut ctx,
            &mut p,
            &mut ticks,
        )?;

        if n_ticks != 0 {
            // whatever the pass leaves unfilled (cap, bracket, budget) stays resting, never a
            // revert
            self.run_fill_loop(&mut ctx, input_side, &ticks, n_ticks, &mut p)?;
        }

        if !p.in_remaining.is_zero() {
            advance_final_residual(&ctx, &mut p)?;
        }

        if ctx.anchored && !p.res.residual_net_in.is_zero() {
            p.res.walk_end = curve::walk_end_spot(&p.curve, is_token0_out)?;
        }
        Ok(p.res)
    }

    /// The context's direction, precisions and fee rate and the pass's budget; false when no order
    /// escrow rests on the side.
    ///
    /// port of UniPoolPairSweep._prepareFillContext (UniPoolPairSweep.sol:293).
    fn prepare_fill_context(
        &self,
        input_side: Side,
        is_token0_out: bool,
        net_amount_in: U256,
        ctx: &mut Ctx,
        p: &mut Pass,
    ) -> bool {
        ctx.is_token0_out = is_token0_out;
        ctx.in_coin = if is_token0_out { 1 } else { 0 };
        ctx.out_coin = if is_token0_out { 0 } else { 1 };
        ctx.precision0 = word(self.s.pair.precision0);
        ctx.precision1 = word(self.s.pair.precision1);
        ctx.lp_swap_fee_pips_resolved = word(self.s.pair.lp_swap_fee_pips);
        p.in_remaining = net_amount_in;
        // zero-order-escrow short-circuit: orderBalance is exactly the makers' escrow on this grid
        !self
            .token(input_side)
            .order_balance
            .is_zero()
    }

    /// Reads the side's delivery budgets (`sweepBudgets`), resolves the lent capacity budget and
    /// the wall-pricing fields; `false` when both delivery budgets are zero.
    ///
    /// port of UniPoolPairSweep._prepareDeliveryBudgets (UniPoolPairSweep.sol:325).
    pub(in crate::evm::protocol::unipool_v3) fn prepare_delivery_budgets(
        &self,
        input_side: Side,
        ctx: &mut Ctx,
        p: &mut Pass,
    ) -> Result<bool> {
        crate::evm::protocol::unipool_v3::gas::count(|work| &mut work.budgets);
        let receivable_room;
        (
            p.dead_budget,
            p.lent_budget,
            p.surplus_budget,
            p.front_budget,
            p.capacity_budget,
            receivable_room,
        ) = self.sweep_budgets(input_side)?;
        if p.dead_budget.is_zero() && p.lent_budget.is_zero() {
            return Ok(false);
        }
        let pair = &self.s.pair;
        p.lend_borrow_bps = word(pair.lend_borrow_bps);
        if !p.lent_budget.is_zero() {
            if p.lend_borrow_bps.is_zero() {
                p.capacity_budget =
                    if self.within_side_cap(input_side)? { U256::MAX } else { U256::ZERO };
            } else if fp::full_mul_div(p.capacity_budget, BPS, p.lend_borrow_bps)? >=
                self.lent_value_charge(input_side, p.lend_borrow_bps)?
            {
                // round DOWN (favour the pool): a lower bound of the exit room, enough to decide
                // the lift
                p.capacity_budget = U256::MAX;
            } else {
                (p.capacity_budget, p.uncounted_budget, p.counted_lent, p.headroom) = self
                    .lent_exit_room(input_side, word(pair.borrow_limit_bps), p.lend_borrow_bps)?;
                p.unbooked_budget = p.surplus_budget;
                p.receivable_room = receivable_room;
                let front = self.token(input_side).fronted_yield;
                // if (front < 0) p.frontCredit = uint256(-front): negated only when negative,
                // inside int128
                if fp::evm::is_neg(front) {
                    p.front_credit = fp::neg(front)?;
                }
            }
        }
        // wall-pricing fields, read past the zero-budget short-circuit
        ctx.maker_fee_lent_pips = word(pair.maker_fee_lent_pips);
        ctx.maker_fee_non_lent_pips = word(pair.maker_fee_non_lent_pips);
        ctx.min_residual =
            if ctx.is_token0_out { pair.min_token_amount0 } else { pair.min_token_amount1 };
        Ok(true)
    }

    /// Prepares the sweep: the execution basis and the stale classifier's spot, the fill context,
    /// and the populated ticks collected from the grid edge into `ticks` (cleared first); returns
    /// `nTicks`, 0 on a short-circuit.
    ///
    /// port of UniPoolPairSweep._preparePass (UniPoolPairSweep.sol:384).
    pub(in crate::evm::protocol::unipool_v3) fn prepare_pass(
        &self,
        input_side: Side,
        is_token0_out: bool,
        net_amount_in: U256,
        ctx: &mut Ctx,
        p: &mut Pass,
        ticks: &mut Vec<i32>,
    ) -> Result<u64> {
        // curve legs price on the band execution basis
        let spot_ok = self.read_basis(is_token0_out, ctx, p)?;
        if !self.prepare_fill_context(input_side, is_token0_out, net_amount_in, ctx, p) {
            return Ok(0);
        }
        // an unclassifiable curve skips the wall pass, walls stay resting AND senior
        if !spot_ok {
            return Ok(0);
        }
        // best-price-first from the grid edge: the stale prefix first, then the in-path region in
        // crossing order
        ctx.grid = self.s.pair.tick_grid;
        Ok(self.collect_crossed_ticks(input_side, !is_token0_out, ctx.grid, ticks))
    }

    /// The pass's one read of the pre-swap curve: the execution basis, the invariant its residual
    /// prices on, the stale classifier's spot, and whether the basis moved off the raw reserves
    /// (`anchored`).
    ///
    /// port of UniPoolPairSweep._readBasis (UniPoolPairSweep.sol:431).
    fn read_basis(&self, is_token0_out: bool, ctx: &mut Ctx, p: &mut Pass) -> Result<bool> {
        let (price_buy, price_sell) = self.preview_band()?;
        let raw = self.curve_state()?;
        let spot_ok;
        (p.curve, p.reserve_d, spot_ok, ctx.spot0) =
            self.sweep_basis(&raw, is_token0_out, price_buy, price_sell)?;
        ctx.anchored = p.curve.reserve0 != raw.reserve0 || p.curve.reserve1 != raw.reserve1;
        Ok(spot_ok)
    }

    /// Fills the stale prefix, then the in-path walls the split plan picks: every one but the
    /// boundary at the unbounded flow, the boundary against the true remaining flow, and the plan's
    /// positioning input back into the curve residual (priced on the plan's own `get_y` when the
    /// whole book filled).
    ///
    /// port of UniPoolPairSweep._runFillLoop (UniPoolPairSweep.sol:463).
    fn run_fill_loop(
        &mut self,
        ctx: &mut Ctx,
        input_side: Side,
        ticks: &[i32],
        n_ticks: u64,
        p: &mut Pass,
    ) -> Result<()> {
        crate::evm::protocol::unipool_v3::gas::collected(n_ticks);
        // STALE prefix (B at-or-past spot0 against the direction, inclusive): stale fills never
        // touch p.curve
        let mut k = 0;
        let mut b = U256::ZERO;
        while k < n_ticks {
            if p.in_remaining.is_zero() {
                return Ok(()); // budget spent: the remaining collected walls stay resting
            }
            b = tickmath::price_at_tick(at(ticks, k)?, ctx.grid)?;
            if !is_stale(ctx, b) {
                break;
            }
            // the budgets snapshot the ledger before the first fill writes it
            if k == 0 && !self.prepare_delivery_budgets(input_side, ctx, p)? {
                return Ok(());
            }
            self.fill_tick(ctx, input_side, at(ticks, k)?, b, p)?;
            k = add_idx(k, 1)?;
        }
        if k == n_ticks || p.in_remaining.is_zero() {
            return Ok(());
        }

        // IN-PATH: `kStar` ticks fill; `posInput` positions the spot at the boundary tick's B
        if !self.plan_cleared(ctx, input_side, b, k, p)? {
            return Ok(());
        }
        // planSplit is a public library function: ctx and p reach it as ABI copies
        let (k_star, pos_input, y_final, net_final) =
            self.plan_split(*ctx, input_side, ticks, k, n_ticks, *p)?;
        if k_star == 0 {
            return Ok(());
        }
        let true_budget = p.in_remaining;
        // flow sentinel: pre-boundary fills reproduce the projection's UNBOUNDED_FLOW exactly
        p.in_remaining = UNBOUNDED_FLOW;
        let mut j = 0;
        while add_idx(j, 1)? < k_star {
            let tick = at(ticks, add_idx(k, j)?)?;
            self.fill_tick(ctx, input_side, tick, tickmath::price_at_tick(tick, ctx.grid)?, p)?;
            j = add_idx(j, 1)?;
        }
        // the boundary tick nets against the TRUE remaining flow: budget − prior walls −
        // positioning input
        p.in_remaining =
            fp::sub(fp::sub(true_budget, fp::sub(UNBOUNDED_FLOW, p.in_remaining)?)?, pos_input)?;
        let tick = at(ticks, sub_idx(add_idx(k, k_star)?, 1)?)?;
        self.fill_tick(ctx, input_side, tick, tickmath::price_at_tick(tick, ctx.grid)?, p)?;
        // the positioning input joins the final residual
        p.in_remaining = fp::add(p.in_remaining, pos_input)?;
        // the plan solved this very residual's get_y on p.reserveD: the leg prices on that solve
        if !y_final.is_zero() && p.in_remaining == net_final {
            apply_curve_segment_at_y(ctx, p, net_final, y_final)?;
        }
        Ok(())
    }

    /// The split plan's two early exits, each skipping the plan outright
    /// (`UniPoolPairSweepPlan.planSplit`): `false` when the plan would fill no in-path wall;
    /// `ctx`'s wall-pricing fields and `p`'s delivery budgets filled in place when no stale wall
    /// filled.
    ///
    /// port of UniPoolPairSweep._planCleared (UniPoolPairSweep.sol:547).
    fn plan_cleared(
        &self,
        ctx: &mut Ctx,
        input_side: Side,
        start_price: U256,
        start: u64,
        p: &mut Pass,
    ) -> Result<bool> {
        // a budget whose curve end stops short of the first in-path B reaches no candidate
        if stops_short(ctx, p, start_price)? {
            return Ok(false);
        }
        // the projection reads the delivery budgets: a stale fill has read them, so an empty prefix
        // reads them here
        Ok(start != 0 || self.prepare_delivery_budgets(input_side, ctx, p)?)
    }

    /// Every decision one sub-bucket fill makes, writing nothing to the state: the versioned bucket
    /// read, the resting, the wall fill under the delivery caps, the consumption. `(f, hasPot)`,
    /// `o` filled in place.
    ///
    /// port of UniPoolPairSweep._priceSubBucket (UniPoolPairSweep.sol:663).
    #[expect(clippy::too_many_arguments, reason = "the source's parameters")]
    pub(in crate::evm::protocol::unipool_v3) fn price_sub_bucket(
        &self,
        ctx: &Ctx,
        input_side: Side,
        tick: i32,
        b: U256,
        p: &Pass,
        is_lent: bool,
        o: &mut OrderFill,
    ) -> Result<(SubBucketFill, bool)> {
        let mut f = SubBucketFill::default();
        let mut has_pot = false;
        let sub = self
            .s
            .exec(input_side)
            .sub(tick, is_lent);
        let tag = sub.tag;
        // an untagged or drained sub-bucket holds no norm at this version: empty without reading it
        if tag & SLOT_OPEN == 0 {
            f.empty = true;
            return Ok((f, has_pot));
        }
        has_pot = tag & SLOT_POT != 0;
        f.fresh = tag & SLOT_FRESH != 0;
        let bucket = &sub.bucket;
        f.factor = self.read_resting(bucket, input_side, is_lent, has_pot, f.fresh, o)?;
        if o.combined.is_zero() {
            f.empty = true;
            return Ok((f, has_pot));
        }

        {
            let w = wall_fill(ctx, bucket, b, o, p, is_lent, f.factor)?;
            if w.filled_input.is_zero() {
                // a resting worth under one raw IN unit at B prices every output at zero: valueless
                // to the sweep
                f.empty =
                    out_to_in(ctx.is_token0_out, o.combined, b, ctx.precision0, ctx.precision1)?
                        .is_zero();
                return Ok((f, has_pot));
            }
            o.filled_input = w.filled_input;
            o.maker_output = w.maker_output;
            f.flow_used = w.flow_used;
        }

        // post-fill factor + factor-derived share consumption, BEFORE any storage write
        (f.new_factor, f.fully_consumed) = compute_leg_consumption(bucket, o, is_lent, f.factor)?;
        // a LENT sub-bucket consumed whole leaves no member resting: its whole custody mirror
        // leaves with the fill
        if is_lent && f.fully_consumed {
            o.custody_debit = bucket.custody();
        }
        // SUB-QUANTUM GUARD: a LENT dust fill consuming no whole supply share is skipped, the wall
        // stays resting
        if is_lent && o.shares_consumed.is_zero() {
            return Ok((f, has_pot));
        }

        // maker fee (nominal rate): resolved here so the flip leg is handed `makerOutput +
        // makerFee`
        o.maker_fee = maker_fee(ctx, o.maker_output, is_lent)?;
        f.filled = true;
        Ok((f, has_pot))
    }

    /// Nets the remaining flow against the wall at `tick`: the non-lent sub-bucket, then the lent
    /// one, on the same flow and their own delivery budgets; the tick leaves the bitmap once
    /// neither rests.
    ///
    /// port of UniPoolPairSweep._fillTick (UniPoolPairSweep.sol:983).
    fn fill_tick(
        &mut self,
        ctx: &Ctx,
        input_side: Side,
        tick: i32,
        b: U256,
        p: &mut Pass,
    ) -> Result<()> {
        crate::evm::protocol::unipool_v3::gas::count(|work| &mut work.order_ticks);
        let resting_dead = self.fill_sub_bucket(ctx, input_side, tick, b, p, false)?;
        let resting_lent = self.fill_sub_bucket(ctx, input_side, tick, b, p, true)?;
        // un-set the shared bitmap bit only once BOTH sub-buckets are empty
        if !resting_dead && !resting_lent {
            self.s
                .exec_mut(input_side)
                .set_populated(tick, false);
        }
        Ok(())
    }

    /// Fills one sub-bucket of the wall at `tick` under the pass's budgets and flow: the flip of
    /// its pot's tranche, the ledger legs, then the slot (closed and its version bumped, drained in
    /// place, or booked partially and rescaled under the floor); returns whether the sub-bucket
    /// still rests at its current version.
    ///
    /// port of UniPoolPairSweep._fillSubBucket (UniPoolPairSweep.sol:1012). Its output side is
    /// `input_side.other()`, the source's `ctx.isToken0Out ? s.token1 : s.token0` on its two
    /// callers' paths (`input_side` is `isToken0Out ? s.token0 : s.token1` on both).
    fn fill_sub_bucket(
        &mut self,
        ctx: &Ctx,
        input_side: Side,
        tick: i32,
        b: U256,
        p: &mut Pass,
        is_lent: bool,
    ) -> Result<bool> {
        let mut o = OrderFill::default();
        let (f, has_pot) = self.price_sub_bucket(ctx, input_side, tick, b, p, is_lent, &mut o)?;
        if f.empty {
            // a valueless sub-bucket keeps no bitmap bit, pot or not
            return Ok(false);
        }
        let pre = self
            .s
            .exec(input_side)
            .sub(tick, is_lent)
            .bucket;
        // a FRESH slot has no member
        if !f.filled {
            return Ok((!f.fresh && pre.count != 0) || (has_pot && !pre.pot_norm.is_zero()));
        }

        // the flip cell's pot re-routes its tranche of the reserved output to the opposite grid at
        // the same tick, BEFORE the claim-pot accrual, on the PRE-fill norms
        o.kept_proceeds = fp::add(o.maker_output, o.maker_fee)?;
        if has_pot && !pre.pot_norm.is_zero() {
            (o.flipped_proceeds, o.kept_proceeds) =
                self.flip_on_fill(&pre, ctx.is_token0_out, tick, o.kept_proceeds, f.fresh)?;
        }

        // the storage legs on THIS sub-bucket: custody debit, share release, budget decrements
        self.fill_order_legs(ctx, input_side, &mut o, p, tick, is_lent)?;

        let mut resting = false;
        let mut retired = self
            .s
            .exec(input_side)
            .sub(tick, is_lent)
            .bucket;
        if f.fully_consumed &&
            (is_lent || o.flipped_proceeds.is_zero() || (!f.fresh && retired.count != 0))
        {
            // a whole consume closes the slot and opens the next version
            self.s
                .exec_mut(input_side)
                .bump(tick, is_lent)?;
            let (input, output) = self.s.tokens_mut(input_side);
            slot::close(input, output, &retired, o.kept_proceeds, o.custody_debit, is_lent)?;
        } else if f.fully_consumed {
            // a memberless non-lent slot whose fill flipped a tranche drains in place; drained
            // FRESH it keeps the bit
            let tag = if f.fresh { SLOT_DRAINED | SLOT_FRESH } else { SLOT_DRAINED };
            let (input, output) = self.s.tokens_mut(input_side);
            slot::drain(input, output, &mut retired, o.kept_proceeds, o.custody_debit, f.fresh)?;
            let sub = self
                .s
                .exec_mut(input_side)
                .sub_mut(tick, is_lent);
            (sub.tag, sub.bucket) = (tag, retired);
        } else {
            let sub = self
                .s
                .exec_mut(input_side)
                .sub_mut(tick, is_lent);
            let bucket = &mut sub.bucket;
            if f.fresh {
                // a FRESH pot keeps no proceeds: the fill writes the custody, factor and scale its
                // tag carried
                bucket.write_fresh_custody(o.custody_debit)?;
                (bucket.remaining_factor, bucket.scale) = (fp::to_uint128(f.new_factor)?, 0);
                sub.tag = SLOT_OPEN | SLOT_POT;
            } else {
                bucket.book_fill(o.kept_proceeds, o.custody_debit, is_lent)?;
                bucket.remaining_factor = fp::to_uint128(f.new_factor)?;
            }
            resting = true; // a partial fill leaves the bucket populated
            if f.new_factor < RESCALE_FLOOR {
                rescale_bucket(bucket, is_lent)?;
            }
        }

        // taker: receives filledInput (OUT token), pays flowUsed (IN token)
        p.res.taker_out = fp::add(p.res.taker_out, o.filled_input)?;
        p.in_remaining = fp::sub(p.in_remaining, f.flow_used)?;
        p.res.maker_fee_reserved = fp::add(p.res.maker_fee_reserved, o.maker_fee)?;
        Ok(resting)
    }

    /// One fill's ledger legs: the budget consumption and custody debits (with the growth's front
    /// booking), the lent leg's share release, and the reserved output claim on the OUTPUT side.
    ///
    /// port of UniPoolPairSweep._fillOrderLegs (UniPoolPairSweep.sol:1273).
    fn fill_order_legs(
        &mut self,
        ctx: &Ctx,
        input_side: Side,
        o: &mut OrderFill,
        p: &mut Pass,
        tick: i32,
        is_lent: bool,
    ) -> Result<()> {
        crate::evm::protocol::unipool_v3::gas::claiming(self.s, ctx.is_token0_out, o);
        crate::evm::protocol::unipool_v3::gas::lent_leg(is_lent, o);
        if o.filled_input.is_zero() && o.maker_output.is_zero() {
            return Ok(());
        }
        {
            // CUSTODY: debit orderBalance by the consumed principal; the delivered growth is funded
            // by the surplus first, then fronted into frontedYield
            let bucket = self
                .s
                .exec(input_side)
                .sub(tick, is_lent)
                .bucket;
            let (custody_debit, yield_principal_filled, growth_booked, growth_paid) =
                consume_fill_budgets(&bucket, o, p, is_lent)?;
            let booked = self.apply_fill_custody(
                input_side,
                growth_paid,
                growth_booked,
                custody_debit,
                yield_principal_filled,
            )?;
            p.front_booked = fp::add(p.front_booked, booked)?;
            o.custody_debit = custody_debit;
        }
        if is_lent {
            // SHARES: release the factor-derived consumption
            self.burn_supply_shares(input_side, o.shares_consumed);
            let bucket = &mut self
                .s
                .exec_mut(input_side)
                .sub_mut(tick, true)
                .bucket;
            bucket.resting_shares = fp::sub(bucket.resting_shares, o.shares_consumed)?;
        }
        // RESERVE the maker output + fee on the OUTPUT side
        let output_side = self
            .s
            .token_mut(Side::of(!ctx.is_token0_out));
        output_side.fill_claims_owed = fp::add(output_side.fill_claims_owed, o.kept_proceeds)?;
        Ok(())
    }

    /// One sub-bucket's resting on its own leg (lent: shares valued at the supply index; non-lent:
    /// dead principal) into `o`; returns its factor (zero, unread, when the leg holds no norm).
    ///
    /// port of UniPoolPairSweep._readResting (UniPoolPairSweep.sol:1322).
    fn read_resting(
        &self,
        bucket: &ExecBucket,
        input_side: Side,
        is_lent: bool,
        has_pot: bool,
        fresh: bool,
        o: &mut OrderFill,
    ) -> Result<U256> {
        // a FRESH slot's plain norm is zero and its factor RAY, by its tag
        let norm = if fresh { bucket.pot_norm } else { bucket.live_norm(is_lent, has_pot)? };
        if norm.is_zero() {
            return Ok(U256::ZERO);
        }
        let factor = if fresh { RAY } else { bucket.remaining_factor };
        if is_lent {
            o.yield_shares = execmath::bucket_resting(norm, factor)?;
            o.yield_value =
                supplyindex::to_underlying(o.yield_shares, self.token(input_side).supply_index)?;
            o.combined = o.yield_value;
        } else {
            o.fixed_resting = execmath::bucket_resting(norm, factor)?;
            o.combined = o.fixed_resting;
        }
        Ok(factor)
    }

    /// Burns `shares` off the side's total supply shares, saturating at zero.
    ///
    /// port of UniPoolPairState._burnSupplyShares (UniPoolPairState.sol:106).
    fn burn_supply_shares(&mut self, side: Side, shares: U256) {
        let t = self.s.token_mut(side);
        // uint160(uint256(token.totalSupplyShares).zeroFloorSub(shares)): never above the uint160
        // it came from
        t.total_supply_shares = fp::zero_floor_sub(t.total_supply_shares, shares) & MAX_UINT160;
    }

    /// Collects the populated ticks of the side's grid, best price first (ascending from `minTick`
    /// when `rising`, descending from `maxTick` otherwise), at most `maxFillTicks`; their count.
    ///
    /// port of UniPoolPairSweep._collectCrossedTicks (UniPoolPairSweep.sol:1583), whose bitmap
    /// searches visit them in this order.
    fn collect_crossed_ticks(
        &self,
        side: Side,
        rising: bool,
        grid: TickGrid,
        ticks: &mut Vec<i32>,
    ) -> u64 {
        crate::evm::protocol::unipool_v3::gas::walk(self.s.pair.max_fill_ticks);
        let populated = self
            .s
            .exec(side)
            .ticks
            .iter()
            .filter(|t| t.populated && (grid.min_tick..=grid.max_tick).contains(&t.tick))
            .map(|t| t.tick);
        let max_fill_ticks = usize::from(self.s.pair.max_fill_ticks);
        if rising {
            ticks.extend(populated.take(max_fill_ticks));
        } else {
            ticks.extend(populated.rev().take(max_fill_ticks));
        }
        ticks.len() as u64
    }

    /// The principal room the side cap leaves lent exits, the lent principal past the lend budget,
    /// the lent total the cap counts and the cap less the gross debt; zero room and headroom past
    /// the cap. `(capacity, uncounted, counted, headroom)`.
    ///
    /// port of UniPoolPairSweep._lentExitRoom (UniPoolPairSweep.sol:1657).
    fn lent_exit_room(
        &self,
        input_side: Side,
        borrow_limit_bps: U256,
        lend_borrow_bps: U256,
    ) -> Result<(U256, U256, U256, U256)> {
        let t = self.token(input_side);
        let reserve = t.pricing_reserve;
        let lent = fp::add(fp::add(t.lent_order_total, t.lent_collat_total)?, t.supply_balance)?;
        let counted = availability::calc_counted_lent(reserve, word(t.lend_factor_bps), lent)?;
        let gross = fp::add(t.total_borrowed, self.pos_front(input_side))?;
        // round DOWN, as _calcSideCap floors both buckets for the exit gate
        let cap = fp::add(
            availability::calc_max_borrowable(reserve, borrow_limit_bps)?,
            fp::full_mul_div(counted, lend_borrow_bps, BPS)?,
        )?;
        if gross > cap {
            return Ok((U256::ZERO, U256::ZERO, counted, U256::ZERO));
        }
        let headroom = fp::sub(cap, gross)?;
        let capacity = exit_room(counted, headroom, lend_borrow_bps)?;
        let uncounted = fp::sub(lent, counted)?;
        Ok((capacity, uncounted, counted, headroom))
    }

    /// An upper bound on what one pass's lent fills charge the principal-unit capacity budget.
    ///
    /// port of UniPoolPairSweep._lentValueCharge (UniPoolPairSweep.sol:1678).
    fn lent_value_charge(&self, input_side: Side, lend_borrow_bps: U256) -> Result<U256> {
        let t = self.token(input_side);
        let lent_shares = fp::zero_floor_sub(t.total_supply_shares, t.reserve_shares);
        // lentOrderTotal + lentShares.fullMulDivUp(supplyIndex, RAY).fullMulDivUp(BPS,
        // lendBorrowBps) + uint16.max
        let value = fp::full_mul_div_up(
            fp::full_mul_div_up(lent_shares, t.supply_index, RAY)?,
            BPS,
            lend_borrow_bps,
        )?;
        fp::add(fp::add(t.lent_order_total, value)?, UINT16_MAX)
    }
}

/// Whether a wall at `b` sits at or past the pass spot against the sweep direction (inclusive).
///
/// port of UniPoolPairSweep._isStale (UniPoolPairSweep.sol:451).
fn is_stale(ctx: &Ctx, b: U256) -> bool {
    if ctx.is_token0_out {
        b >= ctx.spot0
    } else {
        b <= ctx.spot0
    }
}

/// `_applyCurveSegment` on the `get_y` the plan solved for this leg on `p.reserveD`.
///
/// port of UniPoolPairSweep._applyCurveSegmentAtY (UniPoolPairSweep.sol:516).
fn apply_curve_segment_at_y(ctx: &Ctx, p: &mut Pass, net: U256, y: U256) -> Result<()> {
    let (out_amt, ok) = curve::try_dy_at_y(&p.curve, ctx.in_coin, ctx.out_coin, net, y)?; // DOWN
    if !ok {
        return Err(Revert::UniPoolPairInsufficientSwapLiquidity);
    }
    advance_curve(ctx, p, net, out_amt)
}

/// Whether the whole remaining budget, spent on the planning curve alone, ends short of `b` by more
/// than `b`'s margin; a priced end inside the bracket by the margin is recorded on `ctx` as a
/// certificate.
///
/// port of UniPoolPairSweep._stopsShort (UniPoolPairSweep.sol:569).
fn stops_short(ctx: &mut Ctx, p: &Pass, b: U256) -> Result<bool> {
    let (short, x0, x1, p_end) = stops_short_end(ctx, &p.curve, p.in_remaining, b)?;
    if short || p_end.is_zero() {
        return Ok(short);
    }
    // a solved point of the planning curve inside the bracket by the margin bounds that end's price
    let c = &p.curve;
    let floor = curve::bracket_floor(c.gamma, c.d)?;
    if ctx.in_coin == 1 {
        let lo = fp::max(fp::div(c.d, BRACKET_LO_DIV)?, floor);
        if x0 >= fp::add(lo, fp::div(lo, CERT_MARGIN_DIV)?)? {
            ctx.cert_above = p_end;
        }
    } else {
        let hi = fp::mul(c.d, BRACKET_HI_MUL)?;
        // x0 <= hi - hi / CERT_MARGIN_DIV && x1 >= floor + floor / CERT_MARGIN_DIV, short-circuit
        if x0 <= fp::sub(hi, fp::div(hi, CERT_MARGIN_DIV)?)? &&
            x1 >= fp::add(floor, fp::div(floor, CERT_MARGIN_DIV)?)?
        {
            ctx.cert_below = p_end;
        }
    }
    Ok(short)
}

/// The stop-short verdict for a budget other than the pass's (the remainder past fully-funded
/// candidates): whether `budget` leaves the curve short of `b`.
///
/// port of UniPoolPairSweep._stopsShortAt (UniPoolPairSweep.sol:593).
pub(super) fn stops_short_at(ctx: &Ctx, c: &curve::State, budget: U256, b: U256) -> Result<bool> {
    Ok(stops_short_end(ctx, c, budget, b)?.0)
}

/// [`stops_short_at`]'s verdict with the end balances and end spot it computed. `(short, x0, x1,
/// pEnd)`.
///
/// port of UniPoolPairSweep._stopsShortEnd (UniPoolPairSweep.sol:610).
fn stops_short_end(
    ctx: &Ctx,
    c: &curve::State,
    budget: U256,
    b: U256,
) -> Result<(bool, U256, U256, U256)> {
    const UNPRICED: (bool, U256, U256, U256) = (false, U256::ZERO, U256::ZERO, U256::ZERO);
    let x_in;
    {
        // one raw unit past the budget absorbs the positioning's floor back to raw units
        let reserve = if ctx.in_coin == 0 { c.reserve0 } else { c.reserve1 };
        let raw_in = fp::add(fp::add(reserve, budget)?, U256::ONE)?;
        if ctx.in_coin == 0 {
            x_in = fp::mul(raw_in, c.precision0)?;
        } else {
            // the bracket ceiling is checked before the scale-up
            if fp::mul(raw_in, c.precision1)? >
                fp::full_mul_div(fp::mul(c.d, BRACKET_HI_MUL)?, WAD, c.price_scale)?
            {
                return Ok(UNPRICED);
            }
            x_in = fp::full_mul_div_up(fp::mul(raw_in, c.precision1)?, c.price_scale, WAD)?;
        }
    }
    // outside the bracket's caps, or where get_y refuses the end state, the solve decides
    if x_in < fp::div(c.d, BRACKET_LO_DIV)? || x_in > fp::mul(c.d, BRACKET_HI_MUL)? {
        return Ok(UNPRICED);
    }
    let (x_out, in_domain) = curve::try_get_y_analytic(c.ann, c.gamma, x_in, c.d)?;
    if !in_domain {
        return Ok(UNPRICED);
    }
    let (x0, x1) = if ctx.in_coin == 0 { (x_in, x_out) } else { (x_out, x_in) };
    let p_end = curve::get_p(c.ann, c.gamma, x0, x1, c.d)?;
    let target = target_pwad(b, c.price_scale)?;
    // the positioning lands at or past the exact root in the travel direction: the margin absorbs
    // solver dust
    let short = if ctx.in_coin == 0 {
        p_end < target && fp::sub(target, p_end)? > fp::div(target, STOP_SHORT_MARGIN_DIV)?
    } else {
        p_end > target && fp::sub(p_end, target)? > fp::div(target, STOP_SHORT_MARGIN_DIV)?
    };
    Ok((short, x0, x1, p_end))
}

/// Prices the taker's entire remaining net budget on the curve as one `_getDy`, the final residual.
///
/// port of UniPoolPairSweep._advanceFinalResidual (UniPoolPairSweep.sol:733).
fn advance_final_residual(ctx: &Ctx, p: &mut Pass) -> Result<()> {
    let net = p.in_remaining;
    apply_curve_segment(ctx, p, net)
}

/// Prices `net` on the moving curve (on `p.reserveD` when it holds the current reserves' solve,
/// else a fresh one) and advances it; `UniPoolPairInsufficientSwapLiquidity` where the curve
/// refuses.
///
/// port of UniPoolPairSweep._applyCurveSegment (UniPoolPairSweep.sol:744).
fn apply_curve_segment(ctx: &Ctx, p: &mut Pass, net: U256) -> Result<()> {
    if net.is_zero() {
        return Ok(());
    }
    let (out_amt, ok) = if p.reserve_d.is_zero() {
        curve::try_get_dy(&p.curve, ctx.in_coin, ctx.out_coin, net)?
    } else {
        curve::try_get_dy_on(&p.curve, ctx.in_coin, ctx.out_coin, net, p.reserve_d)? // DOWN
    };
    if !ok {
        return Err(Revert::UniPoolPairInsufficientSwapLiquidity);
    }
    advance_curve(ctx, p, net, out_amt)
}

/// Moves the memory curve and the residual accumulators by one priced leg.
///
/// port of UniPoolPairSweep._advanceCurve (UniPoolPairSweep.sol:763).
fn advance_curve(ctx: &Ctx, p: &mut Pass, net: U256, out_amt: U256) -> Result<()> {
    if ctx.in_coin == 0 {
        p.curve.reserve0 = fp::add(p.curve.reserve0, net)?;
        p.curve.reserve1 = if p.curve.reserve1 > out_amt {
            fp::sub(p.curve.reserve1, out_amt)?
        } else {
            U256::ZERO
        };
    } else {
        p.curve.reserve1 = fp::add(p.curve.reserve1, net)?;
        p.curve.reserve0 = if p.curve.reserve0 > out_amt {
            fp::sub(p.curve.reserve0, out_amt)?
        } else {
            U256::ZERO
        };
    }
    // the reserves moved: the solve no longer describes them
    p.reserve_d = U256::ZERO;

    p.in_remaining = fp::sub(p.in_remaining, net)?;
    p.res.residual_net_in = fp::add(p.res.residual_net_in, net)?;
    p.res.residual_out = fp::add(p.res.residual_out, out_amt)?;
    p.res.taker_out = fp::add(p.res.taker_out, out_amt)?;
    Ok(())
}

/// The pure wall-fill model: nets a taker's remaining net flow against one wall at `b` under the
/// delivery-budget cap; all zero when nothing fills.
///
/// port of UniPoolPairSweep._computeWallFill (UniPoolPairSweep.sol:828).
fn compute_wall_fill(
    ctx: &Ctx,
    b: U256,
    in_remaining: U256,
    delivery_cap: U256,
    order_resting: U256,
    factor_keep: U256,
) -> Result<WallFill> {
    let mut w = WallFill::default();
    // wall-cap: value beyond the deliverable OR the capacity headroom stays resting as a partial
    // fill
    let wall_cap = fp::min(order_resting, delivery_cap);
    // CAP-FIRST: price the BOUNDED wall cap, never the flow; round UP: the taker pays at least the
    // cap's value
    let cap_cost = out_to_in_ceil(ctx.is_token0_out, wall_cap, b, ctx.precision0, ctx.precision1)?;
    let mut taker_limited = in_remaining < cap_cost;
    w.filled_input = if taker_limited {
        in_to_out(ctx.is_token0_out, in_remaining, b, ctx.precision0, ctx.precision1)?
    } else {
        wall_cap
    };
    // MIN-RESIDUAL clamp (LAST, after every cap): a residual of exactly minKeep, or the whole
    // bucket
    {
        let min_keep = fp::max(ctx.min_residual, factor_keep);
        let residual = fp::sub(order_resting, w.filled_input)?;
        if !residual.is_zero() && residual < min_keep {
            w.filled_input = if order_resting > min_keep {
                fp::sub(order_resting, min_keep)?
            } else {
                U256::ZERO
            };
            taker_limited = false;
        }
    }
    if w.filled_input.is_zero() {
        return Ok(w);
    }
    // round DOWN: the maker is credited the floor of what it sold at B
    w.maker_output =
        out_to_in(ctx.is_token0_out, w.filled_input, b, ctx.precision0, ctx.precision1)?;
    // zero-proceeds guard: a fill worth under one raw IN unit is not a fill
    if w.maker_output.is_zero() {
        w.filled_input = U256::ZERO;
        return Ok(w);
    }
    // round UP: a taker-limited fill spends the whole budget, a wall-limited one the ceiling of its
    // value
    w.flow_used = if taker_limited {
        in_remaining
    } else if w.filled_input == wall_cap {
        cap_cost
    } else {
        out_to_in_ceil(ctx.is_token0_out, w.filled_input, b, ctx.precision0, ctx.precision1)?
    };
    Ok(w)
}

/// One sub-bucket's priced wall: its leg's delivery cap (the dead budget, or [`lent_delivery_cap`])
/// and its factor-domain residual floor through [`compute_wall_fill`].
///
/// port of UniPoolPairSweep._wallFill (UniPoolPairSweep.sol:898).
fn wall_fill(
    ctx: &Ctx,
    bucket: &ExecBucket,
    b: U256,
    o: &OrderFill,
    p: &Pass,
    is_lent: bool,
    factor: U256,
) -> Result<WallFill> {
    // the arguments left to right: the delivery cap, then the residual keep
    let delivery_cap =
        if is_lent { lent_delivery_cap(bucket, o, p, factor)? } else { p.dead_budget };
    let factor_keep = execmath::residual_keep(MIN_ENTRY_FACTOR, factor, o.combined)?;
    compute_wall_fill(ctx, b, p.in_remaining, delivery_cap, o.combined, factor_keep)
}

/// The growth-funding cap on a lent wall's fill: the largest resting value whose delivered yield
/// growth still fits `fundable` (`surplusBudget + frontBudget`).
///
/// port of UniPoolPairSweep._growthFundedCap (UniPoolPairSweep.sol:925).
fn growth_funded_cap(order_resting: U256, resting_growth: U256, fundable: U256) -> Result<U256> {
    // a fill's growth never exceeds the bucket's whole resting growth: funding at or above it
    // cannot bind
    if resting_growth.is_zero() || fundable >= resting_growth {
        return Ok(U256::MAX);
    }
    // round DOWN
    fp::full_mul_div(fundable, order_resting, resting_growth)
}

/// One fill's maker fee: the class share of the mid-rate LP fee on `maker_output`, floored twice.
///
/// port of UniPoolPairSweep._makerFee (UniPoolPairSweep.sol:950).
fn maker_fee(ctx: &Ctx, maker_output: U256, is_lent: bool) -> Result<U256> {
    let share_pips = if is_lent { ctx.maker_fee_lent_pips } else { ctx.maker_fee_non_lent_pips };
    if share_pips.is_zero() || ctx.lp_swap_fee_pips_resolved.is_zero() || maker_output.is_zero() {
        return Ok(U256::ZERO);
    }
    // round DOWN twice (favour the LP reserve)
    fp::full_mul_div(
        fp::full_mul_div(maker_output, ctx.lp_swap_fee_pips_resolved, PIPS)?,
        share_pips,
        PIPS,
    )
}

/// The lent sub-bucket's delivery cap: the lent deliverable plus the front, clamped by the capacity
/// headroom (unless the budget is lifted) and by the growth funding.
///
/// port of UniPoolPairSweep._lentDeliveryCap (UniPoolPairSweep.sol:1123).
fn lent_delivery_cap(bucket: &ExecBucket, o: &OrderFill, p: &Pass, factor: U256) -> Result<U256> {
    let resting_principal = execmath::bucket_resting(bucket.order_yield_principal_norm, factor)?;
    // the SAME principal basis _consumeFillBudgets splits the fill on
    let resting_growth = fp::zero_floor_sub(o.yield_value, resting_principal);
    let mut cap = fp::add(p.lent_budget, p.front_budget)?;
    let budget = p.capacity_budget;
    if budget != U256::MAX {
        // a growing wall's value tops its principal: its whole consume charges the custody past the
        // principal
        let capacity_cap = if resting_growth.is_zero() {
            growth_free_capacity_cap(bucket, o.yield_value, fp::add(budget, p.uncounted_budget)?)?
        } else {
            lent_capacity_cap(
                o,
                p,
                resting_growth,
                fp::zero_floor_sub(bucket.custody(), resting_principal),
            )?
        };
        cap = fp::min(cap, capacity_cap);
    }
    if !resting_growth.is_zero() {
        cap = fp::min(
            cap,
            growth_funded_cap(
                o.combined,
                resting_growth,
                fp::add(p.surplus_budget, p.front_budget)?,
            )?,
        );
    }
    Ok(cap)
}

/// The largest counted principal whose exit the side cap admits, at the lend-borrow fraction.
///
/// port of UniPoolPairSweep._exitRoom (UniPoolPairSweep.sol:1152).
fn exit_room(counted: U256, headroom: U256, lend_borrow_bps: U256) -> Result<U256> {
    let lent_term = fp::full_mul_div(counted, lend_borrow_bps, BPS)?;
    if headroom >= lent_term {
        return Ok(counted);
    }
    // round UP (favour the pool)
    fp::sub(counted, fp::full_mul_div_up(fp::sub(lent_term, headroom)?, BPS, lend_borrow_bps)?)
}

/// The token headroom the side cap leaves once `counted` lent principal is out.
///
/// port of UniPoolPairSweep._headroomAfter (UniPoolPairSweep.sol:1163).
fn headroom_after(p: &Pass, counted: U256) -> Result<U256> {
    let lent = p.counted_lent;
    let lend_borrow_bps = p.lend_borrow_bps;
    // round DOWN, as the side cap floors its lent term
    Ok(fp::zero_floor_sub(
        fp::add(
            p.headroom,
            fp::full_mul_div(fp::zero_floor_sub(lent, counted), lend_borrow_bps, BPS)?,
        )?,
        fp::full_mul_div(lent, lend_borrow_bps, BPS)?,
    ))
}

/// `UniPoolPairClaim._bookInterestLeg` on the pass's projected ledger: books a fill's delivered
/// growth (the front credit first, then the positive front within the receivable room and
/// `headroom`), the pass's rooms consumed in place. `(booked, posRise)`.
///
/// port of UniPoolPairSweep._bookedGrowth (UniPoolPairSweep.sol:1178).
fn booked_growth(p: &mut Pass, growth: U256, headroom: U256) -> Result<(U256, U256)> {
    let absorbed = fp::min(growth, p.front_credit);
    p.front_credit = fp::sub(p.front_credit, absorbed)?;
    let pos_rise = fp::min(fp::sub(growth, absorbed)?, fp::min(p.receivable_room, headroom));
    p.receivable_room = fp::sub(p.receivable_room, pos_rise)?;
    let booked = fp::add(absorbed, pos_rise)?;
    p.unbooked_budget = fp::zero_floor_sub(p.unbooked_budget, fp::sub(growth, pos_rise)?);
    Ok((booked, pos_rise))
}

/// One fill's pass-budget consumption: the yield leg's principal and growth, the surplus and the
/// front funding the growth, the fill's own delivery sub-budget, and on a bound lent pass the
/// capacity charge and the front booking it leaves room for. It reads the bucket's norms only.
/// `(custodyDebit, yieldPrincipalFilled, growthBooked, growthPaid)`.
///
/// port of UniPoolPairSweep._consumeFillBudgets (UniPoolPairSweep.sol:1205).
pub(super) fn consume_fill_budgets(
    bucket: &ExecBucket,
    o: &OrderFill,
    p: &mut Pass,
    is_lent: bool,
) -> Result<(U256, U256, U256, U256)> {
    // the yield leg's consumed PRINCIPAL from the norm sibling, capped at the delivered value
    let mut yield_principal_filled = if o.yield_value.is_zero() {
        U256::ZERO
    } else {
        fp::min(
            fp::full_mul_div(
                execmath::bucket_resting(
                    bucket.order_yield_principal_norm,
                    bucket.remaining_factor,
                )?,
                o.yield_filled,
                o.yield_value,
            )?,
            o.yield_filled,
        )
    };
    let growth_paid = fp::sub(o.yield_filled, yield_principal_filled)?;
    let mut growth_booked = growth_paid;
    let unfunded = fp::zero_floor_sub(growth_paid, p.surplus_budget); // growth the realized surplus
                                                                      // cannot fund
    p.surplus_budget = fp::zero_floor_sub(p.surplus_budget, growth_paid);
    let fronted = fp::min(unfunded, p.front_budget); // collective advance, budget-bounded
    p.front_budget = fp::sub(p.front_budget, fronted)?;
    // the physical (non-fronted) delivery from the fill's OWN sub-budget
    let physical_draw = fp::zero_floor_sub(o.filled_input, fronted);
    if is_lent {
        p.lent_budget = fp::zero_floor_sub(p.lent_budget, physical_draw);
    } else {
        p.dead_budget = fp::zero_floor_sub(p.dead_budget, physical_draw);
    }
    // a LENT sub-bucket consumed whole sheds its whole custody mirror
    yield_principal_filled = fp::max(yield_principal_filled, o.custody_debit);
    // two-bucket capacity charge, as a hand cancel meets the exit capacity gate
    if is_lent && p.capacity_budget != U256::MAX {
        let uncounted = fp::min(yield_principal_filled, p.uncounted_budget);
        p.uncounted_budget = fp::sub(p.uncounted_budget, uncounted)?;
        let counted = fp::sub(yield_principal_filled, uncounted)?;
        let mut headroom = headroom_after(p, counted)?;
        p.counted_lent = fp::zero_floor_sub(p.counted_lent, counted);
        if !growth_paid.is_zero() {
            let pos_rise;
            (growth_booked, pos_rise) = booked_growth(p, growth_paid, headroom)?;
            headroom = fp::sub(headroom, pos_rise)?;
        }
        p.headroom = headroom;
        p.capacity_budget = exit_room(p.counted_lent, headroom, p.lend_borrow_bps)?;
    }
    // principal-exact: the one leg this sub-bucket holds
    let custody_debit = fp::add(o.fixed_filled, yield_principal_filled)?;
    Ok((custody_debit, yield_principal_filled, growth_booked, growth_paid))
}

/// One fill's post-fill factor and, on a lent sub-bucket, the shares it consumes off the exact
/// `restingShares` ledger. `(newFactor, fullyConsumed)`.
///
/// port of UniPoolPairSweep._computeLegConsumption (UniPoolPairSweep.sol:1355).
fn compute_leg_consumption(
    bucket: &ExecBucket,
    o: &mut OrderFill,
    is_lent: bool,
    factor: U256,
) -> Result<(U256, bool)> {
    let (new_factor, fully_consumed) = execmath::apply_fill(factor, o.combined, o.filled_input)?;
    if !is_lent {
        // a sub-bucket holds ONE leg: the whole fill is dead principal
        o.fixed_filled = o.filled_input;
        return Ok((new_factor, fully_consumed));
    }
    o.yield_filled = o.filled_input;
    // consume off the EXACT ledger: restingShares less the floored reconstruction
    o.shares_consumed = if fully_consumed {
        bucket.resting_shares
    } else {
        fp::zero_floor_sub(
            bucket.resting_shares,
            execmath::bucket_resting(bucket.live_norm(true, false)?, new_factor)?,
        )
    };
    Ok((new_factor, fully_consumed))
}

/// The OUT-token the IN amount buys at `b`, rounded down once (widened raw → value first).
///
/// port of UniPoolPairSweep._inToOut (UniPoolPairSweep.sol:1436).
fn in_to_out(
    is_token0_out: bool,
    in_amount: U256,
    b: U256,
    precision0: U256,
    precision1: U256,
) -> Result<U256> {
    if is_token0_out {
        // _saturatingMulWad(inAmount.saturatingMul(precision1), b) / precision0
        fp::div(saturating_mul_wad(fp::saturating_mul(in_amount, precision1), b)?, precision0)
    } else {
        // _saturatingDivWad(inAmount.saturatingMul(precision0), b) / precision1
        fp::div(saturating_div_wad(fp::saturating_mul(in_amount, precision0), b)?, precision1)
    }
}

/// The IN-token value of `filled_input` of OUT-token at `b`, rounded down once.
///
/// port of UniPoolPairSweep._outToIn (UniPoolPairSweep.sol:1457).
fn out_to_in(
    is_token0_out: bool,
    filled_input: U256,
    b: U256,
    precision0: U256,
    precision1: U256,
) -> Result<U256> {
    if is_token0_out {
        fp::div(saturating_div_wad(fp::saturating_mul(filled_input, precision0), b)?, precision1)
    } else {
        fp::div(saturating_mul_wad(fp::saturating_mul(filled_input, precision1), b)?, precision0)
    }
}

/// The IN-token the taker pays for `amount_out` of OUT-token at `b`, rounded up once, saturating.
///
/// port of UniPoolPairSweep._outToInCeil (UniPoolPairSweep.sol:1495).
fn out_to_in_ceil(
    is_token0_out: bool,
    amount_out: U256,
    b: U256,
    precision0: U256,
    precision1: U256,
) -> Result<U256> {
    if is_token0_out {
        fp::div_up(
            saturating_div_wad_up(fp::saturating_mul(amount_out, precision0), b)?,
            precision1,
        )
    } else {
        fp::div_up(
            saturating_mul_wad_up(fp::saturating_mul(amount_out, precision1), b)?,
            precision0,
        )
    }
}

/// `floor(a·b/WAD)`, 2^256 − 1 when it does not fit.
///
/// port of UniPoolPairSweep._saturatingMulWad (UniPoolPairSweep.sol:1513).
fn saturating_mul_wad(a: U256, b: U256) -> Result<U256> {
    // a.saturatingMul(b / WAD).saturatingAdd(a.fullMulDiv(b % WAD, WAD))
    Ok(fp::saturating_add(
        fp::saturating_mul(a, fp::div(b, WAD)?),
        fp::full_mul_div(a, fp::rem(b, WAD)?, WAD)?,
    ))
}

/// `floor(a·WAD/b)`, 2^256 − 1 when it does not fit.
///
/// port of UniPoolPairSweep._saturatingDivWad (UniPoolPairSweep.sol:1524).
fn saturating_div_wad(a: U256, b: U256) -> Result<U256> {
    // (a / b).saturatingMul(WAD).saturatingAdd((a % b).fullMulDiv(WAD, b))
    Ok(fp::saturating_add(
        fp::saturating_mul(fp::div(a, b)?, WAD),
        fp::full_mul_div(fp::rem(a, b)?, WAD, b)?,
    ))
}

/// `ceil(a·b/WAD)`, 2^256 − 1 when it does not fit.
///
/// port of UniPoolPairSweep._saturatingMulWadUp (UniPoolPairSweep.sol:1534).
fn saturating_mul_wad_up(a: U256, b: U256) -> Result<U256> {
    Ok(fp::saturating_add(
        fp::saturating_mul(a, fp::div(b, WAD)?),
        fp::full_mul_div_up(a, fp::rem(b, WAD)?, WAD)?,
    ))
}

/// `ceil(a·WAD/b)`, 2^256 − 1 when it does not fit.
///
/// port of UniPoolPairSweep._saturatingDivWadUp (UniPoolPairSweep.sol:1543).
fn saturating_div_wad_up(a: U256, b: U256) -> Result<U256> {
    Ok(fp::saturating_add(
        fp::saturating_mul(fp::div(a, b)?, WAD),
        fp::full_mul_div_up(fp::rem(a, b)?, WAD, b)?,
    ))
}

/// `b·WAD/priceScale` (a WAD spot as a pre-scale `get_p` target), saturating instead of reverting
/// on overflow.
///
/// port of UniPoolPairSweep._targetPwad (UniPoolPairSweep.sol:1552). The unchecked block opcode for
/// opcode: `mm = mulmod(b, WAD, 2^256 − 1)`, `hi = mm − b·WAD`, both wrapping.
pub(super) fn target_pwad(b: U256, price_scale: U256) -> Result<U256> {
    let mm = fp::evm::mulmod(b, WAD, U256::MAX);
    let hi = fp::evm::sub(mm, fp::evm::mul(b, WAD));
    if hi >= price_scale {
        return Ok(U256::MAX);
    }
    fp::full_mul_div(b, WAD, price_scale)
}

/// A growth-free lent wall's fill cap under the capacity room: the room under the value, the room
/// when it covers the custody mirror, else one unit under the value.
///
/// port of UniPoolPairSweep._growthFreeCapacityCap (UniPoolPairSweep.sol:1695).
fn growth_free_capacity_cap(bucket: &ExecBucket, value: U256, room: U256) -> Result<U256> {
    // under the value, every fill leaves the wall resting and charges its own input
    if room < value {
        return Ok(room);
    }
    // a whole consume debits the whole custody mirror: a room short of it stops one unit under the
    // value
    if room >= bucket.custody() {
        Ok(room)
    } else {
        fp::sub(value, U256::ONE)
    }
}

/// The largest fill of a growing lent wall the capacity admits as it admits the same hand cancel;
/// 2^256 − 1 when the whole wall fits.
///
/// port of UniPoolPairSweep._lentCapacityCap (UniPoolPairSweep.sol:1715).
fn lent_capacity_cap(o: &OrderFill, p: &Pass, resting_growth: U256, residue: U256) -> Result<U256> {
    let principal = fp::sub(o.yield_value, resting_growth)?;
    let uncounted = p.uncounted_budget;
    {
        // the whole consume on _consumeFillBudgets' own arithmetic
        let counted = fp::zero_floor_sub(fp::add(principal, residue)?, uncounted);
        if counted <= p.capacity_budget {
            let pos_rise = fp::min(
                fp::zero_floor_sub(resting_growth, p.front_credit),
                fp::min(p.receivable_room, headroom_after(p, counted)?),
            );
            if fp::sub(resting_growth, pos_rise)? <= p.unbooked_budget {
                return Ok(U256::MAX);
            }
        }
    }
    // any other fill leaves the wall resting, so it sheds no custody residue
    let mut cap = fp::sub(o.yield_value, U256::ONE)?;
    let room = fp::add(p.capacity_budget, uncounted)?;
    // round DOWN: the fill's floored principal share stays within the room
    if room < principal {
        cap = fp::min(cap, fp::full_mul_div(room, o.yield_value, principal)?);
    }
    let unbooked = p.unbooked_budget;
    {
        let limit = if p.front_credit > unbooked {
            unbooked
        } else {
            fp::add(unbooked, p.receivable_room)?
        };
        // round DOWN, one unit under: the fill's principal floors, so its growth may round one unit
        // up
        let growth_cap = if limit.is_zero() {
            U256::ZERO
        } else {
            fp::full_mul_div(fp::sub(limit, U256::ONE)?, o.yield_value, resting_growth)?
        };
        cap = fp::min(cap, growth_cap);
    }
    Ok(fp::min(cap, headroom_growth_cap(o, p, resting_growth, principal)?))
}

/// The largest partial fill whose growth the headroom its principal leaves plus the surplus covers.
///
/// port of UniPoolPairSweep._headroomGrowthCap (UniPoolPairSweep.sol:1752).
fn headroom_growth_cap(
    o: &OrderFill,
    p: &Pass,
    resting_growth: U256,
    principal: U256,
) -> Result<U256> {
    let lend_borrow_bps = p.lend_borrow_bps;
    let uncounted = p.uncounted_budget;
    let cover = fp::add(p.unbooked_budget, p.headroom)?;
    let room = fp::add(fp::mul(cover, BPS)?, fp::mul(uncounted, lend_borrow_bps)?)?;
    let mut cap = U256::ZERO;
    // round DOWN, two units under: the fill's growth may round one unit up and the floored lent
    // term one down
    if room > TWO_BPS {
        let den = fp::add(fp::mul(resting_growth, BPS)?, fp::mul(principal, lend_borrow_bps)?)?;
        cap = fp::full_mul_div(fp::sub(room, TWO_BPS)?, o.yield_value, den)?;
    }
    if uncounted.is_zero() {
        return Ok(cap);
    }
    // round DOWN: up to this fill every principal unit is uncounted, so the headroom stays whole
    // below it
    let uncounted_fill = if principal.is_zero() {
        U256::MAX
    } else {
        fp::full_mul_div(uncounted, o.yield_value, principal)?
    };
    if cap > uncounted_fill {
        return Ok(cap);
    }
    // round DOWN, one unit under, as above
    if cover.is_zero() {
        return Ok(U256::ZERO);
    }
    Ok(fp::min(
        uncounted_fill,
        fp::full_mul_div(fp::sub(cover, U256::ONE)?, o.yield_value, resting_growth)?,
    ))
}
