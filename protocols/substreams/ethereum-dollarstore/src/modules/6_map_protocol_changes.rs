use std::collections::{BTreeMap, HashMap, HashSet};

use anyhow::Result;
use itertools::Itertools;
use substreams::{
    prelude::*,
    store::{StoreGetArray, StoreGetRaw},
};
use substreams_ethereum::pb::eth::v2::{self as eth};
use tycho_substreams::prelude::*;

use crate::{chainlink, common::*, pair_state::*};

#[substreams::handlers::map]
#[allow(clippy::too_many_arguments)]
fn map_protocol_changes(
    params: String,
    block: eth::Block,
    new_components: BlockTransactionProtocolComponents,
    assets: StoreGetArray<String>,
    slot_store: StoreGetRaw,
    sources: StoreGetRaw,
    rounds: StoreGetRaw,
) -> Result<BlockChanges> {
    let config = config(&params)?;
    require_reviewed(&config)?;
    let dollar_store = &config.dollar_store;
    let mut changes: HashMap<u64, TransactionChangesBuilder> = HashMap::new();

    // New components.
    let created_in: HashMap<u64, Vec<&ProtocolComponent>> = new_components
        .tx_components
        .iter()
        .filter_map(|tc| Some((tc.tx.as_ref()?.index, tc.components.iter().collect())))
        .collect();
    for tx in block.transactions() {
        let Some(components) = created_in.get(&(tx.index as u64)) else { continue };
        let builder = changes
            .entry(tx.index as u64)
            .or_insert_with(|| TransactionChangesBuilder::new(&Transaction::from(tx)));
        for component in components {
            builder.add_protocol_component(component);
        }
    }

    // State and balances: re-derive every pair after each transaction that can change it, and emit
    // the difference from the pair before it. A pair created in the transaction starts from no
    // attributes and no balances.
    // Storage writes of the store, a feed proxy or its aggregator, a log of a feed's aggregator
    // (its rounds), a listing or a pair's creation can change a pair, and every store this module
    // reads is written only in such a transaction. So a pair's state before a transaction is its
    // state after the previous one that changed anything, kept in `last`; only the first is
    // derived at its begin ordinal.
    let followed = followed_feeds(assets.get_last(ASSETS_KEY));
    let mut written: HashSet<Vec<u8>> = HashSet::from([dollar_store.clone()]);
    let mut aggregators: HashSet<Vec<u8>> = HashSet::new();
    for feed in &followed {
        written.insert(feed.clone());
        if let Some(source) = sources.get_last(hex::encode(feed)) {
            if let Some(address) = chainlink::source_address(&source) {
                aggregators.insert(address.to_vec());
                written.insert(address.to_vec());
            }
        }
    }
    let listed = new_feeds(&block, dollar_store);
    let mut last: HashMap<[Vec<u8>; 2], BTreeMap<String, Vec<u8>>> = HashMap::new();
    for tx in block.transactions() {
        let calls = || {
            tx.calls
                .iter()
                .filter(|call| !call.state_reverted)
        };
        let changes_state = calls()
            .flat_map(|call| call.storage_changes.iter())
            .any(|change| written.contains(&change.address)) ||
            listed
                .values()
                .any(|ord| (tx.begin_ordinal..=tx.end_ordinal).contains(ord)) ||
            created_in.contains_key(&(tx.index as u64)) ||
            calls()
                .flat_map(|call| call.logs.iter())
                .any(|log| aggregators.contains(&log.address));
        if !changes_state {
            continue;
        }
        let at = |ordinal| StateAt { slots: &slot_store, rounds: &rounds, ordinal };
        let after_state = at(tx.end_ordinal);
        let before_pairs = pairs(assets.get_at(tx.begin_ordinal, ASSETS_KEY));
        let after_pairs = pairs(assets.get_at(tx.end_ordinal, ASSETS_KEY));
        let builder = changes
            .entry(tx.index as u64)
            .or_insert_with(|| TransactionChangesBuilder::new(&Transaction::from(tx)));
        for tokens in after_pairs {
            let before = before_pairs.contains(&tokens).then(|| {
                last.remove(&tokens).unwrap_or_else(|| {
                    let before_state = at(tx.begin_ordinal);
                    pair_attributes(&before_state, &tokens, &config.reviewed_implementations)
                })
            });
            let after = pair_attributes(&after_state, &tokens, &config.reviewed_implementations);
            let component_id = pair_id(dollar_store, &tokens[0], &tokens[1]);
            emit_pair_changes(builder, &component_id, &tokens, before.as_ref(), &after);
            last.insert(tokens, after);
        }
    }

    Ok(BlockChanges {
        block: Some((&block).into()),
        changes: changes
            .drain()
            .sorted_unstable_by_key(|(index, _)| *index)
            .filter_map(|(_, builder)| builder.build())
            .collect(),
        ..Default::default()
    })
}
