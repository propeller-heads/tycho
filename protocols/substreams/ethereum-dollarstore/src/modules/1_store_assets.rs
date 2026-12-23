use substreams::prelude::*;
use substreams_ethereum::pb::eth::v2::{self as eth};

use crate::common::*;

#[substreams::handlers::store]
fn store_assets(params: String, block: eth::Block, assets: StoreAppend<String>) {
    let config = config(&params).expect("invalid params");
    for log in block.logs() {
        let entry = if let Some((asset, feed)) = asset_listed(log.log, &config.dollar_store) {
            AssetEntry { asset: asset.address, kind: EntryKind::Listing(asset.kind), feed }
        } else if let Some((asset, feed)) = price_feed_updated(log.log, &config.dollar_store) {
            AssetEntry { asset, kind: EntryKind::FeedChange, feed }
        } else {
            continue;
        };
        assets.append(log.ordinal(), ASSETS_KEY, entry.encode());
    }
}
