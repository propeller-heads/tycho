//! Projects the block a quote will execute in from the stream's headers.

use std::collections::VecDeque;

use metrics::counter;
use tracing::{debug, warn};
use tycho_client::feed::BlockHeader;
use tycho_common::{
    models::{chain_config::BlockTiming, Chain},
    simulation::protocol_sim::BlockContext,
};

/// Confirmed headers kept to measure the block time of a chain with variable timing. Whole-second
/// timestamps put less than a second of error on the `WINDOW - 1` intervals a full window spans:
/// under 8 ms per block.
const WINDOW: usize = 128;

/// Phases and block times are signed microseconds.
const MICROS_PER_SEC: i128 = 1_000_000;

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
    lo: i128,
    hi: i128,
}

impl PhaseBounds {
    const UNKNOWN: Self = Self { lo: 0, hi: MICROS_PER_SEC };

    /// These bounds shifted by `shift_micros` and cut to `[0, 1s)`, where a phase lies. `None`
    /// when no phase in them stays there.
    fn moved(self, shift_micros: i128) -> Option<Self> {
        let lo = (self.lo + shift_micros).max(0);
        let hi = (self.hi + shift_micros).min(MICROS_PER_SEC);
        (lo < hi).then_some(Self { lo, hi })
    }

    /// These bounds after more than `blocks` slots of `step_micros`, some left empty, over which
    /// a timestamp gained `increment_secs`: the span of the bounds of every slot count that
    /// keeps a phase in `[0, 1s)`. `None` when none does.
    ///
    /// `slots` slots shift the bounds by `slots·step - increment·1s`, which keeps some phase in
    /// `[0, 1s)` exactly when it lies in `(-hi, 1s - lo)`. The shift grows with `slots`, so the
    /// counts that fit run unbroken from the first to the last: the first sets `lo`, the last
    /// `hi`.
    fn after_skipped_slots(
        self,
        blocks: i128,
        increment_secs: i128,
        step_micros: i128,
    ) -> Option<Self> {
        let increment_micros = increment_secs * MICROS_PER_SEC;
        let first = (blocks + 1).max((increment_micros - self.hi).div_euclid(step_micros) + 1);
        let last = (increment_micros + MICROS_PER_SEC - self.lo - 1).div_euclid(step_micros);
        let shift = |slots: i128| slots * step_micros - increment_micros;
        (first <= last).then(|| Self {
            lo: (self.lo + shift(first)).max(0),
            hi: (self.hi + shift(last)).min(MICROS_PER_SEC),
        })
    }

    /// The whole seconds a timestamp most likely gains over `step_micros` of real time: the
    /// second holding the middle of `[lo, hi)` a step on holds most of it, the earlier one on a
    /// tie.
    fn likely_increment(self, step_micros: i128) -> i128 {
        (self.lo + self.hi - 1 + 2 * step_micros) / (2 * MICROS_PER_SEC)
    }
}

/// A confirmed header the projector keeps, with the phase bounds known once it was observed.
#[derive(Debug, Clone, Copy)]
struct Sample {
    number: u64,
    timestamp: u64,
    phase: PhaseBounds,
}

impl Sample {
    /// The gap from this sample to `header`.
    fn gap_to(&self, header: &BlockHeader) -> Gap {
        Gap {
            blocks: i128::from(header.number) - i128::from(self.number),
            secs: i128::from(header.timestamp) - i128::from(self.timestamp),
        }
    }
}

/// The blocks between two headers and the whole seconds the later one's timestamp gained.
#[derive(Debug, Clone, Copy)]
struct Gap {
    blocks: i128,
    secs: i128,
}

/// The confirmed headers of a chain, and what they say about the next one.
#[derive(Debug)]
struct PhaseTracker {
    timing: BlockTiming,
    /// Confirmed headers, oldest first: the newest alone on a fixed interval, the run since the
    /// last header its rate did not explain, up to [`WINDOW`], on a variable one.
    samples: VecDeque<Sample>,
    /// Whether a header broke the chain's fixed schedule. One break proves the configured
    /// interval stale, so only the first one warns.
    stale_reported: bool,
}

impl PhaseTracker {
    fn new(timing: BlockTiming) -> Self {
        Self { timing, samples: VecDeque::new(), stale_reported: false }
    }

    /// The whole seconds the block after `header` most likely gains, from the phase the newest
    /// sample carries to `header`.
    fn next_increment(&self, header: &BlockHeader) -> i128 {
        let phase = self
            .samples
            .back()
            .map_or(PhaseBounds::UNKNOWN, |reference| {
                self.carried_or_restarted(reference.phase, reference.gap_to(header))
            });
        phase.likely_increment(self.micros_per_block())
    }

    fn observe(&mut self, header: &BlockHeader) {
        // A header at or below the newest sample replaces the samples from its height on (a
        // revert, a reorg or a repeat). Its phase follows from the newest sample left or, when
        // none is left, from the newest one dropped.
        let newest = self.samples.back().copied();
        let kept = self
            .samples
            .partition_point(|sample| sample.number < header.number);
        self.samples.truncate(kept);
        let phase = match self.samples.back().copied().or(newest) {
            Some(reference) => self.phase_after(reference, header),
            None => PhaseBounds::UNKNOWN,
        };
        let most = match self.timing {
            BlockTiming::Variable { .. } => WINDOW,
            BlockTiming::Exact { .. } |
            BlockTiming::Slotted { .. } |
            BlockTiming::Minimum { .. } => 1,
        };
        if self.samples.len() == most {
            self.samples.pop_front();
        }
        self.samples.push_back(Sample {
            number: header.number,
            timestamp: header.timestamp,
            phase,
        });
    }

    /// The phase bounds of `header`, carried over from `reference`.
    fn phase_after(&mut self, reference: Sample, header: &BlockHeader) -> PhaseBounds {
        let gap = reference.gap_to(header);
        if gap.blocks > 0 && gap.secs < 0 {
            warn!(
                number = header.number,
                timestamp = header.timestamp,
                previous_timestamp = reference.timestamp,
                "execution block timestamp went backwards"
            );
            return PhaseBounds::UNKNOWN;
        }
        // A header at or below the reference has replaced it (see `observe`), and a fork's
        // block can carry any timestamp: only a later block is held to the schedule.
        if gap.blocks > 0 {
            if !self.rate_explains(gap) {
                debug!(
                    number = header.number,
                    increment_secs = gap.secs,
                    "execution block ends the measured run"
                );
                self.samples.clear();
                return PhaseBounds::UNKNOWN;
            }
            if self
                .carried(reference.phase, gap)
                .is_none()
            {
                self.report(header.number, gap.secs, self.shift(gap));
            }
        }
        self.carried_or_restarted(reference.phase, gap)
    }

    /// The microseconds a phase gains over `gap`: phase' = phase + blocks·step - secs·1s.
    fn shift(&self, gap: Gap) -> i128 {
        gap.blocks * self.micros_per_block() - gap.secs * MICROS_PER_SEC
    }

    /// `phase` carried over `gap`, a step being a block or, on a slotted chain whose blocks the
    /// phase does not explain, a slot of which some are skipped. `None` when no phase in `phase`
    /// explains the gap.
    fn carried(&self, phase: PhaseBounds, gap: Gap) -> Option<PhaseBounds> {
        phase
            .moved(self.shift(gap))
            .or_else(|| {
                matches!(self.timing, BlockTiming::Slotted { .. })
                    .then(|| {
                        phase.after_skipped_slots(gap.blocks, gap.secs, self.micros_per_block())
                    })
                    .flatten()
            })
    }

    /// `phase` carried over `gap`. A gap the phase does not explain restarts it, at the bounds
    /// the gap allows alone, or unknown when it allows none (a timestamp that went backwards).
    fn carried_or_restarted(&self, phase: PhaseBounds, gap: Gap) -> PhaseBounds {
        self.carried(phase, gap)
            .or_else(|| PhaseBounds::UNKNOWN.moved(self.shift(gap)))
            .unwrap_or(PhaseBounds::UNKNOWN)
    }

    /// Logs a later header that the phase before it does not explain: the phase would have
    /// gained `shift_micros` over it, a second or more when the header came too soon for any
    /// phase and minus a second or less when it came too late for any. One that breaks a fixed
    /// schedule proves the configured interval stale: the first warns, the rest log at debug
    /// level.
    fn report(&mut self, number: u64, increment_secs: i128, shift_micros: i128) {
        let broken = match self.timing {
            BlockTiming::Exact { .. } |
            BlockTiming::Slotted { .. } |
            BlockTiming::Minimum { .. }
                if shift_micros >= MICROS_PER_SEC =>
            {
                "execution blocks come faster than the chain's block interval"
            }
            BlockTiming::Exact { .. } if shift_micros <= -MICROS_PER_SEC => {
                "execution block came later than the chain's exact block interval"
            }
            BlockTiming::Exact { .. } => "execution block off the chain's exact block interval",
            BlockTiming::Slotted { .. } => "execution block is off the chain's slot grid",
            BlockTiming::Minimum { .. } | BlockTiming::Variable { .. } => {
                debug!(number, increment_secs, shift_micros, "execution block phase restarted");
                return;
            }
        };
        let timing = self.timing;
        if self.stale_reported {
            debug!(number, ?timing, "{broken}");
        } else {
            self.stale_reported = true;
            warn!(number, ?timing, "{broken}");
        }
    }

    /// The gap from the oldest sample to the newest, if they span a block. A fixed interval keeps
    /// one sample, which spans none.
    fn span(&self) -> Option<Gap> {
        let (oldest, newest) = (self.samples.front()?, self.samples.back()?);
        let span = Gap {
            blocks: i128::from(newest.number - oldest.number),
            secs: i128::from(newest.timestamp) - i128::from(oldest.timestamp),
        };
        (span.blocks > 0).then_some(span)
    }

    /// Whether some rate the samples allow explains a header `gap` after the newest sample.
    /// Whole-second timestamps leave the real time between two headers within a second either
    /// way of what their timestamps gained, for the samples and for the header.
    fn rate_explains(&self, gap: Gap) -> bool {
        self.span().is_none_or(|span| {
            (span.secs - 1).saturating_mul(gap.blocks) < (gap.secs + 1).saturating_mul(span.blocks) &&
                (span.secs + 1).saturating_mul(gap.blocks) >
                    (gap.secs - 1).saturating_mul(span.blocks)
        })
    }

    /// Microseconds of real time one block takes: the rate the samples measure once they span
    /// two blocks and a second (one interval alone can be a halt), else the chain's interval or
    /// average.
    fn micros_per_block(&self) -> i128 {
        match self.span() {
            Some(span) if span.secs > 0 && span.blocks > 1 => {
                span.secs * MICROS_PER_SEC / span.blocks
            }
            Some(_) | None => i128::try_from(
                self.timing
                    .expected_interval()
                    .get()
                    .as_micros(),
            )
            .expect("a block interval fits in i128 microseconds"),
        }
    }
}

/// Projects the block a quote will execute in: the next block for a confirmed header, the same
/// block for a partial one.
///
/// Timestamps are whole seconds but block times need not be, and some states compare the
/// execution timestamp for equality. So the projector tracks where in its second each header
/// lies ([`PhaseBounds`]) and steps one block on from there:
///
/// - by the interval of a fixed [`BlockTiming`]. A later header the interval rules out (faster than
///   it, late on an exact schedule, off the grid on a slotted one) proves the configured interval
///   stale: the first logs a warning, the rest log at debug level;
/// - by the rate measured over the last headers, at most [`WINDOW`], of a variable one, or its
///   average until they measure one. A header that no rate within the whole-second uncertainty of
///   those headers explains (a halt, a jump in block time) starts the measurement again. A change
///   of block time that the uncertainty admits stays in the window, which projects blocks up to a
///   second off until it holds mostly the new rate. On a chain whose intervals vary by more than a
///   second, few runs last long enough to measure, and the average sets most steps.
///
/// Its projections are as accurate as [`Update::execution_block`] states, a block on schedule at
/// most a second off at a second boundary the phase leaves open.
/// `execution_block_projections_total{chain, outcome}` counts the projections from confirmed
/// headers by `exact`, `early` and `late`, each when the next confirmed header names its block.
///
/// [`Update::execution_block`]: crate::protocol::models::Update::execution_block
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
        Self { chain, tracker: PhaseTracker::new(chain.block_timing()), projected: None }
    }

    /// Records `header` and returns the block a quote produced from it will execute in.
    pub fn project(&mut self, header: &BlockHeader) -> BlockContext {
        if header.partial_block_index.is_none() {
            self.score(header);
            self.tracker.observe(header);
            let projected = self.next_block(header);
            self.projected = Some(projected);
            projected
        } else if header.revert {
            // A revert that drops only partials names the newest sealed block, the parent of the
            // open block whose partials were dropped. Quotes execute in that open block.
            self.next_block(header)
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

    /// The block after `header`. A header at the end of the `u64` range projects to that end.
    fn next_block(&self, header: &BlockHeader) -> BlockContext {
        let increment = u64::try_from(self.tracker.next_increment(header))
            .expect("a block interval is not negative");
        BlockContext::new(
            header.number.saturating_add(1),
            header
                .timestamp
                .saturating_add(increment),
        )
    }
}

/// The `execution_block_projections_total` counters `snapshotter` holds, each as its labels
/// (`"chain=…,outcome=…"`) and count, sorted by labels.
#[cfg(test)]
pub fn projection_counts(snapshotter: &metrics_util::debugging::Snapshotter) -> Vec<(String, u64)> {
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
            let metrics_util::debugging::DebugValue::Counter(count) = value else {
                panic!("not a counter")
            };
            (labels.join(","), count)
        })
        .collect();
    counts.sort();
    counts
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use metrics_util::debugging::DebuggingRecorder;
    use rstest::rstest;
    use tycho_common::models::chain_config::BlockInterval;

    use super::*;

    fn millis(millis: u64) -> BlockInterval {
        BlockInterval::new(Duration::from_millis(millis)).unwrap()
    }

    /// Timestamp increments of consecutive recorded blocks, one digit per block, named
    /// `<chain>_<first block>.txt`: the `timestamp` of each block from the chain's JSON-RPC
    /// (`eth_getBlockByNumber`, `starknet_getBlockWithTxHashes` on Starknet), from the first
    /// block on.
    macro_rules! recorded {
        ($name:literal) => {
            include_str!(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/tests/assets/execution_block/",
                $name,
                ".txt"
            ))
            .trim()
            .bytes()
            .map(|digit| u64::from(digit - b'0'))
        };
    }

    fn header_at(number: u64, timestamp: u64) -> BlockHeader {
        BlockHeader { number, timestamp, ..Default::default() }
    }

    fn partial_at(number: u64, timestamp: u64, index: u32) -> BlockHeader {
        BlockHeader { partial_block_index: Some(index), ..header_at(number, timestamp) }
    }

    /// A projector for a chain with `timing`, which no built-in chain need have.
    fn projector_with(timing: BlockTiming) -> ExecutionBlockProjector {
        ExecutionBlockProjector {
            chain: Chain::Ethereum,
            tracker: PhaseTracker::new(timing),
            projected: None,
        }
    }

    /// Timestamps of consecutive blocks, the first at 1_000_000, from the increments between
    /// them.
    fn timestamps(increments: impl IntoIterator<Item = u64>) -> Vec<u64> {
        let mut timestamp = 1_000_000;
        let later = increments.into_iter().map(|increment| {
            timestamp += increment;
            timestamp
        });
        std::iter::once(1_000_000)
            .chain(later)
            .collect()
    }

    /// Timestamp of block `number` on a chain producing a block every `block_ms`, the first
    /// `offset_ms` into second 1_000_000.
    fn cadence_timestamp(number: u64, block_ms: u64, offset_ms: u64) -> u64 {
        1_000_000 + (block_ms * number + offset_ms) / 1_000
    }

    /// Replays consecutive headers, block k at the k-th of `timestamps`; returns the k whose
    /// projection was wrong.
    fn wrong_projections(
        projector: ExecutionBlockProjector,
        timestamps: impl IntoIterator<Item = u64>,
    ) -> Vec<u64> {
        replay(projector, timestamps)
            .into_iter()
            .filter(|(_, projected, actual)| projected != actual)
            .map(|(k, ..)| k)
            .collect()
    }

    /// Replays `timestamps` as consecutive headers from block 5_000_000. Each header after the
    /// first comes as its index, the block the header before it projected, and its own block.
    fn replay(
        mut projector: ExecutionBlockProjector,
        timestamps: impl IntoIterator<Item = u64>,
    ) -> Vec<(u64, BlockContext, BlockContext)> {
        let mut projected = None;
        let mut replayed = Vec::new();
        for (k, timestamp) in (0..).zip(timestamps) {
            let actual = BlockContext::new(5_000_000 + k, timestamp);
            if let Some(projected) = projected {
                replayed.push((k, projected, actual));
            }
            projected = Some(projector.project(&header_at(actual.number(), timestamp)));
        }
        replayed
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
        let projector = ExecutionBlockProjector::new(Chain::Ethereum);

        assert_eq!(wrong_projections(projector, timestamps(increments)), expected_wrong);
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
        let projector = ExecutionBlockProjector::new(Chain::Base);
        let at = |k| cadence_timestamp(k, 200, offset_ms);

        assert_eq!(wrong_projections(projector, (0..400).map(at)), expected_wrong);
    }

    // The phase [0.5, 1) s after a header at block 0 and second 0, then a header `blocks` and
    // `increment_secs` on.
    #[rstest]
    // Six 200 ms blocks take 1.2 s: every phase gains at least one second over them.
    #[case::blocks_faster_than_the_step(200, 6, 0, PhaseBounds::UNKNOWN)]
    // One 200 ms block gains at most one second.
    #[case::a_block_later_than_the_step(200, 1, 2, PhaseBounds::UNKNOWN)]
    // Three 200 ms blocks cross a second from [0.5, 1) s; staying in it fits [0, 0.4) s only.
    #[case::a_contradiction(200, 3, 0, PhaseBounds { lo: 600_000, hi: 1_000_000 })]
    #[case::a_fitting_increment(200, 3, 1, PhaseBounds { lo: 100_000, hi: 600_000 })]
    // One 1.5 s slot ends in [0, 0.5) s; two end 3 s on, in the same phase.
    #[case::a_skipped_slot(1_500, 1, 3, PhaseBounds { lo: 500_000, hi: 1_000_000 })]
    // No count of 1.5 s slots ends 4 s on: two end in [0, 0.5) s, three past 1 s.
    #[case::off_the_slot_grid(1_500, 1, 4, PhaseBounds::UNKNOWN)]
    fn an_increment_is_judged_against_the_phase(
        #[case] slot_ms: u64,
        #[case] blocks: u64,
        #[case] increment_secs: u64,
        #[case] expected: PhaseBounds,
    ) {
        let phase = PhaseBounds { lo: 500_000, hi: 1_000_000 };
        let mut tracker = PhaseTracker::new(BlockTiming::Slotted { interval: millis(slot_ms) });

        let after = tracker.phase_after(
            Sample { number: 0, timestamp: 0, phase },
            &header_at(blocks, increment_secs),
        );

        assert_eq!(after, expected);
    }

    // 0.4 s slots from a phase of [0.3, 0.4) s, one block on, a second later: two, three or four
    // slots keep a phase in the second, at [0.1, 0.2), [0.5, 0.6) and [0.9, 1.0) s.
    #[test]
    fn skipped_slots_span_every_count_that_fits() {
        let phase = PhaseBounds { lo: 300_000, hi: 400_000 };

        assert_eq!(
            phase.after_skipped_slots(1, 1, 400_000),
            Some(PhaseBounds { lo: 100_000, hi: 1_000_000 })
        );
    }

    /// Every slot count tried in turn, from one more than `blocks` to as many as fit in
    /// `increment_secs + 1` seconds.
    fn after_skipped_slots_one_by_one(
        phase: PhaseBounds,
        blocks: i128,
        increment_secs: i128,
        step_micros: i128,
    ) -> Option<PhaseBounds> {
        (blocks + 1..=(increment_secs + 1) * MICROS_PER_SEC / step_micros)
            .filter_map(|slots| phase.moved(slots * step_micros - increment_secs * MICROS_PER_SEC))
            .reduce(|span, bounds| PhaseBounds {
                lo: span.lo.min(bounds.lo),
                hi: span.hi.max(bounds.hi),
            })
    }

    #[test]
    fn skipped_slots_match_trying_every_count() {
        let tenths = (0..=10).map(|tenth| tenth * 100_000);
        for step_micros in [300_000, 400_000, 700_000, 1_000_000, 1_500_000, 12_000_000] {
            for lo in tenths.clone() {
                for hi in tenths.clone().filter(|&hi| hi > lo) {
                    let phase = PhaseBounds { lo, hi };
                    for blocks in 1..=3 {
                        for increment_secs in 0..=40 {
                            assert_eq!(
                                phase.after_skipped_slots(blocks, increment_secs, step_micros),
                                after_skipped_slots_one_by_one(
                                    phase,
                                    blocks,
                                    increment_secs,
                                    step_micros
                                ),
                                "{phase:?}, {blocks} blocks, {increment_secs} s, {step_micros} µs"
                            );
                        }
                    }
                }
            }
        }
    }

    // A header far in the future, as a corrupt one could carry, is judged in constant time and
    // projected one block interval on: 0.2 s and Robinhood's 101 ms average stay in the second
    // of a phase they know nothing of, 12 s are 12 s.
    #[rstest]
    #[case::exact(Chain::Base, (5_000_002, 0))]
    #[case::slotted(Chain::Ethereum, (5_000_002, 12))]
    #[case::variable(Chain::Robinhood, (5_000_002, 0))]
    fn a_header_far_in_the_future_is_projected(#[case] chain: Chain, #[case] expected: (u64, u64)) {
        let mut projector = ExecutionBlockProjector::new(chain);
        projector.project(&header_at(5_000_000, 1_000_000));
        let far = u64::MAX / 2;

        let projected = projector.project(&header_at(5_000_001, far));

        assert_eq!((projected.number(), projected.timestamp() - far), expected);
    }

    #[test]
    fn a_header_at_the_end_of_the_range_projects_to_the_end() {
        let mut projector = ExecutionBlockProjector::new(Chain::Ethereum);

        let projected = projector.project(&header_at(u64::MAX, u64::MAX));

        assert_eq!(projected, BlockContext::new(u64::MAX, u64::MAX));
    }

    /// The (matched, scored) projections recorded headers replay at, scored from the 130th
    /// header on, once a window is full. None breaks its chain's schedule. Starknet's blocks come
    /// 1 or 2 s apart but once 4 s, which no rate the window measured explains, so the
    /// measurement starts again there.
    #[rstest]
    #[case::base_200ms(Chain::Base, recorded!("base_62719000"), (871, 871))]
    #[case::polygon_1500ms(Chain::Polygon, recorded!("polygon_98336736"), (871, 871))]
    #[case::elysium_100ms(Chain::Elysium, recorded!("elysium_15396963"), (846, 871))]
    #[case::robinhood_100ms(Chain::Robinhood, recorded!("robinhood_128161943"), (809, 871))]
    #[case::arbitrum_regular(Chain::Arbitrum, recorded!("arbitrum_501622803"), (375, 383))]
    #[case::arbitrum_irregular(Chain::Arbitrum, recorded!("arbitrum_527849000"), (671, 871))]
    #[case::starknet_1_or_2s(Chain::Starknet, recorded!("starknet_19958043"), (740, 871))]
    fn recorded_headers_are_projected(
        #[case] chain: Chain,
        #[case] recorded: impl Iterator<Item = u64>,
        #[case] expected: (usize, usize),
    ) {
        let timestamps = timestamps(recorded);
        let first_scored = WINDOW + 2;
        let scored = timestamps.len() - first_scored;

        let mut wrong = Vec::new();
        let logged =
            warnings(|| wrong = wrong_projections(ExecutionBlockProjector::new(chain), timestamps));

        wrong.retain(|&block| block >= first_scored as u64);
        assert_eq!((scored - wrong.len(), scored), expected);
        assert_eq!(logged, Vec::<String>::new());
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
            9, 20, 30, 40, 50, 60, 70, 80, 90, 100, 110, 120,
            300, 309, 320, 330, 340, 350, 360, 370, 380, 390, 400, 410, 420,
        ],
    )]
    #[case::new_block_time(
        (250, 15_000),
        vec![
            9, 20, 30, 40, 50, 60, 70, 80, 90, 100, 110, 120,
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
        let projector = ExecutionBlockProjector::new(Chain::Robinhood);

        assert_eq!(wrong_projections(projector, (0..800).map(at)), expected_wrong);
    }

    /// The projections that missed, as (k, projected minus actual seconds), over consecutive
    /// blocks `intervals_ms` apart from block k = 0 at second 1_000_000, after the first `skip`.
    fn misses(chain: Chain, intervals_ms: &[(usize, u64)], skip: u64) -> Vec<(u64, i64)> {
        let mut real_ms = 1_000_000_000;
        let timestamps = std::iter::once(real_ms / 1_000).chain(
            intervals_ms
                .iter()
                .flat_map(|&(count, ms)| std::iter::repeat_n(ms, count))
                .map(|ms| {
                    real_ms += ms;
                    real_ms / 1_000
                }),
        );
        replay(ExecutionBlockProjector::new(chain), timestamps)
            .into_iter()
            .filter(|(k, ..)| *k > skip)
            .map(|(k, projected, actual)| {
                (k, projected.timestamp().cast_signed() - actual.timestamp().cast_signed())
            })
            .filter(|(_, error)| *error != 0)
            .collect()
    }

    // Robinhood at 100 ms, with a 60 s interval after a halt or at the start. A late block is
    // projected early by its delay. The block after a long interval ends the run it started, as
    // no rate explains both, so the projections after it miss by at most a second, at blocks
    // that open a second while the new run is short.
    #[rstest]
    #[case::halt_then_one_slow_block(
        vec![(299, 100), (1, 60_000), (1, 60_000), (300, 100)],
        299,
        vec![
            (300, -59), (301, -60), (302, -1), (311, 1), (322, -1), (332, -1), (342, -1),
            (352, -1), (362, -1), (372, -1), (382, -1), (392, -1), (402, -1), (412, -1), (422, -1),
        ],
    )]
    #[case::cold_start_on_a_slow_block(
        vec![(1, 60_000), (300, 100)],
        0,
        vec![
            (1, -60), (21, -1), (31, -1), (41, -1), (51, -1), (61, -1), (71, -1), (81, -1),
            (101, -1), (111, -1),
        ],
    )]
    fn a_single_long_interval_is_not_a_rate(
        #[case] intervals_ms: Vec<(usize, u64)>,
        #[case] skip: u64,
        #[case] expected_misses: Vec<(u64, i64)>,
    ) {
        assert_eq!(misses(Chain::Robinhood, &intervals_ms, skip), expected_misses);
    }

    // Arbitrum at 250 ms after 50 blocks 3 s apart. The first fast block is projected 3 s on,
    // as the slow ones came, and ends their run: the projections after it miss by at most a
    // second while the new run is short.
    #[test]
    fn a_variable_chain_that_speeds_up_is_followed() {
        let intervals_ms = [(200, 250), (50, 3_000), (300, 250)];

        assert_eq!(
            misses(Chain::Arbitrum, &intervals_ms, 250),
            vec![(251, 3), (282, -1), (286, -1)]
        );
    }

    #[rstest]
    // Arbitrum's average is 272 ms. A block every 12 s is measured once two intervals agree: the
    // first two projections, from the average, are wrong. Near the average, the cold start
    // misses blocks that open a second while the run is short.
    #[case::slower_than_the_average(12_000, vec![1, 2])]
    #[case::near_the_average(250, vec![3, 8, 12, 16, 20, 32, 36, 64, 68, 128])]
    fn a_variable_chain_off_its_average_is_measured(
        #[case] block_ms: u64,
        #[case] expected_wrong: Vec<u64>,
    ) {
        let projector = ExecutionBlockProjector::new(Chain::Arbitrum);
        let at = |k| cadence_timestamp(k, block_ms, 0);

        assert_eq!(wrong_projections(projector, (0..400).map(at)), expected_wrong);
    }

    // Robinhood at 100 ms: the window keeps blocks 1 to 128, whose 128 samples gained 12 s over
    // 127 blocks, so ten blocks take from 11/12.7 = 0.87 to 13/12.7 = 1.02 s, which a timestamp
    // 2 s on fits and one 3 s on does not. A header that fits keeps the window full.
    #[rstest]
    #[case::within_a_second_of_the_rate(2, 128)]
    #[case::beyond_it(3, 1)]
    fn a_header_the_measured_rate_does_not_explain_ends_the_run(
        #[case] increment_secs: u64,
        #[case] expected_samples: usize,
    ) {
        let mut tracker = PhaseTracker::new(BlockTiming::Variable { average: millis(100) });
        for k in 0..=128 {
            tracker.observe(&header_at(k, cadence_timestamp(k, 100, 0)));
        }

        tracker.observe(&header_at(138, cadence_timestamp(128, 100, 0) + increment_secs));

        assert_eq!(tracker.samples.len(), expected_samples);
    }

    #[test]
    fn a_variable_chain_that_changes_its_block_time_is_followed() {
        // Arbitrum at four blocks a second, then two.
        let increments = "1000".repeat(WINDOW) + &"10".repeat(2 * WINDOW);
        let timestamps = timestamps(
            increments
                .bytes()
                .map(|digit| u64::from(digit - b'0')),
        );

        // The cold start misses blocks that open a second while the run is short; after the
        // change, odd blocks are a second off until the window holds mostly the new rate.
        assert_eq!(
            wrong_projections(ExecutionBlockProjector::new(Chain::Arbitrum), timestamps),
            vec![
                1, 4, 5, 8, 9, 12, 16, 17, 28, 32, 33, 60, 64, 65, 124, 128, 129, 515, 517, 519,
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
        // Block 399 arrives again after block 400, and the next header is block 401.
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

        // Block 401's partials are dropped, the second the last received; the header names sealed
        // block 400.
        let revert = BlockHeader { revert: true, ..partial_at(400, at(400), 1) };

        assert_eq!(projector.project(&revert), BlockContext::new(401, at(401)));
    }

    #[rstest]
    fn a_revert_of_partials_above_the_newest_sample_carries_its_phase(
        #[values(100, 200, 300)] block_ms: u64,
        #[values(0, 100, 300, 500, 700, 900)] offset_ms: u64,
        #[values(1, 2, 3, 4, 7)] above: u64,
    ) {
        let at = |number| cadence_timestamp(number, block_ms, offset_ms);
        let mut projector = projector_with(BlockTiming::Exact { interval: millis(block_ms) });
        for number in 0..=400 {
            projector.project(&header_at(number, at(number)));
        }

        // Blocks after 400 arrive as partials only; a revert that drops the open block's partials
        // names its sealed parent, `above` blocks past block 400.
        let sealed = 400 + above;
        let revert = BlockHeader { revert: true, ..partial_at(sealed, at(sealed), 1) };

        assert_eq!(projector.project(&revert), BlockContext::new(sealed + 1, at(sealed + 1)));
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

        assert_eq!(
            projection_counts(&snapshotter),
            vec![
                ("chain=base,outcome=early".to_owned(), 1),
                ("chain=base,outcome=exact".to_owned(), 8),
                ("chain=base,outcome=late".to_owned(), 0),
            ]
        );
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
        let projector = ExecutionBlockProjector::new(chain);

        let logged = warnings(|| drop(wrong_projections(projector, timestamps(increments))));

        assert_eq!(logged, expected);
    }

    // Block 200 comes 10 s late and the schedule continues from it: only its projection is
    // wrong. Base keeps exactly 200 ms, so the block warns; Polygon keeps at least 1.5 s.
    #[rstest]
    #[case::exact(
        Chain::Base,
        200,
        vec!["execution block came later than the chain's exact block interval"],
    )]
    #[case::minimum(Chain::Polygon, 1_500, vec![])]
    fn a_late_block_restarts_the_phase_and_warns_on_an_exact_schedule(
        #[case] chain: Chain,
        #[case] block_ms: u64,
        #[case] expected: Vec<&str>,
    ) {
        let at = |k| cadence_timestamp(k, block_ms, if k >= 200 { 10_000 } else { 0 });
        let projector = ExecutionBlockProjector::new(chain);

        let mut wrong = Vec::new();
        let logged = warnings(|| wrong = wrong_projections(projector, (0..400).map(at)));

        assert_eq!(wrong, vec![200]);
        assert_eq!(logged, expected);
    }

    // Robinhood's block 3 is stamped a second before block 2: each such header warns, and block
    // 5 goes back again.
    #[test]
    fn a_timestamp_going_backwards_warns_every_time() {
        let projector = ExecutionBlockProjector::new(Chain::Robinhood);
        let timestamps = [1_000_000, 1_000_001, 1_000_000, 1_000_001, 1_000_000];

        let logged = warnings(|| drop(wrong_projections(projector, timestamps)));

        assert_eq!(
            logged,
            vec![
                "execution block timestamp went backwards",
                "execution block timestamp went backwards",
            ]
        );
    }

    #[test]
    fn a_stale_fixed_interval_warns_once() {
        // Base on 100 ms blocks against its configured exact 200 ms: the phase breaks whenever a
        // second boundary falls where the 200 ms schedule expects none, on many headers.
        let projector = ExecutionBlockProjector::new(Chain::Base);
        let at = |k| cadence_timestamp(k, 100, 0);

        let logged = warnings(|| drop(wrong_projections(projector, (0..400).map(at))));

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

    // 1.5 s slots from a phase of 0.3 s; block 200 skips one slot and block 300 three more. A
    // slotted chain keeps its phase across the skipped slots, a minimum one restarts it.
    #[rstest]
    // Only the late blocks are wrong on the slotted chain; the minimum one also misses block 201.
    #[case::slotted(
        BlockTiming::Slotted { interval: millis(1_500) },
        vec![200, 300]
    )]
    #[case::minimum(
        BlockTiming::Minimum { interval: millis(1_500) },
        vec![200, 201, 300]
    )]
    fn skipped_slots_keep_the_phase(#[case] timing: BlockTiming, #[case] expected_wrong: Vec<u64>) {
        let slot = |k: u64| match k {
            0..200 => k,
            200..300 => k + 1,
            _ => k + 4,
        };
        let at = |k| cadence_timestamp(slot(k), 1_500, 300);

        let mut wrong = Vec::new();
        let logged =
            warnings(|| wrong = wrong_projections(projector_with(timing), (0..400).map(at)));

        assert_eq!(wrong, expected_wrong);
        assert_eq!(logged, Vec::<String>::new());
    }

    // 1.5 s slots; from block 200 on, blocks land 700 ms off the grid. Block 200 fits no count of
    // slots and warns; the phase restarts from it, and the blocks after it are on the new grid.
    #[test]
    fn a_block_off_the_slot_grid_warns() {
        let projector = projector_with(BlockTiming::Slotted { interval: millis(1_500) });
        let at = |k| cadence_timestamp(k, 1_500, if k >= 200 { 700 } else { 0 });

        let logged = warnings(|| drop(wrong_projections(projector, (0..400).map(at))));

        assert_eq!(logged, vec!["execution block is off the chain's slot grid"]);
    }
}
