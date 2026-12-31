//! A recording's clock observations (`rez::clock`): what a seal writes, and
//! that `filter`, `combine` and `snapshot` keep them.

use super::test_support;
use rez::fixtures::{map, one_run_offsets, write_dendro_offsets, Finish, Recording, Source};

const S: u64 = 1_000_000_000;
const STEP_NS: i64 = 49_000_000_000;

fn stepped(t: u64) -> i64 {
    if t < 4 {
        0
    } else {
        STEP_NS
    }
}

const HOST: Recording<'static> = Recording {
    labels: &[("source", "rezolus"), ("host", "h1")],
    metadata: &[],
    cpus: 1,
    busy_ns: 250_000_000,
    counter: Some(("network_bytes", 1000)),
};

/// The observations of the archive's only recording, read as
/// `describe-recording` reads them.
fn observations(path: &std::path::Path) -> Vec<(u64, i64)> {
    let readers =
        rez::reader::RezReader::open_recordings(path, metriken_storage::BufferPool::new(16 << 20))
            .unwrap();
    assert_eq!(readers.len(), 1);
    let archive = dendro::archive::Archive::open(path).unwrap();
    rez::clock::observations(&archive, readers[0].1.sources()).unwrap()
}

/// The `clock_offsets` rows of each source of the archive, in catalog order.
fn catalog_rows(path: &std::path::Path) -> Vec<Vec<(i64, i64)>> {
    let archive = dendro::archive::Archive::open(path).unwrap();
    archive
        .read_sources()
        .unwrap()
        .iter()
        .map(|s| archive.read_clock_offsets(s.id).unwrap())
        .collect()
}

fn stepped_run(dir: &std::path::Path) -> std::path::PathBuf {
    let path = dir.join("run.dendro");
    // Ten rows a second apart from ANCHOR, every stream sealed every 3 rows.
    one_run_offsets(&path, &[(HOST, &stepped)], Some(3));
    path
}

/// One observation per seal batch, the newest sealed row's own
/// `(timestamp, wall_offset)`, then the last row's at finalize: the per-row
/// offset is the one staged with that row, the wall clock minus the row's
/// timestamp, and a step shows from the first seal after it.
#[test]
fn a_seal_records_its_newest_rows_offset() {
    let dir = tempfile::tempdir().unwrap();
    let path = stepped_run(dir.path());
    let at = |t: u64| rez::fixtures::ANCHOR + t * S;
    assert_eq!(
        observations(&path),
        vec![
            (at(2), 0),
            (at(5), STEP_NS),
            (at(8), STEP_NS),
            (at(9), STEP_NS)
        ]
    );
}

#[test]
fn filter_keeps_the_observations() {
    let dir = tempfile::tempdir().unwrap();
    let path = stepped_run(dir.path());
    let before = catalog_rows(&path);
    let out = dir.path().join("slim.dendro");
    let args = [
        "rezolus",
        "filter",
        path.to_str().unwrap(),
        "--samplers",
        "service",
        "-o",
        out.to_str().unwrap(),
    ];
    let code = test_support::host().run(test_support::parse(args.map(String::from)));
    assert_eq!(code, 0);
    assert_eq!(catalog_rows(&out), before);
    // In place too.
    let args = [
        "rezolus",
        "filter",
        path.to_str().unwrap(),
        "--samplers",
        "service",
    ];
    let code = test_support::host().run(test_support::parse(args.map(String::from)));
    assert_eq!(code, 0);
    assert_eq!(catalog_rows(&path), before);
}

#[test]
fn combine_keeps_the_observations() {
    let dir = tempfile::tempdir().unwrap();
    let path = stepped_run(dir.path());
    let other = dir.path().join("other.dendro");
    let h2 = Recording {
        labels: &[("source", "rezolus"), ("host", "h2")],
        ..HOST
    };
    one_run_offsets(&other, &[(h2, &|_| 0)], Some(3));
    let out = dir.path().join("both.dendro");
    super::combine::run_combine_for_test(&[path.clone(), other.clone()], &out).unwrap();
    let mut want = catalog_rows(&path);
    want.extend(catalog_rows(&other));
    assert_eq!(catalog_rows(&out), want);
}

#[test]
fn snapshot_keeps_the_observations() {
    let dir = tempfile::tempdir().unwrap();
    let path = stepped_run(dir.path());
    let out = dir.path().join("snap.dendro");
    super::snapshot_rez(&path, &out, "rezolus").unwrap();
    assert_eq!(catalog_rows(&out), catalog_rows(&path));
}

/// A snapshot of a recording still being written seals the rows its WAL
/// held; the offsets they carried are still read.
#[test]
fn a_snapshot_of_a_live_recording_keeps_its_wal_offsets() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("live.dendro");
    let rows = (0..6u64)
        .map(|t| {
            let ts = rez::fixtures::ANCHOR + t * S;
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
    assert_eq!(catalog_rows(&path), vec![vec![]], "nothing sealed yet");
    let live = observations(&path);
    assert_eq!(live.len(), 6);
    let out = dir.path().join("snap.dendro");
    super::snapshot_rez(&path, &out, "rezolus").unwrap();
    let copied = observations(&out);
    let largest = rez::clock::ClockOffsets::of(&copied).map(|c| c.largest.1);
    assert_eq!(largest, Some(STEP_NS), "{copied:?}");
}
