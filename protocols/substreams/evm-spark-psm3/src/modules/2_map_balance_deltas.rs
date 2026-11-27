use alloy_primitives::{Address, B256};
use anyhow::{anyhow, Result};
use substreams::{
    scalar::BigInt,
    store::{StoreGet, StoreGetRaw},
};
use substreams_ethereum::{pb::eth, Event};
use tycho_substreams::{abi::erc20::events::Transfer, prelude::*};

use crate::{
    config::{Config, Tracking},
    modules::store_pocket::{pocket_of, pocket_sets},
};

/// The component's balance changes from ERC-20 `Transfer`s: USDS and sUSDS into and out of the
/// PSM, USDC into and out of the current pocket. Readme.md, Balances, gives the model, including
/// why a block that moves the pocket has no USDC entries here.
#[substreams::handlers::map]
pub fn map_balance_deltas(
    params: String,
    block: eth::v2::Block,
    pocket_store: StoreGetRaw,
) -> Result<BlockBalanceDeltas> {
    let config = Config::parse(&params)?;
    let pocket = pocket_of(&pocket_store, &config.component_id());
    Ok(BlockBalanceDeltas { balance_deltas: balance_deltas(&config, &block, pocket.as_deref())? })
}

/// The block's transfer deltas, in log order. `pocket` is the pocket after `block` (the
/// `store_pocket` value). Fails when the anchor block lacks the anchor transaction, or when
/// `block` is at or after the anchor block but `pocket` is `None`, which means the run started
/// after the anchor block.
fn balance_deltas(
    config: &Config,
    block: &eth::v2::Block,
    pocket: Option<&[u8]>,
) -> Result<Vec<BalanceDelta>> {
    let tracking = Tracking::of(config, block)?;
    if tracking.is_off() {
        return Ok(vec![]);
    }
    let pocket = pocket.ok_or_else(|| {
        anyhow!(
            "no pocket recorded at block {}: the run must start at the anchor block {}",
            block.number,
            config.creation_block
        )
    })?;
    let pocket_moves = pocket_sets(config, block, tracking)
        .next()
        .is_some();
    let psm_topic = config.psm.into_word();
    let pocket_topic = Address::from_slice(pocket).into_word();

    let id = config.component_id();
    let mut balance_deltas = vec![];
    for view in block.logs() {
        let log = view.log;
        let holder_topic = if log.address == config.usdc.as_slice() {
            if pocket_moves {
                continue;
            }
            &pocket_topic
        } else if log.address == config.usds.as_slice() || log.address == config.susds.as_slice() {
            &psm_topic
        } else {
            continue;
        };
        if !tracking.covers(log.ordinal) || !touches(&log.topics, holder_topic) {
            continue;
        }
        let Some(transfer) = Transfer::match_and_decode(log) else {
            continue;
        };
        let Some(delta) = holder_delta(&holder_topic[12..], transfer) else {
            continue;
        };
        balance_deltas.push(BalanceDelta {
            ord: log.ordinal,
            tx: Some(view.receipt.transaction.into()),
            token: log.address.clone(),
            delta: delta.to_signed_bytes_be(),
            component_id: id.clone().into_bytes(),
        });
    }
    Ok(balance_deltas)
}

/// Whether a log's `from` or `to` topic (topics 1 and 2 of a `Transfer`) is `holder_topic`.
/// Checked before decoding, so the many transfers of these tokens that do not touch the holder
/// are skipped cheaply.
fn touches(topics: &[Vec<u8>], holder_topic: &B256) -> bool {
    topics.get(1..3).is_some_and(|parties| {
        parties
            .iter()
            .any(|topic| topic == holder_topic.as_slice())
    })
}

/// The change `transfer` makes to `holder`'s balance, `None` when it makes none. A self-transfer
/// nets to zero.
fn holder_delta(holder: &[u8], transfer: Transfer) -> Option<BigInt> {
    let (from, to) = (transfer.from.as_slice(), transfer.to.as_slice());
    if from == to || transfer.value.is_zero() {
        None
    } else if to == holder {
        Some(transfer.value)
    } else if from == holder {
        Some(transfer.value.neg())
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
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
        let block = block(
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
        let deltas = balance_deltas(&config, &block, Some(&PSM)).unwrap();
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
    fn test_usdc_is_tracked_at_the_pocket_and_usds_at_the_psm() {
        let config = base_config();
        let block = block(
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
        let deltas = balance_deltas(&config, &block, Some(&NEW_POCKET)).unwrap();
        assert_eq!(
            summary(&deltas),
            vec![(2, USDC.to_vec(), BigInt::from(-40)), (3, USDS.to_vec(), BigInt::from(8))]
        );
    }

    #[test]
    fn test_block_moving_the_pocket_has_no_usdc_deltas() {
        let config = base_config();
        let block = block(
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
        let deltas = balance_deltas(&config, &block, Some(&NEW_POCKET)).unwrap();
        assert_eq!(summary(&deltas), vec![(13, USDS.to_vec(), BigInt::from(-2))]);
    }

    #[test]
    fn test_blocks_before_the_anchor_have_no_deltas() {
        let config = base_config();
        let block =
            block(21452621, vec![tx(hash(6), 0, 0, 9, vec![transfer_log(USDS, USER, PSM, 5, 1)])]);
        assert!(balance_deltas(&config, &block, None)
            .unwrap()
            .is_empty());
    }

    #[test]
    fn test_missing_pocket_after_the_anchor_is_an_error() {
        let config = base_config();
        let err = balance_deltas(&config, &block(21452700, vec![]), None).unwrap_err();
        assert_eq!(
            err.to_string(),
            "no pocket recorded at block 21452700: the run must start at the anchor block 21452622"
        );
    }

    #[test]
    fn test_touches_matches_from_or_to_only() {
        let holder = Address::from(PSM).into_word();
        let from_holder = transfer_log(USDS, PSM, USER, 1, 0);
        let to_holder = transfer_log(USDS, USER, PSM, 1, 0);
        let unrelated = transfer_log(USDS, USER, NEW_POCKET, 1, 0);
        assert!(touches(&from_holder.topics, &holder));
        assert!(touches(&to_holder.topics, &holder));
        assert!(!touches(&unrelated.topics, &holder));
        // A log with too few topics is no transfer of the holder's.
        assert!(!touches(&from_holder.topics[..2], &holder));
    }

    #[test]
    fn test_holder_delta_credits_a_transfer_in() {
        let transfer = Transfer::match_and_decode(transfer_log(USDS, USER, PSM, 1000, 0)).unwrap();
        assert_eq!(holder_delta(&PSM, transfer), Some(BigInt::from(1000)));
    }

    #[test]
    fn test_holder_delta_debits_a_transfer_out() {
        let transfer = Transfer::match_and_decode(transfer_log(USDS, PSM, USER, 42, 0)).unwrap();
        assert_eq!(holder_delta(&PSM, transfer), Some(BigInt::from(-42)));
    }

    #[test]
    fn test_holder_delta_ignores_transfers_that_change_nothing() {
        for (from, to, value) in [(PSM, PSM, 1000), (USER, NEW_POCKET, 1000), (USER, PSM, 0)] {
            let transfer =
                Transfer::match_and_decode(transfer_log(USDS, from, to, value, 0)).unwrap();
            assert_eq!(holder_delta(&PSM, transfer), None, "{from:?} -> {to:?}: {value}");
        }
    }
}
