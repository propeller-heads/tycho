use substreams::{
    prelude::*,
    store::{StoreGetRaw, StoreSetRaw},
};
use substreams_ethereum::{block_view::LogView, pb::eth, Event};

use crate::{
    abi::psm3::events::PocketSet,
    config::{Config, Tracking},
};

/// Records the PSM's pocket, the holder of its USDC, keyed by component id: the configured pocket
/// in the anchor transaction, then the new pocket of every `PocketSet` the PSM emits.
///
/// A key is present from the component's creation on, so downstream modules read it as the
/// component store too. A PSM log cannot precede its deployment, and every manifest starts at its
/// anchor block, so the `PocketSet`s recorded here all follow the component's creation.
#[substreams::handlers::store]
pub fn store_pocket(params: String, block: eth::v2::Block, store: StoreSetRaw) {
    let config = Config::parse(&params).expect("valid params");
    if block.number < config.creation_block {
        return;
    }
    let id = config.component_id();
    let tracking =
        Tracking::of(&config, &block, true).expect("the anchor transaction is in its block");
    if let Tracking::From(anchor_ordinal) = tracking {
        store.set(anchor_ordinal, &id, &config.pocket.to_vec());
    }
    for (view, event) in pocket_sets(&config, &block, tracking) {
        store.set(view.log.ordinal, &id, &event.new_pocket);
    }
}

/// The component's current pocket, `None` while the component does not exist in this run.
pub fn pocket_of(store: &StoreGetRaw, component_id: &str) -> Option<Vec<u8>> {
    store.get_last(component_id)
}

/// The `PocketSet` events of the PSM in `block` that `tracking` covers, in log order.
pub fn pocket_sets<'a>(
    config: &'a Config,
    block: &'a eth::v2::Block,
    tracking: Tracking,
) -> impl Iterator<Item = (LogView<'a>, PocketSet)> + 'a {
    block.logs().filter_map(move |view| {
        let log = view.log;
        if log.address != config.psm.as_slice() || !tracking.covers(log.ordinal) {
            return None;
        }
        PocketSet::match_and_decode(log).map(|event| (view, event))
    })
}
