use std::collections::{BTreeMap, HashMap};

use tycho_client::feed::{synchronizer::ComponentWithState, BlockHeader};
use tycho_common::{models::token::Token, Bytes};

use super::{attributes, math::validate_band, state::EkuboV3LimitOrdersState};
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
        if token0.len() != 20 || token1.len() != 20 {
            return Err(InvalidSnapshotError::ValueError(format!(
                "expected two 20-byte token addresses, got {token0} and {token1}"
            )));
        }
        if token0 == token1 {
            return Err(InvalidSnapshotError::ValueError(format!(
                "a limit order band has two tokens, got {token0} twice"
            )));
        }
        let statics = &snapshot.component.static_attributes;
        let min_level = attributes::static_level(statics, attributes::MIN_LEVEL)?;
        let max_level = attributes::static_level(statics, attributes::MAX_LEVEL)?;
        validate_band(min_level, max_level).map_err(InvalidSnapshotError::ValueError)?;
        let mut state = EkuboV3LimitOrdersState {
            token0,
            token1,
            min_level,
            max_level,
            asks: BTreeMap::new(),
            bids: BTreeMap::new(),
        };
        attributes::apply(&mut state, &snapshot.state.attributes, std::iter::empty())
            .map_err(InvalidSnapshotError::ValueError)?;
        Ok(state)
    }
}
