use std::{any::Any, collections::HashMap};

use alloy::primitives::{address, Address, I256, U256};
use num_bigint::BigUint;
use serde::{Deserialize, Serialize};
use tycho_common::{
    dto::ProtocolStateDelta,
    models::token::Token,
    simulation::{
        errors::{SimulationError, TransitionError},
        protocol_sim::{Balances, GetAmountOutResult, PoolSwap, ProtocolSim, QueryPoolSwapParams},
    },
    Bytes,
};

use crate::{
    book::{
        component::PairState,
        sim::{self, SwapDirection},
    },
    evm::protocol::u256_num::{biguint_to_uint, u256_to_biguint},
    pamm::protocols::baibai::{
        math::{
            block_age, invalid, net_atoms_from_ack, priority_fee_pips, sqrt_q96_to_atomic_price,
            unpack_word, CurveV2, QuoteWord, FEE_DENOMINATOR, FLAG_ASK_PAUSED, FLAG_BID_PAUSED,
            MAX_CALLER_SURCHARGE_PIPS, MAX_PROTOCOL_FEE_PIPS, MAX_TOTAL_FEE_PIPS,
        },
        BASE_DEPLOYMENT, KINKED_CURVE_PRICER_VERSION, MAX_VAULTS_PER_BASE,
    },
};

/// Cold swap gas of `BaibaiExecutor.swap` -> `BaibaiRouterV2.swapExactAmountIn` ->
/// `PropVault.swapFromRouter` for a single non-B20 vault within the inner segment.
///
/// Measured cold on a Base mainnet fork at block 64,740,000 for WETH (`MajorsVault`):
/// 102,304 gas selling and 104,214 gas buying inside the kink (+775 selling and +1,531 buying when
/// crossing the kink into the outer segment). Rounded up with ~1k margin for `BaibaiExecutor`'s
/// wrapper; the router's own transfers and approval are added on top by `tycho-execution`.
const BASE_SWAP_GAS: u64 = 106_000;
const KINK_CROSSING_GAS: u64 = 1_600;

/// Extra gas for a Coinbase B20 tokenized equity pair (`b20Registry != address(0)`), selling base
/// then buying it: covers `IB20OracleRegistry.getOracleParams` plus B20 proxy transfer overhead.
/// Measured on the block 64,740,000 fork on NVDAc (`StocksVault`): +21,154 selling, +37,092 buying.
const B20_SELL_GAS: u64 = 22_000;
const B20_BUY_GAS: u64 = 38_000;

/// Extra gas when `BaibaiRouterV2` runs best-of-N quoting across multiple registered vaults:
/// warming overhead on the winner plus one capped `vault.quote` per additional candidate.
const MULTI_VAULT_BASE_GAS: u64 = 20_000;
const MULTI_VAULT_PER_EXTRA_GAS: u64 = 55_000;

/// Extra transfer gas for non-B20 proxy base tokens over WETH (selling base, buying base).
const BASE_TRANSFER_GAS: [(Address, u64, u64); 1] =
    [(address!("cbB7C0000aB88B473b1f5aFd9ef808440eed33Bf"), 17_100, 15_400)];

/// Exact quote outcome for one `PropVault`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct VaultQuote {
    pub amount_out: U256,
    pub total_fee: U256,
    pub crossed_kink: bool,
}

/// One registered `PropVault`'s snapshot for a pair at [`BaibaiState::block_number`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct VaultPairState {
    pub vault: Address,
    pub pricer: Address,
    pub pricer_version: u16,
    pub has_b20: bool,
    pub ref_sqrt_x96: U256,
    pub ref_epoch: u8,
    pub band_ppm: u32,
    pub offset_step_ppb: u32,
    pub lot: u128,
    pub min_cliff_blocks: u16,
    pub max_age_blocks: u16,
    pub age_step_pips: u16,
    pub age_slope_pips_per_block: u16,
    pub protocol_fee_pips: u16,
    pub priority_tip_floor_mwei: u16,
    pub priority_pips_per_mwei: u16,
    pub priority_cap_pips: u16,
    pub caller_surcharge_pips: u32,
    pub cum_atoms: i128,
    pub protocol_fees_owed: u128,
    pub base_bucket_avail: U256,
    pub quote_bucket_avail: U256,
    pub free_base: U256,
    pub free_quote: U256,
    pub word: U256,
}

impl VaultPairState {
    /// Checks every invariant a live `KinkedCurvePricer` v1 vault pair satisfies at `block_number`.
    pub(super) fn validated(&self, block_number: u64) -> Result<(), SimulationError> {
        if self.pricer != BASE_DEPLOYMENT.kinked_curve_pricer ||
            self.pricer_version != KINKED_CURVE_PRICER_VERSION
        {
            return Err(invalid(format!(
                "unsupported pricer {} v{} on vault {}",
                self.pricer, self.pricer_version, self.vault
            )));
        }
        if self.lot == 0 || self.lot >= (1u128 << 96) {
            return Err(invalid("lot outside (0, 2^96)"));
        }
        if self.protocol_fee_pips > MAX_PROTOCOL_FEE_PIPS {
            return Err(invalid(format!(
                "protocol fee {} pips exceeds {MAX_PROTOCOL_FEE_PIPS}",
                self.protocol_fee_pips
            )));
        }
        if self.caller_surcharge_pips > MAX_CALLER_SURCHARGE_PIPS {
            return Err(invalid(format!(
                "caller surcharge {} pips exceeds {MAX_CALLER_SURCHARGE_PIPS}",
                self.caller_surcharge_pips
            )));
        }
        if self
            .free_quote
            .checked_add(U256::from(self.protocol_fees_owed))
            .is_none()
        {
            return Err(invalid("free quote plus protocol fees owed overflows uint256"));
        }
        if self.word.is_zero() {
            return Err(invalid("no quote word posted"));
        }
        let w = unpack_word(self.word);
        if w.reserved != 0 || (w.flags & 0xFC) != 0 {
            return Err(invalid("quote word has nonzero reserved or unknown flag bits"));
        }
        if w.ref_epoch != self.ref_epoch {
            return Err(invalid(format!(
                "stale refEpoch {} (pair epoch {})",
                w.ref_epoch, self.ref_epoch
            )));
        }
        let age = block_age(block_number, w.block_stamp);
        if age > u32::from(self.max_age_blocks) {
            return Err(invalid(format!("quote expired (age {age} > max {})", self.max_age_blocks)));
        }
        let _ = CurveV2::from_word(self.ref_sqrt_x96, self.band_ppm, self.offset_step_ppb, &w)?;
        let _ = net_atoms_from_ack(self.cum_atoms, w.ack_cum, self.lot)?;
        Ok(())
    }

    /// Total fee in pips for `base_in` at `(block_number, tip_wei)`, enforcing word validity,
    /// epoch match, side pause, expiry, age cliff/slope, and the 50% fee ceiling.
    pub(super) fn total_fee_pips(
        &self,
        w: &QuoteWord,
        base_in: bool,
        block_number: u64,
        tip_wei: U256,
    ) -> Result<u32, SimulationError> {
        if w.reserved != 0 || (w.flags & 0xFC) != 0 {
            return Err(invalid("invalid quote word"));
        }
        if w.ref_epoch != self.ref_epoch {
            return Err(invalid(format!(
                "stale refEpoch {} (pair epoch {})",
                w.ref_epoch, self.ref_epoch
            )));
        }
        let paused_flag = if base_in { FLAG_BID_PAUSED } else { FLAG_ASK_PAUSED };
        if (w.flags & paused_flag) != 0 {
            return Err(invalid("quote side is paused"));
        }
        let age = block_age(block_number, w.block_stamp);
        if age > u32::from(self.max_age_blocks) {
            return Err(invalid(format!("quote expired (age {age} > max {})", self.max_age_blocks)));
        }
        let eff_cliff = u32::from(w.cliff.max(self.min_cliff_blocks));
        let mut total = u64::from(if base_in { w.bid_fee } else { w.ask_fee });
        if age >= eff_cliff {
            total += u64::from(self.age_step_pips) +
                u64::from(age - eff_cliff) * u64::from(self.age_slope_pips_per_block);
        }
        total += u64::from(self.protocol_fee_pips);
        total += u64::from(self.caller_surcharge_pips);
        total += priority_fee_pips(
            tip_wei,
            self.priority_tip_floor_mwei,
            self.priority_pips_per_mwei,
            self.priority_cap_pips,
        );
        if total >= u64::from(MAX_TOTAL_FEE_PIPS) {
            return Err(invalid(format!("total fee {total} pips exceeds ceiling")));
        }
        u32::try_from(total).map_err(|e| invalid(format!("total fee overflow: {e}")))
    }

    /// Exact `PropVault.quoteAt` / `PropVault._fill` + `_commit` transition.
    pub(super) fn quote(
        &self,
        direction: SwapDirection,
        amount_in: U256,
        block_number: u64,
        tip_wei: U256,
    ) -> Result<(VaultQuote, VaultPairState), SimulationError> {
        if self.pricer != BASE_DEPLOYMENT.kinked_curve_pricer ||
            self.pricer_version != KINKED_CURVE_PRICER_VERSION
        {
            return Err(invalid(format!(
                "unsupported pricer {} v{}",
                self.pricer, self.pricer_version
            )));
        }
        if amount_in.is_zero() || amount_in > U256::from(u128::MAX) {
            return Err(invalid("input amount outside (0, uint128::MAX]"));
        }
        if self.word.is_zero() {
            return Err(invalid("no quote word posted"));
        }
        let w = unpack_word(self.word);
        let base_in = matches!(direction, SwapDirection::BaseToQuote);
        let total_fee_pips = self.total_fee_pips(&w, base_in, block_number, tip_wei)?;
        let curve = CurveV2::from_word(self.ref_sqrt_x96, self.band_ppm, self.offset_step_ppb, &w)?;
        let start = net_atoms_from_ack(self.cum_atoms, w.ack_cum, self.lot)?;
        let proto = u32::from(self.protocol_fee_pips);

        let res = if base_in {
            curve.sell_base(start, amount_in, total_fee_pips, proto)?
        } else {
            curve.buy_base(start, amount_in, total_fee_pips, proto)?
        };
        if res.amount_out.is_zero() {
            return Err(invalid("input below curve atomic precision (zero output)"));
        }

        let proto_u128 = u128::try_from(res.proto_fee)
            .map_err(|e| invalid(format!("protocol fee overflows uint128: {e}")))?;
        let new_owed = self
            .protocol_fees_owed
            .checked_add(proto_u128)
            .ok_or_else(|| invalid("protocolFeesOwed overflow"))?;

        let mut next = self.clone();
        if base_in {
            if res.amount_out > self.quote_bucket_avail {
                return Err(invalid(format!(
                    "output {} exceeds quote outflow bucket {}",
                    res.amount_out, self.quote_bucket_avail
                )));
            }
            let total_debit = res
                .amount_out
                .checked_add(res.proto_fee)
                .ok_or_else(|| invalid("quote debit overflow"))?;
            if total_debit > self.free_quote {
                return Err(invalid(format!(
                    "debit {total_debit} exceeds vault free quote balance {}",
                    self.free_quote
                )));
            }
            let new_cum_i256 = I256::try_from(self.cum_atoms)
                .map_err(|e| invalid(format!("cumAtoms: {e}")))?
                .checked_sub(
                    I256::try_from(amount_in).map_err(|e| invalid(format!("amountIn: {e}")))?,
                )
                .ok_or_else(|| invalid("cumAtoms underflow"))?;
            let new_cum = i128::try_from(new_cum_i256)
                .map_err(|e| invalid(format!("new cumAtoms overflows int128: {e}")))?;
            let new_free_base = self
                .free_base
                .checked_add(amount_in)
                .ok_or_else(|| invalid("base balance overflow"))?;
            next.cum_atoms = new_cum;
            next.quote_bucket_avail -= res.amount_out;
            next.free_quote -= total_debit;
            next.protocol_fees_owed = new_owed;
            next.free_base = new_free_base;
        } else {
            if res.amount_out > self.base_bucket_avail {
                return Err(invalid(format!(
                    "output {} exceeds base outflow bucket {}",
                    res.amount_out, self.base_bucket_avail
                )));
            }
            if res.amount_out > self.free_base {
                return Err(invalid(format!(
                    "output {} exceeds vault free base balance {}",
                    res.amount_out, self.free_base
                )));
            }
            let new_cum_i256 = I256::try_from(self.cum_atoms)
                .map_err(|e| invalid(format!("cumAtoms: {e}")))?
                .checked_add(
                    I256::try_from(res.amount_out)
                        .map_err(|e| invalid(format!("amountOut: {e}")))?,
                )
                .ok_or_else(|| invalid("cumAtoms overflow"))?;
            let new_cum = i128::try_from(new_cum_i256)
                .map_err(|e| invalid(format!("new cumAtoms overflows int128: {e}")))?;
            // Ensure total quote token balance (free + owed + amount_in) stays within uint256.
            let total_quote_before = self
                .free_quote
                .checked_add(U256::from(self.protocol_fees_owed))
                .ok_or_else(|| invalid("quote balance overflow"))?;
            if total_quote_before
                .checked_add(amount_in)
                .is_none()
            {
                return Err(invalid("quote balance overflow"));
            }
            let net_free_delta = amount_in
                .checked_sub(res.proto_fee)
                .ok_or_else(|| invalid("protocol fee exceeds input"))?;
            next.cum_atoms = new_cum;
            next.base_bucket_avail -= res.amount_out;
            next.free_base -= res.amount_out;
            next.protocol_fees_owed = new_owed;
            next.free_quote += net_free_delta;
        }

        let crossed_kink = curve.segment_of(start) != curve.segment_of(res.end);
        Ok((
            VaultQuote { amount_out: res.amount_out, total_fee: res.total_fee, crossed_kink },
            next,
        ))
    }

    /// Exact largest input accepted by [`Self::quote`] at `(block_number, tip_wei)`, or `0` when
    /// no positive fill fits.
    pub(super) fn max_in(
        &self,
        direction: SwapDirection,
        block_number: u64,
        tip_wei: U256,
    ) -> U256 {
        if self.pricer != BASE_DEPLOYMENT.kinked_curve_pricer ||
            self.pricer_version != KINKED_CURVE_PRICER_VERSION ||
            self.word.is_zero()
        {
            return U256::ZERO;
        }
        let w = unpack_word(self.word);
        let base_in = matches!(direction, SwapDirection::BaseToQuote);
        let Ok(total_fee_pips) = self.total_fee_pips(&w, base_in, block_number, tip_wei) else {
            return U256::ZERO;
        };
        let Ok(curve) =
            CurveV2::from_word(self.ref_sqrt_x96, self.band_ppm, self.offset_step_ppb, &w)
        else {
            return U256::ZERO;
        };
        let Ok(start) = net_atoms_from_ack(self.cum_atoms, w.ack_cum, self.lot) else {
            return U256::ZERO;
        };
        let proto = u32::from(self.protocol_fee_pips);

        let mut mx = if base_in {
            let Ok(curve_mx) = curve.max_in_sell(
                start,
                self.quote_bucket_avail,
                self.free_quote,
                total_fee_pips,
                proto,
            ) else {
                return U256::ZERO;
            };
            let cum_room = U256::from(self.cum_atoms.abs_diff(i128::MIN));
            let base_room = U256::MAX - self.free_base;
            curve_mx.min(cum_room).min(base_room)
        } else {
            let cum_room = U256::from(i128::MAX.abs_diff(self.cum_atoms));
            let avail_base = self
                .base_bucket_avail
                .min(self.free_base)
                .min(cum_room);
            let Ok(curve_mx) = curve.max_in_buy(start, avail_base, total_fee_pips, proto) else {
                return U256::ZERO;
            };
            let Some(quote_bal) = self
                .free_quote
                .checked_add(U256::from(self.protocol_fees_owed))
            else {
                return U256::ZERO;
            };
            let quote_room = U256::MAX - quote_bal;
            curve_mx.min(quote_room)
        };

        if mx.is_zero() {
            return U256::ZERO;
        }
        // Check full vault accounting (including protocolFeesOwed u128 bound); if that bound ever
        // bites, narrow by binary search over [0, mx].
        if self
            .quote(direction, mx, block_number, tip_wei)
            .is_ok()
        {
            return mx;
        }
        let mut lo = U256::ZERO;
        let mut hi = mx - U256::from(1u8);
        while lo < hi {
            let mid = lo + (hi - lo).div_ceil(U256::from(2u8));
            if self
                .quote(direction, mid, block_number, tip_wei)
                .is_ok()
            {
                lo = mid;
            } else {
                hi = mid - U256::from(1u8);
            }
        }
        mx = lo;
        if mx.is_zero() ||
            self.quote(direction, mx, block_number, tip_wei)
                .is_err()
        {
            U256::ZERO
        } else {
            mx
        }
    }

    /// Marginal output per input unit at `start`, decimal-adjusted and fee-included, when this
    /// vault can fill `direction`.
    fn marginal_price(
        &self,
        direction: SwapDirection,
        base_token: &Token,
        quote_token: &Token,
        block_number: u64,
    ) -> Option<f64> {
        if self
            .max_in(direction, block_number, U256::ZERO)
            .is_zero()
        {
            return None;
        }
        let w = unpack_word(self.word);
        let base_in = matches!(direction, SwapDirection::BaseToQuote);
        let total_fee_pips = self
            .total_fee_pips(&w, base_in, block_number, U256::ZERO)
            .ok()?;
        let curve =
            CurveV2::from_word(self.ref_sqrt_x96, self.band_ppm, self.offset_step_ppb, &w).ok()?;
        let start = net_atoms_from_ack(self.cum_atoms, w.ack_cum, self.lot).ok()?;
        let sqrt_q96 = curve.price(start).ok()?;
        let p_atomic = sqrt_q96_to_atomic_price(sqrt_q96);
        if !p_atomic.is_finite() || p_atomic <= 0.0 {
            return None;
        }
        let kept = f64::from(FEE_DENOMINATOR - total_fee_pips) / f64::from(FEE_DENOMINATOR);
        let rate = match direction {
            SwapDirection::BaseToQuote => {
                let scale =
                    10f64.powf(f64::from(base_token.decimals) - f64::from(quote_token.decimals));
                p_atomic * kept * scale
            }
            SwapDirection::QuoteToBase => {
                let scale =
                    10f64.powf(f64::from(quote_token.decimals) - f64::from(base_token.decimals));
                (kept / p_atomic) * scale
            }
        };
        (rate.is_finite() && rate > 0.0).then_some(rate)
    }

    /// Outflow-capped custody of this vault valued in USD (quote token is USDC).
    pub(super) fn tvl_usd(&self, base_token: &Token, quote_token: &Token) -> f64 {
        let sqrt_q96 = unpack_word(self.word);
        let spot_sqrt =
            CurveV2::from_word(self.ref_sqrt_x96, self.band_ppm, self.offset_step_ppb, &sqrt_q96)
                .ok()
                .and_then(|curve| {
                    let start =
                        net_atoms_from_ack(self.cum_atoms, sqrt_q96.ack_cum, self.lot).ok()?;
                    curve
                        .price(start)
                        .ok()
                        .or(Some(curve.center))
                })
                .unwrap_or(self.ref_sqrt_x96);
        let base_price_usd = sqrt_q96_to_atomic_price(spot_sqrt) *
            10f64.powf(f64::from(base_token.decimals) - f64::from(quote_token.decimals));
        let avail_base = self
            .free_base
            .min(self.base_bucket_avail);
        let avail_quote = self
            .free_quote
            .min(self.quote_bucket_avail);
        sim::to_human(&u256_to_biguint(avail_quote), quote_token.decimals) +
            sim::to_human(&u256_to_biguint(avail_base), base_token.decimals) * base_price_usd
    }

    /// Smallest effective total fee (pips) across whichever sides of this vault can currently fill.
    fn min_active_fee_pips(&self, block_number: u64) -> Option<u32> {
        if self.word.is_zero() {
            return None;
        }
        let w = unpack_word(self.word);
        let mut best: Option<u32> = None;
        for (direction, base_in) in
            [(SwapDirection::BaseToQuote, true), (SwapDirection::QuoteToBase, false)]
        {
            if !self
                .max_in(direction, block_number, U256::ZERO)
                .is_zero()
            {
                if let Ok(fee) = self.total_fee_pips(&w, base_in, block_number, U256::ZERO) {
                    best = Some(best.map_or(fee, |cur| cur.min(fee)));
                }
            }
        }
        best
    }
}

/// One BaiBai v2.2 pair as `BaibaiRouterV2` holds it at the snapshot block: the approved
/// `PropVault`s registered for `base_token` (in registration order, up to 4).
///
/// Prices exact-input swaps wei for wei as `Entrypoint.quoteFor(base, tokenIn, amountIn, taker)`
/// does at that block (selecting the vault with the strictly greatest output, lowest registration
/// index on ties). Does not price the optional priority-fee surcharge above each vault's
/// `priorityTipFloorMwei`: see the module docs.
#[derive(Clone, derive_more::Debug, PartialEq, Serialize, Deserialize)]
#[serde(try_from = "UncheckedBaibaiState")]
pub struct BaibaiState {
    pub(super) base_token: Token,
    pub(super) quote_token: Token,
    pub(super) block_number: u64,
    #[debug("{} vault(s)", vaults.len())]
    pub(super) vaults: Vec<VaultPairState>,
}

/// A [`BaibaiState`] as deserialized before [`BaibaiState::validated`] checks it.
#[derive(Deserialize)]
struct UncheckedBaibaiState {
    base_token: Token,
    quote_token: Token,
    block_number: u64,
    vaults: Vec<VaultPairState>,
}

impl TryFrom<UncheckedBaibaiState> for BaibaiState {
    type Error = SimulationError;

    fn try_from(state: UncheckedBaibaiState) -> Result<Self, SimulationError> {
        let UncheckedBaibaiState { base_token, quote_token, block_number, vaults } = state;
        BaibaiState { base_token, quote_token, block_number, vaults }.validated()
    }
}

impl BaibaiState {
    /// Fails if no vaults are present, more than [`MAX_VAULTS_PER_BASE`] vaults are present, or
    /// any vault holds an unsupported pricer or malformed/expired quote state.
    pub(super) fn validated(self) -> Result<Self, SimulationError> {
        if self.vaults.is_empty() || self.vaults.len() > MAX_VAULTS_PER_BASE {
            return Err(invalid(format!(
                "invalid vault count {} (expected 1..={MAX_VAULTS_PER_BASE})",
                self.vaults.len()
            )));
        }
        for vault in &self.vaults {
            vault.validated(self.block_number)?;
        }
        Ok(self)
    }

    /// Outflow-capped custody across all vaults of this pair, valued in USD.
    pub(super) fn tvl_usd(&self) -> f64 {
        self.vaults
            .iter()
            .map(|v| v.tvl_usd(&self.base_token, &self.quote_token))
            .sum()
    }

    /// Evaluates best-of-N across `self.vaults` at an explicit `(block_number, tip_wei)`, returning
    /// `(winning_vault_index, quote, updated_winning_vault)`.
    #[cfg(test)]
    pub(super) fn quote_at(
        &self,
        amount_in: U256,
        token_in: &Token,
        token_out: &Token,
        block_number: u64,
        tip_wei: U256,
    ) -> Result<(usize, VaultQuote, VaultPairState), SimulationError> {
        let direction = SwapDirection::require(
            &self.base_token,
            &self.quote_token,
            &token_in.address,
            &token_out.address,
        )?;
        self.best_vault_quote(direction, amount_in, block_number, tip_wei)
    }

    fn best_vault_quote(
        &self,
        direction: SwapDirection,
        amount_in: U256,
        block_number: u64,
        tip_wei: U256,
    ) -> Result<(usize, VaultQuote, VaultPairState), SimulationError> {
        let mut best: Option<(usize, VaultQuote, VaultPairState)> = None;
        let mut last_err: Option<SimulationError> = None;
        for (idx, vault) in self.vaults.iter().enumerate() {
            match vault.quote(direction, amount_in, block_number, tip_wei) {
                Ok((quote, next_vault)) => {
                    // Strict `>` keeps the lower registration index on ties (`BaibaiRouterV2`).
                    if best
                        .as_ref()
                        .is_none_or(|(_, cur, _)| quote.amount_out > cur.amount_out)
                    {
                        best = Some((idx, quote, next_vault));
                    }
                }
                Err(err) => last_err = Some(err),
            }
        }
        best.ok_or_else(|| last_err.unwrap_or_else(|| invalid("no vault could quote")))
    }

    fn gas(&self, vault_idx: usize, direction: SwapDirection, crossed_kink: bool) -> u64 {
        let vault = &self.vaults[vault_idx];
        let mut total = BASE_SWAP_GAS;
        if crossed_kink {
            total += KINK_CROSSING_GAS;
        }
        if vault.has_b20 {
            total += match direction {
                SwapDirection::BaseToQuote => B20_SELL_GAS,
                SwapDirection::QuoteToBase => B20_BUY_GAS,
            };
        } else if let Some((_, selling, buying)) = BASE_TRANSFER_GAS
            .iter()
            .find(|(base, _, _)| self.base_token.address.as_ref() == base.as_slice())
        {
            total += match direction {
                SwapDirection::BaseToQuote => *selling,
                SwapDirection::QuoteToBase => *buying,
            };
        }
        if self.vaults.len() > 1 {
            total +=
                MULTI_VAULT_BASE_GAS + MULTI_VAULT_PER_EXTRA_GAS * (self.vaults.len() as u64 - 1);
        }
        total
    }

    fn sells(&self, direction: SwapDirection) -> bool {
        self.vaults.iter().any(|vault| {
            !vault
                .max_in(direction, self.block_number, U256::ZERO)
                .is_zero()
        })
    }
}

impl PairState for BaibaiState {
    fn base_token(&self) -> &Token {
        &self.base_token
    }

    fn quote_token(&self) -> &Token {
        &self.quote_token
    }

    fn directions(&self) -> Vec<(Bytes, Bytes)> {
        sim::directions(
            &self.base_token,
            &self.quote_token,
            self.sells(SwapDirection::BaseToQuote),
            self.sells(SwapDirection::QuoteToBase),
        )
    }
}

#[typetag::serde]
impl ProtocolSim for BaibaiState {
    /// Minimum effective total fee ratio (`total_fee_pips / 1e6`) across the pair's active vault
    /// sides at the snapshot block (side fee + age fee + protocol fee + caller surcharge). Returns
    /// `0.0` when no side is active.
    fn fee(&self) -> f64 {
        let min_pips = self
            .vaults
            .iter()
            .filter_map(|v| v.min_active_fee_pips(self.block_number))
            .min()
            .unwrap_or(0);
        f64::from(min_pips) / f64::from(FEE_DENOMINATOR)
    }

    /// Best marginal rate of selling `base` for `quote` across all vaults, fee included.
    fn spot_price(&self, base: &Token, quote: &Token) -> Result<f64, SimulationError> {
        let direction = SwapDirection::require(
            &self.base_token,
            &self.quote_token,
            &base.address,
            &quote.address,
        )?;
        self.vaults
            .iter()
            .filter_map(|v| {
                v.marginal_price(direction, &self.base_token, &self.quote_token, self.block_number)
            })
            .fold(None, |best: Option<f64>, rate| Some(best.map_or(rate, |b| b.max(rate))))
            .ok_or_else(|| invalid("no marginal liquidity"))
    }

    fn get_amount_out(
        &self,
        amount_in: BigUint,
        token_in: &Token,
        token_out: &Token,
    ) -> Result<GetAmountOutResult, SimulationError> {
        sim::require_positive_amount(&amount_in)?;
        let direction = SwapDirection::require(
            &self.base_token,
            &self.quote_token,
            &token_in.address,
            &token_out.address,
        )?;
        let input = biguint_to_uint(&amount_in)?;
        let (winner_idx, quote, next_vault) =
            self.best_vault_quote(direction, input, self.block_number, U256::ZERO)?;
        let mut next = self.clone();
        next.vaults[winner_idx] = next_vault;
        Ok(GetAmountOutResult::new(
            u256_to_biguint(quote.amount_out),
            BigUint::from(self.gas(winner_idx, direction, quote.crossed_kink)),
            Box::new(next),
        ))
    }

    /// Exact largest input accepted by at least one vault and its best-of-N output; `(0, 0)` when
    /// nothing can be swapped in that direction.
    fn get_limits(
        &self,
        sell_token: Bytes,
        buy_token: Bytes,
    ) -> Result<(BigUint, BigUint), SimulationError> {
        let direction =
            SwapDirection::require(&self.base_token, &self.quote_token, &sell_token, &buy_token)?;
        let max_in = self
            .vaults
            .iter()
            .map(|v| v.max_in(direction, self.block_number, U256::ZERO))
            .max()
            .unwrap_or(U256::ZERO);
        if max_in.is_zero() {
            return Ok((BigUint::ZERO, BigUint::ZERO));
        }
        let (_, quote, _) =
            self.best_vault_quote(direction, max_in, self.block_number, U256::ZERO)?;
        Ok((u256_to_biguint(max_in), u256_to_biguint(quote.amount_out)))
    }

    fn delta_transition(
        &mut self,
        _delta: ProtocolStateDelta,
        _tokens: &HashMap<Bytes, Token>,
        _balances: &Balances,
    ) -> Result<(), TransitionError> {
        Err(TransitionError::DecodeError(
            "BaiBai state is read whole every poll and does not take deltas".into(),
        ))
    }

    fn query_pool_swap(&self, params: &QueryPoolSwapParams) -> Result<PoolSwap, SimulationError> {
        crate::evm::query_pool_swap::query_pool_swap(self, params)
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
}

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::*;
    use crate::{
        evm::protocol::u256_num::biguint_to_uint,
        pamm::protocols::baibai::{
            math::{FLAG_ASK_PAUSED, FLAG_BID_PAUSED},
            test_support::{fixture, fixtures, nvdac_state, state, token, weth_state},
            BASE_DEPLOYMENT,
        },
    };

    fn quote() -> Token {
        token(BASE_DEPLOYMENT.quote)
    }

    /// Every recorded `Entrypoint.quoteFor` across both live Base mainnet fixtures (WETH on
    /// MajorsVault and NVDAc on StocksVault, both directions, dust, inner, across the kink,
    /// exact `maxIn`, `maxIn + 1`, and over-limit inputs) matches wei for wei.
    #[test]
    fn quotes_match_the_entrypoint_wei_for_wei() {
        let mut priced = 0usize;
        let mut refused = 0usize;
        let mut crossed_kink_cases = 0usize;
        for fixture in fixtures() {
            for pair in &fixture.pairs {
                let Some(state) = state(&fixture, pair) else {
                    // Inactive/unquoted pairs must have returned zero for every recorded case.
                    for case in &pair.cases {
                        assert_eq!(case.amount_out, U256::ZERO, "{pair:?}: {case:?}");
                    }
                    continue;
                };
                for case in &pair.cases {
                    let (token_in, token_out) = if case.sell_base {
                        (state.base_token.clone(), quote())
                    } else {
                        (quote(), state.base_token.clone())
                    };
                    match state.quote_at(
                        case.amount_in,
                        &token_in,
                        &token_out,
                        fixture.block,
                        U256::ZERO,
                    ) {
                        Ok((_, q, _)) => {
                            assert_eq!(q.amount_out, case.amount_out, "{pair:?}: {case:?}");
                            assert_eq!(q.total_fee, case.fee, "{pair:?}: {case:?}");
                            if q.crossed_kink {
                                crossed_kink_cases += 1;
                            }
                            // Verify `ProtocolSim::get_amount_out` returns the exact same amount.
                            let sim = state
                                .get_amount_out(
                                    u256_to_biguint(case.amount_in),
                                    &token_in,
                                    &token_out,
                                )
                                .unwrap();
                            assert_eq!(sim.amount, u256_to_biguint(case.amount_out));
                            priced += 1;
                        }
                        Err(error) => {
                            assert_eq!(case.amount_out, U256::ZERO, "{case:?}: {error}");
                            assert!(state
                                .get_amount_out(
                                    u256_to_biguint(case.amount_in),
                                    &token_in,
                                    &token_out,
                                )
                                .is_err());
                            refused += 1;
                        }
                    }
                }
            }
        }
        assert!(priced >= 80, "expected >= 80 fillable recorded cases, got {priced}");
        assert!(refused >= 20, "expected >= 20 refused recorded cases, got {refused}");
        assert!(
            crossed_kink_cases >= 10,
            "expected >= 10 kink-crossing cases, got {crossed_kink_cases}"
        );
    }

    /// Every recorded `PropVault.quoteAt` across the age cliff (`eff_cliff - 1`, `eff_cliff`,
    /// `eff_cliff + 3`, `max_age_blocks`, `max_age_blocks + 1`) and priority tip schedule matches
    /// wei for wei (both output and fee).
    #[test]
    fn quote_at_matches_age_cliff_expiry_and_priority_tip_wei_for_wei() {
        let mut priced = 0usize;
        let mut expired = 0usize;
        for fixture in fixtures() {
            for pair in &fixture.pairs {
                let Some(state) = state(&fixture, pair) else {
                    continue;
                };
                for case in &pair.quote_at_cases {
                    let (token_in, token_out) = if case.sell_base {
                        (state.base_token.clone(), quote())
                    } else {
                        (quote(), state.base_token.clone())
                    };
                    match state.quote_at(
                        case.amount_in,
                        &token_in,
                        &token_out,
                        case.block_number,
                        case.tip_wei,
                    ) {
                        Ok((_, q, _)) => {
                            assert_eq!(q.amount_out, case.amount_out, "{case:?}");
                            assert_eq!(q.total_fee, case.fee, "{case:?}");
                            priced += 1;
                        }
                        Err(error) => {
                            assert_eq!(case.amount_out, U256::ZERO, "{case:?}: {error}");
                            expired += 1;
                        }
                    }
                }
            }
        }
        assert!(priced >= 40, "expected >= 40 fillable quoteAt cases, got {priced}");
        assert!(expired >= 6, "expected >= 6 expired quoteAt cases, got {expired}");
    }

    /// `get_limits` matches on-chain `PropVault.maxIn` to the wei for every recorded live pair,
    /// is fillable at its stated output, and rejects `max_in + 1`.
    #[test]
    fn get_limits_matches_on_chain_max_in_and_is_tight() {
        for fixture in fixtures() {
            for pair in &fixture.pairs {
                let Some(state) = state(&fixture, pair) else {
                    continue;
                };
                let v = &pair.vaults[0];
                for (sell_base, expected_max_in) in [(true, v.max_in_sell), (false, v.max_in_buy)] {
                    let (token_in, token_out) = if sell_base {
                        (state.base_token.clone(), quote())
                    } else {
                        (quote(), state.base_token.clone())
                    };
                    let (max_in, max_out) = state
                        .get_limits(token_in.address.clone(), token_out.address.clone())
                        .unwrap();
                    assert_eq!(
                        biguint_to_uint(&max_in).unwrap(),
                        expected_max_in,
                        "maxIn mismatch for {} sell_base={sell_base} at block {}",
                        pair.symbol,
                        fixture.block
                    );
                    let at_limit = state
                        .get_amount_out(max_in.clone(), &token_in, &token_out)
                        .unwrap();
                    assert_eq!(at_limit.amount, max_out);
                    assert!(state
                        .get_amount_out(max_in + 1u32, &token_in, &token_out)
                        .is_err());
                }
            }
        }
    }

    /// Tight limits also hold when custody, outflow buckets, protocol fees or caller surcharges
    /// bind tighter than the curve.
    #[rstest]
    #[case::half_free_balances(|v: &mut VaultPairState| {
        v.free_base /= U256::from(2u8);
        v.free_quote /= U256::from(2u8);
    })]
    #[case::tight_buckets(|v: &mut VaultPairState| {
        v.base_bucket_avail = U256::from(500_000_000_000_000_000u64);
        v.quote_bucket_avail = U256::from(1_000_000_000u64);
    })]
    #[case::with_protocol_fee_and_surcharge(|v: &mut VaultPairState| {
        v.protocol_fee_pips = 500;
        v.caller_surcharge_pips = 1_000;
        v.free_quote = U256::from(5_000_000_000u64);
    })]
    fn limits_remain_tight_under_vault_constraints(#[case] mutate: fn(&mut VaultPairState)) {
        let mut state = weth_state();
        mutate(&mut state.vaults[0]);
        let state = state.validated().unwrap();
        for (token_in, token_out) in
            [(state.base_token.clone(), quote()), (quote(), state.base_token.clone())]
        {
            let (max_in, max_out) = state
                .get_limits(token_in.address.clone(), token_out.address.clone())
                .unwrap();
            assert!(max_in > BigUint::ZERO);
            let at_limit = state
                .get_amount_out(max_in.clone(), &token_in, &token_out)
                .unwrap();
            assert_eq!(at_limit.amount, max_out);
            assert!(state
                .get_amount_out(max_in + 1u32, &token_in, &token_out)
                .is_err());
        }
    }

    /// Executing a swap updates `cum_atoms`, outflow buckets, free balances, and protocol fees
    /// owed on the winning vault, so a subsequent swap in the same direction walks further along
    /// the curve and receives no more per unit.
    #[test]
    fn a_swap_advances_cum_atoms_and_updates_vault_balances() {
        let mut state = weth_state();
        state.vaults[0].protocol_fee_pips = 100;
        let weth = state.base_token.clone();
        let amount = BigUint::from(10u64).pow(18);

        let first = state
            .get_amount_out(amount.clone(), &weth, &quote())
            .unwrap();
        let next = first
            .new_state
            .as_any()
            .downcast_ref::<BaibaiState>()
            .unwrap();

        let before = &state.vaults[0];
        let after = &next.vaults[0];
        assert_eq!(after.cum_atoms, before.cum_atoms - 10i128.pow(18));
        assert_eq!(
            after.quote_bucket_avail,
            before.quote_bucket_avail - biguint_to_uint(&first.amount).unwrap()
        );
        assert!(after.protocol_fees_owed > before.protocol_fees_owed);
        assert_eq!(
            after.free_quote,
            before.free_quote -
                biguint_to_uint(&first.amount).unwrap() -
                U256::from(after.protocol_fees_owed - before.protocol_fees_owed)
        );
        assert_eq!(after.free_base, before.free_base + U256::from(10u128.pow(18)));

        let second = next
            .get_amount_out(amount, &weth, &quote())
            .unwrap();
        assert!(second.amount <= first.amount);
    }

    /// Best-of-N vault selection picks the vault returning strictly more output, breaks ties in
    /// favor of the lower registration index, falls through when one vault cannot fill a large
    /// trade, and updates only the winning vault's state.
    #[test]
    fn best_of_n_picks_highest_output_and_falls_through_on_capacity() {
        let base_state = weth_state();
        let mut v0 = base_state.vaults[0].clone();
        let mut v1 = base_state.vaults[0].clone();
        v1.vault = Address::repeat_byte(0x22);
        // Vault 0 has a higher surcharge (worse price) but deeper bucket; vault 1 has 0 surcharge
        // (better price) but a small quote bucket.
        v0.caller_surcharge_pips = 500;
        v1.caller_surcharge_pips = 0;
        v1.quote_bucket_avail = U256::from(2_000_000_000u64); // 2,000 USDC

        let multi = BaibaiState {
            base_token: base_state.base_token.clone(),
            quote_token: base_state.quote_token.clone(),
            block_number: base_state.block_number,
            vaults: vec![v0.clone(), v1.clone()],
        }
        .validated()
        .unwrap();

        let weth = multi.base_token.clone();
        // Small sell (0.5 WETH < 2,000 USDC): vault 1 wins with better price.
        let small = BigUint::from(5u64) * BigUint::from(10u64).pow(17);
        let small_res = multi
            .get_amount_out(small.clone(), &weth, &quote())
            .unwrap();
        let v1_only = v1
            .quote(
                SwapDirection::BaseToQuote,
                biguint_to_uint(&small).unwrap(),
                multi.block_number,
                U256::ZERO,
            )
            .unwrap()
            .0;
        assert_eq!(small_res.amount, u256_to_biguint(v1_only.amount_out));
        let next_small = small_res
            .new_state
            .as_any()
            .downcast_ref::<BaibaiState>()
            .unwrap();
        assert_eq!(next_small.vaults[0].cum_atoms, v0.cum_atoms);
        assert_ne!(next_small.vaults[1].cum_atoms, v1.cum_atoms);

        // Large sell (5 WETH > 2,000 USDC): vault 1 exceeds bucket, falls through to vault 0.
        let large = BigUint::from(5u64) * BigUint::from(10u64).pow(18);
        let large_res = multi
            .get_amount_out(large.clone(), &weth, &quote())
            .unwrap();
        let v0_only = v0
            .quote(
                SwapDirection::BaseToQuote,
                biguint_to_uint(&large).unwrap(),
                multi.block_number,
                U256::ZERO,
            )
            .unwrap()
            .0;
        assert_eq!(large_res.amount, u256_to_biguint(v0_only.amount_out));
        let next_large = large_res
            .new_state
            .as_any()
            .downcast_ref::<BaibaiState>()
            .unwrap();
        assert_ne!(next_large.vaults[0].cum_atoms, v0.cum_atoms);
        assert_eq!(next_large.vaults[1].cum_atoms, v1.cum_atoms);

        // Tie-breaking: identical vaults route to vault 0 (lowest registration index).
        let mut tie_v1 = base_state.vaults[0].clone();
        tie_v1.vault = Address::repeat_byte(0x33);
        let tied = BaibaiState {
            vaults: vec![base_state.vaults[0].clone(), tie_v1],
            ..base_state.clone()
        }
        .validated()
        .unwrap();
        let tie_res = tied
            .get_amount_out(small, &weth, &quote())
            .unwrap();
        let next_tied = tie_res
            .new_state
            .as_any()
            .downcast_ref::<BaibaiState>()
            .unwrap();
        assert_ne!(next_tied.vaults[0].cum_atoms, tied.vaults[0].cum_atoms);
        assert_eq!(next_tied.vaults[1].cum_atoms, tied.vaults[1].cum_atoms);
    }

    /// Gas reflects single vs multi-vault, kink crossings, and B20 overhead.
    #[test]
    fn gas_accounts_for_kink_b20_and_multi_vault() {
        let weth = weth_state();
        let inner = weth
            .get_amount_out(BigUint::from(10u64).pow(18), &weth.base_token, &quote())
            .unwrap();
        let across_kink = weth
            .get_amount_out(
                BigUint::from(10u64) * BigUint::from(10u64).pow(18),
                &weth.base_token,
                &quote(),
            )
            .unwrap();
        assert_eq!(inner.gas, BigUint::from(BASE_SWAP_GAS));
        assert_eq!(across_kink.gas, BigUint::from(BASE_SWAP_GAS + KINK_CROSSING_GAS));

        let nvdac = nvdac_state();
        let nvdac_sell = nvdac
            .get_amount_out(BigUint::from(10u64).pow(8), &nvdac.base_token, &quote())
            .unwrap();
        let nvdac_buy = nvdac
            .get_amount_out(BigUint::from(100_000_000u64), &quote(), &nvdac.base_token)
            .unwrap();
        assert_eq!(nvdac_sell.gas, BigUint::from(BASE_SWAP_GAS + B20_SELL_GAS));
        assert_eq!(nvdac_buy.gas, BigUint::from(BASE_SWAP_GAS + B20_BUY_GAS));
    }

    /// Selling base pays the bid, buying it costs the ask: the two spot prices bracket the curve
    /// price on both WETH (18 dec) and NVDAc (8 dec).
    #[test]
    fn spot_prices_bracket_the_curve_price() {
        for state in [weth_state(), nvdac_state()] {
            let base = state.base_token.clone();
            let bid = state
                .spot_price(&base, &quote())
                .unwrap();
            let ask = 1.0 /
                state
                    .spot_price(&quote(), &base)
                    .unwrap();
            assert!(bid < ask, "{} bid {bid} >= ask {ask}", base.symbol);
            assert!(
                (ask - bid) / bid < 0.01,
                "{} spread too wide: bid {bid} ask {ask}",
                base.symbol
            );
        }
    }

    /// A one-sided pause advertises only the open direction.
    #[test]
    fn paused_side_is_excluded_from_directions_and_quotes() {
        let mut state = weth_state();
        state.vaults[0].word |= U256::from(FLAG_BID_PAUSED) << 32;
        let state = state.validated().unwrap();

        assert_eq!(state.directions(), vec![(quote().address, state.base_token.address.clone())]);
        assert!(state
            .get_amount_out(BigUint::from(10u64).pow(17), &state.base_token, &quote())
            .is_err());
        assert!(state
            .get_amount_out(BigUint::from(1_000_000_000u64), &quote(), &state.base_token)
            .is_ok());

        let mut both_paused = weth_state();
        both_paused.vaults[0].word |= U256::from(FLAG_ASK_PAUSED | FLAG_BID_PAUSED) << 32;
        assert!(both_paused.directions().is_empty());
    }

    #[test]
    fn an_empty_custody_trades_neither_way() {
        let mut state = weth_state();
        state.vaults[0].free_base = U256::ZERO;
        state.vaults[0].free_quote = U256::ZERO;

        assert!(state.directions().is_empty());
        assert_eq!(
            state
                .get_limits(state.base_token.address.clone(), quote().address)
                .unwrap(),
            (BigUint::ZERO, BigUint::ZERO)
        );
        assert!(state
            .spot_price(&state.base_token, &quote())
            .is_err());
    }

    #[rstest]
    #[case::zero_amount(0u64, true)]
    #[case::unrelated_tokens(1_000u64, false)]
    fn invalid_requests_are_refused(#[case] amount: u64, #[case] own_tokens: bool) {
        let state = weth_state();
        let token_in =
            if own_tokens { state.base_token.clone() } else { token(Address::repeat_byte(0x11)) };

        let error = state
            .get_amount_out(BigUint::from(amount), &token_in, &quote())
            .unwrap_err();

        assert!(matches!(error, SimulationError::InvalidInput(..)), "{error}");
    }

    #[rstest]
    #[case::unknown_pricer(|s: &mut BaibaiState| s.vaults[0].pricer = Address::repeat_byte(0x99))]
    #[case::unknown_pricer_version(|s: &mut BaibaiState| s.vaults[0].pricer_version = 2)]
    #[case::zero_lot(|s: &mut BaibaiState| s.vaults[0].lot = 0)]
    #[case::zero_word(|s: &mut BaibaiState| s.vaults[0].word = U256::ZERO)]
    #[case::nonzero_reserved(|s: &mut BaibaiState| s.vaults[0].word |= U256::from(1u8))]
    #[case::stale_epoch(|s: &mut BaibaiState| s.vaults[0].ref_epoch = s.vaults[0].ref_epoch.wrapping_add(1))]
    #[case::expired_quote(|s: &mut BaibaiState| s.block_number += u64::from(s.vaults[0].max_age_blocks) + 1)]
    #[case::protocol_fee_over_cap(|s: &mut BaibaiState| s.vaults[0].protocol_fee_pips = MAX_PROTOCOL_FEE_PIPS + 1)]
    #[case::surcharge_over_cap(|s: &mut BaibaiState| s.vaults[0].caller_surcharge_pips = MAX_CALLER_SURCHARGE_PIPS + 1)]
    #[case::no_vaults(|s: &mut BaibaiState| s.vaults.clear())]
    #[case::too_many_vaults(|s: &mut BaibaiState| {
        let v = s.vaults[0].clone();
        s.vaults = vec![v; MAX_VAULTS_PER_BASE + 1];
    })]
    fn malformed_states_are_rejected(#[case] corrupt: fn(&mut BaibaiState)) {
        let mut state = weth_state();
        corrupt(&mut state);

        assert!(state.validated().is_err());
    }

    #[test]
    fn a_state_round_trips_through_serde_and_rejects_corrupt_json() {
        let state: Box<dyn ProtocolSim> = Box::new(weth_state());

        let json = serde_json::to_string(&state).unwrap();
        let back: Box<dyn ProtocolSim> = serde_json::from_str(&json).unwrap();
        assert!(back.eq(state.as_ref()));

        // A deserialized state with an unsupported pricer fails closed.
        let mut raw: serde_json::Value = serde_json::from_str(&json).unwrap();
        raw["state"]["vaults"][0]["pricer_version"] = serde_json::json!(2);
        assert!(serde_json::from_value::<Box<dyn ProtocolSim>>(raw).is_err());
    }

    #[test]
    fn fee_reflects_side_fee_surcharge_and_age_cliff() {
        let f = fixture();
        let mut state = weth_state();
        // Base fixture WETH at block 64,740,000 has ask_fee = 265 pips, bid_fee = 718 pips,
        // surcharge = 0, proto = 0, age = 0 < cliff 17 -> min active fee = 265 / 1e6.
        assert_eq!(state.fee(), 265.0 / 1_000_000.0);

        state.vaults[0].caller_surcharge_pips = 50;
        assert_eq!(state.fee(), 315.0 / 1_000_000.0);

        // Moving to the age cliff (+200 pips) raises fee().
        state.block_number = f.block + 17;
        assert_eq!(state.fee(), 515.0 / 1_000_000.0);
    }
}
