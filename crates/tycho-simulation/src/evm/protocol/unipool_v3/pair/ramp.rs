// SPDX-License-Identifier: LicenseRef-Fynd-License-1.1
//! `UniPoolPairRamp`: the curve's `ann` and `gamma`, which may be moving, and the invariant `D`
//! kept with the pair they were solved under.

use super::{
    call::word,
    curve::{try_get_d, MAX_X, MIN_X},
    fixedpoint::{self as fp, WAD},
    Call, Result, U256,
};

/// `UniPoolPairRamp.CHECKPOINT_UNSOLVED` (UniPoolPairRamp.sol:39): the `invariantDGamma` bit that
/// flags `invariantD` as not a solve of the committed reserves.
const CHECKPOINT_UNSOLVED: u64 = 1 << 63;

/// `future > initial ? initial + (future - initial) * elapsed / totalTime : initial - (initial -
/// future) * elapsed / totalTime`.
fn interpolate(initial: U256, future: U256, elapsed: U256, total_time: U256) -> Result<U256> {
    if future > initial {
        return fp::add(initial, fp::div(fp::mul(fp::sub(future, initial)?, elapsed)?, total_time)?);
    }
    fp::sub(initial, fp::div(fp::mul(fp::sub(initial, future)?, elapsed)?, total_time)?)
}

impl Call<'_> {
    /// The `(ann, gamma)` at `block.timestamp`, linearly interpolated mid-ramp.
    ///
    /// port of UniPoolPairRamp._currentAGamma (UniPoolPairRamp.sol:45).
    pub(in crate::evm::protocol::unipool_v3) fn current_a_gamma(&self) -> Result<(U256, U256)> {
        let p = &self.s.pair;
        let (future_ann, future_gamma) = (word(p.future_ann), word(p.future_gamma));
        if self.now >= p.future_a_gamma_time {
            return Ok((future_ann, future_gamma));
        }
        let start = word(p.initial_a_gamma_time);
        let total_time = fp::sub(word(p.future_a_gamma_time), start)?;
        let elapsed = fp::sub(word(self.now), start)?;
        let ann = interpolate(word(p.initial_ann), future_ann, elapsed, total_time)?;
        let gamma = interpolate(word(p.initial_gamma), future_gamma, elapsed, total_time)?;
        Ok((ann, gamma))
    }

    /// The current `(ann, gamma, D)`: the checkpoint while its stamp matches (or it is zero), else
    /// a re-solve of the committed reserves, else (drained or degenerate) the checkpoint kept.
    ///
    /// port of UniPoolPairRamp.currentAGammaAndD (UniPoolPairRamp.sol:72).
    pub(in crate::evm::protocol::unipool_v3) fn current_a_gamma_and_d(
        &self,
    ) -> Result<(U256, U256, U256)> {
        let (ann, gamma) = self.current_a_gamma()?;
        let p = &self.s.pair;
        let d = p.invariant_d;
        if d.is_zero() ||
            (ann == word(p.invariant_d_ann) &&
                gamma == word(p.invariant_d_gamma & !CHECKPOINT_UNSOLVED))
        {
            return Ok((ann, gamma, d));
        }
        let [t0, t1] = &self.s.token;
        let value0 = fp::mul(t0.pricing_reserve, word(p.precision0))?;
        let value1 =
            fp::full_mul_div(fp::mul(t1.pricing_reserve, word(p.precision1))?, p.price_scale, WAD)?;
        let hi = fp::max(value0, value1);
        if hi < MIN_X || hi > MAX_X {
            return Ok((ann, gamma, d));
        }
        let (solved, ok) = try_get_d(ann, gamma, value0, value1)?;
        Ok((ann, gamma, if ok { solved } else { d }))
    }

    /// `s.invariantD` when its stamp is `(ann, gamma)` unflagged, else zero.
    ///
    /// port of UniPoolPairRamp._solvedCheckpoint (UniPoolPairRamp.sol:147).
    pub(super) fn solved_checkpoint(&self, ann: U256, gamma: U256) -> U256 {
        let p = &self.s.pair;
        if ann == word(p.invariant_d_ann) && gamma == word(p.invariant_d_gamma) {
            p.invariant_d
        } else {
            U256::ZERO
        }
    }

    /// Writes `invariantD` and stamps it with the `(ann, gamma)` it was solved under.
    ///
    /// port of UniPoolPairRamp._checkpointD (UniPoolPairRamp.sol:119).
    pub(super) fn checkpoint_d(&mut self, d: U256, ann: U256, gamma: U256) -> Result<()> {
        self.s.pair.invariant_d = d;
        self.s.pair.invariant_d_ann = fp::to_uint64(ann)?;
        self.s.pair.invariant_d_gamma = fp::to_uint64(gamma)?;
        Ok(())
    }

    /// port of UniPoolPairRamp._markCheckpointUnsolved (UniPoolPairRamp.sol:138).
    pub(super) fn mark_checkpoint_unsolved(&mut self) {
        self.s.pair.invariant_d_gamma |= CHECKPOINT_UNSOLVED;
    }

    /// Clears the ramp's re-baseline debt (`futureAGammaTime`) once the ramp ended.
    ///
    /// port of UniPoolPairRamp._dischargeRampDebt (UniPoolPairRamp.sol:157).
    pub(super) fn discharge_ramp_debt(&mut self) {
        if self.now >= self.s.pair.future_a_gamma_time {
            self.s.pair.future_a_gamma_time = 0;
        }
    }
}
