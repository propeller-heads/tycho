//! What the property checks in `tycho-test` need from a limit order band and, behind the
//! `proptest` feature, the bands they check.
use num_bigint::BigUint;
use tycho_common::Bytes;

use super::{
    math::{
        min_cost_for_one, mul_price_x128_up, LEVEL_INDEX_OFFSET, MAX_LEVEL, MAX_SIZE, MIN_LEVEL,
    },
    state::{EkuboV3LimitOrdersState, Visit},
};
use crate::evm::protocol::{
    checkable::{CheckableState, LimitKind},
    u256_num::u256_to_biguint,
};

impl CheckableState for EkuboV3LimitOrdersState {
    /// `get_limits` reports the largest input a take uses up. One unit more is left unspent, and
    /// the swap reverts because the taker paid for more than the take charged.
    fn limit_kind(&self, _sell_token: &Bytes, _buy_token: &Bytes) -> LimitKind {
        LimitKind::Hard
    }

    /// The band's tokens are sorted, its window is one bitmap word of valid levels, and each
    /// level it holds lies in the window with sizes the contract can store: a `uint112` each, and
    /// a queued cohort only behind a head cohort that has something left.
    fn check_valid(&self) -> Result<(), String> {
        if self.token0 >= self.token1 {
            return Err(format!("the tokens {} and {} are not sorted", self.token0, self.token1));
        }
        let (min, max) = (self.min_level, self.max_level);
        let word = |level: i32| (level + LEVEL_INDEX_OFFSET) >> 8;
        if min < MIN_LEVEL || max > MAX_LEVEL || min > max || word(min) != word(max) {
            return Err(format!("the levels {min} to {max} are not one word of valid levels"));
        }
        for (side, levels) in [("asks", &self.asks), ("bids", &self.bids)] {
            for (level, sizes) in levels {
                if !(min..=max).contains(level) {
                    return Err(format!("{side} level {level} is outside {min} to {max}"));
                }
                if sizes.remaining > MAX_SIZE || sizes.queued > MAX_SIZE {
                    return Err(format!("{side} level {level} holds more than a uint112"));
                }
                if sizes.remaining.is_zero() {
                    return Err(format!("{side} level {level} has nothing left in its head cohort"));
                }
            }
        }
        Ok(())
    }

    /// Amounts around what one unit costs at the best level, where a take starts to fill, and
    /// around what the whole level costs, where it moves on to the next one.
    fn amounts(&self, sell_token: &Bytes, buy_token: &Bytes) -> Vec<BigUint> {
        let around = || {
            let side = self.side(sell_token, buy_token).ok()?;
            let Visit { level: _, sizes, price } = *self.walk(side).ok()?.first()?;
            let one = min_cost_for_one(price).ok()?;
            let level = mul_price_x128_up(sizes.depth().ok()?, price).ok()?;
            Some([one, level, level.checked_add(one)?])
        };
        around()
            .into_iter()
            .flatten()
            .flat_map(|amount| {
                let amount = u256_to_biguint(amount);
                [&amount - 1u8, amount.clone(), amount + 1u8]
            })
            .collect()
    }
}

#[cfg(feature = "proptest")]
mod cases {
    use std::collections::BTreeMap;

    use alloy::primitives::{Uint, U256};
    use tycho_common::models::token::Token;

    use super::super::state::{EkuboV3LimitOrdersState, Level};
    use crate::evm::protocol::checkable::generator::{
        AnyTokens, AnyUint, Case, Domain, DomainExt, OneOf, SetOf, StateCases,
    };

    /// The bitmap words of the generated bands: the one of the first Ethereum order (levels
    /// -204544 to -204289, token0 at about 1.3e-9 token1), the one from level 0 (a price of 1),
    /// and one at a price of about 2^20, where a full level costs more than the `int128` a take
    /// can name.
    const WORDS: [i32; 3] = [31969, 32768, 33309];

    /// Whether a band holds a book or at most one level a side.
    #[derive(Debug, Clone, Copy)]
    enum Shape {
        /// Up to four levels a side, each of at least 2^64.
        Book,
        /// The best level of each side only, of any size down to 1.
        BestLevel,
    }

    /// A level's offset in its side's half of the band, and its head and queued sizes.
    type AnyLevel = (AnyUint<7, 1>, AnyUint<112, 2>, AnyUint<112, 2>);

    /// The levels of one side, `first` being the lowest level of its half of the band.
    fn side(
        levels: &[(Uint<7, 1>, Uint<112, 2>, Uint<112, 2>)],
        first: i32,
        shape: Shape,
        best_is_lowest: bool,
    ) -> BTreeMap<i32, Level> {
        let floor = match shape {
            Shape::Book => U256::from(1u8) << 64,
            Shape::BestLevel => U256::ZERO,
        };
        let mut side: BTreeMap<i32, Level> = levels
            .iter()
            // A level with nothing left in its head cohort is not in the book.
            .filter(|(_, remaining, _)| !remaining.is_zero())
            .map(|(offset, remaining, queued)| {
                let level = first + offset.to::<i32>();
                let sizes = Level {
                    remaining: U256::from(*remaining).max(floor),
                    queued: U256::from(*queued),
                };
                (level, sizes)
            })
            .collect();
        if matches!(shape, Shape::BestLevel) {
            let best = if best_is_lowest { side.pop_first() } else { side.pop_last() };
            side = best.into_iter().collect();
        }
        side
    }

    impl StateCases for EkuboV3LimitOrdersState {
        type Tokens = [Token; 2];

        /// Bands at three prices, with bids in the lower half of their levels and asks in the
        /// upper half, sizes anywhere in `uint112` and queued cohorts behind any of them.
        ///
        /// Two properties hold only on part of what the contract can hold, and the cases stay in
        /// that part:
        /// - The bids are below the asks. The contract matches nothing when an order is placed, so
        ///   a book can be crossed, and selling into a crossed book and back is a gain.
        /// - A band with several levels a side has at least 2^64 at each. A take pays each level's
        ///   fill rounded up, so a walk through levels of a few units pays more than a unit above
        ///   the price it ends at, which `quote_at_most_spot_after` does not allow.
        ///   `Shape::BestLevel` covers sizes down to 1.
        fn cases() -> impl Domain<Value = Case<Self, Self::Tokens>> {
            let levels = || SetOf::<AnyLevel>((AnyUint, AnyUint, AnyUint));
            (
                (OneOf(WORDS.to_vec()), OneOf(vec![Shape::Book, Shape::BestLevel])),
                levels(),
                levels(),
                AnyTokens,
            )
                .map(|((word, shape), asks, bids, tokens): (_, _, _, [Token; 2])| {
                    let min_level = (word << 8) - super::LEVEL_INDEX_OFFSET;
                    let state = EkuboV3LimitOrdersState {
                        token0: tokens[0].address.clone(),
                        token1: tokens[1].address.clone(),
                        min_level,
                        max_level: min_level + 0xff,
                        asks: side(&asks, min_level + 0x80, shape, true),
                        bids: side(&bids, min_level, shape, false),
                    };
                    Case { state, tokens }
                })
        }
    }
}
