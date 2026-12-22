//! The largest input `get_limits` reports.
//!
//! The pair's acceptance is not monotone in the input. Near the top, EV/WETH selling EV at Arbitrum
//! block 529476092 accepts 29820195981163480216147, refuses the next three inputs and accepts the
//! two after them (`eth_call` of `swapWithHint`); at the bottom, a pair can refuse an input between
//! two it accepts. So a bisection ends at an edge, not always at the largest accepted input, and a
//! search over inputs asks the pair which it takes rather than assume them all taken below a bound.

/// How many inputs below an edge [`max_input`] looks for two consecutive accepted ones.
const RAGGED_WINDOW: u128 = 256;

/// An input near the largest one `accepts` takes, whose successor it takes too:
///
/// 1. the largest `uint128` if it is accepted;
/// 2. else the edge [`edge_below`] finds under it, down to 1;
/// 3. the first two consecutive accepted inputs under the edge, within [`RAGGED_WINDOW`] of it; the
///    edge when there are none.
///
/// `None` when halving finds no accepted input.
pub(super) fn max_input(accepts: impl Fn(u128) -> bool) -> Option<u128> {
    let edge = edge_below(1, u128::MAX, &accepts)?;
    if edge == u128::MAX {
        return Some(edge);
    }
    // whether the input above the candidate is accepted, as the edge is
    let mut above_accepted = true;
    for candidate in (edge.saturating_sub(RAGGED_WINDOW)..edge).rev() {
        let accepted = accepts(candidate);
        if accepted && above_accepted {
            return Some(candidate);
        }
        above_accepted = accepted;
    }
    Some(edge)
}

/// An input from `floor` to `top` that `holds` holds for: `top` if it holds there, else an edge
/// under it, one it holds for whose successor it does not. Halving from `top` asks the inputs
/// above `floor` down to the first it holds for, else `floor`; bisecting then goes up to the edge.
/// `None` when `top` is under `floor`, or when neither halving nor `floor` finds an input. A hole
/// under the edge, inputs it does not hold for between ones it does, can end the bisection below
/// the largest input it holds for.
pub(super) fn edge_below(floor: u128, top: u128, holds: impl Fn(u128) -> bool) -> Option<u128> {
    if top < floor {
        return None;
    }
    if holds(top) {
        return Some(top);
    }
    let mut refused = top;
    let mut edge = top >> 1;
    while edge > floor && !holds(edge) {
        refused = edge;
        edge >>= 1;
    }
    if edge <= floor {
        if floor >= refused || !holds(floor) {
            return None;
        }
        edge = floor;
    }
    while refused - edge > 1 {
        let mid = edge + (refused - edge) / 2;
        if holds(mid) {
            edge = mid;
        } else {
            refused = mid;
        }
    }
    Some(edge)
}

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::*;

    /// The largest input EV/WETH accepts at that block.
    const TOP: u128 = 29820195981163480216152;
    /// The first input halving asks.
    const HALF: u128 = u128::MAX >> 1;
    /// The input halving stops at on a pair that accepts everything up to it.
    const HALVED: u128 = (1 << 20) - 1;
    /// The input the first bisection step then asks.
    const STEP: u128 = 3 * (1 << 19) - 1;

    /// Accepts the inputs of the ranges `accepted` lists, bounds included.
    fn accepting(accepted: &[(u128, u128)]) -> impl Fn(u128) -> bool + '_ {
        |amount| {
            accepted
                .iter()
                .any(|(low, high)| (*low..=*high).contains(&amount))
        }
    }

    #[rstest]
    #[case::up_to_an_edge(&[(1, 1_000_000_007)], Some(1_000_000_006))]
    #[case::everything(&[(1, u128::MAX)], Some(u128::MAX))]
    #[case::nothing(&[(0, 0)], None)]
    #[case::one_wei(&[(1, 1)], Some(1))]
    #[case::the_first_half(&[(HALF - 1, HALF)], Some(HALF - 1))]
    #[case::a_hole_at_the_bottom(&[(17, 17), (101, 200)], Some(199))]
    #[case::ev_weth(&[(1, TOP - 10), (TOP - 8, TOP - 5), (TOP - 1, TOP)], Some(TOP - 11))]
    #[case::an_isolated_edge(&[(1, HALVED), (STEP, STEP)], Some(STEP))]
    #[case::a_refused_predecessor(&[(1, HALVED), (STEP - 3, STEP - 2), (STEP, STEP)], Some(STEP - 3))]
    #[case::the_end_of_the_window(
        &[(1, HALVED), (STEP - 256, STEP - 255), (STEP, STEP)],
        Some(STEP - 256)
    )]
    #[case::past_the_window(&[(1, HALVED), (STEP - 257, STEP - 256), (STEP, STEP)], Some(STEP))]
    fn test_max_input(#[case] accepted: &[(u128, u128)], #[case] expected: Option<u128>) {
        assert_eq!(max_input(accepting(accepted)), expected);
    }

    /// The search never answers under `floor` nor over `top`, and asks `floor` when halving passes
    /// it.
    #[rstest]
    #[case::the_top(&[(1, 1_000)], 1, 600, Some(600))]
    #[case::the_floor_at_the_top(&[(1, 1_000)], 600, 600, Some(600))]
    #[case::a_floor_above_the_top(&[(1, 1_000)], 601, 600, None)]
    #[case::halving_past_the_floor(&[(5, 5), (40, 50)], 40, 1_000, Some(50))]
    #[case::halving_past_an_island(&[(5, 5), (40, 50)], 1, 1_000, None)]
    #[case::a_refused_floor(&[(60, 70)], 40, 1_000, Some(70))]
    #[case::only_under_the_floor(&[(1, 30)], 40, 1_000, None)]
    fn test_edge_below(
        #[case] accepted: &[(u128, u128)],
        #[case] floor: u128,
        #[case] top: u128,
        #[case] expected: Option<u128>,
    ) {
        assert_eq!(edge_below(floor, top, accepting(accepted)), expected);
    }
}
