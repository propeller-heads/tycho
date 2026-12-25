//! [`CurveState`] — a hybrid Curve pool: pure-Rust quote math (`curve_math::Pool`) over state read
//! from the locally indexed VM storage.
use std::any::Any;

use alloy::primitives::{Address as AlloyAddress, U256};
use num_bigint::{BigUint, ToBigUint};
use serde::{Deserialize, Serialize};
use tracing::{debug, info};
use tycho_common::{
    dto::ProtocolStateDelta,
    models::token::Token,
    simulation::{
        errors::{SimulationError, TransitionError},
        protocol_sim::{
            Balances, GetAmountOutResult, PoolSwap, Price, ProtocolSim, QueryPoolSwapParams,
            SwapConstraint, U256Limbs,
        },
    },
    Bytes,
};

use crate::{
    evm::{
        engine_db::{create_engine, SHARED_TYCHO_DB},
        protocol::{
            curve::{
                adapter::{build_pool, CurveVariant},
                math::Pool,
                policy::{reported_edge, CurvePolicy, GrantFee},
                pool_memo::{Fraction, PoolMemo},
                swap_to_price::{
                    check_coins, crypto_exchange, stable_invariant, swap_to_price_crypto, Exchange,
                    NormalizedStablePool, SwapToPriceError, TargetBand, TargetPriceSwap,
                },
                vm,
            },
            u256_num::{biguint_to_uint, u256_to_biguint, u256_to_f64},
        },
    },
    utils::decimals_exponent,
};

/// Curve fee denominator (`10^10`); both StableSwap `fee` and CryptoSwap `mid_fee` use it.
const FEE_DENOMINATOR: f64 = 1e10;
/// Representative gas cost of a StableSwap exchange.
const STABLESWAP_GAS: u64 = 150_000;
/// Representative gas cost of a legacy CryptoSwap exchange (heavier math + price oracle update).
/// Swaps through Curve executors on Ethereum cost up to 367k for TwoCrypto V1 pools and up to 263k
/// for tricrypto2.
const CRYPTOSWAP_GAS: u64 = 350_000;
/// Representative gas cost of a TwoCrypto-NG or TriCrypto-NG factory pool exchange. Swaps through
/// Curve executors on Ethereum cost 79k to 261k on TwoCrypto-NG pools, most of them 125k to 175k,
/// and 67k to 164k on TriCrypto-NG pools.
const CRYPTO_NG_GAS: u64 = 180_000;
/// Policy version whose granted swaps pay the granted fee.
const GRANTED_POLICY_VERSION: u64 = 1;
/// Policy version whose granted swaps are checked against a Pyth report.
const REPORTED_POLICY_VERSION: u64 = 2;
/// Gas a grant adds to an exchange: the policy's `submit_grant` costs 45k on Ethereum. The policy's
/// fee hook runs inside the exchange.
const GRANT_GAS: u64 = 50_000;
/// Gas that delivering the swap's Pyth report to `PythReportBank` adds to a granted swap on a
/// policy of version 2. An estimate: the 60,874 gas of a delivery in its own transaction, less the
/// 21,000 base gas of that transaction. Re-measure once the executor that delivers the report
/// inside the swap runs on a fork.
const REPORT_DELIVERY_GAS: u64 = 39_874;
/// The lowest fee a Twocrypto pool charges for its policy, in units of 1e-10: `MIN_FEE`, 0.1 bp.
const POOL_MIN_FEE: u64 = 100_000;
/// The highest fee a Twocrypto pool charges for its policy, in units of 1e-10: `MAX_FEE`, 100%.
const POOL_MAX_FEE: u64 = 10_000_000_000;
/// Width of the price band that [`ProtocolSim::query_supply_to_price`] solves a StableSwap pool
/// to, as a fraction of the target. A pool with a dynamic fee gets a wider band.
const STABLE_SUPPLY_TOLERANCE: f64 = 1e-11;
/// The band width for a CryptoSwap pool, whose spot price is itself a numerical estimate.
const CRYPTO_SUPPLY_TOLERANCE: f64 = 1e-9;

/// A single Curve pool quoted via `curve_math`.
///
/// `tokens` and `decimals` are ordered to match the pool's coin indices, so a token address maps
/// directly to a `curve_math` coin index. State (`pool`) is rebuilt from the VM on every
/// `delta_transition`.
///
/// StableSwap exchanges update pricing balances net of admin fees and recompute `D` on the
/// next quote. CryptoSwap updates balances only, holding `D` and `price_scale` fixed: re-quoting
/// the same CryptoSwap pool is approximate because execution updates these via `tweak_price`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CurveState {
    /// Pool contract address (the Tycho component id).
    pool_address: Bytes,
    /// Coin addresses in pool index order.
    tokens: Vec<Bytes>,
    /// Coin decimals in pool index order.
    decimals: Vec<u8>,
    /// Resolved math variant.
    variant: CurveVariant,
    /// Constructed math pool used for quoting.
    pool: Pool,
    /// Admin share scaled by 1e10. Absent in old snapshots; legacy StableSwap must refresh.
    #[serde(default)]
    admin_fee: Option<U256>,
    /// The pool's policy contract.
    #[serde(default)]
    policy: CurvePolicy,
    /// How quotes price a swap.
    #[serde(default)]
    pricing: Pricing,
    /// The invariant, spot prices and upper probes that repeated queries on this state recompute.
    #[serde(skip)]
    memo: PoolMemo,
}

/// How a [`CurveState`] prices a swap.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
enum Pricing {
    /// At the pool's own fee.
    #[default]
    Public,
    /// At the policy's `min_fee`, with the gas of the grant, while the policy gives grants.
    /// At the pool's own fee otherwise.
    Exclusive,
}

/// The grant rules of a policy version that [`CurveState`] prices.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum GrantRules {
    /// Version 1: a granted swap pays the granted fee, at least `min_fee`.
    Granted,
    /// Version 2: a granted swap pays the granted fee, or a share of its edge at a Pyth report
    /// when it is toxic. The swap's transaction delivers the report.
    Reported,
}

impl GrantRules {
    /// The gas that a grant under these rules adds to an exchange.
    fn gas(self) -> u64 {
        match self {
            Self::Granted => GRANT_GAS,
            Self::Reported => GRANT_GAS + REPORT_DELIVERY_GAS,
        }
    }
}

/// A granted swap on a pool whose policy checks grants against a Pyth report, quoted by
/// [`CurveState::get_amount_out_with_report`].
#[derive(Debug)]
pub struct ReportedAmountOut {
    /// The fee that the policy charges the swap.
    pub fee: GrantFee,
    /// The output at that fee, the gas of the swap with its grant and the delivery of its report,
    /// and the state after the swap.
    pub result: GetAmountOutResult,
}

impl CurveState {
    /// Construct a pool with its admin fee share (scaled by 1e10). Legacy StableSwap requires
    /// `Some(admin_fee)` to quote; NG uses its fixed 50% share and CryptoSwap ignores this field.
    pub fn new(
        pool_address: Bytes,
        tokens: Vec<Bytes>,
        decimals: Vec<u8>,
        variant: CurveVariant,
        pool: Pool,
        admin_fee: Option<U256>,
    ) -> Self {
        Self {
            pool_address,
            tokens,
            decimals,
            variant,
            pool,
            admin_fee,
            policy: CurvePolicy::default(),
            pricing: Pricing::Public,
            memo: PoolMemo::default(),
        }
    }

    /// Sets the pool's policy contract.
    pub fn with_policy(mut self, policy: CurvePolicy) -> Self {
        self.policy = policy;
        self
    }

    /// The pool's policy contract and the terms of its grants.
    pub fn policy(&self) -> &CurvePolicy {
        &self.policy
    }

    /// Returns a copy that quotes swaps with a grant from the pool's policy: at the policy's
    /// `min_fee`, with the gas of the grant. `None` for a StableSwap pool, an unsupported policy
    /// version, a killed policy or a zero `min_fee`. Ignores who signs the grants.
    ///
    /// A policy of version 2 is supported on a TwoCryptoNG pool only. Its swaps also pay the gas of
    /// delivering their Pyth report, and the copy's output at `min_fee` is the most a grant can
    /// give: [`Self::get_amount_out_with_report`] applies the grant fee and the toxic rule.
    ///
    /// While a later policy update stops the grants, the copy quotes at the pool's own fee.
    pub fn exclusive_view(&self) -> Option<Self> {
        if !self.can_grant() {
            return None;
        }
        let mut view = Self { pricing: Pricing::Exclusive, ..self.clone() };
        self.apply_grant(&mut view.pool)?;
        Some(view)
    }

    /// Whether quotes price a swap with a grant from the policy.
    pub fn is_exclusive_view(&self) -> bool {
        self.pricing == Pricing::Exclusive && self.can_grant()
    }

    /// Quotes a granted swap of `amount_in` on a pool whose policy checks grants against a Pyth
    /// report (version 2), with the fee the pool charges on chain: the granted fee `granted_fee`,
    /// at least the policy's `min_fee`, or the policy's gain share of the swap's edge at
    /// `report_price` when the LPs would lose more than the toxic margin there. The pool then
    /// bounds the fee by its own `MIN_FEE` and `MAX_FEE`.
    ///
    /// `granted_fee` is in units of 1e-10. `report_price` is the price of the pool's coin 1 in coin
    /// 0 at the report the swap delivers, with 18 decimals; the policy counts coin 0 as the
    /// report's quote currency. The gas includes the grant and the delivery of the report. Works on
    /// the pool and on its exclusive view alike.
    ///
    /// # Errors
    ///
    /// [`SimulationError::InvalidInput`] when the policy does not check grants against a report, it
    /// is killed or its `min_fee` is zero, a token is not a coin of the pool, or the swap cannot be
    /// valued at `report_price`: the value overflows or the pool's price scale is zero.
    /// [`SimulationError::RecoverableError`] when the pool math fails.
    pub fn get_amount_out_with_report(
        &self,
        amount_in: &BigUint,
        token_in: &Token,
        token_out: &Token,
        granted_fee: U256,
        report_price: U256,
    ) -> Result<ReportedAmountOut, SimulationError> {
        let Some(GrantRules::Reported) = self.grant_rules() else {
            return Err(SimulationError::InvalidInput(
                format!(
                    "curve pool {} has no live grant policy that checks a Pyth report",
                    self.pool_address
                ),
                None,
            ));
        };
        let i = self.coin_index(&token_in.address)?;
        let j = self.coin_index(&token_out.address)?;
        let dx = biguint_to_uint(amount_in)?;

        let swap = self
            .pool
            .scaled_swap(i, j, dx)
            .ok_or_else(|| {
                SimulationError::RecoverableError(format!(
                    "curve get_amount_out failed for {}",
                    self.pool_address
                ))
            })?;
        let edge = reported_edge(&swap, report_price, i).ok_or_else(|| {
            SimulationError::InvalidInput(
                format!(
                    "cannot value a swap on curve pool {} at report price {report_price}: the \
                     value overflows or the pool's price scale is zero",
                    self.pool_address
                ),
                None,
            )
        })?;
        let fee = self
            .policy
            .reported_fee(granted_fee, edge);

        let mut pool = self.pool.clone();
        let charged = fee
            .value()
            .clamp(U256::from(POOL_MIN_FEE), U256::from(POOL_MAX_FEE));
        set_fixed_fee(&mut pool, charged).ok_or_else(|| {
            SimulationError::FatalError(format!(
                "curve pool {} has a policy of version 2 but no CryptoSwap fee",
                self.pool_address
            ))
        })?;
        let exchange = crypto_exchange(&pool, i, j, dx).ok_or_else(|| {
            SimulationError::RecoverableError(format!(
                "curve get_amount_out failed for {}",
                self.pool_address
            ))
        })?;
        let new_state = self.state_after(&exchange)?;
        let gas = self.exchange_gas() + GrantRules::Reported.gas();
        Ok(ReportedAmountOut {
            fee,
            result: GetAmountOutResult::new(
                u256_to_biguint(exchange.amount_out),
                gas.to_biguint()
                    .expect("u64 fits in BigUint"),
                Box::new(new_state),
            ),
        })
    }

    /// Whether the policy gives grants this code can price.
    fn can_grant(&self) -> bool {
        self.grant_rules().is_some()
    }

    /// The rules of the policy's grants. `None` while the policy gives no grants this code can
    /// price: an unsupported version, a version-2 policy on a pool other than TwoCryptoNG, a killed
    /// policy or a zero `min_fee`.
    fn grant_rules(&self) -> Option<GrantRules> {
        if self.policy.is_killed() || self.policy.min_fee().is_zero() {
            return None;
        }
        let version = self.policy.version();
        if version == U256::from(GRANTED_POLICY_VERSION) {
            Some(GrantRules::Granted)
        } else if version == U256::from(REPORTED_POLICY_VERSION) &&
            self.variant == CurveVariant::TwoCryptoNG
        {
            Some(GrantRules::Reported)
        } else {
            None
        }
    }

    /// Sets the fee of every swap on `pool` to the policy's `min_fee`. `None` if the policy gives
    /// no grants or `pool` is a StableSwap pool.
    fn apply_grant(&self, pool: &mut Pool) -> Option<()> {
        if !self.can_grant() {
            return None;
        }
        set_fixed_fee(pool, self.policy.min_fee())
    }

    fn admin_fee(&self) -> Result<U256, SimulationError> {
        if self.variant == CurveVariant::StableSwapNG {
            return Ok(U256::from(5_000_000_000u64));
        }
        self.admin_fee.ok_or_else(|| {
            SimulationError::RecoverableError(format!(
                "Missing Curve admin fee for {}; refresh the pool state",
                self.pool_address
            ))
        })
    }

    fn coin_index(&self, token: &Bytes) -> Result<usize, SimulationError> {
        self.tokens
            .iter()
            .position(|t| t == token)
            .ok_or_else(|| {
                SimulationError::InvalidInput(
                    format!("token {token} is not a coin of curve pool {}", self.pool_address),
                    None,
                )
            })
    }

    fn is_crypto(&self) -> bool {
        matches!(
            self.variant,
            CurveVariant::TwoCryptoV1 |
                CurveVariant::TwoCryptoNG |
                CurveVariant::TwoCryptoStable |
                CurveVariant::TriCryptoV1 |
                CurveVariant::TriCryptoNG
        )
    }

    fn gas_estimate(&self) -> u64 {
        let gas = self.exchange_gas();
        match (self.pricing, self.grant_rules()) {
            (Pricing::Exclusive, Some(rules)) => gas + rules.gas(),
            (Pricing::Exclusive, None) | (Pricing::Public, _) => gas,
        }
    }

    /// The gas of an exchange without a grant.
    fn exchange_gas(&self) -> u64 {
        match self.variant {
            CurveVariant::StableSwapV0 |
            CurveVariant::StableSwapV1 |
            CurveVariant::StableSwapV2 |
            CurveVariant::StableSwapSTETH |
            CurveVariant::StableSwapALend |
            CurveVariant::StableSwapNG |
            CurveVariant::StableSwapMeta => STABLESWAP_GAS,
            CurveVariant::TwoCryptoNG |
            CurveVariant::TwoCryptoStable |
            CurveVariant::TriCryptoNG => CRYPTO_NG_GAS,
            CurveVariant::TwoCryptoV1 | CurveVariant::TriCryptoV1 => CRYPTOSWAP_GAS,
        }
    }

    /// The StableSwap invariant `D` of the pool, computed once per state. `None` for a CryptoSwap
    /// pool.
    fn cached_stable_invariant(&self) -> Option<U256> {
        if self.is_crypto() {
            return None;
        }
        self.memo
            .invariant(|| stable_invariant(&self.pool))
    }

    /// The pool's spot price from coin `i` to coin `j` as an exact fraction.
    fn spot_fraction(&self, i: usize, j: usize) -> Option<Fraction> {
        if self.is_crypto() {
            return self.pool.spot_price(i, j);
        }
        match NormalizedStablePool::new(&self.pool, U256::ZERO, self.cached_stable_invariant()) {
            Ok(pool) => pool.spot_price(i, j),
            Err(SwapToPriceError::UnsupportedVariant) => self.pool.spot_price(i, j),
            Err(_) => None,
        }
    }

    /// The output of selling `dx` of coin `i` for coin `j` and the pool balances after it.
    fn exchange(&self, i: usize, j: usize, dx: U256) -> Result<Exchange, SimulationError> {
        if self.is_crypto() {
            return crypto_exchange(&self.pool, i, j, dx).ok_or_else(|| {
                SimulationError::RecoverableError(format!(
                    "curve get_amount_out failed for {}",
                    self.pool_address
                ))
            });
        }
        NormalizedStablePool::new(&self.pool, self.admin_fee()?, self.cached_stable_invariant())
            .ok()
            .and_then(|pool| pool.exchange(i, j, dx))
            .ok_or_else(|| {
                SimulationError::RecoverableError(format!(
                    "curve exchange accounting failed for {}",
                    self.pool_address
                ))
            })
    }

    /// The state after `exchange` moved the pool balances.
    fn state_after(&self, exchange: &Exchange) -> Result<Self, SimulationError> {
        let mut next = self.clone();
        for (index, balance) in exchange.balances.iter().enumerate() {
            next.pool
                .set_balance(index, *balance)
                .map_err(|e| SimulationError::FatalError(e.to_string()))?;
        }
        Ok(next)
    }

    /// Runs the native solver for coins `i` and `j`. `admin_fee` is the admin share of the output
    /// fee of a StableSwap pool and is ignored for CryptoSwap.
    fn native_swap_to_price(
        &self,
        i: usize,
        j: usize,
        band: TargetBand,
        admin_fee: U256,
    ) -> Result<TargetPriceSwap, SwapToPriceError> {
        let coins = self.pool.balances().len();
        check_coins(coins, i, j)?;
        let memo = self.memo.pair(coins, i, j);
        if self.is_crypto() {
            return swap_to_price_crypto(&self.pool, i, j, band, memo);
        }
        NormalizedStablePool::new(&self.pool, admin_fee, self.cached_stable_invariant())?
            .swap_to_price(i, j, &band, memo)
    }

    /// The admin fee that the native solver prices a swap with.
    fn solver_admin_fee(&self) -> Result<U256, SimulationError> {
        if self.is_crypto() {
            Ok(U256::ZERO)
        } else {
            self.admin_fee()
        }
    }

    /// Finds the swap to `target` with the native solver. Returns `None` when the target does not
    /// fit in U256 or the pool has more coins than the solver holds. Also returns `None`, and logs
    /// the reason, when the solver's math fails.
    fn swap_to_target_price(
        &self,
        token_in: &Token,
        token_out: &Token,
        target: &Price,
        tolerance: f64,
    ) -> Result<Option<PoolSwap>, SimulationError> {
        let i = self.coin_index(&token_in.address)?;
        let j = self.coin_index(&token_out.address)?;
        if target.numerator.bits() > 256 || target.denominator.bits() > 256 {
            return Ok(None);
        }
        let target_num = biguint_to_uint(&target.numerator)?;
        let target_den = biguint_to_uint(&target.denominator)?;
        let admin_fee = self.solver_admin_fee()?;

        let solved = TargetBand::new(target_num, target_den, tolerance)
            .and_then(|band| self.native_swap_to_price(i, j, band, admin_fee));
        match solved {
            Ok(swap) => {
                if swap.amount_in.is_zero() {
                    let swap = PoolSwap::new(BigUint::ZERO, BigUint::ZERO, self.clone_box(), None);
                    return Ok(Some(swap));
                }
                let new_state = self.state_after(&swap.exchange)?;
                Ok(Some(PoolSwap::new(
                    u256_to_biguint(swap.amount_in),
                    u256_to_biguint(swap.exchange.amount_out),
                    Box::new(new_state),
                    None,
                )))
            }
            Err(SwapToPriceError::TargetAboveSpot) => {
                let spot = self.spot_price(token_in, token_out)?;
                let decimal_adjustment =
                    10f64.powi(decimals_exponent(token_in.decimals, token_out.decimals)?);
                let target =
                    u256_to_f64(target_num)? / u256_to_f64(target_den)? * decimal_adjustment;
                Err(SimulationError::InvalidInput(
                    format!("Target price {target} is above spot price {spot}"),
                    None,
                ))
            }
            Err(SwapToPriceError::TargetBelowLimit) => Err(SimulationError::InvalidInput(
                format!(
                    "Target price below reachable limit for curve pool {pool}",
                    pool = self.pool_address
                ),
                None,
            )),
            Err(err @ SwapToPriceError::InvalidInput(_)) => Err(SimulationError::InvalidInput(
                format!("{err} for curve pool {pool}", pool = self.pool_address),
                None,
            )),
            Err(SwapToPriceError::UnsupportedVariant) => Ok(None),
            Err(err @ SwapToPriceError::MathFailed) => {
                debug!(
                    pool = %self.pool_address,
                    %err,
                    "Curve native swap-to-price failed; using the numerical search"
                );
                Ok(None)
            }
        }
    }

    /// Answers [`ProtocolSim::query_supply_to_price`] with the numerical search, for the pools
    /// that the native solver cannot answer.
    fn supply_to_price_by_search(
        &self,
        token_in: &Token,
        token_out: &Token,
        target: Price,
    ) -> Result<Option<(U256Limbs, U256Limbs)>, SimulationError> {
        let params = QueryPoolSwapParams::new(
            token_in.clone(),
            token_out.clone(),
            SwapConstraint::PoolTargetPrice {
                target,
                tolerance: 0.0,
                min_amount_in: None,
                max_amount_in: None,
            },
        );
        let to_limbs = |amount: &BigUint| {
            biguint_to_uint::<256, 4>(amount).map_or([u64::MAX; 4], |value| *value.as_limbs())
        };
        match crate::evm::query_pool_swap::query_pool_swap(self, &params) {
            Ok(swap) if *swap.amount_out() == BigUint::ZERO => Ok(None),
            Ok(swap) => Ok(Some((to_limbs(swap.amount_in()), to_limbs(swap.amount_out())))),
            Err(SimulationError::InvalidInput(_, _)) => Ok(None),
            Err(err) => Err(err),
        }
    }
}

/// Sets the fee of every swap on a CryptoSwap pool, in units of 1e-10. `None` for a StableSwap
/// pool.
fn set_fixed_fee(pool: &mut Pool, fee: U256) -> Option<()> {
    match pool {
        Pool::TwoCryptoV1 { mid_fee, out_fee, .. } |
        Pool::TwoCryptoNG { mid_fee, out_fee, .. } |
        Pool::TwoCryptoStable { mid_fee, out_fee, .. } |
        Pool::TriCryptoV1 { mid_fee, out_fee, .. } |
        Pool::TriCryptoNG { mid_fee, out_fee, .. } => {
            *mid_fee = fee;
            *out_fee = fee;
            Some(())
        }
        Pool::StableSwapV0 { .. } |
        Pool::StableSwapV1 { .. } |
        Pool::StableSwapV2 { .. } |
        Pool::StableSwapSTETH { .. } |
        Pool::StableSwapALend { .. } |
        Pool::StableSwapNG { .. } |
        Pool::StableSwapMeta { .. } => None,
    }
}

#[typetag::serde]
impl ProtocolSim for CurveState {
    fn fee(&self) -> f64 {
        let fee = self.pool.fee().or_else(|| {
            self.pool
                .crypto_fees()
                .map(|(mid, _, _)| mid)
        });
        fee.and_then(|f| u256_to_f64(f).ok())
            .map(|f| f / FEE_DENOMINATOR)
            .unwrap_or(0.0)
    }

    fn spot_price(&self, base: &Token, quote: &Token) -> Result<f64, SimulationError> {
        let i = self.coin_index(&base.address)?;
        let j = self.coin_index(&quote.address)?;
        let (numerator, denominator) = self
            .spot_fraction(i, j)
            .ok_or_else(|| {
                SimulationError::RecoverableError(format!(
                    "curve spot price unavailable for {}",
                    self.pool_address
                ))
            })?;
        // curve_math returns dy/dx (quote per base) in native token units and fee-inclusive;
        // rescale to human units of quote per 1 base.
        let ratio = u256_to_f64(numerator)? / u256_to_f64(denominator)?;
        let decimal_adjustment = 10f64.powi(decimals_exponent(base.decimals, quote.decimals)?);
        Ok(ratio * decimal_adjustment)
    }

    fn get_amount_out(
        &self,
        amount_in: BigUint,
        token_in: &Token,
        token_out: &Token,
    ) -> Result<GetAmountOutResult, SimulationError> {
        let i = self.coin_index(&token_in.address)?;
        let j = self.coin_index(&token_out.address)?;
        let dx = biguint_to_uint(&amount_in)?;

        let exchange = self.exchange(i, j, dx)?;
        let new_state = self.state_after(&exchange)?;
        Ok(GetAmountOutResult::new(
            u256_to_biguint(exchange.amount_out),
            self.gas_estimate()
                .to_biguint()
                .expect("u64 fits in BigUint"),
            Box::new(new_state),
        ))
    }

    fn get_limits(
        &self,
        sell_token: Bytes,
        buy_token: Bytes,
    ) -> Result<(BigUint, BigUint), SimulationError> {
        let i = self.coin_index(&sell_token)?;
        let j = self.coin_index(&buy_token)?;
        let (balance_in, balance_out) = {
            let balances = self.pool.balances();
            (balances[i], balances[j])
        };
        if balance_in.is_zero() || balance_out.is_zero() {
            return Ok((BigUint::ZERO, BigUint::ZERO));
        }
        // Soft limit: cap the input at the pool's own balance of the sell token. Beyond this the
        // solver math becomes unreliable and output approaches the available reserve.
        let max_out_reserve = balance_out.saturating_sub(U256::from(1));
        let max_out = self
            .pool
            .get_amount_out(i, j, balance_in)
            .ok_or_else(|| {
                SimulationError::RecoverableError(format!(
                    "curve get_limits: solver failed at max input for {}",
                    self.pool_address
                ))
            })?
            .min(max_out_reserve);
        Ok((u256_to_biguint(balance_in), u256_to_biguint(max_out)))
    }

    /// When `updated_attributes` carries [`vm::POOL_STATE_ADJUSTED`], the pool is rebuilt from
    /// those readings. Otherwise the view getters are read from the indexed VM storage.
    ///
    /// The attribute exists for pending blocks, whose state never reaches that storage: an
    /// indexer that has already read the pool under the pending block's overrides passes the
    /// readings through instead.
    fn delta_transition(
        &mut self,
        delta: ProtocolStateDelta,
        _tokens: &std::collections::HashMap<Bytes, Token>,
        _balances: &Balances,
    ) -> Result<(), TransitionError> {
        let mut policy = self.policy.clone();
        for (name, value) in &delta.updated_attributes {
            policy
                .update(name, value)
                .map_err(|error| TransitionError::DecodeError(error.to_string()))?;
        }
        for name in &delta.deleted_attributes {
            policy.delete(name);
        }
        let state = match delta
            .updated_attributes
            .get(vm::POOL_STATE_ADJUSTED)
        {
            Some(encoded) => {
                let state = vm::decode_raw_state(encoded)?;
                if state.variant != self.variant {
                    return Err(SimulationError::FatalError(format!(
                        "Variant mismatch: expected {}, got {}",
                        self.variant, state.variant
                    ))
                    .into())
                }
                if state.token_decimals != self.decimals {
                    return Err(SimulationError::FatalError(format!(
                        "Token decimals mismatch: expected {:?}, got {:?}",
                        self.decimals, state.token_decimals
                    ))
                    .into())
                }
                state
            }
            None => {
                let engine = create_engine(SHARED_TYCHO_DB.clone(), false)?;
                let pool_address = AlloyAddress::from_slice(self.pool_address.as_ref());
                vm::read_raw_pool_state(
                    &engine,
                    &pool_address,
                    self.variant,
                    &self.decimals,
                    &Default::default(),
                )?
            }
        };
        let mut pool = build_pool(&state)
            .map_err(|e| SimulationError::FatalError(format!("curve build_pool failed: {e}")))?;
        let was_granted = self.is_exclusive_view();
        self.policy = policy;
        if self.pricing == Pricing::Exclusive {
            let is_granted = self.apply_grant(&mut pool).is_some();
            if is_granted != was_granted {
                info!(
                    pool = %self.pool_address,
                    is_granted,
                    "curve exclusive view changes between grant and public pricing"
                );
            }
        }
        self.pool = pool;
        self.memo = PoolMemo::default();
        self.admin_fee = state.admin_fee;
        Ok(())
    }

    /// Answers [`SwapConstraint::PoolTargetPrice`] with the native solver, which ignores
    /// `min_amount_in` and `max_amount_in` and returns no `price_points`. All other cases use the
    /// numerical search.
    fn query_pool_swap(&self, params: &QueryPoolSwapParams) -> Result<PoolSwap, SimulationError> {
        match params.swap_constraint() {
            SwapConstraint::TradeLimitPrice { .. } => {
                crate::evm::query_pool_swap::query_pool_swap(self, params)
            }
            SwapConstraint::PoolTargetPrice { target, tolerance, .. } => {
                let native = self.swap_to_target_price(
                    params.token_in(),
                    params.token_out(),
                    target,
                    *tolerance,
                )?;
                match native {
                    Some(swap) => Ok(swap),
                    None => crate::evm::query_pool_swap::query_pool_swap(self, params),
                }
            }
        }
    }

    /// Returns the input and output amounts that move the pool's price to the target, or `None`
    /// when the target is above spot, below the pool's limit, or needs no swap or pays no output.
    ///
    /// The post-swap price lies in `[target, target * (1 + w)]`, where `w` is 1e-11 for a
    /// StableSwap pool and 3e-10 at least for a pool with a dynamic fee. A CryptoSwap pool returns
    /// the nearest input that prices at or above the target when the search does not reach a
    /// band of 1e-9. When the native solver's math fails, the numerical search answers.
    fn query_supply_to_price(
        &self,
        token_in: &Token,
        token_out: &Token,
        target_num: U256Limbs,
        target_den: U256Limbs,
    ) -> Result<Option<(U256Limbs, U256Limbs)>, SimulationError> {
        let (Ok(i), Ok(j)) =
            (self.coin_index(&token_in.address), self.coin_index(&token_out.address))
        else {
            return Ok(None);
        };
        let (target_num, target_den) = (U256::from_limbs(target_num), U256::from_limbs(target_den));
        let tolerance =
            if self.is_crypto() { CRYPTO_SUPPLY_TOLERANCE } else { STABLE_SUPPLY_TOLERANCE };
        let admin_fee = self.solver_admin_fee()?;

        let solved = TargetBand::new(target_num, target_den, tolerance)
            .map(|band| if self.is_crypto() { band } else { band.with_closed_bracket() })
            .and_then(|band| self.native_swap_to_price(i, j, band, admin_fee));
        match solved {
            Ok(swap) if swap.amount_in.is_zero() || swap.exchange.amount_out.is_zero() => Ok(None),
            Ok(swap) => {
                Ok(Some((*swap.amount_in.as_limbs(), *swap.exchange.amount_out.as_limbs())))
            }
            Err(
                SwapToPriceError::TargetAboveSpot |
                SwapToPriceError::TargetBelowLimit |
                SwapToPriceError::InvalidInput(_),
            ) => Ok(None),
            Err(SwapToPriceError::UnsupportedVariant | SwapToPriceError::MathFailed) => self
                .supply_to_price_by_search(
                    token_in,
                    token_out,
                    Price::new(u256_to_biguint(target_num), u256_to_biguint(target_den)),
                ),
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
        other
            .as_any()
            .downcast_ref::<Self>()
            .is_some_and(|other| self == other)
    }
}

#[cfg(test)]
mod tests {
    use std::{collections::HashMap, str::FromStr};

    use num_traits::ToPrimitive;
    use rstest::rstest;
    use tycho_common::{
        models::Chain,
        simulation::protocol_sim::{QueryPoolSwapParams, SwapConstraint},
    };

    use super::*;
    use crate::evm::{
        protocol::curve::{
            adapter::RawPoolState,
            policy::{
                POLICY_ATTRIBUTE, POLICY_GAIN_SHARE_ATTRIBUTE, POLICY_KILLED_ATTRIBUTE,
                POLICY_MIN_FEE_ATTRIBUTE, POLICY_TOXIC_MARGIN_ATTRIBUTE, POLICY_VERSION_ATTRIBUTE,
            },
            vm::encode_raw_state,
        },
        query_pool_swap::test_helpers::{target_price_params, to_price},
    };

    const VARIANT: CurveVariant = CurveVariant::TriCryptoNG;
    const DECIMALS: [u8; 3] = [6, 8, 18];

    fn u(s: &str) -> U256 {
        s.parse().unwrap()
    }

    /// The TriCryptoNG USDC/WBTC/WETH pool (0x7f86bf…), balances aside.
    fn raw_pool_state(balances: Vec<U256>) -> RawPoolState {
        RawPoolState {
            variant: VARIANT,
            balances,
            token_decimals: DECIMALS.to_vec(),
            amp: u("1707629"),
            mid_fee: Some(u("3000000")),
            out_fee: Some(u("30000000")),
            fee_gamma: Some(u("500000000000000")),
            d: Some(u("7457948167729606869978625")),
            gamma: Some(u("11809167828997")),
            price_scale: Some(vec![u("59372627314351316239076"), u("1565715369034455123313")]),
            ..Default::default()
        }
    }

    fn state(balances: Vec<U256>) -> CurveState {
        let raw_state = raw_pool_state(balances);
        let pool = build_pool(&raw_state).expect("build");
        CurveState::new(
            Bytes::from([7u8; 20]),
            vec![Bytes::from([1u8; 20]), Bytes::from([2u8; 20]), Bytes::from([3u8; 20])],
            DECIMALS.to_vec(),
            VARIANT,
            pool,
            Some(U256::ZERO),
        )
    }

    fn delta(attributes: HashMap<String, Bytes>) -> ProtocolStateDelta {
        ProtocolStateDelta { updated_attributes: attributes, ..Default::default() }
    }

    #[test]
    fn test_delta_transition_rebuilds_from_attribute() {
        let confirmed = vec![u("2466241139205"), u("4200057336"), u("1595469030050811720465")];
        let pending = vec![u("2470000000000"), u("4190000000"), u("1600000000000000000000")];
        let mut curve = state(confirmed.clone());
        let attribute = encode_raw_state(&raw_pool_state(pending.clone())).expect("encode");

        curve
            .delta_transition(
                delta(HashMap::from([(vm::POOL_STATE_ADJUSTED.to_string(), attribute)])),
                &HashMap::new(),
                &Balances::default(),
            )
            .expect("delta transition from attribute failed");

        // The readings must come from the attribute. A VM read would fail here anyway: the
        // shared engine has no block set in this test.
        assert_eq!(
            curve.pool.balances()[..3],
            pending[..],
            "balances must come from the attribute"
        );
        assert_ne!(curve.pool.balances()[..3], confirmed[..]);
    }

    #[test]
    fn test_delta_transition_errors_on_variant_mismatch() {
        let mut curve = state(vec![u("1"), u("2"), u("3")]);
        let mut pending_state = raw_pool_state(curve.pool.balances().to_vec());
        pending_state.variant = CurveVariant::StableSwapMeta;
        let encoded = encode_raw_state(&pending_state).expect("encode");

        let result = curve.delta_transition(
            delta(HashMap::from([(vm::POOL_STATE_ADJUSTED.to_string(), encoded)])),
            &HashMap::new(),
            &Balances::default(),
        );

        assert!(matches!(result, Err(TransitionError::SimulationError(_))), "got {result:?}");
    }

    #[test]
    fn test_delta_transition_errors_on_decimals_mismatch() {
        let mut curve = state(vec![u("1"), u("2"), u("3")]);
        let mut pending_state = raw_pool_state(curve.pool.balances().to_vec());
        pending_state.token_decimals = vec![18, 18, 18];
        let encoded = encode_raw_state(&pending_state).expect("encode");

        let result = curve.delta_transition(
            delta(HashMap::from([(vm::POOL_STATE_ADJUSTED.to_string(), encoded)])),
            &HashMap::new(),
            &Balances::default(),
        );

        assert!(matches!(result, Err(TransitionError::SimulationError(_))), "got {result:?}");
    }

    #[test]
    fn test_delta_transition_rejects_malformed_attribute() {
        let mut curve = state(vec![u("1"), u("2"), u("3")]);

        let result = curve.delta_transition(
            delta(HashMap::from([(
                vm::POOL_STATE_ADJUSTED.to_string(),
                Bytes::from(b"not json".to_vec()),
            )])),
            &HashMap::new(),
            &Balances::default(),
        );

        // Falling back to the indexed VM state would silently price a pending block against
        // confirmed state, so a malformed attribute must fail instead.
        assert!(matches!(result, Err(TransitionError::SimulationError(_))), "got {result:?}");
    }

    fn policy(entries: &[(&str, Vec<u8>)]) -> CurvePolicy {
        let attributes = entries
            .iter()
            .map(|(name, value)| (name.to_string(), Bytes::from(value.clone())))
            .collect();
        CurvePolicy::from_attributes(&attributes).expect("decode policy")
    }

    #[rstest]
    #[case::set(Some(vec![7; 20]), false, Some(vec![7; 20]))]
    #[case::cleared(Some(vec![0; 20]), false, None)]
    #[case::deleted(None, true, None)]
    #[case::absent(None, false, Some(vec![9; 20]))]
    fn test_delta_transition_policy_attribute(
        #[case] updated: Option<Vec<u8>>,
        #[case] deleted: bool,
        #[case] expected: Option<Vec<u8>>,
    ) {
        let balances = vec![u("1"), u("2"), u("3")];
        let mut curve = state(balances.clone()).with_policy(policy(&[
            (POLICY_ATTRIBUTE, vec![9; 20]),
            (POLICY_MIN_FEE_ATTRIBUTE, vec![5]),
        ]));
        let mut attributes = HashMap::from([(
            vm::POOL_STATE_ADJUSTED.to_string(),
            encode_raw_state(&raw_pool_state(balances)).expect("encode"),
        )]);
        if let Some(value) = updated {
            attributes.insert(POLICY_ATTRIBUTE.to_string(), Bytes::from(value));
        }
        let mut delta = delta(attributes);
        if deleted {
            delta
                .deleted_attributes
                .insert(POLICY_ATTRIBUTE.to_string());
        }

        curve
            .delta_transition(delta, &HashMap::new(), &Balances::default())
            .expect("delta transition failed");

        let mut expected_entries = vec![(POLICY_MIN_FEE_ATTRIBUTE, vec![5])];
        if let Some(address) = expected {
            expected_entries.push((POLICY_ATTRIBUTE, address));
        }
        assert_eq!(curve.policy, policy(&expected_entries));
    }

    const WAD: u128 = 1_000_000_000_000_000_000;
    const RATE_6_DEC: u128 = 1_000_000_000_000_000_000_000_000_000_000;

    fn token(index: u8, decimals: u32) -> Token {
        let address =
            Bytes::from_str(&format!("0x00000000000000000000000000000000000000{index:02x}"))
                .expect("valid address");
        Token::new(
            &address,
            &format!("T{index}"),
            decimals,
            0,
            &[Some(10_000)],
            Chain::Ethereum,
            100,
        )
    }

    fn curve_state(pool: Pool, variant: CurveVariant, decimals: Vec<u8>) -> CurveState {
        let tokens: Vec<Bytes> = (0..decimals.len())
            .map(|k| token(u8::try_from(k).unwrap(), decimals[k] as u32).address)
            .collect();
        CurveState::new(
            Bytes::from_str("0x00000000000000000000000000000000000000ff").expect("valid address"),
            tokens,
            decimals,
            variant,
            pool,
            Some(U256::ZERO),
        )
    }

    fn v1_two_coin_state() -> (CurveState, Token, Token) {
        let pool = Pool::StableSwapV1 {
            balances: vec![U256::from(50_000_000u128 * WAD), U256::from(48_000_000u128 * WAD)],
            rates: vec![U256::from(WAD), U256::from(WAD)],
            amp: U256::from(2000u64),
            fee: U256::from(1_000_000u64),
        };
        (curve_state(pool, CurveVariant::StableSwapV1, vec![18, 18]), token(0, 18), token(1, 18))
    }

    fn v1_three_coin_mixed_state() -> (CurveState, Token, Token) {
        // 3pool state at block 24669924: DAI (18 dec) in, USDC (6 dec) out.
        let pool = Pool::StableSwapV1 {
            balances: vec![
                U256::from(63_975_337_809_806_329_031_583_135u128),
                U256::from(61_219_263_170_093u128),
                U256::from(37_832_425_459_809u128),
            ],
            rates: vec![U256::from(WAD), U256::from(RATE_6_DEC), U256::from(RATE_6_DEC)],
            amp: U256::from(4000u64),
            fee: U256::from(1_500_000u64),
        };
        (curve_state(pool, CurveVariant::StableSwapV1, vec![18, 6, 6]), token(0, 18), token(1, 6))
    }

    fn v1_three_coin_mixed_state_reverse() -> (CurveState, Token, Token) {
        let (state, token_out, token_in) = v1_three_coin_mixed_state();
        (state, token_in, token_out)
    }

    fn ng_dynamic_fee_state() -> (CurveState, Token, Token) {
        let pool = Pool::StableSwapNG {
            balances: vec![U256::from(1_500_000u128 * WAD), U256::from(700_000u128 * WAD)],
            rates: vec![U256::from(WAD), U256::from(WAD)],
            amp: U256::from(40_000u64),
            fee: U256::from(4_000_000u64),
            offpeg_fee_multiplier: U256::from(20_000_000_000u64),
        };
        (curve_state(pool, CurveVariant::StableSwapNG, vec![18, 18]), token(0, 18), token(1, 18))
    }

    fn meta_state() -> (CurveState, Token, Token) {
        let pool = Pool::StableSwapMeta {
            balances: vec![U256::from(500_000u128 * WAD), U256::from(480_000u128 * WAD)],
            rates: vec![U256::from(WAD), U256::from(1_030_000_000_000_000_000u128)],
            amp: U256::from(50_000u64),
            fee: U256::from(4_000_000u64),
        };
        (curve_state(pool, CurveVariant::StableSwapMeta, vec![18, 18]), token(0, 18), token(1, 18))
    }

    #[test]
    fn pending_state_preserves_admin_fee_for_exchange() {
        let (mut state, token_in, token_out) = v1_two_coin_state();
        let pool = state.pool.clone();
        #[expect(clippy::unreachable, reason = "v1_two_coin_state builds a StableSwapV1 pool")]
        let Pool::StableSwapV1 { balances, rates: _, amp, fee } = pool
        else {
            unreachable!()
        };
        let raw = RawPoolState {
            variant: CurveVariant::StableSwapV1,
            balances,
            amp,
            fee: Some(fee),
            token_decimals: vec![18, 18],
            admin_fee: Some(U256::from(5_000_000_000u64)),
            ..Default::default()
        };
        state
            .delta_transition(
                delta(HashMap::from([(
                    vm::POOL_STATE_ADJUSTED.into(),
                    encode_raw_state(&raw).unwrap(),
                )])),
                &HashMap::new(),
                &Balances::default(),
            )
            .unwrap();
        assert_eq!(state.admin_fee, raw.admin_fee);
        let mut without_admin = state.clone();
        without_admin.admin_fee = Some(U256::ZERO);
        let amount = BigUint::from(WAD);
        let with_fee = state
            .get_amount_out(amount.clone(), &token_in, &token_out)
            .unwrap();
        let no_fee = without_admin
            .get_amount_out(amount, &token_in, &token_out)
            .unwrap();
        assert_eq!(with_fee.amount, no_fee.amount);
        let balance = |result: &GetAmountOutResult| {
            result
                .new_state
                .as_any()
                .downcast_ref::<CurveState>()
                .unwrap()
                .pool
                .balances()[1]
        };
        assert!(balance(&with_fee) < balance(&no_fee));
    }

    fn granted_policy(min_fee: u64) -> CurvePolicy {
        policy(&[
            (POLICY_VERSION_ATTRIBUTE, vec![1]),
            (POLICY_MIN_FEE_ATTRIBUTE, min_fee.to_be_bytes().to_vec()),
        ])
    }

    #[test]
    fn test_exclusive_view_min_fee() {
        let (state, token_in, token_out) = two_crypto_ng_state();
        let amount_out = |state: &CurveState| {
            state
                .get_amount_out(BigUint::from(10u64).pow(18), &token_in, &token_out)
                .expect("amount out")
        };
        let exclusive = |min_fee: u64| {
            state
                .clone()
                .with_policy(granted_policy(min_fee))
                .exclusive_view()
                .expect("exclusive view")
        };
        let lowest = amount_out(&exclusive(100_000));
        let one_percent = amount_out(&exclusive(100_000_000));

        assert!(lowest.amount > amount_out(&state).amount);
        // Each output is the fee-free output times (1 - fee): 0.99999 and 0.99.
        let scaled_one_percent = &one_percent.amount * 99_999u64;
        let scaled_lowest = &lowest.amount * 99_000u64;
        let difference = if scaled_one_percent > scaled_lowest {
            scaled_one_percent - scaled_lowest
        } else {
            scaled_lowest - scaled_one_percent
        };
        assert!(difference <= BigUint::from(200_000u64), "difference {difference}");
        assert_eq!(one_percent.gas, BigUint::from(230_000u64));
    }

    #[rstest]
    #[case::stableswap(CurveVariant::StableSwapNG, 150_000)]
    #[case::two_crypto_ng(CurveVariant::TwoCryptoNG, 180_000)]
    #[case::two_crypto_stable(CurveVariant::TwoCryptoStable, 180_000)]
    #[case::two_crypto_v1(CurveVariant::TwoCryptoV1, 350_000)]
    #[case::tri_crypto_ng(CurveVariant::TriCryptoNG, 180_000)]
    #[case::tri_crypto_v1(CurveVariant::TriCryptoV1, 350_000)]
    fn test_gas_estimate_by_variant(#[case] variant: CurveVariant, #[case] expected: u64) {
        let (mut state, _, _) = two_crypto_ng_state();
        state.variant = variant;

        assert_eq!(state.gas_estimate(), expected);
    }

    #[test]
    fn test_gas_estimate_adds_the_grant_to_an_exclusive_view() {
        let (state, _, _) = two_crypto_ng_state();
        let exclusive = state
            .with_policy(granted_policy(100_000))
            .exclusive_view()
            .expect("exclusive view");

        assert_eq!(exclusive.gas_estimate(), 230_000);
    }

    #[rstest]
    #[case::no_policy(vec![0], vec![0], 100_000)]
    #[case::unknown_version(vec![3], vec![0], 100_000)]
    #[case::killed(vec![1], vec![1], 100_000)]
    #[case::zero_min_fee(vec![1], vec![0], 0)]
    fn test_exclusive_view_without_grants(
        #[case] version: Vec<u8>,
        #[case] killed: Vec<u8>,
        #[case] min_fee: u64,
    ) {
        let (state, _, _) = two_crypto_ng_state();
        let state = state.with_policy(policy(&[
            (POLICY_VERSION_ATTRIBUTE, version),
            (POLICY_KILLED_ATTRIBUTE, killed),
            (POLICY_MIN_FEE_ATTRIBUTE, min_fee.to_be_bytes().to_vec()),
        ]));

        assert!(state.exclusive_view().is_none());
    }

    #[test]
    fn test_exclusive_view_stableswap_pool() {
        let (state, _, _) = v1_two_coin_state();

        assert!(state
            .with_policy(granted_policy(100_000))
            .exclusive_view()
            .is_none());
    }

    /// A version-2 policy with minimum fee `min_fee`, a 95% gain share and a 10 bp toxic margin.
    fn report_policy(min_fee: u64) -> CurvePolicy {
        policy(&[
            (POLICY_VERSION_ATTRIBUTE, vec![2]),
            (POLICY_MIN_FEE_ATTRIBUTE, min_fee.to_be_bytes().to_vec()),
            (POLICY_GAIN_SHARE_ATTRIBUTE, 9_500_000_000u64.to_be_bytes().to_vec()),
            (POLICY_TOXIC_MARGIN_ATTRIBUTE, 10_000_000u64.to_be_bytes().to_vec()),
        ])
    }

    /// The output of selling one whole coin on `state` at a fixed fee of `fee`.
    fn amount_out_at_fee(
        state: &CurveState,
        fee: U256,
        token_in: &Token,
        token_out: &Token,
    ) -> BigUint {
        let fee = u64::try_from(fee).expect("fee fits in u64");
        state
            .clone()
            .with_policy(report_policy(fee))
            .exclusive_view()
            .expect("exclusive view")
            .get_amount_out(BigUint::from(10u64).pow(18), token_in, token_out)
            .expect("amount out")
            .amount
    }

    #[test]
    fn test_exclusive_view_report_policy_adds_the_delivery_gas() {
        let (state, token_in, token_out) = two_crypto_ng_state();
        let exclusive = state
            .with_policy(report_policy(1_000_000))
            .exclusive_view()
            .expect("exclusive view");

        let quote = exclusive
            .get_amount_out(BigUint::from(10u64).pow(18), &token_in, &token_out)
            .expect("amount out");

        assert_eq!(exclusive.gas_estimate(), 269_874);
        assert_eq!(quote.gas, BigUint::from(269_874u64));
        assert_eq!(exclusive.fee(), 0.0001);
    }

    #[test]
    fn test_exclusive_view_report_policy_needs_two_crypto_ng() {
        let balances = vec![u("2466241139205"), u("4200057336"), u("1595469030050811720465")];

        assert!(state(balances)
            .with_policy(report_policy(1_000_000))
            .exclusive_view()
            .is_none());
    }

    #[test]
    fn test_get_amount_out_with_report_non_toxic() {
        let (state, token_in, token_out) = two_crypto_ng_state();
        let view = state
            .with_policy(report_policy(1_000_000))
            .exclusive_view()
            .expect("exclusive view");
        let granted_fee = U256::from(5_000_000u64);

        let quote = view
            .get_amount_out_with_report(
                &BigUint::from(10u64).pow(18),
                &token_in,
                &token_out,
                granted_fee,
                U256::from(WAD),
            )
            .expect("quote");

        assert_eq!(quote.fee, GrantFee::Granted(granted_fee));
        assert_eq!(
            quote.result.amount,
            amount_out_at_fee(&view, granted_fee, &token_in, &token_out)
        );
        assert_eq!(quote.result.gas, BigUint::from(269_874u64));
    }

    #[rstest]
    // Coin 1 is worth 5% more at the report than the pool's price: buying it is toxic.
    #[case::coin0_in(0, 1, WAD / 100 * 105)]
    // Coin 1 is worth 5% less at the report than the pool's price: selling it is toxic.
    #[case::coin1_in(1, 0, WAD / 100 * 95)]
    fn test_get_amount_out_with_report_toxic(
        #[case] coin_in: u8,
        #[case] coin_out: u8,
        #[case] report_price: u128,
    ) {
        let (state, _, _) = two_crypto_ng_state();
        let (token_in, token_out) = (token(coin_in, 18), token(coin_out, 18));
        let state = state.with_policy(report_policy(1_000_000));
        let granted_fee = U256::from(5_000_000u64);
        let quote = |report_price: u128| {
            state
                .get_amount_out_with_report(
                    &BigUint::from(10u64).pow(18),
                    &token_in,
                    &token_out,
                    granted_fee,
                    U256::from(report_price),
                )
                .expect("quote")
        };

        let toxic = quote(report_price);

        // The edge is about 1 - 1 / 1.05 (4.76%) or 1 - 0.95 (5%), and the fee 95% of it.
        let GrantFee::Toxic(fee) = toxic.fee else {
            panic!("expected a toxic fee, got {:?}", toxic.fee);
        };
        assert!(fee > U256::from(450_000_000u64) && fee < U256::from(480_000_000u64), "fee {fee}");
        assert_eq!(toxic.result.amount, amount_out_at_fee(&state, fee, &token_in, &token_out));
        assert!(toxic.result.amount < quote(WAD).result.amount);
    }

    #[test]
    fn test_get_amount_out_with_report_bounds_the_fee_by_the_pool_minimum() {
        let (state, token_in, token_out) = two_crypto_ng_state();
        let state = state.with_policy(report_policy(1));

        let quote = state
            .get_amount_out_with_report(
                &BigUint::from(10u64).pow(18),
                &token_in,
                &token_out,
                U256::ZERO,
                U256::from(WAD),
            )
            .expect("quote");

        assert_eq!(quote.fee, GrantFee::Granted(U256::from(1u64)));
        let pool_minimum = U256::from(100_000u64);
        assert_eq!(
            quote.result.amount,
            amount_out_at_fee(&state, pool_minimum, &token_in, &token_out)
        );
    }

    #[rstest]
    #[case::granted_policy(granted_policy(1_000_000), U256::from(WAD))]
    #[case::no_policy(CurvePolicy::default(), U256::from(WAD))]
    #[case::killed(
        policy(&[
            (POLICY_VERSION_ATTRIBUTE, vec![2]),
            (POLICY_KILLED_ATTRIBUTE, vec![1]),
            (POLICY_MIN_FEE_ATTRIBUTE, 1_000_000u64.to_be_bytes().to_vec()),
        ]),
        U256::from(WAD)
    )]
    #[case::report_price_overflow(report_policy(1_000_000), U256::MAX)]
    fn test_get_amount_out_with_report_refused(
        #[case] policy: CurvePolicy,
        #[case] report_price: U256,
    ) {
        let (state, token_in, token_out) = two_crypto_ng_state();

        let result = state
            .with_policy(policy)
            .get_amount_out_with_report(
                &BigUint::from(10u64).pow(18),
                &token_in,
                &token_out,
                U256::from(5_000_000u64),
                report_price,
            );

        assert!(matches!(result, Err(SimulationError::InvalidInput(_, _))), "got {result:?}");
    }

    #[test]
    fn test_delta_transition_pool_fee_change() {
        let (mut curve, token_in, token_out) = two_crypto_ng_state();
        let before = curve
            .get_amount_out(BigUint::from(10u64).pow(18), &token_in, &token_out)
            .expect("amount out");
        #[expect(clippy::unreachable, reason = "two_crypto_ng_state builds a TwoCryptoNG pool")]
        let Pool::TwoCryptoNG { balances, price_scale, d, ann, gamma, fee_gamma, .. } =
            curve.pool.clone()
        else {
            unreachable!()
        };
        let raw_state = RawPoolState {
            variant: CurveVariant::TwoCryptoNG,
            balances: balances.to_vec(),
            token_decimals: vec![18, 18],
            amp: ann,
            mid_fee: Some(u("200000000")),
            out_fee: Some(u("200000000")),
            fee_gamma: Some(fee_gamma),
            d: Some(d),
            gamma: Some(gamma),
            price_scale: Some(vec![price_scale]),
            ..Default::default()
        };
        let attribute = encode_raw_state(&raw_state).expect("encode");

        curve
            .delta_transition(
                delta(HashMap::from([(vm::POOL_STATE_ADJUSTED.to_string(), attribute)])),
                &HashMap::new(),
                &Balances::default(),
            )
            .expect("delta transition failed");

        let after = curve
            .get_amount_out(BigUint::from(10u64).pow(18), &token_in, &token_out)
            .expect("amount out");
        assert_eq!(curve.fee(), 0.02);
        assert!(after.amount < before.amount);
    }

    /// Applies a delta that sets `name` to `value` on an exclusive view with a 0.001% `min_fee`.
    fn exclusive_view_after_delta(name: &str, value: Vec<u8>) -> CurveState {
        let balances = vec![u("2466241139205"), u("4200057336"), u("1595469030050811720465")];
        let mut view = state(balances.clone())
            .with_policy(granted_policy(100_000))
            .exclusive_view()
            .expect("exclusive view");
        let attributes = HashMap::from([
            (
                vm::POOL_STATE_ADJUSTED.to_string(),
                encode_raw_state(&raw_pool_state(balances)).expect("encode"),
            ),
            (name.to_string(), Bytes::from(value)),
        ]);
        view.delta_transition(delta(attributes), &HashMap::new(), &Balances::default())
            .expect("delta transition failed");
        view
    }

    #[test]
    fn test_exclusive_view_delta_transition_min_fee() {
        let view = exclusive_view_after_delta(
            POLICY_MIN_FEE_ATTRIBUTE,
            100_000_000u64.to_be_bytes().to_vec(),
        );

        assert!(view.is_exclusive_view());
        assert_eq!(view.fee(), 0.01);
    }

    #[test]
    fn test_exclusive_view_delta_transition_killed() {
        let view = exclusive_view_after_delta(POLICY_KILLED_ATTRIBUTE, vec![1]);

        assert!(!view.is_exclusive_view());
        assert_eq!(view.fee(), 0.0003);
    }

    #[test]
    fn test_exclusive_view_delta_transition_revived() {
        let mut view = exclusive_view_after_delta(POLICY_KILLED_ATTRIBUTE, vec![1]);
        let balances = vec![u("2466241139205"), u("4200057336"), u("1595469030050811720465")];
        let attributes = HashMap::from([
            (
                vm::POOL_STATE_ADJUSTED.to_string(),
                encode_raw_state(&raw_pool_state(balances)).expect("encode"),
            ),
            (POLICY_KILLED_ATTRIBUTE.to_string(), Bytes::from(vec![0])),
        ]);

        view.delta_transition(delta(attributes), &HashMap::new(), &Balances::default())
            .expect("delta transition failed");

        assert!(view.is_exclusive_view());
        assert_eq!(view.fee(), 0.00001);
    }

    #[test]
    fn test_delta_transition_malformed_policy_attribute() {
        let balances = vec![u("1"), u("2"), u("3")];
        let before = policy(&[(POLICY_ATTRIBUTE, vec![9; 20])]);
        let mut curve = state(balances.clone()).with_policy(before.clone());
        let attributes = HashMap::from([
            (
                vm::POOL_STATE_ADJUSTED.to_string(),
                encode_raw_state(&raw_pool_state(balances)).expect("encode"),
            ),
            (POLICY_ATTRIBUTE.to_string(), Bytes::from(vec![7; 19])),
        ]);

        let result =
            curve.delta_transition(delta(attributes), &HashMap::new(), &Balances::default());

        assert!(matches!(result, Err(TransitionError::DecodeError(_))), "got {result:?}");
        assert_eq!(curve.policy, before);
    }

    fn two_crypto_ng_state() -> (CurveState, Token, Token) {
        let wad = U256::from(WAD);
        let pool = Pool::TwoCryptoNG {
            balances: [U256::from(5000u64) * wad, U256::from(5000u64) * wad],
            precisions: [U256::from(1u64), U256::from(1u64)],
            price_scale: wad,
            d: U256::from(10000u64) * wad,
            ann: U256::from(540_000u64) * U256::from(10_000u64),
            gamma: U256::from(11_809_167_828_997u64),
            mid_fee: U256::from(3_000_000u64),
            out_fee: U256::from(30_000_000u64),
            fee_gamma: U256::from(230_000_000_000_000u64),
        };
        (curve_state(pool, CurveVariant::TwoCryptoNG, vec![18, 18]), token(0, 18), token(1, 18))
    }

    const TOLERANCE: f64 = 0.001;

    /// Builds `PoolTargetPrice` params for a target of `spot * multiplier`, and returns the
    /// target as f64.
    fn spot_target_params(
        state: &CurveState,
        token_in: &Token,
        token_out: &Token,
        multiplier: f64,
    ) -> (QueryPoolSwapParams, f64) {
        let spot = state
            .spot_price(token_in, token_out)
            .expect("spot price");
        let target_f64 = spot * multiplier;
        let target = to_price(target_f64, token_in, token_out);
        (target_price_params(token_in, token_out, target, TOLERANCE), target_f64)
    }

    #[rstest]
    #[case::v1_two_coin_shallow(v1_two_coin_state(), 0.9999)]
    #[case::v1_two_coin_mid(v1_two_coin_state(), 0.999)]
    #[case::v1_two_coin_deep(v1_two_coin_state(), 0.99)]
    #[case::v1_mixed_decimals_18_to_6(v1_three_coin_mixed_state(), 0.99)]
    #[case::v1_mixed_decimals_6_to_18(v1_three_coin_mixed_state_reverse(), 0.99)]
    #[case::ng_dynamic_fee(ng_dynamic_fee_state(), 0.99)]
    #[case::ng_dynamic_fee_mid(ng_dynamic_fee_state(), 0.999)]
    #[case::meta_virtual_price(meta_state(), 0.99)]
    #[case::meta_virtual_price_mid(meta_state(), 0.999)]
    fn test_query_pool_swap_native_amounts(
        #[case] setup: (CurveState, Token, Token),
        #[case] multiplier: f64,
    ) {
        let (state, token_in, token_out) = setup;
        let (params, target) = spot_target_params(&state, &token_in, &token_out, multiplier);

        let swap = state
            .query_pool_swap(&params)
            .expect("native query_pool_swap");

        let price = swap
            .new_state()
            .spot_price(&token_in, &token_out)
            .unwrap();
        assert!(price >= target && price <= target * (1.0 + TOLERANCE));
        let executed = state
            .get_amount_out(swap.amount_in().clone(), &token_in, &token_out)
            .unwrap();
        assert_eq!(swap.amount_out(), &executed.amount);
        assert!(ProtocolSim::eq(swap.new_state(), executed.new_state.as_ref()));
    }

    /// The native result must land in the lower half of the tolerance band, and the numerical
    /// result within five times the band.
    #[rstest]
    #[case::v1_two_coin_shallow(v1_two_coin_state(), 0.9999)]
    #[case::v1_two_coin_mid(v1_two_coin_state(), 0.999)]
    #[case::v1_two_coin_deep(v1_two_coin_state(), 0.99)]
    #[case::v1_mixed_decimals_18_to_6(v1_three_coin_mixed_state(), 0.99)]
    #[case::v1_mixed_decimals_6_to_18(v1_three_coin_mixed_state_reverse(), 0.99)]
    #[case::ng_dynamic_fee(ng_dynamic_fee_state(), 0.99)]
    #[case::ng_dynamic_fee_mid(ng_dynamic_fee_state(), 0.999)]
    #[case::meta_virtual_price(meta_state(), 0.99)]
    #[case::meta_virtual_price_mid(meta_state(), 0.999)]
    fn test_query_pool_swap_numerical_comparison(
        #[case] setup: (CurveState, Token, Token),
        #[case] multiplier: f64,
    ) {
        let (state, token_in, token_out) = setup;
        let (params, target_f64) = spot_target_params(&state, &token_in, &token_out, multiplier);

        let native = state
            .query_pool_swap(&params)
            .expect("native query_pool_swap");
        let numerical = crate::evm::query_pool_swap::query_pool_swap(&state, &params)
            .expect("numerical query_pool_swap");

        for (label, swap, band) in
            [("native", &native, TOLERANCE / 2.0), ("numerical", &numerical, 5.0 * TOLERANCE)]
        {
            assert!(swap.amount_in() > &BigUint::ZERO, "{label} amount_in should be > 0");
            let new_spot = swap
                .new_state()
                .spot_price(&token_in, &token_out)
                .expect("post-swap spot");
            let error = (new_spot - target_f64) / target_f64;
            assert!(
                error >= -1e-12,
                "{label} post-swap spot {new_spot} fell below target {target_f64}"
            );
            assert!(
                error <= band,
                "{label} post-swap spot {new_spot} outside band of target {target_f64}: {error}"
            );
        }
    }

    /// A CryptoSwap pool with a fee rejects every target below spot: `get_amount_out` keeps the
    /// stored `D` (no `tweak_price` port), so the price after selling the whole balance is above
    /// the target.
    #[test]
    fn test_crypto_variant_target_below_limit() {
        let (state, token_in, token_out) = two_crypto_ng_state();
        let (params, _) = spot_target_params(&state, &token_in, &token_out, 0.995);

        let result = state.query_pool_swap(&params);

        let Err(SimulationError::InvalidInput(msg, _)) = result else {
            panic!("expected InvalidInput, got {result:?}");
        };
        assert!(msg.contains("below reachable limit"), "unexpected message: {msg}");
    }

    #[test]
    fn test_serialization_with_warm_cache() {
        let (state, token_in, token_out) = ng_dynamic_fee_state();
        state
            .spot_price(&token_in, &token_out)
            .unwrap();

        let json = serde_json::to_string(&state).unwrap();
        let restored: CurveState = serde_json::from_str(&json).unwrap();

        assert!(!json.contains("memo"), "the cache was serialized: {json}");
        assert_eq!(restored, state);
    }

    #[test]
    fn test_cached_invariant_of_stable_pool() {
        let (state, _, _) = ng_dynamic_fee_state();

        assert_eq!(state.cached_stable_invariant(), stable_invariant(&state.pool));
    }

    #[test]
    fn test_cached_invariant_of_crypto_pool() {
        let (state, _, _) = two_crypto_ng_state();

        assert_eq!(state.cached_stable_invariant(), None);
    }

    #[test]
    fn test_spot_price_after_get_amount_out() {
        let (state, token_in, token_out) = ng_dynamic_fee_state();
        state
            .spot_price(&token_in, &token_out)
            .unwrap();
        let swapped = state
            .get_amount_out(BigUint::from(1_000u128 * WAD), &token_in, &token_out)
            .unwrap()
            .new_state;
        let swapped = swapped
            .as_any()
            .downcast_ref::<CurveState>()
            .unwrap();

        let quoted = swapped
            .spot_price(&token_in, &token_out)
            .unwrap();

        let (numerator, denominator) = swapped.pool.spot_price(0, 1).unwrap();
        assert_eq!(quoted, u256_to_f64(numerator).unwrap() / u256_to_f64(denominator).unwrap());
        assert_ne!(
            quoted,
            state
                .spot_price(&token_in, &token_out)
                .unwrap()
        );
    }

    #[test]
    fn test_delta_transition_with_warm_cache() {
        let (mut state, token_in, token_out) = v1_two_coin_state();
        let before = state
            .spot_price(&token_in, &token_out)
            .unwrap();
        let raw = RawPoolState {
            variant: CurveVariant::StableSwapV1,
            balances: vec![U256::from(30_000_000u128 * WAD), U256::from(60_000_000u128 * WAD)],
            amp: U256::from(2000u64),
            fee: Some(U256::from(1_000_000u64)),
            token_decimals: vec![18, 18],
            admin_fee: Some(U256::ZERO),
            ..Default::default()
        };

        state
            .delta_transition(
                delta(HashMap::from([(
                    vm::POOL_STATE_ADJUSTED.into(),
                    encode_raw_state(&raw).unwrap(),
                )])),
                &HashMap::new(),
                &Balances::default(),
            )
            .unwrap();

        let (numerator, denominator) = state.pool.spot_price(0, 1).unwrap();
        let after = state
            .spot_price(&token_in, &token_out)
            .unwrap();
        assert_eq!(after, u256_to_f64(numerator).unwrap() / u256_to_f64(denominator).unwrap());
        assert_ne!(after, before);
    }

    #[test]
    fn test_query_pool_swap_target_wider_than_u256() {
        let (state, token_in, token_out) = v1_two_coin_state();
        let (params, target_f64) = spot_target_params(&state, &token_in, &token_out, 0.999);
        let SwapConstraint::PoolTargetPrice { target, .. } = params.swap_constraint() else {
            panic!("spot_target_params builds a PoolTargetPrice constraint");
        };
        let scale = BigUint::from(1u8) << 256;
        let wide_target = Price::new(&target.numerator * &scale, &target.denominator * &scale);
        let params = target_price_params(&token_in, &token_out, wide_target, TOLERANCE);

        let swap = state
            .query_pool_swap(&params)
            .expect("numerical query_pool_swap");

        assert!(swap.price_points().is_some(), "only the numerical search returns price points");
        let new_spot = swap
            .new_state()
            .spot_price(&token_in, &token_out)
            .expect("post-swap spot");
        let error = (new_spot - target_f64) / target_f64;
        assert!(
            (-1e-12..=5.0 * TOLERANCE).contains(&error),
            "post-swap spot {new_spot} missed {target_f64}"
        );
    }

    #[test]
    fn test_trade_limit_price_delegates_to_numerical() {
        let (state, token_in, token_out) = v1_two_coin_state();
        let spot = state
            .spot_price(&token_in, &token_out)
            .expect("spot price");
        let limit_f64 = spot * 0.999;
        let params = QueryPoolSwapParams::new(
            token_in.clone(),
            token_out.clone(),
            SwapConstraint::TradeLimitPrice {
                limit: to_price(limit_f64, &token_in, &token_out),
                tolerance: TOLERANCE,
                min_amount_in: None,
                max_amount_in: None,
            },
        );

        let swap = state
            .query_pool_swap(&params)
            .expect("trade limit query_pool_swap");
        assert!(swap.amount_in() > &BigUint::ZERO);
        assert!(swap.amount_out() > &BigUint::ZERO);
        let trade_price = swap
            .amount_out()
            .to_f64()
            .expect("failed to convert the output amount to f64") /
            swap.amount_in()
                .to_f64()
                .expect("failed to convert the input amount to f64");
        assert!(trade_price >= limit_f64, "trade price {trade_price} violates limit {limit_f64}");
    }

    #[rstest]
    #[case::above_spot(1.01, "is above spot price")]
    #[case::below_limit(1e-9, "below reachable limit for curve pool")]
    fn test_query_pool_swap_unreachable_target(#[case] multiplier: f64, #[case] expected: &str) {
        let (state, token_in, token_out) = v1_two_coin_state();
        let (params, _) = spot_target_params(&state, &token_in, &token_out, multiplier);

        let result = state.query_pool_swap(&params);
        let Err(SimulationError::InvalidInput(msg, _)) = result else {
            panic!("expected InvalidInput, got {result:?}");
        };
        assert!(msg.contains(expected), "unexpected message: {msg}");
    }

    #[test]
    fn test_query_pool_swap_target_equal_to_spot() {
        let (state, token_in, token_out) = v1_two_coin_state();
        let i = state
            .coin_index(&token_in.address)
            .expect("token_in index");
        let j = state
            .coin_index(&token_out.address)
            .expect("token_out index");
        let (num, den) = state
            .pool
            .spot_price(i, j)
            .expect("pool spot price");
        let target = Price::new(u256_to_biguint(num), u256_to_biguint(den));
        let params = target_price_params(&token_in, &token_out, target, TOLERANCE);

        let swap = state
            .query_pool_swap(&params)
            .expect("query_pool_swap at spot");
        assert_eq!(swap.amount_in(), &BigUint::ZERO);
        assert_eq!(swap.amount_out(), &BigUint::ZERO);
    }
}
