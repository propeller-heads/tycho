//! The pair's storage layout: the compiler's `storageLayout` of `IUniPoolPairCore.Storage` for the
//! implementation `0xe9a6bec51b484f5eb55b0528616e4378fa3080d7`.
//!
//! Slots are relative to the ERC-7201 namespace [`STORAGE_MAIN`]. A field's `offset` is counted in
//! bytes from the least significant end of its slot, as the compiler counts it. Mapping values sit
//! at `keccak256(key . base)` with the key ABI-encoded to 32 bytes (an `int24` sign-extended).

use hex_literal::hex;
use tiny_keccak::{Hasher, Keccak};

/// A storage slot or word, big-endian.
pub type Word = [u8; 32];

/// `UniPoolPairUtils.STORAGE_MAIN`:
/// `keccak256(abi.encode(uint256(keccak256("UniPoolPair.storage.main")) - 1)) & ~0xff`.
pub const STORAGE_MAIN: Word =
    hex!("437b3950e7479785ca551c4cb45c62a70cbd1a37f13845eeab0b7f480290cd00");

/// The slots of the `Storage` struct itself: it ends with `surplusAdvance0/1` at slot 1100.
pub const STORAGE_SLOTS: u64 = 1101;

/// `Storage.token0` and `Storage.token1`, each a `TokenStorage`.
pub const TOKEN_BASE: [u64; 2] = [22, 556];
/// `Storage.flipCell`: `mapping(int24 => FlipCell)`.
pub const FLIP_CELL: u64 = 1092;

/// `TokenStorage.tick`: `mapping(TickId => TickData)`.
pub const TOKEN_TICK: u64 = 13;
/// `TokenStorage.tickVersion`: `mapping(int24 => uint232)`.
pub const TOKEN_TICK_VERSION: u64 = 14;
/// `TokenStorage.tickBitmap`: an `UniPoolBitmap.Bitmap`, its `map` mapping first.
pub const TOKEN_TICK_BITMAP: u64 = 15;
/// `TokenStorage.execTick`: `mapping(TickId => ExecBucket)`, the lent sub-buckets.
pub const TOKEN_EXEC_TICK: u64 = 273;
/// `TokenStorage.execVersions`: `mapping(int24 => ExecVersionsSlot)`, keyed by `tick >> 1`.
pub const TOKEN_EXEC_VERSIONS: u64 = 274;
/// `TokenStorage.execBitmap`: an `UniPoolBitmap.Bitmap`, its `map` mapping first.
pub const TOKEN_EXEC_BITMAP: u64 = 275;
/// `TokenStorage.execTickDead`: `mapping(TickId => ExecBucket)`, the non-lent sub-buckets.
pub const TOKEN_EXEC_TICK_DEAD: u64 = 533;

/// Words of an `ExecBucket` and a `TickData`.
pub const BUCKET_WORDS: u64 = 9;
pub const TICK_DATA_WORDS: u64 = 3;
/// `FlipCell`'s word of idle tokens.
pub const CELL_IDLE: u64 = 1;

/// `UniPoolPairConstants.PAUSE_SWAP`: the `pausedMask` bit that stops every swap entry point.
pub const PAUSE_SWAP: u64 = 1;

/// One value member of a struct.
#[derive(Clone, Copy, Debug)]
pub struct Field {
    /// The attribute name (inside its entity's prefix): the Solidity member's, in snake case.
    pub attr: &'static str,
    /// Slot relative to the struct's first slot.
    pub slot: u64,
    /// Bytes from the least significant end of the slot.
    pub offset: u8,
    pub bytes: u8,
}

const fn f(attr: &'static str, slot: u64, offset: u8, bytes: u8) -> Field {
    Field { attr, slot, offset, bytes }
}

/// The `IUniPoolPairCore.Storage` scalars a swap reads or writes.
pub const PAIR_FIELDS: &[Field] = &[
    f("maker_fee_lent_pips", 2, 23, 3),
    f("maker_fee_non_lent_pips", 2, 26, 3),
    f("precision0", 3, 0, 8),
    f("precision1", 3, 8, 8),
    f("borrow_limit_bps", 3, 16, 2),
    f("lend_borrow_bps", 3, 18, 2),
    f("swap_fee_gamma", 3, 20, 8),
    f("swap_price_tolerance_bps", 3, 28, 2),
    f("max_fill_ticks", 3, 30, 2),
    f("invariant_d_ann", 4, 0, 8),
    f("invariant_d_gamma", 4, 8, 8),
    f("lp_swap_fee_pips", 4, 16, 3),
    f("lp_swap_out_fee_pips", 4, 19, 3),
    f("protocol_swap_fee_pips", 4, 22, 3),
    f("utilization_fee_max_pips", 4, 25, 3),
    f("utilization_kink_bps", 4, 28, 2),
    f("future_ann", 5, 0, 8),
    f("future_gamma", 5, 8, 8),
    f("future_a_gamma_time", 5, 16, 8),
    f("price_decay", 5, 24, 8),
    f("price_timestamp", 6, 0, 5),
    f("last_step_timestamp", 6, 5, 5),
    f("ma_time", 6, 10, 6),
    f("allowed_extra_profit", 6, 16, 8),
    f("adjustment_step", 6, 24, 8),
    f("initial_ann", 7, 0, 8),
    f("initial_gamma", 7, 8, 8),
    f("initial_a_gamma_time", 7, 16, 8),
    f("price_scale", 8, 0, 32),
    f("invariant_d", 9, 0, 32),
    f("price_oracle", 10, 0, 32),
    f("last_prices", 11, 0, 32),
    f("xcp_profit", 12, 0, 32),
    f("virtual_price", 13, 0, 32),
    f("price_buy", 14, 0, 32),
    f("price_sell", 15, 0, 32),
    f("min_token_amount0", 16, 0, 16),
    f("min_token_amount1", 16, 16, 16),
    f("last_update_timestamp", 19, 0, 8),
    f("paused_mask", 19, 8, 8),
    // the packed `TickGrid` (`TickMath._lnBase` … `_maxTick`)
    f("tick_grid/ln_base", 19, 16, 8),
    f("tick_grid/min_tick", 19, 24, 3),
    f("tick_grid/max_tick", 19, 27, 3),
    f("lp_supply", 1097, 0, 32),
    f("surplus_advance0", 1100, 0, 16),
    f("surplus_advance1", 1100, 16, 16),
];

/// The `TokenStorage` scalars a swap reads or writes.
pub const TOKEN_FIELDS: &[Field] = &[
    f("token_address", 0, 0, 20),
    f("protocol_interest_fee_pips", 0, 23, 3),
    f("optimal_point_bps", 0, 26, 2),
    f("lend_factor_bps", 0, 28, 4),
    f("interest_rate_base_bps", 1, 0, 4),
    f("interest_rate_optimal_bps", 1, 4, 4),
    f("interest_rate_add_bps", 1, 8, 4),
    f("lowest_tick", 1, 12, 3),
    f("pricing_reserve", 1, 15, 16),
    f("surplus_advanced", 1, 31, 1),
    f("protocol_fees_accumulated", 2, 0, 16),
    f("unrealized_interest_cut", 2, 16, 16),
    f("interest_multiplier", 3, 0, 23),
    f("interest_cut_fraction", 3, 23, 9),
    f("scaled_borrow", 4, 0, 32),
    f("total_borrowed", 5, 0, 16),
    f("fronted_yield", 5, 16, 16),
    f("supply_index", 6, 0, 32),
    f("reserve_dust_fraction", 7, 0, 12),
    f("total_supply_shares", 7, 12, 20),
    f("reserve_shares", 8, 0, 16),
    f("reserve_dust", 8, 16, 16),
    f("supply_balance", 9, 0, 16),
    f("lent_collat_total", 10, 0, 16),
    f("collateral_balance", 10, 16, 16),
    f("lent_order_total", 11, 0, 16),
    f("order_balance", 11, 16, 16),
    f("fill_claims_owed", 12, 0, 32),
];

/// `ExecBucket`, raw storage words (not the `getExecBucket` view, which a FRESH tag rewrites).
pub const BUCKET_FIELDS: &[Field] = &[
    f("order_norm_shares", 0, 0, 32),
    f("remaining_factor", 1, 0, 16),
    f("count", 1, 16, 8),
    f("scale", 1, 24, 8),
    f("output_owed", 2, 0, 32),
    f("filled_yield_value", 3, 0, 32),
    f("order_fixed_norm", 4, 0, 32),
    f("resting_shares", 5, 0, 32),
    f("order_yield_principal_norm", 6, 0, 32),
    f("pot_norm", 7, 0, 32),
    f("yield_fill_acc", 8, 0, 32),
];

/// `TickData`.
pub const TICK_DATA_FIELDS: &[Field] = &[
    f("loans", 0, 0, 8),
    f("scaled_debt", 0, 8, 24),
    f("amount", 1, 0, 16),
    f("collateral", 1, 16, 16),
    f("lent_collateral", 2, 0, 16),
    f("collateral_shares", 2, 16, 16),
];

/// The members of a `FlipCell`'s idle word: what a swap writes of it.
pub const CELL_FIELDS: &[Field] = &[f("idle0", 0, 0, 16), f("idle1", 0, 16, 16)];

/// A field's bytes in its slot's word.
pub fn field_bytes<'a>(word: &'a Word, field: &Field) -> &'a [u8] {
    let end = 32 - usize::from(field.offset);
    &word[end - usize::from(field.bytes)..end]
}

pub fn keccak(data: &[u8]) -> Word {
    let mut hasher = Keccak::v256();
    hasher.update(data);
    let mut out = [0u8; 32];
    hasher.finalize(&mut out);
    out
}

/// `base + k`, wrapping at 2^256 as slot arithmetic does.
pub fn add(base: &Word, k: u64) -> Word {
    let mut out = *base;
    let mut carry = u128::from(k);
    for byte in out.iter_mut().rev() {
        if carry == 0 {
            break;
        }
        let sum = u128::from(*byte) + (carry & 0xff);
        *byte = (sum & 0xff) as u8;
        carry = (carry >> 8) + (sum >> 8);
    }
    out
}

/// The slot of the pair's namespace at `k`.
pub fn main_slot(k: u64) -> Word {
    add(&STORAGE_MAIN, k)
}

/// Whether a slot is one of the `Storage` struct's own, `STORAGE_MAIN + k` with `k` under
/// [`STORAGE_SLOTS`]: every scalar, the bitmaps' `top` and `mid` words, the `TokenStorage` scalars.
/// No mapping entry is one, short of a keccak collision.
pub fn is_struct_slot(slot: &Word) -> bool {
    // slot - STORAGE_MAIN, wrapping at 2^256 as slot arithmetic does
    let mut k = [0u8; 32];
    let mut borrow = 0;
    for i in (0..32).rev() {
        let difference = i16::from(slot[i]) - i16::from(STORAGE_MAIN[i]) - borrow;
        borrow = i16::from(difference < 0);
        k[i] = difference.rem_euclid(256) as u8;
    }
    let mut low = [0u8; 8];
    low.copy_from_slice(&k[24..]);
    k[..24].iter().all(|b| *b == 0) && u64::from_be_bytes(low) < STORAGE_SLOTS
}

/// The first slot of side `side`'s `TokenStorage`.
pub fn token_slot(side: usize, k: u64) -> Word {
    add(&STORAGE_MAIN, TOKEN_BASE[side] + k)
}

/// `keccak256(key . base)`.
pub fn mapping_slot(key: &Word, base: &Word) -> Word {
    let mut preimage = [0u8; 64];
    preimage[..32].copy_from_slice(key);
    preimage[32..].copy_from_slice(base);
    keccak(&preimage)
}

/// A signed key, sign-extended to 32 bytes as `abi.encode(int24)` does.
pub fn int_key(value: i64) -> Word {
    let fill = if value < 0 { 0xff } else { 0 };
    let mut out = [fill; 32];
    out[24..].copy_from_slice(&value.to_be_bytes());
    out
}

/// An unsigned key.
pub fn uint_key(value: u64) -> Word {
    let mut out = [0u8; 32];
    out[24..].copy_from_slice(&value.to_be_bytes());
    out
}

/// `TickId(tick, version)`: the tick's 24 bits on top of a `uint232` version.
pub fn tick_id(tick: i32, version: &Word) -> Word {
    let mut out = *version;
    let t = (tick as u32) & 0x00ff_ffff;
    out[0] = (t >> 16) as u8;
    out[1] = (t >> 8) as u8;
    out[2] = t as u8;
    out
}

/// `UniPoolPairUtils._calcBitmapIndex`: `(0x807fff - tick) mod 2^24`; its `map` word is
/// `index >> 8`, its bit `index & 0xff`.
pub fn bitmap_index(tick: i32) -> u32 {
    (0x0080_7fff_i64 - i64::from(tick)).rem_euclid(1 << 24) as u32
}

/// The tick of bit `bit` of bitmap word `word`, the inverse of [`bitmap_index`]:
/// `(0x807fff - (256 * word + bit)) mod 2^24`, sign-extended from 24 bits.
pub fn tick_of_bit(word: u32, bit: u32) -> i32 {
    let index = 256 * i64::from(word) + i64::from(bit);
    let tick = (0x0080_7fff_i64 - index).rem_euclid(1 << 24);
    (if tick >= 1 << 23 { tick - (1 << 24) } else { tick }) as i32
}

/// Whether bit `bit` (0 = least significant) of a word is set.
pub fn bit(word: &Word, bit: u32) -> bool {
    let byte = 31 - (bit / 8) as usize;
    word[byte] >> (bit % 8) & 1 == 1
}

/// `UniPoolPairExecVersions._leg`: the 64-bit leg of `tick`'s sub-bucket in its versions word, at
/// shift `((tick & 1) << 7) | (!isLent << 6)`: the version in its bits 4-63, the tag in 0-3.
pub fn exec_leg(versions: &Word, tick: i32, lent: bool) -> (u64, u8) {
    let shift = (((tick & 1) as u32) << 7) | if lent { 0 } else { 64 };
    let start = 32 - (shift / 8) as usize - 8;
    let mut leg = [0u8; 8];
    leg.copy_from_slice(&versions[start..start + 8]);
    let leg = u64::from_be_bytes(leg);
    (leg >> 4, (leg & 0xf) as u8)
}

pub fn is_zero(word: &Word) -> bool {
    word.iter().all(|b| *b == 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every field fits its slot, and no two fields of a slot overlap.
    #[test]
    fn test_fields_fit_their_slots() {
        for fields in [PAIR_FIELDS, TOKEN_FIELDS, BUCKET_FIELDS, TICK_DATA_FIELDS, CELL_FIELDS] {
            for a in fields {
                assert!(a.offset + a.bytes <= 32, "{}", a.attr);
                for b in fields {
                    if a.attr != b.attr && a.slot == b.slot {
                        let (a0, a1) = (a.offset, a.offset + a.bytes);
                        let (b0, b1) = (b.offset, b.offset + b.bytes);
                        assert!(a1 <= b0 || b1 <= a0, "{} overlaps {}", a.attr, b.attr);
                    }
                }
            }
        }
    }

    #[test]
    fn test_slot_arithmetic_carries() {
        let mut base = [0u8; 32];
        base[31] = 0xff;
        base[30] = 0xff;
        let out = add(&base, 1);
        assert_eq!(out[29], 1);
        assert_eq!(out[30], 0);
        assert_eq!(out[31], 0);
        assert_eq!(add(&[0xff; 32], 1), [0u8; 32]);
    }

    /// The bitmap's first and last index (ticks -8355841 and -8355840), the grid's ends and the
    /// ticks around 0 come back from their word and bit.
    #[test]
    fn test_tick_of_bit_inverts_bitmap_index() {
        for tick in [-(1 << 23), -8355841, -8355840, -49, -1, 0, 1, 451, 40000, (1 << 23) - 1] {
            let index = bitmap_index(tick);
            assert_eq!(tick_of_bit(index >> 8, index & 0xff), tick, "{tick}");
        }
        assert_eq!(bitmap_index(-8355841), 0);
        assert_eq!(bitmap_index(-8355840), (1 << 24) - 1);
    }

    /// Every scalar sits in the struct, as do the bitmaps' `top` and `mid` words and its last slot;
    /// the slot after it, and no slot of a tick at any of a few versions, is one of its own.
    #[test]
    fn test_struct_slots_hold_every_scalar_and_no_tick_slot() {
        use crate::state::{scalar_slots, tick_slots, Slots};

        /// Storage where every word is `[byte; 32]`.
        struct Filled(u8);
        impl Slots for Filled {
            fn word(&self, _slot: &Word) -> Word {
                [self.0; 32]
            }
        }

        assert!(scalar_slots()
            .keys()
            .all(is_struct_slot));
        for side in 0..2 {
            for base in [TOKEN_TICK_BITMAP, TOKEN_EXEC_BITMAP] {
                assert!(is_struct_slot(&token_slot(side, base + 1)));
                assert!(is_struct_slot(&token_slot(side, base + 257)));
            }
        }
        assert!(is_struct_slot(&main_slot(STORAGE_SLOTS - 1)));
        assert!(!is_struct_slot(&main_slot(STORAGE_SLOTS)));
        assert!(!is_struct_slot(&add(&STORAGE_MAIN, u64::MAX)));
        let mut below = STORAGE_MAIN;
        below[31] = 0xff;
        below[30] -= 1;
        assert!(!is_struct_slot(&below));
        for tick in [-(1 << 23), -49, 0, 451, 40000, (1 << 23) - 1] {
            // buckets and tick data at version 0, at the versions a word of 0x10 bytes holds, at
            // the largest
            for storage in [Filled(0), Filled(0x10), Filled(0xff)] {
                assert!(!tick_slots(&storage, tick)
                    .iter()
                    .any(is_struct_slot));
            }
        }
    }
}
