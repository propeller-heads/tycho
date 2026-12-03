//! Projects the block a quote will execute in from the stream's headers.

use std::{collections::VecDeque, num::NonZeroU64};

use tracing::debug;
use tycho_client::feed::BlockHeader;
use tycho_common::{models::Chain, simulation::protocol_sim::BlockContext};

/// Confirmed headers kept to measure the block time. A full window spans `WINDOW - 1` block
/// intervals, and whole-second timestamps put less than a second of error on that span, so the
/// measured rate is off by less than `1 / (WINDOW - 1)` seconds (8 ms) per block, whatever the
/// block frequency. At 100 ms blocks the window covers 13 seconds, so a change of block time is
/// followed within that.
const WINDOW: usize = 128;

const MICROS_PER_SEC: u64 = 1_000_000;

/// Range `[lo, hi)` of a header's sub-second offset in microseconds (real time minus its
/// whole-second timestamp), narrowed by every observed increment up to that header.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct PhaseBounds {
    lo: u64,
    hi: u64,
}

impl PhaseBounds {
    const UNKNOWN: Self = Self { lo: 0, hi: MICROS_PER_SEC };

    /// The bounds of the next header, given that its timestamp gained `increment_secs` over
    /// `step_micros` of real time.
    fn advance(self, step_micros: u64, increment_secs: u64) -> Self {
        // increment = floor((phase + step) / 1s), so
        // phase ∈ [increment·1s - step, (increment + 1)·1s - step).
        let gained = increment_secs * MICROS_PER_SEC;
        let floor = gained.saturating_sub(step_micros);
        let ceil = (gained + MICROS_PER_SEC).saturating_sub(step_micros);
        let mut lo = self.lo.max(floor);
        let mut hi = self.hi.min(ceil);
        if lo >= hi {
            debug!(
                step_micros,
                increment_secs, "execution block phase contradicted, restarting from the increment"
            );
            lo = floor;
            hi = ceil.min(MICROS_PER_SEC);
        }
        let next = Self {
            lo: (lo + step_micros - gained).min(MICROS_PER_SEC),
            hi: (hi + step_micros)
                .saturating_sub(gained)
                .min(MICROS_PER_SEC),
        };
        if next.lo >= next.hi {
            debug!(step_micros, increment_secs, "execution block phase lost");
            return Self::UNKNOWN;
        }
        next
    }

    /// The whole seconds a timestamp most likely gains over `step_micros` of real time.
    fn likely_increment(self, step_micros: u64) -> u64 {
        // phase + step ∈ [start, end)
        let (start, end) = (self.lo + step_micros, self.hi + step_micros);
        let lower = start / MICROS_PER_SEC;
        let upper = (end - 1) / MICROS_PER_SEC;
        // Straddling a second: pick the side holding more of the range.
        let boundary = upper * MICROS_PER_SEC;
        if lower == upper || boundary - start >= end - boundary {
            lower
        } else {
            upper
        }
    }
}

/// A confirmed header in the window, with the phase bounds known once it was observed.
#[derive(Debug, Clone, Copy)]
struct Sample {
    number: u64,
    timestamp: u64,
    phase: PhaseBounds,
}

/// Projects the block a quote will execute in: the next block for a confirmed header, the same
/// block for a partial one.
///
/// Timestamps are whole seconds but block times are not, and some states compare the execution
/// timestamp for equality (Aerodrome Slipstream). The projector measures the rate over the last
/// [`WINDOW`] headers and tracks the phase ([`PhaseBounds`]). On recorded headers it is right for
/// every Base and Polygon block, 97% of Elysium's, 93% of Robinhood's and 78% of Arbitrum's,
/// whose block intervals vary. Until it has seen two headers, it projects one configured block
/// time ahead.
pub struct ExecutionBlockProjector {
    /// The last [`WINDOW`] confirmed headers, oldest first.
    samples: VecDeque<Sample>,
    /// Rate used until the window spans a block.
    configured_block_micros: u64,
}

impl ExecutionBlockProjector {
    /// A projector for `chain` that has seen no header.
    ///
    /// # Panics
    ///
    /// Panics if `chain` is a custom chain with no registered config.
    pub fn new(chain: Chain) -> Self {
        Self {
            samples: VecDeque::with_capacity(WINDOW),
            configured_block_micros: u64::try_from(
                chain
                    .block_timing()
                    .expected_interval()
                    .as_micros(),
            )
            .expect("a block interval fits in u64 microseconds"),
        }
    }

    /// Records `header` and returns the block a quote produced from it will execute in.
    pub fn project(&mut self, header: &BlockHeader) -> BlockContext {
        match (header.partial_block_index, header.revert) {
            // A partial header describes the open block itself. Its block is recorded once the
            // confirmed header arrives.
            (Some(_), false) => BlockContext::new(header.number, header.timestamp),
            // A revert that drops only partials names the sealed block before the open one,
            // which the window already holds.
            (Some(_), true) => self.next_block(header.number, header.timestamp),
            (None, _) => {
                self.observe(header.number, header.timestamp);
                self.next_block(header.number, header.timestamp)
            }
        }
    }

    /// The block after the newest sample, which is block `number` at `timestamp`.
    fn next_block(&self, number: u64, timestamp: u64) -> BlockContext {
        let phase = self
            .samples
            .back()
            .map_or(PhaseBounds::UNKNOWN, |sample| sample.phase);
        let increment_secs = phase.likely_increment(self.step_micros(1));
        BlockContext::new(number + 1, timestamp + increment_secs)
    }

    fn observe(&mut self, number: u64, timestamp: u64) {
        // A header at or below the newest sample replaces the samples from its height on (a
        // reorg, a repeat, or an extractor behind the others): the newest sample left keeps the
        // phase bounds it had.
        let kept = self
            .samples
            .partition_point(|sample| sample.number < number);
        self.samples.truncate(kept);
        let phase = match self.samples.back() {
            Some(last) => last.phase.advance(
                self.step_micros(number - last.number),
                timestamp.saturating_sub(last.timestamp),
            ),
            None => PhaseBounds::UNKNOWN,
        };
        if self.samples.len() == WINDOW {
            self.samples.pop_front();
        }
        self.samples
            .push_back(Sample { number, timestamp, phase });
    }

    /// Microseconds of real time `blocks` blocks take, at the rate measured across the window.
    fn step_micros(&self, blocks: u64) -> u64 {
        match self.measured_rate() {
            Some((elapsed_secs, span)) => elapsed_secs * MICROS_PER_SEC * blocks / span,
            None => self.configured_block_micros * blocks,
        }
    }

    /// Seconds elapsed and blocks spanned across the window, if it spans any.
    fn measured_rate(&self) -> Option<(u64, NonZeroU64)> {
        let (oldest, newest) = (self.samples.front()?, self.samples.back()?);
        let span = NonZeroU64::new(newest.number - oldest.number)?;
        let elapsed_secs = newest
            .timestamp
            .checked_sub(oldest.timestamp)?;
        Some((elapsed_secs, span))
    }
}

#[cfg(test)]
mod tests {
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

    /// Replays headers with the given timestamp increments; returns (matched, scored) projections
    /// once the window is full.
    fn replay(chain: Chain, increments: &[u64]) -> (usize, usize) {
        let mut projector = ExecutionBlockProjector::new(chain);
        let (mut number, mut timestamp) = (5_000_000, 1_000_000);
        let mut projected = projector.project(&header_at(number, timestamp));
        let (mut matched, mut scored) = (0, 0);
        for (index, increment) in increments.iter().enumerate() {
            number += 1;
            timestamp += increment;
            if index > WINDOW {
                scored += 1;
                matched += usize::from(projected == BlockContext::new(number, timestamp));
            }
            projected = projector.project(&header_at(number, timestamp));
        }
        (matched, scored)
    }

    /// Timestamp of block `number` on a chain producing a block every 200 ms, the first
    /// `offset_ms` into second 1_000_000.
    fn base_cadence_timestamp(number: u64, offset_ms: u64) -> u64 {
        1_000_000 + (200 * number + offset_ms) / 1_000
    }

    /// Feeds the confirmed headers `numbers` of a 200 ms chain in order and asserts that every
    /// projection after the first 300 headers is the block that follows the header.
    fn assert_base_cadence_projected(numbers: &[u64], offset_ms: u64) {
        let mut projector = ExecutionBlockProjector::new(Chain::Base);
        for (index, &number) in numbers.iter().enumerate() {
            let projected =
                projector.project(&header_at(number, base_cadence_timestamp(number, offset_ms)));
            if index >= 300 {
                let next =
                    BlockContext::new(number + 1, base_cadence_timestamp(number + 1, offset_ms));
                assert_eq!(projected, next, "after header {number} (index {index})");
            }
        }
    }

    #[rstest]
    // 200 ms from an unknown phase stays in the second for 4 of 5 phases.
    #[case::sub_second_chain(Chain::Base, 1_000)]
    #[case::twelve_second_chain(Chain::Ethereum, 1_012)]
    fn a_first_header_projects_one_configured_block_time_ahead(
        #[case] chain: Chain,
        #[case] expected_timestamp: u64,
    ) {
        let mut projector = ExecutionBlockProjector::new(chain);

        let projected = projector.project(&header_at(100, 1_000));

        assert_eq!(projected, BlockContext::new(101, expected_timestamp));
    }

    #[test]
    fn a_partial_header_targets_the_block_that_is_still_open() {
        let mut projector = ExecutionBlockProjector::new(Chain::Ethereum);

        let projected = projector.project(&partial_at(100, 1_000, 3));

        assert_eq!(projected, BlockContext::new(100, 1_000));
    }

    #[rstest]
    #[case::twelve_second_blocks(Chain::Arbitrum, [12; 4 * WINDOW].to_vec())]
    #[case::four_blocks_per_second(Chain::Arbitrum, increments(&"1000".repeat(WINDOW)))]
    fn a_regular_cadence_is_projected_exactly(#[case] chain: Chain, #[case] increments: Vec<u64>) {
        // 512 increments, scored from the 130th on.
        assert_eq!(replay(chain, &increments), (383, 383));
    }

    /// The scores recorded headers replay at. Base and Polygon are exact; the observed block's
    /// second is right for 697 (Base), 0 (Polygon), 783 (Elysium), 780 (Robinhood) and 604
    /// (Arbitrum, 527849000) of the 871 scored blocks.
    #[rstest]
    #[case::base_200ms(Chain::Base, recorded!("base_62719000"), (871, 871))]
    #[case::polygon_1500ms(Chain::Polygon, recorded!("polygon_98336736"), (871, 871))]
    #[case::elysium_100ms(Chain::Elysium, recorded!("elysium_15396963"), (846, 871))]
    #[case::robinhood_100ms(Chain::Robinhood, recorded!("robinhood_128161943"), (809, 871))]
    #[case::arbitrum_regular(Chain::Arbitrum, recorded!("arbitrum_501622803"), (375, 383))]
    #[case::arbitrum_irregular(Chain::Arbitrum, recorded!("arbitrum_527849000"), (678, 871))]
    fn recorded_headers_are_projected(
        #[case] chain: Chain,
        #[case] recorded: &str,
        #[case] expected: (usize, usize),
    ) {
        assert_eq!(replay(chain, &increments(recorded)), expected);
    }

    #[rstest]
    fn a_reorg_leaves_the_projection_on_the_chain_that_survived(
        #[values(1, 2, 3, 4)] depth: u64,
        #[values(0, 100, 300, 500, 700, 900)] offset_ms: u64,
    ) {
        // The chain reverts to block 400 - depth and re-mines on the same cadence.
        let numbers: Vec<u64> = (0..=400)
            .chain(400 - depth..=420)
            .collect();

        assert_base_cadence_projected(&numbers, offset_ms);
    }

    #[rstest]
    fn a_repeated_header_leaves_the_projection_alone(
        #[values(0, 100, 300, 500, 700, 900)] offset_ms: u64,
    ) {
        let numbers: Vec<u64> = (0..=400).chain(400..=420).collect();

        assert_base_cadence_projected(&numbers, offset_ms);
    }

    #[rstest]
    fn an_older_header_projects_from_its_own_block(
        #[values(0, 100, 300, 500, 700, 900)] offset_ms: u64,
    ) {
        // An extractor behind the others delivers block 399 after block 400.
        let numbers: Vec<u64> = (0..=400)
            .chain(399..=399)
            .chain(401..=420)
            .collect();

        assert_base_cadence_projected(&numbers, offset_ms);
    }

    #[rstest]
    fn partial_headers_leave_the_measurement_alone(
        #[values(0, 100, 300, 500, 700, 900)] offset_ms: u64,
    ) {
        let mut projector = ExecutionBlockProjector::new(Chain::Base);
        for number in 0..400 {
            let next = BlockContext::new(number + 1, base_cadence_timestamp(number + 1, offset_ms));
            let projected =
                projector.project(&header_at(number, base_cadence_timestamp(number, offset_ms)));
            if number >= 300 {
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
        #[values(0, 100, 300, 500, 700, 900)] offset_ms: u64,
    ) {
        let mut projector = ExecutionBlockProjector::new(Chain::Base);
        for number in 0..=400 {
            projector.project(&header_at(number, base_cadence_timestamp(number, offset_ms)));
        }

        // The second partial of block 401 is dropped; the header names sealed block 400.
        let revert = BlockHeader {
            revert: true,
            ..partial_at(400, base_cadence_timestamp(400, offset_ms), 1)
        };

        assert_eq!(
            projector.project(&revert),
            BlockContext::new(401, base_cadence_timestamp(401, offset_ms))
        );
    }

    #[test]
    fn a_chain_that_changes_its_block_time_is_followed() {
        let mut projector = ExecutionBlockProjector::new(Chain::Ethereum);
        for block in 0..WINDOW as u64 {
            projector.project(&header_at(100 + block, 1_000 + 12 * block));
        }

        let (mut number, mut timestamp) = (100 + WINDOW as u64, 1_000 + 12 * WINDOW as u64);
        let mut projected = BlockContext::default();
        for _ in 0..WINDOW {
            timestamp += 1;
            projected = projector.project(&header_at(number, timestamp));
            number += 1;
        }

        assert_eq!(projected.timestamp(), timestamp + 1);
    }
}
