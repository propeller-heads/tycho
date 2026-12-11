//! The ticks a pair's logs name.
//!
//! A tick holds storage only after one of these four events named it: an order placed, liquidity
//! deposited, a loan taken or moved. Every other action is on a tick that holds storage already.
//!
//! Six more events name the tick of the order bucket or loan tick data written in their call
//! (`logged_tick`). A word of either sits at a version, so its slot cannot be traced back to its
//! tick; instead, in the implementation's verified source (`lib.rs`), every write of one sits in
//! the same call as an event naming its `TickId`, with no return between them: `OrderPlaced` for a
//! placement, one of the six otherwise. The event follows the write, except that a fill's rescale
//! writes right after the fill's `OrderFilled` (`UniPoolPairSweep.sol:1096-1104`). The writers and
//! their events:
//!
//! - an order placed, `_commit` (`UniPoolPairLimitOrder.sol:350-442`): `OrderPlaced` (`:441`,
//!   `:515`);
//! - a sub-bucket filled by a swap or `fillTick`, `_fillSubBucket`
//!   (`UniPoolPairSweep.sol:1012-1110`): `OrderFilled` (`:1096-1098`), its two returns (`:1030`,
//!   `:1033`) before any write and the rescale that may follow it (`:1102-1104`) in the same call;
//! - a cell's pot booked by a deposit or a fill's flip, `_book` (`UniPoolPairFlip.sol:690-727`,
//!   from `:168-169` and `:342`): `ExecBucketPotUpdated` or `ExecBucketUpdated` (`:725-726`), its
//!   returns (`:698`, `:704`) before any bucket write;
//! - a cell's pot redeemed, `_redeemPotLeg` and `_resetBucket` (`UniPoolPairFlip.sol:813-883`): the
//!   same two (`:851-852`), its returns (`:823`, `:826`) before any write;
//! - a resting order cancelled, `_removeResting` and `_resetIfEmpty`
//!   (`UniPoolPairLimitOrderExit.sol:582-685`): `ExecBucketUpdated` (`:684`, `:479-483`);
//! - a filled order's output drawn from its slot's pot, `_drawFilledSlices`
//!   (`UniPoolPairLimitOrderExit.sol:960-966`, from `_settleFilledOutput`, `:912-942`):
//!   `OutputOwedUpdated` on a collect (`:865`, `:932`), and the event of the exit that follows
//!   otherwise, a cancel's (`:311`, `:328`, `:330`) or a closed slot's settle (`:432-433`);
//! - a closed slot's claimant settled, `_noteClosedSlotSettled`
//!   (`UniPoolPairLimitOrderExit.sol:1066-1079`): `ClosedSlotSettled` (`:1078`);
//! - a borrow, `_createLoan` (`UniPoolPairBorrow.sol:259-331`): `TickDataUpdated` (`:330`);
//! - a lend and an unlend of a loan's collateral, `_lend` and `_unlend`
//!   (`UniPoolPairLend.sol:137-200`, `:208-302`): `TickDataUpdated` (`:198`, `:300`);
//! - a repay, `_repayOne` (`UniPoolPairRepay.sol:144-362`): `TickDataUpdated` (`:361`), its return
//!   (`:164`) before any write;
//! - a loan moved, `_leaveTick` and `_joinTick` (`UniPoolPairMoveLoan.sol:158-171`, `:299-331`):
//!   `TickDataUpdated` for both ticks (`:104-105`).
//!
//! Two tick writes are followed by none of the ten events, and both write only slots a tick owns at
//! every version (`owners.rs`): a liquidation bumps the tick's version and clears its bitmap bit,
//! leaving its data behind (`UniPoolPairLiquidate.sol:1824-1832`), and a sweep clears the bit of a
//! sub-bucket worth nothing (`UniPoolPairSweep.sol:995-998`, `:1024-1030`). The pair's fallback
//! delegates its view selectors to a satellite outside that source, which `UniPoolPair.sol:61-62`
//! states implements only view and pure functions and so cannot write the pair's state.
//!
//! Decoded by position rather than through Abigen bindings: some carry a struct of more than 12
//! fields, and Abigen derives `Debug` and `PartialEq` on tuples, which Rust implements up to 12.

use hex_literal::hex;
use substreams_ethereum::pb::eth::v2::Log;

/// `OrderPlaced(address indexed owner, uint256 indexed orderId, OrderPlacedData data)`
pub(crate) const ORDER_PLACED: [u8; 32] =
    hex!("e73017f2fabf0bbff329037d9d2122f2f7ed3259615f5f14b231263e9e4db633");
/// `LiquidityDeposited(address indexed owner, int24 indexed tick, ...)`
pub(crate) const LIQUIDITY_DEPOSITED: [u8; 32] =
    hex!("9ebc87034089ff77fb6762f82e2dd4ee9b6d444420098beaee21c64f930d93ad");
/// `Loan(address indexed owner, address indexed to, uint256 indexed loanId, LoanData data)`
pub(crate) const LOAN: [u8; 32] =
    hex!("4cc7f6c42ec84b62c3057f7f9ed115f8aaa209b70cd7bdcd3adc058c5577c76a");
/// `LoanTickMoved(address indexed owner, uint256 indexed loanId, address indexed caller,
/// LoanTickMovedData data)`
pub(crate) const LOAN_TICK_MOVED: [u8; 32] =
    hex!("e77b445d07825d0f3788917f7b407cbcac7d5e66a8b53a2a2b86c82978fb7f9b");

/// `OrderFilled(TickId indexed bucketTickId, OrderFilledData data)`: a sub-bucket a swap or
/// `fillTick` filled.
pub(crate) const ORDER_FILLED: [u8; 32] =
    hex!("ddcf734117ac55fb6c556a9c19b580e8aa8c89be5ad4838462f6965568865e1a");
/// `ExecBucketUpdated(TickId indexed bucketTickId, ExecBucketData data)`: a resting order
/// cancelled, a cell's pot booked or redeemed.
pub(crate) const EXEC_BUCKET_UPDATED: [u8; 32] =
    hex!("cf6a1ff36466eb7a4ce22d64e790023a5cd60703a5270709c11daab06d7ce3ea");
/// `ExecBucketPotUpdated(TickId indexed bucketTickId, bool inputIsToken0, uint256 potNorm)`: a
/// fresh slot's pot booked or redeemed.
pub(crate) const EXEC_BUCKET_POT_UPDATED: [u8; 32] =
    hex!("858216cbc382e424c492c3b39a45dbfd27887bcc82930bb50ae28978f529702a");
/// `OutputOwedUpdated(TickId indexed bucketTickId, bool inputIsToken0, bool isLent, uint256
/// outputOwed)`: a collect that drew from the slot's pot.
pub(crate) const OUTPUT_OWED_UPDATED: [u8; 32] =
    hex!("f86e391df3a663b688d609739c387bbbb6ee22aa5df83c2cfd7370502324f555");
/// `ClosedSlotSettled(TickId indexed bucketTickId, bool inputIsToken0, bool isLent, uint64 count,
/// uint256 outputOwed, uint256 filledYieldValue)`: a claimant of a closed slot settled.
pub(crate) const CLOSED_SLOT_SETTLED: [u8; 32] =
    hex!("01d61c8b447e7ca0028c21152c2c02b0858f65e15058017c8e1317808c97aa55");
/// `TickDataUpdated(TickId indexed tickId, bool isToken0, uint256 loans, ...)`: a borrow, lend,
/// unlend, repay or move wrote the loan tick's data.
pub(crate) const TICK_DATA_UPDATED: [u8; 32] =
    hex!("98bfd36fcc5b1ec045bb0a24b74faf8335a033487788d7608722bd00380fc4fc");

/// The tick a log of the pair names, if it is one of the four events.
pub fn tick_of_log(log: &Log) -> Option<i32> {
    let topic = |i: usize| log.topics.get(i).map(Vec::as_slice);
    // the events' structs are static: their fields are words of the data
    let data_word = |i: usize| log.data.get(32 * i..32 * (i + 1));
    let topic0: [u8; 32] = topic(0)?.try_into().ok()?;
    // an `int24` topic ends with its tick, a `TickId` starts with it
    let tick = match topic0 {
        LIQUIDITY_DEPOSITED => topic(2)?.get(29..)?,
        // data.bucketTickId, data.tickId, data.toTickId
        ORDER_PLACED => &data_word(2)?[..3],
        LOAN => &data_word(1)?[..3],
        LOAN_TICK_MOVED => &data_word(2)?[..3],
        _ => return None,
    };
    tick_of_bytes(tick)
}

/// The tick a log of the pair names, if it is one of the four events of [`tick_of_log`] or one of
/// the six whose topic 1 is a `TickId`: every write of an order bucket or of a loan's tick data
/// sits in the same call as `OrderPlaced` (a placement) or one of the six (module doc).
pub fn logged_tick(log: &Log) -> Option<i32> {
    if let Some(tick) = tick_of_log(log) {
        return Some(tick);
    }
    let topic0: [u8; 32] = log
        .topics
        .first()?
        .as_slice()
        .try_into()
        .ok()?;
    match topic0 {
        ORDER_FILLED |
        EXEC_BUCKET_UPDATED |
        EXEC_BUCKET_POT_UPDATED |
        OUTPUT_OWED_UPDATED |
        CLOSED_SLOT_SETTLED |
        TICK_DATA_UPDATED => tick_of_bytes(log.topics.get(1)?.get(..3)?),
        _ => None,
    }
}

/// A tick's 24 bits, big-endian two's complement.
fn tick_of_bytes(tick: &[u8]) -> Option<i32> {
    let [a, b, c] = tick.try_into().ok()?;
    Some(i32::from_be_bytes([a, b, c, 0]) >> 8)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::layout::keccak;

    /// The topics are the keccak of the events' signatures in the ABI of the deployed
    /// implementation `0xe9a6bec51b484f5eb55b0528616e4378fa3080d7`.
    #[test]
    fn test_topics_match_the_signatures() {
        for (signature, topic0) in [
            ("OrderPlaced(address,uint256,(bool,bool,uint256,uint256,uint128,uint256,uint256,uint256,uint256,uint128,uint128,uint256,uint256,uint256,uint256,uint256,uint256,uint256,uint256))", ORDER_PLACED),
            ("LiquidityDeposited(address,int24,uint128,uint128,uint128,uint128,uint64,uint128,uint128,uint128)", LIQUIDITY_DEPOSITED),
            ("Loan(address,address,uint256,(bool,uint256,uint128,uint128,bool,uint128,uint128,uint256,uint128))", LOAN),
            ("LoanTickMoved(address,uint256,address,(bool,uint256,uint256,uint128,uint128))", LOAN_TICK_MOVED),
            ("OrderFilled(uint256,(bool,bool,uint256,uint256,uint256,uint256,bool,uint256,uint256,uint256,uint256))", ORDER_FILLED),
            ("ExecBucketUpdated(uint256,(bool,bool,uint256,uint256,uint256,uint256,uint256,uint256,uint256,uint256,uint256,uint256,uint256))", EXEC_BUCKET_UPDATED),
            ("ExecBucketPotUpdated(uint256,bool,uint256)", EXEC_BUCKET_POT_UPDATED),
            ("OutputOwedUpdated(uint256,bool,bool,uint256)", OUTPUT_OWED_UPDATED),
            ("ClosedSlotSettled(uint256,bool,bool,uint64,uint256,uint256)", CLOSED_SLOT_SETTLED),
            ("TickDataUpdated(uint256,bool,uint256,uint128,uint128,uint128,uint128,uint256)", TICK_DATA_UPDATED),
        ] {
            assert_eq!(keccak(signature.as_bytes()), topic0, "{signature}");
        }
    }

    /// The word whose last byte is `i`, its first three `tick`.
    fn tick_id(tick: [u8; 3], i: u8) -> [u8; 32] {
        let mut word = [i; 32];
        word[..3].copy_from_slice(&tick);
        word
    }

    #[test]
    fn test_reads_the_tick_of_each_event() {
        let data = [[1, 0, 1], [0, 0, 7], [0xff, 0xff, 0xcf]].map(|tick| tick_id(tick, 9));
        let data = data.concat();
        let mut topics = vec![vec![0; 32]; 3];
        topics[2][29..].copy_from_slice(&[0xff, 0xff, 0xce]);
        for (topic0, tick) in [
            (ORDER_PLACED, Some(-49)),
            (LIQUIDITY_DEPOSITED, Some(-50)),
            (LOAN, Some(7)),
            (LOAN_TICK_MOVED, Some(-49)),
            ([0; 32], None),
        ] {
            topics[0] = topic0.to_vec();
            let log = Log { topics: topics.clone(), data: data.clone(), ..Default::default() };
            assert_eq!(tick_of_log(&log), tick);
        }
        assert_eq!(tick_of_log(&Log::default()), None);
    }

    /// Each of the six events gives the top 24 bits of its topic 1, here -49 at version 7; a
    /// naming event gives its own tick, here `LiquidityDeposited`'s -50 in topic 2; an event
    /// outside the ten gives none, nor does one without topic 1.
    #[test]
    fn test_reads_the_tick_of_each_logged_event() {
        let mut topics = vec![vec![0; 32]; 3];
        topics[1] = tick_id([0xff, 0xff, 0xcf], 7).to_vec();
        topics[2][29..].copy_from_slice(&[0xff, 0xff, 0xce]);
        for (topic0, tick) in [
            (ORDER_FILLED, Some(-49)),
            (EXEC_BUCKET_UPDATED, Some(-49)),
            (EXEC_BUCKET_POT_UPDATED, Some(-49)),
            (OUTPUT_OWED_UPDATED, Some(-49)),
            (CLOSED_SLOT_SETTLED, Some(-49)),
            (TICK_DATA_UPDATED, Some(-49)),
            (LIQUIDITY_DEPOSITED, Some(-50)),
            ([0; 32], None),
        ] {
            topics[0] = topic0.to_vec();
            let log = Log { topics: topics.clone(), ..Default::default() };
            assert_eq!(logged_tick(&log), tick, "{}", hex::encode(topic0));
        }
        let bare = Log { topics: vec![ORDER_FILLED.to_vec()], ..Default::default() };
        assert_eq!(logged_tick(&bare), None);
    }
}
