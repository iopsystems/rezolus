use chrono::{DateTime, Utc};
use metriken_query::{MetricsSource, QueryResult};
use metriken_storage::{is_internal_label, is_storage_key};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};

mod cusum;
mod mad;
mod stability;

pub use cusum::CusumAnalysis;
pub use cusum::WindowChangePoint;
// Not yet consumed outside tests; kept for the analysis-extraction API surface.
#[allow(unused_imports)]
pub use cusum::{ChangeDirection, CliffPoint, SensitivityLevel};
pub use mad::MadAnalysis;
pub use stability::{AllanAnalysis, HadamardAnalysis, ModifiedAllanAnalysis, NoiseType};
// Not yet consumed outside tests; kept for the analysis-extraction API surface.
#[allow(unused_imports)]
pub use stability::{CycleMinima, NoiseTransition};

/// Result of anomaly detection analysis
#[derive(Debug, Serialize, Deserialize)]
pub struct AnomalyDetectionResult {
    pub query: String,
    /// Points analysed: the finite values of the result.
    pub total_points: usize,
    /// Points of the result left out because they are not finite: a
    /// `histogram_quantile` past a histogram's highest finite bucket is +Inf
    /// (metriken-query 0.47), and one such value would make every moving
    /// average and CUSUM sum over it infinite or NaN.
    #[serde(default)]
    pub non_finite_points: usize,
    /// How many of `non_finite_points` are +Inf.
    #[serde(default)]
    pub infinite_points: usize,
    pub timestamps: Vec<f64>,
    pub values: Vec<f64>,
    pub smoothed_values: Option<Vec<f64>>,
    pub smoothing_window: Option<f64>,
    pub mad_analysis: MadAnalysis,
    pub cusum_analysis: CusumAnalysis,
    pub allan_analysis: AllanAnalysis,
    pub hadamard_analysis: HadamardAnalysis,
    pub modified_allan_analysis: ModifiedAllanAnalysis,
    pub anomalies: Vec<Anomaly>,
    pub confidence_score: f64,
    /// On a quantile of a histogram scraped from Prometheus, judged in `le`
    /// bounds (`stands_out`): how many bounds the histogram's observations
    /// reached in the recording. `None` for any other series.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub le_bounds_reached: Option<usize>,
}

/// Individual anomaly detected
#[derive(Debug, Serialize, Deserialize)]
pub struct Anomaly {
    pub timestamp: f64,
    /// The series' value at `index` in the series detection ran on: the
    /// Allan-smoothed values when `smoothed_values` is set, else the raw
    /// ones, for every kind. Scores are measured on the raw values instead.
    pub value: f64,
    /// Position in the analysed series: the result's finite values, so it
    /// indexes `AnomalyDetectionResult::values` and `timestamps`, not the
    /// query result when that held non-finite points (`non_finite_points`).
    pub index: usize,
    pub anomaly_type: AnomalyType,
    pub severity: AnomalySeverity,
    /// The magnitude in units of the raw series' noise, finite and not capped;
    /// anomalies are sorted on it, highest first. `AnomalySeverity::from_score`
    /// says what each kind measures.
    #[serde(default)]
    pub severity_score: f64,
    pub confidence: f64,
}

#[derive(Debug, Serialize, Deserialize)]
pub enum AnomalyType {
    PointOutlier,
    LevelShift,
    TrendChange,
    Combined,
}

#[derive(Debug, Serialize, Deserialize)]
pub enum AnomalySeverity {
    Low,
    Medium,
    High,
    Critical,
}

impl AnomalySeverity {
    fn from_score(score: f64) -> Self {
        // Bins: <3 Low, 3..5 Medium, 5..10 High, >=10 Critical. Every kind's
        // score is a magnitude on the RAW samples over a noise scale estimated
        // from the raw series' first differences (`cusum::difference_noise`),
        // so the kinds rank against each other in one unit:
        // - TrendChange, LevelShift: `cusum::step_excess`, the step at the
        //   index that the slopes of the M-point segments either side of it
        //   do not explain, over the trend scale: 1.4826*MAD(diff)/sqrt(2),
        //   or RMS(diff)/sqrt(2) when that MAD is zero.
        // - PointOutlier: `cusum::local_deviation`, the sample's distance
        //   from the trimmed mean of its M neighbours either side, over the
        //   point scale: the same when the MAD is nonzero, else the lower
        //   quartile of |diff - median(diff)|/sqrt(2) over the differences
        //   that are more than rounding (see `cusum::difference_noise`).
        //   Within M of a TrendChange the neighbours come from the sample's
        //   own side of it only, so a plateau sample after a step is
        //   measured against the plateau and does not outrank the step.
        //   Detection still runs on the Allan-smoothed series and its MAD;
        //   only the score is on the raw samples. A MAD outlier is listed as
        //   a point only when that distance is more than rounding and, on a
        //   histogram quantile, at least QUANTIZATION_MIN_STEPS bucket widths,
        //   or on one of a histogram scraped from Prometheus LADDER_MIN_RUNGS
        //   `le` bounds or LADDER_SPIKE_FACTOR times its neighbourhood's
        //   floor and above the lower of the series' median and its
        //   stretch's between TrendChanges (`stands_out`), so no point
        //   scores 0. When its own raw sample does not stand out, the raw
        //   samples in its smoothing window that do are compared, and the
        //   one that deviates most is listed instead. It is listed once,
        //   however many smoothed outliers name it.
        // - Combined: max(point, shift), or the point score alone within M of
        //   a TrendChange, whose step the shift score would repeat.
        match score {
            s if s >= 10.0 => Self::Critical,
            s if s >= 5.0 => Self::High,
            s if s >= 3.0 => Self::Medium,
            _ => Self::Low,
        }
    }
}

/// Validate and fix common query issues
fn validate_and_fix_query(query: &str) -> Result<String, Box<dyn std::error::Error>> {
    let range_vector_functions = [
        "rate(",
        "irate(",
        "increase(",
        "delta(",
        "deriv(",
        "rate_over_time(",
        "avg_over_time(",
        "min_over_time(",
        "max_over_time(",
        "sum_over_time(",
        "count_over_time(",
        "stddev_over_time(",
        "stdvar_over_time(",
        "changes(",
        "resets(",
        "holt_winters(",
        "predict_linear(",
    ];

    for func in &range_vector_functions {
        if query.contains(func) {
            // Substring check, not a real parser: good enough for the common cases
            if let Some(start_pos) = query.find(func) {
                let after_func = &query[start_pos + func.len()..];
                let mut paren_depth = 1;
                let mut has_range_vector = false;
                let mut last_close_paren = 0;

                for (i, ch) in after_func.chars().enumerate() {
                    match ch {
                        '(' => paren_depth += 1,
                        ')' => {
                            paren_depth -= 1;
                            if paren_depth == 0 {
                                last_close_paren = i;
                                break;
                            }
                        }
                        '[' if paren_depth > 0 => {
                            has_range_vector = true;
                        }
                        _ => {}
                    }
                }

                if !has_range_vector && paren_depth == 0 {
                    let default_range = "[1m]";

                    let before_close = start_pos + func.len() + last_close_paren;
                    let mut fixed_query = String::new();
                    fixed_query.push_str(&query[..before_close]);
                    fixed_query.push_str(default_range);
                    fixed_query.push_str(&query[before_close..]);

                    return Ok(fixed_query);
                }
            }
        }
    }

    // A bare range vector (e.g. "metric[5m]" with no enclosing function) is invalid
    if query.contains('[') && query.contains(']') {
        let has_function = range_vector_functions.iter().any(|f| query.contains(f));
        if !has_function && !query.contains("(") {
            return Err(format!(
                "Query '{}' appears to be a bare range vector selector.\n\
                \n\
                Range vectors must be used with a function.\n\
                For counters, use: irate({})\n\
                For gauges, use: avg_over_time({})\n\
                \n\
                Range vectors alone cannot be graphed or analyzed.",
                query, query, query
            )
            .into());
        }
    }

    Ok(query.to_string())
}

/// Extract metric name from a query string
fn extract_metric_name(query: &str) -> Option<&str> {
    if let Some(start) = query.rfind("rate(") {
        let after_rate = &query[start + 5..];
        if let Some(end) = after_rate.find(['[', '{', ')']) {
            return Some(after_rate[..end].trim());
        }
    }

    for func in &["sum(", "avg(", "min(", "max(", "count("] {
        if let Some(start) = query.find(func) {
            let after_func = &query[start + func.len()..];
            if let Some(end) = after_func.find(['{', ')', '[']) {
                let metric = after_func[..end].trim();
                if !metric.is_empty() && !metric.contains('(') {
                    return Some(metric);
                }
            }
        }
    }

    if let Some(end) = query.find(['{', '[', '(', ' ']) {
        return Some(query[..end].trim());
    }

    Some(query.trim())
}

/// Show available labels for a metric
fn show_available_labels(
    output: &mut String,
    metric_name: &str,
    labels_list: &[BTreeMap<String, String>],
) {
    let mut label_values: HashMap<String, std::collections::HashSet<String>> = HashMap::new();

    for labels in labels_list {
        for (key, value) in labels.iter() {
            if !is_storage_key(key) && !is_internal_label(key) {
                label_values
                    .entry(key.clone())
                    .or_default()
                    .insert(value.clone());
            }
        }
    }

    if label_values.is_empty() {
        output.push_str(&format!(
            "  No labels available (use just '{}')\n",
            metric_name
        ));
        return;
    }

    output.push_str("\nAvailable labels and values:\n");
    let mut sorted_keys: Vec<_> = label_values.keys().collect();
    sorted_keys.sort();

    for key in sorted_keys {
        let values = &label_values[key];
        let mut sorted_values: Vec<_> = values.iter().collect();
        sorted_values.sort();

        output.push_str(&format!("  {}: ", key));

        if sorted_values.len() <= 10 {
            output.push_str(
                &sorted_values
                    .iter()
                    .map(|v| format!("\"{}\"", v))
                    .collect::<Vec<_>>()
                    .join(", "),
            );
        } else {
            output.push_str(
                &sorted_values
                    .iter()
                    .take(10)
                    .map(|v| format!("\"{}\"", v))
                    .collect::<Vec<_>>()
                    .join(", "),
            );
            output.push_str(&format!(" ... ({} more)", sorted_values.len() - 10));
        }
        output.push('\n');
    }

    output.push_str("\nExample queries:\n");
    output.push_str(&format!("  {}  (all series)\n", metric_name));

    if let Some((first_key, first_values)) = label_values.iter().next() {
        if let Some(first_value) = first_values.iter().next() {
            output.push_str(&format!(
                "  {}{{{}=\"{}\"}}  (filtered by label)\n",
                metric_name, first_key, first_value
            ));
        }
    }
}

/// Automatically construct appropriate query based on metric type
/// If query is just a metric name, construct the right query for its type
fn auto_construct_query(
    query: &str,
    data: &dyn MetricsSource,
) -> Result<String, Box<dyn std::error::Error>> {
    let query = query.trim();

    // A bare metric name has no functions, brackets, or operators
    let is_bare_metric = !query.contains('(')
        && !query.contains('[')
        && !query.contains('+')
        && !query.contains('-')
        && !query.contains('*')
        && !query.contains('/');

    if !is_bare_metric {
        return Ok(query.to_string());
    }

    // Strip any label selector to get the bare metric name
    let metric_name = if let Some(pos) = query.find('{') {
        &query[..pos]
    } else {
        query
    };

    let kind = kind_of(data, metric_name);
    match kind {
        Some(Kind::Counter) => Ok(format!("sum(irate({}[1m]))", query)),
        Some(Kind::Gauge) => Ok(format!("sum({})", query)),
        Some(Kind::Histogram) => Ok(format!("histogram_quantile(0.99, {})", query)),
        // Unknown metric: return as-is and let normal error handling report it
        None => Ok(query.to_string()),
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Kind {
    Counter,
    Gauge,
    Histogram,
}

/// The kind of metric `name` in `data`'s catalog.
fn kind_of(data: &dyn MetricsSource, name: &str) -> Option<Kind> {
    if data.has_counter(name) {
        Some(Kind::Counter)
    } else if data.has_gauge(name) {
        Some(Kind::Gauge)
    } else if data.has_histogram(name) {
        Some(Kind::Histogram)
    } else {
        None
    }
}

/// Perform anomaly detection on a time series
pub fn detect_anomalies(
    data: &dyn MetricsSource,
    query: &str,
) -> Result<AnomalyDetectionResult, Box<dyn std::error::Error>> {
    // Undo JSON escaping of quotes
    let query = query.replace("\\\"", "\"");

    let query = auto_construct_query(&query, data)?;

    let query = validate_and_fix_query(&query)?;

    let (start_time, end_time) = data.time_range().unwrap_or((0.0, 0.0));

    if start_time >= end_time {
        return Err(format!(
            "Invalid time range for anomaly detection: start ({}) >= end ({}). \
            The parquet file may not contain enough data.",
            start_time, end_time
        )
        .into());
    }

    // Use the recording's native cadence; a 1s default guards degenerate metadata.
    let interval = data.interval();
    let step = if interval.is_finite() && interval > 0.0 {
        interval
    } else {
        1.0
    };

    let duration = end_time - start_time;
    if duration < 10.0 {
        return Err(format!(
            "Time range too short for anomaly detection: {:.1} seconds. \
            Need at least 10 seconds of data for meaningful analysis.",
            duration
        )
        .into());
    }

    let query_result = match data.query_range(&query, start_time, end_time, step) {
        Ok(result) => result,
        Err(e) => {
            let error_msg = e.to_string();

            if error_msg.contains("Metric not found") || error_msg.contains("not found") {
                let metric_hint = extract_metric_name(&query);

                let all_metrics = data.all_names();

                let mut suggestions: Vec<&str> = Vec::new();
                if let Some(hint) = metric_hint {
                    let hint_normalized = hint.replace(['/', '-'], "_");

                    for metric in &all_metrics {
                        // Exact matches go to the front so they rank above partial matches
                        if metric.as_str() == hint || metric.as_str() == hint_normalized {
                            suggestions.insert(0, metric.as_str());
                        } else if metric.contains(&hint_normalized)
                            || metric.starts_with(&format!("{}_", hint_normalized))
                            || metric.ends_with(&format!("_{}", hint_normalized))
                        {
                            suggestions.push(metric.as_str());
                        }
                    }
                }

                let mut error_with_help = format!("Query failed: {}", error_msg);

                // A label selector on an existing metric likely filtered out all series
                if query.contains('{') {
                    if let Some(metric_name) = metric_hint {
                        // Exact match at front of suggestions means the metric exists
                        if !suggestions.is_empty() && suggestions[0] == metric_name {
                            error_with_help.push_str("\n\nThe metric exists but your label selector might be filtering out all series.");

                            let counter_labels = data.counter_labels(metric_name);
                            let gauge_labels = data.gauge_labels(metric_name);
                            let histogram_labels = data.histogram_labels(metric_name);
                            if !counter_labels.is_empty() {
                                error_with_help.push_str(&format!(
                                    "\n\nMetric '{}' (COUNTER) has {} series.",
                                    metric_name,
                                    counter_labels.len()
                                ));
                                show_available_labels(
                                    &mut error_with_help,
                                    metric_name,
                                    &counter_labels,
                                );
                            } else if !gauge_labels.is_empty() {
                                error_with_help.push_str(&format!(
                                    "\n\nMetric '{}' (GAUGE) has {} series.",
                                    metric_name,
                                    gauge_labels.len()
                                ));
                                show_available_labels(
                                    &mut error_with_help,
                                    metric_name,
                                    &gauge_labels,
                                );
                            } else if !histogram_labels.is_empty() {
                                error_with_help.push_str(&format!(
                                    "\n\nMetric '{}' (HISTOGRAM) has {} series.",
                                    metric_name,
                                    histogram_labels.len()
                                ));
                                show_available_labels(
                                    &mut error_with_help,
                                    metric_name,
                                    &histogram_labels,
                                );
                            }

                            return Err(error_with_help.into());
                        }
                    }
                }

                if !suggestions.is_empty() {
                    error_with_help.push_str("\n\nDid you mean one of these metrics?");
                    for suggestion in suggestions.iter().take(5) {
                        error_with_help.push_str(&format!("\n  - {}", suggestion));
                    }
                } else if !all_metrics.is_empty() {
                    error_with_help.push_str("\n\nAvailable metrics include:");
                    for metric in all_metrics.iter().take(10) {
                        error_with_help.push_str(&format!("\n  - {}", metric));
                    }
                    if all_metrics.len() > 10 {
                        error_with_help
                            .push_str(&format!("\n  ... and {} more", all_metrics.len() - 10));
                    }
                }

                return Err(error_with_help.into());
            }

            return Err(Box::new(e));
        }
    };

    let (timestamps, values, bands) = extract_time_series(&query_result, &query)?;
    let resolution = value_resolution(&query, &bands);
    // A result of several series is their sum (`extract_time_series`), which
    // no one histogram's ladder describes.
    let one_series =
        matches!(&query_result, QueryResult::Matrix { result, .. } if result.len() == 1);
    let (ladder, bounds_reached) = if one_series {
        exposition_ladder(data, &query, (start_time, end_time, step), &values)
    } else {
        (Vec::new(), 0)
    };

    if values.is_empty() {
        // No data: surface valid labels to help diagnose an over-restrictive selector
        let metric_hint = extract_metric_name(&query);

        if let Some(metric_name) = metric_hint {
            let mut error_msg = format!(
                "Query returned no data points: {}\n\nThis usually means:\n\
                1. The label selector filters out all series\n\
                2. The time range is too short for rate calculations\n",
                query
            );

            let counter_labels = data.counter_labels(metric_name);
            let gauge_labels = data.gauge_labels(metric_name);
            let histogram_labels = data.histogram_labels(metric_name);
            if !counter_labels.is_empty() {
                error_msg.push_str(&format!(
                    "\nMetric '{}' (COUNTER) exists with {} series.\n",
                    metric_name,
                    counter_labels.len()
                ));
                show_available_labels(&mut error_msg, metric_name, &counter_labels);
            } else if !gauge_labels.is_empty() {
                error_msg.push_str(&format!(
                    "\nMetric '{}' (GAUGE) exists with {} series.\n",
                    metric_name,
                    gauge_labels.len()
                ));
                show_available_labels(&mut error_msg, metric_name, &gauge_labels);
            } else if !histogram_labels.is_empty() {
                error_msg.push_str(&format!(
                    "\nMetric '{}' (HISTOGRAM) exists with {} series.\n",
                    metric_name,
                    histogram_labels.len()
                ));
                show_available_labels(&mut error_msg, metric_name, &histogram_labels);
            } else {
                error_msg.push_str(&format!(
                    "\nMetric '{}' not found in this recording.\n",
                    metric_name
                ));
            }

            return Err(error_msg.into());
        }

        return Err("Query returned no data points. The metric might not exist or label selectors filtered out all series.".into());
    }

    analyze(
        &query,
        timestamps,
        values,
        Quantization {
            resolution,
            ladder,
            bounds_reached,
        },
        step,
    )
}

/// Each value's resolution (`Samples::resolution`) from the bands of
/// `query`'s points: the band's width when the query is a histogram quantile
/// (`reports_quantile_buckets`), whose band is the bucket the quantile fell
/// in; none otherwise. Empty when the series has no bands, which includes a
/// query that returned several series (`extract_time_series` sums them).
fn value_resolution(query: &str, bands: &[Option<(f64, f64)>]) -> Vec<Option<f64>> {
    if !reports_quantile_buckets(query) {
        return Vec::new();
    }
    bands
        .iter()
        .map(|band| band.map(|(lo, hi)| hi - lo).filter(|w| w.is_finite()))
        .collect()
}

/// For a quantile of a histogram scraped from Prometheus
/// (`exposition_histogram`), each value's position on the ladder of buckets
/// the histogram holds observations in at any time in the recording: 0 for
/// the lowest, 1 for the next, and so on (`Quantization::ladder`), and how
/// many rungs the ladder has. Empty and 0 for any other query, and when the
/// histogram's buckets cannot be read.
///
/// The recorder counts each `le` bound's observations in the histogram
/// bucket holding that bound, a bucket about 1% wide, so the band a quantile
/// carries (`resolution`) is that bucket, not the gap between bounds the
/// quantile hops across. Only buckets holding a bound are ever occupied, so
/// the occupied buckets are the bounds the histogram's observations reached
/// in the recording, and a hop between two adjacent bounds is one rung. A
/// bound that no observation reached is no rung, so a jump counts only the
/// bounds it crosses that some observation reached. When the selector
/// matches several histograms, the ladder is the union of their occupied
/// buckets.
fn exposition_ladder(
    data: &dyn MetricsSource,
    query: &str,
    (start, end, step): (f64, f64, f64),
    values: &[f64],
) -> (Vec<f64>, usize) {
    let Some((metric, selector)) = quantile_histogram_selector(query) else {
        return (Vec::new(), 0);
    };
    if !exposition_histogram(data, metric) {
        return (Vec::new(), 0);
    }
    let Ok(QueryResult::HistogramHeatmap { result, .. }) =
        data.query_range(&format!("histogram_heatmap({selector})"), start, end, step)
    else {
        return (Vec::new(), 0);
    };
    let mut occupied: Vec<f64> = result
        .data
        .iter()
        .filter(|&&(_, _, count)| count > 0.0)
        .filter_map(|&(_, bucket, _)| result.bucket_bounds.get(bucket).copied())
        .collect();
    occupied.sort_by(f64::total_cmp);
    occupied.dedup();
    let ladder = values.iter().map(|&value| rung(&occupied, value)).collect();
    (ladder, occupied.len())
}

/// The position, among a histogram's `occupied` bucket upper edges in
/// ascending order, of the bucket a quantile `value` (the upper edge of the
/// bucket it fell in) fell in: how many occupied buckets end below it.
fn rung(occupied: &[f64], value: f64) -> f64 {
    occupied.partition_point(|&bound| bound < value) as f64
}

/// Whether histogram `metric` was scraped from Prometheus exposition: the
/// text format exposes a histogram with `<metric>_count` and `<metric>_sum`
/// samples beside its buckets, and the recorder keeps both as counters. No
/// Rezolus histogram has them. A streamed histogram `X` with counters named
/// `X_count` and `X_sum` is taken for a scraped one. A scraped histogram
/// recorded without both counters is not recognized, and its quantiles keep
/// the floor of QUANTIZATION_MIN_STEPS bucket widths.
fn exposition_histogram(data: &dyn MetricsSource, metric: &str) -> bool {
    data.has_histogram(metric)
        && data.has_counter(&format!("{metric}_count"))
        && data.has_counter(&format!("{metric}_sum"))
}

/// The histogram argument of the quantile function `query` calls, when it
/// is a plain selector (a metric name with an optional `{...}` matcher
/// list): the metric's name and the selector as written. `None` for any
/// other query, such as one that calls more than one function on the
/// histogram or nests the quantile in another expression.
fn quantile_histogram_selector(query: &str) -> Option<(&str, &str)> {
    let query = query.trim();
    let open = query.find('(')?;
    if !QUANTILE_FUNCTIONS.contains(&query[..open].trim_end()) || !query.ends_with(')') {
        return None;
    }
    let arguments = &query[open + 1..query.len() - 1];
    // The second top-level argument: the quantile (or a list of them) comes
    // first, and a stride may follow.
    let mut depth = 0i32;
    let mut starts = vec![0];
    let mut ends = Vec::new();
    let mut quoted = false;
    for (i, c) in arguments.char_indices() {
        match c {
            '"' => quoted = !quoted,
            _ if quoted => {}
            '(' | '[' | '{' => depth += 1,
            ')' | ']' | '}' => depth -= 1,
            ',' if depth == 0 => {
                ends.push(i);
                starts.push(i + 1);
            }
            _ => {}
        }
        if depth < 0 {
            return None;
        }
    }
    ends.push(arguments.len());
    let selector = arguments.get(*starts.get(1)?..*ends.get(1)?)?.trim();
    let name_end = selector
        .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == ':'))
        .unwrap_or(selector.len());
    let name = &selector[..name_end];
    let rest = selector[name_end..].trim_start();
    let valid_name = name
        .chars()
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == '_' || c == ':');
    let matchers = rest.is_empty() || (rest.starts_with('{') && rest.ends_with('}'));
    (valid_name && matchers).then_some((name, selector))
}

/// The histogram quantile functions, whose band is the bucket the quantile
/// fell in (`reports_quantile_buckets`).
const QUANTILE_FUNCTIONS: [&str; 3] = [
    "histogram_quantile",
    "histogram_quantiles",
    "histogram_percentiles",
];

/// Whether `query` calls a histogram quantile function: `histogram_quantile`,
/// `histogram_quantiles` or `histogram_percentiles`, by name followed by its
/// opening parenthesis (whitespace allowed between them), which a metric or
/// label name is never followed by. The band of such a point is the bucket
/// the quantile fell in, and the quantile is that bucket's upper edge. Other
/// bands (a rate's acquisition window) are not a value resolution.
///
/// The band is inclusive, `[start, end]`, so its width is one unit short of
/// the bucket's, and a bucket that holds one value has width 0 and sets no
/// floor beyond rounding. On a histogram scraped from Prometheus the band is
/// the recorder's bucket holding an `le` bound, not the gap between bounds,
/// and `exposition_ladder` is used instead.
fn reports_quantile_buckets(query: &str) -> bool {
    QUANTILE_FUNCTIONS.iter().any(|name| {
        query
            .match_indices(name)
            .any(|(at, _)| query[at + name.len()..].trim_start().starts_with('('))
    })
}

/// How finely each value of a series is known, parallel to its values; each
/// part is empty when the series has none.
#[derive(Debug, Default)]
struct Quantization {
    /// See `Samples::resolution`.
    resolution: Vec<Option<f64>>,
    /// See `Samples::ladder`.
    ladder: Vec<f64>,
    /// How many rungs the ladder has: the `le` bounds the histogram's
    /// observations reached in the recording.
    bounds_reached: usize,
}

/// The analyses of one extracted series, `values` at `timestamps`, sampled
/// every `step` seconds, with each value's `quantization`. Non-finite values
/// are left out and counted.
fn analyze(
    query: &str,
    timestamps: Vec<f64>,
    values: Vec<f64>,
    quantization: Quantization,
    step: f64,
) -> Result<AnomalyDetectionResult, Box<dyn std::error::Error>> {
    let received = values.len();
    let infinite_points = values.iter().filter(|v| **v == f64::INFINITY).count();
    let finite: Vec<bool> = values.iter().map(|v| v.is_finite()).collect();
    let keep = |i: &usize| finite[*i];
    let resolution: Vec<Option<f64>> = if quantization.resolution.len() == received {
        (0..received)
            .filter(keep)
            .map(|i| quantization.resolution[i])
            .collect()
    } else {
        Vec::new()
    };
    let ladder: Vec<f64> = if quantization.ladder.len() == received {
        (0..received)
            .filter(keep)
            .map(|i| quantization.ladder[i])
            .collect()
    } else {
        Vec::new()
    };
    let timestamps: Vec<f64> = (0..received).filter(keep).map(|i| timestamps[i]).collect();
    let values: Vec<f64> = (0..received).filter(keep).map(|i| values[i]).collect();
    let non_finite_points = received - values.len();
    if values.is_empty() {
        return Err(format!(
            "Query {query} has no finite value to analyse: {received} points, \
             {infinite_points} of them +Inf (above a histogram's highest finite bucket)."
        )
        .into());
    }

    // Allan deviation also determines the optimal smoothing window used below
    let allan_analysis = stability::perform_allan_analysis(&values, step)?;

    let hadamard_analysis = stability::perform_hadamard_analysis(&values, step)?;

    let modified_allan_analysis = stability::perform_modified_allan_analysis(&values, step)?;

    // Extract Allan-determined window for both smoothing and change-point detection
    let allan_window = if !allan_analysis.minima.is_empty() {
        allan_analysis.minima[0].tau_seconds
    } else {
        // Fallback based on noise type
        match allan_analysis.noise_type {
            NoiseType::WhitePhase | NoiseType::FlickerPhase => 15.0 * step,
            NoiseType::WhiteFrequency | NoiseType::FlickerFrequency => 30.0 * step,
            NoiseType::RandomWalk | NoiseType::FlickerWalk => 60.0 * step,
            NoiseType::Unknown => 30.0 * step,
        }
    };

    // Apply Allan-based smoothing to reduce spike noise and detect regime shifts
    let (smoothed_values, smoothing_window) = apply_allan_smoothing(&values, &allan_analysis, step);

    // Determine if smoothing was applied (window > 0 means it was)
    let use_smoothed = smoothing_window > 0.0;

    // Run anomaly detection on smoothed data to detect regime shifts
    // Use smoothed values for MAD and CUSUM to focus on level shifts not spikes
    let analysis_values = if use_smoothed {
        &smoothed_values
    } else {
        &values
    };

    // Perform MAD analysis with Allan-based adaptive threshold
    // Different noise types require different sensitivity:
    // - White/Flicker Phase: Low noise → stricter threshold (more sensitive)
    // - Frequency noise: Medium → moderate threshold
    // - Random Walk/drift: Expected to wander → looser threshold (less sensitive)
    let mad_threshold = match allan_analysis.noise_type {
        NoiseType::WhitePhase | NoiseType::FlickerPhase => 4.0, // Stricter for low-noise systems
        NoiseType::WhiteFrequency | NoiseType::FlickerFrequency => 5.0, // Standard threshold
        NoiseType::RandomWalk | NoiseType::FlickerWalk => 6.5,  // Looser for drifting systems
        NoiseType::Unknown => 5.0,                              // Default conservative threshold
    };
    let mad_analysis = mad::perform_mad_analysis(analysis_values, mad_threshold)?;

    // Perform CUSUM analysis - run on RAW values with Allan window for change-point detection
    // Window-based change-point detection uses Allan-determined optimal window and significance
    let cusum_analysis =
        cusum::perform_cusum_analysis_with_allan(&values, step, allan_window, &allan_analysis)?;

    // Combine analyses to identify high-confidence anomalies
    let anomalies = identify_anomalies(
        &timestamps,
        Samples {
            analysed: analysis_values,
            raw: &values,
            resolution: &resolution,
            ladder: &ladder,
            smoothing_window: if use_smoothed {
                ((smoothing_window / step).round() as usize).max(1)
            } else {
                1
            },
        },
        &mad_analysis,
        &cusum_analysis,
        &allan_analysis,
        &hadamard_analysis,
        &modified_allan_analysis,
    );

    let confidence_score = calculate_confidence_score(&anomalies, values.len());

    Ok(AnomalyDetectionResult {
        query: query.to_string(),
        total_points: values.len(),
        non_finite_points,
        infinite_points,
        timestamps,
        values,
        smoothed_values: if use_smoothed {
            Some(smoothed_values)
        } else {
            None
        },
        smoothing_window: if use_smoothed {
            Some(smoothing_window)
        } else {
            None
        },
        mad_analysis,
        cusum_analysis,
        allan_analysis,
        hadamard_analysis,
        modified_allan_analysis,
        anomalies,
        confidence_score,
        le_bounds_reached: (!ladder.is_empty()).then_some(quantization.bounds_reached),
    })
}

/// The timestamps, values and per-value bands (`MatrixSample::bands`; empty
/// when the series has none or was summed from several) of a query result.
#[allow(clippy::type_complexity)]
fn extract_time_series(
    result: &QueryResult,
    query: &str,
) -> Result<(Vec<f64>, Vec<f64>, Vec<Option<(f64, f64)>>), Box<dyn std::error::Error>> {
    match result {
        QueryResult::Vector { result, .. } => {
            // Vector results from query_range indicate something is wrong:
            // shouldn't happen with properly formed rate() queries
            let has_range_vector = query.contains("[") && query.contains("]");
            let is_rate_query =
                query.contains("rate(") || query.contains("irate(") || query.contains("increase(");

            if is_rate_query && has_range_vector {
                // This should have returned a Matrix, not a Vector!
                return Err(format!(
                    "Unexpected result type for query '{}'. \
                    The query appears correct but returned instant values instead of a time series. \
                    This might indicate:\n\
                    1. The time range in the parquet file is too short\n\
                    2. There's insufficient data for the rate calculation\n\
                    3. The query engine encountered an issue\n\
                    \nDebug info: Result contains {} series",
                    query,
                    result.len()
                ).into());
            }

            let example_query = if query.contains("rate(") || query.contains("irate(") {
                // Has rate() but missing the range vector
                let fixed = query.replace("))", "[1m]))").replace("})", "}[1m]))");
                format!(
                    "\n\nYour query appears to be missing a range vector selector.\nTry: {}",
                    fixed
                )
            } else if query.contains("increase(") {
                let fixed = query.replace("))", "[1m]))").replace("})", "}[1m]))");
                format!(
                    "\n\nYour query appears to be missing a range vector selector.\nTry: {}",
                    fixed
                )
            } else {
                "\n\nFor counter metrics, use: irate(metric_name[1m]), or rate(metric_name[5m]) for the average over 5m\nFor gauge metrics that need smoothing, use: avg_over_time(metric_name[1m])".to_string()
            };

            if result.is_empty() {
                return Err(format!(
                    "Query returned no time series data. The query executed as an instant vector, \
                    which returns only current values, not a time series.{}",
                    example_query
                )
                .into());
            }

            Err(format!(
                "Query returned instant values instead of time series data. \
                Anomaly detection requires metrics with range vectors to analyze patterns over time.{}",
                example_query
            ).into())
        }
        QueryResult::Matrix { result, .. } => {
            if result.is_empty() {
                return Ok((vec![], vec![], vec![]));
            }

            if result.len() > 1 {
                // Aggregate multiple series by summing values at each timestamp
                let mut timestamp_values: std::collections::BTreeMap<i64, f64> =
                    std::collections::BTreeMap::new();

                for series in result {
                    for (ts, val) in &series.values {
                        let ts_key = ts.round() as i64;
                        *timestamp_values.entry(ts_key).or_insert(0.0) += val;
                    }
                }

                let timestamps: Vec<f64> = timestamp_values.keys().map(|&ts| ts as f64).collect();
                let values: Vec<f64> = timestamp_values.values().copied().collect();
                Ok((timestamps, values, Vec::new()))
            } else {
                let series = &result[0];
                let timestamps: Vec<f64> = series.values.iter().map(|(ts, _)| *ts).collect();
                let values: Vec<f64> = series.values.iter().map(|(_, val)| *val).collect();
                let bands = series.bands.clone().unwrap_or_default();
                Ok((timestamps, values, bands))
            }
        }
        QueryResult::Scalar { result, .. } => {
            // Single scalar value - not enough for anomaly detection
            Err(format!(
                "Scalar query returned a single value ({:.4}). \
                Anomaly detection requires time series data with multiple points.",
                result.1
            )
            .into())
        }
        QueryResult::HistogramHeatmap { .. } => {
            // Histogram heatmap data - not suitable for standard time series analysis
            Err(
                "Histogram heatmap data is not suitable for anomaly detection. \
                Use histogram_quantiles() instead for time series analysis."
                    .into(),
            )
        }
    }
}

/// Apply moving average smoothing using Allan-determined window
/// Returns (smoothed_values, window_seconds)
fn apply_allan_smoothing(
    values: &[f64],
    allan_analysis: &AllanAnalysis,
    sample_interval: f64,
) -> (Vec<f64>, f64) {
    // Determine optimal averaging window from Allan deviation
    // Use the first minimum (optimal tau) if available, otherwise use noise characteristics
    let window_seconds = if !allan_analysis.minima.is_empty() {
        // Primary minimum is the optimal averaging time
        allan_analysis.minima[0].tau_seconds
    } else {
        // Fallback: use heuristic based on noise type
        // Larger windows to better filter noise and detect regime shifts
        match allan_analysis.noise_type {
            NoiseType::WhitePhase | NoiseType::FlickerPhase => {
                // High frequency noise - use moderate window
                15.0 * sample_interval // Was 5.0
            }
            NoiseType::WhiteFrequency | NoiseType::FlickerFrequency => {
                // Medium frequency noise
                30.0 * sample_interval // Was 10.0
            }
            NoiseType::RandomWalk | NoiseType::FlickerWalk => {
                // Low frequency drift - use larger window
                60.0 * sample_interval // Was 20.0
            }
            NoiseType::Unknown => {
                // Default: 30 seconds (scaled by sample interval) for better smoothing
                30.0 * sample_interval
            }
        }
    };

    // Convert window from seconds to number of samples
    let window_samples = ((window_seconds / sample_interval).round() as usize).max(1);

    // Don't smooth if window is too small or data is too short
    if window_samples <= 2 || values.len() < window_samples * 2 {
        return (values.to_vec(), 0.0);
    }

    // Apply simple moving average
    let mut smoothed = Vec::with_capacity(values.len());

    for i in 0..values.len() {
        let window = &values[smoothing_span(i, values.len(), window_samples)];
        let avg = window.iter().sum::<f64>() / window.len() as f64;
        smoothed.push(avg);
    }

    (smoothed, window_seconds)
}

/// The samples the moving average of `window_samples` puts into its value at
/// `i`, in a series of `len`: centred where possible, else the first or last
/// `window_samples`.
fn smoothing_span(i: usize, len: usize, window_samples: usize) -> std::ops::Range<usize> {
    let half_window = window_samples / 2;
    if i < half_window {
        0..window_samples.min(len)
    } else if i + half_window >= len {
        len.saturating_sub(window_samples)..len
    } else {
        i.saturating_sub(half_window)..(i + half_window + 1).min(len)
    }
}

/// The samples `identify_anomalies` reads.
struct Samples<'a> {
    /// The values detection ran on: Allan-smoothed, or the raw ones.
    analysed: &'a [f64],
    /// The raw values, which scores are measured on.
    raw: &'a [f64],
    /// Per raw value, the width of the band the value is known within (a
    /// histogram quantile's bucket), `None` where it has none; empty when the
    /// series has no resolution.
    resolution: &'a [Option<f64>],
    /// Per raw value, its rung on the ladder of a histogram's occupied
    /// buckets (a quantile of a histogram scraped from Prometheus, see
    /// `exposition_ladder`), where a hop between adjacent buckets is one
    /// rung; empty for any other series. When present it is used instead of
    /// `resolution`, whose band is not the bucket the quantile hops across.
    ladder: &'a [f64],
    /// How many raw samples each analysed value averages (see
    /// `smoothing_span`); 1 when `analysed` is `raw`.
    smoothing_window: usize,
}

/// How many times its resolution (a histogram quantile's bucket width) a
/// sample must deviate from its neighbourhood to be a point outlier.
///
/// TrendChanges and LevelShifts have no such floor, neither in bucket widths
/// nor in a ladder's rungs: a step of one bucket that lasts is usually
/// reported when the quantile's noise is well below a bucket. A lone sample
/// one bucket off can be a value near a bucket edge falling either side of
/// it. A step compares robust lines through
/// `cusum::TREND_MIN_SEGMENT_POINTS` samples on each side (beside the split,
/// or for the gap test half that many samples away from it), which leave a
/// lone sample out; a change in which bucket holds the majority of those
/// samples can still move a line by a bucket. In the journal's synthetic
/// series, a floor of QUANTIZATION_MIN_STEPS widths hides every reported
/// sustained step of one or two buckets, and at grouping power 2 a bucket is
/// 12.5% to 25% of the quantile. When the quantile's noise spans several
/// buckets (at grouping power 7 a bucket is under 1%), the step is judged
/// against that noise, as on a series with no buckets. See
/// docs/journal/2026-12-31-quantile-step-floor.md.
const QUANTIZATION_MIN_STEPS: f64 = 3.0;

/// How many rungs of its ladder (`Samples::ladder`) a sample must deviate
/// from its neighbourhood to be a point outlier, unless it is at least
/// LADDER_SPIKE_FACTOR times the neighbourhood's floor. A series that hops
/// between two adjacent rungs deviates from the mean of any mix of them by
/// at most one rung, so a hop never reaches 2. A sample one rung from its
/// neighbourhood passes only by LADDER_SPIKE_FACTOR, and only upward.
const LADDER_MIN_RUNGS: f64 = 2.0;

/// How many times its neighbourhood's floor (`cusum::local_floor`, the 20th
/// percentile) a sample of a series with a ladder must be to be a point
/// outlier however few rungs it is from its neighbours: a rise to a bound
/// with no reached bound between. The sample must also be above the lower
/// of the whole series' median and the median of its own stretch between
/// TrendChanges (`ladder_medians`): beside a dip that fills a fifth of the
/// neighbourhood, the floor is the dip, and a sample at or below that median
/// is not a spike. Beside a dip to a tenth of the level or less, a hop above
/// the median can still pass. A rise between two adjacent rungs passes only
/// when the rungs are at least this far apart. The floor is not raised by a
/// burst of up to 16 samples at an end of the series or beside a
/// TrendChange, and up to 32 with at least 8 samples between it and either,
/// so each sample of such a burst is judged against the level outside it.
/// A sample is not above the median when half or more of the samples, both
/// in the series and in its stretch, are at its value or higher; it then
/// passes only by rungs, however short each burst is. A floor of 0 (the
/// quantile at an `le="0"` bound) is no level to be a multiple of: there,
/// only rungs count.
const LADDER_SPIKE_FACTOR: f64 = 10.0;

/// Combine analyses to identify high-confidence anomalies
fn identify_anomalies(
    timestamps: &[f64],
    series: Samples<'_>,
    mad: &MadAnalysis,
    cusum: &CusumAnalysis,
    allan: &AllanAnalysis,
    hadamard: &HadamardAnalysis,
    modified: &ModifiedAllanAnalysis,
) -> Vec<Anomaly> {
    let Samples {
        analysed: values,
        raw: raw_values,
        resolution,
        ladder,
        smoothing_window,
    } = series;
    // Computed once per series: `stands_out`'s size test needs it.
    let medians = if ladder.is_empty() {
        Vec::new()
    } else {
        let changes: Vec<usize> = cusum.trend_changes.iter().map(|c| c.index).collect();
        ladder_medians(raw_values, &changes)
    };
    let mut anomalies = Vec::new();
    let mut anomaly_scores: HashMap<usize, f64> = HashMap::new();
    // Raw samples listed in place of a smoothed MAD outlier whose own raw
    // sample does not stand out, with the highest confidence of those.
    let mut relocated: HashMap<usize, f64> = HashMap::new();
    for &idx in &mad.outliers {
        *anomaly_scores.entry(idx).or_insert(0.0) += 1.0;
    }

    // Score window-based change points with VERY HIGH weight (sustained regime shifts)
    // These are the most important detections for experiments
    for wcp in &cusum.window_change_points {
        let weight = 4.0 * wcp.confidence; // Scale by confidence, max 4.0
        *anomaly_scores.entry(wcp.index).or_insert(0.0) += weight;
        // Mark surrounding region as potentially anomalous
        for offset in 1..=5 {
            if wcp.index >= offset {
                *anomaly_scores.entry(wcp.index - offset).or_insert(0.0) += weight * 0.3;
            }
            if wcp.index + offset < values.len() {
                *anomaly_scores.entry(wcp.index + offset).or_insert(0.0) += weight * 0.3;
            }
        }
    }

    // Score CUSUM cliffs with highest weight (dramatic changes)
    for cliff in &cusum.cliffs {
        *anomaly_scores.entry(cliff.index).or_insert(0.0) += 3.0; // Highest weight for cliffs
                                                                  // Mark surrounding points with lower weight
        if cliff.index > 0 {
            *anomaly_scores.entry(cliff.index - 1).or_insert(0.0) += 0.8;
        }
        if cliff.index < values.len() - 1 {
            *anomaly_scores.entry(cliff.index + 1).or_insert(0.0) += 0.8;
        }
    }

    // Score CUSUM positive/negative shifts with high weight (regime changes)
    for &idx in &cusum.positive_shifts {
        *anomaly_scores.entry(idx).or_insert(0.0) += 2.0; // Regime shift up (was 1.5)
    }

    for &idx in &cusum.negative_shifts {
        *anomaly_scores.entry(idx).or_insert(0.0) += 2.0; // Regime shift down (was 1.5)
    }

    // Score gradual CUSUM change points with lower weight to reduce false positives
    for &idx in &cusum.gradual_changes {
        // Only add score if not already counted as positive/negative shift
        if !cusum.positive_shifts.contains(&idx) && !cusum.negative_shifts.contains(&idx) {
            *anomaly_scores.entry(idx).or_insert(0.0) += 0.5; // Reduced from 0.8
        }
        // Don't mark nearby points for gradual changes - too noisy
    }

    // Score noise characteristic transitions (fundamental system behavior changes)
    // These are VERY important - they indicate the system's dynamics have changed
    for transition in &allan.noise_transitions {
        // Weight based on confidence and severity of change
        let base_weight = 3.5 * transition.confidence; // High base weight for noise transitions

        // Extra weight for dramatic deviation changes
        let deviation_weight = if transition.deviation_change_factor > 3.0
            || transition.deviation_change_factor < 0.33
        {
            1.0 // Very dramatic change
        } else if transition.deviation_change_factor > 2.0
            || transition.deviation_change_factor < 0.5
        {
            0.5 // Moderate change
        } else {
            0.0
        };

        let total_weight = base_weight + deviation_weight;
        *anomaly_scores.entry(transition.index).or_insert(0.0) += total_weight;

        // Mark surrounding region - noise transitions affect a window
        for offset in 1..=10 {
            if transition.index >= offset {
                *anomaly_scores
                    .entry(transition.index - offset)
                    .or_insert(0.0) += total_weight * 0.2;
            }
            if transition.index + offset < values.len() {
                *anomaly_scores
                    .entry(transition.index + offset)
                    .or_insert(0.0) += total_weight * 0.2;
            }
        }
    }

    // Score Hadamard noise transitions (complementary view to Allan)
    // Hadamard is better for frequency noise and less sensitive to linear drift
    for transition in &hadamard.noise_transitions {
        let base_weight = 3.0 * transition.confidence; // Slightly lower than Allan

        let deviation_weight = if transition.deviation_change_factor > 3.0
            || transition.deviation_change_factor < 0.33
        {
            0.8
        } else if transition.deviation_change_factor > 2.0
            || transition.deviation_change_factor < 0.5
        {
            0.4
        } else {
            0.0
        };

        let total_weight = base_weight + deviation_weight;
        *anomaly_scores.entry(transition.index).or_insert(0.0) += total_weight;

        // Mark surrounding region
        for offset in 1..=10 {
            if transition.index >= offset {
                *anomaly_scores
                    .entry(transition.index - offset)
                    .or_insert(0.0) += total_weight * 0.2;
            }
            if transition.index + offset < values.len() {
                *anomaly_scores
                    .entry(transition.index + offset)
                    .or_insert(0.0) += total_weight * 0.2;
            }
        }
    }

    // Score Modified Allan noise transitions (best for frequency drift)
    // Modified Allan handles frequency drift better than standard Allan
    for transition in &modified.noise_transitions {
        let base_weight = 3.2 * transition.confidence; // Between Allan and Hadamard

        let deviation_weight = if transition.deviation_change_factor > 3.0
            || transition.deviation_change_factor < 0.33
        {
            0.9
        } else if transition.deviation_change_factor > 2.0
            || transition.deviation_change_factor < 0.5
        {
            0.45
        } else {
            0.0
        };

        let total_weight = base_weight + deviation_weight;
        *anomaly_scores.entry(transition.index).or_insert(0.0) += total_weight;

        // Mark surrounding region
        for offset in 1..=10 {
            if transition.index >= offset {
                *anomaly_scores
                    .entry(transition.index - offset)
                    .or_insert(0.0) += total_weight * 0.2;
            }
            if transition.index + offset < values.len() {
                *anomaly_scores
                    .entry(transition.index + offset)
                    .or_insert(0.0) += total_weight * 0.2;
            }
        }
    }

    // Allan/Hadamard/Modified Allan deviations are used to:
    // 1. Determine optimal smoothing window (applied to analysis_values)
    // 2. Provide significance testing to CUSUM (allan_window and allan_significance)
    // 3. Adapt MAD thresholds based on noise characteristics
    // 4. Detect fundamental changes in system dynamics (noise transitions from all three methods)

    // Both scores are in units of the raw series' noise (see
    // `AnomalySeverity::from_score`), on the raw samples, not the smoothed
    // ones the detection ran on.
    let shift_score =
        |idx: usize| cusum::noise_units(cusum::step_excess(raw_values, idx), cusum.noise_std_dev);
    // `deviation` is the sample's `cusum::local_deviation`. A PointOutlier
    // does not use the shift score, which costs four robust fits.
    let severity_score = |idx: usize,
                          anomaly_type: &AnomalyType,
                          near_trend_change: Option<usize>,
                          deviation: f64| {
        let point_score = cusum::noise_units(deviation, cusum.point_noise_std_dev);
        match anomaly_type {
            AnomalyType::PointOutlier => point_score,
            AnomalyType::LevelShift => shift_score(idx),
            AnomalyType::Combined if near_trend_change.is_some() => point_score,
            AnomalyType::Combined => point_score.max(shift_score(idx)),
            AnomalyType::TrendChange => unreachable!(),
        }
    };

    for (idx, score) in anomaly_scores {
        let deviation_factor = if mad.mad > 0.0 {
            (values[idx] - mad.median).abs() / mad.mad
        } else {
            0.0
        };

        // Calculate confidence based on multiple factors:
        // 1. How many methods detected it (score)
        // 2. How extreme the deviation is
        // 3. Whether it's a combined detection
        // Stricter thresholds to reduce false positives
        let method_confidence = if score >= 3.0 {
            0.95 // Very strong evidence (cliff + shift + MAD)
        } else if score >= 2.5 {
            0.9 // Strong evidence (cliff + shift or MAD)
        } else if score >= 2.0 {
            0.85 // Multiple methods agree
        } else if score >= 1.5 {
            0.7 // One strong method + partial agreement
        } else if score >= 1.0 {
            // Single method - confidence depends on deviation
            if deviation_factor > 10.0 {
                0.8 // Very extreme deviation
            } else if deviation_factor > 7.0 {
                0.7 // Extreme deviation
            } else if deviation_factor > 5.0 {
                0.6 // Significant deviation
            } else {
                0.4 // Moderate deviation - likely not anomalous
            }
        } else {
            0.3 // Weak detection - likely false positive
        };

        // Only include anomalies with high confidence
        // Require stronger evidence to reduce false positive rate
        if method_confidence >= 0.7 || (deviation_factor > 7.0 && score >= 1.5) {
            let timestamp = if idx < timestamps.len() {
                timestamps[idx]
            } else {
                idx as f64
            };

            let value = values[idx];

            // Near a TrendChange a sample is measured against its own side
            // of the step only.
            let near_trend_change = near_trend_change_of(cusum, idx);
            let deviation = cusum::local_deviation(raw_values, idx, near_trend_change);
            let own_stands_out = stands_out(
                raw_values,
                (resolution, ladder, &medians),
                idx,
                near_trend_change,
            );
            let point_outlier = own_stands_out && mad.outliers.contains(&idx);
            if mad.outliers.contains(&idx) && !own_stands_out {
                // The smoothed value is an outlier but the raw sample does not
                // stand out: the raw sample in its window that deviates most
                // and stands out, if any, is listed in its place. Unsmoothed,
                // the window is the sample itself.
                if let Some(cause) = smoothing_span(idx, raw_values.len(), smoothing_window)
                    .map(|j| (j, near_trend_change_of(cusum, j)))
                    .filter(|&(j, split)| {
                        stands_out(raw_values, (resolution, ladder, &medians), j, split)
                    })
                    .max_by(|&(a, sa), &(b, sb)| {
                        cusum::local_deviation(raw_values, a, sa)
                            .total_cmp(&cusum::local_deviation(raw_values, b, sb))
                    })
                {
                    let confidence = relocated.entry(cause.0).or_insert(method_confidence);
                    *confidence = confidence.max(method_confidence);
                }
            }

            let anomaly_type = if point_outlier && cusum.change_points.contains(&idx) {
                AnomalyType::Combined
            } else if point_outlier {
                AnomalyType::PointOutlier
            } else if cusum.positive_shifts.contains(&idx) || cusum.negative_shifts.contains(&idx) {
                AnomalyType::LevelShift
            } else {
                // Noise transitions, cliffs and their neighbours are evidence,
                // but cannot become TrendChange without a sustained robust shift.
                continue;
            };

            if matches!(anomaly_type, AnomalyType::LevelShift)
                && (near_trend_change.is_some() || shift_score(idx) < cusum::TREND_MIN_SHIFT_NOISE)
            {
                // A LevelShift claims what a TrendChange claims, so it is held
                // to the same noise floor, and one within M of a TrendChange
                // is that change seen by the global-mean CUSUM.
                continue;
            }
            let severity_score = severity_score(idx, &anomaly_type, near_trend_change, deviation);
            anomalies.push(Anomaly {
                timestamp,
                value,
                index: idx,
                anomaly_type,
                severity: AnomalySeverity::from_score(severity_score),
                severity_score,
                confidence: method_confidence,
            });
        }
    }

    let mut relocated: Vec<(usize, f64)> = relocated.into_iter().collect();
    relocated.sort_by_key(|&(idx, _)| idx);
    for (idx, confidence) in relocated {
        if anomalies.iter().any(|a| a.index == idx) {
            continue;
        }
        let near_trend_change = near_trend_change_of(cusum, idx);
        let deviation = cusum::local_deviation(raw_values, idx, near_trend_change);
        let anomaly_type = if cusum.change_points.contains(&idx) {
            AnomalyType::Combined
        } else {
            AnomalyType::PointOutlier
        };
        let severity_score = severity_score(idx, &anomaly_type, near_trend_change, deviation);
        anomalies.push(Anomaly {
            timestamp: timestamps.get(idx).copied().unwrap_or(idx as f64),
            value: values[idx],
            index: idx,
            anomaly_type,
            severity: AnomalySeverity::from_score(severity_score),
            severity_score,
            confidence,
        });
    }

    for change in &cusum.trend_changes {
        // LevelShifts near the split were dropped above. An outlier at the
        // split is kept: an isolated extreme sample can coincide with a step.
        anomalies.push(Anomaly {
            timestamp: timestamps[change.index],
            value: values[change.index],
            index: change.index,
            anomaly_type: AnomalyType::TrendChange,
            severity: AnomalySeverity::from_score(change.severity_score),
            severity_score: change.severity_score,
            confidence: 0.9,
        });
    }

    anomalies.sort_by(|a, b| {
        b.severity_score
            .total_cmp(&a.severity_score)
            .then_with(|| a.timestamp.total_cmp(&b.timestamp))
            .then_with(|| a.index.cmp(&b.index))
    });

    anomalies
}

/// The TrendChange within M of sample `idx`, the nearest if several: the
/// step excess there is that change's step (the segment fits leave a
/// minority of the step's samples out), which the TrendChange already
/// reports, so the sample is measured against its own side of it.
fn near_trend_change_of(cusum: &CusumAnalysis, idx: usize) -> Option<usize> {
    cusum
        .trend_changes
        .iter()
        .filter(|change| change.index.abs_diff(idx) < cusum::TREND_MIN_SEGMENT_POINTS)
        .min_by_key(|change| change.index.abs_diff(idx))
        .map(|change| change.index)
}

/// Whether raw sample `idx` stands out from its neighbourhood
/// (`cusum::local_deviation`, on its own side of `split`): by more than
/// rounding of the largest magnitude among its neighbours (a constant
/// plateau's trimmed mean can differ from its samples in the last bits), and
/// by at least QUANTIZATION_MIN_STEPS of the series' resolution there
/// (`cusum::local_resolution`; a histogram quantile's bucket width, see
/// `reports_quantile_buckets`). When the series has a `ladder`, it is used
/// instead of the resolution: the sample stands out when it is at least
/// LADDER_MIN_RUNGS rungs from its neighbourhood, measured the same way on
/// the rungs, or at least LADDER_SPIKE_FACTOR times the neighbourhood's
/// floor (`cusum::local_floor`), which a burst does not raise, and above
/// `medians[idx]` (`ladder_medians`). Only a sample that stands out is a
/// point outlier.
fn stands_out(
    raw: &[f64],
    (resolution, ladder, medians): (&[Option<f64>], &[f64], &[f64]),
    idx: usize,
    split: Option<usize>,
) -> bool {
    let deviation = cusum::local_deviation(raw, idx, split);
    if deviation <= ROUNDING * cusum::local_magnitude(raw, idx, split) {
        return false;
    }
    if !ladder.is_empty() {
        return cusum::local_deviation(ladder, idx, split) >= LADDER_MIN_RUNGS
            || cusum::local_floor(raw, idx, split).is_some_and(|floor| {
                floor > 0.0 && raw[idx] >= LADDER_SPIKE_FACTOR * floor && raw[idx] > medians[idx]
            });
    }
    cusum::local_resolution(resolution, idx, split)
        .is_none_or(|width| deviation >= QUANTIZATION_MIN_STEPS * width)
}

/// For each sample of `raw`, the median a rise by LADDER_SPIKE_FACTOR must
/// also exceed (`stands_out`): the lower of the upper median of the whole
/// series and that of the sample's own stretch between the TrendChanges at
/// `changes` (a change starts the stretch after it), each change first moved
/// to the step it marks. Beside a dip with a TrendChange at each edge, a
/// sample at the level is then not above the lower median when the level
/// makes up half or more of the series: the sample's stretch ends at the
/// dip, so its median is the level too. Taking the lower keeps a spike in an
/// idle stretch listed when a later load fills more than half the series and
/// sets the whole series' median at its level.
fn ladder_medians(raw: &[f64], changes: &[usize]) -> Vec<f64> {
    let whole = upper_median(raw);
    let mut cuts: Vec<usize> = std::iter::once(0)
        .chain(changes.iter().copied().filter(|&c| c > 0 && c < raw.len()))
        .collect();
    cuts.sort_unstable();
    cuts.dedup();
    // A TrendChange can lie several samples from the step it marks. Move
    // each cut to the step: past the samples after it that are nearer the
    // level before it, then back over the samples before it that are
    // nearer the level after it, each level the median of the stretch as
    // first cut.
    let levels: Vec<f64> = (0..cuts.len())
        .map(|k| upper_median(&raw[cuts[k]..cuts.get(k + 1).copied().unwrap_or(raw.len())]))
        .collect();
    for k in 1..cuts.len() {
        let (before, after) = (levels[k - 1], levels[k]);
        let end = cuts.get(k + 1).copied().unwrap_or(raw.len());
        let is_before = |v: f64| (v - before).abs() < (v - after).abs();
        let is_after = |v: f64| (v - after).abs() < (v - before).abs();
        while cuts[k] + 1 < end && is_before(raw[cuts[k]]) {
            cuts[k] += 1;
        }
        while cuts[k] > cuts[k - 1] + 1 && is_after(raw[cuts[k] - 1]) {
            cuts[k] -= 1;
        }
    }
    let mut medians = Vec::with_capacity(raw.len());
    for (k, &start) in cuts.iter().enumerate() {
        let end = cuts.get(k + 1).copied().unwrap_or(raw.len());
        let median = upper_median(&raw[start..end]).min(whole);
        medians.extend(std::iter::repeat_n(median, end - start));
    }
    medians
}

/// The upper median of `values` (the higher middle sample of an even
/// count); 0 when there are none.
fn upper_median(values: &[f64]) -> f64 {
    let mut sorted = values.to_vec();
    sorted.sort_by(f64::total_cmp);
    sorted.get(sorted.len() / 2).copied().unwrap_or(0.0)
}

/// The relative size of a difference that is rounding, not a change.
const ROUNDING: f64 = 1e-12;

/// Calculate overall confidence score for the analysis
fn calculate_confidence_score(anomalies: &[Anomaly], total_points: usize) -> f64 {
    if anomalies.is_empty() || total_points == 0 {
        return 1.0; // No anomalies found with high confidence
    }

    let avg_confidence: f64 =
        anomalies.iter().map(|a| a.confidence).sum::<f64>() / anomalies.len() as f64;

    // Factor in the anomaly rate (too many anomalies might indicate noise)
    let anomaly_rate = anomalies.len() as f64 / total_points as f64;
    let rate_penalty = if anomaly_rate > 0.1 {
        // More than 10% anomalies suggests possible noise
        1.0 - (anomaly_rate - 0.1).min(0.5)
    } else {
        1.0
    };

    avg_confidence * rate_penalty
}

/// Helper function to format timestamp as both UTC and epoch
fn format_timestamp(timestamp: f64) -> String {
    let datetime = DateTime::from_timestamp(timestamp as i64, 0)
        .map(|dt: DateTime<Utc>| dt.format("%Y-%m-%d %H:%M:%S UTC").to_string())
        .unwrap_or_else(|| "invalid".to_string());
    format!("{datetime} (epoch: {timestamp:.0})")
}

/// A severity score for display: two decimals, or scientific notation from
/// 10^4 up, where a zero-noise scale can put a score as high as `f64::MAX`.
fn format_score(score: f64) -> String {
    if score < 1e4 {
        format!("{score:.2}")
    } else {
        format!("{score:.3e}")
    }
}

/// How a quantile of a histogram scraped from Prometheus is judged
/// (`stands_out`), as the output states it.
pub fn le_bounds_rule() -> String {
    format!(
        "point outliers are judged in le bounds: a sample must be at least {LADDER_MIN_RUNGS} \
         reached bounds from its neighbours, or, rising, at least {LADDER_SPIKE_FACTOR} times \
         their 20th percentile and above the median of the series or, if lower, of the \
         sample's stretch between trend changes"
    )
}

/// Format anomaly detection results for display
pub fn format_anomaly_detection_result(result: &AnomalyDetectionResult) -> String {
    let mut output = String::new();

    output.push_str("Anomaly Detection Analysis\n");
    output.push_str("==========================\n\n");

    output.push_str(&format!("Query: {}\n", result.query));
    output.push_str(&format!("Total Data Points: {}\n", result.total_points));
    if result.non_finite_points > 0 {
        let received = result.total_points + result.non_finite_points;
        output.push_str(&format!(
            "+Inf: {} of {received} points left out (above the histogram's highest finite bucket)\n",
            result.infinite_points
        ));
        let other = result.non_finite_points - result.infinite_points;
        if other > 0 {
            output.push_str(&format!(
                "-Inf or NaN: {other} of {received} points left out\n"
            ));
        }
    }
    output.push_str(&format!("Anomalies Detected: {}\n", result.anomalies.len()));
    if let Some(reached) = result.le_bounds_reached {
        output.push_str(&format!(
            "Scraped from Prometheus: {} (this histogram reached {reached})\n",
            le_bounds_rule()
        ));
    }
    output.push_str(&format!(
        "Overall Confidence: {:.2}%\n\n",
        result.confidence_score * 100.0
    ));

    output.push_str("MAD (Median Absolute Deviation) Analysis\n");
    output.push_str("-----------------------------------------\n");
    output.push_str(&format!("Median: {:.4}\n", result.mad_analysis.median));
    output.push_str(&format!("MAD: {:.4}\n", result.mad_analysis.mad));
    output.push_str(&format!(
        "Threshold ({:.1}σ, Allan-adapted): {:.4}\n",
        result.mad_analysis.threshold_sigma, result.mad_analysis.threshold
    ));
    output.push_str(&format!(
        "Outliers Found: {} ({:.2}% of data)\n",
        result.mad_analysis.outlier_count,
        (result.mad_analysis.outlier_count as f64 / result.total_points as f64) * 100.0
    ));

    if !result.mad_analysis.outliers.is_empty() && !result.timestamps.is_empty() {
        output.push_str("  Sample outlier times (first 3):\n");
        for &idx in result.mad_analysis.outliers.iter().take(3) {
            if idx < result.timestamps.len() {
                output.push_str(&format!(
                    "    - {}, value: {:.4}\n",
                    format_timestamp(result.timestamps[idx]),
                    result.values[idx]
                ));
            }
        }
    }
    output.push('\n');

    output.push_str("CUSUM (Cumulative Sum) Analysis\n");
    output.push_str("--------------------------------\n");
    output.push_str(&format!("Mean: {:.4}\n", result.cusum_analysis.mean));
    output.push_str(&format!("Std Dev: {:.4}\n", result.cusum_analysis.std_dev));
    output.push_str(&format!(
        "Total Change Points: {}\n",
        result.cusum_analysis.change_points.len()
    ));
    output.push_str(&format!(
        "Dramatic Cliffs: {}\n",
        result.cusum_analysis.cliffs.len()
    ));
    output.push_str(&format!(
        "Gradual Changes: {}\n",
        result.cusum_analysis.gradual_changes.len()
    ));
    output.push_str(&format!(
        "Positive Shifts: {}\n",
        result.cusum_analysis.positive_shifts.len()
    ));
    output.push_str(&format!(
        "Negative Shifts: {}\n",
        result.cusum_analysis.negative_shifts.len()
    ));
    output.push_str(&format!(
        "Sustained Regime Shifts: {}\n",
        result.cusum_analysis.window_change_points.len()
    ));

    if let Some(window) = result.smoothing_window {
        output.push_str(&format!(
            "Change-point window (Allan-based): {:.1}s\n",
            window * 2.0 // 2x the smoothing window
        ));
    }

    if !result.cusum_analysis.window_change_points.is_empty() && !result.timestamps.is_empty() {
        output.push_str("\n  SUSTAINED REGIME SHIFTS (experimental changes):\n");
        for (i, wcp) in result
            .cusum_analysis
            .window_change_points
            .iter()
            .enumerate()
            .take(5)
        {
            if wcp.index < result.timestamps.len() {
                let direction = if wcp.after_mean > wcp.before_mean {
                    "INCREASE"
                } else {
                    "DECREASE"
                };
                output.push_str(&format!(
                    "    {}. {} - {} change of {:.1}%\n       Before: {:.4}, After: {:.4}\n       Allan Significance: {:.1}x expected variance, Confidence: {:.1}%\n",
                    i + 1,
                    format_timestamp(result.timestamps[wcp.index]),
                    direction,
                    wcp.mean_change_pct * 100.0,
                    wcp.before_mean,
                    wcp.after_mean,
                    wcp.allan_significance,
                    wcp.confidence * 100.0
                ));
            }
        }
    }

    if !result.cusum_analysis.cliffs.is_empty() && !result.timestamps.is_empty() {
        output.push_str("\n  Detected Cliffs (dramatic changes):\n");
        for cliff in result.cusum_analysis.cliffs.iter().take(3) {
            if cliff.index < result.timestamps.len() {
                output.push_str(&format!(
                    "    - {} ({:?}), magnitude: {:.4}\n",
                    format_timestamp(result.timestamps[cliff.index]),
                    cliff.direction,
                    cliff.magnitude
                ));
            }
        }
    }

    if !result.cusum_analysis.gradual_changes.is_empty() && !result.timestamps.is_empty() {
        output.push_str("\n  Sample gradual changes (first 3):\n");
        for &idx in result.cusum_analysis.gradual_changes.iter().take(3) {
            if idx < result.timestamps.len() {
                let shift_type = if result.cusum_analysis.positive_shifts.contains(&idx) {
                    "positive shift"
                } else if result.cusum_analysis.negative_shifts.contains(&idx) {
                    "negative shift"
                } else {
                    "change"
                };
                output.push_str(&format!(
                    "    - {} ({}), value: {:.4}\n",
                    format_timestamp(result.timestamps[idx]),
                    shift_type,
                    result.values[idx]
                ));
            }
        }
    }

    if !result.cusum_analysis.sensitivity_levels.is_empty() {
        output.push_str("\n  Multi-scale Detection:\n");
        for level in &result.cusum_analysis.sensitivity_levels {
            output.push_str(&format!(
                "    - {}: {} changes detected\n",
                level.name,
                level.detected_changes.len()
            ));
        }
    }
    output.push('\n');

    output.push_str("Allan Deviation Analysis\n");
    output.push_str("------------------------\n");
    output.push_str(&format!(
        "Noise Type: {:?}\n",
        result.allan_analysis.noise_type
    ));

    if let Some(window) = result.smoothing_window {
        output.push_str("\nData Smoothing Applied:\n");
        output.push_str(&format!(
            "  Allan-determined averaging window: {:.2}s\n",
            window
        ));
        output.push_str("  Purpose: Filter spike noise to detect regime shifts\n");
        output.push_str("  Anomaly detection performed on smoothed data\n");
    } else {
        output.push_str("\nNo smoothing applied (insufficient data or optimal window too small)\n");
    }

    if result.allan_analysis.has_cyclic_pattern {
        output.push_str("\nCyclic Patterns Detected:\n");
        for (i, minima) in result.allan_analysis.minima.iter().enumerate().take(3) {
            output.push_str(&format!(
                "  {}. Period: {:.2}s (confidence: {:.2}%)\n",
                i + 1,
                minima.tau_seconds,
                minima.confidence * 100.0
            ));
        }
    } else {
        output.push_str("\nNo significant cyclic patterns detected\n");
    }

    if !result.allan_analysis.noise_transitions.is_empty() {
        output.push_str("\nNoise Characteristic Transitions Detected:\n");
        output.push_str("  (Fundamental changes in system dynamics)\n");
        for (i, transition) in result
            .allan_analysis
            .noise_transitions
            .iter()
            .enumerate()
            .take(5)
        {
            if let Some(timestamp) = result.timestamps.get(transition.index) {
                let change_direction = if transition.deviation_change_factor > 1.0 {
                    format!("increased {:.1}x", transition.deviation_change_factor)
                } else {
                    format!("decreased {:.1}x", 1.0 / transition.deviation_change_factor)
                };

                output.push_str(&format!(
                    "  {}. {} - {:?} → {:?}\n     Allan deviation {} (confidence: {:.1}%)\n",
                    i + 1,
                    format_timestamp(*timestamp),
                    transition.from_noise_type,
                    transition.to_noise_type,
                    change_direction,
                    transition.confidence * 100.0
                ));
            }
        }
        if result.allan_analysis.noise_transitions.len() > 5 {
            output.push_str(&format!(
                "  ... and {} more transitions\n",
                result.allan_analysis.noise_transitions.len() - 5
            ));
        }
    }

    output.push('\n');

    output.push_str("Hadamard Deviation Analysis\n");
    output.push_str("---------------------------\n");
    output.push_str(&format!(
        "Noise Type: {:?}\n",
        result.hadamard_analysis.noise_type
    ));

    if !result.hadamard_analysis.minima.is_empty() {
        output.push_str("Detected Minima:\n");
        for (i, minima) in result.hadamard_analysis.minima.iter().enumerate().take(3) {
            output.push_str(&format!(
                "  {}. Tau: {:.2}s, Deviation: {:.6}\n",
                i + 1,
                minima.tau_seconds,
                minima.deviation
            ));
        }
    }

    if !result.hadamard_analysis.noise_transitions.is_empty() {
        output.push_str("\nNoise Transitions (Hadamard view):\n");
        for (i, transition) in result
            .hadamard_analysis
            .noise_transitions
            .iter()
            .enumerate()
            .take(5)
        {
            if let Some(timestamp) = result.timestamps.get(transition.index) {
                let change_direction = if transition.deviation_change_factor > 1.0 {
                    format!("increased {:.1}x", transition.deviation_change_factor)
                } else {
                    format!("decreased {:.1}x", 1.0 / transition.deviation_change_factor)
                };

                output.push_str(&format!(
                    "  {}. {} - {:?} → {:?}\n     HDEV {} (conf: {:.0}%)\n",
                    i + 1,
                    format_timestamp(*timestamp),
                    transition.from_noise_type,
                    transition.to_noise_type,
                    change_direction,
                    transition.confidence * 100.0
                ));
            }
        }
        if result.hadamard_analysis.noise_transitions.len() > 5 {
            output.push_str(&format!(
                "  ... and {} more transitions\n",
                result.hadamard_analysis.noise_transitions.len() - 5
            ));
        }
    }

    output.push('\n');

    output.push_str("Modified Allan Deviation Analysis\n");
    output.push_str("---------------------------------\n");
    output.push_str(&format!(
        "Noise Type: {:?}\n",
        result.modified_allan_analysis.noise_type
    ));

    if !result.modified_allan_analysis.minima.is_empty() {
        output.push_str("Detected Minima (better frequency drift handling):\n");
        for (i, minima) in result
            .modified_allan_analysis
            .minima
            .iter()
            .enumerate()
            .take(3)
        {
            output.push_str(&format!(
                "  {}. Period: {:.2}s (confidence: {:.2}%)\n",
                i + 1,
                minima.tau_seconds,
                minima.confidence * 100.0
            ));
        }
    } else {
        output.push_str("No significant patterns detected\n");
    }

    if !result.modified_allan_analysis.noise_transitions.is_empty() {
        output.push_str("\nNoise Transitions (Modified Allan view):\n");
        for (i, transition) in result
            .modified_allan_analysis
            .noise_transitions
            .iter()
            .enumerate()
            .take(5)
        {
            if let Some(timestamp) = result.timestamps.get(transition.index) {
                let change_direction = if transition.deviation_change_factor > 1.0 {
                    format!("increased {:.1}x", transition.deviation_change_factor)
                } else {
                    format!("decreased {:.1}x", 1.0 / transition.deviation_change_factor)
                };

                output.push_str(&format!(
                    "  {}. {} - {:?} → {:?}\n     MDEV {} (conf: {:.0}%)\n",
                    i + 1,
                    format_timestamp(*timestamp),
                    transition.from_noise_type,
                    transition.to_noise_type,
                    change_direction,
                    transition.confidence * 100.0
                ));
            }
        }
        if result.modified_allan_analysis.noise_transitions.len() > 5 {
            output.push_str(&format!(
                "  ... and {} more transitions\n",
                result.modified_allan_analysis.noise_transitions.len() - 5
            ));
        }
    }

    output.push('\n');

    if !result.anomalies.is_empty() {
        output.push_str("Detected Anomalies (Confidence ≥ 70%, highest severity first)\n");
        output.push_str("--------------------------------------\n");

        let mut critical = Vec::new();
        let mut high = Vec::new();
        let mut medium = Vec::new();
        let mut low = Vec::new();

        for anomaly in &result.anomalies {
            match anomaly.severity {
                AnomalySeverity::Critical => critical.push(anomaly),
                AnomalySeverity::High => high.push(anomaly),
                AnomalySeverity::Medium => medium.push(anomaly),
                AnomalySeverity::Low => low.push(anomaly),
            }
        }

        for (label, group, limit) in [
            ("CRITICAL", critical, 5),
            ("HIGH", high, 5),
            ("MEDIUM", medium, 3),
            ("LOW", low, 3),
        ] {
            if group.is_empty() {
                continue;
            }
            output.push_str(&format!("\n{label} Severity:\n"));
            for anomaly in group.iter().take(limit) {
                output.push_str(&format!(
                    "  - Time: {}\n    Value: {:.4}, Type: {:?}, Severity: {} noise units, Confidence: {:.2}%\n",
                    format_timestamp(anomaly.timestamp),
                    anomaly.value,
                    anomaly.anomaly_type,
                    format_score(anomaly.severity_score),
                    anomaly.confidence * 100.0
                ));
            }
        }

        output.push_str(&format!(
            "\n(Showing top anomalies out of {} total detected)\n",
            result.anomalies.len()
        ));
    } else {
        output.push_str("No high-confidence anomalies detected.\n");
    }

    output.push('\n');
    output.push_str("Summary\n");
    output.push_str("-------\n");
    if result.anomalies.is_empty() {
        output.push_str("The time series appears to be operating within normal parameters.\n");
    } else {
        let critical_count = result
            .anomalies
            .iter()
            .filter(|a| matches!(a.severity, AnomalySeverity::Critical))
            .count();
        let high_count = result
            .anomalies
            .iter()
            .filter(|a| matches!(a.severity, AnomalySeverity::High))
            .count();

        if critical_count > 0 {
            output.push_str(&format!(
                "ATTENTION: {critical_count} critical anomalies detected requiring immediate investigation.\n"
            ));
        } else if high_count > 0 {
            output.push_str(&format!(
                "Found {high_count} high-severity anomalies that warrant investigation.\n"
            ));
        } else {
            output.push_str(
                "Minor anomalies detected, likely within acceptable operational variance.\n",
            );
        }
    }

    output
}

#[cfg(test)]
mod tests {
    use super::*;

    // Fixed-seed LCG + Box-Muller: deterministic unit Gaussian samples without
    // adding a test-only RNG dependency.
    fn gaussian_noise() -> Vec<f64> {
        seeded_noise(0x1743_0046)
    }

    fn seeded_noise(seed: u64) -> Vec<f64> {
        let mut state = seed;
        let mut uniform = || {
            state = state.wrapping_mul(6364136223846793005).wrapping_add(1);
            ((state >> 11) as f64 + 0.5) / (1_u64 << 53) as f64
        };
        (0..300)
            .map(|_| (-2.0 * uniform().ln()).sqrt() * (std::f64::consts::TAU * uniform()).cos())
            .collect()
    }

    fn analyze_samples(values: Vec<f64>) -> AnomalyDetectionResult {
        let timestamps = (0..values.len()).map(|i| i as f64).collect();
        analyze("test", timestamps, values, Quantization::default(), 1.0).unwrap()
    }

    fn trend_indices(result: &AnomalyDetectionResult) -> Vec<usize> {
        result
            .anomalies
            .iter()
            .filter(|a| matches!(a.anomaly_type, AnomalyType::TrendChange))
            .map(|a| a.index)
            .collect()
    }

    #[test]
    fn gaussian_noise_has_no_trend_change() {
        let result = analyze_samples(gaussian_noise());
        assert!(trend_indices(&result).is_empty(), "{:?}", result.anomalies);
    }

    #[test]
    fn quantized_noise_and_isolated_spikes_have_no_trend_change() {
        let quantized = (0..300).map(|i| (i % 3) as f64).collect();
        assert!(trend_indices(&analyze_samples(quantized)).is_empty());
        let mut spike = vec![0.0; 300];
        spike[150] = 10.0;
        assert!(trend_indices(&analyze_samples(spike)).is_empty());
    }

    #[test]
    fn five_sigma_step_has_one_trend_change() {
        let mut values = gaussian_noise();
        for value in &mut values[150..] {
            *value += 5.0;
        }
        let result = analyze_samples(values);
        let indices = trend_indices(&result);
        assert_eq!(indices.len(), 1, "{indices:?}");
        assert!(indices[0].abs_diff(150) <= 5, "{indices:?}");
        let trend = result
            .anomalies
            .iter()
            .find(|a| matches!(a.anomaly_type, AnomalyType::TrendChange))
            .unwrap();
        let expected =
            cusum::step_excess(&result.values, trend.index) / result.cusum_analysis.noise_std_dev;
        assert_eq!(trend.severity_score, expected);
    }

    #[test]
    fn one_sigma_step_has_no_trend_change() {
        let mut values = gaussian_noise();
        for value in &mut values[150..] {
            *value += 1.0;
        }
        let result = analyze_samples(values);
        assert!(trend_indices(&result).is_empty(), "{:?}", result.anomalies);
    }

    #[test]
    fn two_five_sigma_steps_thirty_points_apart_stay_separate() {
        let mut values = gaussian_noise();
        for value in &mut values[100..] {
            *value += 5.0;
        }
        for value in &mut values[130..] {
            *value += 5.0;
        }
        let result = analyze_samples(values);
        let mut indices = trend_indices(&result);
        indices.sort_unstable();
        assert_eq!(indices.len(), 2, "{indices:?}");
        assert!(indices[0].abs_diff(100) <= 5, "{indices:?}");
        assert!(indices[1].abs_diff(130) <= 5, "{indices:?}");
    }

    #[test]
    fn sixty_sigma_spike_has_no_trend_change() {
        let mut values = gaussian_noise();
        values[150] += 60.0;
        let result = analyze_samples(values);
        assert!(trend_indices(&result).is_empty(), "{:?}", result.anomalies);
    }

    #[test]
    fn point_outlier_at_a_validated_split_is_preserved() {
        let mut values = gaussian_noise();
        values[150] += 60.0;
        let mut result = analyze_samples(values);
        // Supply an agreed split at the spike to exercise consolidation without
        // depending on the smoothing window or the split localization tie-break.
        result.mad_analysis = mad::perform_mad_analysis(&result.values, 4.0).unwrap();
        result.cusum_analysis.cliffs.push(CliffPoint {
            index: 150,
            magnitude: 60.0,
            direction: ChangeDirection::Increase,
        });
        result.cusum_analysis.trend_changes = vec![cusum::TrendChangePoint {
            index: 150,
            severity_score: 5.0,
        }];
        let anomalies = identify_anomalies(
            &result.timestamps,
            Samples {
                analysed: &result.values,
                raw: &result.values,
                resolution: &[],
                ladder: &[],
                smoothing_window: 1,
            },
            &result.mad_analysis,
            &result.cusum_analysis,
            &result.allan_analysis,
            &result.hadamard_analysis,
            &result.modified_allan_analysis,
        );
        assert!(anomalies.iter().any(|a| a.index == 150
            && matches!(
                a.anomaly_type,
                AnomalyType::PointOutlier | AnomalyType::Combined
            )));
        assert!(anomalies
            .iter()
            .any(|a| a.index == 150 && matches!(a.anomaly_type, AnomalyType::TrendChange)));
    }

    fn five_sigma_step_trend_score() -> f64 {
        let mut step = gaussian_noise();
        for value in &mut step[150..] {
            *value += 5.0;
        }
        analyze_samples(step)
            .anomalies
            .iter()
            .find(|a| matches!(a.anomaly_type, AnomalyType::TrendChange))
            .unwrap()
            .severity_score
    }

    #[test]
    fn zero_mad_sparse_blips_do_not_outrank_a_five_sigma_step() {
        let mut values = vec![0.0; 300];
        for index in [75, 150, 225] {
            values[index] = 1.0;
        }
        let sparse = analyze_samples(values);
        assert_eq!(sparse.mad_analysis.mad, 0.0);
        assert!(!sparse.anomalies.is_empty());
        let trend_score = five_sigma_step_trend_score();
        assert!(
            sparse
                .anomalies
                .iter()
                .all(|a| a.severity_score.is_finite() && a.severity_score < trend_score),
            "{trend_score} {:?}",
            sparse.anomalies
        );
    }

    #[test]
    fn zero_mad_burst_outranks_blips_by_its_magnitude() {
        // A mostly-zero counter with 1-unit blips and one 1000-unit burst.
        let mut values = vec![0.0; 300];
        for index in [30, 60, 90, 120, 180, 210, 240, 270] {
            values[index] = 1.0;
        }
        values[150] = 1000.0;
        let result = analyze_samples(values);
        assert_eq!(result.mad_analysis.mad, 0.0);
        let burst = result
            .anomalies
            .iter()
            .filter(|a| a.index == 150)
            .map(|a| a.severity_score)
            .fold(0.0, f64::max);
        // Scored against the 1-unit activity, not against the burst itself.
        assert!(burst >= 10.0, "{:?}", result.anomalies);
        assert_eq!(result.anomalies[0].index, 150, "{:?}", result.anomalies);
        assert!(result
            .anomalies
            .iter()
            .filter(|a| a.index.abs_diff(150) > 1)
            .all(|a| a.severity_score < burst / 100.0));
    }

    #[test]
    fn zero_mad_burst_beside_one_blip_keeps_its_magnitude() {
        // With few events a median of the nonzero differences is the burst's
        // own size, and the burst would score about 2.8.
        let mut values = vec![0.0; 300];
        values[75] = 1.0;
        values[150] = 1000.0;
        let result = analyze_samples(values);
        assert_eq!(result.mad_analysis.mad, 0.0);
        let burst = result
            .anomalies
            .iter()
            .filter(|a| a.index == 150)
            .map(|a| a.severity_score)
            .fold(0.0, f64::max);
        assert!(burst >= 10.0, "{:?}", result.anomalies);
        assert_eq!(result.anomalies[0].index, 150, "{:?}", result.anomalies);
    }

    fn ramp(slope: f64, noise: bool) -> Vec<f64> {
        let base = if noise {
            gaussian_noise()
        } else {
            vec![0.0; 300]
        };
        base.iter()
            .enumerate()
            .map(|(i, v)| 1000.0 + slope * i as f64 + v)
            .collect()
    }

    fn shift_anomalies(result: &AnomalyDetectionResult) -> Vec<&Anomaly> {
        result
            .anomalies
            .iter()
            .filter(|a| {
                matches!(
                    a.anomaly_type,
                    AnomalyType::TrendChange | AnomalyType::LevelShift
                )
            })
            .collect()
    }

    #[test]
    fn a_ramp_is_at_most_one_anomaly() {
        for (slope, noise) in [(1.0, false), (0.2, true)] {
            let result = analyze_samples(ramp(slope, noise));
            assert!(
                result.anomalies.len() <= 1,
                "slope {slope} noise {noise}: {:?}",
                result.anomalies
            );
        }
    }

    #[test]
    fn two_steps_closer_than_m_are_reported() {
        // +8 at 120 and +8 at 135: every adjacent segment that holds the
        // 15-sample middle level fits a tilted line, and only the gap test
        // (the levels either side of both) sees the 16-sigma rise.
        for seed in 0..30 {
            let mut values = seeded_noise(seed);
            for value in &mut values[120..] {
                *value += 8.0;
            }
            for value in &mut values[135..] {
                *value += 8.0;
            }
            let indices = trend_indices(&analyze_samples(values));
            assert!(
                indices.iter().any(|i| (115..=140).contains(i)),
                "seed {seed}: {indices:?}"
            );
            assert!(
                indices.iter().all(|i| (100..=155).contains(i)),
                "seed {seed}: {indices:?}"
            );
        }
    }

    fn flat_ramp_flat(length: usize, seed: Option<u64>) -> Vec<f64> {
        let noise = seed.map_or_else(|| vec![0.0; 300], seeded_noise);
        noise
            .iter()
            .enumerate()
            .map(|(i, v)| 100.0 * (i.saturating_sub(100).min(length) as f64) / length as f64 + v)
            .collect()
    }

    #[test]
    fn a_ramp_between_flat_stretches_is_at_most_one_shift() {
        // Where a ramp starts or levels off, a segment that holds the corner
        // fits its majority side, and its line extrapolated to the boundary
        // misses the other segment's by several samples of slope.
        for length in [20, 30, 60, 120] {
            for seed in std::iter::once(None).chain((0..20).map(Some)) {
                let result = analyze_samples(flat_ramp_flat(length, seed));
                let shifts = shift_anomalies(&result);
                assert!(
                    shifts.len() <= 1,
                    "length {length} seed {seed:?}: {shifts:?}"
                );
            }
        }
    }

    #[test]
    fn zero_mad_plateau_does_not_outrank_its_step() {
        // The plateau's first samples, measured against neighbours on both
        // sides of the step, scored about 700 against the step's 24.
        let mut values = vec![0.0; 300];
        for index in [30, 90, 150, 200] {
            values[index] = 1.0;
        }
        for value in &mut values[250..] {
            *value = 1000.0;
        }
        let result = analyze_samples(values);
        assert_eq!(result.mad_analysis.mad, 0.0);
        let top = &result.anomalies[0];
        assert!(
            matches!(top.anomaly_type, AnomalyType::TrendChange),
            "{:?}",
            result.anomalies
        );
        assert_eq!(top.index, 250);
        assert!(result.anomalies[1..]
            .iter()
            .all(|a| a.severity_score < top.severity_score));
    }

    #[test]
    fn rounding_residue_is_not_the_point_scale() {
        // A constant with a 1e-12 residue in one sample: as the point scale,
        // the residue would score a 1-unit blip 1.4e12.
        let mut values = vec![5.0; 300];
        values[100] = 5.000000000001;
        values[200] = 6.0;
        let result = analyze_samples(values);
        assert!(!result.anomalies.is_empty());
        assert!(
            result.anomalies.iter().all(|a| a.severity_score < 10.0),
            "{:?}",
            result.anomalies
        );
    }

    #[test]
    fn noise_has_no_trend_change_across_seeds() {
        // The gap test extrapolates M/2 samples further than the adjacent
        // test, and at a gate of K times its scatter it found steps in noise.
        for seed in 0..40 {
            let indices = trend_indices(&analyze_samples(seeded_noise(seed)));
            assert!(indices.is_empty(), "seed {seed}: {indices:?}");
        }
    }

    #[test]
    fn every_kind_reports_the_value_detection_ran_on() {
        let mut values = gaussian_noise();
        for value in &mut values[150..] {
            *value += 20.0;
        }
        let result = analyze_samples(values);
        let analysed = result.smoothed_values.as_ref().expect("smoothed");
        let trend = result
            .anomalies
            .iter()
            .find(|a| matches!(a.anomaly_type, AnomalyType::TrendChange))
            .unwrap();
        assert_ne!(analysed[trend.index], result.values[trend.index]);
        for anomaly in &result.anomalies {
            assert_eq!(anomaly.value, analysed[anomaly.index], "{anomaly:?}");
        }
    }

    #[test]
    fn a_spike_beside_a_step_does_not_hide_it() {
        // Left in the segment fit, the spike would raise the fit's residual
        // scatter above a third of the step, and the step would not count.
        let mut values = gaussian_noise();
        for value in &mut values[150..] {
            *value += 5.0;
        }
        values[140] += 60.0;
        assert_eq!(trend_indices(&analyze_samples(values)), [150]);
    }

    #[test]
    fn a_spike_cluster_before_a_step_does_not_hide_it() {
        // Six spikes in one segment: a fit that left out at most M/5 samples,
        // or started from least squares, kept some of them, and their
        // residuals raised the scatter gate above a third of the step.
        let step = |spikes: bool| {
            let mut values = gaussian_noise();
            for value in &mut values[150..] {
                *value += 10.0;
            }
            if spikes {
                for index in (133..=143).step_by(2) {
                    values[index] += 40.0;
                }
            }
            trend_indices(&analyze_samples(values))
        };
        assert_eq!(step(false), [150]);
        assert_eq!(step(true), [150]);
    }

    #[test]
    fn large_steps_are_placed_at_their_edge() {
        for (at, size) in [(150, 200.0), (250, 200.0), (150, 20.0), (250, -20.0)] {
            let mut values = gaussian_noise();
            for value in &mut values[at..] {
                *value += size;
            }
            assert_eq!(trend_indices(&analyze_samples(values)), [at], "{at} {size}");
        }
    }

    #[test]
    fn a_level_shift_near_a_trend_change_is_dropped() {
        // A large step up on a falling ramp: the global-mean CUSUM fires a
        // LevelShift two samples before it, whose own step excess clears K.
        // It describes the step the TrendChange reports.
        let mut values = ramp(-0.2, true);
        for value in &mut values[150..] {
            *value += 200.0;
        }
        let result = analyze_samples(values);
        let shifts = shift_anomalies(&result);
        assert_eq!(shifts.len(), 1, "{shifts:?}");
        assert!(matches!(shifts[0].anomaly_type, AnomalyType::TrendChange));
        assert_eq!(shifts[0].index, 150);
    }

    #[test]
    fn a_staircase_finer_than_m_is_not_a_train_of_steps() {
        // A load generator's rate: +10% every 10 samples from 10000, with
        // noise of about 5 (a recorded load ramp had this shape). Every stair
        // is hundreds of noise units, but two fit in one M-point segment, so
        // at the segments' resolution it is a ramp.
        let values: Vec<f64> = gaussian_noise()
            .iter()
            .take(240)
            .enumerate()
            .map(|(i, v)| 10_000.0 * 1.1_f64.powi(i as i32 / 10) + 5.0 * v)
            .collect();
        let result = analyze_samples(values);
        let shifts = shift_anomalies(&result);
        assert!(shifts.len() <= 1, "{shifts:?}");
    }

    #[test]
    fn a_five_sigma_step_on_a_ramp_is_reported() {
        let mut values = ramp(0.2, true);
        for value in &mut values[150..] {
            *value += 5.0;
        }
        let result = analyze_samples(values);
        let shifts = shift_anomalies(&result);
        assert_eq!(shifts.len(), 1, "{:?}", result.anomalies);
        assert!(matches!(shifts[0].anomaly_type, AnomalyType::TrendChange));
        assert!(shifts[0].index.abs_diff(150) <= 5, "{shifts:?}");
        assert!(shifts[0].severity_score >= cusum::TREND_MIN_SHIFT_NOISE);
    }

    #[test]
    fn a_larger_step_ranks_above_a_smaller_one_without_a_tie() {
        let mut values = gaussian_noise();
        for value in &mut values[100..] {
            *value += 20.0;
        }
        for value in &mut values[200..] {
            *value += 200.0;
        }
        let result = analyze_samples(values);
        let trends: Vec<&Anomaly> = result
            .anomalies
            .iter()
            .filter(|a| matches!(a.anomaly_type, AnomalyType::TrendChange))
            .collect();
        assert_eq!(trends.len(), 2, "{trends:?}");
        assert!(trends[0].index.abs_diff(200) <= 5, "{trends:?}");
        assert!(trends[1].index.abs_diff(100) <= 5, "{trends:?}");
        assert!(trends[0].severity_score > 5.0 * trends[1].severity_score);
        // The step ranks above every other anomaly, including the plateau's.
        assert_eq!(result.anomalies[0].index, trends[0].index);
    }

    #[test]
    fn plateau_outliers_do_not_outrank_the_step_that_caused_them() {
        let mut values = gaussian_noise();
        for value in &mut values[250..] {
            *value += 20.0;
        }
        let result = analyze_samples(values);
        let trend = result
            .anomalies
            .iter()
            .find(|a| matches!(a.anomaly_type, AnomalyType::TrendChange))
            .unwrap();
        let plateau: Vec<&Anomaly> = result
            .anomalies
            .iter()
            .filter(|a| a.index > trend.index && a.index != trend.index)
            .collect();
        // The plateau is less than half the series, so the global-median MAD
        // still flags it; its scores are measured against the plateau.
        assert!(!plateau.is_empty(), "{:?}", result.anomalies);
        assert!(
            plateau
                .iter()
                .all(|a| a.severity_score < trend.severity_score),
            "{trend:?} {plateau:?}"
        );
    }

    #[test]
    fn anomalies_are_ranked_by_severity_in_shared_cli_and_mcp_output() {
        // The largest change is last in time: a 6-sigma step, then a
        // 30-sigma step whose plateau the global-median MAD flags as outliers.
        let mut values = gaussian_noise();
        for value in &mut values[80..] {
            *value += 6.0;
        }
        for value in &mut values[250..] {
            *value += 30.0;
        }
        let result = analyze_samples(values);
        assert!(result.anomalies.len() > 1, "{:?}", result.anomalies);
        assert!(result
            .anomalies
            .windows(2)
            .all(|a| a[0].severity_score >= a[1].severity_score));
        // A sort by time would put the 30-sigma step after the 6-sigma one
        // and fail the check above.
        assert!(
            result
                .anomalies
                .windows(2)
                .any(|a| a[0].timestamp > a[1].timestamp),
            "{:?}",
            result.anomalies
        );
        assert!(
            result.anomalies[0].index.abs_diff(250) <= 5,
            "{:?}",
            result.anomalies
        );
        assert!(result
            .anomalies
            .iter()
            .any(|a| matches!(a.anomaly_type, AnomalyType::TrendChange)));
        assert!(result
            .anomalies
            .iter()
            .any(|a| !matches!(a.anomaly_type, AnomalyType::TrendChange)));

        let text = format_anomaly_detection_result(&result);
        let displayed: Vec<f64> = text
            .lines()
            .filter_map(|line| {
                line.split("Severity: ")
                    .nth(1)?
                    .split_whitespace()
                    .next()?
                    .parse()
                    .ok()
            })
            .collect();
        assert!(displayed.len() > 1, "{text}");
        assert!(
            displayed.windows(2).all(|scores| scores[0] >= scores[1]),
            "{text}"
        );
    }

    /// A latency series with a level shift halfway, and a +Inf every tenth
    /// point (a quantile past the histogram's highest finite bucket).
    fn series_with_infinities() -> (Vec<f64>, Vec<f64>) {
        (0..200)
            .map(|i| {
                let v = if i % 10 == 5 {
                    f64::INFINITY
                } else if i < 100 {
                    10.0 + (i % 3) as f64
                } else {
                    20.0 + (i % 3) as f64
                };
                (1_700_000_000.0 + i as f64, v)
            })
            .unzip()
    }

    #[test]
    fn non_finite_values_are_left_out_of_the_analysis_and_counted() {
        let (timestamps, values) = series_with_infinities();
        let result = analyze("q", timestamps, values, Quantization::default(), 1.0).unwrap();
        assert!(result.cusum_analysis.mean.is_finite(), "CUSUM mean");
        assert!(result.cusum_analysis.std_dev.is_finite(), "CUSUM std dev");
        if let Some(smoothed) = &result.smoothed_values {
            assert!(smoothed.iter().all(|v| v.is_finite()), "{smoothed:?}");
        }
        assert!(result.mad_analysis.median.is_finite());
        assert!(result.values.iter().all(|v| v.is_finite()));
        assert_eq!(result.non_finite_points, 20);
        assert_eq!(result.infinite_points, 20);
        assert_eq!(result.total_points, 180);
        assert_eq!(result.timestamps.len(), 180);
        let text = format_anomaly_detection_result(&result);
        assert!(text.contains("+Inf: 20 of 200 points left out"), "{text}");
        assert!(!text.contains("NaN") && !text.contains(" inf"), "{text}");
    }

    #[test]
    fn a_series_with_no_finite_value_is_refused() {
        let err = analyze(
            "q",
            vec![1.0, 2.0],
            vec![f64::INFINITY, f64::NAN],
            Quantization::default(),
            1.0,
        )
        .err()
        .unwrap()
        .to_string();
        assert!(err.contains("no finite value"), "{err}");
    }

    /// The upper edge and width of the H2 bucket holding `value`, for a
    /// histogram of grouping power 2 (four buckets per power of two), as a
    /// `histogram_quantile` reports them.
    fn h2_bucket(value: f64) -> (f64, f64) {
        let power = value.log2().floor();
        let width = 2_f64.powf(power - 2.0);
        let end = ((value / width).floor() + 1.0) * width - 1.0;
        (end, width - 1.0)
    }

    /// A p99 that sits near a bucket edge: the true value wanders by a
    /// fraction of a bucket, and the quantile hops between two or three
    /// adjacent buckets for runs of samples. `spike` puts one sample far
    /// above the rest.
    fn hopping_quantile(spike: Option<usize>) -> (Vec<f64>, Vec<Option<f64>>) {
        let noise = seeded_noise(0x86);
        (0..300)
            .map(|i| {
                // Runs of a few samples a bucket below the usual level.
                let wander = if (i / 7) % 3 == 0 { -0.08 } else { 0.0 };
                let truth = if Some(i) == spike {
                    3_000_000.0
                } else {
                    110_000.0 * (1.0 + wander + 0.02 * noise[i])
                };
                let (end, width) = h2_bucket(truth);
                (end, Some(width))
            })
            .unzip()
    }

    fn analyze_with_resolution(
        values: Vec<f64>,
        resolution: Vec<Option<f64>>,
    ) -> AnomalyDetectionResult {
        let timestamps = (0..values.len()).map(|i| i as f64).collect();
        let quantization = Quantization {
            resolution,
            ..Quantization::default()
        };
        analyze("test", timestamps, values, quantization, 1.0).unwrap()
    }

    fn point_outliers(result: &AnomalyDetectionResult) -> Vec<&Anomaly> {
        result
            .anomalies
            .iter()
            .filter(|a| {
                matches!(
                    a.anomaly_type,
                    AnomalyType::PointOutlier | AnomalyType::Combined
                )
            })
            .collect()
    }

    #[test]
    fn bucket_hops_of_a_histogram_quantile_are_not_point_outliers() {
        let (values, resolution) = hopping_quantile(None);
        let mut distinct = values.clone();
        distinct.sort_by(f64::total_cmp);
        distinct.dedup();
        assert!(distinct.len() <= 3, "{distinct:?}");
        // Without the buckets the hops are point outliers.
        let without = analyze_samples(values.clone());
        assert!(!point_outliers(&without).is_empty());
        let with = analyze_with_resolution(values, resolution);
        assert!(
            point_outliers(&with).is_empty(),
            "{:?}",
            point_outliers(&with)
        );
    }

    #[test]
    fn a_spike_on_a_histogram_quantile_is_reported() {
        let (values, resolution) = hopping_quantile(Some(150));
        let result = analyze_with_resolution(values, resolution);
        let spike = point_outliers(&result)
            .into_iter()
            .find(|a| a.index == 150)
            .unwrap_or_else(|| panic!("{:?}", result.anomalies));
        assert!(spike.severity_score >= 10.0, "{spike:?}");
        assert!(
            point_outliers(&result).iter().all(|a| a.index == 150),
            "{:?}",
            result.anomalies
        );
    }

    #[test]
    fn local_resolution_is_the_coarser_of_the_sample_and_its_neighbours() {
        let mut resolution = vec![Some(1.0); 100];
        resolution[50] = Some(8.0);
        // A sample in a wide bucket is held to its own width.
        assert_eq!(cusum::local_resolution(&resolution, 50, None), Some(8.0));
        // A sample in a narrow bucket among wide ones is held to theirs.
        let mut wide = vec![Some(8.0); 100];
        wide[50] = Some(1.0);
        assert_eq!(cusum::local_resolution(&wide, 50, None), Some(8.0));
        // The median, not the widest: one wide neighbour does not set it.
        assert_eq!(cusum::local_resolution(&resolution, 49, None), Some(1.0));
        // Only the sample's own side of a split counts.
        let mut halves = vec![Some(1.0); 50];
        halves.extend(vec![Some(8.0); 50]);
        assert_eq!(cusum::local_resolution(&halves, 49, Some(50)), Some(1.0));
        assert_eq!(cusum::local_resolution(&halves, 49, None), Some(8.0));
        // No resolution for the sample, or none at all, is no floor.
        assert_eq!(cusum::local_resolution(&[], 5, None), None);
        resolution[10] = None;
        assert_eq!(cusum::local_resolution(&resolution, 10, None), None);
    }

    #[test]
    fn a_constant_plateau_after_a_step_is_not_listed_as_point_outliers() {
        // Measured against the plateau, its samples do not deviate at all.
        let mut values = vec![0.0; 300];
        for index in [30, 90, 150, 200] {
            values[index] = 1.0;
        }
        for value in &mut values[250..] {
            *value = 1000.0;
        }
        let result = analyze_samples(values);
        assert!(
            result.anomalies.iter().all(|a| a.severity_score > 0.0),
            "{:?}",
            result.anomalies
        );
        assert!(
            point_outliers(&result).iter().all(|a| a.index <= 250),
            "{:?}",
            result.anomalies
        );
    }

    #[test]
    fn a_plateau_off_by_rounding_is_not_listed_as_point_outliers() {
        // The trimmed mean of a plateau of 0.3 differs from 0.3 in the last
        // bits; that residue is not a deviation.
        let mut values = vec![0.0; 300];
        for index in [30, 90, 150, 200] {
            values[index] = 0.001;
        }
        for value in &mut values[250..] {
            *value = 0.3;
        }
        assert!(
            (251..300).any(|i| cusum::local_deviation(&values, i, Some(250)) > 0.0),
            "no residue to test"
        );
        let result = analyze_samples(values);
        assert!(
            point_outliers(&result).iter().all(|a| a.index <= 250),
            "{:?}",
            result.anomalies
        );
    }

    /// `hopping_quantile`'s series as the bucket ends of a histogram of
    /// grouping power 7, whose buckets are 512 wide near 110000: each of its
    /// adjacent buckets becomes the next of these.
    fn hopping_bucket_ends() -> Vec<u64> {
        let (values, _) = hopping_quantile(None);
        let low = values.iter().copied().fold(f64::INFINITY, f64::min);
        let (_, width) = h2_bucket(low);
        values
            .iter()
            .map(|v| 110_591 + 512 * ((v - low) / (width + 1.0)).round() as u64)
            .collect()
    }

    #[test]
    fn a_histogram_quantile_query_is_held_to_its_buckets() {
        use ::rez::fixtures::{
            gauge, map, snap_gauge_histogram, write_dendro, Finish, Source, ANCHOR,
        };
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("hops.dendro");
        // One recording holding the same series twice: as a histogram whose
        // p99 is each tick's one observation, and as a gauge of the bucket
        // end that p99 reports.
        let rows = hopping_bucket_ends()
            .into_iter()
            .enumerate()
            .map(|(i, end)| {
                let ts = ANCHOR + i as u64 * 1_000_000_000;
                let mut snapshot = snap_gauge_histogram(ts, "lat", "a", end);
                let metriken_exposition::Snapshot::V2(v2) = &mut snapshot else {
                    unreachable!()
                };
                v2.gauges.push(gauge("lat_gauge", "a", end as i64, None));
                (snapshot, ts)
            })
            .collect();
        let source = Source {
            labels: map(&[("source", "rezolus")]),
            metadata: map(&[]),
            rows,
        };
        write_dendro(&path, &[source], None, Finish::Finalized);
        let readers = crate::rez_reader::RezReader::open_recordings(
            &path,
            metriken_storage::BufferPool::new(8 << 20),
        )
        .unwrap();
        let reader = &readers[0].1;
        let gauge = detect_anomalies(reader, "sum(lat_gauge)").unwrap();
        // The gauge has no resolution, so its hops are point outliers; the
        // quantile's are one or two of its buckets, in each spelling.
        assert!(!point_outliers(&gauge).is_empty());
        for query in [
            "histogram_quantile(0.99, lat)",
            "histogram_quantiles([0.99], lat)",
            "histogram_percentiles([0.99], lat)",
        ] {
            let quantile = detect_anomalies(reader, query).unwrap();
            assert_eq!(gauge.values, quantile.values, "{query}");
            assert!(
                point_outliers(&quantile).is_empty(),
                "{query}: {:?}",
                point_outliers(&quantile)
            );
        }
    }

    /// The `le` bounds, in nanoseconds, of the histograms
    /// `scraped_histograms` writes.
    const LE_BOUNDS_NS: [u64; 8] = [
        50_000_000,
        75_000_000,
        100_000_000,
        150_000_000,
        200_000_000,
        300_000_000,
        400_000_000,
        500_000_000,
    ];

    /// The ticks `scraped_histograms` records. Each adds eleven
    /// observations: six at one of 75 ms or 100 ms and four at the other, so
    /// the median takes the first, and one more on a bound from 150 ms up, so
    /// the tail reaches every bound. When `hops`, the median is at 100 ms for
    /// runs of three to six ticks at four places, else always at 75 ms; at
    /// `spike`, all eleven land on 500 ms.
    fn le_ticks(hops: bool, spike: Option<usize>) -> impl Fn(usize) -> Vec<(u64, u64)> {
        move |i| {
            let high = hops
                && [40..44, 97..100, 180..186, 240..245]
                    .iter()
                    .any(|run| run.contains(&i));
            if Some(i) == spike {
                vec![(LE_BOUNDS_NS[7], 11)]
            } else {
                vec![
                    (LE_BOUNDS_NS[1], if high { 4 } else { 6 }),
                    (LE_BOUNDS_NS[2], if high { 6 } else { 4 }),
                    (LE_BOUNDS_NS[3 + i % 5], 1),
                ]
            }
        }
    }

    /// A recording holding, as the recorder converts a Prometheus
    /// histogram, two histograms with the observations of `le_ticks(hops,
    /// spike)`: `scraped`, with the `scraped_count` and `scraped_sum`
    /// counters the exposition format carries beside it, and `streamed`,
    /// the same counts without them. The quantile's first point is the
    /// second tick's, the first difference of the counts.
    fn scraped_histograms(
        path: &std::path::Path,
        hops: bool,
        spike: Option<usize>,
    ) -> Vec<(BTreeMap<String, String>, crate::rez_reader::RezReader)> {
        scraped_recording(
            path,
            &["scraped_count", "scraped_sum"],
            le_ticks(hops, spike),
        )
    }

    /// A recording of 300 ticks a second apart holding two histograms, as
    /// the recorder converts a Prometheus histogram, each adding the
    /// observations `tick(i)` lists as `(value, count)` at tick `i`:
    /// `scraped` and `streamed`. Of the counters `scraped_count` (the
    /// observations so far) and `scraped_sum` (their sum in ms), it records
    /// those named in `counters`.
    fn scraped_recording(
        path: &std::path::Path,
        counters: &[&str],
        tick: impl Fn(usize) -> Vec<(u64, u64)>,
    ) -> Vec<(BTreeMap<String, String>, crate::rez_reader::RezReader)> {
        use ::rez::fixtures::{counter, map, snap, write_dendro, Finish, Source, ANCHOR};
        let metadata = |name: &str| -> HashMap<String, String> {
            [
                ("metric", name),
                ("sampler", "prometheus"),
                ("grouping_power", "7"),
                ("max_value_power", "64"),
            ]
            .into_iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
        };
        let mut cumulative = ::histogram::Histogram::new(7, 64).unwrap();
        let (mut count, mut sum) = (0u64, 0u64);
        let rows = (0..300)
            .map(|i| {
                let ts = ANCHOR + i as u64 * 1_000_000_000;
                let window = Some(::rez::window::Window::new(ts - 50_000_000, ts));
                for (bound, n) in tick(i) {
                    cumulative.add(bound, n).unwrap();
                    count += n;
                    sum += bound / 1_000_000 * n;
                }
                let mut snapshot = snap(
                    ts,
                    [("scraped_count", count), ("scraped_sum", sum)]
                        .into_iter()
                        .filter(|(name, _)| counters.contains(name))
                        .map(|(name, value)| counter(name, "prometheus", value, window))
                        .collect(),
                    Vec::new(),
                );
                let metriken_exposition::Snapshot::V2(v2) = &mut snapshot else {
                    unreachable!()
                };
                for name in ["scraped", "streamed"] {
                    v2.histograms.push(
                        metriken_exposition::Histogram::new(
                            name.to_string(),
                            cumulative.clone(),
                            metadata(name),
                        )
                        .with_window(window),
                    );
                }
                (snapshot, ts)
            })
            .collect();
        let source = Source {
            labels: map(&[("source", "vllm")]),
            metadata: map(&[]),
            rows,
        };
        write_dendro(path, &[source], None, Finish::Finalized);
        crate::rez_reader::RezReader::open_recordings(
            path,
            metriken_storage::BufferPool::new(8 << 20),
        )
        .unwrap()
    }

    #[test]
    fn hops_between_scraped_bounds_are_not_point_outliers() {
        let dir = tempfile::tempdir().unwrap();
        let readers = scraped_histograms(&dir.path().join("hops.dendro"), true, None);
        let reader = &readers[0].1;
        // Without the exposition's companions the band, the recorder's 1%
        // bucket, is all there is, and the hops between 75 ms and 100 ms are
        // many of its widths.
        let streamed = detect_anomalies(reader, "histogram_quantile(0.5, streamed)").unwrap();
        assert!(
            !point_outliers(&streamed).is_empty(),
            "{}",
            format_anomaly_detection_result(&streamed)
        );
        for query in [
            "histogram_quantile(0.5, scraped)",
            "histogram_quantiles([0.5], scraped{source=\"vllm\"})",
            "histogram_percentiles([0.5], scraped)",
        ] {
            let scraped = detect_anomalies(reader, query).unwrap();
            assert_eq!(streamed.values, scraped.values, "{query}");
            let mut distinct = scraped.values.clone();
            distinct.sort_by(f64::total_cmp);
            distinct.dedup();
            assert_eq!(distinct.len(), 2, "{query}: {distinct:?}");
            assert!(
                point_outliers(&scraped).is_empty(),
                "{query}: {:?}",
                point_outliers(&scraped)
            );
        }
    }

    #[test]
    fn a_spike_across_scraped_bounds_is_reported() {
        let at = (::rez::fixtures::ANCHOR / 1_000_000_000 + 150) as f64;
        let dir = tempfile::tempdir().unwrap();
        for hops in [true, false] {
            let path = dir.path().join(format!("spike-{hops}.dendro"));
            let readers = scraped_histograms(&path, hops, Some(150));
            let result =
                detect_anomalies(&readers[0].1, "histogram_quantile(0.5, scraped)").unwrap();
            let mut distinct = result.values.clone();
            distinct.sort_by(f64::total_cmp);
            distinct.dedup();
            // Without the hops the median takes two values, 75 ms and the
            // spike's 500 ms: the gap between them is the spike, not a bucket.
            assert_eq!(distinct.len(), if hops { 3 } else { 2 }, "{distinct:?}");
            assert!(
                point_outliers(&result).iter().any(|a| a.timestamp == at),
                "hops {hops}: {:?}",
                result.anomalies
            );
            assert!(
                point_outliers(&result).iter().all(|a| a.timestamp == at),
                "hops {hops}: {:?}",
                result.anomalies
            );
        }
    }

    #[test]
    fn a_scraped_histogram_is_found_by_its_selector() {
        for (query, selector) in [
            ("histogram_quantile(0.5, lat)", Some(("lat", "lat"))),
            (
                "histogram_quantile (0.9, lat{a=\"x,y\", b=~\"(c)\"})",
                Some(("lat", "lat{a=\"x,y\", b=~\"(c)\"}")),
            ),
            (
                "histogram_quantiles([0.5, 0.99], lat, 10s)",
                Some(("lat", "lat")),
            ),
            (
                "histogram_percentiles([0.5], ns:lat)",
                Some(("ns:lat", "ns:lat")),
            ),
            // Anything but a plain selector as the histogram argument, or the
            // quantile inside another expression, has no histogram to read.
            ("histogram_quantile(0.5, rate(lat[1m]))", None),
            ("sum(histogram_quantile(0.5, lat))", None),
            ("histogram_quantile(0.5, lat) * 2", None),
            ("histogram_quantile(0.5)", None),
            ("histogram_mean(lat)", None),
            ("sum(irate(lat_count[1m]))", None),
        ] {
            assert_eq!(quantile_histogram_selector(query), selector, "{query}");
        }
    }

    #[test]
    fn a_rung_is_the_count_of_occupied_buckets_below_the_band() {
        let occupied = [127.0, 1023.0, 4095.0];
        // A bucket that holds one value has a band of width 0.
        assert_eq!(rung(&occupied, 127.0), 0.0);
        assert_eq!(rung(&occupied, 1023.0), 1.0);
        assert_eq!(rung(&occupied, 4095.0), 2.0);
        // A value whose bucket was never occupied sits above those below it.
        assert_eq!(rung(&occupied, 2047.0), 2.0);
        assert_eq!(rung(&[], 2047.0), 0.0);
    }

    #[test]
    fn a_histogram_with_one_of_the_two_counters_is_not_taken_for_scraped() {
        let dir = tempfile::tempdir().unwrap();
        for counters in [["scraped_count"], ["scraped_sum"]] {
            let path = dir.path().join(format!("{}.dendro", counters[0]));
            let readers = scraped_recording(&path, &counters, le_ticks(true, None));
            let result =
                detect_anomalies(&readers[0].1, "histogram_quantile(0.5, scraped)").unwrap();
            // Its quantile keeps the floor of bucket widths, which the hops
            // between 75 ms and 100 ms pass.
            assert!(
                !point_outliers(&result).is_empty(),
                "{counters:?}: {}",
                format_anomaly_detection_result(&result)
            );
        }
    }

    #[test]
    fn a_burst_on_a_histogram_of_three_scraped_bounds_is_reported() {
        // The observations reach three bounds in the whole recording: the
        // median is at 50 ms, with 75 ms occupied too, but for a burst of
        // seven ticks when all land on 500 ms, two rungs above.
        const BURST: std::ops::Range<usize> = 135..142;
        let tick = |i: usize| {
            if BURST.contains(&i) {
                vec![(LE_BOUNDS_NS[7], 10)]
            } else {
                vec![(LE_BOUNDS_NS[0], 6), (LE_BOUNDS_NS[1], 4)]
            }
        };
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("burst.dendro");
        let readers = scraped_recording(&path, &["scraped_count", "scraped_sum"], tick);
        let result = detect_anomalies(&readers[0].1, "histogram_quantile(0.5, scraped)").unwrap();
        let mut distinct = result.values.clone();
        distinct.sort_by(f64::total_cmp);
        distinct.dedup();
        assert_eq!(distinct.len(), 2, "{distinct:?}");
        let anchor = ::rez::fixtures::ANCHOR / 1_000_000_000;
        let in_burst = |a: &&Anomaly| BURST.contains(&((a.timestamp - anchor as f64) as usize));
        let listed = point_outliers(&result);
        assert!(
            listed.iter().any(in_burst),
            "{}",
            format_anomaly_detection_result(&result)
        );
        assert!(listed.iter().all(in_burst), "{listed:?}");
    }

    /// The point outliers of the median of `scraped_recording(tick)`, with
    /// the `_count` and `_sum` counters, as offsets from its first tick; and
    /// the distinct values the median takes.
    fn scraped_median_outliers(
        name: &str,
        tick: impl Fn(usize) -> Vec<(u64, u64)>,
    ) -> (Vec<usize>, Vec<f64>) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(format!("{name}.dendro"));
        let readers = scraped_recording(&path, &["scraped_count", "scraped_sum"], tick);
        let result = detect_anomalies(&readers[0].1, "histogram_quantile(0.5, scraped)").unwrap();
        assert!(
            result.le_bounds_reached.is_some(),
            "{}",
            format_anomaly_detection_result(&result)
        );
        let anchor = (::rez::fixtures::ANCHOR / 1_000_000_000) as f64;
        let listed = point_outliers(&result)
            .iter()
            .map(|a| (a.timestamp - anchor) as usize)
            .collect();
        let mut distinct = result.values.clone();
        distinct.sort_by(f64::total_cmp);
        distinct.dedup();
        (listed, distinct)
    }

    #[test]
    fn a_spike_one_reached_bound_up_is_reported_by_its_size() {
        // A median at 32, with 16 reached below it, and single ticks where
        // every observation lands on 8192, with no bound reached between:
        // the spikes are one rung up, and 258 times the median.
        const SPIKES: [usize; 3] = [100, 160, 220];
        let (listed, distinct) = scraped_median_outliers("one-rung-spike", |i| {
            if SPIKES.contains(&i) {
                vec![(8192, 10)]
            } else {
                vec![(16, 4), (32, 6)]
            }
        });
        assert_eq!(distinct.len(), 2, "{distinct:?}");
        for spike in SPIKES {
            assert!(listed.contains(&spike), "{spike}: {listed:?}");
        }
        assert!(listed.iter().all(|i| SPIKES.contains(i)), "{listed:?}");
    }

    #[test]
    fn a_spike_beside_a_sample_on_the_middle_bound_is_reported() {
        // A median at 500 that hops to the next bound, 1000, every third
        // tick and on the tick before the spike, which reaches 10000, the
        // bound above. Against neighbours a third of which are on the middle
        // rung, the spike is less than 2 rungs up, but 16 times their level.
        const SPIKE: usize = 150;
        let (listed, distinct) = scraped_median_outliers("middle-bound", |i| {
            if i == SPIKE {
                vec![(10_000, 10)]
            } else if i % 3 == 0 || i == SPIKE - 1 {
                vec![(500, 4), (1000, 6)]
            } else {
                vec![(500, 6), (1000, 4)]
            }
        });
        assert_eq!(distinct.len(), 3, "{distinct:?}");
        assert_eq!(listed, vec![SPIKE]);
    }

    #[test]
    fn hops_across_a_wide_gap_between_bounds_are_not_point_outliers() {
        // A median at 1 that hops to 8, the next bound, for runs of three to
        // six ticks: one rung, 8 times the level, short of the factor.
        let (listed, distinct) = scraped_median_outliers("wide-gap", |i| {
            let high = [40..44, 97..100, 180..186, 240..245]
                .iter()
                .any(|run| run.contains(&i));
            vec![(1, if high { 4 } else { 6 }), (8, if high { 6 } else { 4 })]
        });
        assert_eq!(distinct, vec![1.0, 8.0]);
        assert!(listed.is_empty(), "{listed:?}");
    }

    #[test]
    fn a_drop_one_reached_bound_down_is_not_a_point_outlier() {
        // The spike of `a_spike_one_reached_bound_up_is_reported_by_its_size`
        // upside down: a median at 8192 (16 reached below it) that falls to
        // 32 for single ticks. The size test is upward only, and the drop is
        // one rung, so it is not listed.
        const DROPS: [usize; 3] = [100, 160, 220];
        let (listed, distinct) = scraped_median_outliers("one-rung-drop", |i| {
            if DROPS.contains(&i) {
                vec![(32, 10)]
            } else {
                vec![(16, 4), (8192, 6)]
            }
        });
        assert_eq!(distinct.len(), 2, "{distinct:?}");
        assert!(listed.is_empty(), "{listed:?}");
    }

    #[test]
    fn a_query_of_two_quantiles_has_no_ladder() {
        // Two quantiles are two series, which the analysis sums: no one
        // histogram's ladder describes the sum, so the scraped histogram is
        // judged as the streamed one is.
        let dir = tempfile::tempdir().unwrap();
        let readers = scraped_histograms(&dir.path().join("two.dendro"), true, Some(150));
        let reader = &readers[0].1;
        let judged = |name: &str| {
            let query = format!("histogram_quantiles([0.5, 0.99], {name})");
            let result = detect_anomalies(reader, &query).unwrap();
            let listed: Vec<(f64, String)> = result
                .anomalies
                .iter()
                .map(|a| (a.timestamp, format!("{:?}", a.anomaly_type)))
                .collect();
            (result.le_bounds_reached, listed)
        };
        let (scraped_ladder, scraped) = judged("scraped");
        let (_, streamed) = judged("streamed");
        assert_eq!(scraped_ladder, None);
        assert_eq!(scraped, streamed);
    }

    #[test]
    fn the_size_test_is_upward_and_against_the_floor() {
        let ladder = {
            let mut ladder = vec![0.0; 100];
            ladder[50] = 1.0;
            ladder
        };
        let mut raw = vec![1000.0; 100];
        raw[50] = 10_000.0;
        assert!(stands_out(
            &raw,
            (&[], &ladder, &ladder_medians(&raw, &[])),
            50,
            None
        ));
        raw[50] = 9_000.0;
        assert!(!stands_out(
            &raw,
            (&[], &ladder, &ladder_medians(&raw, &[])),
            50,
            None
        ));
        // The floor is the neighbourhood's 20th percentile: a burst of
        // neighbours as high as the sample does not raise it, up to 32 of
        // the 40 here, the sample included.
        for burst in [3usize, 32] {
            let mut raw = vec![1000.0; 100];
            raw[50 - burst / 2..50 + burst.div_ceil(2)].fill(10_000.0);
            assert!(
                stands_out(&raw, (&[], &ladder, &ladder_medians(&raw, &[])), 50, None),
                "{burst}"
            );
        }
        let mut raw = vec![1000.0; 100];
        raw[34..67].fill(10_000.0);
        assert!(!stands_out(
            &raw,
            (&[], &ladder, &ladder_medians(&raw, &[])),
            50,
            None
        ));
        // At the start of the series the neighbourhood is one-sided, 20
        // samples, and the floor holds for a burst of up to 16.
        for (burst, expected) in [(16, true), (17, false)] {
            let mut raw = vec![1000.0; 100];
            raw[..burst].fill(10_000.0);
            let ladder: Vec<f64> = raw.iter().map(|&v| (v > 1000.0) as u8 as f64).collect();
            assert_eq!(
                stands_out(&raw, (&[], &ladder, &ladder_medians(&raw, &[])), 0, None),
                expected,
                "{burst}"
            );
        }
        // Downward, a tenth of the level is not enough.
        let mut raw = vec![10_000.0; 100];
        raw[50] = 100.0;
        assert!(!stands_out(
            &raw,
            (&[], &ladder, &ladder_medians(&raw, &[])),
            50,
            None
        ));
        // A floor of 0 is no level to be a multiple of: a rise from it one
        // rung up is not listed by its size.
        let mut raw = vec![0.0; 100];
        raw[50] = 8192.0;
        assert!(!stands_out(
            &raw,
            (&[], &ladder, &ladder_medians(&raw, &[])),
            50,
            None
        ));
    }

    #[test]
    fn the_size_test_takes_the_20th_percentile() {
        // 32 of the sample's 40 neighbours are a burst at 10_000 and 8 are
        // at the level of 1000; the sample itself is 20_000, a rung above
        // the burst. The 20th percentile of the neighbourhood is the burst,
        // which the sample is not 10 times; a lower percentile would be the
        // level, which it is 20 times.
        let mut raw = vec![1000.0; 100];
        raw[34..67].fill(10_000.0);
        raw[50] = 20_000.0;
        let ladder: Vec<f64> = raw
            .iter()
            .map(|&v| match v {
                1000.0 => 0.0,
                10_000.0 => 1.0,
                _ => 2.0,
            })
            .collect();
        assert!(!stands_out(
            &raw,
            (&[], &ladder, &ladder_medians(&raw, &[])),
            50,
            None
        ));
        // With one more neighbour at the level the floor is the level.
        raw[34] = 1000.0;
        assert!(stands_out(
            &raw,
            (&[], &ladder, &ladder_medians(&raw, &[])),
            50,
            None
        ));
    }

    /// The point outliers listed on the median of a `scraped` histogram,
    /// recorded with both counters, whose observations at tick `i` all land
    /// on 10_000 when `high(i)` and on 500 otherwise, by tick.
    fn listed_on_two_levels(name: &str, high: impl Fn(usize) -> bool) -> Vec<usize> {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(format!("{name}.dendro"));
        let readers = scraped_recording(&path, &["scraped_count", "scraped_sum"], |i| {
            vec![(if high(i) { 10_000 } else { 500 }, 10)]
        });
        let result = detect_anomalies(&readers[0].1, "histogram_quantile(0.5, scraped)").unwrap();
        assert_eq!(result.le_bounds_reached, Some(2), "{name}");
        let anchor = (::rez::fixtures::ANCHOR / 1_000_000_000) as f64;
        point_outliers(&result)
            .iter()
            .map(|a| (a.timestamp - anchor) as usize)
            .collect()
    }

    #[test]
    fn samples_at_the_level_beside_a_dip_are_not_point_outliers() {
        // A dip of 9 samples to a twentieth of the level fills a fifth of
        // the 40 neighbours of each sample beside it, which puts their floor
        // at the dip: each is 20 times that floor, but not above the median
        // of the series.
        let listed = listed_on_two_levels("dip", |i| !(140..149).contains(&i));
        assert!(listed.iter().all(|i| (140..149).contains(i)), "{listed:?}");
    }

    #[test]
    fn samples_at_the_level_beside_a_longer_dip_are_not_point_outliers() {
        // A dip of 12 or 16 samples gets TrendChanges a few samples from its
        // edges, and the stretch between them holds the dip and some samples
        // at the level. Each cut is moved to the dip's edge before the
        // stretch's median is taken, so that median is the dip's and those
        // samples are not above the lower of the two medians.
        for dip in [140..152, 140..156] {
            let listed = listed_on_two_levels("long-dip", |i| !dip.contains(&i));
            assert!(
                listed.iter().all(|i| dip.contains(i)),
                "{dip:?}: {listed:?}"
            );
        }
    }

    #[test]
    fn a_load_after_a_short_idle_start_lists_no_load_sample() {
        // Idle at 500 for the first 14 ticks, then a load at 10_000. The
        // TrendChange at the load lies inside it; moved to the step, it
        // leaves the load's first samples in the load's stretch.
        let listed = listed_on_two_levels("short-idle", |i| i >= 14);
        assert!(listed.is_empty(), "{listed:?}");
    }

    #[test]
    fn a_repeating_dip_lists_no_sample_at_the_level() {
        // Three samples at the level, then one at a twentieth of it.
        let listed = listed_on_two_levels("repeating", |i| i % 4 != 3);
        assert!(listed.iter().all(|i| i % 4 == 3), "{listed:?}");
    }

    #[test]
    fn a_spike_while_idle_before_a_longer_load_is_a_point_outlier() {
        // Idle at 500 with single ticks at 10_000, then a load at 10_000
        // from tick 120 of 300. The load sets the whole series' median at
        // its level, which the spikes do not exceed; the idle stretch's
        // median, before the TrendChange at the load, is 500.
        const SPIKES: [usize; 3] = [30, 60, 90];
        let listed = listed_on_two_levels("idle-then-load", |i| i >= 120 || SPIKES.contains(&i));
        for spike in SPIKES {
            assert!(listed.contains(&spike), "{spike}: {listed:?}");
        }
    }

    #[test]
    fn a_spike_below_a_longer_load_is_a_point_outlier() {
        // Idle at 32 (16 reached below it), single ticks at 1000, then a
        // load at 10_000 from tick 120 of 300. Each spike is one reached
        // bound up and 31 times the idle level, but below the load, which
        // is the whole series' median.
        const SPIKES: [usize; 3] = [30, 60, 90];
        let (listed, distinct) = scraped_median_outliers("spike-below-load", |i| {
            if i >= 120 {
                vec![(10_000, 10)]
            } else if SPIKES.contains(&i) {
                vec![(1000, 10)]
            } else {
                vec![(16, 4), (32, 6)]
            }
        });
        assert_eq!(distinct.len(), 3, "{distinct:?}");
        for spike in SPIKES {
            assert!(listed.contains(&spike), "{spike}: {listed:?}");
        }
    }

    #[test]
    fn samples_making_up_half_the_series_pass_only_by_rungs() {
        // Single samples at 10 times the level, one rung up, each with a
        // floor at the level: one in three is above the median, one in two
        // is not.
        for (every, expected) in [(3usize, true), (2, false)] {
            let raw: Vec<f64> = (0..100)
                .map(|i| if i % every == 0 { 10_000.0 } else { 1000.0 })
                .collect();
            let ladder: Vec<f64> = raw.iter().map(|&v| (v > 1000.0) as u8 as f64).collect();
            assert_eq!(
                stands_out(&raw, (&[], &ladder, &ladder_medians(&raw, &[])), 48, None),
                expected,
                "{every}"
            );
        }
    }

    #[test]
    fn ladder_medians_take_the_lower_of_the_series_and_the_stretch() {
        let mut raw = vec![500.0; 120];
        raw.extend(vec![10_000.0; 180]);
        let medians = ladder_medians(&raw, &[120]);
        assert!(medians[..120].iter().all(|&m| m == 500.0));
        assert!(medians[120..].iter().all(|&m| m == 10_000.0));
        // With no TrendChange it is the whole series' median throughout.
        assert!(ladder_medians(&raw, &[]).iter().all(|&m| m == 10_000.0));
        // A change away from the step is moved to it first.
        for change in [110, 130, 200] {
            let medians = ladder_medians(&raw, &[change]);
            assert!(medians[..120].iter().all(|&m| m == 500.0), "{change}");
            assert!(medians[120..].iter().all(|&m| m == 10_000.0), "{change}");
        }
        // A stretch whose median is above the whole series' takes the
        // whole series'.
        let mut raw = vec![10_000.0; 120];
        raw.extend(vec![500.0; 180]);
        let medians = ladder_medians(&raw, &[120]);
        assert!(medians.iter().all(|&m| m == 500.0));
    }

    /// A median at 32, with 16 reached below it, and bursts where every
    /// observation lands on 8192, one rung up and 256 times the level: the
    /// burst samples the quantile of the `scraped` histogram lists as point
    /// outliers are those the `streamed` one lists, judged by bucket widths
    /// alone, which every sample of such a burst passes; and it lists
    /// nothing outside them.
    fn assert_bursts_listed(name: &str, bursts: &[(usize, usize)]) {
        let in_burst = |i: &usize| bursts.iter().any(|&(start, end)| (start..end).contains(i));
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(format!("{name}.dendro"));
        let readers = scraped_recording(&path, &["scraped_count", "scraped_sum"], |i| {
            if in_burst(&i) {
                vec![(8192, 10)]
            } else {
                vec![(16, 4), (32, 6)]
            }
        });
        let anchor = (::rez::fixtures::ANCHOR / 1_000_000_000) as f64;
        let listed = |histogram: &str| {
            let query = format!("histogram_quantile(0.5, {histogram})");
            let result = detect_anomalies(&readers[0].1, &query).unwrap();
            let listed: Vec<usize> = point_outliers(&result)
                .iter()
                .map(|a| (a.timestamp - anchor) as usize)
                .collect();
            (result.le_bounds_reached, listed)
        };
        let (reached, scraped) = listed("scraped");
        let (_, streamed) = listed("streamed");
        assert_eq!(reached, Some(3), "{name}");
        let streamed_in_burst: Vec<usize> = streamed.into_iter().filter(in_burst).collect();
        assert!(!streamed_in_burst.is_empty(), "{name}");
        assert_eq!(scraped, streamed_in_burst, "{name}");
    }

    #[test]
    fn a_burst_one_reached_bound_up_at_the_start_is_reported() {
        // The median's first point is the second tick's.
        assert_bursts_listed("start", &[(1, 11)]);
    }

    #[test]
    fn a_burst_one_reached_bound_up_in_the_middle_is_reported() {
        assert_bursts_listed("middle", &[(140, 155)]);
    }

    #[test]
    fn two_close_bursts_one_reached_bound_up_are_reported() {
        assert_bursts_listed("two", &[(100, 106), (110, 116)]);
    }

    #[test]
    fn the_ladder_floor_is_two_rungs() {
        let mut raw = vec![1000.0; 100];
        raw[50] = 5000.0;
        let mut ladder = vec![0.0; 100];
        ladder[50] = 2.0;
        assert!(stands_out(
            &raw,
            (&[], &ladder, &ladder_medians(&raw, &[])),
            50,
            None
        ));
        ladder[50] = 1.0;
        assert!(!stands_out(
            &raw,
            (&[], &ladder, &ladder_medians(&raw, &[])),
            50,
            None
        ));
        // Against neighbours that hop between two rungs, a sample on the
        // upper one is less than a rung from them.
        let ladder: Vec<f64> = (0..100).map(|i| (i % 2) as f64).collect();
        assert!(!stands_out(
            &raw,
            (&[], &ladder, &ladder_medians(&raw, &[])),
            51,
            None
        ));
        // The ladder decides alone: a deviation of many bucket widths does
        // not make a sample on an adjacent rung stand out.
        let resolution = vec![Some(1.0); 100];
        assert!(!stands_out(
            &raw,
            (&resolution, &ladder, &ladder_medians(&raw, &[])),
            51,
            None
        ));
    }

    #[test]
    fn the_ladder_stays_with_its_value_when_infinities_are_left_out() {
        // A median at 75 ms that hops to the adjacent bound, 100 ms, for
        // runs of six finite samples, with a +Inf point, above all eight
        // bounds, after every nine finite ones. Each run holds a finite
        // sample whose position among the finite ones is a +Inf point's
        // among all, so a ladder left unfiltered puts it eight rungs up.
        let finite = (0..270).map(|j| {
            let high = [45..51, 95..101, 175..181, 235..241]
                .iter()
                .any(|run| run.contains(&j));
            if high {
                (100e6, 1.0)
            } else {
                (75e6, 0.0)
            }
        });
        let (values, ladder): (Vec<f64>, Vec<f64>) = finite
            .enumerate()
            .flat_map(|(j, point)| {
                std::iter::once(point).chain((j % 9 == 8).then_some((f64::INFINITY, 8.0)))
            })
            .unzip();
        let timestamps = (0..values.len()).map(|i| i as f64).collect();
        let quantization = Quantization {
            ladder,
            bounds_reached: 9,
            ..Quantization::default()
        };
        let result = analyze("test", timestamps, values, quantization, 1.0).unwrap();
        assert_eq!(result.infinite_points, 30);
        assert!(
            point_outliers(&result).is_empty(),
            "{:?}",
            point_outliers(&result)
        );
    }

    #[test]
    fn resolution_stays_with_its_value_when_infinities_are_left_out() {
        // +Inf points (past the highest bucket) have no finite width; the
        // widths of the finite points must follow them out of the series.
        let (hops, widths) = hopping_quantile(None);
        let mut values = vec![f64::INFINITY; 60];
        values.extend(hops);
        let mut resolution = vec![None; 60];
        resolution.extend(widths);
        let result = analyze_with_resolution(values, resolution);
        assert_eq!(result.infinite_points, 60);
        assert!(
            point_outliers(&result).is_empty(),
            "{:?}",
            point_outliers(&result)
        );
    }

    #[test]
    fn only_histogram_quantile_bands_are_a_resolution() {
        for query in [
            "histogram_quantile(0.99, lat)",
            "histogram_quantiles([0.5, 0.99], lat)",
            "histogram_percentiles([0.99], lat)",
        ] {
            assert!(reports_quantile_buckets(query), "{query}");
        }
        // Whitespace before the parenthesis is allowed.
        assert!(reports_quantile_buckets("histogram_quantile (0.9, lat)"));
        for query in [
            "sum(irate(cpu_cycles[1m]))",
            "rate(lat_count[1m])",
            "x",
            // A metric or label that contains a function's name.
            "my_histogram_quantile_total",
            "sum(histogram_quantiles_seen)",
            "irate(x{fn=\"histogram_quantile\"}[1m])",
            "irate(histogram_percentiles:rate[1m])",
        ] {
            assert!(!reports_quantile_buckets(query), "{query}");
        }
    }

    #[test]
    fn one_huge_sample_does_not_hide_other_outliers_as_rounding() {
        let noise = seeded_noise(0x60);
        let mut values: Vec<f64> = (0..300).map(|i| 1e6 * (1.0 + 0.01 * noise[i])).collect();
        values[60] = 2_f64.powi(64);
        values[200] *= 100.0;
        let result = analyze_samples(values);
        let listed: Vec<usize> = point_outliers(&result).iter().map(|a| a.index).collect();
        assert!(listed.contains(&60), "{:?}", result.anomalies);
        assert!(listed.contains(&200), "{:?}", result.anomalies);
    }

    /// The analyses of `values`, with `outlier` as the only MAD outlier and
    /// a cliff at it, so that it passes the confidence gate in
    /// `identify_anomalies`.
    fn one_outlier(values: Vec<f64>, outlier: usize) -> AnomalyDetectionResult {
        let mut result = analyze_samples(values);
        result.mad_analysis.outliers = vec![outlier];
        result.cusum_analysis.cliffs = vec![CliffPoint {
            index: outlier,
            magnitude: 1.0,
            direction: ChangeDirection::Increase,
        }];
        result
    }

    fn identify_with(result: &AnomalyDetectionResult, resolution: &[Option<f64>]) -> Vec<Anomaly> {
        identify_anomalies(
            &result.timestamps,
            Samples {
                analysed: &result.values,
                raw: &result.values,
                resolution,
                ladder: &[],
                smoothing_window: 1,
            },
            &result.mad_analysis,
            &result.cusum_analysis,
            &result.allan_analysis,
            &result.hadamard_analysis,
            &result.modified_allan_analysis,
        )
    }

    #[test]
    fn a_sample_before_a_trend_change_is_held_to_its_own_sides_buckets() {
        // Buckets 10 wide before a step at 150, 80 wide after it. The sample
        // just before the step is 10 of its own buckets above its side, but
        // not 3 of the buckets after the step, which half its neighbourhood
        // would be in without the split.
        let mut values = vec![1000.0; 150];
        values.extend(vec![100_000.0; 150]);
        values[149] = 1100.0;
        let resolution: Vec<Option<f64>> = (0..300)
            .map(|i| Some(if i < 150 { 10.0 } else { 80.0 }))
            .collect();
        let mut result = one_outlier(values, 149);
        result.cusum_analysis.trend_changes = vec![cusum::TrendChangePoint {
            index: 150,
            severity_score: 5.0,
        }];
        let anomalies = identify_with(&result, &resolution);
        assert!(
            anomalies.iter().any(|a| a.index == 149
                && matches!(
                    a.anomaly_type,
                    AnomalyType::PointOutlier | AnomalyType::Combined
                )),
            "{anomalies:?}"
        );
    }

    #[test]
    fn a_shift_within_the_buckets_is_held_to_the_level_shift_floor() {
        // A step of 100 on buckets 80 wide: at the step the sample is a MAD
        // outlier and a CUSUM shift, but only 50 from its neighbourhood, so
        // it is not a point; it is still a LevelShift.
        let mut values = vec![1000.0; 150];
        values.extend(vec![1100.0; 150]);
        let resolution = vec![Some(80.0); 300];
        let mut result = one_outlier(values, 150);
        result.cusum_analysis.trend_changes.clear();
        result.cusum_analysis.change_points = vec![150];
        result.cusum_analysis.positive_shifts = vec![150];
        let anomalies = identify_with(&result, &resolution);
        assert!(
            anomalies
                .iter()
                .any(|a| a.index == 150 && matches!(a.anomaly_type, AnomalyType::LevelShift)),
            "{anomalies:?}"
        );
        assert!(point_outliers_of(&anomalies).is_empty(), "{anomalies:?}");
    }

    fn point_outliers_of(anomalies: &[Anomaly]) -> Vec<&Anomaly> {
        anomalies
            .iter()
            .filter(|a| {
                matches!(
                    a.anomaly_type,
                    AnomalyType::PointOutlier | AnomalyType::Combined
                )
            })
            .collect()
    }

    /// `raw` smoothed by a moving average of `window` samples, as
    /// `apply_allan_smoothing` does.
    fn moving_average(raw: &[f64], window: usize) -> Vec<f64> {
        (0..raw.len())
            .map(|i| {
                let span = &raw[smoothing_span(i, raw.len(), window)];
                span.iter().sum::<f64>() / span.len() as f64
            })
            .collect()
    }

    /// `identify_anomalies` on `raw` smoothed over `window` samples, with
    /// `outliers` as the MAD outliers of the smoothed series, each with a
    /// cliff so that it passes the confidence gate, and no other detection.
    fn identify_smoothed(
        raw: &[f64],
        resolution: &[Option<f64>],
        window: usize,
        outliers: &[usize],
    ) -> Vec<Anomaly> {
        identify_smoothed_with(raw, resolution, window, outliers, outliers, &[])
    }

    /// `identify_smoothed` with cliffs at `cliffs` only and CUSUM change
    /// points at `change_points`.
    fn identify_smoothed_with(
        raw: &[f64],
        resolution: &[Option<f64>],
        window: usize,
        outliers: &[usize],
        cliffs: &[usize],
        change_points: &[usize],
    ) -> Vec<Anomaly> {
        let mut result = analyze_samples(raw.to_vec());
        result.mad_analysis.outliers = outliers.to_vec();
        let cusum = &mut result.cusum_analysis;
        cusum.cliffs = cliffs
            .iter()
            .map(|&index| CliffPoint {
                index,
                magnitude: 1.0,
                direction: ChangeDirection::Increase,
            })
            .collect();
        cusum.trend_changes.clear();
        cusum.change_points = change_points.to_vec();
        cusum.positive_shifts.clear();
        cusum.negative_shifts.clear();
        cusum.gradual_changes.clear();
        cusum.window_change_points.clear();
        result.allan_analysis.noise_transitions.clear();
        result.hadamard_analysis.noise_transitions.clear();
        result.modified_allan_analysis.noise_transitions.clear();
        let analysed = moving_average(raw, window);
        identify_anomalies(
            &result.timestamps,
            Samples {
                analysed: &analysed,
                raw,
                resolution,
                ladder: &[],
                smoothing_window: window,
            },
            &result.mad_analysis,
            &result.cusum_analysis,
            &result.allan_analysis,
            &result.hadamard_analysis,
            &result.modified_allan_analysis,
        )
    }

    #[test]
    fn a_spike_seen_through_its_smoothed_neighbours_is_listed_once() {
        // Buckets 80 wide; one sample 1000 above the rest and one 500 above
        // it. Smoothed over 5 samples, the spikes lift their neighbours,
        // which become the MAD outliers; their raw samples do not deviate.
        // The larger spike, which every window holds, is listed in their
        // place, once, and so it is when it is an outlier itself.
        let mut raw = vec![1000.0; 300];
        raw[150] = 2000.0;
        raw[147] = 1500.0;
        let resolution = vec![Some(80.0); 300];
        for outliers in [
            &[148, 149][..],
            &[148, 149, 151, 152],
            &[148, 149, 150, 151],
        ] {
            let anomalies = identify_smoothed(&raw, &resolution, 5, outliers);
            let points = point_outliers_of(&anomalies);
            assert_eq!(points.len(), 1, "{outliers:?}: {anomalies:?}");
            assert_eq!(points[0].index, 150, "{anomalies:?}");
            assert!(points[0].severity_score > 0.0, "{anomalies:?}");
        }
    }

    #[test]
    fn a_relocated_listing_keeps_the_smoothed_value_and_the_best_confidence() {
        // As above, with a cliff at 149 only: 149 is held with confidence
        // 0.95 and 148 with 0.7. The spike at 150 is listed with the higher,
        // at its smoothed value, and is Combined only at a CUSUM change
        // point. Confidences are merged in hash order, so each case runs
        // several times.
        let mut raw = vec![1000.0; 300];
        raw[150] = 2000.0;
        raw[147] = 1500.0;
        let resolution = vec![Some(80.0); 300];
        let smoothed = moving_average(&raw, 5)[150];
        assert_ne!(smoothed, raw[150]);
        for (change_points, combined) in [(&[][..], false), (&[150][..], true)] {
            for _ in 0..16 {
                let anomalies = identify_smoothed_with(
                    &raw,
                    &resolution,
                    5,
                    &[148, 149],
                    &[149],
                    change_points,
                );
                let points = point_outliers_of(&anomalies);
                assert_eq!(points.len(), 1, "{anomalies:?}");
                let point = points[0];
                assert_eq!(point.index, 150, "{anomalies:?}");
                assert_eq!(
                    matches!(point.anomaly_type, AnomalyType::Combined),
                    combined,
                    "{anomalies:?}"
                );
                assert_eq!(point.value, smoothed, "{anomalies:?}");
                assert_eq!(point.confidence, 0.95, "{anomalies:?}");
            }
        }
    }

    #[test]
    fn a_bucket_hop_seen_through_its_smoothed_neighbours_is_not_listed() {
        // As above, but the sample is one bucket up: it does not stand out,
        // so nothing is listed in its neighbours' place.
        let mut raw = vec![1000.0; 300];
        raw[150] = 1080.0;
        let resolution = vec![Some(80.0); 300];
        let anomalies = identify_smoothed(&raw, &resolution, 5, &[148, 149, 151, 152]);
        assert!(point_outliers_of(&anomalies).is_empty(), "{anomalies:?}");
    }

    #[test]
    fn a_sample_is_held_to_rounding_of_its_own_side_of_a_trend_change() {
        // A step from about 1000 to 1e15 at 150. The sample just before it
        // is 100 above its side, far more than rounding of 1000 but less
        // than rounding of 1e15, which half its neighbourhood would be in
        // without the split.
        let mut values = vec![1000.0; 150];
        values.extend(vec![1e15; 150]);
        values[149] = 1100.0;
        let mut result = one_outlier(values, 149);
        result.cusum_analysis.trend_changes = vec![cusum::TrendChangePoint {
            index: 150,
            severity_score: 5.0,
        }];
        let anomalies = identify_with(&result, &[]);
        assert!(
            point_outliers_of(&anomalies).iter().any(|a| a.index == 149),
            "{anomalies:?}"
        );
    }

    #[test]
    fn a_small_change_on_a_huge_gauge_is_not_rounding() {
        // A timestamp gauge in nanoseconds that jumps 1.5 s once: 1.5e9 on
        // 1.8e18 is a part in 1.2e9, far above f64 rounding.
        let mut values = vec![1.8e18; 300];
        values[150] += 1.5e9;
        let anomalies = identify_with(&one_outlier(values, 150), &[]);
        assert!(
            point_outliers_of(&anomalies).iter().any(|a| a.index == 150),
            "{anomalies:?}"
        );
    }

    #[test]
    fn a_smoothed_series_lists_its_raw_spike_end_to_end() {
        // A p99 whose spike at 7 is not a MAD outlier of the smoothed series
        // but lifts samples 9 to 14, which are.
        let ends = [
            720895_u32, 1048575, 983039, 983039, 983039, 1179647, 1179647, 3145727, 1179647,
            1048575, 1048575, 1179647, 1048575, 1179647, 917503, 1179647, 3145727, 983039, 983039,
            1179647, 1048575, 1048575, 1179647, 1179647, 1048575, 1048575, 983039, 1179647,
            1048575, 983039, 1179647, 2883583, 917503, 1179647, 1179647, 1310719,
        ];
        let (values, resolution): (Vec<f64>, Vec<Option<f64>>) = ends
            .iter()
            .map(|&end| {
                let width = 2_f64.powf(f64::from(end).log2().floor() - 3.0);
                (f64::from(end), Some(width - 1.0))
            })
            .unzip();
        let result = analyze_with_resolution(values, resolution);
        assert!(result.smoothed_values.is_some());
        let points = point_outliers(&result);
        assert_eq!(points.len(), 1, "{:?}", result.anomalies);
        assert_eq!(points[0].index, 7, "{:?}", result.anomalies);
    }

    #[test]
    fn the_quantization_floor_is_three_bucket_widths() {
        let mut raw = vec![1000.0; 100];
        let resolution = vec![Some(80.0); 100];
        raw[50] = 1239.0;
        assert!(!stands_out(
            &raw,
            (&resolution, &[], &ladder_medians(&raw, &[])),
            50,
            None
        ));
        raw[50] = 1240.0;
        assert!(stands_out(
            &raw,
            (&resolution, &[], &ladder_medians(&raw, &[])),
            50,
            None
        ));
    }

    #[test]
    fn a_summed_result_has_no_bands() {
        use metriken_query::MatrixSample;
        let series = |offset: f64, band: f64| {
            let values: Vec<(f64, f64)> = (0..10).map(|t| (t as f64, offset + t as f64)).collect();
            let bands = values.iter().map(|&(_, v)| Some((v - band, v))).collect();
            MatrixSample::new(HashMap::new(), values).with_bands(Some(bands))
        };
        let one = QueryResult::Matrix {
            result: vec![series(0.0, 4.0)],
            notices: Vec::new(),
        };
        let (_, values, bands) = extract_time_series(&one, "histogram_quantile(0.9, x)").unwrap();
        assert_eq!(values.len(), 10);
        assert_eq!(bands.len(), 10);
        let two = QueryResult::Matrix {
            result: vec![series(0.0, 4.0), series(100.0, 4.0)],
            notices: Vec::new(),
        };
        let (_, values, bands) =
            extract_time_series(&two, "histogram_quantiles([0.5, 0.9], x)").unwrap();
        assert_eq!(values[3], 3.0 + 103.0);
        assert!(bands.is_empty(), "{bands:?}");
    }

    #[test]
    fn only_a_histogram_quantile_query_has_a_resolution() {
        let bands = vec![Some((0.0, 8.0)), None, Some((10.0, f64::INFINITY))];
        assert_eq!(
            value_resolution("histogram_quantile(0.9, lat)", &bands),
            vec![Some(8.0), None, None]
        );
        // A rate's band is its acquisition window, not a value resolution.
        assert!(value_resolution("irate(lat_count[1m])", &bands).is_empty());
    }

    /// A histogram quantile of grouping power `power` (2^power buckets per
    /// power of two), as `histogram_quantile` reports it: each value the
    /// upper edge of the bucket the true value fell in, with that bucket's
    /// band width as its resolution. The true value is a level at a phase of
    /// its bucket set by `seed`, with Gaussian noise of `sigma` times the
    /// level and lag-1 correlation `rho` (AR(1); independent at 0), and from
    /// sample 150 for `len` samples it is `steps` bucket widths (of the
    /// level's bucket) lower.
    fn quantized_step(
        power: i32,
        noise: (f64, f64),
        step: (f64, usize),
        seed: u64,
    ) -> (Vec<f64>, Vec<Option<f64>>) {
        let bucket = |value: f64| {
            let width = 2_f64.powf(value.log2().floor() - power as f64);
            (((value / width).floor() + 1.0) * width - 1.0, width - 1.0)
        };
        unquantized_step(power, noise, step, seed)
            .into_iter()
            .map(|value| {
                let (end, w) = bucket(value);
                (end, Some(w))
            })
            .unzip()
    }

    /// The true values behind `quantized_step`, before they are put in buckets.
    fn unquantized_step(
        power: i32,
        (sigma, rho): (f64, f64),
        (steps, len): (f64, usize),
        seed: u64,
    ) -> Vec<f64> {
        let mut noise = seeded_noise(0x116 + seed * 7919);
        let level = 110_000.0 * (1.0 + 0.1 * noise[299].abs().fract());
        let width = 2_f64.powf(level.log2().floor() - power as f64);
        for i in 1..noise.len() {
            noise[i] = rho * noise[i - 1] + (1.0 - rho * rho).sqrt() * noise[i];
        }
        (0..300)
            .map(|i| {
                let step = if (150..150 + len).contains(&i) {
                    steps * width
                } else {
                    0.0
                };
                level * (1.0 + sigma * noise[i]) - step
            })
            .collect()
    }

    /// Whether `result` has an anomaly of kind `kind` within 10 samples of
    /// the edges of `quantized_step`'s step.
    fn at_step_edge(result: &AnomalyDetectionResult, len: usize, kind: AnomalyType) -> bool {
        result.anomalies.iter().any(|a| {
            std::mem::discriminant(&a.anomaly_type) == std::mem::discriminant(&kind)
                && (a.index.abs_diff(150) <= 10 || a.index.abs_diff(150 + len) <= 10)
        })
    }

    /// A sustained step of one bucket is a TrendChange at grouping powers 2,
    /// 3 and 7 when the quantile's own noise is well below a bucket: the
    /// bucket floor of a point outlier (QUANTIZATION_MIN_STEPS) does not
    /// apply to it. One bucket is 12.5% to 25% of the quantile at power 2, 6.25% to
    /// 12.5% at power 3, and 0.4% to 0.8% at power 7.
    #[test]
    fn a_sustained_one_bucket_step_on_a_histogram_quantile_is_a_trend_change() {
        for power in [2, 3, 7] {
            for (seed, len) in [(0, 150), (1, 150), (2, 30), (3, 30)] {
                let (values, resolution) = quantized_step(power, (0.0, 0.0), (1.0, len), seed);
                let result = analyze_with_resolution(values, resolution);
                assert!(
                    at_step_edge(&result, len, AnomalyType::TrendChange),
                    "power {power}, seed {seed}, {len} samples: {:?}",
                    result.anomalies
                );
            }
        }
    }

    /// Measurement, not a check (`--ignored --nocapture`): for each grouping
    /// power, noise and step of `quantized_step`, how many of 20 seeds have a
    /// TrendChange and a LevelShift at the step's edges, and how many of
    /// those TrendChanges a floor of 3 bucket widths on the change in the
    /// median would remove.
    #[test]
    #[ignore]
    fn measure_sustained_quantile_steps() {
        for power in [2, 3, 7] {
            for sigma in [0.0, 0.01, 0.03] {
                for len in [150, 30] {
                    let mut line = format!("power {power} sigma {sigma} {len} samples:");
                    for steps in [0.5, 1.0, 1.5, 2.0, 3.0, 4.0, 6.0] {
                        let (mut trend, mut shift, mut floored) = (0, 0, 0);
                        for seed in 0..20 {
                            let (values, resolution) =
                                quantized_step(power, (sigma, 0.0), (steps, len), seed);
                            let width = resolution[100].unwrap() + 1.0;
                            let change = (upper_median(&values[100..150])
                                - upper_median(&values[150..150 + len.min(50)]))
                            .abs();
                            let result = analyze_with_resolution(values, resolution);
                            let has_trend = at_step_edge(&result, len, AnomalyType::TrendChange);
                            trend += has_trend as u32;
                            shift += at_step_edge(&result, len, AnomalyType::LevelShift) as u32;
                            floored += (has_trend && change < 3.0 * width) as u32;
                        }
                        line += &format!(" {steps}w TC {trend} LS {shift} floored {floored};");
                    }
                    println!("{line}");
                }
            }
        }
    }

    /// Measurement, not a check (`--ignored --nocapture`): TrendChanges and
    /// LevelShifts anywhere on 200 seeds of `quantized_step` with no step,
    /// with independent noise and with noise of lag-1 correlation 0.5 and 0.9;
    /// how many of the TrendChanges a floor of 3 bucket widths on the change
    /// in the 20-sample upper medians would keep; and the series with any
    /// TrendChange or LevelShift when the same noise is not put in buckets.
    #[test]
    #[ignore]
    fn measure_unchanged_quantile() {
        let changes = |result: &AnomalyDetectionResult| {
            let t = trend_indices(result).len();
            let l = result
                .anomalies
                .iter()
                .filter(|a| matches!(a.anomaly_type, AnomalyType::LevelShift))
                .count();
            (t, l)
        };
        for rho in [0.0, 0.5, 0.9] {
            for power in [2, 3, 7] {
                for sigma in [0.003, 0.01, 0.03, 0.1] {
                    let (mut trend, mut shift, mut series, mut kept, mut raw) = (0, 0, 0, 0, 0);
                    for seed in 0..200 {
                        let (values, resolution) =
                            quantized_step(power, (sigma, rho), (0.0, 0), seed);
                        let result = analyze_with_resolution(values.clone(), resolution.clone());
                        let (t, l) = changes(&result);
                        for i in trend_indices(&result) {
                            let width = resolution[i].unwrap() + 1.0;
                            let before = upper_median(&values[i.saturating_sub(20)..i]);
                            let after = upper_median(&values[i..(i + 20).min(values.len())]);
                            kept += ((before - after).abs() >= 3.0 * width) as u32;
                        }
                        trend += t;
                        shift += l;
                        series += (t + l > 0) as u32;
                        let plain = unquantized_step(power, (sigma, rho), (0.0, 0), seed);
                        let (t, l) = changes(&analyze_with_resolution(plain, vec![None; 300]));
                        raw += (t + l > 0) as u32;
                    }
                    println!(
                        "rho {rho} power {power} sigma {sigma}: \
                         TC {trend} (kept by a 3-width floor {kept}) LS {shift} \
                         in {series} of 200 series; unquantized {raw} of 200"
                    );
                }
            }
        }
    }
}
