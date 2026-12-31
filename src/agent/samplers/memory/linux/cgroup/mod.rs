//! Cgroup v2 memory accounting, including allocations made before agent startup.
//!
//! There is no stable BPF/perf interface that supplies these complete charged
//! byte gauges. Tracking allocation events would miss existing allocations and
//! require hooks across anonymous, file, slab and socket accounting hot paths.
//! Read the kernel's authoritative cgroupfs gauges instead (principle 15).
//! The same per-cgroup sweep reads memory.max, memory.high and the
//! memory.events counters, which the kernel keeps, so events before the agent
//! started are included.
//! Walking the hierarchy and reading memory.stat can trigger kernel accounting
//! work, so throttle independently of scrapes and run off-cycle on the blocking
//! pool (principle 17). The 60s default follows drivehealth's slow-read model;
//! it captures memory trends, not short spikes. Cached series still cost CPU
//! and bandwidth at every scrape, so this sampler is opt-in (principle 13).
//! No memory controller settings are changed.

const NAME: &str = "memory_cgroup";
const ROOT: &str = "/sys/fs/cgroup";
const DEFAULT_INTERVAL: Duration = Duration::from_secs(60);

use crate::agent::samplers::blocking::{recover_lock, BlockingWorker, Cadence, SCRAPE_TOLERANCE};
use crate::agent::*;
use anyhow::Context;
use metriken::{CounterGroup, GaugeGroup};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};
use walkdir::{DirEntryExt, WalkDir};

mod stats;
use stats::*;

fn init(config: Arc<Config>) -> SamplerResult {
    if !config.enabled(NAME) {
        return Ok(None);
    }
    if !memory_enabled_for_children(Path::new(ROOT))? {
        warn!(
            "{NAME}: memory is not enabled in {ROOT}/cgroup.subtree_control; \
             child cgroup memory metrics will be empty until it is enabled"
        );
    }
    let interval = config.sampler_interval(NAME).unwrap_or(DEFAULT_INTERVAL);
    anyhow::ensure!(
        !interval.is_zero(),
        "{NAME} interval must be greater than zero"
    );
    Ok(Some(Box::new(CgroupMemory {
        state: Arc::new(Mutex::new(State::default())),
        worker: BlockingWorker::new(NAME, interval, Cadence::IdleAfterOverrun)
            .with_tolerance(SCRAPE_TOLERANCE),
    })))
}

fn memory_enabled_for_children(root: &Path) -> anyhow::Result<bool> {
    let has_memory = |file: &str| -> std::io::Result<bool> {
        let contents = std::fs::read_to_string(root.join(file))?;
        Ok(contents.split_whitespace().any(|c| c == "memory"))
    };
    // No cgroup v2 hierarchy at the root, or no memory controller in it, is a
    // host this sampler cannot serve rather than a failure: `rezolus status`
    // must not report a v1 or hybrid host as broken.
    let unsupported =
        |reason: String| anyhow::Error::from(crate::agent::sampler_status::Unsupported(reason));
    let controllers = root.join("cgroup.controllers");
    let available = has_memory("cgroup.controllers").map_err(|e| {
        unsupported(format!(
            "no cgroup v2 hierarchy: reading {}: {e}",
            controllers.display()
        ))
    })?;
    if !available {
        return Err(unsupported(format!(
            "cgroup v2 memory controller is unavailable at {}",
            root.display()
        )));
    }
    let subtree_control = root.join("cgroup.subtree_control");
    has_memory("cgroup.subtree_control").with_context(|| {
        format!(
            "reading {} for cgroup v2 memory accounting",
            subtree_control.display()
        )
    })
}

#[distributed_slice(SAMPLERS)]
static SAMPLER_ENTRY: crate::agent::samplers::SamplerEntry = crate::agent::samplers::SamplerEntry {
    name: NAME,
    module: module_path!(),
    init,
};

struct CgroupMemory {
    state: Arc<Mutex<State>>,
    worker: BlockingWorker,
}

#[derive(Default)]
struct State {
    slots: HashMap<PathBuf, usize>,
    /// The cgroup id each occupied slot is labelled with.
    ids: HashMap<usize, u64>,
    /// The slots of Kubernetes cgroups labelled before their names were
    /// known, labelled again each sweep until they are (`kubernetes`).
    unnamed: HashSet<usize>,
    warned_capacity: bool,
}

#[async_trait]
impl Sampler for CgroupMemory {
    fn name(&self) -> &'static str {
        NAME
    }

    async fn refresh(&self) {
        self.dispatch(|state| state.sweep(Path::new(ROOT)));
    }
}

impl CgroupMemory {
    fn dispatch(
        &self,
        read: impl FnOnce(&mut State) -> std::io::Result<usize> + Send + 'static,
    ) -> Option<tokio::task::JoinHandle<()>> {
        let permit = self.worker.try_acquire()?;
        let state = self.state.clone();
        Some(permit.spawn(move || {
            let start = Instant::now();
            match read(&mut recover_lock(NAME, &state)) {
                Ok(count) => debug!(
                    "{NAME}: {count} cgroups sampled in {} us",
                    start.elapsed().as_micros()
                ),
                Err(e) => warn!(
                    "{NAME}: sweep failed: {e}; retaining the previous observation and \
                     retrying after the configured interval"
                ),
            }
        }))
    }
}

impl State {
    fn set_named(&mut self, slot: usize, named: bool) {
        if named {
            self.unnamed.remove(&slot);
        } else {
            self.unnamed.insert(slot);
        }
    }

    /// Read every cgroup without the group's write lock, then publish under
    /// it. A frame built while the sweep reads copies the previous sweep,
    /// which is unchanged and consistent with its window
    /// (`AcquisitionGroup::begin_staged`).
    fn sweep(&mut self, root: &Path) -> std::io::Result<usize> {
        let staged = CGROUP_MEMORY_ACQ.begin_staged();
        let sweep = self.stage(root)?;
        let count = sweep.count;
        let guard = staged.publish_blocking();
        self.publish(sweep);
        guard.finish();
        Ok(count)
    }

    /// Every read of a sweep, including label lookups, with nothing published
    /// and the slot table unchanged.
    fn stage(&mut self, root: &Path) -> std::io::Result<Sweep> {
        // Failure to access the mount must not stamp a successful acquisition.
        std::fs::read_dir(root).map_err(|e| path_error(root, e))?;
        // Each cgroup's directory inode, which on cgroup v2 is its cgroup id.
        let mut paths = HashMap::new();
        for entry in WalkDir::new(root).min_depth(1) {
            let entry = match entry {
                Ok(entry) => entry,
                // A cgroup can disappear during discovery.
                Err(e)
                    if e.io_error()
                        .is_some_and(|e| e.kind() == std::io::ErrorKind::NotFound) =>
                {
                    continue
                }
                Err(e) => return Err(std::io::Error::other(e)),
            };
            if entry.file_type().is_dir() {
                let probe = entry.path().join("memory.current");
                if probe.try_exists().map_err(|e| path_error(&probe, e))? {
                    let id = entry.ino();
                    paths.insert(entry.into_path(), id);
                }
            }
        }

        // Stage at most the active capacity before changing any published
        // value or label. Total read failure must leave the previous window's
        // values intact, including groups that disappeared during this sweep.
        let retained = self
            .slots
            .keys()
            .filter(|path| paths.contains_key(*path))
            .count();
        let targets = paths
            .iter()
            .filter(|(path, _)| self.slots.contains_key(*path))
            .chain(
                paths
                    .iter()
                    .filter(|(path, _)| !self.slots.contains_key(*path))
                    .take(MAX_CGROUPS - retained),
            );
        let readings: Vec<_> = targets
            .map(|(path, id)| (path, *id, Reading::read(path)))
            .collect();
        let count = readings
            .iter()
            .filter(|(_, _, reading)| reading.any())
            .count();
        if count == 0 && !paths.is_empty() {
            return Err(std::io::Error::other("all cgroup memory reads failed"));
        }
        if paths.len() > MAX_CGROUPS && !self.warned_capacity {
            warn!("{NAME}: more than {MAX_CGROUPS} cgroups; excess groups are omitted");
            self.warned_capacity = true;
        }
        let removed: Vec<(PathBuf, usize)> = self
            .slots
            .iter()
            .filter(|(path, _)| !paths.contains_key(*path))
            .map(|(path, slot)| (path.clone(), *slot))
            .collect();
        let used: HashSet<usize> = self
            .slots
            .iter()
            .filter(|(path, _)| paths.contains_key(*path))
            .map(|(_, slot)| *slot)
            .collect();
        let mut free = (0..MAX_CGROUPS).filter(|slot| !used.contains(slot));
        let mut staged = Vec::with_capacity(readings.len());
        for (path, id, reading) in readings {
            let relative = path.strip_prefix(root).unwrap();
            let (slot, new, labels) = if let Some(&slot) = self.slots.get(path) {
                // A cgroup removed and created again at the same path between
                // sweeps has a new id, so it is labelled as a new occupant.
                let relabel = self.ids.get(&slot) != Some(&id) || self.unnamed.contains(&slot);
                let labels = relabel
                    .then(|| slot_labels(CGROUP_MEMORY_USAGE.load_metadata(slot), relative, id));
                (slot, None, labels)
            } else if !reading.any() {
                // Discovered, then gone before it could be read: no slot and
                // no labels, so the stream never carries a phantom occupant.
                continue;
            } else if let Some(slot) = free.next() {
                // A free slot has no labels once `publish` has cleared the
                // slots of the cgroups that are gone.
                let labels = slot_labels(None, relative, id);
                (slot, Some(path.clone()), Some(labels))
            } else {
                unreachable!("staged readings fit the active slot capacity");
            };
            staged.push(Staged {
                slot,
                id,
                new,
                labels,
                reading,
            });
        }
        Ok(Sweep {
            count,
            removed,
            staged,
        })
    }

    /// Change the published values and labels, and the slot table, to the
    /// staged sweep's. Runs under the group's write lock, so it only writes
    /// metrics: a frame built meanwhile reuses its cached copy.
    fn publish(&mut self, sweep: Sweep) {
        for (path, slot) in sweep.removed {
            self.slots.remove(&path);
            clear_slot(slot);
            self.ids.remove(&slot);
            self.unnamed.remove(&slot);
        }
        for staged in sweep.staged {
            let slot = staged.slot;
            if let Some(path) = staged.new {
                self.slots.insert(path, slot);
            }
            if let Some((metadata, named)) = staged.labels {
                if let Some(metadata) = metadata {
                    write_labels(slot, metadata);
                }
                self.ids.insert(slot, staged.id);
                self.set_named(slot, named);
            }
            // Missing/failed reads are absent, never zero or a previous value
            // wearing the new sweep's window. Optional fields vary by kernel.
            staged.reading.publish(slot);
        }
    }
}

/// A sweep's reads, staged for [`State::publish`].
struct Sweep {
    /// Cgroups with any file read.
    count: usize,
    /// The paths and slots of cgroups that are gone.
    removed: Vec<(PathBuf, usize)>,
    staged: Vec<Staged>,
}

/// One cgroup's reading and where it goes.
struct Staged {
    slot: usize,
    id: u64,
    /// The cgroup's path, when it takes a slot this sweep.
    new: Option<PathBuf>,
    /// When the slot is labelled this sweep, what `slot_labels` gave.
    labels: Option<(Option<HashMap<String, String>>, bool)>,
    reading: Reading,
}

/// One cgroup's files, each `None` when its read or parse failed.
struct Reading {
    total: Option<i64>,
    swap: Option<i64>,
    max: Option<i64>,
    high: Option<i64>,
    stat: [Option<i64>; KINDS.len()],
    events: [Option<u64>; EVENTS.len()],
}

impl Reading {
    fn read(path: &Path) -> Self {
        Self {
            total: read_bytes(&path.join("memory.current")),
            swap: read_bytes(&path.join("memory.swap.current")),
            max: read_limit(&path.join("memory.max")),
            high: read_limit(&path.join("memory.high")),
            stat: std::fs::read_to_string(path.join("memory.stat"))
                .map(|data| parse_stat(&data))
                .unwrap_or([None; KINDS.len()]),
            events: std::fs::read_to_string(path.join("memory.events"))
                .map(|data| parse_events(&data))
                .unwrap_or([None; EVENTS.len()]),
        }
    }

    /// Whether any file was read.
    fn any(&self) -> bool {
        self.total.is_some()
            || self.swap.is_some()
            || self.max.is_some()
            || self.high.is_some()
            || self.stat.iter().any(Option::is_some)
            || self.events.iter().any(Option::is_some)
    }

    fn publish(self, slot: usize) {
        set_optional(&CGROUP_MEMORY_USAGE, slot, self.total);
        set_optional(&CGROUP_MEMORY_SWAP_USAGE, slot, self.swap);
        set_optional(&CGROUP_MEMORY_MAX, slot, self.max);
        set_optional(&CGROUP_MEMORY_HIGH, slot, self.high);
        for (kind, value) in self.stat.into_iter().enumerate() {
            set_optional(CGROUP_MEMORY_STAT[kind], slot, value);
        }
        for (kind, value) in self.events.into_iter().enumerate() {
            set_optional_counter(CGROUP_MEMORY_EVENTS[kind], slot, value);
        }
    }
}

/// `memory.max` or `memory.high`: a byte count, or `max` for no limit, which
/// is published as -1.
fn read_limit(path: &Path) -> Option<i64> {
    parse_limit(std::fs::read_to_string(path).ok()?.trim())
}

fn parse_limit(value: &str) -> Option<i64> {
    if value == "max" {
        Some(-1)
    } else {
        parse_bytes(value)
    }
}

fn parse_events(data: &str) -> [Option<u64>; EVENTS.len()] {
    let mut values = [None; EVENTS.len()];
    for line in data.lines() {
        let mut fields = line.split_whitespace();
        if let (Some(key), Some(value), None) = (fields.next(), fields.next(), fields.next()) {
            if let Some(idx) = EVENTS.iter().position(|kind| *kind == key) {
                // u64::MAX is CounterGroup's never-written sentinel.
                values[idx] = value.parse::<u64>().ok().filter(|v| *v != u64::MAX);
            }
        }
    }
    values
}

fn set_optional_counter(metric: &CounterGroup, slot: usize, value: Option<u64>) {
    // CounterGroup's unset sentinel, returned by value() as None.
    metric.set(slot, value.unwrap_or(u64::MAX));
}

fn path_error(path: &Path, error: std::io::Error) -> std::io::Error {
    std::io::Error::new(error.kind(), format!("{}: {error}", path.display()))
}

fn read_bytes(path: &Path) -> Option<i64> {
    parse_bytes(std::fs::read_to_string(path).ok()?.trim())
}

fn parse_bytes(value: &str) -> Option<i64> {
    value
        .parse::<u64>()
        .ok()
        .and_then(|v| i64::try_from(v).ok())
}

fn parse_stat(data: &str) -> [Option<i64>; KINDS.len()] {
    let mut values = [None; KINDS.len()];
    for line in data.lines() {
        let mut fields = line.split_whitespace();
        if let (Some(key), Some(value), None) = (fields.next(), fields.next(), fields.next()) {
            if let Some(idx) = KINDS.iter().position(|kind| *kind == key) {
                values[idx] = parse_bytes(value);
            }
        }
    }
    values
}

fn set_optional(metric: &GaugeGroup, slot: usize, value: Option<i64>) {
    // GaugeGroup's unset sentinel, returned by value() as None.
    metric.set(slot, value.unwrap_or(i64::MIN));
}

/// Match BPF's last-three-component display name. The full path remains a
/// separate label.
fn memory_name(relative: &Path) -> String {
    crate::agent::bpf::cgroup_path_name(relative)
}

/// The labels for a slot whose current labels are `old`: the cgroup's `name`,
/// its `path` under the cgroupfs root, and its kernel cgroup `id`, which stays
/// the same across agent restarts, plus a Kubernetes pod's or container's
/// names (`kubernetes`, which reads files, so a sweep calls this before it
/// takes the group's write lock). The labels are `None` when the slot keeps
/// the ones it has. The flag is false when one of those names is not known
/// yet.
fn slot_labels(
    old: Option<HashMap<String, String>>,
    relative: &Path,
    id: u64,
) -> (Option<HashMap<String, String>>, bool) {
    let base = std::collections::BTreeMap::from([
        ("id".to_string(), id.to_string()),
        ("name".to_string(), memory_name(relative)),
        (
            "path".to_string(),
            format!("/{}", relative.to_string_lossy()),
        ),
    ]);
    let (labels, named) = crate::agent::kubernetes::labels(&base);
    // A cgroup still waiting for its names is asked again each sweep; write
    // only when its labels changed, and never take back the names this
    // cgroup already has (its pod's logs are removed after the pod is gone).
    if let Some(old) = old.as_ref().filter(|o| o.get("id") == base.get("id")) {
        if crate::agent::kubernetes::loses_names(|k| old.contains_key(k), &labels) {
            return (None, true);
        }
    }
    let metadata: HashMap<String, String> = labels.into_iter().collect();
    if old.as_ref() == Some(&metadata) {
        return (None, named);
    }
    (Some(metadata), named)
}

fn write_labels(slot: usize, metadata: HashMap<String, String>) {
    for metric in GAUGES.iter().chain(CGROUP_MEMORY_STAT.iter()) {
        metric.set_metadata(slot, metadata.clone());
    }
    for metric in CGROUP_MEMORY_EVENTS {
        metric.set_metadata(slot, metadata.clone());
    }
}

/// The gauges with one column each.
static GAUGES: [&GaugeGroup; 4] = [
    &CGROUP_MEMORY_USAGE,
    &CGROUP_MEMORY_SWAP_USAGE,
    &CGROUP_MEMORY_MAX,
    &CGROUP_MEMORY_HIGH,
];

fn clear_slot(slot: usize) {
    for metric in GAUGES.iter().chain(CGROUP_MEMORY_STAT.iter()) {
        set_optional(metric, slot, None);
        metric.clear_metadata(slot);
    }
    for metric in CGROUP_MEMORY_EVENTS {
        set_optional_counter(metric, slot, None);
        metric.clear_metadata(slot);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(state: &mut State, root: &Path) -> std::io::Result<usize> {
        state.sweep(root)
    }

    /// Take the registry lock and clear every slot of the cgroup memory
    /// groups. The groups are process-wide statics, so without this a test
    /// starts from the slots the previous test left labelled.
    fn clean_registry() -> crate::agent::exposition::http::TestRegistryGuard {
        let registry = crate::agent::exposition::http::test_registry();
        let guard = CGROUP_MEMORY_ACQ.acquire_blocking();
        for slot in 0..MAX_CGROUPS {
            clear_slot(slot);
        }
        guard.finish();
        registry
    }

    #[test]
    fn controller_diagnostics_distinguish_availability_and_child_enablement() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        use crate::agent::sampler_status::Unsupported;
        // No hierarchy and no memory controller are `Unsupported`, which the
        // agent records as such rather than as a failed sampler.
        let error = memory_enabled_for_children(root).unwrap_err();
        assert!(error
            .to_string()
            .contains(&root.join("cgroup.controllers").display().to_string()));
        assert!(error.downcast_ref::<Unsupported>().is_some());
        std::fs::write(root.join("cgroup.controllers"), "cpu io\n").unwrap();
        let error = memory_enabled_for_children(root).unwrap_err();
        assert!(error
            .to_string()
            .contains("memory controller is unavailable"));
        assert!(error.downcast_ref::<Unsupported>().is_some());
        // A v2 hierarchy with the controller but an unreadable subtree file is
        // a real failure.
        std::fs::write(root.join("cgroup.controllers"), "cpu memory io\n").unwrap();
        let error = memory_enabled_for_children(root).unwrap_err();
        assert!(error.to_string().contains("cgroup.subtree_control"));
        assert!(error.downcast_ref::<Unsupported>().is_none());
        std::fs::write(root.join("cgroup.subtree_control"), "cpu\n").unwrap();
        assert!(!memory_enabled_for_children(root).unwrap());
        // Enabling accounting later needs no change to controller availability.
        std::fs::write(root.join("cgroup.subtree_control"), "cpu memory\n").unwrap();
        assert!(memory_enabled_for_children(root).unwrap());
    }

    #[test]
    #[ignore = "creates 4097 cgroupfs fixtures to measure a capacity-sized sweep"]
    fn capacity_sweep_cost() {
        let _registry = clean_registry();
        let root = tempfile::tempdir().unwrap();
        let stat = KINDS
            .iter()
            .map(|kind| format!("{kind} 4096\n"))
            .collect::<String>();
        for i in 0..=MAX_CGROUPS {
            let path = root.path().join(format!("group-{i}"));
            std::fs::create_dir(&path).unwrap();
            std::fs::write(path.join("memory.current"), "8192").unwrap();
            std::fs::write(path.join("memory.swap.current"), "0").unwrap();
            std::fs::write(path.join("memory.stat"), &stat).unwrap();
            std::fs::write(path.join("memory.max"), "max").unwrap();
            std::fs::write(path.join("memory.high"), "1073741824").unwrap();
            std::fs::write(
                path.join("memory.events"),
                "low 0\nhigh 0\nmax 0\noom 0\noom_kill 0\noom_group_kill 0\n",
            )
            .unwrap();
        }
        let mut state = State::default();
        for _ in 0..5 {
            let start = Instant::now();
            assert_eq!(sample(&mut state, root.path()).unwrap(), MAX_CGROUPS);
            eprintln!(
                "fixture: {MAX_CGROUPS} cgroups sampled in {} us",
                start.elapsed().as_micros()
            );
        }
        assert_eq!(state.slots.len(), MAX_CGROUPS);
        assert!(state.warned_capacity);
        assert_eq!(CGROUP_MEMORY_USAGE.metadata_snapshot().len(), MAX_CGROUPS);
        let guard = CGROUP_MEMORY_ACQ.acquire_blocking();
        for slot in state.slots.values() {
            clear_slot(*slot);
        }
        guard.finish();
    }

    #[test]
    fn stat_parses_byte_gauges_by_key_and_ignores_events() {
        let values = parse_stat("file 4096\nanon 8192\npgfault 73\nfuture_field 99\nsock 0\nslab -1\nshmem invalid\nkernel 18446744073709551615\nfile_dirty 12 extra\n");
        let get = |key| values[KINDS.iter().position(|k| *k == key).unwrap()];
        assert_eq!(get("anon"), Some(8192));
        assert_eq!(get("file"), Some(4096));
        assert_eq!(get("sock"), Some(0));
        for key in ["slab", "shmem", "kernel", "file_dirty", "pagetables"] {
            assert_eq!(get(key), None, "{key}");
        }
        assert_eq!(values.iter().flatten().count(), 3);
    }

    #[test]
    fn limits_read_max_as_minus_one_and_events_parse_by_key() {
        assert_eq!(parse_limit("max"), Some(-1));
        assert_eq!(parse_limit("1073741824"), Some(1073741824));
        assert_eq!(parse_limit(""), None);
        assert_eq!(parse_limit("-1"), None);
        assert_eq!(parse_limit("18446744073709551615"), None);
        let events = parse_events(
            "low 0\nhigh 12\nmax 3\noom 1\noom_kill 1\noom_group_kill 0\nfuture 9\nbad x\n",
        );
        let get = |key| events[EVENTS.iter().position(|k| *k == key).unwrap()];
        assert_eq!(get("low"), Some(0));
        assert_eq!(get("high"), Some(12));
        assert_eq!(get("max"), Some(3));
        assert_eq!(get("oom"), Some(1));
        assert_eq!(get("oom_kill"), Some(1));
        assert_eq!(get("oom_group_kill"), Some(0));
        // A kernel before oom_group_kill leaves it absent.
        let events = parse_events("low 0\nhigh 0\nmax 0\noom 0\noom_kill 0\n");
        assert_eq!(
            events[EVENTS.iter().position(|k| *k == "oom_group_kill").unwrap()],
            None
        );
    }

    #[test]
    fn names_match_bpf_depth_escaping_and_component_limits() {
        for (path, expected) in [
            ("one", "/one"),
            ("one/two", "/one/two"),
            ("one/two/three", "/one/two/three"),
            ("one/two/three/four", ".../two/three/four"),
            (r"a/b/c/foo\x2dbar.service", ".../b/c/foo-bar.service"),
        ] {
            assert_eq!(memory_name(Path::new(path)), expected);
        }
        let long = "x".repeat(90);
        assert_eq!(
            memory_name(Path::new(&long)),
            format!("/{}", "x".repeat(63))
        );
    }

    /// The sweep reads cgroupfs before it takes the group's write lock, so a
    /// frame built while it reads can copy the group. `memory.current` is a
    /// FIFO here: the sweep blocks reading it until the test writes, and the
    /// test can open it for writing only once the sweep has opened it.
    #[test]
    fn a_sweep_reads_before_it_takes_the_groups_lock() {
        use std::io::Write;
        use std::os::unix::ffi::OsStrExt;
        use std::os::unix::fs::OpenOptionsExt;
        let _registry = clean_registry();
        let dir = tempfile::tempdir().unwrap();
        let group = dir.path().join("group");
        std::fs::create_dir(&group).unwrap();
        let fifo = group.join("memory.current");
        let c_path = std::ffi::CString::new(fifo.as_os_str().as_bytes()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(c_path.as_ptr(), 0o600) }, 0);
        let root = dir.path().to_path_buf();
        let sweep = std::thread::spawn(move || State::default().sweep(&root));
        // A nonblocking open for writing fails until a reader has the FIFO
        // open, so this returns once the sweep is reading it.
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut writer = loop {
            match std::fs::OpenOptions::new()
                .write(true)
                .custom_flags(libc::O_NONBLOCK)
                .open(&fifo)
            {
                Ok(writer) => break writer,
                Err(_) if Instant::now() < deadline && !sweep.is_finished() => {
                    std::thread::sleep(Duration::from_millis(1));
                }
                Err(e) => panic!("the sweep never opened memory.current: {e}"),
            }
        };
        let readable = CGROUP_MEMORY_ACQ.try_snapshot_read().is_some();
        let revision = CGROUP_MEMORY_ACQ.snapshot_revision();
        writer.write_all(b"4096").unwrap();
        drop(writer);
        assert_eq!(sweep.join().unwrap().unwrap(), 1);
        assert!(readable, "the sweep held the write lock while it read");
        assert!(
            revision.is_some(),
            "the sweep began a revision while it read"
        );
    }

    #[test]
    fn failed_sweep_preserves_values_membership_and_window_until_recovery() {
        let _registry = clean_registry();
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let existing = root.join("existing");
        let vanished = root.join("vanished");
        for path in [&existing, &vanished] {
            std::fs::create_dir(path).unwrap();
            std::fs::write(path.join("memory.current"), "4096").unwrap();
        }
        let mut state = State::default();
        assert_eq!(state.sweep(root).unwrap(), 2);
        let slots = state.slots.clone();
        let window = CGROUP_MEMORY_ACQ.window().unwrap();
        let metadata = CGROUP_MEMORY_USAGE.metadata_snapshot();
        // A broken subtree must report its path and preserve every published
        // group. A symlink loop injects a probe error even when tests run as root.
        let broken = root.join("broken");
        std::fs::create_dir(&broken).unwrap();
        let probe = broken.join("memory.current");
        std::os::unix::fs::symlink("memory.current", &probe).unwrap();
        std::fs::write(existing.join("memory.current"), "8192").unwrap();
        let error = state.sweep(root).unwrap_err();
        assert!(error.to_string().contains(&probe.display().to_string()));
        assert_eq!(state.slots, slots);
        assert_eq!(CGROUP_MEMORY_ACQ.window(), Some(window));
        assert_eq!(CGROUP_MEMORY_USAGE.metadata_snapshot(), metadata);
        for slot in slots.values() {
            assert_eq!(CGROUP_MEMORY_USAGE.value(*slot), Some(4096));
        }
        std::fs::remove_dir_all(&broken).unwrap();
        std::fs::remove_dir_all(&vanished).unwrap();
        std::fs::write(existing.join("memory.current"), "invalid").unwrap();
        let added = root.join("added");
        std::fs::create_dir(&added).unwrap();
        std::fs::write(added.join("memory.current"), "invalid").unwrap();
        assert!(state.sweep(root).is_err());
        assert_eq!(state.slots, slots);
        assert_eq!(CGROUP_MEMORY_ACQ.window(), Some(window));
        assert_eq!(CGROUP_MEMORY_USAGE.metadata_snapshot(), metadata);
        for slot in slots.values() {
            assert_eq!(CGROUP_MEMORY_USAGE.value(*slot), Some(4096));
        }
        // A successful sweep publishes both the new values and membership.
        std::fs::write(existing.join("memory.current"), "8192").unwrap();
        assert_eq!(state.sweep(root).unwrap(), 1);
        assert!(CGROUP_MEMORY_ACQ.window().unwrap().end_ns > window.end_ns);
        assert!(!state.slots.contains_key(&vanished));
        assert_eq!(
            CGROUP_MEMORY_USAGE.value(state.slots[&existing]),
            Some(8192)
        );
        // A path whose reads all failed, such as a cgroup deleted between
        // discovery and the read, gets no slot and no labels.
        assert!(!state.slots.contains_key(&added));
        assert_eq!(CGROUP_MEMORY_USAGE.metadata_snapshot().len(), 1);
        std::fs::remove_dir_all(&existing).unwrap();
        std::fs::remove_dir_all(&added).unwrap();
        assert_eq!(state.sweep(root).unwrap(), 0);
    }

    #[test]
    fn id_is_the_cgroup_inode_whatever_the_slot_order() {
        use std::os::unix::fs::MetadataExt;
        let _registry = clean_registry();
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let paths: Vec<PathBuf> = (0..8).map(|i| root.join(format!("group{i}"))).collect();
        for path in &paths {
            std::fs::create_dir(path).unwrap();
            std::fs::write(path.join("memory.current"), "4096").unwrap();
        }
        let id = |slot: usize| CGROUP_MEMORY_USAGE.load_metadata(slot).unwrap()["id"].clone();
        let inode = |path: &Path| std::fs::metadata(path).unwrap().ino().to_string();
        // Each fresh State assigns slots in its own HashMap order.
        let mut orders = HashSet::new();
        for _ in 0..4 {
            let mut state = State::default();
            state.sweep(root).unwrap();
            let order: Vec<usize> = paths.iter().map(|p| state.slots[p]).collect();
            orders.insert(order);
            for path in &paths {
                assert_eq!(id(state.slots[path]), inode(path), "{}", path.display());
            }
        }
        assert!(orders.len() > 1, "the sweeps assigned slots in one order");

        // Created again at the same path between sweeps: the slot is kept and
        // relabelled with the new cgroup's id. The new directory exists before
        // the old one is removed, so their inodes differ.
        let mut state = State::default();
        state.sweep(root).unwrap();
        let path = &paths[0];
        let slot = state.slots[path];
        let old = inode(path);
        let staged = root.join("staged");
        std::fs::create_dir(&staged).unwrap();
        std::fs::write(staged.join("memory.current"), "8192").unwrap();
        std::fs::remove_dir_all(path).unwrap();
        std::fs::rename(&staged, path).unwrap();
        state.sweep(root).unwrap();
        assert_eq!(state.slots[path], slot);
        assert_ne!(inode(path), old);
        assert_eq!(id(slot), inode(path));
        assert_eq!(CGROUP_MEMORY_USAGE.value(slot), Some(8192));
    }

    // Hold the registry lock across both mutations and stream assertions.
    #[test]
    fn discovers_nested_cgroups_and_clears_missing_values_and_deleted_groups() {
        let registry = clean_registry();
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let parent = root.join("outer.slice/user.slice/service.slice");
        let child = parent.join("worker.service");
        std::fs::create_dir_all(&child).unwrap();
        for (path, total, anon) in [(&parent, "16384", "8192"), (&child, "8192", "4096")] {
            std::fs::write(path.join("memory.current"), total).unwrap();
            std::fs::write(
                path.join("memory.stat"),
                format!("anon {anon}\nfile 4096\n"),
            )
            .unwrap();
        }
        std::fs::write(child.join("memory.swap.current"), "1024\n").unwrap();
        std::fs::write(child.join("memory.max"), "1073741824\n").unwrap();
        std::fs::write(child.join("memory.high"), "max\n").unwrap();
        std::fs::write(
            child.join("memory.events"),
            "low 0\nhigh 5\nmax 2\noom 1\noom_kill 1\n",
        )
        .unwrap();
        // The hierarchy root is intentionally not exported, even in fixtures
        // that provide memory.current there.
        std::fs::write(root.join("memory.current"), "32768").unwrap();
        let mut state = State::default();
        assert_eq!(sample(&mut state, root).unwrap(), 2);
        let slot = state.slots[&child];
        assert_eq!(CGROUP_MEMORY_USAGE.value(slot), Some(8192));
        assert_eq!(CGROUP_MEMORY_SWAP_USAGE.value(slot), Some(1024));
        assert_eq!(CGROUP_MEMORY_MAX.value(slot), Some(1073741824));
        assert_eq!(CGROUP_MEMORY_HIGH.value(slot), Some(-1));
        let event = |kind| CGROUP_MEMORY_EVENTS[EVENTS.iter().position(|k| *k == kind).unwrap()];
        assert_eq!(event("high").value(slot), Some(5));
        assert_eq!(event("oom_kill").value(slot), Some(1));
        assert_eq!(event("oom_group_kill").value(slot), None);
        assert_eq!(
            event("oom_kill").load_metadata(slot).unwrap()["name"],
            ".../user.slice/service.slice/worker.service"
        );
        assert_eq!(CGROUP_MEMORY_MAX.value(state.slots[&parent]), None);
        assert_eq!(
            CGROUP_MEMORY_USAGE.load_metadata(slot).unwrap()["name"],
            ".../user.slice/service.slice/worker.service"
        );
        assert_eq!(
            CGROUP_MEMORY_USAGE.load_metadata(slot).unwrap()["path"],
            "/outer.slice/user.slice/service.slice/worker.service"
        );
        let anon = slot;
        assert_eq!(CGROUP_MEMORY_STAT[0].value(anon), Some(4096));
        assert_eq!(CGROUP_MEMORY_USAGE.value(state.slots[&parent]), Some(16384));

        // Every column (gauges and counters) must join to the same two cgroup
        // occupants in the long stream. In particular, kinds belong to columns, not slots.
        use metriken_exposition::group_builder::StreamGroup;
        let groups = registry.stream_groups();
        let group = groups
            .into_iter()
            .find_map(|g| match g {
                StreamGroup::Long(g) if g.name == "memory_cgroup/memory_cgroup_sweep" => Some(g),
                _ => None,
            })
            .unwrap();
        assert_eq!(group.occupants.len(), 2);
        assert_eq!(group.columns.gauges.len(), GAUGES.len() + KINDS.len());
        assert_eq!(group.columns.counters.len(), EVENTS.len());
        let occupant = group
            .occupants
            .iter()
            .find(|o| o.labels["name"] == ".../user.slice/service.slice/worker.service")
            .unwrap();
        assert_eq!(occupant.counters.len(), EVENTS.len());
        assert_eq!(occupant.gauges.len(), GAUGES.len() + KINDS.len());
        for (column, value) in group.columns.counters.iter().zip(&occupant.counters) {
            assert_eq!(column.metadata["metric"], "cgroup_memory_events");
            // A zero counter is a value, and a field the file lacks is absent.
            let want = match column.metadata["kind"].as_str() {
                "low" => Some(0),
                "high" => Some(5),
                "max" => Some(2),
                "oom" | "oom_kill" => Some(1),
                "oom_group_kill" => None,
                kind => panic!("unexpected kind: {kind}"),
            };
            assert_eq!(*value, want, "{column:?}");
        }
        let child_values = &occupant.gauges;
        for (column, value) in group.columns.gauges.iter().zip(child_values) {
            let want = match column.metadata["metric"].as_str() {
                "cgroup_memory_usage" => Some(8192),
                "cgroup_memory_swap_usage" => Some(1024),
                "cgroup_memory_max" => Some(1073741824),
                "cgroup_memory_high" => Some(-1),
                "cgroup_memory_stat"
                    if matches!(column.metadata["kind"].as_str(), "anon" | "file") =>
                {
                    Some(4096)
                }
                "cgroup_memory_stat" => None,
                metric => panic!("unexpected column: {metric}"),
            };
            assert_eq!(*value, want, "{column:?}");
        }

        std::fs::remove_file(child.join("memory.swap.current")).unwrap();
        std::fs::write(child.join("memory.stat"), "file 0\n").unwrap();
        sample(&mut state, root).unwrap();
        assert_eq!(CGROUP_MEMORY_SWAP_USAGE.value(slot), None);
        assert_eq!(CGROUP_MEMORY_STAT[0].value(anon), None);
        assert_eq!(CGROUP_MEMORY_STAT[1].value(anon), Some(0));

        std::fs::remove_dir_all(&child).unwrap();
        sample(&mut state, root).unwrap();
        assert_eq!(CGROUP_MEMORY_USAGE.value(slot), None);
        assert!(CGROUP_MEMORY_USAGE.load_metadata(slot).is_none());
        assert!(CGROUP_MEMORY_STAT[0].load_metadata(anon).is_none());
        // Removal clears every group, the limits and events included.
        assert_eq!(CGROUP_MEMORY_MAX.value(slot), None);
        assert_eq!(event("high").value(slot), None);
        assert!(event("high").load_metadata(slot).is_none());

        let replacement = parent.join("replacement.service");
        std::fs::create_dir(&replacement).unwrap();
        std::fs::write(replacement.join("memory.current"), "128").unwrap();
        sample(&mut state, root).unwrap();
        assert_eq!(state.slots[&replacement], slot);
        assert_eq!(CGROUP_MEMORY_USAGE.value(slot), Some(128));
        assert_eq!(CGROUP_MEMORY_STAT[0].value(anon), None);
        // The previous occupant's limits and events do not carry over.
        assert_eq!(CGROUP_MEMORY_MAX.value(slot), None);
        assert_eq!(event("high").value(slot), None);
        assert_eq!(
            CGROUP_MEMORY_USAGE.load_metadata(slot).unwrap()["name"],
            ".../user.slice/service.slice/replacement.service"
        );
        assert!(sample(&mut state, &root.join("missing")).is_err());
        std::fs::remove_dir_all(parent).unwrap();
        assert_eq!(sample(&mut state, root).unwrap(), 0);
        assert!(state.slots.is_empty());
    }
}
