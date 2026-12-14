//! Projects the block a quote will execute in from the stream's headers.

use std::{collections::VecDeque, num::NonZeroU64};

use metrics::counter;
use tracing::{debug, warn};
use tycho_client::feed::BlockHeader;
use tycho_common::{
    models::{chain_config::BlockTiming, Chain},
    simulation::protocol_sim::BlockContext,
};

/// Confirmed headers kept to measure the block time of a chain with variable timing. A full
/// window spans `WINDOW - 1` block intervals, and whole-second timestamps put less than a second
/// of error on that span, so the measured rate is off by less than `1 / (WINDOW - 1)` seconds
/// (8 ms) per block, whatever the block frequency. At 100 ms blocks the window covers 13 seconds,
/// so a change of block time is followed within that.
const WINDOW: usize = 128;

const MICROS_PER_SEC: u64 = 1_000_000;

/// Projections from confirmed headers, by chain and outcome: [`OUTCOME_EXACT`],
/// [`OUTCOME_EARLY`] or [`OUTCOME_LATE`] against the header of the block they name.
const PROJECTIONS_TOTAL: &str = "execution_block_projections_total";
const OUTCOME_EXACT: &str = "exact";
const OUTCOME_EARLY: &str = "early";
const OUTCOME_LATE: &str = "late";

/// Range `[lo, hi)` of a header's sub-second offset in microseconds (real time minus its
/// whole-second timestamp), narrowed by every observed increment up to that header.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct PhaseBounds {
    lo: u64,
    hi: u64,
}

/// What a header's timestamp says about the phase bounds carried over from an earlier header.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Followed {
    /// The increment fits the bounds, which it narrows to these.
    Narrowed(PhaseBounds),
    /// The increment contradicts the bounds but fits some phase: these are the bounds it allows
    /// on its own.
    Restarted(PhaseBounds),
    /// The header came too soon for any phase, given the estimated time: blocks come faster
    /// than the step.
    TooSoon,
    /// The header came too late for any phase, given the estimated time: the block came later
    /// than the step.
    TooLate,
}

impl PhaseBounds {
    const UNKNOWN: Self = Self { lo: 0, hi: MICROS_PER_SEC };

    /// These bounds shifted by `shift_micros` and cut to `[0, 1s)`, where a phase lies. `None`
    /// when no phase in them stays there.
    fn moved(self, shift_micros: i128) -> Option<Self> {
        let lo = (i128::from(self.lo) + shift_micros).max(0);
        let hi = (i128::from(self.hi) + shift_micros).min(i128::from(MICROS_PER_SEC));
        if lo < hi {
            Some(Self {
                lo: u64::try_from(lo).expect("lo is clamped to at least 0"),
                hi: u64::try_from(hi).expect("hi lies above lo"),
            })
        } else {
            None
        }
    }

    /// Judges a header that comes `blocks` blocks after the one with this phase, with a timestamp
    /// `increment_secs` later, on a chain where a block takes `step_micros` of real time. With
    /// `skips` the chain's slots can stay empty: a header that is not on time is tried after one
    /// skipped slot and more, and its bounds span every count that fits.
    fn follow(self, step_micros: u64, blocks: i128, increment_secs: i128, skips: bool) -> Followed {
        // phase' = phase + steps·step - increment·1s, a step being a block, or a slot when slots
        // are skipped.
        let shift_micros = |steps: i128| {
            i128::from(step_micros) * steps - increment_secs * i128::from(MICROS_PER_SEC)
        };
        let after_skipped_slots = || {
            // Fewer than increment + 1 seconds passed between the headers; more slots don't fit
            // in them.
            let most_slots =
                (increment_secs + 1) * i128::from(MICROS_PER_SEC) / i128::from(step_micros);
            (blocks + 1..=most_slots)
                .filter_map(|slots| self.moved(shift_micros(slots)))
                .reduce(|span, bounds| Self {
                    lo: span.lo.min(bounds.lo),
                    hi: span.hi.max(bounds.hi),
                })
        };
        if let Some(narrowed) = self
            .moved(shift_micros(blocks))
            .or_else(|| {
                skips
                    .then(after_skipped_slots)
                    .flatten()
            })
        {
            Followed::Narrowed(narrowed)
        } else if let Some(restarted) = Self::UNKNOWN.moved(shift_micros(blocks)) {
            Followed::Restarted(restarted)
        } else if shift_micros(blocks) > 0 {
            Followed::TooSoon
        } else {
            Followed::TooLate
        }
    }

    /// The whole seconds a timestamp most likely gains over `step_micros` of real time.
    fn likely_increment(self, step_micros: u64) -> u64 {
        // phase + step ∈ [start, end)
        let (start, end) = (self.lo + step_micros, self.hi + step_micros);
        let lower = start / MICROS_PER_SEC;
        let upper = (end - 1) / MICROS_PER_SEC;
        if lower == upper {
            lower
        } else {
            // The range straddles the second starting at `boundary`.
            let boundary = upper * MICROS_PER_SEC;
            let lower_side_holds_more = boundary - start >= end - boundary;
            if lower_side_holds_more {
                lower
            } else {
                upper
            }
        }
    }
}

/// A confirmed header the projector keeps, with the phase bounds known once it was observed.
#[derive(Debug, Clone, Copy)]
struct Sample {
    number: u64,
    timestamp: u64,
    phase: PhaseBounds,
}

/// When a block of a chain with a fixed interval may come later than the interval.
#[derive(Debug, Clone, Copy)]
enum Schedule {
    /// Never: a block off the interval means the configured interval is stale.
    Exact,
    /// By whole slots, which keeps a late block's phase. A block that no count of slots explains
    /// is off the slot grid.
    Slotted,
    /// By any amount.
    Minimum,
}

/// The interval between a chain's blocks.
#[derive(Debug, Clone, Copy)]
enum Interval {
    /// A fixed interval, in microseconds.
    Fixed { micros: u64, schedule: Schedule },
    /// A variable interval: the rate measured over the run since the last gap, or this average
    /// before the run spans a block.
    Measured { average_micros: u64 },
}

impl Interval {
    fn of(timing: BlockTiming) -> Self {
        let micros = |duration: std::time::Duration| {
            u64::try_from(duration.as_micros()).expect("a block interval fits in u64 microseconds")
        };
        match timing {
            BlockTiming::Exact { interval } => {
                Self::Fixed { micros: micros(interval), schedule: Schedule::Exact }
            }
            BlockTiming::Slotted { interval } => {
                Self::Fixed { micros: micros(interval), schedule: Schedule::Slotted }
            }
            BlockTiming::Minimum { interval } => {
                Self::Fixed { micros: micros(interval), schedule: Schedule::Minimum }
            }
            BlockTiming::Variable { average } => Self::Measured { average_micros: micros(average) },
        }
    }

    /// Headers kept: the newest one carries the phase, and a measured rate needs the window.
    fn samples_kept(self) -> usize {
        match self {
            Self::Fixed { .. } => 1,
            Self::Measured { .. } => WINDOW,
        }
    }
}

/// The confirmed headers of a chain, and what they say about the next one.
#[derive(Debug)]
struct PhaseTracker {
    interval: Interval,
    /// Confirmed headers, oldest first, at most `interval.samples_kept()`.
    samples: VecDeque<Sample>,
    /// Whether a header broke the chain's fixed schedule. One break proves the configured
    /// interval stale, and it stays stale until a release ships another, so only the first one
    /// warns.
    stale_reported: bool,
}

impl PhaseTracker {
    fn new(interval: Interval) -> Self {
        Self {
            interval,
            samples: VecDeque::with_capacity(interval.samples_kept()),
            stale_reported: false,
        }
    }

    /// The whole seconds the block after the newest sample most likely gains.
    fn next_increment(&self) -> u64 {
        let phase = self
            .samples
            .back()
            .map_or(PhaseBounds::UNKNOWN, |sample| sample.phase);
        phase.likely_increment(self.micros_per_block())
    }

    fn observe(&mut self, number: u64, timestamp: u64) {
        // A header at or below the newest sample replaces the samples from its height on (a
        // reorg, a repeat, or an extractor behind the others). Its phase follows from the newest
        // sample left or, when none is left, from the newest one dropped.
        let newest = self.samples.back().copied();
        let kept = self
            .samples
            .partition_point(|sample| sample.number < number);
        self.samples.truncate(kept);
        let phase = match self.samples.back().copied().or(newest) {
            Some(reference) => self.phase_after(reference, number, timestamp),
            None => PhaseBounds::UNKNOWN,
        };
        if self.samples.len() == self.interval.samples_kept() {
            self.samples.pop_front();
        }
        self.samples
            .push_back(Sample { number, timestamp, phase });
    }

    /// The phase bounds of block `number` at `timestamp`, carried over from `reference`. A gap
    /// ends the run the samples measure, so they are dropped and the next run starts at this
    /// block.
    fn phase_after(&mut self, reference: Sample, number: u64, timestamp: u64) -> PhaseBounds {
        let blocks = i128::from(number) - i128::from(reference.number);
        let increment_secs = i128::from(timestamp) - i128::from(reference.timestamp);
        if blocks > 0 && increment_secs < 0 {
            warn!(
                number,
                timestamp,
                previous_timestamp = reference.timestamp,
                "execution block timestamp went backwards"
            );
            return PhaseBounds::UNKNOWN;
        }
        let gap = match self.interval {
            // A late block on a fixed chain is judged by its phase.
            Interval::Fixed { .. } => false,
            // More than twice the block time, rounded up to whole seconds: a halt or a stall. The
            // block time is the larger of the average and the rate the samples measure, so a
            // chain slower than its average is measured, and an interval is judged only once
            // there is a rate to judge it against.
            Interval::Measured { average_micros } => match self.measured_micros_per_block() {
                Some(measured_micros) => {
                    let most_micros = 2 * i128::from(measured_micros.max(average_micros)) * blocks;
                    let most_secs =
                        (most_micros + i128::from(MICROS_PER_SEC) - 1) / i128::from(MICROS_PER_SEC);
                    blocks > 0 && increment_secs > most_secs
                }
                None => false,
            },
        };
        if gap {
            debug!(number, increment_secs, "execution block gap");
            self.samples.clear();
            PhaseBounds::UNKNOWN
        } else {
            let skips =
                matches!(self.interval, Interval::Fixed { schedule: Schedule::Slotted, .. });
            let followed =
                reference
                    .phase
                    .follow(self.micros_per_block(), blocks, increment_secs, skips);
            // A header at or below the reference replaces it, and a fork's block can carry any
            // timestamp: only a later block is held to the schedule.
            if blocks > 0 {
                self.report(number, increment_secs, followed);
            }
            match followed {
                Followed::Narrowed(phase) | Followed::Restarted(phase) => phase,
                Followed::TooSoon | Followed::TooLate => PhaseBounds::UNKNOWN,
            }
        }
    }

    /// Logs a header that its phase does not explain. One that breaks a fixed schedule proves the
    /// configured interval stale: the first such header warns, the rest log at debug level, as
    /// do the headers of a chain without a schedule.
    fn report(&mut self, number: u64, increment_secs: i128, followed: Followed) {
        let schedule = match self.interval {
            Interval::Fixed { schedule, .. } => Some(schedule),
            Interval::Measured { .. } => None,
        };
        let broken = match (followed, schedule) {
            (Followed::Narrowed(_), _) => return,
            (Followed::TooSoon, Some(_)) => {
                "execution blocks come faster than the chain's block interval"
            }
            (Followed::Restarted(_), Some(Schedule::Exact)) => {
                "execution block off the chain's exact block interval"
            }
            (Followed::TooLate, Some(Schedule::Exact)) => {
                "execution block came later than the chain's exact block interval"
            }
            (Followed::Restarted(_) | Followed::TooLate, Some(Schedule::Slotted)) => {
                "execution block is off the chain's slot grid"
            }
            (Followed::Restarted(_), Some(Schedule::Minimum) | None) => {
                debug!(number, increment_secs, "execution block phase contradicted, restarting");
                return;
            }
            (Followed::TooSoon, None) => {
                debug!(number, increment_secs, "execution block came too soon");
                return;
            }
            (Followed::TooLate, Some(Schedule::Minimum) | None) => {
                debug!(number, increment_secs, "execution block came too late");
                return;
            }
        };
        let interval = self.interval;
        if self.stale_reported {
            debug!(number, ?interval, "{broken}");
        } else {
            self.stale_reported = true;
            warn!(number, ?interval, "{broken}");
        }
    }

    /// Microseconds of real time one block takes.
    fn micros_per_block(&self) -> u64 {
        match self.interval {
            Interval::Fixed { micros, .. } => micros,
            Interval::Measured { average_micros } => self
                .measured_micros_per_block()
                .unwrap_or(average_micros),
        }
    }

    /// Microseconds of real time per block that the samples measure, if they span any block:
    /// the seconds their timestamps gained over the blocks they span. They hold one run without
    /// a gap.
    fn measured_micros_per_block(&self) -> Option<u64> {
        let (oldest, newest) = (self.samples.front()?, self.samples.back()?);
        let increment_secs = newest
            .timestamp
            .checked_sub(oldest.timestamp)?;
        let span = NonZeroU64::new(newest.number - oldest.number)?;
        Some(increment_secs * MICROS_PER_SEC / span)
    }
}

/// Projects the block a quote will execute in: the next block for a confirmed header, the same
/// block for a partial one.
///
/// Timestamps are whole seconds but block times need not be, and some states compare the
/// execution timestamp for equality. The chain's [`BlockTiming`] decides how the next timestamp
/// is found:
///
/// - a fixed interval: one interval on from the phase ([`PhaseBounds`]) the headers narrow down,
///   which the first second boundary pins; an interval of whole seconds gains itself from any
///   phase;
/// - a variable interval: one block on at the rate measured over the headers since the last gap, at
///   most [`WINDOW`], from the phase. An interval whose timestamp gains more than twice the block
///   time, the larger of the average and the measured rate, rounded up to whole seconds, is a gap
///   (a halt or a stall): the rate and the phase are measured again from the block after it.
///
/// A fixed interval also says which blocks are possible: none faster than the interval, none later
/// on an exact schedule, none off the slot grid on a slotted one. A later header that breaks this
/// proves the configured interval stale: the first one logs a warning, the rest log at debug level.
/// On a minimum schedule that takes a timestamp at least a second short of what the interval
/// allows: a smaller shortfall restarts the phase at debug level.
///
/// A block on schedule is projected at most a second off, at a second boundary the phase leaves
/// open; a block that comes late, after a missed slot, a skipped turn or a halt, is projected early
/// by its delay. `execution_block_projections_total{chain, outcome}` counts the projections from
/// confirmed headers by `exact`, `early` and `late`, against the confirmed header of the block they
/// name.
pub struct ExecutionBlockProjector {
    chain: Chain,
    tracker: PhaseTracker,
    /// The last projection from a confirmed header, scored when that block's header arrives.
    projected: Option<BlockContext>,
}

impl ExecutionBlockProjector {
    /// A projector for `chain` that has seen no header.
    ///
    /// # Panics
    ///
    /// Panics if `chain` is a custom chain with no registered config.
    pub fn new(chain: Chain) -> Self {
        for outcome in [OUTCOME_EXACT, OUTCOME_EARLY, OUTCOME_LATE] {
            counter!(PROJECTIONS_TOTAL, "chain" => chain.to_string(), "outcome" => outcome)
                .increment(0);
        }
        Self {
            chain,
            tracker: PhaseTracker::new(Interval::of(chain.block_timing())),
            projected: None,
        }
    }

    /// Records `header` and returns the block a quote produced from it will execute in.
    pub fn project(&mut self, header: &BlockHeader) -> BlockContext {
        if header.partial_block_index.is_none() {
            self.score(header);
            self.tracker
                .observe(header.number, header.timestamp);
            let projected = self.next_block(header.number, header.timestamp);
            self.projected = Some(projected);
            projected
        } else if header.revert {
            // A revert that drops only partials names the newest sealed block, the parent of the
            // open block whose later partials were dropped. Quotes execute in that open block.
            self.next_block(header.number, header.timestamp)
        } else {
            // A partial header describes the open block itself. Its block is recorded once the
            // confirmed header arrives.
            BlockContext::new(header.number, header.timestamp)
        }
    }

    fn score(&mut self, header: &BlockHeader) {
        let Some(projected) = self.projected.take() else {
            return;
        };
        if projected.number() != header.number {
            debug!(
                projected = projected.number(),
                number = header.number,
                "execution block projection not scored: the next header names another block"
            );
            return;
        }
        let outcome = match projected
            .timestamp()
            .cmp(&header.timestamp)
        {
            std::cmp::Ordering::Equal => OUTCOME_EXACT,
            std::cmp::Ordering::Less => OUTCOME_EARLY,
            std::cmp::Ordering::Greater => OUTCOME_LATE,
        };
        counter!(
            PROJECTIONS_TOTAL,
            "chain" => self.chain.to_string(),
            "outcome" => outcome,
        )
        .increment(1);
    }

    /// The block after block `number` at `timestamp`, the newest sample.
    fn next_block(&self, number: u64, timestamp: u64) -> BlockContext {
        BlockContext::new(number + 1, timestamp + self.tracker.next_increment())
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use metrics_util::debugging::{DebugValue, DebuggingRecorder};
    use rstest::rstest;

    use super::*;

    /// Timestamp increments of consecutive recorded blocks, one digit per block, named
    /// `<chain>_<first block>.txt`.
    macro_rules! recorded {
        ($name:literal) => {
            include_str!(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/tests/assets/execution_block/",
                $name,
                ".txt"
            ))
            .trim()
        };
    }

    fn header_at(number: u64, timestamp: u64) -> BlockHeader {
        BlockHeader { number, timestamp, ..Default::default() }
    }

    fn partial_at(number: u64, timestamp: u64, index: u32) -> BlockHeader {
        BlockHeader { partial_block_index: Some(index), ..header_at(number, timestamp) }
    }

    fn increments(recorded: &str) -> Vec<u64> {
        recorded
            .bytes()
            .map(|digit| u64::from(digit - b'0'))
            .collect()
    }

    /// Replays headers with the given timestamp increments from block 5_000_000; returns the
    /// blocks after block 5_000_000 whose projection was wrong.
    fn wrong_projections(chain: Chain, increments: &[u64]) -> Vec<u64> {
        wrong_projections_of(ExecutionBlockProjector::new(chain), increments)
    }

    /// [`wrong_projections`] on a chain with `timing`, which no built-in chain has.
    fn wrong_projections_with(timing: BlockTiming, increments: &[u64]) -> Vec<u64> {
        let projector = ExecutionBlockProjector {
            chain: Chain::Ethereum,
            tracker: PhaseTracker::new(Interval::of(timing)),
            projected: None,
        };
        wrong_projections_of(projector, increments)
    }

    fn wrong_projections_of(
        mut projector: ExecutionBlockProjector,
        increments: &[u64],
    ) -> Vec<u64> {
        let (mut number, mut timestamp) = (5_000_000, 1_000_000);
        let mut projected = projector.project(&header_at(number, timestamp));
        let mut wrong = Vec::new();
        for increment in increments {
            number += 1;
            timestamp += increment;
            if projected != BlockContext::new(number, timestamp) {
                wrong.push(number - 5_000_000);
            }
            projected = projector.project(&header_at(number, timestamp));
        }
        wrong
    }

    /// (matched, scored) projections of a replay, scoring from the 130th header on, once a
    /// window is full.
    fn replay(chain: Chain, increments: &[u64]) -> (usize, usize) {
        let first_scored = WINDOW + 2;
        let scored = increments.len() + 1 - first_scored;
        let wrong = wrong_projections(chain, increments)
            .into_iter()
            .filter(|&block| block >= first_scored as u64)
            .count();
        (scored - wrong, scored)
    }

    /// Timestamp of block `number` on a chain producing a block every `block_ms`, the first
    /// `offset_ms` into second 1_000_000.
    fn cadence_timestamp(number: u64, block_ms: u64, offset_ms: u64) -> u64 {
        1_000_000 + (block_ms * number + offset_ms) / 1_000
    }

    /// Feeds the confirmed headers `numbers` of a chain with a block every `block_ms` and asserts
    /// that every projection from the `from`-th header on is the block that follows the header.
    fn assert_cadence_projected(
        chain: Chain,
        block_ms: u64,
        from: usize,
        numbers: &[u64],
        offset_ms: u64,
    ) {
        let at = |number| cadence_timestamp(number, block_ms, offset_ms);
        let mut projector = ExecutionBlockProjector::new(chain);
        for (index, &number) in numbers.iter().enumerate() {
            let projected = projector.project(&header_at(number, at(number)));
            if index >= from {
                let next = BlockContext::new(number + 1, at(number + 1));
                assert_eq!(projected, next, "after header {number} (index {index})");
            }
        }
    }

    #[rstest]
    #[case::whole_second_interval(Chain::Ethereum, 1_012)]
    // From an unknown phase, 200 ms stays in the second for 4 of 5 phases, and 1.5 s gains one
    // second for half of them and two for the other half.
    #[case::sub_second_interval(Chain::Base, 1_000)]
    #[case::fractional_interval(Chain::Polygon, 1_001)]
    #[case::variable_interval(Chain::Arbitrum, 1_000)]
    fn a_first_header_projects_one_interval_ahead(
        #[case] chain: Chain,
        #[case] expected_timestamp: u64,
    ) {
        let mut projector = ExecutionBlockProjector::new(chain);

        let projected = projector.project(&header_at(100, 1_000));

        assert_eq!(projected, BlockContext::new(101, expected_timestamp));
    }

    // Each missed slot makes one block 12 s later than projected; no other projection is wrong.
    #[rstest]
    #[case::no_missed_slot(vec![], vec![])]
    #[case::one_missed_slot(vec![(200, 24)], vec![201])]
    #[case::two_missed_slots(vec![(200, 24), (250, 24)], vec![201, 251])]
    #[case::ten_missed_slots_in_a_row(vec![(200, 132)], vec![201])]
    fn missed_slots_cost_only_their_own_block(
        #[case] late: Vec<(usize, u64)>,
        #[case] expected_wrong: Vec<u64>,
    ) {
        let mut increments = vec![12; 400];
        for (index, increment) in late {
            increments[index] = increment;
        }

        assert_eq!(wrong_projections(Chain::Ethereum, &increments), expected_wrong);
    }

    // Block k lands `offset_ms + 200 k` into the first second. From an unknown phase the
    // projector picks the side of a second boundary that most phases allow, and ties go to the
    // earlier second, so it misses at most the first boundary: block 4 when 0.2 + 0.2 k reaches 1
    // at k = 4, block 3 for 0.5 (1.1 at k = 3), block 2 for 0.7 and block 1 for 0.9. Starting at
    // 0 or 0.1 s, it narrows the phase before the first boundary.
    #[rstest]
    #[case::offset_0_ms(0, vec![])]
    #[case::offset_100_ms(100, vec![])]
    #[case::offset_200_ms(200, vec![4])]
    #[case::offset_300_ms(300, vec![4])]
    #[case::offset_500_ms(500, vec![3])]
    #[case::offset_700_ms(700, vec![2])]
    #[case::offset_900_ms(900, vec![1])]
    fn a_fixed_sub_second_interval_misses_at_most_the_first_boundary(
        #[case] offset_ms: u64,
        #[case] expected_wrong: Vec<u64>,
    ) {
        let increments: Vec<u64> = (1..400)
            .map(|k| {
                cadence_timestamp(k, 200, offset_ms) - cadence_timestamp(k - 1, 200, offset_ms)
            })
            .collect();

        assert_eq!(wrong_projections(Chain::Base, &increments), expected_wrong);
    }

    #[test]
    fn a_stalled_fixed_chain_is_followed_after_the_stall() {
        // Polygon blocks 1.5 s apart, block 200 comes 10 s late, and the schedule continues
        // from it.
        let at = |k: u64| cadence_timestamp(k, 1_500, if k >= 200 { 10_000 } else { 0 });
        let increments: Vec<u64> = (1..400)
            .map(|k| at(k) - at(k - 1))
            .collect();

        let wrong = wrong_projections(Chain::Polygon, &increments);

        assert_eq!(
            wrong
                .iter()
                .filter(|&&k| k >= 200)
                .copied()
                .collect::<Vec<_>>(),
            vec![200]
        );
    }

    #[rstest]
    // Six 200 ms blocks take 1.2 s: every phase gains at least one second over them.
    #[case::blocks_faster_than_the_step(200_000, 6, 0, false, Followed::TooSoon)]
    // One 200 ms block gains at most one second.
    #[case::a_block_later_than_the_step(200_000, 1, 2, false, Followed::TooLate)]
    // From [0.5, 1) s, three 200 ms blocks cross a second; staying in it fits [0, 0.4) s only.
    #[case::a_contradiction(200_000, 3, 0, false, Followed::Restarted(PhaseBounds { lo: 600_000, hi: MICROS_PER_SEC }))]
    #[case::a_fitting_increment(200_000, 3, 1, false, Followed::Narrowed(PhaseBounds { lo: 100_000, hi: 600_000 }))]
    // One 1.5 s slot ends in [0, 0.5) s; two end 3 s on, in the same phase.
    #[case::a_skipped_slot(1_500_000, 1, 3, true, Followed::Narrowed(PhaseBounds { lo: 500_000, hi: MICROS_PER_SEC }))]
    // No count of 1.5 s slots ends 4 s on: two end in [0, 0.5) s, three past 1 s.
    #[case::off_the_slot_grid(1_500_000, 1, 4, true, Followed::TooLate)]
    fn an_increment_is_judged_against_the_phase(
        #[case] step_micros: u64,
        #[case] blocks: i128,
        #[case] increment_secs: i128,
        #[case] skips: bool,
        #[case] expected: Followed,
    ) {
        let phase = PhaseBounds { lo: 500_000, hi: MICROS_PER_SEC };

        assert_eq!(phase.follow(step_micros, blocks, increment_secs, skips), expected);
    }

    /// The scores recorded headers replay at.
    #[rstest]
    #[case::base_200ms(Chain::Base, recorded!("base_62719000"), (871, 871))]
    #[case::polygon_1500ms(Chain::Polygon, recorded!("polygon_98336736"), (871, 871))]
    #[case::elysium_100ms(Chain::Elysium, recorded!("elysium_15396963"), (846, 871))]
    #[case::robinhood_100ms(Chain::Robinhood, recorded!("robinhood_128161943"), (809, 871))]
    #[case::arbitrum_regular(Chain::Arbitrum, recorded!("arbitrum_501622803"), (375, 383))]
    #[case::arbitrum_irregular(Chain::Arbitrum, recorded!("arbitrum_527849000"), (670, 871))]
    fn recorded_headers_are_projected(
        #[case] chain: Chain,
        #[case] recorded: &str,
        #[case] expected: (usize, usize),
    ) {
        assert_eq!(replay(chain, &increments(recorded)), expected);
    }

    // Robinhood blocks 100 ms apart until block 300, which comes 60 s late. Then the cadence
    // continues, or blocks come 250 ms apart. Wrong are blocks that open a second (k a multiple
    // of 10, or of 4 after the halt) while the run is too short to measure the rate within the
    // second its whole-second timestamps leave open: from the cold start, then from the late
    // block, which is wrong too.
    #[rstest]
    #[case::same_block_time(
        (100, 60_000),
        vec![
            10, 20, 30, 40, 50, 60, 70, 80, 90, 100, 110, 120,
            300, 310, 320, 330, 340, 350, 360, 370, 380, 390, 400, 410, 420,
        ],
    )]
    #[case::new_block_time(
        (250, 15_000),
        vec![
            10, 20, 30, 40, 50, 60, 70, 80, 90, 100, 110, 120,
            300, 304, 308, 312, 316, 320, 332, 336, 364, 368, 428,
        ],
    )]
    fn a_variable_chain_is_followed_after_a_halt(
        #[case] after_halt: (u64, u64),
        #[case] expected_wrong: Vec<u64>,
    ) {
        let (block_ms, offset_ms) = after_halt;
        let at = |k: u64| {
            if k < 300 {
                cadence_timestamp(k, 100, 0)
            } else {
                cadence_timestamp(k, block_ms, offset_ms)
            }
        };
        let increments: Vec<u64> = (1..800)
            .map(|k| at(k) - at(k - 1))
            .collect();

        assert_eq!(wrong_projections(Chain::Robinhood, &increments), expected_wrong);
    }

    #[rstest]
    // Arbitrum's average is 250 ms. A block every 12 s, more than twice that, is measured from the
    // second header on: only the first projection, from the average, is wrong. At the average,
    // the cold start misses blocks that open a second while the run is short.
    #[case::slower_than_the_average(12_000, vec![1])]
    #[case::at_the_average(250, vec![4, 8, 12, 16, 20, 32, 36, 64, 68, 128])]
    fn a_variable_chain_off_its_average_is_measured(
        #[case] block_ms: u64,
        #[case] expected_wrong: Vec<u64>,
    ) {
        let increments: Vec<u64> = (1..400)
            .map(|k| cadence_timestamp(k, block_ms, 0) - cadence_timestamp(k - 1, block_ms, 0))
            .collect();

        assert_eq!(wrong_projections(Chain::Arbitrum, &increments), expected_wrong);
    }

    // Robinhood at 100 ms: ten blocks take a second, so a gap is more than two seconds over them.
    #[rstest]
    #[case::twice_the_block_time(2, WINDOW)]
    #[case::more_than_twice(3, 1)]
    fn a_gap_is_more_than_twice_the_block_time(
        #[case] increment_secs: u64,
        #[case] expected_samples: usize,
    ) {
        let mut tracker = PhaseTracker::new(Interval::Measured { average_micros: 100_000 });
        for k in 0..=WINDOW as u64 {
            tracker.observe(k, cadence_timestamp(k, 100, 0));
        }
        let newest = WINDOW as u64;

        tracker.observe(newest + 10, cadence_timestamp(newest, 100, 0) + increment_secs);

        assert_eq!(tracker.samples.len(), expected_samples);
    }

    #[test]
    fn a_variable_chain_that_changes_its_block_time_is_followed() {
        // Arbitrum at four blocks a second, then two.
        let increments = increments(&("1000".repeat(WINDOW) + &"10".repeat(2 * WINDOW)));

        // The cold start misses blocks that open a second while the run is short; after the
        // change, odd blocks are a second off until the window holds mostly the new rate.
        assert_eq!(
            wrong_projections(Chain::Arbitrum, &increments),
            vec![
                1, 2, 4, 8, 9, 12, 16, 17, 28, 32, 33, 60, 64, 65, 124, 128, 129, 515, 517, 519,
                521, 523, 525, 527, 529, 531, 533, 535, 537, 539, 541, 543, 545, 547, 549, 551,
                553, 555, 557, 559, 561, 563, 565, 567, 569, 571, 573, 575, 577, 579, 581, 583,
                585, 587, 589, 591, 593, 595, 599, 601, 605, 607, 613, 615, 625, 627,
            ]
        );
    }

    /// Fixed timing is exact from the 5th header on, variable timing once the window is full.
    #[rstest]
    fn a_reorg_leaves_the_projection_on_the_chain_that_survived(
        #[values((Chain::Base, 200, 5), (Chain::Robinhood, 100, 300))] chain: (Chain, u64, usize),
        #[values(0, 1, 2, 3, 4)] depth: u64,
        #[values(0, 100, 300, 500, 700, 900)] offset_ms: u64,
    ) {
        let (chain, block_ms, from) = chain;
        // The chain reverts to block 400 - depth and re-mines on the same cadence. At depth 0
        // the newest header repeats.
        let numbers: Vec<u64> = (0..=400)
            .chain(400 - depth..=420)
            .collect();

        assert_cadence_projected(chain, block_ms, from, &numbers, offset_ms);
    }

    #[rstest]
    fn an_older_header_projects_from_its_own_block(
        #[values((Chain::Base, 200, 5), (Chain::Robinhood, 100, 300))] chain: (Chain, u64, usize),
        #[values(0, 100, 300, 500, 700, 900)] offset_ms: u64,
    ) {
        let (chain, block_ms, from) = chain;
        // An extractor behind the others delivers block 399 after block 400.
        let numbers: Vec<u64> = (0..=400)
            .chain(399..=399)
            .chain(401..=420)
            .collect();

        assert_cadence_projected(chain, block_ms, from, &numbers, offset_ms);
    }

    #[rstest]
    fn partial_headers_leave_the_measurement_alone(
        #[values((Chain::Base, 200, 5), (Chain::Robinhood, 100, 300))] chain: (Chain, u64, usize),
        #[values(0, 100, 300, 500, 700, 900)] offset_ms: u64,
    ) {
        let (chain, block_ms, from) = chain;
        let at = |number| cadence_timestamp(number, block_ms, offset_ms);
        let mut projector = ExecutionBlockProjector::new(chain);
        for (index, number) in (0..400).enumerate() {
            let next = BlockContext::new(number + 1, at(number + 1));
            let projected = projector.project(&header_at(number, at(number)));
            if index >= from {
                assert_eq!(projected, next, "after header {number}");
            }
            // Two partials of the block still being built arrive before its confirmed header.
            for index in 0..2 {
                let partial = partial_at(next.number(), next.timestamp(), index);
                assert_eq!(projector.project(&partial), next);
            }
        }
    }

    #[rstest]
    fn a_revert_of_partials_targets_the_open_block(
        #[values((Chain::Base, 200), (Chain::Robinhood, 100))] chain: (Chain, u64),
        #[values(0, 100, 300, 500, 700, 900)] offset_ms: u64,
    ) {
        let (chain, block_ms) = chain;
        let at = |number| cadence_timestamp(number, block_ms, offset_ms);
        let mut projector = ExecutionBlockProjector::new(chain);
        for number in 0..=400 {
            projector.project(&header_at(number, at(number)));
        }

        // The second partial of block 401 is dropped; the header names sealed block 400.
        let revert = BlockHeader { revert: true, ..partial_at(400, at(400), 1) };

        assert_eq!(projector.project(&revert), BlockContext::new(401, at(401)));
    }

    #[test]
    fn projections_are_counted_against_the_next_header() {
        // Base from a phase of 0.2 s: the projection of block 4 is a second early (see
        // `a_fixed_sub_second_interval_misses_at_most_the_first_boundary`), the 8 others of
        // blocks 1 to 9 are exact, and partials are not scored.
        let recorder = DebuggingRecorder::new();
        let snapshotter = recorder.snapshotter();
        metrics::with_local_recorder(&recorder, || {
            let mut projector = ExecutionBlockProjector::new(Chain::Base);
            for number in 0..10 {
                let timestamp = cadence_timestamp(number, 200, 200);
                projector.project(&partial_at(number, timestamp, 0));
                projector.project(&header_at(number, timestamp));
            }
        });

        let mut counts: Vec<(String, u64)> = snapshotter
            .snapshot()
            .into_vec()
            .into_iter()
            .filter(|(key, ..)| key.key().name() == "execution_block_projections_total")
            .map(|(key, _, _, value)| {
                let labels: Vec<String> = key
                    .key()
                    .labels()
                    .map(|label| format!("{}={}", label.key(), label.value()))
                    .collect();
                let DebugValue::Counter(count) = value else { panic!("not a counter") };
                (labels.join(","), count)
            })
            .collect();
        counts.sort();

        assert_eq!(
            counts,
            vec![
                ("chain=base,outcome=early".to_owned(), 1),
                ("chain=base,outcome=exact".to_owned(), 8),
                ("chain=base,outcome=late".to_owned(), 0),
            ]
        );
    }

    /// The warnings `run` logs, each as its message.
    fn warnings(run: impl FnOnce()) -> Vec<String> {
        #[derive(Clone, Default)]
        struct Lines(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);
        impl std::io::Write for Lines {
            fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
                self.0
                    .lock()
                    .map_err(|poisoned| std::io::Error::other(poisoned.to_string()))?
                    .extend_from_slice(buf);
                Ok(buf.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        let lines = Lines::default();
        let writer = lines.clone();
        let subscriber = tracing_subscriber::fmt()
            .with_writer(move || writer.clone())
            .with_max_level(tracing::Level::WARN)
            .without_time()
            .with_level(false)
            .with_target(false)
            .with_ansi(false)
            .finish();
        tracing::subscriber::with_default(subscriber, run);
        let output = String::from_utf8(
            lines
                .0
                .lock()
                .expect("not poisoned")
                .clone(),
        )
        .expect("utf-8 logs");
        output
            .lines()
            .map(|line| {
                line.split(" number=")
                    .next()
                    .unwrap_or(line)
                    .trim()
                    .to_owned()
            })
            .collect()
    }

    // A fixed interval says which blocks are possible; a header that breaks it warns once.
    #[rstest]
    #[case::slotted_on_time(Chain::Ethereum, vec![12, 12, 12], vec![])]
    #[case::slotted_missed_slot(Chain::Ethereum, vec![12, 24, 12], vec![])]
    #[case::slotted_shorter_slots(
        Chain::Ethereum,
        vec![12, 6, 6],
        vec!["execution blocks come faster than the chain's block interval"],
    )]
    #[case::slotted_off_the_grid(
        Chain::Ethereum,
        vec![12, 13, 12],
        vec!["execution block is off the chain's slot grid"],
    )]
    #[case::exact_on_time(Chain::Unichain, vec![1, 1, 1], vec![])]
    #[case::exact_late(
        Chain::Unichain,
        vec![1, 2, 1],
        vec!["execution block came later than the chain's exact block interval"],
    )]
    fn a_whole_second_schedule_warns_when_a_block_breaks_it(
        #[case] chain: Chain,
        #[case] increments: Vec<u64>,
        #[case] expected: Vec<&str>,
    ) {
        assert_eq!(warnings(|| drop(wrong_projections(chain, &increments))), expected);
    }

    // Base keeps exactly 200 ms, Polygon at least 1.5 s; block 200 comes 10 s late on both.
    #[rstest]
    // On Base only block 200 is off the schedule: it warns once, and the phase restarts from it.
    #[case::exact_late(
        Chain::Base,
        200,
        vec!["execution block came later than the chain's exact block interval"],
    )]
    #[case::minimum_late(Chain::Polygon, 1_500, vec![])]
    fn a_late_block_warns_only_on_an_exact_schedule(
        #[case] chain: Chain,
        #[case] block_ms: u64,
        #[case] expected: Vec<&str>,
    ) {
        let at = |k: u64| cadence_timestamp(k, block_ms, if k >= 200 { 10_000 } else { 0 });
        let increments: Vec<u64> = (1..400)
            .map(|k| at(k) - at(k - 1))
            .collect();

        assert_eq!(warnings(|| drop(wrong_projections(chain, &increments))), expected);
    }

    #[test]
    fn a_stale_fixed_interval_warns_once() {
        // Base on 100 ms blocks against its configured exact 200 ms: the phase breaks whenever a
        // second boundary falls where the 200 ms schedule expects none, on many headers.
        let increments: Vec<u64> = (1..400)
            .map(|k| cadence_timestamp(k, 100, 0) - cadence_timestamp(k - 1, 100, 0))
            .collect();

        let logged = warnings(|| drop(wrong_projections(Chain::Base, &increments)));

        assert_eq!(logged, vec!["execution block off the chain's exact block interval"]);
    }

    // Block 200 replaces or reverts a header the schedule did not expect, which no warning
    // reports; a late block before it warns as it comes.
    #[rstest]
    // Polygon block 200 comes 3 s late, then 199 arrives again.
    #[case::minimum_revert_after_a_late_block(
        Chain::Polygon,
        1_500,
        3_000,
        (199, 1_000_298),
        vec![],
    )]
    // Ethereum block 200 comes one slot late, then 199 arrives again.
    #[case::slotted_revert_after_a_skipped_slot(
        Chain::Ethereum,
        12_000,
        12_000,
        (199, 1_002_388),
        vec![],
    )]
    // Polygon block 200 on time, then a block 200 one second earlier.
    #[case::minimum_same_height_earlier(Chain::Polygon, 1_500, 0, (200, 1_000_299), vec![])]
    // Base block 200 comes 10 s late, then 199 arrives again.
    #[case::exact_revert_after_a_late_block(
        Chain::Base,
        200,
        10_000,
        (199, 1_000_039),
        vec!["execution block came later than the chain's exact block interval"],
    )]
    fn a_replaced_header_logs_no_schedule_warning(
        #[case] chain: Chain,
        #[case] block_ms: u64,
        #[case] late_ms: u64,
        #[case] replacing: (u64, u64),
        #[case] expected: Vec<&str>,
    ) {
        let mut projector = ExecutionBlockProjector::new(chain);

        let logged = warnings(|| {
            for k in 1..=200 {
                let late = if k == 200 { late_ms } else { 0 };
                projector.project(&header_at(k, cadence_timestamp(k, block_ms, late)));
            }
            projector.project(&header_at(replacing.0, replacing.1));
        });

        assert_eq!(logged, expected);
    }

    // The recorded headers of the chains with a fixed interval keep their schedules.
    #[rstest]
    #[case::base(Chain::Base, recorded!("base_62719000"))]
    #[case::polygon(Chain::Polygon, recorded!("polygon_98336736"))]
    fn recorded_fixed_headers_log_no_warning(#[case] chain: Chain, #[case] recorded: &str) {
        let increments = increments(recorded);

        assert_eq!(warnings(|| drop(wrong_projections(chain, &increments))), Vec::<String>::new());
    }

    // 1.5 s slots from a phase of 0.3 s; block 200 skips one slot and block 300 three more. A
    // slotted chain keeps its phase across the skipped slots, a minimum one restarts it.
    #[rstest]
    // Only the late blocks are wrong on the slotted chain; the minimum one also misses block 201.
    #[case::slotted(
        BlockTiming::Slotted { interval: Duration::from_millis(1_500) },
        vec![200, 300]
    )]
    #[case::minimum(
        BlockTiming::Minimum { interval: Duration::from_millis(1_500) },
        vec![200, 201, 300]
    )]
    fn skipped_slots_keep_the_phase(#[case] timing: BlockTiming, #[case] expected_wrong: Vec<u64>) {
        let slot = |k: u64| match k {
            0..200 => k,
            200..300 => k + 1,
            _ => k + 4,
        };
        let at = |k: u64| 1_000_000 + (1_500 * slot(k) + 300) / 1_000;
        let increments: Vec<u64> = (1..400)
            .map(|k| at(k) - at(k - 1))
            .collect();

        let mut wrong = Vec::new();
        let logged = warnings(|| wrong = wrong_projections_with(timing, &increments));

        assert_eq!(wrong, expected_wrong);
        assert_eq!(logged, Vec::<String>::new());
    }

    // 1.5 s slots; from block 200 on, blocks land 700 ms off the grid. Block 200 fits no count of
    // slots and warns; the phase restarts from it, and the blocks after it are on the new grid.
    #[test]
    fn a_block_off_the_slot_grid_warns() {
        let at = |k: u64| {
            let off_ms = if k >= 200 { 700 } else { 0 };
            1_000_000 + (1_500 * k + off_ms) / 1_000
        };
        let increments: Vec<u64> = (1..400)
            .map(|k| at(k) - at(k - 1))
            .collect();

        let logged = warnings(|| {
            drop(wrong_projections_with(
                BlockTiming::Slotted { interval: Duration::from_millis(1_500) },
                &increments,
            ))
        });

        assert_eq!(logged, vec!["execution block is off the chain's slot grid"]);
    }
}
