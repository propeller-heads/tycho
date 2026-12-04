//! What every module shares: the params, the listed assets and the pairs they form.
use std::collections::HashMap;

use anyhow::{anyhow, Result};
use itertools::Itertools;
use serde::Deserialize;
use substreams::scalar::BigInt;
use substreams_ethereum::{pb::eth::v2 as eth, Event};

use crate::{
    abi::dollar_store::events::{AssetListed, PriceFeedUpdated},
    chainlink, slots,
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

/// A listed asset, the kind of pool it was last listed in, and its current price feed.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Asset {
    pub(crate) address: Vec<u8>,
    pub(crate) kind: PoolKind,
    pub(crate) feed: Vec<u8>,
}

/// The asset and its price feed, if the log is the store's `AssetListed`.
pub(crate) fn asset_listed(log: &eth::Log, dollar_store: &[u8]) -> Option<(Asset, Vec<u8>)> {
    if log.address != dollar_store {
        return None;
    }
    let event = AssetListed::match_and_decode(log)?;
    // Pool 0 is the hub.
    let kind = if event.pool_id == BigInt::zero() { PoolKind::Hub } else { PoolKind::Spoke };
    let feed = event.price_feed;
    Some((Asset { address: event.asset, kind, feed: feed.clone() }, feed))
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

/// One `store_assets` entry: a listing, with the kind of pool it lists in, or a feed change.
/// Written as `<asset>:<h|s|f>:<feed>`, all hex.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct AssetEntry {
    pub(crate) asset: Vec<u8>,
    /// `None` for a feed change.
    pub(crate) kind: Option<PoolKind>,
    pub(crate) feed: Vec<u8>,
}

impl AssetEntry {
    pub(crate) fn encode(&self) -> String {
        let kind = match self.kind {
            Some(PoolKind::Hub) => "h",
            Some(PoolKind::Spoke) => "s",
            None => "f",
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
            "h" => Some(PoolKind::Hub),
            "s" => Some(PoolKind::Spoke),
            "f" => None,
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

/// Applies one `store_assets` entry: a listing sets the asset's kind and feed, a feed change its
/// feed.
fn apply(assets: &mut Vec<Asset>, entry: AssetEntry) {
    match assets
        .iter_mut()
        .find(|a| a.address == entry.asset)
    {
        Some(asset) => {
            asset.feed = entry.feed;
            if let Some(kind) = entry.kind {
                asset.kind = kind;
            }
        }
        // A feed change is only accepted for a listed asset, so it never comes first.
        None => assets.push(Asset {
            address: entry.asset,
            kind: entry.kind.unwrap_or(PoolKind::Spoke),
            feed: entry.feed,
        }),
    }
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
/// it that it forms a one-leg pair with. An asset listed again in another kind gains the pairs of
/// the new kind and keeps those of the old: Tycho cannot delete a component, and a pair that no
/// longer routes is paused (`pair_state::pair_attributes`).
pub(crate) fn pairs(stored: Option<Vec<String>>) -> Vec<[Vec<u8>; 2]> {
    let mut assets: Vec<Asset> = vec![];
    let mut out: Vec<[Vec<u8>; 2]> = vec![];
    for entry in entries(stored) {
        if let Some(kind) = entry.kind {
            let listed = Asset { address: entry.asset.clone(), kind, feed: entry.feed.clone() };
            for other in partners(&listed, &assets) {
                let mut tokens = [listed.address.clone(), other.address.clone()];
                tokens.sort();
                if !out.contains(&tokens) {
                    out.push(tokens);
                }
            }
        }
        apply(&mut assets, entry);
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

/// The `store_feed_sources` key of the round its read of `feed` returned, which
/// `store_feed_rounds` reuses so that a feed is read at most once per block.
pub(crate) fn feed_read_key(feed: &[u8]) -> String {
    format!("read:{}", hex::encode(feed))
}

pub(crate) fn new_feeds(block: &eth::Block, dollar_store: &[u8]) -> HashMap<Vec<u8>, u64> {
    let mut out = HashMap::new();
    for log in block.logs() {
        let feed = asset_listed(log.log, dollar_store)
            .map(|(_, feed)| feed)
            .or_else(|| price_feed_updated(log.log, dollar_store).map(|(_, feed)| feed));
        if let Some(feed) = feed {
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
    followed: Vec<Vec<u8>>,
) -> Vec<(Vec<u8>, u64)> {
    let listed = new_feeds(block, dollar_store);
    followed
        .into_iter()
        .filter_map(|feed| {
            let ordinal = listed
                .get(&feed)
                .copied()
                .into_iter()
                .chain(chainlink::last_write_ordinal(block, &feed))
                .max()?;
            Some((feed, ordinal))
        })
        .collect()
}
