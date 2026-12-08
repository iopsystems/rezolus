//! Archives written by a released rezolus, read by this one.
//!
//! `tests/fixtures/released/` holds pairs of archives, a `.rez` and a
//! `.dendro`, that a released rezolus wrote, and for each pair a golden file
//! of what that release's MCP `query` tool answered on each archive (see
//! that directory's README):
//!
//! - `v5.29.2.*` and `golden.json`: rezolus 5.29.2 on macOS. Gauges, `irate`
//!   and `rate`. Every histogram column is null, so they cover no histogram
//!   read.
//! - `v5.33.2-linux.*` and `golden-v5.33.2-linux.json`: rezolus 5.33.2 on
//!   Linux with the BPF histogram samplers. `histogram_quantile`,
//!   `histogram_quantiles` and `histogram_percentiles` over the runqueue,
//!   syscall, block IO and TCP packet latency histograms.
//!
//! This test upgrades each `.rez` with `recording upgrade`, opens each
//! `.dendro` as it is, and asks this build's `query` tool the same queries.
//! Every point the release returned must come back at the same timestamp
//! with the same value, for the same series, and each recording keeps its
//! labels and metadata.
//!
//! The queries are ones whose meaning did not change in 6.0. Two kinds are
//! left out. `rate(x[r])` with `r` longer than the interval: 5.x returned
//! the per-step rate and ignored `[r]`, where 6.0 averages over
//! `[t - r, t]`. A strided histogram call (`histogram_quantiles([..], h,
//! 5)`): metriken-query 0.39.0 and 0.40.0 moved its windows to multiples of
//! the stride, shared each row's delta among the windows it overlaps, and
//! stamped a closed window at its close, where 5.x laid windows from the first
//! row and stamped each at its last row.

use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde_json::Value;

fn bin() -> &'static str {
    env!("CARGO_BIN_EXE_rezolus")
}

fn released() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/released")
}

/// One pair of archives a release wrote, and what that release answered.
struct Fixture {
    /// The archives are `<stem>.rez` and `<stem>.dendro`.
    stem: &'static str,
    /// The golden file golden.py writes for this pair.
    golden: &'static str,
    /// The release that wrote the archives and the golden file.
    version: &'static str,
    /// The recording's `host` label and its systeminfo's `hostname`.
    host: &'static str,
    /// The queries the golden file answers, as in golden.py's set.
    queries: &'static [&'static str],
    /// The fewest points a golden series holds.
    min_points: usize,
    /// Whether every golden series must hold a value other than zero, so a
    /// fixture whose histograms recorded nothing cannot pass.
    nonzero: bool,
}

/// 5.29.2 on macOS: 15 points for each gauge and 13 for each rate.
const V5_29_2: Fixture = Fixture {
    stem: "v5.29.2",
    golden: "golden.json",
    version: "5.29.2",
    host: "macbook.localdomain",
    queries: &[
        "cpu_cores",
        "rezolus_memory_usage_resident_set_size",
        "rate(cpu_usage[1s])",
        "sum by (state) (irate(cpu_usage[5s]))",
        "irate(blockio_operations[5s])",
        "irate(blockio_bytes[5s])",
        "irate(blockio_driver_errors[5s])",
        "irate(rezolus_context_switch[5s])",
        "irate(blockio_service_time[5s])",
        "irate(rezolus_memory_page_faults[5s])",
        "rate(rezolus_cpu_usage[1s])",
    ],
    min_points: 13,
    nonzero: false,
};

/// 5.33.2 on Linux: 61 rows a table, 60 points for each quantile.
const V5_33_2_LINUX: Fixture = Fixture {
    stem: "v5.33.2-linux",
    golden: "golden-v5.33.2-linux.json",
    version: "5.33.2",
    host: "linux-fixture",
    queries: &[
        "histogram_quantile(0.5, scheduler_runqueue_latency)",
        "histogram_quantile(0.99, scheduler_runqueue_latency)",
        "histogram_quantiles([0.5, 0.9, 0.99, 0.999], scheduler_runqueue_latency)",
        "histogram_percentiles([0.5, 0.99], scheduler_runqueue_latency)",
        "histogram_quantile(0.99, syscall_latency)",
        "histogram_quantile(0.99, syscall_latency{op=\"read\"})",
        "histogram_quantiles([0.5, 0.99], syscall_latency{op=\"read\"})",
        "histogram_percentiles([0.5, 0.9, 0.99], syscall_latency)",
        "histogram_quantile(0.99, blockio_device_latency)",
        "histogram_quantiles([0.5, 0.99], blockio_device_latency{op=\"write\"})",
        "histogram_quantile(0.99, tcp_packet_latency)",
        "histogram_quantiles([0.5, 0.99], tcp_packet_latency)",
    ],
    min_points: 60,
    nonzero: true,
};

/// A point's timestamp in microseconds. 5.29.2 answered at whole seconds;
/// 5.33.2's histogram answers are at the rows' timestamps, which are not.
type Micros = u64;
type Points = BTreeMap<Micros, f64>;
type Labels = BTreeMap<String, String>;
/// A series' labels other than `host` and `source`, as sorted pairs.
type Key = Vec<(String, String)>;

const SECOND: Micros = 1_000_000;

/// A query's series, keyed by their labels other than `host` and `source`.
/// 5.x's `query` left out the recording's labels; this build adds them.
fn series(results: &Value) -> BTreeMap<Key, (Labels, Points)> {
    let mut out = BTreeMap::new();
    for s in results.as_array().unwrap() {
        let labels: BTreeMap<String, String> = serde_json::from_value(s["labels"].clone()).unwrap();
        let key: Key = labels
            .iter()
            .filter(|(k, _)| *k != "host" && *k != "source")
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        let points = s["points"]
            .as_array()
            .unwrap()
            .iter()
            .map(|p| {
                let t = p[0].as_f64().unwrap();
                ((t * 1e6).round() as Micros, p[1].as_f64().unwrap())
            })
            .collect();
        assert!(
            out.insert(key.clone(), (labels, points)).is_none(),
            "two series with the labels {key:?}"
        );
    }
    out
}

/// The one recording in `archive` as `recording metadata --json` lists it.
fn recording(archive: &Path) -> Value {
    let out = Command::new(bin())
        .args(["recording", "metadata", "--json", "-i"])
        .arg(archive)
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    let listing: Value = serde_json::from_slice(&out.stdout).unwrap();
    let recordings = listing["recordings"].as_array().unwrap();
    assert_eq!(recordings.len(), 1, "{listing}");
    recordings[0].clone()
}

/// This build's answers to `queries` on `archive`, in the golden files' shape.
fn ask(archive: &Path, queries: &[String]) -> BTreeMap<String, Value> {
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
    let mut answers = BTreeMap::new();
    for (i, q) in queries.iter().enumerate() {
        let r = &responses[&(i as u64 + 1)];
        let text = r
            .pointer("/result/content/0/text")
            .and_then(Value::as_str)
            .unwrap_or_else(|| panic!("{q}: no result: {r}"));
        let matrix: Value = serde_json::from_str(text).unwrap();
        let series: Vec<Value> = matrix["result"]
            .as_array()
            .unwrap()
            .iter()
            .map(|s| {
                let points: Vec<Value> = s["values"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|p| serde_json::json!([p[0], p[1]]))
                    .collect();
                serde_json::json!({"labels": s["metric"], "points": points})
            })
            .collect();
        answers.insert(q.clone(), Value::Array(series));
    }
    answers
}

/// The point of `points` within a microsecond of `t`. A release before
/// metriken-query 0.53.1 converted nanoseconds to seconds through `as f64`,
/// which rounds a time of 1.7e18 ns to a multiple of 256 ns, so its golden
/// times can differ from the correctly rounded ones by a fraction of a
/// microsecond, and a rounding to microseconds can land on the next one.
fn near<V>(points: &BTreeMap<Micros, V>, t: Micros) -> Option<&V> {
    points.range(t - 1..=t + 1).next().map(|(_, v)| v)
}

/// Every golden point is in `got` with the same value; `got` may add one
/// point a second before the golden series' first and one a second after its
/// last, and no others. For a pair whose rows are not whole seconds apart,
/// this allows no extra point.
fn assert_matches(fixture: &Fixture, archive: &str, query: &str, golden: &Value, got: &Value) {
    let (want, have) = (series(golden), series(got));
    assert_eq!(
        want.keys().collect::<Vec<_>>(),
        have.keys().collect::<Vec<_>>(),
        "{archive}: {query}: series"
    );
    let release = fixture.version;
    for (key, (_, want)) in &want {
        let (labels, have) = &have[key];
        // A 5.x recording keeps its `source` and `host` labels in 6.0, on
        // every series an aggregation has not reduced (those keep `sampler`).
        if labels.contains_key("sampler") {
            assert_eq!(
                labels.get("source").map(String::as_str),
                Some("rezolus"),
                "{archive}: {query}: {labels:?}"
            );
            assert_eq!(
                labels.get("host").map(String::as_str),
                Some(fixture.host),
                "{archive}: {query}: {labels:?}"
            );
        }
        assert!(
            want.len() >= fixture.min_points,
            "{archive}: {query}: {key:?}: golden has {} points",
            want.len()
        );
        if fixture.nonzero {
            assert!(
                want.values().any(|v| *v != 0.0),
                "{archive}: {query}: {key:?}: golden is all zero"
            );
        }
        let first = *want.keys().next().unwrap();
        let last = *want.keys().next_back().unwrap();
        for (t, w) in want {
            let h = near(have, *t)
                .unwrap_or_else(|| panic!("{archive}: {query}: {key:?}: no point at {t} us"));
            let scale = w.abs().max(h.abs()).max(1e-12);
            assert!(
                (w - h).abs() / scale <= 1e-9,
                "{archive}: {query}: {key:?} at {t} us: {release} {w}, now {h}"
            );
        }
        for t in have.keys().filter(|t| near(want, **t).is_none()) {
            assert!(
                *t + SECOND == first || *t == last + SECOND,
                "{archive}: {query}: {key:?}: extra point at {t} us"
            );
        }
    }
}

fn answers_as_its_release_did(fixture: &Fixture) {
    let golden: Value =
        serde_json::from_str(&std::fs::read_to_string(released().join(fixture.golden)).unwrap())
            .unwrap();
    assert_eq!(golden["written_by"], format!("rezolus {}", fixture.version));
    let rez = format!("{}.rez", fixture.stem);
    let dendro = format!("{}.dendro", fixture.stem);
    let tmp = tempfile::tempdir().unwrap();
    for name in [&rez, &dendro] {
        std::fs::copy(released().join(name), tmp.path().join(name)).unwrap();
    }

    let upgraded = tmp.path().join("upgraded.dendro");
    let out = Command::new(bin())
        .args(["recording", "upgrade"])
        .arg(tmp.path().join(&rez))
        .arg("-o")
        .arg(&upgraded)
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");

    // A `.dendro` from 5.x opens as it is.
    for (archive, path) in [(&rez, upgraded), (&dendro, tmp.path().join(&dendro))] {
        let r = recording(&path);
        assert_eq!(r["complete"], true, "{archive}: {r}");
        assert_eq!(r["labels"]["host"], fixture.host, "{archive}: {r}");
        assert_eq!(r["labels"]["source"], "rezolus", "{archive}: {r}");
        assert_eq!(r["metadata"]["version"], fixture.version, "{archive}: {r}");
        let systeminfo: Value =
            serde_json::from_str(r["metadata"]["systeminfo"].as_str().unwrap()).unwrap();
        assert_eq!(systeminfo["hostname"], fixture.host, "{archive}");
        assert!(
            r["metadata"]["descriptions"].as_str().unwrap().len() > 1000,
            "{archive}: descriptions"
        );

        let want = golden["archives"][archive.as_str()].as_object().unwrap();
        let mut queries: Vec<String> = want.keys().cloned().collect();
        let mut expected: Vec<String> = fixture.queries.iter().map(|q| q.to_string()).collect();
        queries.sort();
        expected.sort();
        assert_eq!(queries, expected, "{archive}: {}'s queries", fixture.golden);
        let got = ask(&path, &queries);
        for q in &queries {
            assert!(
                !want[q].as_array().unwrap().is_empty(),
                "{archive}: {q}: golden is empty"
            );
            assert_matches(fixture, archive, q, &want[q], &got[q]);
        }
    }
}

#[test]
fn a_released_recording_answers_as_its_release_did() {
    answers_as_its_release_did(&V5_29_2);
}

/// Histogram reads of archives a 5.x Linux agent wrote.
#[test]
fn a_released_linux_recording_answers_histogram_queries_as_its_release_did() {
    answers_as_its_release_did(&V5_33_2_LINUX);
}
