// SPDX-License-Identifier: LicenseRef-Fynd-License-1.1
//! `UniPoolPairRepeg.tweakPriceGuarded`: the oracle, the LP profit, and the step of the curve's
//! price scale toward the oracle once the profit covers it.

use ruint::uint;

use super::{
    call::word,
    curve::{self, Priceability},
    fixedpoint::{self as fp, evm, WAD},
    Call, Result, Revert, U256,
};

/// `UniPoolPairConstants.MIN_PRICE_SCALE` = `2 * WAD / MIN_X_RATIO` (UniPoolPairConstants.sol:14).
const MIN_PRICE_SCALE: U256 = uint!(20000_U256);

/// `WAD / BPS` (UniPoolPairRepeg.sol:582).
const WAD_PER_BPS: U256 = uint!(100000000000000_U256);

/// The literal of `norm / 5` (UniPoolPairRepeg.sol:565).
const FIVE: U256 = uint!(5_U256);

/// The literal of `/ 2` (UniPoolPairRepeg.sol:582).
const TWO: U256 = uint!(2_U256);

/// `UniPoolPairRepeg.RepegPreamble` (UniPoolPairRepeg.sol:46): the outputs of `_runPreamble`. When
/// `priceable` is false every other field is undefined.
#[derive(Clone, Copy, Debug, Default)]
struct RepegPreamble {
    priceable: bool,
    ann: U256,
    gamma: U256,
    x0: U256,
    x1: U256,
    price_scale: U256,
    price_oracle: U256,
    supply: U256,
    d_given: U256,
    live_spot_wad: U256,
    virtual_price: U256,
    xcp_profit: U256,
}

/// `UniPoolPairRepeg.ProfitBaseline` (UniPoolPairRepeg.sol:66): the profit checkpoint an accrual is
/// measured against.
#[derive(Clone, Copy, Debug)]
struct ProfitBaseline {
    virtual_price: U256,
    xcp_profit: U256,
    ramp_debt_open: bool,
}

/// `UniPoolPairRepeg.RepegCandidate` (UniPoolPairRepeg.sol:78): a solved repeg step; `ok` false
/// when no step exists.
#[derive(Clone, Copy, Debug, Default)]
struct RepegCandidate {
    p_new: U256,
    x1: U256,
    new_d: U256,
    new_virtual_price: U256,
    ok: bool,
}

impl Call<'_> {
    /// Advances the oracle and the spot, accrues the LP profit and conditionally steps `priceScale`
    /// toward the oracle, then runs the spread guard on the spot it committed; whether the
    /// committed reserves price.
    ///
    /// port of UniPoolPairRepeg.tweakPriceGuarded (UniPoolPairRepeg.sol:108).
    pub(super) fn tweak_price_guarded(&mut self, is_token0_out: bool) -> Result<bool> {
        let (priceable, live_spot_wad, price_scale) = self.tweak_price()?;
        self.validate_spreads(is_token0_out, live_spot_wad, price_scale)?;
        Ok(priceable)
    }

    /// The preamble, then, past the one-step-per-block, parked and profit gates, a repeg step;
    /// without one, the checkpoint of `D` and the virtual price: `(priceable, liveSpotWad,
    /// priceScale)`, the last two the committed state's `get_p` and price scale (0 when unpriced).
    ///
    /// port of UniPoolPairRepeg._tweakPrice (UniPoolPairRepeg.sol:324).
    fn tweak_price(&mut self) -> Result<(bool, U256, U256)> {
        let p = self.run_preamble()?;
        if !p.priceable {
            return Ok((false, U256::ZERO, U256::ZERO));
        }
        let margin = fp::zero_floor_sub(p.virtual_price, word(self.s.pair.allowed_extra_profit));
        // one step per block, frozen on a parked walk
        if self.s.pair.last_step_timestamp < self.now &&
            self.s.tx.parked == [false, false] &&
            profit_gate_passed(margin, p.xcp_profit)
        {
            let (committed, live_spot_wad, price_scale) = self.try_repeg(&p)?;
            if committed {
                return Ok((true, live_spot_wad, price_scale));
            }
        }
        self.checkpoint_d(p.d_given, p.ann, p.gamma)?;
        self.s.pair.virtual_price = p.virtual_price;
        Ok((true, p.live_spot_wad, p.price_scale))
    }

    /// Solves the committed reserves into the transaction's spot cache and, when they price,
    /// advances the oracle, records the spot, accrues the profit and discharges the ramp debt.
    ///
    /// port of UniPoolPairRepeg._runPreamble (UniPoolPairRepeg.sol:356).
    fn run_preamble(&mut self) -> Result<RepegPreamble> {
        let mut p =
            RepegPreamble { price_scale: self.s.pair.price_scale, ..RepegPreamble::default() };
        (p.ann, p.gamma) = self.current_a_gamma()?;
        let [t0, t1] = &self.s.token;
        p.x0 = fp::mul(t0.pricing_reserve, word(self.s.pair.precision0))?;
        // p_.x1 = (uint256(s.token1.pricingReserve) * s.precision1).fullMulDiv(p_.priceScale, WAD)
        p.x1 = fp::full_mul_div(
            fp::mul(t1.pricing_reserve, word(self.s.pair.precision1))?,
            p.price_scale,
            WAD,
        )?;
        let status;
        (status, p.d_given, p.live_spot_wad) =
            self.solve_values_cached(p.ann, p.gamma, p.x0, p.x1)?;
        if status != Priceability::Priced {
            // drained-domain skip: the whole cached checkpoint kept
            return Ok(p);
        }
        p.price_oracle = self.update_oracle(p.price_scale)?;
        self.s.pair.last_prices = fp::full_mul_div(p.live_spot_wad, p.price_scale, WAD)?;
        p.supply = self.lp_supply();
        let ramp_debt = self.s.pair.future_a_gamma_time;
        (p.virtual_price, p.xcp_profit) =
            self.accrue_profit(p.d_given, p.supply, ramp_debt != 0)?;
        self.s.pair.xcp_profit = p.xcp_profit;
        self.discharge_ramp_debt();
        p.priceable = true;
        Ok(p)
    }

    /// [`accrue_profit_from`] against the stored checkpoint, at the committed price scale.
    ///
    /// port of UniPoolPairRepeg._accrueProfit (UniPoolPairRepeg.sol:447).
    fn accrue_profit(
        &self,
        d_given: U256,
        supply: U256,
        ramp_debt_open: bool,
    ) -> Result<(U256, U256)> {
        let p = &self.s.pair;
        let base = ProfitBaseline {
            virtual_price: p.virtual_price,
            xcp_profit: p.xcp_profit,
            ramp_debt_open,
        };
        accrue_profit_from(&base, p.price_scale, d_given, supply)
    }

    /// Solves the bounded step toward the oracle and commits it only above break-even with the
    /// reserved LP profit intact: `(committed, liveSpotWad, priceScale)`, the last two 0 when not
    /// committed.
    ///
    /// port of UniPoolPairRepeg._tryRepeg (UniPoolPairRepeg.sol:520).
    fn try_repeg(&mut self, p: &RepegPreamble) -> Result<(bool, U256, U256)> {
        let c = self.solve_repeg_candidate(p)?;
        if !c.ok {
            return Ok((false, U256::ZERO, U256::ZERO));
        }
        // profit guard: commit only above break-even AND with the reserved LP profit intact
        if c.new_virtual_price > WAD && profit_gate_passed(c.new_virtual_price, p.xcp_profit) {
            let live_spot_wad = self.commit_repeg(p, &c)?;
            // _emitRepegCommitted(s, priceScaleOld, c.pNew, c.newD, c.newVirtualPrice,
            // p.xcpProfit): event only
            return Ok((true, live_spot_wad, c.p_new));
        }
        Ok((false, U256::ZERO, U256::ZERO))
    }

    /// [`Call::solve_candidate_from`] on the committed reserves.
    ///
    /// port of UniPoolPairRepeg._solveRepegCandidate (UniPoolPairRepeg.sol:540).
    fn solve_repeg_candidate(&self, p: &RepegPreamble) -> Result<RepegCandidate> {
        let [t0, t1] = &self.s.token;
        self.solve_candidate_from(p, t0.pricing_reserve, t1.pricing_reserve)
    }

    /// The bounded step's target scale: a fraction `adjustmentStep / norm` of the way from the
    /// scale to the oracle; 0 when the scale is already within the step, or the candidate falls
    /// under [`MIN_PRICE_SCALE`] or floors back onto the scale.
    ///
    /// port of UniPoolPairRepeg._candidatePNew (UniPoolPairRepeg.sol:554).
    fn candidate_p_new(&self, p: &RepegPreamble) -> Result<U256> {
        let price_scale = p.price_scale;
        let price_oracle = p.price_oracle;
        // norm = |oracle/scale − 1| (WAD)
        let mut norm = fp::div(fp::mul(price_oracle, WAD)?, price_scale)?;
        norm = if norm > WAD { fp::sub(norm, WAD)? } else { fp::sub(WAD, norm)? };
        let mut adjustment_step = fp::max(word(self.s.pair.adjustment_step), fp::div(norm, FIVE)?);
        if norm <= adjustment_step {
            return Ok(U256::ZERO);
        }
        // capped at half the spread tolerance
        adjustment_step = fp::min(adjustment_step, max_step(self.s.pair.swap_price_tolerance_bps)?);
        // pNew_ = (priceScale * (norm - adjustmentStep) + adjustmentStep * priceOracle) / norm
        let held = fp::mul(price_scale, fp::sub(norm, adjustment_step)?)?;
        let moved = fp::mul(adjustment_step, price_oracle)?;
        let p_new = fp::div(fp::add(held, moved)?, norm)?;
        if p_new < MIN_PRICE_SCALE {
            return Ok(U256::ZERO);
        }
        if p_new == price_scale {
            return Ok(U256::ZERO);
        }
        Ok(p_new)
    }

    /// The spread guard on the spot `_tweakPrice` committed, without re-solving the state; skipped
    /// with the guard disabled or on an unpriced commit (`live_spot_wad` 0).
    ///
    /// port of UniPoolPairRepeg._validateSpreads (UniPoolPairRepeg.sol:648).
    fn validate_spreads(
        &self,
        is_token0_out: bool,
        live_spot_wad: U256,
        price_scale: U256,
    ) -> Result<()> {
        let tol_bps = self.s.pair.swap_price_tolerance_bps;
        if tol_bps == u16::MAX || live_spot_wad.is_zero() {
            return Ok(());
        }
        let spot = curve::spot_from_get_p(live_spot_wad, price_scale, false)?;
        self.require_spread_within_tolerance(is_token0_out, spot, tol_bps)
    }

    /// The step on the given reserves: the candidate scale, the fold domain at it, coin1's
    /// value-unit balance at it from the raw reserve, `D` re-solved there and the virtual price at
    /// it; `ok` false when no step exists.
    ///
    /// port of UniPoolPairRepeg._solveCandidateFrom (UniPoolPairRepeg.sol:731).
    fn solve_candidate_from(
        &self,
        p: &RepegPreamble,
        reserve0: U256,
        reserve1: U256,
    ) -> Result<RepegCandidate> {
        let p_new = self.candidate_p_new(p)?;
        if p_new.is_zero() || !self.collateral_fold_within_domain_at(p_new, reserve0, reserve1)? {
            return Ok(RepegCandidate::default());
        }
        // x1Candidate = (reserve1 * s.precision1).fullMulDiv(pNew, WAD)
        let x1_candidate =
            fp::full_mul_div(fp::mul(reserve1, word(self.s.pair.precision1))?, p_new, WAD)?;
        let (new_d, ok_d) = curve::try_get_d(p.ann, p.gamma, p.x0, x1_candidate)?;
        if !ok_d {
            return Ok(RepegCandidate::default());
        }
        Ok(RepegCandidate {
            p_new,
            x1: x1_candidate,
            new_d,
            // c_.newVirtualPrice = WAD * CryptoSwapMath._getXcp(newD, pNew) / p.supply
            new_virtual_price: fp::div(fp::mul(WAD, curve::get_xcp(new_d, p_new)?)?, p.supply)?,
            ok: true,
        })
    }

    /// Writes a solved candidate (`D` with its `(ann, gamma)` stamp, the virtual price, the price
    /// scale, the step's date), then caches the committed balances' cold solve: its `get_p`.
    ///
    /// port of UniPoolPairRepeg._commitRepeg (UniPoolPairRepeg.sol:832).
    fn commit_repeg(&mut self, p: &RepegPreamble, c: &RepegCandidate) -> Result<U256> {
        self.checkpoint_d(c.new_d, p.ann, p.gamma)?;
        self.s.pair.virtual_price = c.new_virtual_price;
        self.s.pair.price_scale = c.p_new;
        self.s.pair.last_step_timestamp = fp::to_uint40(word(self.now))?;
        self.cache_solved_values(p.ann, p.gamma, p.x0, c.x1, c.new_d)
    }
}

/// The LP virtual price `WAD · xcp(D) / supply + 1` and the cumulative profit scaled by its move:
/// `(virtualPrice, xcpProfit)`.
///
/// port of UniPoolPairRepeg._accrueProfitFrom (UniPoolPairRepeg.sol:467).
fn accrue_profit_from(
    base: &ProfitBaseline,
    price_scale: U256,
    d_given: U256,
    supply: U256,
) -> Result<(U256, U256)> {
    let old_virtual_price = base.virtual_price;
    if old_virtual_price.is_zero() {
        return Ok((WAD, WAD));
    }
    // virtualPrice_ = WAD * CryptoSwapMath._getXcp(dGiven, priceScale) / supply + 1
    let xcp = curve::get_xcp(d_given, price_scale)?;
    let virtual_price = fp::add(fp::div(fp::mul(WAD, xcp)?, supply)?, U256::ONE)?;
    let xcp_profit = fp::full_mul_div(base.xcp_profit, virtual_price, old_virtual_price)?;
    if virtual_price < old_virtual_price && !base.ramp_debt_open {
        return Err(Revert::UniPoolPairVirtualPriceDecreased);
    }
    Ok((virtual_price, xcp_profit))
}

/// The Curve profit gate `value² > xcpProfit · WAD`, on the exact 512-bit products.
///
/// port of UniPoolPairRepeg._profitGatePassed (UniPoolPairRepeg.sol:489).
fn profit_gate_passed(value: U256, xcp_profit: U256) -> bool {
    let (square_hi, square_lo) = full_mul(value, value);
    let (bound_hi, bound_lo) = full_mul(xcp_profit, WAD);
    if square_hi == bound_hi {
        square_lo > bound_lo
    } else {
        square_hi > bound_hi
    }
}

/// The exact 512-bit product `(hi, lo)` of two words: the residue modulo `2^256 − 1` minus the low
/// limb recovers the high limb, with a borrow when it wrapped.
///
/// port of UniPoolPairRepeg._fullMul (UniPoolPairRepeg.sol:503), an `unchecked` block.
fn full_mul(x: U256, y: U256) -> (U256, U256) {
    let mm = evm::mulmod(x, y, U256::MAX);
    let lo = evm::mul(x, y);
    // hi_ = mm - lo_ - (mm < lo_ ? 1 : 0)
    (evm::sub(evm::sub(mm, lo), evm::lt(mm, lo)), lo)
}

/// The largest repeg step (WAD fraction): half the spread tolerance, unbounded with the guard
/// disabled.
///
/// port of UniPoolPairRepeg._maxStep (UniPoolPairRepeg.sol:580).
fn max_step(swap_price_tolerance_bps: u16) -> Result<U256> {
    if swap_price_tolerance_bps == u16::MAX {
        return Ok(U256::MAX);
    }
    // maxStep_ = uint256(swapPriceToleranceBps) * (WAD / BPS) / 2
    fp::div(fp::mul(word(swap_price_tolerance_bps), WAD_PER_BPS)?, TWO)
}
