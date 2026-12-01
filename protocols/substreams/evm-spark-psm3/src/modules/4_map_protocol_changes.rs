use std::{collections::HashMap, str::FromStr};

use alloy_primitives::Address;
use anyhow::{anyhow, Context, Result};
use itertools::Itertools;
use substreams::{
    pb::substreams::StoreDeltas,
    scalar::BigInt,
    store::{StoreGet, StoreGetRaw},
};
use substreams_ethereum::pb::eth;
use tycho_substreams::{
    abi::erc20::{
        events::{Approval, Transfer},
        functions::Allowance,
    },
    prelude::*,
};

use crate::{
    abi::{psm3::events::PocketSet, ssr_oracle::events::SetSusdsData},
    config::Config,
    encoding::{u256_to_bigint, uint_bytes},
    modules::{
        store_component_balances::parse_balance_key,
        store_pocket::{require_pocket, stored_pocket},
    },
    tracking::{tracked_events, Tracking},
};

/// The state attribute holding USDC `allowance(pocket, PSM)` while the pocket is not the PSM.
const USDC_POCKET_ALLOWANCE: &str = "usdc_pocket_allowance";

/// The block's `BlockChanges`: the component with its seeded attributes, the oracle and pocket
/// updates, the pocket's USDC allowance to the PSM, and the absolute balances. Readme.md,
/// Component, lists the attributes. Fails when the params do not parse, the stored pocket is not a
/// 20-byte address, the anchor block lacks the anchor transaction, no pocket is stored at or after
/// the anchor block, a created component has no transaction, a balance entry has no transaction,
/// a store delta has no entry at its ordinal, or a store delta does not parse; panics when the
/// eth_call for the allowance reverts or its output does not decode.
#[substreams::handlers::map]
pub fn map_protocol_changes(
    params: String,
    block: eth::v2::Block,
    components: BlockTransactionProtocolComponents,
    balance_store: StoreDeltas,
    deltas: BlockBalanceDeltas,
    absolutes: BlockBalanceDeltas,
    pocket_store: StoreGetRaw,
) -> Result<BlockChanges> {
    let config = Config::parse(&params)?;
    let pocket = stored_pocket(&config, &pocket_store)?;
    let changes = protocol_changes(
        &config,
        &block,
        components,
        balance_store,
        deltas
            .balance_deltas
            .into_iter()
            .chain(absolutes.balance_deltas),
        pocket,
        usdc_allowance_to_psm,
    )?;
    Ok(BlockChanges { block: Some((&block).into()), changes, storage_changes: vec![] })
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

/// The block's transaction changes, ordered by transaction index. `balance_entries` are the
/// entries `store_component_balances` applied in this block; they give each of its store deltas
/// a transaction. `pocket` is the pocket after `block`, and `allowance_of(config, pocket)` its
/// USDC allowance to the PSM after `block` (see [`allowance_update`] for when it is read). Fails
/// when the anchor block lacks the anchor transaction, `pocket` is `None` at or after the anchor
/// block (the modules' `initialBlock` is past the anchor), a created component has no
/// transaction, a balance entry has no transaction, a store delta has no entry at its ordinal, or
/// a store delta does not parse (see [`balance_change`]).
fn protocol_changes(
    config: &Config,
    block: &eth::v2::Block,
    components: BlockTransactionProtocolComponents,
    balance_store: StoreDeltas,
    balance_entries: impl Iterator<Item = BalanceDelta>,
    pocket: Option<Address>,
    allowance_of: impl Fn(&Config, Address) -> BigInt,
) -> Result<Vec<TransactionChanges>> {
    let mut builders: HashMap<u64, TransactionChangesBuilder> = HashMap::new();
    let tracking = Tracking::of(config, block)?;
    // Nothing is tracked before the anchor transaction, so no pocket is needed there.
    let pocket = match tracking {
        Tracking::BeforeAnchor => None,
        _ => Some(require_pocket(config, block, pocket)?),
    };
    // The pocket's allowance after the block, read at most once a block, and only when an
    // attribute needs it: zero while the pocket is the PSM, without a call.
    let mut allowance: Option<BigInt> = None;
    let mut allowance_after_block = || -> Result<BigInt> {
        let pocket = pocket.context("a component created before the anchor transaction")?;
        Ok(allowance
            .get_or_insert_with(|| {
                if pocket == config.psm {
                    BigInt::zero()
                } else {
                    allowance_of(config, pocket)
                }
            })
            .clone())
    };

    for tx_components in components.tx_components {
        let tx = tx_components
            .tx
            .context("component creation without its transaction")?;
        let b = builder(&mut builders, &tx);
        for component in tx_components.components {
            b.add_protocol_component(&component);
            let mut attributes = oracle_attributes(
                [&config.ssr, &config.chi, &config.rho].map(u256_to_bigint),
                ChangeType::Creation,
            );
            attributes.push(pocket_attribute(config.pocket.to_vec(), ChangeType::Creation));
            let value = allowance_after_block()?;
            attributes.push(attribute(
                USDC_POCKET_ALLOWANCE,
                uint_bytes(&value),
                ChangeType::Creation,
            ));
            b.add_entity_change(&EntityChanges { component_id: component.id, attributes });
        }
    }

    let id = config.component_id();
    for (view, SetSusdsData { next_data: (ssr, chi, rho) }) in
        tracked_events::<SetSusdsData>(block, &config.oracle, tracking)
    {
        builder(&mut builders, &view.receipt.transaction.into()).add_entity_change(
            &EntityChanges {
                component_id: id.clone(),
                attributes: oracle_attributes([ssr, chi, rho], ChangeType::Update),
            },
        );
    }
    for (view, event) in tracked_events::<PocketSet>(block, &config.psm, tracking) {
        builder(&mut builders, &view.receipt.transaction.into()).add_entity_change(
            &EntityChanges {
                component_id: id.clone(),
                attributes: vec![pocket_attribute(event.new_pocket, ChangeType::Update)],
            },
        );
    }

    if let Some(tx) = pocket.and_then(|pocket| allowance_update(config, block, tracking, pocket)) {
        let value = allowance_after_block()?;
        builder(&mut builders, &tx).add_entity_change(&EntityChanges {
            component_id: id.clone(),
            attributes: vec![attribute(
                USDC_POCKET_ALLOWANCE,
                uint_bytes(&value),
                ChangeType::Update,
            )],
        });
    }

    let tx_by_ordinal: HashMap<u64, Transaction> = balance_entries
        .map(|entry| {
            let tx = entry.tx.with_context(|| {
                format!("balance entry at ordinal {} without its transaction", entry.ord)
            })?;
            Ok((entry.ord, tx))
        })
        .collect::<Result<_>>()?;
    for delta in balance_store.deltas {
        let tx = tx_by_ordinal
            .get(&delta.ordinal)
            .ok_or_else(|| {
                anyhow!("no balance entry at ordinal {} for {}", delta.ordinal, delta.key)
            })?;
        let change = balance_change(&delta.key, &delta.new_value)?;
        builder(&mut builders, tx).add_balance_change(&change);
    }

    Ok(builders
        .into_iter()
        .sorted_unstable_by_key(|(index, _)| *index)
        .filter_map(|(_, b)| b.build())
        .collect())
}

/// The transaction to file the block's `usdc_pocket_allowance` update under, or `None` when the
/// block leaves the attribute as it was: the transaction of the block's last tracked trigger.
/// `pocket` is the pocket after `block`.
///
/// The attribute is USDC `allowance(pocket, PSM)` after the block while the pocket is not the
/// PSM, and zero while it is: the PSM pays its own USDC with `transfer`, which no allowance
/// bounds. The triggers are a `PocketSet` (to the new pocket's allowance, or to zero for a pocket
/// set back to the PSM) and, while the pocket is not the PSM, a USDC log that can change the
/// allowance: an `Approval` the pocket owns, or a `Transfer` from the pocket, which `transferFrom`
/// logs as it spends the allowance (a `transferFrom` to the pocket itself spends it without
/// moving its balance). Readme.md, Component, lists the writers these cover.
fn allowance_update(
    config: &Config,
    block: &eth::v2::Block,
    tracking: Tracking,
    pocket: Address,
) -> Option<Transaction> {
    block
        .logs()
        .filter(|view| tracking.covers(view.log.ordinal) && triggers(config, pocket, view.log))
        .last()
        .map(|view| view.receipt.transaction.into())
}

/// Whether `log` can change the pocket's USDC allowance to the PSM (see [`allowance_update`]).
fn triggers(config: &Config, pocket: Address, log: &eth::v2::Log) -> bool {
    if log.address == config.psm.as_slice() {
        return PocketSet::match_log(log);
    }
    if log.address != config.usdc.as_slice() || pocket == config.psm {
        return false;
    }
    // `Transfer` and `Approval` both index the owner, the pocket here, first.
    let Some(owner) = log.topics.get(1) else {
        return false;
    };
    owner.as_slice() == pocket.into_word().as_slice() &&
        (Transfer::match_log(log) || Approval::match_log(log))
}

/// The balance a `store_component_balances` delta leaves. `store_value` is the `set_sum` store's
/// `<set|sum>:<decimal>`. A negative balance means a transfer the package missed. This function
/// emits it as zero, as `tycho_substreams::balances::aggregate_balances_changes` does, and logs
/// it. Fails when the value is not UTF-8, has no `:`, or its amount is not a decimal integer, or
/// when [`parse_balance_key`] fails on the key.
fn balance_change(store_key: &str, store_value: &[u8]) -> Result<BalanceChange> {
    let value = std::str::from_utf8(store_value)
        .map_err(|_not_utf8| anyhow!("balance store value of {store_key} is not UTF-8"))?;
    let (_, amount) = value
        .split_once(':')
        .ok_or_else(|| anyhow!("balance store value {value} has no `:` after its policy"))?;
    let amount = BigInt::from_str(amount).map_err(|_not_decimal| {
        anyhow!("balance store value {value}: amount is not a decimal integer")
    })?;
    let amount = if amount < BigInt::zero() {
        substreams::log::info!("negative balance {} for {}, emitted as zero", amount, store_key);
        BigInt::zero()
    } else {
        amount
    };
    let (component_id, token) = parse_balance_key(store_key)?;
    Ok(BalanceChange {
        token,
        balance: uint_bytes(&amount),
        component_id: component_id.as_bytes().to_vec(),
    })
}

/// The oracle's `SUSDSData` fields `[ssr, chi, rho]` as the `ssr`, `chi` and `rho` attributes.
fn oracle_attributes([ssr, chi, rho]: [BigInt; 3], change: ChangeType) -> Vec<Attribute> {
    vec![
        attribute("ssr", uint_bytes(&ssr), change),
        attribute("chi", uint_bytes(&chi), change),
        attribute("rho", uint_bytes(&rho), change),
    ]
}

/// The PSM's pocket address as the `pocket` attribute.
fn pocket_attribute(pocket: Vec<u8>, change: ChangeType) -> Attribute {
    attribute("pocket", pocket, change)
}

fn builder<'a>(
    builders: &'a mut HashMap<u64, TransactionChangesBuilder>,
    tx: &Transaction,
) -> &'a mut TransactionChangesBuilder {
    builders
        .entry(tx.index)
        .or_insert_with(|| TransactionChangesBuilder::new(tx))
}

fn attribute(name: &str, value: Vec<u8>, change: ChangeType) -> Attribute {
    Attribute { name: name.to_owned(), value, change: change.into() }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use rstest::rstest;
    use substreams::{hex, pb::substreams::StoreDelta};
    use substreams_ethereum::pb::eth::v2::Log;

    use super::*;
    use crate::{modules::store_component_balances::balance_key, testing::*};

    const ID: &str = "0x1601843c5e9bc251a3272907010afa41fa18347e";
    const UPDATE: i32 = ChangeType::Update as i32;

    fn psm() -> Option<Address> {
        Some(Address::from(PSM))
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

    /// The changes of `block` with no components created and no balances moved, the pocket after
    /// it `pocket` and its allowance read by `allowance_of`.
    fn changes_for(
        block: &eth::v2::Block,
        pocket: Option<Address>,
        allowance_of: impl Fn(&Config, Address) -> BigInt,
    ) -> Result<Vec<TransactionChanges>> {
        protocol_changes(
            &base_config(),
            block,
            Default::default(),
            Default::default(),
            std::iter::empty(),
            pocket,
            allowance_of,
        )
    }

    /// The `usdc_pocket_allowance` attributes of `changes`, as (transaction index, value).
    fn allowance_updates(changes: &[TransactionChanges]) -> Vec<(u64, Vec<u8>)> {
        changes
            .iter()
            .flat_map(|change| {
                change
                    .entity_changes
                    .iter()
                    .flat_map(|ec| ec.attributes.iter())
                    .filter(|a| a.name == USDC_POCKET_ALLOWANCE)
                    .map(|a| (change.tx.as_ref().unwrap().index, a.value.clone()))
            })
            .collect()
    }

    fn store_delta(ordinal: u64, token: [u8; 20], value: &str) -> StoreDelta {
        StoreDelta {
            ordinal,
            key: balance_key(ID, &token),
            new_value: value.as_bytes().to_vec(),
            ..Default::default()
        }
    }

    fn entry(ord: u64, index: u32) -> BalanceDelta {
        BalanceDelta {
            ord,
            tx: Some(Transaction { index: index.into(), ..Default::default() }),
            ..Default::default()
        }
    }

    fn created_psm(tx: Option<Transaction>) -> BlockTransactionProtocolComponents {
        BlockTransactionProtocolComponents {
            tx_components: vec![TransactionProtocolComponents {
                tx,
                components: vec![ProtocolComponent::new(ID)],
            }],
        }
    }

    fn attributes(changes: &TransactionChanges) -> Vec<(String, Vec<u8>, i32)> {
        changes
            .entity_changes
            .iter()
            .flat_map(|ec| ec.attributes.iter())
            .map(|a| (a.name.clone(), a.value.clone(), a.change))
            .sorted()
            .collect()
    }

    fn balances(changes: &TransactionChanges) -> Vec<(Vec<u8>, Vec<u8>)> {
        changes
            .balance_changes
            .iter()
            .map(|b| (b.token.clone(), b.balance.clone()))
            .sorted()
            .collect()
    }

    #[test]
    fn test_creation_emits_the_component_with_its_seeds() {
        let config = base_config();
        let creation = block(21452622, vec![tx(CREATION_TX, 87, 20, 39, vec![])]);
        let store = StoreDeltas {
            deltas: vec![
                store_delta(20, USDC, "set:11"),
                store_delta(20, USDS, "set:22"),
                store_delta(20, SUSDS, "set:33"),
            ],
        };
        let anchor = Some(Transaction { index: 87, ..Default::default() });
        let changes = protocol_changes(
            &config,
            &creation,
            created_psm(anchor),
            store,
            [entry(20, 87)].into_iter(),
            psm(),
            no_allowance_call,
        )
        .unwrap();
        assert_eq!(changes.len(), 1);
        assert_eq!(changes[0].component_changes.len(), 1);
        assert_eq!(changes[0].component_changes[0].id, ID);
        let creation_change = ChangeType::Creation as i32;
        // Seeds: 1000000001996917783620820123 = 0x033b2e3cbb86fa61ca611c9b,
        // 1005758693910085918655622446 = 0x033ff1b00bf2e3689501ad2e, 1729514699 = 0x67164ccb.
        assert_eq!(
            attributes(&changes[0]),
            vec![
                ("chi".into(), hex!("033ff1b00bf2e3689501ad2e").to_vec(), creation_change),
                ("pocket".into(), PSM.to_vec(), creation_change),
                ("rho".into(), hex!("67164ccb").to_vec(), creation_change),
                ("ssr".into(), hex!("033b2e3cbb86fa61ca611c9b").to_vec(), creation_change),
                // Zero while the pocket is the PSM, read without a call.
                ("usdc_pocket_allowance".into(), vec![0], creation_change),
            ]
        );
        let expected: Vec<_> =
            vec![(USDC.to_vec(), vec![11]), (USDS.to_vec(), vec![22]), (SUSDS.to_vec(), vec![33])]
                .into_iter()
                .sorted()
                .collect();
        assert_eq!(balances(&changes[0]), expected);
    }

    #[test]
    fn test_oracle_update_sets_the_whole_triple() {
        // The SetSUSDSData of Base tx 0x551fdd26…d689d (block 28017850). Its fields equal
        // getSUSDSData() at that block: 1000000001395766281313196627,
        // 1044909862541734816608955747 and 1742824835.
        let log = set_susds_data_log(
            ORACLE,
            0x033b2e3cb32f424693241a53,
            0x0360544526a5928bbf482d63,
            0x67e16583,
            5,
        );
        // The same event from another contract is not the oracle's.
        let forged = set_susds_data_log(USER, 1, 2, 3, 6);
        let update = block(28017850, vec![tx(hash(9), 4, 0, 9, vec![log, forged])]);
        let changes = changes_for(&update, psm(), no_allowance_call).unwrap();
        assert_eq!(changes.len(), 1);
        assert_eq!(changes[0].tx.as_ref().unwrap().index, 4);
        let update_change = ChangeType::Update as i32;
        assert_eq!(
            attributes(&changes[0]),
            vec![
                ("chi".into(), hex!("0360544526a5928bbf482d63").to_vec(), update_change),
                ("rho".into(), hex!("67e16583").to_vec(), update_change),
                ("ssr".into(), hex!("033b2e3cb32f424693241a53").to_vec(), update_change),
            ]
        );
    }

    #[test]
    fn test_pocket_set_updates_the_pocket_attribute() {
        let config = base_config();
        let later = block(
            30_000_000,
            vec![tx(hash(5), 1, 10, 19, vec![pocket_set_log(PSM, NEW_POCKET, 900, 12)])],
        );
        let store = StoreDeltas { deltas: vec![store_delta(12, USDC, "set:123456")] };
        let calls = Cell::new(0);
        let changes = protocol_changes(
            &config,
            &later,
            Default::default(),
            store,
            [entry(12, 1)].into_iter(),
            Some(Address::from(NEW_POCKET)),
            counted_allowance(&calls),
        )
        .unwrap();
        assert_eq!(changes.len(), 1);
        // 777 = 0x0309, the new pocket's allowance read after the block.
        assert_eq!(
            attributes(&changes[0]),
            vec![
                ("pocket".into(), NEW_POCKET.to_vec(), UPDATE),
                ("usdc_pocket_allowance".into(), hex!("0309").to_vec(), UPDATE),
            ]
        );
        assert_eq!(calls.get(), 1);
        // 123456 = 0x01e240
        assert_eq!(balances(&changes[0]), vec![(USDC.to_vec(), hex!("01e240").to_vec())]);
    }

    #[test]
    fn test_events_before_the_anchor_are_ignored() {
        let earlier = block(
            21452621,
            vec![tx(
                hash(5),
                1,
                10,
                19,
                vec![
                    set_susds_data_log(ORACLE, 1, 2, 3, 11),
                    pocket_set_log(PSM, NEW_POCKET, 9, 12),
                ],
            )],
        );
        let changes = changes_for(&earlier, None, no_allowance_call).unwrap();
        assert!(changes.is_empty());
    }

    /// While the pocket is not the PSM, a USDC `Transfer` from it, a transfer to itself (which
    /// spends the allowance without moving the balance) included, or an `Approval` it owns,
    /// updates the allowance to its value after the block, under that transaction.
    #[rstest]
    #[case::transfer_out(transfer_log(USDC, NEW_POCKET, USER, 5, 11))]
    #[case::self_transfer(transfer_log(USDC, NEW_POCKET, NEW_POCKET, 5, 11))]
    #[case::approval(approval_log(USDC, NEW_POCKET, PSM, 5, 11))]
    fn test_a_pocket_usdc_event_updates_the_allowance(#[case] log: Log) {
        let later = block(30_000_000, vec![tx(hash(5), 3, 10, 19, vec![log])]);
        let calls = Cell::new(0);
        let changes =
            changes_for(&later, Some(Address::from(NEW_POCKET)), counted_allowance(&calls))
                .unwrap();
        assert_eq!(allowance_updates(&changes), vec![(3, hex!("0309").to_vec())]);
        assert_eq!(calls.get(), 1);
    }

    /// Logs that cannot change the pocket's allowance leave the attribute alone: a USDC transfer
    /// between others, a USDC transfer to the pocket, a USDC approval by another owner, a USDC
    /// approval to the pocket, a USDC log with too few topics to name an owner, and a pocket
    /// event of another token.
    #[test]
    fn test_logs_that_cannot_change_the_allowance_leave_it() {
        let mut short = transfer_log(USDC, NEW_POCKET, USER, 5, 16);
        short.topics.truncate(1);
        let later = block(
            30_000_000,
            vec![tx(
                hash(5),
                3,
                10,
                19,
                vec![
                    transfer_log(USDC, USER, PSM, 5, 11),
                    transfer_log(USDC, USER, NEW_POCKET, 5, 12),
                    approval_log(USDC, USER, PSM, 5, 13),
                    approval_log(USDC, USER, NEW_POCKET, 5, 14),
                    transfer_log(USDS, NEW_POCKET, USER, 5, 15),
                    short,
                ],
            )],
        );
        let changes =
            changes_for(&later, Some(Address::from(NEW_POCKET)), no_allowance_call).unwrap();
        assert!(allowance_updates(&changes).is_empty());
    }

    /// In the anchor block, a pocket event before the anchor transaction is untracked: only the
    /// creation reads the allowance.
    #[test]
    fn test_a_trigger_before_the_anchor_transaction_is_ignored() {
        let creation = block(
            21452622,
            vec![
                tx(hash(1), 2, 10, 19, vec![transfer_log(USDC, NEW_POCKET, USER, 5, 11)]),
                tx(CREATION_TX, 87, 20, 39, vec![]),
            ],
        );
        let calls = Cell::new(0);
        let changes = protocol_changes(
            &base_config(),
            &creation,
            created_psm(Some(Transaction { index: 87, ..Default::default() })),
            Default::default(),
            std::iter::empty(),
            Some(Address::from(NEW_POCKET)),
            counted_allowance(&calls),
        )
        .unwrap();
        assert_eq!(allowance_updates(&changes), vec![(87, hex!("0309").to_vec())]);
        assert_eq!(calls.get(), 1);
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

    /// While the pocket is the PSM, its own USDC events make no call and no update.
    #[test]
    fn test_no_allowance_call_while_the_pocket_is_the_psm() {
        let later = block(
            30_000_000,
            vec![tx(
                hash(5),
                3,
                10,
                19,
                vec![
                    transfer_log(USDC, PSM, USER, 5, 11),
                    transfer_log(USDC, USER, PSM, 5, 12),
                    approval_log(USDC, PSM, USER, 5, 13),
                ],
            )],
        );
        let changes = changes_for(&later, psm(), no_allowance_call).unwrap();
        assert!(allowance_updates(&changes).is_empty());
    }

    /// A pocket set back to the PSM sets the allowance to zero, without a call.
    #[test]
    fn test_pocket_set_back_to_the_psm_zeroes_the_allowance() {
        let config = base_config();
        let later = block(
            30_000_000,
            vec![tx(hash(5), 2, 10, 19, vec![pocket_set_log(NEW_POCKET, PSM, 900, 12)])],
        );
        let store = StoreDeltas { deltas: vec![store_delta(12, USDC, "set:900")] };
        let changes = protocol_changes(
            &config,
            &later,
            Default::default(),
            store,
            [entry(12, 2)].into_iter(),
            psm(),
            no_allowance_call,
        )
        .unwrap();
        assert_eq!(allowance_updates(&changes), vec![(2, vec![0])]);
    }

    /// Several triggers in one block make one call, filed under the last trigger's transaction.
    #[test]
    fn test_several_triggers_make_one_call() {
        let later = block(
            30_000_000,
            vec![
                tx(hash(5), 1, 10, 19, vec![transfer_log(USDC, NEW_POCKET, USER, 5, 11)]),
                tx(hash(6), 4, 20, 29, vec![approval_log(USDC, NEW_POCKET, PSM, 9, 21)]),
                tx(hash(7), 6, 30, 39, vec![transfer_log(USDC, USER, USER, 5, 31)]),
            ],
        );
        let calls = Cell::new(0);
        let changes =
            changes_for(&later, Some(Address::from(NEW_POCKET)), counted_allowance(&calls))
                .unwrap();
        assert_eq!(allowance_updates(&changes), vec![(4, hex!("0309").to_vec())]);
        assert_eq!(calls.get(), 1);
    }

    /// A component created with an external pocket reads its allowance at creation.
    #[test]
    fn test_creation_with_an_external_pocket_reads_its_allowance() {
        let config = base_config();
        let creation = block(21452622, vec![tx(CREATION_TX, 87, 20, 39, vec![])]);
        let calls = Cell::new(0);
        let changes = protocol_changes(
            &config,
            &creation,
            created_psm(Some(Transaction { index: 87, ..Default::default() })),
            Default::default(),
            std::iter::empty(),
            Some(Address::from(NEW_POCKET)),
            counted_allowance(&calls),
        )
        .unwrap();
        assert_eq!(allowance_updates(&changes), vec![(87, hex!("0309").to_vec())]);
        assert_eq!(calls.get(), 1);
    }

    /// At or after the anchor block a missing pocket means the modules started past the anchor.
    #[test]
    fn test_missing_pocket_after_the_anchor_is_an_error() {
        let config = base_config();
        let err = protocol_changes(
            &config,
            &block(30_000_000, vec![]),
            Default::default(),
            Default::default(),
            std::iter::empty(),
            None,
            no_allowance_call,
        )
        .unwrap_err();
        assert_eq!(
            err.to_string(),
            "no pocket recorded at block 30000000: the modules' initialBlock must be the anchor \
             block 21452622"
        );
    }

    #[test]
    fn test_component_without_transaction_is_an_error() {
        let config = base_config();
        let creation = block(21452622, vec![tx(CREATION_TX, 87, 20, 39, vec![])]);
        let err = protocol_changes(
            &config,
            &creation,
            created_psm(None),
            Default::default(),
            std::iter::empty(),
            psm(),
            no_allowance_call,
        )
        .unwrap_err();
        assert_eq!(err.to_string(), "component creation without its transaction");
    }

    #[test]
    fn test_store_delta_without_balance_entry_is_an_error() {
        let config = base_config();
        let store = StoreDeltas { deltas: vec![store_delta(12, USDC, "sum:5")] };
        let err = protocol_changes(
            &config,
            &block(30_000_000, vec![]),
            Default::default(),
            store,
            [entry(11, 1)].into_iter(),
            psm(),
            no_allowance_call,
        )
        .unwrap_err();
        assert_eq!(
            err.to_string(),
            "no balance entry at ordinal 12 for \
             0x1601843c5e9bc251a3272907010afa41fa18347e:833589fcd6edb6e08f4c7c32d4f71b54bda02913"
        );
    }

    #[test]
    fn test_balance_entry_without_transaction_is_an_error() {
        let config = base_config();
        let untransacted = BalanceDelta { ord: 7, tx: None, ..Default::default() };
        let err = protocol_changes(
            &config,
            &block(30_000_000, vec![]),
            Default::default(),
            Default::default(),
            [untransacted].into_iter(),
            psm(),
            no_allowance_call,
        )
        .unwrap_err();
        assert_eq!(err.to_string(), "balance entry at ordinal 7 without its transaction");
    }

    #[test]
    fn test_balance_change_parses_the_store_value() {
        let key = balance_key(ID, &USDS);
        let change = balance_change(&key, b"sum:1000000000000000000000").unwrap();
        assert_eq!(change.component_id, ID.as_bytes());
        assert_eq!(change.token, USDS.to_vec());
        // 10^21 = 0x3635c9adc5dea00000
        assert_eq!(change.balance, hex!("3635c9adc5dea00000").to_vec());
    }

    #[test]
    fn test_balance_change_clamps_a_negative_balance_to_zero() {
        let key = balance_key(ID, &USDS);
        assert_eq!(
            balance_change(&key, b"sum:-5")
                .unwrap()
                .balance,
            vec![0]
        );
    }

    #[rstest]
    #[case::no_policy(b"1000".as_slice(), "balance store value 1000 has no `:` after its policy")]
    #[case::not_decimal(
        b"set:abc".as_slice(),
        "balance store value set:abc: amount is not a decimal integer"
    )]
    #[case::not_utf8(
        [0xff].as_slice(),
        "balance store value of 0x1601843c5e9bc251a3272907010afa41fa18347e:820c137fa70c8691f0e44dc420a5e53c168921dc is not UTF-8"
    )]
    fn test_balance_change_rejects_malformed_values(#[case] value: &[u8], #[case] expected: &str) {
        let key = balance_key(ID, &USDS);
        assert_eq!(
            balance_change(&key, value)
                .unwrap_err()
                .to_string(),
            expected
        );
    }

    #[test]
    fn test_balance_change_rejects_a_malformed_key() {
        assert_eq!(
            balance_change(ID, b"set:1")
                .unwrap_err()
                .to_string(),
            format!("balance store key {ID} has no `:` before the token")
        );
    }
}
