//! The checks a pAMM feed that reads a chain over JSON-RPC runs on every read before it
//! publishes: the read is recent, and not older than one it already published.

use std::{
    sync::atomic::{AtomicU32, AtomicU64, Ordering},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use tracing::warn;

use crate::snapshot_feed::errors::FeedError;

/// The guard refuses this many reads in a row for an older block less one, and takes the block of
/// the next as its new highest. A node that served one inflated block number would otherwise refuse
/// every later read, and a retrying feed would never recover.
const MAX_ORDER_REFUSALS: u32 = 10;

/// Refuses reads that are too old to publish, for one feed. `Debug` shows only its tuning.
#[derive(derive_more::Debug)]
pub struct ReadGuard {
    /// The venue named in errors and logs.
    venue: &'static str,
    max_read_lag: Duration,
    /// The highest block a read has passed with, so a node behind a load balancer that answers
    /// from an older block cannot replace newer books with older ones.
    #[debug(skip)]
    highest_block: AtomicU64,
    /// Reads refused in a row for a block below [`Self::highest_block`].
    #[debug(skip)]
    order_refusals: AtomicU32,
}

impl ReadGuard {
    pub fn new(venue: &'static str, max_read_lag: Duration) -> Self {
        Self {
            venue,
            max_read_lag,
            highest_block: AtomicU64::new(0),
            order_refusals: AtomicU32::new(0),
        }
    }

    /// Fails, as a retryable poll, when the read's block is more than the maximum read lag behind
    /// `now` or older than a block an earlier read passed with, unless it is the
    /// [`MAX_ORDER_REFUSALS`]th such read in a row, whose block passes and becomes the highest. A
    /// block ahead of `now` passes: a slow local clock does not make the data old.
    pub fn check(
        &self,
        block_number: u64,
        block_timestamp: u64,
        now: SystemTime,
    ) -> Result<(), FeedError> {
        self.check_lag(block_number, block_timestamp, now)?;
        self.check_block_order(block_number)
    }

    fn check_lag(
        &self,
        block_number: u64,
        block_timestamp: u64,
        now: SystemTime,
    ) -> Result<(), FeedError> {
        let Some(block_time) = UNIX_EPOCH.checked_add(Duration::from_secs(block_timestamp)) else {
            return Err(FeedError::Parsing(format!(
                "{} read block {block_number} has timestamp {block_timestamp}, past what the \
                 clock can hold",
                self.venue
            )));
        };
        let Ok(lag) = now.duration_since(block_time) else {
            return Ok(());
        };
        if lag > self.max_read_lag {
            return Err(FeedError::Connection(format!(
                "{} read block {block_number} is {:.1}s behind the local clock, more than the \
                 {:?} allowed",
                self.venue,
                lag.as_secs_f64(),
                self.max_read_lag
            )));
        }
        Ok(())
    }

    /// [`Self::check`]'s order alone, for a feed that checks its reads' lag itself.
    pub(crate) fn check_block_order(&self, block_number: u64) -> Result<(), FeedError> {
        let highest = self
            .highest_block
            .fetch_max(block_number, Ordering::SeqCst);
        if block_number >= highest {
            self.order_refusals
                .store(0, Ordering::SeqCst);
            return Ok(());
        }
        let refusals = self
            .order_refusals
            .fetch_add(1, Ordering::SeqCst) +
            1;
        if refusals < MAX_ORDER_REFUSALS {
            return Err(FeedError::Connection(format!(
                "{} read block {block_number}, older than block {highest} already read",
                self.venue
            )));
        }
        warn!(
            venue = self.venue,
            block_number,
            highest,
            "reads stayed below the highest block read; taking the read block"
        );
        self.highest_block
            .store(block_number, Ordering::SeqCst);
        self.order_refusals
            .store(0, Ordering::SeqCst);
        Ok(())
    }
}

#[cfg(test)]
impl ReadGuard {
    /// The highest block a read has passed with.
    pub(crate) fn highest_block(&self) -> u64 {
        self.highest_block
            .load(Ordering::SeqCst)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn guard() -> ReadGuard {
        ReadGuard::new("Venue", Duration::from_secs(2))
    }

    fn at(timestamp: u64) -> SystemTime {
        UNIX_EPOCH + Duration::from_secs(timestamp)
    }

    #[test]
    fn a_read_behind_the_clock_is_refused() {
        let error = guard()
            .check(10, 1_000, at(1_003))
            .unwrap_err();

        assert!(matches!(error, FeedError::Connection(_)), "{error}");
        assert!(
            error
                .to_string()
                .contains("Venue read block 10"),
            "{error}"
        );
    }

    #[test]
    fn a_read_within_the_lag_or_ahead_of_the_clock_passes() {
        let guard = guard();

        guard
            .check(10, 1_000, at(1_002))
            .unwrap();
        guard
            .check(11, 1_030, at(1_002))
            .unwrap();
    }

    #[test]
    fn a_timestamp_past_the_clock_fails_to_parse() {
        let error = guard()
            .check(7, u64::MAX, SystemTime::now())
            .unwrap_err();

        assert!(matches!(error, FeedError::Parsing(_)), "{error}");
    }

    #[test]
    fn a_read_of_an_older_block_fails_and_the_same_block_passes() {
        let guard = guard();

        guard
            .check(10, 1_000, at(1_000))
            .unwrap();
        guard
            .check(10, 1_000, at(1_000))
            .unwrap();
        let error = guard
            .check(9, 1_000, at(1_000))
            .unwrap_err();

        assert!(matches!(error, FeedError::Connection(_)), "{error}");
    }

    /// The [`MAX_ORDER_REFUSALS`]th older read in a row passes and its block becomes the highest,
    /// so one inflated block number does not refuse every later read.
    #[test]
    fn repeated_older_reads_reset_the_highest_block() {
        let guard = guard();
        guard
            .check(1_000, 1_000, at(1_000))
            .unwrap();

        for _ in 1..MAX_ORDER_REFUSALS {
            assert!(guard
                .check(10, 1_000, at(1_000))
                .is_err());
        }
        guard
            .check(10, 1_000, at(1_000))
            .unwrap();

        guard
            .check(10, 1_000, at(1_000))
            .unwrap();
        assert!(guard
            .check(9, 1_000, at(1_000))
            .is_err());
    }

    /// A read in order clears the count, so refusals must come in a row.
    #[test]
    fn a_read_in_order_clears_the_refusals() {
        let guard = guard();
        guard
            .check(1_000, 1_000, at(1_000))
            .unwrap();

        for _ in 0..2 {
            for _ in 1..MAX_ORDER_REFUSALS {
                assert!(guard
                    .check(10, 1_000, at(1_000))
                    .is_err());
            }
            guard
                .check(1_000, 1_000, at(1_000))
                .unwrap();
        }

        assert!(guard
            .check(999, 1_000, at(1_000))
            .is_err());
    }
}
