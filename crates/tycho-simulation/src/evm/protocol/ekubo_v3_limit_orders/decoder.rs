use std::collections::{BTreeMap, HashMap};

use tycho_client::feed::{synchronizer::ComponentWithState, BlockHeader};
use tycho_common::{models::token::Token, Bytes};

use super::{
    attributes,
    math::{MAX_LEVEL, MIN_LEVEL},
    state::EkuboV3LimitOrdersState,
};
use crate::protocol::{
    errors::InvalidSnapshotError,
    models::{DecoderContext, TryFromWithBlock},
};

impl TryFromWithBlock<ComponentWithState, BlockHeader> for EkuboV3LimitOrdersState {
    type Error = InvalidSnapshotError;

    /// Builds the band from its two tokens, its window of levels and the sizes its levels hold.
    /// A band no level of which holds anything has no state attributes.
    async fn try_from_with_header(
        snapshot: ComponentWithState,
        _block: BlockHeader,
        _account_balances: &HashMap<Bytes, HashMap<Bytes, Bytes>>,
        _all_tokens: &HashMap<Bytes, Token>,
        _decoder_context: &DecoderContext,
    ) -> Result<Self, Self::Error> {
        let mut tokens = snapshot.component.tokens.clone();
        tokens.sort();
        let [token0, token1] = <[Bytes; 2]>::try_from(tokens).map_err(|tokens| {
            InvalidSnapshotError::ValueError(format!(
                "a limit order band has two tokens, got {}",
                tokens.len()
            ))
        })?;
        if token0 == token1 {
            return Err(InvalidSnapshotError::ValueError(format!(
                "a limit order band has two tokens, got {token0} twice"
            )));
        }
        let statics = &snapshot.component.static_attributes;
        let min_level = attributes::static_level(statics, attributes::MIN_LEVEL)?;
        let max_level = attributes::static_level(statics, attributes::MAX_LEVEL)?;
        // A take reverts on a window that names a level outside the contract's range.
        if min_level < MIN_LEVEL || max_level > MAX_LEVEL || min_level > max_level {
            return Err(InvalidSnapshotError::ValueError(format!(
                "the levels {min_level} to {max_level} are not a window within {MIN_LEVEL} to \
                 {MAX_LEVEL}"
            )));
        }
        let mut state = EkuboV3LimitOrdersState {
            token0,
            token1,
            min_level,
            max_level,
            asks: BTreeMap::new(),
            bids: BTreeMap::new(),
        };
        for (name, value) in &snapshot.state.attributes {
            attributes::apply(&mut state, name, Some(value))
                .map_err(InvalidSnapshotError::ValueError)?;
        }
        Ok(state)
    }
}
