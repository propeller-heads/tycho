//! The Spark PSM3 state.
//!
//! # Pricing moment
//!
//! The PSM prices every leg with sUSDS at the oracle's conversion rate, which grows every second
//! between oracle updates. Like other states, the state prices at the timestamp of the execution
//! block that `apply_block` passes ([`BlockContext::timestamp`]). For a confirmed header that is
//! the decoder's projection: the header's timestamp plus the chain's `block_time_secs`, one second
//! on Base and Arbitrum. Most trades land a second before it: the next block keeps the observed
//! header's second in 80% of Base blocks (62719000-62720000) and 69% of Arbitrum blocks
//! (527849000-527850000).
//!
//! # Limits
//!
//! `get_limits` reports an input whose swap pays at most what the PSM can pay out of the token out,
//! and so does not revert, whether it lands at the projected timestamp or a second either side of
//! it. What the PSM can pay out is the custodian's balance of the token out, and for USDC while the
//! pocket is not the PSM, at most the pocket's allowance to the PSM too. The rate only rises
//! between oracle updates, so each limit is the exact bound on the input at the neighbouring
//! second whose rate pays the most for it:
//! - into sUSDS (USDC -> sUSDS, USDS -> sUSDS), where a lower rate pays more, one second before the
//!   projected timestamp: the observed header's second for a confirmed header. It is never taken
//!   before the oracle's `rho`, where the oracle reverts and which the state has already seen;
//! - out of sUSDS (sUSDS -> USDC, sUSDS -> USDS), where a higher rate pays more, one second after
//!   it. That limit is `ssr - 1` of the input below the bound at the projected timestamp, and gives
//!   up two seconds of rate growth, `2 * (ssr - 1)`, at the observed header's second, where most
//!   trades land;
//! - USDC <-> USDS does not use the rate: its limit is the exact bound.
//!
//! `get_amount_out` quotes at the projected timestamp, and refuses an input that would not settle
//! there or a second before it. Into sUSDS it thus refuses every input past the limit, which is the
//! exact boundary of its quotes; out of sUSDS it quotes up to the bound at the projected timestamp,
//! above the limit.
//!
//! # Known gaps
//!
//! The figures on block shares assume the trade lands in the block after the observed one; a
//! trade included later lands later still.
//! - The state cannot know which second a trade lands in. When it lands in the observed header's
//!   second (80% of Base blocks and 69% of Arbitrum blocks in the ranges of `# Pricing moment`),
//!   the rate is `ssr - 1` per second lower than the state prices at (1.18e-9 at the `ssr` both
//!   chains carry at Base 62720000 and Arbitrum 527850000; 2.0e-9 and 1.4e-9 in the Base test
//!   range). X -> sUSDS quotes then understate the output by up to that fraction, and sUSDS -> X
//!   quotes overstate it by as much.
//! - For the same reason every limit with sUSDS is conservative at the projected timestamp, and the
//!   sUSDS -> USDC and sUSDS -> USDS limits by two seconds of growth at the observed one (see `#
//!   Limits`).
//! - An out-of-sUSDS trade at the limit that lands two or more seconds after the projected
//!   timestamp, three after the observed header, pays more than the limit allows for and can
//!   revert. 2 of the Arbitrum blocks 527849000-527850000 came two seconds after their parent,
//!   within the limit; none of the Base ones did, though Base made 2-second blocks at its test
//!   range (28017700-28017950).
//! - An oracle update (`setSUSDSData`) can step the rate down, below the extrapolation the state
//!   prices at, so a trade at an into-sUSDS limit taken in the block before an update can pay more
//!   sUSDS than the PSM holds after it. USDS -> sUSDS at the limit of Arbitrum 525356441 pays 102
//!   wei over the balance at 525356442, an update in the same second whose rate is 1767 wei below
//!   the extrapolation. At the limit of Base 28017849 it pays 4.7 sUSDS over at 28017850, where an
//!   `ssr` cut put the rate 1.27e-7 below the extrapolation (1.2e-7 below block 28017849's rate).
//!   The state cannot see an update before its block.
//! - The pocket's allowance to the PSM comes from the indexer: an eth_call read in the block that
//!   moves the pocket, and otherwise the pocket's USDC approvals to the PSM and the PSM's spends.
//!   The indexer emits it with every move of the pocket, and a delta that moves the pocket to an
//!   external address without it fails. USDC's own controls (a blacklisted pocket, a paused USDC)
//!   are not modelled.
use std::{any::Any, collections::HashMap};

use alloy::primitives::{uint, Address, U256};
use num_bigint::BigUint;
use serde::{Deserialize, Serialize};
use tycho_common::{
    dto::ProtocolStateDelta,
    models::token::Token,
    simulation::{
        errors::{SimulationError, TransitionError},
        protocol_sim::{
            Balances, BlockContext, GetAmountOutResult, PoolSwap, ProtocolSim, QueryPoolSwapParams,
        },
    },
    Bytes,
};

use crate::{
    evm::{
        protocol::{
            safe_math::{safe_add_u256, safe_div_u256, safe_mul_u256, safe_sub_u256},
            u256_num::{biguint_to_uint, u256_to_biguint, u256_to_f64},
            utils::solidity_math::mul_div_rounding_up,
        },
        query_pool_swap::{
            is_within_tolerance, price_to_f64_with_decimals, tolerance_width, CheckedConstraint,
            ConstraintKind,
        },
    },
    protocol::errors::InvalidSnapshotError,
};

/// `SSROracleBase.RAY`: the scale of `ssr`, `chi` and the conversion rate.
const RAY: U256 = uint!(1_000_000_000_000_000_000_000_000_000_U256);

/// The state attribute holding the oracle's `ssr`.
pub(super) const SSR_ATTRIBUTE: &str = "ssr";
/// The state attribute holding the oracle's `chi`.
pub(super) const CHI_ATTRIBUTE: &str = "chi";
/// The state attribute holding the oracle's `rho`.
pub(super) const RHO_ATTRIBUTE: &str = "rho";
/// The state attribute holding the PSM's `pocket`.
pub(super) const POCKET_ATTRIBUTE: &str = "pocket";
/// The state attribute holding USDC `allowance(pocket, PSM)`, which the indexer sets to zero while
/// the pocket is the PSM.
pub(super) const USDC_POCKET_ALLOWANCE_ATTRIBUTE: &str = "usdc_pocket_allowance";

/// The component id of the PSM at `psm`: its lowercase 0x-prefixed address. The decoder accepts
/// only this form, and the component balances are keyed by it.
pub(super) fn component_id(psm: &Address) -> String {
    format!("{psm:#x}")
}

/// One of the PSM's three assets.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Asset {
    Usdc,
    Usds,
    Susds,
}

impl Asset {
    /// The three assets, in the component's token order.
    const ALL: [Self; 3] = [Self::Usdc, Self::Usds, Self::Susds];
}

/// One of the six directions the PSM swaps.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Direction {
    UsdcToUsds,
    UsdsToUsdc,
    UsdcToSusds,
    SusdsToUsdc,
    UsdsToSusds,
    SusdsToUsds,
}

impl Direction {
    const ALL: [Self; 6] = [
        Self::UsdcToUsds,
        Self::UsdsToUsdc,
        Self::UsdcToSusds,
        Self::SusdsToUsdc,
        Self::UsdsToSusds,
        Self::SusdsToUsds,
    ];

    /// The direction from `asset_in` to `asset_out`; `None` for an asset paired with itself.
    fn of(asset_in: Asset, asset_out: Asset) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|direction| direction.assets() == (asset_in, asset_out))
    }

    fn assets(self) -> (Asset, Asset) {
        match self {
            Self::UsdcToUsds => (Asset::Usdc, Asset::Usds),
            Self::UsdsToUsdc => (Asset::Usds, Asset::Usdc),
            Self::UsdcToSusds => (Asset::Usdc, Asset::Susds),
            Self::SusdsToUsdc => (Asset::Susds, Asset::Usdc),
            Self::UsdsToSusds => (Asset::Usds, Asset::Susds),
            Self::SusdsToUsds => (Asset::Susds, Asset::Usds),
        }
    }

    fn asset_out(self) -> Asset {
        self.assets().1
    }

    /// The gas charged for a routed `PSM3.swapExactIn` in this direction: the larger of the probe's
    /// figures and the largest swap observed on chain, plus 5%, rounded up to the next 100. The
    /// headroom keeps the figure above every swap observed; a fresh receiver (a zero balance of the
    /// token out) and accounts the transaction has not touched yet make real swaps cost more than
    /// the probe.
    ///
    /// The probe is `SparkPsm3Gas.t.sol` (crates/tycho-execution/contracts/test/protocols), on
    /// forks of Base (block 62711900) and Arbitrum (block 527845000). In the swap's own
    /// transaction, a probe contract holding 1000 units of the input reads the input token's
    /// balance of itself and the output token's balance of a receiver that already holds some, and
    /// approves the PSM for exactly the input, as a route does before the executor's call
    /// (`TransferManager._approveIfNeeded`). Its figure is the gas between `gasleft()` before and
    /// after the PSM call, so it includes the call's cold access to the PSM but not the approval,
    /// which the router's gas estimate charges separately.
    ///
    /// The observed swaps are the latest `swapExactIn` calls to each PSM, up to about 20 per
    /// direction, in Base blocks 61249311-64249310 and Arbitrum blocks 526844509-528844508: the gas
    /// of the PSM call frame (`debug_traceTransaction`, `callTracer`), plus 2,600 where the
    /// transaction had not called the PSM before. Per direction (probe Base / Arbitrum; observed
    /// maximum, its chain and transaction):
    /// - USDC -> USDS: 37,461 / 37,417; 60,416, Base
    ///   0x0f1050cf1af6f335fcae24712661ff5b4e2cc1be2cf1eb71542e471071bd963a.
    /// - USDS -> USDC: 39,283 / 39,235; 64,190, Arbitrum
    ///   0x295d9924a22c21af06f4555bc5b2fe87c18b462b06444d8a2ed2321a40bcbe2b.
    /// - USDC -> sUSDS: 47,250 / 47,988; 75,630, Arbitrum
    ///   0x3ff440be460f8ac623b9c8b08d6d56b8faae813783264af9b0ce5e8d2aa42753.
    /// - sUSDS -> USDC: 49,072 / 49,806; 88,273, Arbitrum
    ///   0xfdbd914eedfa3967fdc2c39536b3d3937957838424b839374c44a092a6dbfa3d.
    /// - USDS -> sUSDS: 43,058 / 43,780; 97,394, Arbitrum
    ///   0x12bd8c2247020bae9b4f36fe7e07691eab1241f04292f2aa7eba804dc81f7563.
    /// - sUSDS -> USDS: 43,117 / 43,839; 96,894, Arbitrum
    ///   0x0d85ba615886775a999be6345354141ddb52cf94334c6d2a76b69b05cf70a4f3.
    ///
    /// Those swaps all ran with the pocket the PSM. While the pocket is external, the PSM pays USDC
    /// with `transferFrom(pocket)`, which also reads and spends the pocket's allowance, and no
    /// such swap had run on chain up to Base block 73384132 and Arbitrum block 535399447: neither
    /// PSM emitted a `PocketSet` before them. Once one runs, measure it here. USDS -> USDC and
    /// sUSDS -> USDC then take the observed maximum plus the gas the external pocket adds, plus 5%,
    /// rounded up to the next 100. The cold probe (`SparkPsm3ColdGasProbe`, same file and forks)
    /// measures that increment: it moves the pocket out and approves it in an earlier transaction,
    /// then measures the swap as the first call of its transaction, with the PSM, the oracle, both
    /// tokens and every slot cold and a receiver holding no USDC (Base / Arbitrum; pocket the PSM,
    /// then external):
    /// - USDS -> USDC: 81,225 / 81,177, then 89,308 / 89,260.
    /// - sUSDS -> USDC: 91,014 / 91,748, then 99,097 / 99,831.
    ///
    /// The external pocket adds 8,083 gas in both directions on both chains, so:
    /// - USDS -> USDC: (64,190 + 8,083) * 1.05 = 75,886.65, charged 75,900.
    /// - sUSDS -> USDC: (88,273 + 8,083) * 1.05 = 101,173.8, charged 101,200.
    ///
    /// USDC paid in moves with `transferFrom(sender, pocket)` whatever the pocket, so the other
    /// directions do not depend on it.
    ///
    /// Update the figures with the probes' when the PSM, the oracle or a token changes, and
    /// re-sample the swaps.
    fn gas(self, usdc_custodian: UsdcCustodian) -> u64 {
        let external = matches!(usdc_custodian, UsdcCustodian::Pocket { .. });
        match self {
            Self::UsdcToUsds => 63_500,
            Self::UsdsToUsdc if external => 75_900,
            Self::UsdsToUsdc => 67_400,
            Self::UsdcToSusds => 79_500,
            Self::SusdsToUsdc if external => 101_200,
            Self::SusdsToUsdc => 92_700,
            Self::UsdsToSusds => 102_300,
            Self::SusdsToUsds => 101_800,
        }
    }
}

/// How the PSM converts one asset into another (`PSM3._getSwapQuote`), with the oracle's rate
/// (ray) where the conversion uses one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Conversion {
    /// USDC <-> USDS, `_convertOneToOne`.
    OneToOne,
    /// sUSDS -> USDC or USDS, `_convertFromSUsds`: a higher rate pays more.
    FromSusds(U256),
    /// USDC or USDS -> sUSDS, `_convertToSUsds`: a higher rate pays less.
    ToSusds(U256),
}

impl Conversion {
    /// The output per unit of input, in whole tokens: 1, the rate, or its inverse. It leaves out
    /// the PSM's rounding.
    fn price(self) -> Result<f64, SimulationError> {
        match self {
            Self::OneToOne => Ok(1.0),
            Self::FromSusds(rate) => Ok(u256_to_f64(rate)? / 1e27),
            Self::ToSusds(rate) => Ok(1.0 / (u256_to_f64(rate)? / 1e27)),
        }
    }
}

/// Which input [`SparkPsm3State::input_for`] finds for an output.
#[derive(Clone, Copy, Debug)]
enum InputBound {
    /// The largest input whose quote pays at most the output.
    LargestPayingAtMost,
    /// The smallest input whose quote pays at least the output.
    SmallestPayingAtLeast,
}

impl InputBound {
    /// The `x` this bound picks for one floor step `floor(x * a / b)` of the quote and the step's
    /// output `m`: `ceil((m + 1) * b / a) - 1` for the largest, `ceil(m * b / a)` for the
    /// smallest.
    fn invert_floor_step(self, m: U256, a: U256, b: U256) -> Result<U256, SimulationError> {
        match self {
            Self::LargestPayingAtMost => safe_sub_u256(
                mul_div_rounding_up(safe_add_u256(m, U256::from(1u8))?, b, a)?,
                U256::from(1u8),
            ),
            Self::SmallestPayingAtLeast => mul_div_rounding_up(m, b, a),
        }
    }
}

/// An asset's token, its precision and the balance its custodian holds (the pocket for USDC, the
/// PSM for USDS and sUSDS, `PSM3._getAssetCustodian`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "TokenBalance", into = "TokenBalance")]
struct Holding {
    token: Token,
    /// `10 ** decimals`, the asset's precision in `PSM3`.
    precision: U256,
    /// The custodian's balance of the token, which bounds every swap paying it out
    /// ([`SparkPsm3State::payout_bound`]).
    balance: U256,
}

/// The serialized form of a [`Holding`], whose precision follows from the token.
#[derive(Clone, Serialize, Deserialize)]
struct TokenBalance {
    token: Token,
    balance: U256,
}

impl TryFrom<TokenBalance> for Holding {
    type Error = String;

    /// Fails when `10 ** decimals` does not fit 256 bits.
    fn try_from(TokenBalance { token, balance }: TokenBalance) -> Result<Self, Self::Error> {
        let precision = U256::from(10u8)
            .checked_pow(U256::from(token.decimals))
            .ok_or_else(|| {
                format!("10^{} overflows 256 bits for token {}", token.decimals, token.address)
            })?;
        Ok(Self { token, precision, balance })
    }
}

impl From<Holding> for TokenBalance {
    fn from(Holding { token, precision: _, balance }: Holding) -> Self {
        Self { token, balance }
    }
}

/// The SSR oracle's `SUSDSData`: the savings rate per second (`ssr`, ray), the conversion rate at
/// `rho` (`chi`, ray) and the timestamp it was set at (`rho`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SusdsData {
    /// `uint96 ssr`.
    pub ssr: u128,
    /// `uint120 chi`.
    pub chi: u128,
    /// `uint40 rho`.
    pub rho: u64,
}

impl SusdsData {
    /// `SSROracleBase.getConversionRate(timestamp)`: `chi` at `rho`, else
    /// `_rpow(ssr, timestamp - rho) * chi / RAY`.
    ///
    /// # Errors
    /// A `RecoverableError` where the oracle reverts: a timestamp before `rho`, or an overflow,
    /// naming the step and the oracle data.
    fn conversion_rate(&self, timestamp: u64) -> Result<U256, SimulationError> {
        let chi = U256::from(self.chi);
        if timestamp == self.rho {
            return Ok(chi);
        }
        let Some(duration) = timestamp.checked_sub(self.rho) else {
            return Err(SimulationError::RecoverableError(format!(
                "SSROracleBase/invalid-timestamp: timestamp {timestamp} is before rho {}",
                self.rho
            )));
        };
        let overflow = |step: &str| {
            SimulationError::RecoverableError(format!(
                "the SSR oracle reverts: {step} overflows for ssr {}, chi {}, rho {} at timestamp \
                 {timestamp}",
                self.ssr, self.chi, self.rho
            ))
        };
        let grown = rpow(U256::from(self.ssr), duration).ok_or_else(|| overflow("rpow"))?;
        grown
            .checked_mul(chi)
            .map(|product| product / RAY)
            .ok_or_else(|| overflow("rate * chi"))
    }
}

/// `SSROracleBase._rpow` (from sDAI): `x^n` in ray, rounding each square and product half up.
/// `None` where the assembly reverts on an overflow.
fn rpow(mut x: U256, mut n: u64) -> Option<U256> {
    if x.is_zero() {
        return Some(if n == 0 { RAY } else { U256::ZERO });
    }
    let half = RAY / U256::from(2u8);
    let mut z = if n % 2 == 0 { RAY } else { x };
    n /= 2;
    while n != 0 {
        x = x.checked_mul(x)?.checked_add(half)? / RAY;
        if n % 2 == 1 {
            z = z.checked_mul(x)?.checked_add(half)? / RAY;
        }
        n /= 2;
    }
    Some(z)
}

/// What a snapshot's or a delta's attributes set: each field is the decoded attribute, or `None`
/// where the map does not carry it.
pub(super) struct AttributeValues {
    pub(super) ssr: Option<u128>,
    pub(super) chi: Option<u128>,
    pub(super) rho: Option<u64>,
    pub(super) pocket: Option<Address>,
    pub(super) usdc_pocket_allowance: Option<U256>,
}

impl AttributeValues {
    /// Decodes the five attributes the state reads from `attributes`: `ssr` and `chi` as unsigned
    /// big-endian integers of at most 16 significant bytes, `rho` of at most 8,
    /// `usdc_pocket_allowance` of at most 32, and `pocket` as exactly 20 bytes. Ignores every other
    /// attribute. Fails, naming the attribute, on a value of another width.
    pub(super) fn decode(attributes: &HashMap<String, Bytes>) -> Result<Self, String> {
        fn uint<T: TryFrom<Bytes, Error = tycho_common::hex_bytes::IntegerFromBytesError>>(
            attributes: &HashMap<String, Bytes>,
            name: &str,
        ) -> Result<Option<T>, String> {
            attributes
                .get(name)
                .map(|value| {
                    T::try_from(value.clone()).map_err(|e| format!("attribute {name}: {e}"))
                })
                .transpose()
        }
        let pocket = attributes
            .get(POCKET_ATTRIBUTE)
            .map(|value| {
                Address::try_from(value.as_ref()).map_err(|_wrong_length| {
                    format!(
                        "attribute {POCKET_ATTRIBUTE}: {value} is {} bytes, not 20",
                        value.len()
                    )
                })
            })
            .transpose()?;
        let usdc_pocket_allowance = attributes
            .get(USDC_POCKET_ALLOWANCE_ATTRIBUTE)
            .map(|value| {
                U256::try_from_be_slice(value).ok_or_else(|| {
                    format!(
                        "attribute {USDC_POCKET_ALLOWANCE_ATTRIBUTE}: {value} does not fit 256 bits"
                    )
                })
            })
            .transpose()?;
        Ok(Self {
            ssr: uint(attributes, SSR_ATTRIBUTE)?,
            chi: uint(attributes, CHI_ATTRIBUTE)?,
            rho: uint(attributes, RHO_ATTRIBUTE)?,
            pocket,
            usdc_pocket_allowance,
        })
    }
}

/// Decodes a component balance: an unsigned big-endian integer of at most 32 bytes.
pub(super) fn decode_balance(token: &Bytes, balance: &Bytes) -> Result<U256, String> {
    U256::try_from_be_slice(balance)
        .ok_or_else(|| format!("balance {balance} of token {token} does not fit 256 bits"))
}

/// State of a Spark PSM3 component: USDC, USDS and sUSDS swapped feelessly at the SSR oracle's
/// rate (`PSM3._getSwapQuote`).
///
/// USDC and USDS trade 1:1 after decimal rescaling. Legs with sUSDS trade at the oracle's
/// conversion rate. The oracle extrapolates that rate from its `SUSDSData` to the block
/// timestamp, and the state prices at the execution block's (see the module documentation).
/// What the PSM can pay out of the token out bounds every direction (see the module
/// documentation, `# Limits`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SparkPsm3State {
    /// The PSM's address, from which the component id derives ([`component_id`]).
    psm: Address,
    /// `PSM3.pocket`, the custodian of the USDC, and how the PSM pays USDC out of it.
    usdc_custodian: UsdcCustodian,
    usdc: Holding,
    usds: Holding,
    susds: Holding,
    oracle: SusdsData,
    /// Unix timestamp the state prices at: the decoded block's, then that of each execution block
    /// `apply_block` passes. The rate grows every second, so this tracks the chain head.
    timestamp: u64,
}

/// The custodian of the PSM's USDC, `PSM3.pocket`, and how the PSM pays USDC out of it
/// (`PSM3._pushAsset`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
enum UsdcCustodian {
    /// The pocket is the PSM, which pays USDC with `transfer`.
    Psm,
    /// The pocket is `address`, from which the PSM pays USDC with `transferFrom(pocket,
    /// receiver)`. FiatToken refuses a payout past `allowance`, USDC `allowance(pocket, PSM)`, and
    /// spends it by each payout.
    Pocket { address: Address, allowance: U256 },
}

impl UsdcCustodian {
    /// The custodian of the PSM at `psm` whose pocket is `pocket`, with `allowance` the pocket's
    /// allowance to the PSM, which means nothing while the pocket is the PSM.
    fn new(psm: Address, pocket: Address, allowance: U256) -> Self {
        if pocket == psm {
            Self::Psm
        } else {
            Self::Pocket { address: pocket, allowance }
        }
    }

    /// The custodian after a delta that carries `pocket` and `allowance` where they changed.
    ///
    /// # Errors
    /// A `MissingAttribute` when the delta moves the pocket to an address other than the PSM and
    /// the current pocket without its allowance. The indexer emits the allowance with every move
    /// of the pocket, changed or not.
    fn after_delta(
        self,
        psm: Address,
        pocket: Option<Address>,
        allowance: Option<U256>,
    ) -> Result<Self, TransitionError> {
        let current = match self {
            Self::Psm => psm,
            Self::Pocket { address, allowance: _ } => address,
        };
        let pocket = pocket.unwrap_or(current);
        if pocket == psm {
            return Ok(Self::Psm);
        }
        let allowance = match (allowance, self) {
            (Some(allowance), _) => allowance,
            (None, Self::Pocket { address: _, allowance }) if pocket == current => allowance,
            (None, _) => {
                return Err(TransitionError::MissingAttribute(format!(
                    "the pocket moves to {pocket} without attribute \
                     {USDC_POCKET_ALLOWANCE_ATTRIBUTE}"
                )))
            }
        };
        Ok(Self::Pocket { address: pocket, allowance })
    }

    /// The allowance that bounds a USDC payout: the pocket's while it is not the PSM, `None`
    /// while the PSM pays USDC itself.
    fn allowance(self) -> Option<U256> {
        match self {
            Self::Psm => None,
            Self::Pocket { address: _, allowance } => Some(allowance),
        }
    }

    /// Spends `amount` of the pocket's allowance, as a USDC payout of `amount` does.
    fn spend(&mut self, amount: U256) -> Result<(), SimulationError> {
        if let Self::Pocket { address: _, allowance } = self {
            *allowance = safe_sub_u256(*allowance, amount)?;
        }
        Ok(())
    }
}

/// A PSM's three tokens by role, each with the balance its custodian holds.
#[derive(Clone, Debug)]
pub struct PsmHoldings {
    /// USDC and the pocket's balance of it. While the pocket is not the PSM, the indexer reports
    /// min(pocket balance, allowance), which the state bounds by the allowance again, to the same
    /// value.
    pub usdc: (Token, U256),
    /// USDS and the PSM's balance of it.
    pub usds: (Token, U256),
    /// sUSDS and the PSM's balance of it.
    pub susds: (Token, U256),
}

impl SparkPsm3State {
    /// Builds the state of the PSM at `psm` from its tokens and their custodians' balances.
    /// `usdc_pocket_allowance` is USDC `allowance(pocket, PSM)`, which the state ignores while
    /// `pocket` is `psm`. `timestamp` is the timestamp of the block the state is decoded at, which
    /// it prices at until `apply_block` passes another.
    ///
    /// # Errors
    /// `InvalidSnapshotError::ValueError` when a token's `10 ** decimals` does not fit 256 bits.
    pub fn try_new(
        psm: Address,
        pocket: Address,
        usdc_pocket_allowance: U256,
        holdings: PsmHoldings,
        oracle: SusdsData,
        timestamp: u64,
    ) -> Result<Self, InvalidSnapshotError> {
        let holding = |(token, balance)| {
            Holding::try_from(TokenBalance { token, balance })
                .map_err(InvalidSnapshotError::ValueError)
        };
        Ok(Self {
            psm,
            usdc_custodian: UsdcCustodian::new(psm, pocket, usdc_pocket_allowance),
            usdc: holding(holdings.usdc)?,
            usds: holding(holdings.usds)?,
            susds: holding(holdings.susds)?,
            oracle,
            timestamp,
        })
    }

    fn holding(&self, asset: Asset) -> &Holding {
        match asset {
            Asset::Usdc => &self.usdc,
            Asset::Usds => &self.usds,
            Asset::Susds => &self.susds,
        }
    }

    fn holding_mut(&mut self, asset: Asset) -> &mut Holding {
        match asset {
            Asset::Usdc => &mut self.usdc,
            Asset::Usds => &mut self.usds,
            Asset::Susds => &mut self.susds,
        }
    }

    fn asset(&self, address: &Bytes) -> Option<Asset> {
        Asset::ALL
            .into_iter()
            .find(|asset| self.holding(*asset).token.address == *address)
    }

    /// The direction of a swap from `token_in` to `token_out`.
    ///
    /// # Errors
    /// `InvalidInput`, as the PSM reverts with `PSM3/invalid-asset`, for a token the PSM does not
    /// hold or the same token on both sides.
    fn direction(&self, token_in: &Bytes, token_out: &Bytes) -> Result<Direction, SimulationError> {
        let invalid = |message: String| SimulationError::InvalidInput(message, None);
        let asset_in = self
            .asset(token_in)
            .ok_or_else(|| invalid(format!("the PSM does not hold token {token_in}")))?;
        let asset_out = self
            .asset(token_out)
            .ok_or_else(|| invalid(format!("the PSM does not hold token {token_out}")))?;
        Direction::of(asset_in, asset_out)
            .ok_or_else(|| invalid(format!("token in and token out are both {token_in}")))
    }

    /// The most the PSM can pay out of `asset_out`: the custodian's balance, and for USDC while
    /// the pocket is not the PSM, at most the pocket's allowance to the PSM too. The PSM then pays
    /// USDC with `transferFrom(pocket, receiver)` (`PSM3.sol` L420-426), which USDC's FiatToken
    /// refuses past the allowance.
    fn payout_bound(&self, asset_out: Asset) -> U256 {
        let balance = self.holding(asset_out).balance;
        match (asset_out, self.usdc_custodian.allowance()) {
            (Asset::Usdc, Some(allowance)) => balance.min(allowance),
            (Asset::Usdc, None) | (Asset::Usds | Asset::Susds, _) => balance,
        }
    }

    /// The conversion of `direction` at the state's timestamp.
    fn conversion(&self, direction: Direction) -> Result<Conversion, SimulationError> {
        self.conversion_at(direction, self.timestamp)
    }

    /// The conversion of `direction` at `timestamp`, reading the oracle only for a leg with sUSDS.
    ///
    /// # Errors
    /// A `RecoverableError` when the oracle reverts, or when its rate is zero, which it is while
    /// `chi` is zero, as before the first `setSUSDSData`: `_convertToSUsds` then divides by zero
    /// and reverts.
    fn conversion_at(
        &self,
        direction: Direction,
        timestamp: u64,
    ) -> Result<Conversion, SimulationError> {
        let rate = || {
            let rate = self.oracle.conversion_rate(timestamp)?;
            if rate.is_zero() {
                return Err(SimulationError::RecoverableError(format!(
                    "the SSR oracle's conversion rate is zero at timestamp {timestamp}"
                )));
            }
            Ok(rate)
        };
        Ok(match direction {
            Direction::UsdcToUsds | Direction::UsdsToUsdc => Conversion::OneToOne,
            Direction::SusdsToUsdc | Direction::SusdsToUsds => Conversion::FromSusds(rate()?),
            Direction::UsdcToSusds | Direction::UsdsToSusds => Conversion::ToSusds(rate()?),
        })
    }

    /// The limit of `direction` (see `# Limits` in the module documentation) and its conversion at
    /// the state's timestamp. The limit is the bound on the input at the neighbouring second whose
    /// rate pays more: into sUSDS the second before the state's timestamp, but not before the
    /// oracle's `rho`; out of sUSDS the second after it.
    ///
    /// # Errors
    /// A `FatalError` for a timestamp with no previous second, `0`, into sUSDS, or with no next
    /// second, `u64::MAX`, out of sUSDS; the errors of [`Self::conversion_at`].
    fn limit(&self, direction: Direction) -> Result<(U256, Conversion), SimulationError> {
        let current = self.conversion(direction)?;
        Ok((self.limit_from(direction, current)?, current))
    }

    /// The limit of `direction`, whose conversion at the state's timestamp is `current`, as
    /// [`Self::limit`] gives it.
    fn limit_from(
        &self,
        direction: Direction,
        current: Conversion,
    ) -> Result<U256, SimulationError> {
        let no_second = |which: &str| {
            SimulationError::FatalError(format!(
                "timestamp {} has no {which} second",
                self.timestamp
            ))
        };
        let worst = match current {
            Conversion::ToSusds(_) => {
                let previous_second = self
                    .timestamp
                    .checked_sub(1)
                    .ok_or_else(|| no_second("previous"))?;
                // The oracle reverts before `rho`, and the state has seen the update at `rho`.
                self.conversion_at(direction, previous_second.max(self.oracle.rho))?
            }
            Conversion::FromSusds(_) => {
                let next_second = self
                    .timestamp
                    .checked_add(1)
                    .ok_or_else(|| no_second("next"))?;
                self.conversion_at(direction, next_second)?
            }
            Conversion::OneToOne => current,
        };
        self.payout_bound_in(direction, worst)
    }

    /// The largest input whose quote at `conversion` pays at most [`Self::payout_bound`] of the
    /// token out. Past it the payout reverts.
    fn payout_bound_in(
        &self,
        direction: Direction,
        conversion: Conversion,
    ) -> Result<U256, SimulationError> {
        let payout_bound = self.payout_bound(direction.asset_out());
        self.input_for(direction, conversion, payout_bound, InputBound::LargestPayingAtMost)
    }

    /// `PSM3.previewSwapExactIn`: `_getSwapQuote(asset_in, asset_out, amount_in, false)` at
    /// `conversion`, each division flooring from left to right.
    fn quote(
        &self,
        direction: Direction,
        conversion: Conversion,
        amount_in: U256,
    ) -> Result<U256, SimulationError> {
        let (asset_in, asset_out) = direction.assets();
        let precision_in = self.holding(asset_in).precision;
        let precision_out = self.holding(asset_out).precision;
        // Each leg scales by its rate, then by the precisions.
        let scaled = match conversion {
            // `_convertOneToOne`: amount * convertAssetPrecision / assetPrecision.
            Conversion::OneToOne => amount_in,
            // `_convertFromSUsds`: amount * rate / 1e27 * assetPrecision / susdsPrecision.
            Conversion::FromSusds(rate) => safe_mul_u256(amount_in, rate)? / RAY,
            // `_convertToSUsds`: amount * 1e27 / rate * susdsPrecision / assetPrecision.
            Conversion::ToSusds(rate) => safe_div_u256(safe_mul_u256(amount_in, RAY)?, rate)?,
        };
        safe_div_u256(safe_mul_u256(scaled, precision_out)?, precision_in)
    }

    /// The input `bound` picks for `amount_out` at `conversion`: each floor step of
    /// [`Self::quote`] inverted by [`InputBound::invert_floor_step`], from the output back.
    fn input_for(
        &self,
        direction: Direction,
        conversion: Conversion,
        amount_out: U256,
        bound: InputBound,
    ) -> Result<U256, SimulationError> {
        let (asset_in, asset_out) = direction.assets();
        let precision_in = self.holding(asset_in).precision;
        let precision_out = self.holding(asset_out).precision;
        let scaled = bound.invert_floor_step(amount_out, precision_out, precision_in)?;
        match conversion {
            Conversion::OneToOne => Ok(scaled),
            Conversion::FromSusds(rate) => bound.invert_floor_step(scaled, rate, RAY),
            Conversion::ToSusds(rate) => bound.invert_floor_step(scaled, RAY, rate),
        }
    }

    /// The state after a swap of `amount_in` paying `amount_out` in `direction`. A USDC payout
    /// while the pocket is not the PSM also spends the pocket's allowance, as FiatToken's
    /// `transferFrom` does. While the pocket is not the PSM, the USDC balance is the indexer's
    /// min(pocket balance, allowance): a payout lowers both by the same amount, as on chain, and
    /// USDC paid in can lift the balance above the allowance, where the payout bound still caps it
    /// at min(pocket balance, allowance).
    fn after_swap(
        &self,
        direction: Direction,
        amount_in: U256,
        amount_out: U256,
    ) -> Result<Self, SimulationError> {
        let (asset_in, asset_out) = direction.assets();
        let mut next = self.clone();
        let paid_in = next.holding_mut(asset_in);
        paid_in.balance = safe_add_u256(paid_in.balance, amount_in)?;
        let paid_out = next.holding_mut(asset_out);
        paid_out.balance = safe_sub_u256(paid_out.balance, amount_out)?;
        if asset_out == Asset::Usdc {
            next.usdc_custodian.spend(amount_out)?;
        }
        Ok(next)
    }

    /// The largest trade within the constraint's bounds: `get_limits`' input capped at
    /// `max_amount_in`, its output, and the conversion it is quoted at. `None` when the cap is
    /// below `min_amount_in` or the output is zero.
    fn full_fill(
        &self,
        direction: Direction,
        constraint: &CheckedConstraint,
    ) -> Result<Option<(U256, U256, Conversion)>, SimulationError> {
        let (limit, conversion) = self.limit(direction)?;
        let Some(amount_in) = constraint.capped_amount_in(u256_to_biguint(limit)) else {
            return Ok(None);
        };
        let amount_in = biguint_to_uint(&amount_in)?;
        let amount_out = self.quote(direction, conversion, amount_in)?;
        Ok((!amount_out.is_zero()).then_some((amount_in, amount_out, conversion)))
    }

    /// `TradeLimitPrice`: the largest trade within the constraint's bounds whose average price
    /// meets its limit, as described on [`ProtocolSim::query_pool_swap`].
    fn trade_at_limit_price(
        &self,
        direction: Direction,
        constraint: &CheckedConstraint,
    ) -> Result<Option<(U256, U256)>, SimulationError> {
        let Some((_, amount_out, conversion)) = self.full_fill(direction, constraint)? else {
            return Ok(None);
        };
        // The smallest input paying `amount_out` gives the best average price for it.
        let smallest_amount_in =
            self.input_for(direction, conversion, amount_out, InputBound::SmallestPayingAtLeast)?;
        let amount_in = constraint.raised_to_min_amount_in(u256_to_biguint(smallest_amount_in));
        if !constraint.is_met_by(&amount_in, &u256_to_biguint(amount_out)) {
            return Ok(None);
        }
        Ok(Some((biguint_to_uint(&amount_in)?, amount_out)))
    }
}

#[typetag::serde]
impl ProtocolSim for SparkPsm3State {
    /// The PSM charges no fee.
    fn fee(&self) -> f64 {
        0.0
    }

    /// The price of one `base` in `quote`: 1 between USDC and USDS, and the oracle's rate for
    /// sUSDS. It leaves out the PSM's rounding.
    ///
    /// # Errors
    /// `InvalidInput` for a token the PSM does not hold or the same token twice, and a
    /// `RecoverableError` when the oracle reverts or its rate is zero.
    fn spot_price(&self, base: &Token, quote: &Token) -> Result<f64, SimulationError> {
        // The price of `base` in `quote` is the output of selling `base` for `quote`.
        let direction = self.direction(&base.address, &quote.address)?;
        self.conversion(direction)?.price()
    }

    /// The output `PSM3.swapExactIn` pays for `amount_in` at the state's timestamp, with the
    /// state after the swap.
    ///
    /// # Errors
    /// `InvalidInput` for a token the PSM does not hold, the same token twice or a zero input; a
    /// `RecoverableError` for an input paying more than the PSM can pay out of the token out at the
    /// state's timestamp or a second before it (into sUSDS, past the limit), an oracle revert or a
    /// zero rate; a `FatalError` into sUSDS at a timestamp of `0`.
    fn get_amount_out(
        &self,
        amount_in: BigUint,
        token_in: &Token,
        token_out: &Token,
    ) -> Result<GetAmountOutResult, SimulationError> {
        let direction = self.direction(&token_in.address, &token_out.address)?;
        if amount_in == BigUint::ZERO {
            return Err(SimulationError::InvalidInput(
                "PSM3/invalid-amountIn: amount in is zero".to_string(),
                None,
            ));
        }
        let conversion = self.conversion(direction)?;
        // The largest input that settles both at the state's timestamp and a second before it,
        // where most trades land: into sUSDS, where the earlier second pays more, the limit.
        let max_amount_in = match conversion {
            Conversion::ToSusds(_) => self.limit_from(direction, conversion)?,
            Conversion::OneToOne | Conversion::FromSusds(_) => {
                self.payout_bound_in(direction, conversion)?
            }
        };
        if amount_in > u256_to_biguint(max_amount_in) {
            return Err(SimulationError::RecoverableError(format!(
                "amount in {amount_in} exceeds {max_amount_in}, the largest input paying at most \
                 {} {}, what the PSM can pay out, at the state's timestamp and a second before it",
                self.payout_bound(direction.asset_out()),
                token_out.symbol,
            )));
        }
        let amount_in = biguint_to_uint(&amount_in)?;
        // An input whose output rounds to zero executes on chain without reverting, paying
        // nothing.
        let amount_out = self.quote(direction, conversion, amount_in)?;
        Ok(GetAmountOutResult {
            amount: u256_to_biguint(amount_out),
            gas: BigUint::from(direction.gas(self.usdc_custodian)),
            new_state: Box::new(self.after_swap(direction, amount_in, amount_out)?),
        })
    }

    /// The limit of the direction (see `# Limits` in the module documentation) and what the PSM can
    /// pay out of the token out.
    ///
    /// That bound is an upper bound on the output, which the limit input may fall short of by
    /// dust. The PSM floors each output, so no input pays exactly the bound when the output is
    /// quantised (USDC -> sUSDS pays multiples of 1e12 wei). With sUSDS, the limit is priced a
    /// second either side of the state's timestamp, so the state's own quote at the limit falls
    /// short of the bound by up to `ssr - 1` of the output. The bound is what limits the venue; the
    /// dust below it is not reachable capacity.
    ///
    /// # Errors
    /// `InvalidInput` for a token the PSM does not hold or the same token twice; a
    /// `RecoverableError` when the oracle reverts or its rate is zero; a `FatalError` when the
    /// state's timestamp leaves no neighbouring second to price the limit at: `0` into sUSDS,
    /// `u64::MAX` out of it.
    fn get_limits(
        &self,
        sell_token: Bytes,
        buy_token: Bytes,
    ) -> Result<(BigUint, BigUint), SimulationError> {
        let direction = self.direction(&sell_token, &buy_token)?;
        let (limit, _) = self.limit(direction)?;
        Ok((u256_to_biguint(limit), u256_to_biguint(self.payout_bound(direction.asset_out()))))
    }

    /// Applies the oracle's `ssr`, `chi` and `rho`, the `pocket`, the `usdc_pocket_allowance` and
    /// the component balances that `delta` and `balances` carry, all or none. Ignores every other
    /// attribute.
    ///
    /// # Errors
    /// A `DecodeError` for a value of the wrong width. A `MissingAttribute` for a delta that moves
    /// the pocket to an address other than the PSM and the current pocket without its
    /// `usdc_pocket_allowance`.
    fn delta_transition(
        &mut self,
        delta: ProtocolStateDelta,
        _tokens: &HashMap<Bytes, Token>,
        balances: &Balances,
    ) -> Result<(), TransitionError> {
        let values = AttributeValues::decode(&delta.updated_attributes)
            .map_err(TransitionError::DecodeError)?;
        let mut new_balances = Vec::new();
        // Keyed by this state's own id: the decoder sends a block that changes only balances with
        // `ProtocolStateDelta::default()`, whose `component_id` is empty.
        if let Some(component_balances) = balances
            .component_balances
            .get(&component_id(&self.psm))
        {
            for asset in Asset::ALL {
                let token = &self.holding(asset).token.address;
                if let Some(balance) = component_balances.get(token) {
                    let balance =
                        decode_balance(token, balance).map_err(TransitionError::DecodeError)?;
                    new_balances.push((asset, balance));
                }
            }
        }

        let AttributeValues { ssr, chi, rho, pocket, usdc_pocket_allowance } = values;
        let usdc_custodian =
            self.usdc_custodian
                .after_delta(self.psm, pocket, usdc_pocket_allowance)?;
        self.oracle.ssr = ssr.unwrap_or(self.oracle.ssr);
        self.oracle.chi = chi.unwrap_or(self.oracle.chi);
        self.oracle.rho = rho.unwrap_or(self.oracle.rho);
        self.usdc_custodian = usdc_custodian;
        for (asset, balance) in new_balances {
            self.holding_mut(asset).balance = balance;
        }
        Ok(())
    }

    /// The swap that meets `params`' constraint, in closed form: the PSM's price does not move with
    /// the trade's size, apart from rounding.
    ///
    /// - `TradeLimitPrice` returns the largest output the bounds allow, all or nothing:
    ///   `get_limits`' input capped at `max_amount_in` gives the output, and the swap is the
    ///   smallest input that pays it, raised to `min_amount_in`. It is a zero-amount swap when the
    ///   direction has no capacity, the cap is below `min_amount_in`, the output is zero, or that
    ///   input's average price, compared in integers, misses the limit. `tolerance` only loosens
    ///   the limit, so this function does not read it.
    /// - `PoolTargetPrice` compares the target with the price of `token_in` in `token_out`, which a
    ///   swap cannot move, within `tolerance` above the target (a 1e-12 band at tolerance 0, as the
    ///   generic search uses). A target within that band gives a zero-amount swap. A target below
    ///   it is met by every tradable amount, so the swap is the full fill: `get_limits`' input
    ///   capped at `max_amount_in`, a zero-amount swap when that is below `min_amount_in` or pays
    ///   nothing. A target above the price errors.
    ///
    /// # Errors
    /// For either kind, `InvalidInput`, naming the cause, for a zero price, a negative or
    /// non-finite tolerance, `min_amount_in` above `max_amount_in`, a token the PSM does not hold
    /// or the same token twice; a `RecoverableError` when the oracle's rate cannot be computed.
    ///
    /// - `TradeLimitPrice`: a `FatalError` when the state's timestamp leaves no neighbouring second
    ///   to price the limit at, and the arithmetic errors of the quote.
    /// - `PoolTargetPrice`: the errors of converting the target price, `InvalidInput` for a target
    ///   above the pool's price, and for a target below it the errors `TradeLimitPrice` has.
    fn query_pool_swap(&self, params: &QueryPoolSwapParams) -> Result<PoolSwap, SimulationError> {
        let token_in = params.token_in();
        let token_out = params.token_out();
        let constraint = CheckedConstraint::try_new(params.swap_constraint())?;
        let direction = self.direction(&token_in.address, &token_out.address)?;
        let zero_swap = || PoolSwap::new(BigUint::ZERO, BigUint::ZERO, self.clone_box(), None);
        match constraint.kind() {
            ConstraintKind::TradeLimitPrice => {
                let Some((amount_in, amount_out)) =
                    self.trade_at_limit_price(direction, &constraint)?
                else {
                    return Ok(zero_swap());
                };
                Ok(PoolSwap::new(
                    u256_to_biguint(amount_in),
                    u256_to_biguint(amount_out),
                    Box::new(self.after_swap(direction, amount_in, amount_out)?),
                    None,
                ))
            }
            ConstraintKind::PoolTargetPrice => {
                let target = price_to_f64_with_decimals(
                    constraint.price(),
                    token_in.decimals,
                    token_out.decimals,
                )?;
                let pool_price = self.conversion(direction)?.price()?;
                if pool_price < target {
                    return Err(SimulationError::InvalidInput(
                        format!("price {pool_price} is below target {target}, and a swap cannot move it"),
                        None,
                    ));
                }
                if is_within_tolerance(pool_price, target, tolerance_width(constraint.tolerance()))
                {
                    return Ok(zero_swap());
                }
                let Some((amount_in, amount_out, _)) = self.full_fill(direction, &constraint)?
                else {
                    return Ok(zero_swap());
                };
                Ok(PoolSwap::new(
                    u256_to_biguint(amount_in),
                    u256_to_biguint(amount_out),
                    Box::new(self.after_swap(direction, amount_in, amount_out)?),
                    None,
                ))
            }
        }
    }

    fn clone_box(&self) -> Box<dyn ProtocolSim> {
        Box::new(self.clone())
    }

    fn as_any(&self) -> &dyn Any {
        self
    }

    fn as_any_mut(&mut self) -> &mut dyn Any {
        self
    }

    fn eq(&self, other: &dyn ProtocolSim) -> bool {
        other.as_any().downcast_ref::<Self>() == Some(self)
    }

    /// Moves the state to the execution block's timestamp, for a confirmed header the decoder's
    /// projection (see the module documentation). Returns whether the conversion rate changed,
    /// which it does every second while `ssr` is above one ray.
    fn apply_block(&mut self, block: &BlockContext) -> bool {
        let timestamp = block.timestamp();
        if timestamp == self.timestamp {
            return false;
        }
        let before = self
            .oracle
            .conversion_rate(self.timestamp)
            .ok();
        self.timestamp = timestamp;
        before !=
            self.oracle
                .conversion_rate(timestamp)
                .ok()
    }
}

#[cfg(test)]
mod tests {
    use std::{collections::HashSet, str::FromStr};

    use num_traits::FromPrimitive;
    use rstest::rstest;
    use tycho_common::{
        models::Chain,
        simulation::protocol_sim::{Price, SwapConstraint},
    };

    use super::*;
    use crate::evm::protocol::spark_psm3::test_fixtures::{
        token, tokens, Deployment, ARB_PSM, BASE_PSM, BASE_USDC, BASE_USDS, EXTERNAL_POCKET,
    };

    fn to_u256(value: &BigUint) -> U256 {
        biguint_to_uint(value).unwrap()
    }

    /// `getSUSDSData()` at Base blocks 28017700-28017849, before the update at 28017850.
    const BASE_BEFORE_SSR_UPDATE: SusdsData = SusdsData {
        ssr: 1_000_000_001_996_917_783_620_820_123,
        chi: 1_044_355_266_539_765_343_073_421_532,
        rho: 1_742_558_975,
    };
    /// `getSUSDSData()` at Base blocks 28017850-28017950, set by the update at 28017850.
    const BASE_AFTER_SSR_UPDATE: SusdsData = SusdsData {
        ssr: 1_000_000_001_395_766_281_313_196_627,
        chi: 1_044_909_862_541_734_816_608_955_747,
        rho: 1_742_824_835,
    };
    /// `getSUSDSData()` at Base blocks 62710284-62720000.
    const BASE_PIN: SusdsData = SusdsData {
        ssr: 1_000_000_001_182_641_576_793_209_935,
        chi: 1_116_776_733_559_197_774_125_837_753,
        rho: 1_795_011_779,
    };
    /// The timestamp of Base block 62720000.
    const BASE_PIN_TS: u64 = 1_795_734_375;
    /// `BASE_PIN`'s conversion rate at `BASE_PIN_TS` in whole tokens (ray / 1e27):
    /// `getConversionRate()` at Base 62720000 is 1117731507670253161161207825.
    const BASE_PIN_RATE: f64 = 1.117_731_507_670_253_2;
    /// `getSUSDSData()` at Arbitrum blocks 525335273-525356441, before the update at 525356442.
    const ARB_BEFORE_UPDATE: SusdsData = SusdsData {
        ssr: 1_000_000_001_182_641_576_793_209_935,
        chi: 1_115_187_691_523_774_432_554_099_870,
        rho: 1_793_807_783,
    };
    /// `getSUSDSData()` at Arbitrum blocks 525356442-527850000.
    const ARB_PIN: SusdsData = SusdsData {
        ssr: 1_000_000_001_182_641_576_793_209_935,
        chi: 1_116_779_998_449_556_315_506_492_963,
        rho: 1_795_014_251,
    };
    /// The timestamp of Arbitrum block 527850000.
    const ARB_PIN_TS: u64 = 1_795_734_274;

    fn u(value: &str) -> U256 {
        U256::from_str(value).unwrap()
    }

    /// A state of `deployment`'s PSM, priced at `timestamp`, holding `[usdc, usds, susds]`.
    fn psm_state(
        deployment: Deployment,
        oracle: SusdsData,
        timestamp: u64,
        balances: [U256; 3],
    ) -> SparkPsm3State {
        let psm = match deployment {
            Deployment::Base => BASE_PSM,
            Deployment::Arbitrum => ARB_PSM,
        };
        let psm = Address::from_str(psm).unwrap();
        SparkPsm3State::try_new(
            psm,
            psm,
            U256::ZERO,
            holdings(tokens(deployment), balances),
            oracle,
            timestamp,
        )
        .unwrap()
    }

    /// Each token with its balance.
    fn holdings(tokens: [Token; 3], balances: [U256; 3]) -> PsmHoldings {
        let [usdc, usds, susds] = tokens;
        let [usdc_balance, usds_balance, susds_balance] = balances;
        PsmHoldings {
            usdc: (usdc, usdc_balance),
            usds: (usds, usds_balance),
            susds: (susds, susds_balance),
        }
    }

    /// Balances large enough that no golden vector reaches a limit.
    fn deep() -> [U256; 3] {
        [U256::from(10u128.pow(30)); 3]
    }

    /// The tokens of `pair_name`, e.g. `"USDC->sUSDS"`.
    fn pair(state: &SparkPsm3State, pair_name: &str) -> (Token, Token) {
        let find = |symbol: &str| {
            [&state.usdc, &state.usds, &state.susds]
                .into_iter()
                .find(|holding| holding.token.symbol == symbol)
                .unwrap()
                .token
                .clone()
        };
        let (token_in, token_out) = pair_name.split_once("->").unwrap();
        (find(token_in), find(token_out))
    }

    fn direction_of(state: &SparkPsm3State, pair_name: &str) -> Direction {
        let (token_in, token_out) = pair(state, pair_name);
        state
            .direction(&token_in.address, &token_out.address)
            .unwrap()
    }

    fn amount_out(
        state: &SparkPsm3State,
        pair_name: &str,
        amount_in: U256,
    ) -> Result<U256, SimulationError> {
        let (token_in, token_out) = pair(state, pair_name);
        state
            .get_amount_out(u256_to_biguint(amount_in), &token_in, &token_out)
            .and_then(|result| biguint_to_uint(&result.amount))
    }

    /// `getConversionRate()` at the pinned blocks.
    #[rstest]
    #[case::base_62720000(BASE_PIN, BASE_PIN_TS, "1117731507670253161161207825")]
    #[case::arbitrum_527850000(ARB_PIN, ARB_PIN_TS, "1117731374160810194823489671")]
    // Base 28017950, 412 s after the update's `rho`.
    #[case::base_28017950(BASE_AFTER_SSR_UPDATE, 1_742_825_247, "1044910463423287864143308438")]
    // At `rho` the rate is `chi`.
    #[case::at_rho(BASE_PIN, BASE_PIN.rho, "1116776733559197774125837753")]
    fn test_conversion_rate_matches_the_oracle(
        #[case] oracle: SusdsData,
        #[case] timestamp: u64,
        #[case] expected: &str,
    ) {
        assert_eq!(
            oracle
                .conversion_rate(timestamp)
                .unwrap(),
            u(expected)
        );
    }

    #[test]
    fn test_conversion_rate_before_rho_reverts() {
        let err = BASE_PIN
            .conversion_rate(BASE_PIN.rho - 1)
            .unwrap_err();
        assert!(
            matches!(err, SimulationError::RecoverableError(ref m) if m.contains("invalid-timestamp"))
        );
    }

    #[rstest]
    // The largest `ssr` squares past 256 bits in the second step of `_rpow`.
    #[case::rpow(SusdsData { ssr: u128::MAX, chi: 1, rho: 0 }, 4, "rpow")]
    // `_rpow(2 rays, 48)` is 2^48 rays, about 2^138; times a `chi` of 2^119 it passes 2^256.
    #[case::rate_times_chi(SusdsData { ssr: 2 * 10u128.pow(27), chi: 1 << 119, rho: 0 }, 48, "rate * chi")]
    fn test_conversion_rate_overflow_reverts(
        #[case] oracle: SusdsData,
        #[case] timestamp: u64,
        #[case] step: &str,
    ) {
        let err = oracle
            .conversion_rate(timestamp)
            .unwrap_err();
        assert!(
            matches!(err, SimulationError::RecoverableError(ref m) if m.contains(step)),
            "{err:?}"
        );
    }

    /// Swap events (`amountIn` -> `amountOut`) and `getSUSDSData()` at their blocks, priced at the
    /// block's timestamp.
    #[rstest]
    // Base test range 28017700-28017950, before the update at 28017850.
    #[case::base_susds_to_usdc(
        Deployment::Base,
        "sUSDS->USDC",
        BASE_BEFORE_SSR_UPDATE,
        1_742_824_761,
        "4971935000000000000",
        "5195223"
    )] // 28017707 0xc68723d9caa08cc34de3b7d81b69e680f287b1b025800d2aa1cf01898ff441d0
    #[case::base_susds_to_usds(
        Deployment::Base,
        "sUSDS->USDS",
        BASE_BEFORE_SSR_UPDATE,
        1_742_824_791,
        "5445038573036089179074",
        "5689574006974655681680"
    )] // 28017722 0x4a4c9093dc9ebb07d6fe4f9c366634f4d20d8faa9e912e4111c2e3bfc684582e
    #[case::base_usds_to_usdc(
        Deployment::Base,
        "USDS->USDC",
        BASE_BEFORE_SSR_UPDATE,
        1_742_824_817,
        "19800000000000000000",
        "19800000"
    )] // 28017735 0x97acb27fce37dbb54eb8c4047cb88e8f1f76f329f087a860852a9f755a3af72b
    #[case::base_usdc_to_usds(
        Deployment::Base,
        "USDC->USDS",
        BASE_BEFORE_SSR_UPDATE,
        1_742_824_833,
        "312055432",
        "312055432000000000000"
    )] // 28017743 0x1eb840eb6f55877f6d6e4ad93d9e5fffaae0621892d0495b5135d970475868e7
    #[case::base_usds_to_susds(
        Deployment::Base,
        "USDS->sUSDS",
        BASE_BEFORE_SSR_UPDATE,
        1_742_824_855,
        "5194546420807252128",
        "4971286423414477284"
    )] // 28017754 0x46c76dfe938a69c5e4146eaadea2ef5c5747bf5d5e7c47018f559d453bb056d4
    #[case::base_usdc_to_susds(
        Deployment::Base,
        "USDC->sUSDS",
        BASE_BEFORE_SSR_UPDATE,
        1_742_824_857,
        "20821848",
        "19926931000000000000"
    )]
    // 28017755 0xcc2f713b9a9f1bb575406af3922517f6158007f80125c26cfe9865c971b3cf58
    // Base, from the update at 28017850 on (a new `ssr`).
    #[case::base_usdc_to_susds_after_update(
        Deployment::Base,
        "USDC->sUSDS",
        BASE_AFTER_SSR_UPDATE,
        1_742_825_047,
        "20200000",
        "19331805000000000000"
    )] // 28017850 0x3ce2fa9112cda1d18a3017c2bc0f5ae04113d24353f7c23333fd56846aefe4a7
    #[case::base_susds_to_usdc_after_update(
        Deployment::Base,
        "sUSDS->USDC",
        BASE_AFTER_SSR_UPDATE,
        1_742_825_101,
        "28710677000000000000",
        "30000080"
    )] // 28017877 0x7d6bff53ebf34c880325ec88072478b0283585bc554b76475f559787d0afe17b
    #[case::base_susds_to_usds_after_update(
        Deployment::Base,
        "sUSDS->USDS",
        BASE_AFTER_SSR_UPDATE,
        1_742_825_181,
        "5742120000000000000",
        "6000000717508591140"
    )]
    // 28017917 0xc9abcaae47fcb2a42d983a4066bc8af8472708586acf59dcdf816eccd7e4c2fa
    // Base, blocks 62710284-62710730.
    #[case::base_62710284_usds_to_usdc(
        Deployment::Base,
        "USDS->USDC",
        BASE_PIN,
        1_795_732_432,
        "582941700000000000000",
        "582941700"
    )] // 0x76c1fd1779bbfd864640808288102799ba9bcfb2a6901b9a98aac0f84443e80b
    #[case::base_62710404_usdc_to_susds(
        Deployment::Base,
        "USDC->sUSDS",
        BASE_PIN,
        1_795_732_456,
        "1350864900",
        "1208580018000000000000"
    )] // 0xe0b0384986a18ad902abae91441ca4c87685d119632a9a10b7a9b658f022969b
    #[case::base_62710730_susds_to_usdc(
        Deployment::Base,
        "sUSDS->USDC",
        BASE_PIN,
        1_795_732_521,
        "1208580018000000000000",
        "1350865003"
    )]
    // 0xdbd35b77274faf95fcd5fc5e488bc6aa0c37d8d34056d8ddd2bae917a57c19f7
    // Arbitrum test range 525335273-525361768, before and after the update at 525356442.
    #[case::arbitrum_usds_to_usdc(
        Deployment::Arbitrum,
        "USDS->USDC",
        ARB_BEFORE_UPDATE,
        1_795_008_867,
        "252500000000000000",
        "252500"
    )] // 525335273 0x8a2bbfb97b6242ca6455d78eb3d0d3ca56b5a90366864749630629282f4c560b
    #[case::arbitrum_usdc_to_usds(
        Deployment::Arbitrum,
        "USDC->USDS",
        ARB_BEFORE_UPDATE,
        1_795_008_911,
        "252500",
        "252500000000000000"
    )] // 525335435 0x34547f63ea51250cf9a6e173921eb1aad6df565f70c9c385ab70aa6e13b03eef
    #[case::arbitrum_susds_to_usdc_after_update(
        Deployment::Arbitrum,
        "sUSDS->USDC",
        ARB_PIN,
        1_795_014_965,
        "26862922608000000000000",
        "30000000000"
    )] // 525357215 0xa0c97bb98677b10d510d411ed03a63a0a9b8d9f3a14a883a9320e65a3892772b
    #[case::arbitrum_usdc_to_susds_after_update(
        Deployment::Arbitrum,
        "USDC->sUSDS",
        ARB_PIN,
        1_795_016_230,
        "2052227061",
        "1837624474000000000000"
    )] // 525361768 0xda513cd76a2c3d91935712e362d359b1273756d54cd21ce38aa88e6f06e2b7c7
    fn test_quotes_match_executed_swaps(
        #[case] deployment: Deployment,
        #[case] pair_name: &str,
        #[case] oracle: SusdsData,
        #[case] timestamp: u64,
        #[case] amount_in: &str,
        #[case] expected_out: &str,
    ) {
        let state = psm_state(deployment, oracle, timestamp, deep());
        assert_eq!(amount_out(&state, pair_name, u(amount_in)).unwrap(), u(expected_out));
    }

    /// The custodian balances at Base 62720000 and Arbitrum 527850000 (`[USDC, USDS, sUSDS]`).
    fn pinned(deployment: Deployment) -> SparkPsm3State {
        match deployment {
            Deployment::Base => psm_state(
                deployment,
                BASE_PIN,
                BASE_PIN_TS,
                [u("999981318284"), u("1397174881735284781209700"), u("3626009143756592620727718")],
            ),
            Deployment::Arbitrum => psm_state(
                deployment,
                ARB_PIN,
                ARB_PIN_TS,
                [u("9999595653470"), u("24451428933244431261850"), u("72215124873980773557486661")],
            ),
        }
    }

    /// The custodian's exact bound and the `get_limits` input at the pinned blocks, every value
    /// `previewSwapExactIn` at Base 62720000, 62719996 (a second earlier) and 62720005 (a second
    /// later) or Arbitrum 527850000, 527849996 and 527850002:
    /// - `exact_in` is the exact bound at the state's timestamp: it pays `out_at_exact`, within the
    ///   balance, and one unit more pays `out_past_exact`, above it;
    /// - `limit` is `get_limits`' input and what it pays at the state's timestamp, given only with
    ///   sUSDS, where it is the exact bound a second earlier (into sUSDS) or later (out of sUSDS);
    ///   elsewhere it is `exact_in`;
    /// - `out_at_worst` is what the limit pays at that second, within the balance.
    ///
    /// With sUSDS one unit past the limit still pays at most the balance at the state's timestamp,
    /// but not at that second. Into sUSDS `get_amount_out` refuses it; out of sUSDS it quotes it.
    #[rstest]
    #[case::base_usdc_to_usds(
        Deployment::Base,
        "USDC->USDS",
        "1397174881735",
        "1397174881735000000000000",
        "1397174881736000000000000",
        None,
        "1397174881735000000000000"
    )]
    #[case::base_usds_to_usdc(
        Deployment::Base,
        "USDS->USDC",
        "999981318284999999999999",
        "999981318284",
        "999981318285",
        None,
        "999981318284"
    )]
    #[case::base_usdc_to_susds(
        Deployment::Base,
        "USDC->sUSDS",
        "4052904667077",
        "3626009143756000000000000",
        "3626009143757000000000000",
        Some(("4052904662284", "3626009139468000000000000")),
        "3626009143756000000000000"
    )]
    #[case::base_susds_to_usdc(
        Deployment::Base,
        "sUSDS->USDC",
        "894652527393912244233951",
        "999981318284",
        "999981318285",
        Some(("894652526335858969806082", "999981317102")),
        "999981318284"
    )]
    #[case::base_usds_to_susds(
        Deployment::Base,
        "USDS->sUSDS",
        "4052904667077180002153373",
        "3626009143756592620727718",
        "3626009143756592620727719",
        Some(("4052904662284046441757216", "3626009139468323454560309")),
        "3626009143756592620727718"
    )]
    #[case::base_susds_to_usds(
        Deployment::Base,
        "sUSDS->USDS",
        "1250009391474961826492030",
        "1397174881735284781209700",
        "1397174881735284781209701",
        Some(("1250009389996648750500075", "1397174880082927677972562")),
        "1397174881735284781209700"
    )]
    #[case::arbitrum_usdc_to_usds(
        Deployment::Arbitrum,
        "USDC->USDS",
        "24451428933",
        "24451428933000000000000",
        "24451428934000000000000",
        None,
        "24451428933000000000000"
    )]
    #[case::arbitrum_usds_to_usdc(
        Deployment::Arbitrum,
        "USDS->USDC",
        "9999595653470999999999999",
        "9999595653470",
        "9999595653471",
        None,
        "9999595653470"
    )]
    #[case::arbitrum_usdc_to_susds(
        Deployment::Arbitrum,
        "USDC->sUSDS",
        "80717110760589",
        "72215124873980000000000000",
        "72215124873981000000000000",
        Some(("80717110665129", "72215124788575000000000000")),
        "72215124873980000000000000"
    )]
    #[case::arbitrum_susds_to_usdc(
        Deployment::Arbitrum,
        "sUSDS->USDC",
        "8946331725705266507293880",
        "9999595653470",
        "9999595653471",
        Some(("8946331715124962661203391", "9999595641645")),
        "9999595653470"
    )]
    #[case::arbitrum_usds_to_susds(
        Deployment::Arbitrum,
        "USDS->sUSDS",
        "80717110760589035178179917",
        "72215124873980773557486661",
        "72215124873980773557486662",
        Some(("80717110665129624146978996", "72215124788576164509206524")),
        "72215124873980773557486661"
    )]
    #[case::arbitrum_susds_to_usds(
        Deployment::Arbitrum,
        "sUSDS->USDS",
        "21875943986633193001355",
        "24451428933244431261849",
        "24451428933244431261851",
        Some(("21875943960761792141760", "24451428904327154827589")),
        "24451428933244431261850"
    )]
    fn test_limits_are_exact_bounds_that_hold_a_second_either_side(
        #[case] deployment: Deployment,
        #[case] pair_name: &str,
        #[case] exact_in: &str,
        #[case] out_at_exact: &str,
        #[case] out_past_exact: &str,
        #[case] limit: Option<(&str, &str)>,
        #[case] out_at_worst: &str,
    ) {
        let state = pinned(deployment);
        let earlier = a_second_earlier(&state);
        let later = a_second_later(&state);
        let (token_in, token_out) = pair(&state, pair_name);
        let direction = direction_of(&state, pair_name);
        let conversion = state.conversion(direction).unwrap();
        let balance_out = state
            .holding(direction.asset_out())
            .balance;
        let refused = |result: Result<U256, SimulationError>| {
            matches!(result, Err(SimulationError::RecoverableError(_)))
        };

        let exact_in = u(exact_in);
        assert_eq!(
            state
                .payout_bound_in(direction, conversion)
                .unwrap(),
            exact_in
        );
        assert_eq!(
            state
                .quote(direction, conversion, exact_in)
                .unwrap(),
            u(out_at_exact)
        );
        let past_exact = exact_in + U256::from(1u8);
        assert_eq!(
            state
                .quote(direction, conversion, past_exact)
                .unwrap(),
            u(out_past_exact)
        );
        assert!(u(out_at_exact) <= balance_out && u(out_past_exact) > balance_out);
        assert!(refused(amount_out(&state, pair_name, past_exact)), "{pair_name}");

        let (limit, out_now) = limit
            .map_or_else(|| (exact_in, u(out_at_exact)), |(limit, out_now)| (u(limit), u(out_now)));
        let (reported, reported_out) = state
            .get_limits(token_in.address, token_out.address)
            .unwrap();
        assert_eq!((to_u256(&reported), to_u256(&reported_out)), (limit, balance_out));
        assert_eq!(amount_out(&state, pair_name, limit).unwrap(), out_now);
        // What the PSM pays at `at`'s second, which `get_amount_out` there may refuse.
        let pays = |at: &SparkPsm3State, amount_in: U256| {
            at.quote(direction, at.conversion(direction).unwrap(), amount_in)
                .unwrap()
        };
        let worst = match conversion {
            Conversion::ToSusds(_) => &earlier,
            Conversion::FromSusds(_) => &later,
            Conversion::OneToOne => &state,
        };
        assert_eq!(pays(worst, limit), u(out_at_worst));
        assert!(out_now <= balance_out && u(out_at_worst) <= balance_out);
        for at in [&earlier, &later] {
            assert!(pays(at, limit) <= balance_out, "{pair_name}");
        }
        let past = limit + U256::from(1u8);
        assert!(pays(worst, past) > balance_out, "{pair_name}");
        match conversion {
            // `get_amount_out` refuses past the limit, which pays more than the PSM holds a
            // second earlier, though not at the state's timestamp.
            Conversion::ToSusds(_) => {
                assert!(pays(&state, past) <= balance_out, "{pair_name}");
                assert!(refused(amount_out(&state, pair_name, past)), "{pair_name}");
            }
            // One unit past the limit still quotes, within the balance at the state's
            // timestamp (`under_cap`), but not a second later.
            Conversion::FromSusds(_) => {
                assert!(amount_out(&state, pair_name, past).unwrap() <= balance_out, "{pair_name}");
                assert!(refused(amount_out(&later, pair_name, past)), "{pair_name}");
            }
            Conversion::OneToOne => {
                assert!(refused(amount_out(&state, pair_name, past)), "{pair_name}")
            }
        }
    }

    /// The state one second after `state`, as the decoder projects the next confirmed block.
    fn a_second_later(state: &SparkPsm3State) -> SparkPsm3State {
        at_timestamp(state, state.timestamp + 1)
    }

    /// The state one second before `state`, but not before the oracle's `rho`: where a trade
    /// lands in the observed header's second, and where an into-sUSDS limit is priced.
    fn a_second_earlier(state: &SparkPsm3State) -> SparkPsm3State {
        at_timestamp(state, (state.timestamp - 1).max(state.oracle.rho))
    }

    fn at_timestamp(state: &SparkPsm3State, timestamp: u64) -> SparkPsm3State {
        let mut moved = state.clone();
        moved.apply_block(&BlockContext::new(1, timestamp));
        moved
    }

    /// SplitMix64, for reproducible random states.
    struct SplitMix(u64);

    impl SplitMix {
        fn next(&mut self) -> u64 {
            self.0 = self
                .0
                .wrapping_add(0x9E37_79B9_7F4A_7C15);
            let mut z = self.0;
            z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
            z ^ (z >> 31)
        }

        /// A value of up to `bits` bits, often small, so tiny balances are covered too.
        fn below_bits(&mut self, bits: u32) -> U256 {
            let bits = usize::try_from(self.next() % u64::from(bits + 1)).unwrap();
            let mut value = U256::from(self.next()) << 64 | U256::from(self.next());
            value = value << 64 | U256::from(self.next());
            value & ((U256::from(1u8) << bits) - U256::from(1u8))
        }

        fn below(&mut self, bound: u128) -> u128 {
            (u128::from(self.next()) << 64 | u128::from(self.next())) % bound
        }
    }

    /// For random oracle data, timestamps, balances and, in half the states, an external pocket
    /// with a random allowance, in every direction: the quote at the exact bound pays at most what
    /// the PSM can pay out, the quote one unit past it pays more, `get_amount_out` agrees on both
    /// sides, and the smallest input paying the at-bound output pays exactly it. `get_limits`
    /// reports that payout bound and the exact bound on the input at the neighbouring second whose
    /// rate pays the most, whose quote pays at most the payout bound at the state's timestamp and
    /// a second either side of it.
    #[test]
    fn test_limits_bound_quotes_exactly_on_random_states() {
        let mut rng = SplitMix(7);
        let pair_names = [
            "USDC->USDS",
            "USDS->USDC",
            "USDC->sUSDS",
            "sUSDS->USDC",
            "USDS->sUSDS",
            "sUSDS->USDS",
        ];
        for _ in 0..2_000 {
            // `ssr` from one ray up to 1e-7 per second above it; `chi` from 1 to 2 rays.
            let ssr = 10u128.pow(27) + rng.below(100_000_000_000_000_000_000);
            let chi = 10u128.pow(27) + rng.below(10u128.pow(27));
            let rho = 1_700_000_000 + rng.next() % 100_000_000;
            let elapsed = rng.next() % 3_000_000;
            let balances = [rng.below_bits(48), rng.below_bits(90), rng.below_bits(90)];
            let mut state =
                psm_state(Deployment::Base, SusdsData { ssr, chi, rho }, rho + elapsed, balances);
            if rng.next() % 2 == 0 {
                state.usdc_custodian = UsdcCustodian::Pocket {
                    address: Address::from_str(EXTERNAL_POCKET).unwrap(),
                    allowance: rng.below_bits(48),
                };
            }
            let earlier = a_second_earlier(&state);
            let later = a_second_later(&state);
            for pair_name in pair_names {
                let (token_in, token_out) = pair(&state, pair_name);
                let (limit, max_out) = state
                    .get_limits(token_in.address, token_out.address)
                    .unwrap();
                let limit = to_u256(&limit);
                let max_out = to_u256(&max_out);
                let direction = direction_of(&state, pair_name);
                let asset_out = direction.asset_out();
                let balance_out = state.holding(asset_out).balance;
                assert_eq!(
                    max_out,
                    match (asset_out, state.usdc_custodian) {
                        (Asset::Usdc, UsdcCustodian::Pocket { allowance, .. }) =>
                            balance_out.min(allowance),
                        _ => balance_out,
                    },
                    "{pair_name}"
                );
                let conversion = state.conversion(direction).unwrap();
                let max_in = state
                    .payout_bound_in(direction, conversion)
                    .unwrap();
                // The limit is the exact bound at the neighbouring second whose rate pays the
                // most: the quote there pays at most the balance, and one unit more pays past it.
                let exact_at = match conversion {
                    Conversion::ToSusds(_) => &earlier,
                    Conversion::FromSusds(_) => &later,
                    Conversion::OneToOne => &state,
                };
                let exact_conversion = exact_at.conversion(direction).unwrap();
                assert!(
                    exact_at
                        .quote(direction, exact_conversion, limit + U256::from(1u8))
                        .unwrap() >
                        max_out,
                    "{pair_name}"
                );
                for at in [&earlier, &state, &later] {
                    let conversion = at.conversion(direction).unwrap();
                    assert!(
                        at.quote(direction, conversion, limit)
                            .unwrap() <=
                            max_out,
                        "{pair_name}"
                    );
                }
                let past = max_in + U256::from(1u8);
                let out_at_max = state
                    .quote(direction, conversion, max_in)
                    .unwrap();
                assert!(out_at_max <= max_out, "{pair_name} {state:?}");
                assert!(
                    state
                        .quote(direction, conversion, past)
                        .unwrap() >
                        max_out,
                    "{pair_name}"
                );
                // `get_amount_out` quotes up to the bound at the state's timestamp, but into sUSDS
                // only up to the limit.
                let max_quoted =
                    if matches!(conversion, Conversion::ToSusds(_)) { limit } else { max_in };
                if !max_quoted.is_zero() {
                    assert!(amount_out(&state, pair_name, max_quoted).is_ok(), "{pair_name}");
                }
                let past_quoted = max_quoted + U256::from(1u8);
                assert!(amount_out(&state, pair_name, past_quoted).is_err(), "{pair_name}");
                let min_in = state
                    .input_for(direction, conversion, out_at_max, InputBound::SmallestPayingAtLeast)
                    .unwrap();
                assert_eq!(
                    state
                        .quote(direction, conversion, min_in)
                        .unwrap(),
                    out_at_max
                );
                if !min_in.is_zero() {
                    let below = state
                        .quote(direction, conversion, min_in - U256::from(1u8))
                        .unwrap();
                    assert!(below < out_at_max, "{pair_name} {state:?}");
                }
            }
        }
    }

    #[test]
    fn test_usdc_to_susds_pays_whole_multiples_of_1e12() {
        let state = pinned(Deployment::Base);
        let outputs: HashSet<U256> = (1_000_000u64..1_000_100)
            .map(|amount| amount_out(&state, "USDC->sUSDS", U256::from(amount)).unwrap())
            .collect();
        for out in &outputs {
            assert_eq!(*out % U256::from(10u64.pow(12)), U256::ZERO);
        }
        // `previewSwapExactIn` of 1 USDC and of 1.000099 USDC at Base 62720000.
        assert_eq!(
            amount_out(&state, "USDC->sUSDS", U256::from(1_000_000u64)).unwrap(),
            u("894669000000000000")
        );
        assert_eq!(
            amount_out(&state, "USDC->sUSDS", U256::from(1_000_099u64)).unwrap(),
            u("894757000000000000")
        );
    }

    #[rstest]
    #[case::usds_below_one_usdc_wei("USDS->USDC", "999999999999")]
    #[case::one_susds_wei_to_usdc("sUSDS->USDC", "1")]
    fn test_an_input_whose_output_rounds_to_zero_quotes_zero(
        #[case] pair_name: &str,
        #[case] amount_in: &str,
    ) {
        let state = pinned(Deployment::Base);
        let (token_in, token_out) = pair(&state, pair_name);
        let result = state
            .get_amount_out(u256_to_biguint(u(amount_in)), &token_in, &token_out)
            .unwrap();
        assert_eq!(result.amount, BigUint::ZERO);
        // The PSM still takes the input.
        let new_state = result
            .new_state
            .as_any()
            .downcast_ref::<SparkPsm3State>()
            .unwrap();
        let asset_in = state.asset(&token_in.address).unwrap();
        assert_eq!(
            new_state.holding(asset_in).balance,
            state.holding(asset_in).balance + u(amount_in)
        );
    }

    #[test]
    fn test_a_zero_input_is_refused() {
        let state = pinned(Deployment::Base);
        let (token_in, token_out) = pair(&state, "USDC->USDS");
        let err = state
            .get_amount_out(BigUint::ZERO, &token_in, &token_out)
            .unwrap_err();
        assert!(matches!(err, SimulationError::InvalidInput(..)));
    }

    #[test]
    fn test_a_swap_moves_both_balances() {
        let state = pinned(Deployment::Base);
        let (token_in, token_out) = pair(&state, "USDC->sUSDS");
        let result = state
            .get_amount_out(BigUint::from(1_350_864_900u64), &token_in, &token_out)
            .unwrap();
        let new_state = result
            .new_state
            .as_any()
            .downcast_ref::<SparkPsm3State>()
            .unwrap();
        assert_eq!(new_state.usdc.balance, state.usdc.balance + U256::from(1_350_864_900u64));
        assert_eq!(new_state.susds.balance, state.susds.balance - to_u256(&result.amount));
        assert_eq!(new_state.usds.balance, state.usds.balance);
        // The observed maximum, 75,630 (Arbitrum), plus 5%, rounded up to the next 100.
        assert_eq!(result.gas, BigUint::from(79_500u64));
    }

    /// Two sUSDS -> USDC swaps at the limit, the second on the state the first returns: the first
    /// leaves 1182 USDC-wei, and the second's limit pays exactly that. The outputs are
    /// `previewSwapExactIn` at Base 62720000 (the second also at 62720005, a second later).
    #[test]
    fn test_a_second_swap_prices_on_the_state_the_first_returns() {
        let state = pinned(Deployment::Base);
        let (susds, usdc) = pair(&state, "sUSDS->USDC");
        let swap = |at: &SparkPsm3State, expected_in: &str, expected_out: &str| {
            let (limit, _) = at
                .get_limits(susds.address.clone(), usdc.address.clone())
                .unwrap();
            assert_eq!(limit, u256_to_biguint(u(expected_in)));
            let result = at
                .get_amount_out(limit, &susds, &usdc)
                .unwrap();
            assert_eq!(result.amount, u256_to_biguint(u(expected_out)));
            result
                .new_state
                .as_any()
                .downcast_ref::<SparkPsm3State>()
                .unwrap()
                .clone()
        };
        let first = swap(&state, "894652526335858969806082", "999981317102");
        assert_eq!(first.usdc.balance, U256::from(1_182u16));
        let second = swap(&first, "1058393711264992", "1182");
        assert_eq!(second.usdc.balance, U256::ZERO);
        assert_eq!(second.susds.balance, u("4520661671150845301798792"));
    }

    /// Base block 49617627's `setSUSDSData` keeps `ssr` and moves `chi` and `rho` so that the rate
    /// at the block steps down by 4178 wei. The state prices from the new triple.
    #[test]
    fn test_an_oracle_update_can_step_the_rate_down() {
        let ssr = 1_000_000_001_096_988_989_836_188_433;
        let before =
            SusdsData { ssr, chi: 1_103_935_849_059_635_208_099_476_332, rho: 1_784_817_803 };
        let mut state = psm_state(Deployment::Base, before, 1_786_024_601, deep());
        let direction = direction_of(&state, "sUSDS->USDS");
        assert_eq!(
            state.conversion(direction).unwrap(),
            Conversion::FromSusds(u("1105398255826034336004970084"))
        );
        let sold = u("1000000000000000000000000");
        assert_eq!(
            amount_out(&state, "sUSDS->USDS", sold).unwrap(),
            u("1105398255826034336004970")
        );

        let delta = ProtocolStateDelta {
            component_id: BASE_PSM.to_string(),
            updated_attributes: HashMap::from([
                (
                    CHI_ATTRIBUTE.to_string(),
                    Bytes::from(u("1105397782908346508715232681").to_be_bytes_trimmed_vec()),
                ),
                (RHO_ATTRIBUTE.to_string(), Bytes::from(1_786_024_211u64.to_be_bytes().to_vec())),
            ]),
            deleted_attributes: HashSet::new(),
        };
        state
            .delta_transition(delta, &HashMap::new(), &Balances::default())
            .unwrap();
        assert_eq!(
            state.conversion(direction).unwrap(),
            Conversion::FromSusds(u("1105398255826034336004965906"))
        );
        assert_eq!(
            amount_out(&state, "sUSDS->USDS", sold).unwrap(),
            u("1105398255826034336004965")
        );
    }

    #[test]
    fn test_apply_block_prices_at_the_execution_block_timestamp() {
        let mut pinned_state = pinned(Deployment::Base);
        let sold = u("1000000000000000000000000");
        let quoted = u("1117731507670253161161207");
        assert_eq!(amount_out(&pinned_state, "sUSDS->USDS", sold).unwrap(), quoted);
        // The same timestamp, as a partial block of the same second passes it, changes nothing.
        assert!(!pinned_state.apply_block(&BlockContext::new(62_720_000, BASE_PIN_TS)));
        assert_eq!(amount_out(&pinned_state, "sUSDS->USDS", sold).unwrap(), quoted);
        // The decoder projects confirmed block 62720000 to the next block, a second later: the
        // state moves to it.
        let projected = BlockContext::new(62_720_001, BASE_PIN_TS + 1);
        assert!(pinned_state.apply_block(&projected));
        assert!(!pinned_state.apply_block(&projected));
        assert_eq!(
            amount_out(&pinned_state, "sUSDS->USDS", sold).unwrap(),
            u("1117731508992128913823807")
        );
        // At one ray per second the rate never moves, so the state reports no change.
        let mut flat = psm_state(
            Deployment::Base,
            SusdsData { ssr: 10u128.pow(27), ..BASE_PIN },
            BASE_PIN_TS,
            deep(),
        );
        assert!(!flat.apply_block(&BlockContext::new(1, BASE_PIN_TS + 100)));
    }

    #[test]
    fn test_delta_transition_applies_the_attributes_and_balances_it_reads() {
        let mut state = pinned(Deployment::Base);
        let new_pocket = "0x00000000000000000000000000000000000000aa";
        let delta = ProtocolStateDelta {
            component_id: BASE_PSM.to_string(),
            updated_attributes: HashMap::from([
                (
                    SSR_ATTRIBUTE.to_string(),
                    Bytes::from(u("1000000001395766281313196627").to_be_bytes_trimmed_vec()),
                ),
                (POCKET_ATTRIBUTE.to_string(), Bytes::from_str(new_pocket).unwrap()),
                (USDC_POCKET_ALLOWANCE_ATTRIBUTE.to_string(), Bytes::from(vec![5u8])),
                ("block_timestamp".to_string(), Bytes::from(vec![1u8])),
            ]),
            deleted_attributes: HashSet::new(),
        };
        let balances = Balances {
            component_balances: HashMap::from([(
                BASE_PSM.to_string(),
                HashMap::from([(Bytes::from_str(BASE_USDS).unwrap(), Bytes::from(vec![7u8]))]),
            )]),
            account_balances: HashMap::new(),
        };
        state
            .delta_transition(delta, &HashMap::new(), &balances)
            .unwrap();
        assert_eq!(
            state.oracle,
            SusdsData { ssr: 1_000_000_001_395_766_281_313_196_627, ..BASE_PIN }
        );
        assert_eq!(
            state.usdc_custodian,
            UsdcCustodian::Pocket {
                address: Address::from_str(new_pocket).unwrap(),
                allowance: U256::from(5u8)
            }
        );
        assert_eq!(state.usds.balance, U256::from(7u8));
        assert_eq!(state.usdc.balance, u("999981318284"));
        assert_eq!(state.susds.balance, u("3626009143756592620727718"));
    }

    #[test]
    fn test_delta_transition_applies_the_allowance() {
        let mut state = with_external_pocket(Deployment::Base, "99998131828");
        let delta = ProtocolStateDelta {
            component_id: BASE_PSM.to_string(),
            updated_attributes: HashMap::from([(
                USDC_POCKET_ALLOWANCE_ATTRIBUTE.to_string(),
                // 1000000 = 0x0f4240
                Bytes::from(vec![0x0f, 0x42, 0x40]),
            )]),
            deleted_attributes: HashSet::new(),
        };
        state
            .delta_transition(delta, &HashMap::new(), &Balances::default())
            .unwrap();
        assert_eq!(state.usdc_custodian.allowance(), Some(U256::from(1_000_000u32)));
        let (usds, usdc) = pair(&state, "USDS->USDC");
        assert_eq!(
            state
                .get_limits(usds.address, usdc.address)
                .unwrap()
                .1,
            BigUint::from(1_000_000u32)
        );
    }

    /// The decoder applies a block that changes only this component's balances with
    /// `ProtocolStateDelta::default()` (an empty `component_id`) plus block info, keying the
    /// balances by the component id.
    #[test]
    fn test_delta_transition_applies_a_balance_only_update_as_the_decoder_sends_it() {
        let mut state = pinned(Deployment::Base);
        let delta = ProtocolStateDelta {
            updated_attributes: HashMap::from([
                ("block_number".to_string(), Bytes::from(1u64.to_be_bytes().to_vec())),
                ("block_timestamp".to_string(), Bytes::from(1u64.to_be_bytes().to_vec())),
            ]),
            ..ProtocolStateDelta::default()
        };
        let balances = Balances {
            component_balances: HashMap::from([(
                BASE_PSM.to_string(),
                HashMap::from([(Bytes::from_str(BASE_USDS).unwrap(), Bytes::from(vec![7u8]))]),
            )]),
            account_balances: HashMap::new(),
        };
        state
            .delta_transition(delta, &HashMap::new(), &balances)
            .unwrap();
        assert_eq!(state.usds.balance, U256::from(7u8));
        assert_eq!(state.usdc.balance, u("999981318284"));
        assert_eq!(state.oracle, BASE_PIN);
    }

    /// A malformed value fails the transition and leaves the state as it was, though the same
    /// delta carries a valid `ssr` and the same balances a valid USDS balance.
    #[rstest]
    #[case::ssr_wider_than_u128(SSR_ATTRIBUTE, Bytes::from(vec![1u8; 17]), None, "attribute ssr:")]
    #[case::rho_wider_than_u64(RHO_ATTRIBUTE, Bytes::from(vec![1u8; 9]), None, "attribute rho:")]
    #[case::short_pocket(POCKET_ATTRIBUTE, Bytes::from(vec![1u8; 19]), None, "attribute pocket:")]
    #[case::allowance_wider_than_u256(
        USDC_POCKET_ALLOWANCE_ATTRIBUTE,
        Bytes::from(vec![1u8; 33]),
        None,
        "attribute usdc_pocket_allowance:"
    )]
    #[case::balance_wider_than_u256(
        CHI_ATTRIBUTE,
        Bytes::from(vec![1u8]),
        Some(vec![1u8; 33]),
        "does not fit 256 bits"
    )]
    fn test_delta_transition_rejects_values_of_the_wrong_width(
        #[case] name: &str,
        #[case] value: Bytes,
        #[case] usdc_balance: Option<Vec<u8>>,
        #[case] cause: &str,
    ) {
        let mut state = pinned(Deployment::Base);
        let before = state.clone();
        let mut attributes = HashMap::from([(
            SSR_ATTRIBUTE.to_string(),
            Bytes::from(u("1000000001395766281313196627").to_be_bytes_trimmed_vec()),
        )]);
        attributes.insert(name.to_string(), value);
        let delta = ProtocolStateDelta {
            component_id: BASE_PSM.to_string(),
            updated_attributes: attributes,
            deleted_attributes: HashSet::new(),
        };
        let mut component_balances =
            HashMap::from([(Bytes::from_str(BASE_USDS).unwrap(), Bytes::from(vec![7u8]))]);
        if let Some(balance) = usdc_balance {
            component_balances.insert(Bytes::from_str(BASE_USDC).unwrap(), Bytes::from(balance));
        }
        let balances = Balances {
            component_balances: HashMap::from([(BASE_PSM.to_string(), component_balances)]),
            account_balances: HashMap::new(),
        };
        let err = state
            .delta_transition(delta, &HashMap::new(), &balances)
            .unwrap_err();
        assert!(
            matches!(err, TransitionError::DecodeError(ref message) if message.contains(cause)),
            "{err:?}"
        );
        assert_eq!(state, before);
    }

    /// Stands for the PSM's own address as a pocket in the custodian cases.
    const PSM_POCKET: &str = "psm";
    /// Another external pocket.
    const OTHER_POCKET: &str = "0x00000000000000000000000000000000000000aa";

    /// The pinned state with its pocket moved to `EXTERNAL_POCKET`, holding the PSM's USDC, and
    /// that pocket's allowance to the PSM set to `allowance`: the state of the external-pocket
    /// fork tests.
    fn with_external_pocket(deployment: Deployment, allowance: &str) -> SparkPsm3State {
        let mut state = pinned(deployment);
        state.usdc_custodian = UsdcCustodian::Pocket {
            address: Address::from_str(EXTERNAL_POCKET).unwrap(),
            allowance: u(allowance),
        };
        state
    }

    /// USDC payouts from an external pocket against the fork tests of `SparkPsm3Pocket.t.sol`
    /// (crates/tycho-execution/contracts/test/protocols; Base 62720000, Arbitrum 527850000), which
    /// assert the same amounts: the PSM owner calls `setPocket`, the pocket approves the PSM for
    /// `allowance`, and `swapExactIn` pays `received` for 1000 tokens (`below`) and for
    /// `at_bound`, the largest input paying at most min(pocket USDC, allowance), and reverts one
    /// unit past it. The pocket's USDC equals the pinned USDC balance. The state
    /// quotes the same amounts, refuses one unit past the bound, spends the allowance by the
    /// payout, and reports min(balance, allowance) as the maximum output.
    ///
    /// The last column is the limit input, `max_in`, and `received_at_max_in`, what it pays at the
    /// fork block. Into USDC from USDS they are `at_bound` and its payout. Out of sUSDS the limit
    /// is the largest input whose `previewSwapExactIn` at the fork block, with the timestamp one
    /// second later, pays at most min(pocket USDC, allowance); one unit more pays one unit over
    /// (eth_call with a `time` block override, Base 62720000 and Arbitrum 527850000).
    #[rstest]
    #[case::base_usds_under_allowance(
        Deployment::Base,
        "399992527313",
        "USDS->USDC",
        "1000000000",
        "399992527313999999999999",
        "399992527313",
        ("399992527313999999999999", "399992527313")
    )]
    #[case::base_susds_under_allowance(
        Deployment::Base,
        "399992527313",
        "sUSDS->USDC",
        "1117731507",
        "357861010957564897693580",
        "399992527313",
        ("357861010534343587922432", "399992526840")
    )]
    #[case::base_usds_lower_allowance(
        Deployment::Base,
        "99998131828",
        "USDS->USDC",
        "1000000000",
        "99998131828999999999999",
        "99998131828",
        ("99998131828999999999999", "99998131828")
    )]
    #[case::base_susds_lower_allowance(
        Deployment::Base,
        "99998131828",
        "sUSDS->USDC",
        "1117731507",
        "89465252739838559044069",
        "99998131828",
        ("89465252634033231600754", "99998131710")
    )]
    #[case::base_usds_balance_binds(
        Deployment::Base,
        "1999962636568",
        "USDS->USDC",
        "1000000000",
        "999981318284999999999999",
        "999981318284",
        ("999981318284999999999999", "999981318284")
    )]
    #[case::base_susds_balance_binds(
        Deployment::Base,
        "1999962636568",
        "sUSDS->USDC",
        "1117731507",
        "894652527393912244233951",
        "999981318284",
        ("894652526335858969806082", "999981317102")
    )]
    #[case::arbitrum_usds_under_allowance(
        Deployment::Arbitrum,
        "3999838261388",
        "USDS->USDC",
        "1000000000",
        "3999838261388999999999999",
        "3999838261388",
        ("3999838261388999999999999", "3999838261388")
    )]
    #[case::arbitrum_susds_under_allowance(
        Deployment::Arbitrum,
        "3999838261388",
        "sUSDS->USDC",
        "1117731374",
        "3578532690282643404526481",
        "3999838261388",
        ("3578532686050521866089650", "3999838256658")
    )]
    #[case::arbitrum_usds_lower_allowance(
        Deployment::Arbitrum,
        "999959565347",
        "USDS->USDC",
        "1000000000",
        "999959565347999999999999",
        "999959565347",
        ("999959565347999999999999", "999959565347")
    )]
    #[case::arbitrum_susds_lower_allowance(
        Deployment::Arbitrum,
        "999959565347",
        "sUSDS->USDC",
        "1117731374",
        "894633172571331853142781",
        "999959565347",
        ("894633171513301468532780", "999959564165")
    )]
    #[case::arbitrum_usds_balance_binds(
        Deployment::Arbitrum,
        "19999191306940",
        "USDS->USDC",
        "1000000000",
        "9999595653470999999999999",
        "9999595653470",
        ("9999595653470999999999999", "9999595653470")
    )]
    #[case::arbitrum_susds_balance_binds(
        Deployment::Arbitrum,
        "19999191306940",
        "sUSDS->USDC",
        "1117731374",
        "8946331725705266507293880",
        "9999595653470",
        ("8946331715124962661203391", "9999595641645")
    )]
    fn test_usdc_out_of_an_external_pocket_matches_the_fork_replay(
        #[case] deployment: Deployment,
        #[case] allowance: &str,
        #[case] pair_name: &str,
        #[case] received_below: &str,
        #[case] at_bound: &str,
        #[case] received_at_bound: &str,
        #[case] (max_in, received_at_max_in): (&str, &str),
    ) {
        let state = with_external_pocket(deployment, allowance);
        let (token_in, token_out) = pair(&state, pair_name);
        let thousand = BigUint::from(10u8).pow(21);
        assert_eq!(
            state
                .get_amount_out(thousand, &token_in, &token_out)
                .unwrap()
                .amount,
            u256_to_biguint(u(received_below))
        );
        let at_bound = u256_to_biguint(u(at_bound));
        let result = state
            .get_amount_out(at_bound.clone(), &token_in, &token_out)
            .unwrap();
        assert_eq!(result.amount, u256_to_biguint(u(received_at_bound)));
        let after = result
            .new_state
            .as_any()
            .downcast_ref::<SparkPsm3State>()
            .unwrap();
        assert_eq!(after.usdc_custodian.allowance(), Some(u(allowance) - u(received_at_bound)));
        assert!(matches!(
            state.get_amount_out(&at_bound + 1u8, &token_in, &token_out),
            Err(SimulationError::RecoverableError(ref message)) if message.contains("exceeds")
        ));
        let (limit_in, max_out) = state
            .get_limits(token_in.address.clone(), token_out.address.clone())
            .unwrap();
        assert_eq!(max_out, u256_to_biguint(u(received_at_bound)));
        assert_eq!(limit_in, u256_to_biguint(u(max_in)));
        assert_eq!(
            state
                .get_amount_out(limit_in, &token_in, &token_out)
                .unwrap()
                .amount,
            u256_to_biguint(u(received_at_max_in))
        );
    }

    /// Every method quotes USDC out of an external pocket: `query_pool_swap` caps the trade at
    /// the allowance bound, and the spot price is the pocket-free price.
    #[test]
    fn test_every_method_quotes_usdc_out_of_an_external_pocket() {
        let state = with_external_pocket(Deployment::Base, "99998131828");
        let (usds, usdc) = pair(&state, "USDS->USDC");
        let swap = state
            .query_pool_swap(&trade_limit(
                &usds,
                &usdc,
                Price::new(BigUint::from(1u8), BigUint::from(10u64.pow(12)) + 10u8),
                None,
                None,
            ))
            .unwrap();
        // The smallest input paying the allowance bound, 99998131828 USDC.
        assert_eq!(swap.amount_out(), &BigUint::from(99_998_131_828u64));
        assert_eq!(swap.amount_in(), &u256_to_biguint(u("99998131828000000000000")));
        assert_eq!(state.spot_price(&usdc, &usds).unwrap(), 1.0);
        let at_price = state
            .query_pool_swap(&target(&usds, &usdc, one_to_one(&usds, &usdc)))
            .unwrap();
        assert_eq!(at_price.amount_in(), &BigUint::ZERO);
    }

    /// While the pocket is the PSM the allowance means nothing: `try_new` drops it, and it does not
    /// bound USDC payouts.
    #[test]
    fn test_the_allowance_is_dropped_while_the_pocket_is_the_psm() {
        let psm = Address::from_str(BASE_PSM).unwrap();
        let state = SparkPsm3State::try_new(
            psm,
            psm,
            U256::from(5u8),
            holdings(tokens(Deployment::Base), [u("999981318284"), U256::ZERO, U256::ZERO]),
            BASE_PIN,
            BASE_PIN_TS,
        )
        .unwrap();
        assert_eq!(state.usdc_custodian, UsdcCustodian::Psm);
        let (usds, usdc) = pair(&state, "USDS->USDC");
        let (max_in, max_out) = state
            .get_limits(usds.address, usdc.address)
            .unwrap();
        assert_eq!(max_out, BigUint::from(999_981_318_284u64));
        assert_eq!(max_in, u256_to_biguint(u("999981318284999999999999")));
    }

    /// A delta sets the custodian from the pocket and allowance it carries, keeping what it does
    /// not carry, and fails when it moves the pocket to a new external address without its
    /// allowance, leaving the state as it was.
    #[rstest]
    #[case::allowance_while_the_psm(PSM_POCKET, None, Some(5), Ok(None))]
    #[case::out_with_allowance(PSM_POCKET, Some(EXTERNAL_POCKET), Some(5), Ok(Some((EXTERNAL_POCKET, 5))))]
    #[case::out_without_allowance(PSM_POCKET, Some(EXTERNAL_POCKET), None, Err(()))]
    #[case::allowance_only(EXTERNAL_POCKET, None, Some(5), Ok(Some((EXTERNAL_POCKET, 5))))]
    #[case::same_pocket_keeps_allowance(EXTERNAL_POCKET, Some(EXTERNAL_POCKET), None, Ok(Some((EXTERNAL_POCKET, 7))))]
    #[case::moved_without_allowance(EXTERNAL_POCKET, Some(OTHER_POCKET), None, Err(()))]
    #[case::moved_with_allowance(EXTERNAL_POCKET, Some(OTHER_POCKET), Some(5), Ok(Some((OTHER_POCKET, 5))))]
    #[case::back_to_the_psm(EXTERNAL_POCKET, Some(PSM_POCKET), None, Ok(None))]
    fn test_delta_transition_sets_the_usdc_custodian(
        #[case] pocket: &str,
        #[case] new_pocket: Option<&str>,
        #[case] new_allowance: Option<u8>,
        #[case] expected: Result<Option<(&str, u8)>, ()>,
    ) {
        let custodian = |pocket: &str, allowance: u8| match pocket {
            PSM_POCKET => UsdcCustodian::Psm,
            _ => UsdcCustodian::Pocket {
                address: Address::from_str(pocket).unwrap(),
                allowance: U256::from(allowance),
            },
        };
        let mut state = pinned(Deployment::Base);
        state.usdc_custodian = custodian(pocket, 7);
        let before = state.clone();
        let mut attributes = HashMap::new();
        if let Some(new_pocket) = new_pocket {
            let address = if new_pocket == PSM_POCKET { BASE_PSM } else { new_pocket };
            attributes.insert(POCKET_ATTRIBUTE.to_string(), Bytes::from_str(address).unwrap());
        }
        if let Some(allowance) = new_allowance {
            attributes
                .insert(USDC_POCKET_ALLOWANCE_ATTRIBUTE.to_string(), Bytes::from(vec![allowance]));
        }
        let delta = ProtocolStateDelta {
            component_id: BASE_PSM.to_string(),
            updated_attributes: attributes,
            deleted_attributes: HashSet::new(),
        };
        let result = state.delta_transition(delta, &HashMap::new(), &Balances::default());
        match expected {
            Ok(expected) => {
                result.unwrap();
                let expected = expected
                    .map_or(UsdcCustodian::Psm, |(pocket, allowance)| custodian(pocket, allowance));
                assert_eq!(state.usdc_custodian, expected);
            }
            Err(()) => {
                assert!(
                    matches!(result, Err(TransitionError::MissingAttribute(ref message))
                        if message.contains(USDC_POCKET_ALLOWANCE_ATTRIBUTE)),
                    "{result:?}"
                );
                assert_eq!(state, before);
            }
        }
    }

    /// Each direction's gas, by who pays the USDC out (see [`Direction::gas`]).
    #[rstest]
    #[case::usdc_to_usds("USDC->USDS", 63_500, 63_500)]
    #[case::usds_to_usdc("USDS->USDC", 67_400, 75_900)]
    #[case::usdc_to_susds("USDC->sUSDS", 79_500, 79_500)]
    #[case::susds_to_usdc("sUSDS->USDC", 92_700, 101_200)]
    #[case::usds_to_susds("USDS->sUSDS", 102_300, 102_300)]
    #[case::susds_to_usds("sUSDS->USDS", 101_800, 101_800)]
    fn test_gas_depends_on_who_pays_the_usdc(
        #[case] pair_name: &str,
        #[case] psm_pocket: u64,
        #[case] external_pocket: u64,
    ) {
        for (state, gas) in [
            (pinned(Deployment::Base), psm_pocket),
            (with_external_pocket(Deployment::Base, "99998131828"), external_pocket),
        ] {
            let (token_in, token_out) = pair(&state, pair_name);
            let result = state
                .get_amount_out(
                    BigUint::from(10u8).pow(token_in.decimals + 3),
                    &token_in,
                    &token_out,
                )
                .unwrap();
            assert_eq!(result.gas, BigUint::from(gas));
        }
    }

    /// USDC paid in to an external pocket raises its balance but leaves its allowance.
    #[test]
    fn test_usdc_paid_in_to_an_external_pocket_leaves_the_allowance() {
        let state = with_external_pocket(Deployment::Base, "99998131828");
        let (usdc, usds) = pair(&state, "USDC->USDS");
        let result = state
            .get_amount_out(BigUint::from(1_000_000u64), &usdc, &usds)
            .unwrap();
        let after = result
            .new_state
            .as_any()
            .downcast_ref::<SparkPsm3State>()
            .unwrap();
        assert_eq!(after.usdc.balance, u("999982318284"));
        assert_eq!(after.usdc_custodian.allowance(), Some(u("99998131828")));
    }

    #[rstest]
    #[case::unknown_token_in("X->USDC")]
    #[case::unknown_token_out("USDC->X")]
    #[case::same_token("USDC->USDC")]
    fn test_a_token_outside_the_psm_or_the_same_token_twice_is_refused(#[case] pair_name: &str) {
        let state = pinned(Deployment::Base);
        let [usdc, ..] = tokens(Deployment::Base);
        let other = token("0x0000000000000000000000000000000000000001", "X", 18, Chain::Base);
        let by_symbol = |symbol: &str| if symbol == "X" { other.clone() } else { usdc.clone() };
        let (token_in, token_out) = pair_name.split_once("->").unwrap();
        let (token_in, token_out) = (by_symbol(token_in), by_symbol(token_out));
        assert!(matches!(
            state.get_amount_out(BigUint::from(1u8), &token_in, &token_out),
            Err(SimulationError::InvalidInput(..))
        ));
        assert!(matches!(
            state.get_limits(token_in.address.clone(), token_out.address.clone()),
            Err(SimulationError::InvalidInput(..))
        ));
        assert!(matches!(
            state.spot_price(&token_out, &token_in),
            Err(SimulationError::InvalidInput(..))
        ));
        let limit = Price::new(BigUint::from(1u8), BigUint::from(1u8));
        assert!(matches!(
            state.query_pool_swap(&trade_limit(&token_in, &token_out, limit, None, None)),
            Err(SimulationError::InvalidInput(..))
        ));
    }

    /// Before its first `setSUSDSData` the oracle's rate is zero: the state refuses every leg with
    /// sUSDS, as `_convertToSUsds` divides by it, and still quotes USDC <-> USDS.
    #[test]
    fn test_a_zero_rate_is_refused() {
        let unset = SusdsData { ssr: 0, chi: 0, rho: 0 };
        let state = psm_state(Deployment::Base, unset, BASE_PIN_TS, deep());
        let [usdc, usds, susds] = tokens(Deployment::Base);
        for (base, quote) in [(&susds, &usds), (&usds, &susds), (&susds, &usdc)] {
            assert!(matches!(
                state.spot_price(base, quote),
                Err(SimulationError::RecoverableError(ref message)) if message.contains("zero")
            ));
            assert!(matches!(
                state.get_amount_out(BigUint::from(1u8), base, quote),
                Err(SimulationError::RecoverableError(ref message)) if message.contains("zero")
            ));
        }
        assert_eq!(state.spot_price(&usdc, &usds).unwrap(), 1.0);
    }

    /// Out of sUSDS the limit reads the next second's rate, which a timestamp of `u64::MAX` has
    /// not got.
    #[test]
    fn test_a_timestamp_without_a_next_second_has_no_limit_out_of_susds() {
        let flat = SusdsData { ssr: 10u128.pow(27), ..BASE_PIN };
        let state = psm_state(Deployment::Base, flat, u64::MAX, deep());
        let (susds, usds) = pair(&state, "sUSDS->USDS");
        assert!(matches!(
            state.get_limits(susds.address.clone(), usds.address.clone()),
            Err(SimulationError::FatalError(ref message)) if message.contains("no next second")
        ));
        // The flat rate is `chi`, so the limit is floor(((1e30 + 1) * chi - 1) / 1e27).
        assert_eq!(
            state
                .get_limits(usds.address, susds.address)
                .unwrap(),
            (
                BigUint::from_str("1116776733559197774125837753001").unwrap(),
                BigUint::from(10u8).pow(30)
            )
        );
    }

    /// Into sUSDS the limit reads the previous second's rate, which a timestamp of `0` has not
    /// got.
    #[test]
    fn test_a_timestamp_without_a_previous_second_has_no_limit_into_susds() {
        let flat = SusdsData { ssr: 10u128.pow(27), rho: 0, ..BASE_PIN };
        let state = psm_state(Deployment::Base, flat, 0, deep());
        let (usds, susds) = pair(&state, "USDS->sUSDS");
        assert!(matches!(
            state.get_limits(usds.address.clone(), susds.address.clone()),
            Err(SimulationError::FatalError(ref message)) if message.contains("no previous second")
        ));
        assert!(state
            .get_limits(susds.address, usds.address)
            .is_ok());
    }

    /// At the oracle's `rho` the into-sUSDS limit is the exact bound at `rho` itself: the oracle
    /// reverts a second earlier, and no trade lands before an update the state has seen.
    #[test]
    fn test_an_into_susds_limit_is_not_priced_before_rho() {
        let state = psm_state(Deployment::Base, BASE_PIN, BASE_PIN.rho, deep());
        for pair_name in ["USDC->sUSDS", "USDS->sUSDS"] {
            let (token_in, token_out) = pair(&state, pair_name);
            let direction = direction_of(&state, pair_name);
            let conversion = state.conversion(direction).unwrap();
            let (limit, _) = state
                .get_limits(token_in.address, token_out.address)
                .unwrap();
            assert_eq!(
                to_u256(&limit),
                state
                    .payout_bound_in(direction, conversion)
                    .unwrap(),
                "{pair_name}"
            );
        }
    }

    #[test]
    fn test_spot_prices_follow_the_rate() {
        let state = pinned(Deployment::Base);
        let [usdc, usds, susds] = tokens(Deployment::Base);
        let rate = BASE_PIN_RATE;
        assert_eq!(state.spot_price(&usdc, &usds).unwrap(), 1.0);
        assert!((state.spot_price(&susds, &usdc).unwrap() - rate).abs() < 1e-12);
        assert!((state.spot_price(&usds, &susds).unwrap() - 1.0 / rate).abs() < 1e-12);
        assert_eq!(state.fee(), 0.0);
    }

    #[test]
    fn test_a_token_with_too_many_decimals_is_rejected() {
        let [usdc, usds, mut susds] = tokens(Deployment::Base);
        susds.decimals = 78;
        let psm = Address::from_str(BASE_PSM).unwrap();
        let holdings = holdings([usdc, usds, susds], deep());
        let result = SparkPsm3State::try_new(psm, psm, U256::ZERO, holdings, BASE_PIN, BASE_PIN_TS);
        assert!(matches!(
            result,
            Err(InvalidSnapshotError::ValueError(ref message))
                if message.contains("10^78 overflows 256 bits")
        ));
    }

    /// Deserializing goes through the same check as `try_new`.
    #[test]
    fn test_a_serialized_token_with_too_many_decimals_is_rejected() {
        let json = serde_json::to_string(&pinned(Deployment::Base)).unwrap();
        // `susds` is the last holding serialized, so its token's decimals are the last ones.
        let eighteen = "\"decimals\":18";
        let at = json.rfind(eighteen).unwrap();
        let json = format!("{}\"decimals\":78{}", &json[..at], &json[at + eighteen.len()..]);
        let err = serde_json::from_str::<SparkPsm3State>(&json).unwrap_err();
        assert!(
            err.to_string()
                .contains("10^78 overflows 256 bits"),
            "{err}"
        );
    }

    fn trade_limit(
        token_in: &Token,
        token_out: &Token,
        limit: Price,
        min_amount_in: Option<BigUint>,
        max_amount_in: Option<BigUint>,
    ) -> QueryPoolSwapParams {
        QueryPoolSwapParams::new(
            token_in.clone(),
            token_out.clone(),
            SwapConstraint::TradeLimitPrice { limit, tolerance: 0.0, min_amount_in, max_amount_in },
        )
    }

    fn target(token_in: &Token, token_out: &Token, target: Price) -> QueryPoolSwapParams {
        bounded_target(token_in, token_out, target, 1e-9, None, None)
    }

    fn bounded_target(
        token_in: &Token,
        token_out: &Token,
        target: Price,
        tolerance: f64,
        min_amount_in: Option<BigUint>,
        max_amount_in: Option<BigUint>,
    ) -> QueryPoolSwapParams {
        QueryPoolSwapParams::new(
            token_in.clone(),
            token_out.clone(),
            SwapConstraint::PoolTargetPrice { target, tolerance, min_amount_in, max_amount_in },
        )
    }

    /// One whole `token_out` per whole `token_in`, in raw units.
    fn one_to_one(token_in: &Token, token_out: &Token) -> Price {
        Price::new(
            BigUint::from(10u8).pow(token_out.decimals),
            BigUint::from(10u8).pow(token_in.decimals),
        )
    }

    /// At the exact achievable price, `amount_out / amount_in` of the smallest input paying the
    /// at-limit output, `TradeLimitPrice` returns that input and output; one unit of the limit's
    /// numerator higher, a zero swap. With sUSDS the at-limit input is the `get_limits` one, a
    /// second's growth below the exact bound. The values are `previewSwapExactIn` at Base
    /// 62720000: the input pays the output and the input less one pays less.
    #[rstest]
    #[case::usdc_to_usds("USDC->USDS", "1397174881735", "1397174881735000000000000")]
    #[case::usds_to_usdc("USDS->USDC", "999981318284000000000000", "999981318284")]
    #[case::usdc_to_susds("USDC->sUSDS", "4052904662284", "3626009139468000000000000")]
    #[case::susds_to_usdc("sUSDS->USDC", "894652526335518531717258", "999981317102")]
    #[case::usds_to_susds("USDS->sUSDS", "4052904662284046441757215", "3626009139468323454560309")]
    #[case::susds_to_usds("sUSDS->USDS", "1250009389996648750500075", "1397174880082927677972562")]
    fn test_trade_limit_price_fills_at_the_exact_achievable_price(
        #[case] pair_name: &str,
        #[case] amount_in: &str,
        #[case] amount_out: &str,
    ) {
        let state = pinned(Deployment::Base);
        let (token_in, token_out) = pair(&state, pair_name);
        let (amount_in, amount_out) =
            (u256_to_biguint(u(amount_in)), u256_to_biguint(u(amount_out)));
        let limit = Price::new(amount_out.clone(), amount_in.clone());
        let swap = state
            .query_pool_swap(&trade_limit(&token_in, &token_out, limit, None, None))
            .unwrap();
        assert_eq!(swap.amount_in(), &amount_in);
        assert_eq!(swap.amount_out(), &amount_out);
        let new_state = swap
            .new_state()
            .as_any()
            .downcast_ref::<SparkPsm3State>()
            .unwrap();
        let asset_out = state.asset(&token_out.address).unwrap();
        assert_eq!(
            u256_to_biguint(new_state.holding(asset_out).balance),
            u256_to_biguint(state.holding(asset_out).balance) - &amount_out
        );

        let tighter = Price::new(&amount_out + 1u8, amount_in);
        let swap = state
            .query_pool_swap(&trade_limit(&token_in, &token_out, tighter, None, None))
            .unwrap();
        assert_eq!(swap.amount_in(), &BigUint::ZERO);
        assert_eq!(swap.amount_out(), &BigUint::ZERO);
    }

    #[test]
    fn test_trade_limit_price_honours_the_amount_bounds() {
        let state = pinned(Deployment::Base);
        let (susds, usds) = pair(&state, "sUSDS->USDS");
        let limit = Price::new(BigUint::from(11u8), BigUint::from(10u8));
        let thousand = BigUint::from(10u8).pow(21);

        // `max_amount_in` caps the input: 1,000 sUSDS pay `previewSwapExactIn(sUSDS, USDS, 1e21)`
        // at Base 62720000.
        let swap = state
            .query_pool_swap(&trade_limit(
                &susds,
                &usds,
                limit.clone(),
                None,
                Some(thousand.clone()),
            ))
            .unwrap();
        assert_eq!(swap.amount_in(), &thousand);
        assert_eq!(swap.amount_out(), &u256_to_biguint(u("1117731507670253161161")));

        // `min_amount_in` above `max_amount_in` is refused, and above the limit leaves nothing.
        let err = state
            .query_pool_swap(&trade_limit(
                &susds,
                &usds,
                limit.clone(),
                Some(&thousand + 1u8),
                Some(thousand),
            ))
            .unwrap_err();
        assert!(matches!(err, SimulationError::InvalidInput(..)));
        let (max_in, _) = state
            .get_limits(susds.address.clone(), usds.address.clone())
            .unwrap();
        let swap = state
            .query_pool_swap(&trade_limit(&susds, &usds, limit, Some(&max_in + 1u8), None))
            .unwrap();
        assert_eq!(swap.amount_in(), &BigUint::ZERO);

        // A `min_amount_in` above the smallest input paying the output raises the input.
        let (usds_in, usdc_out) = pair(&state, "USDS->USDC");
        let (max_in, _) = state
            .get_limits(usds_in.address.clone(), usdc_out.address.clone())
            .unwrap();
        // 1 USDC-wei per 1e12 + 10 USDS-wei: slightly below the rate, so even `max_in` meets it.
        let at_rate = Price::new(BigUint::from(1u8), BigUint::from(10u64.pow(12)) + 10u8);
        let swap = state
            .query_pool_swap(&trade_limit(&usds_in, &usdc_out, at_rate, Some(max_in.clone()), None))
            .unwrap();
        assert_eq!(swap.amount_in(), &max_in);
        assert_eq!(swap.amount_out(), &BigUint::from(999_981_318_284u64));

        // A cap below one USDC-wei's worth of USDS quotes nothing, so nothing is swapped.
        let swap = state
            .query_pool_swap(&trade_limit(
                &usds_in,
                &usdc_out,
                Price::new(BigUint::from(1u8), BigUint::from(10u64.pow(12)) + 10u8),
                None,
                Some(BigUint::from(10u64.pow(11))),
            ))
            .unwrap();
        assert_eq!(swap.amount_in(), &BigUint::ZERO);
        assert_eq!(swap.amount_out(), &BigUint::ZERO);
    }

    #[test]
    fn test_trade_limit_price_on_an_empty_direction_is_a_zero_swap() {
        let state = psm_state(
            Deployment::Base,
            BASE_PIN,
            BASE_PIN_TS,
            [U256::ZERO, U256::ZERO, U256::from(1u8)],
        );
        let (usdc, usds) = pair(&state, "USDC->USDS");
        let swap = state
            .query_pool_swap(&trade_limit(&usdc, &usds, one_to_one(&usdc, &usds), None, None))
            .unwrap();
        assert_eq!(swap.amount_in(), &BigUint::ZERO);
        assert_eq!(swap.amount_out(), &BigUint::ZERO);
    }

    /// A swap cannot move the pool's price. A target within tolerance of it gives a zero swap; a
    /// target below it, which every amount meets, gives the full fill at the `get_limits` input; a
    /// target above it errors. `price` is one `token_in` in `token_out`: 1, or
    /// `getConversionRate()` at Base 62720000.
    #[rstest]
    #[case::usdc_to_usds("USDC->USDS", 1.0)]
    #[case::susds_to_usds("sUSDS->USDS", BASE_PIN_RATE)]
    #[case::usds_to_susds("USDS->sUSDS", 1.0 / BASE_PIN_RATE)]
    fn test_pool_target_price_against_the_pool_price(#[case] pair_name: &str, #[case] price: f64) {
        let state = pinned(Deployment::Base);
        let (token_in, token_out) = pair(&state, pair_name);
        let target_at = |factor: f64| {
            let whole = |amount: f64, token: &Token| {
                BigUint::from_f64(amount * 1e18).unwrap() * BigUint::from(10u8).pow(token.decimals) /
                    BigUint::from(10u64.pow(18))
            };
            Price::new(whole(price * factor, &token_out), whole(1.0, &token_in))
        };
        // A hair below the price, so the f64 round trip cannot lift the target above it.
        let at_price = state
            .query_pool_swap(&target(&token_in, &token_out, target_at(1.0 - 1e-12)))
            .unwrap();
        assert_eq!(at_price.amount_in(), &BigUint::ZERO);

        let below = state
            .query_pool_swap(&target(&token_in, &token_out, target_at(0.99)))
            .unwrap();
        let (limit, _) = state
            .get_limits(token_in.address.clone(), token_out.address.clone())
            .unwrap();
        let full = state
            .get_amount_out(limit.clone(), &token_in, &token_out)
            .unwrap();
        assert_eq!(below.amount_in(), &limit);
        assert_eq!(below.amount_out(), &full.amount);
        assert!(below
            .new_state()
            .eq(full.new_state.as_ref()));

        assert!(matches!(
            state.query_pool_swap(&target(&token_in, &token_out, target_at(1.01))),
            Err(SimulationError::InvalidInput(..))
        ));
    }

    /// A target below the price fills up to `max_amount_in`, and gives a zero swap when the
    /// `get_limits` input is below `min_amount_in`.
    #[rstest]
    #[case::capped(None, Some(1_000_000u64), 1_000_000, 1_000_000_000_000_000_000)]
    #[case::limit_below_the_minimum(Some(u64::MAX), None, 0, 0)]
    fn test_pool_target_price_below_the_price_respects_the_bounds(
        #[case] min_amount_in: Option<u64>,
        #[case] max_amount_in: Option<u64>,
        #[case] amount_in: u64,
        #[case] amount_out: u64,
    ) {
        let state = pinned(Deployment::Base);
        let (usdc, usds) = pair(&state, "USDC->USDS");
        // 0.999999 USDS per USDC.
        let below = Price::new(BigUint::from(10u64.pow(12) - 10u64.pow(6)), BigUint::from(1u8));
        let swap = state
            .query_pool_swap(&bounded_target(
                &usdc,
                &usds,
                below,
                0.0,
                min_amount_in.map(BigUint::from),
                max_amount_in.map(BigUint::from),
            ))
            .unwrap();
        assert_eq!(swap.amount_in(), &BigUint::from(amount_in));
        assert_eq!(swap.amount_out(), &BigUint::from(amount_out));
    }

    /// At tolerance 0, a target at the pool's price gives a zero swap on an sUSDS leg: the exact
    /// rational of the oracle's rate, and one 1e-15 below it, as an f64 round trip can leave it,
    /// which the 1e-12 band of tolerance 0 still takes as the price.
    #[rstest]
    #[case::usds_to_susds_exact("USDS->sUSDS", 0)]
    #[case::susds_to_usds_exact("sUSDS->USDS", 0)]
    #[case::usds_to_susds_a_rounding_below("USDS->sUSDS", 1)]
    #[case::susds_to_usds_a_rounding_below("sUSDS->USDS", 1)]
    fn test_pool_target_price_at_tolerance_zero_meets_the_pool_price(
        #[case] pair_name: &str,
        #[case] femtos_below: u8,
    ) {
        let state = pinned(Deployment::Base);
        let (token_in, token_out) = pair(&state, pair_name);
        let direction = state
            .direction(&token_in.address, &token_out.address)
            .unwrap();
        let ray = BigUint::from(10u8).pow(27);
        let (numerator, denominator) = match state.conversion(direction).unwrap() {
            Conversion::ToSusds(rate) => (ray, u256_to_biguint(rate)),
            Conversion::FromSusds(rate) => (u256_to_biguint(rate), ray),
            Conversion::OneToOne => panic!("{pair_name} has no sUSDS leg"),
        };
        let femto = BigUint::from(10u64.pow(15));
        let at_price = Price::new(numerator * (&femto - femtos_below), denominator * femto);
        let swap = state
            .query_pool_swap(&bounded_target(&token_in, &token_out, at_price, 0.0, None, None))
            .unwrap();
        assert_eq!(swap.amount_in(), &BigUint::ZERO);
    }

    #[rstest]
    #[case::psm_pocket(pinned(Deployment::Arbitrum))]
    #[case::external_pocket(with_external_pocket(Deployment::Arbitrum, "999959565347"))]
    fn test_serde_round_trips(#[case] state: SparkPsm3State) {
        let boxed: Box<dyn ProtocolSim> = Box::new(state.clone());
        let json = serde_json::to_string(&boxed).unwrap();
        let back: Box<dyn ProtocolSim> = serde_json::from_str(&json).unwrap();
        assert!(back.eq(&state));
    }
}
