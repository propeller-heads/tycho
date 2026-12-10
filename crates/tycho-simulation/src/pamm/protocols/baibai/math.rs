//! Exact integer pricing of BaiBai v2.2 `KinkedCurvePricer` v1 (`PropVaultMath.sol`).
//!
//! Coordinates (`pos`) are signed net base atoms sold by the vault since the poster's last
//! acknowledged lot (`netAtomsFromAck`). Prices are `sqrt(quote atoms / base atom)` in Q96.
//! Intermediate products that can exceed 256 bits use 512-bit arithmetic matching OpenZeppelin's
//! `Math.mulDiv`, and signed coordinate divisions floor toward minus infinity (matching
//! `PropVaultMath.floorDivSigned`).

use alloy::primitives::{I256, U256, U512};
use tycho_common::simulation::errors::SimulationError;

/// Fee denominator: `1 pip = 1e-6` of notional (`0.01 bp`).
pub(super) const FEE_DENOMINATOR: u32 = 1_000_000;
/// Total fee (side + age + caller + priority + protocol) must stay strictly below 50%.
pub(super) const MAX_TOTAL_FEE_PIPS: u32 = 500_000;
/// Protocol bounds enforced by `PropVaultLimits`.
pub(super) const MAX_PROTOCOL_FEE_PIPS: u16 = 1_000;
pub(super) const MAX_CALLER_SURCHARGE_PIPS: u32 = 100_000;
pub(super) const MIN_REF_SQRT_SHIFT: usize = 60;
pub(super) const MAX_REF_SQRT_SHIFT: usize = 120;
pub(super) const MAX_BAND_PPM: u32 = 250_000;
pub(super) const MAX_OFFSET_STEP_PPB: u32 = 15_000;
/// `decodeFloat16` exponent ceiling (`e <= 118`).
pub(super) const MAX_FLOAT_EXP: u16 = 118;

pub(super) const FLAG_ASK_PAUSED: u8 = 1;
pub(super) const FLAG_BID_PAUSED: u8 = 2;

const Q96_BITS: usize = 96;
const OFFSET_SCALE: u64 = 1_000_000_000;
const MWEI: u64 = 1_000_000;

/// Wrapping 32-bit block age `uint32(block_number) - block_stamp`, matching
/// `PropVaultBase._baseFees`.
#[inline]
pub(super) fn block_age(block_number: u64, block_stamp: u32) -> u32 {
    let b = block_number.to_le_bytes();
    u32::from_le_bytes([b[0], b[1], b[2], b[3]]).wrapping_sub(block_stamp)
}

/// A quote the state cannot give. Overflow is reported this way too, not as fatal: the
/// parameters were checked when the state was built, so it comes from an input too large to
/// price, and a smaller one may still be priced.
pub(super) fn invalid(reason: impl std::fmt::Display) -> SimulationError {
    SimulationError::InvalidInput(format!("BaiBai: {reason}"), None)
}

#[inline]
fn q96() -> U256 {
    U256::from(1u8) << Q96_BITS
}

#[inline]
fn fee_denom() -> U256 {
    U256::from(FEE_DENOMINATOR)
}

#[inline]
fn widen(x: U256) -> U512 {
    U512::from(x)
}

#[inline]
fn narrow(x: U512) -> Option<U256> {
    let limbs = x.as_limbs();
    if (limbs[4] | limbs[5] | limbs[6] | limbs[7]) != 0 {
        return None;
    }
    Some(U256::from_limbs([limbs[0], limbs[1], limbs[2], limbs[3]]))
}

/// `floor(a * b / c)` with a 512-bit product (`Math.mulDiv`).
#[inline]
pub(super) fn mul_div_opt(a: U256, b: U256, c: U256) -> Option<U256> {
    if c.is_zero() {
        return None;
    }
    narrow((widen(a) * widen(b)) / widen(c))
}

#[inline]
pub(super) fn mul_div(a: U256, b: U256, c: U256) -> Result<U256, SimulationError> {
    mul_div_opt(a, b, c).ok_or_else(|| invalid("mulDiv overflow or zero divisor"))
}

/// `ceil(a * b / c)` with a 512-bit product (`Math.mulDiv(..., Ceil)`).
#[inline]
pub(super) fn mul_div_ceil(a: U256, b: U256, c: U256) -> Result<U256, SimulationError> {
    if c.is_zero() {
        return Err(invalid("mulDivCeil zero divisor"));
    }
    let prod = widen(a) * widen(b);
    let cw = widen(c);
    let mut quo = prod / cw;
    if !(prod % cw).is_zero() {
        quo += U512::from(1u8);
    }
    narrow(quo).ok_or_else(|| invalid("mulDivCeil overflow"))
}

/// `floor((a * b - 1) / c)` for `a * b >= 1`.
#[inline]
fn mul_sub1_div(a: U256, b: U256, c: U256) -> Result<U256, SimulationError> {
    if c.is_zero() {
        return Err(invalid("zero divisor"));
    }
    let prod = widen(a) * widen(b);
    if prod.is_zero() {
        return Err(invalid("a * b - 1 underflow"));
    }
    narrow((prod - U512::from(1u8)) / widen(c)).ok_or_else(|| invalid("target overflow"))
}

/// `floor(((g + 1) * b - 1) / c)` saturated at `U256::MAX`, used for the sell collar limit.
#[inline]
fn mul_plus1_sub1_div_saturating(g: U256, b: U256, c: U256) -> Result<U256, SimulationError> {
    if c.is_zero() {
        return Err(invalid("zero divisor"));
    }
    let prod = (widen(g) + U512::from(1u8)) * widen(b);
    if prod.is_zero() {
        return Ok(U256::ZERO);
    }
    Ok(narrow((prod - U512::from(1u8)) / widen(c)).unwrap_or(U256::MAX))
}

#[inline]
fn to_i256(u: U256) -> Result<I256, SimulationError> {
    I256::try_from(u).map_err(|e| invalid(format!("uint256 does not fit int256: {e}")))
}

#[inline]
fn to_u256(i: I256) -> Result<U256, SimulationError> {
    if i.is_negative() {
        return Err(invalid("negative value where uint256 expected"));
    }
    Ok(i.into_raw())
}

#[inline]
fn add_i256(a: I256, b: I256) -> Result<I256, SimulationError> {
    a.checked_add(b)
        .ok_or_else(|| invalid("int256 addition overflow"))
}

#[inline]
fn sub_i256(a: I256, b: I256) -> Result<I256, SimulationError> {
    a.checked_sub(b)
        .ok_or_else(|| invalid("int256 subtraction overflow"))
}

#[inline]
fn neg_i256(a: I256) -> Result<I256, SimulationError> {
    a.checked_neg()
        .ok_or_else(|| invalid("int256 negation overflow"))
}

/// Mathematical floor `floor(a / b)` for `b > 0` (`PropVaultMath.floorDivSigned`).
pub(super) fn floor_div_signed(a: I256, b: U256) -> Result<I256, SimulationError> {
    if b.is_zero() {
        return Err(invalid("floorDivSigned by zero"));
    }
    if !a.is_negative() {
        return to_i256(a.into_raw() / b);
    }
    let abs = a.unsigned_abs();
    let (quo, rem) = abs.div_rem(b);
    let mag = if rem.is_zero() { quo } else { quo + U256::from(1u8) };
    neg_i256(to_i256(mag)?)
}

/// `PropVaultMath.decodeFloat16(f)`: `0 -> 0`; else `((f & 0x1FF) | 0x200) << (f >> 9)`.
pub(super) fn decode_float16(f: u16) -> Result<u128, SimulationError> {
    if f == 0 {
        return Ok(0);
    }
    let exp = f >> 9;
    if exp > MAX_FLOAT_EXP {
        return Err(invalid(format!("invalid float16 exponent {exp}")));
    }
    let mant = u128::from((f & 0x1FF) | 0x200);
    Ok(mant << exp)
}

/// `PropVaultMath.keep(q, f) = floor(q * (D - f) / D)`.
pub(super) fn keep(q: U256, fee_pips: u32) -> Result<U256, SimulationError> {
    if fee_pips >= FEE_DENOMINATOR {
        return Err(invalid(format!("fee {fee_pips} pips takes the whole amount")));
    }
    mul_div(q, U256::from(FEE_DENOMINATOR - fee_pips), fee_denom())
}

/// Greatest gross `g` with `keep(g, fee_pips) <= net_limit`, saturated at `U256::MAX`.
pub(super) fn gross_max(net_limit: U256, fee_pips: u32) -> Result<U256, SimulationError> {
    if fee_pips >= FEE_DENOMINATOR {
        return Err(invalid(format!("fee {fee_pips} pips takes the whole amount")));
    }
    let num = (widen(net_limit) + U512::from(1u8)) * U512::from(FEE_DENOMINATOR) - U512::from(1u8);
    let quo = num / U512::from(FEE_DENOMINATOR - fee_pips);
    Ok(narrow(quo).unwrap_or(U256::MAX))
}

/// Greatest gross `g` with `keep(g, fee_pips) + floor(g * proto_pips / D) <= free`, saturated at
/// `U256::MAX` (`PropVaultMath.grossMaxWithReserve`).
pub(super) fn gross_max_with_reserve(
    free: U256,
    fee_pips: u32,
    proto_pips: u32,
) -> Result<U256, SimulationError> {
    if fee_pips >= MAX_TOTAL_FEE_PIPS || proto_pips > fee_pips {
        return Err(invalid("invalid fee parameters"));
    }
    let s = u64::from(FEE_DENOMINATOR) - u64::from(fee_pips) + u64::from(proto_pips);
    let num = (widen(free) + U512::from(1u8)) * U512::from(FEE_DENOMINATOR) - U512::from(1u8);
    let Some(mut g) = narrow(num / U512::from(s)) else {
        return Ok(U256::MAX);
    };
    let d_w = U512::from(FEE_DENOMINATOR);
    let keep_w = U512::from(FEE_DENOMINATOR - fee_pips);
    let proto_w = U512::from(proto_pips);
    let free_w = widen(free);
    for _ in 0..3 {
        let Some(next) = g.checked_add(U256::from(1u8)) else {
            break;
        };
        let nw = widen(next);
        let kept = (nw * keep_w) / d_w;
        let pf = (nw * proto_w) / d_w;
        if kept + pf > free_w {
            break;
        }
        g = next;
    }
    Ok(g)
}

/// Greatest amount `x` with `floor(x * proto_pips / D) <= owed_room`, saturated at `U256::MAX`.
pub(super) fn max_for_proto_fee(owed_room: U256, proto_pips: u32) -> U256 {
    if proto_pips == 0 {
        return U256::MAX;
    }
    let num = (widen(owed_room) + U512::from(1u8)) * U512::from(FEE_DENOMINATOR) - U512::from(1u8);
    narrow(num / U512::from(proto_pips)).unwrap_or(U256::MAX)
}

/// Signed `netAtoms` with the exact 64-bit wrapping lot difference
/// (`PropVaultMath.netAtomsFromAck`):
/// `q, r = truncdivmod(cum, lot)`, `netLots = int64(uint64(q) - uint64(ack))`,
/// `net = netLots * lot + r`.
pub(super) fn net_atoms_from_ack(
    cum_atoms: i128,
    ack_cum_lots: i64,
    lot: u128,
) -> Result<I256, SimulationError> {
    if lot == 0 {
        return Err(invalid("zero lot size"));
    }
    let lot_i = i128::try_from(lot).map_err(|e| invalid(format!("lot exceeds int128: {e}")))?;
    // Rust's i128 `/` and `%` truncate toward zero, matching Solidity `sdiv` and `smod`;
    // `lot_i > 0` rules out `i128::MIN / -1`.
    let q = cum_atoms / lot_i;
    let r = cum_atoms % lot_i;
    let qb = q.to_le_bytes();
    let q_low64 = u64::from_le_bytes([qb[0], qb[1], qb[2], qb[3], qb[4], qb[5], qb[6], qb[7]]);
    let net_lots = q_low64
        .wrapping_sub(ack_cum_lots.cast_unsigned())
        .cast_signed();
    let net = I256::try_from(net_lots)
        .map_err(|e| invalid(format!("netLots conversion: {e}")))?
        .checked_mul(I256::try_from(lot_i).map_err(|e| invalid(format!("lot conversion: {e}")))?)
        .ok_or_else(|| invalid("netLots * lot overflow"))?;
    add_i256(net, I256::try_from(r).map_err(|e| invalid(format!("remainder conversion: {e}")))?)
}

/// `PropVaultBase._priorityPips`: `0` at or below `floor_mwei * 1e6` wei of tip, else
/// `min(cap, floor((tip - floor) * pips_per_mwei / 1e6))`.
pub(super) fn priority_fee_pips(
    tip_wei: U256,
    floor_mwei: u16,
    pips_per_mwei: u16,
    cap_pips: u16,
) -> u64 {
    let mwei = U256::from(MWEI);
    let floor = U256::from(floor_mwei) * mwei;
    if tip_wei <= floor || cap_pips == 0 {
        return 0;
    }
    let excess = tip_wei - floor;
    if excess > U256::MAX / U256::from(65_536u64) {
        return u64::from(cap_pips);
    }
    let pips = excess * U256::from(pips_per_mwei) / mwei;
    if pips >= U256::from(cap_pips) {
        u64::from(cap_pips)
    } else {
        pips.to::<u64>()
    }
}

/// Decoded 256-bit `QuoteStore` word (`PropVaultMath.Word`, high bits to low).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct QuoteWord {
    pub block_stamp: u32,
    pub sqrt_offset: i16,
    pub ask_fee: u16,
    pub bid_fee: u16,
    pub l1_f: u16,
    pub l2_f: u16,
    pub k_f: u16,
    pub cliff: u16,
    pub ack_cum: i64,
    pub ref_epoch: u8,
    pub flags: u8,
    pub reserved: u32,
}

/// Unpacks a raw 256-bit `QuoteStore` word into its fields (big-endian byte layout, high to low).
pub(super) fn unpack_word(word: U256) -> QuoteWord {
    let b = word.to_be_bytes::<32>();
    QuoteWord {
        block_stamp: u32::from_be_bytes([b[0], b[1], b[2], b[3]]),
        sqrt_offset: i16::from_be_bytes([b[4], b[5]]),
        ask_fee: u16::from_be_bytes([b[6], b[7]]),
        bid_fee: u16::from_be_bytes([b[8], b[9]]),
        l1_f: u16::from_be_bytes([b[10], b[11]]),
        l2_f: u16::from_be_bytes([b[12], b[13]]),
        k_f: u16::from_be_bytes([b[14], b[15]]),
        cliff: u16::from_be_bytes([b[16], b[17]]),
        ack_cum: i64::from_be_bytes([b[18], b[19], b[20], b[21], b[22], b[23], b[24], b[25]]),
        ref_epoch: b[26],
        flags: b[27],
        reserved: u32::from_be_bytes([b[28], b[29], b[30], b[31]]),
    }
}

/// Curve segment: lower outer (`L2`, `< -K`), inner (`L1`, `[-K, K]`), upper outer (`L2`, `> K`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Segment {
    Lower,
    Inner,
    Upper,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Span {
    segment: Segment,
    lo: I256,
    hi: I256,
}

/// Exact output of one `CurveV2::sell_base` or `CurveV2::buy_base` evaluation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct CurveSwapResult {
    pub amount_out: U256,
    pub total_fee: U256,
    pub proto_fee: U256,
    pub end: I256,
}

/// Kinked virtual-liquidity curve (`PropVaultMath.Curve`) with precomputed anchors and domain.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct CurveV2 {
    pub center: U256,
    pub ref_min_sqrt: U256,
    pub ref_max_sqrt: U256,
    pub p_min_q96: U256,
    pub p_max_q96: U256,
    pub sqrt_hi: U256,
    pub sqrt_lo: U256,
    pub l1: U256,
    pub l2: U256,
    pub kink: I256,
    pub pos_min: I256,
    pub pos_max: I256,
}

impl CurveV2 {
    /// Builds a curve from a pair's reference parameters and decoded `QuoteWord`, checking every
    /// invariant `PropVaultMath.computeCurve` enforces.
    pub(super) fn from_word(
        ref_sqrt: U256,
        band_ppm: u32,
        offset_step_ppb: u32,
        word: &QuoteWord,
    ) -> Result<Self, SimulationError> {
        let l1 = decode_float16(word.l1_f)?;
        if l1 == 0 {
            return Err(invalid("no quote (L1 == 0)"));
        }
        let l2 = decode_float16(word.l2_f)?;
        let kink = decode_float16(word.k_f)?;
        Self::new(ref_sqrt, band_ppm, offset_step_ppb, i32::from(word.sqrt_offset), l1, l2, kink)
    }

    pub(super) fn new(
        ref_sqrt: U256,
        band_ppm: u32,
        offset_step_ppb: u32,
        sqrt_offset: i32,
        l1: u128,
        l2: u128,
        kink: u128,
    ) -> Result<Self, SimulationError> {
        let one = U256::from(1u8);
        if ref_sqrt < (one << MIN_REF_SQRT_SHIFT) || ref_sqrt > (one << MAX_REF_SQRT_SHIFT) {
            return Err(invalid("refSqrtX96 outside [2^60, 2^120]"));
        }
        if band_ppm == 0 || band_ppm > MAX_BAND_PPM {
            return Err(invalid("bandPpm outside (0, 250000]"));
        }
        if offset_step_ppb > MAX_OFFSET_STEP_PPB {
            return Err(invalid("offsetStepPpb exceeds 15000"));
        }
        if l1 == 0 || l2 == 0 || l2 > l1 {
            return Err(invalid("require L1 > 0 and 0 < L2 <= L1"));
        }
        let mult = i64::try_from(OFFSET_SCALE)
            .map_err(|e| invalid(format!("offset scale: {e}")))? +
            i64::from(sqrt_offset) * i64::from(offset_step_ppb);
        if mult <= 0 {
            return Err(invalid("non-positive center offset multiplier"));
        }
        let center = mul_div(ref_sqrt, U256::from(mult.cast_unsigned()), U256::from(OFFSET_SCALE))?;
        if center.is_zero() || center >= (one << 128) {
            return Err(invalid("center sqrt price outside [1, 2^128)"));
        }
        let l1u = U256::from(l1);
        let l2u = U256::from(l2);
        let ku = U256::from(kink);
        let n1 = l1u << Q96_BITS;
        let two_c = center * U256::from(2u8);
        if ku > n1 / two_c {
            return Err(invalid("kink exceeds (L1 << 96) / (2 * center)"));
        }
        let ref_min_sqrt = mul_div(ref_sqrt, U256::from(FEE_DENOMINATOR - band_ppm), fee_denom())?;
        let ref_max_sqrt = mul_div(ref_sqrt, U256::from(FEE_DENOMINATOR + band_ppm), fee_denom())?;
        if ref_min_sqrt < one || ref_min_sqrt >= ref_max_sqrt || ref_max_sqrt >= (one << 128) {
            return Err(invalid("require 1 <= refMin < refMax < 2^128"));
        }
        let q = q96();
        let p_min_q96 = mul_div(ref_min_sqrt, ref_min_sqrt, q)?;
        let p_max_q96 = mul_div_ceil(ref_max_sqrt, ref_max_sqrt, q)?;
        let kc = ku * center;
        let sqrt_hi = mul_div(n1, center, n1 - kc)?;
        let sqrt_lo = mul_div(n1, center, n1 + kc)?;
        let mut curve = Self {
            center,
            ref_min_sqrt,
            ref_max_sqrt,
            p_min_q96,
            p_max_q96,
            sqrt_hi,
            sqrt_lo,
            l1: l1u,
            l2: l2u,
            kink: to_i256(ku)?,
            pos_min: I256::ZERO,
            pos_max: I256::ZERO,
        };
        let (pos_min, pos_max) = curve.compute_domain_bounds()?;
        curve.pos_min = pos_min;
        curve.pos_max = pos_max;
        Ok(curve)
    }

    fn anchor(&self, segment: Segment) -> (I256, U256, U256) {
        match segment {
            Segment::Inner => (I256::ZERO, self.center, self.l1),
            Segment::Upper => (self.kink, self.sqrt_hi, self.l2),
            Segment::Lower => (I256::ZERO.saturating_sub(self.kink), self.sqrt_lo, self.l2),
        }
    }

    #[inline]
    pub(super) fn segment_of(&self, pos: I256) -> Segment {
        if pos > self.kink {
            Segment::Upper
        } else if pos < I256::ZERO.saturating_sub(self.kink) {
            Segment::Lower
        } else {
            Segment::Inner
        }
    }

    #[inline]
    fn liq(&self, segment: Segment) -> U256 {
        match segment {
            Segment::Inner => self.l1,
            Segment::Lower | Segment::Upper => self.l2,
        }
    }

    /// Deterministic `sqrt(P)` in Q96 at signed base coordinate `pos` (`PropVaultMath.price`).
    pub(super) fn price(&self, pos: I256) -> Result<U256, SimulationError> {
        if pos == self.kink {
            return Ok(self.sqrt_hi);
        }
        if pos == I256::ZERO.saturating_sub(self.kink) {
            return Ok(self.sqrt_lo);
        }
        let (o, p, l) = self.anchor(self.segment_of(pos));
        let n = l << Q96_BITS;
        if pos >= o {
            let dx = to_u256(sub_i256(pos, o)?)?;
            if dx > (n - U256::from(1u8)) / p {
                return Err(invalid("price coordinate out of range"));
            }
            let den = n - dx * p;
            mul_div(n, p, den)
        } else {
            let dx = to_u256(sub_i256(o, pos)?)?;
            if dx > (U256::MAX - n) / p {
                return Err(invalid("price coordinate out of range"));
            }
            let den = n + dx * p;
            mul_div(n, p, den)
        }
    }

    /// Greatest coordinate on `segment`'s formula with `price <= limit`.
    fn last_le(&self, segment: Segment, limit: U256) -> Result<I256, SimulationError> {
        let (o, p, l) = self.anchor(segment);
        let n = l << Q96_BITS;
        let lim1 = limit
            .checked_add(U256::from(1u8))
            .ok_or_else(|| invalid("limit + 1 overflow"))?;
        let qt = mul_div(n, p, lim1)?;
        let num = sub_i256(sub_i256(to_i256(n)?, I256::ONE)?, to_i256(qt)?)?;
        add_i256(o, floor_div_signed(num, p)?)
    }

    /// Least coordinate on `segment`'s formula with `price >= limit`.
    fn first_ge(&self, segment: Segment, limit: U256) -> Result<I256, SimulationError> {
        let (o, p, l) = self.anchor(segment);
        let n = l << Q96_BITS;
        let qt = mul_div(n, p, limit)?;
        let num = sub_i256(to_i256(n)?, to_i256(qt)?)?;
        add_i256(o, neg_i256(floor_div_signed(neg_i256(num)?, p)?)?)
    }

    fn compute_domain_bounds(&self) -> Result<(I256, I256), SimulationError> {
        let k = self.kink;
        let neg_k = neg_i256(k)?;
        let pos_max = if self.ref_max_sqrt < self.sqrt_lo {
            neg_k.min(self.last_le(Segment::Lower, self.ref_max_sqrt)?)
        } else if self.ref_max_sqrt < self.sqrt_hi {
            k.min(neg_k.max(self.last_le(Segment::Inner, self.ref_max_sqrt)?))
        } else {
            k.max(self.last_le(Segment::Upper, self.ref_max_sqrt)?)
        };
        let pos_min = if self.ref_min_sqrt > self.sqrt_hi {
            k.max(self.first_ge(Segment::Upper, self.ref_min_sqrt)?)
        } else if self.ref_min_sqrt > self.sqrt_lo {
            neg_k.max(k.min(self.first_ge(Segment::Inner, self.ref_min_sqrt)?))
        } else {
            neg_k.min(self.first_ge(Segment::Lower, self.ref_min_sqrt)?)
        };
        let bound = to_i256(U256::from(1u8) << 126)?;
        Ok((pos_min.max(neg_i256(bound)?), pos_max.min(bound)))
    }

    fn spans(&self, left: I256, right: I256) -> Result<Vec<Span>, SimulationError> {
        if left > right {
            return Err(invalid("span left > right"));
        }
        let k = self.kink;
        let neg_k = neg_i256(k)?;
        let candidates = [
            Span { segment: Segment::Lower, lo: left, hi: right.min(neg_k) },
            Span { segment: Segment::Inner, lo: left.max(neg_k), hi: right.min(k) },
            Span { segment: Segment::Upper, lo: left.max(k), hi: right },
        ];
        Ok(candidates
            .into_iter()
            .filter(|s| s.lo < s.hi)
            .collect())
    }

    fn seg_value(&self, left: I256, right: I256, is_buy: bool) -> Result<U256, SimulationError> {
        let q = q96();
        let mut tot = U256::ZERO;
        for s in self.spans(left, right)? {
            let diff = self
                .price(s.hi)?
                .checked_sub(self.price(s.lo)?)
                .ok_or_else(|| invalid("price not monotone"))?;
            let mut v = mul_div(self.liq(s.segment), diff, q)?;
            if is_buy {
                v = v
                    .checked_add(U256::from(1u8))
                    .ok_or_else(|| invalid("segValue overflow"))?;
            }
            tot = tot
                .checked_add(v)
                .ok_or_else(|| invalid("segValue overflow"))?;
        }
        Ok(tot)
    }

    fn buy_cost_collared(&self, start: I256, end: I256) -> Result<U256, SimulationError> {
        if end <= start {
            return Ok(U256::ZERO);
        }
        let c_curve = self.seg_value(start, end, true)?;
        let c_collar = mul_div_ceil(to_u256(sub_i256(end, start)?)?, self.p_min_q96, q96())?;
        Ok(c_curve.max(c_collar))
    }

    fn sell_gross_collared(&self, start: I256, end: I256) -> Result<U256, SimulationError> {
        if start <= end {
            return Ok(U256::ZERO);
        }
        let g_curve = self.seg_value(end, start, false)?;
        let g_collar = mul_div(to_u256(sub_i256(start, end)?)?, self.p_max_q96, q96())?;
        Ok(g_curve.min(g_collar))
    }

    fn check_fees(total_fee_pips: u32, proto_fee_pips: u32) -> Result<(), SimulationError> {
        if total_fee_pips >= MAX_TOTAL_FEE_PIPS || proto_fee_pips > total_fee_pips {
            return Err(invalid(format!(
                "invalid fee stack: total {total_fee_pips}, protocol {proto_fee_pips}"
            )));
        }
        Ok(())
    }

    fn check_start_in_domain(&self, start: I256) -> Result<(), SimulationError> {
        if start < self.pos_min || start > self.pos_max {
            return Err(invalid("starting coordinate outside collar band"));
        }
        Ok(())
    }

    /// Taker sells `base_in` base atoms for quote (`PropVaultMath.quoteSellBase`).
    pub(super) fn sell_base(
        &self,
        start: I256,
        base_in: U256,
        total_fee_pips: u32,
        proto_fee_pips: u32,
    ) -> Result<CurveSwapResult, SimulationError> {
        Self::check_fees(total_fee_pips, proto_fee_pips)?;
        self.check_start_in_domain(start)?;
        let base_in_i = to_i256(base_in)?;
        let end = sub_i256(start, base_in_i)?;
        if end < self.pos_min {
            return Err(invalid("sell moves coordinate below lower collar band"));
        }
        let gross = self.sell_gross_collared(start, end)?;
        let quote_out = keep(gross, total_fee_pips)?;
        let proto_fee = mul_div(gross, U256::from(proto_fee_pips), fee_denom())?;
        Ok(CurveSwapResult { amount_out: quote_out, total_fee: gross - quote_out, proto_fee, end })
    }

    /// Taker buys base with `quote_in` quote atoms (`PropVaultMath.quoteBuyBase`).
    pub(super) fn buy_base(
        &self,
        start: I256,
        quote_in: U256,
        total_fee_pips: u32,
        proto_fee_pips: u32,
    ) -> Result<CurveSwapResult, SimulationError> {
        Self::check_fees(total_fee_pips, proto_fee_pips)?;
        self.check_start_in_domain(start)?;
        let q = q96();
        let quote_net = keep(quote_in, total_fee_pips)?;
        let proto_fee = mul_div(quote_in, U256::from(proto_fee_pips), fee_denom())?;
        if quote_net > self.buy_cost_collared(start, self.pos_max)? {
            return Err(invalid("buy input exceeds curve collar liquidity"));
        }
        let mut pos = start;
        let mut rem = quote_net;
        for s in self.spans(start, self.pos_max)? {
            let l = self.liq(s.segment);
            let s_lo = self.price(s.lo)?;
            let diff = self
                .price(s.hi)?
                .checked_sub(s_lo)
                .ok_or_else(|| invalid("price not monotone"))?;
            let cost = mul_div(l, diff, q)? + U256::from(1u8);
            if rem < cost {
                if rem.is_zero() {
                    break;
                }
                let target = s_lo
                    .checked_add(mul_sub1_div(rem, q, l)?)
                    .ok_or_else(|| invalid("target sqrt price overflow"))?;
                pos =
                    s.hi.min(s.lo.max(self.last_le(s.segment, target)?));
                break;
            }
            pos = s.hi;
            rem -= cost;
        }
        let end = match mul_div_opt(quote_net, q, self.p_min_q96) {
            Some(dx) => match I256::try_from(dx)
                .ok()
                .and_then(|dxi| start.checked_add(dxi))
            {
                Some(collar_end) => pos.min(collar_end),
                None => pos,
            },
            None => pos,
        };
        Ok(CurveSwapResult {
            amount_out: to_u256(sub_i256(end, start)?)?,
            total_fee: quote_in - quote_net,
            proto_fee,
            end,
        })
    }

    fn sell_max_gross(
        &self,
        start: I256,
        bottom: I256,
        gross: U256,
    ) -> Result<U256, SimulationError> {
        let q = q96();
        let mut rem = gross;
        let spans = self.spans(bottom, start)?;
        for s in spans.iter().rev() {
            let l = self.liq(s.segment);
            let s_hi = self.price(s.hi)?;
            let value = mul_div(
                l,
                s_hi.checked_sub(self.price(s.lo)?)
                    .ok_or_else(|| invalid("price not monotone"))?,
                q,
            )?;
            if rem < value {
                let step = mul_plus1_sub1_div_saturating(rem, q, l)?;
                let minimum = s_hi
                    .checked_sub(step)
                    .ok_or_else(|| invalid("minimum sqrt price underflow"))?;
                let first = self.first_ge(s.segment, minimum)?;
                return to_u256(sub_i256(start, s.lo.max(first))?);
            }
            rem -= value;
        }
        to_u256(sub_i256(start, bottom)?)
    }

    /// Exact largest accepted `quoteIn <= u128::MAX` for a buy with `baseOut <= avail_base`
    /// (`PropVaultMath.maxInBuy`). Returns `0` when no positive fill is possible.
    pub(super) fn max_in_buy(
        &self,
        start: I256,
        avail_base: U256,
        total_fee_pips: u32,
        proto_fee_pips: u32,
    ) -> Result<U256, SimulationError> {
        Self::check_fees(total_fee_pips, proto_fee_pips)?;
        if start < self.pos_min || start > self.pos_max || avail_base.is_zero() {
            return Ok(U256::ZERO);
        }
        let room = to_u256(sub_i256(self.pos_max, start)?)?;
        let cap = avail_base.min(room);
        if cap.is_zero() {
            return Ok(U256::ZERO);
        }
        let limit = if cap == room {
            self.buy_cost_collared(start, self.pos_max)?
        } else {
            let next = add_i256(start, to_i256(cap + U256::from(1u8))?)?;
            self.buy_cost_collared(start, next)?
                .checked_sub(U256::from(1u8))
                .ok_or_else(|| invalid("buy cost underflow"))?
        };
        let u128_max = U256::from(u128::MAX);
        let mx = if limit >= u128_max {
            u128_max
        } else {
            gross_max(limit, total_fee_pips)?.min(u128_max)
        };
        if mx.is_zero() {
            return Ok(U256::ZERO);
        }
        let quote = self.buy_base(start, mx, total_fee_pips, proto_fee_pips)?;
        if quote.amount_out.is_zero() {
            return Ok(U256::ZERO);
        }
        Ok(mx)
    }

    /// Exact largest accepted `baseIn <= u128::MAX` for a sell with `quoteOut <=
    /// quote_bucket_avail`, `quoteOut + protoFee <= free_quote`, and `protoFee <= owed_room`
    /// (`PropVaultMath.maxInSell` with the `protocolFeesOwed` u128 headroom). Returns `0` when no
    /// positive fill is possible.
    pub(super) fn max_in_sell(
        &self,
        start: I256,
        quote_bucket_avail: U256,
        free_quote: U256,
        owed_room: U256,
        total_fee_pips: u32,
        proto_fee_pips: u32,
    ) -> Result<U256, SimulationError> {
        Self::check_fees(total_fee_pips, proto_fee_pips)?;
        if start < self.pos_min ||
            start > self.pos_max ||
            quote_bucket_avail.is_zero() ||
            free_quote.is_zero()
        {
            return Ok(U256::ZERO);
        }
        let g = gross_max(quote_bucket_avail, total_fee_pips)?
            .min(gross_max_with_reserve(free_quote, total_fee_pips, proto_fee_pips)?)
            .min(max_for_proto_fee(owed_room, proto_fee_pips));
        let room = to_u256(sub_i256(start, self.pos_min)?)?;
        if room.is_zero() {
            return Ok(U256::ZERO);
        }
        let curve_limit = self.sell_max_gross(start, self.pos_min, g)?;
        let collar_limit = mul_plus1_sub1_div_saturating(g, q96(), self.p_max_q96)?;
        let mx = curve_limit
            .max(room.min(collar_limit))
            .min(U256::from(u128::MAX));
        if mx.is_zero() {
            return Ok(U256::ZERO);
        }
        let quote = self.sell_base(start, mx, total_fee_pips, proto_fee_pips)?;
        if quote.amount_out.is_zero() {
            return Ok(U256::ZERO);
        }
        Ok(mx)
    }
}

/// Lossy `sqrt(P)` (Q96) -> atomic price (`quote atoms / base atom`) as `f64`, for spot price and
/// TVL display only (never used on the exact quote path).
pub(super) fn sqrt_q96_to_atomic_price(sqrt_q96: U256) -> f64 {
    let [l0, l1, l2, l3] = *sqrt_q96.as_limbs();
    let acc = (l0 as f64) +
        (l1 as f64) * 2f64.powi(64) +
        (l2 as f64) * 2f64.powi(128) +
        (l3 as f64) * 2f64.powi(192);
    let s = acc / 2f64.powi(96);
    s * s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn float16_decoding_matches_contract_bounds() {
        assert_eq!(decode_float16(0).unwrap(), 0);
        assert_eq!(decode_float16(1).unwrap(), 513);
        let max_valid = (MAX_FLOAT_EXP << 9) | 0x1FF;
        assert_eq!(decode_float16(max_valid).unwrap(), 1023u128 << MAX_FLOAT_EXP);
        assert!(decode_float16((MAX_FLOAT_EXP + 1) << 9).is_err());
    }

    #[test]
    fn net_atoms_wraps_on_64_bit_lot_difference() {
        assert_eq!(
            net_atoms_from_ack(1_234_567, 100, 1_000).unwrap(),
            I256::try_from(1_134_567).unwrap()
        );
        assert_eq!(
            net_atoms_from_ack(-1_234_567, -100, 1_000).unwrap(),
            I256::try_from(-1_134_567).unwrap()
        );
        // 64-bit wraparound: q = i64::MAX, ack = -1 -> netLots wraps to i64::MIN.
        assert_eq!(
            net_atoms_from_ack(i128::from(i64::MAX), -1, 1).unwrap(),
            I256::try_from(i64::MIN).unwrap()
        );
        assert!(net_atoms_from_ack(5, 0, 0).is_err());
    }

    #[test]
    fn priority_fee_matches_contract_schedule() {
        // 25 Mwei floor, 100 pips/Mwei slope, 2500 pips cap.
        let floor = U256::from(25_000_000u64);
        assert_eq!(priority_fee_pips(U256::ZERO, 25, 100, 2500), 0);
        assert_eq!(priority_fee_pips(floor, 25, 100, 2500), 0);
        // 5.5 Mwei above floor -> floor(5.5 * 100) = 550 pips.
        assert_eq!(priority_fee_pips(floor + U256::from(5_500_000u64), 25, 100, 2500), 550);
        // Sub-unit truncation: 9_999 wei above floor -> floor(9_999 * 100 / 1_000_000) = 0.
        assert_eq!(priority_fee_pips(floor + U256::from(9_999u64), 25, 100, 2500), 0);
        // Cap reached at 25 Mwei excess (50 Mwei total) and saturates for huge tips.
        assert_eq!(priority_fee_pips(U256::from(50_000_000u64), 25, 100, 2500), 2500);
        assert_eq!(priority_fee_pips(U256::MAX, 25, 100, 2500), 2500);
    }

    #[test]
    fn gross_max_with_reserve_is_tight() {
        for (free, fee, proto) in [
            (0u64, 100u32, 0u32),
            (1, 500, 100),
            (1_000_000, 2_500, 500),
            (123_456_789, 10_000, 1_000),
            (999_999, 499_999, 1_000),
        ] {
            let free_u = U256::from(free);
            let g = gross_max_with_reserve(free_u, fee, proto).unwrap();
            let debit = |x: U256| {
                keep(x, fee).unwrap() + mul_div(x, U256::from(proto), fee_denom()).unwrap()
            };
            assert!(debit(g) <= free_u, "free={free} fee={fee} proto={proto} g={g}");
            assert!(
                debit(g + U256::from(1u8)) > free_u,
                "free={free} fee={fee} proto={proto} g={g}"
            );
        }
    }

    #[test]
    fn max_for_proto_fee_is_tight() {
        assert_eq!(max_for_proto_fee(U256::ZERO, 0), U256::MAX);
        for (owed_room, proto) in [(0u64, 1_000u32), (1, 1_000), (5, 250), (123_456, 777)] {
            let room = U256::from(owed_room);
            let x = max_for_proto_fee(room, proto);
            let pf = |v: U256| mul_div(v, U256::from(proto), fee_denom()).unwrap();
            assert!(pf(x) <= room, "owed_room={owed_room} proto={proto} x={x}");
            assert!(pf(x + U256::from(1u8)) > room, "owed_room={owed_room} proto={proto} x={x}");
        }
    }
}
