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
//! [`ScopedCounter`] reads its counter and returns the difference from the
//! previous read. A read whose `time_enabled` equals the previous read's,
//! after the counter had run, is [`Judgement::Retired`] by
//! [`perf_group::judge`](super::perf_group::judge): it returns nothing and the
//! counter is closed. The caller then writes nothing for it, so a value that
//! stopped is not published as a difference of 0 under a fresh window.
//!
//! A closed counter is reopened by a closure the caller passes to
//! [`ScopedCounter::read`]: at once when it is retired, and then at most once
//! per [`RETRY_INTERVAL`]. The closure is given the counter's scope, the CPUs
//! recorded at startup (the topology of an offline CPU may be missing from
//! sysfs), and should open on [`reopen_target`]: the entry of the PMU's
//! *current* `cpumask` that falls in the scope. Never the original CPU id:
//! the kernel may have moved the reader to another CPU of the scope, and an
//! event opened on a non-reader CPU of the scope is not moved to the reader by
//! the generic scope code (Linux 6.12 on), so it would be removed again when
//! that CPU alone goes offline.
//!
//! The first read after a reopen is only a baseline: the interval spent closed
//! is skipped, not attributed. The caller adds differences to cumulative
//! counters, so the published counter stays monotonic without offsets.
//!
//! Steady-state cost: a live counter costs the one `read` it always did
//! (`read_full` returns the times in the same system call). Only a closed
//! counter costs anything more, and at most once per [`RETRY_INTERVAL`].

use super::perf_group::{judge, Judgement, RETRY_INTERVAL};

use std::io;
use std::time::{Duration, Instant};
use tracing::debug;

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

enum State<C> {
    Open { counter: C, prev: Option<Sample> },
    Closed { next_attempt: Instant },
}

/// One scoped counter; see the module docs.
pub struct ScopedCounter<C: Readable> {
    /// For log lines.
    name: String,
    /// The metric index assigned when the counter was first opened. A reopen
    /// never changes it: package ordinals are positions in the startup
    /// `cpumask`, which has fewer entries while a package is offline.
    index: usize,
    /// The CPUs of the counter's scope, sorted, recorded when it was opened.
    scope: Vec<usize>,
    retry: Duration,
    state: State<C>,
}

impl<C: Readable> ScopedCounter<C> {
    /// Wrap a counter that was just opened. `scope` lists the CPUs any of
    /// which may read it (see [`package_scope`]).
    pub fn new(name: String, index: usize, counter: C, mut scope: Vec<usize>) -> Self {
        scope.sort_unstable();
        scope.dedup();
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

    pub fn scope(&self) -> &[usize] {
        &self.scope
    }

    /// Whether the counter is open.
    pub fn is_open(&self) -> bool {
        matches!(self.state, State::Open { .. })
    }

    /// Read the counter and return the increase since the previous read.
    ///
    /// `None` when there is nothing to write: the first read after an open
    /// (a baseline), a failed read, a count that went backwards (re-baselined),
    /// a retired counter, or a closed one. `reopen` is called with the scope
    /// only while the counter is closed and its retry time has come.
    pub fn read(
        &mut self,
        now: Instant,
        reopen: impl FnOnce(&[usize]) -> Option<C>,
    ) -> Option<u64> {
        if let State::Open { counter, prev } = &mut self.state {
            // A failed read keeps the baseline: the next good read covers
            // both intervals, as before this module.
            let sample = counter.read_sample().ok()?;

            let judgement = judge(
                true,
                sample.time_enabled,
                sample.time_running,
                prev.map(|p| (p.time_enabled, p.time_running)),
            );

            if judgement != Judgement::Retired {
                // `NeverRan` and `Stalled` are written as before: a scoped
                // counter is never multiplexed, and neither has been seen.
                let previous = prev.replace(sample)?;
                return sample.count.checked_sub(previous.count);
            }

            debug!(
                "{}: stopped counting (every CPU of its scope went offline?); reopening",
                self.name
            );

            // Drop the event first, closing its fd. Try again at once: the
            // scope may already be back.
            self.state = State::Closed { next_attempt: now };
        }

        let State::Closed { next_attempt } = self.state else {
            return None;
        };

        if now < next_attempt {
            return None;
        }

        self.state = State::Closed {
            next_attempt: now + self.retry,
        };

        let Some(mut counter) = reopen(&self.scope) else {
            return None;
        };

        debug!("{}: reopened", self.name);

        // The baseline, read at once so the next refresh writes a difference.
        // If it fails, the next good read is the baseline instead.
        let prev = counter.read_sample().ok();
        self.state = State::Open { counter, prev };

        None
    }
}

/// The entry of a PMU's current `cpumask` to open a closed counter on: the
/// first that falls in the counter's `scope`, or `None` while every reader of
/// the scope is still offline.
pub fn reopen_target(cpumask: &[usize], scope: &[usize]) -> Option<usize> {
    cpumask
        .iter()
        .copied()
        .find(|cpu| scope.binary_search(cpu).is_ok())
}

/// The scope of a package-scope PMU's counter opened on `cpu`, from the
/// PMU's `cpumask` at startup and `cpu`'s die and package CPU lists.
///
/// The `power` and `cstate_pkg` PMUs are per die on multi-die Intel parts and
/// per package elsewhere (AMD RAPL is per package even where a package has
/// several dies). The cpumask says which: it names one CPU per scope, so a
/// package holding more than one of its entries is divided by die. Taking the
/// package there would reopen a die's counter on the other die's reader and
/// write that die's energy at this one's index.
///
/// A die whose CPUs were all offline at startup has no entry, so its package
/// reads as package scope; that die's counter was never opened anyway.
pub fn package_scope(
    cpu: usize,
    cpumask: &[usize],
    die: Option<Vec<usize>>,
    package: Option<Vec<usize>>,
) -> Vec<usize> {
    let package = match package {
        Some(package) if package.contains(&cpu) => package,
        // No topology: only the CPU itself is known to be in scope.
        _ => return die.filter(|d| d.contains(&cpu)).unwrap_or(vec![cpu]),
    };

    let entries = cpumask.iter().filter(|c| package.contains(c)).count();

    if entries <= 1 {
        return package;
    }

    match die {
        Some(die) if die.contains(&cpu) => die,
        // Divided by die, but this kernel does not say which die: only the
        // CPU itself is known to be in scope.
        _ => vec![cpu],
    }
}

/// The scope of a core-scope PMU's counter opened on `cpu`: its SMT
/// siblings, itself included.
pub fn core_scope(cpu: usize, siblings: Option<Vec<usize>>) -> Vec<usize> {
    match siblings {
        Some(siblings) if siblings.contains(&cpu) => siblings,
        _ => vec![cpu],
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

    use std::collections::VecDeque;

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

    fn counter(reads: Vec<io::Result<Sample>>) -> ScopedCounter<Script> {
        let mut c = ScopedCounter::new("test".into(), 0, script(reads), vec![0, 1]);
        c.retry = Duration::from_secs(1);
        c
    }

    fn no_reopen(_: &[usize]) -> Option<Script> {
        panic!("unexpected reopen")
    }

    #[test]
    fn a_live_counter_writes_its_differences() {
        let t = Instant::now();
        let mut c = counter(vec![s(100, 10, 10), s(150, 20, 20), s(150, 30, 30)]);
        assert_eq!(c.read(t, no_reopen), None, "the first read is a baseline");
        assert_eq!(c.read(t, no_reopen), Some(50));
        // An idle domain: no energy, but still counting.
        assert_eq!(c.read(t, no_reopen), Some(0));
    }

    #[test]
    fn a_frozen_enabled_time_retires_the_counter_and_writes_nothing() {
        let t = Instant::now();
        let mut c = counter(vec![s(100, 10, 10), s(150, 20, 20), s(150, 20, 20)]);
        assert_eq!(c.read(t, no_reopen), None);
        assert_eq!(c.read(t, no_reopen), Some(50));

        // The scope is offline: the retired read writes no +0, and the reopen
        // tried at once finds no reader.
        let mut asked = None;
        let read = c.read(t, |scope| {
            asked = Some(scope.to_vec());
            None
        });
        assert_eq!(read, None);
        assert_eq!(asked, Some(vec![0, 1]), "reopened within the scope");
        assert!(!c.is_open(), "the old event is dropped");

        // No attempt before the retry interval; then one per interval.
        assert_eq!(c.read(t + Duration::from_millis(999), no_reopen), None);
        let mut attempts = 0;
        let later = t + Duration::from_secs(1);
        assert_eq!(
            c.read(later, |_| {
                attempts += 1;
                None
            }),
            None
        );
        assert_eq!(c.read(later + Duration::from_millis(500), no_reopen), None);
        assert_eq!(attempts, 1);
    }

    #[test]
    fn after_a_reopen_the_first_read_is_a_baseline_and_the_next_the_real_difference() {
        let t = Instant::now();
        let mut c = counter(vec![s(100, 10, 10), s(150, 20, 20), s(150, 20, 20)]);
        assert_eq!(c.read(t, no_reopen), None);
        assert_eq!(c.read(t, no_reopen), Some(50));
        assert_eq!(c.read(t, |_| None), None);

        // Back: the new event counts from its own zero. Its first read
        // (taken at the reopen) is the baseline, so neither the time offline
        // nor the jump from 150 to 7 is written.
        let later = t + Duration::from_secs(1);
        let reopened = script(vec![s(7, 1, 1), s(40, 11, 11), s(90, 21, 21)]);
        assert_eq!(c.read(later, move |_| Some(reopened)), None);
        assert!(c.is_open());
        assert_eq!(c.read(later, no_reopen), Some(33));
        assert_eq!(c.read(later, no_reopen), Some(50));
    }

    #[test]
    fn a_scope_already_back_is_reopened_on_the_retired_read() {
        let t = Instant::now();
        let mut c = counter(vec![s(100, 10, 10), s(100, 10, 10)]);
        assert_eq!(c.read(t, no_reopen), None);
        let reopened = script(vec![s(0, 0, 0), s(25, 10, 10)]);
        assert_eq!(c.read(t, move |_| Some(reopened)), None);
        // A baseline read with time_running 0 is still a baseline, and the
        // next read is not judged against it as retired.
        assert_eq!(c.read(t, no_reopen), Some(25));
    }

    #[test]
    fn a_counter_that_never_ran_is_not_retired() {
        let t = Instant::now();
        let mut c = counter(vec![s(0, 10, 0), s(0, 10, 0), s(0, 10, 0)]);
        assert_eq!(c.read(t, no_reopen), None);
        assert_eq!(c.read(t, no_reopen), Some(0));
        assert_eq!(c.read(t, no_reopen), Some(0));
        assert!(c.is_open());
    }

    #[test]
    fn a_failed_read_keeps_the_baseline_and_is_not_a_retirement() {
        let t = Instant::now();
        let mut c = counter(vec![
            s(100, 10, 10),
            Err(io::Error::from(io::ErrorKind::UnexpectedEof)),
            s(180, 30, 30),
        ]);
        assert_eq!(c.read(t, no_reopen), None);
        assert_eq!(c.read(t, no_reopen), None);
        assert_eq!(c.read(t, no_reopen), Some(80));
    }

    #[test]
    fn a_count_that_goes_backwards_is_rebaselined() {
        let t = Instant::now();
        let mut c = counter(vec![s(100, 10, 10), s(40, 20, 20), s(70, 30, 30)]);
        assert_eq!(c.read(t, no_reopen), None);
        assert_eq!(c.read(t, no_reopen), None);
        assert_eq!(c.read(t, no_reopen), Some(30));
    }

    #[test]
    fn a_failed_baseline_read_makes_the_next_read_the_baseline() {
        let t = Instant::now();
        let mut c = counter(vec![s(100, 10, 10), s(100, 10, 10)]);
        assert_eq!(c.read(t, no_reopen), None);
        let reopened = script(vec![
            Err(io::Error::from(io::ErrorKind::UnexpectedEof)),
            s(5, 5, 5),
            s(9, 9, 9),
        ]);
        assert_eq!(c.read(t, move |_| Some(reopened)), None);
        assert_eq!(c.read(t, no_reopen), None);
        assert_eq!(c.read(t, no_reopen), Some(4));
    }

    // --- target selection ---

    fn range(r: std::ops::RangeInclusive<usize>) -> Vec<usize> {
        r.collect()
    }

    #[test]
    fn a_two_die_package_reopens_on_its_own_die() {
        // Intel, two dies per package: the cpumask names one CPU per die.
        let mask = [0, 28];
        let scope = package_scope(28, &mask, Some(range(28..=55)), Some(range(0..=55)));
        assert_eq!(scope, range(28..=55), "die scope: two entries in the package");

        // Die 1 offline and back; the kernel named CPU 30 its reader.
        assert_eq!(reopen_target(&[0, 30], &scope), Some(30));
        // Die 1 still offline: die 0's reader is not taken for it.
        assert_eq!(reopen_target(&[0], &scope), None);
    }

    #[test]
    fn a_package_scope_pmu_reopens_anywhere_in_the_package() {
        // AMD RAPL, two packages of two dies each: one entry per package.
        let mask = [0, 16];
        let scope = package_scope(0, &mask, Some(range(0..=7)), Some(range(0..=15)));
        assert_eq!(scope, range(0..=15), "package scope: one entry per package");

        // Package 0 offline and back with its reader in the other die.
        assert_eq!(reopen_target(&[8, 16], &scope), Some(8));
    }

    #[test]
    fn a_scope_still_wholly_offline_has_no_target() {
        let scope = package_scope(64, &[0, 64], Some(range(64..=127)), Some(range(64..=127)));
        assert_eq!(reopen_target(&[0], &scope), None);
        assert_eq!(reopen_target(&[], &scope), None);
    }

    #[test]
    fn a_reopened_counter_keeps_its_startup_index() {
        // Two packages, readers 0 and 64; package 1 is ordinal 1.
        let mask = [0, 64];
        let scope = package_scope(64, &mask, Some(range(64..=127)), Some(range(64..=127)));
        let t = Instant::now();
        let mut c = ScopedCounter::new(
            "test".into(),
            1,
            script(vec![s(100, 10, 10), s(100, 10, 10)]),
            scope,
        );
        assert_eq!(c.read(t, no_reopen), None);

        // Package 0 is now offline and package 1 back: the cpumask is `64`,
        // in which 64 is at position 0. The counter still writes index 1.
        let now_mask = [64];
        let mut target = None;
        let read = c.read(t, |scope| {
            target = reopen_target(&now_mask, scope);
            target.map(|_| script(vec![s(0, 1, 1), s(10, 2, 2)]))
        });
        assert_eq!(read, None);
        assert_eq!(target, Some(64));
        assert_eq!(c.read(t, no_reopen), Some(10));
        assert_eq!(c.index(), 1);
    }

    #[test]
    fn a_core_with_smt_off_reopens_only_on_itself() {
        let scope = core_scope(5, Some(vec![5]));
        assert_eq!(scope, [5]);
        // Core 5 still offline: the other cores' readers are not taken.
        assert_eq!(reopen_target(&[0, 1, 2, 3, 4, 6, 7], &scope), None);
        assert_eq!(reopen_target(&[0, 1, 2, 3, 4, 5, 6, 7], &scope), Some(5));
    }

    #[test]
    fn a_core_with_smt_reopens_on_whichever_thread_reads_it() {
        let scope = core_scope(4, Some(vec![4, 36]));
        assert_eq!(reopen_target(&[0, 2, 36], &scope), Some(36));
    }

    #[test]
    fn missing_topology_falls_back_to_the_cpu_itself() {
        assert_eq!(core_scope(3, None), [3]);
        assert_eq!(core_scope(3, Some(vec![4, 5])), [3]);
        assert_eq!(package_scope(3, &[3], None, None), [3]);
        // A kernel without die_cpus_list: package scope.
        assert_eq!(package_scope(3, &[0], None, Some(range(0..=7))), range(0..=7));
        // Two entries in the package but no die list: not the package, which
        // holds the other die's reader.
        assert_eq!(package_scope(0, &[0, 4], None, Some(range(0..=7))), [0]);
    }
}
