//! What a poll looks at before it asks the doors anything, on a chain whose makers store their
//! words (Base, Arbitrum, Robinhood).
//!
//! A whole read of the doors is dear: each size of each side is a quote. What it is read from
//! seldom moves between two polls, so a poll first looks at that alone, in the read's first
//! request: each listing's whole `doorView`, the front's implementation, the word its own stop is
//! in, the stops of each door's pool and of the router its lenders sit at, and, every
//! [`LENDERS_EVERY`], what each of those lenders can lend and give back of a pledge ([`Look`]).
//! Where none of it moved since the last whole read ([`Whole`]), the poll hands that read out
//! again. Where any did, it goes on to a whole read at once.
//!
//! What no look sees waits for the next whole read, [`WHOLE_EVERY`] after the last at the most: a
//! new listing, a limit or the price source of a listing, any other change to a pool's tokens,
//! settings or lenders, a price or rate that the pool or a lender reads, a stock's halt, and cash
//! that comes back to a lender past what the last read's book was cut at. Until then the book can
//! show a size that the door refuses or the pool can't pay. A print waits for [`WHOLE_SOONER`].
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::Duration,
};

use alloy::{
    primitives::{Address, B256, U256},
    providers::bindings::IMulticall3::{Call3, Result as Call3Result},
    sol,
    sol_types::SolCall,
};
use tokio::time::Instant;

use crate::pamm::protocols::efficient_prop::{
    finder::store_slot,
    reader::{
        call, exact_words, extSloadsCall, DoorRead, DoorsRead, FrontClock, Listing,
        CALLS_PER_MULTICALL, IMPLEMENTATION_SLOT,
    },
    telemetry::PollOutcome,
};

/// How long a whole read is handed out again at the most while no look finds it moved.
pub(super) const WHOLE_EVERY: Duration = Duration::from_millis(500);

/// The same where a listing served reads a price print, whose posts no look sees, and where the
/// node left out an answer of the read.
const WHOLE_SOONER: Duration = Duration::from_millis(250);

/// How long the lenders' answers stand before a look asks them again: they take an `eth_call` of
/// their own, and matter only where a lender is nearly empty.
pub(super) const LENDERS_EVERY: Duration = Duration::from_millis(250);

/// The front's settings word in its store, past its namespace (`g0`): bit 160 stops every fill.
pub(super) const SETTINGS_INDEX: u8 = 4;

/// The flag that has a lender answer how much it can lend and how much of a pledge it can give back
/// (`ATOMIC_NEED_CAPS`).
const NEED_CAPS: u32 = 1 << 3;

/// The words of a lender's `venueSnapshot`, and the places of those two among them.
pub(super) const SNAPSHOT_WORDS: usize = 18;
pub(super) const LENDABLE_WORD: usize = 5;
pub(super) const RELEASABLE_WORD: usize = 6;

/// The gas given to the read of one lender, over six times what an Aave V3 one's takes. The lenders
/// are read in `eth_call`s of their own at so much each, 48 of them in one, which stays under the
/// 50 million gas a node grants by default, and a pool's 64 in two. Those of a call that takes
/// more, or that the node refuses, have no answer.
pub(super) const LENDER_READ_GAS: u64 = 1_000_000;

sol! {
    /// A pool's two stops: of everything, and of what takes a risk.
    function paused() external view returns (bool);
    function isRiskPaused() external view returns (bool);
    /// The router a pool's lenders sit at.
    function router() external view returns (address);
    /// The router's own stop: no pool of it takes a new loan. Loans are paid back all the same, and
    /// no quote shows it.
    function globalPaused() external view returns (bool);
    /// One lender of a pool, as [`SNAPSHOT_WORDS`] words.
    function venueSnapshot(address pool, uint8 id, uint32 flags) external view;
}

/// What a look asks for one door beside its listing's view.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(super) struct DoorWatch {
    /// Whether the listing reads a print.
    pub prints: bool,
    /// The router its pool's lenders sit at, on a listing with a credit mode.
    pub router: Option<Address>,
    /// Each lender a swap of its pair may draw on by its id, with the most of its loan's token and
    /// the most of its pledge's that the door's samples pay past what the pool holds of them.
    pub lenders: Vec<(u8, [U256; 2])>,
}

/// What a look asks for every door of the last whole read.
#[derive(Debug, Clone, Default)]
pub(super) struct Watch {
    pools: BTreeSet<Address>,
    routers: BTreeSet<Address>,
    /// By router, pool and id.
    lenders: BTreeMap<(Address, Address, u8), [U256; 2]>,
}

impl Watch {
    pub(super) fn of(doors: &[DoorRead]) -> Self {
        let mut watch = Self::default();
        for DoorRead { pool, watch: door, .. } in doors {
            watch.pools.insert(*pool);
            let Some(router) = door.router else {
                continue;
            };
            watch.routers.insert(router);
            for &(id, most) in &door.lenders {
                let all = watch
                    .lenders
                    .entry((router, *pool, id))
                    .or_default();
                *all = [all[0].max(most[0]), all[1].max(most[1])];
            }
        }
        watch
    }

    /// The reads of the stops: the front's settings word, two of each pool, one of each router.
    /// Beside the first the front's implementation, by the front's own word for it: a whole read
    /// asks the node itself.
    pub(super) fn stops(&self, front: Address) -> Vec<Call3> {
        let slots = vec![B256::from(store_slot(SETTINGS_INDEX)), IMPLEMENTATION_SLOT];
        let mut calls = vec![call(front, extSloadsCall { slots }.abi_encode())];
        for &pool in &self.pools {
            calls.push(call(pool, pausedCall {}.abi_encode()));
            calls.push(call(pool, isRiskPausedCall {}.abi_encode()));
        }
        calls.extend(
            self.routers
                .iter()
                .map(|&router| call(router, globalPausedCall {}.abi_encode())),
        );
        calls
    }

    /// The reads of the lenders, and the gas an `eth_call` of them is given.
    pub(super) fn lenders(&self) -> (Vec<Call3>, u64) {
        let calls: Vec<_> = self
            .lenders
            .keys()
            .map(|&(router, pool, id)| {
                call(router, venueSnapshotCall { pool, id, flags: NEED_CAPS }.abi_encode())
            })
            .collect();
        let gas = LENDER_READ_GAS * (calls.len().min(CALLS_PER_MULTICALL) as u64 + 1);
        (calls, gas)
    }

    /// Whether a look for `self` asks the very calls that one for `other` does.
    fn asks_as(&self, other: &Self) -> bool {
        self.pools == other.pools &&
            self.routers == other.routers &&
            self.lenders
                .keys()
                .eq(other.lenders.keys())
    }
}

/// What a poll's first request answered of all that a whole read is read from.
#[derive(Debug)]
pub(super) struct Look {
    /// Those of tokens the feed was given.
    pub listings: Vec<Listing>,
    /// The answers to [`Watch::stops`].
    pub stops: Vec<Call3Result>,
    pub lenders: Lenders,
}

/// The answers to [`Watch::lenders`], and when the poll that asked them began.
#[derive(Debug, Clone)]
pub(super) struct Lenders {
    pub asked: Instant,
    pub answers: Vec<Call3Result>,
}

impl Look {
    /// Whether `then`, a look that asked for `watch` too, found nothing else. A lender counts by
    /// what the doors' samples need of it alone, so that no loan or deposit of another's sets off
    /// a read where there is enough. One that either look has no answer of counts as the same: it
    /// says nothing of the stops, and the next whole read is near.
    fn same(&self, then: &Self, watch: &Watch) -> bool {
        let stop = |answer: &Call3Result| (answer.success, answer.returnData.clone());
        let enough = |answer: &Call3Result, need: &[U256; 2]| {
            exact_words::<SNAPSHOT_WORDS>(answer).map(|words| {
                [words[LENDABLE_WORD].min(need[0]), words[RELEASABLE_WORD].min(need[1])]
            })
        };
        self.listings == then.listings &&
            self.stops
                .iter()
                .map(stop)
                .eq(then.stops.iter().map(stop)) &&
            self.lenders
                .answers
                .iter()
                .zip(&then.lenders.answers)
                .zip(watch.lenders.values())
                .all(|((now, then), need)| {
                    enough(now, need)
                        .zip(enough(then, need))
                        .is_none_or(|(now, then)| now == then)
                })
    }
}

/// A whole read, and the look of the poll that made it.
#[derive(Debug)]
pub(super) struct Whole {
    /// When the last poll began that asked for new listings too.
    pub since: Instant,
    /// Whether it's due again [`WHOLE_SOONER`].
    pub sooner: bool,
    pub look: Look,
    pub read: DoorsRead,
}

impl Whole {
    /// This read again, where a poll's `look` at `clock` found nothing moved since, or was answered
    /// by a backend that is still behind it. The front's clock ran `lead_ms` ahead at that poll.
    pub(super) fn again(
        &mut self,
        look: &Look,
        watch: &Watch,
        clock: &FrontClock,
        lead_ms: u64,
    ) -> Option<DoorsRead> {
        let read = &mut self.read;
        if clock.number >= read.block_number {
            if !look.same(&self.look, watch) {
                return None;
            }
            self.look.lenders.asked = look.lenders.asked;
        }
        read.block_number = read.block_number.max(clock.number);
        read.timestamp = read.timestamp.max(clock.timestamp);
        read.lead_ms = read.lead_ms.max(lead_ms);
        read.outcome = PollOutcome::Reused;
        Some(read.clone())
    }
}

/// The last whole read, from poll to poll, with what a look asks for it. A reader's clones share
/// it.
#[derive(Debug, Clone, Default)]
pub(super) struct LastWhole(Arc<Mutex<(Watch, Option<Whole>)>>);

impl LastWhole {
    /// What a poll's look asks, and the last whole read where no other is due: one is after
    /// `every`. The read is taken out, so that a poll that fails, or is cut, leaves none to hand
    /// out again.
    pub(super) fn take(&self, every: Duration) -> (Watch, Option<Whole>) {
        let mut last = self.lock();
        let whole = last.1.take().filter(|whole| {
            let every = if whole.sooner { every.min(WHOLE_SOONER) } else { every };
            whole.since.elapsed() < every
        });
        (last.0.clone(), whole)
    }

    /// Puts back the read that [`Self::take`] took.
    pub(super) fn put_back(&self, whole: Whole) {
        self.lock().1 = Some(whole);
    }

    /// Drops the read kept, which the feed refused: no later poll hands it out.
    pub(super) fn forget(&self) {
        self.lock().1 = None;
    }

    /// Takes the whole read of a poll whose look asked for `watch`. It's kept for the next poll
    /// only where that look asked all that one for it does: the first read of a lender or a pool
    /// has nothing yet that a look can be held against.
    pub(super) fn keep(&self, watch: &Watch, mut whole: Whole) {
        let doors = &whole.read.doors;
        let next = Watch::of(doors);
        whole.sooner |= doors
            .iter()
            .any(|door| door.watch.prints);
        let whole = next.asks_as(watch).then_some(whole);
        *self.lock() = (next, whole);
    }

    /// Whether the read kept, if any, is due again sooner.
    #[cfg(test)]
    pub(super) fn sooner(&self) -> Option<bool> {
        self.lock()
            .1
            .as_ref()
            .map(|whole| whole.sooner)
    }

    fn lock(&self) -> MutexGuard<'_, (Watch, Option<Whole>)> {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }
}

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::*;

    /// A whole read is due once the last poll that asked for new listings too is as old as the
    /// caller says, or 250 ms where a listing served reads a print or the node left out an answer.
    #[rstest]
    #[case::at_rest(false, 500, 500)]
    #[case::sooner(true, 500, 250)]
    #[case::sooner_and_a_shorter_time(true, 100, 100)]
    #[tokio::test(start_paused = true)]
    async fn a_quiet_listing_is_read_whole_every_500_ms(
        #[case] sooner: bool,
        #[case] every_ms: u64,
        #[case] due_ms: u64,
    ) {
        let read = DoorsRead {
            block_number: 1,
            timestamp: 1,
            until_ms: 0,
            lead_ms: 0,
            doors: Vec::new(),
            block_lives: false,
            outcome: PollOutcome::Sampled,
            head_ms: None,
        };
        let look = Look {
            listings: Vec::new(),
            stops: Vec::new(),
            lenders: Lenders { asked: Instant::now(), answers: Vec::new() },
        };
        let last = LastWhole::default();
        last.put_back(Whole { since: Instant::now(), sooner, look, read });
        let every = Duration::from_millis(every_ms);

        tokio::time::advance(Duration::from_millis(due_ms - 1)).await;
        let kept = last.take(every).1;
        assert!(kept.is_some());
        kept.into_iter()
            .for_each(|whole| last.put_back(whole));
        tokio::time::advance(Duration::from_millis(1)).await;

        assert!(last.take(every).1.is_none());
    }
}
