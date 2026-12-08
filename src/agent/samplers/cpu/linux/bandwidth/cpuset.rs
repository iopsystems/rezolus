//! `cgroup_cpuset_cpus`: the number of CPUs in each cgroup's
//! `cpuset.cpus.effective` (cgroup v1: `cpuset.effective_cpus`), the CPUs the
//! cgroup's tasks may run on.
//!
//! The value changes only on an event: a write to a cpuset file, a partition
//! change, a CPU going online or offline, a cgroup being created or removed,
//! or the cpuset controller being enabled or disabled for a cgroup's
//! children. The BPF programs count those events in `cpuset_changes`, and
//! [`sweep`] reads cgroupfs again only when the count has moved since the last
//! read (principle 15), once at most per refresh. The first refresh reads it
//! too, for the cgroups that existed before the agent started.
//!
//! cgroupfs rather than BPF for the values themselves, because no event
//! reaches the cgroups that existed when the agent started, and the cgroupfs
//! inode, the cgroup's id, names the same cgroup across agent restarts. A
//! read walks the cpuset hierarchy, descending only into cgroups that have the
//! file: on cgroup v2 a cgroup without the cpuset controller has no
//! descendant with it. The root cgroup is left out; its effective set is the
//! online CPUs, which `cpu_cores` counts.
//!
//! Each cgroup is labelled as `memory_cgroup` labels it: `name` (the last
//! three path components, as the BPF cgroup samplers spell it), `path` (under
//! the hierarchy's root) and `id` (the directory's inode).

use super::stats::CGROUP_CPUSET_CPUS;
use crate::agent::pmu::parse_cpu_list;
use crate::agent::MAX_CGROUPS;

use metriken::group::SlotIdentity;
use metriken::GaugeGroup;
use std::collections::{BTreeMap, HashMap};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use tracing::{debug, warn};

const NAME: &str = "cpu_bandwidth";

/// Where cgroupfs is mounted.
const CGROUP_ROOT: &str = "/sys/fs/cgroup";

/// GaugeGroup's unset sentinel: a slot holding it is not published.
const UNSET: i64 = i64::MIN;

static IDENTITY: SlotIdentity = SlotIdentity::new(&[&CGROUP_CPUSET_CPUS]);

/// The cpuset hierarchy, from [`init`]. `None` until then, and when the host
/// has none, when [`sweep`] does nothing.
static STATE: Mutex<Option<Cpusets>> = Mutex::new(None);

/// Find the cpuset hierarchy under `root` (the cgroupfs mount): the root
/// itself on cgroup v2, `cpuset/` on a v1 or hybrid host. `None` when there is
/// neither.
fn hierarchy(root: &Path) -> Option<(PathBuf, &'static str)> {
    if root.join("cpuset.cpus.effective").exists() {
        Some((root.to_path_buf(), "cpuset.cpus.effective"))
    } else if root.join("cpuset/cpuset.effective_cpus").exists() {
        Some((root.join("cpuset"), "cpuset.effective_cpus"))
    } else {
        None
    }
}

/// Find the hierarchy once, at the sampler's init. Returns whether there is
/// one.
pub fn init() -> bool {
    let found = hierarchy(Path::new(CGROUP_ROOT));
    match &found {
        Some((root, file)) => debug!("{NAME}: cpuset counts from {}/**/{file}", root.display()),
        None => debug!("{NAME}: no cpuset hierarchy under {CGROUP_ROOT}; no cgroup_cpuset_cpus"),
    }
    let has = found.is_some();
    *STATE.lock().unwrap_or_else(|e| e.into_inner()) =
        found.map(|(root, file)| Cpusets::new(root, file, &CGROUP_CPUSET_CPUS, &IDENTITY));
    has
}

/// The `map_sweep` callback for `cpuset_changes`: read cgroupfs again when the
/// event count has moved since the last read.
pub fn sweep(changes: &[AtomicU64]) {
    let Some(count) = changes.first().map(|c| c.load(Ordering::Relaxed)) else {
        return;
    };
    if let Some(cpusets) = STATE.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
        cpusets.update(count);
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
            }
            // Keep what is published; the next refresh tries again.
            Err(e) => warn!("{NAME}: reading {}: {e}", self.root.display()),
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
            self.identity.release(*slot);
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
                    self.identity.assign(slot, labels(&f.path, f.ino));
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

    #[test]
    fn a_v1_hierarchy_is_found_under_cpuset() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::create_dir(root.join("cpuset")).unwrap();
        std::fs::write(root.join("cpuset/cpuset.effective_cpus"), "0-3\n").unwrap();
        assert_eq!(
            hierarchy(root),
            Some((root.join("cpuset"), "cpuset.effective_cpus"))
        );
        std::fs::remove_file(root.join("cpuset/cpuset.effective_cpus")).unwrap();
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
