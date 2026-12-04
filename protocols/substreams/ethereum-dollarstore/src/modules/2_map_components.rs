use anyhow::Result;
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
    let tx_components = listing_components(&block, &config.dollar_store, |ordinal| {
        assets.get_at(ordinal, ASSETS_KEY)
    });
    Ok(BlockTransactionProtocolComponents { tx_components })
}

/// The components each `AssetListed` of the block creates, grouped by transaction: the pairs the
/// listing adds to `pairs`, those no earlier listing created. `stored_at` gives the `store_assets`
/// entries at an ordinal; a listing is written at its log's ordinal.
pub(crate) fn listing_components(
    block: &eth::Block,
    dollar_store: &[u8],
    stored_at: impl Fn(u64) -> Option<Vec<String>>,
) -> Vec<TransactionProtocolComponents> {
    let mut tx_components: Vec<TransactionProtocolComponents> = vec![];
    for log in block.logs() {
        if asset_listed(log.log, dollar_store).is_none() {
            continue;
        }
        let before = pairs(stored_at(log.ordinal() - 1));
        let components = pairs(stored_at(log.ordinal()))
            .into_iter()
            .filter(|tokens| !before.contains(tokens))
            .map(|tokens| {
                ProtocolComponent::new(&pair_id(dollar_store, &tokens[0], &tokens[1]))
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
