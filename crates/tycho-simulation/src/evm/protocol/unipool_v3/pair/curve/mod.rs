// SPDX-License-Identifier: LicenseRef-Fynd-License-1.1
//! The pair's curve, Curve's two-coin "cryptoswap" (twocrypto-ng): `CryptoSwapMath`,
//! `UniPoolPairEffectiveState` and the part of `UniPoolPairPriceEma` that reads no storage.

mod basis;
mod cryptoswap;
mod cryptoswap_verified;
mod effective_state;
#[cfg(test)]
mod tests;
mod types;

pub(in crate::evm::protocol::unipool_v3) use basis::{
    apply_execution_basis, basis_in_domain, execution_pick, get_p_on_cached_d, solve_d_and_spot,
    spot_from_get_p, value_balances, walk_end_spot, walked_anchor,
};
pub(super) use cryptoswap::{
    get_dynamic_fee_pips, get_p, get_xcp, get_y_analytic, try_dy_at_y, try_get_d, try_get_dy,
    try_get_dy_on, try_get_y, try_get_y_analytic,
};
pub(super) use cryptoswap_verified::try_get_d_verified;
pub(super) use effective_state::{
    bracket_floor, bracket_hi, bracket_lo, canonical_point, solve_positioning, try_fast_canonical,
    try_fast_reconstruct,
};
pub(in crate::evm::protocol::unipool_v3) use types::*;
