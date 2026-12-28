//! Decoding of the pool `swapSteps(address,address,uint256)` view and per-rung gas tables for
//! credit listings.
//!
//! All bit offsets of the packed 256-bit response live in one block of constants at the top of
//! this module so any layout adjustment is a single-site edit.

use std::collections::BTreeMap;

use alloy::{
    primitives::U256, providers::bindings::IMulticall3::Result as Call3Result, sol,
    sol_types::SolCall,
};

use crate::pamm::protocols::efficient_prop::{
    ladder::FillPath,
    state::{GAS_LIMIT_ADDITION, OWN_TOKENS_GAS, OWN_TOKENS_ROUTE_GAS, ROUTE_GAS},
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
const MAX_STEPS: u8 = 2;

/// One-step Morpho Blue (`kind = 0`) lower-bound gas charges for `op = 1..=5`.
pub(super) const MORPHO_ONE_STEP_REPAY_PARTIAL_GAS: u64 = 470_000;
pub(super) const MORPHO_ONE_STEP_REPAY_FULL_AND_FREE_GAS: u64 = 495_000;
pub(super) const MORPHO_ONE_STEP_FREE_ZERO_DEBT_PLEDGE_GAS: u64 = ROUTE_GAS;
pub(super) const MORPHO_ONE_STEP_BORROW_FIRST_GAS: u64 = 535_000;
pub(super) const MORPHO_ONE_STEP_BORROW_OWING_GAS: u64 = 545_000;

/// One-step Aave V3 (`kind = 1`) lower-bound gas charges, for a payback (`op = 1, 2`) and a loan
/// (`op = 4, 5`). Freeing a pledge alone (`op = 3`) isn't measured.
pub(super) const AAVE_ONE_STEP_REPAY_GAS: u64 = 630_000;
pub(super) const AAVE_ONE_STEP_BORROW_GAS: u64 = 670_000;

/// One-step Venus Core (`kind = 2`) lower-bound gas charges for `op = 1..=5`.
pub(super) const VENUS_ONE_STEP_REPAY_PARTIAL_GAS: u64 = 1_240_000;
pub(super) const VENUS_ONE_STEP_REPAY_FULL_AND_FREE_GAS: u64 = 1_300_000;
pub(super) const VENUS_ONE_STEP_FREE_ZERO_DEBT_PLEDGE_GAS: u64 = 1_240_000;
pub(super) const VENUS_ONE_STEP_BORROW_FIRST_GAS: u64 = 1_680_000;
pub(super) const VENUS_ONE_STEP_BORROW_OWING_GAS: u64 = 1_480_000;

/// One-step Lista (`kind = 3`) lower-bound gas charges for `op = 1..=5`.
pub(super) const LISTA_ONE_STEP_REPAY_PARTIAL_GAS: u64 = 685_000;
pub(super) const LISTA_ONE_STEP_REPAY_FULL_AND_FREE_GAS: u64 = 650_000;
pub(super) const LISTA_ONE_STEP_FREE_ZERO_DEBT_PLEDGE_GAS: u64 = 630_000;
pub(super) const LISTA_ONE_STEP_BORROW_FIRST_GAS: u64 = 755_000;
pub(super) const LISTA_ONE_STEP_BORROW_OWING_GAS: u64 = 705_000;

/// Lower-bound gas charge for a two-step crossing (`RepayFullAndFree -> BorrowFirst`) at Venus
/// Core on BNB Chain.
pub(super) const VENUS_TWO_STEP_CROSS_GAS: u64 = 2_410_000;

/// `gas_limit_addition` for a Venus Core pool capable of two-step trades. On a copy of BNB Chain
/// the dearest crossing needed 3,835,000 where Venus's first price source was late, and 3,385,863
/// with 50,000 blocks of interest to book. The two together, about 3,942,000, were not measured.
pub(super) const VENUS_TWO_STEP_GAS_LIMIT: u64 = 4_500_000;

/// Full repayment followed by a first loan.
pub(super) const MORPHO_TWO_STEP_CROSS_GAS: u64 = 760_000;
/// Two first loans or two additions to existing loans.
pub(super) const MORPHO_TWO_STEP_BORROW_GAS: u64 = 890_000;
/// Two full repayments.
pub(super) const MORPHO_TWO_STEP_REPAY_GAS: u64 = 650_000;

/// Escalation-safe `gas_limit_addition` for a Morpho Blue pool capable of two-step trades: covers
/// every measured two-step Morpho limit (up to `1,061,644` for two-lender borrow and `931,296`
/// for crossing) at the standard `GAS_LIMIT_ADDITION` (`3,500,000`).
pub(super) const MORPHO_TWO_STEP_GAS_LIMIT: u64 = GAS_LIMIT_ADDITION;

// unmeasured: falls back to dearest measured row (not measured yet)
/// `gas_limit_addition` for any two-step pool with an unmeasured 2-step kind pair: takes the
/// dearest measured limit ([`VENUS_TWO_STEP_GAS_LIMIT`]), never the cheapest, so an unmeasured row
/// does not close the pool. Unmeasured 1-step pools keep today's [`GAS_LIMIT_ADDITION`]
/// (`3,500,000`).
pub(super) const UNMEASURED_STEP_GAS_LIMIT: u64 = VENUS_TWO_STEP_GAS_LIMIT;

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
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum StepStatus {
    /// `0`: does not fill.
    Unfillable,
    /// `1`: fills (`amountIn > 0`).
    Fillable,
    /// `2`: `amountIn` is `0` (capability header only).
    CapabilityOnly,
}

impl StepStatus {
    fn from_u8(raw: u8) -> Option<Self> {
        match raw {
            0 => Some(Self::Unfillable),
            1 => Some(Self::Fillable),
            2 => Some(Self::CapabilityOnly),
            _ => None,
        }
    }

    #[cfg(test)]
    const fn to_u8(self) -> u8 {
        match self {
            Self::Unfillable => 0,
            Self::Fillable => 1,
            Self::CapabilityOnly => 2,
        }
    }
}

/// Execution path (`bits 24..31`) reported by `swapSteps`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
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

impl PoolPath {
    fn from_u8(raw: u8) -> Option<Self> {
        match raw {
            0 => Some(Self::OwnCoinsCheapFill),
            1 => Some(Self::OwnCoinsNoLenderRead),
            2 => Some(Self::OwnCoinsAfterLenderRead),
            3 => Some(Self::LenderSteps),
            _ => None,
        }
    }

    #[cfg(test)]
    const fn to_u8(self) -> u8 {
        match self {
            Self::OwnCoinsCheapFill => 0,
            Self::OwnCoinsNoLenderRead => 1,
            Self::OwnCoinsAfterLenderRead => 2,
            Self::LenderSteps => 3,
        }
    }
}

/// Lender operation kind for one step of a credit swap (`bits 32..39` and `64..71`; `0` = none).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub(super) enum StepOp {
    /// `1`: pays a part of the loan back; the pledge that the swap pays out comes free with it.
    RepayPartial,
    /// `2`: pays the loan back whole and frees its whole pledge.
    RepayFullAndFree,
    /// `3`: frees a pledge that has no loan on it.
    FreeZeroDebtPledge,
    /// `4`: first loan — borrows where nothing was owed.
    BorrowFirst,
    /// `5`: further loan — borrows where something is owed already.
    BorrowOwing,
}

impl StepOp {
    pub(super) const ALL: [Self; 5] = [
        Self::RepayPartial,
        Self::RepayFullAndFree,
        Self::FreeZeroDebtPledge,
        Self::BorrowFirst,
        Self::BorrowOwing,
    ];

    fn from_u8(raw: u8) -> Option<Self> {
        match raw {
            1 => Some(Self::RepayPartial),
            2 => Some(Self::RepayFullAndFree),
            3 => Some(Self::FreeZeroDebtPledge),
            4 => Some(Self::BorrowFirst),
            5 => Some(Self::BorrowOwing),
            _ => None,
        }
    }

    #[cfg(test)]
    pub(super) const fn to_u8(self) -> u8 {
        match self {
            Self::RepayPartial => 1,
            Self::RepayFullAndFree => 2,
            Self::FreeZeroDebtPledge => 3,
            Self::BorrowFirst => 4,
            Self::BorrowOwing => 5,
        }
    }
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
    /// `1`: Aave V3.
    AaveV3,
    /// `2`: Venus.
    VenusCore,
    /// `3`: Lista (Moolah), which gives no loan under a least size.
    ListaMoolah,
    /// `4..=254`: any other lender kind code.
    Unknown(u8),
}

impl VenueKind {
    pub(super) fn from_u8(raw: u8) -> Option<Self> {
        match raw {
            0 => Some(Self::MorphoBlue),
            1 => Some(Self::AaveV3),
            2 => Some(Self::VenusCore),
            3 => Some(Self::ListaMoolah),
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
            Self::Unknown(other) => other,
        }
    }
}

/// One lender step descriptor `(op, kind, venueId)` decoded from its 32-bit slot.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub(super) struct StepDesc {
    pub op: StepOp,
    pub kind: VenueKind,
    pub venue_id: u8,
}

impl StepDesc {
    pub(super) const fn key(self) -> StepKey {
        StepKey { op: self.op, kind: self.kind }
    }
}

/// Gas-relevant key of one lender operation: `(op, kind)` independent of `venue_id`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub(super) struct StepKey {
    pub op: StepOp,
    pub kind: VenueKind,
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
    /// and always map to [`StepGasClass::OwnCoinsCheapFill`] (`91,000`).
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
            (FillPath::Route, PoolPath::OwnCoinsAfterLenderRead, None, None) => {
                Some(StepGasClass::OwnCoinsAfterLenderRead)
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
/// up fork-measured gas, by each step's [`StepDesc::key`], and to tell one lender step from
/// another, which of two lenders of one kind included.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub(super) enum StepGasClass {
    /// `path == 0`: own coins without reading the lender, cheap fill on (`OWN_TOKENS_GAS`).
    OwnCoinsCheapFill,
    /// `path == 1`: own coins without reading the lender, cheap fill off (`OWN_TOKENS_ROUTE_GAS`).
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

    /// Stability key for comparing a sample's `swapSteps` plan across moments of a book's window:
    /// `(path_bucket, step_count, resolved_gas)`.
    ///
    /// Two classes in the same bucket that resolve to the same gas (such as routed own-coins
    /// `path 1` vs `path 2`, or two 1-step ops sharing one gas row) share one stability key so
    /// interest accrual across the window does not drop an otherwise-stable rung.
    pub(super) fn window_key(
        self,
        credit_gas: &CreditGas,
        reachable_kinds: &[VenueKind],
    ) -> (u8, u8, Option<u64>) {
        let gas = credit_gas.rung_gas(self, reachable_kinds);
        match self {
            Self::OwnCoinsCheapFill => (0, 0, gas),
            Self::OwnCoinsNoLenderRead | Self::OwnCoinsAfterLenderRead => (1, 0, gas),
            Self::OneStep(_) => (3, 1, gas),
            Self::TwoStep(_, _) => (3, 2, gas),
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

/// Fork-measured gas figures for credit-route step classes and pool-worst-case gas-limit
/// additions.
///
/// [`CreditGas::measured`] stores every measured row verbatim; any other valid lender kind
/// or two-step pair with no measured row yet falls back to a charge no fill costs less than
/// ([`CreditGas::rung_gas`]) and to the dearest measured limit ([`UNMEASURED_STEP_GAS_LIMIT`])
/// rather than closing the pool.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct CreditGas {
    /// `path == 0`: own coins without reading the lender, cheap fill on (`OWN_TOKENS_GAS`).
    pub own_coins_cheap_fill: u64,
    /// `path == 1`: own coins without reading the lender, cheap fill off (`OWN_TOKENS_ROUTE_GAS`).
    pub own_coins_no_lender_read: u64,
    /// `path == 2`: own coins after reading the lender, per venue kind.
    pub own_coins_after_lender_read: BTreeMap<VenueKind, u64>,
    /// Existing lower-bound floor for `path == 2` when no per-kind figure is stored.
    pub own_coins_after_lender_read_default: Option<u64>,
    /// `path == 3`, measured 1-step lender operations, keyed by `(StepOp, VenueKind)`.
    pub one_step: BTreeMap<StepKey, u64>,
    /// `path == 3`, measured 2-step lender operations, keyed by `(step1, step2)`.
    pub two_step: BTreeMap<(StepKey, StepKey), u64>,
    /// Pool-worst-case `gas_limit_addition` when `maxPoolSteps == 0` and all reachable lenders
    /// are measured.
    pub limit_zero_step: u64,
    /// Pool-worst-case `gas_limit_addition` when `maxPoolSteps == 1`, per measured venue kind.
    pub limit_one_step: BTreeMap<VenueKind, u64>,
    /// Fallback 1-step `gas_limit_addition` (`GAS_LIMIT_ADDITION`).
    pub limit_one_step_default: u64,
    /// Pool-worst-case `gas_limit_addition` when `maxPoolSteps == 2`, keyed by ordered
    /// `(step1_kind, step2_kind)` pair.
    pub limit_two_step: BTreeMap<(VenueKind, VenueKind), u64>,
    /// Fallback `gas_limit_addition` for any unmeasured 2-step kind pair
    /// (`UNMEASURED_STEP_GAS_LIMIT`). Unmeasured 1-step pools keep [`GAS_LIMIT_ADDITION`].
    pub unmeasured_step_gas_limit: u64,
}

impl CreditGas {
    /// The production gas table holding per-op 1-step rows and measured 2-step rows, with
    /// unmeasured 1-step kinds keeping today's [`ROUTE_GAS`] (`420,000`) /
    /// [`GAS_LIMIT_ADDITION`] (`3,500,000`) and unmeasured 2-step pairs taking the larger charge
    /// of their two steps and [`UNMEASURED_STEP_GAS_LIMIT`].
    ///
    /// Measured 1-step lenders: Morpho Blue (`0`), Aave V3 (`1`, its loans and paybacks), Venus
    /// (`2`) and Lista (`3`).
    /// Measured 2-step pairs:
    /// - Venus Core crossing (`RepayFullAndFree -> BorrowFirst`): `2,410,000` (limit `4,500,000`);
    /// - Morpho Blue uses ordered pairs and a 3,500,000 gas limit.
    pub(super) fn measured() -> Self {
        let mut one_step = BTreeMap::new();
        for op in StepOp::ALL {
            let morpho_gas = match op {
                StepOp::RepayPartial => MORPHO_ONE_STEP_REPAY_PARTIAL_GAS,
                StepOp::RepayFullAndFree => MORPHO_ONE_STEP_REPAY_FULL_AND_FREE_GAS,
                StepOp::FreeZeroDebtPledge => MORPHO_ONE_STEP_FREE_ZERO_DEBT_PLEDGE_GAS,
                StepOp::BorrowFirst => MORPHO_ONE_STEP_BORROW_FIRST_GAS,
                StepOp::BorrowOwing => MORPHO_ONE_STEP_BORROW_OWING_GAS,
            };
            let venus_gas = match op {
                StepOp::RepayPartial => VENUS_ONE_STEP_REPAY_PARTIAL_GAS,
                StepOp::RepayFullAndFree => VENUS_ONE_STEP_REPAY_FULL_AND_FREE_GAS,
                StepOp::FreeZeroDebtPledge => VENUS_ONE_STEP_FREE_ZERO_DEBT_PLEDGE_GAS,
                StepOp::BorrowFirst => VENUS_ONE_STEP_BORROW_FIRST_GAS,
                StepOp::BorrowOwing => VENUS_ONE_STEP_BORROW_OWING_GAS,
            };
            let lista_gas = match op {
                StepOp::RepayPartial => LISTA_ONE_STEP_REPAY_PARTIAL_GAS,
                StepOp::RepayFullAndFree => LISTA_ONE_STEP_REPAY_FULL_AND_FREE_GAS,
                StepOp::FreeZeroDebtPledge => LISTA_ONE_STEP_FREE_ZERO_DEBT_PLEDGE_GAS,
                StepOp::BorrowFirst => LISTA_ONE_STEP_BORROW_FIRST_GAS,
                StepOp::BorrowOwing => LISTA_ONE_STEP_BORROW_OWING_GAS,
            };
            one_step.insert(StepKey { op, kind: VenueKind::MorphoBlue }, morpho_gas);
            one_step.insert(StepKey { op, kind: VenueKind::VenusCore }, venus_gas);
            one_step.insert(StepKey { op, kind: VenueKind::ListaMoolah }, lista_gas);
        }
        for (op, gas) in [
            (StepOp::RepayPartial, AAVE_ONE_STEP_REPAY_GAS),
            (StepOp::RepayFullAndFree, AAVE_ONE_STEP_REPAY_GAS),
            (StepOp::BorrowFirst, AAVE_ONE_STEP_BORROW_GAS),
            (StepOp::BorrowOwing, AAVE_ONE_STEP_BORROW_GAS),
        ] {
            one_step.insert(StepKey { op, kind: VenueKind::AaveV3 }, gas);
        }
        let mut two_step = BTreeMap::new();
        two_step.insert(
            (
                StepKey { op: StepOp::RepayFullAndFree, kind: VenueKind::VenusCore },
                StepKey { op: StepOp::BorrowFirst, kind: VenueKind::VenusCore },
            ),
            VENUS_TWO_STEP_CROSS_GAS,
        );
        let morpho = |op| StepKey { op, kind: VenueKind::MorphoBlue };
        for (first, second, gas) in [
            (StepOp::RepayFullAndFree, StepOp::RepayPartial, 645_000),
            (StepOp::RepayFullAndFree, StepOp::RepayFullAndFree, MORPHO_TWO_STEP_REPAY_GAS),
            (StepOp::RepayFullAndFree, StepOp::FreeZeroDebtPledge, 610_000),
            (StepOp::FreeZeroDebtPledge, StepOp::FreeZeroDebtPledge, 585_000),
            (StepOp::BorrowFirst, StepOp::BorrowFirst, MORPHO_TWO_STEP_BORROW_GAS),
            (StepOp::BorrowOwing, StepOp::BorrowOwing, MORPHO_TWO_STEP_BORROW_GAS),
            (StepOp::BorrowFirst, StepOp::BorrowOwing, 915_000),
            (StepOp::BorrowOwing, StepOp::BorrowFirst, 870_000),
            (StepOp::RepayFullAndFree, StepOp::BorrowFirst, MORPHO_TWO_STEP_CROSS_GAS),
            (StepOp::FreeZeroDebtPledge, StepOp::BorrowFirst, 775_000),
            (StepOp::FreeZeroDebtPledge, StepOp::BorrowOwing, 785_000),
            (StepOp::RepayFullAndFree, StepOp::BorrowOwing, 715_000),
        ] {
            two_step.insert((morpho(first), morpho(second)), gas);
        }
        let mut limit_two_step = BTreeMap::new();
        limit_two_step
            .insert((VenueKind::VenusCore, VenueKind::VenusCore), VENUS_TWO_STEP_GAS_LIMIT);
        limit_two_step
            .insert((VenueKind::MorphoBlue, VenueKind::MorphoBlue), MORPHO_TWO_STEP_GAS_LIMIT);
        Self {
            own_coins_cheap_fill: OWN_TOKENS_GAS,
            own_coins_no_lender_read: OWN_TOKENS_ROUTE_GAS,
            own_coins_after_lender_read: BTreeMap::new(),
            own_coins_after_lender_read_default: Some(OWN_TOKENS_ROUTE_GAS),
            one_step,
            two_step,
            limit_zero_step: GAS_LIMIT_ADDITION,
            limit_one_step: BTreeMap::new(),
            limit_one_step_default: GAS_LIMIT_ADDITION,
            limit_two_step,
            // unmeasured: falls back to dearest measured row (not measured yet)
            unmeasured_step_gas_limit: UNMEASURED_STEP_GAS_LIMIT,
        }
    }

    /// Whether this table holds a measured 1-step gas row for `kind`.
    pub(super) fn has_measured_one_step(&self, kind: VenueKind) -> bool {
        self.one_step
            .keys()
            .any(|key| key.kind == kind)
    }

    /// Lower-bound gas charge for one rung of `class`, given the pool's `reachable_kinds`.
    /// Unmeasured 1-step lender kinds keep today's [`ROUTE_GAS`] (`420,000`); an unmeasured 2-step
    /// pair takes the larger charge of its two steps, which a swap that does both costs at least.
    pub(super) fn rung_gas(
        &self,
        class: StepGasClass,
        reachable_kinds: &[VenueKind],
    ) -> Option<u64> {
        let one_step = |step: StepDesc| {
            self.one_step
                .get(&step.key())
                .copied()
                .unwrap_or(ROUTE_GAS)
        };
        match class {
            StepGasClass::OwnCoinsCheapFill => Some(self.own_coins_cheap_fill),
            StepGasClass::OwnCoinsNoLenderRead => Some(self.own_coins_no_lender_read),
            StepGasClass::OwnCoinsAfterLenderRead => {
                if reachable_kinds.is_empty() {
                    return self.own_coins_after_lender_read_default;
                }
                reachable_kinds
                    .iter()
                    .map(|kind| {
                        self.own_coins_after_lender_read
                            .get(kind)
                            .copied()
                            .or(self.own_coins_after_lender_read_default)
                    })
                    .collect::<Option<Vec<u64>>>()?
                    .into_iter()
                    .min()
            }
            StepGasClass::OneStep(step) => Some(one_step(step)),
            StepGasClass::TwoStep(step1, step2) => Some(
                self.two_step
                    .get(&(step1.key(), step2.key()))
                    .copied()
                    .unwrap_or_else(|| one_step(step1).max(one_step(step2))),
            ),
        }
    }

    /// Escalation-safe pool-worst-case `gas_limit_addition` for a pool whose directions reach at
    /// most `max_pool_steps` lender steps across `reachable_kinds`.
    ///
    /// - `max_pool_steps == 0`: `limit_zero_step` (or `limit_one_step_default` when an unmeasured
    ///   lender kind is reachable).
    /// - `max_pool_steps == 1`: worst 1-step limit across `reachable_kinds`, keeping
    ///   `limit_one_step_default` (`3,500,000`) for any unmeasured kind.
    /// - `max_pool_steps == 2`: worst 2-step limit across all `(k1, k2)` pairs in
    ///   `reachable_kinds`, falling back to `unmeasured_step_gas_limit` (`4,500,000`) for any
    ///   unmeasured pair (or empty `reachable_kinds`) rather than closing the pool.
    /// - `max_pool_steps > 2`: `None` (invalid).
    pub(super) fn gas_limit_addition(
        &self,
        max_pool_steps: u8,
        reachable_kinds: &[VenueKind],
    ) -> Option<u64> {
        let has_unmeasured_kind = reachable_kinds
            .iter()
            .any(|&kind| !self.has_measured_one_step(kind));
        match max_pool_steps {
            0 => {
                if has_unmeasured_kind {
                    Some(
                        self.limit_zero_step
                            .max(self.limit_one_step_default),
                    )
                } else {
                    Some(self.limit_zero_step)
                }
            }
            1 => {
                let worst = reachable_kinds
                    .iter()
                    .map(|kind| {
                        self.limit_one_step
                            .get(kind)
                            .copied()
                            .unwrap_or(self.limit_one_step_default)
                    })
                    .max()
                    .unwrap_or(self.limit_one_step_default);
                Some(worst.max(self.limit_zero_step))
            }
            2 => {
                let one_step_floor = self.gas_limit_addition(1, reachable_kinds)?;
                if reachable_kinds.is_empty() {
                    // unmeasured: falls back to dearest measured row (not measured yet)
                    return Some(
                        self.unmeasured_step_gas_limit
                            .max(one_step_floor),
                    );
                }
                let mut worst = 0u64;
                for &k1 in reachable_kinds {
                    for &k2 in reachable_kinds {
                        // unmeasured: falls back to dearest measured row (not measured yet)
                        let limit = self
                            .limit_two_step
                            .get(&(k1, k2))
                            .copied()
                            .unwrap_or(self.unmeasured_step_gas_limit);
                        worst = worst.max(limit);
                    }
                }
                Some(worst.max(one_step_floor))
            }
            _ => None,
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
    let op = StepOp::from_u8(op_raw)?;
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
    let status = StepStatus::from_u8(byte_at(word, STATUS_SHIFT))?;
    let step_count = byte_at(word, STEP_COUNT_SHIFT);
    let max_pool_steps = byte_at(word, MAX_POOL_STEPS_SHIFT);
    if step_count > MAX_STEPS || max_pool_steps > MAX_STEPS {
        return None;
    }
    let pool_path = PoolPath::from_u8(byte_at(word, POOL_PATH_SHIFT))?;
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
    word |= U256::from(StepStatus::CapabilityOnly.to_u8()) << STATUS_SHIFT;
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
    word |= U256::from(plan.status.to_u8()) << STATUS_SHIFT;
    word |= U256::from(plan.step_count()) << STEP_COUNT_SHIFT;
    word |= U256::from(plan.capability.max_pool_steps) << MAX_POOL_STEPS_SHIFT;
    word |= U256::from(plan.pool_path.to_u8()) << POOL_PATH_SHIFT;
    let pack_step = |step: Option<StepDesc>, shift: usize| -> U256 {
        match step {
            None => U256::from(STEP_EMPTY_WORD) << shift,
            Some(step) => {
                (U256::from(step.op.to_u8()) << (shift + STEP_OP_SHIFT)) |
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
                    kind: VenueKind::Unknown(17),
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
        let gas = CreditGas::measured();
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
        assert_eq!(gas.rung_gas(own_class, venus), Some(OWN_TOKENS_ROUTE_GAS));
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
        assert_eq!(gas.rung_gas(repay_class, venus), Some(VENUS_ONE_STEP_REPAY_FULL_AND_FREE_GAS));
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
        assert_eq!(gas.rung_gas(borrow_on_class, venus), Some(VENUS_ONE_STEP_BORROW_OWING_GAS));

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
        assert_eq!(gas.gas_limit_addition(1, venus), Some(GAS_LIMIT_ADDITION));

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
            assert_eq!(gas.rung_gas(cross_class, venus), Some(VENUS_TWO_STEP_CROSS_GAS));
            assert_eq!(gas.gas_limit_addition(2, venus), Some(VENUS_TWO_STEP_GAS_LIMIT));
        }
    }

    /// Every lender kind code `0..=255` maps to its exact [`VenueKind`] variant and round-trips.
    #[test]
    fn venue_kind_codes_cover_every_byte_value() {
        assert_eq!(VenueKind::from_u8(0), Some(VenueKind::MorphoBlue));
        assert_eq!(VenueKind::from_u8(1), Some(VenueKind::AaveV3));
        assert_eq!(VenueKind::from_u8(2), Some(VenueKind::VenusCore));
        assert_eq!(VenueKind::from_u8(3), Some(VenueKind::ListaMoolah));
        for code in 4u8..=254 {
            assert_eq!(VenueKind::from_u8(code), Some(VenueKind::Unknown(code)));
        }
        assert_eq!(VenueKind::from_u8(255), None);
        for code in 0u8..=254 {
            assert_eq!(
                VenueKind::from_u8(code)
                    .unwrap()
                    .to_u8(),
                code
            );
        }
    }

    /// Routed own-coins classes (`path 1` and `path 2`) share a window key whenever their
    /// resolved gas matches, and split when a per-kind `own_coins_after_lender_read` override
    /// assigns a different charge.
    #[test]
    fn window_key_groups_same_gas_routed_own_coins_and_respects_reachable_kinds() {
        let mut gas = CreditGas::measured();
        let morpho = &[VenueKind::MorphoBlue];
        assert_eq!(
            StepGasClass::OwnCoinsNoLenderRead.window_key(&gas, morpho),
            StepGasClass::OwnCoinsAfterLenderRead.window_key(&gas, morpho),
        );
        gas.own_coins_after_lender_read
            .insert(VenueKind::MorphoBlue, 250_000);
        assert_ne!(
            StepGasClass::OwnCoinsNoLenderRead.window_key(&gas, morpho),
            StepGasClass::OwnCoinsAfterLenderRead.window_key(&gas, morpho),
        );
        assert_eq!(
            StepGasClass::OwnCoinsAfterLenderRead.window_key(&gas, morpho),
            (1, 0, Some(250_000)),
        );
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
            for op1 in StepOp::ALL {
                for op2 in StepOp::ALL {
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

    /// Production `CreditGas::measured()` holds per-op 1-step rows for Morpho Blue, Aave V3, Venus
    /// Core and Lista, keeps today's `ROUTE_GAS` / `GAS_LIMIT_ADDITION` for unmeasured 1-step
    /// lenders, and charges unmeasured 2-step pairs the larger charge of their two steps, at the
    /// largest limit (`4,500,000`).
    #[test]
    fn measured_credit_gas_preserves_measured_rows_and_charges_unmeasured_pairs_their_dearer_step()
    {
        let gas = CreditGas::measured();

        assert_eq!(gas.rung_gas(StepGasClass::OwnCoinsCheapFill, &[]), Some(OWN_TOKENS_GAS));
        assert_eq!(
            gas.rung_gas(StepGasClass::OwnCoinsNoLenderRead, &[]),
            Some(OWN_TOKENS_ROUTE_GAS)
        );
        assert_eq!(
            gas.rung_gas(StepGasClass::OwnCoinsAfterLenderRead, &[VenueKind::MorphoBlue]),
            Some(OWN_TOKENS_ROUTE_GAS)
        );
        let expected_morpho = |op: StepOp| match op {
            StepOp::RepayPartial => 470_000,
            StepOp::RepayFullAndFree => 495_000,
            StepOp::FreeZeroDebtPledge => 420_000,
            StepOp::BorrowFirst => 535_000,
            StepOp::BorrowOwing => 545_000,
        };
        let expected_venus = |op: StepOp| match op {
            StepOp::RepayPartial => 1_240_000,
            StepOp::RepayFullAndFree => 1_300_000,
            StepOp::FreeZeroDebtPledge => 1_240_000,
            StepOp::BorrowFirst => 1_680_000,
            StepOp::BorrowOwing => 1_480_000,
        };
        let expected_lista = |op: StepOp| match op {
            StepOp::RepayPartial => 685_000,
            StepOp::RepayFullAndFree => 650_000,
            StepOp::FreeZeroDebtPledge => 630_000,
            StepOp::BorrowFirst => 755_000,
            StepOp::BorrowOwing => 705_000,
        };
        let expected_aave = |op: StepOp| match op {
            StepOp::RepayPartial | StepOp::RepayFullAndFree => 630_000,
            StepOp::FreeZeroDebtPledge => ROUTE_GAS,
            StepOp::BorrowFirst | StepOp::BorrowOwing => 670_000,
        };
        // Real BNB Chain least Venus 1-step loan row: 1,765,284 gas.
        let venus_real_chain_least_loan: u64 = 1_765_284;
        assert!(VENUS_ONE_STEP_BORROW_FIRST_GAS < venus_real_chain_least_loan);
        assert!(VENUS_ONE_STEP_BORROW_OWING_GAS < venus_real_chain_least_loan);
        for op in StepOp::ALL {
            assert_eq!(
                gas.rung_gas(
                    StepGasClass::OneStep(StepDesc {
                        op,
                        kind: VenueKind::MorphoBlue,
                        venue_id: 0
                    }),
                    &[VenueKind::MorphoBlue]
                ),
                Some(expected_morpho(op))
            );
            assert_eq!(
                gas.rung_gas(
                    StepGasClass::OneStep(StepDesc { op, kind: VenueKind::VenusCore, venue_id: 0 }),
                    &[VenueKind::VenusCore]
                ),
                Some(expected_venus(op))
            );
            for (kind, expected) in [
                (VenueKind::ListaMoolah, expected_lista(op)),
                (VenueKind::AaveV3, expected_aave(op)),
            ] {
                assert!(gas.has_measured_one_step(kind));
                assert_eq!(
                    gas.rung_gas(
                        StepGasClass::OneStep(StepDesc { op, kind, venue_id: 0 }),
                        &[kind]
                    ),
                    Some(expected),
                    "{kind:?} {op:?}"
                );
            }
            // Unmeasured 1-step lender kinds keep today's ROUTE_GAS (420,000), never None.
            for unmeasured_kind in [
                VenueKind::Unknown(4),
                VenueKind::Unknown(5),
                VenueKind::Unknown(6),
                VenueKind::Unknown(16),
                VenueKind::Unknown(23),
                VenueKind::Unknown(7),
                VenueKind::Unknown(99),
            ] {
                assert!(!gas.has_measured_one_step(unmeasured_kind));
                assert_eq!(
                    gas.rung_gas(
                        StepGasClass::OneStep(StepDesc { op, kind: unmeasured_kind, venue_id: 0 }),
                        &[unmeasured_kind]
                    ),
                    Some(ROUTE_GAS)
                );
            }
        }

        // One Venus crossing and twelve ordered Morpho rows.
        let venus_cross = (
            StepDesc { op: StepOp::RepayFullAndFree, kind: VenueKind::VenusCore, venue_id: 0 },
            StepDesc { op: StepOp::BorrowFirst, kind: VenueKind::VenusCore, venue_id: 0 },
        );
        assert_eq!(gas.two_step.len(), 13);
        assert_eq!(gas.limit_two_step.len(), 2);
        let cross_gas = gas
            .rung_gas(StepGasClass::TwoStep(venus_cross.0, venus_cross.1), &[VenueKind::VenusCore])
            .unwrap();
        let venus_limit = gas
            .gas_limit_addition(2, &[VenueKind::VenusCore])
            .unwrap();
        assert_eq!(cross_gas, VENUS_TWO_STEP_CROSS_GAS);
        assert_eq!(venus_limit, VENUS_TWO_STEP_GAS_LIMIT);
        // Lower-bound and gas-limit checks against measured BNB Chain Venus two-step crossing.
        assert_eq!(cross_gas, 2_410_000);
        assert!(cross_gas <= 2_414_970);
        assert!(cross_gas * 100 >= 2_414_970 * 98);
        assert_eq!(venus_limit, 4_500_000);
        // A crossing with interest to book, and what a late price source adds to one. The limit
        // holds their sum with a tenth to spare, for the calls a router adds around the door's.
        assert!(venus_limit * 10 >= (3_385_863 + 3_835_000 - 3_278_368) * 11);

        let all_sample_kinds = [
            VenueKind::MorphoBlue,
            VenueKind::AaveV3,
            VenueKind::VenusCore,
            VenueKind::ListaMoolah,
            VenueKind::Unknown(4),
            VenueKind::Unknown(5),
            VenueKind::Unknown(6),
            VenueKind::Unknown(16),
        ];
        let one_step = |op, kind| match kind {
            VenueKind::MorphoBlue => expected_morpho(op),
            VenueKind::AaveV3 => expected_aave(op),
            VenueKind::VenusCore => expected_venus(op),
            VenueKind::ListaMoolah => expected_lista(op),
            VenueKind::Unknown(_) => ROUTE_GAS,
        };
        for op1 in StepOp::ALL {
            for op2 in StepOp::ALL {
                for k1 in all_sample_kinds {
                    for k2 in all_sample_kinds {
                        let pair = (
                            StepDesc { op: op1, kind: k1, venue_id: 0 },
                            StepDesc { op: op2, kind: k2, venue_id: 0 },
                        );
                        let expected = if pair == venus_cross {
                            Some(VENUS_TWO_STEP_CROSS_GAS)
                        } else if k1 == VenueKind::MorphoBlue && k2 == VenueKind::MorphoBlue {
                            Some(match (op1.to_u8(), op2.to_u8()) {
                                (2, 1) => 645_000,
                                (2, 2) => 650_000,
                                (2, 3) => 610_000,
                                (3, 3) => 585_000,
                                (4, 4) | (5, 5) => 890_000,
                                (4, 5) => 915_000,
                                (5, 4) => 870_000,
                                (2, 4) => 760_000,
                                (3, 4) => 775_000,
                                (3, 5) => 785_000,
                                (2, 5) => 715_000,
                                _ => one_step(op1, k1).max(one_step(op2, k2)),
                            })
                        } else {
                            Some(one_step(op1, k1).max(one_step(op2, k2)))
                        };
                        assert_eq!(
                            gas.rung_gas(StepGasClass::TwoStep(pair.0, pair.1), &[k1, k2]),
                            expected,
                            "unexpected 2-step gas for {pair:?}"
                        );
                    }
                }
            }
        }
        // No measured pair costs less than the dearer of its steps alone.
        for (&(step1, step2), &charge) in &gas.two_step {
            assert!(one_step(step1.op, step1.kind).max(one_step(step2.op, step2.kind)) <= charge);
        }
        assert_eq!(gas.gas_limit_addition(0, &[]), Some(GAS_LIMIT_ADDITION));
        assert_eq!(gas.gas_limit_addition(1, &[VenueKind::MorphoBlue]), Some(GAS_LIMIT_ADDITION));
        assert_eq!(gas.gas_limit_addition(1, &[VenueKind::AaveV3]), Some(GAS_LIMIT_ADDITION));
        assert_eq!(gas.gas_limit_addition(1, &[VenueKind::VenusCore]), Some(GAS_LIMIT_ADDITION));
        assert_eq!(gas.gas_limit_addition(1, &[VenueKind::ListaMoolah]), Some(GAS_LIMIT_ADDITION));
        // Unmeasured 1-step lender kinds keep today's GAS_LIMIT_ADDITION (3,500,000).
        for unmeasured_kind in [
            VenueKind::Unknown(4),
            VenueKind::Unknown(5),
            VenueKind::Unknown(6),
            VenueKind::Unknown(16),
            VenueKind::Unknown(99),
        ] {
            assert_eq!(gas.gas_limit_addition(1, &[unmeasured_kind]), Some(GAS_LIMIT_ADDITION));
            assert_eq!(
                gas.gas_limit_addition(1, &[VenueKind::MorphoBlue, unmeasured_kind]),
                Some(GAS_LIMIT_ADDITION)
            );
        }
        // Measured 2-step limits: Venus -> 4,500,000, Morpho -> 3,500,000; every unmeasured 2-step
        // kind pair falls back to 4,500,000, never closing the pool.
        assert_eq!(
            gas.gas_limit_addition(2, &[VenueKind::VenusCore]),
            Some(VENUS_TWO_STEP_GAS_LIMIT)
        );
        assert_eq!(
            gas.gas_limit_addition(2, &[VenueKind::MorphoBlue]),
            Some(MORPHO_TWO_STEP_GAS_LIMIT)
        );
        assert_eq!(
            gas.gas_limit_addition(2, &[VenueKind::AaveV3]),
            Some(UNMEASURED_STEP_GAS_LIMIT)
        );
        assert_eq!(
            gas.gas_limit_addition(2, &[VenueKind::VenusCore, VenueKind::MorphoBlue]),
            Some(UNMEASURED_STEP_GAS_LIMIT)
        );
        assert_eq!(gas.gas_limit_addition(2, &[]), Some(UNMEASURED_STEP_GAS_LIMIT));
        // Only out-of-range `maxPoolSteps > 2` returns `None`.
        assert_eq!(gas.gas_limit_addition(3, &[VenueKind::VenusCore]), None);
    }

    /// `gas_limit_addition` stays at the worst reachable 2-step limit when `maxPoolSteps == 2`,
    /// falls back to the dearest measured limit (`4,500,000`) for any unmeasured kind or pair
    /// instead of closing the pool, and lowers only when `maxPoolSteps <= 1` on measured kinds.
    #[test]
    fn gas_limit_addition_is_escalation_safe_and_lowers_only_when_max_steps_at_most_one() {
        let mut gas = CreditGas::measured();
        gas.limit_one_step
            .insert(VenueKind::MorphoBlue, 1_500_000);
        gas.limit_one_step
            .insert(VenueKind::VenusCore, 3_500_000);
        gas.limit_zero_step = 500_000;
        gas.limit_two_step
            .insert((VenueKind::MorphoBlue, VenueKind::MorphoBlue), 2_200_000);
        gas.limit_two_step
            .insert((VenueKind::MorphoBlue, VenueKind::VenusCore), 4_500_000);
        gas.limit_two_step
            .insert((VenueKind::VenusCore, VenueKind::MorphoBlue), 4_500_000);
        gas.limit_two_step
            .insert((VenueKind::VenusCore, VenueKind::VenusCore), 4_500_000);

        assert_eq!(gas.gas_limit_addition(0, &[]), Some(500_000));
        assert_eq!(gas.gas_limit_addition(1, &[VenueKind::MorphoBlue]), Some(1_500_000));
        assert_eq!(gas.gas_limit_addition(2, &[VenueKind::MorphoBlue]), Some(2_200_000));
        assert_eq!(
            gas.gas_limit_addition(2, &[VenueKind::MorphoBlue, VenueKind::VenusCore]),
            Some(4_500_000)
        );
        // An unmeasured kind pair falls back to `UNMEASURED_STEP_GAS_LIMIT` (4,500,000).
        assert_eq!(
            gas.gas_limit_addition(2, &[VenueKind::MorphoBlue, VenueKind::AaveV3]),
            Some(UNMEASURED_STEP_GAS_LIMIT)
        );
        // An unmeasured 1-step lender kind keeps `limit_one_step_default` (3,500,000).
        assert_eq!(
            gas.gas_limit_addition(1, &[VenueKind::MorphoBlue, VenueKind::Unknown(4)]),
            Some(GAS_LIMIT_ADDITION)
        );
    }

    #[rstest]
    #[case(2, 1, 645_000)]
    #[case(2, 2, 650_000)]
    #[case(2, 3, 610_000)]
    #[case(3, 3, 585_000)]
    #[case(4, 4, 890_000)]
    #[case(5, 5, 890_000)]
    #[case(4, 5, 915_000)]
    #[case(5, 4, 870_000)]
    #[case(2, 4, 760_000)]
    #[case(3, 4, 775_000)]
    #[case(3, 5, 785_000)]
    #[case(2, 5, 715_000)]
    #[case(3, 1, 470_000)]
    #[case(3, 2, 495_000)]
    #[case(1, 1, 470_000)]
    #[case(1, 2, 495_000)]
    #[case(1, 3, 470_000)]
    #[case(1, 4, 535_000)]
    #[case(1, 5, 545_000)]
    fn ordered_morpho_steps(#[case] first: u8, #[case] second: u8, #[case] charge: u64) {
        let gas = CreditGas::measured();
        let morpho = &[VenueKind::MorphoBlue];
        let cross = first <= 3 && second >= 4;
        let step = |op, venue_id| {
            Some(StepDesc {
                op: StepOp::from_u8(op).unwrap(),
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
        let decoded = decode_plan(&ok_word(encode_plan(plan))).unwrap();
        let class = decoded
            .gas_class(FillPath::Route)
            .unwrap();
        let actual = gas.rung_gas(class, morpho).unwrap();
        assert_eq!(gas.gas_limit_addition(2, morpho), Some(3_500_000));
        plan.capability.multi_lender_pair = cross;
        plan.capability.two_way_cross = !cross;
        assert!(decode_plan(&ok_word(encode_plan(plan))).is_none());
        // Net charges exclude the transaction and route overhead. The passing limit
        // covers the whole transaction, including the higher of the two crossing limits.
        const OVERHEAD: u64 = 44_000;
        let measured = match (first, second) {
            (2, 4) => Some((816_128 - OVERHEAD, 931_296)),
            (4, 4) => Some((946_667 - OVERHEAD, 1_061_644)),
            (5, 5) => Some((944_832 - OVERHEAD, 1_059_465)),
            (2, 2) => Some((704_592 - OVERHEAD, 797_265)),
            _ => None,
        };
        if let Some((net, upper)) = measured {
            assert!(actual <= net, "{first} then {second}: charge {actual} above net gas {net}");
            assert!(actual * 100 >= net * 98);
            assert!(
                gas.gas_limit_addition(2, morpho)
                    .unwrap() >=
                    upper
            );
        }
        assert_eq!(actual, charge);
    }
}
