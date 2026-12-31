// SPDX-License-Identifier: GPL-2.0
// Copyright (c) 2026 The Rezolus Authors

// This BPF program instruments the kernel's page-cache writeback: the
// throttle that makes a writer sleep when dirty pages near their limit
// (balance_dirty_pages), the flusher work items and why they ran
// (writeback_start), and the pages the flushers wrote (writeback_pages_written).
// Filesystem-agnostic. Design: docs/journal/2026-09-28-filesystem-telemetry-gaps.md, C1.
//
// With `cgroup_attribution` on, each throttle sleep and its length are also
// counted against the throttled task's cgroup (cgroup_throttle_events,
// cgroup_throttled_time).
//
// Every hook is a tracepoint with a tp_btf twin and a raw_tp twin sharing one
// handler; mod.rs disables the unused twin per hook on kernel_btf_has_tracepoints.
//
// balance_dirty_pages has two known argument lists. Through the kernels the
// vendored headers came from it is
//   (wb, thresh, bg_thresh, dirty, bdi_thresh, bdi_dirty, dirty_ratelimit,
//    task_ratelimit, dirtied, period, pause, start_time)          -- 12 args
// and a later rework passes the dirty_throttle_control instead of its fields:
//   (wb, dtc, dirty_ratelimit, task_ratelimit, dirtied, period, pause,
//    start_time)                                                 -- 8 args.
// A tp_btf/raw_tp program reads arguments by position, so a program for one
// arity reads the wrong argument on the other with no error. There is one
// program per arity below and mod.rs selects on the argument count BTF
// reports (kernel_btf_tracepoint_arg_count); an unknown count loads no program
// and reports the hook unsupported rather than guessing.

#include <vmlinux.h>
#include "../../../agent/bpf/cgroup.h"
#include "../../../agent/bpf/helpers.h"
#include <bpf/bpf_helpers.h>
#include <bpf/bpf_core_read.h>
#include <bpf/bpf_tracing.h>

#define COUNTER_GROUP_WIDTH 16
#define HISTOGRAM_BUCKETS HISTOGRAM_BUCKETS_POW_3
#define HISTOGRAM_POWER 3
#define MAX_CPUS 1024

// counters: one bank of COUNTER_GROUP_WIDTH per CPU. The order MUST match the
// `counters` vec in mod.rs.
#define C_THROTTLE_CHECKS 0
#define C_THROTTLE_EVENTS 1
#define C_THROTTLED_TIME 2
#define C_PAGES_WRITTEN 3
// runs by reason: C_RUNS_BASE + one slot per wb_reason, in the order of
// mod.rs's `counters` vec (background, vmscan, sync, periodic, laptop_timer,
// fs_free_space, forker_thread, foreign_flush).
#define C_RUNS_BASE 4
#define RUN_REASONS 8

struct {
    __uint(type, BPF_MAP_TYPE_ARRAY);
    __uint(map_flags, BPF_F_MMAPABLE);
    __type(key, u32);
    __type(value, u64);
    __uint(max_entries, MAX_CPUS* COUNTER_GROUP_WIDTH);
} counters SEC(".maps");

struct {
    __uint(type, BPF_MAP_TYPE_ARRAY);
    __uint(map_flags, BPF_F_MMAPABLE);
    __type(key, u32);
    __type(value, u64);
    __uint(max_entries, HISTOGRAM_BUCKETS * HISTOGRAM_SLICES);
} throttle_latency SEC(".maps");

// [0] = nanoseconds per jiffy, written by userspace before attach (see
// jiffy_ns() in bpf/mod.rs). The `pause` a tp_btf/raw_tp program receives is
// the raw argument, in jiffies; the millisecond value exists only in the
// tracepoint's formatted record. Zero (userspace could not measure the tick)
// disables the sleep histogram and total; the counts still land.
struct {
    __uint(type, BPF_MAP_TYPE_ARRAY);
    __uint(map_flags, BPF_F_MMAPABLE);
    __type(key, u32);
    __type(value, u64);
    __uint(max_entries, 1);
} jiffy_ns SEC(".maps");

// Per-cgroup attribution of the throttle is the config option
// `cgroup_attribution`, off by default. Written into read-only data before
// load, so with it off the verifier removes the per-cgroup path (the task-group
// read, the new-cgroup check and the per-cgroup adds) rather than testing a flag
// on every event.
const volatile __u8 cgroup_attribution = 0;

// dummy instance for skeleton to generate definition
struct cgroup_info _cgroup_info = {};

// ringbuf to pass cgroup info
struct {
    __uint(type, BPF_MAP_TYPE_RINGBUF);
    __uint(key_size, 0);
    __uint(value_size, 0);
    __uint(max_entries, RINGBUF_CAPACITY);
} cgroup_info SEC(".maps");

// holds known cgroup serial numbers to help determine new or changed groups
struct {
    __uint(type, BPF_MAP_TYPE_ARRAY);
    __uint(map_flags, BPF_F_MMAPABLE);
    __type(key, u32);
    __type(value, u64);
    __uint(max_entries, MAX_CGROUPS);
} cgroup_serial_numbers SEC(".maps");

/*
 * per-cgroup counters: throttle sleeps and the time slept, by the cgroup of
 * the task that was throttled
 */

struct {
    __uint(type, BPF_MAP_TYPE_ARRAY);
    __uint(map_flags, BPF_F_MMAPABLE);
    __type(key, u32);
    __type(value, u64);
    __uint(max_entries, MAX_CGROUPS * CGROUP_SHARDS);
} cgroup_throttle_events SEC(".maps");

struct {
    __uint(type, BPF_MAP_TYPE_ARRAY);
    __uint(map_flags, BPF_F_MMAPABLE);
    __type(key, u32);
    __type(value, u64);
    __uint(max_entries, MAX_CGROUPS * CGROUP_SHARDS);
} cgroup_throttled_time SEC(".maps");

static __always_inline u64 tick_ns(void) {
    u32 idx = 0;
    u64* v = bpf_map_lookup_elem(&jiffy_ns, &idx);

    return v ? *v : 0;
}

static __always_inline void counter_add(u32 counter, u64 value) {
    u32 idx = COUNTER_GROUP_WIDTH * bpf_get_smp_processor_id() + counter;

    array_add(&counters, idx, value);
}

static __always_inline void counter_incr(u32 counter) {
    counter_add(counter, 1);
}

// The throttled task's cgroup slot, with the counters zeroed when the slot
// holds a cgroup this program has not seen (a new cgroup, or a new one that
// reuses a destroyed cgroup's id: the serial number tells them apart), or
// MAX_CGROUPS for none. The calling task is current here: balance_dirty_pages
// runs on the thread that dirtied the pages. `btf` is a compile-time constant
// from each program (see current_task_group() in cgroup.h).
static __always_inline u32 cgroup_slot(bool btf) {
    u32 cgroup_id = 0;
    u64 serial_nr = 0;
    struct task_group* tg = current_task_group(btf, &cgroup_id, &serial_nr);

    if (!tg || cgroup_id >= MAX_CGROUPS) {
        return MAX_CGROUPS;
    }

    if (handle_new_cgroup_read(&tg->css, cgroup_id, serial_nr, &cgroup_serial_numbers,
                               &cgroup_info) == 0) {
        // New cgroup detected, zero all counters
        cgroup_zero(&cgroup_throttle_events, cgroup_id);
        cgroup_zero(&cgroup_throttled_time, cgroup_id);
    }

    return cgroup_id;
}

// balance_dirty_pages() returns before this tracepoint while dirty pages are
// under the free-run ceiling (midway between the background and hard
// limits), so every event here is a task that was in the throttle zone.
// `pause` is the sleep about to be imposed on it, in jiffies; zero or
// negative means no sleep this time (negative is the "think time" credit the
// kernel carries between calls, traced as min(pause, 0)).
//
// Only a sleep is attributed to a cgroup: the per-cgroup path runs once per
// throttle event, not once per check.
static int __always_inline handle_balance_dirty_pages(long pause, bool btf) {
    counter_incr(C_THROTTLE_CHECKS);

    if (pause > 0) {
        u64 tick = tick_ns();
        u64 ns = (u64)pause * tick;
        u32 cg = MAX_CGROUPS;

        counter_incr(C_THROTTLE_EVENTS);

        if (cgroup_attribution) {
            cg = cgroup_slot(btf);
            cgroup_incr(&cgroup_throttle_events, cg);
        }

        if (tick == 0) {
            return 0;
        }

        counter_add(C_THROTTLED_TIME, ns);
        histogram_incr(&throttle_latency, HISTOGRAM_POWER, ns);

        if (cgroup_attribution) {
            cgroup_add(&cgroup_throttled_time, cg, ns);
        }
    }

    return 0;
}

// Map the kernel's wb_reason to a counter slot through CO-RE enum
// relocation, so a kernel that renumbers the enum still lands each reason in
// the slot mod.rs labels for it. A reason this program does not know is not
// counted.
//
// Each comparison is guarded by bpf_core_enum_value_exists: when the running
// kernel's enum lacks a value (7.0's enum has no WB_REASON_LAPTOP_TIMER),
// libbpf cannot relocate bpf_core_enum_value and poisons the instruction,
// and the verifier rejects the program unless the guard makes it
// unreachable. That reason's counter then stays at zero. This relies on the
// value load staying inside the exists branch; clang can hoist it out of a
// loop, so do not call reason_slot from one.
#define REASON_IS(reason, value)                                                \
    (bpf_core_enum_value_exists(enum wb_reason, value) &&                      \
     (reason) == bpf_core_enum_value(enum wb_reason, value))

static __always_inline int reason_slot(int reason) {
    if (REASON_IS(reason, WB_REASON_BACKGROUND))
        return 0;
    if (REASON_IS(reason, WB_REASON_VMSCAN))
        return 1;
    if (REASON_IS(reason, WB_REASON_SYNC))
        return 2;
    if (REASON_IS(reason, WB_REASON_PERIODIC))
        return 3;
    if (REASON_IS(reason, WB_REASON_LAPTOP_TIMER))
        return 4;
    if (REASON_IS(reason, WB_REASON_FS_FREE_SPACE))
        return 5;
    if (REASON_IS(reason, WB_REASON_FORKER_THREAD))
        return 6;
    if (REASON_IS(reason, WB_REASON_FOREIGN_FLUSH))
        return 7;
    return -1;
}

// writeback_start fires on the flusher thread once per pass of wb_writeback's
// loop -- a work item covering many inodes makes several passes -- before the
// pass's pages are written.
static int __always_inline handle_writeback_start(struct wb_writeback_work* work) {
    int slot;

    // tp_btf pointer arguments are trusted_ptr_or_null to the verifier and
    // must be null-checked before BPF_CORE_READ's offset arithmetic.
    if (!work) {
        return 0;
    }

    slot = reason_slot(BPF_CORE_READ(work, reason));

    if (slot >= 0 && slot < RUN_REASONS) {
        counter_incr(C_RUNS_BASE + slot);
    }

    return 0;
}

// writeback_pages_written fires once per flusher pass with the pages it wrote.
static int __always_inline handle_writeback_pages_written(long pages) {
    if (pages > 0) {
        counter_add(C_PAGES_WRITTEN, (u64)pages);
    }

    return 0;
}

// tp_btf and raw_tp twins share the handlers above. The balance_dirty_pages
// programs come in two arities; see the header comment.

SEC("tp_btf/balance_dirty_pages")
int BPF_PROG(balance_dirty_pages_12_btf, struct bdi_writeback* wb, unsigned long thresh,
             unsigned long bg_thresh, unsigned long dirty, unsigned long bdi_thresh,
             unsigned long bdi_dirty, unsigned long dirty_ratelimit, unsigned long task_ratelimit,
             unsigned long dirtied, unsigned long period, long pause, unsigned long start_time) {
    return handle_balance_dirty_pages(pause, true);
}

SEC("raw_tp/balance_dirty_pages")
int BPF_PROG(balance_dirty_pages_12_raw, struct bdi_writeback* wb, unsigned long thresh,
             unsigned long bg_thresh, unsigned long dirty, unsigned long bdi_thresh,
             unsigned long bdi_dirty, unsigned long dirty_ratelimit, unsigned long task_ratelimit,
             unsigned long dirtied, unsigned long period, long pause, unsigned long start_time) {
    return handle_balance_dirty_pages(pause, false);
}

SEC("tp_btf/balance_dirty_pages")
int BPF_PROG(balance_dirty_pages_8_btf, struct bdi_writeback* wb, void* dtc,
             unsigned long dirty_ratelimit, unsigned long task_ratelimit, unsigned long dirtied,
             unsigned long period, long pause, unsigned long start_time) {
    return handle_balance_dirty_pages(pause, true);
}

SEC("raw_tp/balance_dirty_pages")
int BPF_PROG(balance_dirty_pages_8_raw, struct bdi_writeback* wb, void* dtc,
             unsigned long dirty_ratelimit, unsigned long task_ratelimit, unsigned long dirtied,
             unsigned long period, long pause, unsigned long start_time) {
    return handle_balance_dirty_pages(pause, false);
}

SEC("tp_btf/writeback_start")
int BPF_PROG(writeback_start_btf, struct bdi_writeback* wb, struct wb_writeback_work* work) {
    return handle_writeback_start(work);
}

SEC("raw_tp/writeback_start")
int BPF_PROG(writeback_start_raw, struct bdi_writeback* wb, struct wb_writeback_work* work) {
    return handle_writeback_start(work);
}

SEC("tp_btf/writeback_pages_written")
int BPF_PROG(writeback_pages_written_btf, long pages) {
    return handle_writeback_pages_written(pages);
}

SEC("raw_tp/writeback_pages_written")
int BPF_PROG(writeback_pages_written_raw, long pages) {
    return handle_writeback_pages_written(pages);
}

char LICENSE[] SEC("license") = "GPL";
