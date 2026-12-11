// SPDX-License-Identifier: LicenseRef-Fynd-License-1.1
//! `UniPoolPairPriceEma`: the band a price may not leave at once, the curve's spot price, and the
//! transaction's cache of its solves.

use super::{
    call::word,
    curve::{self, Priceability},
    fixedpoint::{self as fp, WAD},
    state::{SpotCache, SpotKey},
    Call, Result, Revert, U256,
};

/// `UniPoolPairPriceEma.CurveSolve` (UniPoolPairPriceEma.sol:50): one raw solve of a reserve pair.
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct CurveSolve {
    /// `known`: whether the solve is set.
    pub(super) known: bool,
    /// `reserve0` (uint128): the token0 pricing reserve solved.
    pub(super) reserve0: U256,
    /// `reserve1` (uint128): the token1 pricing reserve solved.
    pub(super) reserve1: U256,
    /// `status`: the solve's classification.
    pub(super) status: Priceability,
    /// `d`: the solved invariant; zero unless `Priced`.
    d: U256,
    /// `liveSpotWad`: the solved value-unit `get_p`; zero unless `Priced`.
    pub(super) live_spot_wad: U256,
    /// `key`: the spot-cache key the solve ran cold under, as its preimage; `None` (the contract's
    /// zero key) when the cache served it.
    key: Option<SpotKey>,
}

/// A band anchor decayed linearly toward `pSpot` over `elapsed` of a `decay` window, rounded down.
///
/// port of UniPoolPairPriceEma._calcDecayedPrice (UniPoolPairPriceEma.sol:90).
pub(super) fn calc_decayed_price(
    price: U256,
    p_spot: U256,
    elapsed: U256,
    decay: U256,
) -> Result<U256> {
    if elapsed >= decay {
        return Ok(p_spot);
    }
    if elapsed.is_zero() {
        return Ok(price);
    }
    // pSpot > price ? price + (pSpot - price).fullMulDiv(elapsed, decay) : price - (price -
    // pSpot).fullMulDiv(…)
    if p_spot > price {
        return fp::add(price, fp::full_mul_div(fp::sub(p_spot, price)?, elapsed, decay)?);
    }
    fp::sub(price, fp::full_mul_div(fp::sub(price, p_spot)?, elapsed, decay)?)
}

/// The band advance's arithmetic: each anchor decayed toward `spot`, then `priceBuy` raised to at
/// least it and `priceSell` lowered to at most it; a zero spot holds both.
///
/// port of UniPoolPairPriceEma._decayBand (UniPoolPairPriceEma.sol:186).
fn decay_band(
    price_buy: U256,
    price_sell: U256,
    spot: U256,
    elapsed: U256,
    decay: U256,
) -> Result<(U256, U256)> {
    if spot.is_zero() {
        return Ok((price_buy, price_sell));
    }
    let buy = fp::max(calc_decayed_price(price_buy, spot, elapsed, decay)?, spot);
    let sell = fp::min(calc_decayed_price(price_sell, spot, elapsed, decay)?, spot);
    Ok((buy, sell))
}

/// A solved state's band-orientation spot: zero unless `Priced`, and `OutOfBounds` for a priced
/// state whose `get_p` is zero.
///
/// port of UniPoolPairPriceEma._spotOf (UniPoolPairPriceEma.sol:920).
pub(super) fn spot_of(
    status: Priceability,
    live_spot_wad: U256,
    price_scale: U256,
    round_up: bool,
) -> Result<(Priceability, U256)> {
    if status != Priceability::Priced {
        return Ok((status, U256::ZERO));
    }
    if live_spot_wad.is_zero() {
        return Ok((Priceability::OutOfBounds, U256::ZERO));
    }
    Ok((status, curve::spot_from_get_p(live_spot_wad, price_scale, round_up)?))
}

/// A solved state's spot, or on a one-sided drain the extreme sentinel (0 when token0 is drained,
/// 2^256 − 1 when token1 is); `ok` false only when unpriceable and not one-sidedly drained.
///
/// port of UniPoolPairPriceEma._spotOrDrainSentinel (UniPoolPairPriceEma.sol:944).
fn spot_or_drain_sentinel(
    c: &curve::State,
    status: Priceability,
    live_spot_wad: U256,
) -> Result<(bool, U256)> {
    if status == Priceability::Priced && !live_spot_wad.is_zero() {
        return Ok((true, fp::full_mul_div(live_spot_wad, c.price_scale, WAD)?));
    }
    if c.reserve0.is_zero() != c.reserve1.is_zero() {
        return Ok((true, if c.reserve0.is_zero() { U256::ZERO } else { U256::MAX }));
    }
    Ok((false, U256::ZERO))
}

/// The spot cache's key: the solve's complete input, as its preimage.
///
/// port of UniPoolPairPriceEma._spotCacheKey (UniPoolPairPriceEma.sol:1122):
/// `keccak256(abi.encode(value0, value1, ann, gamma))` is kept as `(value0, value1, ann, gamma)`,
/// equal exactly when the hash is.
const fn spot_cache_key(ann: U256, gamma: U256, value0: U256, value1: U256) -> SpotKey {
    SpotKey { value0, value1, ann, gamma }
}

impl Call<'_> {
    /// Decays both anchors toward the committed spot and clamps them one way, once per block:
    /// skipped at elapsed 0 or before the first mint (`classified` false), and on an unpriceable
    /// curve (spot 0). It writes `s.priceBuy` and `s.priceSell`, and the spot cache through its one
    /// solve. `(classified, status, spot)`.
    ///
    /// port of UniPoolPairPriceEma._advanceBand (UniPoolPairPriceEma.sol:114).
    pub(super) fn advance_band(&mut self, elapsed: U256) -> Result<(bool, Priceability, U256)> {
        if elapsed.is_zero() || self.s.pair.invariant_d.is_zero() {
            return Ok((false, Priceability::Priced, U256::ZERO));
        }
        let c = self.curve_from_storage()?;
        let (solved, _, get_p) = self.solve_committed_cached(&c)?;
        let (status, spot) = spot_of(solved, get_p, c.price_scale, false)?;
        if status != Priceability::Priced {
            return Ok((true, status, U256::ZERO));
        }
        let p = &mut self.s.pair;
        // (s.priceBuy, s.priceSell) = _decayBand(s.priceBuy, s.priceSell, spot_, elapsed,
        // s.priceDecay)
        (p.price_buy, p.price_sell) =
            decay_band(p.price_buy, p.price_sell, spot, elapsed, word(p.price_decay))?;
        Ok((true, status, spot))
    }

    /// The band as [`Call::advance_band`] would leave it at `block.timestamp`.
    ///
    /// port of UniPoolPairPriceEma.previewBand (UniPoolPairPriceEma.sol:140).
    pub(super) fn preview_band(&self) -> Result<(U256, U256)> {
        let p = &self.s.pair;
        let (price_buy, price_sell) = (p.price_buy, p.price_sell);
        let elapsed = fp::sub(word(self.now), word(p.last_update_timestamp))?;
        if elapsed.is_zero() || p.invariant_d.is_zero() {
            return Ok((price_buy, price_sell));
        }
        let (status, spot) = self.try_spot_committed()?;
        if status != Priceability::Priced {
            return Ok((price_buy, price_sell));
        }
        decay_band(price_buy, price_sell, spot, elapsed, word(p.price_decay))
    }

    /// The curve leg's pricing state for the sweep on one solve of the pre-swap reserves (the spot
    /// cache when it holds them): the execution basis, the invariant the residual may reuse (zero
    /// when unpriceable or rebased), and the pre-swap spot or a one-sided drain's sentinel.
    /// `(basis, reserveD, spotOk, spot)`.
    ///
    /// port of UniPoolPairPriceEma.sweepBasis (UniPoolPairPriceEma.sol:366), with `_copyRaw` (:392)
    /// as a value copy.
    pub(super) fn sweep_basis(
        &self,
        c: &curve::State,
        is_token0_out: bool,
        price_buy: U256,
        price_sell: U256,
    ) -> Result<(curve::State, U256, bool, U256)> {
        // _copyRaw(curve_, curve): a field-wise copy, the caller's state keeps its raw reserves
        let mut basis = *c;
        let (status, d, live_spot_wad) = self.try_solve_d_and_spot(c)?;
        let (spot_ok, spot) = spot_or_drain_sentinel(c, status, live_spot_wad)?;
        if status != Priceability::Priced {
            return Ok((basis, U256::ZERO, spot_ok, spot));
        }
        let mut reserve_d = d;
        if !curve::basis_in_domain(c) {
            return Ok((basis, reserve_d, spot_ok, spot));
        }
        // _executionPick(curve.d == d ? liveSpotWad : _getPOnCachedD(curve), curve.priceScale,
        // isToken0Out, isToken0Out ? priceSell : priceBuy)
        let get_p = if c.d == d { live_spot_wad } else { curve::get_p_on_cached_d(c)? };
        let anchor = if is_token0_out { price_sell } else { price_buy };
        let pick = curve::execution_pick(get_p, c.price_scale, is_token0_out, anchor)?;
        // if (pick != 0 && _applyExecutionBasis(curve_, isToken0Out, pick)) reserveD_ = 0
        if !pick.is_zero() && curve::apply_execution_basis(&mut basis, is_token0_out, pick)? {
            reserve_d = U256::ZERO;
        }
        Ok((basis, reserve_d, spot_ok, spot))
    }

    /// The live marginal spot on the committed reserves and the D the same solve produced. `(spot,
    /// d)`.
    ///
    /// port of UniPoolPairPriceEma.spotWadAndD (UniPoolPairPriceEma.sol:573).
    pub(super) fn spot_wad_and_d(&self, round_up: bool) -> Result<(U256, U256)> {
        let c = self.curve_from_storage()?;
        let (solved, d, live_spot_wad) = self.try_solve_committed(&c)?;
        let (status, spot) = spot_of(solved, live_spot_wad, c.price_scale, round_up)?;
        if status != Priceability::Priced {
            return Err(Revert::CryptoSwapInvalidInput);
        }
        Ok((spot, d))
    }

    /// The raw solve of hypothetical pricing reserves, served from the spot cache when that state
    /// was already solved; its `key` is set only when it ran cold.
    ///
    /// port of UniPoolPairPriceEma.projectedSolve (UniPoolPairPriceEma.sol:693) and _projectedSolve
    /// (UniPoolPairPriceEma.sol:708): the public twin only names the pair's storage.
    pub(super) fn projected_solve(&self, reserve0: U256, reserve1: U256) -> Result<CurveSolve> {
        let c = self.projected_curve(reserve0, reserve1)?;
        let (value0, value1) = curve::value_balances(&c)?;
        let key = spot_cache_key(c.ann, c.gamma, value0, value1);
        let (hit, mut status, mut d, mut live_spot_wad) = self.cached_spot_solve(&key);
        let mut solve_key = None;
        if !hit {
            (status, d, live_spot_wad) =
                curve::solve_d_and_spot(c.ann, c.gamma, value0, value1, U256::ZERO)?;
            solve_key = Some(key);
        }
        Ok(CurveSolve { known: true, reserve0, reserve1, status, d, live_spot_wad, key: solve_key })
    }

    /// The curve at a projection's reserves: ramp-aware `ann` and `gamma`, committed `priceScale`,
    /// `d` 0.
    ///
    /// port of UniPoolPairPriceEma._projectedCurve (UniPoolPairPriceEma.sol:800).
    fn projected_curve(&self, reserve0: U256, reserve1: U256) -> Result<curve::State> {
        let (ann, gamma) = self.current_a_gamma()?;
        let p = &self.s.pair;
        Ok(curve::State {
            ann,
            gamma,
            price_scale: p.price_scale,
            d: U256::ZERO,
            precision0: word(p.precision0),
            precision1: word(p.precision1),
            reserve0,
            reserve1,
        })
    }

    /// The committed reserves' spot, their solved checkpoint verified in place of a re-solve,
    /// rounded down.
    ///
    /// port of UniPoolPairPriceEma._trySpotCommitted (UniPoolPairPriceEma.sol:903).
    fn try_spot_committed(&self) -> Result<(Priceability, U256)> {
        let c = self.curve_from_storage()?;
        let (solved, _, live_spot_wad) = self.try_solve_committed(&c)?;
        spot_of(solved, live_spot_wad, c.price_scale, false)
    }

    /// The committed curve: committed pricing reserves, ramp-aware `ann` and `gamma`, `d` 0.
    ///
    /// port of UniPoolPairPriceEma._curveFromStorage (UniPoolPairPriceEma.sol:961).
    pub(super) fn curve_from_storage(&self) -> Result<curve::State> {
        let (ann, gamma) = self.current_a_gamma()?;
        let p = &self.s.pair;
        let [t0, t1] = &self.s.token;
        Ok(curve::State {
            ann,
            gamma,
            price_scale: p.price_scale,
            d: U256::ZERO,
            precision0: word(p.precision0),
            precision1: word(p.precision1),
            reserve0: t0.pricing_reserve,
            reserve1: t1.pricing_reserve,
        })
    }

    /// The classified cold solve of value-unit balances, from the spot cache on a hit, written to
    /// it on a miss. `(status, d, liveSpotWad)`.
    ///
    /// port of UniPoolPairPriceEma._solveValuesCached (UniPoolPairPriceEma.sol:1006).
    pub(super) fn solve_values_cached(
        &mut self,
        ann: U256,
        gamma: U256,
        value0: U256,
        value1: U256,
    ) -> Result<(Priceability, U256, U256)> {
        let key = spot_cache_key(ann, gamma, value0, value1);
        let (hit, status, d, live_spot_wad) = self.cached_spot_solve(&key);
        if hit {
            return Ok((status, d, live_spot_wad));
        }
        let (status, d, live_spot_wad) =
            curve::solve_d_and_spot(ann, gamma, value0, value1, U256::ZERO)?;
        self.set_spot_cache(key, status, d, live_spot_wad);
        Ok((status, d, live_spot_wad))
    }

    /// Records a priced cold solve the caller holds under the spot cache's key, and returns its
    /// `get_p`.
    ///
    /// port of UniPoolPairPriceEma._cacheSolvedValues (UniPoolPairPriceEma.sol:1027).
    pub(super) fn cache_solved_values(
        &mut self,
        ann: U256,
        gamma: U256,
        value0: U256,
        value1: U256,
        d: U256,
    ) -> Result<U256> {
        let live_spot_wad = curve::get_p(ann, gamma, value0, value1, d)?;
        self.set_spot_cache(
            spot_cache_key(ann, gamma, value0, value1),
            Priceability::Priced,
            d,
            live_spot_wad,
        );
        Ok(live_spot_wad)
    }

    /// Records a cold solve under the key it ran for; one the cache served (no key) records
    /// nothing.
    ///
    /// port of UniPoolPairPriceEma._seedSpotCache (UniPoolPairPriceEma.sol:1039).
    pub(super) fn seed_spot_cache(&mut self, solve: &CurveSolve) {
        if let Some(key) = solve.key {
            self.set_spot_cache(key, solve.status, solve.d, solve.live_spot_wad);
        }
    }

    /// The classified cold solve of `c`'s reserves, from the spot cache on a hit (`c.d` is
    /// ignored).
    ///
    /// port of UniPoolPairPriceEma._trySolveDAndSpot (UniPoolPairPriceEma.sol:1048).
    fn try_solve_d_and_spot(&self, c: &curve::State) -> Result<(Priceability, U256, U256)> {
        let (value0, value1) = curve::value_balances(c)?;
        let (hit, status, d, live_spot_wad) =
            self.cached_spot_solve(&spot_cache_key(c.ann, c.gamma, value0, value1));
        if hit {
            return Ok((status, d, live_spot_wad));
        }
        curve::solve_d_and_spot(c.ann, c.gamma, value0, value1, U256::ZERO)
    }

    /// [`Call::try_solve_d_and_spot`] on the committed reserves: a miss verifies the solved
    /// checkpoint instead of re-solving.
    ///
    /// port of UniPoolPairPriceEma._trySolveCommitted (UniPoolPairPriceEma.sol:1066).
    fn try_solve_committed(&self, c: &curve::State) -> Result<(Priceability, U256, U256)> {
        let (value0, value1) = curve::value_balances(c)?;
        let (hit, status, d, live_spot_wad) =
            self.cached_spot_solve(&spot_cache_key(c.ann, c.gamma, value0, value1));
        if hit {
            return Ok((status, d, live_spot_wad));
        }
        curve::solve_d_and_spot(
            c.ann,
            c.gamma,
            value0,
            value1,
            self.solved_checkpoint(c.ann, c.gamma),
        )
    }

    /// [`Call::try_solve_committed`] writing a miss into the spot cache.
    ///
    /// port of UniPoolPairPriceEma._solveCommittedCached (UniPoolPairPriceEma.sol:1085).
    pub(super) fn solve_committed_cached(
        &mut self,
        c: &curve::State,
    ) -> Result<(Priceability, U256, U256)> {
        let (value0, value1) = curve::value_balances(c)?;
        let key = spot_cache_key(c.ann, c.gamma, value0, value1);
        let (hit, status, d, live_spot_wad) = self.cached_spot_solve(&key);
        if hit {
            return Ok((status, d, live_spot_wad));
        }
        let (status, d, live_spot_wad) = curve::solve_d_and_spot(
            c.ann,
            c.gamma,
            value0,
            value1,
            self.solved_checkpoint(c.ann, c.gamma),
        )?;
        self.set_spot_cache(key, status, d, live_spot_wad);
        Ok((status, d, live_spot_wad))
    }

    /// Writes the transaction's spot cache (the four `SPOT_CACHE_*_TSLOT` words,
    /// UniPoolPairPriceEma.sol:63-70).
    ///
    /// port of UniPoolPairPriceEma._setSpotCache (UniPoolPairPriceEma.sol:1104).
    const fn set_spot_cache(
        &mut self,
        key: SpotKey,
        status: Priceability,
        d: U256,
        live_spot_wad: U256,
    ) {
        self.s.tx.spot_cache = Some(SpotCache { key, status, d, live_spot_wad });
    }

    /// Reads the spot cache: a hit only when it holds exactly `key`'s state. `(hit, status, d,
    /// liveSpotWad)`, the miss `(false, Priced, 0, 0)`.
    ///
    /// port of UniPoolPairPriceEma._cachedSpotSolve (UniPoolPairPriceEma.sol:1148).
    fn cached_spot_solve(&self, key: &SpotKey) -> (bool, Priceability, U256, U256) {
        crate::evm::protocol::unipool_v3::gas::spot_miss(self.s.tx.spot_cache.as_ref(), key);
        crate::evm::protocol::unipool_v3::gas::count(|work| &mut work.spot_lookups);
        // an empty cache holds the zero key, which no keccak256 of a preimage equals
        match &self.s.tx.spot_cache {
            Some(sc) if sc.key == *key => (true, sc.status, sc.d, sc.live_spot_wad),
            _ => (false, Priceability::Priced, U256::ZERO, U256::ZERO),
        }
    }
}
