//! Tests across the modules.
use std::collections::{BTreeMap, HashMap};

use itertools::Itertools;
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
    Asset { address: addr(address), kind }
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
fn every_feed_an_asset_had_is_followed() {
    let old_feed = "1111111111111111111111111111111111111111";
    let entries = vec![
        format!("{USDC}:h:{USDG_FEED}"),
        format!("{USDG}:s:{old_feed}"),
        format!("{USDG}:h:{old_feed}"),
        format!("{USDG}:f:{USDG_FEED}"),
    ];
    assert_eq!(followed_feeds(Some(entries)), vec![addr(USDG_FEED), addr(old_feed)]);
    assert!(followed_feeds(None).is_empty());
    assert!(pairs(None).is_empty());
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
    let listings = vec![
        format!("{USDC}:h:{USDG_FEED}"),
        format!("{USDS}:h:{USDG_FEED}"),
        format!("{USDG}:s:{USDG_FEED}"),
        format!("{PYUSD}:s:{USDG_FEED}"),
    ];
    assert_eq!(pairs(Some(listings)).len(), 5);
}

/// Sorted token pair.
fn pair_of(a: &str, b: &str) -> [Vec<u8>; 2] {
    let mut tokens = [addr(a), addr(b)];
    tokens.sort();
    tokens
}

#[test]
fn a_relisting_in_another_kind_adds_its_pairs_and_keeps_the_old_ones() {
    let listed = |entries: &[String]| pairs(Some(entries.to_vec()));
    let mut entries = vec![
        format!("{USDC}:h:{USDG_FEED}"),
        format!("{USDG}:s:{USDG_FEED}"),
        format!("{PYUSD}:s:{USDG_FEED}"),
    ];
    assert_eq!(listed(&entries), vec![pair_of(USDG, USDC), pair_of(PYUSD, USDC)]);
    // USDG removed and listed again as a hub: it gains a pair with the PYUSD spoke.
    entries.push(format!("{USDG}:h:{USDG_FEED}"));
    assert_eq!(
        listed(&entries),
        vec![pair_of(USDG, USDC), pair_of(PYUSD, USDC), pair_of(USDG, PYUSD)]
    );
    // Listed again as a spoke (the package's logic only: the store unlists spokes alone, so it
    // cannot happen on chain), no pair is created or lost.
    entries.push(format!("{USDG}:s:{USDG_FEED}"));
    assert_eq!(listed(&entries).len(), 3);
    // A hub listed later pairs with every asset, whatever kinds they had before.
    entries.push(format!("{USDS}:h:{USDG_FEED}"));
    assert_eq!(listed(&entries).len(), 6);
    // Listing again in the same kind creates nothing.
    entries.push(format!("{USDS}:h:{USDG_FEED}"));
    assert_eq!(listed(&entries).len(), 6);
}

#[test]
fn a_spoke_to_spoke_pair_is_paused() {
    // Two listed spokes: no listing makes such a pair on chain, as only spokes are unlisted, but
    // the pause covers it.
    let spoke = |pool: u16| {
        let mut config0 = [0u8; 32];
        config0[0] = 1; // listed
        config0[30..32].copy_from_slice(&pool.to_be_bytes());
        config0
    };
    let mut slots = HashMap::new();
    slots.insert(slots::IMPLEMENTATION, slots::address_word(&addr(REVIEWED)));
    slots.insert(slots::asset_config(&addr(USDG)), spoke(1));
    slots.insert(slots::asset_config(&addr(PYUSD)), spoke(2));
    let state = Recorded { slots, rounds: HashMap::new() };
    let mut tokens = [addr(USDG), addr(PYUSD)];
    tokens.sort();
    assert!(pair_attributes(&state, &tokens, &[addr(REVIEWED)]).contains_key("paused"));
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

/// State recorded by
/// `crates/tycho-simulation/tests/assets/dollarstore/fetch_quote_parity_dataset.py` at mainnet
/// blocks, some cases under a storage or feed override that mainnet never had (a pause,
/// a stale feed, queued positions, a funded PYUSD spoke): the raw slots and feed rounds each case
/// read, and the attributes that script derived from them on its own. The same attributes feed the
/// simulation's quote parity test.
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

/// A pair's balance of a token is `getSwapQuote` of an unbounded swap for it without the gates:
/// wherever the recorded chain quotes such a swap above zero, the two agree exactly. Where a
/// same-direction queue waits that the reserve cannot settle within eight positions, the reserve
/// is not payable and the balance is the opposite escrow alone.
#[test]
fn balances_equal_the_unbounded_quote() {
    let max = "115792089237316195423570985008687907853269984665640564039457584007913129639935";
    let dataset = quote_parity_dataset();
    let mut compared = 0;
    let balance_of = |case_name: &str, sell: &str, buy: &str| -> Option<BigInt> {
        let case = dataset["cases"]
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["name"] == case_name)
            .unwrap();
        let (sell, buy) = (addr(sell), addr(buy));
        let pair = case["pairs"]
            .as_array()
            .unwrap()
            .iter()
            .find(|p| tokens_of(p).contains(&sell) && tokens_of(p).contains(&buy))?;
        let attrs = pair["attributes"]
            .as_object()
            .unwrap()
            .iter()
            .map(|(k, v)| (k.clone(), trimmed(&hex_value(v.as_str().unwrap()))))
            .collect();
        Some(pair_balances(&attrs)[usize::from(tokens_of(pair)[0] != buy)].clone())
    };
    for case in dataset["cases"].as_array().unwrap() {
        let name = case["name"].as_str().unwrap();
        for pair in case["pairs"].as_array().unwrap() {
            for quote in pair["quotes"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|q| q["amount"] == max && q["quote"] != "0")
            {
                let [sell, buy] = ["sell", "buy"].map(|k| &quote[k].as_str().unwrap()[2..]);
                let chain: BigInt = quote["quote"]
                    .as_str()
                    .unwrap()
                    .parse()
                    .unwrap();
                assert_eq!(balance_of(name, sell, buy), Some(chain), "{name}: {sell} -> {buy}");
                compared += 1;
            }
        }
    }
    assert!(compared > 40, "only {compared} directions compared");
    // USDS -> USDC with two queued USDS -> USDC positions ahead (100,000 and 200,000 units): both
    // settle from the hub's 2,498,271.499674 USDC, leaving 2,198,271.499674.
    assert_eq!(
        balance_of("two_positions_settle", USDS, USDC),
        Some(BigInt::from(2_198_271_499_674u64))
    );
    // The second of two positions (1,000,000 then 2,000,000) does not fit in the reserve.
    assert_eq!(balance_of("second_position_blocks", USDS, USDC), Some(BigInt::zero()));
    // Nine positions of 1,000 units: more than a swap settles before reaching the reserve.
    assert_eq!(balance_of("nine_positions_block", USDS, USDC), Some(BigInt::zero()));
}

/// A `0x`-prefixed hex integer of any length as big-endian bytes.
fn hex_value(value: &str) -> Vec<u8> {
    let digits = &value[2..];
    let padded = if digits.len() % 2 == 1 { format!("0{digits}") } else { digits.to_string() };
    hex::decode(padded).unwrap()
}

#[test]
fn a_pause_that_refuses_both_directions_marks_the_pair_paused() {
    let dataset = slot_dataset();
    let reviewed = vec![addr(REVIEWED)];
    let paused = |case_name: &str, a: &str, b: &str| {
        let case = dataset["cases"]
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["name"] == case_name)
            .unwrap();
        let mut tokens = [addr(a), addr(b)];
        tokens.sort();
        pair_attributes(&recorded(case), &tokens, &reviewed).contains_key("paused")
    };
    // A paused spoke refuses both directions of its pairs (`classifyRoute`).
    assert!(paused("spoke_pool_paused", USDC, USDG));
    assert!(paused("spoke_pool_paused", USDS, USDG));
    assert!(!paused("spoke_pool_paused", USDC, USDS));
    // A paused hub pool fails the inflow check of both tokens of a hub-hub pair only; a spoke's
    // token still trades into the hub.
    assert!(paused("hub_pool_paused", USDC, USDS));
    assert!(!paused("hub_pool_paused", USDC, USDG));
    // An unlisted token refuses both directions.
    let case = dataset["cases"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["name"] == "after_queue_fills")
        .unwrap();
    let mut state = recorded(case);
    let mut config = state.slot(&slots::asset_config(&addr(USDG)));
    config[0] = 0;
    state
        .slots
        .insert(slots::asset_config(&addr(USDG)), config);
    let mut tokens = [addr(USDC), addr(USDG)];
    tokens.sort();
    assert!(pair_attributes(&state, &tokens, &reviewed).contains_key("paused"));

    // Gates that each refuse one direction pause the pair together.
    let at = |edits: &[(Word, Word)], a: &str, b: &str| {
        let mut state = recorded(case);
        for (slot, value) in edits {
            state.slots.insert(*slot, *value);
        }
        let mut tokens = [addr(a), addr(b)];
        tokens.sort();
        pair_attributes(&state, &tokens, &reviewed).contains_key("paused")
    };
    let mut hub_paused = [0u8; 32];
    hub_paused[30] = 1; // byte 1: paused
    let mut winding_down = state_slot(case, &slots::add(&slots::pool(1), 5));
    winding_down[11] = 1; // byte 20: status WindingDown
    let hub = (slots::pool(0), hub_paused);
    let spoke = (slots::add(&slots::pool(1), 5), winding_down);
    // The hub's pause refuses USDC -> USDG, the spoke winding down USDG -> USDC.
    assert!(!at(&[hub], USDC, USDG));
    assert!(!at(&[spoke], USDC, USDG));
    assert!(at(&[hub, spoke], USDC, USDG));
    // Deposits of both tokens paused.
    let deposits_paused = slots::uint_word(1);
    let usdc_deposits = (slots::add(&slots::asset_config(&addr(USDC)), 1), deposits_paused);
    let usds_deposits = (slots::add(&slots::asset_config(&addr(USDS)), 1), deposits_paused);
    assert!(!at(&[usdc_deposits], USDC, USDS));
    assert!(at(&[usdc_deposits, usds_deposits], USDC, USDS));
}

/// A slot's recorded value in `case`, zero if it was not read.
fn state_slot(case: &serde_json::Value, slot: &Word) -> Word {
    recorded(case).slot(slot)
}

#[test]
fn an_unreviewed_implementation_or_a_store_pause_marks_every_pair_paused() {
    let reviewed = addr("921b754eed24a38834ee2addc96fdd60f500b2d9");
    let tokens = [addr(USDC), addr(USDS)];
    let at = |implementation: &[u8], paused: bool| {
        let mut slots = HashMap::new();
        for token in &tokens {
            let mut listed = [0u8; 32];
            listed[0] = 1;
            slots.insert(slots::asset_config(token), listed);
        }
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

#[test]
fn an_address_must_be_20_bytes() {
    // Valid hex of the wrong length reaches the length check.
    let short = address(&USDC[..38]).unwrap_err();
    assert!(
        short
            .to_string()
            .contains("not a 20-byte address"),
        "{short}"
    );
    assert!(address(&format!("{USDC}00")).is_err());
    assert_eq!(address(USDC).unwrap(), addr(USDC));
    assert!(
        config(&format!("dollar_store={STORE}&reviewed_implementations={}", &USDC[..38])).is_err()
    );
}

/// A successful transaction with `logs` in its receipt and one call per `(ordinal, reverted)`
/// writing `account`'s storage.
fn tx_at(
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

fn with_ordinal(log: eth::Log, ordinal: u64) -> eth::Log {
    eth::Log { ordinal, ..log }
}

#[test]
fn a_feed_is_read_at_its_last_listing_or_write() {
    let listing = with_ordinal(asset_listed_log(STORE, 1), 5);
    let block = eth::Block {
        transaction_traces: vec![
            // Lists USDG with USDG_FEED at 5; the feed proxy writes at 9; a reverted call at 20.
            tx_at(0, vec![listing.clone()], USDG_FEED, &[(9, false), (20, true)]),
            // A failed transaction's writes do not count.
            eth::TransactionTrace { status: 2, ..tx_at(1, vec![], USDG_FEED, &[(30, false)]) },
        ],
        ..Default::default()
    };
    assert_eq!(crate::trace::last_write_ordinal(&block, &addr(USDG_FEED)), Some(9));
    assert_eq!(crate::trace::last_write_ordinal(&block, &addr(USDC)), None);
    let other_feed = addr(&"22".repeat(20));
    assert_eq!(
        feed_reads(&block, &addr(STORE), vec![addr(USDG_FEED), other_feed.clone()]),
        vec![(addr(USDG_FEED), 9)]
    );
    // Listed but not written: read at the listing.
    let listed_only = eth::Block {
        transaction_traces: vec![tx_at(0, vec![listing], USDC, &[(9, false)])],
        ..Default::default()
    };
    assert_eq!(
        feed_reads(&listed_only, &addr(STORE), vec![addr(USDG_FEED)]),
        vec![(addr(USDG_FEED), 5)]
    );
    // A listing by another contract is not the store's.
    let foreign = eth::Block {
        transaction_traces: vec![tx_at(
            0,
            vec![with_ordinal(asset_listed_log(USDC, 1), 5)],
            USDC,
            &[],
        )],
        ..Default::default()
    };
    assert_eq!(feed_reads(&foreign, &addr(STORE), vec![addr(USDG_FEED)]), vec![]);
}

#[test]
fn listings_in_one_transaction_share_its_components_entry() {
    use crate::modules::map_components::listing_components;
    // `asset_listed_log` lists USDG; list it as a spoke against two hubs already listed.
    let hubs = vec![format!("{USDC}:h:{USDG_FEED}"), format!("{USDS}:h:{USDG_FEED}")];
    let listing = |ordinal| with_ordinal(asset_listed_log(STORE, 1), ordinal);
    let one_tx = eth::Block {
        transaction_traces: vec![tx_at(0, vec![listing(1), listing(2)], USDC, &[])],
        ..Default::default()
    };
    // store_assets has the listing at its log's ordinal. The second listing of the same asset in
    // the same kind creates nothing.
    let stored_at = |ordinal: u64| {
        let mut entries = hubs.clone();
        entries.extend((1..=ordinal.min(2)).map(|_| format!("{USDG}:s:{USDG_FEED}")));
        Some(entries)
    };
    let components = listing_components(&one_tx, &addr(STORE), stored_at);
    assert_eq!(components.len(), 1);
    assert_eq!(components[0].components.len(), 2);
    let ids: Vec<_> = components[0]
        .components
        .iter()
        .map(|c| c.id.clone())
        .collect();
    assert_eq!(
        ids,
        vec![
            pair_id(&addr(STORE), &addr(USDG), &addr(USDC)),
            pair_id(&addr(STORE), &addr(USDG), &addr(USDS))
        ]
    );
    assert_eq!(components[0].components[0].static_att[0].value, addr(STORE));

    // Listings in two transactions: one entry each.
    let two_txs = eth::Block {
        transaction_traces: vec![
            tx_at(0, vec![listing(1)], USDC, &[]),
            tx_at(1, vec![listing(5)], USDC, &[]),
        ],
        ..Default::default()
    };
    let stored_at = |ordinal: u64| {
        let mut entries = hubs.clone();
        // USDG listed as a spoke at 1, a PYUSD spoke at 4 (no log in this block), USDG relisted
        // as a hub at 5.
        for (at, entry) in [(1, USDG_SPOKE), (4, PYUSD_SPOKE), (5, USDG_HUB)] {
            if ordinal >= at {
                entries.push(entry.replace("{feed}", USDG_FEED));
            }
        }
        Some(entries)
    };
    let components = listing_components(&two_txs, &addr(STORE), stored_at);
    assert_eq!(components.len(), 2);
    assert_eq!(
        components
            .iter()
            .map(|c| c.tx.as_ref().unwrap().index)
            .collect::<Vec<_>>(),
        vec![0, 1]
    );
    // The relisting as a hub adds the one pair it lacked, with the PYUSD spoke.
    assert_eq!(components[0].components.len(), 2);
    let relisted: Vec<_> = components[1]
        .components
        .iter()
        .map(|c| c.id.clone())
        .collect();
    assert_eq!(relisted, vec![pair_id(&addr(STORE), &addr(USDG), &addr(PYUSD))]);
}

const USDG_SPOKE: &str = "e343167631d89b6ffc58b88d6b7fb0228795491d:s:{feed}";
const USDG_HUB: &str = "e343167631d89b6ffc58b88d6b7fb0228795491d:h:{feed}";
const PYUSD_SPOKE: &str = "6c3ea9036406852006290770bedfcaba0e23a0e8:s:{feed}";

#[test]
fn a_new_pair_emits_both_balances_and_an_existing_one_what_changed() {
    let tokens = [addr(USDC), addr(USDS)];
    let pair = |reserve: u128| listed_pair((0, 0), &[("t0_reserve", reserve), ("t1_reserve", 0)]);
    let changes = |before: Option<&BTreeMap<String, Vec<u8>>>,
                   after: &BTreeMap<String, Vec<u8>>| {
        let mut builder = TransactionChangesBuilder::new(&Transaction {
            hash: vec![1; 32],
            ..Default::default()
        });
        emit_pair_changes(&mut builder, "pair", &tokens, before, after);
        builder.build()
    };
    // Created: every attribute and both balances, the zero one included.
    let created = changes(None, &pair(10)).unwrap();
    let balances: Vec<_> = created
        .balance_changes
        .iter()
        .map(|b| (b.token.clone(), b.balance.clone()))
        .sorted()
        .collect();
    assert_eq!(balances, vec![(addr(USDC), vec![10]), (addr(USDS), vec![0])]);
    assert!(created.entity_changes[0]
        .attributes
        .iter()
        .all(|a| a.change == i32::from(ChangeType::Creation)));
    // Unchanged: nothing.
    assert!(changes(Some(&pair(10)), &pair(10)).is_none());
    // One reserve moved: its attribute and its balance only.
    let moved = changes(Some(&pair(10)), &pair(12)).unwrap();
    assert_eq!(moved.balance_changes.len(), 1);
    assert_eq!(moved.balance_changes[0].token, addr(USDC));
    assert_eq!(moved.balance_changes[0].balance, vec![12]);
    assert_eq!(moved.entity_changes[0].attributes.len(), 1);
}

#[test]
fn each_feed_is_read_once_per_block() {
    let (a, b) = (addr(USDG_FEED), addr(USDC));
    let mut calls = vec![];
    let sets = read_once(vec![(a.clone(), 3), (b.clone(), 4), (a.clone(), 9)], |feed| {
        calls.push(feed.to_vec());
        feed[..1].to_vec()
    });
    assert_eq!(calls, vec![a.clone(), b.clone()]);
    assert_eq!(
        sets,
        vec![
            (3, a.clone(), a[..1].to_vec()),
            (4, b.clone(), b[..1].to_vec()),
            (9, a.clone(), a[..1].to_vec())
        ]
    );
}

#[test]
fn a_transaction_changes_pairs_by_each_trigger_and_only_by_them() {
    use std::collections::HashSet;

    use crate::modules::map_protocol_changes::changes_pairs;
    let aggregator = "54bcc589d9743e521c64233706fc8cb36d275b07";
    let written: HashSet<Vec<u8>> = [addr(STORE), addr(USDG_FEED), addr(aggregator)].into();
    let aggregators: HashSet<Vec<u8>> = [addr(aggregator)].into();
    let no_listing = HashMap::new();
    let ranged = |tx: eth::TransactionTrace| eth::TransactionTrace {
        begin_ordinal: 10,
        end_ordinal: 20,
        ..tx
    };
    let selects = |tx: &eth::TransactionTrace, listed: &HashMap<Vec<u8>, u64>| {
        changes_pairs(tx, &written, &aggregators, listed)
    };
    // A storage write of the store, of a feed proxy, or of an aggregator.
    for account in [STORE, USDG_FEED, aggregator] {
        assert!(selects(&ranged(tx_at(0, vec![], account, &[(12, false)])), &no_listing));
    }
    // Reverted, or of another account: not a trigger.
    assert!(!selects(&ranged(tx_at(0, vec![], STORE, &[(12, true)])), &no_listing));
    assert!(!selects(&ranged(tx_at(0, vec![], USDC, &[(12, false)])), &no_listing));
    // A round logged by an aggregator; a log of any other contract is not one.
    let logging = |emitter: &str| {
        let log = eth::Log { address: addr(emitter), ..Default::default() };
        ranged(tx_at(0, vec![log], USDC, &[]))
    };
    assert!(selects(&logging(aggregator), &no_listing));
    assert!(!selects(&logging(USDG_FEED), &no_listing));
    // A listing or feed change inside the transaction's ordinals.
    let quiet = ranged(tx_at(0, vec![], USDC, &[]));
    assert!(selects(&quiet, &HashMap::from([(addr(USDG_FEED), 15)])));
    assert!(!selects(&quiet, &HashMap::from([(addr(USDG_FEED), 25)])));
    assert!(!selects(&quiet, &no_listing));
}

#[test]
fn every_followed_feed_and_its_source_are_triggers() {
    use crate::modules::map_protocol_changes::triggers;
    let aggregator = addr("54bcc589d9743e521c64233706fc8cb36d275b07");
    let mut source = aggregator.clone();
    source.extend_from_slice(&4u64.to_be_bytes());
    source.extend_from_slice(&slots::uint_word(8));
    let unread = addr(&"33".repeat(20));
    let (written, aggregators) =
        triggers(&addr(STORE), &[addr(USDG_FEED), unread.clone()], |feed| {
            if feed == addr(USDG_FEED).as_slice() {
                Some(source.clone())
            } else {
                // A feed that could not be read is stored with an empty source.
                Some(vec![])
            }
        });
    assert_eq!(written, [addr(STORE), addr(USDG_FEED), unread, aggregator.clone()].into());
    assert_eq!(aggregators, [aggregator].into());
}
