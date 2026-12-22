// SPDX-License-Identifier: LicenseRef-Fynd-License-1.1
//! The lending ticks of `UniPoolPairPriceEma`: the tick up to which each side's loans are due.

use super::{
    curve::Priceability,
    fixedpoint::{self as fp, WAD},
    price_ema::{spot_of, CurveSolve},
    tickmath, Call, Result, TickGrid, U256,
};

/// `type(int24).max`: a side's `lowestTick` while it has no loan (UniPoolPairState._hasLoans,
/// UniPoolPairState.sol:720), and `_findLowestTick`'s answer when no tick is populated (:709).
pub(super) const INT24_MAX: i32 = (1 << 23) - 1;

/// `type(int24).min`: the lending tick of a side not priced (UniPoolPairPriceEma._lendingTicks,
/// UniPoolPairPriceEma.sol:835).
pub(super) const INT24_MIN: i32 = -(1 << 23);

/// The loan's lending price (WAD), the borrower-favoring pick of a band anchor against the live
/// spot: its WAD reciprocal rounded up for a token0 loan (`2^256 − 1` on a zero pick).
///
/// port of UniPoolPairPriceEma._lendingPriceCore (UniPoolPairPriceEma.sol:207).
fn lending_price_core(
    live_spot: U256,
    price_buy: U256,
    price_sell: U256,
    is_token0_borrowed: bool,
) -> Result<U256> {
    if is_token0_borrowed {
        let spot = fp::max(price_buy, live_spot);
        if spot.is_zero() {
            return Ok(U256::MAX);
        }
        return fp::full_mul_div_up(WAD, WAD, spot);
    }
    Ok(fp::min(price_sell, live_spot))
}

/// One side's lending tick: the tick of its borrower-favoring lending price (the band alone unless
/// `Priced`), net of its interest multiplier, rounded down.
///
/// port of UniPoolPairPriceEma._lendingTick (UniPoolPairPriceEma.sol:854).
fn lending_tick(
    is_token0: bool,
    status: Priceability,
    live_spot: U256,
    price_buy: U256,
    price_sell: U256,
    multiplier: U256,
    grid: TickGrid,
) -> Result<i32> {
    // _bandOnlyLendingPrice: the band edge the pick would choose stands for a missing spot
    let band_edge = if is_token0 { price_buy } else { price_sell };
    let spot = if status == Priceability::Priced { live_spot } else { band_edge };
    let lending_price = lending_price_core(spot, price_buy, price_sell, is_token0)?;
    tickmath::tick_at_price_adjusted(lending_price, multiplier, grid)
}

impl Call<'_> {
    /// Solves the committed reserves into the spot cache (a cache holding them is kept), then
    /// prices each requested side's lending tick off that solve: `(status, tick0, tick1)`. A zero
    /// multiplier skips its side.
    ///
    /// port of UniPoolPairPriceEma.cacheCommittedLendingTicks (UniPoolPairPriceEma.sol:519).
    pub(super) fn cache_committed_lending_ticks(
        &mut self,
        multiplier0: U256,
        multiplier1: U256,
    ) -> Result<(Priceability, i32, i32)> {
        let c = self.curve_from_storage()?;
        let (status, _, live_spot_wad) = self.solve_committed_cached(&c)?;
        let (status, live_spot) = spot_of(status, live_spot_wad, c.price_scale, true)?;
        let (tick0, tick1) = self.lending_ticks_of(status, live_spot, multiplier0, multiplier1)?;
        Ok((status, tick0, tick1))
    }

    /// Each requested side's lending tick at the given pricing reserves (committed or projected),
    /// off one raw solve served from the spot cache when it holds that state: `(status, tick0,
    /// tick1, solve)`, the solve's key set only when it ran cold.
    ///
    /// port of UniPoolPairPriceEma.lendingTicks (UniPoolPairPriceEma.sol:544).
    pub(super) fn lending_ticks(
        &self,
        reserve0: U256,
        reserve1: U256,
        multiplier0: U256,
        multiplier1: U256,
    ) -> Result<(Priceability, i32, i32, CurveSolve)> {
        // the given reserves, NOT storage: they may be a projection
        let solve = self.projected_solve(reserve0, reserve1)?;
        let (status, live_spot) =
            spot_of(solve.status, solve.live_spot_wad, self.s.pair.price_scale, true)?;
        let (tick0, tick1) = self.lending_ticks_of(status, live_spot, multiplier0, multiplier1)?;
        Ok((status, tick0, tick1, solve))
    }

    /// Each requested side's lending tick off a solve's classification, at the band `updateState`
    /// leaves at this block: [`INT24_MIN`] for a skipped side, both on `OutOfRatio`.
    ///
    /// port of UniPoolPairPriceEma._lendingTicks (UniPoolPairPriceEma.sol:828).
    fn lending_ticks_of(
        &self,
        status: Priceability,
        live_spot: U256,
        multiplier0: U256,
        multiplier1: U256,
    ) -> Result<(i32, i32)> {
        let (mut tick0, mut tick1) = (INT24_MIN, INT24_MIN);
        // a drained curve carries an orientation, not a price
        if status == Priceability::OutOfRatio {
            return Ok((tick0, tick1));
        }
        let (price_buy, price_sell) = self.preview_band()?;
        let grid = self.s.pair.tick_grid;
        if !multiplier0.is_zero() {
            tick0 =
                lending_tick(true, status, live_spot, price_buy, price_sell, multiplier0, grid)?;
        }
        if !multiplier1.is_zero() {
            tick1 =
                lending_tick(false, status, live_spot, price_buy, price_sell, multiplier1, grid)?;
        }
        Ok((tick0, tick1))
    }
}
