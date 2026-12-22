//! The pair's state as attributes, decoded from its storage before and after a transaction. The
//! README lists them.
//!
//! An entity has attributes while it holds something: an order tick while a leg or a bucket word at
//! its current version is not zero, a loan tick while its version or its data at that version is
//! not, a cell while it holds tokens.

use std::collections::{BTreeMap, HashMap};

use tycho_substreams::prelude::{Attribute, ChangeType};

use crate::layout::{
    add, bit, bitmap_index, exec_leg, field_bytes, int_key, is_zero, main_slot, mapping_slot,
    tick_id, token_slot, uint_key, Field, Word, BUCKET_FIELDS, BUCKET_WORDS, CELL_FIELDS,
    CELL_IDLE, FLIP_CELL, PAIR_FIELDS, PAUSE_SWAP, TICK_DATA_FIELDS, TICK_DATA_WORDS,
    TOKEN_EXEC_BITMAP, TOKEN_EXEC_TICK, TOKEN_EXEC_TICK_DEAD, TOKEN_EXEC_VERSIONS, TOKEN_FIELDS,
    TOKEN_TICK, TOKEN_TICK_BITMAP, TOKEN_TICK_VERSION,
};

/// Reads the pair's storage at one point of the block.
pub trait Slots {
    fn word(&self, slot: &Word) -> Word;
}

/// A transaction's last writes over the storage before it.
pub struct After<'a, B> {
    pub writes: &'a HashMap<Word, Word>,
    pub before: &'a B,
}

impl<B: Slots> Slots for After<'_, B> {
    fn word(&self, slot: &Word) -> Word {
        match self.writes.get(slot) {
            Some(value) => *value,
            None => self.before.word(slot),
        }
    }
}

/// An entity's attributes, by name.
pub type Attrs = BTreeMap<String, Vec<u8>>;

/// The scalar slots: each slot with the fields it holds and their attribute prefix.
pub fn scalar_slots() -> HashMap<Word, Vec<(&'static str, &'static Field)>> {
    let mut out: HashMap<Word, Vec<(&'static str, &'static Field)>> = HashMap::new();
    for field in PAIR_FIELDS {
        out.entry(main_slot(field.slot))
            .or_default()
            .push(("", field));
    }
    for (side, prefix) in [(0, "token0/"), (1, "token1/")] {
        for field in TOKEN_FIELDS {
            out.entry(token_slot(side, field.slot))
                .or_default()
                .push((prefix, field));
        }
    }
    out
}

fn struct_attrs(prefix: &str, words: &[Word], fields: &[Field]) -> Attrs {
    fields
        .iter()
        .map(|field| {
            let value = field_bytes(&words[field.slot as usize], field).to_vec();
            (format!("{prefix}{}", field.attr), value)
        })
        .collect()
}

fn words(s: &impl Slots, base: &Word, n: u64) -> Vec<Word> {
    (0..n)
        .map(|k| s.word(&add(base, k)))
        .collect()
}

/// Where a tick's state lives, for one side: the slots that are the tick's own at every version.
pub(crate) struct SideSlots {
    pub(crate) versions: Word,
    pub(crate) exec_map: Word,
    pub(crate) loan_map: Word,
    pub(crate) tick_version: Word,
}

pub(crate) fn side_slots(side: usize, tick: i32) -> SideSlots {
    let word_key = uint_key(u64::from(bitmap_index(tick) >> 8));
    SideSlots {
        versions: mapping_slot(
            &int_key(i64::from(tick >> 1)),
            &token_slot(side, TOKEN_EXEC_VERSIONS),
        ),
        exec_map: mapping_slot(&word_key, &token_slot(side, TOKEN_EXEC_BITMAP)),
        loan_map: mapping_slot(&word_key, &token_slot(side, TOKEN_TICK_BITMAP)),
        tick_version: mapping_slot(
            &int_key(i64::from(tick)),
            &token_slot(side, TOKEN_TICK_VERSION),
        ),
    }
}

/// The slot of the cell's idle tokens.
pub(crate) fn cell_slot(tick: i32) -> Word {
    add(&mapping_slot(&int_key(i64::from(tick)), &main_slot(FLIP_CELL)), CELL_IDLE)
}

pub(crate) fn bucket_base(side: usize, tick: i32, version: u64, lent: bool) -> Word {
    let base = if lent { TOKEN_EXEC_TICK } else { TOKEN_EXEC_TICK_DEAD };
    mapping_slot(&tick_id(tick, &uint_key(version)), &token_slot(side, base))
}

pub(crate) fn tick_data_base(side: usize, tick: i32, version: &Word) -> Word {
    mapping_slot(&tick_id(tick, version), &token_slot(side, TOKEN_TICK))
}

/// Whether a bitmap bit is set: bit `index & 0xff` of `map[index >> 8]`.
fn populated(s: &impl Slots, map_word: &Word, tick: i32) -> bool {
    bit(&s.word(map_word), bitmap_index(tick) & 0xff)
}

/// A cell's attributes, `None` when it holds nothing.
fn cell(s: &impl Slots, tick: i32) -> Option<Attrs> {
    let idle = s.word(&cell_slot(tick));
    (!is_zero(&idle)).then(|| struct_attrs(&format!("cells/{tick}/"), &[idle], CELL_FIELDS))
}

/// An order tick's attributes, `None` when it holds nothing.
fn exec(s: &impl Slots, side: usize, tick: i32) -> Option<Attrs> {
    let slots = side_slots(side, tick);
    let populated = populated(s, &slots.exec_map, tick);
    let versions = s.word(&slots.versions);
    let mut attrs = Attrs::new();
    let mut stored = false;
    for (lent, leg) in [(true, "lent"), (false, "dead")] {
        let (version, tag) = exec_leg(&versions, tick, lent);
        let ws = words(s, &bucket_base(side, tick, version, lent), BUCKET_WORDS);
        stored |= version != 0 || tag != 0 || !ws.iter().all(is_zero);
        let prefix = format!("exec{side}/{tick}/{leg}/");
        attrs.insert(format!("{prefix}version"), version.to_be_bytes().to_vec());
        attrs.insert(format!("{prefix}tag"), vec![tag]);
        attrs.extend(struct_attrs(&prefix, &ws, BUCKET_FIELDS));
    }
    if !stored {
        return None;
    }
    attrs.insert(format!("exec{side}/{tick}/populated"), vec![u8::from(populated)]);
    Some(attrs)
}

/// A loan tick's attributes, `None` when it holds nothing.
fn loan(s: &impl Slots, side: usize, tick: i32) -> Option<Attrs> {
    let slots = side_slots(side, tick);
    let populated = populated(s, &slots.loan_map, tick);
    let version = s.word(&slots.tick_version);
    let ws = words(s, &tick_data_base(side, tick, &version), TICK_DATA_WORDS);
    if is_zero(&version) && ws.iter().all(is_zero) {
        return None;
    }
    let prefix = format!("loans{side}/{tick}/");
    let mut attrs = struct_attrs(&prefix, &ws, TICK_DATA_FIELDS);
    attrs.insert(format!("{prefix}populated"), vec![u8::from(populated)]);
    // the uint232's 29 bytes
    attrs.insert(format!("{prefix}version"), version[3..].to_vec());
    Some(attrs)
}

/// Every slot whose value a tick's attributes depend on, its buckets and data at the versions
/// `s` holds: a transaction that writes none of them leaves the tick's attributes as they were.
pub(crate) fn tick_slots(s: &impl Slots, tick: i32) -> Vec<Word> {
    let mut out = vec![cell_slot(tick)];
    for side in 0..2 {
        let slots = side_slots(side, tick);
        let versions = s.word(&slots.versions);
        for lent in [true, false] {
            let (version, _) = exec_leg(&versions, tick, lent);
            let base = bucket_base(side, tick, version, lent);
            out.extend((0..BUCKET_WORDS).map(|k| add(&base, k)));
        }
        let data = tick_data_base(side, tick, &s.word(&slots.tick_version));
        out.extend((0..TICK_DATA_WORDS).map(|k| add(&data, k)));
        out.extend([slots.versions, slots.exec_map, slots.loan_map, slots.tick_version]);
    }
    out
}

/// Every entity of one tick.
pub(crate) fn tick_entities(s: &impl Slots, tick: i32) -> [Option<Attrs>; 5] {
    [cell(s, tick), exec(s, 0, tick), exec(s, 1, tick), loan(s, 0, tick), loan(s, 1, tick)]
}

/// The attribute changes from `before` to `after` of one entity.
fn diff(before: Option<&Attrs>, after: Option<&Attrs>, out: &mut Vec<Attribute>) {
    let attribute = |name: &String, value: &Vec<u8>, change: ChangeType| Attribute {
        name: name.clone(),
        value: value.clone(),
        change: change.into(),
    };
    match (before, after) {
        (None, Some(after)) => {
            out.extend(
                after
                    .iter()
                    .map(|(n, v)| attribute(n, v, ChangeType::Creation)),
            );
        }
        (Some(before), None) => {
            out.extend(
                before
                    .keys()
                    .map(|n| attribute(n, &vec![], ChangeType::Deletion)),
            );
        }
        (Some(before), Some(after)) => out.extend(
            after
                .iter()
                .filter(|(name, value)| before.get(*name) != Some(*value))
                .map(|(n, v)| attribute(n, v, ChangeType::Update)),
        ),
        (None, None) => {}
    }
}

/// What one transaction did to a pair's attributes.
pub struct PairTxChanges {
    pub attributes: Vec<Attribute>,
    /// The swap pause after the transaction, when it changed (or, at creation, when it is on).
    pub paused: Option<bool>,
}

fn swap_paused(s: &impl Slots) -> bool {
    let field = PAIR_FIELDS
        .iter()
        .find(|f| f.attr == "paused_mask")
        .expect("PAIR_FIELDS holds paused_mask");
    let mut mask = [0u8; 8];
    mask.copy_from_slice(field_bytes(&s.word(&main_slot(field.slot)), field));
    u64::from_be_bytes(mask) & PAUSE_SWAP != 0
}

/// The attribute changes of one transaction of a pair: `writes` are the last values of the slots
/// it wrote, `before` the storage before it, `ticks` the ticks the transaction may have written:
/// any superset of them gives the same changes, as each is checked against its slots. At the
/// pair's creation, `created`, every scalar is created.
pub fn pair_tx_changes(
    before: &impl Slots,
    writes: &HashMap<Word, Word>,
    ticks: &[i32],
    scalars: &HashMap<Word, Vec<(&'static str, &'static Field)>>,
    created: bool,
) -> PairTxChanges {
    let after = After { writes, before };
    let mut attributes = Vec::new();

    // scalars: at creation all of them, then those of each written slot
    let mut scalar_before = Attrs::new();
    let mut scalar_after = Attrs::new();
    for (slot, fields) in scalars {
        if !created && !writes.contains_key(slot) {
            continue;
        }
        let (old, new) = (before.word(slot), after.word(slot));
        for (prefix, field) in fields {
            let name = format!("{prefix}{}", field.attr);
            scalar_before.insert(name.clone(), field_bytes(&old, field).to_vec());
            scalar_after.insert(name, field_bytes(&new, field).to_vec());
        }
    }
    diff((!created).then_some(&scalar_before), Some(&scalar_after), &mut attributes);

    // ticks: each one of whose slots the transaction wrote
    for &tick in ticks {
        if !tick_slots(&after, tick)
            .iter()
            .any(|slot| writes.contains_key(slot))
        {
            continue;
        }
        for (old, new) in tick_entities(before, tick)
            .iter()
            .zip(&tick_entities(&after, tick))
        {
            diff(old.as_ref(), new.as_ref(), &mut attributes);
        }
    }

    let paused_after = swap_paused(&after);
    let paused = if created {
        paused_after.then_some(true)
    } else {
        (swap_paused(before) != paused_after).then_some(paused_after)
    };
    PairTxChanges { attributes, paused }
}

#[cfg(test)]
mod tests {
    use hex_literal::hex;

    use super::*;

    struct Map(HashMap<Word, Word>);

    impl Slots for Map {
        fn word(&self, slot: &Word) -> Word {
            self.0
                .get(slot)
                .copied()
                .unwrap_or([0; 32])
        }
    }

    fn with_byte(at: usize, value: u8) -> Word {
        let mut w = [0u8; 32];
        w[at] = value;
        w
    }

    #[test]
    fn test_an_unchanged_field_of_a_written_slot_is_not_updated() {
        let slot = main_slot(19);
        let before = Map(HashMap::from([(slot, with_byte(23, 1))]));
        // lastUpdateTimestamp (offset 0, 8 bytes) changes, pausedMask (offset 8) loses PAUSE_SWAP
        let writes = HashMap::from([(slot, with_byte(31, 9))]);
        let changes = pair_tx_changes(&before, &writes, &[], &scalar_slots(), false);
        let names: Vec<&str> = changes
            .attributes
            .iter()
            .map(|a| a.name.as_str())
            .collect();
        assert_eq!(names, vec!["last_update_timestamp", "paused_mask"]);
        assert_eq!(changes.paused, Some(false));
    }

    #[test]
    fn test_a_tick_enters_and_leaves_its_grid() {
        let tick = -49;
        let side = 1;
        let versions = side_slots(side, tick).versions;
        // tick -49 is odd: its lent leg sits at shift 128, the tag in bits 128-131
        let tagged = with_byte(15, 13);
        let empty = Map(HashMap::new());
        let writes = HashMap::from([(versions, tagged)]);
        let entered = pair_tx_changes(&empty, &writes, &[tick], &scalar_slots(), false);
        assert_eq!(entered.attributes.len(), 27);
        assert!(entered
            .attributes
            .iter()
            .all(|a| a.change == ChangeType::Creation as i32 && a.name.starts_with("exec1/-49/")));

        let before = Map(writes);
        let cleared = HashMap::from([(versions, [0u8; 32])]);
        let left = pair_tx_changes(&before, &cleared, &[tick], &scalar_slots(), false);
        assert_eq!(left.attributes.len(), 27);
        assert!(left
            .attributes
            .iter()
            .all(|a| a.change == ChangeType::Deletion as i32));
    }

    /// A loan tick enters its grid with the three `TickData` words at its version, its bitmap bit
    /// and its version: a `uint232` alone in its slot, whose top 24 bits are not version (the
    /// pairs' histories to 4 December 2026 hold no loan).
    #[test]
    fn test_a_loan_tick_holds_its_data_at_its_version() {
        let (side, tick) = (0, 7);
        let slots = side_slots(side, tick);
        let mut version = with_byte(31, 2);
        version[0] = 0xab;
        let data = tick_data_base(side, tick, &version);
        let index = bitmap_index(tick) & 0xff;
        let mut map_word = [0u8; 32];
        map_word[31 - (index / 8) as usize] = 1 << (index % 8);
        // loans | scaledDebt, amount | collateral, lentCollateral | collateralShares
        let mut tick_data = [with_byte(31, 3), with_byte(31, 7), with_byte(31, 11)];
        (tick_data[0][23], tick_data[1][15], tick_data[2][15]) = (5, 9, 13);
        let mut writes = HashMap::from([(slots.tick_version, version), (slots.loan_map, map_word)]);
        writes.extend((0..3).map(|k| (add(&data, k), tick_data[k as usize])));
        let changes =
            pair_tx_changes(&Map(HashMap::new()), &writes, &[tick], &scalar_slots(), false);
        let created: Vec<(&str, usize, u8)> = changes
            .attributes
            .iter()
            .map(|a| (a.name.as_str(), a.value.len(), a.value[a.value.len() - 1]))
            .collect();
        assert_eq!(
            created,
            vec![
                ("loans0/7/amount", 16, 7),
                ("loans0/7/collateral", 16, 9),
                ("loans0/7/collateral_shares", 16, 13),
                ("loans0/7/lent_collateral", 16, 11),
                ("loans0/7/loans", 8, 3),
                ("loans0/7/populated", 1, 1),
                ("loans0/7/scaled_debt", 24, 5),
                ("loans0/7/version", 29, 2),
            ]
        );
        assert_eq!(changes.attributes[7].value[..28], [0; 28]);
    }

    /// Side 0's loan tick 7: its version and its data at version 2 where Ethereum's node reads them
    /// for `getTickVersion(7, true)` and `getTickData0(7, 2)` (`eth_createAccessList` at block
    /// 26564392); its bitmap word where the compiler lays out `tickBitmap` (slot 15 of
    /// `TokenStorage`), as no call of the pair reads that word while no loan is open.
    const LOAN_VERSION_0_7: Word =
        hex!("fba42758897d6cf5767915b0302e2d9ab1cd078cc240242215791b65c4b6d82a");
    const LOAN_DATA_0_7_2: Word =
        hex!("427b03b816ad682cf35c4fbc566af23cf565ab9d3981c5dabaab1514538b441b");
    const LOAN_BITMAP_0_7: Word =
        hex!("15dc1a870eeca4d3dff0d11e0a504faf4c1b871f6b0b4f8bcb4af46bc2321106");

    fn last_bytes(changes: &PairTxChanges) -> Vec<(&str, u8)> {
        changes
            .attributes
            .iter()
            .map(|a| (a.name.as_str(), a.value[a.value.len() - 1]))
            .collect()
    }

    /// A transaction that writes only a loan tick's version is read: the tick enters at version 2,
    /// with nothing at that version and its bitmap bit clear.
    #[test]
    fn test_a_loan_version_written_alone_brings_its_tick_in() {
        let writes = HashMap::from([(LOAN_VERSION_0_7, with_byte(31, 2))]);
        let changes = pair_tx_changes(&Map(HashMap::new()), &writes, &[7], &scalar_slots(), false);
        assert_eq!(
            last_bytes(&changes),
            vec![
                ("loans0/7/amount", 0),
                ("loans0/7/collateral", 0),
                ("loans0/7/collateral_shares", 0),
                ("loans0/7/lent_collateral", 0),
                ("loans0/7/loans", 0),
                ("loans0/7/populated", 0),
                ("loans0/7/scaled_debt", 0),
                ("loans0/7/version", 2),
            ]
        );
    }

    /// A loan tick's `populated` is its bit in the bitmap, not a bit of its version: tick 7's index
    /// is 0x807ff8, bit 248 of its word, which version 2 does not have.
    #[test]
    fn test_a_loan_tick_is_populated_by_its_bitmap_bit() {
        let mut map_word = [0u8; 32];
        map_word[0] = 1;
        let writes = HashMap::from([
            (LOAN_VERSION_0_7, with_byte(31, 2)),
            (LOAN_BITMAP_0_7, map_word),
            (add(&LOAN_DATA_0_7_2, 1), with_byte(31, 7)),
        ]);
        let changes = pair_tx_changes(&Map(HashMap::new()), &writes, &[7], &scalar_slots(), false);
        let created = last_bytes(&changes);
        assert_eq!(created[0], ("loans0/7/amount", 7));
        assert_eq!(created[5], ("loans0/7/populated", 1));
        assert_eq!(created[7], ("loans0/7/version", 2));
    }

    /// Side 0's loan tick 7 at version 0, its data where the node reads it for
    /// `getTickData0(7, 0)`.
    const LOAN_DATA_0_7_0: Word =
        hex!("16842f85b683def7aaab56b75dbc34323d17ecae7f483afc6a1efdc05160723f");

    /// A loan tick is read again when a transaction writes only one of the slots it depends on: its
    /// data at version 0 (the tick enters), its data at its version, its bitmap word.
    #[test]
    fn test_a_loan_tick_is_read_again_from_any_of_its_slots() {
        let mut map_word = [0u8; 32];
        map_word[0] = 1;
        let at_version_2 = HashMap::from([
            (LOAN_VERSION_0_7, with_byte(31, 2)),
            (add(&LOAN_DATA_0_7_2, 1), with_byte(31, 7)),
        ]);
        for (before, write, expected) in [
            (HashMap::new(), (add(&LOAN_DATA_0_7_0, 1), with_byte(31, 9)), ("loans0/7/amount", 9)),
            (
                at_version_2.clone(),
                (add(&LOAN_DATA_0_7_2, 1), with_byte(31, 5)),
                ("loans0/7/amount", 5),
            ),
            (at_version_2, (LOAN_BITMAP_0_7, map_word), ("loans0/7/populated", 1)),
        ] {
            let writes = HashMap::from([write]);
            let changes = pair_tx_changes(&Map(before), &writes, &[7], &scalar_slots(), false);
            assert!(last_bytes(&changes).contains(&expected), "{expected:?}");
        }
    }

    /// Side 0's order tick 6: its lent bucket at version 0 and its versions word, where the node
    /// reads them for `getExecBucket(6, true)`; tick 0's versions word (ticks 0 and 1), where it
    /// reads it for `getExecTickVersion(0, true)`.
    const LENT_BUCKET_0_6_0: Word =
        hex!("82d86204c4c47effa6777aa029be9c491db89c8c52faf1465ebed73321e4c232");
    const EXEC_VERSIONS_0_6: Word =
        hex!("ea0acb2193bec8969d788c64d3034677a757af9c7bde2ffdda5e41fbc50d987a");
    const EXEC_VERSIONS_0_0: Word =
        hex!("ef9d451c2c8d31f43937d39d9d9ca72222c218f60d2aeb06e261f5f74f1017a8");

    fn value_of(changes: &PairTxChanges, name: &str) -> Option<Vec<u8>> {
        changes
            .attributes
            .iter()
            .find(|a| a.name == name)
            .map(|a| a.value.clone())
    }

    /// An order tick enters from its lent bucket at version 0, from a leg moved to a version where
    /// nothing is yet (tag 0, no words), and from tick 0's versions word; a bucket written alone at
    /// the version its leg holds is read again.
    #[test]
    fn test_an_order_tick_is_read_from_its_slots_at_the_chain() {
        let empty = || Map(HashMap::new());
        let lent = HashMap::from([(LENT_BUCKET_0_6_0, with_byte(31, 7))]);
        let changes = pair_tx_changes(&empty(), &lent, &[6], &scalar_slots(), false);
        assert_eq!(
            value_of(&changes, "exec0/6/lent/order_norm_shares"),
            Some(with_byte(31, 7).to_vec())
        );

        // the lent leg at version 3, tag 0
        let moved = HashMap::from([(EXEC_VERSIONS_0_6, with_byte(31, 0x30))]);
        let changes = pair_tx_changes(&empty(), &moved, &[6], &scalar_slots(), false);
        assert_eq!(value_of(&changes, "exec0/6/lent/version"), Some(3u64.to_be_bytes().to_vec()));

        let before = Map(moved);
        let filled = HashMap::from([(bucket_base(0, 6, 3, true), with_byte(31, 5))]);
        let changes = pair_tx_changes(&before, &filled, &[6], &scalar_slots(), false);
        assert_eq!(
            value_of(&changes, "exec0/6/lent/order_norm_shares"),
            Some(with_byte(31, 5).to_vec())
        );

        // tick 0's lent leg (shift 0) tagged
        let tagged = HashMap::from([(EXEC_VERSIONS_0_0, with_byte(31, 1))]);
        let changes = pair_tx_changes(&empty(), &tagged, &[0], &scalar_slots(), false);
        assert_eq!(value_of(&changes, "exec0/0/lent/tag"), Some(vec![1]));
    }

    /// The surplus advances and side 0's fronted yield where the node reads them for
    /// `getSurplusAdvance(true)` and `getFrontedYield(true)`, and a pause: each a scalar update.
    #[test]
    fn test_scalars_at_the_chain_slots_and_a_pause() {
        let surplus = hex!("437b3950e7479785ca551c4cb45c62a70cbd1a37f13845eeab0b7f480290d14c");
        let fronted = hex!("437b3950e7479785ca551c4cb45c62a70cbd1a37f13845eeab0b7f480290cd1b");
        let mut advances = with_byte(31, 9);
        advances[15] = 4;
        let writes = HashMap::from([
            (surplus, advances),
            (fronted, with_byte(15, 6)),
            (main_slot(19), with_byte(23, 1)),
        ]);
        let changes = pair_tx_changes(&Map(HashMap::new()), &writes, &[], &scalar_slots(), false);
        let updated = last_bytes(&changes);
        for expected in [
            ("surplus_advance0", 9),
            ("surplus_advance1", 4),
            ("token0/fronted_yield", 6),
            ("paused_mask", 1),
        ] {
            assert!(updated.contains(&expected), "{expected:?}");
        }
        assert_eq!(changes.paused, Some(true));
    }

    /// Six fields of side 0's `TokenStorage`, zero throughout the pairs' histories to 4 December
    /// 2026, where the compiler lays them out: `surplusAdvanced` (slot 1, byte 31),
    /// `unrealizedInterestCut` (slot 2, from byte 16), `interestCutFraction` (slot 3, from byte 23,
    /// 9 bytes), `reserveDust` (slot 8, from byte 16), `collateralBalance` (slot 10, from byte 16),
    /// `fillClaimsOwed` (slot 12).
    #[test]
    fn test_token_fields_no_history_holds_at_their_offsets() {
        let slot = |k: u8| {
            let mut s = hex!("437b3950e7479785ca551c4cb45c62a70cbd1a37f13845eeab0b7f480290cd16");
            s[31] += k;
            s
        };
        let writes = HashMap::from([
            (slot(1), with_byte(0, 1)),
            (slot(2), with_byte(15, 2)),
            (slot(3), with_byte(8, 3)),
            (slot(8), with_byte(15, 4)),
            (slot(10), with_byte(15, 6)),
            (slot(12), with_byte(31, 5)),
        ]);
        let changes = pair_tx_changes(&Map(HashMap::new()), &writes, &[], &scalar_slots(), false);
        assert_eq!(
            last_bytes(&changes),
            vec![
                ("token0/collateral_balance", 6),
                ("token0/fill_claims_owed", 5),
                ("token0/interest_cut_fraction", 3),
                ("token0/reserve_dust", 4),
                ("token0/surplus_advanced", 1),
                ("token0/unrealized_interest_cut", 2),
            ]
        );
    }

    /// Order tick 40,000's lent bucket at version 0, where the node reads it for
    /// `getExecBucket(40000, true)`: a tick past 2^15 keeps its 24 bits in its `TickId`.
    #[test]
    fn test_an_order_tick_past_2_15_reads_its_bucket() {
        let bucket = hex!("213b4d153e6ec2ac57bd55a01e6cf9d794f49e64ffff3ff227e576c8b347a1af");
        let writes = HashMap::from([(bucket, with_byte(31, 7))]);
        let changes =
            pair_tx_changes(&Map(HashMap::new()), &writes, &[40000], &scalar_slots(), false);
        let shares = value_of(&changes, "exec0/40000/lent/order_norm_shares");
        assert_eq!(shares, Some(with_byte(31, 7).to_vec()));
    }

    /// An order tick reads each sub-bucket at its own version: the versions word holds a leg per
    /// sub-bucket, its version in bits 4-63 and its tag in bits 0-3, and a version moves on once a
    /// bucket is consumed whole (the pairs' histories to 4 December 2026 hold none past 0). Here
    /// tick 6's lent leg is at version 258 with tag 1, its dead leg at version 3 with tag 13.
    #[test]
    fn test_an_order_tick_reads_its_buckets_at_their_versions() {
        let (side, tick) = (0, 6);
        let mut versions = [0u8; 32];
        // the lent leg at shift 0, the dead leg at shift 64
        (versions[30], versions[31], versions[23]) = (0x10, 0x21, 0x3d);
        let writes = HashMap::from([
            (side_slots(side, tick).versions, versions),
            (bucket_base(side, tick, 258, true), with_byte(31, 7)),
            (bucket_base(side, tick, 3, false), with_byte(31, 9)),
        ]);
        let changes =
            pair_tx_changes(&Map(HashMap::new()), &writes, &[tick], &scalar_slots(), false);
        let value = |name: &str| {
            let attribute = changes
                .attributes
                .iter()
                .find(|a| a.name == name)
                .unwrap();
            attribute.value.clone()
        };
        assert_eq!(value("exec0/6/lent/version"), 258u64.to_be_bytes());
        assert_eq!(value("exec0/6/lent/tag"), [1]);
        assert_eq!(value("exec0/6/lent/order_norm_shares"), with_byte(31, 7));
        assert_eq!(value("exec0/6/dead/version"), 3u64.to_be_bytes());
        assert_eq!(value("exec0/6/dead/tag"), [13]);
        assert_eq!(value("exec0/6/dead/order_norm_shares"), with_byte(31, 9));
    }

    /// The idle tokens of USDC/USDT's cell at tick -49 follow its first word, which transaction 110
    /// of Ethereum block 26529683 writes (`tests/fixtures/ethereum.json`).
    #[test]
    fn test_a_cell_holds_its_idle_tokens() {
        let slot = hex!("89a5263555ffa95b74cc8c96e3eeb0470ca687f586d38a01273cd154ae15b20d");
        let mut idle = with_byte(31, 7);
        idle[15] = 9;
        let writes = HashMap::from([(slot, idle)]);
        let empty = Map(HashMap::new());
        let changes = pair_tx_changes(&empty, &writes, &[-49], &scalar_slots(), false);
        let created: Vec<(&str, u8)> = changes
            .attributes
            .iter()
            .map(|a| (a.name.as_str(), a.value[15]))
            .collect();
        assert_eq!(created, vec![("cells/-49/idle0", 7), ("cells/-49/idle1", 9)]);
    }

    /// A transaction that writes only a tick's bitmap word still updates `populated`.
    #[test]
    fn test_a_bitmap_write_alone_updates_populated() {
        let (side, tick) = (1, -49);
        let slots = side_slots(side, tick);
        // in the grid through its dead leg's tag (tick -49 is odd: the dead leg is bits 192-255)
        let before = Map(HashMap::from([(slots.versions, with_byte(7, 13))]));
        let index = bitmap_index(tick) & 0xff;
        let mut map_word = [0u8; 32];
        map_word[31 - (index / 8) as usize] = 1 << (index % 8);
        let writes = HashMap::from([(slots.exec_map, map_word)]);
        let changes = pair_tx_changes(&before, &writes, &[tick], &scalar_slots(), false);
        let updated: Vec<(&str, &[u8], i32)> = changes
            .attributes
            .iter()
            .map(|a| (a.name.as_str(), a.value.as_slice(), a.change))
            .collect();
        assert_eq!(updated, vec![("exec1/-49/populated", &[1u8][..], ChangeType::Update as i32)]);
    }
}
