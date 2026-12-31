# Zeroing per-cgroup counters when a css id is reused

Status: limit documented, read from source, not observed. Opened and closed
2026-12-30. The lossless alternative (zero at `css_free`) is proposed below
and not built.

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
| `cpu_tlb_flush` | `cpu/linux/tlb_flush/mod.bpf.c:141`, `:205` | 5 maps; 1 on the arm64 kprobe | 80; 16 | tp_btf/raw_tp `tlb_flush`; kprobe `tlb_finish_mmu` |
| `ext4` | `ext4/linux/ops/mod.bpf.c:250` | 8 maps | 128 | tp_btf `ext4_sync_file_exit`, `ext4_unlink_exit`; fexit `ext4_file_write_iter`, `ext4_rename2` |
| `xfs` | `xfs/linux/log/mod.bpf.c:221` | 4 maps | 64 | tp_btf `xfs_log_grant_wake`; fexit `xfs_log_force`, `xfs_log_force_seq`, `xfs_log_force_lsn` |
| `pagecache` | `memory/linux/pagecache/mod.bpf.c:289` | 3 maps | 48 | fentry `filemap_read`/`generic_file_buffered_read`; tp_btf `mm_filemap_add_to_page_cache` |
| `cpu_bandwidth` | `cpu/linux/bandwidth/mod.bpf.c:215`, `:266`, `:381` | 3 slots, plus the 2 period counters on the first two | 3–5 | fexit/kprobe `tg_set_bandwidth`/`tg_set_cfs_bandwidth`, fentry/kprobe `throttle_cfs_rq`, fexit/kprobe `sched_cfs_period_timer` |

The serial number is stored at `src/agent/bpf/cgroup.h:187`, after the
ringbuf submit. The known path is the lookup and compare at
`cgroup.h:146`.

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
   serial number. Every caller still counts, into slots holding the old
   cgroup's counts. The retry that succeeds zeroes everything counted since
   the first failure, which can span several refreshes.
4. **Stale read.** A refresh between A's ringbuf submit and A's last zero reads
   the old cgroup's counts under the new cgroup's labels.

How long the window lasts depends on preemption:
- With preemption disabled, the window is the zeroing itself (the update
  counts above; their time is not measured), and only other CPUs add in it.
- fentry/fexit runs with only migration disabled from 5.11
  (`__bpf_prog_enter`, `kernel/bpf/trampoline.c`; `migrate_disable` became a
  real function for non-RT kernels in 5.11, `include/linux/preempt.h`).
  tp_btf and raw_tp run that way from 7.0 (`__bpf_trace_run`,
  `kernel/trace/bpf_trace.c:2079` at v7.0), except at `sys_enter` and
  `sys_exit`, whose BPF glue disabled preemption through 7.1 and stopped in
  7.2 (`include/trace/bpf_probe.h:56-63` at v7.1 and v7.2). On a preemptible
  kernel such a run
  can be preempted inside the window. Other programs of the sampler on the
  same CPU then add and are erased, and the window lasts until the run is
  scheduled again. Runs of the same program on that CPU are skipped by the
  kernel's recursion guard and lost anyway.
- Hooks that hold a runqueue lock (`sched_switch`,
  `throttle_cfs_rq`) and hardirq hooks are not preemptible on any kernel.

## Why no order or claim step fixes it

- **Zero, then store.** Every run that reads the old serial number zeroes.
  A run that read it before the store and zeroes after another run counted
  erases that count (interleaving 2 with the roles swapped).
- **Claim with a compare-and-exchange.** Move the serial number from old to a
  "being zeroed" value, zero, then store the new value. Only the winner zeroes,
  which removes interleaving 2. But a run that reads "being zeroed" must
  either add, and its add is erased if it lands before the winner's zero, or
  skip the add, which loses it. Waiting is not possible in BPF. The known
  path is unchanged (the compare at `cgroup.h:146` still matches only the
  stored serial number). Two more costs: `BPF_CMPXCHG` needs kernel 5.12 and
  `-mcpu=v3`, which the build does not pass (libbpf-cargo compiles with
  `-g -O2 -target bpf`), so 5.8 would need a second path. The claim could
  instead be a `BPF_NOEXIST` insert into a hash map keyed by (id, serial), at
  the cost of a map per sampler.
- **Subtract the old value instead of zeroing.** Exact only if the old value
  is read before any run can add for the new cgroup. That means before the
  claim, for every copy of every map: up to 320 values, beyond the 512-byte
  BPF stack. A per-CPU scratch map does not help, since on preemptible
  kernels two runs on one CPU share it.

Every scheme that zeroes on first sight leaves runs that count during the
zeroing either erased or dropped. A claim (compare-and-exchange or a
`BPF_NOEXIST` insert) removes only the duplicate zeroing of interleaving 2.
It does not remove interleaving 1, so it is not worth the extra map or the
5.12 split by itself.

## The lossless alternative: zero when the id is released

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
- no run that read the old task group is still running, and none can start;
- no cgroup can yet hold the id.

A program on `cpu_cgroup_css_free` (fentry, kprobe fallback) that zeroes the
id's counters therefore races with no add. No sampler carries a cgroup id
from one run to the next (each run resolves it from the live task group), so
nothing adds to a freed id later. The first-sight path keeps the serial
number and the ringbuf send, for names, and stops zeroing. The ringbuf-full
case then loses nothing either, and interleaving 4 cannot happen, since the
slots are zero before the new cgroup exists. The known path is unchanged.

Costs and open points:
- One program per sampler with per-cgroup counters, run once per freed cpu
  cgroup.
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

Reopen this as a build task when a lost first count matters enough to add
nine programs. The measurement that would size the present loss: create
cgroups at a fixed rate with a known number of events each on several CPUs
(for example, threads running a fixed number of syscalls), and compare
`cgroup_syscall_*` with the known count per cgroup. Do it on a preemptible 7.x
kernel and on 6.12.
