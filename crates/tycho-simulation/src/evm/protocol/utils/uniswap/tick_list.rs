use std::cmp;

use alloy::primitives::U256;
use serde::{Deserialize, Serialize};
use tycho_common::simulation::errors::SimulationError;

use super::{
    liquidity_math::add_liquidity_delta,
    tick_math::{get_sqrt_ratio_at_tick, MAX_SQRT_RATIO, MAX_TICK, MIN_SQRT_RATIO, MIN_TICK},
};

/// An initialized tick and the sqrt price at its index.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "TickInfoData")]
pub struct TickInfo {
    pub(crate) index: i32,
    pub(crate) net_liquidity: i128,
    pub(crate) sqrt_price: U256,
}

#[derive(Deserialize)]
struct TickInfoData {
    index: i32,
    net_liquidity: i128,
}

impl TryFrom<TickInfoData> for TickInfo {
    type Error = SimulationError;

    fn try_from(data: TickInfoData) -> Result<Self, Self::Error> {
        // sqrt_price is derived from the index, never trusted from serialized input.
        Self::new(data.index, data.net_liquidity)
    }
}

impl TickInfo {
    pub fn new(index: i32, net_liquidity: i128) -> Result<Self, SimulationError> {
        // Note: using this method here returns slightly different values
        //  compared to the Python implementation, likely more correct
        let sqrt_price = get_sqrt_ratio_at_tick(index)?;
        Ok(TickInfo { index, net_liquidity, sqrt_price })
    }

    /// The active liquidity once a swap in the direction given by `zero_for_one` crosses this
    /// tick from `liquidity`: v4-core's `Pool.swap` adds the tick's `liquidityNet` on the way up
    /// and subtracts it on the way down.
    ///
    /// Fails if the result leaves the `u128` range.
    pub(crate) fn liquidity_after_crossing(
        &self,
        liquidity: u128,
        zero_for_one: bool,
    ) -> Result<u128, SimulationError> {
        let liquidity_net = if zero_for_one { -self.net_liquidity } else { self.net_liquidity };
        add_liquidity_delta(liquidity, liquidity_net)
    }
}

impl PartialOrd for TickInfo {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        self.index.partial_cmp(&other.index)
    }
}

#[derive(Debug)]
pub(crate) struct TickListError {
    pub(crate) kind: TickListErrorKind,
}

#[derive(Debug, PartialEq)]
pub(crate) enum TickListErrorKind {
    BelowSmallest,
    AtOrAboveLargest,
    TicksExeeded,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "TickListData")]
pub(crate) struct TickList {
    tick_spacing: u16,
    ticks: Vec<TickInfo>,
}

/// Deserialized [`TickList`] fields, checked through [`TickList::from`].
#[derive(Deserialize)]
struct TickListData {
    tick_spacing: u16,
    ticks: Vec<TickInfo>,
}

impl TryFrom<TickListData> for TickList {
    type Error = SimulationError;

    fn try_from(data: TickListData) -> Result<Self, Self::Error> {
        TickList::from(data.tick_spacing, data.ticks)
    }
}

impl TickList {
    pub(crate) fn from(spacing: u16, ticks: Vec<TickInfo>) -> Result<Self, SimulationError> {
        let tick_list = TickList { tick_spacing: spacing, ticks };
        tick_list.valid_ticks()?;
        Ok(tick_list)
    }

    pub(crate) fn ticks(&self) -> &[TickInfo] {
        &self.ticks
    }

    // Validates that all attributes are valid. Checks for:
    // 1. Tick spacing > 0
    // 2. Tick indexes have no rest when divided by tick spacing
    // 3. Ticks are ordered by index
    fn valid_ticks(&self) -> Result<(), SimulationError> {
        if self.tick_spacing == 0 {
            return Err(SimulationError::FatalError("Tick spacing is 0".to_string()));
        }

        for t in &self.ticks {
            if !(MIN_TICK..=MAX_TICK).contains(&t.index) {
                return Err(SimulationError::FatalError(format!(
                    "Tick index {} out of range",
                    t.index
                )));
            }
            if t.index % self.tick_spacing as i32 != 0 {
                return Err(SimulationError::FatalError(format!(
                    "Tick index {} not aligned with tick spacing {}",
                    t.index, self.tick_spacing,
                )));
            }
        }
        if !self.ticks.is_empty() {
            for i in 0..self.ticks.len() - 1 {
                let t = &self.ticks[i];
                if t.index >= self.ticks[i + 1].index {
                    return Err(SimulationError::FatalError(format!(
                        "Ticks are not ordered at position {}",
                        t.index
                    )));
                }
            }
        }

        Ok(())
    }

    #[cfg(test)]
    fn apply_liquidity_change(
        &mut self,
        lower: i32,
        upper: i32,
        delta: i128,
    ) -> Result<(), SimulationError> {
        self.upsert_tick(lower, delta)?;
        self.upsert_tick(upper, -delta)?;
        Ok(())
    }

    #[cfg(test)]
    fn upsert_tick(&mut self, tick: i32, delta: i128) -> Result<(), SimulationError> {
        match self
            .ticks
            .binary_search_by(|t| t.index.cmp(&tick))
        {
            Ok(existing_idx) => {
                let tick = &mut self.ticks[existing_idx];
                tick.net_liquidity += delta;
                if tick.net_liquidity == 0 {
                    self.ticks.remove(existing_idx);
                }
            }
            Err(insert_idx) => {
                self.ticks
                    .insert(insert_idx, TickInfo::new(tick, delta)?);
            }
        }
        Ok(())
    }

    pub(crate) fn set_tick_liquidity(
        &mut self,
        tick: i32,
        liquidity: i128,
    ) -> Result<(), SimulationError> {
        match self
            .ticks
            .binary_search_by(|t| t.index.cmp(&tick))
        {
            Ok(existing_idx) => {
                let tick = &mut self.ticks[existing_idx];
                tick.net_liquidity = liquidity;
                if tick.net_liquidity == 0 {
                    self.ticks.remove(existing_idx);
                }
            }
            Err(insert_idx) => {
                self.ticks
                    .insert(insert_idx, TickInfo::new(tick, liquidity)?);
            }
        }
        Ok(())
    }

    fn is_below_smallest(&self, tick: i32) -> bool {
        tick < self.ticks[0].index
    }

    fn is_below_safe_tick(&self, tick: i32) -> bool {
        tick < MIN_TICK ||
            self.safe_tick(true)
                .is_some_and(|safe_tick| tick < safe_tick)
    }

    fn is_at_or_above_largest(&self, tick: i32) -> bool {
        tick >= self.ticks[self.ticks.len() - 1].index
    }

    fn is_at_or_above_safe_tick(&self, tick: i32) -> bool {
        tick >= MAX_TICK ||
            self.safe_tick(false)
                .is_some_and(|safe_tick| tick >= safe_tick)
    }

    /// The tick one spacing past the outermost initialized tick in the direction `zero_for_one`,
    /// or `None` without ticks. A swap that moves past it fails with `TicksExeeded`.
    fn safe_tick(&self, zero_for_one: bool) -> Option<i32> {
        let spacing = self.tick_spacing as i32;
        if zero_for_one {
            self.ticks
                .first()
                .map(|tick| tick.index - spacing)
        } else {
            self.ticks
                .last()
                .map(|tick| tick.index + spacing)
        }
    }

    #[cfg(test)]
    pub(crate) fn get_tick(&self, index: i32) -> Option<&TickInfo> {
        self.ticks
            .binary_search_by(|el| el.index.cmp(&index))
            .ok()
            .map(|idx| &self.ticks[idx])
    }

    pub(crate) fn has_initialized_ticks(&self) -> bool {
        // If the tick list is empty, there are no initialized ticks
        if self.ticks.is_empty() {
            return false;
        }

        // Check if any ticks have non-zero net liquidity (are initialized)
        for tick_info in &self.ticks {
            if tick_info.net_liquidity != 0 {
                return true;
            }
        }

        // All ticks have zero net liquidity, so no initialized ticks
        false
    }

    fn next_initialized_tick(&self, index: i32, lte: bool) -> Result<&TickInfo, TickListError> {
        if lte {
            if self.is_below_smallest(index) {
                return Err(TickListError { kind: TickListErrorKind::BelowSmallest });
            }
            if self.is_at_or_above_largest(index) {
                return Ok(&self.ticks[self.ticks.len() - 1]);
            }
            let tick = match self
                .ticks
                .binary_search_by(|el| el.index.cmp(&index))
            {
                Ok(idx) => &self.ticks[idx],
                Err(idx) => &self.ticks[idx - 1],
            };
            Ok(tick)
        } else {
            if self.is_at_or_above_largest(index) {
                return Err(TickListError { kind: TickListErrorKind::AtOrAboveLargest });
            }
            if self.is_below_smallest(index) {
                return Ok(&self.ticks[0]);
            }
            let idx = match self
                .ticks
                .binary_search_by(|el| el.index.cmp(&index))
            {
                Ok(idx) => idx + 1,
                Err(idx) => idx,
            };
            Ok(&self.ticks[idx])
        }
    }

    /// The sqrt price at the safe tick in the direction `zero_for_one`: one tick spacing past the
    /// outermost initialized tick in that direction, kept strictly between `MIN_SQRT_RATIO` and
    /// `MAX_SQRT_RATIO`. Without ticks, it is the extreme price limit in that direction.
    ///
    /// `next_initialized_tick_within_one_word` returns `TicksExeeded` only beyond this price, so a
    /// swap whose price limit is this price stops there.
    pub(crate) fn sqrt_price_at_safe_tick(
        &self,
        zero_for_one: bool,
    ) -> Result<U256, SimulationError> {
        let extreme_price_limit =
            if zero_for_one { MIN_SQRT_RATIO + U256::ONE } else { MAX_SQRT_RATIO - U256::ONE };
        let Some(safe_tick) = self
            .safe_tick(zero_for_one)
            .filter(|tick| (MIN_TICK..=MAX_TICK).contains(tick))
        else {
            return Ok(extreme_price_limit);
        };
        let sqrt_price = get_sqrt_ratio_at_tick(safe_tick)?;
        Ok(if zero_for_one {
            sqrt_price.max(extreme_price_limit)
        } else {
            sqrt_price.min(extreme_price_limit)
        })
    }

    /// The next tick a swap step moves to, within the word of `tick`: the next initialized tick
    /// with its stored info, or the word boundary with `None`. `lte` searches downwards.
    pub(crate) fn next_initialized_tick_within_one_word(
        &self,
        tick: i32,
        lte: bool,
    ) -> Result<(i32, Option<&TickInfo>), TickListError> {
        let spacing = self.tick_spacing as i32;
        let compressed = div_floor(tick, spacing);

        if lte {
            let word_pos = compressed >> 8;
            let min_in_word = (word_pos << 8) * spacing;

            if self.is_below_safe_tick(tick) {
                return Err(TickListError { kind: TickListErrorKind::TicksExeeded });
            }

            if self.is_below_smallest(tick) {
                let minimum = cmp::max(self.ticks[0].index - spacing, min_in_word);
                return Ok((minimum, None));
            }

            let next = self.next_initialized_tick(tick, lte)?;
            let next_tick_idx = cmp::max(next.index, min_in_word);
            Ok((next_tick_idx, (next_tick_idx == next.index).then_some(next)))
        } else {
            let word_pos = (compressed + 1) >> 8;
            let max_in_word = (((word_pos + 1) << 8) - 1) * spacing;

            if self.is_at_or_above_safe_tick(tick) {
                return Err(TickListError { kind: TickListErrorKind::TicksExeeded });
            }

            if self.is_at_or_above_largest(tick) {
                let maximum =
                    cmp::min(self.ticks[self.ticks.len() - 1].index + spacing, max_in_word);
                return Ok((maximum, None));
            }
            let next = self.next_initialized_tick(tick, lte)?;
            let next_tick_idx = cmp::min(max_in_word, next.index);
            Ok((next_tick_idx, (next_tick_idx == next.index).then_some(next)))
        }
    }
}

fn div_floor(lhs: i32, rhs: i32) -> i32 {
    let d = lhs / rhs;
    let r = lhs % rhs;
    if (r > 0 && rhs < 0) || (r < 0 && rhs > 0) {
        d - 1
    } else {
        d
    }
}

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::*;

    /// Crossing a tick upwards adds its net liquidity and crossing it downwards subtracts it; a
    /// result outside the `u128` range fails.
    #[rstest]
    #[case::up_adds(false, 1_000, 5, Some(1_005))]
    #[case::down_subtracts(true, 1_000, 5, Some(995))]
    #[case::down_adds_a_negative_net(true, 1_000, -5, Some(1_005))]
    #[case::down_below_zero_fails(true, 3, 5, None)]
    fn test_liquidity_after_crossing(
        #[case] zero_for_one: bool,
        #[case] liquidity: u128,
        #[case] net_liquidity: i128,
        #[case] expected: Option<u128>,
    ) {
        let tick = TickInfo::new(60, net_liquidity).unwrap();

        let result = tick.liquidity_after_crossing(liquidity, zero_for_one);

        assert_eq!(result.ok(), expected);
    }

    /// The next tick within one word, and whether it is initialized.
    fn next_tick(tick_list: &TickList, tick: i32, lte: bool) -> Result<(i32, bool), TickListError> {
        tick_list
            .next_initialized_tick_within_one_word(tick, lte)
            .map(|(next, info)| (next, info.is_some()))
    }

    fn create_tick_list() -> TickList {
        let tick_infos =
            vec![create_tick_info(10, 10), create_tick_info(20, -5), create_tick_info(40, -5)];

        TickList::from(10, tick_infos).unwrap()
    }

    fn create_tick_info(idx: i32, liq: i128) -> TickInfo {
        TickInfo { index: idx, net_liquidity: liq, sqrt_price: U256::from(0u64) }
    }

    #[test]
    fn test_from() {
        let tick_list = create_tick_list();
        assert_eq!(tick_list.ticks.len(), 3);
        assert_eq!(tick_list.tick_spacing, 10);
    }

    #[test]
    fn test_is_below_smallest() {
        let tick_list = create_tick_list();
        assert!(tick_list.is_below_smallest(-100));
        assert!(!tick_list.is_below_smallest(10));
    }

    #[test]
    fn test_is_at_or_above_largest() {
        let tick_list = create_tick_list();
        assert!(!tick_list.is_at_or_above_largest(10));
        assert!(tick_list.is_at_or_above_largest(200));
    }

    #[test]
    fn test_get_tick_success() {
        let tick_list = create_tick_list();
        let tick = tick_list.get_tick(10).unwrap();
        assert_eq!(tick, &tick_list.ticks[0])
    }

    #[test]
    fn test_get_tick_missing() {
        let tick_list = create_tick_list();

        let tick = tick_list.get_tick(-10);

        assert!(tick.is_none());
    }

    struct TestCaseNextInitializedTick {
        args: (i32, bool),
        exp: usize,
        id: &'static str,
    }

    #[test]
    fn test_next_initialized_tick() {
        let tick_infos = vec![
            create_tick_info(MIN_TICK + 1, 10),
            create_tick_info(0, -5),
            create_tick_info(MAX_TICK - 1, -5),
        ];
        let tick_list = TickList::from(1, tick_infos.clone()).unwrap();
        let cases = vec![
            TestCaseNextInitializedTick {
                args: (MIN_TICK + 1, true),
                exp: 0,
                id: "low: idx = MIN + 1, lte = true",
            },
            TestCaseNextInitializedTick {
                args: (MIN_TICK + 2, true),
                exp: 0,
                id: "low: idx = MIN + 2, lte = true",
            },
            TestCaseNextInitializedTick {
                args: (MIN_TICK, false),
                exp: 0,
                id: "low: idx = MIN, lte = false",
            },
            TestCaseNextInitializedTick {
                args: (MIN_TICK + 1, false),
                exp: 1,
                id: "low: = MIN + 1, lte = false",
            },
            TestCaseNextInitializedTick { args: (0, true), exp: 1, id: "mid: idx = 0, lte = true" },
            TestCaseNextInitializedTick { args: (1, true), exp: 1, id: "mid: idx = 1, lte = true" },
            TestCaseNextInitializedTick {
                args: (-1, false),
                exp: 1,
                id: "mid: idx = -1, lte = false",
            },
            TestCaseNextInitializedTick {
                args: (1, false),
                exp: 2,
                id: "mid: idx = 1, lte = false",
            },
            TestCaseNextInitializedTick {
                args: (MAX_TICK - 1, true),
                exp: 2,
                id: "high: idx = MAX - 1, lte = true",
            },
            TestCaseNextInitializedTick {
                args: (MAX_TICK, true),
                exp: 2,
                id: "high: idx = MAX, lte = true",
            },
            TestCaseNextInitializedTick {
                args: (MAX_TICK - 2, false),
                exp: 2,
                id: "high: idx = MAX - 2, lte = false",
            },
            TestCaseNextInitializedTick {
                args: (MAX_TICK - 3, false),
                exp: 2,
                id: "high: idx = MAX - 3, lte = false",
            },
        ];

        for case in cases {
            assert_eq!(
                tick_list
                    .next_initialized_tick(case.args.0, case.args.1)
                    .unwrap(),
                &tick_infos[case.exp],
                "{}",
                case.id,
            );
        }
    }

    struct TestCaseNextInitializedTickWithinWord {
        args: (i32, bool),
        exp: (i32, bool),
        id: &'static str,
    }

    #[test]
    fn test_next_initialized_tick_within_one_word() {
        let tick_infos = vec![
            create_tick_info(MIN_TICK + 1, 10),
            create_tick_info(0, -5),
            create_tick_info(MAX_TICK - 1, -5),
        ];
        let tick_list = TickList::from(1, tick_infos).unwrap();
        let cases = vec![
            TestCaseNextInitializedTickWithinWord {
                args: (-257, true),
                exp: (-512, false),
                id: "idx=-257 lte=true",
            },
            TestCaseNextInitializedTickWithinWord {
                args: (-256, true),
                exp: (-256, false),
                id: "idx=-256 lte=true",
            },
            TestCaseNextInitializedTickWithinWord {
                args: (-1, true),
                exp: (-256, false),
                id: "idx=-1 lte=true",
            },
            TestCaseNextInitializedTickWithinWord {
                args: (0, true),
                exp: (0, true),
                id: "idx=0 lte=true",
            },
            TestCaseNextInitializedTickWithinWord {
                args: (1, true),
                exp: (0, true),
                id: "idx=1 lte=true",
            },
            TestCaseNextInitializedTickWithinWord {
                args: (255, true),
                exp: (0, true),
                id: "idx=255 lte=true",
            },
            TestCaseNextInitializedTickWithinWord {
                args: (256, true),
                exp: (256, false),
                id: "idx=256 lte=true",
            },
            TestCaseNextInitializedTickWithinWord {
                args: (257, true),
                exp: (256, false),
                id: "idx=257 lte=true",
            },
            TestCaseNextInitializedTickWithinWord {
                args: (-258, false),
                exp: (-257, false),
                id: "idx=-258 lte=false",
            },
            TestCaseNextInitializedTickWithinWord {
                args: (-257, false),
                exp: (-1, false),
                id: "idx=-257 lte=false",
            },
            TestCaseNextInitializedTickWithinWord {
                args: (-256, false),
                exp: (-1, false),
                id: "idx=-256 lte=false",
            },
            TestCaseNextInitializedTickWithinWord {
                args: (-2, false),
                exp: (-1, false),
                id: "idx=-2 lte=false",
            },
            TestCaseNextInitializedTickWithinWord {
                args: (-1, false),
                exp: (0, true),
                id: "idx=-1 lte=false",
            },
            TestCaseNextInitializedTickWithinWord {
                args: (0, false),
                exp: (255, false),
                id: "idx=0 lte=false",
            },
            TestCaseNextInitializedTickWithinWord {
                args: (1, false),
                exp: (255, false),
                id: "idx=1 lte=false",
            },
            TestCaseNextInitializedTickWithinWord {
                args: (254, false),
                exp: (255, false),
                id: "idx=254 lte=false",
            },
            TestCaseNextInitializedTickWithinWord {
                args: (255, false),
                exp: (511, false),
                id: "idx=255 lte=false",
            },
            TestCaseNextInitializedTickWithinWord {
                args: (256, false),
                exp: (511, false),
                id: "idx=256 lte=false",
            },
        ];

        for case in cases {
            assert_eq!(
                next_tick(&tick_list, case.args.0, case.args.1).unwrap(),
                case.exp,
                "{}",
                case.id,
            );
        }
    }

    #[test]
    fn test_next_initialized_tick_within_one_word_spacing() {
        let tick_infos = vec![create_tick_info(0, 5), create_tick_info(512, -5)];
        let tick_list1 = TickList::from(1, tick_infos.clone()).unwrap();
        let tick_list2 = TickList::from(2, tick_infos).unwrap();

        assert_eq!(next_tick(&tick_list1, 0, false).unwrap(), (255, false));
        assert_eq!(next_tick(&tick_list2, 0, false).unwrap(), (510, false));
    }

    struct TestCaseNextTickError {
        args: (i32, bool),
        exp: Option<(i32, bool)>,
        err: Option<TickListErrorKind>,
        id: &'static str,
    }

    #[test]
    fn test_next_initialized_tick_within_one_word_errors() {
        let tick_infos =
            vec![create_tick_info(-5100, 10), create_tick_info(0, -5), create_tick_info(5100, -5)];
        let tick_list = TickList::from(10, tick_infos).unwrap();
        let cases = vec![
            TestCaseNextTickError {
                args: (-1, true),
                exp: Some((-2560, false)),
                err: None,
                id: "lte: minimum within word",
            },
            TestCaseNextTickError {
                args: (-2561, true),
                exp: Some((-5100, true)),
                err: None,
                id: "lte: smallest initialized",
            },
            TestCaseNextTickError {
                args: (-5101, true),
                exp: Some((-5110, false)),
                err: None,
                id: "lte: last safe tick",
            },
            TestCaseNextTickError {
                args: (-5110, true),
                exp: Some((-5110, false)),
                err: None,
                id: "lte: border does not raise",
            },
            TestCaseNextTickError {
                args: (-5111, true),
                exp: None,
                err: Some(TickListErrorKind::TicksExeeded),
                id: "lte: outside safe raises",
            },
            TestCaseNextTickError {
                args: (1, false),
                exp: Some((2550, false)),
                err: None,
                id: "gt: minimum within word",
            },
            TestCaseNextTickError {
                args: (2550, false),
                exp: Some((5100, true)),
                err: None,
                id: "gt: largest initialized",
            },
            TestCaseNextTickError {
                args: (5101, false),
                exp: Some((5110, false)),
                err: None,
                id: "gt: last safe tick",
            },
            TestCaseNextTickError {
                args: (5110, false),
                exp: None,
                err: Some(TickListErrorKind::TicksExeeded),
                id: "gt: border raises",
            },
            TestCaseNextTickError {
                args: (5111, false),
                exp: None,
                err: Some(TickListErrorKind::TicksExeeded),
                id: "gt: outside safe raises",
            },
        ];

        for case in cases {
            let res = next_tick(&tick_list, case.args.0, case.args.1);
            match case.err {
                Some(kind) => {
                    let err = res.unwrap_err();
                    assert_eq!(err.kind, kind, "{}", case.id);
                }
                None => {
                    let tup = res.unwrap();
                    assert_eq!(tup, case.exp.unwrap(), "{}", case.id);
                }
            }
        }
    }

    #[rstest]
    #[case(100)]
    #[case(-100)]
    fn test_apply_liquidity_change(#[case] delta: i128) {
        let tick_infos =
            vec![create_tick_info(-5100, 10), create_tick_info(0, -5), create_tick_info(5100, -5)];
        let mut tick_list = TickList::from(10, tick_infos).unwrap();

        tick_list
            .apply_liquidity_change(-10, 10, delta)
            .unwrap();

        let lower = tick_list.get_tick(-10).unwrap();
        let upper = tick_list.get_tick(10).unwrap();
        assert_eq!(lower.net_liquidity, delta);
        assert_eq!(upper.net_liquidity, -delta);
    }

    #[test]
    fn test_apply_liquidity_change_add_remove() {
        let tick_infos =
            vec![create_tick_info(-5100, 10), create_tick_info(0, -5), create_tick_info(5100, -5)];
        let mut tick_list = TickList::from(10, tick_infos).unwrap();

        tick_list
            .apply_liquidity_change(-10, 10, 100)
            .unwrap();
        tick_list
            .apply_liquidity_change(-10, 10, -100)
            .unwrap();

        assert!(tick_list.get_tick(-10).is_none());
        assert!(tick_list.get_tick(10).is_none());
    }

    #[test]
    fn deserialize_rejects_out_of_range_and_duplicate_ticks() {
        let ticks = vec![create_tick_info(0, 0), create_tick_info(0, 0)];
        let json = serde_json::json!({"tick_spacing": 1, "ticks": ticks});
        assert!(serde_json::from_value::<TickList>(json).is_err());
        let mut json = serde_json::to_value(create_tick_info(0, 0)).unwrap();
        json["index"] = serde_json::json!(i32::MIN);
        assert!(serde_json::from_value::<TickInfo>(json).is_err());
    }

    #[test]
    fn deserialize_recomputes_tick_sqrt_price() {
        let tick = TickInfo::new(0, 0).unwrap();
        let mut json = serde_json::to_value(tick).unwrap();
        json["sqrt_price"] = serde_json::json!("0x0");
        assert_eq!(serde_json::from_value::<TickInfo>(json).unwrap(), tick);
    }

    #[test]
    fn test_deserialize_checks_tick_list() {
        let ticks = vec![create_tick_info(20, 0), create_tick_info(10, 0)];
        let json = serde_json::json!({ "tick_spacing": 10, "ticks": ticks });

        let err = serde_json::from_value::<TickList>(json).unwrap_err();

        assert!(err.to_string().contains("not ordered"), "unexpected error: {err}");
    }

    /// One tick spacing past the outermost initialized tick in the swap's direction, kept strictly
    /// inside the price range; without ticks, the extreme price limit in that direction.
    #[rstest]
    #[case::down(vec![-600, 600], 60, true, get_sqrt_ratio_at_tick(-660).unwrap())]
    #[case::up(vec![-600, 600], 60, false, get_sqrt_ratio_at_tick(660).unwrap())]
    #[case::down_to_min_tick(vec![-887264], 8, true, MIN_SQRT_RATIO + U256::ONE)]
    #[case::up_to_max_tick(vec![887264], 8, false, MAX_SQRT_RATIO - U256::ONE)]
    #[case::down_past_min_tick(vec![-887220], 60, true, MIN_SQRT_RATIO + U256::ONE)]
    #[case::up_past_max_tick(vec![887220], 60, false, MAX_SQRT_RATIO - U256::ONE)]
    #[case::down_without_ticks(vec![], 60, true, MIN_SQRT_RATIO + U256::ONE)]
    #[case::up_without_ticks(vec![], 60, false, MAX_SQRT_RATIO - U256::ONE)]
    fn test_sqrt_price_at_safe_tick(
        #[case] indices: Vec<i32>,
        #[case] tick_spacing: u16,
        #[case] zero_for_one: bool,
        #[case] expected: U256,
    ) {
        let ticks = indices
            .into_iter()
            .map(|index| TickInfo::new(index, 1).unwrap())
            .collect();
        let tick_list = TickList::from(tick_spacing, ticks).unwrap();

        let sqrt_price = tick_list
            .sqrt_price_at_safe_tick(zero_for_one)
            .unwrap();

        assert_eq!(sqrt_price, expected);
    }
}
