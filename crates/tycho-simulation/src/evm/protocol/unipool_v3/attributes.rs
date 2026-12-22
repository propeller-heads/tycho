//! The state attributes of the `ethereum-unipool-v3` Substreams package, decoded into [`State`].
//!
//! An attribute holds one storage field's bytes as stored: big-endian, two's complement for a
//! signed field. Names:
//!
//! - pair scalars: their snake-case Solidity name (`price_scale`, `tick_grid/min_tick`);
//! - token side `i`: `token{i}/{field}`;
//! - order tick: `exec{i}/{tick}/populated`, `exec{i}/{tick}/{lent,dead}/{field}`;
//! - loan tick: `loans{i}/{tick}/{field}`;
//! - liquidity cell: `cells/{tick}/{field}`.
//!
//! The package creates and deletes all of a tick's attributes together. An attribute this version
//! does not read, of a family it does not know or naming no field of its entity, sets and deletes
//! nothing, so a later package can add one.

use std::collections::HashMap;

use tycho_common::{simulation::errors::TransitionError, Bytes};

use super::pair::{Address, FlipCell, LoanTick, Pair, State, SubBucket, Token, U256};
use crate::protocol::errors::InvalidSnapshotError;

/// A malformed attribute.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct AttributeError(String);

impl From<AttributeError> for TransitionError {
    fn from(error: AttributeError) -> Self {
        TransitionError::DecodeError(error.0)
    }
}

impl From<AttributeError> for InvalidSnapshotError {
    fn from(error: AttributeError) -> Self {
        InvalidSnapshotError::ValueError(error.0)
    }
}

/// A storage field, read from its bytes; `None` when they do not fit it.
trait Field: Sized {
    fn read(value: &[u8]) -> Option<Self>;
}

impl Field for U256 {
    fn read(value: &[u8]) -> Option<Self> {
        U256::try_from_be_slice(value)
    }
}

macro_rules! unsigned {
    ($($integer:ty),*) => {$(
        impl Field for $integer {
            fn read(value: &[u8]) -> Option<Self> {
                U256::try_from_be_slice(value)?.try_into().ok()
            }
        }
    )*};
}
unsigned!(u8, u16, u32, u64);

/// An `int24`.
impl Field for i32 {
    fn read(value: &[u8]) -> Option<Self> {
        let [a, b, c] = value.try_into().ok()?;
        Some(i32::from_be_bytes([a, b, c, 0]) >> 8)
    }
}

impl Field for bool {
    fn read(value: &[u8]) -> Option<Self> {
        match value {
            [0] => Some(false),
            [1] => Some(true),
            _ => None,
        }
    }
}

impl Field for Address {
    fn read(value: &[u8]) -> Option<Self> {
        value.try_into().ok()
    }
}

/// Declares the attributes of an entity, and how each sets its field.
macro_rules! attributes {
    ($names:ident, $set:ident, $entity:ty, {
        $($name:literal => $($field:ident).+,)*
    }) => {
        pub(super) const $names: &[&str] = &[$($name),*];

        /// Sets the field `name` names, if any; `None` when the value does not fit it.
        fn $set(entity: &mut $entity, name: &str, value: &[u8]) -> Option<()> {
            match name {
                $($name => entity.$($field).+ = Field::read(value)?,)*
                _ => {}
            }
            Some(())
        }
    };
}

attributes!(PAIR_ATTRIBUTES, set_pair, Pair, {
    "maker_fee_lent_pips" => maker_fee_lent_pips,
    "maker_fee_non_lent_pips" => maker_fee_non_lent_pips,
    "precision0" => precision0,
    "precision1" => precision1,
    "borrow_limit_bps" => borrow_limit_bps,
    "lend_borrow_bps" => lend_borrow_bps,
    "swap_fee_gamma" => swap_fee_gamma,
    "swap_price_tolerance_bps" => swap_price_tolerance_bps,
    "max_fill_ticks" => max_fill_ticks,
    "invariant_d_ann" => invariant_d_ann,
    "invariant_d_gamma" => invariant_d_gamma,
    "lp_swap_fee_pips" => lp_swap_fee_pips,
    "lp_swap_out_fee_pips" => lp_swap_out_fee_pips,
    "protocol_swap_fee_pips" => protocol_swap_fee_pips,
    "utilization_fee_max_pips" => utilization_fee_max_pips,
    "utilization_kink_bps" => utilization_kink_bps,
    "future_ann" => future_ann,
    "future_gamma" => future_gamma,
    "future_a_gamma_time" => future_a_gamma_time,
    "price_decay" => price_decay,
    "price_timestamp" => price_timestamp,
    "last_step_timestamp" => last_step_timestamp,
    "ma_time" => ma_time,
    "allowed_extra_profit" => allowed_extra_profit,
    "adjustment_step" => adjustment_step,
    "initial_ann" => initial_ann,
    "initial_gamma" => initial_gamma,
    "initial_a_gamma_time" => initial_a_gamma_time,
    "price_scale" => price_scale,
    "invariant_d" => invariant_d,
    "price_oracle" => price_oracle,
    "last_prices" => last_prices,
    "xcp_profit" => xcp_profit,
    "virtual_price" => virtual_price,
    "price_buy" => price_buy,
    "price_sell" => price_sell,
    "min_token_amount0" => min_token_amount0,
    "min_token_amount1" => min_token_amount1,
    "last_update_timestamp" => last_update_timestamp,
    "paused_mask" => paused_mask,
    "tick_grid/ln_base" => tick_grid.ln_base,
    "tick_grid/min_tick" => tick_grid.min_tick,
    "tick_grid/max_tick" => tick_grid.max_tick,
    "lp_supply" => lp_supply,
    "surplus_advance0" => surplus_advance0,
    "surplus_advance1" => surplus_advance1,
});

attributes!(TOKEN_ATTRIBUTES, set_token, Token, {
    "token_address" => token_address,
    "protocol_interest_fee_pips" => protocol_interest_fee_pips,
    "optimal_point_bps" => optimal_point_bps,
    "lend_factor_bps" => lend_factor_bps,
    "interest_rate_base_bps" => interest_rate_base_bps,
    "interest_rate_optimal_bps" => interest_rate_optimal_bps,
    "interest_rate_add_bps" => interest_rate_add_bps,
    "lowest_tick" => lowest_tick,
    "pricing_reserve" => pricing_reserve,
    "surplus_advanced" => surplus_advanced,
    "protocol_fees_accumulated" => protocol_fees_accumulated,
    "unrealized_interest_cut" => unrealized_interest_cut,
    "interest_multiplier" => interest_multiplier,
    "interest_cut_fraction" => interest_cut_fraction,
    "scaled_borrow" => scaled_borrow,
    "total_borrowed" => total_borrowed,
    "fronted_yield" => fronted_yield,
    "supply_index" => supply_index,
    "reserve_dust_fraction" => reserve_dust_fraction,
    "total_supply_shares" => total_supply_shares,
    "reserve_shares" => reserve_shares,
    "reserve_dust" => reserve_dust,
    "supply_balance" => supply_balance,
    "lent_collat_total" => lent_collat_total,
    "collateral_balance" => collateral_balance,
    "lent_order_total" => lent_order_total,
    "order_balance" => order_balance,
    "fill_claims_owed" => fill_claims_owed,
});

attributes!(ORDERS_ATTRIBUTES, set_orders, SubBucket, {
    "version" => version,
    "tag" => tag,
    "order_norm_shares" => bucket.order_norm_shares,
    "remaining_factor" => bucket.remaining_factor,
    "count" => bucket.count,
    "scale" => bucket.scale,
    "output_owed" => bucket.output_owed,
    "filled_yield_value" => bucket.filled_yield_value,
    "order_fixed_norm" => bucket.order_fixed_norm,
    "resting_shares" => bucket.resting_shares,
    "order_yield_principal_norm" => bucket.order_yield_principal_norm,
    "pot_norm" => bucket.pot_norm,
    "yield_fill_acc" => bucket.yield_fill_acc,
});

attributes!(LOAN_ATTRIBUTES, set_loan, LoanTick, {
    "populated" => populated,
    "version" => version,
    "loans" => data.loans,
    "scaled_debt" => data.scaled_debt,
    "amount" => data.amount,
    "collateral" => data.collateral,
    "lent_collateral" => data.lent_collateral,
    "collateral_shares" => data.collateral_shares,
});

attributes!(CELL_ATTRIBUTES, set_cell, FlipCell, {
    "idle0" => idle0,
    "idle1" => idle1,
});

/// The entity an attribute belongs to, and the field it names.
#[derive(Debug, PartialEq, Eq)]
enum Target<'a> {
    Pair(&'a str),
    Token(usize, &'a str),
    Orders(usize, i32, OrdersField<'a>),
    Loans(usize, i32, &'a str),
    Cell(i32, &'a str),
}

/// A field of an order tick: its bit, or a field of its lent or of its dead orders.
#[derive(Debug, PartialEq, Eq)]
enum OrdersField<'a> {
    Populated,
    Lent(&'a str),
    Dead(&'a str),
}

/// `None` for a name this version does not read: of no family it knows, or naming no field of its
/// entity.
fn target(name: &str) -> Option<Target<'_>> {
    if let Some(field) = known(PAIR_ATTRIBUTES, name) {
        return Some(Target::Pair(field));
    }
    let (family, rest) = name.split_once('/')?;
    let token = |side| Some(Target::Token(side, known(TOKEN_ATTRIBUTES, rest)?));
    let orders = |side| {
        let (tick, field) = at_tick(rest)?;
        let field = match field.split_once('/') {
            None => (field == "populated").then_some(OrdersField::Populated)?,
            Some(("lent", field)) => OrdersField::Lent(known(ORDERS_ATTRIBUTES, field)?),
            Some(("dead", field)) => OrdersField::Dead(known(ORDERS_ATTRIBUTES, field)?),
            Some(_) => return None,
        };
        Some(Target::Orders(side, tick, field))
    };
    let loans = |side| {
        let (tick, field) = at_tick(rest)?;
        Some(Target::Loans(side, tick, known(LOAN_ATTRIBUTES, field)?))
    };
    match family {
        "token0" => token(0),
        "token1" => token(1),
        "exec0" => orders(0),
        "exec1" => orders(1),
        "loans0" => loans(0),
        "loans1" => loans(1),
        "cells" => {
            let (tick, field) = at_tick(rest)?;
            Some(Target::Cell(tick, known(CELL_ATTRIBUTES, field)?))
        }
        _ => None,
    }
}

/// The tick and the rest of `{tick}/{field}`.
fn at_tick(name: &str) -> Option<(i32, &str)> {
    let (tick, field) = name.split_once('/')?;
    Some((tick.parse().ok()?, field))
}

/// `field` if `fields` lists it.
fn known<'a>(fields: &[&str], field: &'a str) -> Option<&'a str> {
    fields.contains(&field).then_some(field)
}

/// Whether `apply` sets a field for the attribute `name`.
#[cfg(test)]
pub(super) fn is_read(name: &str) -> bool {
    target(name).is_some()
}

/// Sets the field an attribute names; an attribute this version does not know sets none.
pub(super) fn apply(state: &mut State, name: &str, value: &[u8]) -> Result<(), AttributeError> {
    let Some(target) = target(name) else { return Ok(()) };
    let set = match target {
        Target::Pair(field) => set_pair(&mut state.pair, field, value),
        // the one signed field wider than 64 bits, held as its 256-bit word
        Target::Token(side, "fronted_yield") => i128_word(value).map(|word| {
            state.token[side].fronted_yield = word;
        }),
        Target::Token(side, field) => set_token(&mut state.token[side], field, value),
        Target::Orders(side, tick, field) => {
            let orders = state.exec[side].tick_mut(tick);
            match field {
                OrdersField::Populated => {
                    bool::read(value).map(|populated| orders.populated = populated)
                }
                OrdersField::Lent(field) => set_orders(&mut orders.lent, field, value),
                OrdersField::Dead(field) => set_orders(&mut orders.dead, field, value),
            }
        }
        Target::Loans(side, tick, field) => {
            set_loan(state.loans[side].tick_mut(tick), field, value)
        }
        Target::Cell(tick, field) => set_cell(state.cell_mut(tick), field, value),
    };
    set.ok_or_else(|| AttributeError(format!("{name}: 0x{} does not fit it", hex::encode(value))))
}

fn i128_word(value: &[u8]) -> Option<U256> {
    let value = i128::from_be_bytes(value.try_into().ok()?);
    let word = U256::from(value.unsigned_abs());
    Some(if value < 0 { word.wrapping_neg() } else { word })
}

/// Sets the pair's balance of each token `balances` holds.
pub(super) fn apply_balances(
    state: &mut State,
    balances: &HashMap<Bytes, Bytes>,
) -> Result<(), AttributeError> {
    for token in &mut state.token {
        if let Some(balance) = balances.get(&Bytes::from(token.token_address.to_vec())) {
            token.balance_of = U256::try_from_be_slice(balance)
                .ok_or_else(|| AttributeError(format!("balance {balance} is not a uint256")))?;
        }
    }
    Ok(())
}

/// Removes the tick a deleted attribute this version reads belongs to: its others are deleted with
/// it.
pub(super) fn delete(state: &mut State, name: &str) {
    match target(name) {
        Some(Target::Orders(side, tick, _)) => state.exec[side]
            .ticks
            .retain(|t| t.tick != tick),
        Some(Target::Loans(side, tick, _)) => state.loans[side]
            .ticks
            .retain(|t| t.tick != tick),
        Some(Target::Cell(tick, _)) => state.cells.retain(|c| c.tick != tick),
        Some(Target::Pair(_) | Target::Token(..)) | None => {}
    }
}
