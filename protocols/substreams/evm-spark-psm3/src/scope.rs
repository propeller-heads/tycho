use alloy_primitives::Address;
use anyhow::{anyhow, Result};
use substreams::scalar::BigInt;
use substreams_ethereum::{
    block_view::LogView,
    pb::eth::v2::{Block, TransactionTrace},
};
use tycho_substreams::prelude::*;

use crate::{
    abi::psm3::events::PocketSet,
    allowance::AllowanceBlock,
    config::Config,
    tracking::{tracked_events, Tracking},
};

/// What the modules after `store_pocket` derive from a block at or after the anchor block. The
/// balance maps must agree on it: `map_absolute_balances` resets the allowance in exactly the
/// blocks where `map_balance_deltas` skips its spends.
pub(crate) struct BlockScope<'a> {
    pub(crate) tracking: Tracking<'a>,
    /// The pocket after the block.
    pub(crate) pocket: Address,
    /// The block's tracked `PocketSet`s, in log order.
    pub(crate) pocket_sets: Vec<(LogView<'a>, PocketSet)>,
    pub(crate) allowance: AllowanceBlock<'a>,
    pub(crate) component_id: String,
}

impl<'a> BlockScope<'a> {
    /// The scope of `block`, whose pocket after it is `pocket`; `None` before the anchor block.
    /// Fails when the anchor block lacks the anchor transaction, or when `block` is at or after
    /// the anchor block but `pocket` is `None`: the modules' `initialBlock` is then past the anchor
    /// block (for example, overridden by a test's `start_block`), so `store_pocket` never saw the
    /// anchor.
    pub(crate) fn of(
        config: &'a Config,
        block: &'a Block,
        pocket: Option<Address>,
    ) -> Result<Option<Self>> {
        let tracking = Tracking::of(config, block)?;
        if let Tracking::BeforeAnchor = tracking {
            return Ok(None);
        }
        let pocket = pocket.ok_or_else(|| {
            anyhow!(
                "no pocket recorded at block {}: the modules' initialBlock must be the anchor \
                 block {}",
                block.number,
                config.creation_block
            )
        })?;
        let pocket_sets: Vec<_> = tracked_events(block, &config.psm, tracking).collect();
        let allowance =
            AllowanceBlock::of(config, tracking, pocket, pocket_sets.last().map(|(view, _)| view));
        Ok(Some(Self {
            tracking,
            pocket,
            pocket_sets,
            allowance,
            component_id: config.component_id(),
        }))
    }

    /// The block's last tracked `PocketSet`, which moves the pocket to `pocket`.
    pub(crate) fn last_pocket_set(&self) -> Option<&LogView<'a>> {
        self.pocket_sets
            .last()
            .map(|(view, _)| view)
    }

    /// A `BalanceDelta` of the component: `amount` of `token` at `ord` in `tx`.
    pub(crate) fn entry(
        &self,
        ord: u64,
        tx: &TransactionTrace,
        token: &[u8],
        amount: BigInt,
    ) -> BalanceDelta {
        BalanceDelta {
            ord,
            tx: Some(tx.into()),
            token: token.to_vec(),
            delta: amount.to_signed_bytes_be(),
            component_id: self.component_id.clone().into_bytes(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::*;

    #[test]
    fn test_missing_pocket_after_the_anchor_is_an_error() {
        let config = base_config();
        let later = block(21452700, vec![]);
        let Err(err) = BlockScope::of(&config, &later, None) else {
            panic!("expected an error without a pocket");
        };
        assert_eq!(
            err.to_string(),
            "no pocket recorded at block 21452700: the modules' initialBlock must be the anchor \
             block 21452622"
        );
    }
}
