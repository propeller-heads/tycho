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

    // State and balances: re-derive every pair before and after each transaction that can change
    // it, and emit the difference. A pair created in the transaction starts from no attributes and
    // no balances.
    // Storage writes of the store or a feed proxy, a log of a feed's aggregator (its rounds), or a
    // listing can change a pair.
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
    for tx in block.transactions() {
        let writes = tx
            .calls
            .iter()
            .filter(|call| !call.state_reverted)
            .flat_map(|call| call.storage_changes.iter())
            .any(|change| written.contains(&change.address));
        let rounds_change = tx
            .logs_with_calls()
            .any(|(log, _)| aggregators.contains(&log.address));
        let lists = listed
            .values()
            .any(|ord| (tx.begin_ordinal..=tx.end_ordinal).contains(ord));
        if !writes && !rounds_change && !lists && !created_in.contains_key(&(tx.index as u64)) {
            continue;
        }
        let at = |ordinal| StateAt { slots: &slot_store, rounds: &rounds, ordinal };
        let (before_state, after_state) = (at(tx.begin_ordinal), at(tx.end_ordinal));
        let before_pairs = pairs(&parse_assets(assets.get_at(tx.begin_ordinal, ASSETS_KEY)));
        let after_pairs = pairs(&parse_assets(assets.get_at(tx.end_ordinal, ASSETS_KEY)));
        let builder = changes
            .entry(tx.index as u64)
            .or_insert_with(|| TransactionChangesBuilder::new(&Transaction::from(tx)));
        for tokens in &after_pairs {
            let existed = before_pairs.contains(tokens);
            let before = if existed {
                pair_attributes(&before_state, tokens, &config.reviewed_implementations)
            } else {
                BTreeMap::new()
            };
            let after = pair_attributes(&after_state, tokens, &config.reviewed_implementations);
            let component_id = pair_id(dollar_store, &tokens[0], &tokens[1]);
            let attributes = attribute_changes(&before, &after);
            if !attributes.is_empty() {
                builder.add_entity_change(&EntityChanges {
                    component_id: component_id.clone(),
                    attributes,
                });
            }
            let (old, new) = (pair_balances(&before), pair_balances(&after));
            for (i, token) in tokens.iter().enumerate() {
                if !existed || old[i] != new[i] {
                    builder.add_balance_change(&BalanceChange {
                        token: token.clone(),
                        balance: balance_bytes(&new[i]),
                        component_id: component_id.clone().into_bytes(),
                    });
                }
            }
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
