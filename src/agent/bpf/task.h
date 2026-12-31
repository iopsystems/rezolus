// SPDX-License-Identifier: GPL-2.0
// Copyright (c) 2024 The Rezolus Authors

#ifndef TASK_H
#define TASK_H

#include <vmlinux.h>
#include <bpf/bpf_helpers.h>
#include <bpf/bpf_core_read.h>
#include "core_fixes.h"

#define TASK_COMM_LEN 16
#define TASK_CGROUP_NAME_LEN 64
#define MAX_PID 4194304
#define TASK_RINGBUF_CAPACITY 262144
// A task_exit record is 24 bytes with its header, so the exit ring is twice
// TASK_RINGBUF_CAPACITY: 21,845 exits per drain.
#define TASK_EXIT_RINGBUF_CAPACITY (2 * TASK_RINGBUF_CAPACITY)

// Task info sent when a task is first observed, and again when it is renamed
struct task_info {
    u32 pid;
    u32 tgid;
    int cgroup_level;
    u8 comm[TASK_COMM_LEN];
    u8 cgroup_name[TASK_CGROUP_NAME_LEN];
    u8 cgroup_pname[TASK_CGROUP_NAME_LEN];
    u8 cgroup_gpname[TASK_CGROUP_NAME_LEN];
    // bpf_ktime_get_ns() when sent. task_info and task_exit travel on
    // separate ringbufs, so userspace orders the two by this.
    u64 ts;
    // task->start_time: the instance these labels describe, as the
    // task_start_times marker records it
    u64 start_time;
};

// Task exit notification
struct task_exit {
    u32 pid;
    // The task's tgid when signal->live read 0 at this exit (every thread of
    // the group has entered do_exit), else 0. Userspace releases every slot
    // labelled with that tgid by a task_info older than this exit.
    u32 dead_tgid;
    // bpf_ktime_get_ns() when sent; see task_info.ts
    u64 ts;
};

/**
 * populate_task_info - Fill in task_info struct from a task_struct
 * @task: The task_struct pointer
 * @info: The task_info struct to populate
 *
 * Populates the task_info with pid, tgid, comm, and cgroup hierarchy.
 */
static __always_inline void populate_task_info(struct task_struct* task, struct task_info* info) {
    info->pid = BPF_CORE_READ(task, pid);
    info->tgid = BPF_CORE_READ(task, tgid);
    info->start_time = BPF_CORE_READ(task, start_time);

    bpf_probe_read_kernel_str(&info->comm, TASK_COMM_LEN, BPF_CORE_READ(task, comm));

    // Read cgroup info if available. A scheduler autogroup's task group has
    // no cgroup (css.cgroup is NULL, css.id 0): cgroup_level is -1, which
    // userspace spells `autogroups`, as the per-cgroup series name slot 0.
    struct task_group* tg = BPF_CORE_READ(task, sched_task_group);
    if (tg) {
        struct cgroup* cgrp = BPF_CORE_READ(tg, css.cgroup);
        if (!cgrp) {
            info->cgroup_level = -1;
            return;
        }

        info->cgroup_level = BPF_CORE_READ(cgrp, level);

        // Read cgroup name
        struct kernfs_node* kn = BPF_CORE_READ(cgrp, kn);
        bpf_probe_read_kernel_str(&info->cgroup_name, TASK_CGROUP_NAME_LEN,
                                  BPF_CORE_READ(kn, name));

        // Read parent cgroup name
        if (info->cgroup_level > 0) {
            struct kernfs_node* parent = get_kernfs_node_parent(kn);
            bpf_probe_read_kernel_str(&info->cgroup_pname, TASK_CGROUP_NAME_LEN,
                                      BPF_CORE_READ(parent, name));

            // Read grandparent cgroup name
            if (info->cgroup_level > 1) {
                struct kernfs_node* grandparent = get_kernfs_node_parent(parent);
                bpf_probe_read_kernel_str(&info->cgroup_gpname, TASK_CGROUP_NAME_LEN,
                                          BPF_CORE_READ(grandparent, name));
            }
        }
    }
}

#endif // TASK_H
