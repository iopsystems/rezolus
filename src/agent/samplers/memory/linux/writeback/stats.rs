use crate::common::HISTOGRAM_GROUPING_POWER;
use metriken::*;

use crate::agent::timing::AcquisitionGroup;
use crate::agent::MAX_CGROUPS;
use linkme::distributed_slice;

// this is hard-coded still and must match the BPF histograms which are fixed to
// use 2^64-1 as the max value
static LATENCY_HISTOGRAM_MAX: u8 = 64;

// Registered here (not in mod.rs) because this file is also `include!`d
// directly on non-Linux platforms (see `memory/mod.rs`'s
// `#[cfg(not(target_os = "linux"))] mod stats` fallback) to keep metric
// identity stable across platforms, while `mod.rs`'s BPF sampler code is
// Linux-only.
//
// Three groups (principle 18): every machine-wide counter lives in one
// `counters` map read in one sweep, as `blockio` reads ops and bytes from one
// map; the throttle histogram is its own family, and the per-cgroup counters
// are a slotted group of their own.
pub static COUNTERS_ACQ: AcquisitionGroup = AcquisitionGroup::new(
    crate::agent::samplers::bpf_sampler_name("memory_writeback"),
    "memory_writeback_counters",
);

#[distributed_slice(crate::agent::samplers::ACQUISITION_GROUPS)]
static COUNTERS_ACQ_REG: &'static AcquisitionGroup = &COUNTERS_ACQ;

pub static THROTTLE_LATENCIES_ACQ: AcquisitionGroup = AcquisitionGroup::new(
    crate::agent::samplers::bpf_sampler_name("memory_writeback"),
    "memory_writeback_throttle_latencies",
);

#[distributed_slice(crate::agent::samplers::ACQUISITION_GROUPS)]
static THROTTLE_LATENCIES_ACQ_REG: &'static AcquisitionGroup = &THROTTLE_LATENCIES_ACQ;

// The per-cgroup throttle counters (`CgroupCounters`), present only with
// `cgroup_attribution`: one family, one slotted group, as `memory_pagecache`'s
// `memory_pagecache_cgroup`.
pub static CGROUP_ACQ: AcquisitionGroup = AcquisitionGroup::new_slotted(
    crate::agent::samplers::bpf_sampler_name("memory_writeback"),
    "memory_writeback_cgroup",
);

#[distributed_slice(crate::agent::samplers::ACQUISITION_GROUPS)]
static CGROUP_ACQ_REG: &'static AcquisitionGroup = &CGROUP_ACQ;

/*
 * bpf prog stats
 */

#[metric(
    name = "rezolus_bpf_run_count",
    description = "The number of times Rezolus BPF programs have been run",
    metadata = { sampler = "memory_writeback"}
)]
pub static BPF_RUN_COUNT: LazyCounter = LazyCounter::new(Counter::default);

#[metric(
    name = "rezolus_bpf_run_time",
    description = "The amount of time Rezolus BPF programs have been executing",
    metadata = { unit = "nanoseconds", sampler = "memory_writeback"}
)]
pub static BPF_RUN_TIME: LazyCounter = LazyCounter::new(Counter::default);

// The kernel's `recursion_misses` for each of this sampler's programs, read
// with the run time and run count. One slot per program, labelled `program`;
// see `agent::recursion_misses`.
pub static BPF_PROGRAMS_ACQ: AcquisitionGroup = AcquisitionGroup::new_slotted(
    crate::agent::samplers::bpf_sampler_name("memory_writeback"),
    "memory_writeback_bpf_programs",
);

#[distributed_slice(crate::agent::samplers::ACQUISITION_GROUPS)]
static BPF_PROGRAMS_ACQ_REG: &'static AcquisitionGroup = &BPF_PROGRAMS_ACQ;

#[metric(
    name = "rezolus_bpf_recursion_misses",
    description = "The number of runs of a BPF program that the kernel skipped because a recursion guard was already held on that CPU",
    metadata = { sampler = "memory_writeback", acq_group = "memory_writeback_bpf_programs" }
)]
pub static BPF_RECURSION_MISSES: CounterGroup =
    CounterGroup::new(crate::agent::recursion_misses::MAX_BPF_PROGRAMS);

/*
 * throttling: balance_dirty_pages
 */

#[metric(
    name = "writeback_throttle_latency",
    description = "Distribution of the time a task that dirtied pages was made to sleep by the writeback throttle (balance_dirty_pages), in nanoseconds at one-jiffy resolution. Only sleeps are counted; an evaluation that did not throttle adds nothing here",
    metadata = { unit = "nanoseconds", acq_group = "memory_writeback_throttle_latencies" }
)]
pub static WRITEBACK_THROTTLE_LATENCY: RwLockCounterHistogram =
    RwLockCounterHistogram::new(HISTOGRAM_GROUPING_POWER, LATENCY_HISTOGRAM_MAX);

#[metric(
    name = "writeback_throttle_checks",
    description = "The number of times a task that dirtied pages was evaluated by the writeback throttle while dirty pages were above the free-run ceiling (midway between the background and hard limits). Zero means dirty pages never came near the limit; evaluations below the ceiling are not traced",
    metadata = { unit = "operations", acq_group = "memory_writeback_counters" }
)]
pub static WRITEBACK_THROTTLE_CHECKS: LazyCounter = LazyCounter::new(Counter::default);

#[metric(
    name = "writeback_throttle_events",
    description = "The number of throttle evaluations that made the writer sleep. Non-zero means dirty pages are accumulating faster than writeback drains them and writers are paying for it on their own thread",
    metadata = { unit = "operations", acq_group = "memory_writeback_counters" }
)]
pub static WRITEBACK_THROTTLE_EVENTS: LazyCounter = LazyCounter::new(Counter::default);

#[metric(
    name = "writeback_throttled_time",
    description = "Total time writers have spent asleep in the writeback throttle, in nanoseconds; the sum of writeback_throttle_latency",
    metadata = { unit = "nanoseconds", acq_group = "memory_writeback_counters" }
)]
pub static WRITEBACK_THROTTLED_TIME: LazyCounter = LazyCounter::new(Counter::default);

/*
 * flusher activity
 */

#[metric(
    name = "writeback_pages_written",
    description = "Pages the flusher threads reported written back (writeback_pages_written), summed over flusher wakeups",
    metadata = { unit = "pages", acq_group = "memory_writeback_counters" }
)]
pub static WRITEBACK_PAGES_WRITTEN: LazyCounter = LazyCounter::new(Counter::default);

#[metric(
    name = "writeback_runs",
    description = "Flusher passes run because dirty pages exceeded the background threshold. A work item covering many inodes makes several passes",
    metadata = { unit = "operations", reason = "background", acq_group = "memory_writeback_counters" }
)]
pub static WRITEBACK_RUNS_BACKGROUND: LazyCounter = LazyCounter::new(Counter::default);

#[metric(
    name = "writeback_runs",
    description = "Flusher passes run for memory reclaim (vmscan) to free dirty pages",
    metadata = { unit = "operations", reason = "vmscan", acq_group = "memory_writeback_counters" }
)]
pub static WRITEBACK_RUNS_VMSCAN: LazyCounter = LazyCounter::new(Counter::default);

#[metric(
    name = "writeback_runs",
    description = "Flusher passes run for sync, syncfs or a filesystem-wide flush",
    metadata = { unit = "operations", reason = "sync", acq_group = "memory_writeback_counters" }
)]
pub static WRITEBACK_RUNS_SYNC: LazyCounter = LazyCounter::new(Counter::default);

#[metric(
    name = "writeback_runs",
    description = "Flusher passes run by the periodic flusher (dirty_writeback_centisecs), writing pages older than dirty_expire_centisecs",
    metadata = { unit = "operations", reason = "periodic", acq_group = "memory_writeback_counters" }
)]
pub static WRITEBACK_RUNS_PERIODIC: LazyCounter = LazyCounter::new(Counter::default);

#[metric(
    name = "writeback_runs",
    description = "Flusher passes run by laptop mode's timer",
    metadata = { unit = "operations", reason = "laptop_timer", acq_group = "memory_writeback_counters" }
)]
pub static WRITEBACK_RUNS_LAPTOP_TIMER: LazyCounter = LazyCounter::new(Counter::default);

#[metric(
    name = "writeback_runs",
    description = "Flusher passes run by a filesystem to free space",
    metadata = { unit = "operations", reason = "fs_free_space", acq_group = "memory_writeback_counters" }
)]
pub static WRITEBACK_RUNS_FS_FREE_SPACE: LazyCounter = LazyCounter::new(Counter::default);

#[metric(
    name = "writeback_runs",
    description = "Flusher passes run by the flusher forker thread",
    metadata = { unit = "operations", reason = "forker_thread", acq_group = "memory_writeback_counters" }
)]
pub static WRITEBACK_RUNS_FORKER_THREAD: LazyCounter = LazyCounter::new(Counter::default);

#[metric(
    name = "writeback_runs",
    description = "Flusher passes run to flush pages a cgroup dirtied on another cgroup's writeback domain",
    metadata = { unit = "operations", reason = "foreign_flush", acq_group = "memory_writeback_counters" }
)]
pub static WRITEBACK_RUNS_FOREIGN_FLUSH: LazyCounter = LazyCounter::new(Counter::default);

/*
 * per-cgroup throttling, with `cgroup_attribution`
 */

#[metric(
    name = "cgroup_writeback_throttle_events",
    description = "The number of writeback throttle evaluations that made a writer sleep, by the cgroup of the throttled task; the per-cgroup writeback_throttle_events",
    metadata = { unit = "operations", acq_group = "memory_writeback_cgroup" }
)]
pub static CGROUP_WRITEBACK_THROTTLE_EVENTS: CounterGroup = CounterGroup::new(MAX_CGROUPS);

#[metric(
    name = "cgroup_writeback_throttled_time",
    description = "Total time a cgroup's writers have spent asleep in the writeback throttle, in nanoseconds; the per-cgroup writeback_throttled_time. Divided by cgroup_writeback_throttle_events it is the cgroup's mean throttle sleep",
    metadata = { unit = "nanoseconds", acq_group = "memory_writeback_cgroup" }
)]
pub static CGROUP_WRITEBACK_THROTTLED_TIME: CounterGroup = CounterGroup::new(MAX_CGROUPS);
