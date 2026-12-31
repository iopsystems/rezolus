use super::stability::AllanAnalysis;
use serde::{Deserialize, Serialize};
use std::cell::OnceCell;

/// CUSUM (Cumulative Sum) analysis results
#[derive(Debug, Serialize, Deserialize)]
pub struct CusumAnalysis {
    pub mean: f64,
    pub std_dev: f64,
    pub threshold: f64,
    pub change_points: Vec<usize>,
    pub positive_shifts: Vec<usize>,
    pub negative_shifts: Vec<usize>,
    pub cliffs: Vec<CliffPoint>,
    pub gradual_changes: Vec<usize>,
    pub sensitivity_levels: Vec<SensitivityLevel>,
    pub window_change_points: Vec<WindowChangePoint>,
    #[serde(default)]
    pub trend_changes: Vec<TrendChangePoint>,
    /// `DifferenceNoise::trend`: the scale of TrendChange and LevelShift scores.
    #[serde(default)]
    pub noise_std_dev: f64,
    /// `DifferenceNoise::point`: the scale of PointOutlier scores.
    #[serde(default)]
    pub point_noise_std_dev: f64,
}

// K=3 rejects small baseline wander even when averaging makes it statistically
// significant; a 5-sigma step remains comfortably above this practical floor.
pub(super) const TREND_MIN_SHIFT_NOISE: f64 = 3.0;
// M=20 gives each segment's robust line enough samples to leave out
// single-point noise, while retaining short sustained events in a 300-point
// recording.
pub(super) const TREND_MIN_SEGMENT_POINTS: usize = 20;

// How many times the gap segments' scatter both adjacent segments' must be
// for the gap test to run (`excess_at`).
const GAP_MISFIT: f64 = 1.25;
// The gap test's gate, in units of its segments' scatter: it extrapolates
// each line M/2 samples further than the adjacent test does. At 2.5K it
// reported a step in 2 of 1,300 seeded noise series of 300 samples, at 3K in
// none.
const GAP_MIN_SHIFT_SCATTER: f64 = 3.0 * TREND_MIN_SHIFT_NOISE;
// `detect_trend_changes` fits robust lines at a split only where the
// screening lines differ by at least this fraction of the gate.
const SCREEN_FRACTION: f64 = 0.8;

#[derive(Debug, Serialize, Deserialize)]
pub struct TrendChangePoint {
    pub index: usize,
    /// `step_excess` at `index`, in units of `CusumAnalysis::noise_std_dev`.
    pub severity_score: f64,
}

/// A magnitude divided by a noise scale, as a finite, non-negative score.
/// The score is not capped, so ranking by it does not tie at a ceiling. Only
/// the values JSON cannot hold are mapped: NaN to 0, and +Inf (a positive
/// magnitude over a zero or overflowing scale) to `f64::MAX`.
pub(super) fn noise_units(magnitude: f64, noise: f64) -> f64 {
    let score = if noise > 0.0 {
        magnitude / noise
    } else if magnitude > 0.0 {
        f64::INFINITY
    } else {
        0.0
    };
    if score.is_nan() {
        0.0
    } else {
        score.clamp(0.0, f64::MAX)
    }
}

fn trimmed_mean(values: &[f64]) -> f64 {
    let mut sorted = values.to_vec();
    sorted.sort_by(f64::total_cmp);
    // Trim 20% from either tail (8 of a full window's 40 neighbours), so a
    // spike cannot move the statistic, while retaining more precision than a
    // median.
    let trim = sorted.len() / 5;
    let middle = &sorted[trim..sorted.len() - trim];
    middle.iter().map(|v| v / middle.len() as f64).sum()
}

/// A least-squares line over sample positions 0, 1, ...
#[derive(Clone, Copy)]
struct Line {
    mean_t: f64,
    mean_y: f64,
    slope: f64,
}

impl Line {
    /// Fit the samples of `segment` that `keep` marks. `None` with no sample.
    fn fit(segment: &[f64], keep: &[bool]) -> Option<Self> {
        let kept = || {
            segment
                .iter()
                .zip(keep)
                .enumerate()
                .filter(|(_, (_, k))| **k)
                .map(|(t, (&y, _))| (t as f64, y))
        };
        let n = kept().count() as f64;
        if n == 0.0 {
            return None;
        }
        let mean_t = kept().map(|(t, _)| t).sum::<f64>() / n;
        let mean_y = kept().map(|(_, y)| y).sum::<f64>() / n;
        let (mut sxx, mut sxy) = (0.0, 0.0);
        for (t, y) in kept() {
            sxx += (t - mean_t).powi(2);
            sxy += (t - mean_t) * (y - mean_y);
        }
        let slope = if sxx > 0.0 { sxy / sxx } else { 0.0 };
        Some(Self {
            mean_t,
            mean_y,
            slope,
        })
    }

    fn at(&self, t: f64) -> f64 {
        self.mean_y + self.slope * (t - self.mean_t)
    }
}

impl Line {
    /// Siegel's repeated-median line: the slope is the median over samples of
    /// the median slope from that sample to every other, and the intercept
    /// the median of what that slope leaves. It ignores any minority of
    /// samples, so a cluster of spikes cannot tilt it. `None` with fewer than
    /// two samples.
    fn repeated_median(segment: &[f64]) -> Option<Self> {
        let n = segment.len();
        if n < 2 {
            return None;
        }
        // The slope between i and j is the slope between j and i: compute
        // each pair once.
        let mut pairs = vec![0.0; n * n];
        for i in 0..n {
            for j in i + 1..n {
                let slope = (segment[j] - segment[i]) / (j as f64 - i as f64);
                pairs[i * n + j] = slope;
                pairs[j * n + i] = slope;
            }
        }
        let mut from_i = Vec::with_capacity(n - 1);
        let mut slopes = Vec::with_capacity(n);
        for i in 0..n {
            let row = &pairs[i * n..(i + 1) * n];
            from_i.clear();
            from_i.extend_from_slice(&row[..i]);
            from_i.extend_from_slice(&row[i + 1..]);
            slopes.push(median_in_place(&mut from_i));
        }
        let slope = median_in_place(&mut slopes);
        let mut intercepts: Vec<f64> = segment
            .iter()
            .enumerate()
            .map(|(t, y)| y - slope * t as f64)
            .collect();
        Some(Self {
            mean_t: 0.0,
            mean_y: median_in_place(&mut intercepts),
            slope,
        })
    }
}

/// A line through `segment`, robust to spikes, with every sample's absolute
/// residual from it: start from the repeated-median line, leave out the
/// samples whose residual from it exceeds 3 robust standard deviations
/// (1.4826 times the median residual), at most a minority of them, and fit
/// the rest by least squares; also which samples were kept. Spikes are left
/// out however many there are
/// below half the segment, and so is a minority cluster at another level (a
/// step just inside the segment): a split up to M/2 from a step then scores
/// about the step, and `detect_trend_changes` places it at the step's edge.
fn robust_line(segment: &[f64]) -> Option<(Line, Vec<f64>, Vec<bool>)> {
    let residuals = |line: &Line| -> Vec<f64> {
        segment
            .iter()
            .enumerate()
            .map(|(t, y)| (y - line.at(t as f64)).abs())
            .collect()
    };
    let mut keep = vec![true; segment.len()];
    if let Some(initial) = Line::repeated_median(segment) {
        let first = residuals(&initial);
        let limit = 3.0 * 1.4826 * median(&first);
        let most = (segment.len() - 1) / 2;
        let over = first.iter().filter(|r| **r > limit).count();
        if over <= most {
            for (k, r) in keep.iter_mut().zip(&first) {
                *k = *r <= limit;
            }
        } else {
            // More samples than a minority are over the limit: leave out
            // only the largest residuals, the earlier sample first on a tie.
            let mut order: Vec<usize> = (0..segment.len()).collect();
            order.sort_by(|a, b| first[*b].total_cmp(&first[*a]));
            for &t in order.iter().take(most) {
                keep[t] = false;
            }
        }
    }
    let line = Line::fit(segment, &keep)?;
    Some((line, residuals(&line), keep))
}

/// A line through `segment` from two medians, an order cheaper than
/// `robust_line`: the median slope between samples M/2 apart, and the median
/// of the intercepts it leaves. Like the robust line it ignores a minority of
/// spikes and follows a ramp, but it does not always agree with the robust
/// line: a split it skips is not reported, even where the robust test would
/// report it. On the recordings checked, the splits it skipped were mostly
/// the first split tested (index M) and splits along a smooth curve; no
/// test pins this down.
fn screening_line(segment: &[f64]) -> Line {
    let lag = (segment.len() / 2).max(1);
    let mut slopes: Vec<f64> = segment
        .windows(lag + 1)
        .map(|w| (w[lag] - w[0]) / lag as f64)
        .collect();
    let slope = if slopes.is_empty() {
        0.0
    } else {
        median_in_place(&mut slopes)
    };
    let mut intercepts: Vec<f64> = segment
        .iter()
        .enumerate()
        .map(|(t, y)| y - slope * t as f64)
        .collect();
    Line {
        mean_t: 0.0,
        mean_y: median_in_place(&mut intercepts),
        slope,
    }
}

/// The upper median of a nonempty slice, reordering it.
fn median_in_place(values: &mut [f64]) -> f64 {
    let middle = values.len() / 2;
    *values.select_nth_unstable_by(middle, f64::total_cmp).1
}

/// The upper median of a nonempty slice.
fn median(values: &[f64]) -> f64 {
    median_in_place(&mut values.to_vec())
}

/// `robust_line` of `values[start..end]`, positioned in the whole series.
#[derive(Clone, Copy)]
struct SegmentFit {
    start: usize,
    end: usize,
    line: Line,
    /// 1.4826 times the median absolute residual: how far the line misses
    /// the segment's samples, spikes the fit left out excluded.
    scatter: f64,
    /// Whether the fit kept the first sample, and the last.
    first_kept: bool,
    last_kept: bool,
}

impl SegmentFit {
    fn new(values: &[f64], start: usize, end: usize) -> Option<Self> {
        let (line, mut residuals, keep) = robust_line(&values[start..end])?;
        Some(Self {
            start,
            end,
            line,
            scatter: 1.4826 * median_in_place(&mut residuals),
            first_kept: keep.first() == Some(&true),
            last_kept: keep.last() == Some(&true),
        })
    }

    /// The line at sample position `t` of the whole series.
    fn at(&self, t: f64) -> f64 {
        self.line.at(t - self.start as f64)
    }
}

/// The step at `index` that the series' slope does not explain.
///
/// The adjacent test fits a robust line (`robust_line`) through the M samples
/// before `index` and one through the M from it, and evaluates both at the
/// boundary half a sample before `index`; the excess is the absolute
/// difference. It is zero on a ramp of any slope and on a quadratic, and the
/// size of the step on a step (also on a step on a ramp). It is zero:
/// - when it is less than K times the scatter (`SegmentFit::scatter`) of the
///   worse-fitting of the two segments: when a line does not describe a
///   segment (a staircase whose stairs are shorter than M, an oscillation),
///   the difference at the boundary is not evidence of a step. The scatter
///   is a median so that the spikes the fit left out do not raise it and hide
///   a step beside them. It is per segment because a segment the line fits
///   exactly would otherwise hide the other's misfit in a pooled median.
/// - when a corner explains it (`explained_by_corner`): where a ramp starts
///   or levels off, a segment that holds the corner fits its majority side
///   and leaves out the rest, and its line extrapolated to the boundary
///   misses the other segment's by up to M/2 samples of slope, though
///   nothing jumped.
///
/// Where the adjacent test gives zero, the gap test compares the robust lines
/// through the M samples ending M/2 before `index` and the M starting M/2
/// after it, across the M samples around `index`. Two steps closer than M
/// (8σ each, 15 samples apart) put their middle level in every adjacent
/// segment that holds both, which no line fits, so the adjacent test gates
/// them out; the gap test sees the levels either side of both. It runs only
/// where both adjacent segments misfit (`GAP_MISFIT`) and each gap segment's
/// fit kept its sample nearest the gap, and its gate is
/// `GAP_MIN_SHIFT_SCATTER`, since it extrapolates M/2 samples further; see
/// `excess_at`.
pub(super) fn step_excess(values: &[f64], index: usize) -> f64 {
    let m = TREND_MIN_SEGMENT_POINTS;
    excess_at(
        values,
        index,
        |start| SegmentFit::new(values, start, (start + m).min(values.len())),
        true,
    )
}

/// `step_excess` with the full M-point segments' fits supplied by `fit`,
/// keyed by start; the adjacent test's segments are clipped at the ends of
/// the series. The gap test runs only `with_gap`.
fn excess_at(
    values: &[f64],
    index: usize,
    fit: impl Fn(usize) -> Option<SegmentFit>,
    with_gap: bool,
) -> f64 {
    let m = TREND_MIN_SEGMENT_POINTS;
    let before = if index >= m {
        fit(index - m)
    } else {
        SegmentFit::new(values, 0, index)
    };
    let (Some(before), Some(after)) = (before, fit(index)) else {
        return 0.0;
    };
    let adjacent = Boundary::between(&before, &after, index);
    let excess = adjacent.excess(values, TREND_MIN_SHIFT_NOISE);
    if excess > 0.0 {
        return excess;
    }
    let half = m / 2;
    if !(with_gap && index >= m + half && index + half + m <= values.len()) {
        return 0.0;
    }
    let (Some(gap_before), Some(gap_after)) = (fit(index - m - half), fit(index + half)) else {
        return 0.0;
    };
    // A step in the part of a gap segment nearest the gap is left out of its
    // fit, a run of samples ending at the segment's edge, and the line
    // describes the level beyond it, not the level at the gap: the step
    // would score here, up to M away from where it is. Only a step in the
    // gap itself is the gap test's to report.
    if !(gap_before.last_kept && gap_after.first_kept) {
        return 0.0;
    }
    let gap = Boundary::between(&gap_before, &gap_after, index);
    // And only where neither adjacent segment fits a line, as when both hold
    // the middle level of two close steps, while the gap's segments do: in
    // noise the gap test's longer extrapolation would otherwise report a
    // step every few hundred splits.
    if before.scatter.min(after.scatter) < GAP_MISFIT * gap.scatter {
        return 0.0;
    }
    gap.excess(values, GAP_MIN_SHIFT_SCATTER)
}

/// Two segments' lines compared at the boundary half a sample before an
/// index.
struct Boundary<'a> {
    before: &'a SegmentFit,
    after: &'a SegmentFit,
    at: f64,
    /// The absolute difference of the lines at the boundary.
    difference: f64,
    /// The worse of the two segments' scatter.
    scatter: f64,
}

impl<'a> Boundary<'a> {
    fn between(before: &'a SegmentFit, after: &'a SegmentFit, index: usize) -> Self {
        let at = index as f64 - 0.5;
        Self {
            before,
            after,
            at,
            difference: (after.at(at) - before.at(at)).abs(),
            scatter: before.scatter.max(after.scatter),
        }
    }

    /// The difference, or zero when it is rounding error, less than `gate`
    /// times the scatter, or `explained_by_corner`.
    fn excess(&self, values: &[f64], gate: f64) -> f64 {
        // On a noiseless ramp the difference is rounding error; do not let it
        // reach a zero noise scale and score as infinite.
        let magnitude = values[self.before.start..self.after.end]
            .iter()
            .fold(0.0_f64, |max, v| max.max(v.abs()));
        if self.difference <= magnitude * 1e-12 {
            return 0.0;
        }
        if self.difference < gate * self.scatter {
            return 0.0;
        }
        if explained_by_corner(values, self.before, self.after, self.at) {
            return 0.0;
        }
        self.difference
    }
}

/// Whether the two lines meeting where they cross, inside the span of the
/// two segments, describe the samples there at least as well as the two
/// lines broken at `boundary` do (by total absolute residual over the span):
/// a change of slope, not a step. Two parallel lines never cross, and a
/// step's lines that cross inside the span (a step followed by a steep ramp)
/// leave the samples between the crossing and the step on the wrong line.
fn explained_by_corner(
    values: &[f64],
    before: &SegmentFit,
    after: &SegmentFit,
    boundary: f64,
) -> bool {
    let convergence = before.line.slope - after.line.slope;
    if convergence == 0.0 {
        return false;
    }
    let corner = boundary - (before.at(boundary) - after.at(boundary)) / convergence;
    if !(corner > before.start as f64 && corner < after.end as f64) {
        return false;
    }
    let cost = |split: f64| -> f64 {
        (before.start..after.end)
            .map(|t| {
                let t_f = t as f64;
                let line = if t_f < split { before } else { after };
                (values[t] - line.at(t_f)).abs()
            })
            .sum()
    };
    cost(corner) <= cost(boundary)
}

/// The neighbourhood of sample `index` in a series of `len`: up to M samples
/// on either side, the sample itself left out. With `split` (a TrendChange
/// within M of `index`), only the sample's own side of it.
fn neighbourhood(
    len: usize,
    index: usize,
    split: Option<usize>,
) -> impl Iterator<Item = usize> + Clone {
    let m = TREND_MIN_SEGMENT_POINTS;
    let (mut lo, mut hi) = (index.saturating_sub(m), (index + 1 + m).min(len));
    match split {
        Some(split) if index >= split => lo = lo.max(split),
        Some(split) => hi = hi.min(split),
        None => {}
    }
    (lo..index).chain((index + 1).min(hi)..hi)
}

/// The deviation of `values[index]` from its neighbourhood (`neighbourhood`):
/// the trimmed mean of up to M samples on either side. With `split`, a
/// sample on the plateau after a step is measured against that plateau, and
/// one before against what preceded it.
pub(super) fn local_deviation(values: &[f64], index: usize, split: Option<usize>) -> f64 {
    let neighbours: Vec<f64> = neighbourhood(values.len(), index, split)
        .map(|i| values[i])
        .collect();
    if neighbours.is_empty() {
        return 0.0;
    }
    (values[index] - trimmed_mean(&neighbours)).abs()
}

/// The floor of the neighbourhood of `values[index]` (`neighbourhood`): its
/// 20th percentile, the lowest sample left after `trimmed_mean`'s trim.
/// Unlike the trimmed mean, a burst does not raise it while at least a fifth
/// of the neighbourhood (plus one) is outside the burst: a burst of up to 16
/// samples at an end of the series or beside a split, and up to 32 with at
/// least 8 samples between it and either (fewer in a series shorter than
/// about 60 samples).
/// `None` when the neighbourhood is empty.
pub(super) fn local_floor(values: &[f64], index: usize, split: Option<usize>) -> Option<f64> {
    let mut neighbours: Vec<f64> = neighbourhood(values.len(), index, split)
        .map(|i| values[i])
        .collect();
    neighbours.sort_by(f64::total_cmp);
    neighbours.get(neighbours.len() / 5).copied()
}

/// The largest magnitude in the neighbourhood of `values[index]`
/// (`neighbourhood`): the scale against which `local_deviation` is rounding.
/// The sample itself is left out: it would raise the bound only by a rounding
/// of the amount it exceeds its neighbours by, and its deviation is at least
/// that amount.
pub(super) fn local_magnitude(values: &[f64], index: usize, split: Option<usize>) -> f64 {
    neighbourhood(values.len(), index, split).fold(0.0_f64, |max, i| max.max(values[i].abs()))
}

/// How finely `values[index]` and its neighbourhood (`neighbourhood`) are
/// resolved, from each sample's `resolution` (the width of the band its value
/// is known within): the larger of the sample's own and the median of its
/// neighbours'. A deviation from the neighbourhood smaller than this is below
/// what the values resolve. `None` when the sample has no resolution.
pub(super) fn local_resolution(
    resolution: &[Option<f64>],
    index: usize,
    split: Option<usize>,
) -> Option<f64> {
    let own = resolution.get(index).copied().flatten()?;
    let mut neighbours: Vec<f64> = neighbourhood(resolution.len(), index, split)
        .filter_map(|i| resolution[i])
        .collect();
    neighbours.sort_by(f64::total_cmp);
    let median = neighbours.get(neighbours.len() / 2).copied().unwrap_or(0.0);
    Some(own.max(median))
}

/// Noise scales of a raw series, in the series' own units, both from its first
/// differences so that a sustained level or slope does not inflate them.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct DifferenceNoise {
    /// Scale for sustained shifts (TrendChange, LevelShift).
    pub trend: f64,
    /// Scale for single samples (PointOutlier).
    pub point: f64,
}

/// 1.4826 * MAD(differences) / sqrt(2) for both scales when the MAD is nonzero:
/// Gaussian differences have sqrt(2) times the samples' standard deviation.
///
/// Quantized or sparse data can have MAD = 0 despite real variation, and the two
/// scales then fall back differently because they score different things:
/// - `trend`: RMS of the differences / sqrt(2). The robust segment fits
///   already leave out isolated blips, so the scale only has to keep a lone
///   sustained step significant; the RMS does, and in a series with a 1-unit
///   and a 1000-unit step the larger one dominates it.
/// - `point`: the lower quartile of |difference - median| / sqrt(2) over the
///   differences where that is more than rounding (1e-9 times the series'
///   largest magnitude), the size of the series' smaller movements. A sample that is one
///   of several similar blips (three 1s in 300 zeros) scores about 1.4, below
///   a real step, and a 1000-unit burst beside even one 1-unit blip scores
///   about 1400. A median would not keep that magnitude when events are few:
///   with one burst and one blip, half the nonzero differences are the
///   burst's. The RMS would score each of the three blips 10, above a 5-sigma
///   step. A lone burst is its own scale and scores about 1.4, as a lone blip
///   does: with nothing else moving there is no smaller activity to measure
///   it against. When no difference is more than rounding from the median (a
///   noiseless ramp), it falls back to `trend`.
pub(super) fn difference_noise(values: &[f64]) -> DifferenceNoise {
    let differences: Vec<f64> = values.windows(2).map(|w| w[1] - w[0]).collect();
    let Ok(mad) = super::mad::perform_mad_analysis(&differences, 1.0) else {
        return DifferenceNoise {
            trend: 0.0,
            point: 0.0,
        };
    };
    if mad.mad > 0.0 {
        let noise = mad.mad * 1.4826 / std::f64::consts::SQRT_2;
        return DifferenceNoise {
            trend: noise,
            point: noise,
        };
    }
    let trend =
        (differences.iter().map(|d| d * d).sum::<f64>() / (2 * differences.len()) as f64).sqrt();
    // A difference within rounding of the series' magnitude is not activity:
    // left in, a 1e-12 residue on a constant 5.0 would be the scale, and a
    // 1-unit blip would score 1e12.
    let resolution = 1e-9 * values.iter().fold(0.0_f64, |max, v| max.max(v.abs()));
    let mut nonzero: Vec<f64> = differences
        .iter()
        .map(|d| (d - mad.median).abs())
        .filter(|d| *d > resolution)
        .collect();
    nonzero.sort_by(f64::total_cmp);
    let point = match nonzero.len() {
        0 => trend,
        n => nonzero[(n - 1) / 4] / std::f64::consts::SQRT_2,
    };
    DifferenceNoise { trend, point }
}

/// Compare two full M-point segments. No split is tested within M points of
/// either end, and recordings shorter than 2M (40 points) have no TrendChange.
fn detect_trend_changes(values: &[f64], noise: f64) -> Vec<TrendChangePoint> {
    let m = TREND_MIN_SEGMENT_POINTS;
    let mut changes: Vec<TrendChangePoint> = Vec::new();
    if values.len() < 2 * m {
        return changes;
    }

    // Compare M-point segments on RAW samples, independently of Allan
    // smoothing or the global mean (which itself changes during a level shift).
    // Every test's segment is one of these, fitted once: each is the after
    // segment of one split and the before segment of another, and the gap
    // test's segments are the adjacent test's of other splits. A robust fit
    // costs an order more than a screening line, so a split is tested only
    // where the screening lines differ by `SCREEN_FRACTION` of what its gate
    // needs; in noise that is a few splits in a hundred.
    let half = m / 2;
    let screens: Vec<Line> = (0..=values.len() - m)
        .map(|start| screening_line(&values[start..start + m]))
        .collect();
    let screened = |before: usize, after: usize, index: usize| -> f64 {
        let at = index as f64 - 0.5;
        (screens[after].at(at - after as f64) - screens[before].at(at - before as f64)).abs()
    };
    let fits: Vec<OnceCell<Option<SegmentFit>>> =
        (0..=values.len() - m).map(|_| OnceCell::new()).collect();
    let fit = |start: usize| *fits[start].get_or_init(|| SegmentFit::new(values, start, start + m));
    let mut candidates = Vec::new();
    for index in m..=values.len() - m {
        let adjacent =
            screened(index - m, index, index) >= SCREEN_FRACTION * TREND_MIN_SHIFT_NOISE * noise;
        let gap = index >= m + half
            && index + half + m <= values.len()
            && screened(index - m - half, index + half, index)
                >= SCREEN_FRACTION * GAP_MIN_SHIFT_SCATTER * noise;
        if !(adjacent || gap) {
            continue;
        }
        let shift = excess_at(values, index, fit, gap);
        let severity_score = noise_units(shift, noise);
        if shift == 0.0 || severity_score < TREND_MIN_SHIFT_NOISE {
            continue;
        }
        candidates.push(TrendChangePoint {
            index,
            severity_score,
        });
    }
    // Pick the strongest split first and merge only within M of a selected
    // split. Discarded crossings must not extend the merge radius: a chain of
    // crossings can otherwise swallow separate steps more than M points apart.
    candidates.sort_by(|a, b| {
        b.severity_score
            .total_cmp(&a.severity_score)
            .then_with(|| a.index.cmp(&b.index))
    });
    let mut score_at = vec![None; values.len() + 1];
    for candidate in &candidates {
        score_at[candidate.index] = Some(candidate.severity_score);
    }
    let apart = |changes: &[TrendChangePoint], index: usize| {
        changes
            .iter()
            .all(|chosen| chosen.index.abs_diff(index) >= m)
    };
    for candidate in &candidates {
        if !apart(&changes, candidate.index) {
            continue;
        }
        // The robust fit leaves out a minority of a segment, so a step scores
        // about the same at every split up to M/2 either side of it, and noise
        // picks among them (with a zero noise scale they all score f64::MAX
        // and tie). Report the split within M/2 that two robust lines fit
        // best over one fixed window around the candidate: off the step, one
        // of the lines spans it and leaves the step's samples as residuals.
        let refined = place(values, candidate.index)
            .filter(|&index| apart(&changes, index))
            .and_then(|index| {
                score_at
                    .get(index)
                    .copied()
                    .flatten()
                    .map(|severity_score| TrendChangePoint {
                        index,
                        severity_score,
                    })
            });
        changes.push(refined.unwrap_or(TrendChangePoint {
            index: candidate.index,
            severity_score: candidate.severity_score,
        }));
    }
    changes.sort_by_key(|change| change.index);
    changes
}

/// The split within M/2 of `index` at which two robust lines fit the samples
/// from M before `index` to M after it with the least total absolute residual.
/// Ties go to the split nearest `index`. `None` when no split leaves two
/// samples either side.
fn place(values: &[f64], index: usize) -> Option<usize> {
    let m = TREND_MIN_SEGMENT_POINTS;
    let (lo, hi) = (index.saturating_sub(m), (index + m).min(values.len()));
    let reach = m / 2;
    (index.saturating_sub(reach).max(lo + 2)..=(index + reach).min(hi.saturating_sub(2)))
        .filter_map(|split| {
            let (_, before, _) = robust_line(&values[lo..split])?;
            let (_, after, _) = robust_line(&values[split..hi])?;
            let cost: f64 = before.iter().chain(&after).sum();
            Some((split, cost))
        })
        .min_by(|a, b| {
            a.1.total_cmp(&b.1)
                .then_with(|| a.0.abs_diff(index).cmp(&b.0.abs_diff(index)))
        })
        .map(|(split, _)| split)
}

/// Detected cliff (dramatic change)
#[derive(Debug, Serialize, Deserialize)]
pub struct CliffPoint {
    pub index: usize,
    pub magnitude: f64,
    pub direction: ChangeDirection,
}

/// Window-based change point (sustained regime shift)
#[derive(Debug, Serialize, Deserialize)]
pub struct WindowChangePoint {
    pub index: usize,
    pub before_mean: f64,
    pub after_mean: f64,
    pub mean_change_pct: f64,
    pub confidence: f64,
    pub allan_significance: f64, // How many times larger than expected variance
}

/// Direction of change
#[derive(Debug, Serialize, Deserialize)]
pub enum ChangeDirection {
    Increase,
    Decrease,
}

/// CUSUM sensitivity level results
#[derive(Debug, Serialize, Deserialize)]
pub struct SensitivityLevel {
    pub name: String,
    pub k_factor: f64,
    pub h_factor: f64,
    pub detected_changes: Vec<usize>,
}

pub(super) fn perform_cusum_analysis_with_allan(
    values: &[f64],
    sample_interval: f64,
    allan_window: f64,
    allan_analysis: &AllanAnalysis,
) -> Result<CusumAnalysis, Box<dyn std::error::Error>> {
    if values.is_empty() {
        return Err("Cannot perform CUSUM analysis on empty dataset".into());
    }

    let mean = values.iter().sum::<f64>() / values.len() as f64;
    let variance = values.iter().map(|v| (v - mean).powi(2)).sum::<f64>() / values.len() as f64;
    let std_dev = variance.sqrt();

    let noise = difference_noise(values);
    let noise_std_dev = noise.trend;
    let trend_changes = detect_trend_changes(values, noise_std_dev);

    // Use Allan-determined window for change-point detection with Allan-based significance
    let window_change_points =
        detect_window_change_points(values, sample_interval, allan_window, allan_analysis);

    let cliffs = detect_cliffs(values, mean, std_dev);

    // Multi-scale CUSUM with different sensitivities; thresholds raised to
    // reduce false positives
    let sensitivity_configs = vec![
        ("High Sensitivity", 0.5, 5.0), // Detect small changes (was 0.25, 2.0)
        ("Medium Sensitivity", 1.0, 6.0), // Standard detection (was 0.5, 4.0)
        ("Low Sensitivity", 1.5, 8.0),  // Only major changes (was 1.0, 6.0)
        ("Cliff Detection", 2.5, 10.0), // Dramatic changes (was 2.0, 8.0)
    ];

    let mut all_change_points = Vec::new();
    let mut sensitivity_levels = Vec::new();

    for (name, k_factor, h_factor) in sensitivity_configs {
        let k = k_factor * std_dev;
        let h = h_factor * std_dev;
        let detected = run_cusum_at_sensitivity(values, mean, k, h);

        all_change_points.extend(&detected);
        sensitivity_levels.push(SensitivityLevel {
            name: name.to_string(),
            k_factor,
            h_factor,
            detected_changes: detected,
        });
    }

    all_change_points.sort_unstable();
    all_change_points.dedup();

    let cliff_indices: Vec<usize> = cliffs.iter().map(|c| c.index).collect();
    let gradual_changes: Vec<usize> = all_change_points
        .iter()
        .filter(|&&idx| !cliff_indices.contains(&idx))
        .copied()
        .collect();

    // Run standard CUSUM for compatibility with increased thresholds
    let k = 1.0 * std_dev; // Increased from 0.5
    let h = 6.0 * std_dev; // Increased from 4.0
    let (positive_shifts, negative_shifts) = run_standard_cusum(values, mean, k, h);

    Ok(CusumAnalysis {
        mean,
        std_dev,
        threshold: h,
        change_points: all_change_points,
        positive_shifts,
        negative_shifts,
        cliffs,
        gradual_changes,
        sensitivity_levels,
        window_change_points,
        trend_changes,
        noise_std_dev,
        point_noise_std_dev: noise.point,
    })
}

/// Interpolate Allan deviation at a specific tau
fn interpolate_allan_dev(allan_analysis: &AllanAnalysis, target_tau: f64) -> f64 {
    if allan_analysis.taus.is_empty() {
        return 0.0;
    }

    // Find the last non-zero deviation (workaround for zeros at large taus)
    let last_nonzero_idx = allan_analysis
        .deviations
        .iter()
        .enumerate()
        .rev()
        .find(|(_, &dev)| dev > 0.0)
        .map(|(i, _)| i);

    let mut below_idx = None;
    let mut above_idx = None;

    for (i, &tau) in allan_analysis.taus.iter().enumerate() {
        // Skip zero deviations
        if allan_analysis.deviations[i] <= 0.0 {
            continue;
        }

        if tau <= target_tau {
            below_idx = Some(i);
        }
        if tau >= target_tau && above_idx.is_none() {
            above_idx = Some(i);
            break;
        }
    }

    match (below_idx, above_idx) {
        (Some(b_idx), Some(a_idx)) if b_idx != a_idx => {
            // Interpolate in log-log space; Allan deviation is roughly power-law in tau
            let tau_b = allan_analysis.taus[b_idx];
            let tau_a = allan_analysis.taus[a_idx];
            let dev_b = allan_analysis.deviations[b_idx];
            let dev_a = allan_analysis.deviations[a_idx];

            // Check for invalid values before logging
            if tau_b <= 0.0 || tau_a <= 0.0 || dev_b <= 0.0 || dev_a <= 0.0 || target_tau <= 0.0 {
                // Fallback to linear interpolation if we can't use log-log
                let t = (target_tau - tau_b) / (tau_a - tau_b);
                dev_b + t * (dev_a - dev_b)
            } else {
                let log_tau = target_tau.ln();
                let log_tau_b = tau_b.ln();
                let log_tau_a = tau_a.ln();
                let log_dev_b = dev_b.ln();
                let log_dev_a = dev_a.ln();

                let t = (log_tau - log_tau_b) / (log_tau_a - log_tau_b);
                let log_dev = log_dev_b + t * (log_dev_a - log_dev_b);
                log_dev.exp()
            }
        }
        (Some(idx), None) => {
            // Extrapolation beyond the range - use the last valid deviation
            // (This handles the case where we're asking for tau beyond the data)
            allan_analysis.deviations[idx]
        }
        (None, Some(idx)) => allan_analysis.deviations[idx],
        (Some(idx), Some(_)) => allan_analysis.deviations[idx], // Same tau
        (None, None) => {
            // No valid (non-zero) data points found
            // Use the last non-zero deviation if available
            last_nonzero_idx
                .map(|i| allan_analysis.deviations[i])
                .unwrap_or(0.0)
        }
    }
}

/// Detect sustained regime shifts using window-based comparison
/// This detects changes in the baseline that persist over time, not just point spikes
fn detect_window_change_points(
    values: &[f64],
    sample_interval: f64,
    allan_window_seconds: f64,
    allan_analysis: &AllanAnalysis,
) -> Vec<WindowChangePoint> {
    let mut change_points = Vec::new();

    if values.len() < 60 {
        // Need at least 60 samples for meaningful windows
        return change_points;
    }

    // Use Allan-determined window size for change-point detection
    // This adapts to the noise characteristics of the metric
    // For regime shift detection, use 2x the Allan window to ensure we capture sustained changes
    let window_duration = (allan_window_seconds * 2.0).clamp(30.0, 120.0);
    let window_size = (window_duration / sample_interval).round() as usize;
    let window_size = window_size.max(10).min(values.len() / 4);

    // Get the Allan deviation at the window tau for significance testing
    let allan_dev_at_tau = interpolate_allan_dev(allan_analysis, window_duration);

    // Slide a window through the data, comparing before/after statistics
    let step_size = window_size / 2; // 50% overlap for better detection

    for i in (window_size..values.len()).step_by(step_size) {
        let before_start = i.saturating_sub(window_size);
        let before_end = i;
        let after_start = i;
        let after_end = (i + window_size).min(values.len());

        if after_end - after_start < window_size / 2 {
            // Not enough data after this point
            break;
        }

        let before_window = &values[before_start..before_end];
        let after_window = &values[after_start..after_end];

        let before_mean = before_window.iter().sum::<f64>() / before_window.len() as f64;
        let after_mean = after_window.iter().sum::<f64>() / after_window.len() as f64;

        let before_var = before_window
            .iter()
            .map(|v| (v - before_mean).powi(2))
            .sum::<f64>()
            / before_window.len() as f64;
        let _before_std = before_var.sqrt();

        let after_var = after_window
            .iter()
            .map(|v| (v - after_mean).powi(2))
            .sum::<f64>()
            / after_window.len() as f64;
        let _after_std = after_var.sqrt();

        let mean_change = (after_mean - before_mean).abs();
        let mean_change_pct = if before_mean.abs() > 0.0 {
            mean_change / before_mean.abs()
        } else {
            0.0
        };

        // Detect significant change using pooled standard error
        let pooled_var = (before_var + after_var) / 2.0;
        let pooled_std = pooled_var.sqrt();
        let std_error = pooled_std
            * ((1.0 / before_window.len() as f64) + (1.0 / after_window.len() as f64)).sqrt();

        // t-statistic for difference of means
        let t_stat = if std_error > 0.0 {
            (after_mean - before_mean).abs() / std_error
        } else {
            0.0
        };

        // Calculate Allan-based significance: how many times larger is the shift vs expected variability?
        let allan_significance = if allan_dev_at_tau > 0.0 {
            mean_change * before_mean.abs() / (allan_dev_at_tau * before_mean.abs())
        } else {
            0.0
        };

        // Require:
        // 1. Statistically significant (t > 3.0)
        // 2. Shift larger than expected variability (allan_significance > 2.0)
        //    This means the shift is 2x larger than normal variance at this timescale
        // 3. Meaningful percentage change (> 10%)
        if t_stat > 3.0 && allan_significance > 2.0 && mean_change_pct > 0.10 {
            // This is a sustained regime shift that exceeds normal variability

            // Confidence based on:
            // - t-statistic (statistical significance)
            // - Allan significance (how abnormal vs expected variance)
            // - Percent change magnitude
            let t_component = (t_stat / 10.0).min(1.0);
            let allan_component = (allan_significance / 10.0).min(1.0);
            let pct_component = (mean_change_pct * 2.0).min(1.0);

            // Weight Allan significance highest, then t-stat, then percent change
            let confidence =
                (allan_component * 0.5 + t_component * 0.3 + pct_component * 0.2).min(1.0);

            let too_close = change_points
                .iter()
                .any(|cp: &WindowChangePoint| cp.index.abs_diff(i) < window_size);

            if !too_close && confidence > 0.4 {
                change_points.push(WindowChangePoint {
                    index: i,
                    before_mean,
                    after_mean,
                    mean_change_pct,
                    confidence,
                    allan_significance,
                });
            }
        }
    }

    change_points.sort_by(|a, b| {
        b.confidence
            .partial_cmp(&a.confidence)
            .unwrap_or(std::cmp::Ordering::Equal)
    });

    change_points
}

/// Detect dramatic cliffs in the data
fn detect_cliffs(values: &[f64], mean: f64, std_dev: f64) -> Vec<CliffPoint> {
    let mut cliffs = Vec::new();

    if values.len() < 2 {
        return cliffs;
    }

    // Calculate coefficient of variation to adapt thresholds
    let cv = if mean.abs() > 0.0 {
        std_dev / mean.abs()
    } else {
        0.0
    };

    // For high-variance metrics (CV > 0.4), use stricter thresholds to avoid noise
    // For low-variance metrics (CV < 0.2), use standard thresholds
    let (absolute_multiplier, relative_threshold) = if cv > 0.4 {
        // High variance - very strict (e.g., blockio, network)
        (5.0, 0.50) // 5 std devs, 50% change
    } else if cv > 0.25 {
        // Moderate variance - strict
        (4.0, 0.35) // 4 std devs, 35% change
    } else {
        // Low variance - standard (e.g., cpu cycles)
        (3.0, 0.25) // 3 std devs, 25% change
    };

    let absolute_threshold = absolute_multiplier * std_dev;

    for i in 1..values.len() {
        let diff = values[i] - values[i - 1];
        let abs_diff = diff.abs();

        // Check both absolute and relative magnitude
        let is_absolute_cliff = abs_diff > absolute_threshold;
        let is_relative_cliff = mean != 0.0 && (abs_diff / mean.abs()) > relative_threshold;

        if is_absolute_cliff || is_relative_cliff {
            // Additional check: is this a sustained change?
            let sustained = if i < values.len() - 1 {
                // Check if the next value maintains the new level
                let next_diff = (values[i + 1] - values[i]).abs();
                next_diff < abs_diff * 0.5 // Next change is much smaller
            } else {
                true // Can't check, assume it's sustained
            };

            if sustained {
                cliffs.push(CliffPoint {
                    index: i,
                    magnitude: abs_diff,
                    direction: if diff > 0.0 {
                        ChangeDirection::Increase
                    } else {
                        ChangeDirection::Decrease
                    },
                });
            }
        }
    }

    if values.len() >= 5 {
        for i in 2..values.len() - 2 {
            let before_avg = (values[i - 2] + values[i - 1]) / 2.0;
            let after_avg = (values[i + 1] + values[i + 2]) / 2.0;
            let window_diff = (after_avg - before_avg).abs();

            // Require stronger evidence for window-based cliff detection
            if window_diff > absolute_threshold * 1.5 {
                // Check if we already detected this cliff
                let already_detected = cliffs.iter().any(|c| c.index.abs_diff(i) <= 1);

                if !already_detected {
                    cliffs.push(CliffPoint {
                        index: i,
                        magnitude: window_diff,
                        direction: if after_avg > before_avg {
                            ChangeDirection::Increase
                        } else {
                            ChangeDirection::Decrease
                        },
                    });
                }
            }
        }
    }

    cliffs.sort_by_key(|c| c.index);
    cliffs
}

/// Run CUSUM at a specific sensitivity level
fn run_cusum_at_sensitivity(values: &[f64], mean: f64, k: f64, h: f64) -> Vec<usize> {
    let mut s_high = 0.0;
    let mut s_low = 0.0;
    let mut change_points = Vec::new();

    for (i, &value) in values.iter().enumerate() {
        s_high = f64::max(0.0, s_high + value - mean - k);
        s_low = f64::max(0.0, s_low + mean - k - value);

        if s_high > h {
            change_points.push(i);
            s_high = 0.0;
        }

        if s_low > h {
            if change_points.last() != Some(&i) {
                change_points.push(i);
            }
            s_low = 0.0;
        }
    }

    change_points
}

/// Run standard CUSUM for compatibility
fn run_standard_cusum(values: &[f64], mean: f64, k: f64, h: f64) -> (Vec<usize>, Vec<usize>) {
    let mut s_high = 0.0;
    let mut s_low = 0.0;
    let mut positive_shifts = Vec::new();
    let mut negative_shifts = Vec::new();

    for (i, &value) in values.iter().enumerate() {
        s_high = f64::max(0.0, s_high + value - mean - k);
        s_low = f64::max(0.0, s_low + mean - k - value);

        if s_high > h {
            positive_shifts.push(i);
            s_high = 0.0;
        }

        if s_low > h {
            negative_shifts.push(i);
            s_low = 0.0;
        }
    }

    (positive_shifts, negative_shifts)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn severity_scores_are_finite_even_for_degenerate_scales() {
        for magnitude in [0.0, 1.0, f64::MAX, f64::INFINITY, f64::NAN] {
            for scale in [0.0, f64::MIN_POSITIVE, 1.0, f64::INFINITY, f64::NAN] {
                let score = noise_units(magnitude, scale);
                assert!(score.is_finite() && score >= 0.0, "{magnitude} {scale}");
            }
        }
    }

    #[test]
    fn trend_changes_require_two_full_segments() {
        let m = TREND_MIN_SEGMENT_POINTS;
        let short: Vec<f64> = (0..2 * m - 1)
            .map(|i| if i < m { 0.0 } else { 5.0 })
            .collect();
        assert!(detect_trend_changes(&short, 1.0).is_empty());
        let exact: Vec<f64> = (0..2 * m).map(|i| if i < m { 0.0 } else { 5.0 }).collect();
        let changes = detect_trend_changes(&exact, 1.0);
        assert_eq!(changes.len(), 1);
        assert_eq!(changes[0].index, m);
        for edge in [m - 1, 100 - m + 1] {
            let values: Vec<f64> = (0..100).map(|i| if i < edge { 0.0 } else { 5.0 }).collect();
            // There is no valid split at the edge. Every reported split must
            // have M actual samples on each side, even for a noiseless step.
            assert!(detect_trend_changes(&values, 1.0)
                .iter()
                .all(|c| c.index >= m && values.len() - c.index >= m));
        }
    }

    #[test]
    fn nearby_threshold_crossings_merge_at_the_strongest_split() {
        let values: Vec<f64> = (0..300).map(|i| if i < 150 { 0.0 } else { 5.0 }).collect();
        let changes = detect_trend_changes(&values, 1.0);
        assert_eq!(changes.len(), 1);
        assert_eq!(changes[0].index, 150);
        assert_eq!(changes[0].severity_score, 5.0);
    }

    #[test]
    fn separate_shifts_and_noiseless_data_are_supported() {
        let values: Vec<f64> = (0..300)
            .map(|i| if (80..200).contains(&i) { 5.0 } else { 0.0 })
            .collect();
        let changes = detect_trend_changes(&values, 0.0);
        assert_eq!(
            changes.iter().map(|c| c.index).collect::<Vec<_>>(),
            [80, 200]
        );
        assert!(changes.iter().all(|c| c.severity_score.is_finite()));
        assert!(detect_trend_changes(&[1.0; 300], 0.0).is_empty());
    }

    #[test]
    fn scores_are_not_capped() {
        assert!(noise_units(200.0, 1.0) > noise_units(150.0, 1.0));
        assert_eq!(noise_units(1e6, 1.0), 1e6);
    }

    #[test]
    fn step_excess_ignores_slope_and_curvature_but_not_a_step() {
        let m = TREND_MIN_SEGMENT_POINTS;
        let ramp: Vec<f64> = (0..100).map(|i| 3.0 * i as f64).collect();
        let quadratic: Vec<f64> = (0..100).map(|i| 0.05 * (i * i) as f64).collect();
        for index in m..=100 - m {
            assert_eq!(step_excess(&ramp, index), 0.0, "ramp at {index}");
            assert!(
                step_excess(&quadratic, index) < 1e-9,
                "quadratic at {index}"
            );
        }
        // A ramp that levels off: the kink is not a step at any split, though
        // a segment that holds the corner fits its majority side and its line
        // misses the other segment's at the boundary.
        let kink: Vec<f64> = (0..100).map(|i| (i.min(50) as f64) * 2.0).collect();
        for index in m..=100 - m {
            assert_eq!(step_excess(&kink, index), 0.0, "kink at {index}");
        }
        let mut stepped = ramp.clone();
        for value in &mut stepped[50..] {
            *value += 7.0;
        }
        assert!((step_excess(&stepped, 50) - 7.0).abs() < 1e-9);
        assert!(detect_trend_changes(&ramp, 0.0).is_empty());
        // A fractional slope leaves rounding error in the fit; with a zero
        // noise scale that error must not score as an infinite step.
        let fractional: Vec<f64> = (0..100).map(|i| 1e9 + 0.37 * i as f64).collect();
        assert!(detect_trend_changes(&fractional, 0.0).is_empty());
        for offset in [0.0, 1e3, 1e9, 1e12] {
            for slope in [0.37, 0.1, 1.0 / 3.0] {
                let ramp: Vec<f64> = (0..100).map(|i| offset + slope * i as f64).collect();
                for index in m..=100 - m {
                    assert_eq!(step_excess(&ramp, index), 0.0, "{offset} {slope} {index}");
                }
            }
        }
    }

    #[test]
    fn difference_noise_fallbacks_differ_by_what_they_score() {
        let mut blips = vec![0.0; 300];
        for index in [75, 150, 225] {
            blips[index] = 1.0;
        }
        let noise = difference_noise(&blips);
        // Six differences of magnitude 1.
        assert_eq!(noise.point, 1.0 / std::f64::consts::SQRT_2);
        assert_eq!(noise.trend, (6.0_f64 / 598.0).sqrt());
        let ramp: Vec<f64> = (0..300).map(|i| 2.0 * i as f64).collect();
        let noise = difference_noise(&ramp);
        assert_eq!(noise.point, noise.trend);
        assert!(noise.trend > 0.0);
    }
}
