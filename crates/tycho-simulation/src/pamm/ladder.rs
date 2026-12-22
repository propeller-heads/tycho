//! A cumulative ladder: how much a pAMM pays for each total input, from points the venue states
//! or that a feed samples, priced between them by linear interpolation.

use num_bigint::BigUint;
use num_traits::Zero;
use serde::{Deserialize, Serialize};

/// One rung of a cumulative ladder: in total, `input` of the token sold buys `output` of the
/// token bought.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Rung {
    input: BigUint,
    output: BigUint,
}

/// A cumulative ladder whose inputs and outputs both rise strictly from zero, so every input up
/// to the last rung's prices to one output. Empty when the side does not trade. Deserializing
/// runs the same check as [`Ladder::new`].
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "Vec<Rung>", into = "Vec<Rung>")]
pub struct Ladder(Vec<Rung>);

impl TryFrom<Vec<Rung>> for Ladder {
    type Error = String;

    fn try_from(rungs: Vec<Rung>) -> Result<Self, Self::Error> {
        let mut previous = (BigUint::ZERO, BigUint::ZERO);
        for (index, rung) in rungs.iter().enumerate() {
            if rung.input <= previous.0 || rung.output <= previous.1 {
                return Err(format!(
                    "level {index} ({} -> {}) does not rise above ({} -> {})",
                    rung.input, rung.output, previous.0, previous.1
                ));
            }
            previous = (rung.input.clone(), rung.output.clone());
        }
        Ok(Ladder(rungs))
    }
}

impl From<Ladder> for Vec<Rung> {
    fn from(ladder: Ladder) -> Self {
        ladder.0
    }
}

impl Ladder {
    /// A ladder from `(cumulative input, cumulative output)` pairs; fails unless both rise
    /// strictly from zero.
    pub fn new(levels: Vec<(BigUint, BigUint)>) -> Result<Self, String> {
        Ladder::try_from(
            levels
                .into_iter()
                .map(|(input, output)| Rung { input, output })
                .collect::<Vec<_>>(),
        )
    }

    /// The segment `input` falls in, as its two ends; the first starts at zero. `None` past the
    /// last rung. An input on a rung belongs to the segment the rung closes.
    fn segment(&self, input: &BigUint) -> Option<(Rung, &Rung)> {
        let mut start = Rung { input: BigUint::ZERO, output: BigUint::ZERO };
        for rung in &self.0 {
            if *input <= rung.input {
                return Some((start, rung));
            }
            start = rung.clone();
        }
        None
    }

    /// The output `input` buys, interpolated linearly inside its segment and rounded down;
    /// `None` past the last rung.
    pub fn output_for(&self, input: &BigUint) -> Option<BigUint> {
        let (start, end) = self.segment(input)?;
        let progressed = input - &start.input;
        let span_in = &end.input - &start.input;
        let span_out = &end.output - &start.output;
        Some(start.output + progressed * span_out / span_in)
    }

    /// The largest input whose output does not exceed `cap`, and that output; zero for both when
    /// no input buys anything under the cap.
    pub fn max_input_within(&self, cap: &BigUint) -> (BigUint, BigUint) {
        let (input, output) = self.max_input_within_unchecked(cap);
        if output.is_zero() {
            return (BigUint::ZERO, BigUint::ZERO);
        }
        (input, output)
    }

    fn max_input_within_unchecked(&self, cap: &BigUint) -> (BigUint, BigUint) {
        let mut start = Rung { input: BigUint::ZERO, output: BigUint::ZERO };
        for rung in &self.0 {
            if rung.output > *cap {
                // Inside this segment, `output_for(start.input + d)` is
                // `start.output + floor(d * span_out / span_in)`, which stays at or below the cap
                // for every `d` with `d * span_out < (cap - start.output + 1) * span_in`.
                let span_in = &rung.input - &start.input;
                let span_out = &rung.output - &start.output;
                let headroom = cap - &start.output + 1u8;
                let progressed = (headroom * &span_in - 1u8) / &span_out;
                let input = &start.input + progressed;
                let output = self
                    .output_for(&input)
                    .unwrap_or_default();
                return (input, output);
            }
            start = rung.clone();
        }
        (start.input, start.output)
    }

    /// The segment the next unit of input after `filled` is priced in, as `(input, output)`
    /// spans; `None` once the ladder is used up.
    pub fn marginal_segment(&self, filled: &BigUint) -> Option<(BigUint, BigUint)> {
        let mut start = Rung { input: BigUint::ZERO, output: BigUint::ZERO };
        for rung in &self.0 {
            if *filled < rung.input {
                return Some((&rung.input - &start.input, &rung.output - &start.output));
            }
            start = rung.clone();
        }
        None
    }

    /// The first rung as `(input, output)`; `None` for an empty ladder.
    pub fn first_rung(&self) -> Option<(&BigUint, &BigUint)> {
        self.0
            .first()
            .map(|rung| (&rung.input, &rung.output))
    }

    /// The last rung as `(input, output)`, the most the ladder takes; `None` for an empty ladder.
    pub fn last_rung(&self) -> Option<(&BigUint, &BigUint)> {
        self.0
            .last()
            .map(|rung| (&rung.input, &rung.output))
    }
}

/// Builders the tests of the ladder and of the feeds that use it share.
#[cfg(test)]
pub mod test_support {
    use num_bigint::BigUint;

    use super::Ladder;

    pub fn big(value: u128) -> BigUint {
        BigUint::from(value)
    }

    /// `levels` as a ladder of `(cumulative input, cumulative output)`.
    pub fn ladder(levels: &[(u128, u128)]) -> Ladder {
        Ladder::new(
            levels
                .iter()
                .map(|(input, output)| (big(*input), big(*output)))
                .collect(),
        )
        .unwrap()
    }
}

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::{test_support::*, *};

    const ONE_WETH: u128 = 1_000_000_000_000_000_000;

    /// 1 WETH buys 3,000 USDC, then 2 more buy 5,970 (2,985 each).
    const BIDS: [(u128, u128); 2] = [(ONE_WETH, 3_000_000_000), (3 * ONE_WETH, 8_970_000_000)];

    /// Inside the second segment each WETH buys 2,985.
    #[rstest]
    #[case::inside_the_first_segment(ONE_WETH / 2, 1_500_000_000)]
    #[case::on_the_first_rung(ONE_WETH, 3_000_000_000)]
    #[case::inside_the_last_segment(2 * ONE_WETH, 5_985_000_000)]
    #[case::on_the_last_rung(3 * ONE_WETH, 8_970_000_000)]
    #[case::rounded_down(1, 0)]
    fn ladders_interpolate_inside_their_segments(#[case] input: u128, #[case] output: u128) {
        assert_eq!(ladder(&BIDS).output_for(&big(input)), Some(big(output)));
    }

    #[test]
    fn a_ladder_prices_nothing_past_its_last_rung() {
        assert_eq!(ladder(&BIDS).output_for(&big(3 * ONE_WETH + 1)), None);
    }

    #[rstest]
    #[case::input_falls(vec![(2, 10), (1, 20)])]
    #[case::input_repeats(vec![(1, 10), (1, 20)])]
    #[case::output_repeats(vec![(1, 10), (2, 10)])]
    #[case::starts_at_zero_input(vec![(0, 10)])]
    #[case::starts_at_zero_output(vec![(10, 0)])]
    fn a_ladder_that_does_not_rise_strictly_is_refused(#[case] levels: Vec<(u128, u128)>) {
        let levels = levels
            .into_iter()
            .map(|(input, output)| (big(input), big(output)))
            .collect();

        assert!(Ladder::new(levels).is_err());
    }

    #[test]
    fn a_ladder_that_does_not_rise_strictly_does_not_deserialize() {
        let json = r#"[{"input":[2],"output":[10]},{"input":[1],"output":[20]}]"#;

        assert!(serde_json::from_str::<Ladder>(json).is_err());
    }
}
