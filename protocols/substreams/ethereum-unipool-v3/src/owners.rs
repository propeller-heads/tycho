//! Which slots are a named tick's own, and the ticks a transaction's writes and logs bring in.
//!
//! A mapping slot is a hash: a write cannot be read back to its tick. Once one of the four naming
//! events of `ticks.rs` names a tick, `store_pair_slots` records the 9 slots that are the tick's
//! own at every version ([`static_owners`]): its cell's idle word and, for each token side, its
//! `tickVersion` and `execVersions` slots and its two bitmap words. The slots of an order bucket
//! and of a loan's tick data sit at a version instead, and every write of one logs an event naming
//! its tick (`ticks::logged_tick`).

use std::collections::{BTreeSet, HashMap};

use crate::{
    layout::{bit, bitmap_index, is_struct_slot, tick_of_bit, Word},
    state::{cell_slot, side_slots, Slots},
};

/// What a slot is to the ticks, stored as `[kind][side][32 bits, big-endian]`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Owner {
    /// A tick's cell, its word of idle tokens.
    Cell(i32),
    /// `tickVersion[tick]` of a side.
    TickVersion(u8, i32),
    /// `execVersions[m]` of a side, shared by ticks `2m` and `2m + 1`.
    Versions(u8, i32),
    /// Word `w` of a side's `execBitmap.map`, shared by 256 ticks.
    ExecMap(u8, u32),
    /// Word `w` of a side's `tickBitmap.map`, shared by 256 ticks.
    LoanMap(u8, u32),
}

impl Owner {
    pub fn encode(self) -> Vec<u8> {
        let (kind, side, value) = match self {
            Self::Cell(tick) => (1, 0, tick as u32),
            Self::TickVersion(side, tick) => (2, side, tick as u32),
            Self::Versions(side, half) => (3, side, half as u32),
            Self::ExecMap(side, word) => (4, side, word),
            Self::LoanMap(side, word) => (5, side, word),
        };
        let mut out = vec![kind, side];
        out.extend(value.to_be_bytes());
        out
    }

    /// Only this package writes owners, so any other value is a defect of the store.
    pub fn decode(bytes: &[u8]) -> Self {
        let [kind, side, a, b, c, d] = bytes
            .try_into()
            .expect("an owner is 6 bytes");
        let value = u32::from_be_bytes([a, b, c, d]);
        match kind {
            1 => Self::Cell(value as i32),
            2 => Self::TickVersion(side, value as i32),
            3 => Self::Versions(side, value as i32),
            4 => Self::ExecMap(side, value),
            5 => Self::LoanMap(side, value),
            _ => panic!("an owner kind of owners.rs, not {kind}"),
        }
    }
}

/// The 9 slots that are a tick's own at every version: its cell, then per side its `tickVersion`,
/// its `execVersions` slot and its words of `execBitmap` and `tickBitmap`.
pub fn static_owners(tick: i32) -> [(Word, Owner); 9] {
    let word = bitmap_index(tick) >> 8;
    let side = |s: u8| {
        let slots = side_slots(usize::from(s), tick);
        [
            (slots.tick_version, Owner::TickVersion(s, tick)),
            (slots.versions, Owner::Versions(s, tick >> 1)),
            (slots.exec_map, Owner::ExecMap(s, word)),
            (slots.loan_map, Owner::LoanMap(s, word)),
        ]
    };
    let [a, b, c, d] = side(0);
    let [e, f, g, h] = side(1);
    [(cell_slot(tick), Owner::Cell(tick)), a, b, c, d, e, f, g, h]
}

/// The named ticks a transaction may have written, sorted: the tick of each cell or `tickVersion`
/// slot it wrote, those of the two ticks of each `execVersions` slot that a naming event ever
/// named, the named ticks whose bit changed in each bitmap word, and the named ticks its logs name.
/// `writes` are its last values over `before`; `owner` looks a slot up, `named` tells whether a
/// naming event ever named a tick, which a tick the transaction names itself (`named_by_tx`) needs
/// not.
pub fn written_ticks(
    writes: &HashMap<Word, Word>,
    logged: &[i32],
    named_by_tx: &[i32],
    before: &impl Slots,
    owner: impl Fn(&Word) -> Option<Owner>,
    named: impl Fn(i32) -> bool,
) -> Vec<i32> {
    // one lookup per tick per transaction
    let mut known: HashMap<i32, bool> = named_by_tx
        .iter()
        .map(|tick| (*tick, true))
        .collect();
    let mut is_named = |tick: i32| {
        *known
            .entry(tick)
            .or_insert_with(|| named(tick))
    };
    let mut ticks = BTreeSet::new();
    for (slot, value) in writes {
        if is_struct_slot(slot) {
            continue;
        }
        match owner(slot) {
            // only a named tick's slots are recorded
            Some(Owner::Cell(tick) | Owner::TickVersion(_, tick)) => {
                ticks.insert(tick);
            }
            Some(Owner::Versions(_, half)) => {
                ticks.extend(
                    [2 * half, 2 * half + 1]
                        .into_iter()
                        .filter(|tick| is_named(*tick)),
                );
            }
            // a tick's `populated` is its bit, emitted only while the tick holds something: a bit
            // that did not change changes no attribute
            Some(Owner::ExecMap(_, word) | Owner::LoanMap(_, word)) => {
                let old = before.word(slot);
                for b in (0..256).filter(|b| bit(&old, *b) != bit(value, *b)) {
                    let tick = tick_of_bit(word, b);
                    if is_named(tick) {
                        ticks.insert(tick);
                    }
                }
            }
            // orders, positions, supply, nonces, the bucket and tick-data words: the logs name
            // the ticks of the latter
            None => {}
        }
    }
    for &tick in logged {
        if !ticks.contains(&tick) && is_named(tick) {
            ticks.insert(tick);
        }
    }
    ticks.into_iter().collect()
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use super::*;
    use crate::{layout::main_slot, state::tick_slots};

    /// Sets bit `bit` (0 = least significant) of a word.
    fn set_bit(word: &mut Word, bit: u32) {
        word[31 - (bit / 8) as usize] |= 1 << (bit % 8);
    }

    const TICKS: [i32; 8] = [-(1 << 23), -49, -1, 0, 1, 451, 40000, (1 << 23) - 1];

    #[test]
    fn test_owner_encoding_round_trips() {
        for owner in [
            Owner::Cell(-(1 << 23)),
            Owner::Cell((1 << 23) - 1),
            Owner::TickVersion(1, -49),
            Owner::Versions(0, -25),
            Owner::Versions(1, (1 << 22) - 1),
            Owner::ExecMap(1, 0xffff),
            Owner::LoanMap(0, 0),
        ] {
            let bytes = owner.encode();
            assert_eq!(bytes.len(), 6);
            assert_eq!(Owner::decode(&bytes), owner);
        }
        assert_eq!(Owner::Versions(1, -25).encode(), [3, 1, 0xff, 0xff, 0xff, 0xe7]);
    }

    /// Storage where every word is `[byte; 32]`.
    struct Filled(u8);
    impl Slots for Filled {
        fn word(&self, _slot: &Word) -> Word {
            [self.0; 32]
        }
    }

    /// Storage from a map, zero elsewhere, counting its reads.
    #[derive(Default)]
    struct Counted(HashMap<Word, Word>, RefCell<u32>);
    impl Slots for Counted {
        fn word(&self, slot: &Word) -> Word {
            *self.1.borrow_mut() += 1;
            self.0
                .get(slot)
                .copied()
                .unwrap_or([0; 32])
        }
    }

    /// The ticks one write brings in, with `named` the ticks a naming event ever named.
    fn brought_in(
        slot: Word,
        old: Word,
        new: Word,
        owners: &[(Word, Owner)],
        named: &[i32],
    ) -> Vec<i32> {
        let writes = HashMap::from([(slot, new)]);
        let before = Counted(HashMap::from([(slot, old)]), RefCell::default());
        let owner = |s: &Word| {
            owners
                .iter()
                .find(|(o, _)| o == s)
                .map(|(_, owner)| *owner)
        };
        written_ticks(&writes, &[], &[], &before, owner, |t| named.contains(&t))
    }

    /// A tick's 9 static slots are those of its slots that no version moves: they are the same
    /// at version 0, at the versions a word of 0x10 bytes holds and at the largest. A cell or a
    /// tick version brings its tick in, a versions word a tick of its two only when that one was
    /// named, a bitmap word a tick only when its own bit changes.
    #[test]
    fn test_static_owners_are_the_unversioned_slots_a_tick_reads() {
        for tick in TICKS {
            let owners = static_owners(tick);
            let mut unversioned: Vec<Word> = tick_slots(&Filled(0), tick);
            for byte in [0x10, 0xff] {
                let at = tick_slots(&Filled(byte), tick);
                unversioned.retain(|slot| at.contains(slot));
            }
            unversioned.sort();
            let mut own: Vec<Word> = owners
                .iter()
                .map(|(slot, _)| *slot)
                .collect();
            own.sort();
            assert_eq!(own, unversioned, "{tick}");

            let sibling = tick ^ 1;
            for (slot, owner) in owners {
                let changed = [1; 32];
                let got = |named: &[i32]| brought_in(slot, [0; 32], changed, &owners, named);
                match owner {
                    Owner::Cell(t) | Owner::TickVersion(_, t) => {
                        assert_eq!(t, tick);
                        assert_eq!(got(&[]), vec![tick]);
                    }
                    Owner::Versions(..) => {
                        assert_eq!(got(&[tick]), vec![tick]);
                        assert_eq!(got(&[sibling]), vec![sibling]);
                        assert_eq!(got(&[]), Vec::<i32>::new());
                    }
                    Owner::ExecMap(..) | Owner::LoanMap(..) => {
                        let index = bitmap_index(tick) & 0xff;
                        let other = (index + 1) % 256;
                        let mut own_bit = [0u8; 32];
                        set_bit(&mut own_bit, index);
                        let mut other_bit = [0u8; 32];
                        set_bit(&mut other_bit, other);
                        let flips = |old, new| brought_in(slot, old, new, &owners, &[tick]);
                        assert_eq!(flips([0; 32], own_bit), vec![tick]);
                        assert_eq!(flips(own_bit, [0; 32]), vec![tick]);
                        assert_eq!(flips([0; 32], other_bit), Vec::<i32>::new());
                        assert_eq!(flips(own_bit, own_bit), Vec::<i32>::new());
                    }
                }
            }
        }
    }

    /// Each owner resolves to its ticks with as few store reads as it needs: a bitmap word's old
    /// value is read once, a tick's naming once per transaction and never for a tick the
    /// transaction names itself; an unknown hashed slot is looked up and brings nothing in, a
    /// struct slot is not looked up.
    #[test]
    fn test_written_ticks_resolves_each_owner() {
        let side0 = side_slots(0, -49);
        let side1 = side_slots(1, 451);
        let cell = cell_slot(40000);
        let loan_version = side_slots(1, 7).tick_version;
        let exec_map = side0.exec_map;
        let mut old_map = [0u8; 32];
        set_bit(&mut old_map, bitmap_index(-47) & 0xff);
        let mut new_map = old_map;
        // -49 flips on, -48 (not named) flips on, -47 (named) does not move
        set_bit(&mut new_map, bitmap_index(-49) & 0xff);
        set_bit(&mut new_map, bitmap_index(-48) & 0xff);
        let unknown = [0x77; 32];
        let scalar = main_slot(9);
        let writes = HashMap::from([
            (cell, [1; 32]),
            (loan_version, [2; 32]),
            (side0.versions, [3; 32]),
            (side1.versions, [4; 32]),
            (exec_map, new_map),
            (unknown, [5; 32]),
            (scalar, [6; 32]),
        ]);
        let owners: HashMap<Word, Owner> = [
            (cell, Owner::Cell(40000)),
            (loan_version, Owner::TickVersion(1, 7)),
            (side0.versions, Owner::Versions(0, -25)),
            (side1.versions, Owner::Versions(1, 225)),
            (exec_map, Owner::ExecMap(0, bitmap_index(-49) >> 8)),
        ]
        .into();
        // -50 and -49 share a versions word, as do 450 and 451; -47 and 1000 come from the logs
        let named_ticks = [-50, -49, -47, 450, 451, 1000];
        let lookups = RefCell::new(Vec::new());
        let checks = RefCell::new(Vec::new());
        let before = Counted(HashMap::from([(exec_map, old_map)]), RefCell::default());
        let ticks = written_ticks(
            &writes,
            &[-47, 1000, 1001, 451],
            &[451],
            &before,
            |slot| {
                lookups.borrow_mut().push(*slot);
                owners.get(slot).copied()
            },
            |tick| {
                checks.borrow_mut().push(tick);
                named_ticks.contains(&tick)
            },
        );
        assert_eq!(ticks, vec![-50, -49, -47, 7, 450, 451, 1000, 40000]);
        assert_eq!(*before.1.borrow(), 1, "the bitmap word's old value, once");
        let mut lookups = lookups.into_inner();
        lookups.sort();
        let mut expected =
            vec![cell, loan_version, side0.versions, side1.versions, exec_map, unknown];
        expected.sort();
        assert_eq!(lookups, expected, "every written hashed slot once, no struct slot");
        let mut checks = checks.into_inner();
        checks.sort();
        assert_eq!(
            checks,
            vec![-50, -49, -48, -47, 450, 1000, 1001],
            "451 is named by the transaction"
        );
    }
}
