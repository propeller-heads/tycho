use std::{collections::HashMap, str::FromStr};

use anyhow::{anyhow, Context, Result};
use itertools::Itertools;
use substreams::{pb::substreams::StoreDeltas, scalar::BigInt};
use substreams_ethereum::pb::eth;
use tycho_substreams::prelude::*;

use crate::{
    abi::{psm3::events::PocketSet, ssr_oracle::events::SetSusdsData},
    config::Config,
    encoding::{u256_to_bigint, uint_bytes},
    modules::store_component_balances::parse_balance_key,
    tracking::{tracked_events, Tracking},
};

/// The block's `BlockChanges`: the component with its seeded attributes, the oracle and pocket
/// updates, and the absolute balances. Readme.md, Component, lists the attributes. Fails when the
/// params do not parse, the anchor block lacks the anchor transaction, a created component has no
/// transaction, a balance entry has no transaction, a store delta has no entry at its ordinal, or
/// a store delta does not parse.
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
/// a transaction. Fails when the anchor block lacks the anchor transaction, a created component
/// has no transaction, a balance entry has no transaction, a store delta has no entry at its
/// ordinal, or a store delta does not parse (see [`balance_change`]).
fn protocol_changes(
    config: &Config,
    block: &eth::v2::Block,
    components: BlockTransactionProtocolComponents,
    balance_store: StoreDeltas,
    balance_entries: impl Iterator<Item = BalanceDelta>,
) -> Result<Vec<TransactionChanges>> {
    let mut builders: HashMap<u64, TransactionChangesBuilder> = HashMap::new();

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
            b.add_entity_change(&EntityChanges { component_id: component.id, attributes });
        }
    }

    let tracking = Tracking::of(config, block)?;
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
    use rstest::rstest;
    use substreams::{hex, pb::substreams::StoreDelta};

    use super::*;
    use crate::{modules::store_component_balances::balance_key, testing::*};

    const ID: &str = "0x1601843c5e9bc251a3272907010afa41fa18347e";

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
        let config = base_config();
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
        let changes = protocol_changes(
            &config,
            &update,
            Default::default(),
            Default::default(),
            std::iter::empty(),
        )
        .unwrap();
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
        let changes = protocol_changes(
            &config,
            &later,
            Default::default(),
            store,
            [entry(12, 1)].into_iter(),
        )
        .unwrap();
        assert_eq!(changes.len(), 1);
        assert_eq!(
            attributes(&changes[0]),
            vec![("pocket".into(), NEW_POCKET.to_vec(), ChangeType::Update as i32)]
        );
        // 123456 = 0x01e240
        assert_eq!(balances(&changes[0]), vec![(USDC.to_vec(), hex!("01e240").to_vec())]);
    }

    #[test]
    fn test_events_before_the_anchor_are_ignored() {
        let config = base_config();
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
        let changes = protocol_changes(
            &config,
            &earlier,
            Default::default(),
            Default::default(),
            std::iter::empty(),
        )
        .unwrap();
        assert!(changes.is_empty());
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
        let config = base_config();
        let store = StoreDeltas { deltas: vec![store_delta(12, USDC, "sum:5")] };
        let err = protocol_changes(
            &config,
            &block(30_000_000, vec![]),
            Default::default(),
            store,
            [entry(11, 1)].into_iter(),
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
