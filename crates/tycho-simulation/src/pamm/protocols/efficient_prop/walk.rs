//! A side's price for size on the front, to the base unit: what the front's named fill pays for an
//! input, as its walk computes it.
//!
//! A quote is 128 bits. Its low half is the price and each side's offset, its
//! high half what it says of each side's size; from the high half's bit 0: the bid's total (13
//! bits), the ask's total, the bid's ladder (12 bits), the ask's ladder, the bid's reference (7
//! bits), the ask's reference (`PropAMMWords`).
//! - A total is a 9-bit mantissa `m` and a 4-bit exponent `x`: `m x 4^x` board units of the token
//!   the side pays (the quote token on the bid, the base on the ask), a board unit `10^e` base
//!   units of it, `e` the pair word's board exponent of that token. The side is off where `m` is 0,
//!   or under 64 with `x` above 0.
//! - A ladder is a tier code (the first tier's share of the total: 1/16, 1/10, 1/8, 1/5, 1/4, 2/5,
//!   1/2 or the whole), the rungs less one (1 to 16 rungs) and a step: `(m + 1) x base x 2^x` ppm
//!   with `m` its low 3 bits and `x` its high 2, `base` the listing's step base (10, 5, 2 or 1 ppm,
//!   fixed for the listing's life, which `doorView` answers as `stepPpm`). The first tier fills at
//!   the side's offset; the rest is split into equal rungs, the last taking the remainder, rung `j`
//!   priced `j` steps further from the price.
//! - A reference is the side's running paid amount (its board word's 40-bit `filled`) as the maker
//!   read it, in units of `8 x 4^x` board units, rounded up, modulo 128. The side offers its total
//!   less what it has paid past that edge, from the edge itself while the board stands behind it
//!   ([`place`]).
//!
//! The walk starts where the side stands and takes each level in turn at its own price, the
//! lesser of what the level and the bound have left: where the input left is worth less than the
//! level's part it pays that worth and stops, else it pays the part for the input rounded up and
//! goes on. A named fill is all or nothing: the front refuses an input the walk does not take
//! whole, so a side that has sold its total, or whose quote switches it off, fills nothing.
//!
//! Every function here is transcribed operation for operation from the front
//! (`PropAMMWords.hTotal`, `hLadder`, `hRef` and `hPlace`; `PropAMMFront._ladder`, `_levelQ` and
//! `_unclamped`), in the same order and with the same roundings, each one the pool's.

use alloy::primitives::{B256, U256};
use serde::{Deserialize, Serialize};

/// Parts per million.
const PPM: u64 = 1_000_000;

/// Above exponent 0, a total's mantissa under this switches the side off.
const MANTISSA_FLOOR: u64 = 64;

/// The first tier's share of the total, by tier code, over [`TIER_DENOMINATOR`]
/// (`PropAMMWords.TIERS`, `0x5028_2014_100a_0805`).
const TIERS: [u64; 8] = [5, 8, 10, 16, 20, 32, 40, 80];

/// The first tier's denominator.
const TIER_DENOMINATOR: u64 = 80;

/// The step bases a listing may have, ppm (`PropAMMWords.STEP_BASES`).
const STEP_BASES_PPM: [u64; 4] = [10, 5, 2, 1];

/// A side's running paid amount in its board word, bits 52-91: 40 bits (`PropAMMWords.bFilled`).
const FILLED_BITS: usize = 40;

/// A price at or above `2^200` is refused where it enters the front (`PropAMMFront.PRICE_BOUND`).
const PRICE_BOUND_BITS: usize = 200;

/// The largest price exponent a desk answers: a quote of a larger one is off.
const MAX_PRICE_EXPONENT: u64 = 38;

/// A bid's output is scaled by 1e36 in the walk, an ask's by 2^96 (`PropAMMFront.ASK_SCALE`).
fn scale(bid: bool) -> U256 {
    if bid {
        U256::from(10u8).pow(U256::from(36u8))
    } else {
        U256::from(1u8) << 96usize
    }
}

fn bits(value: u64, shift: usize, width: usize) -> u64 {
    (value >> shift) & ((1u64 << width) - 1)
}

fn word_bits(value: U256, shift: usize, width: usize) -> u64 {
    ((value >> shift) & ((U256::from(1u8) << width) - U256::from(1u8))).to::<u64>()
}

/// A side's total, board units (zero where the side is off), and its exponent: `hTotal`.
fn total(high: u64, bid: bool) -> (u64, u64) {
    let field = high >> if bid { 0 } else { 13 };
    let mantissa = bits(field, 0, 9);
    let exponent = bits(field, 9, 4);
    let on = mantissa >= MANTISSA_FLOOR || exponent == 0;
    (if on { mantissa << (2 * exponent) } else { 0 }, exponent)
}

/// A side's ladder: the first tier's numerator over 80, the rungs (1 to 16) and the step, ppm, on a
/// listing whose step base is `base_ppm`: `hLadder`.
fn ladder(high: u64, bid: bool, base_ppm: u64) -> (u64, u64, u64) {
    let field = high >> if bid { 26 } else { 38 };
    let numerator = TIERS[usize::try_from(bits(field, 0, 3)).unwrap_or_default()];
    let rungs = bits(field, 3, 4) + 1;
    let step = ((bits(field, 7, 3) + 1) * base_ppm) << bits(field, 10, 2);
    (numerator, rungs, step)
}

/// A side's reference, 7 bits: `hRef`.
fn reference(high: u64, bid: bool) -> u64 {
    bits(high, if bid { 50 } else { 57 }, 7)
}

/// Where a side stands for a board whose running paid amount is `filled` (its 40 bits): its total
/// and what it has paid past its reference's edge, both board units, and the amount a named fill
/// starts from, `filled` lifted to the edge where the board stood within the window's top unit
/// behind it: `hPlace`. The place may pass the total; the side then has nothing left.
fn place(high: u64, bid: bool, filled: u64) -> (u64, u64, u64) {
    let (total, exponent) = total(high, bid);
    let shift = 3 + 2 * exponent;
    let window_mask = (0x80u64 << shift) - 1;
    let past = filled.wrapping_sub(reference(high, bid) << shift) & window_mask;
    // one where the board is within the window's top unit (past + unit - 1 reaches the window)
    let lift = (window_mask + 1 - past) * ((past + (1u64 << shift) - 1) >> (shift + 7));
    let paid = (past + lift) & window_mask;
    let lifted = (filled + lift) & ((1u64 << FILLED_BITS) - 1);
    (total, paid, lifted)
}

/// A quote as the front fills it, from where a reader finds it: its price's mantissa (the price
/// `M x 2^E` as one number; times ten to the pair word's price-unit exponent it is the anchor,
/// quote base units per base base unit times 1e36), each side's offset and its high half.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Quote {
    pub mantissa: u64,
    pub bid_offset_ppm: u64,
    pub ask_offset_ppm: u64,
    pub high: u64,
}

impl Quote {
    /// The quote of `doorView`'s standing word (`word`: bits 8-71 the price's mantissa, 136-151
    /// the bid's offset, 152-167 the ask's) and its first depth word (`depth[0]`, the high half in
    /// its low 64 bits).
    pub(super) fn of_view(word: U256, high: U256) -> Self {
        Self {
            mantissa: word_bits(word, 8, 64),
            bid_offset_ppm: word_bits(word, 136, 16),
            ask_offset_ppm: word_bits(word, 152, 16),
            high: word_bits(high, 0, 64),
        }
    }

    /// The quote a builder build's desk contract stores in a pair slot's
    /// quote word (`PropAMMDesk`, slot `0x100 + i`): the quote's 128 bits at bits 64-191, from
    /// their bit 0 the ask's offset (16 bits), the bid's (16), the price's mantissa `M` (26) and
    /// its binary exponent `E` (6), then the high half (64). A price of an exponent above 38 is
    /// off, as the desk answers it to the front.
    pub(super) fn of_desk_word(word: B256) -> Self {
        let word = U256::from_be_bytes(word.0);
        let exponent = word_bits(word, 122, 6);
        let mantissa = word_bits(word, 96, 26);
        Self {
            mantissa: if exponent > MAX_PRICE_EXPONENT { 0 } else { mantissa << exponent },
            bid_offset_ppm: word_bits(word, 80, 16),
            ask_offset_ppm: word_bits(word, 64, 16),
            high: word_bits(word, 128, 64),
        }
    }
}

/// One side of a listing as the front's walk reads it, on a listing that reads no price print (so
/// no fence clamps its levels): its anchor, offset, total and place in base units of the token it
/// pays, its high half and its listing's step base.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct SideWalk {
    /// The pool's bid (the taker sells base, the side pays the quote token) or its ask.
    pub bid: bool,
    /// The quote's price, quote base units per base base unit, times 1e36.
    pub anchor: U256,
    /// The side's offset, ppm: the first tier's discount, which each rung steps on from.
    pub offset_ppm: u64,
    /// The side's total, base units of the token it pays.
    pub total: U256,
    /// What it has paid past its reference's edge, base units of that token: where it stands.
    pub cursor: U256,
    /// The quote's high half, for the side's ladder.
    pub high: u64,
    /// The listing's step base, ppm.
    pub step_base_ppm: u64,
}

impl SideWalk {
    /// Side `bid` of `quote` on a pair whose word is `pair_word`, its board word `board`, on a
    /// listing whose step base is `step_base_ppm`: `None` where that is not one of the four bases
    /// or the price is zero or at the front's bound, which the front refuses.
    pub(super) fn of(
        quote: &Quote,
        bid: bool,
        pair_word: U256,
        board: U256,
        step_base_ppm: u64,
    ) -> Option<Self> {
        if quote.mantissa == 0 {
            return None;
        }
        // the board unit counts the token the side pays: the quote's on the bid (pair word bits
        // 120-127), the base's on the ask (112-119)
        let unit = U256::from(10u8).checked_pow(U256::from(word_bits(
            pair_word,
            if bid { 120 } else { 112 },
            8,
        )))?;
        let price_unit = U256::from(10u8).checked_pow(U256::from(word_bits(pair_word, 96, 8)))?;
        let anchor = U256::from(quote.mantissa).checked_mul(price_unit)?;
        if anchor >> PRICE_BOUND_BITS != U256::ZERO {
            return None;
        }
        let (total, paid, _) = place(quote.high, bid, word_bits(board, 52, FILLED_BITS));
        let walk = Self {
            bid,
            anchor,
            offset_ppm: if bid { quote.bid_offset_ppm } else { quote.ask_offset_ppm },
            total: U256::from(total).checked_mul(unit)?,
            cursor: U256::from(paid).checked_mul(unit)?,
            high: quote.high,
            step_base_ppm,
        };
        walk.in_range().then_some(walk)
    }

    /// Whether its step base is one of the four a listing may have and its offset is under the
    /// whole price, so that no level's discount passes a `u64`.
    pub(super) fn in_range(&self) -> bool {
        STEP_BASES_PPM.contains(&self.step_base_ppm) && self.offset_ppm < PPM
    }

    /// A level's output per input base unit at discount `discount_ppm` off the anchor, scaled:
    /// the bid's price rounded down, the ask's `1e36 x 2^96` over its price rounded up; zero where
    /// the discount reaches the whole price (`_levelQ` with no fence, over `_unclamped`).
    fn rate(&self, discount_ppm: u64) -> Option<U256> {
        if discount_ppm >= PPM {
            return Some(U256::ZERO);
        }
        let ppm = U256::from(PPM);
        let rest = U256::from(PPM - discount_ppm);
        if self.bid {
            return Some(self.anchor.checked_mul(rest)? / ppm);
        }
        let price = self
            .anchor
            .checked_mul(ppm)?
            .div_ceil(rest);
        if price.is_zero() {
            return Some(U256::ZERO);
        }
        Some(scale(true).checked_mul(scale(false))? / price)
    }

    /// The walk of `input` (`PropAMMFront._ladder`, as a quote and a named fill run it): the input
    /// it takes and the output it pays, base units, bound by what the side has left alone. The
    /// front takes the input whole or refuses it, so a fill of `input` pays the output only where
    /// the input taken is all of it. `None` only where a product passes 2^256, which the front's
    /// own bounds exclude.
    pub(super) fn walk(&self, input: U256) -> Option<(U256, U256)> {
        let unit = scale(self.bid);
        let mut pos = self.cursor;
        if input.is_zero() || pos >= self.total {
            return Some((U256::ZERO, U256::ZERO));
        }
        let mut bound = self.total - pos;
        let mut rest = input;
        let mut scaled = U256::ZERO;
        let mut discount = self.offset_ppm;
        let (numerator, rungs, step) = ladder(self.high, self.bid, self.step_base_ppm);
        // level 0 ends at the tier, level j at the tier and j rungs, the last at the total
        let mut end = self
            .total
            .checked_mul(U256::from(numerator))? /
            U256::from(TIER_DENOMINATOR);
        let rung = (self.total - end) / U256::from(rungs);
        let mut level = 0;
        loop {
            if level == rungs {
                end = self.total;
            }
            if pos < end {
                let part = (end - pos).min(bound);
                let rate = self.rate(discount)?;
                if rate.is_zero() {
                    break;
                }
                let need = part.checked_mul(unit)?.div_ceil(rate);
                if rest < need {
                    // the input left is worth less than the level's part: it pays that worth
                    scaled = scaled.checked_add(rest.checked_mul(rate)?)?;
                    rest = U256::ZERO;
                    break;
                }
                scaled = scaled.checked_add(part.checked_mul(unit)?)?;
                rest -= need;
                bound -= part;
                pos += part;
                if rest.is_zero() || bound.is_zero() {
                    break;
                }
            }
            if level == rungs {
                break;
            }
            end = end.checked_add(rung)?;
            discount += step;
            level += 1;
        }
        Some((input - rest, scaled / unit))
    }

    /// The inputs at which the walk leaves each level it reaches from where the side stands,
    /// ascending: an input at one of them buys every level up to it whole, and between two of them
    /// the output is one level's line, floored once. The last is the input that buys all the side
    /// has left. Empty where the side has nothing left or no price.
    pub(super) fn level_ends(&self) -> Vec<U256> {
        let mut ends = Vec::new();
        let unit = scale(self.bid);
        let mut pos = self.cursor;
        if pos >= self.total {
            return ends;
        }
        let (numerator, rungs, step) = ladder(self.high, self.bid, self.step_base_ppm);
        let Some(tier) = self
            .total
            .checked_mul(U256::from(numerator))
        else {
            return ends;
        };
        let mut end = tier / U256::from(TIER_DENOMINATOR);
        let rung = (self.total - end) / U256::from(rungs);
        let mut discount = self.offset_ppm;
        let mut input = U256::ZERO;
        for level in 0..=rungs {
            if level == rungs {
                end = self.total;
            }
            if pos < end {
                let need = self.rate(discount).and_then(|rate| {
                    (!rate.is_zero()).then_some(())?;
                    Some(
                        (end - pos)
                            .checked_mul(unit)?
                            .div_ceil(rate),
                    )
                });
                let Some(next) = need.and_then(|need| input.checked_add(need)) else {
                    break;
                };
                input = next;
                pos = end;
                ends.push(input);
            }
            end = end.saturating_add(rung);
            discount += step;
        }
        ends
    }
}

#[cfg(test)]
mod tests {
    //! The vectors are the contract test tree's own: its reference model (`LadderRef`, which the
    //! front's ladder suite holds the front to at every fill) on its fixture (`LadderKit`: WETH and
    //! USDC, the price `P36_HELD`, an offset of 100 ppm, board units of a cent and of a millionth
    //! of a WETH), each figure computed from that model and checked against the three the suite
    //! pins to the unit (`test_theSplitsDustIsUnderOneInputUnitAndUnderTheExactPrice`).
    use rstest::rstest;

    use super::*;

    /// The fixture's price as a desk holds it: 2,500 USDC a WETH cut to a 26-bit mantissa under a
    /// binary exponent (`PropAMMFixture.PHAT_HELD`).
    const PHAT_HELD: u64 = (2_500_000_000_000_000 >> 26) << 26;

    /// WETH/USDC's pair word as the fixture's front writes it, the fields the walk reads: the
    /// price-unit exponent 12 (bits 96-103), the base's board exponent 12 (112-119, WETH's 18 less
    /// 6) and the quote's 4 (120-127, USDC's 6 less 2, a listed quote asset).
    fn pair_word() -> U256 {
        (U256::from(12u8) << 96usize) |
            (U256::from(12u8) << 112usize) |
            (U256::from(4u8) << 120usize)
    }

    /// The fixture's word: the price, both offsets 100 ppm.
    fn quote(high: u64) -> Quote {
        Quote { mantissa: PHAT_HELD, bid_offset_ppm: 100, ask_offset_ppm: 100, high }
    }

    /// One side's fields as `LadderRef.fields` gives them: its total (13 bits), its ladder (12)
    /// and its reference (7).
    #[derive(Clone, Copy, Debug)]
    struct Fields {
        total: u64,
        ladder: u64,
        reference: u64,
    }

    /// A side of `m x 4^x`, its tier code, rungs, step fields and reference.
    fn side(
        m: u64,
        x: u64,
        tier: u64,
        rungs: u64,
        step_m: u64,
        step_x: u64,
        reference: u64,
    ) -> Fields {
        assert!(m < 512 && x < 16 && tier < 8 && (1..=16).contains(&rungs) && step_m < 8);
        assert!(step_x < 4 && reference < 128);
        let ladder = tier | ((rungs - 1) << 3) | ((step_m | (step_x << 3)) << 7);
        Fields { total: m | (x << 9), ladder, reference }
    }

    /// The high half of `bid` and `ask`, as `LadderRef.high` packs it.
    fn high(bid: Fields, ask: Fields) -> u64 {
        bid.total |
            (ask.total << 13) |
            (bid.ladder << 26) |
            (ask.ladder << 38) |
            (bid.reference << 50) |
            (ask.reference << 57)
    }

    /// What a side has left, board units: its total less its place, not below zero (`hLeft`,
    /// which `doorView` answers times the board unit).
    fn left(high: u64, bid: bool, filled: u64) -> u64 {
        let (total, paid, _) = place(high, bid, filled);
        total.saturating_sub(paid)
    }

    /// A side off: mantissa 0, one rung.
    fn off() -> Fields {
        side(0, 0, 0, 1, 0, 0, 0)
    }

    /// Side `bid` of `high`, standing at its reference's edge (a board at 0 under a reference of
    /// 0), on a listing of step base `base_ppm`.
    fn walk_of(high: u64, bid: bool, base_ppm: u64) -> SideWalk {
        SideWalk::of(&quote(high), bid, pair_word(), U256::ZERO, base_ppm).unwrap()
    }

    fn u(value: u128) -> U256 {
        U256::from(value)
    }

    // ---------------------------------------------------------------- the format

    /// The model packs its sides as the front reads them: the fixture's high halves, from
    /// `LadderRef.high`, each side read back.
    #[rstest]
    #[case::the_split_s_ask(high(off(), side(320, 6, 0, 4, 4, 0, 0)), 0x8600_01a8_0000)]
    #[case::a_tier_under_a_unit(high(side(64, 6, 0, 4, 4, 1, 0), off()), 0x18_6000_0c40)]
    #[case::the_step_bases_bid(high(side(320, 6, 2, 8, 3, 1, 0), off()), 0x16_e800_0d40)]
    #[case::the_step_bases_ask(high(off(), side(320, 7, 2, 8, 3, 1, 0)), 0x1_6e80_01e8_0000)]
    fn a_high_half_is_packed_as_the_models(#[case] packed: u64, #[case] want: u64) {
        assert_eq!(packed, want);
    }

    /// A total is `m x 4^x` board units, and the side is off where `m` is 0 or, above exponent
    /// 0, under the floor of 64.
    #[rstest]
    #[case::mantissa_zero(0, 0, 0)]
    #[case::mantissa_zero_exponent_six(0, 6, 0)]
    #[case::under_the_floor_above_exponent_zero(63, 1, 0)]
    #[case::one_under_the_floor_at_exponent_fifteen(63, 15, 0)]
    #[case::at_the_floor(64, 1, 256)]
    #[case::under_the_floor_at_exponent_zero(1, 0, 1)]
    #[case::sixty_three_at_exponent_zero(63, 0, 63)]
    #[case::the_largest(511, 15, 511 << 30)]
    #[case::the_fixture_s_bid(320, 6, 1_310_720)]
    fn a_total_is_its_mantissa_times_four_to_its_exponent(
        #[case] m: u64,
        #[case] x: u64,
        #[case] board_units: u64,
    ) {
        let bid = side(m, x, 0, 1, 0, 0, 0);
        let h = high(bid, bid);
        assert_eq!(total(h, true), (board_units, x));
        assert_eq!(total(h, false), (board_units, x));
    }

    /// The step is `(m + 1) x base x 2^x`, at each of the four bases: 10 to 640 ppm at 10, 1 to 64
    /// at 1, and the tier codes' shares and the rungs read back.
    #[rstest]
    #[case::smallest_at_ten(0, 0, 10, 10)]
    #[case::largest_at_ten(7, 3, 10, 640)]
    #[case::the_suite_s_at_five(3, 1, 5, 40)]
    #[case::the_suite_s_at_two(3, 1, 2, 16)]
    #[case::smallest_at_one(0, 0, 1, 1)]
    #[case::largest_at_one(7, 3, 1, 64)]
    fn a_step_is_its_fields_times_the_listing_s_base(
        #[case] step_m: u64,
        #[case] step_x: u64,
        #[case] base: u64,
        #[case] step: u64,
    ) {
        for (tier, numerator) in (0u64..).zip(TIERS) {
            let rungs = 1 + tier * 2;
            let h = high(off(), side(100, 3, tier, rungs, step_m, step_x, 0));
            assert_eq!(ladder(h, false, base), (numerator, rungs, step));
        }
    }

    // ---------------------------------------------------------------- the place

    /// A board three units behind its reference's edge stands at the edge: nothing paid past it,
    /// and a named fill starts from the edge (`LadderCredit`: "the board stood three cents behind
    /// the edge"). Past the edge, the place is the amount past it.
    #[test]
    fn a_board_behind_its_edge_is_lifted_to_it_and_one_past_it_is_placed_past_it() {
        // 320 x 4^6 cents; a unit of 8 x 4^6 = 32,768 board units; the reference the 1,000th
        // unit's edge (1,000 mod 128 = 104)
        let h = 0x1a0_0008_7000_0d40;
        assert_eq!(h, high(side(320, 6, 4, 4, 4, 0, 104), off()));

        assert_eq!(place(h, true, 32_767_997), (1_310_720, 0, 32_768_000));
        assert_eq!(left(h, true, 32_767_997), 1_310_720);
        assert_eq!(place(h, true, 32_768_777), (1_310_720, 777, 32_768_777));
        assert_eq!(left(h, true, 32_768_777), 1_310_720 - 777);
    }

    /// A board one unit under its 40-bit field's top, under a reference rounded up to the top (0
    /// modulo 128 at exponent 15): its place is 0, and the fill starts from the field's wrap.
    #[test]
    fn the_field_s_top_is_crossed_exactly() {
        let h = high(side(511, 15, 7, 1, 0, 0, 0), off());
        assert_eq!(h, 0x1c00_1fff);

        assert_eq!(place(h, true, (1 << 40) - 1), (511 << 30, 0, 0));
    }

    /// A side whose place reaches its total has nothing left.
    #[test]
    fn a_side_paid_to_its_total_has_nothing_left() {
        let h = high(side(64, 1, 7, 1, 0, 0, 0), off());
        assert_eq!(left(h, true, 255), 1);
        assert_eq!(left(h, true, 256), 0);
        assert_eq!(left(h, true, 300), 0);
    }

    // ---------------------------------------------------------------- the walk

    /// The split's dust, pinned by the suite: an ask of 320 x 4^6 millionths of a WETH, a sixteenth
    /// in its tier and four rungs 50 ppm apart. The whole order of 204,820,476 + 200,000,000 USDC
    /// units pays 161,908,001,714,196,381 wei; its first piece, one input unit under the tier's
    /// whole need, pays 81,919,999,746,160,381 and lands the board on the tier's edge, from where
    /// the rest pays 79,988,002,114,136,391.
    #[test]
    fn the_split_s_dust_is_the_suite_s_to_the_unit() {
        let h = high(off(), side(320, 6, 0, 4, 4, 0, 0));
        let ask = walk_of(h, false, 10);
        let (first, rest) = (u(204_820_476), u(200_000_000));

        assert_eq!(ask.walk(first + rest), Some((first + rest, u(161_908_001_714_196_381))));
        assert_eq!(ask.walk(first), Some((first, u(81_919_999_746_160_381))));
        // the first piece's output in board units, rounded up, is the tier: 81,920 board units
        let at_tier =
            SideWalk::of(&quote(h), false, pair_word(), U256::from(81_920u64) << 52, 10).unwrap();
        assert_eq!(at_tier.cursor, u(81_920_000_000_000_000));
        assert_eq!(at_tier.walk(rest), Some((rest, u(79_988_002_114_136_391))));
        assert_eq!(
            u(81_919_999_746_160_381) + u(79_988_002_114_136_391),
            u(161_908_001_860_296_772)
        );
    }

    /// A tier under one reference unit, 163.84 USDC, bought whole at the tier's price by the input
    /// that buys exactly it.
    #[test]
    fn a_tier_under_a_unit_is_bought_whole_at_its_price() {
        let bid = walk_of(high(side(64, 6, 0, 4, 4, 1, 0), off()), true, 10);
        let x = u(65_542_555_987_759_133);

        assert_eq!(bid.level_ends()[0], x);
        assert_eq!(bid.walk(x), Some((x, u(163_840_000))));
        // one wei less buys the tier's worth less, at the tier's price
        let (taken, out) = bid.walk(x - u(1)).unwrap();
        assert_eq!(taken, x - u(1));
        assert!(out < u(163_840_000));
    }

    /// The ladder at each step base on each side: the whole total sold for the suite's input, the
    /// walk at every eighth of it, and four levels bought whole (`LadderCases`,
    /// `test_theLadderAtEachStepBaseIsTheModelsToTheUnit`, tier code 2, eight rungs, step fields 3
    /// and 1).
    #[rstest]
    #[case::bid_at_10(true, 10, 5_245_057_065_904_181_042, [1_638_916_340, 3_277_685_136, 4_916_306_397, 6_554_780_133, 8_193_106_351, 9_831_285_063, 11_469_316_276, 13_107_200_000], 2_376_193_012_228_262_397)]
    #[case::ask_at_10(false, 10, 13_112_641_976, [655_566_536_022_282_885, 1_311_074_054_557_766_286, 1_966_522_558_876_033_903, 2_621_912_053_194_885_845, 3_277_242_540_534_898_194, 3_932_514_025_118_511_061, 4_587_726_510_370_868_535, 5_242_880_000_000_000_000], 5_940_482_219)]
    #[case::bid_at_5(true, 5, 5_244_230_585_092_634_828, [1_638_658_121, 3_277_242_490, 4_915_753_107, 6_554_189_974, 8_192_553_095, 9_830_842_471, 11_469_058_105, 13_107_200_000], 2_376_055_320_539_388_632)]
    #[case::ask_at_5(false, 5, 13_110_575_776, [655_463_248_745_880_933, 1_310_896_996_050_558_512, 1_966_301_242_921_448_374, 2_621_675_990_112_446_540, 3_277_021_238_377_769_030, 3_932_336_988_871_815_874, 4_587_623_242_749_243_103, 5_242_880_000_000_000_000], 5_940_137_990)]
    #[case::bid_at_2(true, 2, 5_243_734_876_499_023_732, [1_638_503_237, 3_276_976_977, 4_915_421_220, 6_553_835_967, 8_192_221_218, 9_830_576_974, 11_468_903_234, 13_107_200_000], 2_375_972_717_865_333_872)]
    #[case::ask_at_2(false, 2, 13_109_336_503, [655_401_294_410_384_238, 1_310_790_790_754_181_835, 1_966_168_488_125_917_176, 2_621_534_386_966_115_074, 3_276_888_487_315_372_331, 3_932_230_789_614_232_957, 4_587_561_293_903_325_754, 5_242_880_000_000_000_000], 5_939_931_483)]
    #[case::bid_at_1(true, 1, 5_243_569_670_269_655_695, [1_638_451_616, 3_276_888_485, 4_915_310_606, 6_553_717_980, 8_192_110_606, 9_830_488_484, 11_468_851_616, 13_107_200_000], 2_375_945_185_696_813_059)]
    #[case::ask_at_1(false, 1, 13_108_923_488, [655_380_646_570_475_302, 1_310_755_394_237_735_881, 1_966_124_242_965_782_947, 2_621_487_192_464_790_892, 3_276_844_242_844_890_920, 3_932_195_394_216_214_233, 4_587_540_646_688_892_034, 5_242_880_000_000_000_000], 5_939_862_652)]
    fn the_ladder_at_each_step_base_is_the_suite_s_to_the_unit(
        #[case] bid: bool,
        #[case] base: u64,
        #[case] whole: u128,
        #[case] eighths: [u128; 8],
        #[case] four_levels: u128,
    ) {
        let fields = side(320, if bid { 6 } else { 7 }, 2, 8, 3, 1, 0);
        let h = if bid { high(fields, off()) } else { high(off(), fields) };
        let walk = walk_of(h, bid, base);
        let total = if bid { u(13_107_200_000) } else { u(5_242_880_000_000_000_000) };

        assert_eq!(walk.total, total);
        assert_eq!(walk.level_ends().last(), Some(&u(whole)));
        assert_eq!(walk.walk(u(whole)), Some((u(whole), total)));
        for (k, want) in (1u128..=8).zip(eighths) {
            let x = u(whole * k / 8);
            assert_eq!(walk.walk(x), Some((x, u(want))), "the {k}th eighth");
        }
        // the tier (an eighth of the total) and three of the eight equal rungs of the rest,
        // bought whole
        assert_eq!(walk.level_ends()[3], u(four_levels));
        let bought = if bid { u(5_939_200_000) } else { u(2_375_680_000_000_000_000) };
        assert_eq!(walk.walk(u(four_levels)), Some((u(four_levels), bought)));
    }

    /// The pro maker's three ladders, a total of 152 x 4^8 cents (99,614.72 USDC) at an offset of
    /// 0: the suite's input sells the whole total
    /// (`test_thePromakersThreeLaddersGiveAwayTheDesignsFigures`).
    #[rstest]
    #[case::forty_percent_then_nine_at_fifty_ppm(5, 0, 39_851_867_829_864_093_852)]
    #[case::twenty_percent_then_nine_at_a_hundred(3, 1, 39_861_837_510_245_467_900)]
    #[case::ten_percent_then_nine_at_a_hundred(1, 1, 39_863_831_067_380_702_755)]
    fn the_pro_maker_s_ladders_sell_their_whole_total(
        #[case] tier: u64,
        #[case] step_x: u64,
        #[case] whole: u128,
    ) {
        let h = high(side(152, 8, tier, 9, 4, step_x, 0), off());
        let walk = SideWalk::of(
            &Quote { bid_offset_ppm: 0, ..quote(h) },
            true,
            pair_word(),
            U256::ZERO,
            10,
        )
        .unwrap();

        assert_eq!(walk.level_ends().len(), 10);
        assert_eq!(walk.walk(u(whole)), Some((u(whole), u(99_614_720_000))));
        // a wei more is not taken: the side has nothing left past its total
        assert_eq!(walk.walk(u(whole + 1)), Some((u(whole), u(99_614_720_000))));
    }

    /// A side its quote switches off, or one sold to its total, takes nothing: the front refuses
    /// every input there.
    #[rstest]
    #[case::mantissa_zero(side(0, 6, 7, 1, 4, 0, 0), 0)]
    #[case::under_the_floor(side(63, 6, 7, 1, 4, 0, 0), 0)]
    #[case::sold_out(side(64, 1, 7, 1, 4, 0, 0), 256)]
    fn a_side_off_or_sold_out_takes_nothing(#[case] fields: Fields, #[case] filled: u64) {
        let h = high(fields, off());
        let walk =
            SideWalk::of(&quote(h), true, pair_word(), U256::from(filled) << 52, 10).unwrap();

        assert_eq!(walk.walk(u(1_000_000_000_000_000_000)), Some((U256::ZERO, U256::ZERO)));
        assert!(walk.level_ends().is_empty());
    }

    /// An input past what the side has left is not taken whole: the walk stops at the total.
    #[test]
    fn an_input_past_what_is_left_is_not_taken_whole() {
        let walk = walk_of(high(side(64, 6, 0, 4, 4, 1, 0), off()), true, 10);
        let all = *walk.level_ends().last().unwrap();
        let (taken, out) = walk.walk(all * u(2)).unwrap();

        assert_eq!(taken, all);
        assert_eq!(out, walk.total);
    }

    /// The listing's step base must be one of the four, and the price neither zero nor at the
    /// front's bound.
    #[rstest]
    #[case::a_base_of_three(Quote { ..quote(0) }, 3, false)]
    #[case::a_base_of_zero(Quote { ..quote(0) }, 0, false)]
    #[case::a_price_of_zero(Quote { mantissa: 0, ..quote(0) }, 10, false)]
    #[case::each_base(Quote { ..quote(0) }, 1, true)]
    fn a_side_is_walked_only_at_a_known_base_and_a_price(
        #[case] quote: Quote,
        #[case] base: u64,
        #[case] walked: bool,
    ) {
        assert_eq!(SideWalk::of(&quote, true, pair_word(), U256::ZERO, base).is_some(), walked);
    }

    /// The quote a builder desk stores, and the one `doorView` answers, read alike: the ask's
    /// offset at the quote's bit 0, the bid's at 16, `M` at 32 and `E` at 58, the high half above,
    /// all 64 bits up in the desk's word; the price `M << E` where `doorView`'s word holds it at
    /// bit 8, and nothing for an exponent past 38.
    #[test]
    fn a_desk_word_and_the_view_read_as_one_quote() {
        let high = high(side(320, 6, 0, 4, 4, 1, 3), side(200, 7, 2, 8, 3, 1, 5));
        let (m, e) = (37_252_902u64, 26u64);
        let stored = (U256::from(77u8) << 64usize) |
            (U256::from(91u8) << 80usize) |
            (U256::from(m) << 96usize) |
            (U256::from(e) << 122usize) |
            (U256::from(high) << 128usize) |
            U256::from(0xdead_beefu32);
        let view_word = (U256::from(m << e) << 8usize) |
            (U256::from(91u8) << 136usize) |
            (U256::from(77u8) << 152usize) |
            U256::from(1u8);
        let want = Quote { mantissa: m << e, bid_offset_ppm: 91, ask_offset_ppm: 77, high };

        assert_eq!(Quote::of_desk_word(B256::from(stored)), want);
        assert_eq!(Quote::of_view(view_word, U256::from(high)), want);
        let off = stored | (U256::from(39u8) << 122usize);
        assert_eq!(Quote::of_desk_word(B256::from(off)).mantissa, 0);
    }
}
