use substreams::store::{
    StoreGet, StoreGetInt64, StoreSet, StoreSetInt64, StoreSetSum, StoreSetSumBigInt,
};

use crate::{
    modules::store_pools::pool_key,
    pb::algebra::integral::v1::{
        events::pool_event::Typ, Events, LiquidityChange, LiquidityChangeType, LiquidityChanges,
    },
};

use substreams::{scalar::BigInt, store::StoreNew};

#[substreams::handlers::store]
pub fn store_pool_current_tick(events: Events, store: StoreSetInt64) {
    events
        .pool_events
        .into_iter()
        .filter_map(|event| {
            let tick = maybe_current_tick(event.typ.unwrap())?;
            Some((pool_key(&event.pool_address), event.log_ordinal, tick))
        })
        .for_each(|(pool, ordinal, tick)| store.set(ordinal, pool, &tick.into()));
}

#[substreams::handlers::map]
pub fn map_liquidity_changes(
    events: Events,
    pools_current_tick_store: StoreGetInt64,
) -> LiquidityChanges {
    let changes = events
        .pool_events
        .into_iter()
        .filter_map(|event| {
            let (value, change_type) = maybe_liquidity_change(
                || {
                    pools_current_tick_store
                        .get_at(event.log_ordinal, pool_key(&event.pool_address))
                        .expect("current tick to exist for pool")
                        .try_into()
                        .expect("current tick to fit into i32")
                },
                event.typ.unwrap(),
            )?;

            Some(LiquidityChange {
                pool_address: event.pool_address,
                value,
                change_type: change_type.into(),
                ordinal: event.log_ordinal,
                transaction: event.transaction,
            })
        })
        .collect();

    LiquidityChanges { changes }
}

#[substreams::handlers::store]
pub fn store_liquidity(ticks_deltas: LiquidityChanges, store: StoreSetSumBigInt) {
    for changes in ticks_deltas.changes {
        let ord = changes.ordinal;
        let key = pool_key(&changes.pool_address);
        let value = BigInt::from_signed_bytes_be(&changes.value);

        match changes.change_type() {
            LiquidityChangeType::Delta => {
                store.sum(ord, key, value);
            }
            LiquidityChangeType::Absolute => {
                store.set(ord, key, value);
            }
        }
    }
}

fn maybe_current_tick(ty: Typ) -> Option<i32> {
    match ty {
        Typ::Initialize(init) => Some(init.tick),
        Typ::Swap(swap) => Some(swap.tick),
        // Spelled out so a new event type must be classified here.
        Typ::Mint(_) | Typ::Burn(_) | Typ::Fee(_) | Typ::Plugin(_) | Typ::PluginConfig(_) => None,
    }
}

fn maybe_liquidity_change(
    current_tick_fn: impl FnOnce() -> i32,
    ty: Typ,
) -> Option<(Vec<u8>, LiquidityChangeType)> {
    match ty {
        Typ::Mint(mint) => {
            let current_tick = current_tick_fn();
            (current_tick >= mint.tick_lower && current_tick < mint.tick_upper).then(|| {
                (
                    BigInt::from_unsigned_bytes_be(&mint.amount).to_signed_bytes_be(),
                    LiquidityChangeType::Delta,
                )
            })
        }
        Typ::Burn(burn) => {
            let current_tick = current_tick_fn();
            (current_tick >= burn.tick_lower && current_tick < burn.tick_upper).then(|| {
                (
                    BigInt::from_unsigned_bytes_be(&burn.amount)
                        .neg()
                        .to_signed_bytes_be(),
                    LiquidityChangeType::Delta,
                )
            })
        }
        Typ::Swap(swap) => Some((
            BigInt::from_unsigned_bytes_be(&swap.liquidity).to_signed_bytes_be(),
            LiquidityChangeType::Absolute,
        )),
        // Spelled out so a new event type must be classified here.
        Typ::Initialize(_) | Typ::Fee(_) | Typ::Plugin(_) | Typ::PluginConfig(_) => None,
    }
}

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::*;
    use crate::pb::algebra::integral::v1::events::pool_event;

    fn amount(value: u64) -> Vec<u8> {
        BigInt::from(value).to_bytes_be().1
    }

    /// The liquidity change of `typ` with the pool at `current_tick`, as a decimal string.
    fn change_at(current_tick: i32, typ: Typ) -> Option<(String, LiquidityChangeType)> {
        maybe_liquidity_change(|| current_tick, typ)
            .map(|(value, kind)| (BigInt::from_signed_bytes_be(&value).to_string(), kind))
    }

    /// A position over `[-60, 60)` is active from its lower tick up to, not including, its
    /// upper tick, as in `LiquidityMath.getAmountsForLiquidity`.
    #[rstest]
    #[case::below_the_lower_tick(-61, false)]
    #[case::on_the_lower_tick(-60, true)]
    #[case::inside(0, true)]
    #[case::below_the_upper_tick(59, true)]
    #[case::on_the_upper_tick(60, false)]
    #[case::above_the_upper_tick(61, false)]
    fn position_changes_active_liquidity_while_the_current_tick_is_in_its_range(
        #[case] current_tick: i32,
        #[case] active: bool,
    ) {
        let mint =
            Typ::Mint(pool_event::Mint { tick_lower: -60, tick_upper: 60, amount: amount(1_000) });
        let burn =
            Typ::Burn(pool_event::Burn { tick_lower: -60, tick_upper: 60, amount: amount(400) });

        let delta = |value: &str| active.then(|| (value.to_string(), LiquidityChangeType::Delta));
        assert_eq!(change_at(current_tick, mint), delta("1000"));
        assert_eq!(change_at(current_tick, burn), delta("-400"));
    }

    #[test]
    fn swap_sets_the_active_liquidity_and_other_events_leave_it() {
        let swap = Typ::Swap(pool_event::Swap {
            sqrt_price: amount(3),
            liquidity: amount(4_000),
            tick: 5,
        });
        let fee = Typ::Fee(pool_event::Fee { fee: 500 });

        assert_eq!(change_at(0, swap), Some(("4000".to_string(), LiquidityChangeType::Absolute)));
        assert_eq!(change_at(0, fee), None);
    }
}
