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
//! # Where the points are
//!
//! The chart's points are on the step grid, except:
//!
//! - a histogram function outside a subquery places them itself, in either
//!   rate mode (metriken-query's crate docs): an unstrided one
//!   (`histogram_quantile(0.5, h)`, `histogram_heatmap(h)`, the grouped
//!   `histogram_mean by (x) (h)`, also under scalar arithmetic or a
//!   function of one value) one per row of the
//!   histogram, a strided one (`histogram_heatmap(h, 4)`) one per stride
//!   window. This is read from the query's structure
//!   ([`Fidelity::per_row`], [`Fidelity::stride`]); inside a subquery the
//!   points are on its grid.
//! - in raw mode the engine puts a point at every sample of every series
//!   the query reads, so the points are as close as the fastest selector's
//!   samples (its median interval: not the spacing of the union, which two
//!   samplers stamped apart would make tiny); a subquery is evaluated on
//!   the step grid, so a query holding one has a point at every step too,
//!   and the points are as close as the step or the fastest selector
//!   outside its subqueries, whichever is closer;
//! - a query over two cadences may be evaluated at the slower sampler's
//!   rows ([`Fidelity::evaluated_at`]).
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
    /// spacing, else the evaluation spacing. That is the median interval of
    /// the histogram's rows when [`per_row`](Self::per_row) is set (at most:
    /// a row without observations draws no point), the stride when
    /// [`stride`](Self::stride) is, in raw mode the shortest median
    /// interval of the selectors (with a subquery, of those outside it,
    /// and at most the step), the median spacing of the engine's points
    /// when [`evaluated_at`](Self::evaluated_at) is set, and the step
    /// otherwise.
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
    /// The histogram selector at whose rows the chart's points are, when the
    /// query applies an unstrided histogram function to it outside a
    /// subquery (`histogram_quantile(0.5, h)`, `histogram_heatmap(h)`, and
    /// those under scalar arithmetic or a function of one value): the engine
    /// gives one point per row that holds observations, whatever the step.
    pub per_row: Option<String>,
    /// The stride of a strided histogram function outside a subquery
    /// (`histogram_heatmap(h, 4)`): one point per stride window, whatever
    /// the step.
    pub stride: Option<f64>,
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
    /// The stretch before the selector's first sample, when the view starts
    /// before it, the recording has rows before it, and it is longer than a
    /// gap ([`GAP_FACTOR`] medians): the series starts late. The first
    /// sample of a counter or a histogram, whose read has no point at its
    /// first one or two rows, is estimated: its first point less that many
    /// median intervals. `start` is the later of the view's and the
    /// recording's start, `end` the first sample (clipped to the view),
    /// `interval` from the recording's start, or, when the read stopped
    /// [`MAX_OUTSIDE`] before the view short of the recording's start, from
    /// there (`cut`): the series may have samples before it.
    pub missing_before: Option<Gap>,
    /// The stretch after the selector's last point (its last sample, for
    /// every kind), likewise, when the view and the recording go on past
    /// it: the series stops early. `interval` is to the recording's end, or
    /// to where the read stopped (`cut`).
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
    /// For a late start or an early stop: the read stopped [`MAX_OUTSIDE`]
    /// from the view, short of the recording's edge, so `interval` is a
    /// lower bound and the series may have samples beyond it. Always false
    /// for a gap.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub cut: bool,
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
    /// A selector has no sample from the start of the view to `first`
    /// ([`Cadence::missing_before`]), longer than [`GAP_FACTOR`] times the
    /// larger of its median interval and the plotted step. For a counter or
    /// a histogram (`kind`) `first` is estimated, about one median interval
    /// out per row its read has no point for. `from` is set (to the view's
    /// start) when the read stopped short of the recording's start, so the
    /// series may have samples before the view: then the reason is only
    /// that none is between `from` and `first`.
    MissingBefore {
        selector: String,
        kind: &'static str,
        first: f64,
        #[serde(skip_serializing_if = "Option::is_none")]
        from: Option<f64>,
    },
    /// A selector has no sample from `last` to the end of the view
    /// ([`Cadence::missing_after`]), likewise; `to` (the view's end) when
    /// the read stopped short of the recording's end.
    MissingAfter {
        selector: String,
        kind: &'static str,
        last: f64,
        #[serde(skip_serializing_if = "Option::is_none")]
        to: Option<f64>,
    },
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
            let instants = read
                .as_ref()
                .map(|r| r.instants.clone())
                .unwrap_or_default();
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

    // A histogram function places its points itself, in either rate mode:
    // one per row, or one per stride window (see `histogram_calls`).
    let calls = histogram_calls(query);
    let placed = histogram_placement(&calls, &read);
    let (per_row, stride) = match &placed {
        Some(Placed::Rows(selector, _)) => (Some(selector.clone()), None),
        Some(Placed::Stride(s)) => (None, Some(*s)),
        None => (None, None),
    };
    let (evaluated, spacing) = match (&placed, opts.rate_mode) {
        (Some(Placed::Rows(_, s) | Placed::Stride(s)), _) => (None, *s),
        // In raw mode the engine puts a point at every sample of every
        // series the query reads, whatever the step: the points are at
        // least as close as the fastest selector's samples. (Not the
        // spacing of the union: two 1 s samplers stamped 10 ms apart would
        // read as drawn every 10 ms.) A subquery is evaluated on the step
        // grid, so a query holding one has a point at every step too, and
        // at every sample of the selectors outside its subqueries.
        (None, RateMode::Raw) => match outside_subqueries(query) {
            None => (
                None,
                raw_spacing(read.iter().map(|(m, _)| m)).unwrap_or(step),
            ),
            Some(outside) => {
                let plain = read
                    .iter()
                    .map(|(m, _)| m)
                    .filter(|m| outside.contains(&m.selector));
                (None, raw_spacing(plain).map_or(step, |s| s.min(step)))
            }
        },
        (None, RateMode::Grid) => {
            let evaluated = cross_cadence(source, query, start, end, step, opts, &read);
            let spacing = evaluated.as_ref().map_or(step, |(_, s)| *s);
            (evaluated, spacing)
        }
    };
    // Each selector's first and last sample, unclipped: where a late series
    // starts and an early one stops, which may be outside the view.
    let edges: Vec<(Option<f64>, Option<f64>)> = read
        .iter()
        .map(|(m, t)| {
            (
                first_sample(m.kind, t, m.median_interval),
                t.last().copied(),
            )
        })
        .collect();
    let metrics: Vec<Cadence> = read.into_iter().map(|(c, _)| c).collect();
    let bucket = display.and_then(|d| metriken_query::bucket_width(d.start, d.end, step, d.points));
    let heatmap = calls.iter().any(|c| c.function == "histogram_heatmap");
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
        let visible = GAP_FACTOR * median.max(plotted_step);
        if let Some(g) = m.missing_before.filter(|g| g.interval > visible) {
            degraded.push(Degraded::MissingBefore {
                selector: m.selector.clone(),
                kind: m.kind,
                // Unclipped: a view that ends before the series starts
                // names the series' own first sample.
                first: first.unwrap_or(g.end),
                from: g.cut.then_some(g.start),
            });
        }
        if let Some(g) = m.missing_after.filter(|g| g.interval > visible) {
            degraded.push(Degraded::MissingAfter {
                selector: m.selector.clone(),
                kind: m.kind,
                last: last.unwrap_or(g.start),
                to: g.cut.then_some(g.end),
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
        per_row,
        stride,
        coarsest: coarsest.map(|m| m.selector.clone()),
        samples_per_point,
        metrics,
        verdict,
        degraded,
        unknown,
        absent,
    })
}

/// The shortest median interval of the measured selectors `metrics`: the
/// spacing of a raw query's points, which are at every sample of every
/// series it reads (outside a subquery).
fn raw_spacing<'a>(metrics: impl Iterator<Item = &'a Cadence>) -> Option<f64> {
    metrics
        .filter_map(|m| m.median_interval)
        .filter(|s| *s > 0.0)
        .reduce(f64::min)
}

/// The selectors of `query` with an occurrence outside every subquery
/// (`x[5m:]`, `(expr)[5m:10s]`), by their text; `None` when the query
/// holds no subquery.
fn outside_subqueries(query: &str) -> Option<std::collections::HashSet<String>> {
    let targets = subquery_targets(query);
    if targets.is_empty() {
        return None;
    }
    Some(
        selector_spans(query)
            .iter()
            .map(|s| s.range())
            .filter(|r| !targets.iter().any(|t| r.start >= t.start && r.end <= t.end))
            .map(|r| query[r].to_string())
            .collect(),
    )
}

/// The byte ranges of the expressions `query`'s subqueries apply to: for
/// each bracket holding `:`, the parenthesized group or the selector just
/// before it.
fn subquery_targets(query: &str) -> Vec<std::ops::Range<usize>> {
    use crate::combined::{skip_comment, skip_string, skip_until};
    let bytes = query.as_bytes();
    let mut open: Vec<usize> = Vec::new();
    let mut pairs: BTreeMap<usize, usize> = BTreeMap::new();
    let mut brackets: Vec<usize> = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'"' | b'\'' | b'`' => i = skip_string(bytes, i),
            b'#' => i = skip_comment(bytes, i),
            b'{' => i = skip_until(bytes, i + 1, b'}'),
            b'[' => {
                let end = skip_until(bytes, i + 1, b']');
                if query[i..end].contains(':') {
                    brackets.push(i);
                }
                i = end;
            }
            b'(' => {
                open.push(i);
                i += 1;
            }
            b')' => {
                if let Some(o) = open.pop() {
                    pairs.insert(o, i);
                }
                i += 1;
            }
            _ => i += 1,
        }
    }
    let spans = selector_spans(query);
    brackets
        .into_iter()
        .filter_map(|b| {
            let before = query[..b].trim_end().len();
            let last = before.checked_sub(1)?;
            if bytes[last] == b')' {
                pairs
                    .iter()
                    .find(|(_, c)| **c == last)
                    .map(|(o, c)| *o..*c + 1)
            } else {
                // An `offset`, an `@` or a comment may stand between a
                // selector and its bracket.
                spans
                    .iter()
                    .map(|s| s.range())
                    .rfind(|r| r.end <= before)
                    .filter(|r| {
                        let between = query[r.end..b].trim_start().to_ascii_lowercase();
                        between.is_empty()
                            || between.starts_with(['#', '@'])
                            || between.starts_with("offset")
                    })
            }
        })
        .collect()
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

/// The first sample of a series of `kind` whose read gave `instants`: the
/// first instant, less a median interval per row the read has no point for
/// (see [`lead_rows`]), an estimate for a counter or a histogram.
fn first_sample(kind: &str, instants: &[f64], median: Option<f64>) -> Option<f64> {
    let first = *instants.first()?;
    Some(first - lead_rows(kind) * median.unwrap_or(0.0))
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

/// The instants of a selector, and the span they were read over.
#[derive(Clone, Debug)]
struct Read {
    instants: Vec<f64>,
    from: f64,
    to: f64,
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
) -> Option<Read> {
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
    let near = Read {
        instants: near,
        from,
        to,
    };
    if !(short_before || short_after || near.instants.len() < 3) {
        return Some(near);
    }
    let (wide_from, wide_to) = span(MAX_OUTSIDE);
    if wide_from >= from && wide_to <= to {
        return Some(near);
    }
    match instants(source, kind, selector, wide_from, wide_to, step, raw) {
        Some(instants) => Some(Read {
            instants,
            from: wide_from,
            to: wide_to,
        }),
        None => Some(near),
    }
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
    read: Option<Read>,
    start: f64,
    end: f64,
    bounds: Option<(f64, f64)>,
) -> Cadence {
    let measured = read.is_some();
    // Where the read stopped short of the recording's edges, when it did.
    let (cut_from, cut_to) = match (&read, bounds) {
        (Some(r), Some((rec_first, rec_last))) => (
            (r.from > rec_first).then_some(r.from),
            (r.to < rec_last).then_some(r.to),
        ),
        _ => (None, None),
    };
    let all = read.map(|r| r.instants).unwrap_or_default();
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
                cut: false,
            })
            .collect();
    }
    // A late start or an early stop: no sample between an edge of the view
    // and the series' first (last) one, where the recording has rows. When
    // the read stopped short of the recording's edge, the stretch is
    // measured from where it stopped, and may be longer.
    let (mut missing_before, mut missing_after) = (None, None);
    if let (Some(m), Some(first), Some(&last), Some((rec_first, rec_last))) = (
        median_interval,
        first_sample(kind, &all, median_interval),
        all.last(),
        bounds,
    ) {
        let from = start.max(rec_first);
        let since = cut_from.unwrap_or(rec_first);
        if first > start && first - since > GAP_FACTOR * m {
            missing_before = Some(Gap {
                start: from.min(end),
                end: first.min(end),
                interval: first - since,
                cut: cut_from.is_some(),
            });
        }
        let to = end.min(rec_last);
        let until = cut_to.unwrap_or(rec_last);
        if last < end && until - last > GAP_FACTOR * m {
            missing_after = Some(Gap {
                start: last.max(start),
                end: to.max(start),
                interval: until - last,
                cut: cut_to.is_some(),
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

/// The histogram functions the engine evaluates per row (unstrided) or per
/// stride window (strided, with the stride as the argument after the
/// histogram), with the index of their histogram argument.
const HISTOGRAM_FUNCTIONS: &[(&str, usize)] = &[
    ("histogram_quantile", 1),
    ("histogram_quantiles", 1),
    ("histogram_percentiles", 1),
    ("histogram_count", 0),
    ("histogram_sum", 0),
    ("histogram_mean", 0),
    ("histogram_heatmap", 0),
    ("histogram_irate", 0),
];

/// A histogram function call of a query, as [`histogram_calls`] finds it.
#[derive(Clone, Debug, PartialEq)]
struct HistogramCall {
    /// The function's name, lowercase.
    function: String,
    /// The selector of its histogram argument, as written.
    selector: Option<String>,
    /// Its stride, when it has one.
    stride: Option<f64>,
    /// Whether it is inside a subquery (`f(histogram_quantile(..)[5m:])`),
    /// whose points are on a grid.
    in_subquery: bool,
}

/// Every histogram function call of `query`, read by its tokens as
/// [`selector_spans`] reads them (strings, comments and braces skipped), so
/// the engine's own functions PromQL does not have
/// (`histogram_quantiles([0.5], h)`) are read too.
fn histogram_calls(query: &str) -> Vec<HistogramCall> {
    use crate::combined::{
        is_ident_start, skip_comment, skip_ident, skip_number, skip_string, skip_until, skip_ws,
    };
    let bytes = query.as_bytes();
    let mut open: Vec<usize> = Vec::new();
    // Each pair of parentheses, by the index of `(` and `)`.
    let mut pairs: BTreeMap<usize, usize> = BTreeMap::new();
    // The `[` of each subquery (a bracket holding `:`).
    let mut subqueries: Vec<usize> = Vec::new();
    // Each histogram function: its name and the index of its `(`.
    let mut calls: Vec<(String, usize)> = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'"' | b'\'' | b'`' => i = skip_string(bytes, i),
            b'#' => i = skip_comment(bytes, i),
            b'{' => i = skip_until(bytes, i + 1, b'}'),
            b'[' => {
                let end = skip_until(bytes, i + 1, b']');
                if query[i..end].contains(':') {
                    subqueries.push(i);
                }
                i = end;
            }
            b'(' => {
                open.push(i);
                i += 1;
            }
            b')' => {
                if let Some(o) = open.pop() {
                    pairs.insert(o, i);
                }
                i += 1;
            }
            b'0'..=b'9' => i = skip_number(bytes, i),
            b'.' if bytes.get(i + 1).is_some_and(u8::is_ascii_digit) => i = skip_number(bytes, i),
            c if is_ident_start(c) => {
                let end = skip_ident(bytes, i);
                let mut next = skip_ws(bytes, end);
                // The engine's grouped form, `histogram_mean by (x) (h)`:
                // the body's `(` follows the label list. The engine takes
                // the keywords in lower case only.
                let word = skip_ident(bytes, next);
                if matches!(&query[next..word], "by" | "without") {
                    let list = skip_ws(bytes, word);
                    if bytes.get(list) == Some(&b'(') {
                        next = skip_ws(bytes, skip_until(bytes, list + 1, b')'));
                    }
                }
                let name = query[i..end].to_ascii_lowercase();
                if bytes.get(next) == Some(&b'(')
                    && HISTOGRAM_FUNCTIONS.iter().any(|(f, _)| *f == name)
                {
                    calls.push((name, next));
                }
                i = end;
            }
            _ => i += 1,
        }
    }
    // The parenthesized expression each subquery applies to: the group
    // closing just before its `[`.
    let subqueried: Vec<(usize, usize)> = subqueries
        .iter()
        .filter_map(|&b| {
            let close = query[..b].trim_end().len().checked_sub(1)?;
            (bytes[close] == b')').then_some(())?;
            pairs
                .iter()
                .find(|(_, c)| **c == close)
                .map(|(o, c)| (*o, *c))
        })
        .collect();
    let spans = selector_spans(query);
    calls
        .into_iter()
        .map(|(function, paren)| {
            let close = pairs.get(&paren).copied().unwrap_or(bytes.len());
            let args = top_level_args(query, paren + 1, close);
            let index = HISTOGRAM_FUNCTIONS
                .iter()
                .find(|(f, _)| *f == function)
                .map_or(0, |(_, i)| *i);
            let selector = args.get(index).and_then(|arg| {
                spans
                    .iter()
                    .map(|s| s.range())
                    .find(|r| r.start >= arg.start && r.end <= arg.end)
                    .map(|r| query[r].to_string())
            });
            let stride = args
                .get(index + 1)
                .and_then(|arg| query[arg.clone()].trim().parse::<f64>().ok())
                .filter(|s| s.is_finite() && *s > 0.0);
            let in_subquery = subqueried.iter().any(|(o, c)| paren >= *o && close <= *c);
            HistogramCall {
                function,
                selector,
                stride,
                in_subquery,
            }
        })
        .collect()
}

/// The byte ranges of the comma-separated arguments in `query[from..to]`,
/// split at the commas outside any parentheses, brackets, braces or string.
fn top_level_args(query: &str, from: usize, to: usize) -> Vec<std::ops::Range<usize>> {
    use crate::combined::{skip_comment, skip_string, skip_until};
    let bytes = query.as_bytes();
    let to = to.min(bytes.len());
    let mut out = Vec::new();
    let (mut depth, mut at, mut i) = (0usize, from, from);
    while i < to {
        match bytes[i] {
            b'"' | b'\'' | b'`' => i = skip_string(bytes, i),
            b'#' => i = skip_comment(bytes, i),
            b'[' => i = skip_until(bytes, i + 1, b']'),
            b'{' => i = skip_until(bytes, i + 1, b'}'),
            b'(' => {
                depth += 1;
                i += 1;
            }
            b')' => {
                depth = depth.saturating_sub(1);
                i += 1;
            }
            b',' if depth == 0 => {
                out.push(at..i);
                at = i + 1;
                i += 1;
            }
            _ => i += 1,
        }
    }
    if at < to || !out.is_empty() {
        out.push(at..to);
    }
    out
}

/// How a histogram function of the query places the chart's points.
enum Placed {
    /// One point per row of this selector, its median interval apart.
    Rows(String, f64),
    /// One point per stride window.
    Stride(f64),
}

/// How the query's histogram functions outside a subquery place its
/// points, by the coarsest: a strided one at its stride, an unstrided one
/// at the rows of its histogram (a gauge histogram's are on the grid, and a
/// histogram with no measured interval says nothing). `None` when no such
/// function places them. Inside a subquery a histogram function is
/// evaluated on the subquery's grid.
fn histogram_placement(calls: &[HistogramCall], read: &[(Cadence, Vec<f64>)]) -> Option<Placed> {
    calls
        .iter()
        .filter(|c| !c.in_subquery)
        .filter_map(|c| match c.stride {
            Some(s) => Some(Placed::Stride(s)),
            None => {
                let selector = c.selector.as_deref()?;
                let (m, _) = read.iter().find(|(m, _)| m.selector == selector)?;
                (m.kind == "histogram")
                    .then_some(())
                    .and(m.median_interval)
                    .map(|i| Placed::Rows(m.selector.clone(), i))
            }
        })
        .max_by(|a, b| spacing_of(a).total_cmp(&spacing_of(b)))
}

fn spacing_of(p: &Placed) -> f64 {
    match p {
        Placed::Rows(_, s) | Placed::Stride(s) => *s,
    }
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

    fn call(q: &str) -> (String, Option<String>, Option<f64>, bool) {
        let calls = histogram_calls(q);
        assert_eq!(calls.len(), 1, "{q}: {calls:?}");
        let c = calls.into_iter().next().unwrap();
        (c.function, c.selector, c.stride, c.in_subquery)
    }

    #[test]
    fn histogram_calls_by_structure() {
        let s = |x: &str| Some(x.to_string());
        assert_eq!(
            call("histogram_quantile(0.5, lat)"),
            ("histogram_quantile".into(), s("lat"), None, false)
        );
        assert_eq!(
            call(r#"histogram_quantiles([0.5, 0.95], lat{a="b,c"}, 4)"#),
            (
                "histogram_quantiles".into(),
                s(r#"lat{a="b,c"}"#),
                Some(4.0),
                false
            )
        );
        assert_eq!(
            call("HISTOGRAM_HEATMAP( lat , 15 )"),
            ("histogram_heatmap".into(), s("lat"), Some(15.0), false)
        );
        // Under scalar arithmetic or a function of one value: still per row.
        assert_eq!(
            call("abs(histogram_quantile(0.5, lat) * 1000)"),
            ("histogram_quantile".into(), s("lat"), None, false)
        );
        // Inside a subquery, its own or an enclosing group's.
        assert!(call("max_over_time(histogram_quantile(0.5, lat)[2m:])").3);
        assert!(call("max_over_time((histogram_quantile(0.5, lat) * 2) [2m:10s])").3);
        // A range is not a subquery.
        assert!(!call("histogram_count(lat) * on() group_left rate(x[5m])").3);
        // A name in a string is not a call.
        assert!(histogram_calls(r#"x{a="histogram_count(lat)"}"#).is_empty());
        // The grouped form: the selector is the body's, not the label list.
        assert_eq!(
            call("histogram_mean by (x) (lat)"),
            ("histogram_mean".into(), s("lat"), None, false)
        );
        assert_eq!(
            call("histogram_count without (x, y)(lat, 30)"),
            ("histogram_count".into(), s("lat"), Some(30.0), false)
        );
    }

    #[test]
    fn selectors_outside_subqueries() {
        let set = |q: &str| {
            outside_subqueries(q).map(|s| {
                let mut v: Vec<String> = s.into_iter().collect();
                v.sort();
                v
            })
        };
        assert_eq!(set("rate(x[5m]) + y"), None);
        assert_eq!(set("max_over_time(x[5m:])"), Some(vec![]));
        assert_eq!(
            set("max_over_time(x{a=\"b\"} [5m:10s]) + y"),
            Some(vec!["y".into()])
        );
        assert_eq!(
            set("max_over_time((x + rate(z[1m]))[5m:]) / y + x"),
            Some(vec!["x".into(), "y".into()])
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
