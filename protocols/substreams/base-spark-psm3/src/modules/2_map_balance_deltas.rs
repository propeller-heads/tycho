use anyhow::Result;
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

/// The component's balance changes observed as ERC-20 `Transfer`s: USDS and sUSDS into and out of
/// the PSM, USDC into and out of its current pocket. These are the only custodians a swap, deposit
/// or withdrawal moves funds through, and a plain transfer to them (a donation) is payable
/// inventory too. All three tokens move balances only through `Transfer` (no rebasing).
///
/// In a block where the pocket moves, USDC is left out here: its balance in that block is the new
/// pocket's post-block balance, set by `map_absolute_balances`.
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

/// `pocket`: the component's pocket after `block`, `None` while the component does not exist.
fn balance_deltas(
    config: &Config,
    block: &eth::v2::Block,
    pocket: Option<&[u8]>,
) -> Result<Vec<BalanceDelta>> {
    let Some(pocket) = pocket else {
        return Ok(vec![]);
    };
    let id = config.component_id();
    let tracking = Tracking::of(config, block, true)?;
    let pocket_moves = pocket_sets(config, block, tracking)
        .next()
        .is_some();

    let tokens = [config.usdc.as_slice(), config.usds.as_slice(), config.susds.as_slice()];
    let mut balance_deltas = vec![];
    for view in block.logs() {
        let log = view.log;
        if !tokens.contains(&log.address.as_slice()) || !tracking.covers(log.ordinal) {
            continue;
        }
        let holder = if log.address == config.usdc.as_slice() {
            if pocket_moves {
                continue;
            }
            pocket
        } else {
            config.psm.as_slice()
        };
        let Some(transfer) = Transfer::match_and_decode(log) else {
            continue;
        };
        let Some(delta) = holder_delta(holder, transfer) else {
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

    fn delta_of(delta: &BalanceDelta) -> (u64, Vec<u8>, BigInt) {
        (delta.ord, delta.token.clone(), BigInt::from_signed_bytes_be(&delta.delta))
    }

    #[test]
    fn creation_block_follows_transfers_from_the_anchor_transaction() {
        let config = base_config();
        let other = [0x55; 20];
        let block = block(
            21452622,
            vec![
                // Before the anchor: inside the seeds, so not counted.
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
        let got: Vec<_> = deltas.iter().map(delta_of).collect();
        assert_eq!(
            got,
            vec![
                (21, USDC.to_vec(), BigInt::from(1_000_000)),
                (22, SUSDS.to_vec(), BigInt::from(-7)),
                (41, USDS.to_vec(), BigInt::from(3)),
            ]
        );
        assert!(deltas
            .iter()
            .all(|d| d.component_id == b"0x1601843c5e9bc251a3272907010afa41fa18347e"));
        assert_eq!(deltas[2].tx.as_ref().unwrap().index, 88);
    }

    #[test]
    fn usdc_follows_the_pocket_and_usds_the_psm() {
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
                ],
            )],
        );
        let got: Vec<_> = balance_deltas(&config, &block, Some(&NEW_POCKET))
            .unwrap()
            .iter()
            .map(delta_of)
            .collect();
        assert_eq!(
            got,
            vec![(2, USDC.to_vec(), BigInt::from(-40)), (3, USDS.to_vec(), BigInt::from(8))]
        );
    }

    #[test]
    fn block_moving_the_pocket_leaves_usdc_to_the_snapshot() {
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
        let got: Vec<_> = balance_deltas(&config, &block, Some(&NEW_POCKET))
            .unwrap()
            .iter()
            .map(delta_of)
            .collect();
        assert_eq!(got, vec![(13, USDS.to_vec(), BigInt::from(-2))]);
    }

    #[test]
    fn nothing_before_the_component_exists() {
        let config = base_config();
        let block =
            block(21452621, vec![tx(hash(6), 0, 0, 9, vec![transfer_log(USDS, USER, PSM, 5, 1)])]);
        assert!(balance_deltas(&config, &block, None)
            .unwrap()
            .is_empty());
    }

    const HOLDER: [u8; 20] = [0x16; 20];

    fn transfer(from: [u8; 20], to: [u8; 20], value: i64) -> Transfer {
        Transfer { from: from.to_vec(), to: to.to_vec(), value: BigInt::from(value) }
    }

    #[test]
    fn transfer_in_credits_and_out_debits_the_holder() {
        assert_eq!(holder_delta(&HOLDER, transfer(USER, HOLDER, 1000)), Some(BigInt::from(1000)));
        assert_eq!(holder_delta(&HOLDER, transfer(HOLDER, USER, 42)), Some(BigInt::from(-42)));
    }

    #[test]
    fn self_unrelated_and_zero_transfers_change_nothing() {
        assert_eq!(holder_delta(&HOLDER, transfer(HOLDER, HOLDER, 1000)), None);
        assert_eq!(holder_delta(&HOLDER, transfer(USER, [0x08; 20], 1000)), None);
        assert_eq!(holder_delta(&HOLDER, transfer(USER, HOLDER, 0)), None);
    }
}
