//! Tests against the recorded mainnet datasets, which cross the modules, and the helpers the
//! modules' own tests share.
use std::collections::{BTreeMap, HashMap};

use substreams::scalar::BigInt;
use substreams_ethereum::pb::eth::v2 as eth;
use tycho_substreams::prelude::*;

use crate::{
    chainlink::{Round, Source},
    common::*,
    pair_state::*,
    slots::{self, Word},
};

pub(crate) const STORE: &str = "825e1e13d804816b8ccda405f1a7b7915461ddc4";
pub(crate) const USDC: &str = "a0b86991c6218b36c1d19d4a2e9eb0ce3606eb48";
pub(crate) const USDS: &str = "dc035d45d973e3ec169d2276ddab16f1e407384f";
pub(crate) const USDG: &str = "e343167631d89b6ffc58b88d6b7fb0228795491d";
pub(crate) const PYUSD: &str = "6c3ea9036406852006290770bedfcaba0e23a0e8";
pub(crate) const USDG_FEED: &str = "14f0737d6b705259e521ea6e9e3506ac78dbd311";
/// The USDC / USD feed's aggregator at block 26517900. Its round there is 0x40000000000000004f
/// (phase 4, aggregator round 79), answer 99986000, updatedAt 1795863647, decimals 8, from
/// `cast call <feed> latestRoundData()`; its `AnswerUpdated` at block 26513291 gives answer
/// 99986000, round 79, updatedAt 1795863647 (`cast logs`).
pub(crate) const AGGREGATOR: &str = "54bcc589d9743e521c64233706fc8cb36d275b07";
/// The DollarStore implementation the native simulation was checked against: the verified
/// implementation behind the proxy (`slots.rs`'s module doc).
pub(crate) const REVIEWED: &str = "921b754eed24a38834ee2addc96fdd60f500b2d9";

/// The USDC / USD feed's source: `AGGREGATOR`, phase 4 and 8 decimals.
pub(crate) fn usdc_feed_source() -> Source {
    Source {
        address: addr(AGGREGATOR).try_into().unwrap(),
        phase: 4,
        decimals: slots::uint_word(8),
    }
}

pub(crate) fn addr(s: &str) -> Vec<u8> {
    hex::decode(s).unwrap()
}

pub(crate) fn topic(address: &str) -> Vec<u8> {
    let mut topic = vec![0u8; 12];
    topic.extend(addr(address));
    topic
}

pub(crate) fn asset(address: &str, kind: PoolKind) -> Asset {
    Asset { address: addr(address), kind }
}

/// Sorted token pair.
pub(crate) fn pair_of(a: &str, b: &str) -> [Vec<u8>; 2] {
    let mut tokens = [addr(a), addr(b)];
    tokens.sort();
    tokens
}

/// `emitter`'s `AssetListed` of USDG in `pool_id`, with `USDG_FEED`.
pub(crate) fn asset_listed_log(emitter: &str, pool_id: u8) -> eth::Log {
    listing_of(emitter, USDG, pool_id)
}

/// `emitter`'s `AssetListed` of `asset` in `pool_id`, with `USDG_FEED`.
pub(crate) fn listing_of(emitter: &str, asset: &str, pool_id: u8) -> eth::Log {
    let mut pool = [0u8; 32];
    pool[31] = pool_id;
    let mut data = vec![0u8; 31];
    data.push(6); // decimals
    data.extend(topic(USDG_FEED));
    eth::Log {
        address: addr(emitter),
        topics: vec![
            slots::keccak(&[b"AssetListed(address,uint16,uint8,address)"]).to_vec(),
            topic(asset),
            pool.to_vec(),
        ],
        data,
        ..Default::default()
    }
}

/// `emitter`'s `PriceFeedUpdated(USDG, USDG_FEED)`.
pub(crate) fn price_feed_updated_log(emitter: &str) -> eth::Log {
    eth::Log {
        address: addr(emitter),
        topics: vec![
            slots::keccak(&[b"PriceFeedUpdated(address,address)"]).to_vec(),
            topic(USDG),
            topic(USDG_FEED),
        ],
        ..Default::default()
    }
}

pub(crate) fn attributes(values: &[(&str, u128)]) -> BTreeMap<String, Vec<u8>> {
    values
        .iter()
        .map(|(name, value)| (name.to_string(), uint(*value)))
        .collect()
}

/// A listed pair: token 0 with scaling 1, token 1 with scaling 10^12, in `pools`.
pub(crate) fn listed_pair(
    pools: (u128, u128),
    extra: &[(&str, u128)],
) -> BTreeMap<String, Vec<u8>> {
    let mut attrs = attributes(&[
        ("t0_listed", 1),
        ("t1_listed", 1),
        ("t0_scaling", 1),
        ("t1_scaling", 1_000_000_000_000),
        ("t0_pool_id", pools.0),
        ("t1_pool_id", pools.1),
    ]);
    attrs.extend(attributes(extra));
    attrs
}

/// State recorded by
/// `crates/tycho-simulation/tests/assets/dollarstore/fetch_quote_parity_dataset.py` at mainnet
/// blocks, some cases under a storage or feed override that mainnet never had (a pause,
/// a stale feed, queued positions, a funded PYUSD spoke): the raw slots and feed rounds each case
/// read, and the attributes that script derived from them on its own. The same attributes feed the
/// simulation's quote parity test.
pub(crate) struct Recorded {
    pub(crate) slots: HashMap<Word, Word>,
    pub(crate) rounds: HashMap<Vec<u8>, Vec<u8>>,
}

impl State for Recorded {
    fn slot(&self, slot: &Word) -> Word {
        self.slots
            .get(slot)
            .copied()
            .unwrap_or([0u8; 32])
    }

    /// A recorded round that does not decode is a broken dataset: it panics, naming the feed.
    fn round(&self, feed: &[u8]) -> Option<Round> {
        self.rounds.get(feed).map(|round| {
            Round::decode(round).unwrap_or_else(|| {
                panic!("the recorded round of feed {} does not decode", hex::encode(feed))
            })
        })
    }
}

fn word_of(hex_str: &str) -> Word {
    hex::decode(hex_str)
        .unwrap()
        .try_into()
        .unwrap()
}

/// An integer as hex without leading zeros ("0" for zero).
fn canonical(bytes: &[u8]) -> String {
    let hex = hex::encode(bytes);
    let hex = hex.trim_start_matches('0');
    if hex.is_empty() {
        "0".to_string()
    } else {
        hex.to_string()
    }
}

/// A dataset `fetch_quote_parity_dataset.py` writes: the slot dataset (raw slots and rounds per
/// case) or the quote parity dataset (quotes per pair). Every field is decoded once, here.
#[derive(serde::Deserialize)]
struct Dataset {
    cases: Vec<RecordedCase>,
}

#[derive(serde::Deserialize)]
struct RecordedCase {
    name: String,
    /// Only in the slot dataset; written as hex without `0x`.
    #[serde(default, deserialize_with = "slot_words")]
    slots: HashMap<Word, Word>,
    /// Feed to its round's words; only in the slot dataset.
    #[serde(default, deserialize_with = "feed_rounds")]
    rounds: HashMap<Vec<u8>, Vec<u8>>,
    pairs: Vec<RecordedPair>,
}

#[derive(serde::Deserialize)]
struct RecordedPair {
    /// Sorted.
    #[serde(deserialize_with = "sorted_tokens")]
    tokens: [Vec<u8>; 2],
    /// The attributes the script derived, as the package emits them: big-endian, at least one
    /// byte.
    #[serde(deserialize_with = "attribute_values")]
    attributes: BTreeMap<String, Vec<u8>>,
    /// Only in the quote parity dataset.
    #[serde(default)]
    quotes: Vec<RecordedQuote>,
}

/// `getSwapQuote(sell, buy, amount)` on chain.
#[derive(serde::Deserialize)]
struct RecordedQuote {
    #[serde(deserialize_with = "address")]
    sell: Vec<u8>,
    #[serde(deserialize_with = "address")]
    buy: Vec<u8>,
    #[serde(deserialize_with = "decimal")]
    amount: BigInt,
    #[serde(deserialize_with = "decimal")]
    quote: BigInt,
}

fn slot_words<'de, D: serde::Deserializer<'de>>(d: D) -> Result<HashMap<Word, Word>, D::Error> {
    let raw = <HashMap<String, String> as serde::Deserialize>::deserialize(d)?;
    Ok(raw
        .iter()
        .map(|(k, v)| (word_of(k), word_of(v)))
        .collect())
}

fn feed_rounds<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> Result<HashMap<Vec<u8>, Vec<u8>>, D::Error> {
    let raw = <HashMap<String, String> as serde::Deserialize>::deserialize(d)?;
    Ok(raw
        .iter()
        .map(|(k, v)| (hex::decode(&k[2..]).unwrap(), hex::decode(v).unwrap()))
        .collect())
}

fn sorted_tokens<'de, D: serde::Deserializer<'de>>(d: D) -> Result<[Vec<u8>; 2], D::Error> {
    let raw = <Vec<String> as serde::Deserialize>::deserialize(d)?;
    let mut tokens: Vec<Vec<u8>> = raw
        .iter()
        .map(|t| hex::decode(&t[2..]).unwrap())
        .collect();
    tokens.sort();
    tokens
        .try_into()
        .map_err(|_| serde::de::Error::custom("a pair has two tokens"))
}

fn attribute_values<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> Result<BTreeMap<String, Vec<u8>>, D::Error> {
    let raw = <BTreeMap<String, String> as serde::Deserialize>::deserialize(d)?;
    Ok(raw
        .into_iter()
        .map(|(k, v)| (k, trimmed(&hex_value(&v))))
        .collect())
}

fn address<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Vec<u8>, D::Error> {
    let raw = <String as serde::Deserialize>::deserialize(d)?;
    hex::decode(&raw[2..]).map_err(serde::de::Error::custom)
}

fn decimal<'de, D: serde::Deserializer<'de>>(d: D) -> Result<BigInt, D::Error> {
    let raw = <String as serde::Deserialize>::deserialize(d)?;
    raw.parse()
        .map_err(|_| serde::de::Error::custom(format!("not a decimal: {raw}")))
}

/// `amount` of an unbounded swap: `type(uint256).max`.
const UNBOUNDED: &str =
    "115792089237316195423570985008687907853269984665640564039457584007913129639935";

impl Dataset {
    fn case(&self, name: &str) -> &RecordedCase {
        self.cases
            .iter()
            .find(|c| c.name == name)
            .unwrap_or_else(|| panic!("no case {name}"))
    }
}

impl RecordedCase {
    /// The recorded storage and rounds, for `pair_attributes`.
    fn state(&self) -> Recorded {
        Recorded { slots: self.slots.clone(), rounds: self.rounds.clone() }
    }

    /// The pair of tokens `a` and `b`, if the case recorded one.
    fn pair(&self, a: &[u8], b: &[u8]) -> Option<&RecordedPair> {
        self.pairs
            .iter()
            .find(|p| p.tokens.iter().any(|t| t == a) && p.tokens.iter().any(|t| t == b))
    }
}

impl RecordedPair {
    /// The attributes, each as canonical hex.
    fn canonical_attributes(&self) -> BTreeMap<String, String> {
        self.attributes
            .iter()
            .map(|(k, v)| (k.clone(), canonical(v)))
            .collect()
    }
}

fn slot_dataset() -> Dataset {
    serde_json::from_str(include_str!("../tests/slot_dataset.json")).unwrap()
}

/// The simulation's quote parity dataset, recorded by the same script.
fn quote_parity_dataset() -> Dataset {
    serde_json::from_str(include_str!(
        "../../../../crates/tycho-simulation/tests/assets/dollarstore/quote_parity_dataset.json"
    ))
    .unwrap()
}

#[test]
fn test_attributes_match_the_recorded_mainnet_state() {
    let reviewed = vec![addr(REVIEWED)];
    let mut pairs_checked = 0;
    for case in slot_dataset().cases {
        let recorded = case.state();
        for pair in &case.pairs {
            let tokens = &pair.tokens;
            let derived: BTreeMap<String, String> = pair_attributes(&recorded, tokens, &reviewed)
                .into_iter()
                .map(|(k, v)| (k, canonical(&v)))
                .collect();
            assert_eq!(
                derived,
                pair.canonical_attributes(),
                "{}: {}",
                case.name,
                hex::encode(&tokens[1])
            );
            pairs_checked += 1;
        }
    }
    assert!(pairs_checked > 50, "only {pairs_checked} pairs checked");
}

/// A pair's attributes as canonical hex.
type Attributes = BTreeMap<String, String>;

#[test]
fn test_both_datasets_record_the_same_attributes() {
    let pairs = |dataset: Dataset| -> BTreeMap<(String, [Vec<u8>; 2]), Attributes> {
        dataset
            .cases
            .into_iter()
            .flat_map(|case| {
                let name = case.name;
                case.pairs.into_iter().map(move |pair| {
                    ((name.clone(), pair.tokens.clone()), pair.canonical_attributes())
                })
            })
            .collect()
    };
    let (slots, quotes) = (pairs(slot_dataset()), pairs(quote_parity_dataset()));
    assert!(slots.len() > 50, "only {} pairs", slots.len());
    assert_eq!(slots, quotes);
}

/// The balances the Readme's Balances section quotes, from the recorded mainnet state.
#[test]
fn test_balances_match_the_readme_scenarios() {
    let reviewed = vec![addr(REVIEWED)];
    let dataset = slot_dataset();
    let balances = |case_name: &str, a: &str, b: &str| {
        let tokens = pair_of(a, b);
        let state = dataset.case(case_name).state();
        let derived = pair_balances(&pair_attributes(&state, &tokens, &reviewed));
        // By token rather than by sorted index.
        let of = |t: &str| derived[usize::from(tokens[0] != addr(t))].clone();
        (of(a), of(b))
    };
    let n = |v: u64| BigInt::from(v);
    // Scenario 1, block 26400200: the hub's USDC, uncapped through USDC/USDS and capped by the
    // USDG spoke's DLRS reserve through USDC/USDG.
    assert_eq!(balances("after_queue_fills", USDC, USDS).0, n(2_498_271_499_674));
    assert_eq!(balances("after_queue_fills", USDC, USDG).0, n(1_109_731_054_239));
    // Scenario 2: the USDG spoke's reserve, in both of its pairs.
    assert_eq!(balances("after_queue_fills", USDC, USDG).1, n(890_317_625_761));
    assert_eq!(balances("after_queue_fills", USDS, USDG).1, n(890_317_625_761));
    // Scenario 3, block 26299700: 49 USDG of reserve, plus 101 of escrow only in USDC/USDG.
    assert_eq!(balances("launch_queue_blocks_reserves", USDC, USDG).1, n(150_000_000));
    assert_eq!(balances("launch_queue_blocks_reserves", USDS, USDG).1, n(49_000_000));
}

/// A pair's balance of a token is `getSwapQuote` of an unbounded swap for it without the gates:
/// wherever the recorded chain quotes such a swap above zero, the two agree exactly. Where a
/// same-direction queue waits that the reserve cannot settle within eight positions, the reserve
/// is not payable and the balance is the opposite escrow alone.
#[test]
fn test_balances_equal_the_unbounded_quote() {
    let dataset = quote_parity_dataset();
    let balance = |pair: &RecordedPair, buy: &[u8]| -> BigInt {
        pair_balances(&pair.attributes)[usize::from(pair.tokens[0] != buy)].clone()
    };
    let unbounded: BigInt = UNBOUNDED.parse().unwrap();
    let mut compared = 0;
    for case in &dataset.cases {
        for pair in &case.pairs {
            for quote in pair
                .quotes
                .iter()
                .filter(|q| q.amount == unbounded && !q.quote.is_zero())
            {
                assert_eq!(
                    balance(pair, &quote.buy),
                    quote.quote,
                    "{}: {} -> {}",
                    case.name,
                    hex::encode(&quote.sell),
                    hex::encode(&quote.buy)
                );
                compared += 1;
            }
        }
    }
    assert!(compared > 40, "only {compared} directions compared");
    let usdc_of = |case_name: &str| {
        let pair = dataset
            .case(case_name)
            .pair(&addr(USDC), &addr(USDS))
            .unwrap();
        balance(pair, &addr(USDC))
    };
    // USDS -> USDC with two queued USDS -> USDC positions ahead (100,000 and 200,000 units): both
    // settle from the hub's 2,498,271.499674 USDC, leaving 2,198,271.499674.
    assert_eq!(usdc_of("two_positions_settle"), BigInt::from(2_198_271_499_674u64));
    // The second of two positions (1,000,000 then 2,000,000) does not fit in the reserve.
    assert_eq!(usdc_of("second_position_blocks"), BigInt::zero());
    // Nine positions of 1,000 units: more than a swap settles before reaching the reserve.
    assert_eq!(usdc_of("nine_positions_block"), BigInt::zero());
}

/// A `0x`-prefixed hex integer of any length as big-endian bytes.
fn hex_value(value: &str) -> Vec<u8> {
    let digits = &value[2..];
    let padded = if digits.len() % 2 == 1 { format!("0{digits}") } else { digits.to_string() };
    hex::decode(padded).unwrap()
}

#[test]
fn test_a_pause_that_refuses_both_directions_marks_the_pair_paused() {
    let dataset = slot_dataset();
    let reviewed = vec![addr(REVIEWED)];
    let paused = |case_name: &str, a: &str, b: &str| {
        pair_attributes(&dataset.case(case_name).state(), &pair_of(a, b), &reviewed)
            .contains_key("paused")
    };
    // A paused spoke refuses both directions of its pairs (`classifyRoute`).
    assert!(paused("spoke_pool_paused", USDC, USDG));
    assert!(paused("spoke_pool_paused", USDS, USDG));
    assert!(!paused("spoke_pool_paused", USDC, USDS));
    // A paused hub pool fails the inflow check of both tokens of a hub-hub pair only; a spoke's
    // token still trades into the hub.
    assert!(paused("hub_pool_paused", USDC, USDS));
    assert!(!paused("hub_pool_paused", USDC, USDG));

    // From the state of block 26400200, with `edits` written over it.
    let case = dataset.case("after_queue_fills");
    let at = |edits: &[(Word, Word)], a: &str, b: &str| {
        let mut state = case.state();
        for (slot, value) in edits {
            state.slots.insert(*slot, *value);
        }
        pair_attributes(&state, &pair_of(a, b), &reviewed).contains_key("paused")
    };
    // An unlisted token refuses both directions.
    let usdg_config = slots::asset_config(&addr(USDG));
    let mut unlisted = case.state().slot(&usdg_config);
    slots::ASSET_LISTED.set(&mut unlisted, 0);
    assert!(at(&[(usdg_config, unlisted)], USDC, USDG));
    // Gates that each refuse one direction pause the pair together.
    let mut hub_paused = [0u8; 32];
    slots::POOL_PAUSED.set(&mut hub_paused, 1);
    let status_slot = slots::add(&slots::pool(1), slots::POOL_RECEIPT_TOKEN_AND_STATUS);
    let mut winding_down = case.state().slot(&status_slot);
    slots::POOL_STATUS.set(&mut winding_down, slots::POOL_STATUS_WINDING_DOWN);
    let hub = (slots::pool(0), hub_paused);
    let spoke = (status_slot, winding_down);
    // The hub's pause refuses USDC -> USDG, the spoke winding down USDG -> USDC.
    assert!(!at(&[hub], USDC, USDG));
    assert!(!at(&[spoke], USDC, USDG));
    assert!(at(&[hub, spoke], USDC, USDG));
    // Deposits of both tokens paused.
    let deposits_paused = slots::uint_word(1);
    let usdc_deposits = (
        slots::add(&slots::asset_config(&addr(USDC)), slots::ASSET_DEPOSIT_PAUSED),
        deposits_paused,
    );
    let usds_deposits = (
        slots::add(&slots::asset_config(&addr(USDS)), slots::ASSET_DEPOSIT_PAUSED),
        deposits_paused,
    );
    assert!(!at(&[usdc_deposits], USDC, USDS));
    assert!(at(&[usdc_deposits, usds_deposits], USDC, USDS));
}

/// A successful transaction with `logs` in its receipt and one call per `(ordinal, reverted)`
/// writing `account`'s storage.
pub(crate) fn tx_at(
    index: u32,
    logs: Vec<eth::Log>,
    account: &str,
    writes: &[(u64, bool)],
) -> eth::TransactionTrace {
    eth::TransactionTrace {
        index,
        status: 1,
        hash: vec![index as u8; 32],
        receipt: Some(eth::TransactionReceipt { logs, ..Default::default() }),
        calls: writes
            .iter()
            .map(|(ordinal, reverted)| eth::Call {
                state_reverted: *reverted,
                storage_changes: vec![eth::StorageChange {
                    address: addr(account),
                    ordinal: *ordinal,
                    ..Default::default()
                }],
                ..Default::default()
            })
            .collect(),
        ..Default::default()
    }
}

pub(crate) fn with_ordinal(log: eth::Log, ordinal: u64) -> eth::Log {
    eth::Log { ordinal, ..log }
}

/// A USDC/USDS hub pair with `reserve` USDC units and no USDS.
pub(crate) fn usdc_reserve_pair(reserve: u128) -> BTreeMap<String, Vec<u8>> {
    listed_pair((0, 0), &[("t0_reserve", reserve), ("t1_reserve", 0)])
}

/// The changes `emit_pair_changes` emits for the USDC/USDS pair from `before` to `after`.
pub(crate) fn emitted(
    before: Option<&BTreeMap<String, Vec<u8>>>,
    after: &BTreeMap<String, Vec<u8>>,
) -> Option<TransactionChanges> {
    let mut builder =
        TransactionChangesBuilder::new(&Transaction { hash: vec![1; 32], ..Default::default() });
    emit_pair_changes(&mut builder, &addr(STORE), &[addr(USDC), addr(USDS)], before, after);
    builder.build()
}
