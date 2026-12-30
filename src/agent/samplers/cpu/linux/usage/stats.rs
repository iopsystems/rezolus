use metriken::*;

use crate::agent::timing::AcquisitionGroup;
use crate::agent::{MAX_CGROUPS, MAX_CPUS, MAX_PID};
use linkme::distributed_slice;

// Registered here (not in mod.rs) because this file is also `include!`d
// directly on non-Linux platforms (see `cpu/mod.rs`'s
// `#[cfg(not(target_os = "linux"))] mod stats` fallback) to keep metric
// identity stable across platforms, while `mod.rs`'s BPF sampler code is
// Linux-only. One group per `cpu_counters` map — the map read/sweep each
// brackets, not one group for the whole sampler.
pub static CPU_USAGE_ACQ: AcquisitionGroup = AcquisitionGroup::new(
    crate::agent::samplers::bpf_sampler_name("cpu_usage"),
    "cpu_usage_cpu",
);
pub static SOFTIRQ_ACQ: AcquisitionGroup = AcquisitionGroup::new(
    crate::agent::samplers::bpf_sampler_name("cpu_usage"),
    "cpu_usage_softirq",
);
pub static SOFTIRQ_TIME_ACQ: AcquisitionGroup = AcquisitionGroup::new(
    crate::agent::samplers::bpf_sampler_name("cpu_usage"),
    "cpu_usage_softirq_time",
);

// Per-cgroup (`CgroupCounters`) groups — see
// `docs/principles.md` principle 18 and
// `crate::agent::timing::AcquisitionGroup::new_slotted`.
// The BPF maps hold `CGROUP_SHARDS` copies; `CgroupCounters` sums them in
// the sampler's refresh, which stamps the group's window.
//
// `CGROUP_CPU_USAGE_USER`/`CGROUP_CPU_USAGE_SYSTEM` share ONE group: both
// are the `cgroup_cpu_usage` metric family (distinguished by the `state`
// label), and principle 18's like-entities rule collapses same-family
// instances into one read section regardless of how many separate BPF maps
// back them — the same rule that already collapses the `scheduler` sampler's
// `cpu_counters()`-backed counters and the `syscall` sampler's op-class
// latency histograms (each its own map) into one group apiece.
// `CGROUP_CPU_USAGE_EXITED` is a distinct metric name (a subset quantity,
// not another state of the same family — see its doc comment in this
// file) and gets its own group. `TASK_CPU_USAGE` is a third, separate
// family (per-task, not per-cgroup) with its own group, and
// `PROCESS_CPU_USAGE` (per thread group) a fourth.
pub static CGROUP_USAGE_ACQ: AcquisitionGroup = AcquisitionGroup::new_slotted(
    crate::agent::samplers::bpf_sampler_name("cpu_usage"),
    "cpu_usage_cgroup_usage",
);
pub static CGROUP_EXITED_ACQ: AcquisitionGroup = AcquisitionGroup::new_slotted(
    crate::agent::samplers::bpf_sampler_name("cpu_usage"),
    "cpu_usage_cgroup_exited",
);
pub static TASK_USAGE_ACQ: AcquisitionGroup = AcquisitionGroup::new_reader_stamped(
    crate::agent::samplers::bpf_sampler_name("cpu_usage"),
    "cpu_usage_task",
);
pub static PROCESS_USAGE_ACQ: AcquisitionGroup = AcquisitionGroup::new_reader_stamped(
    crate::agent::samplers::bpf_sampler_name("cpu_usage"),
    "cpu_usage_process",
);
// The `lifecycle` map: execs and process exits per CPU, one read section.
// Its two families share the group as `cpu_usage` and
// `cpu_usage_exited_tasks` share `cpu_usage_cpu`: one map, one read.
pub static LIFECYCLE_ACQ: AcquisitionGroup = AcquisitionGroup::new(
    crate::agent::samplers::bpf_sampler_name("cpu_usage"),
    "cpu_usage_lifecycle",
);
// Per-cgroup lifecycle maps, one copy each (`PackedCounters`, read from the
// mmap at exposition, so reader-stamped). The exit causes are one family,
// distinguished by `cause`, so they share a group; execs are another.
pub static CGROUP_EXEC_ACQ: AcquisitionGroup = AcquisitionGroup::new_reader_stamped(
    crate::agent::samplers::bpf_sampler_name("cpu_usage"),
    "cpu_usage_cgroup_exec",
);
pub static CGROUP_EXIT_ACQ: AcquisitionGroup = AcquisitionGroup::new_reader_stamped(
    crate::agent::samplers::bpf_sampler_name("cpu_usage"),
    "cpu_usage_cgroup_exit",
);

#[distributed_slice(crate::agent::samplers::ACQUISITION_GROUPS)]
static CPU_USAGE_ACQ_REG: &'static AcquisitionGroup = &CPU_USAGE_ACQ;
#[distributed_slice(crate::agent::samplers::ACQUISITION_GROUPS)]
static SOFTIRQ_ACQ_REG: &'static AcquisitionGroup = &SOFTIRQ_ACQ;
#[distributed_slice(crate::agent::samplers::ACQUISITION_GROUPS)]
static SOFTIRQ_TIME_ACQ_REG: &'static AcquisitionGroup = &SOFTIRQ_TIME_ACQ;
#[distributed_slice(crate::agent::samplers::ACQUISITION_GROUPS)]
static CGROUP_USAGE_ACQ_REG: &'static AcquisitionGroup = &CGROUP_USAGE_ACQ;
#[distributed_slice(crate::agent::samplers::ACQUISITION_GROUPS)]
static CGROUP_EXITED_ACQ_REG: &'static AcquisitionGroup = &CGROUP_EXITED_ACQ;
#[distributed_slice(crate::agent::samplers::ACQUISITION_GROUPS)]
static TASK_USAGE_ACQ_REG: &'static AcquisitionGroup = &TASK_USAGE_ACQ;
#[distributed_slice(crate::agent::samplers::ACQUISITION_GROUPS)]
static PROCESS_USAGE_ACQ_REG: &'static AcquisitionGroup = &PROCESS_USAGE_ACQ;
#[distributed_slice(crate::agent::samplers::ACQUISITION_GROUPS)]
static LIFECYCLE_ACQ_REG: &'static AcquisitionGroup = &LIFECYCLE_ACQ;
#[distributed_slice(crate::agent::samplers::ACQUISITION_GROUPS)]
static CGROUP_EXEC_ACQ_REG: &'static AcquisitionGroup = &CGROUP_EXEC_ACQ;
#[distributed_slice(crate::agent::samplers::ACQUISITION_GROUPS)]
static CGROUP_EXIT_ACQ_REG: &'static AcquisitionGroup = &CGROUP_EXIT_ACQ;

/*
 * bpf prog stats
 */

#[metric(
    name = "rezolus_bpf_run_count",
    description = "The number of times Rezolus BPF programs have been run",
    metadata = { sampler = "cpu_usage"}
)]
pub static BPF_RUN_COUNT: LazyCounter = LazyCounter::new(Counter::default);

#[metric(
    name = "rezolus_bpf_run_time",
    description = "The amount of time Rezolus BPF programs have been executing",
    metadata = { unit = "nanoseconds", sampler = "cpu_usage"}
)]
pub static BPF_RUN_TIME: LazyCounter = LazyCounter::new(Counter::default);

// The kernel's `recursion_misses` for each of this sampler's programs, read
// with the run time and run count. One slot per program, labelled `program`;
// see `agent::recursion_misses`.
pub static BPF_PROGRAMS_ACQ: AcquisitionGroup = AcquisitionGroup::new_slotted(
    crate::agent::samplers::bpf_sampler_name("cpu_usage"),
    "cpu_usage_bpf_programs",
);

#[distributed_slice(crate::agent::samplers::ACQUISITION_GROUPS)]
static BPF_PROGRAMS_ACQ_REG: &'static AcquisitionGroup = &BPF_PROGRAMS_ACQ;

#[metric(
    name = "rezolus_bpf_recursion_misses",
    description = "The number of runs of a Rezolus BPF program that the kernel skipped because another run of the same program held its recursion guard on that CPU",
    metadata = { sampler = "cpu_usage", acq_group = "cpu_usage_bpf_programs" }
)]
pub static BPF_RECURSION_MISSES: CounterGroup =
    CounterGroup::new(crate::agent::recursion_misses::MAX_BPF_PROGRAMS);

/*
 * per-cpu metrics
 */

#[metric(
    name = "cpu_usage",
    description = "The amount of CPU time spent in each state",
    metadata = { state = "user", unit = "nanoseconds", acq_group = "cpu_usage_cpu" }
)]
pub static CPU_USAGE_USER: CounterGroup = CounterGroup::new(MAX_CPUS);

#[metric(
    name = "cpu_usage",
    description = "The amount of CPU time spent in each state",
    metadata = { state = "system", unit = "nanoseconds", acq_group = "cpu_usage_cpu" }
)]
pub static CPU_USAGE_SYSTEM: CounterGroup = CounterGroup::new(MAX_CPUS);

// Deliberately a distinct metric name rather than another `cpu_usage` state:
// this time is a *subset* of user+system, not a disjoint category, so exposing
// it as a third state would double-count any sum across states.
#[metric(
    name = "cpu_usage_exited_tasks",
    description = "The amount of CPU time that was consumed by tasks which have since exited, and so is no longer attributable to any live per-task series",
    metadata = { unit = "nanoseconds", acq_group = "cpu_usage_cpu" }
)]
pub static CPU_USAGE_EXITED: CounterGroup = CounterGroup::new(MAX_CPUS);

/*
 * per-cgroup metrics
 */

#[metric(
    name = "cgroup_cpu_usage",
    description = "The amount of CPU time spent in each state on a per-cgroup basis, from the tasks' tick-sampled utime and stime: it can differ from cpu.stat usage_usec for a cgroup throttled by a CPU quota or whose tasks run in bursts shorter than a few ticks, measured from 6% low to 67% high at HZ=250",
    metadata = { state = "user", unit = "nanoseconds", acq_group = "cpu_usage_cgroup_usage" }
)]
pub static CGROUP_CPU_USAGE_USER: CounterGroup = CounterGroup::new(MAX_CGROUPS);

#[metric(
    name = "cgroup_cpu_usage",
    description = "The amount of CPU time spent in each state on a per-cgroup basis, from the tasks' tick-sampled utime and stime: it can differ from cpu.stat usage_usec for a cgroup throttled by a CPU quota or whose tasks run in bursts shorter than a few ticks, measured from 6% low to 67% high at HZ=250",
    metadata = { state = "system", unit = "nanoseconds", acq_group = "cpu_usage_cgroup_usage" }
)]
pub static CGROUP_CPU_USAGE_SYSTEM: CounterGroup = CounterGroup::new(MAX_CGROUPS);

#[metric(
    name = "cgroup_cpu_usage_exited_tasks",
    description = "The amount of CPU time that was consumed by tasks which have since exited, on a per-cgroup basis",
    metadata = { unit = "nanoseconds", acq_group = "cpu_usage_cgroup_exited" }
)]
pub static CGROUP_CPU_USAGE_EXITED: CounterGroup = CounterGroup::new(MAX_CGROUPS);

/*
 * per-task metrics
 */

#[metric(
    name = "task_cpu_usage",
    description = "The amount of CPU time used on a per-task basis",
    metadata = { unit = "nanoseconds", acq_group = "cpu_usage_task" }
)]
pub static TASK_CPU_USAGE: CounterGroup = CounterGroup::new(MAX_PID);

/*
 * per-process metrics
 */

#[metric(
    name = "process_cpu_usage",
    description = "The amount of CPU time used on a per-process basis, by every thread of the process including those that have exited",
    metadata = { unit = "nanoseconds", acq_group = "cpu_usage_process" }
)]
pub static PROCESS_CPU_USAGE: CounterGroup = CounterGroup::new(MAX_PID);

/*
 * process lifecycle
 */

// The `lifecycle` map holds these per CPU in this order (EXEC_OFFSET, then
// EXIT_ZERO .. EXIT_SIGNAL_OTHER in mod.bpf.c).

#[metric(
    name = "process_exec",
    description = "The number of successful execs (execve and execveat that loaded the new program), counted per exec: a process that execs twice is counted twice",
    metadata = { unit = "execs", acq_group = "cpu_usage_lifecycle" }
)]
pub static PROCESS_EXEC: CounterGroup = CounterGroup::new(MAX_CPUS);

#[metric(
    name = "process_exit",
    description = "The number of processes (thread groups) that exited, counted once per process at the exit of its last thread, by how it ended as the parent's wait reports it: exit_zero and exit_nonzero for an exit status, sigkill, sigsegv, sigbus and sigabrt for death by those signals (with or without a core dump), signal_other for any other signal. Threads that exit before the last are not counted, nor are kernel threads",
    metadata = { cause = "exit_zero", unit = "processes", acq_group = "cpu_usage_lifecycle" }
)]
pub static PROCESS_EXIT_ZERO: CounterGroup = CounterGroup::new(MAX_CPUS);

#[metric(
    name = "process_exit",
    description = "The number of processes (thread groups) that exited, counted once per process at the exit of its last thread, by how it ended as the parent's wait reports it: exit_zero and exit_nonzero for an exit status, sigkill, sigsegv, sigbus and sigabrt for death by those signals (with or without a core dump), signal_other for any other signal. Threads that exit before the last are not counted, nor are kernel threads",
    metadata = { cause = "exit_nonzero", unit = "processes", acq_group = "cpu_usage_lifecycle" }
)]
pub static PROCESS_EXIT_NONZERO: CounterGroup = CounterGroup::new(MAX_CPUS);

#[metric(
    name = "process_exit",
    description = "The number of processes (thread groups) that exited, counted once per process at the exit of its last thread, by how it ended as the parent's wait reports it: exit_zero and exit_nonzero for an exit status, sigkill, sigsegv, sigbus and sigabrt for death by those signals (with or without a core dump), signal_other for any other signal. Threads that exit before the last are not counted, nor are kernel threads",
    metadata = { cause = "sigkill", unit = "processes", acq_group = "cpu_usage_lifecycle" }
)]
pub static PROCESS_EXIT_SIGKILL: CounterGroup = CounterGroup::new(MAX_CPUS);

#[metric(
    name = "process_exit",
    description = "The number of processes (thread groups) that exited, counted once per process at the exit of its last thread, by how it ended as the parent's wait reports it: exit_zero and exit_nonzero for an exit status, sigkill, sigsegv, sigbus and sigabrt for death by those signals (with or without a core dump), signal_other for any other signal. Threads that exit before the last are not counted, nor are kernel threads",
    metadata = { cause = "sigsegv", unit = "processes", acq_group = "cpu_usage_lifecycle" }
)]
pub static PROCESS_EXIT_SIGSEGV: CounterGroup = CounterGroup::new(MAX_CPUS);

#[metric(
    name = "process_exit",
    description = "The number of processes (thread groups) that exited, counted once per process at the exit of its last thread, by how it ended as the parent's wait reports it: exit_zero and exit_nonzero for an exit status, sigkill, sigsegv, sigbus and sigabrt for death by those signals (with or without a core dump), signal_other for any other signal. Threads that exit before the last are not counted, nor are kernel threads",
    metadata = { cause = "sigbus", unit = "processes", acq_group = "cpu_usage_lifecycle" }
)]
pub static PROCESS_EXIT_SIGBUS: CounterGroup = CounterGroup::new(MAX_CPUS);

#[metric(
    name = "process_exit",
    description = "The number of processes (thread groups) that exited, counted once per process at the exit of its last thread, by how it ended as the parent's wait reports it: exit_zero and exit_nonzero for an exit status, sigkill, sigsegv, sigbus and sigabrt for death by those signals (with or without a core dump), signal_other for any other signal. Threads that exit before the last are not counted, nor are kernel threads",
    metadata = { cause = "sigabrt", unit = "processes", acq_group = "cpu_usage_lifecycle" }
)]
pub static PROCESS_EXIT_SIGABRT: CounterGroup = CounterGroup::new(MAX_CPUS);

#[metric(
    name = "process_exit",
    description = "The number of processes (thread groups) that exited, counted once per process at the exit of its last thread, by how it ended as the parent's wait reports it: exit_zero and exit_nonzero for an exit status, sigkill, sigsegv, sigbus and sigabrt for death by those signals (with or without a core dump), signal_other for any other signal. Threads that exit before the last are not counted, nor are kernel threads",
    metadata = { cause = "signal_other", unit = "processes", acq_group = "cpu_usage_lifecycle" }
)]
pub static PROCESS_EXIT_SIGNAL_OTHER: CounterGroup = CounterGroup::new(MAX_CPUS);

#[metric(
    name = "cgroup_process_exec",
    description = "The number of successful execs on a per-cgroup basis, by the cgroup of the task that exec'd, counted per exec",
    metadata = { unit = "execs", acq_group = "cpu_usage_cgroup_exec" }
)]
pub static CGROUP_PROCESS_EXEC: CounterGroup = CounterGroup::new(MAX_CGROUPS);

#[metric(
    name = "cgroup_process_exit",
    description = "The number of processes (thread groups) that exited on a per-cgroup basis, by the cgroup of the process's last thread, counted once per process at that thread's exit, by how it ended (see process_exit)",
    metadata = { cause = "exit_zero", unit = "processes", acq_group = "cpu_usage_cgroup_exit" }
)]
pub static CGROUP_PROCESS_EXIT_ZERO: CounterGroup = CounterGroup::new(MAX_CGROUPS);

#[metric(
    name = "cgroup_process_exit",
    description = "The number of processes (thread groups) that exited on a per-cgroup basis, by the cgroup of the process's last thread, counted once per process at that thread's exit, by how it ended (see process_exit)",
    metadata = { cause = "exit_nonzero", unit = "processes", acq_group = "cpu_usage_cgroup_exit" }
)]
pub static CGROUP_PROCESS_EXIT_NONZERO: CounterGroup = CounterGroup::new(MAX_CGROUPS);

#[metric(
    name = "cgroup_process_exit",
    description = "The number of processes (thread groups) that exited on a per-cgroup basis, by the cgroup of the process's last thread, counted once per process at that thread's exit, by how it ended (see process_exit)",
    metadata = { cause = "sigkill", unit = "processes", acq_group = "cpu_usage_cgroup_exit" }
)]
pub static CGROUP_PROCESS_EXIT_SIGKILL: CounterGroup = CounterGroup::new(MAX_CGROUPS);

#[metric(
    name = "cgroup_process_exit",
    description = "The number of processes (thread groups) that exited on a per-cgroup basis, by the cgroup of the process's last thread, counted once per process at that thread's exit, by how it ended (see process_exit)",
    metadata = { cause = "sigsegv", unit = "processes", acq_group = "cpu_usage_cgroup_exit" }
)]
pub static CGROUP_PROCESS_EXIT_SIGSEGV: CounterGroup = CounterGroup::new(MAX_CGROUPS);

#[metric(
    name = "cgroup_process_exit",
    description = "The number of processes (thread groups) that exited on a per-cgroup basis, by the cgroup of the process's last thread, counted once per process at that thread's exit, by how it ended (see process_exit)",
    metadata = { cause = "sigbus", unit = "processes", acq_group = "cpu_usage_cgroup_exit" }
)]
pub static CGROUP_PROCESS_EXIT_SIGBUS: CounterGroup = CounterGroup::new(MAX_CGROUPS);

#[metric(
    name = "cgroup_process_exit",
    description = "The number of processes (thread groups) that exited on a per-cgroup basis, by the cgroup of the process's last thread, counted once per process at that thread's exit, by how it ended (see process_exit)",
    metadata = { cause = "sigabrt", unit = "processes", acq_group = "cpu_usage_cgroup_exit" }
)]
pub static CGROUP_PROCESS_EXIT_SIGABRT: CounterGroup = CounterGroup::new(MAX_CGROUPS);

#[metric(
    name = "cgroup_process_exit",
    description = "The number of processes (thread groups) that exited on a per-cgroup basis, by the cgroup of the process's last thread, counted once per process at that thread's exit, by how it ended (see process_exit)",
    metadata = { cause = "signal_other", unit = "processes", acq_group = "cpu_usage_cgroup_exit" }
)]
pub static CGROUP_PROCESS_EXIT_SIGNAL_OTHER: CounterGroup = CounterGroup::new(MAX_CGROUPS);

/*
 * softirq metrics
 */

// softirq count by kind

#[metric(
    name = "softirq",
    description = "The count of softirqs",
    metadata = { unit = "interrupts", kind = "hi", acq_group = "cpu_usage_softirq" }
)]
pub static SOFTIRQ_HI: CounterGroup = CounterGroup::new(MAX_CPUS);

#[metric(
    name = "softirq",
    description = "The count of softirqs",
    metadata = { unit = "interrupts", kind = "timer", acq_group = "cpu_usage_softirq" }
)]
pub static SOFTIRQ_TIMER: CounterGroup = CounterGroup::new(MAX_CPUS);

#[metric(
    name = "softirq",
    description = "The count of softirqs",
    metadata = { unit = "interrupts", kind = "net_tx", acq_group = "cpu_usage_softirq" }
)]
pub static SOFTIRQ_NET_TX: CounterGroup = CounterGroup::new(MAX_CPUS);

#[metric(
    name = "softirq",
    description = "The count of softirqs",
    metadata = { unit = "interrupts", kind = "net_rx", acq_group = "cpu_usage_softirq" }
)]
pub static SOFTIRQ_NET_RX: CounterGroup = CounterGroup::new(MAX_CPUS);

#[metric(
    name = "softirq",
    description = "The count of softirqs",
    metadata = { unit = "interrupts", kind = "block", acq_group = "cpu_usage_softirq" }
)]
pub static SOFTIRQ_BLOCK: CounterGroup = CounterGroup::new(MAX_CPUS);

#[metric(
    name = "softirq",
    description = "The count of softirqs",
    metadata = { unit = "interrupts", kind = "irq_poll", acq_group = "cpu_usage_softirq" }
)]
pub static SOFTIRQ_IRQ_POLL: CounterGroup = CounterGroup::new(MAX_CPUS);

#[metric(
    name = "softirq",
    description = "The count of softirqs",
    metadata = { unit = "interrupts", kind = "tasklet", acq_group = "cpu_usage_softirq" }
)]
pub static SOFTIRQ_TASKLET: CounterGroup = CounterGroup::new(MAX_CPUS);

#[metric(
    name = "softirq",
    description = "The count of softirqs",
    metadata = { unit = "interrupts", kind = "sched", acq_group = "cpu_usage_softirq" }
)]
pub static SOFTIRQ_SCHED: CounterGroup = CounterGroup::new(MAX_CPUS);

#[metric(
    name = "softirq",
    description = "The count of softirqs",
    metadata = { unit = "interrupts", kind = "hrtimer", acq_group = "cpu_usage_softirq" }
)]
pub static SOFTIRQ_HRTIMER: CounterGroup = CounterGroup::new(MAX_CPUS);

#[metric(
    name = "softirq",
    description = "The count of softirqs",
    metadata = { unit = "interrupts", kind = "rcu", acq_group = "cpu_usage_softirq" }
)]
pub static SOFTIRQ_RCU: CounterGroup = CounterGroup::new(MAX_CPUS);

// softirq time by kind

#[metric(
    name = "softirq_time",
    description = "The time spent in softirq handlers",
    metadata = { unit = "nanoseconds", kind = "hi", acq_group = "cpu_usage_softirq_time" }
)]
pub static SOFTIRQ_TIME_HI: CounterGroup = CounterGroup::new(MAX_CPUS);

#[metric(
    name = "softirq_time",
    description = "The time spent in softirq handlers",
    metadata = { unit = "nanoseconds", kind = "timer", acq_group = "cpu_usage_softirq_time" }
)]
pub static SOFTIRQ_TIME_TIMER: CounterGroup = CounterGroup::new(MAX_CPUS);

#[metric(
    name = "softirq_time",
    description = "The time spent in softirq handlers",
    metadata = { unit = "nanoseconds", kind = "net_tx", acq_group = "cpu_usage_softirq_time" }
)]
pub static SOFTIRQ_TIME_NET_TX: CounterGroup = CounterGroup::new(MAX_CPUS);

#[metric(
    name = "softirq_time",
    description = "The time spent in softirq handlers",
    metadata = { unit = "nanoseconds", kind = "net_rx", acq_group = "cpu_usage_softirq_time" }
)]
pub static SOFTIRQ_TIME_NET_RX: CounterGroup = CounterGroup::new(MAX_CPUS);

#[metric(
    name = "softirq_time",
    description = "The time spent in softirq handlers",
    metadata = { unit = "nanoseconds", kind = "block", acq_group = "cpu_usage_softirq_time" }
)]
pub static SOFTIRQ_TIME_BLOCK: CounterGroup = CounterGroup::new(MAX_CPUS);

#[metric(
    name = "softirq_time",
    description = "The time spent in softirq handlers",
    metadata = { unit = "nanoseconds", kind = "irq_poll", acq_group = "cpu_usage_softirq_time" }
)]
pub static SOFTIRQ_TIME_IRQ_POLL: CounterGroup = CounterGroup::new(MAX_CPUS);

#[metric(
    name = "softirq_time",
    description = "The time spent in softirq handlers",
    metadata = { unit = "nanoseconds", kind = "tasklet", acq_group = "cpu_usage_softirq_time" }
)]
pub static SOFTIRQ_TIME_TASKLET: CounterGroup = CounterGroup::new(MAX_CPUS);

#[metric(
    name = "softirq_time",
    description = "The time spent in softirq handlers",
    metadata = { unit = "nanoseconds", kind = "sched", acq_group = "cpu_usage_softirq_time" }
)]
pub static SOFTIRQ_TIME_SCHED: CounterGroup = CounterGroup::new(MAX_CPUS);

#[metric(
    name = "softirq_time",
    description = "The time spent in softirq handlers",
    metadata = { unit = "nanoseconds", kind = "hrtimer", acq_group = "cpu_usage_softirq_time" }
)]
pub static SOFTIRQ_TIME_HRTIMER: CounterGroup = CounterGroup::new(MAX_CPUS);

#[metric(
    name = "softirq_time",
    description = "The time spent in softirq handlers",
    metadata = { unit = "nanoseconds", kind = "rcu", acq_group = "cpu_usage_softirq_time" }
)]
pub static SOFTIRQ_TIME_RCU: CounterGroup = CounterGroup::new(MAX_CPUS);

/// `lifecycle`'s counters, in the map's offset order: EXEC_OFFSET, then
/// EXIT_ZERO .. EXIT_SIGNAL_OTHER in mod.bpf.c.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub static LIFECYCLE: [&CounterGroup; 8] = [
    &PROCESS_EXEC,
    &PROCESS_EXIT_ZERO,
    &PROCESS_EXIT_NONZERO,
    &PROCESS_EXIT_SIGKILL,
    &PROCESS_EXIT_SIGSEGV,
    &PROCESS_EXIT_SIGBUS,
    &PROCESS_EXIT_SIGABRT,
    &PROCESS_EXIT_SIGNAL_OTHER,
];

/// The per-cgroup exit maps and the counters each is read into, in the
/// order of EXIT_ZERO .. EXIT_SIGNAL_OTHER in mod.bpf.c.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub static CGROUP_EXIT_MAPS: [(&str, &CounterGroup); 7] = [
    ("cgroup_exit_zero", &CGROUP_PROCESS_EXIT_ZERO),
    ("cgroup_exit_nonzero", &CGROUP_PROCESS_EXIT_NONZERO),
    ("cgroup_exit_sigkill", &CGROUP_PROCESS_EXIT_SIGKILL),
    ("cgroup_exit_sigsegv", &CGROUP_PROCESS_EXIT_SIGSEGV),
    ("cgroup_exit_sigbus", &CGROUP_PROCESS_EXIT_SIGBUS),
    ("cgroup_exit_sigabrt", &CGROUP_PROCESS_EXIT_SIGABRT),
    (
        "cgroup_exit_signal_other",
        &CGROUP_PROCESS_EXIT_SIGNAL_OTHER,
    ),
];

/// `exit_counted` holds this many entries per possible CPU (its LRU list per
/// CPU). Must match EXIT_DEDUP_PER_CPU in mod.bpf.c.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub const EXIT_DEDUP_PER_CPU: usize = 32;

/// The `cause` label of `process_exit` for a task's `exit_code`, as
/// `exit_cause()` in mod.bpf.c maps it, which is what counts it. This is a
/// copy for the tests, which pin it to the BPF source.
#[cfg(test)]
fn exit_cause(exit_code: u32) -> &'static str {
    let signal = exit_code & 0x7f;

    if signal == 0 {
        return if (exit_code >> 8) & 0xff != 0 {
            "exit_nonzero"
        } else {
            "exit_zero"
        };
    }

    match signal {
        9 => "sigkill",
        11 => "sigsegv",
        7 => "sigbus",
        6 => "sigabrt",
        _ => "signal_other",
    }
}

#[cfg(test)]
mod lifecycle_tests {
    use super::*;

    /// exit_code as do_exit stores it: the status in bits 8-15 for an exit,
    /// the signal in bits 0-6 (0x80 for a core dump) for a death by signal.
    fn exited(status: u32) -> u32 {
        (status & 0xff) << 8
    }

    const CORE_DUMPED: u32 = 0x80;

    #[test]
    fn exit_status_zero_and_nonzero() {
        assert_eq!(exit_cause(exited(0)), "exit_zero");
        assert_eq!(exit_cause(exited(1)), "exit_nonzero");
        assert_eq!(exit_cause(exited(255)), "exit_nonzero");
    }

    #[test]
    fn named_signals() {
        assert_eq!(exit_cause(9), "sigkill");
        assert_eq!(exit_cause(11), "sigsegv");
        assert_eq!(exit_cause(7), "sigbus");
        assert_eq!(exit_cause(6), "sigabrt");
    }

    #[test]
    fn another_signal() {
        assert_eq!(exit_cause(15), "signal_other"); // SIGTERM
        assert_eq!(exit_cause(2), "signal_other"); // SIGINT
        assert_eq!(exit_cause(31), "signal_other"); // SIGSYS
    }

    #[test]
    fn core_dump_bit_keeps_the_signal() {
        assert_eq!(exit_cause(11 | CORE_DUMPED), "sigsegv");
        assert_eq!(exit_cause(6 | CORE_DUMPED), "sigabrt");
        assert_eq!(exit_cause(7 | CORE_DUMPED), "sigbus");
        assert_eq!(exit_cause(3 | CORE_DUMPED), "signal_other"); // SIGQUIT
    }

    /// The copy above and the BPF function are the same mapping, and the
    /// offsets it returns are the order the metrics are registered in.
    #[test]
    fn bpf_source_has_the_same_mapping() {
        let source = include_str!("mod.bpf.c");
        for line in [
            "    u32 signal = exit_code & 0x7f;\n",
            "    if (signal == 0)\n        return ((exit_code >> 8) & 0xff) ? EXIT_NONZERO : EXIT_ZERO;\n",
            "    case 9: // SIGKILL\n        return EXIT_SIGKILL;\n",
            "    case 11: // SIGSEGV\n        return EXIT_SIGSEGV;\n",
            "    case 7: // SIGBUS\n        return EXIT_SIGBUS;\n",
            "    case 6: // SIGABRT\n        return EXIT_SIGABRT;\n",
            "    default:\n        return EXIT_SIGNAL_OTHER;\n",
        ] {
            assert!(source.contains(line), "mod.bpf.c lacks {line:?}");
        }
        for define in [
            "#define LIFECYCLE_GROUP_WIDTH 8\n",
            "#define EXEC_OFFSET 0\n",
            "#define EXIT_ZERO 1\n",
            "#define EXIT_NONZERO 2\n",
            "#define EXIT_SIGKILL 3\n",
            "#define EXIT_SIGSEGV 4\n",
            "#define EXIT_SIGBUS 5\n",
            "#define EXIT_SIGABRT 6\n",
            "#define EXIT_SIGNAL_OTHER 7\n",
        ] {
            assert!(source.contains(define), "mod.bpf.c lacks {define:?}");
        }
    }

    fn cause_of(counter: &CounterGroup) -> Option<String> {
        let metrics = metriken::metrics();
        let metric = metrics
            .static_metrics()
            .iter()
            .find(|m| {
                m.as_any()
                    .and_then(|a| a.downcast_ref::<CounterGroup>())
                    .is_some_and(|g| std::ptr::eq(g, counter))
            })
            .expect("registered");
        metric.metadata().get("cause").map(str::to_string)
    }

    /// One exit_code per cause, in EXIT_ZERO .. EXIT_SIGNAL_OTHER order.
    fn codes() -> [u32; 7] {
        [exited(0), exited(1), 9, 11, 7, 6, 15]
    }

    /// The `lifecycle` list mod.rs registers is in offset order: the exec
    /// counter at EXEC_OFFSET, then each cause at the offset the mapping
    /// returns for it.
    #[test]
    fn cause_labels_follow_the_offsets() {
        assert!(std::ptr::eq(LIFECYCLE[0], &PROCESS_EXEC));
        assert_eq!(cause_of(LIFECYCLE[0]), None);
        for (counter, code) in LIFECYCLE[1..].iter().zip(codes()) {
            assert_eq!(cause_of(counter).as_deref(), Some(exit_cause(code)));
        }
    }

    /// Each per-cgroup exit map is read into the counter of its own cause.
    #[test]
    fn cgroup_cause_labels_follow_the_maps() {
        for ((map, counter), code) in CGROUP_EXIT_MAPS.iter().zip(codes()) {
            let cause = exit_cause(code);
            let suffix = cause.strip_prefix("exit_").unwrap_or(cause);
            assert_eq!(*map, format!("cgroup_exit_{suffix}"));
            assert_eq!(cause_of(counter).as_deref(), Some(cause));
        }
    }

    /// The BPF side adds each cause to the per-cgroup map of that name, and
    /// zeroes every one for a new cgroup.
    #[test]
    fn bpf_source_counts_each_cause_in_its_map() {
        let source = include_str!("mod.bpf.c");
        let offsets = [
            "EXIT_ZERO",
            "EXIT_NONZERO",
            "EXIT_SIGKILL",
            "EXIT_SIGSEGV",
            "EXIT_SIGBUS",
            "EXIT_SIGABRT",
        ];
        for (offset, (map, _)) in offsets.iter().zip(CGROUP_EXIT_MAPS.iter()) {
            let pair = format!("    case {offset}:\n        array_incr(&{map}, cgroup_id);\n");
            assert!(source.contains(&pair), "mod.bpf.c lacks {pair:?}");
        }
        let (other, _) = CGROUP_EXIT_MAPS[6];
        let default = format!("    default:\n        array_incr(&{other}, cgroup_id);\n");
        assert!(source.contains(&default), "mod.bpf.c lacks {default:?}");
        for (map, _) in CGROUP_EXIT_MAPS {
            let zero = format!("bpf_map_update_elem(&{map}, &cgroup_id, &zero, BPF_ANY);");
            assert!(source.contains(&zero), "mod.bpf.c lacks {zero:?}");
        }
    }

    /// The checks around the mapping that decide what is counted: kernel
    /// threads are skipped, only a group's last exit counts, once (by the
    /// group's identity, inserted only while other threads remain), the code
    /// is the one wait_task_zombie reports, and each exec is counted.
    #[test]
    fn bpf_source_counts_a_process_once_by_its_wait_status() {
        let source = include_str!("mod.bpf.c");
        for text in [
            "#define PF_KTHREAD 0x00200000\n",
            "#define SIGNAL_GROUP_EXIT 0x00000004\n",
            "    if (BPF_CORE_READ(task, flags) & PF_KTHREAD)\n        return;\n",
            "    struct task_struct* task = (struct task_struct*)ctx[0];\n\n    count_exit(ctx, task, btf);\n",
            "        group_dead = (bool)ctx[1];\n",
            "        group_dead = BPF_CORE_READ(task, signal, live.counter) == 0;\n",
            "    if (!group_dead)\n        return;\n",
            "    if (!exit_group_dead_arg) {\n        struct exit_key key = {};\n",
            "        key.tgid = BTF_READ(btf, task, tgid);\n",
            "        key.start_time = BPF_CORE_READ(task, group_leader, start_time);\n",
            concat!(
                "        if (BPF_CORE_READ(task, signal, nr_threads) == 1) {\n",
                "            // Every other thread is released, so any that read live as 0\n",
                "            // has inserted.\n",
                "            if (bpf_map_lookup_elem(&exit_counted, &key)) {\n",
                "                // Nothing needs the entry now. Left in, the lookup's\n",
                "                // reference bit would keep it over entries still needed.\n",
                "                bpf_map_delete_elem(&exit_counted, &key);\n",
                "                return;\n",
                "            }\n",
                "        } else if (bpf_map_update_elem(&exit_counted, &key, &one, BPF_NOEXIST) != 0) {\n",
                "            return;\n",
                "        }\n",
            ),
            "    u32 code = (signal_flags & SIGNAL_GROUP_EXIT)\n                   ? BPF_CORE_READ(task, signal, group_exit_code)\n                   : BPF_CORE_READ(task, group_leader, exit_code);\n",
            "    u32 cause = exit_cause(code);\n",
            "array_incr(&lifecycle, LIFECYCLE_GROUP_WIDTH * cpu + cause);",
            "cgroup_count_exit(cgroup_id, cause);",
            "array_incr(&lifecycle, LIFECYCLE_GROUP_WIDTH * cpu + EXEC_OFFSET);",
            concat!(
                "    if (cgroup_attribution) {\n",
                "        u32 cgroup_id = resolve_cgroup(task, btf);\n",
                "        if (cgroup_id < MAX_CGROUPS)\n",
                "            array_incr(&cgroup_exec, cgroup_id);\n",
                "    }\n",
            ),
        ] {
            assert!(source.contains(text), "mod.bpf.c lacks {text:?}");
        }
        let define = format!("#define EXIT_DEDUP_PER_CPU {EXIT_DEDUP_PER_CPU}\n");
        assert!(source.contains(&define), "mod.bpf.c lacks {define:?}");
    }
}
