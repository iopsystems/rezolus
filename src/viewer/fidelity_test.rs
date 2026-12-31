//! The server's `/api/v1/fidelity` and the WASM viewer's `fidelity` give
//! the same figures for the same archive and query.

use std::path::Path;

use rez::fixtures::{gauge, snap, write_dendro, Finish, Source, ANCHOR, TICKS};

use super::combined_test::{two_hosts, uuids_of, view};
use super::routes::{fidelity_response, RangeQueryParams};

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
fn both(path: &Path, params: RangeQueryParams) -> (serde_json::Value, serde_json::Value) {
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
        )
        .unwrap();
    (server, serde_json::from_str(&wasm).unwrap())
}

fn params(
    query: &str,
    end_s: u64,
    points: Option<usize>,
    scope: Option<String>,
) -> RangeQueryParams {
    let t0 = ANCHOR as f64 / 1e9;
    RangeQueryParams {
        query: query.to_string(),
        start: t0,
        end: t0 + end_s as f64,
        step: 1.0,
        points,
        scope,
        ..RangeQueryParams::default()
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
    let (server, _) = both(&path, params("fast_g / slow_g", 600, None, None));
    let reasons: Vec<&str> = server["data"]["degraded"]
        .as_array()
        .unwrap()
        .iter()
        .map(|d| d["reason"].as_str().unwrap())
        .collect();
    assert_eq!(reasons, ["coarse", "gaps"]);
    assert_eq!(server["data"]["evaluated_at"], "slow_g");
}

#[test]
fn both_viewers_give_the_same_fidelity_for_a_combined_archive() {
    let dir = tempfile::tempdir().unwrap();
    let path = two_hosts(dir.path());
    let h2 = uuids_of(&path, "host", "h2").join(",");
    for scope in [None, Some(h2)] {
        let (server, wasm) = both(
            &path,
            params("sum(irate(cpu_usage[5m]))", TICKS, None, scope.clone()),
        );
        assert_eq!(server["status"], "success", "{scope:?}: {server}");
        assert_eq!(server["data"]["metrics"][0]["metric"], "cpu_usage");
        assert_eq!(wasm, server, "{scope:?}");
    }
}
