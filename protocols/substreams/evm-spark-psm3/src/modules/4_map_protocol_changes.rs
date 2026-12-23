use std::{collections::HashMap, str::FromStr};

use alloy_primitives::Address;
use anyhow::{anyhow, bail, Context, Result};
use itertools::Itertools;
use substreams::{
    pb::substreams::StoreDeltas,
    scalar::BigInt,
    store::{StoreGet, StoreGetRaw},
};
use substreams_ethereum::pb::eth;
use tycho_substreams::prelude::*;

use crate::{
    abi::ssr_oracle::events::SetSusdsData,
    allowance::{AllowanceBlock, ALLOWANCE_TOKEN, USDC_POCKET_ALLOWANCE},
    config::Config,
    encoding::{u256_to_bigint, uint_bytes},
    modules::{
        store_component_balances::{balance_key, parse_balance_key},
        store_pocket::stored_pocket,
    },
    scope::BlockScope,
    tracking::{tracked_events, Tracking},
};

/// The block's `BlockChanges`: the component with its seeded attributes, the oracle and pocket
/// updates, the pocket's USDC allowance to the PSM, and the absolute balances. Readme.md,
/// Component and Balances, give the attributes and the balances. Fails when the params do not
/// parse, the stored pocket is not a 20-byte address, or as [`protocol_changes`] does.
#[substreams::handlers::map]
pub fn map_protocol_changes(
    params: String,
    block: eth::v2::Block,
    components: BlockTransactionProtocolComponents,
    store_deltas: StoreDeltas,
    balance_store: StoreGetRaw,
    pocket_store: StoreGetRaw,
    balance_deltas: BlockBalanceDeltas,
    absolute_balances: BlockBalanceDeltas,
) -> Result<BlockChanges> {
    let config = Config::parse(&params)?;
    let pocket = stored_pocket(&config, &pocket_store)?;
    let changes = protocol_changes(
        &config,
        &block,
        components,
        BlockStores {
            deltas: store_deltas,
            value_at: |ordinal, key: &str| {
                balance_store
                    .get_at(ordinal, key)
                    .map(|value| store_amount(key, &value))
                    .transpose()
            },
            pocket,
        },
        BlockEntries {
            deltas: balance_deltas.balance_deltas,
            absolutes: absolute_balances.balance_deltas,
        },
    )?;
    Ok(BlockChanges { block: Some((&block).into()), changes, storage_changes: vec![] })
}

/// What `map_protocol_changes` reads from the stores in a block.
struct BlockStores<F> {
    /// The `store_component_balances` deltas of the block.
    deltas: StoreDeltas,
    /// The `store_component_balances` value of a key at an ordinal of the block, after the
    /// block's deltas up to that ordinal (see [`store_amount`]); `None` for a key never set.
    value_at: F,
    /// The pocket after the block, from `store_pocket`; `None` before the anchor transaction.
    pocket: Option<Address>,
}

/// The entries `store_component_balances` applied in the block, from each balance map.
struct BlockEntries {
    deltas: Vec<BalanceDelta>,
    absolutes: Vec<BalanceDelta>,
}

/// The block's transaction changes, ordered by transaction index. The entries give each store
/// delta a transaction.
///
/// - A store delta of the USDS or sUSDS balance gives that balance in its transaction.
/// - USDC: while the pocket is the PSM, a store delta of the USDC balance gives it in its
///   transaction. While the pocket is not the PSM, the PSM can pay out at most min(pocket balance,
///   allowance), so a store delta of either gives that minimum as the USDC balance in its
///   transaction.
/// - The allowance: in the anchor block and in a block with a tracked `PocketSet`, the allowance
///   entry of `map_absolute_balances` gives `usdc_pocket_allowance` in its transaction, changed or
///   not, so it always comes with the `pocket` it belongs to; in the anchor block it is the created
///   component's too. In any other block, a store delta of the allowance gives the attribute in its
///   transaction when the value changed.
///
/// Fails when:
///
/// - the block has no scope (see [`BlockScope::of`]);
/// - the anchor block or a block with a tracked `PocketSet` has no allowance entry;
/// - an entry or a created component has no transaction;
/// - a component is created in a block that does not reset the allowance;
/// - a store delta has no entry at its ordinal;
/// - a store key or value does not parse (see [`parse_balance_key`] and [`store_amount`]);
/// - the pocket is not the PSM and the store lacks its USDC balance or its allowance, except the
///   allowance at the anchor block's seeds when a later `PocketSet` in that block moves the pocket;
/// - a store value is negative. A balance only goes negative when a transfer was missed or a seed
///   is wrong, and the allowance only when an allowance write was missed.
fn protocol_changes(
    config: &Config,
    block: &eth::v2::Block,
    components: BlockTransactionProtocolComponents,
    stores: BlockStores<impl Fn(u64, &str) -> Result<Option<BigInt>>>,
    entries: BlockEntries,
) -> Result<Vec<TransactionChanges>> {
    let Some(scope) = BlockScope::of(config, block, stores.pocket)? else {
        return Ok(vec![]);
    };
    let mut builders: HashMap<u64, TransactionChangesBuilder> = HashMap::new();
    let id = &scope.component_id;

    // In a block that resets the allowance, the balance maps write it once, as an absolute entry.
    let reset_allowance = match scope.allowance {
        AllowanceBlock::Reset { ordinal: _, tx } => {
            let entry = entries
                .absolutes
                .iter()
                .rfind(|entry| entry.token == ALLOWANCE_TOKEN)
                .with_context(|| {
                    format!(
                        "no {USDC_POCKET_ALLOWANCE} set in block {}, which resets it",
                        block.number
                    )
                })?;
            Some((Transaction::from(tx), BigInt::from_signed_bytes_be(&entry.delta)))
        }
        AllowanceBlock::Events | AllowanceBlock::Unchanged => None,
    };

    let tx_by_ordinal: HashMap<u64, Transaction> = entries
        .deltas
        .into_iter()
        .chain(entries.absolutes)
        .map(|entry| {
            let tx = entry.tx.with_context(|| {
                format!("balance entry at ordinal {} without its transaction", entry.ord)
            })?;
            Ok((entry.ord, tx))
        })
        .collect::<Result<_>>()?;

    // Whether a USDC or allowance store delta is an anchor block's seed that a later `PocketSet`
    // in the block replaces. In a block that moves the pocket, `map_balance_deltas` skips the USDC
    // transfers and the allowance is reset at the last `PocketSet`, so only the seeds come before
    // that `PocketSet`.
    let is_replaced_seed = |ordinal: u64| match (scope.tracking, scope.last_pocket_set()) {
        (Tracking::AnchorBlock(_), Some(view)) => ordinal < view.log.ordinal,
        (Tracking::AnchorBlock(_), None) | (Tracking::BeforeAnchor | Tracking::AfterAnchor, _) => {
            false
        }
    };
    // The pocket at such a delta: still the seeded one at a replaced seed, else the pocket after
    // the block.
    let pocket_at =
        |ordinal: u64| if is_replaced_seed(ordinal) { config.pocket } else { scope.pocket };
    // The USDC the PSM can pay out at an ordinal while the pocket is not the PSM: min(pocket
    // balance, allowance).
    let payable_usdc = |ordinal: u64| -> Result<BigInt> {
        let usdc_key = balance_key(id, config.usdc.as_slice());
        let usdc = (stores.value_at)(ordinal, &usdc_key)?
            .with_context(|| format!("no USDC balance stored under {usdc_key}"))?;
        let allowance_key = balance_key(id, ALLOWANCE_TOKEN);
        let allowance = match (stores.value_at)(ordinal, &allowance_key)? {
            Some(allowance) => allowance,
            // The block's allowance is only set at the `PocketSet`, which emits the minimum again.
            None if is_replaced_seed(ordinal) => BigInt::zero(),
            None => bail!("no {USDC_POCKET_ALLOWANCE} stored under {allowance_key}"),
        };
        Ok(usdc.min(allowance))
    };
    let usdc_change = |balance: BigInt| BalanceChange {
        token: config.usdc.to_vec(),
        balance: uint_bytes(&balance),
        component_id: id.as_bytes().to_vec(),
    };

    let mut balances = vec![];
    // The allowance store deltas outside a reset, as (transaction, value before, value after).
    let mut allowances: Vec<(&Transaction, Option<BigInt>, BigInt)> = vec![];
    for delta in &stores.deltas.deltas {
        let tx = tx_by_ordinal
            .get(&delta.ordinal)
            .ok_or_else(|| {
                anyhow!("no balance entry at ordinal {} for {}", delta.ordinal, delta.key)
            })?;
        let (component_id, token) = parse_balance_key(&delta.key)?;
        let value = store_amount(&delta.key, &delta.new_value)?;
        let external = pocket_at(delta.ordinal) != config.psm;
        if token == ALLOWANCE_TOKEN {
            // USDC's `transferFrom` never spends more than the allowance.
            if value < BigInt::zero() {
                bail!(
                    "negative {USDC_POCKET_ALLOWANCE} {value} for {}: an allowance write was missed",
                    delta.key
                );
            }
            if external {
                balances.push((tx, usdc_change(payable_usdc(delta.ordinal)?)));
            }
            if reset_allowance.is_none() {
                let before = (!delta.old_value.is_empty())
                    .then(|| store_amount(&delta.key, &delta.old_value))
                    .transpose()?;
                allowances.push((tx, before, value));
            }
            continue;
        }
        if value < BigInt::zero() {
            bail!(
                "negative balance {value} for {}: a transfer was missed or a seed is wrong",
                delta.key
            );
        }
        let balance = if token == config.usdc.as_slice() && external {
            payable_usdc(delta.ordinal)?
        } else {
            value
        };
        let change = BalanceChange {
            token,
            balance: uint_bytes(&balance),
            component_id: component_id.as_bytes().to_vec(),
        };
        balances.push((tx, change));
    }

    let mut creation_tx = None;
    for tx_components in components.tx_components {
        let tx = tx_components
            .tx
            .context("component creation without its transaction")?;
        let (_, allowance) = reset_allowance
            .as_ref()
            .context("the block creating the component does not reset the allowance")?;
        let b = builder(&mut builders, &tx);
        for component in tx_components.components {
            b.add_protocol_component(&component);
            let mut attributes = oracle_attributes(
                [&config.ssr, &config.chi, &config.rho].map(u256_to_bigint),
                ChangeType::Creation,
            );
            attributes.push(pocket_attribute(config.pocket.to_vec(), ChangeType::Creation));
            attributes.push(allowance_attribute(allowance, ChangeType::Creation));
            b.add_entity_change(&EntityChanges { component_id: component.id, attributes });
        }
        creation_tx = Some(tx.index);
    }

    for (view, SetSusdsData { next_data: (ssr, chi, rho) }) in
        tracked_events::<SetSusdsData>(block, &config.oracle, scope.tracking)
    {
        builder(&mut builders, &view.receipt.transaction.into()).add_entity_change(
            &EntityChanges {
                component_id: id.clone(),
                attributes: oracle_attributes([ssr, chi, rho], ChangeType::Update),
            },
        );
    }
    for (view, event) in scope.pocket_sets {
        builder(&mut builders, &view.receipt.transaction.into()).add_entity_change(
            &EntityChanges {
                component_id: id.clone(),
                attributes: vec![pocket_attribute(event.new_pocket, ChangeType::Update)],
            },
        );
    }

    // The creating transaction carries the allowance as a creation.
    let reset_update = reset_allowance
        .iter()
        .filter(|(tx, _)| Some(tx.index) != creation_tx)
        .map(|(tx, allowance)| (tx, allowance));
    // Outside a reset, an unchanged value needs no update.
    let event_updates = allowances
        .iter()
        .filter(|(_, before, after)| before.as_ref() != Some(after))
        .map(|(tx, _, after)| (*tx, after));
    for (tx, allowance) in reset_update.chain(event_updates) {
        builder(&mut builders, tx).add_entity_change(&EntityChanges {
            component_id: id.clone(),
            attributes: vec![allowance_attribute(allowance, ChangeType::Update)],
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

/// The amount of a `store_component_balances` value: `set:<decimal>` or `sum:<decimal>` in the
/// store's deltas, or the bare `<decimal>` a get-mode read returns, without the prefix. Fails when
/// the value is not UTF-8, carries another policy prefix, or its amount is not a decimal integer.
fn store_amount(store_key: &str, store_value: &[u8]) -> Result<BigInt> {
    let value = std::str::from_utf8(store_value)
        .map_err(|_not_utf8| anyhow!("balance store value of {store_key} is not UTF-8"))?;
    let amount = match value.split_once(':') {
        Some(("set" | "sum", amount)) => amount,
        Some((policy, _)) => {
            bail!("balance store value {value} of {store_key} has policy {policy}, not set or sum")
        }
        None => value,
    };
    BigInt::from_str(amount).map_err(|_not_decimal| {
        anyhow!("balance store value {value} of {store_key}: amount is not a decimal integer")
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

/// The pocket's USDC allowance to the PSM as the `usdc_pocket_allowance` attribute.
fn allowance_attribute(allowance: &BigInt, change: ChangeType) -> Attribute {
    attribute(USDC_POCKET_ALLOWANCE, uint_bytes(allowance), change)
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
    use crate::testing::*;

    const ID: &str = "0x1601843c5e9bc251a3272907010afa41fa18347e";
    const CREATION: i32 = ChangeType::Creation as i32;
    const UPDATE: i32 = ChangeType::Update as i32;

    const OTHER_POCKET: Address = Address::repeat_byte(0x44);

    /// A block's inputs to [`protocol_changes`], with the Base params, no components created, the
    /// pocket the PSM and no store values before the block unless set.
    struct Inputs {
        config: Config,
        components: BlockTransactionProtocolComponents,
        store: Vec<StoreDelta>,
        deltas: Vec<BalanceDelta>,
        absolutes: Vec<BalanceDelta>,
        pocket: Option<Address>,
        /// The store values before the block, as (token, value).
        before: Vec<(Vec<u8>, i64)>,
    }

    impl Inputs {
        fn new(store: Vec<StoreDelta>, deltas: Vec<BalanceDelta>) -> Self {
            Self {
                config: base_config(),
                components: Default::default(),
                store,
                deltas,
                absolutes: vec![],
                pocket: Some(PSM),
                before: vec![],
            }
        }

        /// The changes of `block`. The store's value of a key at an ordinal is that of its last
        /// store delta up to the ordinal, or else its value before the block, as `get_at` gives.
        fn changes(self, block: &eth::v2::Block) -> Result<Vec<TransactionChanges>> {
            let Self { config, components, store, deltas, absolutes, pocket, before } = self;
            let before: HashMap<String, BigInt> = before
                .into_iter()
                .map(|(token, value)| (balance_key(ID, &token), BigInt::from(value)))
                .collect();
            let history = store.clone();
            let value_at = move |ordinal: u64, key: &str| -> Result<Option<BigInt>> {
                match history
                    .iter()
                    .rfind(|delta| delta.key == key && delta.ordinal <= ordinal)
                {
                    Some(delta) => store_amount(key, &delta.new_value).map(Some),
                    None => Ok(before.get(key).cloned()),
                }
            };
            protocol_changes(
                &config,
                block,
                components,
                BlockStores { deltas: StoreDeltas { deltas: store }, value_at, pocket },
                BlockEntries { deltas, absolutes },
            )
        }
    }

    /// The changes of `block` with no components created while the pocket is the PSM, from the
    /// store deltas `store` whose entries were `entries`.
    fn changes_for(
        block: &eth::v2::Block,
        store: Vec<StoreDelta>,
        entries: Vec<BalanceDelta>,
    ) -> Result<Vec<TransactionChanges>> {
        Inputs::new(store, entries).changes(block)
    }

    /// The absolute allowance entry `map_absolute_balances` writes at `ord` in transaction `index`.
    fn allowance_entry(ord: u64, index: u32, value: u64) -> BalanceDelta {
        BalanceDelta {
            token: ALLOWANCE_TOKEN.to_vec(),
            delta: BigInt::from(value).to_signed_bytes_be(),
            ..entry(ord, index)
        }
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

    fn store_delta(ordinal: u64, token: Address, value: &str) -> StoreDelta {
        StoreDelta {
            ordinal,
            key: balance_key(ID, token.as_slice()),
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

    /// The USDC balances of `changes`, as (transaction index, balance).
    fn usdc_balances(changes: &[TransactionChanges]) -> Vec<(u64, Vec<u8>)> {
        changes
            .iter()
            .flat_map(|change| {
                change
                    .balance_changes
                    .iter()
                    .filter(|b| b.token == USDC.as_slice())
                    .map(|b| (change.tx.as_ref().unwrap().index, b.balance.clone()))
            })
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
        let creation = block(21452622, vec![tx(CREATION_TX, 87, 20, 39, vec![])]);
        let store = vec![
            store_delta(20, USDC, "set:11"),
            store_delta(20, USDS, "set:22"),
            store_delta(20, SUSDS, "set:33"),
            allowance_delta(20, "", "set:0"),
        ];
        let inputs = Inputs {
            components: created_psm(anchor_tx()),
            absolutes: vec![allowance_entry(20, 87, 0)],
            ..Inputs::new(store, vec![])
        };
        let changes = inputs.changes(&creation).unwrap();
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
        let creation = block(
            21452622,
            vec![
                tx(CREATION_TX, 87, 20, 39, vec![]),
                tx(hash(5), 88, 40, 49, vec![pocket_set_log(PSM, NEW_POCKET, 0, 41)]),
            ],
        );
        let inputs = Inputs {
            components: created_psm(anchor_tx()),
            absolutes: vec![allowance_entry(41, 88, 777)],
            pocket: Some(NEW_POCKET),
            before: vec![(USDC.to_vec(), 5)],
            ..Inputs::new(vec![allowance_delta(41, "", "set:777")], vec![])
        };
        let changes = inputs.changes(&creation).unwrap();
        // 777 = 0x0309
        assert_eq!(
            allowance_updates(&changes),
            vec![(87, hex!("0309").to_vec(), CREATION), (88, hex!("0309").to_vec(), UPDATE)]
        );
    }

    #[test]
    fn test_creation_without_an_allowance_is_an_error() {
        let creation = block(21452622, vec![tx(CREATION_TX, 87, 20, 39, vec![])]);
        let inputs = Inputs { components: created_psm(anchor_tx()), ..Inputs::new(vec![], vec![]) };
        let err = inputs.changes(&creation).unwrap_err();
        assert_eq!(
            err.to_string(),
            "no usdc_pocket_allowance set in block 21452622, which resets it"
        );
    }

    /// A block that moves the pocket without an allowance entry fails, even with the allowance
    /// in a delta map's entries.
    #[test]
    fn test_pocket_set_without_an_allowance_entry_is_an_error() {
        let later = block(
            30_000_000,
            vec![tx(hash(5), 1, 10, 19, vec![pocket_set_log(PSM, NEW_POCKET, 900, 12)])],
        );
        let inputs = Inputs {
            pocket: Some(NEW_POCKET),
            ..Inputs::new(vec![], vec![allowance_entry(12, 1, 7)])
        };
        let err = inputs.changes(&later).unwrap_err();
        assert_eq!(
            err.to_string(),
            "no usdc_pocket_allowance set in block 30000000, which resets it"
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
            vec![store_delta(12, USDC, "set:123456"), allowance_delta(12, "set:0", "set:1000000")];
        let inputs = Inputs {
            absolutes: vec![entry(12, 1), allowance_entry(12, 1, 1_000_000)],
            pocket: Some(NEW_POCKET),
            ..Inputs::new(store, vec![])
        };
        let changes = inputs.changes(&later).unwrap();
        assert_eq!(changes.len(), 1);
        // 1000000 = 0x0f4240
        assert_eq!(
            attributes(&changes[0]),
            vec![
                ("pocket".into(), NEW_POCKET.to_vec(), UPDATE),
                ("usdc_pocket_allowance".into(), hex!("0f4240").to_vec(), UPDATE),
            ]
        );
        // The balance, under the allowance: 123456 = 0x01e240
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

    /// Each transaction carries the last allowance its store deltas leave, and a delta that
    /// leaves the value as it was updates nothing. Each transaction with an allowance delta also
    /// carries the USDC balance, min(pocket balance, allowance).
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
        let inputs = Inputs {
            pocket: Some(NEW_POCKET),
            before: vec![(USDC.to_vec(), 400), (ALLOWANCE_TOKEN.to_vec(), 777)],
            ..Inputs::new(store, entries)
        };
        let changes = inputs.changes(&later).unwrap();
        // 300 = 0x012c
        assert_eq!(
            allowance_updates(&changes),
            vec![(1, hex!("012c").to_vec(), UPDATE), (6, vec![0], UPDATE)]
        );
        assert_eq!(
            usdc_balances(&changes),
            vec![(1, hex!("012c").to_vec()), (4, hex!("012c").to_vec()), (6, vec![0])]
        );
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
                balance_key(ID, USDS.as_slice())
            )
        );
    }

    #[test]
    fn test_component_without_transaction_is_an_error() {
        let creation = block(21452622, vec![tx(CREATION_TX, 87, 20, 39, vec![])]);
        let inputs = Inputs {
            components: created_psm(None),
            absolutes: vec![allowance_entry(20, 87, 0)],
            ..Inputs::new(vec![], vec![])
        };
        let err = inputs.changes(&creation).unwrap_err();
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
    fn test_allowance_entry_without_transaction_is_an_error() {
        let creation = block(21452622, vec![tx(CREATION_TX, 87, 20, 39, vec![])]);
        let inputs = Inputs {
            absolutes: vec![BalanceDelta { tx: None, ..allowance_entry(20, 87, 0) }],
            ..Inputs::new(vec![], vec![])
        };
        let err = inputs.changes(&creation).unwrap_err();
        assert_eq!(err.to_string(), "balance entry at ordinal 20 without its transaction");
    }

    #[test]
    fn test_creation_outside_an_allowance_reset_is_an_error() {
        let inputs = Inputs { components: created_psm(anchor_tx()), ..Inputs::new(vec![], vec![]) };
        let err = inputs
            .changes(&block(30_000_000, vec![]))
            .unwrap_err();
        assert_eq!(
            err.to_string(),
            "the block creating the component does not reset the allowance"
        );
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
    #[case::other_policy(
        b"add:7".as_slice(),
        "balance store value add:7 of 0x1601843c5e9bc251a3272907010afa41fa18347e:820c137fa70c8691f0e44dc420a5e53c168921dc has policy add, not set or sum"
    )]
    #[case::not_decimal(
        b"set:abc".as_slice(),
        "balance store value set:abc of 0x1601843c5e9bc251a3272907010afa41fa18347e:820c137fa70c8691f0e44dc420a5e53c168921dc: amount is not a decimal integer"
    )]
    #[case::not_utf8(
        [0xff].as_slice(),
        "balance store value of 0x1601843c5e9bc251a3272907010afa41fa18347e:820c137fa70c8691f0e44dc420a5e53c168921dc is not UTF-8"
    )]
    fn test_store_amount_rejects_malformed_values(#[case] value: &[u8], #[case] expected: &str) {
        let key = balance_key(ID, USDS.as_slice());
        assert_eq!(
            store_amount(&key, value)
                .unwrap_err()
                .to_string(),
            expected
        );
    }

    #[rstest]
    #[case::set(b"set:7".as_slice(), 7)]
    #[case::sum(b"sum:-42".as_slice(), -42)]
    #[case::get_mode_read(b"1000".as_slice(), 1000)]
    fn test_store_amount_reads_delta_and_get_mode_values(
        #[case] value: &[u8],
        #[case] expected: i64,
    ) {
        let key = balance_key(ID, USDS.as_slice());
        assert_eq!(store_amount(&key, value).unwrap(), BigInt::from(expected));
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

    /// A block that moves the pocket always carries the allowance with the new pocket, from the
    /// absolute entry, whether or not the store wrote a delta for it and whether or not the value
    /// changed, and the USDC balance as min(pocket balance, allowance).
    #[rstest]
    #[case::from_the_psm_with_zero_allowance(PSM, NEW_POCKET, Some(("set:0", "set:0")), 0, vec![0])]
    #[case::from_the_psm_without_allowance_delta(PSM, NEW_POCKET, None, 0, vec![0])]
    #[case::between_pockets_with_equal_allowances(
        NEW_POCKET,
        OTHER_POCKET,
        Some(("set:777", "set:777")),
        777,
        hex!("0309").to_vec()
    )]
    fn test_pocket_set_emits_the_allowance_even_unchanged(
        #[case] old: Address,
        #[case] new: Address,
        #[case] allowance_change: Option<(&str, &str)>,
        #[case] allowance: u64,
        #[case] expected: Vec<u8>,
    ) {
        let later = block(
            30_000_000,
            vec![tx(hash(5), 1, 10, 19, vec![pocket_set_log(old, new, 900, 12)])],
        );
        let mut store = vec![store_delta(12, USDC, "set:123456")];
        store.extend(allowance_change.map(|(old, new)| allowance_delta(12, old, new)));
        let inputs = Inputs {
            absolutes: vec![entry(12, 1), allowance_entry(12, 1, allowance)],
            pocket: Some(new),
            before: vec![(ALLOWANCE_TOKEN.to_vec(), allowance.try_into().unwrap())],
            ..Inputs::new(store, vec![])
        };
        let changes = inputs.changes(&later).unwrap();
        assert_eq!(changes.len(), 1);
        assert_eq!(
            attributes(&changes[0]),
            vec![
                ("pocket".into(), new.to_vec(), UPDATE),
                ("usdc_pocket_allowance".into(), expected.clone(), UPDATE),
            ]
        );
        assert_eq!(usdc_balances(&changes), vec![(1, expected)]);
    }

    /// A pocket set back to the PSM gives the PSM's USDC balance, not bounded by the zeroed
    /// allowance.
    #[test]
    fn test_pocket_set_back_to_the_psm_gives_the_psm_balance() {
        let later = block(
            30_000_000,
            vec![tx(hash(5), 1, 10, 19, vec![pocket_set_log(NEW_POCKET, PSM, 900, 12)])],
        );
        let store = vec![store_delta(12, USDC, "set:900"), allowance_delta(12, "set:777", "set:0")];
        let inputs = Inputs {
            absolutes: vec![entry(12, 1), allowance_entry(12, 1, 0)],
            ..Inputs::new(store, vec![])
        };
        let changes = inputs.changes(&later).unwrap();
        assert_eq!(allowance_updates(&changes), vec![(1, vec![0], UPDATE)]);
        // 900 = 0x0384
        assert_eq!(usdc_balances(&changes), vec![(1, hex!("0384").to_vec())]);
    }

    /// While the pocket is not the PSM, a USDC transfer gives min(pocket balance, allowance), with
    /// the allowance read from the store when the block leaves it unchanged; while the pocket is
    /// the PSM, it gives the balance.
    #[rstest]
    #[case::under_the_allowance(NEW_POCKET, 5000, hex!("03e8").to_vec())]
    #[case::over_the_allowance(NEW_POCKET, 600, hex!("0258").to_vec())]
    #[case::pocket_is_the_psm(PSM, 0, hex!("03e8").to_vec())]
    fn test_usdc_transfer_gives_the_payable_usdc(
        #[case] pocket: Address,
        #[case] allowance: i64,
        #[case] expected: Vec<u8>,
    ) {
        let later = block(30_000_000, vec![]);
        let inputs = Inputs {
            pocket: Some(pocket),
            before: vec![(ALLOWANCE_TOKEN.to_vec(), allowance)],
            ..Inputs::new(vec![store_delta(12, USDC, "sum:1000")], vec![entry(12, 1)])
        };
        let changes = inputs.changes(&later).unwrap();
        assert_eq!(usdc_balances(&changes), vec![(1, expected)]);
    }

    /// In an anchor block whose later transaction moves the pocket away from the seeded PSM, the
    /// seed is the PSM's balance and the move gives the new pocket's payable USDC.
    #[test]
    fn test_anchor_seed_before_a_pocket_set_is_the_seeded_pockets() {
        let creation = block(
            21452622,
            vec![
                tx(CREATION_TX, 87, 20, 39, vec![]),
                tx(hash(5), 88, 40, 49, vec![pocket_set_log(PSM, NEW_POCKET, 0, 41)]),
            ],
        );
        let store = vec![
            store_delta(20, USDC, "set:11"),
            store_delta(41, USDC, "set:123456"),
            allowance_delta(41, "", "set:777"),
        ];
        let inputs = Inputs {
            components: created_psm(anchor_tx()),
            absolutes: vec![entry(20, 87), entry(41, 88), allowance_entry(41, 88, 777)],
            pocket: Some(NEW_POCKET),
            ..Inputs::new(store, vec![])
        };
        let changes = inputs.changes(&creation).unwrap();
        assert_eq!(usdc_balances(&changes), vec![(87, vec![11]), (88, hex!("0309").to_vec())]);
    }

    /// In an anchor block whose later transaction moves an external seeded pocket, the store has no
    /// allowance yet at the seed. The seed then gives zero, and the move the new pocket's payable
    /// USDC.
    #[test]
    fn test_anchor_seed_of_a_replaced_external_pocket_is_zero() {
        let creation = block(
            21452622,
            vec![
                tx(CREATION_TX, 87, 20, 39, vec![]),
                tx(hash(5), 88, 40, 49, vec![pocket_set_log(OTHER_POCKET, NEW_POCKET, 0, 41)]),
            ],
        );
        let store = vec![
            store_delta(20, USDC, "set:11"),
            store_delta(41, USDC, "set:123456"),
            allowance_delta(41, "", "set:777"),
        ];
        let mut config = base_config();
        config.pocket = OTHER_POCKET;
        let inputs = Inputs {
            config,
            components: created_psm(anchor_tx()),
            absolutes: vec![entry(20, 87), entry(41, 88), allowance_entry(41, 88, 777)],
            pocket: Some(NEW_POCKET),
            ..Inputs::new(store, vec![])
        };
        let changes = inputs.changes(&creation).unwrap();
        // 777 = 0x0309
        assert_eq!(usdc_balances(&changes), vec![(87, vec![0]), (88, hex!("0309").to_vec())]);
    }

    /// Outside a replaced seed, a USDC delta of an external pocket needs its stored allowance.
    #[rstest]
    #[case::anchor_block(block(21452622, vec![tx(CREATION_TX, 87, 20, 39, vec![])]))]
    #[case::later_block(block(30_000_000, vec![]))]
    fn test_usdc_delta_without_an_allowance_is_an_error(#[case] input: eth::v2::Block) {
        let inputs = Inputs {
            absolutes: vec![allowance_entry(20, 87, 5)],
            pocket: Some(NEW_POCKET),
            ..Inputs::new(vec![store_delta(20, USDC, "set:11")], vec![])
        };
        let err = inputs.changes(&input).unwrap_err();
        assert_eq!(
            err.to_string(),
            format!("no usdc_pocket_allowance stored under {}", balance_key(ID, ALLOWANCE_TOKEN))
        );
    }

    #[test]
    fn test_allowance_delta_without_a_usdc_balance_is_an_error() {
        let later = block(30_000_000, vec![]);
        let inputs = Inputs {
            pocket: Some(NEW_POCKET),
            ..Inputs::new(vec![allowance_delta(12, "set:9", "sum:5")], vec![entry(12, 1)])
        };
        let err = inputs.changes(&later).unwrap_err();
        assert_eq!(
            err.to_string(),
            format!("no USDC balance stored under {}", balance_key(ID, USDC.as_slice()))
        );
    }
}
