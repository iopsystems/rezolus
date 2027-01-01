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
 * errors (the part `errors`, off by default)
 */

/// Brackets the `syscall_errors` map's refresh: one bank per CPU of the
/// failed-call counters, `op` by error class, summed over the CPUs
/// (`Counters`). The host-wide series are not per CPU: 147 of them per CPU
/// would be most of a recording, and a failure's CPU says little.
pub static ERRORS_ACQ: AcquisitionGroup = AcquisitionGroup::new(
    crate::agent::samplers::bpf_sampler_name("syscall"),
    "syscall_errors_counters",
);

#[distributed_slice(crate::agent::samplers::ACQUISITION_GROUPS)]
static ERRORS_ACQ_REG: &'static AcquisitionGroup = &ERRORS_ACQ;

/// The per-cgroup failed-call counters, one `CgroupCounters` map per error
/// class, read in one sweep as `CGROUP_COUNTERS_ACQ` is.
pub static CGROUP_ERRORS_ACQ: AcquisitionGroup = AcquisitionGroup::new_slotted(
    crate::agent::samplers::bpf_sampler_name("syscall"),
    "syscall_errors_cgroup",
);

#[distributed_slice(crate::agent::samplers::ACQUISITION_GROUPS)]
static CGROUP_ERRORS_ACQ_REG: &'static AcquisitionGroup = &CGROUP_ERRORS_ACQ;

/// The number of error classes (`SYSCALL_ERROR_CLASSES` in errors.h).
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub const ERROR_CLASS_COUNT: usize = 7;

/// The `error` label values, in the order of the class numbers
/// `syscall_error_class()` returns (errors.h). The tests check the header
/// against this order.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub const ERROR_CLASSES: [&str; ERROR_CLASS_COUNT] = [
    "other",
    "would_block",
    "interrupted",
    "resource",
    "permission",
    "not_found",
    "connection",
];

// One `syscall_errors` counter per op and error class, and `ERRORS`, the
// counters in the map's order: an op's seven classes, op by op. Each row is
// an op and its counters in `ERROR_CLASSES` order.
macro_rules! syscall_errors {
    ($($op:literal => [
        $other:ident,
        $would_block:ident,
        $interrupted:ident,
        $resource:ident,
        $permission:ident,
        $not_found:ident,
        $connection:ident $(,)?
    ]),+ $(,)?) => {
        /// The `syscall_errors` counters in the order of a bank of the BPF
        /// `syscall_errors` map: counter `op * ERROR_CLASS_COUNT + class`.
        #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
        pub static ERRORS: [&LazyCounter; OP_CLASSES * ERROR_CLASS_COUNT] = [
            $(&$other, &$would_block, &$interrupted, &$resource, &$permission, &$not_found,
              &$connection),+
        ];
        $(
            syscall_errors!(@one $other, $op, "other");
            syscall_errors!(@one $would_block, $op, "would_block");
            syscall_errors!(@one $interrupted, $op, "interrupted");
            syscall_errors!(@one $resource, $op, "resource");
            syscall_errors!(@one $permission, $op, "permission");
            syscall_errors!(@one $not_found, $op, "not_found");
            syscall_errors!(@one $connection, $op, "connection");
        )+
    };
    (@one $metric:ident, $op:literal, $error:literal) => {
        #[metric(
            name = "syscall_errors",
            description = "The number of failed syscalls (a return value from -4095 to -1), by error class",
            metadata = { unit = "syscalls", op = $op, error = $error, acq_group = "syscall_errors_counters" }
        )]
        pub static $metric: LazyCounter = LazyCounter::new(Counter::default);
    };
}

syscall_errors! {
    "other" => [SYSCALL_ERRORS_OTHER_OTHER, SYSCALL_ERRORS_OTHER_WOULD_BLOCK, SYSCALL_ERRORS_OTHER_INTERRUPTED, SYSCALL_ERRORS_OTHER_RESOURCE, SYSCALL_ERRORS_OTHER_PERMISSION, SYSCALL_ERRORS_OTHER_NOT_FOUND, SYSCALL_ERRORS_OTHER_CONNECTION],
    "read" => [SYSCALL_ERRORS_READ_OTHER, SYSCALL_ERRORS_READ_WOULD_BLOCK, SYSCALL_ERRORS_READ_INTERRUPTED, SYSCALL_ERRORS_READ_RESOURCE, SYSCALL_ERRORS_READ_PERMISSION, SYSCALL_ERRORS_READ_NOT_FOUND, SYSCALL_ERRORS_READ_CONNECTION],
    "write" => [SYSCALL_ERRORS_WRITE_OTHER, SYSCALL_ERRORS_WRITE_WOULD_BLOCK, SYSCALL_ERRORS_WRITE_INTERRUPTED, SYSCALL_ERRORS_WRITE_RESOURCE, SYSCALL_ERRORS_WRITE_PERMISSION, SYSCALL_ERRORS_WRITE_NOT_FOUND, SYSCALL_ERRORS_WRITE_CONNECTION],
    "poll" => [SYSCALL_ERRORS_POLL_OTHER, SYSCALL_ERRORS_POLL_WOULD_BLOCK, SYSCALL_ERRORS_POLL_INTERRUPTED, SYSCALL_ERRORS_POLL_RESOURCE, SYSCALL_ERRORS_POLL_PERMISSION, SYSCALL_ERRORS_POLL_NOT_FOUND, SYSCALL_ERRORS_POLL_CONNECTION],
    "lock" => [SYSCALL_ERRORS_LOCK_OTHER, SYSCALL_ERRORS_LOCK_WOULD_BLOCK, SYSCALL_ERRORS_LOCK_INTERRUPTED, SYSCALL_ERRORS_LOCK_RESOURCE, SYSCALL_ERRORS_LOCK_PERMISSION, SYSCALL_ERRORS_LOCK_NOT_FOUND, SYSCALL_ERRORS_LOCK_CONNECTION],
    "time" => [SYSCALL_ERRORS_TIME_OTHER, SYSCALL_ERRORS_TIME_WOULD_BLOCK, SYSCALL_ERRORS_TIME_INTERRUPTED, SYSCALL_ERRORS_TIME_RESOURCE, SYSCALL_ERRORS_TIME_PERMISSION, SYSCALL_ERRORS_TIME_NOT_FOUND, SYSCALL_ERRORS_TIME_CONNECTION],
    "sleep" => [SYSCALL_ERRORS_SLEEP_OTHER, SYSCALL_ERRORS_SLEEP_WOULD_BLOCK, SYSCALL_ERRORS_SLEEP_INTERRUPTED, SYSCALL_ERRORS_SLEEP_RESOURCE, SYSCALL_ERRORS_SLEEP_PERMISSION, SYSCALL_ERRORS_SLEEP_NOT_FOUND, SYSCALL_ERRORS_SLEEP_CONNECTION],
    "socket" => [SYSCALL_ERRORS_SOCKET_OTHER, SYSCALL_ERRORS_SOCKET_WOULD_BLOCK, SYSCALL_ERRORS_SOCKET_INTERRUPTED, SYSCALL_ERRORS_SOCKET_RESOURCE, SYSCALL_ERRORS_SOCKET_PERMISSION, SYSCALL_ERRORS_SOCKET_NOT_FOUND, SYSCALL_ERRORS_SOCKET_CONNECTION],
    "yield" => [SYSCALL_ERRORS_YIELD_OTHER, SYSCALL_ERRORS_YIELD_WOULD_BLOCK, SYSCALL_ERRORS_YIELD_INTERRUPTED, SYSCALL_ERRORS_YIELD_RESOURCE, SYSCALL_ERRORS_YIELD_PERMISSION, SYSCALL_ERRORS_YIELD_NOT_FOUND, SYSCALL_ERRORS_YIELD_CONNECTION],
    "filesystem" => [SYSCALL_ERRORS_FILESYSTEM_OTHER, SYSCALL_ERRORS_FILESYSTEM_WOULD_BLOCK, SYSCALL_ERRORS_FILESYSTEM_INTERRUPTED, SYSCALL_ERRORS_FILESYSTEM_RESOURCE, SYSCALL_ERRORS_FILESYSTEM_PERMISSION, SYSCALL_ERRORS_FILESYSTEM_NOT_FOUND, SYSCALL_ERRORS_FILESYSTEM_CONNECTION],
    "memory" => [SYSCALL_ERRORS_MEMORY_OTHER, SYSCALL_ERRORS_MEMORY_WOULD_BLOCK, SYSCALL_ERRORS_MEMORY_INTERRUPTED, SYSCALL_ERRORS_MEMORY_RESOURCE, SYSCALL_ERRORS_MEMORY_PERMISSION, SYSCALL_ERRORS_MEMORY_NOT_FOUND, SYSCALL_ERRORS_MEMORY_CONNECTION],
    "process" => [SYSCALL_ERRORS_PROCESS_OTHER, SYSCALL_ERRORS_PROCESS_WOULD_BLOCK, SYSCALL_ERRORS_PROCESS_INTERRUPTED, SYSCALL_ERRORS_PROCESS_RESOURCE, SYSCALL_ERRORS_PROCESS_PERMISSION, SYSCALL_ERRORS_PROCESS_NOT_FOUND, SYSCALL_ERRORS_PROCESS_CONNECTION],
    "query" => [SYSCALL_ERRORS_QUERY_OTHER, SYSCALL_ERRORS_QUERY_WOULD_BLOCK, SYSCALL_ERRORS_QUERY_INTERRUPTED, SYSCALL_ERRORS_QUERY_RESOURCE, SYSCALL_ERRORS_QUERY_PERMISSION, SYSCALL_ERRORS_QUERY_NOT_FOUND, SYSCALL_ERRORS_QUERY_CONNECTION],
    "ipc" => [SYSCALL_ERRORS_IPC_OTHER, SYSCALL_ERRORS_IPC_WOULD_BLOCK, SYSCALL_ERRORS_IPC_INTERRUPTED, SYSCALL_ERRORS_IPC_RESOURCE, SYSCALL_ERRORS_IPC_PERMISSION, SYSCALL_ERRORS_IPC_NOT_FOUND, SYSCALL_ERRORS_IPC_CONNECTION],
    "timer" => [SYSCALL_ERRORS_TIMER_OTHER, SYSCALL_ERRORS_TIMER_WOULD_BLOCK, SYSCALL_ERRORS_TIMER_INTERRUPTED, SYSCALL_ERRORS_TIMER_RESOURCE, SYSCALL_ERRORS_TIMER_PERMISSION, SYSCALL_ERRORS_TIMER_NOT_FOUND, SYSCALL_ERRORS_TIMER_CONNECTION],
    "event" => [SYSCALL_ERRORS_EVENT_OTHER, SYSCALL_ERRORS_EVENT_WOULD_BLOCK, SYSCALL_ERRORS_EVENT_INTERRUPTED, SYSCALL_ERRORS_EVENT_RESOURCE, SYSCALL_ERRORS_EVENT_PERMISSION, SYSCALL_ERRORS_EVENT_NOT_FOUND, SYSCALL_ERRORS_EVENT_CONNECTION],
    "sync" => [SYSCALL_ERRORS_SYNC_OTHER, SYSCALL_ERRORS_SYNC_WOULD_BLOCK, SYSCALL_ERRORS_SYNC_INTERRUPTED, SYSCALL_ERRORS_SYNC_RESOURCE, SYSCALL_ERRORS_SYNC_PERMISSION, SYSCALL_ERRORS_SYNC_NOT_FOUND, SYSCALL_ERRORS_SYNC_CONNECTION],
    "transfer" => [SYSCALL_ERRORS_TRANSFER_OTHER, SYSCALL_ERRORS_TRANSFER_WOULD_BLOCK, SYSCALL_ERRORS_TRANSFER_INTERRUPTED, SYSCALL_ERRORS_TRANSFER_RESOURCE, SYSCALL_ERRORS_TRANSFER_PERMISSION, SYSCALL_ERRORS_TRANSFER_NOT_FOUND, SYSCALL_ERRORS_TRANSFER_CONNECTION],
    "exec" => [SYSCALL_ERRORS_EXEC_OTHER, SYSCALL_ERRORS_EXEC_WOULD_BLOCK, SYSCALL_ERRORS_EXEC_INTERRUPTED, SYSCALL_ERRORS_EXEC_RESOURCE, SYSCALL_ERRORS_EXEC_PERMISSION, SYSCALL_ERRORS_EXEC_NOT_FOUND, SYSCALL_ERRORS_EXEC_CONNECTION],
    "clone" => [SYSCALL_ERRORS_CLONE_OTHER, SYSCALL_ERRORS_CLONE_WOULD_BLOCK, SYSCALL_ERRORS_CLONE_INTERRUPTED, SYSCALL_ERRORS_CLONE_RESOURCE, SYSCALL_ERRORS_CLONE_PERMISSION, SYSCALL_ERRORS_CLONE_NOT_FOUND, SYSCALL_ERRORS_CLONE_CONNECTION],
    "metadata" => [SYSCALL_ERRORS_METADATA_OTHER, SYSCALL_ERRORS_METADATA_WOULD_BLOCK, SYSCALL_ERRORS_METADATA_INTERRUPTED, SYSCALL_ERRORS_METADATA_RESOURCE, SYSCALL_ERRORS_METADATA_PERMISSION, SYSCALL_ERRORS_METADATA_NOT_FOUND, SYSCALL_ERRORS_METADATA_CONNECTION],
}

#[metric(
    name = "cgroup_syscall_errors",
    description = "The number of failed syscalls on a per-cgroup basis, by error class",
    metadata = { unit = "syscalls", error = "other", acq_group = "syscall_errors_cgroup" }
)]
pub static CGROUP_SYSCALL_ERRORS_OTHER: CounterGroup = CounterGroup::new(MAX_CGROUPS);

#[metric(
    name = "cgroup_syscall_errors",
    description = "The number of failed syscalls on a per-cgroup basis, by error class",
    metadata = { unit = "syscalls", error = "would_block", acq_group = "syscall_errors_cgroup" }
)]
pub static CGROUP_SYSCALL_ERRORS_WOULD_BLOCK: CounterGroup = CounterGroup::new(MAX_CGROUPS);

#[metric(
    name = "cgroup_syscall_errors",
    description = "The number of failed syscalls on a per-cgroup basis, by error class",
    metadata = { unit = "syscalls", error = "interrupted", acq_group = "syscall_errors_cgroup" }
)]
pub static CGROUP_SYSCALL_ERRORS_INTERRUPTED: CounterGroup = CounterGroup::new(MAX_CGROUPS);

#[metric(
    name = "cgroup_syscall_errors",
    description = "The number of failed syscalls on a per-cgroup basis, by error class",
    metadata = { unit = "syscalls", error = "resource", acq_group = "syscall_errors_cgroup" }
)]
pub static CGROUP_SYSCALL_ERRORS_RESOURCE: CounterGroup = CounterGroup::new(MAX_CGROUPS);

#[metric(
    name = "cgroup_syscall_errors",
    description = "The number of failed syscalls on a per-cgroup basis, by error class",
    metadata = { unit = "syscalls", error = "permission", acq_group = "syscall_errors_cgroup" }
)]
pub static CGROUP_SYSCALL_ERRORS_PERMISSION: CounterGroup = CounterGroup::new(MAX_CGROUPS);

#[metric(
    name = "cgroup_syscall_errors",
    description = "The number of failed syscalls on a per-cgroup basis, by error class",
    metadata = { unit = "syscalls", error = "not_found", acq_group = "syscall_errors_cgroup" }
)]
pub static CGROUP_SYSCALL_ERRORS_NOT_FOUND: CounterGroup = CounterGroup::new(MAX_CGROUPS);

#[metric(
    name = "cgroup_syscall_errors",
    description = "The number of failed syscalls on a per-cgroup basis, by error class",
    metadata = { unit = "syscalls", error = "connection", acq_group = "syscall_errors_cgroup" }
)]
pub static CGROUP_SYSCALL_ERRORS_CONNECTION: CounterGroup = CounterGroup::new(MAX_CGROUPS);

/// The per-cgroup `cgroup_syscall_errors` counters in `ERROR_CLASSES` order,
/// each with its BPF map.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub static CGROUP_ERRORS: [(&str, &CounterGroup); ERROR_CLASS_COUNT] = [
    ("cgroup_syscall_errors_other", &CGROUP_SYSCALL_ERRORS_OTHER),
    (
        "cgroup_syscall_errors_would_block",
        &CGROUP_SYSCALL_ERRORS_WOULD_BLOCK,
    ),
    (
        "cgroup_syscall_errors_interrupted",
        &CGROUP_SYSCALL_ERRORS_INTERRUPTED,
    ),
    (
        "cgroup_syscall_errors_resource",
        &CGROUP_SYSCALL_ERRORS_RESOURCE,
    ),
    (
        "cgroup_syscall_errors_permission",
        &CGROUP_SYSCALL_ERRORS_PERMISSION,
    ),
    (
        "cgroup_syscall_errors_not_found",
        &CGROUP_SYSCALL_ERRORS_NOT_FOUND,
    ),
    (
        "cgroup_syscall_errors_connection",
        &CGROUP_SYSCALL_ERRORS_CONNECTION,
    ),
];

/// Which per-cgroup groups the sampler fills, and so which cgroup identity
/// labels the slots (mod.rs `cgroup_identity`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub enum PerCgroup {
    None,
    Counts,
    Errors,
    Both,
}

/// Which of the sampler's parts are on, and so which programs load and which
/// maps are created. A part that is off adds no program, map or series: its
/// code sits behind a read-only switch the verifier folds at load (mod.bpf.c),
/// and its maps are left out of the object.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub struct Parts {
    pub counts: bool,
    pub latency: bool,
    pub errors: bool,
    /// The config's `cgroup_attribution`, for the parts with per-cgroup
    /// series (`counts` and `errors`).
    pub cgroup_attribution: bool,
}

#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
impl Parts {
    /// The parts, from the config's switches. `None` when no part is on and
    /// the sampler does not load.
    pub fn new(
        counts: bool,
        latency: bool,
        errors: bool,
        cgroup_attribution: bool,
    ) -> Option<Self> {
        if !counts && !latency && !errors {
            return None;
        }
        Some(Self {
            counts,
            latency,
            errors,
            cgroup_attribution: cgroup_attribution && (counts || errors),
        })
    }

    /// `cgroup_syscall` is recorded.
    pub fn counts_per_cgroup(&self) -> bool {
        self.counts && self.cgroup_attribution
    }

    /// `cgroup_syscall_errors` is recorded.
    pub fn errors_per_cgroup(&self) -> bool {
        self.errors && self.cgroup_attribution
    }

    /// The per-cgroup groups that are filled.
    pub fn per_cgroup(&self) -> PerCgroup {
        match (self.counts_per_cgroup(), self.errors_per_cgroup()) {
            (false, false) => PerCgroup::None,
            (true, false) => PerCgroup::Counts,
            (false, true) => PerCgroup::Errors,
            (true, true) => PerCgroup::Both,
        }
    }

    /// The `sys_enter` program counts and stamps the start.
    pub fn sys_enter(&self) -> bool {
        self.counts || self.latency
    }

    /// The `sys_exit` program records the latency and counts the failures.
    pub fn sys_exit(&self) -> bool {
        self.latency || self.errors
    }

    /// The programs that are not loaded: the twin of each pair that the
    /// kernel's BTF rules out (`tp_btf` without it, `raw_tp` with it), and
    /// both programs of a hook no part needs.
    pub fn disabled_programs(&self, btf: bool) -> Vec<&'static str> {
        let mut disabled = if btf {
            vec!["sys_enter_raw", "sys_exit_raw"]
        } else {
            vec!["sys_enter_btf", "sys_exit_btf"]
        };
        if !self.sys_enter() {
            disabled.extend(["sys_enter_btf", "sys_enter_raw"]);
        }
        if !self.sys_exit() {
            disabled.extend(["sys_exit_btf", "sys_exit_raw"]);
        }
        disabled.sort_unstable();
        disabled.dedup();
        disabled
    }

    /// The maps left out of the object: each part's maps when it is off, and
    /// the per-cgroup maps without `cgroup_attribution`. `start` alone is
    /// 32 MiB of kernel memory.
    pub fn maps_left_out(&self) -> Vec<&'static str> {
        let mut out = Vec::new();
        if !self.latency {
            out.push("start");
            out.extend(LATENCIES.iter().map(|(map, _)| *map));
        }
        if !self.counts {
            out.push("counters");
        }
        if !self.errors {
            out.push("syscall_errors");
        }
        if !self.cgroup_attribution {
            out.extend(["cgroup_info", "cgroup_serial_numbers"]);
        }
        if !self.counts_per_cgroup() {
            out.extend(CGROUP_COUNTERS.iter().map(|(map, _)| *map));
        }
        if !self.errors_per_cgroup() {
            out.extend(CGROUP_ERRORS.iter().map(|(map, _)| *map));
        }
        out
    }
}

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

    /// The body of mod.bpf.c's function `function`, from its signature to the
    /// closing brace in the first column.
    pub(super) fn bpf_function(function: &str) -> &'static str {
        let source = include_str!("mod.bpf.c");
        let start = source
            .find(&format!(" {function}("))
            .unwrap_or_else(|| panic!("mod.bpf.c defines {function}"));
        let rest = &source[start..];
        let end = rest
            .find("\n}\n")
            .unwrap_or_else(|| panic!("{function} ends with a closing brace"));
        &rest[..end]
    }

    /// The maps the `switch (group)` in mod.bpf.c's function `function`
    /// increments, by index (`default` is index 0), named by the text between
    /// `&` and the following `,`. Panics if an arm runs into the next one.
    fn bpf_switch(function: &str, incr: &str) -> Vec<(usize, String)> {
        let source = bpf_function(function);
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
        assert_eq!(bpf_switch("record_latency", "histogram_incr(&"), expect);
    }

    #[test]
    fn bpf_cgroup_switch_matches_the_index_order() {
        let expect: Vec<(usize, String)> = CGROUP_COUNTERS
            .iter()
            .enumerate()
            .map(|(i, (map, _))| (i, map.to_string()))
            .collect();
        assert_eq!(bpf_switch("count_syscall", "cgroup_incr(&"), expect);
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
            .expect("record_latency leaves out a new task's return");
        assert_eq!(lines[filter + 1], "return;");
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

    /// Every per-cgroup map the switches increment is zeroed when a cgroup is
    /// first seen, and nothing else is.
    #[test]
    fn bpf_cgroup_maps_are_zeroed() {
        let mut zeroed: Vec<&str> = include_str!("mod.bpf.c")
            .lines()
            .filter_map(|l| l.trim().strip_prefix("cgroup_zero(&"))
            .map(|rest| rest.split(',').next().unwrap())
            .collect();
        zeroed.sort_unstable();
        let mut expect: Vec<&str> = CGROUP_COUNTERS
            .iter()
            .chain(CGROUP_ERRORS.iter())
            .map(|(map, _)| *map)
            .collect();
        expect.sort_unstable();
        assert_eq!(zeroed, expect);
    }

    /// The text of the static `name` in mod.rs, after its `=`, up to the
    /// `;` that ends it.
    fn mod_rs_static(name: &str) -> &'static str {
        include_str!("mod.rs")
            .split_once(&format!("static {name}:"))
            .unwrap_or_else(|| panic!("mod.rs defines {name}"))
            .1
            .split_once('=')
            .unwrap()
            .1
            .split_once(";\n")
            .unwrap()
            .0
    }

    /// The upper-case identifiers after each `&` in `text`.
    fn statics_in(text: &str) -> Vec<&str> {
        let mut names: Vec<&str> = text
            .split('&')
            .skip(1)
            .filter_map(|rest| {
                let name = rest
                    .split(|c: char| !(c.is_ascii_uppercase() || c == '_'))
                    .next()?;
                (!name.is_empty()).then_some(name)
            })
            .collect();
        names.sort_unstable();
        names
    }

    /// The statics a table in this file names.
    fn table_statics(table: &str) -> Vec<&'static str> {
        let text = include_str!("stats.rs")
            .split_once(&format!("pub static {table}:"))
            .expect("stats.rs defines the table")
            .1
            .split_once("= [")
            .expect("the table is an array")
            .1
            .split_once("];")
            .expect("the table ends with ];")
            .0;
        statics_in(text)
    }

    /// The metric lists in mod.rs hold every counter of their part's table,
    /// and nothing else. A counter left out still counts, but its series
    /// carry no cgroup labels, and only a run on Linux would show it.
    #[test]
    fn cgroup_identity_lists_every_cgroup_counter() {
        let counts = table_statics("CGROUP_COUNTERS");
        assert_eq!(counts.len(), CGROUP_COUNTERS.len());
        assert_eq!(statics_in(mod_rs_static("CGROUP_COUNTS_METRICS")), counts);

        let errors = table_statics("CGROUP_ERRORS");
        assert_eq!(errors.len(), CGROUP_ERRORS.len());
        assert_eq!(statics_in(mod_rs_static("CGROUP_ERRORS_METRICS")), errors);
    }

    /// Each cgroup identity lists the groups of exactly the parts it is
    /// chosen for. An identity that lists a group no part fills publishes a
    /// null series per cgroup in that group in every snapshot.
    #[test]
    fn cgroup_identity_lists_only_the_groups_that_are_filled() {
        let lists = |name: &str| -> Vec<String> {
            let text = mod_rs_static(name);
            let mut lists: Vec<String> = text
                .split(|c: char| !(c.is_ascii_uppercase() || c == '_'))
                .filter(|w| w.ends_with("_METRICS"))
                .map(str::to_string)
                .collect();
            lists.sort();
            lists
        };
        assert_eq!(
            lists("CGROUP_IDENTITY_COUNTS_GROUPS"),
            ["CGROUP_COUNTS_METRICS"]
        );
        assert_eq!(
            lists("CGROUP_IDENTITY_ERRORS_GROUPS"),
            ["CGROUP_ERRORS_METRICS"]
        );
        assert_eq!(
            lists("CGROUP_IDENTITY_BOTH_GROUPS"),
            ["CGROUP_COUNTS_METRICS", "CGROUP_ERRORS_METRICS"]
        );
        for which in ["COUNTS", "ERRORS", "BOTH"] {
            assert!(
                mod_rs_static(&format!("CGROUP_IDENTITY_{which}")).contains(&format!(
                    "SlotIdentity::grouped(CGROUP_IDENTITY_{which}_GROUPS)"
                )),
                "CGROUP_IDENTITY_{which}"
            );
        }

        // `cgroup_identity` picks the identity named after the parts.
        let source = include_str!("mod.rs");
        for (arm, identity) in [
            ("PerCgroup::None => None,", None),
            (
                "PerCgroup::Counts => ",
                Some("Some(&CGROUP_IDENTITY_COUNTS),"),
            ),
            (
                "PerCgroup::Errors => ",
                Some("Some(&CGROUP_IDENTITY_ERRORS),"),
            ),
            ("PerCgroup::Both => ", Some("Some(&CGROUP_IDENTITY_BOTH),")),
        ] {
            let line = source
                .lines()
                .map(str::trim)
                .find(|l| l.starts_with(arm))
                .unwrap_or_else(|| panic!("cgroup_identity has an arm {arm}"));
            if let Some(identity) = identity {
                assert_eq!(&line[arm.len()..], identity);
            }
        }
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
            .chain(CGROUP_ERRORS.iter())
            .map(|(m, _)| *m)
            .chain(LATENCIES.iter().map(|(m, _)| *m))
            .chain(["syscall_errors"])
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

#[cfg(test)]
mod errors_tests {
    use super::op_class_tests::bpf_function;
    use super::*;

    /// The value of `label` on the registered static metric that is `metric`.
    /// A lazy metric registers its inner counter once it is initialized, so
    /// this initializes it and looks for that.
    fn label_of(metric: &'static LazyCounter, label: &str) -> String {
        let inner: &Counter = metric;
        metriken::metrics()
            .static_metrics()
            .iter()
            .find(|m| {
                m.as_any()
                    .and_then(|a| a.downcast_ref::<Counter>())
                    .is_some_and(|a| std::ptr::eq(a, inner))
            })
            .expect("the metric is registered")
            .metadata()
            .get(label)
            .unwrap_or_else(|| panic!("the metric has a {label} label"))
            .to_string()
    }

    /// The value of `label` on the registered `CounterGroup` that is `metric`.
    fn group_label_of(metric: &'static CounterGroup, label: &str) -> String {
        metriken::metrics()
            .static_metrics()
            .iter()
            .find(|m| {
                m.as_any()
                    .and_then(|a| a.downcast_ref::<CounterGroup>())
                    .is_some_and(|a| std::ptr::eq(a, metric))
            })
            .expect("the metric is registered")
            .metadata()
            .get(label)
            .unwrap_or_else(|| panic!("the metric has a {label} label"))
            .to_string()
    }

    /// The value of `#define name` in `source`.
    fn define(source: &str, name: &str) -> i64 {
        source
            .lines()
            .find_map(|l| l.trim().strip_prefix(&format!("#define {name} ")))
            .unwrap_or_else(|| panic!("{name} is defined"))
            .trim()
            .parse()
            .unwrap_or_else(|_| panic!("{name} is a number"))
    }

    /// Compile errors.h for the host and return `syscall_error_class()` of
    /// each value. The header is plain C so that the classification the BPF
    /// program runs is the one tested here.
    fn classify(values: &[i64]) -> Vec<i32> {
        let dir = std::env::temp_dir().join(format!(
            "rezolus-syscall-errors-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let driver = dir.join("driver.c");
        std::fs::write(
            &driver,
            r#"#define __always_inline inline __attribute__((always_inline))
#include "errors.h"
#include <stdio.h>
#include <stdlib.h>

int main(int argc, char** argv) {
    for (int i = 1; i < argc; i++) {
        printf("%d\n", syscall_error_class(strtol(argv[i], NULL, 10)));
    }
    return 0;
}
"#,
        )
        .unwrap();
        let header_dir = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/src/agent/samplers/syscall/linux/syscall"
        );
        let exe = dir.join("driver");
        let cc = std::env::var("CC").unwrap_or_else(|_| "cc".to_string());
        let status = std::process::Command::new(&cc)
            .args(["-std=c11", "-Wall", "-Werror", "-I", header_dir, "-o"])
            .arg(&exe)
            .arg(&driver)
            .status()
            .unwrap_or_else(|e| panic!("running the C compiler `{cc}` (set CC): {e}"));
        assert!(status.success(), "errors.h does not compile for the host");
        let out = std::process::Command::new(&exe)
            .args(values.iter().map(|v| v.to_string()))
            .output()
            .expect("the driver runs");
        let _ = std::fs::remove_dir_all(&dir);
        assert!(out.status.success());
        String::from_utf8(out.stdout)
            .unwrap()
            .lines()
            .map(|l| l.parse().unwrap())
            .collect()
    }

    /// The class `syscall_error_class()` gives each value: each class's
    /// errnos, the edges of the failure range and values around them.
    #[test]
    fn errno_classes_and_boundaries() {
        let class = |name: &str| ERROR_CLASSES.iter().position(|c| *c == name).unwrap() as i32;
        let none = -1;
        let cases: Vec<(i64, i32)> = vec![
            // not failures: success, results and addresses past -4095
            (0, none),
            (1, none),
            (4096, none),
            (i64::MAX, none),
            (-4096, none),
            (-4097, none),
            (-1 << 32, none),
            (i64::MIN, none),
            // the edges of the failure range
            (-4095, class("other")),
            (-1, class("permission")), // EPERM
            // would block
            (-11, class("would_block")), // EAGAIN = EWOULDBLOCK
            // interrupted, and the restart codes around them
            (-4, class("interrupted")),   // EINTR
            (-512, class("interrupted")), // ERESTARTSYS
            (-513, class("interrupted")), // ERESTARTNOINTR
            (-514, class("interrupted")), // ERESTARTNOHAND
            (-515, class("other")),       // ENOIOCTLCMD
            (-516, class("interrupted")), // ERESTART_RESTARTBLOCK
            (-511, class("other")),
            (-517, class("other")), // EPROBE_DEFER
            // resource exhaustion
            (-12, class("resource")),  // ENOMEM
            (-23, class("resource")),  // ENFILE
            (-24, class("resource")),  // EMFILE
            (-28, class("resource")),  // ENOSPC
            (-122, class("resource")), // EDQUOT
            // permission
            (-13, class("permission")), // EACCES
            // not found
            (-2, class("not_found")), // ENOENT
            // connection
            (-104, class("connection")), // ECONNRESET
            (-110, class("connection")), // ETIMEDOUT
            (-111, class("connection")), // ECONNREFUSED
            // neighbours of each, and other common errors
            (-3, class("other")),   // ESRCH
            (-5, class("other")),   // EIO
            (-9, class("other")),   // EBADF
            (-10, class("other")),  // ECHILD
            (-14, class("other")),  // EFAULT
            (-22, class("other")),  // EINVAL
            (-25, class("other")),  // ENOTTY
            (-27, class("other")),  // EFBIG
            (-29, class("other")),  // ESPIPE
            (-32, class("other")),  // EPIPE
            (-38, class("other")),  // ENOSYS
            (-103, class("other")), // ECONNABORTED
            (-105, class("other")), // ENOBUFS
            (-109, class("other")), // ETOOMANYREFS
            (-112, class("other")), // EHOSTDOWN
            (-115, class("other")), // EINPROGRESS
            (-121, class("other")), // EREMOTEIO
            (-123, class("other")), // ENOMEDIUM
        ];
        let values: Vec<i64> = cases.iter().map(|(v, _)| *v).collect();
        let got = classify(&values);
        for ((value, expect), got) in cases.iter().zip(&got) {
            assert_eq!(got, expect, "syscall_error_class({value})");
        }
        assert_eq!(got.len(), cases.len());
    }

    /// The class numbers in errors.h are the indices of `ERROR_CLASSES`.
    #[test]
    fn header_class_numbers_match_the_labels() {
        let header = include_str!("errors.h");
        for (i, class) in ERROR_CLASSES.iter().enumerate() {
            let name = format!("SYSCALL_ERROR_{}", class.to_uppercase());
            assert_eq!(define(header, &name), i as i64, "{name}");
        }
        assert_eq!(
            define(header, "SYSCALL_ERROR_CLASSES"),
            ERROR_CLASS_COUNT as i64
        );
        assert_eq!(define(header, "SYSCALL_MAX_ERRNO"), 4095);
    }

    /// The program's bank of `syscall_errors` holds every op's classes in
    /// whole cachelines, and its op count is `OP_CLASSES`.
    #[test]
    fn bpf_errors_bank_fits_every_op_and_class() {
        let source = include_str!("mod.bpf.c");
        assert_eq!(define(source, "OP_CLASSES"), OP_CLASSES as i64);
        let used = OP_CLASSES * ERROR_CLASS_COUNT;
        let width = define(source, "ERRORS_GROUP_WIDTH") as usize;
        assert_eq!(width, used.div_ceil(8) * 8, "a bank of {used} counters");
        assert_eq!(ERRORS.len(), used);
    }

    /// `ERRORS[op * ERROR_CLASS_COUNT + class]` is the counter labelled with
    /// that op and class, which is where the program adds.
    #[test]
    fn errors_are_in_bank_order() {
        for (i, counter) in ERRORS.iter().enumerate() {
            assert_eq!(
                label_of(counter, "op"),
                OPS[i / ERROR_CLASS_COUNT],
                "ERRORS[{i}] op"
            );
            assert_eq!(
                label_of(counter, "error"),
                ERROR_CLASSES[i % ERROR_CLASS_COUNT],
                "ERRORS[{i}] error"
            );
        }
        let body = squeeze(bpf_function("count_syscall_error"));
        assert!(body.contains(
            "u32 idx = ERRORS_GROUP_WIDTH * bpf_get_smp_processor_id() + \
             op * SYSCALL_ERROR_CLASSES + (u32)class; \
             array_incr(&syscall_errors, idx);"
        ));
    }

    /// `CGROUP_ERRORS` is in class order with its maps, and the program's
    /// switch adds each class to its map.
    #[test]
    fn cgroup_errors_match_the_classes() {
        for (i, (map, counter)) in CGROUP_ERRORS.iter().enumerate() {
            assert_eq!(group_label_of(counter, "error"), ERROR_CLASSES[i]);
            assert_eq!(*map, format!("cgroup_syscall_errors_{}", ERROR_CLASSES[i]));
        }

        let body = bpf_function("count_syscall_error");
        let mut arms: Vec<(String, String)> = Vec::new();
        let mut class = None;
        for line in body.lines().map(str::trim) {
            if let Some(c) = line
                .strip_prefix("case SYSCALL_ERROR_")
                .and_then(|c| c.strip_suffix(':'))
            {
                assert!(class.is_none(), "no break before case {c}");
                class = Some(c.to_lowercase());
            } else if line == "default:" {
                assert!(class.is_none(), "no break before default");
                class = Some("other".to_string());
            } else if let Some(rest) = line.strip_prefix("cgroup_incr(&") {
                let map = rest.split(',').next().unwrap().to_string();
                arms.push((class.take().expect("an increment under a case"), map));
            }
        }
        arms.sort();
        let mut expect: Vec<(String, String)> = CGROUP_ERRORS
            .iter()
            .enumerate()
            .map(|(i, (map, _))| (ERROR_CLASSES[i].to_string(), map.to_string()))
            .collect();
        expect.sort();
        assert_eq!(arms, expect);
    }

    /// Every combination of `counts`, `latency` and `errors`: the programs
    /// that load, on a kernel with BTF and on one without.
    #[test]
    fn programs_for_each_combination_of_parts() {
        // (counts, latency, errors) -> (sys_enter, sys_exit)
        let table = [
            ((false, false, false), None),
            ((true, false, false), Some((true, false))),
            ((false, true, false), Some((true, true))),
            ((false, false, true), Some((false, true))),
            ((true, true, false), Some((true, true))),
            ((true, false, true), Some((true, true))),
            ((false, true, true), Some((true, true))),
            ((true, true, true), Some((true, true))),
        ];
        for ((counts, latency, errors), hooks) in table {
            let parts = Parts::new(counts, latency, errors, true);
            let Some((enter, exit)) = hooks else {
                assert_eq!(parts, None, "{counts} {latency} {errors}");
                continue;
            };
            let parts = parts.expect("some part is on");
            for btf in [true, false] {
                let kind = if btf { "btf" } else { "raw" };
                let mut loaded = Vec::new();
                if enter {
                    loaded.push(format!("sys_enter_{kind}"));
                }
                if exit {
                    loaded.push(format!("sys_exit_{kind}"));
                }
                let disabled = parts.disabled_programs(btf);
                let all = [
                    "sys_enter_btf",
                    "sys_enter_raw",
                    "sys_exit_btf",
                    "sys_exit_raw",
                ];
                let got: Vec<String> = all
                    .iter()
                    .filter(|p| !disabled.contains(p))
                    .map(|p| p.to_string())
                    .collect();
                assert_eq!(
                    got, loaded,
                    "counts={counts} latency={latency} errors={errors} btf={btf}"
                );
            }
        }
    }

    /// The programs `disabled_programs` names are the ones mod.bpf.c defines.
    #[test]
    fn disabled_programs_name_the_programs() {
        let source = include_str!("mod.bpf.c");
        for name in [
            "sys_enter_btf",
            "sys_enter_raw",
            "sys_exit_btf",
            "sys_exit_raw",
        ] {
            assert!(source.contains(&format!("int {name}(u64* ctx)")), "{name}");
        }
    }

    /// The maps mod.bpf.c declares, by name.
    fn bpf_maps() -> Vec<&'static str> {
        include_str!("mod.bpf.c")
            .lines()
            .filter_map(|l| l.strip_prefix("} ")?.strip_suffix(" SEC(\".maps\");"))
            .collect()
    }

    /// The errors maps.
    fn error_maps() -> Vec<&'static str> {
        let mut maps = vec!["syscall_errors"];
        maps.extend(CGROUP_ERRORS.iter().map(|(m, _)| *m));
        maps
    }

    /// With `errors` off, none of its maps is created, whatever else is on;
    /// with it on, all of them are (the per-cgroup ones with
    /// `cgroup_attribution`).
    #[test]
    fn errors_maps_exist_only_with_errors_on() {
        for counts in [false, true] {
            for latency in [false, true] {
                for cgroup in [false, true] {
                    if let Some(parts) = Parts::new(counts, latency, false, cgroup) {
                        let out = parts.maps_left_out();
                        for map in error_maps() {
                            assert!(out.contains(&map), "{map} with errors off: {parts:?}");
                        }
                    }
                    let parts = Parts::new(counts, latency, true, cgroup).unwrap();
                    let out = parts.maps_left_out();
                    assert!(!out.contains(&"syscall_errors"), "{parts:?}");
                    for (map, _) in CGROUP_ERRORS {
                        assert_eq!(out.contains(&map), !cgroup, "{map}: {parts:?}");
                    }
                    for map in ["cgroup_info", "cgroup_serial_numbers"] {
                        assert_eq!(out.contains(&map), !cgroup, "{map}: {parts:?}");
                    }
                }
            }
        }
    }

    /// Every map `maps_left_out` names is declared in mod.bpf.c (a misspelt
    /// one would be created), every declared map but the lookup table is left
    /// out when its part is off, and none is with every part on.
    #[test]
    fn maps_left_out_cover_the_declared_maps() {
        let declared = bpf_maps();
        let mut ever_out = std::collections::BTreeSet::new();
        for bits in 1..16u8 {
            let parts = Parts::new(bits & 1 != 0, bits & 2 != 0, bits & 4 != 0, bits & 8 != 0);
            let Some(parts) = parts else { continue };
            for map in parts.maps_left_out() {
                assert!(declared.contains(&map), "{map} is not a map of mod.bpf.c");
                ever_out.insert(map);
            }
        }
        let never: Vec<&&str> = declared.iter().filter(|m| !ever_out.contains(*m)).collect();
        assert_eq!(never, vec![&"syscall_lut"]);
        assert!(Parts::new(true, true, true, true)
            .unwrap()
            .maps_left_out()
            .is_empty());
    }

    /// The per-cgroup groups filled for each combination of parts.
    #[test]
    fn per_cgroup_groups_for_each_combination() {
        for bits in 1..16u8 {
            let (counts, latency, errors, cgroup) =
                (bits & 1 != 0, bits & 2 != 0, bits & 4 != 0, bits & 8 != 0);
            let Some(parts) = Parts::new(counts, latency, errors, cgroup) else {
                continue;
            };
            let expect = match (counts && cgroup, errors && cgroup) {
                (false, false) => PerCgroup::None,
                (true, false) => PerCgroup::Counts,
                (false, true) => PerCgroup::Errors,
                (true, true) => PerCgroup::Both,
            };
            assert_eq!(parts.per_cgroup(), expect, "{parts:?}");
        }
    }

    /// `cgroup_attribution` follows the config only for the parts that have
    /// per-cgroup series.
    #[test]
    fn cgroup_attribution_needs_counts_or_errors() {
        assert!(
            !Parts::new(false, true, false, true)
                .unwrap()
                .cgroup_attribution
        );
        assert!(
            Parts::new(true, false, false, true)
                .unwrap()
                .cgroup_attribution
        );
        assert!(
            Parts::new(false, false, true, true)
                .unwrap()
                .cgroup_attribution
        );
        assert!(
            !Parts::new(true, true, true, false)
                .unwrap()
                .cgroup_attribution
        );
    }

    /// `zero_cgroup_slot` zeroes the counts maps only under `if (counts)` and
    /// the errors maps only under `if (errors)`. Without the guard, a part
    /// that is off would reach a map that is not created (`maps_left_out`)
    /// in live code, and the program would not load.
    #[test]
    fn bpf_cgroup_zeroing_is_behind_each_parts_switch() {
        let body = squeeze(&bpf_function("zero_cgroup_slot"));
        let zeroed = |text: &str| -> Vec<String> {
            let mut maps: Vec<String> = text
                .split("cgroup_zero(&")
                .skip(1)
                .map(|rest| rest.split(',').next().unwrap().to_string())
                .collect();
            maps.sort();
            maps
        };
        let (_, counts) = body.split_once("if (counts) {").expect("a counts block");
        let (counts, rest) = counts.split_once(" }").expect("the block ends");
        let (_, errors) = rest.split_once("if (errors) {").expect("an errors block");
        let (errors, after) = errors.split_once(" }").expect("the block ends");
        let mut expect_counts: Vec<String> =
            CGROUP_COUNTERS.iter().map(|(m, _)| m.to_string()).collect();
        expect_counts.sort();
        let mut expect_errors: Vec<String> =
            CGROUP_ERRORS.iter().map(|(m, _)| m.to_string()).collect();
        expect_errors.sort();
        assert_eq!(zeroed(counts), expect_counts);
        assert_eq!(zeroed(errors), expect_errors);
        assert!(zeroed(after).is_empty());
        assert_eq!(
            zeroed(&body).len(),
            expect_counts.len() + expect_errors.len()
        );
    }

    /// `text` with every run of whitespace made one space, so that a test
    /// can match a statement across line breaks.
    fn squeeze(text: &str) -> String {
        text.split_whitespace().collect::<Vec<_>>().join(" ")
    }

    /// The error path in sys_exit is behind the `errors` switch: with it
    /// off, the verifier removes it at load and only the reads of the switch
    /// stay. The latency work is behind `latency`: with it off its maps are
    /// not created, and a reference to one that is not removed fails the load.
    #[test]
    fn bpf_error_path_is_behind_the_switch() {
        let body = squeeze(&bpf_function("account_sys_exit"));
        let has = |pattern: &str| body.contains(&squeeze(pattern));
        assert!(has("if (latency) { record_latency(syscall_id, ret);"));
        assert!(has(
            "if (!latency && syscall_error_class(ret) == SYSCALL_NOT_AN_ERROR) { return 0;"
        ));
        assert_eq!(body.matches("record_latency(").count(), 1);
        assert!(squeeze(&bpf_function("count_syscall_error"))
            .contains("if (!cgroup_attribution) { return;"));
        assert!(has("if (errors) { int class = syscall_error_class(ret);"));
        assert!(has(
            "if (class != SYSCALL_NOT_AN_ERROR) { count_syscall_error("
        ));
        assert_eq!(body.matches("syscall_error_class(").count(), 2);
        assert_eq!(
            include_str!("mod.bpf.c")
                .matches("count_syscall_error(")
                .count(),
            2
        );
    }

    /// mod.rs (built on Linux only, so checked as text) sets the program's
    /// `errors` switch from the `errors` part, and bounds the errors group to
    /// no members when the part is off, so that no empty group is published.
    #[test]
    fn loader_sets_the_errors_switch_from_the_part() {
        let source = squeeze(include_str!("mod.rs"));
        assert!(source.contains(
            "Parts::new( config.part(NAME, \"counts\"), config.part(NAME, \"latency\"), \
             config.part(NAME, \"errors\"), config.cgroup_attribution_or(NAME, true), )"
        ));
        assert!(
            source.contains("let Parts { counts, latency, errors, cgroup_attribution, } = parts;")
        );
        assert!(source.contains("rodata.errors = errors as u8;"));
        assert_eq!(source.matches("rodata.errors =").count(), 1);
        assert!(source.contains("if !errors { ERRORS_ACQ.set_member_bound(0); }"));
    }
}
