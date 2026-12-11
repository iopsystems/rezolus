//! The CLI keeps full-resolution statistics while exposing bounded display JSON.
use rez::fixtures::{gauge, map, snap, write_dendro, Finish, Source, ANCHOR};
use serde_json::Value;
use std::process::Command;

#[test]
fn cli_points_and_band_control_buckets_without_changing_statistics() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("load.dendro");
    let rows = (0..=600u64)
        .map(|t| {
            let ts = ANCHOR + t * 1_000_000_000;
            (
                snap(
                    ts,
                    vec![],
                    vec![gauge("load", "load", (t % 31) as i64, None)],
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
    let run = |extra: &[&str]| {
        let out = Command::new(env!("CARGO_BIN_EXE_rezolus"))
            .args(["mcp", "query"])
            .arg(&path)
            .arg("load")
            .args(extra)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap()
    };
    let default = run(&[]);
    let custom = run(&["--points", "7", "--band", "0,1"]);
    for (text, budget) in [(&default, 200), (&custom, 7)] {
        let json: Value = serde_json::from_str(text.lines().last().unwrap()).unwrap();
        assert_eq!(json["result"].as_array().unwrap().len(), 1);
        for series in json["result"].as_array().unwrap() {
            assert_eq!(series["decimated"], true);
            assert!(series["buckets"].as_array().unwrap().len() <= budget);
        }
    }
    let stats = run(&["--points", "10000"]);
    assert!(!stats.contains("\"decimated\""));
    assert!(default.starts_with(&stats));
    assert!(custom.starts_with(&stats));
    let above = run(&["--above", "10"]);
    assert_eq!(
        above,
        run(&["--above", "10", "--points", "7", "--band", "0,1"])
    );

    for extra in [
        ["--points", "0"],
        ["--points", "1.5"],
        ["--band", "0.8,0.2"],
        ["--band", "NaN,1"],
        ["--band", "0,1.1"],
    ] {
        let out = Command::new(env!("CARGO_BIN_EXE_rezolus"))
            .args(["mcp", "query"])
            .arg(&path)
            .arg("load")
            .args(extra)
            .output()
            .unwrap();
        assert!(!out.status.success(), "must refuse {extra:?}");
    }
}
