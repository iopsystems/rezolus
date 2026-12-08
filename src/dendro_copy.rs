//! Copies of a dendro archive: a snapshot of a live one, a hindsight dump,
//! and the `recording` tools that rewrite one.
//!
//! dendro's `copy_sources_into_as_copies` copies sealed segments as they are, the
//! clock offsets and caller rows, and encodes each stream's live WAL tail
//! into a final segment, all in one read snapshot of the source. The tail is
//! encoded with metriken-storage's `Encoder`, built from each source's
//! stream list, since a copy runs outside the writer that knows which
//! streams are long. The encoder is built inside the snapshot the copy
//! reads, so a long stream a live writer adds meanwhile is either in both or
//! in neither. The copy is therefore fully sealed.
//!
//! The destination transaction is opened outside the source's read snapshot
//! and commits after it ends. A read snapshot on a live source holds the
//! writer's checkpoint back, so its `-wal` grows for as long as the snapshot
//! is open. The commit reads nothing from the source. On a 1.28 GB archive it
//! takes about a third of the copy: the snapshot is held 2.6-2.9 s of a
//! 3.9-4.5 s copy.

use std::path::Path;

use dendro::archive::{Archive, ArchiveMut};
use dendro::rewrite::{copy_sources_into_as_copies, CopySpec};

fn err(e: dendro::Error) -> String {
    e.to_string()
}

/// Every stream of every source in `src`.
pub(crate) fn streams(src: &Archive) -> Result<Vec<String>, String> {
    let mut out = Vec::new();
    for source in src.read_sources().map_err(err)? {
        out.extend(src.all_streams(source.id).map_err(err)?);
    }
    Ok(out)
}

/// Copy `src` into a new archive at `dest`, which must not exist, as `spec`
/// selects. Returns how many sources were copied. The destination's write
/// handle is closed before this returns, so `dest` is one file with no
/// sidecars.
pub(crate) fn copy(src: &Archive, dest: &Path, spec: &CopySpec<'_>) -> Result<usize, String> {
    copy_with(src, dest, |_| Ok(spec))
}

/// [`copy`], with the spec decided by `spec` from the source as the copy's
/// read snapshot sees it, so a spec that depends on the stream list agrees
/// with what is copied.
///
/// An archive holds one source per uuid. An archive holding two sources
/// with one uuid (which a build before 6.0.0-alpha.169 wrote when it
/// combined a recording with a copy of it) is copied with the second kept
/// under a fresh uuid, its origin the first's, so it reads as before.
pub(crate) fn copy_with<'s, S: std::borrow::Borrow<CopySpec<'s>>>(
    src: &Archive,
    dest: &Path,
    spec: impl FnOnce(&Archive) -> Result<S, String>,
) -> Result<usize, String> {
    let (dst, copied) = copy_open_with(src, dest, spec)?;
    drop(dst);
    Ok(copied)
}

/// [`copy`], returning the destination's write handle still open, for a
/// caller that changes the copy further. Dropping the handle closes it and
/// leaves `dest` one file with no sidecars, as [`copy`] does.
pub(crate) fn copy_open(
    src: &Archive,
    dest: &Path,
    spec: &CopySpec<'_>,
) -> Result<(ArchiveMut, usize), String> {
    copy_open_with(src, dest, |_| Ok(spec))
}

/// [`copy_with`], returning the destination's write handle still open.
///
/// A caller that changes the copy does so through this handle, not by
/// dropping it and calling `ArchiveMut::open(dest)`. Dropping an
/// `ArchiveMut` closes this process's descriptor on the archive's `-lock`
/// file, but a child process spawned while that descriptor was open shares
/// it until the child execs or exits (dendro's `archive::lock`), and the
/// lock is held until then. An `ArchiveMut::open` in that window is refused as
/// `Error::InUse`. Any thread of the process spawning a child opens the
/// window. The binary's tests spawn children
/// (`viewer::live::tests::assert_refused_elsewhere`) while other tests run.
pub(crate) fn copy_open_with<'s, S: std::borrow::Borrow<CopySpec<'s>>>(
    src: &Archive,
    dest: &Path,
    spec: impl FnOnce(&Archive) -> Result<S, String>,
) -> Result<(ArchiveMut, usize), String> {
    let mut dst = ArchiveMut::create(dest).map_err(err)?;
    let copied = dst
        .transaction(|tx| {
            src.read_snapshot(|src| {
                let spec = spec(src).map_err(dendro::Error::Message)?;
                let encoder = metriken_storage::writer::Encoder::for_archive(src)?;
                copy_sources_into_as_copies(src, tx, spec.borrow(), &encoder)
            })
        })
        .map_err(err)?;
    #[cfg(test)]
    AFTER_COPY.with(|hook| {
        if let Some(hook) = hook.borrow_mut().take() {
            hook()
        }
    });
    Ok((dst, copied))
}

#[cfg(test)]
thread_local! {
    /// Run by `copy_open_with` once the copy is made and its write handle is
    /// still open, on the thread that called it.
    pub(crate) static AFTER_COPY: std::cell::RefCell<Option<Box<dyn FnOnce()>>> =
        const { std::cell::RefCell::new(None) };
}

/// Duplicate the descriptors this process holds open on a `-lock` file under
/// `dir`, as a child forked now would hold them. A duplicate shares the open
/// file description, so it keeps the `flock` when the original is closed, and
/// it is the only one: unlike a fork, it leaves other tests' locks alone.
/// Dropping the returned descriptors releases the locks.
#[cfg(all(test, unix))]
pub(crate) fn share_locks_under(dir: &Path) -> Vec<std::os::fd::OwnedFd> {
    use std::os::fd::{BorrowedFd, RawFd};
    let path_of = |fd: RawFd| -> Option<std::path::PathBuf> {
        #[cfg(target_os = "macos")]
        {
            let mut buf = [0u8; libc::PATH_MAX as usize];
            // SAFETY: F_GETPATH writes a NUL-terminated path into `buf`.
            let r = unsafe { libc::fcntl(fd, libc::F_GETPATH, buf.as_mut_ptr()) };
            if r < 0 {
                return None;
            }
            let end = buf.iter().position(|&b| b == 0)?;
            Some(String::from_utf8_lossy(&buf[..end]).into_owned().into())
        }
        #[cfg(not(target_os = "macos"))]
        {
            std::fs::read_link(format!("/proc/self/fd/{fd}")).ok()
        }
    };
    // Resolve `dir` as the descriptor's path is: macOS reports /private/var.
    let dir = std::fs::canonicalize(dir).unwrap();
    let mut held = Vec::new();
    for fd in 3..1024 {
        let Some(path) = path_of(fd) else { continue };
        if path.starts_with(&dir) && path.to_string_lossy().ends_with("-lock") {
            // SAFETY: `fd` is open, as `path_of` just read it.
            let dup = unsafe { BorrowedFd::borrow_raw(fd) }.try_clone_to_owned();
            held.extend(dup.ok());
        }
    }
    held
}

/// Test fixtures: dendro archives recorded through metriken-storage's writer,
/// so they carry what a real recording does (a long table and its occupant
/// stream beside a V2 sampler table).
#[cfg(test)]
pub(crate) mod fixtures {
    use std::collections::BTreeMap;
    use std::path::Path;
    use std::sync::Arc;
    use std::time::{Duration, UNIX_EPOCH};

    use metriken_exposition::{GroupSchema, GroupSnapshot, MetricDesc, Snapshot, SnapshotV3};

    pub(crate) const ANCHOR: u64 = 1_700_000_000_000_000_000;
    pub(crate) const SECOND: u64 = 1_000_000_000;

    /// One tick: a slotted group `threads/tasks` with two threads, each a
    /// counter rising 10/s and 20/s, and a fixed group `memory/meminfo`
    /// with one gauge.
    pub(crate) fn tick(i: u64) -> Snapshot {
        tick_in(i, "threads/tasks")
    }

    /// [`tick`], with the slotted group named `group`.
    pub(crate) fn tick_in(i: u64, group: &str) -> Snapshot {
        let ts = ANCHOR + i * SECOND;
        let member = |slot: u32, comm: &str| MetricDesc {
            name: format!("0x{slot}"),
            metadata: [
                ("metric", "task_ops"),
                ("id", &slot.to_string()),
                ("comm", comm),
                ("__uid__", &format!("u-{comm}")),
            ]
            .into_iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect(),
        };
        let schema = GroupSchema {
            counters: vec![member(0, "nginx"), member(1, "redis")],
            gauges: Vec::new(),
            histograms: Vec::new(),
            gauge_histograms: Vec::new(),
            float_counters: Vec::new(),
            float_gauges: Vec::new(),
        };
        let memory = GroupSchema {
            counters: Vec::new(),
            gauges: vec![MetricDesc {
                name: "9".to_string(),
                metadata: [("metric", "mem_free")]
                    .into_iter()
                    .map(|(k, v)| (k.to_string(), v.to_string()))
                    .collect(),
            }],
            histograms: Vec::new(),
            gauge_histograms: Vec::new(),
            float_counters: Vec::new(),
            float_gauges: Vec::new(),
        };
        let window = Some(metriken::Window::new(ts - SECOND / 2, ts));
        Snapshot::V3(SnapshotV3 {
            systemtime: UNIX_EPOCH + Duration::from_nanos(ts),
            duration: Duration::ZERO,
            metadata: Default::default(),
            groups: vec![
                GroupSnapshot {
                    name: group.to_string(),
                    schema_hash: schema.hash(),
                    schema: (i == 0).then(|| Arc::new(schema)),
                    window,
                    counters: vec![Some(i * 10), Some(i * 20)],
                    gauges: Vec::new(),
                    histograms: Vec::new(),
                    gauge_histograms: Vec::new(),
                    float_counters: Vec::new(),
                    float_gauges: Vec::new(),
                },
                GroupSnapshot {
                    name: "memory/meminfo".to_string(),
                    schema_hash: memory.hash(),
                    schema: (i == 0).then(|| Arc::new(memory)),
                    window,
                    counters: Vec::new(),
                    gauges: vec![Some(1_000 - i as i64)],
                    histograms: Vec::new(),
                    gauge_histograms: Vec::new(),
                    float_counters: Vec::new(),
                    float_gauges: Vec::new(),
                },
            ],
        })
    }

    /// Record `ticks` ticks into a new archive at `path`, sealing every 4
    /// rows. Finalized when `finalize`; otherwise the writer is joined
    /// without finalizing, leaving the source incomplete with its last rows
    /// in the WAL, as a live or killed recording has them.
    pub(crate) fn recorded(path: &Path, ticks: u64, finalize: bool) {
        recorded_in(path, ticks, finalize, "threads/tasks")
    }

    /// [`recorded`], with the slotted group named `group`.
    pub(crate) fn recorded_in(path: &Path, ticks: u64, finalize: bool, group: &str) {
        use metriken_storage::{ArchiveWriter, WriterConfig};
        let config = WriterConfig {
            seal: dendro::seal::SealPolicy {
                max_rows: 4,
                ..dendro::seal::SealPolicy::default()
            },
            ..WriterConfig::default()
        };
        let mut writer = ArchiveWriter::create(path, config).unwrap();
        let labels: BTreeMap<String, String> = [("source".to_string(), "rezolus".to_string())]
            .into_iter()
            .collect();
        let mut source = writer.add_source(labels, BTreeMap::new(), ANCHOR).unwrap();
        for i in 0..ticks {
            let staged = source
                .stage(&tick_in(i, group), ANCHOR + i * SECOND, 0)
                .unwrap();
            writer.commit(vec![staged]).unwrap();
            source.maybe_seal().unwrap();
        }
        if finalize {
            source.finalize((ANCHOR + (ticks - 1) * SECOND, 0)).unwrap();
        } else {
            source.sync().unwrap();
            drop(source);
        }
        writer.join().unwrap();
    }
}

#[cfg(test)]
mod tests {
    use super::fixtures;
    use super::*;

    /// An archive with two sources under one uuid (written before
    /// 6.0.0-alpha.169 by a combine of a recording and its snapshot) is
    /// copied with the second under a fresh uuid, its origin the first's,
    /// and the copy reads as one recording, as the archive does.
    #[test]
    fn an_archive_with_two_sources_under_one_uuid_is_copied() {
        use ::rez::fixtures::{counter, map, snap_counters, write_dendro, Finish, Source, ANCHOR};
        let dir = tempfile::tempdir().unwrap();
        let source = || Source {
            labels: map(&[("source", "rezolus")]),
            metadata: map(&[]),
            rows: (0..3u64)
                .map(|i| {
                    let ts = ANCHOR + i * 1_000_000_000;
                    (snap_counters(ts, vec![counter("ops", "s", i, None)]), ts)
                })
                .collect(),
        };
        let old = dir.path().join("old.dendro");
        write_dendro(&old, &[source(), source()], None, Finish::Finalized);
        ::rez::fixtures::one_uuid(&old);
        let src = Archive::open(&old).unwrap();
        let uuid = src.read_sources().unwrap()[0].uuid.clone().unwrap();
        let dest = dir.path().join("copy.dendro");
        assert_eq!(copy(&src, &dest, &CopySpec::everything()).unwrap(), 2);
        let rows = Archive::open(&dest).unwrap().read_sources().unwrap();
        assert_eq!(rows[0].uuid.as_deref(), Some(&*uuid));
        assert_eq!(rows[1].origin.as_deref(), Some(&*uuid));
        let pool = || metriken_storage::BufferPool::new(16 << 20);
        let readers = ::rez::reader::RezReader::open_recordings(&dest, pool()).unwrap();
        assert_eq!(readers.len(), 1);
    }

    /// A copy of an archive left with rows in its WAL is fully sealed, and
    /// holds every row: the tail becomes the copy's last segments.
    #[test]
    fn a_copy_seals_the_live_tail() {
        let dir = tempfile::tempdir().unwrap();
        let live = dir.path().join("live.dendro");
        fixtures::recorded(&live, 10, false);
        let src = Archive::open(&live).unwrap();
        let id = src.read_sources().unwrap()[0].id;
        let wal_rows: u64 = streams(&src)
            .unwrap()
            .iter()
            .map(|s| src.live_wal_span(id, s).unwrap().rows)
            .sum();
        assert!(wal_rows > 0, "the fixture leaves rows in the WAL");

        let dest = dir.path().join("copy.dendro");
        assert_eq!(copy(&src, &dest, &CopySpec::everything()).unwrap(), 1);
        for suffix in ["-wal", "-shm"] {
            assert!(
                !dir.path().join(format!("copy.dendro{suffix}")).exists(),
                "the copy is one file"
            );
        }
        let copied = Archive::open(&dest).unwrap();
        let cid = copied.read_sources().unwrap()[0].id;
        for stream in streams(&src).unwrap() {
            let (_, sealed) = src.segment_span(id, &stream).unwrap();
            let wal = src.live_wal_span(id, &stream).unwrap();
            let (_, got) = copied.segment_span(cid, &stream).unwrap();
            assert_eq!(
                copied.live_wal_span(cid, &stream).unwrap().rows,
                0,
                "{stream}"
            );
            assert_eq!(
                got.rows,
                sealed.rows + wal.rows,
                "{stream}: every row sealed"
            );
        }
        assert!(
            !copied.read_sources().unwrap()[0].complete,
            "an unfinished source stays so"
        );
    }
}
