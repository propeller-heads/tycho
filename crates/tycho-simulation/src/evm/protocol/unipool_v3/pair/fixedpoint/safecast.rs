// SPDX-License-Identifier: LicenseRef-Fynd-License-1.1
//! solady 0.1.17 `SafeCastLib` (`SafeCastLib.sol`): a narrowing cast that does not fit reverts with
//! `Overflow()`.

use super::{
    super::{Result, Revert, U256},
    evm,
};

/// The word's low 64 bits when the word is below `2^bits` (`bits` at most 64).
fn below(x: U256, bits: u32) -> Option<u64> {
    let [low, l1, l2, l3] = x.into_limbs();
    let fits = l1 == 0 && l2 == 0 && l3 == 0 && (bits == 64 || low >> bits == 0);
    fits.then_some(low)
}

/// `x` when below 2^128, else `Overflow()`.
///
/// port of SafeCastLib.toUint128 (SafeCastLib.sol:111): `if (x >= 1 << 128) _revertOverflow()`.
pub(in crate::evm::protocol::unipool_v3::pair) fn to_uint128(x: U256) -> Result<U256> {
    let [_, _, l2, l3] = x.into_limbs();
    if l2 != 0 || l3 != 0 {
        return Err(Revert::Overflow);
    }
    Ok(x)
}

/// `x` when below 2^64, else `Overflow()`.
///
/// port of SafeCastLib.toUint64 (SafeCastLib.sol:63).
pub(in crate::evm::protocol::unipool_v3::pair) fn to_uint64(x: U256) -> Result<u64> {
    below(x, 64).ok_or(Revert::Overflow)
}

/// `x` when below 2^40, else `Overflow()`.
///
/// port of SafeCastLib.toUint40 (SafeCastLib.sol:45).
pub(in crate::evm::protocol::unipool_v3::pair) fn to_uint40(x: U256) -> Result<u64> {
    below(x, 40).ok_or(Revert::Overflow)
}

/// `x` when below 2^24, else `Overflow()`.
///
/// port of SafeCastLib.toUint24 (SafeCastLib.sol:33).
pub(in crate::evm::protocol::unipool_v3::pair) fn to_uint24(x: U256) -> Result<u32> {
    below(x, 24)
        .and_then(|v| u32::try_from(v).ok())
        .ok_or(Revert::Overflow)
}

/// `x` when below 2^16, else `Overflow()`.
///
/// port of SafeCastLib.toUint16 (SafeCastLib.sol:27): `if (x >= 1 << 16) _revertOverflow()`, one
/// check, as the source (ruint's `TryFrom<U256> for u16` refuses exactly the words of 2^16 or
/// more).
pub(in crate::evm::protocol::unipool_v3::pair) fn to_uint16(x: U256) -> Result<u16> {
    below(x, 16)
        .and_then(|v| u16::try_from(v).ok())
        .ok_or(Revert::Overflow)
}

/// `x` when below 2^255 (a non-negative int256), else `Overflow()`.
///
/// port of SafeCastLib.toInt256(uint256) (SafeCastLib.sol:649): `if (int256(x) >= 0) return
/// int256(x)`.
pub(in crate::evm::protocol::unipool_v3::pair) fn to_int256(x: U256) -> Result<U256> {
    if evm::is_neg(x) {
        return Err(Revert::Overflow);
    }
    Ok(x)
}

/// The int256 word `x` when non-negative, else `Overflow()`.
///
/// port of SafeCastLib.toUint256(int256) (SafeCastLib.sol:655): `if (x >= 0) return uint256(x)`.
pub(in crate::evm::protocol::unipool_v3::pair) fn to_uint256(x: U256) -> Result<U256> {
    if evm::is_neg(x) {
        return Err(Revert::Overflow);
    }
    Ok(x)
}

/// The int256 word `x` when in `[−2^127, 2^127)`, else `Overflow()`; the result stays a
/// sign-extended int256 word.
///
/// port of SafeCastLib.toInt128(int256) (SafeCastLib.sol:331):
/// `if (((1 << 127) + uint256(x)) >> 128 == uint256(0)) return int128(x)`, unchecked.
pub(in crate::evm::protocol::unipool_v3::pair) fn to_int128(x: U256) -> Result<U256> {
    let t = evm::add(U256::from_limbs([0, 0x8000_0000_0000_0000, 0, 0]), x);
    if !evm::shr_u(128, t).is_zero() {
        return Err(Revert::Overflow);
    }
    Ok(x)
}
