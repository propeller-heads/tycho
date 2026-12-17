//! Memo of the values that repeated queries on one Curve pool state recompute.

use std::sync::OnceLock;

use alloy_primitives::U256;

use super::swap_to_price::Fraction;

/// The price after selling the balance of the input coin, the soft limit of a pool.
#[derive(Clone, Copy, Debug)]
pub(super) struct UpperProbe {
    pub amount_in: U256,
    pub price: Fraction,
}

/// What a pool state memoizes for one ordered pair of coins.
#[derive(Debug, Default)]
pub(super) struct PairQuote {
    spot: OnceLock<Option<Fraction>>,
    upper_probe: OnceLock<Option<UpperProbe>>,
}

impl PairQuote {
    /// The pre-swap spot price of the pair, computed by `compute` on first use.
    pub(super) fn spot(&self, compute: impl FnOnce() -> Option<Fraction>) -> Option<Fraction> {
        *self.spot.get_or_init(compute)
    }

    /// The price after selling the whole balance of the input coin, computed by `compute` on
    /// first use.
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
pub(super) struct QuoteCache {
    invariant: OnceLock<Option<U256>>,
    pairs: OnceLock<Box<[PairQuote]>>,
}

impl Clone for QuoteCache {
    fn clone(&self) -> Self {
        Self::default()
    }
}

impl PartialEq for QuoteCache {
    fn eq(&self, _other: &Self) -> bool {
        true
    }
}

impl QuoteCache {
    /// The StableSwap invariant, computed by `compute` on first use.
    pub(super) fn invariant(&self, compute: impl FnOnce() -> Option<U256>) -> Option<U256> {
        *self.invariant.get_or_init(compute)
    }

    /// The memo for selling coin `i` for coin `j` in a pool of `coins` coins.
    pub(super) fn pair(&self, coins: usize, i: usize, j: usize) -> &PairQuote {
        let pairs = self.pairs.get_or_init(|| {
            (0..coins * coins)
                .map(|_| PairQuote::default())
                .collect()
        });
        &pairs[i * coins + j]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fraction(numerator: u64, denominator: u64) -> Fraction {
        (U256::from(numerator), U256::from(denominator))
    }

    #[test]
    fn test_clone_starts_empty() {
        let cache = QuoteCache::default();
        cache.invariant(|| Some(U256::from(5)));

        let cloned = cache.clone();

        assert_eq!(cloned.invariant(|| None), None);
        assert_eq!(cache.invariant(|| None), Some(U256::from(5)));
    }

    #[test]
    fn test_caches_compare_equal() {
        let filled = QuoteCache::default();
        filled.invariant(|| Some(U256::from(5)));

        assert_eq!(filled, QuoteCache::default());
    }

    #[test]
    fn test_invariant_is_computed_once() {
        let cache = QuoteCache::default();
        cache.invariant(|| Some(U256::from(5)));

        let second = cache.invariant(|| Some(U256::from(6)));

        assert_eq!(second, Some(U256::from(5)));
    }

    #[test]
    fn test_pair_quotes_are_per_ordered_pair() {
        let cache = QuoteCache::default();
        cache
            .pair(2, 0, 1)
            .spot(|| Some(fraction(1, 2)));

        assert_eq!(cache.pair(2, 0, 1).spot(|| None), Some(fraction(1, 2)));
        assert_eq!(cache.pair(2, 1, 0).spot(|| None), None);
    }

    #[test]
    fn test_spot_and_upper_probe_are_independent() {
        let quote = PairQuote::default();
        quote.spot(|| Some(fraction(1, 2)));

        assert!(quote.upper_probe(|| None).is_none());
    }
}
