// SPDX-License-Identifier: LicenseRef-Fynd-License-1.1
//! `UniPoolPairRepeg.refreshCheckpoint`: the invariant and the oracle after a liquidation.

use super::{
    call::word,
    curve::{self, Priceability, MAX_D, MIN_D},
    fixedpoint::{self as fp, WAD},
    Call, Result, U256,
};

impl Call<'_> {
    /// Re-solves D at the committed reserves into the spot cache and re-bases the checkpoint and
    /// the profit baseline on it, gate-free: the stamp, the oracle advance at the held price, the
    /// spot re-anchor, the virtual price at `supply` and the `xcpProfit` scaled by its move, then
    /// the ramp debt's discharge. An unpriceable solve keeps the checkpoint's values, flags it
    /// unsolved and returns `false`.
    ///
    /// port of UniPoolPairRepeg.refreshCheckpoint (UniPoolPairRepeg.sol:177).
    pub(super) fn refresh_checkpoint(&mut self, supply: U256) -> Result<bool> {
        let d_given;
        {
            let (ann, gamma) = self.current_a_gamma()?;
            let p = &self.s.pair;
            let [t0, t1] = &self.s.token;
            let value0 = fp::mul(t0.pricing_reserve, word(p.precision0))?;
            // value1 = (uint256(s.token1.pricingReserve) * s.precision1).fullMulDiv(s.priceScale,
            // WAD)
            let value1 = fp::full_mul_div(
                fp::mul(t1.pricing_reserve, word(p.precision1))?,
                p.price_scale,
                WAD,
            )?;
            // the committed state's solve is written to the transaction's spot cache
            let (status, d, live_spot_wad) =
                self.solve_values_cached(ann, gamma, value0, value1)?;
            d_given = d;
            if status != Priceability::Priced || d_given < MIN_D || d_given > MAX_D {
                // unpriceable domain: the checkpoint keeps its values, flagged as no longer the
                // reserves' solve
                self.mark_checkpoint_unsolved();
                return Ok(false);
            }
            self.checkpoint_d(d_given, ann, gamma)?;
            // integrate-before-write: _updateOracle(s, s.priceScale), its oracle return unused
            self.update_oracle(self.s.pair.price_scale)?;
            // s.lastPrices = liveSpotWad.fullMulDiv(s.priceScale, WAD)
            self.s.pair.last_prices =
                fp::full_mul_div(live_spot_wad, self.s.pair.price_scale, WAD)?;
        }
        let old_virtual_price = self.s.pair.virtual_price;
        // virtualPrice == 0 only before the first mint
        if old_virtual_price.is_zero() {
            return Ok(true);
        }
        // newVirtualPrice = WAD * CryptoSwapMath._getXcp(dGiven, s.priceScale) / supply + 1
        let xcp = curve::get_xcp(d_given, self.s.pair.price_scale)?;
        let new_virtual_price = fp::add(fp::div(fp::mul(WAD, xcp)?, supply)?, U256::ONE)?;
        // s.xcpProfit = s.xcpProfit.fullMulDiv(newVirtualPrice, oldVirtualPrice)
        self.s.pair.xcp_profit =
            fp::full_mul_div(self.s.pair.xcp_profit, new_virtual_price, old_virtual_price)?;
        self.s.pair.virtual_price = new_virtual_price;
        self.discharge_ramp_debt();
        Ok(true)
    }

    /// EMA-advances `priceOracle` toward `lastPrices` over the time since `priceTimestamp` and
    /// stamps `block.timestamp`, once per block: a later call of the same block returns the stored
    /// oracle.
    ///
    /// port of UniPoolPairRepeg._updateOracle (UniPoolPairRepeg.sol:402).
    pub(super) fn update_oracle(&mut self, price_scale: U256) -> Result<U256> {
        let last_ts = self.s.pair.price_timestamp;
        if last_ts >= self.now {
            return Ok(self.s.pair.price_oracle);
        }
        let oracle = self.ema_oracle(price_scale, last_ts)?;
        self.s.pair.price_oracle = oracle;
        self.s.pair.price_timestamp = fp::to_uint40(word(self.now))?;
        Ok(oracle)
    }

    /// The oracle EMA-advanced from `last_ts` to `block.timestamp`: `alpha = e^(−dt/maTime)`, the
    /// spot fed in capped at twice `price_scale`. `last_ts` is the stored `uint40` `priceTimestamp`
    /// the source passes as its `uint256`.
    ///
    /// port of UniPoolPairRepeg._emaOracle (UniPoolPairRepeg.sol:423).
    fn ema_oracle(&self, price_scale: U256, last_ts: u64) -> Result<U256> {
        let p = &self.s.pair;
        // alpha = uint256(expWad(-int256((block.timestamp - lastTs) * WAD / s.maTime))): the int256
        // and uint256 casts reinterpret the word, the unary minus is checked
        let dt = fp::div(fp::mul(fp::sub(word(self.now), word(last_ts))?, WAD)?, word(p.ma_time))?;
        let alpha = fp::exp_wad(fp::neg(dt)?)?;
        // cap = 2 * priceScale; lastP = s.lastPrices > cap ? cap : s.lastPrices
        let cap = fp::mul(TWO, price_scale)?;
        let last_p = if p.last_prices > cap { cap } else { p.last_prices };
        // oracle_ = (lastP * (WAD - alpha) + s.priceOracle * alpha) / WAD
        let held = fp::mul(last_p, fp::sub(WAD, alpha)?)?;
        let prior = fp::mul(p.price_oracle, alpha)?;
        fp::div(fp::add(held, prior)?, WAD)
    }
}

/// The literal `2` of `2 * priceScale` (UniPoolPairRepeg.sol:435).
const TWO: U256 = U256::from_limbs([2, 0, 0, 0]);
