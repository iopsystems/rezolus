// SPDX-License-Identifier: GPL-2.0
// Copyright (c) 2025 The Rezolus Authors

// This BPF program probes CFS throttling events and changes to CFS bandwidth
// settings to capture metrics about throttling and cpu quota, and a host-wide
// histogram of throttle durations. It also counts
// events that can change a cgroup's cpuset.cpus.effective, so userspace reads
// the cpuset files only after one.

#include <vmlinux.h>
#include "../../../agent/bpf/cgroup.h"
#include "../../../agent/bpf/helpers.h"
#include <bpf/bpf_helpers.h>
#include <bpf/bpf_core_read.h>
#include <bpf/bpf_tracing.h>

#define HISTOGRAM_BUCKETS HISTOGRAM_BUCKETS_POW_3
#define HISTOGRAM_POWER 3
#define MAX_CPUS 1024

// kernel/sched/sched.h and include/vdso/time64.h; macros, so not in
// vmlinux.h
#define RUNTIME_INF ((u64)~0ULL)
#define NSEC_PER_USEC 1000ULL

// struct to pass bandwidth info to userspace
struct bandwidth_info {
    u32 id;     // cgroup id
    u64 quota;  // quota in nanoseconds
    u64 period; // period in nanoseconds
};

// dummy instance for skeleton to generate definition
struct cgroup_info _cgroup_info = {};
struct bandwidth_info _bandwidth_info = {};

// ringbuf to pass cgroup info
struct {
    __uint(type, BPF_MAP_TYPE_RINGBUF);
    __uint(key_size, 0);
    __uint(value_size, 0);
    __uint(max_entries, RINGBUF_CAPACITY);
} cgroup_info SEC(".maps");

// ringbuf to pass bandwidth info
struct {
    __uint(type, BPF_MAP_TYPE_RINGBUF);
    __uint(key_size, 0);
    __uint(value_size, 0);
    __uint(max_entries, RINGBUF_CAPACITY);
} bandwidth_info SEC(".maps");

// holds known cgroup serial numbers to help determine new or changed groups
struct {
    __uint(type, BPF_MAP_TYPE_ARRAY);
    __uint(map_flags, BPF_F_MMAPABLE);
    __type(key, u32);
    __type(value, u64);
    __uint(max_entries, MAX_CGROUPS);
} cgroup_serial_numbers SEC(".maps");

// track throttle start time of per-cpu cgroup runqueues
struct {
    __uint(type, BPF_MAP_TYPE_ARRAY);
    __uint(map_flags, BPF_F_MMAPABLE);
    __type(key, u32);
    __type(value, u64);
    __uint(max_entries, MAX_CGROUPS* MAX_CPUS);
} throttle_start SEC(".maps");

// counters

struct {
    __uint(type, BPF_MAP_TYPE_ARRAY);
    __uint(map_flags, BPF_F_MMAPABLE);
    __type(key, u32);
    __type(value, u64);
    __uint(max_entries, MAX_CGROUPS);
} throttled_time SEC(".maps");

struct {
    __uint(type, BPF_MAP_TYPE_ARRAY);
    __uint(map_flags, BPF_F_MMAPABLE);
    __type(key, u32);
    __type(value, u64);
    __uint(max_entries, MAX_CGROUPS);
} throttled_count SEC(".maps");

// per-cgroup periods
struct {
    __uint(type, BPF_MAP_TYPE_ARRAY);
    __uint(map_flags, BPF_F_MMAPABLE);
    __type(key, u32);
    __type(value, u64);
    __uint(max_entries, MAX_CGROUPS);
} bandwidth_periods SEC(".maps");

// per-cgroup throttled periods
struct {
    __uint(type, BPF_MAP_TYPE_ARRAY);
    __uint(map_flags, BPF_F_MMAPABLE);
    __type(key, u32);
    __type(value, u64);
    __uint(max_entries, MAX_CGROUPS);
} bandwidth_throttled_periods SEC(".maps");

// the serial number of the cgroup whose counts bandwidth_periods and
// bandwidth_throttled_periods hold, per cgroup id; written only by the period
// timer
struct {
    __uint(type, BPF_MAP_TYPE_ARRAY);
    __type(key, u32);
    __type(value, u64);
    __uint(max_entries, MAX_CGROUPS);
} period_counts_serial SEC(".maps");

// per-cgroup throttled time
struct {
    __uint(type, BPF_MAP_TYPE_ARRAY);
    __uint(map_flags, BPF_F_MMAPABLE);
    __type(key, u32);
    __type(value, u64);
    __uint(max_entries, MAX_CGROUPS);
} bandwidth_throttled_time SEC(".maps");

// Host-wide throttle durations in nanoseconds, one value per throttle of one
// cgroup's runqueue on one CPU.
struct {
    __uint(type, BPF_MAP_TYPE_ARRAY);
    __uint(map_flags, BPF_F_MMAPABLE);
    __type(key, u32);
    __type(value, u64);
    __uint(max_entries, HISTOGRAM_BUCKETS * HISTOGRAM_SLICES);
} throttle_duration SEC(".maps");

// The number of events that can have changed a cgroup's
// cpuset.cpus.effective, or the set of cgroups: entry 0, the only one.
// Userspace reads cgroupfs again when it changes (see cpuset.rs).
struct {
    __uint(type, BPF_MAP_TYPE_ARRAY);
    __uint(map_flags, BPF_F_MMAPABLE);
    __type(key, u32);
    __type(value, u64);
    __uint(max_entries, 1);
} cpuset_changes SEC(".maps");

// Each fentry or fexit program on a bandwidth function has a kprobe twin. For
// throttle_cfs_rq the two share a handler and only the attach mechanism
// differs. The fexit programs on unthrottle_cfs_rq, sched_cfs_period_timer and
// the bandwidth writes run at the function's return and their kprobe twins at
// its entry, so the twins can see different state (see each program). The
// cpuset programs at the end pair fexit with kretprobe instead. fentry is the
// cheaper dispatch (see
// docs/journal/2026-09-04-fentry-vs-kprobe-dispatch.md) but needs the target in
// the kernel's own BTF -- not merely a kernel that has BTF -- so the kprobe
// twins are the CO-RE-only fallback and one set is disabled at load time (see
// disabled_programs in mod.rs).

// Advances the 64-bit counter `*count` to the 32-bit kernel counter `now`.
// The stored value's low 32 bits are the kernel value last seen, so the
// difference is taken modulo 2^32 and the stored value carries on past the
// wrap instead of stopping there (a set-if-larger copy) or falling to 0 (a
// plain copy).
static __always_inline void extend_u32(u64* count, u32 now) {
    u32 delta = now - (u32)*count;
    *count += delta;
}

// Advances cgroup_id's period counters to the kernel's nr_periods and
// nr_throttled, or sets them to those values when they hold another cgroup's
// counts (an id reused, or the first call after the agent started).
//
// Only the period timer calls this, so one hrtimer runs it for a slot: a
// timer's callback does not run on two CPUs at once, and a removed cgroup's
// period timer is cancelled (destroy_cfs_bandwidth, from the cpu
// controller's css_free) before its css id is released. The new-cgroup paths
// zero the slot only while period_counts_serial names another cgroup
// (zero_foreign_period_counts), when this function stores whole values; a
// zero that lands after them leaves 0 under this cgroup's serial number, and
// the next call adds the kernel's whole count.
static __always_inline void update_period_counts(u32 cgroup_id, u64 serial_nr, u32 nr_periods,
                                                 u32 nr_throttled) {
    u64* owner = bpf_map_lookup_elem(&period_counts_serial, &cgroup_id);
    u64* periods = bpf_map_lookup_elem(&bandwidth_periods, &cgroup_id);
    u64* throttled = bpf_map_lookup_elem(&bandwidth_throttled_periods, &cgroup_id);
    if (!owner || !periods || !throttled)
        return;

    if (*owner != serial_nr) {
        *periods = nr_periods;
        *throttled = nr_throttled;
        *owner = serial_nr;
        return;
    }

    extend_u32(periods, nr_periods);
    extend_u32(throttled, nr_throttled);
}

// Zeroes cgroup_id's period counters when they hold another cgroup's counts.
// For a new cgroup seen outside the period timer: a cgroup with no quota has
// no running period timer, and would otherwise show the counts of an earlier
// cgroup with this id.
static __always_inline void zero_foreign_period_counts(u32 cgroup_id, u64 serial_nr) {
    u64* owner = bpf_map_lookup_elem(&period_counts_serial, &cgroup_id);
    if (!owner || *owner == serial_nr)
        return;

    u64 zero = 0;
    bpf_map_update_elem(&bandwidth_periods, &cgroup_id, &zero, BPF_ANY);
    bpf_map_update_elem(&bandwidth_throttled_periods, &cgroup_id, &zero, BPF_ANY);
}

// Reports a cgroup's CFS quota and period to userspace, zeroing its counters
// first when it is a cgroup the sampler has not seen. `period` and `quota` are
// nanoseconds, quota passed through as-is, RUNTIME_INF (u64 ~0) included --
// that is how the kernel spells "no limit", and userspace maps it to a
// sentinel rather than to a nanosecond count. See handle_bandwidth_info.
static __always_inline int report_bandwidth(struct task_group* tg, u64 period, u64 quota) {
    if (!tg)
        return 0;

    // get the cgroup id and serial number

    struct cgroup_subsys_state* css = &tg->css;
    if (!css)
        return 0;

    u32 cgroup_id = BPF_CORE_READ(css, id);
    if (cgroup_id >= MAX_CGROUPS)
        return 0;

    int ret = handle_new_cgroup_from_css(css, &cgroup_serial_numbers, &cgroup_info);

    if (ret == 0) {
        // New cgroup detected, zero the counters
        u64 zero = 0;
        bpf_map_update_elem(&throttled_time, &cgroup_id, &zero, BPF_ANY);
        bpf_map_update_elem(&throttled_count, &cgroup_id, &zero, BPF_ANY);
        bpf_map_update_elem(&bandwidth_throttled_time, &cgroup_id, &zero, BPF_ANY);
        zero_foreign_period_counts(cgroup_id, BPF_CORE_READ(css, serial_nr));
    }

    struct bandwidth_info* bw_info =
        bpf_ringbuf_reserve(&bandwidth_info, sizeof(struct bandwidth_info), 0);
    if (bw_info) {
        bw_info->id = cgroup_id;
        bw_info->quota = quota;
        bw_info->period = period;
        bpf_ringbuf_submit(bw_info, 0);
    }

    return 0;
}

// The quota and period the task group holds now, in nanoseconds: after a
// successful write, the values just applied; after a rejected one, the values
// it kept.
static __always_inline int report_applied_bandwidth(struct task_group* tg) {
    if (!tg)
        return 0;

    return report_bandwidth(tg, BPF_CORE_READ(tg, cfs_bandwidth.period),
                            BPF_CORE_READ(tg, cfs_bandwidth.quota));
}

static __always_inline int handle_throttle_cfs_rq(struct cfs_rq* cfs_rq) {
    int cpu = BPF_CORE_READ(cfs_rq, rq, cpu);

    // get the cgroup id and serial number

    struct task_group* tg = BPF_CORE_READ(cfs_rq, tg);
    if (!tg)
        return 0;

    struct cgroup_subsys_state* css = &tg->css;
    if (!css)
        return 0;

    u64 cgroup_id = BPF_CORE_READ(css, id);
    if (cgroup_id >= MAX_CGROUPS)
        return 0;

    int ret = handle_new_cgroup_from_css(css, &cgroup_serial_numbers, &cgroup_info);

    if (ret == 0) {
        // New cgroup detected, zero the counters. All five: the period
        // counters are extended from their stored value (extend_u32) and
        // bandwidth_throttled_time is written with array_set_if_larger, so a
        // value left over from an earlier cgroup with this id would corrupt or
        // hide the new cgroup's counts.
        u64 zero = 0;
        bpf_map_update_elem(&throttled_time, &cgroup_id, &zero, BPF_ANY);
        bpf_map_update_elem(&throttled_count, &cgroup_id, &zero, BPF_ANY);
        bpf_map_update_elem(&bandwidth_throttled_time, &cgroup_id, &zero, BPF_ANY);
        zero_foreign_period_counts((u32)cgroup_id, BPF_CORE_READ(css, serial_nr));

        struct bandwidth_info* bw_info =
            bpf_ringbuf_reserve(&bandwidth_info, sizeof(struct bandwidth_info), 0);
        if (bw_info) {
            bw_info->id = cgroup_id;
            bw_info->quota = BPF_CORE_READ(tg, cfs_bandwidth.quota);
            bw_info->period = BPF_CORE_READ(tg, cfs_bandwidth.period);
            bpf_ringbuf_submit(bw_info, 0);
        }
    }

    // Stamped at entry, before the kernel decides. throttle_cfs_rq returns
    // without throttling when __assign_cfs_rq_runtime finds runtime in the
    // global pool. On kernel 7.2 a cgroup that was never throttled entered
    // here about 100 times a second. Such a stamp is harmless, because only
    // unthrottle_cfs_rq reads it and a real throttle stamps again first; but
    // it is why the throttle is counted at unthrottle, not here.
    u64 now = bpf_ktime_get_ns();
    u32 cgroup_runqueue_idx = cpu * MAX_CGROUPS + (u32)cgroup_id;
    bpf_map_update_elem(&throttle_start, &cgroup_runqueue_idx, &now, BPF_ANY);

    return 0;
}

// Called at the exit of unthrottle_cfs_rq (fexit) or, in the kprobe fallback,
// at its entry. `at_exit` says which: only at exit is cfs_rq->throttled the
// outcome of the call.
static __always_inline int handle_unthrottle_cfs_rq(struct cfs_rq* cfs_rq, bool at_exit) {
    int cpu = BPF_CORE_READ(cfs_rq, rq, cpu);

    // get the cgroup id

    struct task_group* tg = BPF_CORE_READ(cfs_rq, tg);
    if (!tg)
        return 0;

    struct cgroup_subsys_state* css = &tg->css;
    if (!css)
        return 0;

    u64 cgroup_id = BPF_CORE_READ(css, id);
    if (cgroup_id >= MAX_CGROUPS)
        return 0;

    // skip accounting if the serial number doesn't match
    u64 serial_nr = BPF_CORE_READ(css, serial_nr);
    u64* elem = bpf_map_lookup_elem(&cgroup_serial_numbers, &cgroup_id);
    if (!elem || *elem != serial_nr)
        return 0;

    // nr_periods and nr_throttled are read by the period timer below, the
    // only place the kernel changes them. throttled_time is added to in
    // unthrottle_cfs_rq itself: the fexit reads it with this unthrottle's
    // interval, the kprobe fallback without it until the next read.
    u64 cgroup_throttled_time = BPF_CORE_READ(cfs_rq, tg, cfs_bandwidth.throttled_time);

    // benign race: the kernel counter is monotone, so the non-atomic
    // load+compare+store in array_set_if_larger can lose an occasional
    // concurrent update and the next observation self-heals
    array_set_if_larger(&bandwidth_throttled_time, (u32)cgroup_id, cgroup_throttled_time);

    // From v6.18 unthrottle_cfs_rq returns early, with the runqueue still
    // throttled, when cfs_rq->runtime_enabled && runtime_remaining <= 0: a
    // task still running in the kernel used the new runtime first (in v7.4
    // update_curr, just before the check, charges what it ran since the last
    // clock update). The throttle has not ended, so nothing is recorded and
    // throttle_start is kept for the unthrottle that takes effect. Only
    // throttle_cfs_rq sets throttled, and it cannot run on this runqueue
    // between the call clearing throttled and returning, so before v6.18 the
    // check always passes (checked in v5.8, v6.12, v6.18 and v7.4). The caller
    // holds this rq's lock. Before v6.18 the call enqueues only into parent
    // runqueues. From v6.18 tg_unthrottle_up puts this runqueue's throttled
    // tasks back on it, which reaches check_enqueue_throttle and update_curr
    // for it, and neither throttles: check_enqueue_throttle returns while the
    // runqueue has a running entity, and otherwise finds runtime_remaining
    // above 0, as the call has just checked (v7.4 no longer throttles there);
    // update_curr charges only the running entity, through
    // __account_cfs_rq_runtime, which in v6.18 does not throttle and in v7.4
    // finds no time to charge, since the call ran update_curr itself at the
    // check and does not advance the rq clock. Nor does throttle_cfs_rq run,
    // and stamp again, while the runqueue stays throttled: each of its
    // callers returns first when the runqueue is throttled.
    //
    // The kprobe fallback fires at entry and cannot see the outcome. From
    // v6.18 it records a throttle that the call leaves in place, up to that
    // call, and the unthrottle that later takes effect finds throttle_start
    // zeroed and records nothing.
    //
    // throttled is an int before v6.18 and, from v6.18, a one-bit bool
    // beside pelt_clock_throttled (sched.h: `bool throttled:1; bool
    // pelt_clock_throttled:1;`). vmlinux.h declares the int, so a plain read
    // would load four bytes from v6.18 and see pelt_clock_throttled too: a
    // child unthrottled under a still-throttled parent keeps that bit set
    // (tg_unthrottle_up returns while throttle_count is above 0), and the
    // throttle would be lost. The bitfield read takes the field's size and
    // bit position from the kernel's BTF.
    if (at_exit && BPF_CORE_READ_BITFIELD_PROBED(cfs_rq, throttled))
        return 0;

    u32 cgroup_runqueue_idx = cpu * MAX_CGROUPS + (u32)cgroup_id;
    u64* start_ts = bpf_map_lookup_elem(&throttle_start, &cgroup_runqueue_idx);
    if (!start_ts || *start_ts == 0)
        return 0;

    // The count, the time and the histogram are added here, when the throttle
    // ends. A stamp later than now would underflow into the histogram's top
    // bucket, so, as in the scheduler sampler, it is dropped rather than
    // counted.
    u64 now = bpf_ktime_get_ns();
    u64 start = *start_ts;
    if (now >= start) {
        u64 duration = now - start;
        array_add(&throttled_time, cgroup_id, duration);
        array_incr(&throttled_count, cgroup_id);
        histogram_incr(&throttle_duration, HISTOGRAM_POWER, duration);
    }

    u64 zero = 0;
    bpf_map_update_elem(&throttle_start, &cgroup_runqueue_idx, &zero, BPF_ANY);

    return 0;
}

// Advances the per-cgroup counters to cfs_bandwidth's nr_periods,
// nr_throttled and throttled_time. Called from the period timer, which is
// where the kernel advances nr_periods and nr_throttled
// (do_sched_cfs_period_timer): once per period while the cgroup has a quota
// and was active, and not at all while the timer is stopped for an idle
// cgroup, so the counters match cpu.stat.
//
// The timer runs once per period per active quota'd cgroup (10/s at the
// default 100ms period), independent of the workload's event rate.
static __always_inline int handle_period_timer(struct hrtimer* timer) {
    if (!timer)
        return 0;

    // timer is &tg->cfs_bandwidth.period_timer; step back to the task_group.
    // Both offsets are CO-RE relocated.
    struct task_group* tg =
        (struct task_group*)((void*)timer -
                             bpf_core_field_offset(struct task_group, cfs_bandwidth) -
                             bpf_core_field_offset(struct cfs_bandwidth, period_timer));

    struct cgroup_subsys_state* css = &tg->css;

    u32 cgroup_id = BPF_CORE_READ(css, id);
    if (cgroup_id >= MAX_CGROUPS)
        return 0;

    int ret = handle_new_cgroup_from_css(css, &cgroup_serial_numbers, &cgroup_info);

    if (ret < 0)
        return 0;

    if (ret == 0) {
        // New cgroup detected (its quota was set before the agent started, or
        // the id was reused): zero the counters and report its quota and
        // period, which the cpu.max write probe did not see. The period
        // counters are set in update_period_counts.
        u64 zero = 0;
        bpf_map_update_elem(&throttled_time, &cgroup_id, &zero, BPF_ANY);
        bpf_map_update_elem(&throttled_count, &cgroup_id, &zero, BPF_ANY);
        bpf_map_update_elem(&bandwidth_throttled_time, &cgroup_id, &zero, BPF_ANY);

        struct bandwidth_info* bw_info =
            bpf_ringbuf_reserve(&bandwidth_info, sizeof(struct bandwidth_info), 0);
        if (bw_info) {
            bw_info->id = cgroup_id;
            bw_info->quota = BPF_CORE_READ(tg, cfs_bandwidth.quota);
            bw_info->period = BPF_CORE_READ(tg, cfs_bandwidth.period);
            bpf_ringbuf_submit(bw_info, 0);
        }
    }

    u32 nr_periods = BPF_CORE_READ(tg, cfs_bandwidth.nr_periods);
    u32 nr_throttled = BPF_CORE_READ(tg, cfs_bandwidth.nr_throttled);
    u64 cgroup_throttled_time = BPF_CORE_READ(tg, cfs_bandwidth.throttled_time);

    // nr_periods and nr_throttled are 32-bit and wrap, so they are extended to
    // 64 bits rather than copied.
    update_period_counts(cgroup_id, BPF_CORE_READ(css, serial_nr), nr_periods, nr_throttled);

    // benign race: the kernel counter is monotone and 64-bit, and the
    // unthrottle_cfs_rq probe also writes this slot, so the non-atomic
    // load+compare+store in array_set_if_larger can lose an occasional
    // concurrent update and the next observation self-heals
    array_set_if_larger(&bandwidth_throttled_time, cgroup_id, cgroup_throttled_time);

    return 0;
}

// A cpu.max or cpu.max.burst write (cgroup v1: cpu.cfs_quota_us,
// cpu.cfs_period_us, cpu.cfs_burst_us). Two kernel functions, chosen in mod.rs
// by which one this kernel has:
//
// - tg_set_bandwidth (6.17+): validates the request and calls
//   tg_set_cfs_bandwidth, which from 6.17 has no other caller and takes
//   microseconds. The 6.18 and 7.2 builds measured inline
//   tg_set_cfs_bandwidth, so neither kallsyms nor BTF has it there.
// - tg_set_cfs_bandwidth (before 6.17): validates and applies, taking
//   nanoseconds.
//
// The fexit programs read the task group's cfs_bandwidth after the function
// returns, so they report the values applied (or kept, on a rejected write),
// in nanoseconds whichever function it was. They read only the first argument
// and not the return value: the return value sits at arg slot `nr_args`, and
// tg_set_cfs_bandwidth gained `burst` in 5.14 (f4183717b370), so a program
// reading slot 4 is rejected at load on a 3-arg kernel such as 5.10 LTS, which
// is fatal for the whole skeleton.
//
// The kprobe twins fire at entry and read the arguments, so they report what
// userspace asked for, including a write the kernel then rejects.

SEC("fexit/tg_set_bandwidth")
int BPF_PROG(tg_set_bandwidth_fexit, struct task_group* tg) {
    return report_applied_bandwidth(tg);
}

SEC("kprobe/tg_set_bandwidth")
int BPF_KPROBE(tg_set_bandwidth_kprobe, struct task_group* tg, u64 period_us, u64 quota_us) {
    u64 quota = quota_us == RUNTIME_INF ? RUNTIME_INF : quota_us * NSEC_PER_USEC;
    return report_bandwidth(tg, period_us * NSEC_PER_USEC, quota);
}

SEC("fexit/tg_set_cfs_bandwidth")
int BPF_PROG(tg_set_cfs_bandwidth_fexit, struct task_group* tg) {
    return report_applied_bandwidth(tg);
}

// Before 6.17 the signature is tg_set_cfs_bandwidth(tg, period, quota[, burst])
// in nanoseconds.
SEC("kprobe/tg_set_cfs_bandwidth")
int BPF_KPROBE(tg_set_cfs_bandwidth_kprobe, struct task_group* tg, u64 period, u64 quota) {
    return report_bandwidth(tg, period, quota);
}

// Exit, so the read sees this firing's nr_periods/nr_throttled increments and
// the unthrottles distribute_cfs_runtime did on this CPU. The kprobe fallback
// fires at entry and so reads the values as of the previous period.
SEC("fexit/sched_cfs_period_timer")
int BPF_PROG(sched_cfs_period_timer_fexit, struct hrtimer* timer) {
    return handle_period_timer(timer);
}

SEC("kprobe/sched_cfs_period_timer")
int BPF_KPROBE(sched_cfs_period_timer_kprobe, struct hrtimer* timer) {
    return handle_period_timer(timer);
}

SEC("fentry/throttle_cfs_rq")
int BPF_PROG(throttle_cfs_rq_fentry, struct cfs_rq* cfs_rq) {
    return handle_throttle_cfs_rq(cfs_rq);
}

SEC("kprobe/throttle_cfs_rq")
int BPF_KPROBE(throttle_cfs_rq_kprobe, struct cfs_rq* cfs_rq) {
    return handle_throttle_cfs_rq(cfs_rq);
}

// fexit, so the handler sees whether the call ended the throttle; the kprobe
// fallback fires at entry. See handle_unthrottle_cfs_rq.
SEC("fexit/unthrottle_cfs_rq")
int BPF_PROG(unthrottle_cfs_rq_fexit, struct cfs_rq* cfs_rq) {
    return handle_unthrottle_cfs_rq(cfs_rq, true);
}

SEC("kprobe/unthrottle_cfs_rq")
int BPF_KPROBE(unthrottle_cfs_rq_kprobe, struct cfs_rq* cfs_rq) {
    return handle_unthrottle_cfs_rq(cfs_rq, false);
}

// Events after which a cgroup's cpuset.cpus.effective, or the set of cgroups,
// may differ. Each is an fexit, or where fentry cannot attach a kretprobe, so
// the counter moves only once the change is visible in cgroupfs; mod.rs loads
// one of the two per function, or neither when the kernel lacks it.
//
// - cgroup_mkdir, cgroup_rmdir: a cgroup created or removed.
//   mkdir returns after the new directory is visible.
// - cpuset_css_offline: before 6.15, removing a partition root returns its
//   CPUs to the parent here, in work queued after cgroup_rmdir returns.
// - cgroup_subtree_control_write: a controller enabled or disabled for a
//   cgroup's children, which adds or removes their cpuset files.
// - cpuset_write_resmask: a write to cpuset.cpus or cpuset.cpus.exclusive
//   (and cpuset.mems), which can change the effective CPUs of the cgroup and
//   its descendants.
// - cpuset_partition_write (6.15+), sched_partition_write (before 6.15):
//   cpuset.cpus.partition (v2).
// - cpuset_update_active_cpus: a CPU going online or offline. From 6.10 it
//   updates the cpusets before returning.
// - cpuset_hotplug_workfn: before 6.10, the work that cpuset_update_active_cpus
//   queues, which updates the cpusets.

static __always_inline int cpuset_changed(void) {
    array_incr(&cpuset_changes, 0);
    return 0;
}

SEC("fexit/cgroup_mkdir")
int BPF_PROG(cgroup_mkdir_fexit) {
    return cpuset_changed();
}

SEC("kretprobe/cgroup_mkdir")
int BPF_KRETPROBE(cgroup_mkdir_kretprobe) {
    return cpuset_changed();
}

SEC("fexit/cgroup_rmdir")
int BPF_PROG(cgroup_rmdir_fexit) {
    return cpuset_changed();
}

SEC("kretprobe/cgroup_rmdir")
int BPF_KRETPROBE(cgroup_rmdir_kretprobe) {
    return cpuset_changed();
}

SEC("fexit/cpuset_css_offline")
int BPF_PROG(cpuset_css_offline_fexit) {
    return cpuset_changed();
}

SEC("kretprobe/cpuset_css_offline")
int BPF_KRETPROBE(cpuset_css_offline_kretprobe) {
    return cpuset_changed();
}

SEC("fexit/cgroup_subtree_control_write")
int BPF_PROG(cgroup_subtree_control_write_fexit) {
    return cpuset_changed();
}

SEC("kretprobe/cgroup_subtree_control_write")
int BPF_KRETPROBE(cgroup_subtree_control_write_kretprobe) {
    return cpuset_changed();
}

SEC("fexit/sched_partition_write")
int BPF_PROG(sched_partition_write_fexit) {
    return cpuset_changed();
}

SEC("kretprobe/sched_partition_write")
int BPF_KRETPROBE(sched_partition_write_kretprobe) {
    return cpuset_changed();
}

SEC("fexit/cpuset_write_resmask")
int BPF_PROG(cpuset_write_resmask_fexit) {
    return cpuset_changed();
}

SEC("kretprobe/cpuset_write_resmask")
int BPF_KRETPROBE(cpuset_write_resmask_kretprobe) {
    return cpuset_changed();
}

SEC("fexit/cpuset_partition_write")
int BPF_PROG(cpuset_partition_write_fexit) {
    return cpuset_changed();
}

SEC("kretprobe/cpuset_partition_write")
int BPF_KRETPROBE(cpuset_partition_write_kretprobe) {
    return cpuset_changed();
}

SEC("fexit/cpuset_update_active_cpus")
int BPF_PROG(cpuset_update_active_cpus_fexit) {
    return cpuset_changed();
}

SEC("kretprobe/cpuset_update_active_cpus")
int BPF_KRETPROBE(cpuset_update_active_cpus_kretprobe) {
    return cpuset_changed();
}

SEC("fexit/cpuset_hotplug_workfn")
int BPF_PROG(cpuset_hotplug_workfn_fexit) {
    return cpuset_changed();
}

SEC("kretprobe/cpuset_hotplug_workfn")
int BPF_KRETPROBE(cpuset_hotplug_workfn_kretprobe) {
    return cpuset_changed();
}

char LICENSE[] SEC("license") = "GPL";
