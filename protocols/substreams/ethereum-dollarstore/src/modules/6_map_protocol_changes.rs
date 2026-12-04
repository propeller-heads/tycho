use std::collections::{BTreeMap, HashMap, HashSet};

use anyhow::Result;
use itertools::Itertools;
use substreams::{
    prelude::*,
    store::{StoreGetArray, StoreGetRaw},
};
use substreams_ethereum::pb::eth::v2::{self as eth};
use tycho_substreams::prelude::*;

use crate::{chainlink, common::*, pair_state::*, trace};

#[substreams::handlers::map]
fn map_protocol_changes(
    params: String,
    block: eth::Block,
    new_components: BlockTransactionProtocolComponents,
    assets: StoreGetArray<String>,
    slot_store: StoreGetRaw,
    sources: StoreGetRaw,
    rounds: StoreGetRaw,
) -> Result<BlockChanges> {
    let config = config(&params)?;
    require_reviewed(&config)?;
    let dollar_store = &config.dollar_store;
    let mut changes: HashMap<u64, TransactionChangesBuilder> = HashMap::new();

    // New components.
    let created_in: HashMap<u64, Vec<&ProtocolComponent>> = new_components
        .tx_components
        .iter()
        .filter_map(|tc| Some((tc.tx.as_ref()?.index, tc.components.iter().collect())))
        .collect();
    for tx in block.transactions() {
        let Some(components) = created_in.get(&(tx.index as u64)) else { continue };
        let builder = changes
            .entry(tx.index as u64)
            .or_insert_with(|| TransactionChangesBuilder::new(&Transaction::from(tx)));
        for component in components {
            builder.add_protocol_component(component);
        }
    }

    let followed = followed_feeds(assets.get_last(ASSETS_KEY));
    let (written, aggregators) =
        triggers(dollar_store, &followed, |feed| sources.get_last(feed_key(feed)));
    let at = |ordinal| StateAt { slots: &slot_store, rounds: &rounds, ordinal };
    derive_pairs(
        block.transactions(),
        |tx| changes_pairs(tx, &written, &aggregators, dollar_store),
        |tx| created_in.contains_key(&(tx.index as u64)),
        |ordinal| pairs(assets.get_at(ordinal, ASSETS_KEY)),
        |ordinal, tokens| pair_attributes(&at(ordinal), tokens, &config.reviewed_implementations),
        |tx, tokens, before, after| {
            let builder = changes
                .entry(tx.index as u64)
                .or_insert_with(|| TransactionChangesBuilder::new(&Transaction::from(tx)));
            let component_id = pair_id(dollar_store, &tokens[0], &tokens[1]);
            emit_pair_changes(builder, &component_id, tokens, before, after);
        },
    );

    Ok(BlockChanges {
        block: Some((&block).into()),
        changes: changes
            .drain()
            .sorted_unstable_by_key(|(index, _)| *index)
            .filter_map(|(_, builder)| builder.build())
            .collect(),
        ..Default::default()
    })
}

/// The accounts whose storage writes can change a pair (the store, every followed feed proxy and
/// each feed's current source) and the sources, whose logs carry the feeds' rounds. `source_of`
/// gives a feed's stored source at the end of the block. A feed with no source stays in the first
/// set: a feed that loses its source in this block has none by then, and the transaction where it
/// loses it, which deletes its pairs' rounds, must still be selected.
fn triggers(
    dollar_store: &[u8],
    followed: &[Vec<u8>],
    source_of: impl Fn(&[u8]) -> Option<Vec<u8>>,
) -> (HashSet<Vec<u8>>, HashSet<Vec<u8>>) {
    let mut written: HashSet<Vec<u8>> = HashSet::from([dollar_store.to_vec()]);
    let mut aggregators: HashSet<Vec<u8>> = HashSet::new();
    for feed in followed {
        written.insert(feed.clone());
        if let Some(source) = source_of(feed) {
            if let Some(address) = chainlink::source_address(&source) {
                aggregators.insert(address.to_vec());
                written.insert(address.to_vec());
            }
        }
    }
    (written, aggregators)
}

/// Whether the transaction can change a pair, which only a transaction this selects can do.
/// `changes_pairs` selects it when a non-reverted call writes the storage of an account in
/// `written`. It also selects it when a store log lists an asset or changes a feed, as a no-op
/// `setPriceFeed` writes nothing. Last, it selects it when the transaction logs from one of the
/// `aggregators`; it scans those logs only when nothing else selected it.
fn changes_pairs(
    tx: &eth::TransactionTrace,
    written: &HashSet<Vec<u8>>,
    aggregators: &HashSet<Vec<u8>>,
    dollar_store: &[u8],
) -> bool {
    trace::storage_writes(tx).any(|change| written.contains(&change.address)) ||
        trace::logs(tx).any(|log| {
            feed_named(log, dollar_store).is_some() || aggregators.contains(&log.address)
        })
}

/// Re-derives every pair after each transaction `selected` picks, and passes `emit` the pair's
/// attributes before and after it. A pair `pairs_at` lists after the transaction but not before
/// it is new, and `emit` gets no attributes before. Every store `attributes_at` reads is written
/// only in a selected transaction, so a pair's attributes before a transaction are its
/// attributes after the previous selected one. Only the first selected transaction derives them
/// at its begin ordinal. The pair list grows only where `creates_pairs` holds, so `pairs_at` runs
/// once for the block and once per such transaction.
fn derive_pairs<'a>(
    transactions: impl Iterator<Item = &'a eth::TransactionTrace>,
    selected: impl Fn(&eth::TransactionTrace) -> bool,
    creates_pairs: impl Fn(&eth::TransactionTrace) -> bool,
    pairs_at: impl Fn(u64) -> Vec<[Vec<u8>; 2]>,
    attributes_at: impl Fn(u64, &[Vec<u8>; 2]) -> BTreeMap<String, Vec<u8>>,
    mut emit: impl FnMut(
        &eth::TransactionTrace,
        &[Vec<u8>; 2],
        Option<&BTreeMap<String, Vec<u8>>>,
        &BTreeMap<String, Vec<u8>>,
    ),
) {
    let mut last: HashMap<[Vec<u8>; 2], BTreeMap<String, Vec<u8>>> = HashMap::new();
    // In order of creation, so the changes come out in the same order every run.
    let mut current: Option<Vec<[Vec<u8>; 2]>> = None;
    for tx in transactions {
        if !selected(tx) {
            continue;
        }
        let before_list = current
            .take()
            .unwrap_or_else(|| pairs_at(tx.begin_ordinal));
        // `None`: every pair existed before the transaction.
        let (after_pairs, existed) = if creates_pairs(tx) {
            let existed: HashSet<[Vec<u8>; 2]> = before_list.into_iter().collect();
            (pairs_at(tx.end_ordinal), Some(existed))
        } else {
            (before_list, None)
        };
        for tokens in &after_pairs {
            let is_old = existed
                .as_ref()
                .is_none_or(|existed| existed.contains(tokens));
            let before = is_old.then(|| {
                last.remove(tokens)
                    .unwrap_or_else(|| attributes_at(tx.begin_ordinal, tokens))
            });
            let after = attributes_at(tx.end_ordinal, tokens);
            emit(tx, tokens, before.as_ref(), &after);
            last.insert(tokens.clone(), after);
        }
        current = Some(after_pairs);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::*;

    #[test]
    fn test_a_transaction_changes_pairs_by_each_trigger_and_only_by_them() {
        let written: HashSet<Vec<u8>> = [addr(STORE), addr(USDG_FEED), addr(AGGREGATOR)].into();
        let aggregators: HashSet<Vec<u8>> = [addr(AGGREGATOR)].into();
        let selects =
            |tx: &eth::TransactionTrace| changes_pairs(tx, &written, &aggregators, &addr(STORE));
        // A storage write of the store, of a feed proxy, or of an aggregator.
        for account in [STORE, USDG_FEED, AGGREGATOR] {
            assert!(selects(&tx_at(0, vec![], account, &[(12, false)])));
        }
        // Reverted, or of another account: not a trigger.
        assert!(!selects(&tx_at(0, vec![], STORE, &[(12, true)])));
        assert!(!selects(&tx_at(0, vec![], USDC, &[(12, false)])));
        // A round logged by an aggregator; a log of any other contract is not one.
        let logging = |log: eth::Log| tx_at(0, vec![log], USDC, &[]);
        let plain = |emitter: &str| eth::Log { address: addr(emitter), ..Default::default() };
        assert!(selects(&logging(plain(AGGREGATOR))));
        assert!(!selects(&logging(plain(USDG_FEED))));
        // A store listing or feed change, even one that writes nothing; another contract's is not.
        assert!(selects(&logging(asset_listed_log(STORE, 1))));
        assert!(selects(&logging(price_feed_updated_log(STORE))));
        assert!(!selects(&logging(asset_listed_log(USDC, 1))));
        assert!(!selects(&logging(plain(STORE))));
    }

    #[test]
    fn test_every_followed_feed_and_its_source_are_triggers() {
        let aggregator = addr(AGGREGATOR);
        let source = usdc_feed_source();
        let (unread, never_read) = (addr(&"33".repeat(20)), addr(&"44".repeat(20)));
        let followed = [addr(USDG_FEED), unread.clone(), never_read.clone()];
        let (written, aggregators) = triggers(&addr(STORE), &followed, |feed| {
            if feed == addr(USDG_FEED).as_slice() {
                Some(source.clone())
            } else if feed == unread.as_slice() {
                // A feed that could not be read is stored with an empty source.
                Some(vec![])
            } else {
                None
            }
        });
        assert_eq!(
            written,
            [addr(STORE), addr(USDG_FEED), unread, never_read, aggregator.clone()].into()
        );
        assert_eq!(aggregators, [aggregator].into());
    }

    /// What `derive_pairs` emits for `transactions`, as (transaction index, pair, whether it is
    /// new), when the pair list grows at `listings`: each listing transaction's index with the
    /// pairs listed by its end.
    fn derived(
        transactions: &[eth::TransactionTrace],
        listings: &[(u32, Vec<[Vec<u8>; 2]>)],
    ) -> Vec<(u32, [Vec<u8>; 2], bool)> {
        let pairs_at = |ordinal: u64| {
            listings
                .iter()
                .rev()
                .find(|(index, _)| {
                    transactions
                        .iter()
                        .any(|tx| tx.index == *index && tx.end_ordinal <= ordinal)
                })
                .map(|(_, pairs)| pairs.clone())
                .unwrap_or_default()
        };
        let mut out = vec![];
        derive_pairs(
            transactions.iter(),
            |_| true,
            |tx| {
                listings
                    .iter()
                    .any(|(index, _)| *index == tx.index)
            },
            pairs_at,
            |ordinal, _| BTreeMap::from([("at".to_string(), ordinal.to_be_bytes().to_vec())]),
            |tx, tokens, before, _| out.push((tx.index, tokens.clone(), before.is_none())),
        );
        out
    }

    fn ordinals(tx: eth::TransactionTrace, begin: u64, end: u64) -> eth::TransactionTrace {
        eth::TransactionTrace { begin_ordinal: begin, end_ordinal: end, ..tx }
    }

    /// Two listings in one block that name the same feed: each listing's pairs start in its own
    /// transaction.
    #[test]
    fn test_each_listing_creates_its_pairs_in_its_own_transaction() {
        let (usdc_usdg, usdc_pyusd) = (pair_of(USDC, USDG), pair_of(USDC, PYUSD));
        let block = [
            ordinals(tx_at(0, vec![asset_listed_log(STORE, 1)], STORE, &[(5, false)]), 1, 10),
            ordinals(tx_at(1, vec![], STORE, &[(15, false)]), 11, 20),
            ordinals(tx_at(2, vec![asset_listed_log(STORE, 2)], STORE, &[(25, false)]), 21, 30),
        ];
        let listings =
            [(0, vec![usdc_usdg.clone()]), (2, vec![usdc_usdg.clone(), usdc_pyusd.clone()])];
        assert_eq!(
            derived(&block, &listings),
            vec![
                (0, usdc_usdg.clone(), true),
                (1, usdc_usdg.clone(), false),
                (2, usdc_usdg, false),
                (2, usdc_pyusd, true),
            ]
        );
    }

    /// A pair's state before a transaction is its state after the previous selected one: only the
    /// block's first selected transaction derives it at its begin ordinal.
    #[test]
    fn test_a_pair_carries_its_state_between_transactions() {
        let usdc_usds = pair_of(USDC, USDS);
        let block = [
            ordinals(tx_at(0, vec![], STORE, &[(5, false)]), 1, 10),
            ordinals(tx_at(1, vec![], STORE, &[(15, false)]), 11, 20),
        ];
        let mut befores = vec![];
        derive_pairs(
            block.iter(),
            |_| true,
            |_| false,
            |_| vec![usdc_usds.clone()],
            |ordinal, _| BTreeMap::from([("at".to_string(), vec![ordinal as u8])]),
            |_, _, before, _| befores.push(before.cloned()),
        );
        let at = |ordinal: u8| Some(BTreeMap::from([("at".to_string(), vec![ordinal])]));
        assert_eq!(befores, vec![at(1), at(10)]);
    }
}
