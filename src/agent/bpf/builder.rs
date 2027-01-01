use super::*;
use crate::agent::*;
use crate::{error, warn};
use tracing::trace;

use libbpf_rs::skel::{OpenSkel, Skel, SkelBuilder};
use libbpf_rs::{MapCore, MapFlags, OpenObject, PrintLevel, RingBuffer, RingBufferBuilder};
use metriken::group::SlotIdentity;
use metriken::{CounterGroup, LazyCounter, RwLockCounterHistogram};

use crate::agent::perf_group::{CpuGroup, Judgement, Opener};
use crate::agent::timing::AcquisitionGroup;
use perf_event::ReadFormat;

use std::collections::HashMap;
use std::collections::HashSet;
use std::mem::MaybeUninit;
use std::os::fd::{AsFd, AsRawFd};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{sync_channel, SyncSender};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::Duration;

/// Group a flat, ordered list of `(item, group)` pairs into batches of
/// same-group items, by the group's POINTER identity (not any name or
/// value equality — see [`crate::agent::timing::AcquisitionGroup`], which
/// has no `PartialEq`; two different `AcquisitionGroup` statics are always
/// distinct even if they happened to share a `name`). Two pairs land in
/// the same batch iff they name literally the same `&'static
/// AcquisitionGroup`, regardless of how far apart they are in `items` —
/// this is what lets `BpfBuilder::histogram` registrations for a
/// multi-member family (e.g. syscall_latency's op-class histograms)
/// merge into one `HistogramBatch` (see `histogram.rs`) even though each
/// is registered by its own `.histogram()` call, not one
/// `.histograms(group, vec![...])` call.
///
/// Batch order is first-appearance order (the first pair naming a given
/// group determines where that group's batch sits in the output); within
/// a batch, member order is registration order. Pure grouping logic, no
/// I/O — generic over the item type so it's unit-testable without a real
/// BPF skeleton (see the `tests` module below); `Histogram`/`HistogramBatch`
/// construction (which DOES need a live skeleton) happens at the call site
/// in [`Builder::build`], not in here.
fn batch_by_group<T>(
    items: Vec<(T, &'static AcquisitionGroup)>,
) -> Vec<(&'static AcquisitionGroup, Vec<T>)> {
    let mut batches: Vec<(&'static AcquisitionGroup, Vec<T>)> = Vec::new();
    for (item, group) in items {
        match batches
            .iter_mut()
            .find(|(batch_group, _)| std::ptr::eq(*batch_group, group))
        {
            Some((_, members)) => members.push(item),
            None => batches.push((group, vec![item])),
        }
    }
    batches
}

/// Copy [`cgroup_shard_table`] into `cgroup_shard_of_cpu` in the object's
/// `.rodata`, found through the object's BTF. A program without the variable
/// is left alone.
fn write_cgroup_shard_table(object: &mut OpenObject) -> Result<(), String> {
    use libbpf_rs::btf::types::{DataSec, Var};
    use libbpf_rs::{AsRawLibbpf, Btf};

    let place = {
        // SAFETY: the pointer is the open object's own, and the BTF borrowed
        // from it is dropped at the end of this block, before the maps are
        // borrowed mutably.
        let raw = unsafe { object.as_libbpf_object().as_ref() };
        let Some(btf) = Btf::from_bpf_object(raw).map_err(|e| e.to_string())? else {
            return Ok(());
        };
        let Some(section) = btf.type_by_name::<DataSec>(".rodata") else {
            return Ok(());
        };
        let found = section
            .iter()
            .find(|info| {
                btf.type_by_id::<Var>(info.ty)
                    .and_then(|var| var.name())
                    .is_some_and(|name| name == "cgroup_shard_of_cpu")
            })
            .map(|info| (info.offset as usize, info.size));
        found
    };
    let Some((offset, size)) = place else {
        return Ok(());
    };
    if size != CGROUP_SHARD_TABLE {
        return Err(format!(
            "cgroup_shard_of_cpu is {size} bytes, expected {CGROUP_SHARD_TABLE}"
        ));
    }
    let table = cgroup_shard_table();
    for mut map in object.maps_mut() {
        if !map.name().to_string_lossy().ends_with(".rodata") {
            continue;
        }
        let Some(data) = map.initial_value_mut() else {
            return Err("the .rodata map has no initial value".to_string());
        };
        let Some(dest) = data.get_mut(offset..offset + size) else {
            return Err("cgroup_shard_of_cpu lies outside .rodata".to_string());
        };
        dest.copy_from_slice(table);
        return Ok(());
    }
    Err("no .rodata map for cgroup_shard_of_cpu".to_string())
}

#[cfg(test)]
mod batch_by_group_tests {
    use super::*;

    static GROUP_A: AcquisitionGroup = AcquisitionGroup::new("batch_test", "a");
    static GROUP_B: AcquisitionGroup = AcquisitionGroup::new("batch_test", "b");

    /// Non-consecutive registrations naming the SAME group (by pointer)
    /// merge into one batch, preserving member order — the exact shape
    /// `syscall_latency`'s `.histogram()` calls rely on: every call
    /// names `&LATENCIES_ACQ`, and they must all land in one batch stamped
    /// once, not once per call.
    #[test]
    fn non_consecutive_same_group_registrations_merge_preserving_order() {
        let items = vec![
            ("one", &GROUP_A),
            ("two", &GROUP_B),
            ("three", &GROUP_A),
            ("four", &GROUP_A),
        ];

        let batches = batch_by_group(items);

        assert_eq!(batches.len(), 2, "two distinct groups, two batches");

        let (group, members) = &batches[0];
        assert!(std::ptr::eq(*group, &GROUP_A), "first batch is GROUP_A");
        assert_eq!(
            members,
            &["one", "three", "four"],
            "GROUP_A's members merge in registration order, even though \
             GROUP_B's registration split them"
        );

        let (group, members) = &batches[1];
        assert!(std::ptr::eq(*group, &GROUP_B), "second batch is GROUP_B");
        assert_eq!(members, &["two"]);
    }

    /// Distinct groups never merge, even a single-member "family of one"
    /// (e.g. tcp_packet_latency's lone histogram) — each keeps its own
    /// batch.
    #[test]
    fn distinct_groups_do_not_merge() {
        let items = vec![("a", &GROUP_A), ("b", &GROUP_B)];

        let batches = batch_by_group(items);

        assert_eq!(batches.len(), 2);
        assert_eq!(batches[0].1, &["a"]);
        assert_eq!(batches[1].1, &["b"]);
    }

    /// A single group's registrations, even just one, all land in exactly
    /// one batch — the degenerate "family of one" case every
    /// single-histogram sampler (tcp_packet_latency) hits.
    #[test]
    fn single_group_single_item_is_one_batch_of_one() {
        let items = vec![("only", &GROUP_A)];

        let batches = batch_by_group(items);

        assert_eq!(batches.len(), 1);
        assert!(std::ptr::eq(batches[0].0, &GROUP_A));
        assert_eq!(batches[0].1, &["only"]);
    }
}

pub struct BpfProgStats {
    pub run_time: &'static LazyCounter,
    pub run_count: &'static LazyCounter,
    /// `rezolus_bpf_recursion_misses`, one slot per program. See
    /// `agent::recursion_misses`.
    pub recursion_misses: &'static CounterGroup,
    /// The slotted group `recursion_misses` belongs to, stamped around the
    /// refresh's `bpf_prog_get_info_by_fd` calls.
    pub programs: &'static AcquisitionGroup,
}

/// The size of `bpf_prog_info` up to and including `recursion_misses`. The
/// kernel copies at most the `bpf_prog_info` it knows and writes the length
/// it copied back, so a shorter length means a kernel older than 5.12, which
/// has no such field: the zero left there is not a reading.
const RECURSION_MISSES_END: u32 = (std::mem::offset_of!(
    libbpf_sys::bpf_prog_info,
    recursion_misses
) + std::mem::size_of::<u64>()) as u32;

/// A program's `recursion_misses` from one `bpf_prog_get_info_by_fd` call:
/// `None` when the call failed, the kernel's `bpf_prog_info` (its length
/// `len`) ends before the field, or the kernel (its `release`) does not count
/// the skips of a program of this `prog_type`
/// (`recursion_misses::misses_are_counted`).
fn recursion_misses_reading(
    ok: bool,
    len: u32,
    prog_type: u32,
    release: Option<(u32, u32)>,
    recursion_misses: u64,
) -> Option<u64> {
    (ok && len >= RECURSION_MISSES_END
        && crate::agent::recursion_misses::misses_are_counted(prog_type, release))
    .then_some(recursion_misses)
}

/// Whether a summed BPF run statistic is a reading to publish.
///
/// The kernel adds to both statistics only while run-time accounting is on,
/// so a program that has run only while it was off reports 0. While this agent
/// holds the stats fd (`held`) accounting is on, so any total read from at
/// least one program is a reading, including 0. Without the fd, a total of 0
/// cannot be told apart from accounting being off, so it is not published.
fn run_stat_is_reading(held: bool, read_any: bool, total: u64) -> bool {
    read_any && (held || total > 0)
}

/// Sum the run time and run count of a sampler's programs and publish each
/// total that [`run_stat_is_reading`] accepts. `infos` holds one entry per
/// program: its `(run_time_ns, run_cnt)`, or `None` where reading its info
/// failed.
fn publish_run_stats(
    stats: &BpfProgStats,
    held: bool,
    infos: impl IntoIterator<Item = Option<(u64, u64)>>,
) {
    let mut run_time: u64 = 0;
    let mut run_count: u64 = 0;
    let mut read_any = false;
    for (time, count) in infos.into_iter().flatten() {
        read_any = true;
        run_time = run_time.wrapping_add(time);
        run_count = run_count.wrapping_add(count);
    }
    if run_stat_is_reading(held, read_any, run_time) {
        stats.run_time.set(run_time);
    }
    if run_stat_is_reading(held, read_any, run_count) {
        stats.run_count.set(run_count);
    }
}

pub struct PerfEvent {
    inner: Event,
}

/// One CPU's perf event group and the metrics its members publish, in open
/// order.
///
/// The group is a [`CpuGroup`], so it is reopened after the CPU goes offline
/// and comes back, and its cumulative values continue from where the old
/// events stopped.
pub struct CpuPerfCounters {
    name: &'static str,
    group: CpuGroup,
    metrics: Vec<&'static CounterGroup>,
    /// Whether we have already reported this group as not measuring, so the
    /// condition is announced once rather than on every refresh.
    reported: bool,
}

impl CpuPerfCounters {
    pub fn new(name: &'static str, group: CpuGroup, metrics: Vec<&'static CounterGroup>) -> Self {
        Self {
            name,
            group,
            metrics,
            reported: false,
        }
    }

    fn cpu(&self) -> usize {
        self.group.cpu()
    }

    /// Whether the group was reopened since the last call.
    fn take_reopened(&mut self) -> bool {
        self.group.take_reopened()
    }

    pub fn refresh(&mut self) {
        let cpu = self.group.cpu();

        // The read carries the scheduling times the leader was built to
        // report. Without them, a group that never got a PMU slot is
        // indistinguishable from one that legitimately measured zero.
        let Some(read) = self.group.read() else {
            // A pinned leader that could not be placed is in `ERROR`, and
            // its group read returns no data.
            if self.group.read_failing() && !self.reported {
                self.reported = true;
                crate::agent::sampler_status::note_perf_unavailable(
                    self.name,
                    "the hardware counter group cannot be read: a pinned \
                     counter that could not be placed on the PMU",
                );
            }
            return;
        };

        match read.judgement {
            // Not published: "no free PMU counter" is not a measurement of
            // zero. No multiplex scaling is applied to what is published:
            // these are lifetime totals published as cumulative counters,
            // and scaling by `time_enabled / time_running` would climb off a
            // dead counter.
            Judgement::NeverRan => {
                if !self.reported {
                    self.reported = true;
                    crate::agent::sampler_status::note_perf_unavailable(
                        self.name,
                        "hardware counters were never scheduled onto the PMU \
                         (time_running = 0): no free counter, or no usable PMU",
                    );
                }
                return;
            }
            // Still a true count of what was observed, so it is published.
            Judgement::Stalled => {
                if !self.reported {
                    self.reported = true;
                    crate::agent::sampler_status::note_perf_unavailable(
                        self.name,
                        "hardware counters stopped advancing while still enabled: \
                         the counter was descheduled and its series has gone flat",
                    );
                }
            }
            // `Retired` carries the final counts of a group the kernel
            // stopped (CPU offline); the reopened group continues from them.
            Judgement::Live | Judgement::Retired => {}
        }

        for (metric, value) in self.metrics.iter().zip(read.values) {
            let _ = metric.set(cpu, *value);
        }
    }
}

#[derive(Default)]
pub struct PerfCounters {
    inner: Vec<CpuPerfCounters>,
}

impl PerfCounters {
    pub fn new() -> Self {
        Self { inner: Vec::new() }
    }

    pub fn push(&mut self, counters: CpuPerfCounters) {
        self.inner.push(counters);
    }

    fn spawn_multi(
        self,
        perf_threads_tx: SyncSender<JoinHandle<()>>,
        perf_sync_tx: SyncSender<SyncPrimitive>,
    ) {
        if !self.inner.is_empty() {
            debug!("using multi-threaded perf counter collection");

            let pt_pending = Arc::new(AtomicUsize::new(self.inner.len()));

            debug!(
                "launching {} threads to read perf counters",
                pt_pending.load(Ordering::SeqCst)
            );

            for mut counters in self.inner.into_iter() {
                let cpu = counters.cpu();
                trace!("launching perf thread for cpu {}", cpu);

                let psync = SyncPrimitive::new();
                let psync2 = psync.clone();

                let perf_threads = perf_threads_tx.clone();
                let perf_sync = perf_sync_tx.clone();

                let pt_pending = pt_pending.clone();

                perf_threads
                    .send(std::thread::spawn(move || {
                        if !core_affinity::set_for_current(core_affinity::CoreId { id: cpu }) {
                            warn!("failed to pin perf thread for core: {}", cpu);
                        }

                        pt_pending.fetch_sub(1, Ordering::Relaxed);

                        loop {
                            psync.wait_trigger();

                            counters.refresh();

                            // Taking a CPU offline drops every thread's
                            // affinity to it: pin again once its group is
                            // reopened.
                            if counters.take_reopened()
                                && !core_affinity::set_for_current(core_affinity::CoreId {
                                    id: cpu,
                                })
                            {
                                debug!("failed to re-pin perf thread for core: {}", cpu);
                            }

                            psync.notify();
                        }
                    }))
                    .expect("failed to send perf thread handle");

                perf_sync
                    .send(psync2)
                    .expect("failed to send perf thread sync primitive");
            }

            debug!("waiting for perf threads to launch");

            while pt_pending.load(Ordering::Relaxed) > 0 {
                std::thread::sleep(Duration::from_millis(50));
            }

            debug!("all perf threads launched");
        }
    }

    fn spawn_single(
        self,
        perf_threads_tx: SyncSender<JoinHandle<()>>,
        perf_sync_tx: SyncSender<SyncPrimitive>,
    ) {
        if !self.inner.is_empty() {
            debug!("using single-threaded perf counter collection");

            let mut counters = self.inner;

            let psync = SyncPrimitive::new();
            let psync2 = psync.clone();

            let perf_threads = perf_threads_tx.clone();
            let perf_sync = perf_sync_tx.clone();

            perf_threads
                .send(std::thread::spawn(move || loop {
                    psync.wait_trigger();

                    for c in counters.iter_mut() {
                        c.refresh();
                    }

                    psync.notify();
                }))
                .expect("failed to send perf thread handle");

            perf_sync
                .send(psync2)
                .expect("failed to send perf thread sync primitive");
        }
    }

    pub fn spawn(
        self,
        perf_threads_tx: SyncSender<JoinHandle<()>>,
        perf_sync_tx: SyncSender<SyncPrimitive>,
    ) {
        if !self.inner.is_empty() {
            // on virtualized environments, it is typically better to use
            // multiple threads to read the perf counters to get more
            // consistent snapshot latency
            if is_virt() {
                self.spawn_multi(perf_threads_tx, perf_sync_tx);
            } else {
                self.spawn_single(perf_threads_tx, perf_sync_tx);
            }
        }
    }
}

/// Point a BPF perf event array's entry for `cpu` at `counter`. Replacing an
/// entry drops the array's reference to the event it held.
fn set_perf_event_fd(name: &str, map: &impl MapCore, cpu: usize, counter: &perf_event::Counter) {
    let fd = counter.as_raw_fd();
    if let Err(e) = map.update(
        &((cpu as u32).to_ne_bytes()),
        &(fd.to_ne_bytes()),
        MapFlags::ANY,
    ) {
        debug!("{name}: could not set CPU{cpu}'s perf event fd: {e}");
    }
}

#[derive(Clone, Copy)]
enum Event {
    Hardware(perf_event::events::Hardware),
}

/// Open one CPU's perf event group: the first event is the leader, the rest
/// are attached to it, and the group is enabled.
///
/// One group per CPU, not one independent event per (event, CPU). The kernel
/// schedules a group all-or-nothing: either every member gets a counter or
/// none do. Opened independently, a sampler whose events outnumber the free
/// counters gets some of them placed and the rest never scheduled. For
/// `cpu_perf` that means `cycles` counts and `instructions` does not, and the IPC computed downstream is fabricated
/// rather than missing. This mirrors what `cpu_branch`, `cpu_l3`, `cpu_dtlb`
/// and `cpu_frequency` do.
///
/// Only the leader is `pinned`, which applies to the group through it. The
/// leader's `read_format` (with `GROUP`) defines the group read; the members
/// keep the builder's default `TOTAL_TIME_ENABLED | TOTAL_TIME_RUNNING`, which
/// a detached member's own read uses.
fn open_perf_group(
    name: &str,
    cpu: usize,
    events: &[Event],
) -> std::io::Result<Vec<perf_event::Counter>> {
    if events.is_empty() {
        return Err(std::io::Error::other("no perf events to open"));
    }

    let mut counters: Vec<perf_event::Counter> = Vec::with_capacity(events.len());

    for event in events {
        // Bound as an owned local: the setters take `&mut self` and return
        // `&mut Self`, so chaining straight off `builder()` would borrow a
        // temporary that dies at the end of the statement.
        let mut builder = event.builder();
        builder
            .one_cpu(cpu)
            .any_pid()
            .exclude_hv(false)
            .exclude_kernel(false);

        let built = match counters.first_mut() {
            Some(leader) => builder.build_with_group(leader),
            None => builder
                .pinned(true)
                .read_format(
                    ReadFormat::TOTAL_TIME_ENABLED
                        | ReadFormat::TOTAL_TIME_RUNNING
                        | ReadFormat::GROUP,
                )
                .build(),
        };

        match built {
            Ok(counter) => counters.push(counter),
            Err(e) => {
                debug!(
                    "{name}: could not open the full perf event group on CPU{cpu}, \
                     taking none of it: {e}"
                );
                return Err(e);
            }
        }
    }

    if let Some(leader) = counters.first_mut() {
        leader.enable_group()?;
    }

    Ok(counters)
}

impl Event {
    fn builder(&self) -> perf_event::Builder<'_> {
        match self {
            Self::Hardware(e) => perf_event::Builder::new(*e),
        }
    }
}

impl PerfEvent {
    pub fn cpu_cycles() -> Self {
        Self {
            inner: Event::Hardware(perf_event::events::Hardware::CPU_CYCLES),
        }
    }

    pub fn instructions() -> Self {
        Self {
            inner: Event::Hardware(perf_event::events::Hardware::INSTRUCTIONS),
        }
    }
}

/// A sampler callback run by [`Builder::map_sweep`] after every ringbuf
/// drain, over an atomic view of a map's values.
type MapSweep = fn(&[std::sync::atomic::AtomicU64]);

/// A sampler callback run by [`Builder::maps_sweep_mut`] after every
/// ringbuf drain, over writable atomic views of several maps' values, in the
/// order they were named.
type MapsSweep = fn(&[&[std::sync::atomic::AtomicU64]]);

/// A registered sweep: one map read-only, or several maps writable.
enum Sweep {
    One(&'static str, MapSweep),
    Many(&'static [&'static str], MapsSweep),
}

/// A sweep with its maps mapped.
enum MappedSweep {
    One(memmap2::Mmap, MapSweep),
    Many(Vec<memmap2::MmapRaw>, MapsSweep),
}

/// An atomic view of a mapped BPF map's values.
fn atomic_values(bytes: &[u8]) -> &[std::sync::atomic::AtomicU64] {
    // SAFETY: AtomicU64 has u64's size and layout, and a mapping is page
    // aligned.
    let (_, values, _) = unsafe { bytes.align_to::<std::sync::atomic::AtomicU64>() };
    values
}

/// An atomic view of a writable mapped BPF map's values, made from the
/// mapping's pointer so that stores through it are not made through a
/// shared byte slice.
fn atomic_values_mut(mmap: &memmap2::MmapRaw) -> &[std::sync::atomic::AtomicU64] {
    let len = mmap.len() / std::mem::size_of::<u64>();
    // SAFETY: as for `atomic_values`; the mapping is readable and writable
    // for `len` words and lives as long as `mmap`.
    unsafe {
        std::slice::from_raw_parts(
            mmap.as_mut_ptr() as *const std::sync::atomic::AtomicU64,
            len,
        )
    }
}

pub struct Builder<T: 'static + SkelBuilder<'static>> {
    name: &'static str,
    skel: fn() -> T,
    prog_stats: BpfProgStats,
    counters: Vec<(
        &'static str,
        Vec<&'static LazyCounter>,
        &'static AcquisitionGroup,
    )>,
    histograms: Vec<(
        &'static str,
        &'static RwLockCounterHistogram,
        &'static AcquisitionGroup,
    )>,
    maps: Vec<(&'static str, Vec<u64>)>,
    cpu_counters: Vec<(
        &'static str,
        Vec<&'static CounterGroup>,
        &'static AcquisitionGroup,
    )>,
    perf_events: Vec<(&'static str, PerfEvent, &'static CounterGroup)>,
    /// The single [`AcquisitionGroup`] shared by every `.perf_event()` call
    /// in this builder, if any were made. See `perf_event`'s doc comment.
    perf_group: Option<&'static AcquisitionGroup>,
    packed_counters: Vec<(
        &'static str,
        &'static CounterGroup,
        &'static AcquisitionGroup,
    )>,
    /// Per-cgroup counter maps with `CGROUP_SHARDS` copies: the map, its
    /// metric, the group and the identity that labels the slots. See
    /// `cgroup_counters`.
    cgroup_counters: Vec<(
        &'static str,
        &'static CounterGroup,
        &'static AcquisitionGroup,
        &'static SlotIdentity,
    )>,
    /// Per-filesystem counter maps: the counters map, the `dev_t → slot`
    /// lookup map, the per-slot metrics, their group and the identity that
    /// labels the slots. See `filesystem_counters`.
    #[allow(clippy::type_complexity)]
    filesystem_counters: Vec<(
        &'static str,
        &'static str,
        Vec<&'static CounterGroup>,
        &'static AcquisitionGroup,
        &'static metriken::group::SlotIdentity,
    )>,
    #[allow(clippy::type_complexity)]
    ringbuf_handler: Vec<(&'static str, fn(&[u8]) -> i32)>,
    map_sweeps: Vec<Sweep>,
    btf_path: Option<String>,
    /// Optional list of program names to enable. If None, all programs are
    /// enabled (default behavior). If Some, only the listed programs will have
    /// autoload enabled; all others will be disabled before loading.
    enabled_programs: Option<HashSet<&'static str>>,
    /// Optional list of program names to disable. Any program named here has
    /// autoload disabled before load, regardless of `enabled_programs`. Used to
    /// drop the unused variant when a sampler ships both a `tp_btf` and a
    /// `raw_tp` version of a hook.
    disabled_programs: Option<HashSet<&'static str>>,
    /// Programs not loaded because this kernel cannot run them, each with its
    /// capability label and the reason. Unlike `disabled_programs`, no twin
    /// takes over, so each is reported as an unsupported program.
    unavailable_programs: Vec<(&'static str, &'static str, &'static str)>,
    /// Optional per-program intent overrides. Programs absent from this map
    /// default to `ProbeIntent::Required`. Used to mark per-driver probes.
    program_intents: HashMap<&'static str, crate::agent::sampler_status::ProbeIntent>,
    /// Optional human capability labels per program, for readable health
    /// reasons. Intent stays whatever `program_intents` says (default Required).
    program_labels: HashMap<&'static str, &'static str>,
    /// Closures run on the open skeleton after program selection and before
    /// `load()`: the one place a sampler can set read-only data
    /// (`const volatile` globals) that the verifier then folds into the
    /// program, so a feature switched off costs nothing at run time. See
    /// `pre_load`.
    #[allow(clippy::type_complexity)]
    pre_load: Vec<Box<dyn FnOnce(&mut <T as SkelBuilder<'static>>::Output) + Send>>,
}

impl<T: 'static> Builder<T>
where
    T: SkelBuilder<'static>,
    <<T as SkelBuilder<'static>>::Output as OpenSkel<'static>>::Output: OpenSkelExt,
    <<T as SkelBuilder<'static>>::Output as OpenSkel<'static>>::Output: SkelExt,
{
    pub fn new(
        config: &crate::agent::Config,
        name: &'static str,
        prog_stats: BpfProgStats,
        skel: fn() -> T,
    ) -> Self {
        Self {
            name,
            skel,
            prog_stats,
            counters: Vec::new(),
            histograms: Vec::new(),
            maps: Vec::new(),
            cpu_counters: Vec::new(),
            perf_events: Vec::new(),
            perf_group: None,
            packed_counters: Vec::new(),
            cgroup_counters: Vec::new(),
            filesystem_counters: Vec::new(),
            ringbuf_handler: Vec::new(),
            map_sweeps: Vec::new(),
            btf_path: config.general().btf_path().map(|s| s.to_string()),
            enabled_programs: None,
            disabled_programs: None,
            unavailable_programs: Vec::new(),
            program_intents: HashMap::new(),
            program_labels: HashMap::new(),
            pre_load: Vec::new(),
        }
    }

    pub fn build(self) -> Result<AsyncBpf, libbpf_rs::Error> {
        let sync = SyncPrimitive::new();
        let sync2 = sync.clone();

        let initialized = Arc::new(AtomicBool::new(false));
        let initialized2 = initialized.clone();

        let cpus = match crate::common::cpus() {
            Ok(cpus) => cpus.last().copied().unwrap_or(1023),
            Err(_) => 1023,
        };

        let cpus = cpus + 1;

        let (perf_threads_tx, perf_threads_rx) = sync_channel(cpus);
        let (perf_sync_tx, perf_sync_rx) = sync_channel(cpus);

        let thread = std::thread::spawn(move || {
            fn libbpf_print_fn(_level: PrintLevel, msg: String) {
                debug!("libbpf: {}", msg.trim_end());
            }
            libbpf_rs::set_print(Some((PrintLevel::Debug, libbpf_print_fn)));

            let open_object: &'static mut MaybeUninit<OpenObject> =
                Box::leak(Box::new(MaybeUninit::uninit()));

            // Open the BPF program with optional custom BTF path
            let mut open_skel = if let Some(ref btf_path) = self.btf_path {
                debug!("Loading BPF program with external BTF from: {}", btf_path);

                let btf_path_cstr = std::ffi::CString::new(btf_path.as_str())
                    .map_err(|_| libbpf_rs::Error::from_raw_os_error(libc::EINVAL))?;

                let open_opts = unsafe {
                    let mut opts: libbpf_sys::bpf_object_open_opts = std::mem::zeroed();
                    opts.sz = std::mem::size_of::<libbpf_sys::bpf_object_open_opts>()
                        as libbpf_sys::size_t;
                    opts.btf_custom_path = btf_path_cstr.as_ptr();
                    opts
                };

                match (self.skel)().open_opts(open_opts, open_object) {
                    Ok(skel) => {
                        debug!("Successfully loaded external BTF from: {}", btf_path);
                        skel
                    }
                    Err(e) => {
                        error!("Failed to load external BTF from {}: {}", btf_path, e);
                        crate::agent::sampler_status::set_failed(self.name, e.to_string());
                        return Err(e);
                    }
                }
            } else {
                match (self.skel)().open(open_object) {
                    Ok(skel) => skel,
                    Err(e) => {
                        crate::agent::sampler_status::set_failed(self.name, e.to_string());
                        return Err(e);
                    }
                }
            };

            // If enabled_programs is set, disable autoload for programs not in the list
            if let Some(ref enabled) = self.enabled_programs {
                for mut prog in open_skel.open_object_mut().progs_mut() {
                    let prog_name = prog.name().to_string_lossy();
                    if !enabled.contains(prog_name.as_ref()) {
                        debug!(
                            "{} disabling autoload for program: {}",
                            self.name, prog_name
                        );
                        prog.set_autoload(false);
                    } else {
                        debug!("{} enabling program: {}", self.name, prog_name);
                    }
                }
            }

            // If disabled_programs is set, disable autoload for those programs
            // (leaving all others at their default). Used to drop the unused
            // tp_btf/raw_tp variant based on in-kernel BTF availability.
            if let Some(ref disabled) = self.disabled_programs {
                let mut matched: HashSet<String> = HashSet::new();

                for mut prog in open_skel.open_object_mut().progs_mut() {
                    let prog_name = prog.name().to_string_lossy().to_string();
                    if disabled.contains(prog_name.as_str()) {
                        debug!(
                            "{} disabling autoload for program: {}",
                            self.name, prog_name
                        );
                        prog.set_autoload(false);
                        matched.insert(prog_name);
                    }
                }

                // Guard against typos, the same way declared probe intents and
                // labels are guarded below — but the consequence here is worse
                // than a no-op override. A name matching no program leaves BOTH
                // twins of that hook autoloaded, and two attached twins each run
                // the shared handler: every `array_add` in it is applied twice,
                // silently doubling the counter. Debug-only; names are
                // stringly-typed.
                #[cfg(debug_assertions)]
                {
                    for declared in disabled.iter() {
                        debug_assert!(
                            matched.contains(*declared),
                            "{}: disabled_programs names '{}', which is not a program in this \
                             skeleton — its twin would stay autoloaded and double-count",
                            self.name,
                            declared,
                        );
                    }
                }
            }

            for (name, _, reason) in &self.unavailable_programs {
                let mut found = false;
                for mut prog in open_skel.open_object_mut().progs_mut() {
                    if prog.name().to_string_lossy() == *name {
                        debug!("{} not loading program {name}: {reason}", self.name);
                        prog.set_autoload(false);
                        found = true;
                    }
                }
                debug_assert!(
                    found,
                    "{}: unavailable_programs names '{name}', which is not a program in this \
                     skeleton",
                    self.name,
                );
            }

            // Histogram maps are declared with HISTOGRAM_SLICES slices of
            // buckets (`histogram_index()` in helpers.h). Each registered one
            // is set to `possible_cpus()` slices: nr_cpu_ids, clamped to
            // MAX_CPUS. A CPU id at or above MAX_CPUS has no slice and its
            // samples are dropped, as with the per-CPU counters. The declared
            // size is checked first: BPF strides by
            // `HISTOGRAM_SLICE_BUCKETS(grouping_power)`, the bucket count for
            // the full u64 range, so a userspace histogram with a different
            // bucket count would read every CPU but the first from the wrong
            // offsets.
            for mut map in open_skel.open_object_mut().maps_mut() {
                let map_name = map.name().to_string_lossy().to_string();
                if let Some((_, histogram, _)) = self
                    .histograms
                    .iter()
                    .find(|(name, _, _)| *name == map_name)
                {
                    let buckets = histogram.config().total_buckets();
                    if map.max_entries() as usize != HISTOGRAM_SLICES * buckets {
                        let msg = format!(
                            "histogram map '{map_name}' has {} entries, expected {} slices of {buckets}",
                            map.max_entries(),
                            HISTOGRAM_SLICES
                        );
                        error!("{}: {msg}", self.name);
                        let e = libbpf_rs::Error::from(std::io::Error::new(
                            std::io::ErrorKind::InvalidInput,
                            msg.clone(),
                        ));
                        crate::agent::sampler_status::set_failed(self.name, msg);
                        return Err(e);
                    }
                    if let Err(e) = map.set_max_entries((possible_cpus() * buckets) as u32) {
                        crate::agent::sampler_status::set_failed(self.name, e.to_string());
                        return Err(e);
                    }
                }
            }

            // Per-cgroup counter maps are declared with CGROUP_SHARDS copies
            // of MAX_CGROUPS counters (`cgroup_index()` in cgroup.h). A map
            // registered with `.cgroup_counters()` but declared with one copy
            // would be read past its end, so the size is checked here.
            for map in open_skel.open_object_mut().maps_mut() {
                let map_name = map.name().to_string_lossy().to_string();
                if self
                    .cgroup_counters
                    .iter()
                    .any(|(name, _, _, _)| *name == map_name)
                    && map.max_entries() as usize != CGROUP_SHARDS * MAX_CGROUPS
                {
                    let msg = format!(
                        "per-cgroup map '{map_name}' has {} entries, expected {CGROUP_SHARDS} \
                         copies of {MAX_CGROUPS}",
                        map.max_entries(),
                    );
                    error!("{}: {msg}", self.name);
                    let e = libbpf_rs::Error::from(std::io::Error::new(
                        std::io::ErrorKind::InvalidInput,
                        msg.clone(),
                    ));
                    crate::agent::sampler_status::set_failed(self.name, msg);
                    return Err(e);
                }
            }

            // A program that includes cgroup.h declares the CPU-to-copy table
            // its per-cgroup writers index through; fill it before load.
            if let Err(msg) = write_cgroup_shard_table(open_skel.open_object_mut()) {
                warn!(
                    "{}: {msg}; per-cgroup counters use cpu % CGROUP_SHARDS",
                    self.name
                );
            }

            for f in self.pre_load {
                f(&mut open_skel);
            }

            let skel = match open_skel.load() {
                Ok(skel) => skel,
                Err(e) => {
                    crate::agent::sampler_status::set_failed(self.name, e.to_string());
                    return Err(e);
                }
            };

            skel.log_prog_instructions();

            // Attach each program individually so one failing probe (missing
            // kernel symbol, no kprobe support, etc.) does not prevent the
            // others in this skeleton from attaching. Records per-program
            // status. Load/verify failures above remain fatal; only attach
            // failures are tolerated here.
            let bound_drivers = crate::agent::bpf::drivers::bound_drivers();
            let mut links: Vec<libbpf_rs::Link> = Vec::new();
            // (name, attached, is_enoent, error_string) collected first, then
            // classified against declared intent + bound drivers below.
            let mut raw: Vec<(String, bool, bool, Option<String>)> = Vec::new();
            for prog in skel.object().progs_mut() {
                if !prog.autoload() {
                    continue; // intentionally-disabled tp_btf/raw_tp twin
                }
                let prog_name = prog.name().to_string_lossy().to_string();
                match prog.attach() {
                    Ok(link) => {
                        links.push(link);
                        raw.push((prog_name, true, false, None));
                    }
                    Err(e) if e.kind() == libbpf_rs::ErrorKind::NotFound => {
                        debug!(
                            "{} program '{}' not attached (no kernel support): {}",
                            self.name, prog_name, e
                        );
                        raw.push((
                            prog_name,
                            false,
                            true,
                            Some("no kernel support (ENOENT)".to_string()),
                        ));
                    }
                    Err(e) => {
                        debug!(
                            "{} program '{}' failed to attach, skipping: {}",
                            self.name, prog_name, e
                        );
                        raw.push((prog_name, false, false, Some(e.to_string())));
                    }
                }
            }

            // Classify each attempted program against its declared intent and
            // the set of drivers bound to present devices.
            let mut prog_status: Vec<crate::agent::sampler_status::ProgramStatus> = Vec::new();
            for (name, attached, is_enoent, error) in raw {
                let intent = self
                    .program_intents
                    .get(name.as_str())
                    .cloned()
                    .unwrap_or_default();
                let driver_present = match &intent {
                    crate::agent::sampler_status::ProbeIntent::Driver { driver } => {
                        bound_drivers.contains(driver)
                    }
                    _ => false,
                };
                let verdict = crate::agent::sampler_status::classify_program(
                    &intent,
                    attached,
                    is_enoent,
                    driver_present,
                );
                let label = self
                    .program_labels
                    .get(name.as_str())
                    .map(|s| s.to_string());
                // A required probe is always expected to attach; a driver probe
                // only when its driver is bound to a present device.
                let expected = match &intent {
                    crate::agent::sampler_status::ProbeIntent::Required => true,
                    crate::agent::sampler_status::ProbeIntent::Driver { .. } => driver_present,
                };
                prog_status.push(crate::agent::sampler_status::ProgramStatus {
                    name,
                    attached,
                    error,
                    intent: Some(intent),
                    label,
                    expected,
                    verdict,
                });
            }
            for (name, label, reason) in &self.unavailable_programs {
                prog_status.push(crate::agent::sampler_status::ProgramStatus {
                    name: name.to_string(),
                    attached: false,
                    error: Some(reason.to_string()),
                    intent: Some(crate::agent::sampler_status::ProbeIntent::Required),
                    label: Some(label.to_string()),
                    // As for a required probe that failed with ENOENT.
                    expected: true,
                    verdict: crate::agent::sampler_status::ProbeVerdict::Unsupported,
                });
            }
            // Guard against typos in declared probe names: every program named
            // in an intent/label override must correspond to a real attached or
            // attempted program. A mismatch means the override silently does
            // nothing. Debug-only — names are stringly-typed.
            #[cfg(debug_assertions)]
            {
                let actual: std::collections::HashSet<&str> =
                    prog_status.iter().map(|p| p.name.as_str()).collect();
                for declared in self
                    .program_intents
                    .keys()
                    .chain(self.program_labels.keys())
                {
                    debug_assert!(
                        actual.contains(*declared),
                        "{}: declared program '{}' not found among attached/attempted programs {:?}",
                        self.name,
                        declared,
                        actual
                    );
                }
            }
            let verdicts: Vec<crate::agent::sampler_status::ProbeVerdict> =
                prog_status.iter().map(|p| p.verdict).collect();
            let health = crate::agent::sampler_status::rollup_health(true, &verdicts);
            crate::agent::sampler_status::set_active_with_programs(self.name, health, prog_status);
            // `_links` must outlive the loop for the sampler thread's lifetime;
            // dropping a Link detaches its program.
            let _links = links;

            let mut counters: Vec<Counters> = self
                .counters
                .into_iter()
                .map(|(name, counters, group)| Counters::new(skel.map(name), counters, group))
                .collect();

            // Batch histogram registrations by their declared group's
            // pointer identity (NOT registration order or map name): every
            // `.histogram()` call that named the SAME `&'static
            // AcquisitionGroup` lands in one `HistogramBatch`, so a
            // multi-member family (e.g. syscall_latency's op-class
            // histograms, all registered against one shared group) is read
            // — and its window stamped — as a single sweep. Calls naming
            // different groups, including a single-member family's own
            // group, each get their own one-member batch. See
            // `HistogramBatch`'s doc comment for the granularity rule this
            // implements, and `batch_by_group`'s doc comment / tests for
            // the pure grouping logic itself.
            let mut histogram_batches: Vec<HistogramBatch> = batch_by_group(
                self.histograms
                    .into_iter()
                    .map(|(name, histogram, group)| {
                        (Histogram::new(skel.map(name), histogram), group)
                    })
                    .collect(),
            )
            .into_iter()
            .map(|(group, histograms)| HistogramBatch::new(group, histograms))
            .collect();

            let mut cpu_counters: Vec<CpuCounters> = self
                .cpu_counters
                .into_iter()
                .map(|(name, counters, group)| CpuCounters::new(skel.map(name), counters, group))
                .collect();

            let mut filesystem_counters: Vec<FilesystemCounters> = self
                .filesystem_counters
                .into_iter()
                .map(|(name, lookup, counters, group, identity)| {
                    FilesystemCounters::new(
                        skel.map(name),
                        skel.map(lookup),
                        counters,
                        group,
                        identity,
                    )
                })
                .collect();

            debug!(
                "{} initializing perf counters for: {} events",
                self.name,
                self.perf_events.len()
            );

            let mut perf_counters = PerfCounters::new();

            // One perf event GROUP per CPU, not one independent event per
            // (event, CPU); see `open_perf_group`.
            let events: Vec<Event> = self.perf_events.iter().map(|(_, e, _)| e.inner).collect();
            let metrics: Vec<&'static CounterGroup> =
                self.perf_events.iter().map(|(_, _, m)| *m).collect();

            // The BPF program reads each counter through a perf event array,
            // keyed by CPU. A reopened group has new fds. The groups share
            // one set of duplicated fds of these maps and use it to point
            // each array entry at a reopened group's new fds. Replacing an
            // entry drops the array's reference to the old event.
            let maps: Vec<&libbpf_rs::Map<'_>> = self
                .perf_events
                .iter()
                .map(|(name, _, _)| skel.map(name))
                .collect();
            let handles: Option<Arc<[libbpf_rs::MapHandle]>> = maps
                .iter()
                .map(|map| libbpf_rs::MapHandle::try_from(*map))
                .collect::<Result<Vec<_>, _>>()
                .map(Arc::from)
                .inspect_err(|e| {
                    warn!(
                        "{}: could not duplicate a perf event array fd, so a CPU's \
                         counters are not read by BPF after it goes offline and back: {e}",
                        self.name
                    )
                })
                .ok();

            // The CPUs this sampler may claim counters on. With a
            // `reserved_pmu_cpus` mask the reservation covers only part of the
            // machine, so the budget can fit on some CPUs and not others;
            // without one this is every CPU, as before.
            let allowed = crate::agent::pmu::allowed_cpus(self.name, (0..cpus).collect());

            // A sampler with no `.perf_event()` calls opens no groups.
            let perf_cpus: &[usize] = if events.is_empty() { &[] } else { &allowed };

            for &cpu in perf_cpus {
                let name = self.name;
                let opener_events = events.clone();
                let opener: Opener<Vec<perf_event::Counter>> =
                    Box::new(move |cpu| open_perf_group(name, cpu, &opener_events));

                // Anything short of the whole group is dropped rather than
                // published half-measured.
                let Ok(mut group) = CpuGroup::open(name, cpu, opener) else {
                    continue;
                };

                match handles.clone() {
                    Some(handles) => {
                        group = group.on_open(Box::new(move |cpu, counters| {
                            for (map, counter) in handles.iter().zip(counters) {
                                set_perf_event_fd(name, map, cpu, counter);
                            }
                        }));
                    }
                    None => {
                        // Set once, and not re-pointed after a reopen; see
                        // the warning above.
                        if let Some(counters) = group.members() {
                            for (map, counter) in maps.iter().zip(counters) {
                                set_perf_event_fd(name, *map, cpu, counter);
                            }
                        }
                    }
                }

                perf_counters.push(CpuPerfCounters::new(name, group, metrics.clone()));
            }

            // Boot-fixed population bound, same rationale as
            // `CpuCounters::new` (principle 18): the real number of per-CPU
            // slots this sweep will ever populate, not each member
            // `CounterGroup`'s `MAX_CPUS`-sized backing array.
            if let Some(group) = self.perf_group {
                // Declare the members we can actually populate. A bound says
                // "the first N"; an allowed set is rarely a prefix, and declaring
                // the prefix anyway would leave the CPUs we skipped registered but
                // never written — and an unwritten `CounterGroup` slot reads as
                // `0`, not as absent. Publishing zero cycles for a CPU nothing
                // measured is a wrong value, not missing data.
                if allowed.len() == cpus {
                    group.set_member_bound(possible_cpus());
                } else {
                    group.set_member_set(&allowed);
                }
            }

            perf_counters.spawn(perf_threads_tx.clone(), perf_sync_tx.clone());

            let ringbuffer: Option<RingBuffer> = if self.ringbuf_handler.is_empty() {
                None
            } else {
                let mut builder = RingBufferBuilder::new();

                for (name, handler) in self.ringbuf_handler.into_iter() {
                    let _ = builder.add(skel.map(name), handler);
                }

                Some(builder.build().expect("failed to initialize ringbuffer"))
            };

            // Mapped through the map's borrowed fd, so nothing here closes
            // the fd libbpf owns.
            let map_len = |name: &str| {
                let map = skel.map(name);
                assert_eq!(
                    map.value_size() as usize,
                    std::mem::size_of::<u64>(),
                    "{name}: a map sweep needs 8-byte values"
                );
                map.max_entries() as usize
            };
            let map_sweeps: Vec<MappedSweep> = self
                .map_sweeps
                .into_iter()
                .map(|sweep| match sweep {
                    Sweep::One(name, sweep) => {
                        let entries = map_len(name);
                        // SAFETY: the map is BPF_F_MMAPABLE and lives as long
                        // as the skeleton, which outlives this thread's loop.
                        let mmap = unsafe {
                            memmap2::MmapOptions::new()
                                .len(entries * std::mem::size_of::<u64>())
                                .map(&skel.map(name).as_fd())
                        }
                        .expect("failed to mmap() bpf map");
                        assert_eq!(atomic_values(&mmap).len(), entries, "{name}: mmap width");
                        MappedSweep::One(mmap, sweep)
                    }
                    Sweep::Many(names, sweep) => {
                        let mmaps = names
                            .iter()
                            .map(|name| {
                                let entries = map_len(name);
                                // The map lives as long as the skeleton, as above.
                                let mmap = memmap2::MmapOptions::new()
                                    .len(entries * std::mem::size_of::<u64>())
                                    .map_raw(&skel.map(name).as_fd())
                                    .expect("failed to mmap() bpf map");
                                assert_eq!(
                                    atomic_values_mut(&mmap).len(),
                                    entries,
                                    "{name}: mmap width"
                                );
                                mmap
                            })
                            .collect();
                        MappedSweep::Many(mmaps, sweep)
                    }
                })
                .collect();

            let mut packed_counters: Vec<PackedCounters> = self
                .packed_counters
                .into_iter()
                .map(|(name, counters, group)| PackedCounters::new(skel.map(name), counters, group))
                .collect();

            // Slot 0 holds every scheduler autogroup, which BPF never names;
            // name it so its counts are published (`agent::autogroup`).
            crate::agent::autogroup::name_autogroup_slot(
                self.cgroup_counters
                    .iter()
                    .map(|(_, _, _, identity)| *identity),
            );

            // One `CgroupCounters` per group, as for histograms: the maps of
            // a like-entities family (e.g. `cgroup_syscall`'s op-class
            // maps) are read in one sweep under one window.
            let mut cgroup_counters: Vec<CgroupCounters> = batch_by_group(
                self.cgroup_counters
                    .into_iter()
                    .map(|(name, counters, group, identity)| {
                        ((skel.map(name), counters, identity), group)
                    })
                    .collect(),
            )
            .into_iter()
            .map(|(group, members)| {
                let identity = members[0].2;
                assert!(
                    members.iter().all(|(_, _, i)| std::ptr::eq(*i, identity)),
                    "every .cgroup_counters() call naming one group must name one identity"
                );
                CgroupCounters::new(
                    group,
                    identity,
                    members.into_iter().map(|(map, c, _)| (map, c)).collect(),
                )
            })
            .collect();

            for (name, values) in self.maps.into_iter() {
                let fd = skel.map(name).as_fd();
                let mut mmap = unsafe {
                    memmap2::MmapOptions::new()
                        .len(std::mem::size_of::<u64>() * values.len())
                        .map_mut(&fd)
                        .expect("failed to mmap() bpf map")
                };

                // `as_chunks_mut` rather than `chunks_exact_mut`: same
                // chunking, same discarded remainder (it lands in `.1`), but
                // the width is a const generic so the compiler knows it.
                let (chunks, _remainder) = mmap.as_chunks_mut::<{ std::mem::size_of::<u64>() }>();
                for (index, bytes) in chunks.iter_mut().enumerate() {
                    let value = bytes.as_mut_ptr() as *mut u64;
                    unsafe {
                        *value = values[index];
                    }
                }

                let _ = mmap.flush();
            }

            // Each program's name labels its `rezolus_bpf_recursion_misses`
            // slot; the slot is its position in the object, which is fixed.
            let prog_names: Vec<String> = skel
                .object()
                .progs()
                .map(|prog| prog.name().to_string_lossy().into_owned())
                .collect();
            if prog_names.len() > self.prog_stats.recursion_misses.entries() {
                warn!(
                    "{}: {} BPF programs, but rezolus_bpf_recursion_misses has {} slots; \
                     the rest are not published",
                    self.name,
                    prog_names.len(),
                    self.prog_stats.recursion_misses.entries()
                );
            }
            let mut recursion_misses = crate::agent::recursion_misses::RecursionMisses::new(
                self.prog_stats.recursion_misses,
            );
            // Whether a kprobe or tracepoint program's misses are counted
            // depends on the release; read it once.
            let release = super::kernel_release();
            #[allow(clippy::type_complexity)]
            let mut prog_infos: Vec<(Option<(u64, u64)>, Option<u64>)> =
                Vec::with_capacity(prog_names.len());

            initialized.store(true, Ordering::Relaxed);

            loop {
                // blocking wait until we are notified to start, no cpu consumed
                sync.wait_trigger();

                if let Some(ref rb) = ringbuffer {
                    let _ = rb.consume();
                    // Label the Kubernetes cgroups whose names have appeared
                    // since they were labelled: one atomic load when none is
                    // waiting.
                    crate::agent::kubernetes::retry();
                }

                for sweep in &map_sweeps {
                    match sweep {
                        MappedSweep::One(mmap, sweep) => sweep(atomic_values(mmap)),
                        MappedSweep::Many(mmaps, sweep) => {
                            let views: Vec<_> = mmaps.iter().map(atomic_values_mut).collect();
                            sweep(&views);
                        }
                    }
                }

                for v in &mut counters {
                    v.refresh();
                }

                for v in &mut histogram_batches {
                    v.refresh();
                }

                for v in &mut cpu_counters {
                    v.refresh();
                }

                for v in &mut filesystem_counters {
                    v.refresh();
                }

                for v in &mut packed_counters {
                    v.refresh();
                }

                for v in &mut cgroup_counters {
                    v.refresh();
                }

                // One `bpf_prog_get_info_by_fd` call per program gives the
                // run time, the run count and the recursion misses.
                let programs = self.prog_stats.programs.acquire();
                prog_infos.clear();
                prog_infos.extend(skel.object().progs().map(|prog| {
                    let mut info = libbpf_sys::bpf_prog_info::default();
                    let mut len = std::mem::size_of::<libbpf_sys::bpf_prog_info>() as u32;

                    let fd = prog.as_fd().as_raw_fd();

                    let result =
                        unsafe { libbpf_sys::bpf_prog_get_info_by_fd(fd, &mut info, &mut len) };

                    let ok = result == 0;
                    (
                        ok.then_some((info.run_time_ns, info.run_cnt)),
                        recursion_misses_reading(
                            ok,
                            len,
                            info.type_,
                            release,
                            info.recursion_misses,
                        ),
                    )
                }));

                recursion_misses.publish(
                    prog_names
                        .iter()
                        .map(String::as_str)
                        .zip(prog_infos.iter().map(|(_, misses)| *misses)),
                );
                programs.finish();

                let held = super::RUN_STATS_HELD.load(std::sync::atomic::Ordering::Relaxed);
                publish_run_stats(
                    &self.prog_stats,
                    held,
                    prog_infos.iter().map(|(run, _)| *run),
                );

                sync.notify();
            }
        });

        debug!(
            "{} waiting for sampler thread to finish initialization",
            self.name
        );

        loop {
            if thread.is_finished() {
                if let Err(e) = thread.join().unwrap() {
                    return Err(e);
                } else {
                    // the thread can't terminate without an error
                    unreachable!();
                }
            }

            if initialized2.load(Ordering::Relaxed) {
                break;
            }
        }

        debug!(
            "{} gathering perf thread sync primitives and join handles",
            self.name
        );

        let perf_sync = perf_sync_rx.try_iter().collect();
        let perf_threads = perf_threads_rx.try_iter().collect();

        debug!("{} completed BPF sampler initialization", self.name);

        Ok(AsyncBpf {
            thread,
            name: self.name,
            sync: sync2,
            perf_threads,
            perf_sync,
            perf_group: self.perf_group,
        })
    }

    /// Register a set of counters for this BPF sampler. The `name` is the BPF
    /// map name and the `counters` are a set of userspace lazy counters which
    /// must match the ordering used in the BPF map. `group` is the declared
    /// [`AcquisitionGroup`] whose acquisition brackets this map's refresh
    /// (single writer: the group must not be shared with any other read
    /// section). See `Counters` for more details on the assumptions and
    /// requirements.
    pub fn counters(
        mut self,
        name: &'static str,
        counters: Vec<&'static LazyCounter>,
        group: &'static AcquisitionGroup,
    ) -> Self {
        self.counters.push((name, counters, group));
        self
    }

    /// Register a histogram for this BPF sampler. The `name` is the BPF map
    /// name and the `histogram` is the userspace histogram. The histogram
    /// parameters used in both the BPF and userpsace histograms must match
    /// exactly. `group` is the declared [`AcquisitionGroup`] whose
    /// acquisition brackets this map's refresh.
    ///
    /// Unlike `counters`/`cpu_counters`, `group` here is NOT required to be
    /// unique per call: registering several histograms against the SAME
    /// group is how a multi-member metric family (e.g. syscall_latency's
    /// op-class latency histograms) shares one read section instead of
    /// getting one each — `build()` batches every `.histogram()` call that
    /// named the same group (by pointer identity) into one
    /// [`HistogramBatch`], stamped once per refresh. See its doc comment
    /// for the granularity rule (LIKE
    /// entities within one family share a group; DIFFERENT families get
    /// their own, even read back-to-back) and its `# Single-writer
    /// contract` section for what "not shared with any other read section"
    /// actually means once histograms can share a group: the group must
    /// still never be named by a `.counters()`/`.cpu_counters()` call, or
    /// by a histogram belonging to a conceptually different family.
    pub fn histogram(
        mut self,
        name: &'static str,
        histogram: &'static RwLockCounterHistogram,
        group: &'static AcquisitionGroup,
    ) -> Self {
        self.histograms.push((name, histogram, group));
        self
    }

    /// Register a map which is loaded from userspace values into the BPF
    /// program. This is useful for dynamic configuration or providing lookup
    /// tables.
    pub fn map(mut self, name: &'static str, values: Vec<u64>) -> Self {
        self.maps.push((name, values));
        self
    }

    /// Register a set of counters for this BPF sampler where just the
    /// individual CPU counters are tracked. `group` is the declared
    /// [`AcquisitionGroup`] whose acquisition brackets this map's refresh
    /// (single writer: the group must not be shared with any other read
    /// section). See `Counters` for more details on the details and
    /// assumptions for the BPF map.
    pub fn cpu_counters(
        mut self,
        name: &'static str,
        counters: Vec<&'static CounterGroup>,
        group: &'static AcquisitionGroup,
    ) -> Self {
        self.cpu_counters.push((name, counters, group));
        self
    }

    /// Register a set of per-filesystem counters: `name` is a BPF map laid
    /// out as `MAX_CPUS × MAX_FILESYSTEMS` cacheline-padded banks and
    /// `lookup` the `dev_t → slot` hash the program indexes it with (both
    /// from `bpf/filesystem.h`). Each `counters` entry is a `CounterGroup`
    /// of `MAX_FILESYSTEMS` slots, in the map's counter order; `identity`
    /// labels the slots with the mount. `group` brackets this map's refresh
    /// (single writer). See `FilesystemCounters` and `bpf/filesystems.rs`.
    pub fn filesystem_counters(
        mut self,
        name: &'static str,
        lookup: &'static str,
        counters: Vec<&'static CounterGroup>,
        group: &'static AcquisitionGroup,
        identity: &'static metriken::group::SlotIdentity,
    ) -> Self {
        self.filesystem_counters
            .push((name, lookup, counters, group, identity));
        self
    }

    /// Specify a perf event array name and an associated perf event.
    /// `counters` is the per-CPU target metric; `group` is the declared
    /// [`AcquisitionGroup`] whose acquisition brackets the perf-thread
    /// sweep that reads it (see `PerfCounters`/`AsyncBpf::refresh`'s
    /// bracket). Every `.perf_event()` call in one builder is merged, by
    /// the underlying `PerfCounters` machinery, into ONE per-CPU sweep
    /// triggered and joined together each refresh — so `group` must name
    /// the SAME `&'static AcquisitionGroup` across every call in a
    /// builder, exactly like several `.histogram()`/`.packed_counters()`
    /// calls sharing one like-entities group (debug-asserted).
    pub fn perf_event(
        mut self,
        name: &'static str,
        event: PerfEvent,
        counters: &'static CounterGroup,
        group: &'static AcquisitionGroup,
    ) -> Self {
        self.perf_events.push((name, event, counters));

        if let Some(existing) = self.perf_group {
            // A real assert, not debug_assert: this runs once at sampler init
            // (not a hot path), and a silent mismatch in release would leave
            // the second group's window slot permanently unstamped — a
            // never-advancing window with no diagnostic.
            assert!(
                std::ptr::eq(existing, group),
                "all .perf_event() calls in one BpfBuilder must share the same \
                 AcquisitionGroup: the underlying per-CPU sweep merges them into \
                 one read section regardless of how many .perf_event() calls \
                 registered it"
            );
        } else {
            self.perf_group = Some(group);
        }

        self
    }

    /// Register a set of packed counters. The `name` is the BPF map name and
    /// the `counters` are a set of userspace dynamic counters. The BPF map is
    /// expected to be densely packed, meaning there is no padding. The order of
    /// the `counters` must exactly match the order in the BPF map.
    ///
    /// `group` is the declared [`AcquisitionGroup`] this map's values belong
    /// to. Unlike `counters`/`cpu_counters`, `PackedCounters` never calls
    /// `acquire()`/`finish()` itself — there is no `refresh()`-time read to
    /// bracket, since values are read directly from the mmap by the
    /// exposition code. `group` is marked
    /// [reader-stamped](crate::agent::timing::AcquisitionGroup::set_reader_stamped)
    /// instead, and `create`/`create_v3` bracket its window at exposition
    /// time. As with `histogram`, `group` is NOT required to be unique per
    /// call — several `.packed_counters()` calls naming the same group (the
    /// like-entities case, e.g. `cpu_bandwidth`'s cgroup maps) share
    /// one window, not one each.
    pub fn packed_counters(
        mut self,
        name: &'static str,
        counters: &'static CounterGroup,
        group: &'static AcquisitionGroup,
    ) -> Self {
        self.packed_counters.push((name, counters, group));
        self
    }

    /// Register a per-cgroup counter map with `CGROUP_SHARDS` copies of
    /// `MAX_CGROUPS` counters (`cgroup_add()`/`cgroup_incr()` in
    /// `bpf/cgroup.h`). `counters` has one entry per cgroup slot and
    /// `identity` is the sampler's cgroup identity, whose live slots are the
    /// ones summed. Calls naming the same `group` are read in one sweep and
    /// must name the same `identity`. The group must be declared with
    /// `AcquisitionGroup::new_slotted`. See `CgroupCounters`.
    pub fn cgroup_counters(
        mut self,
        name: &'static str,
        counters: &'static CounterGroup,
        group: &'static AcquisitionGroup,
        identity: &'static SlotIdentity,
    ) -> Self {
        self.cgroup_counters.push((name, counters, group, identity));
        self
    }

    /// Register a set of sparse packed counters. Alias for `packed_counters`
    /// since metriken's `CounterGroup` uses sparse metadata by default —
    /// both dense (`cpu_bandwidth`'s cgroup maps) and sparse (task) packed groups resolve their
    /// V3 declared-group membership from registration (metadata presence),
    /// not from a walked bound; see `create_v3`'s reader-stamped handling.
    pub fn sparse_packed_counters(
        self,
        name: &'static str,
        counters: &'static CounterGroup,
        group: &'static AcquisitionGroup,
    ) -> Self {
        self.packed_counters(name, counters, group)
    }

    pub fn ringbuf_handler(mut self, name: &'static str, handler: fn(&[u8]) -> i32) -> Self {
        self.ringbuf_handler.push((name, handler));
        self
    }

    /// Run `sweep` after every ringbuf drain with a read-only view of the
    /// named map's values, for a sampler that checks what userspace holds
    /// against the BPF side's state. The map must be `BPF_F_MMAPABLE` with
    /// 8-byte values; the BPF side keeps writing it, so `sweep` reads each
    /// value with an atomic load.
    pub fn map_sweep(mut self, name: &'static str, sweep: MapSweep) -> Self {
        self.map_sweeps.push(Sweep::One(name, sweep));
        self
    }

    /// Run `sweep` after every ringbuf drain with writable views of the named
    /// maps' values, in the order named, for a sampler that moves values
    /// between maps the BPF side is writing. Each map must be
    /// `BPF_F_MMAPABLE` with 8-byte values; `sweep` reads and writes each
    /// value with atomic operations. Runs in registration order with the
    /// `map_sweep` callbacks.
    pub fn maps_sweep_mut(mut self, names: &'static [&'static str], sweep: MapsSweep) -> Self {
        self.map_sweeps.push(Sweep::Many(names, sweep));
        self
    }

    /// Run `f` on the open skeleton after program selection and before
    /// `load()`. Meant for read-only data: a `const volatile` global in the
    /// program appears in the skeleton's `maps.rodata_data`, and a value
    /// written here is what the verifier sees at load, so a branch on it is
    /// removed from the loaded program rather than tested on every run. The
    /// closure runs on the sampler's initialization thread.
    pub fn pre_load(
        mut self,
        f: impl FnOnce(&mut <T as SkelBuilder<'static>>::Output) + Send + 'static,
    ) -> Self {
        self.pre_load.push(Box::new(f));
        self
    }

    /// Specify which BPF programs to enable. By default, all programs in the
    /// skeleton are enabled. When this method is called, only the listed
    /// programs will be loaded and attached; all others will have autoload
    /// disabled.
    ///
    /// This is useful for architecture-specific program selection, where
    /// different probe types are needed on different platforms (e.g., using
    /// a tracepoint on x86_64 but a kprobe on ARM64).
    ///
    /// # Example
    ///
    /// ```ignore
    /// // On ARM64, only attach the kprobe version
    /// BpfBuilder::new(...)
    ///     .enabled_programs(&["tlb_finish_mmu"])
    ///     .build()?;
    ///
    /// // On x86_64, only attach the tracepoint version
    /// BpfBuilder::new(...)
    ///     .enabled_programs(&["tlb_flush_btf"])
    ///     .build()?;
    /// ```
    pub fn enabled_programs(mut self, names: &[&'static str]) -> Self {
        self.enabled_programs = Some(names.iter().copied().collect());
        self
    }

    /// Specify BPF programs to disable (autoload off). Unlike
    /// [`Self::enabled_programs`], which is an allowlist, this is a denylist:
    /// only the named programs are disabled; everything else loads as usual.
    ///
    /// Use this to drop the unused variant when a sampler defines both a
    /// `tp_btf` and a `raw_tp` version of a hook, selecting at runtime on
    /// [`crate::agent::bpf::kernel_has_btf`].
    ///
    /// # Example
    ///
    /// ```ignore
    /// BpfBuilder::new(...)
    ///     .disabled_programs(if kernel_has_btf() {
    ///         &["handle__sched_switch_raw"]
    ///     } else {
    ///         &["handle__sched_switch_btf"]
    ///     })
    ///     .build()?;
    /// ```
    pub fn disabled_programs(mut self, names: &[&'static str]) -> Self {
        self.disabled_programs = Some(names.iter().copied().collect());
        self
    }

    /// Specify BPF programs this kernel cannot run, as `(program, capability
    /// label, reason)`. Each is left unloaded, like [`Self::disabled_programs`],
    /// and is reported in the sampler's status as an unsupported program, so
    /// the sampler's health reads unsupported rather than healthy while the
    /// series it fed read 0.
    ///
    /// Use [`Self::disabled_programs`] for a program whose twin does its work
    /// or that config turned off, and this for a capability this kernel
    /// cannot provide.
    pub fn unavailable_programs(
        mut self,
        items: &[(&'static str, &'static str, &'static str)],
    ) -> Self {
        self.unavailable_programs.extend_from_slice(items);
        self
    }

    /// Attach human capability labels to programs so health reasons read well
    /// (e.g. `("cpuacct_account_field_kprobe", "CPU time by category")`).
    /// Intent is unaffected (stays `Required` unless also set via
    /// [`Self::driver_programs`]).
    pub fn required_programs(mut self, items: &[(&'static str, &'static str)]) -> Self {
        for (prog, label) in items {
            self.program_labels.insert(prog, label);
        }
        self
    }

    /// Declare per-driver probes. `driver` is the sysfs driver name (e.g.
    /// `virtio_net`, `mlx5_core`), which may differ from the probe symbol
    /// prefix. Such a probe is expected to attach iff its driver is bound to a
    /// present device; otherwise its non-attach is silent (not a problem).
    pub fn driver_programs(mut self, items: &[(&'static str, &'static str)]) -> Self {
        for (prog, driver) in items {
            self.program_intents.insert(
                prog,
                crate::agent::sampler_status::ProbeIntent::Driver {
                    driver: (*driver).to_string(),
                },
            );
        }
        self
    }
}

#[cfg(test)]
mod run_stat_tests {
    use super::{
        publish_run_stats, recursion_misses_reading, run_stat_is_reading, BpfProgStats,
        RECURSION_MISSES_END,
    };
    use crate::agent::timing::AcquisitionGroup;
    use metriken::{Counter, CounterGroup, Lazy, LazyCounter};

    static MISSES: CounterGroup = CounterGroup::new(1);
    static PROGRAMS: AcquisitionGroup =
        AcquisitionGroup::new_slotted("run_stat_tests", "run_stat_tests_programs");

    const TRACING: u32 = libbpf_sys::BPF_PROG_TYPE_TRACING;
    const NEW: Option<(u32, u32)> = Some((7, 0));

    /// `recursion_misses` is a reading only when the call succeeded and the
    /// kernel's `bpf_prog_info` reaches the field (5.12+): a shorter length
    /// leaves the zero this agent initialized, which is not a reading.
    #[test]
    fn recursion_misses_needs_a_kernel_that_has_the_field() {
        let full = std::mem::size_of::<libbpf_sys::bpf_prog_info>() as u32;
        assert_eq!(
            recursion_misses_reading(true, full, TRACING, NEW, 0),
            Some(0)
        );
        assert_eq!(
            recursion_misses_reading(true, full, TRACING, NEW, 7),
            Some(7)
        );
        assert_eq!(
            recursion_misses_reading(true, RECURSION_MISSES_END, TRACING, NEW, 7),
            Some(7)
        );
        assert_eq!(
            recursion_misses_reading(true, RECURSION_MISSES_END - 1, TRACING, NEW, 0),
            None
        );
        assert_eq!(recursion_misses_reading(false, full, TRACING, NEW, 0), None);
    }

    /// A kprobe or classic tracepoint program's zero before 6.7 is not a
    /// reading: `trace_call_bpf` does not count its skips there.
    #[test]
    fn recursion_misses_of_kprobes_need_6_7() {
        let full = std::mem::size_of::<libbpf_sys::bpf_prog_info>() as u32;
        for prog_type in [
            libbpf_sys::BPF_PROG_TYPE_KPROBE,
            libbpf_sys::BPF_PROG_TYPE_TRACEPOINT,
        ] {
            assert_eq!(
                recursion_misses_reading(true, full, prog_type, Some((6, 6)), 0),
                None
            );
            assert_eq!(
                recursion_misses_reading(true, full, prog_type, None, 0),
                None
            );
            assert_eq!(
                recursion_misses_reading(true, full, prog_type, Some((6, 7)), 3),
                Some(3)
            );
        }
    }

    /// The type numbers `recursion_misses` matches on, built on every
    /// platform, are the kernel's.
    #[test]
    fn recursion_misses_type_numbers_are_the_kernels() {
        use crate::agent::recursion_misses::{BPF_PROG_TYPE_KPROBE, BPF_PROG_TYPE_TRACEPOINT};
        assert_eq!(BPF_PROG_TYPE_KPROBE, libbpf_sys::BPF_PROG_TYPE_KPROBE);
        assert_eq!(
            BPF_PROG_TYPE_TRACEPOINT,
            libbpf_sys::BPF_PROG_TYPE_TRACEPOINT
        );
    }

    /// Through `publish_run_stats`, as the sampler thread calls it: a total
    /// of 0 is published while the fd is held, and nothing is published
    /// without it or when no program's info was read.
    #[test]
    fn publish_writes_a_zero_only_while_the_stats_fd_is_held() {
        static HELD_TIME: LazyCounter = LazyCounter::new(Counter::default);
        static HELD_COUNT: LazyCounter = LazyCounter::new(Counter::default);
        let held = BpfProgStats {
            run_time: &HELD_TIME,
            run_count: &HELD_COUNT,
            recursion_misses: &MISSES,
            programs: &PROGRAMS,
        };
        publish_run_stats(&held, true, [Some((0, 0)), None]);
        assert_eq!(Lazy::get(&HELD_TIME).map(|c| c.value()), Some(0));
        assert_eq!(Lazy::get(&HELD_COUNT).map(|c| c.value()), Some(0));

        static FREE_TIME: LazyCounter = LazyCounter::new(Counter::default);
        static FREE_COUNT: LazyCounter = LazyCounter::new(Counter::default);
        let free = BpfProgStats {
            run_time: &FREE_TIME,
            run_count: &FREE_COUNT,
            recursion_misses: &MISSES,
            programs: &PROGRAMS,
        };
        publish_run_stats(&free, false, [Some((0, 0))]);
        assert!(Lazy::get(&FREE_TIME).is_none());
        assert!(Lazy::get(&FREE_COUNT).is_none());

        static NONE_TIME: LazyCounter = LazyCounter::new(Counter::default);
        static NONE_COUNT: LazyCounter = LazyCounter::new(Counter::default);
        let none = BpfProgStats {
            run_time: &NONE_TIME,
            run_count: &NONE_COUNT,
            recursion_misses: &MISSES,
            programs: &PROGRAMS,
        };
        publish_run_stats(&none, true, [None, None]);
        assert!(Lazy::get(&NONE_TIME).is_none());
        assert!(Lazy::get(&NONE_COUNT).is_none());

        publish_run_stats(&free, false, [Some((5, 2)), Some((3, 1))]);
        assert_eq!(Lazy::get(&FREE_TIME).map(|c| c.value()), Some(8));
        assert_eq!(Lazy::get(&FREE_COUNT).map(|c| c.value()), Some(3));
    }

    #[test]
    fn zero_is_a_reading_while_the_agent_holds_the_stats_fd() {
        assert!(run_stat_is_reading(true, true, 0));
        assert!(run_stat_is_reading(true, true, 7));
    }

    #[test]
    fn zero_is_not_a_reading_without_the_stats_fd() {
        assert!(!run_stat_is_reading(false, true, 0));
        assert!(run_stat_is_reading(false, true, 7));
    }

    #[test]
    fn nothing_is_a_reading_when_no_program_info_was_read() {
        assert!(!run_stat_is_reading(true, false, 0));
        assert!(!run_stat_is_reading(false, false, 0));
    }
}
