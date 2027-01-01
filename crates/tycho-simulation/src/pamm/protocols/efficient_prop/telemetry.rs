//! Metrics of the listing doors' feed, emitted through the `metrics` facade. A consumer that
//! installs a `metrics` recorder receives them with no further setup; without a recorder every
//! call is a no-op. Label values are the enumerations below, never a listing, a desk, an address
//! or anything read from the node or a state URL. Also how often the feed warns of a fault
//! ([`Warned`]).

use std::{
    collections::BTreeMap,
    sync::{Mutex, MutexGuard, PoisonError},
    time::Duration,
};

use alloy::primitives::Address;
use metrics::{counter, histogram};
use strum::IntoEnumIterator;
use strum_macros::{EnumIter, IntoStaticStr};
use tokio::time::Instant;

use super::overrides::NotTaken;

/// Counter, label `outcome`, one of [`PollOutcome`]. Incremented once per poll, so the sum over
/// `outcome` is the polls made. Every outcome starts at zero.
pub(super) const POLLS: &str = "efficient_prop_polls_total";
/// Counter, no labels. Incremented once per listing and poll, on a chain whose builders land
/// makers' updates, whose door the poll's read holds: the next block's state answer covers the
/// listing and its door was opened, asked at this poll or answered from the last poll that
/// sampled it. Counted when the read ends, so a poll that fails before then counts none. A door
/// read is not yet a book: one that fills nothing publishes none.
pub(super) const LISTINGS_COVERED: &str = "efficient_prop_listings_covered_total";
/// Counter, label `reason`, one of [`NotCovered`]. Incremented once per poll and listing the
/// front's slot map names for an approved desk that the poll's read leaves out, on a chain whose
/// builders land makers' updates. A listing no approved desk has held is not looked for, so not
/// counted. The reasons follow the read's order: what the first request rules out
/// (`desk_not_approved`, `credit_mode`, `tip_cap_under_floor`), a token the feed was not given
/// (`unknown_token`), then the next block's state (`no_entry` is a maker that sent no update for
/// the block; the others up to `other_answer` say an update came and could not be used),
/// then `not_opened`. Each is counted where the read finds it, so a poll that fails later has
/// counted those it found, and a poll that finds no state map for the next block (see
/// `no_state_map` on [`POLLS`]) counts what its first request rules out and no more. Base, Arbitrum
/// and Robinhood read their doors at the head and count none here. Every reason starts at zero.
pub(super) const LISTINGS_NOT_COVERED: &str = "efficient_prop_listings_not_covered_total";
/// Counter, label `reason`, one of [`NotKept`]. Incremented once per poll, on a chain whose
/// builders land makers' updates, that asked its doors and whose read is not kept, so the next
/// poll asks every door again even where it finds nothing changed. `no_block_hash`,
/// `hash_form_set_aside` and `hash_read_failed` are the polls whose doors were asked at a block
/// named by its number, not its hash; `answered_in_part` is a read by hash the node left a word
/// or a block of unanswered; `unanswered` is one of only some of the feed's pools, none of whose
/// doors were read. A reason that keeps rising on an unchanged chain is a feed asking
/// every door on every poll: a node that never names a block by hash, or never answers the block
/// after the next. Every reason starts at zero.
pub(super) const READS_NOT_KEPT: &str = "efficient_prop_reads_not_kept_total";
/// Counter, no labels. Incremented each time the feed sets aside naming a block by its hash, for
/// 32 heads: on the third poll in a row where the node refused that form of a request (JSON-RPC
/// invalid params or method not found) and answered the same read by number, and on each try
/// after those heads that it refuses again. A block the node does not know, or a timeout, sets
/// nothing aside.
pub(super) const HASH_FORM_SET_ASIDE: &str = "efficient_prop_hash_form_set_aside_total";
/// Counter, no labels. Incremented once per poll and side left out of its book because its life
/// ends too soon after the poll for a route to be sent and land. It rises on a healthy feed too, at
/// the end of a last book whose maker's next update is late.
pub(super) const SIDES_ENDING_TOO_SOON: &str = "efficient_prop_sides_ending_too_soon_total";
/// Histogram, no labels. The age of the node's answer at each poll, in seconds: the wall clock at
/// the poll's start less the time of the node's latest block. Recorded as zero where that block's
/// time is ahead of the local clock, so every observation is zero or more and an exported sum
/// only rises: a clock skew that way shows as a run of zeros, not as its size. Under one slot on
/// a node at the chain's head; more after a missed slot or on a node that lags.
pub(super) const ANSWER_AGE: &str = "efficient_prop_answer_age_seconds";

/// How a poll ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq, IntoStaticStr, EnumIter)]
#[strum(serialize_all = "snake_case")]
pub(super) enum PollOutcome {
    /// Every door served was asked its quotes.
    Sampled,
    /// No door was asked: nothing its answers are read from had changed since the last poll that
    /// sampled them, whose samples it published again.
    Reused,
    /// No state URL answered a map for the block after the node's latest: no door was asked, and
    /// the last books that stand were served.
    NoStateMap,
    /// On BNB Chain, the head's header named no milliseconds, or its parent's were less than one
    /// block time, 450 ms, before them: a side's life is timed by that block time, and nothing was
    /// served.
    OffCadence,
    /// On BNB Chain, the front reads the millisecond precompile, which read the head at other
    /// milliseconds than its header names: the next block's clock cannot be told, and nothing
    /// was served.
    ClockUnknown,
    /// On BNB Chain and Ethereum, the wall clock at the poll's end read earlier than the head's
    /// time: it runs behind the chain's, a side's life would be served past its end, and nothing
    /// was served.
    ClockBehind,
    /// On Base, the front's block count is off BaseTime by less than a second, so its clock may
    /// read earlier at a later block than at the read: no sample bounds what its doors quote over
    /// a book's life, and nothing was served.
    ClockMayStepBack,
    /// The poll failed, or was cut at its request timeout, and published nothing.
    Failed,
}

/// Why a poll that asked its doors does not keep their read for the polls after it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, IntoStaticStr, EnumIter)]
#[strum(serialize_all = "snake_case")]
pub(super) enum NotKept {
    /// The node named no hash for the head, so the doors were asked by its number.
    NoBlockHash,
    /// Naming a block by its hash is set aside, the node having refused that form: asked by
    /// number.
    HashFormSetAside,
    /// The read by the head's hash failed, and was asked again by number.
    HashReadFailed,
    /// The node answered the read by hash, but for a word or a block asked for the doors, or for
    /// the doors of a pool.
    AnsweredInPart,
    /// No pool asked had its doors read, where the next block's state held no update of the feed's
    /// other pools.
    Unanswered,
}

/// Why a poll does not serve a listing the front's slot map names for an approved desk, on a chain
/// whose builders land makers' updates.
#[derive(Clone, Copy, Debug, PartialEq, Eq, IntoStaticStr, EnumIter)]
#[strum(serialize_all = "snake_case")]
pub(super) enum NotCovered {
    /// Its maker's desk contract is not approved: it was bound to another desk since the approved
    /// one whose word names it, or that desk was dropped from the approved ones.
    DeskNotApproved,
    /// The front's view of it holds no step base where this build reads one.
    ViewMoved,
    /// Its credit mode is 3, which sends every size through the pool's credit route, or one past
    /// the three the front knows.
    CreditMode,
    /// It caps the taker's tip under the feed's floor.
    TipCapUnderFloor,
    /// The feed was not given one of its tokens.
    UnknownToken,
    /// The node did not answer where its quote sits, or a word of its record.
    Unread,
    /// See [`NotTaken::NoEntry`].
    NoEntry,
    /// See [`NotTaken::Stale`].
    Stale,
    /// See [`NotTaken::Stopped`].
    Stopped,
    /// See [`NotTaken::OtherEpoch`].
    OtherEpoch,
    /// See [`NotTaken::Foreign`].
    Foreign,
    /// See [`NotTaken::NotHeld`].
    NotHeld,
    /// See [`NotTaken::Conflict`].
    Conflict,
    /// See [`NotTaken::Malformed`].
    Malformed,
    /// See [`NotTaken::Missing`].
    MissingPriceContract,
    /// See [`NotTaken::OtherAnswer`].
    OtherAnswer,
    /// A state answer covers it, and the read holds no door of it: it has no door yet, its door
    /// does not answer as this front's, its record rules it out (a price source not approved, a
    /// tied listing, a SESSION listing whose closed phase can begin less than two seconds after
    /// its maximum print age, a word of it unread), or its pool is not one to quote it on (a code
    /// version not read here, a compliance hook that screens swaps, a view of either that did not
    /// answer whole), or its pool's doors were not read, on a poll that did not fail for it.
    NotOpened,
}

impl From<NotTaken> for NotCovered {
    fn from(not_taken: NotTaken) -> Self {
        match not_taken {
            NotTaken::NoEntry => Self::NoEntry,
            NotTaken::Stale => Self::Stale,
            NotTaken::Stopped => Self::Stopped,
            NotTaken::OtherEpoch => Self::OtherEpoch,
            NotTaken::Foreign => Self::Foreign,
            NotTaken::NotHeld => Self::NotHeld,
            NotTaken::Conflict => Self::Conflict,
            NotTaken::Malformed => Self::Malformed,
            NotTaken::Missing(_) => Self::MissingPriceContract,
            NotTaken::OtherAnswer(_) => Self::OtherAnswer,
        }
    }
}

impl NotCovered {
    /// The reason as the poll's DEBUG log states it.
    pub(super) fn why(self) -> &'static str {
        match self {
            Self::DeskNotApproved => "its desk contract is not approved",
            Self::ViewMoved => "the front's view of it is not one this build reads",
            Self::CreditMode => "its credit mode is not served",
            Self::TipCapUnderFloor => "it caps the tip under the floor",
            Self::UnknownToken => "one of its tokens is not in the feed's",
            Self::Unread => "its quote's place or its record is unread",
            Self::NoEntry => "its maker has no update in the next block's state map",
            Self::Stale => {
                "its maker's update in the next block's state map stamps a block it does not fill \
                 in"
            }
            Self::Stopped => "its desk is stopped at the head",
            Self::OtherEpoch => {
                "its maker's update in the next block's state map is of another desk epoch than \
                 the head's"
            }
            Self::Foreign => {
                "an answer wrote a slot of its desk contract that is the front's, and no answer \
                 covered it"
            }
            Self::NotHeld => {
                "its maker's word carried from the head block is not the word the head holds"
            }
            Self::Conflict => {
                "an answer's entries disagree on a slot of its maker's update or of a price \
                 contract it reads, and no answer covered it"
            }
            Self::Malformed => {
                "an answer has an entry that could not be read whole and may write its maker's \
                 update, and no answer covered it"
            }
            Self::MissingPriceContract => {
                "no answer with its maker's update writes the price contracts it reads"
            }
            Self::OtherAnswer => "slots it reads are taken from another answer",
            Self::NotOpened => {
                "its door is not open, its record or its pool rules it out, or its pool's doors \
                 were not read"
            }
        }
    }
}

/// A fault one poll may find and the next not, which the feed warns of.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Fault {
    /// See [`PollOutcome::ClockMayStepBack`].
    ClockMayStepBack,
    /// See [`PollOutcome::OffCadence`].
    OffCadence,
    /// See [`PollOutcome::ClockBehind`].
    ClockBehind,
    /// The node showed no quote at a later block, so a listing reading a price print is left out.
    NoLaterQuote,
    /// The doors of this pool, or that of this listing of it, were not read.
    PoolNotRead((Address, Option<u32>)),
    /// The state URL of this number gave no map, or one with an entry that does not read.
    StateUrl(usize),
    /// See [`PollOutcome::NoStateMap`].
    NoStateMap,
    /// This listing is left out for [`NotCovered::TipCapUnderFloor`].
    TipCapUnderFloor(u32),
    /// The front's view of the listing of this id holds other fields than this build reads.
    ViewMoved(u32),
    /// The approved-desk list could not be read or was refused.
    DeskListNotRead,
    /// The held approved-desk list has expired.
    DeskListExpired,
    /// The approved-desk list's URL holds none for the chain.
    NoDeskList,
}

/// The least time between two warnings of one fault.
const WARN_EVERY: Duration = Duration::from_secs(60);

/// When each fault was last warned of. One found again within [`WARN_EVERY`] is not warned of
/// again, so neither a fault that lasts nor one that comes and goes floods the log.
#[derive(Debug, Default)]
pub(super) struct Warned(Mutex<BTreeMap<Fault, Instant>>);

impl Warned {
    /// Whether to warn of `fault`, found now.
    pub(super) fn due(&self, fault: Fault) -> bool {
        self.due_since(fault, None)
    }

    /// Whether to warn of `fault`, found now, one a healthy feed finds too and that passes there
    /// ([`Self::passed`]): only once it has lasted [`WARN_EVERY`].
    pub(super) fn due_lasting(&self, fault: Fault) -> bool {
        self.due_since(fault, Some(Instant::now()))
    }

    /// `fault`, warned of where it lasts, was not found now.
    pub(super) fn passed(&self, fault: Fault) {
        self.lock().remove(&fault);
    }

    /// Whether to warn of `fault`, found now: where it was not found before, as if it had been
    /// warned of at `first`.
    fn due_since(&self, fault: Fault, first: Option<Instant>) -> bool {
        let now = Instant::now();
        let mut warned = self.lock();
        let last = warned.get(&fault).copied().or(first);
        let due = last.is_none_or(|at| now.duration_since(at) >= WARN_EVERY);
        warned.insert(fault, last.filter(|_| !due).unwrap_or(now));
        due
    }

    fn lock(&self) -> MutexGuard<'_, BTreeMap<Fault, Instant>> {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }
}

/// A poll's outcome so far, counted when the poll ends: also where it is dropped, cut at its
/// request timeout.
pub(super) struct CountedPoll(pub(super) PollOutcome);

impl Drop for CountedPoll {
    fn drop(&mut self) {
        counter!(POLLS, "outcome" => <&'static str>::from(self.0)).increment(1);
    }
}

pub(super) fn record_listings_covered(listings: usize) {
    counter!(LISTINGS_COVERED).increment(u64::try_from(listings).unwrap_or(u64::MAX));
}

pub(super) fn record_listing_not_covered(reason: NotCovered) {
    record_listings_not_covered(reason, 1);
}

pub(super) fn record_listings_not_covered(reason: NotCovered, listings: usize) {
    counter!(LISTINGS_NOT_COVERED, "reason" => <&'static str>::from(reason))
        .increment(u64::try_from(listings).unwrap_or(u64::MAX));
}

pub(super) fn record_read_not_kept(reason: NotKept) {
    counter!(READS_NOT_KEPT, "reason" => <&'static str>::from(reason)).increment(1);
}

pub(super) fn record_hash_form_set_aside() {
    counter!(HASH_FORM_SET_ASIDE).increment(1);
}

pub(super) fn record_side_ending_too_soon() {
    counter!(SIDES_ENDING_TOO_SOON).increment(1);
}

/// Records an answer's age, zero where it is negative (see [`ANSWER_AGE`]).
pub(super) fn record_answer_age(age_seconds: f64) {
    histogram!(ANSWER_AGE).record(age_seconds.max(0.0));
}

/// Registers every counter at zero, so a series exists before its first event and a rate over it
/// is defined from the feed's start.
pub(super) fn init() {
    for outcome in PollOutcome::iter() {
        counter!(POLLS, "outcome" => <&'static str>::from(outcome)).increment(0);
    }
    counter!(LISTINGS_COVERED).increment(0);
    for reason in NotCovered::iter() {
        counter!(LISTINGS_NOT_COVERED, "reason" => <&'static str>::from(reason)).increment(0);
    }
    for reason in NotKept::iter() {
        counter!(READS_NOT_KEPT, "reason" => <&'static str>::from(reason)).increment(0);
    }
    counter!(HASH_FORM_SET_ASIDE).increment(0);
    counter!(SIDES_ENDING_TOO_SOON).increment(0);
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A fault found on every poll is warned of once a minute, whatever else is.
    #[tokio::test(start_paused = true)]
    async fn a_fault_is_warned_of_once_a_minute() {
        let warned = Warned::default();
        assert!(warned.due(Fault::StateUrl(1)));
        assert!(warned.due(Fault::StateUrl(2)));

        tokio::time::advance(Duration::from_secs(59)).await;
        assert!(!warned.due(Fault::StateUrl(1)));

        tokio::time::advance(Duration::from_secs(1)).await;
        assert!(warned.due(Fault::StateUrl(1)));
        assert!(!warned.due(Fault::StateUrl(1)));
    }

    /// A fault that comes and goes on a healthy feed is warned of only once it has lasted a
    /// minute, and once a minute while it lasts.
    #[tokio::test(start_paused = true)]
    async fn a_fault_that_lasts_is_warned_of_after_a_minute() {
        let warned = Warned::default();
        assert!(!warned.due_lasting(Fault::NoStateMap));
        tokio::time::advance(Duration::from_secs(59)).await;
        assert!(!warned.due_lasting(Fault::NoStateMap));
        warned.passed(Fault::NoStateMap);
        tokio::time::advance(Duration::from_secs(1)).await;
        assert!(!warned.due_lasting(Fault::NoStateMap), "it lasts from now");

        for _ in 0..2 {
            tokio::time::advance(Duration::from_secs(59)).await;
            assert!(!warned.due_lasting(Fault::NoStateMap));
            tokio::time::advance(Duration::from_secs(1)).await;
            assert!(warned.due_lasting(Fault::NoStateMap));
        }
    }
}
