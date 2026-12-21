//! The attributes of a band, as the `ethereum-ekubo-v3-limit-orders` Substreams package emits
//! them.
//!
//! Static: `min_level` and `max_level`, the band's lowest and highest level, big-endian `int32`,
//! and `limit_orders`, the contract the band is a band of, which the state does not read.
//! State, per level that holds a size: `asks/<level>/remaining`, `asks/<level>/queued`,
//! `bids/<level>/remaining` and `bids/<level>/queued`, big-endian integers, deleted when the size
//! reaches zero.
use std::collections::HashMap;

use alloy::primitives::U256;
use tycho_common::Bytes;

use super::{
    math::MAX_SIZE,
    state::{EkuboV3LimitOrdersState, Level, Side},
};
use crate::protocol::errors::InvalidSnapshotError;

pub(super) const MIN_LEVEL: &str = "min_level";
pub(super) const MAX_LEVEL: &str = "max_level";

/// The two sizes of a level.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Field {
    Remaining,
    Queued,
}

/// The side, level and size an attribute names, or `None` for an attribute that is not a level's.
fn level_attribute(name: &str) -> Option<(Side, i32, Field)> {
    let mut parts = name.split('/');
    let side = match parts.next()? {
        "asks" => Side::Asks,
        "bids" => Side::Bids,
        _ => return None,
    };
    let level = parts.next()?.parse().ok()?;
    let field = match parts.next()? {
        "remaining" => Field::Remaining,
        "queued" => Field::Queued,
        _ => return None,
    };
    parts
        .next()
        .is_none()
        .then_some((side, level, field))
}

/// Sets the size the attribute `name` holds to `value`, or to zero when the attribute is deleted.
/// An attribute that is not a level's is left alone, so a package that adds one does not break
/// this decoder.
pub(super) fn apply(
    state: &mut EkuboV3LimitOrdersState,
    name: &str,
    value: Option<&Bytes>,
) -> Result<(), String> {
    let Some((side, level, field)) = level_attribute(name) else {
        return Ok(());
    };
    if !(state.min_level..=state.max_level).contains(&level) {
        return Err(format!(
            "{name} is outside the band's levels {} to {}",
            state.min_level, state.max_level
        ));
    }
    let size = match value {
        Some(value) => {
            let size = U256::try_from_be_slice(value)
                .ok_or_else(|| format!("{name} is {} bytes, more than a word", value.len()))?;
            if size > MAX_SIZE {
                return Err(format!("{name} is {size}, more than the contract's uint112 sizes"));
            }
            size
        }
        None => U256::ZERO,
    };
    let levels = state.levels_mut(side);
    let sizes = levels.entry(level).or_default();
    match field {
        Field::Remaining => sizes.remaining = size,
        Field::Queued => sizes.queued = size,
    }
    if *sizes == Level::default() {
        levels.remove(&level);
    }
    Ok(())
}

/// A static level attribute, a big-endian `int32`.
pub(super) fn static_level(
    attributes: &HashMap<String, Bytes>,
    name: &str,
) -> Result<i32, InvalidSnapshotError> {
    let value = attributes
        .get(name)
        .ok_or_else(|| InvalidSnapshotError::MissingAttribute(name.to_string()))?;
    match value.as_ref() {
        &[a, b, c, d] => Ok(i32::from_be_bytes([a, b, c, d])),
        other => Err(InvalidSnapshotError::ValueError(format!(
            "{name} is {} bytes, not an int32",
            other.len()
        ))),
    }
}
