use std::collections::{BTreeMap, HashMap};

use alloy::primitives::U256;
use tycho_client::feed::{synchronizer::ComponentWithState, BlockHeader};
use tycho_common::{models::token::Token, Bytes};

use super::{
    attributes,
    state::{Asset, DollarStoreState, Queue},
};
use crate::protocol::{
    errors::InvalidSnapshotError,
    models::{DecoderContext, TryFromWithBlock},
};

impl TryFromWithBlock<ComponentWithState, BlockHeader> for DollarStoreState {
    type Error = InvalidSnapshotError;

    /// Builds the pair's state from its attributes; the block's timestamp is where quotes start.
    async fn try_from_with_header(
        snapshot: ComponentWithState,
        block: BlockHeader,
        _account_balances: &HashMap<Bytes, HashMap<Bytes, Bytes>>,
        _all_tokens: &HashMap<Bytes, Token>,
        _decoder_context: &DecoderContext,
    ) -> Result<Self, Self::Error> {
        let mut tokens = snapshot.component.tokens.clone();
        if tokens.len() != 2 {
            return Err(InvalidSnapshotError::ValueError(format!(
                "DollarStore components have two tokens, got {}",
                tokens.len()
            )));
        }
        tokens.sort();
        let asset = |address: &Bytes| Asset {
            address: address.clone(),
            pool_id: 0,
            scaling: U256::ZERO,
            listed: false,
            deposit_paused: false,
            reserve: U256::ZERO,
            feed: None,
        };
        let mut state = DollarStoreState {
            component_id: snapshot.component.id.to_string(),
            tokens: [asset(&tokens[0]), asset(&tokens[1])],
            store_paused: false,
            paused: false,
            hub_paused: false,
            spoke: None,
            peg_tolerance: U256::ZERO,
            max_staleness: U256::ZERO,
            impl_reviewed: false,
            queues: [Queue::default(), Queue::default()],
            positions: BTreeMap::new(),
            timestamp: block.timestamp,
        };
        let attrs = &snapshot.state.attributes;
        let require = |names: Vec<String>| match names
            .into_iter()
            .find(|name| !attrs.contains_key(name))
        {
            Some(name) => Err(InvalidSnapshotError::MissingAttribute(name)),
            None => Ok(()),
        };
        // Every attribute the package emits for every pair: none may default.
        require(attributes::required(false))?;
        for (name, value) in attrs {
            attributes::apply(&mut state, name, Some(value))
                .map_err(|e| InvalidSnapshotError::ValueError(format!("{e:?}")))?;
        }
        // A pair with a spoke asset also carries its spoke pool.
        if state
            .tokens
            .iter()
            .any(|t| t.pool_id != 0)
        {
            require(attributes::required(true))?;
        }
        Ok(state)
    }
}
