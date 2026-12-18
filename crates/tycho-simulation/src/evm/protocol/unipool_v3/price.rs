//! The price the pair charges at the smallest size, fee included: the spot price.

use super::pair::{
    curve::walk_end_spot,
    sweep::{Ctx, OrderFill, Pass},
    tickmath::price_at_tick,
    Call, Result, Revert, Side, State, U256,
};

/// The price of the smallest swap that takes token0 out (`is_token0_out`) or token1 out, at
/// `timestamp`: token0 for one whole token1 (WAD) before the fee, and the fee on the input, in
/// millionths.
///
/// The steps are the swap's own (`UniPoolPairSwap._swap`), on a copy of the state: its preamble,
/// its fee, then the better of the two prices it fills at first, the best resting order it can
/// deliver and the curve's.
///
/// # Errors
///
/// The pair's revert when it refuses to trade this way, [`Revert::OutputNotHeld`] when it holds
/// nothing to pay out.
pub(super) fn marginal_price(
    state: &State,
    is_token0_out: bool,
    timestamp: u64,
) -> Result<(U256, u32)> {
    let (price, _) = state.call(timestamp, |x| {
        x.require_not_paused()?;
        x.stabilize_entry_fenced_out(is_token0_out)?;
        let fee_pips = x.swap_fee_pips(is_token0_out, U256::ONE)?;
        let price = first_fill_price(x, is_token0_out)?;
        if x.token(Side::of(is_token0_out))
            .balance_of
            .is_zero()
        {
            return Err(Revert::OutputNotHeld);
        }
        Ok((price, fee_pips))
    })?;
    Ok(price)
}

/// The price of a swap's first fill: the best order that fills at a better price than the curve's,
/// or the curve's. The orders and the curve's starting point are those of `UniPoolPairSweep.sweep`.
fn first_fill_price(x: &Call<'_>, is_token0_out: bool) -> Result<U256> {
    let out = Side::of(is_token0_out);
    let (mut ctx, mut pass, mut ticks) = (Ctx::default(), Pass::default(), Vec::new());
    let orders =
        x.prepare_pass(out, is_token0_out, U256::from(u128::MAX), &mut ctx, &mut pass, &mut ticks)?;
    let curve = walk_end_spot(&pass.curve, is_token0_out)?;
    if orders == 0 || !x.prepare_delivery_budgets(out, &mut ctx, &mut pass)? {
        return Ok(curve);
    }
    for tick in ticks {
        let order = price_at_tick(tick, ctx.grid)?;
        let beats_the_curve = if is_token0_out { order > curve } else { order < curve };
        if !beats_the_curve {
            break;
        }
        for is_lent in [false, true] {
            let (fill, _) = x.price_sub_bucket(
                &ctx,
                out,
                tick,
                order,
                &pass,
                is_lent,
                &mut OrderFill::default(),
            )?;
            if fill.filled {
                return Ok(order);
            }
        }
    }
    Ok(curve)
}
