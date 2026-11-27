use alloy_primitives::Address;
use anyhow::{anyhow, Result};
use substreams_ethereum::{
    block_view::LogView,
    pb::eth::v2::{Block, TransactionTrace},
    Event,
};

use crate::config::Config;

/// Which logs of a block the package applies to the component.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Tracking<'a> {
    /// A block before the anchor block: none.
    Off,
    /// The anchor block: the logs from the anchor transaction on.
    From(&'a TransactionTrace),
    /// A block after the anchor block: all.
    Whole,
}

impl<'a> Tracking<'a> {
    /// The tracking of `block`. Fails when `block` is the anchor block but holds no successful
    /// transaction with the hash `creation_tx`.
    pub(crate) fn of(config: &Config, block: &'a Block) -> Result<Self> {
        if block.number < config.creation_block {
            return Ok(Tracking::Off);
        }
        if block.number > config.creation_block {
            return Ok(Tracking::Whole);
        }
        block
            .transactions()
            .find(|tx| tx.hash == config.creation_tx.as_slice())
            .map(Tracking::From)
            .ok_or_else(|| {
                anyhow!("creation tx {} not found in block {}", config.creation_tx, block.number)
            })
    }

    /// Whether the package applies the log at `ordinal`.
    pub(crate) fn covers(self, ordinal: u64) -> bool {
        match self {
            Tracking::Off => false,
            Tracking::From(anchor) => ordinal >= anchor.begin_ordinal,
            Tracking::Whole => true,
        }
    }
}

/// The `E` events that `emitter` logs in `block` within `tracking`, in log order. A log of another
/// address with the same signature is skipped.
pub(crate) fn tracked_events<'a, E: Event>(
    block: &'a Block,
    emitter: &'a Address,
    tracking: Tracking<'a>,
) -> impl Iterator<Item = (LogView<'a>, E)> + 'a {
    block.logs().filter_map(move |view| {
        let log = view.log;
        if log.address != emitter.as_slice() || !tracking.covers(log.ordinal) {
            return None;
        }
        E::match_and_decode(log).map(|event| (view, event))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{abi::psm3::events::PocketSet, testing::*};

    #[test]
    fn test_anchor_block_is_tracked_from_the_anchor_transaction() {
        let config = base_config();
        let creation = block(
            21452622,
            vec![
                tx(hash(1), 0, 3, 39, vec![]),
                tx(CREATION_TX, 1, 40, 89, vec![]),
                tx(hash(2), 2, 90, 99, vec![]),
            ],
        );
        let tracking = Tracking::of(&config, &creation).unwrap();
        let Tracking::From(anchor) = tracking else {
            panic!("expected From, got {tracking:?}");
        };
        assert_eq!(anchor.hash, CREATION_TX.to_vec());
        assert!(!tracking.covers(39));
        assert!(tracking.covers(40));
    }

    #[test]
    fn test_block_after_the_anchor_is_tracked_whole() {
        let later = block(21452623, vec![]);
        let tracking = Tracking::of(&base_config(), &later).unwrap();
        assert!(matches!(tracking, Tracking::Whole));
        assert!(tracking.covers(0));
    }

    #[test]
    fn test_block_before_the_anchor_is_not_tracked() {
        let earlier = block(21452621, vec![]);
        let tracking = Tracking::of(&base_config(), &earlier).unwrap();
        assert!(matches!(tracking, Tracking::Off));
        assert!(!tracking.covers(0));
    }

    #[test]
    fn test_anchor_block_without_the_anchor_transaction_is_an_error() {
        let creation = block(21452622, vec![tx(hash(1), 0, 3, 39, vec![])]);
        let err = Tracking::of(&base_config(), &creation).unwrap_err();
        assert_eq!(
            err.to_string(),
            "creation tx 0x8c26f8f3e655ee78ed291b5ddccc5ec5e3634d98dded06c63a536042da319c3a not \
             found in block 21452622"
        );
    }

    #[test]
    fn test_tracked_events_keep_the_emitters_covered_logs() {
        let config = base_config();
        let mut forged = pocket_set_log(PSM, USER, 1, 12);
        forged.address = USER.to_vec();
        let creation = block(
            21452622,
            vec![
                tx(hash(1), 0, 0, 9, vec![pocket_set_log(PSM, USER, 1, 5)]),
                tx(CREATION_TX, 1, 10, 19, vec![pocket_set_log(PSM, NEW_POCKET, 1, 11), forged]),
            ],
        );
        let tracking = Tracking::of(&config, &creation).unwrap();
        let ordinals: Vec<u64> = tracked_events::<PocketSet>(&creation, &config.psm, tracking)
            .map(|(view, _)| view.log.ordinal)
            .collect();
        assert_eq!(ordinals, vec![11]);
    }
}
