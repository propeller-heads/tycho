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
pub(crate) use super::montra::decode_paused;
/// The `DualYieldHook` attribute the indexer marks a paused pool with: set while the pool's or
/// the hook's inflow pause is on, deleted otherwise.
pub(crate) use super::montra::PAUSED_ATTRIBUTE;

/// The tick of a `ticks/{i}/...` attribute name, read as the decoder reads it: the segment after
/// `ticks/`, whatever follows.
pub(crate) fn tick_of(attribute: &str) -> Option<i32> {
    attribute
        .strip_prefix("ticks/")?
        .split('/')
        .next()?
        .parse()
        .ok()
}

/// Whether a `ticks/{i}/net-liquidity` value is non-zero, as the decoder keeps a tick only then.
pub(crate) fn is_initialized(net_liquidity: &Bytes) -> bool {
    net_liquidity
        .iter()
        .any(|byte| *byte != 0)
}

/// The ticks with liquidity among `attributes`.
pub(crate) fn initialized_ticks<'a>(
    attributes: impl IntoIterator<Item = (&'a String, &'a Bytes)>,
) -> BTreeSet<i32> {
    attributes
        .into_iter()
        .filter(|(_, value)| is_initialized(value))
        .filter_map(|(name, _)| tick_of(name))
        .collect()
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
}
