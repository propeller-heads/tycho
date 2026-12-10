use std::collections::HashSet;

use substreams::store::{StoreGet, StoreGetArray, StoreGetRaw, StoreNew, StoreSet, StoreSetRaw};
use substreams_ethereum::pb::eth::v2 as eth;

use crate::{
    chainlink::{self, Source},
    common::*,
};

/// Each followed feed's latest round, keyed by `feed_key`; empty when it cannot be read. This
/// module builds it from its source's `AnswerUpdated` events. It reads it with `eth_call` where a
/// store `AssetListed` or `PriceFeedUpdated` names the feed, where the feed writes storage, or
/// where the source writes storage without emitting a round (src/chainlink.rs). A read returns
/// the round at the end of the block, so each feed is read at most once per block.
/// `store_feed_sources` has already read the feeds of the first two reasons, and this module
/// reuses that round.
#[substreams::handlers::store]
fn store_feed_rounds(
    params: String,
    block: eth::Block,
    assets: StoreGetArray<String>,
    sources: StoreGetRaw,
    rounds: StoreSetRaw,
) {
    let config = config(&params).expect("invalid params");
    let followed = followed_feeds(assets.get_last(ASSETS_KEY));
    let mut reads = feed_reads(&block, &config.dollar_store, &followed);
    let watched: Vec<(Vec<u8>, Source)> = followed
        .into_iter()
        .filter_map(|feed| {
            let source = Source::decode(&sources.get_last(feed_key(&feed))?)?;
            Some((feed, source))
        })
        .collect();
    // store_feed_sources read these feeds in this block; reuse its rounds.
    let read_by_sources: HashSet<Vec<u8>> = reads
        .iter()
        .map(|(feed, _)| feed.clone())
        .collect();
    for tx in block.transactions() {
        for (feed, source) in &watched {
            if chainlink::needs_read(tx, source) {
                reads.push((feed.clone(), tx.end_ordinal));
            }
        }
    }
    let mut sets = read_once(reads, |feed| {
        if read_by_sources.contains(feed) {
            return sources
                .get_last(feed_read_key(feed))
                .expect("store_feed_sources keeps the round of every feed it reads");
        }
        chainlink::read_feed(feed)
            .map(|(_, round)| round.encode())
            .unwrap_or_else(|error| {
                substreams::log::info!("cannot read feed {}: {error}", hex::encode(feed));
                vec![]
            })
    });
    for log in block.logs() {
        for (feed, source) in &watched {
            if let Some(round) = chainlink::round_from_event(source, log.log) {
                sets.push((log.ordinal(), feed.clone(), round.encode()));
            }
        }
    }
    sets.sort_by_key(|(ordinal, _, _)| *ordinal);
    for (ordinal, feed, round) in sets {
        rounds.set(ordinal, feed_key(&feed), &round);
    }
}
