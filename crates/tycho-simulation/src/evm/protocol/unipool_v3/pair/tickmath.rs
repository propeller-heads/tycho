// SPDX-License-Identifier: LicenseRef-Fynd-License-1.1
//! `TickMath` and `UniPoolPairTicks`: the price of a tick and the tick of a price, `price =
//! e^(tick·lnBase)`. An `int24` is an `i32`.

use super::{
    fixedpoint::{self, evm},
    revert::PANIC_OVERFLOW,
    Result, Revert, TickGrid, U256,
};

/// `TickMath.MAX_PRICE` (TickMath.sol:36), the highest price of every grid.
const MAX_PRICE: U256 = ruint::uint!(
    57815022151131386756303782211187007940748075867886491464141064982387492939866_U256
);

/// `TickMath.PRICE_DIVISOR` (TickMath.sol:33), `FixedPointMathLib.WAD`: the assembly's literal
/// `1000000000000000000`.
const PRICE_DIVISOR: U256 = fixedpoint::WAD;

/// `type(int24).min` and `type(int24).max`, the range an int24 operation is checked against.
const INT24_MIN: i64 = -(1 << 23);
const INT24_MAX: i64 = (1 << 23) - 1;

/// The int256 word of an `int24` (any `i32`): its two's complement sign-extended to 256 bits, as
/// Solidity widens an `int24` to `int256` (`tick * lnBase`, TickMath.sol:188) and as the EVM holds
/// an int24 on the stack.
fn int256(t: i32) -> U256 {
    let magnitude = U256::from(t.unsigned_abs());
    if t < 0 {
        magnitude.wrapping_neg()
    } else {
        magnitude
    }
}

/// An int24 result, or `Panic(0x11)` outside the int24 range.
fn int24(r: i64) -> Result<i32> {
    if (INT24_MIN..=INT24_MAX).contains(&r) {
        i32::try_from(r).map_err(|_outside| Revert::Panic(PANIC_OVERFLOW))
    } else {
        Err(Revert::Panic(PANIC_OVERFLOW))
    }
}

/// Solidity's checked int24 `a + b`.
fn add24(a: i32, b: i32) -> Result<i32> {
    int24(i64::from(a).wrapping_add(i64::from(b)))
}

/// Solidity's checked int24 `a - b`.
fn sub24(a: i32, b: i32) -> Result<i32> {
    int24(i64::from(a).wrapping_sub(i64::from(b)))
}

/// The explicit `int24(w)` of an `int256` word: its low 24 bits, sign-extended.
fn low24(w: U256) -> i32 {
    let [.., a, b, c] = w.to_be_bytes::<32>();
    i32::from_be_bytes([a, b, c, 0]) >> 8
}

/// The grid's lowest price, `PRICE_DIVISOR / lnBase` (the assembly's `div`: 0 for `lnBase` 0).
///
/// port of TickMath._minPrice (TickMath.sol:156): `div(1000000000000000000, and(grid,
/// 0xffffffffffffffff))`.
fn min_price(grid: TickGrid) -> U256 {
    evm::div(PRICE_DIVISOR, U256::from(grid.ln_base))
}

/// `e^(tick·lnBase)` (WAD), `tick` an int24.
///
/// port of TickMath._calcPriceAtTick (TickMath.sol:177).
pub(in crate::evm::protocol::unipool_v3) fn price_at_tick(
    tick: i32,
    grid: TickGrid,
) -> Result<U256> {
    // outside := or(sgt(tick, maxTick), slt(tick, minTick)); lnBase := and(grid,
    // 0xffffffffffffffff)
    let outside = tick > grid.max_tick || tick < grid.min_tick;
    let ln_base = U256::from(grid.ln_base);
    if outside {
        return Err(Revert::TickMathInvalidTick);
    }
    // price_ = uint256(FixedPointMathLib.expWad(tick * lnBase)): the int24 widened to int256, a
    // checked product
    fixedpoint::exp_wad(fixedpoint::smul(int256(tick), ln_base)?)
}

/// The tick of a price, `ln(price)/lnBase` rounded down (`TickMath.Rounding.Down`), within
/// `[minTick, maxTick]`.
///
/// port of TickMath._calcTickAtPrice (TickMath.sol:196).
pub(super) fn tick_at_price(price: U256, grid: TickGrid) -> Result<i32> {
    // lnBase (bits 0-63), minTick (bits 64-87), maxTick (bits 88-111); minPrice := div(1e18,
    // lnBase)
    let ln_base = U256::from(grid.ln_base);
    let (min_tick, max_tick) = (grid.min_tick, grid.max_tick);
    let min_price = evm::div(PRICE_DIVISOR, ln_base);
    if price < min_price || price > MAX_PRICE {
        return Err(Revert::TickMathInvalidPrice);
    }

    // int256 ln = FixedPointMathLib.lnWad(int256(price)): price <= MAX_PRICE < 2^255, the same word
    let ln = fixedpoint::ln_wad(price)?;

    // the initial floor estimate (the largest tick whose price is at most `price`)
    let mut tick = if !evm::is_neg(ln) {
        // int256 estimate = ln / lnBase: checked, truncating toward zero (the floor on this branch)
        let estimate = fixedpoint::sdiv(ln, ln_base)?;
        // tick_ = estimate > maxTick ? maxTick : int24(estimate)
        if evm::sgt(estimate, int256(max_tick)) {
            max_tick
        } else {
            low24(estimate)
        }
    } else {
        // int256 estimate = -int256(FixedPointMathLib.divUp(uint256(-ln), uint256(lnBase)))
        let q = fixedpoint::div_up(fixedpoint::neg(ln)?, ln_base)?;
        let estimate = fixedpoint::neg(q)?;
        // tick_ = estimate < minTick ? minTick : int24(estimate)
        if evm::slt(estimate, int256(min_tick)) {
            min_tick
        } else {
            low24(estimate)
        }
    };

    // lnWad's imprecision can leave the estimate one tick off either way: the neighbours' prices
    // settle it
    if exp_at(tick, ln_base)? > price {
        if tick > min_tick {
            tick = sub24(tick, 1)?;
        }
        return Ok(tick);
    }

    // the highest tick is never stepped past: a price at or above its price saturates there
    if tick == max_tick {
        return Ok(tick);
    }
    let next_price = exp_at(add24(tick, 1)?, ln_base)?;
    if next_price <= price {
        tick = add24(tick, 1)?;
    }
    Ok(tick)
}

/// `e^(tick·lnBase)`, unchecked against the grid's bounds: `tick` an int24 widened to int256,
/// `lnBase` its word.
///
/// port of TickMath._expAt (TickMath.sol:267).
fn exp_at(tick: i32, ln_base: U256) -> Result<U256> {
    // price_ = uint256(FixedPointMathLib.expWad(tick * lnBase)): a checked int256 product
    fixedpoint::exp_wad(fixedpoint::smul(int256(tick), ln_base)?)
}

/// The tick of a liquidation price on a loan side whose interest multiplier is
/// `interest_multiplier`: `maxTick` above `MAX_PRICE·RAY/M`, `minTick − 1` below the grid's lowest
/// price once scaled back by `M`, else `TickMath`'s tick of `price·M/RAY` (rounded up when
/// `round_up`). `yield_accumulator` is unused, as on chain (UniPoolPairTicks.sol:96).
///
/// port of UniPoolPairTicks._calcTickAtPrice (UniPoolPairTicks.sol:89).
pub(super) fn tick_at_price_adjusted(
    price: U256,
    interest_multiplier: U256,
    grid: TickGrid,
) -> Result<i32> {
    // if (price > TickMath.MAX_PRICE.fullMulDiv(RAY, interestMultiplier)) return
    // TickMath._maxTick(grid)
    if price > fixedpoint::full_mul_div(MAX_PRICE, fixedpoint::RAY, interest_multiplier)? {
        return Ok(grid.max_tick);
    }
    // the price scaled back up by M, rounded as the tick will be
    let unadjusted_price = fixedpoint::full_mul_div(price, interest_multiplier, fixedpoint::RAY)?;
    // if (unadjustedPrice < TickMath._minPrice(grid)) return TickMath._minTick(grid) - 1: a checked
    // int24 step
    if unadjusted_price < min_price(grid) {
        return sub24(grid.min_tick, 1);
    }
    tick_at_price(unadjusted_price, grid)
}
