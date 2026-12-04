use std::collections::HashSet;

use substreams::store::{StoreGet, StoreGetArray, StoreGetRaw, StoreNew, StoreSet, StoreSetRaw};
use substreams_ethereum::pb::eth::v2 as eth;

use crate::{chainlink, common::*};

/// Each followed feed's latest round, keyed by the feed in hex; empty when it cannot be read.
/// Built from its source's `AnswerUpdated` events, and read with `eth_call` when a listing names
/// the feed, when the feed writes storage, or when the source writes storage without emitting a
/// round (src/chainlink.rs). A read returns the round at the end of the block, so each feed is
/// read at most once per block: `store_feed_sources` already read the feeds a listing names or
/// whose proxy writes, and this module reuses that round.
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
    let mut reads = feed_reads(&block, &config.dollar_store, followed.clone());
    let watched: Vec<(Vec<u8>, Vec<u8>)> = followed
        .into_iter()
        .filter_map(|feed| {
            let source = sources.get_last(hex::encode(&feed))?;
            chainlink::source_address(&source)?;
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
            .map(|(_, round)| round)
            .unwrap_or_else(|error| {
                substreams::log::info!("cannot read feed {}: {error}", hex::encode(feed));
                vec![]
            })
    });
    for log in block.logs() {
        for (feed, source) in &watched {
            if let Some(round) = chainlink::round_from_event(source, log.log) {
                sets.push((log.ordinal(), feed.clone(), round));
            }
        }
    }
    sets.sort_by_key(|(ordinal, _, _)| *ordinal);
    for (ordinal, feed, round) in sets {
        rounds.set(ordinal, hex::encode(&feed), &round);
    }
}
