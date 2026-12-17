//! Memo of the StableSwap invariant, spot prices and upper probes that repeated queries on one
//! Curve pool state recompute.

use std::sync::OnceLock;

use alloy_primitives::U256;

/// A price as `(numerator, denominator)`.
pub(super) type Fraction = (U256, U256);

/// The price after selling the largest input that `get_limits` reports: the balance of the input
/// coin.
#[derive(Clone, Copy, Debug)]
pub(super) struct UpperProbe {
    pub amount_in: U256,
    pub price: Fraction,
}

/// The spot price and upper probe that a pool state memoizes for one ordered pair of coins.
#[derive(Debug, Default)]
pub(super) struct PairMemo {
    spot: OnceLock<Option<Fraction>>,
    upper_probe: OnceLock<Option<UpperProbe>>,
}

impl PairMemo {
    /// Returns the pre-swap spot price of the pair. Calls `compute` on the first call only.
    pub(super) fn spot(&self, compute: impl FnOnce() -> Option<Fraction>) -> Option<Fraction> {
        *self.spot.get_or_init(compute)
    }

    /// Returns the upper probe of the pair. Calls `compute` on the first call only.
    pub(super) fn upper_probe(
        &self,
        compute: impl FnOnce() -> Option<UpperProbe>,
    ) -> Option<UpperProbe> {
        *self.upper_probe.get_or_init(compute)
    }
}

/// The values a [`super::state::CurveState`] memoizes. A clone starts empty, and two caches always
/// compare equal, so the memo never shows in state equality or serialization.
#[derive(Debug, Default)]
pub(super) struct PoolMemo {
    invariant: OnceLock<Option<U256>>,
    pairs: OnceLock<Box<[PairMemo]>>,
}

impl Clone for PoolMemo {
    fn clone(&self) -> Self {
        Self::default()
    }
}

impl PartialEq for PoolMemo {
    fn eq(&self, _other: &Self) -> bool {
        true
    }
}

impl PoolMemo {
    /// Returns the StableSwap invariant. Calls `compute` on the first call only.
    pub(super) fn invariant(&self, compute: impl FnOnce() -> Option<U256>) -> Option<U256> {
        *self.invariant.get_or_init(compute)
    }

    /// The memo for selling coin `i` for coin `j` in a pool of `coins` coins.
    pub(super) fn pair(&self, coins: usize, i: usize, j: usize) -> &PairMemo {
        let pairs = self.pairs.get_or_init(|| {
            (0..coins * coins)
                .map(|_| PairMemo::default())
                .collect()
        });
        &pairs[i * coins + j]
    }
}

