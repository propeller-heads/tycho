//! Tests across the modules.
use std::collections::{BTreeMap, HashMap};

use substreams::scalar::BigInt;
use substreams_ethereum::pb::eth::v2 as eth;
use tycho_substreams::prelude::*;

use crate::{
    common::*,
    pair_state::*,
    slots::{self, Word},
};

const STORE: &str = "825e1e13d804816b8ccda405f1a7b7915461ddc4";
const USDC: &str = "a0b86991c6218b36c1d19d4a2e9eb0ce3606eb48";
const USDS: &str = "dc035d45d973e3ec169d2276ddab16f1e407384f";
const USDG: &str = "e343167631d89b6ffc58b88d6b7fb0228795491d";
const PYUSD: &str = "6c3ea9036406852006290770bedfcaba0e23a0e8";
const USDG_FEED: &str = "14f0737d6b705259e521ea6e9e3506ac78dbd311";

fn addr(s: &str) -> Vec<u8> {
    hex::decode(s).unwrap()
}

fn topic(address: &str) -> Vec<u8> {
    let mut topic = vec![0u8; 12];
    topic.extend(addr(address));
    topic
}

fn asset(address: &str, kind: PoolKind) -> Asset {
    Asset { address: addr(address), kind, feed: addr(USDG_FEED) }
}

#[test]
fn pair_id_matches_chain() {
    // cast keccak $(cast concat-hex <store> <usdc> <usdg>)
    assert_eq!(
        pair_id(&addr(STORE), &addr(USDG), &addr(USDC)),
        "0x097cc630397efe83d759e75de6f9f996bb350abdd015a099f837a2a69c42d5e4"
    );
    assert_eq!(
        pair_id(&addr(STORE), &addr(USDC), &addr(USDS)),
        "0x48883064a1a16978e8857f235d726998fd83be81c77ef5303f7b5d151b7e0b1a"
    );
}

#[test]
fn parse_assets_keeps_first_kind_and_latest_feed() {
    let old_feed = "1111111111111111111111111111111111111111";
    let entries = vec![
        format!("{USDC}:h:{USDG_FEED}"),
        format!("{USDG}:s:{old_feed}"),
        format!("{USDG}:h:{old_feed}"),
        format!("{USDG}:f:{USDG_FEED}"),
    ];
    assert_eq!(
        parse_assets(Some(entries.clone())),
        vec![asset(USDC, PoolKind::Hub), asset(USDG, PoolKind::Spoke)]
    );
    assert_eq!(followed_feeds(Some(entries)), vec![addr(USDG_FEED), addr(old_feed)]);
    assert!(parse_assets(None).is_empty());
}

#[test]
fn pairs_exclude_spoke_to_spoke() {
    let assets = vec![
        asset(USDC, PoolKind::Hub),
        asset(USDS, PoolKind::Hub),
        asset(USDG, PoolKind::Spoke),
        asset(PYUSD, PoolKind::Spoke),
    ];
    let of = |i: usize| {
        partners(&assets[i], &assets)
            .map(|a| hex::encode(&a.address))
            .collect::<Vec<_>>()
    };
    assert_eq!(of(0), vec![USDS, USDG, PYUSD]);
    assert_eq!(of(2), vec![USDC, USDS]);
    assert_eq!(pairs(&assets).len(), 5);
}

fn asset_listed_log(emitter: &str, pool_id: u8) -> eth::Log {
    let mut pool = [0u8; 32];
    pool[31] = pool_id;
    let mut data = vec![0u8; 31];
    data.push(6); // decimals
    data.extend(topic(USDG_FEED));
    eth::Log {
        address: addr(emitter),
        topics: vec![
            slots::keccak(&[b"AssetListed(address,uint16,uint8,address)"]).to_vec(),
            topic(USDG),
            pool.to_vec(),
        ],
        data,
        ..Default::default()
    }
}

#[test]
fn asset_listed_reads_kind_and_feed() {
    assert_eq!(
        asset_listed(&asset_listed_log(STORE, 1), &addr(STORE)),
        Some((asset(USDG, PoolKind::Spoke), addr(USDG_FEED)))
    );
    assert_eq!(
        asset_listed(&asset_listed_log(STORE, 0), &addr(STORE)).map(|(a, _)| a.kind),
        Some(PoolKind::Hub)
    );
    assert_eq!(asset_listed(&asset_listed_log(USDC, 1), &addr(STORE)), None);
}

#[test]
fn price_feed_updated_reads_asset_and_feed() {
    let log = eth::Log {
        address: addr(STORE),
        topics: vec![
            slots::keccak(&[b"PriceFeedUpdated(address,address)"]).to_vec(),
            topic(USDG),
            topic(USDG_FEED),
        ],
        ..Default::default()
    };
    assert_eq!(price_feed_updated(&log, &addr(STORE)), Some((addr(USDG), addr(USDG_FEED))));
}

#[test]
fn config_reads_both_params() {
    let both =
        config(&format!("dollar_store={STORE}&reviewed_implementations={USDC},{USDS}")).unwrap();
    assert_eq!(both.dollar_store, addr(STORE));
    assert_eq!(both.reviewed_implementations, vec![addr(USDC), addr(USDS)]);
    // Only map_protocol_changes is given the implementations.
    let store_only = config(&format!("dollar_store={STORE}")).unwrap();
    assert!(store_only
        .reviewed_implementations
        .is_empty());
    assert!(config("dollar_store=zz").is_err());
}

#[test]
fn trimmed_keeps_one_byte() {
    assert_eq!(trimmed(&[0, 0, 1, 2]), vec![1, 2]);
    assert_eq!(trimmed(&[0, 0]), vec![0]);
    assert_eq!(uint(0), vec![0]);
}

#[test]
fn attribute_changes_create_update_and_delete() {
    let before = BTreeMap::from([
        ("a".to_string(), vec![1]),
        ("b".to_string(), vec![2]),
        ("gone".to_string(), vec![3]),
    ]);
    let after = BTreeMap::from([
        ("a".to_string(), vec![1]),
        ("b".to_string(), vec![9]),
        ("new".to_string(), vec![4]),
    ]);
    let changes: Vec<(String, i32)> = attribute_changes(&before, &after)
        .into_iter()
        .map(|a| (a.name, a.change))
        .collect();
    assert_eq!(
        changes,
        vec![
            ("b".to_string(), ChangeType::Update.into()),
            ("new".to_string(), ChangeType::Creation.into()),
            ("gone".to_string(), ChangeType::Deletion.into()),
        ]
    );
}

fn attributes(values: &[(&str, u128)]) -> BTreeMap<String, Vec<u8>> {
    values
        .iter()
        .map(|(name, value)| (name.to_string(), uint(*value)))
        .collect()
}

/// A listed pair: token 0 with scaling 1, token 1 with scaling 10^12, in `pools`.
fn listed_pair(pools: (u128, u128), extra: &[(&str, u128)]) -> BTreeMap<String, Vec<u8>> {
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

#[test]
fn a_pair_reports_its_payout_reserve_and_the_escrow_a_swap_fills_first() {
    // Hub-hub: each token's own reserve, plus the queue offering it, in token units.
    let hub = listed_pair((0, 0), &[("t0_reserve", 10), ("t1_reserve", 20), ("q01_depth", 3)]);
    assert_eq!(
        pair_balances(&hub),
        [BigInt::from(13), BigInt::from(20) * BigInt::from(1_000_000_000_000u64)]
    );
    // Hub token 0 paid for spoke token 1: capped by the spoke's DLRS reserve above its minimum.
    let spoke = |min: u128| {
        listed_pair(
            (0, 1),
            &[
                ("t0_reserve", 100),
                ("spoke_dlrs_reserve", 30),
                ("spoke_min_dlrs_reserve", min),
                ("q01_depth", 5),
            ],
        )
    };
    assert_eq!(pair_balances(&spoke(10))[0], BigInt::from(25));
    // A minimum above the DLRS reserve leaves only the escrow.
    assert_eq!(pair_balances(&spoke(40))[0], BigInt::from(5));
    // Unlisted: nothing, as getQueueDepth reports.
    let mut delisted = hub.clone();
    delisted.insert("t1_listed".to_string(), uint(0));
    assert_eq!(pair_balances(&delisted), [BigInt::zero(), BigInt::zero()]);
    assert_eq!(balance_bytes(&BigInt::zero()), vec![0]);
}

#[test]
fn asset_entries_round_trip() {
    for kind in [Some(PoolKind::Hub), Some(PoolKind::Spoke), None] {
        let entry = AssetEntry { asset: addr(USDG), kind, feed: addr(USDG_FEED) };
        assert_eq!(AssetEntry::decode(&entry.encode()), entry);
    }
    assert_eq!(
        AssetEntry { asset: addr(USDC), kind: None, feed: addr(USDG_FEED) }.encode(),
        format!("{USDC}:f:{USDG_FEED}")
    );
}

/// Mainnet state recorded by
/// `crates/tycho-simulation/tests/assets/dollarstore/fetch_quote_parity_dataset.py`: the raw
/// slots and feed rounds each case read, and the attributes that script derived from them on
/// its own. The same attributes feed the simulation's quote parity test.
struct Recorded {
    slots: HashMap<Word, Word>,
    rounds: HashMap<Vec<u8>, Vec<u8>>,
}

impl State for Recorded {
    fn slot(&self, slot: &Word) -> Word {
        self.slots
            .get(slot)
            .copied()
            .unwrap_or([0u8; 32])
    }

    fn round(&self, feed: &[u8]) -> Option<Vec<u8>> {
        self.rounds.get(feed).cloned()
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

const REVIEWED: &str = "921b754eed24a38834ee2addc96fdd60f500b2d9";

fn slot_dataset() -> serde_json::Value {
    serde_json::from_str(include_str!("../tests/slot_dataset.json")).unwrap()
}

/// The simulation's quote parity dataset, recorded by the same script.
fn quote_parity_dataset() -> serde_json::Value {
    serde_json::from_str(include_str!(
        "../../../../crates/tycho-simulation/tests/assets/dollarstore/quote_parity_dataset.json"
    ))
    .unwrap()
}

fn recorded(case: &serde_json::Value) -> Recorded {
    Recorded {
        slots: case["slots"]
            .as_object()
            .unwrap()
            .iter()
            .map(|(k, v)| (word_of(k), word_of(v.as_str().unwrap())))
            .collect(),
        rounds: case["rounds"]
            .as_object()
            .unwrap()
            .iter()
            .map(|(k, v)| {
                (hex::decode(&k[2..]).unwrap(), hex::decode(v.as_str().unwrap()).unwrap())
            })
            .collect(),
    }
}

/// A recorded pair's tokens, sorted.
fn tokens_of(pair: &serde_json::Value) -> [Vec<u8>; 2] {
    let mut tokens: Vec<Vec<u8>> = pair["tokens"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| hex::decode(&t.as_str().unwrap()[2..]).unwrap())
        .collect();
    tokens.sort();
    tokens.try_into().unwrap()
}

/// A recorded pair's attributes, each value as canonical hex.
fn recorded_attributes(pair: &serde_json::Value) -> BTreeMap<String, String> {
    pair["attributes"]
        .as_object()
        .unwrap()
        .iter()
        .map(|(k, v)| {
            let hex = v.as_str().unwrap()[2..].trim_start_matches('0');
            (k.clone(), if hex.is_empty() { "0".to_string() } else { hex.to_string() })
        })
        .collect()
}

#[test]
fn attributes_match_the_recorded_mainnet_state() {
    let reviewed = vec![addr(REVIEWED)];
    let mut pairs_checked = 0;
    for case in slot_dataset()["cases"]
        .as_array()
        .unwrap()
    {
        let name = case["name"].as_str().unwrap();
        let recorded = recorded(case);
        for pair in case["pairs"].as_array().unwrap() {
            let tokens = tokens_of(pair);
            let derived: BTreeMap<String, String> = pair_attributes(&recorded, &tokens, &reviewed)
                .into_iter()
                .map(|(k, v)| (k, canonical(&v)))
                .collect();
            assert_eq!(derived, recorded_attributes(pair), "{name}: {}", hex::encode(&tokens[1]));
            pairs_checked += 1;
        }
    }
    assert!(pairs_checked > 50, "only {pairs_checked} pairs checked");
}

#[test]
fn both_datasets_record_the_same_attributes() {
    let pairs = |dataset: serde_json::Value| -> BTreeMap<(String, [Vec<u8>; 2]), _> {
        dataset["cases"]
            .as_array()
            .unwrap()
            .iter()
            .flat_map(|case| {
                let name = case["name"]
                    .as_str()
                    .unwrap()
                    .to_string();
                case["pairs"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(move |pair| ((name.clone(), tokens_of(pair)), recorded_attributes(pair)))
            })
            .collect()
    };
    let (slots, quotes) = (pairs(slot_dataset()), pairs(quote_parity_dataset()));
    assert!(slots.len() > 50, "only {} pairs", slots.len());
    assert_eq!(slots, quotes);
}

/// The balances the Readme's Balances section quotes, from the recorded mainnet state.
#[test]
fn balances_match_the_readme_scenarios() {
    let reviewed = vec![addr(REVIEWED)];
    let dataset = slot_dataset();
    let balances = |case_name: &str, a: &str, b: &str| {
        let case = dataset["cases"]
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["name"] == case_name)
            .unwrap();
        let mut tokens = [addr(a), addr(b)];
        tokens.sort();
        let derived = pair_balances(&pair_attributes(&recorded(case), &tokens, &reviewed));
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

#[test]
fn an_unreviewed_implementation_or_a_store_pause_marks_every_pair_paused() {
    let reviewed = addr("921b754eed24a38834ee2addc96fdd60f500b2d9");
    let tokens = [addr(USDC), addr(USDS)];
    let at = |implementation: &[u8], paused: bool| {
        let mut slots = HashMap::new();
        slots.insert(slots::IMPLEMENTATION, slots::address_word(implementation));
        if paused {
            slots.insert(slots::PAUSABLE, slots::uint_word(1));
        }
        pair_attributes(
            &Recorded { slots, rounds: HashMap::new() },
            &tokens,
            std::slice::from_ref(&reviewed),
        )
    };
    let normal = at(&reviewed, false);
    assert_eq!(normal["impl_reviewed"], vec![1]);
    assert!(!normal.contains_key("paused"));

    let upgraded = at(&addr(USDG), false);
    assert_eq!(upgraded["impl_reviewed"], vec![0]);
    assert_eq!(upgraded["paused"], vec![1]);

    let paused = at(&reviewed, true);
    assert_eq!(paused["store_paused"], vec![1]);
    assert_eq!(paused["paused"], vec![1]);

    // Unpausing deletes the attribute, as Tycho's pause model asks.
    let changes = attribute_changes(&paused, &normal);
    let unpause = changes
        .iter()
        .find(|a| a.name == "paused")
        .unwrap();
    assert_eq!(unpause.change, i32::from(ChangeType::Deletion));
}

#[test]
fn feed_round_words_map_to_their_attributes() {
    // Every recorded round has answeredInRound == roundId, so tell them apart here.
    let usdg_feed = addr(USDG_FEED);
    let mut config0 = [0u8; 32];
    config0[0] = 1; // listed
    config0[1..21].copy_from_slice(&usdg_feed);
    config0[21..29].copy_from_slice(&1u64.to_be_bytes()); // scaling 1
    let mut slots = HashMap::new();
    slots.insert(slots::asset_config(&addr(USDG)), config0);
    let words: Vec<u8> = [1u64, 2, 3, 4, 5, 6]
        .iter()
        .flat_map(|w| slots::uint_word(*w))
        .collect();
    let rounds = HashMap::from([(usdg_feed, words)]);
    let attributes = pair_attributes(
        &Recorded { slots, rounds },
        &[addr(USDC), addr(USDG)],
        &[addr("921b754eed24a38834ee2addc96fdd60f500b2d9")],
    );
    for (name, value) in [
        ("t1_feed_round_id", 1u8),
        ("t1_feed_answer", 2),
        ("t1_feed_updated_at", 4),
        ("t1_feed_answered_in_round", 5),
        ("t1_feed_decimals", 6),
    ] {
        assert_eq!(attributes[name], vec![value], "{name}");
    }
}

#[test]
fn the_changes_module_needs_reviewed_implementations() {
    let store_only = config(&format!("dollar_store={STORE}")).unwrap();
    assert!(require_reviewed(&store_only).is_err());
    let both = config(&format!(
        "dollar_store={STORE}&reviewed_implementations=921b754eed24a38834ee2addc96fdd60f500b2d9"
    ))
    .unwrap();
    assert!(require_reviewed(&both).is_ok());
}
