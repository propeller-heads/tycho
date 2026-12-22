use alloy_primitives::Address;
use anyhow::Result;
use substreams::{
    scalar::BigInt,
    store::{StoreGet, StoreGetRaw},
};
use substreams_ethereum::{block_view::LogView, pb::eth, Event};
use tycho_substreams::{abi::erc20::events::Transfer, prelude::*};

use crate::{
    abi::psm3::events::PocketSet,
    allowance::{spent, AllowanceBlock, ALLOWANCE_TOKEN},
    config::Config,
    modules::store_pocket::{require_pocket, stored_pocket},
    tracking::{tracked_events, Tracking},
};

/// The component's balance changes from ERC-20 `Transfer`s: USDS and sUSDS into and out of the
/// PSM, USDC into and out of the current pocket. Also the PSM's spends of the pocket's USDC
/// allowance, under [`ALLOWANCE_TOKEN`]. Readme.md, Balances and Component, gives the model,
/// including why a block that moves the pocket has no USDC or allowance entries here. Fails when
/// the params do not parse, the stored pocket is not a 20-byte address, the anchor block lacks the
/// anchor transaction, or no pocket is stored at or after the anchor block (the modules'
/// `initialBlock` is past the anchor).
#[substreams::handlers::map]
pub fn map_balance_deltas(
    params: String,
    block: eth::v2::Block,
    pocket_store: StoreGetRaw,
) -> Result<BlockBalanceDeltas> {
    let config = Config::parse(&params)?;
    let pocket = stored_pocket(&config, &pocket_store)?;
    Ok(BlockBalanceDeltas { balance_deltas: balance_deltas(&config, &block, pocket)? })
}

/// The block's transfer and allowance deltas, in log order. `pocket` is the pocket after `block`.
/// While the pocket is not the PSM, in a block that neither moves the pocket nor is the anchor
/// block, each PSM log that spends the allowance (see [`spent`]) subtracts its amount. Fails when
/// the anchor block lacks the anchor transaction, or when `block` is at or after the anchor
/// block but `pocket` is `None` (see [`require_pocket`]).
pub(crate) fn balance_deltas(
    config: &Config,
    block: &eth::v2::Block,
    pocket: Option<Address>,
) -> Result<Vec<BalanceDelta>> {
    let tracking = Tracking::of(config, block)?;
    if let Tracking::BeforeAnchor = tracking {
        return Ok(vec![]);
    }
    let pocket = require_pocket(config, block, pocket)?;
    let last_pocket_set = tracked_events::<PocketSet>(block, &config.psm, tracking)
        .last()
        .map(|(view, _)| view);
    let pocket_moves = last_pocket_set.is_some();
    let allowance_pocket = match AllowanceBlock::of(config, tracking, pocket, last_pocket_set) {
        AllowanceBlock::Events { pocket } => Some(pocket),
        AllowanceBlock::Reset { .. } | AllowanceBlock::Unchanged => None,
    };

    let id = config.component_id();
    let entry = |view: &LogView, token: &[u8], delta: BigInt| BalanceDelta {
        ord: view.log.ordinal,
        tx: Some(view.receipt.transaction.into()),
        token: token.to_vec(),
        delta: delta.to_signed_bytes_be(),
        component_id: id.clone().into_bytes(),
    };
    let mut balance_deltas = vec![];
    for view in block.logs() {
        let log = view.log;
        if log.address == config.psm.as_slice() {
            // Only `AfterAnchor` blocks follow allowance events, so every log here is tracked.
            if let Some(spent) = allowance_pocket
                .and_then(|pocket| spent(config, pocket, log))
                .filter(|spent| !spent.is_zero())
            {
                balance_deltas.push(entry(&view, ALLOWANCE_TOKEN, spent.neg()));
            }
            continue;
        }
        let holder = if log.address == config.usdc.as_slice() {
            if pocket_moves {
                continue;
            }
            pocket
        } else if log.address == config.usds.as_slice() || log.address == config.susds.as_slice() {
            config.psm
        } else {
            continue;
        };
        if !tracking.covers(log.ordinal) {
            continue;
        }
        // Checked on the raw topics, so the many logs of these tokens that do not touch the
        // holder are skipped without decoding.
        let Some(side) = side_of(&log.topics, holder) else {
            continue;
        };
        // A log of the right shape but another event (an `Approval` to the holder) is skipped.
        let Some(transfer) = Transfer::match_and_decode(log) else {
            continue;
        };
        if transfer.value.is_zero() {
            continue;
        }
        let delta = match side {
            Side::In => transfer.value,
            Side::Out => transfer.value.neg(),
        };
        balance_deltas.push(entry(&view, &log.address, delta));
    }
    Ok(balance_deltas)
}

/// The side of a transfer the holder is on.
#[derive(Debug, PartialEq, Eq)]
enum Side {
    In,
    Out,
}

/// Which side `holder` is on in a log with a `Transfer`'s topic layout (topic 1 `from`, topic 2
/// `to`). `None` when it is on neither, or on both: a self-transfer nets to zero.
fn side_of(topics: &[Vec<u8>], holder: Address) -> Option<Side> {
    let holder = holder.into_word();
    let [_, from, to, ..] = topics else {
        return None;
    };
    match (from.as_slice() == holder.as_slice(), to.as_slice() == holder.as_slice()) {
        (false, true) => Some(Side::In),
        (true, false) => Some(Side::Out),
        (false, false) | (true, true) => None,
    }
}

#[cfg(test)]
mod tests {
    use rstest::rstest;
    use substreams_ethereum::pb::eth::v2::Log;

    use super::*;
    use crate::testing::*;

    fn summary(deltas: &[BalanceDelta]) -> Vec<(u64, Vec<u8>, BigInt)> {
        deltas
            .iter()
            .map(|d| (d.ord, d.token.clone(), BigInt::from_signed_bytes_be(&d.delta)))
            .collect()
    }

    #[test]
    fn test_anchor_block_applies_transfers_from_the_anchor_transaction() {
        let config = base_config();
        let other = [0x55; 20];
        let creation = block(
            21452622,
            vec![
                // Before the anchor: inside the seeds, so not applied.
                tx(hash(1), 2, 10, 19, vec![transfer_log(USDS, USER, PSM, 5, 11)]),
                tx(
                    CREATION_TX,
                    87,
                    20,
                    39,
                    vec![
                        transfer_log(USDC, USER, PSM, 1_000_000, 21),
                        transfer_log(SUSDS, PSM, USER, 7, 22),
                        // Not a PSM token.
                        transfer_log(other, USER, PSM, 9, 23),
                    ],
                ),
                tx(hash(2), 88, 40, 49, vec![transfer_log(USDS, USER, PSM, 3, 41)]),
            ],
        );
        let deltas = balance_deltas(&config, &creation, Some(config.psm)).unwrap();
        assert_eq!(
            summary(&deltas),
            vec![
                (21, USDC.to_vec(), BigInt::from(1_000_000)),
                (22, SUSDS.to_vec(), BigInt::from(-7)),
                (41, USDS.to_vec(), BigInt::from(3)),
            ]
        );
        assert!(deltas
            .iter()
            .all(|d| d.component_id == b"0x1601843c5e9bc251a3272907010afa41fa18347e"));
        let tx_indexes: Vec<u64> = deltas
            .iter()
            .map(|d| d.tx.as_ref().unwrap().index)
            .collect();
        assert_eq!(tx_indexes, vec![87, 87, 88]);
    }

    #[test]
    fn test_each_token_is_tracked_at_its_holder() {
        let config = base_config();
        let later = block(
            30_000_000,
            vec![tx(
                hash(3),
                0,
                0,
                9,
                vec![
                    // USDC at the PSM is not inventory once the pocket is elsewhere.
                    transfer_log(USDC, USER, PSM, 100, 1),
                    transfer_log(USDC, NEW_POCKET, USER, 40, 2),
                    transfer_log(USDS, USER, PSM, 8, 3),
                    // USDS at the pocket is not inventory.
                    transfer_log(USDS, USER, NEW_POCKET, 6, 4),
                ],
            )],
        );
        let deltas = balance_deltas(&config, &later, Some(NEW_POCKET.into())).unwrap();
        assert_eq!(
            summary(&deltas),
            vec![(2, USDC.to_vec(), BigInt::from(-40)), (3, USDS.to_vec(), BigInt::from(8))]
        );
    }

    #[test]
    fn test_block_moving_the_pocket_has_no_usdc_deltas() {
        let config = base_config();
        let later = block(
            30_000_000,
            vec![
                tx(hash(4), 0, 0, 9, vec![transfer_log(USDC, USER, PSM, 100, 1)]),
                tx(
                    hash(5),
                    1,
                    10,
                    19,
                    vec![
                        transfer_log(USDC, PSM, NEW_POCKET, 900, 11),
                        pocket_set_log(PSM, NEW_POCKET, 900, 12),
                        transfer_log(USDS, PSM, USER, 2, 13),
                    ],
                ),
            ],
        );
        let deltas = balance_deltas(&config, &later, Some(NEW_POCKET.into())).unwrap();
        assert_eq!(summary(&deltas), vec![(13, USDS.to_vec(), BigInt::from(-2))]);
    }

    #[rstest]
    #[case::self_transfer(transfer_log(USDS, PSM, PSM, 1000, 1))]
    #[case::zero_value(transfer_log(USDS, USER, PSM, 0, 1))]
    #[case::approval_to_the_psm(approval_log(USDS, USER, PSM, 1000, 1))]
    fn test_logs_that_move_no_balance_have_no_delta(#[case] log: Log) {
        let config = base_config();
        let later = block(30_000_000, vec![tx(hash(7), 0, 0, 9, vec![log])]);
        assert!(balance_deltas(&config, &later, Some(config.psm))
            .unwrap()
            .is_empty());
    }

    /// While the pocket is not the PSM, each PSM log spending its allowance subtracts the amount,
    /// at its log; other PSM logs, and the same events from another contract, subtract nothing.
    #[test]
    fn test_psm_spends_of_the_pocket_allowance() {
        let config = base_config();
        let mut forged = withdraw_log(USDC, USER, USER, 50, 8);
        forged.address = USER.to_vec();
        let later = block(
            30_000_000,
            vec![
                tx(
                    hash(3),
                    0,
                    0,
                    9,
                    vec![
                        swap_log(USDS, USDC, USER, USER, 10, 7, 1),
                        withdraw_log(USDC, USER, USER, 9, 2),
                        swap_log(USDC, USDS, NEW_POCKET, USER, 6, 6, 3),
                        swap_log(USDC, USDS, USER, NEW_POCKET, 5, 5, 4),
                        deposit_log(USDC, NEW_POCKET, USER, 4, 5),
                        deposit_log(USDC, USER, NEW_POCKET, 3, 6),
                        withdraw_log(USDS, USER, USER, 2, 7),
                        forged,
                    ],
                ),
                tx(hash(4), 2, 10, 19, vec![swap_log(SUSDS, USDC, USER, USER, 10, 1, 11)]),
            ],
        );
        let deltas = balance_deltas(&config, &later, Some(NEW_POCKET.into())).unwrap();
        let allowance = ALLOWANCE_TOKEN.to_vec();
        assert_eq!(
            summary(&deltas),
            vec![
                (1, allowance.clone(), BigInt::from(-7)),
                (2, allowance.clone(), BigInt::from(-9)),
                (3, allowance.clone(), BigInt::from(-6)),
                (5, allowance.clone(), BigInt::from(-4)),
                (11, allowance, BigInt::from(-1)),
            ]
        );
        let tx_indexes: Vec<u64> = deltas
            .iter()
            .map(|d| d.tx.as_ref().unwrap().index)
            .collect();
        assert_eq!(tx_indexes, vec![0, 0, 0, 0, 2]);
    }

    /// No allowance deltas while the pocket is the PSM, in a block moving the pocket (its read
    /// after the block includes them), or in the anchor block (likewise).
    #[rstest]
    #[case::pocket_is_the_psm(30_000_000, PSM, vec![])]
    #[case::pocket_moves(30_000_000, NEW_POCKET, vec![pocket_set_log(PSM, NEW_POCKET, 0, 9)])]
    #[case::anchor_block(21452622, NEW_POCKET, vec![])]
    fn test_no_allowance_deltas(
        #[case] number: u64,
        #[case] pocket: [u8; 20],
        #[case] extra: Vec<Log>,
    ) {
        let config = base_config();
        let mut logs =
            vec![swap_log(USDS, USDC, USER, USER, 10, 7, 1), withdraw_log(USDC, USER, USER, 9, 2)];
        logs.extend(extra);
        let input = block(number, vec![tx(CREATION_TX, 0, 0, 19, logs)]);
        assert!(balance_deltas(&config, &input, Some(pocket.into()))
            .unwrap()
            .is_empty());
    }

    #[test]
    fn test_blocks_before_the_anchor_have_no_deltas() {
        let config = base_config();
        let earlier =
            block(21452621, vec![tx(hash(6), 0, 0, 9, vec![transfer_log(USDS, USER, PSM, 5, 1)])]);
        assert!(balance_deltas(&config, &earlier, None)
            .unwrap()
            .is_empty());
    }

    #[test]
    fn test_missing_pocket_after_the_anchor_is_an_error() {
        let err = balance_deltas(&base_config(), &block(21452700, vec![]), None).unwrap_err();
        assert_eq!(
            err.to_string(),
            "no pocket recorded at block 21452700: the modules' initialBlock must be the anchor \
             block 21452622"
        );
    }

    #[rstest]
    #[case::to_the_holder(transfer_log(USDS, USER, PSM, 1, 0), Some(Side::In))]
    #[case::from_the_holder(transfer_log(USDS, PSM, USER, 1, 0), Some(Side::Out))]
    #[case::self_transfer(transfer_log(USDS, PSM, PSM, 1, 0), None)]
    #[case::unrelated(transfer_log(USDS, USER, NEW_POCKET, 1, 0), None)]
    fn test_side_of_the_holder(#[case] log: Log, #[case] expected: Option<Side>) {
        assert_eq!(side_of(&log.topics, PSM.into()), expected);
    }

    #[test]
    fn test_side_of_a_log_with_too_few_topics_is_none() {
        let log = transfer_log(USDS, PSM, USER, 1, 0);
        assert_eq!(side_of(&log.topics[..2], PSM.into()), None);
    }
}
