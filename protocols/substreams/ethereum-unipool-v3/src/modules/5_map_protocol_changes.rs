//! The block's changes for the indexer: new pairs, their attribute changes per transaction, the
//! beacon's implementation on every pair, and the pairs' absolute token balances.

use std::{
    cell::RefCell,
    collections::{BTreeMap, HashMap},
};

use anyhow::Result;
use substreams::{
    pb::substreams::StoreDeltas,
    store::{StoreGet, StoreGetProto, StoreGetRaw},
};
use substreams_ethereum::pb::eth::v2 as eth;
use tycho_substreams::{
    balances::aggregate_balances_changes,
    prelude::{
        Attribute, BlockBalanceDeltas, BlockChanges, ChangeType, EntityChanges, ImplementationType,
        ProtocolComponent, TransactionChangesBuilder,
    },
};

use crate::{
    layout::Word,
    modules::{
        component_id, index_key, named_key, owner_key, slot_key,
        store_implementation::IMPLEMENTATION_KEY,
    },
    owners::{written_ticks, Owner},
    pb::unipool::v3::{Pair, PairTx, PairTxs, Pairs, Transaction, Upgrades},
    state::{pair_tx_changes, scalar_slots, Slots},
};

/// The protocol type of every component.
pub const PROTOCOL_TYPE: &str = "unipool_v3_pair";

/// The attribute naming the implementation behind the beacon, 20 bytes.
pub const IMPLEMENTATION_ATTRIBUTE: &str = "implementation";

/// What `map_protocol_changes` reads from its stores.
pub trait Reads {
    /// A pair slot as of `ordinal` of this block.
    fn slot_at(&self, ordinal: u64, pair: &[u8], slot: &Word) -> Word;
    /// The owner of a pair slot, if it is one of a named tick's own, as of the end of this block.
    fn owner(&self, pair: &[u8], slot: &Word) -> Option<Owner>;
    /// Whether a naming event of the pair named `tick`, in this block or before.
    fn named(&self, pair: &[u8], tick: i32) -> bool;
    /// The beacon's implementation as of `ordinal`.
    fn implementation_at(&self, ordinal: u64) -> Vec<u8>;
    /// The pair at a position of the factory's list.
    fn pair_at(&self, index: u64) -> Option<Pair>;
}

struct StoreReads {
    /// The implementation behind the beacon at the initial block.
    initial_implementation: Vec<u8>,
    pairs: StoreGetProto<Pair>,
    implementation: StoreGetRaw,
    slots: StoreGetRaw,
}

impl Reads for StoreReads {
    fn slot_at(&self, ordinal: u64, pair: &[u8], slot: &Word) -> Word {
        to_word(
            self.slots
                .get_at(ordinal, slot_key(pair, slot)),
        )
    }

    fn owner(&self, pair: &[u8], slot: &Word) -> Option<Owner> {
        self.slots
            .get_last(owner_key(pair, slot))
            .map(|value| Owner::decode(&value))
    }

    fn named(&self, pair: &[u8], tick: i32) -> bool {
        self.slots
            .has_last(named_key(pair, tick))
    }

    fn implementation_at(&self, ordinal: u64) -> Vec<u8> {
        self.implementation
            .get_at(ordinal, IMPLEMENTATION_KEY)
            .unwrap_or_else(|| self.initial_implementation.clone())
    }

    fn pair_at(&self, index: u64) -> Option<Pair> {
        self.pairs.get_last(index_key(index))
    }
}

/// A stored slot value: 32 bytes as written, or zero when never written.
pub fn to_word(value: Option<Vec<u8>>) -> Word {
    let mut word = [0u8; 32];
    if let Some(value) = value {
        // Firehose writes full words; a shorter value is right-aligned
        let n = value.len().min(32);
        word[32 - n..].copy_from_slice(&value[value.len() - n..]);
    }
    word
}

#[expect(clippy::too_many_arguments, reason = "one parameter per input of the manifest")]
#[substreams::handlers::map]
pub fn map_protocol_changes(
    params: String,
    block: eth::Block,
    pairs_created: Pairs,
    upgrades: Upgrades,
    pair_txs: PairTxs,
    balance_deltas: BlockBalanceDeltas,
    pairs: StoreGetProto<Pair>,
    implementation: StoreGetRaw,
    slots: StoreGetRaw,
    balances: StoreDeltas,
) -> Result<BlockChanges> {
    let initial_implementation = hex::decode(params)?;
    let reads = StoreReads { initial_implementation, pairs, implementation, slots };
    Ok(block_changes(
        &block,
        &pairs_created,
        &upgrades,
        &pair_txs,
        balance_deltas,
        balances,
        &reads,
    ))
}

/// The handler's work, on any [`Reads`]: the state changes, then the absolute balances.
pub fn block_changes(
    block: &eth::Block,
    pairs_created: &Pairs,
    upgrades: &Upgrades,
    pair_txs: &PairTxs,
    balance_deltas: BlockBalanceDeltas,
    balance_store_deltas: StoreDeltas,
    reads: &impl Reads,
) -> BlockChanges {
    let mut builders = state_changes(pairs_created, upgrades, pair_txs, reads);
    for (_, (tx, balances)) in aggregate_balances_changes(balance_store_deltas, balance_deltas) {
        let builder = builders
            .entry(tx.index)
            .or_insert_with(|| TransactionChangesBuilder::new(&tx));
        for change in balances
            .values()
            .flat_map(|by_token| by_token.values())
        {
            builder.add_balance_change(change);
        }
    }
    BlockChanges {
        block: Some(block.into()),
        changes: builders
            .into_values()
            .filter_map(TransactionChangesBuilder::build)
            .collect(),
        ..Default::default()
    }
}

/// Everything but the balances, one builder per transaction index.
pub fn state_changes(
    pairs_created: &Pairs,
    upgrades: &Upgrades,
    pair_txs: &PairTxs,
    reads: &impl Reads,
) -> BTreeMap<u64, TransactionChangesBuilder> {
    let mut builders: BTreeMap<u64, TransactionChangesBuilder> = BTreeMap::new();

    // components, with the implementation they run
    let mut created: HashMap<Vec<u8>, (Vec<u8>, u64)> = HashMap::new();
    for pair in &pairs_created.pairs {
        let tx = pair
            .tx
            .as_ref()
            .expect("a pair carries its creation tx");
        created.insert(pair.address.clone(), (tx.hash.clone(), pair.log_ordinal));
        let id = component_id(&pair.address);
        // no contract: the simulation is native and reads no account, so the indexer stores none
        let component = ProtocolComponent::new(&id)
            .with_tokens(&[&pair.token0, &pair.token1])
            .as_swap_type(PROTOCOL_TYPE, ImplementationType::Custom);
        let b = builder(&mut builders, &pair.tx);
        b.add_protocol_component(&component);
        b.add_entity_change(&EntityChanges {
            component_id: id,
            attributes: vec![Attribute {
                name: IMPLEMENTATION_ATTRIBUTE.to_string(),
                value: reads.implementation_at(pair.log_ordinal),
                change: ChangeType::Creation.into(),
            }],
        });
    }

    // state, per transaction of each pair
    let scalars = scalar_slots();
    for pair_tx in &pair_txs.txs {
        // Deployment assumption: the factory deploys and initializes a pair in one transaction
        // (`createPairWithConfig`; 40 pair slots written at each creation, Ethereum block 26527061
        // and Arbitrum blocks 529160823 and 529163638), so the transaction of its `PairCreated`
        // creates its scalars. A pair initialized in a later transaction would carry no scalar
        // attribute until then, and the simulation's decoder refuses a snapshot without them.
        let is_creation = created
            .get(&pair_tx.pair)
            .is_some_and(|(hash, _)| {
                pair_tx
                    .tx
                    .as_ref()
                    .is_some_and(|tx| &tx.hash == hash)
            });
        let changes = tx_changes(pair_tx, reads, &scalars, is_creation);
        let id = component_id(&pair_tx.pair);
        let b = builder(&mut builders, &pair_tx.tx);
        if !changes.attributes.is_empty() {
            b.add_entity_change(&EntityChanges {
                component_id: id.clone(),
                attributes: changes.attributes,
            });
        }
        if let Some(paused) = changes.paused {
            b.change_component_pause_state(&id, paused);
        }
    }

    // a new implementation reaches every pair created before it
    for upgrade in &upgrades.upgrades {
        for index in 0.. {
            let Some(pair) = reads.pair_at(index) else { break };
            if created
                .get(&pair.address)
                .is_some_and(|(_, ordinal)| *ordinal > upgrade.ordinal)
            {
                continue;
            }
            let b = builder(&mut builders, &upgrade.tx);
            b.add_entity_change(&EntityChanges {
                component_id: component_id(&pair.address),
                attributes: vec![Attribute {
                    name: IMPLEMENTATION_ATTRIBUTE.to_string(),
                    value: upgrade.implementation.clone(),
                    change: ChangeType::Update.into(),
                }],
            });
        }
    }
    builders
}

/// The builder of a transaction, created on first use.
fn builder<'a>(
    builders: &'a mut BTreeMap<u64, TransactionChangesBuilder>,
    tx: &Option<Transaction>,
) -> &'a mut TransactionChangesBuilder {
    let tx: tycho_substreams::prelude::Transaction = tx
        .as_ref()
        .expect("every message of the package carries its transaction")
        .into();
    builders
        .entry(tx.index)
        .or_insert_with(|| TransactionChangesBuilder::new(&tx))
}

/// The pair's storage before a transaction, each slot read from the store once: a tick's
/// entities, its slots and the owners' bitmap words read the same slots several times.
struct BeforeTx<'a, R> {
    reads: &'a R,
    pair: &'a [u8],
    ordinal: u64,
    memo: RefCell<HashMap<Word, Word>>,
}

impl<R: Reads> Slots for BeforeTx<'_, R> {
    fn word(&self, slot: &Word) -> Word {
        if let Some(word) = self.memo.borrow().get(slot) {
            return *word;
        }
        let word = self
            .reads
            .slot_at(self.ordinal, self.pair, slot);
        self.memo
            .borrow_mut()
            .insert(*slot, word);
        word
    }
}

/// One transaction's changes to a pair: the scalars it wrote and the ticks its written slots and
/// its logs bring in (`owners::written_ticks`), each read before and after it. The owners and
/// markers are read as of the end of the block, so a tick named later in the block is found too.
fn tx_changes(
    pair_tx: &PairTx,
    reads: &impl Reads,
    scalars: &HashMap<Word, Vec<(&'static str, &'static crate::layout::Field)>>,
    is_creation: bool,
) -> crate::state::PairTxChanges {
    let writes: HashMap<Word, Word> = pair_tx
        .writes
        .iter()
        .map(|write| (to_word(Some(write.slot.clone())), to_word(Some(write.value.clone()))))
        .collect();
    let pair = pair_tx.pair.as_slice();
    let before = BeforeTx { reads, pair, ordinal: pair_tx.begin_ordinal, memo: RefCell::default() };
    let ticks = written_ticks(
        &writes,
        &pair_tx.logged_ticks,
        &pair_tx.ticks,
        &before,
        |slot| reads.owner(pair, slot),
        |tick| reads.named(pair, tick),
    );
    pair_tx_changes(&before, &writes, &ticks, scalars, is_creation)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        layout::{
            add, bitmap_index, int_key, mapping_slot, tick_id, token_slot, uint_key,
            TOKEN_EXEC_BITMAP, TOKEN_EXEC_TICK_DEAD, TOKEN_EXEC_VERSIONS,
        },
        owners::static_owners,
        pb::unipool::v3::{SlotWrite, Upgrade},
    };

    #[derive(Default)]
    struct Mock {
        slots: HashMap<(Vec<u8>, Word), Word>,
        owners: HashMap<(Vec<u8>, Word), Owner>,
        named: Vec<(Vec<u8>, i32)>,
        pairs: Vec<Pair>,
        implementation: Vec<u8>,
    }

    impl Mock {
        /// The store of a pair whose naming events named these ticks: their markers and owners.
        fn named(pair: &[u8], ticks: &[i32]) -> Self {
            let mut mock = Self::default();
            for &tick in ticks {
                mock.named.push((pair.to_vec(), tick));
                for (slot, owner) in static_owners(tick) {
                    mock.owners
                        .insert((pair.to_vec(), slot), owner);
                }
            }
            mock
        }
    }

    impl Reads for Mock {
        fn slot_at(&self, _ordinal: u64, pair: &[u8], slot: &Word) -> Word {
            self.slots
                .get(&(pair.to_vec(), *slot))
                .copied()
                .unwrap_or([0; 32])
        }
        fn owner(&self, pair: &[u8], slot: &Word) -> Option<Owner> {
            self.owners
                .get(&(pair.to_vec(), *slot))
                .copied()
        }
        fn named(&self, pair: &[u8], tick: i32) -> bool {
            self.named
                .contains(&(pair.to_vec(), tick))
        }
        fn implementation_at(&self, _ordinal: u64) -> Vec<u8> {
            self.implementation.clone()
        }
        fn pair_at(&self, index: u64) -> Option<Pair> {
            self.pairs
                .get(usize::try_from(index).ok()?)
                .cloned()
        }
    }

    fn tx(index: u64) -> Option<Transaction> {
        Some(Transaction {
            hash: vec![u8::try_from(index).unwrap(); 32],
            index,
            ..Default::default()
        })
    }

    /// A transaction of a pair that writes `writes` and whose logs name `logged`, none of them by a
    /// naming event.
    fn pair_tx(index: u64, pair: &[u8], writes: &[(Word, Word)], logged: &[i32]) -> PairTx {
        PairTx {
            tx: tx(index),
            pair: pair.to_vec(),
            writes: writes
                .iter()
                .map(|(slot, value)| SlotWrite {
                    slot: slot.to_vec(),
                    value: value.to_vec(),
                    ordinal: 10 * index + 1,
                })
                .collect(),
            logged_ticks: logged.to_vec(),
            begin_ordinal: 10 * index,
            ..Default::default()
        }
    }

    fn attributes(
        builders: BTreeMap<u64, TransactionChangesBuilder>,
        index: u64,
    ) -> Vec<(String, String, i32)> {
        let mut out: Vec<(String, String, i32)> = builders
            .into_iter()
            .filter(|(i, _)| *i == index)
            .filter_map(|(_, b)| b.build())
            .flat_map(|changes| changes.entity_changes)
            .flat_map(|entity| {
                entity
                    .attributes
                    .into_iter()
                    .map(move |a| (entity.component_id.clone(), a.name, a.change))
            })
            .collect();
        out.sort();
        out
    }

    /// Side 1's tick -49, its dead leg tagged with the pot (tick -49 is odd: its dead leg is bits
    /// 192-255 of its versions word), and the pot's word of its bucket at version 0.
    fn tagged_dead_leg() -> (Word, Word, Word) {
        let versions = mapping_slot(&int_key(-25), &token_slot(1, TOKEN_EXEC_VERSIONS));
        let mut tagged = [0u8; 32];
        tagged[7] = 13;
        let pot = add(
            &mapping_slot(&tick_id(-49, &uint_key(0)), &token_slot(1, TOKEN_EXEC_TICK_DEAD)),
            7,
        );
        (versions, tagged, pot)
    }

    /// A tick an earlier block named, its bucket written now by a fill (no naming event): the
    /// fill's `OrderFilled` names the tick, so its attributes change.
    #[test]
    fn test_rereads_a_named_tick_a_fill_logs_without_naming_it() {
        let pair = vec![0x11; 20];
        let (versions, tagged, pot) = tagged_dead_leg();
        let mut mock = Mock::named(&pair, &[-49]);
        mock.slots
            .insert((pair.clone(), versions), tagged);
        let pair_txs = PairTxs { txs: vec![pair_tx(3, &pair, &[(pot, [5; 32])], &[-49])] };
        let builders = state_changes(&Pairs::default(), &Upgrades::default(), &pair_txs, &mock);
        assert_eq!(
            attributes(builders, 3),
            vec![(
                component_id(&pair),
                "exec1/-49/dead/pot_norm".to_string(),
                ChangeType::Update as i32
            )]
        );
    }

    /// A sweep that finds a sub-bucket worth nothing clears the tick's `execBitmap` bit and logs
    /// nothing about it (`UniPoolPairSweep.sol:995-998`, `:1024-1033`): the bitmap word's owner and
    /// the changed bit bring the tick in.
    #[test]
    fn test_rereads_a_named_tick_whose_bit_an_unlogged_write_clears() {
        let pair = vec![0x11; 20];
        let (versions, tagged, _) = tagged_dead_leg();
        let index = bitmap_index(-49);
        let map_word =
            mapping_slot(&uint_key(u64::from(index >> 8)), &token_slot(1, TOKEN_EXEC_BITMAP));
        let mut set = [0u8; 32];
        set[31 - (index & 0xff) as usize / 8] = 1 << (index % 8);
        let mut mock = Mock::named(&pair, &[-49]);
        mock.slots
            .insert((pair.clone(), versions), tagged);
        mock.slots
            .insert((pair.clone(), map_word), set);
        let pair_txs = PairTxs { txs: vec![pair_tx(3, &pair, &[(map_word, [0; 32])], &[])] };
        let builders = state_changes(&Pairs::default(), &Upgrades::default(), &pair_txs, &mock);
        assert_eq!(
            attributes(builders, 3),
            vec![(
                component_id(&pair),
                "exec1/-49/populated".to_string(),
                ChangeType::Update as i32
            )]
        );
    }

    /// A cell written by a transaction that names nothing, earlier in the block than the deposit
    /// that names its tick: the markers and owners are read as of the end of the block, so the
    /// cell is found, as a scan of every tick named by the end of the block finds it.
    #[test]
    fn test_reads_a_tick_named_later_in_its_block() {
        let pair = vec![0x11; 20];
        let cell = static_owners(451)[0].0;
        let mock = Mock::named(&pair, &[451]);
        let mut deposit = pair_tx(4, &pair, &[], &[451]);
        deposit.ticks = vec![451];
        let pair_txs = PairTxs { txs: vec![pair_tx(3, &pair, &[(cell, [7; 32])], &[]), deposit] };
        let builders = state_changes(&Pairs::default(), &Upgrades::default(), &pair_txs, &mock);
        let id = component_id(&pair);
        let created = ChangeType::Creation as i32;
        assert_eq!(
            attributes(builders, 3),
            vec![
                (id.clone(), "cells/451/idle0".to_string(), created),
                (id, "cells/451/idle1".to_string(), created)
            ]
        );
    }

    /// A tick that only a bucket event names, which no naming event ever named, is not read: no
    /// tick holds storage before a naming event names it, and the scan of every named tick did
    /// not read it either.
    #[test]
    fn test_leaves_out_a_logged_tick_no_naming_event_named() {
        let pair = vec![0x11; 20];
        let (versions, tagged, pot) = tagged_dead_leg();
        let mut mock = Mock::named(&pair, &[451]);
        mock.slots
            .insert((pair.clone(), versions), tagged);
        let pair_txs = PairTxs { txs: vec![pair_tx(3, &pair, &[(pot, [5; 32])], &[-49])] };
        let builders = state_changes(&Pairs::default(), &Upgrades::default(), &pair_txs, &mock);
        assert_eq!(attributes(builders, 3), vec![]);
    }

    /// An upgrade reaches every pair created before it, not one created later in the block; that
    /// one is created with the implementation as of its own creation, and its creation
    /// transaction creates every scalar.
    #[test]
    fn test_an_upgrade_reaches_the_pairs_created_before_it() {
        let old = Pair {
            address: vec![0xaa; 20],
            index: 0,
            log_ordinal: 1,
            tx: tx(1),
            ..Default::default()
        };
        let new = Pair {
            address: vec![0xbb; 20],
            token0: vec![1; 20],
            token1: vec![2; 20],
            index: 1,
            log_ordinal: 60,
            tx: tx(7),
        };
        let mock = Mock {
            pairs: vec![old.clone(), new.clone()],
            implementation: vec![0x99; 20],
            ..Default::default()
        };
        let upgrades = Upgrades {
            upgrades: vec![Upgrade { implementation: vec![0x99; 20], tx: tx(5), ordinal: 50 }],
        };
        let creation = PairTxs {
            txs: vec![PairTx {
                tx: tx(7),
                pair: new.address.clone(),
                begin_ordinal: 55,
                ..Default::default()
            }],
        };
        let pairs = Pairs { pairs: vec![new.clone()] };

        let fanned = attributes(state_changes(&pairs, &upgrades, &creation, &mock), 5);
        assert_eq!(
            fanned,
            vec![(
                component_id(&old.address),
                IMPLEMENTATION_ATTRIBUTE.to_string(),
                ChangeType::Update as i32
            )]
        );

        let created = attributes(state_changes(&pairs, &upgrades, &creation, &mock), 7);
        // 46 pair and 28 token attributes a side, and the implementation
        assert_eq!(created.len(), 46 + 2 * 28 + 1);
        assert!(created
            .iter()
            .all(|(id, _, change)| *id == component_id(&new.address) &&
                *change == ChangeType::Creation as i32));
    }

    /// A pair's component has the pair's address as id, its tokens in the pair's own order, and no
    /// contract: the indexer links a component's contracts to accounts it stores, and this package
    /// stores none.
    #[test]
    fn test_creates_a_component_without_contracts() {
        let pair = Pair {
            address: vec![0xbb; 20],
            token0: vec![2; 20],
            token1: vec![1; 20],
            index: 0,
            log_ordinal: 3,
            tx: tx(1),
        };
        let mock = Mock { pairs: vec![pair.clone()], ..Default::default() };
        let pairs = Pairs { pairs: vec![pair.clone()] };
        let components: Vec<_> =
            state_changes(&pairs, &Upgrades::default(), &PairTxs::default(), &mock)
                .into_values()
                .filter_map(|b| b.build())
                .flat_map(|changes| changes.component_changes)
                .collect();
        assert_eq!(components.len(), 1);
        assert_eq!(components[0].id, component_id(&pair.address));
        assert_eq!(components[0].tokens, vec![pair.token0, pair.token1]);
        assert!(components[0].contracts.is_empty());
    }
}
