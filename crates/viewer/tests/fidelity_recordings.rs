//! `dashboard::fidelity` over the committed recordings, for every plot of
//! every built-in section, at what a dashboard draws on opening one: the
//! whole recording at its interval, a 200-point budget. The counts of
//! degraded charts and their reasons are pinned, so a change in a rule that
//! marks real charts (an idle histogram read as coarse, a missed second as
//! a gap) shows here.

use std::collections::BTreeMap;

use serde_json::Value;

/// Every plot's query and scope in a section's JSON.
fn plots(v: &Value, out: &mut Vec<(String, Option<String>)>) {
    match v {
        Value::Object(map) => {
            if let Some(Value::String(q)) = map.get("promql_query") {
                let scope = map.get("scope").and_then(Value::as_array).map(|uuids| {
                    uuids
                        .iter()
                        .filter_map(Value::as_str)
                        .collect::<Vec<_>>()
                        .join(",")
                });
                out.push((q.clone(), scope));
            }
            map.values().for_each(|v| plots(v, out));
        }
        Value::Array(items) => items.iter().for_each(|v| plots(v, out)),
        _ => {}
    }
}

/// Charts with data, charts degraded, and charts per reason.
#[derive(Debug, Default, PartialEq)]
struct Tally {
    charts: usize,
    degraded: usize,
    reasons: BTreeMap<String, usize>,
    /// Each selector read slower than every 2 s, with its median interval,
    /// and each gap that degrades a chart.
    notes: std::collections::BTreeSet<String>,
}

fn tally(path: &str) -> Tally {
    let file = format!("{}/../../{path}", env!("CARGO_MANIFEST_DIR"));
    let viewer = viewer::Viewer::new(std::fs::read(&file).unwrap(), path).unwrap();
    let info: Value = serde_json::from_str(&viewer.info()).unwrap();
    let (start, end) = (
        info["minTime"].as_f64().unwrap(),
        info["maxTime"].as_f64().unwrap(),
    );
    let step = info["interval"].as_f64().unwrap();
    let sections: Value = serde_json::from_str(&viewer.get_sections()).unwrap();
    let mut queries = Vec::new();
    for s in sections.as_array().unwrap() {
        let route = s["route"].as_str().unwrap().trim_start_matches('/');
        if let Some(body) = viewer.get_section(route) {
            plots(&serde_json::from_str(&body).unwrap(), &mut queries);
        }
    }
    let mut t = Tally::default();
    for (query, scope) in queries {
        let answer: Value = serde_json::from_str(
            &viewer.fidelity(&query, start, end, step, 200, "grid", scope, None, None),
        )
        .unwrap();
        let data = &answer["data"];
        let measured = data["metrics"]
            .as_array()
            .is_some_and(|m| m.iter().any(|m| m["samples"].as_u64() > Some(0)));
        if !measured {
            continue;
        }
        t.charts += 1;
        for m in data["metrics"].as_array().unwrap() {
            if m["median_interval"].as_f64().is_some_and(|i| i > 2.0) {
                t.notes
                    .insert(format!("{} every {}s", m["selector"], m["median_interval"]));
            }
        }
        if degraded_gaps(data) {
            let m = &data["metrics"][0];
            t.notes.insert(format!("{} gaps {}", m["kind"], m["gaps"]));
        }
        let degraded = data["degraded"].as_array().unwrap();
        if !degraded.is_empty() {
            t.degraded += 1;
        }
        if data["verdict"] == "unknown" {
            *t.reasons.entry("unknown".to_string()).or_default() += 1;
            t.notes.insert(format!("unknown {}", data["unknown"]));
        }
        let mut reasons: Vec<&str> = degraded
            .iter()
            .map(|d| d["reason"].as_str().unwrap())
            .collect();
        reasons.dedup();
        for r in reasons {
            *t.reasons.entry(r.to_string()).or_default() += 1;
        }
    }
    t
}

fn degraded_gaps(data: &Value) -> bool {
    data["degraded"]
        .as_array()
        .unwrap()
        .iter()
        .any(|d| d["reason"] == "gaps")
}

/// Prints the table for every committed recording with dashboard data:
/// `cargo test -p viewer --test fidelity_recordings -- --ignored --nocapture`.
#[test]
#[ignore]
fn every_committed_recording() {
    for path in [
        "tests/fixtures/released/v5.29.2.dendro",
        "tests/fixtures/released/v5.33.2-linux.dendro",
        "site/viewer/data/AB_base_pin.dendro",
        "site/viewer/data/AB_base.dendro",
        "site/viewer/data/AB_level_pin.dendro",
        "site/viewer/data/AB_level.dendro",
        "site/viewer/data/c16.dendro",
        "site/viewer/data/c24.dendro",
        "site/viewer/data/cachecannon.dendro",
        "site/viewer/data/demo.dendro",
        "site/viewer/data/sglang_gemma3.dendro",
        "site/viewer/data/vllm_gemma3.dendro",
        "site/viewer/data/vllm.dendro",
        "site/viewer/data/disagg/disagg-sglang.dendro",
        "site/viewer/data/disagg/sglang-nixl-16c.dendro",
    ] {
        let begin = std::time::Instant::now();
        let t = tally(path);
        println!(
            "{path}: charts={} degraded={} {:?} ({:.1?})",
            t.charts,
            t.degraded,
            t.reasons,
            begin.elapsed()
        );
        for n in &t.notes {
            println!("    {n}");
        }
    }
}

/// The histograms of this recording observe nothing at most rows: read
/// from the rows with observations (`histogram_count`), six charts were
/// coarse, gapped or jittery.
#[test]
fn idle_histograms_are_not_degraded() {
    let t = tally("tests/fixtures/released/v5.33.2-linux.dendro");
    assert_eq!((t.charts, t.degraded), (49, 0), "{t:?}");
}

/// This recording misses one second here and there: a gap of two
/// intervals, which a chart drawing 200 points over five minutes cannot
/// show. With every gap degrading a chart, 195 of them were marked.
#[test]
fn a_missed_second_does_not_degrade_a_chart_that_cannot_show_it() {
    let t = tally("site/viewer/data/AB_base.dendro");
    assert_eq!((t.charts, t.degraded), (225, 0), "{t:?}");
}

/// Every sampler of this recording missed the same four seconds: each
/// chart has a gap it can show.
#[test]
fn a_hole_in_every_sampler_degrades_every_chart() {
    let t = tally("site/viewer/data/disagg/disagg-sglang.dendro");
    assert_eq!((t.charts, t.degraded), (245, 245), "{t:?}");
    assert_eq!(t.reasons, BTreeMap::from([("gaps".to_string(), 245)]));
}
