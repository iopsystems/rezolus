# Zeroing per-cgroup counters when a css id is reused

Status: limit documented, read from source, not observed. Opened and closed
2026-12-30. Three designs that would lose fewer counts are described below;
none is built.

## Question

A per-cgroup counter is indexed by the cpu controller's css id, and the
kernel reuses an id after its cgroup is freed. The samplers therefore zero
an id's counters the first time they see a new cgroup under it, recognised by
its `serial_nr`. `handle_new_cgroup_read` (`src/agent/bpf/cgroup.h`) stores
the new serial number, and only then does its caller zero the counters.
Another CPU that reads the new serial number in between counts into slots that
are about to be zeroed. Can the store and the zeroing be ordered, or the
serial number claimed, so that no count is lost, without adding work to the
path where the cgroup is already known?

## Callers

Every caller zeroes after `handle_new_cgroup_read` (or
`handle_new_cgroup_from_css`) returns 0. The zeroing is one
`bpf_map_update_elem` per copy (16 copies per sharded map, `cgroup_zero`) or
one per unsharded slot:

| Sampler | Call site | Zeroes | Updates | Programs reaching it |
|---|---|---|---|---|
| `cpu_usage` | `cpu/linux/usage/mod.bpf.c:505` (`resolve_cgroup`) | `cgroup_user`, `cgroup_system`, `cgroup_exited` (sharded), 8 lifecycle slots | 56 | fentry/kprobe `cpuacct_account_field`, tp_btf/raw_tp `sched_process_exit`, `sched_process_exec` |
| `scheduler` | `scheduler/linux/scheduler/mod.bpf.c:353` (`resolve_cgroup`) | 5 runqueue maps, `cgroup_cpu_migrations` | up to 96 | tp_btf/raw_tp `sched_switch` |
| `syscall` | `syscall/linux/syscall/mod.bpf.c:463` | 20 maps | 320 | tp_btf/raw_tp `sys_enter` |
| `cpu_perf` | `cpu/linux/perf/mod.bpf.c:160` | 2 maps | 32 | tp_btf/raw_tp `sched_switch` |
| `cpu_tlb_flush` | `cpu/linux/tlb_flush/mod.bpf.c:145`, `:209` | 5 maps; 1 on the arm64 kprobe | 80; 16 | tp_btf/raw_tp `tlb_flush`; kprobe `tlb_finish_mmu` |
| `ext4_ops` | `ext4/linux/ops/mod.bpf.c:250` | 8 maps | 128 | tp_btf `ext4_sync_file_exit`, `ext4_unlink_exit`; fexit `ext4_file_write_iter`, `ext4_rename2` |
| `xfs_log` | `xfs/linux/log/mod.bpf.c:221` | 4 maps | 64 | tp_btf `xfs_log_grant_wake`; fexit `xfs_log_force`, `xfs_log_force_seq`, `xfs_log_force_lsn` |
| `memory_pagecache` | `memory/linux/pagecache/mod.bpf.c:289` | 3 maps | 48 | fentry `filemap_read`/`generic_file_buffered_read`; tp_btf `mm_filemap_add_to_page_cache` |
| `cpu_bandwidth` | `cpu/linux/bandwidth/mod.bpf.c:215`, `:266`, `:381` | 3 slots, plus the 2 period counters on the first two | 3–5 | fexit/kprobe `tg_set_bandwidth`/`tg_set_cfs_bandwidth`, fentry/kprobe `throttle_cfs_rq`, fexit/kprobe `sched_cfs_period_timer` |

The serial number is stored at `src/agent/bpf/cgroup.h:168`, after the
ringbuf submit. The known path is the lookup and compare at
`cgroup.h:127`.

Autogroup task groups (`sched_create_group(&root_task_group)` in
`kernel/sched/autogroup.c`, allocated with `__GFP_ZERO` and never given a
css by the cgroup core) have css id 0 and serial number 0. That matches the
serial map's initial value, so they share slot 0 on the known path, are never
announced, and never reach `css_free`.

## Interleavings

A, B, C are runs of programs of one sampler on different CPUs; X is the id.

1. **Store, then zero (the current order).** A stores the new serial number
   and starts zeroing. C reads the new serial number, takes the known path and
   adds to its copy. A's zeroing then reaches that copy. C's add is lost.
2. **Two claimers.** A and B both read the old serial number. A sends the
   cgroup, stores the serial number and zeroes. C counts. B, still on its new
   path, zeroes. C's add is lost. B's window runs from its serial read through
   its ringbuf reservation and name reads to its last zero.
3. **Ringbuf full.** `handle_new_cgroup_read` returns -1 and leaves the old
   serial number. Eight samplers still count, into slots holding the old
   cgroup's counts, and the retry that succeeds zeroes everything counted
   since the first failure, which can span several refreshes. `cpu_bandwidth`
   does not count: `handle_period_timer` returns on a negative result and
   `handle_unthrottle_cfs_rq` returns when the stored serial number is not
   the cgroup's, so those events are skipped rather than counted and erased
   later.
4. **Stale read.** A refresh between A's ringbuf submit and A's last zero reads
   the old cgroup's counts under the new cgroup's labels.
5. **Reuse before a refresh.** Userspace publishes the live sum of each slot's
   copies at every refresh (`CgroupCounters::refresh`,
   `src/agent/bpf/counters.rs:437`, through `publish_cgroup_sums`) and keeps
   no total of its own. What the old cgroup counted after the last refresh is
   still in the slot until the id is reused; if a new cgroup takes the id
   before the next refresh, the zeroing erases it unread. A freed id
   is reused as soon as it is the lowest free one: `css_create`
   (`kernel/cgroup/cgroup.c`) takes it from
   `cgroup_idr_alloc(&ss->css_idr, NULL, 2, 0, ...)`, and `idr_alloc` returns
   the lowest free id.

How long the window of interleavings 1 and 2 lasts depends on preemption:
- With preemption disabled, the window of interleaving 1 is the zeroing
  itself (the update counts above; their time is not measured), and that of
  interleaving 2 also includes B's ringbuf reservation and name reads. Adds from other CPUs land in it,
  and so can adds on the same CPU from an interrupt: `cpu_usage` zeroes from
  `sched_process_exit` and `sched_process_exec`, which run with interrupts
  on, and the tick's `cpuacct_account_field` program can add on that CPU
  in between.
- fentry/fexit runs with only migration disabled from 5.11
  (`__bpf_prog_enter`, `kernel/bpf/trampoline.c`; `migrate_disable` became a
  real function for non-RT kernels in 5.11, `include/linux/preempt.h`).
  tp_btf and raw_tp run that way from 7.0 (`__bpf_trace_run`,
  `kernel/trace/bpf_trace.c:2079` at v7.0), except at `sys_enter` and
  `sys_exit`, whose BPF glue disabled preemption through 7.1 and stopped in
  7.2 (`include/trace/bpf_probe.h:56-63` at v7.1 and v7.2). On a preemptible
  kernel such a run can be preempted inside the window. Other programs of the
  sampler on the same CPU then add and are erased, and the window lasts until
  the run is scheduled again. Runs of the same program on that CPU are
  skipped by the kernel's recursion guard (for fentry/fexit, from 5.12) and
  lost anyway.
- Hooks that hold a runqueue lock (`sched_switch`,
  `throttle_cfs_rq`) and hardirq hooks are not preemptible on any kernel.

## Why no order or claim step fixes it in place

These are the schemes that keep the present layout: one set of slots per id,
zeroed in place the first time a new cgroup is seen.

- **Zero, then store.** Every run that reads the old serial number zeroes.
  A run that read it before the store and zeroes after another run counted
  erases that count (interleaving 2 with the roles swapped).
- **Claim with a compare-and-exchange.** Move the serial number from old to a
  "being zeroed" value, zero, then store the new value. Only the winner zeroes,
  which removes interleaving 2. But a run that reads "being zeroed" must
  either add, and its add is erased if it lands before the winner's zero, or
  skip the add, which loses it. Waiting is not possible in BPF. The known
  path is unchanged (the compare at `cgroup.h:127` still matches only the
  stored serial number). `BPF_CMPXCHG` needs kernel 5.12, so 5.8 to 5.11
  would need a second path. (Whether clang emits it without `-mcpu=v3`
  depends on the clang release; libbpf-cargo compiles with
  `-g -O2 -target bpf`.) The claim could instead be a `BPF_NOEXIST` insert
  into a hash map keyed by (id, serial), at the cost of a map per sampler.
- **Subtract the old value instead of zeroing.** Exact only if the old value
  is read before any run can add for the new cgroup. That means before the
  claim, for every copy of every map: up to 320 values, beyond the 512-byte
  BPF stack. A per-CPU scratch map does not help, since on preemptible
  kernels two runs on one CPU share it.

Every scheme that zeroes the same slots in place on first sight leaves runs
that count during the zeroing either erased or dropped. A claim
(compare-and-exchange or a `BPF_NOEXIST` insert) removes only the duplicate
zeroing of interleaving 2. It does not remove interleaving 1, so it is not
worth the extra map or the 5.12 split by itself.

Enumerating every interleaving of three runs, each adding 1 to one copy that
held the old cgroup's 100, gives a final count of 1, 2 or 3 for both the
present order and zero-then-store.

## The stale read alone

Interleaving 4 can be fixed by itself: reserve the record, store the serial
number, zero, and submit the record last, so userspace learns the new labels
only after the slots are zero. This is not done here. For a later change:
- libbpf's consumer stops at a record whose busy bit is still set
  (`ringbuf_process_ring`, `tools/lib/bpf/ringbuf.c`), so a holder that is
  preempted while zeroing delays every later record of that ringbuf.
- The record pointer has to survive up to 320 helper calls. A ringbuf record
  is `PTR_TO_MEM`, which `is_spillable_regtype` does not accept on 5.8 or
  5.10 (`kernel/bpf/verifier.c`), so it must stay in a callee-saved register;
  whether the compiler keeps it there for every sampler needs a load test on
  5.8.

## Designs that would lose less, not built

### Two banks per id

Keep two sets of counters per id and store `serial << 1 | bank` in the
existing serial map. A run whose css serial number matches the stored word's
takes the stored bank. A run that sees another serial number takes the other
bank, which userspace has already cleared, and stores the new word. Two claimers read the
same old word and compute the same new one, so no compare-and-exchange is
needed, and no run zeroes on the event path. With a full ringbuf the word is
not stored, but every run still derives the same bank from the old word.
Userspace reads and clears the retired bank after the announcement; nothing
adds to it any more, since no run can still hold the freed task group (see
below). The word must be stored before the record is submitted, or userspace
could take the new bank for the retired one.

The same enumeration of three one-add runs always gives 3, also when one of
them fails to announce.

Cost: a shift, a mask and an index offset on the known path (a few ALU
instructions more than today), and twice the counter memory. Open: an id
reused twice before userspace has cleared the retired bank would add to a
bank that still holds counts; userspace would have to mark a bank
clean once it has cleared it, and a run that finds the other bank not clean
would have to fall back to zeroing in place. Interleaving 5 also stays unless
userspace reads the retired bank before clearing it.

### A serial number per CPU

Give each CPU its own slot and its own stored serial number, and let each CPU
zero only its own slot. Lossless only with one slot per CPU and with no two
runs of the sampler nesting on one CPU: with nesting (an interrupt, or a
preempted run on 5.11 or later), the enumeration loses counts again. The
present 16 copies are shared between CPUs; one per CPU at 1024 CPUs is
32 MiB per map instead of 512 KiB. The reader must skip copies whose stored
serial number is stale.

### Zero when the id is released

The cpu controller frees a css in `css_free_rwork_fn`
(`kernel/cgroup/cgroup.c:5754-5757` at v7.4, `4939-4942` at v5.8): it calls
`ss->css_free(css)`, which is `cpu_cgroup_css_free` (`kernel/sched/core.c:9610`
at v7.4, `7267` at v5.8), and only then `cgroup_idr_remove`, which lets the id
be reused. The work is queued with `queue_rcu_work` from `css_release_work_fn`,
so it runs a grace period after release; `cpu_cgroup_css_free` says it
"Relies on the RCU grace period between css_released() and this". Every
non-sleepable BPF run is an RCU reader (`rcu_read_lock` in `__bpf_trace_run`
and `__bpf_prog_enter`; kprobes run with preemption disabled). So when
`cpu_cgroup_css_free` runs:
- no run that read the old task group from a task is still running, and none
  can start;
- no cgroup can yet hold the id.

For the task-based samplers, a program on `cpu_cgroup_css_free` that zeroes
the id's counters therefore races with no add: no sampler carries a cgroup id
from one run to the next (each run resolves it from the live task group).

`cpu_bandwidth` is different. `cpu_cgroup_css_free` is what cancels the
bandwidth timers: `destroy_cfs_bandwidth` runs through `sched_free_group` and
`free_fair_sched_group` at v5.8, and through `sched_unregister_group` and
`unregister_fair_sched_group` at v6.12 and v7.4. The period timer reaches the
task group through its own container (`handle_period_timer` steps back from
`&tg->cfs_bandwidth.period_timer`), not under RCU, so it can run after an
entry hook has zeroed and write the old `throttled_time` back through
`array_set_if_larger`. At v6.12 and v7.4 `destroy_cfs_bandwidth` also flushes
pending unthrottles (`__cfsb_csd_unthrottle`), which reach the `unthrottle_cfs_rq`
probe. The bandwidth zeroing would have to run at exit; on v5.8 the exit
runs after `sched_free_group` has freed the task group, so the id must be
saved at entry.

This design is not lossless either, because of interleaving 5's mechanism:
userspace keeps no total, so what the old cgroup counted after the last
refresh would be erased unread, where today it stays readable until the id is
reused. A job that starts and ends between two refreshes would read 0.
The hook would have to save the counts itself: add the slot's copies into a
second map keyed by id, then zero them, and userspace would publish that map
under the old labels. Userspace cannot do the zeroing, because the id can be
reused as soon as `css_free` returns. An id freed twice between two refreshes
would merge two cgroups' last counts.

With the counts saved in the hook, the first-sight path keeps the serial
number and the ringbuf send, for names, and stops zeroing; interleavings 1 to
4 cannot happen, since the slots are zero before the new cgroup exists. The
known path is unchanged.

Other costs and open points:
- One program per sampler with per-cgroup counters (two for `cpu_bandwidth`),
  run once per freed cpu cgroup.
- The counters of cgroups freed before the agent started are fresh-map zeros.
  The counters of a cgroup freed while the hook was not attached, or while a
  run of it was skipped, are not zeroed. The next cgroup with that id then
  starts from the old cgroup's totals. That is a jump in an absolute value,
  not a lost count. A guard against it would keep the first-sight zeroing for
  ids the free hook has not cleared, which brings back interleavings 1 and 2
  for those ids only.
- `cpu_cgroup_css_free` is static. It has an out-of-line copy because
  `cpu_cgrp_subsys.css_free` points at it, so it appears in kallsyms; whether
  every distribution kernel's BTF lists it for fentry was not checked.
- The loader needs the fentry/kprobe selection the bandwidth sampler already
  does for its hooks (`cpu/linux/bandwidth/mod.rs`).

## Reopening

Reopen this as a build task when a lost first count matters enough to pay for
one of the designs above. The measurement that would size the present loss:
create cgroups at a fixed rate with a known number of events each on several
CPUs (for example, threads running a fixed number of syscalls), and compare
`cgroup_syscall`, summed over `op`, with the known count per cgroup. Do it on a preemptible 7.x
kernel and on 6.12, with ids reused within one refresh and without.
