//! `describe-recording`'s clock section: shown for a recording whose clock
//! was stepped after its producer started, absent otherwise.

use super::*;
use rez::fixtures::{map, one_run_offsets, write_dendro_offsets, Finish, Recording, Source};

const STEP_NS: i64 = 49_000_000_000;

fn host(name: &'static str) -> Recording<'static> {
    let labels: &'static [(&'static str, &'static str)] = match name {
        "h1" => &[("source", "rezolus"), ("host", "h1")],
        _ => &[("source", "rezolus"), ("host", "h2")],
    };
    Recording {
        labels,
        metadata: &[],
        cpus: 1,
        busy_ns: 250_000_000,
        counter: None,
    }
}

/// Zero until tick 4, then the wall clock is 49 s ahead of the timeline: a
/// time daemon stepped it forward while the agent ran.
fn stepped(t: u64) -> i64 {
    if t < 4 {
        0
    } else {
        STEP_NS
    }
}

/// What a host whose clock was right when the agent started shows: the gap
/// between the two clock reads, here the largest the committed recordings
/// show.
fn steady(t: u64) -> i64 {
    if t.is_multiple_of(2) {
        840
    } else {
        -23_500
    }
}

fn describe(path: &std::path::Path, selector: &[&str]) -> String {
    let sel = RecordingSelector::parse(
        "--recording",
        selector.iter().map(|s| s.to_string()).collect::<Vec<_>>(),
    )
    .unwrap();
    describe_recording_output(path, &sel, SelectorSyntax::Flag("--recording")).unwrap()
}

#[test]
fn a_stepped_recording_is_warned_about() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("run.dendro");
    // Sealed every 3 rows: observations at ticks 2, 5, 8 and the final 9.
    one_run_offsets(&path, &[(host("h1"), &stepped)], Some(3));
    let out = describe(&path, &[]);
    assert!(
        out.contains("\n\nClock\n=====\n- row timestamps are up to 49.000 s behind"),
        "{out}"
    );
    assert!(
        out.contains("the offset (wall clock minus row timestamp) was +49.000 s"),
        "{out}"
    );
}

#[test]
fn a_steady_recording_says_nothing_of_its_clock() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("run.dendro");
    one_run_offsets(&path, &[(host("h1"), &steady)], Some(3));
    // The observations are there, and below the threshold.
    let opened = open_selected_labeled(
        &path,
        &RecordingSelector::default(),
        SelectorSyntax::Flag("--recording"),
        true,
    )
    .unwrap();
    let offsets = rez::clock::offsets(
        &dendro::archive::Archive::open(&path).unwrap(),
        &opened.clock[0].sources,
    )
    .unwrap()
    .unwrap();
    assert!(offsets.observations > 1, "{offsets:?}");
    let out = describe(&path, &[]);
    assert!(!out.contains("Clock"), "{out}");
}

/// A combined read names the stepped recording, and only it.
#[test]
fn a_combined_read_names_the_stepped_recording() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("run.dendro");
    one_run_offsets(
        &path,
        &[(host("h1"), &steady), (host("h2"), &stepped)],
        Some(3),
    );
    let out = describe(&path, &[]);
    let section = &out[out.find("\n\nClock\n").expect("a clock section")..];
    assert!(
        section.contains("- [host=h2, source=rezolus] row timestamps are up to 49.000 s"),
        "{section}"
    );
    assert!(!section.contains("host=h1"), "{section}");

    // Selected, each recording answers for itself.
    assert!(describe(&path, &["host=h2"]).contains("\n\nClock\n"));
    assert!(!describe(&path, &["host=h1"]).contains("Clock"));
}

/// Before its first seal a recording's offsets are only on its WAL rows, and
/// they are read there.
#[test]
fn a_recording_still_being_written_is_read_from_its_wal() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("live.dendro");
    let rows = (0..6u64)
        .map(|t| {
            let ts = rez::fixtures::ANCHOR + t * 1_000_000_000;
            let snap = rez::fixtures::snap(
                ts,
                vec![rez::fixtures::counter("cpu_cycles", "cpu", t * 1000, None)],
                vec![],
            );
            (snap, ts)
        })
        .collect();
    let source = Source {
        labels: map(&[("source", "rezolus")]),
        metadata: Default::default(),
        rows,
    };
    write_dendro_offsets(&path, &[source], None, Finish::Live, &|_, t| {
        stepped(t as u64)
    });
    let archive = dendro::archive::Archive::open(&path).unwrap();
    let id = archive.read_sources().unwrap()[0].id;
    assert!(
        archive.read_clock_offsets(id).unwrap().is_empty(),
        "nothing sealed yet"
    );
    let out = describe(&path, &[]);
    assert!(
        out.contains("\n\nClock\n=====\n- row timestamps are up to 49.000 s behind"),
        "{out}"
    );
}
