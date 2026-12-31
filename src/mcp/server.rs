use super::*;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, RwLock};
use tokio::io::{self, AsyncBufReadExt, AsyncWriteExt, BufReader};

use metriken_storage::BufferPool;

/// MCP protocol methods
#[derive(Debug)]
enum McpMethod {
    Initialize,
    ToolsList,
    ToolsCall,
    ResourcesList,
    ResourcesRead,
    PromptsList,
    NotificationsInitialized,
    Unknown(String),
}

impl From<&str> for McpMethod {
    fn from(s: &str) -> Self {
        match s {
            "initialize" => McpMethod::Initialize,
            "tools/list" => McpMethod::ToolsList,
            "tools/call" => McpMethod::ToolsCall,
            "resources/list" => McpMethod::ResourcesList,
            "resources/read" => McpMethod::ResourcesRead,
            "prompts/list" => McpMethod::PromptsList,
            "notifications/initialized" => McpMethod::NotificationsInitialized,
            other => McpMethod::Unknown(other.to_string()),
        }
    }
}

/// Available MCP tools
#[derive(Debug)]
enum McpTool {
    DescribeRecording,
    AnalyzeCorrelation,
    DescribeMetrics,
    DetectAnomalies,
    Query,
    ExtractFeatures,
    AddEvent,
    RemoveEvents,
    RunChecks,
    ViewerLink,
    Unknown(String),
}

impl From<&str> for McpTool {
    fn from(s: &str) -> Self {
        match s {
            "describe_recording" => McpTool::DescribeRecording,
            "analyze_correlation" => McpTool::AnalyzeCorrelation,
            "describe_metrics" => McpTool::DescribeMetrics,
            "detect_anomalies" => McpTool::DetectAnomalies,
            "query" => McpTool::Query,
            "extract_features" => McpTool::ExtractFeatures,
            "add_event" => McpTool::AddEvent,
            "remove_events" => McpTool::RemoveEvents,
            "run_checks" => McpTool::RunChecks,
            "viewer_link" => McpTool::ViewerLink,
            other => McpTool::Unknown(other.to_string()),
        }
    }
}

/// Default buffer pool budget for the MCP server: 500 MB.
///
/// Several recordings may be queried in one MCP session; the pool keeps the
/// segments opened and the blocks decoded for one recording for the next
/// tool call against it.
const MCP_CACHE_SIZE_BYTES: usize = 500 * 1024 * 1024;

/// A cached reader, tagged with the recording it was opened from.
#[derive(Clone)]
struct CachedReader {
    /// The chosen recording's label set — the recording's own identity, so
    /// two selectors that name the same recording of the same file share one
    /// reader rather than each retaining a copy of the archive.
    ///
    /// The `BTreeMap` itself, NOT a flattened string. A `\u{1}`-joined `k=v`
    /// render aliases: `{a: "\u{1}b=c"}` and `{a: "", b: "c"}` flatten to the
    /// same bytes, so the second lookup would hand back the first's reader and
    /// answer about the wrong recording. Comparing the maps cannot alias — the
    /// same shape of bug this whole selector arc kept closing.
    identity: std::collections::BTreeMap<String, String>,
    source: Arc<dyn metriken_query::MetricsSource>,
    /// What the analysis layer may trust this recording's metric names to
    /// mean, as `mcp::is_rezolus_recording` judged it at open. For a combined
    /// reader, whether every joined recording is an agent's.
    provenance: crate::analysis::extract::Provenance,
    /// Whether `source` joins several recordings of one run
    /// (`Opened::combined`), which `extract_features` does not read.
    combined: bool,
    /// `Opened::errata`: the known errata of the recording, or of each joined
    /// recording.
    errata: Vec<crate::mcp::RecordingErrata>,
    /// `Opened::health`: the sampler health of the recording, or of each
    /// joined recording that carries it.
    health: Vec<crate::mcp::sampler_health::RecordingHealth>,
}

/// The six read tools, as the server has always listed them.
fn read_tools() -> Vec<Value> {
    json!([
        {
            "name": "describe_recording",
            "description": "Describe a Rezolus performance recording with version and duration information, the recorded block devices (model, serial, firmware, namespace, capacity, LBA size, partitions and mounts) when systeminfo has them, the known errata (metrics that the recording's agent version recorded wrongly or without a counter needed to read them) that apply to it, and, when the recording carries the agent's sampler status, every sampler that was not active and healthy when the recorder connected (the values of such a sampler may be unmeasured or stale), and, when the row timestamps of a recording disagree with the wall clock by 100 ms or more (the clock was stepped, or the host suspended, after the producer started), by how much, so a join with another host by time can be corrected",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "parquet_file": {
                        "type": "string",
                        "description": "Path to the recording (.dendro)"
                    },
                    "recording": {
                        "type": "object",
                        "additionalProperties": {"type": "string"},
                        "description": "Which recording to read from a multi-recording archive, as label key/value pairs (e.g. {\"alias\": \"redis\"}). Must name exactly one. Without it, the recordings of one run are read together, each series under its recording's labels; a comparison (recordings carrying `arm`) needs one, and so does extract_features. Call describe_recording without it first to list them."
                    }
                },
                "required": ["parquet_file"]
            }
        },
        {
            "name": "analyze_correlation",
            "description": "Analyze correlation between two metrics using PromQL. Values are paired by time (each point at its nearest step of the query grid), so series covering different spans are compared only where both have points; the result gives the pair count and the fraction of each series it covers. A positive lag means metric2 follows metric1.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "parquet_file": {
                        "type": "string",
                        "description": "Path to the recording (.dendro)"
                    },
                    "recording": {
                        "type": "object",
                        "additionalProperties": {"type": "string"},
                        "description": "Which recording to read from a multi-recording archive, as label key/value pairs (e.g. {\"alias\": \"redis\"}). Must name exactly one. Without it, the recordings of one run are read together, each series under its recording's labels; a comparison (recordings carrying `arm`) needs one, and so does extract_features. Call describe_recording without it first to list them."
                    },
                    "metric1": {
                        "type": "string",
                        "description": "First metric PromQL expression"
                    },
                    "metric2": {
                        "type": "string",
                        "description": "Second metric PromQL expression"
                    }
                },
                "required": ["parquet_file", "metric1", "metric2"]
            }
        },
        {
            "name": "describe_metrics",
            "description": "List and describe all metrics available in a Rezolus recording, organized by type, with any known erratum under the metric it affects, and, when the recording carries the agent's sampler status, a line under each metric of a sampler that was not active and healthy when the recorder connected",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "parquet_file": {
                        "type": "string",
                        "description": "Path to the recording (.dendro)"
                    },
                    "recording": {
                        "type": "object",
                        "additionalProperties": {"type": "string"},
                        "description": "Which recording to read from a multi-recording archive, as label key/value pairs (e.g. {\"alias\": \"redis\"}). Must name exactly one. Without it, the recordings of one run are read together, each series under its recording's labels; a comparison (recordings carrying `arm`) needs one, and so does extract_features. Call describe_recording without it first to list them."
                    }
                },
                "required": ["parquet_file"]
            }
        },
        {
            "name": "detect_anomalies",
            "description": "Detect anomalies in one time series using MAD, CUSUM, and FFT analysis. The query must produce a SINGLE series: aggregate with sum() or add label matchers.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "parquet_file": {
                        "type": "string",
                        "description": "Path to the recording (.dendro)"
                    },
                    "recording": {
                        "type": "object",
                        "additionalProperties": {"type": "string"},
                        "description": "Which recording to read from a multi-recording archive, as label key/value pairs (e.g. {\"alias\": \"redis\"}). Must name exactly one. Without it, the recordings of one run are read together, each series under its recording's labels; a comparison (recordings carrying `arm`) needs one, and so does extract_features. Call describe_recording without it first to list them."
                    },
                    "query": {
                        "type": "string",
                        "description": "PromQL query that produces a SINGLE time series. For COUNTERS (monotonically increasing), use irate() to get per-second rates, e.g., 'sum(irate(cpu_usage[1m]))'. For GAUGES (point-in-time values), query directly, e.g., 'sum(memory_available)'. For HISTOGRAMS, use histogram_quantile(), e.g., 'histogram_quantile(0.99, scheduler_runqueue_latency)'. ALWAYS use sum() or other aggregation to collapse multiple series into one. DO NOT use label selectors like {state=\"busy\"} unless you've confirmed those labels exist in describe_metrics output."
                    }
                },
                "required": ["parquet_file", "query"]
            }
        },
        {
            "name": "query",
            "description": "Execute a PromQL query and return JSON (resultType vector/matrix/scalar and result). A matrix series with at most points points (default 200) is returned as values in the Prometheus format. A longer series is returned as at most points buckets {t, min, lo, median, hi, max}, with decimated: true, bucket_width in seconds, and raw_points, its point count. Buckets are aligned to multiples of bucket_width from the Unix epoch, and t is the bucket's start (a bucket of one point has that point's time). A point less than 1e-4 bucket widths before a boundary is counted in the bucket after it. lo and hi are the band quantiles of the bucket's points (default the IQR). Non-finite points are left out of the buckets and counted in nonfinite_points. To get every point of a series, pass points at least its raw_points; points has no upper limit. Metric names come from describe_metrics. rate(), irate() and increase() values, and bool comparisons of them, carry an uncertainty band from the acquisition window: bands (and intervals) aligned with values, or in a bucket unc_lo and unc_hi, the median of its points' band lows and the median of their highs. Points are at the multiples of step (counted from the Unix epoch) from start to end: by default every second of the recording, or a coarser whole-second step on a recording of more than a million seconds. A query combining samplers of different cadence is evaluated at the slower one's rows instead, and histogram_quantile() and the other histogram functions without a stride argument give one point per row that holds observations, wherever the step falls (a gauge histogram gives one per step); histogram_quantiles([q], h, STEP) gives one per step. With summarize, each series is returned as statistics (points, active, min, max, mean, p50, p90, p99) instead of its points; above restricts the statistics to points above a threshold, such as the seconds a workload was running.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "parquet_file": {
                        "type": "string",
                        "description": "Path to the recording (.dendro)"
                    },
                    "recording": {
                        "type": "object",
                        "additionalProperties": {"type": "string"},
                        "description": "Which recording to read from a multi-recording archive, as label key/value pairs (e.g. {\"alias\": \"redis\"}). Must name exactly one. Without it, the recordings of one run are read together, each series under its recording's labels; a comparison (recordings carrying `arm`) needs one, and so does extract_features. Call describe_recording without it first to list them."
                    },
                    "query": {
                        "type": "string",
                        "description": "PromQL query expression. For COUNTERS use irate(metric[1m]), for GAUGES query directly, for HISTOGRAMS use histogram_quantile(0.99, metric). Use sum(), avg(), etc. to aggregate multiple series."
                    },
                    "start": {
                        "type": ["string", "number"],
                        "description": "Start of the window: an RFC 3339 string or Unix seconds as a JSON number (a digit-only string is refused). Defaults to the recording's start. A rate() at start reads data from before it."
                    },
                    "end": {
                        "type": ["string", "number"],
                        "description": "End of the window, included, in the same forms as start. Defaults to the recording's end; no point after the recording's last row is returned."
                    },
                    "step": {
                        "type": ["string", "number"],
                        "description": "Time between evaluations: a humantime string (10s, 500ms, 1m) or seconds as a JSON number, fractional allowed (a digit-only string is refused). Defaults to 1 second, or a coarser whole number of seconds that keeps the window within 1,000,000 points. irate() is the rate over one step, so a larger step also averages over a longer interval."
                    },
                    "points": {
                        "type": "integer",
                        "minimum": 1,
                        "default": 200,
                        "description": "The most points returned per matrix series (default 200). A series with more points is returned as at most this many buckets; a value at least the series' raw_points returns all its points. The query is evaluated at full resolution either way, and summarize uses every point."
                    },
                    "band": {
                        "type": "array",
                        "items": {"type": "number", "minimum": 0, "maximum": 1},
                        "minItems": 2,
                        "maxItems": 2,
                        "default": [0.25, 0.75],
                        "description": "Inner quantile pair [lo, hi], ordered within [0, 1], for decimated buckets; defaults to the IQR [0.25, 0.75]. Separate from acquisition-window uncertainty."
                    },
                    "summarize": {
                        "type": "boolean",
                        "description": "Return each series as statistics over its points instead of the points: resultType summary, with start, end and step, and per series its labels (metric), points, active, and min, max, mean, p50, p90 and p99 over the active points (left out when active is 0). A percentile is the nearest rank. Defaults to false."
                    },
                    "above": {
                        "type": "number",
                        "description": "With summarize (refused without it): the active points are those strictly above this value, so the statistics leave out idle seconds. Without it, every point that is not NaN is active. NaN is never active."
                    }
                },
                "required": ["parquet_file", "query"]
            }
        },
        {
            "name": "extract_features",
            "description": "Extract a versioned overview record, deterministic on a given host, of a recording's Rezolus-native features (per-metric stats, noise classification, anomalies, regime shifts, acquisition-window uncertainty, top-N correlations, resource rankings, subsystem coverage) as JSON. The record is the structured input for bottleneck assessment. Requires a recording of at least 10 seconds.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "parquet_file": {
                        "type": "string",
                        "description": "Path to the recording (.dendro)"
                    },
                    "recording": {
                        "type": "object",
                        "additionalProperties": {"type": "string"},
                        "description": "Which recording to read from a multi-recording archive, as label key/value pairs (e.g. {\"alias\": \"redis\"}). Must name exactly one. Without it, the recordings of one run are read together, each series under its recording's labels; a comparison (recordings carrying `arm`) needs one, and so does extract_features. Call describe_recording without it first to list them."
                    }
                },
                "required": ["parquet_file"]
            }
        }
    ])
    .as_array()
    .cloned()
    .unwrap_or_default()
}

/// The `recording` property every tool schema carries.
fn recording_property() -> Value {
    json!({
        "type": "object",
        "additionalProperties": {"type": "string"},
        "description": "Which recording to read from a multi-recording archive, as label key/value pairs (e.g. {\"alias\": \"redis\"}). Must name exactly one. Without it, the recordings of one run are read together, each series under its recording's labels; a comparison (recordings carrying `arm`) needs one, and so does extract_features. Call describe_recording without it first to list them."
    })
}

/// The additive tools: they can only add to a recording, through the same
/// manifest update `recording annotate` uses, so a wrong call is an extra
/// event and not a lost one. On by default.
fn additive_tools() -> Vec<Value> {
    vec![
        json!({
            "name": "add_event",
            "description": "Mark an instant or a range in a recording with an event the viewer draws on its timeline. Additive: it never removes or changes an existing event. Returns the event id, which remove_events accepts.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "parquet_file": {"type": "string", "description": "Path to the recording (.dendro)"},
                    "recording": recording_property(),
                    "output": {"type": "string", "description": "A new .dendro to write the edited recording to, a copy, instead of editing it in place."},
                    "timestamp": {"type": ["string", "number"], "description": "When the event starts: an RFC 3339 string (e.g. 2026-09-28T14:03:11Z), or Unix seconds as a JSON number (never as a string: a digit-only string is refused as ambiguous)."},
                    "description": {"type": "string", "description": "One line, what happened. Shown on the timeline."},
                    "kind": {"type": "string", "description": "A short category such as deploy, incident, spike, or finding. Alignment and filters key on it."},
                    "duration": {"type": ["string", "number"], "description": "Makes the event a range: humantime (30s, 2m) or seconds as a JSON number (never a digit-only string). Omit for an instant."},
                    "details": {"type": "string", "description": "Longer text shown when the event is opened: what was observed, the query that found it."},
                    "source": {"type": "string", "description": "Who or what authored the event. Defaults to \"mcp\" so agent-written events can be filtered later."},
                    "node": {"type": "string", "description": "Scope the event to one node of a multi-node recording."},
                    "instance": {"type": "string", "description": "Scope the event to one service instance."},
                    "id": {"type": "string", "description": "A stable id. Adding an event whose id is already present is a no-op (except that a kind=check event replaces a stored check event with the same id). Minted as mcp:<uuid> when omitted."}
                },
                "required": ["parquet_file", "timestamp", "description"]
            }
        }),
        json!({
            "name": "run_checks",
            "description": "Evaluate the recording's KPI checks (the `check` blocks embedded by `recording annotate --queries`, or the ones in `queries`) and return each verdict with its violation windows. With annotate=true the violation windows are also written into the recording as kind=check events, the same as `rezolus recording check --annotate`. On a multi-recording archive with no `recording` selector every recording is evaluated and each gets its own verdicts, as the CLI does.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "parquet_file": {"type": "string", "description": "Path to the recording (.dendro)"},
                    "recording": recording_property(),
                    "queries": {"type": "object", "description": "A ServiceExtension object evaluated instead of the recording's embedded KPIs: {\"service_name\": \"...\", \"kpis\": [{\"role\": \"...\", \"title\": \"...\", \"query\": \"<PromQL producing ONE series>\", \"type\": \"gauge\"|\"counter\"|\"histogram\", \"check\": {\"above\": N} | {\"below\": N}, optional \"quantile\", \"for\" (seconds), \"severity\": \"fail\"|\"warn\"}]}."},
                    "annotate": {"type": "boolean", "description": "Write the violation windows into the recording as events. Default false."},
                    "output": {"type": "string", "description": "A new .dendro to write the edited recording to, a copy, instead of editing it in place."}
                },
                "required": ["parquet_file"]
            }
        }),
        json!({
            "name": "viewer_link",
            "description": "Build a link that opens a running rezolus viewer at a section (or one chart) with the view state set: time range, time mode, node, GPU, cgroup, service instance, family baseline and compare anchors. Opens nothing and reads no recording. Returns the hash fragment and query string, and a full URL when viewer_url is given or the server was started with --viewer-url. Hand the URL to the person so they land on the chart you are describing.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "section": {"type": "string", "description": "Dashboard section, e.g. overview, cpu, memory, scheduler, blockio, network, syscall, cgroups; a service section is service/<name>."},
                    "chart_id": {"type": "string", "description": "One chart's id within the section, to open that chart expanded."},
                    "from": {"type": ["string", "number"], "description": "Range start: RFC 3339 or Unix seconds as a number. Give from and to together."},
                    "to": {"type": ["string", "number"], "description": "Range end, after from."},
                    "time": {"type": "string", "enum": ["grid", "raw"], "description": "raw opens the chart named by chart_id, which it requires, with a point at each sample's own timestamp. grid is the default and is omitted."},
                    "node": {"type": "string", "description": "Node to select in a multi-node recording."},
                    "gpu": {"type": "array", "items": {"type": "string"}, "description": "GPUs to select, each vendor:id or a bare id."},
                    "cgroup": {"type": "array", "items": {"type": "string"}, "description": "cgroup names to select."},
                    "instance": {"type": "string", "description": "Service instance id, for a service section."},
                    "family": {"type": "string", "description": "Family baseline in compare mode: envelope, or sigma:<k> (e.g. sigma:2)."},
                    "anchors": {"type": "object", "additionalProperties": {"type": ["integer", "string"]}, "description": "Compare alignment per capture id (baseline, experiment, ...): signed milliseconds, or kind:<event kind> to align on that event."},
                    "viewer_url": {"type": "string", "description": "The viewer's address (http:// or https://, no fragment), e.g. http://127.0.0.1:4200, to get a full URL. Overrides --viewer-url."}
                },
                "required": ["section"]
            }
        }),
    ]
}

/// The mutating tools: they can remove or replace what is stored, so they
/// stay behind `rezolus mcp --allow-mutating`. A server started without the
/// flag neither lists them nor runs them.
fn mutating_tools() -> Vec<Value> {
    vec![json!({
        "name": "remove_events",
        "description": "Remove events from a recording by id, kind, and/or source (every given field must match). Mutating: available only when the server was started with --allow-mutating. An empty filter is refused.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "parquet_file": {"type": "string", "description": "Path to the recording (.dendro)"},
                "recording": recording_property(),
                "output": {"type": "string", "description": "A new .dendro to write the edited recording to, a copy, instead of editing it in place."},
                "ids": {"type": "array", "items": {"type": "string"}, "description": "Event ids to remove (as returned by add_event, or check:<hash> for verdicts)."},
                "kind": {"type": "string", "description": "Remove events of this kind."},
                "source": {"type": "string", "description": "Remove events with this source, e.g. mcp for every agent-written event."}
            },
            "required": ["parquet_file"]
        }
    })]
}

/// The message a mutating call gets from a server started without the flag.
pub(crate) fn mutating_refused(tool: &str) -> String {
    format!(
        "{tool} is a mutating tool and this server was started without --allow-mutating; \
         restart it as `rezolus mcp --allow-mutating` to enable removals"
    )
}

/// A tool-call reply: the text on success, a JSON-RPC error otherwise.
fn tool_reply(
    id: Option<Value>,
    label: &str,
    result: Result<String, Box<dyn std::error::Error>>,
) -> Value {
    match result {
        Ok(text) => json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": {"content": [{"type": "text", "text": text}]}
        }),
        Err(e) => json!({
            "jsonrpc": "2.0",
            "id": id,
            "error": {"code": -32000, "message": format!("{label}: {e}")}
        }),
    }
}

/// Unix seconds past this are milliseconds or nanoseconds sent by mistake:
/// 1e10 s is the year 2286. It also has to sit under `u64::MAX / 1e9`
/// (about 1.8e10 s), past which the ns cast saturates silently.
const MAX_UNIX_SECONDS: f64 = 1e10;
/// A duration past this (about 31 years) is nanoseconds sent as seconds.
const MAX_DURATION_SECONDS: f64 = 1e9;

/// `timestamp` as a tool argument: an RFC 3339 string, or Unix seconds as
/// a number. A digit-only string is refused rather than read as
/// nanoseconds (`annotate --event`'s convention): the same digits an agent
/// sends as a number mean seconds, and the two readings are a billion
/// apart with no error in between.
fn timestamp_ns_of(v: &Value) -> Result<u64, String> {
    match v {
        Value::String(s) if s.trim().is_empty() => Err("timestamp is empty".into()),
        Value::String(s) if s.trim().chars().all(|c| c.is_ascii_digit()) => Err(format!(
            "timestamp {s:?} is a digit-only string, which is ambiguous (seconds or \
             nanoseconds?); send Unix seconds as a number or an RFC 3339 string"
        )),
        Value::String(s) => crate::parquet_tools::events::parse_timestamp_str(s),
        Value::Number(n) => {
            let secs = n.as_f64().ok_or("timestamp is not a finite number")?;
            if !secs.is_finite() || secs < 0.0 {
                return Err("timestamp must be non-negative Unix seconds".into());
            }
            if secs > MAX_UNIX_SECONDS {
                return Err(format!(
                    "timestamp {secs} is past the year 2286; send Unix seconds, not \
                     milliseconds or nanoseconds"
                ));
            }
            Ok((secs * 1e9).round() as u64)
        }
        _ => Err("timestamp must be an RFC 3339 string or Unix seconds".into()),
    }
}

/// A duration tool argument named `key`: humantime (`30s`, `2m`) or
/// seconds as a number. A digit-only string is refused for the same reason
/// as in `timestamp_ns_of`.
fn duration_ns_of(v: &Value, key: &str) -> Result<u64, String> {
    match v {
        Value::String(s) if s.trim().is_empty() => Err(format!("{key} is empty")),
        Value::String(s) if s.trim().chars().all(|c| c.is_ascii_digit()) => Err(format!(
            "{key} {s:?} is a digit-only string, which is ambiguous (seconds or \
             nanoseconds?); send seconds as a number or humantime such as \"30s\""
        )),
        Value::String(s) => crate::parquet_tools::events::parse_duration_str(s),
        Value::Number(n) => {
            let secs = n
                .as_f64()
                .ok_or_else(|| format!("{key} is not a finite number"))?;
            if !secs.is_finite() || secs <= 0.0 {
                return Err(format!("{key} must be a positive number of seconds"));
            }
            if secs > MAX_DURATION_SECONDS {
                return Err(format!(
                    "{key} {secs} s is over 31 years; send seconds, not nanoseconds"
                ));
            }
            Ok((secs * 1e9).round() as u64)
        }
        _ => Err(format!("{key} must be a humantime string or seconds")),
    }
}

/// The reader cache's path key: canonical when the file exists, so a
/// write through one spelling of the path evicts a reader opened through
/// another. `ParquetSource` keeps its footer offsets from open time, and
/// the footer path rewrites the file in place, so a stale reader would
/// decode the new bytes at the old offsets.
fn cache_path(parquet_file: &str) -> String {
    std::fs::canonicalize(parquet_file)
        .ok()
        .and_then(|p| p.to_str().map(str::to_string))
        .unwrap_or_else(|| parquet_file.to_string())
}

fn opt_str(arguments: &Value, key: &str) -> Result<Option<String>, String> {
    match arguments.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) if s.trim().is_empty() => Ok(None),
        Some(Value::String(s)) => Ok(Some(s.clone())),
        Some(_) => Err(format!("{key} must be a string")),
    }
}

/// What the operator enabled at `rezolus mcp` startup.
///
/// Tools come in tiers by what they can destroy: the read tools and the
/// additive ones (`add_event`, `run_checks`) are always on, since the worst
/// a wrong call does is add an event; the mutating ones (`remove_events`)
/// can take another person's events out of a shared recording, so they
/// need `--allow-mutating`.
#[derive(Debug, Clone, Default)]
pub struct ServerOptions {
    pub allow_mutating: bool,
    /// A running viewer's address, so `viewer_link` can return a full URL.
    pub viewer_url: Option<String>,
}

/// MCP server state
pub struct Server {
    options: ServerOptions,
    /// Keyed by (path, selector) — a TYPED pair, never a formatted string.
    ///
    /// A multi-recording `.rez` yields a DIFFERENT reader per recording from
    /// ONE path, so keying on the path alone serves the second request the
    /// first's reader and answers about the wrong arm, silently. Keying on
    /// `format!("{path}\u{{1}}{selector}")` has a narrower version of the same
    /// bug: label values are free text, so two different selectors can render
    /// identical key bytes. The tuple cannot alias.
    reader_cache: Arc<RwLock<HashMap<(String, crate::mcp::RecordingSelector), CachedReader>>>,
    /// Shared LRU cache of opened segments and decoded blocks for all readers
    /// opened by this server.
    pool: Arc<BufferPool>,
}

impl Server {
    #[cfg(test)]
    pub fn new() -> Self {
        Self::with_options(ServerOptions::default())
    }

    pub fn with_options(options: ServerOptions) -> Self {
        Self {
            options,
            reader_cache: Arc::new(RwLock::new(HashMap::new())),
            pool: BufferPool::new(MCP_CACHE_SIZE_BYTES),
        }
    }

    /// Every tool this server answers, in tiers: the read tools, then the
    /// additive ones, then the mutating ones only when enabled. A tool that
    /// is not listed is also not callable (`remove_events` without the flag
    /// answers with the flag's name).
    fn tool_list(&self) -> Vec<Value> {
        let mut tools = read_tools();
        tools.extend(additive_tools());
        if self.options.allow_mutating {
            tools.extend(mutating_tools());
        }
        tools
    }

    /// Run the MCP server using stdio.
    ///
    /// Dispatch is strictly serial: one request is read, handled to
    /// completion, and answered before the next is read. CPU-heavy tools
    /// (extract_features, exhaustive detect_anomalies, analyze_correlation)
    /// therefore block only the calling client's next request. If dispatch
    /// ever becomes concurrent, those handlers must move to spawn_blocking.
    pub async fn run_stdio(&mut self) -> Result<(), Box<dyn std::error::Error>> {
        let stdin = io::stdin();
        let mut stdout = io::stdout();
        let reader = BufReader::new(stdin);
        let mut lines = reader.lines();

        info!("MCP server ready, waiting for messages...");
        loop {
            debug!("Waiting for next line...");
            let line = match lines.next_line().await? {
                Some(line) => {
                    if line.trim().is_empty() {
                        debug!("Received empty line, continuing");
                        continue;
                    }
                    debug!("Received message: {line}");
                    line
                }
                None => {
                    info!("stdin closed, no more messages");
                    break;
                }
            };

            let message: Value = match serde_json::from_str(&line) {
                Ok(msg) => msg,
                Err(e) => {
                    warn!("Failed to parse JSON: {e}");
                    continue;
                }
            };

            if let Some(response) = self.handle_message(message).await? {
                let response_str = serde_json::to_string(&response)?;
                debug!("Sending response: {response_str}");
                stdout.write_all(response_str.as_bytes()).await?;
                stdout.write_all(b"\n").await?;
                stdout.flush().await?;
            }
        }

        info!("MCP server shutting down");
        Ok(())
    }

    /// Handle a JSON-RPC message
    async fn handle_message(
        &mut self,
        message: Value,
    ) -> Result<Option<Value>, Box<dyn std::error::Error>> {
        let method = message
            .get("method")
            .and_then(|m| m.as_str())
            .map(McpMethod::from);
        let id = message.get("id").cloned();
        let params = message.get("params");

        match method {
            Some(McpMethod::Initialize) => {
                debug!("Received initialize request");
                Ok(Some(json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": {
                        "protocolVersion": "2025-06-18",
                        "capabilities": {
                            "tools": {}
                        },
                        "serverInfo": {
                            "name": env!("CARGO_BIN_NAME"),
                            "version": env!("CARGO_PKG_VERSION"),
                        }
                    }
                })))
            }
            Some(McpMethod::ToolsList) => {
                debug!("Received tools/list request");
                Ok(Some(json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": {
                        "tools": self.tool_list()
                    }
                })))
            }
            Some(McpMethod::ToolsCall) => {
                debug!("Received tools/call request");
                if let Some(params) = params {
                    self.handle_tool_call(id, params).await
                } else {
                    Ok(Some(json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "error": {
                            "code": -32602,
                            "message": "Invalid params"
                        }
                    })))
                }
            }
            Some(McpMethod::ResourcesList) => {
                debug!("Received resources/list request");
                Ok(Some(json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": {
                        "resources": []
                    }
                })))
            }
            Some(McpMethod::ResourcesRead) => {
                debug!("Received resources/read request");
                Ok(Some(json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "error": {
                        "code": -32601,
                        "message": "Resources not implemented"
                    }
                })))
            }
            Some(McpMethod::PromptsList) => {
                debug!("Received prompts/list request");
                Ok(Some(json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": {
                        "prompts": []
                    }
                })))
            }
            Some(McpMethod::NotificationsInitialized) => {
                debug!("Received notifications/initialized (no response needed)");
                Ok(None) // Notifications don't get responses
            }
            Some(McpMethod::Unknown(method_name)) => {
                debug!("Unknown method: {method_name}");
                // Only send error response if this is a request (has id), not a notification
                if id.is_some() {
                    Ok(Some(json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "error": {
                            "code": -32601,
                            "message": "Method not found"
                        }
                    })))
                } else {
                    Ok(None) // Don't respond to unknown notifications
                }
            }
            None => {
                debug!("Message missing method field");
                if id.is_some() {
                    Ok(Some(json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "error": {
                            "code": -32600,
                            "message": "Invalid Request: missing method"
                        }
                    })))
                } else {
                    Ok(None)
                }
            }
        }
    }

    /// Handle a tool call
    async fn handle_tool_call(
        &mut self,
        id: Option<Value>,
        params: &Value,
    ) -> Result<Option<Value>, Box<dyn std::error::Error>> {
        let tool_name = params
            .get("name")
            .and_then(|n| n.as_str())
            .ok_or("Missing tool name")?;

        let tool = McpTool::from(tool_name);
        let arguments = params.get("arguments").ok_or("Missing arguments")?;

        match tool {
            McpTool::DescribeRecording => match self.describe_recording(arguments).await {
                Ok(result) => Ok(Some(json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": {
                        "content": [
                            {
                                "type": "text",
                                "text": result
                            }
                        ]
                    }
                }))),
                Err(e) => Ok(Some(json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "error": {
                        "code": -32000,
                        "message": format!("Error describing recording: {}", e)
                    }
                }))),
            },
            McpTool::AnalyzeCorrelation => match self.analyze_correlation(arguments).await {
                Ok(result) => Ok(Some(json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": {
                        "content": [
                            {
                                "type": "text",
                                "text": result
                            }
                        ]
                    }
                }))),
                Err(e) => Ok(Some(json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "error": {
                        "code": -32000,
                        "message": format!("Correlation error: {}", e)
                    }
                }))),
            },
            McpTool::DescribeMetrics => match self.describe_metrics(arguments).await {
                Ok(result) => Ok(Some(json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": {
                        "content": [
                            {
                                "type": "text",
                                "text": result
                            }
                        ]
                    }
                }))),
                Err(e) => Ok(Some(json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "error": {
                        "code": -32000,
                        "message": format!("Error describing metrics: {}", e)
                    }
                }))),
            },
            McpTool::DetectAnomalies => match self.detect_anomalies(arguments).await {
                Ok(result) => Ok(Some(json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": {
                        "content": [
                            {
                                "type": "text",
                                "text": result
                            }
                        ]
                    }
                }))),
                Err(e) => Ok(Some(json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "error": {
                        "code": -32000,
                        "message": format!("Anomaly detection error: {}", e)
                    }
                }))),
            },
            McpTool::Query => match self.execute_query(arguments).await {
                Ok(result) => Ok(Some(json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": {
                        "content": [
                            {
                                "type": "text",
                                "text": result
                            }
                        ]
                    }
                }))),
                Err(e) => Ok(Some(json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "error": {
                        "code": -32000,
                        "message": format!("Query error: {}", e)
                    }
                }))),
            },
            McpTool::ExtractFeatures => match self.execute_extract_features(arguments).await {
                Ok(result) => Ok(Some(json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": {
                        "content": [
                            {
                                "type": "text",
                                "text": result
                            }
                        ]
                    }
                }))),
                Err(e) => Ok(Some(json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "error": {
                        "code": -32000,
                        "message": format!("Feature extraction error: {}", e)
                    }
                }))),
            },
            McpTool::AddEvent => Ok(Some(tool_reply(
                id,
                "add_event",
                self.add_event(arguments).await,
            ))),
            McpTool::RemoveEvents => Ok(Some(tool_reply(
                id,
                "remove_events",
                self.remove_events(arguments).await,
            ))),
            McpTool::RunChecks => Ok(Some(tool_reply(
                id,
                "run_checks",
                self.run_checks(arguments).await,
            ))),
            McpTool::ViewerLink => Ok(Some(tool_reply(
                id,
                "viewer_link",
                self.viewer_link(arguments),
            ))),
            McpTool::Unknown(name) => Ok(Some(json!({
                "jsonrpc": "2.0",
                "id": id,
                "error": {
                    "code": -32601,
                    "message": format!("Unknown tool: {}", name)
                }
            }))),
        }
    }

    /// Describe a recording file and return its metadata
    async fn describe_recording(
        &self,
        arguments: &Value,
    ) -> Result<String, Box<dyn std::error::Error>> {
        let parquet_file = arguments
            .get("parquet_file")
            .and_then(|f| f.as_str())
            .ok_or("Missing parquet_file")?;

        // No `exists()` check here: `open_source_with_pool_labeled` makes it,
        // so both front ends report a missing file with one message instead
        // of the server saying "Recording file not found" and the CLI
        // surfacing the decoder's "No such file or directory (os error 2)".
        let path = Path::new(parquet_file);
        let selector = Self::selector_of(arguments)?;
        // The CLI's own text, not `get_reader_selected` + `format_recording_info`.
        // With no selector a multi-recording archive is LISTED here rather
        // than refused, and `describe_recording` is where an agent starts, so
        // the server answering "pick one, here they are" is the behavior that
        // has to match. Reproducing that branch here instead is how the two
        // paths diverged the first time.
        //
        // The cost is that this one tool bypasses the reader cache and the
        // shared pool (`describe_recording_output` opens with a pool of its
        // own). It is a metadata read called once or twice a session, so a
        // separate open is worth strict parity with the CLI — and it is one
        // open, not two: the listing decision and the reader now come out of
        // the same call.
        // `Json`: every selector this renders is going back to an MCP client,
        // which has no `--recording` flag to type — it sends a `recording`
        // object in the tool call. This tool's schema is what points an agent
        // here to discover the arms, so CLI syntax would end the discovery
        // path in an instruction the client cannot follow.
        let output = crate::mcp::describe_recording_output(
            path,
            &selector,
            crate::mcp::SelectorSyntax::Json,
        )?;
        Ok(output)
    }

    /// Read the optional `recording` object from a tool call's arguments.
    ///
    /// Absent means "no selector", which is not the same as "any recording":
    /// over a multi-recording archive it resolves as ambiguous and the caller
    /// is told to choose. That is the point — the alternative is answering
    /// from an arm nobody named.
    fn selector_of(
        arguments: &Value,
    ) -> Result<crate::mcp::RecordingSelector, Box<dyn std::error::Error>> {
        match arguments.get("recording") {
            // An explicit `null` is an ABSENT selector, not a malformed one.
            // Many MCP clients and LLM tool-call serializers spell an omitted
            // optional property as `"recording": null`, and `get` hands that
            // back as `Some(Value::Null)`; passing it to `from_json` would
            // fail a valid single-recording call with "recording must be an
            // object of label key to value".
            None | Some(serde_json::Value::Null) => Ok(crate::mcp::RecordingSelector::default()),
            Some(v) => Ok(crate::mcp::RecordingSelector::from_json(v)?),
        }
    }

    /// Load or get a cached reader for `parquet_file`, honoring `selector`.
    async fn get_reader_selected(
        &self,
        parquet_file: &str,
        selector: &crate::mcp::RecordingSelector,
    ) -> Result<Arc<dyn metriken_query::MetricsSource>, Box<dyn std::error::Error>> {
        self.get_reader_with_provenance(parquet_file, selector, true)
            .await
            .map(|(reader, _)| reader)
    }

    /// As `get_reader_selected`, also reporting what the open determined
    /// about the recording's provenance — needed only by `extract_features`,
    /// whose sampler attribution depends on it. `combined_ok` as for
    /// `mcp::open_source_with_pool_labeled`: false for `extract_features`.
    async fn get_reader_with_provenance(
        &self,
        parquet_file: &str,
        selector: &crate::mcp::RecordingSelector,
        combined_ok: bool,
    ) -> Result<
        (
            Arc<dyn metriken_query::MetricsSource>,
            crate::analysis::extract::Provenance,
        ),
        Box<dyn std::error::Error>,
    > {
        self.resolve_reader(parquet_file, selector, combined_ok)
            .await
            .map(|r| (r.source, r.provenance))
    }

    /// The reader for `parquet_file` and `selector`, from the cache or a new
    /// open, with what the open determined about it.
    async fn resolve_reader(
        &self,
        parquet_file: &str,
        selector: &crate::mcp::RecordingSelector,
        combined_ok: bool,
    ) -> Result<CachedReader, Box<dyn std::error::Error>> {
        let path_key = cache_path(parquet_file);
        let key = (path_key.clone(), selector.clone());
        {
            let cache = self.reader_cache.read().unwrap();
            if let Some(hit) = cache.get(&key).filter(|hit| combined_ok || !hit.combined) {
                return Ok(hit.clone());
            }
        }

        // A missing file is reported by the opener (one message for both
        // front ends), not pre-checked here.
        let path = Path::new(parquet_file);

        // The same open the one-shot CLI uses — including the selector, and
        // the refusal of a multi-recording archive that names none. Server
        // mode is what an AI agent actually drives, so any behavior added on
        // only one of the two paths diverges exactly as the first
        // multi-recording refusal did: the CLI refused while the server
        // answered `extract_features` with every metric `NoData` over a
        // 2-recording archive. `open_source_with_pool_labeled` also does the
        // `.rez`-vs-parquet dispatch by content, so it replaces the whole
        // branch.
        let opened = crate::mcp::open_source_with_pool_labeled(
            path,
            Arc::clone(&self.pool),
            selector,
            crate::mcp::SelectorSyntax::Json,
            combined_ok,
        )?;
        let provenance = opened.provenance();
        let combined = !opened.combined.is_empty();
        let errata = opened.errata;
        let health = opened.health;
        let reader = opened.reader;
        let identity = opened.labels.clone();

        let mut cache = self.reader_cache.write().unwrap();
        // Distinct selectors can name the SAME recording (`source=redis` and
        // `host=web-01 source=redis`), and an LLM client will emit both across
        // a session. Collapse them onto one reader by the recording's own
        // identity so the archive is not retained once per spelling. Matching
        // on the path too: an identity is only meaningful within one file, and
        // an archive with no labels at all has the empty map as its identity.
        let source = cache
            .iter()
            .find(|((p, _), c)| *p == path_key && c.identity == identity && c.combined == combined)
            .map(|(_, c)| Arc::clone(&c.source))
            .unwrap_or(reader);
        let entry = CachedReader {
            identity,
            source,
            provenance,
            combined,
            errata,
            health,
        };
        cache.insert(key, entry.clone());

        Ok(entry)
    }

    /// Analyze correlation between two metrics
    async fn analyze_correlation(
        &self,
        arguments: &Value,
    ) -> Result<String, Box<dyn std::error::Error>> {
        let parquet_file = arguments
            .get("parquet_file")
            .and_then(|f| f.as_str())
            .ok_or("Missing parquet_file")?;

        let metric1 = arguments
            .get("metric1")
            .and_then(|m| m.as_str())
            .ok_or("Missing metric1")?;

        let metric2 = arguments
            .get("metric2")
            .and_then(|m| m.as_str())
            .ok_or("Missing metric2")?;

        let selector = Self::selector_of(arguments)?;
        let reader = self.get_reader_selected(parquet_file, &selector).await?;

        use crate::mcp::correlation::{calculate_correlation, format_correlation_result};

        let result = calculate_correlation(reader.as_ref(), metric1, metric2)?;
        Ok(format_correlation_result(&result))
    }

    /// Describe all metrics available in a parquet file
    async fn describe_metrics(
        &self,
        arguments: &Value,
    ) -> Result<String, Box<dyn std::error::Error>> {
        let parquet_file = arguments
            .get("parquet_file")
            .and_then(|f| f.as_str())
            .ok_or("Missing parquet_file")?;

        let selector = Self::selector_of(arguments)?;
        let resolved = self.resolve_reader(parquet_file, &selector, true).await?;

        use crate::mcp::describe_metrics::format_metrics_description;
        Ok(format_metrics_description(
            resolved.source.as_ref(),
            &resolved.errata,
            &resolved.health,
            resolved.combined,
        ))
    }

    /// Detect anomalies in time series data
    async fn detect_anomalies(
        &self,
        arguments: &Value,
    ) -> Result<String, Box<dyn std::error::Error>> {
        let parquet_file = arguments
            .get("parquet_file")
            .and_then(|f| f.as_str())
            .ok_or("Missing parquet_file")?;

        let query = arguments
            .get("query")
            .and_then(|q| q.as_str())
            .ok_or("Missing query")?;

        let selector = Self::selector_of(arguments)?;
        let reader = self.get_reader_selected(parquet_file, &selector).await?;

        use crate::mcp::anomaly_detection::{detect_anomalies, format_anomaly_detection_result};

        let result = detect_anomalies(reader.as_ref(), query)?;
        Ok(format_anomaly_detection_result(&result))
    }

    /// Execute a PromQL query and return results as JSON
    async fn execute_query(&self, arguments: &Value) -> Result<String, Box<dyn std::error::Error>> {
        let parquet_file = arguments
            .get("parquet_file")
            .and_then(|f| f.as_str())
            .ok_or("Missing parquet_file")?;

        let query = arguments
            .get("query")
            .and_then(|q| q.as_str())
            .ok_or("Missing query")?;

        // An argument sent as null is absent, as add_event reads one.
        let arg = |key: &str| arguments.get(key).filter(|v| !v.is_null());
        let instant = |key: &str| {
            arg(key)
                .map(|v| super::window::instant_of_value(v, key))
                .transpose()
        };
        let start = instant("start")?;
        let end = instant("end")?;
        let step = arg("step")
            .map(|v| duration_ns_of(v, "step").map(|ns| ns as f64 / 1e9))
            .transpose()?;
        let points = arg("points")
            .map(super::window::points_of_value)
            .transpose()?
            .unwrap_or(super::window::DEFAULT_POINTS);
        let band = arg("band")
            .map(super::window::band_of_value)
            .transpose()?
            .unwrap_or([0.25, 0.75]);
        let summarize = match arg("summarize") {
            None => false,
            Some(Value::Bool(b)) => *b,
            Some(_) => return Err("summarize must be true or false".into()),
        };
        let above = match arg("above") {
            None => None,
            Some(v) => Some(
                v.as_f64()
                    .filter(|t| t.is_finite())
                    .ok_or("above must be a finite number")?,
            ),
        };
        if above.is_some() && !summarize {
            return Err("above applies to a summary; set summarize to true".into());
        }

        let selector = Self::selector_of(arguments)?;
        let reader = self.get_reader_selected(parquet_file, &selector).await?;
        let window = super::window::resolve(reader.time_range(), start, end, step)?;
        let result = super::window::query(reader.as_ref(), query, &window)?;

        if summarize {
            let summary = super::window::summary_json(&result, &window, above)?;
            return Ok(serde_json::to_string_pretty(&summary)?);
        }
        Ok(dashboard::display_json::encode_query_json(
            reader.as_ref(),
            &result,
            window.read_start,
            window.covered_end,
            window.step,
            &metriken_query::DisplayOptions {
                budget: points,
                band,
                ..Default::default()
            },
        )?)
    }

    /// Extract structured features from a recording and return the overview
    /// record as JSON
    async fn execute_extract_features(
        &self,
        arguments: &Value,
    ) -> Result<String, Box<dyn std::error::Error>> {
        let parquet_file = arguments
            .get("parquet_file")
            .and_then(|f| f.as_str())
            .ok_or("Missing parquet_file")?;

        let selector = Self::selector_of(arguments)?;
        let (reader, provenance) = self
            .get_reader_with_provenance(parquet_file, &selector, false)
            .await?;
        let record = crate::analysis::extract::extract(reader.as_ref(), provenance)?;
        Ok(serde_json::to_string_pretty(&record)?)
    }

    /// Drop every cached reader of `parquet_file`: a write changed the
    /// recording's metadata, and a reader opened before it would report the
    /// old events (and KPIs) to the next tool call.
    fn evict(&self, parquet_file: &str) {
        let path = cache_path(parquet_file);
        let mut cache = self.reader_cache.write().unwrap();
        cache.retain(|(p, _), _| *p != path);
    }

    /// Drop every cached reader of the file a write reads and of the file
    /// it writes, before it runs: a reader holds the archive from open
    /// until drop, and dendro refuses to open a held archive for writing.
    fn evict_for_write(&self, parquet_file: &str, output: Option<&str>) {
        self.evict(parquet_file);
        if let Some(output) = output {
            self.evict(output);
        }
    }

    /// `add_event`: build one `Event` from the arguments and append it to
    /// the recording the selector names.
    async fn add_event(&self, arguments: &Value) -> Result<String, Box<dyn std::error::Error>> {
        let parquet_file = arguments
            .get("parquet_file")
            .and_then(|f| f.as_str())
            .ok_or("Missing parquet_file")?;
        let selector = Self::selector_of(arguments)?;
        let timestamp = timestamp_ns_of(arguments.get("timestamp").ok_or("Missing timestamp")?)?;
        let description = opt_str(arguments, "description")?.ok_or("Missing description")?;
        let duration_ns = match arguments.get("duration") {
            None | Some(Value::Null) => None,
            Some(v) => Some(duration_ns_of(v, "duration")?),
        };
        let id = opt_str(arguments, "id")?
            .unwrap_or_else(|| format!("mcp:{}", crate::agent::epoch::mint()));
        let event = crate::viewer::Event {
            timestamp,
            description,
            kind: opt_str(arguments, "kind")?,
            details: opt_str(arguments, "details")?,
            // Agent-authored unless the caller says otherwise, so a person can
            // filter (or `remove_events` by source) what the agent wrote.
            source: Some(opt_str(arguments, "source")?.unwrap_or_else(|| "mcp".to_string())),
            node: opt_str(arguments, "node")?,
            instance: opt_str(arguments, "instance")?,
            labels: Default::default(),
            duration_ns,
            id: Some(id.clone()),
            chart_id: None,
        };
        let output = opt_str(arguments, "output")?;
        self.evict_for_write(parquet_file, output.as_deref());
        let report = crate::parquet_tools::events::add_events_selected(
            Path::new(parquet_file),
            output.as_deref().map(Path::new),
            &selector,
            vec![event],
            env!("CARGO_BIN_NAME"),
        )?;
        self.evict(output.as_deref().unwrap_or(parquet_file));
        let outcome = if report.counts.new > 0 {
            "added"
        } else if report.counts.updated > 0 {
            "updated"
        } else {
            "unchanged (an event with this id was already present)"
        };
        Ok(serde_json::to_string_pretty(&json!({
            "id": id,
            "timestamp_ns": timestamp,
            "duration_ns": duration_ns,
            "outcome": outcome,
            "recording": report.recording,
            "events_in_recording": report.total,
            "file": output.as_deref().unwrap_or(parquet_file),
            // The writer's own line, after the line saying what a legacy
            // input was converted to.
            "report": report.report,
        }))?)
    }

    /// `remove_events`: mutating, so only with the flag.
    async fn remove_events(&self, arguments: &Value) -> Result<String, Box<dyn std::error::Error>> {
        if !self.options.allow_mutating {
            return Err(mutating_refused("remove_events").into());
        }
        let parquet_file = arguments
            .get("parquet_file")
            .and_then(|f| f.as_str())
            .ok_or("Missing parquet_file")?;
        let selector = Self::selector_of(arguments)?;
        let ids: Vec<String> = match arguments.get("ids") {
            None | Some(Value::Null) => Vec::new(),
            Some(Value::Array(items)) => items
                .iter()
                .map(|v| v.as_str().map(str::to_string).ok_or("ids must be strings"))
                .collect::<Result<_, _>>()?,
            Some(_) => return Err("ids must be an array of strings".into()),
        };
        let filter = crate::parquet_tools::events::RemoveFilter {
            ids,
            kind: opt_str(arguments, "kind")?,
            source: opt_str(arguments, "source")?,
        };
        let output = opt_str(arguments, "output")?;
        self.evict_for_write(parquet_file, output.as_deref());
        let report = crate::parquet_tools::events::remove_events_selected(
            Path::new(parquet_file),
            output.as_deref().map(Path::new),
            &selector,
            &filter,
            env!("CARGO_BIN_NAME"),
        )?;
        self.evict(output.as_deref().unwrap_or(parquet_file));
        Ok(serde_json::to_string_pretty(&json!({
            "removed": report.removed,
            "recording": report.recording,
            "events_in_recording": report.total,
            "file": output.as_deref().unwrap_or(parquet_file),
            "report": report.report,
        }))?)
    }

    /// `run_checks`: the same evaluation as `rezolus recording check`,
    /// returned as JSON; with `annotate` the verdicts are written too.
    async fn run_checks(&self, arguments: &Value) -> Result<String, Box<dyn std::error::Error>> {
        let parquet_file = arguments
            .get("parquet_file")
            .and_then(|f| f.as_str())
            .ok_or("Missing parquet_file")?;
        let selector = Self::selector_of(arguments)?;
        let override_ext: Option<crate::viewer::ServiceExtension> = match arguments.get("queries") {
            None | Some(Value::Null) => None,
            Some(v @ Value::Object(_)) => Some(
                serde_json::from_value(v.clone())
                    .map_err(|e| format!("queries is not a ServiceExtension object: {e}"))?,
            ),
            Some(_) => return Err("queries must be a ServiceExtension object".into()),
        };
        let annotate = match arguments.get("annotate") {
            None | Some(Value::Null) => false,
            Some(Value::Bool(b)) => *b,
            Some(_) => return Err("annotate must be a boolean".into()),
        };
        let path = Path::new(parquet_file);
        let registry = crate::viewer::load_template_registry(None);
        let run = crate::parquet_tools::check::run_checks(
            path,
            &selector,
            override_ext.as_ref(),
            &registry,
            env!("CARGO_BIN_NAME"),
        )?;
        for notice in &run.notices {
            crate::viewer::metadata::warn_once(notice.clone());
        }
        if run.checks_seen == 0 {
            return Ok(serde_json::to_string_pretty(&json!({
                "checks": [],
                "summary": run.summary(),
                "message": run.nothing_to_run(path, override_ext.is_some(), "queries"),
            }))?);
        }
        let mut annotated: Option<String> = None;
        if annotate {
            let n: usize = run.per_recording_events.iter().map(Vec::len).sum();
            annotated = Some(if n == 0 {
                "nothing to annotate: no violation windows".to_string()
            } else {
                let output = opt_str(arguments, "output")?;
                self.evict_for_write(parquet_file, output.as_deref());
                let line = crate::parquet_tools::check::annotate_events(
                    path,
                    output.as_deref().map(Path::new),
                    run.per_recording_events.clone(),
                    env!("CARGO_BIN_NAME"),
                )?;
                self.evict(output.as_deref().unwrap_or(parquet_file));
                line
            });
        }
        Ok(serde_json::to_string_pretty(&json!({
            "checks": run.results,
            "summary": run.summary(),
            "exit_code": run.exit_code(),
            "annotated": annotated,
        }))?)
    }

    /// `viewer_link`: pure formatting; no recording is opened.
    fn viewer_link(&self, arguments: &Value) -> Result<String, Box<dyn std::error::Error>> {
        let spec = crate::mcp::link::LinkSpec::from_args(arguments)?;
        let base = match opt_str(arguments, "viewer_url")? {
            Some(b) => Some(crate::mcp::link::validate_base(&b)?),
            None => self.options.viewer_url.clone(),
        };
        let link = spec.link(base.as_deref());
        Ok(serde_json::to_string_pretty(&json!({
            "fragment": link.fragment,
            "query": link.query,
            "url": link.url,
            "note": if link.url.is_none() {
                "no viewer address is known: open the viewer and append query + fragment to its address, or pass viewer_url (or start the server with --viewer-url)"
            } else {
                "opens a running rezolus viewer at this address; the hash picks the section, the query string the view"
            },
        }))?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use metriken_query::QueryResult;

    #[test]
    fn test_mcp_tool_from_str_query() {
        assert!(matches!(McpTool::from("query"), McpTool::Query));
    }

    #[test]
    fn test_mcp_tool_from_str_extract_features() {
        assert!(matches!(
            McpTool::from("extract_features"),
            McpTool::ExtractFeatures
        ));
    }

    #[test]
    fn test_mcp_tool_from_str_unknown() {
        assert!(matches!(McpTool::from("nonexistent"), McpTool::Unknown(_)));
    }

    #[tokio::test]
    async fn test_execute_query_missing_parquet_file() {
        let server = Server::new();
        let args = json!({"query": "cpu_cores"});
        let result = server.execute_query(&args).await;
        assert!(result.is_err());
        assert!(result
            .unwrap_err()
            .to_string()
            .contains("Missing parquet_file"));
    }

    #[tokio::test]
    async fn test_execute_query_missing_query() {
        let server = Server::new();
        let args = json!({"parquet_file": "/some/file.parquet"});
        let result = server.execute_query(&args).await;
        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("Missing query"));
    }

    #[tokio::test]
    async fn test_execute_query_nonexistent_file() {
        let server = Server::new();
        let args = json!({
            "parquet_file": "/nonexistent/file.parquet",
            "query": "cpu_cores"
        });
        let result = server.execute_query(&args).await;
        assert!(result.is_err());
    }

    /// Server mode must refuse a multi-recording archive exactly as the
    /// one-shot CLI does.
    ///
    /// This is the half that was missed the first time. The server had its
    /// own `detect_rez_format` + `open_with_pool` branch, so the CLI refused
    /// while the stdio server — the mode an AI agent actually drives —
    /// answered `extract_features` over a 2-recording archive with every
    /// metric `NoData`, empty correlations, and a `duration_s` that was the
    /// union of two unrelated timelines. Both paths now share
    /// `mcp::open_source_with_pool_labeled`.
    #[tokio::test]
    async fn get_reader_refuses_a_multi_recording_archive() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("ab.dendro");
        // `arm` makes it a comparison, which needs a selector; an archive of
        // one run is read combined (`a_one_run_archive_is_read_combined`).
        crate::mcp::tests::multi_recording_with_arms(
            &path,
            &["redis", "valkey"],
            &[Some("ab"), Some("ab")],
            &[true, true],
        );

        let server = Server::new();
        let err = server
            .get_reader_selected(
                path.to_str().unwrap(),
                &crate::mcp::RecordingSelector::default(),
            )
            .await
            .err()
            .expect("server mode must refuse it, not answer NoData for every metric")
            .to_string();
        assert!(
            err.contains("2 recordings"),
            "and must say why, as the CLI does: {err}"
        );
    }

    /// A `.rez` is refused, naming the upgrade.
    #[tokio::test]
    async fn get_reader_refuses_a_rez_with_the_upgrade() {
        let dir = tempfile::tempdir().unwrap();
        let rez_path = ::rez::fixtures::committed_rez("v3.rez", dir.path());
        let server = Server::new();
        let err = server
            .get_reader_selected(
                rez_path.to_str().unwrap(),
                &crate::mcp::RecordingSelector::default(),
            )
            .await
            .err()
            .unwrap()
            .to_string();
        assert!(err.contains("rezolus recording upgrade"), "{err}");
    }

    #[test]
    fn test_query_result_scalar_json_format() {
        let result = QueryResult::Scalar {
            result: (1704067200.0, 42.0),
            notices: Vec::new(),
        };
        let json = serde_json::to_string(&result).unwrap();
        assert!(json.contains("\"resultType\":\"scalar\""));
        assert!(json.contains("\"result\":[1704067200.0,42.0]"));
    }

    #[test]
    fn test_query_result_vector_json_format() {
        use metriken_query::Sample;
        use std::collections::HashMap;

        let mut metric = HashMap::new();
        metric.insert("__name__".to_string(), "cpu_cores".to_string());

        let result = QueryResult::Vector {
            result: vec![Sample::new(metric, (1704067200.0, 4.0))],
            notices: Vec::new(),
        };
        let json = serde_json::to_string(&result).unwrap();
        assert!(json.contains("\"resultType\":\"vector\""));
        assert!(json.contains("\"result\""));
        assert!(json.contains("\"metric\""));
        assert!(json.contains("\"value\""));
    }

    #[test]
    fn test_query_result_matrix_json_format() {
        use metriken_query::MatrixSample;
        use std::collections::HashMap;

        let mut metric = HashMap::new();
        metric.insert("__name__".to_string(), "cpu_cycles".to_string());

        let result = QueryResult::Matrix {
            result: vec![MatrixSample::new(
                metric,
                vec![(1704067200.0, 2.5e9), (1704067201.0, 2.6e9)],
            )],
            notices: Vec::new(),
        };
        let json = serde_json::to_string(&result).unwrap();
        assert!(json.contains("\"resultType\":\"matrix\""));
        assert!(json.contains("\"result\""));
        assert!(json.contains("\"metric\""));
        assert!(json.contains("\"values\""));
    }

    #[tokio::test]
    async fn the_server_honors_a_recording_selector() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("ab.dendro");
        crate::mcp::tests::multi_recording(&path, &["redis", "valkey"], &[true, true]);

        let server = Server::new();
        let args = serde_json::json!({
            "parquet_file": path.to_str().unwrap(),
            "recording": {"source": "valkey"}
        });
        let out = server
            .describe_recording(&args)
            .await
            .expect("a selector must work in server mode too");
        assert!(out.contains("Recording Information"), "{out}");
        // Not just "it opened something": the report must be ABOUT the arm
        // that was named. A handler that resolved the selector and then read
        // the other recording would still print a well-formed report.
        assert!(
            out.contains("valkey") && !out.contains("redis"),
            "the report must describe the named arm: {out}"
        );
    }

    /// The cache is keyed by path; two recordings from one archive must not
    /// collide. Without the recording in the key, the second request returns
    /// the first's reader and answers about the wrong arm.
    #[tokio::test]
    async fn two_recordings_of_one_archive_do_not_share_a_cache_entry() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("ab.dendro");
        crate::mcp::tests::multi_recording(&path, &["redis", "valkey"], &[true, true]);
        let p = path.to_str().unwrap();

        let server = Server::new();
        let redis = server
            .get_reader_selected(
                p,
                &crate::mcp::RecordingSelector::parse("--recording", ["source=redis".to_string()])
                    .unwrap(),
            )
            .await
            .unwrap();
        let valkey = server
            .get_reader_selected(
                p,
                &crate::mcp::RecordingSelector::parse("--recording", ["source=valkey".to_string()])
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(redis.metadata_get("source").as_deref(), Some("redis"));
        assert_eq!(
            valkey.metadata_get("source").as_deref(),
            Some("valkey"),
            "the second request must not be served the first's cached reader"
        );
    }

    /// Two selectors that name the SAME recording share one reader.
    ///
    /// The cache is keyed by the resolved recording's identity, not by the
    /// selector text, so `source=valkey` and `host=web-01 source=valkey` —
    /// which an LLM client will realistically emit for the same arm across
    /// two calls — do not each retain their own copy of the archive.
    #[tokio::test]
    async fn equivalent_selectors_share_one_reader() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("ab.dendro");
        crate::mcp::tests::multi_recording(&path, &["redis", "valkey"], &[true, true]);
        let p = path.to_str().unwrap();

        let server = Server::new();
        let narrow = server
            .get_reader_selected(
                p,
                &crate::mcp::RecordingSelector::parse("--recording", ["source=valkey".to_string()])
                    .unwrap(),
            )
            .await
            .unwrap();
        let wide = server
            .get_reader_selected(
                p,
                &crate::mcp::RecordingSelector::parse(
                    "--recording",
                    ["source=valkey".to_string(), "host=web-01".to_string()],
                )
                .unwrap(),
            )
            .await
            .unwrap();
        assert!(
            Arc::ptr_eq(&narrow, &wide),
            "two selectors naming one recording must not retain two readers"
        );
    }

    /// Two recordings whose OLD flattened identity would collide must not
    /// share a cached reader.
    ///
    /// The dedup once rendered a recording's labels to a `\u{1}`-joined `k=v`
    /// string, which aliases: `{x: "a\u{1}y=b"}` and `{x: "a", y: "b"}` render
    /// the same bytes, so the second lookup would return the first's reader and
    /// answer about the wrong recording. Keying on the label MAP cannot alias.
    /// Reachable only with an operator-chosen label value carrying a `\u{1}` —
    /// nobody types it by accident, but it is the same wrong-answer-looking-
    /// right species this arc kept closing behind unusual inputs.
    #[tokio::test]
    async fn recordings_whose_flattened_identity_collides_do_not_share_a_reader() {
        use std::collections::BTreeMap;
        let a: BTreeMap<String, String> = [("x".to_string(), "a\u{1}y=b".to_string())]
            .into_iter()
            .collect();
        let b: BTreeMap<String, String> = [
            ("x".to_string(), "a".to_string()),
            ("y".to_string(), "b".to_string()),
        ]
        .into_iter()
        .collect();
        // Precondition: the OLD identity, each `k=v` joined by `\u{1}`,
        // really would have conflated them.
        let flattened = |m: &BTreeMap<String, String>| {
            m.iter()
                .map(|(k, v)| format!("{k}={v}"))
                .collect::<Vec<_>>()
                .join("\u{1}")
        };
        assert_eq!(
            flattened(&a),
            flattened(&b),
            "fixture must actually exercise the aliasing the fix removes",
        );

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("collide.dendro");
        crate::mcp::tests::multi_recording_with_labels(&path, &[a, b]);
        let p = path.to_str().unwrap();

        let server = Server::new();
        // Select each uniquely: `y=b` names only B, the whole odd value names A.
        let ra = server
            .get_reader_selected(
                p,
                &crate::mcp::RecordingSelector::parse("--recording", ["x=a\u{1}y=b".to_string()])
                    .unwrap(),
            )
            .await
            .unwrap();
        let rb = server
            .get_reader_selected(
                p,
                &crate::mcp::RecordingSelector::parse("--recording", ["y=b".to_string()]).unwrap(),
            )
            .await
            .unwrap();
        assert!(
            !Arc::ptr_eq(&ra, &rb),
            "two distinct recordings must not be conflated by a flattened identity"
        );
    }

    /// Every selector the SERVER renders must be in the syntax an MCP client
    /// can actually send.
    ///
    /// The client has no `--recording` flag — its interface is
    /// `{"recording": {"source": "redis"}}` — so a listing that says
    /// `select with: --recording source=redis` hands an agent an instruction
    /// it cannot follow. `describe_recording` is where the schema explicitly
    /// sends an agent to discover the arms ("Call describe_recording without
    /// it first to list them"), so that path ending in unusable syntax is a
    /// dead end from "I can't read this archive" onward.
    #[tokio::test]
    async fn server_listings_render_the_json_selector_not_the_cli_flag() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("ab.dendro");
        crate::mcp::tests::multi_recording(&path, &["redis", "valkey"], &[true, true]);
        let args = json!({"parquet_file": path.to_str().unwrap()});

        let server = Server::new();
        let listing = server
            .describe_recording(&args)
            .await
            .expect("no selector lists the arms");
        assert!(
            !listing.contains("--recording"),
            "the MCP client has no flags to type: {listing}"
        );
        assert!(
            listing.contains(r#"recording {"source": "redis"}"#),
            "it must render the tool argument the client can send: {listing}"
        );
    }

    /// `describe_metrics` prints errata from the cached open as well as a new
    /// one: the second call is answered from the reader cache.
    #[tokio::test]
    async fn describe_metrics_reports_errata_from_the_cache() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("old.dendro");
        rez::fixtures::one_run(
            &path,
            &[rez::fixtures::Recording {
                labels: &[("source", "rezolus")],
                metadata: &[("source", "rezolus"), ("version", "5.19.1")],
                cpus: 1,
                busy_ns: 1,
                counter: Some(("network_packets", 10)),
            }],
        );
        let args = json!({ "parquet_file": path.to_str().unwrap() });
        let server = Server::new();
        for _ in 0..2 {
            let out = server.describe_metrics(&args).await.unwrap();
            assert!(
                out.contains("  Erratum: misleading (recorded by an agent before 5.20.1-alpha.3)"),
                "{out}"
            );
        }
        assert_eq!(server.reader_cache.read().unwrap().len(), 1);
    }

    /// `describe_metrics` marks a metric of a sampler that was not active and
    /// healthy, from the cached open as well as a new one.
    #[tokio::test]
    async fn describe_metrics_marks_an_unhealthy_samplers_metrics() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("health.dendro");
        rez::fixtures::one_run(
            &path,
            &[rez::fixtures::Recording {
                labels: &[("source", "rezolus")],
                metadata: &[
                    ("source", "rezolus"),
                    (
                        "sampler_status",
                        r#"[{"name":"cpu_usage","state":"failed","error":"no PMU"}]"#,
                    ),
                ],
                cpus: 1,
                busy_ns: 1,
                counter: None,
            }],
        );
        let args = json!({ "parquet_file": path.to_str().unwrap() });
        let server = Server::new();
        for _ in 0..2 {
            let out = server.describe_metrics(&args).await.unwrap();
            assert!(
                out.contains(
                    "  Sampler health: cpu_usage failed when the recorder \
                     connected; its values may be unmeasured or stale"
                ),
                "{out}"
            );
        }
        assert_eq!(server.reader_cache.read().unwrap().len(), 1);
    }

    /// The server reads an archive of one run combined for every tool but
    /// `extract_features`, which asks for a recording even after a combined
    /// reader of the same file is cached.
    #[tokio::test]
    async fn a_one_run_archive_is_read_combined_except_by_extract_features() {
        let dir = tempfile::tempdir().unwrap();
        let path = crate::viewer::combined_test::two_hosts(dir.path());
        let p = path.to_str().unwrap();
        let server = Server::new();
        let reader = server
            .get_reader_selected(p, &crate::mcp::RecordingSelector::default())
            .await
            .expect("one run opens combined");
        assert_eq!(reader.counter_labels("cpu_usage").len(), 3);
        let err = server
            .execute_extract_features(&json!({ "parquet_file": p }))
            .await
            .expect_err("extract_features reads one recording")
            .to_string();
        assert!(err.contains("2 recordings with data"), "{err}");
    }

    /// ...and so must every error the server returns, not just the listing.
    #[tokio::test]
    async fn server_errors_render_the_json_selector_not_the_cli_flag() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("ab.dendro");
        crate::mcp::tests::multi_recording_with_arms(
            &path,
            &["redis", "valkey"],
            &[Some("ab"), Some("ab")],
            &[true, true],
        );
        let p = path.to_str().unwrap();
        let server = Server::new();

        // No selector: ambiguous over both arms of the comparison.
        let ambiguous = server
            .get_reader_selected(p, &crate::mcp::RecordingSelector::default())
            .await
            .err()
            .expect("a 2-recording archive must be refused")
            .to_string();
        assert!(!ambiguous.contains("--recording"), "{ambiguous}");
        assert!(
            ambiguous.contains(r#"recording {"source": "redis"}"#),
            "{ambiguous}"
        );

        // A selector that names nothing: the echo of the selector itself must
        // be in the client's syntax too.
        let no_match = server
            .get_reader_selected(
                p,
                &crate::mcp::RecordingSelector::parse("--recording", ["source=nope".to_string()])
                    .unwrap(),
            )
            .await
            .err()
            .expect("source=nope names no arm")
            .to_string();
        assert!(!no_match.contains("--recording"), "{no_match}");
        assert!(
            no_match.contains(r#"recording {"source": "nope"}"#),
            "the echoed selector must be pasteable as a tool argument: {no_match}"
        );
    }

    /// An explicit `"recording": null` means "no selector", not an error.
    ///
    /// Many MCP clients and LLM tool-call serializers emit an explicit null
    /// for an omitted optional property. `arguments.get("recording")` returns
    /// `Some(Value::Null)` for that, which `from_json` rejects as "must be an
    /// object" — turning a perfectly valid single-recording call into a hard
    /// failure for a client that did nothing wrong.
    #[tokio::test]
    async fn an_explicit_null_recording_means_no_selector() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("one.dendro");
        crate::mcp::tests::multi_recording(&path, &["redis"], &[true]);

        let server = Server::new();
        let args = json!({"parquet_file": path.to_str().unwrap(), "recording": null});
        let out = server
            .describe_recording(&args)
            .await
            .expect("an explicit null is an omitted selector, not a bad one");
        assert!(out.contains("Recording Information"), "{out}");
    }

    /// The missing-file message is the opener's, so it is the same one the
    /// CLI prints (see `a_missing_file_says_so_rather_than_failing_in_the_decoder`).
    #[tokio::test]
    async fn a_missing_file_reports_the_same_way_as_the_cli() {
        let server = Server::new();
        let err = server
            .get_reader_selected(
                "/nonexistent/does-not-exist.rez",
                &crate::mcp::RecordingSelector::default(),
            )
            .await
            .err()
            .expect("a missing file cannot open")
            .to_string();
        assert!(err.contains("Recording file not found"), "{err}");
    }

    /// A handler that honors `recording` is invisible if the schema never
    /// advertises it: an MCP client sends only what the schema declares, so a
    /// tool missing the property would leave an agent unable to name an arm
    /// and told only that the archive holds two.
    #[tokio::test]
    async fn every_tool_schema_advertises_the_recording_argument() {
        // With the flag, so the mutating tier is under the same check.
        let mut server = Server::with_options(ServerOptions {
            allow_mutating: true,
            ..Default::default()
        });
        let listing = server
            .handle_message(json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list"}))
            .await
            .unwrap()
            .expect("tools/list must answer");
        let tools = listing["result"]["tools"].as_array().unwrap().clone();
        assert_eq!(
            tools.len(),
            10,
            "six read tools, three additive, one mutating must be listed"
        );
        for tool in tools {
            let name = tool["name"].as_str().unwrap();
            // viewer_link opens no recording, so it has no selector to take.
            if name == "viewer_link" {
                continue;
            }
            let props = &tool["inputSchema"]["properties"];
            assert!(
                props.get("recording").is_some(),
                "{name} does not advertise a recording selector"
            );
            // Optional on purpose: a single-recording archive — the common
            // case — must stay callable without one.
            let required = tool["inputSchema"]["required"].as_array().unwrap();
            assert!(
                !required.iter().any(|r| r == "recording"),
                "{name} must not require a selector"
            );
        }
    }

    /// Trap 1, mechanized: EVERY handler that opens a reader has to pass the
    /// selector down. One that quietly dropped it would fall back to "no
    /// selector", which over a 2-recording archive is the ambiguity error —
    /// and that error is exactly what an agent would see instead of an answer.
    ///
    /// Asserting "not the ambiguity error" rather than "Ok" on purpose: some
    /// of these tools legitimately fail on a 3-row fixture (extract_features
    /// wants 10s of data), and that failure is not the one under test.
    #[tokio::test]
    async fn every_handler_honors_the_recording_selector() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("ab.dendro");
        crate::mcp::tests::multi_recording(&path, &["redis", "valkey"], &[true, true]);
        let p = path.to_str().unwrap();

        let server = Server::new();
        let args = json!({
            "parquet_file": p,
            "recording": {"source": "valkey"},
            "query": "cpu_cycles",
            "metric1": "cpu_cycles",
            "metric2": "cpu_cycles",
        });

        type Outcome = Result<String, Box<dyn std::error::Error>>;
        let outcomes: Vec<(&str, Outcome)> = vec![
            ("describe_recording", server.describe_recording(&args).await),
            (
                "analyze_correlation",
                server.analyze_correlation(&args).await,
            ),
            ("describe_metrics", server.describe_metrics(&args).await),
            ("detect_anomalies", server.detect_anomalies(&args).await),
            ("query", server.execute_query(&args).await),
            (
                "extract_features",
                server.execute_extract_features(&args).await,
            ),
        ];
        // Collected, not asserted in the loop: a handler-by-handler report is
        // what makes this useful when one of the six is missed, and asserting
        // eagerly would hide the other five behind the first.
        let dropped: Vec<&str> = outcomes
            .into_iter()
            .filter(|(_, outcome)| {
                outcome
                    .as_ref()
                    .err()
                    .is_some_and(|e| e.to_string().contains("recordings with data"))
            })
            .map(|(name, _)| name)
            .collect();
        assert!(
            dropped.is_empty(),
            "these handlers dropped the recording selector: {dropped:?}"
        );
    }

    // ── write tools ──────────────────────────────────────────────────────

    fn tool_names(server: &mut Server) -> Vec<String> {
        let rt = tokio::runtime::Runtime::new().unwrap();
        let reply = rt
            .block_on(
                server.handle_message(json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list"})),
            )
            .unwrap()
            .unwrap();
        reply["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["name"].as_str().unwrap().to_string())
            .collect()
    }

    /// Each source's events in the dendro archive at `path`.
    fn stored_events(path: &std::path::Path) -> Vec<Vec<crate::viewer::Event>> {
        dendro::archive::Archive::open(path)
            .unwrap()
            .read_sources()
            .unwrap()
            .into_iter()
            .map(|r| {
                r.meta
                    .metadata
                    .get(crate::parquet_metadata::KEY_EVENTS)
                    .map(|s| {
                        serde_json::from_str::<crate::viewer::Events>(s)
                            .unwrap()
                            .events
                    })
                    .unwrap_or_default()
            })
            .collect()
    }

    #[test]
    fn the_flag_decides_whether_mutating_tools_are_listed() {
        let mut off = Server::new();
        let names = tool_names(&mut off);
        assert!(names.contains(&"add_event".to_string()));
        assert!(names.contains(&"run_checks".to_string()));
        assert!(
            !names.contains(&"remove_events".to_string()),
            "a server without --allow-mutating must not advertise removals: {names:?}"
        );
        let mut on = Server::with_options(ServerOptions {
            allow_mutating: true,
            ..Default::default()
        });
        assert!(tool_names(&mut on).contains(&"remove_events".to_string()));
    }

    #[tokio::test]
    async fn a_mutating_call_without_the_flag_is_refused_naming_the_flag() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("one.dendro");
        crate::mcp::tests::multi_recording(&path, &["redis"], &[true]);
        let mut server = Server::new();
        let reply = server
            .handle_message(json!({
                "jsonrpc": "2.0", "id": 7, "method": "tools/call",
                "params": {"name": "remove_events", "arguments": {"parquet_file": path.to_str().unwrap(), "kind": "x"}}
            }))
            .await
            .unwrap()
            .unwrap();
        let msg = reply["error"]["message"].as_str().unwrap();
        assert!(msg.contains("--allow-mutating"), "{msg}");
        assert!(reply.get("result").is_none());
    }

    #[tokio::test]
    async fn add_event_lands_in_the_recording_and_is_idempotent_by_id() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("one.dendro");
        crate::mcp::tests::multi_recording(&path, &["redis"], &[true]);
        let server = Server::new();
        let args = json!({
            "parquet_file": path.to_str().unwrap(),
            "timestamp": "2026-09-28T14:03:11.250Z",
            "description": "p99 spike",
            "kind": "finding",
            "duration": "30s",
            "details": "sum(irate(x[1m])) doubled",
        });
        let out: Value = serde_json::from_str(&server.add_event(&args).await.unwrap()).unwrap();
        let id = out["id"].as_str().unwrap().to_string();
        assert!(id.starts_with("mcp:"), "{id}");
        assert_eq!(out["outcome"], "added");
        assert_eq!(out["events_in_recording"], 1);
        assert_eq!(out["duration_ns"], 30_000_000_000u64);

        let stored = stored_events(&path);
        assert_eq!(stored.len(), 1);
        let e = &stored[0][0];
        assert_eq!(e.id.as_deref(), Some(id.as_str()));
        assert_eq!(
            e.source.as_deref(),
            Some("mcp"),
            "agent-authored by default"
        );
        assert_eq!(e.kind.as_deref(), Some("finding"));
        assert_eq!(e.timestamp, 1_790_604_191_250_000_000);
        assert_eq!(e.duration_ns, Some(30_000_000_000));

        // Same id again: unchanged, not duplicated.
        let mut again = args.clone();
        again["id"] = Value::String(id.clone());
        let out2: Value = serde_json::from_str(&server.add_event(&again).await.unwrap()).unwrap();
        assert!(out2["outcome"].as_str().unwrap().starts_with("unchanged"));
        assert_eq!(stored_events(&path)[0].len(), 1);

        // Unix seconds as a number, and no duration: an instant.
        let mut instant = args.clone();
        instant["timestamp"] = json!(1_790_690_600.5);
        instant.as_object_mut().unwrap().remove("duration");
        let out3: Value = serde_json::from_str(&server.add_event(&instant).await.unwrap()).unwrap();
        assert_eq!(out3["timestamp_ns"], 1_790_690_600_500_000_000u64);
        assert!(out3["duration_ns"].is_null());
        assert_eq!(stored_events(&path)[0].len(), 2);
    }

    /// The same digits mean seconds as a number and nanoseconds as a string
    /// under `annotate --event`'s convention; the tool refuses the string
    /// form and the out-of-range number rather than storing an event fifty
    /// years off with no error.
    #[tokio::test]
    async fn add_event_refuses_ambiguous_timestamps_and_durations() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("one.dendro");
        crate::mcp::tests::multi_recording(&path, &["redis"], &[true]);
        let server = Server::new();
        let file = path.to_str().unwrap();
        let attempt = |ts: Value, dur: Option<Value>| {
            let mut a = json!({"parquet_file": file, "timestamp": ts, "description": "x"});
            if let Some(d) = dur {
                a["duration"] = d;
            }
            a
        };
        for (ts, dur, needle) in [
            (json!("1776804000"), None, "digit-only"),
            (json!(1_776_804_000_000_000_000u64), None, "year 2286"),
            // Between the old 1e11 bound and u64::MAX / 1e9 the cast saturated.
            (json!(20_000_000_000u64), None, "year 2286"),
            (json!(""), None, "empty"),
            (json!(1_776_804_000.0), Some(json!("30")), "digit-only"),
            (json!(1_776_804_000.0), Some(json!(2e9)), "31 years"),
            (json!(1_776_804_000.0), Some(json!(0)), "positive"),
        ] {
            let err = server
                .add_event(&attempt(ts.clone(), dur.clone()))
                .await
                .err()
                .unwrap_or_else(|| panic!("{ts} / {dur:?} must be refused"))
                .to_string();
            assert!(err.contains(needle), "{ts} / {dur:?}: {err}");
        }
        assert!(stored_events(&path)[0].is_empty(), "nothing was written");
        // The unambiguous forms still work: RFC 3339, seconds, humantime.
        server
            .add_event(&attempt(
                json!("2026-04-21T20:00:00Z"),
                Some(json!("1m30s")),
            ))
            .await
            .unwrap();
        server
            .add_event(&attempt(json!(1_776_804_000), Some(json!(90))))
            .await
            .unwrap();
        let stored = stored_events(&path);
        assert_eq!(stored[0].len(), 2);
        assert!(stored[0]
            .iter()
            .all(|e| e.duration_ns == Some(90_000_000_000)));
    }

    /// The cache is keyed by canonical path, so a write through one spelling
    /// evicts a reader opened through another.
    #[tokio::test]
    async fn a_write_through_another_spelling_of_the_path_evicts_too() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("one.dendro");
        crate::mcp::tests::multi_recording(&path, &["redis"], &[true]);
        let server = Server::new();
        // `dir/./one.rez` and `dir/one.rez` name one file.
        let dotted = dir.path().join(".").join("one.dendro");
        server
            .get_reader_selected(
                dotted.to_str().unwrap(),
                &crate::mcp::RecordingSelector::default(),
            )
            .await
            .unwrap();
        assert_eq!(server.reader_cache.read().unwrap().len(), 1);
        server
            .add_event(&json!({"parquet_file": path.to_str().unwrap(), "timestamp": 1.0, "description": "x"}))
            .await
            .unwrap();
        assert!(server.reader_cache.read().unwrap().is_empty());
    }

    #[tokio::test]
    async fn add_event_writes_only_the_selected_recording_and_refuses_an_ambiguous_one() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("ab.dendro");
        crate::mcp::tests::multi_recording(&path, &["redis", "valkey"], &[true, true]);
        let server = Server::new();
        let base = json!({
            "parquet_file": path.to_str().unwrap(),
            "timestamp": "2026-09-28T14:03:11Z",
            "description": "seen in valkey",
        });
        let err = server.add_event(&base).await.err().unwrap().to_string();
        assert!(
            err.contains("2 recordings"),
            "must list, never stamp every arm: {err}"
        );
        assert!(
            err.contains("\"source\": \"redis\"") || err.contains("source"),
            "{err}"
        );
        assert!(stored_events(&path).iter().all(Vec::is_empty));

        let mut chosen = base.clone();
        chosen["recording"] = json!({"source": "valkey"});
        let out: Value = serde_json::from_str(&server.add_event(&chosen).await.unwrap()).unwrap();
        assert_eq!(out["recording"]["source"], "valkey");
        let stored = stored_events(&path);
        assert!(stored[0].is_empty(), "redis untouched");
        assert_eq!(stored[1].len(), 1);
    }

    #[tokio::test]
    async fn remove_events_filters_by_id_kind_and_source_and_refuses_an_empty_filter() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("one.dendro");
        crate::mcp::tests::multi_recording(&path, &["redis"], &[true]);
        let server = Server::with_options(ServerOptions {
            allow_mutating: true,
            ..Default::default()
        });
        let file = path.to_str().unwrap();
        let add = |ts: &str, kind: &str, source: Option<&str>, id: &str| {
            let mut a = json!({"parquet_file": file, "timestamp": ts, "description": kind, "kind": kind, "id": id});
            if let Some(s) = source {
                a["source"] = Value::String(s.to_string());
            }
            a
        };
        server
            .add_event(&add("2026-09-28T14:00:00Z", "deploy", Some("ops"), "d1"))
            .await
            .unwrap();
        server
            .add_event(&add("2026-09-28T14:01:00Z", "finding", None, "f1"))
            .await
            .unwrap();
        server
            .add_event(&add("2026-09-28T14:02:00Z", "finding", None, "f2"))
            .await
            .unwrap();
        server
            .add_event(&add("2026-09-28T14:03:00Z", "finding", Some("ops"), "f3"))
            .await
            .unwrap();
        assert_eq!(stored_events(&path)[0].len(), 4);

        let err = server
            .remove_events(&json!({"parquet_file": file}))
            .await
            .err()
            .unwrap()
            .to_string();
        assert!(err.contains("--clear-events"), "{err}");

        // kind AND source: only the agent-written findings.
        let out: Value = serde_json::from_str(
            &server
                .remove_events(&json!({"parquet_file": file, "kind": "finding", "source": "mcp"}))
                .await
                .unwrap(),
        )
        .unwrap();
        assert_eq!(out["removed"], 2);
        assert_eq!(out["events_in_recording"], 2);
        let ids: Vec<String> = stored_events(&path)[0]
            .iter()
            .map(|e| e.id.clone().unwrap())
            .collect();
        assert_eq!(ids, vec!["d1", "f3"]);

        // By id.
        let out: Value = serde_json::from_str(
            &server
                .remove_events(&json!({"parquet_file": file, "ids": ["d1", "nope"]}))
                .await
                .unwrap(),
        )
        .unwrap();
        assert_eq!(out["removed"], 1);
        assert_eq!(stored_events(&path)[0].len(), 1);

        // Removing the last one drops the key rather than storing an empty list.
        server
            .remove_events(&json!({"parquet_file": file, "ids": ["f3"]}))
            .await
            .unwrap();
        let sources = dendro::archive::Archive::open(&path)
            .unwrap()
            .read_sources()
            .unwrap();
        assert!(!sources[0]
            .meta
            .metadata
            .contains_key(crate::parquet_metadata::KEY_EVENTS));
    }

    #[tokio::test]
    async fn run_checks_reports_nothing_to_run_or_each_verdict() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("one.dendro");
        crate::mcp::tests::multi_recording(&path, &["redis"], &[true]);
        let server = Server::new();
        let file = path.to_str().unwrap();

        let out: Value = serde_json::from_str(
            &server
                .run_checks(&json!({"parquet_file": file}))
                .await
                .unwrap(),
        )
        .unwrap();
        assert_eq!(out["checks"].as_array().unwrap().len(), 0);
        assert!(out["message"]
            .as_str()
            .unwrap()
            .contains("no checks to run"));

        // A check over a metric the fixture does not hold: the verdict is an
        // error naming the query, not a pass.
        let queries = json!({
            "service_name": "t",
            "kpis": [{
                "role": "q",
                "title": "absent",
                "query": "sum(irate(no_such_metric[1m]))",
                "type": "gauge",
                "check": {"above": 1.0}
            }]
        });
        let out: Value = serde_json::from_str(
            &server
                .run_checks(&json!({"parquet_file": file, "queries": queries, "annotate": true}))
                .await
                .unwrap(),
        )
        .unwrap();
        let checks = out["checks"].as_array().unwrap();
        assert_eq!(checks.len(), 1);
        assert_eq!(checks[0]["status"], "error");
        assert_eq!(out["summary"]["error"], 1);
        assert_eq!(out["exit_code"], 2);
        assert!(out["annotated"]
            .as_str()
            .unwrap()
            .contains("nothing to annotate"));

        let err = server
            .run_checks(&json!({"parquet_file": file, "queries": "kpis.json"}))
            .await
            .err()
            .unwrap()
            .to_string();
        assert!(err.contains("ServiceExtension object"), "{err}");
    }

    #[tokio::test]
    async fn a_write_evicts_the_cached_reader_for_that_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("one.dendro");
        crate::mcp::tests::multi_recording(&path, &["redis"], &[true]);
        let server = Server::new();
        let file = path.to_str().unwrap();
        server
            .get_reader_selected(file, &crate::mcp::RecordingSelector::default())
            .await
            .unwrap();
        assert_eq!(server.reader_cache.read().unwrap().len(), 1);
        server
            .add_event(&json!({"parquet_file": file, "timestamp": 1.0, "description": "x"}))
            .await
            .unwrap();
        assert!(
            server.reader_cache.read().unwrap().is_empty(),
            "a reader opened before the write would report the old events"
        );
    }

    /// A recording of `jobs` that is idle for 5 s, counts 100 a second for
    /// 10 s, then is idle for 5 s, one row a second, each half a second
    /// after a whole second as an agent's rows are off the step grid.
    fn idle_busy_idle(path: &std::path::Path) {
        use ::rez::fixtures::{counter, map, snap, write_dendro, Finish, Source, ANCHOR};
        let mut value = 0;
        let rows = (0..20u64)
            .map(|t| {
                if (5..15).contains(&t) {
                    value += 100;
                }
                let ts = ANCHOR + t * 1_000_000_000 + 500_000_000;
                let w = Some(metriken::Window::new(ts - 1_000_000, ts));
                (
                    snap(ts, vec![counter("jobs", "jobs", value, w)], vec![]),
                    ts,
                )
            })
            .collect();
        write_dendro(
            path,
            &[Source {
                labels: map(&[("source", "rezolus")]),
                metadata: map(&[("source", "rezolus")]),
                rows,
            }],
            None,
            Finish::Finalized,
        );
    }

    /// `summarize` with `above` gives the busy seconds' rate, where a mean
    /// over the whole recording is diluted by the idle ones; `start`/`end`
    /// and `step` cut the points a plain query returns.
    #[tokio::test]
    async fn query_summarizes_the_busy_seconds_of_a_window() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("jobs.dendro");
        idle_busy_idle(&path);
        let server = Server::new();
        let file = path.to_str().unwrap();
        let start = ::rez::fixtures::ANCHOR as f64 / 1e9;
        let query = "sum(irate(jobs[2s]))";
        let run = |args: Value| {
            let server = &server;
            async move {
                serde_json::from_str::<Value>(&server.execute_query(&args).await.unwrap()).unwrap()
            }
        };

        let all = run(json!({"parquet_file": file, "query": query, "summarize": true})).await;
        assert_eq!(all["resultType"], "summary");
        assert_eq!(all["step"], 1.0);
        let series = &all["result"][0];
        let mean = series["mean"].as_f64().unwrap();
        assert!(mean < 90.0, "{all}");

        let busy =
            run(json!({"parquet_file": file, "query": query, "summarize": true, "above": 75}))
                .await;
        let series = &busy["result"][0];
        // Rows are half a second off the grid, so the seconds the rate
        // changes in read 50; the nine whole busy seconds read 100.
        assert_eq!(series["active"], 9, "{busy}");
        assert_eq!(series["points"], all["result"][0]["points"]);
        for k in ["mean", "p50", "p90", "max"] {
            let v = series[k].as_f64().unwrap();
            assert!((v - 100.0).abs() < 1.0, "{k} {v}: {busy}");
        }

        let window = run(json!({
            "parquet_file": file, "query": query,
            "start": start + 6.0, "end": start + 13.0, "step": "1s",
        }))
        .await;
        assert_eq!(window["resultType"], "matrix");
        let points = window["result"][0]["values"].as_array().unwrap();
        assert_eq!(points.len(), 8, "{window}");

        let coarse = run(json!({"parquet_file": file, "query": query, "step": 5})).await;
        let points = coarse["result"][0]["values"].as_array().unwrap();
        assert!(points.len() <= 4, "{coarse}");
    }

    /// A point's value does not depend on whether the window ends at it,
    /// and a window keeps only the points from start to end.
    #[tokio::test]
    async fn the_points_at_a_windows_edges_are_those_of_a_wider_window() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("jobs.dendro");
        idle_busy_idle(&path);
        let server = Server::new();
        let file = path.to_str().unwrap();
        let t0 = ::rez::fixtures::ANCHOR as f64 / 1e9;
        // jobs changes rate at t0 + 5.5 and t0 + 15.5, so irate over a
        // 1 s step at t0 + 6 and t0 + 15 depends on the rows after them.
        let points = |start: f64, end: f64, step: Value| {
            let server = &server;
            async move {
                let out: Value = serde_json::from_str(
                    &server
                        .execute_query(&json!({
                            "parquet_file": file, "query": "sum(irate(jobs[2s]))",
                            "start": start, "end": end, "step": step,
                        }))
                        .await
                        .unwrap(),
                )
                .unwrap();
                out["result"][0]["values"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|p| (p[0].as_f64().unwrap(), p[1].as_f64().unwrap()))
                    .collect::<Vec<_>>()
            }
        };
        let wide = points(t0 + 2.0, t0 + 18.0, json!(1)).await;
        let at = |pts: &[(f64, f64)], t: f64| {
            pts.iter()
                .find(|(x, _)| (x - t).abs() < 1e-6)
                .map(|(_, v)| *v)
                .unwrap()
        };
        let narrow = points(t0 + 6.0, t0 + 15.0, json!(1)).await;
        assert_eq!(narrow.first().unwrap().0, t0 + 6.0);
        assert_eq!(narrow.last().unwrap().0, t0 + 15.0);
        for t in [6.0, 15.0] {
            assert_eq!(at(&narrow, t0 + t), at(&wide, t0 + t), "at t0 + {t}");
        }
        // A step finer than the rows: the point at end still has the row
        // after it, half a second (two steps) later.
        let fine = points(t0 + 2.0, t0 + 18.0, json!(0.25)).await;
        for end in [14.0, 15.0] {
            let narrow = points(t0 + 10.0, t0 + end, json!(0.25)).await;
            assert!((narrow.last().unwrap().0 - (t0 + end)).abs() < 1e-6);
            assert_eq!(
                narrow.last().unwrap().1,
                at(&fine, t0 + end),
                "at t0 + {end}"
            );
        }
        let single = points(t0 + 15.0, t0 + 15.0, json!(1)).await;
        assert_eq!(single, vec![(t0 + 15.0, at(&wide, t0 + 15.0))]);

        // A start off the step grid keeps no point before it: the grid
        // starts at t0, which is dropped, and t0 + 5 has no row before its
        // window, so t0 + 10 and t0 + 15 are left.
        let coarse = points(t0 + 3.0, t0 + 17.0, json!(5)).await;
        let times: Vec<f64> = coarse.iter().map(|(t, _)| t - t0).collect();
        assert_eq!(times, [10.0, 15.0], "{coarse:?}");
        // The grid starts at t0 + 10, where rate() has a value from its
        // own window; it is before start, so it is dropped.
        let out: Value = serde_json::from_str(
            &server
                .execute_query(&json!({
                    "parquet_file": file, "query": "sum(rate(jobs[5s]))",
                    "start": t0 + 13.0, "end": t0 + 17.0, "step": 5,
                }))
                .await
                .unwrap(),
        )
        .unwrap();
        let times: Vec<f64> = out["result"][0]["values"]
            .as_array()
            .unwrap()
            .iter()
            .map(|p| p[0].as_f64().unwrap() - t0)
            .collect();
        assert_eq!(times, [15.0], "{out}");
    }

    /// A recording with a `fast` sampler, one row a second, and a `slow`
    /// one, a row every 10 s, whose counter grows 1 a second until t0 + 50.5
    /// and 5 a second after.
    fn fast_and_slow(path: &std::path::Path) {
        use ::rez::fixtures::{counter, map, snap, write_dendro, Finish, Source, ANCHOR};
        let rows = (0..100u64)
            .map(|t| {
                let ts = ANCHOR + t * 1_000_000_000 + 500_000_000;
                let w = Some(metriken::Window::new(ts - 1_000_000, ts));
                let mut counters = vec![counter("fast", "fast", t, w)];
                if t % 10 == 0 {
                    let slow = if t <= 50 { t } else { 50 + 5 * (t - 50) };
                    counters.push(counter("slow", "slow", slow, w));
                }
                (snap(ts, counters, vec![]), ts)
            })
            .collect();
        write_dendro(
            path,
            &[Source {
                labels: map(&[("source", "rezolus")]),
                metadata: map(&[("source", "rezolus")]),
                rows,
            }],
            None,
            Finish::Finalized,
        );
    }

    /// A query that reads only a sampler slower than the recording's
    /// fastest still has the slow row after the window's end.
    #[tokio::test]
    async fn a_slow_samplers_points_at_a_windows_end_are_those_of_a_wider_window() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("mixed.dendro");
        fast_and_slow(&path);
        let server = Server::new();
        let file = path.to_str().unwrap();
        let t0 = ::rez::fixtures::ANCHOR as f64 / 1e9;
        let points = |start: f64, end: f64| {
            let server = &server;
            async move {
                let out: Value = serde_json::from_str(
                    &server
                        .execute_query(&json!({
                            "parquet_file": file, "query": "sum(rate(slow[30s]))",
                            "start": start, "end": end,
                        }))
                        .await
                        .unwrap(),
                )
                .unwrap();
                out["result"][0]["values"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|p| (p[0].as_f64().unwrap(), p[1].as_f64().unwrap()))
                    .collect::<Vec<_>>()
            }
        };
        let wide = points(t0 + 40.0, t0 + 80.0).await;
        for end in [46.0, 52.0] {
            let narrow = points(t0 + 40.0, t0 + end).await;
            for (t, v) in &narrow {
                let w = wide
                    .iter()
                    .find(|(x, _)| (x - t).abs() < 1e-6)
                    .map(|(_, v)| *v);
                assert_eq!(Some(*v), w, "end t0 + {end}, at {}", t - t0);
            }
        }
    }

    /// A recording with a `fast` sampler, one row a second, and a `slow`
    /// one, a row every 300 s, whose counter grows 1 a second until t0 +
    /// 1500.5 and 5 a second after.
    fn fast_and_very_slow(path: &std::path::Path) {
        use ::rez::fixtures::{counter, map, snap, write_dendro, Finish, Source, ANCHOR};
        let rows = (0..2700u64)
            .map(|t| {
                let ts = ANCHOR + t * 1_000_000_000 + 500_000_000;
                let w = Some(metriken::Window::new(ts - 1_000_000, ts));
                let mut counters = vec![counter("fast", "fast", t, w)];
                if t % 300 == 0 {
                    let slow = if t <= 1500 { t } else { 1500 + 5 * (t - 1500) };
                    counters.push(counter("slow", "slow", slow, w));
                }
                (snap(ts, counters, vec![]), ts)
            })
            .collect();
        write_dendro(
            path,
            &[Source {
                labels: map(&[("source", "rezolus")]),
                metadata: map(&[("source", "rezolus")]),
                rows,
            }],
            None,
            Finish::Finalized,
        );
    }

    /// A rate over a sampler whose rows are 300 s apart has at the window's
    /// end the value a wider window has there: the engine reads its row
    /// after the end.
    #[tokio::test]
    async fn a_very_slow_samplers_rate_at_a_windows_end_is_that_of_a_wider_window() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("very-slow.dendro");
        fast_and_very_slow(&path);
        let server = Server::new();
        let file = path.to_str().unwrap();
        let t0 = ::rez::fixtures::ANCHOR as f64 / 1e9;
        let points = |end: f64, query: &'static str| {
            let server = &server;
            async move {
                let out: Value = serde_json::from_str(
                    &server
                        .execute_query(&json!({
                            "parquet_file": file, "query": query,
                            "start": t0 + 1200.0, "end": end, "step": 10,
                        }))
                        .await
                        .unwrap(),
                )
                .unwrap();
                out["result"][0]["values"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|p| (p[0].as_f64().unwrap(), p[1].as_f64().unwrap()))
                    .collect::<Vec<_>>()
            }
        };
        for query in ["sum(rate(slow[600s]))", "sum(irate(slow[600s]))"] {
            let wide = points(t0 + 2400.0, query).await;
            for end in [1560.0, 1620.0] {
                let narrow = points(t0 + end, query).await;
                let last = *narrow.last().unwrap();
                assert!(
                    (last.0 - (t0 + end)).abs() < 1e-6,
                    "{query}: a point at end"
                );
                let want = wide
                    .iter()
                    .find(|(t, _)| (t - last.0).abs() < 1e-6)
                    .map(|(_, v)| *v);
                assert_eq!(Some(last.1), want, "{query} at end t0 + {end}");
            }
        }
    }

    /// A window of one instant gives a point only on the step grid: at a
    /// 1 s step, one between two grid points gives none, and one on a grid
    /// point the point there.
    #[tokio::test]
    async fn a_window_of_one_instant_keeps_to_the_step_grid() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("very-slow.dendro");
        fast_and_very_slow(&path);
        let server = Server::new();
        let file = path.to_str().unwrap();
        let t0 = ::rez::fixtures::ANCHOR as f64 / 1e9;
        for query in ["sum(rate(fast[60s]))", "sum(irate(fast[60s]))"] {
            for (at, want) in [(t0 + 1200.5, 0), (t0 + 1200.0, 1)] {
                let out: Value = serde_json::from_str(
                    &server
                        .execute_query(&json!({
                            "parquet_file": file, "query": query,
                            "start": at, "end": at, "step": 1,
                        }))
                        .await
                        .unwrap(),
                )
                .unwrap();
                let points: Vec<f64> = out["result"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .flat_map(|s| s["values"].as_array().unwrap().clone())
                    .map(|p| p[0].as_f64().unwrap())
                    .collect();
                assert_eq!(points.len(), want, "{query} at {at}: {points:?}");
                assert!(points.iter().all(|t| (t - at).abs() < 1e-6), "{points:?}");
            }
        }
    }

    /// A recording whose `slow` sampler holds histogram `h` in a row every
    /// 10 s, at x.5 s: one value a second up to t0 + 50.5 s, of 10, and of
    /// 1000 after.
    fn slow_histogram(path: &std::path::Path) {
        use ::rez::fixtures::{map, write_dendro, Finish, Source, ANCHOR};
        use metriken_exposition::{Snapshot, SnapshotV2};
        let mut h = ::histogram::Histogram::new(7, 64).unwrap();
        let rows = (0..10u64)
            .map(|k| {
                let t = 10 * k;
                let ts = ANCHOR + t * 1_000_000_000 + 500_000_000;
                if k > 0 {
                    h.add(if t <= 50 { 10 } else { 1000 }, 10).unwrap();
                }
                let meta: HashMap<String, String> = [
                    ("metric", "h"),
                    ("sampler", "slow"),
                    ("grouping_power", "7"),
                    ("max_value_power", "64"),
                ]
                .into_iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect();
                let hist = metriken_exposition::Histogram::new("h".to_string(), h.clone(), meta)
                    .with_window(Some(metriken::Window::new(ts - 1_000_000, ts)));
                let snap = Snapshot::V2(SnapshotV2 {
                    systemtime: std::time::SystemTime::UNIX_EPOCH
                        + std::time::Duration::from_nanos(ts),
                    duration: std::time::Duration::ZERO,
                    metadata: HashMap::new(),
                    counters: Vec::new(),
                    gauges: Vec::new(),
                    histograms: vec![hist],
                    gauge_histograms: Vec::new(),
                });
                (snap, ts)
            })
            .collect();
        write_dendro(
            path,
            &[Source {
                labels: map(&[("source", "rezolus")]),
                metadata: map(&[("source", "rezolus")]),
                rows,
            }],
            None,
            Finish::Finalized,
        );
    }

    /// A strided histogram function over a sampler slower than the step has
    /// at a window's end the points a wider window has there: the engine
    /// reads the rows after the end until the windows at the end are closed.
    #[tokio::test]
    async fn a_strided_histograms_points_at_a_windows_end_are_those_of_a_wider_window() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("hist.dendro");
        slow_histogram(&path);
        let server = Server::new();
        let file = path.to_str().unwrap();
        let t0 = ::rez::fixtures::ANCHOR as f64 / 1e9;
        let points = |start: f64, end: f64, step: f64| {
            let server = &server;
            async move {
                let out: Value = serde_json::from_str(
                    &server
                        .execute_query(&json!({
                            "parquet_file": file,
                            "query": format!("histogram_quantiles([0.5], h, {step})"),
                            "start": start, "end": end, "step": step,
                        }))
                        .await
                        .unwrap(),
                )
                .unwrap();
                out["result"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .flat_map(|s| s["values"].as_array().unwrap().clone())
                    .map(|p| (p[0].as_f64().unwrap(), p[1].as_f64().unwrap()))
                    .collect::<Vec<_>>()
            }
        };
        for step in [1.0, 10.0] {
            let wide = points(t0 + 20.0, t0 + 85.0, step).await;
            for end in [50.0, 55.0] {
                let narrow = points(t0 + 20.0, t0 + end, step).await;
                let want: Vec<(f64, f64)> = wide
                    .iter()
                    .copied()
                    .filter(|(t, _)| *t <= t0 + end + 1e-6)
                    .collect();
                assert!(!want.is_empty(), "step {step}: the wide window has points");
                assert_eq!(narrow, want, "step {step}, end t0 + {end}");
            }
        }
    }

    /// An argument sent as null is absent.
    #[tokio::test]
    async fn query_reads_null_arguments_as_absent() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("jobs.dendro");
        idle_busy_idle(&path);
        let server = Server::new();
        let out: Value = serde_json::from_str(
            &server
                .execute_query(&json!({
                    "parquet_file": path.to_str().unwrap(), "query": "sum(irate(jobs[2s]))",
                    "start": null, "end": null, "step": null, "summarize": null, "above": null,
                    "points": null, "band": null,
                }))
                .await
                .unwrap(),
        )
        .unwrap();
        assert_eq!(out["resultType"], "matrix");
    }

    #[tokio::test]
    async fn query_budgets_long_recordings_and_matches_the_viewer() {
        use ::rez::fixtures::{gauge, map, snap, write_dendro, Finish, Source, ANCHOR};
        use metriken_query::{DisplayOptions, DisplayResult};
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("long.dendro");
        let rows = (0..=3600u64)
            .map(|t| {
                let ts = ANCHOR + t * 1_000_000_000;
                (
                    snap(
                        ts,
                        vec![],
                        vec![gauge("load", "load", (t % 97) as i64, None)],
                    ),
                    ts,
                )
            })
            .collect();
        write_dendro(
            &path,
            &[Source {
                labels: map(&[("source", "rezolus")]),
                metadata: map(&[("source", "rezolus")]),
                rows,
            }],
            None,
            Finish::Finalized,
        );
        let server = Server::new();
        let args = json!({"parquet_file": path.to_str().unwrap(), "query": "load"});
        let run = |args: Value| {
            let server = &server;
            async move {
                serde_json::from_str::<Value>(&server.execute_query(&args).await.unwrap()).unwrap()
            }
        };
        let default = run(args.clone()).await;
        assert_eq!(default["resultType"], "matrix");
        let reader = server
            .get_reader_selected(path.to_str().unwrap(), &Default::default())
            .await
            .unwrap();
        let window = super::super::window::resolve(reader.time_range(), None, None, None).unwrap();
        let opts = DisplayOptions {
            budget: super::super::window::DEFAULT_POINTS,
            ..Default::default()
        };
        let display = reader
            .query_range_display(
                "load",
                window.read_start,
                window.covered_end,
                window.step,
                &opts,
            )
            .unwrap();
        let DisplayResult::Series { result, .. } = display else {
            panic!("expected series")
        };
        assert!(!result.is_empty());
        assert_eq!(default["result"].as_array().unwrap().len(), result.len());
        for (series, viewer) in default["result"].as_array().unwrap().iter().zip(result) {
            assert_eq!(series["decimated"], true);
            assert!(series["buckets"].as_array().unwrap().len() <= opts.budget);
            assert!(series["bucket_width"].as_f64().unwrap() > 1.0);
            assert_eq!(
                series["buckets"],
                serde_json::to_value(viewer.points).unwrap()
            );
        }
        let raw = super::super::window::query(reader.as_ref(), "load", &window).unwrap();
        let mut detailed = args.clone();
        detailed["points"] = json!(10_000);
        assert_eq!(run(detailed).await, serde_json::to_value(raw).unwrap());

        let mut limited = args.clone();
        limited["points"] = json!(7);
        limited["band"] = json!([0.0, 1.0]);
        let limited_out = run(limited.clone()).await;
        for series in limited_out["result"].as_array().unwrap() {
            assert!(series["buckets"].as_array().unwrap().len() <= 7);
            for bucket in series["buckets"].as_array().unwrap() {
                assert_eq!(bucket["lo"], bucket["min"]);
                assert_eq!(bucket["hi"], bucket["max"]);
            }
        }
        // Summaries use the full-resolution matrix regardless of display options.
        let mut summary = args;
        summary["summarize"] = json!(true);
        limited["summarize"] = json!(true);
        assert_eq!(run(limited).await, run(summary).await);
    }

    /// The window and summary arguments are checked before the query runs.
    #[tokio::test]
    async fn query_refuses_a_bad_window_or_summary_argument() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("jobs.dendro");
        idle_busy_idle(&path);
        let server = Server::new();
        let file = path.to_str().unwrap();
        let start = ::rez::fixtures::ANCHOR as f64 / 1e9;
        for (extra, want) in [
            (json!({"points": 0}), "points must be a positive integer"),
            (json!({"points": -1}), "points must be a positive integer"),
            (json!({"points": 1.5}), "points must be a positive integer"),
            (
                json!({"points": "200"}),
                "points must be a positive integer",
            ),
            (json!({"band": [0.8, 0.2]}), "band must be a pair"),
            (json!({"band": [-0.1, 0.8]}), "band must be a pair"),
            (json!({"band": [0.2, 1.1]}), "band must be a pair"),
            (json!({"band": [0.2]}), "band must be a pair"),
            (json!({"band": "0.25,0.75"}), "band must be a pair"),
            (json!({"above": 1}), "set summarize to true"),
            (
                json!({"summarize": "yes"}),
                "summarize must be true or false",
            ),
            (json!({"start": "1700000000"}), "digit-only"),
            (json!({"step": "0"}), "digit-only"),
            (json!({"step": 0}), "step must be a positive"),
            (
                json!({"start": start + 10.0, "end": start + 5.0}),
                "is after end",
            ),
            (
                json!({"start": start + 100.0, "end": start + 200.0}),
                "does not overlap",
            ),
            (json!({"start": start + 100.0}), "does not overlap"),
        ] {
            let mut args = json!({"parquet_file": file, "query": "sum(irate(jobs[2s]))"});
            args.as_object_mut()
                .unwrap()
                .extend(extra.as_object().unwrap().clone());
            let err = server.execute_query(&args).await.unwrap_err().to_string();
            assert!(err.contains(want), "{extra}: {err}");
        }
    }

    /// A cached reader holds the archive, and dendro refuses to open a held
    /// archive for writing, so every write tool must drop the cached readers
    /// first: a query, then add_event, then run_checks with annotate, then
    /// remove_events, on one server.
    #[tokio::test]
    async fn a_write_after_a_query_on_the_same_file_succeeds() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("one.dendro");
        crate::mcp::tests::multi_recording(&path, &["redis"], &[true]);
        let server = Server::with_options(ServerOptions {
            allow_mutating: true,
            ..Default::default()
        });
        let file = path.to_str().unwrap();
        let query = json!({"parquet_file": file, "query": "sum(irate(cpu_cycles[2s]))"});
        server.execute_query(&query).await.unwrap();
        server
            .add_event(
                &json!({"parquet_file": file, "timestamp": 2.0, "description": "x", "id": "E1"}),
            )
            .await
            .unwrap();

        server.execute_query(&query).await.unwrap();
        let out: Value = serde_json::from_str(
            &server
                .run_checks(&json!({
                    "parquet_file": file,
                    "annotate": true,
                    "queries": {"service_name": "t", "kpis": [{
                        "role": "r", "title": "rate", "type": "delta_counter",
                        "query": "sum(irate(cpu_cycles[2s]))", "check": {"above": 0}}]},
                }))
                .await
                .unwrap(),
        )
        .unwrap();
        assert!(
            out["annotated"]
                .as_str()
                .unwrap()
                .contains("new check event"),
            "{out}"
        );

        server.execute_query(&query).await.unwrap();
        server
            .remove_events(&json!({"parquet_file": file, "ids": ["E1"]}))
            .await
            .unwrap();
    }

    // ── viewer_link ──────────────────────────────────────────────────────

    #[test]
    fn viewer_link_formats_without_opening_anything_and_takes_a_base() {
        let plain = Server::new();
        let out: Value = serde_json::from_str(
            &plain
                .viewer_link(&json!({"section": "cpu", "chart_id": "busy-pct", "from": 1778373348.25, "to": 1778373529, "time": "raw"}))
                .unwrap(),
        )
        .unwrap();
        assert_eq!(out["fragment"], "#/cpu/chart/busy-pct");
        assert_eq!(
            out["query"],
            "?from=2026-05-10T00%3A35%3A48.250Z&to=2026-05-10T00%3A38%3A49.000Z&time=raw"
        );
        assert!(out["url"].is_null());
        assert!(out["note"].as_str().unwrap().contains("viewer_url"));

        let with_base = Server::with_options(ServerOptions {
            viewer_url: Some("http://127.0.0.1:4200".to_string()),
            ..Default::default()
        });
        let out: Value = serde_json::from_str(
            &with_base
                .viewer_link(&json!({"section": "cpu", "chart_id": "c1"}))
                .unwrap(),
        )
        .unwrap();
        assert_eq!(out["url"], "http://127.0.0.1:4200/#/cpu/chart/c1");
        // The call's own base wins over the server's.
        let out: Value = serde_json::from_str(
            &with_base
                .viewer_link(&json!({"section": "cpu", "viewer_url": "https://h/v/"}))
                .unwrap(),
        )
        .unwrap();
        assert_eq!(out["url"], "https://h/v/#/cpu");
        let err = plain
            .viewer_link(&json!({"from": 1}))
            .err()
            .unwrap()
            .to_string();
        assert!(err.contains("section"), "{err}");
        let err = plain
            .viewer_link(&json!({"section": "cpu", "viewer_url": "127.0.0.1:4200"}))
            .err()
            .unwrap()
            .to_string();
        assert!(err.contains("http://"), "{err}");
    }
}
