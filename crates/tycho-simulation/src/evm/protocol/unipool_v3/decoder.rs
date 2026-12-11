use std::collections::HashMap;

use tycho_client::feed::{synchronizer::ComponentWithState, BlockHeader};
use tycho_common::{models::token::Token, Bytes};

use super::{
    attributes::{
        apply, apply_balances, CELL_ATTRIBUTES, LOAN_ATTRIBUTES, ORDERS_ATTRIBUTES,
        PAIR_ATTRIBUTES, TOKEN_ATTRIBUTES,
    },
    pair::State,
    state::{check_implementation, UniPoolV3State, IMPLEMENTATION_ATTRIBUTE},
};
use crate::protocol::{
    errors::InvalidSnapshotError,
    models::{DecoderContext, TryFromWithBlock},
};

impl TryFromWithBlock<ComponentWithState, BlockHeader> for UniPoolV3State {
    type Error = InvalidSnapshotError;

    /// Decodes a snapshot of a `unipool_v3` pair.
    ///
    /// The package creates every scalar with the pair and each tick's or cell's attributes all
    /// together, so a missing one is a broken snapshot, refused rather than read as zero. A pair
    /// running an implementation `pair` does not simulate is refused too.
    async fn try_from_with_header(
        snapshot: ComponentWithState,
        block: BlockHeader,
        _account_balances: &HashMap<Bytes, HashMap<Bytes, Bytes>>,
        _all_tokens: &HashMap<Bytes, Token>,
        _decoder_context: &DecoderContext,
    ) -> Result<Self, Self::Error> {
        let attributes = &snapshot.state.attributes;
        let implementation = attributes
            .get(IMPLEMENTATION_ATTRIBUTE)
            .ok_or_else(|| InvalidSnapshotError::MissingAttribute(IMPLEMENTATION_ATTRIBUTE.into()))?
            .clone();
        check_implementation(&implementation).map_err(InvalidSnapshotError::ValueError)?;

        let mut state = State::default();
        for (name, value) in attributes {
            apply(&mut state, name, value)?;
        }
        require_complete(attributes, &state)?;
        apply_balances(&mut state, &snapshot.state.balances)?;
        Ok(UniPoolV3State {
            component_id: snapshot.component.id,
            state,
            implementation,
            timestamp: block.timestamp,
        })
    }
}

/// Every scalar is present, and every tick the attributes name carries all its own.
fn require_complete(
    attributes: &HashMap<String, Bytes>,
    state: &State,
) -> Result<(), InvalidSnapshotError> {
    let require = |prefix: &str, names: &[&str]| match names
        .iter()
        .map(|name| format!("{prefix}{name}"))
        .find(|name| !attributes.contains_key(name))
    {
        Some(missing) => Err(InvalidSnapshotError::MissingAttribute(missing)),
        None => Ok(()),
    };
    require("", PAIR_ATTRIBUTES)?;
    for side in 0..2 {
        require(&format!("token{side}/"), TOKEN_ATTRIBUTES)?;
        for t in &state.exec[side].ticks {
            let prefix = format!("exec{side}/{}/", t.tick);
            require(&prefix, &["populated"])?;
            require(&format!("{prefix}lent/"), ORDERS_ATTRIBUTES)?;
            require(&format!("{prefix}dead/"), ORDERS_ATTRIBUTES)?;
        }
        for t in &state.loans[side].ticks {
            require(&format!("loans{side}/{}/", t.tick), LOAN_ATTRIBUTES)?;
        }
    }
    for c in &state.cells {
        require(&format!("cells/{}/", c.tick), CELL_ATTRIBUTES)?;
    }
    Ok(())
}
