use anyhow::Result;
use substreams::{
    prelude::*,
    store::{StoreGetRaw, StoreSetRaw},
};
use substreams_ethereum::{block_view::LogView, pb::eth, Event};

use crate::{
    abi::psm3::events::PocketSet,
    config::{Config, Tracking},
};

/// The PSM's pocket, the holder of its USDC, as the 20-byte address keyed by component id.
#[substreams::handlers::store]
pub fn store_pocket(params: String, block: eth::v2::Block, store: StoreSetRaw) {
    let config = Config::parse(&params).expect("valid params");
    let id = config.component_id();
    let writes = pocket_writes(&config, &block).expect("the anchor transaction is in its block");
    for (ordinal, pocket) in writes {
        store.set(ordinal, &id, &pocket);
    }
}

/// The pocket writes of `block` as `(ordinal, address)`: the `pocket` param at the anchor
/// transaction's first ordinal, then the new pocket of each tracked `PocketSet`. Fails when the
/// anchor block lacks the anchor transaction.
fn pocket_writes(config: &Config, block: &eth::v2::Block) -> Result<Vec<(u64, Vec<u8>)>> {
    let tracking = Tracking::of(config, block)?;
    let mut writes = vec![];
    if let Tracking::From(anchor) = tracking {
        writes.push((anchor.begin_ordinal, config.pocket.to_vec()));
    }
    for (view, event) in pocket_sets(config, block, tracking) {
        writes.push((view.log.ordinal, event.new_pocket));
    }
    Ok(writes)
}

/// The component's pocket after the current block, a 20-byte address. `None` before the anchor
/// transaction.
pub(crate) fn pocket_of(store: &StoreGetRaw, component_id: &str) -> Option<Vec<u8>> {
    store.get_last(component_id)
}

/// The `PocketSet` events the PSM emits in `block` within `tracking`, in log order.
pub(crate) fn pocket_sets<'a>(
    config: &'a Config,
    block: &'a eth::v2::Block,
    tracking: Tracking<'a>,
) -> impl Iterator<Item = (LogView<'a>, PocketSet)> + 'a {
    block.logs().filter_map(move |view| {
        let log = view.log;
        if log.address != config.psm.as_slice() || !tracking.covers(log.ordinal) {
            return None;
        }
        PocketSet::match_and_decode(log).map(|event| (view, event))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::*;

    #[test]
    fn test_anchor_writes_the_configured_pocket() {
        let config = base_config();
        let block = block(
            21452622,
            vec![
                // A PocketSet before the anchor transaction is outside tracking.
                tx(hash(1), 2, 10, 19, vec![pocket_set_log(PSM, USER, 1, 11)]),
                tx(CREATION_TX, 87, 20, 39, vec![]),
            ],
        );
        assert_eq!(pocket_writes(&config, &block).unwrap(), vec![(20, PSM.to_vec())]);
    }

    #[test]
    fn test_each_pocket_set_writes_its_new_pocket() {
        let config = base_config();
        let middle = [0x33; 20];
        let mut forged = pocket_set_log(PSM, USER, 1, 5);
        forged.address = USER.to_vec();
        let block = block(
            30_000_000,
            vec![
                tx(hash(2), 0, 0, 9, vec![forged, pocket_set_log(PSM, middle, 900, 6)]),
                tx(hash(3), 1, 10, 19, vec![pocket_set_log(middle, NEW_POCKET, 900, 12)]),
            ],
        );
        assert_eq!(
            pocket_writes(&config, &block).unwrap(),
            vec![(6, middle.to_vec()), (12, NEW_POCKET.to_vec())]
        );
    }

    #[test]
    fn test_blocks_before_the_anchor_write_nothing() {
        let config = base_config();
        let block =
            block(21452621, vec![tx(hash(2), 0, 0, 9, vec![pocket_set_log(PSM, USER, 1, 5)])]);
        assert!(pocket_writes(&config, &block)
            .unwrap()
            .is_empty());
    }
}
