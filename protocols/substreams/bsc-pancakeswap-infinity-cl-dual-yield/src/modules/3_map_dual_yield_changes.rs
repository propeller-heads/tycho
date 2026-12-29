use std::collections::BTreeSet;

use base_pancakeswap_infinity_cl::abi::cl_pool_manager::events::ProtocolFeeUpdated;
use num_bigint::BigInt;
use pancakeswap_infinity_substreams::parameters::split_protocol_fee;
use substreams::store::{StoreGet, StoreGetArray, StoreGetRaw};
use substreams_ethereum::{pb::eth::v2 as eth, Event};
use substreams_helper::hex::Hexable;
use tycho_substreams::prelude::*;

use super::dual_yield::{
    pool_key, read_pool, tokens_key, tx_writes, HookDeployment, PoolView, Scope, POOLS_KEY,
};

/// The state changes of every `DualYieldHook` pool a transaction touched, the `ticks`,
/// `liquidity`, price and balances derived from its bucket table, and its pause state.
///
/// For each touched pool it compares the pool as `store_dual_yield_state` holds it at the start
/// and at the end of the transaction, and emits what differs:
///
/// - `ticks/{i}/net-liquidity` as a creation, update or deletion;
/// - `liquidity`, `sqrt_price_x96` and `tick` as updates;
/// - both token balances, as absolute values;
/// - `paused` while the pool's or the hook's inflow pause is set: swaps revert with `InflowPaused`
///   then.
///
/// `protocol_fees/*` follow the pool manager's `ProtocolFeeUpdated`, as in the CL package.
#[substreams::handlers::map]
pub fn map_dual_yield_changes(
    params: String,
    block: eth::Block,
    pools: StoreGetArray<String>,
    state: StoreGetRaw,
) -> Result<BlockEntityChanges, substreams::errors::Error> {
    let deployment = HookDeployment::parse("map_dual_yield_changes", &params)?;
    let changes = block
        .transaction_traces
        .iter()
        .filter(|tx| tx.status == 1)
        .filter_map(|tx| tx_changes(tx, &deployment, &pools, &state))
        .collect();
    Ok(BlockEntityChanges { block: None, changes })
}

fn tx_changes<P: StoreGet<Vec<String>>, S: StoreGet<Vec<u8>>>(
    tx: &eth::TransactionTrace,
    deployment: &HookDeployment,
    pools: &P,
    state: &S,
) -> Option<TransactionEntityChanges> {
    let mut touched = BTreeSet::new();
    for write in tx_writes(tx, deployment, pools) {
        match write.scope {
            Scope::Pool(pool_id) => {
                touched.insert(pool_id);
            }
            Scope::AllPools => touched.extend(
                pools
                    .get_last(POOLS_KEY)
                    .unwrap_or_default(),
            ),
        }
    }
    let fee_changes = protocol_fee_changes(tx, &deployment.pool_manager, pools);
    if touched.is_empty() && fee_changes.is_empty() {
        return None;
    }

    let mut builder = TransactionChangesBuilder::new(&tx.into());
    for pool_id in &touched {
        let before = read_pool(state, tx.begin_ordinal, pool_id);
        let after = read_pool(state, tx.end_ordinal, pool_id);
        add_pool_changes(&mut builder, pool_id, &before, &after, || {
            let key = tokens_key(pool_id);
            state
                .get_at(tx.end_ordinal, &key)
                .unwrap_or_else(|| panic!("no {key} for a pool with buckets"))
        });
    }
    for change in &fee_changes {
        builder.add_entity_change(change);
    }

    let built = builder.build()?;
    Some(TransactionEntityChanges {
        tx: built.tx,
        entity_changes: built.entity_changes,
        component_changes: vec![],
        balance_changes: built.balance_changes,
    })
}

/// What changed in a pool between two views of it. `tokens` is read only when the balances
/// changed, which needs a price, written together with the tokens at `Initialize`.
fn add_pool_changes(
    builder: &mut TransactionChangesBuilder,
    pool_id: &str,
    before: &PoolView,
    after: &PoolView,
    tokens: impl FnOnce() -> Vec<u8>,
) {
    let mut attributes = vec![];

    let (ticks_before, ticks_after) = (before.net_liquidity(), after.net_liquidity());
    for (tick, net) in &ticks_after {
        let change = match ticks_before.get(tick) {
            None => ChangeType::Creation,
            Some(old) if old != net => ChangeType::Update,
            Some(_) => continue,
        };
        attributes.push(attribute(format!("ticks/{tick}/net-liquidity"), net, change));
    }
    for tick in ticks_before
        .keys()
        .filter(|tick| !ticks_after.contains_key(tick))
    {
        attributes.push(attribute(
            format!("ticks/{tick}/net-liquidity"),
            &BigInt::ZERO,
            ChangeType::Deletion,
        ));
    }

    let (liquidity_before, liquidity_after) = (before.liquidity(), after.liquidity());
    if liquidity_before != liquidity_after {
        attributes.push(attribute("liquidity".into(), &liquidity_after, ChangeType::Update));
    }
    if before.sqrt_price != after.sqrt_price {
        attributes.push(attribute("sqrt_price_x96".into(), &after.sqrt_price, ChangeType::Update));
    }
    if before.tick != after.tick {
        attributes.push(attribute("tick".into(), &BigInt::from(after.tick), ChangeType::Update));
    }
    if !attributes.is_empty() {
        builder.add_entity_change(&EntityChanges { component_id: pool_id.to_string(), attributes });
    }

    let (reserves_before, reserves_after) = (before.reserves(), after.reserves());
    if reserves_before != reserves_after {
        let tokens = tokens();
        for (token, balance) in
            [(&tokens[..20], reserves_after.0), (&tokens[20..], reserves_after.1)]
        {
            builder.add_balance_change(&BalanceChange {
                token: token.to_vec(),
                balance: balance.to_signed_bytes_be(),
                component_id: pool_id.as_bytes().to_vec(),
            });
        }
    }

    if before.paused != after.paused {
        builder.change_component_pause_state(pool_id, after.paused);
    }
}

/// `protocol_fees/*` of every `DualYieldHook` pool whose fee the pool manager's owner changed.
/// The CL package does the same for the pools in its own store.
fn protocol_fee_changes<P: StoreGet<Vec<String>>>(
    tx: &eth::TransactionTrace,
    pool_manager: &[u8],
    pools: &P,
) -> Vec<EntityChanges> {
    let mut changes = vec![];
    let Some(receipt) = tx.receipt.as_ref() else { return changes };
    for log in receipt
        .logs
        .iter()
        .filter(|log| log.address == pool_manager)
    {
        let Some(event) = ProtocolFeeUpdated::match_and_decode(log) else { continue };
        let pool_id = event.id.to_vec().to_hex();
        if !pools.has_last(pool_key(&pool_id)) {
            continue;
        }
        let (zero2one, one2zero) = split_protocol_fee(event.protocol_fee.into());
        changes.push(EntityChanges {
            component_id: pool_id,
            attributes: vec![
                attribute("protocol_fees/zero2one".into(), &zero2one.into(), ChangeType::Update),
                attribute("protocol_fees/one2zero".into(), &one2zero.into(), ChangeType::Update),
            ],
        });
    }
    changes
}

fn attribute(name: String, value: &BigInt, change: ChangeType) -> Attribute {
    Attribute { name, value: value.to_signed_bytes_be(), change: change.into() }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::modules::{
        dual_yield::{
            bucket_count_key, bucket_key, inflow_paused_key, price_key, vault_key,
            GLOBAL_INFLOW_PAUSED_KEY, HOOK_PAUSE_SLOT,
        },
        test_support::{
            bucket_word, price, state_store as store, view, FakeStore, DEPLOYMENT, HOOK,
            POOL_MANAGER, TOKEN0, TOKEN1,
        },
    };

    const POOL: &str = "0xaa";

    fn changes(before: &PoolView, after: &PoolView) -> TransactionChanges {
        let tx = eth::TransactionTrace { hash: vec![1; 32], ..Default::default() };
        let mut builder = TransactionChangesBuilder::new(&(&tx).into());
        let tokens = [TOKEN0, TOKEN1].concat();
        add_pool_changes(&mut builder, POOL, before, after, || tokens);
        builder.build().unwrap_or_default()
    }

    /// `(name, change type, value)` of every emitted attribute, sorted by name.
    fn attribute_changes(changes: &TransactionChanges) -> Vec<(String, ChangeType, BigInt)> {
        let mut out: Vec<(String, ChangeType, BigInt)> = changes
            .entity_changes
            .iter()
            .flat_map(|entity| entity.attributes.iter())
            .map(|attribute| {
                (
                    attribute.name.clone(),
                    ChangeType::from_i32(attribute.change).unwrap(),
                    BigInt::from_signed_bytes_be(&attribute.value),
                )
            })
            .collect();
        out.sort_by(|a, b| a.0.cmp(&b.0));
        out
    }

    fn attr(name: &str, change: ChangeType, value: i64) -> (String, ChangeType, BigInt) {
        (name.to_string(), change, BigInt::from(value))
    }

    /// `(token, balance)` of every balance change, all of them for `POOL`, sorted by token.
    fn balances(changes: &TransactionChanges) -> Vec<(Vec<u8>, BigInt)> {
        let mut out: Vec<(Vec<u8>, BigInt)> = changes
            .balance_changes
            .iter()
            .map(|change| {
                assert_eq!(change.component_id, POOL.as_bytes());
                (change.token.clone(), BigInt::from_signed_bytes_be(&change.balance))
            })
            .collect();
        out.sort();
        out
    }

    #[test]
    fn seeding_creates_the_ticks_and_sets_liquidity() {
        let after = view(0, false, &[(-10, 10, 1_000_000)]);
        let changes = changes(&view(0, false, &[]), &after);
        assert_eq!(
            attribute_changes(&changes),
            vec![
                attr("liquidity", ChangeType::Update, 1_000_000),
                attr("ticks/-10/net-liquidity", ChangeType::Creation, 1_000_000),
                attr("ticks/10/net-liquidity", ChangeType::Creation, -1_000_000),
            ]
        );
        let (amount0, amount1) = after.reserves();
        assert_eq!(
            balances(&changes),
            vec![(TOKEN0.to_vec(), amount0), (TOKEN1.to_vec(), amount1)]
        );
    }

    #[test]
    fn reconfiguring_updates_moved_ticks_and_deletes_dropped_ones() {
        let changes = changes(
            &view(0, false, &[(-10, 10, 1_000_000)]),
            &view(0, false, &[(-10, 20, 2_000_000)]),
        );
        assert_eq!(
            attribute_changes(&changes),
            vec![
                attr("liquidity", ChangeType::Update, 2_000_000),
                attr("ticks/-10/net-liquidity", ChangeType::Update, 2_000_000),
                attr("ticks/10/net-liquidity", ChangeType::Deletion, 0),
                attr("ticks/20/net-liquidity", ChangeType::Creation, -2_000_000),
            ]
        );
    }

    #[test]
    fn an_unchanged_pool_emits_nothing() {
        let pool = view(0, false, &[(-10, 10, 1_000_000)]);
        assert_eq!(changes(&pool, &pool), TransactionChanges::default());
    }

    #[test]
    fn pausing_creates_the_paused_attribute() {
        let changes = changes(&view(0, false, &[(-10, 10, 1)]), &view(0, true, &[(-10, 10, 1)]));
        assert_eq!(attribute_changes(&changes), vec![attr("paused", ChangeType::Creation, 1)]);
    }

    #[test]
    fn unpausing_deletes_the_paused_attribute() {
        let changes = changes(&view(0, true, &[(-10, 10, 1)]), &view(0, false, &[(-10, 10, 1)]));
        assert_eq!(attribute_changes(&changes), vec![attr("paused", ChangeType::Deletion, 0)]);
    }

    #[test]
    fn a_swap_moves_price_tick_and_balances_but_not_the_ticks() {
        let before = view(0, false, &[(-10, 10, 1_000_000_000_000)]);
        let mut after = before.clone();
        after.tick = -3;
        after.sqrt_price =
            (BigInt::from(1u8) << 96) * BigInt::from(9_998u32) / BigInt::from(10_000u32);
        let changes = changes(&before, &after);
        let mut expected_price = attr("sqrt_price_x96", ChangeType::Update, 0);
        expected_price.2 = after.sqrt_price.clone();
        assert_eq!(
            attribute_changes(&changes),
            vec![expected_price, attr("tick", ChangeType::Update, -3)]
        );
        let (amount0, amount1) = after.reserves();
        assert_eq!(
            balances(&changes),
            vec![(TOKEN0.to_vec(), amount0), (TOKEN1.to_vec(), amount1)]
        );
    }

    /// `(key, ordinal, value)` writes to `store_dual_yield_state`.
    type StateWrites = Vec<(String, u64, Vec<u8>)>;

    /// Two registered pools, `0xaa` and `0xbb`, both open with one bucket at price 1.
    fn two_pools() -> (FakeStore<Vec<String>>, StateWrites) {
        let pools = FakeStore::with(vec![
            ("pool:0xaa", 1, vec![]),
            ("pool:0xbb", 1, vec![]),
            (POOLS_KEY, 1, vec!["0xaa".to_string(), "0xbb".to_string()]),
            (&vault_key(&[0xda; 20]), 1, vec!["0xaa".to_string()]),
        ]);
        let mut count = vec![0u8; 32];
        count[31] = 1;
        let mut state = vec![];
        for pool in ["0xaa", "0xbb"] {
            state.push((price_key(pool), 1, price(0)));
            state.push((bucket_count_key(pool), 1, count.clone()));
            state.push((bucket_key(pool, 0), 1, bucket_word(-10, 10, 1_000)));
            state.push((inflow_paused_key(pool), 1, vec![0]));
        }
        (pools, state)
    }

    /// `(component, change type, value)` of every `paused` attribute, sorted by component.
    fn paused_pools(changes: &TransactionEntityChanges) -> Vec<(String, ChangeType, Vec<u8>)> {
        let mut out: Vec<_> = changes
            .entity_changes
            .iter()
            .flat_map(|entity| {
                entity
                    .attributes
                    .iter()
                    .filter(|a| a.name == "paused")
                    .map(|a| {
                        (
                            entity.component_id.clone(),
                            ChangeType::from_i32(a.change).unwrap(),
                            a.value.clone(),
                        )
                    })
            })
            .collect();
        out.sort();
        out
    }

    /// The hook's global pause reaches every registered pool.
    #[test]
    fn a_global_pause_pauses_every_pool() {
        let (pools, mut state) = two_pools();
        state.push((GLOBAL_INFLOW_PAUSED_KEY.to_string(), 15, vec![1]));
        let mut new_value = vec![0u8; 32];
        new_value[31] = 1;
        let tx = eth::TransactionTrace {
            status: 1,
            begin_ordinal: 10,
            end_ordinal: 20,
            calls: vec![eth::Call {
                address: HOOK.to_vec(),
                storage_changes: vec![eth::StorageChange {
                    address: HOOK.to_vec(),
                    key: HOOK_PAUSE_SLOT.to_vec(),
                    new_value,
                    ordinal: 15,
                    ..Default::default()
                }],
                ..Default::default()
            }],
            ..Default::default()
        };
        let changes = tx_changes(&tx, &DEPLOYMENT, &pools, &store(&state)).unwrap();
        assert_eq!(
            paused_pools(&changes),
            vec![
                ("0xaa".to_string(), ChangeType::Creation, vec![1]),
                ("0xbb".to_string(), ChangeType::Creation, vec![1]),
            ]
        );
    }

    /// `keccak256("ProtocolFeeUpdated(bytes32,uint24)")`.
    const PROTOCOL_FEE_UPDATED: [u8; 32] = [
        0xe9, 0xc4, 0x25, 0x93, 0xe7, 0x1f, 0x84, 0x40, 0x3b, 0x84, 0x35, 0x2c, 0xd1, 0x68, 0xd6,
        0x93, 0xe2, 0xc9, 0xfc, 0xd1, 0xfd, 0xbc, 0xc3, 0xfe, 0xb2, 0x1d, 0x92, 0xb4, 0x3e, 0x66,
        0x96, 0xf9,
    ];

    fn fee_log(pool_id: [u8; 32], fee: u32) -> eth::Log {
        let mut data = vec![0u8; 28];
        data.extend(fee.to_be_bytes());
        eth::Log {
            address: POOL_MANAGER.to_vec(),
            topics: vec![PROTOCOL_FEE_UPDATED.to_vec(), pool_id.to_vec()],
            data,
            ..Default::default()
        }
    }

    /// A protocol fee change on a registered pool splits into the two directions, in a
    /// transaction that never calls the hook; an unregistered pool's change is ignored.
    #[test]
    fn protocol_fee_updates_split_per_direction() {
        let pool_id = [0xcc; 32];
        let pools = FakeStore::with(vec![(&pool_key(&pool_id.to_vec().to_hex()), 1, vec![])]);
        let tx = eth::TransactionTrace {
            status: 1,
            receipt: Some(eth::TransactionReceipt {
                // A different fee per direction, so a swapped split fails.
                logs: vec![fee_log(pool_id, 49 | 1229 << 12), fee_log([0xdd; 32], 7)],
                ..Default::default()
            }),
            ..Default::default()
        };
        let changes = tx_changes(&tx, &DEPLOYMENT, &pools, &store(&[])).unwrap();
        assert_eq!(changes.entity_changes.len(), 1);
        assert_eq!(changes.entity_changes[0].component_id, pool_id.to_vec().to_hex());
        let mut values: Vec<(String, BigInt)> = changes.entity_changes[0]
            .attributes
            .iter()
            .map(|a| (a.name.clone(), BigInt::from_signed_bytes_be(&a.value)))
            .collect();
        values.sort();
        assert_eq!(
            values,
            vec![
                ("protocol_fees/one2zero".to_string(), BigInt::from(1229)),
                ("protocol_fees/zero2one".to_string(), BigInt::from(49)),
            ]
        );
    }
}
