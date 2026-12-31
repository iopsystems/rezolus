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
//! A closed counter whose retry time has come costs, per pass, one read of its
//! PMU's `cpumask` (shared by every counter of that PMU), a read of the
//! topology ids of each cpumask entry not seen before, and, when a CPU of its
//! scope is back, one `perf_event_open` and one `read`. At most
//! [`MAX_REOPENS_PER_REFRESH`] counters are opened per pass.

use super::perf_group::{judge, Judgement, RETRY_INTERVAL};

use std::collections::HashMap;
use std::io;
use std::path::PathBuf;
use std::time::{Duration, Instant};
use tracing::debug;

/// The most counters one reopen pass opens. A package coming back on a
/// 128-core part with four core C-state levels has 512 core counters to
/// reopen, each a `perf_event_open`, which runs a function on the target CPU,
/// and a `read`, all on the sampler's refresh. Bounding the pass bounds what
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
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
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
    /// PMU's `cpumask` at startup and the topology ids `ids` returns.
    ///
    /// These PMUs are per die or per package, depending on the part and the
    /// kernel version. The cpumask says which: it names one CPU per scope, so
    /// a package holding more than one of its entries is divided by die.
    /// Taking the package there would reopen a die's counter on the other
    /// die's reader and write that die's energy at this one's index.
    pub fn package(
        cpu: usize,
        cpumask: &[usize],
        mut ids: impl FnMut(usize) -> Option<Ids>,
    ) -> Self {
        let Some(me) = ids(cpu) else {
            return Scope::Cpu(cpu);
        };

        let Some(package) = me.package else {
            return Scope::Cpu(cpu);
        };

        let mates: Vec<Ids> = cpumask
            .iter()
            .filter_map(|&entry| ids(entry))
            .filter(|i| i.package == Some(package))
            .collect();

        if mates.len() <= 1 {
            return Scope::Package(package);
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

    /// Whether a CPU with topology ids `ids` lies in this scope.
    fn holds(&self, ids: Ids) -> bool {
        match *self {
            Scope::Cpu(_) => false,
            Scope::Package(package) => ids.package == Some(package),
            Scope::Die { package, die } => ids.package == Some(package) && ids.die == Some(die),
            Scope::Core { package, die, core } => {
                ids.package == Some(package) && ids.die == die && ids.core == Some(core)
            }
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

        std::fs::read_to_string(path)
            .ok()
            .and_then(|raw| crate::agent::pmu::parse_cpu_list(&raw))
            .unwrap_or_default()
    }

    /// A CPU's topology ids. `None` when neither the package nor the core id
    /// is readable: the CPU is offline (its `topology` directory is removed)
    /// or the kernel publishes no topology.
    pub fn ids(&self, cpu: usize) -> Option<Ids> {
        let dir = self
            .root
            .join(format!("devices/system/cpu/cpu{cpu}/topology"));

        let read = |file: &str| -> Option<i64> {
            let raw = std::fs::read_to_string(dir.join(file)).ok()?;
            raw.trim().parse::<i64>().ok().filter(|v| *v >= 0)
        };

        let package = read("physical_package_id");
        let core = read("core_id");

        if package.is_none() && core.is_none() {
            return None;
        }

        Some(Ids {
            package,
            die: read("die_id"),
            core,
        })
    }
}

/// What the reopen passes share: the sysfs reader, each CPU's topology ids,
/// and, for the current pass, each PMU's cpumask and the opens left.
pub struct Reopener {
    sysfs: Sysfs,
    ids: HashMap<usize, Ids>,
    masks: Vec<(String, Vec<usize>)>,
    budget: usize,
}

impl Reopener {
    pub fn new(sysfs: Sysfs) -> Self {
        Self {
            sysfs,
            ids: HashMap::new(),
            masks: Vec::new(),
            budget: MAX_REOPENS_PER_REFRESH,
        }
    }

    /// A PMU's cpumask, read now.
    pub fn cpumask(&self, pmu: &str) -> Vec<usize> {
        self.sysfs.cpumask(pmu)
    }

    /// A CPU's topology ids, read the first time they are readable and kept.
    pub fn ids(&mut self, cpu: usize) -> Option<Ids> {
        if let Some(ids) = self.ids.get(&cpu) {
            return Some(*ids);
        }

        let ids = self.sysfs.ids(cpu)?;
        self.ids.insert(cpu, ids);
        Some(ids)
    }

    /// Start a reopen pass: cpumasks are read again, and the open budget is
    /// refilled.
    pub fn begin(&mut self) {
        self.masks.clear();
        self.budget = MAX_REOPENS_PER_REFRESH;
    }

    /// The entry of `pmu`'s current cpumask to open a counter of `scope` on:
    /// the first that lies in the scope, or `None` while every CPU of the
    /// scope is offline. The cpumask is read once per pass.
    fn target(&mut self, pmu: &str, scope: &Scope) -> Option<usize> {
        let i = match self.masks.iter().position(|(p, _)| p == pmu) {
            Some(i) => i,
            None => {
                self.masks.push((pmu.to_string(), self.sysfs.cpumask(pmu)));
                self.masks.len() - 1
            }
        };

        if let Scope::Cpu(cpu) = *scope {
            return self.masks[i].1.contains(&cpu).then_some(cpu);
        }

        for k in 0..self.masks[i].1.len() {
            let cpu = self.masks[i].1[k];

            if self.ids(cpu).is_some_and(|ids| scope.holds(ids)) {
                return Some(cpu);
            }
        }

        None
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

    /// A sysfs tree in a temporary directory.
    struct Fake {
        dir: tempfile::TempDir,
    }

    impl Fake {
        fn new() -> Self {
            Self {
                dir: tempfile::tempdir().unwrap(),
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

        /// Bring `cpu` online with these ids; a `None` die writes no file.
        fn online(&self, cpu: usize, package: i64, die: Option<i64>, core: i64) {
            let dir = self.cpu_dir(cpu);
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join("physical_package_id"), format!("{package}\n")).unwrap();
            std::fs::write(dir.join("core_id"), format!("{core}\n")).unwrap();
            if let Some(die) = die {
                std::fs::write(dir.join("die_id"), format!("{die}\n")).unwrap();
            }
        }

        /// Take `cpu` offline: the kernel removes its topology directory.
        fn offline(&self, cpu: usize) {
            std::fs::remove_dir_all(self.cpu_dir(cpu)).unwrap();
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
        let scope = Scope::package(4, &mask, |cpu| r.ids(cpu));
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
        let scope = Scope::package(0, &mask, |cpu| r.ids(cpu));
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
        let scope = Scope::package(64, &mask, |cpu| r.ids(cpu));
        assert_eq!(scope, Scope::Package(1));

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
        let scope = Scope::package(64, &mask, |cpu| r.ids(cpu));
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
        let scope = Scope::package(64, &mask, |cpu| r.ids(cpu));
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
        assert_eq!(Scope::package(3, &[3], |cpu| r.ids(cpu)), Scope::Cpu(3));

        // A cpumask with two entries in one package but no die ids: not the
        // package, which holds the other die's reader.
        fake.online(0, 0, None, 0);
        fake.online(4, 0, None, 4);
        let mut r = fake.reopener();
        assert_eq!(Scope::package(0, &[0, 4], |cpu| r.ids(cpu)), Scope::Cpu(0));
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
}
