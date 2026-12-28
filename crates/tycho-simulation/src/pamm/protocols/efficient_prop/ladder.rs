//! One side of a listing as the door quoted it: exact outputs at sampled input sizes, and what
//! may be quoted between them.

use std::collections::BTreeMap;

use alloy::primitives::{U256, U512};
use serde::{Deserialize, Serialize};
use tycho_common::simulation::errors::SimulationError;

use crate::{
    evm::protocol::utils::solidity_math::mul_div,
    pamm::protocols::efficient_prop::{
        steps::{RungGas, StepGasClass},
        walk::SideWalk,
    },
};

/// The door's quotes on one side at increasing input sizes: `(amount in, amount out)`, strictly
/// increasing in both. Empty where the side quoted nothing.
///
/// Between two neighbouring samples it quotes their chord, rounded down, at [`MAX_LEVEL_ENDS`]
/// units of input less than the amount: the most the front's rounding of each level's input can
/// take between them. That is a lower bound on the fill wherever the output is concave in the
/// input but for that rounding. The door rounds each output down too, so the samples of such an
/// output can show a chord a little steeper than the one before it; past what the two roundings
/// explain, the output is not concave there, and the stretch quotes the smaller sample's output
/// instead, which an output that grows with the input never undercuts.
///
/// On a credit listing the samples are two runs: the sizes its pool's custody fills, then the
/// sizes its credit route fills, each at the door's own quote. The output may step where the
/// route takes over, so nothing is quoted strictly between the two runs, and each run's chords
/// are judged on its own samples.
///
/// A side of a listing that reads no price print may carry the front's own
/// walk of it ([`SideWalk`]): between its smallest and largest samples it then quotes what that
/// walk pays, to the base unit, in place of the chord. The walk is kept only where it pays exactly
/// what the door quoted at every sample ([`Self::with_walk`]), and a ladder read back holds it to
/// that again.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "LadderWire", into = "LadderWire")]
pub(super) struct Ladder {
    points: Vec<(U256, U256)>,
    /// Per stretch (between point `i` and `i + 1`): whether it quotes the chord or holds the
    /// output of point `i`.
    chords: Vec<bool>,
    /// The index of the first point the credit route fills: those before it fill inside the
    /// pool's custody, those from it through the route. `None` where every point fills inside
    /// custody, as on every listing without a credit mode.
    route_from: Option<usize>,
    /// Per-point gas resolved from `swapSteps` when the pool answers `swapSteps` (`bit 255 == 1`);
    /// `None` on legacy pools without `swapSteps` and on non-credit listings.
    point_gas: Option<Vec<u64>>,
    /// Indices where another lender step, a size left out or an unstable boundary split the ladder
    /// into a fresh run: no chord is interpolated across these boundaries. Within a run a span
    /// between two samples of different charges takes the lower one.
    step_breaks: Vec<usize>,
    /// The front's walk of the side, which pays exactly every sample: what it quotes between them.
    walk: Option<SideWalk>,
}

/// A ladder as it is serialized: its points alone where every one fills inside custody, with the
/// index of its first routed point where it routes, with per-point gas where `swapSteps` priced
/// each rung, and with its walk where it carries one.
#[derive(Serialize, Deserialize)]
#[serde(untagged)]
enum LadderWire {
    Custody(Vec<(U256, U256)>),
    SteppedWithGas {
        points: Vec<(U256, U256)>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        route_from: Option<usize>,
        point_gas: Vec<u64>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        step_breaks: Vec<usize>,
    },
    Stepped {
        points: Vec<(U256, U256)>,
        route_from: usize,
    },
    Walked {
        points: Vec<(U256, U256)>,
        walk: SideWalk,
    },
}

/// Neighbouring samples of a side, `(amount in, amount out)`, whose fills take one path.
type Run = [(U256, U256)];

/// The path a fill takes, which its gas follows: inside its pool's custody, through the pool's
/// credit route, or at an explicit fork-measured gas figure resolved from `swapSteps`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum FillPath {
    Custody,
    Route,
    StepGas(u64),
}

/// Why a ladder does not quote an amount.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Refusal {
    /// The side quoted nothing.
    Empty,
    /// Below the smallest sampled size: the door's minimum is not known below it.
    BelowSmallest(U256),
    /// Above the largest sampled size, the largest the door quoted at the read. What
    /// it carries is the side's limit ([`Ladder::limit`]) and the path of its fill, zero on a side
    /// with none.
    AboveLargest { amount_in: U256, amount_out: U256, path: FillPath },
    /// Between the largest size a credit listing's custody fills and the smallest its route was
    /// sampled at, where the output may step: neither sample bounds a fill there. The most a
    /// solver is told custody takes ([`most_sent`]) and its output ride along, zero where custody
    /// was sampled at one size.
    AcrossStep { custody_most: U256, custody_out: U256, route_least: U256 },
    /// Between two runs separated by an output drop at a gas-class transition: no chord is
    /// interpolated across the drop, and the limit of the run before it rides along.
    AcrossGasStep { prev_most: U256, prev_out: U256, prev_path: FillPath, next_least: U256 },
}

impl Ladder {
    /// Fails for points that are not strictly increasing in both input and output, and for a
    /// first routed point past the last point.
    pub(super) fn new(
        points: Vec<(U256, U256)>,
        route_from: Option<usize>,
    ) -> Result<Self, String> {
        Self::new_with_steps(points, route_from, None, Vec::new())
    }

    /// Fails for non-increasing points, an out-of-range `route_from`, a `point_gas` vector whose
    /// length differs from `points` or contains zero, or invalid `step_breaks`.
    pub(super) fn new_with_steps(
        points: Vec<(U256, U256)>,
        route_from: Option<usize>,
        point_gas: Option<Vec<u64>>,
        step_breaks: Vec<usize>,
    ) -> Result<Self, String> {
        if points
            .first()
            .is_some_and(|(input, output)| input.is_zero() || output.is_zero())
        {
            return Err("a sample of zero input or output".into());
        }
        for pair in points.windows(2) {
            let ((a0, o0), (a1, o1)) = (pair[0], pair[1]);
            if a1 <= a0 || o1 <= o0 {
                return Err(format!("samples ({a0}, {o0}) and ({a1}, {o1}) do not both increase"));
            }
        }
        if let Some(from) = route_from.filter(|&from| from >= points.len()) {
            return Err(format!("a first routed point {from} past the {} points", points.len()));
        }
        if let Some(ref gases) = point_gas {
            if gases.len() != points.len() {
                return Err(format!(
                    "point_gas length {} does not match {} points",
                    gases.len(),
                    points.len()
                ));
            }
            if gases.contains(&0) {
                return Err("a sample with zero gas".into());
            }
        }
        let mut prev_break = 0usize;
        for &brk in &step_breaks {
            if brk == 0 || brk >= points.len() || brk <= prev_break || route_from == Some(brk) {
                return Err(format!("invalid step break {brk} for {} points", points.len()));
            }
            prev_break = brk;
        }
        // Each run's first stretch quotes its chord, having none before it to be judged against;
        // stretches across run breaks are never quoted.
        let starts_run = |i: usize| i == 0 || route_from == Some(i) || step_breaks.contains(&i);
        let mut chords = Vec::with_capacity(points.len().saturating_sub(1));
        for i in 0..points.len().saturating_sub(1) {
            let concave = starts_run(i) || !steeper(&points[i - 1..=i + 1]);
            chords.push(concave);
        }
        Ok(Self { points, chords, route_from, point_gas, step_breaks, walk: None })
    }

    /// The ladder quoting `walk` between its samples: fails where no listing has the walk's step
    /// base or offset, the ladder routes or has no sample, or `walk` does not take some sample's
    /// input whole for exactly the door's output there, and the ladder is then left to its chords.
    pub(super) fn with_walk(mut self, walk: SideWalk) -> Result<Self, String> {
        if !walk.in_range() {
            return Err(format!(
                "no listing has a step base of {} ppm and an offset of {} ppm",
                walk.step_base_ppm, walk.offset_ppm
            ));
        }
        if self.route_from.is_some() ||
            self.point_gas.is_some() ||
            !self.step_breaks.is_empty() ||
            self.points.is_empty()
        {
            return Err("a side that routes, or quoted nothing, is not walked".into());
        }
        if let Some((input, output)) = self
            .points
            .iter()
            .find(|&&(input, output)| walk.walk(input) != Some((input, output)))
        {
            return Err(format!(
                "the door quoted {output} for {input}, and the walk pays {:?}",
                walk.walk(*input)
            ));
        }
        self.walk = Some(walk);
        Ok(self)
    }

    /// The ladder of `samples`, `(size, output or None where the door refused it)`, in
    /// increasing size: the run of answered sizes from the smallest one, ending at the first
    /// refused size or the first output that falls. Nothing past that end is quoted, so a door
    /// that refuses a middle size is not quoted beyond it. Of two sizes paying the same, the larger
    /// stands: a chord from the smaller could quote more than the door. On a credit listing, every
    /// size at or above `route_from` fills through the credit route and every one below it inside
    /// the pool's custody (`None` where none routes), and the first routed sizes, as long as they
    /// pay no more than custody's last, are left out.
    pub(super) fn from_samples(samples: &[(U256, Option<U256>)], route_from: Option<U256>) -> Self {
        let routed = |input: U256| route_from.is_some_and(|least| input >= least);
        let mut points: Vec<(U256, U256)> = Vec::new();
        for &(input, output) in samples {
            match (output, points.last_mut()) {
                (None, Some(_)) => break,
                (None, None) => {}
                (Some(output), None) if input.is_zero() || output.is_zero() => {}
                (Some(output), Some(last))
                    if output <= last.1 && routed(input) && !routed(last.0) => {}
                (Some(output), Some(last)) if input <= last.0 || output < last.1 => break,
                (Some(output), Some(last)) if output == last.1 => last.0 = input,
                (Some(output), _) => points.push((input, output)),
            }
        }
        let route_from = route_from
            .map(|least| points.partition_point(|&(input, _)| input < least))
            .filter(|&from| from < points.len());
        Self::new(points, route_from).expect("the run kept is strictly increasing")
    }

    /// The ladder of `samples`, by what `swapSteps` said of each where its pool answers it
    /// (`rung_gas`).
    pub(super) fn of(
        samples: &[(U256, Option<U256>)],
        route_from: Option<U256>,
        rung_gas: Option<&BTreeMap<U256, RungGas>>,
        holes: bool,
    ) -> Self {
        match rung_gas {
            Some(rung_gas) => Self::from_stepped_samples(samples, route_from, rung_gas, holes),
            None => Self::from_samples(samples, route_from),
        }
    }

    /// The ladder of `samples` with per-sample resolution ([`RungGas`]) from `swapSteps`.
    ///
    /// - Any [`RungGas::UnstableBoundary`] sample (filled across the window, but whose `(path,
    ///   step_count, gas)` flipped) is skipped with a `step_break` inserted across it instead of
    ///   truncating higher-size liquidity.
    /// - A change in the number of lender steps starts a fresh run in `step_breaks`, so no chord
    ///   spans one. Another lender operation at the same number does not: the front plans the
    ///   output before its pool picks the operation, so the door pays along the same line, and a
    ///   size between the two samples is charged the lower of their figures ([`Self::quote`]).
    /// - Samples whose output drops or stays flat across a gas-class transition are skipped until
    ///   the new class pays strictly more than the last kept output.
    /// - A refused sample ends the run. Where `holes`, the pool may refuse a size between two that
    ///   it fills. A lender of the pair that gives no loan under a least size (Lista's Moolah) has
    ///   the door refuse the sizes just past the pool's own coins, and some just under the loan a
    ///   swap pays back: of a small loan, where the pledge left over does not cover the least, or
    ///   at a stopped pool. And of two lenders of one pair the first can hold less room than its
    ///   cash and caps say. A refused sample then ends its class, and the run goes on where a
    ///   sample takes another step, with no chord across, nor across any other change of a step.
    ///   The steps are compared, not their charges: beside a dearer lender's step several of
    ///   Lista's share one charge.
    pub(super) fn from_stepped_samples(
        samples: &[(U256, Option<U256>)],
        route_from: Option<U256>,
        rung_gas: &BTreeMap<U256, RungGas>,
        holes: bool,
    ) -> Self {
        let routed = |input: U256| route_from.is_some_and(|least| input >= least);
        let mut points: Vec<(U256, U256)> = Vec::new();
        let mut point_gas: Vec<u64> = Vec::new();
        let mut point_classes: Vec<StepGasClass> = Vec::new();
        let mut step_breaks: Vec<usize> = Vec::new();
        let mut pending_break = false;
        let mut refused = false;

        for &(input, output) in samples {
            if matches!(rung_gas.get(&input), Some(RungGas::UnstableBoundary)) {
                if !points.is_empty() {
                    pending_break = true;
                }
                continue;
            }
            let Some(output) = output else {
                if !points.is_empty() && !holes {
                    break;
                }
                refused = !points.is_empty();
                continue;
            };
            if points.is_empty() && (input.is_zero() || output.is_zero()) {
                continue;
            }
            let Some(&RungGas::Stable { gas, class }) = rung_gas
                .get(&input)
                .filter(|rung| matches!(rung, RungGas::Stable { gas, .. } if *gas > 0))
            else {
                if !points.is_empty() {
                    break;
                }
                continue;
            };
            let Some(last) = points.last_mut() else {
                points.push((input, output));
                point_gas.push(gas);
                point_classes.push(class);
                continue;
            };
            if input <= last.0 {
                break;
            }
            let last_gas = *point_gas
                .last()
                .expect("point_gas matches points");
            let last_class = *point_classes
                .last()
                .expect("point_classes matches points");
            let entering_route = routed(input) && !routed(last.0);
            let gas_changed = gas != last_gas;
            let steps = class.step_count();
            let other_step =
                steps != last_class.step_count() || (holes && steps > 0 && class != last_class);
            if refused && !other_step {
                continue;
            }
            if output <= last.1 {
                if entering_route {
                    continue;
                }
                if pending_break || gas_changed || class != last_class {
                    pending_break = true;
                    continue;
                }
                if output < last.1 {
                    break;
                }
                // Same output within the same gas class: larger input stands.
                last.0 = input;
                continue;
            }
            if (pending_break || other_step || refused) && !entering_route {
                step_breaks.push(points.len());
            }
            pending_break = false;
            refused = false;
            points.push((input, output));
            point_gas.push(gas);
            point_classes.push(class);
        }

        if points.is_empty() {
            return Self::new(Vec::new(), None).expect("empty ladder is valid");
        }
        let route_from = route_from
            .map(|least| points.partition_point(|&(input, _)| input < least))
            .filter(|&from| from < points.len());
        step_breaks.retain(|&brk| route_from != Some(brk));
        Self::new_with_steps(points, route_from, Some(point_gas), step_breaks)
            .expect("the stepped run kept is strictly increasing")
    }

    pub(super) fn is_empty(&self) -> bool {
        self.points.is_empty()
    }

    /// Every sample kept, in increasing size.
    #[cfg(test)]
    pub(super) fn points(&self) -> &[(U256, U256)] {
        &self.points
    }

    /// The smallest sample.
    pub(super) fn first(&self) -> Option<(U256, U256)> {
        self.points.first().copied()
    }

    /// The largest sample: the largest size the door quoted, and its output.
    pub(super) fn last(&self) -> Option<(U256, U256)> {
        self.points.last().copied()
    }

    /// Contiguous `[start, end)` index ranges of each unsplit run in increasing size.
    fn run_ranges(&self) -> Vec<(usize, usize)> {
        if self.points.is_empty() {
            return Vec::new();
        }
        let mut breaks: Vec<usize> = self
            .route_from
            .into_iter()
            .filter(|&from| from > 0)
            .chain(self.step_breaks.iter().copied())
            .collect();
        breaks.sort_unstable();
        breaks.dedup();
        let mut ranges = Vec::with_capacity(breaks.len() + 1);
        let mut start = 0usize;
        for brk in breaks {
            if brk > start {
                ranges.push((start, brk));
            }
            start = brk;
        }
        if start < self.points.len() {
            ranges.push((start, self.points.len()));
        }
        ranges
    }

    /// The neighbouring samples nothing is quoted between, whatever the reason, in increasing size.
    pub(super) fn gaps(&self) -> Vec<(U256, U256)> {
        self.run_ranges()
            .windows(2)
            .map(|runs| (self.points[runs[0].1 - 1].0, self.points[runs[1].0].0))
            .collect()
    }

    /// The most a solver is told the side takes ([`most_sent`]), the output quoted for it and the
    /// path of its fill: the highest run that has one, or `None` where no run does.
    pub(super) fn limit(&self) -> Option<(U256, U256, FillPath)> {
        self.run_ranges()
            .into_iter()
            .rev()
            .find_map(|(start, end)| self.sent(&self.points[start..end]))
    }

    /// The most a solver is told `run` takes, the output quoted for it and the path of its fill.
    fn sent(&self, run: &Run) -> Option<(U256, U256, FillPath)> {
        let input = most_sent(run)?;
        let (output, path) = self.quote(input).ok()?;
        Some((input, output, path))
    }

    /// Contiguous input spans `(low, high)` a solver may be sent to, in ascending order, splitting
    /// on individual sampled rungs, ending each run at the most it is told of ([`most_sent`]) and
    /// skipping unquoted custody-to-route and step-drop gaps.
    ///
    /// Within any single span `[low, high)` the ladder quotes a single chord, a concave walk, or
    /// its lower sample's output. A single-point run emits none.
    pub(super) fn quotable_spans(&self) -> Vec<(U256, U256)> {
        let mut spans = Vec::new();
        for (start, end) in self.run_ranges() {
            let run = &self.points[start..end];
            let Some(most) = most_sent(run) else { continue };
            spans.extend(
                run.windows(2)
                    .map(|pair| (pair[0].0, pair[1].0.min(most)))
                    .filter(|(low, high)| low <= high),
            );
        }
        spans
    }

    /// Whether a point fills through the credit route.
    #[cfg(test)]
    pub(super) fn routes(&self) -> bool {
        self.route_from.is_some()
    }

    /// The path the fill of point `i` takes.
    fn path(&self, i: usize) -> FillPath {
        if let Some(ref gases) = self.point_gas {
            return FillPath::StepGas(gases[i]);
        }
        if self
            .route_from
            .is_some_and(|from| i >= from)
        {
            FillPath::Route
        } else {
            FillPath::Custody
        }
    }

    /// The output for `amount_in`, and the path its fill takes.
    pub(super) fn quote(&self, amount_in: U256) -> Result<(U256, FillPath), Refusal> {
        let (Some(&(first_in, _)), Some(&(last_in, _))) = (self.points.first(), self.points.last())
        else {
            return Err(Refusal::Empty);
        };
        if amount_in < first_in {
            return Err(Refusal::BelowSmallest(first_in));
        }
        if amount_in > last_in {
            let (amount_in, amount_out, path) =
                self.limit()
                    .unwrap_or((U256::ZERO, U256::ZERO, FillPath::Custody));
            return Err(Refusal::AboveLargest { amount_in, amount_out, path });
        }
        // The first sample at or above the amount; the one before it starts the stretch.
        let upper = self
            .points
            .partition_point(|&(input, _)| input < amount_in);
        let (a1, o1) = self.points[upper];
        let path = self.path(upper);
        if a1 == amount_in || upper == 0 {
            return Ok((o1, path));
        }
        let (a0, o0) = self.points[upper - 1];
        if self.route_from == Some(upper) {
            let (custody_most, custody_out, _) = self
                .sent(&self.points[..upper])
                .unwrap_or((U256::ZERO, U256::ZERO, FillPath::Custody));
            return Err(Refusal::AcrossStep { custody_most, custody_out, route_least: a1 });
        }
        if self.step_breaks.contains(&upper) {
            let (prev_most, prev_out, prev_path) = self
                .run_ranges()
                .into_iter()
                .filter(|&(_, end)| end <= upper)
                .rev()
                .find_map(|(start, end)| self.sent(&self.points[start..end]))
                .unwrap_or_else(|| (U256::ZERO, U256::ZERO, self.path(upper - 1)));
            return Err(Refusal::AcrossGasStep { prev_most, prev_out, prev_path, next_least: a1 });
        }
        // Between two samples of different lender operations it is not known which a fill runs: it
        // is charged the lower figure, which is never above its gas.
        let path = match &self.point_gas {
            Some(gases) => FillPath::StepGas(gases[upper - 1].min(gases[upper])),
            None => path,
        };
        // Between two samples a walk that pays every sample pays what the front's fill pays.
        if let Some((taken, output)) = self
            .walk
            .and_then(|walk| walk.walk(amount_in))
        {
            if taken == amount_in {
                return Ok((output, path));
            }
        }
        if !self.chords[upper - 1] {
            return Ok((o0, path));
        }
        // The run is below the stretch's input, so the rise is below its output and cannot
        // overflow; were it to fail, the stretch's lower output is still a floor on the fill.
        let bought = (amount_in - a0).saturating_sub(U256::from(MAX_LEVEL_ENDS));
        Ok((mul_div(bought, o1 - o0, a1 - a0).map_or(o0, |rise| o0 + rise), path))
    }
}

/// The part of a run's largest size a solver is not told of, one in this many: 100 parts per
/// million. The door refuses an input a unit past what the side has left, and tycho-execution
/// writes a split leg's share to the nearest 1/16,777,215 of the whole route, so a leg can arrive
/// up to 0.03 parts per million of the route over the size it was planned at. The last leg takes
/// what the others leave, so it can be over by that much for each of them. The margin holds this
/// for a leg of at least 0.03% of the route for each other leg of the split, 0.12% in a split of
/// five. It does not hold a later hop, which is sent whatever the hop before it paid.
pub(super) const LIMIT_MARGIN: u64 = 10_000;

/// The most a solver is told a run of samples takes: one part in [`LIMIT_MARGIN`] under its
/// largest, rounded down. `None` where that is under its smallest, or for no samples.
fn most_sent(run: &Run) -> Option<U256> {
    let (&(least, _), &(most, _)) = (run.first()?, run.last()?);
    let sent = most - most.div_ceil(U256::from(LIMIT_MARGIN));
    (sent >= least).then_some(sent)
}

/// The most levels' ends one stretch can span: the tier's and each rung's but the last, whose end
/// is the side's total.
const MAX_LEVEL_ENDS: u8 = 16;

/// Whether the second stretch of three points rises faster than the first by more than the
/// door's rounding explains. Each output is the door's rounded down, so it lies less than one unit
/// under the unrounded one, and the door takes each level it finishes for an input rounded up, so
/// up to one unit of input for each level's end the first stretch spans buys nothing. A front's
/// walk so satisfies `(o2 - o1 - 1) / (a2 - a1) <= (o1 - o0 + 1) / (a1 - a0 - MAX_LEVEL_ENDS)`,
/// and only samples that break it are steeper; a first stretch no longer than that says nothing of
/// the price. A strict comparison would hold the lower output over stretches where a straight run
/// of the door's prices merely rounded differently at its ends.
fn steeper(points: &[(U256, U256)]) -> bool {
    let [(a0, o0), (a1, o1), (a2, o2)] = points else {
        return false;
    };
    // The outputs strictly increase and the first is not zero, so neither bound wraps; the
    // products are cross-multiplied without overflow.
    let one = U256::from(1u8);
    let bought = (*a1 - *a0).saturating_sub(U256::from(MAX_LEVEL_ENDS));
    let later: U512 = (*o2 - *o1 - one).widening_mul(bought);
    let earlier: U512 = (*o1 - *o0 + one).widening_mul(*a2 - *a1);
    later > earlier
}

impl TryFrom<LadderWire> for Ladder {
    type Error = String;

    fn try_from(wire: LadderWire) -> Result<Self, Self::Error> {
        match wire {
            LadderWire::Custody(points) => Self::new(points, None),
            LadderWire::SteppedWithGas { points, route_from, point_gas, step_breaks } => {
                Self::new_with_steps(points, route_from, Some(point_gas), step_breaks)
            }
            LadderWire::Stepped { points, route_from } => Self::new(points, Some(route_from)),
            LadderWire::Walked { points, walk } => Self::new(points, None)?.with_walk(walk),
        }
    }
}

/// A ladder's points, its route mark dropped.
impl From<Ladder> for Vec<(U256, U256)> {
    fn from(ladder: Ladder) -> Self {
        ladder.points
    }
}

impl From<Ladder> for LadderWire {
    fn from(ladder: Ladder) -> Self {
        if let Some(point_gas) = ladder.point_gas {
            return Self::SteppedWithGas {
                points: ladder.points,
                route_from: ladder.route_from,
                point_gas,
                step_breaks: ladder.step_breaks,
            };
        }
        match (ladder.route_from, ladder.walk) {
            (None, None) => Self::Custody(ladder.points),
            (None, Some(walk)) => Self::Walked { points: ladder.points, walk },
            (Some(route_from), _) => Self::Stepped { points: ladder.points, route_from },
        }
    }
}

impl From<Refusal> for SimulationError {
    fn from(refusal: Refusal) -> Self {
        let message = match refusal {
            Refusal::Empty => "the listing fills nothing on this side".to_string(),
            Refusal::BelowSmallest(smallest) => {
                format!("amount below the smallest size the listing was quoted at, {smallest}")
            }
            Refusal::AboveLargest { amount_in, .. } => {
                format!("amount above the most the listing fills, {amount_in}")
            }
            Refusal::AcrossStep { custody_most, route_least, .. } => format!(
                "amount between the most the listing fills from its pool's custody, \
                 {custody_most}, and the least its credit route was quoted at, {route_least}"
            ),
            Refusal::AcrossGasStep { prev_most, next_least, .. } => format!(
                "amount across a credit step transition between {prev_most} and {next_least}"
            ),
        };
        SimulationError::InvalidInput(message, None)
    }
}

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::*;

    fn u(value: u64) -> U256 {
        U256::from(value)
    }

    fn points(points: &[(u64, u64)]) -> Vec<(U256, U256)> {
        points
            .iter()
            .map(|&(a, o)| (u(a), u(o)))
            .collect()
    }

    fn ladder(of: &[(u64, u64)]) -> Ladder {
        Ladder::new(points(of), None).unwrap()
    }

    /// A credit side: 100 in for 190 out and 200 for 370 inside custody, then 400 for 600, 800
    /// for 1,100 and 1,600 for 2,000 through the route, a step down in price past custody.
    fn stepped() -> Ladder {
        Ladder::new(
            points(&[(100, 190), (200, 370), (400, 600), (800, 1_100), (1_600, 2_000)]),
            Some(2),
        )
        .unwrap()
    }

    /// 100 in for 190 out, 200 for 370, 400 for 700: a concave side.
    fn concave() -> Ladder {
        ladder(&[(100, 190), (200, 370), (400, 700)])
    }

    #[rstest]
    #[case::the_smallest_sample(100, 190)]
    #[case::a_middle_sample(200, 370)]
    #[case::the_largest_sample(400, 700)]
    // 190 + (50 - 16) * 180 / 100 = 251.2, rounded down.
    #[case::the_first_chord(150, 251)]
    // Within 16 of the sample below, where a level that ends may have bought nothing.
    #[case::just_past_a_sample(216, 370)]
    // 370 + (17 - 16) * 330 / 200 = 371.65, rounded down.
    #[case::rounded_down(217, 371)]
    fn a_concave_side_quotes_samples_exactly_and_chords_rounded_down(
        #[case] amount_in: u64,
        #[case] expected: u64,
    ) {
        assert_eq!(concave().quote(u(amount_in)), Ok((u(expected), FillPath::Custody)));
    }

    #[test]
    fn nothing_is_quoted_outside_the_samples() {
        let side = concave();

        assert_eq!(side.quote(u(99)), Err(Refusal::BelowSmallest(u(100))));
        assert_eq!(
            side.quote(u(401)),
            // 370 + (199 - 16) * 330 / 200 = 671.95, rounded down.
            Err(Refusal::AboveLargest {
                amount_in: u(399),
                amount_out: u(671),
                path: FillPath::Custody
            })
        );
        assert_eq!(Ladder::from_samples(&[], None).quote(u(1)), Err(Refusal::Empty));
    }

    /// The second stretch (200 to 400 for 100 more out each 100 in) rises faster than the first
    /// (10 out for 100 in), so it holds the output of its lower sample.
    #[test]
    fn a_stretch_steeper_than_the_one_before_holds_its_lower_output() {
        let side = ladder(&[(100, 100), (200, 110), (400, 310)]);

        // 100 + (50 - 16) * 10 / 100 = 103.4, rounded down.
        assert_eq!(side.quote(u(150)), Ok((u(103), FillPath::Custody)));
        assert_eq!(side.quote(u(300)), Ok((u(110), FillPath::Custody)));
        assert_eq!(side.quote(u(400)), Ok((u(310), FillPath::Custody)));
    }

    /// A straight run of prices, rounded down by the door: `floor(2a / 3)` at 10, 20, 40 and 80
    /// gives 6, 13, 26 and 53, whose last chord (27 over 40) is steeper than the one before it
    /// (13 over 20) only through the rounding, so it still quotes the chord.
    #[test]
    fn a_chord_steeper_only_by_the_doors_rounding_is_still_quoted() {
        let side = ladder(&[(10, 6), (20, 13), (40, 26), (80, 53)]);

        // 26 + (20 - 16) * 27 / 40 = 28.7, rounded down; the door pays floor(120 / 3) = 40.
        assert_eq!(side.quote(u(60)), Ok((u(28), FillPath::Custody)));
    }

    #[rstest]
    // The door's minimum refuses the two smallest sizes.
    #[case::refused_small_sizes_are_skipped(
        &[(25, None), (50, None), (100, Some(190)), (200, Some(370))],
        &[(100, 190), (200, 370)]
    )]
    // A refused middle size ends the run.
    #[case::a_refused_middle_size_ends_it(
        &[(100, Some(190)), (200, None), (400, Some(700))],
        &[(100, 190)]
    )]
    // An output that falls ends the run.
    #[case::an_output_that_falls_ends_it(
        &[(100, Some(190)), (200, Some(189)), (400, Some(700))],
        &[(100, 190)]
    )]
    #[case::of_two_sizes_paying_the_same_the_larger_stands(
        &[(100, Some(190)), (200, Some(190)), (400, Some(700))],
        &[(200, 190), (400, 700)]
    )]
    #[case::a_zero_output_is_no_sample(&[(100, Some(0)), (200, Some(370))], &[(200, 370)])]
    #[case::every_size_refused(&[(100, None), (200, None)], &[])]
    fn the_samples_kept_are_the_run_from_the_smallest_answered_size(
        #[case] samples: &[(u64, Option<u64>)],
        #[case] expected: &[(u64, u64)],
    ) {
        let samples: Vec<_> = samples
            .iter()
            .map(|&(a, o)| (u(a), o.map(u)))
            .collect();

        assert_eq!(Ladder::from_samples(&samples, None), ladder(expected));
    }

    #[rstest]
    #[case::a_zero_input(&[(0, 1)])]
    #[case::a_zero_output(&[(1, 0)])]
    #[case::inputs_not_increasing(&[(2, 1), (2, 3)])]
    #[case::outputs_not_increasing(&[(1, 3), (2, 3)])]
    fn points_that_do_not_increase_are_refused(#[case] points: &[(u64, u64)]) {
        assert!(Ladder::new(super::tests::points(points), None).is_err());
    }

    /// A ladder is read back through the same checks it was built with.
    #[test]
    fn a_ladder_round_trips_through_serde_and_refuses_bad_points() {
        let side = concave();
        let json = serde_json::to_string(&side).unwrap();

        assert_eq!(serde_json::from_str::<Ladder>(&json).unwrap(), side);
        assert_eq!(
            json,
            serde_json::to_string(&points(&[(100, 190), (200, 370), (400, 700)])).unwrap()
        );
        let bad = serde_json::to_string(&vec![(u(2), u(1)), (u(1), u(2))]).unwrap();
        assert!(serde_json::from_str::<Ladder>(&bad).is_err());
    }

    /// Amounts near the top of `uint256` neither overflow the chord nor the steepness check.
    #[test]
    fn large_amounts_do_not_overflow() {
        let big = U256::from(1u8) << 250;
        let side = Ladder::new(
            vec![(big, big), (big * u(2), big + u(10)), (big * u(3), big + u(20))],
            None,
        )
        .unwrap();

        // 16 under the middle of the stretch, so just under 5 of its 10.
        assert_eq!(side.quote(big + big / u(2)), Ok((big + u(4), FillPath::Custody)));
    }

    /// A credit side quotes its custody run and its route run each exactly and along its own
    /// chords, each with its path, and nothing strictly between the two: there it hands back a
    /// margin under custody's most, 199 for 190 + (99 - 16) * 180 / 100 = 339.4, rounded down.
    #[rstest]
    #[case::the_smallest_custody_sample(100, Ok((190, FillPath::Custody)))]
    // 190 + (50 - 16) * 180 / 100 = 251.2, rounded down.
    #[case::a_custody_chord(150, Ok((251, FillPath::Custody)))]
    #[case::the_largest_custody_sample(200, Ok((370, FillPath::Custody)))]
    #[case::just_past_custody(201, Err((199, 339, 400)))]
    #[case::just_short_of_the_route(399, Err((199, 339, 400)))]
    #[case::the_smallest_routed_sample(400, Ok((600, FillPath::Route)))]
    // 600 + (200 - 16) * 500 / 400 = 830: the route run's first stretch is judged on its own.
    #[case::a_route_chord(600, Ok((830, FillPath::Route)))]
    #[case::the_largest_routed_sample(1_600, Ok((2_000, FillPath::Route)))]
    fn a_credit_side_quotes_each_run_and_nothing_across_the_step(
        #[case] amount_in: u64,
        #[case] expected: Result<(u64, FillPath), (u64, u64, u64)>,
    ) {
        let expected = expected
            .map(|(out, path)| (u(out), path))
            .map_err(|(custody_most, custody_out, route_least)| Refusal::AcrossStep {
                custody_most: u(custody_most),
                custody_out: u(custody_out),
                route_least: u(route_least),
            });

        assert_eq!(stepped().quote(u(amount_in)), expected);
    }

    /// The route run's first stretch (400 to 800 for 320 more) rises far faster than the stretch
    /// across the step (200 to 400 for 10 more), which is never quoted: it is judged on the
    /// route's own samples, and quotes its chord.
    #[test]
    fn each_run_judges_its_chords_on_its_own_samples() {
        let side = Ladder::new(
            points(&[(100, 190), (200, 370), (400, 380), (800, 700), (1_600, 1_000)]),
            Some(2),
        )
        .unwrap();

        // 380 + (200 - 16) * 320 / 400 = 527.2, rounded down.
        assert_eq!(side.quote(u(600)), Ok((u(527), FillPath::Route)));
        // 700 + (400 - 16) * 300 / 800 = 844.
        assert_eq!(side.quote(u(1_200)), Ok((u(844), FillPath::Route)));
    }

    /// Past the largest sample, a margin under the most the side fills is handed back with that
    /// fill's path: 1,100 + (799 - 16) * 900 / 800 = 1,980.9, rounded down.
    #[test]
    fn the_most_a_credit_side_fills_carries_its_path() {
        assert_eq!(
            stepped().quote(u(1_601)),
            Err(Refusal::AboveLargest {
                amount_in: u(1_599),
                amount_out: u(1_980),
                path: FillPath::Route
            })
        );
    }

    /// The first routed point is the first point kept at or above the least routed size; a
    /// route whose points the run did not keep marks none, and every point may route.
    #[rstest]
    #[case::custody_then_route(
        &[(100, Some(190)), (200, Some(370)), (400, Some(600)), (800, Some(1_100))],
        Some(400),
        Some(2)
    )]
    #[case::every_point_routes(&[(100, Some(190)), (200, Some(370))], Some(100), Some(0))]
    #[case::leading_refusals_skipped(&[(50, None), (100, Some(190)), (200, Some(370))], Some(100), Some(0))]
    // A routed size paying no more than custody's last is left out.
    #[case::a_falling_route_is_not_kept(
        &[(100, Some(190)), (200, Some(370)), (400, Some(300))],
        Some(400),
        None
    )]
    #[case::a_route_is_kept_from_its_first_size_paying_more(
        &[(100, Some(190)), (200, Some(370)), (300, Some(0)), (400, Some(370)), (800, Some(1_100))],
        Some(300),
        Some(2)
    )]
    #[case::a_refusal_before_the_route_cuts_it(
        &[(100, Some(190)), (200, None), (400, Some(600))],
        Some(400),
        None
    )]
    #[case::no_route(&[(100, Some(190)), (200, Some(370))], None, None)]
    fn the_route_starts_at_the_first_routed_point_kept(
        #[case] samples: &[(u64, Option<u64>)],
        #[case] route_from: Option<u64>,
        #[case] expected: Option<usize>,
    ) {
        let samples: Vec<_> = samples
            .iter()
            .map(|&(a, o)| (u(a), o.map(u)))
            .collect();

        let side = Ladder::from_samples(&samples, route_from.map(u));

        assert_eq!(side.route_from, expected);
        assert_eq!(side.routes(), expected.is_some());
    }

    /// A credit side is read back with its first routed point, through the same checks; a ladder
    /// of custody points alone is still the bare list of points, and reads back as one.
    #[test]
    fn a_credit_side_round_trips_through_serde_and_refuses_a_bad_mark() {
        let side = stepped();
        let json = serde_json::to_string(&side).unwrap();

        assert_eq!(serde_json::from_str::<Ladder>(&json).unwrap(), side);
        let past = serde_json::json!({ "points": points(&[(100, 190)]), "route_from": 1 });
        assert!(serde_json::from_value::<Ladder>(past).is_err());
        let custody = serde_json::to_value(points(&[(100, 190), (200, 370)])).unwrap();
        assert!(!serde_json::from_value::<Ladder>(custody)
            .unwrap()
            .routes());
    }

    /// The bid of the contract suite's step-base case at 10 ppm (`walk.rs`): 320 x 4^6 cents, a
    /// tier of an eighth and eight rungs 80 ppm apart, from a price of 2,500 USDC a WETH less
    /// 100 ppm.
    fn walked_bid() -> SideWalk {
        use crate::pamm::protocols::efficient_prop::walk::Quote;
        let pair_word = (U256::from(12u8) << 96usize) |
            (U256::from(12u8) << 112usize) |
            (U256::from(4u8) << 120usize);
        let quote = Quote {
            mantissa: (2_500_000_000_000_000 >> 26) << 26,
            bid_offset_ppm: 100,
            ask_offset_ppm: 100,
            high: 0x16_e800_0d40,
        };
        SideWalk::of(&quote, true, pair_word, U256::ZERO, 10).unwrap()
    }

    /// The suite's input for the whole of [`walked_bid`]'s total, in eighths.
    fn eighth(k: u128) -> U256 {
        U256::from(5_245_057_065_904_181_042u128 * k / 8)
    }

    /// Samples at the second, fourth and eighth eighths, which the door quoted as the walk pays:
    /// at the third, three levels on from the second's, the walk pays the suite's figure to the
    /// unit, where the chord would quote less.
    #[test]
    fn a_walked_side_quotes_the_front_s_fill_between_its_samples() {
        let samples = vec![
            (eighth(2), U256::from(3_277_685_136u64)),
            (eighth(4), U256::from(6_554_780_133u64)),
            (eighth(8), U256::from(13_107_200_000u64)),
        ];
        let chords = Ladder::new(samples.clone(), None).unwrap();
        let walked = Ladder::new(samples, None)
            .unwrap()
            .with_walk(walked_bid())
            .unwrap();

        let exact = U256::from(4_916_306_397u64);
        assert_eq!(walked.quote(eighth(3)), Ok((exact, FillPath::Custody)));
        assert!(chords.quote(eighth(3)).unwrap().0 < exact);
        // nothing is quoted outside the samples, walk or not
        assert_eq!(walked.quote(eighth(1)), Err(Refusal::BelowSmallest(eighth(2))));
        assert!(walked
            .quote(eighth(8) + U256::from(1u8))
            .is_err());
    }

    /// The front takes the input of each level it finishes rounded up, so the last unit of input
    /// before a level's end buys less than the level's price. The ask of the same case, 320 x 4^7
    /// millionths of a WETH, at its reference's edge: an eighth of the 13,108.510504 USDC it
    /// reports fillable is one unit short of its first tier's end, and the reader samples both. On
    /// a listing reading a print the side quotes its chords, and past that pair of samples it
    /// still quotes what the door pays, within a hundredth of a percent.
    #[test]
    fn a_stretch_past_a_levels_end_is_not_held_for_the_inputs_rounding() {
        use crate::pamm::protocols::efficient_prop::{reader::sizes, walk::Quote};
        let pair_word = (U256::from(12u8) << 96usize) |
            (U256::from(12u8) << 112usize) |
            (U256::from(4u8) << 120usize);
        let quote = Quote {
            mantissa: (2_500_000_000_000_000 >> 26) << 26,
            bid_offset_ppm: 100,
            ask_offset_ppm: 100,
            high: 0xee80_01e8_0000,
        };
        let door = SideWalk::of(&quote, false, pair_word, U256::ZERO, 10).unwrap();
        let fillable = u(13_108_510_504);
        let mut sampled = sizes(fillable, 12, U256::ZERO);
        sampled.extend(
            door.level_ends()
                .into_iter()
                .filter(|end| *end < fillable),
        );
        sampled.sort_unstable();
        sampled.dedup();
        assert!(sampled.contains(&u(1_638_563_813)) && sampled.contains(&u(1_638_563_814)));
        let samples: Vec<_> = sampled
            .into_iter()
            .map(|size| (size, door.walk(size).map(|(_, out)| out)))
            .collect();
        let side = Ladder::from_samples(&samples, None);

        for usdc in [1_700, 2_000, 2_500, 3_000, 3_072] {
            let amount = u(usdc * 1_000_000);
            let (_, paid) = door.walk(amount).unwrap();
            let (quoted, _) = side.quote(amount).unwrap();
            assert!(quoted <= paid, "{usdc} USDC quoted {quoted}, over the door's {paid}");
            assert!(
                paid - quoted <= paid / u(10_000),
                "{usdc} USDC quoted {quoted}, far under the door's {paid}"
            );
        }
    }

    /// The same ask where the print's fence holds its first levels at 2,501 USDC a WETH: both
    /// stretches are at that one price, and the first spans a level's end the reader did not
    /// sample. At 4,000 USDC the door pays 1.599360255 WETH.
    #[test]
    fn a_stretch_at_the_same_price_as_the_one_before_is_not_held() {
        let side = ladder(&[
            (3_072_421_871, 1_228_477_357_057_177_129),
            (3_278_110_720, 1_310_719_999_200_319_872),
            (4_506_394_667, 1_801_837_131_147_540_983),
        ]);

        let (quoted, _) = side.quote(u(4_000_000_000)).unwrap();

        assert!(quoted > u(1_599_200_000_000_000_000), "quoted {quoted}");
    }

    /// The same capped ask, along two stretches that span a level's end the reader did not sample:
    /// past that end the unit of input its rounding took is gone whole, where the chord spreads it
    /// over the stretch. The side still quotes no more than the front's walk pays.
    #[rstest]
    #[case::a_unit_past_the_sample(1_639_055_361, 655_360_000_000_000_000)]
    #[case::early_in_the_next(3_073_247_102, 1_228_807_317_073_170_731)]
    #[case::most_of_the_way(3_277_000_000, 1_310_275_888_844_462_215)]
    fn a_chord_across_a_levels_end_never_passes_the_door(
        #[case] amount_in: u64,
        #[case] door: u64,
    ) {
        let side = ladder(&[
            (1_639_055_360, 655_359_999_999_999_999),
            (3_072_421_871, 1_228_477_357_057_177_129),
            (3_278_110_720, 1_310_719_999_200_319_872),
        ]);

        let (quoted, _) = side.quote(u(amount_in)).unwrap();

        assert!(quoted <= u(door), "quoted {quoted}, over the door's {door}");
        assert!(u(door) - quoted <= u(door / 10_000), "quoted {quoted}, far under {door}");
    }

    /// A walk that pays other than the door at any sample is not kept, nor on a side that routes,
    /// and a ladder read back holds its walk to its samples again, and to a listing's step bases
    /// and a side's offset.
    #[test]
    fn a_walk_is_kept_only_where_it_pays_every_sample() {
        let off_by_one = vec![(eighth(2), U256::from(3_277_685_137u64))];
        assert!(Ladder::new(off_by_one, None)
            .unwrap()
            .with_walk(walked_bid())
            .is_err());
        let routed = Ladder::new(vec![(eighth(2), U256::from(3_277_685_136u64))], Some(0)).unwrap();
        assert!(routed.with_walk(walked_bid()).is_err());

        let walked = Ladder::new(vec![(eighth(2), U256::from(3_277_685_136u64))], None)
            .unwrap()
            .with_walk(walked_bid())
            .unwrap();
        let json = serde_json::to_value(&walked).unwrap();
        assert_eq!(serde_json::from_value::<Ladder>(json.clone()).unwrap(), walked);
        let mut tampered = json.clone();
        // 3,277,685,137: a unit over what the walk pays
        tampered["points"][0][1] = serde_json::json!("0xc35d8191");
        assert!(serde_json::from_value::<Ladder>(tampered).is_err());
        for (field, value) in [("step_base_ppm", 1u64 << 62), ("offset_ppm", u64::MAX)] {
            let mut crafted = json.clone();
            crafted["walk"][field] = serde_json::json!(value);
            let error = serde_json::from_value::<Ladder>(crafted).unwrap_err();
            assert!(
                error
                    .to_string()
                    .contains(&value.to_string()),
                "{error}"
            );
        }
    }

    /// A ladder with per-rung gas quotes each rung's gas across custody, own-coins, 1-step and
    /// 2-step classes, inserts step breaks where the number of lender steps changes (never
    /// interpolating a chord across them), and round-trips through serde with its invariants
    /// enforced.
    #[test]
    fn a_stepped_gas_ladder_quotes_per_rung_gas_and_round_trips() {
        use crate::pamm::protocols::efficient_prop::steps::{StepDesc, StepOp, VenueKind};
        let s1 = StepGasClass::OneStep(StepDesc {
            op: StepOp::RepayFullAndFree,
            kind: VenueKind::MorphoBlue,
            venue_id: 0,
        });
        let s2 = StepGasClass::TwoStep(
            StepDesc { op: StepOp::RepayFullAndFree, kind: VenueKind::MorphoBlue, venue_id: 0 },
            StepDesc { op: StepOp::BorrowFirst, kind: VenueKind::MorphoBlue, venue_id: 0 },
        );
        let stable = |gas, class| RungGas::Stable { gas, class };
        let samples = vec![
            (u(50), Some(u(149))),
            (u(100), Some(u(299))),
            (u(200), Some(u(590))),
            (u(250), Some(u(735))),
            (u(300), Some(u(880))),
            (u(498), Some(u(1_450))),
            (u(502), Some(u(1_460))),
            (u(1_000), Some(u(2_850))),
        ];
        let rung_gas = BTreeMap::from([
            (u(50), stable(91_000, StepGasClass::OwnCoinsCheapFill)),
            (u(100), stable(91_000, StepGasClass::OwnCoinsCheapFill)),
            (u(200), stable(210_000, StepGasClass::OwnCoinsNoLenderRead)),
            (u(250), stable(210_000, StepGasClass::OwnCoinsNoLenderRead)),
            (u(300), stable(420_000, s1)),
            (u(498), stable(420_000, s1)),
            (u(502), stable(920_000, s2)),
            (u(1_000), stable(920_000, s2)),
        ]);

        let side = Ladder::from_stepped_samples(&samples, Some(u(200)), &rung_gas, false);

        assert_eq!(side.quote(u(100)), Ok((u(299), FillPath::StepGas(91_000))));
        assert!(matches!(side.quote(u(150)), Err(Refusal::AcrossStep { .. })));
        assert_eq!(side.quote(u(200)), Ok((u(590), FillPath::StepGas(210_000))));
        assert_eq!(side.quote(u(225)).unwrap().1, FillPath::StepGas(210_000));
        // Non-dropping `own_coins (210k) -> 1-step (420k)` refuses chord interpolation.
        assert!(matches!(
            side.quote(u(275)),
            Err(Refusal::AcrossGasStep {
                prev_path: FillPath::StepGas(210_000),
                next_least,
                ..
            }) if next_least == u(300)
        ));
        assert_eq!(side.quote(u(400)).unwrap().1, FillPath::StepGas(420_000));
        assert_eq!(side.quote(u(498)), Ok((u(1_450), FillPath::StepGas(420_000))));
        // Non-dropping `1-step (420k) -> 2-step (920k)` refuses chord interpolation even though
        // `1_460 > 1_450`.
        assert!(matches!(
            side.quote(u(500)),
            Err(Refusal::AcrossGasStep {
                prev_path: FillPath::StepGas(420_000),
                next_least,
                ..
            }) if next_least == u(502)
        ));
        assert_eq!(side.quote(u(502)), Ok((u(1_460), FillPath::StepGas(920_000))));
        assert_eq!(side.quote(u(750)).unwrap().1, FillPath::StepGas(920_000));

        let json = serde_json::to_string(&side).unwrap();
        assert_eq!(serde_json::from_str::<Ladder>(&json).unwrap(), side);

        // A `point_gas` of another length and a gas of zero both fail deserialization.
        let mut bad_len: serde_json::Value = serde_json::from_str(&json).unwrap();
        bad_len["point_gas"]
            .as_array_mut()
            .unwrap()
            .pop();
        assert!(serde_json::from_value::<Ladder>(bad_len).is_err());
        let mut zero_gas: serde_json::Value = serde_json::from_str(&json).unwrap();
        zero_gas["point_gas"][0] = serde_json::json!(0);
        assert!(serde_json::from_value::<Ladder>(zero_gas).is_err());
    }

    /// A side's samples, and each one's gas.
    type Sampled = (Vec<(U256, Option<U256>)>, BTreeMap<U256, RungGas>);

    /// The samples of a side whose swaps pay back a part of a loan up to 200, and from 800 on the
    /// whole of it.
    fn payback() -> Sampled {
        use crate::pamm::protocols::efficient_prop::steps::{StepDesc, StepOp, VenueKind};
        let one = |op, gas| RungGas::Stable {
            gas,
            class: StepGasClass::OneStep(StepDesc { op, kind: VenueKind::MorphoBlue, venue_id: 0 }),
        };
        let samples = [(100, 300), (200, 600), (800, 2_400), (900, 2_700)];
        (
            samples
                .map(|(input, output)| (u(input), Some(u(output))))
                .to_vec(),
            BTreeMap::from([
                (u(100), one(StepOp::RepayPartial, 470_000)),
                (u(200), one(StepOp::RepayPartial, 470_000)),
                (u(800), one(StepOp::RepayFullAndFree, 495_000)),
                (u(900), one(StepOp::RepayFullAndFree, 495_000)),
            ]),
        )
    }

    /// The front plans the output before its pool picks the lender operation, so the door pays
    /// along one line on both sides of a debt: the sizes between the last sample paying back a
    /// part of it and the first paying back the whole are quoted along their chord, and charged
    /// the lower figure of the two.
    #[test]
    fn sizes_around_a_debt_are_quoted_at_the_lower_figure() {
        let (samples, rung_gas) = payback();

        let side = Ladder::from_stepped_samples(&samples, Some(u(100)), &rung_gas, false);

        assert_eq!(side.quote(u(500)), Ok((u(1_452), FillPath::StepGas(470_000))));
        assert_eq!(side.quote(u(800)), Ok((u(2_400), FillPath::StepGas(495_000))));
        assert_eq!(side.quote(u(850)).unwrap().1, FillPath::StepGas(495_000));
        assert_eq!(
            side.quotable_spans(),
            vec![(u(100), u(200)), (u(200), u(800)), (u(800), u(899))]
        );
        let json = serde_json::to_string(&side).unwrap();
        assert_eq!(serde_json::from_str::<Ladder>(&json).unwrap(), side);

        // The figure may fall as the size grows.
        let (samples, mut rung_gas) = payback();
        for gas in rung_gas.values_mut() {
            if let RungGas::Stable { gas, .. } = gas {
                *gas = 965_000 - *gas;
            }
        }
        let side = Ladder::from_stepped_samples(&samples, Some(u(100)), &rung_gas, false);
        assert_eq!(side.quote(u(500)).unwrap().1, FillPath::StepGas(470_000));
    }

    /// Around a debt the sizes between two samples are not quoted where a sample between them was
    /// left out, nor where a lender gives no loan under a least size: it may refuse a size that
    /// leaves less than that owed. The sizes past such a refusal are quoted.
    #[rstest]
    #[case::a_sample_left_out(true, Some(RungGas::UnstableBoundary), false)]
    #[case::a_least_loan(false, None, true)]
    #[case::a_least_loan_and_a_refused_size(true, None, true)]
    fn sizes_around_a_debt_the_door_may_refuse_are_not_quoted(
        #[case] left_out: bool,
        #[case] rung: Option<RungGas>,
        #[case] least_loan: bool,
    ) {
        let (mut samples, mut rung_gas) = payback();
        if left_out {
            samples.insert(2, (u(500), None));
        }
        rung_gas.extend(rung.map(|rung| (u(500), rung)));

        let side = Ladder::from_stepped_samples(&samples, Some(u(100)), &rung_gas, least_loan);

        assert!(matches!(
            side.quote(u(500)),
            Err(Refusal::AcrossGasStep {
                prev_path: FillPath::StepGas(470_000),
                next_least,
                ..
            }) if next_least == u(800)
        ));
        assert_eq!(side.quote(u(850)).unwrap().1, FillPath::StepGas(495_000));
    }

    /// Beside a Venus step the steps at Lista share Venus's charge. A size the door may refuse
    /// between two of them is not quoted, whether a sample found it refused or not, and the sizes
    /// past it are.
    #[rstest]
    fn steps_of_one_charge_around_a_least_loan_are_told_apart(
        #[values(false, true)] venus_first: bool,
        #[values(false, true)] sampled: bool,
    ) {
        use crate::pamm::protocols::efficient_prop::steps::{StepDesc, StepOp, VenueKind};
        let venus =
            StepDesc { op: StepOp::RepayFullAndFree, kind: VenueKind::VenusCore, venue_id: 0 };
        let class = |op| {
            let lista = StepDesc { op, kind: VenueKind::ListaMoolah, venue_id: 0 };
            let (first, second) = if venus_first { (venus, lista) } else { (lista, venus) };
            RungGas::Stable { gas: 1_300_000, class: StepGasClass::TwoStep(first, second) }
        };
        let mut samples = vec![
            (u(100), Some(u(300))),
            (u(200), Some(u(600))),
            (u(400), Some(u(1_200))),
            (u(800), Some(u(2_400))),
        ];
        if sampled {
            samples.insert(2, (u(300), None));
        }
        let rung_gas = BTreeMap::from([
            (u(100), class(StepOp::RepayPartial)),
            (u(200), class(StepOp::RepayPartial)),
            (u(400), class(StepOp::RepayFullAndFree)),
            (u(800), class(StepOp::RepayFullAndFree)),
        ]);

        let side = Ladder::from_stepped_samples(&samples, Some(u(100)), &rung_gas, true);

        assert_eq!(side.gaps(), vec![(u(200), u(400))]);
        assert_eq!(side.last(), Some((u(800), u(2_400))));
        assert_eq!(side.quote(u(600)).unwrap().1, FillPath::StepGas(1_300_000));
    }

    /// A pool with two lenders of one pair can split a loan between them, refuse a larger one, and
    /// give a larger one still from the second alone. The sizes of that last are quoted too.
    #[rstest]
    fn one_step_behind_two_is_quoted(#[values(false, true)] sampled: bool) {
        use crate::pamm::protocols::efficient_prop::steps::{StepDesc, StepOp, VenueKind};
        let loan = StepDesc { op: StepOp::BorrowOwing, kind: VenueKind::MorphoBlue, venue_id: 0 };
        let one = RungGas::Stable { gas: 545_000, class: StepGasClass::OneStep(loan) };
        let two = RungGas::Stable { gas: 890_000, class: StepGasClass::TwoStep(loan, loan) };
        let mut samples = vec![
            (u(100), Some(u(300))),
            (u(200), Some(u(600))),
            (u(400), Some(u(1_200))),
            (u(800), Some(u(2_400))),
        ];
        if sampled {
            samples.insert(2, (u(300), None));
        }
        let rung_gas = BTreeMap::from([(u(100), one), (u(200), two), (u(400), one), (u(800), one)]);

        let side = Ladder::from_stepped_samples(&samples, Some(u(100)), &rung_gas, true);

        assert_eq!(side.gaps(), vec![(u(100), u(200)), (u(200), u(400))]);
        assert_eq!(side.last(), Some((u(800), u(2_400))));
        assert_eq!(side.quote(u(600)).unwrap().1, FillPath::StepGas(545_000));
    }

    /// Two lenders of one kind are told apart: between a loan at the first and one at the second,
    /// at one charge, the pool may refuse a size or split it, so no price runs across.
    #[test]
    fn two_lenders_of_one_kind_are_told_apart() {
        use crate::pamm::protocols::efficient_prop::steps::{StepDesc, StepOp, VenueKind};
        let at = |venue_id| RungGas::Stable {
            gas: 545_000,
            class: StepGasClass::OneStep(StepDesc {
                op: StepOp::BorrowOwing,
                kind: VenueKind::MorphoBlue,
                venue_id,
            }),
        };
        let samples = [(100, 300), (200, 600), (800, 2_400), (900, 2_700)]
            .map(|(input, output)| (u(input), Some(u(output))));
        let rung_gas =
            BTreeMap::from([(u(100), at(0)), (u(200), at(0)), (u(800), at(1)), (u(900), at(1))]);

        let side = Ladder::from_stepped_samples(&samples, Some(u(100)), &rung_gas, true);

        assert_eq!(side.gaps(), vec![(u(200), u(800))]);
        assert_eq!(side.quote(u(850)).unwrap().1, FillPath::StepGas(545_000));
    }

    /// A lender that gives no loan under a least size refuses the sizes just past the pool's own
    /// tokens: the side is quoted on from the first size that borrows, and not between. Any other
    /// refused size ends the side.
    #[test]
    fn a_least_loan_leaves_a_gap_past_the_pools_own_tokens() {
        use crate::pamm::protocols::efficient_prop::steps::{StepDesc, StepOp, VenueKind};
        let own = StepGasClass::OwnCoinsNoLenderRead;
        let loan = StepGasClass::OneStep(StepDesc {
            op: StepOp::BorrowFirst,
            kind: VenueKind::ListaMoolah,
            venue_id: 0,
        });
        let samples = vec![
            (u(100), Some(u(300))),
            (u(200), Some(u(600))),
            (u(210), None),
            (u(400), Some(u(1_200))),
            (u(800), Some(u(2_400))),
        ];
        let rung_gas = BTreeMap::from([
            (u(100), RungGas::Stable { gas: 210_000, class: own }),
            (u(200), RungGas::Stable { gas: 210_000, class: own }),
            (u(400), RungGas::Stable { gas: 755_000, class: loan }),
            (u(800), RungGas::Stable { gas: 755_000, class: loan }),
        ]);
        let side = |least_loan| {
            Ladder::from_stepped_samples(&samples, Some(u(100)), &rung_gas, least_loan)
        };

        assert_eq!(side(true).quotable_spans(), vec![(u(100), u(199)), (u(400), u(799))]);
        assert!(matches!(
            side(true).quote(u(300)),
            Err(Refusal::AcrossGasStep { next_least, .. }) if next_least == u(400)
        ));
        assert_eq!(side(false).last(), Some((u(200), u(600))));
        // A size refused among the loans ends the side there.
        let mut refused = samples.clone();
        refused.insert(4, (u(600), None));
        let side = Ladder::from_stepped_samples(&refused, Some(u(100)), &rung_gas, true);
        assert_eq!(side.last(), Some((u(400), u(1_200))));
    }

    /// An unstable boundary point (`RungGas::UnstableBoundary`, where a grid size flipped gas
    /// class across the sampling window) is skipped with a `step_break` inserted across it,
    /// preserving all 1-step rungs below and all 2-step rungs above rather than truncating.
    #[test]
    fn unstable_boundary_sample_inserts_step_break_without_amputating_two_step_run() {
        use crate::pamm::protocols::efficient_prop::steps::{StepDesc, StepOp, VenueKind};
        let s1 = StepGasClass::OneStep(StepDesc {
            op: StepOp::RepayFullAndFree,
            kind: VenueKind::VenusCore,
            venue_id: 0,
        });
        let s2 = StepGasClass::TwoStep(
            StepDesc { op: StepOp::RepayFullAndFree, kind: VenueKind::VenusCore, venue_id: 0 },
            StepDesc { op: StepOp::BorrowFirst, kind: VenueKind::VenusCore, venue_id: 0 },
        );
        let samples = vec![
            (u(100), Some(u(290))),
            (u(498), Some(u(1_444))),
            // Unstable grid point right on the shifting step boundary.
            (u(500), None),
            (u(502), Some(u(1_455))),
            (u(1_000), Some(u(2_890))),
        ];
        let rung_gas = BTreeMap::from([
            (u(100), RungGas::Stable { gas: 1_100_000, class: s1 }),
            (u(498), RungGas::Stable { gas: 1_100_000, class: s1 }),
            (u(500), RungGas::UnstableBoundary),
            (u(502), RungGas::Stable { gas: 2_550_000, class: s2 }),
            (u(1_000), RungGas::Stable { gas: 2_550_000, class: s2 }),
        ]);

        let side = Ladder::from_stepped_samples(&samples, Some(u(100)), &rung_gas, false);

        assert_eq!(
            side.points(),
            &points(&[(100, 290), (498, 1_444), (502, 1_455), (1_000, 2_890)])
        );
        assert_eq!(side.quotable_spans(), vec![(u(100), u(497)), (u(502), u(999))]);
        assert_eq!(side.quote(u(300)).unwrap().1, FillPath::StepGas(1_100_000));
        assert!(matches!(
            side.quote(u(500)),
            Err(Refusal::AcrossGasStep {
                prev_most,
                prev_path: FillPath::StepGas(1_100_000),
                next_least,
                ..
            }) if prev_most == u(497) && next_least == u(502)
        ));
        assert_eq!(side.quote(u(502)), Ok((u(1_455), FillPath::StepGas(2_550_000))));
        assert_eq!(side.quote(u(800)).unwrap().1, FillPath::StepGas(2_550_000));
    }

    /// When output drops across a gas-class transition, no chord is interpolated across the drop:
    /// sizes in the gap return `AcrossGasStep` with the prior run's limit and gas, and
    /// `quotable_spans` skips the gap.
    #[test]
    fn output_drop_across_gas_class_transition_forbids_chord_interpolation() {
        use crate::pamm::protocols::efficient_prop::steps::{StepDesc, StepOp, VenueKind};
        let s1 = StepGasClass::OneStep(StepDesc {
            op: StepOp::BorrowFirst,
            kind: VenueKind::MorphoBlue,
            venue_id: 0,
        });
        let s2 = StepGasClass::TwoStep(
            StepDesc { op: StepOp::BorrowFirst, kind: VenueKind::MorphoBlue, venue_id: 0 },
            StepDesc { op: StepOp::BorrowFirst, kind: VenueKind::AaveV3, venue_id: 0 },
        );
        let samples = vec![
            (u(100), Some(u(290))),
            (u(200), Some(u(580))),
            // Drop across 1-step -> 2-step transition.
            (u(205), Some(u(560))),
            (u(250), Some(u(700))),
            (u(500), Some(u(1_380))),
        ];
        let rung_gas = BTreeMap::from([
            (u(100), RungGas::Stable { gas: 420_000, class: s1 }),
            (u(200), RungGas::Stable { gas: 420_000, class: s1 }),
            (u(205), RungGas::Stable { gas: 900_000, class: s2 }),
            (u(250), RungGas::Stable { gas: 900_000, class: s2 }),
            (u(500), RungGas::Stable { gas: 900_000, class: s2 }),
        ]);

        let side = Ladder::from_stepped_samples(&samples, Some(u(100)), &rung_gas, false);

        assert_eq!(side.points(), &points(&[(100, 290), (200, 580), (250, 700), (500, 1_380)]));
        assert_eq!(side.quotable_spans(), vec![(u(100), u(199)), (u(250), u(499))]);
        assert!(matches!(
            side.quote(u(220)),
            Err(Refusal::AcrossGasStep {
                prev_most,
                prev_path: FillPath::StepGas(420_000),
                next_least,
                ..
            }) if prev_most == u(199) && next_least == u(250)
        ));
        assert_eq!(side.quote(u(250)), Ok((u(700), FillPath::StepGas(900_000))));
        let json = serde_json::to_string(&side).unwrap();
        assert_eq!(serde_json::from_str::<Ladder>(&json).unwrap(), side);
    }

    /// Where another step is a gap, as with a lender of a least loan, a narrow middle gas band
    /// holding a single sampled point cannot emit a continuous chord span, yet exact-point quotes
    /// keep its gas and `AcrossGasStep` above it falls back to the highest quotable lower run
    /// rather than returning zero.
    #[test]
    fn single_point_middle_op_band_preserves_lower_run_fallback_on_across_gas_step() {
        use crate::pamm::protocols::efficient_prop::steps::{StepDesc, StepOp, VenueKind};
        let low_op = StepGasClass::OneStep(StepDesc {
            op: StepOp::RepayPartial,
            kind: VenueKind::MorphoBlue,
            venue_id: 0,
        });
        let mid_op = StepGasClass::OneStep(StepDesc {
            op: StepOp::RepayFullAndFree,
            kind: VenueKind::MorphoBlue,
            venue_id: 0,
        });
        let high_op = StepGasClass::OneStep(StepDesc {
            op: StepOp::BorrowFirst,
            kind: VenueKind::MorphoBlue,
            venue_id: 0,
        });
        let samples = vec![
            (u(100), Some(u(290))),
            (u(200), Some(u(580))),
            (u(300), Some(u(870))),
            (u(400), Some(u(1_160))),
            (u(800), Some(u(2_320))),
        ];
        let rung_gas = BTreeMap::from([
            (u(100), RungGas::Stable { gas: 470_000, class: low_op }),
            (u(200), RungGas::Stable { gas: 470_000, class: low_op }),
            (u(300), RungGas::Stable { gas: 495_000, class: mid_op }),
            (u(400), RungGas::Stable { gas: 535_000, class: high_op }),
            (u(800), RungGas::Stable { gas: 535_000, class: high_op }),
        ]);

        let side = Ladder::from_stepped_samples(&samples, Some(u(100)), &rung_gas, true);

        assert_eq!(side.quotable_spans(), vec![(u(100), u(199)), (u(400), u(799))]);
        assert_eq!(side.quote(u(300)), Ok((u(870), FillPath::StepGas(495_000))));
        assert!(matches!(
            side.quote(u(350)),
            Err(Refusal::AcrossGasStep {
                prev_most,
                prev_path: FillPath::StepGas(470_000),
                next_least,
                ..
            }) if prev_most == u(199) && next_least == u(400)
        ));
    }
}
