use crate::common::HISTOGRAM_GROUPING_POWER;
use metriken::*;

use crate::agent::timing::AcquisitionGroup;
use crate::agent::{MAX_CGROUPS, MAX_CPUS};
use linkme::distributed_slice;

// this is hard-coded still and must match the BPF histograms which are fixed to
// use 2^64-1 as the max value
static LATENCY_HISTOGRAM_MAX: u8 = 64;

// Registered here (not in mod.rs) because this file is also `include!`d
// directly on non-Linux platforms (see `syscall/mod.rs`'s
// `#[cfg(not(target_os = "linux"))] mod stats` fallback) to keep metric
// identity stable across platforms, while `mod.rs`'s BPF sampler code is
// Linux-only.
//
// The `syscall` sampler replaced `syscall_counts` and `syscall_latency`; the
// acquisition groups keep the names they had under those samplers.
//
/// Brackets the `counters` map's refresh (single writer: this sampler's
/// own BPF refresh path). The map holds one bank of the op counters (`OPS`) per
/// CPU (padded to 24, three cachelines), read with `cpu_counters`, so each `syscall{op}` is a per-CPU group.
pub static COUNTERS_ACQ: AcquisitionGroup = AcquisitionGroup::new(
    crate::agent::samplers::bpf_sampler_name("syscall"),
    "syscall_counts_counters",
);

#[distributed_slice(crate::agent::samplers::ACQUISITION_GROUPS)]
static COUNTERS_ACQ_REG: &'static AcquisitionGroup = &COUNTERS_ACQ;

// Per-cgroup (`CgroupCounters`) group for the per-cgroup
// syscall-class breakdown — see `docs/principles.md` principle 18 and
// `crate::agent::timing::AcquisitionGroup::new_slotted`. All the
// `CGROUP_SYSCALL_*` counters below share this ONE group: they are all the
// `cgroup_syscall` metric family (distinguished by the `op` label, backed
// by one BPF map each) — the exact like-entities shape principle 18
// cites `syscall_latency`'s op-class histograms for (see that sampler's
// stats.rs), applied here to counters instead of histograms.
pub static CGROUP_COUNTERS_ACQ: AcquisitionGroup = AcquisitionGroup::new_slotted(
    crate::agent::samplers::bpf_sampler_name("syscall"),
    "syscall_counts_cgroup",
);

#[distributed_slice(crate::agent::samplers::ACQUISITION_GROUPS)]
static CGROUP_COUNTERS_ACQ_REG: &'static AcquisitionGroup = &CGROUP_COUNTERS_ACQ;

/*
 * bpf prog stats
 */

#[metric(
    name = "rezolus_bpf_run_count",
    description = "The number of times Rezolus BPF programs have been run",
    metadata = { sampler = "syscall"}
)]
pub static BPF_RUN_COUNT: LazyCounter = LazyCounter::new(Counter::default);

#[metric(
    name = "rezolus_bpf_run_time",
    description = "The amount of time Rezolus BPF programs have been executing",
    metadata = { unit = "nanoseconds", sampler = "syscall"}
)]
pub static BPF_RUN_TIME: LazyCounter = LazyCounter::new(Counter::default);

// The kernel's `recursion_misses` for each of this sampler's programs, read
// with the run time and run count. One slot per program, labelled `program`;
// see `agent::recursion_misses`.
pub static BPF_PROGRAMS_ACQ: AcquisitionGroup = AcquisitionGroup::new_slotted(
    crate::agent::samplers::bpf_sampler_name("syscall"),
    "syscall_bpf_programs",
);

#[distributed_slice(crate::agent::samplers::ACQUISITION_GROUPS)]
static BPF_PROGRAMS_ACQ_REG: &'static AcquisitionGroup = &BPF_PROGRAMS_ACQ;

#[metric(
    name = "rezolus_bpf_recursion_misses",
    description = "The number of runs of a BPF program that the kernel skipped because a recursion guard was already held on that CPU",
    metadata = { sampler = "syscall", acq_group = "syscall_bpf_programs" }
)]
pub static BPF_RECURSION_MISSES: CounterGroup =
    CounterGroup::new(crate::agent::recursion_misses::MAX_BPF_PROGRAMS);

/*
 * per-CPU: one `CounterGroup` per op, one entry per CPU. The totals the
 * dashboards show are `sum(...)` over CPUs (docs/principles.md principle 9).
 */

#[metric(
    name = "syscall",
    description = "The number of syscalls",
    metadata = { unit = "syscalls", op = "other", acq_group = "syscall_counts_counters" }
)]
pub static SYSCALL_OTHER: CounterGroup = CounterGroup::new(MAX_CPUS);

#[metric(
    name = "syscall",
    description = "The number of syscalls",
    metadata = { unit = "syscalls", op = "read", acq_group = "syscall_counts_counters" }
)]
pub static SYSCALL_READ: CounterGroup = CounterGroup::new(MAX_CPUS);

#[metric(
    name = "syscall",
    description = "The number of syscalls",
    metadata = { unit = "syscalls", op = "write", acq_group = "syscall_counts_counters" }
)]
pub static SYSCALL_WRITE: CounterGroup = CounterGroup::new(MAX_CPUS);

#[metric(
    name = "syscall",
    description = "The number of syscalls",
    metadata = { unit = "syscalls", op = "poll", acq_group = "syscall_counts_counters" }
)]
pub static SYSCALL_POLL: CounterGroup = CounterGroup::new(MAX_CPUS);

#[metric(
    name = "syscall",
    description = "The number of syscalls",
    metadata = { unit = "syscalls", op = "lock", acq_group = "syscall_counts_counters" }
)]
pub static SYSCALL_LOCK: CounterGroup = CounterGroup::new(MAX_CPUS);

#[metric(
    name = "syscall",
    description = "The number of syscalls",
    metadata = { unit = "syscalls", op = "time", acq_group = "syscall_counts_counters" }
)]
pub static SYSCALL_TIME: CounterGroup = CounterGroup::new(MAX_CPUS);

#[metric(
    name = "syscall",
    description = "The number of syscalls",
    metadata = { unit = "syscalls", op = "sleep", acq_group = "syscall_counts_counters" }
)]
pub static SYSCALL_SLEEP: CounterGroup = CounterGroup::new(MAX_CPUS);

#[metric(
    name = "syscall",
    description = "The number of syscalls",
    metadata = { unit = "syscalls", op = "socket", acq_group = "syscall_counts_counters" }
)]
pub static SYSCALL_SOCKET: CounterGroup = CounterGroup::new(MAX_CPUS);

#[metric(
    name = "syscall",
    description = "The number of syscalls",
    metadata = { unit = "syscalls", op = "yield", acq_group = "syscall_counts_counters" }
)]
pub static SYSCALL_YIELD: CounterGroup = CounterGroup::new(MAX_CPUS);

#[metric(
    name = "syscall",
    description = "The number of syscalls",
    metadata = { unit = "syscalls", op = "filesystem", acq_group = "syscall_counts_counters" }
)]
pub static SYSCALL_FILESYSTEM: CounterGroup = CounterGroup::new(MAX_CPUS);

#[metric(
    name = "syscall",
    description = "The number of syscalls",
    metadata = { unit = "syscalls", op = "memory", acq_group = "syscall_counts_counters" }
)]
pub static SYSCALL_MEMORY: CounterGroup = CounterGroup::new(MAX_CPUS);

#[metric(
    name = "syscall",
    description = "The number of syscalls",
    metadata = { unit = "syscalls", op = "process", acq_group = "syscall_counts_counters" }
)]
pub static SYSCALL_PROCESS: CounterGroup = CounterGroup::new(MAX_CPUS);

#[metric(
    name = "syscall",
    description = "The number of syscalls",
    metadata = { unit = "syscalls", op = "query", acq_group = "syscall_counts_counters" }
)]
pub static SYSCALL_QUERY: CounterGroup = CounterGroup::new(MAX_CPUS);

#[metric(
    name = "syscall",
    description = "The number of syscalls",
    metadata = { unit = "syscalls", op = "ipc", acq_group = "syscall_counts_counters" }
)]
pub static SYSCALL_IPC: CounterGroup = CounterGroup::new(MAX_CPUS);

#[metric(
    name = "syscall",
    description = "The number of syscalls",
    metadata = { unit = "syscalls", op = "timer", acq_group = "syscall_counts_counters" }
)]
pub static SYSCALL_TIMER: CounterGroup = CounterGroup::new(MAX_CPUS);

#[metric(
    name = "syscall",
    description = "The number of syscalls",
    metadata = { unit = "syscalls", op = "event", acq_group = "syscall_counts_counters" }
)]
pub static SYSCALL_EVENT: CounterGroup = CounterGroup::new(MAX_CPUS);

#[metric(
    name = "syscall",
    description = "The number of syscalls",
    metadata = { unit = "syscalls", op = "sync", acq_group = "syscall_counts_counters" }
)]
pub static SYSCALL_SYNC: CounterGroup = CounterGroup::new(MAX_CPUS);

#[metric(
    name = "syscall",
    description = "The number of syscalls",
    metadata = { unit = "syscalls", op = "transfer", acq_group = "syscall_counts_counters" }
)]
pub static SYSCALL_TRANSFER: CounterGroup = CounterGroup::new(MAX_CPUS);

#[metric(
    name = "syscall",
    description = "The number of syscalls",
    metadata = { unit = "syscalls", op = "exec", acq_group = "syscall_counts_counters" }
)]
pub static SYSCALL_EXEC: CounterGroup = CounterGroup::new(MAX_CPUS);

#[metric(
    name = "syscall",
    description = "The number of syscalls",
    metadata = { unit = "syscalls", op = "clone", acq_group = "syscall_counts_counters" }
)]
pub static SYSCALL_CLONE: CounterGroup = CounterGroup::new(MAX_CPUS);

#[metric(
    name = "syscall",
    description = "The number of syscalls",
    metadata = { unit = "syscalls", op = "metadata", acq_group = "syscall_counts_counters" }
)]
pub static SYSCALL_METADATA: CounterGroup = CounterGroup::new(MAX_CPUS);

/*
 * per-cgroup
 */

#[metric(
    name = "cgroup_syscall",
    description = "The number of syscalls on a per-cgroup basis",
    metadata = { unit = "syscalls", op = "other", acq_group = "syscall_counts_cgroup" }
)]
pub static CGROUP_SYSCALL_OTHER: CounterGroup = CounterGroup::new(MAX_CGROUPS);

#[metric(
    name = "cgroup_syscall",
    description = "The number of syscalls on a per-cgroup basis",
    metadata = { unit = "syscalls", op = "read", acq_group = "syscall_counts_cgroup" }
)]
pub static CGROUP_SYSCALL_READ: CounterGroup = CounterGroup::new(MAX_CGROUPS);

#[metric(
    name = "cgroup_syscall",
    description = "The number of syscalls on a per-cgroup basis",
    metadata = { unit = "syscalls", op = "write", acq_group = "syscall_counts_cgroup" }
)]
pub static CGROUP_SYSCALL_WRITE: CounterGroup = CounterGroup::new(MAX_CGROUPS);

#[metric(
    name = "cgroup_syscall",
    description = "The number of syscalls on a per-cgroup basis",
    metadata = { unit = "syscalls", op = "poll", acq_group = "syscall_counts_cgroup" }
)]
pub static CGROUP_SYSCALL_POLL: CounterGroup = CounterGroup::new(MAX_CGROUPS);

#[metric(
    name = "cgroup_syscall",
    description = "The number of syscalls on a per-cgroup basis",
    metadata = { unit = "syscalls", op = "lock", acq_group = "syscall_counts_cgroup" }
)]
pub static CGROUP_SYSCALL_LOCK: CounterGroup = CounterGroup::new(MAX_CGROUPS);

#[metric(
    name = "cgroup_syscall",
    description = "The number of syscalls on a per-cgroup basis",
    metadata = { unit = "syscalls", op = "time", acq_group = "syscall_counts_cgroup" }
)]
pub static CGROUP_SYSCALL_TIME: CounterGroup = CounterGroup::new(MAX_CGROUPS);

#[metric(
    name = "cgroup_syscall",
    description = "The number of syscalls on a per-cgroup basis",
    metadata = { unit = "syscalls", op = "sleep", acq_group = "syscall_counts_cgroup" }
)]
pub static CGROUP_SYSCALL_SLEEP: CounterGroup = CounterGroup::new(MAX_CGROUPS);

#[metric(
    name = "cgroup_syscall",
    description = "The number of syscalls on a per-cgroup basis",
    metadata = { unit = "syscalls", op = "socket", acq_group = "syscall_counts_cgroup" }
)]
pub static CGROUP_SYSCALL_SOCKET: CounterGroup = CounterGroup::new(MAX_CGROUPS);

#[metric(
    name = "cgroup_syscall",
    description = "The number of syscalls on a per-cgroup basis",
    metadata = { unit = "syscalls", op = "yield", acq_group = "syscall_counts_cgroup" }
)]
pub static CGROUP_SYSCALL_YIELD: CounterGroup = CounterGroup::new(MAX_CGROUPS);

#[metric(
    name = "cgroup_syscall",
    description = "The number of syscalls on a per-cgroup basis",
    metadata = { unit = "syscalls", op = "filesystem", acq_group = "syscall_counts_cgroup" }
)]
pub static CGROUP_SYSCALL_FILESYSTEM: CounterGroup = CounterGroup::new(MAX_CGROUPS);

#[metric(
    name = "cgroup_syscall",
    description = "The number of syscalls on a per-cgroup basis",
    metadata = { unit = "syscalls", op = "memory", acq_group = "syscall_counts_cgroup" }
)]
pub static CGROUP_SYSCALL_MEMORY: CounterGroup = CounterGroup::new(MAX_CGROUPS);

#[metric(
    name = "cgroup_syscall",
    description = "The number of syscalls on a per-cgroup basis",
    metadata = { unit = "syscalls", op = "process", acq_group = "syscall_counts_cgroup" }
)]
pub static CGROUP_SYSCALL_PROCESS: CounterGroup = CounterGroup::new(MAX_CGROUPS);

#[metric(
    name = "cgroup_syscall",
    description = "The number of syscalls on a per-cgroup basis",
    metadata = { unit = "syscalls", op = "query", acq_group = "syscall_counts_cgroup" }
)]
pub static CGROUP_SYSCALL_QUERY: CounterGroup = CounterGroup::new(MAX_CGROUPS);

#[metric(
    name = "cgroup_syscall",
    description = "The number of syscalls on a per-cgroup basis",
    metadata = { unit = "syscalls", op = "ipc", acq_group = "syscall_counts_cgroup" }
)]
pub static CGROUP_SYSCALL_IPC: CounterGroup = CounterGroup::new(MAX_CGROUPS);

#[metric(
    name = "cgroup_syscall",
    description = "The number of syscalls on a per-cgroup basis",
    metadata = { unit = "syscalls", op = "timer", acq_group = "syscall_counts_cgroup" }
)]
pub static CGROUP_SYSCALL_TIMER: CounterGroup = CounterGroup::new(MAX_CGROUPS);

#[metric(
    name = "cgroup_syscall",
    description = "The number of syscalls on a per-cgroup basis",
    metadata = { unit = "syscalls", op = "event", acq_group = "syscall_counts_cgroup" }
)]
pub static CGROUP_SYSCALL_EVENT: CounterGroup = CounterGroup::new(MAX_CGROUPS);

#[metric(
    name = "cgroup_syscall",
    description = "The number of syscalls on a per-cgroup basis",
    metadata = { unit = "syscalls", op = "sync", acq_group = "syscall_counts_cgroup" }
)]
pub static CGROUP_SYSCALL_SYNC: CounterGroup = CounterGroup::new(MAX_CGROUPS);

#[metric(
    name = "cgroup_syscall",
    description = "The number of syscalls on a per-cgroup basis",
    metadata = { unit = "syscalls", op = "transfer", acq_group = "syscall_counts_cgroup" }
)]
pub static CGROUP_SYSCALL_TRANSFER: CounterGroup = CounterGroup::new(MAX_CGROUPS);

#[metric(
    name = "cgroup_syscall",
    description = "The number of syscalls on a per-cgroup basis",
    metadata = { unit = "syscalls", op = "exec", acq_group = "syscall_counts_cgroup" }
)]
pub static CGROUP_SYSCALL_EXEC: CounterGroup = CounterGroup::new(MAX_CGROUPS);

#[metric(
    name = "cgroup_syscall",
    description = "The number of syscalls on a per-cgroup basis",
    metadata = { unit = "syscalls", op = "clone", acq_group = "syscall_counts_cgroup" }
)]
pub static CGROUP_SYSCALL_CLONE: CounterGroup = CounterGroup::new(MAX_CGROUPS);

#[metric(
    name = "cgroup_syscall",
    description = "The number of syscalls on a per-cgroup basis",
    metadata = { unit = "syscalls", op = "metadata", acq_group = "syscall_counts_cgroup" }
)]
pub static CGROUP_SYSCALL_METADATA: CounterGroup = CounterGroup::new(MAX_CGROUPS);

/*
 * latency
 */

// ONE group for all the syscall-class latency histograms: they are LIKE
// ENTITIES — instances of a single "syscall latency" family distinguished
// by the `op` label — read back-to-back as one sweep, not one read section
// each. See the `# Granularity rule` on
// `crate::agent::samplers::ACQUISITION_GROUPS` and
// docs/journal/2026-08-17-window-sidecar-cost.md's addendum, which names
// syscall_latency explicitly as the collapse-to-one-group case. Mechanism:
// `BpfBuilder::histogram` batches every call naming this same group into
// one `HistogramBatch`, so the group is stamped once per refresh, not once
// per histogram — see `bpf/histogram.rs`.
pub static LATENCIES_ACQ: AcquisitionGroup = AcquisitionGroup::new(
    crate::agent::samplers::bpf_sampler_name("syscall"),
    "syscall_latency_latencies",
);

#[distributed_slice(crate::agent::samplers::ACQUISITION_GROUPS)]
static LATENCIES_ACQ_REG: &'static AcquisitionGroup = &LATENCIES_ACQ;

/*
 * system-wide
 */

#[metric(
    name = "syscall_latency",
    description = "Distribution of syscall latencies",
    metadata = { unit = "nanoseconds", op = "other", acq_group = "syscall_latency_latencies" }
)]
pub static SYSCALL_OTHER_LATENCY: RwLockCounterHistogram =
    RwLockCounterHistogram::new(HISTOGRAM_GROUPING_POWER, LATENCY_HISTOGRAM_MAX);

#[metric(
    name = "syscall_latency",
    description = "Distribution of syscall latencies",
    metadata = { unit = "nanoseconds", op = "read", acq_group = "syscall_latency_latencies" }
)]
pub static SYSCALL_READ_LATENCY: RwLockCounterHistogram =
    RwLockCounterHistogram::new(HISTOGRAM_GROUPING_POWER, LATENCY_HISTOGRAM_MAX);

#[metric(
    name = "syscall_latency",
    description = "Distribution of syscall latencies",
    metadata = { unit = "nanoseconds", op = "write", acq_group = "syscall_latency_latencies" }
)]
pub static SYSCALL_WRITE_LATENCY: RwLockCounterHistogram =
    RwLockCounterHistogram::new(HISTOGRAM_GROUPING_POWER, LATENCY_HISTOGRAM_MAX);

#[metric(
    name = "syscall_latency",
    description = "Distribution of syscall latencies",
    metadata = { unit = "nanoseconds", op = "poll", acq_group = "syscall_latency_latencies" }
)]
pub static SYSCALL_POLL_LATENCY: RwLockCounterHistogram =
    RwLockCounterHistogram::new(HISTOGRAM_GROUPING_POWER, LATENCY_HISTOGRAM_MAX);

#[metric(
    name = "syscall_latency",
    description = "Distribution of syscall latencies",
    metadata = { unit = "nanoseconds", op = "lock", acq_group = "syscall_latency_latencies" }
)]
pub static SYSCALL_LOCK_LATENCY: RwLockCounterHistogram =
    RwLockCounterHistogram::new(HISTOGRAM_GROUPING_POWER, LATENCY_HISTOGRAM_MAX);

#[metric(
    name = "syscall_latency",
    description = "Distribution of syscall latencies",
    metadata = { unit = "nanoseconds", op = "time", acq_group = "syscall_latency_latencies" }
)]
pub static SYSCALL_TIME_LATENCY: RwLockCounterHistogram =
    RwLockCounterHistogram::new(HISTOGRAM_GROUPING_POWER, LATENCY_HISTOGRAM_MAX);

#[metric(
    name = "syscall_latency",
    description = "Distribution of syscall latencies",
    metadata = { unit = "nanoseconds", op = "sleep", acq_group = "syscall_latency_latencies" }
)]
pub static SYSCALL_SLEEP_LATENCY: RwLockCounterHistogram =
    RwLockCounterHistogram::new(HISTOGRAM_GROUPING_POWER, LATENCY_HISTOGRAM_MAX);

#[metric(
    name = "syscall_latency",
    description = "Distribution of syscall latencies",
    metadata = { unit = "nanoseconds", op = "socket", acq_group = "syscall_latency_latencies" }
)]
pub static SYSCALL_SOCKET_LATENCY: RwLockCounterHistogram =
    RwLockCounterHistogram::new(HISTOGRAM_GROUPING_POWER, LATENCY_HISTOGRAM_MAX);

#[metric(
    name = "syscall_latency",
    description = "Distribution of syscall latencies",
    metadata = { unit = "nanoseconds", op = "yield", acq_group = "syscall_latency_latencies" }
)]
pub static SYSCALL_YIELD_LATENCY: RwLockCounterHistogram =
    RwLockCounterHistogram::new(HISTOGRAM_GROUPING_POWER, LATENCY_HISTOGRAM_MAX);

#[metric(
    name = "syscall_latency",
    description = "Distribution of syscall latencies",
    metadata = { unit = "nanoseconds", op = "filesystem", acq_group = "syscall_latency_latencies" }
)]
pub static SYSCALL_FILESYSTEM_LATENCY: RwLockCounterHistogram =
    RwLockCounterHistogram::new(HISTOGRAM_GROUPING_POWER, LATENCY_HISTOGRAM_MAX);

#[metric(
    name = "syscall_latency",
    description = "Distribution of syscall latencies",
    metadata = { unit = "nanoseconds", op = "memory", acq_group = "syscall_latency_latencies" }
)]
pub static SYSCALL_MEMORY_LATENCY: RwLockCounterHistogram =
    RwLockCounterHistogram::new(HISTOGRAM_GROUPING_POWER, LATENCY_HISTOGRAM_MAX);

#[metric(
    name = "syscall_latency",
    description = "Distribution of syscall latencies",
    metadata = { unit = "nanoseconds", op = "process", acq_group = "syscall_latency_latencies" }
)]
pub static SYSCALL_PROCESS_LATENCY: RwLockCounterHistogram =
    RwLockCounterHistogram::new(HISTOGRAM_GROUPING_POWER, LATENCY_HISTOGRAM_MAX);

#[metric(
    name = "syscall_latency",
    description = "Distribution of syscall latencies",
    metadata = { unit = "nanoseconds", op = "query", acq_group = "syscall_latency_latencies" }
)]
pub static SYSCALL_QUERY_LATENCY: RwLockCounterHistogram =
    RwLockCounterHistogram::new(HISTOGRAM_GROUPING_POWER, LATENCY_HISTOGRAM_MAX);

#[metric(
    name = "syscall_latency",
    description = "Distribution of syscall latencies",
    metadata = { unit = "nanoseconds", op = "ipc", acq_group = "syscall_latency_latencies" }
)]
pub static SYSCALL_IPC_LATENCY: RwLockCounterHistogram =
    RwLockCounterHistogram::new(HISTOGRAM_GROUPING_POWER, LATENCY_HISTOGRAM_MAX);

#[metric(
    name = "syscall_latency",
    description = "Distribution of syscall latencies",
    metadata = { unit = "nanoseconds", op = "timer", acq_group = "syscall_latency_latencies" }
)]
pub static SYSCALL_TIMER_LATENCY: RwLockCounterHistogram =
    RwLockCounterHistogram::new(HISTOGRAM_GROUPING_POWER, LATENCY_HISTOGRAM_MAX);

#[metric(
    name = "syscall_latency",
    description = "Distribution of syscall latencies",
    metadata = { unit = "nanoseconds", op = "event", acq_group = "syscall_latency_latencies" }
)]
pub static SYSCALL_EVENT_LATENCY: RwLockCounterHistogram =
    RwLockCounterHistogram::new(HISTOGRAM_GROUPING_POWER, LATENCY_HISTOGRAM_MAX);

#[metric(
    name = "syscall_latency",
    description = "Distribution of syscall latencies",
    metadata = { unit = "nanoseconds", op = "sync", acq_group = "syscall_latency_latencies" }
)]
pub static SYSCALL_SYNC_LATENCY: RwLockCounterHistogram =
    RwLockCounterHistogram::new(HISTOGRAM_GROUPING_POWER, LATENCY_HISTOGRAM_MAX);

#[metric(
    name = "syscall_latency",
    description = "Distribution of syscall latencies",
    metadata = { unit = "nanoseconds", op = "transfer", acq_group = "syscall_latency_latencies" }
)]
pub static SYSCALL_TRANSFER_LATENCY: RwLockCounterHistogram =
    RwLockCounterHistogram::new(HISTOGRAM_GROUPING_POWER, LATENCY_HISTOGRAM_MAX);

#[metric(
    name = "syscall_latency",
    description = "Distribution of syscall latencies",
    metadata = { unit = "nanoseconds", op = "exec", acq_group = "syscall_latency_latencies" }
)]
pub static SYSCALL_EXEC_LATENCY: RwLockCounterHistogram =
    RwLockCounterHistogram::new(HISTOGRAM_GROUPING_POWER, LATENCY_HISTOGRAM_MAX);

#[metric(
    name = "syscall_latency",
    description = "Distribution of syscall latencies",
    metadata = { unit = "nanoseconds", op = "clone", acq_group = "syscall_latency_latencies" }
)]
pub static SYSCALL_CLONE_LATENCY: RwLockCounterHistogram =
    RwLockCounterHistogram::new(HISTOGRAM_GROUPING_POWER, LATENCY_HISTOGRAM_MAX);

#[metric(
    name = "syscall_latency",
    description = "Distribution of syscall latencies",
    metadata = { unit = "nanoseconds", op = "metadata", acq_group = "syscall_latency_latencies" }
)]
pub static SYSCALL_METADATA_LATENCY: RwLockCounterHistogram =
    RwLockCounterHistogram::new(HISTOGRAM_GROUPING_POWER, LATENCY_HISTOGRAM_MAX);

/*
 * op-class tables
 */

// Off Linux these tables back only the tests below: the sampler that reads
// them is Linux-only.

/// The number of op classes.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub const OP_CLASSES: usize = 21;

/// The op classes in index order. An index is the group `syscall_lut()`
/// gives a syscall, the counter's offset in a CPU's bank of the BPF
/// `counters` map, and the `case` in mod.bpf.c that picks the class's
/// latency histogram and per-cgroup map. The tests below check each table
/// here, and the program's switches, against it.
#[cfg(test)]
pub const OPS: [&str; OP_CLASSES] = [
    "other",
    "read",
    "write",
    "poll",
    "lock",
    "time",
    "sleep",
    "socket",
    "yield",
    "filesystem",
    "memory",
    "process",
    "query",
    "ipc",
    "timer",
    "event",
    "sync",
    "transfer",
    "exec",
    "clone",
    "metadata",
];

/// The per-CPU `syscall` counters, by index.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub static COUNTERS: [&CounterGroup; OP_CLASSES] = [
    &SYSCALL_OTHER,
    &SYSCALL_READ,
    &SYSCALL_WRITE,
    &SYSCALL_POLL,
    &SYSCALL_LOCK,
    &SYSCALL_TIME,
    &SYSCALL_SLEEP,
    &SYSCALL_SOCKET,
    &SYSCALL_YIELD,
    &SYSCALL_FILESYSTEM,
    &SYSCALL_MEMORY,
    &SYSCALL_PROCESS,
    &SYSCALL_QUERY,
    &SYSCALL_IPC,
    &SYSCALL_TIMER,
    &SYSCALL_EVENT,
    &SYSCALL_SYNC,
    &SYSCALL_TRANSFER,
    &SYSCALL_EXEC,
    &SYSCALL_CLONE,
    &SYSCALL_METADATA,
];

/// The per-cgroup `cgroup_syscall` counters by index, each with its BPF map.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub static CGROUP_COUNTERS: [(&str, &CounterGroup); OP_CLASSES] = [
    ("cgroup_syscall_other", &CGROUP_SYSCALL_OTHER),
    ("cgroup_syscall_read", &CGROUP_SYSCALL_READ),
    ("cgroup_syscall_write", &CGROUP_SYSCALL_WRITE),
    ("cgroup_syscall_poll", &CGROUP_SYSCALL_POLL),
    ("cgroup_syscall_lock", &CGROUP_SYSCALL_LOCK),
    ("cgroup_syscall_time", &CGROUP_SYSCALL_TIME),
    ("cgroup_syscall_sleep", &CGROUP_SYSCALL_SLEEP),
    ("cgroup_syscall_socket", &CGROUP_SYSCALL_SOCKET),
    ("cgroup_syscall_yield", &CGROUP_SYSCALL_YIELD),
    ("cgroup_syscall_filesystem", &CGROUP_SYSCALL_FILESYSTEM),
    ("cgroup_syscall_memory", &CGROUP_SYSCALL_MEMORY),
    ("cgroup_syscall_process", &CGROUP_SYSCALL_PROCESS),
    ("cgroup_syscall_query", &CGROUP_SYSCALL_QUERY),
    ("cgroup_syscall_ipc", &CGROUP_SYSCALL_IPC),
    ("cgroup_syscall_timer", &CGROUP_SYSCALL_TIMER),
    ("cgroup_syscall_event", &CGROUP_SYSCALL_EVENT),
    ("cgroup_syscall_sync", &CGROUP_SYSCALL_SYNC),
    ("cgroup_syscall_transfer", &CGROUP_SYSCALL_TRANSFER),
    ("cgroup_syscall_exec", &CGROUP_SYSCALL_EXEC),
    ("cgroup_syscall_clone", &CGROUP_SYSCALL_CLONE),
    ("cgroup_syscall_metadata", &CGROUP_SYSCALL_METADATA),
];

/// The `syscall_latency` histograms by index, each with its BPF map.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub static LATENCIES: [(&str, &RwLockCounterHistogram); OP_CLASSES] = [
    ("other_latency", &SYSCALL_OTHER_LATENCY),
    ("read_latency", &SYSCALL_READ_LATENCY),
    ("write_latency", &SYSCALL_WRITE_LATENCY),
    ("poll_latency", &SYSCALL_POLL_LATENCY),
    ("lock_latency", &SYSCALL_LOCK_LATENCY),
    ("time_latency", &SYSCALL_TIME_LATENCY),
    ("sleep_latency", &SYSCALL_SLEEP_LATENCY),
    ("socket_latency", &SYSCALL_SOCKET_LATENCY),
    ("yield_latency", &SYSCALL_YIELD_LATENCY),
    ("filesystem_latency", &SYSCALL_FILESYSTEM_LATENCY),
    ("memory_latency", &SYSCALL_MEMORY_LATENCY),
    ("process_latency", &SYSCALL_PROCESS_LATENCY),
    ("query_latency", &SYSCALL_QUERY_LATENCY),
    ("ipc_latency", &SYSCALL_IPC_LATENCY),
    ("timer_latency", &SYSCALL_TIMER_LATENCY),
    ("event_latency", &SYSCALL_EVENT_LATENCY),
    ("sync_latency", &SYSCALL_SYNC_LATENCY),
    ("transfer_latency", &SYSCALL_TRANSFER_LATENCY),
    ("exec_latency", &SYSCALL_EXEC_LATENCY),
    ("clone_latency", &SYSCALL_CLONE_LATENCY),
    ("metadata_latency", &SYSCALL_METADATA_LATENCY),
];

#[cfg(test)]
mod op_class_tests {
    use super::*;

    /// The `op` label of the registered static metric that is `metric`.
    fn op_of<T: 'static>(metric: &'static T) -> &'static str {
        metriken::metrics()
            .static_metrics()
            .iter()
            .find(|m| {
                m.as_any()
                    .and_then(|a| a.downcast_ref::<T>())
                    .is_some_and(|a| std::ptr::eq(a, metric))
            })
            .expect("the metric is registered")
            .metadata()
            .get("op")
            .expect("the metric has an op label")
    }

    #[test]
    fn counters_are_in_index_order() {
        for (i, counter) in COUNTERS.iter().enumerate() {
            assert_eq!(op_of(*counter), OPS[i], "COUNTERS[{i}]");
        }
    }

    #[test]
    fn cgroup_counters_are_in_index_order() {
        for (i, (map, counter)) in CGROUP_COUNTERS.iter().enumerate() {
            assert_eq!(op_of(*counter), OPS[i], "CGROUP_COUNTERS[{i}]");
            assert_eq!(*map, format!("cgroup_syscall_{}", OPS[i]), "map {i}");
        }
    }

    #[test]
    fn latencies_are_in_index_order() {
        for (i, (map, histogram)) in LATENCIES.iter().enumerate() {
            assert_eq!(op_of(*histogram), OPS[i], "LATENCIES[{i}]");
            assert_eq!(*map, format!("{}_latency", OPS[i]), "map {i}");
        }
    }

    /// The maps each `switch (group)` in mod.bpf.c increments, by index
    /// (`default` is index 0), named by the text between `&` and the
    /// following `,`. Panics if an arm runs into the next one.
    fn bpf_switch(incr: &str) -> Vec<(usize, String)> {
        let source = include_str!("mod.bpf.c");
        let mut arms = Vec::new();
        let mut index = None;
        let mut open = false;
        for line in source.lines().map(str::trim) {
            if let Some(n) = line.strip_prefix("case ").and_then(|c| c.strip_suffix(':')) {
                assert!(!open, "no break before case {n}");
                open = true;
                index = Some(n.parse::<usize>().expect("a numeric case"));
            } else if line == "default:" {
                assert!(!open, "no break before default");
                open = true;
                index = Some(0);
            } else if line == "break;" {
                open = false;
            } else if let Some(rest) = line.strip_prefix(incr) {
                if let Some(i) = index.take() {
                    let map = rest.split(',').next().unwrap();
                    arms.push((i, map.to_string()));
                }
            }
        }
        arms.sort();
        arms
    }

    #[test]
    fn bpf_latency_switch_matches_the_index_order() {
        let expect: Vec<(usize, String)> = LATENCIES
            .iter()
            .enumerate()
            .map(|(i, (map, _))| (i, map.to_string()))
            .collect();
        assert_eq!(bpf_switch("histogram_incr(&"), expect);
    }

    #[test]
    fn bpf_cgroup_switch_matches_the_index_order() {
        let expect: Vec<(usize, String)> = CGROUP_COUNTERS
            .iter()
            .enumerate()
            .map(|(i, (map, _))| (i, map.to_string()))
            .collect();
        assert_eq!(bpf_switch("cgroup_incr(&"), expect);
    }

    /// `CLONE_GROUP`, the class whose returns of 0 the sys_exit program
    /// leaves out, is the index of `clone`, and the filter is in place.
    /// Nothing else ties the define to the class order: with the wrong
    /// number, every successful exec's latency (or no child's return) would
    /// be dropped, and every other test would pass.
    #[test]
    fn bpf_clone_group_is_the_clone_class() {
        let source = include_str!("mod.bpf.c");
        let group: usize = source
            .lines()
            .find_map(|l| l.trim().strip_prefix("#define CLONE_GROUP "))
            .expect("mod.bpf.c defines CLONE_GROUP")
            .trim()
            .parse()
            .expect("a numeric CLONE_GROUP");
        assert_eq!(OPS[group], "clone", "CLONE_GROUP is {group}");

        // The filter returns before the latency switch.
        let lines: Vec<&str> = source.lines().map(str::trim).collect();
        let filter = lines
            .iter()
            .position(|l| *l == "if (group == CLONE_GROUP && ret == 0) {")
            .expect("account_sys_exit leaves out a new task's return");
        assert_eq!(lines[filter + 1], "return 0;");
        let switch = lines[filter..]
            .iter()
            .position(|l| *l == "switch (group) {")
            .expect("the latency switch follows the filter");
        assert!(lines[filter..filter + switch]
            .iter()
            .all(|l| !l.contains("histogram_incr")));

        // `ret` is sys_exit's second argument in both programs.
        assert_eq!(
            source
                .matches("account_sys_exit((struct pt_regs*)ctx[0], (long)ctx[1], ")
                .count(),
            2
        );
    }

    /// Every per-cgroup map the switch increments is zeroed when a cgroup is
    /// first seen, and nothing else is.
    #[test]
    fn bpf_cgroup_maps_are_zeroed() {
        let mut zeroed: Vec<&str> = include_str!("mod.bpf.c")
            .lines()
            .filter_map(|l| l.trim().strip_prefix("cgroup_zero(&"))
            .map(|rest| rest.split(',').next().unwrap())
            .collect();
        zeroed.sort_unstable();
        let mut expect: Vec<&str> = CGROUP_COUNTERS.iter().map(|(map, _)| *map).collect();
        expect.sort_unstable();
        assert_eq!(zeroed, expect);
    }

    /// `CGROUP_IDENTITY_GROUPS` in mod.rs lists every `CGROUP_COUNTERS`
    /// group, and nothing else. A group left out still counts, but its series
    /// carry no cgroup labels, and only a run on Linux would show it.
    #[test]
    fn cgroup_identity_lists_every_cgroup_counter() {
        let source = include_str!("mod.rs");
        let block = source
            .split_once("static CGROUP_IDENTITY_GROUPS:")
            .expect("mod.rs defines CGROUP_IDENTITY_GROUPS")
            .1
            .split_once("]];")
            .expect("CGROUP_IDENTITY_GROUPS ends with ]];")
            .0;
        let mut listed: Vec<&str> = block
            .lines()
            .filter_map(|l| l.trim().strip_prefix('&')?.strip_suffix(','))
            .collect();
        listed.sort_unstable();

        // The statics CGROUP_COUNTERS names, from its definition in this file.
        let mut expect: Vec<&str> = include_str!("stats.rs")
            .split_once("pub static CGROUP_COUNTERS:")
            .expect("stats.rs defines CGROUP_COUNTERS")
            .1
            .split_once("];")
            .expect("CGROUP_COUNTERS ends with ];")
            .0
            .lines()
            .filter_map(|l| l.trim().split_once(", &")?.1.strip_suffix("),"))
            .collect();
        assert_eq!(expect.len(), CGROUP_COUNTERS.len());
        expect.sort_unstable();
        assert_eq!(listed, expect);
    }

    /// The `SkelExt::map` arms in mod.rs, as (name, field) pairs.
    fn skel_map_arms() -> Vec<(String, String)> {
        include_str!("mod.rs")
            .lines()
            .filter_map(|l| {
                let (name, field) = l.trim().split_once(" => &self.maps.")?;
                let name = name.strip_prefix('"')?.strip_suffix('"')?;
                let field = field.strip_suffix(',')?;
                Some((name.to_string(), field.to_string()))
            })
            .collect()
    }

    /// `SkelExt::map` binds each name to the map of that name, and has an arm
    /// for every counter and histogram map. A name bound to another class's
    /// map compiles, and only a run on Linux would show its counts under the
    /// wrong `op`.
    #[test]
    fn skel_map_binds_each_name_to_its_map() {
        let arms = skel_map_arms();
        for (name, field) in &arms {
            assert_eq!(name, field, "SkelExt::map binds {name} to {field}");
        }
        for map in CGROUP_COUNTERS
            .iter()
            .map(|(m, _)| *m)
            .chain(LATENCIES.iter().map(|(m, _)| *m))
        {
            assert!(
                arms.iter().any(|(name, _)| name == map),
                "SkelExt::map has no arm for {map}"
            );
        }
    }

    /// The `op` values the telemetry page lists in its syscall section are
    /// the op classes, in index order with `other` moved to the end.
    #[test]
    fn telemetry_page_lists_every_op_class() {
        let page = include_str!("../../../../../../site/docs/telemetry.html");
        let section = page
            .split_once(r#"id="syscall""#)
            .expect("the page has a syscall section")
            .1;
        let section = section
            .split_once("</section>")
            .expect("the syscall section ends")
            .0;
        let list = section
            .split_once("(<code>op</code> values):")
            .expect("the syscall section lists the op values")
            .1;
        let listed: Vec<&str> = list
            .split("</code>")
            .filter_map(|chunk| chunk.rsplit_once('>').map(|(_, op)| op))
            .filter(|op| !op.trim().is_empty())
            .collect();
        let mut expect: Vec<&str> = OPS[1..].to_vec();
        expect.push(OPS[0]);
        assert_eq!(listed, expect);
    }
}
