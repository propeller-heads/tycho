use std::{
    collections::{HashMap, HashSet},
    str::FromStr,
    vec,
};

use itertools::Itertools;
use serde::Deserialize;
use substreams::{
    pb::substreams::StoreDeltas,
    scalar::BigInt,
    store::{StoreGet, StoreGetArray, StoreGetBigInt, StoreGetString},
};
use substreams_ethereum::pb::eth::v2::{self as eth};
use substreams_helper::hex::Hexable;
use tycho_substreams::{
    block_storage::get_block_storage_changes,
    entrypoint::create_entrypoint,
    prelude::{entry_point_params::TraceData, *},
};

use crate::{
    abi::plugin::functions::BeforeSwap,
    modules::{
        map_store_ticks::{gross_liquidity_key, net_liquidity_key},
        store_plugin_beacons::{
            beacon_bindings, beacon_pools_keys, followed_plugin_at, implementation_known_at,
            plugin_beacon_key, trace_at, tracked_beacon_key, ListStore,
        },
        store_pool_plugins::{
            current_pool_of, plugin_at, plugin_switch, stored_address, PluginSwitch, StringStore,
        },
    },
    pb::algebra::integral::v1::{
        events::{pool_event::Typ, PoolEvent},
        Events, LiquidityChanges, TickDeltas,
    },
    plugin::{
        beacon::{beacon_upgrades, plugin_implementation},
        changes::{
            implementation_attribute, named_plugin_attributes, updated_plugin_attributes,
            PLUGIN_IMPL,
        },
        live_calls,
        modules::{lists_slot, modules_named, PluginModule},
    },
};

/// Pool calls the plugin's `beforeSwap` when this `pluginConfig` flag is set.
const BEFORE_SWAP_FLAG: u32 = 1;
const BEFORE_SWAP_SIGNATURE: &str = "beforeSwap(address,address,bool,int256,uint160,bool,bytes)";
/// `TickMath.MIN_SQRT_RATIO + 1`: the loosest price limit of a zero-for-one swap.
const MIN_SQRT_RATIO_PLUS_ONE: u64 = 4_295_128_740;

/// What differs between the chains this package is deployed on.
#[derive(Debug, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Params {
    /// Whether the chain's indexer runs the Dynamic Contract Indexer. With it, each plugin's
    /// `beforeSwap` is registered as an entrypoint and the block's storage changes are emitted,
    /// so a plugin with no native handler can be simulated in the VM.
    dci: bool,
    /// The plugin modules the deployment's plugins are built from, separated by commas: see
    /// [`modules_named`]. Required: without it no module attribute is indexed and simulation
    /// rejects every pool that has a plugin.
    modules: String,
}

#[substreams::handlers::map]
// The manifest fixes the handler's inputs, one argument each.
#[allow(clippy::too_many_arguments)]
pub fn map_protocol_changes(
    params: String,
    block: eth::Block,
    created_pools: BlockEntityChanges,
    events: Events,
    balance_changes: BlockEntityChanges,
    ticks_map_deltas: TickDeltas,
    ticks_store: StoreGetBigInt,
    pool_liquidity_changes: LiquidityChanges,
    pool_liquidity_store_deltas: StoreDeltas,
    pool_plugins_store: StoreGetString,
    plugin_beacons_store: StoreGetString,
    beacon_pools_store: StoreGetArray<String>,
) -> BlockChanges {
    let params: Params = serde_qs::from_str(&params).expect("invalid map_protocol_changes params");
    // A manifest naming a module the package lacks must not run: see `modules_named`.
    let modules = modules_named(&params.modules).unwrap_or_else(|error| panic!("{error}"));
    let mut transaction_changes: HashMap<_, TransactionChangesBuilder> = HashMap::new();

    // Pool creations first: a balance of a pool created in the same transaction follows them.
    for change in created_pools
        .changes
        .into_iter()
        .chain(balance_changes.changes)
    {
        let tx = change.tx.as_ref().unwrap();
        let builder = transaction_changes
            .entry(tx.index)
            .or_insert_with(|| TransactionChangesBuilder::new(tx));
        change
            .component_changes
            .iter()
            .for_each(|c| {
                builder.add_protocol_component(c);
            });
        change
            .entity_changes
            .iter()
            .for_each(|ec| {
                builder.add_entity_change(ec);
            });
        change
            .balance_changes
            .iter()
            .for_each(|bc| {
                builder.add_balance_change(bc);
            });
    }

    // Insert tick changes. An Algebra tick stays initialized, and bounds swap steps, while its
    // gross liquidity is positive, so a tick is created and deleted on its gross liquidity and
    // carries its net liquidity as the value, which may be zero.
    for tick_delta in ticks_map_deltas.deltas {
        // `store_ticks_liquidity` adds to both keys at this delta's ordinal.
        let read = |key: String| {
            ticks_store
                .get_at(tick_delta.ordinal, &key)
                .unwrap_or_else(|| {
                    panic!("tick store has no {key} at ordinal {}", tick_delta.ordinal)
                })
        };
        let net = read(net_liquidity_key(&tick_delta.pool_address, tick_delta.tick_index));
        let gross = read(gross_liquidity_key(&tick_delta.pool_address, tick_delta.tick_index));
        let change = tick_change_type(
            &gross,
            &BigInt::from_signed_bytes_be(&tick_delta.liquidity_gross_delta),
        );
        let tx = tick_delta.transaction.unwrap();
        let builder = transaction_changes
            .entry(tx.index)
            .or_insert_with(|| TransactionChangesBuilder::new(&tx));
        builder.add_entity_change(&EntityChanges {
            component_id: tick_delta.pool_address.to_hex(),
            attributes: vec![Attribute {
                name: format!("ticks/{}", tick_delta.tick_index),
                value: net.to_signed_bytes_be(),
                change: change.into(),
            }],
        });
    }

    // `store_liquidity` holds the pool's active liquidity; its deltas carry the new value.
    pool_liquidity_store_deltas
        .deltas
        .into_iter()
        .zip(pool_liquidity_changes.changes)
        .for_each(|(store_delta, change)| {
            let new_value_bigint = BigInt::from_str(
                String::from_utf8(store_delta.new_value)
                    .unwrap()
                    .split(':')
                    .nth(1)
                    .unwrap(),
            )
            .unwrap();
            let tx = change.transaction.unwrap();
            let builder = transaction_changes
                .entry(tx.index)
                .or_insert_with(|| TransactionChangesBuilder::new(&tx));

            builder.add_entity_change(&EntityChanges {
                component_id: change.pool_address.to_hex(),
                attributes: vec![Attribute {
                    name: "liquidity".to_string(),
                    value: new_value_bigint.to_bytes_be().1,
                    change: ChangeType::Update.into(),
                }],
            });
        });

    let stores = PluginStores {
        pool_plugins: &pool_plugins_store,
        plugin_beacons: &plugin_beacons_store,
        beacon_pools: &beacon_pools_store,
    };
    add_plugin_changes(&mut transaction_changes, &block, &events.pool_events, &modules, &stores);
    add_pool_event_changes(
        &mut transaction_changes,
        events.pool_events,
        params.dci,
        &pool_plugins_store,
    );

    BlockChanges {
        block: Some((&block).into()),
        changes: transaction_changes
            .drain()
            .sorted_unstable_by_key(|(index, _)| *index)
            .filter_map(|(_, builder)| builder.build())
            .map(created_pools_create_their_attributes)
            .collect::<Vec<_>>(),
        // Only the Dynamic Contract Indexer reads the block's storage changes.
        storage_changes: if params.dci { get_block_storage_changes(&block) } else { Vec::new() },
    }
}

/// `changes` with every attribute update of a pool created in its transaction turned into a
/// creation.
///
/// A pool is created with its attributes at zero, and the pool events of its creation
/// transaction (`Initialize`, `Fee`, `Plugin`, `PluginConfig`, a first `Mint`) set them again as
/// updates. A transaction's builder keeps the last change it is given for an attribute, so
/// without this the indexer would receive the first value of each as an update of an attribute
/// it never saw created, and a revert of the block would find no creation to undo.
fn created_pools_create_their_attributes(mut changes: TransactionChanges) -> TransactionChanges {
    let created: HashSet<String> = changes
        .component_changes
        .iter()
        .map(|component| component.id.clone())
        .collect();
    for entity in &mut changes.entity_changes {
        if !created.contains(&entity.component_id) {
            continue;
        }
        for attribute in &mut entity.attributes {
            if attribute.change() == ChangeType::Update {
                attribute.change = ChangeType::Creation.into();
            }
        }
    }
    changes
}

/// Adds each pool event's attributes to the block's changes and, when `dci` is set, the
/// plugin's `beforeSwap` as an entrypoint whenever a pool enables it, so the plugin's code and
/// storage (and the pool's) are indexed for VM simulation.
///
/// The entrypoint is registered on `PluginConfig` rather than on `Plugin` because the plugin's
/// oracle is only initialized once the pool is, and a trace before that reverts. `setPlugin`
/// resets the config to zero, so a new plugin always gets a `PluginConfig` of its own. When the
/// trace fails, as for a plugin that refuses swaps until a start time, the indexer writes
/// `paused = 2` on the pool, and nothing clears it. A contract the plugin starts calling after
/// its last trace, such as a fee source turned on later, is not traced: see "VM quotes and the
/// DCI trace" in the README.
fn add_pool_event_changes(
    transaction_changes: &mut HashMap<u64, TransactionChangesBuilder>,
    pool_events: Vec<PoolEvent>,
    dci: bool,
    pool_plugins: &impl StringStore,
) {
    let mut registered_entrypoints = HashSet::new();
    for event in pool_events {
        let typ = event.typ.unwrap();
        let tx = event.transaction.unwrap();
        let builder = transaction_changes
            .entry(tx.index)
            .or_insert_with(|| TransactionChangesBuilder::new(&tx));

        let calls_before_swap = matches!(
            &typ,
            Typ::PluginConfig(config) if config.plugin_config & BEFORE_SWAP_FLAG != 0
        );
        if dci && calls_before_swap {
            let plugin = plugin_at(pool_plugins, event.log_ordinal, &event.pool_address);
            if let Some(plugin) = plugin {
                if registered_entrypoints.insert((event.pool_address.clone(), plugin.clone())) {
                    let (entrypoint, params) = before_swap_entrypoint(&event.pool_address, plugin);
                    builder.add_entrypoint(&entrypoint);
                    builder.add_entrypoint_params(&params);
                }
            }
        }

        let attributes = event_attributes(typ);
        if attributes.is_empty() {
            continue;
        }
        builder.add_entity_change(&EntityChanges {
            component_id: event.pool_address.to_hex(),
            attributes,
        });
    }
}

/// The stores the plugin wiring reads.
struct PluginStores<'a, S, L> {
    /// `store_pool_plugins`.
    pool_plugins: &'a S,
    /// `store_plugin_beacons`.
    plugin_beacons: &'a S,
    /// `store_beacon_pools`.
    beacon_pools: &'a L,
}

/// Adds to the block's changes what it changes on the attributes pools carry for their
/// plugins: what each `Plugin` event of `pool_events` does to its pool, then what
/// [`followed_plugin_changes`] lists, in ordinal order. That list leaves out a plugin in the
/// transaction that names it, whose naming already holds the transaction's last values. The
/// builder of a transaction keeps the last value and change type it is given for an attribute.
fn add_plugin_changes(
    transaction_changes: &mut HashMap<u64, TransactionChangesBuilder>,
    block: &eth::Block,
    pool_events: &[PoolEvent],
    modules: &[&PluginModule],
    stores: &PluginStores<impl StringStore, impl ListStore>,
) {
    // The transactions in which a pool names a plugin they created, whose writes are emitted
    // as creations.
    let mut namings: HashSet<(u32, Vec<u8>)> = HashSet::new();
    for event in pool_events {
        let (Some(Typ::Plugin(named)), Some(tx)) = (&event.typ, &event.transaction) else {
            continue;
        };
        let Some(trace) = trace_at(block, tx.index) else {
            continue;
        };
        let Some(change) = naming_change(
            trace,
            &event.pool_address,
            &named.plugin,
            event.log_ordinal,
            modules,
            stores,
        ) else {
            continue;
        };
        if change.followed {
            namings.insert((trace.index, named.plugin.clone()));
        }
        let builder = transaction_changes
            .entry(tx.index)
            .or_insert_with(|| TransactionChangesBuilder::new(tx));
        apply_naming_change(builder, &event.pool_address.to_hex(), change);
    }

    let later_changes = followed_plugin_changes(block, modules, &namings, stores);
    for change in later_changes
        .into_iter()
        .sorted_by_key(|change| change.ordinal)
    {
        let tx: Transaction = change.trace.into();
        transaction_changes
            .entry(tx.index)
            .or_insert_with(|| TransactionChangesBuilder::new(&tx))
            .add_entity_change(&EntityChanges {
                component_id: change.pool.to_hex(),
                attributes: change.attributes,
            });
    }
}

/// A change to the attributes a pool carries for its plugin, made in `trace` by something
/// other than the pool's own events.
struct PluginChange<'a> {
    trace: &'a eth::TransactionTrace,
    /// Where in the block the change was made: a transaction can make several to one attribute,
    /// and its builder keeps the last.
    ordinal: u64,
    pool: Vec<u8>,
    attributes: Vec<Attribute>,
}

/// What the block changes on pools that follow a plugin named earlier: module configuration
/// the plugin wrote, the plugin's move to another beacon, and upgrades of the beacon it is
/// bound to. `namings` lists the transactions whose `Plugin` event already emitted the
/// plugin's writes and implementation.
fn followed_plugin_changes<'a>(
    block: &'a eth::Block,
    modules: &[&PluginModule],
    namings: &HashSet<(u32, Vec<u8>)>,
    stores: &PluginStores<impl StringStore, impl ListStore>,
) -> Vec<PluginChange<'a>> {
    let PluginStores { pool_plugins, plugin_beacons, beacon_pools } = *stores;
    let mut changes = Vec::new();

    // Module configuration a pool's plugin wrote after it was named. The slot filter comes
    // first: a swap writes only the plugin's volatility oracle, which no module lists, so it
    // costs no store read.
    for trace in block.transactions() {
        for (plugin, ordinal) in module_slot_writers(trace, modules) {
            if namings.contains(&(trace.index, plugin.clone())) {
                continue;
            }
            let Some(pool) = current_pool_of(pool_plugins, &plugin, ordinal) else {
                continue;
            };
            if !follows_after(plugin_beacons, trace, &pool, &plugin) {
                continue;
            }
            let attributes = updated_plugin_attributes(trace, &plugin, modules);
            if attributes.is_empty() {
                continue;
            }
            changes.push(PluginChange { trace, ordinal, pool, attributes });
        }
    }

    // A plugin bound to another beacon after it was named runs that beacon's implementation.
    // The proxy reads the implementation from the beacon it is bound to, in the same
    // transaction; when the trace does not show that read the implementation is unknown and
    // the package deletes `plugin_impl`, which stops quotes for the pool where no VM fallback
    // exists. It stays unknown until a later binding shows the read or the pool names another
    // plugin.
    for binding in beacon_bindings(block, pool_plugins) {
        if namings.contains(&(binding.tx_index, binding.plugin.clone())) {
            continue;
        }
        let Some(trace) = trace_at(block, binding.tx_index.into()) else {
            continue;
        };
        if !follows_after(plugin_beacons, trace, &binding.pool, &binding.plugin) {
            continue;
        }
        let had_implementation = implementation_known_at(
            plugin_beacons,
            binding.ordinal.saturating_sub(1),
            &binding.plugin,
        );
        let attribute = match (plugin_implementation(trace, &binding.plugin), had_implementation) {
            (Some(implementation), true) => {
                implementation_attribute(&implementation, ChangeType::Update)
            }
            (Some(implementation), false) => {
                implementation_attribute(&implementation, ChangeType::Creation)
            }
            (None, true) => implementation_attribute(&[], ChangeType::Deletion),
            (None, false) => continue,
        };
        changes.push(PluginChange {
            trace,
            ordinal: binding.ordinal,
            pool: binding.pool,
            attributes: vec![attribute],
        });
    }

    // A beacon's upgrade changes the implementation of every pool whose plugin is bound to it.
    // Proxies of every kind log `Upgraded`, so only beacons some pool's plugin was bound to are
    // followed, and a pool listed under a beacon counts only while its current plugin is still
    // bound to it and the pool has a `plugin_impl` to update. In the transaction that names the
    // plugin, the naming's implementation already includes the transaction's upgrades.
    for trace in block.transactions() {
        for upgrade in beacon_upgrades(trace) {
            if plugin_beacons
                .value_at(upgrade.ordinal, &tracked_beacon_key(&upgrade.beacon))
                .is_none()
            {
                continue;
            }
            let beacon = hex::encode(&upgrade.beacon);
            let mut pools = HashSet::new();
            for key in beacon_pools_keys(&upgrade.beacon) {
                for pool in beacon_pools.list_at(upgrade.ordinal, &key) {
                    pools.insert(stored_address(&key, &pool));
                }
            }
            for pool in pools.into_iter().sorted() {
                let Some(plugin) = plugin_at(pool_plugins, upgrade.ordinal, &pool) else {
                    continue;
                };
                if namings.contains(&(trace.index, plugin.clone())) {
                    continue;
                }
                let bound_to_beacon = plugin_beacons
                    .value_at(upgrade.ordinal, &plugin_beacon_key(&plugin))
                    .is_some_and(|current| current == beacon);
                if !bound_to_beacon ||
                    !follows_after(plugin_beacons, trace, &pool, &plugin) ||
                    !implementation_known_at(plugin_beacons, upgrade.ordinal, &plugin)
                {
                    continue;
                }
                changes.push(PluginChange {
                    trace,
                    ordinal: upgrade.ordinal,
                    pool,
                    attributes: vec![implementation_attribute(
                        &upgrade.implementation,
                        ChangeType::Update,
                    )],
                });
            }
        }
    }

    changes
}

/// The contracts that wrote a slot one of `modules` lists in `trace`, outside reverted calls,
/// each with the ordinal of its first such write.
fn module_slot_writers(
    trace: &eth::TransactionTrace,
    modules: &[&PluginModule],
) -> Vec<(Vec<u8>, u64)> {
    let mut writers: Vec<(Vec<u8>, u64)> = Vec::new();
    for call in live_calls(trace) {
        for change in &call.storage_changes {
            if !lists_slot(modules, &change.key) {
                continue;
            }
            match writers
                .iter_mut()
                .find(|(address, _)| *address == change.address)
            {
                Some((_, ordinal)) => *ordinal = (*ordinal).min(change.ordinal),
                None => writers.push((change.address.clone(), change.ordinal)),
            }
        }
    }
    writers
}

/// Whether `pool` carries `plugin`'s attributes when `trace` ends. A change `plugin` makes
/// earlier in a transaction that ends with the pool on another plugin, or on one it does not
/// follow, is not emitted: it would bring back an attribute the switch deleted.
fn follows_after(
    plugin_beacons: &impl StringStore,
    trace: &eth::TransactionTrace,
    pool: &[u8],
    plugin: &[u8],
) -> bool {
    followed_plugin_at(plugin_beacons, trace.end_ordinal, pool).as_deref() == Some(plugin)
}

/// What a `Plugin` event that changes a pool's plugin does to the pool, besides its `plugin`
/// attribute.
#[derive(Debug, PartialEq)]
struct NamingChange {
    /// Deletions of what the pool carried for the old plugin and, when the transaction created
    /// the new plugin, its implementation and module fields.
    attributes: Vec<Attribute>,
    /// Whether the pool now carries the new plugin's attributes.
    followed: bool,
}

/// The change the `Plugin` event at `ordinal` makes to `pool`, which names `named` from then
/// on. `None` when `named` is the plugin the pool already names: nothing it carries changes.
///
/// A deletion is emitted only for an attribute the pool has, as `store_plugin_beacons` records
/// it: storage rejects the deletion of an attribute it holds no row for. A pool has module
/// fields, and a `plugin_impl` if its plugin's implementation is known, while it follows a
/// plugin.
///
/// A pool follows a plugin created in the naming transaction (the deployment assumption of
/// [`crate::plugin::changes`]); a pool that names any other plugin carries none of its
/// attributes, so it has no `plugin_impl` and simulation does not quote it natively.
fn naming_change(
    trace: &eth::TransactionTrace,
    pool: &[u8],
    named: &[u8],
    ordinal: u64,
    modules: &[&PluginModule],
    stores: &PluginStores<impl StringStore, impl ListStore>,
) -> Option<NamingChange> {
    let PluginStores { pool_plugins, plugin_beacons, .. } = *stores;
    let before = ordinal.saturating_sub(1);
    let PluginSwitch { old: old_plugin, new: new_plugin } =
        plugin_switch(pool_plugins, ordinal, pool, named)?;

    let was_followed =
        old_plugin.is_some() && followed_plugin_at(plugin_beacons, before, pool) == old_plugin;
    let mut carried: HashSet<&str> = HashSet::new();
    if was_followed {
        carried.extend(modules.iter().flat_map(|module| {
            module
                .fields
                .iter()
                .map(|field| field.name())
        }));
        if old_plugin
            .as_ref()
            .is_some_and(|plugin| implementation_known_at(plugin_beacons, before, plugin))
        {
            carried.insert(PLUGIN_IMPL);
        }
    }

    // Whether the pool follows the new plugin is the store's decision, read back here.
    let followed =
        new_plugin.is_some() && followed_plugin_at(plugin_beacons, ordinal, pool) == new_plugin;
    let created = new_plugin
        .as_ref()
        .filter(|_| followed)
        .and_then(|plugin| named_plugin_attributes(trace, plugin, modules));

    // What the new plugin sets is an update of an attribute the pool had when the transaction
    // began, and a creation otherwise, whatever the transaction did to it before this event.
    let before_trace = trace.begin_ordinal.saturating_sub(1);
    let first_plugin = followed_plugin_at(plugin_beacons, before_trace, pool);
    let had_fields = first_plugin.is_some();
    let had_implementation = first_plugin
        .as_ref()
        .is_some_and(|plugin| implementation_known_at(plugin_beacons, before_trace, plugin));
    let mut attributes: Vec<Attribute> = created
        .unwrap_or_default()
        .into_iter()
        .map(|attribute| {
            carried.remove(attribute.name.as_str());
            let existed =
                if attribute.name == PLUGIN_IMPL { had_implementation } else { had_fields };
            let change = if existed { ChangeType::Update } else { ChangeType::Creation };
            Attribute { change: change.into(), ..attribute }
        })
        .collect();
    attributes.extend(
        carried
            .into_iter()
            .sorted()
            .map(|name| Attribute {
                name: name.to_string(),
                value: Vec::new(),
                change: ChangeType::Deletion.into(),
            }),
    );

    Some(NamingChange { attributes, followed })
}

fn apply_naming_change(
    builder: &mut TransactionChangesBuilder,
    component_id: &str,
    change: NamingChange,
) {
    if !change.attributes.is_empty() {
        builder.add_entity_change(&EntityChanges {
            component_id: component_id.to_string(),
            attributes: change.attributes,
        });
    }
}

/// Entrypoint tracing the plugin's `beforeSwap` as the pool calls it: a one-wei zero-for-one
/// swap, which touches the same oracle, fee configuration and pool state as any other swap. The
/// other direction reads its premium and override from the same fee-override layout and reaches
/// the same fee source, so one direction loads everything the other reads.
fn before_swap_entrypoint(pool: &[u8], plugin: Vec<u8>) -> (EntryPoint, EntryPointParams) {
    let calldata = BeforeSwap {
        sender: pool.to_vec(),
        recipient: pool.to_vec(),
        zero_to_one: true,
        amount_required: BigInt::from(1),
        limit_sqrt_price: BigInt::from(MIN_SQRT_RATIO_PLUS_ONE),
        with_payment_in_advance: false,
        data: vec![],
    }
    .encode();
    create_entrypoint(
        plugin,
        BEFORE_SWAP_SIGNATURE.to_string(),
        pool.to_hex(),
        TraceData::Rpc(RpcTraceData { caller: Some(pool.to_vec()), calldata }),
    )
}

/// A tick is created when its gross liquidity turns positive and deleted when it returns to
/// zero, whatever its net liquidity does.
fn tick_change_type(gross: &BigInt, gross_delta: &BigInt) -> ChangeType {
    if gross.is_zero() {
        ChangeType::Deletion
    } else if (gross.clone() - gross_delta.clone()).is_zero() {
        ChangeType::Creation
    } else {
        ChangeType::Update
    }
}

fn update(name: &str, value: Vec<u8>) -> Attribute {
    Attribute { name: name.to_string(), value, change: ChangeType::Update.into() }
}

/// The attributes a pool event sets on its pool.
fn event_attributes(ty: Typ) -> Vec<Attribute> {
    match ty {
        Typ::Initialize(init) => vec![
            update("sqrt_price_x96", init.sqrt_price),
            update("tick", BigInt::from(init.tick).to_signed_bytes_be()),
        ],
        Typ::Swap(swap) => vec![
            update("sqrt_price_x96", swap.sqrt_price),
            update("tick", BigInt::from(swap.tick).to_signed_bytes_be()),
        ],
        Typ::Fee(fee) => vec![update("fee", BigInt::from(fee.fee).to_bytes_be().1)],
        Typ::Plugin(plugin) => vec![update("plugin", plugin.plugin)],
        Typ::PluginConfig(config) => {
            vec![update(
                "plugin_config",
                BigInt::from(config.plugin_config)
                    .to_bytes_be()
                    .1,
            )]
        }
        Typ::Mint(_) | Typ::Burn(_) => vec![],
    }
}

#[cfg(test)]
mod tests {
    use hex_literal::hex;
    use rstest::rstest;
    use substreams_ethereum::pb::eth::v2::CallType;

    use super::*;
    use crate::{
        modules::{
            store_plugin_beacons::{beacon_pool_writes, plugin_beacon_writes},
            store_pool_plugins::{pool_plugin_writes, StoreWrite},
            store_pools::pool_key,
        },
        pb::algebra::integral::v1::events::{
            pool_event::{self, Plugin},
            PoolEvent,
        },
        plugin::{
            modules::algebra::dynamic_fee::FEE_CONFIG_SLOT,
            test_support::{
                address_log, beacon_proxy_constructor, implementation_read, BASE_FEE_500,
                BASE_FEE_800, BEACON_UPGRADED_TOPIC, UPGRADED_TOPIC,
            },
        },
    };

    #[test]
    fn tick_is_created_on_first_gross_liquidity_and_deleted_on_last() {
        let big = |value: i64| BigInt::from(value);

        assert_eq!(tick_change_type(&big(1_000), &big(1_000)), ChangeType::Creation);
        assert_eq!(tick_change_type(&big(1_500), &big(500)), ChangeType::Update);
        assert_eq!(tick_change_type(&big(1_000), &big(-500)), ChangeType::Update);
        assert_eq!(tick_change_type(&big(0), &big(-1_000)), ChangeType::Deletion);
    }

    #[test]
    fn params_say_whether_the_chain_runs_dci_and_name_the_modules() {
        let params: Params = serde_qs::from_str("dci=true&modules=dynamic_fee,fee_override")
            .expect("the params should parse");

        assert_eq!(params, Params { dci: true, modules: "dynamic_fee,fee_override".to_string() });
        let error = |params: &str| {
            serde_qs::from_str::<Params>(params)
                .expect_err("the params should be rejected")
                .to_string()
        };
        let unknown = error("dci=true&modules=dynamic_fee&factory=0x00");
        assert!(unknown.contains("unknown field `factory`"), "{unknown}");
        // A manifest that leaves out `modules` must not run.
        let missing = error("dci=true");
        assert!(missing.contains("missing field `modules`"), "{missing}");
    }

    const ETHEREUM_MANIFEST: &str = include_str!("../../ethereum-nami-v4.yaml");
    const BASE_MANIFEST: &str = include_str!("../../base-nami-v4.yaml");
    const ROBINHOOD_MANIFEST: &str = include_str!("../../robinhood-nami-v4.yaml");

    /// The `map_protocol_changes` params a manifest sets.
    fn manifest_params(name: &str, manifest: &str) -> Params {
        let params = manifest
            .lines()
            .find_map(|line| {
                line.trim()
                    .strip_prefix("map_protocol_changes: ")
            })
            .unwrap_or_else(|| panic!("the {name} manifest sets no map_protocol_changes params"));
        serde_qs::from_str(params.trim_matches('"'))
            .unwrap_or_else(|error| panic!("the {name} manifest's params: {error}"))
    }

    #[test]
    fn every_manifests_params_parse_and_name_indexed_modules() {
        for (name, manifest) in [
            ("ethereum", ETHEREUM_MANIFEST),
            ("base", BASE_MANIFEST),
            ("robinhood", ROBINHOOD_MANIFEST),
        ] {
            let params = manifest_params(name, manifest);
            modules_named(&params.modules)
                .unwrap_or_else(|error| panic!("the {name} manifest's modules: {error}"));
        }
    }

    const PLUGIN: [u8; 20] = [0xb0; 20];
    const OTHER: [u8; 20] = [0xc0; 20];

    fn call(call_type: CallType, address: [u8; 20], state_reverted: bool) -> eth::Call {
        eth::Call {
            call_type: call_type.into(),
            address: address.to_vec(),
            state_reverted,
            ..Default::default()
        }
    }

    fn write(address: [u8; 20], slot: &[u8; 32], ordinal: u64) -> eth::StorageChange {
        eth::StorageChange {
            address: address.to_vec(),
            key: slot.to_vec(),
            new_value: vec![1],
            ordinal,
            ..Default::default()
        }
    }

    #[test]
    fn only_writes_to_module_slots_outside_reverted_calls_name_a_writer() {
        let modules = modules_named("dynamic_fee").expect("dynamic_fee is indexed");
        let module_slot = modules[0].fields[0].slot();
        // The volatility oracle's header slot, which no module lists.
        let oracle_slot = [0x4c; 32];
        let mut live = call(CallType::Call, PLUGIN, false);
        live.storage_changes = vec![
            write(PLUGIN, &oracle_slot, 5),
            write(PLUGIN, module_slot, 9),
            write(PLUGIN, module_slot, 7),
            write(OTHER, &oracle_slot, 8),
        ];
        let mut reverted = call(CallType::Call, OTHER, true);
        reverted.storage_changes = vec![write(OTHER, module_slot, 3)];
        let trace = eth::TransactionTrace { calls: vec![live, reverted], ..Default::default() };

        assert_eq!(module_slot_writers(&trace, &modules), vec![(PLUGIN.to_vec(), 7)]);
        assert!(module_slot_writers(&trace, &[]).is_empty());
    }

    /// A string store over a map: the values before the block and the block's writes.
    #[derive(Default)]
    struct MapStore {
        committed: HashMap<String, String>,
        block: Vec<StoreWrite>,
    }

    impl StringStore for MapStore {
        fn value_at(&self, ordinal: u64, key: &str) -> Option<String> {
            self.block
                .iter()
                .rfind(|write| write.ordinal <= ordinal && write.key == key)
                .map(|write| write.value.clone())
                .or_else(|| self.committed.get(key).cloned())
        }
    }

    impl MapStore {
        fn commit(&mut self) {
            for write in self.block.drain(..) {
                self.committed
                    .insert(write.key, write.value);
            }
        }
    }

    /// A list store over a map, as [`MapStore`] is a string store.
    #[derive(Default)]
    struct ListMapStore {
        committed: HashMap<String, Vec<String>>,
        block: Vec<StoreWrite>,
        /// How many lists were read.
        reads: std::cell::Cell<usize>,
    }

    impl ListStore for ListMapStore {
        fn list_at(&self, ordinal: u64, key: &str) -> Vec<String> {
            self.reads.set(self.reads.get() + 1);
            let mut list = self
                .committed
                .get(key)
                .cloned()
                .unwrap_or_default();
            list.extend(
                self.block
                    .iter()
                    .filter(|write| write.ordinal <= ordinal && write.key == key)
                    .map(|write| write.value.clone()),
            );
            list
        }
    }

    impl ListMapStore {
        fn commit(&mut self) {
            for write in self.block.drain(..) {
                self.committed
                    .entry(write.key)
                    .or_default()
                    .push(write.value);
            }
        }
    }

    const POOL: [u8; 20] = [0x11; 20];
    const PLUGIN_X: [u8; 20] = [0xa1; 20];
    const PLUGIN_Y: [u8; 20] = [0xa2; 20];
    const NO_PLUGIN: [u8; 20] = [0; 20];
    const BEACON: [u8; 20] = [0x44; 20];
    const IMPLEMENTATION: [u8; 20] = [0x65; 20];
    const OTHER_BEACON: [u8; 20] = [0x45; 20];
    const NEW_IMPLEMENTATION: [u8; 20] = [0x66; 20];
    /// A write of `fee_word` to `plugin`'s fee configuration at ordinal 2.
    fn fee_write(plugin: [u8; 20], fee_word: [u8; 32]) -> eth::StorageChange {
        eth::StorageChange {
            address: plugin.to_vec(),
            key: FEE_CONFIG_SLOT.to_vec(),
            new_value: fee_word.to_vec(),
            ordinal: 2,
            ..Default::default()
        }
    }

    /// The calls of a plugin factory creating `plugin` as a proxy of [`BEACON`], or as a plain
    /// contract, and writing its fee configuration.
    fn creation_calls(plugin: [u8; 20], beacon_proxy: bool, fee_word: [u8; 32]) -> Vec<eth::Call> {
        if !beacon_proxy {
            let mut create = call(CallType::Create, plugin, false);
            create.storage_changes = vec![fee_write(plugin, fee_word)];
            return vec![create];
        }
        let mut create = beacon_proxy_constructor(&plugin, &BEACON, 1);
        create.storage_changes = vec![fee_write(plugin, fee_word)];
        vec![create, implementation_read(&plugin, &BEACON, &IMPLEMENTATION)]
    }

    /// A transaction in which `plugin`, named earlier, writes its fee configuration.
    fn reconfigures(plugin: [u8; 20], fee_word: [u8; 32]) -> Tx {
        let mut set_fee = call(CallType::Call, plugin, false);
        set_fee.storage_changes = vec![fee_write(plugin, fee_word)];
        Tx { calls: vec![set_fee], names: Vec::new() }
    }

    /// A transaction in which `plugin`, named earlier, is bound to [`OTHER_BEACON`]. With
    /// `implementation`, the trace shows the plugin reading it from that beacon.
    fn rebinds(plugin: [u8; 20], implementation: Option<[u8; 20]>) -> Tx {
        let mut rebind = call(CallType::Call, plugin, false);
        rebind.logs = vec![address_log(&plugin, BEACON_UPGRADED_TOPIC, &OTHER_BEACON, 1)];
        let mut calls = vec![rebind];
        if let Some(implementation) = implementation {
            calls.push(implementation_read(&plugin, &OTHER_BEACON, &implementation));
        }
        Tx { calls, names: Vec::new() }
    }

    /// A transaction in which `beacon` is upgraded to `implementation`.
    fn upgrades(beacon: [u8; 20], implementation: [u8; 20]) -> Tx {
        let mut upgrade = call(CallType::Call, beacon, false);
        upgrade.logs = vec![address_log(&beacon, UPGRADED_TOPIC, &implementation, 1)];
        Tx { calls: vec![upgrade], names: Vec::new() }
    }

    /// One transaction: its calls, and each plugin [`POOL`] names in it with the ordinal of the
    /// `Plugin` event. Ordinals are counted from the transaction's start.
    struct Tx {
        calls: Vec<eth::Call>,
        names: Vec<([u8; 20], u64)>,
    }

    /// Ordinal of the `Plugin` event of [`names`] and [`creates_and_names`]: after their calls.
    const NAMING_ORDINAL: u64 = 10;

    impl Tx {
        /// Moves every call, log, write and name `by` ordinals later.
        fn shift(&mut self, by: u64) {
            for call in &mut self.calls {
                call.begin_ordinal += by;
                call.end_ordinal += by;
                for log in &mut call.logs {
                    log.ordinal += by;
                }
                for change in &mut call.storage_changes {
                    change.ordinal += by;
                }
            }
            for (_, ordinal) in &mut self.names {
                *ordinal += by;
            }
        }

        fn last_ordinal(&self) -> u64 {
            let calls = self.calls.iter().flat_map(|call| {
                let logs = call.logs.iter().map(|log| log.ordinal);
                let writes = call
                    .storage_changes
                    .iter()
                    .map(|change| change.ordinal);
                [call.end_ordinal]
                    .into_iter()
                    .chain(logs)
                    .chain(writes)
            });
            let names = self
                .names
                .iter()
                .map(|(_, ordinal)| *ordinal);
            calls.chain(names).max().unwrap_or(0)
        }

        /// One transaction that does what `self` does, then what `later` does: every call, log,
        /// write and name of `later` comes after all of `self`'s.
        fn then(mut self, mut later: Tx) -> Tx {
            later.shift(self.last_ordinal() + 1);
            self.calls.extend(later.calls);
            self.names.extend(later.names);
            self
        }
    }

    fn names(plugin: [u8; 20]) -> Tx {
        Tx { calls: Vec::new(), names: vec![(plugin, NAMING_ORDINAL)] }
    }

    /// A transaction in which a plugin factory creates `plugin` and nothing names it.
    fn creates(plugin: [u8; 20], beacon_proxy: bool, fee_word: [u8; 32]) -> Tx {
        Tx { calls: creation_calls(plugin, beacon_proxy, fee_word), names: Vec::new() }
    }

    fn creates_and_names(plugin: [u8; 20], beacon_proxy: bool, fee_word: [u8; 32]) -> Tx {
        Tx {
            calls: creation_calls(plugin, beacon_proxy, fee_word),
            names: vec![(plugin, NAMING_ORDINAL)],
        }
    }

    /// The stores, and the attribute rows storage would hold for `pool`, indexed with the
    /// modules `modules` names.
    struct Indexed {
        pool: [u8; 20],
        modules: String,
        pool_plugins: MapStore,
        plugin_beacons: MapStore,
        beacon_pools: ListMapStore,
        rows: HashMap<String, Vec<u8>>,
    }

    impl Default for Indexed {
        /// [`POOL`], indexed with the dynamic fee module only.
        fn default() -> Self {
            Self {
                pool: POOL,
                modules: "dynamic_fee".to_string(),
                pool_plugins: MapStore::default(),
                plugin_beacons: MapStore::default(),
                beacon_pools: ListMapStore::default(),
                rows: HashMap::new(),
            }
        }
    }

    impl Indexed {
        /// Indexes one block as the store and map modules do, and applies the pool's attribute
        /// changes to the rows as storage does: a creation needs the row to be absent, an
        /// update and a deletion need it to be present.
        fn block(&mut self, transactions: Vec<Tx>) -> &mut Self {
            const ORDINALS_PER_TX: u64 = 100;
            let modules = modules_named(&self.modules).expect("the modules are indexed");
            let mut traces = Vec::new();
            let mut pool_events = Vec::new();
            for (index, mut transaction) in transactions.into_iter().enumerate() {
                let index = u32::try_from(index).expect("few transactions");
                let begin = u64::from(index) * ORDINALS_PER_TX;
                assert!(transaction.last_ordinal() < ORDINALS_PER_TX, "a transaction overflows");
                transaction.shift(begin);
                let trace = eth::TransactionTrace {
                    index,
                    hash: vec![u8::try_from(index).expect("few transactions")],
                    status: eth::TransactionTraceStatus::Succeeded.into(),
                    calls: transaction.calls,
                    begin_ordinal: begin,
                    end_ordinal: begin + ORDINALS_PER_TX - 1,
                    ..Default::default()
                };
                for (plugin, ordinal) in &transaction.names {
                    pool_events.push(PoolEvent {
                        log_ordinal: *ordinal,
                        pool_address: self.pool.to_vec(),
                        transaction: Some((&trace).into()),
                        typ: Some(Typ::Plugin(pool_event::Plugin { plugin: plugin.to_vec() })),
                    });
                }
                traces.push(trace);
            }
            let block = eth::Block { transaction_traces: traces, ..Default::default() };
            let events = Events { pool_events };
            self.pool_plugins.block = pool_plugin_writes(&events);
            self.plugin_beacons.block = plugin_beacon_writes(&block, &events, &self.pool_plugins);
            self.beacon_pools.block = beacon_pool_writes(&block, &self.pool_plugins);

            let mut builders = HashMap::new();
            let stores = PluginStores {
                pool_plugins: &self.pool_plugins,
                plugin_beacons: &self.plugin_beacons,
                beacon_pools: &self.beacon_pools,
            };
            add_plugin_changes(&mut builders, &block, &events.pool_events, &modules, &stores);

            for (_, builder) in builders
                .into_iter()
                .sorted_by_key(|(index, _)| *index)
            {
                let attributes = builder
                    .build()
                    .into_iter()
                    .flat_map(|changes| changes.entity_changes)
                    .flat_map(|changes| {
                        assert_eq!(changes.component_id, self.pool.to_hex());
                        changes.attributes
                    });
                for attribute in attributes {
                    let name = attribute.name.clone();
                    match attribute.change() {
                        ChangeType::Creation => {
                            let previous = self
                                .rows
                                .insert(name.clone(), attribute.value);
                            assert!(previous.is_none(), "{name} is created but exists");
                        }
                        ChangeType::Update => {
                            let previous = self
                                .rows
                                .insert(name.clone(), attribute.value);
                            assert!(previous.is_some(), "{name} is updated but missing");
                        }
                        ChangeType::Deletion => {
                            let previous = self.rows.remove(&name);
                            assert!(previous.is_some(), "{name} is deleted but missing");
                        }
                        ChangeType::Unspecified => panic!("{name} has no change type"),
                    }
                }
            }
            self.pool_plugins.commit();
            self.plugin_beacons.commit();
            self.beacon_pools.commit();
            self
        }

        fn row_names(&self) -> Vec<&str> {
            self.rows
                .keys()
                .map(String::as_str)
                .sorted()
                .collect()
        }

        fn base_fee(&self) -> &[u8] {
            &self.rows["dynamic_fee/base_fee"]
        }
    }

    const FOLLOWED_PROXY: [&str; 4] =
        ["dynamic_fee/alpha1", "dynamic_fee/alpha2", "dynamic_fee/base_fee", "plugin_impl"];
    const FOLLOWED_PLAIN: [&str; 3] =
        ["dynamic_fee/alpha1", "dynamic_fee/alpha2", "dynamic_fee/base_fee"];

    #[test]
    fn pool_named_a_plugin_created_in_the_transaction_carries_its_attributes() {
        let mut indexed = Indexed::default();

        indexed.block(vec![creates_and_names(PLUGIN_X, true, BASE_FEE_500)]);

        assert_eq!(indexed.row_names(), FOLLOWED_PROXY);
        assert_eq!(indexed.base_fee(), [0x01, 0xf4]);
        assert_eq!(indexed.rows["plugin_impl"], IMPLEMENTATION);
    }

    /// Nami's batched switch: the factory creates the new plugin and the pool names it in one
    /// transaction, on a pool created in an earlier block.
    #[test]
    fn batched_switch_on_a_live_pool_carries_only_the_new_plugin() {
        let mut indexed = Indexed::default();

        indexed
            .block(vec![creates_and_names(PLUGIN_X, true, BASE_FEE_500)])
            .block(vec![creates_and_names(PLUGIN_Y, true, BASE_FEE_800)]);

        assert_eq!(indexed.row_names(), FOLLOWED_PROXY);
        assert_eq!(indexed.base_fee(), [0x03, 0x20]);
    }

    #[test]
    fn switch_to_a_plugin_without_a_beacon_deletes_only_the_implementation() {
        let mut indexed = Indexed::default();

        indexed
            .block(vec![creates_and_names(PLUGIN_X, true, BASE_FEE_500)])
            .block(vec![creates_and_names(PLUGIN_Y, false, BASE_FEE_800)]);
        assert_eq!(indexed.row_names(), FOLLOWED_PLAIN);

        // The old plugin had no `plugin_impl`, so none is deleted on the way back to a proxy.
        indexed.block(vec![creates_and_names(PLUGIN_X, true, BASE_FEE_500)]);
        assert_eq!(indexed.row_names(), FOLLOWED_PROXY);
    }

    #[test]
    fn naming_no_plugin_deletes_what_the_pool_carries() {
        let mut indexed = Indexed::default();

        indexed
            .block(vec![creates_and_names(PLUGIN_X, true, BASE_FEE_500)])
            .block(vec![names(NO_PLUGIN)]);

        assert!(indexed.rows.is_empty(), "{:?}", indexed.row_names());
    }

    #[test]
    fn naming_no_plugin_on_a_pool_without_one_emits_nothing() {
        let mut indexed = Indexed::default();

        indexed.block(vec![names(NO_PLUGIN)]);

        assert!(indexed.rows.is_empty());
    }

    #[test]
    fn naming_the_current_plugin_again_changes_nothing() {
        let mut indexed = Indexed::default();

        indexed
            .block(vec![creates_and_names(PLUGIN_X, true, BASE_FEE_500)])
            .block(vec![names(PLUGIN_X)]);
        assert_eq!(indexed.row_names(), FOLLOWED_PROXY);

        // The pool still follows the plugin: a later switch deletes its attributes.
        indexed.block(vec![names(NO_PLUGIN)]);
        assert!(indexed.rows.is_empty(), "{:?}", indexed.row_names());
    }

    #[test]
    fn pool_named_a_plugin_created_earlier_carries_nothing() {
        let mut indexed = Indexed::default();

        indexed.block(vec![names(PLUGIN_X)]);
        assert!(indexed.rows.is_empty(), "{:?}", indexed.row_names());

        indexed.block(vec![names(PLUGIN_Y)]);
        assert!(indexed.rows.is_empty(), "{:?}", indexed.row_names());
    }

    #[test]
    fn unfollowed_pool_follows_a_plugin_created_in_the_naming_transaction() {
        let mut indexed = Indexed::default();

        indexed
            .block(vec![names(PLUGIN_X)])
            .block(vec![creates_and_names(PLUGIN_Y, true, BASE_FEE_800)]);

        assert_eq!(indexed.row_names(), FOLLOWED_PROXY);
    }

    #[test]
    fn unfollowed_pool_that_names_no_plugin_carries_nothing() {
        let mut indexed = Indexed::default();

        indexed
            .block(vec![names(PLUGIN_X)])
            .block(vec![names(NO_PLUGIN)]);

        assert!(indexed.rows.is_empty(), "{:?}", indexed.row_names());
    }

    #[test]
    fn switch_away_and_back_in_one_block_stops_following() {
        // The pool stops following X when it names Y, and X is not created when it is named
        // again, so what it wrote in between is not known.
        let mut in_two_transactions = Indexed::default();
        in_two_transactions
            .block(vec![creates_and_names(PLUGIN_X, true, BASE_FEE_500)])
            .block(vec![names(PLUGIN_Y), names(PLUGIN_X)]);
        assert!(in_two_transactions.rows.is_empty(), "{:?}", in_two_transactions.row_names());

        let mut in_one_transaction = Indexed::default();
        in_one_transaction
            .block(vec![creates_and_names(PLUGIN_X, true, BASE_FEE_500)])
            .block(vec![names(PLUGIN_Y).then(names(PLUGIN_X))]);
        assert!(in_one_transaction.rows.is_empty(), "{:?}", in_one_transaction.row_names());
    }

    #[test]
    fn two_switches_in_one_block_are_each_compared_with_the_plugin_before_them() {
        let mut indexed = Indexed::default();

        indexed
            .block(vec![creates_and_names(PLUGIN_X, true, BASE_FEE_500)])
            .block(vec![
                creates_and_names(PLUGIN_Y, false, BASE_FEE_800),
                names(NO_PLUGIN),
                creates_and_names(PLUGIN_X, true, BASE_FEE_500),
            ]);

        assert_eq!(indexed.row_names(), FOLLOWED_PROXY);
        assert_eq!(indexed.base_fee(), [0x01, 0xf4]);
    }

    #[test]
    fn plugin_created_and_replaced_in_one_transaction_leaves_only_the_last() {
        let mut indexed = Indexed::default();

        indexed.block(vec![creates(PLUGIN_X, true, BASE_FEE_500)
            .then(creates(PLUGIN_Y, false, BASE_FEE_800))
            .then(names(PLUGIN_X))
            .then(names(PLUGIN_Y))]);

        assert_eq!(indexed.row_names(), FOLLOWED_PLAIN);
        assert_eq!(indexed.base_fee(), [0x03, 0x20]);
    }

    #[test]
    fn followed_plugin_that_writes_its_configuration_updates_the_pool() {
        let mut indexed = Indexed::default();

        indexed
            .block(vec![creates_and_names(PLUGIN_X, true, BASE_FEE_500)])
            .block(vec![reconfigures(PLUGIN_X, BASE_FEE_800)]);

        assert_eq!(indexed.row_names(), FOLLOWED_PROXY);
        assert_eq!(indexed.base_fee(), [0x03, 0x20]);
    }

    #[test]
    fn plugin_that_is_not_followed_writes_nothing_to_the_pool() {
        let mut indexed = Indexed::default();

        // Named but created earlier, so the pool carries none of its fields.
        indexed
            .block(vec![names(PLUGIN_X)])
            .block(vec![
                reconfigures(PLUGIN_X, BASE_FEE_800),
                rebinds(PLUGIN_X, Some(NEW_IMPLEMENTATION)),
            ]);
        assert!(indexed.rows.is_empty(), "{:?}", indexed.row_names());

        // A plugin the pool no longer names.
        indexed
            .block(vec![creates_and_names(PLUGIN_Y, true, BASE_FEE_500)])
            .block(vec![reconfigures(PLUGIN_X, BASE_FEE_800)]);
        assert_eq!(indexed.base_fee(), [0x01, 0xf4]);
    }

    #[test]
    fn beacon_upgrade_updates_the_implementation_of_the_pool_bound_to_it() {
        let mut indexed = Indexed::default();

        indexed
            .block(vec![creates_and_names(PLUGIN_X, true, BASE_FEE_500)])
            .block(vec![upgrades(BEACON, NEW_IMPLEMENTATION)]);
        assert_eq!(indexed.row_names(), FOLLOWED_PROXY);
        assert_eq!(indexed.rows["plugin_impl"], NEW_IMPLEMENTATION);

        // The upgrade of a tracked beacon reads every shard of its pool list.
        let reads = indexed.beacon_pools.reads.get();
        assert_eq!(reads, 256);

        // A beacon no plugin was bound to changes nothing, and costs no read of the pool lists.
        indexed.block(vec![upgrades(OTHER_BEACON, IMPLEMENTATION)]);
        assert_eq!(indexed.rows["plugin_impl"], NEW_IMPLEMENTATION);
        assert_eq!(indexed.beacon_pools.reads.get(), reads);
    }

    #[test]
    fn upgrade_then_rebind_in_one_transaction_leaves_the_implementation_of_the_last_beacon() {
        let mut indexed = Indexed::default();

        indexed
            .block(vec![creates_and_names(PLUGIN_X, true, BASE_FEE_500)])
            .block(vec![
                upgrades(BEACON, [0x67; 20]).then(rebinds(PLUGIN_X, Some(NEW_IMPLEMENTATION)))
            ]);

        assert_eq!(indexed.rows["plugin_impl"], NEW_IMPLEMENTATION);
    }

    #[test]
    fn plugin_bound_to_another_beacon_takes_that_beacons_implementation() {
        let mut indexed = Indexed::default();

        indexed
            .block(vec![creates_and_names(PLUGIN_X, true, BASE_FEE_500)])
            .block(vec![rebinds(PLUGIN_X, Some(NEW_IMPLEMENTATION))]);
        assert_eq!(indexed.row_names(), FOLLOWED_PROXY);
        assert_eq!(indexed.rows["plugin_impl"], NEW_IMPLEMENTATION);

        // The beacon it left no longer reaches the pool; the one it moved to does.
        indexed.block(vec![upgrades(BEACON, [0x67; 20])]);
        assert_eq!(indexed.rows["plugin_impl"], NEW_IMPLEMENTATION);
        indexed.block(vec![upgrades(OTHER_BEACON, [0x68; 20])]);
        assert_eq!(indexed.rows["plugin_impl"], [0x68; 20]);
    }

    #[test]
    fn rebind_whose_implementation_is_not_in_the_trace_deletes_it() {
        let mut indexed = Indexed::default();

        indexed
            .block(vec![creates_and_names(PLUGIN_X, true, BASE_FEE_500)])
            .block(vec![rebinds(PLUGIN_X, None)]);
        assert_eq!(indexed.row_names(), FOLLOWED_PLAIN);

        // Nothing brings it back or deletes it twice: not an upgrade of the new beacon, not a
        // second rebind without the read.
        indexed
            .block(vec![upgrades(OTHER_BEACON, NEW_IMPLEMENTATION)])
            .block(vec![rebinds(PLUGIN_X, None)]);
        assert_eq!(indexed.row_names(), FOLLOWED_PLAIN);

        // A switch away deletes only what is left, and a new plugin has its own.
        indexed.block(vec![creates_and_names(PLUGIN_Y, true, BASE_FEE_800)]);
        assert_eq!(indexed.row_names(), FOLLOWED_PROXY);
        assert_eq!(indexed.rows["plugin_impl"], IMPLEMENTATION);
    }

    #[test]
    fn rebind_without_the_read_in_the_block_that_named_the_plugin_leaves_no_implementation() {
        let mut indexed = Indexed::default();

        // The store keeps the rebind's missing implementation over the naming's, which it wrote
        // earlier in the block, so the upgrade has no row to update.
        indexed
            .block(vec![creates_and_names(PLUGIN_X, true, BASE_FEE_500), rebinds(PLUGIN_X, None)]);
        assert_eq!(indexed.row_names(), FOLLOWED_PLAIN);
        indexed.block(vec![upgrades(OTHER_BEACON, NEW_IMPLEMENTATION)]);
        assert_eq!(indexed.row_names(), FOLLOWED_PLAIN);
    }

    #[test]
    fn rebind_that_shows_the_implementation_again_creates_it() {
        let mut indexed = Indexed::default();

        indexed
            .block(vec![creates_and_names(PLUGIN_X, true, BASE_FEE_500)])
            .block(vec![rebinds(PLUGIN_X, None)])
            .block(vec![rebinds(PLUGIN_X, Some(NEW_IMPLEMENTATION))]);

        assert_eq!(indexed.row_names(), FOLLOWED_PROXY);
        assert_eq!(indexed.rows["plugin_impl"], NEW_IMPLEMENTATION);
    }

    #[test]
    fn reconfiguration_before_a_switch_in_the_same_transaction_is_not_emitted() {
        let mut indexed = Indexed::default();

        indexed
            .block(vec![creates_and_names(PLUGIN_X, true, BASE_FEE_500)])
            .block(vec![reconfigures(PLUGIN_X, BASE_FEE_800).then(creates_and_names(
                PLUGIN_Y,
                false,
                BASE_FEE_500,
            ))]);

        assert_eq!(indexed.row_names(), FOLLOWED_PLAIN);
        assert_eq!(indexed.base_fee(), [0x01, 0xf4]);
    }

    #[test]
    fn upgrade_before_a_switch_in_the_same_transaction_is_not_emitted() {
        let mut indexed = Indexed::default();

        indexed
            .block(vec![creates_and_names(PLUGIN_X, true, BASE_FEE_500)])
            .block(vec![upgrades(BEACON, NEW_IMPLEMENTATION).then(creates_and_names(
                PLUGIN_Y,
                false,
                BASE_FEE_500,
            ))]);

        assert_eq!(indexed.row_names(), FOLLOWED_PLAIN);
    }

    #[test]
    fn upgrade_after_a_naming_in_its_transaction_keeps_what_the_naming_created() {
        let mut fresh = Indexed::default();
        fresh.block(vec![creates_and_names(PLUGIN_X, true, BASE_FEE_500)
            .then(upgrades(BEACON, NEW_IMPLEMENTATION))]);
        assert_eq!(fresh.row_names(), FOLLOWED_PROXY);
        assert_eq!(fresh.rows["plugin_impl"], NEW_IMPLEMENTATION);

        // On a pool that had a `plugin_impl`, the naming updates it.
        let mut live = Indexed::default();
        live.block(vec![creates_and_names(PLUGIN_X, true, BASE_FEE_500)])
            .block(vec![
                creates_and_names(PLUGIN_Y, true, BASE_FEE_800).then(upgrades(BEACON, [0x67; 20]))
            ]);
        assert_eq!(live.row_names(), FOLLOWED_PROXY);
        assert_eq!(live.rows["plugin_impl"], [0x67; 20]);
    }

    #[test]
    fn upgrade_between_a_plugins_creation_and_its_naming_reaches_the_pool() {
        let mut indexed = Indexed::default();

        indexed.block(vec![creates(PLUGIN_X, true, BASE_FEE_500)
            .then(upgrades(BEACON, NEW_IMPLEMENTATION))
            .then(names(PLUGIN_X))]);

        assert_eq!(indexed.row_names(), FOLLOWED_PROXY);
        assert_eq!(indexed.rows["plugin_impl"], NEW_IMPLEMENTATION);
    }

    /// The naming emits what the plugin writes later in its transaction, as creations.
    #[test]
    fn configuration_after_a_naming_in_its_transaction_keeps_what_the_naming_created() {
        let mut creation = creates(PLUGIN_X, true, BASE_FEE_500);
        for call in &mut creation.calls {
            call.storage_changes.clear();
        }
        let mut indexed = Indexed::default();

        indexed.block(vec![creation
            .then(names(PLUGIN_X))
            .then(reconfigures(PLUGIN_X, BASE_FEE_800))]);

        assert_eq!(indexed.row_names(), FOLLOWED_PROXY);
        assert_eq!(indexed.base_fee(), [0x03, 0x20]);
    }

    #[test]
    fn upgrade_after_a_switch_reaches_the_new_plugin_bound_to_the_same_beacon() {
        let mut indexed = Indexed::default();

        indexed
            .block(vec![creates_and_names(PLUGIN_X, true, BASE_FEE_500)])
            .block(vec![
                creates_and_names(PLUGIN_Y, true, BASE_FEE_800),
                reconfigures(PLUGIN_X, BASE_FEE_500),
                upgrades(BEACON, NEW_IMPLEMENTATION),
            ]);

        assert_eq!(indexed.row_names(), FOLLOWED_PROXY);
        assert_eq!(indexed.base_fee(), [0x03, 0x20]);
        assert_eq!(indexed.rows["plugin_impl"], NEW_IMPLEMENTATION);
    }

    /// A pool event in transaction `index`.
    /// A pool on chain: the plugin it names, the beacon that plugin is bound to and the
    /// implementation the beacon pointed at before a recorded transaction.
    struct LivePool {
        pool: [u8; 20],
        plugin: [u8; 20],
        beacon: [u8; 20],
        implementation: [u8; 20],
    }

    /// Ethereum WETH/USDC pool, and the implementation its beacon pointed at from its creation to
    /// block 26297415.
    const ETHEREUM_WETH_USDC: LivePool = LivePool {
        pool: hex!("152cfc187a0c0695eb946c3a2f0a8c6604f0026d"),
        plugin: hex!("0927c89cbc9c029d376579b8484045514459cb60"),
        beacon: hex!("44ce18e6e618a35f05ddd384571fc32b3fa0b879"),
        implementation: hex!("6580d2f0bab746ae2e655f92e2207f7eb0a13788"),
    };
    /// Base USDC/ANTc pool, before the upgrade of 2026-11-28.
    const BASE_USDC_ANTC: LivePool = LivePool {
        pool: hex!("46a365ffdbd4247d12f77b0b6b8f354131f91055"),
        plugin: hex!("7925cb290ec8e1a1f1274d611c76c12b339dbcc1"),
        beacon: hex!("82e097c1cef63090c84c134563150705a8b84a74"),
        implementation: hex!("d1dfa0aede1dd17153457d8d8c7c042b8e37a642"),
    };
    /// Base WETH/NAMI pool and its AntiSniper plugin, before the upgrade of 2026-11-28.
    const BASE_WETH_NAMI: LivePool = LivePool {
        pool: hex!("22c96e2873ac34462addf0160e1b69d3373c64ae"),
        plugin: hex!("64fc0e1b9872bcb1786064c18aeef94a97f90b88"),
        beacon: hex!("abb28b3e327c64956ba71511813ce2bcba5c359e"),
        implementation: hex!("9c5d328a1bddb841e889d1976670f3c0c153d037"),
    };
    /// Robinhood pool of plugin `0xb0918bdd…bb8a`, before the upgrade of 2026-11-28.
    const ROBINHOOD_POOL: LivePool = LivePool {
        pool: hex!("d8b0966a7d4b62c96f841a5cf4db2130dba4d16a"),
        plugin: hex!("b0918bddea10fcc127bbe816725b2be536cebb8a"),
        beacon: hex!("33e837fae7ff82bd55f2da114f4f5a9f7471b9e3"),
        implementation: hex!("1a2898f77957b9c5b7bafd29a2dafba4404b6874"),
    };

    impl Indexed {
        /// `live.pool` indexed with the modules of `manifest`, following `live.plugin` as a pool
        /// that named it in an earlier block does. The plugin's configuration is zero, as it is
        /// before the recorded transactions write it.
        fn following(live: &LivePool, manifest: &str) -> Self {
            let mut indexed = Indexed {
                pool: live.pool,
                modules: manifest_params("recorded", manifest).modules,
                ..Default::default()
            };
            let calls = vec![
                beacon_proxy_constructor(&live.plugin, &live.beacon, 1),
                implementation_read(&live.plugin, &live.beacon, &live.implementation),
            ];
            indexed.block(vec![Tx { calls, names: vec![(live.plugin, NAMING_ORDINAL)] }]);
            indexed
        }
    }

    fn fixture_bytes(hex: &str) -> Vec<u8> {
        hex::decode(hex.trim_start_matches("0x")).expect("a fixture value is hex")
    }

    /// The call of `calls` to `address`, added when there is none.
    fn call_of<'a>(calls: &'a mut Vec<eth::Call>, address: &str) -> &'a mut eth::Call {
        let address = fixture_bytes(address);
        let index = match calls
            .iter()
            .position(|call| call.address == address)
        {
            Some(index) => index,
            None => {
                calls.push(eth::Call {
                    call_type: CallType::Call.into(),
                    address,
                    ..Default::default()
                });
                calls.len() - 1
            }
        };
        &mut calls[index]
    }

    /// A transaction recorded by `fixtures/record_transaction.py`, as one call per address that
    /// holds the address's logs and writes, numbered in the order the file lists them.
    fn recorded(fixture: &str) -> Tx {
        let mut calls = Vec::new();
        for (ordinal, line) in (1u64..).zip(fixture.lines()) {
            match line.split(' ').collect::<Vec<_>>()[..] {
                ["tx", ..] => {}
                ["log", _, address, topics, data] => {
                    let log = eth::Log {
                        address: fixture_bytes(address),
                        topics: topics
                            .split(',')
                            .map(fixture_bytes)
                            .collect(),
                        data: fixture_bytes(data),
                        ordinal,
                        ..Default::default()
                    };
                    call_of(&mut calls, address)
                        .logs
                        .push(log);
                }
                ["write", address, slot, old, new] => {
                    let change = eth::StorageChange {
                        address: fixture_bytes(address),
                        key: fixture_bytes(slot),
                        old_value: fixture_bytes(old),
                        new_value: fixture_bytes(new),
                        ordinal,
                    };
                    call_of(&mut calls, address)
                        .storage_changes
                        .push(change);
                }
                _ => panic!("unrecognised fixture line: {line}"),
            }
        }
        Tx { calls, names: Vec::new() }
    }

    /// The beacon upgrades on chain reach the pools bound to the upgraded beacon and change
    /// nothing else they carry, while the other proxies upgraded in the same transaction are
    /// ignored: two of Ethereum's, Base's other Nami beacon and one of Robinhood's.
    #[rstest]
    #[case::ethereum_26297415(
        include_str!("fixtures/ethereum_26297415.txt"),
        ETHEREUM_MANIFEST,
        ETHEREUM_WETH_USDC,
        hex!("7360c8207add8b8dd0332831a19c20bba6e3cabd")
    )]
    #[case::ethereum_26514189(
        include_str!("fixtures/ethereum_26514189.txt"),
        ETHEREUM_MANIFEST,
        LivePool {
            implementation: hex!("7360c8207add8b8dd0332831a19c20bba6e3cabd"),
            ..ETHEREUM_WETH_USDC
        },
        hex!("5312f83b99f0055a9df784cab0d9a31d7f919d9e")
    )]
    #[case::base_63419965(
        include_str!("fixtures/base_63419965.txt"),
        BASE_MANIFEST,
        BASE_USDC_ANTC,
        hex!("1dec404fd7431b2a05b9c57600e44f2969a8cf2e")
    )]
    #[case::base_63419965_anti_sniper(
        include_str!("fixtures/base_63419965.txt"),
        BASE_MANIFEST,
        BASE_WETH_NAMI,
        hex!("5438f824dafcd2436020c880a9e0222617e29f80")
    )]
    #[case::robinhood_125065250(
        include_str!("fixtures/robinhood_125065250.txt"),
        ROBINHOOD_MANIFEST,
        ROBINHOOD_POOL,
        hex!("62930c50b0bb7f9942f6f448083340cfa265964c")
    )]
    fn recorded_beacon_upgrade_reaches_the_pools_bound_to_it(
        #[case] fixture: &str,
        #[case] manifest: &str,
        #[case] live: LivePool,
        #[case] upgraded_to: [u8; 20],
    ) {
        let mut indexed = Indexed::following(&live, manifest);
        let mut before = indexed.rows.clone();
        assert_eq!(before["plugin_impl"], live.implementation);

        indexed.block(vec![recorded(fixture)]);

        let mut after = indexed.rows.clone();
        assert_eq!(after.remove("plugin_impl"), Some(upgraded_to.to_vec()));
        before.remove("plugin_impl");
        assert_eq!(after, before);
    }

    /// Block 60044639 on Base: the plugin of the USDC/ANTc pool is given the NYSE fee source, a
    /// fee for each of its segments, a floor, a cap and a decay window, in one transaction.
    #[test]
    fn recorded_fee_source_reaches_the_pool() {
        let mut indexed = Indexed::following(&BASE_USDC_ANTC, BASE_MANIFEST);

        indexed.block(vec![recorded(include_str!("fixtures/base_60044639.txt"))]);

        let fee_override: Vec<(&str, &[u8])> = indexed
            .rows
            .iter()
            .filter(|(name, _)| name.starts_with("fee_override/"))
            .map(|(name, value)| (name.as_str(), value.as_slice()))
            .sorted()
            .collect();
        assert_eq!(
            fee_override,
            [
                ("fee_override/cap", hex!("c350").as_slice()),
                ("fee_override/decay_window", &hex!("00003840")),
                ("fee_override/expires_at", &hex!("0000000000")),
                ("fee_override/fee_one_for_zero", &hex!("0000")),
                ("fee_override/fee_zero_for_one", &hex!("0000")),
                ("fee_override/floor", &hex!("044c")),
                ("fee_override/max_discount_bps", &hex!("0000")),
                ("fee_override/premium_one_for_zero", &hex!("0000")),
                ("fee_override/premium_zero_for_one", &hex!("0000")),
                (
                    "fee_override/segment_fees",
                    &hex!("00000000000000000000000000000000177007080a28177012c00708044c0708")
                ),
                ("fee_override/source", &hex!("146669e5670c08730599ed8182ac979c5d04e5d2")),
                ("fee_override/source_enabled", &hex!("01")),
            ]
        );
        assert_eq!(indexed.rows["plugin_impl"], BASE_USDC_ANTC.implementation);
    }

    fn pool_event(index: u32, pool: [u8; 20], ordinal: u64, typ: Typ) -> PoolEvent {
        PoolEvent {
            log_ordinal: ordinal,
            pool_address: pool.to_vec(),
            transaction: Some(Transaction { index: index.into(), ..Default::default() }),
            typ: Some(typ),
        }
    }

    #[test]
    fn first_values_of_a_pool_created_in_the_transaction_are_creations() {
        const LIVE_POOL: [u8; 20] = [0x12; 20];
        let tx = Transaction::default();
        let mut builder = TransactionChangesBuilder::new(&tx);
        builder.add_protocol_component(&ProtocolComponent::new(&POOL.to_hex()));
        builder.add_entity_change(&EntityChanges {
            component_id: POOL.to_hex(),
            attributes: vec![Attribute {
                name: "plugin".to_string(),
                value: NO_PLUGIN.to_vec(),
                change: ChangeType::Creation.into(),
            }],
        });
        let mut transaction_changes = HashMap::from([(0, builder)]);
        let named =
            |pool| pool_event(0, pool, 1, Typ::Plugin(Plugin { plugin: PLUGIN_X.to_vec() }));

        add_pool_event_changes(
            &mut transaction_changes,
            vec![named(POOL), named(LIVE_POOL)],
            false,
            &MapStore::default(),
        );

        let changes = transaction_changes
            .remove(&0)
            .and_then(TransactionChangesBuilder::build)
            .map(created_pools_create_their_attributes)
            .expect("the transaction changes both pools");
        let plugins: Vec<(String, Vec<u8>, ChangeType)> = changes
            .entity_changes
            .iter()
            .flat_map(|entity| {
                entity
                    .attributes
                    .iter()
                    .map(|attribute| {
                        (entity.component_id.clone(), attribute.value.clone(), attribute.change())
                    })
            })
            .sorted()
            .collect();
        assert_eq!(
            plugins,
            [
                (POOL.to_hex(), PLUGIN_X.to_vec(), ChangeType::Creation),
                (LIVE_POOL.to_hex(), PLUGIN_X.to_vec(), ChangeType::Update),
            ]
        );
    }

    #[test]
    fn pool_events_set_their_attributes_as_updates() {
        let cases = vec![
            (
                Typ::Initialize(pool_event::Initialize { sqrt_price: vec![1, 2], tick: -5 }),
                vec![("sqrt_price_x96", vec![1, 2]), ("tick", vec![0xfb])],
            ),
            (
                Typ::Swap(pool_event::Swap { sqrt_price: vec![3], liquidity: vec![4], tick: 7 }),
                vec![("sqrt_price_x96", vec![3]), ("tick", vec![7])],
            ),
            (Typ::Fee(pool_event::Fee { fee: 500 }), vec![("fee", vec![0x01, 0xf4])]),
            (Typ::Plugin(Plugin { plugin: vec![0xaa; 20] }), vec![("plugin", vec![0xaa; 20])]),
            (
                Typ::PluginConfig(pool_event::PluginConfig { plugin_config: 195 }),
                vec![("plugin_config", vec![195])],
            ),
            (
                Typ::Mint(pool_event::Mint { tick_lower: -60, tick_upper: 60, amount: vec![1] }),
                vec![],
            ),
            (
                Typ::Burn(pool_event::Burn { tick_lower: -60, tick_upper: 60, amount: vec![1] }),
                vec![],
            ),
        ];

        for (typ, expected) in cases {
            let event = format!("{typ:?}");
            let attributes = event_attributes(typ);

            let decoded: Vec<(&str, Vec<u8>)> = attributes
                .iter()
                .map(|attribute| {
                    assert_eq!(attribute.change(), ChangeType::Update, "{event}");
                    (attribute.name.as_str(), attribute.value.clone())
                })
                .collect();
            assert_eq!(decoded, expected, "{event}");
        }
    }

    #[test]
    fn with_dci_a_pool_enabling_before_swap_registers_its_plugin_once() {
        const OTHER_POOL: [u8; 20] = [0x12; 20];
        let mut pool_plugins = MapStore::default();
        pool_plugins
            .committed
            .insert(pool_key(&POOL), hex::encode(PLUGIN_X));
        pool_plugins
            .committed
            .insert(pool_key(&OTHER_POOL), hex::encode(PLUGIN_Y));
        let config = |index: u32, pool, ordinal, flags| {
            pool_event(
                index,
                pool,
                ordinal,
                Typ::PluginConfig(pool_event::PluginConfig { plugin_config: flags }),
            )
        };
        let entrypoints = |dci: bool| {
            let mut transaction_changes = HashMap::new();
            // `BEFORE_SWAP` is the lowest flag: 195 and 1 set it, 194 does not.
            let events = vec![
                config(0, POOL, 1, 195),
                config(0, OTHER_POOL, 2, 194),
                config(1, POOL, 101, 1),
            ];
            add_pool_event_changes(&mut transaction_changes, events, dci, &pool_plugins);
            transaction_changes
                .into_values()
                .filter_map(TransactionChangesBuilder::build)
                .flat_map(|changes| {
                    changes
                        .entrypoints
                        .into_iter()
                        .zip(changes.entrypoint_params)
                })
                .collect::<Vec<_>>()
        };

        assert!(entrypoints(false).is_empty());
        let registered = entrypoints(true);
        let [(entrypoint, params)] = registered.as_slice() else {
            panic!("one entrypoint should be registered: {registered:?}");
        };
        assert_eq!(entrypoint.target, PLUGIN_X);
        assert_eq!(
            entrypoint.signature,
            "beforeSwap(address,address,bool,int256,uint160,bool,bytes)"
        );
        assert_eq!(params.component_id.as_deref(), Some(POOL.to_hex().as_str()));
        let Some(TraceData::Rpc(trace)) = &params.trace_data else {
            panic!("the entrypoint should be traced over RPC: {params:?}");
        };
        assert_eq!(trace.caller.as_deref(), Some(POOL.as_slice()));
        assert_eq!(trace.calldata[..4], hex!("029c1cb7"));
    }
}
