//! The next block's state on a chain whose builders land makers' updates (Ethereum): the map a
//! `/state` endpoint answers to `titan_getPammStateOverrides`, read from every configured URL each
//! poll.
//!
//! On such a chain a maker's quote is written into the block that fills it: the maker's relay
//! entry lands ahead of the fill in a builder's block, and a fill in any other block finds no word
//! for that block. So nothing read at the latest block shows what the next block fills. The map
//! names the next block (`blockNumber`, hex, and the beacon `slot`, whose time is 1,606,824,023 +
//! 12 × slot) and, per entry, the storage that block's relay entries will write (`stateOverride`:
//! per account its `stateDiff`, `balance` and `nonce`): a listing's quote contract and the price
//! contract its update posts to. The reader runs every call under that block's number and time as
//! a block override and, as a state override, only the slots of the listings it samples: per
//! listing, its own slots of its desk contract (by the slot rule, [`super::slots`]) and its price
//! contracts, all from the one answer that covers it (see [`NextBlock::take`]).

use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::Duration,
};

use alloy::primitives::{Address, B256, U256, U64};
use futures::{stream::FuturesUnordered, StreamExt};
use reqwest::{header::RETRY_AFTER, Client, Url};
use serde::Deserialize;
use serde_json::Value;
use tokio::time::Instant;
use tracing::{debug, warn, Instrument};

use crate::{
    pamm::protocols::efficient_prop::{
        reader::CALLS_PER_MULTICALL,
        slots::{fills_at, is_pair_slot, word_order, ListingSlots},
        telemetry::{Fault, Warned},
    },
    snapshot_feed::errors::FeedError,
};

/// The JSON-RPC method a `/state` endpoint answers.
pub(super) const STATE_METHOD: &str = "titan_getPammStateOverrides";

/// Ethereum's beacon genesis time, Unix seconds: slot `s` starts at this plus 12 s each.
pub(super) const BEACON_GENESIS: u64 = 1_606_824_023;

/// Seconds per beacon slot.
pub(super) const SLOT_SECS: u64 = 12;

/// How a chain whose builders land makers' updates spaces its blocks, which tells the reader
/// which map is for the block after the node's latest and when that block lands.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Cadence {
    /// Ethereum's beacon slots: a block every 12 s at most, its time named by the map's `slot`.
    Slots,
    /// A block every `block_ms` milliseconds, its timestamp in whole seconds and its milliseconds
    /// in its header (BNB Chain's BEP-520): a map names its block alone, and the next block
    /// falls in the head's second or the one after.
    Blocks { block_ms: u64 },
}

/// On [`Cadence::Blocks`], how long a poll keeps collecting the other URLs' maps after the first
/// map carrying an entry answers. A quote there may live one block of 450 ms, which
/// [`MERGE_WINDOW`] would spend most of.
pub(super) const BLOCKS_MERGE_WINDOW: Duration = Duration::from_millis(100);

/// On [`Cadence::Blocks`], the longest a URL's request is given. Where no other URL answers with
/// an entry, one that hangs holds the read until its request times out, and a read that outlasts
/// the block finds its quotes dead.
pub(super) const BLOCKS_REQUEST_TIMEOUT: Duration = Duration::from_millis(400);

impl Cadence {
    /// BNB Chain's: a block every 450 ms.
    pub(super) const BNB: Self = Self::Blocks { block_ms: 450 };

    /// How many whole seconds past its block's time a node's latest block may be when the node
    /// has stalled: two slots on Ethereum (with one missed its latest block is at most that old),
    /// and on a chain making several blocks a second, the second its next two blocks reach.
    pub(super) fn stall_secs(self) -> u64 {
        match self {
            Self::Slots => 2 * SLOT_SECS,
            Self::Blocks { block_ms } => (2 * block_ms).div_ceil(1000),
        }
    }

    /// How long past the time of the block it was read for a listing's last book stands, in ms: the
    /// makers' updates for the block after come some time behind the node's new head, and until
    /// then the listing would quote nothing. Its sides are served for that less the landing
    /// allowance: by default 11 s past the block on Ethereum and 2 s on BNB Chain. On Ethereum it
    /// is a slot, as long as a swap can land in the block after, less a millisecond: a side that
    /// fills in the block after too outlives one read for its own block alone.
    pub(super) fn stands_ms(self) -> u64 {
        match self {
            Self::Slots => SLOT_SECS * 1000 - 1,
            Self::Blocks { .. } => 2_100,
        }
    }

    /// How long a poll keeps collecting the other URLs' maps after the first map carrying an
    /// entry answers.
    fn merge_window(self) -> Duration {
        match self {
            Self::Slots => MERGE_WINDOW,
            Self::Blocks { .. } => BLOCKS_MERGE_WINDOW,
        }
    }

    /// How long one pool's doors are given to answer beside other pools', of the `timeout` the feed
    /// allows them: on [`Cadence::Blocks`] half a block at most, since the others' books die with
    /// the block.
    pub(super) fn pool_timeout(self, timeout: Duration) -> Duration {
        match self {
            Self::Slots => timeout,
            Self::Blocks { block_ms } => timeout.min(Duration::from_millis(block_ms / 2)),
        }
    }

    /// How the calls that run a listing's lenders are dealt out, so that a node answers them within
    /// [`Self::pool_timeout`]. It runs the `eth_call`s of one request one after the other, and
    /// those of several side by side. So what counts is the gas of the dearest request of each
    /// round, of which a poll has three in a row, against the time a listing has. Measured on a
    /// copy of BNB Chain, on a listing with two lenders at Venus, new loans open and nothing owed,
    /// the dearest state: 138M gas a poll, up to 22M in an `eth_call` of 48 calls and 13M in one of
    /// 24.
    ///
    /// On [`Cadence::Blocks`] a listing has 225 ms, so each request holds one `eth_call` of 24
    /// calls: 29M gas in a row. Elsewhere it has a second by default, so each holds two of 48: 85M
    /// in a row. No node's speed was measured: one that ran 300M gas a second would take 0.1 s and
    /// 0.3 s over them. Elsewhere one each would double the requests that reach a node at the same
    /// moment where several listings borrow, for time that isn't short.
    pub(super) fn lender_parts(self) -> Parts {
        match self {
            Self::Slots => Parts { calls: CALLS_PER_MULTICALL, per_request: 2 },
            Self::Blocks { .. } => Parts { calls: CALLS_PER_MULTICALL / 2, per_request: 1 },
        }
    }

    /// How long a URL's request is given, of the `timeout` the feed allows it.
    fn request_timeout(self, timeout: Duration) -> Duration {
        match self {
            Self::Slots => timeout,
            Self::Blocks { .. } => timeout.min(BLOCKS_REQUEST_TIMEOUT),
        }
    }
}

/// How calls are dealt out over `eth_call`s, and those over JSON-RPC batches, each an HTTP request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Parts {
    /// The most calls in one `eth_call`, the reads of the front's clock that open it included.
    pub(super) calls: usize,
    /// The most `eth_call`s in one request.
    pub(super) per_request: usize,
}

/// The largest `/state` answer read, bytes.
pub(super) const MAX_STATE_BODY: usize = 4 * 1024 * 1024;

/// The longest a URL that answers errors naming no time to wait is left alone between two requests,
/// after a second for the first and twice as long for each one more.
const MAX_BACKOFF: Duration = Duration::from_secs(30);

/// The longest an error's `Retry-After` is waited for, so that a wrong one does not take a URL off
/// for good.
const MAX_RETRY_AFTER: Duration = Duration::from_secs(300);

/// How many errors in a row a URL answered that named no time to wait.
#[derive(Debug, Default)]
pub(super) struct Backoff(u32);

impl Backoff {
    /// How long the URL is left alone after `refusal`, an answer with an error status: as long as
    /// its `Retry-After` says, in whole seconds, else by [`MAX_BACKOFF`]'s rule.
    pub(super) fn wait_after(&mut self, refusal: &reqwest::Response) -> Duration {
        let named = refusal
            .headers()
            .get(RETRY_AFTER)
            .and_then(|seconds| {
                seconds
                    .to_str()
                    .ok()?
                    .trim()
                    .parse()
                    .ok()
            })
            .map(Duration::from_secs);
        named.map_or_else(
            || {
                let wait = Duration::from_secs(1 << self.0.min(5));
                self.0 += 1;
                wait.min(MAX_BACKOFF)
            },
            |wait| wait.min(MAX_RETRY_AFTER),
        )
    }
}

/// A state URL's errors, and until when it is not asked for them.
#[derive(Debug, Default)]
struct Waiting {
    backoff: Backoff,
    until: Option<Instant>,
    /// When the newest request it answered was sent.
    answered: Option<Instant>,
}

impl Waiting {
    /// Whether the answer to a request sent at `asked` says how the URL stands: not where a later
    /// request was answered before it, nor where a wait began while it was under way.
    fn counts(&mut self, asked: Instant) -> bool {
        let counts = self
            .until
            .max(self.answered)
            .is_none_or(|since| since <= asked);
        if counts {
            self.answered = Some(asked);
        }
        counts
    }
}

/// The body of `response`, read up to `cap` bytes: an answer announcing or sending more fails.
pub(super) async fn capped_body(
    mut response: reqwest::Response,
    cap: usize,
    what: &str,
) -> Result<Vec<u8>, FeedError> {
    let over = || FeedError::Parsing(format!("{what}: the answer is over {cap} bytes"));
    if response
        .content_length()
        .is_some_and(|length| length > cap as u64)
    {
        return Err(over());
    }
    let mut body = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|e| FeedError::Connection(format!("{what}: {}", e.without_url())))?
    {
        if body.len() + chunk.len() > cap {
            return Err(over());
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

/// The most characters of a text an endpoint writes that an error or a log repeats.
const MAX_ENDPOINT_TEXT: usize = 200;

/// The shortest piece of a URL taken for a key: a shorter one, such as a version or a chain id, is
/// found in texts that don't quote the URL.
const MIN_KEY: usize = 8;

/// `text`, which holds what the endpoint at `url` wrote, with `name` in place of the URL and of
/// every part of it that may be a key, and cut to [`MAX_ENDPOINT_TEXT`]. A host of one word, such
/// as `execution`, is no key, and a node's own errors may hold it.
pub(super) fn endpoint_text(mut text: String, url: &Url, name: &str) -> String {
    let word = url
        .host_str()
        .filter(|host| !host.contains('.'));
    let mut parts: Vec<_> = url
        .as_str()
        .split(['/', '?', '&', '=', '@', ':', '#'])
        .filter(|part| part.len() >= MIN_KEY && Some(*part) != word)
        .chain([url.as_str()])
        .collect();
    // The longest first, so that no part breaks up a longer one it stands in.
    parts.sort_unstable_by_key(|part| std::cmp::Reverse(part.len()));
    for part in parts {
        text = text.replace(part, name);
    }
    text.chars()
        .take(MAX_ENDPOINT_TEXT)
        .collect()
}

/// A hex quantity of up to 32 bytes as a `/state` answer may write it, compact (`0x1`) or padded:
/// the reader forwards what it parsed, re-encoded, never the answer's own text.
fn hex_number(text: &str) -> Result<U256, String> {
    let digits = text
        .strip_prefix("0x")
        .or_else(|| text.strip_prefix("0X"))
        .ok_or_else(|| format!("{text} is not 0x-prefixed hex"))?;
    if digits.is_empty() || digits.len() > 64 {
        return Err(format!("{text} is not a hex number of up to 32 bytes"));
    }
    U256::from_str_radix(digits, 16).map_err(|e| format!("{text}: {e}"))
}

/// A storage word as an answer writes it: [`hex_number`], held as the 32 bytes a node takes.
#[derive(Debug, Clone, Copy)]
struct Word(B256);

impl<'de> Deserialize<'de> for Word {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        hex_number(&text)
            .map(|word| Self(B256::from(word)))
            .map_err(serde::de::Error::custom)
    }
}

/// On [`Cadence::Slots`], how long a poll keeps collecting the other URLs' maps after the first
/// map carrying an entry answers.
pub(super) const MERGE_WINDOW: Duration = Duration::from_millis(300);

/// One account's override as one entry gives it, its slots in the order and number written: a slot
/// named twice (two spellings of one key) is kept twice, so the merge can see the disagreement.
#[derive(Debug, Clone, Deserialize)]
struct RawAccount {
    #[serde(rename = "stateDiff", default, deserialize_with = "pairs")]
    state_diff: Vec<(B256, Word)>,
    #[serde(default)]
    balance: Option<String>,
    #[serde(default)]
    nonce: Option<String>,
}

/// A JSON object read as its pairs, in order, keys parsed as `K` and none merged: two spellings of
/// one key stay two pairs.
fn pairs<'de, D, K, V>(deserializer: D) -> Result<Vec<(K, V)>, D::Error>
where
    D: serde::Deserializer<'de>,
    K: Deserialize<'de>,
    V: Deserialize<'de>,
{
    struct Pairs<K, V>(std::marker::PhantomData<(K, V)>);
    impl<'de, K: Deserialize<'de>, V: Deserialize<'de>> serde::de::Visitor<'de> for Pairs<K, V> {
        type Value = Vec<(K, V)>;

        fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            formatter.write_str("an object")
        }

        fn visit_map<A: serde::de::MapAccess<'de>>(
            self,
            mut map: A,
        ) -> Result<Self::Value, A::Error> {
            let mut pairs = Vec::new();
            while let Some(pair) = map.next_entry()? {
                pairs.push(pair);
            }
            Ok(pairs)
        }
    }
    deserializer.deserialize_map(Pairs(std::marker::PhantomData))
}

/// One account's override, merged over the entries of one answer. A `balance` or `nonce` that is
/// absent or empty is not overridden; one given is held as the number it reads as.
#[derive(Debug, Clone, PartialEq, Eq)]
struct AccountOverride {
    state_diff: BTreeMap<B256, B256>,
    balance: Option<U256>,
    nonce: Option<u64>,
    /// The slots two writes of one answer gave different values, or that an entry left out
    /// writes: the first value is the one kept in `state_diff`, and a listing owning such a slot
    /// is dropped.
    conflicts: BTreeSet<B256>,
}

impl AccountOverride {
    /// The account as `eth_call`'s state override takes it.
    fn to_json(&self) -> Value {
        let mut fields = serde_json::Map::new();
        fields.insert("stateDiff".into(), serde_json::json!(self.state_diff));
        // Each as the hex quantity a node takes, whatever spelling the answer gave it.
        if let Some(balance) = self.balance {
            fields.insert("balance".into(), Value::from(format!("{balance:#x}")));
        }
        if let Some(nonce) = self.nonce {
            fields.insert("nonce".into(), Value::from(format!("{nonce:#x}")));
        }
        Value::Object(fields)
    }
}

/// One entry of a map: the accounts one relay entry writes.
#[derive(Debug, Clone, Deserialize)]
struct Entry {
    /// The accounts written, an account named twice (two spellings of one address) kept twice.
    #[serde(rename = "stateOverride", deserialize_with = "pairs")]
    state_override: Vec<(Address, RawAccount)>,
}

/// The accounts one answer writes storage of, each with every slot its entries write.
type Accounts = BTreeMap<Address, AccountOverride>;

/// One URL's map: its block, that block's time, and the accounts its entries write.
#[derive(Debug, Clone)]
pub(super) struct Map {
    number: u64,
    /// Unix seconds: the slot's start; zero on [`Cadence::Blocks`], whose map names no time.
    time: u64,
    accounts: Accounts,
    /// The first entry of the answer that could not be read whole, and why.
    malformed: Option<String>,
    /// What such entries may write.
    unread: Unread,
}

/// What the entries of one answer that could not be read whole may write: a listing that reads any
/// of it is not covered by that answer.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Unread {
    /// These accounts, which the entries name; none where every entry was read.
    Accounts(BTreeSet<Address>),
    /// Any account: an entry names one that is no address, or none.
    Any,
}

impl Unread {
    fn may_write(&self, account: &Address) -> bool {
        match self {
            Self::Accounts(accounts) => accounts.contains(account),
            Self::Any => true,
        }
    }

    /// Adds the accounts `entry` names, an entry that could not be read whole.
    fn add(&mut self, entry: &Value) {
        let named = entry
            .get("stateOverride")
            .and_then(Value::as_object)
            .and_then(|accounts| {
                accounts
                    .keys()
                    .map(|account| account.parse::<Address>().ok())
                    .collect::<Option<Vec<_>>>()
            });
        match (&mut *self, named) {
            (Self::Accounts(accounts), Some(named)) => accounts.extend(named),
            (_, None) => *self = Self::Any,
            (Self::Any, _) => {}
        }
    }
}

/// The maps of one poll, in the configured order of the URLs that answered them.
#[derive(Debug, Clone)]
pub(super) struct StateMaps(Vec<Map>);

impl StateMaps {
    /// The block each map is for.
    pub(super) fn blocks(&self) -> Vec<u64> {
        self.0
            .iter()
            .map(|map| map.number)
            .collect()
    }

    /// The next block's state, from the maps for the block after the node's latest, `head`, made
    /// at `head_time`, Unix seconds, at the slot that block lands at: the next one to start on the
    /// wall clock, `now`, where a map names it (the slot after the head's may have been missed),
    /// else the one right after the head's. `None` where no map names both. A map for any other
    /// block is never used: one at or behind the head is for a block already made, and one further
    /// ahead was made on state the node has not seen. Nor is a map for that block at another slot:
    /// its doors would be sampled at a time the block does not land at. That poll asks no door, and
    /// the next is read as usual.
    #[cfg(test)]
    pub(super) fn for_block_after(self, head: u64, head_time: u64) -> Option<NextBlock> {
        self.for_block_after_in(head, head_time, head_time, Cadence::Slots)
    }

    /// The same at `cadence`. On [`Cadence::Blocks`] a map names no time: the maps for the block
    /// after `head` are taken, and that block's time is the head's second, `head_time`, the first
    /// it may fall in (the reader samples it at the next second as well).
    pub(super) fn for_block_after_in(
        self,
        head: u64,
        head_time: u64,
        now: u64,
        cadence: Cadence,
    ) -> Option<NextBlock> {
        let number = head.checked_add(1)?;
        let mut maps = self.0;
        maps.retain(|map| map.number == number);
        let time = match cadence {
            Cadence::Slots => {
                let after = head_time.checked_add(SLOT_SECS)?;
                let missed = now
                    .saturating_sub(after)
                    .div_ceil(SLOT_SECS);
                let next = after.checked_add(missed.checked_mul(SLOT_SECS)?)?;
                let time = if maps.iter().any(|map| map.time == next) { next } else { after };
                maps.retain(|map| map.time == time);
                time
            }
            Cadence::Blocks { .. } => head_time,
        };
        let (answers, unread): (Vec<Accounts>, Vec<Unread>) = maps
            .into_iter()
            .map(|map| (map.accounts, map.unread))
            .unzip();
        (!answers.is_empty()).then_some(NextBlock { number, time, answers, unread })
    }
}

/// The next block's state: its number and time, and per answer, in the configured order of its
/// URL, the accounts it writes.
#[derive(Debug, Clone)]
pub(super) struct NextBlock {
    pub(super) number: u64,
    /// Unix seconds: the slot's start, or on [`Cadence::Blocks`] the head's second, the first
    /// the block may fall in.
    pub(super) time: u64,
    answers: Vec<Accounts>,
    /// Per answer, what its entries that could not be read whole may write.
    unread: Vec<Unread>,
}

/// What one listing's update writes: its own slots of its desk contract, by the slot rule
/// (`quote`), whose quote word the answer must write with a stamp the block fills, under the
/// head's desk epoch and on a desk the head has not stopped; and each price contract the listing
/// reads in the next block, which the same answer must write (`needs`). A listing's backup source
/// is not here: the fill reads the live source alone.
#[derive(Debug, Clone)]
pub(super) struct Wanted {
    pub quote: ListingSlots,
    /// Whether the listing's word may fill in the block after its landing: its carry life is set
    /// and its fence is not NONE. A stamp of the block before the map's then covers it too.
    pub carries: bool,
    pub needs: Vec<Address>,
}

/// Why a listing's slots were not taken.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum NotTaken {
    /// No answer writes its quote word: its maker sent no update for the block.
    NoEntry,
    /// Every answer that writes its quote word stamps a block the next block does not fill: an
    /// older one, or another. None has an entry left unread that may write it.
    Stale,
    /// The head's desk word has the desk stopped: no answer covers any listing of it.
    Stopped,
    /// Every answer that writes its quote word with a good stamp writes it under another desk
    /// epoch than the head's: a word of another epoch is empty.
    OtherEpoch,
    /// Some answer wrote a slot of the desk contract that is the front's alone (slots 0 to 3 or
    /// any slot outside the pairs' words), which covers none of the desk's listings, and no
    /// answer covered the listing.
    Foreign,
    /// Every answer that writes its quote word with a good stamp under the head's epoch names a
    /// word carried from the head block that the head does not hold (byte for byte, its firm word
    /// too where the firm bit is set): no landing in the next block writes a stamp of the head
    /// block.
    NotHeld,
    /// An answer's entries write a slot the listing owns, or a price contract it needs, with
    /// different values, which does not cover it, and no answer covered it.
    Conflict,
    /// An answer has an entry that could not be read whole and may write what the listing reads,
    /// and no answer covered it.
    Malformed,
    /// An answer with its maker's update does not write this account, a price contract the
    /// listing reads, and no answer covered it.
    Missing(Address),
    /// Slots of this account it would take are taken from another answer for an earlier listing.
    OtherAnswer(Address),
}

impl NotTaken {
    /// Whether the listing's word for the next block is still to come: no answer writes one, or
    /// only one of another block.
    pub(super) fn is_awaited(self) -> bool {
        matches!(self, Self::NoEntry | Self::Stale)
    }
}

/// What the listings taken hold of one account, and from which answer.
#[derive(Debug, Clone)]
enum Held {
    /// The whole account: every slot the answer writes, with its balance and nonce.
    Whole(usize),
    /// These slots, each from its answer, where that answer writes it.
    Slots(BTreeMap<B256, usize>),
}

impl Held {
    /// Whether taking `slots` of the account from `answer` (the whole account where `None`) would
    /// read a slot another answer's listing holds.
    fn clashes(&self, slots: Option<&BTreeSet<B256>>, answer: usize) -> bool {
        match (self, slots) {
            (Self::Whole(other), _) => *other != answer,
            (Self::Slots(held), None) => held
                .values()
                .any(|other| *other != answer),
            (Self::Slots(held), Some(slots)) => slots.iter().any(|slot| {
                held.get(slot)
                    .is_some_and(|other| *other != answer)
            }),
        }
    }
}

/// Where a listing was taken from: the answer, and the slots of its desk contract that are its own
/// there.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct TakenFrom {
    answer: usize,
    own: BTreeSet<B256>,
}

/// The state override of the listings taken, and per listing wanted where it was taken from.
#[derive(Debug, Clone)]
pub(super) struct Taken {
    pub state: Value,
    pub listings: Vec<Result<TakenFrom, NotTaken>>,
}

impl NextBlock {
    /// The state override the doors of `wanted` are asked under, and which of them it serves.
    ///
    /// Each listing's slots come from one answer: of those that cover it, as [`Self::covering`]
    /// says, the one with the newest quote word. It takes from that answer its own slots of its
    /// desk contract (its quote word, and its firm word where the quote word's firm bit is set) and
    /// each price contract it needs whole, so none of its slots mixes two answers. An
    /// answer whose slots an earlier listing took from another answer is passed over, and a
    /// listing left with none is not taken: listings sharing a desk contract have disjoint slots
    /// and are each taken from the answer that covers them, and ones sharing a price contract only
    /// from the same answer. No other account or slot of any answer is in the override: an answer
    /// cannot move a door's quote through the front, its pool, its tokens, the desk word or another
    /// listing's slots.
    pub(super) fn take<'a>(&self, wanted: impl IntoIterator<Item = &'a Wanted>) -> Taken {
        let mut held = BTreeMap::new();
        let listings = wanted
            .into_iter()
            .map(|wanted| {
                let quote = &wanted.quote;
                let mut clash = None;
                let from = self
                    .covering(wanted)?
                    .into_iter()
                    .map(|(answer, word)| TakenFrom { answer, own: quote.claims(&word) })
                    .find(|from| {
                        let clashing = takes_of(wanted, &from.own).find(|(account, slots)| {
                            held.get(account)
                                .is_some_and(|other: &Held| other.clashes(*slots, from.answer))
                        });
                        clash = clash.or_else(|| clashing.map(|(account, _)| account));
                        clashing.is_none()
                    })
                    .ok_or_else(|| NotTaken::OtherAnswer(clash.unwrap_or(quote.account)))?;
                hold(&mut held, wanted, &from);
                Ok(from)
            })
            .collect();
        Taken { state: self.state_of(&held), listings }
    }

    /// The state override of some of the listings one [`Self::take`] took, each from the answer it
    /// was taken from there: what that take's own override writes for them, and nothing else of it.
    pub(super) fn state_for(&self, taken: &[(Wanted, TakenFrom)]) -> Value {
        let mut held = BTreeMap::new();
        for (wanted, from) in taken {
            hold(&mut held, wanted, from);
        }
        self.state_of(&held)
    }

    /// The state override that writes what is `held`.
    fn state_of(&self, held: &BTreeMap<Address, Held>) -> Value {
        Value::Object(
            held.iter()
                .map(|(account, held)| {
                    let state = match held {
                        Held::Whole(answer) => self.answers[*answer][account].to_json(),
                        Held::Slots(slots) => AccountOverride {
                            state_diff: slots
                                .iter()
                                .filter_map(|(slot, answer)| {
                                    let word = self.answers[*answer]
                                        .get(account)?
                                        .state_diff
                                        .get(slot)?;
                                    Some((*slot, *word))
                                })
                                .collect(),
                            balance: None,
                            nonce: None,
                            conflicts: BTreeSet::new(),
                        }
                        .to_json(),
                    };
                    (account.to_string(), state)
                })
                .collect(),
        )
    }

    /// The answers covering `wanted`, each with its quote word, the newest word first and the
    /// configured order of the URLs between equals: a word stamped the next block before one
    /// carried from the head's, then the higher version, then the later maker time, which is how
    /// the desk contract orders two updates of one block ([`word_order`]). An answer covers it
    /// that, for the desk contract, writes no slot that is the front's alone, writes the listing's
    /// quote word with a stamp the next block fills ([`fills_at`]), under the head's desk epoch,
    /// and (where the stamp is the head block's, a word carried into the next block) equal to the
    /// head's own word, writes every price contract the listing needs, and writes no slot of these
    /// with two values. Each answer is judged alone: what is wrong with one rules out that one. An
    /// answer after the poll's merge window, [`Cadence::merge_window`], is not used, by this poll
    /// or the next. None covers a listing of a desk the head has stopped. The head's desk word is
    /// the reader's, read from the chain; a word's own bits never stand for it.
    fn covering(&self, wanted: &Wanted) -> Result<Vec<(usize, B256)>, NotTaken> {
        let quote = &wanted.quote;
        if quote.head.stopped {
            return Err(NotTaken::Stopped);
        }
        let (mut foreign, mut other_epoch, mut not_held, mut stale, mut malformed) =
            (false, false, false, false, false);
        let (mut missing, mut conflict) = (None, false);
        let mut covering = Vec::new();
        for (answer, accounts) in self.answers.iter().enumerate() {
            // An entry that could not be read whole may write anything of the accounts it names
            // (a desk word, a firm word, a price).
            if std::iter::once(&quote.account)
                .chain(&wanted.needs)
                .any(|account| self.unread[answer].may_write(account))
            {
                malformed = true;
                continue;
            }
            let Some(account) = accounts.get(&quote.account) else {
                continue;
            };
            if account
                .state_diff
                .keys()
                .any(|slot| !is_pair_slot(slot))
            {
                foreign = true;
                continue;
            }
            let Some(word) = account
                .state_diff
                .get(&quote.quote_slot)
            else {
                continue;
            };
            // Two of its entries write the slot with different values: the builder may place
            // either.
            let claims = quote.claims(word);
            if account
                .conflicts
                .iter()
                .any(|slot| claims.contains(slot))
            {
                conflict = true;
            } else if !fills_at(word, self.number, wanted.carries) {
                stale = true;
            } else if !quote.under_head_epoch(word) {
                other_epoch = true;
            } else if !quote.holds(word, account.state_diff.get(&quote.firm_slot), self.number) {
                not_held = true;
            } else if let Some(price) = wanted
                .needs
                .iter()
                .find(|price| !accounts.contains_key(*price))
            {
                missing = Some(*price);
            } else if wanted
                .needs
                .iter()
                .any(|price| !accounts[price].conflicts.is_empty())
            {
                conflict = true;
            } else {
                covering.push((answer, *word));
            }
        }
        if !covering.is_empty() {
            covering.sort_by_key(|(_, word)| std::cmp::Reverse(word_order(word, self.number)));
            return Ok(covering);
        }
        Err(if conflict {
            NotTaken::Conflict
        } else if let Some(price) = missing {
            NotTaken::Missing(price)
        } else if foreign {
            NotTaken::Foreign
        } else if other_epoch {
            NotTaken::OtherEpoch
        } else if not_held {
            NotTaken::NotHeld
        } else if malformed {
            NotTaken::Malformed
        } else if stale {
            NotTaken::Stale
        } else {
            NotTaken::NoEntry
        })
    }
}

/// Adds to `held` what a listing takes `from` its answer.
fn hold(held: &mut BTreeMap<Address, Held>, wanted: &Wanted, from: &TakenFrom) {
    let answer = from.answer;
    for (account, slots) in takes_of(wanted, &from.own) {
        let slots = slots.map(|slots| slots.iter().map(|slot| (*slot, answer)));
        match (held.get_mut(&account), slots) {
            (Some(Held::Whole(_)), _) => {}
            (Some(Held::Slots(taken)), Some(slots)) => taken.extend(slots),
            (_, None) => {
                held.insert(account, Held::Whole(answer));
            }
            (None, Some(slots)) => {
                held.insert(account, Held::Slots(slots.collect()));
            }
        }
    }
}

/// What `wanted` takes of the answer that covers it: its own slots `own` of its desk contract, and
/// each price contract it needs whole (`None`).
fn takes_of<'a>(
    wanted: &'a Wanted,
    own: &'a BTreeSet<B256>,
) -> impl Iterator<Item = (Address, Option<&'a BTreeSet<B256>>)> {
    let prices = wanted
        .needs
        .iter()
        .map(|account| (*account, None));
    std::iter::once((wanted.quote.account, Some(own))).chain(prices)
}

/// A JSON-RPC answer.
#[derive(Debug, Deserialize)]
struct Answer {
    #[serde(default)]
    result: Option<BTreeMap<String, Value>>,
    #[serde(default)]
    error: Option<Value>,
}

/// Reads the map from each of its URLs. Neither its `Debug` output nor its errors carry a URL,
/// which may carry a key: a log names it by its number, the first being 1.
#[derive(Clone, derive_more::Debug)]
pub(super) struct NextBlockReader {
    #[debug(skip)]
    pub(super) client: Client,
    #[debug(skip)]
    urls: Arc<[Url]>,
    /// By URL.
    waiting: Arc<[Mutex<Waiting>]>,
    /// How the chain spaces its blocks.
    pub(super) cadence: Cadence,
    warned: Arc<Warned>,
}

impl NextBlockReader {
    /// A reader of `urls`, each request given `timeout`, which the feed sets under its poll's own
    /// so that one URL that hangs does not fail the poll.
    #[cfg(test)]
    pub(super) fn new(urls: Vec<Url>, timeout: Duration) -> Result<Self, FeedError> {
        Self::new_in(urls, timeout, Cadence::Slots, "test")
    }

    /// The same on a chain spacing its blocks at `cadence`, where [`Cadence::Blocks`] gives a
    /// request no longer than [`BLOCKS_REQUEST_TIMEOUT`], naming itself `user_agent` to each URL.
    pub(super) fn new_in(
        urls: Vec<Url>,
        timeout: Duration,
        cadence: Cadence,
        user_agent: &str,
    ) -> Result<Self, FeedError> {
        // A redirect is not followed: a URL answers for itself, or the read of it fails.
        let client = Client::builder()
            .timeout(cadence.request_timeout(timeout))
            .user_agent(user_agent)
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|e| FeedError::InvalidInput(format!("Efficient PropAMM state client: {e}")))?;
        let waiting = urls
            .iter()
            .map(|_| Mutex::default())
            .collect();
        Ok(Self { client, urls: urls.into(), waiting, cadence, warned: Arc::default() })
    }

    /// Asks every URL for its map at once, and keeps each map in the configured order of its URL.
    /// One that answered an error is asked again once the time it named is over ([`Backoff`]).
    /// Once one URL has answered with a map carrying an entry, the others have the cadence's merge
    /// window ([`Cadence::merge_window`]) more to answer: a map with no entry it read, or with one
    /// that may write any account ([`Unread::Any`]), does not start the window, so it does not cut
    /// off a slower one carrying the updates, which has until its request times out. What answers
    /// after the window is not used. An answer that is not a map with a block number and a slot on
    /// the beacon grid is left out; the read fails where no URL answers with a map, and where every
    /// map that answers may write any account.
    pub(super) async fn read(&self) -> Result<StateMaps, FeedError> {
        // Each request runs in a task of its own: one the window cuts off still ends, so that its
        // connection is kept for the next read's.
        let now = Instant::now();
        let asked: Vec<usize> = (0..self.urls.len())
            .filter(|&i| {
                self.waiting(i)
                    .until
                    .is_none_or(|until| until <= now)
            })
            .collect();
        let mut pending: FuturesUnordered<_> = asked
            .iter()
            .map(|&i| {
                let reader = self.clone();
                let read = async move {
                    let answer = reader.read_one(i).await;
                    reader.log_answer(i, &answer);
                    answer
                };
                let answer = tokio::spawn(read.in_current_span());
                async move { (i, answer.await) }
            })
            .collect();
        // By URL, so in the configured order.
        let mut answers = BTreeMap::new();
        let mut window = None;
        loop {
            let next = match window {
                None => pending.next().await,
                Some(deadline) => tokio::time::timeout_at(deadline, pending.next())
                    .await
                    .unwrap_or_default(),
            };
            let Some((i, answer)) = next else {
                break;
            };
            let answer = answer.unwrap_or_else(|e| {
                Err(FeedError::Connection(format!("Efficient PropAMM state map: {e}")))
            });
            if matches!(&answer, Ok(map) if map.unread != Unread::Any && !map.accounts.is_empty()) {
                window.get_or_insert_with(|| Instant::now() + self.cadence.merge_window());
            }
            answers.insert(i, answer);
        }
        for i in asked
            .iter()
            .filter(|&i| !answers.contains_key(i))
        {
            debug!(url = i + 1, "state map not waited for past the merge window");
        }
        let (mut maps, mut failure) = (Vec::new(), None);
        for answer in answers.into_values() {
            match answer {
                Ok(map) => maps.push(map),
                Err(error) => {
                    failure.get_or_insert(error);
                }
            }
        }
        if maps
            .iter()
            .any(|map| map.unread != Unread::Any)
        {
            return Ok(StateMaps(maps));
        }
        let malformed = maps
            .into_iter()
            .find_map(|map| map.malformed);
        Err(match malformed {
            Some(reason) => FeedError::Parsing(format!(
                "Efficient PropAMM: every state map answered has an entry that does not read: \
                 {reason}"
            )),
            None => FeedError::Connection(format!(
                "Efficient PropAMM: no state URL answered with a map: {}",
                failure.map_or_else(
                    || "each is left alone for the time its last error named".to_string(),
                    |error| error.to_string()
                )
            )),
        })
    }

    /// Logs why URL `i` gave no map, or one with an entry that does not read, where it did: a
    /// warning where one is due ([`Warned`]), else at debug.
    fn log_answer(&self, i: usize, answer: &Result<Map, FeedError>) {
        let reason = match answer {
            Ok(map) => map.malformed.clone(),
            Err(error) => Some(error.to_string()),
        };
        let url = i + 1;
        match reason {
            Some(reason) if self.warned.due(Fault::StateUrl(url)) => {
                warn!(url, %reason, "state map not read");
            }
            Some(reason) => debug!(url, %reason, "state map not read"),
            None => {}
        }
    }

    fn waiting(&self, i: usize) -> MutexGuard<'_, Waiting> {
        self.waiting[i]
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// The map of URL `i`.
    async fn read_one(&self, i: usize) -> Result<Map, FeedError> {
        let url = &self.urls[i];
        let asked = Instant::now();
        let body = serde_json::json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": STATE_METHOD,
            "params": [],
        });
        let response = self
            .client
            .post(url.clone())
            .json(&body)
            .send()
            .await
            .map_err(|e| {
                FeedError::Connection(format!("Efficient PropAMM state map: {}", e.without_url()))
            })?;
        let status = response.status();
        if !status.is_success() {
            let mut waiting = self.waiting(i);
            if waiting.counts(asked) {
                let wait = waiting.backoff.wait_after(&response);
                waiting.until = Some(Instant::now() + wait);
            }
            return Err(FeedError::Connection(format!(
                "Efficient PropAMM state map: HTTP {status}"
            )));
        }
        {
            let mut waiting = self.waiting(i);
            if waiting.counts(asked) {
                waiting.backoff = Backoff::default();
                waiting.until = None;
            }
        }
        let body = capped_body(response, MAX_STATE_BODY, "Efficient PropAMM state map").await?;
        let answer: Answer = serde_json::from_slice(&body).map_err(|e| {
            FeedError::Parsing(format!(
                "Efficient PropAMM state map: {}",
                endpoint_text(e.to_string(), url, "<state url>")
            ))
        })?;
        if let Some(error) = answer.error {
            return Err(FeedError::Connection(format!(
                "Efficient PropAMM state map refused: {}",
                endpoint_text(error.to_string(), url, "<state url>")
            )));
        }
        let result = answer.result.ok_or_else(|| {
            FeedError::Parsing("Efficient PropAMM state map: no result".to_string())
        })?;
        let mut map = parse_map_in(result, self.cadence)?;
        map.malformed = map
            .malformed
            .map(|reason| endpoint_text(reason, url, "<state url>"));
        Ok(map)
    }
}

/// A map from a `/state` answer's result: its `blockNumber` (hex), its `slot` (a number, whose
/// start must be a Unix second) and every other key naming a `stateOverride` an entry; a key that
/// names none (a `timestamp`, say) is passed over. A slot's value, a balance and a nonce are read
/// as hex numbers, compact or padded, and forwarded re-encoded. The entries' accounts are gathered
/// per account: one answer may write an account from several entries, and where two writes of the
/// same slot (in two entries, or an account or slot named twice in one) differ, the first in key
/// order is kept and the slot is marked in conflict, which drops the listing that owns it.
/// Addresses and slot keys are normalised before they are compared; two spellings of one key stay
/// apart in the JSON and are compared, while byte-identical duplicate JSON keys collapse in the
/// JSON parse itself, the later value kept. An entry that cannot be read whole is left out, with
/// the first one's reason, and the answer covers no listing that reads an account such an entry
/// names, or none at all where one names no account that reads ([`Unread`]); another answer still
/// can. So what one venue writes amiss costs the listings of no other.
#[cfg(test)]
fn parse_map(result: BTreeMap<String, Value>) -> Result<Map, FeedError> {
    parse_map_in(result, Cadence::Slots)
}

/// [`parse_map`] at `cadence`: on [`Cadence::Blocks`] no `slot` is read (one given is passed
/// over), the map's block's time coming from the head it follows
/// ([`StateMaps::for_block_after_in`]).
fn parse_map_in(mut result: BTreeMap<String, Value>, cadence: Cadence) -> Result<Map, FeedError> {
    let number = result
        .remove("blockNumber")
        .and_then(|number| serde_json::from_value::<U64>(number).ok())
        .ok_or_else(|| {
            FeedError::Parsing("Efficient PropAMM state map: no hex blockNumber".to_string())
        })?;
    let slot = result.remove("slot");
    let time = match cadence {
        Cadence::Slots => slot
            .and_then(|slot| slot.as_u64())
            .and_then(|slot| {
                slot.checked_mul(SLOT_SECS)?
                    .checked_add(BEACON_GENESIS)
            })
            .ok_or_else(|| {
                FeedError::Parsing(
                    "Efficient PropAMM state map: no slot on the beacon grid".to_string(),
                )
            })?,
        Cadence::Blocks { .. } => 0,
    };
    let mut accounts = Accounts::new();
    let mut malformed = None;
    let mut unread = Unread::Accounts(BTreeSet::new());
    for (key, entry) in result {
        // Only an object naming a `stateOverride` is an entry: any other key of the answer (a
        // `timestamp`, say) writes nothing and is passed over.
        if entry.get("stateOverride").is_none() {
            continue;
        }
        let read = Entry::deserialize(&entry)
            .map_err(|e| e.to_string())
            .and_then(|parsed| Ok((numbers(&parsed)?, parsed)));
        let (numbers, parsed) = match read {
            Ok(read) => read,
            Err(reason) => {
                malformed.get_or_insert_with(|| format!("{key}: {reason}"));
                unread.add(&entry);
                continue;
            }
        };
        for ((address, state), (balance, nonce)) in parsed
            .state_override
            .into_iter()
            .zip(numbers)
        {
            if state.state_diff.is_empty() {
                continue;
            }
            let account = accounts
                .entry(address)
                .or_insert_with(|| AccountOverride {
                    state_diff: BTreeMap::new(),
                    balance: None,
                    nonce: None,
                    conflicts: BTreeSet::new(),
                });
            for (slot, Word(value)) in state.state_diff {
                match account.state_diff.entry(slot) {
                    std::collections::btree_map::Entry::Vacant(vacant) => {
                        vacant.insert(value);
                    }
                    std::collections::btree_map::Entry::Occupied(held) => {
                        if *held.get() != value {
                            account.conflicts.insert(slot);
                        }
                    }
                }
            }
            account.balance = account.balance.or(balance);
            account.nonce = account.nonce.or(nonce);
        }
    }
    Ok(Map { number: number.to(), time, accounts, malformed, unread })
}

/// An account's balance and nonce, where an entry gives them.
type BalanceAndNonce = (Option<U256>, Option<u64>);

/// Each account's balance and nonce where an entry gives them, in the entry's order. Fails where
/// one given is not a hex number, a nonce one of 64 bits.
fn numbers(entry: &Entry) -> Result<Vec<BalanceAndNonce>, String> {
    entry
        .state_override
        .iter()
        .map(|(account, state)| {
            let balance = given(state.balance.as_deref())
                .map(hex_number)
                .transpose()
                .map_err(|e| format!("{account}'s balance: {e}"))?;
            let nonce = given(state.nonce.as_deref())
                .map(|nonce| u64::try_from(hex_number(nonce)?).map_err(|e| format!("{nonce}: {e}")))
                .transpose()
                .map_err(|e| format!("{account}'s nonce: {e}"))?;
            Ok((balance, nonce))
        })
        .collect()
}

/// A value the map gives, where it is not empty.
fn given(value: Option<&str>) -> Option<&str> {
    value.filter(|value| !value.is_empty())
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    use tokio::{
        io::{AsyncWriteExt, BufReader},
        net::TcpListener,
        sync::Notify,
    };

    use super::*;
    use crate::{
        pamm::protocols::efficient_prop::{
            slots::DeskHead,
            test_support::{quote_word, Logs, FIRM_BASE, QUOTE_BASE, VECTOR_WORDS},
        },
        snapshot_feed::http::test_support::{
            read_body, spawn_http_server, MockHttpServer, MockResponse,
        },
    };

    /// The head the tests' maps are for the block after, and its time, a slot before slot 1,000's.
    const HEAD: u64 = 9;
    const HEAD_TIME: u64 = BEACON_GENESIS + SLOT_SECS * 999;

    /// The key of pair 0's quote word.
    fn quote_key() -> String {
        B256::from(U256::from(QUOTE_BASE)).to_string()
    }

    /// A quote word of desk epoch 0 stamped with block `number`, `value` in its mantissa bits to
    /// tell answers apart.
    fn stamped(value: u8, number: u64) -> B256 {
        B256::from(
            U256::from_be_bytes(quote_word(number, 0, false, false).0) |
                (U256::from(value) << 64usize),
        )
    }

    /// A map for block `number` at slot 1,000, an entry per `(key, account, value)` writing the
    /// account's pair 0 quote word, `value` stamped with that block (a price contract's account
    /// is written at the same key: its slots are taken whole).
    fn map(number: u64, entries: &[(&str, Address, u8)]) -> Value {
        let mut map = serde_json::Map::new();
        map.insert("blockNumber".into(), Value::from(format!("{number:#x}")));
        map.insert("slot".into(), Value::from(1_000u64));
        for (key, account, value) in entries {
            map.insert(
                (*key).to_string(),
                serde_json::json!({ "stateOverride": { account.to_string(): {
                    "stateDiff": { quote_key(): stamped(*value, number).to_string() },
                    "balance": "0x1",
                    "nonce": "0x2",
                }}}),
            );
        }
        Value::Object(map)
    }

    fn parsed(value: Value) -> Map {
        parse_map(serde_json::from_value(value).unwrap()).unwrap()
    }

    fn next_block(maps: Vec<Value>) -> NextBlock {
        StateMaps(maps.into_iter().map(parsed).collect())
            .for_block_after(HEAD, HEAD_TIME)
            .unwrap()
    }

    /// A listing at word index `i` of the desk contract `desk`, the head's desk word at epoch
    /// `epoch`, stopped or not, the head holding no word of the pair, reading no price contract.
    fn pair(desk: Address, i: u8, epoch: u32, stopped: bool) -> Wanted {
        pair_holding(desk, i, epoch, stopped, (B256::ZERO, B256::ZERO))
    }

    /// As [`pair`], the head holding the pair's quote and firm words `head`.
    fn pair_holding(desk: Address, i: u8, epoch: u32, stopped: bool, head: (B256, B256)) -> Wanted {
        Wanted {
            quote: ListingSlots {
                account: desk,
                quote_slot: B256::from(U256::from(QUOTE_BASE + u64::from(i))),
                firm_slot: B256::from(U256::from(FIRM_BASE + u64::from(i))),
                head: DeskHead { epoch, stopped },
                head_quote: head.0,
                head_firm: head.1,
            },
            carries: false,
            needs: Vec::new(),
        }
    }

    /// A listing at word index 0 of `cell`, its desk at epoch 0 and running.
    fn quote_contract(cell: Address) -> Wanted {
        pair(cell, 0, 0, false)
    }

    /// A part of the URL shorter than a key, and a host of one word, are left in what the endpoint
    /// wrote, which may hold them by chance; a key is hidden whole, whatever part stands in it.
    #[rstest::rstest]
    #[case::a_short_password("https://token_key:x@node.example/", "execution reverted: 0x08c3")]
    #[case::a_short_user_name(
        "https://api:secret_key@node.example/",
        "capital: execution reverted"
    )]
    #[case::a_host_of_one_word("http://execution:8545/secret_key", "execution reverted")]
    #[case::a_user_name_inside_a_key(
        "https://ab:secret_key@node.example/v1/abcdef123456",
        "POST /v1/<url>"
    )]
    fn an_endpoints_text_hides_whole_keys_alone(#[case] url: &str, #[case] expected: &str) {
        let wrote = expected.replace("<url>", "abcdef123456");

        assert_eq!(endpoint_text(wrote, &Url::parse(url).unwrap(), "<url>"), expected);
    }

    /// Only the maps for the block after the head are kept, whatever their order: a map behind it,
    /// or one ahead of it, as one URL's glitch or a map of another chain would be, is not used,
    /// and the others still are.
    #[test]
    fn only_the_maps_for_the_block_after_the_head_are_used() {
        let (a, b) = (Address::repeat_byte(0xa), Address::repeat_byte(0xb));
        let behind = parsed(map(HEAD, &[("old", a, 9)]));
        let ahead = parsed(map(HEAD + 1_000_000, &[("far", a, 7)]));
        let next = parsed(map(HEAD + 1, &[("desk-a", a, 1), ("desk-b", b, 1)]));

        let next = StateMaps(vec![behind, ahead, next])
            .for_block_after(HEAD, HEAD_TIME)
            .unwrap();

        assert_eq!(next.number, HEAD + 1);
        assert_eq!(next.time, BEACON_GENESIS + SLOT_SECS * 1_000);
        let taken = next.take(&[quote_contract(a), quote_contract(b)]);
        assert_eq!(served(&taken), [Ok(()), Ok(())]);
        assert_eq!(
            taken.state[a.to_string()]["stateDiff"][quote_key()],
            stamped(1, HEAD + 1).to_string()
        );
        assert!(taken.state[a.to_string()]
            .get("balance")
            .is_none());
    }

    /// A map whose slot is not the one right after the head's is not used: one at or before the
    /// head's slot, and one a slot or more later (a missed slot, or a map ahead of the wall
    /// clock). Nor is one for a head whose time is between two slots.
    #[rstest::rstest]
    #[case::at_the_heads_time(999)]
    #[case::before_it(998)]
    #[case::a_slot_late(1_001)]
    #[case::two_slots_late(1_002)]
    fn a_map_not_at_the_slot_after_the_heads_is_not_used(#[case] slot: u64) {
        let mut value = map(HEAD + 1, &[("desk", Address::repeat_byte(1), 1)]);
        value["slot"] = Value::from(slot);

        assert!(StateMaps(vec![parsed(value)])
            .for_block_after(HEAD, HEAD_TIME)
            .is_none());
        assert!(StateMaps(vec![parsed(map(HEAD + 1, &[]))])
            .for_block_after(HEAD, HEAD_TIME + 1)
            .is_none());
    }

    /// A map without its block, or whose slot has no Unix second, is no map; an entry that does
    /// not parse is left out and the rest kept.
    #[test]
    fn a_map_needs_its_block_and_slot_and_drops_bad_entries() {
        let mut no_slot = map(10, &[]);
        no_slot
            .as_object_mut()
            .unwrap()
            .remove("slot");
        let mut past_the_clock = map(10, &[]);
        past_the_clock["slot"] = Value::from(u64::MAX / SLOT_SECS);
        let mut no_block = map(10, &[]);
        no_block
            .as_object_mut()
            .unwrap()
            .remove("blockNumber");
        let good = Address::repeat_byte(1);
        let mut bad = map(10, &[("good", good, 1)]);
        bad.as_object_mut()
            .unwrap()
            .insert("bad".into(), serde_json::json!({ "stateOverride": { "0x01": {} } }));

        for value in [no_slot, past_the_clock, no_block] {
            assert!(parse_map(serde_json::from_value(value).unwrap()).is_err());
        }
        assert_eq!(
            parsed(bad)
                .accounts
                .keys()
                .collect::<Vec<_>>(),
            [&good]
        );
    }

    /// Two URLs carry the same quote contract's update under different keys: the first URL's
    /// write is taken, whatever the keys.
    #[test]
    fn the_first_urls_answer_wins_whatever_the_keys() {
        let cell = Address::repeat_byte(0xd);
        let first = map(HEAD + 1, &[("zz-update", cell, 2)]);
        let second = map(HEAD + 1, &[("aa-update", cell, 1)]);

        let taken = next_block(vec![first, second]).take(&[quote_contract(cell)]);

        assert_eq!(
            taken.state[cell.to_string()]["stateDiff"][quote_key()],
            stamped(2, HEAD + 1).to_string()
        );
    }

    /// A price contract is never mixed from two answers: the first URL writes its slots 0 and 4,
    /// the second slots 0 and 5, and the override is the first's whole.
    #[test]
    fn one_price_contract_is_never_mixed_from_two_answers() {
        let (cell, price) = (Address::repeat_byte(0xd), Address::repeat_byte(0x5));
        let entry = |key: &str, account: Address, value: u8, extra: u8| {
            (
                key.to_string(),
                serde_json::json!({ "stateOverride": { account.to_string(): { "stateDiff": {
                    quote_key(): stamped(value, HEAD + 1).to_string(),
                    B256::from(U256::from(extra)).to_string(): B256::repeat_byte(value).to_string(),
                }}}}),
            )
        };
        let answer = |value: u8, extra: u8| {
            let mut map = serde_json::Map::new();
            map.insert("blockNumber".into(), Value::from(format!("{:#x}", HEAD + 1)));
            map.insert("slot".into(), Value::from(1_000u64));
            let (key, cell_entry) = entry("a-cell", cell, value, 0);
            map.insert(key, cell_entry);
            let (key, price_entry) = entry("b-price", price, value, extra);
            map.insert(key, price_entry);
            Value::Object(map)
        };
        // The cell entry also writes slot 0, which the helper keys as the extra: strip it.
        let strip = |mut map: Value| {
            let diff = map["a-cell"]["stateOverride"][cell.to_string()]["stateDiff"]
                .as_object_mut()
                .unwrap();
            diff.remove(&B256::ZERO.to_string());
            map
        };
        let (first, second) = (strip(answer(2, 4)), strip(answer(1, 5)));
        let wanted = Wanted { needs: vec![price], ..quote_contract(cell) };

        let taken = next_block(vec![first, second]).take(&[wanted]);

        assert_eq!(served(&taken), [Ok(())]);
        let diff = taken.state[price.to_string()]["stateDiff"]
            .as_object()
            .unwrap();
        assert_eq!(diff.len(), 2);
        assert_eq!(diff[&quote_key()], stamped(2, HEAD + 1).to_string());
        assert_eq!(
            diff[&B256::from(U256::from(4u8)).to_string()],
            B256::repeat_byte(2).to_string()
        );
    }

    /// A listing's quote contract and the price contract it reads come from one answer: one that
    /// leaves the price contract out does not cover the listing, and a later one that writes both
    /// does, with its own quote word.
    #[test]
    fn a_listing_reading_a_price_contract_needs_it_in_the_same_answer() {
        let (cell, price) = (Address::repeat_byte(0xd), Address::repeat_byte(0x5));
        let first = map(HEAD + 1, &[("cell", cell, 1)]);
        let second = map(HEAD + 1, &[("cell", cell, 2), ("price", price, 2)]);
        let wanted = Wanted { needs: vec![price], ..quote_contract(cell) };

        let taken = next_block(vec![first.clone()]).take(std::slice::from_ref(&wanted));
        assert_eq!(served(&taken), [Err(NotTaken::Missing(price))]);
        assert_eq!(taken.state, serde_json::json!({}));

        for answers in [vec![first.clone(), second.clone()], vec![second, first]] {
            let taken = next_block(answers).take(std::slice::from_ref(&wanted));
            assert_eq!(served(&taken), [Ok(())]);
            for account in [cell, price] {
                assert_eq!(
                    taken.state[account.to_string()]["stateDiff"][quote_key()],
                    stamped(2, HEAD + 1).to_string()
                );
            }
        }
    }

    /// Only the accounts of the listings taken are in the override: another account an answer
    /// writes (the front, a pool, a token, a source the listing does not read) is not, and a price
    /// contract the listing needs is.
    #[test]
    fn only_the_listings_accounts_are_overridden() {
        let (cell, needed, front, other_source) = (
            Address::repeat_byte(0xd),
            Address::repeat_byte(0xb),
            Address::repeat_byte(0xf),
            Address::repeat_byte(0xe),
        );
        let answer = map(
            HEAD + 1,
            &[
                ("cell", cell, 1),
                ("price", needed, 1),
                ("front", front, 1),
                ("other", other_source, 1),
            ],
        );
        let wanted = Wanted { needs: vec![needed], ..quote_contract(cell) };

        let taken = next_block(vec![answer]).take(&[wanted]);

        let accounts: BTreeSet<Address> = taken
            .state
            .as_object()
            .unwrap()
            .keys()
            .map(|account| account.parse().unwrap())
            .collect();
        assert_eq!(accounts, BTreeSet::from([cell, needed]));
    }

    /// No answer writes the quote contract: not taken. Two listings sharing a price contract
    /// whose quote contracts come from different answers: the second is not taken, so the shared
    /// account is never two answers'.
    #[test]
    fn a_listing_is_not_taken_without_its_entry_or_against_an_earlier_one() {
        let (one, two, price) =
            (Address::repeat_byte(1), Address::repeat_byte(2), Address::repeat_byte(5));
        let first = map(HEAD + 1, &[("one", one, 1), ("price", price, 1)]);
        let second = map(HEAD + 1, &[("two", two, 2), ("price", price, 2)]);
        let nobody = Address::repeat_byte(9);

        let taken = next_block(vec![first, second]).take(&[
            Wanted { needs: vec![price], ..quote_contract(one) },
            Wanted { needs: vec![price], ..quote_contract(two) },
            quote_contract(nobody),
        ]);

        assert_eq!(
            served(&taken),
            [Ok(()), Err(NotTaken::OtherAnswer(price)), Err(NotTaken::NoEntry)]
        );
        assert!(taken
            .state
            .get(two.to_string())
            .is_none());
    }

    /// A price contract is taken whole with its balance and nonce, an empty one not overridden
    /// rather than set to zero; a desk contract's override carries neither.
    #[test]
    fn an_empty_balance_is_not_overridden() {
        let (cell, price) = (Address::repeat_byte(1), Address::repeat_byte(5));
        let mut value = map(HEAD + 1, &[("desk", cell, 1), ("price", price, 1)]);
        value["price"]["stateOverride"][price.to_string()]["balance"] = Value::from("");
        let wanted = Wanted { needs: vec![price], ..quote_contract(cell) };

        let taken = next_block(vec![value]).take(&[wanted]);

        let state = taken.state[price.to_string()]
            .as_object()
            .unwrap();
        assert!(!state.contains_key("balance"));
        assert_eq!(state["nonce"], "0x2");
        assert!(taken.state[cell.to_string()]
            .get("nonce")
            .is_none());
    }

    /// A key of the answer that names no `stateOverride` is not an entry, and costs the answer
    /// nothing: the builder's own sample carries a `timestamp`.
    #[test]
    fn a_key_that_is_no_entry_is_passed_over() {
        let cell = Address::repeat_byte(1);
        let mut value = map(HEAD + 1, &[("desk", cell, 1)]);
        value["timestamp"] = Value::from(1_792_115_920_127_487_452u64);
        value["venues"] = serde_json::json!([]);
        value["note"] = serde_json::json!({ "maker": "none" });

        let taken = next_block(vec![value]).take(&[quote_contract(cell)]);

        assert_eq!(served(&taken), [Ok(())]);
    }

    /// A slot's value, a balance and a nonce are read as hex numbers however they are padded, and
    /// reach the node as a 32-byte word and two compact quantities.
    #[test]
    fn numbers_are_forwarded_re_encoded() {
        let (cell, price) = (Address::repeat_byte(1), Address::repeat_byte(5));
        let mut value = map(HEAD + 1, &[("desk", cell, 1), ("price", price, 1)]);
        let account = &mut value["price"]["stateOverride"][price.to_string()];
        account["stateDiff"][quote_key()] = Value::from("0x1");
        account["balance"] = Value::from("0x0003e8");
        account["nonce"] = Value::from("0x01");
        let wanted = Wanted { needs: vec![price], ..quote_contract(cell) };

        let taken = next_block(vec![value]).take(&[wanted]);

        assert_eq!(served(&taken), [Ok(())]);
        let state = &taken.state[price.to_string()];
        assert_eq!(state["stateDiff"][quote_key()], B256::with_last_byte(1).to_string());
        assert_eq!(state["balance"], "0x3e8");
        assert_eq!(state["nonce"], "0x1");
    }

    /// A number with no `0x`, one over its width and one that is not hex leave their entry out,
    /// which costs the listings reading an account it names and no other.
    #[rstest::rstest]
    #[case::a_decimal_balance("balance", "1000")]
    #[case::a_nonce_over_64_bits("nonce", "0x10000000000000000")]
    #[case::a_bare_prefix("balance", "0x")]
    fn a_number_that_does_not_read_marks_the_answer_malformed(
        #[case] field: &str,
        #[case] text: &str,
    ) {
        let (cell, price) = (Address::repeat_byte(1), Address::repeat_byte(5));
        let mut value = map(HEAD + 1, &[("desk", cell, 1), ("price", price, 1)]);
        value["price"]["stateOverride"][price.to_string()][field] = Value::from(text);

        let reads_no_price = quote_contract(cell);
        let reads_it = Wanted { needs: vec![price], ..reads_no_price.clone() };
        let taken = next_block(vec![value]).take(&[reads_no_price, reads_it]);

        assert_eq!(served(&taken), [Ok(()), Err(NotTaken::Malformed)]);
    }

    /// An answer over the cap is not read, and a URL that hangs past the reader's timeout costs
    /// the read that long and no more: the other URL's map is served.
    #[tokio::test]
    async fn a_large_or_a_hung_answer_does_not_hold_the_read() {
        let answer =
            |value: Value| serde_json::json!({ "jsonrpc": "2.0", "id": 1, "result": value });
        let good = map(HEAD + 1, &[("desk", Address::repeat_byte(1), 1)]);
        let mut large = good.clone();
        large["pad"] = Value::from("0".repeat(MAX_STATE_BODY));
        let (good, large) = (answer(good).to_string(), answer(large).to_string());
        let served = good.clone();
        let hung = spawn_http_server(move |_| {
            Some(MockResponse {
                status: "200 OK",
                body: served.clone(),
                delay: Duration::from_secs(30),
            })
        })
        .await;
        let large = spawn_http_server(move |_| Some(("200 OK", large.clone()))).await;
        let good = spawn_http_server(move |_| Some(("200 OK", good.clone()))).await;
        let urls = [&hung, &large, &good]
            .map(|server| Url::parse(&server.url()).unwrap())
            .to_vec();
        let reader = NextBlockReader::new(urls, Duration::from_millis(300)).unwrap();

        let started = std::time::Instant::now();
        let maps = reader.read().await.unwrap();

        assert_eq!(maps.0.len(), 1);
        assert!(started.elapsed() < Duration::from_secs(2), "{:?}", started.elapsed());
    }

    /// A redirect is not followed: it is a failed read, and the server it names gets no request.
    #[tokio::test]
    async fn a_redirected_state_url_is_a_failed_read() {
        let good = map(HEAD + 1, &[("desk", Address::repeat_byte(1), 1)]);
        let good = serde_json::json!({ "jsonrpc": "2.0", "id": 1, "result": good }).to_string();
        let target = spawn_http_server(move |_| Some(("200 OK", good.clone()))).await;
        // The mock server writes its status line as given, so a header may follow it.
        let status: &'static str =
            format!("307 Temporary Redirect\r\nLocation: {}", target.url()).leak();
        let redirect = spawn_http_server(move |_| Some((status, String::new()))).await;
        let urls = vec![Url::parse(&redirect.url()).unwrap()];
        let reader = NextBlockReader::new(urls, Duration::from_secs(2)).unwrap();

        let error = reader.read().await.unwrap_err();

        assert!(
            matches!(&error, FeedError::Connection(message) if message.contains("HTTP 307")),
            "{error}"
        );
        assert_eq!(redirect.request_count(), 1);
        assert_eq!(target.request_count(), 0);
    }

    /// A URL that answered an error is asked again once the time its `Retry-After` names is over,
    /// and where it names none after a second, then after twice as long for each error more, up to
    /// 30 s. The other URLs are asked meanwhile, and an answer ends the count.
    #[rstest::rstest]
    #[case::the_time_named("429 Too Many Requests\r\nRetry-After: 7", [7, 7, 7, 7, 7, 7, 7])]
    #[case::a_time_past_the_longest("503 Service Unavailable\r\nRetry-After: 86400", [300; 7])]
    #[case::no_time("503 Service Unavailable", [1, 2, 4, 8, 16, 30, 30])]
    #[case::a_date("429 Too Many Requests\r\nRetry-After: Fri, 1 Jan 2027 00:00:00 GMT", [1, 2, 4, 8, 16, 30, 30])]
    #[tokio::test]
    async fn a_url_that_answers_an_error_is_left_alone_for_the_time_it_names(
        #[case] status: &'static str,
        #[case] waits: [u64; 7],
    ) {
        let map = map(NEXT, &[("desk", DESK, 1)]);
        let good = serde_json::json!({ "jsonrpc": "2.0", "id": 1, "result": map }).to_string();
        let well = Arc::new(AtomicBool::new(false));
        let served = Arc::clone(&well);
        let refusing = spawn_http_server(move |_| {
            Some(if served.load(Ordering::Relaxed) {
                ("200 OK", good.clone())
            } else {
                (status, String::new())
            })
        })
        .await;
        let other = state_server(&map, Duration::ZERO).await;
        let reader = reader_of(&[&refusing, &other]);
        let left = || {
            let until = reader.waiting(0).until.unwrap();
            until.saturating_duration_since(Instant::now())
        };

        for (error, wait) in waits.into_iter().enumerate() {
            assert_eq!(reader.read().await.unwrap().0.len(), 1);
            let wait = Duration::from_secs(wait);
            assert!(left() <= wait && left() > wait - Duration::from_secs(1), "{:?}", left());
            // Not asked again before that.
            assert_eq!(reader.read().await.unwrap().0.len(), 1);
            assert_eq!(refusing.request_count(), error + 1);
            reader.waiting(0).until = Some(Instant::now());
        }
        assert_eq!(other.request_count(), 2 * waits.len());

        well.store(true, Ordering::Relaxed);
        assert_eq!(reader.read().await.unwrap().0.len(), 2);
        assert!(reader.waiting(0).until.is_none());
        assert_eq!(reader.waiting(0).backoff.0, 0);
    }

    /// Several requests under way at once that a URL answers with errors make one wait of it.
    #[tokio::test]
    async fn errors_to_requests_under_way_together_are_one_wait() {
        let refusing =
            spawn_http_server(|_| Some(("503 Service Unavailable", String::new()))).await;
        let reader = reader_of(&[&refusing]);

        let (one, two, three) =
            tokio::join!(reader.read_one(0), reader.read_one(0), reader.read_one(0));

        assert!(one.is_err() && two.is_err() && three.is_err());
        assert_eq!(refusing.request_count(), 3);
        assert_eq!(reader.waiting(0).backoff.0, 1);
    }

    /// Of two requests under way at once the later one's answer stands, whichever comes first: an
    /// earlier one's good answer ends no wait it asked for, and an earlier one's error begins none
    /// once it was good.
    #[rstest::rstest]
    #[case::good_then_refused(["200 OK", "429 Too Many Requests\r\nRetry-After: 60"], true)]
    #[case::refused_then_good(["503 Service Unavailable\r\nRetry-After: 300", "200 OK"], false)]
    #[tokio::test]
    async fn an_earlier_requests_answer_does_not_undo_a_later_ones(
        #[case] statuses: [&'static str; 2],
        #[case] waits: bool,
    ) {
        let good = result(&map(NEXT, &[("desk", DESK, 1)]));
        let asked = AtomicUsize::new(0);
        let url = spawn_http_server(move |_| {
            let nth = asked.fetch_add(1, Ordering::Relaxed);
            Some(MockResponse {
                status: statuses[nth],
                body: good.clone(),
                delay: Duration::from_millis([400, 0][nth]),
            })
        })
        .await;
        let reader = reader_of(&[&url]);

        let later = async {
            tokio::time::sleep(Duration::from_millis(100)).await;
            reader.read_one(0).await
        };
        let answers = tokio::join!(reader.read_one(0), later);

        assert_eq!(
            [answers.0.is_ok(), answers.1.is_ok()],
            statuses.map(|status| status == "200 OK")
        );
        assert_eq!(reader.waiting(0).until.is_some(), waits);
    }

    /// An answer that announces no length is read no further than the cap.
    #[tokio::test]
    async fn an_answer_that_streams_past_the_cap_is_not_read() {
        // The mock server writes its status line as given, so a header may follow it: under this
        // one the body ends with the connection, whatever length is announced beside it.
        let server = spawn_http_server(|_| {
            Some(("200 OK\r\nTransfer-Encoding: identity", "0".repeat(MAX_STATE_BODY + 1)))
        })
        .await;

        let error = reader_of(&[&server])
            .read()
            .await
            .unwrap_err();

        assert!(
            error
                .to_string()
                .contains("over 4194304 bytes"),
            "{error}"
        );
    }

    /// A `/state` server answering `map` after `delay`.
    async fn state_server(map: &Value, delay: Duration) -> MockHttpServer {
        let body = result(map);
        spawn_http_server(move |_| {
            Some(MockResponse { status: "200 OK", body: body.clone(), delay })
        })
        .await
    }

    /// A JSON-RPC answer whose result is `map`.
    fn result(map: &Value) -> String {
        serde_json::json!({ "jsonrpc": "2.0", "id": 1, "result": map }).to_string()
    }

    /// A map for the block after the head that writes a listing's word, and has an entry beside it
    /// that cannot be read, nor what accounts it writes.
    fn malformed_map() -> Value {
        let mut map = map(NEXT, &[("desk", DESK, 1)]);
        map["other"] = malformed_entries().remove(4);
        map
    }

    /// The most a read in the tests below may take: none waits for it.
    const LONG: Duration = Duration::from_secs(20);

    fn reader_of(servers: &[&MockHttpServer]) -> NextBlockReader {
        let urls = servers
            .iter()
            .map(|server| Url::parse(&server.url()).unwrap())
            .collect();
        NextBlockReader::new(urls, LONG).unwrap()
    }

    /// A map with an entry that cannot be read covers no listing, so however soon it answers it
    /// does not cut off a slower one carrying the updates.
    #[tokio::test]
    async fn a_malformed_map_does_not_cut_off_a_slower_one() {
        let malformed = state_server(&malformed_map(), Duration::ZERO).await;
        let slower = state_server(&map(NEXT, &[("desk", DESK, 1)]), 2 * MERGE_WINDOW).await;

        let maps = reader_of(&[&malformed, &slower])
            .read()
            .await
            .unwrap();

        assert_eq!(maps.0.len(), 2);
    }

    /// Where every map that answered has an entry that cannot be read, the read fails and names
    /// it, whatever the other URLs failed with.
    #[tokio::test]
    async fn a_read_of_malformed_maps_alone_fails() {
        let failing =
            spawn_http_server(|_| Some(("500 Internal Server Error", String::new()))).await;
        let malformed = state_server(&malformed_map(), Duration::ZERO).await;

        let error = reader_of(&[&failing, &malformed])
            .read()
            .await
            .unwrap_err();

        assert!(
            matches!(&error, FeedError::Parsing(message) if message.contains("other")
                && message.contains("not an object")),
            "{error}"
        );
    }

    /// A URL that fails, or whose map has an entry that cannot be read, is warned of when it starts
    /// to and not at every read, nor each time it starts to again.
    #[rstest::rstest]
    #[case::a_failed_read("500 Internal Server Error")]
    #[case::a_malformed_map("200 OK")]
    #[tokio::test]
    async fn a_failing_url_is_warned_of_once(#[case] status: &'static str) {
        let fails = Arc::new(AtomicBool::new(true));
        let failing = Arc::clone(&fails);
        let malformed = result(&malformed_map());
        let good = result(&map(NEXT, &[("desk", DESK, 1)]));
        let server = spawn_http_server(move |_| {
            Some(if failing.load(Ordering::SeqCst) {
                (status, malformed.clone())
            } else {
                ("200 OK", good.clone())
            })
        })
        .await;
        let reader = reader_of(&[&server]);
        let logs = Logs::default();
        let _logging = logs.warnings();

        for _ in 0..3 {
            fails.store(true, Ordering::SeqCst);
            for _ in 0..2 {
                reader.read().await.unwrap_err();
                reader.waiting(0).until = None;
            }
            fails.store(false, Ordering::SeqCst);
            reader.read().await.unwrap();
        }

        assert_eq!(logs.count("state map not read"), 1);
    }

    /// What an endpoint writes reaches an error cut to some 200 characters and without any part of
    /// the URL it repeats, which may be a key: its refusal, a result of the wrong type and an entry
    /// that cannot be read.
    #[rstest::rstest]
    #[case::a_refusal(
        |text: String| serde_json::json!({ "error": { "code": -32000, "message": text } }),
        "-32000"
    )]
    #[case::a_result_of_the_wrong_type(
        |text: String| serde_json::json!({ "result": text }),
        "invalid type"
    )]
    #[case::an_entry(
        |text: String| {
            let mut map = map(NEXT, &[]);
            map["entry"] = serde_json::json!({ "stateOverride": text });
            serde_json::json!({ "result": map })
        },
        "entry"
    )]
    #[tokio::test]
    async fn an_endpoints_own_text_is_cut_and_names_no_part_of_the_url(
        #[case] answer: fn(String) -> Value,
        #[case] kept: &str,
    ) {
        let server = spawn_http_server(move |request| {
            let text = format!(
                "{} user_key password_key path_key query_key{}",
                request.target,
                "x".repeat(10_000)
            );
            Some(("200 OK", answer(text).to_string()))
        })
        .await;
        let mut url = Url::parse(&server.url()).unwrap();
        url.set_username("user_key").unwrap();
        url.set_password(Some("password_key"))
            .unwrap();
        url.set_path("/v1/path_key/state");
        url.set_query(Some("apikey=query_key"));
        let reader = NextBlockReader::new(vec![url], LONG).unwrap();

        let error = reader
            .read()
            .await
            .unwrap_err()
            .to_string();

        assert!(error.contains(kept), "{error}");
        assert!(!error.contains("_key"), "{error}");
        assert!(error.chars().count() < 400, "{error}");
    }

    /// A `/state` server that keeps its first connection open, and holds the first answer there
    /// until `release` is notified; every other connection it closes after one answer. Its URL, and
    /// how many requests its first connection brought.
    async fn kept_alive_state_server(map: &Value, release: Arc<Notify>) -> (Url, Arc<AtomicUsize>) {
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .unwrap();
        let url = Url::parse(&format!("http://{}", listener.local_addr().unwrap())).unwrap();
        let body = result(map);
        let answer = move |connection: &str| {
            format!(
                "HTTP/1.1 200 OK\r\nConnection: {connection}\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            )
        };
        let on_first = Arc::new(AtomicUsize::new(0));
        let requests = Arc::clone(&on_first);
        tokio::spawn(async move {
            let (first, _) = listener.accept().await.unwrap();
            let kept = answer("keep-alive");
            tokio::spawn(async move {
                let mut first = BufReader::new(first);
                while !read_body(&mut first).await.is_empty() {
                    if requests.fetch_add(1, Ordering::SeqCst) == 0 {
                        release.notified().await;
                    }
                    if first
                        .write_all(kept.as_bytes())
                        .await
                        .is_err()
                    {
                        break;
                    }
                }
            });
            while let Ok((other, _)) = listener.accept().await {
                let mut other = BufReader::new(other);
                read_body(&mut other).await;
                other
                    .write_all(answer("close").as_bytes())
                    .await
                    .unwrap();
            }
        });
        (url, on_first)
    }

    /// A URL the merge window cuts off keeps its connection: once it has answered, a later read's
    /// request goes out on it, without the handshakes that would make it late again.
    #[tokio::test]
    async fn a_url_the_window_cuts_off_keeps_its_connection() {
        let next = map(NEXT, &[("desk", DESK, 1)]);
        let fast = state_server(&next, Duration::ZERO).await;
        let release = Arc::new(Notify::new());
        let (late, on_first) = kept_alive_state_server(&next, Arc::clone(&release)).await;
        let urls = vec![Url::parse(&fast.url()).unwrap(), late];
        let reader = NextBlockReader::new(urls, LONG).unwrap();

        let cut_off = reader.read().await.unwrap();
        release.notify_one();
        let kept = tokio::time::timeout(LONG / 2, async {
            while on_first.load(Ordering::SeqCst) < 2 {
                reader.read().await.unwrap();
            }
        })
        .await;

        assert_eq!(cut_off.0.len(), 1);
        assert!(kept.is_ok(), "no later request came on the late URL's first connection");
    }

    /// A `/state` URL that answers only after the tests are over.
    async fn hung_state_server() -> MockHttpServer {
        spawn_http_server(|_| {
            Some(MockResponse {
                status: "200 OK",
                body: String::new(),
                delay: Duration::from_secs(30),
            })
        })
        .await
    }

    /// One read at `cadence`, each request given `timeout`, of a URL that hangs, beside one that
    /// answers at once where `beside`: whether it gave a map, and how long it took.
    async fn read_with_a_hung_url(
        cadence: Cadence,
        timeout: Duration,
        beside: bool,
    ) -> (bool, Duration) {
        let good = map(HEAD + 1, &[("desk", Address::repeat_byte(1), 1)]);
        let good = serde_json::json!({ "jsonrpc": "2.0", "id": 1, "result": good }).to_string();
        let good = spawn_http_server(move |_| Some(("200 OK", good.clone()))).await;
        let hung = hung_state_server().await;
        let mut urls = vec![Url::parse(&hung.url()).unwrap()];
        if beside {
            urls.push(Url::parse(&good.url()).unwrap());
        }
        let reader = NextBlockReader::new_in(urls, timeout, cadence, "test").unwrap();

        let started = std::time::Instant::now();
        let maps = reader.read().await;

        (maps.is_ok_and(|maps| maps.0.len() == 1), started.elapsed())
    }

    /// With short blocks a URL that hangs holds the read 100 ms once another has answered, and
    /// alone fails it at 400 ms, though the poll's own timeout would allow it a second. The
    /// shortest of three reads is held to it, as a busy host may slow any one of them.
    #[rstest::rstest]
    #[case::beside_one_answering(true, Duration::from_millis(250))]
    #[case::alone(false, Duration::from_millis(700))]
    #[tokio::test]
    async fn a_hung_url_costs_little_on_short_blocks(
        #[case] beside: bool,
        #[case] within: Duration,
    ) {
        let mut shortest = Duration::MAX;
        for _ in 0..3 {
            let (read, elapsed) =
                read_with_a_hung_url(Cadence::BNB, Duration::from_secs(1), beside).await;
            assert_eq!(read, beside);
            shortest = shortest.min(elapsed);
        }

        assert!(shortest < within, "{shortest:?}");
    }

    /// On beacon slots a URL that hangs is waited for 300 ms once another has answered, and alone
    /// for the whole timeout the reader was given.
    #[rstest::rstest]
    #[case::beside_one_answering(true, Duration::from_millis(300))]
    #[case::alone(false, Duration::from_millis(600))]
    #[tokio::test]
    async fn a_hung_url_is_waited_for_longer_on_slots(
        #[case] beside: bool,
        #[case] at_least: Duration,
    ) {
        let timeout = Duration::from_millis(600);

        let (read, elapsed) = read_with_a_hung_url(Cadence::Slots, timeout, beside).await;

        assert_eq!(read, beside);
        assert!(elapsed >= at_least, "{elapsed:?}");
        assert!(!beside || elapsed < timeout, "{elapsed:?}");
    }

    /// The block the tests' maps are for.
    const NEXT: u64 = HEAD + 1;

    /// The desk contract of the tests below, and its two listings' word indices.
    const DESK: Address = Address::repeat_byte(0xd);
    const A: u8 = 0;
    const B: u8 = 7;

    fn key(slot: u64) -> B256 {
        B256::from(U256::from(slot))
    }

    fn quote_of(i: u8) -> u64 {
        QUOTE_BASE + u64::from(i)
    }

    fn firm_of(i: u8) -> u64 {
        FIRM_BASE + u64::from(i)
    }

    /// The words one entry writes in an account, each `(slot, word)`.
    type Words<'a> = &'a [(u64, B256)];

    /// A map for the block after the head, an entry per `(key, account, words)` writing each of
    /// `words` in the account, with a balance and a nonce.
    fn writes(entries: &[(&str, Address, Words<'_>)]) -> Value {
        let mut map = serde_json::Map::new();
        map.insert("blockNumber".into(), Value::from(format!("{NEXT:#x}")));
        map.insert("slot".into(), Value::from(1_000u64));
        for (name, account, writes) in entries {
            let diff: serde_json::Map<String, Value> = writes
                .iter()
                .map(|(slot, word)| (key(*slot).to_string(), Value::from(word.to_string())))
                .collect();
            map.insert(
                (*name).to_string(),
                serde_json::json!({ "stateOverride": { account.to_string(): {
                    "stateDiff": diff, "balance": "0x1", "nonce": "0x2",
                }}}),
            );
        }
        Value::Object(map)
    }

    /// A quote word of desk epoch 0, stamped for the next block unless `number` says otherwise.
    fn word(value: u8, number: u64) -> B256 {
        stamped(value, number)
    }

    /// Whether each listing wanted was taken.
    fn served(taken: &Taken) -> Vec<Result<(), NotTaken>> {
        taken
            .listings
            .iter()
            .map(|listing| {
                listing
                    .as_ref()
                    .map(|_| ())
                    .map_err(|reason| *reason)
            })
            .collect()
    }

    /// The slots the override writes in `account`.
    fn diff_of(taken: &Taken, account: Address) -> BTreeMap<u64, B256> {
        taken.state[account.to_string()]["stateDiff"]
            .as_object()
            .unwrap()
            .iter()
            .map(|(slot, word)| {
                let slot: U256 = slot.parse().unwrap();
                (slot.to(), word.as_str().unwrap().parse().unwrap())
            })
            .collect()
    }

    /// An answer covers a listing only where it writes the listing's quote word with a stamp the
    /// next block fills: that block's, or the block before's where the listing carries and the
    /// word does. One that writes the desk contract without that word carries no update of the
    /// listing, and one stamping another block is stale.
    #[rstest::rstest]
    #[case::the_next_block(Some(NEXT), false, false, true, Ok(()))]
    #[case::the_latest_carried(Some(HEAD), true, true, true, Ok(()))]
    #[case::the_latest_carried_but_the_head_holds_another_word(
        Some(HEAD),
        true,
        true,
        false,
        Err(NotTaken::NotHeld)
    )]
    #[case::the_latest_listing_not_carrying(Some(HEAD), false, true, true, Err(NotTaken::Stale))]
    #[case::the_latest_word_not_carrying(Some(HEAD), true, false, true, Err(NotTaken::Stale))]
    #[case::two_blocks_back(Some(HEAD - 1), true, true, true, Err(NotTaken::Stale))]
    #[case::a_block_ahead(Some(NEXT + 1), true, true, true, Err(NotTaken::Stale))]
    #[case::no_quote_word(None, false, false, true, Err(NotTaken::NoEntry))]
    fn an_answer_covers_a_listing_only_where_it_stamps_a_block_it_fills(
        #[case] stamp: Option<u64>,
        #[case] carries: bool,
        #[case] word_carries: bool,
        #[case] head_holds_it: bool,
        #[case] expected: Result<(), NotTaken>,
    ) {
        // Another pair's quote word is written either way: not the listing's.
        let mut written = vec![(quote_of(B), B256::repeat_byte(4))];
        written.extend(stamp.map(|stamp| (quote_of(A), quote_word(stamp, 0, word_carries, false))));
        let answer = writes(&[("desk", DESK, &written)]);

        let head_quote = match (stamp, head_holds_it) {
            (Some(stamp), true) => quote_word(stamp, 0, word_carries, false),
            _ => quote_word(HEAD - 7, 0, false, false),
        };
        let listing =
            Wanted { carries, ..pair_holding(DESK, A, 0, false, (head_quote, B256::ZERO)) };

        let taken = next_block(vec![answer]).take(&[listing]);

        assert_eq!(served(&taken), [expected]);
        assert_eq!(
            taken
                .state
                .get(DESK.to_string())
                .is_some(),
            expected.is_ok()
        );
    }

    /// A stale answer does not hold a listing back from a later one that stamps the next block:
    /// the listing is taken from the later.
    #[test]
    fn a_stale_answer_gives_way_to_a_later_fresh_one() {
        let stale = writes(&[("desk", DESK, &[(quote_of(A), word(1, HEAD - 1))])]);
        let fresh = writes(&[("desk", DESK, &[(quote_of(A), word(2, NEXT))])]);

        let taken = next_block(vec![stale, fresh]).take(&[pair(DESK, A, 0, false)]);

        assert_eq!(served(&taken), [Ok(())]);
        assert_eq!(diff_of(&taken, DESK), BTreeMap::from([(quote_of(A), word(2, NEXT))]));
    }

    /// Two listings on one desk contract, at word indices 0 and 7: an answer stamping only A's
    /// word serves A and not B, though it writes B's firm word, and the override holds A's quote
    /// word alone, with no balance or nonce.
    #[test]
    fn an_answer_stamping_one_listing_on_a_desk_serves_it_and_not_the_other() {
        let answer = writes(&[(
            "a",
            DESK,
            &[
                (quote_of(A), word(1, NEXT)),
                (firm_of(A), B256::repeat_byte(1)),
                (firm_of(B), B256::repeat_byte(1)),
            ],
        )]);

        let taken =
            next_block(vec![answer]).take(&[pair(DESK, A, 0, false), pair(DESK, B, 0, false)]);

        assert_eq!(served(&taken), [Ok(()), Err(NotTaken::NoEntry)]);
        assert_eq!(diff_of(&taken, DESK), BTreeMap::from([(quote_of(A), word(1, NEXT))]));
        let state = taken.state[DESK.to_string()]
            .as_object()
            .unwrap();
        assert!(!state.contains_key("balance") && !state.contains_key("nonce"));
    }

    /// The firm word is taken only where the quote word's bit 252 is set, and then from the answer
    /// that covers the listing: the vectors' slot 7 record, its firm bit set, with its firm
    /// section.
    #[test]
    fn the_firm_word_is_taken_only_under_bit_252() {
        let (i, epoch, hex, number) = VECTOR_WORDS[1];
        let firm: B256 = "00000005ffff00000000000000000064000000000000000f0000000000000000"
            .parse()
            .unwrap();
        let cleared = U256::from_str_radix(hex, 16).unwrap();
        let quote = B256::from(cleared | (U256::from(1u8) << 252usize));
        let listing = |epoch| Wanted { carries: false, ..pair(DESK, i, epoch, false) };
        let answer = |quote: B256| {
            let mut map = writes(&[("b", DESK, &[(quote_of(i), quote), (firm_of(i), firm)])]);
            map["blockNumber"] = Value::from(format!("{number:#x}"));
            map
        };
        let next = |map: Value| {
            StateMaps(vec![parsed(map)])
                .for_block_after(number - 1, BEACON_GENESIS + SLOT_SECS * 999)
                .unwrap()
        };

        let with = next(answer(quote)).take(&[listing(epoch)]);
        let without = next(answer(B256::from(cleared))).take(&[listing(epoch)]);

        assert_eq!(served(&with), [Ok(())]);
        assert_eq!(
            diff_of(&with, DESK),
            BTreeMap::from([(quote_of(i), quote), (firm_of(i), firm)])
        );
        assert_eq!(served(&without), [Ok(())]);
        assert_eq!(diff_of(&without, DESK), BTreeMap::from([(quote_of(i), B256::from(cleared))]));
    }

    /// A stale stamp on pair A is not served, and pair B on the same desk contract, stamped for the
    /// next block in the same answer, is.
    #[test]
    fn a_stale_stamp_on_one_listing_on_a_desk_leaves_the_other_served() {
        let answer = writes(&[(
            "desk",
            DESK,
            &[(quote_of(A), word(1, HEAD - 1)), (quote_of(B), word(2, NEXT))],
        )]);

        let taken =
            next_block(vec![answer]).take(&[pair(DESK, A, 0, false), pair(DESK, B, 0, false)]);

        assert_eq!(served(&taken), [Err(NotTaken::Stale), Ok(())]);
        assert_eq!(diff_of(&taken, DESK), BTreeMap::from([(quote_of(B), word(2, NEXT))]));
    }

    /// A stop at the head darkens every listing of the desk, whatever the answers write: the
    /// answer's words are well stamped under the head's epoch.
    #[test]
    fn a_stop_at_the_head_darkens_both_listings_of_a_desk() {
        let answer = writes(&[(
            "desk",
            DESK,
            &[(quote_of(A), word(1, NEXT)), (quote_of(B), word(2, NEXT))],
        )]);

        let taken =
            next_block(vec![answer]).take(&[pair(DESK, A, 0, true), pair(DESK, B, 0, true)]);

        assert_eq!(served(&taken), [Err(NotTaken::Stopped), Err(NotTaken::Stopped)]);
        assert_eq!(taken.state, serde_json::json!({}));
    }

    /// The stop is the head's, never the pair word's: a pair word's bit 63 is always 0, so a word
    /// that is well stamped under the epoch the head holds shows no stop, and a stop at the head
    /// still darkens it.
    #[test]
    fn a_stop_shows_in_the_head_and_never_in_the_pair_word() {
        let word = quote_word(NEXT, 5, false, false);
        let answer = writes(&[("desk", DESK, &[(quote_of(A), word)])]);
        assert!(!U256::from_be_bytes(word.0).bit(63));

        let running = next_block(vec![answer.clone()]).take(&[pair(DESK, A, 5, false)]);
        let stopped = next_block(vec![answer]).take(&[pair(DESK, A, 5, true)]);

        assert_eq!(served(&running), [Ok(())]);
        assert_eq!(served(&stopped), [Err(NotTaken::Stopped)]);
    }

    /// A revive after a stop raises the head's epoch: a pair word written under the epoch before
    /// is empty, though well stamped for the block with bit 63 clear, and one under the new epoch
    /// is covered. Listings of one desk share the head's epoch.
    #[test]
    fn a_word_of_the_epoch_before_a_revive_is_empty() {
        let before = quote_word(NEXT, 5, false, false);
        let after = quote_word(NEXT, 6, false, false);
        let answer = writes(&[("desk", DESK, &[(quote_of(A), before), (quote_of(B), after)])]);

        let taken =
            next_block(vec![answer]).take(&[pair(DESK, A, 6, false), pair(DESK, B, 6, false)]);

        assert_eq!(served(&taken), [Err(NotTaken::OtherEpoch), Ok(())]);
        assert_eq!(diff_of(&taken, DESK), BTreeMap::from([(quote_of(B), after)]));
    }

    /// All 31 bits of the epoch count: the epochs 16,847,216 and 4,464 agree in their low 16 bits,
    /// and a word of one is empty under a head at the other, both ways.
    #[rstest::rstest]
    #[case::word_big_head_small(16_847_216, 4_464)]
    #[case::word_small_head_big(4_464, 16_847_216)]
    fn epochs_agreeing_in_their_low_16_bits_are_not_one_epoch(
        #[case] word_epoch: u32,
        #[case] head_epoch: u32,
    ) {
        assert_eq!(word_epoch & 0xffff, head_epoch & 0xffff);
        let answer =
            writes(&[("desk", DESK, &[(quote_of(A), quote_word(NEXT, word_epoch, false, false))])]);

        let taken = next_block(vec![answer.clone()]).take(&[pair(DESK, A, head_epoch, false)]);
        let same = next_block(vec![answer]).take(&[pair(DESK, A, word_epoch, false)]);

        assert_eq!(served(&taken), [Err(NotTaken::OtherEpoch)]);
        assert_eq!(served(&same), [Ok(())]);
    }

    /// The vectors' three records are each covered at their own pair slot (0, 7 and 255), under
    /// their own desk epoch (0, 3 and 16,847,216) and block, with exactly their own words in the
    /// override, and are not covered at another slot of the desk or under another desk epoch.
    #[test]
    fn the_vectors_records_are_covered_at_their_slots_and_epochs() {
        for (index, (i, epoch, hex, number)) in VECTOR_WORDS.into_iter().enumerate() {
            let quote: B256 = hex.parse().unwrap();
            let mut map = writes(&[("record", DESK, &[(quote_of(i), quote)])]);
            map["blockNumber"] = Value::from(format!("{number:#x}"));
            let next = || {
                StateMaps(vec![parsed(map.clone())])
                    .for_block_after(number - 1, BEACON_GENESIS + SLOT_SECS * 999)
                    .unwrap()
            };
            let other_slot = i ^ 1;
            let other_epoch = VECTOR_WORDS[(index + 1) % 3].1;

            let taken = next().take(&[Wanted { carries: false, ..pair(DESK, i, epoch, false) }]);
            let elsewhere = next().take(&[pair(DESK, other_slot, epoch, false)]);
            let under_another = next().take(&[pair(DESK, i, other_epoch, false)]);

            assert_eq!(served(&taken), [Ok(())], "slot {i}");
            assert!(diff_of(&taken, DESK)[&quote_of(i)] == quote);
            assert!(diff_of(&taken, DESK)
                .keys()
                .all(|slot| *slot == quote_of(i)));
            assert_eq!(served(&elsewhere), [Err(NotTaken::NoEntry)], "slot {i}");
            assert_eq!(served(&under_another), [Err(NotTaken::OtherEpoch)], "slot {i}");
        }
    }

    /// An answer that writes a slot of the desk contract that is the front's, slots 0 to 3 or one
    /// outside the pairs' words, covers none of the desk's listings, though it stamps both pairs'
    /// words well; a write to another pair's words does not.
    #[rstest::rstest]
    #[case::slot_0(0)]
    #[case::the_desk_word(1)]
    #[case::the_registry(2)]
    #[case::the_word_key(3)]
    #[case::past_the_firm_words(0x300)]
    #[case::between(0xff)]
    fn an_answer_writing_a_desk_level_slot_covers_none_of_the_desks_listings(#[case] slot: u64) {
        let answer = writes(&[(
            "desk",
            DESK,
            &[
                (quote_of(A), word(1, NEXT)),
                (quote_of(B), word(2, NEXT)),
                (slot, B256::repeat_byte(9)),
            ],
        )]);

        let taken =
            next_block(vec![answer]).take(&[pair(DESK, A, 0, false), pair(DESK, B, 0, false)]);

        assert_eq!(served(&taken), [Err(NotTaken::Foreign), Err(NotTaken::Foreign)]);
        assert_eq!(taken.state, serde_json::json!({}));
    }

    /// A desk-level write in one answer does not darken a listing a later clean answer covers, and
    /// another desk contract's answer is unaffected.
    #[test]
    fn a_foreign_write_costs_only_its_own_answer() {
        let (other, third) = (Address::repeat_byte(0xe), Address::repeat_byte(0xf));
        let bad =
            writes(&[("desk", DESK, &[(quote_of(A), word(1, NEXT)), (3, B256::repeat_byte(9))])]);
        let clean = writes(&[
            ("desk", DESK, &[(quote_of(A), word(2, NEXT))]),
            ("other", other, &[(quote_of(A), word(2, NEXT))]),
        ]);
        let also_bad =
            writes(&[("third", third, &[(quote_of(A), word(3, NEXT)), (1, B256::ZERO)])]);

        let taken = next_block(vec![bad, clean, also_bad]).take(&[
            pair(DESK, A, 0, false),
            pair(other, A, 0, false),
            pair(third, A, 0, false),
        ]);

        assert_eq!(served(&taken), [Ok(()), Ok(()), Err(NotTaken::Foreign)]);
        assert_eq!(diff_of(&taken, DESK), BTreeMap::from([(quote_of(A), word(2, NEXT))]));
    }

    /// A lane's write sits in the registry's account until a fill copies it: an answer that writes
    /// only the registry's account, whatever it holds, covers no listing.
    #[test]
    fn a_write_to_the_registrys_account_covers_no_listing() {
        let registry = Address::repeat_byte(0xda);
        let answer = writes(&[(
            "lane",
            registry,
            &[(quote_of(A), word(1, NEXT)), (0, B256::repeat_byte(1))],
        )]);

        let taken = next_block(vec![answer]).take(&[pair(DESK, A, 0, false)]);

        assert_eq!(served(&taken), [Err(NotTaken::NoEntry)]);
        assert_eq!(taken.state, serde_json::json!({}));
    }

    /// An answer whose entries disagree on the listing's quote word does not cover it, and does not
    /// keep a clean answer for the block from doing so, whichever comes first.
    #[test]
    fn an_answer_in_conflict_leaves_the_listing_to_a_clean_one_whatever_the_order() {
        let clean = writes(&[("desk", DESK, &[(quote_of(A), word(1, NEXT))])]);
        let conflicting = writes(&[
            ("a-1", DESK, &[(quote_of(A), word(2, NEXT))]),
            ("a-2", DESK, &[(quote_of(A), word(3, NEXT))]),
        ]);

        let clean_first =
            next_block(vec![clean.clone(), conflicting.clone()]).take(&[pair(DESK, A, 0, false)]);
        let conflicting_first =
            next_block(vec![conflicting, clean]).take(&[pair(DESK, A, 0, false)]);

        for taken in [clean_first, conflicting_first] {
            assert_eq!(served(&taken), [Ok(())]);
            assert_eq!(diff_of(&taken, DESK), BTreeMap::from([(quote_of(A), word(1, NEXT))]));
        }
    }

    /// The drop lasts one target block: nothing is kept, and a clean answer for a later target
    /// covers the listing again.
    #[test]
    fn a_conflict_drops_the_listing_for_one_target_block_only() {
        let conflicting = writes(&[
            ("a-1", DESK, &[(quote_of(A), word(2, NEXT))]),
            ("a-2", DESK, &[(quote_of(A), word(3, NEXT))]),
        ]);
        let mut later = writes(&[("desk", DESK, &[(quote_of(A), word(4, NEXT + 1))])]);
        later["blockNumber"] = Value::from(format!("{:#x}", NEXT + 1));
        later["slot"] = Value::from(1_001u64);
        let listing = pair(DESK, A, 0, false);

        let dropped = next_block(vec![conflicting]).take(std::slice::from_ref(&listing));
        let after = StateMaps(vec![parsed(later)])
            .for_block_after(HEAD + 1, HEAD_TIME + SLOT_SECS)
            .unwrap()
            .take(&[listing]);

        assert_eq!(served(&dropped), [Err(NotTaken::Conflict)]);
        assert_eq!(served(&after), [Ok(())]);
    }

    /// Two entries of one answer writing the same slot with different values drop the listing
    /// that owns it, and leave the other listing on the desk served; the same value twice is no
    /// conflict. A later clean answer covers the dropped listing.
    #[test]
    fn two_entries_writing_one_slot_differently_drop_that_listing() {
        let first = word(1, NEXT);
        let second = word(2, NEXT);
        let conflicting = writes(&[
            ("a-1", DESK, &[(quote_of(A), first), (quote_of(B), word(5, NEXT))]),
            ("a-2", DESK, &[(quote_of(A), second)]),
        ]);
        let clean = writes(&[("desk", DESK, &[(quote_of(A), first)])]);
        let same = writes(&[
            ("a-1", DESK, &[(quote_of(A), first)]),
            ("a-2", DESK, &[(quote_of(A), first)]),
        ]);
        let listings = [pair(DESK, A, 0, false), pair(DESK, B, 0, false)];

        let taken = next_block(vec![conflicting.clone()]).take(&listings);
        let after_a_clean_one = next_block(vec![conflicting, clean]).take(&listings);
        let twice = next_block(vec![same]).take(&listings[..1]);

        assert_eq!(served(&taken), [Err(NotTaken::Conflict), Ok(())]);
        assert_eq!(diff_of(&taken, DESK), BTreeMap::from([(quote_of(B), word(5, NEXT))]));
        assert_eq!(served(&after_a_clean_one), [Ok(()), Ok(())]);
        assert_eq!(
            diff_of(&after_a_clean_one, DESK),
            BTreeMap::from([(quote_of(A), first), (quote_of(B), word(5, NEXT))])
        );
        assert_eq!(served(&twice), [Ok(())]);
    }

    /// A conflict on the firm word costs the listing only where its quote word counts the firm
    /// word (bit 252).
    #[rstest::rstest]
    #[case::firm_counts(true, Err(NotTaken::Conflict))]
    #[case::firm_does_not(false, Ok(()))]
    fn a_conflict_on_the_firm_word_matters_only_under_the_firm_bit(
        #[case] firm: bool,
        #[case] expected: Result<(), NotTaken>,
    ) {
        let answer = writes(&[
            (
                "a-1",
                DESK,
                &[
                    (quote_of(A), quote_word(NEXT, 0, false, firm)),
                    (firm_of(A), B256::repeat_byte(1)),
                ],
            ),
            ("a-2", DESK, &[(firm_of(A), B256::repeat_byte(2))]),
        ]);

        let taken = next_block(vec![answer]).take(&[pair(DESK, A, 0, false)]);

        assert_eq!(served(&taken), [expected]);
    }

    /// Two answers disagree on pair A's word: A is taken from the first, and pair B on the same
    /// desk, stamped only by the second, from the second, so the override holds each pair's slots
    /// from one answer. A third listing bound to A's slot that only the second answer covers (it
    /// reads a price contract, A does not) clashes with A there, and is the one not taken.
    #[test]
    fn a_conflict_on_one_listings_slots_on_a_desk_leaves_the_other_served() {
        let price = Address::repeat_byte(0x5);
        let first = writes(&[("a", DESK, &[(quote_of(A), word(1, NEXT))])]);
        let second = writes(&[
            ("desk", DESK, &[(quote_of(A), word(2, NEXT)), (quote_of(B), word(2, NEXT))]),
            ("price", price, &[(0, word(2, NEXT))]),
        ]);
        let a = pair(DESK, A, 0, false);
        let shares_a = Wanted { needs: vec![price], ..a.clone() };
        let b = pair(DESK, B, 0, false);

        let taken = next_block(vec![first, second]).take(&[a, shares_a, b]);

        assert_eq!(served(&taken), [Ok(()), Err(NotTaken::OtherAnswer(DESK)), Ok(())]);
        assert_eq!(
            diff_of(&taken, DESK),
            BTreeMap::from([(quote_of(A), word(1, NEXT)), (quote_of(B), word(2, NEXT))])
        );
    }

    /// A quote word stamped `number` of the desk's `version`, its maker's time `maker_ms`, which
    /// may carry.
    fn versioned(number: u64, version: u64, maker_ms: u64) -> B256 {
        B256::from(
            U256::from_be_bytes(quote_word(number, 0, true, false).0) |
                (U256::from(version) << 192usize) |
                (U256::from(maker_ms) << 208usize),
        )
    }

    /// Of two answers covering a listing the one with the newest word is taken, whichever URL it
    /// came from, by the desk contract's own rule for two updates of one block: the higher
    /// version, plainly compared, then the later maker time. A word stamped the next block replaces
    /// one carried from the head's whatever their versions.
    #[rstest::rstest]
    #[case::the_higher_version(versioned(NEXT, 3, 50), versioned(NEXT, 2, 60))]
    #[case::versions_do_not_wrap(versioned(NEXT, 32_000, 50), versioned(NEXT, 2, 60))]
    #[case::then_the_later_maker_time(versioned(NEXT, 3, 60), versioned(NEXT, 3, 50))]
    #[case::the_next_blocks_before_the_heads(versioned(NEXT, 3, 50), versioned(HEAD, 120, 60))]
    fn the_newest_word_of_two_answers_is_taken(#[case] newest: B256, #[case] other: B256) {
        let listing =
            Wanted { carries: true, ..pair_holding(DESK, A, 0, false, (other, B256::ZERO)) };
        for words in [[newest, other], [other, newest]] {
            let answers = words.map(|word| writes(&[("a", DESK, &[(quote_of(A), word)])]));

            let taken = next_block(answers.to_vec()).take(std::slice::from_ref(&listing));

            assert_eq!(served(&taken), [Ok(())]);
            assert_eq!(diff_of(&taken, DESK), BTreeMap::from([(quote_of(A), newest)]));
        }
    }

    /// Two listings reading one price contract, the newest word of each in another answer: the
    /// second is taken from the answer the first was, whose word covers it too, as the price
    /// contract comes from one answer.
    #[test]
    fn a_listing_whose_newest_answer_clashes_is_taken_from_the_next() {
        let price = Address::repeat_byte(0x5);
        let answer = |a: u64, b: u64, print: u8| {
            writes(&[
                (
                    "desk",
                    DESK,
                    &[(quote_of(A), versioned(NEXT, a, 1)), (quote_of(B), versioned(NEXT, b, 1))],
                ),
                ("price", price, &[(0, B256::repeat_byte(print))]),
            ])
        };
        let listings = [A, B].map(|i| Wanted { needs: vec![price], ..pair(DESK, i, 0, false) });

        let taken = next_block(vec![answer(5, 4, 1), answer(4, 5, 2)]).take(&listings);

        assert_eq!(served(&taken), [Ok(()), Ok(())]);
        assert_eq!(
            diff_of(&taken, DESK),
            BTreeMap::from([
                (quote_of(A), versioned(NEXT, 5, 1)),
                (quote_of(B), versioned(NEXT, 4, 1))
            ])
        );
        assert_eq!(diff_of(&taken, price), BTreeMap::from([(0, B256::repeat_byte(1))]));
    }

    /// Where the slot after the head's was missed, the block after it lands at the next slot to
    /// start on the wall clock, and a map naming that one is taken; until the missed slot starts it
    /// is ahead of the clock. The map for the slot right after the head's is still the one where no
    /// other is.
    #[test]
    fn a_map_for_the_slot_after_a_missed_one_is_taken_once_that_slot_has_started() {
        let time_at = |head_time: u64, now: u64| {
            StateMaps(vec![parsed(map(NEXT, &[("desk", DESK, 1)]))])
                .for_block_after_in(HEAD, head_time, now, Cadence::Slots)
                .map(|next| next.time)
        };
        let named = HEAD_TIME + SLOT_SECS;
        let missed = HEAD_TIME - SLOT_SECS;

        assert_eq!(time_at(missed, HEAD_TIME), None);
        assert_eq!(time_at(missed, HEAD_TIME + 1), Some(named));
        assert_eq!(time_at(missed, named), Some(named));
        assert_eq!(time_at(missed, named + 1), None);
        assert_eq!(time_at(HEAD_TIME, named + 1), Some(named));
    }

    /// Two entries of one answer posting different prints to one price contract (the normal shape
    /// of a maker with two pairs on one source) are a conflict on the price contract: every listing
    /// that needs it is not taken from that answer.
    #[test]
    fn two_entries_disagreeing_on_a_price_contract_slot_drop_the_listings_that_need_it() {
        let price = Address::repeat_byte(0x5);
        let (pa, pb) = (B256::repeat_byte(0xa1), B256::repeat_byte(0xb2));
        let entry = |pair: u8, quote: B256, print: B256| {
            serde_json::json!({ "stateOverride": {
                DESK.to_string(): { "stateDiff": { key(quote_of(pair)).to_string(): quote.to_string() } },
                price.to_string(): { "stateDiff": { key(0).to_string(): print.to_string() } },
            }})
        };
        let mut map = writes(&[]);
        map["entry-a"] = entry(A, word(1, NEXT), pa);
        map["entry-b"] = entry(B, word(2, NEXT), pb);
        let listings = [
            Wanted { needs: vec![price], ..pair(DESK, A, 0, false) },
            Wanted { needs: vec![price], ..pair(DESK, B, 0, false) },
        ];

        let taken = next_block(vec![map]).take(&listings);

        assert_eq!(served(&taken), [Err(NotTaken::Conflict), Err(NotTaken::Conflict)]);
        assert_eq!(taken.state, serde_json::json!({}));
    }

    /// The same print posted twice is no conflict.
    #[test]
    fn two_entries_posting_one_print_to_a_price_contract_are_served() {
        let price = Address::repeat_byte(0x5);
        let print = B256::repeat_byte(0xa1);
        let entry = |pair: u8, quote: B256| {
            serde_json::json!({ "stateOverride": {
                DESK.to_string(): { "stateDiff": { key(quote_of(pair)).to_string(): quote.to_string() } },
                price.to_string(): { "stateDiff": { key(0).to_string(): print.to_string() } },
            }})
        };
        let mut map = writes(&[]);
        map["entry-a"] = entry(A, word(1, NEXT));
        map["entry-b"] = entry(B, word(2, NEXT));
        let listings = [
            Wanted { needs: vec![price], ..pair(DESK, A, 0, false) },
            Wanted { needs: vec![price], ..pair(DESK, B, 0, false) },
        ];

        let taken = next_block(vec![map]).take(&listings);

        assert_eq!(served(&taken), [Ok(()), Ok(())]);
    }

    /// The malformed entries a builder might send: a balance that is not hex, a nonce given as a
    /// JSON number, a slot key that is not 32 bytes (a compact "0x1"), a stateOverride that is not
    /// an object, an address that does not parse.
    fn malformed_entries() -> Vec<Value> {
        let other = Address::repeat_byte(0xe).to_string();
        let write = |slot: B256, word: B256| {
            serde_json::json!({ DESK.to_string(): {
                "stateDiff": { slot.to_string(): word.to_string() },
            }})
        };
        let with = |mut accounts: Value, name: &str, state: Value| {
            accounts[name] = state;
            serde_json::json!({ "stateOverride": accounts })
        };
        vec![
            with(
                write(key(1), B256::repeat_byte(0xff)),
                &other,
                serde_json::json!({ "stateDiff": {}, "balance": "0xnot-hex" }),
            ),
            with(
                write(key(1), B256::repeat_byte(0xff)),
                &other,
                serde_json::json!({ "stateDiff": {}, "nonce": 2 }),
            ),
            serde_json::json!({ "stateOverride": { DESK.to_string(): { "stateDiff": {
                "0x1": B256::repeat_byte(0xff).to_string(),
            }}}}),
            serde_json::json!({ "stateOverride": { DESK.to_string(): { "stateDiff": {
                key(1).to_string(): "0xnot-a-word",
            }}}}),
            serde_json::json!({ "stateOverride": "not an object" }),
            serde_json::json!({ "stateOverride": { "not-an-address": { "stateDiff": {} } } }),
        ]
    }

    /// An answer with an entry the parser cannot read whole covers no listing of a desk contract
    /// that entry names, whatever it was meant to write there: a desk word (slot 1) under a numeric
    /// nonce or a compact slot key, a firm word under bit 252, another listing's slot. An entry
    /// that names no account that reads may write any, so its answer covers none. It fails closed.
    #[rstest::rstest]
    #[case::a_balance_not_hex(0)]
    #[case::a_numeric_nonce(1)]
    #[case::a_compact_slot_key(2)]
    #[case::a_value_that_is_not_a_word(3)]
    #[case::a_state_override_that_is_no_object(4)]
    #[case::an_address_that_does_not_parse(5)]
    fn an_answer_with_an_entry_left_out_covers_no_listing_it_may_write(#[case] which: usize) {
        let mut map = writes(&[("a-1", DESK, &[(quote_of(A), word(1, NEXT))])]);
        map["a-2"] = malformed_entries().remove(which);

        let taken = next_block(vec![map]).take(&[pair(DESK, A, 0, false)]);

        assert_eq!(served(&taken), [Err(NotTaken::Malformed)]);
        assert_eq!(taken.state, serde_json::json!({}));
    }

    /// A left-out desk word write is not Foreign as the same entry parsed would be, and a left-out
    /// firm write raises no conflict, yet neither listing is served: the answer is malformed.
    #[test]
    fn a_left_out_desk_word_or_firm_write_darkens_the_listing_like_a_parsed_one() {
        let desk_word = |nonce: Value| {
            let mut map = writes(&[("a-1", DESK, &[(quote_of(A), word(1, NEXT))])]);
            map["a-2"] = serde_json::json!({ "stateOverride": {
                DESK.to_string(): { "stateDiff": { key(1).to_string(): B256::repeat_byte(0xff).to_string() } },
                Address::repeat_byte(0xe).to_string(): { "stateDiff": {}, "nonce": nonce },
            }});
            next_block(vec![map]).take(&[pair(DESK, A, 0, false)])
        };
        let firm = |nonce: Value| {
            let mut map =
                writes(&[("a-1", DESK, &[(quote_of(A), quote_word(NEXT, 0, false, true))])]);
            map["a-2"] = serde_json::json!({ "stateOverride": {
                DESK.to_string(): { "stateDiff": { key(firm_of(A)).to_string(): B256::repeat_byte(2).to_string() } },
                Address::repeat_byte(0xe).to_string(): { "stateDiff": {}, "nonce": nonce },
            }});
            next_block(vec![map]).take(&[pair(DESK, A, 0, false)])
        };

        assert_eq!(desk_word(serde_json::json!(2)).listings, [Err(NotTaken::Malformed)]);
        assert_eq!(desk_word(serde_json::json!("0x2")).listings, [Err(NotTaken::Foreign)]);
        assert_eq!(firm(serde_json::json!(2)).listings, [Err(NotTaken::Malformed)]);
        assert_eq!(served(&firm(serde_json::json!("0x2"))), [Ok(())]);
    }

    /// A malformed answer costs coverage for its own block only where no other answer covers: a
    /// later clean answer for the same block covers the listing, and the next block's maps are
    /// read afresh.
    #[test]
    fn a_clean_answer_still_covers_where_another_for_the_block_is_malformed() {
        let mut malformed = writes(&[("a-1", DESK, &[(quote_of(A), word(1, NEXT))])]);
        malformed["a-2"] = malformed_entries().remove(1);
        let clean = writes(&[("a", DESK, &[(quote_of(A), word(2, NEXT))])]);

        let first = next_block(vec![malformed.clone(), clean]).take(&[pair(DESK, A, 0, false)]);
        let alone = next_block(vec![malformed]).take(&[pair(DESK, A, 0, false)]);

        assert_eq!(served(&first), [Ok(())]);
        assert_eq!(diff_of(&first, DESK), BTreeMap::from([(quote_of(A), word(2, NEXT))]));
        assert_eq!(served(&alone), [Err(NotTaken::Malformed)]);
    }

    /// An entry left unread may be the maker's word for the next block: beside another answer that
    /// still writes the last block's, the listing's word is not awaited.
    #[rstest::rstest]
    fn an_entry_left_unread_is_not_hidden_by_a_stale_word(
        #[values(0, 1, 2, 3, 4, 5)] which: usize,
        #[values(false, true)] first: bool,
    ) {
        let stale = writes(&[("a", DESK, &[(quote_of(A), word(1, HEAD))])]);
        let mut unread = writes(&[]);
        unread["a"] = malformed_entries().remove(which);
        let maps = if first { vec![unread, stale.clone()] } else { vec![stale.clone(), unread] };

        let alone = next_block(vec![stale]).take(&[pair(DESK, A, 0, false)]);
        let beside = next_block(maps).take(&[pair(DESK, A, 0, false)]);

        assert_eq!(served(&alone), [Err(NotTaken::Stale)]);
        assert_eq!(served(&beside), [Err(NotTaken::Malformed)]);
        assert!(NotTaken::Stale.is_awaited() && !NotTaken::Malformed.is_awaited());
    }

    /// One entry naming the desk contract twice (checksummed and lower case), or one slot twice
    /// (two spellings of its key), with different values is a conflict: the spellings normalise to
    /// one address and one key, and neither value silently replaces the other.
    #[test]
    fn one_entry_naming_an_address_or_a_slot_twice_conflicts_on_different_values() {
        let (checksummed, lower) = (DESK.to_string(), format!("{DESK:#x}"));
        assert_ne!(checksummed, lower);
        let mut twice = writes(&[]);
        twice["a"] = serde_json::json!({ "stateOverride": {
            checksummed: { "stateDiff": { key(quote_of(A)).to_string(): word(1, NEXT).to_string() } },
            lower: { "stateDiff": { key(quote_of(A)).to_string(): word(2, NEXT).to_string() } },
        }});
        let (upper, plain) = (
            format!("{:#x}", key(quote_of(255)))
                .to_uppercase()
                .replace("0X", "0x"),
            format!("{:#x}", key(quote_of(255))),
        );
        assert_ne!(upper, plain);
        let mut slot_twice = writes(&[]);
        slot_twice["a"] = serde_json::json!({ "stateOverride": {
            DESK.to_string(): { "stateDiff": {
                upper: word(1, NEXT).to_string(),
                plain: word(2, NEXT).to_string(),
            }},
        }});
        let same = {
            let mut same = writes(&[]);
            same["a"] = serde_json::json!({ "stateOverride": {
                DESK.to_string(): { "stateDiff": { key(quote_of(A)).to_string(): word(1, NEXT).to_string() } },
                format!("{DESK:#x}"): { "stateDiff": { key(quote_of(A)).to_string(): word(1, NEXT).to_string() } },
            }});
            same
        };

        let address = next_block(vec![twice]).take(&[pair(DESK, A, 0, false)]);
        let slot = next_block(vec![slot_twice]).take(&[pair(DESK, 255, 0, false)]);
        let equal = next_block(vec![same]).take(&[pair(DESK, A, 0, false)]);

        assert_eq!(served(&address), [Err(NotTaken::Conflict)]);
        assert_eq!(served(&slot), [Err(NotTaken::Conflict)]);
        assert_eq!(served(&equal), [Ok(())]);
    }

    /// A listing's backup source is never read by its fill, so a backup's price contract is not
    /// among what a listing takes, and cannot push out another listing whose live source it is.
    #[test]
    fn a_backup_source_does_not_darken_the_listing_whose_live_source_it_is() {
        let (y_desk, p634, p8) =
            (Address::repeat_byte(0xe), Address::repeat_byte(0x61), Address::repeat_byte(0x68));
        let print = B256::repeat_byte(8);
        let z_entries: [(&str, Address, Words<'_>); 2] =
            [("z", DESK, &[(quote_of(A), word(1, NEXT))]), ("z-print", p8, &[(0, print)])];
        let first = writes(&z_entries);
        let y_word = [(quote_of(A), word(2, NEXT))];
        let y_print = [(0, print)];
        let mut both: Vec<(&str, Address, Words<'_>)> =
            vec![("y", y_desk, &y_word), ("y-print", p634, &y_print)];
        both.extend(z_entries);
        let second = writes(&both);
        let y = Wanted { needs: vec![p634], ..pair(y_desk, A, 0, false) };
        let z = Wanted { needs: vec![p8], ..pair(DESK, A, 0, false) };

        let taken = next_block(vec![first, second]).take(&[y, z]);

        assert_eq!(served(&taken), [Ok(()), Ok(())]);
        // Y's backup (P8, written by the second answer too) is not Y's to take: P8 is Z's, from
        // the first answer.
        assert_eq!(diff_of(&taken, p8), BTreeMap::from([(0, print)]));
    }

    /// A word stamped with the head block, carried into the next, covers the listing only where
    /// it is the head's own word byte for byte: a different word, an older one or none held is not
    /// taken from the answer, and a later answer that is fresh still covers the listing.
    #[test]
    fn a_carried_word_is_taken_only_where_the_head_holds_it() {
        let carried = quote_word(HEAD, 0, true, false);
        let other = quote_word(HEAD, 0, true, true);
        let fresh = word(5, NEXT);
        let carried_answer = writes(&[("a", DESK, &[(quote_of(A), carried)])]);
        let fresh_answer = writes(&[("a", DESK, &[(quote_of(A), fresh)])]);
        let holds = |head: B256| Wanted {
            carries: true,
            ..pair_holding(DESK, A, 0, false, (head, B256::ZERO))
        };

        let held = next_block(vec![carried_answer.clone()]).take(&[holds(carried)]);
        let another = next_block(vec![carried_answer.clone()]).take(&[holds(other)]);
        let none = next_block(vec![carried_answer.clone()]).take(&[holds(B256::ZERO)]);
        let then_fresh = next_block(vec![carried_answer, fresh_answer]).take(&[holds(other)]);

        assert_eq!(served(&held), [Ok(())]);
        assert_eq!(served(&another), [Err(NotTaken::NotHeld)]);
        assert_eq!(served(&none), [Err(NotTaken::NotHeld)]);
        assert_eq!(served(&then_fresh), [Ok(())]);
        assert_eq!(diff_of(&then_fresh, DESK), BTreeMap::from([(quote_of(A), fresh)]));
    }

    /// Where the carried word's firm bit is set, the answer's firm word, if it writes one, must
    /// also be the head's; an answer that writes none leaves the chain's, which is the head's.
    #[rstest::rstest]
    #[case::the_same_firm_word(Some(1), Ok(()))]
    #[case::another_firm_word(Some(2), Err(NotTaken::NotHeld))]
    #[case::no_firm_word_written(None, Ok(()))]
    fn a_carried_word_with_a_firm_bit_needs_the_heads_firm_word_too(
        #[case] firm: Option<u8>,
        #[case] expected: Result<(), NotTaken>,
    ) {
        let carried = quote_word(HEAD, 0, true, true);
        let head_firm = B256::repeat_byte(1);
        let mut written = vec![(quote_of(A), carried)];
        written.extend(firm.map(|firm| (firm_of(A), B256::repeat_byte(firm))));
        let answer = writes(&[("a", DESK, &written)]);
        let listing =
            Wanted { carries: true, ..pair_holding(DESK, A, 0, false, (carried, head_firm)) };

        let taken = next_block(vec![answer]).take(&[listing]);

        assert_eq!(served(&taken), [expected]);
    }

    /// A word stamped for the next block is the answer's own landing, and needs nothing of the
    /// head.
    #[test]
    fn a_word_stamped_for_the_next_block_needs_nothing_of_the_head() {
        let answer = writes(&[("a", DESK, &[(quote_of(A), word(1, NEXT))])]);
        let listing = pair_holding(DESK, A, 0, false, (B256::repeat_byte(9), B256::repeat_byte(9)));

        let taken = next_block(vec![answer]).take(&[listing]);

        assert_eq!(served(&taken), [Ok(())]);
    }
}
