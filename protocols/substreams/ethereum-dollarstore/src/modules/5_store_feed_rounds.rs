use substreams::store::{StoreGet, StoreGetArray, StoreGetRaw, StoreNew, StoreSet, StoreSetRaw};
use substreams_ethereum::pb::eth::v2 as eth;

use crate::{chainlink, common::*};

/// Each followed feed's latest round, keyed by the feed in hex; empty when it cannot be read.
/// Built from its source's `AnswerUpdated` events, and read with `eth_call` when a listing names
/// the feed, when the feed writes storage, or when the source writes storage without emitting a
/// round (src/chainlink.rs).
#[substreams::handlers::store]
fn store_feed_rounds(
    params: String,
    block: eth::Block,
    assets: StoreGetArray<String>,
    sources: StoreGetRaw,
    rounds: StoreSetRaw,
) {
    let config = config(&params).expect("invalid params");
    let mut reads =
        feed_reads(&block, &config.dollar_store, followed_feeds(assets.get_last(ASSETS_KEY)));
    let watched: Vec<(Vec<u8>, Vec<u8>)> = followed_feeds(assets.get_last(ASSETS_KEY))
        .into_iter()
        .filter_map(|feed| {
            let source = sources.get_last(hex::encode(&feed))?;
            chainlink::source_address(&source)?;
            Some((feed, source))
        })
        .collect();
    for tx in block.transactions() {
        for (feed, source) in &watched {
            if chainlink::needs_read(tx, source) {
                reads.push((feed.clone(), tx.end_ordinal));
            }
        }
    }
    let mut sets: Vec<(u64, Vec<u8>, Vec<u8>)> = vec![];
    for (feed, ordinal) in reads {
        let round = match chainlink::read_feed(&feed) {
            Ok((_, round)) => round,
            Err(error) => {
                substreams::log::info!("cannot read feed {}: {error}", hex::encode(&feed));
                vec![]
            }
        };
        sets.push((ordinal, feed, round));
    }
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
