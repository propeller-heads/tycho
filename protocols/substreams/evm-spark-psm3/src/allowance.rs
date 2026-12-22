//! USDC `allowance(pocket, PSM)`, which the package keeps as the `usdc_pocket_allowance`
//! attribute. Readme.md, Component, gives the model and the writers it covers.

use alloy_primitives::Address;
use substreams::scalar::BigInt;
use substreams_ethereum::{
    block_view::LogView,
    pb::eth::v2::{Log, TransactionTrace},
    Event,
};
use tycho_substreams::abi::erc20::events::Approval;

use crate::{
    abi::psm3::events::{Deposit, Swap, Withdraw},
    config::Config,
    tracking::Tracking,
};

/// The state attribute holding USDC `allowance(pocket, PSM)`.
pub(crate) const USDC_POCKET_ALLOWANCE: &str = "usdc_pocket_allowance";

/// The `token` of the `BalanceDelta` entries that carry the allowance instead of a balance: the
/// attribute's name, so the allowance can share `store_component_balances` and its ordinal
/// merging with the balances. The name is 21 bytes and every token is a 20-byte address, so its
/// store key differs from every balance key. The allowance follows the balances' rules there:
/// absolute entries set it and deltas add to it, in ordinal order. `map_protocol_changes` tells
/// the two apart by this token.
pub(crate) const ALLOWANCE_TOKEN: &[u8] = USDC_POCKET_ALLOWANCE.as_bytes();

/// How a block at or after the anchor block changes the allowance.
#[derive(Clone, Copy, Debug)]
pub(crate) enum AllowanceBlock<'a> {
    /// The anchor block, or a block with a tracked `PocketSet`: the allowance of the pocket after
    /// the block, read after the block (zero, without a read, when it is the PSM), filed at
    /// `ordinal` in `tx`. The block's allowance events are ignored, since the read includes them.
    Reset { ordinal: u64, tx: &'a TransactionTrace },
    /// Any other block while the pocket is not the PSM: an `Approval` the pocket gives the PSM
    /// sets the allowance (see [`approval_amount`]), and each PSM payout from the pocket spends it
    /// (see [`spent_amount`]), in log order.
    Events,
    /// Any other block while the pocket is the PSM: the allowance stays zero.
    Unchanged,
}

impl<'a> AllowanceBlock<'a> {
    /// The allowance changes of a block at or after the anchor block. `pocket` is the pocket
    /// after the block, and `last_pocket_set` the block's last tracked `PocketSet`.
    pub(crate) fn of(
        config: &Config,
        tracking: Tracking<'a>,
        pocket: Address,
        last_pocket_set: Option<&LogView<'a>>,
    ) -> Self {
        let reset = last_pocket_set
            .map(|view| (view.log.ordinal, view.receipt.transaction))
            .or(match tracking {
                Tracking::AnchorBlock(anchor) => Some((anchor.begin_ordinal, anchor)),
                Tracking::BeforeAnchor | Tracking::AfterAnchor => None,
            });
        match reset {
            Some((ordinal, tx)) => AllowanceBlock::Reset { ordinal, tx },
            None if pocket == config.psm => AllowanceBlock::Unchanged,
            None => AllowanceBlock::Events,
        }
    }
}

/// The allowance a USDC `Approval` in `log` sets, when `pocket` gives it to the PSM. USDC's
/// `_approve` logs the new allowance, not a change.
pub(crate) fn approval_amount(config: &Config, pocket: Address, log: &Log) -> Option<BigInt> {
    if log.address != config.usdc.as_slice() {
        return None;
    }
    // `Approval` indexes the owner first. Checked on the raw topic, so the many USDC logs of
    // other owners are skipped without decoding.
    if log.topics.get(1).map(Vec::as_slice) != Some(pocket.into_word().as_slice()) {
        return None;
    }
    let approval = Approval::match_and_decode(log)?;
    (approval.spender == config.psm.as_slice()).then_some(approval.value)
}

/// The allowance a PSM log spends from `pocket`, the pocket while it is not the PSM. Each spend
/// is a USDC `transferFrom(pocket, …)` that the PSM makes just before logging the event:
///
/// - `_pushAsset` pays USDC out of the pocket: a `Swap` to USDC spends `amountOut`, and a
///   `Withdraw` of USDC `assetsWithdrawn`;
/// - `_pullAsset` takes USDC from the caller into the pocket, which spends the allowance when the
///   caller is the pocket itself: a `Swap` from USDC sent by the pocket spends `amountIn`, and a
///   `Deposit` of USDC by the pocket `assetsDeposited`.
///
/// `None` when `log` is none of these.
pub(crate) fn spent_amount(config: &Config, pocket: Address, log: &Log) -> Option<BigInt> {
    let usdc = config.usdc.as_slice();
    let pocket = pocket.as_slice();
    if let Some(swap) = Swap::match_and_decode(log) {
        // The PSM rejects a swap from and to the same asset, so at most one side is USDC.
        let paid_out = (swap.asset_out == usdc).then_some(swap.amount_out);
        let pulled = (swap.asset_in == usdc && swap.sender == pocket).then_some(swap.amount_in);
        return paid_out.or(pulled);
    }
    if let Some(withdraw) = Withdraw::match_and_decode(log) {
        return (withdraw.asset == usdc).then_some(withdraw.assets_withdrawn);
    }
    if let Some(deposit) = Deposit::match_and_decode(log) {
        return (deposit.asset == usdc && deposit.user == pocket)
            .then_some(deposit.assets_deposited);
    }
    None
}

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::*;
    use crate::testing::*;

    #[rstest]
    #[case::pocket_to_the_psm(approval_log(USDC, NEW_POCKET, PSM, 500, 1), Some(500))]
    #[case::zero(approval_log(USDC, NEW_POCKET, PSM, 0, 1), Some(0))]
    #[case::another_owner(approval_log(USDC, USER, PSM, 500, 1), None)]
    #[case::another_spender(approval_log(USDC, NEW_POCKET, USER, 500, 1), None)]
    #[case::another_token(approval_log(USDS, NEW_POCKET, PSM, 500, 1), None)]
    #[case::a_transfer(transfer_log(USDC, NEW_POCKET, PSM, 500, 1), None)]
    fn test_approval_amount(#[case] log: Log, #[case] expected: Option<u64>) {
        let got = approval_amount(&base_config(), NEW_POCKET.into(), &log);
        assert_eq!(got, expected.map(BigInt::from));
    }

    #[test]
    fn test_approval_with_too_few_topics_sets_nothing() {
        let mut log = approval_log(USDC, NEW_POCKET, PSM, 500, 1);
        log.topics.truncate(1);
        assert_eq!(approval_amount(&base_config(), NEW_POCKET.into(), &log), None);
    }

    #[rstest]
    #[case::swap_to_usdc(swap_log(USDS, USDC, USER, USER, 10, 7, 1), Some(7))]
    #[case::swap_from_usdc_by_the_pocket(
        swap_log(USDC, USDS, NEW_POCKET, USER, 10, 7, 1),
        Some(10)
    )]
    #[case::swap_from_usdc_by_another(swap_log(USDC, USDS, USER, NEW_POCKET, 10, 7, 1), None)]
    #[case::swap_without_usdc(swap_log(USDS, SUSDS, NEW_POCKET, USER, 10, 7, 1), None)]
    #[case::withdraw_usdc(withdraw_log(USDC, USER, USER, 9, 1), Some(9))]
    #[case::withdraw_usds(withdraw_log(USDS, NEW_POCKET, NEW_POCKET, 9, 1), None)]
    #[case::deposit_usdc_by_the_pocket(deposit_log(USDC, NEW_POCKET, USER, 4, 1), Some(4))]
    #[case::deposit_usdc_by_another(deposit_log(USDC, USER, NEW_POCKET, 4, 1), None)]
    #[case::deposit_usds_by_the_pocket(deposit_log(USDS, NEW_POCKET, USER, 4, 1), None)]
    #[case::pocket_set(pocket_set_log(PSM, NEW_POCKET, 4, 1), None)]
    fn test_spent_amount(#[case] log: Log, #[case] expected: Option<u64>) {
        let got = spent_amount(&base_config(), NEW_POCKET.into(), &log);
        assert_eq!(got, expected.map(BigInt::from));
    }

    #[test]
    fn test_anchor_block_resets_at_the_anchor_transaction() {
        let config = base_config();
        let creation = block(21452622, vec![tx(CREATION_TX, 87, 20, 39, vec![])]);
        let tracking = Tracking::of(&config, &creation).unwrap();
        let got = AllowanceBlock::of(&config, tracking, config.psm, None);
        let AllowanceBlock::Reset { ordinal, tx } = got else {
            panic!("expected Reset, got {got:?}");
        };
        assert_eq!((ordinal, tx.index), (20, 87));
    }

    #[rstest]
    #[case::pocket_is_the_psm(PSM, "Unchanged")]
    #[case::external_pocket(NEW_POCKET, "Events")]
    fn test_later_block_without_pocket_set(#[case] pocket: [u8; 20], #[case] expected: &str) {
        let config = base_config();
        let later = block(30_000_000, vec![]);
        let tracking = Tracking::of(&config, &later).unwrap();
        let got = AllowanceBlock::of(&config, tracking, pocket.into(), None);
        assert_eq!(format!("{got:?}"), expected);
    }
}
