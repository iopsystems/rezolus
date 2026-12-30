use metriken::*;

use crate::agent::timing::AcquisitionGroup;
use crate::agent::MAX_CGROUPS;
use linkme::distributed_slice;

// Reader-stamped (mmap-direct `PackedCounters`) groups, one per distinct
// metric family (principle 18's like-entities rule: these 5 are 5
// different metric NAMES, not label-distinguished instances of one family
// — unlike `cpu_tlb_flush`'s cgroup breakdown, see its stats.rs) — see
// `docs/principles.md` principle 18 and
// `crate::agent::timing::AcquisitionGroup::set_reader_stamped`.
pub static CGROUP_THROTTLED_TIME_ACQ: AcquisitionGroup = AcquisitionGroup::new_reader_stamped(
    crate::agent::samplers::bpf_sampler_name("cpu_bandwidth"),
    "cpu_bandwidth_cgroup_throttled_time",
);
pub static CGROUP_THROTTLED_COUNT_ACQ: AcquisitionGroup = AcquisitionGroup::new_reader_stamped(
    crate::agent::samplers::bpf_sampler_name("cpu_bandwidth"),
    "cpu_bandwidth_cgroup_throttled_count",
);
pub static CGROUP_BANDWIDTH_PERIODS_ACQ: AcquisitionGroup = AcquisitionGroup::new_reader_stamped(
    crate::agent::samplers::bpf_sampler_name("cpu_bandwidth"),
    "cpu_bandwidth_cgroup_bandwidth_periods",
);
pub static CGROUP_BANDWIDTH_THROTTLED_PERIODS_ACQ: AcquisitionGroup =
    AcquisitionGroup::new_reader_stamped(
        crate::agent::samplers::bpf_sampler_name("cpu_bandwidth"),
        "cpu_bandwidth_cgroup_bandwidth_throttled_periods",
    );
pub static CGROUP_BANDWIDTH_THROTTLED_TIME_ACQ: AcquisitionGroup =
    AcquisitionGroup::new_reader_stamped(
        crate::agent::samplers::bpf_sampler_name("cpu_bandwidth"),
        "cpu_bandwidth_cgroup_bandwidth_throttled_time",
    );

#[distributed_slice(crate::agent::samplers::ACQUISITION_GROUPS)]
static CGROUP_THROTTLED_TIME_ACQ_REG: &'static AcquisitionGroup = &CGROUP_THROTTLED_TIME_ACQ;
#[distributed_slice(crate::agent::samplers::ACQUISITION_GROUPS)]
static CGROUP_THROTTLED_COUNT_ACQ_REG: &'static AcquisitionGroup = &CGROUP_THROTTLED_COUNT_ACQ;
#[distributed_slice(crate::agent::samplers::ACQUISITION_GROUPS)]
static CGROUP_BANDWIDTH_PERIODS_ACQ_REG: &'static AcquisitionGroup = &CGROUP_BANDWIDTH_PERIODS_ACQ;
#[distributed_slice(crate::agent::samplers::ACQUISITION_GROUPS)]
static CGROUP_BANDWIDTH_THROTTLED_PERIODS_ACQ_REG: &'static AcquisitionGroup =
    &CGROUP_BANDWIDTH_THROTTLED_PERIODS_ACQ;
#[distributed_slice(crate::agent::samplers::ACQUISITION_GROUPS)]
static CGROUP_BANDWIDTH_THROTTLED_TIME_ACQ_REG: &'static AcquisitionGroup =
    &CGROUP_BANDWIDTH_THROTTLED_TIME_ACQ;

/*
 * bpf prog stats
 */

#[metric(
    name = "rezolus_bpf_run_count",
    description = "The number of times Rezolus BPF programs have been run",
    metadata = { sampler = "cpu_bandwidth"}
)]
pub static BPF_RUN_COUNT: LazyCounter = LazyCounter::new(Counter::default);

#[metric(
    name = "rezolus_bpf_run_time",
    description = "The amount of time Rezolus BPF programs have been executing",
    metadata = { unit = "nanoseconds", sampler = "cpu_bandwidth"}
)]
pub static BPF_RUN_TIME: LazyCounter = LazyCounter::new(Counter::default);

// The kernel's `recursion_misses` for each of this sampler's programs, read
// with the run time and run count. One slot per program, labelled `program`;
// see `agent::recursion_misses`.
pub static BPF_PROGRAMS_ACQ: AcquisitionGroup = AcquisitionGroup::new_slotted(
    crate::agent::samplers::bpf_sampler_name("cpu_bandwidth"),
    "cpu_bandwidth_bpf_programs",
);

#[distributed_slice(crate::agent::samplers::ACQUISITION_GROUPS)]
static BPF_PROGRAMS_ACQ_REG: &'static AcquisitionGroup = &BPF_PROGRAMS_ACQ;

#[metric(
    name = "rezolus_bpf_recursion_misses",
    description = "The number of runs of a Rezolus BPF program that the kernel skipped because another run of the same program held its recursion guard on that CPU",
    metadata = { sampler = "cpu_bandwidth", acq_group = "cpu_bandwidth_bpf_programs" }
)]
pub static BPF_RECURSION_MISSES: CounterGroup =
    CounterGroup::new(crate::agent::recursion_misses::MAX_BPF_PROGRAMS);

/*
 * per-cgroup
 */

#[metric(
    name = "cgroup_cpu_bandwidth_quota",
    description = "The CPU bandwidth quota assigned to the cgroup in nanoseconds, or -1 when the cgroup has no quota (cpu.max = max)",
    metadata = { unit = "nanoseconds" }
)]
pub static CGROUP_CPU_BANDWIDTH_QUOTA: GaugeGroup = GaugeGroup::new(MAX_CGROUPS);

#[metric(
    name = "cgroup_cpu_bandwidth_period_duration",
    description = "The duration of the CFS bandwidth period in nanoseconds",
    metadata = { unit = "nanoseconds" }
)]
pub static CGROUP_CPU_BANDWIDTH_PERIOD_DURATION: GaugeGroup = GaugeGroup::new(MAX_CGROUPS);

#[metric(
    name = "cgroup_cpu_throttled_time",
    description = "Time the cgroup's per-CPU runqueues spent throttled by the CPU bandwidth controller, from throttle to unthrottle, summed over CPUs, in nanoseconds. A throttled runqueue counts whether or not a task is waiting on it; from kernel 6.6, cgroup_cpu_bandwidth_throttled_time counts it only while one is",
    metadata = { unit = "nanoseconds", acq_group = "cpu_bandwidth_cgroup_throttled_time" }
)]
pub static CGROUP_CPU_THROTTLED_TIME: CounterGroup = CounterGroup::new(MAX_CGROUPS);

#[metric(
    name = "cgroup_cpu_throttled",
    description = "The number of throttles of the cgroup's per-CPU runqueues by the CPU bandwidth controller, each counted when it ends",
    metadata = { unit = "events", acq_group = "cpu_bandwidth_cgroup_throttled_count" }
)]
pub static CGROUP_CPU_THROTTLED: CounterGroup = CounterGroup::new(MAX_CGROUPS);

#[metric(
    name = "cgroup_cpu_bandwidth_periods",
    description = "The total number of periods in a cgroup with the CPU bandwidth set",
    metadata = { unit = "events", acq_group = "cpu_bandwidth_cgroup_bandwidth_periods" }
)]
pub static CGROUP_CPU_BANDWIDTH_PERIODS: CounterGroup = CounterGroup::new(MAX_CGROUPS);

#[metric(
    name = "cgroup_cpu_bandwidth_throttled_periods",
    description = "The total number of throttled periods in a cgroup with the CPU bandwidth set",
    metadata = { unit = "events", acq_group = "cpu_bandwidth_cgroup_bandwidth_throttled_periods" }
)]
pub static CGROUP_CPU_BANDWIDTH_THROTTLED_PERIODS: CounterGroup = CounterGroup::new(MAX_CGROUPS);

#[metric(
    name = "cgroup_cpu_bandwidth_throttled_time",
    description = "The kernel's throttled time for the cgroup (cpu.stat throttled_usec), summed over CPUs, in nanoseconds. From kernel 6.6 a throttled runqueue counts only while a task is waiting on it; before 6.6 it counts from throttle to unthrottle, as in cgroup_cpu_throttled_time",
    metadata = { unit = "nanoseconds", acq_group = "cpu_bandwidth_cgroup_bandwidth_throttled_time" }
)]
pub static CGROUP_CPU_BANDWIDTH_THROTTLED_TIME: CounterGroup = CounterGroup::new(MAX_CGROUPS);

#[metric(
    name = "cgroup_cpuset_cpus",
    description = "The number of CPUs in the cgroup's cpuset.cpus.effective (cgroup v2 only): the CPUs its tasks may run on"
)]
pub static CGROUP_CPUSET_CPUS: GaugeGroup = GaugeGroup::new(MAX_CGROUPS);
