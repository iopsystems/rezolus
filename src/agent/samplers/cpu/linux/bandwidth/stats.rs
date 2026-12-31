use crate::common::HISTOGRAM_GROUPING_POWER;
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

/// The host-wide throttle duration histogram, its own group: one histogram
/// map, read in one sweep, and a declared group holds only histograms or
/// none (principle 18).
pub static THROTTLE_DURATION_ACQ: AcquisitionGroup = AcquisitionGroup::new(
    crate::agent::samplers::bpf_sampler_name("cpu_bandwidth"),
    "cpu_bandwidth_throttle_duration",
);

#[distributed_slice(crate::agent::samplers::ACQUISITION_GROUPS)]
static THROTTLE_DURATION_ACQ_REG: &'static AcquisitionGroup = &THROTTLE_DURATION_ACQ;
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
    description = "The number of runs of a BPF program that the kernel skipped because a recursion guard was already held on that CPU",
    metadata = { sampler = "cpu_bandwidth", acq_group = "cpu_bandwidth_bpf_programs" }
)]
pub static BPF_RECURSION_MISSES: CounterGroup =
    CounterGroup::new(crate::agent::recursion_misses::MAX_BPF_PROGRAMS);

/*
 * host-wide
 */

#[metric(
    name = "cpu_throttle_duration",
    description = "Distribution of the durations of CPU bandwidth throttles, host-wide: one value per throttle of one cgroup's runqueue on one CPU, from throttle to unthrottle, so a cgroup throttled on four CPUs adds four values. Recorded when the throttle ends, so a throttle still in progress is not in it. The same throttles as cgroup_cpu_throttled and cgroup_cpu_throttled_time: those say which cgroup, this says how long each throttle lasted",
    metadata = { unit = "nanoseconds", acq_group = "cpu_bandwidth_throttle_duration" }
)]
pub static CPU_THROTTLE_DURATION: RwLockCounterHistogram =
    RwLockCounterHistogram::new(HISTOGRAM_GROUPING_POWER, 64);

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

// Checks of the BPF source text. Unit tests do not load the program; the CI
// smoketest does. This file is compiled on every target (see samplers/cpu/mod.rs), so
// these run on macOS as well as Linux.
#[cfg(test)]
mod bpf_source {
    const SOURCE: &str = include_str!("mod.bpf.c");

    /// The text of the C function whose definition starts with `signature`,
    /// up to its closing brace at the start of a line.
    fn function(signature: &str) -> &'static str {
        let start = SOURCE
            .find(signature)
            .unwrap_or_else(|| panic!("mod.bpf.c lacks {signature:?}"));
        let len = SOURCE[start..]
            .find("\n}\n")
            .expect("function has a closing brace");
        &SOURCE[start..start + len + 2]
    }

    fn position(haystack: &str, needle: &str) -> usize {
        haystack
            .find(needle)
            .unwrap_or_else(|| panic!("lacks {needle:?}"))
    }

    /// The BTF program runs at the return of unthrottle_cfs_rq, where
    /// cfs_rq->throttled is the outcome of the call, and tells the handler
    /// so; the kprobe twin runs at entry and says it does not.
    #[test]
    fn unthrottle_btf_program_is_fexit() {
        for program in [
            "SEC(\"fexit/unthrottle_cfs_rq\")\n\
             int BPF_PROG(unthrottle_cfs_rq_fexit, struct cfs_rq* cfs_rq) {\n    \
             return handle_unthrottle_cfs_rq(cfs_rq, true);\n}\n",
            "SEC(\"kprobe/unthrottle_cfs_rq\")\n\
             int BPF_KPROBE(unthrottle_cfs_rq_kprobe, struct cfs_rq* cfs_rq) {\n    \
             return handle_unthrottle_cfs_rq(cfs_rq, false);\n}\n",
        ] {
            assert!(SOURCE.contains(program), "mod.bpf.c lacks {program:?}");
        }
        assert!(!SOURCE.contains("fentry/unthrottle_cfs_rq"));
    }

    /// An unthrottle call that leaves the runqueue throttled (from 6.18)
    /// records nothing and keeps throttle_start: the check returns before
    /// throttle_start is read or zeroed. `throttled` is a one-bit field from
    /// 6.18, so it is read as a bitfield, never as the int vmlinux.h
    /// declares.
    #[test]
    fn unthrottle_returns_while_still_throttled() {
        let handler = function("static __always_inline int handle_unthrottle_cfs_rq(");
        let check = position(
            handler,
            "    if (at_exit && BPF_CORE_READ_BITFIELD_PROBED(cfs_rq, throttled))\n        \
             return 0;\n",
        );
        let lookup = position(handler, "bpf_map_lookup_elem(&throttle_start,");
        let zero = position(handler, "bpf_map_update_elem(&throttle_start,");
        assert!(
            check < lookup,
            "the throttled check must precede the lookup"
        );
        assert!(check < zero, "the throttled check must precede the zeroing");
        assert!(
            !SOURCE.contains("BPF_CORE_READ(cfs_rq, throttled)"),
            "cfs_rq->throttled read as an int"
        );
    }

    /// A start stamp later than now is dropped, not wrapped into the
    /// histogram's top bucket: every use of the duration is inside the guard.
    #[test]
    fn unthrottle_duration_is_guarded() {
        let handler = function("static __always_inline int handle_unthrottle_cfs_rq(");
        let guard = "    if (now >= start) {\n";
        let start = position(handler, guard) + guard.len();
        let len = position(&handler[start..], "\n    }\n");
        let body = &handler[start..start + len];
        for line in [
            "u64 duration = now - start;",
            "array_add(&throttled_time, cgroup_id, duration);",
            "array_incr(&throttled_count, cgroup_id);",
            "histogram_incr(&throttle_duration, HISTOGRAM_POWER, duration);",
        ] {
            assert!(body.contains(line), "the guard lacks {line:?}");
            assert_eq!(
                handler.matches(line).count(),
                1,
                "{line:?} also outside the guard"
            );
        }
    }
}
