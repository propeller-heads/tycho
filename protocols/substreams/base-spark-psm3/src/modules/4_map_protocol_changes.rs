use std::{collections::HashMap, str::FromStr};

use anyhow::{anyhow, Context, Result};
use itertools::Itertools;
use substreams::{
    pb::substreams::StoreDeltas,
    scalar::BigInt,
    store::{StoreGet, StoreGetRaw},
};
use substreams_ethereum::{pb::eth, Event};
use tycho_substreams::prelude::*;

use crate::{
    abi::ssr_oracle::events::SetSusdsData,
    config::{u256_to_bigint, uint_bytes, Config, Tracking},
    modules::store_pocket::{pocket_of, pocket_sets},
};

/// Assembles `BlockChanges`: the component with its initial state, the oracle triple from
/// `SetSUSDSData`, the pocket from `PocketSet`, and the absolute balances.
///
/// State attributes, integers as minimal big-endian bytes:
/// - `ssr`, `chi`, `rho`: the oracle's `SUSDSData` (per-second rate and conversion rate in ray,
///   timestamp in seconds). Each `SetSUSDSData` carries the whole struct, so every event updates
///   all three; a re-set with the same values is emitted too.
/// - `pocket`: the 20-byte address holding the PSM's USDC.
#[substreams::handlers::map]
pub fn map_protocol_changes(
    params: String,
    block: eth::v2::Block,
    components: BlockTransactionProtocolComponents,
    pocket_store: StoreGetRaw,
    balance_store: StoreDeltas,
    deltas: BlockBalanceDeltas,
    absolutes: BlockBalanceDeltas,
) -> Result<BlockChanges> {
    let config = Config::parse(&params)?;
    let created = pocket_of(&pocket_store, &config.component_id()).is_some();
    let changes = protocol_changes(
        &config,
        &block,
        components,
        created,
        balance_store,
        deltas
            .balance_deltas
            .into_iter()
            .chain(absolutes.balance_deltas),
    )?;
    Ok(BlockChanges { block: Some((&block).into()), changes, storage_changes: vec![] })
}

/// `balance_entries`: the entries `store_component_balances` applied in this block, which give the
/// transaction of each of its store deltas.
fn protocol_changes(
    config: &Config,
    block: &eth::v2::Block,
    components: BlockTransactionProtocolComponents,
    created: bool,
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
            b.add_entity_change(&EntityChanges {
                component_id: component.id,
                attributes: vec![
                    attribute(
                        "ssr",
                        uint_bytes(&u256_to_bigint(&config.ssr)),
                        ChangeType::Creation,
                    ),
                    attribute(
                        "chi",
                        uint_bytes(&u256_to_bigint(&config.chi)),
                        ChangeType::Creation,
                    ),
                    attribute(
                        "rho",
                        uint_bytes(&u256_to_bigint(&config.rho)),
                        ChangeType::Creation,
                    ),
                    attribute("pocket", config.pocket.to_vec(), ChangeType::Creation),
                ],
            });
        }
    }

    let tracking = Tracking::of(config, block, created)?;
    let id = config.component_id();
    for view in block.logs() {
        let log = view.log;
        if log.address != config.oracle.as_slice() || !tracking.covers(log.ordinal) {
            continue;
        }
        let Some(SetSusdsData { next_data: (ssr, chi, rho) }) = SetSusdsData::match_and_decode(log)
        else {
            continue;
        };
        builder(&mut builders, &view.receipt.transaction.into()).add_entity_change(
            &EntityChanges {
                component_id: id.clone(),
                attributes: vec![
                    attribute("ssr", uint_bytes(&ssr), ChangeType::Update),
                    attribute("chi", uint_bytes(&chi), ChangeType::Update),
                    attribute("rho", uint_bytes(&rho), ChangeType::Update),
                ],
            },
        );
    }
    for (view, event) in pocket_sets(config, block, tracking) {
        builder(&mut builders, &view.receipt.transaction.into()).add_entity_change(
            &EntityChanges {
                component_id: id.clone(),
                attributes: vec![attribute("pocket", event.new_pocket, ChangeType::Update)],
            },
        );
    }

    let tx_by_ordinal: HashMap<u64, Transaction> = balance_entries
        .map(|entry| {
            (
                entry.ord,
                entry
                    .tx
                    .expect("balance entries carry their transaction"),
            )
        })
        .collect();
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

/// The balance a `store_component_balances` delta leaves: its key is `<component id>:<token
/// hex>` and its value the `set_sum` store's `<set|sum>:<decimal>`. A negative balance, which
/// would mean a transfer the package missed, is emitted as zero, as
/// `tycho_substreams::balances::aggregate_balances_changes` does.
fn balance_change(store_key: &str, store_value: &[u8]) -> Result<BalanceChange> {
    let value = std::str::from_utf8(store_value).context("balance store value is not utf-8")?;
    let (_, amount) = value
        .split_once(':')
        .ok_or_else(|| anyhow!("balance store value {value} lacks its policy prefix"))?;
    let amount = BigInt::from_str(amount).map_err(|_| anyhow!("balance store value {value}"))?;
    let amount = if amount < BigInt::zero() { BigInt::zero() } else { amount };
    let (component_id, token) = store_key
        .split_once(':')
        .ok_or_else(|| anyhow!("balance store key {store_key} lacks its token"))?;
    Ok(BalanceChange {
        token: hex::decode(token).context("balance store key token")?,
        balance: uint_bytes(&amount),
        component_id: component_id.as_bytes().to_vec(),
    })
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
    use substreams::{hex, pb::substreams::StoreDelta};

    use super::*;
    use crate::testing::*;

    const ID: &str = "0x1601843c5e9bc251a3272907010afa41fa18347e";

    fn store_delta(ordinal: u64, token: [u8; 20], value: &str) -> StoreDelta {
        StoreDelta {
            ordinal,
            key: format!("{ID}:{}", hex::encode(token)),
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

    fn attributes(changes: &TransactionChanges) -> Vec<(String, Vec<u8>, i32)> {
        changes
            .entity_changes
            .iter()
            .flat_map(|ec| ec.attributes.iter())
            .map(|a| (a.name.clone(), a.value.clone(), a.change))
            .sorted()
            .collect()
    }

    #[test]
    fn creation_emits_component_seeded_attributes_and_balances() {
        let config = base_config();
        let block = block(21452622, vec![tx(CREATION_TX, 87, 20, 39, vec![])]);
        let components = BlockTransactionProtocolComponents {
            tx_components: vec![TransactionProtocolComponents {
                tx: Some(Transaction { index: 87, ..Default::default() }),
                components: vec![ProtocolComponent { id: ID.into(), ..Default::default() }],
            }],
        };
        let store = StoreDeltas {
            deltas: vec![
                store_delta(20, USDC, "set:0"),
                store_delta(20, USDS, "set:0"),
                store_delta(20, SUSDS, "set:0"),
            ],
        };
        let changes =
            protocol_changes(&config, &block, components, true, store, [entry(20, 87)].into_iter())
                .unwrap();
        assert_eq!(changes.len(), 1);
        assert_eq!(changes[0].component_changes[0].id, ID);
        let creation = ChangeType::Creation as i32;
        assert_eq!(
            attributes(&changes[0]),
            vec![
                // 1000000001996917783620820123, 1005758693910085918655622446, 1729514699
                ("chi".into(), hex!("033ff1b00bf2e3689501ad2e").to_vec(), creation),
                ("pocket".into(), PSM.to_vec(), creation),
                ("rho".into(), hex!("67164ccb").to_vec(), creation),
                ("ssr".into(), hex!("033b2e3cbb86fa61ca611c9b").to_vec(), creation),
            ]
        );
        let mut balances: Vec<_> = changes[0]
            .balance_changes
            .iter()
            .map(|b| (b.token.clone(), b.balance.clone()))
            .collect();
        balances.sort();
        let mut expected =
            vec![(USDC.to_vec(), vec![0]), (USDS.to_vec(), vec![0]), (SUSDS.to_vec(), vec![0])];
        expected.sort();
        assert_eq!(balances, expected);
    }

    #[test]
    fn oracle_update_sets_the_whole_triple() {
        let config = base_config();
        // The SetSUSDSData of Base tx 0x551fdd26…d689d (block 28017850), as logged on chain.
        let mut log = set_susds_data_log(ORACLE, 0, 0, 0, 5);
        log.data = [
            hex!("0000000000000000000000000000000000000000033b2e3cb32f424693241a53"),
            hex!("00000000000000000000000000000000000000000360544526a5928bbf482d63"),
            hex!("0000000000000000000000000000000000000000000000000000000067e16583"),
        ]
        .concat();
        // The same event from any other contract is not the oracle's.
        let forged = set_susds_data_log(USER, 1, 2, 3, 6);
        let block = block(28017850, vec![tx(hash(9), 4, 0, 9, vec![log, forged])]);
        let changes = protocol_changes(
            &config,
            &block,
            Default::default(),
            true,
            Default::default(),
            std::iter::empty(),
        )
        .unwrap();
        assert_eq!(changes.len(), 1);
        assert_eq!(changes[0].tx.as_ref().unwrap().index, 4);
        let update = ChangeType::Update as i32;
        // getSUSDSData() at block 28017850: (1000000001395766281313196627,
        // 1044909862541734816608955747, 1742824835).
        assert_eq!(
            attributes(&changes[0]),
            vec![
                ("chi".into(), hex!("0360544526a5928bbf482d63").to_vec(), update),
                ("rho".into(), hex!("67e16583").to_vec(), update),
                ("ssr".into(), hex!("033b2e3cb32f424693241a53").to_vec(), update),
            ]
        );
    }

    #[test]
    fn pocket_move_updates_pocket_and_usdc_balance() {
        let config = base_config();
        let block = block(
            30_000_000,
            vec![tx(hash(5), 1, 10, 19, vec![pocket_set_log(PSM, NEW_POCKET, 900, 12)])],
        );
        let store = StoreDeltas { deltas: vec![store_delta(12, USDC, "set:123456")] };
        let changes = protocol_changes(
            &config,
            &block,
            Default::default(),
            true,
            store,
            [entry(12, 1)].into_iter(),
        )
        .unwrap();
        assert_eq!(
            attributes(&changes[0]),
            vec![("pocket".into(), NEW_POCKET.to_vec(), ChangeType::Update as i32)]
        );
        assert_eq!(changes[0].balance_changes[0].token, USDC.to_vec());
        assert_eq!(changes[0].balance_changes[0].balance, hex!("01e240").to_vec());
    }

    #[test]
    fn events_are_ignored_while_the_component_does_not_exist() {
        let config = base_config();
        let block = block(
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
            &block,
            Default::default(),
            false,
            Default::default(),
            std::iter::empty(),
        )
        .unwrap();
        assert!(changes.is_empty());
    }

    #[test]
    fn balance_store_values_parse_into_unsigned_balances() {
        let key = format!("{ID}:{}", hex::encode(USDS));
        let change = balance_change(&key, b"sum:1000000000000000000000").unwrap();
        assert_eq!(change.component_id, ID.as_bytes());
        assert_eq!(change.token, USDS.to_vec());
        assert_eq!(change.balance, hex!("3635c9adc5dea00000").to_vec());
        assert_eq!(
            balance_change(&key, b"sum:-5")
                .unwrap()
                .balance,
            vec![0]
        );
        assert!(balance_change(&key, b"1000").is_err());
        assert!(balance_change(&key, b"set:abc").is_err());
        assert!(balance_change(ID, b"set:1").is_err());
    }
}
