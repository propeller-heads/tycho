use tycho_substreams::prelude::*;

/// Everything the hook modules emit, as the `created_pools` input of the CL package's
/// `map_protocol_changes`: new `CLAlphaHook` and `DualYieldHook` pools first, then start-time
/// updates and `DualYieldHook` state changes. Creations go first so that, within one transaction,
/// a later update overrides the value a creation carries.
#[substreams::handlers::map]
pub fn map_hook_entity_changes(
    alpha_created: BlockEntityChanges,
    alpha_updates: BlockEntityChanges,
    dual_yield_created: BlockEntityChanges,
    dual_yield_changes: BlockEntityChanges,
) -> Result<BlockEntityChanges, substreams::errors::Error> {
    Ok(merge([alpha_created, dual_yield_created, alpha_updates, dual_yield_changes]))
}

/// Split out so tests can call it: the handler macro rewrites the signature to take raw pointers.
fn merge<const N: usize>(inputs: [BlockEntityChanges; N]) -> BlockEntityChanges {
    let changes = inputs
        .into_iter()
        .flat_map(|input| input.changes)
        .collect();
    BlockEntityChanges { block: None, changes }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn changes(indices: &[u64]) -> BlockEntityChanges {
        BlockEntityChanges {
            block: None,
            changes: indices
                .iter()
                .map(|&index| TransactionEntityChanges {
                    tx: Some(Transaction { index, ..Default::default() }),
                    ..Default::default()
                })
                .collect(),
        }
    }

    #[test]
    fn inputs_keep_their_order() {
        let merged = merge([changes(&[4]), changes(&[2]), changes(&[4, 9]), changes(&[2])]);
        let order: Vec<u64> = merged
            .changes
            .iter()
            .map(|c| c.tx.as_ref().unwrap().index)
            .collect();
        assert_eq!(order, vec![4, 2, 4, 9, 2]);
    }
}
