//! The exact fill inside one depth bin, as Metric's "Estimate a fill from depth" page gives it.
//!
//! A bin's price moves in a straight line with the output it pays, from an opening price to the
//! closing `price` of its depth level. The proportional share of a bin is a lower bound on what an
//! order that ends inside it receives; this module prices the part the order takes along that line.
//! Every bin before the one the order ends in is crossed whole, by the caller.

use num_bigint::BigUint;
use num_traits::{One, Zero};

use crate::book::sim;

/// The side of the book an order walks: bids sell token0, asks buy it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum BookSide {
    Bids,
    Asks,
}

/// One depth bin: the input and output it adds, and its closing price (Q64.64).
#[derive(Clone, Copy)]
pub(super) struct Bin<'a> {
    pub(super) input: &'a BigUint,
    pub(super) output: &'a BigUint,
    pub(super) price: &'a BigUint,
}

/// The output of the part of `bin` that `remaining` input buys, from the bin's own curve, or `None`
/// when the depth does not describe a straight-line bin and the proportional share applies.
///
/// `decimals` are the token0 and token1 decimals. `remaining` must be less than the bin's input.
pub(super) fn exact_fill_inside_bin(
    bin: Bin<'_>,
    side: BookSide,
    remaining: &BigUint,
    decimals: (u32, u32),
) -> Option<BigUint> {
    if remaining.is_zero() {
        return Some(BigUint::ZERO);
    }
    let extra = bin_extra_input(bin, side, decimals)?;
    let low = lowest_price(bin, side, &extra)?;
    let estimate = match side {
        BookSide::Asks => output_for_input_on_asks(bin, &extra, remaining),
        BookSide::Bids => output_for_input_on_bids(bin, &extra, remaining),
    };
    let margin = margin(&estimate, &low);
    let margined = if estimate > margin { estimate - margin } else { BigUint::ZERO };
    let proportional_floor = bin.output * remaining / bin.input;
    Some(
        margined
            .max(proportional_floor)
            .min(bin.output.clone()),
    )
}

/// The price of the next unit once `remaining` input is taken inside `bin`, in token1 per token0
/// and human units: output per input on bids, input per output on asks.
///
/// The slope of the bin's curve where it is a positive number, otherwise the bin's average price.
/// The average applies to a bin the walk does not price along a curve (no curve, or a curve that
/// opens at a price of zero, as on an ask bin closing at twice its input), to a bid bin the fill
/// has entered past `I - E` (see `bid_marginal_price`), and to a steep bid bin, where the walk's
/// fill falls as its input grows and the slope turns negative.
pub(super) fn price_inside_bin(
    bin: Bin<'_>,
    side: BookSide,
    remaining: &BigUint,
    decimals: (u32, u32),
) -> f64 {
    marginal_price_inside_bin(bin, side, remaining, decimals)
        .filter(|price| price.is_finite() && *price > 0.0)
        .unwrap_or_else(|| average_price(bin, side, decimals))
}

/// The bin's average price, in token1 per token0 and human units.
pub(super) fn average_price(bin: Bin<'_>, side: BookSide, decimals: (u32, u32)) -> f64 {
    let (input_decimals, output_decimals) = input_output_decimals(side, decimals);
    let input = sim::to_human(bin.input, input_decimals);
    let output = sim::to_human(bin.output, output_decimals);
    match side {
        BookSide::Bids => output / input,
        BookSide::Asks => input / output,
    }
}

/// The decimals of the token `side` takes in and of the token it pays out.
fn input_output_decimals(side: BookSide, (decimals0, decimals1): (u32, u32)) -> (u32, u32) {
    match side {
        BookSide::Bids => (decimals0, decimals1),
        BookSide::Asks => (decimals1, decimals0),
    }
}

/// The slope of the bin's curve at `remaining` input, or `None` where the walk does not price the
/// bin along its curve, or the bid walk pays the proportional share there.
///
/// On asks `exact_fill_inside_bin` solves `(I - E)·t + E·t² = in` for `t = x / O`, so the price
/// is the slope `((I - E) + 2·E·t) / O`, which is `sqrt((I - E)² + 4·E·in) / O`.
fn marginal_price_inside_bin(
    bin: Bin<'_>,
    side: BookSide,
    remaining: &BigUint,
    decimals: (u32, u32),
) -> Option<f64> {
    let extra = bin_extra_input(bin, side, decimals)?;
    // `exact_fill_inside_bin` takes the proportional share where this is zero.
    lowest_price(bin, side, &extra)?;
    match side {
        BookSide::Asks => {
            let (input_decimals, output_decimals) = input_output_decimals(side, decimals);
            let net = sim::to_human(&(bin.input - &extra), input_decimals);
            let extra = sim::to_human(&extra, input_decimals);
            let remaining = sim::to_human(remaining, input_decimals);
            let bin_output = sim::to_human(bin.output, output_decimals);
            Some((net * net + 4.0 * extra * remaining).sqrt() / bin_output)
        }
        BookSide::Bids => {
            let decimals = input_output_decimals(side, decimals);
            bid_marginal_price(bin, &extra, remaining, decimals)
        }
    }
}

/// The slope of the walk's bid fill at `remaining` input. The walk pays its guess
/// `G = O·r / (I - E)` while the guess costs at most `r`, so the slope is `O / (I - E)`, and
/// `G·r / C(G)` otherwise, so the slope is that expression's derivative.
///
/// On the continuous curve `C(G)` exceeds `r` for every positive `r`. The walk floors its guess,
/// so the guess costs at most `r` for a dust fill, and at the bin's boundary, where `r` is zero
/// and the slope is the bin's opening price.
///
/// `None` when the next raw unit of input takes the guess to the bin's whole output. The walk
/// clamps the guess there, and for any `remaining` from `I - E` up to the bin's input it pays the
/// proportional share `O·r/I`, the bin's average price. Metric's estimate does the same for an
/// exact input on bids
/// (<https://docs.metric.xyz/integrate/integrate-metric-liquidity/estimate-a-fill-from-depth>).
/// The marginal price therefore changes at `r = I - E`: the slope just below it comes from the
/// correction, and the slope from it on is `O / I`. A bin whose `I - E` is one raw unit is in
/// this tail from its boundary on.
fn bid_marginal_price(
    bin: Bin<'_>,
    extra: &BigUint,
    remaining: &BigUint,
    (input_decimals, output_decimals): (u32, u32),
) -> Option<f64> {
    let (next_guess, _) = bid_guess_and_cost(bin, extra, &(remaining + 1u8));
    if next_guess == *bin.output {
        return None;
    }
    let (guess, cost) = bid_guess_and_cost(bin, extra, remaining);
    let net = sim::to_human(&(bin.input - extra), input_decimals);
    let bin_output = sim::to_human(bin.output, output_decimals);
    let opening_slope = bin_output / net;
    if cost <= *remaining {
        return Some(opening_slope);
    }
    let remaining = sim::to_human(remaining, input_decimals);
    let guess = sim::to_human(&guess, output_decimals);
    let cost = sim::to_human(&cost, input_decimals);
    let extra = sim::to_human(extra, input_decimals);
    let cost_slope = bid_input_slope(net, extra, bin_output, guess);
    Some(
        (opening_slope * remaining + guess) / cost -
            remaining * guess * cost_slope * opening_slope / (cost * cost),
    )
}

/// The derivative in `taken` of the input the pool charges for `taken` output of the bin on bids,
/// the continuous form of `bid_input_for_output`, in human units. `net` is `I - E`.
fn bid_input_slope(net: f64, extra: f64, bin_output: f64, taken: f64) -> f64 {
    // `(I + E)·O`, the scale `bid_input_for_output` measures `taken` against.
    let scale = (net + 2.0 * extra) * bin_output;
    let numerator =
        scale * scale - 2.0 * extra * scale * taken + 2.0 * extra * extra * taken * taken;
    let denominator = scale - 2.0 * extra * taken;
    net * numerator / (bin_output * denominator * denominator)
}

/// `E`: what the whole bin would cost at its closing price, minus what it costs, the bin's
/// curvature. `None` when `E` is not positive, or is too large for a straight-line bin of that
/// side.
fn bin_extra_input(bin: Bin<'_>, side: BookSide, decimals: (u32, u32)) -> Option<BigUint> {
    let closing = closing_input(bin, side, decimals)?;
    let input = bin.input;
    if closing <= *input {
        return None;
    }
    let two_inputs = input * 2u8;
    let in_range = match side {
        BookSide::Asks => closing <= two_inputs,
        BookSide::Bids => closing < two_inputs,
    };
    in_range.then(|| closing - input)
}

/// What the whole bin would cost at its closing price, in input raw units.
fn closing_input(
    bin: Bin<'_>,
    side: BookSide,
    (decimals0, decimals1): (u32, u32),
) -> Option<BigUint> {
    let fixed_point = BigUint::one() << 64usize;
    let scale0 = BigUint::from(10u8).pow(decimals0);
    let scale1 = BigUint::from(10u8).pow(decimals1);
    match side {
        BookSide::Asks => Some(bin.output * bin.price * &scale1 / (fixed_point * scale0)),
        BookSide::Bids => {
            let price_in_token1 = bin.price * &scale1;
            if price_in_token1.is_zero() {
                return None;
            }
            Some(bin.output * fixed_point * scale0 / price_in_token1)
        }
    }
}

/// The lowest price in the bin, which sizes the rounding margin: the opening price on asks, where
/// the price rises through the bin, and the closing price on bids, where it falls.
fn lowest_price(bin: Bin<'_>, side: BookSide, extra: &BigUint) -> Option<BigUint> {
    let low = match side {
        BookSide::Asks => bin.price * (bin.input - extra) / (bin.input + extra),
        BookSide::Bids => bin.price.clone(),
    };
    (!low.is_zero()).then_some(low)
}

/// The margin Metric's own rounding can move an estimate by: two grid steps at the lowest price,
/// plus one unit.
fn margin(estimate: &BigUint, low: &BigUint) -> BigUint {
    ((estimate * 2u8 + low - BigUint::one()) / low) + BigUint::one()
}

/// Exact input on asks: solves `(I - E)·x + E·x² = r` for the output `x` with 64 fractional bits,
/// rounding the root up, then floors the result.
fn output_for_input_on_asks(bin: Bin<'_>, extra: &BigUint, remaining: &BigUint) -> BigUint {
    let scaled = (bin.input - extra) << 64usize;
    let root = ceil_sqrt(&(&scaled * &scaled + ((extra * remaining) << 130usize)));
    ((remaining << 65usize) * bin.output) / (scaled + root)
}

/// Exact input on bids: fills at the opening price, then corrects once against the cost the pool
/// charges for that output, as the pool does.
fn output_for_input_on_bids(bin: Bin<'_>, extra: &BigUint, remaining: &BigUint) -> BigUint {
    let (guess, cost) = bid_guess_and_cost(bin, extra, remaining);
    if cost <= *remaining {
        guess
    } else {
        guess * remaining / cost
    }
}

/// The walk's first fill on bids: the output `remaining` buys at the bin's opening price, at most
/// the bin's output, and the input the pool charges for that output.
fn bid_guess_and_cost(bin: Bin<'_>, extra: &BigUint, remaining: &BigUint) -> (BigUint, BigUint) {
    let guess = ((bin.output * remaining) / (bin.input - extra)).min(bin.output.clone());
    let cost = bid_input_for_output(bin, extra, &guess);
    (guess, cost)
}

/// The input the pool charges for `output` of the bin on bids, rounded up.
fn bid_input_for_output(bin: Bin<'_>, extra: &BigUint, output: &BigUint) -> BigUint {
    let net = bin.input - extra;
    let high = bin.input + extra;
    let numerator = output * &net * (&high * bin.output - extra * output);
    let denominator = bin.output * (&high * bin.output - extra * output * 2u8);
    if denominator.is_zero() {
        return BigUint::ZERO;
    }
    (numerator + &denominator - BigUint::one()) / denominator
}

/// The smallest integer whose square is at least `value`.
fn ceil_sqrt(value: &BigUint) -> BigUint {
    let root = value.sqrt();
    if &root * &root < *value {
        root + BigUint::one()
    } else {
        root
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixed(value: u128) -> BigUint {
        BigUint::from(value)
    }

    /// An ask bin that pays 100 000 output for 100 000 input, closing at 1.25 (exact in Q64.64).
    /// Its price opens at 0.75, so the first 50 000 of output cost 0.875 each on average: 43 750.
    /// The estimate is exactly 50 000 before the two-unit margin.
    #[test]
    fn asks_bin_is_priced_along_its_straight_line() {
        let input = fixed(100_000);
        let output = fixed(100_000);
        let closing = fixed(5) << 62usize;
        let bin = Bin { input: &input, output: &output, price: &closing };

        let inside = exact_fill_inside_bin(bin, BookSide::Asks, &fixed(43_750), (0, 0));

        assert_eq!(inside, Some(fixed(49_998)));
    }

    /// A bin whose closing price implies no extra cost over its input has no curve to follow, so
    /// the caller falls back to the proportional share.
    #[test]
    fn flat_bin_has_no_exact_fill() {
        let input = fixed(100_000);
        let output = fixed(100_000);
        let flat = BigUint::one() << 64usize;
        let bin = Bin { input: &input, output: &output, price: &flat };

        assert_eq!(exact_fill_inside_bin(bin, BookSide::Asks, &fixed(47_500), (0, 0)), None);
    }

    /// An ask bin closing at exactly twice its input has `E = I`, so its curve opens at a price of
    /// zero and the walk charges it pro rata. Inside it the next unit is priced at the bin's
    /// average, at its boundary and past it.
    #[rstest::rstest]
    #[case::at_the_boundary(0)]
    #[case::inside(50_000)]
    fn ask_bin_opening_at_zero_is_priced_at_its_average(#[case] remaining: u128) {
        let input = fixed(100_000);
        let output = fixed(100_000);
        let closing = fixed(2) << 64usize;
        let bin = Bin { input: &input, output: &output, price: &closing };

        assert_eq!(price_inside_bin(bin, BookSide::Asks, &fixed(remaining), (0, 0)), 1.0);
    }

    /// A bid bin whose `I - E` is one raw unit: the walk's guess reaches the bin's whole output
    /// from the first unit of input, so even at the bin's boundary the next unit is priced at the
    /// bin's average, not at the opening price `O / 1`.
    #[test]
    fn bid_bin_one_unit_short_of_twice_its_input_is_priced_at_its_average() {
        let input = fixed(100_000);
        let output = fixed(199_999);
        let closing = BigUint::one() << 64usize;
        let bin = Bin { input: &input, output: &output, price: &closing };

        assert_eq!(price_inside_bin(bin, BookSide::Bids, &BigUint::ZERO, (0, 0)), 1.99999);
    }
}
