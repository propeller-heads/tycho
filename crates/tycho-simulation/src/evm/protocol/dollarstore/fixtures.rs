//! State builders the unit tests and the property-test generators share.
use std::collections::BTreeMap;

use alloy::primitives::U256;
use tycho_common::Bytes;

use super::state::{Asset, FeedRound, Position, Queue};

/// The block timestamp the fixtures quote at.
pub(super) const NOW: u64 = 1_800_000_000;

/// A fresh, on-peg round of an 8-decimal feed, a minute old at `NOW`.
pub(super) fn fresh_feed() -> FeedRound {
    FeedRound {
        round_id: U256::from(7u8),
        answer: U256::from(100_000_000u64),
        updated_at: U256::from(NOW - 60),
        answered_in_round: U256::from(7u8),
        decimals: U256::from(8u8),
    }
}

/// A listed asset in `pool_id` with a fresh feed and no deposit pause.
pub(super) fn listed_asset(address: Bytes, pool_id: u16, scaling: U256, reserve: U256) -> Asset {
    Asset {
        address,
        pool_id,
        scaling,
        listed: true,
        deposit_paused: false,
        reserve,
        feed: Some(fresh_feed()),
    }
}

/// Links the `(id, amount)` positions into a queue, in order, adding them to `positions`.
pub(super) fn link_queue(positions: &mut BTreeMap<u64, Position>, queued: &[(u64, u64)]) -> Queue {
    for (i, &(id, amount)) in queued.iter().enumerate() {
        let next = queued
            .get(i + 1)
            .map_or(0, |&(id, _)| id);
        positions.insert(id, Position { amount: U256::from(amount), next });
    }
    Queue {
        head: queued.first().map_or(0, |&(id, _)| id),
        count: U256::from(queued.len()),
        depth: queued
            .iter()
            .map(|&(_, amount)| U256::from(amount))
            .sum(),
    }
}

/// A pair's snapshot as the stream delivers it.
#[cfg(test)]
pub(super) fn snapshot_of(
    tokens: Vec<Bytes>,
    attributes: std::collections::HashMap<String, Bytes>,
) -> tycho_client::feed::synchronizer::ComponentWithState {
    use std::collections::HashMap;

    use tycho_client::feed::synchronizer::ComponentWithState;
    use tycho_common::models::protocol::{ProtocolComponent, ProtocolComponentState};
    ComponentWithState {
        state: ProtocolComponentState {
            component_id: "pair".to_string(),
            attributes,
            balances: HashMap::new(),
        },
        component: ProtocolComponent { id: "pair".to_string(), tokens, ..Default::default() },
        component_tvl: None,
        entrypoints: Vec::new(),
    }
}

/// Decodes `snapshot` at a block with `timestamp`.
#[cfg(test)]
pub(super) async fn decode_at(
    snapshot: tycho_client::feed::synchronizer::ComponentWithState,
    timestamp: u64,
) -> Result<super::state::DollarStoreState, String> {
    use std::collections::HashMap;

    use tycho_client::feed::BlockHeader;

    use crate::protocol::models::TryFromWithBlock;
    super::state::DollarStoreState::try_from_with_header(
        snapshot,
        BlockHeader { timestamp, ..Default::default() },
        &HashMap::new(),
        &HashMap::new(),
        &Default::default(),
    )
    .await
    .map_err(|e| e.to_string())
}
