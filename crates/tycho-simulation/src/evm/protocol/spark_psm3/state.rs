use std::{any::Any, collections::HashMap};

use alloy::primitives::{uint, U256};
use num_bigint::BigUint;
use serde::{Deserialize, Serialize};
use tycho_common::{
    dto::ProtocolStateDelta,
    models::token::Token,
    simulation::{
        errors::{SimulationError, TransitionError},
        protocol_sim::{
            Balances, BlockContext, GetAmountOutResult, PoolSwap, ProtocolSim, QueryPoolSwapParams,
            SwapConstraint,
        },
    },
    Bytes,
};

use crate::evm::{
    protocol::{
        safe_math::{safe_add_u256, safe_div_u256, safe_mul_u256, safe_sub_u256},
        u256_num::{biguint_to_u256, u256_to_biguint, u256_to_f64},
    },
    query_pool_swap::{is_within_tolerance, price_to_f64_with_decimals},
};

/// `SSROracleBase.RAY`: the scale of `ssr`, `chi` and the conversion rate.
const RAY: U256 = uint!(1_000_000_000_000_000_000_000_000_000_U256);

/// Gas of `PSM3.swapExactIn` per direction, measured on a Base fork at block 62711900: an EOA
/// transaction's `gasUsed` minus the 21,000 intrinsic gas and its calldata gas, with every account
/// cold and the sender and receiver holding a nonzero balance of both tokens before and after.
/// A route has usually warmed the input token already, so these overstate by up to one cold
/// account access (2,600). Re-measure when the PSM, the oracle or a token implementation changes.
const USDC_TO_USDS_GAS: u64 = 61_316;
const USDS_TO_USDC_GAS: u64 = 58_039;
const USDC_TO_SUSDS_GAS: u64 = 71_228;
const SUSDS_TO_USDC_GAS: u64 = 68_064;
const USDS_TO_SUSDS_GAS: u64 = 59_937;
const SUSDS_TO_USDS_GAS: u64 = 60_109;

/// One of the PSM's three assets.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Asset {
    Usdc,
    Usds,
    Susds,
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
    /// The direction from `asset_in` to `asset_out`; `None` for an asset paired with itself.
    fn of(asset_in: Asset, asset_out: Asset) -> Option<Self> {
        match (asset_in, asset_out) {
            (Asset::Usdc, Asset::Usds) => Some(Self::UsdcToUsds),
            (Asset::Usds, Asset::Usdc) => Some(Self::UsdsToUsdc),
            (Asset::Usdc, Asset::Susds) => Some(Self::UsdcToSusds),
            (Asset::Susds, Asset::Usdc) => Some(Self::SusdsToUsdc),
            (Asset::Usds, Asset::Susds) => Some(Self::UsdsToSusds),
            (Asset::Susds, Asset::Usds) => Some(Self::SusdsToUsds),
            (Asset::Usdc, Asset::Usdc) |
            (Asset::Usds, Asset::Usds) |
            (Asset::Susds, Asset::Susds) => None,
        }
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

    fn gas(self) -> u64 {
        match self {
            Self::UsdcToUsds => USDC_TO_USDS_GAS,
            Self::UsdsToUsdc => USDS_TO_USDC_GAS,
            Self::UsdcToSusds => USDC_TO_SUSDS_GAS,
            Self::SusdsToUsdc => SUSDS_TO_USDC_GAS,
            Self::UsdsToSusds => USDS_TO_SUSDS_GAS,
            Self::SusdsToUsds => SUSDS_TO_USDS_GAS,
        }
    }
}

/// One of the PSM's three assets, with the balance its custodian holds: the pocket for USDC, the
/// PSM for USDS and sUSDS (`PSM3._getAssetCustodian`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Holding {
    /// The asset's token.
    pub token: Token,
    /// The custodian's balance of the token, which bounds every swap paying it out.
    pub balance: U256,
}

impl Holding {
    /// `10 ** decimals`, the asset's precision in `PSM3`.
    fn precision(&self) -> Result<U256, SimulationError> {
        U256::from(10u8)
            .checked_pow(U256::from(self.token.decimals))
            .ok_or_else(|| {
                SimulationError::FatalError(format!(
                    "10^{} overflows for token {}",
                    self.token.decimals, self.token.address
                ))
            })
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
    /// `_rpow(ssr, timestamp - rho) * chi / RAY`. Errors where the oracle reverts: a timestamp
    /// before `rho`, or an overflow.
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
        let grown = rpow(U256::from(self.ssr), duration)?;
        grown
            .checked_mul(chi)
            .map(|product| product / RAY)
            .ok_or_else(|| oracle_overflow("rate * chi"))
    }
}

fn oracle_overflow(step: &str) -> SimulationError {
    SimulationError::RecoverableError(format!("the SSR oracle reverts: {step} overflows"))
}

/// `SSROracleBase._rpow` (from sDAI): `x^n` in ray, rounding each square and product half up,
/// and reverting where the assembly reverts on an overflow.
fn rpow(mut x: U256, mut n: u64) -> Result<U256, SimulationError> {
    if x.is_zero() {
        return Ok(if n == 0 { RAY } else { U256::ZERO });
    }
    let half = RAY / U256::from(2u8);
    let mut z = if n % 2 == 0 { RAY } else { x };
    n /= 2;
    while n != 0 {
        x = x
            .checked_mul(x)
            .and_then(|xx| xx.checked_add(half))
            .ok_or_else(|| oracle_overflow("rpow"))? /
            RAY;
        if n % 2 == 1 {
            z = z
                .checked_mul(x)
                .and_then(|zx| zx.checked_add(half))
                .ok_or_else(|| oracle_overflow("rpow"))? /
                RAY;
        }
        n /= 2;
    }
    Ok(z)
}

/// The largest `x` with `floor(x * a / b) <= m`: `floor(((m + 1) * b - 1) / a)`.
fn max_floor_input(m: U256, a: U256, b: U256) -> Result<U256, SimulationError> {
    safe_div_u256(
        safe_sub_u256(safe_mul_u256(safe_add_u256(m, U256::from(1u8))?, b)?, U256::from(1u8))?,
        a,
    )
}

/// State of a Spark PSM3 component: USDC, USDS and sUSDS swapped feelessly at the SSR oracle's
/// rate (`PSM3._getSwapQuote`).
///
/// USDC and USDS trade 1:1 after decimal rescaling. Legs with sUSDS are priced at the oracle's
/// conversion rate, which it extrapolates from its `SUSDSData` to the block timestamp, so the
/// state prices at the timestamp of the block a quote executes in, which `apply_block` sets.
/// Every direction is bounded by the custodian's balance of the token out.
///
/// While the pocket is not the PSM, the PSM pays USDC with `transferFrom(pocket)`, bounded by an
/// allowance the indexer does not track, so the state quotes no direction paying USDC.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SparkPsm3State {
    /// The component id: the PSM's lowercase address.
    component_id: String,
    /// The PSM's address, the component id's bytes.
    psm: Bytes,
    /// `PSM3.pocket`, the custodian of the USDC.
    pocket: Bytes,
    usdc: Holding,
    usds: Holding,
    susds: Holding,
    oracle: SusdsData,
    /// Unix timestamp of the block a quote is expected to execute in, maintained by
    /// `apply_block`. The rate grows every second, so this tracks the chain head.
    execution_block_timestamp: u64,
}

impl SparkPsm3State {
    /// Builds the state of the PSM at `psm`, whose component id is `component_id`.
    /// `execution_block_timestamp` is the timestamp the state prices at until `apply_block`
    /// advances it.
    #[expect(clippy::too_many_arguments, reason = "one argument per piece of the venue's state")]
    pub fn new(
        component_id: String,
        psm: Bytes,
        pocket: Bytes,
        usdc: Holding,
        usds: Holding,
        susds: Holding,
        oracle: SusdsData,
        execution_block_timestamp: u64,
    ) -> Self {
        Self { component_id, psm, pocket, usdc, usds, susds, oracle, execution_block_timestamp }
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
        [Asset::Usdc, Asset::Usds, Asset::Susds]
            .into_iter()
            .find(|asset| self.holding(*asset).token.address == *address)
    }

    /// The direction of a swap from `token_in` to `token_out`. Errors, as the PSM reverts with
    /// `PSM3/invalid-asset`, for a token it does not hold or the same token twice.
    fn direction(&self, token_in: &Bytes, token_out: &Bytes) -> Result<Direction, SimulationError> {
        self.asset(token_in)
            .zip(self.asset(token_out))
            .and_then(|(asset_in, asset_out)| Direction::of(asset_in, asset_out))
            .ok_or_else(|| {
                SimulationError::InvalidInput(
                    format!("invalid token pair: {token_in}, {token_out}"),
                    None,
                )
            })
    }

    /// Whether a swap paying `asset_out` is quoted: not USDC while the pocket is not the PSM.
    fn check_quoted(&self, asset_out: Asset) -> Result<(), SimulationError> {
        if asset_out == Asset::Usdc && self.pocket != self.psm {
            return Err(SimulationError::RecoverableError(format!(
                "USDC out is not quoted while the pocket {} is not the PSM: the payout is bounded \
                 by the pocket's allowance to the PSM, which is not indexed",
                self.pocket
            )));
        }
        Ok(())
    }

    fn rate(&self) -> Result<U256, SimulationError> {
        self.oracle
            .conversion_rate(self.execution_block_timestamp)
    }

    /// `PSM3.previewSwapExactIn`: `_getSwapQuote(asset_in, asset_out, amount_in, false)`, each
    /// division flooring from left to right.
    fn quote(&self, direction: Direction, amount_in: U256) -> Result<U256, SimulationError> {
        let (asset_in, asset_out) = direction.assets();
        let precision_in = self.holding(asset_in).precision()?;
        let precision_out = self.holding(asset_out).precision()?;
        match direction {
            // `_convertFromSUsds`: amount * rate / 1e27 * assetPrecision / susdsPrecision.
            Direction::SusdsToUsdc | Direction::SusdsToUsds => safe_div_u256(
                safe_mul_u256(safe_mul_u256(amount_in, self.rate()?)? / RAY, precision_out)?,
                precision_in,
            ),
            // `_convertToSUsds`: amount * 1e27 / rate * susdsPrecision / assetPrecision.
            Direction::UsdcToSusds | Direction::UsdsToSusds => safe_div_u256(
                safe_mul_u256(
                    safe_div_u256(safe_mul_u256(amount_in, RAY)?, self.rate()?)?,
                    precision_out,
                )?,
                precision_in,
            ),
            // `_convertOneToOne`: amount * convertAssetPrecision / assetPrecision.
            Direction::UsdcToUsds | Direction::UsdsToUsdc => {
                safe_div_u256(safe_mul_u256(amount_in, precision_out)?, precision_in)
            }
        }
    }

    /// The largest input whose quote pays at most the custodian's balance of `asset_out`. Each
    /// floor step of [`Self::quote`] inverts by [`max_floor_input`], from the output back.
    fn max_amount_in(&self, direction: Direction) -> Result<U256, SimulationError> {
        let (asset_in, asset_out) = direction.assets();
        let max_out = self.holding(asset_out).balance;
        let precision_in = self.holding(asset_in).precision()?;
        let precision_out = self.holding(asset_out).precision()?;
        match direction {
            Direction::SusdsToUsdc | Direction::SusdsToUsds => {
                let converted = max_floor_input(max_out, precision_out, precision_in)?;
                max_floor_input(converted, self.rate()?, RAY)
            }
            Direction::UsdcToSusds | Direction::UsdsToSusds => {
                let shares = max_floor_input(max_out, precision_out, precision_in)?;
                max_floor_input(shares, RAY, self.rate()?)
            }
            Direction::UsdcToUsds | Direction::UsdsToUsdc => {
                max_floor_input(max_out, precision_out, precision_in)
            }
        }
    }

    /// The value of one whole unit of `asset` in USD (USDS), at the oracle's rate for sUSDS.
    fn unit_value(&self, asset: Asset) -> Result<f64, SimulationError> {
        match asset {
            Asset::Usdc | Asset::Usds => Ok(1.0),
            Asset::Susds => Ok(u256_to_f64(self.rate()?)? / 1e27),
        }
    }

    fn apply_component_balances(&mut self, balances: &Balances) -> Result<(), TransitionError> {
        let Some(component_balances) = balances
            .component_balances
            .get(&self.component_id)
        else {
            return Ok(());
        };
        for asset in [Asset::Usdc, Asset::Usds, Asset::Susds] {
            let holding = self.holding_mut(asset);
            if let Some(balance) = component_balances.get(&holding.token.address) {
                holding.balance = U256::try_from_be_slice(balance).ok_or_else(|| {
                    TransitionError::DecodeError(format!(
                        "balance {balance} of {} does not fit 256 bits",
                        holding.token.address
                    ))
                })?;
            }
        }
        Ok(())
    }
}

/// Reads an unsigned big-endian integer attribute that must fit `T`.
pub(super) fn decode_uint<
    T: TryFrom<Bytes, Error = tycho_common::hex_bytes::IntegerFromBytesError>,
>(
    name: &str,
    value: &Bytes,
) -> Result<T, String> {
    T::try_from(value.clone()).map_err(|e| format!("attribute {name}: {e}"))
}

/// Reads the 20-byte `pocket` attribute.
pub(super) fn decode_pocket(value: &Bytes) -> Result<Bytes, String> {
    if value.len() != 20 {
        return Err(format!("attribute pocket: {value} is {} bytes, not 20", value.len()));
    }
    Ok(value.clone())
}

#[typetag::serde]
impl ProtocolSim for SparkPsm3State {
    /// The PSM charges no fee.
    fn fee(&self) -> f64 {
        0.0
    }

    /// The price of one `base` in `quote`: 1 between USDC and USDS, and the oracle's rate for
    /// sUSDS. Rounding is not included.
    fn spot_price(&self, base: &Token, quote: &Token) -> Result<f64, SimulationError> {
        let (asset_quote, asset_base) = self
            .direction(&quote.address, &base.address)?
            .assets();
        self.check_quoted(asset_base)?;
        Ok(self.unit_value(asset_base)? / self.unit_value(asset_quote)?)
    }

    fn get_amount_out(
        &self,
        amount_in: BigUint,
        token_in: &Token,
        token_out: &Token,
    ) -> Result<GetAmountOutResult, SimulationError> {
        let direction = self.direction(&token_in.address, &token_out.address)?;
        let (asset_in, asset_out) = direction.assets();
        self.check_quoted(asset_out)?;
        if amount_in == BigUint::ZERO {
            return Err(SimulationError::InvalidInput(
                "PSM3/invalid-amountIn: amount in is zero".to_string(),
                None,
            ));
        }
        let max_in = self.max_amount_in(direction)?;
        if amount_in > u256_to_biguint(max_in) {
            return Err(SimulationError::RecoverableError(format!(
                "amount in {amount_in} exceeds {max_in}, the largest input the custodian's {} \
                 balance {} pays",
                token_out.symbol,
                self.holding(asset_out).balance
            )));
        }
        // `max_in` fits 256 bits, so `amount_in` does too.
        let amount_in = biguint_to_u256(&amount_in);
        // An input whose output rounds to zero settles on chain, paying nothing.
        let amount_out = self.quote(direction, amount_in)?;

        let mut new_state = self.clone();
        let paid_in = new_state.holding_mut(asset_in);
        paid_in.balance = safe_add_u256(paid_in.balance, amount_in)?;
        let paid_out = new_state.holding_mut(asset_out);
        paid_out.balance = safe_sub_u256(paid_out.balance, amount_out)?;

        Ok(GetAmountOutResult {
            amount: u256_to_biguint(amount_out),
            gas: BigUint::from(direction.gas()),
            new_state: Box::new(new_state),
        })
    }

    /// The largest input whose output the custodian of the token out can pay, and that balance.
    /// Zero for a direction paying USDC while the pocket is not the PSM.
    fn get_limits(
        &self,
        sell_token: Bytes,
        buy_token: Bytes,
    ) -> Result<(BigUint, BigUint), SimulationError> {
        let direction = self.direction(&sell_token, &buy_token)?;
        if self
            .check_quoted(direction.asset_out())
            .is_err()
        {
            return Ok((BigUint::ZERO, BigUint::ZERO));
        }
        Ok((
            u256_to_biguint(self.max_amount_in(direction)?),
            u256_to_biguint(
                self.holding(direction.asset_out())
                    .balance,
            ),
        ))
    }

    /// Applies the oracle's `ssr`, `chi` and `rho`, the `pocket` and the component balances.
    /// Other attributes are ignored.
    fn delta_transition(
        &mut self,
        delta: ProtocolStateDelta,
        _tokens: &HashMap<Bytes, Token>,
        balances: &Balances,
    ) -> Result<(), TransitionError> {
        let attributes = &delta.updated_attributes;
        if let Some(value) = attributes.get("ssr") {
            self.oracle.ssr = decode_uint("ssr", value).map_err(TransitionError::DecodeError)?;
        }
        if let Some(value) = attributes.get("chi") {
            self.oracle.chi = decode_uint("chi", value).map_err(TransitionError::DecodeError)?;
        }
        if let Some(value) = attributes.get("rho") {
            self.oracle.rho = decode_uint("rho", value).map_err(TransitionError::DecodeError)?;
        }
        if let Some(value) = attributes.get("pocket") {
            self.pocket = decode_pocket(value).map_err(TransitionError::DecodeError)?;
        }
        self.apply_component_balances(balances)
    }

    /// Prices are flat up to the balance bound, apart from rounding, so this answers in closed
    /// form rather than with the crate's root search.
    ///
    /// - `TradeLimitPrice` is all or nothing: the `get_limits` input if its quote's average price
    ///   meets the limit exactly, compared in integers, else a zero-amount swap.
    /// - `PoolTargetPrice` is reachable only where the pool already is: a zero-amount swap for a
    ///   target within tolerance of the spot price, an error otherwise.
    fn query_pool_swap(&self, params: &QueryPoolSwapParams) -> Result<PoolSwap, SimulationError> {
        let token_in = params.token_in();
        let token_out = params.token_out();
        let zero_swap = || PoolSwap::new(BigUint::ZERO, BigUint::ZERO, self.clone_box(), None);
        match params.swap_constraint() {
            SwapConstraint::TradeLimitPrice { limit, .. } => {
                let (max_in, _) =
                    self.get_limits(token_in.address.clone(), token_out.address.clone())?;
                if max_in == BigUint::ZERO {
                    return Ok(zero_swap());
                }
                let result = self.get_amount_out(max_in.clone(), token_in, token_out)?;
                // out / in >= numerator / denominator, in raw units.
                if &result.amount * &limit.denominator < &limit.numerator * &max_in {
                    return Ok(zero_swap());
                }
                Ok(PoolSwap::new(max_in, result.amount, result.new_state, None))
            }
            SwapConstraint::PoolTargetPrice { target, tolerance, .. } => {
                let target =
                    price_to_f64_with_decimals(target, token_in.decimals, token_out.decimals)?;
                let spot = self.spot_price(token_in, token_out)?;
                if is_within_tolerance(spot, target, *tolerance) {
                    return Ok(zero_swap());
                }
                Err(SimulationError::InvalidInput(
                    format!("spot price {spot} is size-independent; cannot reach target {target}"),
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

    /// Moves the state to the timestamp of the block a quote executes in. Re-emits when the
    /// conversion rate changed, which it does every second while `ssr` is above one ray.
    fn apply_block(&mut self, block: &BlockContext) -> bool {
        let timestamp = block.timestamp();
        if timestamp == self.execution_block_timestamp {
            return false;
        }
        let before = self.rate().ok();
        self.execution_block_timestamp = timestamp;
        before != self.rate().ok()
    }
}

#[cfg(test)]
mod tests {
    use std::{collections::HashSet, str::FromStr};

    use rstest::rstest;
    use tycho_common::{models::Chain, simulation::protocol_sim::Price};

    use super::*;

    const BASE_PSM: &str = "0x1601843c5e9bc251a3272907010afa41fa18347e";
    const BASE_USDC: &str = "0x833589fcd6edb6e08f4c7c32d4f71b54bda02913";
    const BASE_USDS: &str = "0x820c137fa70c8691f0e44dc420a5e53c168921dc";
    const BASE_SUSDS: &str = "0x5875eee11cf8398102fdad704c9e96607675467a";
    const ARB_PSM: &str = "0x2b05f8e1cacc6974fd79a673a341fe1f58d27266";
    const ARB_USDC: &str = "0xaf88d065e77c8cc2239327c5edb3a432268e5831";
    const ARB_USDS: &str = "0x6491c05a82219b8d1479057361ff1654749b876b";
    const ARB_SUSDS: &str = "0xddb46999f8891663a8f2828d25298f70416d7610";

    /// `getSUSDSData()` at Base block 62720000 (`ssr`, `chi`, `rho`).
    const BASE_PIN: SusdsData = SusdsData {
        ssr: 1_000_000_001_182_641_576_793_209_935,
        chi: 1_116_776_733_559_197_774_125_837_753,
        rho: 1_795_011_779,
    };
    /// The timestamp of Base block 62720000.
    const BASE_PIN_TS: u64 = 1_795_734_375;

    #[derive(Clone, Copy, Debug)]
    enum Chained {
        Base,
        Arbitrum,
    }

    fn token(address: &str, symbol: &str, decimals: u32, chain: Chain) -> Token {
        Token::new(
            &Bytes::from_str(address).unwrap(),
            symbol,
            decimals,
            0,
            &[Some(50_000)],
            chain,
            100,
        )
    }

    fn tokens(chain: Chained) -> [Token; 3] {
        match chain {
            Chained::Base => [
                token(BASE_USDC, "USDC", 6, Chain::Base),
                token(BASE_USDS, "USDS", 18, Chain::Base),
                token(BASE_SUSDS, "sUSDS", 18, Chain::Base),
            ],
            Chained::Arbitrum => [
                token(ARB_USDC, "USDC", 6, Chain::Arbitrum),
                token(ARB_USDS, "USDS", 18, Chain::Arbitrum),
                token(ARB_SUSDS, "sUSDS", 18, Chain::Arbitrum),
            ],
        }
    }

    fn u(value: &str) -> U256 {
        U256::from_str(value).unwrap()
    }

    /// A state of `chain`'s PSM, priced at `timestamp`, holding `[usdc, usds, susds]`.
    fn state(
        chain: Chained,
        oracle: SusdsData,
        timestamp: u64,
        balances: [U256; 3],
    ) -> SparkPsm3State {
        let psm = match chain {
            Chained::Base => BASE_PSM,
            Chained::Arbitrum => ARB_PSM,
        };
        let [usdc, usds, susds] = tokens(chain);
        let [usdc_balance, usds_balance, susds_balance] = balances;
        SparkPsm3State::new(
            psm.to_string(),
            Bytes::from_str(psm).unwrap(),
            Bytes::from_str(psm).unwrap(),
            Holding { token: usdc, balance: usdc_balance },
            Holding { token: usds, balance: usds_balance },
            Holding { token: susds, balance: susds_balance },
            oracle,
            timestamp,
        )
    }

    /// Balances large enough that no golden vector reaches a limit.
    fn deep() -> [U256; 3] {
        [U256::from(10u128.pow(30)); 3]
    }

    fn pair(state: &SparkPsm3State, direction: &str) -> (Token, Token) {
        let find = |symbol: &str| {
            [&state.usdc, &state.usds, &state.susds]
                .into_iter()
                .find(|holding| holding.token.symbol == symbol)
                .unwrap()
                .token
                .clone()
        };
        let (token_in, token_out) = direction.split_once("->").unwrap();
        (find(token_in), find(token_out))
    }

    fn amount_out(
        state: &SparkPsm3State,
        direction: &str,
        amount_in: U256,
    ) -> Result<U256, SimulationError> {
        let (token_in, token_out) = pair(state, direction);
        state
            .get_amount_out(u256_to_biguint(amount_in), &token_in, &token_out)
            .map(|result| biguint_to_u256(&result.amount))
    }

    #[rstest]
    // Base 62720000: `getConversionRate()` (SPEC.md, Limits).
    #[case::base_pin(BASE_PIN, BASE_PIN_TS, "1117731507670253161161207825")]
    // Arbitrum 527850000.
    #[case::arbitrum_pin(
        SusdsData { ssr: 1_000_000_001_182_641_576_793_209_935, chi: 1_116_779_998_449_556_315_506_492_963, rho: 1_795_014_251 },
        1_795_734_274,
        "1117731374160810194823489671"
    )]
    // At `rho` the rate is `chi`.
    #[case::at_rho(BASE_PIN, BASE_PIN.rho, "1116776733559197774125837753")]
    fn conversion_rate_matches_the_oracle(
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
    fn conversion_rate_before_rho_reverts() {
        let err = BASE_PIN
            .conversion_rate(BASE_PIN.rho - 1)
            .unwrap_err();
        assert!(
            matches!(err, SimulationError::RecoverableError(ref m) if m.contains("invalid-timestamp"))
        );
    }

    /// Swap events (`amountIn` -> `amountOut`) and `getSUSDSData()` at their blocks, priced at the
    /// block's timestamp.
    #[rstest]
    // Base test range 28017700-28017950, before the update at 28017850.
    #[case::base_susds_to_usdc(Chained::Base, "sUSDS->USDC", SusdsData { ssr: 1_000_000_001_996_917_783_620_820_123, chi: 1_044_355_266_539_765_343_073_421_532, rho: 1_742_558_975 }, 1_742_824_761, "4971935000000000000", "5195223")] // 28017707 0xc68723d9caa08cc34de3b7d81b69e680f287b1b025800d2aa1cf01898ff441d0
    #[case::base_susds_to_usds(Chained::Base, "sUSDS->USDS", SusdsData { ssr: 1_000_000_001_996_917_783_620_820_123, chi: 1_044_355_266_539_765_343_073_421_532, rho: 1_742_558_975 }, 1_742_824_791, "5445038573036089179074", "5689574006974655681680")] // 28017722 0x4a4c9093dc9ebb07d6fe4f9c366634f4d20d8faa9e912e4111c2e3bfc684582e
    #[case::base_usds_to_usdc(Chained::Base, "USDS->USDC", SusdsData { ssr: 1_000_000_001_996_917_783_620_820_123, chi: 1_044_355_266_539_765_343_073_421_532, rho: 1_742_558_975 }, 1_742_824_817, "19800000000000000000", "19800000")] // 28017735 0x97acb27fce37dbb54eb8c4047cb88e8f1f76f329f087a860852a9f755a3af72b
    #[case::base_usdc_to_usds(Chained::Base, "USDC->USDS", SusdsData { ssr: 1_000_000_001_996_917_783_620_820_123, chi: 1_044_355_266_539_765_343_073_421_532, rho: 1_742_558_975 }, 1_742_824_833, "312055432", "312055432000000000000")] // 28017743 0x1eb840eb6f55877f6d6e4ad93d9e5fffaae0621892d0495b5135d970475868e7
    #[case::base_usds_to_susds(Chained::Base, "USDS->sUSDS", SusdsData { ssr: 1_000_000_001_996_917_783_620_820_123, chi: 1_044_355_266_539_765_343_073_421_532, rho: 1_742_558_975 }, 1_742_824_855, "5194546420807252128", "4971286423414477284")] // 28017754 0x46c76dfe938a69c5e4146eaadea2ef5c5747bf5d5e7c47018f559d453bb056d4
    #[case::base_usdc_to_susds(Chained::Base, "USDC->sUSDS", SusdsData { ssr: 1_000_000_001_996_917_783_620_820_123, chi: 1_044_355_266_539_765_343_073_421_532, rho: 1_742_558_975 }, 1_742_824_857, "20821848", "19926931000000000000")]
    // 28017755 0xcc2f713b9a9f1bb575406af3922517f6158007f80125c26cfe9865c971b3cf58
    // Base, from the oracle update at 28017850 on (a new `ssr`).
    #[case::base_usdc_to_susds_after_update(Chained::Base, "USDC->sUSDS", SusdsData { ssr: 1_000_000_001_395_766_281_313_196_627, chi: 1_044_909_862_541_734_816_608_955_747, rho: 1_742_824_835 }, 1_742_825_047, "20200000", "19331805000000000000")] // 28017850 0x3ce2fa9112cda1d18a3017c2bc0f5ae04113d24353f7c23333fd56846aefe4a7
    #[case::base_susds_to_usdc_after_update(Chained::Base, "sUSDS->USDC", SusdsData { ssr: 1_000_000_001_395_766_281_313_196_627, chi: 1_044_909_862_541_734_816_608_955_747, rho: 1_742_824_835 }, 1_742_825_101, "28710677000000000000", "30000080")] // 28017877 0x7d6bff53ebf34c880325ec88072478b0283585bc554b76475f559787d0afe17b
    #[case::base_susds_to_usds_after_update(Chained::Base, "sUSDS->USDS", SusdsData { ssr: 1_000_000_001_395_766_281_313_196_627, chi: 1_044_909_862_541_734_816_608_955_747, rho: 1_742_824_835 }, 1_742_825_181, "5742120000000000000", "6000000717508591140")]
    // 28017917 0xc9abcaae47fcb2a42d983a4066bc8af8472708586acf59dcdf816eccd7e4c2fa
    // Base, recent (SPEC.md, Quote checks and golden vectors).
    #[case::base_recent_usds_to_usdc(Chained::Base, "USDS->USDC", SusdsData { ssr: 1_000_000_001_182_641_576_793_209_935, chi: 1_116_776_733_559_197_774_125_837_753, rho: 1_795_011_779 }, 1_795_732_432, "582941700000000000000", "582941700")] // 62710284 0x76c1fd1779bbfd864640808288102799ba9bcfb2a6901b9a98aac0f84443e80b
    #[case::base_recent_usdc_to_susds(Chained::Base, "USDC->sUSDS", SusdsData { ssr: 1_000_000_001_182_641_576_793_209_935, chi: 1_116_776_733_559_197_774_125_837_753, rho: 1_795_011_779 }, 1_795_732_456, "1350864900", "1208580018000000000000")] // 62710404 0xe0b0384986a18ad902abae91441ca4c87685d119632a9a10b7a9b658f022969b
    #[case::base_recent_susds_to_usdc(Chained::Base, "sUSDS->USDC", SusdsData { ssr: 1_000_000_001_182_641_576_793_209_935, chi: 1_116_776_733_559_197_774_125_837_753, rho: 1_795_011_779 }, 1_795_732_521, "1208580018000000000000", "1350865003")]
    // 62710730 0xdbd35b77274faf95fcd5fc5e488bc6aa0c37d8d34056d8ddd2bae917a57c19f7
    // Arbitrum test range 525335273-525361768, before and after the update at 525356442.
    #[case::arbitrum_usds_to_usdc(Chained::Arbitrum, "USDS->USDC", SusdsData { ssr: 1_000_000_001_182_641_576_793_209_935, chi: 1_115_187_691_523_774_432_554_099_870, rho: 1_793_807_783 }, 1_795_008_867, "252500000000000000", "252500")] // 525335273 0x8a2bbfb97b6242ca6455d78eb3d0d3ca56b5a90366864749630629282f4c560b
    #[case::arbitrum_usdc_to_usds(Chained::Arbitrum, "USDC->USDS", SusdsData { ssr: 1_000_000_001_182_641_576_793_209_935, chi: 1_115_187_691_523_774_432_554_099_870, rho: 1_793_807_783 }, 1_795_008_911, "252500", "252500000000000000")] // 525335435 0x34547f63ea51250cf9a6e173921eb1aad6df565f70c9c385ab70aa6e13b03eef
    #[case::arbitrum_susds_to_usdc_after_update(Chained::Arbitrum, "sUSDS->USDC", SusdsData { ssr: 1_000_000_001_182_641_576_793_209_935, chi: 1_116_779_998_449_556_315_506_492_963, rho: 1_795_014_251 }, 1_795_014_965, "26862922608000000000000", "30000000000")] // 525357215 0xa0c97bb98677b10d510d411ed03a63a0a9b8d9f3a14a883a9320e65a3892772b
    #[case::arbitrum_usdc_to_susds_after_update(Chained::Arbitrum, "USDC->sUSDS", SusdsData { ssr: 1_000_000_001_182_641_576_793_209_935, chi: 1_116_779_998_449_556_315_506_492_963, rho: 1_795_014_251 }, 1_795_016_230, "2052227061", "1837624474000000000000")] // 525361768 0xda513cd76a2c3d91935712e362d359b1273756d54cd21ce38aa88e6f06e2b7c7
    fn quotes_match_executed_swaps(
        #[case] chain: Chained,
        #[case] direction: &str,
        #[case] oracle: SusdsData,
        #[case] timestamp: u64,
        #[case] amount_in: &str,
        #[case] expected_out: &str,
    ) {
        let mut state = state(chain, oracle, 0, deep());
        state.apply_block(&BlockContext::new(1, timestamp));
        assert_eq!(amount_out(&state, direction, u(amount_in)).unwrap(), u(expected_out));
    }

    /// The custodian balances at Base 62720000 and Arbitrum 527850000 (`[USDC, USDS, sUSDS]`).
    fn pinned(chain: Chained) -> SparkPsm3State {
        match chain {
            Chained::Base => state(
                chain,
                BASE_PIN,
                BASE_PIN_TS,
                [u("999981318284"), u("1397174881735284781209700"), u("3626009143756592620727718")],
            ),
            Chained::Arbitrum => state(
                chain,
                SusdsData {
                    ssr: 1_000_000_001_182_641_576_793_209_935,
                    chi: 1_116_779_998_449_556_315_506_492_963,
                    rho: 1_795_014_251,
                },
                1_795_734_274,
                [u("9999595653470"), u("24451428933244431261850"), u("72215124873980773557486661")],
            ),
        }
    }

    /// `get_limits` against `previewSwapExactIn` at the pinned blocks: the PSM quotes `out_at_max`
    /// for `max_in`, at most the balance, and `out_past_max`, above it, for `max_in + 1`.
    #[rstest]
    #[case::base_usdc_to_usds(
        Chained::Base,
        "USDC->USDS",
        "1397174881735",
        "1397174881735000000000000",
        "1397174881736000000000000"
    )]
    #[case::base_usds_to_usdc(
        Chained::Base,
        "USDS->USDC",
        "999981318284999999999999",
        "999981318284",
        "999981318285"
    )]
    #[case::base_usdc_to_susds(
        Chained::Base,
        "USDC->sUSDS",
        "4052904667077",
        "3626009143756000000000000",
        "3626009143757000000000000"
    )]
    #[case::base_susds_to_usdc(
        Chained::Base,
        "sUSDS->USDC",
        "894652527393912244233951",
        "999981318284",
        "999981318285"
    )]
    #[case::base_usds_to_susds(
        Chained::Base,
        "USDS->sUSDS",
        "4052904667077180002153373",
        "3626009143756592620727718",
        "3626009143756592620727719"
    )]
    #[case::base_susds_to_usds(
        Chained::Base,
        "sUSDS->USDS",
        "1250009391474961826492030",
        "1397174881735284781209700",
        "1397174881735284781209701"
    )]
    #[case::arbitrum_usdc_to_usds(
        Chained::Arbitrum,
        "USDC->USDS",
        "24451428933",
        "24451428933000000000000",
        "24451428934000000000000"
    )]
    #[case::arbitrum_usds_to_usdc(
        Chained::Arbitrum,
        "USDS->USDC",
        "9999595653470999999999999",
        "9999595653470",
        "9999595653471"
    )]
    #[case::arbitrum_usdc_to_susds(
        Chained::Arbitrum,
        "USDC->sUSDS",
        "80717110760589",
        "72215124873980000000000000",
        "72215124873981000000000000"
    )]
    #[case::arbitrum_susds_to_usdc(
        Chained::Arbitrum,
        "sUSDS->USDC",
        "8946331725705266507293880",
        "9999595653470",
        "9999595653471"
    )]
    #[case::arbitrum_usds_to_susds(
        Chained::Arbitrum,
        "USDS->sUSDS",
        "80717110760589035178179917",
        "72215124873980773557486661",
        "72215124873980773557486662"
    )]
    #[case::arbitrum_susds_to_usds(
        Chained::Arbitrum,
        "sUSDS->USDS",
        "21875943986633193001355",
        "24451428933244431261849",
        "24451428933244431261851"
    )]
    fn limits_are_the_largest_input_the_balance_pays(
        #[case] chain: Chained,
        #[case] direction: &str,
        #[case] max_in: &str,
        #[case] out_at_max: &str,
        #[case] out_past_max: &str,
    ) {
        let state = pinned(chain);
        let (token_in, token_out) = pair(&state, direction);
        let (limit_in, limit_out) = state
            .get_limits(token_in.address.clone(), token_out.address.clone())
            .unwrap();
        let balance_out = state
            .holding(state.asset(&token_out.address).unwrap())
            .balance;
        assert_eq!(biguint_to_u256(&limit_in), u(max_in));
        assert_eq!(biguint_to_u256(&limit_out), balance_out);

        assert_eq!(amount_out(&state, direction, u(max_in)).unwrap(), u(out_at_max));
        let direction_ = state
            .direction(&token_in.address, &token_out.address)
            .unwrap();
        let past = u(max_in) + U256::from(1u8);
        assert_eq!(state.quote(direction_, past).unwrap(), u(out_past_max));
        assert!(u(out_past_max) > balance_out);
        assert!(matches!(
            amount_out(&state, direction, past),
            Err(SimulationError::RecoverableError(_))
        ));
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
    }

    /// For random oracle data, timestamps and balances, in every direction: the quote at the
    /// limit pays at most the balance, the quote one unit past it pays more, and `get_amount_out`
    /// agrees on both sides.
    #[test]
    fn limits_bound_quotes_exactly_on_random_states() {
        let mut rng = SplitMix(7);
        let directions = [
            "USDC->USDS",
            "USDS->USDC",
            "USDC->sUSDS",
            "sUSDS->USDC",
            "USDS->sUSDS",
            "sUSDS->USDS",
        ];
        for _ in 0..2_000 {
            // `ssr` from one ray up to 1e-7 per second above it; `chi` from 1 to 2 rays.
            let ssr = 10u128.pow(27) + bounded(&mut rng, 100_000_000_000_000_000_000);
            let chi = 10u128.pow(27) + bounded(&mut rng, 10u128.pow(27));
            let rho = 1_700_000_000 + rng.next() % 100_000_000;
            let elapsed = rng.next() % 3_000_000;
            let balances = [rng.below_bits(48), rng.below_bits(90), rng.below_bits(90)];
            let state = state(Chained::Base, SusdsData { ssr, chi, rho }, rho + elapsed, balances);
            for direction in directions {
                let (token_in, token_out) = pair(&state, direction);
                let (max_in, max_out) = state
                    .get_limits(token_in.address.clone(), token_out.address.clone())
                    .unwrap();
                let max_in = biguint_to_u256(&max_in);
                let max_out = biguint_to_u256(&max_out);
                let parsed = state
                    .direction(&token_in.address, &token_out.address)
                    .unwrap();
                let past = max_in + U256::from(1u8);
                assert!(state.quote(parsed, max_in).unwrap() <= max_out, "{direction} {state:?}");
                assert!(state.quote(parsed, past).unwrap() > max_out, "{direction} {state:?}");
                if !max_in.is_zero() {
                    assert!(amount_out(&state, direction, max_in).is_ok(), "{direction}");
                }
                assert!(amount_out(&state, direction, past).is_err(), "{direction}");
            }
        }
    }

    fn bounded(rng: &mut SplitMix, bound: u128) -> u128 {
        (u128::from(rng.next()) << 64 | u128::from(rng.next())) % bound
    }

    #[test]
    fn usdc_to_susds_pays_whole_multiples_of_1e12() {
        let state = pinned(Chained::Base);
        let outputs: HashSet<U256> = (1_000_000u64..1_000_100)
            .map(|amount| amount_out(&state, "USDC->sUSDS", U256::from(amount)).unwrap())
            .collect();
        for out in &outputs {
            assert_eq!(*out % U256::from(10u64.pow(12)), U256::ZERO);
        }
        // 100 consecutive inputs of 1 USDC-wei each move the output by whole 1e12 steps only.
        assert!(outputs.len() > 1);
    }

    #[rstest]
    #[case::usds_below_one_usdc_wei("USDS->USDC", "999999999999")]
    #[case::one_susds_wei_to_usdc("sUSDS->USDC", "1")]
    fn an_input_whose_output_rounds_to_zero_quotes_zero(
        #[case] direction: &str,
        #[case] amount_in: &str,
    ) {
        let state = pinned(Chained::Base);
        let (token_in, token_out) = pair(&state, direction);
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
        assert_eq!(
            new_state
                .holding(state.asset(&token_in.address).unwrap())
                .balance,
            state
                .holding(state.asset(&token_in.address).unwrap())
                .balance +
                u(amount_in)
        );
    }

    #[test]
    fn a_zero_input_is_refused() {
        let state = pinned(Chained::Base);
        let (token_in, token_out) = pair(&state, "USDC->USDS");
        let err = state
            .get_amount_out(BigUint::ZERO, &token_in, &token_out)
            .unwrap_err();
        assert!(matches!(err, SimulationError::InvalidInput(..)));
    }

    #[test]
    fn a_swap_moves_both_balances() {
        let state = pinned(Chained::Base);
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
        assert_eq!(new_state.susds.balance, state.susds.balance - biguint_to_u256(&result.amount));
        assert_eq!(new_state.usds.balance, state.usds.balance);
        assert_eq!(result.gas, BigUint::from(USDC_TO_SUSDS_GAS));
    }

    /// Base block 49617627's `setSUSDSData` keeps `ssr` and moves `chi` and `rho` so that the rate
    /// at the block steps down by 4178 wei (FALSIFY.md O5). The state takes the new triple rather
    /// than extrapolating the old one.
    #[test]
    fn an_oracle_update_can_step_the_rate_down() {
        let ssr = 1_000_000_001_096_988_989_836_188_433;
        let before =
            SusdsData { ssr, chi: 1_103_935_849_059_635_208_099_476_332, rho: 1_784_817_803 };
        let timestamp = 1_786_024_601;
        let mut state = state(Chained::Base, before, timestamp, deep());
        let old_rate = state.rate().unwrap();
        let sold = u("1000000000000000000000000");
        let old_out = amount_out(&state, "sUSDS->USDS", sold).unwrap();

        let delta = ProtocolStateDelta {
            component_id: BASE_PSM.to_string(),
            updated_attributes: HashMap::from([
                (
                    "chi".to_string(),
                    Bytes::from(u("1105397782908346508715232681").to_be_bytes_trimmed_vec()),
                ),
                ("rho".to_string(), Bytes::from(1_786_024_211u64.to_be_bytes().to_vec())),
            ]),
            deleted_attributes: HashSet::new(),
        };
        state
            .delta_transition(delta, &HashMap::new(), &Balances::default())
            .unwrap();
        assert_eq!(old_rate - state.rate().unwrap(), U256::from(4178u16));
        assert!(amount_out(&state, "sUSDS->USDS", sold).unwrap() < old_out);
    }

    #[test]
    fn apply_block_prices_at_the_execution_timestamp() {
        let mut pinned_state = pinned(Chained::Base);
        let before =
            amount_out(&pinned_state, "sUSDS->USDS", u("1000000000000000000000000")).unwrap();
        assert!(!pinned_state.apply_block(&BlockContext::new(62_720_000, BASE_PIN_TS)));
        assert!(pinned_state.apply_block(&BlockContext::new(62_720_001, BASE_PIN_TS + 1)));
        assert!(!pinned_state.apply_block(&BlockContext::new(62_720_001, BASE_PIN_TS + 1)));
        let after =
            amount_out(&pinned_state, "sUSDS->USDS", u("1000000000000000000000000")).unwrap();
        assert!(after > before);
        // At one ray per second the rate never moves, so nothing is re-emitted.
        let mut flat = state(
            Chained::Base,
            SusdsData { ssr: 10u128.pow(27), ..BASE_PIN },
            BASE_PIN_TS,
            deep(),
        );
        assert!(!flat.apply_block(&BlockContext::new(1, BASE_PIN_TS + 100)));
    }

    #[test]
    fn delta_transition_applies_attributes_and_balances_and_ignores_others() {
        let mut state = pinned(Chained::Base);
        let new_pocket = "0x00000000000000000000000000000000000000aa";
        let delta = ProtocolStateDelta {
            component_id: BASE_PSM.to_string(),
            updated_attributes: HashMap::from([
                (
                    "ssr".to_string(),
                    Bytes::from(u("1000000001395766281313196627").to_be_bytes_trimmed_vec()),
                ),
                ("pocket".to_string(), Bytes::from_str(new_pocket).unwrap()),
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
        assert_eq!(state.oracle.ssr, 1_000_000_001_395_766_281_313_196_627);
        assert_eq!(state.pocket, Bytes::from_str(new_pocket).unwrap());
        assert_eq!(state.usds.balance, U256::from(7u8));
        assert_eq!(state.usdc.balance, u("999981318284"));
    }

    #[rstest]
    #[case::ssr_wider_than_u128("ssr", Bytes::from(vec![1u8; 17]))]
    #[case::rho_wider_than_u64("rho", Bytes::from(vec![1u8; 9]))]
    #[case::short_pocket("pocket", Bytes::from(vec![1u8; 19]))]
    fn delta_transition_rejects_values_of_the_wrong_width(
        #[case] name: &str,
        #[case] value: Bytes,
    ) {
        let mut state = pinned(Chained::Base);
        let delta = ProtocolStateDelta {
            component_id: BASE_PSM.to_string(),
            updated_attributes: HashMap::from([(name.to_string(), value)]),
            deleted_attributes: HashSet::new(),
        };
        let err = state
            .delta_transition(delta, &HashMap::new(), &Balances::default())
            .unwrap_err();
        assert!(matches!(err, TransitionError::DecodeError(_)));
    }

    /// While the pocket is not the PSM, every method refuses the directions paying USDC and still
    /// quotes the others.
    #[test]
    fn usdc_out_is_refused_while_the_pocket_is_not_the_psm() {
        let mut state = pinned(Chained::Base);
        state.pocket = Bytes::from_str("0x00000000000000000000000000000000000000aa").unwrap();
        for direction in ["USDS->USDC", "sUSDS->USDC"] {
            let (token_in, token_out) = pair(&state, direction);
            assert_eq!(
                state
                    .get_limits(token_in.address.clone(), token_out.address.clone())
                    .unwrap(),
                (BigUint::ZERO, BigUint::ZERO)
            );
            assert!(matches!(
                state.get_amount_out(BigUint::from(1_000_000u64), &token_in, &token_out),
                Err(SimulationError::RecoverableError(_))
            ));
            assert!(matches!(
                state.spot_price(&token_out, &token_in),
                Err(SimulationError::RecoverableError(_))
            ));
        }
        for direction in ["USDC->USDS", "USDC->sUSDS", "USDS->sUSDS", "sUSDS->USDS"] {
            let (token_in, token_out) = pair(&state, direction);
            let (max_in, _) = state
                .get_limits(token_in.address.clone(), token_out.address.clone())
                .unwrap();
            assert!(max_in > BigUint::ZERO);
            assert!(state
                .get_amount_out(max_in, &token_in, &token_out)
                .is_ok());
            assert!(state
                .spot_price(&token_out, &token_in)
                .is_ok());
        }
    }

    #[test]
    fn a_token_outside_the_psm_or_the_same_token_twice_is_refused() {
        let state = pinned(Chained::Base);
        let [usdc, ..] = tokens(Chained::Base);
        let other = token("0x0000000000000000000000000000000000000001", "X", 18, Chain::Base);
        for (token_in, token_out) in [(&usdc, &other), (&usdc, &usdc)] {
            assert!(matches!(
                state.get_amount_out(BigUint::from(1u8), token_in, token_out),
                Err(SimulationError::InvalidInput(..))
            ));
            assert!(matches!(
                state.get_limits(token_in.address.clone(), token_out.address.clone()),
                Err(SimulationError::InvalidInput(..))
            ));
            assert!(matches!(
                state.spot_price(token_out, token_in),
                Err(SimulationError::InvalidInput(..))
            ));
        }
    }

    #[test]
    fn spot_prices_follow_the_rate() {
        let state = pinned(Chained::Base);
        let [usdc, usds, susds] = tokens(Chained::Base);
        let rate = 1.117_731_507_670_253_2;
        assert_eq!(state.spot_price(&usdc, &usds).unwrap(), 1.0);
        assert!((state.spot_price(&susds, &usdc).unwrap() - rate).abs() < 1e-12);
        assert!((state.spot_price(&usds, &susds).unwrap() - 1.0 / rate).abs() < 1e-12);
        assert_eq!(state.fee(), 0.0);
    }

    #[test]
    fn trade_limit_price_takes_the_whole_limit_or_nothing() {
        let state = pinned(Chained::Base);
        let [_, usds, susds] = tokens(Chained::Base);
        let (max_in, _) = state
            .get_limits(susds.address.clone(), usds.address.clone())
            .unwrap();
        // 1.1177 USDS per sUSDS clears a limit of 1.1 and misses one of 1.2.
        for (numerator, filled) in [(11u8, true), (12, false)] {
            let params = QueryPoolSwapParams::new(
                susds.clone(),
                usds.clone(),
                SwapConstraint::TradeLimitPrice {
                    limit: Price::new(BigUint::from(numerator), BigUint::from(10u8)),
                    tolerance: 0.0,
                    min_amount_in: None,
                    max_amount_in: None,
                },
            );
            let swap = state.query_pool_swap(&params).unwrap();
            let expected = if filled { max_in.clone() } else { BigUint::ZERO };
            assert_eq!(swap.amount_in(), &expected);
        }
    }

    #[test]
    fn serde_round_trips() {
        let state = pinned(Chained::Arbitrum);
        let boxed: Box<dyn ProtocolSim> = Box::new(state.clone());
        let json = serde_json::to_string(&boxed).unwrap();
        let back: Box<dyn ProtocolSim> = serde_json::from_str(&json).unwrap();
        assert!(back.eq(&state));
    }
}
