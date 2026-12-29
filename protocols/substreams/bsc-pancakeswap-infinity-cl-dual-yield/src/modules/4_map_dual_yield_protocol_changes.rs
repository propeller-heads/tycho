use std::collections::{BTreeMap, HashSet};

use substreams_ethereum::pb::eth::v2 as eth;
use tycho_substreams::prelude::*;

/// The package's output: new pools from `map_dual_yield_pools_created` and their state changes
/// from `map_dual_yield_changes`, merged per transaction.
///
/// Named apart from the CL package's `map_protocol_changes`, which this wasm links: handlers are
/// `#[no_mangle]` symbols, so two of one name cannot coexist.
#[substreams::handlers::map]
pub fn map_dual_yield_protocol_changes(
    block: eth::Block,
    pools_created: BlockEntityChanges,
    pool_changes: BlockEntityChanges,
) -> Result<BlockChanges, substreams::errors::Error> {
    Ok(BlockChanges {
        block: Some((&block).into()),
        changes: merge(pools_created, pool_changes),
        storage_changes: vec![],
    })
}

/// Creations first, then changes, so a change overrides the value a creation carries. An
/// attribute of a pool created in the same transaction is still a creation, whatever change type
/// `pool_changes` gives it: it is the attribute's first emission.
fn merge(
    pools_created: BlockEntityChanges,
    pool_changes: BlockEntityChanges,
) -> Vec<TransactionChanges> {
    let mut builders: BTreeMap<u64, (TransactionChangesBuilder, HashSet<String>)> = BTreeMap::new();

    for change in pools_created.changes {
        let tx = change
            .tx
            .expect("map_dual_yield_pools_created emits every change with its transaction");
        let (builder, created) = builders
            .entry(tx.index)
            .or_insert_with(|| (TransactionChangesBuilder::new(&tx), HashSet::new()));
        for component in &change.component_changes {
            created.insert(component.id.clone());
            builder.add_protocol_component(component);
        }
        for entity_change in &change.entity_changes {
            builder.add_entity_change(entity_change);
        }
        for balance_change in &change.balance_changes {
            builder.add_balance_change(balance_change);
        }
    }

    for change in pool_changes.changes {
        let tx = change
            .tx
            .expect("map_dual_yield_changes emits every change with its transaction");
        let (builder, created) = builders
            .entry(tx.index)
            .or_insert_with(|| (TransactionChangesBuilder::new(&tx), HashSet::new()));
        for mut entity_change in change.entity_changes {
            if created.contains(&entity_change.component_id) {
                for attribute in &mut entity_change.attributes {
                    if attribute.change == i32::from(ChangeType::Update) {
                        attribute.change = ChangeType::Creation.into();
                    }
                }
            }
            builder.add_entity_change(&entity_change);
        }
        for balance_change in &change.balance_changes {
            builder.add_balance_change(balance_change);
        }
    }

    builders
        .into_values()
        .filter_map(|(builder, _)| builder.build())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const POOL: &str = "0xaa9f";

    fn tx(index: u64) -> Option<Transaction> {
        Some(Transaction { index, ..Default::default() })
    }

    fn attribute(name: &str, value: u8, change: ChangeType) -> Attribute {
        Attribute { name: name.to_string(), value: vec![value], change: change.into() }
    }

    fn entity_changes(index: u64, attributes: Vec<Attribute>) -> TransactionEntityChanges {
        TransactionEntityChanges {
            tx: tx(index),
            entity_changes: vec![EntityChanges { component_id: POOL.to_string(), attributes }],
            ..Default::default()
        }
    }

    fn created(index: u64) -> BlockEntityChanges {
        let mut change =
            entity_changes(index, vec![attribute("sqrt_price_x96", 1, ChangeType::Creation)]);
        change.component_changes =
            vec![ProtocolComponent { id: POOL.to_string(), ..Default::default() }];
        BlockEntityChanges { block: None, changes: vec![change] }
    }

    fn changed(changes: Vec<TransactionEntityChanges>) -> BlockEntityChanges {
        BlockEntityChanges { block: None, changes }
    }

    fn attributes(changes: &TransactionChanges) -> Vec<(String, Vec<u8>, ChangeType)> {
        let mut attributes: Vec<_> = changes
            .entity_changes
            .iter()
            .flat_map(|entity| &entity.attributes)
            .map(|a| (a.name.clone(), a.value.clone(), ChangeType::from_i32(a.change).unwrap()))
            .collect();
        attributes.sort();
        attributes
    }

    #[test]
    fn a_change_in_the_creation_tx_overrides_the_value_and_stays_a_creation() {
        let merged = merge(
            created(3),
            changed(vec![entity_changes(
                3,
                vec![
                    attribute("sqrt_price_x96", 2, ChangeType::Update),
                    attribute("ticks/-16/net-liquidity", 7, ChangeType::Creation),
                ],
            )]),
        );

        assert_eq!(merged.len(), 1);
        assert_eq!(merged[0].component_changes.len(), 1);
        assert_eq!(
            attributes(&merged[0]),
            vec![
                ("sqrt_price_x96".to_string(), vec![2], ChangeType::Creation),
                ("ticks/-16/net-liquidity".to_string(), vec![7], ChangeType::Creation),
            ]
        );
    }

    #[test]
    fn changes_after_the_creation_tx_stay_updates() {
        let merged = merge(
            created(3),
            changed(vec![entity_changes(
                5,
                vec![attribute("sqrt_price_x96", 2, ChangeType::Update)],
            )]),
        );

        assert_eq!(merged.len(), 2);
        assert_eq!(merged[1].tx.as_ref().unwrap().index, 5);
        assert!(merged[1].component_changes.is_empty());
        assert_eq!(
            attributes(&merged[1]),
            vec![("sqrt_price_x96".to_string(), vec![2], ChangeType::Update)]
        );
    }

    #[test]
    fn transactions_come_out_in_block_order() {
        let merged = merge(
            created(4),
            changed(vec![
                entity_changes(9, vec![attribute("tick", 1, ChangeType::Update)]),
                entity_changes(2, vec![attribute("tick", 1, ChangeType::Update)]),
            ]),
        );

        let order: Vec<u64> = merged
            .iter()
            .map(|changes| changes.tx.as_ref().unwrap().index)
            .collect();
        assert_eq!(order, vec![2, 4, 9]);
    }

    #[test]
    fn balances_of_the_later_input_win() {
        let balance = |value: u8| BalanceChange {
            token: vec![0x55],
            balance: vec![value],
            component_id: POOL.as_bytes().to_vec(),
        };
        let mut creation = created(3);
        creation.changes[0].balance_changes = vec![balance(1)];
        let mut change = entity_changes(3, vec![]);
        change.balance_changes = vec![balance(9)];

        let merged = merge(creation, changed(vec![change]));

        assert_eq!(merged[0].balance_changes, vec![balance(9)]);
    }
}
