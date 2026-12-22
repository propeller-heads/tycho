//! Replays every transaction of the three pairs up to 4 December 2026 through the modules, and
//! checks the attributes and balances the indexer then holds against the pairs' state read on
//! chain.
//!
//! A fixture (`tests/fixtures/`) holds, per block and transaction, the pairs' storage changes
//! (`debug_traceTransaction`, `prestateTracer` in diff mode) and the logs the modules read, and the
//! state of each pair after its last transaction (storage and `balanceOf`, by RPC).
//!
//! Every transaction is also checked against a scan of every tick a naming event of its pair ever
//! named, on the storage the chain left before it: the attributes emitted are the scan's, and
//! every named tick whose entities change is among the ticks `owners::written_ticks` finds. The
//! recorded histories hold no block with two transactions of a pair, no transaction of two pairs,
//! no version past 0 and no loan, so synthetic histories exercise those too.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use serde::Deserialize;
use substreams::{
    pb::substreams::{store_delta::Operation, StoreDelta, StoreDeltas},
    scalar::BigInt,
};
use substreams_ethereum::pb::eth::v2 as eth;
use tycho_substreams::prelude::{BlockChanges, ChangeType};

use crate::{
    layout::{
        add, bitmap_index, exec_leg, int_key, main_slot, tick_id, uint_key, Word, BUCKET_WORDS,
        PAIR_FIELDS, TICK_DATA_WORDS,
    },
    modules::{
        component_id, index_key,
        map_balance_deltas::{balance_deltas, pair_tokens},
        map_pair_txs::pair_txs,
        map_pairs_created::pairs_created,
        map_protocol_changes::{block_changes, to_word, Reads},
        map_upgrades::upgrades,
        named_key, owner_key, pair_key, slot_key,
        store_pair_slots::pair_slot_writes,
        token_key,
    },
    owners::{written_ticks, Owner},
    pb::unipool::v3::{Pair, PairTxs, Pairs},
    state::{
        bucket_base, cell_slot, pair_tx_changes, scalar_slots, side_slots, tick_data_base,
        tick_entities, After, Slots,
    },
    ticks::{
        CLOSED_SLOT_SETTLED, EXEC_BUCKET_POT_UPDATED, LIQUIDITY_DEPOSITED, LOAN, ORDER_FILLED,
        ORDER_PLACED, TICK_DATA_UPDATED,
    },
};

const IMPLEMENTATION: &str = "0xe9a6bec51b484f5eb55b0528616e4378fa3080d7";

/// A word standing for a contract the package does not index, and the topic of `Upgraded(address)`.
const FOREIGN: &str = "0x0000000000000000000000000000000000000000000000000000000000000000";
const UPGRADED: &str = "0xbc7cd75a20ee27fd9adebab32041f755214dbc6bffa90cc0225b39da2e5c2d3b";

#[derive(Deserialize)]
struct History {
    factory: String,
    beacon: String,
    blocks: Vec<HistoryBlock>,
    pairs: BTreeMap<String, Indexed>,
}

#[derive(Deserialize)]
struct HistoryBlock {
    number: u64,
    transactions: Vec<HistoryTx>,
}

#[derive(Deserialize)]
struct HistoryTx {
    index: u32,
    /// Address, slot, value.
    writes: Vec<[String; 3]>,
    logs: Vec<Log>,
}

#[derive(Clone, Deserialize)]
struct Log {
    address: String,
    topics: Vec<String>,
    data: String,
}

/// What the indexer holds for a pair: hex attributes by name, decimal balances by token.
#[derive(Debug, Default, PartialEq, Deserialize)]
struct Indexed {
    attributes: BTreeMap<String, String>,
    balances: BTreeMap<String, String>,
}

fn bytes(hex: &str) -> Vec<u8> {
    hex::decode(hex.trim_start_matches("0x")).expect("fixture hex")
}

fn prefixed(value: &[u8]) -> String {
    format!("0x{}", hex::encode(value))
}

/// The block as Firehose sends it, ordinals in the order things ran. A transaction's writes ran in
/// the opposite order of their listing (slot order, in the synthetic histories), every other one in
/// a call its first call made, which Firehose lists after it; a last call wrote the first slot
/// again and reverted. A contract the modules do not index logs two copies of every log, and an
/// `Upgraded`.
fn firehose_block(block: &HistoryBlock) -> eth::Block {
    let mut ordinal = 0;
    let mut next = || {
        ordinal += 1;
        ordinal
    };
    let transaction_traces = block
        .transactions
        .iter()
        .map(|tx| {
            let begin_ordinal = next();
            let (mut storage_changes, mut nested) = (Vec::new(), Vec::new());
            for (i, [address, slot, value]) in tx.writes.iter().enumerate().rev() {
                let change = eth::StorageChange {
                    address: bytes(address),
                    key: bytes(slot),
                    new_value: bytes(value),
                    ordinal: next(),
                    ..Default::default()
                };
                if i % 2 == 0 {
                    storage_changes.push(change);
                } else {
                    nested.push(change);
                }
            }
            let upgraded = Log {
                address: FOREIGN.into(),
                topics: vec![UPGRADED.into(), FOREIGN.into()],
                data: String::new(),
            };
            let logs: Vec<eth::Log> = tx
                .logs
                .iter()
                .flat_map(|log| {
                    let foreign = Log { address: FOREIGN.into(), ..log.clone() };
                    [log.clone(), foreign.clone(), foreign]
                })
                .chain([upgraded])
                .map(|log| eth::Log {
                    address: bytes(&log.address),
                    topics: log
                        .topics
                        .iter()
                        .map(|t| bytes(t))
                        .collect(),
                    data: bytes(&log.data),
                    ordinal: next(),
                    ..Default::default()
                })
                .collect();
            let reverted: Vec<eth::StorageChange> = tx
                .writes
                .first()
                .map(|[address, slot, _]| eth::StorageChange {
                    address: bytes(address),
                    key: bytes(slot),
                    new_value: vec![0xee; 32],
                    ordinal: next(),
                    ..Default::default()
                })
                .into_iter()
                .collect();
            let call = |storage_changes, logs, state_reverted| eth::Call {
                storage_changes,
                logs,
                state_reverted,
                ..Default::default()
            };
            eth::TransactionTrace {
                hash: vec![u8::try_from(tx.index % 256).unwrap(); 32],
                index: tx.index,
                status: 1,
                begin_ordinal,
                end_ordinal: next(),
                calls: vec![
                    call(storage_changes, logs.clone(), false),
                    call(nested, vec![], false),
                    call(reverted, vec![], true),
                ],
                receipt: Some(eth::TransactionReceipt { logs, ..Default::default() }),
                ..Default::default()
            }
        })
        .collect();
    let header = eth::BlockHeader { timestamp: Some(Default::default()), ..Default::default() };
    eth::Block {
        number: block.number,
        header: Some(header),
        transaction_traces,
        ..Default::default()
    }
}

/// A store delta: ordinal, key, value before, value after.
type Delta = (u64, String, Option<Vec<u8>>, Vec<u8>);

/// The package's stores, and the indexer.
#[derive(Default)]
struct Engine {
    pairs: HashMap<String, Pair>,
    /// `store_pair_slots` at the start of the block.
    slots: HashMap<String, Vec<u8>>,
    /// The block's deltas of `store_pair_slots`, in the order the handler emitted its operations,
    /// which the engine sorts by ordinal and this model does not; and the positions of each key's.
    deltas: Vec<Delta>,
    positions: HashMap<String, Vec<usize>>,
    /// Every tick each pair's naming events named, this block's included: the ticks the scan
    /// reads.
    named: HashMap<Vec<u8>, BTreeSet<i32>>,
    /// The pairs' storage as the chain left it, after each transaction.
    storage: HashMap<(Vec<u8>, Word), Word>,
    balances: HashMap<String, BigInt>,
    indexed: BTreeMap<String, Indexed>,
    /// Transactions whose emitted attributes differ from the scan's, and the named ticks whose
    /// entities changed that `written_ticks` left out (block, tick).
    differences: Vec<String>,
    missed: Vec<(u64, i32)>,
}

impl Reads for Engine {
    fn slot_at(&self, ordinal: u64, pair: &[u8], slot: &Word) -> Word {
        to_word(self.get_at(ordinal, &slot_key(pair, slot)))
    }

    fn owner(&self, pair: &[u8], slot: &Word) -> Option<Owner> {
        self.get_last(&owner_key(pair, slot))
            .map(|value| Owner::decode(&value))
    }

    fn named(&self, pair: &[u8], tick: i32) -> bool {
        self.get_last(&named_key(pair, tick))
            .is_some()
    }

    fn implementation_at(&self, _ordinal: u64) -> Vec<u8> {
        bytes(IMPLEMENTATION)
    }

    fn pair_at(&self, index: u64) -> Option<Pair> {
        self.pairs
            .get(&index_key(index))
            .cloned()
    }
}

/// A pair's storage in a map, zero where never written.
struct Storage<'a> {
    storage: &'a HashMap<(Vec<u8>, Word), Word>,
    pair: &'a [u8],
}

impl Slots for Storage<'_> {
    fn word(&self, slot: &Word) -> Word {
        self.storage
            .get(&(self.pair.to_vec(), *slot))
            .copied()
            .unwrap_or([0; 32])
    }
}

/// An attribute as the indexer applies it: name, value, change.
type Applied = BTreeSet<(String, Vec<u8>, i32)>;

impl Engine {
    /// Runs the modules on a block, in graph order, and indexes what they emit.
    fn run(&mut self, block: &eth::Block, factory: &[u8], beacon: &[u8]) {
        let created = pairs_created(block, factory);
        for pair in &created.pairs {
            let known = self
                .pairs
                .insert(pair_key(&pair.address), pair.clone());
            assert!(known.is_none(), "created twice");
            self.pairs
                .insert(index_key(pair.index), pair.clone());
            for token in [&pair.token0, &pair.token1] {
                self.pairs
                    .entry(token_key(token))
                    .or_insert_with(|| pair.clone());
            }
        }
        let txs = pair_txs(block, |address| {
            self.pairs
                .contains_key(&pair_key(address))
        });
        for (ordinal, key, value) in pair_slot_writes(&txs) {
            self.set(ordinal, key, value);
        }
        for tx in &txs.txs {
            self.named
                .entry(tx.pair.clone())
                .or_default()
                .extend(&tx.ticks);
        }
        let deltas = balance_deltas(
            block,
            |token| {
                self.pairs
                    .contains_key(&token_key(token))
            },
            |holder| {
                self.pairs
                    .get(&pair_key(holder))
                    .cloned()
                    .map(pair_tokens)
            },
        );
        let mut store_deltas = Vec::new();
        for delta in &deltas.balance_deltas {
            let id = String::from_utf8(delta.component_id.clone()).unwrap();
            let key = format!("{id}:{}", hex::encode(&delta.token));
            let balance = self
                .balances
                .entry(key.clone())
                .or_insert_with(BigInt::zero);
            *balance = balance.clone() + BigInt::from_signed_bytes_be(&delta.delta);
            store_deltas.push(StoreDelta {
                operation: Operation::Update as i32,
                ordinal: delta.ord,
                key,
                new_value: balance.to_string().into_bytes(),
                ..Default::default()
            });
        }
        let changes = block_changes(
            block,
            &created,
            &upgrades(block, beacon),
            &txs,
            deltas,
            StoreDeltas { deltas: store_deltas },
            &*self,
        );
        self.check(block.number, &created, &txs, &changes);
        for (_, key, _, value) in std::mem::take(&mut self.deltas) {
            self.slots.insert(key, value);
        }
        self.positions.clear();
        self.index_changes(&changes);
        for pair in &created.pairs {
            let attributes = &self.indexed[&component_id(&pair.address)].attributes;
            assert_eq!(attributes["paused"], "0x01", "the factory creates a pair paused");
        }
    }

    /// `set`: a delta with the value it replaces, as the engine applies an operation.
    fn set(&mut self, ordinal: u64, key: String, value: Vec<u8>) {
        let old = self.get_last(&key);
        self.positions
            .entry(key.clone())
            .or_default()
            .push(self.deltas.len());
        self.deltas
            .push((ordinal, key, old, value));
    }

    fn get_last(&self, key: &str) -> Option<Vec<u8>> {
        match self.positions.get(key) {
            Some(at) => Some(
                self.deltas[*at.last().unwrap()]
                    .3
                    .clone(),
            ),
            None => self.slots.get(key).cloned(),
        }
    }

    /// `get_at` as the engine reads it (`value_get.go`): the last value, with each later delta of
    /// the key undone, walking the block's deltas back and stopping at the first one, of any key,
    /// at or below the ordinal. So the value before the key's first delta past that stop.
    fn get_at(&self, ordinal: u64, key: &str) -> Option<Vec<u8>> {
        let stop = self
            .deltas
            .iter()
            .rposition(|(o, _, _, _)| *o <= ordinal);
        let undone = self.positions.get(key).and_then(|at| {
            at.iter()
                .find(|i| stop.is_none_or(|stop| **i > stop))
        });
        match undone {
            Some(i) => self.deltas[*i].2.clone(),
            None => self.get_last(key),
        }
    }

    /// Each transaction of a pair against the scan of every named tick on the storage the chain
    /// left before it: the emitted attributes must be the scan's (any order), and every named tick
    /// whose entities change must be among those `written_ticks` finds.
    fn check(&mut self, number: u64, created: &Pairs, txs: &PairTxs, changes: &BlockChanges) {
        let mut emitted: HashMap<(u64, String), Applied> = HashMap::new();
        for tx in &changes.changes {
            let index = tx.tx.as_ref().unwrap().index;
            for entity in &tx.entity_changes {
                emitted
                    .entry((index, entity.component_id.clone()))
                    .or_default()
                    .extend(
                        entity
                            .attributes
                            .iter()
                            .filter(|a| a.name != "implementation")
                            .map(|a| (a.name.clone(), a.value.clone(), a.change)),
                    );
            }
        }
        let scalars = scalar_slots();
        let mut storage = std::mem::take(&mut self.storage);
        for tx in &txs.txs {
            let writes: HashMap<Word, Word> = tx
                .writes
                .iter()
                .map(|w| (to_word(Some(w.slot.clone())), to_word(Some(w.value.clone()))))
                .collect();
            let before = Storage { storage: &storage, pair: &tx.pair };
            let hash = &tx.tx.as_ref().unwrap().hash;
            let is_creation = created
                .pairs
                .iter()
                .any(|p| p.address == tx.pair && &p.tx.as_ref().unwrap().hash == hash);
            let named: Vec<i32> = self.named[&tx.pair]
                .iter()
                .copied()
                .collect();
            let scan = pair_tx_changes(&before, &writes, &named, &scalars, is_creation);
            let mut expected: Applied = scan
                .attributes
                .iter()
                .map(|a| (a.name.clone(), a.value.clone(), a.change))
                .collect();
            if let Some(paused) = scan.paused {
                let change = if paused { ChangeType::Creation } else { ChangeType::Deletion };
                expected.insert(("paused".into(), vec![u8::from(paused)], change as i32));
            }
            let index = tx.tx.as_ref().unwrap().index;
            let got = emitted
                .remove(&(index, component_id(&tx.pair)))
                .unwrap_or_default();
            if got != expected {
                self.differences.push(format!(
                    "block {number} tx {index}: {} attributes only in the scan, {} only emitted",
                    expected.difference(&got).count(),
                    got.difference(&expected).count()
                ));
            }
            let found = written_ticks(
                &writes,
                &tx.logged_ticks,
                &tx.ticks,
                &before,
                |slot| self.owner(&tx.pair, slot),
                |tick| self.named(&tx.pair, tick),
            );
            let after = After { writes: &writes, before: &before };
            for &tick in &named {
                if !found.contains(&tick) &&
                    tick_entities(&before, tick) != tick_entities(&after, tick)
                {
                    self.missed.push((number, tick));
                }
            }
            for (slot, value) in writes {
                storage.insert((tx.pair.clone(), slot), value);
            }
        }
        self.storage = storage;
        // no other component changes (upgrades only set `implementation`, left out above)
        emitted.retain(|_, applied| !applied.is_empty());
        assert!(emitted.is_empty(), "attributes of no pair transaction: {emitted:?}");
    }

    /// An attribute is created while absent, and updated or deleted while present.
    fn index_changes(&mut self, changes: &BlockChanges) {
        for tx in &changes.changes {
            for entity in &tx.entity_changes {
                let held = self
                    .indexed
                    .entry(entity.component_id.clone())
                    .or_default();
                for attribute in &entity.attributes {
                    let change = ChangeType::from_i32(attribute.change).unwrap();
                    let before = match change {
                        ChangeType::Deletion => held.attributes.remove(&attribute.name),
                        _ => held
                            .attributes
                            .insert(attribute.name.clone(), prefixed(&attribute.value)),
                    };
                    let created = change == ChangeType::Creation;
                    assert_eq!(before.is_none(), created, "{} {change:?}", attribute.name);
                }
            }
            for balance in &tx.balance_changes {
                let id = String::from_utf8(balance.component_id.clone()).unwrap();
                self.indexed
                    .entry(id)
                    .or_default()
                    .balances
                    .insert(
                        prefixed(&balance.token),
                        BigInt::from_unsigned_bytes_be(&balance.balance).to_string(),
                    );
            }
        }
    }
}

fn replay(history: &str) {
    let mut history: History = serde_json::from_str(history).unwrap();
    let mut engine = Engine::default();
    for block in &history.blocks {
        engine.run(&firehose_block(block), &bytes(&history.factory), &bytes(&history.beacon));
    }
    for pair in history.pairs.values_mut() {
        pair.attributes
            .insert("implementation".into(), IMPLEMENTATION.into());
    }
    assert_eq!(engine.indexed, history.pairs);
    assert_eq!(engine.differences, Vec::<String>::new());
    assert_eq!(engine.missed, vec![]);
}

/// USDC/USDT: created paused, unpaused, ten swaps in both directions, two of them filling orders
/// that flip to the other side, a limit order, liquidity added three ways and settings changed.
#[test]
fn test_ethereum_history_matches_the_chain() {
    replay(include_str!("../tests/fixtures/ethereum.json"));
}

/// USD₮0/WETH and EV/WETH: created paused, unpaused, swapped and given donations that move the
/// price.
#[test]
fn test_arbitrum_history_matches_the_chain() {
    replay(include_str!("../tests/fixtures/arbitrum.json"));
}

/// A synthetic history of one pair, with what no recorded history holds: several transactions of
/// the pair in a block, order buckets past version 0, loans on both sides and their liquidations
/// (tick versions bumped), writes of a closed bucket at an old version, a sub-bucket's bitmap bit
/// cleared without a log, a cell written in a block before the transaction that names its tick,
/// and versions and bitmap words shared by named and unnamed ticks. Every write of a bucket or of
/// tick data logs the event that names its tick, as the pair does, unless a test drops one.
struct Synth {
    rng: u64,
    /// The pair, and its position in the factory's list.
    pair: [u8; 20],
    index: u8,
    storage: HashMap<Word, Word>,
    named: BTreeSet<i32>,
    /// How many times each of these happened: blocks of several transactions, version bumps,
    /// loans, liquidations, writes at an old version, bits cleared without a log, cells written
    /// before the transaction of their block that names their tick.
    features: [u32; 7],
}

const SYNTH_PAIR: [u8; 20] = [0x11; 20];
const SYNTH_FACTORY: [u8; 20] = [0x22; 20];
const SYNTH_BEACON: [u8; 20] = [0x33; 20];
const SYNTH_TICKS: [i32; 9] = [-50, -49, -48, 0, 1, 450, 451, 452, 40000];

/// One transaction being built: its last writes and its logs.
#[derive(Default)]
struct SynthTx {
    writes: BTreeMap<Word, Word>,
    logs: Vec<Log>,
}

impl Synth {
    fn new(seed: u64) -> Self {
        Self {
            rng: 2 * seed + 1,
            pair: SYNTH_PAIR,
            index: 0,
            storage: HashMap::new(),
            named: BTreeSet::new(),
            features: [0; 7],
        }
    }

    /// The history of another pair the factory creates.
    fn with_pair(self, pair: [u8; 20], index: u8) -> Self {
        Self { pair, index, ..self }
    }

    /// xorshift64
    fn next(&mut self) -> u64 {
        self.rng ^= self.rng << 13;
        self.rng ^= self.rng >> 7;
        self.rng ^= self.rng << 17;
        self.rng
    }

    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }

    fn word(&mut self) -> Word {
        let mut word = [0u8; 32];
        for chunk in word.chunks_mut(8) {
            chunk.copy_from_slice(&self.next().to_be_bytes());
        }
        word
    }

    /// A word, zero one time in four.
    fn small(&mut self) -> Word {
        let word = self.word();
        if self.below(4) == 0 {
            [0; 32]
        } else {
            word
        }
    }

    fn get(&self, tx: &SynthTx, slot: &Word) -> Word {
        tx.writes
            .get(slot)
            .or_else(|| self.storage.get(slot))
            .copied()
            .unwrap_or([0; 32])
    }

    fn log(&self, tx: &mut SynthTx, topics: &[Word], data: Vec<u8>) {
        tx.logs.push(Log {
            address: prefixed(&self.pair),
            topics: topics
                .iter()
                .map(|t| prefixed(t))
                .collect(),
            data: prefixed(&data),
        });
    }

    fn set_bit(&self, tx: &mut SynthTx, map: &Word, tick: i32, on: bool) {
        let mut word = self.get(tx, map);
        let bit = bitmap_index(tick) & 0xff;
        let byte = 31 - (bit / 8) as usize;
        if on {
            word[byte] |= 1 << (bit % 8);
        } else {
            word[byte] &= !(1 << (bit % 8));
        }
        tx.writes.insert(*map, word);
    }

    /// A sub-bucket's leg of a versions word: version and tag.
    fn set_leg(&self, tx: &mut SynthTx, slot: &Word, tick: i32, lent: bool, version: u64, tag: u8) {
        let mut word = self.get(tx, slot);
        let shift = (((tick & 1) as u32) << 7) | if lent { 0 } else { 64 };
        let start = 32 - (shift / 8) as usize - 8;
        word[start..start + 8]
            .copy_from_slice(&((version << 4) | u64::from(tag & 0xf)).to_be_bytes());
        tx.writes.insert(*slot, word);
    }

    fn version_of(&self, tx: &SynthTx, side: usize, tick: i32, lent: bool) -> (u64, u8) {
        exec_leg(&self.get(tx, &side_slots(side, tick).versions), tick, lent)
    }

    fn bucket_id(tick: i32, version: u64) -> Word {
        tick_id(tick, &uint_key(version))
    }

    /// Liquidity deposited at the tick, half the time with a pot booked on one side's dead leg.
    fn deposit(&mut self, tx: &mut SynthTx, tick: i32) {
        self.log(tx, &[LIQUIDITY_DEPOSITED, [0; 32], int_key(tick.into())], vec![0; 32]);
        let idle = self.word();
        tx.writes.insert(cell_slot(tick), idle);
        if self.below(2) == 0 {
            let side = self.below(2) as usize;
            let slots = side_slots(side, tick);
            let (version, _) = self.version_of(tx, side, tick, false);
            self.set_leg(tx, &slots.versions, tick, false, version, 0b0011);
            let base = bucket_base(side, tick, version, false);
            for k in [0, 7, 8] {
                let word = self.small();
                tx.writes.insert(add(&base, k), word);
            }
            self.set_bit(tx, &slots.exec_map, tick, true);
            self.log(tx, &[EXEC_BUCKET_POT_UPDATED, Self::bucket_id(tick, version)], vec![0; 64]);
        }
        self.named.insert(tick);
    }

    fn place(&mut self, tx: &mut SynthTx, tick: i32) {
        let side = self.below(2) as usize;
        let lent = self.below(2) == 0;
        let slots = side_slots(side, tick);
        let (version, _) = self.version_of(tx, side, tick, lent);
        self.set_leg(tx, &slots.versions, tick, lent, version, 0b0001);
        let base = bucket_base(side, tick, version, lent);
        for k in 0..BUCKET_WORDS {
            if self.below(2) == 0 {
                let word = self.word();
                tx.writes.insert(add(&base, k), word);
            }
        }
        self.set_bit(tx, &slots.exec_map, tick, true);
        let mut data = vec![0u8; 96];
        data[64..].copy_from_slice(&Self::bucket_id(tick, version));
        self.log(tx, &[ORDER_PLACED, [0; 32], [0; 32]], data);
        self.named.insert(tick);
    }

    /// A fill of a sub-bucket at its version: a partial one, a whole one (the leg's version
    /// bumped, its bit cleared half the time) or a drain (its tag). `logged` false drops the
    /// `OrderFilled`.
    #[expect(clippy::too_many_arguments, reason = "one per choice a fill makes")]
    fn fill_at(
        &mut self,
        tx: &mut SynthTx,
        tick: i32,
        side: usize,
        lent: bool,
        bump: bool,
        drain: bool,
        logged: bool,
    ) {
        let slots = side_slots(side, tick);
        let (version, tag) = self.version_of(tx, side, tick, lent);
        let base = bucket_base(side, tick, version, lent);
        for k in 0..BUCKET_WORDS {
            if !logged || self.below(3) == 0 {
                let word = self.small();
                tx.writes.insert(add(&base, k), word);
            }
        }
        if bump {
            self.features[1] += 1;
            self.set_leg(tx, &slots.versions, tick, lent, version + 1, 0);
            if self.below(2) == 0 {
                self.set_bit(tx, &slots.exec_map, tick, false);
            }
        } else if drain {
            self.set_leg(tx, &slots.versions, tick, lent, version, tag | 0b1000);
        }
        if logged {
            self.log(tx, &[ORDER_FILLED, Self::bucket_id(tick, version)], vec![0; 352]);
        }
    }

    fn fill(&mut self, tx: &mut SynthTx, tick: i32) {
        let side = self.below(2) as usize;
        let lent = self.below(2) == 0;
        let bump = self.below(3) == 0;
        let drain = !bump && self.below(4) == 0;
        self.fill_at(tx, tick, side, lent, bump, drain, true);
    }

    /// A claimant of a closed slot settling: a write of the bucket one version back.
    fn settle_old(&mut self, tx: &mut SynthTx, tick: i32) {
        let side = self.below(2) as usize;
        let lent = self.below(2) == 0;
        let (version, _) = self.version_of(tx, side, tick, lent);
        if version == 0 {
            return;
        }
        self.features[4] += 1;
        let word = self.small();
        tx.writes
            .insert(add(&bucket_base(side, tick, version - 1, lent), 1), word);
        self.log(tx, &[CLOSED_SLOT_SETTLED, Self::bucket_id(tick, version - 1)], vec![0; 160]);
    }

    /// A sweep finding a sub-bucket worth nothing: its bit cleared, nothing logged.
    fn empty_unset(&mut self, tx: &mut SynthTx, tick: i32) {
        let side = self.below(2) as usize;
        self.features[5] += 1;
        self.set_bit(tx, &side_slots(side, tick).exec_map, tick, false);
    }

    fn borrow(&mut self, tx: &mut SynthTx, tick: i32) {
        let side = self.below(2) as usize;
        let slots = side_slots(side, tick);
        let version = self.get(tx, &slots.tick_version);
        let base = tick_data_base(side, tick, &version);
        for k in 0..TICK_DATA_WORDS {
            let word = self.word();
            tx.writes.insert(add(&base, k), word);
        }
        self.set_bit(tx, &slots.loan_map, tick, true);
        self.features[2] += 1;
        let mut data = vec![0u8; 64];
        data[32..].copy_from_slice(&tick_id(tick, &version));
        self.log(tx, &[LOAN, [0; 32], [0; 32], [0; 32]], data);
        self.log(tx, &[TICK_DATA_UPDATED, tick_id(tick, &version)], vec![0; 224]);
        self.named.insert(tick);
    }

    /// A repay, to zero one time in three.
    fn repay(&mut self, tx: &mut SynthTx, tick: i32) {
        let side = self.below(2) as usize;
        let slots = side_slots(side, tick);
        let version = self.get(tx, &slots.tick_version);
        let base = tick_data_base(side, tick, &version);
        let whole = self.below(3) == 0;
        for k in 0..TICK_DATA_WORDS {
            let word = if whole { [0; 32] } else { self.small() };
            tx.writes.insert(add(&base, k), word);
        }
        if whole || self.below(2) == 0 {
            self.set_bit(tx, &slots.loan_map, tick, false);
        }
        self.log(tx, &[TICK_DATA_UPDATED, tick_id(tick, &version)], vec![0; 224]);
    }

    /// A liquidation: the tick's version bumped and its bit cleared, its data left orphaned; no log
    /// the modules read.
    fn liquidate(&mut self, tx: &mut SynthTx, tick: i32) {
        let side = self.below(2) as usize;
        let slots = side_slots(side, tick);
        let mut version = self.get(tx, &slots.tick_version);
        self.features[3] += 1;
        let next = u64::from_be_bytes(version[24..].try_into().unwrap()) + 1;
        version[24..].copy_from_slice(&next.to_be_bytes());
        tx.writes
            .insert(slots.tick_version, version);
        self.set_bit(tx, &slots.loan_map, tick, false);
    }

    /// A cell's idle tokens moved without a naming event (a fill flipping into the cell).
    fn cell_write(&mut self, tx: &mut SynthTx, tick: i32) {
        let idle = self.small();
        tx.writes.insert(cell_slot(tick), idle);
    }

    fn scalar(&mut self, tx: &mut SynthTx) {
        let field = &PAIR_FIELDS[self.below(PAIR_FIELDS.len() as u64) as usize];
        if field.attr == "paused_mask" {
            return;
        }
        let word = self.word();
        tx.writes
            .insert(main_slot(field.slot), word);
    }

    fn finish(&mut self, tx: SynthTx, index: u32) -> HistoryTx {
        self.storage.extend(&tx.writes);
        let writes = tx
            .writes
            .iter()
            .map(|(slot, value)| [prefixed(&self.pair), prefixed(slot), prefixed(value)])
            .collect();
        HistoryTx { index, writes, logs: tx.logs }
    }

    /// The factory's `PairCreated` and the pair's first scalars, swaps paused.
    fn creation(&mut self) -> HistoryBlock {
        let mut tx = SynthTx::default();
        let mut data = vec![0u8; 128];
        data[12..32].copy_from_slice(&self.pair);
        data[127] = self.index + 1;
        let topic0 =
            crate::layout::keccak(b"PairCreated(address,address,address,uint24,uint256,uint256)");
        let mut token = [0u8; 32];
        token[31] = 1;
        let mut other = [0u8; 32];
        other[31] = 2;
        tx.logs.push(Log {
            address: prefixed(&SYNTH_FACTORY),
            topics: [topic0, token, other]
                .iter()
                .map(|t| prefixed(t))
                .collect(),
            data: prefixed(&data),
        });
        for field in PAIR_FIELDS {
            let word = self.word();
            tx.writes
                .insert(main_slot(field.slot), word);
        }
        // `pausedMask`'s lowest byte: PAUSE_SWAP on
        let mut slot19 = self.word();
        slot19[23] |= 1;
        tx.writes.insert(main_slot(19), slot19);
        HistoryBlock { number: 100, transactions: vec![self.finish(tx, 0)] }
    }

    /// A block whose first transaction writes the cell of a tick its second one names, then
    /// `blocks` blocks of one to four transactions of the pair, each of one to three actions.
    fn history(&mut self, blocks: u64) -> Vec<HistoryBlock> {
        let mut out = vec![self.creation()];
        let (mut first, mut second) = (SynthTx::default(), SynthTx::default());
        self.cell_write(&mut first, 452);
        self.deposit(&mut second, 452);
        self.features[0] += 1;
        self.features[6] += 1;
        let transactions = vec![self.finish(first, 0), self.finish(second, 1)];
        out.push(HistoryBlock { number: 101, transactions });
        let mut number = 101;
        for _ in 0..blocks {
            number += 1 + self.below(3);
            let count = 1 + self.below(4);
            self.features[0] += u32::from(count > 1);
            let mut transactions = Vec::new();
            let mut pending = None;
            for i in 0..count {
                let mut tx = SynthTx::default();
                if let Some(tick) = pending.take() {
                    self.deposit(&mut tx, tick);
                }
                for _ in 0..1 + self.below(3) {
                    let tick = SYNTH_TICKS[self.below(SYNTH_TICKS.len() as u64) as usize];
                    let named = self.named.contains(&tick);
                    match self.below(12) {
                        0 => self.deposit(&mut tx, tick),
                        1 => self.place(&mut tx, tick),
                        2 | 3 if named => self.fill(&mut tx, tick),
                        4 if named => self.settle_old(&mut tx, tick),
                        5 if named => self.empty_unset(&mut tx, tick),
                        6 => self.borrow(&mut tx, tick),
                        7 if named => self.repay(&mut tx, tick),
                        8 if named => self.liquidate(&mut tx, tick),
                        9 if named => self.cell_write(&mut tx, tick),
                        // a cell written before the transaction of its block that names its tick
                        10 if !named && i + 1 < count && pending.is_none() => {
                            self.features[6] += 1;
                            self.cell_write(&mut tx, tick);
                            pending = Some(tick);
                        }
                        _ => self.scalar(&mut tx),
                    }
                }
                transactions.push(self.finish(tx, i as u32));
            }
            out.push(HistoryBlock { number, transactions });
        }
        out
    }

    /// What the indexer must hold for the pair: its storage's attributes, as from scratch.
    fn indexed(&self) -> Indexed {
        let empty = HashMap::new();
        let before = Storage { storage: &empty, pair: &self.pair };
        let named: Vec<i32> = self.named.iter().copied().collect();
        let state = pair_tx_changes(&before, &self.storage, &named, &scalar_slots(), true);
        let mut attributes: BTreeMap<String, String> = state
            .attributes
            .iter()
            .map(|a| (a.name.clone(), prefixed(&a.value)))
            .collect();
        if state.paused == Some(true) {
            attributes.insert("paused".into(), "0x01".into());
        }
        attributes.insert("implementation".into(), IMPLEMENTATION.into());
        Indexed { attributes, balances: BTreeMap::new() }
    }
}

fn run_synth(blocks: &[HistoryBlock]) -> Engine {
    let mut engine = Engine::default();
    for block in blocks {
        engine.run(&firehose_block(block), &SYNTH_FACTORY, &SYNTH_BEACON);
    }
    engine
}

/// Synthetic histories of 40 blocks of one to four transactions of the pair: each transaction's
/// attributes are those of a scan of every named tick, no named tick that changes is left out,
/// and the indexer ends with the pair's storage. Each seed's history holds every feature
/// `Synth::features` counts.
#[test]
fn test_logged_ticks_find_what_the_scan_finds_on_synthetic_blocks() {
    const BLOCKS: u64 = 40;
    for seed in 1..=3 {
        let mut synth = Synth::new(seed);
        let blocks = synth.history(BLOCKS);
        assert!(synth.features.iter().all(|n| *n > 0), "seed {seed}: {:?}", synth.features);
        let engine = run_synth(&blocks);
        assert_eq!(engine.differences, Vec::<String>::new(), "seed {seed}");
        assert_eq!(engine.missed, vec![], "seed {seed}");
        assert_eq!(engine.indexed[&component_id(&SYNTH_PAIR)], synth.indexed(), "seed {seed}");
    }
}

/// A partial fill whose `OrderFilled` is dropped writes the bucket at the version it already had:
/// no owner and no log brings the tick in, and the checks report it.
#[test]
fn test_the_oracle_catches_a_bucket_write_without_its_event() {
    let mut synth = Synth::new(1);
    let mut blocks = vec![synth.creation()];
    let mut place = SynthTx::default();
    synth.place(&mut place, -49);
    blocks.push(HistoryBlock { number: 101, transactions: vec![synth.finish(place, 0)] });
    let (side, lent) = (0..2)
        .flat_map(|side| [(side, true), (side, false)])
        .find(|(side, lent)| {
            synth
                .version_of(&SynthTx::default(), *side, -49, *lent)
                .1 !=
                0
        })
        .unwrap();
    let mut fill = SynthTx::default();
    synth.fill_at(&mut fill, -49, side, lent, false, false, false);
    blocks.push(HistoryBlock { number: 102, transactions: vec![synth.finish(fill, 0)] });
    let engine = run_synth(&blocks);
    assert_eq!(engine.missed, vec![(102, -49)]);
    assert_eq!(engine.differences.len(), 1);
}

/// One transaction writes two pairs, one of them naming a tick no transaction named before while
/// the other writes a scalar, then the other way round. The second pair's markers share the
/// transaction's first ordinal with the first pair's reads, and the store model applies the
/// operations as `store_pair_slots` emits them: each pair's attributes are still those of its
/// storage before and after the transaction.
#[test]
fn test_a_transaction_writing_two_pairs_reads_each_before_it() {
    /// `scalar`'s first field set to `value` and a deposit of `deposit` at `tick`, in one
    /// transaction.
    fn both(
        scalar: &mut Synth,
        deposit: &mut Synth,
        tick: i32,
        value: u8,
        index: u32,
    ) -> HistoryTx {
        let mut written = SynthTx::default();
        written
            .writes
            .insert(main_slot(PAIR_FIELDS[0].slot), [value; 32]);
        let mut named = SynthTx::default();
        deposit.deposit(&mut named, tick);
        let mut tx = scalar.finish(written, index);
        let other = deposit.finish(named, index);
        tx.writes.extend(other.writes);
        tx.logs.extend(other.logs);
        tx
    }
    let mut a = Synth::new(1);
    let mut b = Synth::new(2).with_pair([0x44; 20], 1);
    let mut blocks = vec![a.creation()];
    let mut second = b.creation().transactions;
    second[0].index = 1;
    blocks[0]
        .transactions
        .append(&mut second);
    // the pairs' transactions are in address order: 0x11 writes its scalar before 0x44 names 451
    let transactions = vec![both(&mut a, &mut b, 451, 7, 0), both(&mut b, &mut a, -49, 9, 1)];
    blocks.push(HistoryBlock { number: 101, transactions });
    let engine = run_synth(&blocks);
    assert_eq!(engine.differences, Vec::<String>::new());
    assert_eq!(engine.missed, vec![]);
    for synth in [&a, &b] {
        assert_eq!(engine.indexed[&component_id(&synth.pair)], synth.indexed());
    }
}
