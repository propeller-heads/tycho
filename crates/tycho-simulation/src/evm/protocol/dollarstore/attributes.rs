//! The component attributes the `ethereum-dollarstore` package emits, and how each one sets the
//! state. Every value is a big-endian unsigned integer; flags are 0 or 1.
//!
//! - global: `store_paused`, `hub_paused`, `peg_tolerance`, `max_staleness`, `impl_reviewed`, and
//!   `paused`, Tycho's pause model: present (`[1]`) while the pair cannot trade at all
//! - per token, `t0_` or `t1_` (the component's tokens in sorted order): `pool_id`, `scaling`,
//!   `listed`, `deposit_paused`, `reserve` (its reserve in its own pool), `feed` (the feed address,
//!   0 for none), and the feed's round: `feed_round_id`, `feed_answer` (raw `int256` word),
//!   `feed_updated_at`, `feed_answered_in_round`, `feed_decimals`
//! - a spoke pair's spoke pool, `spoke_`: `paused`, `status`, `dlrs_reserve`, `min_dlrs_reserve`
//! - queues `q01_` (token 0 for token 1) and `q10_`: `head`, `count`, `depth`
//! - each position in either queue, `pos_<id>_`: `amount`, `next`; deleted when the position leaves
//!   the queues
//! - `balance_owner`: the store, for the indexer's balance lookups; the state does not read it.
//!
//! A deleted round, spoke or position attribute removes the round, spoke or position, so a state
//! built from deltas equals one built from a snapshot of the same attributes.
//!
//! `block_timestamp`, which the stream decoder adds to every delta, moves the staleness clock
//! forward. `apply` ignores every other name, `block_number` included, so a package release that
//! adds an attribute does not break clients that do not read it yet.
use std::collections::HashMap;

use alloy::primitives::U256;
use tycho_common::{simulation::errors::TransitionError, Bytes};

use super::state::{Asset, DollarStoreState, FeedRound, Position, Queue, Spoke};

type Set = Result<(), TransitionError>;

/// An attribute: its name (after any prefix), whether every snapshot carries it, and how a value
/// sets it.
struct Field<T> {
    name: &'static str,
    required: bool,
    set: fn(&mut T, &str, Option<&Bytes>) -> Set,
}

const fn field<T>(
    name: &'static str,
    required: bool,
    set: fn(&mut T, &str, Option<&Bytes>) -> Set,
) -> Field<T> {
    Field { name, required, set }
}

static GLOBAL: [Field<DollarStoreState>; 7] = [
    field("impl_reviewed", true, |s, _, v| {
        s.impl_reviewed = flag(v);
        Ok(())
    }),
    field("store_paused", true, |s, _, v| {
        s.store_paused = flag(v);
        Ok(())
    }),
    field("hub_paused", true, |s, _, v| {
        s.hub_paused = flag(v);
        Ok(())
    }),
    field("peg_tolerance", true, |s, _, v| {
        s.peg_tolerance = uint(v);
        Ok(())
    }),
    field("max_staleness", true, |s, _, v| {
        s.max_staleness = uint(v);
        Ok(())
    }),
    // Tycho's pause model: present while the pair cannot trade, deleted when it can.
    field("paused", false, |s, _, v| {
        s.paused = v.is_some();
        Ok(())
    }),
    field("block_timestamp", false, |s, n, v| {
        s.timestamp = s.timestamp.max(narrow(n, v)?);
        Ok(())
    }),
];

static TOKEN: [Field<Asset>; 11] = [
    field("pool_id", true, |a, n, v| {
        a.pool_id = narrow(n, v)?;
        Ok(())
    }),
    field("scaling", true, |a, _, v| {
        a.scaling = uint(v);
        Ok(())
    }),
    field("listed", true, |a, _, v| {
        a.listed = flag(v);
        Ok(())
    }),
    field("deposit_paused", true, |a, _, v| {
        a.deposit_paused = flag(v);
        Ok(())
    }),
    field("reserve", true, |a, _, v| {
        a.reserve = uint(v);
        Ok(())
    }),
    // A zero feed address clears the round; a new feed's round follows in the same update.
    field("feed", true, |a, _, v| {
        if uint(v).is_zero() {
            a.feed = None;
        }
        Ok(())
    }),
    field("feed_round_id", false, |a, _, v| {
        round_word(a, v, |f| &mut f.round_id);
        Ok(())
    }),
    field("feed_answer", false, |a, _, v| {
        round_word(a, v, |f| &mut f.answer);
        Ok(())
    }),
    field("feed_updated_at", false, |a, _, v| {
        round_word(a, v, |f| &mut f.updated_at);
        Ok(())
    }),
    field("feed_answered_in_round", false, |a, _, v| {
        round_word(a, v, |f| &mut f.answered_in_round);
        Ok(())
    }),
    field("feed_decimals", false, |a, _, v| {
        round_word(a, v, |f| &mut f.decimals);
        Ok(())
    }),
];

/// Required for a pair with a spoke asset only; the decoder checks that.
static SPOKE: [Field<Spoke>; 4] = [
    field("paused", true, |p, _, v| {
        p.paused = flag(v);
        Ok(())
    }),
    field("status", true, |p, n, v| {
        p.status = narrow(n, v)?;
        Ok(())
    }),
    field("dlrs_reserve", true, |p, _, v| {
        p.dlrs_reserve = uint(v);
        Ok(())
    }),
    field("min_dlrs_reserve", true, |p, _, v| {
        p.min_dlrs_reserve = uint(v);
        Ok(())
    }),
];

static QUEUE: [Field<Queue>; 3] = [
    field("head", true, |q, n, v| {
        q.head = narrow(n, v)?;
        Ok(())
    }),
    field("count", true, |q, _, v| {
        q.count = uint(v);
        Ok(())
    }),
    field("depth", true, |q, _, v| {
        q.depth = uint(v);
        Ok(())
    }),
];

static POSITION: [Field<Position>; 2] = [
    field("amount", false, |p, _, v| {
        p.amount = uint(v);
        Ok(())
    }),
    field("next", false, |p, n, v| {
        p.next = narrow(n, v)?;
        Ok(())
    }),
];

const TOKENS: [&str; 2] = ["t0_", "t1_"];
const QUEUES: [&str; 2] = ["q01_", "q10_"];
const SPOKE_PREFIX: &str = "spoke_";

fn uint(value: Option<&Bytes>) -> U256 {
    value.map_or(U256::ZERO, |v| U256::from_be_slice(v))
}

fn flag(value: Option<&Bytes>) -> bool {
    !uint(value).is_zero()
}

/// A value that must fit a narrower integer: a timestamp, a queue position id, a pool id or a pool
/// status.
fn narrow<T: TryFrom<U256>>(name: &str, value: Option<&Bytes>) -> Result<T, TransitionError> {
    T::try_from(uint(value))
        .map_err(|_err| TransitionError::DecodeError(format!("{name} is out of range")))
}

/// Sets one word of the asset's feed round; a deleted word means the round is gone.
fn round_word(asset: &mut Asset, value: Option<&Bytes>, word: fn(&mut FeedRound) -> &mut U256) {
    match value {
        None => asset.feed = None,
        Some(_) => {
            *word(
                asset
                    .feed
                    .get_or_insert_with(FeedRound::default),
            ) = uint(value)
        }
    }
}

fn find<T>(fields: &'static [Field<T>], name: &str) -> Option<&'static Field<T>> {
    fields.iter().find(|f| f.name == name)
}

/// `name` without one of `prefixes`, and which one it had.
fn indexed<'a>(name: &'a str, prefixes: [&str; 2]) -> Option<(usize, &'a str)> {
    prefixes
        .iter()
        .enumerate()
        .find_map(|(i, prefix)| {
            name.strip_prefix(prefix)
                .map(|rest| (i, rest))
        })
}

/// The attribute `name` names, if the state reads it.
enum Target {
    Global(&'static Field<DollarStoreState>),
    Token(usize, &'static Field<Asset>),
    Spoke(&'static Field<Spoke>),
    Queue(usize, &'static Field<Queue>),
    Position(u64, &'static Field<Position>),
}

fn target(name: &str) -> Option<Target> {
    if let Some(f) = find(&GLOBAL, name) {
        return Some(Target::Global(f));
    }
    if let Some((i, rest)) = indexed(name, TOKENS) {
        return find(&TOKEN, rest).map(|f| Target::Token(i, f));
    }
    if let Some(rest) = name.strip_prefix(SPOKE_PREFIX) {
        return find(&SPOKE, rest).map(Target::Spoke);
    }
    if let Some((q, rest)) = indexed(name, QUEUES) {
        return find(&QUEUE, rest).map(|f| Target::Queue(q, f));
    }
    let (id, rest) = name
        .strip_prefix("pos_")?
        .split_once('_')?;
    Some(Target::Position(id.parse().ok()?, find(&POSITION, rest)?))
}

/// The first attribute every snapshot of a pair carries that `attrs` lacks.
pub(super) fn missing_pair_attribute(attrs: &HashMap<String, Bytes>) -> Option<String> {
    missing(attrs, "", &GLOBAL)
        .or_else(|| {
            TOKENS
                .iter()
                .find_map(|prefix| missing(attrs, prefix, &TOKEN))
        })
        .or_else(|| {
            QUEUES
                .iter()
                .find_map(|prefix| missing(attrs, prefix, &QUEUE))
        })
}

/// The first attribute of the spoke pool, which a pair with a spoke asset carries, that `attrs`
/// lacks.
pub(super) fn missing_spoke_attribute(attrs: &HashMap<String, Bytes>) -> Option<String> {
    missing(attrs, SPOKE_PREFIX, &SPOKE)
}

/// The first required field of `fields` that `attrs` lacks under `prefix`.
fn missing<T>(attrs: &HashMap<String, Bytes>, prefix: &str, fields: &[Field<T>]) -> Option<String> {
    fields
        .iter()
        .filter(|f| f.required)
        .map(|f| format!("{prefix}{}", f.name))
        .find(|name| !attrs.contains_key(name))
}

/// Sets the field `name` names from `value`; `None` is a deleted attribute. A name the state does
/// not read changes nothing.
pub(super) fn apply(state: &mut DollarStoreState, name: &str, value: Option<&Bytes>) -> Set {
    let Some(target) = target(name) else { return Ok(()) };
    if value.is_some_and(|v| v.len() > 32) {
        return Err(TransitionError::DecodeError(format!("{name} is longer than 32 bytes")));
    }
    match target {
        Target::Global(f) => (f.set)(state, name, value),
        Target::Token(i, f) => (f.set)(&mut state.tokens[i], name, value),
        Target::Spoke(f) => match value {
            None => {
                state.spoke = None;
                Ok(())
            }
            Some(_) => (f.set)(
                state
                    .spoke
                    .get_or_insert_with(Spoke::default),
                name,
                value,
            ),
        },
        Target::Queue(q, f) => (f.set)(&mut state.queues[q], name, value),
        Target::Position(id, f) => match value {
            None => {
                state.positions.remove(&id);
                Ok(())
            }
            Some(_) => (f.set)(state.positions.entry(id).or_default(), name, value),
        },
    }
}
