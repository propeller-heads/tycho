//! Decoding of the pool `swapSteps(address,address,uint256)` view and per-rung gas tables for
//! credit listings.
//!
//! All bit offsets of the packed 256-bit response live in one block of constants at the top of
//! this module so any layout adjustment is a single-site edit.

use alloy::{
    primitives::U256, providers::bindings::IMulticall3::Result as Call3Result, sol,
    sol_types::SolCall,
};
use strum_macros::FromRepr;
use tycho_common::models::Chain;

use crate::pamm::protocols::efficient_prop::{
    ladder::FillPath,
    state::{charge, credit_direct_gas, own_tokens_route_gas, FALLBACK_LENDER_QUOTE_GAS},
};

sol! {
    /// Read-only plan of how a swap of `amountIn` of `tokenIn` for `tokenOut` settles on a pool.
    /// When `amountIn == 0`, returns the capability header alone (`status = 2`); when
    /// `amountIn > 0`, returns the planned path, up to two lender steps, and the Step-1/Step-2
    /// input boundary. Reverts where `previewSwap` reverts (and on pools without `swapSteps`).
    function swapSteps(address tokenIn, address tokenOut, uint256 amountIn)
        external
        view
        returns (uint256 packed);
}

// ---------------------------------------------------------------------------
// Packed 256-bit word layout — single-site constants for the `swapSteps` response.
// ---------------------------------------------------------------------------
const STATUS_SHIFT: usize = 0;
const STEP_COUNT_SHIFT: usize = 8;
const MAX_POOL_STEPS_SHIFT: usize = 16;
const POOL_PATH_SHIFT: usize = 24;
const STEP1_SHIFT: usize = 32;
const STEP2_SHIFT: usize = 64;
const STEP1_BOUND_SHIFT: usize = 96;
const STEP1_BOUND_BITS: usize = 128;
const CAP_TWO_WAY_CROSS_BIT: usize = 253;
const CAP_MULTI_LENDER_PAIR_BIT: usize = 254;
const CAP_FLAG_BIT: usize = 255;

/// Each step occupies a 32-bit slot (`32..63`, `64..95`): op byte, lender kind byte, lender id
/// byte, and a trailing zero byte (`56..63`, `88..95`). No step = `0x00ffff00`.
const STEP_ACTIVE_BITS: usize = 24;
const STEP_OP_SHIFT: usize = 0;
const STEP_KIND_SHIFT: usize = 8;
const STEP_VENUE_ID_SHIFT: usize = 16;
const STEP_NONE_SENTINEL: u8 = 0xff;
/// Canonical 32-bit encoding of an unused step slot: `op = 0x00, kind = 0xff, id = 0xff, pad =
/// 0x00`.
pub(super) const STEP_EMPTY_WORD: u32 = 0x00ff_ff00;

/// Maximum lender operations a single swap may execute.
pub(super) const MAX_STEPS: u8 = 2;

/// The least gas a fill with one lender step was measured to cost, by lender, in the order of
/// [`StepOp`]: a part of a loan paid back, a whole one with its pledge, a pledge with no loan
/// on it, a first loan, a further loan. A size is charged the figure rounded down to 5,000
/// ([`charge`]), so never more than a fill measured of its kind cost.
///
/// Each is a whole transaction's gas, net of its refund, less 44,000 for the transaction's base and
/// what surrounds the front's call. One measured at the pool itself counts with the 38,087 gas that
/// the front adds.
type Steps = [u64; 5];

/// Two lender steps in the order they are made, and the least gas a fill with both was measured to
/// cost, in the terms of [`Steps`].
type Pairs = &'static [(StepOp, StepOp, u64)];

/// Morpho Blue on Ethereum, its wstETH/WETH pool: three transactions of 518,596, 587,193 and
/// 598,001 on the chain's state at block 26,716,742; the whole loan and the bare pledge on a fork
/// at block 26,685,400.
///
/// The live fill in block 26,730,221 was cheaper: the front's own call used 561,368, before
/// refunds, for a first loan inside a route that had taken a flash loan at the same Morpho Blue and
/// traded the same wstETH. On a copy of block 26,726,603, before the pool's upgrade in block
/// 26,736,166, the front's call for that loan used 602,759 alone, a transaction of 585,795 after
/// refunds, and 557,359 behind calls that touched those two and Lido's rate.
const MORPHO_ON_ETHEREUM: Steps = [474_596, 477_872, 422_673, 543_193, 554_001];

/// Morpho Blue elsewhere, the WETH/USDC pool on Base's state near block 76,335,538, at the pool
/// itself. The first loan of that pool's life, a transaction of 572,200 in that block, cost
/// 528,200.
const MORPHO: Steps = [422_435, 421_374, 390_859, 459_857, 458_862];

/// Aave V3, the WETH/USDC pool and a test pool on Base's state, at the pool itself.
const AAVE: Steps = [727_533, 692_421, 696_611, 759_338, 678_060];

/// Aave V4, the cheapest of four pairs, each at another of its spokes, on Ethereum's state near
/// block 26,741,550: transactions of 849,599, 832,937, 780,636, 987,373 and 911,294.
const AAVE_V4: Steps = [805_599, 788_937, 736_636, 943_373, 867_294];

/// Venus's core pool, the USDC/USDT pool on copies of BNB Chain (from block 140,838,285 on):
/// 1,384,647, 1,318,914, 1,328,500, 1,765,284 and 1,539,578, less 65,105 on a payback or a release
/// and 62,000 on a loan, so each lies a little under today's cost.
const VENUS: Steps = [1_319_542, 1_253_809, 1_263_395, 1_703_284, 1_477_578];

/// Lista's Moolah, a test pool on a copy of BNB Chain at block 141,268,331, at the pool itself,
/// with a test price that costs it about 21,600 to read.
const LISTA: Steps = [710_883, 672_972, 655_301, 782_312, 732_096];

/// Two steps at Morpho Blue on Ethereum, transactions at the wstETH/WETH pool on the chain's state
/// at block 26,716,742.
const MORPHO_PAIRS_ON_ETHEREUM: Pairs = &[
    (StepOp::RepayFullAndFree, StepOp::RepayPartial, 653_059),
    (StepOp::RepayFullAndFree, StepOp::RepayFullAndFree, 660_592),
    (StepOp::RepayFullAndFree, StepOp::FreeZeroDebtPledge, 616_470),
    (StepOp::FreeZeroDebtPledge, StepOp::FreeZeroDebtPledge, 595_011),
    (StepOp::BorrowFirst, StepOp::BorrowFirst, 902_667),
    (StepOp::BorrowOwing, StepOp::BorrowOwing, 900_832),
    (StepOp::BorrowFirst, StepOp::BorrowOwing, 924_415),
    (StepOp::BorrowOwing, StepOp::BorrowFirst, 879_403),
    (StepOp::RepayFullAndFree, StepOp::BorrowFirst, 770_198),
    (StepOp::FreeZeroDebtPledge, StepOp::BorrowFirst, 787_216),
    (StepOp::FreeZeroDebtPledge, StepOp::BorrowOwing, 797_180),
    (StepOp::RepayFullAndFree, StepOp::BorrowOwing, 726_468),
];

/// Two steps at Morpho Blue elsewhere and at Aave V3, at pools that lend both ways on Base's state
/// at block 76,782,911, at the pool itself.
const MORPHO_PAIRS: Pairs = &[
    (StepOp::RepayFullAndFree, StepOp::BorrowFirst, 775_131),
    (StepOp::FreeZeroDebtPledge, StepOp::BorrowFirst, 819_751),
];
const AAVE_PAIRS: Pairs = &[
    (StepOp::RepayFullAndFree, StepOp::BorrowFirst, 1_178_592),
    (StepOp::FreeZeroDebtPledge, StepOp::BorrowFirst, 1_321_441),
];

/// Two steps at Venus, the USDC/USDT pool on a copy of BNB Chain: 2,520,168, 2,661,706, 2,550,505
/// and 2,205,964, each less 105,198, so they too lie a little under today's cost.
const VENUS_PAIRS: Pairs = &[
    (StepOp::RepayFullAndFree, StepOp::BorrowFirst, 2_414_970),
    (StepOp::FreeZeroDebtPledge, StepOp::BorrowFirst, 2_556_508),
    (StepOp::FreeZeroDebtPledge, StepOp::BorrowOwing, 2_445_307),
    (StepOp::RepayFullAndFree, StepOp::BorrowOwing, 2_100_766),
];

/// Two steps at two kinds of lender in the order they are made, each step with its lender, and the
/// least gas a fill with both was measured to cost, in the terms of [`Steps`].
type MixedPairs = &'static [((StepOp, VenueKind), (StepOp, VenueKind), u64)];

/// Two steps with Morpho Blue and Aave V3 on one pair, at a test pool on a copy of Base at
/// block 76,744,801, at the pool itself, each lender used before.
const MORPHO_AND_AAVE: MixedPairs = {
    use StepOp::{BorrowFirst, FreeZeroDebtPledge, RepayFullAndFree};
    use VenueKind::{AaveV3, MorphoBlue};
    &[
        ((RepayFullAndFree, MorphoBlue), (BorrowFirst, AaveV3), 1_004_821),
        ((RepayFullAndFree, AaveV3), (BorrowFirst, MorphoBlue), 929_013),
        ((FreeZeroDebtPledge, MorphoBlue), (BorrowFirst, AaveV3), 1_094_768),
        ((FreeZeroDebtPledge, AaveV3), (BorrowFirst, MorphoBlue), 934_914),
        ((BorrowFirst, MorphoBlue), (BorrowFirst, AaveV3), 1_136_235),
        ((BorrowFirst, AaveV3), (BorrowFirst, MorphoBlue), 1_197_818),
        ((RepayFullAndFree, MorphoBlue), (RepayFullAndFree, AaveV3), 854_710),
        ((RepayFullAndFree, AaveV3), (RepayFullAndFree, MorphoBlue), 861_528),
    ]
};

/// What a second step adds at least to the dearer of the two, where the two weren't measured
/// together. Every pair measured costs more than that.
const SECOND_STEP_GAS: u64 = 115_000;

/// A swap that the pool pays from its own tokens after it read its lender (`path == 2`), as near
/// the end of those tokens. The least such fill cost 794,376 at Venus, on a copy of BNB Chain with
/// new loans shut, 421,188 at Lista, on a copy of BNB Chain, and at test pools on Base's state
/// 370,740 at Aave V3 and 271,121 at Morpho Blue. Venus's leaves room for a pair of tokens that is
/// cheaper to read. On Ethereum Morpho Blue's read wasn't measured, and is charged as if there were
/// none. Once a loan is paid back and new loans are shut the pool can name this path with a lender
/// it doesn't read, and the fill then costs less than it is charged.
const VENUS_READ_GAS: u64 = 780_000;
const AAVE_READ_GAS: u64 = 370_000;
const LISTA_READ_GAS: u64 = 420_000;
const MORPHO_READ_GAS: u64 = 270_000;

/// What one swap adds to a transaction's gas limit where no lender is open to it: what its dearest
/// call needs through the listing's door, 402,590 by the pool's own swap, the most that the
/// fallback router adds to it, 74,415, and a tenth more.
///
/// Every need named for a gas limit is the least limit that a call fills under, so what each nested
/// call holds back of the gas it is given is in it.
pub(super) const NO_LENDER_GAS_LIMIT: u64 = 550_000;

/// What a pair with a second lender adds to that limit, once a listing, beside what the lender
/// takes to read ([`VenueKind::read_gas_limit`]): a swap can take a loan at each of the two.
pub(super) const SECOND_LENDER_GAS_LIMIT: u64 = 600_000;

/// Mask of every defined non-zero bit in the 256-bit `swapSteps` word.
/// Trailing zero bytes of `step1` (`56..63`) and `step2` (`88..95`) plus reserved bits
/// (`224..252`) lie outside this mask and must all be zero.
fn defined_mask() -> U256 {
    let low_header = (U256::from(1u8) << 32usize) - U256::from(1u8);
    let step_mask = (U256::from(1u8) << STEP_ACTIVE_BITS) - U256::from(1u8);
    let bound_mask = (U256::from(1u8) << STEP1_BOUND_BITS) - U256::from(1u8);
    let cap_bits = (U256::from(1u8) << CAP_TWO_WAY_CROSS_BIT) |
        (U256::from(1u8) << CAP_MULTI_LENDER_PAIR_BIT) |
        (U256::from(1u8) << CAP_FLAG_BIT);
    low_header |
        (step_mask << STEP1_SHIFT) |
        (step_mask << STEP2_SHIFT) |
        (bound_mask << STEP1_BOUND_SHIFT) |
        cap_bits
}

/// Status byte (`bits 0..7`) of a `swapSteps` answer.
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, FromRepr)]
pub(super) enum StepStatus {
    /// `0`: does not fill.
    Unfillable,
    /// `1`: fills (`amountIn > 0`).
    Fillable,
    /// `2`: `amountIn` is `0` (capability header only).
    CapabilityOnly,
}

/// Execution path (`bits 24..31`) reported by `swapSteps`.
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, FromRepr)]
pub(super) enum PoolPath {
    /// `0`: own coins without reading the lender (cheap fill on).
    OwnCoinsCheapFill,
    /// `1`: own coins without reading the lender (cheap fill off).
    OwnCoinsNoLenderRead,
    /// `2`: own coins after reading the lender.
    OwnCoinsAfterLenderRead,
    /// `3`: lender step(s) executed (`stepCount` is 1 or 2).
    LenderSteps,
}

/// Lender operation kind for one step of a credit swap (`bits 32..39` and `64..71`; `0` = none), in
/// the order of a [`Steps`] row.
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, FromRepr)]
#[cfg_attr(test, derive(strum_macros::EnumIter))]
pub(super) enum StepOp {
    /// `1`: pays a part of the loan back; the pledge that the swap pays out comes free with it.
    RepayPartial = 1,
    /// `2`: pays the loan back whole and frees its whole pledge.
    RepayFullAndFree,
    /// `3`: frees a pledge that has no loan on it.
    FreeZeroDebtPledge,
    /// `4`: first loan — borrows where nothing was owed.
    BorrowFirst,
    /// `5`: further loan — borrows where something is owed already.
    BorrowOwing,
}

/// Check the direction bit for crossing to a loan or using two lenders.
/// A partial repayment first can only use the Morpho Blue fallback charge.
fn valid_two_step_pair(first: StepDesc, second: StepDesc, cap: StepCapability) -> bool {
    use StepOp::{BorrowFirst, BorrowOwing, FreeZeroDebtPledge, RepayFullAndFree, RepayPartial};
    if first.op == RepayPartial &&
        (first.kind != VenueKind::MorphoBlue || second.kind != VenueKind::MorphoBlue)
    {
        return false;
    }
    match (first.op, second.op) {
        (RepayPartial | RepayFullAndFree | FreeZeroDebtPledge, BorrowFirst | BorrowOwing) => {
            cap.two_way_cross
        }
        (BorrowFirst | BorrowOwing, RepayPartial | RepayFullAndFree | FreeZeroDebtPledge) => false,
        _ => cap.multi_lender_pair,
    }
}

/// Lender kind reported by `venueInfo` and `swapSteps` (`bits 40..47` and `72..79`; `255` = none).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub(super) enum VenueKind {
    /// `0`: Morpho Blue.
    MorphoBlue,
    /// `1` and `7..=15`: Aave V3 and its forks.
    AaveV3,
    /// `2` and `24..=31`: Venus's core pool and other lenders of Compound's design.
    VenusCore,
    /// `3`: Lista (Moolah), which gives no loan under a least size.
    ListaMoolah,
    /// `4`: Morpho Blue through the adapter that takes its proofs.
    MorphoProof,
    /// `16..=23`: a spoke of Aave V4.
    AaveV4(u8),
    /// Any other lender kind code up to `254`.
    Unknown(u8),
}

impl VenueKind {
    pub(super) fn from_u8(raw: u8) -> Option<Self> {
        match raw {
            0 => Some(Self::MorphoBlue),
            1 | 7..=15 => Some(Self::AaveV3),
            2 | 24..=31 => Some(Self::VenusCore),
            3 => Some(Self::ListaMoolah),
            4 => Some(Self::MorphoProof),
            16..=23 => Some(Self::AaveV4(raw)),
            STEP_NONE_SENTINEL => None,
            other => Some(Self::Unknown(other)),
        }
    }

    #[cfg(test)]
    pub(super) const fn to_u8(self) -> u8 {
        match self {
            Self::MorphoBlue => 0,
            Self::AaveV3 => 1,
            Self::VenusCore => 2,
            Self::ListaMoolah => 3,
            Self::MorphoProof => 4,
            Self::AaveV4(other) | Self::Unknown(other) => other,
        }
    }

    /// The lender whose fills with two steps stand for this one's: Aave V3 for Aave V4, where each
    /// step costs more, Morpho Blue for the one with proofs, and Venus, the dearest measured, for a
    /// lender this build doesn't know.
    const fn family(self) -> Self {
        match self {
            Self::MorphoBlue | Self::MorphoProof => Self::MorphoBlue,
            Self::AaveV3 | Self::AaveV4(_) => Self::AaveV3,
            Self::VenusCore | Self::Unknown(_) => Self::VenusCore,
            Self::ListaMoolah => Self::ListaMoolah,
        }
    }

    /// One lender step here ([`Steps`]) and two ([`Pairs`]) on `chain`: Aave V4's one step is its
    /// own, all else that of its [`Self::family`].
    fn rows(self, chain: Chain) -> (&'static Steps, Pairs) {
        match self {
            Self::MorphoBlue | Self::MorphoProof => {
                if chain == Chain::Ethereum {
                    (&MORPHO_ON_ETHEREUM, MORPHO_PAIRS_ON_ETHEREUM)
                } else {
                    (&MORPHO, MORPHO_PAIRS)
                }
            }
            Self::AaveV3 => (&AAVE, AAVE_PAIRS),
            Self::AaveV4(_) => (&AAVE_V4, AAVE_PAIRS),
            Self::VenusCore | Self::Unknown(_) => (&VENUS, VENUS_PAIRS),
            Self::ListaMoolah => (&LISTA, &[]),
        }
    }

    /// What one swap adds to a transaction's gas limit on a pool that takes at most one lender step
    /// and on one that takes two, where this is the dearest lender open to it: what the dearest
    /// call needs, and a tenth more. The needs are reckoned from the dearest fills measured, with
    /// room for a loan whose size the pool looks for twice and for what reading a lender's account
    /// can take. At this lender alone, through the listing's door: 1,384,128 and 2,188,349 at
    /// Morpho Blue, 2,070,403 and 2,486,802 at Aave V3, 3,429,374 and 4,947,852 at Venus, where
    /// 3,262,683 and 4,572,851 were measured. Lista and Aave V4 weren't measured with two steps.
    /// Beside a cheaper lender the other way less than a tenth is left.
    const fn step_gas_limits(self) -> [u64; 2] {
        match self {
            Self::MorphoBlue => [1_650_000, 2_500_000],
            Self::AaveV3 => [2_500_000, 2_900_000],
            Self::ListaMoolah | Self::AaveV4(_) => [2_500_000, 4_500_000],
            Self::VenusCore | Self::MorphoProof | Self::Unknown(_) => [4_200_000, 5_650_000],
        }
    }

    /// What reading a second lender of this kind on a pair adds to a swap's gas limit, with room
    /// for what reading its account can take: 150,000 is reckoned at Morpho Blue and 555,100 at
    /// Aave V3.
    pub(super) const fn read_gas_limit(self) -> u64 {
        match self {
            Self::MorphoBlue => 165_000,
            Self::AaveV3 => 600_000,
            Self::ListaMoolah | Self::AaveV4(_) => 850_000,
            Self::VenusCore | Self::MorphoProof | Self::Unknown(_) => 1_370_000,
        }
    }

    /// What a lender of this kind adds to a swap's gas limit on a pool with safety hooks, one of
    /// which can read what the pool holds at each of its lenders. On a copy of Base that took up to
    /// 57,500 gas at Morpho Blue and 140,100 at Aave V3. Any other wasn't measured with a hook, and
    /// is counted as a second lender of its kind: the swap may not have read it, where it is of
    /// another pair.
    const fn hook_gas_limit(self) -> u64 {
        match self {
            Self::MorphoBlue => 70_000,
            Self::AaveV3 => 165_000,
            Self::VenusCore |
            Self::ListaMoolah |
            Self::MorphoProof |
            Self::AaveV4(_) |
            Self::Unknown(_) => self.read_gas_limit(),
        }
    }

    /// The least that a swap which takes one step here is charged on `chain`: the charge on a pool
    /// that doesn't say which step a size takes.
    pub(super) fn least_step_gas(self, chain: Chain) -> u64 {
        let (steps, _) = self.rows(chain);
        charge(
            steps
                .iter()
                .copied()
                .min()
                .unwrap_or_default(),
        )
    }
}

/// What a fill with one lender step is charged on `chain`.
fn one_step_gas(chain: Chain, step: StepDesc) -> u64 {
    let (steps, _) = step.kind.rows(chain);
    charge(steps[step.op as usize - 1])
}

/// What a fill with two lender steps is charged on `chain`: the dearer of the two alone and
/// [`SECOND_STEP_GAS`], or the fill measured with both at lenders of their [`VenueKind::family`]
/// where that is more.
fn two_step_gas(chain: Chain, first: StepDesc, second: StepDesc) -> u64 {
    let (one, two) = (first.kind.family(), second.kind.family());
    let measured = if one == two {
        let (_, pairs) = one.rows(chain);
        pairs
            .iter()
            .find(|&&(one, two, _)| (one, two) == (first.op, second.op))
            .map(|&(_, _, least)| least)
    } else {
        let steps = ((first.op, one), (second.op, two));
        MORPHO_AND_AAVE
            .iter()
            .find(|&&(one, two, _)| (one, two) == steps)
            .map(|&(_, _, least)| least)
    };
    let dearer = one_step_gas(chain, first).max(one_step_gas(chain, second)) + SECOND_STEP_GAS;
    measured.map_or(dearer, |least| charge(least).max(dearer))
}

/// What one swap adds to a transaction's gas limit on a pool that takes at most `max_steps` lender
/// steps, where lenders of `kinds` are open to it: the dearest one's figure.
pub(super) fn gas_limit_addition(max_steps: u8, kinds: &[VenueKind]) -> u64 {
    kinds
        .iter()
        .map(|kind| kind.step_gas_limits()[usize::from(max_steps >= MAX_STEPS)])
        .max()
        .unwrap_or(NO_LENDER_GAS_LIMIT)
}

/// What a hook that reads what the pool holds adds to that limit for each token past the second:
/// its price, its balance and its worth, about 32,000 by reckoning, and a tenth more. The pools the
/// hooks were measured at had two tokens.
const HOOK_TOKEN_GAS_LIMIT: u64 = 35_000;

/// What a tokenized stock adds, reckoned: its checks, which a routed fill runs twice, its price
/// reads, and up to seven transfers of it, dearer than a plain token's.
const STOCK_GAS_LIMIT: u64 = 500_000;

/// What a pool's `hooks` safety hooks and a tokenized stock's checks add to that limit, on a pool
/// of `tokens` tokens and with lenders of the kinds `lenders`. On pools without a lender a call to
/// one hook needed 211,309 more and to three 342,433.
pub(super) fn checks_gas_limit(hooks: u64, stock: bool, tokens: u64, lenders: &[VenueKind]) -> u64 {
    let read: u64 = lenders
        .iter()
        .map(|kind| kind.hook_gas_limit())
        .sum::<u64>() +
        tokens.saturating_sub(2) * HOOK_TOKEN_GAS_LIMIT;
    let hooks = if hooks == 0 { 0 } else { 330_000 + (hooks - 1) * 110_000 + read };
    hooks + if stock { STOCK_GAS_LIMIT } else { 0 }
}

/// One lender step descriptor `(op, kind, venueId)` decoded from its 32-bit slot.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub(super) struct StepDesc {
    pub op: StepOp,
    pub kind: VenueKind,
    pub venue_id: u8,
}

/// Capability header returned by `swapSteps(tokenIn, tokenOut, 0)` (and echoed on sized plans).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct StepCapability {
    /// Bit 254: pool can use two lenders of one pair.
    pub multi_lender_pair: bool,
    /// Bit 253: pool can cross (`repay -> borrow`).
    pub two_way_cross: bool,
    /// Bits `16..23`: most steps this pair can take as the pool is configured (`0` or `1` when
    /// multi-step routing is disabled).
    pub max_pool_steps: u8,
}

impl StepCapability {
    /// Whether bit 253 (`can cross`) or bit 254 (`can use two lenders of one pair`) is set.
    /// Even when both bits are 0, a valid `bit 255 == 1` header activates per-rung one-step gas
    /// selection while skipping two-step edge probes.
    pub(super) const fn second_step_enabled(self) -> bool {
        self.multi_lender_pair || self.two_way_cross
    }
}

/// How a credit listing's pool answers `swapSteps(tokenIn, tokenOut, 0)`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub(super) enum SwapStepsMode {
    /// Not a credit listing, or `swapSteps(..., 0)` reverted on both directions: keep today's
    /// exact gas and behaviour.
    #[default]
    Legacy,
    /// Each direction supplies its own header. Missing headers permit direct custody only.
    Enabled { bid: Option<StepCapability>, ask: Option<StepCapability> },
}

impl SwapStepsMode {
    /// Only two explicit reverts select flat gas.
    pub(super) fn from_answers(bid: Option<&Call3Result>, ask: Option<&Call3Result>) -> Self {
        let supported = |answer| match answer {
            Some(CapabilityDecode::Supported(cap)) => Some(cap),
            _ => None,
        };
        match (bid.map(decode_capability), ask.map(decode_capability)) {
            (Some(CapabilityDecode::Unsupported), Some(CapabilityDecode::Unsupported)) => {
                Self::Legacy
            }
            (b, a) => Self::Enabled { bid: supported(b), ask: supported(a) },
        }
    }

    pub(super) const fn uses_step_plans(self) -> bool {
        matches!(self, Self::Enabled { .. })
    }
}

/// Outcome of decoding one `swapSteps(tokenIn, tokenOut, 0)` capability probe.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum CapabilityDecode {
    /// Call reverted (pool does not expose `swapSteps`; treat pool as today).
    Unsupported,
    /// Call returned a valid capability header (`bit 255 == 1`, `status == 2`).
    Supported(StepCapability),
    /// Call succeeded with `bit 255 == 0`, wrong length, reserved/padding bits set, or invalid
    /// fields.
    Malformed,
}

/// Decoded plan returned by `swapSteps(tokenIn, tokenOut, amountIn)` for `amountIn > 0`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct SwapStepPlan {
    pub capability: StepCapability,
    pub status: StepStatus,
    pub pool_path: PoolPath,
    pub step1: Option<StepDesc>,
    pub step2: Option<StepDesc>,
    /// Input amount (`uint128`) at which step one ends at this size's price; `0` for one step or
    /// none.
    pub step1_bound_in: u128,
}

impl SwapStepPlan {
    /// Number of lender operations planned (`0`, `1`, or `2`).
    pub(super) const fn step_count(&self) -> u8 {
        match (self.step1, self.step2) {
            (None, None) => 0,
            (Some(_), None) => 1,
            (Some(_), Some(_)) => 2,
            // `decode_plan` rejects `(None, Some(_))`.
            (None, Some(_)) => 2,
        }
    }

    /// Only a fillable two-step plan matching the direction can supply a probe boundary.
    pub(super) fn boundary(&self, cap: Option<StepCapability>) -> Option<U256> {
        (Some(self.capability) == cap &&
            self.status == StepStatus::Fillable &&
            self.step_count() == 2 &&
            self.step1_bound_in != 0)
            .then(|| U256::from(self.step1_bound_in))
    }

    /// Selects the per-rung gas class from `path` (`0`/`1`/`2`/`3`), `(step1, step2)`, and
    /// `fill_path` (whether the front took the direct custody lane or routed through `pool.swap`).
    ///
    /// Direct custody fills (`FillPath::Custody`, `!ROUTED`) settle without entering `pool.swap`
    /// and always map to [`StepGasClass::OwnCoinsCheapFill`].
    pub(super) fn gas_class(&self, fill_path: FillPath) -> Option<StepGasClass> {
        if fill_path == FillPath::Custody {
            return Some(StepGasClass::OwnCoinsCheapFill);
        }
        if self.status != StepStatus::Fillable {
            return None;
        }
        match (fill_path, self.pool_path, self.step1, self.step2) {
            // Routed (`ROUTED`): enters `pool.swap`, so even path 0 pays own-coins swap gas.
            (
                FillPath::Route,
                PoolPath::OwnCoinsCheapFill | PoolPath::OwnCoinsNoLenderRead,
                None,
                None,
            ) => Some(StepGasClass::OwnCoinsNoLenderRead),
            // Where this side can use no lender, none is read.
            (FillPath::Route, PoolPath::OwnCoinsAfterLenderRead, None, None) => {
                Some(if self.capability.max_pool_steps == 0 {
                    StepGasClass::OwnCoinsNoLenderRead
                } else {
                    StepGasClass::OwnCoinsAfterLenderRead
                })
            }
            (FillPath::Route, PoolPath::LenderSteps, Some(s1), None) => {
                Some(StepGasClass::OneStep(s1))
            }
            (FillPath::Route, PoolPath::LenderSteps, Some(s1), Some(s2)) => {
                Some(StepGasClass::TwoStep(s1, s2))
            }
            (
                FillPath::Custody | FillPath::Route | FillPath::StepGas(_),
                PoolPath::OwnCoinsCheapFill |
                PoolPath::OwnCoinsNoLenderRead |
                PoolPath::OwnCoinsAfterLenderRead |
                PoolPath::LenderSteps,
                Some(_) | None,
                Some(_) | None,
            ) => None,
        }
    }
}

/// Per-rung gas class selected from `path` (`0`/`1`/`2`/`3`) and `(step1, step2)`, used to look
/// up its charge ([`Self::gas`]) and to tell one lender step from another, which of two lenders of
/// one kind included.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub(super) enum StepGasClass {
    /// `path == 0`: own coins without reading the lender, cheap fill on ([`credit_direct_gas`]).
    OwnCoinsCheapFill,
    /// `path == 1`: own coins without reading the lender, cheap fill off
    /// ([`own_tokens_route_gas`]).
    OwnCoinsNoLenderRead,
    /// `path == 2`: own coins after reading the lender.
    OwnCoinsAfterLenderRead,
    /// `path == 3`, `stepCount == 1`: single lender operation.
    OneStep(StepDesc),
    /// `path == 3`, `stepCount == 2`: two lender operations (crossing or two-lender split).
    TwoStep(StepDesc, StepDesc),
}

impl StepGasClass {
    /// Lender operations in the class.
    pub(super) const fn step_count(self) -> u8 {
        match self {
            Self::OwnCoinsCheapFill |
            Self::OwnCoinsNoLenderRead |
            Self::OwnCoinsAfterLenderRead => 0,
            Self::OneStep(_) => 1,
            Self::TwoStep(_, _) => 2,
        }
    }

    /// The lender of each step in the class, in the order they are made, and at Lista the step
    /// itself: a payback there leaves room for a loan under its least one, or none.
    pub(super) fn lenders(self) -> [Option<(VenueKind, u8, Option<StepOp>)>; 2] {
        let lender = |step: StepDesc| {
            let op = (step.kind == VenueKind::ListaMoolah).then_some(step.op);
            Some((step.kind, step.venue_id, op))
        };
        match self {
            Self::OwnCoinsCheapFill |
            Self::OwnCoinsNoLenderRead |
            Self::OwnCoinsAfterLenderRead => [None; 2],
            Self::OneStep(step) => [lender(step), None],
            Self::TwoStep(first, second) => [lender(first), lender(second)],
        }
    }

    /// What a fill of this class is charged on `chain`, where the lender read, if any, is one of
    /// `kinds`.
    pub(super) fn gas(self, chain: Chain, kinds: &[VenueKind]) -> u64 {
        match self {
            Self::OwnCoinsCheapFill => credit_direct_gas(chain),
            Self::OwnCoinsNoLenderRead => own_tokens_route_gas(chain),
            // The plan doesn't name the lender read: the least of `kinds`, where all are known.
            Self::OwnCoinsAfterLenderRead => {
                let known = !kinds
                    .iter()
                    .any(|kind| matches!(kind, VenueKind::Unknown(_)));
                let least = kinds
                    .iter()
                    .map(|kind| match kind {
                        VenueKind::VenusCore | VenueKind::Unknown(_) => VENUS_READ_GAS,
                        VenueKind::AaveV3 | VenueKind::AaveV4(_) => AAVE_READ_GAS,
                        VenueKind::ListaMoolah => LISTA_READ_GAS,
                        VenueKind::MorphoBlue | VenueKind::MorphoProof => {
                            if chain == Chain::Ethereum {
                                0
                            } else {
                                MORPHO_READ_GAS
                            }
                        }
                    })
                    .min()
                    .unwrap_or_default();
                own_tokens_route_gas(chain).max(if known { least } else { VENUS_READ_GAS })
            }
            Self::OneStep(step) => one_step_gas(chain, step),
            Self::TwoStep(first, second) => two_step_gas(chain, first, second),
        }
    }

    /// Stability key for comparing a sample's `swapSteps` plan across moments of a book's window:
    /// `(path_bucket, step_count, gas)`.
    ///
    /// Two 1-step ops of one charge share a key, and so do all routed swaps from the pool's own
    /// tokens, whether they read a lender or not, so interest accrual across the window does not
    /// drop an otherwise-stable rung.
    pub(super) fn window_key(self, chain: Chain) -> (u8, u8, u64) {
        match self {
            Self::OwnCoinsCheapFill => (0, 0, 0),
            Self::OwnCoinsNoLenderRead | Self::OwnCoinsAfterLenderRead => (1, 0, 0),
            Self::OneStep(_) => (3, 1, self.gas(chain, &[])),
            Self::TwoStep(_, _) => (3, 2, self.gas(chain, &[])),
        }
    }
}

/// Per-size step resolution passed from the reader to
/// [`super::ladder::Ladder::from_stepped_samples`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum RungGas {
    /// Filled at every sampled window moment with a stable `(path, step_count, gas)`.
    Stable { gas: u64, class: StepGasClass },
    /// Filled at every sampled window moment, but `(path, step_count, gas)` flipped across the
    /// window (for example a grid point landing inside a shifting step boundary). Skipped with a
    /// step break across it rather than truncating higher-size liquidity.
    UnstableBoundary,
}

impl RungGas {
    /// This rung sent through the fallback router, whose own quote of the door runs its lender
    /// steps once more.
    pub(super) fn through_fallback(self) -> Self {
        match self {
            Self::Stable { gas, class } if class.step_count() > 0 => {
                Self::Stable { gas: gas + FALLBACK_LENDER_QUOTE_GAS, class }
            }
            rung @ (Self::Stable { .. } | Self::UnstableBoundary) => rung,
        }
    }
}

/// Decodes a `swapSteps(tokenIn, tokenOut, 0)` capability probe answer.
///
/// Only a reverted call returns [`CapabilityDecode::Unsupported`] (legacy pool); any
/// non-reverting response with `bit 255 == 0`, wrong length, reserved/padding bits set, or
/// inconsistent fields returns [`CapabilityDecode::Malformed`] for this direction.
pub(super) fn decode_capability(answer: &Call3Result) -> CapabilityDecode {
    if !answer.success {
        return CapabilityDecode::Unsupported;
    }
    let Some(word) = whole_word(answer) else {
        return CapabilityDecode::Malformed;
    };
    let Some(parsed) = parse_word(word) else {
        return CapabilityDecode::Malformed;
    };
    let path_ok =
        matches!(parsed.pool_path, PoolPath::OwnCoinsCheapFill | PoolPath::OwnCoinsNoLenderRead);
    // When bits 253 and 254 are both 0, `maxPoolSteps` is at most 1.
    let steps_ok = parsed.capability.second_step_enabled() || parsed.capability.max_pool_steps <= 1;
    let is_valid_cap = parsed.status == StepStatus::CapabilityOnly &&
        parsed.step_count == 0 &&
        path_ok &&
        steps_ok &&
        parsed.step1.is_none() &&
        parsed.step2.is_none() &&
        parsed.step1_bound_in == 0;
    if is_valid_cap {
        CapabilityDecode::Supported(parsed.capability)
    } else {
        CapabilityDecode::Malformed
    }
}

/// Decodes a `swapSteps(tokenIn, tokenOut, amountIn)` answer for `amountIn > 0`.
/// Returns `None` on revert, wrong return length, `bit 255 == 0`, any reserved or step-padding
/// bit set, or inconsistent fields.
pub(super) fn decode_plan(answer: &Call3Result) -> Option<SwapStepPlan> {
    let word = whole_word(answer)?;
    let parsed = parse_word(word)?;
    match parsed.status {
        StepStatus::CapabilityOnly => None,
        StepStatus::Unfillable => {
            let clean = parsed.step_count == 0 && parsed.step1.is_none() && parsed.step2.is_none();
            clean.then_some(SwapStepPlan {
                capability: parsed.capability,
                status: StepStatus::Unfillable,
                pool_path: parsed.pool_path,
                step1: None,
                step2: None,
                step1_bound_in: parsed.step1_bound_in,
            })
        }
        StepStatus::Fillable => {
            if parsed.step_count > parsed.capability.max_pool_steps {
                return None;
            }
            let consistent = match parsed.pool_path {
                PoolPath::OwnCoinsCheapFill |
                PoolPath::OwnCoinsNoLenderRead |
                PoolPath::OwnCoinsAfterLenderRead => {
                    parsed.step_count == 0 && parsed.step1.is_none() && parsed.step2.is_none()
                }
                PoolPath::LenderSteps => match (parsed.step_count, parsed.step1, parsed.step2) {
                    (1, Some(_), None) => true,
                    (2, Some(s1), Some(s2)) => valid_two_step_pair(s1, s2, parsed.capability),
                    _ => false,
                },
            };
            consistent.then_some(SwapStepPlan {
                capability: parsed.capability,
                status: StepStatus::Fillable,
                pool_path: parsed.pool_path,
                step1: parsed.step1,
                step2: parsed.step2,
                step1_bound_in: parsed.step1_bound_in,
            })
        }
    }
}

struct ParsedWord {
    capability: StepCapability,
    status: StepStatus,
    step_count: u8,
    pool_path: PoolPath,
    step1: Option<StepDesc>,
    step2: Option<StepDesc>,
    step1_bound_in: u128,
}

/// Decodes a 32-byte `swapSteps` return word exactly (`answer.success` and length 32 bytes).
fn whole_word(answer: &Call3Result) -> Option<U256> {
    let returned = swapStepsCall::abi_decode_returns(&answer.returnData).ok()?;
    let whole =
        answer.success && swapStepsCall::abi_encode_returns(&returned)[..] == answer.returnData[..];
    whole.then_some(returned)
}

fn byte_at(word: U256, shift: usize) -> u8 {
    ((word >> shift) & U256::from(0xffu8)).to::<u8>()
}

fn u32_at(word: U256, shift: usize) -> u32 {
    ((word >> shift) & U256::from(u32::MAX)).to::<u32>()
}

fn u128_at(word: U256, shift: usize) -> u128 {
    let mask = (U256::from(1u8) << 128usize) - U256::from(1u8);
    ((word >> shift) & mask).to::<u128>()
}

enum DecodedStepSlot {
    Empty,
    Active(StepDesc),
}

fn decode_step_slot(word: U256, shift: usize, expected_active: bool) -> Option<DecodedStepSlot> {
    let slot = u32_at(word, shift);
    // Top byte (`bits 56..63` / `88..95`) is always zero.
    if slot >> STEP_ACTIVE_BITS != 0 {
        return None;
    }
    if !expected_active {
        // Canonical unused slot is strictly `0x00ffff00` (`op = 0, kind = 0xff, id = 0xff, pad =
        // 0`).
        return (slot == STEP_EMPTY_WORD).then_some(DecodedStepSlot::Empty);
    }
    let op_raw = byte_at(word, shift + STEP_OP_SHIFT);
    let kind_raw = byte_at(word, shift + STEP_KIND_SHIFT);
    let venue_id = byte_at(word, shift + STEP_VENUE_ID_SHIFT);
    let op = StepOp::from_repr(op_raw)?;
    let kind = VenueKind::from_u8(kind_raw)?;
    if venue_id == STEP_NONE_SENTINEL {
        return None;
    }
    Some(DecodedStepSlot::Active(StepDesc { op, kind, venue_id }))
}

fn parse_word(word: U256) -> Option<ParsedWord> {
    if !word.bit(CAP_FLAG_BIT) {
        return None;
    }
    if !(word & !defined_mask()).is_zero() {
        return None;
    }
    let status = StepStatus::from_repr(byte_at(word, STATUS_SHIFT))?;
    let step_count = byte_at(word, STEP_COUNT_SHIFT);
    let max_pool_steps = byte_at(word, MAX_POOL_STEPS_SHIFT);
    if step_count > MAX_STEPS || max_pool_steps > MAX_STEPS {
        return None;
    }
    let pool_path = PoolPath::from_repr(byte_at(word, POOL_PATH_SHIFT))?;
    let step1 = match decode_step_slot(word, STEP1_SHIFT, step_count >= 1)? {
        DecodedStepSlot::Empty => None,
        DecodedStepSlot::Active(desc) => Some(desc),
    };
    let step2 = match decode_step_slot(word, STEP2_SHIFT, step_count >= 2)? {
        DecodedStepSlot::Empty => None,
        DecodedStepSlot::Active(desc) => Some(desc),
    };
    let step1_bound_in = u128_at(word, STEP1_BOUND_SHIFT);
    let capability = StepCapability {
        multi_lender_pair: word.bit(CAP_MULTI_LENDER_PAIR_BIT),
        two_way_cross: word.bit(CAP_TWO_WAY_CROSS_BIT),
        max_pool_steps,
    };
    Some(ParsedWord { capability, status, step_count, pool_path, step1, step2, step1_bound_in })
}

/// Encodes a capability header (`amountIn == 0`, `status == 2`) with canonical `0x00ffff00` empty
/// step slots.
#[cfg(test)]
pub(super) fn encode_capability(cap: StepCapability) -> U256 {
    let mut word = U256::from(1u8) << CAP_FLAG_BIT;
    if cap.multi_lender_pair {
        word |= U256::from(1u8) << CAP_MULTI_LENDER_PAIR_BIT;
    }
    if cap.two_way_cross {
        word |= U256::from(1u8) << CAP_TWO_WAY_CROSS_BIT;
    }
    word |= U256::from(StepStatus::CapabilityOnly as u8) << STATUS_SHIFT;
    word |= U256::from(cap.max_pool_steps) << MAX_POOL_STEPS_SHIFT;
    word |= U256::from(STEP_EMPTY_WORD) << STEP1_SHIFT;
    word |= U256::from(STEP_EMPTY_WORD) << STEP2_SHIFT;
    word
}

/// Encodes a sized `SwapStepPlan` (`amountIn > 0`), writing canonical `0x00ffff00` into unused
/// step slots.
#[cfg(test)]
pub(super) fn encode_plan(plan: SwapStepPlan) -> U256 {
    let mut word = U256::from(1u8) << CAP_FLAG_BIT;
    if plan.capability.multi_lender_pair {
        word |= U256::from(1u8) << CAP_MULTI_LENDER_PAIR_BIT;
    }
    if plan.capability.two_way_cross {
        word |= U256::from(1u8) << CAP_TWO_WAY_CROSS_BIT;
    }
    word |= U256::from(plan.status as u8) << STATUS_SHIFT;
    word |= U256::from(plan.step_count()) << STEP_COUNT_SHIFT;
    word |= U256::from(plan.capability.max_pool_steps) << MAX_POOL_STEPS_SHIFT;
    word |= U256::from(plan.pool_path as u8) << POOL_PATH_SHIFT;
    let pack_step = |step: Option<StepDesc>, shift: usize| -> U256 {
        match step {
            None => U256::from(STEP_EMPTY_WORD) << shift,
            Some(step) => {
                (U256::from(step.op as u8) << (shift + STEP_OP_SHIFT)) |
                    (U256::from(step.kind.to_u8()) << (shift + STEP_KIND_SHIFT)) |
                    (U256::from(step.venue_id) << (shift + STEP_VENUE_ID_SHIFT))
            }
        }
    };
    word |= pack_step(plan.step1, STEP1_SHIFT);
    word |= pack_step(plan.step2, STEP2_SHIFT);
    word |= U256::from(plan.step1_bound_in) << STEP1_BOUND_SHIFT;
    word
}

#[cfg(test)]
mod tests {
    use alloy::primitives::Bytes as AlloyBytes;
    use rstest::rstest;
    use strum::IntoEnumIterator;

    use super::*;

    fn ok_word(word: U256) -> Call3Result {
        Call3Result {
            success: true,
            returnData: AlloyBytes::from(swapStepsCall::abi_encode_returns(&word)),
        }
    }

    fn reverted() -> Call3Result {
        Call3Result { success: false, returnData: AlloyBytes::new() }
    }

    #[test]
    fn capability_header_round_trips_for_all_modes() {
        for (multi, cross, max_steps, second_on) in [
            (false, false, 0, false),
            (false, false, 1, false),
            (true, false, 2, true),
            (false, true, 2, true),
            (true, true, 2, true),
            (true, false, 1, true),
        ] {
            let cap = StepCapability {
                multi_lender_pair: multi,
                two_way_cross: cross,
                max_pool_steps: max_steps,
            };
            assert_eq!(cap.second_step_enabled(), second_on);
            let encoded = encode_capability(cap);
            // Verify canonical `0x00ffff00` empty step slots in bits 32..63 and 64..95.
            assert_eq!(u32_at(encoded, STEP1_SHIFT), STEP_EMPTY_WORD);
            assert_eq!(u32_at(encoded, STEP2_SHIFT), STEP_EMPTY_WORD);
            assert_eq!(decode_capability(&ok_word(encoded)), CapabilityDecode::Supported(cap));
        }

        // Accepts `path == 1` (cheap fill off) with canonical `0x00ffff00` empty step slots, and
        // rejects `slot == 0` on inactive step slots as `Malformed`.
        let cheap_off = (U256::from(1u8) << CAP_FLAG_BIT) |
            (U256::from(2u8) << STATUS_SHIFT) |
            (U256::from(1u8) << MAX_POOL_STEPS_SHIFT) |
            (U256::from(1u8) << POOL_PATH_SHIFT) |
            (U256::from(STEP_EMPTY_WORD) << STEP1_SHIFT) |
            (U256::from(STEP_EMPTY_WORD) << STEP2_SHIFT);
        assert_eq!(
            decode_capability(&ok_word(cheap_off)),
            CapabilityDecode::Supported(StepCapability {
                multi_lender_pair: false,
                two_way_cross: false,
                max_pool_steps: 1,
            })
        );
        let cheap_off_zero_steps = (U256::from(1u8) << CAP_FLAG_BIT) |
            (U256::from(2u8) << STATUS_SHIFT) |
            (U256::from(1u8) << MAX_POOL_STEPS_SHIFT) |
            (U256::from(1u8) << POOL_PATH_SHIFT);
        assert_eq!(decode_capability(&ok_word(cheap_off_zero_steps)), CapabilityDecode::Malformed);
    }

    #[test]
    fn swap_steps_mode_classifies_legacy_cap_clear_off_enabled_and_malformed() {
        let rev = reverted();
        let cap_clear = ok_word(U256::ZERO);
        let off_cap =
            StepCapability { multi_lender_pair: false, two_way_cross: false, max_pool_steps: 1 };
        let off = ok_word(encode_capability(off_cap));
        let cross =
            StepCapability { multi_lender_pair: false, two_way_cross: true, max_pool_steps: 2 };
        let multi =
            StepCapability { multi_lender_pair: true, two_way_cross: false, max_pool_steps: 2 };
        let cross_one =
            StepCapability { multi_lender_pair: false, two_way_cross: true, max_pool_steps: 1 };
        let on = ok_word(encode_capability(cross));
        let on_multi = ok_word(encode_capability(multi));
        let on_one = ok_word(encode_capability(cross_one));
        let bad_reserved = ok_word(encode_capability(cross) | (U256::from(1u8) << 224usize));

        assert_eq!(SwapStepsMode::from_answers(Some(&rev), Some(&rev)), SwapStepsMode::Legacy);
        let cases = [
            (Some(&on), Some(cross)),
            (Some(&off), Some(off_cap)),
            (Some(&on_multi), Some(multi)),
            (Some(&on_one), Some(cross_one)),
            (Some(&rev), None),
            (Some(&bad_reserved), None),
            (Some(&cap_clear), None),
            (None, None),
        ];
        for (b, bid) in cases {
            for (a, ask) in cases {
                if matches!((b,a), (Some(x),Some(y)) if !x.success && !y.success) {
                    continue;
                }
                assert_eq!(SwapStepsMode::from_answers(b, a), SwapStepsMode::Enabled { bid, ask });
            }
        }
    }

    #[test]
    fn exact_bit_positions_match_packed_swap_steps_layout() {
        // Verify exact bit offsets of the packed `swapSteps` word:
        // 0..7 status=1, 8..15 stepCount=2, 16..23 maxPoolSteps=2, 24..31 path=3,
        // 32..63 step1=(op=2, kind=0, id=4, zero=0), 64..95 step2=(op=4, kind=2, id=7, zero=0),
        // 96..223 step1BoundIn=0x0123_4567_89ab_cdef_fedc_ba98_7654_3210,
        // 224..252 zero, 253=1, 254=1, 255=1.
        let bound: u128 = 0x0123_4567_89ab_cdef_fedc_ba98_7654_3210;
        let raw = U256::from(1u8) |
            (U256::from(2u8) << 8usize) |
            (U256::from(2u8) << 16usize) |
            (U256::from(3u8) << 24usize) |
            (U256::from(2u8) << 32usize) |
            (U256::from(0u8) << 40usize) |
            (U256::from(4u8) << 48usize) |
            (U256::from(4u8) << 64usize) |
            (U256::from(2u8) << 72usize) |
            (U256::from(7u8) << 80usize) |
            (U256::from(bound) << 96usize) |
            (U256::from(1u8) << 253usize) |
            (U256::from(1u8) << 254usize) |
            (U256::from(1u8) << 255usize);

        let decoded = decode_plan(&ok_word(raw)).unwrap();
        assert_eq!(decoded.status, StepStatus::Fillable);
        assert_eq!(decoded.step_count(), 2);
        assert_eq!(decoded.capability.max_pool_steps, 2);
        assert!(decoded.capability.two_way_cross);
        assert!(decoded.capability.multi_lender_pair);
        assert_eq!(decoded.pool_path, PoolPath::LenderSteps);
        assert_eq!(
            decoded.step1,
            Some(StepDesc {
                op: StepOp::RepayFullAndFree,
                kind: VenueKind::MorphoBlue,
                venue_id: 4,
            })
        );
        assert_eq!(
            decoded.step2,
            Some(StepDesc { op: StepOp::BorrowFirst, kind: VenueKind::VenusCore, venue_id: 7 })
        );
        assert_eq!(decoded.step1_bound_in, bound);
        assert_eq!(encode_plan(decoded), raw);
    }

    #[test]
    fn sized_plans_round_trip_for_zero_one_and_two_steps() {
        let cap =
            StepCapability { multi_lender_pair: true, two_way_cross: true, max_pool_steps: 2 };
        let plans = [
            SwapStepPlan {
                capability: cap,
                status: StepStatus::Unfillable,
                pool_path: PoolPath::OwnCoinsCheapFill,
                step1: None,
                step2: None,
                step1_bound_in: 0,
            },
            SwapStepPlan {
                capability: cap,
                status: StepStatus::Fillable,
                pool_path: PoolPath::OwnCoinsCheapFill,
                step1: None,
                step2: None,
                step1_bound_in: 0,
            },
            SwapStepPlan {
                capability: cap,
                status: StepStatus::Fillable,
                pool_path: PoolPath::OwnCoinsNoLenderRead,
                step1: None,
                step2: None,
                step1_bound_in: 0,
            },
            SwapStepPlan {
                capability: cap,
                status: StepStatus::Fillable,
                pool_path: PoolPath::OwnCoinsAfterLenderRead,
                step1: None,
                step2: None,
                step1_bound_in: 0,
            },
            SwapStepPlan {
                capability: cap,
                status: StepStatus::Fillable,
                pool_path: PoolPath::LenderSteps,
                step1: Some(StepDesc {
                    op: StepOp::RepayFullAndFree,
                    kind: VenueKind::MorphoBlue,
                    venue_id: 0,
                }),
                step2: None,
                step1_bound_in: 0,
            },
            SwapStepPlan {
                capability: cap,
                status: StepStatus::Fillable,
                pool_path: PoolPath::LenderSteps,
                step1: Some(StepDesc {
                    op: StepOp::RepayFullAndFree,
                    kind: VenueKind::VenusCore,
                    venue_id: 1,
                }),
                step2: Some(StepDesc {
                    op: StepOp::BorrowFirst,
                    kind: VenueKind::VenusCore,
                    venue_id: 2,
                }),
                step1_bound_in: u128::MAX,
            },
            SwapStepPlan {
                capability: cap,
                status: StepStatus::Fillable,
                pool_path: PoolPath::LenderSteps,
                step1: Some(StepDesc {
                    op: StepOp::BorrowFirst,
                    kind: VenueKind::MorphoBlue,
                    venue_id: 0,
                }),
                step2: Some(StepDesc {
                    op: StepOp::BorrowOwing,
                    kind: VenueKind::AaveV4(17),
                    venue_id: 3,
                }),
                step1_bound_in: 123_456_789,
            },
        ];

        for plan in plans {
            let word = encode_plan(plan);
            assert_eq!(decode_plan(&ok_word(word)), Some(plan));
        }
    }

    #[rstest]
    #[case::reserved_bit_224(
        encode_capability(StepCapability {
            multi_lender_pair: false,
            two_way_cross: false,
            max_pool_steps: 1,
        }) | (U256::from(1u8) << 224usize)
    )]
    #[case::reserved_bit_252(
        encode_capability(StepCapability {
            multi_lender_pair: false,
            two_way_cross: false,
            max_pool_steps: 1,
        }) | (U256::from(1u8) << 252usize)
    )]
    #[case::step1_trailing_zero_byte_nonzero(
        encode_capability(StepCapability {
            multi_lender_pair: false,
            two_way_cross: true,
            max_pool_steps: 2,
        }) | (U256::from(1u8) << 56usize)
    )]
    #[case::step2_trailing_zero_byte_nonzero(
        encode_capability(StepCapability {
            multi_lender_pair: false,
            two_way_cross: true,
            max_pool_steps: 2,
        }) | (U256::from(1u8) << 88usize)
    )]
    #[case::max_pool_steps_two_while_switch_off(
        encode_capability(StepCapability {
            multi_lender_pair: false,
            two_way_cross: false,
            max_pool_steps: 2,
        })
    )]
    #[case::max_pool_steps_three(
        (U256::from(1u8) << CAP_FLAG_BIT) |
            (U256::from(2u8) << STATUS_SHIFT) |
            (U256::from(3u8) << MAX_POOL_STEPS_SHIFT)
    )]
    #[case::capability_with_nonzero_bound(
        encode_capability(StepCapability {
            multi_lender_pair: false,
            two_way_cross: true,
            max_pool_steps: 2,
        }) | (U256::from(1u8) << STEP1_BOUND_SHIFT)
    )]
    #[case::capability_with_fillable_status(
        (U256::from(1u8) << CAP_FLAG_BIT) |
            (U256::from(1u8) << STATUS_SHIFT) |
            (U256::from(1u8) << MAX_POOL_STEPS_SHIFT)
    )]
    fn malformed_capability_answers_fail_closed(#[case] word: U256) {
        assert_eq!(decode_capability(&ok_word(word)), CapabilityDecode::Malformed);
    }

    #[test]
    fn bit_255_clear_is_malformed_on_capability_and_rejected_on_sized_plan() {
        let cap_clear = encode_capability(StepCapability {
            multi_lender_pair: false,
            two_way_cross: false,
            max_pool_steps: 1,
        }) & !(U256::from(1u8) << CAP_FLAG_BIT);
        assert_eq!(decode_capability(&ok_word(cap_clear)), CapabilityDecode::Malformed);

        let plan_clear = encode_plan(SwapStepPlan {
            capability: StepCapability {
                multi_lender_pair: false,
                two_way_cross: true,
                max_pool_steps: 2,
            },
            status: StepStatus::Fillable,
            pool_path: PoolPath::OwnCoinsNoLenderRead,
            step1: None,
            step2: None,
            step1_bound_in: 0,
        }) & !(U256::from(1u8) << CAP_FLAG_BIT);
        assert_eq!(decode_plan(&ok_word(plan_clear)), None);
    }

    #[test]
    fn wrong_length_returns_fail_closed() {
        let short = Call3Result { success: true, returnData: AlloyBytes::from(vec![0xff; 31]) };
        let long = Call3Result { success: true, returnData: AlloyBytes::from(vec![0xff; 64]) };

        assert_eq!(decode_capability(&short), CapabilityDecode::Malformed);
        assert_eq!(decode_capability(&long), CapabilityDecode::Malformed);
        assert_eq!(decode_plan(&short), None);
        assert_eq!(decode_plan(&long), None);
        assert_eq!(decode_plan(&reverted()), None);
    }

    #[rstest]
    #[case::capability_status_on_sized_query(encode_capability(StepCapability {
        multi_lender_pair: true,
        two_way_cross: true,
        max_pool_steps: 2,
    }))]
    #[case::unknown_status_3(
        (U256::from(1u8) << CAP_FLAG_BIT) | (U256::from(3u8) << STATUS_SHIFT)
    )]
    #[case::step_count_exceeds_max_pool_steps(
        encode_plan(SwapStepPlan {
            capability: StepCapability {
                multi_lender_pair: true,
                two_way_cross: true,
                max_pool_steps: 1,
            },
            status: StepStatus::Fillable,
            pool_path: PoolPath::LenderSteps,
            step1: Some(StepDesc { op: StepOp::BorrowFirst, kind: VenueKind::MorphoBlue, venue_id: 0 }),
            step2: Some(StepDesc { op: StepOp::BorrowFirst, kind: VenueKind::MorphoBlue, venue_id: 1 }),
            step1_bound_in: 100,
        })
    )]
    #[case::lender_steps_with_zero_step_count(
        (U256::from(1u8) << CAP_FLAG_BIT) |
            (U256::from(1u8) << STATUS_SHIFT) |
            (U256::from(1u8) << MAX_POOL_STEPS_SHIFT) |
            (U256::from(3u8) << POOL_PATH_SHIFT) |
            (U256::from(STEP_EMPTY_WORD) << STEP1_SHIFT) |
            (U256::from(STEP_EMPTY_WORD) << STEP2_SHIFT)
    )]
    #[case::zero_op_on_active_step1(
        (U256::from(1u8) << CAP_FLAG_BIT) |
            (U256::from(1u8) << STATUS_SHIFT) |
            (U256::from(1u8) << STEP_COUNT_SHIFT) |
            (U256::from(1u8) << MAX_POOL_STEPS_SHIFT) |
            (U256::from(3u8) << POOL_PATH_SHIFT) |
            (U256::from(STEP_EMPTY_WORD) << STEP2_SHIFT)
    )]
    #[case::out_of_range_op_6(
        (U256::from(1u8) << CAP_FLAG_BIT) |
            (U256::from(1u8) << STATUS_SHIFT) |
            (U256::from(1u8) << STEP_COUNT_SHIFT) |
            (U256::from(1u8) << MAX_POOL_STEPS_SHIFT) |
            (U256::from(3u8) << POOL_PATH_SHIFT) |
            (U256::from(6u8) << (STEP1_SHIFT + STEP_OP_SHIFT)) |
            (U256::from(STEP_EMPTY_WORD) << STEP2_SHIFT)
    )]
    #[case::out_of_range_op_6_on_step2(
        (U256::from(1u8) << CAP_FLAG_BIT) |
            (U256::from(1u8) << CAP_TWO_WAY_CROSS_BIT) |
            (U256::from(1u8) << CAP_MULTI_LENDER_PAIR_BIT) |
            (U256::from(1u8) << STATUS_SHIFT) |
            (U256::from(2u8) << STEP_COUNT_SHIFT) |
            (U256::from(2u8) << MAX_POOL_STEPS_SHIFT) |
            (U256::from(3u8) << POOL_PATH_SHIFT) |
            (U256::from(2u8) << (STEP1_SHIFT + STEP_OP_SHIFT)) |
            (U256::from(6u8) << (STEP2_SHIFT + STEP_OP_SHIFT))
    )]
    #[case::nonzero_step1_pad_byte(
        encode_plan(SwapStepPlan {
            capability: StepCapability {
                multi_lender_pair: false,
                two_way_cross: true,
                max_pool_steps: 2,
            },
            status: StepStatus::Fillable,
            pool_path: PoolPath::LenderSteps,
            step1: Some(StepDesc { op: StepOp::BorrowFirst, kind: VenueKind::MorphoBlue, venue_id: 0 }),
            step2: None,
            step1_bound_in: 0,
        }) | (U256::from(1u8) << 56usize)
    )]
    #[case::nonzero_step2_pad_byte(
        encode_plan(SwapStepPlan {
            capability: StepCapability {
                multi_lender_pair: true,
                two_way_cross: true,
                max_pool_steps: 2,
            },
            status: StepStatus::Fillable,
            pool_path: PoolPath::LenderSteps,
            step1: Some(StepDesc { op: StepOp::BorrowFirst, kind: VenueKind::MorphoBlue, venue_id: 0 }),
            step2: Some(StepDesc { op: StepOp::BorrowFirst, kind: VenueKind::MorphoBlue, venue_id: 1 }),
            step1_bound_in: 100,
        }) | (U256::from(1u8) << 88usize)
    )]
    #[case::active_step_with_sentinel_venue_id(
        (U256::from(1u8) << CAP_FLAG_BIT) |
            (U256::from(1u8) << STATUS_SHIFT) |
            (U256::from(1u8) << STEP_COUNT_SHIFT) |
            (U256::from(1u8) << MAX_POOL_STEPS_SHIFT) |
            (U256::from(3u8) << POOL_PATH_SHIFT) |
            (U256::from(4u8) << (STEP1_SHIFT + STEP_OP_SHIFT)) |
            (U256::from(STEP_NONE_SENTINEL) << (STEP1_SHIFT + STEP_VENUE_ID_SHIFT)) |
            (U256::from(STEP_EMPTY_WORD) << STEP2_SHIFT)
    )]
    #[case::reserved_bit_224_set(
        encode_plan(SwapStepPlan {
            capability: StepCapability {
                multi_lender_pair: false,
                two_way_cross: true,
                max_pool_steps: 2,
            },
            status: StepStatus::Fillable,
            pool_path: PoolPath::OwnCoinsNoLenderRead,
            step1: None,
            step2: None,
            step1_bound_in: 0,
        }) | (U256::from(1u8) << 224usize)
    )]
    #[case::zero_inactive_step1_slot_on_zero_step_plan(
        (U256::from(1u8) << CAP_FLAG_BIT) |
            (U256::from(1u8) << CAP_TWO_WAY_CROSS_BIT) |
            (U256::from(1u8) << STATUS_SHIFT) |
            (U256::from(2u8) << MAX_POOL_STEPS_SHIFT) |
            (U256::from(1u8) << POOL_PATH_SHIFT) |
            (U256::from(STEP_EMPTY_WORD) << STEP2_SHIFT)
    )]
    #[case::zero_inactive_step2_slot_on_one_step_plan(
        (U256::from(1u8) << CAP_FLAG_BIT) |
            (U256::from(1u8) << CAP_TWO_WAY_CROSS_BIT) |
            (U256::from(1u8) << STATUS_SHIFT) |
            (U256::from(1u8) << STEP_COUNT_SHIFT) |
            (U256::from(2u8) << MAX_POOL_STEPS_SHIFT) |
            (U256::from(3u8) << POOL_PATH_SHIFT) |
            (U256::from(2u8) << (STEP1_SHIFT + STEP_OP_SHIFT)) |
            (U256::from(2u8) << (STEP1_SHIFT + STEP_KIND_SHIFT))
    )]
    fn malformed_sized_plans_fail_closed(#[case] word: U256) {
        assert_eq!(decode_plan(&ok_word(word)), None);
    }

    fn parse_u256_hex(hex: &str) -> U256 {
        U256::from_str_radix(hex.trim_start_matches("0x"), 16).unwrap()
    }

    fn golden_word(head_4b: &str, bound_in: u128, tail_12b: &str) -> U256 {
        let full = format!("{head_4b}{bound_in:032x}{tail_12b}");
        assert_eq!(full.len(), 64);
        parse_u256_hex(&full)
    }

    /// All six Venus `swapSteps` golden response words decode verbatim and select the exact
    /// measured gas row and pool gas limit, including a non-zero `step1BoundIn` in bytes 4..20.
    #[test]
    fn golden_venus_swap_steps_vectors_decode_verbatim() {
        let chain = Chain::Bsc;
        let venus = &[VenueKind::VenusCore];

        // 1. amountIn == 0, second step on (`two_way_cross = 1`, `maxPoolSteps = 2`, `status = 2`).
        let cap_word =
            parse_u256_hex("0xa00000000000000000000000000000000000000000ffff0000ffff0000020002");
        let expected_cap =
            StepCapability { multi_lender_pair: false, two_way_cross: true, max_pool_steps: 2 };
        assert_eq!(
            decode_capability(&ok_word(cap_word)),
            CapabilityDecode::Supported(expected_cap)
        );
        assert_eq!(encode_capability(expected_cap), cap_word);

        // 2. Own coins, cheap fill off (`path = 1`, `stepCount = 0`, `maxPoolSteps = 2`).
        let own_word =
            parse_u256_hex("0xa00000000000000000000000000000000000000000ffff0000ffff0001020001");
        let own = decode_plan(&ok_word(own_word)).unwrap();
        assert_eq!(own.capability, expected_cap);
        assert_eq!(own.status, StepStatus::Fillable);
        assert_eq!(own.step_count(), 0);
        assert_eq!(own.pool_path, PoolPath::OwnCoinsNoLenderRead);
        assert_eq!(own.step1, None);
        assert_eq!(own.step2, None);
        assert_eq!(own.step1_bound_in, 0);
        assert_eq!(encode_plan(own), own_word);
        let own_class = own.gas_class(FillPath::Route).unwrap();
        assert_eq!(own_class, StepGasClass::OwnCoinsNoLenderRead);
        assert_eq!(own_class.gas(chain, venus), 210_000);
        assert_eq!(own.gas_class(FillPath::Custody), Some(StepGasClass::OwnCoinsCheapFill));

        // 3. Loan paid back whole (`step1 = (op=2 RepayFullAndFree, kind=2 Venus, id=0)`).
        let repay_word =
            parse_u256_hex("0xa00000000000000000000000000000000000000000ffff000000020203020101");
        let repay = decode_plan(&ok_word(repay_word)).unwrap();
        assert_eq!(repay.capability, expected_cap);
        assert_eq!(repay.status, StepStatus::Fillable);
        assert_eq!(repay.step_count(), 1);
        assert_eq!(repay.pool_path, PoolPath::LenderSteps);
        assert_eq!(
            repay.step1,
            Some(StepDesc {
                op: StepOp::RepayFullAndFree,
                kind: VenueKind::VenusCore,
                venue_id: 0,
            })
        );
        assert_eq!(repay.step2, None);
        assert_eq!(repay.step1_bound_in, 0);
        for plan in [own, repay] {
            let stray = SwapStepPlan { step1_bound_in: 123, ..plan };
            assert_eq!(stray.boundary(Some(plan.capability)), None);
        }
        assert_eq!(encode_plan(repay), repay_word);
        let repay_class = repay
            .gas_class(FillPath::Route)
            .unwrap();
        assert_eq!(repay_class.gas(chain, venus), 1_250_000);
        assert_eq!(repay.gas_class(FillPath::Custody), Some(StepGasClass::OwnCoinsCheapFill));

        // 4. Further loan, second step on (`step1 = (op=5 BorrowOwing, kind=2 Venus, id=0)`).
        let borrow_on_word =
            parse_u256_hex("0xa00000000000000000000000000000000000000000ffff000000020503020101");
        let borrow_on = decode_plan(&ok_word(borrow_on_word)).unwrap();
        assert_eq!(borrow_on.capability, expected_cap);
        assert_eq!(borrow_on.status, StepStatus::Fillable);
        assert_eq!(borrow_on.step_count(), 1);
        assert_eq!(borrow_on.pool_path, PoolPath::LenderSteps);
        assert_eq!(
            borrow_on.step1,
            Some(StepDesc { op: StepOp::BorrowOwing, kind: VenueKind::VenusCore, venue_id: 0 })
        );
        assert_eq!(borrow_on.step2, None);
        assert_eq!(borrow_on.step1_bound_in, 0);
        assert_eq!(encode_plan(borrow_on), borrow_on_word);
        let borrow_on_class = borrow_on
            .gas_class(FillPath::Route)
            .unwrap();
        assert_eq!(borrow_on_class.gas(chain, venus), 1_475_000);

        // 5. Further loan, second step off (`0x80000000`, `maxPoolSteps = 1`, bits 253 & 254 = 0).
        let borrow_off_word =
            parse_u256_hex("0x800000000000000000000000000000000000000000ffff000000020503010101");
        let borrow_off = decode_plan(&ok_word(borrow_off_word)).unwrap();
        assert_eq!(
            borrow_off.capability,
            StepCapability { multi_lender_pair: false, two_way_cross: false, max_pool_steps: 1 }
        );
        assert!(!borrow_off
            .capability
            .second_step_enabled());
        assert_eq!(borrow_off.status, StepStatus::Fillable);
        assert_eq!(borrow_off.step_count(), 1);
        assert_eq!(borrow_off.pool_path, PoolPath::LenderSteps);
        assert_eq!(
            borrow_off.step1,
            Some(StepDesc { op: StepOp::BorrowOwing, kind: VenueKind::VenusCore, venue_id: 0 })
        );
        assert_eq!(borrow_off.step2, None);
        assert_eq!(borrow_off.step1_bound_in, 0);
        assert_eq!(encode_plan(borrow_off), borrow_off_word);
        assert_eq!(gas_limit_addition(1, venus), 4_200_000);

        // 6. Crossing: loan paid whole (`id = 0`), first loan of other coin (`id = 1`), tested both
        //    with zero and with a realistic non-zero `step1BoundIn` in the middle 16 bytes.
        let cross_zero =
            parse_u256_hex("0xa000000000000000000000000000000000000000000102040000020203020201");
        let bound_in: u128 = 144_940_000_000_000_000_000_000;
        let cross_bounded = golden_word("a0000000", bound_in, "000102040000020203020201");
        for (word, expected_bound) in [(cross_zero, 0u128), (cross_bounded, bound_in)] {
            let cross = decode_plan(&ok_word(word)).unwrap();
            assert_eq!(cross.capability, expected_cap);
            assert_eq!(cross.status, StepStatus::Fillable);
            assert_eq!(cross.step_count(), 2);
            assert_eq!(cross.pool_path, PoolPath::LenderSteps);
            assert_eq!(
                cross.step1,
                Some(StepDesc {
                    op: StepOp::RepayFullAndFree,
                    kind: VenueKind::VenusCore,
                    venue_id: 0,
                })
            );
            assert_eq!(
                cross.step2,
                Some(StepDesc { op: StepOp::BorrowFirst, kind: VenueKind::VenusCore, venue_id: 1 })
            );
            assert_eq!(cross.step1_bound_in, expected_bound);
            assert_eq!(
                cross.boundary(Some(expected_cap)),
                (expected_bound > 0).then(|| U256::from(expected_bound))
            );
            assert_eq!(cross.boundary(Some(borrow_off.capability)), None);
            assert_eq!(encode_plan(cross), word);
            let cross_class = cross
                .gas_class(FillPath::Route)
                .unwrap();
            assert_eq!(cross_class.gas(chain, venus), 2_410_000);
            assert_eq!(gas_limit_addition(2, venus), 5_650_000);
        }
    }

    /// Every lender kind code `0..=255` maps to its family's [`VenueKind`], and each kind's own
    /// code back to it.
    #[test]
    fn venue_kind_codes_cover_every_byte_value() {
        for code in 0u8..=255 {
            let kind = match code {
                0 => Some(VenueKind::MorphoBlue),
                1 | 7..=15 => Some(VenueKind::AaveV3),
                2 | 24..=31 => Some(VenueKind::VenusCore),
                3 => Some(VenueKind::ListaMoolah),
                4 => Some(VenueKind::MorphoProof),
                16..=23 => Some(VenueKind::AaveV4(code)),
                5 | 6 | 32..=254 => Some(VenueKind::Unknown(code)),
                255 => None,
            };
            assert_eq!(VenueKind::from_u8(code), kind);
            assert_eq!(kind, kind.and_then(|kind| VenueKind::from_u8(kind.to_u8())));
        }
    }

    /// The pool names path 2 near the end of its own coins though the side can use no lender: it
    /// reads none, and the size is charged like path 1.
    #[test]
    fn own_coins_of_a_side_without_a_lender_are_charged_no_read() {
        for (max_pool_steps, class) in [
            (0, StepGasClass::OwnCoinsNoLenderRead),
            (1, StepGasClass::OwnCoinsAfterLenderRead),
            (2, StepGasClass::OwnCoinsAfterLenderRead),
        ] {
            let plan = SwapStepPlan {
                capability: StepCapability {
                    multi_lender_pair: false,
                    two_way_cross: false,
                    max_pool_steps,
                },
                status: StepStatus::Fillable,
                pool_path: PoolPath::OwnCoinsAfterLenderRead,
                step1: None,
                step2: None,
                step1_bound_in: 0,
            };
            assert_eq!(decode_plan(&ok_word(encode_plan(plan))), Some(plan));
            assert_eq!(plan.gas_class(FillPath::Route), Some(class), "{max_pool_steps} steps");
        }
    }

    /// Routed own-coins classes (`path 1` and `path 2`) share a window key, and the direct lane has
    /// another.
    #[test]
    fn window_key_groups_routed_own_coins() {
        for chain in CHAINS {
            let [direct, without, after] = [
                StepGasClass::OwnCoinsCheapFill,
                StepGasClass::OwnCoinsNoLenderRead,
                StepGasClass::OwnCoinsAfterLenderRead,
            ]
            .map(|class| class.window_key(chain));
            assert_eq!(without, after);
            assert_ne!(without, direct);
        }
    }

    /// Venue pairs containing Venus use the following capability rules.
    /// - `step1.op == 1` (`RepayPartial`) never has a second step;
    /// - `(2 | 3) -> (4 | 5)` requires bit 253 (`two_way_cross`);
    /// - `(2 | 3) -> (1 | 2 | 3)` and `(4 | 5) -> (4 | 5)` require bit 254 (`multi_lender_pair`);
    /// - `(4 | 5) -> (1 | 2 | 3)` is always rejected.
    #[test]
    fn decode_plan_enforces_valid_two_step_pairings_and_capability_bits() {
        let caps = [
            StepCapability { multi_lender_pair: false, two_way_cross: false, max_pool_steps: 2 },
            StepCapability { multi_lender_pair: false, two_way_cross: true, max_pool_steps: 2 },
            StepCapability { multi_lender_pair: true, two_way_cross: false, max_pool_steps: 2 },
            StepCapability { multi_lender_pair: true, two_way_cross: true, max_pool_steps: 2 },
        ];
        for cap in caps {
            for op1 in StepOp::iter() {
                for op2 in StepOp::iter() {
                    let plan = SwapStepPlan {
                        capability: cap,
                        status: StepStatus::Fillable,
                        pool_path: PoolPath::LenderSteps,
                        step1: Some(StepDesc { op: op1, kind: VenueKind::VenusCore, venue_id: 0 }),
                        step2: Some(StepDesc { op: op2, kind: VenueKind::VenusCore, venue_id: 1 }),
                        step1_bound_in: 1_000,
                    };
                    let expected_ok = match (op1, op2) {
                        (
                            StepOp::RepayFullAndFree | StepOp::FreeZeroDebtPledge,
                            StepOp::BorrowFirst | StepOp::BorrowOwing,
                        ) => cap.two_way_cross,
                        (
                            StepOp::RepayFullAndFree | StepOp::FreeZeroDebtPledge,
                            StepOp::RepayPartial |
                            StepOp::RepayFullAndFree |
                            StepOp::FreeZeroDebtPledge,
                        ) |
                        (
                            StepOp::BorrowFirst | StepOp::BorrowOwing,
                            StepOp::BorrowFirst | StepOp::BorrowOwing,
                        ) => cap.multi_lender_pair,
                        (
                            StepOp::RepayPartial,
                            StepOp::RepayPartial |
                            StepOp::RepayFullAndFree |
                            StepOp::FreeZeroDebtPledge |
                            StepOp::BorrowFirst |
                            StepOp::BorrowOwing,
                        ) |
                        (
                            StepOp::BorrowFirst | StepOp::BorrowOwing,
                            StepOp::RepayPartial |
                            StepOp::RepayFullAndFree |
                            StepOp::FreeZeroDebtPledge,
                        ) => false,
                    };
                    let decoded = decode_plan(&ok_word(encode_plan(plan)));
                    assert_eq!(
                        decoded.is_some(),
                        expected_ok,
                        "mismatch for op1={op1:?}, op2={op2:?}, cap={cap:?}"
                    );
                }
            }
        }
    }

    const CHAINS: [Chain; 5] =
        [Chain::Ethereum, Chain::Base, Chain::Bsc, Chain::Arbitrum, Chain::Robinhood];

    fn step(op: StepOp, kind: VenueKind) -> StepDesc {
        StepDesc { op, kind, venue_id: 0 }
    }

    /// What one step of each kind of operation is charged, in [`StepOp`]'s order.
    #[rstest]
    #[case::morpho_blue_on_ethereum(Chain::Ethereum, 0, [470, 475, 420, 540, 550])]
    #[case::morpho_blue(Chain::Base, 0, [420, 420, 390, 455, 455])]
    #[case::aave_v3(Chain::Base, 1, [725, 690, 695, 755, 675])]
    #[case::venus(Chain::Bsc, 2, [1_315, 1_250, 1_260, 1_700, 1_475])]
    #[case::lista(Chain::Bsc, 3, [710, 670, 655, 780, 730])]
    #[case::morpho_blue_with_proofs(Chain::Arbitrum, 4, [420, 420, 390, 455, 455])]
    #[case::built_like_aave_v3(Chain::Base, 7, [725, 690, 695, 755, 675])]
    #[case::the_last_of_them(Chain::Bsc, 15, [725, 690, 695, 755, 675])]
    #[case::of_compounds_design(Chain::Bsc, 24, [1_315, 1_250, 1_260, 1_700, 1_475])]
    #[case::unknown(Chain::Robinhood, 5, [1_315, 1_250, 1_260, 1_700, 1_475])]
    #[case::unknown_past_the_families(Chain::Base, 40, [1_315, 1_250, 1_260, 1_700, 1_475])]
    #[case::aave_v4(Chain::Ethereum, 16, [805, 785, 735, 940, 865])]
    #[case::the_last_aave_v4(Chain::Base, 23, [805, 785, 735, 940, 865])]
    #[case::unknown_on_ethereum(Chain::Ethereum, 32, [1_315, 1_250, 1_260, 1_700, 1_475])]
    fn one_step_is_charged_by_its_lender_and_chain(
        #[case] chain: Chain,
        #[case] kind: u8,
        #[case] thousands: [u64; 5],
    ) {
        let kind = VenueKind::from_u8(kind).unwrap();
        let charged: Vec<_> = StepOp::iter()
            .map(|op| StepGasClass::OneStep(step(op, kind)).gas(chain, &[kind]))
            .collect();

        assert_eq!(charged, thousands.map(|gas| gas * 1_000));
        assert_eq!(Some(&kind.least_step_gas(chain)), charged.iter().min());
    }

    /// No row is charged more than the fill measured beside it cost, nor 5,000 less; two steps are
    /// charged more than the dearer of them and [`SECOND_STEP_GAS`], which is what two not measured
    /// together are charged.
    #[test]
    fn no_step_is_charged_more_than_a_fill_measured_with_it() {
        let holds = |charge: u64, least: u64| charge <= least && least - charge < 5_000;
        for chain in CHAINS {
            for kind in (0..=254).filter_map(VenueKind::from_u8) {
                let (steps, pairs) = kind.rows(chain);
                for (op, &least) in StepOp::iter().zip(steps) {
                    let charge = StepGasClass::OneStep(step(op, kind)).gas(chain, &[kind]);
                    assert!(holds(charge, least), "{kind:?} {op:?} on {chain:?}");
                }
                for first in StepOp::iter() {
                    for second in StepOp::iter() {
                        let (first, second) = (step(first, kind), step(second, kind));
                        let charge = StepGasClass::TwoStep(first, second).gas(chain, &[kind]);
                        let dearer =
                            one_step_gas(chain, first).max(one_step_gas(chain, second)) + 115_000;
                        let measured = pairs
                            .iter()
                            .find(|&&(one, two, _)| (one, two) == (first.op, second.op));
                        match measured {
                            Some(&(_, _, least)) => {
                                assert!(holds(charge, least), "{first:?} {second:?} on {chain:?}");
                                assert!(charge > dearer, "{first:?} {second:?} on {chain:?}");
                            }
                            None => assert_eq!(charge, dearer),
                        }
                    }
                }
            }
        }
    }

    /// Two steps are charged the least fill measured with both, at lenders of their families and in
    /// the order they are made, rounded down to 5,000, or the dearer of the two and 115,000 where
    /// that is more or none was measured. Two spokes of Aave V4 are one family, and so are Morpho
    /// Blue with proofs and without, and Venus and a lender not known.
    #[test]
    fn two_steps_at_two_lenders_are_charged_by_their_families_or_by_the_dearer() {
        // Each kind's code, and that of the one measured in its family.
        let kinds = [
            (0, 0),
            (4, 0),
            (1, 1),
            (7, 1),
            (16, 1),
            (17, 1),
            (2, 2),
            (24, 2),
            (5, 2),
            (40, 2),
            (3, 3),
        ]
        .map(|(code, of)| [code, of].map(|code| VenueKind::from_u8(code).unwrap()));
        for chain in CHAINS {
            for ([one, one_of], [two, two_of]) in kinds
                .into_iter()
                .flat_map(|one| kinds.map(|two| (one, two)))
            {
                for (first, second) in
                    StepOp::iter().flat_map(|first| StepOp::iter().map(move |op| (first, op)))
                {
                    let (first, second) = (step(first, one), step(second, two));
                    let dearer =
                        one_step_gas(chain, first).max(one_step_gas(chain, second)) + 115_000;
                    let charge = StepGasClass::TwoStep(first, second).gas(chain, &[one, two]);
                    let measured = if one_of == two_of {
                        one_of
                            .rows(chain)
                            .1
                            .iter()
                            .find(|&&(a, b, _)| (a, b) == (first.op, second.op))
                            .map(|&(_, _, least)| least)
                    } else {
                        MORPHO_AND_AAVE
                            .iter()
                            .find(|&&(a, b, _)| (a, b) == ((first.op, one_of), (second.op, two_of)))
                            .map(|&(_, _, least)| least)
                    };
                    let least = measured.map_or(0, |least| least / 5_000 * 5_000);
                    assert_eq!(charge, least.max(dearer), "{first:?} {second:?} on {chain:?}");
                }
            }
        }
        let crossing = |first, second| {
            let steps = StepGasClass::TwoStep(
                step(StepOp::RepayFullAndFree, first),
                step(StepOp::BorrowFirst, second),
            );
            steps.gas(Chain::Base, &[first, second])
        };
        assert_eq!(crossing(VenueKind::MorphoBlue, VenueKind::AaveV3), 1_000_000);
        assert_eq!(crossing(VenueKind::AaveV3, VenueKind::MorphoBlue), 925_000);
        // Repaid in full, then borrowed first.
        for (one, two, charge) in [
            (0, 2, 1_815_000),
            (0, 5, 1_815_000),
            (17, 22, 1_175_000),
            (1, 16, 1_175_000),
            (0, 16, 1_055_000),
            (0, 4, 775_000),
            (4, 1, 1_000_000),
            (2, 40, 2_410_000),
            (5, 40, 2_410_000),
        ] {
            let [one, two] = [one, two].map(|code| VenueKind::from_u8(code).unwrap());
            let steps = StepGasClass::TwoStep(
                step(StepOp::RepayFullAndFree, one),
                step(StepOp::BorrowFirst, two),
            );
            assert_eq!(steps.gas(Chain::Bsc, &[]), charge, "{one:?} {two:?}");
        }
    }

    /// The pool's own tokens: by its direct lane, through its swap, and there after a lender was
    /// read, which the plan doesn't name: the least of those in reach, and the dearest where one
    /// isn't known.
    #[test]
    fn own_tokens_are_charged_by_chain_and_by_the_lender_read() {
        let direct = CHAINS.map(|chain| StepGasClass::OwnCoinsCheapFill.gas(chain, &[]));
        assert_eq!(direct, [110_000, 130_000, 105_000, 105_000, 105_000]);
        for (kinds, ethereum, elsewhere) in [
            (vec![VenueKind::VenusCore], 780_000, 780_000),
            (vec![VenueKind::AaveV3], 370_000, 370_000),
            (vec![VenueKind::AaveV4(16)], 370_000, 370_000),
            (vec![VenueKind::ListaMoolah], 420_000, 420_000),
            (vec![VenueKind::MorphoBlue], 255_000, 270_000),
            (vec![VenueKind::VenusCore, VenueKind::ListaMoolah], 420_000, 420_000),
            (vec![VenueKind::MorphoBlue, VenueKind::AaveV3], 255_000, 270_000),
            (vec![VenueKind::MorphoBlue, VenueKind::MorphoProof], 255_000, 270_000),
            (vec![VenueKind::MorphoBlue, VenueKind::Unknown(40)], 780_000, 780_000),
            (vec![], 255_000, 210_000),
        ] {
            for chain in CHAINS {
                let (own, read) = if chain == Chain::Ethereum {
                    (255_000, ethereum)
                } else {
                    (210_000, elsewhere)
                };
                assert_eq!(StepGasClass::OwnCoinsNoLenderRead.gas(chain, &kinds), own);
                assert_eq!(
                    StepGasClass::OwnCoinsAfterLenderRead.gas(chain, &kinds),
                    read,
                    "{kinds:?} on {chain:?}"
                );
            }
        }
    }

    /// The dearest lender open to a swap sets its gas limit, by how many steps the pool takes: a
    /// lender of a kind not known counts as the dearest. Safety hooks and a stock's checks come on
    /// top.
    #[test]
    fn a_gas_limit_goes_by_the_dearest_lender_and_the_steps() {
        let (morpho, venus) = (VenueKind::MorphoBlue, VenueKind::VenusCore);
        for kind in (0..=254).filter_map(VenueKind::from_u8) {
            let [one, two] = match kind {
                VenueKind::MorphoBlue => [1_650_000, 2_500_000],
                VenueKind::AaveV3 => [2_500_000, 2_900_000],
                VenueKind::ListaMoolah | VenueKind::AaveV4(_) => [2_500_000, 4_500_000],
                VenueKind::VenusCore | VenueKind::MorphoProof | VenueKind::Unknown(_) => {
                    [4_200_000, 5_650_000]
                }
            };
            for kinds in [vec![kind], vec![morpho, kind], vec![kind, morpho]] {
                assert_eq!(
                    [0, 1, 2].map(|steps| gas_limit_addition(steps, &kinds)),
                    [one, one, two]
                );
            }
        }
        assert_eq!([0, 1, 2].map(|steps| gas_limit_addition(steps, &[])), [550_000; 3]);
        // The pool's own swap through the fallback router, and a tenth more.
        const { assert!(NO_LENDER_GAS_LIMIT * 10 >= (402_590 + 74_415) * 11) };
        // The same swap direct, where each token's price is read over another token's: a second
        // source each, reckoned at 34,200.
        const { assert!(NO_LENDER_GAS_LIMIT * 63 * 63 >= (402_590 + 69_486) * 64 * 64) };
        // A first lender opened after a book was read: at Morpho Blue its read still fits a swap
        // that the pool pays from its own tokens.
        const { assert!(NO_LENDER_GAS_LIMIT * 63 * 63 >= 518_956 * 64 * 64) };

        assert_eq!(checks_gas_limit(0, false, 2, &[venus]), 0);
        assert_eq!(checks_gas_limit(1, false, 2, &[]), 330_000);
        assert_eq!(checks_gas_limit(4, true, 2, &[]), 1_160_000);
        assert_eq!(checks_gas_limit(1, false, 2, &[morpho; 14]), 1_310_000);
        assert_eq!(checks_gas_limit(1, false, 2, &[VenueKind::AaveV3; 14]), 2_640_000);
        // The most tokens and lenders a pool can have, each lender of the dearest.
        assert_eq!(checks_gas_limit(4, true, 64, &[VenueKind::Unknown(40); 64]), 91_010_000);
        // Twice the dearest figure, as through the fallback router, stays within what one
        // transaction may have. With a safety hook beside two lenders at Venus once the figure
        // does.
        let two_steps = gas_limit_addition(2, &[venus]);
        assert!(two_steps * 2 < 16_777_216);
        assert!(two_steps + checks_gas_limit(1, false, 2, &[venus; 2]) < 16_777_216);
        // What a hook was reckoned to need at a pool of 64 tokens, and a tenth more.
        assert!(checks_gas_limit(1, false, 64, &[]) * 10 >= (211_309 + 62 * 32_000) * 11);
        for dearest in [venus, VenueKind::MorphoProof, VenueKind::Unknown(40)] {
            assert_eq!(checks_gas_limit(3, false, 2, &[morpho, dearest]), 1_990_000);
            assert_eq!(dearest.read_gas_limit(), 1_370_000);
        }
        for kind in [VenueKind::ListaMoolah, VenueKind::AaveV4(16)] {
            assert_eq!(checks_gas_limit(1, false, 2, &[kind]), 1_180_000);
        }
        // The least limits measured with a hook that reads what the pool holds: at two, eight and
        // fourteen lenders of Morpho Blue, and with two of them of Aave V3.
        for (aave, all, needed) in [
            (0, 2, 142_725),
            (0, 8, 428_174),
            (0, 14, 717_481),
            (2, 2, 231_445),
            (2, 8, 520_753),
            (2, 14, 817_774),
        ] {
            let lenders = [vec![VenueKind::AaveV3; aave], vec![morpho; all - aave]].concat();
            assert!(checks_gas_limit(1, false, 2, &lenders) * 10 >= needed * 11, "{aave} of {all}");
        }
    }

    /// Two steps at Morpho Blue on Ethereum, as the pool answers them.
    #[rstest]
    #[case(2, 1, 650_000)]
    #[case(2, 2, 660_000)]
    #[case(2, 3, 615_000)]
    #[case(3, 3, 595_000)]
    #[case(4, 4, 900_000)]
    #[case(5, 5, 900_000)]
    #[case(4, 5, 920_000)]
    #[case(5, 4, 875_000)]
    #[case(2, 4, 770_000)]
    #[case(3, 4, 785_000)]
    #[case(3, 5, 795_000)]
    #[case(2, 5, 725_000)]
    #[case::not_measured(3, 1, 585_000)]
    fn ordered_morpho_steps(#[case] first: u8, #[case] second: u8, #[case] charge: u64) {
        let cross = first <= 3 && second >= 4;
        let step = |op, venue_id| {
            Some(StepDesc {
                op: StepOp::from_repr(op).unwrap(),
                kind: VenueKind::MorphoBlue,
                venue_id,
            })
        };
        let mut plan = SwapStepPlan {
            capability: StepCapability {
                multi_lender_pair: !cross,
                two_way_cross: cross,
                max_pool_steps: 2,
            },
            status: StepStatus::Fillable,
            pool_path: PoolPath::LenderSteps,
            step1: step(first, 0),
            step2: step(second, 1),
            step1_bound_in: 1000,
        };
        let class = decode_plan(&ok_word(encode_plan(plan)))
            .unwrap()
            .gas_class(FillPath::Route)
            .unwrap();
        assert_eq!(class.gas(Chain::Ethereum, &[VenueKind::MorphoBlue]), charge);
        plan.capability.multi_lender_pair = cross;
        plan.capability.two_way_cross = !cross;
        assert!(decode_plan(&ok_word(encode_plan(plan))).is_none());
    }
}
