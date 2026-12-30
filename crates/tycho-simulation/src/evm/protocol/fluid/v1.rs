/// FluidV1 simulation logic.
///
/// This implementation is a port from the [Kyberswap reference implementation](https://github.com/KyberNetwork/kyberswap-dex-lib/blob/main/pkg/liquidity-source/fluid/dex-t1/pool_simulator.go)
/// functions and errors are ported equivalently and then used to implement the ProtocolSim
/// interface.
///
/// ## Differences
/// - Native ETH: Tycho uses a zero-byte address while Fluid uses 0xeee... address
/// - Limits: Tycho uses binary search to find limits that will actually execute
/// - State: Tycho uses the local VM to retrieve and update the state of each pool, except
///   where the indexer reads each pool's state itself and emits it (Arbitrum)
use std::{any::Any, collections::HashMap};

use alloy::primitives::{U256, U512};
use num_bigint::{BigUint, ToBigUint};
use num_traits::Euclid;
use serde::{Deserialize, Serialize};
use thiserror::Error;
use tracing::trace;
use tycho_common::{
    dto::ProtocolStateDelta,
    models::{token::Token, Chain},
    simulation::{
        errors::{SimulationError, TransitionError},
        protocol_sim::{
            Balances, BlockContext, GetAmountOutResult, PoolSwap, Price, ProtocolSim,
            QueryPoolSwapParams, SwapConstraint,
        },
    },
    Bytes,
};

use crate::evm::{
    engine_db::{create_engine, SHARED_TYCHO_DB},
    protocol::{
        fluid::{
            v1::constant::RESERVES_RESOLVER,
            vm::{self, decode_paused, PAUSED_ATTRIBUTE},
        },
        safe_math::sqrt_u512,
        u256_num::{biguint_to_uint, u256_to_biguint, u256_to_f64},
        utils::add_fee_markup,
    },
    query_pool_swap::price_to_f64_with_decimals,
};

mod constant {
    use alloy::{hex, primitives::U256};

    /// The symmetric 5% price bound of the test-only `swap_out_adjusted`, which the router never
    /// calls; `swap_in_adjusted` ports the dex's oracle check instead.
    #[cfg(test)]
    pub const MAX_PRICE_DIFF: U256 = U256::from_limbs([5, 0, 0, 0]); // 5
    /// `DexT1`'s `ORACLE_PRECISION` (100%) and `ORACLE_LIMIT` (5%) of `_priceDiffCheck`.
    pub const ORACLE_PRECISION: U256 = U256::from_limbs([1_000_000_000_000_000_000, 0, 0, 0]);
    pub const ORACLE_LIMIT: U256 = U256::from_limbs([50_000_000_000_000_000, 0, 0, 0]);
    pub const MIN_SWAP_LIQUIDITY: U256 = U256::from_limbs([8500, 0, 0, 0]); // 8500
    pub const SIX_DECIMALS: U256 = U256::from_limbs([1000000, 0, 0, 0]); // 1e6
    pub const TWO_DECIMALS: U256 = U256::from_limbs([100, 0, 0, 0]); // 1e2
    pub const B_I1E18: U256 = U256::from_limbs([0x0DE0B6B3A7640000, 0, 0, 0]); // 1e18
    pub const B_I1E27: U256 = U256::from_limbs([0x9fd0803ce8000000, 0x33b2e3c, 0, 0]); // 1e27
    pub const DEX_AMOUNT_DECIMALS: i64 = 12;
    pub const FEE_PERCENT_PRECISION: U256 = U256::from_limbs([10000, 0, 0, 0]);
    pub const ZERO_ADDRESS: &[u8] = &hex!("0x0000000000000000000000000000000000000000");
    pub const NATIVE_ADDRESS: &[u8] = &hex!("0xEeeeeEeeeEeEeeEeEeEeeEEEeeeeEeeeeeeeEEeE");
    pub const RESERVES_RESOLVER: &[u8] = &hex!("0xc93876c0eed99645dd53937b25433e311881a27c");
    pub const B_I1E8: U256 = U256::from_limbs([100_000_000, 0, 0, 0]); // 1e8

    /// Liquidity's protocol checks revert an operate that leaves the dex's debt in the swap's
    /// input token below 1/`PROTOCOL_CHECKS_DEBT_RATIO` of its debt in the output token, both
    /// valued in token1 at the center price.
    ///
    /// Both values come from the unverified implementation
    /// 0x0C32A0D62aa2335b203A7604B04Ce9b609508DdC (views 0x7cd239b4 and 0xa3ea7dbf) behind the
    /// `PROTOCOL_CHECKS` proxy 0x4a86876D38c799D22B87C9dfEB13A52Db8738f13, which Liquidity
    /// 0x52Aa899454998Be5b000Ad077a46Bbe360F4e497 calls on every non-DexV2 operate. The proxy was
    /// upgraded to it in tx 0x1f648848462fcc9b7fd2add3365e0f921ec398784100c0707a4772b6388f993d
    /// (Ethereum block 26581076, 2026-12-07). Re-check both after the next `Upgraded` event.
    pub const PROTOCOL_CHECKS_DEBT_RATIO: U256 = U256::from_limbs([1000, 0, 0, 0]);
    /// Liquidity's protocol checks also revert when the input-token debt squared is below the
    /// output-token debt times this factor, both in token1 and the factor scaled up by the center
    /// price when it exceeds 1e27.
    pub const PROTOCOL_CHECKS_MIN_DEBT_FACTOR: U256 = U256::from_limbs([3_000_000, 0, 0, 0]);
    pub const B_I1E12: U256 = U256::from_limbs([1_000_000_000_000, 0, 0, 0]);
    pub const FOUR_DECIMALS: U256 = U256::from_limbs([10_000, 0, 0, 0]);
    pub const SECONDS_PER_YEAR: U256 = U256::from_limbs([31_536_000, 0, 0, 0]);
    /// Liquidity's `MAX_NEW_AMOUNT_WHEN_RATIO_CHECK` (2^80): `_checkMaxOperateAmountRatio` only
    /// rejects an operate amount above it.
    pub const OPERATE_RATIO_CHECK_MIN_AMOUNT: U256 = U256::from_limbs([0, 1 << 16, 0, 0]);
    /// Liquidity's `MAX_NEW_VS_EXISTING_TOTAL_AMOUNT_RATIO_DEPOSIT_BORROW`.
    pub const MAX_DEPOSIT_BORROW_RATIO: U256 = U256::from_limbs([10_000, 0, 0, 0]);
    /// Liquidity's `MAX_NEW_VS_EXISTING_TOTAL_AMOUNT_RATIO_WITHDRAW_PAYBACK`.
    pub const MAX_WITHDRAW_PAYBACK_RATIO: U256 = U256::from_limbs([2, 0, 0, 0]);
    /// Liquidity's `DEFAULT_COEFFICIENT_SIZE`, the coefficient bits of its stored totals.
    pub const TOTAL_AMOUNT_COEFFICIENT_BITS: usize = 56;
    /// `DexT1`'s 32-bit coefficient of the prices it stores in `dexVariables`.
    pub const DEX_PRICE_COEFFICIENT_BITS: usize = 32;
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FluidV1 {
    pool_address: Bytes,
    token0: Token,
    token1: Token,
    collateral_reserves: CollateralReserves,
    debt_reserves: DebtReserves,
    dex_limits: DexLimits,
    center_price: U256,
    fee: U256,
    sync_time: u64,
    pool_reserve0: U256,
    pool_reserve1: U256,
    /// Tycho's pause flag, set by Fluid's swap-and-arbitrage pause. A paused pool reverts every
    /// swap, so it quotes nothing.
    #[serde(default)]
    paused: bool,
    /// What Fluid Liquidity's checks and the dex's oracle check read, decoded from dex and
    /// Liquidity storage.
    liquidity: LiquidityState,
    /// Timestamp of the block a quote executes in, set by `apply_block`. Liquidity accrues
    /// interest to it, and the dex's oracle check compares it with the dex's last swap time;
    /// `None` (or an earlier time) falls back to `sync_time`. Without `apply_block`, a quote on a
    /// pool that swapped in the synced block is held to the price before that block, as a
    /// second swap in that block would be.
    execution_timestamp: Option<u64>,
    /// Where the state comes from when a delta does not carry it.
    state_source: StateSource,
}

/// Where a pool's state comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
enum StateSource {
    /// The local VM runs the resolver and reads Liquidity against the storage DCI indexed. A
    /// delta without reserves reads them again.
    Vm,
    /// The indexer reads every pool itself and emits its state (Arbitrum); the package README
    /// lists the blocks it reads on. A delta without reserves leaves the state as it is.
    Indexer,
}

/// The dex and Liquidity storage that Liquidity's operate checks and the dex's oracle check read.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(super) struct LiquidityState {
    /// The dex's revenue cut in percent of the fee, from `dexVariables2` bits 19-25. It lowers
    /// what a swap deposits and pays back at Liquidity.
    pub(super) revenue_cut_percent: U256,
    /// The center price the dex last stored in `dexVariables` bits 81-120 (1e27 precision).
    /// Liquidity's protocol checks value token0 debt at it, and a swap only rewrites it after
    /// both operates, so it can differ from the center price the swap itself prices with.
    pub(super) stored_center_price: U256,
    /// The prices and timestamp in `dexVariables` that the dex checks each swap's price against.
    pub(super) oracle: DexOracle,
    /// Whether an earlier swap in the transaction paid back the dex's last debt in both tokens.
    /// Liquidity's protocol checks keep that in transient storage and then reject a borrow that
    /// leaves the dex without debt in the swap's input token. False on every state read from
    /// storage.
    pub(super) debts_cleared_in_tx: bool,
    /// Liquidity's totals and config of token0 and token1, in the state's token order.
    pub(super) tokens: [LiquidityTokenData; 2],
}

impl LiquidityState {
    /// The state read from storage: the dex's revenue cut, its `dexVariables` word, and
    /// Liquidity's words of both tokens.
    pub(super) fn new(
        revenue_cut_percent: U256,
        dex_variables: U256,
        tokens: [LiquidityTokenData; 2],
    ) -> Self {
        Self {
            revenue_cut_percent,
            stored_center_price: big_number(bits_at(dex_variables, 81, 40)),
            oracle: DexOracle {
                price_before_last_swap_block: big_number(bits_at(dex_variables, 1, 40)),
                last_swap_price: big_number(bits_at(dex_variables, 41, 40)),
                last_swap_timestamp: bits_at(dex_variables, 121, 33).saturating_to(),
            },
            debts_cleared_in_tx: false,
            tokens,
        }
    }

    /// What `DexT1._updateOracle` writes to `dexVariables` after a swap at `timestamp`, which a
    /// later swap in the transaction reads: the swap's price as the last swap price, and on the
    /// block's first swap the previous last price, the center price and the timestamp. Prices
    /// are stored as 32-bit big numbers, rounded down.
    fn record_swap(&mut self, swap_price: U256, center_price: U256, timestamp: u64) {
        let oracle = &mut self.oracle;
        if timestamp != oracle.last_swap_timestamp {
            oracle.price_before_last_swap_block = oracle.last_swap_price;
            oracle.last_swap_timestamp = timestamp;
            self.stored_center_price =
                stored_big_number(center_price, constant::DEX_PRICE_COEFFICIENT_BITS);
        }
        oracle.last_swap_price =
            stored_big_number(swap_price, constant::DEX_PRICE_COEFFICIENT_BITS);
    }
}

/// What `DexT1._updateOracle` reads from `dexVariables` to check a swap's price.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(super) struct DexOracle {
    /// Bits 1-40: the last swap price before the block of the dex's last swap (1e27 precision).
    price_before_last_swap_block: U256,
    /// Bits 41-80: the price the dex's last swap left (1e27 precision).
    last_swap_price: U256,
    /// Bits 121-153: the timestamp of the dex's last swap.
    last_swap_timestamp: u64,
}

impl DexOracle {
    /// The price `_updateOracle` compares a swap at `timestamp` with: the last swap's price, or,
    /// for a swap in the same block as the last swap, the price before that block. Every swap in
    /// a block is therefore held to 5% of the price the block started at.
    fn reference_price(&self, timestamp: u64) -> U256 {
        if timestamp == self.last_swap_timestamp {
            self.price_before_last_swap_block
        } else {
            self.last_swap_price
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(super) struct CollateralReserves {
    pub(super) token0_real_reserves: U256,
    pub(super) token1_real_reserves: U256,
    pub(super) token0_imaginary_reserves: U256,
    pub(super) token1_imaginary_reserves: U256,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(super) struct DebtReserves {
    pub(super) token0_real_reserves: U256,
    pub(super) token1_real_reserves: U256,
    pub(super) token0_imaginary_reserves: U256,
    pub(super) token1_imaginary_reserves: U256,
    /// What the dex owes Liquidity in token0, in 12-decimal units. Unlike the real reserves, this
    /// is the total Liquidity's protocol checks compare.
    pub(super) token0_debt: U256,
    /// What the dex owes Liquidity in token1, in 12-decimal units.
    pub(super) token1_debt: U256,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(super) struct DexLimits {
    pub(super) borrowable_token0: TokenLimit,
    pub(super) borrowable_token1: TokenLimit,
    pub(super) withdrawable_token0: TokenLimit,
    pub(super) withdrawable_token1: TokenLimit,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(super) struct TokenLimit {
    pub(super) available: U256,
    pub(super) expands_to: U256,
    pub(super) expand_duration: U256,
}

#[derive(Debug, Error)]
enum SwapError {
    #[error("Insufficient reserve: tokenOut amount exceeds reserve")]
    InsufficientReserve,
    #[error("Insufficient reserve: tokenOut amount exceeds borrowable limit")]
    InsufficientBorrowable,
    #[error("Insufficient reserve: tokenOut amount exceeds withdrawable limit")]
    InsufficientWithdrawable,
    #[error("Insufficient reserve: tokenOut amount exceeds max price limit")]
    InsufficientMaxPrice,
    #[error("Invalid reserves ratio")]
    VerifyReservesRatiosInvalid,
    #[error("No pools are enabled")]
    NoPoolsEnabled,
    #[error("InvalidAmountIn: Amount too low")]
    InvalidAmountIn,
    #[error(
        "Liquidity protocol checks reject the dex's debt after the swap ({cause}): token0 debt \
         {token0_debt}, token1 debt {token1_debt} (12 decimals)"
    )]
    DebtRatioGuard { cause: DebtGuardCause, token0_debt: U256, token1_debt: U256 },
    #[error(
        "Liquidity rejects an operate amount below the token's minimum: {amount} < {minimum} raw \
         units"
    )]
    OperateAmountTooSmall { amount: U256, minimum: U256 },
    #[error("Liquidity rejects every operate on a token whose stored decimals are {decimals}")]
    TokenDecimalsOutOfRange { decimals: U256 },
    #[error(
        "Liquidity max utilization reached: the swap leaves the output token at {utilization} \
         bps of utilization, above its max of {max_utilization}"
    )]
    MaxUtilization { utilization: U256, max_utilization: U256 },
    #[error(
        "Liquidity rejects a {leg} of {amount} above 2^80 and past its ratio to the dex mode's \
         total of {total} (both in Liquidity's units for that mode)"
    )]
    OperateAmountRatioExcess { leg: OperateLeg, amount: U256, total: U256 },
    #[error("Arithmetic overflow in the Liquidity checks")]
    Overflow,
}

impl From<SwapError> for SimulationError {
    fn from(value: SwapError) -> Self {
        match value {
            SwapError::DebtRatioGuard { .. } |
            SwapError::MaxUtilization { .. } |
            SwapError::OperateAmountRatioExcess { .. } |
            SwapError::OperateAmountTooSmall { .. } => Self::InvalidInput(value.to_string(), None),
            // No amount passes until an admin rewrites the token's config, as on a paused pool.
            SwapError::TokenDecimalsOutOfRange { .. } => Self::RecoverableError(value.to_string()),
            SwapError::InsufficientReserve |
            SwapError::InsufficientBorrowable |
            SwapError::InsufficientWithdrawable |
            SwapError::InsufficientMaxPrice |
            SwapError::VerifyReservesRatiosInvalid |
            SwapError::NoPoolsEnabled |
            SwapError::InvalidAmountIn |
            SwapError::Overflow => Self::FatalError(value.to_string()),
        }
    }
}

/// The dex debt that Liquidity's protocol checks keep from falling too far below the other one.
///
/// The checks pick it per operate as `(borrow > 0) XOR (operate token == token0)`: 0 selects
/// token1 debt, 1 token0 debt. Both of a swap's operates select the swap's input token, since
/// the input operate pays back that token and the output operate borrows the other.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FlooredDebt {
    /// A token1 -> token0 swap.
    Token1,
    /// A token0 -> token1 swap.
    Token0,
}

impl FlooredDebt {
    fn of_swap(swap0_to_1: bool) -> Self {
        if swap0_to_1 {
            Self::Token0
        } else {
            Self::Token1
        }
    }
}

/// Which of Liquidity's protocol checks rejects the dex's debts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DebtGuardCause {
    /// The dex owes the other token but none of the floored one.
    NoFlooredDebt(FlooredDebt),
    /// The floored debt is below 1/1000 of the other, both valued at the stored center price.
    BelowDebtRatio(FlooredDebt),
    /// The floored debt squared is below the minimum-debt factor times the other debt.
    BelowMinimumDebt(FlooredDebt),
}

impl std::fmt::Display for DebtGuardCause {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::NoFlooredDebt(FlooredDebt::Token1) => "no token1 debt",
            Self::NoFlooredDebt(FlooredDebt::Token0) => "no token0 debt",
            Self::BelowDebtRatio(FlooredDebt::Token1) => "token1 debt below 1/1000 of token0 debt",
            Self::BelowDebtRatio(FlooredDebt::Token0) => "token0 debt below 1/1000 of token1 debt",
            Self::BelowMinimumDebt(FlooredDebt::Token1) => {
                "token1 debt below the sqrt(3e6 * token0 debt) floor"
            }
            Self::BelowMinimumDebt(FlooredDebt::Token0) => {
                "token0 debt below the sqrt(3e6 * token1 debt) floor"
            }
        })
    }
}

/// What a swap's Liquidity-layer checks need beyond the swap maths: the fee-inclusive input the
/// dex routes, both tokens' Liquidity totals, and which checks the chain runs.
#[derive(Debug, Clone)]
struct LiquidityChecks {
    /// The swap input before the fee, in 12-decimal units.
    gross_amount_in: U256,
    fee: U256,
    in_decimals: i64,
    /// Whether Liquidity on this chain runs the protocol checks (the debt-ratio guard).
    protocol_checks: bool,
    revenue_cut_percent: U256,
    stored_center_price: U256,
    /// `LiquidityState::debts_cleared_in_tx`, updated by the swap's protocol checks.
    debts_cleared: bool,
    /// The price the dex's oracle check compares the swap's price with (1e27, token1 per token0).
    oracle_reference_price: U256,
    /// The swap's price as the dex computes it, set once the oracle check passes.
    swap_price: Option<U256>,
    /// The input token's Liquidity totals, updated by the swap's deposit and payback.
    in_token: LiquidityTokenData,
    /// The output token's Liquidity totals, updated by the swap's withdraw and borrow.
    out_token: LiquidityTokenData,
    /// The time Liquidity accrues interest to: the execution block's timestamp.
    timestamp: u64,
}

/// A token's Liquidity-wide totals and config, as stored by Liquidity
/// 0x52Aa899454998Be5b000Ad077a46Bbe360F4e497, plus what earlier swaps on this state took out.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(super) struct LiquidityTokenData {
    /// `_exchangePricesAndConfig[token]` (mapping slot 5).
    pub(super) exchange_prices_and_config: U256,
    /// `_totalAmounts[token]` (mapping slot 7).
    pub(super) total_amounts: U256,
    /// `_configs2[token]` (mapping slot 11); its low 14 bits hold the max utilization.
    pub(super) configs2: U256,
    /// Borrowed by earlier swaps on this state, in token units scaled by 1e12.
    pub(super) swap_borrowed: U256,
    /// Withdrawn by earlier swaps on this state, in token units scaled by 1e12.
    pub(super) swap_withdrawn: U256,
    /// How Liquidity books the dex's supply of the token (bit 0 of `_userSupplyData[dex][token]`,
    /// mapping slot 8).
    pub(super) dex_supply_mode: PositionMode,
    /// How Liquidity books the dex's borrow of the token (bit 0 of `_userBorrowData[dex][token]`,
    /// mapping slot 9).
    pub(super) dex_borrow_mode: PositionMode,
    /// Lower bounds of the totals the dex's operates move, after earlier swaps on this state;
    /// `None` until a swap moves them, when `total_amounts` holds them.
    pub(super) swap_mode_totals: Option<ModeTotals>,
}

/// Whether Liquidity books a user's supply or borrow of a token with interest, in raw amounts
/// against the token's with-interest total, or interest-free, in token units against the
/// interest-free total. Bit 0 of the user's `_userSupplyData` or `_userBorrowData` word.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub(super) enum PositionMode {
    WithInterest,
    InterestFree,
}

impl PositionMode {
    pub(super) fn of_user_data(user_data: U256) -> Self {
        if user_data.bit(0) {
            Self::WithInterest
        } else {
            Self::InterestFree
        }
    }
}

/// A token's supply and borrow totals in the dex's modes (`PositionMode`): the raw
/// with-interest totals or the interest-free ones, as Liquidity stores them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct ModeTotals {
    supply: U256,
    borrow: U256,
}

/// One leg of a Liquidity operate: the dex's input operate deposits and pays back, its output
/// operate withdraws and borrows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OperateLeg {
    Deposit,
    Withdraw,
    Borrow,
    Payback,
}

impl OperateLeg {
    fn supplies(self) -> bool {
        match self {
            Self::Deposit | Self::Withdraw => true,
            Self::Borrow | Self::Payback => false,
        }
    }

    fn adds(self) -> bool {
        match self {
            Self::Deposit | Self::Borrow => true,
            Self::Withdraw | Self::Payback => false,
        }
    }
}

impl std::fmt::Display for OperateLeg {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Deposit => "deposit",
            Self::Withdraw => "withdraw",
            Self::Borrow => "borrow",
            Self::Payback => "payback",
        })
    }
}

/// Whether Liquidity on `chain` runs the protocol checks that `DebtRatioGuard` models.
///
/// Verified on chain on 2026-12-10: Ethereum, Arbitrum, Base and Polygon run the same
/// implementation; BSC's Liquidity user module has no `PROTOCOL_CHECKS`. Other chains are
/// unverified and get no guard.
fn liquidity_runs_protocol_checks(chain: Chain) -> bool {
    match chain {
        Chain::Ethereum | Chain::Arbitrum | Chain::Base | Chain::Polygon => true,
        Chain::Bsc |
        Chain::Starknet |
        Chain::ZkSync |
        Chain::Unichain |
        Chain::Plasma |
        Chain::Robinhood |
        Chain::Arc |
        Chain::Elysium |
        Chain::Custom(_) => false,
        // Chain is non_exhaustive; a chain added later is unverified and gets no guard.
        _ => false,
    }
}
impl FluidV1 {
    #[expect(
        clippy::too_many_arguments,
        reason = "parameters mirror the Fluid liquidity-layer swap inputs"
    )]
    pub(super) fn new(
        pool_address: &Bytes,
        token0: &Token,
        token1: &Token,
        collateral_reserves: CollateralReserves,
        debt_reserves: DebtReserves,
        dex_limits: DexLimits,
        center_price: U256,
        fee: U256,
        sync_time: u64,
        liquidity: LiquidityState,
    ) -> Self {
        let pool_reserve0 = get_max_reserves(
            token0.decimals,
            &dex_limits.withdrawable_token0,
            &dex_limits.borrowable_token0,
            &collateral_reserves.token0_real_reserves,
            &debt_reserves.token0_real_reserves,
        );
        let pool_reserve1 = get_max_reserves(
            token1.decimals,
            &dex_limits.withdrawable_token1,
            &dex_limits.borrowable_token1,
            &collateral_reserves.token1_real_reserves,
            &debt_reserves.token1_real_reserves,
        );

        // potentially flip token0 and token1 since ETH address is different from our eth marker
        // address
        let (token0_normalized, token1_normalized) =
            if FluidV1::normalize_native_address(&token0.address) <
                FluidV1::normalize_native_address(&token1.address)
            {
                (token0.clone(), token1.clone())
            } else {
                (token1.clone(), token0.clone())
            };
        Self {
            pool_address: pool_address.clone(),
            token0: token0_normalized,
            token1: token1_normalized,
            collateral_reserves,
            debt_reserves,
            dex_limits,
            center_price,
            fee,
            sync_time,
            pool_reserve0,
            pool_reserve1,
            paused: false,
            liquidity,
            execution_timestamp: None,
            state_source: StateSource::Vm,
        }
    }

    /// A pool built from the state the indexer read itself: `pool_reserves_adjusted` with its
    /// `block_timestamp`, and `liquidity_storage`. `None` when `attributes` carry no reserves.
    pub(super) fn from_indexed_state(
        pool_address: &Bytes,
        token0: &Token,
        token1: &Token,
        attributes: &HashMap<String, Bytes>,
    ) -> Result<Option<Self>, TransitionError> {
        let Some(reserves) = attributes.get(vm::POOL_RESERVES_ADJUSTED_ATTRIBUTE) else {
            return Ok(None);
        };
        let storage = attributes
            .get(vm::LIQUIDITY_STORAGE_ATTRIBUTE)
            .ok_or_else(|| {
                TransitionError::MissingAttribute(vm::LIQUIDITY_STORAGE_ATTRIBUTE.to_string())
            })?;
        let state = vm::decode_reserves(reserves, decode_block_timestamp(attributes)?)?;
        let liquidity = vm::decode_liquidity_storage(
            pool_address,
            FluidV1::sorted_liquidity_token_keys(token0, token1),
            storage,
        )?;
        let mut pool = Self::new(
            pool_address,
            token0,
            token1,
            state.collateral_reserves,
            state.debt_reserves,
            state.dex_limits,
            state.center_price,
            state.fee,
            state.sync_time,
            liquidity,
        );
        pool.state_source = StateSource::Indexer;
        Ok(Some(pool))
    }

    /// Sets Tycho's pause flag of the pool.
    pub(super) fn with_paused(mut self, paused: bool) -> Self {
        self.paused = paused;
        self
    }

    /// The token keys Liquidity stores token0 and token1 under (native ETH as 0xEeee..).
    pub(super) fn liquidity_token_keys(&self) -> [&[u8]; 2] {
        FluidV1::sorted_liquidity_token_keys(&self.token0, &self.token1)
    }

    /// The Liquidity keys of a pool's two tokens in the dex's token order, which `new` sorts
    /// the tokens into.
    pub(super) fn sorted_liquidity_token_keys<'a>(a: &'a Token, b: &'a Token) -> [&'a [u8]; 2] {
        let a = FluidV1::normalize_native_address(&a.address);
        let b = FluidV1::normalize_native_address(&b.address);
        if a < b {
            [a, b]
        } else {
            [b, a]
        }
    }

    /// The Liquidity-layer check input for a swap of `gross_amount_in` (12 decimals, fee
    /// included).
    fn liquidity_checks(
        &self,
        zero2one: bool,
        gross_amount_in: U256,
        in_decimals: u32,
    ) -> LiquidityChecks {
        let liquidity = &self.liquidity;
        let [token0, token1] = &liquidity.tokens;
        let (in_token, out_token) = if zero2one { (token0, token1) } else { (token1, token0) };
        LiquidityChecks {
            gross_amount_in,
            fee: self.fee,
            in_decimals: i64::from(in_decimals),
            protocol_checks: liquidity_runs_protocol_checks(self.token0.chain),
            revenue_cut_percent: liquidity.revenue_cut_percent,
            stored_center_price: liquidity.stored_center_price,
            debts_cleared: liquidity.debts_cleared_in_tx,
            oracle_reference_price: liquidity
                .oracle
                .reference_price(self.execution_time()),
            swap_price: None,
            in_token: in_token.clone(),
            out_token: out_token.clone(),
            timestamp: self.execution_time(),
        }
    }

    /// The timestamp quotes execute at: the execution block's (`apply_block`), never before the
    /// block the state was read at.
    fn execution_time(&self) -> u64 {
        self.execution_timestamp
            .map_or(self.sync_time, |timestamp| timestamp.max(self.sync_time))
    }

    /// Seconds the dex's limits have expanded since the resolver read them.
    fn limits_elapsed(&self) -> u64 {
        self.execution_time() - self.sync_time
    }

    fn normalize_native_address(address: &Bytes) -> &[u8] {
        if address == constant::ZERO_ADDRESS {
            constant::NATIVE_ADDRESS
        } else {
            address
        }
    }

    /// Returns the input amount, fee included, that moves both sub-pools' marginal prices to
    /// `target`, treating each as a constant-product AMM over its imaginary reserves. Returns
    /// `None` on overflow or a zero target.
    fn closed_form_amount_in(
        &self,
        target: &Price,
        token_in: &Token,
        token_out: &Token,
    ) -> Option<BigUint> {
        let (col, debt) = (&self.collateral_reserves, &self.debt_reserves);
        let sub_pools = if token_in.address == self.token0.address {
            [
                (col.token0_imaginary_reserves, col.token1_imaginary_reserves),
                (debt.token0_imaginary_reserves, debt.token1_imaginary_reserves),
            ]
        } else {
            [
                (col.token1_imaginary_reserves, col.token0_imaginary_reserves),
                (debt.token1_imaginary_reserves, debt.token0_imaginary_reserves),
            ]
        };
        let ten_pow = |exponent: i64| U512::from(10u64).pow(U512::from(exponent.unsigned_abs()));
        let fee_den = U512::from(constant::SIX_DECIMALS);
        let fee_num = U512::from(constant::SIX_DECIMALS - self.fee);

        // `spot_price` reports the reserve ratio divided by `1 - fee`.
        let mut ratio_num =
            U512::try_from_be_slice(&target.numerator.to_bytes_be())?.checked_mul(fee_num)?;
        let mut ratio_den =
            U512::try_from_be_slice(&target.denominator.to_bytes_be())?.checked_mul(fee_den)?;
        // Imaginary reserves hold both tokens at 12 decimals.
        let decimals_shift = token_in.decimals as i64 - token_out.decimals as i64;
        if decimals_shift >= 0 {
            ratio_num = ratio_num.checked_mul(ten_pow(decimals_shift))?;
        } else {
            ratio_den = ratio_den.checked_mul(ten_pow(decimals_shift))?;
        }

        let mut amount_adjusted = U512::ZERO;
        for (reserve_in, reserve_out) in sub_pools {
            let reserve_in = U512::from(reserve_in);
            // The marginal price is k / reserve_in^2, so the new reserve_in is sqrt(k / price).
            let k = reserve_in.checked_mul(U512::from(reserve_out))?;
            let new_reserve_in = sqrt_u512(
                k.checked_mul(ratio_den)?
                    .checked_div(ratio_num)?,
            );
            amount_adjusted =
                amount_adjusted.checked_add(new_reserve_in.saturating_sub(reserve_in))?;
        }

        let dex_shift = token_in.decimals as i64 - constant::DEX_AMOUNT_DECIMALS;
        let amount_after_fee = if dex_shift >= 0 {
            amount_adjusted.checked_mul(ten_pow(dex_shift))?
        } else {
            amount_adjusted / ten_pow(dex_shift)
        };
        let amount_in = amount_after_fee.checked_mul(fee_den)? / fee_num;
        Some(u256_to_biguint(U256::checked_from_limbs_slice(amount_in.as_limbs())?))
    }

    /// Returns the swap that moves the spot price down into `[target, target * (1 + tolerance)]`.
    /// A target equal to the spot price gives a zero swap. A target above it is `InvalidInput`.
    fn swap_to_target_price(
        &self,
        params: &QueryPoolSwapParams,
        target: &Price,
        tolerance: f64,
    ) -> Result<PoolSwap, SimulationError> {
        let (token_in, token_out) = (params.token_in(), params.token_out());
        let spot = self.spot_price(token_in, token_out)?;
        let target_f64 = price_to_f64_with_decimals(target, token_in.decimals, token_out.decimals)?;
        if target_f64 > spot {
            return Err(SimulationError::InvalidInput(
                format!("Target price {target_f64} is above spot price {spot}"),
                None,
            ));
        }
        if target_f64 == spot {
            return Ok(PoolSwap::new(BigUint::ZERO, BigUint::ZERO, self.clone_box(), None));
        }

        // The numerical search reports pool limit errors, and it corrects the closed form when
        // the sub-pools start at different prices.
        if let Some(amount_in) = self.closed_form_amount_in(target, token_in, token_out) {
            if let Ok(result) = self.get_amount_out(amount_in.clone(), token_in, token_out) {
                let new_spot = result
                    .new_state
                    .spot_price(token_in, token_out)?;
                // Allow f64 rounding noise on both sides of the band.
                let lowest = target_f64 * (1.0 - 1e-12);
                let highest = target_f64 * (1.0 + tolerance) * (1.0 + 1e-12);
                if (lowest..=highest).contains(&new_spot) {
                    return Ok(PoolSwap::new(amount_in, result.amount, result.new_state, None));
                }
            }
        }
        crate::evm::query_pool_swap::query_pool_swap(self, params)
    }
}

fn decode_block_timestamp(attributes: &HashMap<String, Bytes>) -> Result<u64, TransitionError> {
    let bytes = attributes
        .get(vm::BLOCK_TIMESTAMP_ATTRIBUTE)
        .ok_or_else(|| {
            TransitionError::MissingAttribute(vm::BLOCK_TIMESTAMP_ATTRIBUTE.to_string())
        })?;
    let timestamp = <[u8; 8]>::try_from(bytes.as_ref()).map_err(|_wrong_length| {
        TransitionError::DecodeError(format!(
            "{} must be an 8-byte big-endian u64, got {} bytes",
            vm::BLOCK_TIMESTAMP_ATTRIBUTE,
            bytes.len()
        ))
    })?;
    Ok(u64::from_be_bytes(timestamp))
}

#[typetag::serde]
impl ProtocolSim for FluidV1 {
    fn fee(&self) -> f64 {
        let fee = u256_to_f64(self.fee).expect("Fluid fee values are safe to convert");
        let precision =
            u256_to_f64(constant::FEE_PERCENT_PRECISION).expect("FEE_PERCENT_PRECISION is safe");
        // Fee is in basis points: fee / FEE_PERCENT_PRECISION / 100
        // e.g., fee=68 means 68/10000/100 = 0.000068 = 0.0068%
        fee / precision / 100.0
    }

    fn spot_price(&self, base: &Token, _quote: &Token) -> Result<f64, SimulationError> {
        let price_f64 = if !self
            .collateral_reserves
            .token0_imaginary_reserves
            .is_zero()
        {
            u256_to_f64(
                self.collateral_reserves
                    .token1_imaginary_reserves,
            )? / u256_to_f64(
                self.collateral_reserves
                    .token0_imaginary_reserves,
            )?
        } else {
            u256_to_f64(
                self.debt_reserves
                    .token1_imaginary_reserves,
            )? / u256_to_f64(
                self.debt_reserves
                    .token0_imaginary_reserves,
            )?
        };
        let oriented_price_f64 =
            if base.address == self.token0.address { price_f64 } else { 1.0 / price_f64 };

        Ok(add_fee_markup(oriented_price_f64, self.fee()))
    }

    fn get_amount_out(
        &self,
        amount_in: BigUint,
        token_in: &Token,
        token_out: &Token,
    ) -> Result<GetAmountOutResult, SimulationError> {
        if self.paused {
            return Err(SimulationError::RecoverableError(format!(
                "Fluid pool {} is paused",
                self.pool_address
            )));
        }
        if amount_in == BigUint::from(0u32) {
            return Ok(GetAmountOutResult {
                amount: BigUint::from(0u32),
                gas: BigUint::from(155433u32),
                new_state: Box::new(self.clone()),
            });
        }
        let zero2one = self.token0.address == token_in.address;

        let (token_in_decimals, token_out_decimals) = (token_in.decimals, token_out.decimals);

        let amount_in = biguint_to_uint(&amount_in)?;
        let fee = amount_in * self.fee / constant::SIX_DECIMALS;

        let amount_in_after_fee = amount_in - fee;
        let amount_in_adjusted = to_adjusted_amount(amount_in_after_fee, token_in_decimals as i64);

        if amount_in_adjusted < constant::SIX_DECIMALS ||
            amount_in_after_fee < constant::TWO_DECIMALS
        {
            return Err(SwapError::InvalidAmountIn.into());
        }
        let mut new_col_reserves = self.collateral_reserves.clone();
        let mut new_debt_reserves = self.debt_reserves.clone();
        let mut new_limits = self.dex_limits.clone();

        let mut checks = self.liquidity_checks(
            zero2one,
            to_adjusted_amount(amount_in, token_in_decimals as i64),
            token_in_decimals,
        );
        let amount_out = swap_in_adjusted(
            zero2one,
            amount_in_adjusted,
            &mut new_col_reserves,
            &mut new_debt_reserves,
            token_out_decimals as i64,
            &mut new_limits,
            self.center_price,
            self.limits_elapsed(),
            Some(&mut checks),
        )?;
        let mut liquidity = self.liquidity.clone();
        liquidity.tokens[usize::from(zero2one)] = checks.out_token;
        liquidity.tokens[usize::from(!zero2one)] = checks.in_token;
        liquidity.debts_cleared_in_tx = checks.debts_cleared;
        if let Some(swap_price) = checks.swap_price {
            liquidity.record_swap(swap_price, self.center_price, checks.timestamp);
        }

        let reserve = if zero2one { self.pool_reserve1 } else { self.pool_reserve0 };
        if amount_out > reserve {
            return Err(SwapError::InsufficientReserve.into());
        }

        let result = GetAmountOutResult::new(
            u256_to_biguint(amount_out),
            155433.to_biguint().expect("infallible"),
            Box::new(Self {
                pool_address: self.pool_address.clone(),
                token0: self.token0.clone(),
                token1: self.token1.clone(),
                collateral_reserves: new_col_reserves,
                debt_reserves: new_debt_reserves,
                dex_limits: new_limits,
                center_price: self.center_price,
                fee: self.fee,
                sync_time: self.sync_time,
                pool_reserve0: self.pool_reserve0,
                pool_reserve1: self.pool_reserve1,
                paused: self.paused,
                liquidity,
                execution_timestamp: self.execution_timestamp,
                state_source: self.state_source,
            }),
        );
        Ok(result)
    }

    fn get_limits(
        &self,
        sell_token: Bytes,
        buy_token: Bytes,
    ) -> Result<(BigUint, BigUint), SimulationError> {
        if self.paused {
            trace!("Pool {} is paused", self.pool_address);
            return Ok((BigUint::ZERO, BigUint::ZERO));
        }
        let zero2one = sell_token == self.token0.address;

        let (upper_bound_out, out_decimals, in_decimals) = if zero2one {
            (
                to_adjusted_amount(
                    self.dex_limits
                        .withdrawable_token0
                        .available +
                        self.dex_limits
                            .borrowable_token0
                            .available,
                    self.token0.decimals as i64,
                ),
                self.token1.decimals,
                self.token0.decimals,
            )
        } else {
            (
                to_adjusted_amount(
                    self.dex_limits
                        .withdrawable_token1
                        .available +
                        self.dex_limits
                            .borrowable_token1
                            .available,
                    self.token1.decimals as i64,
                ),
                self.token0.decimals,
                self.token1.decimals,
            )
        };
        if upper_bound_out == U256::ZERO {
            trace!("Upper bound is zero for {}", self.pool_address);
            return Ok((BigUint::ZERO, BigUint::ZERO));
        }
        let delta = U256::from(10).pow(U256::from(2));
        let (max_valid, res) = find_max_valid_u256(upper_bound_out, delta, |amount| {
            let mut col_clone = self.collateral_reserves.clone();
            let mut debt_clone = self.debt_reserves.clone();
            let mut limits_clone = self.dex_limits.clone();
            // The searched amount is both the swap input and the fee-inclusive input the guard
            // sees, so quoting the reported limit (whose after-fee input is smaller) passes too.
            swap_in_adjusted(
                zero2one,
                amount,
                &mut col_clone,
                &mut debt_clone,
                out_decimals as i64,
                &mut limits_clone,
                self.center_price,
                self.limits_elapsed(),
                Some(&mut self.liquidity_checks(zero2one, amount, in_decimals)),
            )
        });
        Ok((
            u256_to_biguint(from_adjusted_amount(max_valid, in_decimals as i64)),
            u256_to_biguint(res.unwrap_or_else(|| {
                trace!(
                    "All evaluations errored during limit search for {} -> {}",
                    sell_token,
                    buy_token
                );
                U256::ZERO
            })),
        ))
    }

    /// Decodes `pool_reserves_adjusted` with its eight-byte `block_timestamp` when present, and
    /// `liquidity_storage` with them when the indexer reads the pool itself. A missing timestamp
    /// fails. Without reserves in the delta, a pool read in the VM reads confirmed state there,
    /// and a pool the indexer reads keeps its state. Sets the pause flag from `paused` and clears
    /// it when the delta deletes `paused`.
    fn delta_transition(
        &mut self,
        delta: ProtocolStateDelta,
        _tokens: &HashMap<Bytes, Token>,
        _balances: &Balances,
    ) -> Result<(), TransitionError> {
        // Everything is read before anything is assigned, so a failed read leaves the state as
        // it was.
        let paused = if let Some(value) = delta
            .updated_attributes
            .get(PAUSED_ATTRIBUTE)
        {
            decode_paused(value)
        } else if delta
            .deleted_attributes
            .contains(PAUSED_ATTRIBUTE)
        {
            false
        } else {
            self.paused
        };
        let reserves = delta
            .updated_attributes
            .get(vm::POOL_RESERVES_ADJUSTED_ATTRIBUTE);
        let storage = delta
            .updated_attributes
            .get(vm::LIQUIDITY_STORAGE_ATTRIBUTE);
        let (state, liquidity) = match (reserves, storage) {
            // The indexer read the pool at the end of the block.
            (Some(reserves), Some(storage)) => {
                let sync_time = decode_block_timestamp(&delta.updated_attributes)?;
                let liquidity = vm::decode_liquidity_storage(
                    &self.pool_address,
                    self.liquidity_token_keys(),
                    storage,
                )?;
                (vm::decode_reserves(reserves, sync_time)?, liquidity)
            }
            // A pending block's attribute carries only the resolver output. The Liquidity checks
            // keep the last confirmed `liquidity`: the token totals, the revenue cut and the
            // dex's `dexVariables`. So on this path the max-utilization check misses the pending
            // block's own Liquidity operates, the debt check values token0 debt at the price
            // stored before the pending block, and the oracle check misses the pending block's
            // swaps on the dex. The attribute's `centerPrice` is the resolver's computed price,
            // not the stored one, so it cannot refresh it.
            (Some(reserves), None) => {
                let sync_time = decode_block_timestamp(&delta.updated_attributes)?;
                (vm::decode_reserves(reserves, sync_time)?, self.liquidity.clone())
            }
            (None, _) if self.state_source == StateSource::Indexer => {
                self.paused = paused;
                return Ok(());
            }
            (None, _) => {
                let engine = create_engine(SHARED_TYCHO_DB.clone(), false)?;
                let liquidity = vm::read_liquidity_state(
                    &self.pool_address,
                    self.liquidity_token_keys(),
                    &engine,
                )?;
                let state = vm::fetch_pool_state(&self.pool_address, RESERVES_RESOLVER, &engine)?;
                (state, liquidity)
            }
        };

        trace!(?state, "Calling delta transition for {}", &self.pool_address);

        self.collateral_reserves = state.collateral_reserves;
        self.debt_reserves = state.debt_reserves;
        self.dex_limits = state.dex_limits;
        self.center_price = state.center_price;
        self.fee = state.fee;
        self.sync_time = state.sync_time;
        self.paused = paused;
        self.liquidity = liquidity;

        self.pool_reserve0 = get_max_reserves(
            self.token0.decimals,
            &self.dex_limits.withdrawable_token0,
            &self.dex_limits.borrowable_token0,
            &self
                .collateral_reserves
                .token0_real_reserves,
            &self.debt_reserves.token0_real_reserves,
        );
        self.pool_reserve1 = get_max_reserves(
            self.token1.decimals,
            &self.dex_limits.withdrawable_token1,
            &self.dex_limits.borrowable_token1,
            &self
                .collateral_reserves
                .token1_real_reserves,
            &self.debt_reserves.token1_real_reserves,
        );
        Ok(())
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
        if let Some(other_state) = other.as_any().downcast_ref::<Self>() {
            self == other_state
        } else {
            false
        }
    }

    /// Liquidity accrues interest on every operate, so the max-utilization headroom moves with
    /// each block's timestamp. Re-emits whenever the timestamp moves on a state with Liquidity
    /// storage.
    fn apply_block(&mut self, block: &BlockContext) -> bool {
        let timestamp = Some(block.timestamp());
        if self.execution_timestamp == timestamp {
            return false;
        }
        self.execution_timestamp = timestamp;
        true
    }

    fn query_pool_swap(&self, params: &QueryPoolSwapParams) -> Result<PoolSwap, SimulationError> {
        if self.paused {
            return Err(SimulationError::RecoverableError(format!(
                "Fluid pool {} is paused",
                self.pool_address
            )));
        }
        match params.swap_constraint() {
            SwapConstraint::PoolTargetPrice { target, tolerance, .. } => {
                self.swap_to_target_price(params, target, *tolerance)
            }
            SwapConstraint::TradeLimitPrice { .. } => {
                crate::evm::query_pool_swap::query_pool_swap(self, params)
            }
        }
    }
}

/// Generic binary search for the largest `U256` input that doesn't return an error.
///
/// # Parameters
/// - `upper_bound`: The maximum value to test.
/// - `delta`: Stop searching when `high - low < delta`.
/// - `f`: A closure that takes a `U256` input and returns `Result<T, E>`.
///
/// # Returns
/// The largest input value for which `f(input)` succeeded.
pub fn find_max_valid_u256<T, E, F>(upper_bound: U256, delta: U256, mut f: F) -> (U256, Option<T>)
where
    F: FnMut(U256) -> Result<T, E>,
    E: std::fmt::Debug,
{
    let mut low = U256::ZERO;
    let mut high = upper_bound;
    let mut best = U256::ZERO;
    let mut best_result: Option<T> = None;

    while high > low + delta {
        let mid = (low + high) / U256::from(2);

        match f(mid) {
            Ok(result) => {
                best = mid;
                best_result = Some(result);
                low = mid;
            }
            Err(_) => {
                high = mid;
            }
        }
    }

    (best, best_result)
}

#[expect(
    clippy::too_many_arguments,
    reason = "parameters mirror the Fluid liquidity-layer swap inputs"
)]
fn swap_in_adjusted(
    swap0_to_1: bool,
    amount_to_swap: U256,
    col_reserves: &mut CollateralReserves,
    debt_reserves: &mut DebtReserves,
    out_decimals: i64,
    current_limits: &mut DexLimits,
    center_price: U256,
    limits_elapsed: u64,
    liquidity: Option<&mut LiquidityChecks>,
) -> Result<U256, SwapError> {
    let (
        col_reserve_in,
        col_reserve_out,
        col_i_reserve_in,
        col_i_reserve_out,
        debt_reserve_in,
        debt_reserve_out,
        debt_i_reserve_in,
        debt_i_reserve_out,
        borrowable,
        withdrawable,
    ) = if swap0_to_1 {
        (
            col_reserves.token0_real_reserves,
            col_reserves.token1_real_reserves,
            col_reserves.token0_imaginary_reserves,
            col_reserves.token1_imaginary_reserves,
            debt_reserves.token0_real_reserves,
            debt_reserves.token1_real_reserves,
            debt_reserves.token0_imaginary_reserves,
            debt_reserves.token1_imaginary_reserves,
            get_expanded_limit(limits_elapsed, &current_limits.borrowable_token1),
            get_expanded_limit(limits_elapsed, &current_limits.withdrawable_token1),
        )
    } else {
        (
            col_reserves.token1_real_reserves,
            col_reserves.token0_real_reserves,
            col_reserves.token1_imaginary_reserves,
            col_reserves.token0_imaginary_reserves,
            debt_reserves.token1_real_reserves,
            debt_reserves.token0_real_reserves,
            debt_reserves.token1_imaginary_reserves,
            debt_reserves.token0_imaginary_reserves,
            get_expanded_limit(limits_elapsed, &current_limits.borrowable_token0),
            get_expanded_limit(limits_elapsed, &current_limits.withdrawable_token0),
        )
    };

    let out_limits = OutLimits { withdrawable, borrowable };

    // Check if all reserves are greater than 0
    let col_pool_enabled = col_reserves.token0_real_reserves > U256::ZERO &&
        col_reserves.token1_real_reserves > U256::ZERO &&
        col_reserves.token0_imaginary_reserves > U256::ZERO &&
        col_reserves.token1_imaginary_reserves > U256::ZERO;

    let debt_pool_enabled = debt_reserves.token0_real_reserves > U256::ZERO &&
        debt_reserves.token1_real_reserves > U256::ZERO &&
        debt_reserves.token0_imaginary_reserves > U256::ZERO &&
        debt_reserves.token1_imaginary_reserves > U256::ZERO;

    if !col_pool_enabled && !debt_pool_enabled {
        return Err(SwapError::NoPoolsEnabled);
    }

    let a = if col_pool_enabled && debt_pool_enabled {
        swap_routing_in(
            amount_to_swap,
            col_i_reserve_out,
            col_i_reserve_in,
            debt_i_reserve_out,
            debt_i_reserve_in,
        )
    } else if debt_pool_enabled {
        U256::MAX // Route from debt pool
    } else if col_pool_enabled {
        amount_to_swap + U256::ONE // Route from collateral pool
    } else {
        return Err(SwapError::NoPoolsEnabled);
    };

    let (amount_in_collateral, amount_out_collateral, amount_in_debt, amount_out_debt) = if a ==
        U256::ZERO ||
        a == U256::MAX
    {
        // Entire trade routes through debt pool
        let amount_out_debt = get_amount_out(amount_to_swap, debt_i_reserve_in, debt_i_reserve_out);
        (U256::ZERO, U256::ZERO, amount_to_swap, amount_out_debt)
    } else if a >= amount_to_swap {
        // Entire trade routes through collateral pool
        let amount_out_collateral =
            get_amount_out(amount_to_swap, col_i_reserve_in, col_i_reserve_out);
        (amount_to_swap, amount_out_collateral, U256::ZERO, U256::ZERO)
    } else {
        // Trade routes through both pools
        let amount_in_debt = amount_to_swap - a;
        let amount_out_debt = get_amount_out(amount_in_debt, debt_i_reserve_in, debt_i_reserve_out);
        let amount_out_collateral = get_amount_out(a, col_i_reserve_in, col_i_reserve_out);
        (a, amount_out_collateral, amount_in_debt, amount_out_debt)
    };

    if amount_out_debt > debt_reserve_out {
        return Err(SwapError::InsufficientReserve);
    }

    if amount_out_collateral > col_reserve_out {
        return Err(SwapError::InsufficientReserve);
    }

    // Every state passes `liquidity`, and the limits then hold the dex's own operate amounts,
    // below. `None` runs the swap maths alone for the tests ported from the reference
    // implementation; this swap's split then stands in for the operate amounts.
    if liquidity.is_none() {
        out_limits.verify(
            from_adjusted_amount(amount_out_collateral, out_decimals),
            from_adjusted_amount(amount_out_debt, out_decimals),
        )?;
    }

    if amount_in_collateral > U256::ZERO {
        let reserves_ratio_valid = if swap0_to_1 {
            verify_token1_reserves(
                col_reserve_in + amount_in_collateral,
                col_reserve_out - amount_out_collateral,
                center_price,
            )
        } else {
            verify_token0_reserves(
                col_reserve_out - amount_out_collateral,
                col_reserve_in + amount_in_collateral,
                center_price,
            )
        };
        if !reserves_ratio_valid {
            return Err(SwapError::VerifyReservesRatiosInvalid);
        }
    }

    if amount_in_debt > U256::ZERO {
        let reserves_ratio_valid = if swap0_to_1 {
            verify_token1_reserves(
                debt_reserve_in + amount_in_debt,
                debt_reserve_out - amount_out_debt,
                center_price,
            )
        } else {
            verify_token0_reserves(
                debt_reserve_out - amount_out_debt,
                debt_reserve_in + amount_in_debt,
                center_price,
            )
        };
        if !reserves_ratio_valid {
            return Err(SwapError::VerifyReservesRatiosInvalid);
        }
    }

    let mut debts_after_swap = None;
    if let Some(checks) = liquidity {
        let sub_pools = SubPoolReserves {
            col_enabled: col_pool_enabled,
            debt_enabled: debt_pool_enabled,
            col_in: col_i_reserve_in,
            col_out: col_i_reserve_out,
            debt_in: debt_i_reserve_in,
            debt_out: debt_i_reserve_out,
        };
        let legs = dex_swap_legs(checks.gross_amount_in, checks.fee, &sub_pools)?;
        let kept = revenue_kept(checks)?;
        let operates = operate_amounts(&legs, kept, checks.in_decimals, out_decimals)?;
        out_limits.verify(operates.withdraw, operates.borrow)?;
        verify_operate_minimums(&operates, &checks.in_token, &checks.out_token)?;
        verify_operate_ratios(
            &mut checks.in_token,
            &mut checks.out_token,
            &operates,
            checks.timestamp,
        )?;
        if checks.protocol_checks {
            debts_after_swap = Some(verify_debt_guard(
                swap0_to_1,
                &mut *checks,
                &operates,
                out_decimals,
                debt_reserves,
            )?);
        }
        verify_max_utilization(&mut checks.out_token, &operates, checks.timestamp)?;
        let swap_price = dex_swap_price(swap0_to_1, &legs, kept, &sub_pools)?;
        verify_oracle_price_diff(checks.oracle_reference_price, swap_price)?;
        checks.swap_price = Some(swap_price);
    }

    if amount_in_collateral > U256::ZERO {
        update_collateral_reserves_and_limits(
            swap0_to_1,
            amount_in_collateral,
            amount_out_collateral,
            col_reserves,
            current_limits,
            out_decimals,
        );
    }

    if amount_in_debt > U256::ZERO {
        update_debt_reserves_and_limits(
            swap0_to_1,
            amount_in_debt,
            amount_out_debt,
            debt_reserves,
            current_limits,
            out_decimals,
        );
    }
    if let Some((token0_debt, token1_debt)) = debts_after_swap {
        debt_reserves.token0_debt = token0_debt;
        debt_reserves.token1_debt = token1_debt;
    }

    Ok(from_adjusted_amount(amount_out_collateral + amount_out_debt, out_decimals))
}

/// The dex's withdraw and borrow limits at Liquidity for the output token, expanded to the
/// execution block, in raw token units.
struct OutLimits {
    withdrawable: U256,
    borrowable: U256,
}

impl OutLimits {
    /// Checks the output operate's withdraw and borrow, in raw units, against the limits.
    ///
    /// Liquidity converts a withdraw or borrow to raw units rounding up (`mulDivUp` in
    /// `_supplyOrWithdraw` and `_borrowOrPayback`) and reverts with `FluidLiquidityError(11003)`
    /// or `(11004)` past the raw limit, while the resolver converts the position and its limit
    /// to token units separately, each rounded down. Their difference can exceed what Liquidity
    /// lets through by one raw unit, so an amount must stay one unit below the limit.
    fn verify(&self, withdraw: U256, borrow: U256) -> Result<(), SwapError> {
        let max_borrow = self
            .borrowable
            .saturating_sub(U256::ONE);
        let max_withdraw = self
            .withdrawable
            .saturating_sub(U256::ONE);
        if borrow > max_borrow {
            return Err(SwapError::InsufficientBorrowable);
        }
        if withdraw > max_withdraw {
            return Err(SwapError::InsufficientWithdrawable);
        }
        Ok(())
    }
}

/// Imaginary reserves of both sub-pools, oriented by the swap direction, and whether each
/// sub-pool is enabled.
struct SubPoolReserves {
    col_enabled: bool,
    debt_enabled: bool,
    col_in: U256,
    col_out: U256,
    debt_in: U256,
    debt_out: U256,
}

/// What a swap settles at Liquidity, in 12 decimals: the input token deposited and paid back,
/// and the output token withdrawn from collateral and borrowed. The deposit and payback are
/// before the dex's revenue cut.
struct SwapLegs {
    deposit: U256,
    payback: U256,
    withdraw: U256,
    borrow: U256,
}

/// The legs of a swap routed as `DexT1._swapIn` routes it: the fee-inclusive input is split
/// between the sub-pools, then the fee comes off each leg before its output is computed.
///
/// `swap_in_adjusted` splits the after-fee input instead, so the two can split differently or
/// route through different sub-pools. The Liquidity checks need the legs the chain settles.
fn dex_swap_legs(
    gross_amount_in: U256,
    fee: U256,
    sub_pools: &SubPoolReserves,
) -> Result<SwapLegs, SwapError> {
    let payback = if sub_pools.col_enabled && sub_pools.debt_enabled {
        match collateral_share_in(gross_amount_in, sub_pools)? {
            Some(col_share) if !col_share.is_zero() && col_share < gross_amount_in => {
                gross_amount_in - col_share
            }
            Some(col_share) if col_share >= gross_amount_in => U256::ZERO,
            // A share at or below zero routes the whole input through the debt pool.
            _ => gross_amount_in,
        }
    } else if sub_pools.debt_enabled {
        gross_amount_in
    } else {
        U256::ZERO
    };
    let deposit = gross_amount_in - payback;
    Ok(SwapLegs {
        deposit,
        payback,
        withdraw: leg_amount_out(deposit, fee, sub_pools.col_in, sub_pools.col_out)?,
        borrow: leg_amount_out(payback, fee, sub_pools.debt_in, sub_pools.debt_out)?,
    })
}

/// `DexT1._getAmountOut` of one sub-pool on its leg's input after the fee.
fn leg_amount_out(
    amount_in: U256,
    fee: U256,
    reserve_in: U256,
    reserve_out: U256,
) -> Result<U256, SwapError> {
    if amount_in.is_zero() {
        return Ok(U256::ZERO);
    }
    let after_fee = amount_in
        .checked_mul(constant::SIX_DECIMALS - fee)
        .ok_or(SwapError::Overflow)? /
        constant::SIX_DECIMALS;
    Ok(after_fee
        .checked_mul(reserve_out)
        .ok_or(SwapError::Overflow)? /
        reserve_in
            .checked_add(after_fee)
            .ok_or(SwapError::Overflow)?)
}

/// `DexT1._swapRoutingIn` with its signed result: the part of `amount_in` routed through the
/// collateral pool, or `None` where the contract's result is negative.
fn collateral_share_in(
    amount_in: U256,
    sub_pools: &SubPoolReserves,
) -> Result<Option<U256>, SwapError> {
    let root = |a: U256, b: U256| -> Result<U256, SwapError> {
        Ok(a.checked_mul(b)
            .and_then(|product| product.checked_mul(constant::B_I1E18))
            .ok_or(SwapError::Overflow)?
            .root(2))
    };
    let xy_root = root(sub_pools.col_out, sub_pools.col_in)?;
    let x2y2_root = root(sub_pools.debt_out, sub_pools.debt_in)?;
    let positive = sub_pools
        .debt_in
        .checked_add(amount_in)
        .and_then(|sum| sum.checked_mul(xy_root))
        .ok_or(SwapError::Overflow)?;
    let negative = sub_pools
        .col_in
        .checked_mul(x2y2_root)
        .ok_or(SwapError::Overflow)?;
    let denominator = xy_root
        .checked_add(x2y2_root)
        .ok_or(SwapError::Overflow)?;
    if denominator.is_zero() {
        return Ok(None);
    }
    Ok(positive
        .checked_sub(negative)
        .map(|numerator| numerator / denominator))
}

/// One raw unit of a token with `decimals`, in 12-decimal units (1 for 12 or more decimals).
fn raw_unit_adjusted(decimals: i64) -> U256 {
    if decimals < constant::DEX_AMOUNT_DECIMALS {
        ten_pow(constant::DEX_AMOUNT_DECIMALS - decimals)
    } else {
        U256::ONE
    }
}

/// The amounts `DexT1._swapIn` passes to Liquidity's two operates, in raw token units: the input
/// token's deposit and payback after the revenue cut, and the output token's withdraw and borrow,
/// each floored to whole units as the dex converts them.
struct OperateAmounts {
    deposit: U256,
    payback: U256,
    withdraw: U256,
    borrow: U256,
}

/// `s_.revenueCut` of `DexT1._swapIn`: the part of the input, in 1e8, that reaches Liquidity.
fn revenue_kept(checks: &LiquidityChecks) -> Result<U256, SwapError> {
    checks
        .revenue_cut_percent
        .checked_mul(checks.fee)
        .and_then(|cut| constant::B_I1E8.checked_sub(cut))
        .ok_or(SwapError::Overflow)
}

/// An input leg, in 12 decimals, after the dex's revenue cut (`kept` from `revenue_kept`).
fn after_revenue_cut(amount: U256, kept: U256) -> Result<U256, SwapError> {
    Ok(amount
        .checked_mul(kept)
        .ok_or(SwapError::Overflow)? /
        constant::B_I1E8)
}

fn operate_amounts(
    legs: &SwapLegs,
    kept: U256,
    in_decimals: i64,
    out_decimals: i64,
) -> Result<OperateAmounts, SwapError> {
    let reaching_liquidity = |amount: U256| -> Result<U256, SwapError> {
        Ok(from_adjusted_amount(after_revenue_cut(amount, kept)?, in_decimals))
    };
    Ok(OperateAmounts {
        deposit: reaching_liquidity(legs.deposit)?,
        payback: reaching_liquidity(legs.payback)?,
        withdraw: from_adjusted_amount(legs.withdraw, out_decimals),
        borrow: from_adjusted_amount(legs.borrow, out_decimals),
    })
}

/// The price `DexT1._swapIn` passes to `_updateOracle`, token1 per token0 in 1e27: from the
/// sub-pool whose input leg after the revenue cut is larger (the debt pool on a tie), its
/// imaginary reserves moved by that leg and the leg's output.
fn dex_swap_price(
    swap0_to_1: bool,
    legs: &SwapLegs,
    kept: U256,
    sub_pools: &SubPoolReserves,
) -> Result<U256, SwapError> {
    let deposit = after_revenue_cut(legs.deposit, kept)?;
    let payback = after_revenue_cut(legs.payback, kept)?;
    let (reserve_in, reserve_out, amount_in, amount_out) = if deposit > payback {
        (sub_pools.col_in, sub_pools.col_out, deposit, legs.withdraw)
    } else {
        (sub_pools.debt_in, sub_pools.debt_out, payback, legs.borrow)
    };
    let reserve_in = reserve_in
        .checked_add(amount_in)
        .ok_or(SwapError::Overflow)?;
    let reserve_out = reserve_out
        .checked_sub(amount_out)
        .ok_or(SwapError::InsufficientReserve)?;
    let (numerator, denominator) =
        if swap0_to_1 { (reserve_out, reserve_in) } else { (reserve_in, reserve_out) };
    numerator
        .checked_mul(constant::B_I1E27)
        .ok_or(SwapError::Overflow)?
        .checked_div(denominator)
        .ok_or(SwapError::InsufficientReserve)
}

/// `DexT1._priceDiffCheck`, which `_updateOracle` runs on every swap after both operates: it
/// reverts with `FluidDexError(51040)` when `1e18 - reference_price * 1e18 / swap_price` is
/// outside +-5e16. So a swap can lower the price to `reference_price / 1.05` (4.76%) and raise
/// it to `reference_price / 0.95` (5.26%). All four DexT1 implementations on Ethereum share it.
fn verify_oracle_price_diff(reference_price: U256, swap_price: U256) -> Result<(), SwapError> {
    let ratio = reference_price
        .checked_mul(constant::ORACLE_PRECISION)
        .ok_or(SwapError::Overflow)?
        .checked_div(swap_price)
        .ok_or(SwapError::InsufficientMaxPrice)?;
    let lowest = constant::ORACLE_PRECISION - constant::ORACLE_LIMIT;
    let highest = constant::ORACLE_PRECISION + constant::ORACLE_LIMIT;
    if ratio < lowest || ratio > highest {
        return Err(SwapError::InsufficientMaxPrice);
    }
    Ok(())
}

/// Liquidity's minimum per operate: `operate` reverts with `FluidLiquidityError(11024)` when a
/// nonzero supply or borrow amount is below the token's minimum. The dex's input operate
/// supplies the deposit and repays the payback; its output operate withdraws and borrows.
fn verify_operate_minimums(
    operates: &OperateAmounts,
    in_token: &LiquidityTokenData,
    out_token: &LiquidityTokenData,
) -> Result<(), SwapError> {
    let in_operate = (in_token, [operates.deposit, operates.payback]);
    let out_operate = (out_token, [operates.withdraw, operates.borrow]);
    for (token, amounts) in [in_operate, out_operate] {
        let minimum = token.min_operate_amount()?;
        if let Some(&amount) = amounts
            .iter()
            .find(|amount| !amount.is_zero() && **amount < minimum)
        {
            return Err(SwapError::OperateAmountTooSmall { amount, minimum });
        }
    }
    Ok(())
}

/// Liquidity's `_checkMaxOperateAmountRatio` (`FluidLiquidityError(11017)`) on every leg of the
/// dex's two operates: the input token's deposit and payback, then the output token's withdraw
/// and borrow. Records each leg's effect on its token's totals for a later hop on the returned
/// state.
fn verify_operate_ratios(
    in_token: &mut LiquidityTokenData,
    out_token: &mut LiquidityTokenData,
    operates: &OperateAmounts,
    timestamp: u64,
) -> Result<(), SwapError> {
    let in_legs =
        [(OperateLeg::Deposit, operates.deposit), (OperateLeg::Payback, operates.payback)];
    for (leg, amount) in in_legs {
        verify_operate_ratio(in_token, leg, amount, timestamp)?;
    }
    let out_legs =
        [(OperateLeg::Withdraw, operates.withdraw), (OperateLeg::Borrow, operates.borrow)];
    for (leg, amount) in out_legs {
        verify_operate_ratio(out_token, leg, amount, timestamp)?;
    }
    Ok(())
}

/// `_checkMaxOperateAmountRatio` of Liquidity's user module
/// 0xbAbdde2060797e135B79616920cA350AD7c88e94 on one leg of `amount` raw token units, which
/// `operate` calls before adding the leg to the total it moves. It reverts with
/// `FluidLiquidityError(11017)` when the leg, in the dex's mode for that side, exceeds 2^80 and
/// either 10000 times the total (deposit, borrow) or half of it, floored (withdraw, payback).
///
/// In with-interest mode the leg and total are raw amounts: Liquidity divides the leg by the
/// exchange price, rounding a deposit and a payback down and a withdraw and a borrow up. The
/// check takes every leg rounded up, the worse case, and the total afterwards as a lower bound
/// (a leg that adds rounded down, one that takes rounded up, the sum stored with a 56-bit
/// coefficient rounded down), which only tightens a later hop's checks.
fn verify_operate_ratio(
    token: &mut LiquidityTokenData,
    leg: OperateLeg,
    amount: U256,
    timestamp: u64,
) -> Result<(), SwapError> {
    if amount.is_zero() {
        return Ok(());
    }
    let mode = if leg.supplies() { token.dex_supply_mode } else { token.dex_borrow_mode };
    let (least, most) = match mode {
        PositionMode::InterestFree => (amount, amount),
        PositionMode::WithInterest => {
            let (supply_price, borrow_price) = token.exchange_prices(timestamp)?;
            let price = if leg.supplies() { supply_price } else { borrow_price };
            let scaled = checked_mul3(amount, constant::B_I1E12, U256::ONE)?;
            let least = scaled
                .checked_div(price)
                .ok_or(SwapError::Overflow)?;
            (least, scaled.div_ceil(price))
        }
    };
    let mut totals = token.mode_totals();
    let total = if leg.supplies() { &mut totals.supply } else { &mut totals.borrow };
    let ratio_cap = if leg.adds() {
        total.saturating_mul(constant::MAX_DEPOSIT_BORROW_RATIO)
    } else {
        *total / constant::MAX_WITHDRAW_PAYBACK_RATIO
    };
    if most > constant::OPERATE_RATIO_CHECK_MIN_AMOUNT && most > ratio_cap {
        return Err(SwapError::OperateAmountRatioExcess { leg, amount: most, total: *total });
    }
    let after = if leg.adds() { total.saturating_add(least) } else { total.saturating_sub(most) };
    *total = stored_big_number(after, constant::TOTAL_AMOUNT_COEFFICIENT_BITS);
    token.swap_mode_totals = Some(totals);
    Ok(())
}

/// Checks the swap against Liquidity's protocol checks, which run after each of the dex's two
/// operates (input token first), and returns the dex's debts after the swap.
///
/// The checks hold the input token's debt up against the output token's (`FlooredDebt`): the
/// input operate pays back the floored debt and the output operate borrows the other, so both
/// legs tighten them. Each leg's debt change is taken at the bound that is worse for the checks:
/// the payback in full, though Liquidity rounds it down, and the borrow plus two raw units, as
/// Liquidity rounds it up by at most that much of the post-operate debt. An operate without a
/// payback or borrow (only a deposit or withdraw) is not checked.
fn verify_debt_guard(
    swap0_to_1: bool,
    checks: &mut LiquidityChecks,
    operates: &OperateAmounts,
    out_decimals: i64,
    debt_reserves: &DebtReserves,
) -> Result<(U256, U256), SwapError> {
    let floored = FlooredDebt::of_swap(swap0_to_1);
    let price = checks.stored_center_price;
    let by_token = |in_debt: U256, out_debt: U256| {
        if swap0_to_1 {
            (in_debt, out_debt)
        } else {
            (out_debt, in_debt)
        }
    };
    let (in_debt, out_debt) = by_token(debt_reserves.token0_debt, debt_reserves.token1_debt);
    let in_debt = in_debt.saturating_sub(to_adjusted_amount(operates.payback, checks.in_decimals));
    if !operates.payback.is_zero() {
        let (token0_debt, token1_debt) = by_token(in_debt, out_debt);
        let paid_back = OperateDebts { token0_debt, token1_debt, borrows: false };
        verify_operate_debts(floored, &paid_back, price, &mut checks.debts_cleared)?;
    }
    if operates.borrow.is_zero() {
        return Ok(by_token(in_debt, out_debt));
    }
    let most_borrow = to_adjusted_amount(operates.borrow, out_decimals) +
        U256::from(2u8) * raw_unit_adjusted(out_decimals);
    let out_debt = out_debt
        .checked_add(most_borrow)
        .ok_or(SwapError::Overflow)?;
    let (token0_debt, token1_debt) = by_token(in_debt, out_debt);
    let borrowed = OperateDebts { token0_debt, token1_debt, borrows: true };
    verify_operate_debts(floored, &borrowed, price, &mut checks.debts_cleared)?;
    Ok((token0_debt, token1_debt))
}

/// Bit layout of Liquidity's packed token words (`LiquiditySlotsLink`).
mod liquidity_bits {
    pub const BORROW_RATE: usize = 0;
    pub const FEE: usize = 16;
    pub const UTILIZATION: usize = 30;
    pub const TOKEN_DECIMALS: usize = 44;
    pub const MIN_OPERATE_EXPONENT: usize = 49;
    pub const LAST_TIMESTAMP: usize = 58;
    pub const SUPPLY_EXCHANGE_PRICE: usize = 91;
    pub const BORROW_EXCHANGE_PRICE: usize = 155;
    pub const SUPPLY_RATIO: usize = 219;
    pub const BORROW_RATIO: usize = 234;
    pub const USES_CONFIGS2: usize = 249;
    pub const SUPPLY_INTEREST_FREE: usize = 64;
    pub const BORROW_WITH_INTEREST: usize = 128;
    pub const BORROW_INTEREST_FREE: usize = 192;
}

/// The low `bits` bits of `word >> shift`.
fn bits_at(word: U256, shift: usize, bits: usize) -> U256 {
    (word >> shift) & ((U256::ONE << bits) - U256::ONE)
}

/// Liquidity's `BigMathMinified` default encoding: an 8-bit exponent below the coefficient.
fn big_number(packed: U256) -> U256 {
    let exponent = packed & U256::from(0xffu8);
    (packed >> 8usize) << exponent.to::<usize>()
}

/// `value` after `BigMathMinified.toBigNumber(value, coefficient_bits, 8, ROUND_DOWN)` and back:
/// the bits below its top `coefficient_bits` cleared.
fn stored_big_number(value: U256, coefficient_bits: usize) -> U256 {
    let dropped = value
        .bit_len()
        .saturating_sub(coefficient_bits);
    (value >> dropped) << dropped
}

impl LiquidityTokenData {
    /// `_minOperateAmount` of Liquidity's user module 0xbAbdde2060797e135B79616920cA350AD7c88e94
    /// (since Ethereum block 26581076): `10^exponent` when the token's config sets a minimum
    /// operate exponent, otherwise 1e3 raw units below 9 decimals and `10^(decimals - 6)` from 9.
    /// A stored decimals value outside 6..=18, or 10, makes every operate on the token revert
    /// with `FluidLiquidityError(11026)`.
    fn min_operate_amount(&self) -> Result<U256, SwapError> {
        let config = self.exchange_prices_and_config;
        let decimals = bits_at(config, liquidity_bits::TOKEN_DECIMALS, 5);
        let ten = U256::from(10u8);
        if decimals < U256::from(6u8) || decimals > U256::from(18u8) || decimals == ten {
            return Err(SwapError::TokenDecimalsOutOfRange { decimals });
        }
        let exponent = bits_at(config, liquidity_bits::MIN_OPERATE_EXPONENT, 5);
        Ok(if !exponent.is_zero() {
            ten.pow(exponent)
        } else if decimals < U256::from(9u8) {
            U256::from(1_000u16)
        } else {
            ten.pow(decimals - U256::from(6u8))
        })
    }

    /// `LiquidityCalcs.calcExchangePrices` at `timestamp`: the supply and borrow exchange prices
    /// with interest accrued since the last update (1e12 precision).
    fn exchange_prices(&self, timestamp: u64) -> Result<(U256, U256), SwapError> {
        let config = self.exchange_prices_and_config;
        let mut supply_price = bits_at(config, liquidity_bits::SUPPLY_EXCHANGE_PRICE, 64);
        let mut borrow_price = bits_at(config, liquidity_bits::BORROW_EXCHANGE_PRICE, 64);
        let borrow_rate = bits_at(config, liquidity_bits::BORROW_RATE, 16);
        let last_update = bits_at(config, liquidity_bits::LAST_TIMESTAMP, 33);
        let elapsed = U256::from(timestamp).saturating_sub(last_update);
        let borrow_ratio = bits_at(config, liquidity_bits::BORROW_RATIO, 15);
        if elapsed.is_zero() || borrow_rate.is_zero() || borrow_ratio == U256::ONE {
            return Ok((supply_price, borrow_price));
        }
        let year = constant::SECONDS_PER_YEAR * constant::FOUR_DECIMALS;
        // Rounded up, as the contract rounds the borrow price increase in favour of the protocol.
        borrow_price += checked_mul3(borrow_price, borrow_rate, elapsed)?.div_ceil(year);

        let supply_ratio = bits_at(config, liquidity_bits::SUPPLY_RATIO, 15);
        if supply_ratio == U256::ONE {
            return Ok((supply_price, borrow_price));
        }
        let e27 = constant::B_I1E27;
        let four = constant::FOUR_DECIMALS;
        let utilization = bits_at(config, liquidity_bits::UTILIZATION, 14);
        let ratio_supply_yield = if supply_ratio & U256::ONE == U256::ONE {
            let inverted = e27 * four / (supply_ratio >> 1usize);
            checked_mul3(utilization, e27 + inverted, U256::ONE)? / four
        } else {
            checked_mul3(e27, utilization, four + (supply_ratio >> 1usize))? / (four * four)
        };
        let borrowers_paying = if borrow_ratio & U256::ONE == U256::ONE {
            let ratio = borrow_ratio >> 1usize;
            ratio * e27 / (four + ratio)
        } else {
            let ratio = borrow_ratio >> 1usize;
            e27 - ratio * e27 / (four + ratio)
        };
        let ratio_supply_yield =
            checked_mul3(four, ratio_supply_yield, borrowers_paying)? / (e27 * e27);
        let revenue_fee = bits_at(config, liquidity_bits::FEE, 14);
        let supply_rate = checked_mul3(borrow_rate, ratio_supply_yield, four - revenue_fee)?;
        supply_price += checked_mul3(supply_price, supply_rate, elapsed)? / (year * four * four);
        Ok((supply_price, borrow_price))
    }

    /// Total supply and borrow at `timestamp` in token units scaled by 1e12, as `operate` sums
    /// them (with-interest raw amounts times exchange price, plus interest-free amounts), after
    /// what earlier swaps on this state took out.
    fn totals(&self, timestamp: u64) -> Result<(U256, U256), SwapError> {
        let (supply_price, borrow_price) = self.exchange_prices(timestamp)?;
        let amounts = self.total_amounts;
        let supply_raw = big_number(bits_at(amounts, 0, 64));
        let supply_free = big_number(bits_at(amounts, liquidity_bits::SUPPLY_INTEREST_FREE, 64));
        let borrow_raw = big_number(bits_at(amounts, liquidity_bits::BORROW_WITH_INTEREST, 64));
        let borrow_free = big_number(amounts >> liquidity_bits::BORROW_INTEREST_FREE);
        let precision = constant::B_I1E12;
        let supply = checked_mul3(supply_raw, supply_price, U256::ONE)? +
            checked_mul3(supply_free, precision, U256::ONE)?;
        let borrow = checked_mul3(borrow_raw, borrow_price, U256::ONE)? +
            checked_mul3(borrow_free, precision, U256::ONE)?;
        Ok((supply.saturating_sub(self.swap_withdrawn), borrow + self.swap_borrowed))
    }

    /// The supply and borrow totals in the dex's modes that `operate` compares a leg with: from
    /// `_totalAmounts` (bits 0-63 or 64-127 for supply, 128-191 or 192-255 for borrow), or their
    /// lower bounds after earlier swaps on this state.
    fn mode_totals(&self) -> ModeTotals {
        if let Some(totals) = self.swap_mode_totals {
            return totals;
        }
        let amounts = self.total_amounts;
        let supply_shift = match self.dex_supply_mode {
            PositionMode::WithInterest => 0,
            PositionMode::InterestFree => liquidity_bits::SUPPLY_INTEREST_FREE,
        };
        let borrow_shift = match self.dex_borrow_mode {
            PositionMode::WithInterest => liquidity_bits::BORROW_WITH_INTEREST,
            PositionMode::InterestFree => liquidity_bits::BORROW_INTEREST_FREE,
        };
        ModeTotals {
            supply: big_number(bits_at(amounts, supply_shift, 64)),
            borrow: big_number(bits_at(amounts, borrow_shift, 64)),
        }
    }

    /// The token's max utilization in basis points: `_configs2` when the config flags it,
    /// otherwise 100%.
    fn max_utilization(&self) -> U256 {
        if bits_at(self.exchange_prices_and_config, liquidity_bits::USES_CONFIGS2, 1) == U256::ONE {
            bits_at(self.configs2, 0, 14)
        } else {
            constant::FOUR_DECIMALS
        }
    }
}

fn checked_mul3(a: U256, b: U256, c: U256) -> Result<U256, SwapError> {
    a.checked_mul(b)
        .and_then(|ab| ab.checked_mul(c))
        .ok_or(SwapError::Overflow)
}

/// Liquidity's max-utilization check on the output token's operate, which withdraws the
/// collateral leg and borrows the debt leg in one call. `operate` reverts with
/// `FluidLiquidityError(11011)` when it borrows and `total borrow * 1e4 / total supply` (floored)
/// exceeds the token's max utilization. A withdraw-only operate is not checked.
///
/// Liquidity converts each leg to a raw amount rounded against the user, which moves the total
/// by at most the leg plus one exchange price; the check takes that bound, so it never passes a
/// swap the chain rejects. Interest accrues to `timestamp`, the execution block's. Records the
/// legs on `out_token` so a later hop on the returned state sees them.
fn verify_max_utilization(
    out_token: &mut LiquidityTokenData,
    operates: &OperateAmounts,
    timestamp: u64,
) -> Result<(), SwapError> {
    let (supply_price, borrow_price) = out_token.exchange_prices(timestamp)?;
    let scaled_bound = |raw: U256, exchange_price: U256| -> Result<U256, SwapError> {
        if raw.is_zero() {
            return Ok(U256::ZERO);
        }
        Ok(checked_mul3(raw, constant::B_I1E12, U256::ONE)? + exchange_price)
    };
    let withdrawn = scaled_bound(operates.withdraw, supply_price)?;
    let borrowed = scaled_bound(operates.borrow, borrow_price)?;
    if !borrowed.is_zero() {
        let (supply, borrow) = out_token.totals(timestamp)?;
        let supply_after = supply.saturating_sub(withdrawn);
        let borrow_after = borrow + borrowed;
        if !supply_after.is_zero() {
            let utilization =
                checked_mul3(borrow_after, constant::FOUR_DECIMALS, U256::ONE)? / supply_after;
            let max_utilization = out_token.max_utilization();
            if utilization > max_utilization {
                return Err(SwapError::MaxUtilization { utilization, max_utilization });
            }
        }
    }
    out_token.swap_withdrawn += withdrawn;
    out_token.swap_borrowed += borrowed;
    Ok(())
}

/// A dex's debts after one of its operates, both in 12 decimals, and whether the operate
/// borrows (otherwise it pays back).
struct OperateDebts {
    token0_debt: U256,
    token1_debt: U256,
    borrows: bool,
}

/// Liquidity's protocol checks after one operate that pays back or borrows, decoded from the
/// bytecode and execution traces of implementation 0x0C32A0D62aa2335b203A7604B04Ce9b609508DdC.
///
/// No debt in the other (non-floored) token passes; when the payback also left no floored debt,
/// the checks flag the dex for the rest of the transaction (`debts_cleared`). Otherwise no
/// floored debt reverts with `FluidLiquidityError(13001)`, except for a borrow on a dex that is
/// not flagged. With both debts present, `verify_protocol_checks` decides.
fn verify_operate_debts(
    floored: FlooredDebt,
    debts: &OperateDebts,
    center_price: U256,
    debts_cleared: &mut bool,
) -> Result<(), SwapError> {
    let OperateDebts { token0_debt, token1_debt, borrows } = *debts;
    let (floored_debt, other_debt) = match floored {
        FlooredDebt::Token1 => (token1_debt, token0_debt),
        FlooredDebt::Token0 => (token0_debt, token1_debt),
    };
    if other_debt.is_zero() {
        if floored_debt.is_zero() && !borrows {
            *debts_cleared = true;
        }
        return Ok(());
    }
    if floored_debt.is_zero() {
        if borrows && !*debts_cleared {
            return Ok(());
        }
        let cause = DebtGuardCause::NoFlooredDebt(floored);
        return Err(SwapError::DebtRatioGuard { cause, token0_debt, token1_debt });
    }
    verify_protocol_checks(floored, token0_debt, token1_debt, center_price)
}

/// Liquidity's protocol checks on a dex with debt in both tokens, both in 12 decimals.
///
/// Token0 debt is valued in token1 at `center_price`, the dex's stored center price
/// (`dexVariables` bits 81-120, read through `readFromStorage(0)` before this swap rewrites it).
/// The operate reverts with `FluidLiquidityError(13001)` when the floored debt is below 1/1000 of
/// the other, or when its square is below the other times the minimum-debt factor.
fn verify_protocol_checks(
    floored: FlooredDebt,
    token0_debt: U256,
    token1_debt: U256,
    center_price: U256,
) -> Result<(), SwapError> {
    let rejected = |cause| SwapError::DebtRatioGuard { cause, token0_debt, token1_debt };
    let (token0_debt_in_token1, min_debt_factor) = if center_price.is_zero() {
        (token0_debt, constant::PROTOCOL_CHECKS_MIN_DEBT_FACTOR)
    } else {
        let valued = token0_debt
            .checked_mul(center_price)
            .ok_or(SwapError::Overflow)? /
            constant::B_I1E27;
        let factor = if center_price > constant::B_I1E27 {
            constant::PROTOCOL_CHECKS_MIN_DEBT_FACTOR
                .checked_mul(center_price)
                .ok_or(SwapError::Overflow)?
                .div_ceil(constant::B_I1E27)
        } else {
            constant::PROTOCOL_CHECKS_MIN_DEBT_FACTOR
        };
        (valued, factor)
    };
    let (floored_debt, other_debt) = match floored {
        FlooredDebt::Token1 => (token1_debt, token0_debt_in_token1),
        FlooredDebt::Token0 => (token0_debt_in_token1, token1_debt),
    };
    let below_ratio = floored_debt
        .checked_mul(constant::PROTOCOL_CHECKS_DEBT_RATIO)
        .ok_or(SwapError::Overflow)? <
        other_debt;
    let below_floor = floored_debt
        .checked_mul(floored_debt)
        .ok_or(SwapError::Overflow)? <
        other_debt
            .checked_mul(min_debt_factor)
            .ok_or(SwapError::Overflow)?;
    if below_ratio {
        return Err(rejected(DebtGuardCause::BelowDebtRatio(floored)));
    }
    if below_floor {
        return Err(rejected(DebtGuardCause::BelowMinimumDebt(floored)));
    }
    Ok(())
}

#[expect(
    clippy::too_many_arguments,
    reason = "parameters mirror the Fluid liquidity-layer swap inputs"
)]
#[cfg(test)]
fn swap_out_adjusted(
    swap0_to_1: bool,
    amount_to_receive: U256,
    col_reserves: &mut CollateralReserves,
    debt_reserves: &mut DebtReserves,
    in_decimals: i64,
    out_decimals: i64,
    current_limits: &mut DexLimits,
    center_price: U256,
    limits_elapsed: u64,
) -> Result<U256, SwapError> {
    let (
        col_reserve_in,
        col_reserve_out,
        col_i_reserve_in,
        col_i_reserve_out,
        debt_reserve_in,
        debt_reserve_out,
        debt_i_reserve_in,
        debt_i_reserve_out,
        borrowable,
        withdrawable,
    ) = if swap0_to_1 {
        (
            col_reserves.token0_real_reserves,
            col_reserves.token1_real_reserves,
            col_reserves.token0_imaginary_reserves,
            col_reserves.token1_imaginary_reserves,
            debt_reserves.token0_real_reserves,
            debt_reserves.token1_real_reserves,
            debt_reserves.token0_imaginary_reserves,
            debt_reserves.token1_imaginary_reserves,
            get_expanded_limit(limits_elapsed, &current_limits.borrowable_token1),
            get_expanded_limit(limits_elapsed, &current_limits.withdrawable_token1),
        )
    } else {
        (
            col_reserves.token1_real_reserves,
            col_reserves.token0_real_reserves,
            col_reserves.token1_imaginary_reserves,
            col_reserves.token0_imaginary_reserves,
            debt_reserves.token1_real_reserves,
            debt_reserves.token0_real_reserves,
            debt_reserves.token1_imaginary_reserves,
            debt_reserves.token0_imaginary_reserves,
            get_expanded_limit(limits_elapsed, &current_limits.borrowable_token0),
            get_expanded_limit(limits_elapsed, &current_limits.withdrawable_token0),
        )
    };

    let borrowable = to_adjusted_amount(borrowable, out_decimals);
    let withdrawable = to_adjusted_amount(withdrawable, out_decimals);

    let col_pool_enabled = col_reserves.token0_real_reserves > U256::ZERO &&
        col_reserves.token1_real_reserves > U256::ZERO &&
        col_reserves.token0_imaginary_reserves > U256::ZERO &&
        col_reserves.token1_imaginary_reserves > U256::ZERO;

    let debt_pool_enabled = debt_reserves.token0_real_reserves > U256::ZERO &&
        debt_reserves.token1_real_reserves > U256::ZERO &&
        debt_reserves.token0_imaginary_reserves > U256::ZERO &&
        debt_reserves.token1_imaginary_reserves > U256::ZERO;

    if !col_pool_enabled && !debt_pool_enabled {
        return Err(SwapError::NoPoolsEnabled);
    }

    let a = if col_pool_enabled && debt_pool_enabled {
        swap_routing_out(
            amount_to_receive,
            col_i_reserve_out,
            col_i_reserve_in,
            debt_i_reserve_out,
            debt_i_reserve_in,
        )
    } else if debt_pool_enabled {
        U256::MAX
    } else if col_pool_enabled {
        amount_to_receive + U256::ONE
    } else {
        return Err(SwapError::NoPoolsEnabled);
    };

    let mut trigger_update_debt_reserves = false;
    let mut trigger_update_col_reserves = false;

    let (amount_in_collateral, amount_out_collateral, amount_in_debt, amount_out_debt) =
        if a == U256::ZERO || a == U256::MAX {
            let amount_in_debt =
                get_amount_in(amount_to_receive, debt_i_reserve_in, debt_i_reserve_out);
            if amount_to_receive > debt_reserve_out {
                return Err(SwapError::InsufficientReserve);
            }

            trigger_update_debt_reserves = true;
            (U256::ZERO, U256::ZERO, amount_in_debt, amount_to_receive)
        } else if a >= amount_to_receive {
            let amount_in_collateral =
                get_amount_in(amount_to_receive, col_i_reserve_in, col_i_reserve_out);

            if amount_to_receive > col_reserve_out {
                return Err(SwapError::InsufficientReserve);
            }

            trigger_update_col_reserves = true;
            (amount_in_collateral, amount_to_receive, U256::ZERO, U256::ZERO)
        } else {
            let amount_out_collateral = a;
            let amount_in_collateral =
                get_amount_in(amount_out_collateral, col_i_reserve_in, col_i_reserve_out);
            let amount_out_debt = amount_to_receive - amount_out_collateral;
            let amount_in_debt =
                get_amount_in(amount_out_debt, debt_i_reserve_in, debt_i_reserve_out);

            if amount_out_debt > debt_reserve_out || amount_out_collateral > col_reserve_out {
                return Err(SwapError::InsufficientReserve);
            }

            (amount_in_collateral, amount_out_collateral, amount_in_debt, amount_out_debt)
        };

    if amount_in_debt > borrowable {
        return Err(SwapError::InsufficientBorrowable);
    }

    if amount_in_collateral > withdrawable {
        return Err(SwapError::InsufficientWithdrawable);
    }

    if amount_in_collateral > U256::ZERO {
        let reserves_ratio_valid = if swap0_to_1 {
            verify_token1_reserves(
                col_reserve_in + amount_in_collateral,
                col_reserve_out - amount_out_collateral,
                center_price,
            )
        } else {
            verify_token0_reserves(
                col_reserve_out - amount_out_collateral,
                col_reserve_in + amount_in_collateral,
                center_price,
            )
        };
        if !reserves_ratio_valid {
            return Err(SwapError::VerifyReservesRatiosInvalid);
        }
    }

    if amount_in_debt > U256::ZERO {
        let reserves_ratio_valid = if swap0_to_1 {
            verify_token1_reserves(
                debt_reserve_in + amount_in_debt,
                debt_reserve_out - amount_out_debt,
                center_price,
            )
        } else {
            verify_token0_reserves(
                debt_reserve_out - amount_out_debt,
                debt_reserve_in + amount_in_debt,
                center_price,
            )
        };
        if !reserves_ratio_valid {
            return Err(SwapError::VerifyReservesRatiosInvalid);
        }
    }

    let (old_price, new_price) = if amount_in_collateral > amount_in_debt {
        if swap0_to_1 {
            (
                col_i_reserve_out * constant::B_I1E27 / col_i_reserve_in,
                (col_i_reserve_out - amount_out_collateral) * constant::B_I1E27 /
                    (col_i_reserve_in + amount_in_collateral),
            )
        } else {
            (
                col_i_reserve_in * constant::B_I1E27 / col_i_reserve_out,
                (col_i_reserve_in + amount_in_collateral) * constant::B_I1E27 /
                    (col_i_reserve_out - amount_out_collateral),
            )
        }
    } else if swap0_to_1 {
        (
            debt_i_reserve_out * constant::B_I1E27 / debt_i_reserve_in,
            (debt_i_reserve_out - amount_out_debt) * constant::B_I1E27 /
                (debt_i_reserve_in + amount_in_debt),
        )
    } else {
        (
            debt_i_reserve_in * constant::B_I1E27 / debt_i_reserve_out,
            (debt_i_reserve_in + amount_in_debt) * constant::B_I1E27 /
                (debt_i_reserve_out - amount_out_debt),
        )
    };

    let price_diff = old_price.abs_diff(new_price);
    let max_price_diff = old_price * constant::MAX_PRICE_DIFF / constant::TWO_DECIMALS;

    if price_diff > max_price_diff {
        return Err(SwapError::InsufficientMaxPrice);
    }

    if trigger_update_col_reserves {
        update_collateral_reserves_and_limits(
            swap0_to_1,
            amount_in_collateral,
            amount_out_collateral,
            col_reserves,
            current_limits,
            out_decimals,
        );
    }

    if trigger_update_debt_reserves {
        update_debt_reserves_and_limits(
            swap0_to_1,
            amount_in_debt,
            amount_out_debt,
            debt_reserves,
            current_limits,
            out_decimals,
        );
    }

    Ok(from_adjusted_amount(amount_in_collateral + amount_in_debt, in_decimals))
}

/// Calculates how much of a swap should go through the collateral pool.
///
/// # Parameters
/// - `t`: Total amount in.
/// - `x`: Imaginary reserves of token out of collateral.
/// - `y`: Imaginary reserves of token in of collateral.
/// - `x2`: Imaginary reserves of token out of debt.
/// - `y2`: Imaginary reserves of token in of debt.
///
/// # Returns
/// - `a`: How much of the swap should go through the collateral pool. The remaining amount will go
///   through the debt pool.
///
/// # Notes
/// - If `a < 0`, the entire trade routes through the debt pool and debt pool arbitrages with
///   collateral pool.
/// - If `a > t`, the entire trade routes through the collateral pool and collateral pool arbitrages
///   with debt pool.
/// - If `a > 0 && a < t`, the swap will route through both pools.
fn swap_routing_in(t: U256, x: U256, y: U256, x2: U256, y2: U256) -> U256 {
    let xy_root = (x * y * constant::B_I1E18).root(2);
    let x2y2_root = (x2 * y2 * constant::B_I1E18).root(2);

    let numerator = y2 * xy_root + t * xy_root - y * x2y2_root;
    let denominator = xy_root + x2y2_root;
    numerator / denominator
}

/// Calculates how much of a swap should go through the collateral pool for an output amount.
///
/// # Notes
/// - If `a < 0` → entire trade goes through debt pool.
/// - If `a > t` → entire trade goes through collateral pool.
/// - If `0 < a < t` → swap routes through both pools.
#[cfg(test)]
fn swap_routing_out(t: U256, x: U256, y: U256, x2: U256, y2: U256) -> U256 {
    let xy_root = (x * y * constant::B_I1E18).root(2);
    let x2y2_root = (x2 * y2 * constant::B_I1E18).root(2);

    let numerator = t * xy_root + y * x2y2_root - y2 * xy_root;
    let denominator = xy_root + x2y2_root;

    numerator / denominator
}

fn get_amount_out(amount_in: U256, i_reserve_in: U256, i_reserve_out: U256) -> U256 {
    amount_in * i_reserve_out / (i_reserve_in + amount_in)
}

/// Given an output amount of asset and reserves, returns the input amount of the other asset.
///
/// Formula: (amount_out * iReserveIn) / (iReserveOut - amount_out)
#[cfg(test)]
fn get_amount_in(amount_out: U256, i_reserve_in: U256, i_reserve_out: U256) -> U256 {
    amount_out * i_reserve_in / (i_reserve_out - amount_out)
}

fn to_adjusted_amount(amount: U256, decimals: i64) -> U256 {
    let diff = decimals - constant::DEX_AMOUNT_DECIMALS;
    if diff == 0 {
        amount
    } else if diff > 0 {
        amount / ten_pow(diff)
    } else {
        amount * ten_pow(-diff)
    }
}

/// Converts an adjusted amount to the original precision by compensating for decimal differences.
///
/// # Arguments
/// * `adjusted_amount` - The amount adjusted to DexAmountsDecimals.
/// * `decimals` - The original token decimals.
/// * `dex_amounts_decimals` - The reference decimals used by DEX amounts.
///
/// # Returns
/// * The amount scaled back to the original decimals.
fn from_adjusted_amount(adjusted_amount: U256, decimals: i64) -> U256 {
    let diff = decimals - constant::DEX_AMOUNT_DECIMALS;

    if diff == 0 {
        adjusted_amount
    } else if diff < 0 {
        // Divide by 10^(-diff)
        let divisor = ten_pow(-diff);
        adjusted_amount / divisor
    } else {
        // Multiply by 10^(diff)
        let multiplier = ten_pow(diff);
        adjusted_amount * multiplier
    }
}

fn ten_pow(v: i64) -> U256 {
    U256::from(10u64).pow(U256::from(u64::try_from(v).expect("ten_pow exponent is non-negative")))
}

/// Checks if token0 reserves are sufficient compared to token1 reserves.
///
/// This prevents reserve imbalance and ensures price calculations remain stable and precise.
///
/// # Arguments
/// * `token0_reserves` - Reserves of token0.
/// * `token1_reserves` - Reserves of token1.
/// * `price` - Current price used in the reserve validation.
///
/// # Returns
/// Returns `false` if token0 reserves are too low, `true` otherwise.
///
/// # Formula
/// ```text
/// token0_reserves >= (token1_reserves * 1e27) / (price * MIN_SWAP_LIQUIDITY)
/// ```
fn verify_token0_reserves(token0_reserves: U256, token1_reserves: U256, price: U256) -> bool {
    let numerator = token1_reserves.saturating_mul(constant::B_I1E27);
    let denominator = price.saturating_mul(constant::MIN_SWAP_LIQUIDITY);
    token0_reserves >=
        numerator
            .checked_div(denominator)
            .unwrap_or(U256::ZERO)
}

/// Checks if token1 reserves are sufficient compared to token0 reserves.
///
/// This prevents reserve imbalance and ensures price calculations remain stable and precise.
///
/// # Arguments
/// * `token0_reserves` - Reserves of token0.
/// * `token1_reserves` - Reserves of token1.
/// * `price` - Current price used in the reserve validation.
///
/// # Returns
/// `false` if token1 reserves are too low, `true` otherwise.
///
/// # Formula
/// ```text
/// token1_reserves >= (token0_reserves * price) / (1e27 * MIN_SWAP_LIQUIDITY)
/// ```
fn verify_token1_reserves(token0_reserves: U256, token1_reserves: U256, price: U256) -> bool {
    let numerator = token0_reserves.saturating_mul(price);
    let denominator = constant::B_I1E27.saturating_mul(constant::MIN_SWAP_LIQUIDITY);
    token1_reserves >= numerator.div_euclid(&denominator)
}

/// Calculates the currently available swappable amount for a token limit, considering how much
/// it has expanded in the `elapsed_time` seconds since the resolver read it.
fn get_expanded_limit(elapsed_time: u64, limit: &TokenLimit) -> U256 {
    let elapsed = U256::from(elapsed_time);

    if elapsed_time < 10 {
        // If almost no time has elapsed, return available amount
        return limit.available;
    }

    if elapsed >= limit.expand_duration {
        // If full duration has passed, return max amount
        return limit.expands_to;
    }

    // Linear interpolation:
    // expanded = available + (expands_to - available) * elapsed / expand_duration
    let delta = limit
        .expands_to
        .saturating_sub(limit.available);
    limit
        .available
        .saturating_add(delta.saturating_mul(elapsed) / limit.expand_duration)
}

/// Returns updated copies of `CollateralReserves` and `DexLimits` based on swap direction.
///
/// # Note
/// Updates reserves and limits in-place.
fn update_collateral_reserves_and_limits(
    swap0_to_1: bool,
    amount_in: U256,
    amount_out: U256,
    col_reserves: &mut CollateralReserves,
    limits: &mut DexLimits,
    out_decimals: i64,
) {
    let unadjusted_amount_out = from_adjusted_amount(amount_out, out_decimals);

    if swap0_to_1 {
        // token0 → token1 swap
        col_reserves.token0_real_reserves = col_reserves
            .token0_real_reserves
            .saturating_add(amount_in);
        col_reserves.token0_imaginary_reserves = col_reserves
            .token0_imaginary_reserves
            .saturating_add(amount_in);
        col_reserves.token1_real_reserves = col_reserves
            .token1_real_reserves
            .saturating_sub(amount_out);
        col_reserves.token1_imaginary_reserves = col_reserves
            .token1_imaginary_reserves
            .saturating_sub(amount_out);

        limits.withdrawable_token1.available = limits
            .withdrawable_token1
            .available
            .saturating_sub(unadjusted_amount_out);
        limits.withdrawable_token1.expands_to = limits
            .withdrawable_token1
            .expands_to
            .saturating_sub(unadjusted_amount_out);
    } else {
        // token1 → token0 swap
        col_reserves.token0_real_reserves = col_reserves
            .token0_real_reserves
            .saturating_sub(amount_out);
        col_reserves.token0_imaginary_reserves = col_reserves
            .token0_imaginary_reserves
            .saturating_sub(amount_out);
        col_reserves.token1_real_reserves = col_reserves
            .token1_real_reserves
            .saturating_add(amount_in);
        col_reserves.token1_imaginary_reserves = col_reserves
            .token1_imaginary_reserves
            .saturating_add(amount_in);

        limits.withdrawable_token0.available = limits
            .withdrawable_token0
            .available
            .saturating_sub(unadjusted_amount_out);
        limits.withdrawable_token0.expands_to = limits
            .withdrawable_token0
            .expands_to
            .saturating_sub(unadjusted_amount_out);
    }
}

fn update_debt_reserves_and_limits(
    swap0_to1: bool,
    amount_in: U256,
    amount_out: U256,
    debt_reserves: &mut DebtReserves,
    limits: &mut DexLimits,
    out_decimals: i64,
) {
    let unadjusted_amount_out = from_adjusted_amount(amount_out, out_decimals);

    if swap0_to1 {
        debt_reserves.token0_real_reserves += amount_in;
        debt_reserves.token0_imaginary_reserves += amount_in;
        debt_reserves.token1_real_reserves -= amount_out;
        debt_reserves.token1_imaginary_reserves -= amount_out;

        // Comment Ref #4327563287
        // if expandTo for borrowable and withdrawable match, that means they are a hard limit like
        // liquidity layer balance or utilization limit. In that case, the available swap
        // amount should increase by `amountIn` but it's not guaranteed because the actual
        // borrow limit / withdrawal limit could be the limiting factor now, which could be even
        // only +1 bigger. So not updating in amount to avoid any revert. The same applies on all
        // other similar cases in the code below. Note a swap would anyway trigger an event,
        // so the proper limits will be fetched shortly after the swap.
        limits.borrowable_token1.available -= unadjusted_amount_out;
        limits.borrowable_token1.expands_to -= unadjusted_amount_out;
    } else {
        debt_reserves.token0_real_reserves -= amount_out;
        debt_reserves.token0_imaginary_reserves -= amount_out;
        debt_reserves.token1_real_reserves += amount_in;
        debt_reserves.token1_imaginary_reserves += amount_in;

        limits.borrowable_token0.available -= unadjusted_amount_out;
        limits.borrowable_token0.expands_to -= unadjusted_amount_out;
    }
}

fn get_max_reserves(
    decimals: u32,
    withdrawable_limit: &TokenLimit,
    borrowable_limit: &TokenLimit,
    real_col_reserves: &U256,
    real_debt_reserves: &U256,
) -> U256 {
    // Step 1: Determine maxLimitReserves
    let mut max_limit_reserves = borrowable_limit.expands_to;

    if borrowable_limit.expands_to != withdrawable_limit.expands_to {
        max_limit_reserves += withdrawable_limit.expands_to;
    }

    // Step 2: Calculate maxRealReserves
    let mut max_real_reserves = *real_col_reserves + *real_debt_reserves;

    let decimals_shift = i64::from(decimals) - constant::DEX_AMOUNT_DECIMALS;
    if decimals_shift > 0 {
        max_real_reserves *= ten_pow(decimals_shift);
    } else if decimals_shift < 0 {
        max_real_reserves /= ten_pow(-decimals_shift);
    }

    // Step 3: Return the smaller of the two
    if max_real_reserves < max_limit_reserves {
        max_real_reserves
    } else {
        max_limit_reserves
    }
}

#[cfg(test)]
mod test {
    use std::str::FromStr;

    use alloy::primitives::I256;
    use anyhow::bail;
    use num_traits::Num;
    use rstest::rstest;
    use tycho_common::models::Chain;

    use super::*;
    use crate::evm::query_pool_swap::test_helpers::{target_price_params, to_price};

    /// The clock the swap tests measure their sync times against.
    const TEST_NOW: u64 = 1_800_000_000;

    /// Seconds the dex limits have expanded for a state synced at `sync_time`.
    fn elapsed_since(sync_time: u64) -> u64 {
        TEST_NOW - sync_time
    }

    /// The wstETH/ETH price the dex in `setup_fluid_pool` swaps at (1e27 precision). The
    /// fixture's own center price varies by test and only bounds its reserve ratios.
    const SETUP_POOL_PRICE: u128 = 1_180_000_000_000_000_000_000_000_000;

    /// Liquidity storage that the swaps in these tests stay clear of: Liquidity holds 2^128 raw
    /// units of each token supplied and none borrowed, both exchange prices are 1e12, and the
    /// dex's last swap, in an earlier block, left `price` (1e27 precision, token1 per token0),
    /// which is also its stored center price.
    pub(super) fn unbounded_liquidity(price: U256, decimals: [u32; 2]) -> LiquidityState {
        let big_2_pow_128 = U256::from((1u64 << 8) | 128);
        let total_amounts = big_2_pow_128 | (big_2_pow_128 << liquidity_bits::SUPPLY_INTEREST_FREE);
        let token = |decimals: u32| {
            let exchange_price = U256::from(10u64.pow(12));
            LiquidityTokenData {
                exchange_prices_and_config: (U256::from(decimals) <<
                    liquidity_bits::TOKEN_DECIMALS) |
                    (exchange_price << liquidity_bits::SUPPLY_EXCHANGE_PRICE) |
                    (exchange_price << liquidity_bits::BORROW_EXCHANGE_PRICE),
                total_amounts,
                configs2: U256::ZERO,
                swap_borrowed: U256::ZERO,
                swap_withdrawn: U256::ZERO,
                dex_supply_mode: PositionMode::WithInterest,
                dex_borrow_mode: PositionMode::WithInterest,
                swap_mode_totals: None,
            }
        };
        LiquidityState {
            revenue_cut_percent: U256::ZERO,
            stored_center_price: price,
            oracle: DexOracle {
                price_before_last_swap_block: price,
                last_swap_price: price,
                last_swap_timestamp: 0,
            },
            debts_cleared_in_tx: false,
            tokens: [token(decimals[0]), token(decimals[1])],
        }
    }

    fn setup_fluid_pool(center_price: U256) -> (Token, Token, FluidV1) {
        let wsteth = Token::new(
            &Bytes::from_str("0x7f39C581F595B53c5cb19bD0b3f8dA6c935E2Ca0").unwrap(),
            "wsteth",
            18,
            0,
            &[Some(20000)],
            Chain::Ethereum,
            100,
        );
        let eth = Token::new(
            &Bytes::from_str("0xEeeeeEeeeEeEeeEeEeEeeEEEeeeeEeeeeeeeEEeE").unwrap(),
            "ETH",
            18,
            0,
            &[Some(2000)],
            Chain::Ethereum,
            100,
        );

        let pool = FluidV1::new(
            &Bytes::from_str("0x0B1a513ee24972DAEf112bC777a5610d4325C9e7").unwrap(),
            &wsteth,
            &eth,
            CollateralReserves {
                token0_real_reserves: U256::from_str("2169934539358").unwrap(),
                token1_real_reserves: U256::from_str("19563846299171").unwrap(),
                token0_imaginary_reserves: U256::from_str("62490032619260838").unwrap(),
                token1_imaginary_reserves: U256::from_str("73741038977020279").unwrap(),
            },
            DebtReserves {
                token0_real_reserves: U256::from_str("2169108220421").unwrap(),
                token1_real_reserves: U256::from_str("19572550738602").unwrap(),
                token0_imaginary_reserves: U256::from_str("62511862774117387").unwrap(),
                token1_imaginary_reserves: U256::from_str("73766803277429176").unwrap(),
                // Debts at the imaginary reserves, so Liquidity's protocol checks pass every swap
                // these tests make.
                token0_debt: U256::from_str("62511862774117387").unwrap(),
                token1_debt: U256::from_str("73766803277429176").unwrap(),
            },
            limits_wide(),
            center_price,
            U256::from_str("100").unwrap(),
            TEST_NOW - 10,
            unbounded_liquidity(U256::from(SETUP_POOL_PRICE), [18, 18]),
        );
        (wsteth, eth, pool)
    }

    fn limits_wide() -> DexLimits {
        let limit_wide = U256::from_str("34242332879776515083099999").unwrap();
        DexLimits {
            withdrawable_token0: TokenLimit {
                available: limit_wide,
                expands_to: limit_wide,
                expand_duration: U256::ZERO,
            },
            withdrawable_token1: TokenLimit {
                available: limit_wide,
                expands_to: limit_wide,
                expand_duration: U256::from(22),
            },
            borrowable_token0: TokenLimit {
                available: limit_wide,
                expands_to: limit_wide,
                expand_duration: U256::ZERO,
            },
            borrowable_token1: TokenLimit {
                available: limit_wide,
                expands_to: limit_wide,
                expand_duration: U256::from(22),
            },
        }
    }

    fn limits_tight() -> DexLimits {
        let limit_expand_tight = U256::from_str("711907234052361388866").unwrap();

        DexLimits {
            withdrawable_token0: TokenLimit {
                available: U256::from_str("456740438880263").unwrap(),
                expands_to: limit_expand_tight,
                expand_duration: U256::from(600),
            },
            withdrawable_token1: TokenLimit {
                available: U256::from_str("825179383432029").unwrap(),
                expands_to: limit_expand_tight,
                expand_duration: U256::from(600),
            },
            borrowable_token0: TokenLimit {
                available: U256::from_str("941825058374170").unwrap(),
                expands_to: limit_expand_tight,
                expand_duration: U256::from(600),
            },
            borrowable_token1: TokenLimit {
                available: U256::from_str("941825058374170").unwrap(),
                expands_to: limit_expand_tight,
                expand_duration: U256::from(600),
            },
        }
    }
    fn new_col_reserves_one() -> CollateralReserves {
        CollateralReserves {
            token0_real_reserves: U256::from_str("20000000006000000").unwrap(),
            token1_real_reserves: U256::from_str("20000000000500000").unwrap(),
            token0_imaginary_reserves: U256::from_str("389736659726997981").unwrap(),
            token1_imaginary_reserves: U256::from_str("389736659619871949").unwrap(),
        }
    }

    fn new_col_reserves_empty() -> CollateralReserves {
        CollateralReserves {
            token0_real_reserves: U256::ZERO,
            token1_real_reserves: U256::ZERO,
            token0_imaginary_reserves: U256::ZERO,
            token1_imaginary_reserves: U256::ZERO,
        }
    }

    fn new_debt_reserves_empty() -> DebtReserves {
        DebtReserves {
            token0_real_reserves: U256::ZERO,
            token1_real_reserves: U256::ZERO,
            token0_imaginary_reserves: U256::ZERO,
            token1_imaginary_reserves: U256::ZERO,
            token0_debt: U256::ZERO,
            token1_debt: U256::ZERO,
        }
    }

    fn new_debt_reserves_one() -> DebtReserves {
        DebtReserves {
            token0_real_reserves: U256::from_str("9486832995556050").unwrap(),
            token1_real_reserves: U256::from_str("9486832993079885").unwrap(),
            token0_imaginary_reserves: U256::from_str("184868330099560759").unwrap(),
            token1_imaginary_reserves: U256::from_str("184868330048879109").unwrap(),
            token0_debt: U256::ZERO,
            token1_debt: U256::ZERO,
        }
    }

    pub fn get_approx_center_price_in(
        amount_to_swap: U256,
        swap0_to_1: bool,
        col_reserves: &CollateralReserves,
        debt_reserves: &DebtReserves,
    ) -> Result<U256, anyhow::Error> {
        let col_pool_enabled = !col_reserves
            .token0_real_reserves
            .is_zero() &&
            !col_reserves
                .token1_real_reserves
                .is_zero() &&
            !col_reserves
                .token0_imaginary_reserves
                .is_zero() &&
            !col_reserves
                .token1_imaginary_reserves
                .is_zero();

        let debt_pool_enabled = !debt_reserves
            .token0_real_reserves
            .is_zero() &&
            !debt_reserves
                .token1_real_reserves
                .is_zero() &&
            !debt_reserves
                .token0_imaginary_reserves
                .is_zero() &&
            !debt_reserves
                .token1_imaginary_reserves
                .is_zero();

        let (col_i_reserve_in, col_i_reserve_out, debt_i_reserve_in, debt_i_reserve_out) =
            if swap0_to_1 {
                (
                    col_reserves.token0_imaginary_reserves,
                    col_reserves.token1_imaginary_reserves,
                    debt_reserves.token0_imaginary_reserves,
                    debt_reserves.token1_imaginary_reserves,
                )
            } else {
                (
                    col_reserves.token1_imaginary_reserves,
                    col_reserves.token0_imaginary_reserves,
                    debt_reserves.token1_imaginary_reserves,
                    debt_reserves.token0_imaginary_reserves,
                )
            };

        let a = if col_pool_enabled && debt_pool_enabled {
            swap_routing_in(
                amount_to_swap,
                col_i_reserve_out,
                col_i_reserve_in,
                debt_i_reserve_out,
                debt_i_reserve_in,
            )
        } else if debt_pool_enabled {
            U256::MAX // equivalent to -1 in Go logic for error handling
        } else if col_pool_enabled {
            amount_to_swap
                .checked_add(U256::from(1))
                .unwrap()
        } else {
            bail!("No pools are enabled");
        };

        let (amount_in_collateral, amount_in_debt) = if a == U256::MAX || a == U256::ZERO {
            (U256::ZERO, amount_to_swap)
        } else if a >= amount_to_swap {
            (amount_to_swap, U256::ZERO)
        } else {
            (a, amount_to_swap - a)
        };

        let price = if amount_in_collateral > amount_in_debt {
            if swap0_to_1 {
                col_i_reserve_out
                    .checked_mul(constant::B_I1E27)
                    .unwrap() /
                    col_i_reserve_in
            } else {
                col_i_reserve_in
                    .checked_mul(constant::B_I1E27)
                    .unwrap() /
                    col_i_reserve_out
            }
        } else if swap0_to_1 {
            debt_i_reserve_out
                .checked_mul(constant::B_I1E27)
                .unwrap() /
                debt_i_reserve_in
        } else {
            debt_i_reserve_in
                .checked_mul(constant::B_I1E27)
                .unwrap() /
                debt_i_reserve_out
        };

        Ok(price)
    }

    pub fn get_approx_center_price_out(
        amount_out: U256,
        swap0_to_1: bool,
        col_reserves: &CollateralReserves,
        debt_reserves: &DebtReserves,
    ) -> Result<U256, SwapError> {
        let col_pool_enabled = col_reserves.token0_real_reserves > U256::ZERO &&
            col_reserves.token1_real_reserves > U256::ZERO &&
            col_reserves.token0_imaginary_reserves > U256::ZERO &&
            col_reserves.token1_imaginary_reserves > U256::ZERO;

        let debt_pool_enabled = debt_reserves.token0_real_reserves > U256::ZERO &&
            debt_reserves.token1_real_reserves > U256::ZERO &&
            debt_reserves.token0_imaginary_reserves > U256::ZERO &&
            debt_reserves.token1_imaginary_reserves > U256::ZERO;

        let (col_i_reserve_in, col_i_reserve_out, debt_i_reserve_in, debt_i_reserve_out) =
            if swap0_to_1 {
                (
                    col_reserves.token0_imaginary_reserves,
                    col_reserves.token1_imaginary_reserves,
                    debt_reserves.token0_imaginary_reserves,
                    debt_reserves.token1_imaginary_reserves,
                )
            } else {
                (
                    col_reserves.token1_imaginary_reserves,
                    col_reserves.token0_imaginary_reserves,
                    debt_reserves.token1_imaginary_reserves,
                    debt_reserves.token0_imaginary_reserves,
                )
            };

        let a = if col_pool_enabled && debt_pool_enabled {
            swap_routing_out(
                amount_out,
                col_i_reserve_in,
                col_i_reserve_out,
                debt_i_reserve_in,
                debt_i_reserve_out,
            )
        } else if debt_pool_enabled {
            U256::MAX // Special case: Route entirely from debt pool
        } else if col_pool_enabled {
            amount_out + U256::ONE // Special case: Route entirely from collateral pool
        } else {
            return Err(SwapError::NoPoolsEnabled);
        };

        let mut amount_in_collateral = U256::ZERO;
        let mut amount_in_debt = U256::ZERO;

        if a <= U256::ZERO {
            amount_in_debt = get_amount_in(amount_out, debt_i_reserve_in, debt_i_reserve_out);
        } else if a >= amount_out {
            amount_in_collateral = get_amount_in(amount_out, col_i_reserve_in, col_i_reserve_out);
        } else {
            amount_in_collateral = get_amount_in(a, col_i_reserve_in, col_i_reserve_out);
            amount_in_debt = get_amount_in(amount_out - a, debt_i_reserve_in, debt_i_reserve_out);
        }

        let price = if amount_in_collateral > amount_in_debt {
            if swap0_to_1 {
                col_i_reserve_out * constant::B_I1E27 / col_i_reserve_in
            } else {
                col_i_reserve_in * constant::B_I1E27 / col_i_reserve_out
            }
        } else if swap0_to_1 {
            debt_i_reserve_out * constant::B_I1E27 / debt_i_reserve_in
        } else {
            debt_i_reserve_in * constant::B_I1E27 / debt_i_reserve_out
        };

        Ok(price)
    }

    #[test]
    fn test_delta_transition_from_attribute() {
        let (_, _, mut pool) = setup_fluid_pool(U256::ONE);
        let sync_time: u64 = 1_700_000_000;
        let delta = ProtocolStateDelta {
            updated_attributes: HashMap::from(vm::pending_state_attributes(
                alloy::sol_types::SolValue::abi_encode(&vm::sample_pool_with_reserves()),
                sync_time,
            )),
            ..Default::default()
        };

        pool.delta_transition(delta, &HashMap::new(), &Balances::default())
            .expect("delta transition from attribute failed");

        // Values must come from the attribute bytes; a VM call would fail here because the
        // shared engine has no block set.
        assert_eq!(
            pool.collateral_reserves
                .token0_real_reserves,
            U256::from(1u64)
        );
        assert_eq!(
            pool.collateral_reserves
                .token1_imaginary_reserves,
            U256::from(4u64)
        );
        assert_eq!(pool.debt_reserves.token0_real_reserves, U256::from(13u64));
        assert_eq!(
            pool.debt_reserves
                .token1_imaginary_reserves,
            U256::from(16u64)
        );
        assert_eq!(
            pool.dex_limits
                .withdrawable_token0
                .available,
            U256::from(21u64)
        );
        assert_eq!(
            pool.dex_limits
                .borrowable_token1
                .expand_duration,
            U256::from(32u64)
        );
        assert_eq!(pool.fee, U256::from(41u64));
        assert_eq!(pool.center_price, U256::from(42u64));
        assert_eq!(pool.sync_time, sync_time);
        // Pool reserves are recomputed from the new limits and reserves:
        // withdrawable + borrowable expands_to caps the summed real reserves.
        assert_eq!(pool.pool_reserve0, U256::from(22u64 + 28u64));
        assert_eq!(pool.pool_reserve1, U256::from(25u64 + 31u64));
    }

    fn reserves_delta(paused: Option<&[u8]>, unpause: bool) -> ProtocolStateDelta {
        let mut updated_attributes = HashMap::from(vm::pending_state_attributes(
            alloy::sol_types::SolValue::abi_encode(&vm::sample_pool_with_reserves()),
            1_700_000_000,
        ));
        if let Some(value) = paused {
            updated_attributes.insert(PAUSED_ATTRIBUTE.to_string(), Bytes::from(value.to_vec()));
        }
        let deleted_attributes = if unpause {
            std::collections::HashSet::from([PAUSED_ATTRIBUTE.to_string()])
        } else {
            std::collections::HashSet::new()
        };
        ProtocolStateDelta { updated_attributes, deleted_attributes, ..Default::default() }
    }

    #[rstest]
    #[case::fluid_pause(&[1], true)]
    #[case::indexer_tracing_error(&[2], false)]
    #[case::indexer_metadata_error(&[3], false)]
    #[case::zero(&[0], false)]
    #[case::empty(&[], false)]
    fn test_delta_transition_sets_paused(#[case] value: &[u8], #[case] expected: bool) {
        let (_, _, mut pool) = setup_fluid_pool(U256::ONE);

        pool.delta_transition(
            reserves_delta(Some(value), false),
            &HashMap::new(),
            &Balances::default(),
        )
        .unwrap();

        assert_eq!(pool.paused, expected);
    }

    #[test]
    fn test_delta_transition_keeps_paused_without_pause_attribute() {
        let (_, _, mut pool) = setup_fluid_pool(U256::ONE);
        pool.paused = true;

        pool.delta_transition(reserves_delta(None, false), &HashMap::new(), &Balances::default())
            .unwrap();

        assert!(pool.paused);
    }

    #[test]
    fn test_delta_transition_unpauses_on_deleted_pause_attribute() {
        let (_, _, mut pool) = setup_fluid_pool(U256::ONE);
        pool.paused = true;

        pool.delta_transition(reserves_delta(None, true), &HashMap::new(), &Balances::default())
            .unwrap();

        assert!(!pool.paused);
    }

    #[test]
    fn test_paused_pool_quotes_nothing() {
        let (wsteth, eth, mut pool) = wsteth_eth_pool_23526115();
        pool.paused = true;
        let amount_in = BigUint::from(10u64).pow(18);

        let quote = pool.get_amount_out(amount_in, &wsteth, &eth);
        let limits = pool
            .get_limits(wsteth.address, eth.address)
            .unwrap();

        assert!(
            matches!(quote, Err(SimulationError::RecoverableError(ref m)) if m.contains("paused"))
        );
        assert_eq!(limits, (BigUint::ZERO, BigUint::ZERO));
    }

    #[test]
    fn test_unpaused_pool_quotes() {
        let (wsteth, eth, pool) = wsteth_eth_pool_23526115();

        let quote = pool
            .get_amount_out(BigUint::from(10u64).pow(18), &wsteth, &eth)
            .unwrap();

        assert!(quote.amount > BigUint::ZERO);
    }

    #[test]
    fn test_delta_transition_attribute_without_timestamp() {
        let (_, _, mut pool) = setup_fluid_pool(U256::ONE);
        let delta = ProtocolStateDelta {
            updated_attributes: HashMap::from([(
                vm::POOL_RESERVES_ADJUSTED_ATTRIBUTE.to_string(),
                Bytes::from(alloy::sol_types::SolValue::abi_encode(
                    &vm::sample_pool_with_reserves(),
                )),
            )]),
            ..Default::default()
        };

        let result = pool.delta_transition(delta, &HashMap::new(), &Balances::default());

        match result {
            Err(TransitionError::MissingAttribute(attr)) => {
                assert_eq!(attr, vm::BLOCK_TIMESTAMP_ATTRIBUTE)
            }
            other => panic!("expected MissingAttribute error, got {other:?}"),
        }
    }

    #[test]
    fn test_failed_delta_transition_leaves_state_unchanged() {
        let delta = ProtocolStateDelta {
            updated_attributes: HashMap::from([
                (
                    vm::POOL_RESERVES_ADJUSTED_ATTRIBUTE.to_string(),
                    Bytes::from(alloy::sol_types::SolValue::abi_encode(
                        &vm::sample_pool_with_reserves(),
                    )),
                ),
                (vm::BLOCK_TIMESTAMP_ATTRIBUTE.to_string(), Bytes::from(vec![0; 7])),
                (PAUSED_ATTRIBUTE.to_string(), Bytes::from(vec![1])),
            ]),
            ..Default::default()
        };
        let (_, _, mut pool) = setup_fluid_pool(U256::ONE);
        let before = pool.clone();

        assert!(pool
            .delta_transition(delta, &HashMap::new(), &Balances::default())
            .is_err());

        assert_eq!(pool, before);
    }

    #[test]
    fn test_delta_transition_rejects_malformed_timestamp() {
        for timestamp in [vec![0; 7], vec![0; 9], vec![0; 32]] {
            let delta = ProtocolStateDelta {
                updated_attributes: HashMap::from([
                    (
                        vm::POOL_RESERVES_ADJUSTED_ATTRIBUTE.to_string(),
                        Bytes::from(alloy::sol_types::SolValue::abi_encode(
                            &vm::sample_pool_with_reserves(),
                        )),
                    ),
                    (vm::BLOCK_TIMESTAMP_ATTRIBUTE.to_string(), Bytes::from(timestamp.clone())),
                ]),
                ..Default::default()
            };
            let (_, _, mut pool) = setup_fluid_pool(U256::ONE);

            let result = pool.delta_transition(delta, &HashMap::new(), &Balances::default());

            match result {
                Err(TransitionError::DecodeError(message)) => {
                    assert!(message.contains(&format!("got {} bytes", timestamp.len())));
                }
                other => panic!("expected DecodeError, got {other:?}"),
            }
        }
    }

    #[test]
    fn test_calc_amount_out_zero2one() {
        let (wsteth, eth, pool) = setup_fluid_pool(U256::ONE);
        let cases = [
            ("1000000000000000000", "1179917402128000000"),
            ("500000000000000000", "589961060629000000"),
        ];
        for (amount_in_str, exp_out_str) in cases.into_iter() {
            let exp_out = BigUint::from_str_radix(exp_out_str, 10).unwrap();
            let res = pool
                .get_amount_out(BigUint::from_str_radix(amount_in_str, 10).unwrap(), &wsteth, &eth)
                .unwrap();

            assert_eq!(res.amount, exp_out);
        }
    }

    #[test]
    fn test_calc_amount_out_one2zero() {
        let center_price = U256::from_str("1200000000000000000000000000").unwrap();
        let (wsteth, eth, pool) = setup_fluid_pool(center_price);
        let cases = [("800000000000000000", "677868867152000000")];
        for (amount_in_str, exp_out_str) in cases.into_iter() {
            let exp_out = BigUint::from_str_radix(exp_out_str, 10).unwrap();
            let res = pool
                .get_amount_out(BigUint::from_str_radix(amount_in_str, 10).unwrap(), &eth, &wsteth)
                .unwrap();

            assert_eq!(res.amount, exp_out);
        }
    }

    fn setup_pool_with_decimals(center_price: U256, decimals: u32) -> (Token, Token, FluidV1) {
        let (mut token0, mut token1, pool) = setup_fluid_pool(center_price);
        token0.decimals = decimals;
        token1.decimals = decimals;
        let pool = FluidV1::new(
            &pool.pool_address,
            &token0,
            &token1,
            pool.collateral_reserves.clone(),
            pool.debt_reserves.clone(),
            limits_wide(),
            pool.center_price,
            pool.fee,
            pool.sync_time,
            unbounded_liquidity(U256::from(SETUP_POOL_PRICE), [decimals, decimals]),
        );
        (token0, token1, pool)
    }

    // Real reserves cap the move at a few bps. The tolerance is below the move, so a wrong
    // amount leaves the band. One2zero needs a different center price to stay within limits.
    #[rstest]
    #[case::zero2one(true, U256::ONE, 18, 0.9998)]
    #[case::one2zero(false, U256::from(12u64) * U256::from(10u64).pow(U256::from(26u64)), 18, 0.99995)]
    #[case::six_decimals(true, U256::ONE, 6, 0.9998)]
    fn test_swap_to_price_lands_in_band(
        #[case] zero2one: bool,
        #[case] center_price: U256,
        #[case] decimals: u32,
        #[case] multiplier: f64,
    ) {
        let (token0, token1, pool) = setup_pool_with_decimals(center_price, decimals);
        let (token_in, token_out) = if zero2one { (token0, token1) } else { (token1, token0) };
        let target = pool
            .spot_price(&token_in, &token_out)
            .unwrap() *
            multiplier;
        let params = target_price_params(
            &token_in,
            &token_out,
            to_price(target, &token_in, &token_out),
            1e-5,
        );

        let swap = pool.query_pool_swap(&params).unwrap();

        assert!(swap.price_points().is_none(), "expected the closed form");
        let new_spot = swap
            .new_state()
            .spot_price(&token_in, &token_out)
            .unwrap();
        assert!(
            new_spot >= target * (1.0 - 1e-12) && new_spot <= target * (1.0 + 1e-5),
            "{new_spot}"
        );
    }

    #[test]
    fn test_swap_to_price_target_above_spot() {
        let (wsteth, eth, pool) = setup_fluid_pool(U256::ONE);
        let spot = pool.spot_price(&wsteth, &eth).unwrap();
        let params =
            target_price_params(&wsteth, &eth, to_price(spot * 1.01, &wsteth, &eth), 0.001);

        let result = pool.query_pool_swap(&params);

        assert!(matches!(result, Err(SimulationError::InvalidInput(..))), "{result:?}");
    }

    #[test]
    fn test_swap_to_price_target_equal_to_spot() {
        let (wsteth, eth, pool) = setup_fluid_pool(U256::ONE);
        let spot = pool.spot_price(&wsteth, &eth).unwrap();
        // spot is in [1, 2), so spot * 2^52 is an exact integer.
        let scale = 1u128 << 52;
        #[expect(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "the scaled spot is a positive exact integer below 2^53"
        )]
        let target_numerator = (spot * scale as f64) as u128;
        let target = Price::new(BigUint::from(target_numerator), BigUint::from(scale));
        let params = target_price_params(&wsteth, &eth, target, 0.001);

        let swap = pool.query_pool_swap(&params).unwrap();

        assert_eq!(swap.amount_in(), &BigUint::ZERO);
        assert!(swap.new_state().eq(&pool));
    }

    #[test]
    fn test_swap_to_price_outside_band_uses_numerical_search() {
        // With 6 decimals the closed-form input rounds down, so the new spot price misses a zero
        // tolerance band.
        let (token0, token1, pool) = setup_pool_with_decimals(U256::ONE, 6);
        let spot = pool
            .spot_price(&token0, &token1)
            .unwrap();
        let params =
            target_price_params(&token0, &token1, to_price(spot * 0.9998, &token0, &token1), 0.0);

        let swap = pool.query_pool_swap(&params).unwrap();

        assert!(swap.price_points().is_some(), "expected the numerical search");
    }

    #[test]
    fn test_amount_out_exceeds_reserve() {
        let (wsteth, eth, mut pool) = setup_fluid_pool(U256::ONE);
        // set custom reserves to trigger the error
        pool.pool_reserve0 = U256::from_str("18760613183894").unwrap();
        pool.pool_reserve1 = U256::from_str("22123580158026").unwrap();
        let amount_in = BigUint::from_str_radix("30000000000000000000", 10).unwrap(); // 300 wstETH
        let result = pool.get_amount_out(amount_in, &wsteth, &eth);

        assert!(result.is_err(), "Expected an error for exceeding reserves");
        assert_eq!(
            result.unwrap_err().to_string(),
            SimulationError::from(SwapError::InsufficientReserve).to_string()
        );
    }

    #[test]
    fn test_swap_in() {
        let sync_time = TEST_NOW;

        assert_swap_in_result(
            true,
            U256::from(1_000_000_000_000_000u128), // 1e15
            new_col_reserves_one(),
            new_debt_reserves_one(),
            "998262697204710000000",
            12,
            18,
            limits_wide(),
            sync_time - 10,
        );

        assert_swap_in_result(
            true,
            U256::from(1_000_000_000_000_000u128),
            new_col_reserves_empty(),
            new_debt_reserves_one(),
            "994619847016724000000",
            12,
            18,
            limits_wide(),
            sync_time - 10,
        );

        assert_swap_in_result(
            true,
            U256::from(1_000_000_000_000_000u128),
            new_col_reserves_one(),
            new_debt_reserves_empty(),
            "997440731289905000000",
            12,
            18,
            limits_wide(),
            sync_time - 10,
        );

        assert_swap_in_result(
            false,
            U256::from(1_000_000_000_000_000u128),
            new_col_reserves_one(),
            new_debt_reserves_one(),
            "998262697752553000000",
            12,
            18,
            limits_wide(),
            sync_time - 10,
        );

        assert_swap_in_result(
            false,
            U256::from(1_000_000_000_000_000u128),
            new_col_reserves_empty(),
            new_debt_reserves_one(),
            "994619847560607000000",
            12,
            18,
            limits_wide(),
            sync_time - 10,
        );

        assert_swap_in_result(
            false,
            U256::from(1_000_000_000_000_000u128),
            new_col_reserves_one(),
            new_debt_reserves_empty(),
            "997440731837532000000",
            12,
            18,
            limits_wide(),
            sync_time - 10,
        );
    }

    /// Asserts that a swap produces the expected output amount.
    ///
    /// # Arguments
    /// - `swap0_to_1`: Direction of the swap.
    /// - `amount_in`: Total amount in.
    /// - `col_reserves`: Collateral reserves.
    /// - `debt_reserves`: Debt reserves.
    /// - `expected_amount_out`: Expected output amount as a string.
    /// - `in_decimals`: Decimals for the input token.
    /// - `out_decimals`: Decimals for the output token.
    /// - `limits`: Dex limits.
    /// - `sync_time`: When the state was synced, measured against `TEST_NOW`.
    #[expect(
        clippy::too_many_arguments,
        reason = "test helper takes every input and expected output of a swap case"
    )]
    fn assert_swap_in_result(
        swap0_to_1: bool,
        amount_in: U256,
        mut col_reserves: CollateralReserves,
        mut debt_reserves: DebtReserves,
        expected_amount_out: &str,
        in_decimals: i64,
        out_decimals: i64,
        mut limits: DexLimits,
        sync_time: u64,
    ) {
        let price =
            get_approx_center_price_in(amount_in, swap0_to_1, &col_reserves, &debt_reserves)
                .expect("Failed to get approx center price");

        let adjusted_amount_in = to_adjusted_amount(amount_in, in_decimals);
        let out_amt = swap_in_adjusted(
            swap0_to_1,
            adjusted_amount_in,
            &mut col_reserves,
            &mut debt_reserves,
            out_decimals,
            &mut limits,
            price,
            elapsed_since(sync_time),
            None,
        )
        .expect("Failed to calculate swap in adjusted");

        assert_eq!(expected_amount_out, out_amt.to_string(), "Amount out mismatch");
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "test helper takes every input and expected output of a swap case"
    )]
    fn assert_swap_out_result(
        swap0_to_1: bool,
        amount_out: U256,
        mut col_reserves: CollateralReserves,
        mut debt_reserves: DebtReserves,
        expected_amount_in: &str,
        in_decimals: i64,
        out_decimals: i64,
        mut limits: DexLimits,
        sync_time: i64,
    ) {
        let price =
            get_approx_center_price_out(amount_out, swap0_to_1, &col_reserves, &debt_reserves)
                .expect("failed to get approx center price");

        let in_amt = swap_out_adjusted(
            swap0_to_1,
            to_adjusted_amount(amount_out, out_decimals),
            &mut col_reserves,
            &mut debt_reserves,
            in_decimals,
            out_decimals,
            &mut limits,
            price,
            elapsed_since(u64::try_from(sync_time).unwrap()),
        )
        .expect("swap_out_adjusted failed");

        assert_eq!(expected_amount_in, from_adjusted_amount(in_amt, in_decimals).to_string());
    }

    // The dex limits expand with the execution block's time, not the wall clock: on
    // `test_swap_in_limits`'s reserves and limits, 100 tokens hit the borrow limit 5 seconds after
    // the sync and pass once the limits have expanded for 6000 seconds.
    #[test]
    fn test_limits_expand_to_execution_block() {
        // 12 decimals in, 18 out, as `test_swap_in_limits` swaps.
        let token = |address: &str, decimals: u32| {
            let address = Bytes::from_str(address).unwrap();
            Token::new(&address, "T", decimals, 0, &[Some(0)], Chain::Ethereum, 100)
        };
        let (token0, token1) = (
            token("0x1000000000000000000000000000000000000000", 12),
            token("0x2000000000000000000000000000000000000000", 18),
        );
        let price = get_approx_center_price_out(
            U256::from(1_000_000_000_000_000u128),
            true,
            &new_col_reserves_one(),
            &new_debt_reserves_one(),
        )
        .unwrap();
        let mut pool = FluidV1::new(
            &Bytes::from_str("0x0B1a513ee24972DAEf112bC777a5610d4325C9e7").unwrap(),
            &token0,
            &token1,
            new_col_reserves_one(),
            new_debt_reserves_one(),
            limits_tight(),
            price,
            U256::ZERO,
            TEST_NOW,
            unbounded_liquidity(price, [12, 18]),
        );
        // Debts at the imaginary reserves, so Liquidity's protocol checks pass the swap.
        pool.debt_reserves.token0_debt = pool
            .debt_reserves
            .token0_imaginary_reserves;
        pool.debt_reserves.token1_debt = pool
            .debt_reserves
            .token1_imaginary_reserves;
        let amount_in = BigUint::from(10u128.pow(14));

        // A new execution timestamp moves the expanding limits, so the state reports a change.
        assert!(pool.apply_block(&BlockContext::new(1, TEST_NOW + 5)));
        let err = pool
            .get_amount_out(amount_in.clone(), &token0, &token1)
            .unwrap_err();
        assert!(err.to_string().contains("borrowable"), "{err}");

        pool.apply_block(&BlockContext::new(2, TEST_NOW + 6000));
        pool.get_amount_out(amount_in, &token0, &token1)
            .unwrap();
    }

    #[test]
    fn test_swap_in_limits() {
        let sync_time = TEST_NOW;

        // when limits hit
        let price = get_approx_center_price_in(
            U256::from(1_000_000_000_000_000u128),
            true,
            &new_col_reserves_one(),
            &new_debt_reserves_one(),
        )
        .unwrap();

        let res = swap_in_adjusted(
            true,
            U256::from(1_000_000_000_000_000u128),
            &mut new_col_reserves_one(),
            &mut new_debt_reserves_one(),
            18,
            &mut limits_tight(),
            price,
            elapsed_since(sync_time - 10),
            None,
        );

        assert_eq!(res.unwrap_err().to_string(), SwapError::InsufficientBorrowable.to_string());

        // when expanded
        let price = get_approx_center_price_out(
            U256::from(1_000_000_000_000_000u128),
            true,
            &new_col_reserves_one(),
            &new_debt_reserves_one(),
        )
        .unwrap();

        let out_amt = swap_in_adjusted(
            true,
            U256::from(1_000_000_000_000_000u128),
            &mut new_col_reserves_one(),
            &mut new_debt_reserves_one(),
            18,
            &mut limits_tight(),
            price,
            elapsed_since(sync_time - 6000),
            None,
        )
        .unwrap();

        assert_eq!(out_amt.to_string(), "998262697204710000000");

        // when reserves limit is hit
        let price = get_approx_center_price_out(
            U256::from(50_000_000_000_000_000u128),
            true,
            &new_col_reserves_one(),
            &new_debt_reserves_one(),
        )
        .unwrap();

        let res = swap_in_adjusted(
            true,
            U256::from(50_000_000_000_000_000u128),
            &mut new_col_reserves_one(),
            &mut new_debt_reserves_one(),
            18,
            &mut limits_wide(),
            price,
            elapsed_since(sync_time - 10),
            None,
        );

        assert_eq!(res.unwrap_err().to_string(), SwapError::InsufficientReserve.to_string());
    }

    // Liquidity rounds a withdraw or borrow up to raw units while the resolver rounds the
    // position and its limit down separately, so the reported limit can be one raw unit more than
    // Liquidity lets through. On `test_swap_in`'s debt-only and collateral-only swaps of 1e15
    // (18-decimal output), a limit equal to the output fails and one raw unit more passes.
    #[rstest]
    #[case::borrow_at_limit(true, 0, false)]
    #[case::borrow_one_unit_below(true, 1, true)]
    #[case::withdraw_at_limit(false, 0, false)]
    #[case::withdraw_one_unit_below(false, 1, true)]
    fn test_out_limit_keeps_one_raw_unit(
        #[case] debt_pool: bool,
        #[case] headroom: u64,
        #[case] accepted: bool,
    ) {
        let (col_reserves, debt_reserves) = if debt_pool {
            (new_col_reserves_empty(), new_debt_reserves_one())
        } else {
            (new_col_reserves_one(), new_debt_reserves_empty())
        };
        let amount_in = U256::from(1_000_000_000_000_000u128);
        let swap = |limits: &mut DexLimits| {
            swap_in_adjusted(
                true,
                amount_in,
                &mut col_reserves.clone(),
                &mut debt_reserves.clone(),
                18,
                limits,
                U256::from(1_000_000_000_000_000_000_000_000_000u128),
                0,
                None,
            )
        };
        let amount_out = swap(&mut limits_wide()).unwrap();
        let mut limits = limits_wide();
        let limit = amount_out + U256::from(headroom);
        if debt_pool {
            limits.borrowable_token1.available = limit;
        } else {
            limits.withdrawable_token1.available = limit;
        }

        let result = swap(&mut limits);

        assert_eq!(result.is_ok(), accepted, "{result:?}");
    }

    #[rstest]
    #[case::one_unit_below(10, 9, 9, true)]
    #[case::withdraw_at_limit(10, 10, 0, false)]
    #[case::borrow_at_limit(10, 0, 10, false)]
    #[case::nothing_against_zero_limits(0, 0, 0, true)]
    fn test_out_limits_verify(
        #[case] limit: u64,
        #[case] withdraw: u64,
        #[case] borrow: u64,
        #[case] accepted: bool,
    ) {
        let limits = OutLimits { withdrawable: U256::from(limit), borrowable: U256::from(limit) };

        let result = limits.verify(U256::from(withdraw), U256::from(borrow));

        assert_eq!(result.is_ok(), accepted, "{result:?}");
    }

    #[test]
    fn test_swap_in_adjusted_compare_estimate_in() {
        let now = TEST_NOW;
        let expected_amount_out = U256::from_str("1180035404724000000").unwrap();
        let mut col_reserves = CollateralReserves {
            token0_real_reserves: U256::from_str("2169934539358").unwrap(),
            token1_real_reserves: U256::from_str("19563846299171").unwrap(),
            token0_imaginary_reserves: U256::from_str("62490032619260838").unwrap(),
            token1_imaginary_reserves: U256::from_str("73741038977020279").unwrap(),
        };
        let mut debt_reserves = DebtReserves {
            token0_real_reserves: U256::from_str("2169108220421").unwrap(),
            token1_real_reserves: U256::from_str("19572550738602").unwrap(),
            token0_imaginary_reserves: U256::from_str("62511862774117387").unwrap(),
            token1_imaginary_reserves: U256::from_str("73766803277429176").unwrap(),
            token0_debt: U256::ZERO,
            token1_debt: U256::ZERO,
        };
        let amount_in = U256::from(1000000000000u128); // 1e12
        let price = get_approx_center_price_in(amount_in, true, &col_reserves, &debt_reserves)
            .expect("Failed to get approximate center price");

        let out_amt = swap_in_adjusted(
            true,
            amount_in,
            &mut col_reserves,
            &mut debt_reserves,
            18,
            &mut limits_wide(),
            price,
            elapsed_since(now - 10),
            None,
        )
        .expect("Failed to swap in adjusted");

        assert_eq!(expected_amount_out, out_amt);
    }

    #[test]
    fn test_swap_in_debt_empty() {
        let now = TEST_NOW;

        assert_swap_in_result(
            true,
            U256::from_str("1000000000000000").unwrap(),
            new_col_reserves_empty(),
            new_debt_reserves_one(),
            "994619847016724",
            12,
            12,
            limits_wide(),
            now - 10,
        );

        assert_swap_in_result(
            false,
            U256::from_str("1000000000000000").unwrap(),
            new_col_reserves_empty(),
            new_debt_reserves_one(),
            "994619847560607",
            12,
            12,
            limits_wide(),
            now - 10,
        )
    }

    #[test]
    fn test_swap_in_col_empty() {
        let now = TEST_NOW;

        assert_swap_in_result(
            true,
            U256::from_str("1000000000000000").unwrap(),
            new_col_reserves_one(),
            new_debt_reserves_empty(),
            "997440731289905",
            12,
            12,
            limits_wide(),
            now - 10,
        );

        assert_swap_in_result(
            false,
            U256::from_str("1000000000000000").unwrap(),
            new_col_reserves_one(),
            new_debt_reserves_empty(),
            "997440731837532",
            12,
            12,
            limits_wide(),
            now - 10,
        )
    }

    #[test]
    fn test_swap_out() {
        let sync_time = (i64::try_from(TEST_NOW).unwrap()) - 10;

        assert_swap_out_result(
            true,
            U256::from(1_000_000_000_000_000u64),
            new_col_reserves_one(),
            new_debt_reserves_one(),
            "1001743360284199",
            12,
            12,
            limits_wide(),
            sync_time,
        );

        assert_swap_out_result(
            true,
            U256::from(1_000_000_000_000_000u64),
            new_col_reserves_empty(),
            new_debt_reserves_one(),
            "1005438674786548",
            12,
            12,
            limits_wide(),
            sync_time,
        );

        assert_swap_out_result(
            true,
            U256::from(1_000_000_000_000_000u64),
            new_col_reserves_one(),
            new_debt_reserves_empty(),
            "1002572435818386",
            12,
            12,
            limits_wide(),
            sync_time,
        );

        assert_swap_out_result(
            false,
            U256::from(1_000_000_000_000_000u64),
            new_col_reserves_one(),
            new_debt_reserves_one(),
            "1001743359733488",
            12,
            12,
            limits_wide(),
            sync_time,
        );

        assert_swap_out_result(
            false,
            U256::from(1_000_000_000_000_000u64),
            new_col_reserves_empty(),
            new_debt_reserves_one(),
            "1005438674233767",
            12,
            12,
            limits_wide(),
            sync_time,
        );

        assert_swap_out_result(
            false,
            U256::from(1_000_000_000_000_000u64),
            new_col_reserves_one(),
            new_debt_reserves_empty(),
            "1002572435266527",
            12,
            12,
            limits_wide(),
            sync_time,
        );
    }

    #[test]
    fn test_swap_out_limits() {
        let sync_time_recent = (TEST_NOW) - 10;

        let sync_time_expanded = sync_time_recent - 5990; // ~6000 seconds earlier

        // --- when limits hit ---
        let price = get_approx_center_price_out(
            U256::from(1_000_000_000_000_000u64),
            true,
            &new_col_reserves_one(),
            &new_debt_reserves_one(),
        )
        .unwrap();

        let result = swap_out_adjusted(
            true,
            U256::from(1_000_000_000_000_000u64),
            &mut new_col_reserves_one(),
            &mut new_debt_reserves_one(),
            12,
            18,
            &mut limits_tight(),
            price,
            elapsed_since(sync_time_recent),
        );

        assert!(matches!(result, Err(SwapError::InsufficientBorrowable)));

        // --- when expanded ---
        let price = get_approx_center_price_out(
            U256::from(1_000_000_000_000_000u64),
            true,
            &new_col_reserves_one(),
            &new_debt_reserves_one(),
        )
        .unwrap();

        let result = swap_out_adjusted(
            true,
            U256::from(1_000_000_000_000_000u64),
            &mut new_col_reserves_one(),
            &mut new_debt_reserves_one(),
            12,
            18,
            &mut limits_tight(),
            price,
            elapsed_since(sync_time_expanded),
        )
        .unwrap();

        assert_eq!(from_adjusted_amount(result, 12).to_string(), "1001743360284199");

        // --- when price diff hit ---
        let price = get_approx_center_price_out(
            U256::from(20_000_000_000_000_000u64),
            true,
            &new_col_reserves_one(),
            &new_debt_reserves_one(),
        )
        .unwrap();

        let result = swap_out_adjusted(
            true,
            U256::from(20_000_000_000_000_000u64),
            &mut new_col_reserves_one(),
            &mut new_debt_reserves_one(),
            12,
            18,
            &mut limits_wide(),
            price,
            elapsed_since(sync_time_recent),
        );

        assert!(matches!(result, Err(SwapError::InsufficientMaxPrice)));

        // --- when reserves limit is hit ---
        let price = get_approx_center_price_out(
            U256::from(30_000_000_000_000_000u64),
            true,
            &new_col_reserves_one(),
            &new_debt_reserves_one(),
        )
        .unwrap();

        let result = swap_out_adjusted(
            true,
            U256::from(30_000_000_000_000_000u64),
            &mut new_col_reserves_one(),
            &mut new_debt_reserves_one(),
            12,
            18,
            &mut limits_wide(),
            price,
            elapsed_since(sync_time_recent),
        );

        assert!(matches!(result, Err(SwapError::InsufficientReserve)));
    }

    #[test]
    fn test_swap_out_empty_debt() {
        let sync_time = (i64::try_from(TEST_NOW).unwrap()) - 10;

        // swap0To1 = true
        assert_swap_out_result(
            true,
            U256::from(994_619_847_016_724u64),
            new_col_reserves_empty(),
            new_debt_reserves_one(),
            "999999999999999",
            12,
            12,
            limits_wide(),
            sync_time,
        );

        // swap0To1 = false
        assert_swap_out_result(
            false,
            U256::from(994_619_847_560_607u64),
            new_col_reserves_empty(),
            new_debt_reserves_one(),
            "999999999999999",
            12,
            12,
            limits_wide(),
            sync_time,
        );
    }

    #[test]
    fn test_swap_out_empty_collateral() {
        let sync_time = (i64::try_from(TEST_NOW).unwrap()) - 10;

        // swap0To1 = true
        assert_swap_out_result(
            true,
            U256::from(997_440_731_289_905u64),
            new_col_reserves_one(),
            new_debt_reserves_empty(),
            "999999999999999",
            12,
            12,
            limits_wide(),
            sync_time,
        );

        // swap0To1 = false
        assert_swap_out_result(
            false,
            U256::from(997_440_731_837_532u64),
            new_col_reserves_one(),
            new_debt_reserves_empty(),
            "999999999999999",
            12,
            12,
            limits_wide(),
            sync_time,
        );
    }

    pub fn new_verify_ratio_col_reserves() -> CollateralReserves {
        CollateralReserves {
            token0_real_reserves: U256::from(2_000_000u64) * U256::from(10u64).pow(U256::from(12)),
            token1_real_reserves: U256::from(15_000u64) * U256::from(10u64).pow(U256::from(12)),
            token0_imaginary_reserves: U256::ZERO,
            token1_imaginary_reserves: U256::ZERO,
        }
    }

    pub fn new_verify_ratio_debt_reserves() -> DebtReserves {
        DebtReserves {
            token0_real_reserves: U256::from(2_000_000u64) * U256::from(10u64).pow(U256::from(12)),
            token1_real_reserves: U256::from(15_000u64) * U256::from(10u64).pow(U256::from(12)),
            token0_imaginary_reserves: U256::ZERO,
            token1_imaginary_reserves: U256::ZERO,
            token0_debt: U256::ZERO,
            token1_debt: U256::ZERO,
        }
    }

    /// Calculate reserves outside a price range
    pub fn calculate_reserves_outside_range(
        geometric_mean_price: U256,
        price_at_range: U256,
        reserve_x: U256,
        reserve_y: U256,
    ) -> (I256, I256) {
        let geometric_mean_price = I256::from(geometric_mean_price);
        let price_at_range = I256::from(price_at_range);
        let reserve_x = I256::from(reserve_x);
        let reserve_y = I256::from(reserve_y);

        let one_e27 = I256::from(constant::B_I1E27);
        let two = I256::try_from(2i8).unwrap();

        // part1 = priceAtRange - geometricMeanPrice
        let part1 = price_at_range
            .checked_sub(geometric_mean_price)
            .expect("priceAtRange must be >= geometricMeanPrice");

        // part2 = (geometricMeanPrice * reserveX + reserveY * 1e27) / (2 * part1)
        let part2 = geometric_mean_price
            .checked_mul(reserve_x)
            .unwrap()
            .checked_add(reserve_y.checked_mul(one_e27).unwrap())
            .unwrap()
            .checked_div(two.checked_mul(part1).unwrap())
            .unwrap();

        // part3 = reserveX * reserveY
        let mut part3 = reserve_x
            .checked_mul(reserve_y)
            .unwrap();

        let one_e50 = I256::try_from(10)
            .unwrap()
            .pow(U256::from(50));

        // Handle overflow
        if part3 < one_e50 {
            part3 = part3
                .checked_mul(one_e27)
                .unwrap()
                .checked_div(part1)
                .unwrap();
        } else {
            part3 = part3
                .checked_div(part1)
                .unwrap()
                .checked_mul(one_e27)
                .unwrap();
        }

        // reserveXOutside = part2 + sqrt(part3 + part2^2)
        let part2_squared = part2.checked_mul(part2).unwrap();
        let inside_sqrt = part3
            .checked_add(part2_squared)
            .unwrap();
        let sqrt_value = I256::from(
            U256::try_from(inside_sqrt)
                .unwrap()
                .root(2),
        );

        let reserve_x_outside = part2.checked_add(sqrt_value).unwrap();

        // reserveYOutside = (reserveXOutside * geometricMeanPrice) / 1e27
        let reserve_y_outside = reserve_x_outside
            .checked_mul(geometric_mean_price)
            .unwrap()
            .checked_div(one_e27)
            .unwrap();

        (reserve_x_outside, reserve_y_outside)
    }

    #[test]
    fn test_swap_in_verify_reserves_in_range() {
        let decimals: i64 = 6;
        let mut col_reserves = new_verify_ratio_col_reserves();
        let mut debt_reserves = new_verify_ratio_debt_reserves();

        let mut price = U256::from_str("1000001000000000000000000000").unwrap();

        // Calculate imaginary reserves for colReserves
        let (reserve_x_outside, reserve_y_outside) = calculate_reserves_outside_range(
            constant::B_I1E27,
            price,
            col_reserves.token0_real_reserves,
            col_reserves.token1_real_reserves,
        );

        col_reserves.token0_imaginary_reserves =
            U256::from(reserve_x_outside + I256::from(col_reserves.token0_real_reserves));
        col_reserves.token1_imaginary_reserves = U256::from(
            I256::from(reserve_y_outside) + I256::from(col_reserves.token1_real_reserves),
        );

        // Calculate imaginary reserves for debtReserves
        let (reserve_x_outside, reserve_y_outside) = calculate_reserves_outside_range(
            constant::B_I1E27,
            price,
            debt_reserves.token0_real_reserves,
            debt_reserves.token1_real_reserves,
        );

        debt_reserves.token0_imaginary_reserves =
            U256::from(reserve_x_outside + I256::from(debt_reserves.token0_real_reserves));
        debt_reserves.token1_imaginary_reserves = U256::from(
            I256::from(reserve_y_outside) + I256::from(debt_reserves.token1_real_reserves),
        );

        let sync_time = TEST_NOW - 10;

        // --- Case: Swap amount triggers revert (14_905)
        let swap_amount = U256::from(14_905) * U256::from(10).pow(U256::from(12)); // decimals factor
        price = get_approx_center_price_in(
            swap_amount,
            true,
            &col_reserves,
            &new_debt_reserves_empty(),
        )
        .unwrap();
        let result = swap_in_adjusted(
            true,
            swap_amount,
            &mut col_reserves,
            &mut new_debt_reserves_empty(),
            decimals,
            &mut limits_wide(),
            price,
            elapsed_since(sync_time),
            None,
        );
        assert!(
            result.is_err(),
            "FAIL: reserves ratio revert NOT hit for col reserves when swap amount 14_905"
        );

        price = get_approx_center_price_in(
            swap_amount,
            true,
            &new_col_reserves_empty(),
            &debt_reserves,
        )
        .unwrap();
        let result = swap_in_adjusted(
            true,
            swap_amount,
            &mut new_col_reserves_empty(),
            &mut debt_reserves,
            decimals,
            &mut limits_wide(),
            price,
            elapsed_since(sync_time),
            None,
        );
        assert!(
            result.is_err(),
            "FAIL: reserves ratio revert NOT hit for debt reserves when swap amount 14_905"
        );

        // --- Refresh reserves
        col_reserves = new_verify_ratio_col_reserves();
        debt_reserves = new_verify_ratio_debt_reserves();

        let (reserve_x_outside, reserve_y_outside) = calculate_reserves_outside_range(
            constant::B_I1E27,
            price,
            col_reserves.token0_real_reserves,
            col_reserves.token1_real_reserves,
        );

        col_reserves.token0_imaginary_reserves =
            U256::from(reserve_x_outside + I256::from(col_reserves.token0_real_reserves));
        col_reserves.token1_imaginary_reserves = U256::from(
            I256::from(reserve_y_outside) + I256::from(col_reserves.token1_real_reserves),
        );

        let (reserve_x_outside, reserve_y_outside) = calculate_reserves_outside_range(
            constant::B_I1E27,
            // The test relies on this price value, obtained by the previous failing calls setup
            //  note that this value is < B_I1E27 so the returned reserves here will be negative
            //  it's unclear if this is expected by the Kyberswap implementation but it seems
            //  more like the value 14_895 was found with this unwanted side effect in place.
            price,
            debt_reserves.token0_real_reserves,
            debt_reserves.token1_real_reserves,
        );
        debt_reserves.token0_imaginary_reserves =
            U256::from(reserve_x_outside + I256::from(debt_reserves.token0_real_reserves));
        debt_reserves.token1_imaginary_reserves = U256::from(
            I256::from(reserve_y_outside) + I256::from(debt_reserves.token1_real_reserves),
        );

        // --- Case: Swap amount should succeed (14_895)
        let swap_amount = U256::from(14_895) * U256::from(10).pow(U256::from(12));

        price = get_approx_center_price_in(
            swap_amount,
            true,
            &col_reserves,
            &new_debt_reserves_empty(),
        )
        .unwrap();
        let result = swap_in_adjusted(
            true,
            swap_amount,
            &mut col_reserves,
            &mut new_debt_reserves_empty(),
            decimals,
            &mut limits_wide(),
            price,
            elapsed_since(sync_time),
            None,
        );
        assert!(
            result.is_ok(),
            "FAIL: reserves ratio revert hit for col reserves when swap amount 14_895"
        );

        price = get_approx_center_price_in(
            swap_amount,
            true,
            &new_col_reserves_empty(),
            &debt_reserves,
        )
        .unwrap();
        let result = swap_in_adjusted(
            true,
            swap_amount,
            &mut new_col_reserves_empty(),
            &mut debt_reserves,
            decimals,
            &mut limits_wide(),
            price,
            elapsed_since(sync_time),
            None,
        );
        assert!(
            result.is_ok(),
            "FAIL: reserves ratio revert hit for debt reserves when swap amount 14_895"
        );
    }

    pub fn new_verify_ratio_col_reserves_swap_out() -> CollateralReserves {
        CollateralReserves {
            token0_real_reserves: U256::from(15_000u64) * U256::from(10u64).pow(U256::from(12)), /* 15_000 * 1e12 */
            token1_real_reserves: U256::from(2_000_000u64) * U256::from(10u64).pow(U256::from(12)), /* 2_000_000 * 1e12 */
            token0_imaginary_reserves: U256::ZERO,
            token1_imaginary_reserves: U256::ZERO,
        }
    }

    pub fn new_verify_ratio_debt_reserves_swap_out() -> DebtReserves {
        DebtReserves {
            token0_real_reserves: U256::from(15_000u64) * U256::from(10u64).pow(U256::from(12)),
            token1_real_reserves: U256::from(2_000_000u64) * U256::from(10u64).pow(U256::from(12)),
            token0_imaginary_reserves: U256::ZERO,
            token1_imaginary_reserves: U256::ZERO,
            token0_debt: U256::ZERO,
            token1_debt: U256::ZERO,
        }
    }

    #[test]
    fn test_swap_out_verify_reserves_in_range() {
        let decimals: i64 = 6;
        let sync_time = TEST_NOW - 10;

        let mut col_reserves = new_verify_ratio_col_reserves_swap_out();
        let mut debt_reserves = new_verify_ratio_debt_reserves_swap_out();

        // price = 1.000001 * 1e27
        let price = U256::from_str("1000001000000000000000000000").unwrap();

        // First reserves calculation
        let (reserve_x_outside, reserve_y_outside) = calculate_reserves_outside_range(
            constant::B_I1E27,
            price,
            col_reserves.token0_real_reserves,
            col_reserves.token1_real_reserves,
        );
        col_reserves.token0_imaginary_reserves =
            U256::from(reserve_x_outside + I256::from(col_reserves.token0_real_reserves));
        col_reserves.token1_imaginary_reserves =
            U256::from(reserve_y_outside + I256::from(col_reserves.token1_real_reserves));

        let (reserve_x_outside, reserve_y_outside) = calculate_reserves_outside_range(
            constant::B_I1E27,
            price,
            debt_reserves.token0_real_reserves,
            debt_reserves.token1_real_reserves,
        );
        debt_reserves.token0_imaginary_reserves =
            U256::from(reserve_x_outside + I256::from(debt_reserves.token0_real_reserves));
        debt_reserves.token1_imaginary_reserves =
            U256::from(reserve_y_outside + I256::from(debt_reserves.token1_real_reserves));

        // Swap amount where revert should hit
        let swap_amount = U256::from(14_766u64) * U256::from(10u64).pow(U256::from(12));

        let price = get_approx_center_price_out(
            swap_amount,
            false,
            &col_reserves,
            &new_debt_reserves_empty(),
        )
        .unwrap();
        let result = swap_out_adjusted(
            false,
            swap_amount,
            &mut col_reserves,
            &mut new_debt_reserves_empty(),
            decimals,
            decimals,
            &mut limits_wide(),
            price,
            elapsed_since(sync_time),
        );
        assert!(result.is_err(), "FAIL: reserves ratio verification revert NOT hit for col reserves when swap amount 14_766");

        let price = get_approx_center_price_out(
            swap_amount,
            false,
            &new_col_reserves_empty(),
            &debt_reserves,
        )
        .unwrap();
        let result = swap_out_adjusted(
            false,
            swap_amount,
            &mut new_col_reserves_empty(),
            &mut debt_reserves,
            decimals,
            decimals,
            &mut limits_wide(),
            price,
            elapsed_since(sync_time),
        );
        assert!(result.is_err(), "FAIL: reserves ratio verification revert NOT hit for debt reserves when swap amount 14_766");

        // Refresh reserves
        col_reserves = new_verify_ratio_col_reserves_swap_out();
        debt_reserves = new_verify_ratio_debt_reserves_swap_out();

        let (reserve_x_outside, reserve_y_outside) = calculate_reserves_outside_range(
            constant::B_I1E27,
            price,
            col_reserves.token0_real_reserves,
            col_reserves.token1_real_reserves,
        );
        col_reserves.token0_imaginary_reserves =
            U256::from(reserve_x_outside + I256::from(col_reserves.token0_real_reserves));
        col_reserves.token1_imaginary_reserves =
            U256::from(reserve_y_outside + I256::from(col_reserves.token1_real_reserves));

        let (reserve_x_outside, reserve_y_outside) = calculate_reserves_outside_range(
            constant::B_I1E27,
            price,
            debt_reserves.token0_real_reserves,
            debt_reserves.token1_real_reserves,
        );
        debt_reserves.token0_imaginary_reserves =
            U256::from(reserve_x_outside + I256::from(debt_reserves.token0_real_reserves));
        debt_reserves.token1_imaginary_reserves =
            U256::from(reserve_y_outside + I256::from(debt_reserves.token1_real_reserves));

        // Swap amount where revert should NOT hit
        let swap_amount = U256::from(14_762u64) * U256::from(10u64).pow(U256::from(12));

        let price = get_approx_center_price_out(
            swap_amount,
            false,
            &col_reserves,
            &new_debt_reserves_empty(),
        )
        .unwrap();
        let result = swap_out_adjusted(
            false,
            swap_amount,
            &mut col_reserves,
            &mut new_debt_reserves_empty(),
            decimals,
            decimals,
            &mut limits_wide(),
            price,
            elapsed_since(sync_time),
        );
        assert!(
            result.is_ok(),
            "FAIL: reserves ratio verification revert hit for col reserves when swap amount 14_762"
        );

        let price = get_approx_center_price_out(
            swap_amount,
            false,
            &new_col_reserves_empty(),
            &debt_reserves,
        )
        .unwrap();
        let result = swap_out_adjusted(
            false,
            swap_amount,
            &mut new_col_reserves_empty(),
            &mut debt_reserves,
            decimals,
            decimals,
            &mut limits_wide(),
            price,
            elapsed_since(sync_time),
        );
        assert!(result.is_ok(), "FAIL: reserves ratio verification revert hit for debt reserves when swap amount 14_762");
    }

    // Use this command to retrieve state for fluid pools:
    // ```bash
    // cast call 0xC93876C0EEd99645DD53937b25433e311881A27C \
    //  'getPoolReservesAdjusted(address)(address,address,address,uint256,uint256,(uint256,uint256,uint256),(uint256,uint256,uint256,uint256,uint256,uint256),((uint256,uint256,uint256),(uint256,uint256,uint256),(uint256,uint256,uint256),(uint256,uint256,uint256)))' \
    //  '0x0B1a513ee24972DAEf112bC777a5610d4325C9e7'
    // ```
    //
    // Use this command to get onchain estimates:
    //
    // ```bash
    // cast call -b 23526115 \
    //  0xC93876C0EEd99645DD53937b25433e311881A27C \
    //  'estimateSwapIn(address,bool,uint,uint)(uint)' \
    //  0x0B1a513ee24972DAEf112bC777a5610d4325C9e7 true 100000000000000 0
    // ```

    fn hard_limit(l: u128) -> TokenLimit {
        TokenLimit {
            available: U256::from(l),
            expands_to: U256::from(l),
            expand_duration: U256::ZERO,
        }
    }

    fn wsteth_eth_pool_23526115() -> (Token, Token, FluidV1) {
        let wsteth = Token::new(
            &Bytes::from_str("0x7f39C581F595B53c5cb19bD0b3f8dA6c935E2Ca0").unwrap(),
            "wsteth",
            18,
            0,
            &[Some(20000)],
            Chain::Ethereum,
            100,
        );
        let eth = Token::new(
            &Bytes::from_str("0xEeeeeEeeeEeEeeEeEeEeeEEEeeeeEeeeeeeeEEeE").unwrap(),
            "ETH",
            18,
            0,
            &[Some(2000)],
            Chain::Ethereum,
            100,
        );
        let pool = FluidV1::new(
            &Bytes::from_str("0x0B1a513ee24972DAEf112bC777a5610d4325C9e7").unwrap(),
            &wsteth,
            &eth,
            CollateralReserves {
                token0_real_reserves: U256::from(4431191840536456u128),
                token1_real_reserves: U256::from(13105569017021951u128),
                token0_imaginary_reserves: U256::from(20263646714209556492u128),
                token1_imaginary_reserves: U256::from(24624319733997222300u128),
            },
            DebtReserves {
                token0_real_reserves: U256::from(3958052320699256u128),
                token1_real_reserves: U256::from(11706224851989005u128),
                token0_imaginary_reserves: U256::from(18100000404581051720u128),
                token1_imaginary_reserves: U256::from(21995063545785045888u128),
                token0_debt: U256::from(3958052320699256u128),
                token1_debt: U256::from(11706224851989005u128),
            },
            DexLimits {
                borrowable_token0: hard_limit(4431191840536456767040),
                borrowable_token1: hard_limit(6552784508510975527319),
                withdrawable_token0: hard_limit(4819160955805377144139),
                withdrawable_token1: hard_limit(6126272539623278413525),
            },
            U256::from_str("1215727283480584508000000000").unwrap(),
            U256::from(68),
            1759795200,
            unbounded_liquidity(U256::from_str("1215727283480584508000000000").unwrap(), [18, 18]),
        );
        (wsteth, eth, pool)
    }

    #[test]
    fn test_spot_price() {
        let (wsteth, eth, pool) = wsteth_eth_pool_23526115();
        // derived via numerical estimates from onchain quotes
        let exp_spot0 = 1.21519682; // 1.21511419 adjusted by 0.0068% fee
        let exp_spot1 = 0.82291191; // 0.82228559 adjusted by 0.0068% fee

        let spot0 = pool.spot_price(&wsteth, &eth).unwrap();
        let spot1 = pool.spot_price(&eth, &wsteth).unwrap();

        let rel_err0 = (spot0 - exp_spot0).abs() / exp_spot0;
        let rel_err1 = (spot1 - exp_spot1).abs() / exp_spot1;

        assert!(
            rel_err0 < 1e-4,
            "spot0 mismatch: got {spot0}, expected {exp_spot0}, relative error: {rel_err0}"
        );
        assert!(
            rel_err1 < 1e-4,
            "spot1 mismatch: got {spot1}, expected {exp_spot1}, relative error: {rel_err1}"
        );
    }

    #[test]
    fn test_get_amount_out_zero2one() {
        let (wsteth, eth, pool) = wsteth_eth_pool_23526115();
        let amount_in = BigUint::from_str_radix("100000000000000", 10).unwrap();
        // onchain we get 121511419000000
        let exp_amount_out = BigUint::from_str_radix("121511421000000", 10).unwrap();

        let res = pool
            .get_amount_out(amount_in, &wsteth, &eth)
            .unwrap();

        assert_eq!(res.amount, exp_amount_out);
    }

    #[test]
    fn test_get_amount_out_one2zero() {
        let (wsteth, eth, pool) = wsteth_eth_pool_23526115();
        let amount_in = BigUint::from_str_radix("100000000000000", 10).unwrap();
        // onchain we get 82285596000000
        let exp_amount_out = BigUint::from_str_radix("82285598000000", 10).unwrap();

        let res = pool
            .get_amount_out(amount_in, &eth, &wsteth)
            .unwrap();
        assert_eq!(res.amount, exp_amount_out);
    }

    #[test]
    fn get_limits_zero2one() {
        let (wsteth, eth, pool) = wsteth_eth_pool_23526115();

        let (max_amount_in, _) = pool
            .get_limits(wsteth.address.clone(), eth.address.clone())
            .unwrap();
        let max_amount_onchain_test =
            // 10.2k wsteth
            BigUint::from_str_radix("10200000000000000000000", 10).unwrap();

        let _ = pool
            .get_amount_out(max_amount_in.clone(), &wsteth, &eth)
            .unwrap();
        assert!(max_amount_in < max_amount_onchain_test);
    }

    #[test]
    fn get_limits_one2zero() {
        let (wsteth, eth, pool) = wsteth_eth_pool_23526115();

        let (max_amount_in, _) = pool
            .get_limits(eth.address.clone(), wsteth.address.clone())
            .unwrap();
        let max_amount_onchain_test =
            // 10.2k wsteth
            BigUint::from_str_radix("10192694739404003000000", 10).unwrap();

        let _ = pool
            .get_amount_out(max_amount_in.clone(), &eth, &wsteth)
            .unwrap();

        assert!(max_amount_in < max_amount_onchain_test);
    }

    mod indexed_state {
        use super::*;

        const SYNC_TIME: u64 = 1_766_000_000;

        /// The attributes the indexer emits for `template`'s pool, its storage words set by
        /// `value`.
        fn indexed_attributes(
            template: &FluidV1,
            sync_time: u64,
            value: impl Fn(alloy::primitives::Address, U256) -> U256,
        ) -> HashMap<String, Bytes> {
            let mut attributes = HashMap::from(vm::pending_state_attributes(
                alloy::sol_types::SolValue::abi_encode(&vm::sample_pool_with_reserves()),
                sync_time,
            ));
            attributes.insert(
                vm::LIQUIDITY_STORAGE_ATTRIBUTE.to_string(),
                vm::sample_liquidity_storage(
                    &template.pool_address,
                    template.liquidity_token_keys(),
                    value,
                ),
            );
            attributes
        }

        fn low_bits(_: alloy::primitives::Address, slot: U256) -> U256 {
            U256::from(slot.as_limbs()[0])
        }

        fn indexed_pool() -> FluidV1 {
            let (wsteth, eth, template) = setup_fluid_pool(U256::ONE);
            FluidV1::from_indexed_state(
                &template.pool_address,
                &wsteth,
                &eth,
                &indexed_attributes(&template, SYNC_TIME, low_bits),
            )
            .expect("attributes decode")
            .expect("attributes carry reserves")
        }

        #[test]
        fn from_indexed_state_takes_the_emitted_state() {
            let (_, _, template) = setup_fluid_pool(U256::ONE);
            let attributes = indexed_attributes(&template, SYNC_TIME, low_bits);

            let pool = indexed_pool();

            assert_eq!(pool.state_source, StateSource::Indexer);
            assert_eq!(pool.sync_time, SYNC_TIME);
            assert_eq!(pool.center_price, U256::from(42u64));
            assert_eq!(pool.fee, U256::from(41u64));
            let liquidity = vm::decode_liquidity_storage(
                &template.pool_address,
                template.liquidity_token_keys(),
                &attributes[vm::LIQUIDITY_STORAGE_ATTRIBUTE],
            )
            .expect("decodes");
            assert_eq!(pool.liquidity, liquidity);
        }

        #[test]
        fn from_indexed_state_without_reserves_is_none() {
            let (wsteth, eth, template) = setup_fluid_pool(U256::ONE);

            let pool =
                FluidV1::from_indexed_state(&template.pool_address, &wsteth, &eth, &HashMap::new())
                    .expect("nothing to decode");

            assert!(pool.is_none());
        }

        #[test]
        fn from_indexed_state_needs_the_timestamp_and_the_storage() {
            let (wsteth, eth, template) = setup_fluid_pool(U256::ONE);
            for missing in [vm::BLOCK_TIMESTAMP_ATTRIBUTE, vm::LIQUIDITY_STORAGE_ATTRIBUTE] {
                let mut attributes = indexed_attributes(&template, SYNC_TIME, low_bits);
                attributes.remove(missing);

                let error =
                    FluidV1::from_indexed_state(&template.pool_address, &wsteth, &eth, &attributes)
                        .expect_err("an attribute is missing");

                assert!(
                    matches!(&error, TransitionError::MissingAttribute(name) if name == missing),
                    "{missing}: {error:?}"
                );
            }
        }

        #[test]
        fn delta_without_state_keeps_the_indexed_state() {
            let mut pool = indexed_pool();
            let before = pool.clone();
            let delta = ProtocolStateDelta {
                updated_attributes: HashMap::from([(
                    PAUSED_ATTRIBUTE.to_string(),
                    Bytes::from(vec![1u8]),
                )]),
                ..Default::default()
            };

            // A VM read would fail here: the shared engine holds no Fluid storage.
            pool.delta_transition(delta, &HashMap::new(), &Balances::default())
                .expect("a pause-only delta needs no state");

            assert!(pool.paused);
            assert_eq!(pool.collateral_reserves, before.collateral_reserves);
            assert_eq!(pool.liquidity, before.liquidity);
            assert_eq!(pool.sync_time, SYNC_TIME);
        }

        #[test]
        fn delta_with_state_updates_reserves_and_liquidity() {
            let mut pool = indexed_pool();
            let (_, _, template) = setup_fluid_pool(U256::ONE);
            let one_more = |account, slot| low_bits(account, slot) + U256::ONE;
            let mut attributes = indexed_attributes(&template, SYNC_TIME + 12, one_more);
            let mut reserves = vm::sample_pool_with_reserves();
            reserves.fee = U256::from(99u64);
            reserves.centerPrice = U256::from(98u64);
            reserves
                .collateralReserves
                .token0RealReserves = U256::from(101u64);
            reserves.debtReserves.token1Debt = U256::from(112u64);
            reserves
                .limits
                .withdrawableToken0
                .available = U256::from(121u64);
            attributes.extend(vm::pending_state_attributes(
                alloy::sol_types::SolValue::abi_encode(&reserves),
                SYNC_TIME + 12,
            ));
            let liquidity = vm::decode_liquidity_storage(
                &template.pool_address,
                template.liquidity_token_keys(),
                &attributes[vm::LIQUIDITY_STORAGE_ATTRIBUTE],
            )
            .expect("decodes");
            let delta = ProtocolStateDelta { updated_attributes: attributes, ..Default::default() };

            pool.delta_transition(delta, &HashMap::new(), &Balances::default())
                .expect("state decodes");

            assert_eq!(pool.sync_time, SYNC_TIME + 12);
            assert_eq!(pool.fee, U256::from(99u64));
            assert_eq!(pool.center_price, U256::from(98u64));
            assert_eq!(
                pool.collateral_reserves
                    .token0_real_reserves,
                U256::from(101u64)
            );
            assert_eq!(pool.debt_reserves.token1_debt, U256::from(112u64));
            assert_eq!(
                pool.dex_limits
                    .withdrawable_token0
                    .available,
                U256::from(121u64)
            );
            assert_eq!(pool.liquidity, liquidity);
            assert_eq!(pool.state_source, StateSource::Indexer);
        }

        /// What the indexer emitted for the USDC/USDT dex
        /// 0x3c0441b42195f4ad6aa9a0978e06096ea616cda7 on Arbitrum at block 535600706.
        const ARB_USDC_USDT_RESERVES: &str =
            include_str!("testdata/arbitrum_usdc_usdt_reserves_535600706.hex");
        const ARB_USDC_USDT_LIQUIDITY_STORAGE: &str =
            include_str!("testdata/arbitrum_usdc_usdt_liquidity_storage_535600706.hex");
        const TIMESTAMP_535600706: u64 = 1_797_924_351;

        #[test]
        fn indexed_state_quotes_as_the_chain() {
            let token = |address: &str, symbol: &str| {
                Token::new(
                    &Bytes::from_str(address).unwrap(),
                    symbol,
                    6,
                    0,
                    &[Some(0)],
                    Chain::Arbitrum,
                    100,
                )
            };
            let usdc = token("0xaf88d065e77c8cc2239327c5edb3a432268e5831", "USDC");
            let usdt = token("0xfd086bc7cd5c481dcc9c85ebe478a1c0b69fcbb9", "USDT");
            let mut attributes = HashMap::from(vm::pending_state_attributes(
                Bytes::from_str(ARB_USDC_USDT_RESERVES)
                    .unwrap()
                    .to_vec(),
                TIMESTAMP_535600706,
            ));
            attributes.insert(
                vm::LIQUIDITY_STORAGE_ATTRIBUTE.to_string(),
                Bytes::from_str(ARB_USDC_USDT_LIQUIDITY_STORAGE).unwrap(),
            );
            let mut pool = FluidV1::from_indexed_state(
                &Bytes::from_str("0x3c0441b42195f4ad6aa9a0978e06096ea616cda7").unwrap(),
                &usdc,
                &usdt,
                &attributes,
            )
            .unwrap()
            .unwrap();
            pool.apply_block(&BlockContext::new(535_600_706, TIMESTAMP_535600706));
            let amount_in = BigUint::from(100_000_000_000u64);

            let usdc_to_usdt = pool
                .get_amount_out(amount_in.clone(), &usdc, &usdt)
                .unwrap()
                .amount;
            let usdt_to_usdc = pool
                .get_amount_out(amount_in, &usdt, &usdc)
                .unwrap()
                .amount;

            // On chain at that block, the dex's `swapIn(.., to = 0xdEaD)` reverts with
            // FluidDexSwapResult of these amounts.
            assert_eq!(usdc_to_usdt, BigUint::from(100_094_704_816u64));
            assert_eq!(usdt_to_usdc, BigUint::from(99_898_724_933u64));
        }
    }
}

#[cfg(test)]
mod debt_guard_test {
    use std::str::FromStr;

    use rstest::rstest;
    use tycho_common::models::Chain;

    use super::*;

    /// The Ethereum WBTC/cbBTC dex 0x3c0441b42195f4ad6aa9a0978e06096ea616cda7 at one block: its
    /// `getPoolReservesAdjusted` output, its `dexVariables`, and WBTC's and cbBTC's Liquidity
    /// `_exchangePricesAndConfig` and `_totalAmounts` (`cast storage`; `_configs2` is unset).
    struct Block {
        resolver: &'static str,
        timestamp: u64,
        dex_variables: &'static str,
        wbtc: [&'static str; 2],
        cbbtc: [&'static str; 2],
    }

    /// When the dex's cbBTC debt sat at 1/1000 of its WBTC debt.
    const AT_26598588: Block = Block {
        resolver: include_str!("testdata/wbtc_cbbtc_resolver_26598588.hex"),
        timestamp: 1_796_891_147,
        dex_variables: "0x000000000000000000070000f0d634c2c79cf84cba759dcbbd7c759dcbbd6474",
        wbtc: [
            "0x00000000000000077bf3ccd9d80000075ba54a3461ac69858c0086aac3e8006e",
            "0x0000000000000000000005818d56e600000000000000000000000833faf18000",
        ],
        cbbtc: [
            "0x000000000000000773cecc92b00000075a87e9d7f9ac68cafc00806283e80006",
            "0x00000000000000000000003a2794ac0000000000000000000000062049fdab00",
        ],
    };
    /// After WBTC flowed back in.
    const AT_26599787: Block = Block {
        resolver: include_str!("testdata/wbtc_cbbtc_resolver_26599787.hex"),
        timestamp: 1_796_905_583,
        dex_variables: "0x000000000000000000070000f0d63533179cf84cba759dc5f89e759dc5e8d474",
        wbtc: [
            "0x00000000000000077bf60fe5000000075ba6a69419ac6a542c00868f83e8006d",
            "0x000000000000000000000577783a3800000000000000000000000845770c0b00",
        ],
        cbbtc: [
            "0x000000000000000773cf0876600000075a87ebebb9ac6a542c00806ec3e80007",
            "0x000000000000000000000044840bce0000000000000000000000060c9d023c00",
        ],
    };

    fn token(address: &str, symbol: &str, chain: Chain) -> Token {
        Token::new(&Bytes::from_str(address).unwrap(), symbol, 8, 0, &[Some(0)], chain, 100)
    }

    fn liquidity_token([prices, totals]: [&str; 2]) -> LiquidityTokenData {
        LiquidityTokenData {
            exchange_prices_and_config: U256::from_str(prices).unwrap(),
            total_amounts: U256::from_str(totals).unwrap(),
            configs2: U256::ZERO,
            swap_borrowed: U256::ZERO,
            swap_withdrawn: U256::ZERO,
            dex_supply_mode: PositionMode::WithInterest,
            dex_borrow_mode: PositionMode::WithInterest,
            swap_mode_totals: None,
        }
    }

    fn wbtc_cbbtc(block: &Block, chain: Chain) -> (FluidV1, Token, Token) {
        let bytes = alloy::hex::decode(block.resolver.trim()).unwrap();
        let state = vm::decode_reserves(&bytes, block.timestamp).unwrap();
        let wbtc = token("0x2260FAC5E5542a773Aa44fBCfeDf7C193bc2C599", "WBTC", chain);
        let cbbtc = token("0xcbB7C0000aB88B473b1f5aFd9ef808440eed33Bf", "cbBTC", chain);
        let pool = FluidV1::new(
            &Bytes::from_str("0x3c0441b42195f4ad6aa9a0978e06096ea616cda7").unwrap(),
            &wbtc,
            &cbbtc,
            state.collateral_reserves,
            state.debt_reserves,
            state.dex_limits,
            state.center_price,
            state.fee,
            state.sync_time,
            LiquidityState::new(
                // dexVariables2 at both blocks holds a 25% revenue cut of the 0.005% fee.
                U256::from(25u8),
                U256::from_str(block.dex_variables).unwrap(),
                [liquidity_token(block.wbtc), liquidity_token(block.cbbtc)],
            ),
        );
        (pool, wbtc, cbbtc)
    }

    fn quote(pool: &FluidV1, amount: u64, sell: &Token, buy: &Token) -> Result<u64, String> {
        pool.get_amount_out(BigUint::from(amount), sell, buy)
            .map(|result| u64::try_from(result.amount).unwrap())
            .map_err(|err| err.to_string())
    }

    fn assert_debt_guard_rejects(result: Result<u64, String>) {
        let err = result.unwrap_err();
        assert!(err.contains("Liquidity protocol checks reject"), "{err}");
    }

    // On chain at 26598588, `swapIn(false, 35_756, ...)` succeeds and 35_757 reverts with
    // FluidLiquidityError(13001).
    #[test]
    fn test_guard_matches_chain_boundary_at_26598588() {
        let (pool, wbtc, cbbtc) = wbtc_cbbtc(&AT_26598588, Chain::Ethereum);

        assert!(quote(&pool, 35_756, &cbbtc, &wbtc).is_ok());
        let rejected = pool
            .get_amount_out(BigUint::from(35_757u64), &cbbtc, &wbtc)
            .unwrap_err();
        assert!(
            matches!(&rejected, SimulationError::InvalidInput(msg, _) if msg.contains("1/1000")),
            "{rejected:?}"
        );
    }

    // The largest cbBTC -> WBTC input on chain is 35_756 at 26598588 and 382_178_968 at 26599787.
    // At 26599787 the limit falls two sats short: the guard takes Liquidity's rounding at its
    // worst.
    #[rstest]
    #[case::at_26598588(&AT_26598588, 35_756, 35_757)]
    #[case::at_26599787(&AT_26599787, 382_178_966, 382_178_969)]
    fn test_limits_stop_at_chain_boundary(
        #[case] block: &Block,
        #[case] expected_limit: u64,
        #[case] chain_rejects: u64,
    ) {
        let (pool, wbtc, cbbtc) = wbtc_cbbtc(block, Chain::Ethereum);

        let (limit_in, _) = pool
            .get_limits(cbbtc.address.clone(), wbtc.address.clone())
            .unwrap();

        assert_eq!(limit_in, BigUint::from(expected_limit));
        assert!(quote(&pool, expected_limit, &cbbtc, &wbtc).is_ok());
        assert_debt_guard_rejects(quote(&pool, chain_rejects, &cbbtc, &wbtc));
    }

    // Selling WBTC pays back the majority debt, so the guard never binds; on chain
    // `swapIn(true, 1e9, ...)` returns 1_000_375_657 at 26598588.
    #[test]
    fn test_wbtc_sell_matches_chain_at_26598588() {
        let (pool, wbtc, cbbtc) = wbtc_cbbtc(&AT_26598588, Chain::Ethereum);

        assert_eq!(quote(&pool, 1_000_000_000, &wbtc, &cbbtc), Ok(1_000_375_657));
    }

    #[rstest]
    #[case::sell_cbbtc(true)]
    #[case::sell_wbtc(false)]
    fn test_guard_leaves_unbound_quotes_unchanged(#[case] sell_cbbtc: bool) {
        let (guarded, wbtc, cbbtc) = wbtc_cbbtc(&AT_26599787, Chain::Ethereum);
        // BSC's Liquidity runs no protocol checks, so the same state quotes without the guard.
        let (unguarded, wbtc_bsc, cbbtc_bsc) = wbtc_cbbtc(&AT_26599787, Chain::Bsc);
        let ((sell, buy), (sell_bsc, buy_bsc)) = if sell_cbbtc {
            ((&cbbtc, &wbtc), (&cbbtc_bsc, &wbtc_bsc))
        } else {
            ((&wbtc, &cbbtc), (&wbtc_bsc, &cbbtc_bsc))
        };

        for amount in [10_000u64, 1_000_000, 100_000_000, 300_000_000] {
            assert_eq!(
                quote(&guarded, amount, sell, buy),
                quote(&unguarded, amount, sell_bsc, buy_bsc),
                "amount {amount}"
            );
        }
    }

    // On chain at 26599787, `swapIn(true, 2_042, ...)` and `swapIn(false, 2_252, ...)` succeed and
    // one sat less reverts with FluidLiquidityError(11024): the input splits across both
    // sub-pools, and one leg falls below the 1_000-sat minimum.
    #[rstest]
    #[case::sell_wbtc(false, 2_042)]
    #[case::sell_cbbtc(true, 2_252)]
    fn test_operate_minimum_matches_chain_at_26599787(
        #[case] sell_cbbtc: bool,
        #[case] chain_min: u64,
    ) {
        let (pool, wbtc, cbbtc) = wbtc_cbbtc(&AT_26599787, Chain::Ethereum);
        let (sell, buy) = if sell_cbbtc { (&cbbtc, &wbtc) } else { (&wbtc, &cbbtc) };

        assert!(quote(&pool, chain_min, sell, buy).is_ok());
        let err = quote(&pool, chain_min - 1, sell, buy).unwrap_err();
        assert!(err.contains("operate amount below the token's minimum: 999 < 1000"), "{err}");
    }

    #[test]
    fn test_guard_only_on_chains_running_protocol_checks() {
        let (pool, wbtc, cbbtc) = wbtc_cbbtc(&AT_26598588, Chain::Bsc);

        assert!(quote(&pool, 1_000_000, &cbbtc, &wbtc).is_ok());
    }

    #[test]
    fn test_new_state_carries_debt_totals() {
        let (pool, wbtc, cbbtc) = wbtc_cbbtc(&AT_26598588, Chain::Ethereum);

        // Two hops of 20_000 pass alone but together cross the 35_756 boundary.
        let first = pool
            .get_amount_out(BigUint::from(20_000u64), &cbbtc, &wbtc)
            .unwrap();
        let second = first
            .new_state
            .get_amount_out(BigUint::from(20_000u64), &cbbtc, &wbtc)
            .map(|result| u64::try_from(result.amount).unwrap())
            .map_err(|err| err.to_string());

        assert_debt_guard_rejects(second);
    }

    /// The guard's input for 8-decimal tokens at a center price of 1, where only the debts and
    /// the operate amounts matter.
    fn guard_checks() -> LiquidityChecks {
        let token = LiquidityTokenData {
            exchange_prices_and_config: U256::ZERO,
            total_amounts: U256::ZERO,
            configs2: U256::ZERO,
            swap_borrowed: U256::ZERO,
            swap_withdrawn: U256::ZERO,
            dex_supply_mode: PositionMode::WithInterest,
            dex_borrow_mode: PositionMode::WithInterest,
            swap_mode_totals: None,
        };
        LiquidityChecks {
            gross_amount_in: U256::ZERO,
            fee: U256::ZERO,
            in_decimals: 8,
            protocol_checks: true,
            revenue_cut_percent: U256::ZERO,
            stored_center_price: constant::B_I1E27,
            debts_cleared: false,
            oracle_reference_price: constant::B_I1E27,
            swap_price: None,
            in_token: token.clone(),
            out_token: token,
            timestamp: 0,
        }
    }

    fn debts(token0_debt: u128, token1_debt: u128) -> DebtReserves {
        DebtReserves {
            token0_real_reserves: U256::ZERO,
            token1_real_reserves: U256::ZERO,
            token0_imaginary_reserves: U256::ZERO,
            token1_imaginary_reserves: U256::ZERO,
            token0_debt: U256::from(token0_debt),
            token1_debt: U256::from(token1_debt),
        }
    }

    fn operates(payback: u64, borrow: u64) -> OperateAmounts {
        OperateAmounts {
            deposit: U256::ZERO,
            payback: U256::from(payback),
            withdraw: U256::ZERO,
            borrow: U256::from(borrow),
        }
    }

    // Liquidity moves a debt by one raw unit more than a borrow and one less than a payback. On a
    // fork of 26599787, a 1 cbBTC sell on WBTC/cbBTC borrows 46_568_943 sats of WBTC and pays back
    // 46_591_630 sats of cbBTC, while the resolver's WBTC debt rises by 46_568_944 sats and its
    // cbBTC debt falls by 46_591_629. With 1 token of debt in the input token, the output token's
    // debt may reach 1_000 tokens (1e15 at 12 decimals); each case sits one raw unit (1e4) from
    // that boundary. A borrow is taken two raw units up, a payback in full.
    #[rstest]
    // Selling token1 borrows 1 sat of token0 onto a debt of 1e15 - 1e4: exactly 1e15, but
    // 1e15 + 1e4 on chain.
    #[case::sell_token1_borrow_rounds_up(
        false,
        999_999_999_990_000,
        1_000_000_000_000,
        0,
        1,
        false
    )]
    #[case::sell_token1_borrow_with_room(false, 999_999_999_970_000, 1_000_000_000_000, 0, 1, true)]
    // Selling token1 pays back 1 sat of a token1 debt of 1e12 + 1e4: exactly 1e12 left, and at
    // least that on chain.
    #[case::sell_token1_payback_at_boundary(
        false,
        1_000_000_000_000_000,
        1_000_000_010_000,
        1,
        0,
        true
    )]
    #[case::sell_token1_payback_past_boundary(
        false,
        1_000_000_000_000_000,
        1_000_000_009_999,
        1,
        0,
        false
    )]
    // The same two boundaries with the roles swapped: selling token0 borrows token1 and pays
    // back token0.
    #[case::sell_token0_borrow_rounds_up(true, 1_000_000_000_000, 999_999_999_990_000, 0, 1, false)]
    #[case::sell_token0_borrow_with_room(true, 1_000_000_000_000, 999_999_999_970_000, 0, 1, true)]
    #[case::sell_token0_payback_at_boundary(
        true,
        1_000_000_010_000,
        1_000_000_000_000_000,
        1,
        0,
        true
    )]
    #[case::sell_token0_payback_past_boundary(
        true,
        1_000_000_009_999,
        1_000_000_000_000_000,
        1,
        0,
        false
    )]
    fn test_debt_guard_takes_liquidity_rounding(
        #[case] swap0_to_1: bool,
        #[case] token0_debt: u128,
        #[case] token1_debt: u128,
        #[case] payback: u64,
        #[case] borrow: u64,
        #[case] accepted: bool,
    ) {
        let result = verify_debt_guard(
            swap0_to_1,
            &mut guard_checks(),
            &operates(payback, borrow),
            8,
            &debts(token0_debt, token1_debt),
        );

        assert_eq!(result.is_ok(), accepted, "{result:?}");
    }

    // WBTC/cbBTC at 26641600 with its cbBTC raw borrow lowered from 7_076_931 to 7_055_700, which
    // puts the dex below the token1 -> token0 ratio (1000 * cbBTC debt < valued WBTC debt). On that
    // fork, `swapIn(true, 1_000_000, ...)` still succeeds (output 1_000_446): its operates pay back
    // 470_776 sats of WBTC and borrow 470_992 sats of cbBTC, and the checks hold WBTC debt up
    // against cbBTC debt, not the other way round.
    #[test]
    fn test_sell_token0_checks_token0_debt() {
        let debts = debts(72_427_854_450_000, 72_269_490_000);
        let stored_center_price = U256::from_str("998499999848481969944920064").unwrap();
        let mut checks = LiquidityChecks { stored_center_price, ..guard_checks() };

        let result = verify_debt_guard(true, &mut checks, &operates(470_776, 470_992), 8, &debts);

        assert!(result.is_ok(), "{result:?}");
        // A cbBTC sell is held to the token1 side, which this state already fails.
        let result = verify_debt_guard(false, &mut checks, &operates(470_992, 470_776), 8, &debts);
        assert!(
            matches!(
                result,
                Err(SwapError::DebtRatioGuard {
                    cause: DebtGuardCause::BelowDebtRatio(FlooredDebt::Token1),
                    ..
                })
            ),
            "{result:?}"
        );
    }

    // The zero-debt branches. Called directly on a fork of 26599895 on WBTC/cbBTC after overriding
    // the dex's raw borrows: no debt in the output token passes, and no debt in the input token
    // reverts with FluidLiquidityError(13001) after a payback but passes a borrow. A trace of one
    // transaction calling the checks twice shows the flagged case: a payback that leaves both
    // debts at zero writes the dex to transient slot 1, and a later borrow then reverts.
    #[rstest]
    #[case::sell_token1_no_token0_debt(false, 0, 1, false, false, None)]
    #[case::sell_token1_payback_clears_token1(false, 1, 0, false, false, Some(FlooredDebt::Token1))]
    #[case::sell_token1_borrow_without_token1(false, 1, 0, true, false, None)]
    #[case::sell_token1_borrow_after_clearing(false, 1, 0, true, true, Some(FlooredDebt::Token1))]
    #[case::sell_token0_no_token1_debt(true, 1, 0, false, false, None)]
    #[case::sell_token0_payback_clears_token0(true, 0, 1, false, false, Some(FlooredDebt::Token0))]
    #[case::sell_token0_borrow_without_token0(true, 0, 1, true, false, None)]
    #[case::sell_token0_borrow_after_clearing(true, 0, 1, true, true, Some(FlooredDebt::Token0))]
    fn test_operate_with_a_zero_debt(
        #[case] swap0_to_1: bool,
        #[case] token0_debt: u64,
        #[case] token1_debt: u64,
        #[case] borrows: bool,
        #[case] debts_cleared: bool,
        #[case] rejected: Option<FlooredDebt>,
    ) {
        let debts = OperateDebts {
            token0_debt: U256::from(token0_debt),
            token1_debt: U256::from(token1_debt),
            borrows,
        };
        let mut cleared = debts_cleared;

        let result = verify_operate_debts(
            FlooredDebt::of_swap(swap0_to_1),
            &debts,
            constant::B_I1E27,
            &mut cleared,
        );

        match (result, rejected) {
            (Ok(()), None) => {}
            (
                Err(SwapError::DebtRatioGuard {
                    cause: DebtGuardCause::NoFlooredDebt(side), ..
                }),
                Some(expected),
            ) => {
                assert_eq!(side, expected);
            }
            (result, expected) => panic!("got {result:?}, expected a rejection of {expected:?}"),
        }
        assert_eq!(cleared, debts_cleared, "only a payback that clears both debts flags the dex");
    }

    // A payback that leaves no debt in either token flags the dex, so the swap's own borrow then
    // fails, as does a later hop that borrows on the returned state.
    #[rstest]
    #[case::sell_token1(false)]
    #[case::sell_token0(true)]
    fn test_payback_clearing_both_debts_flags_the_dex(#[case] swap0_to_1: bool) {
        let mut checks = guard_checks();
        // A debt of 1 (12 decimals) in the input token, which one raw unit (1e4) pays back.
        let input_debt_only = if swap0_to_1 { debts(1, 0) } else { debts(0, 1) };

        let paid_back =
            verify_debt_guard(swap0_to_1, &mut checks, &operates(1, 0), 8, &input_debt_only);
        assert!(paid_back.is_ok(), "{paid_back:?}");
        assert!(checks.debts_cleared);

        let borrowed = verify_debt_guard(swap0_to_1, &mut checks, &operates(0, 1), 8, &debts(0, 0));
        assert!(
            matches!(
                borrowed,
                Err(SwapError::DebtRatioGuard { cause: DebtGuardCause::NoFlooredDebt(_), .. })
            ),
            "{borrowed:?}"
        );
    }

    // An operate with neither a payback nor a borrow is not checked. On a fork of 26599895, a
    // WBTC/cbBTC dex with WBTC debt and no cbBTC debt passes a cbBTC operate that only deposits,
    // which reverts with FluidLiquidityError(13001) when it also pays back.
    #[test]
    fn test_operates_without_debt_legs_are_not_checked() {
        let result =
            verify_debt_guard(false, &mut guard_checks(), &operates(0, 0), 8, &debts(1, 0));

        assert!(result.is_ok(), "{result:?}");
    }

    #[rstest]
    // Values from the trace of the 40_000 cbBTC sell that reverted at 26598588.
    #[case::wbtc_cbbtc_rejected(
        FlooredDebt::Token1,
        130_837_282_450_000,
        130_621_430_000,
        "998499999848481969944920064",
        Some(DebtGuardCause::BelowDebtRatio(FlooredDebt::Token1))
    )]
    #[case::wbtc_cbbtc_accepted(
        FlooredDebt::Token1,
        130_837_282_450_000,
        130_668_020_000,
        "998499999848481969944920064",
        None
    )]
    // One token of token0 debt: the ratio wants 1e9 of token1 debt, the floor sqrt(3e18).
    #[case::below_floor(
        FlooredDebt::Token1,
        1_000_000_000_000,
        1_500_000_000,
        "1000000000000000000000000000",
        Some(DebtGuardCause::BelowMinimumDebt(FlooredDebt::Token1))
    )]
    #[case::above_floor(
        FlooredDebt::Token1,
        1_000_000_000_000,
        1_800_000_000,
        "1000000000000000000000000000",
        None
    )]
    // A center price of 2 doubles the token0 debt in token1 and the floor factor.
    #[case::scaled_below_floor(
        FlooredDebt::Token1,
        1_000_000_000_000,
        3_400_000_000,
        "2000000000000000000000000000",
        Some(DebtGuardCause::BelowMinimumDebt(FlooredDebt::Token1))
    )]
    #[case::scaled_above_floor(
        FlooredDebt::Token1,
        1_000_000_000_000,
        3_500_000_000,
        "2000000000000000000000000000",
        None
    )]
    // The floor on chain, with the checks contract called directly on a fork of 26599895 after
    // overriding the dex's raw borrows in Liquidity: 1 BTC (1e8 raw) of WBTC debt on WBTC/cbBTC
    // needs 171_380 raw of cbBTC debt, and 1 USDC (1e6 raw) on USDC/USDT
    // 0x667701e51B4D1Ca244F17C78F7aB8744B4C99F9B needs 1_572 raw of USDT; one raw unit less
    // reverts with FluidLiquidityError(13001). Both bind on the floor, in 12-decimal units, well
    // above the 1/1000 ratio. Debts are raw borrows times the borrow exchange price, floored.
    #[case::floor_8_decimals_passes(
        FlooredDebt::Token1,
        1_028_624_510_000,
        1_755_350_000,
        "998499999848481969944920064",
        None
    )]
    #[case::floor_8_decimals_rejects(
        FlooredDebt::Token1,
        1_028_624_510_000,
        1_755_340_000,
        "998499999848481969944920064",
        Some(DebtGuardCause::BelowMinimumDebt(FlooredDebt::Token1))
    )]
    #[case::floor_6_decimals_passes(
        FlooredDebt::Token1,
        1_246_358_000_000,
        1_934_000_000,
        "999999999725139423651692544",
        None
    )]
    #[case::floor_6_decimals_rejects(
        FlooredDebt::Token1,
        1_246_358_000_000,
        1_933_000_000,
        "999999999725139423651692544",
        Some(DebtGuardCause::BelowMinimumDebt(FlooredDebt::Token1))
    )]
    // The token0 side on chain, with the checks contract called directly on a fork of 26599895
    // after overriding the dex's token0 raw borrow, bisected to the last reverting and first
    // passing value, for a token1 borrow (token1 debt at the exchange price passed in, 1e12;
    // token0 debt at its own) and for a token0 payback (the other way round). WBTC/cbBTC
    // 0x3C0441B42195F4aD6aa9a0978E06096ea616CDa7 (cbBTC raw borrow 91_790_548) reverts at a WBTC
    // raw borrow of 161_568 and passes at 161_569 (borrow), 168_195 and 168_196 (payback); both
    // bind on the floor. wstETH/ETH 0x0B1a513ee24972DAEf112bC777a5610d4325C9e7 (ETH raw borrow
    // 3_889_857_551_695_690_268_672) reverts at a wstETH raw borrow coefficient of
    // 22_148_857_819_316 and passes at 22_148_857_819_317 (borrow), 26_402_807_570_709 and
    // 26_402_807_570_710 (payback), with exponent 17; both bind on the ratio at a center price
    // above 1e27.
    #[case::wbtc_cbbtc_borrow_rejects(
        FlooredDebt::Token0,
        1_661_920_000,
        917_905_480_000,
        "998499999848481969944920064",
        Some(DebtGuardCause::BelowMinimumDebt(FlooredDebt::Token0))
    )]
    #[case::wbtc_cbbtc_borrow_passes(
        FlooredDebt::Token0,
        1_661_930_000,
        917_905_480_000,
        "998499999848481969944920064",
        None
    )]
    #[case::wbtc_cbbtc_payback_rejects(
        FlooredDebt::Token0,
        1_681_950_000,
        940_161_990_000,
        "998499999848481969944920064",
        Some(DebtGuardCause::BelowMinimumDebt(FlooredDebt::Token0))
    )]
    #[case::wbtc_cbbtc_payback_passes(
        FlooredDebt::Token0,
        1_681_960_000,
        940_161_990_000,
        "998499999848481969944920064",
        None
    )]
    #[case::wsteth_eth_borrow_rejects(
        FlooredDebt::Token0,
        3_108_023_253_735,
        3_889_857_551_695_690,
        "1251553554826640948413333504",
        Some(DebtGuardCause::BelowDebtRatio(FlooredDebt::Token0))
    )]
    #[case::wsteth_eth_borrow_passes(
        FlooredDebt::Token0,
        3_108_023_253_736,
        3_889_857_551_695_690,
        "1251553554826640948413333504",
        None
    )]
    #[case::wsteth_eth_payback_rejects(
        FlooredDebt::Token0,
        3_460_668_793_907,
        4_331_212_331_091_865,
        "1251553554826640948413333504",
        Some(DebtGuardCause::BelowDebtRatio(FlooredDebt::Token0))
    )]
    #[case::wsteth_eth_payback_passes(
        FlooredDebt::Token0,
        3_460_668_793_908,
        4_331_212_331_091_865,
        "1251553554826640948413333504",
        None
    )]
    fn test_verify_protocol_checks(
        #[case] floored: FlooredDebt,
        #[case] token0_debt: u128,
        #[case] token1_debt: u128,
        #[case] center_price: &str,
        #[case] expected_cause: Option<DebtGuardCause>,
    ) {
        let result = verify_protocol_checks(
            floored,
            U256::from(token0_debt),
            U256::from(token1_debt),
            U256::from_str(center_price).unwrap(),
        );

        let cause = match result {
            Ok(()) => None,
            Err(SwapError::DebtRatioGuard { cause, .. }) => Some(cause),
            Err(other) => panic!("unexpected error {other:?}"),
        };
        assert_eq!(cause, expected_cause);
    }
}

#[cfg(test)]
mod max_utilization_test {
    use std::str::FromStr;

    use rstest::rstest;
    use tycho_common::models::Chain;

    use super::{test::unbounded_liquidity, *};

    /// `getPoolReservesAdjusted` of the Ethereum GHO/USDC dex
    /// 0xdE632C3a214D5f14C1d8ddF0b92F8BCd188fee45 at block 26599895.
    const GHO_USDC_RESOLVER: &str = include_str!("testdata/gho_usdc_resolver_26599895.hex");
    const TIMESTAMP_26599895: u64 = 1_796_906_879;
    /// Liquidity's `_exchangePricesAndConfig` and `_totalAmounts` of GHO and USDC at 26599895;
    /// neither token sets `_configs2`, so both cap utilization at 100%.
    const GHO_EXCHANGE_PRICES: &str =
        "0x00000000000000087e882041e800000820f2a7c129ac6a6cec21292903e803f4";
    const GHO_TOTAL_AMOUNTS: &str =
        "0x0000000000000000fe248723c20e721c00000000000000008d47e82962037c1d";
    const USDC_EXCHANGE_PRICES: &str =
        "0x00000000000000091185fbf4b800000894c82cef39ac6a7cac08678643e8021f";
    const USDC_TOTAL_AMOUNTS: &str =
        "0x0000000000000000004f51a4993cd7000000000000000000006cbd38b5e39700";
    /// The dex's `dexVariables` at 26599895.
    const GHO_USDC_DEX_VARIABLES: &str =
        "0x000000000000000000070000f0d6353be79d971e4e759d8b56fe759d8ac9b074";
    // On chain at 26599895 the largest USDC -> GHO input is 1_436_574_896_154: it leaves GHO at
    // exactly 100.00% utilization, and one unit more reverts with FluidLiquidityError(11011).
    const CHAIN_MAX_USDC_IN: u64 = 1_436_574_896_154;

    fn liquidity_token(exchange_prices: &str, total_amounts: &str) -> LiquidityTokenData {
        LiquidityTokenData {
            exchange_prices_and_config: U256::from_str(exchange_prices).unwrap(),
            total_amounts: U256::from_str(total_amounts).unwrap(),
            configs2: U256::ZERO,
            swap_borrowed: U256::ZERO,
            swap_withdrawn: U256::ZERO,
            dex_supply_mode: PositionMode::WithInterest,
            dex_borrow_mode: PositionMode::WithInterest,
            swap_mode_totals: None,
        }
    }

    fn gho_usdc() -> (FluidV1, Token, Token) {
        let bytes = alloy::hex::decode(GHO_USDC_RESOLVER.trim()).unwrap();
        let state = vm::decode_reserves(&bytes, TIMESTAMP_26599895).unwrap();
        let gho = Token::new(
            &Bytes::from_str("0x40D16FC0246aD3160Ccc09B8D0D3A2cD28aE6C2f").unwrap(),
            "GHO",
            18,
            0,
            &[Some(0)],
            Chain::Ethereum,
            100,
        );
        let usdc = Token::new(
            &Bytes::from_str("0xA0b86991c6218b36c1D19D4a2e9Eb0cE3606eB48").unwrap(),
            "USDC",
            6,
            0,
            &[Some(0)],
            Chain::Ethereum,
            100,
        );
        let pool = FluidV1::new(
            &Bytes::from_str("0xdE632C3a214D5f14C1d8ddF0b92F8BCd188fee45").unwrap(),
            &gho,
            &usdc,
            state.collateral_reserves,
            state.debt_reserves,
            state.dex_limits,
            state.center_price,
            state.fee,
            state.sync_time,
            LiquidityState::new(
                // dexVariables2 at 26599895 holds a 25% revenue cut of the 0.01% fee.
                U256::from(25u8),
                U256::from_str(GHO_USDC_DEX_VARIABLES).unwrap(),
                [
                    liquidity_token(GHO_EXCHANGE_PRICES, GHO_TOTAL_AMOUNTS),
                    liquidity_token(USDC_EXCHANGE_PRICES, USDC_TOTAL_AMOUNTS),
                ],
            ),
        );
        (pool, gho, usdc)
    }

    fn quote(pool: &FluidV1, amount: u64, sell: &Token, buy: &Token) -> Result<BigUint, String> {
        pool.get_amount_out(BigUint::from(amount), sell, buy)
            .map(|result| result.amount)
            .map_err(|err| err.to_string())
    }

    fn assert_max_utilization_rejects(result: Result<BigUint, String>) {
        let err = result.unwrap_err();
        assert!(err.contains("max utilization"), "{err}");
    }

    #[test]
    fn test_utilization_matches_chain_boundary() {
        let (pool, gho, usdc) = gho_usdc();

        assert!(quote(&pool, CHAIN_MAX_USDC_IN, &usdc, &gho).is_ok());
        let rejected = pool
            .get_amount_out(BigUint::from(CHAIN_MAX_USDC_IN + 1), &usdc, &gho)
            .unwrap_err();
        assert!(
            matches!(&rejected, SimulationError::InvalidInput(msg, _) if msg.contains("max utilization")),
            "{rejected:?}"
        );
    }

    #[test]
    fn test_limits_stop_at_chain_boundary() {
        let (pool, gho, usdc) = gho_usdc();

        let (limit_in, _) = pool
            .get_limits(usdc.address, gho.address)
            .unwrap();

        assert_eq!(limit_in, BigUint::from(CHAIN_MAX_USDC_IN));
    }

    // On chain at 26599895 these are the smallest inputs that succeed; one unit less reverts with
    // FluidLiquidityError(11024). Selling USDC, its 0.01 USDC minimum binds on the deposit and
    // payback after the revenue cut; selling GHO, the USDC minimum binds on the output legs.
    #[rstest]
    #[case::sell_usdc(true, 10_001, "9999 < 10000")]
    #[case::sell_gho(false, 10_002_112_790_000_000, "9999 < 10000")]
    fn test_operate_minimum_matches_chain(
        #[case] sell_usdc: bool,
        #[case] chain_min: u64,
        #[case] rejected_leg: &str,
    ) {
        let (pool, gho, usdc) = gho_usdc();
        let (sell, buy) = if sell_usdc { (&usdc, &gho) } else { (&gho, &usdc) };

        assert!(quote(&pool, chain_min, sell, buy).is_ok());
        let err = quote(&pool, chain_min - 1, sell, buy).unwrap_err();
        assert!(err.contains(rejected_leg), "{err}");
    }

    #[test]
    fn test_apply_block_accrues_utilization_to_execution_block() {
        let (mut pool, gho, usdc) = gho_usdc();
        let next = BlockContext::new(26_599_896, TIMESTAMP_26599895 + 12);

        assert!(pool.apply_block(&next));
        assert!(!pool.apply_block(&next), "a repeated block must not re-emit");

        // GHO's borrow rate outpaces its supply rate, so 12 seconds of interest take headroom. On a
        // fork of 26599895 warped 12 seconds ahead, the chain caps the input at 1_436_574_808_353.
        // The 5 units above it come from the dex's own reserves, which also accrue on chain but
        // stay at the state's sync time here; with the resolver output of the warped block, the
        // limit is exactly the chain's.
        let (limit_in, _) = pool
            .get_limits(usdc.address.clone(), gho.address.clone())
            .unwrap();
        assert_eq!(limit_in, BigUint::from(1_436_574_808_358u64));
        assert_max_utilization_rejects(quote(&pool, CHAIN_MAX_USDC_IN, &usdc, &gho));
    }

    // Decimals 10 in a token's config is a storage-update threshold Liquidity never rewrote: every
    // operate on the token reverts with FluidLiquidityError(11026) until an admin rewrites it.
    #[test]
    fn test_token_with_stale_decimals_quotes_nothing() {
        let (mut pool, gho, usdc) = gho_usdc();
        let liquidity = &mut pool.liquidity;
        let decimals_bits = U256::from(0x1fu8) << 44usize;
        let usdc_config = &mut liquidity.tokens[1].exchange_prices_and_config;
        *usdc_config = (*usdc_config & !decimals_bits) | (U256::from(10u8) << 44usize);

        let err = pool
            .get_amount_out(BigUint::from(10u128.pow(18)), &gho, &usdc)
            .unwrap_err();
        assert!(
            matches!(&err, SimulationError::RecoverableError(msg) if msg.contains("stored decimals are 10")),
            "{err:?}"
        );
        assert_eq!(
            pool.get_limits(usdc.address, gho.address)
                .unwrap(),
            (BigUint::ZERO, BigUint::ZERO)
        );
    }

    #[test]
    fn test_hops_share_utilization_headroom() {
        let (pool, gho, usdc) = gho_usdc();
        let half = CHAIN_MAX_USDC_IN / 2 + 1_000_000;

        let first = pool
            .get_amount_out(BigUint::from(half), &usdc, &gho)
            .unwrap();
        let second = first
            .new_state
            .get_amount_out(BigUint::from(half), &usdc, &gho)
            .map(|result| result.amount)
            .map_err(|err| err.to_string());

        assert_max_utilization_rejects(second);
    }

    // Borrowing USDC (77% utilized) or small GHO borrows never reach the cap, so quotes match a
    // state whose Liquidity totals bound nothing.
    #[rstest]
    #[case::sell_gho(false, 1_000_000_000_000_000_000_000)]
    #[case::sell_gho_large(false, 1_000_000_000_000_000_000_000_000)]
    #[case::sell_usdc(true, 1_000_000_000)]
    #[case::sell_usdc_large(true, 1_000_000_000_000)]
    fn test_unbound_quotes_unchanged(#[case] sell_usdc: bool, #[case] amount: u128) {
        let (checked, gho, usdc) = gho_usdc();
        let mut unchecked = checked.clone();
        unchecked.liquidity = unbounded_liquidity(checked.center_price, [18, 6]);
        let (sell, buy) = if sell_usdc { (&usdc, &gho) } else { (&gho, &usdc) };

        let with_check = checked.get_amount_out(BigUint::from(amount), sell, buy);
        let without_check = unchecked.get_amount_out(BigUint::from(amount), sell, buy);

        assert_eq!(with_check.unwrap().amount, without_check.unwrap().amount);
    }

    #[test]
    fn test_exchange_prices_accrue_from_last_update() {
        let gho = liquidity_token(GHO_EXCHANGE_PRICES, GHO_TOTAL_AMOUNTS);
        let last_update = 1_796_905_787;
        let stored = (U256::from(1_117_200_381_989u64), U256::from(1_167_442_839_613u64));

        assert_eq!(
            gho.exchange_prices(last_update)
                .unwrap(),
            stored
        );
        // GHO's word at block 26599787 accrued to the next write's timestamp gives exactly the
        // prices Liquidity stored in that write.
        let earlier = liquidity_token(
            "0x00000000000000087e870f91b000000820f1cc3bb1ac6a635c212920c3e803da",
            GHO_TOTAL_AMOUNTS,
        );
        assert_eq!(
            earlier
                .exchange_prices(last_update)
                .unwrap(),
            stored
        );
        // A year at GHO's 10.12% borrow rate, rounded up as the contract rounds it.
        let (supply, borrow) = gho
            .exchange_prices(last_update + 365 * 24 * 3600)
            .unwrap();
        assert_eq!(borrow, U256::from(1_285_588_054_982u64));
        assert!(supply > stored.0 && supply - stored.0 < borrow - stored.1);
    }

    // Liquidity converts a borrow to raw units rounding up (`mulDivUp(amount, 1e12, price)` in
    // `_borrowOrPayback`) and totals raw borrow times the exchange price. At a borrow price of 3
    // and a supply of 10_000 units, borrowing 1 unit adds a whole raw unit, 3 to the total: from
    // 3_333 raw the total becomes 10_002, 100.02% utilization, and the operate reverts with
    // FluidLiquidityError(11011); from 3_332 raw it becomes 9_999.
    #[rstest]
    #[case::rounds_over_the_cap(3_333, false)]
    #[case::stays_under_the_cap(3_332, true)]
    fn test_max_utilization_takes_borrow_rounding(#[case] borrow_raw: u64, #[case] accepted: bool) {
        let last_update = 1_000_000u64;
        let exchange_prices_and_config = U256::from(1_000_000_000_000u64) <<
            liquidity_bits::SUPPLY_EXCHANGE_PRICE |
            U256::from(3_000_000_000_000u64) << liquidity_bits::BORROW_EXCHANGE_PRICE |
            U256::from(last_update) << liquidity_bits::LAST_TIMESTAMP;
        // Big numbers with a zero exponent: the coefficient above the low 8 bits.
        let total_amounts = U256::from(10_000u64) << 8usize |
            U256::from(borrow_raw) << (liquidity_bits::BORROW_WITH_INTEREST + 8);
        let mut token = LiquidityTokenData {
            exchange_prices_and_config,
            total_amounts,
            configs2: U256::ZERO,
            swap_borrowed: U256::ZERO,
            swap_withdrawn: U256::ZERO,
            dex_supply_mode: PositionMode::WithInterest,
            dex_borrow_mode: PositionMode::WithInterest,
            swap_mode_totals: None,
        };
        let operates = OperateAmounts {
            deposit: U256::ZERO,
            payback: U256::ZERO,
            withdraw: U256::ZERO,
            borrow: U256::ONE,
        };

        let result = verify_max_utilization(&mut token, &operates, last_update);

        assert_eq!(result.is_ok(), accepted, "{result:?}");
    }

    #[rstest]
    #[case::default_cap(U256::ZERO, U256::ZERO, 10_000)]
    #[case::configured_cap(U256::ONE << 249usize, U256::from(9_000u64), 9_000)]
    #[case::flag_off_ignores_configs2(U256::ZERO, U256::from(9_000u64), 10_000)]
    fn test_max_utilization(
        #[case] exchange_prices_and_config: U256,
        #[case] configs2: U256,
        #[case] expected: u64,
    ) {
        let token = LiquidityTokenData {
            exchange_prices_and_config,
            total_amounts: U256::ZERO,
            configs2,
            swap_borrowed: U256::ZERO,
            swap_withdrawn: U256::ZERO,
            dex_supply_mode: PositionMode::WithInterest,
            dex_borrow_mode: PositionMode::WithInterest,
            swap_mode_totals: None,
        };

        assert_eq!(token.max_utilization(), U256::from(expected));
    }

    #[rstest]
    // `_exchangePricesAndConfig` words at 26599895: decimals in bits 44-48, the minimum operate
    // exponent in bits 49-53.
    #[case::usdc_exponent_4(USDC_EXCHANGE_PRICES, Some(10_000))]
    #[case::gho_exponent_16(GHO_EXCHANGE_PRICES, Some(10_000_000_000_000_000))]
    #[case::eth_18_decimals_default(
        "0x000000000000000819fc06c8c8000007e67942ae31ac6a671c0127c743e800c7",
        Some(1_000_000_000_000)
    )]
    #[case::wbtc_8_decimals_default(
        "0x00000000000000077bf3ccd9d80000075ba54a3461ac69858c0086aac3e8006e",
        Some(1_000)
    )]
    // Decimals 10 is a storage-update threshold that was never rewritten; 5 and 19 are out of
    // range.
    #[case::stale_threshold("0xa00000000000", None)]
    #[case::five_decimals("0x500000000000", None)]
    #[case::nineteen_decimals("0x1300000000000", None)]
    fn test_min_operate_amount(
        #[case] exchange_prices_and_config: &str,
        #[case] expected: Option<u64>,
    ) {
        let token = LiquidityTokenData {
            exchange_prices_and_config: U256::from_str(exchange_prices_and_config).unwrap(),
            total_amounts: U256::ZERO,
            configs2: U256::ZERO,
            swap_borrowed: U256::ZERO,
            swap_withdrawn: U256::ZERO,
            dex_supply_mode: PositionMode::WithInterest,
            dex_borrow_mode: PositionMode::WithInterest,
            swap_mode_totals: None,
        };

        match (token.min_operate_amount(), expected) {
            (Ok(minimum), Some(expected)) => assert_eq!(minimum, U256::from(expected)),
            (Err(SwapError::TokenDecimalsOutOfRange { .. }), None) => {}
            (result, expected) => panic!("got {result:?}, expected {expected:?}"),
        }
    }
}

#[cfg(test)]
mod stored_center_price_test {
    use std::str::FromStr;

    use tycho_common::models::Chain;

    use super::*;

    /// The Ethereum wstETH/ETH dex 0x0B1a513ee24972DAEf112bC777a5610d4325C9e7 at block 26599895.
    /// Its swaps price with an external center price of 1251553555120478065000000000, while
    /// `dexVariables` stores the 32-bit big number 1251553554826640948413333504, 2.3e-10 lower.
    const RESOLVER: &str = include_str!("testdata/wsteth_eth_resolver_26599895.hex");
    const TIMESTAMP_26599895: u64 = 1_796_906_879;
    const DEX_VARIABLES: &str =
        "0x000000000000000000070000f0d635365f02d0b18a7702b6d8c67702b6df0876";
    /// Liquidity's `_exchangePricesAndConfig`, `_totalAmounts` and `_configs2` of wstETH and of
    /// ETH (key 0xEeeeeEeeeEeEeeEeEeEeeEEEeeeeEeeeeeeeEEeE) at 26599895.
    const WSTETH: [&str; 3] = [
        "0x0200000000000007ca20d69c3800000790fca54ae1ac6a671c01242283e80010",
        "0x0000000000000000e225bb1c4132ab12000000000000000089a84ad49c786a14",
        "0x251c",
    ];
    const ETH: [&str; 3] = [
        "0x000000000000000819fc06c8c8000007e67942ae31ac6a671c0127c743e800c7",
        "0x00000000000000008385d766a53d8c140000000000000000a92f02d40ad32214",
        "0x0",
    ];
    /// The ETH -> wstETH limit with the stored center price. The resolver's center price gives
    /// 9_145_062_575_767_675_000_000.
    const ETH_IN_LIMIT: u128 = 9_145_062_575_775_929_000_000;

    fn liquidity_token([prices, totals, configs2]: [&str; 3]) -> LiquidityTokenData {
        LiquidityTokenData {
            exchange_prices_and_config: U256::from_str(prices).unwrap(),
            total_amounts: U256::from_str(totals).unwrap(),
            configs2: U256::from_str(configs2).unwrap(),
            swap_borrowed: U256::ZERO,
            swap_withdrawn: U256::ZERO,
            dex_supply_mode: PositionMode::WithInterest,
            dex_borrow_mode: PositionMode::WithInterest,
            swap_mode_totals: None,
        }
    }

    fn wsteth_eth() -> (FluidV1, Token, Token) {
        let bytes = alloy::hex::decode(RESOLVER.trim()).unwrap();
        let state = vm::decode_reserves(&bytes, TIMESTAMP_26599895).unwrap();
        let token = |address: &str, symbol: &str| {
            Token::new(
                &Bytes::from_str(address).unwrap(),
                symbol,
                18,
                0,
                &[Some(0)],
                Chain::Ethereum,
                100,
            )
        };
        let wsteth = token("0x7f39C581F595B53c5cb19bD0b3f8dA6c935E2Ca0", "wstETH");
        let eth = token("0x0000000000000000000000000000000000000000", "ETH");
        let pool = FluidV1::new(
            &Bytes::from_str("0x0B1a513ee24972DAEf112bC777a5610d4325C9e7").unwrap(),
            &eth,
            &wsteth,
            state.collateral_reserves,
            state.debt_reserves,
            state.dex_limits,
            state.center_price,
            state.fee,
            state.sync_time,
            LiquidityState::new(
                // dexVariables2 at 26599895 holds a 25% revenue cut of the 0.01% fee.
                U256::from(25u8),
                U256::from_str(DEX_VARIABLES).unwrap(),
                [liquidity_token(WSTETH), liquidity_token(ETH)],
            ),
        );
        (pool, wsteth, eth)
    }

    // On chain at 26599895 the largest ETH input is 9_145_062_575_784_158_999_999 wei and one
    // more reverts with FluidLiquidityError(13001). Writing the stored center price one
    // coefficient step lower or higher moves that boundary by +16_212_000_000 and
    // -16_213_000_000 wei, as it moves this limit, so the checks read that stored price. The limit
    // stays 8_213_000_000 wei below the chain's, on the conservative side.
    #[test]
    fn test_debt_guard_values_debt_at_stored_center_price() {
        let (pool, wsteth, eth) = wsteth_eth();
        assert_ne!(pool.center_price, pool.liquidity.stored_center_price);

        let (limit_in, _) = pool
            .get_limits(eth.address.clone(), wsteth.address.clone())
            .unwrap();

        assert_eq!(limit_in, BigUint::from(ETH_IN_LIMIT));
        assert!(pool
            .get_amount_out(BigUint::from(ETH_IN_LIMIT), &eth, &wsteth)
            .is_ok());
    }

    /// The Ethereum weETH/ETH dex 0x86f874212335Af27C41cDb855C2255543d1499cE at block 26599895:
    /// its `getPoolReservesAdjusted` output, `dexVariables`, and weETH's Liquidity words. Its
    /// swaps price at 1110244337019768900685117995, while `dexVariables` stores
    /// 1110220097710690824771076096, 2.2e-5 lower.
    const WEETH_ETH_RESOLVER: &str = include_str!("testdata/eth_0xcd5f_resolver_26599895.hex");
    const WEETH_ETH_DEX_VARIABLES: &str =
        "0x000000000000000000070000f0d634d167cb2d200c75cae04de275cadf559c74";
    const WEETH: [&str; 3] = [
        "0x000000000000000746a528800000000746a5288001ac6769ec01200003e80000",
        "0x0000000000000000000000000000000000000000000000008a9ee78f796ec511",
        "0x0",
    ];

    // On a fork of 26599895, `swapIn(false, 1e18, ...)` on weETH/ETH leaves `dexVariables` holding
    // the center price 1110244336732403679121899520: the swap's own center price rounded down to a
    // 32-bit big number, which a second swap in the transaction is checked against.
    #[test]
    fn test_swap_stores_its_center_price_for_the_next_hop() {
        let bytes = alloy::hex::decode(WEETH_ETH_RESOLVER.trim()).unwrap();
        let state = vm::decode_reserves(&bytes, TIMESTAMP_26599895).unwrap();
        let token = |address: &str| {
            let address = Bytes::from_str(address).unwrap();
            Token::new(&address, "T", 18, 0, &[Some(0)], Chain::Ethereum, 100)
        };
        let weeth = token("0xCd5fE23C85820F7B72D0926FC9b05b43E359b7ee");
        let eth = token("0x0000000000000000000000000000000000000000");
        let pool = FluidV1::new(
            &Bytes::from_str("0x86f874212335Af27C41cDb855C2255543d1499cE").unwrap(),
            &eth,
            &weeth,
            state.collateral_reserves,
            state.debt_reserves,
            state.dex_limits,
            state.center_price,
            state.fee,
            state.sync_time,
            LiquidityState::new(
                // dexVariables2 at 26599895 holds a 25% revenue cut.
                U256::from(25u8),
                U256::from_str(WEETH_ETH_DEX_VARIABLES).unwrap(),
                [liquidity_token(WEETH), liquidity_token(ETH)],
            ),
        );
        let stored_before = pool.liquidity.stored_center_price;
        assert_eq!(stored_before, U256::from_str("1110220097710690824771076096").unwrap());

        let result = pool
            .get_amount_out(BigUint::from(10u128.pow(18)), &eth, &weeth)
            .unwrap();
        // The fork swap's output.
        assert_eq!(result.amount, BigUint::from(901_117_576_017_000_000u64));
        let new_state = result
            .new_state
            .as_any()
            .downcast_ref::<FluidV1>()
            .unwrap();

        assert_eq!(
            new_state.liquidity.stored_center_price,
            U256::from_str("1110244336732403679121899520").unwrap()
        );
    }
}

#[cfg(test)]
mod oracle_test {
    use std::str::FromStr;

    use rstest::rstest;
    use tycho_common::models::Chain;

    use super::*;

    /// `getPoolReservesAdjusted` of the Ethereum USDC/ETH dex
    /// 0x836951EB21F3Df98273517B7249dCEFF270d34bf at block 26641620. Its range is wide enough for
    /// a swap to move the price 5%, so the oracle check binds before its reserve checks.
    const RESOLVER: &str = include_str!("testdata/usdc_eth_resolver_26641620.hex");
    const TIMESTAMP_26641620: u64 = 1_797_408_863;
    /// The dex's `dexVariables` at 26641620. Its last swap was at 1_797_408_779, an earlier block,
    /// so a swap at 26641620 is checked against the last swap price in bits 41-80,
    /// 720692503670734870020096.
    const DEX_VARIABLES: &str =
        "0x000000000000000000070000f0d644901704c6efae613139a34861311ef8a660";
    /// Liquidity's `_exchangePricesAndConfig`, `_totalAmounts` and `_configs2` of USDC and of ETH
    /// (key 0xEeeeeEeeeEeEeeEeEeEeeEEEeeeeEeeeeeeeEEeE) at 26641620.
    const USDC: [&str; 3] = [
        "0x000000000000000913ba459ec0000008965839dbc1ac8920ec08688b83e80296",
        "0x0000000000000000005de813d1f34000000000000000000000716f20f2251b00",
        "0x0",
    ];
    const ETH: [&str; 3] = [
        "0x00000000000000081af6f62288000007e73f51a781ac8920ec0128ae43e800fc",
        "0x0000000000000000ea597ee01afb99130000000000000000872d13eff8428814",
        "0x0",
    ];
    /// On a fork of 26641620, `swapIn(true, 106_947_746_586, ...)` returns
    /// 75_144_588_051_114_000_000 wei and one raw unit more reverts with FluidDexError(51040): the
    /// swap lowers the price by 4.76%. Selling ETH, `swapIn(false, 81_081_845_846_660_999_999,
    /// ...)` returns 109_548_497_080 and 81_081_845_846_661_000_000 reverts with the same error:
    /// that swap raises the price by 5.26%.
    const CHAIN_MAX_USDC_IN: u128 = 106_947_746_586;
    const CHAIN_MAX_ETH_IN: u128 = 81_081_845_846_660_999_999;

    fn liquidity_token([prices, totals, configs2]: [&str; 3]) -> LiquidityTokenData {
        LiquidityTokenData {
            exchange_prices_and_config: U256::from_str(prices).unwrap(),
            total_amounts: U256::from_str(totals).unwrap(),
            configs2: U256::from_str(configs2).unwrap(),
            swap_borrowed: U256::ZERO,
            swap_withdrawn: U256::ZERO,
            dex_supply_mode: PositionMode::WithInterest,
            dex_borrow_mode: PositionMode::WithInterest,
            swap_mode_totals: None,
        }
    }

    fn usdc_eth() -> (FluidV1, Token, Token) {
        let bytes = alloy::hex::decode(RESOLVER.trim()).unwrap();
        let state = vm::decode_reserves(&bytes, TIMESTAMP_26641620).unwrap();
        let token = |address: &str, decimals: u32| {
            let address = Bytes::from_str(address).unwrap();
            Token::new(&address, "T", decimals, 0, &[Some(0)], Chain::Ethereum, 100)
        };
        let usdc = token("0xA0b86991c6218b36c1D19D4a2e9Eb0cE3606eB48", 6);
        let eth = token("0x0000000000000000000000000000000000000000", 18);
        let pool = FluidV1::new(
            &Bytes::from_str("0x836951EB21F3Df98273517B7249dCEFF270d34bf").unwrap(),
            &usdc,
            &eth,
            state.collateral_reserves,
            state.debt_reserves,
            state.dex_limits,
            state.center_price,
            state.fee,
            state.sync_time,
            LiquidityState::new(
                // dexVariables2 at 26641620 holds no revenue cut of the 0.1% fee.
                U256::ZERO,
                U256::from_str(DEX_VARIABLES).unwrap(),
                [liquidity_token(USDC), liquidity_token(ETH)],
            ),
        );
        (pool, usdc, eth)
    }

    fn quote(pool: &FluidV1, amount: u128, sell: &Token, buy: &Token) -> Result<BigUint, String> {
        pool.get_amount_out(BigUint::from(amount), sell, buy)
            .map(|result| result.amount)
            .map_err(|err| err.to_string())
    }

    fn assert_oracle_rejects(result: Result<BigUint, String>) {
        let err = result.unwrap_err();
        assert!(err.contains("max price limit"), "{err}");
    }

    // The outputs differ from the chain's by a few units (75_144_588_051_516_000_000 wei and
    // 109_548_497_080 + 1), as the quote splits the input across the sub-pools after the fee and
    // the chain before it; the oracle check uses the chain's split.
    #[rstest]
    #[case::sell_usdc_lowers_price(true, CHAIN_MAX_USDC_IN)]
    #[case::sell_eth_raises_price(false, CHAIN_MAX_ETH_IN)]
    fn test_oracle_check_matches_chain_boundary(
        #[case] sell_usdc: bool,
        #[case] chain_max_in: u128,
    ) {
        let (pool, usdc, eth) = usdc_eth();
        let (sell, buy) = if sell_usdc { (&usdc, &eth) } else { (&eth, &usdc) };

        assert!(quote(&pool, chain_max_in, sell, buy).is_ok());
        assert_oracle_rejects(quote(&pool, chain_max_in + 1, sell, buy));
    }

    // The limits stop below the chain's boundary, by less than the search's step of 100 units at
    // 12 decimals, and quoting them succeeds.
    #[rstest]
    #[case::sell_usdc(true, CHAIN_MAX_USDC_IN)]
    #[case::sell_eth(false, CHAIN_MAX_ETH_IN)]
    fn test_limits_stop_at_oracle_boundary(#[case] sell_usdc: bool, #[case] chain_max_in: u128) {
        let (pool, usdc, eth) = usdc_eth();
        let (sell, buy) = if sell_usdc { (&usdc, &eth) } else { (&eth, &usdc) };

        let (limit_in, _) = pool
            .get_limits(sell.address.clone(), buy.address.clone())
            .unwrap();

        let limit_in = u128::try_from(limit_in).unwrap();
        assert!(limit_in <= chain_max_in, "{limit_in}");
        let step = 100 * 10u128.pow(sell.decimals.saturating_sub(12));
        assert!(limit_in + step > chain_max_in, "{limit_in}");
        assert!(quote(&pool, limit_in, sell, buy).is_ok());
    }

    // Every swap in a block is held to 5% of the price before the block's first swap: a second hop
    // in the same block shares the first hop's budget, while in a later block the first hop's
    // price is the new reference.
    #[rstest]
    #[case::same_block(TIMESTAMP_26641620, false)]
    #[case::next_block(TIMESTAMP_26641620 + 12, true)]
    fn test_second_swap_shares_the_block_budget(
        #[case] second_hop_time: u64,
        #[case] accepted: bool,
    ) {
        let (pool, usdc, eth) = usdc_eth();
        let hop = CHAIN_MAX_USDC_IN * 3 / 5;

        let first = pool
            .get_amount_out(BigUint::from(hop), &usdc, &eth)
            .unwrap();
        let mut second_hop_state = first
            .new_state
            .as_any()
            .downcast_ref::<FluidV1>()
            .unwrap()
            .clone();
        second_hop_state.apply_block(&BlockContext::new(26_641_621, second_hop_time));
        let second = quote(&second_hop_state, hop, &usdc, &eth);

        if accepted {
            assert!(second.is_ok(), "{second:?}");
        } else {
            assert_oracle_rejects(second);
        }
    }

    // `_priceDiffCheck` accepts `1e18 - reference * 1e18 / price` within +-5e16, rounding the
    // quotient down: at a reference of 1e27 the price may fall to 952380952380952380045351474
    // and rise to 1052631578947368421052631578.
    #[rstest]
    #[case::unchanged("1000000000000000000000000000", true)]
    #[case::lowest("952380952380952380045351474", true)]
    #[case::below_lowest("952380952380952380045351473", false)]
    #[case::highest("1052631578947368421052631578", true)]
    #[case::above_highest("1052631578947368421052631579", false)]
    #[case::zero("0", false)]
    fn test_verify_oracle_price_diff(#[case] swap_price: &str, #[case] accepted: bool) {
        let result =
            verify_oracle_price_diff(constant::B_I1E27, U256::from_str(swap_price).unwrap());

        assert_eq!(result.is_ok(), accepted, "{result:?}");
    }

    // On a fork of 26641620, the 106_947_746_586 USDC sell withdraws 52_131_722_649_292_000_000
    // wei and borrows 23_012_865_401_822_000_000 wei of ETH at Liquidity, which the quote's own
    // split (after the fee) misses by a few hundred million wei. The limits hold the chain's
    // amounts to one wei below them.
    #[rstest]
    #[case::borrow_at_limit(true, 0, false)]
    #[case::borrow_one_wei_below(true, 1, true)]
    #[case::withdraw_at_limit(false, 0, false)]
    #[case::withdraw_one_wei_below(false, 1, true)]
    fn test_out_limits_hold_the_chain_operate(
        #[case] borrow: bool,
        #[case] headroom: u128,
        #[case] accepted: bool,
    ) {
        let (mut pool, usdc, eth) = usdc_eth();
        let limits = &mut pool.dex_limits;
        if borrow {
            limits.borrowable_token1.available =
                U256::from(23_012_865_401_822_000_000u128 + headroom);
        } else {
            limits.withdrawable_token1.available =
                U256::from(52_131_722_649_292_000_000u128 + headroom);
        }

        let result = quote(&pool, CHAIN_MAX_USDC_IN, &usdc, &eth);

        assert_eq!(result.is_ok(), accepted, "{result:?}");
    }

    #[test]
    fn test_dex_variables_decode() {
        let mut state = LiquidityState::new(
            U256::ZERO,
            U256::from_str(DEX_VARIABLES).unwrap(),
            [liquidity_token(USDC), liquidity_token(ETH)],
        );
        let before_block = U256::from_str("720446548302810308411392").unwrap();
        let last = U256::from_str("720692503670734870020096").unwrap();
        let last_swap_time = 1_797_408_779;

        assert_eq!(state.stored_center_price, U256::from_str("615742505807161629605888").unwrap());
        assert_eq!(
            state
                .oracle
                .reference_price(last_swap_time),
            before_block
        );
        assert_eq!(
            state
                .oracle
                .reference_price(TIMESTAMP_26641620),
            last
        );

        // A second swap in the last swap's block keeps the reference and the center price.
        state.record_swap(U256::from(7u64 << 40), U256::from(9u64), last_swap_time);
        assert_eq!(
            state
                .oracle
                .reference_price(last_swap_time),
            before_block
        );
        assert_eq!(state.stored_center_price, U256::from_str("615742505807161629605888").unwrap());
        // The first swap of a later block makes the last price the block's reference.
        state.record_swap(U256::from(5u64), U256::from(9u64), TIMESTAMP_26641620);
        assert_eq!(
            state
                .oracle
                .reference_price(TIMESTAMP_26641620),
            U256::from(7u64 << 40)
        );
        assert_eq!(
            state
                .oracle
                .reference_price(TIMESTAMP_26641620 + 1),
            U256::from(5u64)
        );
        assert_eq!(state.stored_center_price, U256::from(9u64));
    }
}

#[cfg(test)]
mod operate_ratio_test {
    use std::str::FromStr;

    use rstest::rstest;
    use tycho_common::models::Chain;

    use super::*;

    /// `getPoolReservesAdjusted` of the Ethereum USDC/trUSD dex
    /// 0x97f32e5091d0e6aee24beb398e6592ae111dee9c at block 26642150. The dex has no debt pool, and
    /// its trUSD supply is all of Liquidity's trUSD supply with interest.
    const RESOLVER: &str = include_str!("testdata/usdc_trusd_resolver_26642150.hex");
    const TIMESTAMP_26642150: u64 = 1_797_415_247;
    const DEX_VARIABLES: &str =
        "0x00000000000000000000000000d644bb679d971e4e759e1c102a759e1c0f3074";
    /// Liquidity's `_exchangePricesAndConfig` and `_totalAmounts` of USDC and of trUSD
    /// 0xd0580192e98ea6ceb9c7b6191ed2e27560911697 at 26642150; neither sets `_configs2`. The
    /// dex's `_userSupplyData` of both tokens books its supply with interest, and it has no
    /// `_userBorrowData`.
    const USDC: [&str; 2] = [
        "0x000000000000000913c1d49a38000008965dcc3159ac8982fc08685843e80263",
        "0x0000000000000000005baaffca9dcd000000000000000000007160b0b1c4cc00",
    ];
    const TRUSD: [&str; 2] = [
        "0x000000000000000746a528800000000746a5288001ac8959bc21200003e80000",
        "0x000000000000000000000000000000000000000000000000b6605fbeebdd6819",
    ];
    /// On a fork of 26642150 (`eth_call` of `swapIn(true, amount, 0, to)`),
    /// `swapIn(true, 1_208_698_680_157, ...)` withdraws and returns
    /// 1_208_925_819_614_577_084_000_000 trUSD wei,
    /// just below 2^80, and one raw unit more reverts with FluidLiquidityError(11017): its withdraw
    /// passes 2^80 and half of trUSD's 1_722_496_973_048_733_778_313_216 raw supply.
    const CHAIN_MAX_USDC_IN: u128 = 1_208_698_680_157;

    fn liquidity_token([prices, totals]: [&str; 2]) -> LiquidityTokenData {
        LiquidityTokenData {
            exchange_prices_and_config: U256::from_str(prices).unwrap(),
            total_amounts: U256::from_str(totals).unwrap(),
            configs2: U256::ZERO,
            swap_borrowed: U256::ZERO,
            swap_withdrawn: U256::ZERO,
            dex_supply_mode: PositionMode::WithInterest,
            dex_borrow_mode: PositionMode::InterestFree,
            swap_mode_totals: None,
        }
    }

    fn usdc_trusd() -> (FluidV1, Token, Token) {
        let bytes = alloy::hex::decode(RESOLVER.trim()).unwrap();
        let state = vm::decode_reserves(&bytes, TIMESTAMP_26642150).unwrap();
        let token = |address: &str, decimals: u32| {
            let address = Bytes::from_str(address).unwrap();
            Token::new(&address, "T", decimals, 0, &[Some(0)], Chain::Ethereum, 100)
        };
        let usdc = token("0xA0b86991c6218b36c1D19D4a2e9Eb0cE3606eB48", 6);
        let trusd = token("0xd0580192e98ea6ceb9c7b6191ed2e27560911697", 18);
        let pool = FluidV1::new(
            &Bytes::from_str("0x97f32e5091d0e6aee24beb398e6592ae111dee9c").unwrap(),
            &usdc,
            &trusd,
            state.collateral_reserves,
            state.debt_reserves,
            state.dex_limits,
            state.center_price,
            state.fee,
            state.sync_time,
            LiquidityState::new(
                // dexVariables2 at 26642150 holds a 25% revenue cut of the fee.
                U256::from(25u8),
                U256::from_str(DEX_VARIABLES).unwrap(),
                [liquidity_token(USDC), liquidity_token(TRUSD)],
            ),
        );
        (pool, usdc, trusd)
    }

    fn quote(pool: &FluidV1, amount: u128, sell: &Token, buy: &Token) -> Result<BigUint, String> {
        pool.get_amount_out(BigUint::from(amount), sell, buy)
            .map(|result| result.amount)
            .map_err(|err| err.to_string())
    }

    fn assert_ratio_rejects(result: Result<BigUint, String>) {
        let err = result.unwrap_err();
        assert!(err.contains("above 2^80"), "{err}");
    }

    // The quote's output differs from the chain's by 15_690_000_000 wei, as the quote takes the
    // fee off the raw input and the chain off the 12-decimal one; the check uses the chain's
    // withdraw.
    #[test]
    fn test_ratio_check_matches_chain_boundary() {
        let (pool, usdc, trusd) = usdc_trusd();

        assert!(quote(&pool, CHAIN_MAX_USDC_IN, &usdc, &trusd).is_ok());
        assert_ratio_rejects(quote(&pool, CHAIN_MAX_USDC_IN + 1, &usdc, &trusd));
    }

    #[test]
    fn test_limits_stop_at_chain_boundary() {
        let (pool, usdc, trusd) = usdc_trusd();

        let (limit_in, _) = pool
            .get_limits(usdc.address.clone(), trusd.address.clone())
            .unwrap();

        assert_eq!(limit_in, BigUint::from(CHAIN_MAX_USDC_IN));
        assert!(quote(&pool, CHAIN_MAX_USDC_IN, &usdc, &trusd).is_ok());
    }

    // The swap's USDC deposit lowers nothing the ratio check reads, but a later hop on the
    // returned state compares its legs with both tokens' totals after it.
    #[test]
    fn test_swap_records_both_tokens_totals() {
        let (pool, usdc, trusd) = usdc_trusd();
        let [usdc_before, trusd_before] = pool
            .liquidity
            .tokens
            .clone()
            .map(|token| token.mode_totals().supply);

        let result = pool
            .get_amount_out(BigUint::from(CHAIN_MAX_USDC_IN), &usdc, &trusd)
            .unwrap();

        let new_state = result
            .new_state
            .as_any()
            .downcast_ref::<FluidV1>()
            .unwrap();
        let [usdc_after, trusd_after] = new_state
            .liquidity
            .tokens
            .clone()
            .map(|token| token.mode_totals().supply);
        assert!(usdc_after > usdc_before, "{usdc_after} <= {usdc_before}");
        let chain_withdraw = U256::from(1_208_925_819_614_577_084_000_000u128);
        assert!(
            trusd_after <= trusd_before - chain_withdraw,
            "{trusd_after} > {trusd_before} - {chain_withdraw}"
        );
    }

    /// A packed `BigMathMinified` number: a 56-bit coefficient above an 8-bit exponent.
    fn packed(coefficient: u64, exponent: u8) -> U256 {
        (U256::from(coefficient) << 8usize) | U256::from(exponent)
    }

    /// A token whose dex positions are interest-free, with the interest-free supply and borrow
    /// totals `supply` and `borrow` (packed) and different with-interest totals.
    fn interest_free_token(supply: U256, borrow: U256) -> LiquidityTokenData {
        let with_interest = packed(7, 100);
        LiquidityTokenData {
            exchange_prices_and_config: U256::ZERO,
            total_amounts: with_interest |
                (supply << liquidity_bits::SUPPLY_INTEREST_FREE) |
                (with_interest << liquidity_bits::BORROW_WITH_INTEREST) |
                (borrow << liquidity_bits::BORROW_INTEREST_FREE),
            configs2: U256::ZERO,
            swap_borrowed: U256::ZERO,
            swap_withdrawn: U256::ZERO,
            dex_supply_mode: PositionMode::InterestFree,
            dex_borrow_mode: PositionMode::InterestFree,
            swap_mode_totals: None,
        }
    }

    fn one_leg(leg: OperateLeg, amount: U256) -> OperateAmounts {
        let of = |this: OperateLeg| if this == leg { amount } else { U256::ZERO };
        OperateAmounts {
            deposit: of(OperateLeg::Deposit),
            payback: of(OperateLeg::Payback),
            withdraw: of(OperateLeg::Withdraw),
            borrow: of(OperateLeg::Borrow),
        }
    }

    const TWO_POW_80: &str = "1208925819614629174706176";
    const TWO_POW_80_PLUS_ONE: &str = "1208925819614629174706177";
    const TEN_THOUSAND_TIMES_TWO_POW_80: &str = "12089258196146291747061760000";
    const TEN_THOUSAND_TIMES_TWO_POW_80_PLUS_ONE: &str = "12089258196146291747061760001";
    const TWO_POW_81: &str = "2417851639229258349412352";
    const TWO_POW_81_PLUS_ONE: &str = "2417851639229258349412353";

    // Each leg, through the operate that carries it, one unit either side of each threshold: the
    // 2^80 gate (an empty total caps nothing), 10000 times the total for a deposit or borrow
    // (total 2^80), and half the total for a withdraw or payback (total 2^82).
    #[rstest]
    #[case::deposit_at_gate(OperateLeg::Deposit, U256::ZERO, TWO_POW_80, true)]
    #[case::deposit_past_gate(OperateLeg::Deposit, U256::ZERO, TWO_POW_80_PLUS_ONE, false)]
    #[case::payback_at_gate(OperateLeg::Payback, U256::ZERO, TWO_POW_80, true)]
    #[case::payback_past_gate(OperateLeg::Payback, U256::ZERO, TWO_POW_80_PLUS_ONE, false)]
    #[case::withdraw_at_gate(OperateLeg::Withdraw, U256::ZERO, TWO_POW_80, true)]
    #[case::withdraw_past_gate(OperateLeg::Withdraw, U256::ZERO, TWO_POW_80_PLUS_ONE, false)]
    #[case::borrow_at_gate(OperateLeg::Borrow, U256::ZERO, TWO_POW_80, true)]
    #[case::borrow_past_gate(OperateLeg::Borrow, U256::ZERO, TWO_POW_80_PLUS_ONE, false)]
    #[case::deposit_at_ratio(
        OperateLeg::Deposit,
        packed(1, 80),
        TEN_THOUSAND_TIMES_TWO_POW_80,
        true
    )]
    #[case::deposit_past_ratio(
        OperateLeg::Deposit,
        packed(1, 80),
        TEN_THOUSAND_TIMES_TWO_POW_80_PLUS_ONE,
        false
    )]
    #[case::borrow_at_ratio(OperateLeg::Borrow, packed(1, 80), TEN_THOUSAND_TIMES_TWO_POW_80, true)]
    #[case::borrow_past_ratio(
        OperateLeg::Borrow,
        packed(1, 80),
        TEN_THOUSAND_TIMES_TWO_POW_80_PLUS_ONE,
        false
    )]
    #[case::withdraw_at_half(OperateLeg::Withdraw, packed(1, 82), TWO_POW_81, true)]
    #[case::withdraw_past_half(OperateLeg::Withdraw, packed(1, 82), TWO_POW_81_PLUS_ONE, false)]
    #[case::payback_at_half(OperateLeg::Payback, packed(1, 82), TWO_POW_81, true)]
    #[case::payback_past_half(OperateLeg::Payback, packed(1, 82), TWO_POW_81_PLUS_ONE, false)]
    fn test_operate_ratio_thresholds(
        #[case] leg: OperateLeg,
        #[case] total: U256,
        #[case] amount: &str,
        #[case] accepted: bool,
    ) {
        let mut in_token = interest_free_token(total, total);
        let mut out_token = interest_free_token(total, total);

        let result = verify_operate_ratios(
            &mut in_token,
            &mut out_token,
            &one_leg(leg, U256::from_str(amount).unwrap()),
            0,
        );

        assert_eq!(result.is_ok(), accepted, "{result:?}");
    }

    // The dex's mode picks the total: bits 0-63 and 128-191 with interest, 64-127 and 192-255
    // interest-free.
    #[rstest]
    #[case::with_interest(PositionMode::WithInterest, packed(7, 100))]
    #[case::interest_free(PositionMode::InterestFree, packed(1, 82))]
    fn test_mode_picks_the_total(#[case] mode: PositionMode, #[case] expected: U256) {
        let token = LiquidityTokenData {
            dex_supply_mode: mode,
            dex_borrow_mode: mode,
            ..interest_free_token(packed(1, 82), packed(1, 82))
        };

        let totals = token.mode_totals();

        assert_eq!(totals.supply, big_number(expected));
        assert_eq!(totals.borrow, big_number(expected));
    }

    // With interest, the leg is a raw amount: at an exchange price of 3e12 a deposit of
    // 3 * (10000 * 2^80) + 1 units is 10000 * 2^80 raw rounded down, which Liquidity accepts,
    // and one raw unit more rounded up, which the check takes.
    #[rstest]
    #[case::exact(U256::ZERO, true)]
    #[case::rounds_up_past_ratio(U256::ONE, false)]
    fn test_with_interest_leg_rounds_up(#[case] extra: U256, #[case] accepted: bool) {
        let supply_price = U256::from(3_000_000_000_000u64);
        let mut token = LiquidityTokenData {
            exchange_prices_and_config: (supply_price << liquidity_bits::SUPPLY_EXCHANGE_PRICE) |
                (supply_price << liquidity_bits::BORROW_EXCHANGE_PRICE),
            total_amounts: packed(1, 80),
            dex_supply_mode: PositionMode::WithInterest,
            ..interest_free_token(U256::ZERO, U256::ZERO)
        };
        let cap = U256::from_str(TEN_THOUSAND_TIMES_TWO_POW_80).unwrap();

        let result =
            verify_operate_ratio(&mut token, OperateLeg::Deposit, cap * U256::from(3u8) + extra, 0);

        assert_eq!(result.is_ok(), accepted, "{result:?}");
    }

    // A later hop compares with the total the earlier one left: from 3 * 2^80, a withdraw of
    // 1.4 * 2^80 passes, and a second one fails against the 1.6 * 2^80 left.
    #[test]
    fn test_later_hop_sees_earlier_withdraw() {
        let mut token = interest_free_token(packed(3, 80), U256::ZERO);
        let withdraw = U256::from_str(TWO_POW_80).unwrap() * U256::from(14u8) / U256::from(10u8);

        verify_operate_ratio(&mut token, OperateLeg::Withdraw, withdraw, 0).unwrap();
        let second = verify_operate_ratio(&mut token.clone(), OperateLeg::Withdraw, withdraw, 0);

        assert!(second.is_err(), "{second:?}");
        assert!(verify_operate_ratio(
            &mut interest_free_token(packed(3, 80), U256::ZERO),
            OperateLeg::Withdraw,
            withdraw,
            0
        )
        .is_ok());
    }
}
