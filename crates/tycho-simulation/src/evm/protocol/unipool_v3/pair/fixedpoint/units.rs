// SPDX-License-Identifier: LicenseRef-Fynd-License-1.1
//! The shared fixed-point units of `UniPoolConstants.sol`, transcribed.

use ruint::uint;

use super::super::U256;

/// 1e18, the fixed-point one of the curve, price and LP math (UniPoolConstants.sol:9).
pub(in crate::evm::protocol::unipool_v3::pair) const WAD: U256 = uint!(1000000000000000000_U256);
/// 1e27, the one of interest multipliers, supply indices and rates (UniPoolConstants.sol:11).
pub(in crate::evm::protocol::unipool_v3::pair) const RAY: U256 =
    uint!(1000000000000000000000000000_U256);
/// 1e4, the basis-point divisor (UniPoolConstants.sol:13).
pub(in crate::evm::protocol::unipool_v3::pair) const BPS: U256 = uint!(10000_U256);
/// RAY / BPS = 1e23 (UniPoolConstants.sol:15).
pub(in crate::evm::protocol::unipool_v3::pair) const BPS_TO_RAY: U256 =
    uint!(100000000000000000000000_U256);
/// 1e6, the divisor of every fee (UniPoolConstants.sol:19).
pub(in crate::evm::protocol::unipool_v3::pair) const PIPS: U256 = uint!(1000000_U256);
/// 1e39, the reward-debt accumulators' scale (UniPoolConstants.sol:23).
pub(in crate::evm::protocol::unipool_v3::pair) const ACC_SCALE: U256 =
    uint!(1000000000000000000000000000000000000000_U256);
/// 1e21, the protocol interest cut remainder's scale (UniPoolConstants.sol:25).
pub(in crate::evm::protocol::unipool_v3::pair) const CUT_FRACTION_SCALE: U256 =
    uint!(1000000000000000000000_U256);

pub(in crate::evm::protocol::unipool_v3::pair) const MAX_UINT128: U256 =
    U256::from_limbs([u64::MAX, u64::MAX, 0, 0]);
pub(in crate::evm::protocol::unipool_v3::pair) const MAX_UINT160: U256 =
    U256::from_limbs([u64::MAX, u64::MAX, 0xffff_ffff, 0]);
