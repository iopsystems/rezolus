//! An archive of several recordings opened as one combined view, shared by
//! both viewer backends (the axum server in `src/viewer/` and the WASM crate
//! in `crates/viewer/`).
//!
//! An archive's series carry their recording's labels (`source`, `host`,
//! `record --label`s, `arm`, and `__recording__` for recordings whose label
//! sets are equal; metriken-storage's `ArchiveReader::series_labels`). So one
//! reader over every recording answers a query for each of them, and a
//! matcher on a recording label selects one recording's series.
//!
//! - [`layout`] decides whether an archive opens combined or as an A/B
//!   comparison.
//! - [`Scoped`] is a source that answers for one recording only: its
//!   catalog, its header, and its queries. A range query reads only the
//!   recording's sources; an instant query is restricted by its matchers.
//! - [`restrict_query`] adds label matchers to every selector of a PromQL
//!   query: for an instant query or `columns`, which take no scope, for a
//!   recording without source uuids, and for the `__capture__` matcher of a
//!   recording beside a comparison.
//! - [`Member`] describes one recording of a combined source, which
//!   [`crate::dashboard::build_combined_context`] turns into one instance of
//!   each template the recording renders.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::Arc;

use metriken_query::{
    DisplayOptions, DisplayResult, MetricsSource, QueryError, QueryOptions, QueryResult,
};
use metriken_storage::ArchiveReader;

/// The recording label that names a comparison's arm.
pub const ARM_LABEL: &str = "arm";

/// The reserved label that tells apart recordings whose label sets are
/// equal (metriken-storage's `labeled::RECORDING_LABEL`).
pub const RECORDING_LABEL: &str = "__recording__";

/// The View metadata key a section of one recording carries the uuids of
/// that recording's sources under, so the page can read the queries it
/// builds itself (the cgroup discovery) within the same scope.
pub const SCOPE_KEY: &str = "scope";

/// The label a query of a section shown beside a comparison carries to name
/// the recording it reads (`__capture__="<key>"`); [`Routed`] answers it
/// from that recording and removes it. Internal (`__`): no series has it.
pub const CAPTURE_LABEL: &str = "__capture__";

/// The View metadata key of a section that renders as a single capture,
/// valued by its recording's key: a recording beside a comparison.
pub const SINGLE_CAPTURE_KEY: &str = "single_capture";

/// A comparison's baseline source with the recordings shown beside it
/// (`dashboard::add_beside_sections`): a query whose selectors carry
/// `__capture__="<key>"` is answered by that recording's source, without
/// the matcher; every other query, and the catalog and header, by the
/// baseline.
pub struct Routed {
    primary: std::sync::Arc<dyn MetricsSource>,
    beside: Vec<(String, std::sync::Arc<dyn MetricsSource>)>,
}

impl Routed {
    pub fn new(
        primary: std::sync::Arc<dyn MetricsSource>,
        beside: Vec<(String, std::sync::Arc<dyn MetricsSource>)>,
    ) -> Self {
        Self { primary, beside }
    }

    /// The source a query names and the query without its
    /// `__capture__` matchers.
    fn route(&self, query: &str) -> (&dyn MetricsSource, String) {
        let marker = format!("{CAPTURE_LABEL}=\"");
        let Some(at) = query.find(&marker) else {
            return (self.primary.as_ref(), query.to_string());
        };
        let rest = &query[at + marker.len()..];
        let key = rest.split('"').next().unwrap_or_default();
        let Some((_, source)) = self.beside.iter().find(|(k, _)| k == key) else {
            return (self.primary.as_ref(), query.to_string());
        };
        let m = format!("{CAPTURE_LABEL}=\"{key}\"");
        let stripped = query
            .replace(&format!("{{{m}}}"), "")
            .replace(&format!(",{m}"), "")
            .replace(&format!("{m},"), "")
            .replace(&m, "");
        (source.as_ref(), stripped)
    }
}

impl MetricsSource for Routed {
    fn query_range_opts(
        &self,
        expr: &str,
        start_s: f64,
        end_s: f64,
        step_s: f64,
        opts: &QueryOptions,
    ) -> Result<QueryResult, QueryError> {
        let (source, expr) = self.route(expr);
        source.query_range_opts(&expr, start_s, end_s, step_s, opts)
    }
    fn query_range_display_opts(
        &self,
        expr: &str,
        start_s: f64,
        end_s: f64,
        step_s: f64,
        opts: &DisplayOptions,
        qopts: &QueryOptions,
    ) -> Result<DisplayResult, QueryError> {
        let (source, expr) = self.route(expr);
        source.query_range_display_opts(&expr, start_s, end_s, step_s, opts, qopts)
    }
    fn query(&self, expr: &str, time: Option<f64>) -> Result<QueryResult, QueryError> {
        let (source, expr) = self.route(expr);
        source.query(&expr, time)
    }
    fn columns(&self, query: &str) -> Result<HashSet<String>, QueryError> {
        let (source, query) = self.route(query);
        source.columns(&query)
    }
    // The baseline's span, which the experiment's is aligned against. Only
    // a baseline with no rows (a report trimmed to charts of a beside
    // recording) takes the span of the recordings beside it, so the page
    // does not draw over 0..0.
    fn time_range(&self) -> Option<(f64, f64)> {
        self.primary.time_range().or_else(|| {
            self.beside
                .iter()
                .filter_map(|(_, s)| s.time_range())
                .reduce(|(a, b), (c, d)| (a.min(c), b.max(d)))
        })
    }
    fn time_range_ns(&self) -> Option<(u64, u64)> {
        self.primary.time_range_ns().or_else(|| {
            self.beside
                .iter()
                .filter_map(|(_, s)| s.time_range_ns())
                .reduce(|(a, b), (c, d)| (a.min(c), b.max(d)))
        })
    }
    fn interval(&self) -> f64 {
        self.primary.interval()
    }
    fn source(&self) -> String {
        self.primary.source()
    }
    fn version(&self) -> String {
        self.primary.version()
    }
    fn filename(&self) -> Option<String> {
        self.primary.filename()
    }
    fn metadata_get(&self, key: &str) -> Option<String> {
        self.primary.metadata_get(key)
    }
    fn file_metadata(&self) -> HashMap<String, String> {
        self.primary.file_metadata()
    }
    fn metric_unit(&self, name: &str) -> Option<String> {
        self.primary.metric_unit(name)
    }
    fn counter_names(&self) -> Vec<String> {
        self.primary.counter_names()
    }
    fn gauge_names(&self) -> Vec<String> {
        self.primary.gauge_names()
    }
    fn histogram_names(&self) -> Vec<String> {
        self.primary.histogram_names()
    }
    fn counter_labels(&self, name: &str) -> Vec<BTreeMap<String, String>> {
        self.primary.counter_labels(name)
    }
    fn gauge_labels(&self, name: &str) -> Vec<BTreeMap<String, String>> {
        self.primary.gauge_labels(name)
    }
    fn histogram_labels(&self, name: &str) -> Vec<BTreeMap<String, String>> {
        self.primary.histogram_labels(name)
    }
    fn gauge_histogram_names(&self) -> Vec<String> {
        self.primary.gauge_histogram_names()
    }
    fn gauge_histogram_labels(&self, name: &str) -> Vec<BTreeMap<String, String>> {
        self.primary.gauge_histogram_labels(name)
    }
    fn sample_timestamps(&self) -> Vec<u64> {
        self.primary.sample_timestamps()
    }
}

/// The file-metadata keys of a saved report: its selection, its report
/// marker and its events (`report_save::{KEY_SELECTION, KEY_REPORT,
/// KEY_EVENTS}`).
pub const REPORT_KEYS: [&str; 3] = ["selection", "report", "events"];

/// A report's [`REPORT_KEYS`] in an archive of several recordings, all
/// from the first of `sources` whose metadata carries a selection (the
/// baseline first, so its own wins), with the keys that recording has. A
/// report is saved onto the baseline's recording, but one saved before the
/// baseline was chosen by arm, or from a comparison of an archive that now
/// opens combined, sits on another. Empty when none carries a selection.
pub fn report_markers(sources: &[&dyn MetricsSource]) -> Vec<(&'static str, String)> {
    let Some(meta) = sources
        .iter()
        .map(|s| s.file_metadata())
        .find(|m| m.contains_key(REPORT_KEYS[0]))
    else {
        return Vec::new();
    };
    REPORT_KEYS
        .iter()
        .filter_map(|k| meta.get(*k).map(|v| (*k, v.clone())))
        .collect()
}

/// The value of `key` among `markers` ([`report_markers`]).
pub fn marker(markers: &[(&'static str, String)], key: &str) -> Option<String> {
    markers
        .iter()
        .find(|(k, _)| *k == key)
        .map(|(_, v)| v.clone())
}

/// `metadata` (a capture's file metadata, a JSON object) with `markers`
/// set in it, each value embedded as JSON when it parses: the page reads a
/// report's events from the baseline's metadata. Unchanged when `markers`
/// is empty or `metadata` is not an object.
pub fn with_report_markers(metadata: &str, markers: &[(&'static str, String)]) -> String {
    let Ok(serde_json::Value::Object(mut map)) = serde_json::from_str(metadata) else {
        return metadata.to_string();
    };
    if markers.is_empty() {
        return metadata.to_string();
    }
    for (k, v) in markers {
        let value =
            serde_json::from_str(v).unwrap_or_else(|_| serde_json::Value::String(v.clone()));
        map.insert(k.to_string(), value);
    }
    serde_json::to_string(&map).unwrap_or_else(|_| metadata.to_string())
}

/// How an archive of several recordings opens.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Layout {
    /// One view over every recording: each series under its recording's
    /// labels, each template rendered once per recording that carries it.
    Combined,
    /// The A/B comparison: recordings fill the baseline and experiment
    /// slots, each its own capture.
    Compare,
}

/// Whether an archive opens combined or as a comparison.
///
/// A comparison is opt-in: when `compare_requested` (the server's
/// `--baseline` or `--experiment`, the WASM registry's
/// `set_compare_requested`, the static site's `?compare=1`), or when any
/// recording carries an [`ARM_LABEL`] label (`record --endpoint url,arm=..`,
/// `recording combine --ab`). Combined otherwise, a single recording
/// included. Nothing is inferred from when the recordings were taken: an A/B
/// can be recorded in one run, two endpoints under the same load, and
/// recordings of one run can be assembled from separate files.
pub fn layout(labels: &[BTreeMap<String, String>], compare_requested: bool) -> Layout {
    if compare_requested || labels.iter().any(|l| l.contains_key(ARM_LABEL)) {
        Layout::Compare
    } else {
        Layout::Combined
    }
}

/// Which recordings of a comparison fill the baseline and experiment slots
/// when no selector names them ([`arm_slots`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ArmSlots {
    pub baseline: usize,
    pub experiment: Option<usize>,
    /// What the viewer should say about the choice: which arm is the
    /// baseline when the arms do not say. (The recordings shown beside the
    /// comparison are named by the viewer, which also counts the ones
    /// `--baseline`/`--experiment` did not name.)
    pub note: Option<String>,
}

/// The slots of a comparison from its recordings' `arm` labels, the same in
/// both viewers, whatever the archive's order:
///
/// - `arm=baseline` fills the baseline slot and `arm=experiment` the
///   experiment slot, matched ignoring ASCII case and surrounding
///   whitespace (`Baseline` counts);
/// - with two arms of which only one is standard, the other fills the other
///   slot (`arm=control` beside `arm=baseline` is the experiment);
/// - with two arms of which neither is, they fill the slots in the
///   archive's order, and the note says which is the baseline;
/// - recordings without an arm are shown beside the comparison (an agent
///   recorded with two arms of a service);
/// - with no recording carrying an arm (a comparison asked for with
///   `?compare=1`), the first two recordings fill the slots.
///
/// One recording per arm is the current limit: one armed recording among
/// unarmed ones, an arm two recordings share, or more than two arms is an
/// error, for the caller to list the recordings and point at
/// `--baseline`/`--experiment`. A single recording, armed or not, is the
/// baseline alone.
pub fn arm_slots(labels: &[BTreeMap<String, String>]) -> Result<ArmSlots, String> {
    let armed: Vec<(usize, &str)> = labels
        .iter()
        .enumerate()
        .filter_map(|(i, l)| l.get(ARM_LABEL).map(|a| (i, a.as_str())))
        .collect();
    if armed.is_empty() {
        return Ok(ArmSlots {
            baseline: 0,
            experiment: (labels.len() >= 2).then_some(1),
            note: None,
        });
    }
    let norm: Vec<String> = armed
        .iter()
        .map(|(_, a)| a.trim().to_ascii_lowercase())
        .collect();
    if norm.iter().collect::<BTreeSet<_>>().len() != norm.len() {
        return Err(
            "two recordings carry the same `arm`; a comparison takes one recording per arm".into(),
        );
    }
    if armed.len() > 2 {
        return Err(format!(
            "{} recordings carry an `arm`; a comparison takes one recording per arm, two arms",
            armed.len()
        ));
    }
    let mut notes = Vec::new();
    let (baseline, experiment) = match armed.as_slice() {
        [(only, _)] if labels.len() == 1 => (*only, None),
        [_] => {
            return Err("one recording carries an `arm`; a comparison takes two arms".into());
        }
        [(i, a), (j, b)] => {
            let pick = |want: &str| norm.iter().position(|n| n == want);
            let (b_at, e_at) = match (pick("baseline"), pick("experiment")) {
                (Some(x), Some(y)) => (x, y),
                (Some(x), None) => (x, 1 - x),
                (None, Some(y)) => (1 - y, y),
                (None, None) => {
                    notes.push(format!(
                        "neither arm is `baseline` or `experiment`: arm={a}, the archive's \
                         first, is the baseline and arm={b} the experiment"
                    ));
                    (0, 1)
                }
            };
            let at = [*i, *j];
            (at[b_at], Some(at[e_at]))
        }
        _ => unreachable!("one or two arms"),
    };
    Ok(ArmSlots {
        baseline,
        experiment,
        note: (!notes.is_empty()).then(|| notes.join("; ")),
    })
}

/// How a [`Matcher`] compares a label's value.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
pub enum MatchOp {
    /// `label="value"`.
    #[serde(rename = "=")]
    Eq,
    /// `label!="value"`, which a series without the label also passes.
    #[serde(rename = "!=")]
    Ne,
    /// `label!~"a|b"`: the value does not match the regular expression,
    /// anchored at both ends, which a series without the label also passes.
    #[serde(rename = "!~")]
    NotRegex,
}

/// One label matcher of a recording's scope.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
pub struct Matcher {
    pub label: String,
    pub op: MatchOp,
    pub value: String,
}

impl Matcher {
    pub fn eq(label: &str, value: &str) -> Self {
        Self {
            label: label.to_string(),
            op: MatchOp::Eq,
            value: value.to_string(),
        }
    }

    pub fn ne(label: &str, value: &str) -> Self {
        Self {
            label: label.to_string(),
            op: MatchOp::Ne,
            value: value.to_string(),
        }
    }

    /// Whether a series labelled `labels` passes, compared as the query
    /// engine compares (metriken-storage's `Labels::matches`).
    pub fn matches(&self, labels: &BTreeMap<String, String>) -> bool {
        use metriken_storage::{Labels, MatchOp as Op};
        let op = match self.op {
            MatchOp::Eq => Op::Equal,
            MatchOp::Ne => Op::NotEqual,
            MatchOp::NotRegex => Op::NotRegex,
        };
        let own: BTreeMap<String, String> = labels
            .get(&self.label)
            .map(|v| (self.label.clone(), v.clone()))
            .into_iter()
            .collect();
        let filter = BTreeMap::from([(self.label.clone(), op.encode(&self.value))]);
        Labels::from(own).matches(&Labels::from(filter))
    }

    fn push(&self, out: &mut String) {
        out.push_str(&self.label);
        out.push_str(match self.op {
            MatchOp::Eq => "=\"",
            MatchOp::Ne => "!=\"",
            MatchOp::NotRegex => "!~\"",
        });
        for c in self.value.chars() {
            match c {
                '\\' => out.push_str("\\\\"),
                '"' => out.push_str("\\\""),
                '\n' => out.push_str("\\n"),
                '\r' => out.push_str("\\r"),
                c => out.push(c),
            }
        }
        out.push('"');
    }
}

/// The matchers that select each recording's series out of a combined
/// source, from `series_labels` (the labels each recording's series carry,
/// `__recording__` included where it applies), over the keys whose values
/// are not the same for every recording, an absent key counting as `""` as
/// the query engine compares it: `k="v"` for a key the recording has with a
/// value, and for a key it lacks or has empty `k!="v"` for the one value the
/// others carry, or `k!~"v1|v2"` for several, each value escaped as a
/// regular expression (a selector may match a label once). One recording,
/// or recordings whose series carry equal labels, get none.
pub fn scope_matchers(series_labels: &[BTreeMap<String, String>]) -> Vec<Vec<Matcher>> {
    let value =
        |l: &BTreeMap<String, String>, k: &str| -> String { l.get(k).cloned().unwrap_or_default() };
    let keys: Vec<&str> = discriminating_keys(series_labels)
        .into_iter()
        .filter(|k| {
            let values: HashSet<String> = series_labels.iter().map(|l| value(l, k)).collect();
            values.len() > 1
        })
        .collect();
    series_labels
        .iter()
        .map(|labels| {
            keys.iter()
                .map(|k| match labels.get(*k).filter(|v| !v.is_empty()) {
                    Some(v) => Matcher::eq(k, v),
                    None => {
                        let others: BTreeSet<&String> = series_labels
                            .iter()
                            .filter_map(|l| l.get(*k))
                            .filter(|v| !v.is_empty())
                            .collect();
                        let values: Vec<&str> = others.into_iter().map(String::as_str).collect();
                        if values.len() == 1 {
                            Matcher::ne(k, values[0])
                        } else {
                            Matcher {
                                label: (*k).to_string(),
                                op: MatchOp::NotRegex,
                                value: values
                                    .iter()
                                    .map(|v| regex::escape(v))
                                    .collect::<Vec<_>>()
                                    .join("|"),
                            }
                        }
                    }
                })
                .collect()
        })
        .collect()
}

/// The keys whose values (absence counted as a value) differ across `labels`.
fn discriminating_keys(labels: &[BTreeMap<String, String>]) -> Vec<&str> {
    let all: BTreeSet<&str> = labels
        .iter()
        .flat_map(|l| l.keys().map(String::as_str))
        .collect();
    all.into_iter()
        .filter(|k| {
            let values: HashSet<Option<&String>> = labels.iter().map(|l| l.get(*k)).collect();
            values.len() > 1
        })
        .collect()
}

/// A display name for each of `labels` that tells them apart: the `alias`
/// value when every one has an alias and no two share it, else the `host`
/// value on the same terms, else the differing values joined by `/`, else
/// `recording N` (1-based).
pub fn instance_names(labels: &[BTreeMap<String, String>]) -> Vec<String> {
    names_or(labels, |i, _| format!("recording {}", i + 1))
}

/// [`instance_names`] with `fallback` naming a recording that no label
/// tells apart from the others (given its index and labels).
pub fn names_or(
    labels: &[BTreeMap<String, String>],
    fallback: impl Fn(usize, &BTreeMap<String, String>) -> String,
) -> Vec<String> {
    let keys = discriminating_keys(labels);
    let unique = |key: &str| {
        let values: Vec<Option<&String>> = labels.iter().map(|l| l.get(key)).collect();
        values.iter().all(Option::is_some)
            && values.iter().collect::<HashSet<_>>().len() == values.len()
    };
    let naming_key = [crate::identity::ALIAS_LABEL, "host"]
        .into_iter()
        .find(|k| unique(k));
    labels
        .iter()
        .enumerate()
        .map(|(i, l)| {
            if let Some(name) = naming_key.and_then(|k| l.get(k)) {
                return name.clone();
            }
            let values: Vec<&str> = keys
                .iter()
                .filter(|k| **k != RECORDING_LABEL)
                .filter_map(|k| l.get(*k).map(String::as_str))
                .collect();
            if values.is_empty() {
                fallback(i, l)
            } else {
                values.join("/")
            }
        })
        .collect()
}

/// A route suffix for each of `names`: lower-cased, every character outside
/// `a-z`, `0-9`, `.`, `_` and `-` replaced by `-`, and made unique by a
/// numeric suffix. An instance's routes are its template's routes followed
/// by `@` and this key (`/cpu@web-02`).
pub fn instance_keys(names: &[String]) -> Vec<String> {
    let mut used: HashSet<String> = HashSet::new();
    names
        .iter()
        .enumerate()
        .map(|(i, name)| {
            let mut key: String = name
                .chars()
                .map(|c| {
                    let c = c.to_ascii_lowercase();
                    if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') {
                        c
                    } else {
                        '-'
                    }
                })
                .collect();
            if key.is_empty() {
                key = (i + 1).to_string();
            }
            let mut unique = key.clone();
            let mut n = 2;
            while !used.insert(unique.clone()) {
                unique = format!("{key}-{n}");
                n += 1;
            }
            unique
        })
        .collect()
}

/// The separator between a template's route and an instance's key.
pub const INSTANCE_SEPARATOR: char = '@';

/// `route` without its instance key: `/cpu@web-02` is `/cpu`.
pub fn base_route(route: &str) -> &str {
    route
        .split_once(INSTANCE_SEPARATOR)
        .map_or(route, |(base, _)| base)
}

// ── Restricting a query ─────────────────────────────────────────────────

/// Keywords after which a parenthesized list names labels, not series.
const LABEL_LIST_KEYWORDS: &[&str] = &[
    "by",
    "without",
    "on",
    "ignoring",
    "group_left",
    "group_right",
];

/// Other words that are never a metric name in an expression.
const KEYWORDS: &[&str] = &["bool", "and", "or", "unless", "atan2", "inf", "nan"];

/// PromQL's aggregation operators, which may take `by`/`without` before
/// their parenthesized argument (`sum by (id) (x)`).
const AGGREGATORS: &[&str] = &[
    "sum",
    "avg",
    "min",
    "max",
    "count",
    "stddev",
    "stdvar",
    "topk",
    "bottomk",
    "quantile",
    "count_values",
    "group",
    "limitk",
    "limit_ratio",
];

/// One series selector of a query as [`selector_spans`] finds it: byte
/// ranges into the query.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SelectorSpan {
    /// The metric name before the braces, if the selector has one.
    pub name: Option<std::ops::Range<usize>>,
    /// The braces, `{` and `}` included, if the selector has them (an
    /// unclosed `{` runs to the end of the query).
    pub braces: Option<std::ops::Range<usize>>,
}

impl SelectorSpan {
    /// The whole selector: from its name, or its `{`, to the end of its
    /// braces or its name.
    pub fn range(&self) -> std::ops::Range<usize> {
        let start = self
            .name
            .as_ref()
            .or(self.braces.as_ref())
            .map_or(0, |r| r.start);
        let end = self
            .braces
            .as_ref()
            .or(self.name.as_ref())
            .map_or(0, |r| r.end);
        start..end
    }

    /// The metric the selector reads by name: its name before the braces,
    /// else a `__name__="m"` matcher of its braces (one `or` branch, the
    /// `=` operator, a double-quoted value with no escape). `None` for a
    /// selector naming its metric otherwise (`{__name__=~"a|b"}`).
    pub fn metric<'q>(&self, query: &'q str) -> Option<&'q str> {
        if let Some(name) = &self.name {
            return Some(&query[name.clone()]);
        }
        let braces = self.braces.clone()?;
        let inner = query[braces].strip_prefix('{')?;
        let inner = inner.strip_suffix('}').unwrap_or(inner);
        if !or_separators(inner).is_empty() {
            return None;
        }
        let (spans, _) = matcher_spans(inner);
        let m = spans
            .iter()
            .find(|m| m.label == "__name__" && m.op == "=")?;
        let text = &inner[m.span.clone()];
        let value = text[text.find('"')?..]
            .strip_prefix('"')?
            .strip_suffix('"')?;
        (!value.contains('\\')).then_some(value)
    }
}

/// Every series selector of `query`, in order: a bare metric name, a name
/// with braces, or braces alone. The query is read by its tokens rather
/// than parsed: strings, `#` comments, `[...]` ranges and quantile lists,
/// the label lists of `by`, `without`, `on`, `ignoring`, `group_left` and
/// `group_right`, and an `offset` duration are skipped; an identifier
/// followed by `(` is a function or an aggregation, and the keywords
/// (`bool`, `and`, `or`, ...) are not names.
pub fn selector_spans(query: &str) -> Vec<SelectorSpan> {
    let bytes = query.as_bytes();
    let len = bytes.len();
    let mut out = Vec::new();
    // A name followed by `{`, waiting for its braces.
    let mut pending: Option<std::ops::Range<usize>> = None;
    let mut i = 0;
    while i < len {
        let c = bytes[i];
        match c {
            b'"' | b'\'' | b'`' => i = skip_string(bytes, i),
            b'#' => i = skip_comment(bytes, i),
            b'[' => i = skip_until(bytes, i + 1, b']'),
            b'{' => {
                let end = skip_until(bytes, i + 1, b'}');
                out.push(SelectorSpan {
                    name: pending.take(),
                    braces: Some(i..end),
                });
                i = end;
            }
            b'0'..=b'9' => i = skip_number(bytes, i),
            b'.' if bytes.get(i + 1).is_some_and(u8::is_ascii_digit) => i = skip_number(bytes, i),
            c if is_ident_start(c) => {
                let begin = i;
                let end = skip_ident(bytes, i);
                let lower = query[begin..end].to_ascii_lowercase();
                i = end;
                let next = skip_ws(bytes, i);
                if LABEL_LIST_KEYWORDS.contains(&lower.as_str()) {
                    if bytes.get(next) == Some(&b'(') {
                        i = skip_until(bytes, next + 1, b')');
                    }
                    continue;
                }
                if lower == "offset" {
                    let mut j = next;
                    if bytes.get(j) == Some(&b'-') {
                        j += 1;
                    }
                    while j < len && bytes[j].is_ascii_alphanumeric() {
                        j += 1;
                    }
                    i = j;
                    continue;
                }
                if KEYWORDS.contains(&lower.as_str()) {
                    continue;
                }
                match bytes.get(next) {
                    // A function call or an aggregation.
                    Some(b'(') => continue,
                    // A selector with braces: they come next.
                    Some(b'{') => {
                        pending = Some(begin..end);
                        continue;
                    }
                    _ => {}
                }
                if AGGREGATORS.contains(&lower.as_str()) {
                    let word_end = skip_ident(bytes, next);
                    let word = query[next..word_end].to_ascii_lowercase();
                    if word == "by" || word == "without" {
                        continue;
                    }
                }
                out.push(SelectorSpan {
                    name: Some(begin..end),
                    braces: None,
                });
            }
            _ => i += 1,
        }
    }
    out
}

/// `query` with `matchers` added to every series selector: a bare metric
/// name gains `{k="v",...}`, and each `or` branch of a selector's braces
/// (`x{a="b"}`, `{__name__="x"}`, `{a="1" or b="2"}`) gains each matcher.
/// A branch that already has a matcher, written with [`Matcher`]'s quoting
/// (`source="vllm"`; whitespace around the operator does not matter), does
/// not gain it again. Any other matcher of the branch's own on a matcher's
/// label (`host="h9"`, `host!=""`) is kept and the matcher added too; the
/// archive reader refuses a selector that matches a label twice, so such a
/// query errors rather than reading every recording.
///
/// The selectors are [`selector_spans`]'s, so it works for the histogram
/// functions PromQL does not have (`histogram_quantiles([0.5], x)`), and
/// every character outside the inserted matchers is kept as written.
pub fn restrict_query(query: &str, matchers: &[Matcher]) -> String {
    if matchers.is_empty() {
        return query.to_string();
    }
    let mut out = String::with_capacity(query.len() + 32);
    let mut at = 0;
    for sel in selector_spans(query) {
        let range = sel.range();
        out.push_str(&query[at..range.start]);
        match &sel.braces {
            Some(braces) => {
                out.push_str(&query[range.start..braces.start]);
                let text = &query[braces.clone()];
                let inner = &text[1..];
                let inner = inner.strip_suffix('}').unwrap_or(inner);
                out.push_str(&restrict_braces(inner, matchers));
            }
            None => {
                out.push_str(&query[range.clone()]);
                out.push('{');
                push_matchers(&mut out, matchers.iter());
                out.push('}');
            }
        }
        at = range.end;
    }
    out.push_str(&query[at..]);
    out
}

/// What [`drop_matchers`] did to a query.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Dropped {
    /// Matchers removed.
    pub removed: usize,
    /// Matchers kept: in a selector with no metric name and no other `=`
    /// matcher with a non-empty value (`{source="a"}`,
    /// `{source="a", host!="h"}`), a check stricter than PromQL's, which
    /// refuses a nameless selector only when every matcher matches the
    /// empty string; and in a branch with a quoted name (`{"x.y", ...}`).
    pub kept: usize,
}

/// `query` with every `label="value"` matcher (the `=` operator, any
/// quoting) removed from its selectors' braces. A selector left with no
/// matcher loses its braces when it has a metric name (`x{label="a"}`
/// becomes `x`), as does a selector with an `or` branch left with none. A
/// selector with no metric name keeps the matcher when no other matcher of
/// its branch is `=` with a non-empty value, and a branch with a quoted
/// name keeps it too; both are counted in [`Dropped::kept`].
/// Other matchers are kept as written; in a branch that lost a matcher
/// they are joined with `,`, and the branch's comments and inner
/// whitespace are not kept. The query is read by its tokens as
/// [`restrict_query`] reads it.
pub fn drop_matchers(query: &str, label: &str) -> (String, Dropped) {
    let bytes = query.as_bytes();
    let len = bytes.len();
    let mut out = String::with_capacity(query.len());
    let mut dropped = Dropped::default();
    // Whether the braces next are a metric name's (`x{...}`).
    let mut named = false;
    let mut i = 0;
    while i < len {
        let c = bytes[i];
        match c {
            b'"' | b'\'' | b'`' => {
                let end = skip_string(bytes, i);
                out.push_str(&query[i..end]);
                i = end;
            }
            b'#' => {
                let end = skip_comment(bytes, i);
                out.push_str(&query[i..end]);
                i = end;
            }
            b'[' => {
                let end = skip_until(bytes, i + 1, b']');
                out.push_str(&query[i..end]);
                i = end;
            }
            b'{' => {
                let end = skip_until(bytes, i + 1, b'}');
                let closed = end <= len && bytes[end - 1] == b'}';
                let inner = if closed {
                    &query[i + 1..end - 1]
                } else {
                    &query[i + 1..end]
                };
                let braces = drop_from_braces(inner, label, named, &mut dropped);
                // A metric name's braces left empty are removed, whitespace
                // between the name and the brace included.
                if braces.is_empty() {
                    let trimmed = out.trim_end().len();
                    out.truncate(trimmed);
                    // Keep the name apart from a word that followed the
                    // braces (`x{...}offset 5m`).
                    if bytes
                        .get(end)
                        .is_some_and(|b| is_ident_start(*b) || b.is_ascii_digit())
                    {
                        out.push(' ');
                    }
                } else {
                    out.push('{');
                    out.push_str(&braces);
                    if closed {
                        out.push('}');
                    }
                }
                named = false;
                i = end;
            }
            c if is_ident_start(c) => {
                let end = skip_ident(bytes, i);
                let ident = &query[i..end];
                out.push_str(ident);
                i = end;
                let lower = ident.to_ascii_lowercase();
                let next = skip_ws(bytes, i);
                if LABEL_LIST_KEYWORDS.contains(&lower.as_str()) && bytes.get(next) == Some(&b'(') {
                    let close = skip_until(bytes, next + 1, b')');
                    out.push_str(&query[i..close]);
                    i = close;
                    named = false;
                    continue;
                }
                named = bytes.get(next) == Some(&b'{') && !KEYWORDS.contains(&lower.as_str());
            }
            _ => {
                let ch = query[i..].chars().next().expect("i is a char boundary");
                if !ch.is_whitespace() {
                    named = false;
                }
                out.push(ch);
                i += ch.len_utf8();
            }
        }
    }
    (out, dropped)
}

/// The braces' contents `inner` with `label`'s `=` matchers removed from
/// each `or` branch, or empty when the selector has a metric name (`named`)
/// and a branch was left with no matcher: that branch selects every series
/// of the name, so the selector does too.
fn drop_from_braces(inner: &str, label: &str, named: bool, dropped: &mut Dropped) -> String {
    let mut branches = Vec::new();
    let mut separators = Vec::new();
    let mut start = 0;
    for (or_start, or_end) in or_separators(inner) {
        branches.push(&inner[start..or_start]);
        separators.push(&inner[or_start..or_end]);
        start = or_end;
    }
    branches.push(&inner[start..]);

    let mut kept_branches = Vec::with_capacity(branches.len());
    let mut emptied = false;
    for branch in &branches {
        let (spans, bare_string) = matcher_spans(branch);
        let (removed, rest): (Vec<_>, Vec<_>) =
            spans.iter().partition(|m| m.label == label && m.op == "=");
        if removed.is_empty() {
            kept_branches.push(branch.to_string());
            continue;
        }
        // PromQL needs a selector without a metric name to keep a matcher
        // that does not match the empty string; `=` with a non-empty value
        // is the one this reads, which is stricter than PromQL. A branch
        // with a quoted name is kept whole, since rebuilding it from its
        // matchers would lose the name.
        if bare_string || (!named && !rest.iter().any(|m| m.op == "=" && m.non_empty)) {
            dropped.kept += removed.len();
            kept_branches.push(branch.to_string());
            continue;
        }
        dropped.removed += removed.len();
        let lead = &branch[..branch.len() - branch.trim_start().len()];
        let tail = &branch[branch.trim_end().len()..];
        if rest.is_empty() {
            emptied = true;
            continue;
        }
        let body: Vec<&str> = rest.iter().map(|m| &branch[m.span.clone()]).collect();
        kept_branches.push(format!("{lead}{}{tail}", body.join(",")));
    }
    if emptied {
        return String::new();
    }
    let mut out = String::with_capacity(inner.len());
    for (n, branch) in kept_branches.iter().enumerate() {
        if n > 0 {
            out.push_str(separators[n - 1]);
        }
        out.push_str(branch);
    }
    out
}

/// One `label op value` matcher of a branch of a selector's braces.
struct MatcherSpan {
    label: String,
    op: String,
    /// The bytes of the whole matcher within the branch.
    span: std::ops::Range<usize>,
    /// Whether the value is not the empty string.
    non_empty: bool,
}

/// Each `label op value` matcher of a branch of a selector's braces (a
/// value in any quoting is read), and whether the branch also holds a
/// string outside a matcher (a quoted metric or label name, `{"x.y"}`).
fn matcher_spans(branch: &str) -> (Vec<MatcherSpan>, bool) {
    let bytes = branch.as_bytes();
    let mut out = Vec::new();
    let mut bare_string = false;
    let mut i = 0;
    while i < bytes.len() {
        let c = bytes[i];
        if c == b'"' || c == b'\'' || c == b'`' {
            bare_string = true;
            i = skip_string(bytes, i);
        } else if c == b'#' {
            i = skip_comment(bytes, i);
        } else if is_ident_start(c) {
            let start = i;
            let end = skip_ident(bytes, i);
            let label = &branch[i..end];
            i = end;
            let j = skip_ws(bytes, end);
            let op_len = match (bytes.get(j), bytes.get(j + 1)) {
                (Some(b'!' | b'='), Some(b'=' | b'~')) => 2,
                (Some(b'='), _) => 1,
                _ => continue,
            };
            let k = skip_ws(bytes, j + op_len);
            if matches!(bytes.get(k), Some(b'"' | b'\'' | b'`')) {
                let close = skip_string(bytes, k);
                out.push(MatcherSpan {
                    label: label.to_string(),
                    op: branch[j..j + op_len].to_string(),
                    span: start..close,
                    non_empty: close - k > 2,
                });
                i = close;
            }
        } else {
            i += 1;
        }
    }
    (out, bare_string)
}

/// The braces of a selector, `inner` being what is between them, with
/// each `or` branch restricted by [`restrict_branch`].
fn restrict_braces(inner: &str, matchers: &[Matcher]) -> String {
    let mut out = String::with_capacity(inner.len() + 32);
    out.push('{');
    let mut start = 0;
    for (or_start, or_end) in or_separators(inner) {
        out.push_str(&restrict_branch(&inner[start..or_start], matchers));
        out.push_str(&inner[or_start..or_end]);
        start = or_end;
    }
    out.push_str(&restrict_branch(&inner[start..], matchers));
    out.push('}');
    out
}

/// One `or` branch of a selector's braces with each matcher added that
/// it does not have already. Whitespace around the branch is kept.
fn restrict_branch(branch: &str, matchers: &[Matcher]) -> String {
    let own = branch_matchers(branch);
    let missing: Vec<&Matcher> = matchers
        .iter()
        .filter(|m| {
            let mut written = String::new();
            m.push(&mut written);
            !own.contains(&written)
        })
        .collect();
    if missing.is_empty() {
        return branch.to_string();
    }
    let body_end = branch.trim_end().len();
    let (body, tail) = branch.split_at(body_end);
    let mut out = String::with_capacity(branch.len() + 32);
    out.push_str(body);
    if !body.trim().is_empty() && !body.ends_with(',') {
        out.push(',');
    }
    push_matchers(&mut out, missing.into_iter());
    out.push_str(tail);
    out
}

/// Each `label op "value"` matcher of a branch of a selector's braces, as
/// [`Matcher`] writes one: without whitespace, the value's double-quoted
/// string as written. A value in single quotes or backticks is left out.
fn branch_matchers(branch: &str) -> Vec<String> {
    let bytes = branch.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        let c = bytes[i];
        if c == b'"' || c == b'\'' || c == b'`' {
            i = skip_string(bytes, i);
        } else if c == b'#' {
            i = skip_comment(bytes, i);
        } else if is_ident_start(c) {
            let end = skip_ident(bytes, i);
            let label = &branch[i..end];
            i = end;
            let j = skip_ws(bytes, end);
            let op_len = match (bytes.get(j), bytes.get(j + 1)) {
                (Some(b'!' | b'='), Some(b'=' | b'~')) => 2,
                (Some(b'='), _) => 1,
                _ => continue,
            };
            let k = skip_ws(bytes, j + op_len);
            if bytes.get(k) == Some(&b'"') {
                let close = skip_string(bytes, k);
                out.push(format!(
                    "{label}{}{}",
                    &branch[j..j + op_len],
                    &branch[k..close]
                ));
                i = close;
            }
        } else {
            i += 1;
        }
    }
    out
}

/// The spans of the top-level `or` keywords between a selector's braces.
fn or_separators(inner: &str) -> Vec<(usize, usize)> {
    let bytes = inner.as_bytes();
    let mut spans = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        let c = bytes[i];
        if c == b'"' || c == b'\'' || c == b'`' {
            i = skip_string(bytes, i);
        } else if c == b'#' {
            i = skip_comment(bytes, i);
        } else if is_ident_start(c) {
            let end = skip_ident(bytes, i);
            let word = &inner[i..end];
            let before = i == 0 || bytes[i - 1].is_ascii_whitespace();
            let after = end == bytes.len() || bytes[end].is_ascii_whitespace();
            if word.eq_ignore_ascii_case("or") && before && after {
                spans.push((i, end));
            }
            i = end;
        } else {
            i += 1;
        }
    }
    spans
}

fn push_matchers<'a>(out: &mut String, matchers: impl Iterator<Item = &'a Matcher>) {
    for (n, m) in matchers.enumerate() {
        if n > 0 {
            out.push(',');
        }
        m.push(out);
    }
}

/// The index of the newline ending the `#` comment at `i`, or the end.
pub(crate) fn skip_comment(bytes: &[u8], i: usize) -> usize {
    bytes[i..]
        .iter()
        .position(|b| *b == b'\n')
        .map_or(bytes.len(), |n| i + n)
}

pub(crate) fn is_ident_start(c: u8) -> bool {
    c.is_ascii_alphabetic() || c == b'_' || c == b':'
}

pub(crate) fn skip_ident(bytes: &[u8], mut i: usize) -> usize {
    while i < bytes.len()
        && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_' || bytes[i] == b':')
    {
        i += 1;
    }
    i
}

pub(crate) fn skip_ws(bytes: &[u8], mut i: usize) -> usize {
    while i < bytes.len() && bytes[i].is_ascii_whitespace() {
        i += 1;
    }
    i
}

/// The index after the string literal starting at `i`. A backtick string
/// has no escapes.
pub(crate) fn skip_string(bytes: &[u8], i: usize) -> usize {
    let quote = bytes[i];
    let mut j = i + 1;
    while j < bytes.len() {
        if bytes[j] == b'\\' && quote != b'`' {
            j += 2;
            continue;
        }
        if bytes[j] == quote {
            return j + 1;
        }
        j += 1;
    }
    bytes.len()
}

/// The index after the first `close` at or after `i` outside a string, or
/// the end.
pub(crate) fn skip_until(bytes: &[u8], mut i: usize, close: u8) -> usize {
    while i < bytes.len() {
        match bytes[i] {
            b'"' | b'\'' | b'`' => i = skip_string(bytes, i),
            b'#' => i = skip_comment(bytes, i),
            c if c == close => return i + 1,
            _ => i += 1,
        }
    }
    bytes.len()
}

/// The index after the number starting at `i`: digits, letters (hex,
/// exponent, `inf`-free durations), `.` and `_`, and a sign after an
/// exponent.
pub(crate) fn skip_number(bytes: &[u8], i: usize) -> usize {
    let hex = bytes.get(i) == Some(&b'0') && matches!(bytes.get(i + 1), Some(b'x' | b'X'));
    let mut j = i;
    while j < bytes.len() {
        let c = bytes[j];
        let exponent_sign = (c == b'+' || c == b'-') && !hex && matches!(bytes[j - 1], b'e' | b'E');
        if c.is_ascii_alphanumeric() || c == b'.' || c == b'_' || exponent_sign {
            j += 1;
        } else {
            break;
        }
    }
    j
}

// ── One recording of a combined source ──────────────────────────────────

/// What a recording's own reader reports, kept for when it is read through
/// a combined one: the header of each section its templates render. A
/// [`Scope`] may carry a wider time range than the recording's own; see
/// [`Scope::header`].
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Header {
    pub interval: f64,
    pub source: String,
    pub version: String,
    pub time_range_ns: Option<(u64, u64)>,
}

impl Header {
    /// `data`'s own header.
    pub fn of(data: &dyn MetricsSource) -> Self {
        Self {
            interval: data.interval(),
            source: crate::identity::display_source(data),
            version: data.version(),
            time_range_ns: data.time_range_ns(),
        }
    }
}

/// The span from the earliest start to the latest end of `ranges`, in ns;
/// `None` when none has a range.
pub fn union_time_range_ns(
    ranges: impl IntoIterator<Item = Option<(u64, u64)>>,
) -> Option<(u64, u64)> {
    ranges
        .into_iter()
        .flatten()
        .reduce(|(a, b), (c, d)| (a.min(c), b.max(d)))
}

/// One recording of a combined source.
#[derive(Clone, Debug, Default)]
pub struct Member {
    /// The labels the recording's series carry in the combined source.
    pub series_labels: BTreeMap<String, String>,
    /// The recording's own metadata (`MetricsSource::file_metadata`).
    pub metadata: HashMap<String, String>,
    /// The recording's own header.
    pub header: Header,
    /// The uuids of the recording's sources: what a query's scope names to
    /// read only this recording (metriken-query's engine scope). Empty when
    /// a source has none ([`source_uuids`]).
    pub sources: Vec<String>,
}

/// One recording for [`assemble_members`]: its labels, the labels its
/// series carry in the joined reader, its header, its metadata and its
/// sources' uuids.
pub type RecordingParts = (
    BTreeMap<String, String>,
    Option<BTreeMap<String, String>>,
    Header,
    HashMap<String, String>,
    Vec<String>,
);

/// The [`Member`]s of a combined source, from each recording's labels (as
/// the catalog holds them), the labels its series carry in the joined reader
/// (`None` for a recording with no tables yet, which then counts by its
/// labels, so an endpoint whose rows have not arrived still has its
/// sections and is not merged into another's), its header and its
/// metadata; and the source's systeminfo: the one recording's that carries
/// one, or with several, an object of each by its instance name
/// ([`instance_names`]), the shape the System Info page shows per node.
pub fn assemble_members(recordings: Vec<RecordingParts>) -> (Vec<Member>, Option<String>) {
    let members: Vec<Member> = recordings
        .into_iter()
        .map(|(labels, series, header, metadata, sources)| Member {
            series_labels: series.unwrap_or(labels),
            metadata,
            header,
            sources,
        })
        .collect();
    let with_info: Vec<&Member> = members
        .iter()
        .filter(|m| m.metadata.contains_key("systeminfo"))
        .collect();
    let systeminfo = match with_info.as_slice() {
        [] => None,
        [one] => one.metadata.get("systeminfo").cloned(),
        several => {
            let labels: Vec<BTreeMap<String, String>> =
                several.iter().map(|m| m.series_labels.clone()).collect();
            let names = instance_names(&labels);
            let mut nodes = serde_json::Map::new();
            for (name, m) in names.into_iter().zip(several) {
                let raw = &m.metadata["systeminfo"];
                let value = serde_json::from_str(raw)
                    .unwrap_or_else(|_| serde_json::Value::String(raw.clone()));
                nodes.insert(name, value);
            }
            serde_json::to_string(&nodes).ok()
        }
    };
    (members, systeminfo)
}

/// One recording's part of a combined source: its sources, matchers,
/// header and metadata.
#[derive(Clone, Default)]
pub struct Scope {
    /// The uuids of the recording's sources ([`Member::sources`]): a range
    /// query reads only them.
    pub sources: Vec<String>,
    /// What selects the recording's series in a listing; see
    /// [`scope_matchers`].
    pub matchers: Vec<Matcher>,
    /// What the recording's sections report as their header. Its time
    /// range is every recording's together in a scope of
    /// [`build_combined_context`](crate::dashboard::build_combined_context),
    /// so each section is drawn over the whole run.
    pub header: Header,
    pub metadata: HashMap<String, String>,
    /// The archive the combined source reads, when the shell has it: the
    /// recording's names and label sets are then answered from its
    /// in-memory catalog and that recording's tables, rather than from
    /// every recording's ([`ScopeCatalog`]). `None` lists through the
    /// source and filters, which is exact but opens every table holding a
    /// name.
    pub catalog: Option<Arc<dyn ScopeCatalog>>,
}

impl std::fmt::Debug for Scope {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Scope")
            .field("sources", &self.sources)
            .field("matchers", &self.matchers)
            .field("header", &self.header)
            .field("metadata", &self.metadata)
            .field("catalog", &self.catalog.is_some())
            .finish()
    }
}

/// A metric kind, for [`ScopeCatalog`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Counter,
    Gauge,
    Histogram,
    GaugeHistogram,
}

/// The archive behind a combined source, for answering one recording's
/// catalog questions ([`Scoped`]) without opening other recordings' tables.
///
/// A combined source's series carry their recording's labels
/// (`ArchiveReader::series_labels`), and a series' own label under one of
/// those keys is moved to `exported_<key>`, so a matcher on such a key is
/// decided by the recording's labels alone. A table whose recording fails one
/// is skipped unopened; one whose recording passes every matcher answers a
/// name from its in-memory catalog; only a matcher on a key the recording
/// lacks (a series' own label may then decide it) opens the table to look.
pub trait ScopeCatalog: Send + Sync {
    /// The archive as it reads now (a live archive's current reader).
    fn archive(&self) -> Arc<dyn std::ops::Deref<Target = ArchiveReader> + Send + Sync>;
}

/// A [`ScopeCatalog`] over a reader that does not change.
pub struct FixedCatalog<T>(pub Arc<T>);

impl<T> ScopeCatalog for FixedCatalog<T>
where
    T: std::ops::Deref<Target = ArchiveReader> + Send + Sync + 'static,
{
    fn archive(&self) -> Arc<dyn std::ops::Deref<Target = ArchiveReader> + Send + Sync> {
        Arc::clone(&self.0) as Arc<dyn std::ops::Deref<Target = ArchiveReader> + Send + Sync>
    }
}

/// Whether `table`'s series can pass `matchers`: `Some(true)` when its
/// recording's labels pass every one, `Some(false)` when they fail one,
/// `None` when a matcher names a key the recording lacks.
fn table_passes(extra: &BTreeMap<String, String>, matchers: &[Matcher]) -> Option<bool> {
    let mut undecided = false;
    for m in matchers {
        if extra.contains_key(&m.label) {
            if !m.matches(extra) {
                return Some(false);
            }
        } else {
            undecided = true;
        }
    }
    (!undecided).then_some(true)
}

fn holds(table: &metriken_storage::reader::SamplerReader, kind: Kind, name: &str) -> bool {
    match kind {
        Kind::Counter => table.holds_counter(name),
        Kind::Gauge => table.holds_gauge(name),
        Kind::Histogram => table.holds_histogram(name),
        Kind::GaugeHistogram => table.holds_gauge_histogram(name),
    }
}

/// The label sets of `name` in `table`, with its recording's labels.
fn table_labels(
    table: &metriken_storage::reader::SamplerReader,
    extra: &metriken_storage::Labels,
    kind: Kind,
    name: &str,
) -> Vec<BTreeMap<String, String>> {
    let Some(reader) = table.reader() else {
        return Vec::new();
    };
    let source = reader.source();
    let mut sets = match kind {
        Kind::Counter => source.counter_labels(name),
        Kind::Gauge => source.gauge_labels(name),
        Kind::Histogram => source.histogram_labels(name),
        Kind::GaugeHistogram => source.gauge_histogram_labels(name),
    };
    for set in &mut sets {
        metriken_storage::labeled::add_labels_map(set, extra);
    }
    sets
}

/// The names of `kind` with a series passing `matchers` ([`ScopeCatalog`]),
/// in `names`' order.
fn scoped_names(
    archive: &ArchiveReader,
    kind: Kind,
    names: Vec<String>,
    matchers: &[Matcher],
) -> Vec<String> {
    let extras = archive.series_labels();
    names
        .into_iter()
        .filter(|name| {
            archive
                .owners_of(std::slice::from_ref(name))
                .into_iter()
                .filter(|t| holds(t, kind, name))
                .any(|t| {
                    let extra = extras.of(t);
                    match table_passes(&extra.inner, matchers) {
                        Some(pass) => pass,
                        None => table_labels(t, extra, kind, name)
                            .iter()
                            .any(|l| matchers.iter().all(|m| m.matches(l))),
                    }
                })
        })
        .collect()
}

/// The label sets of `name` passing `matchers` ([`ScopeCatalog`]), in the
/// order the archive lists them.
fn scoped_labels(
    archive: &ArchiveReader,
    kind: Kind,
    name: &str,
    matchers: &[Matcher],
) -> Vec<BTreeMap<String, String>> {
    let extras = archive.series_labels();
    let mut seen = std::collections::HashSet::new();
    archive
        .owners_of(&[name.to_string()])
        .into_iter()
        .filter(|t| holds(t, kind, name))
        .filter(|t| table_passes(&extras.of(t).inner, matchers) != Some(false))
        .flat_map(|t| table_labels(t, extras.of(t), kind, name))
        .filter(|l| matchers.iter().all(|m| m.matches(l)))
        // Sources of one read group (one agent process recorded twice)
        // usually carry one label set, so their tables list a series once
        // each; it is listed once, as the archive's own listing does.
        .filter(|l| seen.insert(l.clone()))
        .collect()
}

/// The engine scope reading the sources with `uuids`, or `None` for none:
/// a scope naming no source would read nothing.
pub fn scope_of(uuids: &[String]) -> Option<Arc<metriken_query::Scope>> {
    let mut uuids: Vec<&String> = uuids.iter().collect();
    uuids.sort_unstable();
    uuids.dedup();
    if uuids.is_empty() {
        return None;
    }
    let sources = uuids
        .into_iter()
        .map(|u| {
            metriken_query::ScopedSource::new(metriken_query::SourceRef::Uuid(u.clone()), None)
        })
        .collect();
    metriken_query::Scope::new(sources).ok().map(Arc::new)
}

/// The uuids of a recording's sources, or none when any source lacks one
/// (an archive written before dendro stored them): a scope naming only
/// some of the sources would leave the others out, so such a recording is
/// restricted by its matchers instead.
pub fn source_uuids(uuids: impl IntoIterator<Item = Option<String>>) -> Vec<String> {
    uuids
        .into_iter()
        .collect::<Option<Vec<_>>>()
        .unwrap_or_default()
}

/// A combined source read as one recording of it: the catalog lists only
/// series whose labels include every matcher, the header and metadata are
/// the scope's ([`Scope::header`], [`Scope::metadata`]), a range query
/// reads only the recording's sources (its [`Scope::sources`], as the
/// query's engine scope), and an instant query
/// or a `columns` call, which take no scope, is restricted by
/// [`restrict_query`]. A recording without source uuids has its range
/// queries restricted by [`restrict_query`] too.
pub struct Scoped<'a> {
    inner: &'a dyn MetricsSource,
    scope: &'a Scope,
}

impl<'a> Scoped<'a> {
    pub fn new(inner: &'a dyn MetricsSource, scope: &'a Scope) -> Self {
        Self { inner, scope }
    }

    fn restrict(&self, query: &str) -> String {
        restrict_query(query, &self.scope.matchers)
    }

    /// `expr` as a range query sends it: restricted by the matchers when
    /// the recording has no source uuids to scope it by.
    fn range_expr(&self, expr: &str) -> String {
        match self.scope.sources.is_empty() {
            true => self.restrict(expr),
            false => expr.to_string(),
        }
    }

    /// `opts` reading only the recording's sources; as given when the
    /// recording has none or `opts` names a scope already.
    fn options(&self, opts: &QueryOptions) -> QueryOptions {
        match scope_of(&self.scope.sources) {
            Some(scope) if opts.scope.is_none() => opts.clone().with_scope(Some(scope)),
            _ => opts.clone(),
        }
    }

    fn keep(&self, labels: Vec<BTreeMap<String, String>>) -> Vec<BTreeMap<String, String>> {
        labels
            .into_iter()
            .filter(|l| self.scope.matchers.iter().all(|m| m.matches(l)))
            .collect()
    }

    fn names(&self, kind: Kind) -> Vec<String> {
        let names = match kind {
            Kind::Counter => self.inner.counter_names(),
            Kind::Gauge => self.inner.gauge_names(),
            Kind::Histogram => self.inner.histogram_names(),
            Kind::GaugeHistogram => self.inner.gauge_histogram_names(),
        };
        if self.scope.matchers.is_empty() {
            return names;
        }
        if let Some(catalog) = &self.scope.catalog {
            return scoped_names(&catalog.archive(), kind, names, &self.scope.matchers);
        }
        names
            .into_iter()
            .filter(|n| !self.keep(self.listing(kind, n)).is_empty())
            .collect()
    }

    /// The unfiltered listing of `name` from the source.
    fn listing(&self, kind: Kind, name: &str) -> Vec<BTreeMap<String, String>> {
        match kind {
            Kind::Counter => self.inner.counter_labels(name),
            Kind::Gauge => self.inner.gauge_labels(name),
            Kind::Histogram => self.inner.histogram_labels(name),
            Kind::GaugeHistogram => self.inner.gauge_histogram_labels(name),
        }
    }

    fn labels(&self, kind: Kind, name: &str) -> Vec<BTreeMap<String, String>> {
        match &self.scope.catalog {
            Some(catalog) if !self.scope.matchers.is_empty() => {
                scoped_labels(&catalog.archive(), kind, name, &self.scope.matchers)
            }
            _ => self.keep(self.listing(kind, name)),
        }
    }
}

impl MetricsSource for Scoped<'_> {
    fn query_range_opts(
        &self,
        expr: &str,
        start_s: f64,
        end_s: f64,
        step_s: f64,
        opts: &QueryOptions,
    ) -> Result<QueryResult, QueryError> {
        self.inner.query_range_opts(
            &self.range_expr(expr),
            start_s,
            end_s,
            step_s,
            &self.options(opts),
        )
    }
    fn query_range_display_opts(
        &self,
        expr: &str,
        start_s: f64,
        end_s: f64,
        step_s: f64,
        opts: &DisplayOptions,
        qopts: &QueryOptions,
    ) -> Result<DisplayResult, QueryError> {
        self.inner.query_range_display_opts(
            &self.range_expr(expr),
            start_s,
            end_s,
            step_s,
            opts,
            &self.options(qopts),
        )
    }
    fn query(&self, expr: &str, time: Option<f64>) -> Result<QueryResult, QueryError> {
        self.inner.query(&self.restrict(expr), time)
    }
    fn columns(&self, query: &str) -> Result<HashSet<String>, QueryError> {
        self.inner.columns(&self.restrict(query))
    }
    fn time_range(&self) -> Option<(f64, f64)> {
        self.scope
            .header
            .time_range_ns
            .map(|(a, b)| (a as f64 / 1e9, b as f64 / 1e9))
    }
    fn time_range_ns(&self) -> Option<(u64, u64)> {
        self.scope.header.time_range_ns
    }
    fn interval(&self) -> f64 {
        self.scope.header.interval
    }
    fn source(&self) -> String {
        self.scope.header.source.clone()
    }
    fn version(&self) -> String {
        self.scope.header.version.clone()
    }
    fn filename(&self) -> Option<String> {
        self.inner.filename()
    }
    fn metadata_get(&self, key: &str) -> Option<String> {
        self.scope.metadata.get(key).cloned()
    }
    fn file_metadata(&self) -> HashMap<String, String> {
        self.scope.metadata.clone()
    }
    fn metric_unit(&self, name: &str) -> Option<String> {
        self.inner.metric_unit(name)
    }
    fn counter_names(&self) -> Vec<String> {
        self.names(Kind::Counter)
    }
    fn gauge_names(&self) -> Vec<String> {
        self.names(Kind::Gauge)
    }
    fn histogram_names(&self) -> Vec<String> {
        self.names(Kind::Histogram)
    }
    fn counter_labels(&self, name: &str) -> Vec<BTreeMap<String, String>> {
        self.labels(Kind::Counter, name)
    }
    fn gauge_labels(&self, name: &str) -> Vec<BTreeMap<String, String>> {
        self.labels(Kind::Gauge, name)
    }
    fn histogram_labels(&self, name: &str) -> Vec<BTreeMap<String, String>> {
        self.labels(Kind::Histogram, name)
    }
    fn gauge_histogram_names(&self) -> Vec<String> {
        self.names(Kind::GaugeHistogram)
    }
    fn gauge_histogram_labels(&self, name: &str) -> Vec<BTreeMap<String, String>> {
        self.labels(Kind::GaugeHistogram, name)
    }
    fn sample_timestamps(&self) -> Vec<u64> {
        self.inner.sample_timestamps()
    }
}

// ── A parquet file's source as a series label ───────────────────────────

/// The `source` label a parquet file's source gets when it is converted to
/// `.dendro` (`recording upgrade`): the file's `source` when it names one
/// source and no series carries a `source` label of its own; `None`
/// otherwise. The 5.x viewer labelled the file's series the same way, so the
/// converted archive presents as the file did.
pub fn parquet_source_label(reader: &metriken_query::ParquetReader) -> Option<String> {
    let source = MetricsSource::source(reader);
    if !crate::source_templates::is_one_source_name(&source) {
        return None;
    }
    let carries_source =
        |labels: Vec<BTreeMap<String, String>>| labels.iter().any(|l| l.contains_key("source"));
    let native = reader
        .counter_names()
        .iter()
        .any(|n| carries_source(reader.counter_labels(n)))
        || reader
            .gauge_names()
            .iter()
            .any(|n| carries_source(reader.gauge_labels(n)))
        || reader
            .histogram_names()
            .iter()
            .any(|n| carries_source(reader.histogram_labels(n)));
    (!native).then_some(source)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A store whose rows span `ticks` seconds and whose metadata is `meta`.
    fn store(ticks: std::ops::Range<u64>, meta: &[(&str, &str)]) -> metriken_query::MemoryStore {
        let store = metriken_query::MemoryStore::builder().build();
        if !ticks.is_empty() {
            let ts: Vec<u64> = ticks.clone().map(|t| t * 1_000_000_000).collect();
            let values: Vec<u64> = ticks.map(|t| t * 10).collect();
            store
                .insert_counter_series("x", BTreeMap::<String, String>::new(), ts, values, None)
                .unwrap();
        }
        for (k, v) in meta {
            store.set_metadata(*k, *v);
        }
        store
    }

    /// `Routed` and `Scoped` forward the two gauge-histogram listings, which
    /// `MetricsSource` defaults to empty: a gauge histogram held by the
    /// source shows through both, and `Scoped` keeps only its recording's
    /// series.
    #[test]
    fn a_gauge_histogram_shows_through_routed_and_scoped() {
        let host = |h: &str| -> BTreeMap<String, String> {
            [("host".to_string(), h.to_string())].into_iter().collect()
        };
        let store = metriken_query::MemoryStore::builder().build();
        for h in ["a", "b"] {
            store
                .insert_gauge_histogram_series(
                    "depth",
                    host(h),
                    ::histogram::Config::new(2, 8).unwrap(),
                    vec![1_000_000_000],
                    vec![metriken_storage::HistogramSnapshot {
                        index: vec![1],
                        count: vec![1],
                    }],
                )
                .unwrap();
        }
        let store: Arc<dyn MetricsSource> = Arc::new(store);
        assert_eq!(store.gauge_histogram_names(), ["depth"]);

        let routed = Routed::new(Arc::clone(&store), Vec::new());
        assert_eq!(routed.gauge_histogram_names(), ["depth"]);
        assert_eq!(routed.gauge_histogram_labels("depth").len(), 2);

        let matchers = scope_matchers(&[host("a"), host("b")]);
        let scope = Scope {
            sources: Vec::new(),
            matchers: matchers[0].clone(),
            header: Header::of(&*store),
            metadata: HashMap::new(),
            catalog: None,
        };
        let scoped = Scoped::new(&*store, &scope);
        assert_eq!(scoped.gauge_histogram_names(), ["depth"]);
        assert_eq!(scoped.gauge_histogram_labels("depth"), [host("a")]);
    }

    /// The baseline capture spans its own rows, which the experiment's are
    /// aligned against; only a baseline with none takes the span of the
    /// recordings beside it.
    #[test]
    fn routed_spans_the_baseline_unless_it_is_empty() {
        let s = 1_000_000_000;
        let beside: Vec<(String, Arc<dyn MetricsSource>)> =
            vec![("h".into(), Arc::new(store(0..30, &[])))];
        let routed = Routed::new(Arc::new(store(10..20, &[])), beside.clone());
        assert_eq!(routed.time_range_ns(), Some((10 * s, 19 * s)));
        assert_eq!(routed.time_range(), Some((10.0, 19.0)));
        let empty = Routed::new(Arc::new(store(0..0, &[])), beside);
        assert_eq!(empty.time_range_ns(), Some((0, 29 * s)));
        assert_eq!(empty.time_range(), Some((0.0, 29.0)));
    }

    /// A report's selection, marker and events come together from the first
    /// recording that carries a selection: the baseline's own first.
    #[test]
    fn report_markers_come_from_one_recording_baseline_first() {
        let baseline = store(0..2, &[("selection", "B"), ("report", "trimmed")]);
        let agent = store(
            0..2,
            &[("selection", "A"), ("events", "{}"), ("report", "trimmed")],
        );
        let none = store(0..2, &[("events", "stray")]);
        // A marker without a selection is not a report's.
        let marker_only = store(0..2, &[("report", "trimmed"), ("events", "own")]);
        let markers = report_markers(&[&none, &marker_only, &baseline, &agent]);
        assert_eq!(
            markers,
            [
                ("selection", "B".to_string()),
                ("report", "trimmed".to_string())
            ]
        );
        assert_eq!(report_markers(&[&baseline, &agent]), markers);
        assert_eq!(
            report_markers(&[&agent, &baseline]),
            [
                ("selection", "A".to_string()),
                ("report", "trimmed".to_string()),
                ("events", "{}".to_string())
            ]
        );
        assert!(report_markers(&[&none]).is_empty());
        assert_eq!(marker(&markers, "selection").as_deref(), Some("B"));
        assert_eq!(marker(&markers, "events"), None);
        let meta = with_report_markers(r#"{"source":"s"}"#, &report_markers(&[&agent]));
        let meta: serde_json::Value = serde_json::from_str(&meta).unwrap();
        assert_eq!(meta["events"], serde_json::json!({}));
        assert_eq!(meta["selection"], "A");
    }

    fn m(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    }

    #[test]
    fn a_comparison_is_asked_for_or_labelled() {
        let one_run = [
            m(&[("source", "rezolus"), ("host", "a")]),
            m(&[("source", "svc"), ("host", "a")]),
        ];
        assert_eq!(layout(&one_run, false), Layout::Combined);
        assert_eq!(layout(&one_run, true), Layout::Compare);
        assert_eq!(layout(&one_run[..1], false), Layout::Combined);
        let armed = [
            m(&[("source", "rezolus"), ("arm", "baseline")]),
            m(&[("source", "rezolus"), ("arm", "experiment")]),
        ];
        assert_eq!(layout(&armed, false), Layout::Compare);
        let one_armed = [m(&[("arm", "baseline")]), m(&[("host", "b")])];
        assert_eq!(layout(&one_armed, false), Layout::Compare);
    }

    /// The slots come from the arms, not the archive's order.
    #[test]
    fn arms_fill_the_slots() {
        let slots = |arms: &[Option<&str>]| {
            let labels: Vec<_> = arms
                .iter()
                .enumerate()
                .map(|(i, a)| {
                    let mut l = m(&[("source", "rezolus")]);
                    l.insert("n".into(), i.to_string());
                    if let Some(a) = a {
                        l.insert("arm".into(), a.to_string());
                    }
                    l
                })
                .collect();
            arm_slots(&labels)
        };
        let at = |r: Result<ArmSlots, String>| {
            let r = r.unwrap();
            (r.baseline, r.experiment)
        };
        assert_eq!(
            at(slots(&[Some("experiment"), Some("baseline")])),
            (1, Some(0))
        );
        assert_eq!(
            at(slots(&[Some("Baseline"), Some(" EXPERIMENT ")])),
            (0, Some(1))
        );
        assert_eq!(at(slots(&[None, None])), (0, Some(1)));
        assert_eq!(at(slots(&[Some("experiment")])), (0, None));
        // One standard arm decides both.
        assert_eq!(
            at(slots(&[Some("control"), Some("baseline")])),
            (1, Some(0))
        );
        assert_eq!(
            at(slots(&[Some("experiment"), Some("control")])),
            (1, Some(0))
        );
        let named = slots(&[Some("redis"), Some("valkey")]).unwrap();
        assert_eq!((named.baseline, named.experiment), (0, Some(1)));
        assert!(
            named
                .note
                .unwrap()
                .contains("arm=redis, the archive's first")
        );
        assert!(
            slots(&[Some("control"), Some("baseline")])
                .unwrap()
                .note
                .is_none()
        );
        // Whitespace around a standard arm still names it.
        assert!(
            slots(&[Some(" Baseline "), Some("control")])
                .unwrap()
                .note
                .is_none()
        );
        // Two arms of a service and an agent without one: the arms fill the
        // slots, and the note says nothing (the viewer names the agent).
        let concurrent = slots(&[Some("baseline"), Some("experiment"), None]).unwrap();
        assert_eq!((concurrent.baseline, concurrent.experiment), (0, Some(1)));
        assert_eq!(concurrent.note, None);
        let agent_first = slots(&[None, Some("experiment"), Some("baseline")]).unwrap();
        assert_eq!((agent_first.baseline, agent_first.experiment), (2, Some(1)));
        for refused in [
            &[Some("baseline"), None][..],
            &[None, Some("experiment"), None][..],
            &[Some("baseline"), Some("baseline")][..],
            &[Some("baseline"), Some("Baseline")][..],
            &[Some("baseline"), Some("experiment"), Some("c")][..],
        ] {
            assert!(slots(refused).is_err(), "{refused:?}");
        }
    }

    #[test]
    fn matchers_are_the_labels_that_differ() {
        let labels = [
            m(&[("source", "rezolus"), ("host", "a"), ("run", "1")]),
            m(&[("source", "rezolus"), ("host", "b"), ("run", "1")]),
            m(&[("source", "svc"), ("host", "a"), ("run", "1")]),
        ];
        assert_eq!(
            scope_matchers(&labels),
            [
                eqs(&[("host", "a"), ("source", "rezolus")]),
                eqs(&[("host", "b"), ("source", "rezolus")]),
                eqs(&[("host", "a"), ("source", "svc")]),
            ]
        );
        assert_eq!(scope_matchers(&labels[..1]), [eqs(&[])]);
        let twins = [
            m(&[("source", "rezolus"), (RECORDING_LABEL, "0")]),
            m(&[("source", "rezolus"), (RECORDING_LABEL, "1")]),
        ];
        assert_eq!(
            scope_matchers(&twins),
            [
                eqs(&[(RECORDING_LABEL, "0")]),
                eqs(&[(RECORDING_LABEL, "1")])
            ]
        );
    }

    /// A recording that lacks a label another carries is told apart by the
    /// other's value: `role!="x"`. Each scope selects its recording alone.
    /// A label with an empty value counts as absent, as the engine compares
    /// it: recordings whose labels are equal once an empty value is read as
    /// absent get no matcher between them and are not told apart, since
    /// metriken-storage gives `__recording__` only to exactly equal label
    /// sets.
    #[test]
    fn a_recording_lacking_a_label_is_selected_by_its_absence() {
        let pair = [
            m(&[("source", "rezolus"), ("host", "a")]),
            m(&[("source", "rezolus"), ("host", "a"), ("role", "x")]),
        ];
        let scopes = scope_matchers(&pair);
        assert_eq!(
            scopes,
            [vec![Matcher::ne("role", "x")], eqs(&[("role", "x")])]
        );
        let three = [
            m(&[("host", "a"), ("role", "x")]),
            m(&[("host", "b")]),
            m(&[("host", "c"), ("role", "y")]),
            m(&[("host", "d")]),
        ];
        let scopes = scope_matchers(&three);
        assert_eq!(
            scopes[1],
            [
                Matcher::eq("host", "b"),
                Matcher {
                    label: "role".into(),
                    op: MatchOp::NotRegex,
                    value: "x|y".into(),
                },
            ]
        );
        for (labels, scope) in [(&pair[..], scope_matchers(&pair)), (&three[..], scopes)] {
            for (i, matchers) in scope.iter().enumerate() {
                let selected: Vec<usize> = (0..labels.len())
                    .filter(|j| matchers.iter().all(|m| m.matches(&labels[*j])))
                    .collect();
                assert_eq!(selected, [i], "{matchers:?}");
            }
        }
        // An empty value and an absent key are one value to the engine.
        let empty = [
            m(&[("host", "a"), ("role", "")]),
            m(&[("host", "a")]),
            m(&[("host", "a"), ("role", "x")]),
        ];
        let scopes = scope_matchers(&empty);
        assert_eq!(scopes[0], [Matcher::ne("role", "x")]);
        assert_eq!(scopes[1], [Matcher::ne("role", "x")]);
        assert_eq!(scopes[2], eqs(&[("role", "x")]));
        let twins = [m(&[("host", "a"), ("role", "")]), m(&[("host", "a")])];
        assert_eq!(scope_matchers(&twins), [eqs(&[]), eqs(&[])]);
        assert_eq!(
            restrict_query("cpu_cores", &scope_matchers(&pair)[0]),
            r#"cpu_cores{role!="x"}"#
        );
    }

    #[test]
    fn instances_are_named_by_host_and_keyed_for_a_route() {
        let names = instance_names(&[
            m(&[("source", "rezolus"), ("host", "Web 01")]),
            m(&[("source", "rezolus"), ("host", "web/01")]),
        ]);
        assert_eq!(names, ["Web 01", "web/01"]);
        assert_eq!(instance_keys(&names), ["web-01", "web-01-2"]);
        let names = instance_names(&[m(&[("source", "a")]), m(&[("source", "b")])]);
        assert_eq!(names, ["a", "b"]);
        let names = instance_names(&[
            m(&[("alias", "web"), ("host", "h1")]),
            m(&[("alias", "db"), ("host", "h2")]),
        ]);
        assert_eq!(names, ["web", "db"]);
        let names = instance_names(&[
            m(&[("source", "a"), (RECORDING_LABEL, "0")]),
            m(&[("source", "a"), (RECORDING_LABEL, "3")]),
        ]);
        assert_eq!(names, ["recording 1", "recording 2"]);
        // A host two recordings share names neither alone.
        let names = instance_names(&[
            m(&[("source", "rezolus"), ("host", "a")]),
            m(&[("source", "svc"), ("host", "a")]),
            m(&[("source", "rezolus"), ("host", "b")]),
        ]);
        assert_eq!(names, ["a/rezolus", "a/svc", "b/rezolus"]);
        assert_eq!(base_route("/cpu@web-01"), "/cpu");
        assert_eq!(base_route("/cpu"), "/cpu");
    }

    fn eqs(pairs: &[(&str, &str)]) -> Vec<Matcher> {
        pairs.iter().map(|(k, v)| Matcher::eq(k, v)).collect()
    }

    fn h1() -> Vec<Matcher> {
        eqs(&[("host", "h1")])
    }

    /// `drop_matchers` removes `label="..."` in any quoting and in every
    /// selector form, keeps every other matcher, and keeps the `source`
    /// matcher of a nameless selector with no other `=` matcher with a
    /// non-empty value, or of a branch with a quoted name.
    #[test]
    fn source_matchers_are_dropped_from_every_selector() {
        let d = |removed, kept| Dropped { removed, kept };
        for (query, want, dropped) in [
            (
                r#"sum(irate(x{source="vllm",a="b"}[5s]))"#,
                r#"sum(irate(x{a="b"}[5s]))"#,
                d(1, 0),
            ),
            (r#"x{a="b", source="vllm"}"#, r#"x{a="b"}"#, d(1, 0)),
            (r#"x{source="vllm"}"#, "x", d(1, 0)),
            ("x {source='vllm'} + y", "x + y", d(1, 0)),
            (
                r#"{__name__="x", source="vllm"}"#,
                r#"{__name__="x"}"#,
                d(1, 0),
            ),
            (r#"{source="vllm"}"#, r#"{source="vllm"}"#, d(0, 1)),
            (r#"x{a="1" or source="vllm"}"#, "x", d(1, 0)),
            (
                r#"x{a="1",source="v" or b="2"}"#,
                r#"x{a="1" or b="2"}"#,
                d(1, 0),
            ),
            (r#"x{source!="vllm"}"#, r#"x{source!="vllm"}"#, d(0, 0)),
            (r#"x{source=~"vllm"}"#, r#"x{source=~"vllm"}"#, d(0, 0)),
            (
                r#"histogram_quantiles([0.5, 0.99], x{source="vllm"})"#,
                "histogram_quantiles([0.5, 0.99], x)",
                d(1, 0),
            ),
            (
                r#"sum by (source) (x{source="vllm"})"#,
                "sum by (source) (x)",
                d(1, 0),
            ),
            (
                r#"x{a="source=\"vllm\""}"#,
                r#"x{a="source=\"vllm\""}"#,
                d(0, 0),
            ),
            (
                r#"x{source="a"} / on (host) y{source="b"}"#,
                "x / on (host) y",
                d(2, 0),
            ),
            (r#"x{source="a"}offset 5m"#, "x offset 5m", d(1, 0)),
            (r#"x{source="a"}and y"#, "x and y", d(1, 0)),
            (r#"{source="a", host="h"}"#, r#"{host="h"}"#, d(1, 0)),
            (
                r#"{source="a", host!="h"}"#,
                r#"{source="a", host!="h"}"#,
                d(0, 1),
            ),
            (
                r#"{source="a", host=""}"#,
                r#"{source="a", host=""}"#,
                d(0, 1),
            ),
            (
                r#"{"x.y", source="a", host="h"}"#,
                r#"{"x.y", source="a", host="h"}"#,
                d(0, 1),
            ),
        ] {
            assert_eq!(
                drop_matchers(query, "source"),
                (want.to_string(), dropped),
                "{query}"
            );
        }
    }

    #[test]
    fn every_selector_gains_the_matchers() {
        let cases = [
            ("cpu_cores", r#"cpu_cores{host="h1"}"#),
            (
                "sum(irate(cpu_usage[5m])) / cpu_cores",
                r#"sum(irate(cpu_usage{host="h1"}[5m])) / cpu_cores{host="h1"}"#,
            ),
            (
                r#"sum by (id, state) (irate(cpu_usage{state="user"}[5m]))"#,
                r#"sum by (id, state) (irate(cpu_usage{state="user",host="h1"}[5m]))"#,
            ),
            (
                r#"sum(irate(x[1m])) by (cpu) / on(cpu) group_left(id) y"#,
                r#"sum(irate(x{host="h1"}[1m])) by (cpu) / on(cpu) group_left(id) y{host="h1"}"#,
            ),
            (
                "histogram_quantiles([0.5, 0.99], scheduler_runqueue_latency)",
                r#"histogram_quantiles([0.5, 0.99], scheduler_runqueue_latency{host="h1"})"#,
            ),
            (
                r#"sum by (op) (histogram_irate(blockio_latency{op="read"}))"#,
                r#"sum by (op) (histogram_irate(blockio_latency{op="read",host="h1"}))"#,
            ),
            (
                r#"sum(irate({__name__="redis/cmds",source="valkey"}[5s]))"#,
                r#"sum(irate({__name__="redis/cmds",source="valkey",host="h1"}[5s]))"#,
            ),
            ("x{}", r#"x{host="h1"}"#),
            (r#"x{a="b",}"#, r#"x{a="b",host="h1"}"#),
            ("x / 1e9 + 0x1F * .5", r#"x{host="h1"} / 1e9 + 0x1F * .5"#),
            (
                "x offset 5m > bool 1e-3",
                r#"x{host="h1"} offset 5m > bool 1e-3"#,
            ),
            (
                "rate(x[5m:1m]) and y",
                r#"rate(x{host="h1"}[5m:1m]) and y{host="h1"}"#,
            ),
            (
                r#"sum without (cpu) (x) unless count by (id) (y)"#,
                r#"sum without (cpu) (x{host="h1"}) unless count by (id) (y{host="h1"})"#,
            ),
            (
                r#"label_replace(cpu_usage, "dst", "{$1}", "src", "(.*)")"#,
                r#"label_replace(cpu_usage{host="h1"}, "dst", "{$1}", "src", "(.*)")"#,
            ),
            (
                r#"sum(irate(cgroup_syscall{op="read",name=~"__SELECTED_CGROUPS__"}[5m]))"#,
                r#"sum(irate(cgroup_syscall{op="read",name=~"__SELECTED_CGROUPS__",host="h1"}[5m]))"#,
            ),
            ("topk(5, x)", r#"topk(5, x{host="h1"})"#),
            ("sum (x)", r#"sum (x{host="h1"})"#),
            ("count", r#"count{host="h1"}"#),
        ];
        for (query, want) in cases {
            assert_eq!(restrict_query(query, &h1()), want, "{query}");
        }
    }

    /// A scope's `!~` alternatives are the other recordings' values escaped
    /// as a regular expression, so a value holding `.` or `+` excludes
    /// itself and nothing else, in the scope's own check and in the query.
    #[test]
    fn a_scopes_alternatives_are_escaped_values() {
        let three = [
            m(&[("host", "a"), ("role", "web.01")]),
            m(&[("host", "b")]),
            m(&[("host", "c"), ("role", "x+y")]),
        ];
        let scope = &scope_matchers(&three)[1][1];
        assert_eq!(scope.value, r"web\.01|x\+y");
        assert!(!scope.matches(&m(&[("role", "web.01")])));
        assert!(!scope.matches(&m(&[("role", "x+y")])));
        assert!(scope.matches(&m(&[("role", "webX01")])), "`.` is literal");
        assert!(scope.matches(&m(&[("role", "xxy")])), "`+` is literal");
        assert!(scope.matches(&m(&[])), "a series without the label passes");
    }

    #[test]
    fn a_selector_keeps_its_own_matcher_on_a_key_and_gains_the_scopes() {
        let both = eqs(&[("host", "h1"), ("source", "svc")]);
        assert_eq!(
            restrict_query(r#"up{source="vllm"} + down"#, &both),
            r#"up{source="vllm",host="h1",source="svc"} + down{host="h1",source="svc"}"#
        );
        // A matcher the selector has already is not repeated, so restricting
        // twice changes nothing.
        assert_eq!(
            restrict_query(r#"up{source = "svc", host!~"h.*"}"#, &both),
            r#"up{source = "svc", host!~"h.*",host="h1"}"#
        );
        let once = restrict_query("sum(irate(x[5m])) / y", &both);
        assert_eq!(restrict_query(&once, &both), once);
        assert_eq!(
            restrict_query(r#"x{host!=""} + y{host=~".+"} + z{host=""}"#, &h1()),
            r#"x{host!="",host="h1"} + y{host=~".+",host="h1"} + z{host="",host="h1"}"#
        );
    }

    /// Each `or` branch of a selector's braces gains the matchers, and a `#`
    /// comment is skipped, quotes and braces in it included.
    #[test]
    fn or_branches_and_comments() {
        assert_eq!(
            restrict_query(r#"x{a="1" or b="2"}"#, &h1()),
            r#"x{a="1",host="h1" or b="2",host="h1"}"#
        );
        assert_eq!(
            restrict_query(r#"x{host="h9" or b="2"}"#, &h1()),
            r#"x{host="h9",host="h1" or b="2",host="h1"}"#
        );
        // `or` as a label value or name part is not a separator.
        assert_eq!(
            restrict_query(r#"x{color="or",orient="v"}"#, &h1()),
            r#"x{color="or",orient="v",host="h1"}"#
        );
        assert_eq!(
            restrict_query("sum(x) # don't {count} y\n/ z", &h1()),
            "sum(x{host=\"h1\"}) # don't {count} y\n/ z{host=\"h1\"}"
        );
    }

    /// A recording any of whose sources lacks a uuid has none to be scoped
    /// by, rather than a scope that leaves that source out.
    #[test]
    fn a_recording_with_a_source_without_a_uuid_has_no_uuids() {
        let some = |s: &str| Some(s.to_string());
        assert_eq!(source_uuids([some("a"), some("b")]), ["a", "b"]);
        assert!(source_uuids([some("a"), None]).is_empty());
        assert!(source_uuids([]).is_empty());
    }

    #[test]
    fn values_are_escaped_and_no_matchers_change_nothing() {
        let odd = eqs(&[("host", "a\"b\\c")]);
        assert_eq!(restrict_query("x", &odd), r#"x{host="a\"b\\c"}"#);
        assert_eq!(restrict_query("sum(x)", &[]), "sum(x)");
    }
}
