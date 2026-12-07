// SPDX-License-Identifier: LicenseRef-Fynd-License-1.1
//! The pair's state: every storage field a swap reads or writes, both tokens' `balanceOf(pair)`
//! and the transient storage a swap leaves to the next one of its transaction.
//!
//! Fields are named as in Solidity and hold the storage value: a Rust integer up to 64 bits, a
//! [`U256`] past it, in two's complement when signed. A field a swap neither reads nor writes is
//! left out; so is the one slot a swap writes and none reads, a bucket below its leg's version.

use serde::{Deserialize, Serialize};

use super::{curve::Priceability, Result, Revert, U256};

/// A 20-byte account address.
pub(in crate::evm::protocol::unipool_v3) type Address = [u8; 20];

/// A token side: a `TokenStorage storage` parameter of the source, `s.token0` or `s.token1`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(in crate::evm::protocol::unipool_v3) enum Side {
    Token0,
    Token1,
}

impl Side {
    /// The side of `isToken0`.
    pub(in crate::evm::protocol::unipool_v3) fn of(is_token0: bool) -> Self {
        if is_token0 {
            Self::Token0
        } else {
            Self::Token1
        }
    }
}

/// Everything a swap reads or writes, for one pair.
#[derive(Clone, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
pub(in crate::evm::protocol::unipool_v3) struct State {
    pub(in crate::evm::protocol::unipool_v3) pair: Pair,
    /// `Storage.token0` and `Storage.token1`.
    pub(in crate::evm::protocol::unipool_v3) token: [Token; 2],
    /// The limit orders of each side: `exec[0]` holds the makers selling token0, filled by a swap
    /// that takes token0 out.
    pub(in crate::evm::protocol::unipool_v3) exec: [ExecGrid; 2],
    /// The loans of each side: `loans[0]` holds those that borrowed token0.
    pub(in crate::evm::protocol::unipool_v3) loans: [LoanGrid; 2],
    /// `Storage.flipCell`, ascending by tick.
    pub(in crate::evm::protocol::unipool_v3) cells: Vec<CellAt>,
    /// Empty in a state read from the chain.
    pub(in crate::evm::protocol::unipool_v3) tx: TxScratch,
}

impl State {
    pub(in crate::evm::protocol::unipool_v3) fn token(&self, side: Side) -> &Token {
        let [token0, token1] = &self.token;
        match side {
            Side::Token0 => token0,
            Side::Token1 => token1,
        }
    }

    pub(super) fn token_mut(&mut self, side: Side) -> &mut Token {
        self.tokens_mut(side).0
    }

    /// The side's ledger and the other one's.
    pub(super) fn tokens_mut(&mut self, side: Side) -> (&mut Token, &mut Token) {
        let [token0, token1] = &mut self.token;
        match side {
            Side::Token0 => (token0, token1),
            Side::Token1 => (token1, token0),
        }
    }

    pub(in crate::evm::protocol::unipool_v3) fn exec(&self, side: Side) -> &ExecGrid {
        let [exec0, exec1] = &self.exec;
        match side {
            Side::Token0 => exec0,
            Side::Token1 => exec1,
        }
    }

    pub(super) fn exec_mut(&mut self, side: Side) -> &mut ExecGrid {
        let [exec0, exec1] = &mut self.exec;
        match side {
            Side::Token0 => exec0,
            Side::Token1 => exec1,
        }
    }

    pub(super) fn loans(&self, side: Side) -> &LoanGrid {
        let [loans0, loans1] = &self.loans;
        match side {
            Side::Token0 => loans0,
            Side::Token1 => loans1,
        }
    }

    pub(super) fn loans_mut(&mut self, side: Side) -> &mut LoanGrid {
        let [loans0, loans1] = &mut self.loans;
        match side {
            Side::Token0 => loans0,
            Side::Token1 => loans1,
        }
    }

    /// `s.flipCell[tick]` for a writer, inserted zero when absent.
    pub(in crate::evm::protocol::unipool_v3) fn cell_mut(&mut self, tick: i32) -> &mut FlipCell {
        let cells = &mut self.cells;
        let i = cells
            .binary_search_by_key(&tick, |c| c.tick)
            .unwrap_or_else(|i| {
                cells.insert(i, CellAt { tick, ..Default::default() });
                i
            });
        &mut cells[i].cell
    }
}

/// The pair's own scalars of `IUniPoolPairCore.Storage` (IUniPoolPairCore.sol:168).
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
pub(in crate::evm::protocol::unipool_v3) struct Pair {
    pub(in crate::evm::protocol::unipool_v3) maker_fee_lent_pips: u32, // uint24
    pub(in crate::evm::protocol::unipool_v3) maker_fee_non_lent_pips: u32, // uint24

    pub(in crate::evm::protocol::unipool_v3) precision0: u64,
    pub(in crate::evm::protocol::unipool_v3) precision1: u64,
    pub(in crate::evm::protocol::unipool_v3) borrow_limit_bps: u16,
    pub(in crate::evm::protocol::unipool_v3) lend_borrow_bps: u16,
    pub(in crate::evm::protocol::unipool_v3) swap_fee_gamma: u64,
    pub(in crate::evm::protocol::unipool_v3) swap_price_tolerance_bps: u16,
    pub(in crate::evm::protocol::unipool_v3) max_fill_ticks: u16,

    pub(in crate::evm::protocol::unipool_v3) invariant_d_ann: u64,
    /// `invariantDGamma`; bit 63 is `UniPoolPairRamp.CHECKPOINT_UNSOLVED`.
    pub(in crate::evm::protocol::unipool_v3) invariant_d_gamma: u64,
    pub(in crate::evm::protocol::unipool_v3) lp_swap_fee_pips: u32, // uint24
    pub(in crate::evm::protocol::unipool_v3) lp_swap_out_fee_pips: u32, // uint24
    pub(in crate::evm::protocol::unipool_v3) protocol_swap_fee_pips: u32, // uint24
    pub(in crate::evm::protocol::unipool_v3) utilization_fee_max_pips: u32, // uint24
    pub(in crate::evm::protocol::unipool_v3) utilization_kink_bps: u16,

    pub(in crate::evm::protocol::unipool_v3) future_ann: u64,
    pub(in crate::evm::protocol::unipool_v3) future_gamma: u64,
    pub(in crate::evm::protocol::unipool_v3) future_a_gamma_time: u64,
    pub(in crate::evm::protocol::unipool_v3) price_decay: u64,

    pub(in crate::evm::protocol::unipool_v3) price_timestamp: u64, // uint40
    pub(in crate::evm::protocol::unipool_v3) last_step_timestamp: u64, // uint40
    pub(in crate::evm::protocol::unipool_v3) ma_time: u64,         // uint48
    pub(in crate::evm::protocol::unipool_v3) allowed_extra_profit: u64,
    pub(in crate::evm::protocol::unipool_v3) adjustment_step: u64,

    pub(in crate::evm::protocol::unipool_v3) initial_ann: u64,
    pub(in crate::evm::protocol::unipool_v3) initial_gamma: u64,
    pub(in crate::evm::protocol::unipool_v3) initial_a_gamma_time: u64,

    pub(in crate::evm::protocol::unipool_v3) price_scale: U256,
    pub(in crate::evm::protocol::unipool_v3) invariant_d: U256,
    pub(in crate::evm::protocol::unipool_v3) price_oracle: U256,
    pub(in crate::evm::protocol::unipool_v3) last_prices: U256,
    pub(in crate::evm::protocol::unipool_v3) xcp_profit: U256,
    pub(in crate::evm::protocol::unipool_v3) virtual_price: U256,
    pub(in crate::evm::protocol::unipool_v3) price_buy: U256,
    pub(in crate::evm::protocol::unipool_v3) price_sell: U256,

    pub(in crate::evm::protocol::unipool_v3) min_token_amount0: U256, // uint128
    pub(in crate::evm::protocol::unipool_v3) min_token_amount1: U256, // uint128

    pub(in crate::evm::protocol::unipool_v3) last_update_timestamp: u64,
    pub(in crate::evm::protocol::unipool_v3) paused_mask: u64,
    pub(in crate::evm::protocol::unipool_v3) tick_grid: TickGrid,

    pub(in crate::evm::protocol::unipool_v3) lp_supply: U256,
    pub(in crate::evm::protocol::unipool_v3) surplus_advance0: U256, // uint128
    pub(in crate::evm::protocol::unipool_v3) surplus_advance1: U256, // uint128
}

/// The pair's packed `TickGrid` (UniPoolTypes.sol:19, `TickMath._buildGrid`), unpacked.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
pub(in crate::evm::protocol::unipool_v3) struct TickGrid {
    pub(in crate::evm::protocol::unipool_v3) ln_base: u64,
    pub(in crate::evm::protocol::unipool_v3) min_tick: i32, // int24
    pub(in crate::evm::protocol::unipool_v3) max_tick: i32, // int24
}

/// The scalars of one `TokenStorage` (UniPoolTypes.sol:106), and the pair's balance of the token.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
pub(in crate::evm::protocol::unipool_v3) struct Token {
    pub(in crate::evm::protocol::unipool_v3) token_address: Address,
    pub(in crate::evm::protocol::unipool_v3) protocol_interest_fee_pips: u32, // uint24
    pub(in crate::evm::protocol::unipool_v3) optimal_point_bps: u16,
    pub(in crate::evm::protocol::unipool_v3) lend_factor_bps: u32,
    pub(in crate::evm::protocol::unipool_v3) interest_rate_base_bps: u32,
    pub(in crate::evm::protocol::unipool_v3) interest_rate_optimal_bps: u32,
    pub(in crate::evm::protocol::unipool_v3) interest_rate_add_bps: u32,
    /// `lowestTick` (int24); `int24.max` while the side has no loan.
    pub(in crate::evm::protocol::unipool_v3) lowest_tick: i32,

    pub(in crate::evm::protocol::unipool_v3) pricing_reserve: U256, // uint128
    pub(in crate::evm::protocol::unipool_v3) surplus_advanced: bool,
    pub(in crate::evm::protocol::unipool_v3) protocol_fees_accumulated: U256, // uint128
    pub(in crate::evm::protocol::unipool_v3) unrealized_interest_cut: U256,   // uint128
    pub(in crate::evm::protocol::unipool_v3) interest_multiplier: U256,       // uint184
    pub(in crate::evm::protocol::unipool_v3) interest_cut_fraction: U256,     // uint72
    pub(in crate::evm::protocol::unipool_v3) scaled_borrow: U256,
    pub(in crate::evm::protocol::unipool_v3) total_borrowed: U256, // uint128
    /// `frontedYield` (int128), its sign-extended two's-complement word.
    pub(in crate::evm::protocol::unipool_v3) fronted_yield: U256,
    pub(in crate::evm::protocol::unipool_v3) supply_index: U256,
    pub(in crate::evm::protocol::unipool_v3) reserve_dust_fraction: U256, // uint96
    pub(in crate::evm::protocol::unipool_v3) total_supply_shares: U256,   // uint160
    pub(in crate::evm::protocol::unipool_v3) reserve_shares: U256,        // uint128
    pub(in crate::evm::protocol::unipool_v3) reserve_dust: U256,          // uint128
    pub(in crate::evm::protocol::unipool_v3) supply_balance: U256,        // uint128
    pub(in crate::evm::protocol::unipool_v3) lent_collat_total: U256,     // uint128
    pub(in crate::evm::protocol::unipool_v3) collateral_balance: U256,    // uint128
    pub(in crate::evm::protocol::unipool_v3) lent_order_total: U256,      // uint128
    pub(in crate::evm::protocol::unipool_v3) order_balance: U256,         // uint128
    pub(in crate::evm::protocol::unipool_v3) fill_claims_owed: U256,

    /// `tokenAddress.balanceOf(pair)`.
    pub(in crate::evm::protocol::unipool_v3) balance_of: U256,
}

/// The limit orders of one side, ascending by tick: every tick whose `execBitmap` bit is set or
/// whose storage is not zero.
#[derive(Clone, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
pub(in crate::evm::protocol::unipool_v3) struct ExecGrid {
    pub(in crate::evm::protocol::unipool_v3) ticks: Vec<ExecTick>,
}

/// One tick of an [`ExecGrid`].
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
pub(in crate::evm::protocol::unipool_v3) struct ExecTick {
    pub(in crate::evm::protocol::unipool_v3) tick: i32,
    /// The `execBitmap` bit.
    pub(in crate::evm::protocol::unipool_v3) populated: bool,
    /// The orders whose makers lend them out meanwhile (`execTick`).
    pub(in crate::evm::protocol::unipool_v3) lent: SubBucket,
    /// The others (`execTickDead`).
    pub(in crate::evm::protocol::unipool_v3) dead: SubBucket,
}

/// The orders of one tick and kind, at their current version: the leg of `execVersions` and the
/// bucket stored under that version.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
pub(in crate::evm::protocol::unipool_v3) struct SubBucket {
    pub(in crate::evm::protocol::unipool_v3) version: u64, // 60 bits
    pub(in crate::evm::protocol::unipool_v3) tag: u8,      // 4 bits
    pub(in crate::evm::protocol::unipool_v3) bucket: ExecBucket,
}

/// `UniPoolTypes.ExecBucket` (UniPoolTypes.sol:282), as stored.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
pub(in crate::evm::protocol::unipool_v3) struct ExecBucket {
    pub(in crate::evm::protocol::unipool_v3) order_norm_shares: U256,
    pub(in crate::evm::protocol::unipool_v3) remaining_factor: U256, // uint128
    pub(in crate::evm::protocol::unipool_v3) count: u64,
    pub(in crate::evm::protocol::unipool_v3) scale: u64,
    pub(in crate::evm::protocol::unipool_v3) output_owed: U256,
    /// The bucket's custody, held in its side's `order_balance`; bit 255 is
    /// `UniPoolPairSlot.PARKED`.
    pub(in crate::evm::protocol::unipool_v3) filled_yield_value: U256,
    pub(in crate::evm::protocol::unipool_v3) order_fixed_norm: U256,
    pub(in crate::evm::protocol::unipool_v3) resting_shares: U256,
    pub(in crate::evm::protocol::unipool_v3) order_yield_principal_norm: U256,
    pub(in crate::evm::protocol::unipool_v3) pot_norm: U256,
    pub(in crate::evm::protocol::unipool_v3) yield_fill_acc: U256,
}

/// `UniPoolPairExecVersions.MAX_VERSION` (UniPoolPairExecVersions.sol:16).
const MAX_VERSION: u64 = (1 << 60) - 1;

impl ExecGrid {
    /// The orders of `tick`, zero when the grid does not hold it.
    pub(in crate::evm::protocol::unipool_v3) fn sub(&self, tick: i32, is_lent: bool) -> SubBucket {
        match self
            .ticks
            .binary_search_by_key(&tick, |t| t.tick)
        {
            Ok(i) if is_lent => self.ticks[i].lent,
            Ok(i) => self.ticks[i].dead,
            Err(_) => SubBucket::default(),
        }
    }

    /// The orders of `tick` for a writer, inserted zero when absent.
    pub(super) fn sub_mut(&mut self, tick: i32, is_lent: bool) -> &mut SubBucket {
        let t = self.tick_mut(tick);
        if is_lent {
            &mut t.lent
        } else {
            &mut t.dead
        }
    }

    pub(in crate::evm::protocol::unipool_v3) fn tick_mut(&mut self, tick: i32) -> &mut ExecTick {
        let ticks = &mut self.ticks;
        let i = ticks
            .binary_search_by_key(&tick, |t| t.tick)
            .unwrap_or_else(|i| {
                ticks.insert(i, ExecTick { tick, ..Default::default() });
                i
            });
        &mut ticks[i]
    }

    /// Sets or clears the tick's `execBitmap` bit.
    pub(super) fn set_populated(&mut self, tick: i32, populated: bool) {
        self.tick_mut(tick).populated = populated;
    }

    /// Moves the orders of `tick` to their next version, whose bucket no one wrote yet.
    ///
    /// port of UniPoolPairExecVersions._bump (UniPoolPairExecVersions.sol:32).
    pub(super) fn bump(&mut self, tick: i32, is_lent: bool) -> Result<()> {
        let sub = self.sub_mut(tick, is_lent);
        if sub.version >= MAX_VERSION {
            return Err(Revert::Overflow);
        }
        *sub = SubBucket { version: sub.version + 1, ..Default::default() };
        Ok(())
    }
}

/// The loans of one side, ascending by tick: every tick whose `tickBitmap` bit is set, or whose
/// version or data is not zero.
#[derive(Clone, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
pub(in crate::evm::protocol::unipool_v3) struct LoanGrid {
    pub(in crate::evm::protocol::unipool_v3) ticks: Vec<LoanTick>,
}

/// One tick of a [`LoanGrid`], at its current version.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
pub(in crate::evm::protocol::unipool_v3) struct LoanTick {
    pub(in crate::evm::protocol::unipool_v3) tick: i32,
    /// The `tickBitmap` bit.
    pub(in crate::evm::protocol::unipool_v3) populated: bool,
    pub(in crate::evm::protocol::unipool_v3) version: U256, // uint232
    pub(in crate::evm::protocol::unipool_v3) data: TickData,
}

/// `UniPoolTypes.TickData` (UniPoolTypes.sol:224).
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
pub(in crate::evm::protocol::unipool_v3) struct TickData {
    pub(in crate::evm::protocol::unipool_v3) loans: u64,
    pub(in crate::evm::protocol::unipool_v3) scaled_debt: U256, // uint192
    pub(in crate::evm::protocol::unipool_v3) amount: U256,      // uint128
    pub(in crate::evm::protocol::unipool_v3) collateral: U256,  // uint128
    pub(in crate::evm::protocol::unipool_v3) lent_collateral: U256, // uint128
    pub(in crate::evm::protocol::unipool_v3) collateral_shares: U256, // uint128
}

impl LoanGrid {
    pub(in crate::evm::protocol::unipool_v3) fn tick_mut(&mut self, tick: i32) -> &mut LoanTick {
        let ticks = &mut self.ticks;
        let i = ticks
            .binary_search_by_key(&tick, |t| t.tick)
            .unwrap_or_else(|i| {
                ticks.insert(i, LoanTick { tick, ..Default::default() });
                i
            });
        &mut ticks[i]
    }

    /// The lowest populated tick of `[from, to]`.
    pub(super) fn lowest_populated(&self, from: i32, to: i32) -> Option<&LoanTick> {
        let start = self
            .ticks
            .partition_point(|t| t.tick < from);
        self.ticks[start..]
            .iter()
            .take_while(|t| t.tick <= to)
            .find(|t| t.populated)
    }
}

/// One `Storage.flipCell` entry.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
pub(in crate::evm::protocol::unipool_v3) struct CellAt {
    pub(in crate::evm::protocol::unipool_v3) tick: i32,
    pub(in crate::evm::protocol::unipool_v3) cell: FlipCell,
}

/// `UniPoolTypes.FlipCell` (UniPoolTypes.sol:303).
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
pub(in crate::evm::protocol::unipool_v3) struct FlipCell {
    pub(in crate::evm::protocol::unipool_v3) idle0: U256, // uint128
    pub(in crate::evm::protocol::unipool_v3) idle1: U256, // uint128
}

/// The transient storage a swap leaves to the next one of its transaction. The marks only other
/// calls of the pair leave (a loan taken, a flash loan out) are not here: a route makes none.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
pub(in crate::evm::protocol::unipool_v3) struct TxScratch {
    /// The last solve of the curve (UniPoolPairPriceEma.sol:63-70).
    pub(in crate::evm::protocol::unipool_v3) spot_cache: Option<SpotCache>,
    /// The sides whose due loans the last swap left unliquidated
    /// (`UniPoolPairUtils.PARKED_TSLOT`).
    pub(in crate::evm::protocol::unipool_v3) parked: [bool; 2],
}

/// One solve of the curve, and the state it solved.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub(in crate::evm::protocol::unipool_v3) struct SpotCache {
    pub(in crate::evm::protocol::unipool_v3) key: SpotKey,
    pub(in crate::evm::protocol::unipool_v3) status: Priceability,
    pub(in crate::evm::protocol::unipool_v3) d: U256,
    pub(in crate::evm::protocol::unipool_v3) live_spot_wad: U256,
}

/// What a solve depends on. The pair keeps its keccak256, equal exactly when this is.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
pub(in crate::evm::protocol::unipool_v3) struct SpotKey {
    pub(in crate::evm::protocol::unipool_v3) value0: U256,
    pub(in crate::evm::protocol::unipool_v3) value1: U256,
    pub(in crate::evm::protocol::unipool_v3) ann: U256,
    pub(in crate::evm::protocol::unipool_v3) gamma: U256,
}
