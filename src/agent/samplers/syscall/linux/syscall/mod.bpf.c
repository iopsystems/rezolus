// SPDX-License-Identifier: GPL-2.0
// Copyright (c) 2020 Anton Protopopov
// Copyright (c) 2023 The Rezolus Authors
//
// Based on syscount(8) from BCC by Sasha Goldshtein

// NOTICE: this file is based off `syscount.bpf.c` from the BCC project
// <https://github.com/iovisor/bcc/> and has been modified for use within
// Rezolus.

// One program per syscall hook for the `syscall` sampler: `sys_enter` counts
// the syscall (and attributes it to a cgroup) and stamps its start, and
// `sys_exit` turns the stamp into a latency and counts a failed call by its
// error class. Each part is switched by read-only data written before load,
// so the verifier removes a part that is off when the program loads, and only
// the reads of the switches stay. Before this the counts and the latencies
// were two samplers with a program each on `sys_enter`, and each program on a
// hook pays its own dispatch (docs/journal/2026-10-03-one-program-per-hook.md).

#include <vmlinux.h>
#include "../../../agent/bpf/btf_read.h"
#include "../../../agent/bpf/cgroup.h"
#include "../../../agent/bpf/helpers.h"
#include <bpf/bpf_helpers.h>
#include <bpf/bpf_tracing.h>
#include <bpf/bpf_core_read.h>
#include "errors.h"

#define COUNTER_GROUP_WIDTH 24
// The op classes: the counters in use in a bank of `counters`.
#define OP_CLASSES 21
// A bank of `syscall_errors`: OP_CLASSES runs of SYSCALL_ERROR_CLASSES
// counters (147), rounded up to whole cachelines (152).
#define ERRORS_GROUP_WIDTH 152
#define HISTOGRAM_BUCKETS HISTOGRAM_BUCKETS_POW_3
#define HISTOGRAM_POWER 3
#define MAX_CPUS 1024
#define MAX_SYSCALL_ID 1024
#define MAX_PID 4194304

// Per-cgroup attribution is the config option `cgroup_attribution`, on by
// default for this sampler. Written into read-only data before load, so with
// it off the verifier removes the per-cgroup path (the task-group read, the
// new-cgroup check and the per-cgroup adds) rather than testing a flag on
// every event.
const volatile __u8 cgroup_attribution = 0;

// The sampler's parts, the config options `counts` and `latency` (both on by
// default) and `errors` (off by default). With `latency` and `errors` both off
// the `sys_exit` programs are not loaded.
const volatile __u8 counts = 0;
const volatile __u8 latency = 0;
const volatile __u8 errors = 0;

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

// counters for syscalls
// 0 - other
// 1..20 - grouped syscalls defined in userspace in the `syscall_lut` map
// 21..COUNTER_GROUP_WIDTH - padding: a bank is a whole number of cachelines
//                           (21 counters round up to 24), matching the
//                           userspace `Counters` layout in bpf/counters.rs
struct {
    __uint(type, BPF_MAP_TYPE_ARRAY);
    __uint(map_flags, BPF_F_MMAPABLE);
    __type(key, u32);
    __type(value, u64);
    __uint(max_entries, MAX_CPUS* COUNTER_GROUP_WIDTH);
} counters SEC(".maps");

// provides a lookup table from syscall id to a counter index offset
struct {
    __uint(type, BPF_MAP_TYPE_ARRAY);
    __uint(map_flags, BPF_F_MMAPABLE);
    __type(key, u32);
    __type(value, u64);
    __uint(max_entries, MAX_SYSCALL_ID);
} syscall_lut SEC(".maps");

/*
 * errors: failed calls by op and error class, one bank per CPU. Counter
 * `op * SYSCALL_ERROR_CLASSES + class` of CPU `cpu`'s bank is at
 * `cpu * ERRORS_GROUP_WIDTH` plus that; userspace sums the banks (the
 * `Counters` layout in bpf/counters.rs).
 */

struct {
    __uint(type, BPF_MAP_TYPE_ARRAY);
    __uint(map_flags, BPF_F_MMAPABLE);
    __type(key, u32);
    __type(value, u64);
    __uint(max_entries, MAX_CPUS* ERRORS_GROUP_WIDTH);
} syscall_errors SEC(".maps");

/*
 * latency: the start stamp per thread, at pid_slot(tid), and one histogram
 * per syscall family
 */

struct {
    __uint(type, BPF_MAP_TYPE_ARRAY);
    __uint(map_flags, BPF_F_MMAPABLE);
    __uint(max_entries, MAX_PID);
    __type(key, u32);
    __type(value, u64);
} start SEC(".maps");

// tracks the latency distribution of all other syscalls
struct {
    __uint(type, BPF_MAP_TYPE_ARRAY);
    __uint(map_flags, BPF_F_MMAPABLE);
    __type(key, u32);
    __type(value, u64);
    __uint(max_entries, HISTOGRAM_BUCKETS * HISTOGRAM_SLICES);
} other_latency SEC(".maps");

struct {
    __uint(type, BPF_MAP_TYPE_ARRAY);
    __uint(map_flags, BPF_F_MMAPABLE);
    __type(key, u32);
    __type(value, u64);
    __uint(max_entries, HISTOGRAM_BUCKETS * HISTOGRAM_SLICES);
} read_latency SEC(".maps");

struct {
    __uint(type, BPF_MAP_TYPE_ARRAY);
    __uint(map_flags, BPF_F_MMAPABLE);
    __type(key, u32);
    __type(value, u64);
    __uint(max_entries, HISTOGRAM_BUCKETS * HISTOGRAM_SLICES);
} write_latency SEC(".maps");

struct {
    __uint(type, BPF_MAP_TYPE_ARRAY);
    __uint(map_flags, BPF_F_MMAPABLE);
    __type(key, u32);
    __type(value, u64);
    __uint(max_entries, HISTOGRAM_BUCKETS * HISTOGRAM_SLICES);
} poll_latency SEC(".maps");

struct {
    __uint(type, BPF_MAP_TYPE_ARRAY);
    __uint(map_flags, BPF_F_MMAPABLE);
    __type(key, u32);
    __type(value, u64);
    __uint(max_entries, HISTOGRAM_BUCKETS * HISTOGRAM_SLICES);
} lock_latency SEC(".maps");

struct {
    __uint(type, BPF_MAP_TYPE_ARRAY);
    __uint(map_flags, BPF_F_MMAPABLE);
    __type(key, u32);
    __type(value, u64);
    __uint(max_entries, HISTOGRAM_BUCKETS * HISTOGRAM_SLICES);
} time_latency SEC(".maps");

struct {
    __uint(type, BPF_MAP_TYPE_ARRAY);
    __uint(map_flags, BPF_F_MMAPABLE);
    __type(key, u32);
    __type(value, u64);
    __uint(max_entries, HISTOGRAM_BUCKETS * HISTOGRAM_SLICES);
} sleep_latency SEC(".maps");

struct {
    __uint(type, BPF_MAP_TYPE_ARRAY);
    __uint(map_flags, BPF_F_MMAPABLE);
    __type(key, u32);
    __type(value, u64);
    __uint(max_entries, HISTOGRAM_BUCKETS * HISTOGRAM_SLICES);
} socket_latency SEC(".maps");

struct {
    __uint(type, BPF_MAP_TYPE_ARRAY);
    __uint(map_flags, BPF_F_MMAPABLE);
    __type(key, u32);
    __type(value, u64);
    __uint(max_entries, HISTOGRAM_BUCKETS * HISTOGRAM_SLICES);
} yield_latency SEC(".maps");

struct {
    __uint(type, BPF_MAP_TYPE_ARRAY);
    __uint(map_flags, BPF_F_MMAPABLE);
    __type(key, u32);
    __type(value, u64);
    __uint(max_entries, HISTOGRAM_BUCKETS * HISTOGRAM_SLICES);
} filesystem_latency SEC(".maps");

struct {
    __uint(type, BPF_MAP_TYPE_ARRAY);
    __uint(map_flags, BPF_F_MMAPABLE);
    __type(key, u32);
    __type(value, u64);
    __uint(max_entries, HISTOGRAM_BUCKETS * HISTOGRAM_SLICES);
} memory_latency SEC(".maps");

struct {
    __uint(type, BPF_MAP_TYPE_ARRAY);
    __uint(map_flags, BPF_F_MMAPABLE);
    __type(key, u32);
    __type(value, u64);
    __uint(max_entries, HISTOGRAM_BUCKETS * HISTOGRAM_SLICES);
} process_latency SEC(".maps");

struct {
    __uint(type, BPF_MAP_TYPE_ARRAY);
    __uint(map_flags, BPF_F_MMAPABLE);
    __type(key, u32);
    __type(value, u64);
    __uint(max_entries, HISTOGRAM_BUCKETS * HISTOGRAM_SLICES);
} query_latency SEC(".maps");

struct {
    __uint(type, BPF_MAP_TYPE_ARRAY);
    __uint(map_flags, BPF_F_MMAPABLE);
    __type(key, u32);
    __type(value, u64);
    __uint(max_entries, HISTOGRAM_BUCKETS * HISTOGRAM_SLICES);
} ipc_latency SEC(".maps");

struct {
    __uint(type, BPF_MAP_TYPE_ARRAY);
    __uint(map_flags, BPF_F_MMAPABLE);
    __type(key, u32);
    __type(value, u64);
    __uint(max_entries, HISTOGRAM_BUCKETS * HISTOGRAM_SLICES);
} timer_latency SEC(".maps");

struct {
    __uint(type, BPF_MAP_TYPE_ARRAY);
    __uint(map_flags, BPF_F_MMAPABLE);
    __type(key, u32);
    __type(value, u64);
    __uint(max_entries, HISTOGRAM_BUCKETS * HISTOGRAM_SLICES);
} event_latency SEC(".maps");

struct {
    __uint(type, BPF_MAP_TYPE_ARRAY);
    __uint(map_flags, BPF_F_MMAPABLE);
    __type(key, u32);
    __type(value, u64);
    __uint(max_entries, HISTOGRAM_BUCKETS * HISTOGRAM_SLICES);
} sync_latency SEC(".maps");

struct {
    __uint(type, BPF_MAP_TYPE_ARRAY);
    __uint(map_flags, BPF_F_MMAPABLE);
    __type(key, u32);
    __type(value, u64);
    __uint(max_entries, HISTOGRAM_BUCKETS * HISTOGRAM_SLICES);
} transfer_latency SEC(".maps");

struct {
    __uint(type, BPF_MAP_TYPE_ARRAY);
    __uint(map_flags, BPF_F_MMAPABLE);
    __type(key, u32);
    __type(value, u64);
    __uint(max_entries, HISTOGRAM_BUCKETS * HISTOGRAM_SLICES);
} exec_latency SEC(".maps");

struct {
    __uint(type, BPF_MAP_TYPE_ARRAY);
    __uint(map_flags, BPF_F_MMAPABLE);
    __type(key, u32);
    __type(value, u64);
    __uint(max_entries, HISTOGRAM_BUCKETS * HISTOGRAM_SLICES);
} clone_latency SEC(".maps");

struct {
    __uint(type, BPF_MAP_TYPE_ARRAY);
    __uint(map_flags, BPF_F_MMAPABLE);
    __type(key, u32);
    __type(value, u64);
    __uint(max_entries, HISTOGRAM_BUCKETS * HISTOGRAM_SLICES);
} metadata_latency SEC(".maps");

/*
 * per-cgroup counters
 */

struct {
    __uint(type, BPF_MAP_TYPE_ARRAY);
    __uint(map_flags, BPF_F_MMAPABLE);
    __type(key, u32);
    __type(value, u64);
    __uint(max_entries, MAX_CGROUPS * CGROUP_SHARDS);
} cgroup_syscall_other SEC(".maps");

struct {
    __uint(type, BPF_MAP_TYPE_ARRAY);
    __uint(map_flags, BPF_F_MMAPABLE);
    __type(key, u32);
    __type(value, u64);
    __uint(max_entries, MAX_CGROUPS * CGROUP_SHARDS);
} cgroup_syscall_read SEC(".maps");

struct {
    __uint(type, BPF_MAP_TYPE_ARRAY);
    __uint(map_flags, BPF_F_MMAPABLE);
    __type(key, u32);
    __type(value, u64);
    __uint(max_entries, MAX_CGROUPS * CGROUP_SHARDS);
} cgroup_syscall_write SEC(".maps");

struct {
    __uint(type, BPF_MAP_TYPE_ARRAY);
    __uint(map_flags, BPF_F_MMAPABLE);
    __type(key, u32);
    __type(value, u64);
    __uint(max_entries, MAX_CGROUPS * CGROUP_SHARDS);
} cgroup_syscall_poll SEC(".maps");

struct {
    __uint(type, BPF_MAP_TYPE_ARRAY);
    __uint(map_flags, BPF_F_MMAPABLE);
    __type(key, u32);
    __type(value, u64);
    __uint(max_entries, MAX_CGROUPS * CGROUP_SHARDS);
} cgroup_syscall_lock SEC(".maps");

struct {
    __uint(type, BPF_MAP_TYPE_ARRAY);
    __uint(map_flags, BPF_F_MMAPABLE);
    __type(key, u32);
    __type(value, u64);
    __uint(max_entries, MAX_CGROUPS * CGROUP_SHARDS);
} cgroup_syscall_time SEC(".maps");

struct {
    __uint(type, BPF_MAP_TYPE_ARRAY);
    __uint(map_flags, BPF_F_MMAPABLE);
    __type(key, u32);
    __type(value, u64);
    __uint(max_entries, MAX_CGROUPS * CGROUP_SHARDS);
} cgroup_syscall_sleep SEC(".maps");

struct {
    __uint(type, BPF_MAP_TYPE_ARRAY);
    __uint(map_flags, BPF_F_MMAPABLE);
    __type(key, u32);
    __type(value, u64);
    __uint(max_entries, MAX_CGROUPS * CGROUP_SHARDS);
} cgroup_syscall_socket SEC(".maps");

struct {
    __uint(type, BPF_MAP_TYPE_ARRAY);
    __uint(map_flags, BPF_F_MMAPABLE);
    __type(key, u32);
    __type(value, u64);
    __uint(max_entries, MAX_CGROUPS * CGROUP_SHARDS);
} cgroup_syscall_yield SEC(".maps");

struct {
    __uint(type, BPF_MAP_TYPE_ARRAY);
    __uint(map_flags, BPF_F_MMAPABLE);
    __type(key, u32);
    __type(value, u64);
    __uint(max_entries, MAX_CGROUPS * CGROUP_SHARDS);
} cgroup_syscall_filesystem SEC(".maps");

struct {
    __uint(type, BPF_MAP_TYPE_ARRAY);
    __uint(map_flags, BPF_F_MMAPABLE);
    __type(key, u32);
    __type(value, u64);
    __uint(max_entries, MAX_CGROUPS * CGROUP_SHARDS);
} cgroup_syscall_memory SEC(".maps");

struct {
    __uint(type, BPF_MAP_TYPE_ARRAY);
    __uint(map_flags, BPF_F_MMAPABLE);
    __type(key, u32);
    __type(value, u64);
    __uint(max_entries, MAX_CGROUPS * CGROUP_SHARDS);
} cgroup_syscall_process SEC(".maps");

struct {
    __uint(type, BPF_MAP_TYPE_ARRAY);
    __uint(map_flags, BPF_F_MMAPABLE);
    __type(key, u32);
    __type(value, u64);
    __uint(max_entries, MAX_CGROUPS * CGROUP_SHARDS);
} cgroup_syscall_query SEC(".maps");

struct {
    __uint(type, BPF_MAP_TYPE_ARRAY);
    __uint(map_flags, BPF_F_MMAPABLE);
    __type(key, u32);
    __type(value, u64);
    __uint(max_entries, MAX_CGROUPS * CGROUP_SHARDS);
} cgroup_syscall_ipc SEC(".maps");

struct {
    __uint(type, BPF_MAP_TYPE_ARRAY);
    __uint(map_flags, BPF_F_MMAPABLE);
    __type(key, u32);
    __type(value, u64);
    __uint(max_entries, MAX_CGROUPS * CGROUP_SHARDS);
} cgroup_syscall_timer SEC(".maps");

struct {
    __uint(type, BPF_MAP_TYPE_ARRAY);
    __uint(map_flags, BPF_F_MMAPABLE);
    __type(key, u32);
    __type(value, u64);
    __uint(max_entries, MAX_CGROUPS * CGROUP_SHARDS);
} cgroup_syscall_event SEC(".maps");

struct {
    __uint(type, BPF_MAP_TYPE_ARRAY);
    __uint(map_flags, BPF_F_MMAPABLE);
    __type(key, u32);
    __type(value, u64);
    __uint(max_entries, MAX_CGROUPS * CGROUP_SHARDS);
} cgroup_syscall_sync SEC(".maps");

struct {
    __uint(type, BPF_MAP_TYPE_ARRAY);
    __uint(map_flags, BPF_F_MMAPABLE);
    __type(key, u32);
    __type(value, u64);
    __uint(max_entries, MAX_CGROUPS * CGROUP_SHARDS);
} cgroup_syscall_transfer SEC(".maps");

struct {
    __uint(type, BPF_MAP_TYPE_ARRAY);
    __uint(map_flags, BPF_F_MMAPABLE);
    __type(key, u32);
    __type(value, u64);
    __uint(max_entries, MAX_CGROUPS * CGROUP_SHARDS);
} cgroup_syscall_exec SEC(".maps");

struct {
    __uint(type, BPF_MAP_TYPE_ARRAY);
    __uint(map_flags, BPF_F_MMAPABLE);
    __type(key, u32);
    __type(value, u64);
    __uint(max_entries, MAX_CGROUPS * CGROUP_SHARDS);
} cgroup_syscall_clone SEC(".maps");

struct {
    __uint(type, BPF_MAP_TYPE_ARRAY);
    __uint(map_flags, BPF_F_MMAPABLE);
    __type(key, u32);
    __type(value, u64);
    __uint(max_entries, MAX_CGROUPS * CGROUP_SHARDS);
} cgroup_syscall_metadata SEC(".maps");

/*
 * per-cgroup failed calls, by error class only (summed over the ops): the
 * `op` times class breakdown per cgroup would be 147 maps of 512 KiB
 */

struct {
    __uint(type, BPF_MAP_TYPE_ARRAY);
    __uint(map_flags, BPF_F_MMAPABLE);
    __type(key, u32);
    __type(value, u64);
    __uint(max_entries, MAX_CGROUPS * CGROUP_SHARDS);
} cgroup_syscall_errors_other SEC(".maps");

struct {
    __uint(type, BPF_MAP_TYPE_ARRAY);
    __uint(map_flags, BPF_F_MMAPABLE);
    __type(key, u32);
    __type(value, u64);
    __uint(max_entries, MAX_CGROUPS * CGROUP_SHARDS);
} cgroup_syscall_errors_would_block SEC(".maps");

struct {
    __uint(type, BPF_MAP_TYPE_ARRAY);
    __uint(map_flags, BPF_F_MMAPABLE);
    __type(key, u32);
    __type(value, u64);
    __uint(max_entries, MAX_CGROUPS * CGROUP_SHARDS);
} cgroup_syscall_errors_interrupted SEC(".maps");

struct {
    __uint(type, BPF_MAP_TYPE_ARRAY);
    __uint(map_flags, BPF_F_MMAPABLE);
    __type(key, u32);
    __type(value, u64);
    __uint(max_entries, MAX_CGROUPS * CGROUP_SHARDS);
} cgroup_syscall_errors_resource SEC(".maps");

struct {
    __uint(type, BPF_MAP_TYPE_ARRAY);
    __uint(map_flags, BPF_F_MMAPABLE);
    __type(key, u32);
    __type(value, u64);
    __uint(max_entries, MAX_CGROUPS * CGROUP_SHARDS);
} cgroup_syscall_errors_permission SEC(".maps");

struct {
    __uint(type, BPF_MAP_TYPE_ARRAY);
    __uint(map_flags, BPF_F_MMAPABLE);
    __type(key, u32);
    __type(value, u64);
    __uint(max_entries, MAX_CGROUPS * CGROUP_SHARDS);
} cgroup_syscall_errors_not_found SEC(".maps");

struct {
    __uint(type, BPF_MAP_TYPE_ARRAY);
    __uint(map_flags, BPF_F_MMAPABLE);
    __type(key, u32);
    __type(value, u64);
    __uint(max_entries, MAX_CGROUPS * CGROUP_SHARDS);
} cgroup_syscall_errors_connection SEC(".maps");

// A new cgroup reuses the slot of one that is gone: zero the slot in every
// per-cgroup map of the parts that are on. Both programs check for a new
// cgroup, sys_exit only on a failed call when `errors` is on: a task moved to
// another cgroup while it was in a call can reach sys_exit in the new cgroup
// first.
static __always_inline void zero_cgroup_slot(u32 cgroup_id) {
    if (counts) {
        cgroup_zero(&cgroup_syscall_other, cgroup_id);
        cgroup_zero(&cgroup_syscall_read, cgroup_id);
        cgroup_zero(&cgroup_syscall_write, cgroup_id);
        cgroup_zero(&cgroup_syscall_poll, cgroup_id);
        cgroup_zero(&cgroup_syscall_lock, cgroup_id);
        cgroup_zero(&cgroup_syscall_time, cgroup_id);
        cgroup_zero(&cgroup_syscall_sleep, cgroup_id);
        cgroup_zero(&cgroup_syscall_socket, cgroup_id);
        cgroup_zero(&cgroup_syscall_yield, cgroup_id);
        cgroup_zero(&cgroup_syscall_filesystem, cgroup_id);
        cgroup_zero(&cgroup_syscall_memory, cgroup_id);
        cgroup_zero(&cgroup_syscall_process, cgroup_id);
        cgroup_zero(&cgroup_syscall_query, cgroup_id);
        cgroup_zero(&cgroup_syscall_ipc, cgroup_id);
        cgroup_zero(&cgroup_syscall_timer, cgroup_id);
        cgroup_zero(&cgroup_syscall_event, cgroup_id);
        cgroup_zero(&cgroup_syscall_sync, cgroup_id);
        cgroup_zero(&cgroup_syscall_transfer, cgroup_id);
        cgroup_zero(&cgroup_syscall_exec, cgroup_id);
        cgroup_zero(&cgroup_syscall_clone, cgroup_id);
        cgroup_zero(&cgroup_syscall_metadata, cgroup_id);
    }

    if (errors) {
        cgroup_zero(&cgroup_syscall_errors_other, cgroup_id);
        cgroup_zero(&cgroup_syscall_errors_would_block, cgroup_id);
        cgroup_zero(&cgroup_syscall_errors_interrupted, cgroup_id);
        cgroup_zero(&cgroup_syscall_errors_resource, cgroup_id);
        cgroup_zero(&cgroup_syscall_errors_permission, cgroup_id);
        cgroup_zero(&cgroup_syscall_errors_not_found, cgroup_id);
        cgroup_zero(&cgroup_syscall_errors_connection, cgroup_id);
    }
}

// `btf` is a compile-time constant from each program below: the tp_btf
// program reads the task group through a BTF task pointer, the raw_tp one
// through bpf_probe_read_kernel() (see current_task_group() in cgroup.h).
static __always_inline void count_syscall(long id, bool btf) {
    u32 offset, idx, group = 0;

    if (id < 0) {
        return;
    }

    u32 syscall_id = id;
    offset = COUNTER_GROUP_WIDTH * bpf_get_smp_processor_id();

    // for some syscalls, we track counts by "family" of syscall. check the
    // lookup table and increment the appropriate counter
    idx = 0;
    if (syscall_id < MAX_SYSCALL_ID) {
        u32* counter_offset = bpf_map_lookup_elem(&syscall_lut, &syscall_id);

        if (counter_offset && *counter_offset && *counter_offset < COUNTER_GROUP_WIDTH) {
            group = (u32)*counter_offset;
        }
    }

    idx = offset + group;
    array_incr(&counters, idx);

    if (!cgroup_attribution) {
        return;
    }

    u32 cgroup_id = 0;
    u64 serial_nr = 0;
    struct task_group* tg = current_task_group(btf, &cgroup_id, &serial_nr);
    if (tg) {
        if (cgroup_id < MAX_CGROUPS) {
            int ret = handle_new_cgroup_read(&tg->css, cgroup_id, serial_nr, &cgroup_serial_numbers,
                                             &cgroup_info);

            if (ret == 0) {
                zero_cgroup_slot(cgroup_id);
            }

            switch (group) {
            case 1:
                cgroup_incr(&cgroup_syscall_read, cgroup_id);
                break;
            case 2:
                cgroup_incr(&cgroup_syscall_write, cgroup_id);
                break;
            case 3:
                cgroup_incr(&cgroup_syscall_poll, cgroup_id);
                break;
            case 4:
                cgroup_incr(&cgroup_syscall_lock, cgroup_id);
                break;
            case 5:
                cgroup_incr(&cgroup_syscall_time, cgroup_id);
                break;
            case 6:
                cgroup_incr(&cgroup_syscall_sleep, cgroup_id);
                break;
            case 7:
                cgroup_incr(&cgroup_syscall_socket, cgroup_id);
                break;
            case 8:
                cgroup_incr(&cgroup_syscall_yield, cgroup_id);
                break;
            case 9:
                cgroup_incr(&cgroup_syscall_filesystem, cgroup_id);
                break;
            case 10:
                cgroup_incr(&cgroup_syscall_memory, cgroup_id);
                break;
            case 11:
                cgroup_incr(&cgroup_syscall_process, cgroup_id);
                break;
            case 12:
                cgroup_incr(&cgroup_syscall_query, cgroup_id);
                break;
            case 13:
                cgroup_incr(&cgroup_syscall_ipc, cgroup_id);
                break;
            case 14:
                cgroup_incr(&cgroup_syscall_timer, cgroup_id);
                break;
            case 15:
                cgroup_incr(&cgroup_syscall_event, cgroup_id);
                break;
            case 16:
                cgroup_incr(&cgroup_syscall_sync, cgroup_id);
                break;
            case 17:
                cgroup_incr(&cgroup_syscall_transfer, cgroup_id);
                break;
            case 18:
                cgroup_incr(&cgroup_syscall_exec, cgroup_id);
                break;
            case 19:
                cgroup_incr(&cgroup_syscall_clone, cgroup_id);
                break;
            case 20:
                cgroup_incr(&cgroup_syscall_metadata, cgroup_id);
                break;
            default:
                cgroup_incr(&cgroup_syscall_other, cgroup_id);
                break;
            }
        }
    }

    return;
}

// The start stamp is taken after the counts, as near the syscall as the
// program gets, so that the latency does not include the counting (and the
// cgroup path) done on the way in.
static __always_inline int account_sys_enter(long id, bool btf) {
    if (counts) {
        count_syscall(id, btf);
    }

    if (latency) {
        u32 slot = pid_slot(bpf_get_current_pid_tgid());
        u64 ts = bpf_ktime_get_ns();
        bpf_map_update_elem(&start, &slot, &ts, 0);
    }

    return 0;
}

// The syscall number at exit, read from the registers as the kernel's
// syscall_get_nr() does and as the classic sys_exit tracepoint reported it.
// `btf` is a compile-time constant: true in the tp_btf program, whose `regs` is
// a BTF pointer (see BTF_READ in btf_read.h).
static __always_inline long exit_syscall_nr(struct pt_regs* regs, bool btf) {
#if defined(__TARGET_ARCH_x86)
    // x86's syscall_get_nr() returns orig_ax as an int
    return (long)(int)BTF_READ(btf, regs, orig_ax);
#elif defined(__TARGET_ARCH_arm64)
    return (long)BTF_READ(btf, regs, syscallno);
#else
#error "syscall_latency: unsupported architecture"
#endif
}

// The class of the calls that create a task: `clone`, `clone3`, `fork` and
// `vfork` (syscall_lut()).
#define CLONE_GROUP 19

// The op class of a syscall: its group in `syscall_lut`, 0 (other) for one
// the table leaves out.
static __always_inline u32 syscall_op(u32 syscall_id) {
    u32 group = 0;

    if (syscall_id < MAX_SYSCALL_ID) {
        u32* counter_offset = bpf_map_lookup_elem(&syscall_lut, &syscall_id);

        if (counter_offset && *counter_offset && *counter_offset < OP_CLASSES) {
            group = (u32)*counter_offset;
        }
    }

    return group;
}

// Count a failed call of class `class` (syscall_error_class(), not
// SYSCALL_NOT_AN_ERROR) by op, and with `cgroup_attribution` by class in the
// calling task's cgroup. The op is looked up here as well as in the latency
// path; the second lookup is paid only by a failed call with both parts on.
static __always_inline void count_syscall_error(u32 syscall_id, int class, bool btf) {
    if (class < 0 || class >= SYSCALL_ERROR_CLASSES) {
        return;
    }

    u32 op = syscall_op(syscall_id);
    u32 idx = ERRORS_GROUP_WIDTH * bpf_get_smp_processor_id() + op * SYSCALL_ERROR_CLASSES +
              (u32)class;
    array_incr(&syscall_errors, idx);

    if (!cgroup_attribution) {
        return;
    }

    u32 cgroup_id = 0;
    u64 serial_nr = 0;
    struct task_group* tg = current_task_group(btf, &cgroup_id, &serial_nr);
    if (!tg || cgroup_id >= MAX_CGROUPS) {
        return;
    }

    if (handle_new_cgroup_read(&tg->css, cgroup_id, serial_nr, &cgroup_serial_numbers,
                               &cgroup_info) == 0) {
        zero_cgroup_slot(cgroup_id);
    }

    switch (class) {
    case SYSCALL_ERROR_WOULD_BLOCK:
        cgroup_incr(&cgroup_syscall_errors_would_block, cgroup_id);
        break;
    case SYSCALL_ERROR_INTERRUPTED:
        cgroup_incr(&cgroup_syscall_errors_interrupted, cgroup_id);
        break;
    case SYSCALL_ERROR_RESOURCE:
        cgroup_incr(&cgroup_syscall_errors_resource, cgroup_id);
        break;
    case SYSCALL_ERROR_PERMISSION:
        cgroup_incr(&cgroup_syscall_errors_permission, cgroup_id);
        break;
    case SYSCALL_ERROR_NOT_FOUND:
        cgroup_incr(&cgroup_syscall_errors_not_found, cgroup_id);
        break;
    case SYSCALL_ERROR_CONNECTION:
        cgroup_incr(&cgroup_syscall_errors_connection, cgroup_id);
        break;
    default:
        cgroup_incr(&cgroup_syscall_errors_other, cgroup_id);
        break;
    }
}

// The latency of the call that is returning, from the stamp sys_enter took.
// `ret` is the call's return value.
static __always_inline void record_latency(u32 syscall_id, long ret) {
    u64 id = bpf_get_current_pid_tgid();
    u64 *start_ts, lat = 0;
    u32 slot = pid_slot(id), group = 0;

    start_ts = bpf_map_lookup_elem(&start, &slot);

    // possible we missed the start
    if (!start_ts || *start_ts == 0) {
        return;
    }

    lat = bpf_ktime_get_ns() - *start_ts;

    *start_ts = 0;

    // increment latency histogram for the syscall family
    if (syscall_id < MAX_SYSCALL_ID) {
        u32* counter_offset = bpf_map_lookup_elem(&syscall_lut, &syscall_id);

        if (counter_offset && *counter_offset && *counter_offset < COUNTER_GROUP_WIDTH) {
            group = (u32)*counter_offset;
        }
    }

    // A new task's first exit is its return from the call that created it,
    // with 0, where the caller gets the new task's id or an error. (Except for
    // `clone3`, a 32-bit program's call with one of these numbers is a
    // different call and can return 0; its latency is left out too.) The new
    // task never entered that call, so the stamp in its slot is not its own:
    // it is the entry of a call that the slot's previous holder never
    // returned from (an `exit` or `exit_group`, or the `execve` of a thread
    // whose id the exec gave up), and would be recorded as a latency of any
    // length. It was cleared above, so the task's next call is timed. Only
    // x86_64 traces this return: arm64's ret_from_fork returns to user mode
    // without the syscall exit work that fires sys_exit.
    if (group == CLONE_GROUP && ret == 0) {
        return;
    }

    switch (group) {
    case 1:
        histogram_incr(&read_latency, HISTOGRAM_POWER, lat);
        break;
    case 2:
        histogram_incr(&write_latency, HISTOGRAM_POWER, lat);
        break;
    case 3:
        histogram_incr(&poll_latency, HISTOGRAM_POWER, lat);
        break;
    case 4:
        histogram_incr(&lock_latency, HISTOGRAM_POWER, lat);
        break;
    case 5:
        histogram_incr(&time_latency, HISTOGRAM_POWER, lat);
        break;
    case 6:
        histogram_incr(&sleep_latency, HISTOGRAM_POWER, lat);
        break;
    case 7:
        histogram_incr(&socket_latency, HISTOGRAM_POWER, lat);
        break;
    case 8:
        histogram_incr(&yield_latency, HISTOGRAM_POWER, lat);
        break;
    case 9:
        histogram_incr(&filesystem_latency, HISTOGRAM_POWER, lat);
        break;
    case 10:
        histogram_incr(&memory_latency, HISTOGRAM_POWER, lat);
        break;
    case 11:
        histogram_incr(&process_latency, HISTOGRAM_POWER, lat);
        break;
    case 12:
        histogram_incr(&query_latency, HISTOGRAM_POWER, lat);
        break;
    case 13:
        histogram_incr(&ipc_latency, HISTOGRAM_POWER, lat);
        break;
    case 14:
        histogram_incr(&timer_latency, HISTOGRAM_POWER, lat);
        break;
    case 15:
        histogram_incr(&event_latency, HISTOGRAM_POWER, lat);
        break;
    case 16:
        histogram_incr(&sync_latency, HISTOGRAM_POWER, lat);
        break;
    case 17:
        histogram_incr(&transfer_latency, HISTOGRAM_POWER, lat);
        break;
    case 18:
        histogram_incr(&exec_latency, HISTOGRAM_POWER, lat);
        break;
    case 19:
        histogram_incr(&clone_latency, HISTOGRAM_POWER, lat);
        break;
    case 20:
        histogram_incr(&metadata_latency, HISTOGRAM_POWER, lat);
        break;
    default:
        histogram_incr(&other_latency, HISTOGRAM_POWER, lat);
        break;
    }
}

// `ret` is the call's return value, sys_exit's second argument. The latency
// is taken first, so that it does not include counting an error. With
// `errors` on and `latency` off, a call that did not fail returns after the
// range check, before the syscall number is read.
static __always_inline int account_sys_exit(struct pt_regs* regs, long ret, bool btf) {
    if (!latency && !errors) {
        return 0;
    }

    if (!latency && syscall_error_class(ret) == SYSCALL_NOT_AN_ERROR) {
        return 0;
    }

    // A tracer skips a call by setting its number to -1; such a call is left
    // out of both parts. `rt_sigreturn` also sets the number to -1, so the
    // `-EINTR` it restores from the signal frame is not counted a second time.
    // (A call a seccomp filter fails keeps its number and is counted with the
    // filter's errno.)
    long nr = exit_syscall_nr(regs, btf);
    if (nr < 0) {
        return 0;
    }

    u32 syscall_id = nr;

    if (latency) {
        record_latency(syscall_id, ret);
    }

    if (errors) {
        int class = syscall_error_class(ret);

        if (class != SYSCALL_NOT_AN_ERROR) {
            count_syscall_error(syscall_id, class, btf);
        }
    }

    return 0;
}

// sys_enter's arguments are (struct pt_regs *regs, long id). A raw
// tracepoint program is handed them as they are; the classic tracepoint this
// replaces had the kernel copy the syscall number and all six arguments into a
// trace record before the program ran.
SEC("tp_btf/sys_enter")
int sys_enter_btf(u64* ctx) {
    return account_sys_enter((long)ctx[1], true);
}

SEC("raw_tp/sys_enter")
int sys_enter_raw(u64* ctx) {
    return account_sys_enter((long)ctx[1], false);
}

SEC("tp_btf/sys_exit")
int sys_exit_btf(u64* ctx) {
    return account_sys_exit((struct pt_regs*)ctx[0], (long)ctx[1], true);
}

SEC("raw_tp/sys_exit")
int sys_exit_raw(u64* ctx) {
    return account_sys_exit((struct pt_regs*)ctx[0], (long)ctx[1], false);
}

char LICENSE[] SEC("license") = "GPL";
