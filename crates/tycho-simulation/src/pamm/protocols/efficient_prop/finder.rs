//! Where the approved desks' listings are: the front's own slot map.
//!
//! Anyone can reserve listing ids on the front, so a poll that walked them would cost what
//! strangers reserve. The front keeps, for each desk and word index, the listing last bound there
//! (`PropAMMStore.slotListing`). It writes that word at every binding and never clears it, and no
//! stranger binds a listing to a desk that is not theirs, so the 256 words of an approved desk name
//! every listing it holds, whatever else is reserved.
//!
//! A word says where to look and no more. A listing is served on the front's `doorView` of it
//! alone, live and of an approved desk, whichever word named it: one bound elsewhere since is left
//! out by its own view.
//!
//! Each poll asks the front, in its first request, the view of every listing known, the last desk
//! id it has given, and the words of at most [`DESKS_A_POLL`] approved desks, in turn
//! ([`ListingFinder::asks`]); the listings those words name are asked from the next poll on
//! ([`ListingFinder::take`]). A poll that only looks whether anything moved asks no desk's words
//! ([`Asks::leave_out_desks`]). The desk id of an approved desk contract is found by deriving the
//! contract of every id the front has given, between polls, a bounded number at a time and each
//! once ([`ListingFinder::place`]). So a source serves from its third poll after a start, or, where
//! polls look first, from the one after the second that asks desks' words: some 550 ms.

use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    iter::once,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::Duration,
};

use alloy::{
    primitives::{keccak256, Address, B256, U256},
    providers::bindings::IMulticall3::Result as Call3Result,
    sol_types::{SolCall, SolValue},
};
use tokio::task::{spawn_blocking, JoinHandle};
use tracing::warn;

use crate::pamm::{
    protocols::efficient_prop::{
        reader::{extSloadsCall, field, STORE_NAMESPACE},
        slots::SLOT_RULE,
    },
    read_guard::ReadGuard,
};

/// The front's `ids` word, past its store's namespace: the last desk id it has given, counted from
/// 1, is its bits 56-87.
const IDS_INDEX: u8 = 11;
const LAST_DESK_BIT: usize = 56;

/// The front's `slotListing` map, past its store's namespace: by `(desk << 8) | word index`, the
/// listing last bound there, 0 for none.
const SLOT_LISTING_INDEX: u8 = 19;

/// A desk's words in that map.
const DESK_WORDS: usize = 256;

/// The most desks whose words a poll reads: each is 256 storage words, half a million gas. With
/// more approved, each desk's are read once in as many polls as it takes to go round.
const DESKS_A_POLL: usize = 8;

/// How many desk ids a search between two polls derives the contracts of.
const IDS_A_SEARCH: u32 = 1 << 14;

/// What one poll asks the front to find the approved desks' listings.
#[derive(Debug)]
pub(super) struct Asks {
    /// The listings known, whose `doorView` is asked.
    pub(super) listings: Vec<u32>,
    /// The desks whose words are read.
    desks: Vec<u32>,
}

impl Asks {
    /// Asks no desk's words, as a poll that looks at the listings known alone does.
    pub(super) fn leave_out_desks(&mut self) {
        self.desks.clear();
    }

    /// The slots of the front's store read, by `extSloads` call: its `ids` word, then the words of
    /// each desk.
    pub(super) fn slots(&self) -> impl Iterator<Item = Vec<B256>> + '_ {
        let words = |&desk: &u32| -> Vec<B256> {
            let map = store_slot(SLOT_LISTING_INDEX);
            (0..DESK_WORDS)
                .map(|index| {
                    let key = (U256::from(desk) << 8usize) | U256::from(index);
                    keccak256((key, map).abi_encode())
                })
                .collect()
        };
        once(vec![B256::from(store_slot(IDS_INDEX))]).chain(self.desks.iter().map(words))
    }
}

/// Slot `index` of the front's store.
pub(super) fn store_slot(index: u8) -> U256 {
    U256::from_be_bytes(STORE_NAMESPACE.0) + U256::from(index)
}

/// Finds the listings of the approved desks, from poll to poll. Its clones share what it has found.
#[derive(Clone, Debug)]
pub(super) struct ListingFinder {
    front: Address,
    held: Arc<Mutex<Held>>,
    /// Refuses the words of a block before the newest taken, until ten reads in a row are of one.
    order: Arc<ReadGuard>,
}

/// What the polls so far have found.
#[derive(Default, derive_more::Debug)]
struct Held {
    /// The desk contracts approved, as the last poll read them.
    approved: Arc<BTreeSet<Address>>,
    /// The desk id of every desk contract up to id `searched`, approved or not: one approved later
    /// is found here, with nothing searched again.
    #[debug(skip)]
    ids: HashMap<Address, u32>,
    searched: u32,
    /// The search last begun.
    search: Option<JoinHandle<()>>,
    /// The listings each desk's words named when last read.
    bound: BTreeMap<u32, BTreeSet<u32>>,
    /// The desk id the next poll's turn starts from.
    turn: u32,
    /// The desks whose last read of words was refused, `None` for the `ids` word: each is logged
    /// when its refusals start.
    refused: BTreeSet<Option<u32>>,
    /// The approved desk contracts logged as of no desk.
    unplaced: BTreeSet<Address>,
}

impl ListingFinder {
    pub(super) fn new(front: Address) -> Self {
        let order = Arc::new(ReadGuard::new("Efficient PropAMM listings", Duration::MAX));
        Self { front, held: Arc::default(), order }
    }

    /// What the next poll asks the front. Up to [`DESKS_A_POLL`] desks it is the same on every poll
    /// that finds nothing new, so at a head read before, the answers kept there serve it.
    pub(super) fn asks(&self) -> Asks {
        let held = lock(&self.held);
        let desks: BTreeSet<u32> = held
            .approved
            .iter()
            .filter_map(|desk| held.ids.get(desk))
            .copied()
            .collect();
        let listings: BTreeSet<u32> = desks
            .iter()
            .filter_map(|desk| held.bound.get(desk))
            .flatten()
            .copied()
            .collect();
        Asks {
            listings: listings.into_iter().collect(),
            desks: desks
                .range(held.turn..)
                .chain(desks.range(..held.turn))
                .copied()
                .take(DESKS_A_POLL)
                .collect(),
        }
    }

    /// Takes the front's `answers` to the slots `asks` read at block `block`, the desk contracts
    /// `approved` at that poll, and the creation code hash the front gives its desk contracts.
    ///
    /// A read the front refuses, or answers short, says nothing of what a desk holds: the listings
    /// known of it stay, and are asked and served as before. So they do where `block` is older than
    /// one whose words were taken, as a backend behind the others answers.
    pub(super) fn take(
        &self,
        asks: &Asks,
        answers: &[Call3Result],
        block: u64,
        approved: Arc<BTreeSet<Address>>,
        cell_codehash: B256,
    ) {
        let mut held = lock(&self.held);
        held.approved = approved;
        let [ids, words @ ..] = answers else {
            return;
        };
        if self
            .order
            .check_block_order(block)
            .is_err()
        {
            return;
        }
        for (&desk, answer) in asks.desks.iter().zip(words) {
            held.turn = desk.saturating_add(1);
            if let Some(words) = held.answered(self.front, Some(desk), answer, DESK_WORDS) {
                let listings = words
                    .into_iter()
                    .filter_map(|word| u32::try_from(U256::from_be_bytes(word.0)).ok())
                    .filter(|listing| (1..1 << 24).contains(listing))
                    .collect();
                held.bound.insert(desk, listings);
            }
        }
        if let Some(words) = held.answered(self.front, None, ids, 1) {
            let last_desk = field(U256::from_be_bytes(words[0].0), LAST_DESK_BIT, 32);
            self.place(&mut held, u32::try_from(last_desk).unwrap_or(u32::MAX), cell_codehash);
        }
    }

    /// Finds the desk ids of the approved desk contracts whose ids are not known, among the
    /// `last_desk` the front has given: begins a search of the next [`IDS_A_SEARCH`] ids after the
    /// last searched, unless one is under way. It runs apart from the poll, whose time is bounded,
    /// and the desks known are served meanwhile. A contract that none of the front's ids gives is
    /// logged, once.
    fn place(&self, held: &mut Held, last_desk: u32, cell_codehash: B256) {
        let unplaced: Vec<Address> = held
            .approved
            .iter()
            .filter(|desk| !held.ids.contains_key(*desk))
            .copied()
            .collect();
        let searching = held
            .search
            .as_ref()
            .is_some_and(|search| !search.is_finished());
        if unplaced.is_empty() || searching {
            return;
        }
        if held.searched < last_desk {
            let first = held.searched + 1;
            let last = last_desk.min(
                held.searched
                    .saturating_add(IDS_A_SEARCH),
            );
            let (front, shared) = (self.front, Arc::clone(&self.held));
            held.search = Some(spawn_blocking(move || {
                let ids: Vec<_> = (first..=last)
                    .map(|desk| (SLOT_RULE.account(front, cell_codehash, desk), desk))
                    .collect();
                let mut held = lock(&shared);
                held.ids.extend(ids);
                held.searched = last;
            }));
            return;
        }
        for desk in unplaced {
            if held.unplaced.insert(desk) {
                warn!(
                    front = %self.front,
                    %desk,
                    last_desk,
                    "an approved desk contract is of no desk id this front has given: it has no \
                     listing to serve"
                );
            }
        }
    }
}

impl Held {
    /// The `count` words the front answered for desk `desk`, or for its `ids` word where that is
    /// `None`; `None` where it refused them or answered another number.
    fn answered(
        &mut self,
        front: Address,
        desk: Option<u32>,
        answer: &Call3Result,
        count: usize,
    ) -> Option<Vec<B256>> {
        let words = Some(answer)
            .filter(|answer| answer.success)
            .and_then(|answer| extSloadsCall::abi_decode_returns(&answer.returnData).ok())
            .filter(|words| words.len() == count);
        if words.is_some() {
            self.refused.remove(&desk);
        } else if self.refused.insert(desk) {
            warn!(
                %front,
                ?desk,
                "the front did not answer a read of its slot map (a desk's words, or its last desk \
                 id where no desk is named): the listings known are served, and no new one is found \
                 there until it does"
            );
        }
        words
    }
}

fn lock(held: &Mutex<Held>) -> MutexGuard<'_, Held> {
    held.lock()
        .unwrap_or_else(PoisonError::into_inner)
}

#[cfg(test)]
impl ListingFinder {
    /// Leaves the finder as polls before would have: desk ids `1..=desks` placed under
    /// `cell_codehash` and approved, and listings `1..=listings` known, by the first desk's words.
    pub(super) fn known(&self, cell_codehash: B256, desks: u32, listings: u32) {
        let mut held = lock(&self.held);
        held.ids = (1..=desks)
            .map(|desk| (SLOT_RULE.account(self.front, cell_codehash, desk), desk))
            .collect();
        held.searched = desks;
        held.approved = Arc::new(held.ids.keys().copied().collect());
        held.bound = BTreeMap::from([(1, (1..=listings).collect())]);
    }

    /// Waits for the search under way, as the time between two polls does.
    pub(super) async fn searched(&self) -> u32 {
        let search = lock(&self.held).search.take();
        if let Some(search) = search {
            search.await.unwrap();
        }
        lock(&self.held).searched
    }
}

#[cfg(test)]
mod tests {
    use alloy::primitives::b256;

    use super::*;

    const FRONT: Address = Address::repeat_byte(0xf0);
    const CODEHASH: B256 = B256::repeat_byte(0xce);

    /// The desk contracts of `desks`, as a poll finds them approved.
    fn approved(desks: &[u32]) -> Arc<BTreeSet<Address>> {
        Arc::new(
            desks
                .iter()
                .map(|&desk| SLOT_RULE.account(FRONT, CODEHASH, desk))
                .collect(),
        )
    }

    fn answer(words: &[B256]) -> Call3Result {
        let returned = extSloadsCall::abi_encode_returns(&words.to_vec());
        Call3Result { success: true, returnData: returned.into() }
    }

    fn word(value: u32) -> B256 {
        B256::from(U256::from(value))
    }

    /// The `ids` word of a front whose last desk id is `desk`, its other fields not zero.
    fn ids(desk: u32) -> Call3Result {
        answer(&[B256::from(
            (U256::from(7u8) << 88usize) | (U256::from(desk) << LAST_DESK_BIT) | U256::from(9u8),
        )])
    }

    /// The words of a desk whose first name `listings`.
    fn names(listings: &[u32]) -> Call3Result {
        let mut words = vec![B256::ZERO; DESK_WORDS];
        for (word_at, &listing) in words.iter_mut().zip(listings) {
            *word_at = word(listing);
        }
        answer(&words)
    }

    fn refused() -> Call3Result {
        Call3Result { success: false, returnData: Vec::new().into() }
    }

    /// One poll at block `block` of a front whose last desk id is `last_desk`, which answers
    /// `words` for the desks asked.
    fn poll(
        finder: &ListingFinder,
        block: u64,
        last_desk: u32,
        words: &[Call3Result],
        desks: &[u32],
    ) {
        let asks = finder.asks();
        let mut answers = vec![ids(last_desk)];
        answers.extend_from_slice(words);
        finder.take(&asks, &answers, block, approved(desks), CODEHASH);
    }

    /// The slots asked are the front's own: `STORE_NAMESPACE` + 11 for the `ids` word, and for desk
    /// 3 at word index 5 `keccak256(abi.encode((3 << 8) | 5, STORE_NAMESPACE + 19))`, computed
    /// apart from this crate.
    #[test]
    fn the_slots_asked_are_the_fronts() {
        let asks = Asks { listings: Vec::new(), desks: vec![3] };

        let slots: Vec<_> = asks.slots().collect();

        assert_eq!(
            slots[0],
            [b256!("ca023b73b2185d1ba92ba3c09f7870c56c9bdadd91407b68ebb408947da60b0b")]
        );
        assert_eq!(slots.len(), 2);
        assert_eq!(slots[1].len(), DESK_WORDS);
        assert_eq!(
            slots[1][5],
            b256!("eb6f25208816f985f5a5a6380caf3d2bc421f3794ac8d343435adbc217276e33")
        );
    }

    /// A front of forty thousand desks is searched a bounded number of ids between two polls, each
    /// search going on where the last ended, and a desk found is read meanwhile. Once every id is
    /// searched a desk approved later is found with no search, whatever its id.
    #[tokio::test]
    async fn the_search_goes_on_from_the_last_id_and_never_starts_again() {
        let finder = ListingFinder::new(FRONT);
        let (near, far) = (5, 40_000);

        poll(&finder, 1, far, &[], &[near, far]);
        assert_eq!(finder.searched().await, IDS_A_SEARCH);
        assert_eq!(finder.asks().desks, [near]);
        poll(&finder, 2, far, &[names(&[8])], &[near, far]);
        assert_eq!(finder.searched().await, 2 * IDS_A_SEARCH);
        assert_eq!((finder.asks().desks, finder.asks().listings), (vec![near], vec![8]));
        poll(&finder, 3, far, &[names(&[8])], &[near, far]);
        assert_eq!(finder.searched().await, far);
        assert_eq!(finder.asks().desks.len(), 2);

        poll(&finder, 4, far, &[names(&[8]), names(&[])], &[near, 20_000]);
        assert_eq!(finder.asks().desks.len(), 2);
        assert!(finder.asks().desks.contains(&20_000));
        assert_eq!(finder.searched().await, far);
        // A desk the front gives later is searched from the last id on.
        poll(&finder, 5, far + 1, &[names(&[8]), names(&[])], &[near, far + 1]);
        assert_eq!(finder.searched().await, far + 1);
        assert!(finder.asks().desks.contains(&(far + 1)));
    }

    /// A read refused, short or of no words at all leaves a desk's listings as they were, and so
    /// does the `ids` word's. A whole read that names none drops them.
    #[tokio::test]
    async fn only_a_whole_read_of_a_desks_words_changes_its_listings() {
        let finder = ListingFinder::new(FRONT);
        finder.known(CODEHASH, 1, 0);
        poll(&finder, 1, 1, &[names(&[4, 6])], &[1]);
        assert_eq!(finder.asks().listings, [4, 6]);

        let none = Call3Result { success: true, returnData: Vec::new().into() };
        for (block, words) in (2u64..).zip([refused(), none, answer(&[word(9)])]) {
            poll(&finder, block, 1, &[words], &[1]);
            assert_eq!(finder.asks().listings, [4, 6]);
            assert_eq!(finder.asks().desks, [1]);
        }
        finder.take(&finder.asks(), &[refused(), names(&[4, 6])], 5, approved(&[1]), CODEHASH);
        assert_eq!(finder.asks().listings, [4, 6]);

        poll(&finder, 6, 1, &[names(&[])], &[1]);
        assert!(finder.asks().listings.is_empty());
    }

    /// Words of a block before the newest taken, as a backend behind the others answers, change
    /// nothing, until ten reads in a row are of one.
    #[tokio::test]
    async fn the_words_of_an_older_block_are_not_taken() {
        let finder = ListingFinder::new(FRONT);
        finder.known(CODEHASH, 1, 0);
        poll(&finder, 9, 1, &[names(&[4, 6])], &[1]);

        for _ in 1..10 {
            poll(&finder, 8, 1, &[names(&[4])], &[1]);
            assert_eq!(finder.asks().listings, [4, 6]);
        }

        poll(&finder, 8, 1, &[names(&[4])], &[1]);
        assert_eq!(finder.asks().listings, [4]);
    }

    /// A word that is no listing id, past `uint24`, is not asked for.
    #[tokio::test]
    async fn a_word_that_is_no_listing_id_is_passed_over() {
        let finder = ListingFinder::new(FRONT);
        finder.known(CODEHASH, 1, 0);

        poll(&finder, 1, 1, &[names(&[1 << 24, 7, u32::MAX])], &[1]);

        assert_eq!(finder.asks().listings, [7]);
    }

    /// Up to eight desks are asked in one order on every poll, so that a poll at a head already
    /// read sends the calls that head answered; past eight, eight a poll in turn.
    #[tokio::test]
    async fn the_desks_asked_go_round_past_eight_alone() {
        let finder = ListingFinder::new(FRONT);
        let words = || vec![names(&[]); DESKS_A_POLL];
        finder.known(CODEHASH, 12, 0);
        let desks: Vec<u32> = (1..=12).collect();

        for _ in 0..2 {
            assert_eq!(finder.asks().desks, (1..=8).collect::<Vec<_>>());
            poll(&finder, 1, 12, &words(), &desks[..8]);
        }
        assert_eq!(finder.asks().desks, (1..=8).collect::<Vec<_>>());
        poll(&finder, 1, 12, &words(), &desks);
        assert_eq!(finder.asks().desks, [9, 10, 11, 12, 1, 2, 3, 4]);
        poll(&finder, 1, 12, &words(), &desks);
        assert_eq!(finder.asks().desks, (5..=12).collect::<Vec<_>>());
    }
}
