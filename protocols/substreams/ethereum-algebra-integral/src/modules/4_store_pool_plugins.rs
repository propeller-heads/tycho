use substreams::store::{StoreGet, StoreGetString, StoreNew, StoreSet, StoreSetString};

use crate::{
    modules::store_pools::pool_key,
    pb::algebra::integral::v1::{events::pool_event::Typ, Events},
};

/// Store key of the reverse lookup, plugin address to pool address (both hex). Every deployed
/// plugin serves one pool; a plugin shared by pools would need a list here.
pub(crate) fn plugin_pool_key(plugin: &[u8]) -> String {
    format!("pool_of:{}", hex::encode(plugin))
}

/// A string store as the pool modules read it. Unit tests implement it over a map.
pub(crate) trait StringStore {
    /// The value of `key` after every write of the block up to `ordinal`.
    fn value_at(&self, ordinal: u64, key: &str) -> Option<String>;
}

impl StringStore for StoreGetString {
    fn value_at(&self, ordinal: u64, key: &str) -> Option<String> {
        self.get_at(ordinal, key)
    }
}

/// A write to a string store.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct StoreWrite {
    /// Ordinal of the log or event the write comes from.
    pub(crate) ordinal: u64,
    pub(crate) key: String,
    pub(crate) value: String,
}

/// The address `value`, which this package stored under `key` (or under one of the keys `key`
/// names), holds.
///
/// # Panics
///
/// When `value` is not hex. The package stores addresses with `hex::encode` only, so its own
/// data is broken and nothing it derives from the store can be trusted.
pub(crate) fn stored_address(key: &str, value: &str) -> Vec<u8> {
    hex::decode(value).unwrap_or_else(|error| {
        panic!("store value {value:?} under {key} is not hex, but the package writes hex: {error}")
    })
}

/// `address`, or `None` for an empty or zero address, which stands for no plugin.
fn some_plugin(address: Vec<u8>) -> Option<Vec<u8>> {
    address
        .iter()
        .any(|byte| *byte != 0)
        .then_some(address)
}

/// The plugin address under `key` after every write of the block up to `ordinal`, or `None`
/// when the store has no entry, or an empty or zero address, there.
pub(crate) fn plugin_value_at(
    store: &impl StringStore,
    ordinal: u64,
    key: &str,
) -> Option<Vec<u8>> {
    some_plugin(stored_address(key, &store.value_at(ordinal, key)?))
}

/// The plugin `pool` names after every event of the block up to `ordinal`, if any.
pub(crate) fn plugin_at(
    pool_plugins: &impl StringStore,
    ordinal: u64,
    pool: &[u8],
) -> Option<Vec<u8>> {
    plugin_value_at(pool_plugins, ordinal, &pool_key(pool))
}

/// The pool whose plugin is `plugin` after every event of the block up to `ordinal`, if any.
pub(crate) fn current_pool_of(
    pool_plugins: &impl StringStore,
    plugin: &[u8],
    ordinal: u64,
) -> Option<Vec<u8>> {
    let key = plugin_pool_key(plugin);
    let pool = stored_address(&key, &pool_plugins.value_at(ordinal, &key)?);
    (plugin_at(pool_plugins, ordinal, &pool).as_deref() == Some(plugin)).then_some(pool)
}

/// A `Plugin` event that changes the plugin a pool names.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PluginSwitch {
    /// The plugin the pool named before the event, if any.
    pub(crate) old: Option<Vec<u8>>,
    /// The plugin it names from the event on, if any.
    pub(crate) new: Option<Vec<u8>>,
}

/// What the `Plugin` event at `ordinal`, naming `named`, changes on `pool`, or `None` when it
/// names the plugin the pool already names. The one place that decides whether such an event
/// changes anything the pool carries.
pub(crate) fn plugin_switch(
    pool_plugins: &impl StringStore,
    ordinal: u64,
    pool: &[u8],
    named: &[u8],
) -> Option<PluginSwitch> {
    let old = plugin_at(pool_plugins, ordinal.saturating_sub(1), pool);
    let new = some_plugin(named.to_vec());
    (old != new).then_some(PluginSwitch { old, new })
}

/// What the block's events write: each pool's current plugin address (hex), under
/// [`pool_key`], and the reverse, under [`plugin_pool_key`].
pub(crate) fn pool_plugin_writes(events: &Events) -> Vec<StoreWrite> {
    let mut writes = Vec::new();
    for event in &events.pool_events {
        let Some(Typ::Plugin(plugin)) = &event.typ else {
            continue;
        };
        let ordinal = event.log_ordinal;
        let pool = pool_key(&event.pool_address);
        writes.push(StoreWrite { ordinal, key: pool.clone(), value: hex::encode(&plugin.plugin) });
        writes.push(StoreWrite { ordinal, key: plugin_pool_key(&plugin.plugin), value: pool });
    }
    writes
}

/// Tracks what [`pool_plugin_writes`] lists.
#[substreams::handlers::store]
pub fn store_pool_plugins(events: Events, store: StoreSetString) {
    for write in pool_plugin_writes(&events) {
        store.set(write.ordinal, write.key, &write.value);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[should_panic(expected = "store value \"0xzz\" under pool_of:")]
    fn a_stored_value_that_is_not_hex_stops_the_module() {
        stored_address(&plugin_pool_key(&[0xa1; 20]), "0xzz");
    }

    #[test]
    fn empty_and_zero_stored_plugins_are_no_plugin() {
        assert_eq!(some_plugin(stored_address("key", "")), None);
        assert_eq!(some_plugin(stored_address("key", &hex::encode([0u8; 20]))), None);
        assert_eq!(some_plugin(stored_address("key", "a1")), Some(vec![0xa1]));
    }
}
