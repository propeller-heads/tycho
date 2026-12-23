use std::collections::BTreeSet;

use base_pancakeswap_infinity_cl::abi::cl_pool_manager::events::ProtocolFeeUpdated;
use num_bigint::BigInt;
use pancakeswap_infinity_substreams::parameters::split_protocol_fee;
use substreams::store::{StoreGet, StoreGetArray, StoreGetRaw};
use substreams_ethereum::{pb::eth::v2 as eth, Event};
use substreams_helper::hex::Hexable;
use tycho_substreams::prelude::*;

use super::dual_yield::{
    pool_key, read_pool, tokens_key, tx_writes, Addresses, PoolView, Scope, POOLS_KEY,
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
    let addresses = Addresses::from_params("map_dual_yield_changes", &params)?;
    let changes = block
        .transaction_traces
        .iter()
        .filter(|tx| tx.status == 1)
        .filter_map(|tx| tx_changes(tx, &addresses, &pools, &state))
        .collect();
    Ok(BlockEntityChanges { block: None, changes })
}

fn tx_changes<P: StoreGet<Vec<String>>, S: StoreGet<Vec<u8>>>(
    tx: &eth::TransactionTrace,
    addresses: &Addresses,
    pools: &P,
    state: &S,
) -> Option<TransactionEntityChanges> {
    let mut builder = TransactionChangesBuilder::new(&tx.into());

    let mut touched = BTreeSet::new();
    for write in tx_writes(tx, addresses, pools) {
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
    for pool_id in &touched {
        let before = read_pool(state, tx.begin_ordinal, pool_id);
        let after = read_pool(state, tx.end_ordinal, pool_id);
        let tokens = state.get_at(tx.end_ordinal, tokens_key(pool_id));
        add_pool_changes(&mut builder, pool_id, &before, &after, tokens.as_deref());
    }

    add_protocol_fee_changes(&mut builder, tx, &addresses.pool_manager, pools);

    let built = builder.build()?;
    Some(TransactionEntityChanges {
        tx: built.tx,
        entity_changes: built.entity_changes,
        component_changes: vec![],
        balance_changes: built.balance_changes,
    })
}

/// What changed in a pool between two views of it.
fn add_pool_changes(
    builder: &mut TransactionChangesBuilder,
    pool_id: &str,
    before: &PoolView,
    after: &PoolView,
    tokens: Option<&[u8]>,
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
    if let Some(tokens) = tokens.filter(|_| reserves_before != reserves_after) {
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
fn add_protocol_fee_changes<P: StoreGet<Vec<String>>>(
    builder: &mut TransactionChangesBuilder,
    tx: &eth::TransactionTrace,
    pool_manager: &[u8],
    pools: &P,
) {
    let Some(receipt) = tx.receipt.as_ref() else { return };
    for log in receipt
        .logs
        .iter()
        .filter(|log| log.address == pool_manager)
    {
        let Some(event) = ProtocolFeeUpdated::match_and_decode(log) else { continue };
        let pool_id = event.id.to_vec().to_hex();
        if pools
            .get_last(pool_key(&pool_id))
            .is_none()
        {
            continue;
        }
        let protocol_fee = u32::try_from(event.protocol_fee.to_u64()).unwrap_or(u32::MAX);
        let (zero2one, one2zero) = split_protocol_fee(protocol_fee);
        builder.add_entity_change(&EntityChanges {
            component_id: pool_id,
            attributes: vec![
                attribute("protocol_fees/zero2one".into(), &zero2one.into(), ChangeType::Update),
                attribute("protocol_fees/one2zero".into(), &one2zero.into(), ChangeType::Update),
            ],
        });
    }
}

fn attribute(name: String, value: &BigInt, change: ChangeType) -> Attribute {
    Attribute { name, value: value.to_signed_bytes_be(), change: change.into() }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::variant_modules::dual_yield::Bucket;

    const POOL: &str = "0xaa";

    fn view(tick: i32, paused: bool, buckets: &[(i32, i32, u128)]) -> PoolView {
        PoolView {
            sqrt_price: BigInt::from(1u8) << 96,
            tick,
            paused,
            buckets: buckets
                .iter()
                .map(|&(tick_lower, tick_upper, liquidity)| Bucket {
                    tick_lower,
                    tick_upper,
                    liquidity,
                })
                .collect(),
        }
    }

    fn changes(before: &PoolView, after: &PoolView) -> TransactionChanges {
        let tx = eth::TransactionTrace { hash: vec![1; 32], ..Default::default() };
        let mut builder = TransactionChangesBuilder::new(&(&tx).into());
        let tokens = [[0x11u8; 20], [0x22u8; 20]].concat();
        add_pool_changes(&mut builder, POOL, before, after, Some(&tokens));
        builder.build().unwrap_or_default()
    }

    fn attribute_changes(changes: &TransactionChanges) -> Vec<(String, i32)> {
        let mut out: Vec<(String, i32)> = changes
            .entity_changes
            .iter()
            .flat_map(|entity| entity.attributes.iter())
            .map(|attribute| (attribute.name.clone(), attribute.change))
            .collect();
        out.sort();
        out
    }

    #[test]
    fn seeding_creates_the_ticks_and_sets_liquidity_and_balances() {
        let changes = changes(&view(0, false, &[]), &view(0, false, &[(-10, 10, 1_000_000)]));
        assert_eq!(
            attribute_changes(&changes),
            vec![
                ("liquidity".to_string(), ChangeType::Update as i32),
                ("ticks/-10/net-liquidity".to_string(), ChangeType::Creation as i32),
                ("ticks/10/net-liquidity".to_string(), ChangeType::Creation as i32),
            ]
        );
        assert_eq!(changes.balance_changes.len(), 2);
    }

    #[test]
    fn reconfiguring_deletes_ticks_no_bucket_uses() {
        let changes = changes(
            &view(0, false, &[(-10, 10, 1_000_000)]),
            &view(0, false, &[(-10, 20, 2_000_000)]),
        );
        assert_eq!(
            attribute_changes(&changes),
            vec![
                ("liquidity".to_string(), ChangeType::Update as i32),
                ("ticks/-10/net-liquidity".to_string(), ChangeType::Update as i32),
                ("ticks/10/net-liquidity".to_string(), ChangeType::Deletion as i32),
                ("ticks/20/net-liquidity".to_string(), ChangeType::Creation as i32),
            ]
        );
    }

    #[test]
    fn an_unchanged_pool_emits_nothing() {
        let pool = view(0, false, &[(-10, 10, 1_000_000)]);
        assert_eq!(changes(&pool, &pool), TransactionChanges::default());
    }

    #[test]
    fn pausing_and_unpausing_toggle_the_paused_attribute() {
        let open = view(0, false, &[(-10, 10, 1)]);
        let paused = view(0, true, &[(-10, 10, 1)]);
        assert_eq!(
            attribute_changes(&changes(&open, &paused)),
            vec![("paused".to_string(), ChangeType::Creation as i32)]
        );
        assert_eq!(
            attribute_changes(&changes(&paused, &open)),
            vec![("paused".to_string(), ChangeType::Deletion as i32)]
        );
    }

    #[test]
    fn a_swap_moves_price_tick_and_balances_but_not_the_ticks() {
        let before = view(0, false, &[(-10, 10, 1_000_000_000_000)]);
        let mut after = before.clone();
        after.tick = -3;
        after.sqrt_price =
            (BigInt::from(1u8) << 96) * BigInt::from(9_998u32) / BigInt::from(10_000u32);
        let changes = changes(&before, &after);
        assert_eq!(
            attribute_changes(&changes),
            vec![
                ("sqrt_price_x96".to_string(), ChangeType::Update as i32),
                ("tick".to_string(), ChangeType::Update as i32),
            ]
        );
        assert_eq!(changes.balance_changes.len(), 2);
    }
}
