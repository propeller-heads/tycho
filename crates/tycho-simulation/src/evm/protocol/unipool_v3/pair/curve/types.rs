// SPDX-License-Identifier: LicenseRef-Fynd-License-1.1
//! The curve's domain (`CryptoSwapConstants.sol`) and the structs its functions share.

use ruint::uint;
use serde::{Deserialize, Serialize};

use super::super::U256;

/// The factor A is pre-multiplied by: `ann = A·4·A_MULTIPLIER` (CryptoSwapConstants.sol:11).
pub(super) const A_MULTIPLIER: U256 = uint!(10000_U256);
/// The minimum `ann`, `4·A_MULTIPLIER/10` (CryptoSwapConstants.sol:14).
pub(super) const MIN_A: U256 = uint!(4000_U256);
/// The maximum `ann`, `4·A_MULTIPLIER·10_000` (CryptoSwapConstants.sol:16).
pub(super) const MAX_A: U256 = uint!(400000000_U256);
/// The minimum gamma, 1e10 (CryptoSwapConstants.sol:19).
pub(super) const MIN_GAMMA: U256 = uint!(10000000000_U256);
/// The gamma above which `get_y`'s drift limit tightens, 2e16 (CryptoSwapConstants.sol:21).
pub(super) const MAX_GAMMA_SMALL: U256 = uint!(20000000000000000_U256);
/// The maximum gamma, 2e17 (CryptoSwapConstants.sol:23).
pub(super) const MAX_GAMMA: U256 = uint!(200000000000000000_U256);
/// The minimum invariant, 1e17 (CryptoSwapConstants.sol:26).
pub(in crate::evm::protocol::unipool_v3::pair) const MIN_D: U256 = uint!(100000000000000000_U256);
/// The maximum invariant, 1e33 (CryptoSwapConstants.sol:28).
pub(in crate::evm::protocol::unipool_v3::pair) const MAX_D: U256 =
    uint!(1000000000000000000000000000000000_U256);
/// The minimum largest balance, 1e9 (CryptoSwapConstants.sol:30).
pub(in crate::evm::protocol::unipool_v3::pair) const MIN_X: U256 = uint!(1000000000_U256);
/// The maximum largest balance, 1e33 (CryptoSwapConstants.sol:32).
pub(in crate::evm::protocol::unipool_v3::pair) const MAX_X: U256 =
    uint!(1000000000000000000000000000000000_U256);
/// The minimum balance ratio `x_small·WAD/x_large`, 1e14 (CryptoSwapConstants.sol:34).
pub(in crate::evm::protocol::unipool_v3::pair) const MIN_X_RATIO: U256 =
    uint!(100000000000000_U256);
/// The Newton iteration cap of every cold solve (CryptoSwapConstants.sol:42).
pub(super) const MAX_ITER: usize = 255;
/// The iteration cap of a warm-seeded attempt (CryptoSwapConstants.sol:45).
pub(super) const SEEDED_MAX_ITER: usize = 16;

/// `CryptoSwapMath.CurveState` (CryptoSwapMath.sol:72): a 2-coin curve in raw token units plus its
/// parameters. `d` is the cached invariant; the legs that must price on a fresh one re-solve it.
#[derive(Clone, Copy, Debug, Default)]
pub(in crate::evm::protocol::unipool_v3) struct State {
    /// `A·4·A_MULTIPLIER`.
    pub(in crate::evm::protocol::unipool_v3::pair) ann: U256,
    /// Gamma (WAD).
    pub(in crate::evm::protocol::unipool_v3::pair) gamma: U256,
    /// Coin 0 per coin 1 (WAD).
    pub(in crate::evm::protocol::unipool_v3::pair) price_scale: U256,
    /// The cached invariant (WAD value unit).
    pub(in crate::evm::protocol::unipool_v3::pair) d: U256,
    /// `10^(18 − decimals0)`.
    pub(in crate::evm::protocol::unipool_v3::pair) precision0: U256,
    /// `10^(18 − decimals1)`.
    pub(in crate::evm::protocol::unipool_v3::pair) precision1: U256,
    /// Raw reserve of coin 0.
    pub(in crate::evm::protocol::unipool_v3::pair) reserve0: U256,
    /// Raw reserve of coin 1.
    pub(in crate::evm::protocol::unipool_v3::pair) reserve1: U256,
}

/// `UniPoolPairEffectiveState.Bracket` (UniPoolPairEffectiveState.sol:98): the reconstruction
/// root-find's moving `[lo, hi]` on `x0`, with its endpoint prices, secant weights and `get_y`
/// seeds.
#[derive(Clone, Copy, Debug, Default)]
pub(in crate::evm::protocol::unipool_v3::pair) struct Bracket {
    /// The bracket floor (value-unit `x0`).
    pub(in crate::evm::protocol::unipool_v3::pair) lo: U256,
    /// The bracket ceiling (value-unit `x0`).
    pub(in crate::evm::protocol::unipool_v3::pair) hi: U256,
    /// `get_p(lo)`.
    pub(in crate::evm::protocol::unipool_v3::pair) p_lo: U256,
    /// `get_p(hi)`.
    pub(in crate::evm::protocol::unipool_v3::pair) p_hi: U256,
    /// The lo side's secant weight.
    pub(super) f_lo: U256,
    /// The hi side's secant weight.
    pub(super) f_hi: U256,
    /// The endpoint the last step replaced: 0 none, 1 lo, 2 hi.
    pub(super) side: u64,
    /// `get_y(lo)` when known, else 0.
    pub(in crate::evm::protocol::unipool_v3::pair) y_lo: U256,
    /// `get_y(hi)` when known, else 0.
    pub(in crate::evm::protocol::unipool_v3::pair) y_hi: U256,
}

/// `UniPoolPairPriceEma.Priceability`: how a solve of the curve's balances classified them.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
pub(in crate::evm::protocol::unipool_v3) enum Priceability {
    /// D solved inside the domain, the spot is defined.
    #[default]
    Priced,
    /// Relative balance geometry outside the solve's acceptance (a drain, with an orientation).
    OutOfRatio,
    /// Absolute scale outside `[MIN_X, MAX_X]` or `[MIN_D, MAX_D]` (no drain orientation).
    OutOfBounds,
}
