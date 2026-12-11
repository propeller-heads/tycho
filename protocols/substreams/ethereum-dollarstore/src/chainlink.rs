//! Chainlink feed rounds, for a package whose pools gate on a feed's latest answer.
//!
//! It knows nothing of the package that uses it but the attribute names a round goes under
//! (`Round::attributes`). A package names the feeds it follows and keeps two
//! stores: each feed's source (the contract whose events carry its rounds, its phase and its
//! decimals) and each feed's latest round, the five words of `latestRoundData()` (with `startedAt`
//! left 0) and `decimals()`, stored as `Source::encode` and `Round::encode` write them.
//!
//! Rounds come from `AnswerUpdated` events. For an `EACAggregatorProxy` the source is its current
//! aggregator, and the proxy reports the aggregator's round `r` as round `phase << 64 | r`, the
//! answer and `updatedAt` as the event gives them, and the same id as `answeredInRound`. A feed
//! with no `aggregator()` gets no source, and its asset is refused: a bare aggregator may be
//! access controlled, readable by this package's calls but not by the store. A package that keeps
//! following such a feed reads it again whenever it writes storage.
//!
//! A batched `eth_call` reads what no event carries: the source, and the round as it stands at the
//! end of the block. A package therefore needs at most one read per feed and block. It reads:
//! - when a store `AssetListed` or `PriceFeedUpdated` names the feed, so a round from before the
//!   package started following it is seen;
//! - when the feed writes storage, as `confirmAggregator` does when it moves a proxy to a new
//!   aggregator and phase;
//! - when the source writes storage in a transaction without an `AnswerUpdated` this module can
//!   read: an aggregator that records rounds some other way, reconfigures, or emits a round out of
//!   range.
//!
//! An OCR2 aggregator's `transmit` both writes its round and emits `AnswerUpdated`
//! (`OCR2Aggregator._report`, in the verified source of each listed feed's aggregator), so a feed
//! in steady state is followed from its events alone.
use substreams_ethereum::{
    pb::eth::{
        rpc::{RpcCall, RpcCalls, RpcResponse},
        v2::{Log, TransactionTrace},
    },
    rpc::eth_call,
    Event,
};

use crate::{
    abi::chainlink_feed::{events::AnswerUpdated, functions},
    slots::{uint_word, Word},
    trace,
};

/// A feed's source: the contract whose `AnswerUpdated` events carry its rounds, the phase the feed
/// reports them under, and the feed's `decimals()` word.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Source {
    pub(crate) address: [u8; 20],
    pub(crate) phase: u64,
    pub(crate) decimals: Word,
}

impl Source {
    /// Stored length: the address, the phase (8 bytes) and the decimals word.
    const LEN: usize = 20 + 8 + 32;

    /// The source as a package stores it.
    pub(crate) fn encode(&self) -> Vec<u8> {
        let mut bytes = Vec::with_capacity(Self::LEN);
        bytes.extend_from_slice(&self.address);
        bytes.extend_from_slice(&self.phase.to_be_bytes());
        bytes.extend_from_slice(&self.decimals);
        bytes
    }

    /// A stored source; `None` for a value that is not one, such as the empty value of a feed
    /// that could not be read.
    pub(crate) fn decode(bytes: &[u8]) -> Option<Self> {
        let bytes: &[u8; Self::LEN] = bytes.try_into().ok()?;
        // The length is checked: every slice below fits its array.
        Some(Self {
            address: bytes[..20].try_into().unwrap(),
            phase: u64::from_be_bytes(bytes[20..28].try_into().unwrap()),
            decimals: bytes[28..].try_into().unwrap(),
        })
    }
}

/// Bytes of a proxy round id `phase << 64 | aggregator round` that hold the phase.
const PHASE: std::ops::Range<usize> = 16..24;

/// A feed's latest round: the words of `latestRoundData()` but `startedAt`, and `decimals()`.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Round {
    round_id: Word,
    /// The int256 answer, as its two's-complement word.
    answer: Word,
    updated_at: Word,
    answered_in_round: Word,
    decimals: Word,
}

impl Round {
    /// Stored length: six words, with `startedAt` kept as a zero word in its ABI position.
    const LEN: usize = 6 * 32;

    /// The round as a package stores it: roundId, answer, startedAt (0), updatedAt,
    /// answeredInRound, decimals.
    pub(crate) fn encode(&self) -> Vec<u8> {
        let mut bytes = Vec::with_capacity(Self::LEN);
        for word in
            [&self.round_id, &self.answer, &[0u8; 32], &self.updated_at, &self.answered_in_round]
        {
            bytes.extend_from_slice(word);
        }
        bytes.extend_from_slice(&self.decimals);
        bytes
    }

    /// A stored round; `None` for a value that is not one, such as the empty value of a feed that
    /// could not be read.
    pub(crate) fn decode(bytes: &[u8]) -> Option<Self> {
        let bytes: &[u8; Self::LEN] = bytes.try_into().ok()?;
        // The length is checked: every word fits.
        let at = |i: usize| -> Word {
            bytes[32 * i..32 * (i + 1)]
                .try_into()
                .unwrap()
        };
        Some(Self {
            round_id: at(0),
            answer: at(1),
            updated_at: at(3),
            answered_in_round: at(4),
            decimals: at(5),
        })
    }

    /// The round's fields under the attribute names a pair gives them, after its token prefix.
    pub(crate) fn attributes(&self) -> [(&'static str, &Word); 5] {
        [
            ("feed_round_id", &self.round_id),
            ("feed_answer", &self.answer),
            ("feed_updated_at", &self.updated_at),
            ("feed_answered_in_round", &self.answered_in_round),
            ("feed_decimals", &self.decimals),
        ]
    }
}

/// Why a feed could not be read. Every cause leaves the feed without a source or round, so the
/// pairs offering its asset refuse to trade.
#[derive(Debug, PartialEq)]
pub(crate) enum FeedReadError {
    /// `aggregator()` failed: the feed is not an `EACAggregatorProxy`, which this module refuses
    /// (a bare aggregator may be access controlled) for as long as `aggregator()` fails.
    NotAProxy,
    /// `latestRoundData()` failed or returned an answer that does not decode.
    NoRound,
    /// `decimals()` failed or returned an answer that does not decode.
    NoDecimals,
}

impl std::fmt::Display for FeedReadError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::NotAProxy => "aggregator() failed: not an EACAggregatorProxy",
            Self::NoRound => "latestRoundData() failed or returned an answer that does not decode",
            Self::NoDecimals => "decimals() failed or returned an answer that does not decode",
        })
    }
}

/// Reads the feed's source and its latest round in one batch.
pub(crate) fn read_feed(feed: &[u8]) -> Result<(Source, Round), FeedReadError> {
    parse_feed(&eth_call(&feed_calls(feed)).responses)
}

/// The batch `read_feed` sends: `aggregator()`, `latestRoundData()` and `decimals()`, in the order
/// `parse_feed` reads their answers.
pub(crate) fn feed_calls(feed: &[u8]) -> RpcCalls {
    RpcCalls {
        calls: [
            functions::Aggregator {}.encode(),
            functions::LatestRoundData {}.encode(),
            functions::Decimals {}.encode(),
        ]
        .into_iter()
        .map(|data| RpcCall { to_addr: feed.to_vec(), data })
        .collect(),
    }
}

/// The source and the latest round from the answers to `feed_calls`, in its order. Each answer
/// must decode as its function's output; the words kept are the answer's own ABI words.
pub(crate) fn parse_feed(responses: &[RpcResponse]) -> Result<(Source, Round), FeedReadError> {
    let answered = |i: usize| {
        responses
            .get(i)
            .filter(|r| !r.failed)
            .map(|r| r.raw.as_slice())
    };
    let aggregator = answered(0)
        .filter(|raw| functions::Aggregator::output(raw).is_ok())
        .ok_or(FeedReadError::NotAProxy)?;
    let round = answered(1)
        .filter(|raw| functions::LatestRoundData::output(raw).is_ok())
        .ok_or(FeedReadError::NoRound)?;
    let decimals = answered(2)
        .filter(|raw| functions::Decimals::output(raw).is_ok())
        .ok_or(FeedReadError::NoDecimals)?;
    // Each output decoded, so each answer holds its words.
    let word = |raw: &[u8], i: usize| -> Word {
        raw[32 * i..32 * (i + 1)]
            .try_into()
            .unwrap()
    };
    let round_id = word(round, 0);
    let decimals = word(decimals, 0);
    let source = Source {
        address: aggregator[12..32].try_into().unwrap(),
        phase: u64::from_be_bytes(round_id[PHASE].try_into().unwrap()),
        decimals,
    };
    let round = Round {
        round_id,
        answer: word(round, 1),
        updated_at: word(round, 3),
        answered_in_round: word(round, 4),
        decimals,
    };
    Ok((source, round))
}

/// The round a feed reports after its source's `AnswerUpdated`, if `log` is one. This function
/// logs and skips an event whose round or time does not fit in 64 bits (no Chainlink aggregator
/// emits one), and `needs_read` then re-reads the round.
pub(crate) fn round_from_event(source: &Source, log: &Log) -> Option<Round> {
    if source.address.as_slice() != log.address.as_slice() {
        return None;
    }
    let event = AnswerUpdated::match_and_decode(log)?;
    let (Some(aggregator_round), Some(updated_at)) =
        (u64::try_from(&event.round_id).ok(), u64::try_from(&event.updated_at).ok())
    else {
        substreams::log::info!("AnswerUpdated out of range from {}", hex::encode(&log.address));
        return None;
    };
    let mut round_id = [0u8; 32];
    round_id[PHASE].copy_from_slice(&source.phase.to_be_bytes());
    round_id[24..].copy_from_slice(&aggregator_round.to_be_bytes());
    // The answer is an indexed int256: its topic is the raw two's-complement word.
    let answer: Word = log
        .topics
        .get(1)?
        .as_slice()
        .try_into()
        .ok()?;
    Some(Round {
        round_id,
        answer,
        updated_at: uint_word(updated_at),
        answered_in_round: round_id,
        decimals: source.decimals,
    })
}

/// Whether the transaction leaves the feed's round unknown to the events: the source writes
/// storage but logs no `AnswerUpdated` that `round_from_event` reads.
pub(crate) fn needs_read(tx: &TransactionTrace, source: &Source) -> bool {
    trace::storage_writes(tx).any(|change| change.address == source.address) &&
        !trace::logs(tx).any(|log| round_from_event(source, log).is_some())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::{addr, usdc_feed_source, AGGREGATOR};

    fn answer_updated(answer: u32, round: &[u8], updated_at: &[u8]) -> Log {
        let mut word = [0u8; 32];
        word[28..].copy_from_slice(&answer.to_be_bytes());
        Log {
            address: addr(AGGREGATOR),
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
    fn test_an_answer_updated_event_gives_the_proxy_round() {
        let log = answer_updated(99_986_000, &uint_word(79), &uint_word(1_795_863_647));
        let round = round_from_event(&usdc_feed_source(), &log).unwrap();
        let round_id = addr("000000000000000000000000000000000000000000000004000000000000004f");
        assert_eq!(round.round_id.as_slice(), round_id.as_slice());
        assert_eq!(round.answer.as_slice(), &log.topics[1][..]);
        assert_eq!(round.updated_at, uint_word(1_795_863_647));
        assert_eq!(round.answered_in_round.as_slice(), round_id.as_slice());
        assert_eq!(round.decimals, uint_word(8));
        // Another contract's event is not this feed's.
        let other = Log { address: addr(&"11".repeat(20)), ..log };
        assert_eq!(round_from_event(&usdc_feed_source(), &other), None);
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
        .map(|raw| RpcResponse { raw: addr(&raw.replace(' ', "")), failed: false })
        .collect()
    }

    #[test]
    fn test_a_feed_read_gives_the_source_and_the_round() {
        let (source_read, round) = parse_feed(&responses()).unwrap();
        // The aggregator, the phase from the round id's bytes 16-23, the decimals.
        assert_eq!(source_read, usdc_feed_source());
        let round_id = addr("000000000000000000000000000000000000000000000004000000000000004f");
        assert_eq!(round.round_id.as_slice(), round_id.as_slice());
        assert_eq!(round.answer, uint_word(99_986_000));
        assert_eq!(round.updated_at, uint_word(1_795_863_647));
        assert_eq!(round.answered_in_round.as_slice(), round_id.as_slice());
        assert_eq!(round.decimals, uint_word(8));
        // Stored as the ABI words, with startedAt kept as zero.
        let stored = round.encode();
        let raw = &responses()[1].raw;
        assert_eq!(&stored[..64], &raw[..64]);
        assert_eq!(&stored[64..96], [0u8; 32].as_slice());
        assert_eq!(&stored[96..160], &raw[96..160]);
        assert_eq!(&stored[160..], uint_word(8).as_slice());
        // The same round as the AnswerUpdated it follows from.
        let log = answer_updated(99_986_000, &uint_word(79), &uint_word(1_795_863_647));
        assert_eq!(round_from_event(&source_read, &log), Some(round));
    }

    #[test]
    fn test_a_source_is_stored_as_address_phase_and_decimals() {
        let mut expected = addr(AGGREGATOR);
        expected.extend_from_slice(&[0, 0, 0, 0, 0, 0, 0, 4]);
        expected.extend_from_slice(&uint_word(8));
        assert_eq!(usdc_feed_source().encode(), expected);
        assert_eq!(Source::decode(&expected), Some(usdc_feed_source()));
    }

    #[test]
    fn test_a_stored_round_decodes_to_itself() {
        let (_, round) = parse_feed(&responses()).unwrap();
        assert_eq!(Round::decode(&round.encode()), Some(round));
    }

    #[test]
    fn test_a_stored_value_of_another_length_is_not_a_source_or_round() {
        let source = usdc_feed_source().encode();
        let (_, round) = parse_feed(&responses()).unwrap();
        let round = round.encode();
        // A feed that could not be read is stored empty.
        assert_eq!(Source::decode(&[]), None);
        assert_eq!(Round::decode(&[]), None);
        assert_eq!(Source::decode(&source[..59]), None);
        assert_eq!(Source::decode(&[source.as_slice(), &[0]].concat()), None);
        assert_eq!(Round::decode(&round[..191]), None);
        assert_eq!(Round::decode(&[round.as_slice(), &[0]].concat()), None);
    }

    #[test]
    fn test_a_negative_answer_keeps_its_twos_complement_word() {
        let mut responses = responses();
        // answer = -1
        responses[1].raw[32..64].fill(0xff);
        let (_, round) = parse_feed(&responses).unwrap();
        assert_eq!(round.answer, [0xffu8; 32]);
        assert_eq!(&round.encode()[32..64], &responses[1].raw[32..64]);
    }

    #[test]
    fn test_the_batch_asks_in_the_order_the_answers_are_read() {
        let feed = addr(AGGREGATOR);
        let calls = feed_calls(&feed).calls;
        let selectors: Vec<&[u8]> = calls
            .iter()
            .map(|call| &call.data[..4])
            .collect();
        let selector = |signature: &[u8]| crate::slots::keccak(&[signature])[..4].to_vec();
        assert_eq!(
            selectors,
            vec![
                selector(b"aggregator()").as_slice(),
                selector(b"latestRoundData()").as_slice(),
                selector(b"decimals()").as_slice(),
            ]
        );
        assert!(calls
            .iter()
            .all(|call| call.to_addr == feed));
    }

    #[test]
    fn test_each_failed_feed_call_is_named() {
        let failed = |i: usize| {
            let mut responses = responses();
            responses[i].failed = true;
            parse_feed(&responses)
        };
        assert_eq!(failed(0), Err(FeedReadError::NotAProxy));
        assert_eq!(failed(1), Err(FeedReadError::NoRound));
        assert_eq!(failed(2), Err(FeedReadError::NoDecimals));
        let short = |i: usize, len: usize| {
            let mut responses = responses();
            responses[i].raw.truncate(len);
            parse_feed(&responses)
        };
        assert_eq!(short(0, 31), Err(FeedReadError::NotAProxy));
        assert_eq!(short(1, 4 * 32), Err(FeedReadError::NoRound));
        assert_eq!(short(2, 31), Err(FeedReadError::NoDecimals));
        assert_eq!(parse_feed(&[]), Err(FeedReadError::NotAProxy));
    }

    #[test]
    fn test_an_event_beyond_64_bits_is_skipped() {
        let huge = [0xffu8; 32];
        let log = answer_updated(1, &huge, &uint_word(1));
        assert_eq!(round_from_event(&usdc_feed_source(), &log), None);
        let log = answer_updated(1, &uint_word(1), &huge);
        assert_eq!(round_from_event(&usdc_feed_source(), &log), None);
    }

    fn tx(writes_source: bool, logs: Vec<Log>) -> TransactionTrace {
        use substreams_ethereum::pb::eth::v2::{Call, StorageChange, TransactionReceipt};
        let storage_changes = if writes_source {
            vec![StorageChange { address: addr(AGGREGATOR), ..Default::default() }]
        } else {
            vec![]
        };
        TransactionTrace {
            calls: vec![Call { storage_changes, ..Default::default() }],
            receipt: Some(TransactionReceipt { logs, ..Default::default() }),
            ..Default::default()
        }
    }

    #[test]
    fn test_a_source_write_without_a_readable_round_needs_a_read() {
        let event = answer_updated(1, &uint_word(80), &uint_word(1));
        let out_of_range = answer_updated(1, &[0xffu8; 32], &uint_word(1));
        // An OCR transmit: the aggregator writes and emits.
        assert!(!needs_read(&tx(true, vec![event.clone()]), &usdc_feed_source()));
        // A write with no round, or with one this module cannot read.
        assert!(needs_read(&tx(true, vec![]), &usdc_feed_source()));
        assert!(needs_read(&tx(true, vec![out_of_range]), &usdc_feed_source()));
        // No write: nothing changed.
        assert!(!needs_read(&tx(false, vec![]), &usdc_feed_source()));
    }
}
