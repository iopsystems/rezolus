//! Sampling figures for a chart: for a query over a range, each selector it
//! reads, the interval at which that selector's series were sampled, where
//! samples are missing, how regular the sampling was, and how many samples
//! each drawn point covers.
//!
//! One function, [`fidelity`], over any [`MetricsSource`], so the server
//! viewer (`/api/v1/fidelity`) and the WASM viewer (`Viewer::fidelity`)
//! answer from the same code, through whatever wrapper each puts around a
//! recording (a combined view's scoped reader, a followed archive, a
//! comparison's arm): the scope and rewrites those apply to a range query
//! apply here too.
//!
//! # Where the figures come from
//!
//! Intervals are measured from the samples' own timestamps.
//! `MetricsSource::interval()` is one nominal value for a whole archive (a
//! 60 s sampler and a 1 s one both answer 1 s), so it is not used. The
//! timestamps of a selector are read with a [`RateMode::Raw`] query, which
//! places points at the real sample times rather than on the step grid:
//!
//! - a gauge: `count(SEL)`, a point at every sample;
//! - a counter: `count(irate(SEL[R]))` (`R` is [`OUTSIDE`]), a point at every sample after the
//!   first, but the first after a hole longer than four of the counter's
//!   intervals; each interval of that read longer than three medians is
//!   read again with `count(rate(SEL[W]))`, `W` spanning it, which has
//!   that sample (see `instants`).
//! - a histogram: `histogram_irate(SEL)`, a point at every row after the
//!   first two of the recording, whether or not the row holds new
//!   observations (`histogram_count` gives none for a row without, so an
//!   idle histogram would read as sampled rarely).
//!
//! A gauge histogram has no raw form (its functions evaluate on the grid),
//! so it is listed with `measured: false` and no figures.
//!
//! So a counter's read has no point at its first row, and a histogram's none
//! at its first two: [`Cadence::samples`] counts the points of the read, not
//! the rows.
//!
//! `SEL` is each series selector as the query writes it
//! (`cpu_usage{state="user"}`, `{__name__="disk", dev="b"}`), found by
//! [`crate::combined::selector_spans`], so the timestamps are those of the
//! series the chart reads, and two selectors of one metric are measured
//! apart. A regex on the name (`{__name__=~"a|b"}`) is not resolved to the
//! metrics it matches: the query parser reports the pattern itself as the
//! name, so it is listed as kind `pattern`, `measured: false`, and the
//! verdict is [`Verdict::Unknown`] unless another selector is degraded. A
//! name the source does not hold is kind `absent`: when another selector
//! was measured it is listed in [`Fidelity::absent`] and the others decide
//! the verdict (`x or absent` is drawn from `x` alone); else it is unknown.
//! `offset` and `@` are not applied. The series of one selector are joined into one set of instants:
//! they are read by one sampler, on one schedule. A query over several
//! recordings without a scope joins their instants too, which reads as
//! jitter; the viewers' per-recording plots carry a scope.
//!
//! The instants are read from [`OUTSIDE`] before the range to [`OUTSIDE`]
//! after it (within the recording), so the median comes from more than the
//! samples in view and a hole across an edge of the view is seen. When that
//! leaves no sample on one side of the view, or fewer than three in all, they
//! are read again with [`MAX_OUTSIDE`]. Counts, the first and last sample,
//! the spread of intervals, jitter and gaps are of the view; the median is of
//! the whole read.
//!
//! Not given here: the nominal interval a sampler was configured with (a
//! recording does not carry it per sampler: `sampling_interval_ms` is the
//! stream's interval, the fastest any sampler is read), and the width of each
//! sample's acquisition window (a query result carries the rate band the
//! windows produce, not the windows). Both need the archive's tables, which
//! the viewers reach only through `MetricsSource`.

use std::collections::BTreeMap;

use metriken_query::{MetricsSource, QueryError, QueryOptions, QueryResult, RateMode};
use serde::Serialize;

use crate::combined::selector_spans;

/// An interval longer than this many times the selector's median interval
/// is a gap: at least one sample is missing there.
pub const GAP_FACTOR: f64 = 1.5;

/// A selector whose median interval is at least this many times the
/// plotted step has at least half the drawn points between two samples.
pub const COARSE_FACTOR: f64 = 2.0;

/// The quantile of the intervals' deviation from the median that the
/// jitter figure reports.
pub const JITTER_QUANTILE: f64 = 0.95;

/// Jitter is degraded when [`JITTER_QUANTILE`] of the deviation exceeds this
/// fraction of the median interval.
pub const JITTER_FRACTION: f64 = 0.5;

/// Seconds read before and after the range on the first read, and the
/// window of a counter's `rate` when it has too many holes to read each.
pub const OUTSIDE: f64 = 120.0;

/// A counter's interval longer than this many times its median, in the
/// raw `irate` read, is read again with a `rate` spanning it (see
/// [`instants`]): the engine's raw `irate` drops a pair further apart than
/// four of the counter's intervals.
const HOLE_FACTOR: f64 = 3.0;

/// More such intervals than this, and the counter is read once with a
/// `rate` over [`OUTSIDE`] instead.
const MAX_HOLE_READS: usize = 32;

/// Seconds read before and after the range on the second read, which is
/// made only for a selector the first read left without a sample on one
/// side of the view or with fewer than three samples.
pub const MAX_OUTSIDE: f64 = 3600.0;

/// The engine moves a query's points off the step grid only when its
/// samplers differ in cadence by at least 2x (metriken-query's
/// `cross_cadence`). It measures over each whole table, not the view, so the
/// query is run to see where its points are when the measured selectors
/// differ by this much.
const CROSS_CADENCE_CHECK: f64 = 1.5;

/// The fidelity of one query over one range, as [`fidelity`] gives it.
/// Times and intervals are in seconds.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Fidelity {
    /// The query's step.
    pub step: f64,
    /// The spacing of the points the chart draws: the display bucket width
    /// for a display query whose budget is coarser than the evaluation
    /// spacing, else the evaluation spacing (the step, or the median spacing
    /// of the engine's points when [`evaluated_at`](Self::evaluated_at) is
    /// set).
    pub plotted_step: f64,
    /// What one drawn point is.
    pub statistic: Statistic,
    /// How many evaluations of the query each drawn point summarizes, on
    /// average.
    pub evaluations_per_point: f64,
    /// The selector whose cadence the engine evaluated the query at instead
    /// of the step grid (the slowest measured one), when its points were not
    /// on the grid. The engine does this for a query over one recording
    /// reading samplers at least 2x apart in cadence, the slow one coarser
    /// than the step.
    pub evaluated_at: Option<String>,
    /// The selector with the longest median interval.
    pub coarsest: Option<String>,
    /// Samples of [`coarsest`](Self::coarsest) per drawn point, on average:
    /// `plotted_step / median_interval`. At a value `p` below 1, about one
    /// point in `1 / p` is at a sample and the others stand between two:
    /// below 0.5, most do.
    pub samples_per_point: Option<f64>,
    /// Each selector the query reads, coarsest first.
    pub metrics: Vec<Cadence>,
    /// Whether the chart is faithful. Read this, not an empty
    /// [`degraded`](Self::degraded): a chart nothing could be judged from
    /// has no degraded reason and is [`Verdict::Unknown`].
    pub verdict: Verdict,
    /// Each way the chart is degraded; empty when it is not.
    pub degraded: Vec<Degraded>,
    /// The selectors nothing could be judged from: those not measured (a
    /// gauge histogram, a name pattern, a failed read, and a name the source
    /// does not hold when no selector was measured), and those measured with
    /// no point in view and too few around it for an interval.
    pub unknown: Vec<String>,
    /// The names the source does not hold, when another selector was
    /// measured: they draw nothing, so the measured selectors decide the
    /// verdict.
    pub absent: Vec<String>,
}

/// How a display query made the chart's points: its budget, and the range
/// it was fetched for, which a zoomed chart shows part of. The bucket width
/// is that of the drawn data, so it is computed over this range, not the
/// view.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Display {
    pub points: usize,
    pub start: f64,
    pub end: f64,
}

/// Whether a chart is faithful to its samples.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Verdict {
    /// Every selector was judged and none is degraded.
    Faithful,
    /// At least one [`Degraded`] reason.
    Degraded,
    /// Nothing is degraded, but a selector could not be judged
    /// ([`Fidelity::unknown`]), or the query reads no selector.
    Unknown,
}

/// What one drawn point is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Statistic {
    /// The query's value at one evaluation.
    Point,
    /// The median of the evaluations in one display bucket, drawn with the
    /// bucket's inner band and min/max envelope.
    Median,
    /// A column of a `histogram_heatmap`: the observations in one stride
    /// window, or between two histogram rows.
    Heatmap,
}

/// How one selector of the query was sampled.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Cadence {
    /// The metric the selector reads.
    pub metric: String,
    /// The selector as the query writes it, or the metric name.
    pub selector: String,
    /// `counter`, `gauge`, `histogram`, `gauge_histogram`, `absent` for a
    /// name the source does not hold, or `pattern` for a regex on the name.
    pub kind: &'static str,
    /// Whether the instants could be read; false for a gauge histogram, an
    /// absent name, a pattern, and a read that failed.
    pub measured: bool,
    /// Distinct points of the read in the range: a gauge's samples; a
    /// counter's, less its first row; a histogram's rows, less its first
    /// two (see the module docs). So a counter with two rows in view counts
    /// one, and a histogram with two counts none.
    pub samples: usize,
    pub first: Option<f64>,
    pub last: Option<f64>,
    /// The median interval between consecutive samples, over the range and
    /// the margin read around it (at least two samples).
    pub median_interval: Option<f64>,
    /// The shortest and longest interval overlapping the range.
    pub min_interval: Option<f64>,
    pub max_interval: Option<f64>,
    /// The [`JITTER_QUANTILE`] (nearest rank) of `|interval - median|`, over
    /// the intervals overlapping the range that are not gaps (a gap is
    /// reported as one, not again as jitter).
    pub jitter: Option<f64>,
    /// Intervals overlapping the range longer than [`GAP_FACTOR`] times the
    /// median.
    pub gaps: Vec<Gap>,
    /// The stretch before the selector's first point, when the view starts
    /// before it, the recording has rows before it, and it is longer than a
    /// gap ([`GAP_FACTOR`] medians, plus the rows a counter's or histogram's
    /// read has no point for): the series starts late. `start` is the later
    /// of the view's and the recording's start, `end` the first point
    /// (clipped to the view), `interval` from the recording's start.
    pub missing_before: Option<Gap>,
    /// The stretch after the selector's last point, likewise, when the view
    /// and the recording go on past it: the series stops early. `interval`
    /// is to the recording's end.
    pub missing_after: Option<Gap>,
}

/// A run of missing samples: the interval from the sample before it to the
/// one after, clipped to the range.
#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
pub struct Gap {
    pub start: f64,
    pub end: f64,
    /// The length of the whole interval, before clipping.
    pub interval: f64,
}

/// One way a chart is degraded.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(tag = "reason", rename_all = "snake_case")]
pub enum Degraded {
    /// The coarsest selector's median interval is at least
    /// [`COARSE_FACTOR`] times the plotted step.
    Coarse {
        selector: String,
        median_interval: f64,
        plotted_step: f64,
    },
    /// A measured selector has fewer than two points in the range, and
    /// either an interval measured around it or one point in it. (No point
    /// and no interval is [`Fidelity::unknown`].) `samples` counts the
    /// read's points ([`Cadence::samples`]), so for a counter or a
    /// histogram it is not the number of rows; `kind` says which.
    FewSamples {
        selector: String,
        kind: &'static str,
        samples: usize,
    },
    /// A selector has `count` gaps in the range longer than [`GAP_FACTOR`]
    /// times the larger of its median interval and the plotted step: a hole
    /// the chart can show. Shorter gaps are only listed in
    /// [`Cadence::gaps`].
    Gaps { selector: String, count: usize },
    /// A selector has no point from the start of the view to `first`
    /// ([`Cadence::missing_before`]), longer than [`GAP_FACTOR`] times the
    /// larger of its median interval and the plotted step.
    MissingBefore { selector: String, first: f64 },
    /// A selector has no point from `last` to the end of the view
    /// ([`Cadence::missing_after`]), likewise.
    MissingAfter { selector: String, last: f64 },
    /// A selector's jitter exceeds [`JITTER_FRACTION`] of its median
    /// interval.
    Jitter {
        selector: String,
        jitter: f64,
        median_interval: f64,
    },
}

/// The [`Display`] of a request: `points` (the budget, `None` for a plain
/// range query) over `drawn_start`..`drawn_end`, each defaulting to the
/// view's own edge. The viewers' parameters, read the same by both.
pub fn display(
    points: Option<usize>,
    start: f64,
    end: f64,
    drawn_start: Option<f64>,
    drawn_end: Option<f64>,
) -> Option<Display> {
    points.filter(|p| *p > 0).map(|points| Display {
        points,
        start: drawn_start.unwrap_or(start),
        end: drawn_end.unwrap_or(end),
    })
}

/// The fidelity of `query` over `[start, end]` at `step` (seconds), as a
/// chart drawing it shows it: `display` is the display query's budget and
/// range (`None` for a plain range query). `opts` are the chart's query options;
/// their scope applies, and the instants are read in raw mode whatever
/// their rate mode.
///
/// A parse error of `query` is returned, and so is a step that is not a
/// positive finite number or a range that is not finite and ordered (each a
/// [`QueryError::ParseError`], which the viewers report as `bad_data`); a
/// selector whose instants cannot be read is listed with `measured: false`.
pub fn fidelity(
    source: &dyn MetricsSource,
    query: &str,
    start: f64,
    end: f64,
    step: f64,
    display: Option<Display>,
    opts: &QueryOptions,
) -> Result<Fidelity, QueryError> {
    if !(step.is_finite() && step > 0.0) {
        return Err(QueryError::ParseError(format!(
            "step must be a positive number of seconds, not {step}"
        )));
    }
    if !(start.is_finite() && end.is_finite() && start <= end) {
        return Err(QueryError::ParseError(format!(
            "the range must be finite with start <= end, not [{start}, {end}]"
        )));
    }
    let names = metriken_query::referenced_metrics(query)?;
    let kinds = Kinds::of(source);
    let mut raw = opts.clone();
    raw.rate_mode = RateMode::Raw;
    raw.eval_timestamps = None;
    let bounds = source.time_range();

    let mut read: Vec<(Cadence, Vec<f64>)> = selectors_of(query, &names)
        .into_iter()
        .map(|(selector, name)| {
            let kind = kinds.kind(&name);
            let read = read_around(source, kind, &selector, start, end, step, bounds, &raw);
            let instants = read.clone().unwrap_or_default();
            (
                cadence(name, selector, kind, read, start, end, bounds),
                instants,
            )
        })
        .collect();
    // Coarsest first; unmeasured last; ties keep `selectors_of`'s order.
    read.sort_by(|(a, _), (b, _)| {
        b.median_interval
            .unwrap_or(f64::NEG_INFINITY)
            .total_cmp(&a.median_interval.unwrap_or(f64::NEG_INFINITY))
    });

    // In raw mode the engine puts a point at every sample of every series
    // the query reads, whatever the step: the spacing is that of the union
    // of the selectors' instants (for one selector, its median interval).
    let (evaluated, spacing) = match opts.rate_mode {
        RateMode::Raw => (None, raw_spacing(&read).unwrap_or(step)),
        RateMode::Grid => {
            let evaluated = cross_cadence(source, query, start, end, step, opts, &read);
            let spacing = evaluated.as_ref().map_or(step, |(_, s)| *s);
            (evaluated, spacing)
        }
    };
    // Each selector's first and last instant read, unclipped: where a late
    // series starts and an early one stops, which may be outside the view.
    let edges: Vec<(Option<f64>, Option<f64>)> = read
        .iter()
        .map(|(_, t)| (t.first().copied(), t.last().copied()))
        .collect();
    let metrics: Vec<Cadence> = read.into_iter().map(|(c, _)| c).collect();
    let bucket = display.and_then(|d| metriken_query::bucket_width(d.start, d.end, step, d.points));
    let heatmap = query.trim_start().starts_with("histogram_heatmap");
    let (plotted_step, statistic) = match bucket {
        Some(width) if width > spacing => (
            width,
            if heatmap {
                Statistic::Heatmap
            } else {
                Statistic::Median
            },
        ),
        _ if heatmap => (spacing, Statistic::Heatmap),
        _ => (spacing, Statistic::Point),
    };

    let coarsest = metrics.iter().find(|m| m.median_interval.is_some());
    let samples_per_point = coarsest
        .and_then(|m| m.median_interval)
        .filter(|m| *m > 0.0)
        .map(|m| plotted_step / m);

    let mut degraded = Vec::new();
    if let Some(m) = coarsest {
        let median = m.median_interval.unwrap_or_default();
        if median >= COARSE_FACTOR * plotted_step {
            degraded.push(Degraded::Coarse {
                selector: m.selector.clone(),
                median_interval: median,
                plotted_step,
            });
        }
    }
    for m in &metrics {
        // One sample, or none where an interval says when they come: too
        // few to draw a line through. No sample and no interval is unknown.
        if m.measured && m.samples < 2 && (m.samples > 0 || m.median_interval.is_some()) {
            degraded.push(Degraded::FewSamples {
                selector: m.selector.clone(),
                kind: m.kind,
                samples: m.samples,
            });
        }
    }
    for (m, (first, last)) in metrics.iter().zip(&edges) {
        let Some(median) = m.median_interval else {
            continue;
        };
        let visible = GAP_FACTOR * median.max(plotted_step) + lead_rows(m.kind) * median;
        if let (Some(_), Some(first)) = (m.missing_before.filter(|g| g.interval > visible), first) {
            degraded.push(Degraded::MissingBefore {
                selector: m.selector.clone(),
                first: *first,
            });
        }
        let visible = GAP_FACTOR * median.max(plotted_step);
        if let (Some(_), Some(last)) = (m.missing_after.filter(|g| g.interval > visible), last) {
            degraded.push(Degraded::MissingAfter {
                selector: m.selector.clone(),
                last: *last,
            });
        }
    }
    for m in &metrics {
        let Some(median) = m.median_interval else {
            continue;
        };
        let visible = GAP_FACTOR * median.max(plotted_step);
        let count = m.gaps.iter().filter(|g| g.interval > visible).count();
        if count > 0 {
            degraded.push(Degraded::Gaps {
                selector: m.selector.clone(),
                count,
            });
        }
    }
    for m in &metrics {
        if let (Some(jitter), Some(median)) = (m.jitter, m.median_interval)
            && jitter > JITTER_FRACTION * median
        {
            degraded.push(Degraded::Jitter {
                selector: m.selector.clone(),
                jitter,
                median_interval: median,
            });
        }
    }
    // An absent name draws nothing: when another selector was measured,
    // that one decides.
    let any_measured = metrics.iter().any(|m| m.measured);
    let is_absent = |m: &&Cadence| any_measured && m.kind == "absent";
    let absent: Vec<String> = metrics
        .iter()
        .filter(is_absent)
        .map(|m| m.selector.clone())
        .collect();
    let unknown: Vec<String> = metrics
        .iter()
        .filter(|m| !is_absent(m))
        .filter(|m| !m.measured || (m.samples == 0 && m.median_interval.is_none()))
        .map(|m| m.selector.clone())
        .collect();
    let verdict = if !degraded.is_empty() {
        Verdict::Degraded
    } else if !unknown.is_empty() || metrics.is_empty() {
        Verdict::Unknown
    } else {
        Verdict::Faithful
    };

    Ok(Fidelity {
        step,
        plotted_step,
        statistic,
        evaluations_per_point: if spacing > 0.0 {
            plotted_step / spacing
        } else {
            1.0
        },
        evaluated_at: evaluated.map(|(s, _)| s),
        coarsest: coarsest.map(|m| m.selector.clone()),
        samples_per_point,
        metrics,
        verdict,
        degraded,
        unknown,
        absent,
    })
}

/// The median spacing of the union of the measured selectors' instants:
/// where a raw query's points are.
fn raw_spacing(read: &[(Cadence, Vec<f64>)]) -> Option<f64> {
    let mut all: Vec<f64> = read
        .iter()
        .filter(|(m, _)| m.measured)
        .flat_map(|(_, t)| t.iter().copied())
        .collect();
    all.sort_by(f64::total_cmp);
    all.dedup();
    let spacing: Vec<f64> = all.windows(2).map(|w| w[1] - w[0]).collect();
    median(&spacing).filter(|s| *s > 0.0)
}

/// The rows at the start of a recording a read of `kind` has no point for
/// (see the module docs).
fn lead_rows(kind: &str) -> f64 {
    match kind {
        "counter" => 1.0,
        "histogram" => 2.0,
        _ => 0.0,
    }
}

/// The error type the viewers' API reports for a query error, as
/// Prometheus names them.
pub fn error_type(e: &QueryError) -> &'static str {
    match e {
        QueryError::ParseError(_) => "bad_data",
        QueryError::EvaluationError(_) => "execution",
        QueryError::Unsupported(_) => "unsupported",
        QueryError::MetricNotFound(_) => "not_found",
    }
}

/// The kind a source holds each name as, from its name listings.
struct Kinds {
    counters: Vec<String>,
    gauges: Vec<String>,
    histograms: Vec<String>,
    gauge_histograms: Vec<String>,
}

impl Kinds {
    fn of(source: &dyn MetricsSource) -> Self {
        Self {
            counters: source.counter_names(),
            gauges: source.gauge_names(),
            histograms: source.histogram_names(),
            gauge_histograms: source.gauge_histogram_names(),
        }
    }

    fn kind(&self, name: &str) -> &'static str {
        let has = |names: &[String]| names.iter().any(|n| n == name);
        let identifier = name.chars().enumerate().all(|(i, c)| {
            c == '_' || c == ':' || c.is_ascii_alphabetic() || (i > 0 && c.is_ascii_digit())
        });
        if has(&self.counters) {
            "counter"
        } else if has(&self.gauges) {
            "gauge"
        } else if has(&self.histograms) {
            "histogram"
        } else if has(&self.gauge_histograms) {
            "gauge_histogram"
        } else if identifier && !name.is_empty() {
            "absent"
        } else {
            "pattern"
        }
    }
}

/// The instants of `selector` read around `[start, end]`: with [`OUTSIDE`]
/// on each side, then with [`MAX_OUTSIDE`] when that leaves no sample at or
/// before `start` (or at or after `end`) and the recording goes on past the
/// margin, or fewer than three samples. `None` when they cannot be read.
#[allow(clippy::too_many_arguments)]
fn read_around(
    source: &dyn MetricsSource,
    kind: &str,
    selector: &str,
    start: f64,
    end: f64,
    step: f64,
    bounds: Option<(f64, f64)>,
    raw: &QueryOptions,
) -> Option<Vec<f64>> {
    let span = |margin: f64| match bounds {
        Some((first, last)) => ((start - margin).max(first), (end + margin).min(last)),
        None => (start - margin, end + margin),
    };
    let (from, to) = span(OUTSIDE);
    let near = instants(source, kind, selector, from, to, step, raw)?;
    let short_before =
        !near.first().is_some_and(|t| *t <= start) && bounds.is_none_or(|(first, _)| from > first);
    let short_after =
        !near.last().is_some_and(|t| *t >= end) && bounds.is_none_or(|(_, last)| to < last);
    if !(short_before || short_after || near.len() < 3) {
        return Some(near);
    }
    let (wide_from, wide_to) = span(MAX_OUTSIDE);
    if wide_from >= from && wide_to <= to {
        return Some(near);
    }
    instants(source, kind, selector, wide_from, wide_to, step, raw).or(Some(near))
}

/// The distinct sample instants (seconds, ascending) of `selector`, of kind
/// `kind`, in `[from, to]`; `None` when they cannot be read.
///
/// A counter is read with a raw `irate`, which has a point at each sample
/// but the first after a hole longer than four of the counter's intervals.
/// Each interval of that read longer than [`HOLE_FACTOR`] times its median
/// is read again, alone, with a raw `rate` whose window spans it, which
/// has that sample: so a counter's gap ends where its samples resume. Past
/// [`MAX_HOLE_READS`] such intervals, the whole read is made once with a
/// `rate` over [`OUTSIDE`] instead. (A `rate` over the whole read costs
/// in proportion to its window: with 100 series read every 100 ms for an
/// hour, 1.6 s at 120 s against 0.2 s for the `irate`.)
fn instants(
    source: &dyn MetricsSource,
    kind: &str,
    selector: &str,
    from: f64,
    to: f64,
    step: f64,
    raw: &QueryOptions,
) -> Option<Vec<f64>> {
    let read = |expr: &str, from: f64, to: f64| -> Option<Vec<f64>> {
        let QueryResult::Matrix { result, .. } = source
            .query_range_opts(expr, from, to, step.max(1e-3), raw)
            .ok()?
        else {
            return None;
        };
        let mut out: Vec<f64> = result
            .iter()
            .flat_map(|s| s.values.iter().map(|(t, _)| *t))
            .filter(|t| *t >= from && *t <= to)
            .collect();
        out.sort_by(f64::total_cmp);
        out.dedup();
        Some(out)
    };
    let rate = |window_ms: f64| format!("count(rate({selector}[{}ms]))", window_ms.ceil() as u64);
    match kind {
        "gauge" => read(&format!("count({selector})"), from, to),
        "histogram" => read(&format!("histogram_irate({selector})"), from, to),
        "counter" => {
            let mut out = read(
                &format!("count(irate({selector}[{}s]))", OUTSIDE as u64),
                from,
                to,
            )?;
            let intervals: Vec<f64> = out.windows(2).map(|w| w[1] - w[0]).collect();
            let Some(m) = median(&intervals) else {
                return read(&rate(OUTSIDE * 1e3), from, to);
            };
            let holes: Vec<(f64, f64)> = out
                .windows(2)
                .filter(|w| w[1] - w[0] > HOLE_FACTOR * m)
                .map(|w| (w[0], w[1]))
                .collect();
            if holes.len() > MAX_HOLE_READS {
                return read(&rate(OUTSIDE * 1e3), from, to);
            }
            for (a, b) in holes {
                // The window reaches from `b` back past `a`, so the first
                // sample after the hole pairs with `a`.
                out.extend(read(&rate((b - a) * 1e3 + 1.0), a, b)?);
            }
            out.sort_by(f64::total_cmp);
            out.dedup();
            Some(out)
        }
        _ => None,
    }
}

/// The figures of one selector from its instants read around
/// `[start, end]`; `bounds` is the recording's time range.
fn cadence(
    metric: String,
    selector: String,
    kind: &'static str,
    read: Option<Vec<f64>>,
    start: f64,
    end: f64,
    bounds: Option<(f64, f64)>,
) -> Cadence {
    let measured = read.is_some();
    let all = read.unwrap_or_default();
    let in_view: Vec<f64> = all
        .iter()
        .copied()
        .filter(|t| *t >= start && *t <= end)
        .collect();
    let intervals: Vec<f64> = all.windows(2).map(|w| w[1] - w[0]).collect();
    let median_interval = median(&intervals);
    // The intervals with a part inside the range.
    let overlapping: Vec<(f64, f64)> = all
        .windows(2)
        .filter(|w| w[1] > start && w[0] < end)
        .map(|w| (w[0], w[1]))
        .collect();
    let lengths: Vec<f64> = overlapping.iter().map(|(a, b)| b - a).collect();
    let (mut jitter, mut gaps) = (None, Vec::new());
    if let Some(m) = median_interval {
        let mut dev: Vec<f64> = lengths
            .iter()
            .filter(|d| **d <= GAP_FACTOR * m)
            .map(|d| (d - m).abs())
            .collect();
        dev.sort_by(f64::total_cmp);
        jitter = nearest_rank(&dev, JITTER_QUANTILE);
        gaps = overlapping
            .iter()
            .filter(|(a, b)| b - a > GAP_FACTOR * m)
            .map(|(a, b)| Gap {
                start: a.max(start),
                end: b.min(end),
                interval: b - a,
            })
            .collect();
    }
    // A late start or an early stop: no point between an edge of the view
    // and the series' first (last) one, where the recording has rows.
    let (mut missing_before, mut missing_after) = (None, None);
    if let (Some(m), Some(&first), Some(&last), Some((rec_first, rec_last))) =
        (median_interval, all.first(), all.last(), bounds)
    {
        let from = start.max(rec_first);
        if first > start && first - rec_first > GAP_FACTOR * m + lead_rows(kind) * m {
            missing_before = Some(Gap {
                start: from.min(end),
                end: first.min(end),
                interval: first - rec_first,
            });
        }
        let to = end.min(rec_last);
        if last < end && rec_last - last > GAP_FACTOR * m {
            missing_after = Some(Gap {
                start: last.max(start),
                end: to.max(start),
                interval: rec_last - last,
            });
        }
    }
    Cadence {
        metric,
        selector,
        kind,
        measured,
        samples: in_view.len(),
        first: in_view.first().copied(),
        last: in_view.last().copied(),
        median_interval,
        min_interval: lengths.iter().copied().reduce(f64::min),
        max_interval: lengths.iter().copied().reduce(f64::max),
        jitter,
        gaps,
        missing_before,
        missing_after,
    }
}

/// The median of `values` (the mean of the middle two for an even count).
fn median(values: &[f64]) -> Option<f64> {
    if values.is_empty() {
        return None;
    }
    let mut v = values.to_vec();
    v.sort_by(f64::total_cmp);
    let n = v.len();
    Some(if n % 2 == 1 {
        v[n / 2]
    } else {
        (v[n / 2 - 1] + v[n / 2]) / 2.0
    })
}

/// The `q` quantile of ascending `sorted` by nearest rank.
fn nearest_rank(sorted: &[f64], q: f64) -> Option<f64> {
    if sorted.is_empty() {
        return None;
    }
    let rank = (q * sorted.len() as f64).ceil() as usize;
    Some(sorted[rank.clamp(1, sorted.len()) - 1])
}

/// The slowest measured selector and its median interval, when the engine
/// evaluates the query at that selector's rows instead of on the step grid.
///
/// Whether it does is the engine's decision (metriken-query's
/// `cross_cadence`: per sampler, from each table's whole row spacing, for a
/// query over one recording), which is not visible through
/// `MetricsSource`. So when the measured selectors differ in cadence by
/// [`CROSS_CADENCE_CHECK`] or more and the slowest is coarser than the step,
/// the query is run and its points are looked at: it was moved when a point
/// is off the step grid, or when its points are spaced more than
/// [`CROSS_CADENCE_CHECK`] steps apart and every one is at a sample of the
/// slowest selector. (A filter thins the points, so their spacing is not
/// the evaluation spacing: the slowest selector's median is.)
///
/// With fewer than two points (a view between two slow samples, or a
/// filter that keeps nothing) the points tell nothing, and the engine's
/// rule is applied to the measured medians instead: moved when the slowest
/// is at least twice the fastest and coarser than the step.
fn cross_cadence(
    source: &dyn MetricsSource,
    query: &str,
    start: f64,
    end: f64,
    step: f64,
    opts: &QueryOptions,
    read: &[(Cadence, Vec<f64>)],
) -> Option<(String, f64)> {
    let measured: Vec<(&str, f64, &[f64])> = read
        .iter()
        .filter_map(|(m, t)| Some((m.selector.as_str(), m.median_interval?, t.as_slice())))
        .collect();
    let fastest = measured.iter().map(|(_, i, _)| *i).reduce(f64::min)?;
    let (slow, slowest, slow_instants) = *measured.first()?;
    if measured.len() < 2 || slowest < CROSS_CADENCE_CHECK * fastest || slowest <= step {
        return None;
    }
    let moved = (slow.to_string(), slowest);
    let QueryResult::Matrix { result, .. } = source
        .query_range_opts(query, start, end, step, opts)
        .ok()?
    else {
        return None;
    };
    let mut times: Vec<f64> = result
        .iter()
        .flat_map(|s| s.values.iter().map(|(t, _)| *t))
        .collect();
    times.sort_by(f64::total_cmp);
    times.dedup();
    if times.len() < 2 {
        return (slowest >= 2.0 * fastest).then_some(moved);
    }
    // A grid point is `start + k * step`, to within rounding.
    let tolerance = 1e-6 * step.max(1.0);
    let off_grid = times.iter().any(|t| {
        let k = ((t - start) / step).round();
        (t - (start + k * step)).abs() > tolerance
    });
    // Points on the slow sampler's rows may fall on the grid too, so then
    // the spacing and the rows tell, not the phase.
    let spacing: Vec<f64> = times.windows(2).map(|w| w[1] - w[0]).collect();
    let sparse = median(&spacing)? > CROSS_CADENCE_CHECK * step;
    let at_rows = times.iter().all(|t| {
        let i = slow_instants.partition_point(|s| *s < t - tolerance);
        slow_instants
            .get(i)
            .is_some_and(|s| (s - t).abs() <= tolerance)
    });
    (off_grid || (sparse && at_rows)).then_some(moved)
}

/// Each selector of `query` that reads one of `names`, as written, with
/// the metric it reads, in order of appearance and once each; then each of
/// `names` no selector names literally, bare, in name order.
fn selectors_of(query: &str, names: &std::collections::HashSet<String>) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = Vec::new();
    for span in selector_spans(query) {
        let Some(metric) = span.metric(query).filter(|m| names.contains(*m)) else {
            continue;
        };
        let selector = query[span.range()].to_string();
        if !out.iter().any(|(s, _)| *s == selector) {
            out.push((selector, metric.to_string()));
        }
    }
    let found: BTreeMap<&str, ()> = out.iter().map(|(_, m)| (m.as_str(), ())).collect();
    let mut rest: Vec<&String> = names
        .iter()
        .filter(|n| !found.contains_key(n.as_str()))
        .collect();
    rest.sort();
    let rest: Vec<(String, String)> = rest.into_iter().map(|n| (n.clone(), n.clone())).collect();
    out.extend(rest);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    fn names(n: &[&str]) -> HashSet<String> {
        n.iter().map(|s| s.to_string()).collect()
    }

    fn sels(q: &str, n: &[&str]) -> Vec<(String, String)> {
        selectors_of(q, &names(n))
    }

    fn pair(s: &str, m: &str) -> (String, String) {
        (s.to_string(), m.to_string())
    }

    #[test]
    fn selectors_keep_their_matchers() {
        let q = r#"sum by (id) (irate(cpu_usage{state="user", x="}"}[5m])) / cpu_cores"#;
        assert_eq!(
            sels(q, &["cpu_usage", "cpu_cores"]),
            vec![
                pair(r#"cpu_usage{state="user", x="}"}"#, "cpu_usage"),
                pair("cpu_cores", "cpu_cores"),
            ]
        );
    }

    #[test]
    fn a_name_in_a_string_or_duration_is_not_a_selector() {
        let q = r#"m{a="n"} + n_total offset 5m"#;
        assert_eq!(
            sels(q, &["m", "n_total"]),
            vec![pair(r#"m{a="n"}"#, "m"), pair("n_total", "n_total")]
        );
    }

    #[test]
    fn a_name_matcher_selects_its_metric_with_its_other_matchers() {
        // Through the names the parser reports, as `fidelity` calls it.
        let real = |q: &str| selectors_of(q, &metriken_query::referenced_metrics(q).unwrap());
        let q = r#"{__name__="disk", dev="b"}"#;
        assert_eq!(real(q), vec![pair(q, "disk")]);
        // A regex on the name is not resolved: the parser reports the
        // pattern as the name, which is then listed bare (and no source
        // holds it).
        assert_eq!(
            real(r#"{__name__=~"disk|net"}"#),
            vec![pair("disk|net", "disk|net")]
        );
    }

    #[test]
    fn a_label_list_is_not_a_selector() {
        // `disk` is a label name in `by (disk)` and `on (disk)`.
        let q = r#"sum by (disk) (disk{dev="b"}) / on (disk) disk{dev="a"}"#;
        assert_eq!(
            sels(q, &["disk"]),
            vec![
                pair(r#"disk{dev="b"}"#, "disk"),
                pair(r#"disk{dev="a"}"#, "disk"),
            ]
        );
    }

    #[test]
    fn one_selector_twice_is_measured_once() {
        assert_eq!(
            sels("rate(x[1m]) / irate(x[5m])", &["x"]),
            vec![pair("x", "x")]
        );
    }

    #[test]
    fn median_and_rank() {
        assert_eq!(median(&[3.0, 1.0, 2.0]), Some(2.0));
        assert_eq!(median(&[1.0, 2.0, 3.0, 4.0]), Some(2.5));
        assert_eq!(median(&[]), None);
        let v: Vec<f64> = (1..=20).map(f64::from).collect();
        assert_eq!(nearest_rank(&v, 0.95), Some(19.0));
    }
}
