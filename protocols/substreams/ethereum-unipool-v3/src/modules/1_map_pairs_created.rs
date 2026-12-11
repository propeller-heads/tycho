//! The pairs the factory creates, from its `PairCreated` logs.

use anyhow::Result;
use substreams_ethereum::{pb::eth::v2 as eth, Event};

use crate::{
    abi::unipool_factory::events::PairCreated,
    pb::unipool::v3::{Pair, Pairs},
};

#[substreams::handlers::map]
pub fn map_pairs_created(params: String, block: eth::Block) -> Result<Pairs> {
    Ok(pairs_created(&block, &hex::decode(params)?))
}

/// Every `PairCreated` the factory logged in a successful call, in log order.
pub fn pairs_created(block: &eth::Block, factory: &[u8]) -> Pairs {
    let pairs = block
        .transactions()
        .flat_map(|tx| {
            tx.logs_with_calls()
                .filter(|(log, _)| log.address == factory)
                .filter_map(move |(log, _)| {
                    let event = PairCreated::match_and_decode(log)?;
                    Some(Pair {
                        address: event.pair,
                        token0: event.token0,
                        token1: event.token1,
                        // totalPairs counts the new pair: at least 1
                        index: event
                            .total_pairs
                            .to_u64()
                            .saturating_sub(1),
                        tx: Some(tx.into()),
                        log_ordinal: log.ordinal,
                    })
                })
        })
        .collect();
    Pairs { pairs }
}
