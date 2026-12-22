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
    /// The block's last tracked `PocketSet`, which moves the pocket to `pocket`.
    pub(crate) last_pocket_set: Option<LogView<'a>>,
    pub(crate) allowance: AllowanceBlock<'a>,
    component_id: String,
}

impl<'a> BlockScope<'a> {
    /// The scope of `block`, whose pocket after it is `pocket`; `None` before the anchor block.
    /// Fails when the anchor block lacks the anchor transaction, or when `block` is at or after
    /// the anchor block but `pocket` is `None` (see [`require_pocket`]).
    pub(crate) fn of(
        config: &'a Config,
        block: &'a Block,
        pocket: Option<Address>,
    ) -> Result<Option<Self>> {
        let tracking = Tracking::of(config, block)?;
        if let Tracking::BeforeAnchor = tracking {
            return Ok(None);
        }
        let pocket = require_pocket(config, block, pocket)?;
        let last_pocket_set = tracked_events::<PocketSet>(block, &config.psm, tracking)
            .last()
            .map(|(view, _)| view);
        let allowance = AllowanceBlock::of(config, tracking, pocket, last_pocket_set.as_ref());
        Ok(Some(Self {
            tracking,
            pocket,
            last_pocket_set,
            allowance,
            component_id: config.component_id(),
        }))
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

/// `pocket`, the stored pocket after a block at or after the anchor block. Fails when it is
/// `None`: the modules' `initialBlock` is then past the anchor block (for example, overridden by a
/// test's `start_block`), so `store_pocket` never saw the anchor.
fn require_pocket(config: &Config, block: &Block, pocket: Option<Address>) -> Result<Address> {
    pocket.ok_or_else(|| {
        anyhow!(
            "no pocket recorded at block {}: the modules' initialBlock must be the anchor block {}",
            block.number,
            config.creation_block
        )
    })
}
