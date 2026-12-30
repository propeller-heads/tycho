//! Reads every listing door of one front over JSON-RPC, all at one block.
//!
//! A read is three JSON-RPC batches, one more where a credit listing may route (see
//! [`DoorsReader::reaches`]), a small one beside it the first time a guarded source's lane is read
//! (see [`DoorsReader::lane_holds`]) and one where a print lapses within the book's life (see
//! [`DoorsReader::sample`]), each one HTTP request, or as many at once as its requests fill at
//! [`REQUESTS_PER_BATCH`] in each. Those of a listing that borrows ask its sizes in smaller batches
//! at once (see [`Cadence::lender_parts`]). Where the listings are of several pools, each
//! pool's doors are read in batches of their own after the first, and so is the door of each
//! listing that borrows (see [`DoorsReader::by_pool`]). The first, at the latest block, reads the
//! front proxy's EIP-1967 implementation slot (from the node itself, but for a look) and runs
//! `Multicall3.aggregate3` over the block's number, timestamp and chain id, the factory's `FRONT`
//! and `DOOR_CODEHASH`, the front's `clock`, `CELL_CODEHASH` and `LANE_KIND`, on Base the
//! milliseconds BaseTime answers, which that clock may read, the front's `doorView` for each
//! listing the front's slot map names for an approved desk, and the words of that map which name
//! them (see `finder.rs`). Each listing's door is the CREATE2 address, under the factory, of the
//! door code hash the factory itself answered, and its maker's desk contract that, under the front,
//! of the code hash the front answered, both computed here: no code hash is configured. The two
//! that follow are pinned to that block's number. The second reads the implementation slot again,
//! at that block, and each listing's words ([`RECORD_WORDS`]) from the front's storage, and asks
//! each door with code for its front, listing and base and for the most each side fills
//! (`quoteFillable`), each pool for how many lenders it has, and a credit listing's for its lender
//! steps. The third asks each side's `quote` at the sizes sampled, at the block and again under
//! block overrides at the end of the book's life, on a listing reading a guarded source at each
//! block of its lane's hold, and on a listing that reads a price print, whether the door still
//! fills each side's smallest and largest size at the last block of each second between (see
//! [`DoorsReader::sample`]); it asks each listing's pool its code version, its compliance
//! hook, its safety hooks, how many tokens it has and its lenders at the block, and a credit
//! listing's what it holds of the pair ([`pool_views`]). Calls to the doors may fail (a door
//! refuses a size by reverting), so each is allowed to; the calls of a batch are split over several
//! `aggregate3` calls so that none needs more gas than a node grants one `eth_call`.
//!
//! On a chain whose builders land makers' updates ([`DoorsReader::read_next_block`]), a read that
//! finds everything its doors' answers are read from as the last sampled read found it asks no
//! door and is answered that read's samples ([`SampledOn`]). On any other, the first batch also
//! reads what the last read's doors quote from past their listings' views, and a read that finds
//! none of it moved ends there and is answered the last one (`look.rs`).

use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    future::Future,
    iter::successors,
    sync::{
        atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering},
        Arc, Mutex,
    },
    time::Duration,
};

use alloy::{
    eips::{BlockId, BlockNumberOrTag},
    primitives::{
        address,
        aliases::{U24, U48},
        b256, keccak256, Address, Bytes as AlloyBytes, B256, U256, U64,
    },
    providers::{
        bindings::{
            ArbSys::arbBlockNumberCall,
            IMulticall3::{
                aggregate3Call, getBlockNumberCall, getChainIdCall, getCurrentBlockTimestampCall,
                Call3, Result as Call3Result,
            },
        },
        Provider, RootProvider, ARB_SYS_ADDRESS, MULTICALL3_ADDRESS,
    },
    rpc::{
        client::{BatchRequest, ClientRef, Waiter},
        types::{TransactionInput, TransactionRequest},
    },
    sol,
    sol_types::{SolCall, SolValue},
    transports::TransportError,
};
use futures::{
    future::{join, join_all, pending, try_join_all, BoxFuture},
    stream, StreamExt,
};
use reqwest::Url;
use serde::{Deserialize, Serialize};
use tokio::time::{timeout, Instant};
use tracing::{debug, warn};
use tycho_common::models::Chain;

use crate::{
    pamm::{
        node::node_provider,
        protocols::efficient_prop::{
            desks::ApprovedDesks,
            finder::{Asks, ListingFinder},
            ladder::{FillPath, Ladder, LIMIT_MARGIN},
            look::{
                globalPausedCall, routerCall, DoorWatch, LastWhole, Lenders, Look, Whole,
                LENDERS_EVERY, WHOLE_EVERY,
            },
            overrides::{
                endpoint_text, Cadence, NextBlock, NextBlockReader, Parts, TakenFrom, Wanted,
                SLOT_SECS,
            },
            slots::{DeskHead, HeadWords, ListingSlots, SLOT_RULE},
            state::{
                credit_direct_gas, hooks_gas, own_tokens_route_gas, PricedBlock, OWN_TOKENS_GAS,
            },
            steps::{
                checks_gas_limit, decode_plan, gas_limit_addition, swapStepsCall, RungGas,
                StepCapability, StepDesc, StepGasClass, StepOp, StepStatus, SwapStepsMode,
                VenueKind, MAX_STEPS, SECOND_LENDER_GAS_LIMIT,
            },
            telemetry::{self, Fault, NotCovered, NotKept, PollOutcome, Warned},
            walk::{Quote, SideWalk},
        },
    },
    snapshot_feed::errors::FeedError,
};

/// EIP-1967's implementation slot, `keccak256("eip1967.proxy.implementation") - 1`.
pub(super) const IMPLEMENTATION_SLOT: B256 =
    b256!("360894a13ba1a3210667c828492db98dca3e2076cc3735a920a3ca505d382bbc");

/// The namespace of the front's store (`PropAMMStore`), whose slot 18 is the `pools` map from a
/// listing id to its record.
pub(super) const STORE_NAMESPACE: B256 =
    b256!("ca023b73b2185d1ba92ba3c09f7870c56c9bdadd91407b68ebb408947da60b00");

/// The `pools` map's slot in the front's store, past its namespace.
const POOLS_INDEX: u8 = 18;

/// A listing record's settings word (`P1`), read for its fence kind, whether it is tied, and its
/// least fill.
pub(super) const SETTINGS_WORD: u8 = 1;

/// A listing record's copy of its live price source (`P2`), read for the source's stored price
/// lane (bits 0-159 on a storage build, as Base's front is) and its guard bit.
pub(super) const PRICE_WORD: u8 = 2;

/// The live source's guard bit in its copy (`PropAMMWords.E_GUARD`): a storage build's guarded
/// source, which a fill reads for its side's worst price over the prints its lane still holds.
const GUARD_BIT: usize = 247;

/// The longest a price lane of a storage build holds a replaced print, ms: sampled where a guarded
/// source's lane refused its `HOLD_MS()`, and the most sampled of what it answers, since anyone can
/// register a lane (Stork Fast builder sources are unguarded).
const MAX_HOLD_MS: u64 = 2_000;

/// A tied listing's scopes, its settings word's bits 228-231 read as one number
/// (`PropAMMWords.TIED_SCOPES`): the fence kind PRINT, no carry life, and the tied bit.
const TIED_SCOPES: u64 = 8;

/// A listing record's board words, each side's running paid amount, which its walk starts from:
/// the base in's, then the quote in's.
const BOARD_WORDS: [u8; 2] = [8, 9];

/// The words of `doorView`'s answer: [`DoorView`]'s 25.
const VIEW_WORDS: usize = 25;

/// A listing record's session word, read for a SESSION listing's closed phase: its `closedAfter`,
/// bits 0-15, is zero where it has none (`PropAMMWords`, session word).
const SESSION_WORD: u8 = 13;

/// A listing record's bound price sources (`sourceIds`, `setSource`): the primary's id at bits
/// 0-31 and the backup's at 32-63, 0 for none. A fill reads the live one's copy (word 2), which
/// the front writes only from these, and a source's registration is never edited.
pub(super) const SOURCES_WORD: u8 = 10;

/// Milliseconds per block of the front's clock in its block-count mode (`PropAMMClock.BLOCK_MS`).
const BLOCK_MS: u64 = 200;

/// The front's clock mode that reads the block's second alone (`PropAMMClock.SEAL`).
const CLOCK_SEAL: u64 = 0;

/// The front's clock mode that counts milliseconds from the block number (`PropAMMClock.BLOCKS`).
const CLOCK_BLOCKS: u64 = 2;

/// The front's clock mode that reads the millisecond timestamp precompile, BNB Chain's BEP-706
/// (`PropAMMClock.PRECOMPILE`). A feed on BNB Chain serves a front in it only where the precompile
/// answers a time in the block's second.
const CLOCK_PRECOMPILE: u64 = 3;

/// The BaseTime predeploy, whose `timestampMs()` answers the block's milliseconds: what the
/// front's clock reads in its modes 1 and 2 where it does not count the block
/// (`PropAMMClock.BASE_TIME`). A Base front refuses mode 3 at its construction.
const BASE_TIME: Address = address!("4200000000000000000000000000000000000030");

/// The millisecond timestamp precompile of BNB Chain's BEP-706, which a front in mode 3 reads: it
/// answers the block's milliseconds. It answers on BNB Chain mainnet: at block 138,192,547
/// (8 Dec 2026) its answer was the header's `milliTimestamp`. As a public node answered at block
/// 138,205,385 (8 Dec 2026), a BNB Chain node takes the `prevRandao` of an `eth_call`'s block
/// override as the block's millisecond remainder (BEP-520, BEP-706), refuses one of 1000 or more
/// with error -32602 (`block override "prevRandao" on BSC carries the millisecond remainder of
/// the block timestamp (BEP-520/BEP-706) and must be less than 1000`), and answers the override's
/// second plus that remainder, zero where the override sets none. It ignores a state override of
/// the address's code (read from a public node at block 138,192,547). So a read under a block
/// override sets `prevRandao` to the block's own sub-second ([`SubSecond::Precompile`]), and
/// checks the precompile's answer under it (see [`DoorsReader::override_checks`]).
const MS_PRECOMPILE: Address = address!("0000000000000000000000000000000000000070");

/// Calls per `aggregate3`. A door's `quote` costs about 70k to 110k gas, so a full call stays
/// near 5M, well inside the gas any node grants an `eth_call`. A credit listing's routed size
/// costs more: its door's `quote` runs the pool's own preview through its venue, and its plan
/// read rides beside it. Measured on the first Ethereum pool (Morpho Blue, three positions): a
/// routed quote 563k to 684k, a refused one up to 740k, a plan 107k, so a full call of routed
/// quotes is about 36M, inside the 50M most nodes grant an `eth_call` by default. A pool on a
/// dearer lender may spend more: a chunk that runs out of the node's gas is asked again, each
/// contract's calls apart (see [`DoorsReader::chunk_answers`]). A listing that borrows may take
/// fewer a call (see [`Cadence::lender_parts`]).
pub(super) const CALLS_PER_MULTICALL: usize = 48;

/// The most calls to one contract that aren't halved again where they run out of gas together:
/// twelve that do take over 4M gas each of the 50M a node grants.
const LEAST_PART: usize = 12;

/// How many times [`DoorsReader::pool_timeout`] a pool is left out for once its doors' read ran out
/// of that time twice in a row.
const POOL_LEFT_OUT: u32 = 10;

/// The most pools whose doors are read at a time, whatever the makers approved bind.
const POOLS_AT_ONCE: usize = 64;

/// The most requests sent in one JSON-RPC batch, `tycho-ethereum`'s own default: a node takes no
/// more than so many in one and refuses a larger batch whole, so a read asking more sends several
/// at once.
const REQUESTS_PER_BATCH: usize = 50;

/// The tip word's bit that asks the front's tip-taking `quoteFrom` for the credit route's planned
/// output where its plan takes the route (`PropAMMFront.PLAN_ONLY`), at a tip of zero.
const PLAN_ONLY: usize = 253;

/// The bit the front sets on that answer where the plan takes the credit route
/// (`PropAMMFront.ROUTED`); its custody answer is untagged.
const ROUTED: usize = 255;

/// The input the most-fillable read asks for, in whole tokens: 10^12, past any listing's depth,
/// so the answer is the listing's own prefix.
const PROBE_WHOLE_TOKENS_EXP: u32 = 12;

/// The most decimals a token may have for [`probe`] to fit 256 bits: 10^77 is the last power of
/// ten under 2^256. The feed takes a token with more as one its token list lacks.
pub(super) const MAX_TOKEN_DECIMALS: u32 = 77 - PROBE_WHOLE_TOKENS_EXP;

/// How many polls in a row may find the node refusing a block named by its hash, and answering
/// the same read by number, before the reader sets the hash form aside (see [`HashForm`]).
const HASH_FORM_REFUSALS: u32 = 3;

/// For how many heads the hash form is set aside before the reader tries it once more.
const HASH_FORM_RETRY_HEADS: u64 = 32;

/// The JSON-RPC error codes by which a node says it does not take a request's form: invalid
/// params and method not found. A node that reads a block by number or tag alone answers a
/// request naming its block by hash with one of them. A block it does not know, a timeout or a
/// transport failure is none of these, and says nothing of the form.
const FORM_REFUSED_CODES: [i64; 2] = [-32602, -32601];

// The front's listing view, the factory's door address and the listing door's IPropAMM surface,
// as the PropAMM front, `PropAMMListingDoors` and `PropAMMListingDoor` declare them.
sol! {
    #[derive(Debug, Default)]
    struct DoorView {
        uint256 pairWord;
        address token0;
        address token1;
        address pool;
        uint8 baseIndex;
        uint8 quoteIndex;
        uint8 flags;
        uint32 keyEpoch;
        uint32 desk;
        uint8 wordIndex;
        uint8 scopes;
        uint32 fenceBidPpm;
        uint32 fenceAskPpm;
        uint16 tipCap;
        uint8 confMul;
        uint8 creditMode;
        uint48 bidFillMs;
        uint48 askFillMs;
        uint256 ticket;
        uint256 word;
        uint256[4] depth;
        uint8 stepPpm;
    }

    /// The front's maker-time windows and clock (`PropAMMClock.Timing`).
    #[derive(Debug, Default)]
    struct Timing {
        uint256 maxLeadMs;
        uint256 maxTtlMs;
        uint256 pullLeadMs;
        uint256 ageSlackMs;
        uint256 clockMode;
        uint256 clockBlock;
        uint256 clockMs;
    }

    function doorView(uint24 listing) external view returns (DoorView memory);
    /// The front's own storage words at `slots`.
    function extSloads(bytes32[] calldata slots) external view returns (bytes32[] memory words);
    function timestampMs() external view returns (uint256);
    function clock() external view returns (Timing memory);
    function doorOf(uint24 listing) external view returns (address);
    function deskCellOf(uint32 desk) external view returns (address);
    function FRONT() external view returns (address);
    function DOOR_CODEHASH() external view returns (bytes32);
    function CELL_CODEHASH() external view returns (bytes32);
    /// How the front's desk contracts keep their makers' updates: 0 on Ethereum, 2 on BNB Chain,
    /// 1 on a chain that stores them.
    function LANE_KIND() external pure returns (uint256);
    function LISTING() external view returns (uint24);
    function BASE() external view returns (address);
    function quote(address tokenIn, address tokenOut, uint256 amountIn)
        external
        view
        returns (uint256 amountOut);
    function quoteFillable(address tokenIn, address tokenOut, uint256 amountIn)
        external
        view
        returns (uint256 fillableAmountIn, uint256 amountOut);
    function poolCodeVersion() external pure returns (uint32);
    /// A pool's compliance hook, the actions it screens and its type, as a pool of code version 5
    /// answers them: three words.
    function complianceConfig() external view returns (address hook, uint8 mask, uint8 hookType);
    /// The hooks a pool runs behind each of its fills, four at most.
    function safetyHooks() external view returns (address[] memory hooks);
    /// How many tokens a pool of code version 5 has.
    function tokenCount() external view returns (uint256);
    /// How many lenders it has: their ids run from 0.
    function venueCount() external view returns (uint256);
    /// One of them: ten words. Its collateral and what it lends are indices of the pool's
    /// tokens, and an id past the count reverts.
    function venueInfo(uint8 id)
        external
        view
        returns (
            address account,
            uint8 pairId,
            uint8 collIdx,
            uint8 debtIdx,
            uint8 kind,
            uint8 flags,
            uint32 capabilities,
            uint8 badDebtMarker,
            uint128 debtCap,
            uint64 pinLtvWad
        );
    /// The most a pool of code version 5 pays of one token out of its own balance now, and the
    /// most it takes of the other (0 for no limit). `sidePair` names the side: bit 0 set where the
    /// base comes in, and from bits 8 and 12 the places of the base and the quote among the
    /// pool's tokens.
    function laneStateOf(uint256 sidePair) external view returns (uint256 room, uint256 maxIn);
    /// What a pool of code version 5 holds of its token at index `token`, and the floor of that it
    /// keeps idle. Its swap pays a fill from the rest before it asks a lender, also where its
    /// direct lane is shut and `laneStateOf` gives no room.
    function custodyOf(uint8 token) external view returns (uint128 custody, uint128 idleFloor);
    /// The front's tip-taking quote of one listing, the one the door's `quote` asks: with bit 253
    /// of `tip` set, where the plan takes the credit route, the route's planned output tagged with
    /// bit 255, else the custody answer untagged.
    function quoteFrom(
        address tokenIn,
        address tokenOut,
        uint256 amountIn,
        uint24 listing,
        uint256 tip,
        address taker
    ) external view returns (uint256 amountOut);
    /// How long a price lane holds a print a post replaced, on the fronts' clock, ms.
    function HOLD_MS() external view returns (uint256);
}

/// One side of a door as sampled: the sizes asked, each with the door's output or `None` where
/// it refused the size.
pub(super) type Samples = Vec<(U256, Option<U256>)>;

/// Contracts whose calls passed the node's gas on their own, the front with the listing its plans
/// were of.
type CallsOutOfGas = BTreeSet<(Address, Option<u32>)>;

/// Per-rung step resolution from `swapSteps` keyed by input size.
pub(super) type RungGasMap = BTreeMap<U256, RungGas>;

/// By door and side (the bid where `true`), what its last read left for the next.
type KeptSides = BTreeMap<(Address, bool), KeptSide>;

/// What a side's last read left for the next ([`DoorsReader::keep`]).
#[derive(Debug, Clone, Default)]
pub(super) struct KeptSide {
    /// The gaps of its ladder ([`Ladder::gaps`]) and its end, which the next read narrows.
    gaps: Vec<(U256, U256)>,
    /// The least and the largest size of each run of neighbouring sizes that filled by one path in
    /// the same lender steps, and whether by the route.
    runs: Vec<(U256, U256, bool)>,
    /// How far its route went; `None` where it is to be searched again ([`DoorsReader::reaches`]).
    reach: Option<Reach>,
    /// Until when the sizes that decide stand for the others ([`SideAsk`]); `None` where every
    /// size is to be asked.
    pub(super) until: Option<Instant>,
    /// Whether two lenders of its pair lent at the last read.
    two_lend: bool,
}

/// One side's sizes and which calls ask them.
///
/// A size's price does not fall as time passes: the front's walk reads no clock, and what a maker
/// or a pool has left only refills. A size can be refused later, where interest grows or a
/// lender's price gets old, and of neighbouring sizes that fill in the same steps at the same
/// lender the least or the largest is refused first. So at the later moments of a side's life only
/// the ends of each such run are asked, and every size the last read left in no run. `swapSteps`
/// is asked at those alone, at every moment: a size between takes the steps of both its
/// neighbours. So is a credit listing's `quote`: the front's plan, asked at every size at the
/// read's first moment, walks the same price, and the pool pays all of that or refuses the size.
/// Between two sizes that fill the plan's price stands. Where two lenders of a pair lend, the pool
/// can refuse a size between two that it fills: there plan and `swapSteps`, which says so, are
/// asked at every size and moment. Where an answer differs from what that rests on
/// ([`SideAsk::settled`], [`SideAsk::planned`]), every size is asked everything in one
/// more request, and so is every size of a side read for the first time, or not for
/// [`EVERY_SIZE`], or that this doesn't hold for ([`PoolQuotePlan::settles`]).
#[derive(Debug, Clone)]
struct SideAsk {
    /// In increasing size. Each is asked at the read's first moment: a credit listing's of the
    /// front's plan, any other's of the door's `quote`.
    sizes: Vec<U256>,
    /// The places of those that a credit listing's `quote` is asked at.
    ends: Vec<usize>,
    /// The places of those asked at the later moments too.
    later: Vec<usize>,
    /// The places among them of those asked for their lender steps.
    stepped: Vec<usize>,
    /// Whether every size is asked everything.
    whole: bool,
}

/// A side's samples with what their calls cost, at one moment or over several.
type ClassifiedSamples = Vec<(U256, Option<ClassifiedSample>)>;

impl SideAsk {
    /// Every one of `sizes` asked everything.
    fn whole(sizes: Vec<U256>) -> Self {
        let all: Vec<_> = (0..sizes.len()).collect();
        Self { sizes, ends: all.clone(), later: all.clone(), stepped: all, whole: true }
    }

    /// `sizes` asked as the last read's `runs` let them. Where `two_lend`, plan and steps at each.
    fn by_runs(sizes: Vec<U256>, runs: &[(U256, U256, bool)], two_lend: bool) -> Self {
        let within: Vec<_> = sizes
            .iter()
            .map(|size| {
                runs.iter()
                    .position(|(low, high, _)| low <= size && size <= high)
            })
            .collect();
        let ends: Vec<_> = (0..sizes.len())
            .filter(|&k| {
                within[k].is_none() ||
                    k == 0 ||
                    within[k - 1] != within[k] ||
                    within.get(k + 1) != Some(&within[k])
            })
            .collect();
        if two_lend {
            return Self { ends, whole: false, ..Self::whole(sizes) };
        }
        let stepped = ends
            .iter()
            .copied()
            .filter(|&k| within[k].is_none_or(|run| runs[run].2))
            .collect();
        Self { sizes, later: ends.clone(), ends, stepped, whole: false }
    }

    /// The calls of the first moment and of a later one, for side `bid` of `door`: the door's
    /// `quote`, then on a credit listing the front's plan at each size
    /// ([`DoorsReader::plan_quotes`]), then the pool's `swapSteps` where it answers one.
    fn calls(&self, reader: &DoorsReader, door: &OpenDoor, bid: bool) -> [Vec<Call3>; 2] {
        let at = |places: &[usize]| -> Vec<U256> {
            places
                .iter()
                .map(|&k| self.sizes[k])
                .collect()
        };
        let (ends, later, stepped) = (at(&self.ends), at(&self.later), at(&self.stepped));
        let asked = |sizes: &[U256]| {
            let mut calls = quote_calls(door, bid, if door.credit { &ends } else { sizes });
            if door.credit {
                calls.extend(reader.plan_quotes(door, bid, sizes));
                if door.step_mode.uses_step_plans() {
                    calls.extend(step_calls(door, bid, &stepped));
                }
            }
            calls
        };
        [asked(&self.sizes), asked(&later)]
    }

    /// The `answers` to the calls of the first moment, one sample a size, or where `later` to a
    /// later one's, one a place asked then.
    fn classified(
        &self,
        answers: &[Call3Result],
        later: bool,
        door: &OpenDoor,
        pool: Option<&PoolQuotePlan>,
        bid: bool,
    ) -> ClassifiedSamples {
        let places: Vec<_> =
            if later { self.later.clone() } else { (0..self.sizes.len()).collect() };
        let sizes: Vec<_> = places
            .iter()
            .map(|&k| self.sizes[k])
            .collect();
        let quoted = if door.credit { &self.ends } else { &places };
        let (quotes, rest) = answers.split_at(quoted.len().min(answers.len()));
        let (plans, step_answers) = rest.split_at(sizes.len().min(rest.len()));
        let plans = door.credit.then_some(plans);
        // One answer a size, of those to the calls at the places `asked`.
        let by_size = |asked: &[usize], answers| {
            let mut by_size = vec![Asked::Not; sizes.len()];
            for (i, k) in asked.iter().enumerate() {
                if let Ok(place) = places.binary_search(k) {
                    by_size[place] = Asked::Answered(<[Call3Result]>::get(answers, i));
                }
            }
            by_size
        };
        let quotes = by_size(quoted, quotes);
        let steps = (door.credit && door.step_mode.uses_step_plans())
            .then(|| by_size(&self.stepped, step_answers));
        classify(&sizes, &quotes, plans, steps.as_deref(), door.side_cap(bid), pool, bid)
    }

    /// Whether the front's plan names what the door quotes at every size that both were asked in
    /// the first moment's `answers`, so that it stands for the door at the others. True on a
    /// listing without a credit mode, whose every size the door quotes.
    fn planned(&self, answers: &[Call3Result], door: &OpenDoor) -> bool {
        let (quotes, plans) = answers.split_at(self.ends.len().min(answers.len()));
        !door.credit ||
            self.ends
                .iter()
                .zip(quotes)
                .all(|(&k, quote)| {
                    quoted(quote).is_none_or(|output| {
                        plans
                            .get(k)
                            .and_then(planned)
                            .is_some_and(|(plan, _)| plan == output)
                    })
                })
    }

    /// Whether the samples of the `first` moment, with those of each `later` one, say of every size
    /// what asking it everything would. Gives each size not asked for its steps those of the sizes
    /// around it.
    fn settled<'a>(
        &self,
        first: &mut [(U256, Option<ClassifiedSample>)],
        mut later: impl Iterator<Item = &'a ClassifiedSamples>,
        steps: bool,
    ) -> bool {
        // The steps of the size below, and the places since it that wait for the same above.
        let (mut below, mut waiting) = (None, Vec::new());
        for k in 0..first.len() {
            let routed = first[k]
                .1
                .filter(|sample| steps && sample.path == FillPath::Route);
            let class = routed.and_then(|sample| sample.step_class);
            if routed.is_some() && class.is_none() {
                waiting.push(k);
                if below.is_none() {
                    return false;
                }
                continue;
            }
            if !waiting.is_empty() && class != below {
                return false;
            }
            for place in waiting.drain(..) {
                if let Some(sample) = &mut first[place].1 {
                    sample.step_class = class;
                }
            }
            below = class;
        }
        if !waiting.is_empty() {
            return false;
        }
        let paid = |k: usize| {
            first
                .get(k)
                .and_then(|(_, sample)| *sample)
                .map(|sample| (sample.path, sample.step_class))
        };
        let ends_asked = (0..first.len()).all(|k| {
            let inside = k > 0 && paid(k - 1) == paid(k) && paid(k + 1) == paid(k);
            paid(k).is_none() || inside || self.ends.binary_search(&k).is_ok()
        });
        ends_asked &&
            later.all(|later| {
                later.len() == self.later.len() &&
                    self.later
                        .iter()
                        .zip(later)
                        .all(|(&k, (_, there))| match (first[k].1, there) {
                            (None, _) => true,
                            (Some(_), None) => false,
                            (Some(here), Some(there)) => {
                                here.path == there.path &&
                                    here.step_class == there.step_class &&
                                    here.output <= there.output
                            }
                        })
            })
    }
}

/// One side's ask, and how far its route reaches.
#[derive(Debug, Clone)]
struct AskedSide {
    ask: SideAsk,
    reach: Reach,
}

/// One door as a read sampled it, and what it leaves for the next.
struct SampledDoor {
    door: OpenDoor,
    asks: [AskedSide; 2],
    read: DoorRead,
    /// Whether each side's answers bear out what a [`SideAsk`] rests on ([`SideAsk::settled`]).
    settled: [bool; 2],
    /// Whether two lenders of its pair lend.
    two_lend: bool,
}

/// What the door's `quote` or the pool's `swapSteps` said of a size, `None` where it was asked and
/// nothing came.
#[derive(Debug, Clone, Copy)]
enum Asked<'a> {
    Not,
    Answered(Option<&'a Call3Result>),
}

/// How long the sizes that decide may stand for a side's others ([`SideAsk`]).
const EVERY_SIZE: Duration = Duration::from_secs(10);

/// A credit listing's read: the least size of each side its credit route fills, its charge,
/// optional per-rung gas resolved from `swapSteps`, and what its pool holds of the two tokens.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct CreditRead {
    /// The least bid size whose sample the credit route fills: every sample kept at or above it
    /// routes, and every one below it fills inside the pool's custody. `None` where no bid sample
    /// routes.
    pub bid_route_from: Option<U256>,
    /// The same for the ask.
    pub ask_route_from: Option<U256>,
    /// What a fill through it is charged where the pool's own tokens cover it.
    pub own_route_gas: u64,
    /// The same where they don't, by the lenders it may draw on ([`routable`]). `None` where none
    /// is quoted.
    pub route_gas: Option<u64>,
    /// What the pool holds of the quote token, which the bid pays, over its idle floor ([`held`]).
    pub bid_held: U256,
    /// The same of the base token, which the ask pays.
    pub ask_held: U256,
    /// Per-rung `(gas, StepGasClass)` resolved from `swapSteps` when the pool answers `swapSteps`
    /// (`bit 255 == 1`); `None` on legacy pools without `swapSteps`.
    pub bid_rung_gas: Option<RungGasMap>,
    /// The same for the ask.
    pub ask_rung_gas: Option<RungGasMap>,
    /// Whether the pool may refuse a size between two that it fills ([`StepsLenderScan::holes`]).
    pub holes: bool,
}

/// One door's answers.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct DoorRead {
    pub listing: u32,
    pub door: Address,
    /// The pool the listing fills from.
    pub pool: Address,
    pub base: Address,
    pub quote: Address,
    /// Selling base for quote, in increasing size: at each, the least the door quoted at the read
    /// and later in the side's life (see [`DoorsReader::sample`]).
    pub bid: Samples,
    /// Selling quote for base, in increasing size, as the bid.
    pub ask: Samples,
    /// Whether the bid's samples hold for its life (`bid_until_ms`): false where the read could
    /// not show what the door quotes later in it, on a listing that reads a price print.
    pub bid_holds: bool,
    /// The same for the ask.
    pub ask_holds: bool,
    /// The end of the bid's own life on the front's clock, ms: the book's life's end, or sooner
    /// where the listing's word, or the print the bid reads, runs out within it, one past the last
    /// block it lives at.
    pub bid_until_ms: u64,
    /// The same for the ask.
    pub ask_until_ms: u64,
    /// The listing's taker tip cap, wei per gas above the base fee; `None` where it has none.
    pub tip_cap_wei: Option<U256>,
    /// What a fill by the pool's direct lane is charged.
    pub direct_gas: u64,
    /// What one swap adds to a transaction's gas limit, by the dearest its pool can make of it.
    pub gas_limit_addition: u64,
    /// On a listing with a credit mode, which sizes its credit route fills; `None` on any other
    /// listing.
    pub credit: Option<CreditRead>,
    /// On a listing that reads no price print and has no credit mode, the front's walk of the
    /// bid, which the state quotes between the samples where it pays every one of them; `None` on
    /// any other listing.
    pub bid_walk: Option<SideWalk>,
    /// The same of the ask.
    pub ask_walk: Option<SideWalk>,
    /// On a chain whose builders land makers' updates, the block the door was sampled for, at the
    /// first time it was sampled at, as its block override set it, and the state override of every
    /// listing that read took from the state maps. Each pool's doors were asked under their own
    /// listings' part of it.
    pub priced: Option<Arc<PricedBlock>>,
    /// On such a chain, what the door's book stands by once that block is made.
    pub stands_by: Option<StandsBy>,
    /// On any other chain, what a poll looks at before it asks the door anew.
    pub watch: DoorWatch,
}

/// Everything one read returned, at one block.
#[derive(Debug, Clone)]
pub(super) struct DoorsRead {
    pub block_number: u64,
    pub timestamp: u64,
    /// The end of the book's life on the front's clock, ms: the samples hold at every block
    /// before it.
    pub until_ms: u64,
    /// How far the front's clock runs ahead of the wall clock, ms: from the poll's start on the
    /// wall clock to the book's life's start on the front's, zero where the front's lags.
    pub lead_ms: u64,
    pub doors: Vec<DoorRead>,
    /// Whether each side's life counts from the blocks it was sampled at ([`NextMoments`]), a
    /// builder chain's next block and, where its listing carries, the one after: every side
    /// quoting is then served only until its own life's end less the landing allowance, and
    /// `until_ms` is the latest of those lives.
    pub block_lives: bool,
    /// How the read ended, as its poll is counted where it publishes.
    pub outcome: PollOutcome,
    /// The milliseconds of the head the sides are timed from, on a chain whose builders land
    /// makers' updates (its second's start on Ethereum): a wall clock reading earlier at the
    /// poll's end is behind the chain's.
    pub head_ms: Option<u64>,
}

/// How long a read's books must hold: from the later of `from_ms` (Unix ms, the wall clock when
/// the poll started) and the read block's time on the front's clock, `for_ms` more. A read whose
/// block's second is more than `max_lag_secs` behind `from_ms`'s fails at its first request. A
/// side whose print lapses within that life is served for a shorter one, ending with its print,
/// where that leaves at least `min_side_ms` after the life's start (see [`DoorsReader::sample`]).
#[derive(Debug, Clone, Copy)]
pub(super) struct Hold {
    pub from_ms: u64,
    pub for_ms: u64,
    pub max_lag_secs: u64,
    pub min_side_ms: u64,
}

/// A listing the front has reserved, and where its door would be.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Listing {
    id: u32,
    /// The hash of the front's whole `doorView` answer for it, every word of it: the listing's
    /// pool, flags, word, depths and ticket among them, read or not (see [`SampledOn`]).
    view: B256,
    /// The same of what it is bound to and set to alone, its flags (live, refused by its controls,
    /// frozen, paused) among them: that answer without its word, ticket, depths and last fills.
    settings: B256,
    token0: Address,
    token1: Address,
    door: Address,
    /// The first millisecond, on the front's clock, at which its standing word fills nothing.
    runs_out_ms: u64,
    tip_cap_wei: Option<U256>,
    /// The desk id bound to it, 0 for none: `doorView`'s `desk`.
    desk: u32,
    /// That desk's contract, its maker's.
    desk_contract: Address,
    /// Its pair's word index in its desk contract: `doorView`'s `wordIndex`.
    word_index: u8,
    /// The places of its base and its quote among its pool's tokens, `doorView`'s `baseIndex` and
    /// `quoteIndex`: 0 is the pool's asset.
    indices: (u8, u8),
    /// Whether it has a credit mode.
    credit: bool,
    /// The pool whose custody pays its fills: `doorView`'s `pool`.
    pool: Address,
    /// The quote the head holds: its standing word and the high half in `doorView`'s first depth
    /// word.
    quote: Quote,
    /// Its pair's word, whose board and price units its walk counts in.
    pair_word: U256,
    /// Its step base, ppm: the unit of every step its quotes sign.
    step_ppm: u64,
}

impl Listing {
    fn read_apart(&self) -> ReadApart {
        (self.pool, self.credit.then_some(self.id))
    }
}

/// What a poll reads by requests of their own (see [`DoorsReader::by_pool`]): the doors of a pool,
/// and that of a listing of it that borrows, named by its id.
type ReadApart = (Address, Option<u32>);

/// One side of an open door: what it fills now and the front's walk of it.
#[derive(Debug, Clone, Copy, Default)]
struct OpenSide {
    /// The most it fills; zero where it fills nothing.
    fillable: U256,
    /// What it pays for that.
    fillable_out: U256,
    /// On a credit listing, the most its pool pays on it out of its own balance, past which the
    /// route fills; zero where the pool did not answer.
    own_out: U256,
    /// The input that read asked for (see [`probe`]).
    probe: U256,
    /// The front's walk of it from where its board word stands, on the quote the block read
    /// fills: at no fence, so a listing reading a print may fill less. `None` where the board word
    /// is unread or the listing's step base or price is none the front fills.
    walk: Option<SideWalk>,
}

/// The largest of a credit listing's first asks its door answered on one side, and what it pays
/// for it (see [`DoorsReader::reaches`]): zero where it answered none, or the side is not asked.
#[derive(Debug, Clone, Copy, Default)]
struct Reach {
    size: U256,
    output: U256,
    /// The next size asked above it, which the door refused; zero where it answered the largest.
    refused: U256,
    /// Exact Step-1/Step-2 input boundary (`step1BoundIn`) reported by `swapSteps`, or zero when
    /// `swapSteps` is inactive or no Step 2 boundary applies.
    step1_bound_in: U256,
    /// Whether it is the last read's: the largest size that one quoted by the route and the next
    /// that was refused.
    kept: bool,
}

/// A door that answered as one of the front's, with the most each side fills.
#[expect(clippy::struct_excessive_bools, reason = "one flag per fact read of its listing")]
#[derive(Debug, Clone, Copy)]
struct OpenDoor {
    listing: u32,
    door: Address,
    base: Address,
    quote: Address,
    /// The first millisecond, on the front's clock, at which its word has run out.
    runs_out_ms: u64,
    /// The base in.
    bid: OpenSide,
    /// The quote in.
    ask: OpenSide,
    /// Whether the listing reads a price print: its fence kind PRINT or SESSION.
    prints: bool,
    /// Where it reads a print from a guarded source, that source's price lane, which prices a
    /// fill's side at the worst of the prints it holds.
    guarded_lane: Option<Address>,
    /// The places of its base and its quote among its pool's tokens: 0 is the pool's asset.
    indices: (u8, u8),
    /// The least fill, of the quote token: the bid's output or the ask's input.
    min_fill: U256,
    tip_cap_wei: Option<U256>,
    /// Whether its word may fill in the block after its landing: the listing's carry life (its
    /// settings word's bits 230-231) is set and its fence kind is not NONE. The word's own carry
    /// is the maker's, which the door's answer in that block shows.
    carries: bool,
    /// Whether it has a credit mode: its sizes are then classified by the path the front's plan
    /// takes.
    credit: bool,
    /// Whether a token of its pair is a tokenized stock ([`PAIR_ASSET_BIT`]).
    stock: bool,
    /// How this credit listing's pool answered `swapSteps(tokenIn, tokenOut, 0)`.
    step_mode: SwapStepsMode,
    /// How many lenders this credit listing's pool has, `None` where its count did not answer
    /// whole.
    lenders: Option<u8>,
    /// The router this credit listing's lenders sit at, `None` where the pool named none.
    router: Option<Address>,
    /// The pool whose custody pays its fills: its views are asked beside the door's samples
    /// ([`pool_views`]), and the book names it in `pool_address`.
    pool: Address,
}

impl OpenDoor {
    /// The walk the state may quote side `bid` by: on a listing that reads no print, whose levels
    /// no fence clamps, and has no credit mode, whose route may take over at any size.
    fn exact_walk(&self, bid: bool) -> Option<SideWalk> {
        let side = if bid { &self.bid } else { &self.ask };
        side.walk
            .filter(|_| !self.prints && !self.credit)
    }

    /// What a look asks for this door once it is read, from its pool's answers to its `views`
    /// ([`pool_views`]) and the samples of its two sides: of each lender, what the largest of them
    /// pays past the pool's own tokens. A loan or a pledge freed pays it, as the lender's loan is
    /// of the token paid or its pledge is.
    fn watch(&self, views: &[Call3Result], [bid, ask]: [&Samples; 2]) -> DoorWatch {
        let [bid_held, ask_held] = held(views);
        let past = |samples: &Samples, held: U256| {
            let most = samples
                .iter()
                .filter_map(|&(_, output)| output)
                .max();
            most.unwrap_or_default()
                .saturating_sub(held)
        };
        let (base, quote) = self.indices;
        let needs = [(quote, past(bid, bid_held)), (base, past(ask, ask_held))];
        let need = |token: u8| {
            needs
                .iter()
                .find(|(paid, _)| *paid == token)
                .map(|&(_, need)| need)
        };
        let lenders = (0..)
            .zip(lenders_of(views, self.lenders.unwrap_or_default()))
            .filter_map(|(id, lender)| {
                let lender = lender.filter(open)?;
                Some((id, [need(lender.debtIdx)?, need(lender.collIdx)?]))
            })
            .collect();
        DoorWatch { prints: self.prints, router: self.router, lenders }
    }

    /// The capability header of side `bid` when `swapSteps` is active on this pool.
    fn side_cap(&self, bid: bool) -> Option<StepCapability> {
        match self.step_mode {
            SwapStepsMode::Enabled { bid: b, ask: a } => {
                if bid {
                    b
                } else {
                    a
                }
            }
            SwapStepsMode::Legacy => None,
        }
    }
}

/// A block an `eth_call` runs at under a block override: its number and time, and the front's
/// clock there, ms, and whether that reads the block's own milliseconds (`exact`) rather than the
/// start of its second; and, where the clock there reads a millisecond source whose sub-second
/// the call must set, that sub-second ([`SubSecond`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct At {
    pub number: u64,
    pub time: u64,
    pub ms: u64,
    pub exact: bool,
    pub sub: Option<SubSecond>,
}

impl At {
    /// The block override's `prevRandao`, where the clock there reads BNB Chain's millisecond
    /// precompile: the block's sub-second as the whole word, which the node takes as the block's
    /// millisecond remainder and the precompile then answers (see [`MS_PRECOMPILE`]).
    fn prev_randao(&self) -> Option<B256> {
        match self.sub {
            Some(SubSecond::Precompile(sub)) => Some(B256::from(U256::from(sub))),
            Some(SubSecond::BaseTime(_)) | None => None,
        }
    }
}

/// The sub-second, ms, a call under a block override sets for the front's millisecond source at
/// that block, which no block override's number and time move.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum SubSecond {
    /// The sub-second BaseTime stores, set with a state override (see [`state_override`]).
    BaseTime(u64),
    /// The sub-second BNB Chain's millisecond precompile answers, set with the block override's
    /// `prevRandao` (see [`At::prev_randao`]).
    Precompile(u64),
}

/// The overriding fields of an `eth_call`'s block override, as nodes take them: `prevRandao`
/// only where the block's clock reads BNB Chain's millisecond precompile.
#[derive(Debug, Clone, Serialize)]
struct BlockOverride {
    number: U64,
    time: U64,
    #[serde(rename = "prevRandao", skip_serializing_if = "Option::is_none")]
    prev_randao: Option<B256>,
}

/// The front's clock at the read's block, as `PropAMMClock.read` reads it, and at the blocks after
/// it. In mode 2 it counts 200 ms a block from its anchor where that lands in the block's second;
/// otherwise, and in mode 1, it reads the BaseTime predeploy where that answers within the block's
/// second; otherwise, and in mode 0, the start of the block's second, to which the age clock adds
/// the front's slack.
///
/// In mode 3 on BNB Chain it reads the millisecond precompile where that answers within the
/// block's second, as it does on mainnet, and a builder chain's next block is then read at the
/// head's milliseconds and the chain's block time ([`Self::at_ms`]), the precompile's sub-second
/// set by the block override ([`SubSecond::Precompile`]).
///
/// The blocks after the read are those the chain makes: on a counted clock one every 200 ms, the
/// count staying in each block's second. Where the clock reads its millisecond source instead, one
/// every 200 ms as well, from the source's reading at the read's block: Base makes a block every
/// 200 ms whatever the front counts, and BaseTime only stores whole 200 ms of a second. BaseTime
/// answers the block's second plus the sub-second it stores, which the chain writes each block and
/// a block override does not move, so each override also sets BaseTime's stored sub-second to its
/// block's own with a state override. Where neither the count nor the source lands in the block's
/// second, one block a second, read at the start of each.
///
/// On each of those clocks a later block never reads earlier. In mode 2 with the count off the
/// source's reading by less than a second, the front reads the count in the blocks where it lands
/// in the block's second and the source in the others, so its clock can step back within a second
/// ([`Self::may_step_back`]). That clock is not modelled: a front whose clock can step back is
/// not served.
#[derive(Debug, Clone, Copy)]
pub(super) struct FrontClock {
    mode: u64,
    block0: u64,
    ms0: u64,
    pub(super) number: u64,
    pub(super) timestamp: u64,
    ms: u64,
    exact: bool,
    /// Whether the read's milliseconds are counted from its block number.
    counted: bool,
    /// How far into the block's second the millisecond source read at the read's block, ms;
    /// `None` where it did not answer within that second.
    source_sub_ms: Option<u64>,
}

impl FrontClock {
    /// The clock at block `number` of time `timestamp`, where the front's millisecond source
    /// ([`Self::source`]) answered `source_ms`.
    pub(super) fn new(
        timing: &Timing,
        number: u64,
        timestamp: u64,
        source_ms: Option<u64>,
    ) -> Self {
        let mut clock = Self {
            mode: timing.clockMode.saturating_to(),
            block0: timing.clockBlock.saturating_to(),
            ms0: timing.clockMs.saturating_to(),
            number,
            timestamp,
            ms: 0,
            exact: false,
            counted: false,
            source_sub_ms: source_ms
                .and_then(|ms| ms.checked_sub(timestamp.saturating_mul(1000)))
                .filter(|sub| *sub < 1000),
        };
        (clock.ms, clock.exact) = clock.reads(number, timestamp, source_ms);
        clock.counted = clock.counted_ms(number) == Some(clock.ms) && clock.exact;
        clock
    }

    /// The clock at a later block `number` of time `timestamp` on a front reading the block's
    /// second: a builder chain's next block, which the read samples under overrides.
    pub(super) fn at_block(&self, number: u64, timestamp: u64) -> Self {
        let mut clock = Self { number, timestamp, source_sub_ms: None, counted: false, ..*self };
        (clock.ms, clock.exact) = clock.reads(number, timestamp, None);
        clock
    }

    /// The clock at a later block `number` whose millisecond source answers `ms`, the block's own
    /// milliseconds, its time being their second: a builder chain's next block on a front that
    /// reads BNB Chain's millisecond precompile ([`Self::reads_precompile`]), which the read
    /// samples under a block override setting the precompile's sub-second there.
    pub(super) fn at_ms(&self, number: u64, ms: u64) -> Self {
        let timestamp = ms / 1000;
        let mut clock = Self { number, timestamp, source_sub_ms: None, counted: false, ..*self };
        (clock.ms, clock.exact) = clock.reads(number, timestamp, Some(ms));
        clock
    }

    /// Whether the clock reads BNB Chain's millisecond precompile at its block: mode 3, where the
    /// precompile answered within the block's second.
    pub(super) fn reads_precompile(&self) -> bool {
        self.exact && self.source() == Some(MS_PRECOMPILE)
    }

    /// The contract the front's clock reads milliseconds from, where its mode reads one.
    pub(super) fn source(&self) -> Option<Address> {
        match self.mode {
            CLOCK_SEAL => None,
            CLOCK_PRECOMPILE => Some(MS_PRECOMPILE),
            _ => Some(BASE_TIME),
        }
    }

    /// Milliseconds counted from the anchor at block `number`, in the block-count mode.
    fn counted_ms(&self, number: u64) -> Option<u64> {
        (self.mode == CLOCK_BLOCKS && number >= self.block0).then(|| {
            self.ms0
                .saturating_add((number - self.block0).saturating_mul(BLOCK_MS))
        })
    }

    /// What `PropAMMClock.read` answers at block `number` of time `time`, where the millisecond
    /// source answers `source_ms`: the clock, ms, and whether it is the block's own.
    pub(super) fn reads(&self, number: u64, time: u64, source_ms: Option<u64>) -> (u64, bool) {
        if self.mode != CLOCK_SEAL {
            if let Some(ms) = self
                .counted_ms(number)
                .filter(|ms| ms / 1000 == time)
            {
                return (ms, true);
            }
            if let Some(ms) = source_ms.filter(|ms| ms / 1000 == time) {
                return (ms, true);
            }
        }
        (time.saturating_mul(1000), false)
    }

    /// The front's clock at the read's block, ms.
    #[cfg(test)]
    pub(super) fn ms(&self) -> u64 {
        self.ms
    }

    /// The read's block: where the clock reads BNB Chain's millisecond precompile, with its
    /// sub-second, which a call under a block override sets.
    fn read_at(&self) -> At {
        At {
            number: self.number,
            time: self.timestamp,
            ms: self.ms,
            exact: self.exact,
            sub: self
                .reads_precompile()
                .then_some(SubSecond::Precompile(self.ms % 1000)),
        }
    }

    /// The source's reading at the read's block, ms, where the clock steps on it: where it does
    /// not count blocks and the source answered within the block's second.
    fn stepped_source_ms(&self) -> Option<u64> {
        if self.counted || self.mode == CLOCK_SEAL {
            return None;
        }
        self.source_sub_ms
            .map(|sub| self.timestamp.saturating_mul(1000) + sub)
    }

    /// Whether the front's clock may read earlier at a later block: in its block-count mode, with
    /// the count off the millisecond source's reading by less than a second, it reads the count in
    /// the blocks where that lands in the block's second and the source in the others. On Base the
    /// count sits on BaseTime's reading, and a block cadence other than 200 ms after the anchor
    /// would move it off; a front whose clock may step back is not served.
    fn may_step_back(&self) -> bool {
        let (Some(count), Some(sub)) = (self.counted_ms(self.number), self.source_sub_ms) else {
            return false;
        };
        (1..1000).contains(&count.abs_diff(self.timestamp.saturating_mul(1000) + sub))
    }

    /// The last block at or before `target_ms` on the front's clock, and no earlier than the
    /// read's, as a block override.
    pub(super) fn at_or_before(&self, target_ms: u64) -> At {
        if self.counted {
            let blocks = target_ms.saturating_sub(self.ms) / BLOCK_MS;
            let ms = self.ms + blocks * BLOCK_MS;
            return At { number: self.number + blocks, time: ms / 1000, ms, exact: true, sub: None };
        }
        if let Some(source0) = self.stepped_source_ms() {
            // A block every 200 ms from the source's reading, BaseTime set to each block's own.
            let base_time = self.source() == Some(BASE_TIME);
            for blocks in (1..=target_ms.saturating_sub(source0) / BLOCK_MS).rev() {
                let source_ms = source0 + blocks * BLOCK_MS;
                let (number, time) = (self.number + blocks, source_ms / 1000);
                let (ms, exact) = self.reads(number, time, Some(source_ms));
                if ms <= target_ms {
                    let sub = base_time.then_some(SubSecond::BaseTime(source_ms % 1000));
                    return At { number, time, ms, exact, sub };
                }
            }
            return self.read_at();
        }
        let mut time = target_ms / 1000;
        while time > self.timestamp {
            let number = self.number + (time - self.timestamp);
            let (ms, exact) = self.reads(number, time, None);
            if ms <= target_ms {
                return At { number, time, ms, exact, sub: None };
            }
            time -= 1;
        }
        self.read_at()
    }

    /// The first block whose clock reads at or after `target_ms`, where it is later than the
    /// read's: the chain makes one every [`Self::step_ms`].
    pub(super) fn first_from(&self, target_ms: u64) -> Option<At> {
        let at = self.at_or_before(target_ms.saturating_add(self.step_ms() - 1));
        (at.number > self.number && at.ms >= target_ms).then_some(at)
    }

    /// How far apart the blocks after the read are on the front's clock: 200 ms where it counts
    /// them or steps on its millisecond source, a second where it reads the start of each.
    fn step_ms(&self) -> u64 {
        if self.counted || self.stepped_source_ms().is_some() {
            BLOCK_MS
        } else {
            1000
        }
    }

    /// The last block of each second of a book's life ending at `until_ms`, as
    /// [`Self::at_or_before`] picks them: those after the read's block and before the life's
    /// last, which the read and the life's end sample already.
    pub(super) fn seconds_until(&self, until_ms: u64) -> Vec<At> {
        let last_ms = until_ms.saturating_sub(1);
        let until = self.at_or_before(last_ms);
        let mut blocks: Vec<At> = Vec::new();
        for second in self.ms / 1000..=last_ms / 1000 {
            let at = self.at_or_before(
                second
                    .saturating_mul(1000)
                    .saturating_add(999)
                    .min(last_ms),
            );
            if at.number > self.number && at != until && blocks.last() != Some(&at) {
                blocks.push(at);
            }
        }
        blocks
    }

    /// Every block after `from` and before `to`, as [`Self::at_or_before`] picks them.
    fn blocks_between(&self, from: &At, to: &At) -> Vec<At> {
        let step = self.step_ms();
        let mut blocks: Vec<At> = Vec::new();
        let mut target = from.ms.saturating_add(step);
        while target < to.ms {
            let at = self.at_or_before(target);
            if at.number > from.number && at.number < to.number && blocks.last() != Some(&at) {
                blocks.push(at);
            }
            target = target.saturating_add(step);
        }
        blocks
    }

    /// The blocks after the read's at which a print a post replaced at or before the read may still
    /// be held, `hold_ms` on the front's clock, and the first past that, at which the side prices
    /// without it, as [`Self::at_or_before`] picks them and through `until` at the latest.
    pub(super) fn blocks_held(&self, hold_ms: u64, until: &At) -> Vec<At> {
        if hold_ms == 0 || until.number <= self.number {
            return Vec::new();
        }
        let end = self
            .first_from(self.ms.saturating_add(hold_ms))
            .filter(|end| end.ms <= until.ms)
            .unwrap_or(*until);
        let mut blocks = self.blocks_between(&self.read_at(), &end);
        blocks.push(end);
        blocks
    }
}

/// The requests of one read, in JSON-RPC batches of at most [`REQUESTS_PER_BATCH`], and those that
/// run a listing's lenders in batches of their own ([`Parts`]).
struct Batches<'a> {
    client: ClientRef<'a>,
    full: Vec<BatchRequest<'a>>,
    open: BatchRequest<'a>,
    asked: usize,
    parts: Vec<BatchRequest<'a>>,
    asked_in_parts: usize,
}

impl<'a> Batches<'a> {
    fn new(client: ClientRef<'a>) -> Self {
        Self {
            client,
            full: Vec::new(),
            open: BatchRequest::new(client),
            asked: 0,
            parts: Vec::new(),
            asked_in_parts: 0,
        }
    }

    /// The batch one more request is added to: a new one where the last is full.
    fn for_one_more(&mut self) -> &mut BatchRequest<'a> {
        if self.asked > 0 &&
            self.asked
                .is_multiple_of(REQUESTS_PER_BATCH)
        {
            let full = std::mem::replace(&mut self.open, BatchRequest::new(self.client));
            self.full.push(full);
        }
        self.asked += 1;
        &mut self.open
    }

    /// The batch one more `eth_call` of `parts` is added to: a new one where the last holds as many
    /// as one may.
    fn for_one_more_of(&mut self, parts: Parts) -> &mut BatchRequest<'a> {
        if self
            .asked_in_parts
            .is_multiple_of(parts.per_request)
        {
            self.parts
                .push(BatchRequest::new(self.client));
        }
        self.asked_in_parts += 1;
        let last = self.parts.len() - 1;
        &mut self.parts[last]
    }

    /// Sends them all at once, each an HTTP request of its own: none where nothing was asked.
    async fn send(self) -> Result<(), TransportError> {
        let open = (self.asked > 0).then_some(self.open);
        let batches = self
            .full
            .into_iter()
            .chain(open)
            .chain(self.parts);
        try_join_all(batches.map(BatchRequest::send)).await?;
        Ok(())
    }
}

/// One `aggregate3` of a batch: sent, with the key its answer is kept under where its block is
/// named by hash, or answered already at that block.
enum SentChunk {
    Sent(Option<B256>),
    Kept(Vec<Call3Result>),
}

/// The node's answer to one `aggregate3`, of `count` calls beside the reads of the front's clock
/// that open it.
enum RawAnswer {
    Answered {
        count: usize,
        raw: Result<AlloyBytes, TransportError>,
    },
    /// Calls to one contract, of a group asked [`Group::apart`], that ran out of the node's gas on
    /// their own, or of one asked alone ([`Apart::Alone`]) that the node did not answer.
    OutOfGas {
        count: usize,
        error: FeedError,
    },
}

/// One storage word of a batch: awaiting its answer, or answered already at its block.
enum SentWord {
    Sent(Waiter<U256>),
    Kept(U256),
}

impl SentWord {
    async fn answer(self) -> Result<U256, TransportError> {
        match self {
            Self::Sent(waiter) => waiter.await,
            Self::Kept(word) => Ok(word),
        }
    }
}

/// One `aggregate3` group of a batch: calls run at the batch's block, or under a block override.
struct Group {
    calls: Vec<Call3>,
    at: Option<At>,
    apart: Apart,
    /// How its calls are dealt out where they run a listing's lenders. Else they go
    /// [`CALLS_PER_MULTICALL`] to an `eth_call`, in the batch with the read's other requests.
    parts: Option<Parts>,
}

/// Whether a contract whose calls alone pass the gas the node grants an `eth_call` has them read
/// as failed (see [`DoorsReader::chunk_answers`]). Only on a batch at a block named by number or
/// hash, whose calls asked again are of the same block, and only where what a contract answers
/// serves the listings on it alone.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Apart {
    /// It does not: the batch fails.
    No,
    /// It does, in a batch that asks every listing served. Where the node answers none of the
    /// batch's calls it grants too little for any, and the batch fails.
    OfAll,
    /// It does, in a batch that asks some of the listings served. All of its calls may be read as
    /// failed, which says nothing of the listings it does not ask.
    OfSome,
    /// Its calls are given `gas` in an `eth_call`, and read as failed whatever error the node
    /// answers, none asked again: the batch goes on without them.
    Alone { gas: u64 },
}

/// What a batch reads of its block beside its calls and storage words.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Also {
    Nothing,
    /// The front's implementation slot, checked before any answer is looked at.
    Implementation,
    /// That, and the block's header, for its hash.
    ImplementationAndHead,
    /// That, and its parent's header: on BNB Chain, for the time between the two.
    ImplementationAndHeads,
    /// The implementation, for a batch pinned to the hash of that head: and the head's parent's
    /// header by its number, for the time between the two, which the head's header names no more
    /// than the hash of the parent it is checked against.
    ImplementationAndParentOf(LatestHead),
}

impl Also {
    fn implementation(self) -> bool {
        !matches!(self, Self::Nothing)
    }

    fn head(self) -> bool {
        matches!(self, Self::ImplementationAndHead | Self::ImplementationAndHeads)
    }

    fn parent(self) -> bool {
        matches!(self, Self::ImplementationAndHeads)
    }

    fn parent_of(self) -> Option<LatestHead> {
        match self {
            Self::ImplementationAndParentOf(latest) => Some(latest),
            Self::Nothing |
            Self::Implementation |
            Self::ImplementationAndHead |
            Self::ImplementationAndHeads => None,
        }
    }
}

/// A batch's answers: per group, its calls' results, or `None` where the node refused the group's
/// block override or ran its calls at another moment on the front's clock; and the storage
/// words asked for, in order, each failing where the node did not answer it.
struct BatchAnswers {
    groups: Vec<Option<Vec<Call3Result>>>,
    words: Vec<Result<U256, FeedError>>,
    /// The hash of the batch's block, where it was asked and the node answered that block.
    head: Option<B256>,
    /// That block's milliseconds, where its header names them ([`Header::ms`]).
    head_ms: Option<u64>,
    /// The milliseconds between that block and its parent, where both headers were asked and
    /// name their milliseconds, and the parent's hash is the one the block names.
    head_spacing_ms: Option<u64>,
    /// The front's implementation at the batch's block, where it was asked.
    implementation: Option<Address>,
}

/// A block as `eth_getBlockByNumber` answers it: the fields read.
#[derive(Debug, Deserialize)]
struct Header {
    hash: B256,
    #[serde(default, rename = "parentHash")]
    parent_hash: Option<B256>,
    number: U64,
    #[serde(default)]
    timestamp: Option<U64>,
    /// BNB Chain's milliseconds of the block (BEP-520), where the node names them.
    #[serde(default, rename = "milliTimestamp")]
    milli_timestamp: Option<U64>,
    #[serde(default, rename = "mixHash")]
    mix_hash: Option<B256>,
}

impl Header {
    /// The block's time in milliseconds on BNB Chain: its `milliTimestamp` where the node names
    /// it within the block's second, else the milliseconds BEP-520 keeps in the low eight bytes
    /// of its `mixHash` where they are under a second. `None` where neither is.
    fn ms(&self) -> Option<u64> {
        let seconds = self.timestamp?.to::<u64>();
        let base = seconds.checked_mul(1000)?;
        if let Some(ms) = self
            .milli_timestamp
            .map(|ms| ms.to::<u64>())
            .filter(|ms| ms / 1000 == seconds)
        {
            return Some(ms);
        }
        let low: [u8; 8] = self.mix_hash?.0[24..].try_into().ok()?;
        let sub = u64::from_be_bytes(low);
        (sub < 1000).then(|| base + sub)
    }
}

/// One listing a next-block read took: what the reads before its door's answered of it.
#[derive(Debug, PartialEq, Eq)]
struct TakenListing {
    /// The front's `doorView` of it, whole (its `view` hash), and the door derived from it.
    listing: Listing,
    /// The inputs its most-fillable reads ask, from its tokens' configured decimals.
    probes: (U256, U256),
    /// Its record's settings word at the head.
    settings: U256,
    /// Its record's live-source word at the head, where it reads a print.
    price: Option<U256>,
    /// Its desk contract's desk word at the head, whole.
    desk: U256,
    /// Its desk contract, its two slots there, and the pair's own words at the head.
    slots: ListingSlots,
}

/// Everything a next-block read's doors were asked on. A door's answer is an `eth_call`'s: the
/// node's run of the call on one block's state under the overrides sent with it. So two reads
/// agreeing on all of the following ask every door the same calls of the same state, and the
/// second is answered as the first was:
/// - the head: its hash, which stands for every account's state there (the front and its records,
///   the pools and their lenders, the tokens, the desk contracts' own words, the price contracts'
///   code, the doors), and its number, which pins each request;
/// - the block the doors are asked at, its number and its second, the block override;
/// - the state override of every listing taken, of which each pool's doors are sent their own
///   listings' part: each listing's own slots of its desk contract and each price contract a
///   listing reads, as the state answer wrote them;
/// - what decides which calls are made: each listing taken with its `doorView`, its record's words,
///   its desk word and its probes, the front's implementation, the tip cap floor and the sizes
///   sampled per side.
///
/// The head's hash is read with the listings' words, in the one batch pinned to the head's
/// number. Every batch that asks a door is then pinned to that hash and to no number (EIP-1898,
/// the block required canonical): the node runs it on that very block or refuses it, so an
/// answer kept is that block's by the node's own check, not by a header read beside it. The
/// words read beside that one header are members themselves and only decide which calls are
/// made. A read is kept only where its doors were so pinned and every word and block asked for
/// them was answered ([`Answered`]). A node that names no block, or refuses a block named by its
/// hash, is asked by number, and nothing of it is kept ([`HashForm`] says for how long).
#[derive(Debug, PartialEq)]
struct SampledOn {
    head: B256,
    head_number: u64,
    target_number: u64,
    target_time: u64,
    implementation: Address,
    min_tip_cap_wei: U256,
    rungs: u32,
    state: serde_json::Value,
    listings: Vec<TakenListing>,
}

/// Whether a read of the doors was answered everything it asked: one answered in part serves
/// what it has for its own poll (a shorter life, a listing left out), and is not kept for the
/// polls after it, which ask again.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Answered {
    Whole,
    InPart,
}

impl Answered {
    fn and(self, other: Self) -> Self {
        match (self, other) {
            (Self::Whole, Self::Whole) => Self::Whole,
            _ => Self::InPart,
        }
    }
}

/// Whether the reader names the block its doors are asked at by the head's hash, the form a
/// kept read needs (see [`SampledOn`]). It does until the node refuses the form itself on
/// [`HASH_FORM_REFUSALS`] polls in a row: a request naming its block by hash answered with one of
/// [`FORM_REFUSED_CODES`], on a poll whose read by number then answers. The form is then set
/// aside for [`HASH_FORM_RETRY_HEADS`] heads and tried once more: any answer by hash brings it
/// back into use, and one more refusal sets it aside as long again. A read by hash that fails
/// otherwise (a backend that does not know the head's hash yet, a block replaced under the read,
/// a timeout) is asked again by number on that poll and counts for nothing here.
#[derive(Debug, Default)]
struct HashForm {
    /// Polls in a row on which the node refused the form and answered by number.
    refusals: AtomicU32,
    /// The head from which the form is tried again; zero while it has not been set aside since
    /// the node last answered by hash.
    retry_from: AtomicU64,
    /// Whether a request of the read in flight that named its block by hash was refused its
    /// form: set by [`DoorsReader::batch`], read once that read has failed.
    refused: AtomicBool,
}

impl HashForm {
    /// Whether the form is set aside at the head `number`.
    fn set_aside(&self, number: u64) -> bool {
        number < self.retry_from.load(Ordering::Relaxed)
    }

    /// The node answered a read by hash: the form is in use, and no refusal counts any more.
    fn taken(&self) {
        self.refusals
            .store(0, Ordering::Relaxed);
        self.retry_from
            .store(0, Ordering::Relaxed);
    }

    /// The node refused the form at the head `number` and answered that read by number. Whether
    /// that sets the form aside: the last of [`HASH_FORM_REFUSALS`] in a row, or the one try
    /// after it was set aside.
    fn refused_at(&self, number: u64) -> bool {
        let tried_again = self.retry_from.load(Ordering::Relaxed) != 0;
        let refusals = self
            .refusals
            .fetch_add(1, Ordering::Relaxed) +
            1;
        if !tried_again && refusals < HASH_FORM_REFUSALS {
            return false;
        }
        self.refusals
            .store(0, Ordering::Relaxed);
        self.retry_from
            .store(number.saturating_add(HASH_FORM_RETRY_HEADS), Ordering::Relaxed);
        true
    }
}

/// What a node answered at one block named by its hash with no override: the storage words read
/// there, and each `aggregate3` run there, by the keccak of its calldata. A request so named is
/// answered from that very block or refused, and a block's state never changes, so the same
/// request at the same hash is answered from here and not sent again (see
/// [`DoorsReader::batch`]). It holds one block: a request naming another hash empties it.
#[derive(Debug, Default)]
struct HeadAnswers {
    hash: B256,
    words: HashMap<(Address, U256), U256>,
    calls: HashMap<B256, Vec<Call3Result>>,
    /// Whether the header of the block's parent was answered, and the milliseconds it names, where
    /// it names any: see [`Also::ImplementationAndParentOf`].
    parent_answered: bool,
    parent_ms: Option<u64>,
}

impl HeadAnswers {
    /// The answers at `hash`, emptied where they were another block's.
    fn at(&mut self, hash: B256) -> &mut Self {
        if self.hash != hash {
            *self = Self { hash, ..Self::default() };
        }
        self
    }
}

/// The node's latest block as its header names it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct LatestHead {
    number: u64,
    hash: B256,
    /// Its milliseconds, where the header names them ([`Header::ms`]).
    ms: Option<u64>,
    /// Its parent's hash, where the header names it.
    parent_hash: Option<B256>,
}

/// The calls and storage words of a next-block read's second request (see
/// [`DoorsReader::take_next_block`]), as the last read built them: the first request at a head
/// the reader has not read yet carries them, so that a read finding the same listings there asks
/// none of them again.
#[derive(Debug, Clone, Default)]
struct NextRequest {
    calls: Vec<Call3>,
    slots: Vec<(Address, U256)>,
}

/// One poll's reads at the node's latest block: its listings, and the block they were read at,
/// named by its hash where the reader named it so.
struct HeadRead {
    clock: FrontClock,
    listings: Vec<Listing>,
    pinned: Option<LatestHead>,
}

/// Whether a node's `error` says it does not take the request's form (see
/// [`FORM_REFUSED_CODES`]).
fn refuses_the_form(error: &TransportError) -> bool {
    error
        .as_error_resp()
        .is_some_and(|payload| FORM_REFUSED_CODES.contains(&payload.code))
}

/// The parts that `calls`, which ran out of gas together, are asked again in: each run of calls to
/// one contract, or the halves of a run longer than [`LEAST_PART`]. None where neither parts them.
fn smaller_parts(calls: &[Call3]) -> Vec<&[Call3]> {
    let runs: Vec<_> = calls
        .chunk_by(|a, b| a.target == b.target)
        .collect();
    if runs.len() > 1 {
        runs
    } else if calls.len() > LEAST_PART {
        calls
            .chunks(calls.len().div_ceil(2))
            .collect()
    } else {
        Vec::new()
    }
}

/// Whether a node's `error` says an `eth_call` ran out of the gas the node grants one: the EVM's
/// halt, `out of gas` on geth and reth, alone or with more beside it, `OutOfGas` elsewhere.
fn out_of_gas(error: &TransportError) -> bool {
    error
        .as_error_resp()
        .is_some_and(|payload| {
            payload
                .message
                .replace(' ', "")
                .to_ascii_lowercase()
                .contains("outofgas")
        })
}

/// A next-block read's doors as sampled, and what they were asked on.
#[derive(Debug)]
struct Sampled {
    on: SampledOn,
    doors: Vec<DoorRead>,
}

/// What [`DoorsReader::take_next_block`] answers: the listings the next block's state serves, the
/// state override of them all and of each pool's own, which its doors are asked under, and the
/// head it was all read at, where the node names it.
struct NextTaken {
    served: Vec<(Listing, (U256, U256))>,
    state: serde_json::Value,
    pool_states: BTreeMap<Address, serde_json::Value>,
    listings: Vec<TakenListing>,
    /// The listings no state map holds a word of for the next block yet
    /// ([`NotTaken::is_awaited`]).
    awaited: Vec<Listing>,
    head: Option<B256>,
    /// The head's milliseconds, where its header names them (BNB Chain).
    head_ms: Option<u64>,
    /// The milliseconds between the head and its parent, where read (BNB Chain).
    head_spacing_ms: Option<u64>,
    implementation: Option<Address>,
}

/// What a door's book stands by from the time of the block it was sampled for until its maker's
/// word for the block after comes (see [`DoorsReader::standing`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct StandsBy {
    /// The listing's [`Listing::settings`], its desk's word and the front's implementation at the
    /// head of the read that sampled it.
    settings: B256,
    desk: DeskHead,
    implementation: Option<Address>,
    /// That block, its time, ms, and [`NextMoments::next_until_ms`].
    number: u64,
    made_ms: u64,
    until_ms: u64,
}

/// The blocks a next-block read samples each side at, and how long the sides it finds live.
#[derive(Debug, Clone)]
struct NextMoments {
    /// The next block at each time it may carry: its slot's on Ethereum; on BNB Chain the
    /// head's second and the one after, since a block 450 ms on may fall in either, or, on a
    /// front reading the millisecond precompile, the head's milliseconds and 450 ms.
    next: Vec<At>,
    /// The block after it at each time it may carry, asked of the listings that carry.
    after: Vec<At>,
    /// The next block's time, ms: on Ethereum its slot's, on BNB Chain the head's milliseconds and
    /// one block's spacing.
    next_ms: u64,
    /// One millisecond past the end of a side's life through the next block alone, which stands
    /// [`Cadence::stands_ms`] past that block, and through the block after too, where that is
    /// later.
    next_until_ms: u64,
    after_until_ms: u64,
}

impl NextMoments {
    /// The moments of the next block `number` after a head of milliseconds `head_ms` (on BNB
    /// Chain, from its header; unused on Ethereum), the next block's first time being `time`, on
    /// a front whose clock at the head is `head`.
    fn new(cadence: Cadence, head: &FrontClock, number: u64, time: u64, head_ms: u64) -> Self {
        let at = |number: u64, time: u64| head.at_block(number, time).read_at();
        let (next, after, next_ms, after_ms) = match cadence {
            Cadence::Slots => {
                let target = at(number, time);
                let after_time = time.saturating_add(SLOT_SECS);
                let after = At {
                    number: number.saturating_add(1),
                    time: after_time,
                    ms: after_time.saturating_mul(1000),
                    exact: false,
                    sub: None,
                };
                (vec![target], vec![after], target.ms, after.ms)
            }
            // The front reads each block's own milliseconds: the next block lands at the head's
            // and one block time, the block after at two, each read there alone.
            Cadence::Blocks { block_ms } if head.reads_precompile() => {
                let next_ms = head_ms.saturating_add(block_ms);
                let after_ms = next_ms.saturating_add(block_ms);
                let after = head.at_ms(number.saturating_add(1), after_ms);
                (
                    vec![head.at_ms(number, next_ms).read_at()],
                    vec![after.read_at()],
                    next_ms,
                    after_ms,
                )
            }
            Cadence::Blocks { block_ms } => {
                let at_both = |number: u64| {
                    [time, time.saturating_add(1)]
                        .map(|second| at(number, second))
                        .to_vec()
                };
                (
                    at_both(number),
                    at_both(number.saturating_add(1)),
                    head_ms.saturating_add(block_ms),
                    head_ms.saturating_add(2 * block_ms),
                )
            }
        };
        let next_until_ms = next_ms
            .saturating_add(cadence.stands_ms())
            .saturating_add(1);
        let after_until_ms = after_ms
            .saturating_add(1)
            .max(next_until_ms);
        Self { next, after, next_ms, next_until_ms, after_until_ms }
    }
}

#[derive(Clone, derive_more::Debug)]
pub(super) struct DoorsReader {
    #[debug(skip)]
    provider: RootProvider,
    /// Removed from transport errors before they are reported: see [`Self::connection_error`].
    #[debug(skip)]
    rpc_url: Url,
    chain: Chain,
    front: Address,
    factory: Address,
    /// The implementations the front may run, any where empty: see
    /// [`EfficientPropDeployment::implementations`].
    ///
    /// [`EfficientPropDeployment::implementations`]:
    /// crate::pamm::protocols::efficient_prop::EfficientPropDeployment::implementations
    implementations: Vec<Address>,
    /// How many sizes each side is sampled at.
    rungs: u32,
    /// The lowest tip cap of a listing served: see [`EfficientPropFeedBuilder::min_tip_cap_wei`].
    ///
    /// [`EfficientPropFeedBuilder::min_tip_cap_wei`]:
    /// crate::pamm::protocols::efficient_prop::EfficientPropFeedBuilder::min_tip_cap_wei
    min_tip_cap_wei: U256,
    /// The price sources a listing reading a print may be bound to and be served, any where empty:
    /// see [`EfficientPropFeedBuilder::approved_price_sources`].
    ///
    /// [`EfficientPropFeedBuilder::approved_price_sources`]:
    /// crate::pamm::protocols::efficient_prop::EfficientPropFeedBuilder::approved_price_sources
    price_sources: BTreeSet<u32>,
    /// The pool code versions whose listings are served: [`POOL_VERSION`], and those the caller
    /// has read as it is (see [`EfficientPropFeedBuilder::pool_versions_read_as_5`]).
    ///
    /// [`EfficientPropFeedBuilder::pool_versions_read_as_5`]:
    /// crate::pamm::protocols::efficient_prop::EfficientPropFeedBuilder::pool_versions_read_as_5
    pub(super) pool_versions: BTreeSet<u32>,
    /// The desk contracts whose listings are served, on a chain whose makers have one: see
    /// [`ApprovedDesks`].
    pub(super) desks: ApprovedDesks,
    /// Where the approved desks' listings are, as the polls so far found them.
    pub(super) finder: ListingFinder,
    /// Each guarded source's lane's `HOLD_MS` once it was asked, [`MAX_HOLD_MS`] where it refused:
    /// an immutable of the lane's code, so it is asked once per lane.
    holds_ms: Arc<Mutex<BTreeMap<Address, u64>>>,
    /// What the last read left of each side for the next ([`KeptSide`]).
    pub(super) kept_sides: Arc<Mutex<KeptSides>>,
    /// On a chain whose builders land makers' updates in the block that fills them (Ethereum), the
    /// reader of the next block's state map, which every call runs under (see
    /// [`Self::read_next_block`]); `None` on Base, whose makers store their words.
    pub(super) next_block: Option<NextBlockReader>,
    /// When the faults a poll may find were last warned of.
    pub(super) warned: Arc<Warned>,
    /// The last next-block read whose doors were sampled, with what they were asked on: a read
    /// asked on the same is answered from it, and no door is asked (see [`SampledOn`]).
    sampled: Arc<Mutex<Option<Sampled>>>,
    /// The doors the last poll published ([`Self::publishes`]).
    last_doors: Arc<Mutex<Vec<DoorRead>>>,
    /// On any other chain, the last whole read, which a poll that finds nothing moved hands out
    /// again (see [`Look`]).
    pub(super) last_whole: LastWhole,
    /// How long it's handed out so at the most: [`WHOLE_EVERY`], or half the poll's own timeout
    /// where that is less, so that a read as old still goes out in time.
    pub(super) whole_every: Duration,
    /// How often a look asks what the lenders have left: [`LENDERS_EVERY`].
    pub(super) lenders_every: Duration,
    /// Whether the doors' block is named by the head's hash, or that form is set aside.
    hash_form: Arc<HashForm>,
    /// Whether every size of a side is asked everything on each read ([`SideAsk`]).
    #[cfg(test)]
    pub(super) every_size: bool,
    /// How many reads were answered from it.
    #[cfg(test)]
    pub(super) reuses: Arc<std::sync::atomic::AtomicUsize>,
    /// What the node answered at the head named by its hash, with no override: a later poll at
    /// that head asks none of it again (see [`HeadAnswers`]).
    head_answers: Arc<Mutex<HeadAnswers>>,
    /// The head from which the next-block read reads the latest header first again, after a node
    /// answered it without a hash; zero while it does (see [`Self::read_head`]).
    head_first_from: Arc<AtomicU64>,
    /// The latest head a read found, which that is judged against.
    last_head: Arc<AtomicU64>,
    /// The last next-block read's second request (see [`NextRequest`]).
    next_request: Arc<Mutex<Option<NextRequest>>>,
    /// The contracts whose calls passed the node's gas on their own, the front with the listing
    /// its plans were of: each is warned of once (see [`Self::warn_out_of_gas`]).
    out_of_gas: Arc<Mutex<CallsOutOfGas>>,
    /// How long one pool's doors are given to answer where the feed knows several pools: see
    /// [`Self::by_pool`].
    pub(super) pool_timeout: Duration,
    /// How the calls that run a listing's lenders are dealt out, so that they are answered in that
    /// time: see [`Cadence::lender_parts`].
    pub(super) lender_parts: Parts,
    /// How long after a read's start the last of several pools' doors may answer, so that the
    /// poll is not cut while one of them hangs.
    pub(super) pools_within: Duration,
    /// The pools whose doors the last read of them ran out of that time, each with when it is
    /// asked again where that was not the first in a row: see [`Self::by_pool`].
    slow: Arc<Mutex<BTreeMap<ReadApart, Option<Instant>>>>,
    /// Where in their order the next read of several pools begins: see [`Self::by_pool`].
    first_pool: Arc<AtomicUsize>,
}

impl DoorsReader {
    #[expect(clippy::too_many_arguments, reason = "one argument per reader setting")]
    pub(super) fn new(
        rpc_url: Url,
        chain: Chain,
        front: Address,
        factory: Address,
        implementations: Vec<Address>,
        rungs: u32,
        min_tip_cap_wei: U256,
        price_sources: BTreeSet<u32>,
        desks: ApprovedDesks,
        next_block: Option<NextBlockReader>,
    ) -> Result<Self, FeedError> {
        Ok(Self {
            provider: node_provider(rpc_url.clone())?,
            rpc_url,
            chain,
            front,
            factory,
            implementations,
            rungs,
            min_tip_cap_wei,
            price_sources,
            pool_versions: BTreeSet::from([POOL_VERSION]),
            desks,
            finder: ListingFinder::new(front),
            holds_ms: Arc::default(),
            kept_sides: Arc::default(),
            next_block,
            warned: Arc::default(),
            sampled: Arc::default(),
            last_doors: Arc::default(),
            last_whole: LastWhole::default(),
            whole_every: WHOLE_EVERY,
            lenders_every: LENDERS_EVERY,
            hash_form: Arc::default(),
            #[cfg(test)]
            every_size: false,
            #[cfg(test)]
            reuses: Arc::default(),
            head_answers: Arc::default(),
            head_first_from: Arc::default(),
            last_head: Arc::default(),
            next_request: Arc::default(),
            out_of_gas: Arc::default(),
            pool_timeout: Duration::from_secs(1),
            lender_parts: Cadence::Slots.lender_parts(),
            pools_within: Duration::from_secs(2),
            slow: Arc::default(),
            first_pool: Arc::default(),
        })
    }

    /// The front's proxy.
    pub(super) fn front(&self) -> Address {
        self.front
    }

    /// Ends the pause of every pool left out, as its time running out does (see
    /// [`Self::by_pool`]).
    #[cfg(test)]
    pub(super) fn end_pauses(&self) {
        for until in self
            .slow
            .lock()
            .unwrap()
            .values_mut()
            .flatten()
        {
            *until = Instant::now();
        }
    }

    /// Reads the approved desks' listings and samples every open door whose two tokens `decimals`
    /// knows, so that its samples hold as `hold` asks. Where the front's clock may read earlier at
    /// a later block than at the read ([`FrontClock::may_step_back`]), no door is read or served:
    /// no sample at a few blocks bounds what the door quotes over the book's life there.
    ///
    /// Fails fatally when the front runs an implementation the caller's list leaves out, or keeps
    /// its makers' updates otherwise than its chain's fronts do, when the node serves another chain
    /// the front stands on, or when the factory serves another front, since no later read will
    /// differ. A reverting view on the front or factory fails only the read with a retryable
    /// [`FeedError::Parsing`] error, and a front or a factory with no code yet fails only the read
    /// too, a node of a chain without the front among those: their addresses are known before they
    /// are deployed. So does a node lagging the poll's start by more than
    /// `hold.max_lag_secs`, at the first request, before any door is asked: the asks of a print's
    /// life run from the block to the book's end, one more for each second the node lags.
    pub(super) async fn read(
        &self,
        decimals: impl Fn(&Address) -> Option<u32>,
        hold: Hold,
    ) -> Result<DoorsRead, FeedError> {
        let pools_until = Instant::now() + self.pools_within;
        if let Some(next_block) = &self.next_block {
            return self
                .read_next_block(next_block, decimals, hold, pools_until)
                .await;
        }
        let (watch, last) = self.last_whole.take(self.whole_every);
        let since = last
            .as_ref()
            .map_or_else(Instant::now, |whole| whole.since);
        // Until they are due again the lenders' last answers stand, also beside a whole read that
        // this look sets off.
        let lent = last
            .as_ref()
            .map(|whole| &whole.look.lenders)
            .filter(|lenders| lenders.asked.elapsed() < self.lenders_every)
            .cloned();
        let mut asks = self.finder.asks();
        let also = if last.is_some() {
            asks.leave_out_desks();
            Also::Nothing
        } else {
            Also::Implementation
        };
        let (calls, gas) = if lent.is_some() { Default::default() } else { watch.lenders() };
        let lenders = Group { calls, at: None, apart: Apart::Alone { gas }, parts: None };
        let stops = watch.stops(self.front);
        let (clock, mut look) = self
            .first_request(BlockId::latest(), asks, stops, lenders, &[], also)
            .await?;
        if let Some(lent) = lent {
            look.lenders = lent;
        }
        telemetry::record_answer_age(answer_age(hold.from_ms, clock.timestamp));
        let started = hold.from_ms / 1000;
        if started >
            clock
                .timestamp
                .saturating_add(hold.max_lag_secs)
        {
            return Err(lagging(started, clock.number, clock.timestamp));
        }
        let start_ms = hold.from_ms.max(clock.ms);
        let until_ms = start_ms.saturating_add(hold.for_ms);
        let lead_ms = start_ms - hold.from_ms;
        if clock.may_step_back() {
            if self.warned.due(Fault::ClockMayStepBack) {
                warn!(
                    front = %self.front,
                    block = clock.number,
                    "serving no listing of this front until its clock no longer steps back: its \
                     block count is off BaseTime by less than a second, so its clock may read \
                     earlier at a later block than at the read"
                );
            } else {
                debug!(
                    front = %self.front,
                    block = clock.number,
                    "serving no listing of this front: its clock may step back"
                );
            }
            return Ok(DoorsRead {
                block_number: clock.number,
                timestamp: clock.timestamp,
                until_ms,
                lead_ms,
                doors: Vec::new(),
                block_lives: false,
                outcome: PollOutcome::ClockMayStepBack,
                head_ms: None,
            });
        }
        // A listing of a token the feed was not given is no part of the read, so its maker's posts
        // set off none.
        let mut served: Vec<_> = look
            .listings
            .iter()
            .filter_map(|listing| Some((*listing, probes_of(listing, &decimals)?)))
            .collect();
        look.listings = served
            .iter()
            .map(|(listing, _)| *listing)
            .collect();
        if let Some(mut last) = last {
            if let Some(read) = last.again(&look, &watch, &clock, lead_ms) {
                self.last_whole.put_back(last);
                return Ok(read);
            }
        }
        let block = BlockId::number(clock.number);
        let pools = self.leave_out_paused(&mut served);
        let sampled = &clock;
        let (doors, not_kept) = self
            .by_pool(&served, pools, pools_until, |served| async move {
                let (open, opened) = self
                    .open_doors(&served, block, None)
                    .await?;
                let doors = self
                    .sample(&open, sampled, start_ms, until_ms, hold.min_side_ms)
                    .await?;
                Ok((doors, (opened == Answered::InPart).then_some(NotKept::AnsweredInPart)))
            })
            .await?;
        let read = DoorsRead {
            block_number: clock.number,
            timestamp: clock.timestamp,
            until_ms,
            lead_ms,
            doors,
            block_lives: false,
            outcome: PollOutcome::Sampled,
            head_ms: None,
        };
        let whole = Whole { since, sooner: not_kept.is_some(), look, read: read.clone() };
        self.last_whole.keep(&watch, whole);
        Ok(read)
    }

    /// A read on a chain whose builders land makers' updates in the block that fills them: there a
    /// fill reads a maker's quote only in the block its update landed in, or the next where both
    /// the listing and the word carry, and refuses it (`NoWord`) in any other. So every door is
    /// read at the next block, the one the state maps name, under that block's number and time
    /// and the maps' storage: the node's latest block is pinned, and each call is run there under
    /// the listings' accounts of the maps as a state override and the next block as a block
    /// override.
    ///
    /// The maps are read from every state URL while the first requests read the latest header and
    /// the listings at the block it names (see [`Self::read_head`]). Only a map for the block after
    /// the node's latest, at the slot that block lands at, is used
    /// ([`StateMaps::for_block_after_in`]): a map at or behind the latest is for a block already
    /// made, one further ahead was made on state the node has not seen, and one at another slot
    /// would be sampled at a time the block does not land at. Where no map is used, the read's
    /// block is still the one after the node's latest: neither a map far ahead nor a state URL
    /// ahead of the node fails or holds back a later poll. A listing is sampled only where one
    /// answer writes its quote's stamp slot with a stamp the next block fills, and each price
    /// contract it reads (see [`Self::take_next_block`]); any other's last door stands for a while
    /// ([`Self::standing`]). Each side is sampled at the next
    /// block and, where its listing carries, at the one after under the same state, and lives
    /// through the last of those its samples hold at (see [`Self::sample_next_block`]). A read
    /// whose map's block is more than `hold.max_lag_secs` behind the poll's start fails, and so
    /// does one whose node's latest block is more than two slots and `hold.max_lag_secs` behind it,
    /// map or none: that node has stalled, since with one slot missed its latest block is at most
    /// two slots old, and a poll that served nothing there would otherwise succeed in silence for
    /// as long as the node stays stuck.
    ///
    /// The doors are asked only where something their answers are read from has changed since
    /// the last read that sampled them: a read finding the same head, the same next block, the
    /// same state override and the same listings as that one ([`SampledOn`]) is answered its
    /// doors' reads. Its listings, their words at the head, the state maps, the front's
    /// implementation and the lag are checked on every poll all the same, the node asked again
    /// only what it has not answered at the head's hash ([`HeadAnswers`]). A read that does ask its
    /// doors names their block by the head's hash, and is kept for the polls after it only where
    /// the node answered all of it so. A node that does not name the head by its hash, or refuses a
    /// block named so, is asked every door on every poll, by number, and a read by hash that fails
    /// is asked again by number on that poll, unless its failure is fatal ([`HashForm`]). Each read
    /// that is not kept is counted by its reason ([`NotKept`]).
    ///
    /// On BNB Chain ([`Cadence::Blocks`]) a map names its block alone, the next block falls in the
    /// head's second or the one after, and the block after it likewise: each is sampled at both,
    /// a size served only where both fill it by one path, at the lesser output. The head's
    /// header must name its milliseconds, and its parent's must be 450 ms before them: otherwise
    /// the read serves nothing ([`Self::on_cadence`]). The front's clock mode 3 reads the
    /// millisecond precompile there, as it does on mainnet: the next block is then sampled at the
    /// head's milliseconds and 450 ms, and the block after at 900 ms, each under a block override
    /// whose `prevRandao` sets the precompile's sub-second ([`SubSecond::Precompile`]). A head at
    /// which the precompile read other milliseconds than its header names serves nothing
    /// ([`PollOutcome::ClockUnknown`]). A precompile that answers nothing, or a time outside the
    /// head's second, fails the poll with `FeedError::Connection`. The sample holds for a next
    /// block made 450 ms after the head: a later one (a validator that missed its turn) is read by
    /// the front at a later millisecond.
    async fn read_next_block(
        &self,
        next_block: &NextBlockReader,
        decimals: impl Fn(&Address) -> Option<u32>,
        hold: Hold,
        pools_until: Instant,
    ) -> Result<DoorsRead, FeedError> {
        let (HeadRead { clock: head, listings, pinned }, maps) =
            tokio::try_join!(self.read_head(), next_block.read())?;
        telemetry::record_answer_age(answer_age(hold.from_ms, head.timestamp));
        let started = hold.from_ms / 1000;
        if started >
            head.timestamp
                .saturating_add(next_block.cadence.stall_secs())
                .saturating_add(hold.max_lag_secs)
        {
            return Err(lagging(started, head.number, head.timestamp));
        }
        let mut read = DoorsRead {
            block_number: head.number.saturating_add(1),
            timestamp: head.timestamp.max(started),
            until_ms: head.ms.saturating_add(1),
            lead_ms: 0,
            doors: Vec::new(),
            block_lives: true,
            outcome: PollOutcome::NoStateMap,
            head_ms: pinned
                .and_then(|latest| latest.ms)
                .or(Some(head.ms)),
        };
        let maps_of = maps.blocks();
        let Some(next) =
            maps.for_block_after_in(head.number, head.timestamp, started, next_block.cadence)
        else {
            debug!(
                front = %self.front,
                latest = head.number,
                ?maps_of,
                "asking no door: no state map is for the block after the node's latest at its next slot"
            );
            if self
                .warned
                .due_lasting(Fault::NoStateMap)
            {
                warn!(
                    front = %self.front,
                    latest = head.number,
                    ?maps_of,
                    "no listing served for a minute: no state URL answers a map for the block \
                     after the node's latest at its next slot. Check that each URL serves this \
                     chain, and that the node keeps up with it"
                );
            }
            read.doors = self
                .standing(&listings, &head, pinned, Some(&maps_of), hold.from_ms)
                .await?;
            return Ok(read);
        };
        self.warned.passed(Fault::NoStateMap);
        if started >
            next.time
                .saturating_add(hold.max_lag_secs)
        {
            return Err(lagging(started, next.number, next.time));
        }
        let clock = head.at_block(next.number, next.time);
        read.outcome = PollOutcome::Sampled;
        read.timestamp = next.time;
        read.until_ms = clock.ms.saturating_add(1);
        let block = BlockId::number(head.number);
        let mut served: Vec<_> = listings
            .into_iter()
            .filter_map(|listing| {
                let probes = probes_of(&listing, &decimals);
                if probes.is_none() {
                    telemetry::record_listing_not_covered(NotCovered::UnknownToken);
                }
                Some((listing, probes?))
            })
            .collect();
        let known = served.len();
        let pools = self.leave_out_paused(&mut served);
        telemetry::record_listings_not_covered(NotCovered::NotOpened, known - served.len());
        let NextTaken {
            served,
            state,
            pool_states,
            listings,
            awaited,
            head: taken_at,
            head_ms,
            head_spacing_ms,
            implementation,
        } = self
            .take_next_block(served, head.number, pinned, &next)
            .await?;
        // On BNB Chain a side's life is the head's milliseconds and the chain's block time, which
        // must be the chain's own: the head's header names its milliseconds, and its parent's
        // are one block time before them. Otherwise no side is served (see [`Self::on_cadence`]).
        let head_ms = match next_block.cadence {
            Cadence::Slots => None,
            Cadence::Blocks { block_ms } => {
                match self.on_cadence(head.number, head_ms, head_spacing_ms, block_ms) {
                    // A front reading the millisecond precompile read the head at the very
                    // milliseconds its header names; otherwise the node's precompile and its
                    // header disagree, and the next block's clock cannot be told.
                    Some(head_ms) if head.reads_precompile() && head.ms != head_ms => {
                        debug!(
                            front = %self.front,
                            head = head.number,
                            precompile_ms = head.ms,
                            header_ms = head_ms,
                            "serving no listing: the millisecond precompile read the head at \
                             other milliseconds than its header names"
                        );
                        read.outcome = PollOutcome::ClockUnknown;
                        return Ok(read);
                    }
                    Some(head_ms) => Some(head_ms),
                    None => {
                        read.outcome = PollOutcome::OffCadence;
                        return Ok(read);
                    }
                }
            }
        };
        read.head_ms = head_ms.or(read.head_ms);
        // A front reading the millisecond precompile reads the next block's own milliseconds,
        // the head's and one block time, which its doors are opened and sampled at.
        let clock = if let (Cadence::Blocks { block_ms }, Some(head_ms), true) =
            (next_block.cadence, head_ms, head.reads_precompile())
        {
            let clock = head.at_ms(next.number, head_ms.saturating_add(block_ms));
            read.until_ms = clock.ms.saturating_add(1);
            clock
        } else {
            clock
        };
        let moments = NextMoments::new(
            next_block.cadence,
            &head,
            next.number,
            next.time,
            head_ms.unwrap_or_default(),
        );
        let taken: BTreeMap<u32, (B256, DeskHead)> = listings
            .iter()
            .map(|taken| (taken.listing.id, (taken.listing.settings, taken.slots.head)))
            .collect();
        let asked_on = taken_at
            .zip(implementation)
            .map(|(hash, implementation)| SampledOn {
                head: hash,
                head_number: head.number,
                target_number: next.number,
                target_time: next.time,
                implementation,
                min_tip_cap_wei: self.min_tip_cap_wei,
                rungs: self.rungs,
                state: state.clone(),
                listings,
            });
        let kept = asked_on.as_ref().and_then(|asked_on| {
            self.sampled
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .as_ref()
                .filter(|sampled| sampled.on == *asked_on)
                .map(|sampled| sampled.doors.clone())
        });
        read.doors = match kept {
            Some(doors) => {
                debug!(
                    front = %self.front,
                    head = head.number,
                    listings = doors.len(),
                    "asking no door: nothing its answers are read from has changed since they \
                     were sampled"
                );
                #[cfg(test)]
                self.reuses
                    .fetch_add(1, Ordering::Relaxed);
                read.outcome = PollOutcome::Reused;
                doors
            }
            None => {
                // The doors' block by its hash, where the node named it and the form is not set
                // aside: the node then answers from that very block or refuses.
                let by_hash = match &asked_on {
                    None => Err(NotKept::NoBlockHash),
                    Some(_) if self.hash_form.set_aside(head.number) => {
                        Err(NotKept::HashFormSetAside)
                    }
                    Some(asked_on) => Ok(BlockId::hash_canonical(asked_on.head)),
                };
                self.hash_form
                    .refused
                    .store(false, Ordering::Relaxed);
                let (doors, not_kept) = self
                    .by_pool(&served, pools, pools_until, |served| {
                        let own = served
                            .first()
                            .and_then(|(listing, _)| pool_states.get(&listing.pool))
                            .unwrap_or(&state);
                        self.ask_doors(served, by_hash, block, &clock, &moments, own)
                    })
                    .await?;
                match not_kept {
                    None => {
                        *self
                            .sampled
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner) =
                            asked_on.map(|on| Sampled { on, doors: doors.clone() });
                    }
                    Some(reason) => telemetry::record_read_not_kept(reason),
                }
                match not_kept {
                    None | Some(NotKept::AnsweredInPart) => self.hash_form.taken(),
                    // The node answered by number a read whose form by hash it refused.
                    Some(NotKept::HashReadFailed)
                        if self
                            .hash_form
                            .refused
                            .load(Ordering::Relaxed) &&
                            self.hash_form.refused_at(head.number) =>
                    {
                        telemetry::record_hash_form_set_aside();
                        warn!(
                            front = %self.front,
                            head = head.number,
                            heads = HASH_FORM_RETRY_HEADS,
                            "the node refuses a block named by its hash and answers one named by \
                             its number: asking every door on every poll, by number, until the \
                             hash form is tried again"
                        );
                    }
                    Some(_) => {}
                }
                doors
            }
        };
        // The context the doors' samples were read in, for a consumer that simulates a swap of
        // them: the next block at the first time it was sampled at, under the state map. A read
        // reused was sampled under this very map (see [`SampledOn`]).
        let priced = moments
            .next
            .first()
            .map(|at| {
                let state_override = serde_json::from_value(state.clone()).map_err(|error| {
                    FeedError::Parsing(format!(
                        "the state map's override does not read as an `eth_call` state override: \
                         {error}"
                    ))
                })?;
                Ok::<_, FeedError>(Arc::new(PricedBlock {
                    number: at.number,
                    timestamp: at.time,
                    head_hash: taken_at,
                    prev_randao: at.prev_randao(),
                    state_override,
                }))
            })
            .transpose()?;
        for door in &mut read.doors {
            door.priced.clone_from(&priced);
            door.stands_by = taken
                .get(&door.listing)
                .map(|&(settings, desk)| StandsBy {
                    settings,
                    desk,
                    implementation,
                    number: next.number,
                    made_ms: moments.next_ms,
                    until_ms: moments.next_until_ms,
                });
        }
        // Counted once the read holds its doors: each listing the state covers either has its
        // door among them or was left out on the way.
        telemetry::record_listings_covered(read.doors.len());
        telemetry::record_listings_not_covered(
            NotCovered::NotOpened,
            served
                .len()
                .saturating_sub(read.doors.len()),
        );
        read.doors.extend(
            self.standing(&awaited, &head, pinned, None, hold.from_ms)
                .await?,
        );
        read.until_ms = read
            .doors
            .iter()
            .flat_map(|door| [door.bid_until_ms, door.ask_until_ms])
            .fold(read.until_ms, u64::max);
        Ok(read)
    }

    /// Keeps the doors a poll publishes, which alone may stand in the next one.
    pub(super) fn publishes(&self, doors: &[DoorRead]) {
        *self
            .last_doors
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = doors
            .iter()
            .filter(|door| door.stands_by.is_some())
            .cloned()
            .collect();
    }

    /// The doors of `listings`, those at the head that no state map holds a word of for the next
    /// block, that stand in a poll started at `from_ms`. `maps_of` names the blocks its maps are
    /// for where none is for the next one.
    ///
    /// A door stands from the poll before, which published it ([`Self::publishes`]): one that any
    /// poll left out, as for a word withdrawn, refused or not taken, or a clock not to be trusted,
    /// comes back with its maker's next word alone. It stands once the block it was sampled for is
    /// made, until [`NextMoments::next_until_ms`]. The head shows that block made, and where no map
    /// is for the next one, so do its time and a map for the block after it. Where one is, a book
    /// for that very block ends: the map holds its maker's word no more. It stands while the head
    /// shows its listing bound and set as it was ([`Listing::settings`]), its desk neither stopped
    /// nor at another epoch and the front on the same implementation. The desks' words were asked
    /// with the head's first request ([`NextRequest`]), so on a node that names its head by hash
    /// nothing is sent here. Where they cannot be read, nothing stands.
    async fn standing(
        &self,
        listings: &[Listing],
        head: &FrontClock,
        pinned: Option<LatestHead>,
        maps_of: Option<&[u64]>,
        from_ms: u64,
    ) -> Result<Vec<DoorRead>, FeedError> {
        let doors: Vec<_> = self
            .last_doors
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .iter()
            .filter_map(|door| {
                let by = door.stands_by?;
                let listing = listings
                    .iter()
                    .find(|listing| listing.id == door.listing)?;
                let made = head.number >= by.number ||
                    maps_of.is_some_and(|maps_of| {
                        from_ms >= by.made_ms || maps_of.contains(&by.number.saturating_add(1))
                    });
                (made && from_ms < by.until_ms && listing.settings == by.settings)
                    .then(|| (listing.desk_contract, by, door.clone()))
            })
            .collect();
        if doors.is_empty() {
            return Ok(Vec::new());
        }
        let block = pinned.map_or_else(
            || BlockId::number(head.number),
            |latest| BlockId::hash_canonical(latest.hash),
        );
        let desks: Vec<_> = doors
            .iter()
            .map(|(desk, ..)| *desk)
            .collect::<BTreeSet<_>>()
            .into_iter()
            .map(|desk| (desk, SLOT_RULE.head_slot()))
            .collect();
        match self
            .batch(block, Vec::new(), &desks, Also::Implementation, None, None)
            .await
        {
            Ok(answers) => {
                let heads: BTreeMap<_, _> = desks
                    .iter()
                    .zip(answers.words)
                    .filter_map(|((desk, _), word)| Some((*desk, DeskHead::of(word.ok()?))))
                    .collect();
                Ok(doors
                    .into_iter()
                    .filter(|(desk, by, _)| {
                        heads.get(desk) == Some(&by.desk) &&
                            answers.implementation == by.implementation
                    })
                    .map(|(_, by, mut door)| {
                        door.bid_until_ms = door.bid_until_ms.min(by.until_ms);
                        door.ask_until_ms = door.ask_until_ms.min(by.until_ms);
                        door
                    })
                    .collect())
            }
            Err(error @ FeedError::Fatal(_)) => Err(error),
            Err(error) => {
                debug!(
                    front = %self.front,
                    head = head.number,
                    %error,
                    "keeping no last quote: the desks' words at the head were not read"
                );
                Ok(Vec::new())
            }
        }
    }

    /// A next-block read's listings at the node's latest block, by its hash: the latest header,
    /// then the listings and the front's implementation at the block that header names, required
    /// canonical (EIP-1898), so that every request of the read after it names that very block
    /// and a request answered at it once is not sent again ([`HeadAnswers`]): a poll finding the
    /// head it last read sends the header alone. At a head not read yet, the request carries the
    /// last read's second request ([`NextRequest`]), whose answers the read finding the same
    /// listings there then takes as they are.
    ///
    /// Where the node answers the latest header without a hash, or refuses a block named by its
    /// hash, the listings are read at the latest block, as they are on any poll whose read by hash
    /// fails, and the header is not read again for [`HASH_FORM_RETRY_HEADS`] heads; nor is it
    /// while the doors' hash form is set aside ([`HashForm`]).
    async fn read_head(&self) -> Result<HeadRead, FeedError> {
        let last = self.last_head.load(Ordering::Relaxed);
        let head_first = last >=
            self.head_first_from
                .load(Ordering::Relaxed) &&
            !self.hash_form.set_aside(last);
        let mut set_aside = false;
        if head_first {
            match self.latest_head().await {
                Ok(Some(latest)) => {
                    let prefetch = self
                        .next_request
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .clone();
                    self.hash_form
                        .refused
                        .store(false, Ordering::Relaxed);
                    match self
                        .read_listings(Some(latest), prefetch)
                        .await
                    {
                        Ok((clock, listings)) if clock.number == latest.number => {
                            self.last_head
                                .store(clock.number, Ordering::Relaxed);
                            return Ok(HeadRead { clock, listings, pinned: Some(latest) });
                        }
                        Ok((clock, ..)) => debug!(
                            front = %self.front,
                            header = latest.number,
                            read = clock.number,
                            "the block named by the latest header's hash answered another number: \
                             reading the listings at the latest block"
                        ),
                        Err(error @ FeedError::Fatal(_)) => return Err(error),
                        Err(error) => {
                            set_aside = self
                                .hash_form
                                .refused
                                .load(Ordering::Relaxed);
                            debug!(
                                front = %self.front,
                                header = latest.number,
                                %error,
                                "the listings' read by the latest header's hash failed: reading \
                                 them at the latest block"
                            );
                        }
                    }
                }
                Ok(None) => set_aside = true,
                Err(error) => debug!(
                    front = %self.front,
                    error = %self.connection_error("latest header", error),
                    "the latest header's read failed: reading the listings at the latest block"
                ),
            }
        }
        let (clock, listings) = self.read_listings(None, None).await?;
        self.last_head
            .store(clock.number, Ordering::Relaxed);
        if set_aside {
            debug!(
                front = %self.front,
                head = clock.number,
                heads = HASH_FORM_RETRY_HEADS,
                "the node names its latest block by no hash, or refuses one: reading the listings \
                 at the latest block until the header is read again"
            );
            self.head_first_from.store(
                clock
                    .number
                    .saturating_add(HASH_FORM_RETRY_HEADS),
                Ordering::Relaxed,
            );
        }
        Ok(HeadRead { clock, listings, pinned: None })
    }

    /// The node's latest header: `None` where the node answers it with no block or with one
    /// that names no hash or number, an error where the request fails or what answers it is no
    /// JSON-RPC answer. It is read as JSON first, as the transport names one error for that and
    /// for a header of another shape.
    async fn latest_head(&self) -> Result<Option<LatestHead>, TransportError> {
        let header = self
            .provider
            .client()
            .request::<_, Option<serde_json::Value>>(
                "eth_getBlockByNumber",
                (BlockNumberOrTag::Latest, false),
            )
            .await?;
        Ok(header
            .and_then(|header| serde_json::from_value::<Header>(header).ok())
            .map(|header| LatestHead {
                number: header.number.to::<u64>(),
                hash: header.hash,
                ms: header.ms(),
                parent_hash: header.parent_hash,
            }))
    }

    /// Takes the listings of the pools left out for a pause off `served`, a poll's listings, and
    /// counts the pools the others are of (see [`Self::by_pool`]). What was kept of a door that is
    /// no longer among them goes too.
    fn leave_out_paused(&self, served: &mut Vec<(Listing, (U256, U256))>) -> usize {
        let doors: BTreeSet<_> = served
            .iter()
            .map(|(listing, _)| listing.door)
            .collect();
        self.kept_sides
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .retain(|(door, _), _| doors.contains(door));
        let now = Instant::now();
        let slow = self
            .slow
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        served.retain(|(listing, _)| {
            slow.get(&listing.read_apart())
                .copied()
                .flatten()
                .is_none_or(|until| until <= now)
        });
        let pools: BTreeSet<_> = served
            .iter()
            .map(|(listing, _)| listing.read_apart())
            .collect();
        pools.len()
    }

    /// The doors of `served`, each pool's by one `read` of its own, [`POOLS_AT_ONCE`] pools at a
    /// time, a listing that borrows counted as a pool of its own ([`ReadApart`]), and why they are
    /// not kept, where they are not. `served` may hold the listings of fewer than the `known` pools
    /// that are not left out: those the next block's state has an update of.
    ///
    /// A quote runs its pool's price feed, which the pool's creator chose: one pool can be slow to
    /// quote, or make the node fail the request that asks it. Each quote of a listing that borrows
    /// runs its lenders, so several of one pool asked together take several times as long as one.
    /// So where several are known, each pool's read is given [`Self::pool_timeout`], or what is
    /// left until `until` where that is less, and one that fails or runs out of it costs its own
    /// listings alone, on that poll, and is logged. The other pools' doors wait for it until then.
    /// One that runs out of its whole time twice in a row is left out for [`POOL_LEFT_OUT`] times
    /// as long ([`Self::leave_out_paused`]), so that the others do not wait for it on every poll:
    /// by default 10 s on Ethereum and 2.25 s on BNB Chain. One the node refuses sooner is asked
    /// again on the next. One whose turn comes after `until` is not asked, and each read begins
    /// with other pools, so that none is always the last. Nothing is kept of a read some pool's
    /// doors are missing from, so that they are asked again as soon as they may be. The read fails
    /// where one pool's fails fatally, and where all the `known` pools are asked and every one's
    /// fails: none is then held slow, since the node is. Where only part of them are asked and
    /// every one's fails, the read holds no door and does not fail ([`NotKept::Unanswered`]): a
    /// failed poll has the feed back off, and the updates of the pools not asked would go unseen
    /// meanwhile.
    async fn by_pool<R>(
        &self,
        served: &[(Listing, (U256, U256))],
        known: usize,
        until: Instant,
        read: impl Fn(Vec<(Listing, (U256, U256))>) -> R,
    ) -> Result<(Vec<DoorRead>, Option<NotKept>), FeedError>
    where
        R: Future<Output = Result<(Vec<DoorRead>, Option<NotKept>), FeedError>>,
    {
        let mut pools: BTreeMap<ReadApart, Vec<_>> = BTreeMap::new();
        for listing in served {
            pools
                .entry(listing.0.read_apart())
                .or_default()
                .push(*listing);
        }
        if pools.is_empty() {
            return read(Vec::new()).await;
        }
        let asked = pools.len();
        let mut pools: Vec<_> = pools.into_iter().collect();
        let first = self
            .first_pool
            .fetch_add(POOLS_AT_ONCE, Ordering::Relaxed);
        pools.rotate_left(first % asked);
        let reads = pools
            .into_iter()
            .map(|(apart, served)| {
                let listings: Vec<_> = served
                    .iter()
                    .map(|(listing, _)| listing.id)
                    .collect();
                let given = if known > 1 {
                    self.pool_timeout
                        .min(until.saturating_duration_since(Instant::now()))
                } else {
                    Duration::MAX
                };
                let read = read(served);
                let read = timeout(given, async move {
                    if given.is_zero() {
                        pending::<()>().await; // too late to ask it
                    }
                    read.await
                });
                async move { (apart, listings, given, read.await) }
            });
        let reads: Vec<_> = stream::iter(reads)
            .buffer_unordered(POOLS_AT_ONCE)
            .collect()
            .await;
        let mut doors = Vec::with_capacity(served.len());
        let mut kept = Vec::new();
        let mut failed = Vec::new();
        for (apart, listings, given, read) in reads {
            match read {
                Ok(Ok((read, not_kept))) => {
                    doors.extend(read);
                    kept.push(not_kept);
                    self.slow
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .remove(&apart);
                }
                Ok(Err(error @ FeedError::Fatal(_))) => return Err(error),
                Ok(Err(error)) => failed.push((apart, listings, error, false)),
                Err(_) => {
                    let error = FeedError::Connection(format!(
                        "Efficient PropAMM pool {} did not answer within {given:?}",
                        apart.0
                    ));
                    failed.push((apart, listings, error, given == self.pool_timeout));
                }
            }
        }
        if kept.is_empty() && asked == known {
            return Err(failed.swap_remove(0).2);
        }
        for (apart, listings, error, ran_out) in &failed {
            let (pool, _) = apart;
            if *ran_out {
                self.ran_out(*apart);
            }
            if self
                .warned
                .due(Fault::PoolNotRead(*apart))
            {
                warn!(
                    front = %self.front,
                    %pool,
                    ?listings,
                    %error,
                    "leaving out the listings of a pool until its doors are read again"
                );
            } else {
                debug!(
                    front = %self.front,
                    %pool,
                    ?listings,
                    %error,
                    "leaving out the listings of a pool: its doors were not read on this poll"
                );
            }
        }
        let Some(&not_kept) = kept.first() else {
            return Ok((doors, Some(NotKept::Unanswered)));
        };
        doors.sort_by_key(|door| door.listing);
        // One reason where every pool has it. Where they differ, some were answered by hash.
        let same = kept
            .iter()
            .all(|other| *other == not_kept);
        let not_kept = if same && (not_kept.is_some() || failed.is_empty()) {
            not_kept
        } else {
            Some(NotKept::AnsweredInPart)
        };
        Ok((doors, not_kept))
    }

    /// Holds `pool` slow, its doors' read having run out of its time: the second time in a row it
    /// is left out for a pause.
    fn ran_out(&self, apart: ReadApart) {
        let (pool, listing) = apart;
        let mut slow = self
            .slow
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let until = slow.get(&apart).copied().map(|last| {
            let pause = self.pool_timeout * POOL_LEFT_OUT;
            if last.is_none() {
                warn!(
                    front = %self.front,
                    %pool,
                    ?listing,
                    ?pause,
                    "leaving out a pool for a pause: its doors ran out of their time twice in a row"
                );
            } else {
                debug!(
                    front = %self.front,
                    %pool,
                    ?listing,
                    ?pause,
                    "leaving out a pool for another pause: its doors ran out of their time again"
                );
            }
            Instant::now() + pause
        });
        slow.insert(apart, until);
    }

    /// The third and fourth requests of a next-block read, and a fifth with a credit listing: the
    /// doors of `served` opened and sampled at the head under the next block's `clock` and
    /// `state` (see [`Self::open_doors`], [`Self::sample_next_block`]), and why they are not kept,
    /// where they are not. The head is named by its hash, or by its number, `by_number`, where
    /// `by_hash` names why it is not. A read by hash that fails is asked again by number, unless
    /// its failure is fatal; the node may answer that from another block of the number, so nothing
    /// of it is kept.
    async fn ask_doors(
        &self,
        served: Vec<(Listing, (U256, U256))>,
        by_hash: Result<BlockId, NotKept>,
        by_number: BlockId,
        clock: &FrontClock,
        moments: &NextMoments,
        state: &serde_json::Value,
    ) -> Result<(Vec<DoorRead>, Option<NotKept>), FeedError> {
        let served = &served;
        let ask = |block| async move {
            let (open, opened) = self
                .open_doors(served, block, Some((clock, state)))
                .await?;
            let (doors, sampled) = self
                .sample_next_block(&open, clock, moments, block, state)
                .await?;
            Ok::<_, FeedError>((doors, opened.and(sampled)))
        };
        let not_kept = match by_hash {
            Err(reason) => reason,
            Ok(by_hash) => match ask(by_hash).await {
                Ok((doors, Answered::Whole)) => return Ok((doors, None)),
                Ok((doors, Answered::InPart)) => return Ok((doors, Some(NotKept::AnsweredInPart))),
                // No other form of the read passes what ends the feed: a front on an
                // implementation its deployment does not name.
                Err(error @ FeedError::Fatal(_)) => return Err(error),
                Err(error) => {
                    debug!(
                        front = %self.front,
                        %error,
                        "the doors' read by the head's hash failed: asking by number"
                    );
                    NotKept::HashReadFailed
                }
            },
        };
        let (doors, _) = ask(by_number).await?;
        Ok((doors, Some(not_kept)))
    }

    /// The listings of `listings` the next block's state serves, and the state override their
    /// doors are asked under: a request at the latest block for where each listing's quote sits
    /// (by the slot rule, [`SLOT_RULE`]: its desk contract, its own two slots there) and, all at
    /// the head's block in one batch: the desk word and the pair's quote and firm words read from
    /// its desk contract, and its settings and live-source words from the front. No sources word
    /// is read: the fill reads the live source alone.
    ///
    /// A listing is served only from an answer that has no entry the parser could not read whole,
    /// and writes the listing's quote word with a stamp the next block fills: that block's, or the
    /// block before's where the listing and the word carry (the listing's carry life set and its
    /// fence not NONE, as the doors' samples read it) and the head holds that very word, under the
    /// desk epoch the head's desk word holds, on a desk the head has not stopped, and writes no
    /// slot of its desk contract but the pairs' words. A listing whose fill reads a print needs the
    /// price contract of its live source (the CREATE3 child of the front at the source's id, from
    /// the live-source word) written by that same answer, with no two entries disagreeing on one
    /// of its slots. A listing whose quote place or words the node does not answer, or whose slots
    /// no single answer covers, is left out (see [`NextBlock::take`]). Only these slots and
    /// accounts are overridden.
    async fn take_next_block(
        &self,
        listings: Vec<(Listing, (U256, U256))>,
        number: u64,
        pinned: Option<LatestHead>,
        next: &NextBlock,
    ) -> Result<NextTaken, FeedError> {
        let calls: Vec<_> = listings
            .iter()
            .map(|(listing, _)| SLOT_RULE.place_call(self.front, listing.desk))
            .collect();
        // Each listing's settings and live-source words of the front, then the desk word of each
        // desk contract once, then each listing's quote and firm words of its desk contract, all
        // at the head the maps are read against.
        let mut slots: Vec<(Address, U256)> = listings
            .iter()
            .flat_map(|(listing, _)| {
                [SETTINGS_WORD, PRICE_WORD]
                    .map(|word| (self.front, record_word_slot(listing.id, word)))
            })
            .collect();
        let record_words = slots.len();
        let desks: BTreeMap<u32, Address> = listings
            .iter()
            .map(|(listing, _)| (listing.desk, listing.desk_contract))
            .collect();
        slots.extend(
            desks
                .values()
                .map(|account| (*account, SLOT_RULE.head_slot())),
        );
        let desk_words = slots.len();
        slots.extend(
            listings
                .iter()
                .flat_map(|(listing, _)| {
                    let (quote, firm) = SLOT_RULE.pair_slots(listing.word_index);
                    let account = desks[&listing.desk];
                    [(account, quote), (account, firm)]
                }),
        );
        *self
            .next_request
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) =
            Some(NextRequest { calls: calls.clone(), slots: slots.clone() });
        // With them the front's implementation and the head's hash: what a read that asks no
        // door is checked on and matched by (see [`SampledOn`]). On BNB Chain also the head's
        // parent, whose milliseconds the chain's block time is checked against. At the head the
        // listings were read at by its hash, where they were, else by its number with its header.
        let spaced = self
            .next_block
            .as_ref()
            .is_some_and(|next_block| matches!(next_block.cadence, Cadence::Blocks { .. }));
        let by_number = || {
            let also =
                if spaced { Also::ImplementationAndHeads } else { Also::ImplementationAndHead };
            self.batch(
                BlockId::number(number),
                vec![Group { calls: calls.clone(), at: None, apart: Apart::No, parts: None }],
                &slots,
                also,
                None,
                None,
            )
        };
        let answers = match pinned {
            Some(latest) => {
                let also = if spaced {
                    Also::ImplementationAndParentOf(latest)
                } else {
                    Also::Implementation
                };
                match self
                    .batch(
                        BlockId::hash_canonical(latest.hash),
                        vec![Group {
                            calls: calls.clone(),
                            at: None,
                            apart: Apart::No,
                            parts: None,
                        }],
                        &slots,
                        also,
                        None,
                        None,
                    )
                    .await
                {
                    Ok(answers) => {
                        BatchAnswers { head: Some(latest.hash), head_ms: latest.ms, ..answers }
                    }
                    Err(error @ FeedError::Fatal(_)) => return Err(error),
                    Err(error) => {
                        debug!(
                            front = %self.front,
                            head = number,
                            %error,
                            "the listings' words by the head's hash failed: asking by number"
                        );
                        by_number().await?
                    }
                }
            }
            None => by_number().await?,
        };
        let BatchAnswers {
            groups,
            mut words,
            head: taken_at,
            head_ms,
            head_spacing_ms,
            implementation,
        } = answers;
        let places = groups
            .into_iter()
            .next()
            .flatten()
            .unwrap_or_default();
        let pair_words = words.split_off(desk_words.min(words.len()));
        let head_words: BTreeMap<u32, Result<U256, FeedError>> = desks
            .keys()
            .copied()
            .zip(words.split_off(record_words.min(words.len())))
            .collect();
        let mut words = words.into_iter();
        let mut pair_words = pair_words.into_iter();
        let mut wanted = Vec::with_capacity(listings.len());
        for (place, (listing, probes)) in (0..listings.len())
            .map(|i| places.get(i))
            .zip(&listings)
        {
            let (Some(settings), Some(price), Some(head_quote), Some(head_firm)) =
                (words.next(), words.next(), pair_words.next(), pair_words.next())
            else {
                return Err(FeedError::Parsing("the node answered too few storage reads".into()));
            };
            // The words the head holds, none of which may be unread: a carried word is taken only
            // where the head holds it.
            let head = match (head_words.get(&listing.desk), head_quote, head_firm) {
                (Some(Ok(desk)), Ok(quote), Ok(firm)) => Some(HeadWords {
                    desk: *desk,
                    quote: B256::from(quote),
                    firm: B256::from(firm),
                }),
                _ => None,
            };
            let quote = place
                .filter(|place| place.success)
                .zip(head)
                .and_then(|(place, head)| {
                    let slots = SLOT_RULE.slots(
                        &place.returnData,
                        desks[&listing.desk],
                        listing.word_index,
                        head,
                    )?;
                    Some((slots, head.desk))
                });
            let (Some((quote, desk)), Ok(settings)) = (quote, settings) else {
                wanted.push(None);
                continue;
            };
            let prints = matches!(field(settings, 228, 2), FENCE_PRINT | FENCE_SESSION);
            let contract = |id: u64| {
                u32::try_from(id)
                    .ok()
                    .filter(|id| *id != 0)
                    .map(|id| price_contract(self.front, id))
            };
            let mut needs = Vec::new();
            let mut live_source = None;
            if prints {
                // The source the fill reads: the live source's id, the copy's low 32 bits. The
                // fill reads no other: a listing's backup source is read only once a front op
                // makes it the live one, which no state map shows.
                let Ok(price) = price else {
                    wanted.push(None);
                    continue;
                };
                needs.extend(contract(field(price, 0, 32)));
                live_source = Some(price);
            }
            let read = TakenListing {
                listing: *listing,
                probes: *probes,
                settings,
                price: live_source,
                desk,
                slots: quote.clone(),
            };
            wanted.push(Some((Wanted { quote, carries: listing_carries(settings), needs }, read)));
        }
        let taken = next.take(
            wanted
                .iter()
                .flatten()
                .map(|(wanted, _)| wanted),
        );
        let mut results = taken.listings.into_iter();
        let mut read = Vec::new();
        let mut awaited = Vec::new();
        let mut pools: BTreeMap<Address, Vec<(Wanted, TakenFrom)>> = BTreeMap::new();
        let served = listings
            .into_iter()
            .zip(wanted)
            .filter_map(|((listing, probes), wanted)| {
                let taken = wanted.map(|wanted| (wanted, results.next()));
                let reason = match taken {
                    Some(((wanted, taken), Some(Ok(from)))) => {
                        pools
                            .entry(listing.pool)
                            .or_default()
                            .push((wanted, from));
                        read.push(taken);
                        return Some((listing, probes));
                    }
                    None | Some((_, None)) => NotCovered::Unread,
                    Some((_, Some(Err(not_taken)))) => {
                        if not_taken.is_awaited() {
                            awaited.push(listing);
                        }
                        NotCovered::from(not_taken)
                    }
                };
                telemetry::record_listing_not_covered(reason);
                debug!(
                    listing = listing.id,
                    desk = listing.desk,
                    reason = reason.why(),
                    "skipping listing"
                );
                None
            })
            .collect();
        // Each pool's calls name its own listings' words alone, of the answers taken above, so
        // what one maker writes adds nothing to another's.
        let pool_states = pools
            .into_iter()
            .map(|(pool, taken)| (pool, next.state_for(&taken)))
            .collect();
        Ok(NextTaken {
            served,
            state: taken.state,
            pool_states,
            listings: read,
            awaited,
            head: taken_at,
            head_ms,
            head_spacing_ms,
            implementation,
        })
    }

    /// The first request: the block, the front's implementation and clock, and every listing known
    /// of an approved desk with its door's address, at `latest`, named by its hash, or at the
    /// node's latest block; on BNB Chain also the parent's header of `latest`. With them the words
    /// that say which listings the next read asks for (see [`ListingFinder`]) and, where given, the
    /// calls and words of a next-block read's second request at that block (see
    /// [`NextRequest`]), whose answers are kept and not looked at here.
    async fn read_listings(
        &self,
        latest: Option<LatestHead>,
        prefetch: Option<NextRequest>,
    ) -> Result<(FrontClock, Vec<Listing>), FeedError> {
        let NextRequest { calls, slots } = prefetch.unwrap_or_default();
        let next = Group { calls, at: None, apart: Apart::No, parts: None };
        // One JSON-RPC batch with a read of the front's implementation slot, checked before any
        // answer is looked at: after an upgrade those answers may well fail in a way that hides
        // the cause. On BNB Chain also the parent's header, which the second request then finds
        // answered.
        let also = latest
            .filter(|_| self.chain == Chain::Bsc)
            .map_or(Also::Implementation, Also::ImplementationAndParentOf);
        let block =
            latest.map_or_else(BlockId::latest, |latest| BlockId::hash_canonical(latest.hash));
        let (clock, look) = self
            .first_request(block, self.finder.asks(), Vec::new(), next, &slots, also)
            .await?;
        Ok((clock, look.listings))
    }

    /// The first request at `block`, with `asks` of the listings, the reads of the `stops` beside
    /// them, and the calls of `beside`, the words at `slots` and what `also` names with them: the
    /// front's clock at the block, and all it answered of what the doors are read from, the calls
    /// of `beside` as its lenders'.
    async fn first_request(
        &self,
        block: BlockId,
        asks: Asks,
        stops: Vec<Call3>,
        beside: Group,
        slots: &[(Address, U256)],
        also: Also,
    ) -> Result<(FrontClock, Look), FeedError> {
        let asked = Instant::now();
        let mut calls = vec![
            self.block_number_call(),
            call(MULTICALL3_ADDRESS, getCurrentBlockTimestampCall {}.abi_encode()),
            call(MULTICALL3_ADDRESS, getChainIdCall {}.abi_encode()),
            call(self.factory, FRONTCall {}.abi_encode()),
            call(self.factory, DOOR_CODEHASHCall {}.abi_encode()),
            call(self.front, clockCall {}.abi_encode()),
            call(self.front, CELL_CODEHASHCall {}.abi_encode()),
            call(self.front, LANE_KINDCall {}.abi_encode()),
        ];
        // BaseTime is Base's: on Arbitrum and Robinhood (storage chains with clockMode 0) and on
        // builder chains (Ethereum, BNB Chain), the predeploy's address holds no code.
        if self.chain == Chain::Base {
            calls.push(call(BASE_TIME, timestampMsCall {}.abi_encode()));
        }
        // BNB Chain's millisecond precompile, which its fronts' clock mode 3 reads. Asked as the
        // front asks it.
        if self.chain == Chain::Bsc {
            calls.push(call(MS_PRECOMPILE, timestampMsCall {}.abi_encode()));
        }
        let head_calls = calls.len();
        for &id in &asks.listings {
            let listing = U24::from(id);
            calls.push(call(self.front, doorViewCall { listing }.abi_encode()));
        }
        for slots in asks.slots() {
            calls.push(call(self.front, extSloadsCall { slots }.abi_encode()));
        }
        let stops_from = calls.len();
        calls.extend(stops);
        let first = Group { calls, at: None, apart: Apart::No, parts: None };
        let (answers, approved_desks) = tokio::join!(
            self.batch(block, vec![first, beside], slots, also, None, None),
            self.desks.current()
        );
        let mut groups = answers?
            .groups
            .into_iter()
            .map(Option::unwrap_or_default);
        let mut answers = groups.next().unwrap_or_default();
        let lenders = Lenders { asked, answers: groups.next().unwrap_or_default() };
        let stops = answers.split_off(stops_from.min(answers.len()));
        let (head, asked) = answers.split_at(head_calls.min(answers.len()));
        let (views, words) = asked.split_at(asks.listings.len().min(asked.len()));
        let [block_number, timestamp, chain_id, factory_front, door_codehash, clock, rest @ ..] =
            head
        else {
            return Err(FeedError::Parsing("multicall answered too few calls".into()));
        };
        let [cell_codehash, lane_kind, rest @ ..] = rest else {
            return Err(FeedError::Parsing("multicall answered too few calls".into()));
        };
        let (base_time, precompile) = if self.chain == Chain::Bsc {
            let [precompile] = rest else {
                return Err(FeedError::Parsing("multicall answered too few calls".into()));
            };
            (&[][..], Some(precompile))
        } else {
            (rest, None)
        };
        let served = to_u64(decode::<getChainIdCall>(chain_id, "chain id")?, "chain id")?;
        if served != self.chain.id() {
            return Err(FeedError::Fatal(format!(
                "Efficient PropAMM: the RPC node serves chain {served}, not {}",
                self.chain
            )));
        }
        if factory_front.success && factory_front.returnData.is_empty() {
            return Err(FeedError::Connection(format!(
                "Efficient PropAMM: the listing-door factory {} has no code",
                self.factory
            )));
        }
        let found = decode::<FRONTCall>(factory_front, "factory's FRONT")?;
        if found != self.front {
            return Err(FeedError::Fatal(format!(
                "Efficient PropAMM: the listing-door factory {} serves front {found}, not {}",
                self.factory, self.front
            )));
        }
        // The doors' creation code hash is the factory's own answer: every door's address moves
        // with its code.
        let door_codehash = decode::<DOOR_CODEHASHCall>(door_codehash, "factory's DOOR_CODEHASH")?;
        // The code hash each maker's desk contract is created under, by the front itself from code
        // no upgrade of it changes: where the contracts stand follows from it.
        let cell_codehash = decode::<CELL_CODEHASHCall>(cell_codehash, "front's CELL_CODEHASH")?;
        let lane_kind = decode::<LANE_KINDCall>(lane_kind, "front's LANE_KIND")?;
        let expected = if self.chain == Chain::Ethereum {
            0u8
        } else if self.chain == Chain::Bsc {
            2
        } else {
            1
        };
        if lane_kind != U256::from(expected) {
            return Err(FeedError::Fatal(format!(
                "Efficient PropAMM: the front {} keeps its makers' updates in lane kind \
                 {lane_kind}, not {expected}, the kind of a front on {}",
                self.front, self.chain
            )));
        }
        let timing = decode::<clockCall>(clock, "front's clock")?;
        // A front on Ethereum reads the block's second (mode 0); one on BNB Chain that or the
        // millisecond precompile (mode 3), whose sub-second a block override sets (see
        // [`SubSecond::Precompile`]).
        let precompile_mode = timing.clockMode == U256::from(CLOCK_PRECOMPILE);
        if self.next_block.is_some() &&
            timing.clockMode != U256::from(CLOCK_SEAL) &&
            !(precompile_mode && self.chain == Chain::Bsc)
        {
            return Err(FeedError::Fatal(format!(
                "Efficient PropAMM: the front's clock mode {} is not one a front on Ethereum (0) \
                 or BNB Chain (0 or 3) runs",
                timing.clockMode
            )));
        }
        if self.next_block.is_none() {
            if self.chain == Chain::Base && timing.clockMode > U256::from(CLOCK_BLOCKS) {
                return Err(FeedError::Fatal(format!(
                    "Efficient PropAMM: the front's clock mode {} is not one a Base front runs",
                    timing.clockMode
                )));
            }
            if self.chain != Chain::Base && timing.clockMode != U256::from(CLOCK_SEAL) {
                return Err(FeedError::Fatal(format!(
                    "Efficient PropAMM: the front's clock mode {} is not one a front on {} runs \
                     (expected 0)",
                    timing.clockMode, self.chain
                )));
            }
        }
        let block_number =
            to_u64(decode::<getBlockNumberCall>(block_number, "block number")?, "block number")?;
        let timestamp =
            to_u64(decode::<getCurrentBlockTimestampCall>(timestamp, "timestamp")?, "timestamp")?;
        // In mode 3 the front reads the precompile's answer where it falls in the block's second,
        // as on mainnet. Any other answer (nothing, a failed call, a short word, a time of
        // another second) is one a node gives that does not run the precompile, and what it
        // answers under a block override cannot be told from the front's clock: the poll fails,
        // and nothing is served while the node answers so.
        let precompile = precompile.filter(|_| precompile_mode);
        if let Some(answer) = precompile {
            let in_second = ms_reading(answer).is_some_and(|ms| ms / 1000 == timestamp);
            if !in_second {
                return Err(FeedError::Connection(format!(
                    "Efficient PropAMM: BNB Chain's millisecond precompile answered {:?} (success \
                     {}) at block {block_number}, not a time in the block's second {timestamp}: \
                     the front's clock at the next block cannot be told",
                    answer.returnData, answer.success
                )));
            }
        }
        let mut found = Vec::new();
        // Counted by reason only on a chain whose builders land makers' updates (Ethereum, BNB
        // Chain): Base's listings left out go uncounted.
        let left_out = |reason: NotCovered| {
            if self.next_block.is_some() {
                telemetry::record_listing_not_covered(reason);
            }
        };
        for (&id, answer) in asks.listings.iter().zip(views) {
            let view = door_view(answer)?;
            // Bit 0 of its flags is cleared as a listing is retired, which keeps its pool, its desk
            // and its place in the front's slot map.
            if view.pool == Address::ZERO || view.flags & 1 == 0 {
                continue;
            }
            // Anyone can reserve a listing and post quotes to it, so a listing is served only
            // where its maker's desk contract is approved, on every chain. One bound to no desk
            // names id 0, at whose address the front puts no contract: no maker's to approve.
            let desk_contract = SLOT_RULE.account(self.front, cell_codehash, view.desk);
            if !approved_desks.contains(&desk_contract) {
                debug!(
                    listing = id,
                    desk = %desk_contract,
                    "skipping listing of a desk that is not approved"
                );
                left_out(NotCovered::DeskNotApproved);
                continue;
            }
            if !view_holds(&view) {
                if self.warned.due(Fault::ViewMoved(id)) {
                    warn!(
                        listing = id,
                        step_ppm = view.stepPpm,
                        "serving no quote of a listing whose view this build cannot read: the \
                         front answers other fields"
                    );
                }
                left_out(NotCovered::ViewMoved);
                continue;
            }
            // A credit listing fills an input past its pool's custody whole through the pool's own
            // preview, which may pay less than a smaller input and costs other gas: each of its
            // sizes is tagged by the path the front's own plan gives it at every moment sampled.
            // Mode 3 routes what the custody holds too, at a fraction of a route's gas, and is not
            // served, nor is a mode the front does not know today.
            let credit = match view.creditMode {
                0 => false,
                1 | 2 => true,
                mode => {
                    debug!(listing = id, credit_mode = mode, "skipping credit listing");
                    left_out(NotCovered::CreditMode);
                    continue;
                }
            };
            let tip_cap_wei = tip_cap_wei(view.tipCap);
            if tip_cap_wei.is_some_and(|cap| cap < self.min_tip_cap_wei) {
                if self
                    .warned
                    .due(Fault::TipCapUnderFloor(id))
                {
                    warn!(
                        listing = id,
                        tip_cap_wei = ?tip_cap_wei,
                        min_tip_cap_wei = %self.min_tip_cap_wei,
                        "serving no quote of a listing that caps the taker's tip under the feed's \
                         floor"
                    );
                }
                left_out(NotCovered::TipCapUnderFloor);
                continue;
            }
            found.push(Listing {
                id,
                view: keccak256(&answer.returnData),
                settings: keccak256(
                    DoorView {
                        word: U256::ZERO,
                        ticket: U256::ZERO,
                        depth: [U256::ZERO; 4],
                        bidFillMs: U48::ZERO,
                        askFillMs: U48::ZERO,
                        ..view
                    }
                    .abi_encode(),
                ),
                token0: view.token0,
                token1: view.token1,
                door: self
                    .factory
                    .create2(B256::from(U256::from(id)), door_codehash),
                runs_out_ms: runs_out_ms(view.word, &timing),
                tip_cap_wei,
                desk: view.desk,
                desk_contract,
                word_index: view.wordIndex,
                indices: (view.baseIndex, view.quoteIndex),
                credit,
                pool: view.pool,
                quote: Quote::of_view(view.word, view.depth[0]),
                pair_word: view.pairWord,
                step_ppm: u64::from(view.stepPpm),
            });
        }
        self.finder
            .take(&asks, words, block_number, approved_desks, cell_codehash);
        let clock = FrontClock::new(&timing, block_number, timestamp, None);
        let source_ms = match clock.source() {
            None => None,
            Some(source) if source == MS_PRECOMPILE => precompile.and_then(ms_reading),
            Some(_) => base_time.first().and_then(ms_reading),
        };
        let clock = FrontClock::new(&timing, block_number, timestamp, source_ms);
        Ok((clock, Look { listings: found, stops, lenders }))
    }

    /// The second request: the front's implementation and each listing's settings, session, source
    /// and live-source words at the block, which of `listings` have a door of this front's, its
    /// base, and the most each side fills, with what a credit listing's pool pays of its own tokens
    /// on each, the lender steps it can take and how many lenders it has. A SESSION listing whose
    /// session word the node did not answer, or whose two phases stand less than two seconds apart,
    /// is left out (see the module doc of `efficient_prop`); so is a listing reading a print bound
    /// to a source not approved, or whose source word is unread, a tied listing, and one reading a
    /// print whose live source's copy is unread. A listing reading a print from a guarded source
    /// keeps that source's lane.
    ///
    /// On a chain whose builders land makers' updates, `next` is the next block's clock and the
    /// state override of the listings it serves (see [`Self::take_next_block`]): the doors are
    /// asked under both, and a listing reading a print from a guarded source is left out, since
    /// that chain's sources are price contracts and no lane holds a print there. A node that
    /// refuses or ignores the next block's overrides fails the read. Beside the doors, whether
    /// the node answered every word asked for them: an unread session, sources or live-source
    /// word leaves its listing out of this read alone ([`Answered`]).
    async fn open_doors(
        &self,
        listings: &[(Listing, (U256, U256))],
        block: BlockId,
        next: Option<(&FrontClock, &serde_json::Value)>,
    ) -> Result<(Vec<OpenDoor>, Answered), FeedError> {
        let mut calls = Vec::with_capacity(listings.len() * DOOR_CALLS);
        let mut slots = Vec::with_capacity(listings.len() * RECORD_WORDS);
        for (Listing { id, token0, token1, door, .. }, (probe0, probe1)) in listings {
            calls.extend([
                call(*door, FRONTCall {}.abi_encode()),
                call(*door, LISTINGCall {}.abi_encode()),
                call(*door, BASECall {}.abi_encode()),
                call(
                    *door,
                    quoteFillableCall { tokenIn: *token0, tokenOut: *token1, amountIn: *probe0 }
                        .abi_encode(),
                ),
                call(
                    *door,
                    quoteFillableCall { tokenIn: *token1, tokenOut: *token0, amountIn: *probe1 }
                        .abi_encode(),
                ),
            ]);
            slots.extend([
                record_word_slot(*id, SETTINGS_WORD),
                record_word_slot(*id, SESSION_WORD),
                record_word_slot(*id, SOURCES_WORD),
                record_word_slot(*id, PRICE_WORD),
                record_word_slot(*id, BOARD_WORDS[0]),
                record_word_slot(*id, BOARD_WORDS[1]),
            ]);
        }
        // After the doors, what each credit listing's pool pays of its own tokens on the bid and
        // on the ask, followed by the `swapSteps(..., 0)` capability probes in both directions, and
        // last how many lenders each listing's pool has.
        let credit_count = listings
            .iter()
            .filter(|(listing, _)| listing.credit)
            .count();
        calls.extend(
            listings
                .iter()
                .filter(|(listing, _)| listing.credit)
                .flat_map(|(listing, _)| {
                    let (base, quote) = listing.indices;
                    let pair = (U256::from(base) << 8usize) | (U256::from(quote) << 12usize);
                    [1u8, 0].map(|side| {
                        let room = laneStateOfCall { sidePair: pair | U256::from(side) };
                        call(listing.pool, room.abi_encode())
                    })
                }),
        );
        calls.extend(
            listings
                .iter()
                .filter(|(listing, _)| listing.credit)
                .flat_map(|(listing, _)| {
                    [(listing.token0, listing.token1), (listing.token1, listing.token0)].map(
                        |(token_in, token_out)| {
                            let cap = swapStepsCall {
                                tokenIn: token_in,
                                tokenOut: token_out,
                                amountIn: U256::ZERO,
                            };
                            call(listing.pool, cap.abi_encode())
                        },
                    )
                }),
        );
        calls.extend(
            listings
                .iter()
                .map(|(listing, _)| call(listing.pool, venueCountCall {}.abi_encode())),
        );
        calls.extend(
            listings
                .iter()
                .filter(|(listing, _)| listing.credit)
                .map(|(listing, _)| call(listing.pool, routerCall {}.abi_encode())),
        );
        // The implementation again, at the block every door is read at: the first request's read
        // at the latest block may have come from another backend than its listings.
        let at = next.map(|(clock, _)| clock.read_at());
        let BatchAnswers { groups, words, .. } = self
            .batch(
                block,
                vec![Group { calls, at, apart: Apart::OfAll, parts: None }],
                &slots
                    .iter()
                    .map(|slot| (self.front, *slot))
                    .collect::<Vec<_>>(),
                Also::Implementation,
                next.map(|(clock, _)| clock),
                next.map(|(_, state)| state),
            )
            .await?;
        let answers = groups.into_iter().next().flatten();
        if next.is_some() && answers.is_none() {
            return Err(refused_next_block());
        }
        let answers = answers.unwrap_or_default();
        let (answers, credit_views) = answers.split_at(
            answers
                .len()
                .min(listings.len() * DOOR_CALLS),
        );
        // The pools' calls cost little. Where no door answered any of its own, the node grants an
        // `eth_call` too little for one, which says nothing of any listing.
        if !answers.is_empty() && answers.iter().all(|call| !call.success) {
            return Err(FeedError::Connection(format!(
                "Efficient PropAMM listing doors: none of {} answered any call",
                listings.len()
            )));
        }
        let (own, rest) = credit_views.split_at(credit_views.len().min(credit_count * 2));
        let (cap_views, counts) = rest.split_at(rest.len().min(credit_count * 2));
        let mut own = own.iter().map(|answer| {
            decode::<laneStateOfCall>(answer, "pool's laneStateOf")
                .map_or(U256::ZERO, |state| state.room)
        });
        let (counts, routers) = counts.split_at(counts.len().min(listings.len()));
        let mut caps = cap_views.iter();
        let mut routers = routers
            .iter()
            .map(|answer| whole::<routerCall>(answer).filter(|router| !router.is_zero()));
        let mut counts = counts.iter().map(|answer| {
            whole::<venueCountCall>(answer)
                .and_then(|count| u8::try_from(count).ok())
                .filter(|&count| count <= MAX_LENDERS)
        });
        let mut words = words.into_iter();
        let mut open = Vec::new();
        let mut answered = Answered::Whole;
        for ((listing, (probe0, probe1)), answers) in listings
            .iter()
            .zip(answers.chunks(DOOR_CALLS))
        {
            let (
                [front, id, base, fill0, fill1],
                Some(settings),
                Some(session),
                Some(sources),
                Some(price),
                Some(bid_board),
                Some(ask_board),
            ) = (
                answers,
                words.next(),
                words.next(),
                words.next(),
                words.next(),
                words.next(),
                words.next(),
            )
            else {
                return Err(FeedError::Parsing("multicall answered too few calls".into()));
            };
            let mut own_out = || {
                listing
                    .credit
                    .then(|| own.next())
                    .flatten()
                    .unwrap_or_default()
            };
            let (bid_own_out, ask_own_out) = (own_out(), own_out());
            let (cap0, cap1) =
                if listing.credit { (caps.next(), caps.next()) } else { (None, None) };
            let lenders = counts.next().flatten();
            let router = listing
                .credit
                .then(|| routers.next())
                .flatten()
                .flatten();
            // An unread board word leaves its side sampled as it would be with no post: its
            // boundaries move sizes only, so the read is whole without them.
            let (bid_board, ask_board) = (bid_board.ok(), ask_board.ok());
            let Ok(settings) = settings else {
                answered = Answered::InPart;
                debug!(listing = listing.id, "skipping listing whose settings word is unread");
                continue;
            };
            if session.is_err() || sources.is_err() || price.is_err() {
                answered = Answered::InPart;
            }
            let prints = matches!(field(settings, 228, 2), FENCE_PRINT | FENCE_SESSION);
            // A listing reading a print fills at its source's answer, and a source's code can tell
            // a fill from a quote: the listing is served only where each source it is bound to is
            // approved (see the module's Pricing), its binding read at this block.
            if prints &&
                !sources
                    .as_ref()
                    .is_ok_and(|w10| self.approves(*w10))
            {
                let bound = sources
                    .as_ref()
                    .ok()
                    .map(|w10| (field(*w10, 0, 32), field(*w10, 32, 32)));
                debug!(
                    listing = listing.id,
                    sources = ?bound,
                    "skipping listing reading a print from a source not approved, or unread"
                );
                continue;
            }
            // A tied listing is not served: it walks its maker's ladder from its print rather than
            // its word, which no few samples bound over a book's life. Nor is one reading a print
            // whose live source's copy is unread, which names the source's lane and its guard.
            let tied = field(settings, 228, 4) == TIED_SCOPES;
            let price = price.as_ref().ok().copied();
            if prints && (tied || price.is_none()) {
                debug!(
                    listing = listing.id,
                    tied,
                    "skipping tied listing, or one reading a print whose live source's copy is unread"
                );
                continue;
            }
            // A guarded source prices a fill's side at the worst of the prints its lane holds: its
            // lane, the copy's low 160 bits, is asked how long it holds one (see `sample`).
            let guarded_lane = price
                .filter(|price| prints && price.bit(GUARD_BIT))
                .map(|price| Address::from_word(B256::from(price)));
            // A SESSION listing is served in both its phases (see the module doc of
            // `efficient_prop`), and left out where its session word is unread or its closed phase
            // begins less than two seconds after its print's maximum age: the door refuses every
            // size between the phases, and the asks of the print's life, one a second, could miss a
            // shorter gap.
            let closed_after_s = session
                .as_ref()
                .ok()
                .map(|session| field(*session, 0, 16));
            let max_age_ms = field(settings, 48, 16);
            if field(settings, 228, 2) == FENCE_SESSION &&
                closed_after_s.is_none_or(|after| after != 0 && after * 1000 < max_age_ms + 2000)
            {
                debug!(
                    listing = listing.id,
                    ?closed_after_s,
                    max_age_ms,
                    "skipping SESSION listing: session word unread, or phases under 2 s apart"
                );
                continue;
            }
            if front.returnData.is_empty() {
                debug!(listing = listing.id, door = %listing.door, "listing has no door yet");
                continue;
            }
            let front = decode::<FRONTCall>(front, "door's FRONT");
            let id = decode::<LISTINGCall>(id, "door's LISTING");
            let base = decode::<BASECall>(base, "door's BASE");
            let (Ok(front), Ok(id), Ok(base)) = (front, id, base) else {
                warn!(
                    listing = listing.id,
                    door = %listing.door,
                    "skipping door that does not answer as one"
                );
                continue;
            };
            if front != self.front || id != U24::from(listing.id) {
                warn!(
                    listing = listing.id,
                    door = %listing.door,
                    %front,
                    door_listing = %id,
                    "skipping door that names another front or listing"
                );
                continue;
            }
            // A chain whose builders land makers' updates has no guarded source: its sources are
            // price contracts, and no lane holds a replaced print there.
            if next.is_some() && guarded_lane.is_some() {
                debug!(
                    listing = listing.id,
                    "skipping listing reading a print from a guarded source on a chain whose \
                     builders land makers' updates"
                );
                continue;
            }
            // The quote the fill reads: the one the next block's state map writes to the listing's
            // pair slot, where the read is of a next block, else the head's.
            let (slot, _) = SLOT_RULE.pair_slots(listing.word_index);
            let signed = next
                .and_then(|(_, state)| written_quote(state, listing.desk_contract, slot))
                .unwrap_or(listing.quote);
            let side = |answer: &Call3Result, probe: U256, board: Option<U256>, bid: bool| {
                let (fillable, fillable_out) =
                    decode::<quoteFillableCall>(answer, "door's quoteFillable")
                        .map_or((U256::ZERO, U256::ZERO), |fill| {
                            (fill.fillableAmountIn, fill.amountOut)
                        });
                let walk = board.and_then(|board| {
                    SideWalk::of(&signed, bid, listing.pair_word, board, listing.step_ppm)
                });
                let own_out = if bid { bid_own_out } else { ask_own_out };
                OpenSide { fillable, fillable_out, own_out, probe, walk }
            };
            // `fill0` sells token0 and `fill1` token1: the bid's is the one selling the base.
            let (quote, bid, ask, step_mode) = if base == listing.token0 {
                let mode = if listing.credit {
                    SwapStepsMode::from_answers(cap0, cap1)
                } else {
                    SwapStepsMode::Legacy
                };
                (
                    listing.token1,
                    side(fill0, *probe0, bid_board, true),
                    side(fill1, *probe1, ask_board, false),
                    mode,
                )
            } else if base == listing.token1 {
                let mode = if listing.credit {
                    SwapStepsMode::from_answers(cap1, cap0)
                } else {
                    SwapStepsMode::Legacy
                };
                (
                    listing.token0,
                    side(fill1, *probe1, bid_board, true),
                    side(fill0, *probe0, ask_board, false),
                    mode,
                )
            } else {
                warn!(
                    listing = listing.id,
                    door = %listing.door,
                    %base,
                    "skipping door whose base is not in its pair"
                );
                continue;
            };
            open.push(OpenDoor {
                listing: listing.id,
                door: listing.door,
                base,
                quote,
                runs_out_ms: listing.runs_out_ms,
                bid,
                ask,
                prints,
                guarded_lane,
                indices: listing.indices,
                min_fill: amount24(field(settings, 160, 24)),
                tip_cap_wei: listing.tip_cap_wei,
                carries: listing_carries(settings),
                credit: listing.credit,
                stock: listing.pair_word.bit(PAIR_ASSET_BIT),
                step_mode,
                lenders,
                router,
                pool: listing.pool,
            });
        }
        Ok((open, answered))
    }

    /// The third request: every open door's quotes at each side's sampled sizes, at the read's
    /// block, and again under block overrides at the last block of its life on the front's clock
    /// (see [`FrontClock`]): the book's, before `until_ms`, or, where its word runs out sooner
    /// ([`runs_out_ms`]), its word's. A listing reading a print is asked through the book's life,
    /// as below, which finds where its word or its print ends.
    ///
    /// A listing's levels do not age: its word prices the same at every block of its life, and a
    /// maker's bucket only refills. So each size is sampled at the read and at the life's last
    /// block, keeping the least, or no sample where the door refuses it at either; a listing
    /// reading a print is sampled further, as below.
    ///
    /// A listing reading a print from a guarded source fills each side at the worst for its taker
    /// of the prints the source's lane holds: a print a post replaced is held for the lane's
    /// `HOLD_MS` on the fronts' clock, so where a post moved the price at or before the read, the
    /// door quotes that side less while the replaced print is held and more once its hold ends,
    /// past an output bound it then refuses. A post the read saw was made at or before it, so its
    /// hold ends at the latest `HOLD_MS` after the read: each size of both sides is also asked at
    /// every block after the read's through the first at or past that, kept at the least and
    /// dropped where it is refused at any; from there the price moves one way again. The lane's
    /// `HOLD_MS` is known before the sizes are asked ([`Self::lane_holds`]).
    ///
    /// A listing that reads a price print (its fence kind PRINT or SESSION) fills only while the
    /// front takes that print, and no later print is assumed: past the print's window or the
    /// listing's maximum age the door refuses every size. A SESSION listing fills on the old print
    /// again in its closed phase, which on every one sampled begins at least two seconds later (see
    /// [`Self::open_doors`]); its quote does not fall with the clock there. On a listing reading a
    /// print each side is also asked, at the last block of each second of the life between the
    /// read's block and its last ([`FrontClock::seconds_until`]), whether the door still fills its
    /// smallest and its largest size; the life's end asks it too. The front refuses every size
    /// while it refuses the print, so a door that fills either size at an ask took the print there,
    /// and where it refuses both at an ask the print's life ends within the book's. A size refused
    /// at an ask within the side's life while the other fills is refused for a reason of its own
    /// (the least fill under the listing's minimum as the print moves), and is not quoted. These
    /// asks share one group a second with every other side reading a print.
    ///
    /// A side whose print lapses within the book's life gets a life of its own: a fourth request
    /// asks every size of it at the last ask the print lived through and at each block between
    /// that ask and the next ([`FrontClock::blocks_between`]), sharing one group a block with every
    /// other such side. Its life ends one millisecond after the last of those blocks the door fills
    /// at, run without a gap from the first (`DoorRead::bid_until_ms`); its samples are the least
    /// at the read and at those blocks, so the price bound above holds over its own life. Where the
    /// next ask's answer is unknown, or it comes sooner than `min_side_ms` after `start_ms` (no
    /// route priced from the book could be sent and land within the side's life), the fourth
    /// request is not made and the side lives to the read alone, which the assembler leaves
    /// out.
    ///
    /// On a credit listing each size is asked of the front's `quoteFrom` with `PLAN_ONLY`, and
    /// those that decide of the door's quote beside it ([`SideAsk`]), and tagged by [`classify`] at
    /// each: a custody size whose plan disagrees with the door at any moment is no sample, and one
    /// whose path differs between two is left out ([`over_both`]). Its sides that may route are
    /// first asked how far they reach at the read's block ([`Self::reaches`]), and are run custody
    /// sizes then routed sizes ([`stepped`]), its custody sizes alone where its route is not quoted
    /// ([`Self::pool_to_quote`], [`custody_run`]). Every door's pool is asked its views at the
    /// block ([`pool_views`]): a door they do not let be quoted is left out of the read, and no
    /// other door is.
    ///
    /// A node that refuses the override or runs it at another moment on the front's clock (caught
    /// by the reads of the clock under it, see [`DoorsReader::batch`]) leaves a side its samples
    /// at the read, which hold for the life on a listing that reads no print. On a side reading a
    /// print the asks are then unknown, so it lives to the read alone, which no book serves: such a
    /// node is warned of.
    async fn sample(
        &self,
        doors: &[OpenDoor],
        clock: &FrontClock,
        start_ms: u64,
        until_ms: u64,
        min_side_ms: u64,
    ) -> Result<Vec<DoorRead>, FeedError> {
        if doors.is_empty() {
            return Ok(Vec::new());
        }
        // A credit listing's route fills sizes its door's most-fillable read does not report:
        // each side that may route is first asked how far it reaches, at the read's block, where
        // the last read doesn't say.
        let block = BlockId::number(clock.number);
        // Neither is dropped where the other fails: a lane's answer is kept for the next poll.
        let (asks, holds_ms) =
            join(self.side_asks(doors, None, clock, block, None), self.lane_holds(doors, block))
                .await;
        let (asks, holds_ms) = (asks?, holds_ms?);
        let sample = |doors, asks| {
            self.sample_asked(doors, asks, &holds_ms, clock, start_ms, until_ms, min_side_ms)
        };
        let mut reads = sample(doors.to_vec(), asks).await?;
        let (again, asks) = self.unsettled(&mut reads);
        if !again.is_empty() {
            reads.extend(sample(again, asks).await?);
            reads.sort_by_key(|read| read.door.listing);
        }
        Ok(self.keep(reads))
    }

    /// [`Self::sample`] with the sides of `doors` asked by `to_ask`, the bid then the ask of each.
    #[expect(clippy::too_many_arguments, reason = "a read's moments and what it asks at them")]
    async fn sample_asked(
        &self,
        doors: Vec<OpenDoor>,
        to_ask: Vec<AskedSide>,
        holds_ms: &BTreeMap<Address, u64>,
        clock: &FrontClock,
        start_ms: u64,
        until_ms: u64,
        min_side_ms: u64,
    ) -> Result<Vec<SampledDoor>, FeedError> {
        let doors = &doors[..];
        let block = BlockId::number(clock.number);
        // The life ends before `until_ms`: its last block is the last before it.
        let until = clock.at_or_before(until_ms.saturating_sub(1));
        // Each door's own life's end, and its last block.
        let ends: Vec<(u64, At)> = doors
            .iter()
            .map(|door| {
                if door.prints || door.runs_out_ms >= until_ms {
                    (until_ms, until)
                } else {
                    let end_ms = door.runs_out_ms;
                    (end_ms, clock.at_or_before(end_ms.saturating_sub(1)))
                }
            })
            .collect();
        // Per door and side: what it is asked, its calls at the read and at a later moment, and on
        // a guarded source every block of the lane's hold after the read's and the first past it:
        // a print a post replaced at or before the read prices the side there, worse for its
        // taker, and from the hold's end on it pays more, past an output bound the door then
        // refuses.
        let mut sides = Vec::with_capacity(doors.len() * 2);
        for (door, asks) in doors.iter().zip(to_ask.chunks(2)) {
            for (asked, bid) in asks.iter().zip([true, false]) {
                let [first, later] = asked.ask.calls(self, door, bid);
                let edges: Vec<At> = door
                    .guarded_lane
                    .map(|lane| {
                        let hold_ms = holds_ms
                            .get(&lane)
                            .copied()
                            .unwrap_or(MAX_HOLD_MS);
                        clock
                            .blocks_held(hold_ms, &until)
                            .into_iter()
                            .filter(|at| *at != until)
                            .collect()
                    })
                    .unwrap_or_default();
                sides.push((asked, first, later, edges));
            }
        }
        // One group at the block, one at each life's end, asking only the sides that live to it,
        // and one per block of a guarded source's hold, asking only the sides it holds.
        let all: Vec<_> = sides
            .iter()
            .flat_map(|(_, first, ..)| first.iter().cloned())
            .collect();
        // At the block each door's pool is asked its views, after every quote.
        let quotes = all.len();
        let at_block_calls = all
            .into_iter()
            .chain(doors.iter().flat_map(pool_views))
            .collect();
        let parts = self.parts(doors);
        let mut groups =
            vec![Group { calls: at_block_calls, at: None, apart: Apart::OfAll, parts }];
        // Per side, its place in the group of its life's end: the group and its first call there.
        let mut end_places = Vec::with_capacity(sides.len());
        let mut end_groups: BTreeMap<At, (usize, Vec<Call3>)> = BTreeMap::new();
        for (s, (_, _, calls, _)) in sides.iter().enumerate() {
            let next = end_groups.len();
            let (group, asked) = end_groups
                .entry(ends[s / 2].1)
                .or_insert_with(|| (next, Vec::new()));
            end_places.push((*group, asked.len()));
            asked.extend(calls.iter().cloned());
        }
        let end_count = end_groups.len();
        let mut end_groups: Vec<_> = end_groups
            .into_iter()
            .map(|(at, (group, calls))| {
                (group, Group { calls, at: Some(at), apart: Apart::OfAll, parts })
            })
            .collect();
        end_groups.sort_by_key(|(group, _)| *group);
        groups.extend(
            end_groups
                .into_iter()
                .map(|(_, group)| group),
        );
        let edges_from = groups.len();
        let mut edges: BTreeMap<At, (usize, Vec<usize>)> = BTreeMap::new();
        for (i, (.., side_edges)) in sides.iter().enumerate() {
            for edge in side_edges {
                edges
                    .entry(*edge)
                    .or_default()
                    .1
                    .push(i);
            }
        }
        for (at, (group, members)) in &mut edges {
            *group = groups.len();
            let calls = members
                .iter()
                .flat_map(|&i| sides[i].2.iter().cloned())
                .collect();
            groups.push(Group { calls, at: Some(*at), apart: Apart::OfAll, parts });
        }
        // Then one group a second of the life between the read and its end, asking every side
        // that reads a print for its smallest and its largest size: `probed[s]` is side `s`'s
        // places in each, one where it has one size.
        let mut probed = vec![None; sides.len()];
        let mut probes = Vec::new();
        // Each side's largest size that its door or its route was seen to fill: a credit listing's
        // last can be the one its route refused.
        let largest: Vec<usize> = sides
            .iter()
            .enumerate()
            .map(|(s, (asked, ..))| {
                let (door, bid) = (&doors[s / 2], s % 2 == 0);
                let side = if bid { &door.bid } else { &door.ask };
                let most = side.fillable.max(asked.reach.size);
                asked
                    .ask
                    .sizes
                    .partition_point(|size| *size <= most)
                    .saturating_sub(1)
            })
            .collect();
        for (s, (_, _, calls, _)) in sides.iter().enumerate() {
            if let (true, Some(smallest), Some(large)) =
                (doors[s / 2].prints, calls.first(), calls.get(largest[s]))
            {
                let small = probes.len();
                probes.push(smallest.clone());
                if largest[s] > 0 {
                    probes.push(large.clone());
                }
                probed[s] = Some((small, probes.len() - 1));
            }
        }
        let seconds = if probes.is_empty() { Vec::new() } else { clock.seconds_until(until_ms) };
        for at in &seconds {
            groups.push(Group { calls: probes.clone(), at: Some(*at), apart: Apart::OfAll, parts });
        }
        let BatchAnswers { groups: answers, .. } = self
            .batch(block, groups, &[], Also::Nothing, Some(clock), None)
            .await?;
        let mut answers = answers.into_iter();
        let at_block = answers
            .next()
            .flatten()
            .unwrap_or_default();
        let at_ends: Vec<_> = answers
            .by_ref()
            .take(end_count)
            .collect();
        // A side's answers at its life's end, its quotes and then on a credit listing its plans;
        // `None` where unknown.
        let at_end = |s: usize| {
            let (group, first) = end_places[s];
            at_ends
                .get(group)?
                .as_deref()?
                .get(first..first + sides[s].2.len())
        };
        let at_edges: Vec<_> = answers
            .by_ref()
            .take(edges.len())
            .collect();
        let at_seconds: Vec<_> = answers.collect();
        if at_ends.iter().any(Option::is_none) {
            debug!(
                "the node refused, ignored or failed a call under a block override, or ran it at \
                 another moment on the front's clock; samples hold only on listings that cannot age"
            );
            let print_unknown =
                (0..sides.len()).any(|s| doors[s / 2].prints && at_end(s).is_none());
            if print_unknown && self.warned.due(Fault::NoLaterQuote) {
                warn!(
                    front = %self.front,
                    block = clock.number,
                    "leaving out listings that read a price print: the node refused, ignored or \
                     failed an `eth_call` under a block override, so no quote at a later block is \
                     known"
                );
            }
        }
        // Each door's pool's views at the block ([`pool_views`]).
        let mut pools = views_of(
            doors,
            at_block
                .get(quotes..)
                .unwrap_or_default(),
        );
        // Each side's answers in each group, by position: its quotes, then on a credit listing
        // its plans.
        let mut offsets = Vec::with_capacity(sides.len());
        let mut offset = 0;
        for (_, calls, ..) in &sides {
            offsets.push(offset);
            offset += calls.len();
        }
        // Per side, its place in each hold block's group it is asked in, and that block.
        let mut edge_offsets = vec![Vec::new(); sides.len()];
        for (at, (group, members)) in &edges {
            let mut offset = 0;
            for &i in members {
                edge_offsets[i].push((*group - edges_from, offset, *at));
                offset += sides[i].2.len();
            }
        }
        // On a side that reads a print: at each second's ask and at the life's end, whether the
        // door fills its smallest and its largest size, `None` where that is unknown.
        let asks: Vec<Vec<Option<(bool, bool)>>> = (0..sides.len())
            .map(|s| {
                probed[s].map_or_else(Vec::new, |(small, large)| {
                    let end = at_end(s).map(|side| {
                        (quoted(&side[0]).is_some(), quoted(&side[largest[s]]).is_some())
                    });
                    at_seconds
                        .iter()
                        .map(|answers| {
                            answers.as_deref().map(|answers| {
                                (
                                    quoted(&answers[small]).is_some(),
                                    quoted(&answers[large]).is_some(),
                                )
                            })
                        })
                        .chain(std::iter::once(end))
                        .collect()
                })
            })
            .collect();
        // The asks' blocks, in their order: each second's, then the life's end.
        let checkpoints: Vec<At> = seconds
            .iter()
            .copied()
            .chain(std::iter::once(until))
            .collect();
        // The front refuses every size while it refuses the print, so the print lives through
        // each ask at which the door fills either size. Where a side's print lapses within the
        // life (the door fills neither at an ask), it lived through the ask before, and maybe
        // through some of the blocks after: that ask's block and each block between it and the
        // next are asked every size of the side in a fourth request, so that the side's own life
        // ends at its print's last block, not up to a second sooner. Per side reading a print
        // whose print lapses within the life: how many asks it lived through, and the blocks
        // asked. Not asked where the next ask's answer is unknown, or comes too soon for a route
        // to be sent and land: the side then lives to the read alone, which no book serves.
        let mut refined: Vec<Option<(usize, Vec<At>)>> = vec![None; sides.len()];
        let mut refine: BTreeMap<At, (usize, Vec<usize>)> = BTreeMap::new();
        for (s, side_asks) in asks.iter().enumerate() {
            let alive = side_asks
                .iter()
                .take_while(|ask| matches!(ask, Some((small, large)) if *small || *large))
                .count();
            if probed[s].is_none() || alive == checkpoints.len() {
                continue;
            }
            let next = checkpoints[alive];
            if side_asks[alive].is_none() || next.ms < start_ms.saturating_add(min_side_ms) {
                refined[s] = Some((alive, Vec::new()));
                continue;
            }
            let last = alive
                .checked_sub(1)
                .map(|k| checkpoints[k]);
            let from = last.unwrap_or_else(|| clock.read_at());
            let blocks: Vec<At> = last
                .into_iter()
                .chain(clock.blocks_between(&from, &next))
                .collect();
            for at in &blocks {
                refine.entry(*at).or_default().1.push(s);
            }
            refined[s] = Some((alive, blocks));
        }
        let mut refine_groups = Vec::with_capacity(refine.len());
        for (at, (group, members)) in &mut refine {
            *group = refine_groups.len();
            let calls = members
                .iter()
                .flat_map(|&i| sides[i].2.iter().cloned())
                .collect();
            refine_groups.push(Group { calls, at: Some(*at), apart: Apart::OfSome, parts });
        }
        let at_refine = if refine_groups.is_empty() {
            Vec::new()
        } else {
            self.batch(
                BlockId::number(clock.number),
                refine_groups,
                &[],
                Also::Nothing,
                Some(clock),
                None,
            )
            .await?
            .groups
        };
        // Per side, its place in each of the fourth request's groups it is asked in, in the order
        // of their blocks.
        let mut refine_offsets = vec![Vec::new(); sides.len()];
        for (at, (group, members)) in &refine {
            let mut offset = 0;
            for &i in members {
                refine_offsets[i].push((*group, offset, *at));
                offset += sides[i].2.len();
            }
        }
        let mut reads = Vec::with_capacity(doors.len());
        for (d, door) in doors.iter().enumerate() {
            let views = pools.next().unwrap_or_default();
            let Ok(pool_plan) = self.pool_to_quote(door, views) else {
                continue;
            };
            let take = |s: usize, bid: bool| -> (ClassifiedSamples, bool, u64, bool) {
                let (AskedSide { ask, .. }, first_calls, calls, _) = &sides[s];
                let call_count = calls.len();
                // One group's answers for the side, each size with its path and optional step
                // class.
                let classified = |answers: &[Call3Result], later: bool| {
                    ask.classified(answers, later, door, Some(&pool_plan), bid)
                };
                // Where its print lapses within the book's life, the side's own life ends at the
                // last block the fourth request found its print living, run without a gap from
                // the last ask it lived through: the read's block where none.
                let (lives_to, lived): (Option<At>, Vec<&[Call3Result]>) = match &refined[s] {
                    None => (None, Vec::new()),
                    Some(_) => {
                        let mut last = None;
                        let mut lived = Vec::new();
                        for &(group, offset, at) in &refine_offsets[s] {
                            let Some(answers) = at_refine[group].as_deref() else {
                                break;
                            };
                            let side = &answers[offset..offset + call_count];
                            if !side
                                .iter()
                                .take(ask.ends.len())
                                .any(|answer| quoted(answer).is_some())
                            {
                                break;
                            }
                            last = Some(at);
                            lived.push(side);
                        }
                        (Some(last.unwrap_or_else(|| clock.read_at())), lived)
                    }
                };
                let within = |at: &At| lives_to.is_none_or(|last| at.ms <= last.ms);
                // The groups whose answers the side's samples take, each `None` where unknown:
                // the life's end where the side lives to it, each hold block within its life, and
                // the blocks its print lived through found in the fourth request.
                let later: Vec<Option<&[Call3Result]>> = {
                    let end = lives_to.is_none().then(|| at_end(s));
                    let edges = edge_offsets[s]
                        .iter()
                        .filter(|(_, _, at)| within(at))
                        .map(|&(group, offset, _)| {
                            at_edges[group]
                                .as_deref()
                                .map(|answers| &answers[offset..offset + call_count])
                        });
                    end.into_iter()
                        .chain(edges)
                        .chain(lived.iter().copied().map(Some))
                        .collect()
                };
                let known = later.iter().all(Option::is_some);
                let first_answers = &at_block[offsets[s]..offsets[s] + first_calls.len()];
                let mut first = classified(first_answers, false);
                // Each size's least output over the moments asked, where every one of them fills
                // it (see [`over_both`]).
                let later: Vec<_> = later
                    .iter()
                    .flatten()
                    .map(|answers| classified(answers, true))
                    .collect();
                let settled = known &&
                    pool_plan.settles(door, ask) &&
                    ask.planned(first_answers, door) &&
                    ask.settled(&mut first, later.iter(), door.step_mode.uses_step_plans());
                if !ask.whole {
                    return (first, true, ends[s / 2].0, settled);
                }
                let holes = pool_plan.lenders.holes();
                let samples: Vec<_> = first
                    .iter()
                    .enumerate()
                    .map(|(k, &(amount, here))| {
                        let least = here.and_then(|first| {
                            later
                                .iter()
                                .try_fold(first, |least, there| {
                                    Some(over_both(least, there.get(k)?.1?, self.chain, holes))
                                })
                        });
                        (amount, least)
                    })
                    .collect();
                // The asks within the side's life: all of them where it lives to the life's end,
                // and where its print lapses within it those it lived through.
                let side_asks = match &refined[s] {
                    None => &asks[s][..],
                    Some((alive, _)) => &asks[s][..*alive],
                };
                // Where the print lives to the life's end, every ask shows it living.
                let print_lives = probed[s].and_then(|_| {
                    side_asks
                        .iter()
                        .try_fold(true, |lives, ask| {
                            let (small, large) = (*ask)?;
                            Some(lives && (small || large))
                        })
                });
                let print_holds = !door.prints || lives_to.is_some() || print_lives == Some(true);
                if door.prints && !ask.sizes.is_empty() && lives_to.is_some() {
                    debug!(
                        listing = door.listing,
                        door = %door.door,
                        lives_to_ms = ?lives_to.map(|at| at.ms),
                        "side's print lapses within the book's life: served only until then"
                    );
                }
                let mut chosen = if known { samples } else { first };
                // A size the door refuses at any ask within the side's life is not quoted, nor is
                // any over the largest asked where that one is refused.
                for &(small, large) in side_asks.iter().flatten() {
                    if !small {
                        chosen[0].1 = None;
                    }
                    if !large {
                        for (_, sample) in &mut chosen[largest[s]..] {
                            *sample = None;
                        }
                    }
                }
                // a listing reading no print prices the same over the life: its read's samples
                // hold. A stock's module may begin to refuse within it, and such a fill reverts
                let holds = !door.prints || (known && print_holds);
                let side_until_ms = lives_to.map_or(ends[s / 2].0, |at| at.ms.saturating_add(1));
                (chosen, holds, side_until_ms, settled)
            };
            let [bid_held, ask_held] = held(views);
            let (bid_raw, bid_holds, bid_until_ms, bid_settled) = take(2 * d, true);
            let (ask_raw, ask_holds, ask_until_ms, ask_settled) = take(2 * d + 1, false);
            let (bid, bid_route_from, bid_rung_gas) =
                finalize_side_samples(bid_raw, &pool_plan, door.step_mode, self.chain);
            let (ask, ask_route_from, ask_rung_gas) =
                finalize_side_samples(ask_raw, &pool_plan, door.step_mode, self.chain);
            let read = DoorRead {
                watch: door.watch(views, [&bid, &ask]),
                listing: door.listing,
                door: door.door,
                pool: door.pool,
                base: door.base,
                quote: door.quote,
                bid,
                ask,
                bid_holds,
                ask_holds,
                bid_until_ms,
                ask_until_ms,
                tip_cap_wei: door.tip_cap_wei,
                direct_gas: pool_plan.direct_gas,
                gas_limit_addition: pool_plan.gas_limit_addition,
                credit: door.credit.then_some(CreditRead {
                    bid_route_from,
                    ask_route_from,
                    own_route_gas: own_tokens_route_gas(self.chain) + pool_plan.hooks_gas(true),
                    route_gas: pool_plan
                        .lenders
                        .route_gas
                        .map(|gas| gas + pool_plan.hooks_gas(true)),
                    bid_held,
                    ask_held,
                    bid_rung_gas,
                    ask_rung_gas,
                    holes: pool_plan.lenders.holes(),
                }),
                bid_walk: door.exact_walk(true),
                ask_walk: door.exact_walk(false),
                priced: None,
                stands_by: None,
            };
            reads.push(SampledDoor {
                door: *door,
                asks: [to_ask[2 * d].clone(), to_ask[2 * d + 1].clone()],
                read,
                settled: [bid_settled, ask_settled],
                two_lend: pool_plan.lenders.two_lend,
            });
        }
        Ok(reads)
    }

    /// Takes the doors with a side whose answers don't stand for the sizes not asked out of
    /// `reads`, and answers them with what to ask now, and on the next read where this one fails:
    /// every size everything.
    fn unsettled(&self, reads: &mut Vec<SampledDoor>) -> (Vec<OpenDoor>, Vec<AskedSide>) {
        let mut kept = self
            .kept_sides
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let (mut again, mut asks) = (Vec::new(), Vec::new());
        reads.retain(|read| {
            let stands = read
                .asks
                .iter()
                .zip(read.settled)
                .all(|(asked, settled)| settled || asked.ask.whole);
            if !stands {
                again.push(read.door);
                for (asked, bid) in read.asks.iter().zip([true, false]) {
                    if let Some(kept) = kept.get_mut(&(read.door.door, bid)) {
                        kept.until = None;
                    }
                    let ask = SideAsk::whole(asked.ask.sizes.clone());
                    asks.push(AskedSide { ask, reach: asked.reach });
                }
            }
            stands
        });
        (again, asks)
    }

    /// Keeps what each side's read leaves for the next ([`KeptSide`]), and answers the reads.
    ///
    /// The gaps are a credit side's. One that quoted nothing keeps its last, and is asked every
    /// size next. One that routes ends in one more, from its largest size quoted to the next one
    /// refused: the door names no exact most for a route, so the polls narrow that too. It is the
    /// last, which [`gap_sizes`] asks about first.
    ///
    /// How far a route went is kept where the next size above was refused and lies at most a
    /// quarter over it.
    fn keep(&self, sampled: Vec<SampledDoor>) -> Vec<DoorRead> {
        let now = Instant::now();
        let mut sides = self
            .kept_sides
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut reads = Vec::with_capacity(sampled.len());
        for SampledDoor { asks, read, settled, two_lend, .. } in sampled {
            let credit = read.credit.as_ref();
            for (bid, samples, from, rungs) in [
                (
                    true,
                    &read.bid,
                    credit.and_then(|credit| credit.bid_route_from),
                    credit.and_then(|credit| credit.bid_rung_gas.as_ref()),
                ),
                (
                    false,
                    &read.ask,
                    credit.and_then(|credit| credit.ask_route_from),
                    credit.and_then(|credit| credit.ask_rung_gas.as_ref()),
                ),
            ] {
                let side = usize::from(!bid);
                let kept = sides
                    .entry((read.door, bid))
                    .or_default();
                let holes = credit.is_some_and(|credit| credit.holes);
                let ladder = Ladder::of(samples, from, rungs, holes);
                let Some((top, output)) = ladder.last() else {
                    *kept = KeptSide { gaps: std::mem::take(&mut kept.gaps), ..Default::default() };
                    continue;
                };
                // Not from a read that took its reach from the last: after one that didn't settle
                // the next searches it.
                if asks[side].ask.whole && !asks[side].reach.kept {
                    kept.until = settled[side].then_some(now + EVERY_SIZE);
                }
                kept.two_lend = two_lend;
                kept.runs.clear();
                let mut last = None;
                for (size, output) in samples {
                    let routed = from.is_some_and(|from| *size >= from);
                    let paid = output.map(|_| (routed, rungs.and_then(|rungs| rungs.get(size))));
                    match (paid, kept.runs.last_mut()) {
                        (Some(_), Some(run)) if paid == last => run.1 = *size,
                        (Some(_), _) => kept.runs.push((*size, *size, routed)),
                        (None, _) => {}
                    }
                    last = paid;
                }
                if credit.is_none() {
                    continue;
                }
                let past = samples
                    .iter()
                    .find(|(size, output)| from.is_some() && *size > top && output.is_none())
                    .map(|&(size, _)| (top, size));
                kept.gaps = ladder
                    .gaps()
                    .into_iter()
                    .chain(past)
                    .collect();
                let refused = past.map(|(_, refused)| refused);
                let near = refused.is_some_and(|refused| refused - top <= top >> 2usize);
                kept.reach = (from.is_some() && near).then(|| Reach {
                    size: top,
                    output,
                    refused: refused.unwrap_or_default(),
                    step1_bound_in: U256::ZERO,
                    kept: true,
                });
            }
            reads.push(read);
        }
        reads
    }

    /// The fourth request on a chain whose builders land makers' updates: every open door's quotes
    /// at each side's sampled sizes in the next block, the one the state map names, and, on a
    /// listing that carries, in the block after it, under the same map: those are the only blocks
    /// the maker's update for the next block fills in. A side lives through the next block, and
    /// through the one after where the door fills every size there that it fills in the next block;
    /// its samples are then the least of the two. Elsewhere it lives through the next block alone,
    /// with its samples there. The samples are the door's own answers at every block of the side's
    /// life, or stand between two that are ([`SideAsk`]), so they hold through it, whatever its
    /// word, print or source. Beside the reads, whether the node answered every block asked: one
    /// refusing the block after leaves the sides that carry their next block's life alone, in this
    /// read ([`Answered`]).
    ///
    /// On a credit listing each size is asked of the front's `quoteFrom` with `PLAN_ONLY`, and
    /// those that decide of the door's quote in the same call: an answer tagged `ROUTED` shows the
    /// size fills through the credit route, an untagged one equal to the door's quote that it fills
    /// inside the pool's custody, and any other answer leaves the size unsampled (see
    /// [`classify`]). In
    /// the block after, a size whose path differs from the next block's is left out. The run is
    /// custody sizes, then routed sizes: a custody size above a routed one ends it, as a refusal
    /// does (see [`stepped`]). One whose route is not quoted is served its custody sizes alone
    /// (see [`Self::pool_to_quote`], [`custody_run`]).
    ///
    /// Each door's pool is asked its views ([`pool_views`]) with the quotes in the next block. A
    /// door they do not let be quoted ([`Self::pool_to_quote`]) is left out of the read, which is
    /// whole without it: at one head a pool answers the same again, so a read kept leaves the door
    /// out until another head is read.
    async fn sample_next_block(
        &self,
        doors: &[OpenDoor],
        clock: &FrontClock,
        moments: &NextMoments,
        block: BlockId,
        state: &serde_json::Value,
    ) -> Result<(Vec<DoorRead>, Answered), FeedError> {
        if doors.is_empty() {
            return Ok((Vec::new(), Answered::Whole));
        }
        let target = moments
            .next
            .first()
            .copied()
            .unwrap_or_else(|| clock.read_at());
        // A credit listing's route fills sizes its door's most-fillable read does not report:
        // each side that may route is first asked how far it reaches, where the last read doesn't
        // say.
        let asks = self
            .side_asks(doors, Some(target), clock, block, Some(state))
            .await?;
        let sample =
            |doors, asks| self.sample_next_block_asked(doors, asks, clock, moments, block, state);
        let (mut reads, mut answered) = sample(doors.to_vec(), asks).await?;
        let (again, asks) = self.unsettled(&mut reads);
        if !again.is_empty() {
            let (more, whole) = sample(again, asks).await?;
            reads.extend(more);
            reads.sort_by_key(|read| read.door.listing);
            answered = answered.and(whole);
        }
        Ok((self.keep(reads), answered))
    }

    /// [`Self::sample_next_block`] with the sides of `doors` asked by `asks`, the bid then the ask
    /// of each.
    async fn sample_next_block_asked(
        &self,
        doors: Vec<OpenDoor>,
        asks: Vec<AskedSide>,
        clock: &FrontClock,
        moments: &NextMoments,
        block: BlockId,
        state: &serde_json::Value,
    ) -> Result<(Vec<SampledDoor>, Answered), FeedError> {
        let doors = &doors[..];
        // Per side: its calls at the next block's first time, and at every later moment.
        let sides: Vec<_> = asks
            .iter()
            .enumerate()
            .map(|(s, asked)| {
                let [first, later] = asked
                    .ask
                    .calls(self, &doors[s / 2], s.is_multiple_of(2));
                (asked, first, later)
            })
            .collect();
        // After every side's calls, each door's pool's views ([`pool_views`]).
        let all: Vec<_> = sides
            .iter()
            .flat_map(|(_, first, _)| first.iter().cloned())
            .chain(doors.iter().flat_map(pool_views))
            .collect();
        let later: Vec<_> = sides
            .iter()
            .flat_map(|(.., later)| later.iter().cloned())
            .collect();
        let carried: Vec<_> = sides
            .iter()
            .enumerate()
            .filter(|(s, _)| doors[s / 2].carries)
            .flat_map(|(_, (.., later))| later.iter().cloned())
            .collect();
        // Every side at each time the next block may carry, then the carrying sides at each
        // time the block after may.
        let parts = self.parts(doors);
        let mut groups: Vec<_> = moments
            .next
            .iter()
            .enumerate()
            .map(|(i, &at)| Group {
                calls: if i == 0 { all.clone() } else { later.clone() },
                at: Some(at),
                apart: Apart::OfAll,
                parts,
            })
            .collect();
        let carries = !carried.is_empty();
        if carries {
            groups.extend(moments.after.iter().map(|&at| Group {
                calls: carried.clone(),
                at: Some(at),
                apart: Apart::OfAll,
                parts,
            }));
        }
        let BatchAnswers { groups: answers, .. } = self
            .batch(block, groups, &[], Also::Nothing, Some(clock), Some(state))
            .await?;
        let mut answers = answers.into_iter();
        let at_next: Vec<Vec<Call3Result>> = answers
            .by_ref()
            .take(moments.next.len())
            .map(|answers| answers.ok_or_else(refused_next_block))
            .collect::<Result<_, _>>()?;
        let at_target = at_next
            .first()
            .cloned()
            .ok_or_else(refused_next_block)?;
        // The block after's answers at each of its times, `None` where any is unknown.
        let at_after: Option<Vec<Vec<Call3Result>>> = carries
            .then(|| answers.collect::<Option<Vec<_>>>())
            .flatten();
        let answered =
            if carries && at_after.is_none() { Answered::InPart } else { Answered::Whole };
        let pool_offset: usize = sides
            .iter()
            .map(|(_, first, _)| first.len())
            .sum();
        let pool_views: Vec<&[Call3Result]> = views_of(
            doors,
            at_target
                .get(pool_offset..)
                .unwrap_or_default(),
        )
        .collect();
        let pool_plans: Vec<Result<PoolQuotePlan, &'static str>> = doors
            .iter()
            .zip(&pool_views)
            .map(|(door, views)| self.pool_to_quote(door, views))
            .collect();
        // Each side's first call in the group of the next block's first time, in those of its
        // others, and in those of the block after.
        let (mut offset, mut later_offset, mut after_offset) = (0, 0, 0);
        let mut taken = Vec::with_capacity(sides.len());
        for (s, (AskedSide { ask, .. }, first_calls, later_calls)) in sides.iter().enumerate() {
            let door = &doors[s / 2];
            let plan = pool_plans[s / 2].as_ref().ok();
            let bid = s.is_multiple_of(2);
            let count = later_calls.len();
            let classified = |answers: &[Call3Result], later: bool| {
                ask.classified(answers, later, door, plan, bid)
            };
            let first_answers = &at_target[offset..offset + first_calls.len()];
            offset += first_calls.len();
            let mut samples = classified(first_answers, false);
            let others: Vec<_> = at_next
                .iter()
                .skip(1)
                .map(|answers| classified(&answers[later_offset..later_offset + count], true))
                .collect();
            later_offset += count;
            let after: Option<Vec<_>> = at_after
                .as_deref()
                .filter(|_| door.carries)
                .map(|answers| {
                    answers
                        .iter()
                        .map(|answers| {
                            classified(&answers[after_offset..after_offset + count], true)
                        })
                        .collect()
                });
            after_offset += if door.carries { count } else { 0 };
            let mut until_ms = moments.next_until_ms;
            // A size the block after refuses ends the carry, whatever it says of the others.
            let carried = after.as_ref().filter(|after| {
                samples
                    .iter()
                    .any(|(_, here)| here.is_some()) &&
                    after.iter().all(|after| {
                        ask.later
                            .iter()
                            .zip(after)
                            .all(|(&k, (_, there))| samples[k].1.is_none() || there.is_some())
                    })
            });
            let settled = plan.is_some_and(|plan| plan.settles(door, ask)) &&
                ask.planned(first_answers, door) &&
                ask.settled(
                    &mut samples,
                    others
                        .iter()
                        .chain(carried.into_iter().flatten()),
                    door.step_mode.uses_step_plans(),
                );
            if !ask.whole {
                if carried.is_some() {
                    until_ms = moments.after_until_ms;
                }
                taken.push((samples, until_ms, settled));
                continue;
            }
            // The next block at each of its times: a size every one fills, at the least of their
            // outputs, since the block lands at one of them (see [`over_both`]).
            let holes = plan.is_some_and(|plan| plan.lenders.holes());
            for other in others {
                for ((_, here), (_, there)) in samples.iter_mut().zip(other) {
                    *here = here
                        .zip(there)
                        .map(|(here, there)| over_both(here, there, self.chain, holes));
                }
            }
            if door.carries {
                let later: Option<Vec<_>> = after.and_then(|there| {
                    samples
                        .iter()
                        .enumerate()
                        .map(|(k, (_, here))| match here {
                            None => Some(None),
                            // A size the block after refuses ends the carry.
                            Some(here) => there
                                .iter()
                                .try_fold(*here, |least, there| {
                                    Some(over_both(least, there[k].1?, self.chain, holes))
                                })
                                .map(Some),
                        })
                        .collect()
                });
                if let Some(later) = later.filter(|later| {
                    later
                        .iter()
                        .flatten()
                        .any(|sample| !sample.output.is_zero())
                }) {
                    for ((_, sample), least) in samples.iter_mut().zip(later) {
                        *sample = least;
                    }
                    until_ms = moments.after_until_ms;
                }
            }
            taken.push((samples, until_ms, settled));
        }
        let mut taken = taken.into_iter();
        let mut reads = Vec::with_capacity(doors.len());
        for (((door, asks), views), pool_plan) in doors
            .iter()
            .zip(asks.chunks(2))
            .zip(pool_views)
            .zip(pool_plans)
        {
            let (
                Some((bid_raw, bid_until_ms, bid_settled)),
                Some((ask_raw, ask_until_ms, ask_settled)),
            ) = (taken.next(), taken.next())
            else {
                break;
            };
            let Ok(pool_plan) = pool_plan else {
                continue;
            };
            let [bid_held, ask_held] = held(views);
            let (bid, bid_route_from, bid_rung_gas) =
                finalize_side_samples(bid_raw, &pool_plan, door.step_mode, self.chain);
            let (ask, ask_route_from, ask_rung_gas) =
                finalize_side_samples(ask_raw, &pool_plan, door.step_mode, self.chain);
            let read = DoorRead {
                watch: DoorWatch::default(),
                listing: door.listing,
                door: door.door,
                pool: door.pool,
                base: door.base,
                quote: door.quote,
                bid,
                ask,
                bid_holds: true,
                ask_holds: true,
                bid_until_ms,
                ask_until_ms,
                tip_cap_wei: door.tip_cap_wei,
                direct_gas: pool_plan.direct_gas,
                gas_limit_addition: pool_plan.gas_limit_addition,
                credit: door.credit.then_some(CreditRead {
                    bid_route_from,
                    ask_route_from,
                    own_route_gas: own_tokens_route_gas(self.chain) + pool_plan.hooks_gas(true),
                    route_gas: pool_plan
                        .lenders
                        .route_gas
                        .map(|gas| gas + pool_plan.hooks_gas(true)),
                    bid_held,
                    ask_held,
                    bid_rung_gas,
                    ask_rung_gas,
                    holes: pool_plan.lenders.holes(),
                }),
                bid_walk: door.exact_walk(true),
                ask_walk: door.exact_walk(false),
                priced: None,
                stands_by: None,
            };
            reads.push(SampledDoor {
                door: *door,
                asks: [asks[0].clone(), asks[1].clone()],
                read,
                settled: [bid_settled, ask_settled],
                two_lend: pool_plan.lenders.two_lend,
            });
        }
        Ok((reads, answered))
    }

    /// What each side of `doors` is asked on this read, the bid then the ask of each door: every
    /// size everything, or as the last read left it ([`SideAsk`]), and how far its route reaches
    /// ([`Self::reaches`]).
    async fn side_asks(
        &self,
        doors: &[OpenDoor],
        target: Option<At>,
        clock: &FrontClock,
        block: BlockId,
        state: Option<&serde_json::Value>,
    ) -> Result<Vec<AskedSide>, FeedError> {
        let now = Instant::now();
        let kept: Vec<[KeptSide; 2]> = {
            let mut sides = self
                .kept_sides
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            doors
                .iter()
                .map(|door| {
                    [true, false].map(|bid| {
                        let kept = sides
                            .entry((door.door, bid))
                            .or_default();
                        // Gaps and a reach are a route's: none is left where the credit mode is
                        // off.
                        if !door.credit {
                            (kept.gaps, kept.reach) = (Vec::new(), None);
                        }
                        kept.clone()
                    })
                })
                .collect()
        };
        let due = |kept: &KeptSide| {
            kept.until
                .is_none_or(|until| until <= now)
        };
        let searches: Vec<_> = doors
            .iter()
            .zip(&kept)
            .map(|(door, kept)| {
                [(&kept[0], &door.bid), (&kept[1], &door.ask)].map(|(kept, side)| {
                    door.credit && (due(kept) || (kept.reach.is_none() && !side.fills_its_depth()))
                })
            })
            .collect();
        let reaches = self
            .reaches(doors, &searches, target, clock, block, state)
            .await?;
        let mut asks = Vec::with_capacity(doors.len() * 2);
        for (d, (door, kept)) in doors.iter().zip(&kept).enumerate() {
            for (side, bid) in [true, false].into_iter().enumerate() {
                let (kept, found) = (&kept[side], reaches[d][side]);
                let reach = if searches[d][side] { found } else { kept.reach.unwrap_or_default() };
                let sizes = self.side_sizes(door, bid, reach, &kept.gaps);
                let whole = due(kept) || !found.size.is_zero() || door.prints || door.stock;
                #[cfg(test)]
                let whole = whole || self.every_size;
                let ask = if whole {
                    SideAsk::whole(sizes)
                } else {
                    SideAsk::by_runs(sizes, &kept.runs, kept.two_lend)
                };
                asks.push(AskedSide { ask, reach });
            }
        }
        Ok(asks)
    }

    /// Pool checks apply to both directions. Each size checks its own step header and lenders.
    /// The state has one gas limit, so reserve the larger of the two directional limits.
    fn pool_to_quote(
        &self,
        door: &OpenDoor,
        views: &[Call3Result],
    ) -> Result<PoolQuotePlan, &'static str> {
        quotable_pool(views, &self.pool_versions).inspect_err(|reason| {
            debug!(listing = door.listing, pool = %door.pool, reason, "skipping listing");
        })?;
        let hooks = views
            .get(POOL_VIEWS - 1)
            .and_then(whole::<safetyHooksCall>)
            .map(|hooks| hooks.len().min(MAX_HOOKS) as u64);
        let tokens = views
            .get(POOL_VIEWS - 2)
            .and_then(whole::<tokenCountCall>)
            .and_then(|count| u64::try_from(count).ok())
            .map_or(MAX_TOKENS, |count| count.min(MAX_TOKENS));
        let no_loans = no_loans(door, views);
        let scan = StepsLenderScan {
            no_loans,
            ..routable_with_steps(views, door.lenders, door.indices, self.chain)
        };
        // Hooks the pool didn't show are charged nothing, and the limit counts the most, as it does
        // of tokens.
        let hooks_shown = hooks.unwrap_or(MAX_HOOKS as u64);
        let checks = checks_gas_limit(hooks_shown, door.stock, tokens, &scan.held_at);
        // The most steps a swap takes. A side that doesn't say can take two, and without a credit
        // mode a swap takes none.
        let steps = match door.step_mode {
            SwapStepsMode::Legacy => MAX_STEPS * u8::from(door.credit),
            SwapStepsMode::Enabled { bid, ask } => {
                let steps =
                    |cap: Option<StepCapability>| cap.map_or(MAX_STEPS, |cap| cap.max_pool_steps);
                steps(bid).max(steps(ask))
            }
        };
        let limit = scan.limit(door.credit, steps);
        let lenders = match door.step_mode {
            SwapStepsMode::Legacy => {
                // Such a pool names no step, so a size that borrows can't be told from one that
                // pays a loan back.
                let route_gas = (door.credit && !no_loans)
                    .then(|| routable(views, door.lenders, door.indices, self.chain))
                    .flatten();
                StepsLenderScan { route_gas, ..Default::default() }
            }
            SwapStepsMode::Enabled { .. } => scan,
        };
        let direct_gas = if door.credit { credit_direct_gas(self.chain) } else { OWN_TOKENS_GAS };
        Ok(PoolQuotePlan {
            lenders,
            gas_limit_addition: limit + checks,
            held: held(views),
            hooks,
            direct_gas: direct_gas + hooks_gas(hooks.unwrap_or_default(), false),
        })
    }

    /// The front's plan for each of `sizes` on one side of a credit listing's `door`, the bid
    /// where `bid`: its tip-taking `quoteFrom` at a tip of zero with `PLAN_ONLY`, the door as the
    /// taker, as the door's own `quote` asks it without `PLAN_ONLY`.
    fn plan_quotes(&self, door: &OpenDoor, bid: bool, sizes: &[U256]) -> Vec<Call3> {
        let (token_in, token_out) =
            if bid { (door.base, door.quote) } else { (door.quote, door.base) };
        sizes
            .iter()
            .map(|&amount| {
                let plan = quoteFromCall {
                    tokenIn: token_in,
                    tokenOut: token_out,
                    amountIn: amount,
                    listing: U24::from(door.listing),
                    tip: U256::from(1u8) << PLAN_ONLY,
                    taker: door.door,
                };
                call(self.front, plan.abi_encode())
            })
            .collect()
    }

    /// The sizes one side of `door` is sampled at, the bid where `bid`, in increasing size: those
    /// of the most it reports fillable ([`sizes`]) and, on a credit listing's side, [`REACH_STEPS`]
    /// even steps to that and the sizes around the end of its pool's own tokens
    /// ([`own_end_sizes`]). Where the side's `reach` goes past it, the route's sizes too: where the
    /// side reports nothing fillable, the reach and its halvings as [`sizes`] gives them, else
    /// every first ask up to the reach; then [`REACH_STEPS`] even steps from the reach to the size
    /// refused above it, or where the reach is the last read's, whose end its `gaps` narrow, those
    /// from half of it up, so that little is lost where the reach is refused now. Last the sizes
    /// that narrow the `gaps` ([`gap_sizes`]). The door's answer at each decides what is quoted: a
    /// size refused ends the side's run.
    fn side_sizes(
        &self,
        door: &OpenDoor,
        bid: bool,
        reach: Reach,
        gaps: &[(U256, U256)],
    ) -> Vec<U256> {
        let side = if bid { &door.bid } else { &door.ask };
        // The fill the least size is priced off: the most the side reports, or with none, its
        // reach.
        let (most, most_out) = if side.fillable.is_zero() {
            (reach.size, reach.output)
        } else {
            (side.fillable, side.fillable_out)
        };
        // The least the side fills: the ask's input is the quote token, and the bid's output is,
        // which an input paid at the full fill's average price, the worst of any smaller fill, at
        // least reaches. A product past 256 bits puts the floor above every size the side reports
        // fillable.
        let floor = if bid && !door.min_fill.is_zero() {
            most_out
                .checked_sub(U256::from(1u8))
                .map_or(U256::ZERO, |_| {
                    door.min_fill
                        .checked_mul(most)
                        .map_or(U256::MAX, |input| input.div_ceil(most_out))
                })
        } else {
            door.min_fill
        };
        // Over that least by the margin the state keeps under its largest size, for the same
        // reason ([`LIMIT_MARGIN`]): a split leg can arrive a little under the size it was planned
        // at, and the front refuses it under the least. A bid's priced off the last read's reach
        // is over it by 1/128, for the price to have fallen since.
        let margin =
            if bid && side.fillable.is_zero() && reach.kept { KEPT_MARGIN } else { LIMIT_MARGIN };
        let floor = floor.saturating_add(floor.div_ceil(U256::from(margin)));
        let mut all = sizes(side.fillable, self.rungs, floor);
        // Where the route fills the whole depth, the most the side reports is that depth, and its
        // pool's own tokens end anywhere under it.
        if door.credit {
            all.extend(
                (1..REACH_STEPS)
                    .map(|step| reach_step(side.fillable, step))
                    .chain(own_end_sizes(side))
                    .filter(|size| !size.is_zero() && *size >= floor && *size <= side.fillable),
            );
            all.sort_unstable();
            all.dedup();
        }
        // Every level end its walk reaches, so that no stretch between two samples spans one: on a
        // listing reading no print, past the most it reports fillable too, since that report holds
        // the input to the bound's worth at the first level's price, and the door fills more whole
        // where the deeper levels' prices take more input. A size it refuses ends the side's run
        // there, every size below kept. A print listing's largest size is the one its print's life
        // is asked by (see [`Self::sample`]), so it stays one the door reports filling, and a
        // credit listing's are those its fills reach.
        let most_filled = side.fillable.max(reach.size);
        if !most_filled.is_zero() {
            if let Some(walk) = side.walk {
                all.extend(
                    walk.level_ends()
                        .into_iter()
                        .filter(|end| {
                            *end >= floor && (!(door.prints || door.credit) || *end < most_filled)
                        }),
                );
            }
            all.sort_unstable();
            all.dedup();
        }
        if reach.size > side.fillable {
            if side.fillable.is_zero() {
                all.extend(sizes(reach.size, self.rungs, floor));
            } else {
                all.extend(
                    reach_probes(side)
                        .into_iter()
                        .filter(|size| *size <= reach.size),
                );
            }
            if reach.kept {
                all.push(reach.size);
                all.extend(
                    (REACH_STEPS / 2..REACH_STEPS)
                        .map(|step| reach_step(reach.size, step))
                        .filter(|size| *size > side.fillable),
                );
            } else if let Some(gap) = reach
                .refused
                .checked_sub(reach.size)
                .filter(|_| !reach.refused.is_zero())
            {
                all.extend((1..=REACH_STEPS).map(|step| reach.size + reach_step(gap, step)));
            }
            all.sort_unstable();
            all.dedup();
        }
        let mut near = Vec::new();
        if door
            .side_cap(bid)
            .is_some_and(|cap| cap.max_pool_steps > 1)
        {
            near.extend(step1_bound_sizes(reach.step1_bound_in));
        }
        near.extend(gap_sizes(gaps));
        if !near.is_empty() {
            let upper_cap = if reach.size > side.fillable {
                if reach.kept {
                    // The gaps are the same read's, its end's among them, asked a little past it.
                    U256::MAX
                } else if !reach.refused.is_zero() {
                    reach.refused
                } else {
                    reach.size
                }
            } else {
                side.fillable
            };
            all.extend(
                near.into_iter()
                    .filter(|size| !size.is_zero() && *size >= floor && *size <= upper_cap),
            );
            all.sort_unstable();
            all.dedup();
        }
        all
    }

    /// How the quotes of `doors` are dealt out: where one of them borrows, by
    /// [`Self::lender_parts`], since each of its quotes runs its lenders. The others' share the
    /// read's one batch.
    fn parts(&self, doors: &[OpenDoor]) -> Option<Parts> {
        doors
            .iter()
            .any(|door| door.credit)
            .then_some(self.lender_parts)
    }

    /// How long the lane of each guarded source that `doors` read holds a replaced print, ms, by
    /// the lane. A lane is asked its `HOLD_MS` once, in a small request of its own beside
    /// [`Self::reaches`]: its answer is kept as it comes, whatever becomes of that one, and says at
    /// how many blocks the sizes are asked. One that refuses is taken to hold for the longest and
    /// isn't asked again. Where the request fails, so does the read.
    async fn lane_holds(
        &self,
        doors: &[OpenDoor],
        block: BlockId,
    ) -> Result<BTreeMap<Address, u64>, FeedError> {
        let held = || {
            self.holds_ms
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
        };
        let known = held().clone();
        let lanes: BTreeSet<Address> = doors
            .iter()
            .filter_map(|door| door.guarded_lane)
            .filter(|lane| !known.contains_key(lane))
            .collect();
        let calls = lanes
            .iter()
            .map(|&lane| call(lane, HOLD_MSCall {}.abi_encode()))
            .collect();
        let group = Group { calls, at: None, apart: Apart::OfSome, parts: None };
        let BatchAnswers { groups, .. } = self
            .batch(block, vec![group], &[], Also::Nothing, None, None)
            .await?;
        let mut holds_ms = held();
        for (lane, answer) in lanes
            .iter()
            .zip(groups.iter().flatten().flatten())
        {
            let hold_ms = decode::<HOLD_MSCall>(answer, "price lane's HOLD_MS")
                .map_or(MAX_HOLD_MS, |ms| ms.saturating_to::<u64>())
                .min(MAX_HOLD_MS);
            holds_ms.insert(*lane, hold_ms);
        }
        Ok(holds_ms.clone())
    }

    /// How far each side of each of `doors` reaches, the bid then the ask, at the next block
    /// `target` under `state`, or at `block` itself where neither is given (a chain whose words
    /// stand in storage): zero for every side but a credit listing's.
    ///
    /// The door's most-fillable read answers a credit listing with what its pool's custody fills
    /// unless the pool's own preview fills the whole of the maker's depth (`quoteFillable` in
    /// `PropAMMFront`), so it reports none of a route that fills less than that depth, and the
    /// route fills an input whole or not at all. Each such side is therefore asked its door's
    /// `quote` at [`reach_probes`], one more batch in a poll that asks one, and its reach is the
    /// largest answered: none where its asks run out of the node's gas. It is asked as `searches`
    /// say: with every read that asks each of its sizes everything, and while the last read left
    /// no route or none that the door's report still covers.
    async fn reaches(
        &self,
        doors: &[OpenDoor],
        searches: &[[bool; 2]],
        target: Option<At>,
        clock: &FrontClock,
        block: BlockId,
        state: Option<&serde_json::Value>,
    ) -> Result<Vec<[Reach; 2]>, FeedError> {
        let mut reaches = vec![[Reach::default(); 2]; doors.len()];
        let asked: Vec<_> = doors
            .iter()
            .enumerate()
            .flat_map(|(d, door)| [true, false].map(|bid| (d, door, bid)))
            .filter(|&(d, _, bid)| searches[d][usize::from(!bid)])
            .map(|(d, door, bid)| {
                let side = if bid { &door.bid } else { &door.ask };
                let probes = reach_probes(side);
                let step_probes = if door
                    .side_cap(bid)
                    .is_some_and(|cap| cap.max_pool_steps > 1)
                {
                    let mut sizes = Vec::with_capacity(probes.len() + 1);
                    if !side.fillable.is_zero() {
                        sizes.push(side.fillable);
                    }
                    sizes.extend_from_slice(&probes);
                    sizes
                } else {
                    Vec::new()
                };
                (d, bid, probes, step_probes)
            })
            .collect();
        if asked.is_empty() {
            return Ok(reaches);
        }
        let calls: Vec<_> = asked
            .iter()
            .flat_map(|(d, bid, probes, step_probes)| {
                quote_calls(&doors[*d], *bid, probes)
                    .into_iter()
                    .chain(step_calls(&doors[*d], *bid, step_probes))
            })
            .collect();
        let BatchAnswers { groups, .. } = self
            .batch(
                block,
                vec![Group { calls, at: target, apart: Apart::OfSome, parts: self.parts(doors) }],
                &[],
                Also::Nothing,
                Some(clock),
                state,
            )
            .await?;
        let answers = groups
            .into_iter()
            .next()
            .flatten()
            .ok_or_else(refused_next_block)?;
        let mut offset = 0;
        for (d, bid, probes, step_probes) in &asked {
            let answered = answers
                .get(offset..offset + probes.len())
                .ok_or_else(|| FeedError::Parsing("multicall answered too few calls".into()))?;
            offset += probes.len();
            let step_answered = answers
                .get(offset..offset + step_probes.len())
                .ok_or_else(|| FeedError::Parsing("multicall answered too few calls".into()))?;
            offset += step_probes.len();
            let mut reach = probes
                .iter()
                .zip(answered)
                .enumerate()
                .rev()
                .find_map(|(k, (&size, answer))| {
                    let output = quoted(answer).filter(|output| !output.is_zero())?;
                    let refused = probes
                        .get(k + 1)
                        .copied()
                        .unwrap_or_default();
                    Some(Reach { size, output, refused, ..Default::default() })
                })
                .unwrap_or_default();
            if !step_probes.is_empty() {
                let side = if *bid { &doors[*d].bid } else { &doors[*d].ask };
                let max_filled = reach.size.max(side.fillable);
                // Prefer the smallest filled 2-step probe reporting a non-zero `step1BoundIn`
                // (closest to the step edge, where its price is most exact); if none does, check
                // the smallest probe above `max_filled` whose boundary falls below `reach.refused`
                // so step-edge probing still fires on poll 1.
                let side_cap = doors[*d].side_cap(*bid);
                let from_filled = step_probes
                    .iter()
                    .zip(step_answered)
                    .find_map(|(&size, answer)| {
                        if !max_filled.is_zero() && size > max_filled {
                            return None;
                        }
                        decode_plan(answer)?.boundary(side_cap)
                    });
                let from_above = || {
                    step_probes
                        .iter()
                        .zip(step_answered)
                        .find_map(|(&size, answer)| {
                            if size <= max_filled {
                                return None;
                            }
                            let bound = decode_plan(answer)?.boundary(side_cap)?;
                            (reach.refused.is_zero() || bound < reach.refused).then_some(bound)
                        })
                };
                reach.step1_bound_in = from_filled
                    .or_else(from_above)
                    .unwrap_or(U256::ZERO);
            }
            reaches[*d][usize::from(!*bid)] = reach;
        }
        Ok(reaches)
    }

    /// Sends `groups` at `block` as `aggregate3` calls, every call allowed to fail, in one JSON-RPC
    /// batch or, past [`REQUESTS_PER_BATCH`], several at once, with reads of the storage `slots`
    /// (account and slot) at the block and, when `also` asks it, of the front's implementation
    /// slot, checked against the caller's list before any answer is looked at. A group with
    /// [`Parts`] goes in batches of its own beside them.
    ///
    /// Each `aggregate3` of a group under a block override starts with Multicall3's block number
    /// and timestamp and the front's millisecond source, read under it, from which `clock` computes
    /// the front's clock there. The group's answers are `None` where the node refused the override,
    /// or where any of its calls ran at another moment on the front's clock than the override's:
    /// a node that ignores the override, or applies only part of it. A storage word the node does
    /// not answer is its error, for the caller to judge. In a group asked [`Group::apart`], calls
    /// to one contract that run out of the node's gas on their own (see [`Self::chunk_answers`])
    /// are answered as calls that failed, unless the batch asks every listing served and the node
    /// answered nothing else ([`Apart::OfAll`]). Any other failure fails the batch.
    ///
    /// Where `state` is given, each group under a block override runs under it as the state
    /// override: the next block's state map, on a chain whose builders land makers' updates.
    ///
    /// Where `also` asks the block's header, the batch carries an `eth_getBlockByNumber` of it,
    /// and its hash is answered only where the node answers that very block: a node that does not
    /// answer it, or answers another, fails nothing, and the batch's block is then not named. A
    /// batch with no call and no word reads no header.
    ///
    /// Where `block` names its block by hash, a call group with no override and every storage word
    /// is answered from what the node answered at that block before, where it did: an
    /// `aggregate3` by its calldata, a word by its account and slot ([`HeadAnswers`]). Only what
    /// it has not answered is sent, and a batch whose every request was answered so sends
    /// nothing. The implementation is checked all the same.
    ///
    /// Boxed, so that whether a poll is `Send` is judged apart from whether a batch is: nested, the
    /// two run past the depth the compiler follows.
    fn batch<'a>(
        &'a self,
        block: BlockId,
        groups: Vec<Group>,
        slots: &'a [(Address, U256)],
        also: Also,
        clock: Option<&'a FrontClock>,
        state: Option<&'a serde_json::Value>,
    ) -> BoxFuture<'a, Result<BatchAnswers, FeedError>> {
        Box::pin(self.run_batch(block, groups, slots, also, clock, state))
    }

    /// [`Self::batch`], unboxed.
    async fn run_batch(
        &self,
        block: BlockId,
        groups: Vec<Group>,
        slots: &[(Address, U256)],
        also: Also,
        clock: Option<&FrontClock>,
        state: Option<&serde_json::Value>,
    ) -> Result<BatchAnswers, FeedError> {
        if groups
            .iter()
            .all(|group| group.calls.is_empty()) &&
            slots.is_empty() &&
            !also.implementation()
        {
            return Ok(BatchAnswers {
                groups: groups
                    .iter()
                    .map(|_| Some(Vec::new()))
                    .collect(),
                words: Vec::new(),
                head: None,
                head_ms: None,
                head_spacing_ms: None,
                implementation: None,
            });
        }
        // A request naming its block by hash that the node refuses the form of, which the read's
        // caller asks about once the read has failed (see [`HashForm`]).
        let by_hash = block.is_hash();
        let note = |error: &TransportError| {
            if by_hash && refuses_the_form(error) {
                self.hash_form
                    .refused
                    .store(true, Ordering::Relaxed);
            }
        };
        // A request naming its block by hash with no override is answered once at that block:
        // the node runs it there or refuses it, and the block's state never changes.
        let kept_at = block.as_block_hash();
        let head_answers = || {
            self.head_answers
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
        };
        let kept_chunk = |key: &B256| {
            kept_at.and_then(|hash| {
                head_answers()
                    .at(hash)
                    .calls
                    .get(key)
                    .cloned()
            })
        };
        let kept_word = |place: &(Address, U256)| {
            kept_at.and_then(|hash| {
                head_answers()
                    .at(hash)
                    .words
                    .get(place)
                    .copied()
            })
        };
        // The milliseconds of the parent of the head the batch is pinned to by its hash, where an
        // earlier batch at that hash was answered the parent's header.
        let kept_parent_ms = || {
            also.parent_of()
                .filter(|latest| kept_at == Some(latest.hash))
                .and_then(|latest| {
                    let mut kept = head_answers();
                    let kept = kept.at(latest.hash);
                    kept.parent_answered
                        .then_some(kept.parent_ms)
                })
        };
        let mut batch = Batches::new(self.provider.client());
        let mut raws = Vec::new();
        let mut sent: Vec<(Option<At>, usize, Vec<SentChunk>)> = Vec::new();
        for group in &groups {
            let mut waiters = Vec::new();
            // Under an override, each chunk starts with its own reads of the front's clock.
            let checks = if group.at.is_some() { self.override_checks(clock) } else { Vec::new() };
            for chunk in group.calls.chunks(
                group
                    .parts
                    .map_or(CALLS_PER_MULTICALL, |parts| parts.calls) -
                    checks.len(),
            ) {
                let mut chunk = chunk.to_vec();
                chunk.splice(0..0, checks.iter().cloned());
                let input: AlloyBytes = aggregate3Call { calls: chunk.clone() }
                    .abi_encode()
                    .into();
                let key = kept_at
                    .filter(|_| group.at.is_none())
                    .map(|_| keccak256(&input));
                if let Some(answers) = key.as_ref().and_then(kept_chunk) {
                    waiters.push(SentChunk::Kept(answers));
                    continue;
                }
                let waiter = self.add_aggregate(&mut batch, input, block, group, state)?;
                raws.push(self.chunk_answers(waiter, chunk, checks.len(), block, group, state));
                waiters.push(SentChunk::Sent(key));
            }
            sent.push((group.at, checks.len(), waiters));
        }
        let mut word = |account: Address, slot: U256, what: &'static str| {
            if let Some(word) = kept_word(&(account, slot)) {
                return Ok(SentWord::Kept(word));
            }
            batch
                .for_one_more()
                .add_call::<_, U256>("eth_getStorageAt", &(account, slot, block))
                .map(SentWord::Sent)
                .map_err(|e| self.connection_error(what, e))
        };
        let mut words = Vec::with_capacity(slots.len());
        for (account, slot) in slots {
            words.push(((*account, *slot), word(*account, *slot, "listing record")?));
        }
        let implementation_slot = U256::from_be_bytes(IMPLEMENTATION_SLOT.0);
        let implementation = if also.implementation() {
            Some(word(self.front, implementation_slot, "implementation slot")?)
        } else {
            None
        };
        let mut header_of = |number: u64| {
            batch
                .for_one_more()
                .add_call::<_, Option<Header>>("eth_getBlockByNumber", &(U64::from(number), false))
                .map_err(|e| self.connection_error("block header", e))
        };
        let head = match block.as_u64().filter(|_| also.head()) {
            Some(number) => Some((number, header_of(number)?)),
            None => None,
        };
        // The parent's header, with the hash the head names for it: from the head's own header
        // where the batch asks it by number, else for the head the batch is pinned to by its hash.
        let parent_of = match (head.as_ref(), also.parent_of()) {
            (Some((number, _)), _) if also.parent() => number.checked_sub(1),
            (None, Some(latest)) if kept_parent_ms().is_none() => latest.number.checked_sub(1),
            _ => None,
        };
        let parent = match parent_of {
            Some(number) => Some((number, header_of(number)?)),
            None => None,
        };
        batch
            .send()
            .await
            .map_err(|e| self.connection_error("batch", e))?;
        // What the node answered at a block named by hash, kept for the requests after it.
        let keep = |keep: &dyn Fn(&mut HeadAnswers)| {
            if let Some(hash) = kept_at {
                keep(head_answers().at(hash));
            }
        };

        let implementation = match implementation {
            Some(slot) => {
                let word = slot
                    .answer()
                    .await
                    .inspect_err(note)
                    .map_err(|e| self.connection_error("implementation slot", e))?;
                let found = Address::from_word(B256::from(word));
                self.check_implementation(found)?;
                keep(&|kept| {
                    kept.words
                        .insert((self.front, implementation_slot), word);
                });
                Some(found)
            }
            None => None,
        };
        let header = match head {
            // The header names the batch's block only where it is that block's: no error of this
            // one read fails the batch.
            Some((number, header)) => header
                .await
                .ok()
                .flatten()
                .filter(|header| header.number == U64::from(number)),
            None => None,
        };
        let head = header
            .as_ref()
            .map(|header| header.hash);
        let head_ms = header.as_ref().and_then(Header::ms);
        // The parent's header, where the node answered that very block and it is the head's own.
        let parent = match parent {
            Some((number, parent)) => parent
                .await
                .ok()
                .flatten()
                .filter(|parent| {
                    parent.number == U64::from(number) &&
                        header
                            .as_ref()
                            .and_then(|header| header.parent_hash)
                            .or_else(|| {
                                also.parent_of()
                                    .and_then(|latest| latest.parent_hash)
                            }) ==
                            Some(parent.hash)
                }),
            None => None,
        };
        let parent_ms = match kept_parent_ms() {
            Some(kept) => kept,
            None => {
                let ms = parent.as_ref().and_then(Header::ms);
                if also.parent_of().is_some() && parent.is_some() {
                    keep(&|kept| {
                        kept.parent_answered = true;
                        kept.parent_ms = ms;
                    });
                }
                ms
            }
        };
        let head_spacing_ms = head_ms
            .or_else(|| {
                also.parent_of()
                    .and_then(|latest| latest.ms)
            })
            .zip(parent_ms)
            .and_then(|(head_ms, parent_ms)| head_ms.checked_sub(parent_ms));
        let mut raws = try_join_all(raws).await?.into_iter();
        let mut answers = Vec::with_capacity(sent.len());
        let (mut ran_out, mut answered) = (None, false);
        for (at, checks, waiters) in sent {
            let mut group = Vec::new();
            let mut honoured = true;
            for chunk in waiters {
                let key = match chunk {
                    SentChunk::Kept(answers) => {
                        answered = true;
                        group.extend(answers);
                        continue;
                    }
                    SentChunk::Sent(key) => key,
                };
                let raws = raws.next().unwrap_or_default();
                // Kept only as the chunk's one answer.
                let key = key.filter(|_| raws.len() == 1);
                for raw in raws {
                    let (count, raw) = match raw {
                        RawAnswer::Answered { count, raw } => (count, raw),
                        RawAnswer::OutOfGas { count, error } => {
                            let failed =
                                Call3Result { success: false, returnData: AlloyBytes::new() };
                            group.extend(vec![failed; count]);
                            ran_out = Some(error);
                            continue;
                        }
                    };
                    let raw = match raw {
                        Ok(raw) => raw,
                        Err(e) if at.is_some() => {
                            note(&e);
                            debug!(error = %self.connection_error("overridden multicall", e), "a call under a block override failed");
                            honoured = false;
                            continue;
                        }
                        Err(e) => {
                            note(&e);
                            return Err(self.connection_error("multicall", e));
                        }
                    };
                    answered = true;
                    let count = checks + count;
                    let chunk = aggregate3Call::abi_decode_returns(&raw).map_err(|e| {
                        FeedError::Parsing(format!("Efficient PropAMM multicall: {e}"))
                    })?;
                    if chunk.len() != count {
                        return Err(FeedError::Parsing(format!(
                            "Efficient PropAMM multicall answered {} of {count} calls",
                            chunk.len()
                        )));
                    }
                    if let Some(key) = key {
                        keep(&|kept| {
                            kept.calls.insert(key, chunk.clone());
                        });
                    }
                    let mut chunk = chunk.into_iter();
                    if let Some(at) = at {
                        let checks: Vec<_> = chunk.by_ref().take(checks).collect();
                        if !runs_at(&checks, &at, clock) {
                            honoured = false;
                        }
                    }
                    group.extend(chunk);
                }
            }
            answers.push(honoured.then_some(group));
        }
        let asks_all = groups
            .iter()
            .any(|group| group.apart == Apart::OfAll);
        if let Some(error) = ran_out.filter(|_| asks_all && !answered) {
            return Err(error);
        }
        let mut read = Vec::with_capacity(words.len());
        for (place, word) in words {
            let word = word
                .answer()
                .await
                .inspect_err(note)
                .map_err(|e| self.connection_error("listing record", e));
            if let Ok(word) = word {
                keep(&|kept| {
                    kept.words.insert(place, word);
                });
            }
            read.push(word);
        }
        Ok(BatchAnswers {
            groups: answers,
            words: read,
            head,
            head_ms,
            head_spacing_ms,
            implementation,
        })
    }

    /// The call answering the number the node names the call's block by, one word either way: the
    /// EVM's `block.number`, or on Arbitrum and Robinhood, whose `block.number` is their parent
    /// chain's block and stays there under a block override, ArbSys's own height. Nothing else is
    /// read by number there: their fronts' clock is the block's second (mode 0).
    fn block_number_call(&self) -> Call3 {
        if matches!(self.chain, Chain::Arbitrum | Chain::Robinhood) {
            call(ARB_SYS_ADDRESS, arbBlockNumberCall {}.abi_encode())
        } else {
            call(MULTICALL3_ADDRESS, getBlockNumberCall {}.abi_encode())
        }
    }

    /// Adds to `batch` an `aggregate3` of `group`'s, of calldata `input`, at `block`, or where the
    /// group is asked at another moment under its block override and the state override `state`,
    /// else that of its sub-second.
    fn add_aggregate(
        &self,
        batch: &mut Batches<'_>,
        input: AlloyBytes,
        block: BlockId,
        group: &Group,
        state: Option<&serde_json::Value>,
    ) -> Result<Waiter<AlloyBytes>, FeedError> {
        let mut request = TransactionRequest::default()
            .to(MULTICALL3_ADDRESS)
            .input(TransactionInput::new(input));
        if let Apart::Alone { gas } = group.apart {
            request = request.gas_limit(gas);
        }
        let batch = match group.parts {
            Some(parts) => batch.for_one_more_of(parts),
            None => batch.for_one_more(),
        };
        match group.at {
            None => batch.add_call::<_, AlloyBytes>("eth_call", &(request, block)),
            Some(at) => batch.add_call::<_, AlloyBytes>(
                "eth_call",
                &(
                    request,
                    block,
                    state.map_or_else(|| state_override(&at), Clone::clone),
                    BlockOverride {
                        number: U64::from(at.number),
                        time: U64::from(at.time),
                        prev_randao: at.prev_randao(),
                    },
                ),
            ),
        }
        .map_err(|e| self.connection_error("multicall", e))
    }

    /// What the node answers to `waiter`, a sent `aggregate3` of `calls`, a chunk of `group`'s, the
    /// first `checks` of them its reads of the front's clock: one answer to them all.
    ///
    /// Where a chunk of a group asked [`Group::apart`] ran out of the gas the node grants an
    /// `eth_call`, one answer to each run of calls to one contract instead, each asked again after
    /// the same reads in an `aggregate3` of its own, all in one more JSON-RPC batch, or dealt out
    /// as the group's [`Parts`] say: a listing whose door costs that much takes no other listing's
    /// answers with it. A run that runs out
    /// again is asked in halves, a batch for each halving, down to [`LEAST_PART`] calls. What runs
    /// out even so is out of gas on its own, and is warned of the first time.
    async fn chunk_answers(
        &self,
        waiter: Waiter<AlloyBytes>,
        calls: Vec<Call3>,
        checks: usize,
        block: BlockId,
        group: &Group,
        state: Option<&serde_json::Value>,
    ) -> Result<Vec<RawAnswer>, FeedError> {
        let raw = waiter.await;
        let (checks, calls) = calls.split_at(checks);
        let raw = match (raw, group.apart) {
            (Err(e), Apart::Alone { .. }) => {
                let error = self.connection_error("multicall", e);
                return Ok(vec![RawAnswer::OutOfGas { count: calls.len(), error }]);
            }
            (raw, _) => raw,
        };
        if group.apart == Apart::No || !raw.as_ref().is_err_and(out_of_gas) {
            return Ok(vec![RawAnswer::Answered { count: calls.len(), raw }]);
        }
        let mut answered = vec![(calls, raw)];
        loop {
            let mut batch = Batches::new(self.provider.client());
            let mut asked = Vec::new();
            let mut kept = Vec::with_capacity(answered.len());
            for (part, raw) in answered {
                let parts = if raw.as_ref().is_err_and(out_of_gas) {
                    smaller_parts(part)
                } else {
                    Vec::new()
                };
                if parts.is_empty() {
                    kept.push((part, Some(raw)));
                }
                for part in parts {
                    let input = aggregate3Call { calls: [checks, part].concat() }
                        .abi_encode()
                        .into();
                    asked.push(self.add_aggregate(&mut batch, input, block, group, state)?);
                    kept.push((part, None));
                }
            }
            let none_asked = asked.is_empty();
            if !none_asked {
                batch
                    .send()
                    .await
                    .map_err(|e| self.connection_error("batch", e))?;
            }
            let mut raws = join_all(asked).await.into_iter();
            answered = kept
                .into_iter()
                .filter_map(|(part, raw)| Some((part, raw.or_else(|| raws.next())?)))
                .collect();
            if none_asked {
                break;
            }
        }
        let answers = answered.into_iter().map(|(run, raw)| {
            let count = run.len();
            match raw {
                Err(e) if out_of_gas(&e) => {
                    let error = self.connection_error("multicall", e);
                    self.warn_out_of_gas(run, &error);
                    RawAnswer::OutOfGas { count, error }
                }
                raw => RawAnswer::Answered { count, raw },
            }
        });
        Ok(answers.collect())
    }

    /// Warns the first time the calls of `run`, all to one contract, pass the node's gas on their
    /// own: by the contract and, where it is the front asked its plans, the listing they are of.
    fn warn_out_of_gas(&self, run: &[Call3], error: &FeedError) {
        let Some(call) = run.first() else {
            return;
        };
        let listing = quoteFromCall::abi_decode(&call.callData)
            .ok()
            .map(|plan| plan.listing.to::<u32>());
        let first = self
            .out_of_gas
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert((call.target, listing));
        if first {
            warn!(
                front = %self.front,
                contract = %call.target,
                ?listing,
                %error,
                "one contract's calls alone pass the gas the node grants an eth_call: they are \
                 read as refused, and its listings served without them or left out"
            );
        }
    }

    /// The calls that open each `aggregate3` run under a block override, from which the front's
    /// clock under it is computed: the block number and the timestamp, and the front's
    /// millisecond source. On Base that is BaseTime, also where the front's clock reads none. On
    /// Arbitrum, Robinhood, Ethereum and BNB Chain it is the front's own source alone: BNB Chain's
    /// millisecond precompile in mode 3, none in mode 0, and BaseTime is never called there.
    fn override_checks(&self, clock: Option<&FrontClock>) -> Vec<Call3> {
        let mut checks = vec![
            self.block_number_call(),
            call(MULTICALL3_ADDRESS, getCurrentBlockTimestampCall {}.abi_encode()),
        ];
        let source = clock.and_then(FrontClock::source);
        let source =
            if self.chain == Chain::Base { Some(source.unwrap_or(BASE_TIME)) } else { source };
        if let Some(source) = source {
            checks.push(call(source, timestampMsCall {}.abi_encode()));
        }
        checks
    }

    /// Whether a listing may be served on the sources of its record word 10, `w10`: its primary,
    /// and its backup where it has one, each approved where the caller names any. A listing with no
    /// primary has no source to read.
    fn approves(&self, w10: U256) -> bool {
        let (primary, backup) = (field(w10, 0, 32), field(w10, 32, 32));
        let approved = |id: u64| {
            self.price_sources.is_empty() ||
                u32::try_from(id).is_ok_and(|id| self.price_sources.contains(&id))
        };
        primary != 0 && approved(primary) && (backup == 0 || approved(backup))
    }

    /// Fails fatally when the front runs an implementation the caller's list leaves out; an empty
    /// list leaves out none. A slot of zero is no upgrade: no front stands there at the block the
    /// node answers from, not deployed yet or the node still syncing, and only the read fails.
    pub(super) fn check_implementation(&self, found: Address) -> Result<(), FeedError> {
        if found == Address::ZERO {
            return Err(FeedError::Connection(format!(
                "Efficient PropAMM: no front at {} on {}: its proxy names no implementation at the \
                 block the node answers from",
                self.front, self.chain
            )));
        }
        if !self.implementations.is_empty() && !self.implementations.contains(&found) {
            return Err(FeedError::Fatal(format!(
                "Efficient PropAMM: the front proxy {} runs implementation {found}, which is not \
                 one its deployment names",
                self.front
            )));
        }
        Ok(())
    }

    /// The head's milliseconds on a chain of `block_ms` blocks, where the head's header names
    /// them and its parent's are `block_ms` before them or more; else `None`, which is warned of. A
    /// chain whose blocks come faster than `block_ms` (a fork that shortens them) seals the next
    /// block before a side timed by `block_ms` ends, and a route priced from it then lands in a
    /// later block than it quoted. A head that came late (a validator that missed its turn) serves:
    /// a word fills in the block it is stamped for, whenever that block comes.
    fn on_cadence(
        &self,
        number: u64,
        head_ms: Option<u64>,
        spacing_ms: Option<u64>,
        block_ms: u64,
    ) -> Option<u64> {
        let on = head_ms.filter(|_| spacing_ms.is_some_and(|spacing| spacing >= block_ms));
        if on.is_none() && self.warned.due(Fault::OffCadence) {
            warn!(
                front = %self.front,
                head = number,
                ?head_ms,
                ?spacing_ms,
                "serving no listing until the chain's blocks are {block_ms} ms apart: the head's \
                 header names no milliseconds, its parent is not read, or the time between them \
                 is shorter, and a side's life is timed by {block_ms} ms"
            );
        }
        on
    }

    /// A transport failure, without the RPC URL or any part of it that may be a key: the HTTP
    /// client's errors quote the URL they failed on, and hold the page a gateway answered, which
    /// may repeat its path.
    fn connection_error(&self, what: &str, error: impl std::fmt::Display) -> FeedError {
        let error = endpoint_text(error.to_string(), &self.rpc_url, "<rpc url>");
        FeedError::Connection(format!("Efficient PropAMM {what}: {error}"))
    }
}

/// The fence kinds, bits 228-229 of a listing's settings word, that read a price print
/// (`PropAMMWords.FENCE_PRINT` and `FENCE_SESSION`).
const FENCE_PRINT: u64 = 0;
const FENCE_SESSION: u64 = 3;

/// The fence kind of a listing that reads no fence, whose word never carries
/// (`PropAMMWords.FENCE_NONE`).
const FENCE_NONE: u64 = 2;

/// Whether a listing's word may fill in the block after its landing, from its settings word: its
/// carry life (bits 230-231) is set and its fence kind (bits 228-229) is not NONE. The word's own
/// carry bits decide the rest, and the door reads them.
pub(super) fn listing_carries(settings: U256) -> bool {
    field(settings, 230, 2) != 0 && field(settings, 228, 2) != FENCE_NONE
}

/// How old the node's answer is at a poll that started at `from_ms` on the wall clock, its latest
/// block's time `timestamp`: seconds, negative where the block's time is ahead of the clock (the
/// metric records that as zero, see `telemetry::ANSWER_AGE`).
fn answer_age(from_ms: u64, timestamp: u64) -> f64 {
    Duration::from_millis(from_ms).as_secs_f64() - Duration::from_secs(timestamp).as_secs_f64()
}

/// The failure of a read whose node failed a call under the next block's overrides, for them or
/// for a reason of its own, or ignored them: on a chain whose builders land makers' updates,
/// nothing can be quoted without one. The node's own error is logged at debug level.
fn refused_next_block() -> FeedError {
    FeedError::Connection(
        "Efficient PropAMM node failed a call under the next block's overrides, or ignored them: \
         no listing on this chain can be quoted without one"
            .into(),
    )
}

/// The init code hash of the proxy a CREATE3 child is deployed through (Solady's `CREATE3`).
const CREATE3_PROXY_CODEHASH: B256 =
    b256!("21c35dbe1b344a2488cf3321d6ce542f8e9f305544ff09e4993a62319a497c1f");

/// The price contract of source `id` on a front whose builders land makers' updates: the CREATE3
/// child of `front` at salt `bytes32(id)`, the address the front's fill calls for that source.
pub(super) fn price_contract(front: Address, id: u32) -> Address {
    front
        .create2(B256::from(U256::from(id)), CREATE3_PROXY_CODEHASH)
        .create(1)
}

/// The slot of word `word` of listing `id`'s record in the front's storage.
pub(super) fn record_word_slot(id: u32, word: u8) -> U256 {
    let pools = U256::from_be_bytes(STORE_NAMESPACE.0) + U256::from(POOLS_INDEX);
    U256::from_be_bytes(keccak256((U256::from(id), pools).abi_encode()).0) + U256::from(word)
}

/// `bits` bits of `value` from bit `shift`.
pub(super) fn field(value: U256, shift: usize, bits: usize) -> u64 {
    ((value >> shift) & ((U256::from(1u8) << bits) - U256::from(1u8))).saturating_to()
}

/// The state override of an `eth_call` under the block override `at`: BaseTime's slot 0, which
/// stores the sub-second it adds to the block's second, set to `at`'s, where `at` reads BaseTime;
/// none otherwise.
pub(super) fn state_override(at: &At) -> serde_json::Value {
    let Some(SubSecond::BaseTime(sub)) = at.sub else {
        return serde_json::Value::Null;
    };
    let diff = serde_json::Map::from_iter([(
        B256::ZERO.to_string(),
        serde_json::Value::String(B256::from(U256::from(sub)).to_string()),
    )]);
    serde_json::Value::Object(serde_json::Map::from_iter([(
        BASE_TIME.to_string(),
        serde_json::json!({ "stateDiff": diff }),
    )]))
}

/// Whether an `aggregate3` run under the override `at` ran there: its opening reads of the block
/// number, the timestamp and the front's millisecond source show the override's number and time,
/// and the front's clock reading as `at` does.
fn runs_at(checks: &[Call3Result], at: &At, clock: Option<&FrontClock>) -> bool {
    let [number, time, source @ ..] = checks else {
        return false;
    };
    let number = decode::<getBlockNumberCall>(number, "block number").ok();
    let time = decode::<getCurrentBlockTimestampCall>(time, "timestamp").ok();
    let (Some(number), Some(time), Some(clock)) = (number, time, clock) else {
        return false;
    };
    let (number, time) = (number.saturating_to::<u64>(), time.saturating_to::<u64>());
    number == at.number &&
        time == at.time &&
        clock.reads(number, time, source.first().and_then(ms_reading)) == (at.ms, at.exact)
}

/// A millisecond source's answer, as the front takes it: a word, where the call succeeded and
/// returned at least one.
fn ms_reading(answer: &Call3Result) -> Option<u64> {
    (answer.success && answer.returnData.len() >= 32)
        .then(|| U256::from_be_slice(&answer.returnData[..32]).saturating_to())
}

/// A door's quote, or `None` where it refused.
fn quoted(answer: &Call3Result) -> Option<U256> {
    decode::<quoteCall>(answer, "door's quote").ok()
}

/// How many views every listing's pool is asked beside its door's samples: see [`pool_views`].
const POOL_VIEWS: usize = 4;

/// The most safety hooks a pool runs (`SAFETY_MAX_HOOKS`).
const MAX_HOOKS: usize = 4;

/// The bit of a pair's word that says a token of it is a tokenized stock, whose checks the front
/// runs ahead of each fill (`PAIR_ASSET`).
const PAIR_ASSET_BIT: usize = 15;

/// The most lenders a pool can have (`MAX_VENUES`), its ids 0 to 63. A larger count is no pool's.
const MAX_LENDERS: u8 = 64;

/// The most tokens a pool can have (`MAX_TOKENS`).
const MAX_TOKENS: u64 = 64;

/// The pool code version read with none named (`poolCodeVersion()`).
pub(super) const POOL_VERSION: u32 = 5;

/// How many actions a pool's compliance mask may name, a bit each: a word with a higher bit set
/// is no mask.
const COMPLIANCE_ACTIONS: usize = 6;

/// The bits of a compliance mask that have a swap ask the pool's hook: of the swap's caller, and
/// of its recipient (`COMPLIANCE_ACT_SWAP_CALLER` and `COMPLIANCE_ACT_SWAP_RECIPIENT`).
const SWAP_CALLER_BIT: usize = 1;
const SWAP_RECIPIENT_BIT: usize = 2;

/// The type of a compliance hook a swap asks, the full hook (`COMPLIANCE_HOOK_TYPE_FULL`). Type
/// 0 is a list of depositors, which no swap asks, and there is no other.
const COMPLIANCE_HOOK_FULL: u8 = 1;

/// The views `door`'s pool is asked beside its samples: the [`POOL_VIEWS`] of every pool, its code
/// version and its compliance hook, which [`quotable_pool`] reads, and how many tokens it has and
/// its safety hooks, which its fills' gas counts, then on a credit listing the two [`held`] reads,
/// what it holds of the quote and of the base, and, where it named its router, whether that is
/// stopped, and last, on every listing, each of the pool's lenders by its id, as many as the
/// opening request counted. Its calls are side by side, but for the router's: a read that splits
/// its calls by contract (see [`DoorsReader::chunk_answers`]) asks a pool's together.
fn pool_views(door: &OpenDoor) -> Vec<Call3> {
    let ask = |view| call(door.pool, view);
    let mut views = vec![
        ask(poolCodeVersionCall {}.abi_encode()),
        ask(complianceConfigCall {}.abi_encode()),
        ask(tokenCountCall {}.abi_encode()),
        ask(safetyHooksCall {}.abi_encode()),
    ];
    if door.credit {
        let (base, quote) = door.indices;
        views.extend([quote, base].map(|token| ask(custodyOfCall { token }.abi_encode())));
        views.extend(
            door.router
                .map(|router| call(router, globalPausedCall {}.abi_encode())),
        );
    }
    let lenders = door.lenders.unwrap_or_default();
    views.extend((0..lenders).map(|id| ask(venueInfoCall { id }.abi_encode())));
    views
}

/// Each of `doors`' pools' `answers` to its [`pool_views`], asked for the doors in their order.
fn views_of<'a>(
    doors: &'a [OpenDoor],
    mut answers: &'a [Call3Result],
) -> impl Iterator<Item = &'a [Call3Result]> {
    doors.iter().map(move |door| {
        let count = pool_views(door)
            .len()
            .min(answers.len());
        let (views, rest) = answers.split_at(count);
        answers = rest;
        views
    })
}

/// A call's answer as exactly `N` words: `None` where the call failed or answered any other
/// length, a shorter answer and a longer one alike.
pub(super) fn exact_words<const N: usize>(answer: &Call3Result) -> Option<[U256; N]> {
    let data = &answer.returnData;
    if !answer.success || data.len() != N * 32 {
        return None;
    }
    Some(std::array::from_fn(|word| U256::from_be_slice(&data[word * 32..(word + 1) * 32])))
}

/// What a call returned, where it answered the very bytes that encodes to: `None` where it failed
/// or answered any other length, or a word out of its type's range.
fn whole<C: SolCall>(answer: &Call3Result) -> Option<C::Return> {
    let returned = C::abi_decode_returns(&answer.returnData).ok()?;
    let whole = answer.success && C::abi_encode_returns(&returned)[..] == answer.returnData[..];
    whole.then_some(returned)
}

/// The bits of a lender's flags (`venueInfo(uint8)`) that say whether a route may draw on it: live,
/// fenced off, in bad debt. It may where the first alone of the three is set.
const LENDER_LIVE: u8 = 1 << 0;
const LENDER_FENCED: u8 = 1 << 1;
const LENDER_IN_BAD_DEBT: u8 = 1 << 6;

/// The bit of a lender's flags that says the pool may borrow from it.
const LENDER_LENDS: u8 = 1 << 2;

/// The kind of a Moolah lender (Lista), which gives no loan under a least size. A pool that does
/// not answer `swapSteps` may quote such a loan and then revert.
const LENDER_MOOLAH: u8 = 3;

/// What a credit listing's pool holds of the quote token, which its bid pays, and of the base
/// token, which its ask pays, each over the floor the pool keeps idle, from its answers to its
/// views ([`pool_views`]): its swap pays a fill from that before it asks a lender. Zero where an
/// answer is not whole, and on a listing with no credit mode, whose pool is not asked.
fn held(views: &[Call3Result]) -> [U256; 2] {
    std::array::from_fn(|side| {
        views
            .get(POOL_VIEWS + side)
            .and_then(whole::<custodyOfCall>)
            .map_or(U256::ZERO, |own| {
                U256::from(
                    own.custody
                        .saturating_sub(own.idleFloor),
                )
            })
    })
}

/// Whether the router that `door`'s lenders sit at is stopped, from its pool's answers to its views
/// ([`pool_views`]): the pool then takes no new loan, which no quote shows. Not where the pool
/// named none, or the router did not answer.
fn no_loans(door: &OpenDoor, views: &[Call3Result]) -> bool {
    door.router.is_some() &&
        views
            .get(POOL_VIEWS + 2)
            .and_then(whole::<globalPausedCall>) ==
            Some(true)
}

/// Whether `step` takes a new loan, a first or a further one.
fn is_loan(step: StepDesc) -> bool {
    matches!(step.op, StepOp::BorrowFirst | StepOp::BorrowOwing)
}

/// Whether a swap may draw on `lender`.
fn open(lender: &venueInfoReturn) -> bool {
    lender.flags & (LENDER_LIVE | LENDER_FENCED | LENDER_IN_BAD_DEBT) == LENDER_LIVE
}

/// Each of the `count` lenders of a listing's pool, by its id, from the pool's answers to its views
/// ([`pool_views`]), whose last they are: `None` for one that did not answer whole.
fn lenders_of(
    views: &[Call3Result],
    count: u8,
) -> impl Iterator<Item = Option<venueInfoReturn>> + '_ {
    let ahead = views
        .len()
        .saturating_sub(usize::from(count));
    (0..usize::from(count)).map(move |id| {
        views
            .get(ahead + id)
            .and_then(whole::<venueInfoCall>)
    })
}

/// The lenders' figure for a credit listing's routed sizes, from its pool's answers to its views
/// ([`pool_views`]) and its `count` of lenders: the least figure of the lenders a route of the
/// listing's pair may draw on, those that take either of the tokens at `indices` and lend the
/// other, since the fill picks between them. `None`, and those sizes are not quoted, where the pool
/// has no such lender, where one of them is Moolah's (this pool answers no `swapSteps`, which would
/// refuse a loan under that lender's least), where two of them lend to one of the pool's credit
/// pairs (it then borrows from one of the two by the size, and the door may refuse a size between
/// two it fills), and where they are not known: the count, or a lender it counts, did not answer
/// whole.
fn routable(
    views: &[Call3Result],
    count: Option<u8>,
    (base, quote): (u8, u8),
    chain: Chain,
) -> Option<u64> {
    let lenders: Vec<_> = lenders_of(views, count?).collect::<Option<_>>()?;
    let open: Vec<_> = lenders
        .into_iter()
        .filter(|lender| {
            let pair = (lender.collIdx, lender.debtIdx);
            (pair == (base, quote) || pair == (quote, base)) && open(lender)
        })
        .collect();
    let mut pairs = BTreeSet::new();
    if !open.iter().all(|lender| {
        lender.kind != LENDER_MOOLAH &&
            (lender.flags & LENDER_LENDS == 0 || pairs.insert(lender.pairId))
    }) {
        return None;
    }
    open.iter()
        .map(|lender| {
            VenueKind::from_u8(lender.kind)
                .unwrap_or(VenueKind::Unknown(lender.kind))
                .least_step_gas(chain)
        })
        .min()
}

/// Why a listing on a pool is not quoted, from the pool's answers to its views ([`pool_views`]) at
/// the block the listing's door is sampled at, `versions` the pool code versions read.
///
/// A fill asks its pool's compliance hook what the door's quote does not: one of the full type
/// refuses a swap by its caller or its recipient where its mask says. The hook can change between
/// two reads (on an open pool its operator's change waits the pool's delay, and only the pool's
/// guardian may tighten the same hook at once), so it is read with every sample of the door, at
/// its block. A listing is quoted on a pool of one of `versions` whose `complianceConfig()` names
/// no hook that screens a swap. Anything else is no pool to quote on, for this read: any other
/// version, a call that failed, an answer shorter or longer than the view's own, a hook that is no
/// address, a mask or a hook type out of range.
fn quotable_pool(views: &[Call3Result], versions: &BTreeSet<u32>) -> Result<(), &'static str> {
    let [version, compliance, ..] = views else {
        return Err("its pool's views were not answered");
    };
    let version = exact_words::<1>(version)
        .and_then(|[version]| u32::try_from(version).ok())
        .ok_or("its pool's code version did not answer whole")?;
    if !versions.contains(&version) {
        return Err("its pool's code version is not one this feed reads");
    }
    let [hook, mask, hook_type] =
        exact_words::<3>(compliance).ok_or("its pool's compliance hook did not answer whole")?;
    let full = U256::from(COMPLIANCE_HOOK_FULL);
    let clean =
        (hook >> 160usize).is_zero() && (mask >> COMPLIANCE_ACTIONS).is_zero() && hook_type <= full;
    if !clean {
        return Err("its pool's compliance hook answered a word out of its range");
    }
    let screens_swaps = !hook.is_zero() &&
        hook_type == full &&
        (mask.bit(SWAP_CALLER_BIT) || mask.bit(SWAP_RECIPIENT_BIT));
    if screens_swaps {
        return Err("its pool's compliance hook screens swaps");
    }
    Ok(())
}

/// The limit is common to both directions. Lender access is checked per plan.
#[derive(Debug, Clone)]
struct PoolQuotePlan {
    lenders: StepsLenderScan,
    gas_limit_addition: u64,
    held: [U256; 2],
    /// How many safety hooks the pool named; `None` where it didn't answer.
    hooks: Option<u64>,
    direct_gas: u64,
}

impl PoolQuotePlan {
    /// Whether the sizes that `ask` decides by may stand for the others at `door`. Not where a
    /// print, a stock's checks or a safety hook can refuse any size at any time, where a lender
    /// gives no loan under a least one, nor where the pool names no steps. Where two lenders of a
    /// pair lend, only while each size is asked for its steps at every moment.
    fn settles(&self, door: &OpenDoor, ask: &SideAsk) -> bool {
        let lends = !door.credit ||
            (door.step_mode.uses_step_plans() &&
                !self.lenders.least_loan() &&
                (!self.lenders.two_lend || ask.stepped.len() == ask.sizes.len()));
        lends && !door.prints && !door.stock && self.hooks == Some(0)
    }

    /// What its safety hooks add to a fill's charge ([`hooks_gas`]), nothing where it didn't show
    /// them.
    fn hooks_gas(&self, routed: bool) -> u64 {
        hooks_gas(self.hooks.unwrap_or_default(), routed)
    }

    /// The lender that each of `samples`, in increasing size, is charged the read of where the pool
    /// pays it from its own tokens after one: `None` for the least dear in reach. The pool doesn't
    /// name it, but the next larger size that takes a step does. A loan paid back there or a pledge
    /// freed was read first. A new loan's lender was read too as near under it as 1/128 of its
    /// size, unless another lender of a pair or a safety hook can come before it.
    fn lenders_read(&self, samples: &[(U256, Option<ClassifiedSample>)]) -> Vec<Option<VenueKind>> {
        let alone = self.hooks == Some(0) && !self.lenders.two_lend;
        let (mut read, mut loan) = (None, None);
        let mut lenders: Vec<_> = samples
            .iter()
            .rev()
            .map(|&(size, sample)| {
                match sample.and_then(|sample| sample.step_class) {
                    Some(StepGasClass::OneStep(step) | StepGasClass::TwoStep(step, _)) => {
                        let lends = is_loan(step);
                        read = (!lends).then_some(step.kind);
                        loan = (lends && alone).then_some((size, step.kind));
                    }
                    Some(StepGasClass::OwnCoinsAfterLenderRead) => {
                        if let Some((above, kind)) = loan {
                            if above - size <= above >> 7usize {
                                read = Some(kind);
                            }
                        }
                    }
                    Some(StepGasClass::OwnCoinsCheapFill | StepGasClass::OwnCoinsNoLenderRead) |
                    None => {}
                }
                read
            })
            .collect();
        lenders.reverse();
        lenders
    }
}

#[derive(Debug, Clone, Default)]
struct StepsLenderScan {
    route_gas: Option<u64>,
    reachable_kinds: Vec<VenueKind>,
    // The kind of each lender of the pool that a hook can read, whatever its pair.
    held_at: Vec<VenueKind>,
    // Keep the original venue ids even when a lender cannot be used.
    venues: Vec<Option<VenueKind>>,
    // Two lenders of one pair lend.
    two_lend: bool,
    // Whether an open lender takes the token that a bid pays out as its pledge, and that an ask
    // does.
    pledged: [bool; 2],
    // What a swap's limit needs for the lenders of a pair beside its cheapest, those fenced off or
    // in bad debt among them.
    beside: u64,
    incomplete: bool,
    // Whether no lender gives a new loan, the router they sit at being stopped ([`no_loans`]).
    no_loans: bool,
}

impl StepsLenderScan {
    fn accepts(&self, step: StepDesc) -> bool {
        self.venues
            .get(usize::from(step.venue_id)) ==
            Some(&Some(step.kind)) &&
            !(self.no_loans && is_loan(step))
    }

    /// Whether a lender may give no loan under a least size: Lista's Moolah, and one of a kind not
    /// known or that didn't answer.
    fn least_loan(&self) -> bool {
        self.reachable_kinds
            .iter()
            .any(|kind| matches!(kind, VenueKind::ListaMoolah | VenueKind::Unknown(_)))
    }

    /// Whether the pool may refuse a size between two that it fills: for a lender's least loan, or
    /// where two of one pair lend, as the first can hold less room than its cash and caps say.
    fn holes(&self) -> bool {
        self.two_lend || self.least_loan()
    }

    /// What one swap adds to a transaction's gas limit on a pool that takes at most `steps` lender
    /// steps, on a listing with a `credit` mode or without, where no swap takes one.
    fn limit(&self, credit: bool, steps: u8) -> u64 {
        if credit {
            gas_limit_addition(steps, &self.reachable_kinds) + self.beside
        } else {
            gas_limit_addition(0, &[])
        }
    }
}

/// Loans and repayments use only live, unfenced lenders without bad debt.
/// A refused or unreadable slot cannot back either step of a size.
fn routable_with_steps(
    views: &[Call3Result],
    count: Option<u8>,
    (base, quote): (u8, u8),
    chain: Chain,
) -> StepsLenderScan {
    let Some(count) = count else {
        return StepsLenderScan {
            incomplete: true,
            pledged: [true; 2],
            reachable_kinds: vec![VenueKind::Unknown(u8::MAX)],
            held_at: vec![VenueKind::Unknown(u8::MAX)],
            ..Default::default()
        };
    };
    let mut scan = StepsLenderScan::default();
    let mut pairs = BTreeSet::new();
    // By pair: what each of its lenders takes to read, and whether a step can use one of them.
    let mut reads: BTreeMap<u8, (Vec<u64>, bool)> = BTreeMap::new();
    let mut unread = 0;
    for lender in lenders_of(views, count) {
        scan.venues.push(None);
        let Some(lender) = lender else {
            unread += VenueKind::Unknown(u8::MAX).read_gas_limit();
            scan.incomplete = true;
            scan.pledged = [true; 2];
            scan.held_at
                .push(VenueKind::Unknown(u8::MAX));
            continue;
        };
        if lender.flags & LENDER_LIVE == 0 {
            continue;
        }
        let read_as = VenueKind::from_u8(lender.kind).unwrap_or(VenueKind::Unknown(lender.kind));
        scan.held_at.push(read_as);
        let pair = (lender.collIdx, lender.debtIdx);
        if pair != (base, quote) && pair != (quote, base) {
            continue;
        }
        let (of_pair, open) = reads.entry(lender.pairId).or_default();
        of_pair.push(read_as.read_gas_limit());
        if lender.flags & (LENDER_FENCED | LENDER_IN_BAD_DEBT) != 0 {
            continue;
        }
        *open = true;
        let Some(kind) = VenueKind::from_u8(lender.kind) else {
            scan.incomplete = true;
            continue;
        };
        if let Some(own) = scan.venues.last_mut() {
            *own = Some(kind);
        }
        scan.two_lend |= lender.flags & LENDER_LENDS != 0 && !pairs.insert(lender.pairId);
        scan.pledged[usize::from(pair == (base, quote))] = true;
        if !scan.reachable_kinds.contains(&kind) {
            scan.reachable_kinds.push(kind);
        }
        let gas = kind.least_step_gas(chain);
        scan.route_gas = Some(
            scan.route_gas
                .map_or(gas, |prior| prior.min(gas)),
        );
    }
    // A lender that didn't answer is of a kind not known.
    if scan.incomplete {
        scan.reachable_kinds
            .push(VenueKind::Unknown(u8::MAX));
    }
    // A swap reads every lender of a pair ahead of its steps, fenced off or in bad debt too, as the
    // pair's debt cap counts what is owed at each. A step counts one of them, and a lender that
    // didn't answer can be of any pair and kind. Two loans at one pair are the most a swap takes.
    let second = reads
        .values()
        .any(|(of_pair, _)| of_pair.len() > 1);
    scan.beside = reads
        .values()
        .map(|(of_pair, open)| {
            let counted = of_pair.iter().min().filter(|_| *open);
            of_pair.iter().sum::<u64>() - counted.copied().unwrap_or(0)
        })
        .sum::<u64>() +
        unread +
        if second { SECOND_LENDER_GAS_LIMIT } else { 0 };
    scan
}

/// One classified sample at one moment: its output, path, optional `swapSteps` gas class, and
/// whether its `(path, step_count, resolved_gas)` flipped across moments of the sampling window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ClassifiedSample {
    output: U256,
    path: FillPath,
    step_class: Option<StepGasClass>,
    unstable_step: bool,
}

/// The front's plan of a size: the output it names, and whether the credit route fills it.
fn planned(answer: &Call3Result) -> Option<(U256, bool)> {
    let plan = decode::<quoteFromCall>(answer, "front's quoteFrom").ok()?;
    let routed = U256::from(1u8) << ROUTED;
    Some((plan & (routed - U256::from(1u8)), plan.bit(ROUTED)))
}

/// One side's samples at one block: the door's `quotes` at each of `sizes`, on a credit listing
/// the front's `plans` at each, and when `swapSteps` is active the pool's `steps` at each it was
/// asked at. A size not asked its quote takes its plan's. A routed size not asked for its steps
/// has no class.
fn classify(
    sizes: &[U256],
    quotes: &[Asked<'_>],
    plans: Option<&[Call3Result]>,
    steps: Option<&[Asked<'_>]>,
    side_cap: Option<StepCapability>,
    pool: Option<&PoolQuotePlan>,
    bid: bool,
) -> ClassifiedSamples {
    sizes
        .iter()
        .zip(quotes)
        .enumerate()
        .map(|(k, (&size, quote))| {
            let plan = plans.map(|plans| plans.get(k).and_then(planned));
            let output = match *quote {
                Asked::Not => plan.flatten().map(|(output, _)| output),
                Asked::Answered(answer) => answer.and_then(quoted),
            };
            let base = match plan {
                None => output.map(|output| (output, FillPath::Custody)),
                Some(plan) => output
                    .zip(plan)
                    .and_then(|(output, (plan, routed))| {
                        if routed {
                            Some((output, FillPath::Route))
                        } else {
                            (plan == output).then_some((output, FillPath::Custody))
                        }
                    }),
            };
            let sample = match (base, steps) {
                (None, _) => None,
                (Some((output, path)), None) => {
                    Some(ClassifiedSample { output, path, step_class: None, unstable_step: false })
                }
                (Some((output, FillPath::Custody)), Some(_)) => {
                    // Direct custody fills (`!ROUTED`) settle at the door without entering
                    // `pool.swap`, so they are charged the direct lane's figure whatever
                    // `pool.swapSteps` says.
                    Some(ClassifiedSample {
                        output,
                        path: FillPath::Custody,
                        step_class: Some(StepGasClass::OwnCoinsCheapFill),
                        unstable_step: false,
                    })
                }
                (Some((output, path @ FillPath::Route)), Some(steps)) => {
                    let plan = match steps.get(k) {
                        Some(Asked::Not) => {
                            let sample = ClassifiedSample {
                                output,
                                path,
                                step_class: None,
                                unstable_step: false,
                            };
                            return (size, Some(sample));
                        }
                        Some(Asked::Answered(answer)) => answer.and_then(decode_plan),
                        None => None,
                    };
                    plan.and_then(|plan| {
                        let cap = side_cap?;
                        if plan.status != StepStatus::Fillable || plan.capability != cap {
                            return None;
                        }
                        let pool = pool?;
                        let lenders = &pool.lenders;
                        if plan.step_count() > 0 {
                            if !plan
                                .step1
                                .into_iter()
                                .chain(plan.step2)
                                .all(|step| lenders.accepts(step))
                            {
                                return None;
                            }
                        } else if (lenders.route_gas.is_none() || lenders.incomplete) &&
                            output > pool.held[usize::from(!bid)]
                        {
                            return None;
                        }
                        let mut step_class = plan.gas_class(path)?;
                        // A pool with safety hooks is charged as one that reads its lender.
                        if step_class == StepGasClass::OwnCoinsNoLenderRead &&
                            pool.hooks
                                .is_some_and(|hooks| hooks > 0) &&
                            lenders.pledged[usize::from(!bid)]
                        {
                            step_class = StepGasClass::OwnCoinsAfterLenderRead;
                        }
                        Some(ClassifiedSample {
                            output,
                            path,
                            step_class: Some(step_class),
                            unstable_step: false,
                        })
                    })
                }
                (Some((_, FillPath::StepGas(_))), Some(_)) => None,
            };
            (size, sample)
        })
        .collect()
}

/// One size's fill over two moments: the lesser output where both take the same path and share
/// the same `(path_bucket, step_count, resolved_gas)` window key. Where the pool can refuse a size
/// between two that it fills (`holes`), both have to go to the same lenders too: with a size paid
/// at one lender first and at another later, one under it can be refused later.
///
/// - Two 1-step ops that resolve to identical gas (such as `RepayFullAndFree` and `RepayPartial` on
///   the same lender) stay stable instead of dropping the sample. So does a swap from the pool's
///   own tokens that reads a lender at one moment alone: it is charged as if it read none.
/// - When `(path, step_count, resolved_gas)` flips across the window, marks `unstable_step = true`
///   so the ladder skips that boundary point with a step break instead of truncating higher
///   liquidity (while legacy pools keep their exact zero-output routed sentinel).
fn over_both(
    here: ClassifiedSample,
    there: ClassifiedSample,
    chain: Chain,
    holes: bool,
) -> ClassifiedSample {
    let any_routed = here.path == FillPath::Route || there.path == FillPath::Route;
    if here.unstable_step || there.unstable_step {
        return ClassifiedSample {
            output: U256::ZERO,
            path: if any_routed { FillPath::Route } else { FillPath::Custody },
            step_class: None,
            unstable_step: true,
        };
    }
    let same_step = match (here.step_class, there.step_class) {
        (None, None) => true,
        (Some(a), Some(b)) => {
            a.window_key(chain) == b.window_key(chain) && (!holes || a.lenders() == b.lenders())
        }
        (Some(_), None) | (None, Some(_)) => false,
    };
    if here.path == there.path && same_step {
        ClassifiedSample {
            output: here.output.min(there.output),
            path: here.path,
            step_class: there
                .step_class
                .filter(|class| *class == StepGasClass::OwnCoinsNoLenderRead)
                .or(here.step_class),
            unstable_step: false,
        }
    } else if here.step_class.is_some() || there.step_class.is_some() {
        ClassifiedSample {
            output: U256::ZERO,
            path: if any_routed { FillPath::Route } else { FillPath::Custody },
            step_class: None,
            unstable_step: true,
        }
    } else {
        ClassifiedSample {
            output: U256::ZERO,
            path: FillPath::Route,
            step_class: None,
            unstable_step: false,
        }
    }
}

/// Resolves classified samples for one side into `(samples, route_from, optional per-rung gas)`.
/// On legacy pools this runs [`stepped`] and [`custody_run`] identically to before; when
/// `swapSteps` is active, each sample is charged by its step class on `chain` and by the pool's
/// safety hooks, and any window-unstable boundary point is recorded as
/// [`RungGas::UnstableBoundary`] so the ladder skips it with a step break instead of amputating
/// higher-size liquidity.
fn finalize_side_samples(
    samples: Vec<(U256, Option<ClassifiedSample>)>,
    pool_plan: &PoolQuotePlan,
    step_mode: SwapStepsMode,
    chain: Chain,
) -> (Samples, Option<U256>, Option<RungGasMap>) {
    if !step_mode.uses_step_plans() {
        let plain: Vec<_> = samples
            .into_iter()
            .map(|(size, sample)| (size, sample.map(|s| (s.output, s.path))))
            .collect();
        let (samples, route_from) = stepped(plain);
        let (samples, route_from) =
            custody_run(samples, route_from, pool_plan.lenders.route_gas.is_none());
        return (samples, route_from, None);
    }
    let lenders = pool_plan.lenders_read(&samples);
    let mut route_from = None;
    let mut rung_gas = BTreeMap::new();
    let out = samples
        .into_iter()
        .zip(&lenders)
        .map(|((size, sample), lender)| {
            let Some(sample) = sample else {
                return (size, None);
            };
            match sample.path {
                FillPath::Custody if route_from.is_some() => (size, None),
                FillPath::Route | FillPath::Custody => {
                    if sample.path == FillPath::Route {
                        route_from.get_or_insert(size);
                    }
                    if sample.unstable_step {
                        rung_gas.insert(size, RungGas::UnstableBoundary);
                        return (size, None);
                    }
                    let Some(class) = sample.step_class else {
                        return (size, None);
                    };
                    let kinds = lender
                        .as_ref()
                        .map_or(&pool_plan.lenders.reachable_kinds[..], std::slice::from_ref);
                    let gas = class.gas(chain, kinds) +
                        pool_plan.hooks_gas(sample.path == FillPath::Route);
                    rung_gas.insert(size, RungGas::Stable { gas, class });
                    (size, Some(sample.output))
                }
                FillPath::StepGas(_) => (size, None),
            }
        })
        .collect();
    (out, route_from, Some(rung_gas))
}

/// A side's classified samples as its ladder takes them, and the least size that routes: a
/// custody sample above a routed one is no sample, which ends the ladder's run there, as a
/// refusal does. A side of any other listing, every sample inside custody, is unchanged.
fn stepped(samples: Vec<(U256, Option<(U256, FillPath)>)>) -> (Samples, Option<U256>) {
    let mut route_from = None;
    let samples = samples
        .into_iter()
        .map(|(size, sample)| {
            let output = match sample {
                Some((output, FillPath::Route)) => {
                    route_from.get_or_insert(size);
                    Some(output)
                }
                Some((output, FillPath::Custody)) if route_from.is_none() => Some(output),
                Some((_, FillPath::Custody | FillPath::StepGas(_))) | None => None,
            };
            (size, output)
        })
        .collect();
    (samples, route_from)
}

/// A side's samples and its least routed size, or where `custody_only`, its custody run alone:
/// every sample at or above the least routed size is dropped.
fn custody_run(
    samples: Samples,
    route_from: Option<U256>,
    custody_only: bool,
) -> (Samples, Option<U256>) {
    match route_from {
        Some(from) if custody_only => (
            samples
                .into_iter()
                .map(|(size, output)| (size, output.filter(|_| size < from)))
                .collect(),
            None,
        ),
        _ => (samples, route_from),
    }
}

/// The failure of a read whose block `number`, of time `timestamp`, trails the wall clock's second
/// `now` by more than a poll allows.
pub(super) fn lagging(now: u64, number: u64, timestamp: u64) -> FeedError {
    FeedError::Connection(format!(
        "Efficient PropAMM read is {} s behind: block {number} is of {timestamp}",
        now.saturating_sub(timestamp)
    ))
}

/// Calls to each listing's door in the second request, after which a credit listing's pool is asked
/// two: see [`DoorsReader::open_doors`].
const DOOR_CALLS: usize = 5;

/// Words of each listing's record read in the second request: its settings, session, source and
/// live-source words, and its two board words.
const RECORD_WORDS: usize = 6;

/// The first millisecond at which a listing's standing word fills nothing, as the front reads it
/// (`doorView`'s `word`): it stands for its life from its maker time, capped at the front's
/// `maxTtlMs`, until the front's age clock passes its end. On Base the front's clock is the block's
/// own milliseconds; where it falls back to the block's second, the age clock adds `ageSlackMs`,
/// which this takes off the word's end in either case. The result bounds the listing's life from
/// above only: it stops sooner when the operator replaces the word, when its controls refuse every
/// fill, or when the door refuses the price print the listing reads, which the asks at each second
/// of the book's life show (see [`DoorsReader::sample`]).
pub(super) fn runs_out_ms(word: U256, clock: &Timing) -> u64 {
    let maker_ms = field(word, 72, 48);
    let life_ms = (field(word, 120, 16) * 1000).min(clock.maxTtlMs.saturating_to());
    (maker_ms + life_ms + 1).saturating_sub(clock.ageSlackMs.saturating_to())
}

/// The quote a state map `state` (an `eth_call` state override) writes to slot `slot` of
/// `account`, read in a desk contract's quote word layout ([`Quote::of_desk_word`]): the quote a
/// fill in the map's block reads. `None` where the map writes no such slot, and the fill reads the
/// head's word.
fn written_quote(state: &serde_json::Value, account: Address, slot: U256) -> Option<Quote> {
    let written = state
        .as_object()?
        .iter()
        .find(|(key, _)| key.parse::<Address>().ok() == Some(account))?
        .1
        .get("stateDiff")?
        .as_object()?;
    let word = written
        .iter()
        .find(|(key, _)| key.parse::<U256>().ok() == Some(slot))?
        .1
        .as_str()?
        .parse::<U256>()
        .ok()?;
    Some(Quote::of_desk_word(B256::from(word)))
}

/// Whether `view` holds what the front writes in the fields a quote is read from: two tokens, their
/// places in the pool, and in its last word a step base. A build of the front that added a field
/// ahead of those would answer other words there.
fn view_holds(view: &DoorView) -> bool {
    view.token0 != view.token1 &&
        view.baseIndex != view.quoteIndex &&
        matches!(view.stepPpm, 1 | 2 | 5 | 10)
}

/// The front's `doorView` answer: its first [`VIEW_WORDS`] words, the last the listing's step
/// base. Words a later build of the front adds after them are passed over.
fn door_view(answer: &Call3Result) -> Result<DoorView, FeedError> {
    let mut words = answer.clone();
    words
        .returnData
        .0
        .truncate(VIEW_WORDS * 32);
    decode::<doorViewCall>(&words, "front's doorView")
}

/// A listing's taker tip cap as the front stores it (`doorView`'s `tipCap`: a 12-bit mantissa
/// and a 4-bit exponent of 10), in wei per gas above the base fee; `None` for 0, no cap.
pub(super) fn tip_cap_wei(stored: u16) -> Option<U256> {
    let mantissa = U256::from(stored & 0xfff);
    let exponent = U256::from(stored >> 12);
    (stored != 0).then(|| mantissa * U256::from(10u8).pow(exponent))
}

/// The inputs the most-fillable reads of `listing` ask for, of its token 0 and of its token 1:
/// `None`, and a line in the log, where the feed was not given one of them.
fn probes_of(
    listing: &Listing,
    decimals: impl Fn(&Address) -> Option<u32>,
) -> Option<(U256, U256)> {
    let probes = decimals(&listing.token0)
        .zip(decimals(&listing.token1))
        .map(|(decimals0, decimals1)| (probe(decimals0), probe(decimals1)));
    if probes.is_none() {
        debug!(
            listing = listing.id,
            token0 = %listing.token0,
            token1 = %listing.token1,
            "skipping listing of a token the feed was not given"
        );
    }
    probes
}

/// The input the most-fillable read asks for, of a token with `decimals`.
fn probe(decimals: u32) -> U256 {
    U256::from(10u64).pow(U256::from(decimals + PROBE_WHOLE_TOKENS_EXP))
}

impl OpenSide {
    /// Whether every first ask ([`reach_probes`]) is past the maker's depth, as where the door
    /// reports all of it as fillable: a search finds nothing there.
    fn fills_its_depth(&self) -> bool {
        self.walk
            .and_then(|walk| walk.level_ends().last().copied())
            .is_some_and(|depth| {
                reach_probes(self)
                    .first()
                    .is_none_or(|&size| size > depth)
            })
    }
}

/// The first asks of a credit listing's side that may route, in increasing size, none of them a
/// size its most-fillable read already covers.
///
/// Every side is asked across the scale of its token: [`REACH_PROBES`] sizes a factor of four
/// apart, the largest about 950,000 whole tokens (its probe over 2^20) and the smallest about
/// 0.0002. A side reporting some custody fillable is also asked finely above it: the most fillable
/// plus a 64th of it (at least 1 unit), then that step doubled, [`REACH_PROBES`] times in all, up
/// to 1,025 times it, merged with the token-scale probes so residual custody dust never caps route
/// discovery below token scale. Where the maker's depth takes a larger input than all of those, it
/// is asked too, and every fourth part of it down to them.
fn reach_probes(side: &OpenSide) -> Vec<U256> {
    let mut probes: Vec<_> = (0..REACH_PROBES)
        .map(|step| side.probe >> (20 + 2 * step))
        .collect();
    if !side.fillable.is_zero() {
        let step_unit = (side.fillable >> 6usize).max(U256::from(1u8));
        probes.extend((0..REACH_PROBES).map(|step| {
            side.fillable
                .saturating_add(step_unit.saturating_mul(U256::from(1u64 << step)))
        }));
    }
    let largest = probes
        .iter()
        .max()
        .copied()
        .unwrap_or_default();
    let depth = side
        .walk
        .and_then(|walk| walk.level_ends().last().copied())
        .unwrap_or_default()
        .min(side.probe);
    probes.extend(
        successors(Some(depth), |size| Some(*size >> 2)).take_while(|size| *size > largest),
    );
    probes.retain(|size| *size > side.fillable);
    probes.sort_unstable();
    probes.dedup();
    probes
}

/// The first asks of one side of a credit listing that may route: see [`reach_probes`].
const REACH_PROBES: usize = 17;

/// The even steps a credit listing's side is refined in, up to the most it reports fillable, and
/// from its reach up to the first size its door refused: see [`DoorsReader::side_sizes`]. The
/// reach is a size the door answered and the true most lies under the next size refused, so a
/// side's first poll quotes it at most 3/11 less than that most: the door names no exact most for a
/// route. The next polls narrow that as they do a gap ([`gap_sizes`]). A side whose door fills the
/// largest first ask is quoted to that ask, and one whose door refuses them all is quoted no route.
const REACH_STEPS: u64 = 8;

/// The part a bid's least size lies over the least it fills, one in this many, where that is
/// reckoned at the last read's price ([`DoorsReader::side_sizes`]).
const KEPT_MARGIN: u64 = 128;

/// `step` of [`REACH_STEPS`] even steps across `gap`: `gap * step / REACH_STEPS`, rounded down,
/// as the whole and the remainder of `gap` over the steps, so that no product passes 256 bits.
/// The same value as the product form wherever that fits.
fn reach_step(gap: U256, step: u64) -> U256 {
    let (steps, step) = (U256::from(REACH_STEPS), U256::from(step));
    gap / steps * step + gap % steps * step / steps
}

/// The sizes around the end of what a credit listing's pool pays on `side` out of its own balance,
/// where the door reports more than that fillable: the input that pays it, less a 32nd and less a
/// 256th, and more by a 256th. That input is reckoned at the full fill's average price. Unless the
/// route pays better than the pool's own tokens, that price is the worst of any smaller fill, so
/// the input lies past the true end by the side's fall in price and never short of it: the nearer
/// size under it may route, and the farther one rarely does. Zeros where the pool's own tokens pay
/// all the door reports, or are not known.
fn own_end_sizes(side: &OpenSide) -> [U256; 3] {
    let end = Some(side.own_out)
        .filter(|own_out| *own_out < side.fillable_out)
        .and_then(|own_out| own_out.checked_mul(side.fillable))
        .map_or(U256::ZERO, |paid| paid / side.fillable_out);
    let part = end >> 8usize;
    [end - (end >> 5usize), end - part, end.saturating_add(part)]
}

/// Two sizes flanking the Step-1/Step-2 input boundary (`step1BoundIn`):
/// `bound - bound/256` and `bound + bound/256` (with delta at least 1 for tiny bounds),
/// or zeros when `bound == 0`. Exact `bound` is intentionally omitted because borrow interest or
/// slight price drift can flip it across the sampling window.
pub(super) fn step1_bound_sizes(bound: U256) -> [U256; 2] {
    if bound.is_zero() {
        return [U256::ZERO; 2];
    }
    let delta = (bound >> 8usize).max(U256::from(1u8));
    [bound.saturating_sub(delta), bound.saturating_add(delta)]
}

/// The most sizes one poll adds to a side to narrow its gaps.
const MAX_GAP_SIZES: usize = 16;

/// The sizes that narrow a side's `gaps`, the neighbouring sizes nothing is quoted between,
/// whatever left them, and its end ([`DoorsReader::keep`]). A gap is asked about at its two
/// ends and at two sizes a third apart between them, so the next is a third as wide, or at most
/// three times what the door refuses in it. At 1/128 of its middle it is narrow, and asked about
/// 1/256 to either side of that, which holds both ends. A poll adds [`MAX_GAP_SIZES`] at most,
/// whole gaps, the last first and then from the smallest on.
fn gap_sizes(gaps: &[(U256, U256)]) -> Vec<U256> {
    let mut sizes = Vec::new();
    let last_first = gaps
        .split_last()
        .into_iter()
        .flat_map(|(last, rest)| std::iter::once(last).chain(rest));
    for &(low, high) in last_first {
        let width = high.saturating_sub(low);
        let middle = low + (width >> 1usize);
        let part = middle >> 8usize;
        let third = width.div_ceil(U256::from(3u8));
        let wide = [low, low + third, high.saturating_sub(third), high];
        let narrow = [middle - part, middle + part];
        let about = if width > part << 1usize { &wide[..] } else { &narrow[..] };
        if sizes.len() + about.len() <= MAX_GAP_SIZES {
            sizes.extend_from_slice(about);
        }
    }
    sizes
}

/// The pool's `swapSteps` call at each of `sizes` on one side of `door`, the bid where `bid`.
fn step_calls(door: &OpenDoor, bid: bool, sizes: &[U256]) -> Vec<Call3> {
    let (token_in, token_out) = if bid { (door.base, door.quote) } else { (door.quote, door.base) };
    sizes
        .iter()
        .map(|&amount| {
            let steps = swapStepsCall { tokenIn: token_in, tokenOut: token_out, amountIn: amount };
            call(door.pool, steps.abi_encode())
        })
        .collect()
}

/// The door's `quote` call at each of `sizes` on one side of `door`, the bid where `bid`.
fn quote_calls(door: &OpenDoor, bid: bool, sizes: &[U256]) -> Vec<Call3> {
    let (token_in, token_out) = if bid { (door.base, door.quote) } else { (door.quote, door.base) };
    sizes
        .iter()
        .map(|&amount| {
            let quote = quoteCall { tokenIn: token_in, tokenOut: token_out, amountIn: amount };
            call(door.door, quote.abi_encode())
        })
        .collect()
}

/// The most sizes one side is sampled at below its halvings: see [`sizes`].
const MAX_LOW_SIZES: usize = 32;

/// The sizes one side is sampled at, in increasing size: `fillable` and its halvings, `rungs` in
/// all, then quarterings of the smallest of those down to `floor`, the least the side is quoted
/// at, and `floor` itself, at most [`MAX_LOW_SIZES`] more, so a small swap is quoted however deep
/// the listing. None under `floor` or rounding to zero, and none where the side fills nothing.
pub(super) fn sizes(fillable: U256, rungs: u32, floor: U256) -> Vec<U256> {
    let mut sizes: Vec<_> = (0..rungs)
        .map(|halvings| fillable >> halvings)
        .filter(|size| !size.is_zero() && *size >= floor)
        .collect();
    if !floor.is_zero() && floor <= fillable {
        let mut size = sizes
            .last()
            .copied()
            .unwrap_or(fillable) >>
            2;
        while size > floor && sizes.len() < rungs as usize + MAX_LOW_SIZES - 1 {
            sizes.push(size);
            size >>= 2;
        }
        if sizes.last() != Some(&floor) {
            sizes.push(floor);
        }
    }
    sizes.reverse();
    sizes
}

/// A 24-bit amount as the front stores one (`PropAMMLaneLib.amount24`): an 18-bit mantissa times
/// 10 to a 6-bit exponent.
fn amount24(stored: u64) -> U256 {
    U256::from(stored & 0x3ffff)
        .saturating_mul(U256::from(10u8).saturating_pow(U256::from(stored >> 18)))
}

pub(super) fn call(target: Address, data: Vec<u8>) -> Call3 {
    Call3 { target, allowFailure: true, callData: AlloyBytes::from(data) }
}

fn decode<C: SolCall>(answer: &Call3Result, what: &str) -> Result<C::Return, FeedError> {
    if !answer.success {
        return Err(FeedError::Parsing(format!("Efficient PropAMM {what} reverted")));
    }
    C::abi_decode_returns(&answer.returnData)
        .map_err(|e| FeedError::Parsing(format!("Efficient PropAMM {what}: {e}")))
}

fn to_u64(value: U256, what: &str) -> Result<u64, FeedError> {
    value
        .try_into()
        .map_err(|e| FeedError::Parsing(format!("Efficient PropAMM {what} {value}: {e}")))
}

#[cfg(test)]
mod tests {
    use alloy::{primitives::bytes, transports::TransportErrorKind};
    use rstest::rstest;
    use FillPath::{Custody, Route};
    use Paid::{Read, Refused, Step};
    use StepOp::{BorrowFirst, BorrowOwing, FreeZeroDebtPledge, RepayPartial};

    use super::*;

    /// A node refuses a request's form by the two JSON-RPC codes that say so, and by no other:
    /// a block it does not know, under either code nodes answer that with, says nothing of the
    /// form.
    #[rstest]
    #[case::invalid_params(-32602, true)]
    #[case::method_not_found(-32601, true)]
    #[case::a_header_not_found(-32000, false)]
    #[case::a_resource_not_found(-32001, false)]
    #[case::an_internal_error(-32603, false)]
    fn only_an_error_of_its_form_refuses_a_request(#[case] code: i64, #[case] refuses: bool) {
        let payload = serde_json::from_str(&format!(r#"{{"code":{code},"message":"no"}}"#));

        assert_eq!(refuses_the_form(&TransportError::ErrorResp(payload.unwrap())), refuses);
    }

    /// An `eth_call` ran out of the node's gas where the node says so, in its client's words: a
    /// revert or a block it does not know is no such answer.
    #[rstest]
    #[case::geth("out of gas", true)]
    #[case::reth("out of gas: gas required exceeds: 50000000", true)]
    #[case::one_word("OutOfGas", true)]
    #[case::a_revert("execution reverted", false)]
    #[case::a_header_not_found("header not found", false)]
    fn only_a_node_out_of_gas_is_read_as_one(#[case] message: &str, #[case] ran_out: bool) {
        let payload = serde_json::from_str(&format!(r#"{{"code":-32000,"message":"{message}"}}"#));

        assert_eq!(out_of_gas(&TransportError::ErrorResp(payload.unwrap())), ran_out);
    }

    /// A BNB Chain header's milliseconds: its `milliTimestamp` where that falls in the header's
    /// second, else the low eight bytes of its `mixHash` where they are under a second. A header
    /// naming neither names none, nor does one whose `mixHash` holds no milliseconds there, as
    /// another chain's randomness does: its life would be timed from a moment that is not its own.
    #[rstest]
    #[case::its_milli_timestamp(Some(1_000_450), None, Some(1_000_450))]
    #[case::a_milli_timestamp_of_another_second(Some(1_001_450), None, None)]
    #[case::then_its_mix_hash(Some(1_001_450), Some(450), Some(1_000_450))]
    #[case::its_mix_hash(None, Some(999), Some(1_000_999))]
    #[case::a_mix_hash_of_a_second(None, Some(1_000), None)]
    #[case::a_mix_hash_of_randomness(None, Some(0xabab_abab_abab_abab), None)]
    #[case::neither(None, None, None)]
    fn a_header_names_its_milliseconds_within_its_second(
        #[case] milli_timestamp: Option<u64>,
        #[case] mix_low: Option<u64>,
        #[case] ms: Option<u64>,
    ) {
        let header = Header {
            hash: B256::ZERO,
            parent_hash: None,
            number: U64::from(1u8),
            timestamp: Some(U64::from(1_000u16)),
            milli_timestamp: milli_timestamp.map(U64::from),
            mix_hash: mix_low.map(|low| {
                let mut hash = B256::repeat_byte(0xab);
                hash.0[24..].copy_from_slice(&low.to_be_bytes());
                hash
            }),
        };

        assert_eq!(header.ms(), ms);
    }

    /// Nor does a failure that is no answer of the node's at all, as a timeout.
    #[test]
    fn a_transport_failure_refuses_no_form() {
        assert!(!refuses_the_form(&TransportErrorKind::custom_str("timed out")));
    }

    /// A source's price contract is the CREATE3 child of the front at its id, as the front derives
    /// it: verifies the landed Ethereum front's Stork Fast source 1 contract plus multi-ID vectors
    /// on a synthetic front.
    #[rstest]
    #[case::landed_eth_stork_fast_1(
        address!("0000000000aA12e24c43369A03A4b916D3Cd7CED"),
        1,
        address!("a9cf6aE895ADf960fc890cA6D1F6A61f339D9E5E")
    )]
    #[case::synthetic_id_1(
        address!("1000000000000000000000000000000000000001"),
        1,
        address!("8F8AC3d5949b67dF67773534AfFEa941B160394c")
    )]
    #[case::synthetic_id_2(
        address!("1000000000000000000000000000000000000001"),
        2,
        address!("bA59bfE0D969e841F7e97c727442254842071703")
    )]
    fn a_sources_price_contract_is_the_fronts_create3_child(
        #[case] front: Address,
        #[case] id: u32,
        #[case] at: Address,
    ) {
        assert_eq!(price_contract(front, id), at);
    }

    #[test]
    fn default_guard_hold_bound_covers_two_seconds() {
        let clock = FrontClock {
            mode: 2,
            block0: 100,
            ms0: 1_700_000_000_000,
            number: 100,
            timestamp: 1_700_000_000,
            ms: 1_700_000_000_000,
            exact: true,
            counted: true,
            source_sub_ms: None,
        };
        let until = clock.at_or_before(1_700_000_004_000);
        let held = clock.blocks_held(MAX_HOLD_MS, &until);
        assert_eq!(MAX_HOLD_MS, 2_000);
        assert_eq!(held.last().unwrap().ms, 1_700_000_002_000);
    }

    #[rstest]
    #[case::the_fill_and_its_halvings(
        4096,
        12,
        0,
        &[2, 4, 8, 16, 32, 64, 128, 256, 512, 1024, 2048, 4096]
    )]
    #[case::halvings_that_round_to_zero_are_dropped(5, 4, 0, &[1, 2, 5])]
    #[case::nothing_fillable(0, 4, 0, &[])]
    #[case::none_under_the_floor(4096, 12, 300, &[300, 512, 1024, 2048, 4096])]
    #[case::quarterings_down_to_the_floor(
        1 << 20,
        4,
        1_000,
        &[1_000, 2_048, 8_192, 32_768, 131_072, 262_144, 524_288, 1_048_576]
    )]
    #[case::the_floor_a_quartering(1 << 20, 4, 2_048, &[2_048, 8_192, 32_768, 131_072, 262_144, 524_288, 1_048_576])]
    #[case::a_floor_past_the_fill(4096, 4, 5_000, &[])]
    fn a_side_is_sampled_at_its_fill_and_down_to_its_floor(
        #[case] fillable: u64,
        #[case] rungs: u32,
        #[case] floor: u64,
        #[case] expected: &[u64],
    ) {
        let expected: Vec<_> = expected
            .iter()
            .map(|&size| U256::from(size))
            .collect();

        assert_eq!(sizes(U256::from(fillable), rungs, U256::from(floor)), expected);
    }

    /// At most [`MAX_LOW_SIZES`] sizes below the halvings, the floor the last of them.
    #[test]
    fn a_deep_side_samples_a_bounded_number_of_sizes() {
        let sizes = sizes(U256::MAX, 12, U256::from(1u8));

        assert_eq!(sizes.len(), 12 + MAX_LOW_SIZES);
        assert_eq!(sizes[0], U256::from(1u8));
    }

    /// Base's listings store a 1 USDC least fill as mantissa 1, exponent 6.
    #[test]
    fn a_least_fill_is_its_mantissa_times_ten_to_its_exponent() {
        assert_eq!(amount24(1 | (6 << 18)), U256::from(1_000_000u64));
        assert_eq!(amount24(0x3ffff), U256::from(0x3ffffu64));
    }

    /// A word made at 1,000,000 ms with a 60 s life, under a 30 s cap: out at 1,030,001 unless
    /// the age clock's slack brings its end forward.
    #[rstest]
    #[case::the_capped_word(0, 1_030_001)]
    #[case::with_age_slack(500, 1_029_501)]
    fn a_listing_runs_out_at_its_word_s_end(#[case] age_slack_ms: u64, #[case] expected: u64) {
        let word = (U256::from(1_000_000u64) << 72) | (U256::from(60u8) << 120) | U256::from(1u8);
        let clock = Timing {
            maxTtlMs: U256::from(30_000u64),
            ageSlackMs: U256::from(age_slack_ms),
            ..Timing::default()
        };

        assert_eq!(runs_out_ms(word, &clock), expected);
    }

    /// Base's listings store 0.1 gwei as mantissa 1, exponent 8.
    #[rstest]
    #[case::off(0, None)]
    #[case::a_tenth_of_a_gwei(1 | (8 << 12), Some(100_000_000))]
    #[case::the_largest(0xffff, Some(4_095_000_000_000_000_000))]
    fn a_tip_cap_is_its_mantissa_times_ten_to_its_exponent(
        #[case] stored: u16,
        #[case] expected: Option<u128>,
    ) {
        assert_eq!(tip_cap_wei(stored), expected.map(U256::from));
    }

    /// A step across a gap near 2^256 neither overflows nor changes where the product fits.
    #[rstest]
    #[case::a_small_gap(80, 3, 30)]
    #[case::a_gap_not_a_multiple_of_the_steps(83, 3, 31)]
    fn a_reach_step_is_the_floor_of_its_share_of_the_gap(
        #[case] gap: u64,
        #[case] step: u64,
        #[case] expected: u64,
    ) {
        assert_eq!(reach_step(U256::from(gap), step), U256::from(expected));
    }

    #[test]
    fn a_reach_step_across_a_gap_near_2_to_the_256_does_not_overflow() {
        let gap = U256::MAX - U256::from(1);

        assert_eq!(reach_step(gap, 4), gap / U256::from(2));
        assert_eq!(
            reach_step(gap, REACH_STEPS - 1),
            gap / U256::from(8) * U256::from(7) + U256::from(5)
        );
    }

    #[test]
    fn the_probe_is_a_trillion_whole_tokens() {
        assert_eq!(probe(6), U256::from(10u64).pow(U256::from(18)));
    }

    #[test]
    fn the_implementation_slot_is_eip_1967s() {
        use alloy::primitives::keccak256;

        let hash = keccak256("eip1967.proxy.implementation");
        let slot = U256::from_be_bytes(hash.0) - U256::from(1);

        assert_eq!(IMPLEMENTATION_SLOT, B256::from(slot));
    }

    /// The front's store keeps listing 1's record here on Base, as read from its storage.
    #[test]
    fn a_listings_record_is_in_the_fronts_pools_map() {
        let slot = b256!("c8e1c483f59f8925a663796ac1a1d7a52011d2a3656a2af9a7b6948cf2d8cd5b");

        assert_eq!(record_word_slot(1, 0), U256::from_be_bytes(slot.0));
        assert_eq!(record_word_slot(1, PRICE_WORD), U256::from_be_bytes(slot.0) + U256::from(2));
    }

    fn timing(clock_block: u64, clock_ms: u64) -> Timing {
        Timing {
            ageSlackMs: U256::from(1_000u64),
            clockMode: U256::from(CLOCK_BLOCKS),
            clockBlock: U256::from(clock_block),
            clockMs: U256::from(clock_ms),
            ..Timing::default()
        }
    }

    fn at(number: u64, time: u64, ms: u64, exact: bool) -> At {
        At { number, time, ms, exact, sub: None }
    }

    /// A block at which the front reads BaseTime, its stored sub-second set to the block's own.
    fn at_base_time(number: u64, ms: u64) -> At {
        At { number, time: ms / 1000, ms, exact: true, sub: Some(SubSecond::BaseTime(ms % 1000)) }
    }

    /// Counting 200 ms a block from block 100 at 1,000,000 ms, block 112 is at 1,002,400 ms, in
    /// its own second 1,002: the clock is exact, and an override lands on the last block at or
    /// before a time, or the last before one.
    #[rstest]
    #[case::at_a_block(1_003_000, at(115, 1_003, 1_003_000, true))]
    #[case::between_blocks(1_003_199, at(115, 1_003, 1_003_000, true))]
    #[case::before_the_read(1_000_000, at(112, 1_002, 1_002_400, true))]
    fn an_exact_clock_overrides_the_last_block_at_or_before_a_time(
        #[case] target_ms: u64,
        #[case] expected: At,
    ) {
        let clock = FrontClock::new(&timing(100, 1_000_000), 112, 1_002, None);

        assert_eq!(clock.ms(), 1_002_400);
        assert_eq!(clock.at_or_before(target_ms), expected);
    }

    /// A block whose counted milliseconds disagree with its second, where no millisecond source
    /// answers, reads the start of the second; overrides then step whole seconds, a block each.
    #[test]
    fn a_seal_clock_overrides_whole_seconds() {
        let clock = FrontClock::new(&timing(100, 1_000_000), 112, 1_005, None);

        assert_eq!(clock.ms(), 1_005_000);
        assert_eq!(clock.at_or_before(1_008_999), at(115, 1_008, 1_008_000, false));
    }

    /// Where the count leaves the block's second, the front reads BaseTime, here 600 ms into the
    /// read's second. Base makes a block every 200 ms, each storing its own sub-second in
    /// BaseTime, so an override lands on the last 200 ms at or before a time, BaseTime set there:
    /// never a block younger than the chain's last before it.
    #[rstest]
    #[case::into_a_second_past_the_reading(1_008_700, at_base_time(127, 1_008_600))]
    #[case::into_a_second_before_the_reading(1_008_300, at_base_time(125, 1_008_200))]
    #[case::at_a_block(1_007_000, at_base_time(119, 1_007_000))]
    #[case::the_next_block(1_005_999, at_base_time(113, 1_005_800))]
    #[case::before_the_read(1_005_000, at(112, 1_005, 1_005_600, true))]
    fn a_base_time_clock_overrides_every_200_ms_setting_base_time(
        #[case] target_ms: u64,
        #[case] expected: At,
        #[values(1, 2)] mode: u64,
    ) {
        let timing = Timing { clockMode: U256::from(mode), ..timing(100, 1_000_000) };
        let clock = FrontClock::new(&timing, 112, 1_005, Some(1_005_600));

        assert_eq!(clock.ms(), 1_005_600);
        assert_eq!(clock.at_or_before(target_ms), expected);
    }

    /// A print's life is asked at the last block of each second of a book's life, after the read's
    /// block and before the life's last: counted from 1,002,400 ms to a life ending at
    /// 1,010,000 ms, at 800 ms into seconds 1,002 to 1,008, 1,009's being the life's last; on the
    /// seal clock, at the start of seconds 1,006 to 1,012, the read's own and 1,013's left out; and
    /// where the front reads BaseTime 600 ms into the read's second, at 800 ms into each.
    #[rstest]
    #[case::counted(
        FrontClock::new(&timing(100, 1_000_000), 112, 1_002, None),
        1_010_000,
        (1_002..=1_008).map(|second| at(114 + (second - 1_002) * 5, second, second * 1_000 + 800, true)).collect()
    )]
    #[case::seal(
        FrontClock::new(&timing(100, 1_000_000), 112, 1_005, None),
        1_013_500,
        (1_006..=1_012).map(|second| at(112 + second - 1_005, second, second * 1_000, false)).collect()
    )]
    #[case::from_base_time(
        FrontClock::new(&timing(100, 1_000_000), 112, 1_005, Some(1_005_600)),
        1_008_000,
        (1_005..=1_006).map(|second| at_base_time(113 + (second - 1_005) * 5, second * 1_000 + 800)).collect()
    )]
    fn a_print_is_asked_at_the_last_block_of_each_second_of_the_life(
        #[case] clock: FrontClock,
        #[case] until_ms: u64,
        #[case] expected: Vec<At>,
    ) {
        assert_eq!(clock.seconds_until(until_ms), expected);
    }

    /// The front's clock may read earlier at a later block only in its block-count mode, with the
    /// count off BaseTime by less than a second: block 112 counts `count_ms`, where BaseTime reads
    /// `source_ms` in second 1,005. On its anchor, or a second or more off it, the clock reads the
    /// count at every block, or BaseTime at every block.
    #[rstest]
    #[case::on_its_anchor(2, 1_005_600, Some(1_005_600), false)]
    #[case::a_millisecond_behind(2, 1_005_599, Some(1_005_600), true)]
    #[case::a_block_behind(2, 1_005_400, Some(1_005_600), true)]
    #[case::under_a_second_behind(2, 1_004_601, Some(1_005_600), true)]
    #[case::a_second_behind(2, 1_004_600, Some(1_005_600), false)]
    #[case::three_blocks_ahead(2, 1_006_200, Some(1_005_600), true)]
    #[case::under_a_second_ahead(2, 1_006_599, Some(1_005_600), true)]
    #[case::a_second_ahead(2, 1_006_600, Some(1_005_600), false)]
    #[case::far_off(2, 1_002_400, Some(1_005_600), false)]
    #[case::not_counting(1, 1_005_400, Some(1_005_600), false)]
    #[case::without_base_time(2, 1_005_400, None, false)]
    #[case::base_time_outside_the_second(2, 1_005_400, Some(1_006_000), false)]
    fn the_clock_may_step_back_only_with_its_count_off_base_time_by_under_a_second(
        #[case] mode: u64,
        #[case] count_ms: u64,
        #[case] source_ms: Option<u64>,
        #[case] expected: bool,
    ) {
        let timing = Timing { clockMode: U256::from(mode), ..timing(100, count_ms - 2_400) };
        let clock = FrontClock::new(&timing, 112, 1_005, source_ms);

        assert_eq!(clock.may_step_back(), expected);
    }

    /// The seal clock and a counted one set no state.
    #[test]
    fn only_a_base_time_reading_sets_base_time() {
        let counted = FrontClock::new(&timing(100, 1_000_000), 112, 1_002, Some(1_002_400));
        let seal = FrontClock::new(&timing(100, 1_000_000), 112, 1_005, None);
        let base_time = FrontClock::new(&timing(100, 1_000_000), 112, 1_005, Some(1_005_600));

        assert_eq!(state_override(&counted.at_or_before(1_004_000)), serde_json::Value::Null);
        assert_eq!(state_override(&seal.at_or_before(1_008_000)), serde_json::Value::Null);
        assert_eq!(
            state_override(&base_time.at_or_before(1_008_300)),
            serde_json::json!({
                "0x4200000000000000000000000000000000000030": {
                    "stateDiff": {
                        "0x0000000000000000000000000000000000000000000000000000000000000000":
                            "0x00000000000000000000000000000000000000000000000000000000000000c8"
                    }
                }
            })
        );
    }

    /// The front reads BaseTime only where it answers within the block's second, and not at all
    /// in its seal mode.
    #[rstest]
    #[case::outside_the_second(2, Some(1_006_000), 1_005_000, false)]
    #[case::none(2, None, 1_005_000, false)]
    #[case::in_the_seal_mode(0, Some(1_005_600), 1_005_000, false)]
    #[case::in_the_base_time_mode(1, Some(1_005_600), 1_005_600, true)]
    fn the_clock_reads_its_source_only_within_the_blocks_second(
        #[case] mode: u64,
        #[case] source_ms: Option<u64>,
        #[case] ms: u64,
        #[case] exact: bool,
    ) {
        let timing = Timing { clockMode: U256::from(mode), ..timing(100, 1_000_000) };
        let clock = FrontClock::new(&timing, 112, 1_005, source_ms);

        assert_eq!((clock.ms(), clock.exact), (ms, exact));
    }

    /// An override's opening reads must show the front's clock where the override meant it: a
    /// node that moves the time but not the number leaves a counted clock elsewhere.
    #[test]
    fn an_override_holds_only_where_the_fronts_clock_reads_as_asked() {
        let clock = FrontClock::new(&timing(100, 1_000_000), 112, 1_002, Some(1_002_400));
        let target = clock.at_or_before(1_004_000);
        let answer = |value: u64| Call3Result {
            success: true,
            returnData: U256::from(value).abi_encode().into(),
        };
        let checks =
            |number: u64, time: u64, source: u64| [answer(number), answer(time), answer(source)];

        assert!(runs_at(&checks(120, 1_004, 1_004_000), &target, Some(&clock)));
        assert!(!runs_at(&checks(112, 1_004, 1_004_400), &target, Some(&clock)));
        assert!(!runs_at(&checks(120, 1_002, 1_002_400), &target, Some(&clock)));
    }

    /// The front's clock in mode 3, BNB Chain's millisecond precompile.
    fn precompile_timing() -> Timing {
        Timing { clockMode: U256::from(CLOCK_PRECOMPILE), ..timing(100, 1_000_000) }
    }

    /// A front in mode 3 reads the precompile where it answers within the block's second, and
    /// the block's second where it answers nothing. A later block whose precompile answers its
    /// own milliseconds is read there, the precompile's sub-second set by the override; a block
    /// read at its second sets nothing.
    #[test]
    fn a_precompile_clock_reads_a_later_block_at_its_own_milliseconds() {
        let clock = FrontClock::new(&precompile_timing(), 112, 1_005, Some(1_005_300));
        let silent = FrontClock::new(&precompile_timing(), 112, 1_005, None);

        assert!(clock.reads_precompile());
        assert_eq!((clock.ms(), clock.exact), (1_005_300, true));
        assert!(!silent.reads_precompile());
        assert_eq!(silent.read_at(), at(112, 1_005, 1_005_000, false));
        assert_eq!(silent.at_block(113, 1_005).read_at(), at(113, 1_005, 1_005_000, false));
        let next = clock.at_ms(113, 1_005_750).read_at();
        assert_eq!(
            next,
            At {
                number: 113,
                time: 1_005,
                ms: 1_005_750,
                exact: true,
                sub: Some(SubSecond::Precompile(750)),
            }
        );
        assert_eq!(
            clock.at_ms(114, 1_006_200).read_at(),
            At {
                number: 114,
                time: 1_006,
                ms: 1_006_200,
                exact: true,
                sub: Some(SubSecond::Precompile(200)),
            }
        );
        assert_eq!(state_override(&next), serde_json::Value::Null);
    }

    /// A block override names `prevRandao` only where the block's clock reads the precompile,
    /// the block's sub-second as the whole word.
    #[test]
    fn only_a_precompile_reading_sets_prev_randao() {
        let override_of = |at: &At| {
            serde_json::to_value(BlockOverride {
                number: U64::from(at.number),
                time: U64::from(at.time),
                prev_randao: at.prev_randao(),
            })
            .unwrap()
        };
        let precompile = FrontClock::new(&precompile_timing(), 112, 1_005, Some(1_005_300))
            .at_ms(113, 1_005_750)
            .read_at();

        assert_eq!(
            override_of(&precompile),
            serde_json::json!({
                "number": "0x71",
                "time": "0x3ed",
                "prevRandao": "0x00000000000000000000000000000000000000000000000000000000000002ee",
            })
        );
        assert_eq!(
            override_of(&at_base_time(113, 1_005_800)),
            serde_json::json!({ "number": "0x71", "time": "0x3ed" })
        );
        assert_eq!(
            override_of(&at(113, 1_005, 1_005_000, false)),
            serde_json::json!({ "number": "0x71", "time": "0x3ed" })
        );
    }

    /// Under an override of a block whose clock reads the precompile, the precompile must answer
    /// that block's own milliseconds: a node that ignores `prevRandao` answers the start of the
    /// second, and the override does not hold; nor does one whose precompile is not read.
    #[test]
    fn an_override_holds_only_where_the_precompile_reads_as_asked() {
        let next = FrontClock::new(&precompile_timing(), 112, 1_005, Some(1_005_300))
            .at_ms(113, 1_005_750);
        let target = next.read_at();
        let answer = |value: u64| Call3Result {
            success: true,
            returnData: U256::from(value).abi_encode().into(),
        };

        assert!(runs_at(&[answer(113), answer(1_005), answer(1_005_750)], &target, Some(&next)));
        assert!(!runs_at(&[answer(113), answer(1_005), answer(1_005_000)], &target, Some(&next)));
        assert!(!runs_at(&[answer(113), answer(1_005)], &target, Some(&next)));
    }

    /// The selectors of the door surface, as the door's interface lists them.
    #[test]
    fn the_door_selectors_are_ipropamms() {
        assert_eq!(quoteCall::SELECTOR, [0xb6, 0x46, 0x63, 0x84]);
        assert_eq!(quoteFillableCall::SELECTOR, [0x7a, 0xe8, 0x48, 0x25]);
    }

    // ---------------------------------------------------------------- the front's view

    /// WETH/USDC's pair word, the fields a walk reads (`walk.rs`): the price-unit exponent 12 and
    /// the board exponents 12 (WETH, the base) and 4 (USDC, the quote).
    fn weth_usdc_pair_word() -> U256 {
        (U256::from(12u8) << 96usize) |
            (U256::from(12u8) << 112usize) |
            (U256::from(4u8) << 120usize)
    }

    /// A view of a WETH/USDC listing quoting the contract suite's bid with high half `high`
    /// (`walk.rs`): 2,500 USDC a WETH cut to 26 bits, both offsets 100 ppm, all of the bid left,
    /// the ask off, a step base of 10 ppm.
    fn view_of(high: u64) -> DoorView {
        let word = U256::from(1u8) |
            (U256::from((2_500_000_000_000_000u64 >> 26) << 26) << 8usize) |
            (U256::from(1_790_000_000_000u64) << 72usize) |
            (U256::from(30u8) << 120usize) |
            (U256::from(100u8) << 136usize) |
            (U256::from(100u8) << 152usize);
        DoorView {
            pairWord: weth_usdc_pair_word(),
            pool: Address::repeat_byte(0xb0),
            word,
            depth: [U256::from(high), U256::ZERO, U256::from(13_107_200_000u64), U256::ZERO],
            stepPpm: 10,
            ..DoorView::default()
        }
    }

    /// The front's view is its 25 words, the last the listing's step base. Words a later front adds
    /// after them are passed over. An answer without all 25 is not read, and does not end the feed.
    #[test]
    fn a_view_is_read_by_its_first_25_words() {
        let view = view_of(0x16_e800_0d40);
        let data = view.abi_encode();
        let answer = |data: &[u8]| Call3Result { success: true, returnData: data.to_vec().into() };

        for data in [data.clone(), [data.as_slice(), &[0xff; 64]].concat()] {
            let read = door_view(&answer(&data)).unwrap();
            assert_eq!((read.depth, read.word, read.stepPpm), (view.depth, view.word, 10));
        }
        assert!(matches!(door_view(&answer(&data[..24 * 32])), Err(FeedError::Parsing(_))));
        // One field more ahead of the last puts another word in the step base's place.
        let moved = [&data[..24 * 32], &[0; 31][..], &[7][..], &data[24 * 32..]].concat();
        let holds = |data: &[u8]| {
            let read = door_view(&answer(data)).unwrap();
            view_holds(&DoorView { token1: Address::repeat_byte(1), quoteIndex: 1, ..read })
        };
        assert!(holds(&data));
        assert!(!holds(&moved));
    }

    /// A side is sampled at each level end of its walk, read from the view: the tier and eight
    /// rungs, nine sizes.
    #[test]
    fn a_side_is_sampled_at_the_level_ends_of_the_view_s_quote() {
        let view = view_of(0x16_e800_0d41);
        let quote = Quote::of_view(view.word, view.depth[0]);

        let walk = SideWalk::of(&quote, true, view.pairWord, U256::ZERO, 10).unwrap();

        assert_eq!(walk.level_ends().len(), 9);
    }

    /// The next block's quote is the one its state map writes to the listing's pair slot, the
    /// account and the slot matched by value whatever their spelling; a map writing none there
    /// leaves the head's.
    #[test]
    fn the_next_block_s_quote_is_the_one_its_map_writes_to_the_pair_slot() {
        let desk = Address::repeat_byte(0xde);
        let stored = (U256::from(77u8) << 64usize) |
            (U256::from(91u8) << 80usize) |
            (U256::from(37_252_902u64) << 96usize) |
            (U256::from(26u8) << 122usize) |
            (U256::from(0x16_e800_0d40u64) << 128usize);
        let state = serde_json::json!({
            desk.to_string().to_lowercase(): { "stateDiff": { "0x107": format!("{stored:#x}") } },
        });

        let quote = written_quote(&state, desk, U256::from(0x107u64));

        assert_eq!(quote, Some(Quote::of_desk_word(B256::from(stored))));
        assert_eq!(quote.map(|quote| quote.ask_offset_ppm), Some(77));
        assert_eq!(written_quote(&state, desk, U256::from(0x100u64)), None);
        assert_eq!(written_quote(&state, Address::repeat_byte(0xdf), U256::from(0x107u64)), None);
    }

    /// Only a listing reading no print and of no credit mode is quoted along its walk: a print's
    /// fence may clamp a level the walk does not, and a route may take over at any size.
    #[rstest]
    #[case::reading_no_print_and_of_no_credit_mode(false, false, true)]
    #[case::reading_a_print(true, false, false)]
    #[case::of_a_credit_mode(false, true, false)]
    fn only_a_listing_with_no_print_and_no_route_is_walked(
        #[case] prints: bool,
        #[case] credit: bool,
        #[case] walked: bool,
    ) {
        let view = view_of(0x16_e800_0d40);
        let quote = Quote::of_view(view.word, view.depth[0]);
        let side = OpenSide {
            walk: SideWalk::of(&quote, true, view.pairWord, U256::ZERO, 10),
            ..OpenSide::default()
        };
        assert!(side.walk.is_some());
        let door = OpenDoor {
            listing: 1,
            door: Address::ZERO,
            base: Address::ZERO,
            quote: Address::ZERO,
            runs_out_ms: 0,
            bid: side,
            ask: side,
            prints,
            guarded_lane: None,
            indices: (0, 1),
            min_fill: U256::ZERO,
            tip_cap_wei: None,
            carries: false,
            credit,
            stock: false,
            step_mode: SwapStepsMode::Legacy,
            lenders: None,
            router: None,
            pool: Address::ZERO,
        };

        assert_eq!(door.exact_walk(true).is_some(), walked);
        assert_eq!(door.exact_walk(false).is_some(), walked);
    }

    /// A custody sample above a routed one is no sample, and the least routed size is where the
    /// route starts.
    #[test]
    fn a_custody_sample_above_a_routed_one_is_no_sample() {
        let output = U256::from(9u8);
        let size = U256::from::<u8>;
        let classified = vec![
            (size(1), Some((output, FillPath::Custody))),
            (size(2), Some((output, FillPath::Route))),
            (size(3), Some((output, FillPath::Custody))),
        ];

        let (samples, route_from) = stepped(classified);

        assert_eq!(samples, [(size(1), Some(output)), (size(2), Some(output)), (size(3), None)]);
        assert_eq!(route_from, Some(size(2)));
    }

    /// A swap that the pool pays from its own tokens after a lender's read is charged that
    /// lender's figure where the next larger size that takes a step names it for certain, and else
    /// the least of those in reach: Morpho Blue's here, beside Aave V3.
    #[rstest]
    #[case::a_payback(&[(1_000, Read), (2_000, Step(RepayPartial))], 370_000)]
    #[case::a_pledge_freed(&[(1_000, Read), (2_000, Step(FreeZeroDebtPledge))], 370_000)]
    #[case::a_first_loan(&[(1_000, Read), (1_007, Step(BorrowFirst))], 370_000)]
    #[case::more_on_a_loan(&[(1_000, Read), (1_007, Step(BorrowOwing))], 370_000)]
    #[case::behind_the_same_read(&[(500, Read), (1_000, Read), (1_007, Step(BorrowFirst))], 370_000)]
    #[case::a_loan_further_off(&[(1_000, Read), (1_009, Step(BorrowFirst))], 270_000)]
    #[case::the_nearest_counts(
        &[(1_000, Read), (1_500, Step(BorrowFirst)), (2_000, Step(RepayPartial))],
        270_000
    )]
    #[case::the_nearest_that_answered(
        &[(1_000, Read), (1_500, Refused), (2_000, Step(RepayPartial))],
        370_000
    )]
    #[case::no_larger_size(&[(1_000, Read)], 270_000)]
    fn own_tokens_are_charged_the_read_of_the_lender_above(
        #[case] sizes: &[(u64, Paid)],
        #[case] charge: u64,
        #[values((false, Some(0)), (true, Some(0)), (false, Some(1)), (false, None))] beside: (
            bool,
            Option<u64>,
        ),
    ) {
        let (two_lend, hooks) = beside;
        let plan = PoolQuotePlan {
            lenders: StepsLenderScan {
                reachable_kinds: vec![VenueKind::MorphoBlue, VenueKind::AaveV3],
                two_lend,
                ..Default::default()
            },
            gas_limit_addition: 0,
            held: [U256::ZERO; 2],
            hooks,
            direct_gas: 0,
        };
        let samples = sizes
            .iter()
            .map(|&(size, paid)| {
                let class = match paid {
                    Read => Some(StepGasClass::OwnCoinsAfterLenderRead),
                    Step(op) => Some(StepGasClass::OneStep(StepDesc {
                        op,
                        kind: VenueKind::AaveV3,
                        venue_id: 1,
                    })),
                    Refused => None,
                };
                let sample = class.map(|class| ClassifiedSample {
                    output: U256::from(size),
                    path: FillPath::Route,
                    step_class: Some(class),
                    unstable_step: false,
                });
                (U256::from(size), sample)
            })
            .collect();
        let mode = SwapStepsMode::Enabled { bid: None, ask: None };

        let (_, _, rungs) = finalize_side_samples(samples, &plan, mode, Chain::Base);

        let loan = matches!(sizes.last(), Some((_, Step(BorrowFirst | BorrowOwing))));
        let certain = !loan || (!two_lend && hooks == Some(0));
        let own = if certain { charge } else { 270_000 };
        assert_eq!(
            rungs.unwrap()[&U256::from(sizes[0].0)],
            RungGas::Stable {
                gas: own + hooks_gas(hooks.unwrap_or_default(), true),
                class: StepGasClass::OwnCoinsAfterLenderRead
            }
        );
    }

    /// How a size of
    /// [`own_tokens_are_charged_the_read_of_the_lender_above`] is paid.
    #[derive(Clone, Copy, Debug)]
    enum Paid {
        /// From the pool's own tokens, after a lender's read.
        Read,
        /// By this step at the pool's Aave V3 lender.
        Step(StepOp),
        Refused,
    }

    /// A swap from the pool's own tokens that reads a lender at one of two moments alone is quoted,
    /// and charged as if it read none.
    #[test]
    fn a_read_at_one_moment_alone_is_not_charged() {
        let sample = |class| ClassifiedSample {
            output: U256::from(5u8),
            path: FillPath::Route,
            step_class: Some(class),
            unstable_step: false,
        };
        let without = sample(StepGasClass::OwnCoinsNoLenderRead);
        let after = sample(StepGasClass::OwnCoinsAfterLenderRead);
        for (here, there) in [(without, after), (after, without), (without, without)] {
            for holes in [false, true] {
                assert_eq!(over_both(here, there, Chain::Bsc, holes), without);
            }
        }
        assert_eq!(over_both(after, after, Chain::Bsc, true), after);
    }

    /// Beside a dearer lender's step Lista's payback in part and in full share one charge. A size
    /// paid back in full at one moment and in part at the other isn't quoted, as Lista refuses the
    /// sizes just under a whole payback. At a lender without a least loan it is.
    #[rstest]
    #[case::at_lista(VenueKind::ListaMoolah, false)]
    #[case::at_morpho_blue(VenueKind::MorphoBlue, true)]
    fn a_payback_in_full_at_one_moment_and_in_part_at_the_other(
        #[case] kind: VenueKind,
        #[case] quoted: bool,
    ) {
        let step = |op, kind, venue_id| StepDesc { op, kind, venue_id };
        let sample = |op| {
            let venus = step(StepOp::RepayFullAndFree, VenueKind::VenusCore, 1);
            ClassifiedSample {
                output: U256::from(5u8),
                path: FillPath::StepGas(1_365_000),
                step_class: Some(StepGasClass::TwoStep(venus, step(op, kind, 0))),
                unstable_step: false,
            }
        };
        let (whole, part) = (sample(StepOp::RepayFullAndFree), sample(StepOp::RepayPartial));
        for (here, there) in [(whole, part), (part, whole)] {
            let both = over_both(here, there, Chain::Bsc, true);
            assert_eq!(!both.unstable_step, quoted, "{both:?}");
        }
        assert!(!over_both(whole, whole, Chain::Bsc, true).unstable_step);
    }

    /// A narrow gap is asked about its middle alone, a wide one at its ends and its thirds, and a
    /// poll takes whole gaps up to its most, a side's end before the others.
    #[test]
    fn a_gap_is_asked_at_its_thirds_until_it_is_narrow() {
        let gap = |low: u64, high: u64| (U256::from(low), U256::from(high));
        let sizes = |sizes: &[u64]| -> Vec<U256> {
            sizes
                .iter()
                .copied()
                .map(U256::from)
                .collect()
        };

        assert_eq!(gap_sizes(&[]), sizes(&[]));
        assert_eq!(gap_sizes(&[gap(255_000, 257_000)]), sizes(&[255_000, 257_000]));
        assert_eq!(
            gap_sizes(&[gap(255_000, 257_000), gap(257_000, 557_000)]),
            sizes(&[257_000, 357_000, 457_000, 557_000, 255_000, 257_000])
        );
        let mut four = vec![gap(1_000, 2_000); 4];
        four.push(gap(5_000, 8_000));
        assert_eq!(gap_sizes(&four)[..4], sizes(&[5_000, 6_000, 7_000, 8_000]));
        assert_eq!(gap_sizes(&[gap(1_000, 2_000); 12]).len(), MAX_GAP_SIZES);
        let mixed = [gap(255_000, 257_000), gap(1, 9), gap(1, 9), gap(1, 9)];
        assert_eq!(gap_sizes(&mixed).len(), MAX_GAP_SIZES - 2);
        // A narrow gap still finds room behind a wide one that did not.
        let mixed = [gap(255_000, 257_000), gap(1, 9), gap(1, 9), gap(1, 9), gap(255_000, 257_000)];
        assert_eq!(gap_sizes(&mixed).len(), MAX_GAP_SIZES);

        // The sizes asked hold both ends to the unit, and a wide gap is asked inside.
        for (low, high) in [
            (50, 51),
            (50, 52),
            (50, 53),
            (200, 201),
            (99_609, 100_391),
            (99_610, 100_391),
            (99_610, 100_390),
        ] {
            let asked = gap_sizes(&[gap(low, high)]);
            let (low, high) = gap(low, high);
            assert!(asked.iter().any(|size| *size <= low), "{low} to {high}: {asked:?}");
            assert!(asked.iter().any(|size| *size >= high), "{low} to {high}: {asked:?}");
            let inside = asked
                .iter()
                .any(|size| *size > low && *size < high);
            let wide = asked.len() == 4 && high - low > U256::from(1u8);
            assert_eq!(inside, wide, "{low} to {high}: {asked:?}");
        }
    }

    /// Tiny residual custody dust (`0 < fillable < 64`) must not collapse credit-route probes to
    /// zero: every probe stays strictly above `fillable`.
    #[test]
    fn reach_probes_with_tiny_custody_dust_stay_above_fillable() {
        for dust in [1u64, 63u64] {
            let side =
                OpenSide { fillable: U256::from(dust), probe: probe(6), ..OpenSide::default() };
            let probes = reach_probes(&side);
            assert!(!probes.is_empty(), "dust {dust} must produce route probes");
            assert!(
                probes
                    .iter()
                    .all(|size| *size > side.fillable),
                "every probe must exceed fillable {dust}: {probes:?}"
            );
        }
    }

    /// A side whose maker's depth takes a larger input than the token's scale goes to is asked that
    /// input and every fourth part of it down to that scale. Any other is asked no size more.
    #[test]
    fn reach_probes_go_up_to_the_end_of_the_makers_depth() {
        let view = view_of(0x16_e800_0d40);
        let quote = Quote::of_view(view.word, view.depth[0]);
        let side = |larger: u8| OpenSide {
            probe: probe(18),
            walk: SideWalk::of(
                &quote,
                true,
                view.pairWord + (U256::from(larger) << 120usize),
                U256::ZERO,
                10,
            ),
            ..OpenSide::default()
        };
        let end = |side: &OpenSide| {
            *side
                .walk
                .unwrap()
                .level_ends()
                .last()
                .unwrap()
        };
        let plain = reach_probes(&OpenSide { probe: probe(18), ..OpenSide::default() });
        let scale = *plain.last().unwrap();

        let small = side(0);
        assert!(end(&small) < scale);
        assert_eq!(reach_probes(&small), plain);

        let deep = side(6);
        let depth = end(&deep);
        assert!(depth > scale);
        let probes = reach_probes(&deep);
        let more = &probes[plain.len()..];
        assert_eq!(probes[..plain.len()], plain);
        assert_eq!(more.last(), Some(&depth));
        assert!(more[0] >> 2usize <= scale && more[0] > scale);
        assert!(more
            .windows(2)
            .all(|pair| pair[0] == pair[1] >> 2usize));

        // Never past the input that the door is asked its most for.
        let endless = side(20);
        assert!(end(&endless) > endless.probe);
        assert_eq!(reach_probes(&endless).last(), Some(&endless.probe));
    }

    /// Custody dust on an 18-decimal credit listing (`fillable = 63 wei` or small residual
    /// balances) must still probe across the full token scale up to `~953k` whole tokens while
    /// preserving fine probes just above `fillable`, strictly increasing and deduplicated.
    #[test]
    fn reach_probes_with_custody_dust_cover_token_scale_and_fine_steps() {
        let token_probe = probe(18);
        let one_token = U256::from(10u64).pow(U256::from(18u64));
        let top_scale = token_probe >> 20usize;

        for dust in [1u64, 63u64, 100_000_000_000_000u64] {
            let side =
                OpenSide { fillable: U256::from(dust), probe: token_probe, ..OpenSide::default() };
            let probes = reach_probes(&side);
            let step_unit = (side.fillable >> 6usize).max(U256::from(1u8));
            assert!(
                probes
                    .iter()
                    .all(|size| *size > side.fillable),
                "every probe must exceed fillable {dust}: {probes:?}"
            );
            assert!(
                probes
                    .windows(2)
                    .all(|window| window[0] < window[1]),
                "probes must be strictly increasing and deduplicated for dust {dust}: {probes:?}"
            );
            assert_eq!(
                probes.first().copied(),
                Some(side.fillable + step_unit),
                "fine probe just above fillable {dust} must be preserved: {probes:?}"
            );
            assert!(
                probes
                    .iter()
                    .any(|size| *size > one_token),
                "dust {dust} must include token-scale probes well above 1e18: {probes:?}"
            );
            assert_eq!(
                probes.last().copied(),
                Some(top_scale),
                "dust {dust} must reach full token-scale top (~953k tokens): {probes:?}"
            );
        }
    }

    /// A listing reading a print is served where its source, and its backup where it has one, are
    /// among those the caller names, and on any source where the caller names none. Id 0 is the
    /// unset sentinel: a listing with no primary source is never served.
    #[rstest]
    #[case::one_named(&[1], 1, 0, true)]
    #[case::one_not_named(&[1], 2, 0, false)]
    #[case::a_backup_not_named(&[1], 1, 2, false)]
    #[case::both_named(&[1, 2], 1, 2, true)]
    #[case::any_where_none_is_named(&[], 3, 4, true)]
    #[case::no_primary(&[], 0, 4, false)]
    #[case::no_primary_where_0_is_named(&[0, 1], 0, 0, false)]
    fn a_listing_is_served_on_the_sources_named_or_on_any(
        #[case] named: &[u32],
        #[case] primary: u64,
        #[case] backup: u64,
        #[case] served: bool,
    ) {
        let reader = reader(named);

        assert_eq!(reader.approves(U256::from(primary | (backup << 32))), served);
    }

    /// A reader of Base that names the price sources `named`.
    fn reader(named: &[u32]) -> DoorsReader {
        DoorsReader::new(
            Url::parse("http://127.0.0.1:8545").unwrap(),
            Chain::Base,
            Address::repeat_byte(0xf0),
            Address::repeat_byte(0xfa),
            Vec::new(),
            8,
            U256::ZERO,
            named.iter().copied().collect(),
            ApprovedDesks::new(
                BTreeSet::new(),
                None,
                Chain::Base.id(),
                Duration::from_secs(60),
                Duration::from_secs(5),
                "test",
            )
            .unwrap(),
            None,
        )
        .unwrap()
    }

    /// `pools` pools of one listing each, as [`DoorsReader::by_pool`] takes them.
    fn one_listing_each(pools: usize) -> Vec<(Listing, (U256, U256))> {
        let listing = |id: u32| Listing {
            id,
            view: B256::ZERO,
            settings: B256::ZERO,
            token0: Address::ZERO,
            token1: Address::ZERO,
            door: Address::ZERO,
            runs_out_ms: 0,
            tip_cap_wei: None,
            desk: 0,
            desk_contract: Address::ZERO,
            word_index: 0,
            indices: (0, 1),
            credit: false,
            pool: Address::left_padding_from(&id.to_be_bytes()),
            quote: Quote { mantissa: 0, bid_offset_ppm: 0, ask_offset_ppm: 0, high: 0 },
            pair_word: U256::ZERO,
            step_ppm: 0,
        };
        (1..)
            .take(pools)
            .map(|id| (listing(id), (U256::ZERO, U256::ZERO)))
            .collect()
    }

    /// However many pools a poll knows, it reads the doors of [`POOLS_AT_ONCE`] at a time. Each
    /// pool's time starts when it is asked, so none runs out of it waiting for its turn.
    #[tokio::test(start_paused = true)]
    async fn the_doors_of_so_many_pools_are_read_at_a_time() {
        let reader = reader(&[]);
        let served = one_listing_each(2 * POOLS_AT_ONCE + 1);
        let until = Instant::now() + reader.pool_timeout * 10;
        let (running, most) = (AtomicUsize::new(0), AtomicUsize::new(0));

        let (_, not_kept) = reader
            .by_pool(&served, served.len(), until, |_| async {
                most.fetch_max(running.fetch_add(1, Ordering::Relaxed) + 1, Ordering::Relaxed);
                tokio::time::sleep(reader.pool_timeout * 3 / 4).await;
                running.fetch_sub(1, Ordering::Relaxed);
                Ok((Vec::new(), None))
            })
            .await
            .unwrap();

        assert_eq!(not_kept, None);
        assert_eq!(most.into_inner(), POOLS_AT_ONCE);
    }

    /// The pools a read had no time left for are not asked, and the next read begins with others,
    /// so pools that hang keep none out for good.
    #[tokio::test(start_paused = true)]
    async fn the_pools_a_read_had_no_time_for_come_first_on_a_later_one() {
        let reader = reader(&[]);
        let served = one_listing_each(3 * POOLS_AT_ONCE);
        let asked = &Mutex::new(BTreeSet::new());
        for after in [2 * POOLS_AT_ONCE, 3 * POOLS_AT_ONCE] {
            let until = Instant::now() + reader.pool_timeout * 3 / 2;

            let read = reader
                .by_pool(&served, served.len(), until, |served| async move {
                    asked
                        .lock()
                        .unwrap()
                        .insert(served[0].0.id);
                    pending().await
                })
                .await;

            assert!(read.is_err());
            assert_eq!(asked.lock().unwrap().len(), after);
        }
    }

    /// The lenders two pools of version 5 answered with on forks, byte for byte: one of Morpho Blue
    /// (kind 0) that lends token 1 against token 0, and two of Venus (kind 2), each lending one of
    /// the tokens against the other. A route of their pair is quoted, either way round, at the
    /// least figure of the lenders it may draw on: not where one of them is Moolah's, where two
    /// lend to one pair, nor where the pool's lenders are not known.
    #[test]
    fn a_route_is_quoted_on_known_lenders_at_the_least_of_their_figures() {
        let views = |count: u8, lenders: Vec<AlloyBytes>| {
            let answer = |success, data| Call3Result { success, returnData: data };
            // What the pool holds of the two tokens comes ahead of its lenders.
            let ahead = POOL_VIEWS + 2;
            let mut views = vec![answer(true, AlloyBytes::new()); ahead];
            views.extend(
                lenders
                    .into_iter()
                    .map(|lender| answer(true, lender)),
            );
            views.resize(ahead + usize::from(count), answer(false, bytes!("edc8d033")));
            (Some(count), views)
        };
        let morpho = bytes!(
            "000000000000000000000000b33022b7b318dcd02e959d92f84a796bd2aad185"
            "0000000000000000000000000000000000000000000000000000000000000000"
            "0000000000000000000000000000000000000000000000000000000000000000"
            "0000000000000000000000000000000000000000000000000000000000000001"
            "0000000000000000000000000000000000000000000000000000000000000000"
            "0000000000000000000000000000000000000000000000000000000000000005"
            "0000000000000000000000000000000000000000000000000000000000041000"
            "0000000000000000000000000000000000000000000000000000000000000000"
            "000000000000000000000000000000000000000000000004eee0f1dc808c0000"
            "0000000000000000000000000000000000000000000000000000000000000000"
        );
        let venus_on_usdc = bytes!(
            "00000000000000000000000016068d948cd3b3ad0c7cb8551baaa654f6648cc2"
            "0000000000000000000000000000000000000000000000000000000000000000"
            "0000000000000000000000000000000000000000000000000000000000000000"
            "0000000000000000000000000000000000000000000000000000000000000001"
            "0000000000000000000000000000000000000000000000000000000000000002"
            "0000000000000000000000000000000000000000000000000000000000000005"
            "00000000000000000000000000000000000000000000000000000000000415fe"
            "0000000000000000000000000000000000000000000000000000000000000000"
            "000000000000000000000000000000000000000000000a968163f0a57b400000"
            "0000000000000000000000000000000000000000000000000000000000000000"
        );
        let venus_on_usdt = bytes!(
            "0000000000000000000000008153674858838f94d94df4766c7d37dbebfebffe"
            "0000000000000000000000000000000000000000000000000000000000000001"
            "0000000000000000000000000000000000000000000000000000000000000001"
            "0000000000000000000000000000000000000000000000000000000000000000"
            "0000000000000000000000000000000000000000000000000000000000000002"
            "0000000000000000000000000000000000000000000000000000000000000005"
            "00000000000000000000000000000000000000000000000000000000000415fe"
            "0000000000000000000000000000000000000000000000000000000000000000"
            "000000000000000000000000000000000000000000000a968163f0a57b400000"
            "0000000000000000000000000000000000000000000000000000000000000000"
        );

        // A lender's kind is word 4 of its answer, and its flags are word 5.
        let changed = |lender: &AlloyBytes, word: usize, value: u8| {
            let mut lender = lender.to_vec();
            lender[word * 32 + 31] = value;
            AlloyBytes::from(lender)
        };
        let moolah = changed(&morpho, 4, LENDER_MOOLAH);
        let unknown = changed(&morpho, 4, 40);
        let fenced = |lender: &AlloyBytes| changed(lender, 5, LENDER_LIVE | LENDER_FENCED);
        let one = |lender: &AlloyBytes| views(1, vec![lender.clone()]);
        let two = |a: &AlloyBytes, b: &AlloyBytes| views(2, vec![a.clone(), b.clone()]);

        let mut last = vec![changed(&morpho, 3, 2); 63];
        last.push(venus_on_usdt.clone());

        let (default, venus) = (Some(420_000), Some(1_250_000));
        for (case, views, pair, gas) in [
            ("Morpho Blue's pair", one(&morpho), (0, 1), default),
            ("that pair the other way round", one(&morpho), (1, 0), default),
            ("another pair", one(&morpho), (0, 2), None),
            ("a kind not known", one(&unknown), (0, 1), venus),
            ("Venus, either token", two(&venus_on_usdc, &venus_on_usdt), (0, 1), venus),
            ("Morpho Blue one way, Venus the other", two(&morpho, &venus_on_usdt), (0, 1), default),
            ("the same, Venus fenced off", two(&morpho, &fenced(&venus_on_usdt)), (0, 1), default),
            ("the same, Morpho Blue so", two(&fenced(&morpho), &venus_on_usdt), (0, 1), venus),
            ("both lending to one pair", two(&morpho, &venus_on_usdc), (0, 1), None),
            ("one of Moolah's too", two(&morpho, &moolah), (0, 1), None),
            ("one of Moolah's too, fenced off", two(&morpho, &fenced(&moolah)), (0, 1), default),
            ("one of Moolah's alone, fenced off", one(&fenced(&moolah)), (0, 1), None),
            ("no lender", views(0, Vec::new()), (0, 1), None),
            ("one that did not answer", views(2, vec![morpho.clone()]), (0, 1), None),
            ("one a word short", one(&morpho.slice(..9 * 32)), (0, 1), None),
            ("the last of the most a pool has", views(64, last), (0, 1), venus),
            ("a count that did not answer", (None, one(&morpho).1), (0, 1), None),
        ] {
            let (count, views) = views;
            assert_eq!(routable(&views, count, pair, Chain::Ethereum), gas, "{case}");
        }
    }

    /// `step1_bound_sizes` brackets `step1BoundIn` at `bound - bound/256` and `bound + bound/256`
    /// without injecting exact `bound`, using delta 1 for tiny non-zero bounds and zeros for `0`.
    #[test]
    fn step1_bound_sizes_straddle_the_step_edge() {
        assert_eq!(step1_bound_sizes(U256::ZERO), [U256::ZERO; 2]);
        let bound = U256::from(500_000_000_000_000_000u64);
        let delta = bound >> 8usize;
        assert_eq!(step1_bound_sizes(bound), [bound - delta, bound + delta]);
        // Tiny bound under 256 still brackets both sides using delta = 1.
        assert_eq!(step1_bound_sizes(U256::from(100u8)), [U256::from(99u8), U256::from(101u8)]);
    }

    /// Two lenders that lend on one pair are both taken, each by its own id and kind, whether or
    /// not one swap may use both.
    #[test]
    fn routable_with_steps_takes_every_open_lender_by_its_id() {
        use crate::pamm::protocols::efficient_prop::test_support::FakeLender;
        let views_of_lenders = |lenders: &[FakeLender]| {
            let answer = |success, data: Vec<u8>| Call3Result {
                success,
                returnData: AlloyBytes::from(data),
            };
            let ahead = POOL_VIEWS + 2;
            let mut views = vec![answer(true, Vec::new()); ahead];
            for lender in lenders {
                views.push(answer(true, lender.words().abi_encode()));
            }
            views
        };
        let lenders = [
            FakeLender { flags: LENDER_LIVE | LENDER_LENDS, ..FakeLender::of(0) },
            FakeLender { flags: LENDER_LIVE | LENDER_LENDS, ..FakeLender::of(1) },
        ];
        let views = views_of_lenders(&lenders);
        let scan_of = |views: &[Call3Result]| {
            let count = u8::try_from(views.len() - POOL_VIEWS - 2).unwrap();
            routable_with_steps(views, Some(count), (0, 1), Chain::Ethereum)
        };
        let scan = scan_of(&views);
        let step = StepDesc {
            op: crate::pamm::protocols::efficient_prop::steps::StepOp::BorrowFirst,
            venue_id: 0,
            kind: VenueKind::MorphoBlue,
        };
        assert!(scan.accepts(step));
        assert!(scan.accepts(StepDesc { venue_id: 1, kind: VenueKind::AaveV3, ..step }));
        assert!(!scan.accepts(StepDesc { venue_id: 1, ..step }));
        assert!(!scan.accepts(StepDesc { venue_id: 2, ..step }));
        assert!(scan.holes());
        assert_eq!(scan.limit(true, 2), 2_900_000 + 600_000 + 600_000);
        assert_eq!(scan.route_gas, Some(420_000));
        assert!(!scan.incomplete);
        assert_eq!(scan.reachable_kinds, vec![VenueKind::MorphoBlue, VenueKind::AaveV3]);

        for (kind_code, least) in [(1u8, 675_000), (4, 420_000), (5, 1_250_000), (16, 735_000)] {
            let unmeasured =
                [FakeLender { flags: LENDER_LIVE | LENDER_LENDS, ..FakeLender::of(kind_code) }];
            let scan = scan_of(&views_of_lenders(&unmeasured));
            assert_eq!(scan.route_gas, Some(least));
            assert!(!scan.incomplete);
            assert_eq!(scan.reachable_kinds, vec![VenueKind::from_u8(kind_code).unwrap()]);
        }
        // One that may give no loan under a least size: Lista's Moolah and any kind not known.
        for (kind, least_loan) in
            [(1, false), (2, false), (4, false), (16, false), (3, true), (40, true)]
        {
            let alone = FakeLender { kind, ..lenders[0] };
            assert_eq!(scan_of(&views_of_lenders(&[alone])).holes(), least_loan, "{kind}");
        }

        for excluded in [LENDER_LIVE | LENDER_FENCED, LENDER_LIVE | LENDER_IN_BAD_DEBT, 0] {
            for kind in [0, 2, 3] {
                let shut = FakeLender { flags: excluded | LENDER_LENDS, ..FakeLender::of(kind) };
                let sole = scan_of(&views_of_lenders(std::slice::from_ref(&shut)));
                assert_eq!(sole.route_gas, None);
                assert!(!sole.incomplete);
                assert!(sole.reachable_kinds.is_empty());
                // Read all the same for the pair's debt cap, but where it was retired.
                let read = match (excluded, kind) {
                    (0, _) => 0,
                    (_, 0) => 165_000,
                    (_, 2) => 1_370_000,
                    (_, _) => 850_000,
                };
                assert_eq!(sole.limit(true, 2), 550_000 + read);

                let mixed =
                    [shut, FakeLender { flags: LENDER_LIVE | LENDER_LENDS, ..FakeLender::of(0) }];
                let scan = scan_of(&views_of_lenders(&mixed));
                assert_eq!(scan.route_gas, Some(420_000));
                assert!(!scan.incomplete);
                assert!(scan.accepts(StepDesc { venue_id: 1, ..step }));
                assert!(!scan.holes());
                assert_eq!(scan.venues, vec![None, Some(VenueKind::MorphoBlue)]);
                assert_eq!(scan.reachable_kinds, vec![VenueKind::MorphoBlue]);
                let second = if read == 0 { 0 } else { 600_000 };
                assert_eq!(scan.limit(true, 2), 2_500_000 + read + second);
            }
        }
        // Whichever of a pair's lenders is the cheapest to read is the one a step counts.
        for (open, shut, more) in [(2, 1, 1_370_000), (2, 2, 1_370_000), (1, 0, 600_000)] {
            let lenders = [(open, 0), (shut, LENDER_FENCED), (shut, LENDER_IN_BAD_DEBT)].map(
                |(kind, more)| FakeLender {
                    flags: LENDER_LIVE | LENDER_LENDS | more,
                    ..FakeLender::of(kind)
                },
            );
            for shut in &lenders[1..] {
                let scan = scan_of(&views_of_lenders(&[lenders[0], *shut]));
                assert_eq!(scan.beside, more + 600_000, "{open} beside {shut:?}");
            }
        }
        let mixed = [
            FakeLender { flags: LENDER_LIVE | LENDER_LENDS, ..FakeLender::of(3) },
            FakeLender {
                flags: LENDER_LIVE | LENDER_LENDS,
                pair: 1,
                tokens: (1, 0),
                ..FakeLender::of(0)
            },
        ];
        let mut views = views_of_lenders(&mixed);
        for success in [true, false] {
            views[POOL_VIEWS + 2].success = success;
            let scan = scan_of(&views);
            let lista = success.then_some(VenueKind::ListaMoolah);
            assert_eq!(scan.venues, vec![lista, Some(VenueKind::MorphoBlue)]);
            assert_eq!(scan.incomplete, !success);
            let limit = if success { 4_500_000 } else { 5_650_000 + 1_370_000 };
            assert_eq!(scan.limit(true, 2), limit);
        }
    }

    /// The limit holds what a swap needs at the listing's door, with what the router's and the
    /// executor's calls above it hold back, whatever lenders stand on the pair's two sides, fenced
    /// off ones among them. The needs are reckoned: the dearest fills measured, a loan whose size
    /// the pool looks for twice, room for what reading a lender's account can take, and a debt cap
    /// where a pair has several lenders.
    #[rstest]
    #[case::none(2, &[], &[], 402_590, 550_000)]
    #[case::morpho_blue(1, &[], &[(0, true)], 1_384_128, 1_650_000)]
    #[case::morpho_blue_each_way(1, &[(0, true)], &[(0, true)], 1_384_128, 1_650_000)]
    #[case::aave_v3(1, &[], &[(1, true)], 1_817_755, 2_500_000)]
    #[case::aave_v3_each_way(1, &[(1, true)], &[(1, true)], 2_070_403, 2_500_000)]
    #[case::morpho_blue_and_aave_v3(1, &[(0, true)], &[(1, true)], 2_256_872, 2_500_000)]
    #[case::lista_each_way(1, &[(3, true)], &[(3, true)], 1_698_724, 2_500_000)]
    #[case::aave_v3_and_v4(1, &[(1, true)], &[(16, true)], 2_108_593, 2_500_000)]
    #[case::venus_each_way(1, &[(2, true)], &[(2, true)], 3_429_374, 4_200_000)]
    #[case::morpho_blue_and_venus(1, &[(0, true)], &[(2, true)], 3_822_602, 4_200_000)]
    #[case::two_steps_at_morpho_blue(2, &[(0, true)], &[(0, true)], 2_188_349, 2_500_000)]
    #[case::two_steps_at_aave_v3(2, &[(1, true)], &[(1, true)], 2_486_802, 2_900_000)]
    #[case::two_steps_at_morpho_blue_and_aave_v3(2, &[(0, true)], &[(1, true)], 2_583_894, 2_900_000)]
    #[case::two_steps_at_lista(2, &[(3, true)], &[(3, true)], 3_155_364, 4_500_000)]
    #[case::two_steps_at_morpho_blue_and_lista(2, &[(0, true)], &[(3, true)], 4_086_016, 4_500_000)]
    #[case::two_steps_at_morpho_blue_and_aave_v4(2, &[(0, true)], &[(16, true)], 4_232_838, 4_500_000)]
    #[case::two_steps_at_venus(2, &[(2, true)], &[(2, true)], 4_947_852, 5_650_000)]
    #[case::two_steps_at_aave_v3_and_venus(2, &[(1, true)], &[(2, true)], 5_186_618, 5_650_000)]
    #[case::two_at_morpho_blue(2, &[(0, true)], &[(0, true), (0, true)], 2_502_151, 3_265_000)]
    #[case::two_at_aave_v3(2, &[(1, true)], &[(1, true), (1, true)], 3_735_166, 4_100_000)]
    #[case::both_on_one_side(2, &[(1, true)], &[(0, true), (1, true)], 3_298_764, 4_100_000)]
    #[case::both_on_both_sides(2, &[(0, true), (1, true)], &[(0, true), (1, true)], 3_467_130, 4_700_000)]
    #[case::two_at_aave_v3_beside_morpho_blue(2, &[(0, true)], &[(1, true), (1, true)], 3_780_022, 4_100_000)]
    #[case::two_at_venus(2, &[(2, true)], &[(2, true), (2, true)], 6_363_573, 7_620_000)]
    #[case::morpho_blue_fenced(1, &[(0, true)], &[(0, true), (0, false)], 1_677_004, 2_415_000)]
    #[case::aave_v3_fenced(1, &[(1, true)], &[(1, true), (1, false)], 2_774_809, 3_700_000)]
    #[case::lista_fenced(1, &[(3, true)], &[(3, true), (3, false)], 2_530_013, 3_950_000)]
    #[case::aave_v4_fenced(1, &[(16, true)], &[(16, true), (16, false)], 2_687_234, 3_950_000)]
    #[case::venus_fenced(1, &[(2, true)], &[(2, true), (2, false)], 4_834_631, 6_170_000)]
    #[case::venus_fenced_beside_morpho_blue(1, &[(0, true)], &[(0, true), (2, false)], 2_789_385, 3_620_000)]
    #[case::two_steps_beside_aave_v3_fenced(2, &[(1, true)], &[(1, true), (1, false)], 3_201_672, 4_100_000)]
    #[case::two_steps_beside_venus_fenced(2, &[(2, true)], &[(2, true), (2, false)], 6_363_573, 7_620_000)]
    #[case::ten_at_morpho_blue(2, &[], &[(0, true); 10], 3_721_198, 4_585_000)]
    #[case::the_most_at_morpho_blue(2, &[], &[(0, true); 64], 11_949_770, 13_495_000)]
    fn a_limit_holds_what_the_pairs_lenders_need(
        #[case] steps: u8,
        #[case] one_side: &[(u8, bool)],
        #[case] other_side: &[(u8, bool)],
        #[case] need: u64,
        #[case] expected: u64,
    ) {
        use crate::pamm::protocols::efficient_prop::test_support::FakeLender;
        let sides = [(one_side, 0, (1, 0)), (other_side, 1, (0, 1))];
        let lenders = sides
            .into_iter()
            .flat_map(|(side, pair, tokens)| {
                side.iter()
                    .map(move |&(kind, open)| FakeLender {
                        flags: LENDER_LIVE | LENDER_LENDS | if open { 0 } else { LENDER_FENCED },
                        pair,
                        tokens,
                        ..FakeLender::of(kind)
                    })
            });
        let mut views =
            vec![Call3Result { success: true, returnData: AlloyBytes::new() }; POOL_VIEWS + 2];
        views.extend(lenders.map(|lender| Call3Result {
            success: true,
            returnData: lender.words().abi_encode().into(),
        }));
        let count = u8::try_from(views.len() - POOL_VIEWS - 2).unwrap();

        let limit =
            routable_with_steps(&views, Some(count), (0, 1), Chain::Ethereum).limit(true, steps);

        assert_eq!(limit, expected);
        assert!(limit * 63 * 63 >= need * 64 * 64, "{limit} for {need}");
        // One kind of lender, one a side: a tenth more through the door too.
        if one_side.len().max(other_side.len()) < 2 &&
            (one_side == other_side || one_side.is_empty())
        {
            assert!(limit * 10 >= need * 11, "{limit} for {need}");
        }
    }

    /// A listing without a credit mode takes no lender step.
    #[test]
    fn a_limit_without_a_credit_mode() {
        let scan = StepsLenderScan {
            reachable_kinds: vec![VenueKind::MorphoBlue],
            beside: 765_000,
            ..Default::default()
        };
        assert_eq!(scan.limit(false, 0), 550_000);
        assert_eq!(scan.limit(true, 1), 1_650_000 + 765_000);
        assert_eq!(scan.limit(true, 2), 2_500_000 + 765_000);
    }

    /// A size not asked for its steps stands between two that take the same ones, which it is then
    /// given, and a later moment has to pay each end in the same way.
    #[rstest]
    #[case::between_two_alike([READ, None, READ], (Route, READ), true)]
    #[case::between_two_that_differ([READ, None, UNREAD], (Route, UNREAD), false)]
    #[case::past_the_last_asked([READ, READ, None], (Route, None), false)]
    #[case::by_other_steps_later([READ, None, READ], (Route, UNREAD), false)]
    #[case::by_the_other_way_later([READ, None, READ], (Custody, READ), false)]
    fn a_size_not_asked_stands_between_two_alike(
        #[case] steps: [Option<StepGasClass>; 3],
        #[case] (path, step_class): (FillPath, Option<StepGasClass>),
        #[case] settles: bool,
    ) {
        let sizes: Vec<_> = (1u8..4).map(U256::from).collect();
        let stepped = (0..3)
            .filter(|&k| steps[k].is_some())
            .collect();
        let all = vec![0, 1, 2];
        let ask = SideAsk { sizes, ends: all.clone(), later: all, stepped, whole: false };
        let sample = |k: usize, path, step_class| {
            let output = U256::from(1u8);
            (
                ask.sizes[k],
                Some(ClassifiedSample { output, path, step_class, unstable_step: false }),
            )
        };
        let mut first: Vec<_> = (0..3)
            .map(|k| sample(k, Route, steps[k]))
            .collect();
        let mut later: Vec<_> = (0..3)
            .map(|k| sample(k, Route, steps[k].or(steps[2])))
            .collect();
        later[2] = sample(2, path, step_class);

        assert_eq!(ask.settled(&mut first, std::iter::once(&later), true), settles);
        if settles {
            assert_eq!(first, later);
        }
    }

    /// Where two lenders lend, the pool may refuse a size between two that it fills at a later
    /// moment alone. Every size is asked then, and one refused is not settled.
    #[test]
    fn a_size_between_refused_later() {
        let sizes: Vec<_> = (1u8..4).map(U256::from).collect();
        let runs = [(sizes[0], sizes[2], true)];
        let ask = SideAsk::by_runs(sizes, &runs, true);
        assert_eq!((ask.ends.as_slice(), ask.later.as_slice()), (&[0, 2][..], &[0, 1, 2][..]));
        let sample = ClassifiedSample {
            output: U256::from(1u8),
            path: Route,
            step_class: READ,
            unstable_step: false,
        };
        let mut first: Vec<_> = ask
            .sizes
            .iter()
            .map(|&size| (size, Some(sample)))
            .collect();
        let mut later = first.clone();
        assert!(ask.settled(&mut first, std::iter::once(&later), true));
        later[1].1 = None;
        assert!(!ask.settled(&mut first, std::iter::once(&later), true));
    }

    const READ: Option<StepGasClass> = Some(StepGasClass::OwnCoinsAfterLenderRead);
    const UNREAD: Option<StepGasClass> = Some(StepGasClass::OwnCoinsNoLenderRead);
}
