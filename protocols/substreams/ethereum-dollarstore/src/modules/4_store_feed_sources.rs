use substreams::store::{StoreGet, StoreGetArray, StoreNew, StoreSet, StoreSetRaw};
use substreams_ethereum::pb::eth::v2 as eth;

use crate::{chainlink, common::*};

/// Each followed feed's source (the contract whose events carry its rounds, its phase and its
/// decimals), keyed by the feed in hex; empty when the feed cannot be read. Read when a listing
/// names the feed and when the feed writes storage, which a proxy's `confirmAggregator` does. The
/// same read returns the feed's round, kept under `feed_read_key` for `store_feed_rounds`, so the
/// feed is not read twice in the block.
#[substreams::handlers::store]
fn store_feed_sources(
    params: String,
    block: eth::Block,
    assets: StoreGetArray<String>,
    sources: StoreSetRaw,
) {
    let config = config(&params).expect("invalid params");
    for (feed, ordinal) in
        feed_reads(&block, &config.dollar_store, followed_feeds(assets.get_last(ASSETS_KEY)))
    {
        let (source, round) = chainlink::read_feed(&feed).unwrap_or_else(|error| {
            substreams::log::info!("cannot read feed {}: {error}", hex::encode(&feed));
            (vec![], vec![])
        });
        sources.set(ordinal, hex::encode(&feed), &source);
        sources.set(ordinal, feed_read_key(&feed), &round);
    }
}
