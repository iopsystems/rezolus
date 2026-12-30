//! Sampler health in `describe-recording` and `describe-metrics`, read from
//! a recording's `sampler_status`.

use super::*;
use rez::fixtures::{one_run, Recording};

/// `cpu_usage` (the sampler of the fixture's `cpu_usage` and `cpu_cores`)
/// PMU-limited, and `service` (the sampler of its `network_bytes`) healthy,
/// with an `error` that tries to forge a line of its own.
const STATUS: &str = r#"[
    {"name":"cpu_usage","state":"pmu_limited","cpus":1,"of":2,"health":"degraded"},
    {"name":"service","state":"active","health":"healthy"},
    {"name":"syscall","state":"failed","error":"load failed\n- scheduler: failed: \u001b[2Kforged"}
]"#;

fn host(
    name: &'static str,
    metadata: &'static [(&'static str, &'static str)],
) -> Recording<'static> {
    let labels: &'static [(&'static str, &'static str)] = match name {
        "h1" => &[("source", "rezolus"), ("host", "h1")],
        _ => &[("source", "rezolus"), ("host", "h2")],
    };
    Recording {
        labels,
        metadata,
        cpus: 1,
        busy_ns: 250_000_000,
        counter: Some(("network_bytes", 1000)),
    }
}

fn archive(dir: &std::path::Path, recordings: &[Recording<'_>]) -> std::path::PathBuf {
    let path = dir.join("run.dendro");
    one_run(&path, recordings);
    path
}

fn describe(path: &std::path::Path) -> String {
    describe_recording_output(
        path,
        &RecordingSelector::default(),
        SelectorSyntax::Flag("--recording"),
    )
    .unwrap()
}

fn metrics(path: &std::path::Path) -> String {
    let opened = open_selected_labeled(
        path,
        &RecordingSelector::default(),
        SelectorSyntax::Flag("--recording"),
        true,
    )
    .unwrap();
    describe_metrics::format_metrics_description(
        opened.reader.as_ref(),
        &opened.errata,
        &opened.health,
        !opened.combined.is_empty(),
    )
}

/// The block `describe-metrics` prints for `name`.
fn block<'a>(m: &'a str, name: &str) -> &'a str {
    let at = m
        .find(&format!("• {name}\n"))
        .unwrap_or_else(|| panic!("{name} listed:\n{m}"));
    &m[at..m[at..].find("\n\n").map(|e| at + e).unwrap()]
}

#[test]
fn a_metric_of_an_unhealthy_sampler_is_marked_and_another_is_not() {
    let dir = tempfile::tempdir().unwrap();
    let path = archive(
        dir.path(),
        &[host(
            "h1",
            &[("source", "rezolus"), ("sampler_status", STATUS)],
        )],
    );
    let m = metrics(&path);
    for name in ["cpu_usage", "cpu_cores"] {
        assert!(
            block(&m, name).contains(
                "  Sampler health: cpu_usage pmu_limited (degraded) when the recorder \
                 connected; its values may be unmeasured or stale"
            ),
            "{m}"
        );
    }
    assert!(
        !block(&m, "network_bytes").contains("Sampler health"),
        "{m}"
    );

    let out = describe(&path);
    assert!(
        out.contains("- cpu_usage: pmu_limited (degraded): running on 1 of 2 CPUs"),
        "{out}"
    );
    assert!(!out.contains("- service"), "{out}");
}

/// An agent's `error` text with a newline and an escape character is
/// printed on its sampler's line, so it cannot forge another sampler's.
#[test]
fn control_characters_in_a_reason_do_not_start_a_line() {
    let dir = tempfile::tempdir().unwrap();
    let path = archive(
        dir.path(),
        &[host(
            "h1",
            &[("source", "rezolus"), ("sampler_status", STATUS)],
        )],
    );
    let out = describe(&path);
    assert!(
        out.contains("- syscall: failed: load failed - scheduler: failed:  [2Kforged"),
        "{out}"
    );
    assert!(!out.contains("\n- scheduler"), "{out}");
    assert!(!out.contains('\u{1b}'), "{out}");
}

#[test]
fn a_recording_without_a_sampler_status_says_nothing_of_health() {
    let dir = tempfile::tempdir().unwrap();
    let path = archive(dir.path(), &[host("h1", &[("source", "rezolus")])]);
    let out = describe(&path);
    assert!(!out.contains("Sampler Health"), "{out}");
    assert!(!out.contains("healthy"), "{out}");
    assert!(!metrics(&path).contains("Sampler health"));
}

/// A combined read names the recording each health line and mark is of, and
/// the recordings that carry no sampler status.
#[test]
fn a_combined_read_names_each_recordings_health() {
    let dir = tempfile::tempdir().unwrap();
    let path = archive(
        dir.path(),
        &[
            host("h1", &[("source", "rezolus"), ("sampler_status", STATUS)]),
            host("h2", &[("source", "rezolus")]),
        ],
    );
    let out = describe(&path);
    assert!(out.contains("holds 2 recordings of one run"), "{out}");
    assert!(out.contains("\n\nSampler Health\n"), "{out}");
    assert!(
        out.contains("- [host=h1, source=rezolus] cpu_usage: pmu_limited (degraded)"),
        "{out}"
    );
    assert!(
        out.contains(
            "- no sampler status in these recordings, so nothing is said of their health: \
             [host=h2, source=rezolus]"
        ),
        "{out}"
    );

    let m = metrics(&path);
    let cpu = block(&m, "cpu_usage");
    assert!(
        cpu.contains("  Sampler health [host=h1, source=rezolus]: cpu_usage pmu_limited"),
        "{cpu}"
    );
    assert!(!cpu.contains("host=h2"), "{cpu}");
}

/// A histogram of an unhealthy sampler is marked as a counter is.
#[test]
fn a_histogram_of_an_unhealthy_sampler_is_marked() {
    use rez::fixtures::{map, snap_histogram, write_dendro, Finish, Source, ANCHOR};
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("hist.dendro");
    let rows = (0..3u64)
        .map(|i| {
            let ts = ANCHOR + i * 1_000_000_000;
            (snap_histogram(ts, "syscall_latency", "syscall", 100), ts)
        })
        .collect();
    let source = Source {
        labels: map(&[("source", "rezolus")]),
        metadata: map(&[("source", "rezolus"), ("sampler_status", STATUS)]),
        rows,
    };
    write_dendro(&path, &[source], None, Finish::Finalized);
    let m = metrics(&path);
    assert!(
        block(&m, "syscall_latency").contains("  Sampler health: syscall failed when the recorder"),
        "{m}"
    );
}

/// Two recordings with identical labels, one with a sampler status and one
/// without, are told apart by their positions in the archive.
#[test]
fn recordings_with_identical_labels_are_named_by_position() {
    let dir = tempfile::tempdir().unwrap();
    let path = archive(
        dir.path(),
        &[
            host("h1", &[("source", "rezolus")]),
            host("h1", &[("source", "rezolus"), ("sampler_status", STATUS)]),
        ],
    );
    let out = describe(&path);
    assert!(
        out.contains("- [host=h1, source=rezolus (position 1)] cpu_usage: pmu_limited"),
        "{out}"
    );
    assert!(
        out.contains(
            "- no sampler status in these recordings, so nothing is said of their health: \
             [host=h1, source=rezolus (position 0)]"
        ),
        "{out}"
    );
    let m = metrics(&path);
    assert!(
        m.contains("Sampler health [host=h1, source=rezolus (position 1)]: cpu_usage pmu_limited"),
        "{m}"
    );
}
