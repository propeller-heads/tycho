//! PancakeSwap Infinity `DualYieldHook`: a CL pool whose liquidity sits in a per-pool vault and
//! is added just in time for each swap.
//!
//! The hook's `beforeSwap` adds every bucket of the vault's table a swap can reach, at full
//! liquidity, and its `afterSwap` removes them again. Neither changes the swap's amounts or fee,
//! so the swap is the pool's own CL math over the bucket table. The indexer publishes that table
//! as the pool's ticks and liquidity; this handler adds what the hook checks on top: the inflow
//! pause and the price range the table covers.
pub mod hook_handler;
pub mod hook_handler_creator;
#[cfg(test)]
mod tests;

use std::collections::BTreeSet;

use tycho_common::Bytes;

/// Whether a `paused` attribute value pauses the pool: any value but empty or zero.
pub use super::montra::decode_paused;
/// The `DualYieldHook` attribute the indexer marks a paused pool with: set while the pool's or
/// the hook's inflow pause is on, deleted otherwise.
pub use super::montra::PAUSED_ATTRIBUTE;
use crate::protocol::errors::InvalidSnapshotError;

/// The tick of a `ticks/{i}/...` attribute name, read as the decoder reads it: the segment after
/// `ticks/`, whatever follows.
pub fn tick_of(attribute: &str) -> Option<i32> {
    attribute
        .strip_prefix("ticks/")?
        .split('/')
        .next()?
        .parse()
        .ok()
}

/// Whether a `ticks/{i}/net-liquidity` value is non-zero, as the decoder keeps a tick only then.
pub fn is_initialized(net_liquidity: &Bytes) -> bool {
    net_liquidity
        .iter()
        .any(|byte| *byte != 0)
}

/// The ticks with liquidity among `attributes`.
pub fn initialized_ticks<'a>(
    attributes: impl IntoIterator<Item = (&'a String, &'a Bytes)>,
) -> BTreeSet<i32> {
    attributes
        .into_iter()
        .filter(|(_, value)| is_initialized(value))
        .filter_map(|(name, _)| tick_of(name))
        .collect()
}

/// Decodes the static `tick_spacing` attribute, a big-endian signed integer.
pub fn decode_tick_spacing(raw: &Bytes) -> Result<i32, InvalidSnapshotError> {
    let width = raw.len();
    let value = match width {
        1..=4 => {
            let fill = if raw[0] & 0x80 != 0 { 0xff } else { 0 };
            let mut word = [fill; 4];
            word[4 - width..].copy_from_slice(raw);
            i32::from_be_bytes(word)
        }
        _ => {
            return Err(InvalidSnapshotError::ValueError(format!(
                "tick_spacing is {width} bytes (0x{}), not 1 to 4",
                hex::encode(raw)
            )))
        }
    };
    if value <= 0 {
        return Err(InvalidSnapshotError::ValueError(format!(
            "tick_spacing {value} is not positive"
        )));
    }
    Ok(value)
}

#[cfg(test)]
mod attribute_tests {
    use std::collections::HashMap;

    use super::*;

    #[test]
    fn reads_tick_names() {
        assert_eq!(tick_of("ticks/-16/net-liquidity"), Some(-16));
        assert_eq!(tick_of("ticks/4/net_liquidity"), Some(4));
        assert_eq!(tick_of("liquidity"), None);
        assert_eq!(tick_of("ticks/x/net-liquidity"), None);
    }

    #[test]
    fn keeps_only_ticks_with_liquidity() {
        let attributes: HashMap<String, Bytes> = [
            ("ticks/-16/net-liquidity", vec![0x01]),
            ("ticks/4/net-liquidity", vec![0xff]),
            ("ticks/8/net-liquidity", vec![0x00]),
            ("liquidity", vec![0x01]),
        ]
        .into_iter()
        .map(|(name, value)| (name.to_string(), Bytes::from(value)))
        .collect();
        assert_eq!(initialized_ticks(&attributes), BTreeSet::from([-16, 4]));
    }

    #[test]
    fn decodes_positive_tick_spacings_only() {
        assert_eq!(decode_tick_spacing(&Bytes::from(vec![0x01])).unwrap(), 1);
        assert_eq!(decode_tick_spacing(&Bytes::from(vec![0x00, 0xc8])).unwrap(), 200);
        assert!(decode_tick_spacing(&Bytes::from(vec![0xff])).is_err());
        assert!(decode_tick_spacing(&Bytes::from(vec![])).is_err());
    }
}
