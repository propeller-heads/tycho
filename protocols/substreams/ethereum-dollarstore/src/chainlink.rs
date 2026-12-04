//! Chainlink feed rounds, for a package whose pools gate on a feed's latest answer.
//!
//! It knows nothing of the package that uses it. A package names the feeds it follows and keeps two
//! stores: each feed's source (the contract whose events carry its rounds, its phase and its
//! decimals) and each feed's latest round, the five words of `latestRoundData()` (with `startedAt`
//! left 0) and `decimals()`.
//!
//! Rounds come from `AnswerUpdated` events. For an `EACAggregatorProxy` the source is its current
//! aggregator, and the proxy reports the aggregator's round `r` as round `phase << 64 | r`, the
//! answer and `updatedAt` as the event gives them, and the same id as `answeredInRound`. A feed
//! with no `aggregator()` is not followed, and its asset is refused: a bare aggregator may be
//! access controlled, readable by this package's calls but not by the store.
//!
//! `eth_call`, batched, reads what no event carries: the source, and the round as it stands at the
//! end of the block, so a package needs at most one read per feed and block. It runs when a
//! listing names the feed (so a round from before the package's start block is seen), when the
//! feed writes storage (`confirmAggregator` moves a proxy to a new aggregator and phase), and when
//! the source writes storage in a transaction without an `AnswerUpdated` this module can read (an
//! aggregator that records rounds some other way, reconfigures, or emits a round out of range). An
//! OCR aggregator's `transmit` both writes and emits, so a feed in steady state is followed from
//! its events alone.
use substreams::scalar::BigInt;
use substreams_ethereum::{
    pb::eth::{
        rpc::{RpcCall, RpcCalls, RpcResponse},
        v2::{Block, Log, TransactionTrace},
    },
    rpc::eth_call,
    Event,
};

use crate::{
    abi::chainlink_feed::{events::AnswerUpdated, functions},
    slots::uint_word,
};

/// A round as stored: roundId, answer, startedAt (0), updatedAt, answeredInRound, decimals.
pub const ROUND_WORDS: usize = 6;

/// A feed's source as stored: its address (20 bytes), phase (8 bytes) and decimals (32 bytes).
pub const SOURCE_LEN: usize = 20 + 8 + 32;

/// Why a feed could not be read. Every cause leaves the feed without a source or round, so the
/// pairs offering its asset refuse to trade.
#[derive(Debug, PartialEq)]
pub enum FeedReadError {
    /// `aggregator()` failed: the feed is not an `EACAggregatorProxy`, which this module refuses
    /// for good (a bare aggregator may be access controlled).
    NotAProxy,
    /// `latestRoundData()` failed or returned fewer than five words.
    NoRound,
    /// `decimals()` failed or returned less than a word.
    NoDecimals,
}

impl std::fmt::Display for FeedReadError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::NotAProxy => "aggregator() failed: not an EACAggregatorProxy",
            Self::NoRound => "latestRoundData() failed or returned too little",
            Self::NoDecimals => "decimals() failed or returned too little",
        })
    }
}

/// Reads the feed's source and its latest round in one batch.
pub fn read_feed(feed: &[u8]) -> Result<(Vec<u8>, Vec<u8>), FeedReadError> {
    let calls = RpcCalls {
        calls: [
            functions::Aggregator {}.encode(),
            functions::LatestRoundData {}.encode(),
            functions::Decimals {}.encode(),
        ]
        .into_iter()
        .map(|data| RpcCall { to_addr: feed.to_vec(), data })
        .collect(),
    };
    parse_feed(&eth_call(&calls).responses)
}

/// The source and the latest round, as stored, from the responses to `aggregator()`,
/// `latestRoundData()` and `decimals()`, in that order.
pub fn parse_feed(responses: &[RpcResponse]) -> Result<(Vec<u8>, Vec<u8>), FeedReadError> {
    let answered = |i: usize, len: usize| {
        responses
            .get(i)
            .filter(|r| !r.failed && r.raw.len() >= len)
            .map(|r| r.raw.as_slice())
    };
    let aggregator = answered(0, 32).ok_or(FeedReadError::NotAProxy)?;
    let round = answered(1, 5 * 32).ok_or(FeedReadError::NoRound)?;
    let decimals = answered(2, 32).ok_or(FeedReadError::NoDecimals)?;
    let mut source = aggregator[12..32].to_vec();
    // The round id is `phase << 64 | aggregator round`: bytes 16-23 of its word.
    source.extend_from_slice(&round[16..24]);
    source.extend_from_slice(&decimals[..32]);
    let mut latest = round[..64].to_vec();
    latest.extend_from_slice(&[0u8; 32]);
    latest.extend_from_slice(&round[96..160]);
    latest.extend_from_slice(&decimals[..32]);
    Ok((source, latest))
}

/// The address whose `AnswerUpdated` events carry a stored source's rounds.
pub fn source_address(source: &[u8]) -> Option<&[u8]> {
    (source.len() == SOURCE_LEN).then(|| &source[..20])
}

/// A non-negative event integer that fits in 64 bits.
fn small(value: &BigInt) -> Option<u64> {
    if *value < BigInt::zero() {
        return None;
    }
    let (_, bytes) = value.to_bytes_be();
    if bytes.len() > 8 {
        return None;
    }
    Some(
        bytes
            .iter()
            .fold(0u64, |acc, b| (acc << 8) | *b as u64),
    )
}

/// The round a feed reports after its source's `AnswerUpdated`, if `log` is one. An event whose
/// round or time does not fit in 64 bits (no Chainlink aggregator emits one) is logged and
/// skipped, and `needs_read` then re-reads the round.
pub fn round_from_event(source: &[u8], log: &Log) -> Option<Vec<u8>> {
    if source_address(source)? != log.address.as_slice() {
        return None;
    }
    let event = AnswerUpdated::match_and_decode(log)?;
    let (Some(aggregator_round), Some(updated_at)) =
        (small(&event.round_id), small(&event.updated_at))
    else {
        substreams::log::info!("AnswerUpdated out of range from {}", hex::encode(&log.address));
        return None;
    };
    let phase = u64::from_be_bytes(source[20..28].try_into().ok()?);
    let mut round_id = [0u8; 32];
    round_id[16..24].copy_from_slice(&phase.to_be_bytes());
    round_id[24..].copy_from_slice(&aggregator_round.to_be_bytes());
    // The answer is an indexed int256: its topic is the raw two's-complement word.
    let answer: [u8; 32] = log
        .topics
        .get(1)?
        .as_slice()
        .try_into()
        .ok()?;
    let mut round = Vec::with_capacity(32 * ROUND_WORDS);
    round.extend_from_slice(&round_id);
    round.extend_from_slice(&answer);
    round.extend_from_slice(&[0u8; 32]);
    round.extend_from_slice(&uint_word(updated_at));
    round.extend_from_slice(&round_id);
    round.extend_from_slice(&source[28..60]);
    Some(round)
}

/// Whether a non-reverted call of the transaction writes `account`'s storage.
pub fn writes(tx: &TransactionTrace, account: &[u8]) -> bool {
    tx.calls
        .iter()
        .filter(|call| !call.state_reverted)
        .flat_map(|call| call.storage_changes.iter())
        .any(|change| change.address == account)
}

/// Whether the transaction leaves the feed's round unknown to the events: the source writes
/// storage but logs no `AnswerUpdated` that `round_from_event` reads.
pub fn needs_read(tx: &TransactionTrace, source: &[u8]) -> bool {
    let Some(address) = source_address(source) else { return false };
    writes(tx, address) &&
        !tx.logs_with_calls()
            .any(|(log, _)| round_from_event(source, log).is_some())
}

/// The word `index` of a stored round.
pub fn round_word(round: &[u8], index: usize) -> &[u8] {
    &round[32 * index..32 * (index + 1)]
}

/// The last ordinal at which a non-reverted call of the block writes `account`'s storage.
pub fn last_write_ordinal(block: &Block, account: &[u8]) -> Option<u64> {
    block
        .transactions()
        .flat_map(|tx| tx.calls.iter())
        .filter(|call| !call.state_reverted)
        .flat_map(|call| call.storage_changes.iter())
        .filter(|change| change.address == account)
        .map(|change| change.ordinal)
        .max()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn h(s: &str) -> Vec<u8> {
        hex::decode(s).unwrap()
    }

    // The USDC / USD feed at block 26517900: its round is 0x40000000000000004f (phase 4,
    // aggregator round 79), answer 99986000, updatedAt 1795863647, decimals 8, from
    // `cast call <feed> latestRoundData()`. The aggregator's AnswerUpdated at block 26513291 gives
    // answer 99986000, round 79, updatedAt 1795863647 (`cast logs`).
    const AGGREGATOR: &str = "54bcc589d9743e521c64233706fc8cb36d275b07";

    fn source() -> Vec<u8> {
        let mut source = h(AGGREGATOR);
        source.extend_from_slice(&4u64.to_be_bytes());
        source.extend_from_slice(&uint_word(8));
        source
    }

    fn answer_updated(answer: u32, round: &[u8], updated_at: &[u8]) -> Log {
        let mut word = [0u8; 32];
        word[28..].copy_from_slice(&answer.to_be_bytes());
        Log {
            address: h(AGGREGATOR),
            topics: vec![
                crate::slots::keccak(&[b"AnswerUpdated(int256,uint256,uint256)"]).to_vec(),
                word.to_vec(),
                round.to_vec(),
            ],
            data: updated_at.to_vec(),
            ..Default::default()
        }
    }

    #[test]
    fn an_answer_updated_event_gives_the_proxy_round() {
        let log = answer_updated(99_986_000, &uint_word(79), &uint_word(1_795_863_647));
        let round = round_from_event(&source(), &log).unwrap();
        let round_id = h("000000000000000000000000000000000000000000000004000000000000004f");
        assert_eq!(round_word(&round, 0), round_id.as_slice());
        assert_eq!(round_word(&round, 1), &log.topics[1][..]);
        assert_eq!(round_word(&round, 3), uint_word(1_795_863_647).as_slice());
        assert_eq!(round_word(&round, 4), round_id.as_slice());
        assert_eq!(round_word(&round, 5), uint_word(8).as_slice());
        // Another contract's event is not this feed's.
        let other = Log { address: h(&"11".repeat(20)), ..log };
        assert_eq!(round_from_event(&source(), &other), None);
    }

    /// The USDC / USD feed's answers at block 26517900 (`cast call --block 26517900`).
    fn responses() -> Vec<RpcResponse> {
        [
            "00000000000000000000000054bcc589d9743e521c64233706fc8cb36d275b07",
            "000000000000000000000000000000000000000000000004000000000000004f\
             0000000000000000000000000000000000000000000000000000000005f5aa50\
             000000000000000000000000000000000000000000000000000000006b0ab449\
             000000000000000000000000000000000000000000000000000000006b0ab45f\
             000000000000000000000000000000000000000000000004000000000000004f",
            "0000000000000000000000000000000000000000000000000000000000000008",
        ]
        .into_iter()
        .map(|raw| RpcResponse { raw: h(&raw.replace(' ', "")), failed: false })
        .collect()
    }

    #[test]
    fn a_feed_read_gives_the_source_and_the_round() {
        let (source_read, round) = parse_feed(&responses()).unwrap();
        // The aggregator, the phase from the round id's bytes 16-23, the decimals.
        assert_eq!(source_read, source());
        let round_id = h("000000000000000000000000000000000000000000000004000000000000004f");
        assert_eq!(round_word(&round, 0), round_id.as_slice());
        assert_eq!(round_word(&round, 1), uint_word(99_986_000).as_slice());
        // startedAt is not kept.
        assert_eq!(round_word(&round, 2), [0u8; 32].as_slice());
        assert_eq!(round_word(&round, 3), uint_word(1_795_863_647).as_slice());
        assert_eq!(round_word(&round, 4), round_id.as_slice());
        assert_eq!(round_word(&round, 5), uint_word(8).as_slice());
        // The same round as the AnswerUpdated it follows from.
        let log = answer_updated(99_986_000, &uint_word(79), &uint_word(1_795_863_647));
        assert_eq!(round_from_event(&source_read, &log), Some(round));
    }

    #[test]
    fn each_failed_feed_call_is_named() {
        let failed = |i: usize| {
            let mut responses = responses();
            responses[i].failed = true;
            parse_feed(&responses)
        };
        assert_eq!(failed(0), Err(FeedReadError::NotAProxy));
        assert_eq!(failed(1), Err(FeedReadError::NoRound));
        assert_eq!(failed(2), Err(FeedReadError::NoDecimals));
        let mut short = responses();
        short[1].raw.truncate(4 * 32);
        assert_eq!(parse_feed(&short), Err(FeedReadError::NoRound));
        assert_eq!(parse_feed(&[]), Err(FeedReadError::NotAProxy));
    }

    #[test]
    fn an_event_beyond_64_bits_is_skipped() {
        let huge = [0xffu8; 32];
        let log = answer_updated(1, &huge, &uint_word(1));
        assert_eq!(round_from_event(&source(), &log), None);
        let log = answer_updated(1, &uint_word(1), &huge);
        assert_eq!(round_from_event(&source(), &log), None);
    }

    fn tx(writes_source: bool, logs: Vec<Log>) -> TransactionTrace {
        use substreams_ethereum::pb::eth::v2::{Call, StorageChange};
        let storage_changes = if writes_source {
            vec![StorageChange { address: h(AGGREGATOR), ..Default::default() }]
        } else {
            vec![]
        };
        TransactionTrace {
            calls: vec![Call { storage_changes, logs, ..Default::default() }],
            ..Default::default()
        }
    }

    #[test]
    fn a_source_write_without_a_readable_round_needs_a_read() {
        let event = answer_updated(1, &uint_word(80), &uint_word(1));
        let out_of_range = answer_updated(1, &[0xffu8; 32], &uint_word(1));
        // An OCR transmit: the aggregator writes and emits.
        assert!(!needs_read(&tx(true, vec![event.clone()]), &source()));
        // A write with no round, or with one this module cannot read.
        assert!(needs_read(&tx(true, vec![]), &source()));
        assert!(needs_read(&tx(true, vec![out_of_range]), &source()));
        // No write: nothing changed.
        assert!(!needs_read(&tx(false, vec![]), &source()));
        // No source: the feed is not followed.
        assert!(!needs_read(&tx(true, vec![]), &[]));
    }
}
