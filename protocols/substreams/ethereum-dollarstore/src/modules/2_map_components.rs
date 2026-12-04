use anyhow::Result;
use itertools::Itertools;
use substreams::{prelude::*, store::StoreGetArray};
use substreams_ethereum::pb::eth::v2::{self as eth};
use tycho_substreams::prelude::*;

use crate::common::*;

#[substreams::handlers::map]
fn map_components(
    params: String,
    block: eth::Block,
    assets: StoreGetArray<String>,
) -> Result<BlockTransactionProtocolComponents> {
    let config = config(&params)?;
    // store_assets writes a listing at its log's ordinal, so read just before it.
    let tx_components = listing_components(&block, &config.dollar_store, |ordinal| {
        parse_assets(assets.get_at(ordinal - 1, ASSETS_KEY))
    });
    Ok(BlockTransactionProtocolComponents { tx_components })
}

/// The components each `AssetListed` of the block creates, grouped by transaction: one pair with
/// each partner listed before it. `assets_before` gives the listed assets just before an ordinal.
pub(crate) fn listing_components(
    block: &eth::Block,
    dollar_store: &[u8],
    assets_before: impl Fn(u64) -> Vec<Asset>,
) -> Vec<TransactionProtocolComponents> {
    let mut tx_components: Vec<TransactionProtocolComponents> = vec![];
    for log in block.logs() {
        let Some((asset, _)) = asset_listed(log.log, dollar_store) else { continue };
        let before = assets_before(log.ordinal());
        if before
            .iter()
            .any(|a| a.address == asset.address)
        {
            continue;
        }
        let components = partners(&asset, &before)
            .map(|other| {
                let tokens = [&asset.address, &other.address]
                    .into_iter()
                    .sorted()
                    .collect::<Vec<_>>();
                ProtocolComponent::new(&pair_id(dollar_store, &asset.address, &other.address))
                    .with_tokens(&tokens)
                    // The store: the balance lens reads the pair's reserves and queues from it.
                    .with_attributes(&[("balance_owner", dollar_store)])
                    .as_swap_type(PROTOCOL_TYPE, ImplementationType::Custom)
            })
            .collect::<Vec<_>>();
        if components.is_empty() {
            continue;
        }
        let tx: Transaction = log.receipt.transaction.into();
        match tx_components.last_mut() {
            Some(last) if last.tx.as_ref() == Some(&tx) => last.components.extend(components),
            _ => tx_components.push(TransactionProtocolComponents { tx: Some(tx), components }),
        }
    }
    tx_components
}
