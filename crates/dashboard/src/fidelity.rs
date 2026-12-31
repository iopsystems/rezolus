//! How faithful a chart is to the samples under it: for a query over a
//! range, each metric it reads, at what interval it was really sampled in
//! that range, where samples are missing, how regular the sampling was, and
//! how many samples stand behind each point the chart draws.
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
//! Intervals are measured from the samples' own timestamps, never from
//! `MetricsSource::interval()`, which is one nominal value for a whole
//! archive (a 60 s sampler and a 1 s one both answer 1 s). The timestamps
//! of a metric are read with a [`RateMode::Raw`] query, which places points
//! at the real sample times rather than on the step grid:
//!
//! - a gauge: `count(SEL)`;
//! - a counter: `count(irate(SEL[1h]))` (a counter is read only through a
//!   rate; `irate` gives a point at every sample whose predecessor is within
//!   the hour, so the sample after a hole longer than an hour is not
//!   counted, and the hole reads one interval longer);
//! - a histogram: `histogram_count(SEL)`, one series per histogram series,
//!   whose timestamps are joined.
//!
//! A gauge histogram has no raw form (its functions evaluate on the grid),
//! so it is listed with `measured: false` and no figures.
//!
//! `SEL` is the selector as the query writes it (`cpu_usage{state="user"}`),
//! so the timestamps are those of the series the chart reads. The series of
//! one metric are joined (`count`) into one set of instants: a metric is
//! read by one sampler, on one schedule, so its series share their rows. A
//! query over several recordings without a scope joins their instants too,
//! which reads as jitter; the viewers' per-recording plots carry a scope.
//!
//! Nothing here is the nominal interval a sampler was configured with: a
//! recording does not carry it per sampler (`sampling_interval_ms` is the
//! stream's interval, the fastest any sampler is read). Nor the width of
//! each sample's acquisition window: a query result carries the rate band
//! the windows produce, not the windows. Both would need the archive's
//! tables, which the viewers reach only through `MetricsSource`.

use std::collections::{BTreeMap, HashSet};

use metriken_query::{MetricsSource, QueryError, QueryOptions, QueryResult, RateMode};
use serde::Serialize;

/// An interval longer than this many times the metric's median interval is
/// a gap: at least one sample is missing there.
pub const GAP_FACTOR: f64 = 1.5;

/// A metric whose median interval is at least this many times the plotted
/// step is coarser than the chart looks: most points are between samples.
pub const COARSE_FACTOR: f64 = 2.0;

/// The quantile of the intervals' deviation from the median that the
/// jitter figure reports.
pub const JITTER_QUANTILE: f64 = 0.95;

/// Jitter is degraded when [`JITTER_QUANTILE`] of the deviation exceeds this
/// fraction of the median interval.
pub const JITTER_FRACTION: f64 = 0.5;

/// The `irate` range a counter's sample instants are read with.
const COUNTER_LOOKBACK: &str = "1h";

/// The fidelity of one query over one range, as [`fidelity`] gives it.
/// Times and intervals are in seconds.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Fidelity {
    /// The query's step.
    pub step: f64,
    /// The spacing of the points the chart draws: the display bucket width
    /// for a display query whose budget is coarser than the step, else the
    /// step.
    pub plotted_step: f64,
    /// What one drawn point is.
    pub statistic: Statistic,
    /// How many step-grid evaluations each drawn point summarizes
    /// (`plotted_step / step`).
    pub grid_points_per_point: f64,
    /// The metric whose own sample instants the query is evaluated at
    /// instead of the step grid, when it reads metrics of materially
    /// different cadence (the slow one coarser than the step, at least twice
    /// the fast one's interval: the query engine's cross-cadence rule).
    /// `None` on the grid.
    pub evaluated_at: Option<String>,
    /// The metric with the longest median interval, which bounds the
    /// chart's fidelity.
    pub coarsest: Option<String>,
    /// Samples of [`coarsest`](Self::coarsest) behind each drawn point, on
    /// average: `plotted_step / median_interval`. Below 1, most points
    /// stand between two samples.
    pub samples_per_point: Option<f64>,
    /// Each metric the query reads, coarsest first.
    pub metrics: Vec<Cadence>,
    /// What makes the chart less faithful than it looks; empty when nothing
    /// does. A dashboard chart shows its marker when this is not empty.
    pub degraded: Vec<Degraded>,
}

/// What one drawn point is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Statistic {
    /// The query's value at one step-grid instant.
    Point,
    /// The median of the step-grid values in one display bucket, drawn with
    /// the bucket's inner band and min/max envelope.
    Median,
}

/// How a metric of the query was sampled within the range.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Cadence {
    pub metric: String,
    /// `counter`, `gauge`, `histogram`, `gauge_histogram`, or `unknown` for
    /// a name the source does not hold.
    pub kind: &'static str,
    /// Whether the instants could be read; false for a gauge histogram and
    /// for a name the source does not hold.
    pub measured: bool,
    /// Distinct sample instants in the range.
    pub samples: usize,
    pub first: Option<f64>,
    pub last: Option<f64>,
    /// The median interval between consecutive samples (at least two
    /// samples).
    pub median_interval: Option<f64>,
    pub min_interval: Option<f64>,
    pub max_interval: Option<f64>,
    /// The [`JITTER_QUANTILE`] (nearest rank) of `|interval - median|`, over
    /// every interval, gaps included.
    pub jitter: Option<f64>,
    /// Intervals longer than [`GAP_FACTOR`] times the median: from the last
    /// sample before each to the first after.
    pub gaps: Vec<Gap>,
}

/// A run of missing samples: the sample before it and the one after.
#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
pub struct Gap {
    pub start: f64,
    pub end: f64,
}

/// One way a chart is less faithful than it looks.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(tag = "reason", rename_all = "snake_case")]
pub enum Degraded {
    /// `metric`'s median interval is at least [`COARSE_FACTOR`] times the
    /// plotted step.
    Coarse {
        metric: String,
        median_interval: f64,
        plotted_step: f64,
    },
    /// `metric` has `count` gaps in the range.
    Gaps { metric: String, count: usize },
    /// `metric`'s jitter exceeds [`JITTER_FRACTION`] of its median interval.
    Jitter {
        metric: String,
        jitter: f64,
        median_interval: f64,
    },
}

/// The fidelity of `query` over `[start, end]` at `step` (seconds), as a
/// chart drawing it shows it: `points` is the display query's budget
/// (`None` for a plain range query). `opts` are the chart's query options;
/// their scope applies, and the instants are read in raw mode whatever
/// their rate mode.
///
/// A parse error of `query` is returned; a metric whose instants cannot be
/// read is listed with `measured: false`.
pub fn fidelity(
    source: &dyn MetricsSource,
    query: &str,
    start: f64,
    end: f64,
    step: f64,
    points: Option<usize>,
    opts: &QueryOptions,
) -> Result<Fidelity, QueryError> {
    let names = metriken_query::referenced_metrics(query)?;
    let selectors = selectors_of(query, &names);
    let kinds = Kinds::of(source);
    let mut raw = opts.clone();
    raw.rate_mode = RateMode::Raw;
    raw.eval_timestamps = None;

    let mut metrics: Vec<Cadence> = selectors
        .iter()
        .map(|(name, sels)| {
            let kind = kinds.kind(name);
            let instants = instants(source, kind, sels, start, end, step, &raw);
            cadence(name, kind, instants)
        })
        .collect();
    // Coarsest first; unmeasured last; ties by name, as `selectors` sorted.
    metrics.sort_by(|a, b| {
        b.median_interval
            .unwrap_or(f64::NEG_INFINITY)
            .total_cmp(&a.median_interval.unwrap_or(f64::NEG_INFINITY))
    });

    let (plotted_step, statistic) =
        match points.and_then(|b| metriken_query::bucket_width(start, end, step, b)) {
            Some(width) if width > step => (width, Statistic::Median),
            _ => (step, Statistic::Point),
        };
    let coarsest = metrics.iter().find(|m| m.median_interval.is_some());
    let samples_per_point = coarsest
        .and_then(|m| m.median_interval)
        .filter(|m| *m > 0.0)
        .map(|m| plotted_step / m);
    let evaluated_at = match opts.rate_mode {
        RateMode::Raw => None,
        RateMode::Grid => cross_cadence(&metrics, step),
    };

    let mut degraded = Vec::new();
    if let Some(m) = coarsest {
        let median = m.median_interval.unwrap_or_default();
        if median >= COARSE_FACTOR * plotted_step {
            degraded.push(Degraded::Coarse {
                metric: m.metric.clone(),
                median_interval: median,
                plotted_step,
            });
        }
    }
    for m in &metrics {
        if !m.gaps.is_empty() {
            degraded.push(Degraded::Gaps {
                metric: m.metric.clone(),
                count: m.gaps.len(),
            });
        }
    }
    for m in &metrics {
        if let (Some(jitter), Some(median)) = (m.jitter, m.median_interval)
            && jitter > JITTER_FRACTION * median
        {
            degraded.push(Degraded::Jitter {
                metric: m.metric.clone(),
                jitter,
                median_interval: median,
            });
        }
    }

    Ok(Fidelity {
        step,
        plotted_step,
        statistic,
        grid_points_per_point: if step > 0.0 { plotted_step / step } else { 1.0 },
        evaluated_at,
        coarsest: coarsest.map(|m| m.metric.clone()),
        samples_per_point,
        metrics,
        degraded,
    })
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
        if has(&self.counters) {
            "counter"
        } else if has(&self.gauges) {
            "gauge"
        } else if has(&self.histograms) {
            "histogram"
        } else if has(&self.gauge_histograms) {
            "gauge_histogram"
        } else {
            "unknown"
        }
    }
}

/// The distinct sample instants (seconds, ascending) of `selectors`, one
/// metric of kind `kind`, in `[start, end]`; `None` when they cannot be
/// read.
fn instants(
    source: &dyn MetricsSource,
    kind: &str,
    selectors: &[String],
    start: f64,
    end: f64,
    step: f64,
    raw: &QueryOptions,
) -> Option<Vec<f64>> {
    let mut out = Vec::new();
    for sel in selectors {
        let expr = match kind {
            "gauge" => format!("count({sel})"),
            "counter" => format!("count(irate({sel}[{COUNTER_LOOKBACK}]))"),
            "histogram" => format!("histogram_count({sel})"),
            _ => return None,
        };
        match source.query_range_opts(&expr, start, end, step, raw).ok()? {
            QueryResult::Matrix { result, .. } => {
                for series in result {
                    out.extend(series.values.iter().map(|(t, _)| *t));
                }
            }
            _ => return None,
        }
    }
    out.retain(|t| *t >= start && *t <= end);
    out.sort_by(f64::total_cmp);
    out.dedup();
    Some(out)
}

/// The figures of one metric from its instants.
fn cadence(metric: &str, kind: &'static str, instants: Option<Vec<f64>>) -> Cadence {
    let measured = instants.is_some();
    let instants = instants.unwrap_or_default();
    let intervals: Vec<f64> = instants.windows(2).map(|w| w[1] - w[0]).collect();
    let median_interval = median(&intervals);
    let (mut jitter, mut gaps) = (None, Vec::new());
    if let Some(m) = median_interval {
        let mut dev: Vec<f64> = intervals.iter().map(|d| (d - m).abs()).collect();
        dev.sort_by(f64::total_cmp);
        jitter = nearest_rank(&dev, JITTER_QUANTILE);
        gaps = instants
            .windows(2)
            .filter(|w| w[1] - w[0] > GAP_FACTOR * m)
            .map(|w| Gap {
                start: w[0],
                end: w[1],
            })
            .collect();
    }
    Cadence {
        metric: metric.to_string(),
        kind,
        measured,
        samples: instants.len(),
        first: instants.first().copied(),
        last: instants.last().copied(),
        median_interval,
        min_interval: intervals.iter().copied().reduce(f64::min),
        max_interval: intervals.iter().copied().reduce(f64::max),
        jitter,
        gaps,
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

/// The metric the engine evaluates the query at, when its metrics are of
/// materially different cadence: the slowest, when its median interval is
/// at least twice the fastest's and longer than the step.
///
/// The engine (`metriken_query::eval_timestamps_for`) measures a cadence
/// per sampler, from the densest of the sampler's tables, with its own
/// robust typical gap; here it is per metric, by the median interval. The
/// two agree when a metric's rows are its sampler's.
fn cross_cadence(metrics: &[Cadence], step: f64) -> Option<String> {
    let measured: Vec<(&str, f64)> = metrics
        .iter()
        .filter_map(|m| Some((m.metric.as_str(), m.median_interval?)))
        .collect();
    if measured.len() < 2 {
        return None;
    }
    let fastest = measured.iter().map(|(_, i)| *i).reduce(f64::min)?;
    let (slow, slowest) = measured
        .iter()
        .copied()
        .reduce(|a, b| if b.1 > a.1 { b } else { a })?;
    (slowest >= 2.0 * fastest && slowest > step).then(|| slow.to_string())
}

/// Each metric `names` holds, with the selectors `query` writes it in
/// (`m{a="b"}`, or `m` bare), in name order. A name the scan does not find
/// as written (one selected by `{__name__="m"}`) is read bare.
fn selectors_of(query: &str, names: &HashSet<String>) -> BTreeMap<String, Vec<String>> {
    let mut out: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let b = query.as_bytes();
    let mut i = 0;
    while i < b.len() {
        let c = b[i];
        if c == b'"' || c == b'\'' || c == b'`' {
            i = skip_string(b, i);
        } else if c == b'#' {
            while i < b.len() && b[i] != b'\n' {
                i += 1;
            }
        } else if c.is_ascii_digit() {
            // A number or a duration (`5m`), never a name.
            while i < b.len() && (b[i].is_ascii_alphanumeric() || b[i] == b'.') {
                i += 1;
            }
        } else if c.is_ascii_alphabetic() || c == b'_' || c == b':' {
            let begin = i;
            while i < b.len() && (b[i].is_ascii_alphanumeric() || b[i] == b'_' || b[i] == b':') {
                i += 1;
            }
            let ident = &query[begin..i];
            if names.contains(ident) {
                let mut j = i;
                while j < b.len() && b[j].is_ascii_whitespace() {
                    j += 1;
                }
                let sel = if j < b.len() && b[j] == b'{' {
                    i = skip_braces(b, j);
                    format!("{ident}{}", &query[j..i])
                } else {
                    ident.to_string()
                };
                let sels = out.entry(ident.to_string()).or_default();
                if !sels.contains(&sel) {
                    sels.push(sel);
                }
            }
        } else {
            i += 1;
        }
    }
    for name in names {
        out.entry(name.clone())
            .or_insert_with(|| vec![name.clone()]);
    }
    out
}

/// The index after the string literal opening at `i`.
fn skip_string(b: &[u8], i: usize) -> usize {
    let quote = b[i];
    let mut j = i + 1;
    while j < b.len() {
        if b[j] == b'\\' && quote != b'`' {
            j += 2;
            continue;
        }
        if b[j] == quote {
            return j + 1;
        }
        j += 1;
    }
    b.len()
}

/// The index after the `}` closing the `{` at `i`.
fn skip_braces(b: &[u8], i: usize) -> usize {
    let mut j = i + 1;
    while j < b.len() {
        match b[j] {
            b'"' | b'\'' | b'`' => j = skip_string(b, j),
            b'}' => return j + 1,
            _ => j += 1,
        }
    }
    b.len()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(n: &[&str]) -> HashSet<String> {
        n.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn selectors_keep_their_matchers() {
        let q = r#"sum by (id) (irate(cpu_usage{state="user", x="}"}[5m])) / cpu_cores"#;
        let s = selectors_of(q, &names(&["cpu_usage", "cpu_cores"]));
        assert_eq!(s["cpu_usage"], vec![r#"cpu_usage{state="user", x="}"}"#]);
        assert_eq!(s["cpu_cores"], vec!["cpu_cores"]);
    }

    #[test]
    fn a_name_in_a_string_or_duration_is_not_a_selector() {
        let q = r#"m{a="n"} + n_total offset 5m"#;
        let s = selectors_of(q, &names(&["m", "n_total"]));
        assert_eq!(s["m"], vec![r#"m{a="n"}"#]);
        assert_eq!(s["n_total"], vec!["n_total"]);
    }

    #[test]
    fn a_name_selected_by_name_matcher_is_read_bare() {
        let s = selectors_of(r#"{__name__="m"}"#, &names(&["m"]));
        assert_eq!(s["m"], vec!["m"]);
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
