//! Projects the block a quote will execute in from the stream's headers.

use std::{collections::VecDeque, num::NonZeroU64};

use tycho_client::feed::BlockHeader;
use tycho_common::{models::Chain, simulation::protocol_sim::BlockContext};

/// Confirmed headers kept to measure the block time. Whole-second timestamps bound the measured
/// rate's error per block by `1 / WINDOW` seconds, whatever the block frequency.
const WINDOW: usize = 128;

/// Microseconds per second, the unit of phases and steps.
const MICROS: u64 = 1_000_000;

/// Range `[lo, hi)` of the newest header's sub-second offset in microseconds (real time minus its
/// whole-second timestamp), narrowed by every observed increment.
#[derive(Debug, Clone, Copy)]
struct PhaseBounds {
    lo: u64,
    hi: u64,
}

impl PhaseBounds {
    const UNKNOWN: Self = Self { lo: 0, hi: MICROS };

    /// Narrows the bounds by `increment`, the seconds gained over `step` microseconds of real
    /// time, and moves them onto the new header.
    fn advance(&mut self, step: u64, increment: u64) {
        // increment = floor((phase + step) / MICROS), so
        // phase ∈ [increment·MICROS - step, (increment + 1)·MICROS - step).
        let gained = increment * MICROS;
        let floor = gained.saturating_sub(step);
        let ceil = (gained + MICROS).saturating_sub(step);
        let mut lo = self.lo.max(floor);
        let mut hi = self.hi.min(ceil);
        if lo >= hi {
            // Contradiction (rate change or reorg): trust the latest increment.
            lo = floor;
            hi = ceil.min(MICROS);
        }
        self.lo = (lo + step - gained).min(MICROS);
        self.hi = (hi + step)
            .saturating_sub(gained)
            .min(MICROS);
        if self.lo >= self.hi {
            *self = Self::UNKNOWN;
        }
    }

    /// The whole seconds a timestamp most likely gains over `step` microseconds of real time.
    fn likely_increment(&self, step: u64) -> u64 {
        // phase + step ∈ [start, end)
        let (start, end) = (self.lo + step, self.hi + step);
        let lower = start / MICROS;
        let upper = (end - 1) / MICROS;
        // Straddling a second: pick the side holding more of the range.
        let boundary = upper * MICROS;
        if lower == upper || boundary - start >= end - boundary {
            lower
        } else {
            upper
        }
    }
}

/// Projects the block a quote will execute in: the next block for a confirmed header, the same
/// block for a partial one.
///
/// Timestamps are whole seconds but block times are not, and some states compare the execution
/// timestamp for equality (Aerodrome Slipstream). The projector measures the rate over the last
/// [`WINDOW`] headers and tracks the phase ([`PhaseBounds`]). On recorded headers it is right for
/// every Base and Polygon block, and for 78% of Arbitrum's, whose block intervals vary. The chain's
/// configured block time stands in until two headers have been seen.
pub struct ExecutionBlockProjector {
    /// `(number, timestamp)` of the last [`WINDOW`] confirmed headers, oldest first.
    samples: VecDeque<(u64, u64)>,
    /// Fallback rate until the window can measure one.
    configured_block_time_secs: u64,
    phase: PhaseBounds,
}

impl ExecutionBlockProjector {
    /// # Panics
    ///
    /// Panics if `chain` is a custom chain with no registered config.
    pub fn new(chain: Chain) -> Self {
        Self {
            samples: VecDeque::with_capacity(WINDOW),
            configured_block_time_secs: chain.block_time_secs(),
            phase: PhaseBounds::UNKNOWN,
        }
    }

    /// Records `header` and returns the block a quote produced from it will execute in.
    pub fn project(&mut self, header: &BlockHeader) -> BlockContext {
        if header.partial_block_index.is_some() {
            // Measured when its confirmed header arrives.
            return BlockContext::new(header.number, header.timestamp);
        }
        self.observe(header.number, header.timestamp);
        let increment = self
            .phase
            .likely_increment(self.step_micros(1));
        BlockContext::new(header.number + 1, header.timestamp + increment)
    }

    fn observe(&mut self, number: u64, timestamp: u64) {
        // Drop samples a reorg replaced, leaving only blocks below `number`.
        let kept = self
            .samples
            .partition_point(|&(n, _)| n < number);
        self.samples.truncate(kept);
        if let Some(&(last_number, last_timestamp)) = self.samples.back() {
            let step = self.step_micros(number - last_number);
            let increment = timestamp.saturating_sub(last_timestamp);
            self.phase.advance(step, increment);
        }
        if self.samples.len() == WINDOW {
            self.samples.pop_front();
        }
        self.samples
            .push_back((number, timestamp));
    }

    /// Microseconds of real time `blocks` blocks take, at the rate measured across the window.
    fn step_micros(&self, blocks: u64) -> u64 {
        match self.measured_rate() {
            Some((elapsed, span)) => elapsed * MICROS * blocks / span,
            None => self.configured_block_time_secs * MICROS * blocks,
        }
    }

    /// Seconds elapsed and blocks spanned across the window, if it spans any.
    fn measured_rate(&self) -> Option<(u64, NonZeroU64)> {
        let (&(oldest_number, oldest_timestamp), &(newest_number, newest_timestamp)) =
            (self.samples.front()?, self.samples.back()?);
        let span = NonZeroU64::new(newest_number.checked_sub(oldest_number)?)?;
        let elapsed = newest_timestamp.checked_sub(oldest_timestamp)?;
        Some((elapsed, span))
    }
}

#[cfg(test)]
mod tests {
    use tycho_common::Bytes;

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

    fn header_at(number: u64, timestamp: u64, partial: Option<u32>) -> BlockHeader {
        BlockHeader {
            hash: Bytes::from([0u8; 32]),
            number,
            parent_hash: Bytes::from([0u8; 32]),
            revert: false,
            timestamp,
            partial_block_index: partial,
        }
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
        let mut projected = projector.project(&header_at(number, timestamp, None));
        let (mut matched, mut scored) = (0, 0);
        for (index, increment) in increments.iter().enumerate() {
            number += 1;
            timestamp += increment;
            if index > WINDOW {
                scored += 1;
                matched += usize::from(projected == BlockContext::new(number, timestamp));
            }
            projected = projector.project(&header_at(number, timestamp, None));
        }
        (matched, scored)
    }

    #[test]
    fn confirmed_header_targets_the_next_block() {
        let mut projector = ExecutionBlockProjector::new(Chain::Base);

        let projected = projector.project(&header_at(100, 1_000, None));

        assert_eq!(projected.number(), 101);
        assert_eq!(projected.timestamp(), 1_000 + Chain::Base.block_time_secs());
    }

    #[test]
    fn partial_header_targets_the_block_that_is_still_open() {
        let mut projector = ExecutionBlockProjector::new(Chain::Ethereum);

        let projected = projector.project(&header_at(100, 1_000, Some(3)));

        assert_eq!(projected.number(), 100);
        assert_eq!(projected.timestamp(), 1_000);
    }

    #[test]
    fn the_configured_block_time_stands_in_until_the_stream_provides_one() {
        let mut projector = ExecutionBlockProjector::new(Chain::Ethereum);

        let projected = projector.project(&header_at(100, 1_000, None));

        assert_eq!(projected.timestamp(), 1_000 + 12);
    }

    #[test]
    fn whole_second_block_times_are_projected_exactly() {
        // Seeded with Arbitrum's one second, fed twelve-second blocks.
        let (matched, scored) = replay(Chain::Arbitrum, &[12; 4 * WINDOW]);

        assert_eq!(matched, scored);
    }

    #[test]
    fn a_regular_four_blocks_per_second_chain_is_projected_exactly() {
        // Three blocks gain nothing, the fourth gains a second.
        let (matched, scored) = replay(Chain::Arbitrum, &increments(&"1000".repeat(WINDOW)));

        assert_eq!(matched, scored);
    }

    #[test]
    fn a_chain_of_one_and_a_half_seconds_per_block_is_projected_exactly() {
        let (matched, scored) = replay(Chain::Polygon, &increments(&"21".repeat(2 * WINDOW)));

        assert_eq!(matched, scored);
    }

    #[test]
    fn recorded_base_headers_are_projected_exactly() {
        // 200 ms blocks: four of every five keep the previous block's second.
        let (matched, scored) = replay(Chain::Base, &increments(recorded!("base_62719000")));

        assert_eq!((matched, scored), (871, 871));
    }

    #[test]
    fn recorded_polygon_headers_are_projected_exactly() {
        // ~1.5 s blocks: the increment alternates between 1 and 2.
        let (matched, scored) = replay(Chain::Polygon, &increments(recorded!("polygon_98336736")));

        assert_eq!((matched, scored), (871, 871));
    }

    #[test]
    fn recorded_regular_arbitrum_headers_are_projected_almost_always() {
        // Four blocks to the second, with occasional irregularities.
        let (matched, scored) =
            replay(Chain::Arbitrum, &increments(recorded!("arbitrum_501622803")));

        assert!(matched * 100 >= scored * 95, "matched {matched} of {scored} recorded blocks");
    }

    #[test]
    fn recorded_irregular_arbitrum_headers_are_projected_better_than_the_observed_second() {
        // ~0.31 s blocks at irregular intervals. Of the 871 scored blocks, 604 keep the previous
        // block's second, so pricing at the observed timestamp is right for 604 of them.
        let (matched, scored) =
            replay(Chain::Arbitrum, &increments(recorded!("arbitrum_527849000")));

        assert_eq!(scored, 871);
        assert!(matched > 604, "matched {matched} of {scored} recorded blocks");
    }

    #[test]
    fn a_reorg_leaves_the_projection_on_the_chain_that_survived() {
        let mut projector = ExecutionBlockProjector::new(Chain::Ethereum);
        for block in 0..2 * WINDOW as u64 {
            projector.project(&header_at(100 + block, 1_000 + 12 * block, None));
        }

        // Three blocks are re-mined on the same twelve-second cadence.
        let reorged_at = 100 + 2 * WINDOW as u64 - 3;
        let mut projected = BlockContext::default();
        for block in 0..3 {
            let number = reorged_at + block;
            projected = projector.project(&header_at(number, 1_000 + 12 * (number - 100), None));
        }

        assert_eq!(projected.number(), reorged_at + 3);
        assert_eq!(projected.timestamp(), 1_000 + 12 * (reorged_at + 3 - 100));
    }

    #[test]
    fn a_partial_header_leaves_the_measurement_alone() {
        let mut projector = ExecutionBlockProjector::new(Chain::Base);

        let mut projected = BlockContext::default();
        for block in 0..2 * WINDOW as u64 {
            projected = projector.project(&header_at(100 + block, 1_000 + 2 * block, None));
            // Two flashblocks of the block still being built arrive before its confirmed header.
            projector.project(&header_at(101 + block, 1_002 + 2 * block, Some(0)));
            projector.project(&header_at(101 + block, 1_002 + 2 * block, Some(1)));
        }

        let last = 100 + 2 * WINDOW as u64 - 1;
        assert_eq!(projected.timestamp(), 1_000 + 2 * (last - 100) + 2);
    }

    #[test]
    fn a_chain_that_changes_its_block_time_is_followed() {
        let mut projector = ExecutionBlockProjector::new(Chain::Ethereum);
        for block in 0..WINDOW as u64 {
            projector.project(&header_at(100 + block, 1_000 + 12 * block, None));
        }

        let (mut number, mut timestamp) = (100 + WINDOW as u64, 1_000 + 12 * WINDOW as u64);
        let mut projected = BlockContext::default();
        for _ in 0..WINDOW {
            timestamp += 1;
            projected = projector.project(&header_at(number, timestamp, None));
            number += 1;
        }

        assert_eq!(projected.timestamp(), timestamp + 1);
    }
}
