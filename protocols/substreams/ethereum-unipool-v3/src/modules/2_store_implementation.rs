//! The beacon's implementation, under the key `implementation`, at the ordinal of its `Upgraded`.

use substreams::store::{StoreNew, StoreSet, StoreSetRaw};

use crate::pb::unipool::v3::Upgrades;

pub const IMPLEMENTATION_KEY: &str = "implementation";

#[substreams::handlers::store]
pub fn store_implementation(upgrades: Upgrades, store: StoreSetRaw) {
    for upgrade in upgrades.upgrades {
        store.set(upgrade.ordinal, IMPLEMENTATION_KEY, &upgrade.implementation);
    }
}
