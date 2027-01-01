//! Fixtures shared by the state and feed tests: a WETH/USDC state, and a JSON-RPC node that serves
//! a front, its listing-door factory and the doors, with knobs for what a test wants it to get
//! wrong.

use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc, Mutex,
    },
    time::{Duration, Instant},
};

use alloy::{
    primitives::{address, aliases::U24, b256, keccak256, Address, B256, U256},
    providers::{
        bindings::IMulticall3::{
            aggregate3Call, getBlockNumberCall, getChainIdCall, getCurrentBlockTimestampCall,
            Call3, Result as Call3Result,
        },
        MULTICALL3_ADDRESS,
    },
    sol_types::{SolCall, SolValue},
};
use serde_json::Value;
use tycho_common::{
    models::{token::Token, Chain},
    Bytes,
};

use crate::{
    book::BookFeedConfig,
    pamm::protocols::efficient_prop::{
        ladder::Ladder,
        look::{
            globalPausedCall, isRiskPausedCall, pausedCall, routerCall, venueSnapshotCall,
            LENDABLE_WORD, RELEASABLE_WORD, SETTINGS_INDEX, SNAPSHOT_WORDS,
        },
        overrides::{BEACON_GENESIS, SLOT_SECS, STATE_METHOD},
        reader::{
            clockCall, complianceConfigCall, deskCellOfCall, doorOfCall, doorViewCall,
            laneStateOfCall, poolCodeVersionCall, quoteCall, quoteFillableCall, quoteFromCall,
            safetyHooksCall, tokenCountCall, venueCountCall, venueInfoCall, BASECall,
            CELL_CODEHASHCall, DOOR_CODEHASHCall, DoorView, FRONTCall, LANE_KINDCall, LISTINGCall,
            Timing, IMPLEMENTATION_SLOT, POOL_VERSION,
        },
        state::EfficientPropState,
        steps::{
            encode_capability, encode_plan, swapStepsCall, PoolPath, StepCapability, StepDesc,
            StepStatus, SwapStepPlan,
        },
        walk::{Quote, SideWalk},
        EfficientPropDeployment,
    },
    snapshot_feed::http::test_support::{
        spawn_http_server, MockHttpServer, MockRequest, MockResponse,
    },
};

pub(super) const FRONT: Address = Address::repeat_byte(0xf0);
pub(super) const FACTORY: Address = Address::repeat_byte(0xfa);
pub(super) const IMPLEMENTATION: Address = Address::repeat_byte(0x1a);
/// The router that every fake pool's lenders sit at.
pub(super) const ROUTER: Address = Address::repeat_byte(0x70);
/// The creation code hash of the fake factory's doors.
pub(super) const DOOR_CODEHASH: B256 = B256::repeat_byte(0xdc);
/// The creation code hash of the fake front's desk contracts, a made-up one.
pub(super) const CELL_CODEHASH: B256 = B256::repeat_byte(0xce);

/// How far into its second the fake BNB Chain node's latest block was made, ms.
pub(super) const BNB_HEAD_SUB_MS: u64 = 300;

/// BNB Chain's millisecond precompile (BEP-706).
const MS_PRECOMPILE: Address = address!("0000000000000000000000000000000000000070");

/// ArbSys, the system precompile of Arbitrum's chains.
const ARBSYS: Address = address!("0000000000000000000000000000000000000064");
/// `arbBlockNumber()`, ArbSys's read of the chain's own block number.
const ARB_BLOCK_NUMBER_SELECTOR: [u8; 4] = [0xa3, 0xb1, 0xb3, 0x1d];

/// Pair `i`'s quote word is at this plus `i` in a desk contract.
pub(super) const QUOTE_BASE: u64 = 0x100;
/// Pair `i`'s firm word is at this plus `i`.
pub(super) const FIRM_BASE: u64 = 0x200;

/// Quote words of pair slots 0, 7 and 255, each `(pair slot, desk epoch, quote word, block)`: at
/// desk epochs 0, 3 and 16,847,216, each stamped with its block. What a reader reads of them is
/// their stamp and their desk epoch (bits 0-62); none carries (bit 63) or is firm (bit 252), which
/// a test sets where it needs them. The desk words they land under are [`vector_desk_word`].
pub(super) const VECTOR_WORDS: [(u8, u32, &str, u64); 3] = [
    (0, 0, "000000000000040a01a1fa42207b012c0001012c2a003039000000000193c028", 26_460_200),
    (7, 3, "000000000201a60a01a1fa4231d7019a000900fa33abcdef000000030193c029", 26_460_201),
    (
        255,
        16_847_216,
        "000000000000000001a1fa42470f00007fff000000000000010111700193c02a",
        26_460_202,
    ),
];

/// The desk word, slot 1, of the vectors' desk at desk epoch `epoch`, not stopped: the vectors'
/// pusher in bits 0-159 and the epoch in bits 160-190.
pub(super) fn vector_desk_word(epoch: u32) -> U256 {
    (U256::from(epoch) << 160usize) |
        U256::from_str_radix("985442e6d7c3da32f2f0c8c65fb8f8c60dcabf03", 16).unwrap()
}

/// A desk word, slot 1: the vectors' pusher, the desk epoch and the stop.
pub(super) fn desk_word_of(epoch: u32, stopped: bool) -> B256 {
    B256::from(vector_desk_word(epoch) | (U256::from(u8::from(stopped)) << 224usize))
}

/// A pair's quote word as the desk contract stores it, of the fields a reader reads: the stamp
/// (the block's low 32 bits) at bits 0-31, the desk epoch it was written under at 32-62, carry at
/// 63 and firm state at 252.
pub(super) fn quote_word(stamp: u64, epoch: u32, carry: bool, firm: bool) -> B256 {
    B256::from(
        U256::from(stamp & 0xffff_ffff) |
            (U256::from(epoch & 0x7fff_ffff) << 32usize) |
            (U256::from(u8::from(carry)) << 63usize) |
            (U256::from(u8::from(firm)) << 252usize),
    )
}
const WETH: Address = address!("4200000000000000000000000000000000000006");
const USDC: Address = address!("833589fCD6eDb6E08f4c7C32D4f71b54bdA02913");
const CBBTC: Address = address!("cbB7C0000aB88B473b1f5aFd9ef808440eed33Bf");

/// The fake node's latest block timestamp, Unix seconds.
pub(super) const NODE_TIMESTAMP: u64 = 1_790_000_000;

/// The fake node's latest block number.
pub(super) const NODE_BLOCK: u64 = 38_000_000;

/// The gas the fake node grants one `eth_call`, geth's own default: an `aggregate3` spending more
/// runs out of it whole.
const NODE_CALL_GAS: u64 = 50_000_000;

/// What `block.number` answers on the fake Arbitrum and Robinhood nodes: their parent chain's
/// block, never one of their own.
const PARENT_BLOCK: u64 = 26_679_797;

/// The beacon slot of the fake Ethereum node's next block.
pub(super) const ETHEREUM_SLOT: u64 = 15_264_665;

/// The fake Ethereum node's next block's time, Unix seconds: its slot's start.
pub(super) const ETHEREUM_NEXT_TIME: u64 = BEACON_GENESIS + SLOT_SECS * ETHEREUM_SLOT;

/// The fake Ethereum node's latest block number; its next is one more.
pub(super) const ETHEREUM_BLOCK: u64 = 24_000_000;

/// The hash a fake node names its latest block by, unless a test sets another.
pub(super) const HEAD_HASH: B256 = B256::repeat_byte(0xb1);

/// The hash the fake node's latest block names as its parent's.
pub(super) const PARENT_HASH: B256 = B256::repeat_byte(0xb2);

/// The BaseTime predeploy, whose `timestampMs()` answers the block's milliseconds.
const BASE_TIME: Address = address!("4200000000000000000000000000000000000030");

/// `timestampMs()`, which BaseTime answers.
const TIMESTAMP_MS_SELECTOR: [u8; 4] = [0x57, 0x45, 0xa6, 0x77];

/// The price source a fake listing is bound to unless a test says otherwise, as the front's
/// `registerSource` numbers them: the one a test's feed names, where it names any.
pub(super) const APPROVED_SOURCE: u32 = 1;

/// The lane a fake listing's price source stores its prints on, named in record word 2's low 160
/// bits: a guarded source's lane holds the prints a post replaced.
pub(super) const HOLD_LANE: Address = Address::repeat_byte(0x77);

alloy::sol! {
    function HOLD_MS() external view returns (uint256);
    function extSloads(bytes32[] calldata slots) external view returns (bytes32[] memory words);
    function custodyOf(uint8 token) external view returns (uint128 custody, uint128 idleFloor);
}

/// The fake front's cap on a word's life, ms, as Base's front sets it.
pub(super) const MAX_TTL_MS: u64 = 30_000;

/// The fence kinds a listing's settings word stores in its bits 228-229
/// (`PropAMMWords.FENCE_*`): a PRINT and a SESSION listing read a price print, a WORD listing
/// does not.
pub(super) const FENCE_PRINT: u64 = 0;
pub(super) const FENCE_WORD: u64 = 1;
pub(super) const FENCE_NONE: u64 = 2;
pub(super) const FENCE_SESSION: u64 = 3;

pub(super) fn bytes(address: Address) -> Bytes {
    Bytes::from(address.to_vec())
}

pub(super) fn weth_address() -> Address {
    WETH
}

pub(super) fn usdc_address() -> Address {
    USDC
}

pub(super) fn cbbtc_address() -> Address {
    CBBTC
}

pub(super) fn token(address: Address) -> Token {
    let (symbol, decimals) = match address {
        WETH => ("WETH", 18),
        USDC => ("USDC", 6),
        CBBTC => ("cbBTC", 8),
        _ => ("TKN", 18),
    };
    Token::new(&bytes(address), symbol, decimals, 0, &[Some(10_000)], Chain::Base, 100)
}

pub(super) fn weth() -> Token {
    token(WETH)
}

pub(super) fn usdc() -> Token {
    token(USDC)
}

/// WETH, USDC and cbBTC on Base, with no TVL floor.
pub(super) fn book_config() -> BookFeedConfig {
    let tokens: HashMap<Bytes, Token> = [WETH, USDC, CBBTC]
        .into_iter()
        .map(|address| (bytes(address), token(address)))
        .collect();
    BookFeedConfig { chain: Chain::Base, tokens: Arc::new(tokens), min_tvl_usd: 0.0 }
}

pub(super) fn deployment() -> EfficientPropDeployment {
    EfficientPropDeployment {
        front: bytes(FRONT),
        factory: bytes(FACTORY),
        implementations: vec![bytes(IMPLEMENTATION)],
    }
}

fn u(value: u128) -> U256 {
    U256::from(value)
}

/// Everything the feed and the HTTP client log, at every level, on this test's thread.
#[derive(Clone, Default)]
pub(super) struct Logs(pub Arc<Mutex<Vec<u8>>>);

impl Logs {
    /// How many times `text` was logged.
    pub(super) fn count(&self, text: &str) -> usize {
        let logged = self.0.lock().unwrap();
        std::str::from_utf8(&logged)
            .unwrap()
            .matches(text)
            .count()
    }

    /// Takes what is logged at WARN or above on this thread, until the guard is dropped.
    pub(super) fn warnings(&self) -> tracing::subscriber::DefaultGuard {
        let writer = self.clone();
        tracing::subscriber::set_default(
            tracing_subscriber::fmt()
                .with_max_level(tracing::Level::WARN)
                .with_ansi(false)
                .with_writer(move || writer.clone())
                .finish(),
        )
    }
}

impl std::io::Write for Logs {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0
            .lock()
            .map_err(|e| std::io::Error::other(e.to_string()))?
            .extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// A WETH/USDC door that sells 0.5 WETH for 1,499 USDC and 1 WETH for 2,990 USDC, and buys
/// 0.5 WETH for 1,505 USDC and 1 WETH for 3,010 USDC.
pub(super) fn weth_usdc_state() -> EfficientPropState {
    let ladder = |points: [(u128, u128); 2]| {
        Ladder::new(
            points
                .iter()
                .map(|&(a, o)| (u(a), u(o)))
                .collect(),
            None,
        )
        .unwrap()
    };
    EfficientPropState::new(
        weth(),
        usdc(),
        bytes(Address::repeat_byte(0xd1)),
        ladder([
            (500_000_000_000_000_000, 1_499_000_000),
            (1_000_000_000_000_000_000, 2_990_000_000),
        ]),
        ladder([
            (1_505_000_000, 500_000_000_000_000_000),
            (3_010_000_000, 1_000_000_000_000_000_000),
        ]),
    )
}

/// A WETH/USDC credit listing on Ethereum: its bid sells 0.05 WETH for 149.5 USDC and 0.1 WETH
/// for 299 USDC inside its pool's custody, and 0.25 WETH for 675 USDC and 1 WETH for 2,700 USDC
/// through its credit route; its ask is [`weth_usdc_state`]'s, inside custody.
pub(super) fn weth_usdc_credit_state() -> EfficientPropState {
    let bid = Ladder::new(
        [
            (50_000_000_000_000_000, 149_500_000),
            (100_000_000_000_000_000, 299_000_000),
            (250_000_000_000_000_000, 675_000_000),
            (1_000_000_000_000_000_000, 2_700_000_000),
        ]
        .iter()
        .map(|&(a, o)| (u(a), u(o)))
        .collect(),
        Some(2),
    )
    .unwrap();
    EfficientPropState { bid, ..weth_usdc_state() }
}

/// One side of a fake door: a price, filled between a minimum and a maximum input. The door
/// reverts for any other size, and refuses every size where `max_in` is zero.
#[derive(Clone, Debug)]
pub(super) struct FakeSide {
    /// Output atoms per `per` input atoms.
    pub price: U256,
    pub per: U256,
    pub min_in: U256,
    pub max_in: U256,
    /// Steps of the door's price: `(input size, offset ppm off the price)`, in order, each filled
    /// at the price less its offset and the last one extended to `max_in`. Empty is one flat
    /// price.
    pub rungs: Vec<(U256, u64)>,
    /// A credit listing's route: an input above the first amount fills whole at the second's
    /// price (output atoms per `per` input atoms), as the pool's own preview prices it, below the
    /// ladder's.
    pub credit_route: Option<(U256, U256)>,
    /// Optional Step-2 credit route pricing: an input above the first amount fills whole at the
    /// second's price (overrides `credit_route` above the Step-1/Step-2 boundary).
    pub step2_route: Option<(U256, U256)>,
    /// Where set, the most the side's `quoteFillable` reports of a probe the side does not fill
    /// whole: what its pool's custody fills, as a credit listing's door answers where its
    /// pool's preview does not fill the maker's whole depth. A probe it fills whole is answered
    /// whole.
    pub custody_most: Option<U256>,
    /// Where set, the bounds of the sizes past the first and up to the second that the door
    /// refuses, as a loan under its lender's least.
    pub refused: Option<(U256, U256)>,
    /// Where set, the front's walk of the side, which the door pays in place of the price, less
    /// so many base units at every size.
    pub walk: Option<(SideWalk, u64)>,
}

impl FakeSide {
    /// Sells WETH for USDC at 2,990, from 0.001 WETH to 1 WETH.
    pub(super) fn weth_bid() -> Self {
        Self {
            price: u(2_990_000_000),
            per: u(1_000_000_000_000_000_000),
            min_in: u(1_000_000_000_000_000),
            max_in: u(1_000_000_000_000_000_000),
            rungs: Vec::new(),
            credit_route: None,
            step2_route: None,
            custody_most: None,
            refused: None,
            walk: None,
        }
    }

    /// Buys WETH with USDC at 3,010, from 3 USDC to 3,010 USDC.
    pub(super) fn weth_ask() -> Self {
        Self {
            price: u(1_000_000_000_000_000_000),
            per: u(3_010_000_000),
            min_in: u(3_000_000),
            max_in: u(3_010_000_000),
            rungs: Vec::new(),
            credit_route: None,
            step2_route: None,
            custody_most: None,
            refused: None,
            walk: None,
        }
    }

    pub(super) fn closed() -> Self {
        Self {
            price: U256::ZERO,
            per: u(1),
            min_in: U256::ZERO,
            max_in: U256::ZERO,
            rungs: Vec::new(),
            credit_route: None,
            step2_route: None,
            custody_most: None,
            refused: None,
            walk: None,
        }
    }

    /// The WETH bid on stepped depth: 0.1 WETH at the price, 0.3 WETH 50 ppm under it and the
    /// rest to 1 WETH 150 ppm under it.
    pub(super) fn stepped_weth_bid() -> Self {
        Self {
            rungs: vec![
                (u(100_000_000_000_000_000), 0),
                (u(300_000_000_000_000_000), 50),
                (u(600_000_000_000_000_000), 150),
            ],
            ..Self::weth_bid()
        }
    }

    /// The WETH bid of a credit listing: the ladder's price up to 0.1 WETH, and above it the
    /// whole input at 2,700, the pool's own preview.
    pub(super) fn credit_weth_bid() -> Self {
        Self {
            credit_route: Some((u(100_000_000_000_000_000), u(2_700_000_000))),
            ..Self::weth_bid()
        }
    }

    /// The door's output for `amount_in`, or `None` where it refuses it.
    pub(super) fn quote(&self, amount_in: U256) -> Option<U256> {
        if self.refuses(amount_in) {
            return None;
        }
        self.walked(amount_in, 0)
    }

    /// Whether the side's own range refuses `amount_in`.
    fn refuses(&self, amount_in: U256) -> bool {
        self.refused
            .is_some_and(|(from, to)| from < amount_in && amount_in <= to)
    }

    /// The front's walk of `amount_in`, whatever the pool says of it, with every level's price cut
    /// by `discount` ppm, as the front cuts an aged listing's levels: once, before the output is
    /// rounded down.
    fn walked(&self, amount_in: U256, discount: u64) -> Option<U256> {
        if self.max_in.is_zero() || amount_in < self.min_in || amount_in > self.max_in {
            return None;
        }
        if let Some((walk, under)) = &self.walk {
            let (taken, out) = walk.walk(amount_in)?;
            return (taken == amount_in).then(|| out - U256::from(*under));
        }
        let ppm = u(1_000_000);
        let kept = ppm - U256::from(discount);
        if let Some((bound, price)) = self.step2_route {
            if amount_in > bound {
                return Some(amount_in * price * kept / (self.per * ppm));
            }
        }
        if let Some((prefix, price)) = self.credit_route {
            if amount_in > prefix {
                return Some(amount_in * price * kept / (self.per * ppm));
            }
        }
        if self.rungs.is_empty() {
            return Some(amount_in * self.price * kept / (self.per * ppm));
        }
        // Each step at its one price, the last to the side's end.
        let (mut left, mut out) = (amount_in, U256::ZERO);
        let mut at = U256::ZERO;
        let mut start = U256::ZERO;
        for (i, &(size, offset)) in self.rungs.iter().enumerate() {
            let end = if i + 1 == self.rungs.len() { U256::MAX } else { start + size };
            if end > at {
                let take = left.min(end - at);
                out += take * self.price * (ppm - U256::from(offset)) * kept / (ppm * ppm);
                left -= take;
                at += take;
            }
            start = end;
        }
        Some(out / self.per)
    }

    /// The ladder's own price of `amount_in`, as if custody held the output.
    fn planned(&self, amount_in: U256) -> Option<U256> {
        Self { credit_route: None, step2_route: None, refused: None, ..self.clone() }
            .quote(amount_in)
    }

    /// What the pool pays on the side out of its own balance: the ladder's output for the largest
    /// input its custody fills.
    pub(super) fn own_out(&self) -> U256 {
        let most = self
            .credit_route
            .map(|(prefix, _)| prefix)
            .or(self.custody_most)
            .unwrap_or(self.max_in);
        self.planned(most).unwrap_or_default()
    }

    fn fillable(&self, amount_in: U256) -> Option<(U256, U256)> {
        let fill = match self.custody_most {
            Some(custody) if amount_in > self.max_in => custody,
            _ => amount_in.min(self.max_in),
        };
        if fill.is_zero() {
            return Some((U256::ZERO, U256::ZERO));
        }
        Some((fill, self.quote(fill)?))
    }
}

/// What a listing's record holds of its maker's quote beside its times. All zero by default: with
/// no step base, the reader walks no side of it.
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct FakeQuote {
    /// The pair word's price-unit and board exponents.
    pub pair_word: U256,
    /// The standing word's price and offsets.
    pub word: U256,
    /// The quote's high half, `doorView`'s first depth word.
    pub high: U256,
    /// The step base, ppm, `doorView`'s `stepPpm`.
    pub step_ppm: u8,
    /// Each side's board word, the bid's first: record words 8 and 9.
    pub boards: [U256; 2],
}

impl FakeQuote {
    /// The front's walk of side `bid` of it.
    pub(super) fn walk(&self, bid: bool) -> SideWalk {
        SideWalk::of(
            &Quote::of_view(self.word, self.high),
            bid,
            self.pair_word,
            self.boards[usize::from(!bid)],
            u64::from(self.step_ppm),
        )
        .unwrap()
    }
}

/// How the fake door's quotes move with its clock, a device of the tests: it takes a discount,
/// ppm, off each level of `drift * aged / 1000` (each side's drift, ppm a second) and
/// `widen * sqrt(aged / 1000)`, both rounded up, `aged` being the word's age past the grace (ms),
/// and the premium while the clock is within its window of the latest of the word's maker time,
/// the side's nonce and the controls' nonce. The reader reads none of it: it sees only the door's
/// answers.
#[derive(Clone, Debug, Default)]
pub(super) struct FakeAging {
    pub bid_drift: u64,
    pub ask_drift: u64,
    pub widen: u64,
    pub grace_ms: u64,
    pub premium: u64,
    pub window_ms: u64,
    /// The controls' nonce and each side's nonce, ms.
    pub controls_nonce_ms: u64,
    pub bid_nonce_ms: u64,
    pub ask_nonce_ms: u64,
}

impl FakeAging {
    /// The discount, ppm, on side `bid` at the front's clock `now_ms` of a word made at
    /// `maker_ms`, as the front takes it.
    pub(super) fn discount(&self, bid: bool, maker_ms: u64, now_ms: u64) -> u64 {
        let aged = now_ms
            .saturating_sub(maker_ms)
            .saturating_sub(self.grace_ms);
        let drift = if bid { self.bid_drift } else { self.ask_drift };
        let mut c = (drift * aged).div_ceil(1000);
        if self.widen != 0 && aged != 0 {
            let square = u128::from(self.widen).pow(2) * u128::from(aged) * 1000;
            let mut root = square.isqrt();
            if root * root < square {
                root += 1;
            }
            c += u64::try_from(root.div_ceil(1000)).unwrap();
        }
        let nonce = if bid { self.bid_nonce_ms } else { self.ask_nonce_ms };
        let last = maker_ms
            .max(nonce)
            .max(self.controls_nonce_ms);
        if now_ms < last + self.window_ms {
            c += self.premium;
        }
        c
    }
}

/// A print a post replaced, which a guarded source's lane still holds: from `from_ms` on the
/// front's clock, for `for_ms`, each side priced at the held print where it is worse for its taker,
/// its output `bid_ppm` and `ask_ppm` lower than at the kept print alone (one of them zero: a post
/// that moves the price up holds the bid down, one that moves it down the ask).
#[derive(Clone, Copy, Debug)]
pub(super) struct FakeHold {
    pub from_ms: u64,
    pub for_ms: u64,
    pub bid_ppm: u64,
    pub ask_ppm: u64,
}

/// The slot of word `word` of listing `id`'s record in the front's storage: the store's `pools`
/// map, slot 18 of its namespace, keyed by the id.
pub(super) fn record_word_slot(id: u32, word: u64) -> U256 {
    let namespace = U256::from_be_bytes(
        b256!("ca023b73b2185d1ba92ba3c09f7870c56c9bdadd91407b68ebb408947da60b00").0,
    );
    let key = (U256::from(id), namespace + U256::from(18u8)).abi_encode();
    U256::from_be_bytes(keccak256(key).0) + U256::from(word)
}

/// A view a listing's pool is asked beside its door's quotes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum PoolView {
    CodeVersion,
    ComplianceConfig,
    SafetyHooks,
    TokenCount,
    LenderCount,
    /// The lender of this id.
    Lender(u8),
    /// What it pays of its own tokens on the side this word names.
    LaneState(U256),
    /// What it holds of its token of this index.
    Custody(u8),
    /// Whether everything, or what takes a risk, is stopped.
    Paused,
    RiskPaused,
    /// The router its lenders sit at.
    Router,
}

impl PoolView {
    /// The view the call `data` asks, if any.
    fn of(data: &[u8]) -> Option<Self> {
        match <[u8; 4]>::try_from(data.get(..4)?).ok()? {
            poolCodeVersionCall::SELECTOR => Some(Self::CodeVersion),
            complianceConfigCall::SELECTOR => Some(Self::ComplianceConfig),
            safetyHooksCall::SELECTOR => Some(Self::SafetyHooks),
            tokenCountCall::SELECTOR => Some(Self::TokenCount),
            venueCountCall::SELECTOR => Some(Self::LenderCount),
            venueInfoCall::SELECTOR => venueInfoCall::abi_decode(data)
                .ok()
                .map(|call| Self::Lender(call.id)),
            laneStateOfCall::SELECTOR => laneStateOfCall::abi_decode(data)
                .ok()
                .map(|call| Self::LaneState(call.sidePair)),
            custodyOfCall::SELECTOR => custodyOfCall::abi_decode(data)
                .ok()
                .map(|call| Self::Custody(call.token)),
            pausedCall::SELECTOR => Some(Self::Paused),
            isRiskPausedCall::SELECTOR => Some(Self::RiskPaused),
            routerCall::SELECTOR => Some(Self::Router),
            _ => None,
        }
    }
}

/// Optional override for a mock pool's `swapSteps(..., 0)` return bytes.
#[derive(Clone, Debug)]
pub(super) enum RawCapabilityOverride {
    Revert,
    Bytes(Vec<u8>),
}

/// Mock `swapSteps(tokenIn, tokenOut, amountIn)` behaviour for one direction of an upgraded pool.
#[derive(Clone, Debug)]
pub(super) struct FakeSideSteps {
    pub capability: StepCapability,
    pub custody_max: U256,
    pub own_coins_max: U256,
    pub own_lender_read_max: U256,
    pub step1: Option<StepDesc>,
    pub step1_bound_in: u128,
    pub step2: Option<StepDesc>,
    /// When set, `step1_bound_in` shifts to `.1` once the front's clock reaches `.0` ms.
    pub step1_bound_from: Option<(u64, u128)>,
    /// When set, `step1` switches to `.1` once the front's clock reaches `.0` ms (for testing
    /// same-gas op-code transitions across the sampling window, e.g. `RepayFullAndFree` ->
    /// `RepayPartial`).
    pub step1_from: Option<(u64, StepDesc)>,
    /// When set, 2-step plans for `amountIn >= .0` report `.1` as `step1_bound_in` (for testing
    /// that `reaches` selects the smallest fillable 2-step probe's boundary).
    pub step1_bound_in_large: Option<(U256, u128)>,
    /// Optional raw return override for `amountIn == 0`.
    pub raw_capability_override: Option<RawCapabilityOverride>,
    /// Optional raw 256-bit words returned for `amountIn > step1_bound_in` (for testing invalid
    /// step codes, malformed sized plans or other steps further up): of those whose size is under
    /// `amountIn`, the last one's.
    pub raw_above_bound: Option<Vec<(U256, U256)>>,
    /// Optional override for one exact `amountIn`: `Some((size, None))` reverts `swapSteps` at
    /// `size`; `Some((size, Some(word)))` returns `word` verbatim at `size`.
    pub raw_on_size: Option<(U256, Option<U256>)>,
}

impl FakeSideSteps {
    pub(super) fn second_step_off(max_pool_steps: u8) -> Self {
        Self {
            capability: StepCapability {
                multi_lender_pair: false,
                two_way_cross: false,
                max_pool_steps,
            },
            custody_max: U256::ZERO,
            own_coins_max: U256::ZERO,
            own_lender_read_max: U256::ZERO,
            step1: None,
            step1_bound_in: 0,
            step2: None,
            step1_bound_from: None,
            step1_from: None,
            step1_bound_in_large: None,
            raw_capability_override: None,
            raw_above_bound: None,
            raw_on_size: None,
        }
    }

    fn answer(&self, amount_in: U256, now_ms: u64) -> Option<Vec<u8>> {
        if amount_in.is_zero() {
            if let Some(ref raw) = self.raw_capability_override {
                return match raw {
                    RawCapabilityOverride::Revert => None,
                    RawCapabilityOverride::Bytes(bytes) => Some(bytes.clone()),
                };
            }
            let word = encode_capability(self.capability);
            return Some(swapStepsCall::abi_encode_returns(&word));
        }
        if let Some((target_size, raw)) = self.raw_on_size {
            if amount_in == target_size {
                return raw.map(|word| swapStepsCall::abi_encode_returns(&word));
            }
        }
        let bound = match self.step1_bound_from {
            Some((from_ms, moved)) if now_ms >= from_ms => moved,
            _ => self.step1_bound_in,
        };
        let active_step1 = match self.step1_from {
            Some((from_ms, moved)) if now_ms >= from_ms => Some(moved),
            _ => self.step1,
        };
        let bound_u256 = U256::from(bound);
        let reported_bound = match self.step1_bound_in_large {
            Some((threshold, alt)) if amount_in >= threshold => alt,
            _ => bound,
        };
        // `step1BoundIn` is 0 for 0-step or 1-step plans, and populated on 2-step plans.
        let plan = if amount_in <= self.custody_max {
            SwapStepPlan {
                capability: self.capability,
                status: StepStatus::Fillable,
                pool_path: PoolPath::OwnCoinsCheapFill,
                step1: None,
                step2: None,
                step1_bound_in: 0,
            }
        } else if amount_in <= self.own_coins_max {
            SwapStepPlan {
                capability: self.capability,
                status: StepStatus::Fillable,
                pool_path: PoolPath::OwnCoinsNoLenderRead,
                step1: None,
                step2: None,
                step1_bound_in: 0,
            }
        } else if amount_in <= self.own_lender_read_max {
            SwapStepPlan {
                capability: self.capability,
                status: StepStatus::Fillable,
                pool_path: PoolPath::OwnCoinsAfterLenderRead,
                step1: None,
                step2: None,
                step1_bound_in: 0,
            }
        } else if bound == 0 || amount_in <= bound_u256 {
            match active_step1 {
                Some(s1) => SwapStepPlan {
                    capability: self.capability,
                    status: StepStatus::Fillable,
                    pool_path: PoolPath::LenderSteps,
                    step1: Some(s1),
                    step2: None,
                    step1_bound_in: 0,
                },
                None => SwapStepPlan {
                    capability: self.capability,
                    status: StepStatus::Unfillable,
                    pool_path: PoolPath::OwnCoinsCheapFill,
                    step1: None,
                    step2: None,
                    step1_bound_in: 0,
                },
            }
        } else {
            if let Some(words) = &self.raw_above_bound {
                let (_, word) = words
                    .iter()
                    .rfind(|(from, _)| *from < amount_in)?;
                return Some(swapStepsCall::abi_encode_returns(word));
            }
            // A 2-step swap always finishes step 1 in full (`self.step1`), whereas `step1_from`
            // models a 1-step size transitioning from full to partial repay as interest accrues.
            match (self.step1, self.step2) {
                (Some(s1), Some(s2)) => SwapStepPlan {
                    capability: self.capability,
                    status: StepStatus::Fillable,
                    pool_path: PoolPath::LenderSteps,
                    step1: Some(s1),
                    step2: Some(s2),
                    step1_bound_in: reported_bound,
                },
                (Some(s1), None) => SwapStepPlan {
                    capability: self.capability,
                    status: StepStatus::Fillable,
                    pool_path: PoolPath::LenderSteps,
                    step1: Some(s1),
                    step2: None,
                    step1_bound_in: 0,
                },
                _ => SwapStepPlan {
                    capability: self.capability,
                    status: StepStatus::Unfillable,
                    pool_path: PoolPath::OwnCoinsCheapFill,
                    step1: None,
                    step2: None,
                    step1_bound_in: 0,
                },
            }
        };
        let word = encode_plan(plan);
        Some(swapStepsCall::abi_encode_returns(&word))
    }
}

/// A lender of a listing's pool.
#[derive(Clone, Copy, Debug)]
pub(super) struct FakeLender {
    /// Its collateral and what it lends, as indices of the pool's tokens.
    pub tokens: (u8, u8),
    /// The id of the pool's credit pair it lends to.
    pub pair: u8,
    /// The kind of lender it is.
    pub kind: u8,
    /// Its flags: bit 0 live, bit 1 fenced off, bit 2 lending, bit 6 in bad debt.
    pub flags: u8,
    /// What it can lend, and what it can give back of a pledge.
    pub cash: [U256; 2],
    /// What the read of that costs the node, gas.
    pub read_gas: u64,
}

impl FakeLender {
    /// A live lender of `kind` to the pool's hook pair, its token 1 lent on its token 0.
    pub(super) fn of(kind: u8) -> Self {
        Self { tokens: (0, 1), pair: 0, kind, flags: 1, cash: [U256::MAX; 2], read_gas: 0 }
    }

    /// What the pool answers to `venueInfo(uint8)` of it: its account, its pair's id, its
    /// collateral, what it lends, its kind, its flags, its capabilities, its bad debt marker,
    /// its debt cap and its pinned loan-to-value, a word each.
    pub(super) fn words(self) -> [U256; 10] {
        let (collateral, lent) = self.tokens;
        [
            U256::from_be_slice(Address::repeat_byte(0x1e).as_slice()),
            U256::from(self.pair),
            U256::from(collateral),
            U256::from(lent),
            U256::from(self.kind),
            U256::from(self.flags),
            U256::from(u32::MAX),
            U256::ZERO,
            U256::from(u128::MAX),
            U256::from(u64::MAX),
        ]
    }
}

/// Slot `index` of the front's store, counted from its namespace.
fn store_slot(index: u8) -> U256 {
    let namespace = b256!("ca023b73b2185d1ba92ba3c09f7870c56c9bdadd91407b68ebb408947da60b00");
    U256::from_be_bytes(namespace.0) + U256::from(index)
}

/// The slot of the front's slot map holding the listing last bound at word index `word_index` of
/// desk `desk`: the store's `slotListing`, slot 19, keyed by `(desk << 8) | word_index`.
pub(super) fn slot_map_slot(desk: u32, word_index: u8) -> B256 {
    let key = (U256::from(desk) << 8usize) | U256::from(word_index);
    keccak256((key, store_slot(19)).abi_encode())
}

/// A listing the fake front has reserved, and its door.
#[derive(Clone, Debug)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "a test fixture: each flag sets one independent field of the front's record"
)]
pub(super) struct FakeListing {
    pub id: u32,
    pub base: Address,
    pub quote: Address,
    /// The pool whose custody pays its fills, `doorView`'s `pool`: one of the listing's own by
    /// default.
    pub pool: Address,
    /// What the pool answers to `poolCodeVersion()`; `None` reverts the call.
    pub pool_code_version: Option<u32>,
    /// What the pool answers to `complianceConfig()`: its compliance hook, the mask of the
    /// actions the hook screens (bit 1 a swap's caller, bit 2 its recipient) and the hook's type
    /// (0 a list of depositors, 1 the full hook, which a swap asks). No hook by default.
    pub compliance: (Address, u8, u8),
    /// How many tokens the pool answers to `tokenCount()`: two by default.
    pub tokens: u64,
    /// How many hooks the pool answers to `safetyHooks()`.
    pub safety_hooks: usize,
    /// What the pool answers to `paused()` and to `isRiskPaused()`.
    pub stops: [bool; 2],
    /// The pool's lenders by their ids, which `venueCount()` counts and `venueInfo(uint8)`
    /// answers, reverting for an id past them: one of kind 0 to its hook pair by default.
    pub lenders: Vec<FakeLender>,
    /// The views the pool answers otherwise than the fields above say, each with its answer's
    /// bytes as they are, or `None` where the call reverts.
    pub pool_answers: Vec<(PoolView, Option<Vec<u8>>)>,
    /// The base's index among its pool's tokens, `doorView`'s `baseIndex`: 0 where the base is
    /// the pool's token 0, whichever of the pair's two addresses it is.
    pub base_index: u8,
    /// The quote's index among its pool's tokens, `doorView`'s `quoteIndex`: where `None`, 1 where
    /// the base is the pool's token 0, else 0.
    pub quote_index: Option<u8>,
    /// Whether it has been retired: its door still quotes here, where the front's refuses.
    pub retired: bool,
    /// The bits of its `doorView`'s `flags` past the first: why the front refuses its every fill,
    /// though its door still quotes here.
    pub dark: u8,
    /// Whether its door has been opened, so has code.
    pub opened: bool,
    /// What its door answers for `FRONT` and `LISTING`.
    pub door_front: Address,
    pub door_listing: u32,
    /// What its door answers for `BASE`, its answer's bytes as they are; `None` for its base.
    pub door_base: Option<Vec<u8>>,
    pub bid: FakeSide,
    pub ask: FakeSide,
    /// The standing word's maker time, ms, and its life, s.
    pub maker_ms: u64,
    pub life_s: u64,
    /// When each side of the fake door stops filling, Unix seconds.
    pub bid_depth_expires: u64,
    pub ask_depth_expires: u64,
    /// The listing's credit mode, `doorView`'s `creditMode`: 0 none.
    pub credit_mode: u8,
    /// The listing's taker tip cap as the front stores it, `doorView`'s `tipCap`: a 12-bit
    /// mantissa and a 4-bit exponent of 10, wei per gas; 0 off.
    pub tip_cap: u16,
    /// `doorView`'s `confMul`, a byte of the answer no reader's field is read from.
    pub conf_mul: u8,
    /// How its levels age with the word.
    pub aging: FakeAging,
    /// Whether it is a tied listing, whose levels age with its price's print rather than the word.
    pub tied: bool,
    /// Its fence kind (`FENCE_*`), unless it is tied, which a tied listing's scopes set to PRINT.
    pub fence: u64,
    /// The least fill, of the quote token (the bid's output, the ask's input), as the front stores
    /// it: an 18-bit mantissa and a 6-bit exponent of 10.
    pub min_fill: u32,
    /// The last moment, on the front's clock, of the price print the listing reads, past which
    /// the front refuses its fills as stale; `None` for a listing that reads no print.
    pub print_ends_ms: Option<u64>,
    /// A SESSION listing's closed phase: from this moment on the front's clock, its print stale
    /// for its closed-phase delay, the door fills again where it refused past `print_ends_ms`;
    /// `None` for no closed phase.
    pub closed_from_ms: Option<u64>,
    /// The session word's `closedAfter`, s, as the front stores it in record word 13: nonzero for
    /// a SESSION listing with a closed phase. The fake prices that phase from `closed_from_ms`.
    pub closed_after_s: u64,
    /// Its settings word's maximum age of a print, ms (`maxAgeMs`, 16 bits). The fake ends a print
    /// by `print_ends_ms`.
    pub max_age_ms: u64,
    /// The price sources it is bound to, record word 10 (`sourceIds`): the primary and the backup,
    /// 0 for none.
    pub sources: (u32, u32),
    /// The words of its record the node fails a read of: the session word (13), the sources'
    /// (10), the live source's copy (2).
    pub unread_words: Vec<u64>,
    /// The door refuses a bid's input from `.2` to `.3` where the front's clock reads from `.0` to
    /// before `.1`, ms, and fills it before and after: a refusal of some of the bid's sizes alone,
    /// for a while.
    pub bid_refused: Option<(u64, u64, U256, U256)>,
    /// When that print was fed, on the front's clock: the front refuses a print from its future,
    /// so the door refuses every fill where the clock reads before it; `None` for no such bound.
    pub print_fed_ms: Option<u64>,
    /// The ask's bucket, `(ms, rate)`: its room is the ask's whole depth where the front's clock
    /// reads `ms`, and `rate` input atoms a second more or less as it reads later or earlier;
    /// `None` for a bucket that never bounds the ask.
    pub ask_refill: Option<(u64, u64)>,
    /// The most the bid pays out, as a maker's bucket or the pool's room bounds it: the door
    /// refuses a bid whose output is above it; `None` for no such bound.
    pub bid_out_cap: Option<U256>,
    /// The most the ask pays out, as the pool's room bounds it: the door refuses an ask whose
    /// output is above it; `None` for no such bound.
    pub ask_out_cap: Option<U256>,
    /// Whether its pair is an asset-module pair, `doorView`'s pair word bit 15: its fills ask the
    /// module for its verdict.
    pub asset_module: bool,
    /// From this moment on the front's clock, ms, its asset module refuses every size; `None` for
    /// a module that never refuses.
    pub module_refuses_from_ms: Option<u64>,
    /// Whether the source it reads is guarded, the live source's `E_GUARD` (bit 247) in record
    /// word 2: a fill reading it asks its lane for the side's worst price over the prints it
    /// still holds.
    pub guarded: bool,
    /// What its source's lane answers for `HOLD_MS`; `None` where the call reverts.
    pub lane_hold_ms: Option<u64>,
    /// The print its source's lane holds, which prices a fill only where the source is guarded.
    pub held: Option<FakeHold>,
    /// The desk id bound to it, `doorView`'s `desk`: 0 for none.
    pub desk: u32,
    /// Its pair's word index in the desk contract, `doorView`'s `wordIndex`.
    pub word_index: u8,
    /// Its carry life, its settings word's bits 230-231: a word of its own may fill in the block
    /// after its landing too, where the word carries and its fence is not NONE.
    pub carry: bool,
    /// On a node of a chain whose builders land makers' updates, the block its maker's word last
    /// landed in on chain and whether that word carries; `None` for never. A state override of its
    /// quote word at its word index replaces it (see [`quote_word`]).
    pub landed: Option<(u64, bool)>,
    /// The front's plan (`quoteFrom` with `PLAN_ONLY`) answers the bid's custody sizes from `.0`
    /// to `.1` one unit over the door's quote, untagged: a plan that disagrees with the door.
    pub bid_plan_lies: Option<(U256, U256)>,
    /// From `.0` on the front's clock, ms, the bid's credit route fills every input above `.1`,
    /// in place of its own prefix.
    pub bid_prefix_from: Option<(u64, U256)>,
    /// Where set, a word carried into the block after its landing fills only while the front's
    /// clock reads at or before this, ms. The deployed front has no such rule (it counts a
    /// carry in blocks alone): a test sets it to see each block asked at each second it may
    /// land in.
    pub carried_until_ms: Option<u64>,
    /// What each quote its door answers costs the node, gas.
    pub quote_gas: u64,
    /// What the front's `doorView` of it costs the node, gas.
    pub view_gas: u64,
    /// Its maker's quote as its record holds it.
    pub quoted: FakeQuote,
    /// Optional mock `swapSteps` answers for `(bid, ask)`. `None` reverts (a pool without it).
    pub swap_steps: Option<(FakeSideSteps, FakeSideSteps)>,
    /// How the bid and the ask pay an input past their credit route's prefix, where set.
    pub paid: Option<[FakePaid; 2]>,
}

/// How a side pays its inputs by size: from the read on, and from a later moment on.
#[derive(Clone, Debug)]
pub(super) struct FakePaid {
    pub now: Vec<PaidRun>,
    pub later: Vec<PaidRun>,
    pub later_from_ms: u64,
}

/// How the inputs up to `up_to` that no smaller run holds are paid.
#[derive(Clone, Copy, Debug)]
pub(super) struct PaidRun {
    pub up_to: U256,
    /// Whether the door fills them.
    pub fills: bool,
    /// What the pool's `swapSteps` answers of them; `None` where it reverts.
    pub plan: Option<SwapStepPlan>,
}

impl FakePaid {
    /// The run holding `amount_in` as the front's clock reads `now_ms`; `None` past the last.
    pub(super) fn run(&self, amount_in: U256, now_ms: u64) -> Option<&PaidRun> {
        let runs = if now_ms >= self.later_from_ms { &self.later } else { &self.now };
        runs.iter()
            .find(|run| amount_in <= run.up_to)
    }
}

/// Listing `id`'s own pool in the fixtures.
pub(super) fn own_pool(id: u32) -> Address {
    let mut pool = [0xb0u8; 20];
    pool[16..].copy_from_slice(&id.to_be_bytes());
    Address::from(pool)
}

impl FakeListing {
    pub(super) fn weth_usdc(id: u32) -> Self {
        Self {
            id,
            base: WETH,
            quote: USDC,
            pool: own_pool(id),
            pool_code_version: Some(POOL_VERSION),
            compliance: (Address::ZERO, 0, 0),
            tokens: 2,
            safety_hooks: 0,
            stops: [false; 2],
            lenders: vec![FakeLender::of(0)],
            pool_answers: Vec::new(),
            base_index: 0,
            quote_index: None,
            retired: false,
            dark: 0,
            opened: true,
            door_front: FRONT,
            door_listing: id,
            door_base: None,
            bid: FakeSide::weth_bid(),
            ask: FakeSide::weth_ask(),
            maker_ms: NODE_TIMESTAMP * 1000,
            life_s: 30,
            bid_depth_expires: NODE_TIMESTAMP + 86_400,
            ask_depth_expires: NODE_TIMESTAMP + 86_400,
            credit_mode: 0,
            // 1 x 10^8 wei, 0.1 gwei.
            tip_cap: 1 | (8 << 12),
            conf_mul: 0,
            aging: FakeAging::default(),
            tied: false,
            fence: FENCE_WORD,
            // 3 x 10^6, 3 USDC.
            min_fill: 3 | (6 << 18),
            print_ends_ms: None,
            closed_from_ms: None,
            closed_after_s: 0,
            max_age_ms: 0,
            sources: (APPROVED_SOURCE, 0),
            unread_words: Vec::new(),
            bid_refused: None,
            print_fed_ms: None,
            ask_refill: None,
            bid_out_cap: None,
            ask_out_cap: None,
            asset_module: false,
            module_refuses_from_ms: None,
            guarded: false,
            lane_hold_ms: Some(400),
            held: None,
            desk: id,
            word_index: 0,
            carry: false,
            landed: None,
            bid_plan_lies: None,
            bid_prefix_from: None,
            carried_until_ms: None,
            quote_gas: 110_000,
            view_gas: 60_000,
            quoted: FakeQuote::default(),
            swap_steps: None,
            paid: None,
        }
    }

    /// A WETH/USDC listing whose door pays the front's walk of its maker's quote, less
    /// `door_under` base units at every size. The quote is the ladder suite's, at 2,500 USDC a
    /// WETH (`walk.rs`): the bid of its step bases, nothing of it paid yet, and the ask of its
    /// split, paid to its first tier's end.
    pub(super) fn walked(id: u32, door_under: u64) -> Self {
        let quoted = FakeQuote {
            pair_word: (U256::from(12u8) << 96usize) |
                (U256::from(12u8) << 112usize) |
                (U256::from(4u8) << 120usize),
            word: (U256::from((2_500_000_000_000_000u64 >> 26) << 26) << 8usize) |
                (U256::from(100u8) << 136usize) |
                (U256::from(100u8) << 152usize),
            high: U256::from(0x16_e800_0d40u64 | 0x8600_01a8_0000),
            step_ppm: 10,
            boards: [U256::ZERO, U256::from(81_920u64) << 52usize],
        };
        let walked = |bid: bool, side: FakeSide| {
            let walk = quoted.walk(bid);
            let max_in = *walk.level_ends().last().unwrap();
            FakeSide { max_in, walk: Some((walk, door_under)), ..side }
        };
        Self {
            bid: walked(true, FakeSide::weth_bid()),
            ask: walked(false, FakeSide::weth_ask()),
            quoted,
            ..Self::weth_usdc(id)
        }
    }

    /// A WETH/USDC credit listing on Ethereum, of credit mode 2: its bid fills up to 0.1 WETH
    /// inside its pool's custody at 2,990, and a larger input whole through the credit route at
    /// 2,700 (see [`FakeSide::credit_weth_bid`]).
    pub(super) fn ethereum_credit(id: u32) -> Self {
        Self { credit_mode: 2, bid: FakeSide::credit_weth_bid(), ..Self::ethereum(id) }
    }

    /// A WETH/USDC listing on Ethereum, its maker's word made two seconds before the next block
    /// and landed on chain five blocks before the latest, so a fill finds no word for the next
    /// block without its state map. No tip cap.
    pub(super) fn ethereum(id: u32) -> Self {
        Self {
            maker_ms: (ETHEREUM_NEXT_TIME - 2) * 1000,
            bid_depth_expires: ETHEREUM_NEXT_TIME + 86_400,
            ask_depth_expires: ETHEREUM_NEXT_TIME + 86_400,
            tip_cap: 0,
            landed: Some((ETHEREUM_BLOCK - 5, false)),
            ..Self::weth_usdc(id)
        }
    }

    /// The least fill, of the quote token.
    pub(super) fn min_fill_amount(&self) -> U256 {
        U256::from(self.min_fill & 0x3ffff) * U256::from(10u8).pow(U256::from(self.min_fill >> 18))
    }

    /// The listing's `doorView`: its tokens, a pool, its standing word's maker time and life, and
    /// its quote. Where that states no step base the reader walks no side of it: the fake door
    /// prices its own way, and the book quotes its samples and their chords.
    fn door_view(&self) -> DoorView {
        let (token0, token1) = self.tokens();
        let word = (U256::from(self.maker_ms) << 72) | (U256::from(self.life_s) << 120);
        // The pair word's bit 8 is set where the base is the pair's lower address, its token 0,
        // and its bit 15 on an asset-module pair.
        let pair_word = if self.base == token0 { U256::from(1u16 << 8) } else { U256::ZERO } |
            if self.asset_module { U256::from(1u16 << 15) } else { U256::ZERO };
        DoorView {
            pairWord: pair_word | self.quoted.pair_word,
            token0,
            token1,
            pool: self.pool,
            flags: u8::from(!self.retired) | self.dark,
            baseIndex: self.base_index,
            quoteIndex: self
                .quote_index
                .unwrap_or(if self.base_index == 0 { 1 } else { 0 }),
            word: word | self.quoted.word,
            depth: [self.quoted.high, U256::ZERO, U256::ZERO, U256::ZERO],
            // Every listing the front holds names one.
            stepPpm: if self.quoted.step_ppm == 0 { 10 } else { self.quoted.step_ppm },
            creditMode: self.credit_mode,
            tipCap: self.tip_cap,
            confMul: self.conf_mul,
            desk: self.desk,
            wordIndex: self.word_index,
            ..DoorView::default()
        }
    }

    fn tokens(&self) -> (Address, Address) {
        if self.base < self.quote {
            (self.base, self.quote)
        } else {
            (self.quote, self.base)
        }
    }

    /// The listing's settings word as the front stores it: its scopes (its fence kind, and whether
    /// it is tied), its least fill and its maximum age are read. The fields on both sides of the
    /// maximum age are all ones.
    fn settings(&self) -> U256 {
        let scopes = if self.tied { 8 } else { self.fence | (u64::from(self.carry) << 2) };
        let rates = (U256::from(1u8) << 96usize) - U256::from(1u8);
        (U256::from(scopes) << 228) |
            (U256::from(self.min_fill) << 160) |
            (rates << 64usize) |
            (U256::from(self.max_age_ms) << 48) |
            (U256::from(u16::MAX) << 32usize)
    }

    /// The listing's session word as the front stores it: its `closedAfter`, and ones in every
    /// field above it, which are not read.
    fn session(&self) -> U256 {
        U256::from(self.closed_after_s) | (U256::from(u128::MAX >> 16) << 16usize)
    }

    /// The door's quote for `amount_in` of `token_in` at the front's clock `now_ms`: the side's
    /// output less the discount its age takes, or `None` where the door refuses it, the word, the
    /// depth or the print having run out included.
    pub(super) fn quote_at(
        &self,
        token_in: Address,
        token_out: Address,
        amount_in: U256,
        now_ms: u64,
    ) -> Option<U256> {
        self.walked_at(token_in, token_out, amount_in, now_ms)
            .and_then(|(out, refused)| (!refused).then_some(out))
    }

    /// The front's own walk of that, and whether the pool refuses to pay it.
    fn walked_at(
        &self,
        token_in: Address,
        token_out: Address,
        amount_in: U256,
        now_ms: u64,
    ) -> Option<(U256, bool)> {
        let bid = (token_in, token_out) == (self.base, self.quote);
        let side = &self.side_at(token_in, token_out, now_ms)?;
        let expires = if bid { self.bid_depth_expires } else { self.ask_depth_expires };
        if now_ms > self.maker_ms + (self.life_s * 1000).min(MAX_TTL_MS) ||
            now_ms / 1000 >= expires ||
            self.print_lapsed(now_ms) ||
            self.print_fed_ms
                .is_some_and(|fed| fed > now_ms) ||
            (self.asset_module &&
                self.module_refuses_from_ms
                    .is_some_and(|from| now_ms >= from))
        {
            return None;
        }
        let mut refused = side.refuses(amount_in) ||
            (bid && self
                .bid_refused
                .is_some_and(|(from, to, least, most)| {
                    (from..to).contains(&now_ms) && (least..=most).contains(&amount_in)
                }));
        if let (Some(paid), Some((own, _))) = (&self.paid, side.credit_route) {
            let run = paid[usize::from(!bid)].run(amount_in, now_ms);
            refused |= amount_in > own && !run.is_some_and(|run| run.fills);
        }
        if let (false, Some((at_ms, rate))) = (bid, self.ask_refill) {
            let refilled = U256::from(rate * now_ms.abs_diff(at_ms) / 1000);
            let room = if now_ms >= at_ms {
                side.max_in + refilled
            } else {
                side.max_in.saturating_sub(refilled)
            };
            refused |= amount_in > room;
        }
        let held = self
            .held
            .filter(|held| self.guarded && now_ms < held.from_ms + held.for_ms)
            .map_or(0, |held| if bid { held.bid_ppm } else { held.ask_ppm });
        let discount = self
            .aging
            .discount(bid, self.maker_ms, now_ms) +
            held;
        let out = side.walked(amount_in, discount)?;
        let cap = if bid { self.bid_out_cap } else { self.ask_out_cap };
        refused |= cap.is_some_and(|cap| out > cap);
        let quoted = if bid { out } else { amount_in };
        (!out.is_zero() && quoted >= self.min_fill_amount()).then_some((out, refused))
    }

    /// What the front's tip-taking `quoteFrom` with `PLAN_ONLY` answers at `now_ms`: past the
    /// side's custody prefix the front's walk of `amount_in` tagged with bit 255, whatever the
    /// pool would pay; inside custody the door's own quote, and zero where the door refuses it. One
    /// more where the plan is set to disagree.
    pub(super) fn plan_at(
        &self,
        token_in: Address,
        token_out: Address,
        amount_in: U256,
        now_ms: u64,
    ) -> U256 {
        let Some((out, refused)) = self.walked_at(token_in, token_out, amount_in, now_ms) else {
            return U256::ZERO;
        };
        let bid = (token_in, token_out) == (self.base, self.quote);
        let side = self
            .side_at(token_in, token_out, now_ms)
            .unwrap();
        let lies = bid &&
            self.bid_plan_lies
                .is_some_and(|(least, most)| (least..=most).contains(&amount_in));
        let out = out + U256::from(u8::from(lies));
        match side.credit_route {
            Some((prefix, _)) if amount_in > prefix => out | (U256::from(1u8) << 255usize),
            _ if refused => U256::ZERO,
            _ => out,
        }
    }

    /// The word naming a side of the listing to its pool, the bid where `bid`: the side in bit 0,
    /// and the places of its base and its quote among the pool's tokens from bits 8 and 12.
    pub(super) fn side_pair(&self, bid: bool) -> U256 {
        let view = self.door_view();
        U256::from(u8::from(bid)) |
            (U256::from(view.baseIndex) << 8usize) |
            (U256::from(view.quoteIndex) << 12usize)
    }

    /// What its pool pays of its own tokens at `now_ms` on the side `side_pair` names, and no
    /// limit on what it takes; `None` for a word naming neither of the listing's sides.
    fn lane_state(&self, side_pair: U256, now_ms: u64) -> Option<(U256, U256)> {
        let bid = side_pair == self.side_pair(true);
        let (token_in, token_out) =
            if bid { (self.base, self.quote) } else { (self.quote, self.base) };
        (bid || side_pair == self.side_pair(false))
            .then(|| self.side_at(token_in, token_out, now_ms))
            .flatten()
            .map(|side| (side.own_out(), U256::ZERO))
    }

    /// What its pool holds at `now_ms` of the pool's token `token`, as much as it pays of its own
    /// tokens on the side that pays it ([`Self::lane_state`]), and no floor under it; `None` for a
    /// token that is neither of the listing's.
    pub(super) fn custody(&self, token: u8, now_ms: u64) -> Option<(U256, U256)> {
        let view = self.door_view();
        let bid = token == view.quoteIndex;
        if !bid && token != view.baseIndex {
            return None;
        }
        let (held, _) = self.lane_state(self.side_pair(bid), now_ms)?;
        Some((held, U256::ZERO))
    }

    /// The side `token_in -> token_out` fills at `now_ms`, its credit route's prefix moved where
    /// [`Self::bid_prefix_from`] says; `None` for another pair.
    fn side_at(&self, token_in: Address, token_out: Address, now_ms: u64) -> Option<FakeSide> {
        let mut side = self.side(token_in, token_out)?.clone();
        let bid = (token_in, token_out) == (self.base, self.quote);
        if let (true, Some((from_ms, prefix)), Some(route)) =
            (bid, self.bid_prefix_from, side.credit_route.as_mut())
        {
            if now_ms >= from_ms {
                route.0 = prefix;
            }
        }
        Some(side)
    }

    /// Whether the front refuses the listing's print as stale at `now_ms`: past the print's end,
    /// and before a SESSION listing's closed phase.
    fn print_lapsed(&self, now_ms: u64) -> bool {
        let closed = self.fence == FENCE_SESSION &&
            !self.tied &&
            self.closed_from_ms
                .is_some_and(|closed| now_ms >= closed);
        self.print_ends_ms
            .is_some_and(|ends| now_ms > ends) &&
            !closed
    }

    /// The side `token_in -> token_out` fills, or `None` for another pair.
    fn side(&self, token_in: Address, token_out: Address) -> Option<&FakeSide> {
        if (token_in, token_out) == (self.base, self.quote) {
            Some(&self.bid)
        } else if (token_in, token_out) == (self.quote, self.base) {
            Some(&self.ask)
        } else {
            None
        }
    }
}

/// Where the factory puts listing `id`'s door: the CREATE2 address of the door code under the
/// factory, salted with the listing id.
pub(super) fn door_of(id: u32) -> Address {
    FACTORY.create2(B256::from(U256::from(id)), DOOR_CODEHASH)
}

/// Slots, each with its account, by listing.
type SlotsByListing = BTreeMap<u32, BTreeSet<(Address, U256, B256)>>;

/// A JSON-RPC node serving a front, its factory and its doors. Every call the reader makes is
/// allowed to fail, so a revert is a failed answer, and a call to an address with no code
/// succeeds with no data, as on chain.
#[derive(Clone)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "a test fixture: each flag sets one independent behaviour of the node"
)]
pub(super) struct FakeNode {
    pub listings: Vec<FakeListing>,
    pub block: u64,
    pub timestamp: u64,
    pub chain_id: u64,
    /// The implementation the front proxy's EIP-1967 slot holds at the latest block.
    pub implementation: Address,
    /// The implementation the slot holds at the block the listings were read at, which a
    /// load-balanced node may answer from another backend than the latest block's.
    pub pinned_implementation: Address,
    /// Whether the factory has code.
    pub factory_deployed: bool,
    /// Where the front, its factory and what the factory answers for `FRONT` are.
    pub front: Address,
    pub factory: Address,
    pub factory_front: Address,
    /// What the front answers for `CELL_CODEHASH`, and for `LANE_KIND`.
    pub front_cell_codehash: B256,
    pub lane_kind: u64,
    /// What the factory answers for `DOOR_CODEHASH`.
    pub factory_door_codehash: B256,
    /// Whether the factory's `doorOf` names an address other than the door's CREATE2 one.
    pub factory_door_of_lies: bool,
    /// Whether the front's `doorView` reverts, as after an upgrade that removed it.
    pub door_view_reverts: bool,
    /// What the node does with an `eth_call`'s block override.
    pub overrides: Overrides,
    /// The block numbers whose override the node refuses, whatever `overrides` says.
    pub refused_blocks: Vec<u64>,
    /// Whether the node answers each `aggregate3` without its last call's result.
    pub short_answers: bool,
    /// The front's clock, and what BaseTime answers.
    pub clock: FakeClock,
    /// How many `eth_call`s the node has answered.
    pub eth_calls: Arc<AtomicUsize>,
    /// How many calls those have held.
    pub calls: Arc<AtomicUsize>,
    /// How many storage words the node has answered.
    pub storage_reads: Arc<AtomicUsize>,
    /// How many times the node was asked its latest block's header.
    pub latest_headers: Arc<AtomicUsize>,
    /// How many times a call asked the lane for its `HOLD_MS`.
    pub hold_ms_reads: Arc<AtomicUsize>,
    /// Whether the node is one of a chain whose builders land makers' updates: see
    /// [`Self::ethereum`].
    pub lands_in_block: bool,
    /// On such a node, every account a call's state override has named.
    pub overridden: Arc<Mutex<BTreeSet<Address>>>,
    /// On such a node, the slots each listing's door was asked under, and the word in each.
    pub doors_under: Arc<Mutex<SlotsByListing>>,
    /// On such a node, each desk's desk word at the latest block, as `(epoch, stopped)`: a desk
    /// not listed is at epoch 0 and running. A stop and a revive raise the epoch.
    pub desk_heads: BTreeMap<u32, (u32, bool)>,
    /// Bits set in every desk word at the latest block beside its pusher, its epoch and its stop:
    /// bits no cover reads.
    pub desk_word_spare: U256,
    /// The hash the node names its latest block by; `None` for a node that names no block.
    pub head_hash: Option<B256>,
    /// How the node answers a request for its latest block's header alone.
    pub latest_header: LatestHeader,
    /// The latest block's milliseconds its header names (`milliTimestamp`, BNB Chain's), where
    /// it names them.
    pub head_ms: Option<u64>,
    /// How many milliseconds before the latest block's its parent's header names, where it names
    /// any: BNB Chain's 450 by default.
    pub head_spacing_ms: Option<u64>,
    /// The hash the latest block's parent's header answers: the one the latest block's header
    /// names as its parent, [`PARENT_HASH`], by default.
    pub parent_hash: B256,
    /// Whether the node answers the latest block's parent's header with an error, as a rate limit
    /// on one request of a batch does.
    pub parent_refused: bool,
    /// What BNB Chain's millisecond precompile at `0x70` answers.
    pub precompile: FakePrecompile,
    /// What the node does with a request naming its block by that hash.
    pub hash_pins: HashPins,
    /// The front's implementation as a request naming its block by that hash reads it, where
    /// that is another than the block named by its number holds.
    pub implementation_by_hash: Option<Address>,
    /// How many quotes the node has answered at a door, its most-fillable reads among them, or
    /// at the front for a door's plan.
    pub door_quotes: Arc<AtomicUsize>,
    /// How many of those it was asked at a block named by its number, not its hash.
    pub door_quotes_by_number: Arc<AtomicUsize>,
    /// How many views of a pool the node has answered: its code version, its compliance hook
    /// and its lenders.
    pub pool_views: Arc<AtomicUsize>,
    /// How many `swapSteps` calls the node has answered on pools.
    pub swap_steps_calls: Arc<AtomicUsize>,
    /// How many `swapSteps` calls with `amountIn > 0` the node has answered on pools.
    pub swap_steps_sized_calls: Arc<AtomicUsize>,
    /// The most requests the node takes in one JSON-RPC batch; `None` for no limit.
    pub batch_limit: Option<usize>,
    /// Whether this node's chain deploys `BaseTime` (true on Base; false on Ethereum, BNB,
    /// Arbitrum and Robinhood, where reading `BaseTime` panics).
    pub base_time_deployed: bool,
    /// The parent chain's block, where the EVM answers that as `block.number`: on Arbitrum's
    /// chains, whose node names blocks by the chain's own height, which ArbSys answers. A block
    /// override moves ArbSys's answer and leaves `block.number` where it was.
    pub parent_block: Option<u64>,
    /// The last desk id the front has given; where `None`, the highest a listing is bound to.
    pub last_desk: Option<u32>,
    /// Words of the front's slot map that still name a listing since bound elsewhere, each `(desk,
    /// word index, listing)`: the front never clears one.
    pub left_slots: Vec<(u32, u8, u32)>,
    /// The desks whose words of the slot map the front refuses to read.
    pub refused_slots: Vec<u32>,
    /// Every desk whose words of the slot map the front was asked, in order.
    pub slots_asked: Arc<Mutex<Vec<u32>>>,
    /// The most gas an `eth_call` may name: the node refuses one that names more.
    pub gas_cap: u64,
    /// The front's settings word, whose bit 160 stops every fill.
    pub front_settings: U256,
    /// Whether the pools' router is stopped, which moves no quote.
    pub router_stopped: bool,
    /// Every listing id whose `doorView` the front was asked, in order.
    pub views_asked: Arc<Mutex<Vec<u32>>>,
    /// The listings whose doors the node hangs on: it answers a request that asks one of them
    /// after a minute.
    pub hung_doors: Vec<u32>,
    /// The listings whose doors' requests the node refuses at once, as a rate limit does.
    pub refused_doors: Vec<u32>,
    /// How long the node takes over each call its `eth_call`s hold, those of one request one after
    /// the other.
    pub call_time: Duration,
    /// Where set, the node runs the requests one after the other too, and is busy until then. Else
    /// it runs them side by side.
    pub busy_until: Option<Arc<Mutex<Instant>>>,
    /// Of each request that asks a door for a quote, in order, how many calls each of its
    /// `eth_call`s held.
    pub quote_requests: Arc<Mutex<Vec<Vec<usize>>>>,
    /// The one request that the node answers in another way.
    pub once: Arc<Mutex<Option<Once>>>,
}

/// One request that a node answers late or not at all.
#[derive(Clone, Debug)]
pub(super) struct Once {
    /// What it holds, all of these, in hex.
    pub holds: Vec<String>,
    /// How many such requests go before it.
    pub skip: usize,
    /// How long the node takes over it, or `None` where it refuses it, as a rate limit does.
    pub takes: Option<Duration>,
}

/// The calls of an `eth_call` of Multicall3's `aggregate3`.
fn calls_in(request: &serde_json::Value) -> Vec<Call3> {
    let input = request["params"][0]["input"]
        .as_str()
        .or_else(|| request["params"][0]["data"].as_str())
        .unwrap();
    aggregate3Call::abi_decode(&alloy::primitives::hex::decode(input).unwrap())
        .unwrap()
        .calls
}

/// The calls of each `eth_call` of `request`.
fn calls_of(request: &MockRequest) -> Vec<Vec<Call3>> {
    let request: serde_json::Value = serde_json::from_str(&request.body).unwrap();
    request
        .as_array()
        .into_iter()
        .flatten()
        .filter(|request| request["method"] == "eth_call")
        .map(calls_in)
        .collect()
}

/// The fake front's clock, as `PropAMMClock.read` reads it, and the chain's blocks: in its mode 2
/// the milliseconds counted 200 ms a block from an anchor, where they fall in the block's second,
/// else BaseTime's reading, where that does, else the start of the block's second.
///
/// BaseTime answers the block's second and the sub-second it stores, which the chain writes each
/// block: a block override moves the second but not what is stored, which a state override of
/// its slot 0 sets.
#[derive(Clone, Copy, Debug)]
pub(super) struct FakeClock {
    pub mode: u64,
    pub block0: u64,
    pub ms0: u64,
    /// The sub-second BaseTime stores at the node's block, ms; `None` where it has no code.
    pub base_time_sub_ms: Option<u64>,
    /// Whether the chain makes a block every 200 ms (else every second).
    pub fast_blocks: bool,
    /// Whether the chain writes each block's own sub-second to BaseTime, as Base does; else it
    /// stays as at the node's block, as on a local fork.
    pub base_time_per_block: bool,
}

impl FakeClock {
    /// A count that never lands in the block's second, and no BaseTime: the clock reads the start
    /// of each second, a block a second.
    pub(super) fn seal() -> Self {
        Self {
            mode: 2,
            block0: 0,
            ms0: 0,
            base_time_sub_ms: None,
            fast_blocks: false,
            base_time_per_block: false,
        }
    }

    /// Ethereum: the front reads the block's second (mode 0), a block every 12 s.
    pub(super) fn ethereum() -> Self {
        Self {
            mode: 0,
            block0: 0,
            ms0: 0,
            base_time_sub_ms: None,
            fast_blocks: false,
            base_time_per_block: false,
        }
    }

    /// Base: 200 ms a block counted from the node's block, `into_second_ms` into its second, which
    /// BaseTime reads as well.
    pub(super) fn counted(into_second_ms: u64) -> Self {
        Self {
            mode: 2,
            block0: NODE_BLOCK,
            ms0: NODE_TIMESTAMP * 1000 + into_second_ms,
            base_time_sub_ms: Some(into_second_ms),
            fast_blocks: true,
            base_time_per_block: true,
        }
    }

    /// A chain a block a second, as a local fork of Base runs: the count leaves the block's second,
    /// and the clock reads BaseTime, `sub_ms` into each second.
    pub(super) fn base_time(sub_ms: u64) -> Self {
        Self {
            mode: 2,
            block0: 0,
            ms0: 0,
            base_time_sub_ms: Some(sub_ms),
            fast_blocks: false,
            base_time_per_block: false,
        }
    }

    /// Base where the front does not count its blocks, in `mode` 1, or in mode 2 with a count that
    /// never lands in the block's second: a block every 200 ms, the node's `sub_ms` into its
    /// second, the clock reading BaseTime, which each block writes with its own sub-second.
    pub(super) fn base_time_blocks(mode: u64, sub_ms: u64) -> Self {
        Self {
            mode,
            block0: 0,
            ms0: 0,
            base_time_sub_ms: Some(sub_ms),
            fast_blocks: true,
            base_time_per_block: true,
        }
    }

    /// Base in mode 2 with the count off its anchor: a block every 200 ms, the node's `sub_ms`
    /// into its second, the count `behind_ms` behind each block's own milliseconds. The front
    /// reads the count in the blocks where it lands in the block's second, and BaseTime in the
    /// others.
    pub(super) fn behind_its_anchor(behind_ms: u64, sub_ms: u64) -> Self {
        Self {
            mode: 2,
            block0: NODE_BLOCK,
            ms0: NODE_TIMESTAMP * 1000 + sub_ms - behind_ms,
            base_time_sub_ms: Some(sub_ms),
            fast_blocks: true,
            base_time_per_block: true,
        }
    }

    /// The same with the count `ahead_ms` ahead of each block's own milliseconds, as where Base
    /// made blocks faster than 200 ms for a while after the anchor.
    pub(super) fn ahead_of_its_anchor(ahead_ms: u64, sub_ms: u64) -> Self {
        Self {
            mode: 2,
            block0: NODE_BLOCK,
            ms0: NODE_TIMESTAMP * 1000 + sub_ms + ahead_ms,
            base_time_sub_ms: Some(sub_ms),
            fast_blocks: true,
            base_time_per_block: true,
        }
    }

    /// The front's clock at block `number` of time `time`, ms, BaseTime storing the node's
    /// block's sub-second.
    pub(super) fn ms(&self, number: u64, time: u64) -> u64 {
        self.ms_with(number, time, self.base_time_sub_ms)
    }

    /// The front's clock at block `number` of time `time`, ms, BaseTime storing `base_time_sub`.
    fn ms_with(&self, number: u64, time: u64, base_time_sub: Option<u64>) -> u64 {
        if self.mode == 0 {
            return time * 1000;
        }
        if self.mode == 2 && number >= self.block0 {
            let ms = self.ms0 + (number - self.block0) * 200;
            if ms / 1000 == time {
                return ms;
            }
        }
        if let Some(ms) = base_time_sub
            .map(|sub| time * 1000 + sub)
            .filter(|ms| ms / 1000 == time)
        {
            return ms;
        }
        time * 1000
    }

    /// The front's clock at each block the chain makes from `block` at `timestamp` on, while it
    /// reads before `end_ms`.
    pub(super) fn blocks(&self, block: u64, timestamp: u64, end_ms: u64) -> Vec<u64> {
        let mut blocks = Vec::new();
        for k in 0.. {
            let mut base_time_sub = self.base_time_sub_ms;
            let (number, time) = if self.fast_blocks && self.base_time_per_block {
                // Each block 200 ms after the last, as BaseTime reads at the node's block.
                let ms = timestamp * 1000 + base_time_sub.unwrap_or_default() + k * 200;
                base_time_sub = base_time_sub.map(|_| ms % 1000);
                (block + k, ms / 1000)
            } else if self.fast_blocks {
                let ms = self.ms(block, timestamp) + k * 200;
                (block + k, ms / 1000)
            } else {
                (block + k, timestamp + k)
            };
            let ms = self.ms_with(number, time, base_time_sub);
            if ms >= end_ms {
                break;
            }
            blocks.push(ms);
        }
        blocks
    }
}

/// How a node answers a request for its latest block's header alone.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum LatestHeader {
    /// With the header, or with no block where it names none ([`FakeNode::head_hash`]).
    Named,
    /// With a header whose hash is null.
    NoHash,
    /// With a web page and HTTP 200, as a gateway in front of a node may: no JSON-RPC answer.
    Page,
}

/// What a node does with a request naming its block by hash (EIP-1898).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum HashPins {
    /// Answers it at the block of that hash, its latest.
    Taken,
    /// Answers it with an invalid-params error, as a node that reads a block by number or tag
    /// alone.
    Refused,
    /// Answers it that it knows no block of that hash, as a backend a block behind the one that
    /// named the head.
    Unknown,
}

/// What BNB Chain's millisecond precompile at `0x70` answers a call.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum FakePrecompile {
    /// Nothing, as a node that does not run the precompile answers.
    Silent,
    /// The milliseconds of the call's block, as a BNB Chain node answers (read from a public
    /// node on 8 Dec 2026): at the node's block those its header names ([`FakeNode::head_ms`]),
    /// and under a block override the override's second plus its `prevRandao`, which the node
    /// takes as the millisecond remainder and refuses at 1000 or more (error -32602); zero where
    /// the override holds none.
    BlockMs,
    /// As [`Self::BlockMs`], but under a block override the override's second alone, as a node
    /// that ignores `prevRandao`.
    NoRandao,
    /// These milliseconds in every call, whatever its block.
    Fixed(u64),
}

/// What a node does with an `eth_call`'s block override.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Overrides {
    /// Runs the call at the overriding block's number and time.
    Honoured,
    /// Answers the call with an error.
    Refused,
    /// Runs the call at the block it names, as if there were no override.
    Ignored,
    /// Runs the call at the overriding time, but at the block number it names.
    TimeOnly,
    /// Honours an override of an odd block number and refuses one of an even number, as a node
    /// that answers some overrides of a batch and not others.
    OddBlocksOnly,
}

impl FakeNode {
    pub(super) fn new(listings: Vec<FakeListing>) -> Self {
        Self {
            listings,
            block: NODE_BLOCK,
            timestamp: NODE_TIMESTAMP,
            chain_id: Chain::Base.id(),
            implementation: IMPLEMENTATION,
            pinned_implementation: IMPLEMENTATION,
            factory_deployed: true,
            front: FRONT,
            factory: FACTORY,
            factory_front: FRONT,
            front_cell_codehash: CELL_CODEHASH,
            lane_kind: 1,
            factory_door_codehash: DOOR_CODEHASH,
            factory_door_of_lies: false,
            door_view_reverts: false,
            overrides: Overrides::Honoured,
            refused_blocks: Vec::new(),
            short_answers: false,
            clock: FakeClock::seal(),
            eth_calls: Arc::new(AtomicUsize::new(0)),
            calls: Arc::default(),
            storage_reads: Arc::default(),
            latest_headers: Arc::default(),
            hold_ms_reads: Arc::new(AtomicUsize::new(0)),
            lands_in_block: false,
            overridden: Arc::default(),
            doors_under: Arc::default(),
            desk_heads: BTreeMap::new(),
            desk_word_spare: U256::ZERO,
            head_hash: Some(HEAD_HASH),
            latest_header: LatestHeader::Named,
            head_ms: None,
            head_spacing_ms: Some(450),
            parent_hash: PARENT_HASH,
            parent_refused: false,
            precompile: FakePrecompile::Silent,
            hash_pins: HashPins::Taken,
            implementation_by_hash: None,
            door_quotes: Arc::default(),
            door_quotes_by_number: Arc::default(),
            pool_views: Arc::default(),
            swap_steps_calls: Arc::default(),
            swap_steps_sized_calls: Arc::default(),
            batch_limit: None,
            base_time_deployed: true,
            parent_block: None,
            last_desk: None,
            left_slots: Vec::new(),
            refused_slots: Vec::new(),
            slots_asked: Arc::default(),
            gas_cap: u64::MAX,
            front_settings: U256::ZERO,
            router_stopped: false,
            views_asked: Arc::default(),
            hung_doors: Vec::new(),
            refused_doors: Vec::new(),
            call_time: Duration::ZERO,
            busy_until: None,
            quote_requests: Arc::default(),
            once: Arc::default(),
        }
    }

    /// A node of Ethereum, whose builders land makers' updates in the block that fills them: its
    /// latest block is [`ETHEREUM_BLOCK`], a slot before [`ETHEREUM_NEXT_TIME`], and a door fills
    /// only where its maker's word landed in the call's block, or in the one before where the
    /// listing and the word carry (see [`FakeListing::landed`]). BaseTime has no code there, and
    /// reading it panics.
    pub(super) fn ethereum(listings: Vec<FakeListing>) -> Self {
        Self {
            block: ETHEREUM_BLOCK,
            timestamp: ETHEREUM_NEXT_TIME - SLOT_SECS,
            chain_id: Chain::Ethereum.id(),
            lane_kind: 0,
            clock: FakeClock::ethereum(),
            lands_in_block: true,
            base_time_deployed: false,
            ..Self::new(listings)
        }
    }

    /// A node of BNB Chain: as [`Self::ethereum`], its latest block [`ETHEREUM_BLOCK`] made at
    /// [`ETHEREUM_NEXT_TIME`] and [`BNB_HEAD_SUB_MS`] (named in its header), a block every
    /// 450 ms, and the front in clock mode 3 with the millisecond precompile answering each
    /// block's milliseconds ([`FakePrecompile::BlockMs`]).
    pub(super) fn bnb(listings: Vec<FakeListing>) -> Self {
        Self {
            timestamp: ETHEREUM_NEXT_TIME,
            chain_id: Chain::Bsc.id(),
            lane_kind: 2,
            clock: FakeClock { mode: 3, ..FakeClock::ethereum() },
            head_ms: Some(ETHEREUM_NEXT_TIME * 1000 + BNB_HEAD_SUB_MS),
            precompile: FakePrecompile::BlockMs,
            ..Self::ethereum(listings)
        }
    }

    /// A node of BNB Chain as [`Self::bnb`], with the front in clock mode 0, which reads each
    /// block's second whatever the precompile answers.
    pub(super) fn bnb_second(listings: Vec<FakeListing>) -> Self {
        Self { clock: FakeClock::ethereum(), ..Self::bnb(listings) }
    }

    /// A node of Arbitrum, whose makers store their updates: `clockMode` 0 (whole-second
    /// timestamp). BaseTime has no code there, and reading it panics. `block.number` is the parent
    /// chain's.
    pub(super) fn arbitrum(listings: Vec<FakeListing>) -> Self {
        Self {
            chain_id: Chain::Arbitrum.id(),
            clock: FakeClock::ethereum(),
            base_time_deployed: false,
            parent_block: Some(PARENT_BLOCK),
            ..Self::new(listings)
        }
    }

    /// A node of Robinhood: as [`Self::arbitrum`].
    pub(super) fn robinhood(listings: Vec<FakeListing>) -> Self {
        Self { chain_id: Chain::Robinhood.id(), ..Self::arbitrum(listings) }
    }

    /// This node with its front and its factory at other addresses, the front running
    /// `implementation` and its desk contracts' code hash `desk_codehash`.
    pub(super) fn deployed_at(
        mut self,
        front: Address,
        factory: Address,
        implementation: Address,
        desk_codehash: B256,
    ) -> Self {
        for listing in &mut self.listings {
            listing.door_front = front;
        }
        Self {
            front,
            factory,
            factory_front: front,
            implementation,
            pinned_implementation: implementation,
            front_cell_codehash: desk_codehash,
            ..self
        }
    }

    /// The desk contract of desk id `desk`, as this node's front's `deskCellOf` answers it.
    pub(super) fn desk_cell(&self, desk: u32) -> Address {
        cell_of(self.front, desk, self.front_cell_codehash)
    }

    /// The front's clock at each block the chain makes in a book's life: from the later of
    /// `wall_ms` and the read's block, `life_ms` long.
    pub(super) fn life(&self, wall_ms: u64, life_ms: u64) -> Vec<u64> {
        let from = wall_ms.max(
            self.clock
                .ms(self.block, self.timestamp),
        );
        self.clock
            .blocks(self.block, self.timestamp, from + life_ms)
    }

    pub(super) async fn spawn(self) -> MockHttpServer {
        spawn_http_server(move |request| Some(self.respond(request))).await
    }

    /// A server answering as `node` is when each request arrives: a test changes the node
    /// between two polls of one source.
    pub(super) async fn spawn_shared(node: Arc<Mutex<Self>>) -> MockHttpServer {
        spawn_http_server(move |request| {
            let node = node.lock().unwrap().clone();
            Some(node.respond(request))
        })
        .await
    }

    /// The node's answer to `request`, and how long it takes over it (see
    /// [`FakeNode::hung_doors`] and [`FakeNode::refused_doors`]).
    pub(super) fn respond(&self, request: &MockRequest) -> MockResponse {
        let asks_one_of = |doors: &[u32]| {
            doors.iter().any(|&listing| {
                let door = format!("{:x}", self.door_address(listing));
                request.body.contains(&door)
            })
        };
        if asks_one_of(&self.refused_doors) {
            return ("429 Too Many Requests", String::new()).into();
        }
        let once = {
            let mut once = self.once.lock().unwrap();
            let meets = once.as_ref().is_some_and(|once| {
                once.holds
                    .iter()
                    .all(|held| request.body.contains(held))
            });
            match once.as_mut() {
                Some(once) if meets && once.skip > 0 => {
                    once.skip -= 1;
                    None
                }
                Some(_) if meets => once.take(),
                Some(_) | None => None,
            }
        };
        if once
            .as_ref()
            .is_some_and(|once| once.takes.is_none())
        {
            return ("429 Too Many Requests", String::new()).into();
        }
        let held = calls_of(request);
        let runs =
            self.call_time * u32::try_from(held.iter().map(Vec::len).sum::<usize>()).unwrap();
        if held.iter().flatten().any(|call| {
            call.callData
                .starts_with(&quoteCall::SELECTOR)
        }) {
            self.quote_requests
                .lock()
                .unwrap()
                .push(held.iter().map(Vec::len).collect());
        }
        let hangs = asks_one_of(&self.hung_doors);
        let delay = if hangs {
            Duration::from_secs(60)
        } else if let Some(busy_until) = &self.busy_until {
            let mut until = busy_until.lock().unwrap();
            let now = Instant::now();
            *until = now.max(*until) + runs;
            *until - now
        } else {
            once.and_then(|once| once.takes)
                .unwrap_or(runs)
        };
        MockResponse { status: "200 OK", body: self.answer(request), delay }
    }

    /// Answers one request or a batch of them, each by its method.
    fn answer(&self, request: &MockRequest) -> String {
        let request: serde_json::Value = serde_json::from_str(&request.body).unwrap();
        if self.latest_header == LatestHeader::Page && request["params"][0] == "latest" {
            self.latest_headers
                .fetch_add(1, Ordering::SeqCst);
            return "<html></html>".to_string();
        }
        let answer = match request.as_array() {
            // One error, for the batch's first request, is all geth answers to a batch too large.
            Some(batch)
                if self
                    .batch_limit
                    .is_some_and(|limit| batch.len() > limit) =>
            {
                serde_json::json!([{
                    "jsonrpc": "2.0",
                    "id": batch[0]["id"],
                    "error": { "code": -32600, "message": "batch too large" },
                }])
            }
            Some(batch) => batch
                .iter()
                .map(|request| self.answer_one(request))
                .collect(),
            None => self.answer_one(&request),
        };
        answer.to_string()
    }

    fn answer_one(&self, request: &serde_json::Value) -> serde_json::Value {
        let by_hash = request["params"]
            .as_array()
            .is_some_and(|params| {
                params
                    .iter()
                    .any(|param| param.get("blockHash").is_some())
            });
        let refusal = match self.hash_pins {
            HashPins::Taken => None,
            HashPins::Refused => Some((-32602, "invalid argument: a block tag or number")),
            HashPins::Unknown => Some((-32000, "header for hash not found")),
        };
        if let Some((code, message)) = refusal.filter(|_| by_hash) {
            return serde_json::json!({
                "jsonrpc": "2.0",
                "id": request["id"],
                "error": { "code": code, "message": message },
            });
        }
        match request["method"].as_str() {
            Some("eth_call") => {
                self.eth_calls
                    .fetch_add(1, Ordering::SeqCst);
                let before = self.door_quotes.load(Ordering::SeqCst);
                let answer = self.answer_call(request);
                if !by_hash {
                    self.door_quotes_by_number.fetch_add(
                        self.door_quotes.load(Ordering::SeqCst) - before,
                        Ordering::SeqCst,
                    );
                }
                answer
            }
            Some("eth_getStorageAt") => {
                self.storage_reads
                    .fetch_add(1, Ordering::SeqCst);
                self.answer_storage(request)
            }
            Some("eth_getBlockByNumber") => {
                if request["params"][0] == "latest" {
                    self.latest_headers
                        .fetch_add(1, Ordering::SeqCst);
                }
                // The latest block, which the listings are read at, named by its hash where the
                // node names it, and on BNB Chain its parent, whose milliseconds the chain's block
                // time is checked against.
                assert_eq!(request["params"][1], false, "a header without its transactions");
                let parent = format!("0x{:x}", self.block - 1);
                let header = if request["params"][0] == self.pinned() ||
                    request["params"][0] == "latest"
                {
                    self.head_hash.map(|hash| {
                        let mut header = serde_json::json!({
                            "hash": hash,
                            "parentHash": PARENT_HASH,
                            "number": self.pinned(),
                            "timestamp": format!("{:#x}", self.timestamp),
                        });
                        if let Some(ms) = self.head_ms {
                            header["milliTimestamp"] = serde_json::json!(format!("{ms:#x}"));
                        }
                        if self.latest_header == LatestHeader::NoHash &&
                            request["params"][0] == "latest"
                        {
                            header["hash"] = Value::Null;
                        }
                        header
                    })
                } else {
                    assert_eq!(
                        request["params"][0], parent,
                        "the header of the pinned block or its parent"
                    );
                    assert_eq!(
                        self.chain_id,
                        Chain::Bsc.id(),
                        "a parent's header is read on BNB Chain alone"
                    );
                    if self.parent_refused {
                        return serde_json::json!({
                            "jsonrpc": "2.0",
                            "id": request["id"],
                            "error": { "code": -32005, "message": "limit exceeded" },
                        });
                    }
                    let ms = self
                        .head_ms
                        .zip(self.head_spacing_ms)
                        .map(|(ms, spacing)| ms - spacing);
                    let mut header = serde_json::json!({
                        "hash": self.parent_hash,
                        "parentHash": B256::repeat_byte(0xb0),
                        "number": parent,
                        "timestamp": format!("{:#x}", ms.map_or(self.timestamp, |ms| ms / 1000)),
                    });
                    if let Some(ms) = ms {
                        header["milliTimestamp"] = serde_json::json!(format!("{ms:#x}"));
                    }
                    Some(header)
                };
                serde_json::json!({ "jsonrpc": "2.0", "id": request["id"], "result": header })
            }
            method => panic!("the fake node does not serve {method:?}"),
        }
    }

    /// The front's implementation slot, read with the listings at the latest block and again at
    /// the block they were read at, and the listings' settings, session and source words, read at
    /// that block.
    fn answer_storage(&self, request: &serde_json::Value) -> serde_json::Value {
        let params = &request["params"];
        let proxy: Address = serde_json::from_value(params[0].clone()).unwrap();
        let slot: U256 = serde_json::from_value(params[1].clone()).unwrap();
        if let Some(desk) = self
            .listings
            .iter()
            .map(|listing| listing.desk)
            .chain(self.desk_heads.keys().copied())
            .find(|desk| self.desk_cell(*desk) == proxy)
        {
            // A desk contract's desk word and its listings' pair words, read at the listings'
            // block: the word a listing landed on chain (see `FakeListing::landed`), and no firm
            // word.
            assert!(self.names(&params[2]), "a desk contract is read at the listings' block");
            let (epoch, stopped) = self.head(desk);
            let word = if slot == U256::from(1u8) {
                B256::from(
                    U256::from_be_bytes(desk_word_of(epoch, stopped).0) | self.desk_word_spare,
                )
            } else {
                self.listings
                    .iter()
                    .filter(|listing| listing.desk == desk)
                    .find(|listing| slot == U256::from(QUOTE_BASE + u64::from(listing.word_index)))
                    .and_then(|listing| listing.landed)
                    .map_or(B256::ZERO, |(stamp, carry)| quote_word(stamp, epoch, carry, false))
            };
            return serde_json::json!({ "jsonrpc": "2.0", "id": request["id"], "result": word });
        }
        assert_eq!(proxy, self.front, "only the front's and the desk contracts' slots are read");
        let word = if slot == U256::from_be_bytes(IMPLEMENTATION_SLOT.0) {
            let implementation = if params[2] == "latest" {
                self.implementation
            } else {
                assert!(self.names(&params[2]), "the slot is read at the listings' block");
                self.implementation_by_hash
                    .filter(|_| params[2].is_object())
                    .unwrap_or(self.pinned_implementation)
            };
            implementation.into_word()
        } else {
            assert!(self.names(&params[2]), "a listing's record is read at its block");
            if self.listings.iter().any(|listing| {
                listing
                    .unread_words
                    .iter()
                    .any(|&word| slot == record_word_slot(listing.id, word))
            }) {
                return serde_json::json!({
                    "jsonrpc": "2.0",
                    "id": request["id"],
                    "error": { "code": -32000, "message": "missing trie node" },
                });
            }
            let word = self
                .listings
                .iter()
                .find_map(|listing| {
                    if slot == record_word_slot(listing.id, 1) {
                        Some(listing.settings())
                    } else if slot == record_word_slot(listing.id, 13) {
                        Some(listing.session())
                    } else if let Some(side) = [8, 9]
                        .iter()
                        .position(|&word| slot == record_word_slot(listing.id, word))
                    {
                        Some(listing.quoted.boards[side])
                    } else if slot == record_word_slot(listing.id, 2) {
                        // The live source's copy: its lane (on a chain whose builders land
                        // makers' updates, the primary's id, whose price contract the front
                        // derives), its window (4 s, eight 500 ms steps) and its guard bit.
                        let guard =
                            if listing.guarded { U256::from(1u8) << 247 } else { U256::ZERO };
                        let source = if self.lands_in_block {
                            U256::from(listing.sources.0)
                        } else {
                            U256::from_be_slice(HOLD_LANE.as_slice())
                        };
                        Some(source | (U256::from(8u8) << 240) | guard)
                    } else if slot == record_word_slot(listing.id, 10) {
                        let (primary, backup) = listing.sources;
                        Some(U256::from(primary) | (U256::from(backup) << 32))
                    } else {
                        None
                    }
                })
                .unwrap_or_else(|| panic!("the fake node holds no slot {slot:#x}"));
            B256::from(word)
        };
        serde_json::json!({ "jsonrpc": "2.0", "id": request["id"], "result": word })
    }

    /// The block the listings were read at, as a request names it by its number.
    fn pinned(&self) -> String {
        format!("0x{:x}", self.block)
    }

    /// Whether `block` names the block the listings were read at: by its number, or by the hash
    /// the node names it by, required canonical (EIP-1898).
    fn names(&self, block: &serde_json::Value) -> bool {
        *block == self.pinned().as_str() ||
            self.head_hash.is_some_and(|hash| {
                *block == serde_json::json!({ "blockHash": hash, "requireCanonical": true })
            })
    }

    /// What the node's latest block takes off every quote and plan of a door, in atoms: its
    /// hash's last byte against [`HEAD_HASH`]'s. A door's answer is read from the block it is
    /// asked at, so another block of the same number answers other amounts, whatever else it
    /// holds.
    fn head_dust(&self) -> U256 {
        self.head_hash
            .map_or(U256::ZERO, |hash| U256::from(hash[31] ^ HEAD_HASH[31]))
    }

    /// One `aggregate3`: the listings' read at the latest block, and every other pinned to the
    /// block the listings were read at. A door is never read at the latest block: the node's
    /// latest may have moved on since the listings were read.
    ///
    /// A call under a block override runs at the override's number and time, as the node's
    /// [`Overrides`] says.
    fn answer_call(&self, request: &serde_json::Value) -> serde_json::Value {
        let block = &request["params"][1];
        let latest = *block == "latest";
        assert!(latest || self.names(block), "read at block {block}");
        let mut at = (self.block, self.timestamp, self.clock.base_time_sub_ms);
        let overridden = request["params"]
            .get(2)
            .filter(|state| !state.is_null());
        let landings = if self.lands_in_block {
            if let Some(state) = overridden {
                self.overridden.lock().unwrap().extend(
                    state
                        .as_object()
                        .unwrap()
                        .keys()
                        .map(|account| account.parse::<Address>().unwrap()),
                );
            }
            overridden
                .map(desk_landings)
                .unwrap_or_default()
        } else {
            HashMap::new()
        };
        assert!(
            self.lands_in_block || self.base_time_deployed || overridden.is_none(),
            "BaseTime state override sent on a chain without BaseTime"
        );
        let state = overridden
            .filter(|_| !self.lands_in_block && self.base_time_deployed)
            .map(base_time_override);
        let block_overridden = request["params"]
            .get(3)
            .is_some_and(|block| !block.is_null());
        // On BNB Chain the third field is the sub-second the call's block holds, which the
        // millisecond precompile adds to its second: the head's at the node's block.
        let bnb = self.chain_id == Chain::Bsc.id();
        if bnb {
            at.2 = self
                .head_ms
                .and_then(|ms| ms.checked_sub(self.timestamp * 1000));
        }
        // Whether the call's block is the override's, not the node's.
        let mut moved = false;
        let mut randao = None;
        if let Some(block) = request["params"]
            .get(3)
            .filter(|block| !block.is_null())
        {
            assert!(!latest, "an override of the latest block");
            let field = |name: &str| {
                let hex = block[name].as_str().unwrap();
                u64::from_str_radix(hex.trim_start_matches("0x"), 16).unwrap()
            };
            let remainder = block
                .get("prevRandao")
                .and_then(|word| word.as_str())
                .map(|word| U256::from_be_bytes(word.parse::<B256>().unwrap().0));
            if remainder.is_some_and(|remainder| remainder >= U256::from(1000)) {
                return serde_json::json!({
                    "jsonrpc": "2.0",
                    "id": request["id"],
                    "error": {
                        "code": -32602,
                        "message": "block override \"prevRandao\" on BSC carries the millisecond \
                                    remainder of the block timestamp (BEP-520/BEP-706) and must \
                                    be less than 1000",
                    },
                });
            }
            randao = remainder.map(|remainder| remainder.to::<u64>());
            assert!(bnb || randao.is_none(), "a prevRandao set off BNB Chain");
            if self
                .refused_blocks
                .contains(&field("number"))
            {
                return serde_json::json!({
                    "jsonrpc": "2.0",
                    "id": request["id"],
                    "error": { "code": -32000, "message": "header not found" },
                });
            }
            match self.overrides {
                Overrides::Honoured => {
                    at = (field("number"), field("time"), state.or(at.2));
                    moved = true;
                    assert!(
                        at.0 >= self.block && at.1 >= self.timestamp,
                        "an override back in time"
                    );
                }
                Overrides::TimeOnly => {
                    at.1 = field("time");
                    at.2 = state.or(at.2);
                    moved = true;
                }
                Overrides::OddBlocksOnly if field("number") % 2 == 1 => {
                    at = (field("number"), field("time"), state.or(at.2));
                    moved = true;
                }
                Overrides::Refused | Overrides::OddBlocksOnly => {
                    return serde_json::json!({
                        "jsonrpc": "2.0",
                        "id": request["id"],
                        "error": { "code": -32602, "message": "too many arguments" },
                    });
                }
                Overrides::Ignored => {}
            }
        }
        if bnb && moved {
            at.2 = match self.precompile {
                FakePrecompile::NoRandao => None,
                FakePrecompile::Silent | FakePrecompile::BlockMs | FakePrecompile::Fixed(_) => {
                    randao
                }
            };
        }
        let calls = calls_in(request);
        assert!(calls.len() <= super::reader::CALLS_PER_MULTICALL);
        self.calls
            .fetch_add(calls.len(), Ordering::SeqCst);
        if let Some(accounts) = overridden
            .filter(|_| self.lands_in_block)
            .and_then(serde_json::Value::as_object)
        {
            let mut doors_under = self.doors_under.lock().unwrap();
            for listing in &self.listings {
                let door = self.door_address(listing.id);
                if !calls
                    .iter()
                    .any(|call| call.target == door)
                {
                    continue;
                }
                let under = doors_under
                    .entry(listing.id)
                    .or_default();
                for (account, state) in accounts {
                    let slots = state["stateDiff"].as_object().unwrap();
                    under.extend(slots.iter().map(|(slot, word)| {
                        (
                            account.parse::<Address>().unwrap(),
                            slot.parse::<U256>().unwrap(),
                            word.as_str()
                                .unwrap()
                                .parse::<B256>()
                                .unwrap(),
                        )
                    }));
                }
            }
        }
        let spent: u64 = calls
            .iter()
            .map(|call| self.call_gas(call))
            .sum();
        let named = request["params"][0]
            .get("gas")
            .map(|gas| {
                let gas = gas.as_str().unwrap();
                u64::from_str_radix(gas.trim_start_matches("0x"), 16).unwrap()
            });
        let refusal = if named.is_some_and(|gas| gas > self.gas_cap) {
            Some("gas limit is too high")
        } else {
            let given = named.map_or(NODE_CALL_GAS, |gas| gas.min(NODE_CALL_GAS));
            (spent > given).then_some("out of gas")
        };
        if let Some(message) = refusal {
            return serde_json::json!({
                "jsonrpc": "2.0",
                "id": request["id"],
                "error": { "code": -32000, "message": message },
            });
        }
        let mut answers: Vec<_> = calls
            .iter()
            .map(|call| {
                assert!(call.allowFailure, "every call may fail");
                assert!(
                    !latest ||
                        [
                            MULTICALL3_ADDRESS,
                            ARBSYS,
                            self.front,
                            self.factory,
                            BASE_TIME,
                            MS_PRECOMPILE,
                            ROUTER
                        ]
                        .contains(&call.target) ||
                        matches!(
                            PoolView::of(&call.callData),
                            Some(PoolView::Paused | PoolView::RiskPaused)
                        ),
                    "{} read at the latest block",
                    call.target
                );
                assert!(
                    self.base_time_deployed || call.target != BASE_TIME,
                    "BaseTime read off Base"
                );
                assert!(
                    !self.lands_in_block ||
                        !self.is_door(call.target) ||
                        (block_overridden && overridden.is_some()),
                    "a door asked on Ethereum without the next block's overrides"
                );
                // A pool's views are read where its door's quotes are: in the next block.
                assert!(
                    !self.lands_in_block ||
                        (!self.is_pool_view(call) && !self.is_pool_swap_steps(call)) ||
                        (block_overridden && overridden.is_some()),
                    "a pool asked on Ethereum without the next block's overrides"
                );
                let answer = self.call(call.target, &call.callData, at, &landings);
                Call3Result {
                    success: answer.is_some(),
                    returnData: answer.unwrap_or_default().into(),
                }
            })
            .collect();
        if self.short_answers {
            answers.pop();
        }
        let encoded = aggregate3Call::abi_encode_returns(&answers);
        let result = format!("0x{}", alloy::primitives::hex::encode(encoded));
        serde_json::json!({ "jsonrpc": "2.0", "id": request["id"], "result": result })
    }

    /// Where the fake factory puts listing `id`'s door: the CREATE2 address of the door code its
    /// `DOOR_CODEHASH` names.
    pub(super) fn door_address(&self, id: u32) -> Address {
        self.factory
            .create2(B256::from(U256::from(id)), self.factory_door_codehash)
    }

    /// What `call` costs the node where it asks a door a quote, the front its view of a listing or
    /// the router a lender's snapshot: the listing's [`FakeListing::quote_gas`] or
    /// [`FakeListing::view_gas`], or the lender's [`FakeLender::read_gas`].
    fn call_gas(&self, call: &Call3) -> u64 {
        if let Ok(asked) = venueSnapshotCall::abi_decode(&call.callData) {
            return self
                .lender(&asked)
                .map_or(0, |lender| lender.read_gas);
        }
        if let Ok(view) = doorViewCall::abi_decode(&call.callData) {
            return self
                .listing(view.listing)
                .map_or(0, |listing| listing.view_gas);
        }
        if ![quoteCall::SELECTOR, quoteFillableCall::SELECTOR]
            .iter()
            .any(|selector| call.callData.starts_with(selector))
        {
            return 0;
        }
        self.listings
            .iter()
            .find(|listing| self.door_address(listing.id) == call.target)
            .map_or(0, |listing| listing.quote_gas)
    }

    /// Whether `target` is one of the listings' doors.
    fn is_door(&self, target: Address) -> bool {
        self.listings
            .iter()
            .any(|listing| self.door_address(listing.id) == target)
    }

    /// Whether `call` asks one of the listings' pools one of its views.
    fn is_pool_view(&self, call: &Call3) -> bool {
        PoolView::of(&call.callData).is_some() &&
            self.listings
                .iter()
                .any(|listing| listing.pool == call.target)
    }

    /// Whether `call` asks one of the listings' pools `swapSteps`.
    fn is_pool_swap_steps(&self, call: &Call3) -> bool {
        call.callData
            .starts_with(&swapStepsCall::SELECTOR) &&
            self.listings
                .iter()
                .any(|listing| listing.pool == call.target)
    }

    /// On Ethereum, whether listing's word fills at block `number`, as the front reads it: the
    /// desk is not stopped at its head, the word is of the head's desk epoch (a word of another
    /// epoch is empty), and it landed at `number`, or in the block before where the listing and
    /// the word carry and its fence is not NONE. `landings` are the words the call's state
    /// override sets at the pair's quote slot, which replace the chain's.
    fn word_fresh(
        &self,
        listing: &FakeListing,
        at: (u64, u64, Option<u64>),
        landings: &Landings,
    ) -> bool {
        let number = at.0;
        let (epoch, stopped) = self.head(listing.desk);
        let slot = U256::from(QUOTE_BASE + u64::from(listing.word_index));
        let word = landings
            .get(&(self.desk_cell(listing.desk), slot))
            .copied()
            .or_else(|| {
                listing
                    .landed
                    .map(|(stamp, carry)| quote_word(stamp, epoch, carry, false))
            });
        let Some(word) = word else {
            return false;
        };
        let word = U256::from_be_bytes(word.0);
        let stamp: u64 = (word & U256::from(u32::MAX)).to();
        let word_epoch: u32 = ((word >> 32usize) & U256::from(0x7fff_ffffu32)).to();
        !stopped &&
            word_epoch == epoch &&
            (number == stamp ||
                (number == stamp + 1 &&
                    listing.carry &&
                    word.bit(63) &&
                    listing.fence != FENCE_NONE &&
                    listing
                        .carried_until_ms
                        .is_none_or(|until| self.front_ms(at) <= until)))
    }

    /// What BNB Chain's millisecond precompile answers in a call at block `at`, ms, the third
    /// field being the sub-second the block holds (see [`FakePrecompile`]).
    fn precompile_ms(&self, at: (u64, u64, Option<u64>)) -> Option<u64> {
        match self.precompile {
            FakePrecompile::Silent => None,
            FakePrecompile::BlockMs | FakePrecompile::NoRandao => {
                Some(at.1 * 1000 + at.2.unwrap_or_default())
            }
            FakePrecompile::Fixed(ms) => Some(ms),
        }
    }

    /// The front's clock in a call at block `at`, ms, as `PropAMMClock.read` reads it: on BNB
    /// Chain in mode 3 the millisecond precompile's answer where it falls in the block's second,
    /// else the block's second, as in its other modes; on any other chain as the fake clock
    /// reads it ([`FakeClock::ms_with`]).
    fn front_ms(&self, at: (u64, u64, Option<u64>)) -> u64 {
        if self.chain_id != Chain::Bsc.id() {
            return self.clock.ms_with(at.0, at.1, at.2);
        }
        self.precompile_ms(at)
            .filter(|ms| self.clock.mode == 3 && ms / 1000 == at.1)
            .unwrap_or(at.1 * 1000)
    }

    /// A desk's desk word at the latest block: its epoch and whether it is stopped.
    fn head(&self, desk: u32) -> (u32, bool) {
        self.desk_heads
            .get(&desk)
            .copied()
            .unwrap_or((0, false))
    }

    /// The last desk id the front has given.
    fn last_desk(&self) -> u32 {
        self.last_desk.unwrap_or_else(|| {
            self.listings
                .iter()
                .map(|listing| listing.desk)
                .max()
                .unwrap_or_default()
        })
    }

    /// The desk whose words of the slot map `slots` are, read from its first on.
    fn desk_of(&self, slots: &[B256]) -> u32 {
        self.listings
            .iter()
            .map(|listing| listing.desk)
            .chain(1..=64)
            .find(|&desk| slots.first() == Some(&slot_map_slot(desk, 0)))
            .expect("a desk's words are read from its first on")
    }

    /// The words of the front's own store at `slots`, or `None` where it refuses them: its `ids`
    /// word, whose bits 56-87 are the last desk id it has given, or words of its slot map, each the
    /// listing last bound there.
    fn store_words(&self, slots: &[B256]) -> Option<Vec<B256>> {
        if slots == [B256::from(store_slot(SETTINGS_INDEX)), IMPLEMENTATION_SLOT] {
            let settings = B256::from(self.front_settings);
            return Some(vec![settings, self.implementation.into_word()]);
        }
        if slots == [B256::from(store_slot(11))] {
            // The word's other fields, all ones: a reader takes the desk id alone.
            let others = (U256::MAX << 88usize) | U256::from((1u64 << 56) - 1);
            return Some(vec![B256::from(others | (U256::from(self.last_desk()) << 56usize))]);
        }
        let bound: HashMap<B256, B256> = self
            .left_slots
            .iter()
            .copied()
            .chain(
                self.listings
                    .iter()
                    .map(|listing| (listing.desk, listing.word_index, listing.id)),
            )
            .map(|(desk, word_index, listing)| {
                (slot_map_slot(desk, word_index), B256::from(U256::from(listing)))
            })
            .collect();
        let desk = self.desk_of(slots);
        self.slots_asked
            .lock()
            .unwrap()
            .push(desk);
        if self.refused_slots.contains(&desk) {
            return None;
        }
        Some(
            slots
                .iter()
                .map(|slot| {
                    bound
                        .get(slot)
                        .copied()
                        .unwrap_or_default()
                })
                .collect(),
        )
    }

    /// Whether a stop of the front or of its pool refuses `listing`'s every fill.
    fn stopped(&self, listing: &FakeListing) -> bool {
        self.front_settings.bit(160) || listing.stops.contains(&true)
    }

    /// The lender whose snapshot is `asked`.
    fn lender(&self, asked: &venueSnapshotCall) -> Option<&FakeLender> {
        self.listings
            .iter()
            .find(|listing| listing.pool == asked.pool)?
            .lenders
            .get(usize::from(asked.id))
    }

    fn listing(&self, id: U24) -> Option<&FakeListing> {
        self.listings
            .iter()
            .find(|listing| U24::from(listing.id) == id)
    }

    /// The answer to one call at block `at` (number, time, and the sub-second BaseTime stores), or
    /// `None` where the chain reverts.
    fn call(
        &self,
        target: Address,
        data: &[u8],
        at: (u64, u64, Option<u64>),
        landings: &Landings,
    ) -> Option<Vec<u8>> {
        if target == MS_PRECOMPILE {
            assert_eq!(
                data,
                TIMESTAMP_MS_SELECTOR.as_slice(),
                "the precompile is asked as the front asks it"
            );
            return Some(
                self.precompile_ms(at)
                    .map(|ms| U256::from(ms).abi_encode())
                    .unwrap_or_default(),
            );
        }
        let selector = <[u8; 4]>::try_from(&data[..4]).unwrap();
        if target == MULTICALL3_ADDRESS {
            return Some(match selector {
                getBlockNumberCall::SELECTOR => {
                    U256::from(self.parent_block.unwrap_or(at.0)).abi_encode()
                }
                getCurrentBlockTimestampCall::SELECTOR => U256::from(at.1).abi_encode(),
                getChainIdCall::SELECTOR => U256::from(self.chain_id).abi_encode(),
                _ => panic!("the fake node does not answer {selector:?} on Multicall3"),
            });
        }
        if target == ARBSYS {
            assert!(self.parent_block.is_some(), "ArbSys read off an Arbitrum chain");
            assert_eq!(
                selector, ARB_BLOCK_NUMBER_SELECTOR,
                "only arbBlockNumber is read on ArbSys"
            );
            return Some(U256::from(at.0).abi_encode());
        }
        if target == BASE_TIME {
            assert_eq!(selector, TIMESTAMP_MS_SELECTOR, "only timestampMs is read on BaseTime");
            return Some(
                at.2.map(|sub| U256::from(at.1 * 1000 + sub).abi_encode())
                    .unwrap_or_default(),
            );
        }
        if target == HOLD_LANE {
            assert_eq!(selector, HOLD_MSCall::SELECTOR, "only HOLD_MS is read on the lane");
            self.hold_ms_reads
                .fetch_add(1, Ordering::SeqCst);
            let hold_ms = self
                .listings
                .iter()
                .find_map(|listing| listing.lane_hold_ms)?;
            return Some(U256::from(hold_ms).abi_encode());
        }
        if target == self.factory {
            if !self.factory_deployed {
                return Some(Vec::new());
            }
            return Some(match selector {
                FRONTCall::SELECTOR => self.factory_front.abi_encode(),
                DOOR_CODEHASHCall::SELECTOR => self.factory_door_codehash.abi_encode(),
                doorOfCall::SELECTOR => {
                    let id = doorOfCall::abi_decode(data)
                        .unwrap()
                        .listing;
                    if self.factory_door_of_lies {
                        return Some(Address::repeat_byte(0xee).abi_encode());
                    }
                    self.door_address(id.to()).abi_encode()
                }
                _ => panic!("the fake node does not answer {selector:?} on the factory"),
            });
        }
        if target == self.front {
            if selector == clockCall::SELECTOR {
                let clock = Timing {
                    maxLeadMs: U256::from(1_000u64),
                    maxTtlMs: U256::from(MAX_TTL_MS),
                    clockMode: U256::from(self.clock.mode),
                    clockBlock: U256::from(self.clock.block0),
                    clockMs: U256::from(self.clock.ms0),
                    ..Timing::default()
                };
                return Some(clockCall::abi_encode_returns(&clock));
            }
            if selector == CELL_CODEHASHCall::SELECTOR {
                return Some(self.front_cell_codehash.abi_encode());
            }
            if selector == LANE_KINDCall::SELECTOR {
                return Some(U256::from(self.lane_kind).abi_encode());
            }
            if selector == quoteFromCall::SELECTOR {
                self.door_quotes
                    .fetch_add(1, Ordering::SeqCst);
                let call = quoteFromCall::abi_decode(data).unwrap();
                assert_eq!(call.tip, U256::from(1u8) << 253usize, "the plan is asked at no tip");
                // The front refuses the plan of a listing it does not hold.
                let listing = self.listing(call.listing)?;
                assert_eq!(call.taker, self.door_address(listing.id), "the door is the taker");
                assert_ne!(listing.credit_mode, 0, "the plan of a credit listing alone is asked");
                if self.lands_in_block && !self.word_fresh(listing, at, landings) {
                    return Some(U256::ZERO.abi_encode());
                }
                let ms = self.front_ms(at);
                return Some(
                    listing
                        .plan_at(call.tokenIn, call.tokenOut, call.amountIn, ms)
                        .saturating_sub(self.head_dust())
                        .abi_encode(),
                );
            }
            if selector == deskCellOfCall::SELECTOR {
                let desk = deskCellOfCall::abi_decode(data)
                    .unwrap()
                    .desk;
                return Some(self.desk_cell(desk).abi_encode());
            }
            if selector == extSloadsCall::SELECTOR {
                let slots = extSloadsCall::abi_decode(data)
                    .unwrap()
                    .slots;
                return self
                    .store_words(&slots)
                    .map(|words| extSloadsCall::abi_encode_returns(&words));
            }
            assert_eq!(selector, doorViewCall::SELECTOR, "the fake front answers no such call");
            if self.door_view_reverts {
                return None;
            }
            let id = doorViewCall::abi_decode(data)
                .unwrap()
                .listing;
            self.views_asked
                .lock()
                .unwrap()
                .push(id.to());
            let view = self
                .listing(id)
                .map_or_else(DoorView::default, FakeListing::door_view);
            return Some(doorViewCall::abi_encode_returns(&view));
        }
        if target == ROUTER {
            if selector == globalPausedCall::SELECTOR {
                return Some(self.router_stopped.abi_encode());
            }
            let asked = venueSnapshotCall::abi_decode(data).unwrap();
            assert_eq!(asked.flags, 8, "a lender is asked its caps alone");
            let lender = self.lender(&asked)?;
            let mut words = [U256::ZERO; SNAPSHOT_WORDS];
            [words[LENDABLE_WORD], words[RELEASABLE_WORD]] = lender.cash;
            return Some(words.abi_encode());
        }
        if selector == swapStepsCall::SELECTOR {
            self.swap_steps_calls
                .fetch_add(1, Ordering::SeqCst);
            let call = swapStepsCall::abi_decode(data).ok()?;
            if !call.amountIn.is_zero() {
                self.swap_steps_sized_calls
                    .fetch_add(1, Ordering::SeqCst);
            }
            let ms = self.front_ms(at);
            return self
                .listings
                .iter()
                .filter(|listing| listing.pool == target)
                .find_map(|listing| {
                    let (bid_steps, ask_steps) = listing.swap_steps.as_ref()?;
                    let tokens = (call.tokenIn, call.tokenOut);
                    let (side, steps) = if tokens == (listing.base, listing.quote) {
                        (0, bid_steps)
                    } else if tokens == (listing.quote, listing.base) {
                        (1, ask_steps)
                    } else {
                        return None;
                    };
                    match &listing.paid {
                        Some(paid) if call.amountIn > steps.custody_max => paid[side]
                            .run(call.amountIn, ms)?
                            .plan
                            .map(|plan| swapStepsCall::abi_encode_returns(&encode_plan(plan))),
                        _ => steps.answer(call.amountIn, ms),
                    }
                });
        }
        if let Some(view) = PoolView::of(data) {
            // A pool asked one of its views answers as its listing says; an address that is no
            // listing's pool reverts.
            self.pool_views
                .fetch_add(1, Ordering::SeqCst);
            let listing = self
                .listings
                .iter()
                .find(|listing| listing.pool == target)?;
            if let Some((_, answer)) = listing
                .pool_answers
                .iter()
                .find(|(answered, _)| *answered == view)
            {
                return answer.clone();
            }
            return match view {
                PoolView::CodeVersion => listing
                    .pool_code_version
                    .map(|version| U256::from(version).abi_encode()),
                PoolView::ComplianceConfig => {
                    let (hook, mask, hook_type) = listing.compliance;
                    Some((hook, U256::from(mask), U256::from(hook_type)).abi_encode())
                }
                PoolView::SafetyHooks => {
                    Some(vec![Address::repeat_byte(0x5a); listing.safety_hooks].abi_encode())
                }
                PoolView::LaneState(side_pair) => self
                    .listings
                    .iter()
                    .filter(|listing| listing.pool == target)
                    .find_map(|listing| listing.lane_state(side_pair, self.front_ms(at)))
                    .map(|state| state.abi_encode()),
                PoolView::Custody(token) => self
                    .listings
                    .iter()
                    .filter(|listing| listing.pool == target)
                    .find_map(|listing| listing.custody(token, self.front_ms(at)))
                    .map(|custody| custody.abi_encode()),
                PoolView::Paused => Some(listing.stops[0].abi_encode()),
                PoolView::RiskPaused => Some(listing.stops[1].abi_encode()),
                PoolView::Router => Some(ROUTER.abi_encode()),
                PoolView::TokenCount => Some(U256::from(listing.tokens).abi_encode()),
                PoolView::LenderCount => Some(U256::from(listing.lenders.len()).abi_encode()),
                PoolView::Lender(id) => listing
                    .lenders
                    .get(usize::from(id))
                    .map(|lender| lender.words().abi_encode()),
            };
        }
        let Some(listing) = self
            .listings
            .iter()
            .find(|listing| self.door_address(listing.id) == target)
        else {
            panic!("the fake node does not answer {selector:?} on {target}");
        };
        if !listing.opened {
            return Some(Vec::new());
        }
        Some(match selector {
            FRONTCall::SELECTOR => listing.door_front.abi_encode(),
            LISTINGCall::SELECTOR => U256::from(listing.door_listing).abi_encode(),
            BASECall::SELECTOR => listing
                .door_base
                .clone()
                .unwrap_or_else(|| listing.base.abi_encode()),
            quoteCall::SELECTOR => {
                self.door_quotes
                    .fetch_add(1, Ordering::SeqCst);
                let call = quoteCall::abi_decode(data).unwrap();
                if self.stopped(listing) ||
                    (self.lands_in_block && !self.word_fresh(listing, at, landings))
                {
                    return None;
                }
                listing
                    .quote_at(call.tokenIn, call.tokenOut, call.amountIn, self.front_ms(at))?
                    .saturating_sub(self.head_dust())
                    .abi_encode()
            }
            quoteFillableCall::SELECTOR => {
                self.door_quotes
                    .fetch_add(1, Ordering::SeqCst);
                let call = quoteFillableCall::abi_decode(data).unwrap();
                if self.lands_in_block && !self.word_fresh(listing, at, landings) {
                    return None;
                }
                listing
                    .side(call.tokenIn, call.tokenOut)?
                    .fillable(call.amountIn)?
                    .abi_encode_params()
            }
            _ => panic!("the fake node does not answer {selector:?} on a door"),
        })
    }
}

/// The desk contract of desk id `desk`: the CREATE2 child of `front` at salt `(1 << 252) | desk`
/// under creation code hash `codehash`.
fn cell_of(front: Address, desk: u32, codehash: B256) -> Address {
    front.create2(B256::from((U256::from(1u8) << 252usize) | U256::from(desk)), codehash)
}

/// The same, as the fake front's `deskCellOf` answers it.
pub(super) fn desk_cell(desk: u32) -> Address {
    cell_of(FRONT, desk, CELL_CODEHASH)
}

/// The desk contracts of the fake front's first 64 desk ids, which the tests approve.
pub(super) fn approved_desks() -> Vec<Bytes> {
    (1..=64)
        .map(|desk| bytes(desk_cell(desk)))
        .collect()
}

/// The words an Ethereum `eth_call`'s state override sets, per desk contract and slot.
type Landings = HashMap<(Address, U256), B256>;

fn desk_landings(state: &Value) -> Landings {
    state
        .as_object()
        .unwrap()
        .iter()
        .flat_map(|(account, account_state)| {
            let account: Address = account.parse().unwrap();
            account_state["stateDiff"]
                .as_object()
                .into_iter()
                .flatten()
                .map(move |(slot, word)| {
                    ((account, slot.parse().unwrap()), word.as_str().unwrap().parse().unwrap())
                })
        })
        .collect()
}

/// A `/state` answer's result for block `number` (hex) and slot `slot`, with one entry per
/// `(desk, carry)` of `desks`: pair 0's quote word of the desk contract written for a landing in
/// `number` under desk epoch 0, the word carrying where its flag says. Nothing else is written, as
/// a relay entry writes nothing else.
pub(super) fn state_map(number: u64, slot: u64, desks: &[(u32, bool)]) -> Value {
    let entries: Vec<_> = desks
        .iter()
        .map(|&(desk, carry)| {
            (format!("desk-{desk}"), desk, 0u8, quote_word(number, 0, carry, false))
        })
        .collect();
    state_map_of(number, slot, &entries)
}

/// A `/state` answer's result for block `number` and slot `slot`, an entry per `(key, desk, pair
/// slot, quote word)`, each writing that word at `0x100 + pair slot` of the desk's contract.
pub(super) fn state_map_of(number: u64, slot: u64, entries: &[(String, u32, u8, B256)]) -> Value {
    let mut map = serde_json::Map::new();
    map.insert("blockNumber".into(), Value::from(format!("{number:#x}")));
    map.insert("slot".into(), Value::from(slot));
    for (key, desk, pair, word) in entries {
        let slot = B256::from(U256::from(QUOTE_BASE + u64::from(*pair)));
        map.insert(
            key.clone(),
            serde_json::json!({ "stateOverride": { desk_cell(*desk).to_string(): {
                "stateDiff": { slot.to_string(): word.to_string() },
            }}}),
        );
    }
    Value::Object(map)
}

/// The price contract of source `id` on the fake front: the CREATE3 child of the front at salt
/// `bytes32(id)`, as a front on a chain whose builders land makers' updates derives it.
pub(super) fn price_contract(id: u32) -> Address {
    super::reader::price_contract(FRONT, id)
}

/// `map` with `account`'s slot 0 written by its entry `key` too, as an update that posts to a
/// price contract writes it.
pub(super) fn with_account(mut map: Value, key: &str, account: Address) -> Value {
    map[key]["stateOverride"][account.to_string()] = serde_json::json!({
        "stateDiff": { B256::ZERO.to_string(): B256::repeat_byte(0x5a).to_string() },
    });
    map
}

/// A `/state` endpoint answering `titan_getPammStateOverrides` with `map`, and nothing else.
pub(super) async fn spawn_state_server(map: Value) -> MockHttpServer {
    spawn_http_server(move |request| {
        let request: Value = serde_json::from_str(&request.body).unwrap();
        assert_eq!(request["method"], STATE_METHOD);
        let answer = serde_json::json!({ "jsonrpc": "2.0", "id": request["id"], "result": map });
        Some(("200 OK", answer.to_string()))
    })
    .await
}

/// A `/state` endpoint answering with `map` as it is when each request arrives: a test changes
/// the map between two polls of one source.
pub(super) async fn spawn_shared_state_server(map: Arc<Mutex<Value>>) -> MockHttpServer {
    spawn_http_server(move |request| {
        let request: Value = serde_json::from_str(&request.body).unwrap();
        assert_eq!(request["method"], STATE_METHOD);
        let map = map.lock().unwrap().clone();
        let answer = serde_json::json!({ "jsonrpc": "2.0", "id": request["id"], "result": map });
        Some(("200 OK", answer.to_string()))
    })
    .await
}

/// The sub-second an `eth_call`'s state override stores in BaseTime: the only state the reader
/// overrides, BaseTime's slot 0.
fn base_time_override(state: &Value) -> u64 {
    let state = state.as_object().unwrap();
    assert_eq!(state.len(), 1, "only BaseTime's state is overridden");
    let (account, account_state) = state.iter().next().unwrap();
    assert_eq!(account.parse::<Address>().unwrap(), BASE_TIME, "only BaseTime is overridden");
    let diff = account_state["stateDiff"]
        .as_object()
        .unwrap();
    assert_eq!(diff.len(), 1, "only BaseTime's slot 0 is overridden");
    let (slot, value) = diff.iter().next().unwrap();
    assert_eq!(slot.parse::<U256>().unwrap(), U256::ZERO, "only BaseTime's slot 0 is overridden");
    let sub: u64 = value
        .as_str()
        .unwrap()
        .parse::<U256>()
        .unwrap()
        .to();
    assert!(
        sub < 1000 && sub.is_multiple_of(200),
        "BaseTime stores whole 200 ms of a second, not {sub}"
    );
    sub
}
