use std::time::Duration;

use chrono::NaiveDateTime;

// hacky workaround to estimate current state
#[derive(Default, Clone, Copy)]
pub struct ChainState {
    start: NaiveDateTime,
    block_number_at_start: u64,
    block_interval: Duration,
}

impl ChainState {
    pub fn new(start: NaiveDateTime, block_number_at_start: u64, block_interval: Duration) -> Self {
        Self { start, block_number_at_start, block_interval }
    }

    pub async fn current_block(&self) -> u64 {
        self.block_at(chrono::Local::now().naive_utc())
    }

    fn block_at(&self, now: NaiveDateTime) -> u64 {
        // A clock that stepped back behind `start` has no elapsed time, so no blocks have passed.
        let blocks_passed = now
            .signed_duration_since(self.start)
            .to_std()
            .map_or(0, |elapsed| {
                u64::try_from(elapsed.as_nanos() / self.block_interval.as_nanos())
                    .unwrap_or(u64::MAX)
            });
        self.block_number_at_start
            .saturating_add(blocks_passed)
    }
}

#[cfg(test)]
mod tests {
    use chrono::{NaiveDate, TimeDelta};

    use super::*;

    #[test]
    fn counts_sub_second_blocks() {
        let start = NaiveDate::from_ymd_opt(2026, 1, 1)
            .unwrap()
            .and_hms_opt(0, 0, 0)
            .unwrap();
        let state = ChainState::new(start, 1_000, Duration::from_millis(200));

        assert_eq!(state.block_at(start + TimeDelta::seconds(10)), 1_050);
    }
}
