use std::{collections::HashMap, str::FromStr};

use anyhow::{anyhow, bail, Context, Result};
use itertools::Itertools;
use substreams::{pb::substreams::StoreDeltas, scalar::BigInt};
use substreams_ethereum::pb::eth;
use tycho_substreams::prelude::*;

use crate::{
    abi::{psm3::events::PocketSet, ssr_oracle::events::SetSusdsData},
    allowance::ALLOWANCE_TOKEN,
    config::Config,
    encoding::{u256_to_bigint, uint_bytes},
    modules::store_component_balances::parse_balance_key,
    tracking::{tracked_events, Tracking},
};

/// The state attribute holding USDC `allowance(pocket, PSM)` while the pocket is not the PSM.
const USDC_POCKET_ALLOWANCE: &str = "usdc_pocket_allowance";

/// The block's `BlockChanges`: the component with its seeded attributes, the oracle and pocket
/// updates, the pocket's USDC allowance to the PSM, and the absolute balances. Readme.md,
/// Component, lists the attributes. Fails when the params do not parse, the anchor block lacks
/// the anchor transaction, a created component has no transaction, the anchor block sets no
/// allowance, a store entry has no transaction, a store delta has no entry at its ordinal, or a
/// store delta does not parse or is negative.
#[substreams::handlers::map]
pub fn map_protocol_changes(
    params: String,
    block: eth::v2::Block,
    components: BlockTransactionProtocolComponents,
    balance_store: StoreDeltas,
    deltas: BlockBalanceDeltas,
    absolutes: BlockBalanceDeltas,
) -> Result<BlockChanges> {
    let config = Config::parse(&params)?;
    let changes = protocol_changes(
        &config,
        &block,
        components,
        balance_store,
        deltas
            .balance_deltas
            .into_iter()
            .chain(absolutes.balance_deltas),
    )?;
    Ok(BlockChanges { block: Some((&block).into()), changes, storage_changes: vec![] })
}

/// The block's transaction changes, ordered by transaction index. `balance_entries` are the
/// entries `store_component_balances` applied in this block; they give each of its store deltas
/// a transaction. A store delta of a balance gives that balance in its transaction; one of the
/// allowance (under [`ALLOWANCE_TOKEN`]) gives `usdc_pocket_allowance` in its transaction when the
/// value changed, and the anchor block's allowance is the created component's. Fails when the
/// anchor block lacks the anchor transaction, a created component has no transaction, the block
/// creating the component sets no allowance, a balance entry has no transaction, a store delta
/// has no entry at its ordinal, a store delta does not parse (see [`store_amount`]) or its key
/// does not (see [`parse_balance_key`]), or a store value is negative: a balance only goes
/// negative when a transfer was missed or a seed is wrong, and the allowance only when an
/// allowance write was missed.
fn protocol_changes(
    config: &Config,
    block: &eth::v2::Block,
    components: BlockTransactionProtocolComponents,
    balance_store: StoreDeltas,
    balance_entries: impl Iterator<Item = BalanceDelta>,
) -> Result<Vec<TransactionChanges>> {
    let mut builders: HashMap<u64, TransactionChangesBuilder> = HashMap::new();
    let tracking = Tracking::of(config, block)?;

    let tx_by_ordinal: HashMap<u64, Transaction> = balance_entries
        .map(|entry| {
            let tx = entry.tx.with_context(|| {
                format!("balance entry at ordinal {} without its transaction", entry.ord)
            })?;
            Ok((entry.ord, tx))
        })
        .collect::<Result<_>>()?;
    let mut balances = vec![];
    // The allowance store deltas as (transaction, value before, value after).
    let mut allowances: Vec<(&Transaction, Option<BigInt>, BigInt)> = vec![];
    for delta in &balance_store.deltas {
        let tx = tx_by_ordinal
            .get(&delta.ordinal)
            .ok_or_else(|| {
                anyhow!("no balance entry at ordinal {} for {}", delta.ordinal, delta.key)
            })?;
        let (component_id, token) = parse_balance_key(&delta.key)?;
        let value = store_amount(&delta.key, &delta.new_value)?;
        if token == ALLOWANCE_TOKEN {
            // USDC's `transferFrom` never spends more than the allowance.
            if value < BigInt::zero() {
                bail!(
                    "negative usdc_pocket_allowance {value} for {}: an allowance write was missed",
                    delta.key
                );
            }
            let before = (!delta.old_value.is_empty())
                .then(|| store_amount(&delta.key, &delta.old_value))
                .transpose()?;
            allowances.push((tx, before, value));
        } else {
            if value < BigInt::zero() {
                bail!(
                    "negative balance {value} for {}: a transfer was missed or a seed is wrong",
                    delta.key
                );
            }
            let change = BalanceChange {
                token,
                balance: uint_bytes(&value),
                component_id: component_id.as_bytes().to_vec(),
            };
            balances.push((tx, change));
        }
    }

    let mut creation_tx = None;
    for tx_components in components.tx_components {
        let tx = tx_components
            .tx
            .context("component creation without its transaction")?;
        let (_, _, allowance) = allowances
            .last()
            .context("no usdc_pocket_allowance set in the block creating the component")?;
        let b = builder(&mut builders, &tx);
        for component in tx_components.components {
            b.add_protocol_component(&component);
            let mut attributes = oracle_attributes(
                [&config.ssr, &config.chi, &config.rho].map(u256_to_bigint),
                ChangeType::Creation,
            );
            attributes.push(pocket_attribute(config.pocket.to_vec(), ChangeType::Creation));
            attributes.push(attribute(
                USDC_POCKET_ALLOWANCE,
                uint_bytes(allowance),
                ChangeType::Creation,
            ));
            b.add_entity_change(&EntityChanges { component_id: component.id, attributes });
        }
        creation_tx = Some(tx.index);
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

    for (tx, before, after) in allowances {
        // The creating transaction carries the allowance as a creation, and an unchanged value
        // needs no update.
        if Some(tx.index) == creation_tx || before.as_ref() == Some(&after) {
            continue;
        }
        builder(&mut builders, tx).add_entity_change(&EntityChanges {
            component_id: id.clone(),
            attributes: vec![attribute(
                USDC_POCKET_ALLOWANCE,
                uint_bytes(&after),
                ChangeType::Update,
            )],
        });
    }
    for (tx, change) in balances {
        builder(&mut builders, tx).add_balance_change(&change);
    }

    Ok(builders
        .into_iter()
        .sorted_unstable_by_key(|(index, _)| *index)
        .filter_map(|(_, b)| b.build())
        .collect())
}

/// The amount of a `store_component_balances` value. `store_value` is the `set_sum` store's
/// `<set|sum>:<decimal>`. Fails when the value is not UTF-8, has no `:`, or its amount is not a
/// decimal integer.
fn store_amount(store_key: &str, store_value: &[u8]) -> Result<BigInt> {
    let value = std::str::from_utf8(store_value)
        .map_err(|_not_utf8| anyhow!("balance store value of {store_key} is not UTF-8"))?;
    let (_, amount) = value
        .split_once(':')
        .ok_or_else(|| anyhow!("balance store value {value} has no `:` after its policy"))?;
    BigInt::from_str(amount).map_err(|_not_decimal| {
        anyhow!("balance store value {value}: amount is not a decimal integer")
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
    use rstest::rstest;
    use substreams::{hex, pb::substreams::StoreDelta};

    use super::*;
    use crate::{modules::store_component_balances::balance_key, testing::*};

    const ID: &str = "0x1601843c5e9bc251a3272907010afa41fa18347e";
    const CREATION: i32 = ChangeType::Creation as i32;
    const UPDATE: i32 = ChangeType::Update as i32;

    /// The changes of `block` with no components created, from the store deltas `store` whose
    /// entries were `entries`.
    fn changes_for(
        block: &eth::v2::Block,
        store: Vec<StoreDelta>,
        entries: Vec<BalanceDelta>,
    ) -> Result<Vec<TransactionChanges>> {
        protocol_changes(
            &base_config(),
            block,
            Default::default(),
            StoreDeltas { deltas: store },
            entries.into_iter(),
        )
    }

    /// The `usdc_pocket_allowance` attributes of `changes`, as (transaction index, value, change).
    fn allowance_updates(changes: &[TransactionChanges]) -> Vec<(u64, Vec<u8>, i32)> {
        changes
            .iter()
            .flat_map(|change| {
                change
                    .entity_changes
                    .iter()
                    .flat_map(|ec| ec.attributes.iter())
                    .filter(|a| a.name == USDC_POCKET_ALLOWANCE)
                    .map(|a| (change.tx.as_ref().unwrap().index, a.value.clone(), a.change))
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

    /// A store delta of the allowance from `old` (empty for a new key) to `new`.
    fn allowance_delta(ordinal: u64, old: &str, new: &str) -> StoreDelta {
        StoreDelta {
            ordinal,
            key: balance_key(ID, ALLOWANCE_TOKEN),
            old_value: old.as_bytes().to_vec(),
            new_value: new.as_bytes().to_vec(),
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

    fn anchor_tx() -> Option<Transaction> {
        Some(Transaction { index: 87, ..Default::default() })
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
                allowance_delta(20, "", "set:0"),
            ],
        };
        let changes = protocol_changes(
            &config,
            &creation,
            created_psm(anchor_tx()),
            store,
            [entry(20, 87)].into_iter(),
        )
        .unwrap();
        assert_eq!(changes.len(), 1);
        assert_eq!(changes[0].component_changes.len(), 1);
        assert_eq!(changes[0].component_changes[0].id, ID);
        // Seeds: 1000000001996917783620820123 = 0x033b2e3cbb86fa61ca611c9b,
        // 1005758693910085918655622446 = 0x033ff1b00bf2e3689501ad2e, 1729514699 = 0x67164ccb.
        assert_eq!(
            attributes(&changes[0]),
            vec![
                ("chi".into(), hex!("033ff1b00bf2e3689501ad2e").to_vec(), CREATION),
                ("pocket".into(), PSM.to_vec(), CREATION),
                ("rho".into(), hex!("67164ccb").to_vec(), CREATION),
                ("ssr".into(), hex!("033b2e3cbb86fa61ca611c9b").to_vec(), CREATION),
                ("usdc_pocket_allowance".into(), vec![0], CREATION),
            ]
        );
        let expected: Vec<_> =
            vec![(USDC.to_vec(), vec![11]), (USDS.to_vec(), vec![22]), (SUSDS.to_vec(), vec![33])]
                .into_iter()
                .sorted()
                .collect();
        assert_eq!(balances(&changes[0]), expected);
    }

    /// When a later transaction of the anchor block moves the pocket, the created component
    /// carries the block's allowance, and that transaction updates it too.
    #[test]
    fn test_creation_takes_the_anchor_blocks_allowance() {
        let config = base_config();
        let creation = block(
            21452622,
            vec![
                tx(CREATION_TX, 87, 20, 39, vec![]),
                tx(hash(5), 88, 40, 49, vec![pocket_set_log(PSM, NEW_POCKET, 0, 41)]),
            ],
        );
        let store = StoreDeltas { deltas: vec![allowance_delta(41, "", "set:777")] };
        let changes = protocol_changes(
            &config,
            &creation,
            created_psm(anchor_tx()),
            store,
            [entry(41, 88)].into_iter(),
        )
        .unwrap();
        // 777 = 0x0309
        assert_eq!(
            allowance_updates(&changes),
            vec![(87, hex!("0309").to_vec(), CREATION), (88, hex!("0309").to_vec(), UPDATE)]
        );
    }

    #[test]
    fn test_creation_without_an_allowance_is_an_error() {
        let config = base_config();
        let creation = block(21452622, vec![tx(CREATION_TX, 87, 20, 39, vec![])]);
        let err = protocol_changes(
            &config,
            &creation,
            created_psm(anchor_tx()),
            Default::default(),
            std::iter::empty(),
        )
        .unwrap_err();
        assert_eq!(
            err.to_string(),
            "no usdc_pocket_allowance set in the block creating the component"
        );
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
        let changes = changes_for(&update, vec![], vec![]).unwrap();
        assert_eq!(changes.len(), 1);
        assert_eq!(changes[0].tx.as_ref().unwrap().index, 4);
        assert_eq!(
            attributes(&changes[0]),
            vec![
                ("chi".into(), hex!("0360544526a5928bbf482d63").to_vec(), UPDATE),
                ("rho".into(), hex!("67e16583").to_vec(), UPDATE),
                ("ssr".into(), hex!("033b2e3cb32f424693241a53").to_vec(), UPDATE),
            ]
        );
    }

    #[test]
    fn test_pocket_set_updates_the_pocket_and_its_allowance() {
        let later = block(
            30_000_000,
            vec![tx(hash(5), 1, 10, 19, vec![pocket_set_log(PSM, NEW_POCKET, 900, 12)])],
        );
        let store =
            vec![store_delta(12, USDC, "set:123456"), allowance_delta(12, "set:0", "set:777")];
        let changes = changes_for(&later, store, vec![entry(12, 1)]).unwrap();
        assert_eq!(changes.len(), 1);
        assert_eq!(
            attributes(&changes[0]),
            vec![
                ("pocket".into(), NEW_POCKET.to_vec(), UPDATE),
                ("usdc_pocket_allowance".into(), hex!("0309").to_vec(), UPDATE),
            ]
        );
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
        assert!(changes_for(&earlier, vec![], vec![])
            .unwrap()
            .is_empty());
    }

    /// Each transaction carries the last allowance its store deltas leave; a delta that leaves
    /// the value as it was updates nothing, and allowance deltas give no balance.
    #[test]
    fn test_allowance_deltas_update_the_attribute_per_transaction() {
        let later = block(30_000_000, vec![]);
        let store = vec![
            // tx 1: an approval to 500, then a spend of 200.
            allowance_delta(11, "set:777", "set:500"),
            allowance_delta(12, "set:500", "sum:300"),
            // tx 4: an approval to the current value.
            allowance_delta(21, "sum:300", "set:300"),
            // tx 6: a spend from 300 to 0.
            allowance_delta(31, "set:300", "sum:0"),
        ];
        let entries = vec![entry(11, 1), entry(12, 1), entry(21, 4), entry(31, 6)];
        let changes = changes_for(&later, store, entries).unwrap();
        // 300 = 0x012c
        assert_eq!(
            allowance_updates(&changes),
            vec![(1, hex!("012c").to_vec(), UPDATE), (6, vec![0], UPDATE)]
        );
        assert!(changes
            .iter()
            .all(|change| change.balance_changes.is_empty()));
    }

    #[test]
    fn test_negative_allowance_is_an_error() {
        let later = block(30_000_000, vec![]);
        let store = vec![allowance_delta(12, "set:5", "sum:-5")];
        let err = changes_for(&later, store, vec![entry(12, 1)]).unwrap_err();
        assert_eq!(
            err.to_string(),
            format!(
                "negative usdc_pocket_allowance -5 for {}: an allowance write was missed",
                balance_key(ID, ALLOWANCE_TOKEN)
            )
        );
    }

    #[test]
    fn test_negative_balance_is_an_error() {
        let later = block(30_000_000, vec![]);
        let store = vec![store_delta(12, USDS, "sum:-5")];
        let err = changes_for(&later, store, vec![entry(12, 1)]).unwrap_err();
        assert_eq!(
            err.to_string(),
            format!(
                "negative balance -5 for {}: a transfer was missed or a seed is wrong",
                balance_key(ID, &USDS)
            )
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
        )
        .unwrap_err();
        assert_eq!(err.to_string(), "component creation without its transaction");
    }

    #[test]
    fn test_store_delta_without_balance_entry_is_an_error() {
        let store = vec![store_delta(12, USDC, "sum:5")];
        let err = changes_for(&block(30_000_000, vec![]), store, vec![entry(11, 1)]).unwrap_err();
        assert_eq!(
            err.to_string(),
            "no balance entry at ordinal 12 for \
             0x1601843c5e9bc251a3272907010afa41fa18347e:833589fcd6edb6e08f4c7c32d4f71b54bda02913"
        );
    }

    #[test]
    fn test_balance_entry_without_transaction_is_an_error() {
        let untransacted = BalanceDelta { ord: 7, tx: None, ..Default::default() };
        let err = changes_for(&block(30_000_000, vec![]), vec![], vec![untransacted]).unwrap_err();
        assert_eq!(err.to_string(), "balance entry at ordinal 7 without its transaction");
    }

    #[test]
    fn test_balance_store_delta_gives_the_balance() {
        let later = block(30_000_000, vec![]);
        let store = vec![store_delta(12, USDS, "sum:1000000000000000000000")];
        let changes = changes_for(&later, store, vec![entry(12, 1)]).unwrap();
        assert_eq!(changes[0].balance_changes[0].component_id, ID.as_bytes());
        // 10^21 = 0x3635c9adc5dea00000
        assert_eq!(
            balances(&changes[0]),
            vec![(USDS.to_vec(), hex!("3635c9adc5dea00000").to_vec())]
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
    fn test_store_amount_rejects_malformed_values(#[case] value: &[u8], #[case] expected: &str) {
        let key = balance_key(ID, &USDS);
        assert_eq!(
            store_amount(&key, value)
                .unwrap_err()
                .to_string(),
            expected
        );
    }

    #[test]
    fn test_malformed_store_key_is_an_error() {
        let store = vec![StoreDelta {
            ordinal: 12,
            key: ID.to_string(),
            new_value: b"set:1".to_vec(),
            ..Default::default()
        }];
        let err = changes_for(&block(30_000_000, vec![]), store, vec![entry(12, 1)]).unwrap_err();
        assert_eq!(err.to_string(), format!("balance store key {ID} has no `:` before the token"));
    }
}
