//! The server's `/api/v1/fidelity` and the WASM viewer's `fidelity` give
//! the same figures for the same archive and query.

use std::path::Path;

use rez::fixtures::{gauge, one_run_at, snap, write_dendro, Finish, Recording, Source, ANCHOR};

use super::combined_test::{uuids_of, view};
use super::routes::{fidelity_response, FidelityParams};

const SEC: u64 = 1_000_000_000;

/// A 1 s gauge with a hole, and a 60 s gauge beside it.
fn cadences(dir: &Path) -> std::path::PathBuf {
    let path = dir.join("cadences.dendro");
    let rows = (0..=600u64)
        .filter(|s| !(200..=204).contains(s))
        .map(|s| {
            let ts = ANCHOR + s * SEC;
            let mut g = vec![gauge("fast_g", "fast", s as i64, None)];
            if s % 60 == 0 {
                g.push(gauge("slow_g", "slow", 1, None));
            }
            (snap(ts, vec![], g), ts)
        })
        .collect();
    write_dendro(&path, &[Source::rezolus(rows)], None, Finish::Finalized);
    path
}

/// The server's answer and the WASM viewer's for one request, as JSON.
fn both(path: &Path, params: FidelityParams) -> (serde_json::Value, serde_json::Value) {
    let state = view(path, &[]);
    let server = serde_json::to_value(&fidelity_response(&state, &params).0).unwrap();
    let mut reg = viewer::WasmCaptureRegistry::new();
    reg.attach("baseline", std::fs::read(path).unwrap(), "run.dendro")
        .unwrap();
    let wasm = reg
        .fidelity(
            "baseline",
            &params.query,
            params.start,
            params.end,
            params.step,
            params.points.unwrap_or(0),
            params.rate_mode.as_deref().unwrap_or("grid"),
            params.scope.clone(),
            params.drawn_start,
            params.drawn_end,
        )
        .unwrap();
    (server, serde_json::from_str(&wasm).unwrap())
}

fn params(
    query: &str,
    end_s: u64,
    points: Option<usize>,
    scope: Option<String>,
) -> FidelityParams {
    let t0 = ANCHOR as f64 / 1e9;
    FidelityParams {
        query: query.to_string(),
        start: t0,
        end: t0 + end_s as f64,
        step: 1.0,
        points,
        scope,
        ..FidelityParams::default()
    }
}

#[test]
fn both_viewers_give_the_same_fidelity() {
    let dir = tempfile::tempdir().unwrap();
    let path = cadences(dir.path());
    for (query, points) in [
        ("fast_g", None),
        ("fast_g", Some(75)),
        ("slow_g", None),
        ("fast_g / slow_g", Some(300)),
    ] {
        let (server, wasm) = both(&path, params(query, 600, points, None));
        assert_eq!(server["status"], "success", "{query}: {server}");
        assert_eq!(wasm, server, "{query} {points:?}");
    }
    // The figures themselves, so equal answers are not equally empty.
    let reasons = |v: &serde_json::Value| -> Vec<String> {
        v["data"]["degraded"]
            .as_array()
            .unwrap()
            .iter()
            .map(|d| d["reason"].as_str().unwrap().to_string())
            .collect()
    };
    let (server, _) = both(&path, params("fast_g", 600, None, None));
    assert_eq!(reasons(&server), ["gaps"]);
    assert_eq!(server["data"]["verdict"], "degraded");
    // The engine evaluates the ratio at the slow gauge's rows, a minute
    // apart, so it is not coarse, and the fast one's 6 s hole is listed but
    // does not show.
    let (server, _) = both(&path, params("fast_g / slow_g", 600, None, None));
    assert_eq!(reasons(&server), Vec::<String>::new());
    assert_eq!(server["data"]["verdict"], "faithful");
    assert_eq!(server["data"]["evaluated_at"], "slow_g");
    assert_eq!(server["data"]["plotted_step"], 60.0);
    assert_eq!(server["data"]["metrics"][1]["gaps"][0]["interval"], 6.0);
}

#[test]
fn both_viewers_read_a_zoom_raw_mode_and_absent_names_alike() {
    let dir = tempfile::tempdir().unwrap();
    let path = cadences(dir.path());
    let t0 = ANCHOR as f64 / 1e9;
    // A zoomed display chart: 120 s of a chart drawn over 600 s in 60
    // buckets, so a point is still 10 s.
    let zoomed = FidelityParams {
        start: t0 + 100.0,
        end: t0 + 220.0,
        drawn_start: Some(t0),
        drawn_end: Some(t0 + 600.0),
        ..params("fast_g", 600, Some(60), None)
    };
    // Raw mode, and an absent name beside a measured one.
    let raw = FidelityParams {
        rate_mode: Some("raw".into()),
        ..params("slow_g", 600, None, None)
    };
    let absent = params("fast_g or gone", 600, None, None);
    for p in [zoomed, raw, absent] {
        let what = format!("{} {:?} {:?}", p.query, p.rate_mode, p.drawn_start);
        let (server, wasm) = both(&path, p);
        assert_eq!(server["status"], "success", "{what}: {server}");
        assert_eq!(wasm, server, "{what}");
        match server["data"]["metrics"][0]["metric"].as_str().unwrap() {
            "fast_g" if what.contains("Some(") => {
                assert_eq!(server["data"]["plotted_step"], 10.0, "{server}");
                assert_eq!(server["data"]["statistic"], "median");
            }
            "slow_g" => {
                assert_eq!(server["data"]["plotted_step"], 60.0, "{server}");
                assert_eq!(server["data"]["verdict"], "faithful");
            }
            _ => assert_eq!(server["data"]["absent"][0], "gone", "{server}"),
        }
    }
}

/// Two hosts of one run over ten minutes, `h1` read every second and `h2`
/// every 5 s.
fn two_cadences(dir: &Path) -> std::path::PathBuf {
    let path = dir.join("run.dendro");
    let recording = |host| Recording {
        labels: if host == "h1" {
            &[("source", "rezolus"), ("host", "h1")]
        } else {
            &[("source", "rezolus"), ("host", "h2")]
        },
        metadata: &[("source", "rezolus")],
        cpus: 1,
        busy_ns: 250_000_000,
        counter: None,
    };
    let every_second: Vec<u64> = (0..=600).collect();
    let every_five: Vec<u64> = (0..=600).step_by(5).collect();
    one_run_at(
        &path,
        &[
            (recording("h1"), &every_second),
            (recording("h2"), &every_five),
        ],
    );
    path
}

#[test]
fn both_viewers_give_the_same_fidelity_for_a_combined_archive() {
    let dir = tempfile::tempdir().unwrap();
    let path = two_cadences(dir.path());
    let median = |v: &serde_json::Value| v["data"]["metrics"][0]["median_interval"].as_f64();
    let mut medians = Vec::new();
    for host in ["h1", "h2"] {
        let scope = Some(uuids_of(&path, "host", host).join(","));
        let (server, wasm) = both(
            &path,
            params("sum(irate(cpu_usage[5m]))", 600, None, scope.clone()),
        );
        assert_eq!(server["status"], "success", "{host}: {server}");
        assert_eq!(server["data"]["metrics"][0]["metric"], "cpu_usage");
        assert_eq!(wasm, server, "{host}");
        medians.push(median(&server));
    }
    // Each scope reads its own host's cadence: a lost scope reads both.
    assert_eq!(medians, [Some(1.0), Some(5.0)]);
    // Without a scope the instants of both hosts are joined.
    let (server, wasm) = both(&path, params("sum(irate(cpu_usage[5m]))", 600, None, None));
    assert_eq!(wasm, server);
    assert_eq!(median(&server), Some(1.0));
}

#[test]
fn both_viewers_report_a_query_error_alike() {
    let dir = tempfile::tempdir().unwrap();
    let path = cadences(dir.path());
    let (server, wasm) = both(&path, params("sum(", 600, None, None));
    assert_eq!(server["status"], "error");
    assert_eq!(server["errorType"], "bad_data");
    assert_eq!(wasm, server);
}

#[test]
fn both_viewers_refuse_a_step_that_is_not_a_positive_number() {
    let dir = tempfile::tempdir().unwrap();
    let path = cadences(dir.path());
    for step in [0.0, f64::NAN, -1.0] {
        let mut p = params("fast_g", 600, Some(75), None);
        p.step = step;
        let (server, wasm) = both(&path, p);
        assert_eq!(server["status"], "error", "{step}: {server}");
        assert_eq!(server["errorType"], "bad_data", "{step}");
        assert_eq!(wasm, server, "{step}");
    }
}
