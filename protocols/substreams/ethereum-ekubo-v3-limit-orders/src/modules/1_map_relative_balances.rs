use anyhow::Result;
use substreams::scalar::BigInt;
use substreams_ethereum::pb::eth::v2 as eth;
use tycho_substreams::prelude::*;

use crate::{
    book::{self, Address},
    trace,
};

/// How each level write changes what its band can pay out in the token the level's side sells.
#[substreams::handlers::map]
pub fn map_relative_balances(params: String, block: eth::Block) -> Result<BlockBalanceDeltas> {
    let limit_orders = book::limit_orders(&params)?;
    Ok(BlockBalanceDeltas {
        balance_deltas: block
            .transactions()
            .flat_map(|tx| balance_deltas(tx, &limit_orders))
            .collect(),
    })
}

/// A band pays out of the sizes its levels hold, head and queued cohort alike, and the contract
/// keeps no sum of them. Each write gives a size before and after it, so the difference is exactly
/// what the write adds to or takes from the band, whichever path of the contract made it.
pub(crate) fn balance_deltas(
    tx: &eth::TransactionTrace,
    limit_orders: &Address,
) -> Vec<BalanceDelta> {
    trace::level_writes(tx, limit_orders)
        .filter(|write| write.old != write.new)
        .map(|write| BalanceDelta {
            ord: write.ordinal,
            tx: Some(tx.into()),
            token: write
                .band
                .sell_token(write.slot.side)
                .to_vec(),
            delta: (BigInt::from_unsigned_bytes_be(&write.new) -
                BigInt::from_unsigned_bytes_be(&write.old))
            .to_signed_bytes_be(),
            component_id: write.band.id(limit_orders).into_bytes(),
        })
        .collect()
}
