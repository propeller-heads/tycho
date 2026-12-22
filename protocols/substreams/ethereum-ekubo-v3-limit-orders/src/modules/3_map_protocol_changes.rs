use std::collections::{BTreeMap, HashMap, HashSet};

use anyhow::Result;
use itertools::Itertools;
use substreams::pb::substreams::StoreDeltas;
use substreams_ethereum::pb::eth::v2 as eth;
use tycho_substreams::{balances::aggregate_balances_changes, prelude::*};

use crate::{
    book::{self, Address, Band, LevelSlot, Word},
    trace,
};

#[substreams::handlers::map]
pub fn map_protocol_changes(
    params: String,
    block: eth::Block,
    new_bands: StoreDeltas,
    balance_deltas: BlockBalanceDeltas,
    balance_store: StoreDeltas,
) -> Result<BlockChanges> {
    let limit_orders = book::limit_orders(&params)?;
    let mut changes: HashMap<u64, TransactionChangesBuilder> = HashMap::new();

    // `store_bands` sets a band's key once, so its deltas are the bands this block creates.
    let mut new_bands: HashSet<String> = new_bands
        .deltas
        .into_iter()
        .map(|delta| delta.key)
        .collect();
    for tx in block.transactions() {
        let bands = band_changes(tx, &limit_orders);
        if bands.is_empty() {
            continue;
        }
        let builder = changes
            .entry(tx.index as u64)
            .or_insert_with(|| TransactionChangesBuilder::new(&tx.into()));
        for (band, attributes) in bands {
            let component_id = band.id(&limit_orders);
            // The first transaction that writes a level of a new band creates it.
            if new_bands.remove(&component_id) {
                builder.add_protocol_component(&band.component(&limit_orders));
            }
            if !attributes.is_empty() {
                builder.add_entity_change(&EntityChanges { component_id, attributes });
            }
        }
    }

    aggregate_balances_changes(balance_store, balance_deltas)
        .into_values()
        .for_each(|(tx, balances)| {
            let builder = changes
                .entry(tx.index)
                .or_insert_with(|| TransactionChangesBuilder::new(&tx));
            balances
                .values()
                .flat_map(|by_token| by_token.values())
                .for_each(|balance| builder.add_balance_change(balance));
        });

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

/// Every band the transaction writes a level of, with the sizes it changed: each size's attribute
/// with its value after the transaction. A size that was zero before the transaction is created,
/// and one that is zero after it is deleted, so a band's attributes are those of the levels that
/// hold something. A band whose writes cancel out is listed without attributes: its first write
/// still creates it.
pub(crate) fn band_changes(
    tx: &eth::TransactionTrace,
    limit_orders: &Address,
) -> BTreeMap<Band, Vec<Attribute>> {
    // Each size before its first write of the transaction and after its last.
    let mut sizes: BTreeMap<Band, BTreeMap<LevelSlot, (Word, Word)>> = BTreeMap::new();
    for write in trace::level_writes(tx, limit_orders) {
        sizes
            .entry(write.band)
            .or_default()
            .entry(write.slot)
            .and_modify(|(_, new)| *new = write.new)
            .or_insert((write.old, write.new));
    }
    sizes
        .into_iter()
        .map(|(band, slots)| {
            let attributes = slots
                .into_iter()
                .filter(|(_, (old, new))| old != new)
                .map(|(slot, (old, new))| Attribute {
                    name: slot.attribute(),
                    value: new.to_vec(),
                    change: if new == [0u8; 32] {
                        ChangeType::Deletion
                    } else if old == [0u8; 32] {
                        ChangeType::Creation
                    } else {
                        ChangeType::Update
                    }
                    .into(),
                })
                .collect();
            (band, attributes)
        })
        .collect()
}
