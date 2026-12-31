//! `cgroup_cpuset_cpus`: the number of CPUs in each cgroup's
//! `cpuset.cpus.effective`, the CPUs the cgroup's tasks may run on. cgroup v2
//! only: on a cgroup v1 or hybrid host nothing is published (see
//! [`hierarchy`]).
//!
//! The value changes only on an event: a write to a cpuset file, a partition
//! change, a CPU going online or offline, a cgroup being created or
//! removed, or the cpuset controller being enabled or disabled for a
//! cgroup's children. The BPF programs count those events in
//! `cpuset_changes`, and [`sweep`], on every refresh, hands the count to a
//! thread of this module's own, which walks cgroupfs again only when the count
//! has moved since its last walk (principle 15). The first refresh starts a
//! walk too, for the cgroups that existed before the agent started.
//!
//! The walk runs off the BPF sampler's thread, so a refresh does not wait for
//! it, and starts at most once per `interval` (the sampler's `interval`
//! setting, default [`DEFAULT_INTERVAL`]), so cgroup churn costs at most one
//! walk per interval. This departs from principle 10: the walk is a
//! cost-bearing read of cgroupfs, not an mmap load (principle 17). A change
//! after a quiet spell is read at once; under churn it can be up to one
//! interval late. Either way its value reaches the first snapshot taken after
//! the walk finishes, not the one whose refresh saw the event.
//!
//! cgroupfs rather than BPF for the values themselves, because no event
//! reaches the cgroups that existed when the agent started, and the cgroupfs
//! inode, the cgroup's id, names the same cgroup across agent restarts. A
//! walk descends only into cgroups that have the file: on cgroup v2 a cgroup
//! without the cpuset controller has no descendant with it. The root cgroup
//! is left out, as `memory_cgroup` leaves it out. Its effective set is the
//! online CPUs less any CPUs given to partition roots below it (cgroup v2
//! `cpuset.cpus.partition`), so it can be smaller than `cpu_cores`.
//!
//! Each cgroup is labelled as `memory_cgroup` labels it: `name` (the last
//! three path components, as the BPF cgroup samplers spell it), `path` (under
//! the hierarchy's root) and `id` (the directory's inode). At most
//! `MAX_CGROUPS` (4096) cgroups are published, the first in path order at
//! the walk that found them; past that the rest are left out, with one
//! warning, until a removal frees a slot.

use super::stats::CGROUP_CPUSET_CPUS;
use crate::agent::pmu::parse_cpu_list;
use crate::agent::MAX_CGROUPS;

use metriken::group::SlotIdentity;
use metriken::GaugeGroup;
use std::collections::{BTreeMap, HashMap};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Condvar, Mutex};
use std::time::{Duration, Instant};
use tracing::{debug, warn};

const NAME: &str = "cpu_bandwidth";

/// Where cgroupfs is mounted.
const CGROUP_ROOT: &str = "/sys/fs/cgroup";

/// GaugeGroup's unset sentinel: a slot holding it is not published.
const UNSET: i64 = i64::MIN;

/// The default least time from the start of one walk to the start of the
/// next. Under cgroup churn (a node that starts and stops containers every
/// second) walks are this far apart, and events in between are read together
/// by the next one. A walk of 4523 cpuset cgroups took 100 ms (p50; 123 ms
/// max) on a 32-CPU Zen 4 host, so continuous churn costs about 1% of one
/// CPU at this interval.
pub const DEFAULT_INTERVAL: Duration = Duration::from_secs(10);

static IDENTITY: SlotIdentity = SlotIdentity::new(&[&CGROUP_CPUSET_CPUS]);

/// The event count the walker is asked to read at, from [`sweep`].
static TRIGGER: Trigger = Trigger::new();

/// Find the cgroup v2 cpuset hierarchy under `root` (the cgroupfs mount): the
/// root itself. `None` on a host without one, including a cgroup v1 or hybrid
/// host.
///
/// A v1 cpuset hierarchy (`cpuset/cpuset.effective_cpus`) is deliberately not
/// read. Its directories are in the cpuset controller's own hierarchy, so a
/// cgroup's inode and path there are not the ones of the cgroup the BPF
/// cgroup samplers label (their `name` comes from the cpu controller's
/// hierarchy, from `task->sched_task_group`), and a query joining them could
/// match nothing or the wrong cgroup. On a hybrid host `/sys/fs/cgroup` is a
/// tmpfs holding the v1 controller mounts and the v2 hierarchy is under
/// `unified/`, so the root has no `cpuset.cpus.effective` either.
fn hierarchy(root: &Path) -> Option<(PathBuf, &'static str)> {
    if root.join("cpuset.cpus.effective").exists() {
        Some((root.to_path_buf(), "cpuset.cpus.effective"))
    } else {
        None
    }
}

/// The cpuset hierarchy, from [`find`].
pub struct Hierarchy {
    root: PathBuf,
    file: &'static str,
}

/// Find the cpuset hierarchy under the cgroupfs mount, at the sampler's init.
/// `None` when the host has none.
pub fn find() -> Option<Hierarchy> {
    let Some((root, file)) = hierarchy(Path::new(CGROUP_ROOT)) else {
        let reason = if Path::new(CGROUP_ROOT)
            .join("cpuset/cpuset.effective_cpus")
            .exists()
        {
            "a cgroup v1 or hybrid cpuset hierarchy, whose cgroups do not match the ids and names of the other cgroup metrics"
        } else {
            "no cpuset hierarchy"
        };
        debug!("{NAME}: {reason} under {CGROUP_ROOT}; no cgroup_cpuset_cpus (cgroup v2 only)");
        return None;
    };
    debug!("{NAME}: cpuset counts from {}/**/{file}", root.display());
    Some(Hierarchy { root, file })
}

/// Start the thread that walks `hierarchy` when [`sweep`] reports a new
/// event count, at most once per `interval`. Called once, after the
/// sampler's BPF programs are attached. If the thread cannot be started the
/// programs stay attached, counting events nothing reads, and the failure is
/// logged; `cgroup_cpuset_cpus` is then never published.
pub fn start(hierarchy: Hierarchy, interval: Duration) {
    let mut cpusets = Cpusets::new(
        hierarchy.root,
        hierarchy.file,
        &CGROUP_CPUSET_CPUS,
        &IDENTITY,
    );
    let spawned = std::thread::Builder::new()
        .name(format!("{NAME}_cpuset"))
        .spawn(move || {
            let mut last_walk = None;
            loop {
                let count = TRIGGER.wait(cpusets.read_at, &mut last_walk, interval);
                cpusets.update(count);
            }
        });
    if let Err(e) = spawned {
        warn!("{NAME}: starting the cpuset thread: {e}; no cgroup_cpuset_cpus");
    }
}

/// The `map_sweep` callback for `cpuset_changes`, on the BPF sampler's
/// thread: hand the event count to the walker thread. It does not wait for
/// the walk, so a refresh costs one atomic load and one atomic swap, and a
/// lock only when the count moved.
pub fn sweep(changes: &[AtomicU64]) {
    if let Some(count) = changes.first().map(|c| c.load(Ordering::Relaxed)) {
        TRIGGER.signal(count);
    }
}

/// Hands the latest event count from [`sweep`] to the walker thread.
struct Trigger {
    /// The count last signalled, `u64::MAX` before the first, so a signal of
    /// an unchanged count takes no lock.
    seen: AtomicU64,
    latest: Mutex<Option<u64>>,
    moved: Condvar,
}

impl Trigger {
    const fn new() -> Self {
        Self {
            seen: AtomicU64::new(u64::MAX),
            latest: Mutex::new(None),
            moved: Condvar::new(),
        }
    }

    fn signal(&self, count: u64) {
        if self.seen.swap(count, Ordering::Relaxed) == count {
            return;
        }
        *self.latest.lock().unwrap_or_else(|e| e.into_inner()) = Some(count);
        self.moved.notify_one();
    }

    /// Block until a count other than `read_at` has been signalled (any
    /// count, when `read_at` is `None`), and until `min` has passed since
    /// `last_walk`. Returns the latest count, read after that wait, so
    /// events during it are read in the same walk, and sets `last_walk` to
    /// now.
    fn wait(&self, read_at: Option<u64>, last_walk: &mut Option<Instant>, min: Duration) -> u64 {
        let wanted = |latest: &Option<u64>| latest.is_some() && *latest != read_at;
        {
            let latest = self.latest.lock().unwrap_or_else(|e| e.into_inner());
            let _latest = self
                .moved
                .wait_while(latest, |l| !wanted(l))
                .unwrap_or_else(|e| e.into_inner());
        }
        if let Some(due) = last_walk.map(|t| t + min) {
            let now = Instant::now();
            if due > now {
                std::thread::sleep(due - now);
            }
        }
        *last_walk = Some(Instant::now());
        self.latest
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .expect("a count was signalled")
    }
}

/// One cgroup found by [`walk`].
#[derive(Debug, PartialEq)]
struct Found {
    /// Relative to the hierarchy's root.
    path: PathBuf,
    /// The directory's inode: the cgroup id on cgroup v2.
    ino: u64,
    cpus: usize,
}

/// Every cgroup below `root` that has `file`, with the number of CPUs it
/// lists, sorted by path. A cgroup removed while it is read is left out, as is
/// a file that does not parse. Fails only when `root` itself cannot be listed.
fn walk(root: &Path, file: &str) -> std::io::Result<Vec<Found>> {
    let mut found = Vec::new();
    let mut dirs = vec![];
    push_children(root, &mut dirs)?;
    while let Some(dir) = dirs.pop() {
        // Missing: the cgroup has no cpuset controller, so neither has any
        // descendant (cgroup v2), or it was removed.
        let Ok(list) = std::fs::read_to_string(dir.join(file)) else {
            continue;
        };
        let Ok(meta) = std::fs::metadata(&dir) else {
            continue;
        };
        if let Some(cpus) = parse_cpu_list(&list) {
            found.push(Found {
                path: dir.strip_prefix(root).unwrap_or(&dir).to_path_buf(),
                ino: meta.ino(),
                cpus: cpus.len(),
            });
        }
        // A cgroup removed since its file was read has no children to list.
        let _ = push_children(&dir, &mut dirs);
    }
    found.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(found)
}

fn push_children(dir: &Path, dirs: &mut Vec<PathBuf>) -> std::io::Result<()> {
    for entry in std::fs::read_dir(dir)? {
        let Ok(entry) = entry else { continue };
        if entry.file_type().is_ok_and(|t| t.is_dir()) {
            dirs.push(entry.path());
        }
    }
    Ok(())
}

struct Cpusets {
    root: PathBuf,
    file: &'static str,
    gauge: &'static GaugeGroup,
    identity: &'static SlotIdentity,
    /// The slot and inode of each cgroup published, by path.
    slots: HashMap<PathBuf, (usize, u64)>,
    /// The event count at the last read; `None` before the first.
    read_at: Option<u64>,
    warned_capacity: bool,
    /// Whether the last walk failed, so a failing walk warns once.
    failing: bool,
}

impl Cpusets {
    fn new(
        root: PathBuf,
        file: &'static str,
        gauge: &'static GaugeGroup,
        identity: &'static SlotIdentity,
    ) -> Self {
        Self {
            root,
            file,
            gauge,
            identity,
            slots: HashMap::new(),
            read_at: None,
            warned_capacity: false,
            failing: false,
        }
    }

    /// Read cgroupfs again when `count`, the event count, differs from the
    /// one at the last read. The count is taken before the read, so an event
    /// during it is seen at the next.
    fn update(&mut self, count: u64) {
        if self.read_at == Some(count) {
            return;
        }
        let start = std::time::Instant::now();
        match walk(&self.root, self.file) {
            Ok(found) => {
                debug!(
                    "{NAME}: read {} cpusets in {} us",
                    found.len(),
                    start.elapsed().as_micros()
                );
                self.publish(found);
                self.read_at = Some(count);
                self.failing = false;
            }
            // Keep what is published. `read_at` is unchanged, so the walker
            // tries again one interval after this walk started.
            Err(e) => {
                if !self.failing {
                    warn!("{NAME}: reading {}: {e}; retrying", self.root.display());
                }
                self.failing = true;
            }
        }
    }

    /// Publish `found`: release the slots of cgroups no longer there, label
    /// new ones, and set every count.
    fn publish(&mut self, found: Vec<Found>) {
        let present: HashMap<&Path, u64> =
            found.iter().map(|f| (f.path.as_path(), f.ino)).collect();
        // A path that is gone, or that is a new cgroup under an old path
        // (removed and created again between reads), frees its slot.
        self.slots.retain(|path, (slot, ino)| {
            if present.get(path.as_path()) == Some(ino) {
                return true;
            }
            self.gauge.set(*slot, UNSET);
            crate::agent::kubernetes::release(self.identity, *slot);
            false
        });
        let mut used = vec![false; MAX_CGROUPS];
        for (slot, _) in self.slots.values() {
            used[*slot] = true;
        }
        let mut free = (0..MAX_CGROUPS).filter(|s| !used[*s]);
        for f in found {
            let slot = match self.slots.get(&f.path) {
                Some((slot, _)) => *slot,
                None => {
                    let Some(slot) = free.next() else {
                        if !self.warned_capacity {
                            warn!("{NAME}: more than {MAX_CGROUPS} cpusets; the rest are left out");
                            self.warned_capacity = true;
                        }
                        continue;
                    };
                    crate::agent::kubernetes::assign(self.identity, slot, labels(&f.path, f.ino));
                    self.slots.insert(f.path, (slot, f.ino));
                    slot
                }
            };
            self.gauge.set(slot, f.cpus as i64);
        }
    }
}

/// The labels of the cgroup at `relative`, as `memory_cgroup` writes them.
fn labels(relative: &Path, ino: u64) -> BTreeMap<String, String> {
    BTreeMap::from([
        ("id".to_string(), ino.to_string()),
        (
            "name".to_string(),
            crate::agent::bpf::cgroup_path_name(relative),
        ),
        (
            "path".to_string(),
            format!("/{}", relative.to_string_lossy()),
        ),
    ])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cgroup(root: &Path, path: &str, cpus: Option<&str>) {
        let dir = root.join(path);
        std::fs::create_dir_all(&dir).unwrap();
        if let Some(cpus) = cpus {
            std::fs::write(dir.join("cpuset.cpus.effective"), cpus).unwrap();
        }
    }

    fn counts(found: &[Found]) -> Vec<(String, usize)> {
        found
            .iter()
            .map(|f| (f.path.to_string_lossy().into_owned(), f.cpus))
            .collect()
    }

    #[test]
    fn the_walk_counts_each_cpuset_and_stops_where_the_controller_does() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::write(root.join("cpuset.cpus.effective"), "0-31\n").unwrap();
        cgroup(root, "system.slice", Some("0-31\n"));
        cgroup(root, "machine.slice", Some("0-31\n"));
        cgroup(root, "machine.slice/vm", Some("8-15,24-31\n"));
        // No cpuset controller here, so nothing below it is read, even a
        // file that would parse.
        cgroup(root, "user.slice", None);
        cgroup(root, "user.slice/below", Some("0\n"));
        // A file that does not parse is left out.
        cgroup(root, "bad", Some("3-1\n"));

        assert_eq!(
            hierarchy(root),
            Some((root.to_path_buf(), "cpuset.cpus.effective"))
        );
        assert_eq!(
            counts(&walk(root, "cpuset.cpus.effective").unwrap()),
            [
                ("machine.slice".to_string(), 32),
                ("machine.slice/vm".to_string(), 16),
                ("system.slice".to_string(), 32),
            ]
        );
    }

    /// The walker waits for a count it has not read, waits out the least
    /// interval after its last walk, and then takes the newest count, so a
    /// burst of events costs one walk.
    #[test]
    fn the_walker_waits_for_a_new_count_and_the_least_interval() {
        let trigger = std::sync::Arc::new(Trigger::new());
        // Wide enough that the signaller below, which needs about 150 ms, finishes
        // well inside it on a loaded runner.
        let min = Duration::from_secs(2);

        // The first count is taken at once.
        trigger.signal(7);
        let mut last_walk = None;
        let start = Instant::now();
        assert_eq!(trigger.wait(None, &mut last_walk, min), 7);
        assert!(start.elapsed() < min);

        // A count already read does not wake the walker; a new one does,
        // but not before `min` after the last walk, and the walker takes the
        // newest count signalled meanwhile.
        let signaller = {
            let trigger = trigger.clone();
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(50));
                trigger.signal(7);
                std::thread::sleep(Duration::from_millis(50));
                trigger.signal(8);
                std::thread::sleep(Duration::from_millis(50));
                trigger.signal(9);
            })
        };
        let walked = last_walk.unwrap();
        assert_eq!(trigger.wait(Some(7), &mut last_walk, min), 9);
        assert!(walked.elapsed() >= min);
        signaller.join().unwrap();

        // Nothing new: the walker is still waiting after a while.
        let (done_tx, done_rx) = std::sync::mpsc::channel();
        {
            let trigger = trigger.clone();
            std::thread::spawn(move || {
                let mut last = None;
                let _ = done_tx.send(trigger.wait(Some(9), &mut last, Duration::ZERO));
            });
        }
        assert!(done_rx.recv_timeout(Duration::from_millis(200)).is_err());
        trigger.signal(10);
        assert_eq!(done_rx.recv_timeout(Duration::from_secs(5)), Ok(10));
    }

    #[test]
    fn a_v1_or_hybrid_hierarchy_is_not_read() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::create_dir(root.join("cpuset")).unwrap();
        std::fs::write(root.join("cpuset/cpuset.effective_cpus"), "0-3\n").unwrap();
        assert_eq!(hierarchy(root), None);
        // A cpuset file under `unified/` (a hybrid host booted with
        // `cgroup_no_v1=cpuset`) is not read either: the cpu controller, and
        // so the other cgroup metrics' names, stay on v1 there.
        std::fs::create_dir(root.join("unified")).unwrap();
        std::fs::write(root.join("unified/cpuset.cpus.effective"), "0-3\n").unwrap();
        assert_eq!(hierarchy(root), None);
    }

    #[test]
    fn reads_happen_only_when_the_event_count_moves() {
        static GAUGE: GaugeGroup = GaugeGroup::new(MAX_CGROUPS);
        static IDS: SlotIdentity = SlotIdentity::new(&[&GAUGE]);
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        cgroup(root, "a", Some("0-3\n"));
        cgroup(root, "b", Some("0-7\n"));
        let mut cpusets = Cpusets::new(root.to_path_buf(), "cpuset.cpus.effective", &GAUGE, &IDS);

        let published = || -> BTreeMap<String, i64> {
            (0..8)
                .filter_map(|slot| {
                    let path = GAUGE.load_metadata(slot)?.get("path")?.clone();
                    Some((path, GAUGE.value(slot)?))
                })
                .collect()
        };

        // The first read, whatever the count.
        cpusets.update(0);
        assert_eq!(
            published(),
            BTreeMap::from([("/a".to_string(), 4), ("/b".to_string(), 8)])
        );
        let b_slot = cpusets.slots[Path::new("b")].0;
        let b_uid = IDS.uid(b_slot).unwrap();

        // A change with no event is not read.
        std::fs::write(root.join("a/cpuset.cpus.effective"), "0\n").unwrap();
        cpusets.update(0);
        assert_eq!(published()["/a"], 4);

        // After an event it is.
        cpusets.update(1);
        assert_eq!(published()["/a"], 1);

        // A removed cgroup is no longer published, and its slot is free; a
        // new one takes it.
        std::fs::remove_file(root.join("b/cpuset.cpus.effective")).unwrap();
        std::fs::remove_dir(root.join("b")).unwrap();
        cpusets.update(2);
        assert_eq!(published(), BTreeMap::from([("/a".to_string(), 1)]));
        assert_eq!(GAUGE.value(b_slot), None);

        cgroup(root, "c", Some("2-3\n"));
        cpusets.update(3);
        assert_eq!(
            published(),
            BTreeMap::from([("/a".to_string(), 1), ("/c".to_string(), 2)])
        );
        assert_eq!(cpusets.slots[Path::new("c")].0, b_slot);
        // A new occupant of the slot, not the old one under a new name.
        assert_ne!(IDS.uid(b_slot).unwrap(), b_uid);
    }
}
