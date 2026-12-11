//! The gas of a swap, from the work it ran.
//!
//! The target is what the swap adds to a route through Tycho's router: the pair's `swapWithHint`
//! called alone with everything cold, less the 24,500 gas the route saves on it, or for a later
//! swap of the same transaction on the pair, the pair's call inside the route. The route saves
//! that much because its router has already touched the pair and the input token, and holds some
//! of the output token the pair pays it. A router that holds none pays for a new balance instead:
//! buying EV on the EV/WETH pair costs 8,375 more than the call alone, 32,875 more than the
//! target.
//!
//! The port counts the steps whose number varies between swaps; each costs a constant. A solve of
//! the curve costs its steps, each kind its own. The read of the order book's budgets and a word a
//! fill writes from zero were measured on their own call frames, a cell's booking on the flip
//! library's, scaled down to their median. The others were fitted on 31,711 swaps traced on 695
//! states of the three pairs (live ones, after trades, with orders and liquidity cells around the
//! price, with loans on one side or both, due or not, and later swaps of a transaction) by least
//! squares of the relative error, each kind of state, each pair and each direction of a later swap
//! weighing alike, an estimate over the measure weighing six times one under it for a swap's own
//! steps, three times for what a later swap saves: where the estimate misses, it reads low.
//!
//! On 5,562 first swaps of 88 other states, the median error is -0.4%, half of the estimates are
//! within 0.8% and 9 in 10 within 2.3%; none is more than 7% under or 6% over. By pair and kind of
//! state, the median goes from -1.7% to +0.3%.
//!
//! A later swap saves what the first one warmed: more when it walks the order book, reads its
//! budgets or checks loans, as the first one most often did too, and less the more it prices the
//! curve. Of 1,364 later swaps, the median error is -1.0% and half are within 2.1%; those back the
//! other way read 2.5% low at the median, one reaching a book the first swap left cold up to 21%
//! low.

use std::cell::Cell;

use super::pair::{sweep::OrderFill, ExecBucket, Side, SpotCache, SpotKey, State, U256};

/// The steps of a swap whose number varies from one swap to another and drives its gas. The port
/// counts them as it runs.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Work {
    /// Lookups of the curve's spot cache, one before each pricing of the curve.
    pub(super) spot_lookups: u32,
    /// Those of them that miss the cache: the curve is solved again.
    pub(super) spot_misses: u32,
    /// Runs of the curve's solvers.
    pub(super) solves: u32,
    /// Newton steps of the invariant's solver.
    pub(super) d_steps: u32,
    /// Newton steps of a balance's solver.
    pub(super) y_steps: u32,
    /// Cubic seeds a balance's solver starts from.
    pub(super) cubic_seeds: u32,
    /// Points the root-find of the effective state evaluates at a target price.
    pub(super) target_points: u32,
    /// LP fees of a pair whose fee is dynamic: each solves a balance once more.
    pub(super) dynamic_fees: u32,
    /// Reads of the order book's delivery budgets, at most one: the swap reaches the book.
    pub(super) budgets: u32,
    /// Plans of how the input splits between the orders on its path and the curve, at most one.
    pub(super) books: u32,
    /// Searches of that split's boundary.
    pub(super) boundaries: u32,
    /// Ticks of orders the swap's fill reaches.
    pub(super) order_ticks: u32,
    /// Fills of a tick's orders, lent or not, that consume their slot whole and close it: a tick
    /// holding both kinds fills twice.
    pub(super) closes: u32,
    /// Fills that consume whole a slot holding only a liquidity cell's share: it drains in place.
    pub(super) drains: u32,
    /// Fills that leave their slot resting.
    pub(super) partials: u32,
    /// Storage words the fills write from zero: a slot's first proceeds and accumulator, a fresh
    /// slot's custody and factor, the first claim on the output side.
    pub(super) fill_words: u32,
    /// Liquidity cells' shares a fill books again on the other side of their tick.
    pub(super) bookings: u32,
    /// Those of them booked into a slot that is no longer fresh, one that holds orders or the rest
    /// of a share a fill already took part of: they join its bucket.
    pub(super) joins: u32,
    /// Storage words those bookings write from zero in their slot (its pot, the versions of its
    /// tick pair) or their cell (its idle word).
    pub(super) fresh_words: u32,
    /// Words of the side's bitmap those bookings write from zero.
    pub(super) bitmap_words: u32,
    /// Ticks of loans the liquidation reaches, a tick its gate refuses included.
    pub(super) loan_ticks: u32,
    /// Walks of the order bitmap of the side the swap takes from, at most one: orders rest on the
    /// side and a tick may fill.
    pub(super) walks: u32,
    /// Ticks those walks collect, best price first, at most `maxFillTicks`.
    pub(super) collected: u32,
    /// Fills of a lent sub-bucket that move something: the lent orders' shares come back to the
    /// lending side.
    pub(super) lent_legs: u32,
    /// Sides holding loans when the swap looks for loans due: each prices its lending tick.
    pub(super) loan_sides: u32,
}

thread_local! {
    /// Whether `counted` runs on this thread: only then does a step count.
    static COUNTING: Cell<bool> = const { Cell::new(false) };
    /// The work of the swap `counted` runs on this thread.
    static WORK: Cell<Work> = Cell::new(Work::default());
}

/// Counts `n` more steps of the swap `counted` runs on this thread.
fn add(step: impl FnOnce(&mut Work) -> &mut u32, n: u32) {
    if COUNTING.get() {
        let mut work = WORK.get();
        *step(&mut work) += n;
        WORK.set(work);
    }
}

/// Counts one more step of the swap `counted` runs on this thread. The limits and the spot price
/// run the same functions outside it, and count nothing.
pub(super) fn count(step: impl FnOnce(&mut Work) -> &mut u32) {
    add(step, 1);
}

/// The bitmap region `execBitmap` never records in `top`: the one of every 16-bit tick.
const HOME_REGION: i64 = 0x80;

/// Counts a liquidity cell's booking into its leg of `is_token0` at `tick`, and the storage words
/// it is about to write from zero, read from the state before it: a word set from zero costs
/// 20,000 gas, one already set 2,900. A booking into the leg's pot writes the slot's pot, the
/// versions of the two ticks that share a word, and the bit of the side's `execBitmap`, whose word,
/// bit of `mid` and bit of `top` are written when the bit is the first one of each; a booking kept
/// idle writes the cell's idle word.
pub(super) fn booking(state: &State, is_token0: bool, tick: i32, idle: bool) {
    if !COUNTING.get() {
        return;
    }
    let (fresh, bitmap) = if idle {
        let cell = state
            .cells
            .binary_search_by_key(&tick, |c| c.tick)
            .map(|i| state.cells[i].cell)
            .unwrap_or_default();
        (u32::from(cell.idle0.is_zero() && cell.idle1.is_zero()), 0)
    } else {
        let grid = state.exec(Side::of(is_token0));
        let pot = grid
            .sub(tick, false)
            .bucket
            .pot_norm
            .is_zero();
        let unversioned = |t: i32| {
            [false, true].iter().all(|&lent| {
                let leg = grid.sub(t, lent);
                leg.version == 0 && leg.tag == 0
            })
        };
        let pair = tick & !1;
        let versions = unversioned(pair) && unversioned(pair + 1);
        // `UniPoolPairUtils._calcBitmapIndex`: `(0x807fff - tick) mod 2^24`, a word of 256 bits, a
        // region of 256 words
        let index = |t: i32| (0x807fff - i64::from(t)) & 0xff_ffff;
        let at = index(tick);
        let none_set = |same: &dyn Fn(i64) -> bool| {
            !grid
                .ticks
                .iter()
                .any(|t| t.populated && same(index(t.tick)))
        };
        // each is zero when no set bit falls under it: the word, its region (its bit of `mid`) and,
        // outside the home region, every region `top` records
        let word = none_set(&|i| i >> 8 == at >> 8);
        let mid = none_set(&|i| i >> 16 == at >> 16);
        let top = at >> 16 != HOME_REGION && none_set(&|i| i >> 16 != HOME_REGION);
        (u32::from(pot) + u32::from(versions), u32::from(word) + u32::from(mid) + u32::from(top))
    };
    add(|work| &mut work.bookings, 1);
    add(|work| &mut work.fresh_words, fresh);
    add(|work| &mut work.bitmap_words, bitmap);
}

/// Counts the storage words a fill that leaves `bucket` resting is about to write from zero: its
/// proceeds, when the slot holds none yet, and its accumulator, when it is zero and the fill
/// advances it (the members hold a norm).
pub(super) fn filling(bucket: &ExecBucket, kept_proceeds: U256, is_lent: bool) {
    if !COUNTING.get() || kept_proceeds.is_zero() {
        return;
    }
    let norm = if is_lent { bucket.order_norm_shares } else { bucket.order_fixed_norm };
    let proceeds = bucket.output_owed.is_zero();
    let acc = bucket.yield_fill_acc.is_zero() && !norm.is_zero();
    add(|work| &mut work.fill_words, u32::from(proceeds) + u32::from(acc));
}

/// Counts the storage words a fill that leaves a FRESH `bucket` resting is about to write from
/// zero: its custody, over a word never written, and the word of its factor and scale, when its
/// tag carried them alone.
pub(super) fn fresh_custody(bucket: &ExecBucket, custody_debit: U256) {
    if !COUNTING.get() {
        return;
    }
    let custody = bucket.filled_yield_value.is_zero() && bucket.pot_norm > custody_debit;
    let factor = bucket.remaining_factor.is_zero() && bucket.count == 0 && bucket.scale == 0;
    add(|work| &mut work.fill_words, u32::from(custody) + u32::from(factor));
}

/// Counts the output side's claims word (`fillClaimsOwed`) a fill reserving `fill`'s output is
/// about to write from zero: when nothing is owed there yet.
pub(super) fn claiming(state: &State, is_token0_out: bool, fill: &OrderFill) {
    if !COUNTING.get() ||
        fill.kept_proceeds.is_zero() ||
        (fill.filled_input.is_zero() && fill.maker_output.is_zero())
    {
        return;
    }
    let owed = state
        .token(Side::of(!is_token0_out))
        .fill_claims_owed;
    add(|work| &mut work.fill_words, u32::from(owed.is_zero()));
}

/// Counts a walk of the order bitmap, which searches it only when a tick may fill.
pub(super) fn walk(max_fill_ticks: u16) {
    if max_fill_ticks != 0 {
        add(|work| &mut work.walks, 1);
    }
}

/// Counts the ticks a walk of the order bitmap collected.
pub(super) fn collected(ticks: u64) {
    add(|work| &mut work.collected, u32::try_from(ticks).unwrap_or(u32::MAX));
}

/// Counts the fill of a sub-bucket when it is lent and moves something.
pub(super) fn lent_leg(is_lent: bool, fill: &OrderFill) {
    if is_lent && !(fill.filled_input.is_zero() && fill.maker_output.is_zero()) {
        add(|work| &mut work.lent_legs, 1);
    }
}

/// Counts the sides holding loans when the swap looks for loans due.
pub(super) fn loan_sides(loans0: bool, loans1: bool) {
    add(|work| &mut work.loan_sides, u32::from(loans0) + u32::from(loans1));
}

/// Counts a lookup of the spot cache for `key` that misses: the cache holds no solve, or another
/// state's.
pub(super) fn spot_miss(cache: Option<&SpotCache>, key: &SpotKey) {
    if !cache.is_some_and(|cache| cache.key == *key) {
        count(|work| &mut work.spot_misses);
    }
}

/// Counts an LP fee the pair computes dynamically: its `swapFeeGamma` is not the static 0.
pub(super) fn dynamic_fee(swap_fee_gamma: u64) {
    if swap_fee_gamma != 0 {
        count(|work| &mut work.dynamic_fees);
    }
}

/// What `swap` returns, and the work it ran on this thread.
pub(super) fn counted<T>(swap: impl FnOnce() -> T) -> (T, Work) {
    /// Ends the count when `counted` returns or unwinds.
    struct Stop;
    impl Drop for Stop {
        fn drop(&mut self) {
            COUNTING.set(false);
        }
    }
    WORK.take();
    COUNTING.set(true);
    let _stop = Stop;
    (swap(), WORK.take())
}

/// The accrual, the commit and both token transfers.
const SWAP: u64 = 32_550;
/// What a later swap of the same transaction on the pair saves: the storage the first one warmed.
const WARM: u64 = 82_420;
/// What a later swap that walks the order book saves on top: the first one walked it too.
const WARM_WALK: u64 = 5_650;
/// What a later swap that reads the order book's budgets saves on top: the first one read them
/// too, most often.
const WARM_BOOK: u64 = 43_290;
/// What a later swap on a pair holding loans saves on top: the first one checked them too.
const WARM_LOANS: u64 = 14_010;
/// What it saves for each side holding loans: the first one priced its lending tick too.
const WARM_LOAN_SIDE: u64 = 17_150;
/// What each lookup of the spot cache costs a later swap on top: the more it prices the curve,
/// the more of its path the first one left cold, as on a swap back the other way.
const LATER_LOOKUP: u64 = 6_270;
const SPOT_LOOKUP: u64 = 17_300;
/// A first swap misses twice, three times when it liquidates loans, a later one once: the price
/// of a miss is mostly what a liquidation costs on top of its ticks.
const SPOT_MISS: u64 = 73_520;
const SOLVE: u64 = 3_720;
const D_STEP: u64 = 3_200;
const Y_STEP: u64 = 1_680;
const CUBIC_SEED: u64 = 11_350;
const TARGET_POINT: u64 = 4_010;
const DYNAMIC_FEE: u64 = 8_380;
const BUDGETS: u64 = 25_100;
const BOOK: u64 = 19_470;
const BOUNDARY: u64 = 15_360;
const ORDER_TICK: u64 = 11_910;
const CLOSE: u64 = 33_400;
const DRAIN: u64 = 20_910;
const PARTIAL: u64 = 24_580;
const FILL_WORD: u64 = 20_300;
/// The first booking of a swap: the flip's library is cold.
const FLIP: u64 = 12_800;
const BOOKING: u64 = 19_100;
const JOIN: u64 = 6_800;
const FRESH_WORD: u64 = 15_700;
const BITMAP_WORD: u64 = 26_400;
const LOAN_TICK: u64 = 39_200;
const WALK: u64 = 3_900;
const COLLECTED: u64 = 1_160;
const LENT_LEG: u64 = 5_090;
const LOAN_SIDE: u64 = 19_290;

/// The part of a swap's gas its bookings of liquidity cells' shares cost, the call frames of the
/// flip's library: measured on those frames.
pub(super) fn flip_gas(work: Work) -> u64 {
    FLIP * u64::from(work.bookings.min(1)) +
        BOOKING * u64::from(work.bookings) +
        JOIN * u64::from(work.joins) +
        FRESH_WORD * u64::from(work.fresh_words) +
        BITMAP_WORD * u64::from(work.bitmap_words)
}

/// The gas a swap that ran `work` adds to a route through Tycho's router; `later` when an earlier
/// swap of the same transaction ran on the pair.
pub(super) fn swap_gas(work: Work, later: bool) -> u64 {
    let gas = SWAP +
        SPOT_LOOKUP * u64::from(work.spot_lookups) +
        SPOT_MISS * u64::from(work.spot_misses) +
        SOLVE * u64::from(work.solves) +
        D_STEP * u64::from(work.d_steps) +
        Y_STEP * u64::from(work.y_steps) +
        CUBIC_SEED * u64::from(work.cubic_seeds) +
        TARGET_POINT * u64::from(work.target_points) +
        DYNAMIC_FEE * u64::from(work.dynamic_fees) +
        BUDGETS * u64::from(work.budgets) +
        BOOK * u64::from(work.books) +
        BOUNDARY * u64::from(work.boundaries) +
        ORDER_TICK * u64::from(work.order_ticks) +
        CLOSE * u64::from(work.closes) +
        DRAIN * u64::from(work.drains) +
        PARTIAL * u64::from(work.partials) +
        FILL_WORD * u64::from(work.fill_words) +
        flip_gas(work) +
        LOAN_TICK * u64::from(work.loan_ticks) +
        WALK * u64::from(work.walks) +
        COLLECTED * u64::from(work.collected) +
        LENT_LEG * u64::from(work.lent_legs) +
        LOAN_SIDE * u64::from(work.loan_sides);
    if !later {
        return gas;
    }
    let warm = WARM +
        WARM_WALK * u64::from(work.walks) +
        WARM_BOOK * u64::from(work.budgets != 0) +
        WARM_LOANS * u64::from(work.loan_sides != 0) +
        WARM_LOAN_SIDE * u64::from(work.loan_sides);
    (gas + LATER_LOOKUP * u64::from(work.spot_lookups)).saturating_sub(warm)
}

#[cfg(test)]
mod tests {
    use std::panic;

    use super::{
        super::pair::{curve::Priceability, CellAt, ExecTick, FlipCell, SubBucket},
        *,
    };

    fn solve(work: &mut Work) -> &mut u32 {
        &mut work.solves
    }

    /// The limits and the spot price run counted functions outside a quote: nothing counts there,
    /// not even after a quote that unwound.
    #[test]
    fn test_steps_count_only_inside_a_quote() {
        let before = WORK.get();
        count(solve);
        assert_eq!(WORK.get(), before);
        let ((), work) = counted(|| {
            count(solve);
            count(solve);
        });
        assert_eq!(work, Work { solves: 2, ..Work::default() });
        let unwound = panic::catch_unwind(|| {
            counted(|| {
                count(solve);
                panic!("the swap unwinds");
            })
        });
        assert!(unwound.is_err());
        let left = WORK.get();
        count(solve);
        assert_eq!(WORK.get(), left);
    }

    /// The words a booking into token1's grid at `tick` writes from zero, in its slot or cell and
    /// in the bitmap, counted in a quote.
    fn fresh_words(state: &State, tick: i32, idle: bool) -> (u32, u32) {
        let ((), work) = counted(|| booking(state, false, tick, idle));
        let words = (work.fresh_words, work.bitmap_words);
        let only =
            Work { bookings: 1, fresh_words: words.0, bitmap_words: words.1, ..Work::default() };
        assert_eq!(work, only);
        words
    }

    /// A state whose token1 grid holds `ticks`.
    fn grid(ticks: &[ExecTick]) -> State {
        let mut state = State::default();
        state.exec[1].ticks = ticks.to_vec();
        state
    }

    fn populated(tick: i32) -> ExecTick {
        ExecTick { tick, populated: true, ..ExecTick::default() }
    }

    /// A booking writes from zero the slot's pot, the versions word of its tick pair and, when
    /// its bit is the first one, the bitmap's word, its bit of `mid` and, outside the home region,
    /// of `top`; a booking kept idle, the cell's idle word.
    #[test]
    fn test_a_booking_counts_the_words_it_writes_from_zero() {
        // nothing at all: pot and versions, the word and its `mid` bit (the home region keeps no
        // `top`)
        assert_eq!(fresh_words(&State::default(), 100, false), (2, 2));
        // the tick sharing the versions word holds a version
        let versioned = ExecTick {
            tick: 101,
            lent: SubBucket { version: 1, ..SubBucket::default() },
            ..ExecTick::default()
        };
        assert_eq!(fresh_words(&grid(&[versioned]), 100, false), (1, 2));
        // ticks pair by `tick >> 1`, an arithmetic shift: -3 shares a word with -4, not with -2
        let below = ExecTick {
            tick: -4,
            dead: SubBucket { tag: 1, ..SubBucket::default() },
            ..ExecTick::default()
        };
        assert_eq!(fresh_words(&grid(&[below]), -3, false), (1, 2));
        let above = ExecTick {
            tick: -2,
            dead: SubBucket { tag: 1, ..SubBucket::default() },
            ..ExecTick::default()
        };
        assert_eq!(fresh_words(&grid(&[above]), -3, false), (2, 2));
        // another bit of the same 256-tick word is set: only the slot's pot and versions
        assert_eq!(fresh_words(&grid(&[populated(150)]), 100, false), (2, 0));
        // a set bit in another word of the region: the word, not `mid`
        assert_eq!(fresh_words(&grid(&[populated(400)]), 100, false), (2, 1));
        // the bitmap index runs down from 0x807fff: 0x7fff and 0x7f00 share a word, 0x7eff starts
        // the next
        assert_eq!(fresh_words(&grid(&[populated(0x7fff)]), 0x7f00, false), (2, 0));
        assert_eq!(fresh_words(&grid(&[populated(0x7fff)]), 0x7eff, false), (2, 1));
        // a drained slot keeps its stale pot and its version: nothing is written from zero
        let drained = ExecTick {
            tick: 100,
            dead: SubBucket {
                version: 1,
                tag: 2,
                bucket: ExecBucket { pot_norm: U256::from(7), ..ExecBucket::default() },
            },
            ..ExecTick::default()
        };
        assert_eq!(fresh_words(&grid(&[drained, populated(101)]), 100, false), (0, 0));
        // outside the home region: the region's bit of `top` too, unless another region outside it
        // has one
        assert_eq!(fresh_words(&State::default(), 40_000, false), (2, 3));
        assert_eq!(fresh_words(&grid(&[populated(100)]), 40_000, false), (2, 3));
        assert_eq!(fresh_words(&grid(&[populated(-40_000)]), 40_000, false), (2, 2));
        // the other grid's bits are not this booking's
        let mut other = State::default();
        other.exec[0].ticks = vec![populated(150)];
        assert_eq!(fresh_words(&other, 100, false), (2, 2));
        // kept idle: the cell's idle word, unless it holds idle already
        assert_eq!(fresh_words(&State::default(), 100, true), (1, 0));
        let cell = FlipCell { idle1: U256::from(5), ..FlipCell::default() };
        let idle = State { cells: vec![CellAt { tick: 100, cell }], ..State::default() };
        assert_eq!(fresh_words(&idle, 100, true), (0, 0));
        assert_eq!(fresh_words(&idle, 101, true), (1, 0));
        // outside a quote, nothing counts
        let before = WORK.get();
        booking(&State::default(), false, 100, false);
        assert_eq!(WORK.get(), before);
    }

    /// The fill words `fill` counts in a quote, and nothing else.
    fn fill_words(fill: impl FnOnce()) -> u32 {
        let ((), work) = counted(fill);
        assert_eq!(work, Work { fill_words: work.fill_words, ..Work::default() });
        work.fill_words
    }

    /// A fill leaving its slot resting writes its proceeds from zero when it holds none, and its
    /// accumulator when it is zero and the members hold a norm; a fresh slot's partial fill, its
    /// custody and its factor's word; a reserved output, the output side's first claim.
    #[test]
    fn test_a_fill_counts_the_words_it_writes_from_zero() {
        let word = |n: u64| U256::from(n);
        let never = ExecBucket { order_fixed_norm: word(9), ..ExecBucket::default() };
        assert_eq!(fill_words(|| filling(&never, word(3), false)), 2);
        // nothing kept: nothing written
        assert_eq!(fill_words(|| filling(&never, U256::ZERO, false)), 0);
        // no plain member: the accumulator stays
        assert_eq!(fill_words(|| filling(&ExecBucket::default(), word(3), false)), 1);
        let filled = ExecBucket { output_owed: word(4), yield_fill_acc: word(5), ..never };
        assert_eq!(fill_words(|| filling(&filled, word(3), false)), 0);
        // a lent slot's norm is its shares
        let lent = ExecBucket { order_norm_shares: word(2), ..ExecBucket::default() };
        assert_eq!(fill_words(|| filling(&lent, word(3), true)), 2);
        assert_eq!(fill_words(|| filling(&lent, word(3), false)), 1);

        let fresh = ExecBucket { pot_norm: word(9), ..ExecBucket::default() };
        assert_eq!(fill_words(|| fresh_custody(&fresh, word(3))), 2);
        // the whole pot debited: the custody word stays zero
        assert_eq!(fill_words(|| fresh_custody(&fresh, word(9))), 1);
        // a drained slot reopened FRESH keeps its stale custody and factor
        let reopened =
            ExecBucket { filled_yield_value: word(1), remaining_factor: word(8), ..fresh };
        assert_eq!(fill_words(|| fresh_custody(&reopened, word(3))), 0);
        assert_eq!(fill_words(|| fresh_custody(&ExecBucket { scale: 1, ..fresh }, word(3))), 1);
        assert_eq!(fill_words(|| fresh_custody(&ExecBucket { count: 1, ..fresh }, word(3))), 1);

        let fill =
            OrderFill { filled_input: word(2), kept_proceeds: word(3), ..OrderFill::default() };
        let mut state = State::default();
        assert_eq!(fill_words(|| claiming(&state, true, &fill)), 1);
        // the output side is the other one
        state.token[1].fill_claims_owed = word(1);
        assert_eq!(fill_words(|| claiming(&state, true, &fill)), 0);
        assert_eq!(fill_words(|| claiming(&state, false, &fill)), 1);
        // a fill that moved nothing, or kept nothing, reserves nothing
        let none = OrderFill { kept_proceeds: word(3), ..OrderFill::default() };
        assert_eq!(fill_words(|| claiming(&State::default(), true, &none)), 0);
        let moved =
            OrderFill { maker_output: word(2), kept_proceeds: word(3), ..OrderFill::default() };
        assert_eq!(fill_words(|| claiming(&State::default(), true, &moved)), 1);
        let kept_none = OrderFill { kept_proceeds: U256::ZERO, ..fill };
        assert_eq!(fill_words(|| claiming(&State::default(), true, &kept_none)), 0);

        // outside a quote, nothing counts
        let before = WORK.get();
        filling(&never, word(3), false);
        fresh_custody(&fresh, word(3));
        claiming(&State::default(), true, &fill);
        assert_eq!(WORK.get(), before);
    }

    /// A walk counts only when a tick may fill, with the ticks it collected; a lent fill only when
    /// it moves something; the check for loans due, each side holding loans.
    #[test]
    fn test_walks_lent_fills_and_loan_checks_count_on_their_own_predicates() {
        let ((), work) = counted(|| {
            walk(0);
            walk(1);
            collected(7);
            collected(0);
        });
        assert_eq!(work, Work { walks: 1, collected: 7, ..Work::default() });
        let word = |n: u64| U256::from(n);
        let taken = OrderFill { filled_input: word(2), ..OrderFill::default() };
        let delivered = OrderFill { maker_output: word(2), ..OrderFill::default() };
        let ((), work) = counted(|| {
            lent_leg(true, &taken);
            lent_leg(true, &delivered);
            lent_leg(false, &taken);
            lent_leg(true, &OrderFill::default());
        });
        assert_eq!(work, Work { lent_legs: 2, ..Work::default() });
        let ((), work) = counted(|| {
            loan_sides(true, true);
            loan_sides(false, true);
            loan_sides(true, false);
            loan_sides(false, false);
        });
        assert_eq!(work, Work { loan_sides: 4, ..Work::default() });
        // outside a quote, nothing counts
        let before = WORK.get();
        walk(1);
        collected(3);
        lent_leg(true, &taken);
        loan_sides(true, true);
        assert_eq!(WORK.get(), before);
    }

    /// A lookup of the spot cache misses when the cache is empty or holds another state's solve; an
    /// LP fee counts when the pair's fee is dynamic.
    #[test]
    fn test_spot_misses_and_dynamic_fees_count_on_their_own_predicates() {
        let key = SpotKey { value0: U256::from(5), ..SpotKey::default() };
        let other = SpotKey { value1: U256::from(5), ..key };
        let solve = |key| SpotCache {
            key,
            status: Priceability::Priced,
            d: U256::from(9),
            live_spot_wad: U256::from(7),
        };
        let ((), work) = counted(|| {
            spot_miss(None, &key);
            spot_miss(Some(&solve(other)), &key);
            spot_miss(Some(&solve(key)), &key);
            dynamic_fee(0);
            dynamic_fee(1);
        });
        assert_eq!(work, Work { spot_misses: 2, dynamic_fees: 1, ..Work::default() });
        // outside a quote, nothing counts
        let before = WORK.get();
        spot_miss(None, &key);
        dynamic_fee(1);
        assert_eq!(WORK.get(), before);
    }

    /// A later swap saves what the first one warmed, more when it walks the order book, more again
    /// when it reads the book's budgets, and more on a pair holding loans, for each side holding
    /// them; each lookup of the spot cache costs it more. A walk costs its ticks too, and the first
    /// booking of a swap pays for the flip's library once.
    #[test]
    fn test_a_later_swap_saves_more_on_the_order_book_and_the_loans() {
        let curve = Work {
            spot_lookups: 2,
            spot_misses: 1,
            solves: 4,
            d_steps: 20,
            y_steps: 10,
            ..Work::default()
        };
        let saved = WARM - 2 * LATER_LOOKUP;
        assert_eq!(swap_gas(curve, false) - swap_gas(curve, true), saved);
        let back = Work { spot_lookups: 3, ..curve };
        assert_eq!(swap_gas(back, true) - swap_gas(curve, true), SPOT_LOOKUP + LATER_LOOKUP);
        let walk = Work { walks: 1, collected: 3, ..curve };
        assert_eq!(swap_gas(walk, false) - swap_gas(curve, false), WALK + 3 * COLLECTED);
        assert_eq!(swap_gas(walk, false) - swap_gas(walk, true), saved + WARM_WALK);
        let book = Work { budgets: 1, books: 1, order_ticks: 1, partials: 1, ..walk };
        assert_eq!(swap_gas(book, false) - swap_gas(book, true), saved + WARM_WALK + WARM_BOOK);
        let one = Work { bookings: 1, ..book };
        let two = Work { bookings: 2, ..book };
        assert_eq!(swap_gas(one, false) - swap_gas(book, false), FLIP + BOOKING);
        assert_eq!(swap_gas(two, false) - swap_gas(one, false), BOOKING);
        let lent = Work { lent_legs: 2, loan_sides: 1, ..book };
        assert_eq!(swap_gas(lent, false) - swap_gas(book, false), 2 * LENT_LEG + LOAN_SIDE);
        let warm = saved + WARM_WALK + WARM_BOOK + WARM_LOANS + WARM_LOAN_SIDE;
        assert_eq!(swap_gas(lent, false) - swap_gas(lent, true), warm);
        let loans = Work { loan_sides: 2, ..lent };
        assert_eq!(swap_gas(loans, false) - swap_gas(loans, true), warm + WARM_LOAN_SIDE);
        // one that ran less than what the first one warmed costs nothing, its lookups included
        assert_eq!(swap_gas(Work::default(), true), 0);
        assert_eq!(swap_gas(Work { spot_lookups: 1, ..Work::default() }, true), 0);
    }

    /// The gas of a swap that runs every step the port counts, first and later in its transaction:
    /// the fitted prices, pinned, which only a refit changes.
    #[test]
    fn test_a_swap_running_every_step_costs_the_fitted_prices() {
        let every = Work {
            spot_lookups: 3,
            spot_misses: 2,
            solves: 5,
            d_steps: 20,
            y_steps: 14,
            cubic_seeds: 2,
            target_points: 4,
            dynamic_fees: 1,
            budgets: 1,
            books: 1,
            boundaries: 1,
            order_ticks: 2,
            closes: 1,
            drains: 1,
            partials: 1,
            fill_words: 2,
            bookings: 2,
            joins: 1,
            fresh_words: 2,
            bitmap_words: 1,
            loan_ticks: 1,
            walks: 1,
            collected: 6,
            lent_legs: 1,
            loan_sides: 2,
        };
        assert_eq!(swap_gas(every, false), 797_300);
        assert_eq!(swap_gas(every, true), 636_440);
    }
}
