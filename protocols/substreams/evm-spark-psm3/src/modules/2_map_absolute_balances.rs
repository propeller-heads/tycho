use alloy_primitives::Address;
use anyhow::Result;
use substreams::{
    scalar::BigInt,
    store::{StoreGet, StoreGetRaw},
};
use substreams_ethereum::pb::eth;
use tycho_substreams::{
    abi::erc20::functions::{Allowance, BalanceOf},
    prelude::*,
};

use crate::{
    abi::psm3::events::PocketSet,
    allowance::{approved, AllowanceBlock, ALLOWANCE_TOKEN},
    config::Config,
    encoding::u256_to_bigint,
    modules::store_pocket::{require_pocket, stored_pocket},
    tracking::{tracked_events, Tracking},
};

/// The component's values known as absolute values: its balances, and the pocket's USDC allowance
/// to the PSM under [`ALLOWANCE_TOKEN`]. Each `BalanceDelta.delta` holds the value itself, which
/// `store_component_balances` sets rather than adds. Readme.md, Balances and Component, gives the
/// model. Fails when the params do not parse, the stored pocket is not a 20-byte address, the
/// anchor block lacks the anchor transaction, or no pocket is stored at or after the anchor block
/// (the modules' `initialBlock` is past the anchor); panics when an eth_call fails.
#[substreams::handlers::map]
pub fn map_absolute_balances(
    params: String,
    block: eth::v2::Block,
    pocket_store: StoreGetRaw,
) -> Result<BlockBalanceDeltas> {
    let config = Config::parse(&params)?;
    let pocket = stored_pocket(&config, &pocket_store)?;
    let balance_deltas =
        absolute_values(&config, &block, pocket, usdc_balance_of, usdc_allowance_to_psm)?;
    Ok(BlockBalanceDeltas { balance_deltas })
}

/// The block's absolute values, in ordinal order. `pocket` is the pocket after `block`;
/// `usdc_of` gives an address's USDC balance after `block`, and `allowance_of` its USDC allowance
/// to the PSM after `block`.
///
/// - The anchor transaction's first ordinal carries the three balance seeds.
/// - The block's last tracked `PocketSet` carries the new pocket's USDC balance.
/// - The allowance: in the anchor block or a block with a tracked `PocketSet`, the allowance of the
///   pocket after the block, read once (zero, without a read, when the pocket is the PSM); in any
///   other block while the pocket is not the PSM, each `Approval` the pocket gives the PSM (see
///   [`AllowanceBlock`]).
///
/// Fails when the anchor block lacks the anchor transaction, or when `block` is at or after the
/// anchor block but `pocket` is `None` (see [`require_pocket`]).
pub(crate) fn absolute_values(
    config: &Config,
    block: &eth::v2::Block,
    pocket: Option<Address>,
    usdc_of: impl Fn(&Config, Vec<u8>) -> BigInt,
    allowance_of: impl Fn(&Config, Address) -> BigInt,
) -> Result<Vec<BalanceDelta>> {
    let tracking = Tracking::of(config, block)?;
    if let Tracking::BeforeAnchor = tracking {
        return Ok(vec![]);
    }
    let pocket = require_pocket(config, block, pocket)?;
    let id = config.component_id();
    let entry =
        |ord: u64, tx: &eth::v2::TransactionTrace, token: &[u8], amount: BigInt| BalanceDelta {
            ord,
            tx: Some(tx.into()),
            token: token.to_vec(),
            delta: amount.to_signed_bytes_be(),
            component_id: id.clone().into_bytes(),
        };

    let mut entries = vec![];
    if let Tracking::AnchorBlock(anchor) = tracking {
        for (token, seed) in [
            (&config.usdc, &config.usdc_balance),
            (&config.usds, &config.usds_balance),
            (&config.susds, &config.susds_balance),
        ] {
            entries.push(entry(
                anchor.begin_ordinal,
                anchor,
                token.as_slice(),
                u256_to_bigint(seed),
            ));
        }
    }
    let last_pocket_set = tracked_events::<PocketSet>(block, &config.psm, tracking).last();
    if let Some((view, event)) = &last_pocket_set {
        let usdc = usdc_of(config, event.new_pocket.clone());
        entries.push(entry(
            view.log.ordinal,
            view.receipt.transaction,
            config.usdc.as_slice(),
            usdc,
        ));
    }

    match AllowanceBlock::of(config, tracking, pocket, last_pocket_set.map(|(view, _)| view)) {
        AllowanceBlock::Reset { ordinal, tx, pocket } => {
            let allowance =
                if pocket == config.psm { BigInt::zero() } else { allowance_of(config, pocket) };
            entries.push(entry(ordinal, tx, ALLOWANCE_TOKEN, allowance));
        }
        AllowanceBlock::Events { pocket } => {
            for view in block.logs() {
                if let Some(allowance) = approved(config, pocket, view.log) {
                    entries.push(entry(
                        view.log.ordinal,
                        view.receipt.transaction,
                        ALLOWANCE_TOKEN,
                        allowance,
                    ));
                }
            }
        }
        AllowanceBlock::Unchanged => {}
    }
    Ok(entries)
}

/// `usdc.balanceOf(owner)` after the current block, by eth_call. Panics when the call reverts or
/// its output does not decode, which FiatToken's plain `balanceOf` view never does.
fn usdc_balance_of(config: &Config, owner: Vec<u8>) -> BigInt {
    let call = BalanceOf { owner };
    call.call(config.usdc.to_vec())
        .unwrap_or_else(|| panic!("USDC balanceOf(0x{}) eth_call failed", hex::encode(&call.owner)))
}

/// `usdc.allowance(owner, psm)` after the current block, by eth_call. Panics when the call
/// reverts or its output does not decode, which FiatToken's plain `allowance` view never does.
fn usdc_allowance_to_psm(config: &Config, owner: Address) -> BigInt {
    let call = allowance_to_psm(config, owner);
    call.call(config.usdc.to_vec())
        .unwrap_or_else(|| {
            panic!("USDC allowance(0x{}, PSM) eth_call failed", hex::encode(&call.owner))
        })
}

/// The `allowance(owner, psm)` call.
fn allowance_to_psm(config: &Config, owner: Address) -> Allowance {
    Allowance { owner: owner.to_vec(), spender: config.psm.to_vec() }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use alloy_primitives::U256;
    use rstest::rstest;
    use substreams::hex;
    use substreams_ethereum::pb::eth::v2::Log;

    use super::*;
    use crate::testing::*;

    fn fake_usdc_of(config: &Config, owner: Vec<u8>) -> BigInt {
        assert_eq!(owner, NEW_POCKET, "usdc_of reads the new pocket");
        assert_eq!(config.usdc, Address::from(USDC));
        BigInt::from(123_456)
    }

    fn no_allowance_call(_: &Config, owner: Address) -> BigInt {
        panic!("unexpected allowance eth_call for {owner}")
    }

    /// An allowance read that returns 777 for `NEW_POCKET` and counts its calls.
    fn counted_allowance(calls: &Cell<u32>) -> impl Fn(&Config, Address) -> BigInt + '_ {
        move |config, owner| {
            assert_eq!(owner, Address::from(NEW_POCKET), "the allowance of the pocket");
            assert_eq!(config.usdc, Address::from(USDC));
            calls.set(calls.get() + 1);
            BigInt::from(777)
        }
    }

    fn psm() -> Option<Address> {
        Some(Address::from(PSM))
    }

    fn new_pocket() -> Option<Address> {
        Some(Address::from(NEW_POCKET))
    }

    /// Each entry as `(ord, token, amount, tx index)`, after checking it is the Base PSM's.
    fn summary(entries: &[BalanceDelta]) -> Vec<(u64, Vec<u8>, BigInt, u64)> {
        entries
            .iter()
            .map(|b| {
                assert_eq!(b.component_id, b"0x1601843c5e9bc251a3272907010afa41fa18347e");
                (
                    b.ord,
                    b.token.clone(),
                    BigInt::from_signed_bytes_be(&b.delta),
                    b.tx.as_ref().unwrap().index,
                )
            })
            .collect()
    }

    #[test]
    fn test_anchor_transaction_carries_the_seeds_and_a_zero_allowance() {
        let mut config = base_config();
        config.usdc_balance = U256::from(11u64);
        config.usds_balance = U256::from(22u64);
        config.susds_balance = U256::from(33u64);
        let creation = block(
            21452622,
            vec![tx(hash(1), 2, 10, 19, vec![]), tx(CREATION_TX, 87, 20, 39, vec![])],
        );
        let entries =
            absolute_values(&config, &creation, psm(), fake_usdc_of, no_allowance_call).unwrap();
        assert_eq!(
            summary(&entries),
            vec![
                (20, USDC.to_vec(), BigInt::from(11), 87),
                (20, USDS.to_vec(), BigInt::from(22), 87),
                (20, SUSDS.to_vec(), BigInt::from(33), 87),
                // Zero while the pocket is the PSM, without a read.
                (20, ALLOWANCE_TOKEN.to_vec(), BigInt::from(0), 87),
            ]
        );
    }

    /// An anchor with an external pocket reads its allowance once, and the block's allowance
    /// events, before the anchor transaction or in it, change nothing.
    #[test]
    fn test_anchor_with_an_external_pocket_reads_its_allowance() {
        let mut config = base_config();
        config.pocket = NEW_POCKET.into();
        let creation = block(
            21452622,
            vec![
                tx(hash(1), 2, 10, 19, vec![approval_log(USDC, NEW_POCKET, PSM, 5, 11)]),
                tx(
                    CREATION_TX,
                    87,
                    20,
                    39,
                    vec![
                        approval_log(USDC, NEW_POCKET, PSM, 6, 21),
                        withdraw_log(USDC, USER, USER, 1, 22),
                    ],
                ),
            ],
        );
        let calls = Cell::new(0);
        let entries = absolute_values(
            &config,
            &creation,
            new_pocket(),
            fake_usdc_of,
            counted_allowance(&calls),
        )
        .unwrap();
        assert_eq!(summary(&entries)[3], (20, ALLOWANCE_TOKEN.to_vec(), BigInt::from(777), 87));
        assert_eq!(entries.len(), 4);
        assert_eq!(calls.get(), 1);
    }

    /// The last `PocketSet` sets the new pocket's USDC balance and its allowance, read once after
    /// the block; the block's allowance events change nothing.
    #[test]
    fn test_last_pocket_set_sets_the_new_pockets_usdc_and_allowance() {
        let config = base_config();
        let middle = [0x33; 20];
        let later = block(
            30_000_000,
            vec![
                tx(
                    hash(2),
                    0,
                    0,
                    9,
                    vec![
                        pocket_set_log(PSM, middle, 900, 4),
                        approval_log(USDC, middle, PSM, 5, 5),
                    ],
                ),
                tx(
                    hash(3),
                    5,
                    10,
                    19,
                    vec![
                        pocket_set_log(middle, NEW_POCKET, 900, 12),
                        approval_log(USDC, NEW_POCKET, PSM, 6, 13),
                    ],
                ),
            ],
        );
        let calls = Cell::new(0);
        let entries =
            absolute_values(&config, &later, new_pocket(), fake_usdc_of, counted_allowance(&calls))
                .unwrap();
        assert_eq!(
            summary(&entries),
            vec![
                (12, USDC.to_vec(), BigInt::from(123_456), 5),
                (12, ALLOWANCE_TOKEN.to_vec(), BigInt::from(777), 5),
            ]
        );
        assert_eq!(calls.get(), 1);
    }

    /// A pocket set back to the PSM sets the allowance to zero, without a read.
    #[test]
    fn test_pocket_set_back_to_the_psm_zeroes_the_allowance() {
        let config = base_config();
        let later = block(
            30_000_000,
            vec![tx(hash(5), 2, 10, 19, vec![pocket_set_log(NEW_POCKET, PSM, 900, 12)])],
        );
        let usdc_of_psm = |_: &Config, owner: Vec<u8>| {
            assert_eq!(owner, PSM);
            BigInt::from(900)
        };
        let entries =
            absolute_values(&config, &later, psm(), usdc_of_psm, no_allowance_call).unwrap();
        assert_eq!(
            summary(&entries),
            vec![
                (12, USDC.to_vec(), BigInt::from(900), 2),
                (12, ALLOWANCE_TOKEN.to_vec(), BigInt::from(0), 2),
            ]
        );
    }

    /// While the pocket is not the PSM, each `Approval` it gives the PSM sets the allowance, at
    /// its log, with no read; other approvals set nothing.
    #[test]
    fn test_pocket_approvals_to_the_psm_set_the_allowance() {
        let config = base_config();
        let later = block(
            30_000_000,
            vec![
                tx(
                    hash(5),
                    1,
                    10,
                    19,
                    vec![
                        approval_log(USDC, NEW_POCKET, PSM, 500, 11),
                        approval_log(USDC, USER, PSM, 1, 12),
                        approval_log(USDC, NEW_POCKET, USER, 2, 13),
                        approval_log(USDS, NEW_POCKET, PSM, 3, 14),
                    ],
                ),
                tx(hash(6), 4, 20, 29, vec![approval_log(USDC, NEW_POCKET, PSM, 0, 21)]),
            ],
        );
        let entries =
            absolute_values(&config, &later, new_pocket(), fake_usdc_of, no_allowance_call)
                .unwrap();
        assert_eq!(
            summary(&entries),
            vec![
                (11, ALLOWANCE_TOKEN.to_vec(), BigInt::from(500), 1),
                (21, ALLOWANCE_TOKEN.to_vec(), BigInt::from(0), 4),
            ]
        );
    }

    /// While the pocket is the PSM, no log sets the allowance and nothing is read.
    #[test]
    fn test_no_allowance_while_the_pocket_is_the_psm() {
        let config = base_config();
        let later = block(
            30_000_000,
            vec![tx(
                hash(5),
                3,
                10,
                19,
                vec![
                    approval_log(USDC, PSM, USER, 5, 11),
                    approval_log(USDC, NEW_POCKET, PSM, 5, 12),
                ],
            )],
        );
        assert!(absolute_values(&config, &later, psm(), fake_usdc_of, no_allowance_call)
            .unwrap()
            .is_empty());
    }

    #[rstest]
    #[case::pocket_set_from_another_contract(
        30_000_000,
        pocket_set_log_from(USER, PSM, NEW_POCKET, 900, 4)
    )]
    #[case::pocket_set_before_the_anchor(21452621, pocket_set_log(PSM, NEW_POCKET, 9, 4))]
    #[case::approval_before_the_anchor(21452621, approval_log(USDC, NEW_POCKET, PSM, 9, 4))]
    fn test_untracked_logs_set_nothing(#[case] number: u64, #[case] log: Log) {
        let config = base_config();
        let input = block(number, vec![tx(hash(2), 0, 0, 9, vec![log])]);
        assert!(absolute_values(&config, &input, psm(), fake_usdc_of, no_allowance_call)
            .unwrap()
            .is_empty());
    }

    #[test]
    fn test_missing_pocket_after_the_anchor_is_an_error() {
        let err = absolute_values(
            &base_config(),
            &block(21452700, vec![]),
            None,
            fake_usdc_of,
            no_allowance_call,
        )
        .unwrap_err();
        assert_eq!(
            err.to_string(),
            "no pocket recorded at block 21452700: the modules' initialBlock must be the anchor \
             block 21452622"
        );
    }

    /// The eth_call asks USDC's `allowance(owner, spender)` (selector 0xdd62ed3e) with the pocket
    /// as owner and the PSM as spender.
    #[test]
    fn test_the_allowance_call_names_the_pocket_then_the_psm() {
        let encoded = allowance_to_psm(&base_config(), Address::from(NEW_POCKET)).encode();
        let mut expected = hex!("dd62ed3e").to_vec();
        expected.extend([0u8; 12]);
        expected.extend(NEW_POCKET);
        expected.extend([0u8; 12]);
        expected.extend(PSM);
        assert_eq!(encoded, expected);
    }
}
