// SPDX-License-Identifier: LicenseRef-Fynd-License-1.1
//! The arithmetic the pair's contracts compute in: Solidity 0.8's checked operators, the
//! `unchecked` and assembly ones (`evm`), solady 0.1.17's `FixedPointMathLib` and `SafeCastLib`,
//! and the pair's `MathUtils`. Each rounds and reverts as its Solidity counterpart does.

mod basic;
mod checked;
pub(super) mod evm;
mod exp;
mod muldiv;
mod roots;
mod safecast;
mod units;

pub(super) use basic::{dist, log2, max, min, saturating_add, saturating_mul, zero_floor_sub};
pub(super) use checked::{
    add, add128, add_u, div, div_u, mul, neg, rem, sadd, sdiv, sgt, slt, smul, ssub, sub,
};
pub(super) use exp::{exp_wad, ln_wad};
pub(super) use muldiv::{
    div_up, full_mul_div, full_mul_div_up, mul_div_unchecked, mul_div_up, raw_sub128,
};
pub(super) use roots::{cbrt_wad, sqrt, sqrt_wad};
pub(super) use safecast::{
    to_int128, to_int256, to_uint128, to_uint16, to_uint24, to_uint256, to_uint40, to_uint64,
};
pub(super) use units::*;
