//! The storage layout of a LimitOrders book, and how a book is cut into components.
//!
//! A book is the pair `token0 < token1`, with the native token as the zero address. Its asks sell
//! token0 and its bids sell token1, each at a level: `level * 100` is the tick of the price. The
//! slots of a book are offsets from its id (`LimitOrdersStorageLayout.sol`): a level has the index
//! `level + LEVEL_INDEX_OFFSET`, its head word is at
//! `bookId + LEVELS_OFFSET + (side << 25) + (index << 1)`, and the size of its queued cohort is in
//! the next slot.
//!
//! A take names a window of levels and reads one bitmap word for every 256 indexes the window
//! spans (`LimitOrders._take`), so a component is one band: the 256 levels of one bitmap word, on
//! both sides. A swap through a band is a take over exactly that word.
use anyhow::{anyhow, Result};
use hex_literal::hex;
use serde::Deserialize;
use tiny_keccak::{Hasher, Keccak};
use tycho_substreams::prelude::*;

pub(crate) const PROTOCOL_TYPE: &str = "ekubo_v3_limit_orders_band";

pub(crate) type Word = [u8; 32];
pub(crate) type Address = [u8; 20];

/// `LimitOrdersStorageLayout.LEVELS_OFFSET`.
const LEVELS_OFFSET: Word =
    hex!("b82294549807ef52c6f5b5760b8d737ceb017955058f25534976edb072b412ef");
/// `LimitOrdersStorageLayout.LEVEL_INDEX_OFFSET`.
const LEVEL_INDEX_OFFSET: i32 = 0x800000;
/// `MIN_LEVEL` and `MAX_LEVEL` of `math/levels.sol`: a take reverts on a window outside them.
const MIN_LEVEL: i32 = -887228;
const MAX_LEVEL: i32 = 887228;
/// The bytes of a head word that hold `remaining`, its low 112 bits (`types/levelHead.sol`).
const REMAINING_BYTES: usize = 14;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Params {
    /// The LimitOrders contract, hex without 0x.
    limit_orders: String,
}

/// The LimitOrders contract the manifest's params name.
pub(crate) fn limit_orders(params: &str) -> Result<Address> {
    let params: Params = serde_qs::from_str(params)?;
    hex::decode(&params.limit_orders)?
        .try_into()
        .map_err(|_| anyhow!("{} is not a 20-byte address", params.limit_orders))
}

fn keccak(data: &[u8]) -> Word {
    let mut hasher = Keccak::v256();
    hasher.update(data);
    let mut out = [0u8; 32];
    hasher.finalize(&mut out);
    out
}

/// `a - b` modulo 2^256, both big-endian.
fn wrapping_sub(a: &Word, b: &Word) -> Word {
    let mut out = [0u8; 32];
    let mut borrow = false;
    for i in (0..32).rev() {
        let (diff, under) = a[i].overflowing_sub(b[i]);
        let (diff, under_borrow) = diff.overflowing_sub(borrow as u8);
        out[i] = diff;
        borrow = under || under_borrow;
    }
    out
}

/// A storage value as a 32-byte word.
pub(crate) fn word(value: &[u8]) -> Option<Word> {
    let mut out = [0u8; 32];
    out.get_mut(32usize.checked_sub(value.len())?..)?
        .copy_from_slice(value);
    Some(out)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct Book {
    /// `keccak256(token0 ‖ token1)`, each as a 32-byte word (`LimitOrdersStorageLayout.bookId`).
    id: Word,
    token0: Address,
    token1: Address,
}

impl Book {
    /// The book a `forwarded_2374103877` call acts on: the function reads `token0` and `token1`
    /// from the second and third words of its arguments, whatever the payload (LimitOrders.sol,
    /// `calldataload(36)` and `calldataload(68)`), and reverts unless both are clean, sorted
    /// addresses. It is the contract's only function that writes storage.
    pub(crate) fn from_call_input(input: &[u8]) -> Option<Self> {
        let tokens = input.get(36..100)?;
        Some(Self {
            id: keccak(tokens),
            token0: tokens[12..32].try_into().ok()?,
            token1: tokens[44..64].try_into().ok()?,
        })
    }

    pub(crate) fn tokens(&self) -> [&[u8]; 2] {
        [&self.token0, &self.token1]
    }
}

/// The side of a book: asks sell token0 and are side 0 of the layout, bids sell token1.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Side {
    Asks,
    Bids,
}

/// The two sizes a level holds, both of the token its side sells.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Field {
    /// What takers have not yet filled of the head cohort. The level's bit in the bitmap is set
    /// exactly while this is not zero: `_set` and `_fillLevel` flip the bit when the head cohort
    /// empties with nothing queued, and when the first order joins an empty level.
    Remaining,
    /// The size of the cohort queued behind the head, which a take fills once the head is
    /// exhausted. Not zero only while `remaining` is not.
    Queued,
}

/// A slot that holds a size of one level of a book.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct LevelSlot {
    pub(crate) side: Side,
    /// `level + LEVEL_INDEX_OFFSET`, below 2^24.
    index: u32,
    pub(crate) field: Field,
}

impl LevelSlot {
    /// The level slot of `book` at storage key `key`, unless the key is another kind of slot: a
    /// bitmap word or an order, which the layout places elsewhere.
    pub(crate) fn decode(book: &Book, key: &[u8]) -> Option<Self> {
        let offset = wrapping_sub(&wrapping_sub(&word(key)?, &book.id), &LEVELS_OFFSET);
        let (high, low) = offset.split_at(28);
        let low = u32::from_be_bytes(low.try_into().ok()?);
        // 2 sides of 2^24 indexes, two slots each.
        if high.iter().any(|byte| *byte != 0) || low >> 26 != 0 {
            return None;
        }
        Some(Self {
            side: if low >> 25 == 0 { Side::Asks } else { Side::Bids },
            index: (low >> 1) & 0xffffff,
            field: if low & 1 == 0 { Field::Remaining } else { Field::Queued },
        })
    }

    pub(crate) fn level(&self) -> i32 {
        self.index as i32 - LEVEL_INDEX_OFFSET
    }

    /// The bitmap word holding the level's bit.
    pub(crate) fn band(&self) -> u16 {
        (self.index >> 8) as u16
    }

    /// The size this slot's `stored` word holds, as a 32-byte big-endian integer.
    pub(crate) fn size(&self, stored: &Word) -> Word {
        match self.field {
            Field::Remaining => {
                let mut size = [0u8; 32];
                size[32 - REMAINING_BYTES..].copy_from_slice(&stored[32 - REMAINING_BYTES..]);
                size
            }
            Field::Queued => *stored,
        }
    }

    /// The state attribute that holds the size: `asks/<level>/remaining`, `bids/<level>/queued`.
    pub(crate) fn attribute(&self) -> String {
        let side = match self.side {
            Side::Asks => "asks",
            Side::Bids => "bids",
        };
        let field = match self.field {
            Field::Remaining => "remaining",
            Field::Queued => "queued",
        };
        format!("{side}/{}/{field}", self.level())
    }
}

/// One bitmap word of one book of the LimitOrders contract at `limit_orders`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct Band {
    pub(crate) book: Book,
    pub(crate) word: u16,
}

impl Band {
    /// `keccak256(limitOrders ‖ token0 ‖ token1 ‖ word)`, each as a 32-byte word. The contract
    /// address keeps the bands of another deployment, on this or another chain, apart.
    pub(crate) fn id(&self, limit_orders: &Address) -> String {
        let mut preimage = [0u8; 128];
        preimage[12..32].copy_from_slice(limit_orders);
        preimage[44..64].copy_from_slice(&self.book.token0);
        preimage[76..96].copy_from_slice(&self.book.token1);
        preimage[126..].copy_from_slice(&self.word.to_be_bytes());
        format!("0x{}", hex::encode(keccak(&preimage)))
    }

    /// The token the band's `side` sells, which is the token its sizes are in.
    pub(crate) fn sell_token(&self, side: Side) -> &[u8] {
        match side {
            Side::Asks => &self.book.token0,
            Side::Bids => &self.book.token1,
        }
    }

    /// The lowest and highest level of the band that a take accepts. Those are all 256 of its
    /// levels, except in the two bands the valid range ends in.
    fn levels(&self) -> (i32, i32) {
        let lowest = (i32::from(self.word) << 8) - LEVEL_INDEX_OFFSET;
        (lowest.max(MIN_LEVEL), (lowest + 0xff).min(MAX_LEVEL))
    }

    /// The band's component. Its static attributes are the contract it is a band of, which is
    /// where its levels are read and which the id only holds hashed, and its window of levels.
    pub(crate) fn component(&self, limit_orders: &Address) -> ProtocolComponent {
        let (min_level, max_level) = self.levels();
        ProtocolComponent::new(&self.id(limit_orders))
            .with_tokens(&self.book.tokens())
            .with_attributes(&[
                ("limit_orders", limit_orders.to_vec()),
                ("min_level", min_level.to_be_bytes().to_vec()),
                ("max_level", max_level.to_be_bytes().to_vec()),
            ])
            .as_swap_type(PROTOCOL_TYPE, ImplementationType::Custom)
    }
}
