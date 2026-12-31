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
        out.contains("\n\nClock\n=====\n- row timestamps and the host's wall clock disagree by up to 49.000 s"),
        "{out}"
    );
    assert!(
        out.contains("was +49.000 s at the newest observation"),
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
        section.contains("- [host=h2, source=rezolus] row timestamps and the host's wall clock disagree by up to 49.000 s"),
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
        out.contains("\n\nClock\n=====\n- row timestamps and the host's wall clock disagree by up to 49.000 s"),
        "{out}"
    );
}

/// `ANCHOR + t` seconds, as the warning prints a time.
fn at(t: u64) -> String {
    chrono::DateTime::from_timestamp_nanos((rez::fixtures::ANCHOR + t * 1_000_000_000) as i64)
        .to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

/// A live recording of `ticks` rows, each stream sealed every 3 rows (after
/// ticks 2, 5, ...), stepped +49 s at tick 4.
fn live_stepped(path: &std::path::Path, ticks: u64) {
    let rows = (0..ticks)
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
    write_dendro_offsets(path, &[source], Some(3), Finish::Live, &|_, t| {
        stepped(t as u64)
    });
}

/// The step in the middle of the recording: the warning names the first
/// observation past the threshold and says the rows before the step are off
/// too.
#[test]
fn a_step_in_the_middle_says_the_rows_before_it_are_off_too() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("run.dendro");
    one_run_offsets(&path, &[(host("h1"), &stepped)], Some(3));
    let out = describe(&path, &[]);
    assert!(
        out.contains(&format!(
            "the offset (wall clock minus row timestamp) reached 100 ms by {}, and was \
             +49.000 s at the newest observation, {} (4 observations)",
            at(5),
            at(9)
        )),
        "{out}"
    );
    assert!(
        out.contains(
            "add the offset after the last step to every row of that producer process, \
             including rows before the step"
        ),
        "{out}"
    );
}

/// Sealed once before the step, which is only on WAL rows: the WAL is read
/// although the catalog has an observation.
#[test]
fn a_step_after_a_seal_is_read_from_the_wal() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("live.dendro");
    live_stepped(&path, 5);
    let archive = dendro::archive::Archive::open(&path).unwrap();
    let id = archive.read_sources().unwrap()[0].id;
    assert_eq!(
        archive.read_clock_offsets(id).unwrap(),
        vec![((rez::fixtures::ANCHOR + 2_000_000_000) as i64, 0)],
        "one seal, before the step"
    );
    let out = describe(&path, &[]);
    assert!(
        out.contains(&format!("reached 100 ms by {}", at(4))),
        "{out}"
    );
}

/// The same, then snapshotted: the copy seals the tail without an
/// observation, and the segment is read although the catalog has one.
#[test]
fn a_step_after_a_seal_survives_a_snapshot_of_the_live_tail() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("live.dendro");
    live_stepped(&path, 5);
    let out = dir.path().join("snap.dendro");
    crate::parquet_tools::snapshot_rez(&path, &out, "rezolus").unwrap();
    let archive = dendro::archive::Archive::open(&out).unwrap();
    let id = archive.read_sources().unwrap()[0].id;
    assert!(
        archive
            .read_clock_offsets(id)
            .unwrap()
            .iter()
            .all(|(_, o)| *o == 0),
        "the step is only in the copied tail's segment"
    );
    let text = describe(&out, &[]);
    assert!(
        text.contains(&format!("reached 100 ms by {}", at(4))),
        "{text}"
    );
}

/// A source at the reader's catalog position with another uuid is not the
/// reader's: its offsets are not read.
#[test]
fn a_source_with_another_uuid_is_skipped() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("run.dendro");
    one_run_offsets(&path, &[(host("h1"), &stepped)], Some(3));
    let opened = open_selected_labeled(
        &path,
        &RecordingSelector::default(),
        SelectorSyntax::Flag("--recording"),
        true,
    )
    .unwrap();
    let archive = dendro::archive::Archive::open(&path).unwrap();
    let mut sources = opened.clock[0].sources.clone();
    assert!(sources[0].uuid.is_some());
    assert!(!rez::clock::observations(&archive, &sources)
        .unwrap()
        .is_empty());
    sources[0].uuid = Some("00000000-0000-4000-8000-000000000000".into());
    assert_eq!(
        rez::clock::observations(&archive, &sources).unwrap(),
        vec![]
    );
}

/// A ranged hindsight dump keeps every observation, also those after its
/// last row, and the warning says so.
#[test]
fn a_ranged_dump_says_an_observation_is_after_its_last_row() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("buffer.dendro");
    one_run_offsets(&path, &[(host("h1"), &stepped)], Some(3));
    let out = dir.path().join("dump.dendro");
    let end = std::time::UNIX_EPOCH
        + std::time::Duration::from_nanos(rez::fixtures::ANCHOR + 2_000_000_000);
    crate::hindsight::buffer::dump(
        &path,
        &out,
        &crate::hindsight::state::TimeRange::new(None, Some(end)),
    )
    .unwrap();
    let text = describe(&out, &[]);
    assert!(
        text.contains(&format!(
            "reached 100 ms by {} (observed after this recording's last row)",
            at(5)
        )),
        "{text}"
    );
}

/// Two streams end in the copied tail at different ticks, and only the one
/// that ends last holds the step: that one is decoded.
#[test]
fn the_tail_segment_that_ends_last_is_read() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("live.dendro");
    let rows = (0..5u64)
        .map(|t| {
            let ts = rez::fixtures::ANCHOR + t * 1_000_000_000;
            let mut counters = vec![rez::fixtures::counter("cpu_cycles", "cpu", t * 1000, None)];
            if t < 4 {
                counters.push(rez::fixtures::counter("mem_faults", "mem", t * 1000, None));
            }
            (rez::fixtures::snap(ts, counters, vec![]), ts)
        })
        .collect();
    let source = Source {
        labels: map(&[("source", "rezolus")]),
        metadata: Default::default(),
        rows,
    };
    write_dendro_offsets(&path, &[source], Some(3), Finish::Live, &|_, t| {
        stepped(t as u64)
    });
    let out = dir.path().join("snap.dendro");
    crate::parquet_tools::snapshot_rez(&path, &out, "rezolus").unwrap();
    let archive = dendro::archive::Archive::open(&out).unwrap();
    let id = archive.read_sources().unwrap()[0].id;
    let ends: std::collections::BTreeSet<i64> = archive
        .all_streams(id)
        .unwrap()
        .iter()
        .filter_map(|s| Some(archive.read_segment_meta(id, s).unwrap().last()?.1.last_ts))
        .collect();
    assert_eq!(ends.len(), 2, "the two tails end at different ticks");
    let text = describe(&out, &[]);
    assert!(
        text.contains(&format!("reached 100 ms by {}", at(4))),
        "{text}"
    );
}

/// Rows written after the reader opened are in the span, so the newest row is
/// not said to be after the last one.
#[test]
fn a_row_written_after_the_reader_opened_is_inside_the_span() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("live.dendro");
    live_stepped(&path, 5);
    let opened = open_selected_labeled(
        &path,
        &RecordingSelector::default(),
        SelectorSyntax::Flag("--recording"),
        true,
    )
    .unwrap();
    let mut sources = opened.clock[0].sources.clone();
    let (first, last) = sources[0].span_ns.unwrap();
    // The reader as it was before the newest row.
    sources[0].span_ns = Some((first, last - 1_000_000_000));
    let archive = dendro::archive::Archive::open(&path).unwrap();
    let offsets = rez::clock::offsets(&archive, &sources).unwrap().unwrap();
    assert_eq!(offsets.span, Some((first, last)));
    assert!(!offsets.warning().unwrap().contains("(observed after"));
}

/// An archive that cannot be opened gets a line saying so.
#[test]
fn unreadable_offsets_are_reported() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("live.dendro");
    live_stepped(&path, 5);
    let opened = open_selected_labeled(
        &path,
        &RecordingSelector::default(),
        SelectorSyntax::Flag("--recording"),
        true,
    )
    .unwrap();
    let text = clock::format_clock(&dir.path().join("gone.dendro"), &opened.clock, false);
    assert!(
        text.contains("- clock offsets could not be read: "),
        "{text}"
    );
}
