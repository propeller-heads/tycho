//! Tests against the level slot of the first Ethereum order, as mainnet stored it, and the helpers
//! the modules' tests share.
//!
//! The order rests 1500000000000000 wei as an ask at level -204355 of the ETH/USDC book (block
//! 26673776), a take fills 1153465089675384 of it (block 26674533) and the maker withdraws the
//! rest (block 26674817). `HEAD_SLOT` and the head words are `cast storage` of the contract at
//! those blocks.
use substreams_ethereum::pb::eth::v2 as eth;
use tycho_substreams::prelude::*;

use crate::{
    book::{word, Address, Band, Book, Field, LevelSlot, Side},
    modules::{map_protocol_changes::band_changes, map_relative_balances::balance_deltas},
    trace::level_writes,
};

pub(crate) const LIMIT_ORDERS: &str = "4595274bb18aaa81fefcf9e4dbcb018dd0d4b05a";
pub(crate) const ETH: &str = "0000000000000000000000000000000000000000";
pub(crate) const USDC: &str = "a0b86991c6218b36c1d19d4a2e9eb0ce3606eb48";
pub(crate) const WBTC: &str = "2260fac5e5542a773aa44fbcfedf7c193bc2c599";
/// The ETH/USDC band holding level -204355: `keccak256` of the contract, the tokens and word
/// 31969, each as a 32-byte word (`cast keccak`).
pub(crate) const BAND_ID: &str =
    "0xa66163bb054a0387d267bc86cce7e6f6c8f44157f4cc4438bc90cf669df5aa17";
/// The head slot of ask level -204355 of the ETH/USDC book, and the queued slot after it.
pub(crate) const HEAD_SLOT: &str =
    "756e1d3e0728dfca3d7060b291d7a545e239c83e91739ed27c9643ee39aea94c";
pub(crate) const QUEUED_SLOT: &str =
    "756e1d3e0728dfca3d7060b291d7a545e239c83e91739ed27c9643ee39aea94d";
/// The bitmap word of that level, which is not a level slot.
pub(crate) const BITMAP_SLOT: &str =
    "87e1d61e88ad030f4a316dcc3ad5191c05c559cba8f1bbf94617927b0fe602a3";
pub(crate) const EMPTY: &str = "00";
/// Cohort 0, total and remaining 1500000000000000.
pub(crate) const HEAD_PLACED: &str =
    "000000000000000000000005543df729c0000000000000000005543df729c000";
/// Cohort 0, total 1500000000000000, remaining 346534910324616.
pub(crate) const HEAD_FILLED: &str =
    "000000000000000000000005543df729c00000000000000000013b2bf23b6f88";
/// Cohort 1, nothing in it.
pub(crate) const HEAD_WITHDRAWN: &str =
    "0000000200000000000000000000000000000000000000000000000000000000";
pub(crate) const LEVEL: i32 = -204355;

pub(crate) fn bytes(hex_str: &str) -> Vec<u8> {
    hex::decode(hex_str).unwrap()
}

pub(crate) fn limit_orders() -> Address {
    bytes(LIMIT_ORDERS).try_into().unwrap()
}

/// A storage word holding `size`.
pub(crate) fn size_word(size: u128) -> String {
    format!("{size:064x}")
}

/// The input of a `forwarded_2374103877` call for the book of `token0` and `token1`: the
/// selector, the original locker, the two tokens and a payload the indexer does not read.
pub(crate) fn forwarded(token0: &str, token1: &str) -> Vec<u8> {
    let mut input = bytes("00000001");
    input.extend([0x11; 32]);
    for token in [token0, token1] {
        input.extend([0u8; 12]);
        input.extend(bytes(token));
    }
    input.extend([0u8; 32]);
    input
}

/// A write of `account`'s storage: `(slot, before, after)`.
pub(crate) type Write<'a> = (&'a str, &'a str, &'a str);

/// A call to `to` with `input` that writes `to`'s storage, at ordinals counting up from `ordinal`.
pub(crate) fn call(to: &str, input: Vec<u8>, writes: &[Write], ordinal: u64) -> eth::Call {
    eth::Call {
        address: bytes(to),
        input,
        storage_changes: writes
            .iter()
            .zip(ordinal..)
            .map(|((slot, old, new), ordinal)| eth::StorageChange {
                address: bytes(to),
                key: bytes(slot),
                old_value: bytes(old),
                new_value: bytes(new),
                ordinal,
            })
            .collect(),
        ..Default::default()
    }
}

/// A call to the ETH/USDC book.
pub(crate) fn book_call(writes: &[Write], ordinal: u64) -> eth::Call {
    call(LIMIT_ORDERS, forwarded(ETH, USDC), writes, ordinal)
}

pub(crate) fn tx(calls: Vec<eth::Call>) -> eth::TransactionTrace {
    eth::TransactionTrace { hash: vec![0xaa; 32], index: 7, calls, ..Default::default() }
}

fn eth_usdc() -> Book {
    Book::from_call_input(&forwarded(ETH, USDC)).unwrap()
}

fn attribute(name: &str, size: u128, change: ChangeType) -> Attribute {
    Attribute { name: name.to_string(), value: bytes(&size_word(size)), change: change.into() }
}

#[test]
fn test_the_mainnet_slots_decode_to_the_level() {
    let book = eth_usdc();
    let head = LevelSlot::decode(&book, &bytes(HEAD_SLOT)).unwrap();
    assert_eq!((head.side, head.level(), head.field), (Side::Asks, LEVEL, Field::Remaining));
    assert_eq!(head.band(), 31969);
    assert_eq!(head.attribute(), "asks/-204355/remaining");
    let queued = LevelSlot::decode(&book, &bytes(QUEUED_SLOT)).unwrap();
    assert_eq!((queued.side, queued.level(), queued.field), (Side::Asks, LEVEL, Field::Queued));
    assert_eq!(queued.attribute(), "asks/-204355/queued");
    // The bitmap word of the level is not a level slot, nor are the slots just outside the range.
    assert_eq!(LevelSlot::decode(&book, &bytes(BITMAP_SLOT)), None);
    // The same key under another book is no level of it.
    let other = Book::from_call_input(&forwarded(WBTC, USDC)).unwrap();
    assert_eq!(LevelSlot::decode(&other, &bytes(HEAD_SLOT)), None);
}

#[test]
fn test_a_head_word_gives_its_remaining_size_alone() {
    let head = LevelSlot::decode(&eth_usdc(), &bytes(HEAD_SLOT)).unwrap();
    let size = |stored: &str| {
        head.size(&word(&bytes(stored)).unwrap())
            .to_vec()
    };
    assert_eq!(size(HEAD_PLACED), bytes(&size_word(1_500_000_000_000_000)));
    assert_eq!(size(HEAD_FILLED), bytes(&size_word(346_534_910_324_616)));
    // Its cohort number is not part of the size.
    assert_eq!(size(HEAD_WITHDRAWN), bytes(&size_word(0)));
}

#[test]
fn test_a_band_is_one_bitmap_word_of_one_book_of_one_contract() {
    let band = Band { book: eth_usdc(), word: 31969 };
    assert_eq!(band.id(&limit_orders()), BAND_ID);
    let other_contract: Address = [0x22; 20];
    assert_ne!(band.id(&other_contract), BAND_ID);
    assert_ne!(Band { word: 31970, ..band }.id(&limit_orders()), BAND_ID);

    let component = band.component(&limit_orders());
    assert_eq!(component.id, BAND_ID);
    assert_eq!(component.tokens, vec![bytes(ETH), bytes(USDC)]);
    assert!(component.contracts.is_empty());
    // Word 31969 holds indexes 8184064 to 8184319, which are levels -204544 to -204289.
    assert!(component.has_attributes(&[
        ("limit_orders", limit_orders().to_vec()),
        ("min_level", (-204544i32).to_be_bytes().to_vec()),
        ("max_level", (-204289i32).to_be_bytes().to_vec()),
    ]));
}

#[test]
fn test_the_bands_at_the_ends_of_the_range_stop_at_the_last_valid_level() {
    let levels = |word: u16| {
        let component = Band { book: eth_usdc(), word }.component(&limit_orders());
        let level = |name: &str| {
            i32::from_be_bytes(
                component
                    .get_attribute_value(name)
                    .unwrap()
                    .try_into()
                    .unwrap(),
            )
        };
        (level("min_level"), level("max_level"))
    };
    // MIN_LEVEL -887228 has index 7501380, in word 29302; MAX_LEVEL 887228 has 9275836, in 36233.
    assert_eq!(levels(29302), (-887228, -887041));
    assert_eq!(levels(36233), (887040, 887228));
}

#[test]
fn test_only_writes_of_the_contract_by_calls_that_hold_count() {
    let placed: &[Write] = &[(HEAD_SLOT, EMPTY, HEAD_PLACED), (BITMAP_SLOT, EMPTY, HEAD_PLACED)];
    let writes = |tx: &eth::TransactionTrace| level_writes(tx, &limit_orders()).count();
    // The head is a level slot, the bitmap word is not.
    assert_eq!(writes(&tx(vec![book_call(placed, 10)])), 1);
    // A reverted call wrote nothing.
    let reverted = eth::Call { state_reverted: true, ..book_call(placed, 10) };
    assert_eq!(writes(&tx(vec![reverted])), 0);
    // The same slot of another contract is not a level of the book.
    assert_eq!(writes(&tx(vec![call(USDC, forwarded(ETH, USDC), placed, 10)])), 0);
    // Nor is another account's storage written in a call to the contract.
    let mut foreign = book_call(placed, 10);
    foreign
        .storage_changes
        .iter_mut()
        .for_each(|change| change.address = bytes(USDC));
    assert_eq!(writes(&tx(vec![foreign])), 0);
    // An input too short to name a book.
    assert_eq!(writes(&tx(vec![call(LIMIT_ORDERS, bytes("00000001"), placed, 10)])), 0);
}

#[test]
fn test_the_mainnet_order_is_created_updated_and_deleted() {
    let changes = |old: &str, new: &str| {
        let bands =
            band_changes(&tx(vec![book_call(&[(HEAD_SLOT, old, new)], 10)]), &limit_orders());
        assert_eq!(bands.len(), 1);
        let (band, attributes) = bands.into_iter().next().unwrap();
        assert_eq!(band.id(&limit_orders()), BAND_ID);
        attributes
    };
    let name = "asks/-204355/remaining";
    assert_eq!(
        changes(EMPTY, HEAD_PLACED),
        vec![attribute(name, 1_500_000_000_000_000, ChangeType::Creation)]
    );
    assert_eq!(
        changes(HEAD_PLACED, HEAD_FILLED),
        vec![attribute(name, 346_534_910_324_616, ChangeType::Update)]
    );
    assert_eq!(
        changes(HEAD_FILLED, HEAD_WITHDRAWN),
        vec![attribute(name, 0, ChangeType::Deletion)]
    );
    // A head word whose size stays, as when the cohort number alone changes, changes nothing.
    assert_eq!(changes(EMPTY, HEAD_WITHDRAWN), vec![]);
}

#[test]
fn test_a_transaction_reports_each_size_once_from_before_it_to_after_it() {
    // Placed and partly filled in one transaction, by two calls.
    let placed_and_filled = tx(vec![
        book_call(&[(HEAD_SLOT, EMPTY, HEAD_PLACED)], 10),
        book_call(&[(HEAD_SLOT, HEAD_PLACED, HEAD_FILLED)], 20),
    ]);
    assert_eq!(
        band_changes(&placed_and_filled, &limit_orders())
            .into_values()
            .collect::<Vec<_>>(),
        vec![vec![attribute("asks/-204355/remaining", 346_534_910_324_616, ChangeType::Creation)]]
    );
    // Placed and withdrawn in one transaction: the band is still listed, for its creation.
    let placed_and_withdrawn = tx(vec![
        book_call(&[(HEAD_SLOT, EMPTY, HEAD_PLACED)], 10),
        book_call(&[(HEAD_SLOT, HEAD_PLACED, HEAD_WITHDRAWN)], 20),
    ]);
    assert_eq!(
        band_changes(&placed_and_withdrawn, &limit_orders())
            .into_values()
            .collect::<Vec<_>>(),
        vec![vec![]]
    );
    assert!(band_changes(&tx(vec![]), &limit_orders()).is_empty());
}

#[test]
fn test_a_queued_cohort_is_its_own_attribute() {
    let queued = size_word(7);
    let bands = band_changes(
        &tx(vec![book_call(
            &[(HEAD_SLOT, HEAD_PLACED, HEAD_FILLED), (QUEUED_SLOT, EMPTY, &queued)],
            10,
        )]),
        &limit_orders(),
    );
    assert_eq!(
        bands.into_values().collect::<Vec<_>>(),
        vec![vec![
            attribute("asks/-204355/remaining", 346_534_910_324_616, ChangeType::Update),
            attribute("asks/-204355/queued", 7, ChangeType::Creation),
        ]]
    );
}

fn delta(deltas: &[BalanceDelta]) -> Vec<(u64, Vec<u8>, i128)> {
    deltas
        .iter()
        .map(|delta| {
            assert_eq!(delta.component_id, BAND_ID.as_bytes());
            assert_eq!(delta.tx.as_ref().unwrap().index, 7);
            let amount = substreams::scalar::BigInt::from_signed_bytes_be(&delta.delta);
            (delta.ord, delta.token.clone(), amount.to_string().parse().unwrap())
        })
        .collect()
}

#[test]
fn test_each_write_moves_the_balance_of_the_token_its_side_sells() {
    let deltas = |writes: &[Write]| {
        delta(&balance_deltas(&tx(vec![book_call(writes, 10)]), &limit_orders()))
    };
    // The mainnet order: 1.5e15 wei of ETH placed, 1153465089675384 filled, the rest withdrawn.
    assert_eq!(
        deltas(&[(HEAD_SLOT, EMPTY, HEAD_PLACED)]),
        vec![(10, bytes(ETH), 1_500_000_000_000_000)]
    );
    assert_eq!(
        deltas(&[(HEAD_SLOT, HEAD_PLACED, HEAD_FILLED)]),
        vec![(10, bytes(ETH), -1_153_465_089_675_384)]
    );
    assert_eq!(
        deltas(&[(HEAD_SLOT, HEAD_FILLED, HEAD_WITHDRAWN)]),
        vec![(10, bytes(ETH), -346_534_910_324_616)]
    );
    // A write that leaves the size as it was moves nothing.
    assert_eq!(deltas(&[(HEAD_SLOT, EMPTY, HEAD_WITHDRAWN)]), vec![]);
}

#[test]
fn test_a_take_through_the_head_into_the_queued_cohort_nets_to_what_it_filled() {
    // 346534910324616 left in the head and 1000 queued. A take of all of the head and 400 of the
    // queued cohort promotes it: the head holds the 600 left and the queued slot is cleared.
    let queued = size_word(1000);
    let promoted = format!("{:08x}{:028x}{:028x}", 2u32, 1000u128, 600u128);
    let moved = delta(&balance_deltas(
        &tx(vec![book_call(
            &[(HEAD_SLOT, HEAD_FILLED, &promoted), (QUEUED_SLOT, &queued, EMPTY)],
            10,
        )]),
        &limit_orders(),
    ));
    assert_eq!(moved, vec![(10, bytes(ETH), 600 - 346_534_910_324_616), (11, bytes(ETH), -1000)]);
}

#[test]
fn test_a_bid_moves_the_balance_of_token1() {
    // The same level on the bid side is 2^25 slots further.
    let mut slot = bytes(HEAD_SLOT);
    slot[28] += 0x02;
    let bid_slot = hex::encode(&slot);
    let bid = LevelSlot::decode(&eth_usdc(), &slot).unwrap();
    assert_eq!(
        (bid.side, bid.level(), bid.attribute().as_str()),
        (Side::Bids, LEVEL, "bids/-204355/remaining")
    );
    let placed = size_word(5_000_000);
    assert_eq!(
        delta(&balance_deltas(
            &tx(vec![book_call(&[(&bid_slot, EMPTY, &placed)], 10)]),
            &limit_orders()
        )),
        vec![(10, bytes(USDC), 5_000_000)]
    );
}
