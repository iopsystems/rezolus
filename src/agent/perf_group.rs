//! A per-CPU perf event group that is reopened after its CPU goes offline and
//! comes back.
//!
//! # What the kernel does on CPU hotplug
//!
//! When a CPU goes offline, `perf_event_exit_cpu_context()` (kernel/events/
//! core.c) calls `__perf_remove_from_context(event, ..., DETACH_GROUP)` on
//! every event in that CPU's context. Each event is set to
//! `PERF_EVENT_STATE_OFF`, detached from its group (every member becomes a
//! singleton) and removed from the context's event list. When the CPU comes
//! back, `perf_event_init_cpu()` only marks the context online again: nothing
//! re-adds the removed events. `PERF_EVENT_IOC_ENABLE` does not help either:
//! it sets the state to `INACTIVE`, but the event is no longer in the
//! context's groups, so it is never scheduled. The open fd stays valid and a
//! read returns the count it had at the moment the CPU went offline, with
//! `time_enabled` and `time_running` frozen. Opening an event on an offline
//! CPU fails with `ENODEV` (`perf_event_open` checks `cpuctx->online`).
//!
//! PMUs with a scope wider than one CPU (uncore, RAPL, C-state, the i915
//! PMU) migrate their events to another CPU with `perf_pmu_migrate_context()`
//! before the context is torn down, so their events survive unless every CPU
//! of the scope goes offline. The core PMU and the `msr` PMU have no such
//! migration.
//!
//! # What this module does
//!
//! [`PerfGroup`] owns one CPU's group and the closure that opened it. Each
//! read checks for the signature above: a member missing from the group read
//! (detached), or `time_enabled` unchanged since the previous read of a group
//! that had run. Either means the kernel has stopped the group for good, so
//! the group is closed and opened again: at once if its CPU is online, and
//! otherwise at the first read at least [`RETRY_INTERVAL`] later that finds
//! the CPU online.
//!
//! A reopened event counts from zero. The published values are cumulative
//! counters, so each member keeps an offset: the old event's final count is
//! added to it when the group is retired, and every later read publishes
//! `offset + count`. The published series does not go backwards. It is flat
//! while the CPU is offline and until the group is reopened. The retry timer
//! and the online-CPU copy are each up to [`RETRY_INTERVAL`] old, and
//! refreshes land on either side of the timer, so that can be about two
//! [`RETRY_INTERVAL`]s plus two refreshes after the CPU returns.
//!
//! Only groups that opened at startup are reopened. A CPU that was offline
//! when the sampler started is left out and never retried.
//!
//! A pinned group in `PERF_EVENT_STATE_ERROR` (it lost its counters) is not
//! retired: the kernel's `__perf_read` returns 0 bytes for it, so the read
//! fails rather than returning frozen times. Such a read is logged once and
//! publishes nothing.
//!
//! Steady-state cost: none beyond the group read the samplers already did.
//! While a group is closed, each read checks a process-wide copy of
//! `/sys/devices/system/cpu/online` (read at most once per
//! [`RETRY_INTERVAL`] for the whole agent), and calls `perf_event_open` only
//! when that copy lists the CPU.

use std::io;
use std::time::{Duration, Instant};
use tracing::debug;

/// How long a closed group waits between reopen attempts.
pub const RETRY_INTERVAL: Duration = Duration::from_secs(1);

/// What one group read means. Pure; see [`judge`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Judgement {
    /// The group has never been placed on the PMU since it was enabled
    /// (`time_running == 0`).
    NeverRan,
    /// The group ran, and is still enabled, but has stopped running.
    Stalled,
    /// A live measurement.
    Live,
    /// The kernel has stopped the group for good: it was detached, or its
    /// enabled time stopped advancing after it had run (CPU offline). The
    /// values read are the final counts; the group must be reopened.
    Retired,
}

/// Classify one group read.
///
/// `complete` is false when a member was missing from the group read, which
/// happens only after the kernel detached the group (`DETACH_GROUP` on CPU
/// offline). `prev` is the `(time_enabled, time_running)` of the previous read
/// of this same group (`None` for the first read after an open).
///
/// A group that is still enabled has `time_enabled` advancing between two
/// reads, whether or not it is running. It stops when the event is `OFF`,
/// which is what CPU offline leaves it in. A group that never ran is not
/// retired, so an event that is never scheduled is reported rather than
/// reopened on every read.
pub fn judge(
    complete: bool,
    time_enabled: u64,
    time_running: u64,
    prev: Option<(u64, u64)>,
) -> Judgement {
    if !complete {
        return Judgement::Retired;
    }

    if time_running == 0 {
        return Judgement::NeverRan;
    }

    if let Some((prev_enabled, prev_running)) = prev {
        if time_enabled == prev_enabled {
            return Judgement::Retired;
        }

        if time_running == prev_running {
            return Judgement::Stalled;
        }
    }

    Judgement::Live
}

/// Per-member offsets that keep a cumulative counter monotonic across
/// reopens.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Offsets {
    base: Vec<u64>,
}

impl Offsets {
    pub fn new(members: usize) -> Self {
        Self {
            base: vec![0; members],
        }
    }

    /// The published values for raw counts read from the current events.
    pub fn apply(&self, raw: &[u64], out: &mut Vec<u64>) {
        out.clear();
        out.extend(
            self.base
                .iter()
                .zip(raw.iter())
                .map(|(base, raw)| base.wrapping_add(*raw)),
        );
    }

    /// Fold the final counts of events that are being closed into the base,
    /// so the next event's counts continue from them.
    pub fn retire(&mut self, final_raw: &[u64]) {
        for (base, raw) in self.base.iter_mut().zip(final_raw.iter()) {
            *base = base.wrapping_add(*raw);
        }
    }
}

/// The scheduling times of one group read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Times {
    pub time_enabled: u64,
    pub time_running: u64,
}

/// An open group's events: on Linux, `Vec<perf_event::Counter>` with the
/// leader first.
pub trait Members: Send {
    fn len(&self) -> usize;

    /// Read the group. `raw` is filled with one entry per member, in open
    /// order: `None` for a member whose value could not be read.
    fn read(&mut self, raw: &mut Vec<Option<u64>>) -> io::Result<(Times, bool)>;
}

/// Opens one CPU's group, enabled.
pub type Opener<M> = Box<dyn FnMut(usize) -> io::Result<M> + Send>;

/// Called with each newly opened group, for state that refers to its events
/// by fd (a BPF perf event array).
pub type OnOpen<M> = Box<dyn FnMut(usize, &M) + Send>;

/// Whether a closed group's CPU is worth an open attempt now.
pub type Gate = Box<dyn FnMut(usize) -> bool + Send>;

enum State<M> {
    Open {
        members: M,
        prev: Option<(u64, u64)>,
    },
    Closed {
        next_attempt: Instant,
    },
}

/// One read of a [`PerfGroup`].
pub struct GroupRead<'a> {
    pub judgement: Judgement,
    /// Cumulative values, one per member in open order, offsets applied.
    pub values: &'a [u64],
}

/// One CPU's perf event group; see the module docs.
pub struct PerfGroup<M: Members> {
    name: &'static str,
    cpu: usize,
    len: usize,
    opener: Opener<M>,
    on_open: Option<OnOpen<M>>,
    gate: Gate,
    retry: Duration,
    state: State<M>,
    offsets: Offsets,
    read: Vec<Option<u64>>,
    /// The current events' last raw counts, used for a member whose own read
    /// fails, so a failed read never folds 0 into the offsets.
    raw: Vec<u64>,
    values: Vec<u64>,
    reopened: bool,
    /// The last read of the open group failed.
    read_failing: bool,
}

impl<M: Members> PerfGroup<M> {
    /// Open the group on `cpu`; an error leaves the CPU out. `gate` says
    /// whether a CPU is online, and is asked before every reopen attempt.
    pub fn new(
        name: &'static str,
        cpu: usize,
        mut opener: Opener<M>,
        gate: Gate,
    ) -> io::Result<Self> {
        let members = opener(cpu)?;
        let len = members.len();
        if len == 0 {
            return Err(io::Error::other("a perf group needs at least one event"));
        }

        Ok(Self {
            name,
            cpu,
            len,
            opener,
            on_open: None,
            gate,
            retry: RETRY_INTERVAL,
            state: State::Open {
                members,
                prev: None,
            },
            offsets: Offsets::new(len),
            read: Vec::with_capacity(len),
            raw: vec![0; len],
            values: Vec::with_capacity(len),
            reopened: false,
            read_failing: false,
        })
    }

    /// Run `on_open` on the current events now and after every reopen.
    pub fn on_open(mut self, mut on_open: OnOpen<M>) -> Self {
        if let State::Open { members, .. } = &self.state {
            on_open(self.cpu, members);
        }
        self.on_open = Some(on_open);
        self
    }

    pub fn cpu(&self) -> usize {
        self.cpu
    }

    /// The current events, while the group is open.
    pub fn members(&self) -> Option<&M> {
        match &self.state {
            State::Open { members, .. } => Some(members),
            State::Closed { .. } => None,
        }
    }

    /// Whether the group was reopened since the last call. Lets a caller
    /// redo per-open work of its own, such as pinning a thread.
    pub fn take_reopened(&mut self) -> bool {
        std::mem::take(&mut self.reopened)
    }

    /// Whether the last read of the open group failed. A pinned group the
    /// kernel could not place is in the `ERROR` state, and its group read
    /// returns no data.
    pub fn read_failing(&self) -> bool {
        self.read_failing
    }

    /// Read the group. `None` when it is closed, or the read failed.
    pub fn read(&mut self) -> Option<GroupRead<'_>> {
        if let State::Closed { next_attempt } = self.state {
            if Instant::now() < next_attempt {
                return None;
            }
            // A reopened group is read from the next refresh on: read at
            // once, its `time_running` could still be 0 and be reported as
            // never scheduled.
            self.attempt_reopen();
            return None;
        }

        let State::Open { members, prev } = &mut self.state else {
            return None;
        };

        let (times, complete) = match members.read(&mut self.read) {
            Ok(read) => {
                self.read_failing = false;
                read
            }
            Err(e) => {
                if !self.read_failing {
                    self.read_failing = true;
                    debug!("{}: CPU{} perf group read failed: {e}", self.name, self.cpu);
                }
                return None;
            }
        };

        for (raw, read) in self.raw.iter_mut().zip(self.read.iter()) {
            if let Some(read) = read {
                *raw = *read;
            }
        }

        let judgement = judge(complete, times.time_enabled, times.time_running, *prev);
        *prev = Some((times.time_enabled, times.time_running));

        self.offsets.apply(&self.raw, &mut self.values);

        if judgement == Judgement::Retired {
            debug!(
                "{}: CPU{} perf group stopped counting (CPU offline?); reopening",
                self.name, self.cpu
            );
            self.offsets.retire(&self.raw);
            // Reopen now if the CPU is already back, so the next read
            // continues without a gap. The retired read's values (the final
            // counts) are returned either way.
            self.attempt_reopen();
        }

        Some(GroupRead {
            judgement,
            values: &self.values,
        })
    }

    /// Close the group (if open) and try to open it again when its CPU is
    /// online; otherwise wait [`RETRY_INTERVAL`].
    fn attempt_reopen(&mut self) {
        let retry_at = Instant::now() + self.retry;

        // Drop the old events first: the kernel frees them once nothing
        // (this fd, a BPF array entry) refers to them.
        self.state = State::Closed {
            next_attempt: retry_at,
        };

        if !(self.gate)(self.cpu) {
            return;
        }

        match (self.opener)(self.cpu) {
            Ok(members) if members.len() == self.len => {
                debug!("{}: reopened the perf group on CPU{}", self.name, self.cpu);
                if let Some(on_open) = self.on_open.as_mut() {
                    on_open(self.cpu, &members);
                }
                self.state = State::Open {
                    members,
                    prev: None,
                };
                self.raw.iter_mut().for_each(|raw| *raw = 0);
                self.reopened = true;
            }
            Ok(members) => {
                debug!(
                    "{}: reopened {} of {} perf events on CPU{}; retrying",
                    self.name,
                    members.len(),
                    self.len,
                    self.cpu
                );
            }
            Err(e) => {
                debug!(
                    "{}: could not reopen the perf group on CPU{}: {e}",
                    self.name, self.cpu
                );
            }
        }
    }
}

#[cfg(target_os = "linux")]
pub use linux::*;

#[cfg(target_os = "linux")]
mod linux {
    use super::*;

    use perf_event::Counter;

    use std::sync::Mutex;

    /// A group opened with `ReadFormat::GROUP | TOTAL_TIME_ENABLED |
    /// TOTAL_TIME_RUNNING` on the leader, which comes first.
    impl Members for Vec<Counter> {
        fn len(&self) -> usize {
            Vec::len(self)
        }

        fn read(&mut self, raw: &mut Vec<Option<u64>>) -> io::Result<(Times, bool)> {
            let Some(leader) = self.first_mut() else {
                return Err(io::Error::other("empty perf group"));
            };
            let data = leader.read_group()?;

            let times = match (data.time_enabled(), data.time_running()) {
                (Some(enabled), Some(running)) => Times {
                    time_enabled: enabled.as_nanos() as u64,
                    time_running: running.as_nanos() as u64,
                },
                _ => return Err(io::Error::other("read_format lacks the group times")),
            };

            // A member absent from the group read was detached from the group
            // by the kernel; its own fd still reads its final count.
            let mut complete = true;
            raw.clear();
            for counter in self.iter_mut() {
                raw.push(match data.get(counter) {
                    Some(entry) => Some(entry.value()),
                    None => {
                        complete = false;
                        counter.read().ok()
                    }
                });
            }

            Ok((times, complete))
        }
    }

    /// A Linux CPU's perf event group.
    pub type CpuGroup = PerfGroup<Vec<Counter>>;

    impl CpuGroup {
        /// Open the group on `cpu`, reopening it after hotplug while
        /// [`cpu_online`] lists the CPU.
        pub fn open(
            name: &'static str,
            cpu: usize,
            opener: Opener<Vec<Counter>>,
        ) -> io::Result<Self> {
            Self::new(name, cpu, opener, Box::new(cpu_online))
        }
    }

    /// Whether `cpu` is online, by a process-wide copy of
    /// `/sys/devices/system/cpu/online` that is read again when it is older
    /// than [`RETRY_INTERVAL`]. An unreadable file counts every CPU online,
    /// so the open attempt decides.
    pub fn cpu_online(cpu: usize) -> bool {
        static ONLINE: Mutex<Option<(Instant, Option<Vec<usize>>)>> = Mutex::new(None);

        let mut online = ONLINE.lock().unwrap_or_else(|e| e.into_inner());
        let now = Instant::now();
        let stale = match &*online {
            Some((read_at, _)) => now.duration_since(*read_at) >= RETRY_INTERVAL,
            None => true,
        };
        if stale {
            let cpus = std::fs::read_to_string("/sys/devices/system/cpu/online")
                .ok()
                .and_then(|s| crate::agent::pmu::parse_cpu_list(&s));
            *online = Some((now, cpus));
        }

        match &*online {
            Some((_, Some(cpus))) => cpus.binary_search(&cpu).is_ok(),
            _ => true,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::collections::VecDeque;
    use std::sync::{Arc, Mutex};

    // --- judge ---

    /// A working group on a healthy PMU: fully scheduled for the whole
    /// window. Measured shape on bare metal (Threadripper 1950X): count 3.5e9,
    /// time_enabled == time_running.
    #[test]
    fn fully_scheduled_group_is_live() {
        assert_eq!(judge(true, 986_862_857, 986_862_857, None), Judgement::Live);
    }

    /// A `pinned` group that could not be placed. Measured shape for `cycles`
    /// on both a KVM guest and bare metal: everything zero. Publishing this
    /// would present "no free PMU counter" as a real measurement of zero.
    #[test]
    fn never_scheduled_group_is_never_ran() {
        assert_eq!(judge(true, 0, 0, None), Judgement::NeverRan);
        // time_running == 0 means never placed, however long it was enabled.
        assert_eq!(judge(true, 1_000_000_000, 0, None), Judgement::NeverRan);
        // Frozen at zero running time: reported, not reopened in a loop.
        assert_eq!(judge(true, 7, 0, Some((7, 0))), Judgement::NeverRan);
    }

    /// Both clocks advancing is the normal case and must not be mistaken for a
    /// stall, including when the count itself does not move (an idle CPU
    /// retires nothing but the counter is still measuring).
    #[test]
    fn idle_but_scheduled_group_is_live_not_stalled() {
        let prev = Some((1_000_000_000, 1_000_000_000));
        assert_eq!(
            judge(true, 2_000_000_000, 2_000_000_000, prev),
            Judgement::Live
        );
    }

    /// A guest whose PMU is advertised but does not count reports itself fully
    /// scheduled while retiring 395 instructions per second. This rule cannot
    /// detect that; it is recorded here so the limitation is explicit rather
    /// than assumed covered. Detecting it needs a busy-time reference (#1036).
    #[test]
    fn fake_vpmu_is_not_detected_by_time_alone() {
        assert_eq!(
            judge(true, 1_027_487_719, 1_027_487_719, None),
            Judgement::Live
        );
    }

    #[test]
    fn a_detached_group_is_retired() {
        // DETACH_GROUP on CPU offline: a member is missing from the group read.
        assert_eq!(judge(false, 10, 10, Some((5, 5))), Judgement::Retired);
        assert_eq!(judge(false, 10, 10, None), Judgement::Retired);
    }

    #[test]
    fn frozen_enabled_time_after_running_is_retired() {
        // State OFF: neither time advances.
        assert_eq!(judge(true, 100, 90, Some((100, 90))), Judgement::Retired);
    }

    #[test]
    fn enabled_but_not_running_is_stalled() {
        assert_eq!(judge(true, 200, 90, Some((100, 90))), Judgement::Stalled);
    }

    #[test]
    fn advancing_times_are_live() {
        assert_eq!(judge(true, 200, 190, Some((100, 90))), Judgement::Live);
        assert_eq!(judge(true, 200, 190, None), Judgement::Live);
    }

    // --- Offsets ---

    #[test]
    fn offsets_keep_the_published_counter_monotonic_across_a_reopen() {
        let mut offsets = Offsets::new(2);
        let mut out = Vec::new();

        offsets.apply(&[1_000, 400], &mut out);
        assert_eq!(out, [1_000, 400]);

        // CPU offline: the retired read carries the final counts.
        offsets.apply(&[1_500, 600], &mut out);
        assert_eq!(out, [1_500, 600]);
        offsets.retire(&[1_500, 600]);

        // The reopened events count from zero.
        offsets.apply(&[0, 0], &mut out);
        assert_eq!(out, [1_500, 600]);
        offsets.apply(&[250, 100], &mut out);
        assert_eq!(out, [1_750, 700]);

        // A second cycle adds to the first.
        offsets.retire(&[300, 120]);
        offsets.apply(&[10, 5], &mut out);
        assert_eq!(out, [1_810, 725]);
    }

    // --- PerfGroup ---

    type Step = io::Result<(Times, bool, Vec<Option<u64>>)>;

    /// A group whose reads are scripted, one step per read.
    struct Script {
        len: usize,
        steps: VecDeque<Step>,
    }

    impl Members for Script {
        fn len(&self) -> usize {
            self.len
        }

        fn read(&mut self, raw: &mut Vec<Option<u64>>) -> io::Result<(Times, bool)> {
            let (times, complete, values) = self.steps.pop_front().expect("unscripted read")?;
            raw.clear();
            raw.extend(values);
            Ok((times, complete))
        }
    }

    fn live(te: u64, values: &[u64]) -> Step {
        Ok((
            Times {
                time_enabled: te,
                time_running: te,
            },
            true,
            values.iter().copied().map(Some).collect(),
        ))
    }

    /// The group as the kernel leaves it after CPU offline: detached, times
    /// frozen, members read through their own fds.
    fn detached(te: u64, values: &[Option<u64>]) -> Step {
        Ok((
            Times {
                time_enabled: te,
                time_running: te,
            },
            false,
            values.to_vec(),
        ))
    }

    /// The opens a test allows, in order: each is a script or an open error.
    type Opens = Arc<Mutex<VecDeque<io::Result<Script>>>>;

    fn group(
        opens: Vec<io::Result<Script>>,
        online: Arc<Mutex<bool>>,
    ) -> (PerfGroup<Script>, Opens) {
        let opens: Opens = Arc::new(Mutex::new(opens.into()));
        let source = opens.clone();
        let opener: Opener<Script> =
            Box::new(move |_| source.lock().unwrap().pop_front().expect("unexpected open"));
        let gate: Gate = Box::new(move |_| *online.lock().unwrap());
        let mut group = PerfGroup::new("test", 3, opener, gate).expect("first open");
        group.retry = Duration::ZERO;
        (group, opens)
    }

    fn script(steps: Vec<Step>) -> io::Result<Script> {
        Ok(Script {
            len: 2,
            steps: steps.into(),
        })
    }

    fn values(group: &mut PerfGroup<Script>) -> Option<(Judgement, Vec<u64>)> {
        group.read().map(|r| (r.judgement, r.values.to_vec()))
    }

    #[test]
    fn an_offlined_group_is_reopened_and_continues_from_its_final_counts() {
        let online = Arc::new(Mutex::new(true));
        let (mut group, opens) = group(
            vec![
                script(vec![
                    live(10, &[100, 50]),
                    live(20, &[200, 80]),
                    // Offline: the instructions member's own read failed,
                    // so its last value is kept rather than 0.
                    detached(25, &[Some(250), None]),
                ]),
                script(vec![live(5, &[10, 4]), live(9, &[30, 9])]),
            ],
            online,
        );

        assert_eq!(values(&mut group), Some((Judgement::Live, vec![100, 50])));
        assert_eq!(values(&mut group), Some((Judgement::Live, vec![200, 80])));
        assert_eq!(
            values(&mut group),
            Some((Judgement::Retired, vec![250, 80]))
        );
        assert!(group.take_reopened(), "reopened at once: the CPU is online");
        assert!(!group.take_reopened());
        assert_eq!(values(&mut group), Some((Judgement::Live, vec![260, 84])));
        assert_eq!(values(&mut group), Some((Judgement::Live, vec![280, 89])));
        assert!(opens.lock().unwrap().is_empty());
    }

    #[test]
    fn a_closed_group_waits_for_its_cpu_and_retries_failed_opens() {
        let online = Arc::new(Mutex::new(false));
        let (mut group, opens) = group(
            vec![
                script(vec![live(10, &[100, 50]), live(10, &[120, 60])]),
                Err(io::Error::from_raw_os_error(libc::ENODEV)),
                script(vec![live(5, &[1, 1])]),
            ],
            online.clone(),
        );

        assert_eq!(values(&mut group), Some((Judgement::Live, vec![100, 50])));
        // time_enabled frozen: retired, and not reopened while offline.
        assert_eq!(
            values(&mut group),
            Some((Judgement::Retired, vec![120, 60]))
        );
        assert_eq!(values(&mut group), None);
        assert_eq!(values(&mut group), None);
        assert_eq!(opens.lock().unwrap().len(), 2, "no open while offline");

        *online.lock().unwrap() = true;
        // The first attempt fails; the group stays closed.
        assert_eq!(values(&mut group), None);
        assert!(!group.take_reopened());
        // The next succeeds; the group is read from the following refresh.
        assert_eq!(values(&mut group), None);
        assert!(group.take_reopened());
        assert_eq!(values(&mut group), Some((Judgement::Live, vec![121, 61])));
    }

    #[test]
    fn a_group_with_no_events_is_refused() {
        let opener: Opener<Script> = Box::new(|_| {
            Ok(Script {
                len: 0,
                steps: VecDeque::new(),
            })
        });
        assert!(PerfGroup::new("test", 0, opener, Box::new(|_| true)).is_err());
    }

    #[test]
    fn a_reopened_group_detached_before_its_first_read_folds_nothing_twice() {
        let (mut group, _opens) = group(
            vec![
                script(vec![
                    live(10, &[100, 50]),
                    detached(12, &[Some(110), Some(55)]),
                ]),
                // Offline again before the new group's first read, and the
                // second member's own read fails: its count is 0, not 55.
                script(vec![detached(3, &[Some(7), None])]),
                script(vec![live(4, &[2, 1])]),
            ],
            Arc::new(Mutex::new(true)),
        );

        assert_eq!(values(&mut group), Some((Judgement::Live, vec![100, 50])));
        assert_eq!(
            values(&mut group),
            Some((Judgement::Retired, vec![110, 55]))
        );
        assert_eq!(
            values(&mut group),
            Some((Judgement::Retired, vec![117, 55]))
        );
        assert_eq!(values(&mut group), Some((Judgement::Live, vec![119, 56])));
    }

    #[test]
    fn a_reopen_with_a_different_member_count_stays_closed() {
        let (mut group, opens) = group(
            vec![
                script(vec![live(10, &[100, 50]), live(10, &[100, 50])]),
                Ok(Script {
                    len: 1,
                    steps: VecDeque::new(),
                }),
                script(vec![live(4, &[2, 1])]),
            ],
            Arc::new(Mutex::new(true)),
        );

        assert_eq!(values(&mut group), Some((Judgement::Live, vec![100, 50])));
        assert_eq!(
            values(&mut group),
            Some((Judgement::Retired, vec![100, 50]))
        );
        assert!(!group.take_reopened(), "a one-member group is not taken");
        assert_eq!(values(&mut group), None);
        assert!(group.take_reopened());
        assert!(opens.lock().unwrap().is_empty());
        assert_eq!(values(&mut group), Some((Judgement::Live, vec![102, 51])));
    }

    #[test]
    fn a_group_that_never_ran_or_cannot_be_read_is_not_reopened() {
        let never = || {
            Ok((
                Times {
                    time_enabled: 7,
                    time_running: 0,
                },
                true,
                vec![Some(0), Some(0)],
            ))
        };
        let (mut group, _opens) = group(
            vec![script(vec![
                never(),
                never(),
                // PERF_EVENT_STATE_ERROR: the read returns 0 bytes.
                Err(io::Error::from(io::ErrorKind::UnexpectedEof)),
                Err(io::Error::from(io::ErrorKind::UnexpectedEof)),
            ])],
            Arc::new(Mutex::new(true)),
        );

        assert_eq!(values(&mut group), Some((Judgement::NeverRan, vec![0, 0])));
        assert_eq!(values(&mut group), Some((Judgement::NeverRan, vec![0, 0])));
        assert!(!group.read_failing());
        assert_eq!(values(&mut group), None);
        assert!(
            group.read_failing(),
            "a failed read is visible to the caller"
        );
        assert_eq!(values(&mut group), None);
        assert!(group.read_failing());
        // An open here would panic: the opener has no more opens.
        assert!(!group.take_reopened());
    }
}
