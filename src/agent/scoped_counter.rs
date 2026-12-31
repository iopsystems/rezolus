//! A single perf counter on a PMU with a scope wider than one CPU (RAPL,
//! C-state), reopened after every CPU of its scope went offline and one came
//! back.
//!
//! # What the kernel does
//!
//! A scoped PMU names one reader CPU per scope (package, die or core) in its
//! `cpumask`. When the reader goes offline and another CPU of the scope is
//! still online, the kernel moves the event there with
//! `perf_pmu_migrate_context()`: the fd stays valid and the count carries on.
//! When every CPU of the scope goes offline there is nowhere to move it, so the
//! CPU's context is torn down with the event in it, which leaves the event
//! `PERF_EVENT_STATE_OFF` and off the context. When a CPU of the scope comes
//! back, nothing adds it again. The fd still reads, without error, the count it
//! had, with `time_enabled` and `time_running` frozen (`perf_event_read` only
//! updates an `ACTIVE` or `INACTIVE` event). See `perf_group`'s module docs
//! for the same teardown on the core PMU.
//!
//! # What this module does
//!
//! [`ScopedCounter::read`] reads the counter and returns the difference from
//! the previous read. A read whose `time_enabled` equals the previous read's,
//! after the counter had run, is [`Judgement::Retired`] by
//! [`perf_group::judge`](super::perf_group::judge): it returns nothing and the
//! counter is closed. The caller then writes nothing for it, so a value that
//! stopped is not published as a difference of 0 under a fresh window.
//!
//! [`ScopedCounter::reopen`] opens a closed counter again: in the first pass
//! after it was retired, and then at most once per [`RETRY_INTERVAL`]. The
//! caller runs that pass after its reads, outside its acquisition brackets,
//! so an open does not widen a window. The CPU to open on is the entry of the
//! PMU's *current* `cpumask` that lies in the counter's [`Scope`]. The
//! original CPU may no longer be the reader: the kernel may have moved the
//! reader to another CPU of the scope, and an event opened on a non-reader
//! CPU of the scope is not moved to the reader by the generic scope code
//! (Linux 6.12 on), so it would be removed again when that CPU alone goes
//! offline.
//!
//! The first read after a reopen is only a baseline: the interval spent closed
//! is skipped, not attributed. The caller adds differences to cumulative
//! counters, so the published counter stays monotonic without offsets.
//!
//! # Scope as topology ids
//!
//! A [`Scope`] is recorded at startup as topology ids (`physical_package_id`,
//! `die_id`, `core_id` in the CPU's sysfs `topology` directory), not as a list
//! of CPUs: on x86 the sibling, die and package CPU lists of an online CPU
//! leave out every offline CPU (`remove_siblinginfo()`), so a list taken while
//! a sibling was offline would never name it. A cpumask entry is online, so
//! its ids are readable when it is compared. On x86 the ids are computed from
//! the CPU's APIC id each time it comes online, so a CPU reads the same ids
//! after an offline and online; [`Reopener`] reads them once per CPU and keeps
//! them. `core_id` is numbered within a die (Linux 5.x, on parts with a die
//! level) or within a package (6.12, 7.4), and `die_id` within a package (5.x)
//! or across the system (6.12, 7.4); a core is therefore matched on all three.
//! An architecture without dies (not x86) has `die_id` read -1 (5.x) or
//! leaves it out (6.12, 7.4); both read as no die.
//!
//! # Cost
//!
//! A live counter costs one `read` per refresh (`read_full` returns the times
//! in the same system call), and the reopen pass does no system call for it.
//! A pass runs only in a refresh in which a counter is closed. It reads the
//! `cpumask` of each PMU with a due counter once, the topology ids of each
//! cpumask entry not seen before (and kept), and groups the entries by scope,
//! so each due counter's entry is a lookup. When a CPU of its scope is back,
//! a counter is reopened. A reopen costs one `perf_event_open`, one `ioctl`
//! (perf-event2 reads the event id) and one `read`. At most
//! [`MAX_REOPENS_PER_REFRESH`] counters are opened, or fail to open, per pass,
//! and a pass starts after the last counter the pass before tried to open, so
//! counters that keep failing do not hold the budget against the others.

use super::perf_group::{judge, Judgement, RETRY_INTERVAL};

use std::collections::HashMap;
use std::io;
use std::path::PathBuf;
use std::time::{Duration, Instant};
use tracing::debug;

/// The most counters one reopen pass opens. A package coming back on a
/// 128-core part with four core C-state levels has 512 core counters to
/// reopen, each a `perf_event_open`, which runs a function on the target CPU,
/// an `ioctl` and a `read`, all on the sampler's refresh. Bounding the pass bounds what
/// one refresh adds; those 512 are back within 16 refreshes. The counters
/// left over are tried in the next pass, without waiting for the retry
/// interval.
pub const MAX_REOPENS_PER_REFRESH: usize = 32;

/// One read of a counter opened with `TOTAL_TIME_ENABLED | TOTAL_TIME_RUNNING`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Sample {
    pub count: u64,
    pub time_enabled: u64,
    pub time_running: u64,
}

/// A counter that can be read: on Linux, `perf_event::Counter`.
pub trait Readable: Send {
    fn read_sample(&mut self) -> io::Result<Sample>;
}

/// A CPU's topology ids, from its sysfs `topology` directory. `None` for a
/// file that is absent or reads a negative value.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Ids {
    pub package: Option<i64>,
    pub die: Option<i64>,
    pub core: Option<i64>,
}

/// The CPUs any of which may read a counter, as topology ids; see the module
/// docs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scope {
    /// No topology was readable: only the CPU the counter was opened on.
    Cpu(usize),
    Package(i64),
    Die {
        package: i64,
        die: i64,
    },
    Core {
        package: i64,
        die: Option<i64>,
        core: i64,
    },
}

impl Scope {
    /// The scope of a core-scope PMU's counter opened on a CPU with `ids`.
    pub fn core(cpu: usize, ids: Option<Ids>) -> Self {
        match ids {
            Some(Ids {
                package: Some(package),
                die,
                core: Some(core),
            }) => Scope::Core { package, die, core },
            _ => Scope::Cpu(cpu),
        }
    }

    /// The scope of a package-scope PMU's counter opened on `cpu`, from the
    /// PMU's `cpumask` at startup, the topology ids `ids` returns, and
    /// `one_die`, whether a CPU's online die CPUs are its online package CPUs
    /// (`None` when that is unreadable).
    ///
    /// These PMUs are per die or per package, depending on the part and the
    /// kernel version. The cpumask says which: it names one CPU per scope, so
    /// a package holding more than one of its entries is divided by die.
    /// Taking the package there would reopen a die's counter on the other
    /// die's reader and write that die's energy at this one's index.
    ///
    /// A package holding one entry is counted per package, or per die with
    /// every other die of the package offline. When the CPU's die holds every
    /// online CPU of its package, the two cannot be told apart, so the scope
    /// is the die: taking the package would, once the other die came back and
    /// this one went, reopen this counter on the other die's reader. The cost
    /// falls on a per-package PMU: if a CPU of another die comes back first, it
    /// is the package's reader, and the counter stays closed (a flat series)
    /// until a CPU of its startup die is the reader. When the die holds fewer
    /// CPUs than the package, another die is online without an entry, so the
    /// PMU is per package. When the lists, or the ids of a cpumask entry, are
    /// unreadable, the die is taken.
    pub fn package(
        cpu: usize,
        cpumask: &[usize],
        mut ids: impl FnMut(usize) -> Option<Ids>,
        one_die: impl FnOnce(usize) -> Option<bool>,
    ) -> Self {
        let Some(me) = ids(cpu) else {
            return Scope::Cpu(cpu);
        };

        let Some(package) = me.package else {
            return Scope::Cpu(cpu);
        };

        let entries: Vec<Option<Ids>> = cpumask.iter().map(|&entry| ids(entry)).collect();
        // An entry going offline has no ids, so its package is not known.
        let unread = entries.iter().any(Option::is_none);
        let mates: Vec<Ids> = entries
            .into_iter()
            .flatten()
            .filter(|i| i.package == Some(package))
            .collect();

        if mates.len() <= 1 {
            return match me.die {
                Some(die) if unread || one_die(cpu) != Some(false) => Scope::Die { package, die },
                _ => Scope::Package(package),
            };
        }

        // Divided by die. Only a die id that names this entry alone in the
        // package identifies the scope; otherwise only the CPU itself is
        // known to be in it.
        match me.die {
            Some(die) if mates.iter().filter(|i| i.die == Some(die)).count() == 1 => {
                Scope::Die { package, die }
            }
            _ => Scope::Cpu(cpu),
        }
    }
}

/// Reads the sysfs files a scoped counter needs, under a root that is `/sys`
/// outside tests.
pub struct Sysfs {
    root: PathBuf,
}

impl Default for Sysfs {
    fn default() -> Self {
        Self::at("/sys")
    }
}

impl Sysfs {
    pub fn at(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    /// The CPUs a PMU's `cpumask` names: one reader per scope. Empty when it
    /// is absent or unparseable, which is how an absent PMU reads.
    pub fn cpumask(&self, pmu: &str) -> Vec<usize> {
        let path = self
            .root
            .join("bus/event_source/devices")
            .join(pmu)
            .join("cpumask");

        read_list(&path).unwrap_or_default()
    }

    fn topology(&self, cpu: usize) -> PathBuf {
        self.root
            .join(format!("devices/system/cpu/cpu{cpu}/topology"))
    }

    /// A CPU's topology ids. `None` when neither the package nor the core id
    /// is readable (the CPU is offline, its `topology` directory removed, or
    /// the kernel publishes no topology), and when the CPU is going offline.
    ///
    /// x86's `remove_siblinginfo()` clears the CPU's sibling masks and then
    /// sets its core id to 0 while the CPU is going down, before its
    /// `topology` directory is removed. Ids read then would be cached as the
    /// CPU's. An online CPU's `thread_siblings_list` names the CPU itself, so
    /// the ids are taken only when that list, read after them, still does.
    pub fn ids(&self, cpu: usize) -> Option<Ids> {
        let dir = self.topology(cpu);

        let read = |file: &str| -> Option<i64> {
            let raw = std::fs::read_to_string(dir.join(file)).ok()?;
            raw.trim().parse::<i64>().ok().filter(|v| *v >= 0)
        };

        let package = read("physical_package_id");
        let core = read("core_id");

        if package.is_none() && core.is_none() {
            return None;
        }

        let ids = Ids {
            package,
            die: read("die_id"),
            core,
        };

        // Read after the ids. A list that does not name the CPU, or a
        // directory gone since, is a CPU going or gone offline.
        match read_list(&dir.join("thread_siblings_list")) {
            Some(siblings) if siblings.contains(&cpu) => Some(ids),
            Some(_) => None,
            None if dir.is_dir() => Some(ids),
            None => None,
        }
    }

    /// Whether a CPU's `die_cpus_list` equals its `package_cpus_list`: on
    /// x86 both name only online CPUs, so `true` says no other die of the
    /// package has an online CPU. `None` when either is unreadable.
    pub fn one_die(&self, cpu: usize) -> Option<bool> {
        let dir = self.topology(cpu);
        let die = read_list(&dir.join("die_cpus_list"))?;
        let package = read_list(&dir.join("package_cpus_list"))?;
        Some(die == package)
    }
}

/// A CPU list file (`0-3,8`), parsed. `None` when absent or unparseable.
fn read_list(path: &std::path::Path) -> Option<Vec<usize>> {
    let raw = std::fs::read_to_string(path).ok()?;
    crate::agent::pmu::parse_cpu_list(&raw)
}

/// A CPU's topology ids from `cache`, else read and, when readable, kept.
fn cached_ids(sysfs: &Sysfs, cache: &mut HashMap<usize, Ids>, cpu: usize) -> Option<Ids> {
    if let Some(ids) = cache.get(&cpu) {
        return Some(*ids);
    }

    let ids = sysfs.ids(cpu)?;
    cache.insert(cpu, ids);
    Some(ids)
}

/// A PMU's cpumask as read in one pass, with its first entry per scope.
struct Mask {
    pmu: String,
    cpus: Vec<usize>,
    package: HashMap<i64, usize>,
    die: HashMap<(i64, i64), usize>,
    core: HashMap<Ids, usize>,
}

impl Mask {
    /// The entry in `scope`, or `None` while every CPU of it is offline.
    fn find(&self, scope: &Scope) -> Option<usize> {
        match *scope {
            Scope::Cpu(cpu) => self.cpus.contains(&cpu).then_some(cpu),
            Scope::Package(package) => self.package.get(&package).copied(),
            Scope::Die { package, die } => self.die.get(&(package, die)).copied(),
            Scope::Core { package, die, core } => self
                .core
                .get(&Ids {
                    package: Some(package),
                    die,
                    core: Some(core),
                })
                .copied(),
        }
    }
}

/// What the reopen passes share: the sysfs reader, each CPU's topology ids,
/// and, for the current pass, each PMU's cpumask and the opens left.
pub struct Reopener {
    sysfs: Sysfs,
    ids: HashMap<usize, Ids>,
    masks: Vec<Mask>,
    budget: usize,
    /// Where the next pass starts: after the last counter that used an open.
    next: usize,
}

impl Reopener {
    pub fn new(sysfs: Sysfs) -> Self {
        Self {
            sysfs,
            ids: HashMap::new(),
            masks: Vec::new(),
            budget: MAX_REOPENS_PER_REFRESH,
            next: 0,
        }
    }

    /// A PMU's cpumask, read now.
    pub fn cpumask(&self, pmu: &str) -> Vec<usize> {
        self.sysfs.cpumask(pmu)
    }

    /// A CPU's topology ids, read the first time they are readable and kept.
    pub fn ids(&mut self, cpu: usize) -> Option<Ids> {
        cached_ids(&self.sysfs, &mut self.ids, cpu)
    }

    /// A core-scope PMU's counter scope; see [`Scope::core`].
    pub fn core_scope(&mut self, cpu: usize) -> Scope {
        Scope::core(cpu, self.ids(cpu))
    }

    /// A package-scope PMU's counter scope; see [`Scope::package`].
    pub fn package_scope(&mut self, cpu: usize, cpumask: &[usize]) -> Scope {
        let (sysfs, cache) = (&self.sysfs, &mut self.ids);
        Scope::package(
            cpu,
            cpumask,
            |c| cached_ids(sysfs, cache, c),
            |c| sysfs.one_die(c),
        )
    }

    /// One reopen pass over `items`, calling `visit` on each, which calls
    /// [`ScopedCounter::reopen`]. Cpumasks are read again and the open
    /// budget is refilled. The pass starts after the last item that used an
    /// open in the pass before, so items whose opens keep failing do not take
    /// the whole budget of every pass from those behind them.
    pub fn pass<T>(&mut self, items: &mut [T], mut visit: impl FnMut(&mut T, &mut Self)) {
        self.begin();

        let n = items.len();
        let start = if self.next < n { self.next } else { 0 };

        for k in 0..n {
            if self.budget == 0 {
                break;
            }

            let i = (start + k) % n;
            let budget = self.budget;
            visit(&mut items[i], self);

            if self.budget < budget {
                self.next = i + 1;
            }
        }
    }

    /// Start a reopen pass: cpumasks are read again, and the open budget is
    /// refilled.
    fn begin(&mut self) {
        self.masks.clear();
        self.budget = MAX_REOPENS_PER_REFRESH;
    }

    /// The entry of `pmu`'s current cpumask to open a counter of `scope` on:
    /// the first that lies in the scope, or `None` while every CPU of the
    /// scope is offline. The cpumask is read, and its entries grouped by
    /// scope, once per pass, so finding an entry is a lookup.
    fn target(&mut self, pmu: &str, scope: &Scope) -> Option<usize> {
        if let Some(mask) = self.masks.iter().find(|m| m.pmu == pmu) {
            return mask.find(scope);
        }

        let cpus = self.sysfs.cpumask(pmu);
        let mut mask = Mask {
            pmu: pmu.to_string(),
            cpus: Vec::new(),
            package: HashMap::new(),
            die: HashMap::new(),
            core: HashMap::new(),
        };

        for &cpu in &cpus {
            let Some(ids) = self.ids(cpu) else {
                continue;
            };

            if let Some(package) = ids.package {
                mask.package.entry(package).or_insert(cpu);

                if let Some(die) = ids.die {
                    mask.die.entry((package, die)).or_insert(cpu);
                }

                if ids.core.is_some() {
                    mask.core.entry(ids).or_insert(cpu);
                }
            }
        }

        mask.cpus = cpus;
        let found = mask.find(scope);
        self.masks.push(mask);
        found
    }
}

enum State<C> {
    Open {
        counter: C,
        prev: Option<Sample>,
    },
    /// `due` is when the next reopen may be tried; `None` for the next pass.
    Closed {
        due: Option<Instant>,
    },
}

/// One scoped counter; see the module docs.
pub struct ScopedCounter<C: Readable> {
    /// For log lines.
    name: String,
    /// The metric index assigned when the counter was first opened. A reopen
    /// never changes it: package ordinals are positions in the startup
    /// `cpumask`, which has fewer entries while a package is offline.
    index: usize,
    scope: Scope,
    retry: Duration,
    state: State<C>,
}

impl<C: Readable> ScopedCounter<C> {
    /// Wrap a counter that was just opened.
    pub fn new(name: String, index: usize, counter: C, scope: Scope) -> Self {
        Self {
            name,
            index,
            scope,
            retry: RETRY_INTERVAL,
            state: State::Open {
                counter,
                prev: None,
            },
        }
    }

    /// The metric index to write this counter's differences at.
    pub fn index(&self) -> usize {
        self.index
    }

    /// Whether the counter is closed, waiting to be reopened.
    pub fn is_closed(&self) -> bool {
        matches!(self.state, State::Closed { .. })
    }

    /// Read the counter and return the increase since the previous read.
    ///
    /// `None` when there is nothing to write: the first read after an open
    /// (a baseline), a failed read, a count that went backwards (re-baselined),
    /// a retired counter, or a closed one.
    pub fn read(&mut self) -> Option<u64> {
        let State::Open { counter, prev } = &mut self.state else {
            return None;
        };

        // A failed read keeps the baseline: the next good read covers both
        // intervals.
        let sample = counter.read_sample().ok()?;

        let judgement = judge(
            true,
            sample.time_enabled,
            sample.time_running,
            prev.map(|p| (p.time_enabled, p.time_running)),
        );

        if judgement != Judgement::Retired {
            // `NeverRan` and `Stalled` are not retirements, so their
            // difference is written.
            let previous = prev.replace(sample)?;
            return sample.count.checked_sub(previous.count);
        }

        debug!(
            "{}: stopped counting (every CPU of its scope went offline?); reopening",
            self.name
        );

        // Drop the event, closing its fd, and try again in the next pass:
        // the scope may already be back.
        self.state = State::Closed { due: None };

        None
    }

    /// Open a closed counter again when its retry time has come, a CPU of its
    /// scope is in `pmu`'s cpumask, and the pass has opens left. `open` opens
    /// the event on the CPU it is given. Does nothing for an open counter.
    pub fn reopen(
        &mut self,
        now: Instant,
        pmu: &str,
        reopener: &mut Reopener,
        open: impl FnOnce(usize) -> Option<C>,
    ) {
        let State::Closed { due } = self.state else {
            return;
        };

        if due.is_some_and(|due| now < due) || reopener.budget == 0 {
            return;
        }

        self.state = State::Closed {
            due: Some(now + self.retry),
        };

        let Some(cpu) = reopener.target(pmu, &self.scope) else {
            return;
        };

        reopener.budget -= 1;

        let Some(mut counter) = open(cpu) else {
            return;
        };

        debug!("{}: reopened on cpu{cpu}", self.name);

        // The baseline, read at once so the next refresh writes a difference.
        // If it fails, the next good read is the baseline instead.
        let prev = counter.read_sample().ok();
        self.state = State::Open { counter, prev };
    }
}

#[cfg(target_os = "linux")]
mod linux {
    use super::*;

    /// A counter opened with perf-event2's default read format,
    /// `TOTAL_TIME_ENABLED | TOTAL_TIME_RUNNING` (its `Builder::new`).
    impl Readable for perf_event::Counter {
        fn read_sample(&mut self) -> io::Result<Sample> {
            let data = self.read_full()?;
            match (data.time_enabled(), data.time_running()) {
                (Some(enabled), Some(running)) => Ok(Sample {
                    count: data.count(),
                    time_enabled: enabled.as_nanos() as u64,
                    time_running: running.as_nanos() as u64,
                }),
                _ => Err(io::Error::other("read_format lacks the times")),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::cell::RefCell;
    use std::collections::VecDeque;
    use std::path::Path;

    /// A counter whose reads are scripted, one per read.
    struct Script(VecDeque<io::Result<Sample>>);

    impl Readable for Script {
        fn read_sample(&mut self) -> io::Result<Sample> {
            self.0.pop_front().expect("unscripted read")
        }
    }

    fn s(count: u64, te: u64, tr: u64) -> io::Result<Sample> {
        Ok(Sample {
            count,
            time_enabled: te,
            time_running: tr,
        })
    }

    fn script(reads: Vec<io::Result<Sample>>) -> Script {
        Script(reads.into())
    }

    fn eof() -> io::Result<Sample> {
        Err(io::Error::from(io::ErrorKind::UnexpectedEof))
    }

    /// A sysfs tree in a temporary directory. The CPU lists of every online
    /// CPU are rewritten as CPUs come and go, naming online CPUs only, as on
    /// x86.
    struct Fake {
        dir: tempfile::TempDir,
        online: RefCell<std::collections::BTreeMap<usize, Topo>>,
    }

    /// An online CPU's package, die and core id in [`Fake`].
    type Topo = (i64, Option<i64>, i64);

    impl Fake {
        fn new() -> Self {
            Self {
                dir: tempfile::tempdir().unwrap(),
                online: RefCell::default(),
            }
        }

        fn root(&self) -> &Path {
            self.dir.path()
        }

        fn mask(&self, pmu: &str, list: &str) {
            let dir = self.root().join("bus/event_source/devices").join(pmu);
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join("cpumask"), format!("{list}\n")).unwrap();
        }

        /// Bring `cpu` online with these ids; a `None` die writes no die
        /// files, as on a kernel without a die level.
        fn online(&self, cpu: usize, package: i64, die: Option<i64>, core: i64) {
            let dir = self.cpu_dir(cpu);
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join("physical_package_id"), format!("{package}\n")).unwrap();
            std::fs::write(dir.join("core_id"), format!("{core}\n")).unwrap();
            if let Some(die) = die {
                std::fs::write(dir.join("die_id"), format!("{die}\n")).unwrap();
            }
            self.online.borrow_mut().insert(cpu, (package, die, core));
            self.relist();
        }

        /// Take `cpu` offline: the kernel removes its topology directory.
        fn offline(&self, cpu: usize) {
            std::fs::remove_dir_all(self.cpu_dir(cpu)).unwrap();
            self.online.borrow_mut().remove(&cpu);
            self.relist();
        }

        /// `cpu` in the middle of going offline: `remove_siblinginfo()` has
        /// cleared its masks and set its core id to 0, and its topology
        /// directory is still there.
        fn going_down(&self, cpu: usize) {
            self.online.borrow_mut().remove(&cpu);
            self.relist();
            let dir = self.cpu_dir(cpu);
            std::fs::write(dir.join("core_id"), "0\n").unwrap();
            for file in ["thread_siblings_list", "die_cpus_list", "package_cpus_list"] {
                std::fs::write(dir.join(file), "\n").unwrap();
            }
        }

        fn relist(&self) {
            let online = self.online.borrow();
            let list = |keep: &dyn Fn(&Topo) -> bool| -> String {
                online
                    .iter()
                    .filter(|(_, ids)| keep(ids))
                    .map(|(cpu, _)| cpu.to_string())
                    .collect::<Vec<_>>()
                    .join(",")
            };

            for (&cpu, &(package, die, core)) in online.iter() {
                let dir = self.cpu_dir(cpu);
                let siblings = list(&|i| *i == (package, die, core));
                let package_cpus = list(&|i| i.0 == package);
                std::fs::write(dir.join("thread_siblings_list"), siblings).unwrap();
                std::fs::write(dir.join("package_cpus_list"), package_cpus).unwrap();
                if die.is_some() {
                    let die_cpus = list(&|i| i.0 == package && i.1 == die);
                    std::fs::write(dir.join("die_cpus_list"), die_cpus).unwrap();
                }
            }
        }

        fn cpu_dir(&self, cpu: usize) -> PathBuf {
            self.root()
                .join(format!("devices/system/cpu/cpu{cpu}/topology"))
        }

        fn reopener(&self) -> Reopener {
            Reopener::new(Sysfs::at(self.root()))
        }
    }

    const PMU: &str = "power";

    fn counter(
        index: usize,
        scope: Scope,
        reads: Vec<io::Result<Sample>>,
    ) -> ScopedCounter<Script> {
        let mut c = ScopedCounter::new("test".into(), index, script(reads), scope);
        c.retry = Duration::from_secs(1);
        c
    }

    /// Read `c` until a frozen `time_enabled` retires it.
    fn retire(c: &mut ScopedCounter<Script>) {
        while !c.is_closed() {
            c.read();
        }
    }

    /// One reopen pass over `c` that records the CPU it opens on, opening a
    /// counter with `reads`.
    fn pass(
        c: &mut ScopedCounter<Script>,
        now: Instant,
        r: &mut Reopener,
        reads: Vec<io::Result<Sample>>,
    ) -> Option<usize> {
        let opened = RefCell::new(None);
        r.begin();
        c.reopen(now, PMU, r, |cpu| {
            *opened.borrow_mut() = Some(cpu);
            Some(script(reads))
        });
        opened.into_inner()
    }

    // --- the state machine ---

    #[test]
    fn a_live_counter_writes_its_differences_and_is_never_reopened() {
        let fake = Fake::new();
        let mut r = fake.reopener();
        let t = Instant::now();
        let mut c = counter(
            0,
            Scope::Cpu(0),
            vec![s(100, 10, 10), s(150, 20, 20), s(150, 30, 30)],
        );
        assert_eq!(c.read(), None, "the first read is a baseline");
        assert_eq!(pass(&mut c, t, &mut r, vec![]), None);
        assert_eq!(c.read(), Some(50));
        // An idle domain: no energy, but still counting.
        assert_eq!(c.read(), Some(0));
        assert_eq!(pass(&mut c, t, &mut r, vec![]), None);
    }

    #[test]
    fn a_frozen_enabled_time_retires_the_counter_and_writes_nothing() {
        let fake = Fake::new();
        fake.mask(PMU, "");
        let mut r = fake.reopener();
        let t = Instant::now();
        let mut c = counter(
            0,
            Scope::Cpu(3),
            vec![s(100, 10, 10), s(150, 20, 20), s(150, 20, 20)],
        );
        assert_eq!(c.read(), None);
        assert_eq!(c.read(), Some(50));

        // The scope is offline: the retired read writes no +0 and the event
        // is dropped.
        assert_eq!(c.read(), None);
        assert!(c.is_closed());
        assert_eq!(c.read(), None, "a closed counter reads nothing");

        // Tried in the next pass; the scope is still offline.
        assert_eq!(pass(&mut c, t, &mut r, vec![]), None);

        // Back, but no attempt before the retry interval.
        fake.mask(PMU, "3");
        let early = t + Duration::from_millis(999);
        assert_eq!(pass(&mut c, early, &mut r, vec![]), None);
        assert!(c.is_closed());

        let later = t + Duration::from_secs(1);
        assert_eq!(pass(&mut c, later, &mut r, vec![s(0, 1, 1)]), Some(3));
        assert!(!c.is_closed());
    }

    #[test]
    fn after_a_reopen_the_first_read_is_a_baseline_and_the_next_the_real_difference() {
        let fake = Fake::new();
        fake.mask(PMU, "3");
        let mut r = fake.reopener();
        let t = Instant::now();
        let mut c = counter(
            0,
            Scope::Cpu(3),
            vec![s(100, 10, 10), s(150, 20, 20), s(150, 20, 20)],
        );
        assert_eq!(c.read(), None);
        assert_eq!(c.read(), Some(50));
        assert_eq!(c.read(), None);

        // Back: the new event counts from its own zero. Its first read
        // (taken at the reopen) is the baseline, so neither the time offline
        // nor the jump from 150 to 7 is written.
        let reopened = vec![s(7, 1, 1), s(40, 11, 11), s(90, 21, 21)];
        assert_eq!(pass(&mut c, t, &mut r, reopened), Some(3));
        assert_eq!(c.read(), Some(33));
        assert_eq!(c.read(), Some(50));
    }

    #[test]
    fn a_baseline_that_never_ran_is_still_a_baseline() {
        let fake = Fake::new();
        fake.mask(PMU, "3");
        let mut r = fake.reopener();
        let t = Instant::now();
        let mut c = counter(0, Scope::Cpu(3), vec![s(100, 10, 10), s(100, 10, 10)]);
        retire(&mut c);
        assert_eq!(
            pass(&mut c, t, &mut r, vec![s(0, 0, 0), s(25, 10, 10)]),
            Some(3)
        );
        // Not judged against the time_running 0 baseline as retired.
        assert_eq!(c.read(), Some(25));
    }

    #[test]
    fn a_counter_that_never_ran_is_not_retired() {
        let mut c = counter(
            0,
            Scope::Cpu(0),
            vec![s(0, 10, 0), s(0, 10, 0), s(0, 10, 0)],
        );
        assert_eq!(c.read(), None);
        assert_eq!(c.read(), Some(0));
        assert_eq!(c.read(), Some(0));
        assert!(!c.is_closed());
    }

    #[test]
    fn a_failed_read_keeps_the_baseline_and_is_not_a_retirement() {
        let mut c = counter(
            0,
            Scope::Cpu(0),
            vec![s(100, 10, 10), eof(), s(180, 30, 30)],
        );
        assert_eq!(c.read(), None);
        assert_eq!(c.read(), None);
        assert!(!c.is_closed());
        assert_eq!(c.read(), Some(80));
    }

    #[test]
    fn a_count_that_goes_backwards_is_rebaselined() {
        let mut c = counter(
            0,
            Scope::Cpu(0),
            vec![s(100, 10, 10), s(40, 20, 20), s(70, 30, 30)],
        );
        assert_eq!(c.read(), None);
        assert_eq!(c.read(), None);
        assert_eq!(c.read(), Some(30));
    }

    #[test]
    fn a_failed_baseline_read_makes_the_next_read_the_baseline() {
        let fake = Fake::new();
        fake.mask(PMU, "3");
        let mut r = fake.reopener();
        let t = Instant::now();
        let mut c = counter(0, Scope::Cpu(3), vec![s(100, 10, 10), s(100, 10, 10)]);
        retire(&mut c);
        assert_eq!(
            pass(&mut c, t, &mut r, vec![eof(), s(5, 5, 5), s(9, 9, 9)]),
            Some(3)
        );
        assert_eq!(c.read(), None);
        assert_eq!(c.read(), Some(4));
    }

    #[test]
    fn a_failed_open_waits_for_the_retry_interval() {
        let fake = Fake::new();
        fake.mask(PMU, "3");
        let mut r = fake.reopener();
        let t = Instant::now();
        let mut c = counter(0, Scope::Cpu(3), vec![s(100, 10, 10), s(100, 10, 10)]);
        retire(&mut c);

        let mut attempts = 0;
        for now in [t, t + Duration::from_millis(500)] {
            r.begin();
            c.reopen(now, PMU, &mut r, |_| {
                attempts += 1;
                None
            });
        }
        assert_eq!(attempts, 1);
        assert!(c.is_closed());
    }

    #[test]
    fn a_pass_opens_at_most_its_budget_and_the_rest_go_next_pass() {
        let fake = Fake::new();
        fake.mask(PMU, "3");
        let mut r = fake.reopener();
        let t = Instant::now();
        let n = MAX_REOPENS_PER_REFRESH + 8;
        let mut cs: Vec<_> = (0..n)
            .map(|i| counter(i, Scope::Cpu(3), vec![s(100, 10, 10), s(100, 10, 10)]))
            .collect();
        cs.iter_mut().for_each(retire);

        let mut opens = 0;
        let mut run = |cs: &mut Vec<ScopedCounter<Script>>, now| {
            r.begin();
            for c in cs.iter_mut() {
                c.reopen(now, PMU, &mut r, |_| {
                    opens += 1;
                    Some(script(vec![s(0, 1, 1)]))
                });
            }
        };

        run(&mut cs, t);
        assert_eq!(
            cs.iter().filter(|c| !c.is_closed()).count(),
            MAX_REOPENS_PER_REFRESH
        );

        // The next pass, well within the retry interval: the counters the
        // budget left closed are still due.
        run(&mut cs, t + Duration::from_millis(1));
        assert!(cs.iter().all(|c| !c.is_closed()));
        assert_eq!(opens, n);
    }

    // --- scopes and targets, read from a sysfs tree ---

    /// One package of two dies, CPUs 0-3 and 4-7, with no SMT.
    fn two_dies(fake: &Fake) {
        for cpu in 0..8 {
            fake.online(cpu, 0, Some(cpu as i64 / 4), cpu as i64 % 4);
        }
    }

    #[test]
    fn a_two_die_package_reopens_on_its_own_die() {
        let fake = Fake::new();
        two_dies(&fake);
        // Divided by die: the cpumask names one CPU per die.
        fake.mask(PMU, "0,4");
        let mut r = fake.reopener();
        let mask = r.cpumask(PMU);
        let scope = r.package_scope(4, &mask);
        assert_eq!(scope, Scope::Die { package: 0, die: 1 });

        let t = Instant::now();
        let mut c = counter(1, scope, vec![s(100, 10, 10), s(100, 10, 10)]);
        retire(&mut c);

        // Die 1 offline: die 0's reader is not taken for it.
        for cpu in 4..8 {
            fake.offline(cpu);
        }
        fake.mask(PMU, "0");
        assert_eq!(pass(&mut c, t, &mut r, vec![]), None);

        // Back, with the kernel naming CPU 6 its reader.
        for cpu in 4..8 {
            fake.online(cpu, 0, Some(1), cpu as i64 % 4);
        }
        fake.mask(PMU, "0,6");
        let later = t + Duration::from_secs(1);
        assert_eq!(pass(&mut c, later, &mut r, vec![s(0, 1, 1)]), Some(6));
        assert_eq!(c.index(), 1);
    }

    #[test]
    fn a_package_scope_pmu_reopens_anywhere_in_the_package() {
        let fake = Fake::new();
        // Two packages of two dies each, counted per package: one entry each.
        for cpu in 0..16 {
            fake.online(
                cpu,
                cpu as i64 / 8,
                Some(cpu as i64 / 4 % 2),
                cpu as i64 % 4,
            );
        }
        fake.mask(PMU, "0,8");
        let mut r = fake.reopener();
        let mask = r.cpumask(PMU);
        let scope = r.package_scope(0, &mask);
        assert_eq!(scope, Scope::Package(0));

        let mut c = counter(0, scope, vec![s(100, 10, 10), s(100, 10, 10)]);
        retire(&mut c);

        // Package 0 back with its reader in the other die.
        fake.mask(PMU, "5,8");
        assert_eq!(
            pass(&mut c, Instant::now(), &mut r, vec![s(0, 1, 1)]),
            Some(5)
        );
    }

    #[test]
    fn a_scope_still_wholly_offline_has_no_target() {
        let fake = Fake::new();
        fake.online(0, 0, Some(0), 0);
        fake.online(64, 1, Some(0), 0);
        fake.mask(PMU, "0,64");
        let mut r = fake.reopener();
        let mask = r.cpumask(PMU);
        let scope = r.package_scope(64, &mask);
        // One die online in package 1 at startup: the die.
        assert_eq!(scope, Scope::Die { package: 1, die: 0 });

        let t = Instant::now();
        let mut c = counter(1, scope, vec![s(100, 10, 10), s(100, 10, 10)]);
        retire(&mut c);

        fake.offline(64);
        fake.mask(PMU, "0");
        assert_eq!(pass(&mut c, t, &mut r, vec![]), None);
        fake.mask(PMU, "");
        let later = t + Duration::from_secs(1);
        assert_eq!(pass(&mut c, later, &mut r, vec![]), None);
    }

    #[test]
    fn a_reopened_counter_keeps_its_startup_index() {
        let fake = Fake::new();
        fake.online(0, 0, None, 0);
        fake.online(64, 1, None, 0);
        fake.mask(PMU, "0,64");
        let mut r = fake.reopener();
        let mask = r.cpumask(PMU);
        // Package 1 is ordinal 1 in the startup cpumask.
        let scope = r.package_scope(64, &mask);
        let mut c = counter(1, scope, vec![s(100, 10, 10), s(100, 10, 10)]);
        retire(&mut c);

        // Package 0 is now offline and package 1 back: the cpumask is `64`,
        // in which 64 is at position 0. The counter still writes index 1.
        fake.offline(0);
        fake.mask(PMU, "64");
        let reopened = vec![s(0, 1, 1), s(10, 2, 2)];
        assert_eq!(pass(&mut c, Instant::now(), &mut r, reopened), Some(64));
        assert_eq!(c.read(), Some(10));
        assert_eq!(c.index(), 1);
    }

    #[test]
    fn a_core_with_smt_off_reopens_only_on_itself() {
        let fake = Fake::new();
        for cpu in 0..8 {
            fake.online(cpu, 0, Some(0), cpu as i64);
        }
        fake.mask("cstate_core", "0-7");
        let mut r = fake.reopener();
        let scope = Scope::core(5, r.ids(5));
        assert_eq!(
            scope,
            Scope::Core {
                package: 0,
                die: Some(0),
                core: 5
            }
        );
        let t = Instant::now();
        let mut c = counter(5, scope, vec![s(100, 10, 10), s(100, 10, 10)]);
        retire(&mut c);

        // Core 5 still offline: the other cores' readers are not taken.
        fake.offline(5);
        fake.mask("cstate_core", "0-4,6-7");
        r.begin();
        c.reopen(t, "cstate_core", &mut r, |_| panic!("opened off its core"));

        fake.online(5, 0, Some(0), 5);
        fake.mask("cstate_core", "0-7");
        let opened = RefCell::new(None);
        r.begin();
        c.reopen(t + Duration::from_secs(1), "cstate_core", &mut r, |cpu| {
            *opened.borrow_mut() = Some(cpu);
            Some(script(vec![s(0, 1, 1)]))
        });
        assert_eq!(opened.into_inner(), Some(5));
    }

    #[test]
    fn a_sibling_offline_at_startup_can_reopen_its_core() {
        // CPU 36, the SMT sibling of CPU 4, is offline when the agent starts,
        // so no CPU list then names it. The scope is the core's ids.
        let fake = Fake::new();
        fake.online(0, 0, Some(0), 0);
        fake.online(4, 0, Some(0), 4);
        fake.mask(PMU, "0,4");
        let mut r = fake.reopener();
        let scope = Scope::core(4, r.ids(4));
        let mut c = counter(4, scope, vec![s(100, 10, 10), s(100, 10, 10)]);
        retire(&mut c);

        // 36 came online, both went offline, and 36 returned first: it is
        // the core's reader, and 4 is still offline.
        fake.offline(4);
        fake.online(36, 0, Some(0), 4);
        fake.mask(PMU, "0,36");
        assert_eq!(
            pass(&mut c, Instant::now(), &mut r, vec![s(0, 1, 1)]),
            Some(36)
        );
    }

    #[test]
    fn a_core_id_is_matched_with_its_package_and_die() {
        // core_id is numbered within a package or a die: core 1 of package 1
        // is not core 1 of package 0, nor core 1 of another die.
        let fake = Fake::new();
        fake.online(1, 0, Some(0), 1);
        fake.online(9, 0, Some(1), 1);
        fake.online(33, 1, Some(2), 1);
        let mut r = fake.reopener();
        let mut c = counter(
            1,
            Scope::core(1, r.ids(1)),
            vec![s(100, 10, 10), s(100, 10, 10)],
        );
        retire(&mut c);
        fake.offline(1);
        fake.mask(PMU, "9,33");
        assert_eq!(pass(&mut c, Instant::now(), &mut r, vec![]), None);
    }

    #[test]
    fn the_cpumask_is_read_once_per_pass() {
        let fake = Fake::new();
        fake.online(0, 0, None, 0);
        fake.online(64, 1, None, 0);
        fake.mask(PMU, "0,64");
        let mut r = fake.reopener();
        let mask = r.cpumask(PMU);
        let scope = r.package_scope(64, &mask);
        let t = Instant::now();
        let mut a = counter(1, scope, vec![s(1, 1, 1), s(1, 1, 1)]);
        let mut b = counter(1, scope, vec![s(1, 1, 1), s(1, 1, 1)]);
        retire(&mut a);
        retire(&mut b);

        fake.mask(PMU, "0");
        r.begin();
        a.reopen(t, PMU, &mut r, |_| panic!("no target"));
        // Package 1 is back, but this pass has already read the cpumask.
        fake.mask(PMU, "0,64");
        b.reopen(t, PMU, &mut r, |_| panic!("cpumask read twice in a pass"));
        // The next pass reads it again.
        let later = t + Duration::from_secs(1);
        assert_eq!(pass(&mut a, later, &mut r, vec![s(0, 1, 1)]), Some(64));
    }

    #[test]
    fn missing_topology_falls_back_to_the_cpu_itself() {
        let fake = Fake::new();
        let mut r = fake.reopener();
        assert_eq!(r.ids(3), None);
        assert_eq!(Scope::core(3, None), Scope::Cpu(3));
        assert_eq!(r.package_scope(3, &[3]), Scope::Cpu(3));

        // A cpumask with two entries in one package but no die ids: not the
        // package, which holds the other die's reader.
        fake.online(0, 0, None, 0);
        fake.online(4, 0, None, 4);
        let mut r = fake.reopener();
        assert_eq!(r.package_scope(0, &[0, 4]), Scope::Cpu(0));
    }

    #[test]
    fn a_negative_or_absent_die_id_is_no_die() {
        let fake = Fake::new();
        fake.online(2, 0, Some(-1), 2);
        fake.online(3, 0, None, 3);
        let sysfs = Sysfs::at(fake.root());
        let no_die = |cpu| Ids {
            package: Some(0),
            die: None,
            core: Some(cpu),
        };
        assert_eq!(sysfs.ids(2), Some(no_die(2)));
        assert_eq!(sysfs.ids(3), Some(no_die(3)));
        assert_eq!(sysfs.ids(4), None, "offline: no topology directory");
    }

    #[test]
    fn a_die_alone_in_its_package_at_startup_is_its_scope() {
        // Die 1 is wholly offline at startup, so a per-die PMU's cpumask has
        // one entry in the package, as a per-package PMU's would.
        let fake = Fake::new();
        for cpu in 0..4 {
            fake.online(cpu, 0, Some(0), cpu as i64);
        }
        fake.mask(PMU, "0");
        let mut r = fake.reopener();
        let mask = r.cpumask(PMU);
        let scope = r.package_scope(0, &mask);
        assert_eq!(scope, Scope::Die { package: 0, die: 0 });

        let t = Instant::now();
        let mut c = counter(0, scope, vec![s(100, 10, 10), s(100, 10, 10)]);
        retire(&mut c);

        // Die 1 comes online and die 0 goes: the only reader is die 1's,
        // whose energy must not be written at die 0's index.
        for cpu in 4..8 {
            fake.online(cpu, 0, Some(1), cpu as i64 % 4);
        }
        for cpu in 0..4 {
            fake.offline(cpu);
        }
        fake.mask(PMU, "4");
        assert_eq!(pass(&mut c, t, &mut r, vec![]), None);

        // Die 0 back.
        for cpu in 0..4 {
            fake.online(cpu, 0, Some(0), cpu as i64);
        }
        fake.mask(PMU, "0,4");
        let later = t + Duration::from_secs(1);
        assert_eq!(pass(&mut c, later, &mut r, vec![s(0, 1, 1)]), Some(0));
        assert_eq!(c.index(), 0);
    }

    #[test]
    fn a_per_package_pmu_with_two_dies_online_reopens_on_the_other_die() {
        let fake = Fake::new();
        two_dies(&fake);
        fake.mask(PMU, "0");
        let mut r = fake.reopener();
        let mask = r.cpumask(PMU);
        let scope = r.package_scope(0, &mask);
        assert_eq!(scope, Scope::Package(0));

        let mut c = counter(0, scope, vec![s(100, 10, 10), s(100, 10, 10)]);
        retire(&mut c);
        for cpu in 0..4 {
            fake.offline(cpu);
        }
        fake.mask(PMU, "5");
        assert_eq!(
            pass(&mut c, Instant::now(), &mut r, vec![s(0, 1, 1)]),
            Some(5)
        );
    }

    #[test]
    fn an_entry_with_unreadable_ids_at_startup_takes_the_die() {
        // A per-die PMU, with die 1's reader going offline as it is read.
        let fake = Fake::new();
        two_dies(&fake);
        fake.mask(PMU, "0,4");
        fake.going_down(4);
        let mut r = fake.reopener();
        let mask = r.cpumask(PMU);
        assert_eq!(r.package_scope(0, &mask), Scope::Die { package: 0, die: 0 });
    }

    #[test]
    fn unreadable_die_lists_take_the_die() {
        let fake = Fake::new();
        two_dies(&fake);
        fake.mask(PMU, "0");
        std::fs::remove_file(fake.cpu_dir(0).join("package_cpus_list")).unwrap();
        let mut r = fake.reopener();
        assert_eq!(r.package_scope(0, &[0]), Scope::Die { package: 0, die: 0 });

        // Without a die id there is no die to take.
        let fake = Fake::new();
        fake.online(0, 0, None, 0);
        fake.online(1, 0, None, 1);
        let mut r = fake.reopener();
        assert_eq!(r.package_scope(0, &[0]), Scope::Package(0));
    }

    #[test]
    fn a_die_id_shared_by_two_entries_of_a_package_names_neither() {
        let fake = Fake::new();
        fake.online(0, 0, Some(0), 0);
        fake.online(4, 0, Some(0), 4);
        let mut r = fake.reopener();
        assert_eq!(r.package_scope(0, &[0, 4]), Scope::Cpu(0));
    }

    #[test]
    fn a_die_is_matched_with_its_package() {
        // die_id numbered within a package (5.x): die 1 of package 1 is not
        // die 1 of package 0.
        let fake = Fake::new();
        for cpu in 0..16 {
            fake.online(
                cpu,
                cpu as i64 / 8,
                Some(cpu as i64 / 4 % 2),
                cpu as i64 % 4,
            );
        }
        fake.mask(PMU, "0,4,8,12");
        let mut r = fake.reopener();
        let mask = r.cpumask(PMU);
        let scope = r.package_scope(4, &mask);
        assert_eq!(scope, Scope::Die { package: 0, die: 1 });

        let mut c = counter(1, scope, vec![s(100, 10, 10), s(100, 10, 10)]);
        retire(&mut c);
        for cpu in 4..8 {
            fake.offline(cpu);
        }
        fake.mask(PMU, "0,8,12");
        assert_eq!(pass(&mut c, Instant::now(), &mut r, vec![]), None);
    }

    #[test]
    fn a_core_is_matched_with_its_package_when_the_dies_agree() {
        // Both packages number their die 0: only the package tells core 1 of
        // package 1 from core 1 of package 0.
        let fake = Fake::new();
        fake.online(1, 0, Some(0), 1);
        fake.online(33, 1, Some(0), 1);
        let mut r = fake.reopener();
        let mut c = counter(1, r.core_scope(1), vec![s(100, 10, 10), s(100, 10, 10)]);
        retire(&mut c);
        fake.offline(1);
        fake.mask(PMU, "33");
        assert_eq!(pass(&mut c, Instant::now(), &mut r, vec![]), None);
    }

    #[test]
    fn topology_ids_are_kept_once_read() {
        let fake = Fake::new();
        fake.online(5, 0, Some(0), 5);
        let mut r = fake.reopener();
        let ids = r.ids(5);
        assert!(ids.is_some());
        // Ids read after this would be wrong; the kept ones are used.
        fake.going_down(5);
        assert_eq!(r.ids(5), ids);
        fake.offline(5);
        assert_eq!(r.ids(5), ids);
    }

    #[test]
    fn a_cpu_going_offline_is_not_read_or_kept() {
        let fake = Fake::new();
        fake.online(0, 0, Some(0), 0);
        fake.online(5, 0, Some(0), 5);
        let mut r = fake.reopener();
        let mut c = counter(0, r.core_scope(0), vec![s(100, 10, 10), s(100, 10, 10)]);
        retire(&mut c);
        fake.offline(0);

        // CPU 5 is still the cpumask's entry for core 5 and reads core id 0
        // while it goes down: it is not core 0's reader.
        fake.going_down(5);
        fake.mask(PMU, "5");
        let t = Instant::now();
        assert_eq!(pass(&mut c, t, &mut r, vec![]), None);
        assert_eq!(r.ids(5), None);

        // Not kept: once back, its real ids are read.
        fake.offline(5);
        fake.online(5, 0, Some(0), 5);
        assert_eq!(
            r.ids(5),
            Some(Ids {
                package: Some(0),
                die: Some(0),
                core: Some(5)
            })
        );
    }

    /// Reopen passes over `cs` at `now`, with `open` deciding each open.
    fn run_pass(
        r: &mut Reopener,
        cs: &mut [ScopedCounter<Script>],
        now: Instant,
        open: &mut dyn FnMut(usize) -> bool,
    ) {
        let mut index = Vec::new();
        r.pass(cs, |c, r| {
            let i = c.index();
            c.reopen(now, PMU, r, |_| {
                index.push(i);
                open(i).then(|| script(vec![s(0, 1, 1)]))
            });
        });
    }

    #[test]
    fn a_failed_open_uses_the_budget() {
        let fake = Fake::new();
        fake.mask(PMU, "3");
        let mut r = fake.reopener();
        let n = MAX_REOPENS_PER_REFRESH + 8;
        let mut cs: Vec<_> = (0..n)
            .map(|i| counter(i, Scope::Cpu(3), vec![s(100, 10, 10), s(100, 10, 10)]))
            .collect();
        cs.iter_mut().for_each(retire);

        let mut attempts = 0;
        run_pass(&mut r, &mut cs, Instant::now(), &mut |_| {
            attempts += 1;
            false
        });
        assert_eq!(attempts, MAX_REOPENS_PER_REFRESH);
    }

    #[test]
    fn a_pass_goes_on_from_the_start_of_the_list() {
        let fake = Fake::new();
        fake.mask(PMU, "3");
        let mut r = fake.reopener();
        let n = MAX_REOPENS_PER_REFRESH + 8;
        let mut cs: Vec<_> = (0..n)
            .map(|i| counter(i, Scope::Cpu(3), vec![s(100, 10, 10), s(100, 10, 10)]))
            .collect();
        cs[1..].iter_mut().for_each(retire);

        // The first pass uses its budget on the counters after counter 0.
        let t = Instant::now();
        run_pass(&mut r, &mut cs, t, &mut |_| false);

        // Counter 0 closes. The next pass starts behind it, and reaches it.
        retire(&mut cs[0]);
        run_pass(&mut r, &mut cs, t, &mut |i| i == 0);
        assert!(!cs[0].is_closed());
    }

    #[test]
    fn counters_that_keep_failing_do_not_starve_the_rest() {
        let fake = Fake::new();
        fake.mask(PMU, "3");
        let mut r = fake.reopener();
        let failing = MAX_REOPENS_PER_REFRESH;
        let mut cs: Vec<_> = (0..=failing)
            .map(|i| counter(i, Scope::Cpu(3), vec![s(100, 10, 10), s(100, 10, 10)]))
            .collect();
        cs.iter_mut().for_each(retire);

        // Refreshes a second apart: every failing counter is due every pass.
        let t = Instant::now();
        for k in 0..3 {
            let now = t + Duration::from_secs(k);
            run_pass(&mut r, &mut cs, now, &mut |i| i == failing);
        }
        assert!(
            !cs[failing].is_closed(),
            "the healthy counter never got a turn"
        );
        assert!(cs[..failing].iter().all(|c| c.is_closed()));
    }
}
