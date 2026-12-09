//! `recording convert` of a raw V1/V2 capture in which one snapshot carries
//! several metrics under one name.
//!
//! A V1/V2 snapshot names each metric, and nothing kept two metrics from
//! sharing a name: per-CPU counters with an `id` label, a counter and a
//! gauge of one name, rezolus 5.6 to 5.17's external metrics (all named
//! `""`, told apart by their `metric` metadata). metriken-storage 0.15
//! writes each distinct name, kind and metadata to its own column, the
//! first under the name and a later one under `<name>#<n>`, with the name
//! added as `metric` metadata unless the entry has one. An entry with the
//! same name, kind and metadata as an earlier one in its snapshot is
//! dropped and the earlier one kept, with a warning on stderr (once per
//! sampler).
//!
//! Before 0.15 (rezolus 6.0.0-alpha.195, on metriken-storage 0.14.2) most of
//! these shapes did not convert. Each one alone, except a counter and a
//! gauge of one name, failed with `failed to encode a <sampler> segment:
//! Invalid argument error: all columns in a record batch must have the same
//! length` and wrote nothing. A counter and a gauge of one name converted
//! with only the counter, and the gauge was lost without an error. The same
//! capture without duplicates converted and answered as it does now.
//!
//! `tests/fixtures/raw/duplicate-names-v{1,2}.raw` are built by
//! [`capture`]; regenerate them with
//! `REZOLUS_BLESS=1 cargo test --test convert_duplicate_names fixtures_match_the_generator`,
//! only when the capture is meant to change. The tests convert each with this build and pin
//! the series names, labels and values that `mcp describe-metrics` and
//! `mcp query` report.

use std::collections::BTreeMap;
use std::collections::HashMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, SystemTime};

use metriken_exposition::{Counter, Gauge, Histogram, Snapshot, SnapshotV1, SnapshotV2};
use serde_json::Value;

fn bin() -> &'static str {
    env!("CARGO_BIN_EXE_rezolus")
}

fn fixture(version: u8) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join(format!("tests/fixtures/raw/duplicate-names-v{version}.raw"))
}

/// The first snapshot's time: 2026-08-13T05:48:24Z.
const START_NS: u64 = 1_786_600_104_000_000_000;
const SNAPSHOTS: u64 = 6;

fn md(pairs: &[(&str, &str)]) -> HashMap<String, String> {
    pairs
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect()
}

/// A histogram (grouping power 3, max value power 32) holding `count`
/// observations of `value`.
fn histogram(value: u64, count: u64) -> histogram::Histogram {
    let mut h = histogram::Histogram::new(3, 32).unwrap();
    if count > 0 {
        h.add(value, count).unwrap();
    }
    h
}

/// Snapshot `i`'s metrics. Values grow with `i` so every counter has a
/// distinct, constant rate.
fn metrics(i: u64) -> (Vec<Counter>, Vec<Gauge>, Vec<Histogram>) {
    let counters = vec![
        // Per-CPU counters under one name, told apart by `id`; each carries
        // `metric`, as a 5.x agent's do.
        Counter::new(
            "cpu_usage".into(),
            100 * i,
            md(&[
                ("sampler", "cpu"),
                ("metric", "cpu_usage"),
                ("id", "0"),
                ("state", "user"),
            ]),
        ),
        Counter::new(
            "cpu_usage".into(),
            300 * i,
            md(&[
                ("sampler", "cpu"),
                ("metric", "cpu_usage"),
                ("id", "1"),
                ("state", "user"),
            ]),
        ),
        // Two counters under one name with no `metric` metadata.
        Counter::new(
            "requests".into(),
            10 * i,
            md(&[("sampler", "ext"), ("op", "get")]),
        ),
        Counter::new(
            "requests".into(),
            i,
            md(&[("sampler", "ext"), ("op", "set")]),
        ),
        // The first `requests` again, same kind and metadata, another value.
        Counter::new(
            "requests".into(),
            999 * i,
            md(&[("sampler", "ext"), ("op", "get")]),
        ),
        // External metrics as rezolus 5.6 to 5.17 wrote them: named "",
        // told apart by `metric`.
        Counter::new(
            "".into(),
            5 * i,
            md(&[("sampler", "ext"), ("metric", "ext_tokens")]),
        ),
        Counter::new(
            "".into(),
            7 * i,
            md(&[("sampler", "ext"), ("metric", "ext_errors")]),
        ),
    ];
    let gauges = vec![
        Gauge::new("cpu_cores".into(), 2, md(&[("sampler", "cpu")])),
        // A gauge named like the counters above.
        Gauge::new(
            "requests".into(),
            40 + i as i64,
            md(&[("sampler", "ext"), ("op", "get")]),
        ),
    ];
    // Histograms carry their configuration as metadata, as
    // metriken-exposition's snapshotter stamps it; a reader drops a
    // histogram column without it.
    let histograms = vec![
        Histogram::new(
            "latency".into(),
            histogram(1_000, 10 * i),
            md(&[
                ("sampler", "blockio"),
                ("metric", "latency"),
                ("op", "read"),
                ("grouping_power", "3"),
                ("max_value_power", "32"),
            ]),
        ),
        Histogram::new(
            "latency".into(),
            histogram(100_000, 10 * i),
            md(&[
                ("sampler", "blockio"),
                ("metric", "latency"),
                ("op", "write"),
                ("grouping_power", "3"),
                ("max_value_power", "32"),
            ]),
        ),
    ];
    (counters, gauges, histograms)
}

/// The capture: `SNAPSHOTS` snapshots one second apart, V1 or V2.
fn capture(version: u8) -> Vec<u8> {
    let mut out = Vec::new();
    for i in 0..SNAPSHOTS {
        let systemtime =
            SystemTime::UNIX_EPOCH + Duration::from_nanos(START_NS + i * 1_000_000_000);
        let (counters, gauges, histograms) = metrics(i);
        let snapshot = match version {
            1 => Snapshot::V1(SnapshotV1 {
                systemtime,
                metadata: HashMap::new(),
                counters,
                gauges,
                histograms,
                gauge_histograms: Vec::new(),
            }),
            2 => Snapshot::V2(SnapshotV2 {
                systemtime,
                duration: Duration::from_millis(1),
                metadata: HashMap::new(),
                counters,
                gauges,
                histograms,
                gauge_histograms: Vec::new(),
            }),
            _ => unreachable!(),
        };
        out.extend_from_slice(&Snapshot::to_msgpack(&snapshot).unwrap());
    }
    out
}

/// Decode a stream of msgpack snapshots into JSON values, which compare
/// metadata maps regardless of their order.
fn decode(bytes: &[u8]) -> Vec<Value> {
    let mut r = std::io::Cursor::new(bytes);
    let mut out = Vec::new();
    while (r.position() as usize) < bytes.len() {
        let s: Snapshot = rmp_serde::from_read(&mut r).unwrap();
        out.push(serde_json::to_value(&s).unwrap());
    }
    out
}

/// The committed captures hold what [`capture`] builds (not its bytes:
/// metadata maps encode in hash order). With `REZOLUS_BLESS` set, write
/// them instead.
#[test]
fn fixtures_match_the_generator() {
    for version in [1, 2] {
        let path = fixture(version);
        let built = capture(version);
        if std::env::var_os("REZOLUS_BLESS").is_some() {
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, &built).unwrap();
            continue;
        }
        let committed = std::fs::read(&path).unwrap();
        assert!(
            decode(&committed) == decode(&built),
            "{} differs from capture({version}); regenerate with REZOLUS_BLESS=1",
            path.display()
        );
    }
}

/// Convert the version `version` capture into `dir` with this build.
fn convert(version: u8, dir: &Path) -> PathBuf {
    let out = dir.join(format!("v{version}.dendro"));
    let status = Command::new(bin())
        .args(["recording", "convert"])
        .arg(fixture(version))
        .arg("-o")
        .arg(&out)
        .env_remove("RUST_LOG")
        .output()
        .unwrap();
    assert!(status.status.success(), "{status:?}");
    out
}

/// Each metric `mcp describe-metrics` lists, by kind, with its series count
/// and label keys.
fn described(archive: &Path) -> Vec<(String, String, String, String)> {
    let out = Command::new(bin())
        .args(["mcp", "describe-metrics"])
        .arg(archive)
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    let text = String::from_utf8(out.stdout).unwrap();
    let mut kind = String::new();
    let mut found = Vec::new();
    let mut current: Option<(String, String, String)> = None;
    for line in text.lines() {
        let line = line.trim();
        for k in ["COUNTERS", "GAUGES", "HISTOGRAMS"] {
            if line.starts_with(k) {
                kind = k.to_string();
            }
        }
        if line.starts_with("SUMMARY") {
            break;
        }
        if let Some(name) = line.strip_prefix("• ") {
            current = Some((kind.clone(), name.to_string(), String::new()));
        } else if let Some(labels) = line.strip_prefix("Labels: ") {
            if let Some(c) = current.as_mut() {
                c.2 = labels.to_string();
            }
        } else if let Some(count) = line.strip_prefix("Series count: ") {
            let (k, n, l) = current.take().unwrap();
            found.push((k, n, l, count.to_string()));
        }
    }
    found
}

/// Each series `query` returns on `archive`, by its labels, with the
/// distinct values of its points and how many points it has.
type Answer = BTreeMap<BTreeMap<String, String>, (Vec<f64>, usize)>;

/// This build's answers to `queries` on `archive`, through the MCP server's
/// `query` tool.
fn ask(archive: &Path, queries: &[&str]) -> Vec<Answer> {
    let mut child = Command::new(bin())
        .arg("mcp")
        .env_remove("REZOLUS_TEMPLATES")
        .env_remove("RUST_LOG")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    {
        let mut stdin = child.stdin.take().unwrap();
        let init =
            serde_json::json!({"jsonrpc": "2.0", "id": 0, "method": "initialize", "params": {}});
        writeln!(stdin, "{init}").unwrap();
        writeln!(
            stdin,
            "{}",
            serde_json::json!({"jsonrpc": "2.0", "method": "notifications/initialized"})
        )
        .unwrap();
        for (i, q) in queries.iter().enumerate() {
            let call = serde_json::json!({
                "jsonrpc": "2.0", "id": i + 1, "method": "tools/call",
                "params": {"name": "query", "arguments": {"parquet_file": archive, "query": q}},
            });
            writeln!(stdin, "{call}").unwrap();
        }
    }
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success(), "{out:?}");
    let stdout = String::from_utf8(out.stdout).unwrap();
    let responses: BTreeMap<u64, Value> = stdout
        .lines()
        .map(|l| serde_json::from_str::<Value>(l).unwrap())
        .filter_map(|v| Some((v.get("id")?.as_u64()?, v)))
        .collect();
    queries
        .iter()
        .enumerate()
        .map(|(i, q)| {
            let r = &responses[&(i as u64 + 1)];
            let text = r
                .pointer("/result/content/0/text")
                .and_then(Value::as_str)
                .unwrap_or_else(|| panic!("{q}: no result: {r}"));
            let matrix: Value =
                serde_json::from_str(text).unwrap_or_else(|e| panic!("{q}: {e}: {text}"));
            matrix["result"]
                .as_array()
                .unwrap()
                .iter()
                .map(|s| {
                    let labels: BTreeMap<String, String> =
                        serde_json::from_value(s["metric"].clone()).unwrap();
                    let points = s["values"].as_array().unwrap();
                    let mut values: Vec<f64> = points
                        .iter()
                        .map(|p| match &p[1] {
                            Value::String(v) => v.parse().unwrap(),
                            v => v.as_f64().unwrap(),
                        })
                        .collect();
                    values.sort_by(f64::total_cmp);
                    values.dedup();
                    (labels, (values, points.len()))
                })
                .collect()
        })
        .collect()
}

fn labels(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
    pairs
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect()
}

/// The queries the tests ask, and what each answers: every distinct entry
/// of the capture is its own series, named by its `metric` metadata or else its
/// entry name, with its own labels and the values the capture wrote. The
/// repeated `requests{op="get"}` counter (999 per second) is not among
/// them.
fn expected() -> Vec<(&'static str, Answer)> {
    let one = |pairs: &[(&str, &str)], values: &[f64], points: usize| {
        (labels(pairs), (values.to_vec(), points))
    };
    let rate = |name: &str, extra: &[(&str, &str)], sampler: &str, v: f64| {
        let mut pairs = vec![
            ("__name__", name),
            ("sampler", sampler),
            ("source", "rezolus"),
        ];
        pairs.extend_from_slice(extra);
        one(&pairs, &[v], 5)
    };
    vec![
        (
            "irate(cpu_usage[1s])",
            [
                rate("cpu_usage", &[("id", "0"), ("state", "user")], "cpu", 100.0),
                rate("cpu_usage", &[("id", "1"), ("state", "user")], "cpu", 300.0),
            ]
            .into(),
        ),
        (
            "irate(requests[1s])",
            [
                rate("requests", &[("op", "get")], "ext", 10.0),
                rate("requests", &[("op", "set")], "ext", 1.0),
            ]
            .into(),
        ),
        (
            "requests",
            [one(
                &[
                    ("__name__", "requests"),
                    ("op", "get"),
                    ("sampler", "ext"),
                    ("source", "rezolus"),
                ],
                &[40.0, 41.0, 42.0, 43.0, 44.0, 45.0],
                6,
            )]
            .into(),
        ),
        (
            "irate(ext_tokens[1s])",
            [rate("ext_tokens", &[], "ext", 5.0)].into(),
        ),
        (
            "irate(ext_errors[1s])",
            [rate("ext_errors", &[], "ext", 7.0)].into(),
        ),
        (
            "cpu_cores",
            [one(
                &[
                    ("__name__", "cpu_cores"),
                    ("sampler", "cpu"),
                    ("source", "rezolus"),
                ],
                &[2.0],
                6,
            )]
            .into(),
        ),
        // 1000 and 100000 at grouping power 3 fall in the buckets whose
        // upper edges are 1023 and 106495.
        (
            "histogram_quantile(0.5, latency{op=\"read\"})",
            [one(
                &[("__name__", "latency"), ("quantile", "0.5")],
                &[1023.0],
                5,
            )]
            .into(),
        ),
        (
            "histogram_quantile(0.5, latency{op=\"write\"})",
            [one(
                &[("__name__", "latency"), ("quantile", "0.5")],
                &[106495.0],
                5,
            )]
            .into(),
        ),
    ]
}

fn converts_each_distinct_entry_to_its_own_series(version: u8) {
    let dir = tempfile::tempdir().unwrap();
    let archive = convert(version, dir.path());

    let metrics: Vec<(String, String, String, String)> = [
        ("COUNTERS", "cpu_usage", "id, sampler, source, state", "2"),
        ("COUNTERS", "ext_errors", "sampler, source", "1"),
        ("COUNTERS", "ext_tokens", "sampler, source", "1"),
        ("COUNTERS", "requests", "op, sampler, source", "2"),
        ("GAUGES", "cpu_cores", "sampler, source", "1"),
        ("GAUGES", "requests", "op, sampler, source", "1"),
        ("HISTOGRAMS", "latency", "op, sampler, source", "2"),
    ]
    .iter()
    .map(|(k, n, l, c)| (k.to_string(), n.to_string(), l.to_string(), c.to_string()))
    .collect();
    assert_eq!(described(&archive), metrics, "V{version}");

    let expected = expected();
    let queries: Vec<&str> = expected.iter().map(|(q, _)| *q).collect();
    for ((query, want), got) in expected.iter().zip(ask(&archive, &queries)) {
        assert_eq!(&got, want, "V{version}: {query}");
    }
}

#[test]
fn a_v1_capture_with_duplicate_names_converts_each_distinct_entry_to_its_own_series() {
    converts_each_distinct_entry_to_its_own_series(1);
}

#[test]
fn a_v2_capture_with_duplicate_names_converts_each_distinct_entry_to_its_own_series() {
    converts_each_distinct_entry_to_its_own_series(2);
}

/// A repeated entry is dropped; the library says so with a `tracing::warn!`,
/// which reaches stderr only when `recording` installs a subscriber.
#[test]
fn convert_warns_on_stderr_about_the_dropped_duplicate_entry() {
    for version in [1, 2] {
        let dir = tempfile::tempdir().unwrap();
        let out = Command::new(bin())
            .args(["recording", "convert"])
            .arg(fixture(version))
            .arg("-o")
            .arg(dir.path().join("out.dendro"))
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            stderr.contains("WARN") && stderr.contains("repeats the entry \"requests\""),
            "V{version}: stderr: {stderr}"
        );
    }
}
