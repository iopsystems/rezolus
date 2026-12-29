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
        //   histogram quantile, at least QUANTIZATION_MIN_STEPS bucket widths
        //   (`cusum::local_resolution`), so no point scores 0.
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
    let resolution: Vec<Option<f64>> = if reports_quantile_buckets(&query) {
        bands
            .iter()
            .map(|band| band.map(|(lo, hi)| hi - lo).filter(|w| w.is_finite()))
            .collect()
    } else {
        Vec::new()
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

    analyze(&query, timestamps, values, resolution, step)
}

/// Whether the bands of `query`'s points are histogram buckets, a value
/// resolution: a histogram quantile (`histogram_quantile`, and its
/// several-quantile forms `histogram_quantiles` and `histogram_percentiles`)
/// is the upper edge of the bucket it fell in, and its band is that bucket,
/// so the quantile is known only to within its width. Other bands (a rate's
/// acquisition window) are not a value resolution.
///
/// The band is inclusive, `[start, end]`, so its width is one unit short of
/// the bucket's: on a bucket a few units wide the floor this sets is below
/// QUANTIZATION_MIN_STEPS buckets, and a bucket that holds one value has width
/// 0 and sets no floor beyond rounding. The step to the adjacent value cannot
/// be read from the series there: the unit of a scaled histogram is unknown,
/// and the gaps between the series' own values cannot tell a hop from a lone
/// spike. On a histogram scraped from Prometheus the recorder puts each `le`
/// bound in a bucket about 1% wide, so the band is that bucket, not the gap
/// between bounds a quantile hops across, and such hops are still listed.
fn reports_quantile_buckets(query: &str) -> bool {
    query.contains("histogram_quantile") || query.contains("histogram_percentiles")
}

/// The analyses of one extracted series, `values` at `timestamps`, sampled
/// every `step` seconds. `resolution` is each value's resolution (see
/// `Samples::resolution`), parallel to `values`, or empty when the series has
/// none. Non-finite values are left out and counted.
fn analyze(
    query: &str,
    timestamps: Vec<f64>,
    values: Vec<f64>,
    resolution: Vec<Option<f64>>,
    step: f64,
) -> Result<AnomalyDetectionResult, Box<dyn std::error::Error>> {
    let received = values.len();
    let infinite_points = values.iter().filter(|v| **v == f64::INFINITY).count();
    let finite: Vec<bool> = values.iter().map(|v| v.is_finite()).collect();
    let keep = |i: &usize| finite[*i];
    let resolution: Vec<Option<f64>> = if resolution.len() == received {
        (0..received).filter(keep).map(|i| resolution[i]).collect()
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
        // Use centered window where possible, otherwise use asymmetric window
        let half_window = window_samples / 2;

        let (start, end) = if i < half_window {
            // Near start - use forward window
            (0, window_samples.min(values.len()))
        } else if i + half_window >= values.len() {
            // Near end - use backward window
            (values.len().saturating_sub(window_samples), values.len())
        } else {
            // Middle - use centered window
            (
                i.saturating_sub(half_window),
                (i + half_window + 1).min(values.len()),
            )
        };

        let window = &values[start..end];
        let avg = window.iter().sum::<f64>() / window.len() as f64;
        smoothed.push(avg);
    }

    (smoothed, window_seconds)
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
}

/// How many times its resolution (a histogram quantile's bucket width) a
/// sample must deviate from its neighbourhood to be a point outlier. A
/// quantile whose true value sits near a bucket edge alternates between the
/// two buckets, and one estimated from a modest sample count wanders a bucket
/// or two further; three is beyond both.
const QUANTIZATION_MIN_STEPS: f64 = 3.0;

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
    } = series;
    let mut anomalies = Vec::new();
    let mut anomaly_scores: HashMap<usize, f64> = HashMap::new();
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

            // The step excess within M of a TrendChange is that change's step
            // (the segment fits leave a minority of the step's samples out),
            // which the TrendChange already reports.
            let near_trend_change = cusum
                .trend_changes
                .iter()
                .filter(|change| change.index.abs_diff(idx) < cusum::TREND_MIN_SEGMENT_POINTS)
                .min_by_key(|change| change.index.abs_diff(idx))
                .map(|change| change.index);
            // Both scores are in units of the raw series' noise (see
            // `AnomalySeverity::from_score`), on the raw samples, not the
            // smoothed ones the detection ran on. Near a TrendChange a
            // sample is measured against its own side of the step only.
            let deviation = cusum::local_deviation(raw_values, idx, near_trend_change);
            // A MAD outlier is a point outlier only when the raw sample
            // stands out from its neighbourhood: by more than rounding of the
            // largest magnitude there (a constant plateau's trimmed mean can
            // differ from its samples in the last bit, as in
            // `cusum::difference_noise`), and by at least
            // QUANTIZATION_MIN_STEPS of the series' resolution there (a
            // histogram quantile that moved a bucket or two moved between
            // adjacent values it can take; see `reports_quantile_buckets`).
            // One that does not is left to the shift checks below.
            let rounding = 1e-9 * cusum::local_magnitude(raw_values, idx, near_trend_change);
            let stands_out = deviation > rounding
                && cusum::local_resolution(resolution, idx, near_trend_change)
                    .is_none_or(|width| deviation >= QUANTIZATION_MIN_STEPS * width);
            let point_outlier = stands_out && mad.outliers.contains(&idx);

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

            let point_score = cusum::noise_units(deviation, cusum.point_noise_std_dev);
            // A PointOutlier does not use it, and it costs four robust fits.
            let shift_score =
                || cusum::noise_units(cusum::step_excess(raw_values, idx), cusum.noise_std_dev);
            let near_trend_change = near_trend_change.is_some();
            if matches!(anomaly_type, AnomalyType::LevelShift)
                && (near_trend_change || shift_score() < cusum::TREND_MIN_SHIFT_NOISE)
            {
                // A LevelShift claims what a TrendChange claims, so it is held
                // to the same noise floor, and one within M of a TrendChange
                // is that change seen by the global-mean CUSUM.
                continue;
            }
            let severity_score = match anomaly_type {
                AnomalyType::PointOutlier => point_score,
                AnomalyType::LevelShift => shift_score(),
                AnomalyType::Combined if near_trend_change => point_score,
                AnomalyType::Combined => point_score.max(shift_score()),
                AnomalyType::TrendChange => unreachable!(),
            };
            let severity = AnomalySeverity::from_score(severity_score);

            anomalies.push(Anomaly {
                timestamp,
                value,
                index: idx,
                anomaly_type,
                severity,
                severity_score,
                confidence: method_confidence,
            });
        }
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
        analyze("test", timestamps, values, Vec::new(), 1.0).unwrap()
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
        let result = analyze("q", timestamps, values, Vec::new(), 1.0).unwrap();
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
            Vec::new(),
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
        analyze("test", timestamps, values, resolution, 1.0).unwrap()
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
        for query in ["sum(irate(cpu_cycles[1m]))", "rate(lat_count[1m])", "x"] {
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
}
