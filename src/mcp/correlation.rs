use metriken_query::{MatrixSample, MetricsSource, QueryResult};
use metriken_storage::{is_internal_label, is_storage_key};
use rayon::prelude::*;
use std::collections::HashMap;

// Fixed time intervals optimized for system performance analysis
// Balances coverage with computational efficiency
const TIME_LAGS: &[i32] = &[
    // Immediate effects (key correlations happen here)
    1, 2, 3, 5, 10, // Short-term effects (every 5s)
    15, 20, 25, 30, // Medium-term effects (every 10s)
    40, 50, 60, // Longer-term effects (every 30s)
    90, 120, 150, 180, 210, 240, 270, 300,
];

#[derive(Debug, Clone)]
pub struct CorrelationResult {
    pub metric1: String,
    pub metric2: String,
    pub metric1_name: Option<String>, // Human-readable name
    pub metric2_name: Option<String>, // Human-readable name
    pub max_correlation: f64,
    /// Measurement-uncertainty range of `max_correlation` from input value bands
    /// (rate/histogram acquisition uncertainty). Every value in the range is an
    /// achievable Pearson r given the boxes; `None` when inputs carry no bands.
    pub r_band: Option<(f64, f64)>,
    pub optimal_lag: i64, // Lag in seconds (positive = metric2 lags metric1)
    /// Timestamp-joined pairs the strongest series pair's r used.
    pub sample_count: usize,
    /// Points of that pair's metric 1 and metric 2 series.
    pub points1: usize,
    pub points2: usize,
    pub correlations_at_lag: Vec<LagCorrelation>,
    pub series_pairs: Vec<SeriesCorrelation>,
}

#[derive(Debug, Clone)]
pub struct LagCorrelation {
    pub lag: i64,
    pub correlation: f64,
    /// Timestamp-joined pairs at this lag.
    pub pairs: usize,
}

#[derive(Debug, Clone)]
pub struct SeriesCorrelation {
    pub labels1: HashMap<String, String>,
    pub labels2: HashMap<String, String>,
    pub max_correlation: f64,
    pub r_band: Option<(f64, f64)>,
    pub optimal_lag: i64,
    /// Timestamp-joined pairs at `optimal_lag`.
    pub sample_count: usize,
    /// Points (finite values) of each series, one per slot of the step grid.
    pub points1: usize,
    pub points2: usize,
}

impl SeriesCorrelation {
    /// The fraction of each series' points that `sample_count` pairs used.
    pub fn coverage(&self) -> (f64, f64) {
        coverage(self.sample_count, self.points1, self.points2)
    }

    /// Whether the pairs are less than [`LOW_COVERAGE`] of both series'
    /// points: the series mostly do not overlap in time.
    pub fn low_coverage(&self) -> bool {
        let (c1, c2) = self.coverage();
        c1.max(c2) < LOW_COVERAGE
    }
}

impl CorrelationResult {
    /// As [`SeriesCorrelation::coverage`], for the strongest pair.
    pub fn coverage(&self) -> (f64, f64) {
        coverage(self.sample_count, self.points1, self.points2)
    }

    /// As [`SeriesCorrelation::low_coverage`], for the strongest pair.
    pub fn low_coverage(&self) -> bool {
        let (c1, c2) = self.coverage();
        c1.max(c2) < LOW_COVERAGE
    }
}

fn coverage(pairs: usize, points1: usize, points2: usize) -> (f64, f64) {
    let frac = |points: usize| {
        if points == 0 {
            0.0
        } else {
            pairs as f64 / points as f64
        }
    };
    (frac(points1), frac(points2))
}

/// Calculate cross-correlation between two PromQL expressions
///
/// IMPORTANT: Counter metrics must be wrapped in rate() or irate() functions
/// for meaningful correlation analysis. Raw counter values are monotonically
/// increasing and will show spurious correlations.
///
/// This handles various cases:
/// - Simple metrics: `cpu_usage` vs `memory_used` (for gauges)
/// - Rate queries: `irate(cpu_cycles[5m])` vs `irate(instructions[5m])` (for counters)
/// - Aggregations: `sum by (name) (irate(cgroup_cpu_usage[5m]))` vs `sum by (id) (irate(cpu_usage[5m]))`
/// - Complex expressions: `cpu_usage / cpu_total` vs `memory_used / memory_total`
///
/// Values are paired by time, each point at its nearest step of the grid
/// `start + k * step`: at a lag of k steps, metric 1 at `t` is
/// paired with metric 2 at `t + k * step`, and a time at which either series
/// has no point contributes no pair. Each lag's pairs are detrended against
/// time before Pearson r is taken.
///
/// It also detects lag relationships - for example, if memory pressure leads to
/// increased CPU usage due to garbage collection after a delay.
///
/// The time range and step are determined automatically from the underlying TSDB.
///
/// Note: Use describe_metrics tool to identify counter vs gauge metrics.
pub fn calculate_correlation(
    data: &dyn MetricsSource,
    expr1: &str,
    expr2: &str,
) -> Result<CorrelationResult, Box<dyn std::error::Error>> {
    let (start, end) = data.time_range().unwrap_or((0.0, 0.0));
    let step = data.interval();

    let result1 = data.query_range(expr1, start, end, step)?;
    let result2 = data.query_range(expr2, start, end, step)?;

    let samples1 = extract_matrix_samples(&result1)?;
    let samples2 = extract_matrix_samples(&result2)?;

    if samples1.is_empty() || samples2.is_empty() {
        return Err("No data returned from queries".into());
    }

    let series_results: Vec<_> = samples1
        .par_iter()
        .flat_map(|s1| {
            samples2.par_iter().filter_map(move |s2| {
                calculate_series_cross_correlation(s1, s2, start, step).map(|corr| {
                    SeriesCorrelation {
                        labels1: s1.metric.clone(),
                        labels2: s2.metric.clone(),
                        max_correlation: corr.max_correlation,
                        r_band: corr.r_band,
                        optimal_lag: corr.optimal_lag,
                        sample_count: corr.sample_count,
                        points1: corr.points1,
                        points2: corr.points2,
                    }
                })
            })
        })
        .collect();

    // Best overall correlation = highest absolute value (the last of equals,
    // as `max_by` picks).
    let Some(best) = series_results
        .iter()
        .max_by(|a, b| {
            a.max_correlation
                .abs()
                .partial_cmp(&b.max_correlation.abs())
                .unwrap_or(std::cmp::Ordering::Equal)
        })
        .cloned()
    else {
        return Err("No valid correlations found (insufficient overlapping data)".into());
    };
    let mut series_pairs = series_results;

    let correlations_at_lag = if samples1.len() == 1 && samples2.len() == 1 {
        calculate_lag_correlations(&samples1[0], &samples2[0], start, step)
    } else {
        vec![]
    };

    series_pairs.sort_by(|a, b| {
        b.max_correlation
            .abs()
            .partial_cmp(&a.max_correlation.abs())
            .unwrap_or(std::cmp::Ordering::Equal)
    });

    Ok(CorrelationResult {
        metric1: expr1.to_string(),
        metric2: expr2.to_string(),
        metric1_name: Some(expr1.to_string()),
        metric2_name: Some(expr2.to_string()),
        max_correlation: best.max_correlation,
        r_band: best.r_band,
        optimal_lag: best.optimal_lag,
        sample_count: best.sample_count,
        points1: best.points1,
        points2: best.points2,
        correlations_at_lag,
        series_pairs,
    })
}

/// Fewest timestamp-joined pairs a lag needs before its r is considered.
/// Below this, r on a handful of points reaches +/-1 by chance and would win
/// the search over lags.
const MIN_PAIRS: usize = 10;

/// A correlation whose pairs are less than this fraction of every series'
/// points is flagged as computed on a small overlap
/// ([`SeriesCorrelation::low_coverage`]).
pub const LOW_COVERAGE: f64 = 0.5;

/// One series' points keyed by their slot on the query's step grid,
/// `round((t - start) / step)`, sorted by slot. Non-finite values are
/// dropped; of two points rounding to one slot, the one nearer the slot's
/// grid point is kept (the earlier on a tie).
///
/// Rounding to the grid rather than matching timestamps exactly lets a series
/// evaluated at a slower sampler's row timestamps (metriken-query's
/// cross-cadence evaluation) pair with one evaluated on the grid. A point is
/// paired with the grid point nearest it, up to half a step away, so a lag
/// is resolved to +/-1 step. A query returning more than one point per step
/// keeps one of them, and the series' point count is its slot count.
struct Slotted {
    slots: Vec<i64>,
    values: Vec<f64>,
    /// Per-point `(lo, hi)` band parallel to `values`, when the series
    /// carries one at every point.
    bands: Option<Vec<(f64, f64)>>,
}

impl Slotted {
    fn new(series: &MatrixSample, start: f64, step: f64) -> Self {
        let intervals = series
            .intervals
            .as_ref()
            .filter(|iv| iv.len() == series.values.len());
        let mut points: Vec<_> = series
            .values
            .iter()
            .enumerate()
            .filter(|(_, (t, v))| t.is_finite() && v.is_finite())
            .map(|(i, &(t, v))| {
                let pos = (t - start) / step;
                let slot = pos.round() as i64;
                let off = (pos - slot as f64).abs();
                (slot, off, v, intervals.map(|iv| iv[i]))
            })
            .collect();
        // Stable, so among a slot's points `dedup_by_key` keeps the one
        // nearest the grid point, and the earliest of those.
        points.sort_by(|a, b| a.0.cmp(&b.0).then(a.1.total_cmp(&b.1)));
        points.dedup_by_key(|p| p.0);
        Self {
            slots: points.iter().map(|p| p.0).collect(),
            values: points.iter().map(|p| p.2).collect(),
            bands: points.iter().map(|p| p.3).collect(),
        }
    }

    fn len(&self) -> usize {
        self.slots.len()
    }

    fn span(&self) -> Option<(i64, i64)> {
        Some((*self.slots.first()?, *self.slots.last()?))
    }
}

/// Index pairs `(i, j)` with `b.slots[j] == a.slots[i] + lag`: a positive lag
/// pairs `a` at `t` with `b` at `t + lag * step`. Only times at which both
/// series have a point form a pair.
fn join(a: &Slotted, b: &Slotted, lag: i64) -> Vec<(usize, usize)> {
    use std::cmp::Ordering;
    let mut pairs = Vec::new();
    let (mut i, mut j) = (0, 0);
    while i < a.slots.len() && j < b.slots.len() {
        match b.slots[j].cmp(&(a.slots[i] + lag)) {
            Ordering::Less => j += 1,
            Ordering::Greater => i += 1,
            Ordering::Equal => {
                pairs.push((i, j));
                i += 1;
                j += 1;
            }
        }
    }
    pairs
}

/// The paired points at `lag` as columns: `t` is `a`'s slot, `x` and `y` the
/// two values. `None` when fewer than [`MIN_PAIRS`] pair.
struct Paired {
    idx: Vec<(usize, usize)>,
    t: Vec<f64>,
    x: Vec<f64>,
    y: Vec<f64>,
}

impl Paired {
    fn at(a: &Slotted, b: &Slotted, lag: i64) -> Option<Self> {
        let idx = join(a, b, lag);
        if idx.len() < MIN_PAIRS {
            return None;
        }
        Some(Self {
            t: idx.iter().map(|&(i, _)| a.slots[i] as f64).collect(),
            x: idx.iter().map(|&(i, _)| a.values[i]).collect(),
            y: idx.iter().map(|&(_, j)| b.values[j]).collect(),
            idx,
        })
    }
}

/// `(slope, intercept)` of the least-squares line of `y` against `t`; slope 0
/// when `t` is constant. Computed about the means, since `t` can be large.
fn linear_fit(t: &[f64], y: &[f64]) -> (f64, f64) {
    let n = t.len() as f64;
    let mt = t.iter().sum::<f64>() / n;
    let my = y.iter().sum::<f64>() / n;
    let (mut stt, mut sty) = (0.0, 0.0);
    for (&ti, &yi) in t.iter().zip(y) {
        stt += (ti - mt) * (ti - mt);
        sty += (ti - mt) * (yi - my);
    }
    let slope = if stt > 0.0 { sty / stt } else { 0.0 };
    (slope, my - slope * mt)
}

/// `y` less its linear trend in `t`.
fn detrend(t: &[f64], y: &[f64]) -> Vec<f64> {
    let (slope, intercept) = linear_fit(t, y);
    t.iter()
        .zip(y)
        .map(|(&ti, &yi)| yi - (slope * ti + intercept))
        .collect()
}

/// Pearson r, computed about the means; `None` when either series is
/// constant.
fn pearson_r(x: &[f64], y: &[f64]) -> Option<f64> {
    let n = x.len() as f64;
    let mx = x.iter().sum::<f64>() / n;
    let my = y.iter().sum::<f64>() / n;
    let (mut sxx, mut syy, mut sxy) = (0.0, 0.0, 0.0);
    for (&xi, &yi) in x.iter().zip(y) {
        sxx += (xi - mx) * (xi - mx);
        syy += (yi - my) * (yi - my);
        sxy += (xi - mx) * (yi - my);
    }
    let den = (sxx * syy).sqrt();
    (den > 0.0).then(|| (sxy / den).clamp(-1.0, 1.0))
}

/// Whether `detrended` is rounding error left by detrending `raw`, which is
/// then a straight line in time (a constant included) with nothing to
/// correlate: its residuals' RMS is below 1e-9 of the values' RMS.
fn is_flat(raw: &[f64], detrended: &[f64]) -> bool {
    let scale: f64 = raw.iter().map(|v| v * v).sum();
    let residual: f64 = detrended.iter().map(|v| v * v).sum();
    residual <= scale * 1e-18
}

/// Pearson r of the pairs at `lag` after detrending each side against time
/// over those pairs, and the number of pairs. 0.0 when a side is a straight
/// line in time. `None` when fewer than [`MIN_PAIRS`] pair.
fn correlation_at_lag(a: &Slotted, b: &Slotted, lag: i64) -> Option<(f64, usize)> {
    let p = Paired::at(a, b, lag)?;
    let (dx, dy) = (detrend(&p.t, &p.x), detrend(&p.t, &p.y));
    let r = if is_flat(&p.x, &dx) || is_flat(&p.y, &dy) {
        0.0
    } else {
        pearson_r(&dx, &dy).unwrap_or(0.0)
    };
    Some((r, p.idx.len()))
}

/// The measurement-uncertainty range of r over the same pairs as
/// [`correlation_at_lag`]. Each side's trend is fitted to its nominal values
/// over the pairs and subtracted from the value and both band edges (a shift
/// that keeps each band's width), so the boxes' nominal r is the reported r.
/// `None` unless both series carry bands.
fn correlation_band_at_lag(a: &Slotted, b: &Slotted, lag: i64) -> Option<(f64, f64)> {
    let (band_a, band_b) = (a.bands.as_ref()?, b.bands.as_ref()?);
    let p = Paired::at(a, b, lag)?;
    let boxes = |vals: &[f64], band: &dyn Fn(usize) -> (f64, f64)| {
        let (slope, intercept) = linear_fit(&p.t, vals);
        (0..vals.len())
            .map(|k| {
                let trend = slope * p.t[k] + intercept;
                let (lo, hi) = band(k);
                (vals[k] - trend, lo - trend, hi - trend)
            })
            .collect::<Vec<_>>()
    };
    let bx = boxes(&p.x, &|k| band_a[p.idx[k].0]);
    let by = boxes(&p.y, &|k| band_b[p.idx[k].1]);
    correlation_band(&bx, &by)
}

/// The lags to test, in steps: 0 and +/- each [`TIME_LAGS`] entry up to a
/// third of the time both series span (at least one step), ascending.
fn lag_steps(a: &Slotted, b: &Slotted, step: f64) -> Vec<i64> {
    let overlap_steps = match (a.span(), b.span()) {
        (Some((a0, a1)), Some((b0, b1))) => (a1.min(b1) - a0.max(b0)).max(0),
        _ => 0,
    };
    let max_configured_lag = *TIME_LAGS.last().unwrap_or(&300) as f64;
    let max_lag_seconds = max_configured_lag.min(overlap_steps as f64 * step / 3.0);
    let max_lag = ((max_lag_seconds / step) as i64).max(1);

    let mut lags = vec![0];
    for &seconds in TIME_LAGS {
        let lag = (seconds as f64 / step) as i64; // Truncate towards zero
        if lag > 0 && lag <= max_lag {
            lags.push(lag);
            lags.push(-lag);
        }
    }
    lags.sort();
    lags.dedup();
    lags
}

/// A lag in steps as whole seconds.
fn lag_seconds(lag: i64, step: f64) -> i64 {
    (lag as f64 * step).round() as i64
}

/// Calculate cross-correlation between two specific time series, pairing
/// their points by timestamp on the grid `start + k * step`.
fn calculate_series_cross_correlation(
    series1: &MatrixSample,
    series2: &MatrixSample,
    start: f64,
    step: f64,
) -> Option<CrossCorrelationResult> {
    let a = Slotted::new(series1, start, step);
    let b = Slotted::new(series2, start, step);

    if a.len() < MIN_PAIRS || b.len() < MIN_PAIRS {
        return None; // Need sufficient data for meaningful correlation
    }

    let lag_correlations: Vec<(i64, f64, usize)> = lag_steps(&a, &b, step)
        .into_par_iter()
        .filter_map(|lag| correlation_at_lag(&a, &b, lag).map(|(corr, count)| (lag, corr, count)))
        .collect();

    // Among lags within 1e-9 of the strongest |r|, the smallest |lag| (of
    // -k and +k, -k: `lag_steps` is ascending and `collect` keeps its order).
    // None when no lag has enough pairs or r = 0 at every lag (a series that
    // is a straight line in time).
    let max_abs = lag_correlations
        .iter()
        .map(|c| c.1.abs())
        .fold(0.0, f64::max);
    let &(best_lag_steps, best_correlation, best_sample_count) = lag_correlations
        .iter()
        .filter(|c| c.1.abs() > 1e-9 && c.1.abs() >= max_abs - 1e-9)
        .min_by_key(|c| c.0.abs())?;

    Some(CrossCorrelationResult {
        max_correlation: best_correlation,
        optimal_lag: lag_seconds(best_lag_steps, step),
        sample_count: best_sample_count,
        points1: a.len(),
        points2: b.len(),
        r_band: correlation_band_at_lag(&a, &b, best_lag_steps),
    })
}

#[derive(Debug, Clone)]
struct CrossCorrelationResult {
    max_correlation: f64,
    optimal_lag: i64,
    sample_count: usize,
    points1: usize,
    points2: usize,
    r_band: Option<(f64, f64)>,
}

/// Bound Pearson r over box-constrained points (measurement-uncertainty bands).
///
/// Each aligned point is `(nominal, lo, hi)` — the value is known only to lie in
/// `[lo, hi]`. Returns the `(r_min, r_max)` range of Pearson correlation
/// achievable as every point independently varies within its box, found by
/// greedy corner coordinate-search from several seeds and folded together with
/// the nominal r. Because corners are valid in-box points and the box is
/// connected, the whole returned range is genuinely *achievable* (a subset of
/// the true range — never an over-claim of tightness). Returns `None` when
/// there are too few points or the series is constant (undefined correlation).
fn correlation_band(x: &[(f64, f64, f64)], y: &[(f64, f64, f64)]) -> Option<(f64, f64)> {
    let n = x.len();
    if n < 3 || y.len() != n {
        return None;
    }

    // Running Pearson state over the currently chosen point values.
    struct State {
        n: f64,
        sx: f64,
        sy: f64,
        sxx: f64,
        syy: f64,
        sxy: f64,
        xs: Vec<f64>,
        ys: Vec<f64>,
    }
    impl State {
        fn new(xs: Vec<f64>, ys: Vec<f64>) -> Self {
            let mut s = State {
                n: xs.len() as f64,
                sx: 0.0,
                sy: 0.0,
                sxx: 0.0,
                syy: 0.0,
                sxy: 0.0,
                xs,
                ys,
            };
            for i in 0..s.xs.len() {
                let (xi, yi) = (s.xs[i], s.ys[i]);
                s.sx += xi;
                s.sy += yi;
                s.sxx += xi * xi;
                s.syy += yi * yi;
                s.sxy += xi * yi;
            }
            s
        }
        // Pearson r for the current assignment; None when a series is constant.
        fn r(&self) -> Option<f64> {
            let num = self.n * self.sxy - self.sx * self.sy;
            let den = ((self.n * self.sxx - self.sx * self.sx)
                * (self.n * self.syy - self.sy * self.sy))
                .sqrt();
            (den > 1e-12).then_some(num / den)
        }
        // Set point i to (xc, yc), updating running sums in O(1).
        fn set(&mut self, i: usize, xc: f64, yc: f64) {
            let (xo, yo) = (self.xs[i], self.ys[i]);
            self.sx += xc - xo;
            self.sy += yc - yo;
            self.sxx += xc * xc - xo * xo;
            self.syy += yc * yc - yo * yo;
            self.sxy += xc * yc - xo * yo;
            self.xs[i] = xc;
            self.ys[i] = yc;
        }
    }

    // Greedy corner coordinate-search: from the given seed, repeatedly move each
    // point to the box corner that best improves r in `dir` (+1 max, -1 min),
    // until a full pass makes no change. Returns the best achievable r.
    let optimize = |seed: &[(f64, f64)], dir: f64| -> Option<f64> {
        let xs: Vec<f64> = seed.iter().map(|&(a, _)| a).collect();
        let ys: Vec<f64> = seed.iter().map(|&(_, b)| b).collect();
        let mut st = State::new(xs, ys);
        let mut best = st.r()?;
        loop {
            let mut improved = false;
            for i in 0..n {
                let (_, xlo, xhi) = x[i];
                let (_, ylo, yhi) = y[i];
                let (cur_x, cur_y) = (st.xs[i], st.ys[i]);
                let mut local_best = best;
                let mut local_pick = (cur_x, cur_y);
                for &xc in &[xlo, xhi] {
                    for &yc in &[ylo, yhi] {
                        st.set(i, xc, yc);
                        if let Some(r) = st.r() {
                            if r * dir > local_best * dir {
                                local_best = r;
                                local_pick = (xc, yc);
                            }
                        }
                    }
                }
                st.set(i, local_pick.0, local_pick.1);
                if local_pick != (cur_x, cur_y) {
                    best = local_best;
                    improved = true;
                }
            }
            if !improved {
                break;
            }
        }
        Some(best)
    };

    // Seeds spanning the box: nominal, both diagonals (push +r), and the
    // cross corners (push -r). Search from each to escape local optima.
    let nominal: Vec<(f64, f64)> = x.iter().zip(y).map(|(&(a, ..), &(b, ..))| (a, b)).collect();
    let lo_lo: Vec<(f64, f64)> = x
        .iter()
        .zip(y)
        .map(|(&(_, a, _), &(_, b, _))| (a, b))
        .collect();
    let hi_hi: Vec<(f64, f64)> = x.iter().zip(y).map(|(&(.., a), &(.., b))| (a, b)).collect();
    let lo_hi: Vec<(f64, f64)> = x
        .iter()
        .zip(y)
        .map(|(&(_, a, _), &(.., b))| (a, b))
        .collect();
    let hi_lo: Vec<(f64, f64)> = x
        .iter()
        .zip(y)
        .map(|(&(.., a), &(_, b, _))| (a, b))
        .collect();
    let seeds = [&nominal, &lo_lo, &hi_hi, &lo_hi, &hi_lo];

    // Nominal r is always achievable, so fold it in to guarantee containment.
    let r_nominal = State::new(
        nominal.iter().map(|&(a, _)| a).collect(),
        nominal.iter().map(|&(_, b)| b).collect(),
    )
    .r()?;

    let mut r_min = r_nominal;
    let mut r_max = r_nominal;
    for seed in seeds {
        if let Some(r) = optimize(seed, 1.0) {
            r_max = r_max.max(r);
        }
        if let Some(r) = optimize(seed, -1.0) {
            r_min = r_min.min(r);
        }
    }
    // Correlation is bounded to [-1, 1]; clamp away tiny numerical overshoot.
    Some((r_min.max(-1.0), r_max.min(1.0)))
}

/// Calculate correlations at multiple lags for display
fn calculate_lag_correlations(
    series1: &MatrixSample,
    series2: &MatrixSample,
    start: f64,
    step: f64,
) -> Vec<LagCorrelation> {
    let a = Slotted::new(series1, start, step);
    let b = Slotted::new(series2, start, step);

    if a.len() < MIN_PAIRS || b.len() < MIN_PAIRS {
        return vec![];
    }

    lag_steps(&a, &b, step)
        .into_par_iter()
        .filter_map(|lag| {
            correlation_at_lag(&a, &b, lag).map(|(corr, pairs)| LagCorrelation {
                lag: lag_seconds(lag, step),
                correlation: corr,
                pairs,
            })
        })
        .collect()
}

/// Extract matrix samples from a query result
fn extract_matrix_samples(
    result: &QueryResult,
) -> Result<Vec<MatrixSample>, Box<dyn std::error::Error>> {
    match result {
        QueryResult::Matrix { result, .. } => Ok(result.clone()),
        QueryResult::Vector { result, .. } => {
            // Convert vector to single-sample matrix
            Ok(result
                .iter()
                .map(|s| {
                    MatrixSample::new(s.metric.clone(), vec![s.value])
                        .with_intervals(s.interval.map(|iv| vec![iv]))
                })
                .collect())
        }
        QueryResult::Scalar { result, .. } => {
            // Convert scalar to single-sample matrix
            Ok(vec![MatrixSample::new(HashMap::new(), vec![*result])])
        }
        QueryResult::HistogramHeatmap { .. } => {
            // Histogram heatmap data cannot be converted to matrix samples
            Err(
                "Histogram heatmap data is not suitable for correlation analysis. \
                Use histogram_quantiles() instead."
                    .into(),
            )
        }
    }
}

/// Format correlation result for display
pub fn format_correlation_result(result: &CorrelationResult) -> String {
    let mut output = String::new();

    // Use human-readable names if available, otherwise fall back to queries
    let display1 = result.metric1_name.as_ref().unwrap_or(&result.metric1);
    let display2 = result.metric2_name.as_ref().unwrap_or(&result.metric2);

    output.push_str(&format!(
        "Cross-Correlation Analysis\n\
         ==========================\n\
         Metric 1: {display1}\n"
    ));

    // If we have a name, also show the query
    if result.metric1_name.is_some() {
        output.push_str(&format!("  Query: {}\n", result.metric1));
    }

    output.push_str(&format!("Metric 2: {display2}\n"));

    if result.metric2_name.is_some() {
        output.push_str(&format!("  Query: {}\n", result.metric2));
    }

    output.push_str(&format!("\nMax correlation: {:.4}", result.max_correlation));
    if let Some((lo, hi)) = result.r_band {
        // Achievable range of r given measurement-uncertainty bands on the inputs.
        output.push_str(&format!(" [{lo:.4}, {hi:.4}]"));
    }
    output.push_str(&format!("\nOptimal lag: {} seconds\n", result.optimal_lag));

    if result.optimal_lag > 0 {
        output.push_str(&format!(
            "  → {} leads {} by {} seconds\n",
            display1,
            display2,
            result.optimal_lag.abs()
        ));
    } else if result.optimal_lag < 0 {
        output.push_str(&format!(
            "  → {} leads {} by {} seconds\n",
            display2,
            display1,
            result.optimal_lag.abs()
        ));
    } else {
        output.push_str("  → No lag detected (synchronous correlation)\n");
    }

    let (c1, c2) = result.coverage();
    output.push_str(&format!(
        "Sample pairs: {} ({:.1}% of metric 1's {} points, {:.1}% of metric 2's {} points)\n\
         Interpretation: {}\n",
        result.sample_count,
        c1 * 100.0,
        result.points1,
        c2 * 100.0,
        result.points2,
        interpret_correlation(result.max_correlation)
    ));
    if result.low_coverage() {
        output.push_str(&format!(
            "Warning: the pairs are under {:.0}% of both series' points, so r describes\n\
             only the times both series have points.\n",
            LOW_COVERAGE * 100.0
        ));
    }

    if !result.correlations_at_lag.is_empty() {
        output.push_str("\nCorrelation at different lags:\n");
        for lag_corr in &result.correlations_at_lag {
            output.push_str(&format!(
                "  Lag {:+3}s: {:.4} (n={})\n",
                lag_corr.lag, lag_corr.correlation, lag_corr.pairs
            ));
        }
    }

    // Always show series details to identify which specific series correlated
    if !result.series_pairs.is_empty() {
        // Check if we have complex expressions
        let expr1_is_complex = result.metric1.contains('/')
            || result.metric1.contains('*')
            || result.metric1.contains('+')
            || result.metric1.contains('-');
        let expr2_is_complex = result.metric2.contains('/')
            || result.metric2.contains('*')
            || result.metric2.contains('+')
            || result.metric2.contains('-');

        if expr1_is_complex || expr2_is_complex {
            output.push_str("\nNote: Complex expressions used in correlation\n");
            if expr1_is_complex {
                output.push_str(&format!("  Expression 1: {}\n", result.metric1));
            }
            if expr2_is_complex {
                output.push_str(&format!("  Expression 2: {}\n", result.metric2));
            }
        }

        output.push_str(&format!(
            "\nSeries-level correlations ({} pair{}):\n",
            result.series_pairs.len(),
            if result.series_pairs.len() == 1 {
                ""
            } else {
                "s"
            }
        ));

        // Show top correlations (or the single correlation if only one)
        let show_count = 10.min(result.series_pairs.len()); // Show up to 10 for better visibility

        for (i, pair) in result.series_pairs.iter().take(show_count).enumerate() {
            let band = pair
                .r_band
                .map(|(lo, hi)| format!(" [{lo:.4}, {hi:.4}]"))
                .unwrap_or_default();
            let (c1, c2) = pair.coverage();
            output.push_str(&format!(
                "\n{}. r={:.4}{} at lag={}s (n={}, {:.0}%/{:.0}% of points){}",
                i + 1,
                pair.max_correlation,
                band,
                pair.optimal_lag,
                pair.sample_count,
                c1 * 100.0,
                c2 * 100.0,
                if pair.low_coverage() {
                    " low overlap"
                } else {
                    ""
                }
            ));

            // Format labels compactly with deterministic ordering
            let format_labels = |labels: &HashMap<String, String>| -> String {
                let metric_name = labels
                    .get("metric")
                    .or_else(|| labels.get("__name__"))
                    .map(|s| s.as_str());

                let mut label_parts = Vec::new();

                // 'id' goes first if present
                if let Some(id_value) = labels.get("id") {
                    label_parts.push(format!("id=\"{id_value}\""));
                }

                let mut remaining_labels: Vec<(String, String)> = labels
                    .iter()
                    // Storage keys and internal labels are not part of a
                    // selector a person would write back.
                    .filter(|(k, _)| {
                        k.as_str() != "id" && !is_storage_key(k) && !is_internal_label(k)
                    })
                    .map(|(k, v)| (k.clone(), v.clone()))
                    .collect();
                remaining_labels.sort_by(|a, b| a.0.cmp(&b.0));

                for (k, v) in remaining_labels {
                    label_parts.push(format!("{k}=\"{v}\""));
                }

                // Format based on whether we have a metric name
                match metric_name {
                    Some(name)
                        if !name.is_empty()
                            && name != "division_result"
                            && name != "multiplication_result" =>
                    {
                        // Normal metric with a proper name
                        if label_parts.is_empty() {
                            name.to_string()
                        } else {
                            format!("{}{{{}}}", name, label_parts.join(","))
                        }
                    }
                    _ => {
                        // Complex expression or unknown metric - just show labels
                        if label_parts.is_empty() {
                            "{}".to_string()
                        } else {
                            format!("{{{}}}", label_parts.join(","))
                        }
                    }
                }
            };

            output.push_str(&format!(
                "\n   {} vs {}",
                format_labels(&pair.labels1),
                format_labels(&pair.labels2)
            ));
        }

        if result.series_pairs.len() > show_count {
            output.push_str(&format!(
                "\n... and {} more pairs",
                result.series_pairs.len() - show_count
            ));
        }
    }

    if result.r_band.is_some() || result.series_pairs.iter().any(|p| p.r_band.is_some()) {
        output.push_str(
            "\n[lo, hi] after r is the correlation's measurement-uncertainty range: the span of\n\
             Pearson r still achievable given the input value bands (rate/histogram acquisition\n\
             uncertainty). A wide range means the correlation is measurement-limited.\n",
        );
    }
    output.push_str(
        "\nNote: values are paired by time, each point at its nearest step of the query grid;\n\
         a step at which either series has no point is left out. Each lag's pairs are\n\
         detrended against time before r is computed.\n",
    );
    output.push_str(
        "Positive lag means metric 2 follows metric 1 (metric 1 is leading indicator).\n",
    );

    output
}

fn interpret_correlation(r: f64) -> &'static str {
    let abs_r = r.abs();
    if abs_r >= 0.9 {
        if r > 0.0 {
            "Very strong positive correlation"
        } else {
            "Very strong negative correlation"
        }
    } else if abs_r >= 0.7 {
        if r > 0.0 {
            "Strong positive correlation"
        } else {
            "Strong negative correlation"
        }
    } else if abs_r >= 0.5 {
        if r > 0.0 {
            "Moderate positive correlation"
        } else {
            "Moderate negative correlation"
        }
    } else if abs_r >= 0.3 {
        if r > 0.0 {
            "Weak positive correlation"
        } else {
            "Weak negative correlation"
        }
    } else {
        "Very weak or no correlation"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Plain Pearson r over aligned nominal slices, for asserting containment.
    fn pearson(x: &[f64], y: &[f64]) -> f64 {
        let n = x.len() as f64;
        let sx: f64 = x.iter().sum();
        let sy: f64 = y.iter().sum();
        let sxx: f64 = x.iter().map(|v| v * v).sum();
        let syy: f64 = y.iter().map(|v| v * v).sum();
        let sxy: f64 = x.iter().zip(y).map(|(a, b)| a * b).sum();
        (n * sxy - sx * sy) / ((n * sxx - sx * sx) * (n * syy - sy * sy)).sqrt()
    }

    // Build (nominal, lo, hi) boxes with a symmetric half-width around nominal.
    fn boxes(vals: &[f64], hw: f64) -> Vec<(f64, f64, f64)> {
        vals.iter().map(|&v| (v, v - hw, v + hw)).collect()
    }

    #[test]
    fn zero_width_bands_collapse_to_nominal_r() {
        let xv = [1.0, 2.0, 3.0, 4.0, 5.0];
        let yv = [1.0, 2.0, 3.0, 4.0, 5.0];
        let x = boxes(&xv, 0.0);
        let y = boxes(&yv, 0.0);
        let (lo, hi) = correlation_band(&x, &y).expect("band");
        let r = pearson(&xv, &yv);
        assert!((lo - r).abs() < 1e-9, "lo {lo} == nominal {r}");
        assert!((hi - r).abs() < 1e-9, "hi {hi} == nominal {r}");
    }

    #[test]
    fn wide_bands_widen_and_contain_nominal() {
        // Perfectly correlated nominally (r = 1), but wide bands on y let the
        // correlation drop well below 1. r can never exceed 1.
        let xv = [1.0, 2.0, 3.0, 4.0, 5.0];
        let yv = [1.0, 2.0, 3.0, 4.0, 5.0];
        let x = boxes(&xv, 0.0);
        let y = boxes(&yv, 2.0);
        let (lo, hi) = correlation_band(&x, &y).expect("band");
        let r = pearson(&xv, &yv); // 1.0
        assert!(
            lo <= r + 1e-9 && r <= hi + 1e-9,
            "nominal {r} in [{lo}, {hi}]"
        );
        assert!(lo < r - 0.05, "wide bands drop r below nominal: lo={lo}");
        assert!(hi <= 1.0 + 1e-9, "r cannot exceed 1: hi={hi}");
    }

    #[test]
    fn bands_can_lift_negative_correlation() {
        // Anti-correlated nominally (r = -1); wide bands let r rise toward 0+.
        let xv = [1.0, 2.0, 3.0, 4.0, 5.0];
        let yv = [5.0, 4.0, 3.0, 2.0, 1.0];
        let x = boxes(&xv, 0.0);
        let y = boxes(&yv, 3.0);
        let (lo, hi) = correlation_band(&x, &y).expect("band");
        let r = pearson(&xv, &yv); // -1.0
        assert!(
            lo <= r + 1e-9 && r <= hi + 1e-9,
            "nominal {r} in [{lo}, {hi}]"
        );
        assert!(hi > r + 0.1, "wide bands lift r above -1: hi={hi}");
        assert!(lo >= -1.0 - 1e-9, "r cannot go below -1: lo={lo}");
    }

    fn ramp_sample(offset: f64, n: usize, band_hw: Option<f64>) -> MatrixSample {
        let values: Vec<(f64, f64)> = (0..n)
            .map(|i| (i as f64, offset + i as f64 + (i % 3) as f64))
            .collect();
        let intervals = band_hw.map(|hw| values.iter().map(|(_, v)| (v - hw, v + hw)).collect());
        MatrixSample::new(HashMap::new(), values).with_intervals(intervals)
    }

    #[test]
    fn series_correlation_carries_r_band_when_inputs_have_bands() {
        // Two nearly-parallel ramps → strong positive correlation.
        let s1 = ramp_sample(0.0, 15, Some(1.5));
        let s2 = ramp_sample(10.0, 15, Some(1.5));
        let corr = calculate_series_cross_correlation(&s1, &s2, 0.0, 1.0).expect("correlation");
        let (lo, hi) = corr.r_band.expect("r_band present when inputs carry bands");
        assert!(
            lo <= corr.max_correlation + 1e-9 && corr.max_correlation <= hi + 1e-9,
            "nominal r={} within band [{lo}, {hi}]",
            corr.max_correlation
        );
        assert!(lo >= -1.0 - 1e-9 && hi <= 1.0 + 1e-9, "band within [-1, 1]");
    }

    #[test]
    fn series_correlation_has_no_r_band_without_input_bands() {
        let s1 = ramp_sample(0.0, 15, None);
        let s2 = ramp_sample(10.0, 15, None);
        let corr = calculate_series_cross_correlation(&s1, &s2, 0.0, 1.0).expect("correlation");
        assert!(
            corr.r_band.is_none(),
            "no band emitted when inputs lack intervals"
        );
    }

    /// Deterministic pseudo-random values with no trend, so a correlation can
    /// only come from two series sharing them at the same times.
    fn noise(t: u64) -> i64 {
        // splitmix64's output function.
        let mut z = t.wrapping_add(0x9e37_79b9_7f4a_7c15);
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        ((z ^ (z >> 31)) % 1000) as i64
    }

    /// A combined archive of three recordings, each a gauge sampled once a
    /// second at `noise(t)`: `host_load` over t = 0..600, `sub_load` over
    /// t = 300..360 only, and `gappy_load` over t = 0..600 less 200..400.
    fn coverage_archive() -> (tempfile::TempDir, std::sync::Arc<dyn MetricsSource>) {
        use ::rez::fixtures::{gauge, map, snap, write_dendro, Finish, Source, ANCHOR};
        let source = |host: &str, metric: &str, ticks: Vec<u64>| Source {
            labels: map(&[("source", "rezolus"), ("host", host)]),
            metadata: map(&[("source", "rezolus")]),
            rows: ticks
                .into_iter()
                .map(|t| {
                    let ts = ANCHOR + t * 1_000_000_000;
                    (
                        snap(ts, vec![], vec![gauge(metric, "test", noise(t), None)]),
                        ts,
                    )
                })
                .collect(),
        };
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("coverage.dendro");
        write_dendro(
            &path,
            &[
                source("a", "host_load", (0..600).collect()),
                source("b", "sub_load", (300..360).collect()),
                source(
                    "c",
                    "gappy_load",
                    (0..600).filter(|t| !(200..400).contains(t)).collect(),
                ),
            ],
            None,
            Finish::Finalized,
        );
        let reader =
            crate::mcp::open_source_selected(&path, &crate::mcp::RecordingSelector::default())
                .unwrap();
        (dir, reader)
    }

    #[test]
    fn sub_window_series_pairs_by_timestamp() {
        let (_dir, reader) = coverage_archive();
        let result = calculate_correlation(reader.as_ref(), "host_load", "sub_load").unwrap();
        assert!(
            result.max_correlation > 0.95,
            "sub_load equals host_load over its minute: r = {}",
            result.max_correlation
        );
        assert_eq!(result.optimal_lag, 0);
        // 60 rows; the engine holds a gauge's last value one step further.
        assert!(
            (60..=61).contains(&result.sample_count),
            "{}",
            result.sample_count
        );
        assert_eq!(result.points1, 600);
        assert_eq!(result.points2, result.sample_count);
        let (c1, c2) = result.coverage();
        assert!(c1 < 0.11 && c2 == 1.0, "coverage {c1} {c2}");
        assert!(!result.low_coverage(), "all of sub_load is paired");
        let text = format_correlation_result(&result);
        assert!(
            text.contains("100.0% of metric 2's"),
            "coverage is reported:\n{text}"
        );
    }

    #[test]
    fn gap_does_not_shift_later_points() {
        let (_dir, reader) = coverage_archive();
        let result = calculate_correlation(reader.as_ref(), "host_load", "gappy_load").unwrap();
        assert!(
            result.max_correlation > 0.99,
            "gappy_load equals host_load wherever it has a point: r = {}",
            result.max_correlation
        );
        assert_eq!(result.optimal_lag, 0);
        // 400 rows, plus the held step after the last row before the gap.
        assert!(
            (400..=401).contains(&result.sample_count),
            "{}",
            result.sample_count
        );
    }

    fn banded(sample: MatrixSample, hw: f64) -> MatrixSample {
        let intervals = sample
            .values
            .iter()
            .map(|(_, v)| (v - hw, v + hw))
            .collect();
        sample.with_intervals(Some(intervals))
    }

    #[test]
    fn r_band_uses_the_timestamp_joined_pairs() {
        // y covers t = 100..160 of x's 0..300 and equals it there; narrow
        // bands on both. The band must describe those 60 pairs: near 1.
        let x = banded(sample_at(0..300, 1.0, |t| noise(t) as f64), 1.0);
        let y = banded(sample_at(100..160, 1.0, |t| noise(t) as f64), 1.0);
        let corr = calculate_series_cross_correlation(&x, &y, 1000.0, 1.0).expect("correlation");
        assert!(corr.max_correlation > 0.999, "r = {}", corr.max_correlation);
        assert_eq!((corr.optimal_lag, corr.sample_count), (0, 60));
        let (lo, hi) = corr.r_band.expect("both series carry bands");
        assert!(
            lo <= corr.max_correlation && corr.max_correlation <= hi,
            "r {} in [{lo}, {hi}]",
            corr.max_correlation
        );
        assert!(lo > 0.99, "band over the joined pairs: [{lo}, {hi}]");
    }

    #[test]
    fn tied_lags_report_the_smallest() {
        // x holds each value for 10 s; y reads it once, at the block's last
        // second. Lags -9..=0 all pair y with its own block: r = 1 for each.
        let x = sample_at(0..400, 1.0, |t| noise(t / 10) as f64);
        let y = sample_at((0..40).map(|k| 10 * k + 9), 1.0, |t| noise(t / 10) as f64);
        // y is metric 1 here, so the tied lags are -9..=0 and lag -5 is the
        // first of them visited.
        let corr = calculate_series_cross_correlation(&y, &x, 1000.0, 1.0).expect("correlation");
        assert!(corr.max_correlation > 0.999, "r = {}", corr.max_correlation);
        assert_eq!(corr.optimal_lag, 0);
    }

    #[test]
    fn a_slot_keeps_the_point_on_its_grid_point() {
        // x every 0.5 s, y every 1 s, equal where both have a point. The x
        // point at k - 0.5 s rounds into slot k along with the one at k; only
        // the one at k pairs with y's value there.
        let x = sample_at(0..400, 0.5, |t| noise(t) as f64);
        let y = sample_at(0..200, 1.0, |t| noise(2 * t) as f64);
        let corr = calculate_series_cross_correlation(&x, &y, 1000.0, 1.0).expect("correlation");
        assert!(corr.max_correlation > 0.999, "r = {}", corr.max_correlation);
        assert_eq!(corr.optimal_lag, 0);
        // Slots 0..=200: the last x point, at 199.5 s, rounds into slot 200.
        assert_eq!(corr.points1, 201);
    }

    #[test]
    fn small_overlap_is_flagged() {
        // x over 0..100, y over 80..180: 20 shared seconds, 20% of each.
        let x = sample_at(0..100, 1.0, |t| noise(t) as f64);
        let y = sample_at(80..180, 1.0, |t| noise(t) as f64);
        let corr = calculate_series_cross_correlation(&x, &y, 1000.0, 1.0).expect("correlation");
        assert_eq!((corr.optimal_lag, corr.sample_count), (0, 20));
        let pair = SeriesCorrelation {
            labels1: HashMap::new(),
            labels2: HashMap::new(),
            max_correlation: corr.max_correlation,
            r_band: corr.r_band,
            optimal_lag: corr.optimal_lag,
            sample_count: corr.sample_count,
            points1: corr.points1,
            points2: corr.points2,
        };
        assert_eq!(pair.coverage(), (0.2, 0.2));
        assert!(pair.low_coverage());
    }

    fn sample_at(
        ticks: impl Iterator<Item = u64>,
        step: f64,
        value: impl Fn(u64) -> f64,
    ) -> MatrixSample {
        MatrixSample::new(
            HashMap::new(),
            ticks
                .map(|t| (1000.0 + t as f64 * step, value(t)))
                .collect(),
        )
    }

    #[test]
    fn positive_lag_means_metric2_follows_metric1() {
        // y(t) = x(t - 3): metric 2 repeats metric 1 three seconds later.
        let x = sample_at(0..200, 1.0, |t| noise(t) as f64);
        let y = sample_at(0..200, 1.0, |t| noise(t.wrapping_sub(3)) as f64);
        let corr = calculate_series_cross_correlation(&x, &y, 1000.0, 1.0).expect("correlation");
        assert!(corr.max_correlation > 0.99, "r = {}", corr.max_correlation);
        assert_eq!(corr.optimal_lag, 3);
    }

    #[test]
    fn sub_second_step_reports_lag_in_seconds() {
        // 250 ms step; y repeats x 2 s (8 steps) later.
        let x = sample_at(0..800, 0.25, |t| noise(t) as f64);
        let y = sample_at(0..800, 0.25, |t| noise(t.wrapping_sub(8)) as f64);
        let corr = calculate_series_cross_correlation(&x, &y, 1000.0, 0.25).expect("correlation");
        assert!(corr.max_correlation > 0.99, "r = {}", corr.max_correlation);
        assert_eq!(corr.optimal_lag, 2);
    }
}
