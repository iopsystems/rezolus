//! The overview-record data model — a deterministic, versioned summary of a
//! recording's Rezolus-native features. This is the input half of a training
//! example. Fields are a *curated* subset of the internal analysis structs, not
//! the heavy raw analyses.
//!
//! # Invariants (enforced by Phase 2 extraction and validation, not by these types)
//!
//! - **All floats are finite.** serde_json serializes NaN/Infinity as `null`, which
//!   then fails to deserialize into `f64` — a non-finite value produces a record that
//!   writes successfully but can never be read back. Extraction must reject or clamp
//!   non-finite values before a record is persisted.
//! - **Deterministic ordering is two-layered.** These types guarantee same-value →
//!   same-bytes (BTreeMap label maps, declaration-order fields). Same-recording →
//!   same-bytes additionally requires the extractor to order `metrics`, coverage
//!   lists, `correlations`, and `promotions` deterministically.
//! - **Tier↔content coupling.** A `Summary`-tier metric must carry empty
//!   `anomalies`/`regime_shifts` and no `uncertainty`; the extractor upholds this and
//!   validation checks it.
//! - **Readers are lenient about unknown fields only.** Unknown fields are
//!   ignored on deserialize (serde default) — a deliberate forward-compatibility
//!   choice. The reverse direction is strict: a schema bump that adds required
//!   fields intentionally breaks deserialization of older records; migration
//!   (if ever needed) goes through `schema_version`, never through serde
//!   defaults that would fabricate analysis outcomes.

/// Schema version for `OverviewRecord`. Bump on any change to extraction logic
/// or record shape so stored examples stay attributable to an extractor version.
/// v2: added `MetricFeatures.status` (analysis outcome) and the `sampler` label
/// (subsystem attribution) stamped by extraction.
/// v3: `syscall_counts` and `syscall_latency` are the one subsystem `syscall`,
/// read from the old labels too (`context::MERGED_SAMPLERS`).
/// v4: likewise `blockio_requests` and `blockio_latency` as `blockio`.
/// v5: likewise `scheduler_runqueue` and `cpu_migrations` as `scheduler`.
/// v6: `Coverage.absence_known`; a recording whose source is not rezolus has
/// an empty `subsystems_absent`.
/// v7: correlations pair the two series by time; `optimal_lag_s` positive
/// means metric2 follows metric1 (v6 and earlier had the sign reversed); a
/// pair whose joined points are under half of both series is left out.
/// v8: anomaly detection holds TrendChange to a noise floor and a robust fit,
/// scores every kind on the raw series' noise, and `MetricFeatures.anomalies`
/// is ordered by severity score, highest first.
/// v9: a listed PointOutlier or Combined anomaly differs from its neighbours
/// by more than rounding and, on a histogram quantile of one series, by at
/// least 3 bucket widths; one flagged on the smoothed series whose own raw
/// sample does not pass is listed at the raw sample that deviates most among
/// those in its smoothing window that pass. `magnitude` is computed from the
/// smoothed value there, so it can be below the detection threshold.
/// v10: on a quantile of a histogram scraped from Prometheus (recorded with
/// its `_count` and `_sum` counters) whose query returns one series, that
/// floor is 2 of the `le` bounds the histogram's observations reached in the
/// recording, not 3 bucket widths, unless the sample is at least 10 times
/// its neighbourhood's 20th percentile and above the lower of the series'
/// median and the median of its stretch between trend changes.
pub const RECORD_SCHEMA_VERSION: u32 = 10;

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// A deterministic, versioned summary of a recording's Rezolus-native features.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OverviewRecord {
    pub schema_version: u32,
    pub context: Context,
    /// Every metric appears (exhaustive coverage); detail scales with salience.
    pub metrics: Vec<MetricFeatures>,
    /// Top-N cross-metric relationships from a documented candidate set.
    pub correlations: Vec<CorrelationFeature>,
    pub rankings: Rankings,
    pub selection: Selection,
}

/// Recording-level facts, including the load-bearing coverage map.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Context {
    pub source: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_version: Option<String>,
    pub duration_s: f64,
    pub sampling_interval_s: f64,
    /// JSON hardware summary passthrough (from agent `systeminfo` metadata).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub systeminfo: Option<serde_json::Value>,
    pub coverage: Coverage,
}

/// Which subsystems are present vs absent — what lets an assessment say
/// `NeedsMetric` instead of hallucinating around a gap.
///
/// Extraction attributes each metric to a subsystem via `extract::
/// subsystem_of`. A `sampler` label (agents >= 5.17.1) is always
/// authoritative. Absent a label, *name inference* only runs for a recording
/// known to be a Rezolus agent's (computed once per recording as `infer`;
/// see `extract::Provenance`): a metric named e.g. `cpu_usage` in a
/// Prometheus-scraped or otherwise foreign recording proves nothing about
/// which sampler produced it — the name is just a string some unrelated
/// exporter happened to reuse — so for any other recording every unlabeled
/// metric is `unattributed`.
///
/// When inference is trusted, in order: a name in `extract::context::
/// AMBIGUOUS_METRICS` (declared identically by more than one sampler, e.g.
/// `gpu_memory` across `gpu_amd_smi`/`gpu_nvidia`, or
/// `rezolus_bpf_run_count`/`_time` across every eBPF-backed sampler) is
/// deliberately left `unattributed` rather than guessing one of its
/// candidates; then an exact lookup in `extract::context::METRIC_SAMPLERS`
/// — a static table, harvested from the sampler `stats.rs` declarations, of
/// metric names whose sampler can't be recovered from the name alone (e.g.
/// `cpu_cycles` -> `cpu_perf`, `tcp_bytes` -> `tcp_traffic`,
/// `cgroup_cpu_usage` -> `cpu_usage`); then name-prefix inference against
/// `EXPECTED_SUBSYSTEMS`. A drift guard test
/// (`metric_samplers_match_agent_attribution` in
/// `src/agent/samplers/mod.rs`) checks the table against the agent's own
/// module-path attribution over the live metric registry (with documented
/// limits — see that test's doc comment), so the table tracks sampler
/// additions/renames rather than silently going stale.
///
/// Absence is pruned at two granularities. An `AMBIGUOUS_METRICS` name seen
/// unattributed prunes exactly its *candidate sampler set* — e.g. an
/// unlabeled `cpu_cores` prunes only `{cpu_cores, cpu_usage}`, and an
/// unlabeled `rezolus_bpf_run_count` prunes only the BPF-backed samplers,
/// deliberately NOT the unrelated `rezolus_rusage` sampler even though both
/// names share the `"rezolus"` first-token domain. Any other unattributed
/// name prunes its whole domain (first `_`-token of the sampler name, e.g.
/// `blockio` for `blockio_latency`), which is coarser but never asserts a
/// false absence. Both forms cover cases the tables cannot resolve: metrics
/// newer than this build's `METRIC_SAMPLERS` table, and ambiguous
/// vocabulary. Recordings from
/// agents older than 5.17.1 carry no `sampler` labels at all, so on a
/// trusted (rezolus-sourced) recording every metric falls to the table/
/// prefix tiers; only the residual ambiguous or foreign names stay
/// unattributed — such recordings may therefore still report a shorter
/// `subsystems_absent` list than a labeled one covering the same
/// subsystems, just a much shorter gap than under prefix inference alone.
/// A recording not known to be a Rezolus agent's gets none of this: every
/// unlabeled metric is `unattributed`, `subsystems_absent` is empty, and
/// `absence_known` is false.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Coverage {
    pub subsystems_present: Vec<String>,
    pub subsystems_absent: Vec<String>,
    /// True when `subsystems_absent` lists the expected subsystems the
    /// recording lacks. False when the recording's metric names were not
    /// trusted for attribution (it is not known to be a Rezolus agent's
    /// recording): absence cannot be judged, so `subsystems_absent` is empty.
    pub absence_known: bool,
}

/// Detail level of a per-metric entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum DetailTier {
    /// Quiet metric: identity + stats + noise class, no findings.
    Summary,
    /// Salient metric: additionally carries anomalies, regime shifts, uncertainty.
    Full,
}

/// Outcome of a metric entry's analysis pass.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum AnalysisStatus {
    /// The engine analyzed a varying series; findings (if any) are real.
    Analyzed,
    /// The series was exactly constant: stats are valid, but anomaly/regime
    /// detection is suppressed (MAD/CUSUM misfire on zero variance).
    Constant,
    /// The query failed, returned no usable data, or an engine stage errored:
    /// stats are all zero and carry no signal. Distinguishes "broken/absent"
    /// from "genuinely idle at zero".
    NoData,
}

/// Per-metric features. Exhaustive coverage, tiered detail.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MetricFeatures {
    pub name: String,
    /// "counter" | "gauge" | "histogram".
    pub metric_type: String,
    /// Label set. Extraction stamps {"sampler": <subsystem>} (v2); BTreeMap for deterministic serialization order.
    pub labels: BTreeMap<String, String>,
    pub tier: DetailTier,
    /// Outcome of the analysis pass for this entry.
    pub status: AnalysisStatus,
    pub stats: Stats,
    pub noise: NoiseSummary,
    /// Full tier only; empty (and omitted) for summary-tier metrics.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub anomalies: Vec<AnomalyFeature>,
    /// Full tier only; empty (and omitted) for summary-tier metrics.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub regime_shifts: Vec<RegimeShiftFeature>,
    /// Full tier only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub uncertainty: Option<UncertaintySummary>,
}

/// Summary statistics for a metric series.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Stats {
    pub min: f64,
    pub max: f64,
    pub mean: f64,
    /// Last FINITE value — a series ending in NaN reports the prior finite point.
    pub last: f64,
    /// Nearest-rank percentile (lower median for even-length series); note the anomaly engine's MAD median averages the two middle values, so small series may disagree slightly.
    pub p50: f64,
    pub p99: f64,
}

/// Curated noise classification: the noise type and the optimal-tau minimum.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NoiseSummary {
    /// `NoiseType` rendered as a string (e.g. "WhiteFrequency").
    pub noise_type: String,
    /// Tau (seconds) of the strongest deviation minimum, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub optimal_tau_s: Option<f64>,
}

/// A curated anomaly (mapped down from `mcp::anomaly_detection::Anomaly`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AnomalyFeature {
    pub timestamp: f64,
    /// Position in the analysed series, which leaves out the query result's
    /// non-finite values (a +Inf quantile); not a position in the query
    /// result when it held any.
    pub index: usize,
    /// `AnomalyType` rendered as a string.
    pub anomaly_type: String,
    /// `AnomalySeverity` rendered as a string.
    pub severity: String,
    pub confidence: f64,
    /// Deviation magnitude in robust sigmas (|value − median| / (MAD × 1.4826)),
    /// for every kind from `Anomaly::value` and the MAD of the series detection
    /// ran on, which may be Allan-smoothed; not the raw-sample severity score.
    pub magnitude: f64,
}

/// A curated sustained regime shift (mapped down from `WindowChangePoint`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RegimeShiftFeature {
    /// Position in the analysed series, which leaves out the query result's
    /// non-finite values; see `AnomalyFeature::index`.
    pub index: usize,
    /// "Increase" | "Decrease" — derived from the before/after means (`WindowChangePoint` carries no direction field).
    pub direction: String,
    pub before_mean: f64,
    pub after_mean: f64,
    /// Percent change of the mean, always positive (75.0 = 75%); the sign lives in
    /// `direction`. Mapped from `WindowChangePoint`'s absolute fraction ×100.
    pub mean_change_pct: f64,
    pub confidence: f64,
    /// How many times larger than expected variance (from Allan analysis).
    pub allan_significance: f64,
}

/// Acquisition-window uncertainty summary: is movement bigger than the error?
///
/// v1 heuristic: `band_to_signal_ratio` = MEAN acquisition-band width over
/// the series divided by total movement (max − min of finite values); a flat
/// signal is pinned to ratio 1.0. Mean width can average away a locally-wide
/// band; per-point containment is a v2 feature.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UncertaintySummary {
    /// Ratio of acquisition-window band width to signal magnitude.
    pub band_to_signal_ratio: f64,
    /// True when observed movement sits within the measurement band.
    /// Equivalent to band_to_signal_ratio >= 1.0 (no independent information).
    pub within_band: bool,
}

/// A curated cross-metric correlation (mapped from `DiscoveredCorrelation`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CorrelationFeature {
    pub metric1: String,
    pub metric2: String,
    pub max_r: f64,
    /// Measurement-uncertainty range of `max_r`, when inputs carry bands.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub r_band: Option<(f64, f64)>,
    /// Optimal lag in seconds (positive = metric2 lags metric1).
    pub optimal_lag_s: i64,
    /// "CrossSubsystem" | "SameSubsystem".
    pub relationship: String,
}

/// Top resource consumers per domain.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Rankings {
    pub cpu: Vec<Consumer>,
    pub memory: Vec<Consumer>,
    pub io: Vec<Consumer>,
    pub network: Vec<Consumer>,
}

/// A ranked resource consumer (mapped from `ResourceConsumer`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Consumer {
    pub name: String,
    /// Base metric this consumer was ranked from (e.g. "blockio_bytes").
    pub metric: String,
    /// Unit of avg_usage/max_usage (e.g. "cores", "bytes/s", "ops/s").
    pub unit: String,
    pub labels: BTreeMap<String, String>,
    pub avg_usage: f64,
    pub max_usage: f64,
    pub percent_of_total: f64,
}

/// Auditability: how much detail each metric got, and the correlation search space.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Selection {
    pub full_detail_count: usize,
    pub summary_count: usize,
    /// Why each full-tier metric was promoted.
    pub promotions: Vec<Promotion>,
    /// Human description of which pairs entered the top-N correlation search.
    pub correlation_candidate_set: String,
    pub total_pairs_tested: usize,
}

/// Why a metric was promoted to full detail.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Promotion {
    pub metric: String,
    /// "anomalous" | "regime_shift" | "top_consumer" | "strong_correlation".
    pub reason: String,
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    fn sample_record() -> OverviewRecord {
        let mut labels = BTreeMap::new();
        labels.insert("id".to_string(), "0".to_string());
        labels.insert("state".to_string(), "user".to_string());
        OverviewRecord {
            schema_version: RECORD_SCHEMA_VERSION,
            context: Context {
                source: "rezolus".to_string(),
                agent_version: Some("1.2.3".to_string()),
                duration_s: 120.0,
                sampling_interval_s: 1.0,
                systeminfo: Some(serde_json::json!({
                    "os": "linux",
                    "cores": 8,
                })),
                coverage: Coverage {
                    subsystems_present: vec!["cpu".to_string(), "scheduler".to_string()],
                    subsystems_absent: vec!["blockio".to_string()],
                    absence_known: true,
                },
            },
            metrics: vec![
                MetricFeatures {
                    name: "cpu_usage".to_string(),
                    metric_type: "counter".to_string(),
                    labels: labels.clone(),
                    tier: DetailTier::Full,
                    status: AnalysisStatus::Analyzed,
                    stats: Stats {
                        min: 0.0,
                        max: 1.0,
                        mean: 0.5,
                        last: 0.6,
                        p50: 0.5,
                        p99: 0.95,
                    },
                    noise: NoiseSummary {
                        noise_type: "WhiteFrequency".to_string(),
                        optimal_tau_s: Some(4.0),
                    },
                    anomalies: vec![AnomalyFeature {
                        timestamp: 42.0,
                        index: 42,
                        anomaly_type: "LevelShift".to_string(),
                        severity: "High".to_string(),
                        confidence: 0.9,
                        magnitude: 0.3,
                    }],
                    regime_shifts: vec![RegimeShiftFeature {
                        index: 40,
                        direction: "Increase".to_string(),
                        before_mean: 0.4,
                        after_mean: 0.7,
                        mean_change_pct: 75.0,
                        confidence: 0.95,
                        allan_significance: 3.2,
                    }],
                    uncertainty: Some(UncertaintySummary {
                        band_to_signal_ratio: 0.05,
                        within_band: false,
                    }),
                },
                MetricFeatures {
                    name: "network_bytes".to_string(),
                    metric_type: "counter".to_string(),
                    labels: BTreeMap::new(),
                    tier: DetailTier::Summary,
                    status: AnalysisStatus::Constant,
                    stats: Stats {
                        min: 0.0,
                        max: 10.0,
                        mean: 5.0,
                        last: 5.0,
                        p50: 5.0,
                        p99: 9.0,
                    },
                    noise: NoiseSummary {
                        noise_type: "WhitePhase".to_string(),
                        optimal_tau_s: None,
                    },
                    anomalies: vec![],
                    regime_shifts: vec![],
                    uncertainty: None,
                },
            ],
            correlations: vec![CorrelationFeature {
                metric1: "cpu_usage".to_string(),
                metric2: "scheduler_runqueue_latency".to_string(),
                max_r: 0.85,
                r_band: Some((0.80, 0.88)),
                optimal_lag_s: 2,
                relationship: "CrossSubsystem".to_string(),
            }],
            rankings: Rankings {
                cpu: vec![Consumer {
                    name: "cpu0".to_string(),
                    metric: "cpu_usage".to_string(),
                    unit: "cores".to_string(),
                    labels: labels.clone(),
                    avg_usage: 0.5,
                    max_usage: 1.0,
                    percent_of_total: 40.0,
                }],
                memory: vec![],
                io: vec![],
                network: vec![],
            },
            selection: Selection {
                full_detail_count: 1,
                summary_count: 1,
                promotions: vec![Promotion {
                    metric: "cpu_usage".to_string(),
                    reason: "anomalous".to_string(),
                }],
                correlation_candidate_set: "pairs where at least one side is anomalous".to_string(),
                total_pairs_tested: 3,
            },
        }
    }

    #[test]
    fn record_round_trips_through_json() {
        let r = sample_record();
        let json = serde_json::to_string(&r).unwrap();
        let back: OverviewRecord = serde_json::from_str(&json).unwrap();
        assert_eq!(r, back);
    }

    #[test]
    fn serialization_is_deterministic() {
        // Same record serialized twice is byte-identical, and label maps sort.
        let r = sample_record();
        let a = serde_json::to_string(&r).unwrap();
        let b = serde_json::to_string(&r).unwrap();
        assert_eq!(a, b);
        // BTreeMap orders keys: "id" before "state".
        let idx_id = a.find("\"id\"").unwrap();
        let idx_state = a.find("\"state\"").unwrap();
        assert!(
            idx_id < idx_state,
            "label keys must serialize in sorted order"
        );
    }

    #[test]
    fn summary_tier_metric_omits_empty_detail() {
        let r = sample_record();
        let summary_metric = serde_json::to_string(&r.metrics[1]).unwrap();
        assert!(!summary_metric.contains("anomalies"));
        assert!(!summary_metric.contains("regime_shifts"));
        assert!(!summary_metric.contains("uncertainty"));
    }

    #[test]
    fn analysis_status_serializes_as_bare_string() {
        let json = serde_json::to_string(&AnalysisStatus::NoData).unwrap();
        assert_eq!(json, "\"NoData\"");
    }

    #[test]
    fn record_wire_shape_is_pinned() {
        let v = serde_json::to_value(sample_record()).unwrap();
        let expected = serde_json::json!({
            "schema_version": 10,
            "context": {
                "source": "rezolus",
                "agent_version": "1.2.3",
                "duration_s": 120.0,
                "sampling_interval_s": 1.0,
                "systeminfo": {
                    "cores": 8,
                    "os": "linux"
                },
                "coverage": {
                    "subsystems_present": ["cpu", "scheduler"],
                    "subsystems_absent": ["blockio"],
                    "absence_known": true
                }
            },
            "metrics": [
                {
                    "name": "cpu_usage",
                    "metric_type": "counter",
                    "labels": {
                        "id": "0",
                        "state": "user"
                    },
                    "tier": "Full",
                    "status": "Analyzed",
                    "stats": {
                        "min": 0.0,
                        "max": 1.0,
                        "mean": 0.5,
                        "last": 0.6,
                        "p50": 0.5,
                        "p99": 0.95
                    },
                    "noise": {
                        "noise_type": "WhiteFrequency",
                        "optimal_tau_s": 4.0
                    },
                    "anomalies": [
                        {
                            "timestamp": 42.0,
                            "index": 42,
                            "anomaly_type": "LevelShift",
                            "severity": "High",
                            "confidence": 0.9,
                            "magnitude": 0.3
                        }
                    ],
                    "regime_shifts": [
                        {
                            "index": 40,
                            "direction": "Increase",
                            "before_mean": 0.4,
                            "after_mean": 0.7,
                            "mean_change_pct": 75.0,
                            "confidence": 0.95,
                            "allan_significance": 3.2
                        }
                    ],
                    "uncertainty": {
                        "band_to_signal_ratio": 0.05,
                        "within_band": false
                    }
                },
                {
                    "name": "network_bytes",
                    "metric_type": "counter",
                    "labels": {},
                    "tier": "Summary",
                    "status": "Constant",
                    "stats": {
                        "min": 0.0,
                        "max": 10.0,
                        "mean": 5.0,
                        "last": 5.0,
                        "p50": 5.0,
                        "p99": 9.0
                    },
                    "noise": {
                        "noise_type": "WhitePhase"
                    }
                }
            ],
            "correlations": [
                {
                    "metric1": "cpu_usage",
                    "metric2": "scheduler_runqueue_latency",
                    "max_r": 0.85,
                    "r_band": [0.8, 0.88],
                    "optimal_lag_s": 2,
                    "relationship": "CrossSubsystem"
                }
            ],
            "rankings": {
                "cpu": [
                    {
                        "name": "cpu0",
                        "metric": "cpu_usage",
                        "unit": "cores",
                        "labels": {
                            "id": "0",
                            "state": "user"
                        },
                        "avg_usage": 0.5,
                        "max_usage": 1.0,
                        "percent_of_total": 40.0
                    }
                ],
                "memory": [],
                "io": [],
                "network": []
            },
            "selection": {
                "full_detail_count": 1,
                "summary_count": 1,
                "promotions": [
                    {
                        "metric": "cpu_usage",
                        "reason": "anomalous"
                    }
                ],
                "correlation_candidate_set": "pairs where at least one side is anomalous",
                "total_pairs_tested": 3
            }
        });
        assert_eq!(v, expected);
    }
}
