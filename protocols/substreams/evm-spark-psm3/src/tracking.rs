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
    BeforeAnchor,
    /// The anchor block, holding the anchor transaction: the logs from that transaction on.
    AnchorBlock(&'a TransactionTrace),
    /// A block after the anchor block: all.
    AfterAnchor,
}

impl<'a> Tracking<'a> {
    /// The tracking of `block`. Fails when `block` is the anchor block but holds no successful
    /// transaction with the hash `creation_tx`.
    pub(crate) fn of(config: &Config, block: &'a Block) -> Result<Self> {
        if block.number < config.creation_block {
            return Ok(Tracking::BeforeAnchor);
        }
        if block.number > config.creation_block {
            return Ok(Tracking::AfterAnchor);
        }
        block
            .transactions()
            .find(|tx| tx.hash == config.creation_tx.as_slice())
            .map(Tracking::AnchorBlock)
            .ok_or_else(|| {
                anyhow!("creation tx {} not found in block {}", config.creation_tx, block.number)
            })
    }

    /// Whether the package applies the log at `ordinal`.
    pub(crate) fn covers(self, ordinal: u64) -> bool {
        match self {
            Tracking::BeforeAnchor => false,
            Tracking::AnchorBlock(anchor) => ordinal >= anchor.begin_ordinal,
            Tracking::AfterAnchor => true,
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
    use rstest::rstest;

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
        let Tracking::AnchorBlock(anchor) = tracking else {
            panic!("expected AnchorBlock, got {tracking:?}");
        };
        assert_eq!(anchor.hash, CREATION_TX.to_vec());
        assert!(!tracking.covers(39));
        assert!(tracking.covers(40));
    }

    #[rstest]
    #[case::after_the_anchor(21452623, "AfterAnchor", true)]
    #[case::before_the_anchor(21452621, "BeforeAnchor", false)]
    fn test_tracking_of_a_block_around_the_anchor(
        #[case] number: u64,
        #[case] variant: &str,
        #[case] covered: bool,
    ) {
        let other = block(number, vec![]);
        let tracking = Tracking::of(&base_config(), &other).unwrap();
        assert_eq!(format!("{tracking:?}"), variant);
        assert_eq!(tracking.covers(0), covered);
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
        let forged = pocket_set_log_from(USER, PSM, USER, 1, 12);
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
