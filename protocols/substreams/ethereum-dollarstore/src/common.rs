//! What every module shares: the params, the listed assets and the pairs they form.
use std::collections::{HashMap, HashSet};

use anyhow::{anyhow, Result};
use itertools::Itertools;
use serde::Deserialize;
use substreams::scalar::BigInt;
use substreams_ethereum::{pb::eth::v2 as eth, Event};

use crate::{
    abi::dollar_store::events::{AssetListed, PriceFeedUpdated},
    slots, trace,
};

pub(crate) const PROTOCOL_TYPE: &str = "dollarstore_pair";
/// The `store_assets` key listing, in order, every `AssetListed` and `PriceFeedUpdated` as an
/// [`AssetEntry`].
pub(crate) const ASSETS_KEY: &str = "assets";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Params {
    /// The DollarStore proxy, hex without 0x.
    dollar_store: String,
    /// Implementations the native simulation was checked against, comma-separated hex without
    /// 0x. Pairs refuse to trade while the proxy points elsewhere. Only `map_protocol_changes`
    /// reads it, so a change to it re-runs that module alone.
    #[serde(default)]
    reviewed_implementations: String,
}

pub(crate) struct Config {
    pub(crate) dollar_store: Vec<u8>,
    pub(crate) reviewed_implementations: Vec<Vec<u8>>,
}

pub(crate) fn address(hex_str: &str) -> Result<Vec<u8>> {
    let bytes = hex::decode(hex_str)?;
    if bytes.len() != 20 {
        return Err(anyhow!("{hex_str} is not a 20-byte address"));
    }
    Ok(bytes)
}

pub(crate) fn config(params: &str) -> Result<Config> {
    let params: Params = serde_qs::from_str(params)?;
    Ok(Config {
        dollar_store: address(&params.dollar_store)?,
        reviewed_implementations: params
            .reviewed_implementations
            .split(',')
            .filter(|a| !a.is_empty())
            .map(address)
            .collect::<Result<_>>()?,
    })
}

/// `map_protocol_changes` needs the reviewed implementations: without them every pair would read
/// as paused.
pub(crate) fn require_reviewed(config: &Config) -> Result<()> {
    if config
        .reviewed_implementations
        .is_empty()
    {
        return Err(anyhow!("map_protocol_changes needs reviewed_implementations in its params"));
    }
    Ok(())
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum PoolKind {
    Hub,
    Spoke,
}

/// A listed asset and the kind of pool it was last listed in.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Asset {
    pub(crate) address: Vec<u8>,
    pub(crate) kind: PoolKind,
}

/// The asset and its price feed, if the log is the store's `AssetListed`.
pub(crate) fn asset_listed(log: &eth::Log, dollar_store: &[u8]) -> Option<(Asset, Vec<u8>)> {
    if log.address != dollar_store {
        return None;
    }
    let event = AssetListed::match_and_decode(log)?;
    // Pool 0 is the hub.
    let kind = if event.pool_id == BigInt::zero() { PoolKind::Hub } else { PoolKind::Spoke };
    Some((Asset { address: event.asset, kind }, event.price_feed))
}

/// The asset and its new price feed, if the log is the store's `PriceFeedUpdated`.
pub(crate) fn price_feed_updated(
    log: &eth::Log,
    dollar_store: &[u8],
) -> Option<(Vec<u8>, Vec<u8>)> {
    if log.address != dollar_store {
        return None;
    }
    PriceFeedUpdated::match_and_decode(log).map(|event| (event.asset, event.feed))
}

/// What a `store_assets` entry records: a listing in a kind of pool, or a feed change.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum EntryKind {
    Listing(PoolKind),
    FeedChange,
}

/// One `store_assets` entry: the asset, what happened to it, and its feed. Written as
/// `<asset>:<h|s|f>:<feed>`, all hex.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct AssetEntry {
    pub(crate) asset: Vec<u8>,
    pub(crate) kind: EntryKind,
    pub(crate) feed: Vec<u8>,
}

impl AssetEntry {
    pub(crate) fn encode(&self) -> String {
        let kind = match self.kind {
            EntryKind::Listing(PoolKind::Hub) => "h",
            EntryKind::Listing(PoolKind::Spoke) => "s",
            EntryKind::FeedChange => "f",
        };
        format!("{}:{kind}:{}", hex::encode(&self.asset), hex::encode(&self.feed))
    }

    pub(crate) fn decode(entry: &str) -> Self {
        let malformed = || panic!("store_assets entry written by this package: {entry}");
        let mut parts = entry.split(':');
        let (Some(asset), Some(kind), Some(feed), None) =
            (parts.next(), parts.next(), parts.next(), parts.next())
        else {
            malformed()
        };
        let kind = match kind {
            "h" => EntryKind::Listing(PoolKind::Hub),
            "s" => EntryKind::Listing(PoolKind::Spoke),
            "f" => EntryKind::FeedChange,
            _ => malformed(),
        };
        let (Ok(asset), Ok(feed)) = (hex::decode(asset), hex::decode(feed)) else { malformed() };
        Self { asset, kind, feed }
    }
}

fn entries(entries: Option<Vec<String>>) -> impl Iterator<Item = AssetEntry> {
    entries
        .unwrap_or_default()
        .into_iter()
        .map(|entry| AssetEntry::decode(&entry))
}

/// Every feed an asset has ever had, so a feed replaced and later restored is still current.
pub(crate) fn followed_feeds(stored: Option<Vec<String>>) -> Vec<Vec<u8>> {
    entries(stored)
        .map(|entry| entry.feed)
        .unique()
        .collect()
}

pub(crate) fn pair_id(dollar_store: &[u8], a: &[u8], b: &[u8]) -> String {
    let (token0, token1) = if a < b { (a, b) } else { (b, a) };
    format!("0x{}", hex::encode(slots::keccak(&[dollar_store, token0, token1])))
}

/// The assets an asset forms a one-leg pair with: every other asset for a hub asset, the hub
/// assets for a spoke asset.
pub(crate) fn partners<'a>(
    asset: &'a Asset,
    assets: &'a [Asset],
) -> impl Iterator<Item = &'a Asset> {
    assets.iter().filter(move |other| {
        other.address != asset.address &&
            (asset.kind == PoolKind::Hub || other.kind == PoolKind::Hub)
    })
}

/// Every pair the listings so far created, as sorted token pairs, each once, in order of creation.
/// A listing pairs the asset, in the kind of pool it is listed in, with each asset listed before
/// it that it forms a one-leg pair with. An asset listed again in another kind (a removed spoke
/// listed as a hub) gains the pairs of the new kind and keeps those of the old, since Tycho cannot
/// delete a component.
pub(crate) fn pairs(stored: Option<Vec<String>>) -> Vec<[Vec<u8>; 2]> {
    let mut assets: Vec<Asset> = vec![];
    let mut out: Vec<[Vec<u8>; 2]> = vec![];
    let mut seen: HashSet<[Vec<u8>; 2]> = HashSet::new();
    for entry in entries(stored) {
        // A feed change pairs nothing; the store accepts one only for a listed asset.
        let EntryKind::Listing(kind) = entry.kind else { continue };
        let listed = Asset { address: entry.asset, kind };
        for other in partners(&listed, &assets) {
            let mut tokens = [listed.address.clone(), other.address.clone()];
            tokens.sort();
            if seen.insert(tokens.clone()) {
                out.push(tokens);
            }
        }
        match assets
            .iter_mut()
            .find(|a| a.address == listed.address)
        {
            Some(asset) => asset.kind = kind,
            None => assets.push(listed),
        }
    }
    out
}

/// The round to set for each `(feed, ordinal)`, as `(ordinal, feed, round)`, calling `round_of` at
/// most once per feed: a read returns the round at the end of the block, so every ordinal of a
/// feed gets the same one.
pub(crate) fn read_once(
    reads: Vec<(Vec<u8>, u64)>,
    mut round_of: impl FnMut(&[u8]) -> Vec<u8>,
) -> Vec<(u64, Vec<u8>, Vec<u8>)> {
    let mut rounds: HashMap<Vec<u8>, Vec<u8>> = HashMap::new();
    reads
        .into_iter()
        .map(|(feed, ordinal)| {
            let round = rounds
                .entry(feed.clone())
                .or_insert_with(|| round_of(&feed))
                .clone();
            (ordinal, feed, round)
        })
        .collect()
}

/// The key of a feed in `store_feed_sources` (its source) and `store_feed_rounds` (its round).
pub(crate) fn feed_key(feed: &[u8]) -> String {
    hex::encode(feed)
}

/// The `store_feed_sources` key of the round its read of `feed` returned, which
/// `store_feed_rounds` reuses so that a feed is read at most once per block.
pub(crate) fn feed_read_key(feed: &[u8]) -> String {
    format!("read:{}", feed_key(feed))
}

/// The key of a proxy storage slot in `store_slots`.
pub(crate) fn slot_key(slot: &[u8]) -> String {
    hex::encode(slot)
}

/// The feed a store log names, if it is an `AssetListed` or a `PriceFeedUpdated`.
pub(crate) fn feed_named(log: &eth::Log, dollar_store: &[u8]) -> Option<Vec<u8>> {
    asset_listed(log, dollar_store)
        .map(|(_, feed)| feed)
        .or_else(|| price_feed_updated(log, dollar_store).map(|(_, feed)| feed))
}

/// Each feed a store log of the block names (`feed_named`), with the ordinal of the last log
/// naming it, which is where `store_feed_sources` reads it.
pub(crate) fn last_naming_ordinals(
    block: &eth::Block,
    dollar_store: &[u8],
) -> HashMap<Vec<u8>, u64> {
    let mut out = HashMap::new();
    for log in block.logs() {
        if let Some(feed) = feed_named(log.log, dollar_store) {
            out.insert(feed, log.ordinal());
        }
    }
    out
}

/// The feeds whose source and round are read with `eth_call` in this block, each at the ordinal of
/// the last reason to: a listing or feed change naming it, or a storage write of the feed proxy.
pub(crate) fn feed_reads(
    block: &eth::Block,
    dollar_store: &[u8],
    followed: &[Vec<u8>],
) -> Vec<(Vec<u8>, u64)> {
    let named = last_naming_ordinals(block, dollar_store);
    followed
        .iter()
        .filter_map(|feed| {
            let ordinal = named
                .get(feed)
                .copied()
                .into_iter()
                .chain(trace::last_write_ordinal(block, feed))
                .max()?;
            Some((feed.clone(), ordinal))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::*;

    #[test]
    fn test_pair_id_matches_chain() {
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
    fn test_every_feed_an_asset_had_is_followed() {
        let old_feed = "1111111111111111111111111111111111111111";
        let entries = vec![
            format!("{USDC}:h:{USDG_FEED}"),
            format!("{USDG}:s:{old_feed}"),
            format!("{USDG}:h:{old_feed}"),
            format!("{USDG}:f:{USDG_FEED}"),
        ];
        assert_eq!(followed_feeds(Some(entries)), vec![addr(USDG_FEED), addr(old_feed)]);
        assert!(followed_feeds(None).is_empty());
    }

    #[test]
    fn test_a_feed_change_pairs_nothing() {
        assert!(pairs(None).is_empty());
        // A feed change of an asset never listed, and of a listed one, adds no pair and no asset.
        let entries = vec![
            format!("{USDC}:h:{USDG_FEED}"),
            format!("{USDG}:f:{USDG_FEED}"),
            format!("{USDS}:h:{USDG_FEED}"),
            format!("{USDC}:f:{USDG_FEED}"),
        ];
        assert_eq!(pairs(Some(entries)), vec![pair_of(USDS, USDC)]);
    }

    #[test]
    fn test_pairs_exclude_spoke_to_spoke() {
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
        // Every pair with a hub; PYUSD and USDG, both spokes, are no pair.
        assert_eq!(
            pairs(Some(listings)),
            vec![
                pair_of(USDS, USDC),
                pair_of(USDG, USDC),
                pair_of(USDG, USDS),
                pair_of(PYUSD, USDC),
                pair_of(PYUSD, USDS),
            ]
        );
    }

    #[test]
    fn test_a_relisting_in_another_kind_adds_its_pairs_and_keeps_the_old_ones() {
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
        let three = vec![pair_of(USDG, USDC), pair_of(PYUSD, USDC), pair_of(USDG, PYUSD)];
        assert_eq!(listed(&entries), three);
        // A hub listed later pairs with every asset, whatever kinds they had before.
        entries.push(format!("{USDS}:h:{USDG_FEED}"));
        let mut six = three;
        six.extend([pair_of(USDS, USDC), pair_of(USDS, USDG), pair_of(USDS, PYUSD)]);
        assert_eq!(listed(&entries), six);
        // Listing again in the same kind creates nothing.
        entries.push(format!("{USDS}:h:{USDG_FEED}"));
        assert_eq!(listed(&entries), six);
    }

    #[test]
    fn test_asset_listed_reads_kind_and_feed() {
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
    fn test_price_feed_updated_reads_asset_and_feed() {
        let log = price_feed_updated_log(STORE);
        assert_eq!(price_feed_updated(&log, &addr(STORE)), Some((addr(USDG), addr(USDG_FEED))));
    }

    #[test]
    fn test_config_reads_both_params() {
        let both = config(&format!("dollar_store={STORE}&reviewed_implementations={USDC},{USDS}"))
            .unwrap();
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
    fn test_asset_entries_round_trip() {
        for kind in [
            EntryKind::Listing(PoolKind::Hub),
            EntryKind::Listing(PoolKind::Spoke),
            EntryKind::FeedChange,
        ] {
            let entry = AssetEntry { asset: addr(USDG), kind, feed: addr(USDG_FEED) };
            assert_eq!(AssetEntry::decode(&entry.encode()), entry);
        }
        assert_eq!(
            AssetEntry { asset: addr(USDC), kind: EntryKind::FeedChange, feed: addr(USDG_FEED) }
                .encode(),
            format!("{USDC}:f:{USDG_FEED}")
        );
    }

    #[test]
    fn test_the_changes_module_needs_reviewed_implementations() {
        let store_only = config(&format!("dollar_store={STORE}")).unwrap();
        assert!(require_reviewed(&store_only).is_err());
        let both =
            config(&format!("dollar_store={STORE}&reviewed_implementations={REVIEWED}")).unwrap();
        assert!(require_reviewed(&both).is_ok());
    }

    #[test]
    fn test_an_address_must_be_20_bytes() {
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
        assert!(config(&format!("dollar_store={STORE}&reviewed_implementations={}", &USDC[..38]))
            .is_err());
    }

    #[test]
    fn test_a_feed_is_read_at_its_last_listing_or_write() {
        let listing = with_ordinal(asset_listed_log(STORE, 1), 5);
        let block = eth::Block {
            transaction_traces: vec![
                // Lists USDG with USDG_FEED at 5; the feed proxy writes at 9; a reverted call at
                // 20.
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
            feed_reads(&block, &addr(STORE), &[addr(USDG_FEED), other_feed.clone()]),
            vec![(addr(USDG_FEED), 9)]
        );
        // Listed but not written: read at the listing.
        let listed_only = eth::Block {
            transaction_traces: vec![tx_at(0, vec![listing], USDC, &[(9, false)])],
            ..Default::default()
        };
        assert_eq!(
            feed_reads(&listed_only, &addr(STORE), &[addr(USDG_FEED)]),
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
        assert_eq!(feed_reads(&foreign, &addr(STORE), &[addr(USDG_FEED)]), vec![]);
    }

    #[test]
    fn test_each_feed_is_read_once_per_block() {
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
}
