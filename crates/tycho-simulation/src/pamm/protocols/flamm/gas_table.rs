//! Static gas table for an Efficient pool's own `swap()`, net of the refund its transaction
//! gets back, by cell: the pool's `poolCodeVersion()`, the class of the hook that prices the pair,
//! the chain, the venue kind, the side, how the fill pays its output (from custody, freed from a
//! venue, or borrowed, where the output owed nothing before the fill or where it owed) and whether
//! it repays a debt in its input.
//!
//! Production slices ([`CELLS`], [`LIMITS`], [`SECOND_FILLS`]) ship **empty** until live-fork
//! fills for `poolCodeVersion() == 5` pools are recorded with receipts and added directly here
//! with their exact `pool_code_version`. Every pool therefore fails closed (`None`) in
//! [`super::gas`] until receipted rows are added for its `(pool_code_version, hook_class, chain,
//! kind, side)` and pinned token pair.
//!
//! Prior-generation rows live strictly under `#[cfg(test)]` in [`prior_fixture`] so unit tests
//! keep full coverage of gas-selection rules without ever charging an earlier generation's gas
//! figures to a `poolCodeVersion() == 5` pool in production.
use alloy::primitives::B256;

use super::gas::{Cell, Limit, SecondFill};

/// Optional class aliases `(hook_class, baseline_class)` for hook builds whose masked
/// [`super::hook_class`] has been verified against a baseline before dedicated per-cell rows are
/// added directly to [`CELLS`], [`LIMITS`] and [`SECOND_FILLS`].
///
/// Any `(pool_code_version, hook_class)` not listed in [`CELLS`] strictly fails closed (`None`)
/// in [`super::gas`].
pub(super) const CLASS_ALIASES: &[(B256, B256)] = &[
    // Add direct rows in `CELLS`, `LIMITS` and `SECOND_FILLS` with receipt references once
    // live-fork fills are recorded for deployed `poolCodeVersion() == 5` pools.
];

/// Resolves `class` through [`CLASS_ALIASES`], returning `class` unchanged when unaliased.
pub(super) fn resolve_class(class: B256) -> B256 {
    CLASS_ALIASES
        .iter()
        .find_map(|&(alias, target)| (alias == class).then_some(target))
        .unwrap_or(class)
}

/// Production gas cells: empty until live-fork fills for `poolCodeVersion() == 5` pools are
/// recorded with receipts.
pub(super) const CELLS: &[Cell] = &[];

/// Production gas-limit additions: empty until live-fork fills for `poolCodeVersion() == 5` pools
/// are recorded with receipts.
pub(super) const LIMITS: &[Limit] = &[];

/// Production second-fill charges: empty until live-fork fills for `poolCodeVersion() == 5` pools
/// are recorded with receipts.
pub(super) const SECOND_FILLS: &[SecondFill] = &[];

/// Prior-generation test fixture rows (`pool_code_version == 4`), compiled only under
/// `#[cfg(test)]` so production builds never match earlier-generation figures onto
/// `poolCodeVersion() == 5` pools.
#[cfg(test)]
pub(super) mod prior_fixture {
    use alloy::primitives::{b256, B256};

    use super::super::{
        gas::{
            Cell, Limit,
            Payout::{self, FirstBorrow, Freed, Held, OwingBorrow},
            SecondFill,
        },
        ladder::Side::{self, Buy, Sale},
    };

    pub(in crate::pamm::protocols::flamm) const PRIOR_POOL_CODE_VERSION: u32 = 4;

    /// Prior-generation Efficient hook class on Ethereum (kinds 0, 1) and Base (kinds 0, 1).
    const CLASS_ETH_BASE: B256 =
        b256!("6d56a4c9868875d9cbabdf208c3eab992f71e67dd9f2c1bb180ed83b43f02e54");
    /// Prior-generation Efficient hook class on Ethereum including Aave V4 Hubs (kinds 0, 1, 16, 17).
    const CLASS_ETH_V4: B256 =
        b256!("9804395de191243414af1ea420d05dbac55a54c488ebf18ca55c19d3660deaf9");
    /// Prior-generation Efficient hook class on BSC (kinds 1, 2, 3).
    const CLASS_BSC: B256 =
        b256!("cf746421f27e41e33d77ca12130533dd597863d8baef57d6c1b81d7c0eee4220");

    const fn cell(
        class: B256,
        chain: u64,
        kind: u8,
        side: Side,
        payout: Payout,
        repays: bool,
        base: u64,
    ) -> Cell {
        Cell {
            pool_code_version: PRIOR_POOL_CODE_VERSION,
            class,
            chain,
            kind,
            side,
            payout,
            repays,
            base,
        }
    }

    const fn limit(class: B256, chain: u64, kind: u8, side: Side, addition: u64) -> Limit {
        Limit { pool_code_version: PRIOR_POOL_CODE_VERSION, class, chain, kind, side, addition }
    }

    const fn second(class: B256, chain: u64, kind: u8, side: Side, base: u64) -> SecondFill {
        SecondFill { pool_code_version: PRIOR_POOL_CODE_VERSION, class, chain, kind, side, base }
    }

    pub(in crate::pamm::protocols::flamm) const PRIOR_CELLS: &[Cell] = &[
        // Ethereum — CLASS_ETH_BASE (Morpho Blue kind 0, Aave V3 kind 1)
        cell(CLASS_ETH_BASE, 1, 0, Buy, Held, false, 198_000),
        cell(CLASS_ETH_BASE, 1, 0, Buy, Held, true, 304_000),
        cell(CLASS_ETH_BASE, 1, 0, Buy, Freed, true, 395_000),
        cell(CLASS_ETH_BASE, 1, 0, Sale, Held, false, 199_000),
        cell(CLASS_ETH_BASE, 1, 0, Sale, Freed, false, 324_000),
        cell(CLASS_ETH_BASE, 1, 0, Sale, FirstBorrow, false, 501_000),
        cell(CLASS_ETH_BASE, 1, 0, Sale, OwingBorrow, false, 401_000),
        cell(CLASS_ETH_BASE, 1, 1, Buy, Held, false, 189_000),
        cell(CLASS_ETH_BASE, 1, 1, Buy, Held, true, 486_000),
        cell(CLASS_ETH_BASE, 1, 1, Buy, Freed, true, 761_000),
        cell(CLASS_ETH_BASE, 1, 1, Sale, Held, false, 199_000),
        cell(CLASS_ETH_BASE, 1, 1, Sale, Freed, false, 489_000),
        cell(CLASS_ETH_BASE, 1, 1, Sale, FirstBorrow, false, 946_000),
        cell(CLASS_ETH_BASE, 1, 1, Sale, OwingBorrow, false, 740_000),
        // Ethereum — CLASS_ETH_V4 (Morpho Blue 0, Aave V3 1, Aave V4 Core 16, Aave V4 Prime 17)
        cell(CLASS_ETH_V4, 1, 0, Buy, Held, false, 198_000),
        cell(CLASS_ETH_V4, 1, 0, Buy, Held, true, 304_000),
        cell(CLASS_ETH_V4, 1, 0, Buy, Freed, true, 395_000),
        cell(CLASS_ETH_V4, 1, 0, Sale, Held, false, 199_000),
        cell(CLASS_ETH_V4, 1, 0, Sale, Freed, false, 325_000),
        cell(CLASS_ETH_V4, 1, 0, Sale, FirstBorrow, false, 474_000),
        cell(CLASS_ETH_V4, 1, 0, Sale, OwingBorrow, false, 402_000),
        cell(CLASS_ETH_V4, 1, 1, Buy, Held, false, 189_000),
        cell(CLASS_ETH_V4, 1, 1, Buy, Held, true, 486_000),
        cell(CLASS_ETH_V4, 1, 1, Buy, Freed, true, 765_000),
        cell(CLASS_ETH_V4, 1, 1, Sale, Held, false, 199_000),
        cell(CLASS_ETH_V4, 1, 1, Sale, Freed, false, 532_000),
        cell(CLASS_ETH_V4, 1, 1, Sale, FirstBorrow, false, 979_000),
        cell(CLASS_ETH_V4, 1, 1, Sale, OwingBorrow, false, 779_000),
        cell(CLASS_ETH_V4, 1, 16, Buy, Held, false, 189_000),
        cell(CLASS_ETH_V4, 1, 16, Buy, Held, true, 550_000),
        cell(CLASS_ETH_V4, 1, 16, Buy, Freed, true, 859_000),
        cell(CLASS_ETH_V4, 1, 16, Sale, Held, false, 199_000),
        cell(CLASS_ETH_V4, 1, 16, Sale, Freed, false, 566_000),
        cell(CLASS_ETH_V4, 1, 16, Sale, FirstBorrow, false, 994_000),
        cell(CLASS_ETH_V4, 1, 16, Sale, OwingBorrow, false, 826_000),
        cell(CLASS_ETH_V4, 1, 17, Buy, Held, false, 174_000),
        cell(CLASS_ETH_V4, 1, 17, Buy, Held, true, 532_000),
        cell(CLASS_ETH_V4, 1, 17, Buy, Freed, true, 829_000),
        cell(CLASS_ETH_V4, 1, 17, Sale, Held, false, 199_000),
        cell(CLASS_ETH_V4, 1, 17, Sale, Freed, false, 558_000),
        cell(CLASS_ETH_V4, 1, 17, Sale, FirstBorrow, false, 965_000),
        cell(CLASS_ETH_V4, 1, 17, Sale, OwingBorrow, false, 817_000),
        // BSC — CLASS_BSC (Aave V3 kind 1, Venus Core kind 2, Lista Moolah kind 3)
        cell(CLASS_BSC, 56, 1, Buy, Held, false, 180_000),
        cell(CLASS_BSC, 56, 1, Buy, Held, true, 466_000),
        cell(CLASS_BSC, 56, 1, Buy, Freed, true, 699_000),
        cell(CLASS_BSC, 56, 1, Sale, Held, false, 193_000),
        cell(CLASS_BSC, 56, 1, Sale, Freed, false, 474_000),
        cell(CLASS_BSC, 56, 1, Sale, FirstBorrow, false, 884_000),
        cell(CLASS_BSC, 56, 1, Sale, OwingBorrow, false, 684_000),
        cell(CLASS_BSC, 56, 2, Buy, Held, false, 296_000),
        cell(CLASS_BSC, 56, 2, Buy, Held, true, 790_000),
        cell(CLASS_BSC, 56, 2, Buy, Freed, true, 1_607_000),
        cell(CLASS_BSC, 56, 2, Sale, Held, false, 309_000),
        cell(CLASS_BSC, 56, 2, Sale, Freed, false, 820_000),
        cell(CLASS_BSC, 56, 2, Sale, FirstBorrow, false, 1_902_000),
        cell(CLASS_BSC, 56, 2, Sale, OwingBorrow, false, 1_633_000),
        cell(CLASS_BSC, 56, 3, Buy, Held, false, 194_000),
        cell(CLASS_BSC, 56, 3, Buy, Held, true, 429_000),
        cell(CLASS_BSC, 56, 3, Buy, Freed, true, 408_000),
        cell(CLASS_BSC, 56, 3, Sale, Held, false, 193_000),
        cell(CLASS_BSC, 56, 3, Sale, FirstBorrow, false, 772_000),
        cell(CLASS_BSC, 56, 3, Sale, OwingBorrow, false, 663_000),
        // Base — CLASS_ETH_BASE (Morpho Blue kind 0, Aave V3 kind 1)
        cell(CLASS_ETH_BASE, 8453, 0, Buy, Held, false, 215_000),
        cell(CLASS_ETH_BASE, 8453, 0, Buy, Held, true, 320_000),
        cell(CLASS_ETH_BASE, 8453, 0, Buy, Freed, true, 414_000),
        cell(CLASS_ETH_BASE, 8453, 0, Sale, Held, false, 215_000),
        cell(CLASS_ETH_BASE, 8453, 0, Sale, Freed, false, 340_000),
        cell(CLASS_ETH_BASE, 8453, 0, Sale, FirstBorrow, false, 513_000),
        cell(CLASS_ETH_BASE, 8453, 0, Sale, OwingBorrow, false, 416_000),
        cell(CLASS_ETH_BASE, 8453, 1, Buy, Held, false, 205_000),
        cell(CLASS_ETH_BASE, 8453, 1, Buy, Held, true, 513_000),
        cell(CLASS_ETH_BASE, 8453, 1, Buy, Freed, true, 805_000),
        cell(CLASS_ETH_BASE, 8453, 1, Sale, Held, false, 215_000),
        cell(CLASS_ETH_BASE, 8453, 1, Sale, Freed, false, 524_000),
        cell(CLASS_ETH_BASE, 8453, 1, Sale, FirstBorrow, false, 993_000),
        cell(CLASS_ETH_BASE, 8453, 1, Sale, OwingBorrow, false, 792_000),
    ];

    pub(in crate::pamm::protocols::flamm) const PRIOR_LIMITS: &[Limit] = &[
        limit(CLASS_ETH_BASE, 1, 0, Buy, 975_000),
        limit(CLASS_ETH_BASE, 1, 0, Sale, 890_000),
        limit(CLASS_ETH_BASE, 1, 1, Buy, 1_450_000),
        limit(CLASS_ETH_BASE, 1, 1, Sale, 1_485_000),
        limit(CLASS_ETH_V4, 1, 0, Buy, 1_040_000),
        limit(CLASS_ETH_V4, 1, 0, Sale, 935_000),
        limit(CLASS_ETH_V4, 1, 1, Buy, 1_560_000),
        limit(CLASS_ETH_V4, 1, 1, Sale, 1_570_000),
        limit(CLASS_ETH_V4, 1, 16, Buy, 1_800_000),
        limit(CLASS_ETH_V4, 1, 16, Sale, 1_665_000),
        limit(CLASS_ETH_V4, 1, 17, Buy, 1_740_000),
        limit(CLASS_ETH_V4, 1, 17, Sale, 1_615_000),
        limit(CLASS_BSC, 56, 1, Buy, 1_435_000),
        limit(CLASS_BSC, 56, 1, Sale, 1_425_000),
        limit(CLASS_BSC, 56, 2, Buy, 3_125_000),
        limit(CLASS_BSC, 56, 2, Sale, 2_830_000),
        limit(CLASS_BSC, 56, 3, Buy, 1_315_000),
        limit(CLASS_BSC, 56, 3, Sale, 1_260_000),
        limit(CLASS_ETH_BASE, 8453, 0, Buy, 985_000),
        limit(CLASS_ETH_BASE, 8453, 0, Sale, 900_000),
        limit(CLASS_ETH_BASE, 8453, 1, Buy, 1_535_000),
        limit(CLASS_ETH_BASE, 8453, 1, Sale, 1_555_000),
    ];

    pub(in crate::pamm::protocols::flamm) const PRIOR_SECOND_FILLS: &[SecondFill] = &[
        second(CLASS_ETH_BASE, 1, 0, Buy, 70_000),
        second(CLASS_ETH_BASE, 1, 0, Sale, 75_000),
        second(CLASS_ETH_BASE, 1, 1, Buy, 67_000),
        second(CLASS_ETH_BASE, 1, 1, Sale, 77_000),
        second(CLASS_ETH_V4, 1, 0, Buy, 68_000),
        second(CLASS_ETH_V4, 1, 0, Sale, 72_000),
        second(CLASS_ETH_V4, 1, 1, Buy, 65_000),
        second(CLASS_ETH_V4, 1, 1, Sale, 75_000),
        second(CLASS_ETH_V4, 1, 16, Buy, 65_000),
        second(CLASS_ETH_V4, 1, 16, Sale, 75_000),
        second(CLASS_ETH_V4, 1, 17, Buy, 62_000),
        second(CLASS_ETH_V4, 1, 17, Sale, 74_000),
        second(CLASS_BSC, 56, 1, Buy, 70_000),
        second(CLASS_BSC, 56, 1, Sale, 80_000),
        second(CLASS_BSC, 56, 2, Buy, 73_000),
        second(CLASS_BSC, 56, 2, Sale, 83_000),
        second(CLASS_BSC, 56, 3, Buy, 74_000),
        second(CLASS_BSC, 56, 3, Sale, 83_000),
        second(CLASS_ETH_BASE, 8453, 0, Buy, 74_000),
        second(CLASS_ETH_BASE, 8453, 0, Sale, 78_000),
        second(CLASS_ETH_BASE, 8453, 1, Buy, 71_000),
        second(CLASS_ETH_BASE, 8453, 1, Sale, 80_000),
    ];
}
