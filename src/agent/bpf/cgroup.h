#ifndef CGROUP_H
#define CGROUP_H

#include <vmlinux.h>
#include <bpf/bpf_helpers.h>
#include <bpf/bpf_core_read.h>
#include "core_fixes.h"

#define CGROUP_NAME_LEN 64
#define MAX_CGROUPS 4096
#define RINGBUF_CAPACITY 262144

// A per-cgroup counter map holds CGROUP_SHARDS copies of the MAX_CGROUPS
// counters, one after another, and each CPU adds to one copy. Each copy is
// 32 KiB, so two copies never share a cache line. Userspace sums the copies.
// The map is declared with MAX_CGROUPS * CGROUP_SHARDS entries. Must match
// crate::agent::CGROUP_SHARDS.
#define CGROUP_SHARDS 16

// Entry `cpu` is 1 + the copy that CPU adds to. The agent writes it before
// load (`cgroup_shard_table()` in src/agent/bpf/mod.rs), giving CPUs that
// share an L3 cache the same copy where it can: a line moving between them
// is cheaper than one moving between L3 caches. An entry left 0 falls back
// to copy cpu % CGROUP_SHARDS. Must match crate::agent::bpf::CGROUP_SHARD_TABLE.
#define CGROUP_SHARD_TABLE 1024
const volatile u8 cgroup_shard_of_cpu[CGROUP_SHARD_TABLE] = {};

// The copy this CPU adds to.
static __always_inline u32 cgroup_copy(void) {
    u32 cpu = bpf_get_smp_processor_id();
    u32 shard = cgroup_shard_of_cpu[cpu & (CGROUP_SHARD_TABLE - 1)];

    return (shard ? shard - 1 : cpu) % CGROUP_SHARDS;
}

// The index of `cgroup_id`'s counter in this CPU's copy.
static __always_inline u32 cgroup_index(u32 cgroup_id) {
    return cgroup_copy() * MAX_CGROUPS + cgroup_id;
}

// An id at or above MAX_CGROUPS would land in another copy, so it is dropped.
static __always_inline void cgroup_add(void* map, u32 cgroup_id, u64 value) {
    if (cgroup_id >= MAX_CGROUPS) {
        return;
    }

    u32 idx = cgroup_index(cgroup_id);
    u64* elem = bpf_map_lookup_elem(map, &idx);

    if (elem) {
        __atomic_fetch_add(elem, value, __ATOMIC_RELAXED);
    }
}

static __always_inline void cgroup_incr(void* map, u32 cgroup_id) {
    cgroup_add(map, cgroup_id, 1);
}

// Zero `cgroup_id`'s counter in every copy, for a new cgroup that reuses the
// id. Called after handle_new_cgroup_read() returns 0, which has already
// stored the new serial number, so this loses counts; see the limit described
// above handle_new_cgroup_read().
static __always_inline void cgroup_zero(void* map, u32 cgroup_id) {
    u64 zero = 0;

    if (cgroup_id >= MAX_CGROUPS) {
        return;
    }

#pragma unroll
    for (u32 shard = 0; shard < CGROUP_SHARDS; shard++) {
        u32 idx = shard * MAX_CGROUPS + cgroup_id;
        bpf_map_update_elem(map, &idx, &zero, BPF_ANY);
    }
}

struct cgroup_info {
    int id;
    int level;
    u8 name[CGROUP_NAME_LEN];
    u8 pname[CGROUP_NAME_LEN];
    u8 gpname[CGROUP_NAME_LEN];
};

/**
 * handle_new_cgroup_read - The new-cgroup check for a caller that has already
 * read the css id and serial number
 * @css: The task group's cgroup_subsys_state, read only for a new cgroup
 * @cgroup_id: css->id
 * @serial_nr: css->serial_nr
 * @cgroup_serial_numbers: Map storing serial numbers for cgroup tracking
 * @cgroup_info_ringbuf: Ringbuf for passing cgroup info to userspace
 *
 * The caller reads the id and serial number once, with task_group_of() or
 * current_task_group(), directly from a BTF pointer where it can, and passes
 * them here, so the common case (a known cgroup) is one array lookup and a
 * compare.
 *
 * On 0 the caller zeroes the id's counters (cgroup_zero()), because a css id
 * is reused after its cgroup is freed and the counters still hold the old
 * cgroup's counts. The serial number is stored here, before that zeroing, so
 * a new cgroup can lose its first counts:
 *  - Another CPU that reads the new serial number counts as for a known
 *    cgroup. If its add lands before the zeroing reaches that slot, the add
 *    is erased.
 *  - Two runs that both read the old serial number both send the cgroup and
 *    both zero. The later zeroing erases whatever other runs counted after
 *    the earlier run stored the serial number.
 *  - While the ringbuf is full, this returns -1 and callers still count into
 *    slots holding the old cgroup's counts. The retry that succeeds erases
 *    everything counted since the first failure.
 *  - A refresh between the store and the zeroing reads the old cgroup's
 *    counts under the new cgroup's labels.
 * The zeroing window is one bpf_map_update_elem() per copy of each counter:
 * 5 to 320 helper calls, depending on the sampler. Without preemption,
 * only adds from other CPUs can land in it. A preemptible run (fentry/fexit
 * since 5.11 on a preemptible kernel; tp_btf and raw_tp from 7.0, at
 * sys_enter and sys_exit from 7.2) can be preempted inside the window. Other programs on the same CPU can then add
 * and be erased, and the window lasts until the run is scheduled again.
 *
 * No order of the store and the zeroing, and no claim on the serial number,
 * removes the loss: every run that counts during the zeroing either has its
 * add erased or has to drop it. Zeroing before the id can be reused, from
 * the cpu controller's css_free, would remove it; see
 * docs/journal/2026-12-30-cgroup-id-reuse-zeroing.md.
 *
 * Returns:
 *  - 0 on success (a new cgroup, sent to userspace)
 *  - 1 if not a new cgroup (serial number matches)
 *  - -1 on error (invalid cgroup_id, lookup failure, or ringbuf full; the
 *    serial number is left unchanged so the next event retries)
 */
static __always_inline int handle_new_cgroup_read(struct cgroup_subsys_state* css, u32 cgroup_id,
                                                  u64 serial_nr, void* cgroup_serial_numbers,
                                                  void* cgroup_info_ringbuf) {
    if (cgroup_id >= MAX_CGROUPS) {
        return -1;
    }

    u64* elem = bpf_map_lookup_elem(cgroup_serial_numbers, &cgroup_id);

    if (!elem) {
        return -1;
    }

    if (*elem == serial_nr) {
        return 1;
    }

    struct cgroup_info* cginfo =
        bpf_ringbuf_reserve(cgroup_info_ringbuf, sizeof(struct cgroup_info), 0);
    if (!cginfo) {
        // The ringbuf is full. Leave the serial number unchanged so the next
        // event for this cgroup retries the send; updating it here would
        // permanently suppress the cgroup's name and hierarchy in userspace.
        return -1;
    }

    __builtin_memset(cginfo, 0, sizeof(struct cgroup_info));
    cginfo->id = cgroup_id;
    cginfo->level = BPF_CORE_READ(css, cgroup, level);

    if (cginfo->level == 0) {
        cginfo->name[0] = '/';
        cginfo->name[1] = '\0';
    } else {
        bpf_probe_read_kernel_str(&cginfo->name, CGROUP_NAME_LEN,
                                  BPF_CORE_READ(css, cgroup, kn, name));
    }

    if (cginfo->level > 0) {
        struct kernfs_node* kn = BPF_CORE_READ(css, cgroup, kn);
        struct kernfs_node* parent = get_kernfs_node_parent(kn);
        bpf_probe_read_kernel_str(&cginfo->pname, CGROUP_NAME_LEN, BPF_CORE_READ(parent, name));
    }

    if (cginfo->level > 1) {
        struct kernfs_node* kn = BPF_CORE_READ(css, cgroup, kn);
        struct kernfs_node* parent = get_kernfs_node_parent(kn);
        struct kernfs_node* grandparent = get_kernfs_node_parent(parent);
        bpf_probe_read_kernel_str(&cginfo->gpname, CGROUP_NAME_LEN,
                                  BPF_CORE_READ(grandparent, name));
    }

    bpf_ringbuf_submit(cginfo, 0);

    bpf_map_update_elem(cgroup_serial_numbers, &cgroup_id, &serial_nr, BPF_ANY);

    return 0;
}

/**
 * task_group_of - A task's CPU-controller task group, with its css id and
 * serial number
 * @task: the task. With @btf it must be a BTF-typed pointer: a tp_btf or
 *        fentry argument, or bpf_get_current_task_btf()
 * @btf: a compile-time constant; true in a BTF-typed program
 * @cgroup_id: out, css->id
 * @serial_nr: out, css->serial_nr
 *
 * Returns the task group, or NULL when the task has none.
 *
 * With @btf the three fields are plain loads from a BTF pointer, which the
 * verifier turns into inline guarded loads rather than helper calls.
 * Otherwise the task group is read once and the two fields from it: three
 * bpf_probe_read_kernel() calls, where reading each field from the task costs
 * two.
 */
static __always_inline struct task_group* task_group_of(struct task_struct* task, bool btf,
                                                        u32* cgroup_id, u64* serial_nr) {
    struct task_group* tg;

    if (btf) {
        tg = task->sched_task_group;
        if (!tg) {
            return NULL;
        }
        *cgroup_id = tg->css.id;
        *serial_nr = tg->css.serial_nr;
    } else {
        tg = BPF_CORE_READ(task, sched_task_group);
        if (!tg) {
            return NULL;
        }
        *cgroup_id = BPF_CORE_READ(tg, css.id);
        *serial_nr = BPF_CORE_READ(tg, css.serial_nr);
    }

    return tg;
}

/**
 * current_task_group - task_group_of() for the current task
 * @btf: true in a BTF-typed program (tp_btf, fentry); a compile-time constant
 *
 * The current task is a BTF pointer only through bpf_get_current_task_btf()
 * (5.11), which is checked at load. On an older kernel a BTF-typed program
 * falls back to the bpf_probe_read_kernel() path.
 */
static __always_inline struct task_group* current_task_group(bool btf, u32* cgroup_id,
                                                             u64* serial_nr) {
    if (btf && bpf_core_enum_value_exists(enum bpf_func_id, BPF_FUNC_get_current_task_btf)) {
        return task_group_of(bpf_get_current_task_btf(), true, cgroup_id, serial_nr);
    }

    return task_group_of((struct task_struct*)bpf_get_current_task(), false, cgroup_id,
                         serial_nr);
}

/**
 * handle_new_cgroup_from_css - Process a new cgroup from css and update tracking maps
 * @css: The cgroup_subsys_state pointer to extract cgroup info from
 * @cgroup_serial_numbers: Map storing serial numbers for cgroup tracking
 * @cgroup_info_ringbuf: Ringbuf for passing cgroup info to userspace
 *
 * For a caller that holds a css rather than a task: reads the id and serial
 * number from it and hands them to handle_new_cgroup_read().
 *
 * Returns:
 *  - 0 on success
 *  - 1 if not a new cgroup (serial number matches)
 *  - -1 on error (invalid cgroup_id, lookup failure, or ringbuf full —
 *    the serial number is left unchanged so the next event retries)
 */
static __always_inline int handle_new_cgroup_from_css(struct cgroup_subsys_state* css,
                                                      void* cgroup_serial_numbers,
                                                      void* cgroup_info_ringbuf) {
    int cgroup_id = BPF_CORE_READ(css, id);
    u64 serial_nr = BPF_CORE_READ(css, serial_nr);

    if (cgroup_id < 0) {
        return -1;
    }

    return handle_new_cgroup_read(css, cgroup_id, serial_nr, cgroup_serial_numbers,
                                  cgroup_info_ringbuf);
}

#endif // CGROUP_H
