use std::collections::HashSet;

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
/// listing adds to `pairs`, those no earlier listing created, in order of creation. `stored_at`
/// gives the `store_assets` entries at an ordinal; a listing is written at its log's ordinal.
fn listing_components(
    block: &eth::Block,
    dollar_store: &[u8],
    stored_at: impl Fn(u64) -> Option<Vec<String>>,
) -> Vec<TransactionProtocolComponents> {
    let mut tx_components: Vec<TransactionProtocolComponents> = vec![];
    // The pairs before the next listing, decoded once for the block and once per listing.
    let mut known: Option<HashSet<[Vec<u8>; 2]>> = None;
    for log in block.logs() {
        if asset_listed(log.log, dollar_store).is_none() {
            continue;
        }
        let before = known.take().unwrap_or_else(|| {
            pairs(stored_at(log.ordinal() - 1))
                .into_iter()
                .collect()
        });
        let after = pairs(stored_at(log.ordinal()));
        let components = after
            .iter()
            .filter(|tokens| !before.contains(*tokens))
            .map(|tokens| {
                ProtocolComponent::new(&pair_id(dollar_store, &tokens[0], &tokens[1]))
                    .with_tokens(tokens)
                    // The store: the balance lens reads the pair's reserves and queues from it.
                    .with_attributes(&[("balance_owner", dollar_store)])
                    .as_swap_type(PROTOCOL_TYPE, ImplementationType::Custom)
            })
            .collect::<Vec<_>>();
        known = Some(after.into_iter().collect());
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::*;

    /// USDC and USDS listed as hubs before the block.
    fn hubs() -> Vec<String> {
        vec![format!("{USDC}:h:{USDG_FEED}"), format!("{USDS}:h:{USDG_FEED}")]
    }

    /// `store_assets` at `ordinal`: the hubs, then each `(ordinal, entry)` written by then.
    fn stored(written: &[(u64, String)], ordinal: u64) -> Option<Vec<String>> {
        let mut entries = hubs();
        entries.extend(
            written
                .iter()
                .filter(|(at, _)| *at <= ordinal)
                .map(|(_, entry)| entry.clone()),
        );
        Some(entries)
    }

    /// Each component's tokens, as hex.
    fn tokens(entry: &TransactionProtocolComponents) -> Vec<Vec<String>> {
        entry
            .components
            .iter()
            .map(|c| {
                c.tokens
                    .iter()
                    .map(hex::encode)
                    .collect()
            })
            .collect()
    }

    fn hex_pair(a: &str, b: &str) -> Vec<String> {
        pair_of(a, b)
            .iter()
            .map(hex::encode)
            .collect()
    }

    #[test]
    fn test_listings_in_one_transaction_share_its_components_entry() {
        // USDG listed as a spoke, then listed again in the same kind, which creates nothing.
        let block = eth::Block {
            transaction_traces: vec![tx_at(
                0,
                vec![
                    with_ordinal(listing_of(STORE, USDG, 1), 1),
                    with_ordinal(listing_of(STORE, USDG, 1), 2),
                ],
                USDC,
                &[],
            )],
            ..Default::default()
        };
        let spoke = format!("{USDG}:s:{USDG_FEED}");
        let written = [(1, spoke.clone()), (2, spoke)];
        let components = listing_components(&block, &addr(STORE), |at| stored(&written, at));
        assert_eq!(components.len(), 1);
        assert_eq!(tokens(&components[0]), vec![hex_pair(USDG, USDC), hex_pair(USDG, USDS)]);
        let component = &components[0].components[0];
        // The id `pair_id_matches_chain` pins.
        assert_eq!(
            component.id,
            "0x097cc630397efe83d759e75de6f9f996bb350abdd015a099f837a2a69c42d5e4"
        );
        assert_eq!(component.static_att[0].value, addr(STORE));
    }

    #[test]
    fn test_listings_in_two_transactions_get_one_entry_each() {
        let block = eth::Block {
            transaction_traces: vec![
                tx_at(0, vec![with_ordinal(listing_of(STORE, USDG, 1), 1)], USDC, &[]),
                tx_at(1, vec![with_ordinal(listing_of(STORE, PYUSD, 2), 5)], USDC, &[]),
            ],
            ..Default::default()
        };
        let written = [(1, format!("{USDG}:s:{USDG_FEED}")), (5, format!("{PYUSD}:s:{USDG_FEED}"))];
        let components = listing_components(&block, &addr(STORE), |at| stored(&written, at));
        let indices: Vec<_> = components
            .iter()
            .map(|c| c.tx.as_ref().unwrap().index)
            .collect();
        assert_eq!(indices, vec![0, 1]);
        assert_eq!(tokens(&components[1]), vec![hex_pair(PYUSD, USDC), hex_pair(PYUSD, USDS)]);
    }

    #[test]
    fn test_a_spoke_relisted_as_a_hub_adds_the_pairs_it_lacked() {
        // Before the block: USDG and PYUSD listed as spokes. In it, USDG listed again as a hub.
        let block = eth::Block {
            transaction_traces: vec![tx_at(
                0,
                vec![with_ordinal(listing_of(STORE, USDG, 0), 5)],
                USDC,
                &[],
            )],
            ..Default::default()
        };
        let written = [
            (0, format!("{USDG}:s:{USDG_FEED}")),
            (0, format!("{PYUSD}:s:{USDG_FEED}")),
            (5, format!("{USDG}:h:{USDG_FEED}")),
        ];
        let components = listing_components(&block, &addr(STORE), |at| stored(&written, at));
        assert_eq!(tokens(&components[0]), vec![hex_pair(USDG, PYUSD)]);
    }
}
