# Rezolus Metrics Documentation

Rezolus is a Linux performance telemetry agent that provides detailed insights
into system behavior through efficient, low-overhead instrumentation.

This guide walks you through all the available metrics, organized by category.

## Per-cgroup and per-task series

The `cgroup_*` series of the BPF samplers come from a path in each sampler's
hook that reads the task's cgroup, checks whether the cgroup is new, and adds
to a per-cgroup counter. That path is a share of the sampler's cost: in most
of these samplers it runs on every event the hook sees, and in
`memory_writeback` only when a writer is made to sleep. The config option
`cgroup_attribution` removes it. With `cgroup_attribution = false` in a
sampler's section (or in `[defaults]`, which reaches every sampler that has
the option), the path is folded out of the loaded program, the `cgroup_*`
series are absent, and the host-level series are unchanged.

| Sampler | `cgroup_attribution` default | Series it controls |
|---|---|---|
| `cpu_usage` | on | `cgroup_cpu_usage`, `cgroup_cpu_usage_exited_tasks`, `cgroup_process_exec`, `cgroup_process_exit` |
| `cpu_perf` | on | `cgroup_cpu_cycles`, `cgroup_cpu_instructions` (off also drops the `sched_switch` program) |
| `cpu_tlb_flush` | on | `cgroup_cpu_tlb_flush` |
| `scheduler` | on | `cgroup_scheduler_runqueue_wait`, `cgroup_scheduler_offcpu`, `cgroup_scheduler_uninterruptible_wait`, `cgroup_scheduler_context_switch`, `cgroup_cpu_migrations` |
| `syscall` | on | `cgroup_syscall` |
| `ext4_ops` | off | `cgroup_ext4_ops`, `cgroup_ext4_op_time` |
| `xfs_log` | off | `cgroup_xfs_log_waits`, `cgroup_xfs_log_wait_time` |
| `memory_pagecache` | off | `cgroup_pagecache_*` |
| `memory_writeback` | off | `cgroup_writeback_throttle_events`, `cgroup_writeback_throttled_time` |

`cpu_bandwidth` has no option: all of its series but
`cpu_throttle_duration` are per cgroup.

What the path costs, per run of each hook, measured with
`kernel.bpf_stats_enabled` under `perf bench sched pipe`, `perf bench syscall
basic` and a multi-threaded mmap/munmap loop, on bare metal (AMD EPYC 4564P,
Zen 4, Debian 13, 6.12) and in a 56-vCPU KVM guest (Zen 2 host):

| Sampler, hook | Bare metal on | Bare metal off | Guest on | Guest off |
|---|---|---|---|---|
| `syscall_counts`, `sys_enter` (before #1392) | 176–188 ns | 39–42 ns | 250–291 ns | 62–75 ns |
| `cpu_tlb_flush`, `tlb_flush` | 180–197 ns | 36–39 ns | 293–352 ns | 72–76 ns |
| `scheduler_runqueue`, `sched_switch` | 491–575 ns | 213–256 ns | 629–775 ns | 240–349 ns |
| `cpu_usage`, `cpuacct_account_field` | 502–599 ns | 285–351 ns | 416–776 ns | 238–518 ns |
| `cpu_migrations`, `sched_switch` | 77–98 ns | 77–90 ns | 106–126 ns | 107–132 ns |
| `ext4_ops`, fsync and write end hooks | | | 531–537 ns | 266–271 ns |

`cpu_migrations`'s cgroup path runs only on a migration, so it costs nothing
per switch. On bare metal, before #1392, `perf bench syscall basic` ran at
715 K ops/s with the five samplers' cgroup paths off, the same as without
these samplers (711 K), and at 564–582 K with them on.

Since #1392, `syscall_counts` (now part of `syscall`) reads the task group once, as direct loads from
a BTF task pointer, from a `tp_btf` program, and the other samplers in the
table do the same since #1397. The table above is the cost
before either. Measured on the same bare-metal host with `syscall_counts`
alone enabled, the two builds run in alternation, under
`perf bench sched pipe` and `perf bench syscall basic`:

| `syscall_counts`, `sys_enter` | On | Off |
|---|---|---|
| before #1392 | 140–151 ns | 31–33 ns |
| since #1392 | 33–39 ns | 24–27 ns |

For the other samplers, with all of them enabled and each sampler's programs
averaged together (`rezolus_bpf_run_time` over `rezolus_bpf_run_count`), two
passes each:

| Sampler | Before | After |
|---|---|---|
| `scheduler_runqueue` | 280–328 ns | 137–139 ns |
| `cpu_tlb_flush` | 146–162 ns | 37–45 ns |
| `ext4_ops` | 208–217 ns | 148–156 ns |
| `memory_pagecache` | 207–271 ns | 155–187 ns |

`cpu_migrations` and `cpu_usage` did not change outside noise. The first
reaches its cgroup path only on a migration; the second's average includes
its softirq programs, which have no cgroup path.

A task is attributed to its CPU controller's task group. A service whose
cgroup has no CPU controller of its own is counted under the nearest
ancestor that has one, usually its slice.

A task whose CPU controller task group is the root one runs in its session's
scheduler autogroup instead, on a kernel built with `CONFIG_SCHED_AUTOGROUP`
while `kernel.sched_autogroup_enabled` is 1 (the default, unless booted with
`noautogroup`). The root task group is that of a task in the root cgroup,
or, on cgroup v2, in a cgroup none of whose ancestors enables the `cpu`
controller for its children; on cgroup v1, of a task in the root of the
`cpu` hierarchy, or of every task when that hierarchy is not mounted. A task
inherits its parent's autogroup, and each `setsid()` makes a new one; the
initial autogroup (kernel threads, and tasks none of whose ancestors called
`setsid()`) is the root task group, `/`. An autogroup's task group has no
cgroup, and every autogroup on the host has css id 0, so their counts share
one series, `name="autogroups"`. It is present from the agent's start, at 0
on a host with no autogroups. It is not a cgroup path (those start with
`/`), so no cgroup can have it. It cannot tell one session from another: to
split it, read `task_cpu_usage` (with `task_attribution` on) or
`process_cpu_usage` (with `process_attribution` on), whose `cgroup` label is
`autogroups` for such a task. That label describes the task when the agent
first saw it or it was last renamed: a task first seen under `/` that then
calls `setsid()` keeps `cgroup="/"` until it is renamed.
`cpu_bandwidth` has no `autogroups` series: an autogroup has no quota.

`task_attribution` and `process_attribution` are the per-task and
per-process counterparts, for `cpu_usage` only, off by default
(`process_attribution` follows `task_attribution` unless set): see
[cpu_usage](#cpu_usage).

### Kubernetes pods and containers

On a Kubernetes node every pod has a cgroup and every container a cgroup
below it, and the per-cgroup series above (and `cgroup_cpuset_cpus` and the
`memory_cgroup` series) also carry the pod's and the container's names. The
cgroup path gives the ids, in both of the kubelet's layouts: the systemd
cgroup driver's
(`/kubepods.slice/kubepods-burstable.slice/kubepods-burstable-pod<uid>.slice/cri-containerd-<id>.scope`,
with `crio-` for CRI-O and `docker-` for cri-dockerd), and the cgroupfs
driver's (`/kubepods/burstable/pod<uid>/<id>`), including crun's `container`
child of a CRI-O scope. The names come from the
kubelet's log directories, which it keeps for every runtime:
`/var/log/containers/<pod>_<namespace>_<container>-<container id>.log` and
`/var/log/pods/<namespace>_<pod>_<pod uid>/`. No runtime socket and no
API credentials are needed.

| label | on | value |
|---|---|---|
| `qos` | pod and container cgroups | `guaranteed`, `burstable` or `besteffort`, from the cgroup's place in the tree |
| `pod_uid` | pod and container cgroups | the pod's UID as the API spells it (`-` separated; a static pod's is 32 hex digits, and its mirror pod in the API has another) |
| `container_id` | container cgroups | the runtime's 64-digit container id |
| `namespace`, `pod` | pod and container cgroups, once the pod's log directory exists | the pod's namespace and name |
| `container` | container cgroups, once the container's log link exists | the container's name |

The BPF samplers see the last three components of a cgroup's path, each cut
to 63 bytes, which leaves 48 of a containerd id's 64 digits. Until a
container's log link exists its `container_id` is the part of the id the
path holds; once it does, it is the full id from the link.

The kubelet links a container's log after the container's cgroup exists, so
a new container is labelled with its ids first and with its names within
about a second, when the link appears. The labels change then, and the
cgroup's series before and after are two series (two `__uid__`s; two label
sets for `memory_cgroup`, which has no `__uid__`), the first a second or so
long. A pod's sandbox (pause) container has a cgroup and no
log: its series carry the pod's names and its `container_id`, and no
`container`. A cgroup's names are never taken back: when the kubelet
removes a deleted pod's logs, its series keep the names they had. A pod deleted and created again under the same name has a new
UID and new container ids, so its series are new series; select by `pod` and
`container` to follow a workload across recreations. The per-task and per-process
series of `cpu_usage` keep their `cgroup` label as it is.

The log directories are read only when a cgroup's names are missing, and
only when a directory's mtime has moved (or moved within a second of the
last read); the mtimes are checked at most once a second. On a k3s node (c7i.xlarge, Debian 13) running seven pods, a read took 44 to 1229 us (p50 72 us, 13 reads in
three minutes, all around pods being created and deleted); in between, with a
sandbox pending, each BPF refresh makes one lock attempt and the mtime check
makes two `stat` calls a second. A kubelet whose `podLogsDir` (Kubernetes 1.29+) points
elsewhere, or a runtime that does not use the kubelet's log layout, leaves
the names out and the ids in. Naming those containers would need the CRI API
over the runtime's socket, which Rezolus does not read.

Running as a DaemonSet, the agent needs the host's cgroup tree and log
directories at the same paths, read-only: hostPath mounts of
`/sys/fs/cgroup`, `/var/log/pods` and `/var/log/containers`. The links in
`/var/log/containers` point into `/var/log/pods`, but only their names are
read, so the targets need not resolve. Run with `hostPID: true` and the
capabilities the BPF samplers need, as on the host.

## Table of Contents

- [Per-cgroup and per-task series](#per-cgroup-and-per-task-series)
  - [Kubernetes pods and containers](#kubernetes-pods-and-containers)
- [Block I/O](#block-io)
  - [blockio](#blockio)
- [Clock](#clock)
  - [clock_sync](#clock_sync)
- [CPU](#cpu)
  - [cpu_bandwidth](#cpu_bandwidth)
  - [cpu_cores](#cpu_cores)
  - [cpu_frequency](#cpu_frequency)
  - [cpu_l3](#cpu_l3)
  - [cpu_perf](#cpu_perf)
  - [cpu_power](#cpu_power)
  - [cpu_tlb_flush](#cpu_tlb_flush)
  - [cpu_usage](#cpu_usage)
- [Drive](#drive)
  - [drivehealth](#drivehealth)
- [ext4](#ext4)
  - [ext4_alloc](#ext4_alloc)
  - [ext4_journal](#ext4_journal)
  - [ext4_ops](#ext4_ops)
- [Filesystem](#filesystem)
  - [filesystem](#filesystem-1)
- [XFS](#xfs)
  - [xfs_stats](#xfs_stats)
  - [xfs_log](#xfs_log)
- [GPU](#gpu)
  - [gpu_nvidia](#gpu_nvidia)
  - [gpu_intel_pmu](#gpu_intel_pmu)
  - [gpu_amd_sysfs](#gpu_amd_sysfs)
  - [gpu_apple](#gpu_apple)
- [Memory](#memory)
  - [memory_cgroup](#memory_cgroup)
  - [memory_edac](#memory_edac)
  - [memory_meminfo](#memory_meminfo)
  - [memory_pagecache](#memory_pagecache)
  - [memory_slabinfo](#memory_slabinfo)
  - [memory_vmstat](#memory_vmstat)
  - [memory_writeback](#memory_writeback)
- [Network](#network)
  - [network_efa](#network_efa)
  - [network_ethtool](#network_ethtool)
  - [network_interfaces](#network_interfaces)
  - [network_traffic](#network_traffic)
- [Scheduler](#scheduler)
  - [scheduler](#scheduler-1)
- [Hardware Sensors](#hardware-sensors)
  - [thermal_pressure](#thermal_pressure)
- [Syscall](#syscall)
  - [syscall](#syscall-1)
- [TCP](#tcp)
  - [Network namespace scope](#network-namespace-scope)
  - [tcp_connect_latency](#tcp_connect_latency)
  - [tcp_mib](#tcp_mib)
  - [tcp_packet_latency](#tcp_packet_latency)
  - [tcp_receive](#tcp_receive)
  - [tcp_retransmit](#tcp_retransmit)
  - [tcp_traffic](#tcp_traffic)
- [Rezolus](#rezolus)
  - [rezolus_rusage](#rezolus_rusage)
  - [BPF program statistics](#bpf-program-statistics)

## Block I/O

Samplers for measuring how disk and storage devices are performing.

### blockio

This sampler traces block I/O request completion and requeue, with one
program on each. It replaced the `blockio_requests` and `blockio_latency`
samplers, which each had a program on `block_rq_complete` (see
docs/journal/2026-10-03-one-program-per-hook.md); a config that still names
them is read as `[samplers.blockio]`, with a warning. Its two parts are the
options `requests` and `latency`, both on by default.

The latency part measures the distribution of each phase of a request's life:

| Metric | Description | Metadata |
|--------|-------------|----------|
| `blockio_device_latency` | Distribution of block IO device service latency in nanoseconds, from the moment the device began servicing the request until it completed. Recordings made before this metric was renamed carry the same measurement as `blockio_latency` | `op={read,write,flush,discard}` |
| `blockio_queue_latency` | Distribution of time requests spent queued before the device began servicing them, in nanoseconds. This is the component that grows under saturation, where device latency alone stays flat. A request that goes straight to the driver has no queue phase and records no sample, so on such a device the histogram is present but empty | `op={read,write,flush,discard}` |
| `blockio_total_latency` | Distribution of end-to-end latency in nanoseconds, from the request entering the queue until it completed — queue and device together. Measured directly rather than summed, because two histograms cannot be added | `op={read,write,flush,discard}` |

The requests part counts requests and bytes by request type and records the
size distribution. These metrics help monitor I/O throughput and understand
the characteristics of disk access patterns. This information is useful for
storage system tuning, application optimization, and capacity planning.

| Metric | Description | Metadata |
|--------|-------------|----------|
| `blockio_size` | Distribution of blockio operation sizes | `op={read,write,flush,discard}` |
| `blockio_operations` | The number of completed operations for block devices | `op={read,write,flush,discard}` |
| `blockio_bytes` | The number of bytes transferred for block devices | `op={read,write,flush,discard}` |
| `blockio_errors` | Terminal block IO failures, by the request's `blk_status_t`: `io` is `BLK_STS_IOERR` or `BLK_STS_MEDIUM`; `timeout` `BLK_STS_TIMEOUT`; `nospc` `BLK_STS_NOSPC`; `target` `BLK_STS_TARGET` or a reservation conflict (`BLK_STS_NEXUS`, named `BLK_STS_RESV_CONFLICT` from Linux 6.5); `protection` `BLK_STS_PROTECTION`; `unsupported` `BLK_STS_NOTSUPP`; `other` every other status, including `BLK_STS_INVAL`. From Linux 5.8 to 5.15 the tracepoint reports the status's errno (`-EIO`, `-EBADE`, ...), which lands in the same class, except `BLK_STS_ZONE_RESOURCE`, a status drivers return at dispatch | `op={read,write,flush,discard}`, `error={io,timeout,nospc,target,protection,unsupported,other}` |

On macOS there is no request trace. The sampler reads each
`IOBlockStorageDriver`'s cumulative statistics from the I/O registry (the
counters `iostat` reads), unprivileged, and sums them over every driver,
disk images included. It publishes `blockio_operations` and `blockio_bytes`
for reads and writes, and the macOS-only counters below. Nothing writes the
latency histograms, `blockio_size`, `blockio_errors` or `blockio_requeues`
there; the histograms appear with no value. Setting `requests = false` turns
the macOS sampler off; `latency` has no effect.

| Metric | Description | Metadata |
|--------|-------------|----------|
| `blockio_retries` | Retries the storage driver performed | `op={read,write}` |
| `blockio_service_time` | Nanoseconds the driver reports spending on IO ("Total Time") | `op={read,write}` |
| `blockio_driver_errors` | Errors the driver reports, unclassified; `IOBlockStorageDriver.h` does not say whether a request that succeeded on retry is counted | `op={read,write}` |

## Clock

### clock_sync

Linux only. Whether the kernel considers the system clock synchronized, and
the error bounds it holds, from one read-only `adjtimex` call (`modes = 0`)
every `interval` (10 s by default; the gauges keep the last reading in
between, dated by the group's acquisition window). The call needs no
privilege. Where a seccomp filter or sandbox refuses it at startup (`EPERM`,
`EACCES`, `ENOSYS`) the sampler reports itself unsupported and records
nothing; a later failure keeps the last reading and marks the sampler
degraded (`adjtimex_failed`) until a call succeeds.

| Metric | Description | Metadata |
|--------|-------------|----------|
| `clock_synchronized` | 1 when `adjtimex` did not return `TIME_ERROR` and `STA_UNSYNC` is clear, else 0 | |
| `clock_maximum_error` | The kernel's maximum error (`maxerror`) | `unit=nanoseconds` |
| `clock_estimated_error` | The time daemon's estimated error (`esterror`) | `unit=nanoseconds` |

The kernel returns `TIME_ERROR` whenever `STA_UNSYNC` or `STA_CLOCKERR` is set,
or a requested PPS discipline has failed (`is_error_status` in
`kernel/time/ntp.c`). Between the second boundary at which a leap second is
due and the timer tick that applies it, the kernel can replace that result
with `TIME_OOP` or `TIME_WAIT`, so `STA_UNSYNC` is checked as well.

`maxerror` and `esterror` are microseconds in the kernel, whatever `STA_NANO`
says, and are recorded in nanoseconds. Both are 16 s (`NTP_PHASE_LIMIT`) at
boot. The kernel sets both back to 16 s, and sets `STA_UNSYNC`, whenever the
clock is stepped (`settimeofday`, `clock_settime`, `ADJ_SETOFFSET`), the
clocksource changes, or a resume from suspend takes the sleep time from the
RTC (`timekeeping_inject_sleeptime64` in `kernel/time/timekeeping.c`). They
stay there until the time daemon writes new values. The kernel adds 500 µs to
`maxerror` every second; when it passes 16 s the kernel holds it there and
sets `STA_UNSYNC`. Apart from those resets, `esterror` is what the daemon last
wrote.

What these do not cover:

- The error in a recording's timestamps. The agent reads the system clock
  once, when it starts, and stamps every row with that reading plus elapsed
  monotonic time. If the clock is stepped after the agent starts, these
  gauges describe the corrected clock while the recording's timestamps keep
  the original error until the agent restarts. Each row also records the
  system clock's reading beside its timestamp, and `rezolus recording
  metadata` prints the latest difference between them on its `clock` line
  (`latest offset`), where such a step shows. A recording still being
  written shows no offset there until its first segment is sealed.
  `rezolus mcp describe-recording` reads the unsealed rows' offsets too, and
  prints a Clock section when any reaches 100 ms.
- The kernel knows only what the time daemon tells it. `maxerror` is what the
  daemon last wrote plus 500 µs for each second since, so it is no better than
  the daemon's estimate. systemd-timesyncd writes 0 to both fields at each
  update, so with it `clock_maximum_error` shows only the time since the last
  update, and a `clock_estimated_error` of 0 is not an estimate.
- 16 s, the ceiling, means "unknown", not "within 16 s". On a host where no
  daemon has written since boot or since the last clock step, the clock can
  be off by any amount and `maxerror` still reads 16 s. A daemon that reports
  itself unsynchronized also writes 16 s to both fields (chrony does, in
  `REF_SetUnsynchronised`), so 16 s in `esterror` means the daemon has no
  estimate.
- A daemon that has stopped. `clock_synchronized` stays 1 until `maxerror`
  passes 16 s, up to 8.9 hours after the daemon's last update. Before that,
  the only sign is a `clock_maximum_error` that keeps rising by 500 µs per
  second without dropping back, which shows that the daemon has not updated
  the clock, not why. A running daemon also lets it rise between updates, and
  for longer when it cannot reach a server or ignores a reply.
  systemd-timesyncd polls at most every 2048 s by default (about 1 s of
  growth) and does not write the fields for a reply it rejects as a spike.
- chrony on Linux leaves `STA_UNSYNC` set unless `rtcsync` is configured
  (clearing it would let the kernel copy the time to the RTC), while it still
  writes a small `maxerror`. On such a host `clock_synchronized` reads 0 and
  `clock_maximum_error` is the better guide. systemd-timesyncd also leaves
  `STA_UNSYNC` set when the RTC is kept in local time. `timedatectl` reports
  synchronized when `maxerror` is below 16 s, so it can disagree with
  `clock_synchronized`.
- The clock's current offset is not recorded. The `offset` field is the phase
  adjustment the kernel's PLL has yet to apply, not the clock's distance from
  true time, and a daemon that steers by frequency leaves it at 0.
- Which time daemon runs, whether it uses `rtcsync`, and any PPS source are
  not recorded.

## CPU

Metrics related to CPU performance and usage. These metrics provide insight for
understanding CPU utilization and identifying performance issues.

### cpu_bandwidth

Instruments CPU bandwidth quotas and throttling in container environments
(cgroups).

| Metric | Description | Metadata |
|--------|-------------|----------|
| `cgroup_cpu_bandwidth_period_duration` | The duration of the CFS bandwidth period in nanoseconds | `name`: the name of the cgroup |
| `cgroup_cpu_bandwidth_quota` | The CPU bandwidth quota assigned to the cgroup in nanoseconds | `name`: the name of the cgroup |
| `cgroup_cpu_throttled_time` | Time the cgroup's per-CPU runqueues spent throttled by the CPU bandwidth controller, from throttle to unthrottle, summed over CPUs, in nanoseconds | `name`: the name of the cgroup |
| `cgroup_cpu_throttled` | The number of throttles of the cgroup's per-CPU runqueues, each counted when it ends | `name`: the name of the cgroup |
| `cgroup_cpu_bandwidth_periods` | The number of CFS bandwidth periods the cgroup's quota timer ran, as `cpu.stat` `nr_periods`; read from the period timer, so it advances every period while the cgroup has a quota and runnable tasks | `name`: the name of the cgroup |
| `cgroup_cpu_bandwidth_throttled_periods` | The number of those periods in which the cgroup was throttled, as `cpu.stat` `nr_throttled` | `name`: the name of the cgroup |
| `cgroup_cpu_bandwidth_throttled_time` | The kernel's throttled time for the cgroup, as `cpu.stat` `throttled_usec`, in nanoseconds | `name`: the name of the cgroup |
| `cpu_throttle_duration` | Distribution of the durations of CPU bandwidth throttles, host-wide: one value per throttle of one cgroup's runqueue on one CPU, from throttle to unthrottle, in nanoseconds, recorded when the throttle ends | |
| `cgroup_cpuset_cpus` | The number of CPUs in the cgroup's `cpuset.cpus.effective`, on cgroup v2 only: the CPUs its tasks may run on | `name`: the name of the cgroup, `path`: its path under `/sys/fs/cgroup`, `id`: its directory's inode (its cgroup id) |

`cgroup_cpuset_cpus` covers every cgroup with the cpuset controller enabled
except the root, and only on cgroup v2: a v1 or hybrid host has no series.
The root's effective CPUs are the online CPUs less any given to partition
roots below it (cgroup v2 `cpuset.cpus.partition`), so they can
be fewer than `cpu_cores`. The sampler reads the cpuset files after its first
refresh, and again only after an event that can change them: a cgroup
created or removed, the cpuset controller enabled or
disabled in `cgroup.subtree_control`, a write to `cpuset.cpus`,
`cpuset.cpus.exclusive` or `cpuset.cpus.partition`, or a CPU going online or
offline, each counted by a BPF probe. The read runs on a thread of its own, at
most once per the sampler's `interval` (default 10s), and its values appear in
the first snapshot taken after it finishes. On a host that creates and removes
cgroups continuously a change can therefore show up one interval late. When
the kernel has no probe point for one of these events, `rezolus status`
reports the sampler unsupported, naming the event, and changes of that kind
are not seen until another event. Up to 4096 cgroups are published; past that
the rest are left out, with one warning, until a removed cgroup frees a slot.
On cgroup v2 its labels are those of `cgroup_memory_usage`. The figure does
not account for a CPU quota (`cgroup_cpu_bandwidth_quota`), which limits CPU
time on those CPUs.

`cpu_throttle_duration` is one histogram for the whole host. The bandwidth
controller throttles each CPU's runqueue of a cgroup separately, so a cgroup
throttled on four CPUs adds four values. A value is added when the throttle
ends. Each throttle also adds one to `cgroup_cpu_throttled` and its length to
`cgroup_cpu_throttled_time`; those are zeroed when a cgroup id is reused, and
the histogram is not. Values are bucketed to within 6.25%. Cgroups whose id is
4096 or higher, and throttles that began before the agent started, are left
out. From kernel 6.18 the kernel can try to end a throttle and leave it in
place, when a task still running in the kernel has used the new runtime; such
an attempt is not counted, and the throttle is recorded when it ends. Where
the agent falls back to a kprobe (the kernel's BTF lacks `unthrottle_cfs_rq`,
or the agent judges that fexit cannot attach to it), the value stops at the
first attempt instead, here and in `cgroup_cpu_throttled_time`, and the
throttle's count is still one.

`cgroup_cpu_throttled_time` and `cgroup_cpu_bandwidth_throttled_time` measure
different things from kernel 6.6. The first counts each throttled runqueue from
throttle to unthrottle. The second, the kernel's figure, counts a throttled
runqueue only while a task is waiting on it. From 6.6 to 6.17 it starts at the
throttle when a task is queued, else at the next enqueue. From 6.18 it starts
when the first task is held by the throttle. Before 6.6 the kernel counts from
throttle to unthrottle, so the two measure the same thing. The two agree when
the cgroup's tasks stay runnable, and the first is higher when they are
asleep for part of a throttle. Measured on kernel 7.2 x86_64 and kernel 6.18
aarch64: within 0.4% (x86) and 1.3% (aarch64) for busy cgroups, and the first
14% to 16% higher for one thread doing 2 ms of work every 10 ms under a 10 ms
quota.

### cpu_cores

Tracks the number of online CPU cores. This metric is primarily used for
normalizing other CPU metrics.

| Metric | Description | Metadata |
|--------|-------------|----------|
| `cpu_cores` | The total number of logical cores that are currently online | |
| `cpu_isolated` | The number of online logical cores isolated from the scheduler's load balancing (isolcpus) | |

`cpu_isolated` counts the online CPUs listed in
`/sys/devices/system/cpu/isolated`: those named by `isolcpus=` with the
`domain` flag, which is the default. The scheduler's load balancer places no
work on them. The kernel removes them from init's affinity mask at boot, but a
task's mask can include them again (on a systemd host `nproc` and
`taskset -p` have been seen to report all CPUs), and `/proc/cpuinfo` lists
them. `cpu_cores - cpu_isolated` is the
number of online CPUs that ordinarily scheduled work can run on; on a host
with `isolcpus=0-23,28-55,60-63` and 64 CPUs that is 8. It is 0 on a host with
no isolated CPUs, absent if the agent cannot open
`/sys/devices/system/cpu/isolated`, and absent on macOS. It does not account
for a cgroup's `cpuset.cpus.effective` or CPU quota. CPUs in a cpuset isolated
partition are not counted; cgroup v2 lists those in the root cgroup's
`cpuset.cpus.isolated`. The dashboards still divide by `cpu_cores`; when some
CPU is isolated the CPU section adds busy % over the housekeeping CPUs
(`cpu_usage{isolated="false"}` over `cpu_cores - cpu_isolated`) and over the
isolated ones.

On macOS there is no `cpu_cores` sampler; the `cpu_usage` sampler sets
`cpu_cores`.

### cpu_frequency

Gets CPU frequency data from special CPU registers (MSRs). This lets you check
if the CPU is running at the speed you'd expect, or if it's being throttled due to heat or power limits.

To figure out the running CPU frequency, use this formula:
```
Running Frequency = rate(TSC) * (rate(APERF) / rate(MPERF))
```

| Metric | Description | Metadata |
|--------|-------------|----------|
| `cpu_aperf` | APERF register value | |
| `cpu_mperf` | MPERF register value | |
| `cpu_tsc` | TSC register value | |

On macOS, see [cpu_frequency on macOS](#cpu_frequency-on-macos).

#### cpu_frequency on macOS

Apple silicon has no APERF or MPERF, so there the sampler reads IOReport's
`CPU Core Performance States` channels, which count, per core, the ticks of
the 24 MHz system counter spent in each performance state, idle and powered
down. The device tree's power manager lists each cluster's state
frequencies in a `voltage-states<n>-sram` table, and its `perf-domains`
property gives each cluster's `n` (on an M4 Max, 1 for the E cluster and 5
and 13 for the two P clusters). Cluster 0 of a kind `perf-domains` does not
list reads `voltage-states1-sram` (E) or `voltage-states5-sram` (P). A cluster
`perf-domains` does not list reads cluster 0's table of its kind. A cluster
left with no table, or whose state count differs from its table's length, is
not published.
The sampler publishes the same three counters as on Linux, per
logical CPU, so the formula above gives each core's average frequency while
running:

- `cpu_tsc` is the system counter (`CLOCK_UPTIME_RAW` in 24 MHz ticks), so
  its rate is 24 MHz on every core.
- `cpu_mperf` is the ticks spent in any performance state.
- `cpu_aperf` is the ticks in each performance state times that state's
  frequency over 24 MHz.

`cpu_aperf` is not a count of cycles. IOReport brings a core's
residencies up to date when the core changes state, so between two reads
`cpu_mperf` can advance by more or less than the core ran in that interval,
by up to a second on a P core. `cpu_aperf` lags with it, so their ratio is
the frequency over the time counted.

IOReport is a private framework with no published interface; it is the one
`powermetrics` reads, and it needs no privileges. Rezolus loads it when the
sampler starts; on a macOS release without it, or without one of the
functions Rezolus binds, `cpu_frequency`, `cpu_power` and `gpu_apple` report
themselves unsupported and the other samplers run. A cluster type whose
frequency table does not have one entry per performance state is not
published, and the sampler reports itself unsupported when no core can be
read. An Intel Mac, whose CPUs have no `cluster-type`, reports it unsupported.

### cpu_l3

Tracks L3 cache misses and accesses. A high miss rate might mean inefficient
memory access patterns or programs competing for cache space.

| Metric | Description | Metadata |
|--------|-------------|----------|
| `cpu_l3_access` | The number of L3 cache access | |
| `cpu_l3_miss` | The number of L3 cache miss | |

### cpu_perf

Uses CPU performance counters to track cycles and completed instructions. This
allows for calculating Instructions Per Cycle (IPC), which shows how efficiently
your CPU is running code.

To calculate IPC:
```
IPC = Instructions / Cycles
```

| Metric | Description | Metadata |
|--------|-------------|----------|
| `cpu_cycles` | The number of elapsed CPU cycles | |
| `cpu_instructions` | The number of instructions retired | |
| `cgroup_cpu_cycles` | The number of elapsed CPU cycles on a per-cgroup basis | name: the name of the cgroup |
| `cgroup_cpu_instructions` | The number of instructions retired on a per-cgroup basis | name: the name of the cgroup |

The per-cgroup series come from a program on `sched_switch` that reads both
counters at every context switch. On bare metal a counter read costs tens of
nanoseconds; in a virtual machine whose PMU the hypervisor emulates, each
read is a VM exit, measured at 1-11 µs on KVM and 20 µs per context switch
for the pair. Set `cgroup_attribution = false` in `[samplers.cpu_perf]` (or
in `[defaults]`, which also reaches the other samplers that have the option)
to leave the program unloaded: `cpu_cycles` and `cpu_instructions` are still
read per CPU at scrape time, and the `cgroup_cpu_*` series are absent. On by
default for this sampler.

### cpu_power

Reports CPU energy and idle-state residency from the perf PMUs the kernel
exposes for them. Everything is read through perf; the sampler needs
`CAP_PERFMON` but not `CAP_SYS_RAWIO`, and does not open `/dev/cpu/*/msr`.
On macOS, see [cpu_power on macOS](#cpu_power-on-macos).

Four PMUs are consulted, each optional and each discovered at runtime from
`/sys/bus/event_source/devices`:

| PMU | provides |
|-----|----------|
| `power` | package-scope RAPL energy (`energy-pkg`, `energy-cores`, `energy-gpu`, `energy-ram`, `energy-psys`) |
| `power_core` | per-core RAPL energy (`energy-core`) |
| `cstate_core` | per-core idle residency (`cN-residency`) |
| `cstate_pkg` | package idle residency (`cN-residency`) |

There is no CPU vendor detection. Which PMUs exist, which events they expose,
and which CPUs may read them are all published by the kernel, and they vary by
part as much as by vendor. Only what the hardware actually implements is
reported, so the metric set differs between machines.

Each PMU's `cpumask` states its counters' scope: a package-scope PMU names one
CPU per package (or per die, where the kernel counts per die), a core-scope PMU
one CPU per physical core with SMT siblings excluded. Core-scope metrics are
indexed by the CPU id it named when the agent started, so the id identifies a
core — on hybrid parts this distinguishes P-cores from E-cores, which idle in
different states. Package-scope metrics are indexed by the package's ordinal
position in the mask instead, since the mask's CPU ids are sparse (`0,64` on a
two-socket host) while the ordinal is dense.

Energy is the metric worth keeping: it is a monotonic counter that can be
aggregated over any window, and power can always be recomputed from it.

C-state residency is reported as raw TSC cycles rather than a percentage, so a
residency fraction is `rate(core_c6_residency) / rate(cpu_tsc)` (`cpu_tsc` comes
from the `cpu_frequency` sampler). Reporting cycles keeps the ratio exact over
any window. `core_cstate_residency` sums every core level the part exposes, so
total idle residency is available without needing to know which levels this
particular part implements.

Note that `package` energy excludes DRAM, so it is not a whole-system figure.
These PMUs are typically unavailable in virtualized environments, where the
sampler reports itself unsupported rather than disabled -- nobody turned it
off, the hardware simply is not there.

| Metric | Description | Metadata |
|--------|-------------|----------|
| `cpu_package_energy` | Cumulative package energy, including cores, uncore, and integrated graphics | id: package ordinal; unit: `microjoules` |
| `cpu_cores_energy` | Cumulative energy for all cores in the package (Intel PP0) | id: package ordinal; unit: `microjoules` |
| `cpu_core_energy` | Cumulative energy for a single physical core (AMD) | id: the CPU that read that core when the agent started; unit: `microjoules` |
| `cpu_igpu_energy` | Cumulative integrated graphics energy | id: package ordinal; unit: `microjoules` |
| `cpu_dram_energy` | Cumulative energy for the DRAM attached to the package | id: package ordinal; unit: `microjoules` |
| `cpu_platform_energy` | Cumulative whole-platform energy (PSys) | id: always `0`; unit: `microjoules` |
| `core_c1_residency` .. `core_c10_residency` | Cumulative TSC cycles a physical core spent in that idle state | id: the CPU that read that core when the agent started; unit: `cycles` |
| `core_cstate_residency` | Cumulative TSC cycles a core spent in any idle state, summed across every level exposed | id: the CPU that read that core when the agent started; unit: `cycles` |
| `package_c1_residency` .. `package_c10_residency` | Cumulative TSC cycles a package spent in that idle state | id: package ordinal; unit: `cycles` |

Only the domains and C-state levels the hardware implements appear; the rest are
absent rather than zero. `cpu_cores_energy` (Intel, pre-aggregated per package)
and `cpu_core_energy` (AMD, per core) measure the same physical quantity at
different granularities — summing the latter across its ids gives the former.

Only energy is reported; there is no power metric. Power is the derivative and
is computed at query time:

```
irate(cpu_package_energy[5m]) / 1000000
```

The counters are microjoules, so `irate` yields uJ/s (= uW) and the divisor
converts to watts. This is correct over any window, which a sampled gauge is
not: a gauge could only describe the sampler's own refresh interval, so a scrape
landing mid-interval would read a stale value, and at integer-milliwatt
resolution a domain drawing microwatts (an idle iGPU) would read `0` while its
energy counter still advanced.

#### cpu_power on macOS

On Apple silicon the sampler reads IOReport's `Energy Model` channels, which
count the energy each block of the SoC has used since boot. On an Intel Mac it
reports itself unsupported. It needs no
privileges; IOReport is the private framework `powermetrics` reads. Each
channel is counted in mJ, uJ or nJ and converted to microjoules.

| Metric | IOReport channel |
|--------|------------------|
| `cpu_cores_energy` (id `0`) | `CPU Energy`: every CPU core |
| `cpu_core_energy` | `EACC_CPU<n>` and `PACC<c>_CPU<n>`: one core, at its logical CPU id |
| `cpu_igpu_energy` (id `0`) | `GPU Energy` |
| `cpu_dram_energy` (id `0`) | `DRAM` |
| `cpu_soc_energy` | every other channel, labelled with its name as `block` |

| Metric | Description | Metadata |
|--------|-------------|----------|
| `cpu_soc_energy` | Cumulative energy of an SoC block other than the CPU cores, GPU and DRAM. macOS only. | block: the IOReport channel name, less a trailing ` Energy`; unit: `microjoules` |

The blocks vary by chip. An M4 Max reports 14: `AFR`, `AMCC`, `ANE` (the
Neural Engine), `AVE` (the video encoder), `DCS`, `DISP` and `DISPEXT` (the
display pipelines), `ISP` (the image signal processor), `MSR`, `PCIe Port 0`,
`PCIe Port 1` and `apciec0` to `apciec2`. Not published:
the clusters' totals (`EACC_CPU`, `PACC<c>_CPU`), which `cpu_core_energy`
sums to, the clusters' SRAM and CPM channels, the `ECPUDTL` and `PCPUDTL`
channels, and `GPU`, a second GPU channel in mJ, which read about 1% above
`GPU Energy` over 20 s on an M4 Max. The `Energy Model` group has no package
or platform channel, so `cpu_package_energy` and `cpu_platform_energy` are not
set, and there are no C-state residencies.

### cpu_tlb_flush

Instruments TLB (Translation Lookaside Buffer) flush events. TLB flushes are
operations that clear address translation caches, which can affect application
performance.

| Metric | Description | Metadata |
|--------|-------------|----------|
| `cpu_tlb_flush` | The number of tlb_flush events | `reason={task_switch,remote_shootdown,local_shootdown,local_mm_shootdown,remote_send_ipi,unknown}` |
| `cgroup_cpu_tlb_flush` | The number of tlb_flush events on a per-cgroup basis | `reason={task_switch,remote_shootdown,local_shootdown,local_mm_shootdown,remote_send_ipi}`, `name`: the name of the cgroup |

On x86_64 the reasons come from the `tlb_flush` tracepoint. `unknown` there
counts `TLB_REMOTE_WRONG_CPU` (Linux 6.14 and later): a remote flush request
that reached a CPU no longer running the target address space, which takes
the CPU out of that address space's CPU mask and flushes nothing. It has no
per-cgroup count.

ARM64 has no such tracepoint. There the sampler counts calls to
`tlb_finish_mmu`, which ends a batch of unmappings (`munmap`, process exit,
`madvise`), all as `unknown`, and per cgroup as `task_switch`. Flushes made
outside a batch, such as the one on a copy-on-write fault, are not counted.

### cpu_usage

Instruments CPU usage by state. This provides a breakdown of how CPU time is
being spent across different states, which can help identify what's consuming
CPU resources. Understanding the distribution of CPU time (user, system, ...)
can be useful for diagnosing performance issues, capacity planning, and
optimizing workloads.

| Metric | Description | Metadata |
|--------|-------------|----------|
| `cpu_usage` | The amount of CPU time spent in different CPU states | `state={user,system}`, `id`: the CPU, `isolated={true,false}`: whether the CPU is isolated from load balancing (Linux) |
| `cgroup_cpu_usage` | The amount of CPU time spent in different CPU states on a per-cgroup basis, from tick-sampled `utime`/`stime` (see below) | `state={user,system}`, `name`: the name of the cgroup |
| `softirq` | The count of softirqs | `kind={hi,timer,net_tx,net_rx,block,irq_poll,tasklet,sched,hrtimer,rcu}` |
| `softirq_time` | The time spent in softirq handlers | `kind={hi,timer,net_tx,net_rx,block,irq_poll,tasklet,sched,hrtimer,rcu}` |
| `cpu_usage_exited_tasks` | CPU time of tasks that have exited, per CPU the exit ran on; includes the CPU a thread used under its own thread id before it exec'd from outside the group leader | `id`, `isolated` |
| `cgroup_cpu_usage_exited_tasks` | CPU time of a cgroup's tasks that have exited | `name` |
| `task_cpu_usage` | CPU time (user and system) per thread; only with `task_attribution = true` | `pid`, `tgid`, `comm`, `cgroup` |
| `process_cpu_usage` | CPU time (user and system) per process, by every thread of the process including exited ones; only with `process_attribution = true`, or with `task_attribution = true` and `process_attribution` unset | `tgid`, `comm`, `cgroup` |
| `process_exec` | Successful execs, counted per exec (a process that execs twice counts twice), on the CPU that ran the exec | `id`: the CPU |
| `process_exit` | Processes (thread groups) that ended, counted once per process at the exit of its last thread, by how it ended as the parent's `wait` reports it, on the CPU that ran that exit. Threads that exit before the last are not counted, nor are kernel threads | `cause={exit_zero,exit_nonzero,sigkill,sigsegv,sigbus,sigabrt,signal_other}`, `id`: the CPU |
| `cgroup_process_exec` | Successful execs, by the cgroup of the task that exec'd | `name`: the name of the cgroup |
| `cgroup_process_exit` | Processes that ended, by the cgroup of the process's last thread, counted as for `process_exit` | `cause` as for `process_exit`, `name`: the name of the cgroup |

`process_exec` and `process_exit` come from the `sched_process_exec` and
`sched_process_exit` programs this sampler already runs for CPU attribution,
so with `cpu_usage` disabled they are absent; `task_create`, the count of new
threads and processes, is the [scheduler](#scheduler-1) sampler's.
`sched_process_exec` fires only for an exec that succeeded.

`cause` is the status the parent's `wait` reports, read as the kernel's
`wait` reads it: `exit_zero` and `exit_nonzero` for an exit status, `sigkill`,
`sigsegv`, `sigbus` and `sigabrt` for death by those signals, and
`signal_other` for any other signal. A core dump does not change the cause.
When the process ends by `exit_group` or by a fatal signal, the cause is that
group exit's code. Otherwise, on kernels 6.1 and later, it is the code of the
last thread to start exiting, and on older kernels the group leader's code.
On those older kernels one window is left: a leader that has begun exiting
but not yet stored its exit code is read as `exit_zero` if another thread
counts the exit in that interval.

A process whose thread execs from outside the group leader keeps its process:
the old leader exits while the exec'ing thread lives on, and neither that exit
nor the exits of the other threads the exec ends are counted. The process is
counted once, when it ends.

Kernel threads are not counted: before kernel 5.17 a kernel thread's exit code
is its thread function's return value, not an exit status. `task_create`
counts them, so the two do not pair up for kernel threads either.

Every thread that exits after the process's last live thread has gone reads
the process as ended. On kernels whose BTF shows `sched_process_exit` with a
`group_dead` argument (mainline 6.16 and later), the kernel names the one
exit that ended the process. Elsewhere, including any kernel without BTF, a
thread that reads the process as ended while other threads of it remain
inserts the process into a table, and only the insert that succeeds counts
it; a thread that reads it as ended and is its last thread counts it only if
it is not in the table, inserts nothing, and removes the process from the
table if it is there, so a single-threaded process never inserts into the
table. The table keeps 32 entries per CPU and evicts the oldest of the CPU
that added them, several at a time, so a process is counted twice only if
that CPU inserts about 28 further multithreaded processes' exits before the
process's last thread finishes exiting. It is missed only if every insert
for the process fails, because no entry can be reclaimed, and no thread
reaches the tracepoint as the only one left (an exited leader still counts
as one until it is released). The table costs one or two hash operations for
each thread that reads the process as ended.

On kernel 7.0 and later, `process_exit` and `cgroup_process_exit` can miss
exits when many threads exit at once. This was measured on 7.0 only, in a
4-vCPU guest under software emulation: 256 processes of six threads each
were killed together, three times per run, and over three runs the counters
missed 0, 62 and 24 of 768 exits. In the same test, single exits,
multithreaded exits and a burst ended by `pthread_exit` counted exactly, as
did every burst on kernel 6.12. The likely cause, not confirmed, is that
from 7.0 a tracepoint's BPF program can be preempted, and until it resumes
the kernel skips that program for other exits on the same CPU.
`process_exec` is counted from a program that can be preempted in the same
way; no missed exec was seen in the test. `task_create` is not affected: its
tracepoint runs with interrupts off.

On Linux, `isolated` is `true` for a CPU listed in
`/sys/devices/system/cpu/isolated` (see [cpu_cores](#cpu_cores)) and `false`
otherwise, so `sum(irate(cpu_usage{isolated="false"}[5m]))` is the busy time
of the CPUs the load balancer uses. The sampler reads the list at startup, and
`cpu_cores`, which reads it every refresh, relabels the series when it
changes; with the `cpu_cores` sampler disabled the label keeps its startup
value. The label is absent when the file cannot be read, and in recordings
from agents that predate it.

On Linux, `user` is each task's `utime`, which includes niced and guest
time, and `system` is its `stime`. Idle and steal time are not recorded.
Interrupt and softirq time are in `system` only when the kernel does not
account interrupt time separately (`CONFIG_IRQ_TIME_ACCOUNTING`, which the
kernel can still disable at boot). Softirqs run by `ksoftirqd` are in that
thread's `system` time either way. `softirq_time` measures softirq handlers
directly.

`utime` and `stime` advance one scheduler tick at a time unless the CPU runs
with `nohz_full` (`CONFIG_VIRT_CPU_ACCOUNTING_GEN` alone does not change
this): each tick goes to the task running when it fires. Summed over a CPU
the ticks are exact, so `cpu_usage` is as accurate as `/proc/stat`. For one
cgroup, task or process they can be off when its runs line up with the tick.
That happens under a CPU quota, whose period is a whole number of ticks and
whose throttle, for a task that does not block, starts at a tick. It also
happens for tasks that run in bursts shorter than a few ticks. `cpu.stat`
`usage_usec` comes from each task's `sum_exec_runtime`, which is exact, so the
two differ. Measured against `usage_usec` over 30 s windows, on kernel 7.2
x86_64 and kernel 6.18 aarch64, both with HZ=250:

- a busy cgroup with no quota: within 0.12%
- unthrottled cgroups that sleep often: within 1.4%
- one busy thread under a quota of 5 ms per 100 ms: 9% to 67% high
- the same at 20 ms: 0.1% to 12% high; at 50 ms: 3% to 6% high
- one thread doing 2 ms of work every 10 ms under a 10 ms quota: 0.2% to 18%
  high
- 16 threads each alternating 1 ms of work with 1 ms of sleep under a quota of
  one CPU: 1.5% to 6% low

The error depends on how a workload's runs line up with the tick, so it
changes between runs of the same workload. A recording holds no `usage_usec`
to compare against, so the error does not show in it.

A tick is not always counted in the interval it fired in. One interval can
hold a tick that belongs to an earlier one, so a per-CPU rate over one
interval, such as `sum by (id) (irate(cpu_usage[1m])) / 1e9`, can read above
1.0 on a busy CPU: usually by one tick (1/HZ s: 1 ms at HZ=1000, 4 ms at
HZ=250, 10 ms at HZ=100), and occasionally by several (5 ticks, 50 ms at
HZ=100, is the most seen). Earlier intervals on that CPU, usually the one
before, read low by as much. Average over more intervals
(`rate(cpu_usage[1m])`, or a coarser step) rather than clamping each point at
1.0: a clamp removes CPU time the counter holds, so sums and averages over a
range read low.

The sampler accounts CPU per task in every configuration: the per-CPU and
per-cgroup deltas are computed from each thread's `utime`/`stime` whether
or not per-task series are exported, so turning the export off does not
change the host or cgroup totals. Exporting that per-task accounting as
`task_cpu_usage` is the option `task_attribution`, **off by default**. On, it
costs a task-metadata event per new thread (comm and three cgroup names)
and per rename, an exit event per thread, a walk of the per-pid map's
populated slots each time a snapshot is served, and one series per thread
still running at a snapshot after it has lived `task_min_lifetime`, plus
one per rename after its series appears, in every recording. On a host with many threads that live longer than that, or with
frequent renames, those series are most of the recording. Set `task_attribution = true`
in `[samplers.cpu_usage]` (or `[defaults]`) to get it.

A thread gets a `task_cpu_usage` series only once it has lived
`task_min_lifetime` (a humantime string, default `"1s"`; `"0s"` turns the
minimum off). The age is checked each time a snapshot is taken, when the
sampler drains its event rings. A thread still running at the first
snapshot after it reaches that age gets its series in that snapshot. The
series' first value is the thread's CPU since it started, or since the
agent first saw it for a thread that predates the agent. A thread that
execs from outside the group leader takes the leader's pid and start time,
so its age is the process's, and its CPU before the exec is in
`cpu_usage_exited_tasks` under its old thread id, not in this series. A
thread without a series has its CPU in `cpu_usage`, and in
`cpu_usage_exited_tasks` once it exits. Unless `cgroup_attribution = false`,
it is also in `cgroup_cpu_usage`, and in `cgroup_cpu_usage_exited_tasks`
once it exits. When `process_cpu_usage` is exported, it is in
`process_cpu_usage` until its process exits. Renames
before the series first appears add no series; the series has the newest
name. With `snapshot_format = "v2"` the minimum is 0: a V2 snapshot lists
every non-zero slot, labelled or not, so a thread held back would appear
with only its `id`. With either snapshot format, a value that does not
parse as a humantime duration stops the agent at startup. The rates of a
process's `task_cpu_usage` series sum to at most its CPU, and usually less. They leave out threads
that never got a series, each thread's CPU before its series' first sample,
and each thread's CPU after its last sample. `process_cpu_usage` includes
all three.

`process_cpu_usage` is the option `process_attribution`. Set in neither
`[samplers.cpu_usage]` nor `[defaults]`, it takes the value
`task_attribution` resolves to, so it is off by default and on with
per-task series. Set `process_attribution = false` to keep only the per-task series, or
`true` to have it without them. It is one series per process (thread
group), keyed by `tgid`. Every CPU delta credited to `cpu_usage` for
a thread of the process is added to it, until the exit of its last thread,
including the CPU of threads that have exited. So `rate(process_cpu_usage)` is the process's
CPU however many threads it created and however many of them have their own
series. Like `task_cpu_usage`, it counts from when the process started, or
from when the agent first saw it for a process that predates the agent. Its
`comm` and `cgroup` are the group leader's. The leader's renames relabel
it, and so does exec, so a forked child is relabelled with the program it
runs. The series ends within one snapshot interval of the process's last
thread exiting. As with `task_cpu_usage`, a process that exits between a
drain and the snapshot that follows it has a last sample of 0, so read it
with `rate()` or `increase()`. It costs two per-pid arrays (64 MiB of
kernel memory), a 256 KiB ring, a 256 KiB table of busy processes, a
metadata event per new process and per leader rename, an exit event per
process when `task_attribution` is off, the `task_rename` program (one run
per thread rename), and per accounting event that adds CPU a marker read,
a table lookup and a counter add, plus a second marker read when the
process holds no table entry.

A labelled process using at least half a CPU over a refresh is given an
entry in the table when its bucket is free. The table has 16 copies,
assigned from the L3 topology where sysfs reports it, so the CPUs
running its threads do not all write one counter. The agent adds the table's counts to
`process_cpu_usage` at each refresh, before it builds the snapshot. With 48
threads of one process spinning on a 56-vCPU host at HZ=250, each run of
the `cpu_usage` BPF programs took about 210 ns, against about 320 ns with
one counter and about 190 ns without `process_cpu_usage`. Two busy processes
whose tgids share a table bucket leave one of them on the shared counter.

`comm` follows renames. A thread whose name changes (`pthread_setname_np`,
`prctl(PR_SET_NAME)`, a write to `/proc/<pid>/task/<tid>/comm`, or exec) is
relabelled with the new name, and from then on it is a new series. The new
series continues the thread's cumulative counter rather than starting from
zero, so read it with `rate()` or `increase()`, not as raw values. A rename
also re-reads `cgroup`, so a thread that has moved cgroups since it was
first seen gets its current one. The kernel keeps 15 bytes of a thread's
name, so a longer name arrives truncated.

The Prometheus exporter drops the internal `__uid__` label, so in its output
a thread that returns to an earlier name (A, then B, then A) with the same
cgroup continues the first A series after a gap. `rate()` or `increase()` over a range that
spans the gap counts the CPU used under B in the A series as well. Rezolus
recordings keep the two A series apart.

On macOS the sampler reads `host_processor_info`, unprivileged, once per
refresh. It sets `cpu_usage` per CPU with `state={user,system}`, and
`cpu_cores`; the other metrics in this section are absent. Niced time is
counted as `user`, as on Linux. The kernel counts each state in ticks of
10 ms (`CLK_TCK` is 100), so the counters move in steps of 10 ms. Each tick
count is 32 bits and wraps after about 497 days in one state; a wrap reads
as a counter reset.

## Drive

Metrics related to physical drive health.

### drivehealth

Reports per-drive temperature for NVMe and SATA drives, read directly from the
drive via **read-only pass-through ioctls** — the same mechanism `smartctl` and
`hddtemp` use, with **no kernel module** (temperature has no BPF or perf hook;
this is the deliberate device-read exception in `docs/principles.md`). SATA uses
`SG_IO` ATA PASS-THROUGH (`SMART READ DATA`, attribute 194); NVMe uses the admin
Get Log Page 0x02 (Composite Temperature, Temperature Sensors 1 to 8, and the
thermal-throttle counters below). Drives are enumerated once at startup from
`/sys/block` and `/sys/class/nvme`.

On macOS the sampler reads NVMe drives only, through IOKit's NVMe SMART user
client (Get Log Page 0x02, unprivileged), from the block storage devices whose
`NVMe SMART Capable` property is set. `device` is the whole disk's BSD name
(`disk0`). A drive accepts one SMART client at a time, so a sweep that finds
it held by another process (`smartctl`) skips that drive until the next sweep.

Because each read is a device command (measured ~7.6 ms/drive) and temperature
moves on the order of seconds, reads are throttled and offloaded from the
scrape/TTL sample cycle: at most once per `interval` the sampler dispatches the
reads (all drives in parallel) to a blocking thread pool and returns
immediately, so the sample cycle stays ~microseconds; the gauge retains its last
value between reads. The cadence defaults to 60s and is configurable via
`interval` in `[samplers.drivehealth]`. A scrape arriving up to 50ms early
counts as due, so timer jitter does not make a consumer polling at `interval`
miss readings. A sweep that finishes a full interval or more after its dispatch
is followed by an idle interval (less the same 50ms) with no device commands,
counted from its end. On macOS the drives are read one after
another in one blocking task.

Pass-through ioctls require `CAP_SYS_RAWIO` (the agent already runs privileged
for eBPF); unprivileged, reads fail closed — zero series, no error. Hosts with
no supported drive likewise emit no series. The `serial` label is potentially
sensitive — included for stable cross-reboot fleet identity, and omitted when
unavailable (SATA serial via ATA IDENTIFY is deferred; NVMe serial comes from
sysfs).

For NVMe, the same SMART/Health log read also yields **thermal-throttling
counters**. These are monotonic, so a coarse read cadence never misses an event —
`rate(drive_temperature_critical_time[5m])` reads as fraction of time throttled
(≈1.0 = continuously throttled), which is the direct signal for diagnosing NVMe
thermal throttling. The `drive_thermal_throttle_*` counters populate only when the
drive has Host-Controlled Thermal Management enabled; the warning/critical time
counters are always maintained by the controller.

| Metric | Description | Metadata |
|--------|-------------|----------|
| `drive_temperature` | The current drive temperature in degrees Celsius | `device` (kernel name, e.g. `nvme0`, `sda`), `type={nvme,sata}`, `model`, `serial` (when available) |
| `drive_temperature_warning_time` | Cumulative seconds at/above the NVMe warning temperature threshold (WCTEMP) | `device`, `type=nvme`, `model`, `serial` |
| `drive_temperature_critical_time` | Cumulative seconds at/above the NVMe critical temperature threshold (CCTEMP) | `device`, `type=nvme`, `model`, `serial` |
| `drive_thermal_throttle_time` | Cumulative seconds in NVMe host thermal-management state | `level={1,2}`, `device`, `type=nvme`, … |
| `drive_thermal_throttle_transitions` | Count of transitions into NVMe host thermal-management state | `level={1,2}`, `device`, `type=nvme`, … |
| `drive_temperature_sensor` | An NVMe Temperature Sensor (1 to 8) in degrees Celsius; no value for a sensor the controller does not implement | `sensor={1..8}`, `device`, `type=nvme`, … |

On Linux on Amazon EC2 Nitro instances, the same read of an EBS volume's or NVMe
instance store volume's controller also fetches the device's detailed
performance statistics, vendor log page 0xD0 ([EBS][ebs-stats], [instance
store][is-stats]; layout from nvme-cli's `amzn` plugin, AWS's `ebsnvme` script
and the CloudWatch agent's NVMe receiver). A drive is read for these only when
its NVMe model is `Amazon Elastic Block Store` or starts with `Amazon EC2 NVMe
Instance Storage`. The counters are cumulative microseconds, published in
nanoseconds, so `rate(drive_performance_exceeded_time[5m]) / 1e9` is the
fraction of time the device was throttled by that limit. AWS documents reads up
to once a second; the sampler reads at its `interval`. The macOS sampler does
not read this page, and neither decode has been checked on a device.

| Metric | Description | Metadata |
|--------|-------------|----------|
| `drive_performance_exceeded_time` | Cumulative time I/O demand exceeded a performance limit, in nanoseconds | `storage=ebs` with `limit=ebs_volume` (the volume's provisioned IOPS/throughput) or `limit=ec2_instance` (the instance's EBS IOPS/throughput limit); `storage=instance_store` with `limit=instance_store_volume` (the volume's maximum); `resource={iops,throughput}`, `device`, `type=nvme`, `model`, `serial` (for EBS, the volume id without its dash, `vol0123…`) |
| `drive_queue_length` | Read and write operations waiting on the device when it was read | `storage={ebs,instance_store}`, `device`, `type=nvme`, `model`, `serial` |

[ebs-stats]: https://docs.aws.amazon.com/ebs/latest/userguide/nvme-detailed-performance-stats.html
[is-stats]: https://docs.aws.amazon.com/AWSEC2/latest/UserGuide/nvme-detailed-performance-stats.html

## ext4

Metrics from inside the ext4 filesystem and its journal, between the syscall
and the block device.

### ext4_journal

BPF sampler on the jbd2 and ext4 tracepoints. Reports every phase of each
journal commit, checkpoint cost, lock-buffer stalls, fsync counts and errors,
and filesystem errors.

**Counters are per filesystem.** Every counter below has one series per
mounted filesystem, carrying the labels the `filesystem` sampler gives the
same mount, `mount`, `fstype`, `devnum` (major:minor) and `block_device`
(when the device has a kernel name), so the two join; plus one series labeled
only `mount="other"` for a device the agent's mount table does not know, a
mount younger than the last rescan or beyond the 63-slot cap. Every event
lands in some series, so `sum(irate(...))` over a metric is the host rate.
The cumulative sum is not a host total: an unmounted filesystem's series ends
and a remount starts a fresh one from zero, so rates, not raw values, are the
thing to compare across mounts. The BPF program looks the device up in a
`dev_t → slot` map on each event; the agent re-reads `/proc/self/mountinfo`
every 10 s, and sooner (at most once a second) when `other` moves, so a new
mount is attributed within two refreshes of its first event, and the events
before that stay under `other`. jbd2 is also ocfs2's journal, and an ocfs2
mount gets its own slot with `fstype="ocfs2"`. **Histograms are host-wide**
until histogram groups have slots.

Commit phases, handle start and checkpoints are timed in BPF with
`bpf_ktime_get_ns()` between jbd2's tracepoints (and, for handle start, the
entry of `jbd2__journal_start`, `jbd2_journal_start` and
`jbd2_journal_start_reserved`). jbd2's own figures for these are differences
of two jiffies reads and are not used. Lock-buffer stalls are reported by
jbd2 in whole milliseconds, and only stalls over 100 ms (`HZ/10`).

Reading the jbd2 statistics needs their types in BTF: vmlinux when ext4 is
built in, module BTF (`/sys/kernel/btf/jbd2`, kernels 5.11+) when it is a
module. A 5.8–5.10 kernel with `CONFIG_EXT4_FS=m` has neither, and the sampler
reports failed there. `ext4_errors` needs the `ext4_error` tracepoint, which
is younger than the 5.8 floor; on a kernel without it the sampler reports
degraded and the rest of the metrics are unaffected.

| Metric | Description | Metadata |
|--------|-------------|----------|
| `ext4_journal_commit_latency` | Distribution of each phase of a journal commit, in nanoseconds. `running`: how long the transaction was open before the commit began; `locked`: waiting for outstanding handles, cleaning the checkpoint list and switching the revoke table; `flushing`: submitting the data writes (ordered mode) and revoke records; `logging`: writing metadata to the journal, waiting for the data writes, flushing the device cache and writing the commit record, where fsync waits on the device | `phase={running,locked,flushing,logging}` |
| `ext4_journal_handle_start_latency` | Distribution of the time a thread took to start a journal handle, from calling into jbd2 to the handle being granted, including waits for the committing transaction to leave the locked state, for journal space and for credits, in nanoseconds; handle restarts are not included | |
| `ext4_journal_commits` | The number of journal transaction commits | |
| `ext4_journal_commit_handles` | Handles (metadata operations) committed, summed over commits | |
| `ext4_journal_commit_blocks` | Blocks per commit, summed: `dirtied` is metadata blocks in the transaction, `logged` is blocks written to the journal including descriptor and commit blocks | `kind={dirtied,logged}` |
| `ext4_journal_checkpoint_latency` | Distribution of the time from a checkpoint first working on a transaction to that transaction being dropped, in nanoseconds; transactions dropped without a checkpoint are not included | |
| `ext4_journal_checkpoints` | The number of journal checkpoints | |
| `ext4_journal_checkpoint_buffers` | Buffers a checkpoint wrote to their final location, or found already written and dropped | `outcome={written,dropped}` |
| `ext4_journal_checkpoint_forced_to_close` | Transactions a checkpoint forced closed to free journal space; a rising rate means the journal is too small for the write rate | |
| `ext4_journal_lock_buffer_stall_latency` | Distribution of time the journal stalled on a locked buffer, in nanoseconds (jbd2 reports whole milliseconds) | |
| `ext4_journal_lock_buffer_stalls` | The number of lock-buffer stalls | |
| `ext4_sync_file` | fsync and fdatasync calls that reached ext4 | `op={fsync,fdatasync}` |
| `ext4_sync_file_errors` | fsync and fdatasync calls ext4 completed with an error | |
| `ext4_errors` | Errors ext4 reported, counted as they occur and before any `errors=remount-ro` takes effect | |
| `ext4_shutdowns` | Forced ext4 filesystem shutdowns | |

Host-wide fsync *latency* is not here: it is the `sync` class of
`syscall_latency`, which already holds the per-thread start timestamp.

### ext4_alloc

BPF sampler on ext4's block allocator and the metadata reads around it.
Reports each extent allocation's requested versus returned length, the block
groups scanned and the criterion the allocator finished at, blocks freed,
inodes allocated and freed, writeback passes with their pages written and
skipped, discards and preallocation releases, and the synchronous inode-table
and bitmap reads that land on the calling thread. Counters are per filesystem
exactly as `ext4_journal`'s are (`mount`, `fstype`, `devnum`, `block_device`,
plus `mount="other"`); `ext4_allocation_size` is host-wide. Same
kernel-support rule as `ext4_journal`: the allocator hook reads
`struct ext4_allocation_context` through CO-RE, which needs ext4's types in
vmlinux or module BTF.

The allocator signals are the always-on form of what `e2freefrag` reports
offline: free space fragmenting shows as allocations returning fewer blocks
than requested, more block groups scanned per allocation, and a rising share
of allocations finishing at the slow criteria. `ext4_inode_loads` fires once
per inode-table block read from the device, so it is the rate of synchronous
metadata reads a cold inode cache imposes on `stat` and atime updates.

| Metric | Description | Metadata |
|--------|-------------|----------|
| `ext4_allocation_size` | Distribution of the length of each extent the allocator returned, in filesystem blocks | |
| `ext4_allocations` | Extent allocations (`ext4_mballoc_alloc`); more than one per file created is a file split across extents | |
| `ext4_allocation_blocks` | Blocks requested of and returned by the allocator, summed; returned falling short of requested is fragmentation | `kind={requested,allocated}` |
| `ext4_allocation_groups_scanned` | Block groups scanned, summed over allocations; per allocation it is the allocator's effort | |
| `ext4_allocations_by_criterion` | Allocations by the criterion the allocator finished at. 0 and 1 are the fast paths on every kernel; 0 also counts allocations found at the goal block, before any criterion pass. From 6.5: 2 trims to the best available length, 3 scans every group, 4 takes any free block; before 6.5: 2 scans every group, 3 takes any free block, and 4 never occurs. An allocation that found nothing counts at the last criterion (3 before 6.5, 4 from 6.5). A rising share at 2 or above is fragmentation | `criterion={0,1,2,3,4}` |
| `ext4_freed_blocks` | Blocks returned to the free pool (`ext4_free_blocks`) | |
| `ext4_inodes` | Inodes allocated and freed | `op={allocated,freed}` |
| `ext4_writepages` | Writeback passes over an inode's dirty pages (`ext4_writepages_result`) | |
| `ext4_writepages_pages` | Pages those passes wrote, or skipped and left for later | `outcome={written,skipped}` |
| `ext4_writepages_errors` | Passes that ended in an error | |
| `ext4_trimmed_blocks` | Blocks discarded to the device by fstrim or online discard | |
| `ext4_preallocation_discards` | Times an inode's preallocated blocks were released (close, truncate, unlink) | |
| `ext4_preallocation_discarded_blocks` | Preallocated blocks released, summed | |
| `ext4_inode_loads` | Inode-table reads from the device because an inode was not cached (`ext4_load_inode`), each a synchronous read of up to `inode_readahead_blks` blocks (32 by default), so 20,000 cold `stat`s cost about 40 reads on a fresh filesystem | |
| `ext4_bitmap_loads` | Block-allocation bitmaps (including the allocator's prefetches) and inode-allocation bitmaps read from the device | `kind={block,inode}` |

### ext4_ops

BPF sampler that times ext4's request-path operations from the calling
thread's side: how long each fsync, unlink, write and rename held the thread
inside the filesystem, per filesystem and per cgroup. fsync and unlink are the
`ext4_sync_file_enter`/`_exit` and `ext4_unlink_enter`/`_exit` tracepoints;
write and rename have no tracepoints and are `fentry`/`fexit` on
`ext4_file_write_iter` and `ext4_rename2`. The start timestamp lives in task
local storage, one slot per operation, so an O_SYNC write's inner fsync does
not lose the outer write's timing.

**Opt-in.** Both probes of a pair run on the request path once per call, so
this is the most expensive of the ext4 samplers: measured at +4,070
instructions and +2.3 µs per write-plus-fsync pair (four probes) on a
`null_blk` fsync bench, 12% of the CPU at a saturating 450 K operations per
second, about 4.5% of one core at 20 K fsync/s. It is one of the samplers the
`[defaults]` section never turns on (with `gpu_amd_pmu`, `memory_pagecache`
and `xfs_log`):
enable it with `[samplers.ext4_ops] enabled = true` when that cost is
acceptable for the workload; the journal entry has the bench.

An asynchronous direct write (io_uring, libaio with `O_DIRECT`) returns from
`ext4_file_write_iter` as queued, so for it the write latency is the
submission time, it is not an error, and its bytes are reported at completion
where this sampler does not see them: `ext4_write_bytes` undercounts such
workloads by exactly their direct-IO bytes.

Counters are per filesystem exactly as `ext4_journal`'s are (`mount`,
`fstype`, `devnum`, `block_device`, plus `mount="other"`); the latency
histograms are host-wide. `ext4_op_time / ext4_ops` is the mean latency per
filesystem. `ext4_write_bytes` is the first term of write amplification, which
the ext4 dashboard's Write Path group draws against `ext4_writepages_pages`,
`ext4_journal_commit_blocks{kind="logged"}` and `blockio_bytes{op="write"}`.
The per-cgroup series answer "how long are this service's request threads held
inside the filesystem", the mechanism a slow disk reaches a request through.
They exist only with `cgroup_attribution = true` in the sampler's section
(or `[defaults]`): the per-cgroup path is 265 ns of the end hook's 535 ns,
half its cost, so it is off by default and, when off, is removed from the
loaded program rather than skipped at run time. Without it a write+fsync
pair costs about 1.1 µs of probe time instead of 1.7.

Kernel support: task local storage became usable from tracing programs in
5.12, and `fentry` on a module's functions needs module BTF (5.11), so the
sampler needs 5.12 or later. The sampler probes both at init (the helper with
libbpf's probe, the tracepoints in BTF) and on an older kernel `rezolus
status` shows it unsupported rather than failed. `ext4_rename2` has taken six arguments since 5.12; the sampler
confirms that from BTF and disables the rename pair on any other count. If
fentry cannot attach to `ext4_file_write_iter` or `ext4_rename2` (not in BTF,
or aarch64 before 6.4), that operation's histogram stays empty and its
counters read 0 while the rest run, and `rezolus status` shows the sampler
unsupported and names the operation.

| Metric | Description | Metadata |
|--------|-------------|----------|
| `ext4_op_latency` | Distribution of the time a call held the calling thread inside ext4, in nanoseconds | `op={fsync,unlink,write,rename}` |
| `ext4_ops` | Calls that completed | `op`, `mount`, `fstype`, `devnum`, `block_device` |
| `ext4_op_time` | Nanoseconds the calls held their threads, summed; over `ext4_ops` it is the mean latency | `op`, `mount`, ... |
| `ext4_op_errors` | Calls that returned an error | `op`, `mount`, ... |
| `ext4_write_bytes` | Bytes applications wrote into ext4 (the return values of `ext4_file_write_iter`), summed | `mount`, ... |
| `cgroup_ext4_ops` | Calls that completed, by the calling thread's cgroup | `op`, `name` |
| `cgroup_ext4_op_time` | Nanoseconds a cgroup's threads spent inside each operation, summed | `op`, `name` |

## Filesystem

Metrics related to filesystem occupancy.

### filesystem

Reports total, free and available bytes, total and free inodes, and read-only
state for every **locally mounted** filesystem: one series per filesystem
(superblock), read with one `statvfs` each.

The mount table (`/proc/self/mountinfo`) is re-read on every sweep, so a
filesystem mounted after the agent started is picked up, and one that is
unmounted drops out. A filesystem mounted more than once (bind mounts, btrfs
subvolumes) is reported once, under its shortest mount point.

**Local only.** Block-backed filesystems with a `/dev` source, plus `zfs`, are
sampled. Network filesystems (`nfs`, `nfs4`, `cifs`, `smb3`, `ceph`,
`glusterfs`, ...), every FUSE filesystem, autofs triggers and the kernel's
pseudo-filesystems (`overlay`, `proc`, `sysfs`, squashfs images, ...) are never
touched. tmpfs is the one exception, read into its own metrics (below).
Neither is a local filesystem that another mount covers — an NFS share
mounted over `/data`, or over a directory above it — since its path
now leads to the mount on top — nor one whose path passes through a network,
FUSE or autofs mount, since looking the path up walks that mount. An agent in a
chroot whose mount table omits the mount holding its root samples nothing, since
that mount's type is unknown. Each skipped filesystem is logged with the
reason: as a warning when skipping starts, at debug when another is skipped
while some already are, and at info when every candidate resolves again. A `statvfs` on a `hard` network mount
blocks until the server answers, with no timeout the agent can set, and one on
an autofs trigger starts a mount attempt; local filesystems answer from kernel
state without a network round trip (ext4 and XFS from superblock counters,
btrfs after its own space accounting), which is what bounds the sweep. Network
mounts stay out of scope until there is demand for them (#1202).

Occupancy moves slowly, so sweeps are throttled and run off the scrape/TTL
sample cycle: at most once per `interval` the sampler dispatches the sweep to a
blocking thread pool and returns immediately; the gauges keep their last value
between sweeps. The cadence defaults to 60s and is configurable via `interval`
in `[samplers.filesystem]`. A scrape arriving up to 50ms early counts as due, so
timer jitter does not make a consumer polling at `interval` miss readings.
Measured cost (release, 87-line mount table, 3
local filesystems): a 330–570 µs sweep once per interval, most of it the
kernel generating the mount table; `refresh()` on the scrape path is 0–8 µs.

On macOS, see [Filesystem on macOS](#filesystem-on-macos).

`filesystem_available` is the number `df` reports as available and the one to
alert on; `filesystem_free` also counts the blocks reserved for the superuser.
Inode exhaustion is the other way a disk fills, and comes from the same call.

`filesystem_readonly` is 1 while the filesystem as a whole is read-only: its
superblock is read-only, which a read-only mount or a btrfs forced read-only
sets, or ext4 has gone emergency read-only after an error. Current ext4 marks
that with `emergency_ro` in the superblock options instead of setting the
superblock flag, so both are checked. It does not say why; whether a 1 is a
read-only mount or an error is for the operator to judge. Filling up does not
set it — writes to a full filesystem fail with `ENOSPC` while it stays writable
— and a read-only bind of a writable filesystem reads 0, because the filesystem
is still writable through its other mounts. An XFS shutdown sets neither
signal, so 0 does not prove the filesystem is writable.

`block_device` is the kernel's name for the filesystem's partition or mapped
device, such as `nvme0n1p5` or `dm-0`, not the drive. It does not match
`drivehealth`'s `device` label for the same disk (#1217). ZFS datasets and btrfs have no
block device and carry no `block_device`; `devnum` is always present.

| Metric | Description | Metadata |
|--------|-------------|----------|
| `filesystem_total` | Size of the filesystem in bytes | `mount`, `fstype`, `devnum` (major:minor), `block_device` (when block-backed) |
| `filesystem_free` | Unallocated bytes, including the superuser reserve | `mount`, `fstype`, `devnum`, `block_device` |
| `filesystem_available` | Bytes an unprivileged process can still write | `mount`, `fstype`, `devnum`, `block_device` |
| `filesystem_inodes_total` | Inodes the filesystem reports it can hold; absent on btrfs and vfat, which report no inode limit | `mount`, `fstype`, `devnum`, `block_device` |
| `filesystem_inodes_free` | Free inodes | `mount`, `fstype`, `devnum`, `block_device` |
| `filesystem_readonly` | 1 when the filesystem is read-only as a whole: superblock `ro`, or ext4 `emergency_ro` | `mount`, `fstype`, `devnum`, `block_device` |
| `filesystem_errors` | ext4 only: errors recorded in the superblock (sysfs `errors_count`), persisting until e2fsck clears them; absent on other types | `mount`, `fstype`, `devnum`, `block_device` |
| `filesystem_written_bytes` | ext4 only: bytes written to the block device over the filesystem's lifetime, journal included (sysfs `lifetime_write_kbytes`); a counter, so its rate is the filesystem's write bandwidth on the device; absent on other types | `mount`, `fstype`, `devnum`, `block_device` |

The two ext4 series come from `/sys/fs/ext4/<block_device>/`, read on the same
sweep. `errors_count` is the count the superblock persists (`s_error_count`),
so it survives a remount and a reboot and is cleared only by `e2fsck`; a
non-zero value says the filesystem has hit an error since its last check, and a
step says one just happened, whether or not `errors=remount-ro` then set
`filesystem_readonly`. `lifetime_write_kbytes` is the superblock's persisted
write total plus the device's write sectors since mount, so it counts every
write the filesystem issued, journal commits included; against the bytes
applications wrote it is the filesystem's term of write amplification. Both are
sysfs text reads on the 60 s off-cycle sweep, the same principle 15 exception
the sweep itself received, and they work on kernels the ext4 BPF samplers
cannot run on.

**tmpfs.** A tmpfs mount holds its files in memory, and meminfo counts the
resident pages in `memory_shmem` without saying where. The same sweep reads
every visible tmpfs mount with the same `statvfs`, answered from the mount's
own counters, and publishes its use and limits as `filesystem_tmpfs_*`,
labeled `mount`, `fstype` and `devnum`. They are kept out of
`filesystem_total` and its siblings because a tmpfs size is a limit on memory, by default half of RAM, and not capacity on a
device: two default tmpfs mounts on a 251 GB host would add 251 GB to a sum of
disk capacity. `filesystem_tmpfs_used` counts a mount's pages whether resident
or swapped out (`shmem_statfs` reports allocated blocks), while `Shmem` drops a
page when it goes to swap, so used is resident plus swapped and only the
resident part is in `memory_shmem`. `memory_shmem` minus
`sum(filesystem_tmpfs_used)` is what Shmem holds outside the visible tmpfs
mounts: SysV shared memory, shared anonymous mappings, memfd files and GPU
driver (DRM/GEM) buffers, which live on kernel-internal mounts that no mount
table lists, plus tmpfs mounts in other mount namespaces or
over the cap. POSIX shared memory (`shm_open`) is files in `/dev/shm` and is
counted there. When tmpfs pages are swapped out the difference can be
negative. A
tmpfs mounted with `size=0` has no limit and reports no usage, so its byte
series are absent, and likewise its inode series with `nr_inodes=0`. ramfs is
not read: `statvfs` on it reports nothing. hugetlbfs pages are in
`memory_hugetlb`.

tmpfs mounts appear and go with logins (`/run/user/<uid>`), services (systemd's
`/run/credentials/<unit>` mounts) and containers (one `/dev/shm` per Docker
container, one per pod volume under Kubernetes), and each is its own series.
They are capped at 64, apart from the 256 local filesystems, so they never take
a local filesystem's place. Over the cap, the mounts with the fewest path
components are placed first, so `/tmp`, `/dev/shm` and `/run` come before a
container's mounts, and a mount once placed keeps its series until it is
unmounted. The first mount left out is logged as a warning, changes in the
number at debug, and fitting again at info, so a host whose containers churn
does not warn every sweep. A tmpfs mount whose path passes through a network,
FUSE or autofs mount is skipped like a local filesystem there.

Each sweep logs at debug level `filesystem: sweep published <n>/<m>
filesystem(s) (<l> local, <t> tmpfs selected; <l> local, <t> tmpfs over the
cap) in <us> us (read <us> us, parse <us> us, statvfs+publish <us> us)`.

| Metric | Description | Metadata |
|--------|-------------|----------|
| `filesystem_tmpfs_used` | Bytes of files in the tmpfs mount, resident or swapped out; the resident part is in `memory_shmem`; absent with no size limit | `mount`, `fstype`, `devnum` |
| `filesystem_tmpfs_size` | The mount's size limit in bytes (`size=`); a limit only, not memory held | `mount`, `fstype`, `devnum` |
| `filesystem_tmpfs_inodes_used` | Files, directories and links on the mount; absent with no inode limit | `mount`, `fstype`, `devnum` |
| `filesystem_tmpfs_inodes_total` | The mount's inode limit (`nr_inodes=`) | `mount`, `fstype`, `devnum` |

#### Filesystem on macOS

On macOS the sampler lists the mounts with `getfsstat(MNT_NOWAIT)`,
unprivileged, and samples those that are local (`MNT_LOCAL`), report a
nonzero size, and are not `devfs`, `autofs` or macFUSE: APFS and HFS+ volumes,
including the system's hidden volumes under `/System/Volumes`, and mounted
disk images. Network mounts are left out.

The counters `getfsstat(MNT_NOWAIT)` returns are the ones each mount's last
refresh left (a `statfs`, or a `getfsstat` without `MNT_NOWAIT`, by any
process), so on a volume nothing else reads they can be hours old. Each
selected volume is therefore read again with `statfs` and `getattrlist` on its
mount point, and a reading where either call reports a device other than the
listed one, because the mount was replaced or unmounted, is dropped. A
`getattrlist` that fails leaves only `filesystem_volume_used` unset. Each call
looks the path up, which walks every mount above it, so a volume mounted
beneath a network, autofs or macFUSE mount is skipped. The sweep runs on a
blocking thread at most once per `interval` (60s by default), with the same
50ms allowance for an early scrape as on Linux; one still running after three
intervals is logged as a warning. With 10 volumes,
`getfsstat` and the `statfs` and `getattrlist` calls took 36 µs in a debug
build, 12 µs of it `getattrlist`.

`filesystem_total`, `filesystem_free`, `filesystem_available`,
`filesystem_inodes_total`, `filesystem_inodes_free` and `filesystem_readonly`
are set, with the same labels as on Linux: `devnum` is the `major:minor` of the
volume's device node and `block_device` its BSD name, such as `disk3s5`.
`filesystem_readonly` is the mount's `MNT_RDONLY` flag, so the sealed system
volume at `/` reads 1. `filesystem_errors`, `filesystem_written_bytes` and the
`filesystem_tmpfs_*` series are not set.

The volumes of an APFS container share its space. A volume without a quota or
reserve reports the container's size as its total and the container's free
space as its free and available bytes, so total minus free is the space used
in the whole container, not by the volume. The volume's own use is
`getattrlist(ATTR_VOL_SPACEUSED)`, the number `df` reports as used, published
as `filesystem_volume_used`. HFS+, FAT and exFAT volumes report it as total
minus free. APFS reports an inode total that moves with free space.

| Metric | Description | Metadata |
|--------|-------------|----------|
| `filesystem_volume_used` | Bytes the volume itself uses (`ATTR_VOL_SPACEUSED`); macOS only | `mount`, `fstype`, `devnum`, `block_device` |

## XFS

Metrics from inside XFS, between the syscall and the device.

### xfs_stats

XFS's own per-mount counters, read from `/sys/fs/xfs/<block_device>/stats/stats`
(the same numbers `/proc/fs/xfs/stat` sums over mounts): the log, log space,
the AIL pusher, transactions, the inode cache, the allocator, directories,
file I/O and the metadata buffer cache. No probes: XFS maintains these at
event rate itself, and counting the same events in BPF would cross about 5.6
hooks per fsync (measured in `docs/journal/2026-09-29-xfs-samplers.md`) for
numbers the kernel already has. What the file cannot say, how long a
transaction waited for log space or a log force took and which cgroup waited,
is the planned `xfs_log` BPF sampler's job.

One read of the file costs about 160 µs, so the sweep runs off the scrape
cycle on the blocking pool at most once per `interval` (default 1 s,
`[samplers.xfs_stats]`); the counters keep their last values between sweeps. A
scrape arriving up to 50ms early counts as due, so timer jitter does not make a
consumer polling at `interval` miss a sweep and see the next delta cover two
intervals.

Every series is per mount, labeled `mount`, `fstype`, `devnum` and
`block_device` exactly as the `filesystem` and ext4 samplers label the same
mount, through the same slot registry, so the three join. A mount that is
not XFS has no series here, and a host with no XFS mount has no table; a
kernel whose file lacks a line or field leaves that counter absent. Field
names below are the kernel's `xfsstats` (`fs/xfs/xfs_stats.h`). Every field
but the byte counts is a 32-bit counter in the kernel, so a busy mount wraps
one eventually (`xfs_log_blocks_written` after 2 TiB of log writes,
`xfs_file_calls` after 4.29 billion calls); a wrap reads as a counter reset,
the same as a remount.

| Metric | Description | Metadata |
|--------|-------------|----------|
| `xfs_log_writes` | Log writes (`log/writes`) | `mount`, `fstype`, `devnum`, `block_device` |
| `xfs_log_blocks_written` | 512-byte blocks written to the journal (`log/blocks`); ×512 is the journal's share of device writes | `mount`, ... |
| `xfs_log_iclog_stalls` | Log writes that waited for a free in-core log buffer (`log/noiclogs`) | `mount`, ... |
| `xfs_log_forces` | Log forces, the synchronous flush an fsync demands (`log/force`) | `mount`, ... |
| `xfs_log_force_sleeps` | Forces that waited for a log write to complete (`log/force_sleep`); a synchronous force sleeps once for its own write, and a second sleep per force is a wait on the previous in-core log buffer, that is on another caller's commit | `mount`, ... |
| `xfs_log_space_requests` | Transactions that reserved log space (`push_ail/try_logspace`) | `mount`, ... |
| `xfs_log_space_sleeps` | Transactions that slept for log space (`push_ail/sleep_logspace`); any rate means the log is too small or too slow for the write rate | `mount`, ... |
| `xfs_ail_pushes` | AIL push attempts (`push_ail/pushes`) | `mount`, ... |
| `xfs_ail_push_items` | Items the pusher visited, by outcome (`push_ail/success`, `pushbuf`, `pinned`, `locked`, `flushing`) | `outcome={success,pushbuf,pinned,locked,flushing}`, `mount`, ... |
| `xfs_ail_push_restarts` | Pushes that restarted after too many pinned or locked items (`push_ail/restarts`) | `mount`, ... |
| `xfs_ail_flushes` | Pushes that forced the log because everything was pinned (`push_ail/flush`) | `mount`, ... |
| `xfs_transactions` | Transactions committed (`trans/sync`, `async`, `empty`) | `kind={sync,async,empty}`, `mount`, ... |
| `xfs_inode_cache_lookups` | Inode-cache lookups by outcome (`ig/found`, `missed`, `frecycle`, `dup`); a miss reads the inode from disk on the calling thread | `outcome={found,missed,recycled,duplicate}`, `mount`, ... |
| `xfs_inode_reclaims` | Inodes reclaimed from the cache (`ig/reclaims`) | `mount`, ... |
| `xfs_extents` | Extents allocated and freed (`extent_alloc/allocx`, `freex`) | `op={allocated,freed}`, `mount`, ... |
| `xfs_extent_blocks` | Blocks allocated and freed (`extent_alloc/allocb`, `freeb`); allocated blocks over allocated extents is the mean extent length | `op={allocated,freed}`, `mount`, ... |
| `xfs_directory_ops` | Directory operations (`dir/lookup`, `create`, `remove`, `getdents`) | `op={lookup,create,remove,getdents}`, `mount`, ... |
| `xfs_file_calls` | Write and read calls into XFS (`rw`) | `op={write,read}`, `mount`, ... |
| `xfs_file_bytes` | Bytes written into and read from XFS (`xpc/write_bytes`, `read_bytes`) | `op={written,read}`, `mount`, ... |
| `xfs_buffer_lookups` | Metadata buffer lookups (`buf/get`) | `mount`, ... |
| `xfs_buffer_creates` | Buffers created on a lookup that found none (`buf/create`) | `mount`, ... |
| `xfs_buffer_lock_waits` | Lookups that waited for the buffer lock (`buf/get_locked_waited`) | `mount`, ... |
| `xfs_buffer_busy_locks` | Trylocks that found the buffer busy (`buf/busy_locked`) | `mount`, ... |
| `xfs_buffer_misses` | Lookups that missed the cache (`buf/miss_locked`) | `mount`, ... |
| `xfs_buffer_reads` | Buffers read from the device (`buf/get_read`), the synchronous metadata reads of a cold buffer cache | `mount`, ... |

### xfs_log

BPF sampler that times the two places a thread blocks on the XFS log, per
filesystem and per cgroup: waiting for log space (a transaction reservation
that found the log full, `xfs_log_grant_sleep` to `xfs_log_grant_wake` on the
same thread) and forcing the log (the synchronous log write an fsync waits
for, `fentry`/`fexit` on `xfs_log_force` and `xfs_log_force_seq`). It also
counts transactions that found the CIL over its hard limit (`xfs_log_cil_wait`;
a count only, since nothing traces that wake). The start timestamp lives in
task local storage, one slot per pair, so a force that sleeps for log space
inside it keeps both timings.

The counts here duplicate two fields `xfs_stats` reads from sysfs and equal
them per mount: `xfs_log_waits{wait="space"}` is `xfs_log_space_sleeps`
(both are incremented per trip through the grant wait loop) and
`xfs_log_waits{wait="force"}` is `xfs_log_forces` (each force function counts
once at entry). What the stats file cannot carry is how long anyone waited and
which cgroup did; that is what this sampler adds. `xfs_log_wait_time /
xfs_log_waits` is the mean per mount. The `cgroup_*` series exist only with
`cgroup_attribution = true` in the sampler's section (or `[defaults]`): the
per-cgroup path is about half the end hook's cost (as measured on
`ext4_ops`, the same shape), so it is off by default and removed from the
loaded program when off.

**Opt-in.** The force pair runs on every fsync, so this costs on the request
path; the journal entry (`docs/journal/2026-09-29-xfs-samplers.md`) has the
bench. It is one of the samplers the `[defaults]` section never turns on
(with `ext4_ops`, `gpu_amd_pmu` and `memory_pagecache`): enable it with
`[samplers.xfs_log] enabled = true`.

Kernel support: task local storage became usable from tracing programs in
5.12, and attaching to XFS's tracepoints and functions needs XFS's BTF (vmlinux
if built in, module BTF from 5.11 if a module), so the floor is 5.12 with XFS
loaded. The fsync path's force is `xfs_log_force_seq` from 5.13 and
`xfs_log_force_lsn` before; the sampler loads whichever the kernel's BTF has,
and on a kernel with neither the fsync-path forces are not timed. On an older
kernel, or a host with no XFS, `rezolus status` shows the sampler unsupported
rather than failed. A kernel without `xfs_log_cil_wait` in BTF reads 0 for the
CIL count. On aarch64 without ftrace direct calls (before 6.4) fentry cannot
attach to the force functions: the force series read 0 and the log-space and
CIL series are recorded. Each hook left out is named in `rezolus status`, which
shows the sampler unsupported.

| Metric | Description | Metadata |
|--------|-------------|----------|
| `xfs_log_wait_latency` | Distribution of the time a thread was blocked on the log, by wait: `space` is one grant sleep, `force` is one log force entry to return (a force without `XFS_LOG_SYNC`, as inode unpinning issues, returns once the write is issued and sits in the low tail) | `wait={space,force}`, `unit=nanoseconds` |
| `xfs_log_waits` | Log waits completed: grant sleeps, forces, and CIL-full waits (count only) | `wait={space,force,cil}`, `mount`, `fstype`, `devnum`, `block_device` |
| `xfs_log_wait_time` | Nanoseconds threads were blocked, summed, by wait; over `xfs_log_waits` it is the mean | `wait={space,force}`, `mount`, ... |
| `cgroup_xfs_log_waits` | Log waits by the waiting thread's cgroup | `wait={space,force}`, `name` |
| `cgroup_xfs_log_wait_time` | Nanoseconds a cgroup's threads were blocked on the log, summed: time request threads were held by a full log or by durability | `wait={space,force}`, `name` |

## GPU

Metrics related to GPU performance. These metrics provide visibility into GPU
resource utilization, power consumption, and operational characteristics. They
can be helpful for monitoring GPU-accelerated workloads, optimizing resource
allocation, and identifying performance bottlenecks in GPU-intensive
applications.

### gpu_nvidia

Produces various NVIDIA specific GPU metrics using NVML (NVIDIA Management
Library). These metrics give insights into GPU performance, memory usage, power
consumption, and thermal conditions.

| Metric | Description | Metadata |
|--------|-------------|----------|
| `gpu_memory` | The amount of GPU memory | `state={free,used}` |
| `gpu_pcie_bandwidth` | The PCIe bandwidth | `direction=receive` |
| `gpu_pcie_throughput` | The current PCIe throughput | `direction={receive,transmit}` |
| `gpu_power_usage` | The current power usage in milliwatts | |
| `gpu_energy_consumption` | The energy consumption in milliJoules | |
| `gpu_temperature` | The current temperature in degrees Celsius | |
| `gpu_clock` | The current clock speed for different GPU domains | `clock={compute,graphics,memory,video}` |
| `gpu_utilization` | The running average percentage of time the GPU was executing one or more kernels (0-100) | |
| `gpu_memory_utilization` | The running average percentage of time that GPU memory was being read from or written to (0-100) | |
| `gpu_encoder_utilization` | The percentage of NVML's sampling period the video encoder (NVENC) was busy (0-100) | |
| `gpu_decoder_utilization` | The percentage of NVML's sampling period the video decoder (NVDEC) was busy (0-100) | |
| `gpu_jpg_utilization` | The percentage of NVML's sampling period the JPEG engine (NVJPG) was busy (0-100) | |
| `gpu_ofa_utilization` | The percentage of NVML's sampling period the optical flow accelerator (OFA) was busy (0-100) | |
| `gpu_video_utilization_sampling_period` | The period NVML computed that engine's utilization over, in nanoseconds | `engine={encoder,decoder,jpg,ofa}` |
| `gpu_encoder_sessions` | The number of active encoder sessions | |
| `gpu_encoder_fps_average` | The trailing average frames per second of all active encoder sessions; absent when the session count is 0 | |
| `gpu_encoder_latency_average` | The average encode latency, in nanoseconds; absent when the session count is 0 | |

#### Video engines

The video engines (NVENC, NVDEC, NVJPG and OFA) are separate hardware from the
SMs, so `gpu_utilization`, which counts the time a kernel was resident, does
not measure how busy they are. On an NVIDIA L4 with driver 550, one unpaced
1080p H.264 stream read 12% `gpu_utilization` while NVENC encoded frames
decoded on the CPU (encoder 50%), 1% while NVDEC decoded (decoder 25%), and 2%
while the GPU did both.

Each refresh makes five NVML calls per GPU for them:
`nvmlDeviceGetEncoderUtilization`, `nvmlDeviceGetDecoderUtilization`,
`nvmlDeviceGetJpgUtilization`, `nvmlDeviceGetOfaUtilization` and
`nvmlDeviceGetEncoderStats`. On that L4 they added about 4.0 ms to a refresh
once the idle GPU had settled (48.6 to 52.7 ms), and about 2.5 ms while it was
transcoding (48.4 to 50.9 ms) (p50, built without LTO).

A query that gives no value (NVML returns `NOT_SUPPORTED`, the driver's NVML
library lacks the JPEG or optical-flow function, or any other error) leaves
its metrics absent for that sample; it is never recorded as 0. A GPU that
cannot be opened on a refresh has all of these metrics absent for that
sample. The startup line `GPU N does not support: ...` names each video query
NVML reported as unsupported, and a JPEG or optical-flow query the driver
lacks as `jpg_utilization (not in this driver)` or `ofa_utilization (not in
this driver)`. NVML documents the utilization queries as not supported on a
GPU with MIG enabled.

At startup the sampler asks `nvmlDeviceGetEncoderCapacity` about each encoder
type nvml-wrapper knows (H.264 and HEVC). That call returns the encoder's
current capacity as a percentage of its maximum (0-100), and `NOT_SUPPORTED`
when the device does not support the encoder type asked about. When every
type answers `NOT_SUPPORTED`, the GPU is taken to have no encoder: the
encoder metrics (`gpu_encoder_utilization`, its sampling period,
`gpu_encoder_sessions`, `gpu_encoder_fps_average` and
`gpu_encoder_latency_average`) stay absent, the refresh does not make the two
encoder calls (three calls per GPU instead of five), and the startup line
names `encoder (no H.264 or HEVC encoder)`. Any other answer, a capacity of 0
or an error included, changes nothing. This follows NVML's documentation and
has not been checked on a GPU without an encoder; an NVIDIA L4 answers a
capacity of 100 for H.264 and HEVC. NVML documents nothing equivalent for the
decoder, JPEG or optical-flow engines.

Apart from that probe, a 0 is what the engine answered, and NVML gives no
way to tell a GPU that has no such engine but answers 0 from an idle one.
Read a flat 0 for the decoder, JPEG or optical-flow engine on a part without
that engine as unknown, not as idle.

Each utilization is the percentage of NVML's own sampling period, which NVML
chooses and reports with the value; it is recorded as
`gpu_video_utilization_sampling_period{engine}`, in nanoseconds. It need not
equal the sampling interval. When it is shorter, the reading covers only part
of each interval and a burst between two readings is missed; when it is
longer, consecutive readings overlap and can repeat a value. An NVIDIA L4 with
driver 550 reported 200 ms for all four engines, both idle and while encoding
or decoding.

NVML defines `gpu_encoder_fps_average` as the trailing average FPS of all
active sessions, and `gpu_encoder_latency_average` as the encode latency in
microseconds (recorded here in nanoseconds), without saying what it averages
over. On an NVIDIA L4 encoding one unpaced stream at 439 fps, the average
latency NVML returned cycled between about 0.3 and 9.7 s, so do not read it as
the time to encode one frame. NVML does not say what either reads with no
session; both are absent when `gpu_encoder_sessions` is 0.
`nvmlDeviceGetEncoderStats` covers NVENC only; NVML has no decoder equivalent.

### gpu_intel_pmu

Produces Intel GPU metrics from the i915 PMU via `perf_event_open`, the same
data source `intel_gpu_top` reads. Covers both integrated GPUs and discrete Arc
cards: each GPU registers its own PMU, which the sampler discovers from sysfs
along with the engine set that GPU actually exposes (a discrete card has a
compute engine; an integrated GPU typically does not). All events for a GPU are
opened as one perf group, so a single read returns every counter with no skew
between engines.

Requires `CAP_PERFMON` (or `kernel.perf_event_paranoid` <= 2).

The PMU values are **cumulative counters**, so the interesting quantities are
rates:

- `rate(gpu_engine_busy_time) * 100` — engine utilization, in percent.
- `rate(gpu_frequency_sample)` — average frequency in MHz over the interval.
  The driver accumulates one MHz sample per tick while the GT is awake, so this
  is a running sum rather than an instantaneous gauge; a single reading carries
  no meaning without its predecessor.

VRAM is the exception: it is a gauge in bytes, from the DRM query ioctl rather
than the PMU.

| Metric | Type | Description | Metadata |
|--------|------|-------------|----------|
| `gpu_engine_busy_time` | counter | Nanoseconds an engine spent executing work | `id`, `device`, `type`, `engine`, `engine_class={render,copy,video,video-enhance,compute}` |
| `gpu_frequency_sample` | counter | Cumulative sum of frequency samples in MHz; `rate()` yields average MHz | `id`, `device`, `type`, `frequency={actual,requested}` |
| `gpu_memory` | gauge | The amount of GPU device memory (VRAM), in bytes | `id`, `device`, `type`, `state={used,free}` |

The `device` label is the GPU's PCI address (e.g. `0000:04:00.0`) for a discrete
card, or `integrated` for an integrated GPU; prefer it over `id` when joining
across restarts. `type` is `discrete` or `integrated`, which is the quickest way
to separate an Arc card from the iGPU on a host that has both.

`gpu_memory` uses the same name and units as the AMD and NVIDIA samplers, so
cross-vendor dashboards work unchanged. It is **discrete-only**: an integrated
GPU has no device-local memory region, so it publishes no VRAM series rather
than passing host RAM off as VRAM. VRAM comes from the DRM
`QUERY_MEMORY_REGIONS` ioctl and needs `CAP_PERFMON` — without it the kernel
reports all memory as unallocated, so the sampler suppresses the series rather
than publishing a misleading "0 used".

Pair busy time with frequency when interpreting load. The PMU reports engine
**occupancy, not efficiency**: an engine reading 100% busy had work queued,
which does not mean the EUs were saturated. Frequency separates "busy but
downclocked" from genuinely saturated. EU-level detail needs the separate i915
perf/OA interface, which this sampler does not use.

Deliberately not collected, though the PMU exposes them: `<engine>-wait` and
`<engine>-sema` (why an engine stalled — a debugging question rather than a load
one), and `rc6-residency`, `software-gt-awake-time` and `interrupts` (power-state
and IRQ accounting). GPU temperature and energy are available from the i915
hwmon node but are not collected here either. `gpu_memory_utilization` and
`gpu_pcie_throughput` are not available on Intel at all — there is no
memory-controller or PCIe counter in this PMU.

### Cadence

This sampler reads on its own interval (`[samplers.gpu_intel_pmu] interval`,
default 1s) rather than on the scrape cycle, serving cached values in between.
A grouped `read(2)` on an i915 perf fd is not an mmap load — it takes a driver
lock and samples each event, plus ~5.4 us for the VRAM ioctl — so driving it at
the snapshot-TTL rate would burn CPU for values that move on the order of
seconds. Measured end to end on a host with two Intel GPUs (an Arc A770 and an
integrated GPU, 11 engines and 4 frequency counters between them): 40-66 us per
sweep in a release build. Reads are dispatched via `spawn_blocking`; the
on-cycle cost is a try-lock and a time check.

The read cadence admits a scrape arriving up to 50ms early. Without that
tolerance, a consumer scraping at the same period as `interval` — the common
case, since both default to 1s — has roughly every other scrape rejected by
timer jitter, and the exported cumulative counters then alternate between an
unchanged value and one that jumped two intervals' worth. That differentiates
to double the true rate with no gap to indicate a dropped sample: an A770 held
at a steady 2400 MHz recorded as 4800. Measured before the fix, two thirds of
samples in a 155-second capture were stale repeats.

The sweep is bracketed by three acquisition groups rather than one
(`gpu_intel_pmu_engines`, `gpu_intel_pmu_devices` and `gpu_intel_pmu_memory`).
It is a single read section, but a group's member set applies to every metric
tagged with it, and these metrics have three member sets: per-engine entries
are indexed by a GPU-major engine index, frequency entries by GPU id, and
`gpu_memory` entries by the ids of the GPUs that report VRAM. One shared group
would declare each engine index as a GPU id as well, publishing all-zero
`gpu_frequency_sample` series for GPU ids that do not exist. Each group's
window covers the whole sweep. A sweep in which no GPU's VRAM read succeeded
leaves `gpu_intel_pmu_memory`'s window where it was.

Note that this PMU reports engine **occupancy, not efficiency** — a busy engine
had work queued, which does not mean its execution units were saturated. Pair
busy time with frequency to distinguish "busy but downclocked" from genuinely
saturated. EU-level detail requires the separate i915 perf/OA interface, and
there is no VRAM bandwidth counter in this PMU.

### gpu_amd_sysfs

AMD APU telemetry from `/sys/class/drm/card*/device/gpu_metrics` and
`pp_dpm_fclk`. It needs only the amdgpu driver, so it covers an APU host with
no ROCm. amdgpu's `hwmon` voltages, power and edge temperature come from
[hw_sensors](#hardware-sensors).

| Metric | Description | Labels |
|--------|-------------|--------|
| `gpu_clock` | Clock speed in Hz; `fabric` is the current DPM level | `clock={graphics,compute,memory,soc,fabric}` |
| `gpu_power_usage` | Socket power in milliwatts, including the CPU cores | |
| `gpu_rail_power` | Rail power in milliwatts | `rail={vdd,soc}` |
| `gpu_temperature` | Temperature in degrees Celsius | `sensor={graphics,soc}` |
| `gpu_utilization` | Graphics engine busy percentage | |
| `gpu_throttle_status` | The firmware's throttle status bitmask | |

A GPU is read only if its `gpu_metrics` is format v2.1, the only format
checked against a capture (a Radeon 780M, SMU 13.0.4). A discrete card, or an
APU on a newer format, is left out. It is named in the unsupported reason when
no card is kept, and at debug level otherwise. A GPU that is resetting when
the agent starts is kept and read once the reset ends; one whose format then
turns out not to be v2.1 logs one warning and stays unread, holding its id.
A runtime-suspended GPU is left out. amdgpu suspends only discrete cards, which
this sampler does not read.

The sampler reports unsupported when `gpu_amd_smi` is enabled and ROCm SMI
finds a GPU, because both number GPUs from 0 under `vendor="amd"` and every
shared series would be doubled by a `sum by (id, vendor)`. Set
`[samplers.gpu_amd_smi] enabled = false` to use this sampler on such a host.

The clock, activity and power fields are named `average_*`, but the driver
fills most of them from unfiltered firmware fields and the firmware's update
period is not exposed, so a limit that lasts a moment can show as a small dip
or not at all. `gpu_power_usage` is a 16-bit milliwatt field and cannot report
above 65.5 W. `compute` and `graphics` are the same clock. `vdd` is the
`average_gfx_power` field, which SMU 13.0.4 fills from the VDD rail, and it
carries more than the graphics engine.

`gpu_throttle_status` is published raw because its bits are defined per SMU
firmware. On SMU 13.0.4 (`smu13_driver_if_v13_0_4.h`), bit 0 is SPL, 1 FPPT,
2 SPPT, 3 SPPT_APU, 4 THM_CORE, 5 THM_GFX, 6 THM_SOC, 7 TDC_VDD, 8 TDC_SOC,
9 PROCHOT_CPU, 10 PROCHOT_GFX, 11 EDC_CPU and 12 EDC_GFX.

### Cadence

This sampler reads on its own interval (`[samplers.gpu_amd_sysfs] interval`,
default 1s), dispatched via `spawn_blocking`, and serves cached values in
between. A scrape arriving up to 50ms early counts as due, so timer jitter does
not make a consumer polling at the interval miss readings. On a Radeon 780M a
`gpu_metrics` read took about 0.3 ms, 2.3 ms at worst, and a `pp_dpm_fclk` read
about 0.04 ms, 0.5 ms at worst.

### gpu_apple

Produces the Apple silicon GPU's utilization, clock and power from IOReport,
the private framework `powermetrics` reads. It needs no privileges. On an
Intel Mac, or a macOS release without IOReport, it reports itself unsupported.
Every metric carries `vendor="apple"` and `id="0"`.

| Metric | Type | Description | IOReport source |
|--------|------|-------------|-----------------|
| `gpu_utilization` | gauge | Percentage of time in a performance state, rather than `OFF`, since the previous refresh (0-100) | `GPU Stats` / `GPU Performance States` / `GPUPH` |
| `gpu_clock` | gauge | Average frequency in Hz over the time in a performance state since the previous refresh; 0 when the GPU was off throughout. `clock="graphics"` | the same residencies, with the device tree's `voltage-states9` frequency table |
| `gpu_power_usage` | gauge | Average power in milliwatts since the previous refresh | `Energy Model` / `GPU Energy` |
| `gpu_energy_consumption` | counter | Energy in millijoules since boot | `Energy Model` / `GPU Energy` |

`GPUPH` counts the 24 MHz system-counter ticks the GPU has spent in `OFF` and
in each performance state `P1`, `P2`, ...; state `P<k>` runs at entry `k` of
`voltage-states9`. A machine whose state count differs from that table's
length is not supported, and only the first `GPUPH` channel is read.
`GPU Energy` is the channel `cpu_power` publishes as `cpu_igpu_energy`.

The three gauges average over the time since the last refresh that published
them, whichever consumer made it. A refresh less than 200 ms after that one,
or one in which IOReport counted no residency, publishes nothing and stamps no
window, so the gauges always cover at least 200 ms. `GPU Energy` advances
about every 15 ms on an M4 Max, which is 7.5% of 200 ms; `rate()` of
`gpu_energy_consumption` over a longer window reads power more closely.

On an M4 Max, against `powermetrics --samplers gpu_power` over 10-second
phases of a Metal compute load at 0%, 5%, 20%, 50% and 100% duty, phase means
excluding each phase's first and last second agreed within 0.35 percentage points
of utilization, 3.1% of power and 2.1% of clock.

## Memory

Metrics related to system memory usage.

### memory_cgroup

Samples Linux cgroup v2 memory accounting under `/sys/fs/cgroup`. Explicitly
opt in with `[samplers.memory_cgroup] enabled = true`; `[defaults] enabled`
does not enable this sampler. The configurable interval defaults to `"60s"`:

```toml
[samplers.memory_cgroup]
enabled = true
interval = "60s"
```

Reads run on a blocking worker independently of the scrape cadence; snapshots
retain the previous observation and its acquisition window between reads.
The first scrape dispatches a read immediately; the cadence of later reads is
described below.
This is useful for memory trends and leak detection, but can miss short spikes
and cgroups created and destroyed between sweeps. Discovery and deletion are
also observed only on a sweep. A shorter interval trades collection cost for
finer time resolution.

The agent caches each completed acquisition across both wide snapshots and
long-format stream builds. Binary snapshots also reuse the group's encoded
MessagePack bytes. Full `/metrics/binary` responses still include up to 38
series per cgroup and copy/transmit the entire schema; caching reduces CPU
cost, not the size of that endpoint's response. The native stream sends
schemas/occupants as needed and deduplicates unchanged acquisition windows.
The sampler remains opt-in because collection, retained state, and full
snapshot exports add overhead. See the
[design notes and measurements](journal/2026-10-23-cgroup-memory.md).

Cgroup v1 and the hierarchy root are not supported. The memory controller
must be available; Rezolus does not enable controllers or change limits.

| Metric | Type | Unit | Description |
|--------|------|------|-------------|
| `cgroup_memory_usage` | Gauge | bytes | `memory.current`: all memory charged to the cgroup and its descendants, including page cache, kernel and socket memory |
| `cgroup_memory_swap_usage` | Gauge | bytes | `memory.swap.current`: swap usage, including descendants |
| `cgroup_memory_stat` | Gauge | bytes | Byte-valued `memory.stat` fields, distinguished by `kind` |
| `cgroup_memory_max` | Gauge | bytes | `memory.max`: the hard limit, or -1 when it is `max` (no limit) |
| `cgroup_memory_high` | Gauge | bytes | `memory.high`: the throttling threshold, or -1 when it is `max` (no threshold) |
| `cgroup_memory_events` | Counter | events | `memory.events` fields, distinguished by `kind`, including descendants |

All series carry `name`, the same display name used by BPF cgroup metrics:
up to the last three path components, prefixed with `.../` for deeper paths.
Components use BPF's 63-byte bound and systemd `\x2d` decoding, so the shared
Cgroups selector matches both sources. The additional `path` label preserves
the full path relative to `/sys/fs/cgroup`, with a leading `/`; use it to
distinguish cgroups whose abbreviated names collide. `id` is the kernel's
cgroup id, the inode number of the cgroup's directory, so it is the same across
agent restarts. A cgroup removed and created again at the same path has a new
`id` and so becomes a new series. The BPF cgroup metrics' `id` is a different
number (a css id), so join the two families on `name`, not `id`.

Up to 4096 cgroups are tracked concurrently. Discovery runs each sweep; deleted
groups are removed and their slots reused. Above 4096, which cgroups are
tracked is arbitrary, and a warning is logged once per agent process. In a successful sweep, missing files,
unsupported fields, and failed individual reads yield absent values rather
than zeros; a cgroup discovered but gone before any of its files could be read
gets no series. If discovery fails or every attempted read fails, the entire
previous observation (values, labels, and window) remains unchanged. An empty
hierarchy is a successful sweep and removes the previous groups.

A sweep is dispatched only when a scrape finds the interval, less 50ms, elapsed
since the previous sweep was dispatched; the 50ms keeps timer jitter from making
a consumer polling at the interval miss readings. A sweep that finishes a full
interval or more after its dispatch is followed by an idle interval (less the
same 50ms) with no sweep, counted from its end.

The `kind` label includes `anon`, `file`, `kernel`, `shmem`, `sock`,
`kernel_stack`, `pagetables`, `sec_pagetables`, `percpu`, `vmalloc`,
`slab`, `slab_reclaimable`, `slab_unreclaimable`, `file_mapped`, `file_dirty`,
`file_writeback`, `anon_thp`, `file_thp`, `shmem_thp`, `active_anon`,
`inactive_anon`, `active_file`, `inactive_file`, `unevictable`, `swapcached`,
`zswap`, `zswapped`, and `hugetlb`, when exposed by the running kernel.
Page counts and event counters in `memory.stat` are excluded.

These are overlapping views, not additive buckets: `file` includes shared
memory/tmpfs (`shmem`), `kernel` includes slab/page tables/stacks, and dirty,
mapped, active/inactive, and huge-page fields describe subsets. There is no
standalone per-cgroup equivalent of the host's `Buffers` metric; file cache,
socket buffers, and kernel/slab accounting provide the relevant views.
Parent cgroups include their children, so do not sum ancestors and descendants.
The Cgroups dashboard plots memory only for individual selected cgroups to
avoid that double-counting. For example:

```promql
cgroup_memory_usage{name="/system.slice/example.service"}
cgroup_memory_stat{name="/system.slice/example.service",kind="anon"}
```

`cgroup_memory_events` has `kind` `low`, `high`, `max`, `oom`, `oom_kill` and
`oom_group_kill`, when exposed by the running kernel. They count events in the
cgroup and its descendants (`memory.events`, not `memory.events.local`), unless
cgroupfs is mounted with `memory_localevents`, in which case `memory.events`
counts the cgroup alone. As the
kernel's cgroup v2 documentation defines them: `low` counts reclaims of the
cgroup under high memory pressure while its usage was below `memory.low`;
`high` counts times its processes were throttled into direct reclaim because
usage passed `memory.high`; `max` counts times usage was about to pass
`memory.max`; `oom` counts times usage reached the limit and an allocation was
about to fail; `oom_kill` counts processes in the cgroup killed by any kind of
OOM killer; `oom_group_kill` counts group OOMs.
A limit of -1 must be filtered before dividing by it, for example usage
against the limit for cgroups that have one:

```promql
cgroup_memory_usage / (cgroup_memory_max > 0)
```

See the [kernel memory controller documentation](https://docs.kernel.org/admin-guide/cgroup-v2.html#memory-interface-files)
for precise accounting semantics. Sampling is not atomic across files, and
kernel accounting may lag allocations; breakdowns need not exactly match
`memory.current` at an instant.

### memory_edac

BPF sampler on the kernel's `ras:mc_event` tracepoint, which the EDAC core
fires for every memory error a memory controller's EDAC driver reports.
Counts errors per memory controller. Corrected-error counts that keep rising
are the usual early sign of a failing DIMM, and a burst of them costs CPU time
in the error handler. The BPF program runs only when an error is reported.
Each refresh also checks the 512 counter slots, and at most once per
`interval` rescans sysfs; that cost has not been measured. The sampler is on by
default.

Each report carries an error type and an error count; the sampler adds the
count, as the kernel adds it to the controller's `ce_count` or `ue_count`.
Types: `corrected` counts as corrected; `uncorrected`, `deferred` (AMD's
poisoned-but-not-yet-consumed) and `fatal` count as uncorrected; `info`
(a firmware informational record) is not counted, though the kernel's
`ue_count` includes it. With the EDAC core's `edac_mc_panic_on_ue` set, an
error of any type but corrected panics the host right after the event, and no
recording sees it.

The sampler's BPF program has not been loaded on a Linux host with an EDAC
driver, nor checked against a real memory error: its counting follows the
kernel source (`edac_raw_mc_handle_error()` in `drivers/edac/edac_mc.c` and
`enum hw_event_mc_err_type` in `include/linux/edac.h`) and is tested with
synthetic input only.

| Metric | Description | Metadata |
|--------|-------------|----------|
| `memory_errors_corrected` | Memory errors ECC corrected, summed by each report's error count, since the agent started | `controller=mcN`, `controller_name` |
| `memory_errors_uncorrected` | Memory errors ECC could not correct (uncorrected, deferred, fatal), since the agent started | `controller=mcN`, `controller_name` |

`controller` is the controller's sysfs name (`/sys/devices/system/edac/mc/mcN`)
and `controller_name` the driver's name for it (`mcN/mc_name`, for example
`Skylake Socket#0 IMC#0`), when sysfs has one. The DIMM is not recorded: the
event names it as a free-form string, and `edac-util` or the kernel log say
which DIMM a controller's errors came from.

What these metrics do not cover:

- **No EDAC driver.** A host with no EDAC driver bound has no
  `/sys/devices/system/edac/mc/mcN`, and the sampler reports itself
  unsupported and publishes no series: an absent series means no source, not
  zero errors. (With `snapshot_format = "v2"` a zero entry is omitted, so there
  an absent series can also mean no errors yet; `rezolus status` tells the two
  apart.) This is the usual case in a VM. The tracepoint exists on any
  kernel built with `CONFIG_RAS`, driver or not, so its presence says nothing.
  An EDAC driver is often a module udev loads after the agent starts, so the
  sampler waits for a controller to register and starts when one does.
- **Firmware-first servers.** Where firmware handles memory errors first
  (GHES), they reach `ras:mc_event`, the only tracepoint this sampler reads,
  through an EDAC driver. With `ghes_edac` bound they are counted. Without it,
  on x86 the kernel passes an error that has a physical address to the
  machine-check log (`mce:mce_record`), where an EDAC driver that decodes
  machine checks can still report it, unless the collector below holds it
  back; any other error is not counted. `ras:arm_event` and
  `ras:non_standard_event` do not carry standard memory error records.
- **Corrected errors the kernel's collector holds back (x86).** A kernel built
  with `CONFIG_RAS_CEC` runs the Corrected Errors Collector on the
  machine-check decode chain ahead of the EDAC drivers. It takes each
  corrected DRAM error that has a usable address, counts it against its 4 KiB
  page, and marks it handled; Intel EDAC drivers that decode machine checks
  (`skx_edac`, `i10nm_edac` and `sb_edac` among them) and AMD's decoder
  (`edac_mce_amd`, which feeds `amd64_edac`) then skip it, so `ras:mc_event`
  never fires for it. Only the error that takes a page to the collector's
  action threshold is passed on, and that page is soft-offlined. The threshold
  is 1023, so almost none is counted, except on Intel since Linux 6.1, where
  it is 2: a page's first corrected error is held back and its second counted
  (the page then goes offline). `/sys/kernel/debug/ras/cec/action_threshold`
  has the running kernel's value, and exists only where the collector runs.
  The collector ages its per-page counts every 24 hours. Such a host shows an
  active sampler with few or no corrected errors while its DIMMs correct
  errors; uncorrected errors, errors with no usable address, and EDAC drivers
  that are not on the machine-check chain (chipset polling drivers,
  `ghes_edac`, non-x86) are not affected. Boot with `ras=cec_disable` to send
  every corrected error to the EDAC driver; on a kernel also built with
  `CONFIG_RAS_CEC_DEBUG` (off by default), the collector's own count is the
  `CEs:` line of `/sys/kernel/debug/ras/cec/array`.
- **Errors before the agent started.** The counters start at zero; the
  kernel's sysfs `ce_count`/`ue_count` cover the time since the driver loaded.
- **Controllers registered later.** The sampler rescans sysfs at most once per
  `interval` (default 60s), and at once when a controller it has not labelled
  reports an error, so such a controller's series appear within a minute, or
  with its first error. In the second case the series starts at that error's
  count, so the chart, which plots increases, does not show that error; the
  counter does.
- **Drivers unbound after the start.** A controller's series stay, flat,
  and the sampler stays active when its driver is unloaded; it does not go
  back to unsupported. A slot's labels are set once, so a different
  controller registered later under the same `mcN` keeps the first one's
  `controller_name`.

### memory_meminfo

Memory utilization from /proc/meminfo. These metrics provide a view of system
memory usage, including total memory, free memory, and memory used for various
purposes (buffers, cache). They can be useful for monitoring memory pressure,
identifying potential memory leaks, and understanding how memory is being
utilized across the system.

| Metric | Description | Metadata |
|--------|-------------|----------|
| `memory_total` | The total amount of system memory | |
| `memory_free` | The amount of system memory that is currently free | |
| `memory_available` | The amount of system memory that is available for allocation | |
| `memory_buffers` | The amount of system memory used for buffers | |
| `memory_cached` | The amount of system memory used by the page cache | |
| `memory_dirty` | Page-cache memory dirtied and not yet written back (`Dirty`); what the writeback throttle acts on | |
| `memory_writeback` | Page-cache memory currently being written back (`Writeback`) | |
| `memory_active` | Memory on the active LRU list, reclaimed last (`Active(file)`, `Active(anon)`) | `kind={file,anon}` |
| `memory_inactive` | Memory on the inactive LRU list, reclaimed first (`Inactive(file)`, `Inactive(anon)`) | `kind={file,anon}` |
| `memory_unevictable` | Memory the kernel cannot reclaim (`Unevictable`) | |
| `memory_mlocked` | Memory locked with mlock (`Mlocked`) | |
| `memory_shmem` | tmpfs, shm and shared anonymous memory (`Shmem`); counted inside Cached | |
| `memory_mapped` | Page cache mapped into process address spaces (`Mapped`) | |
| `memory_anon` | Anonymous process memory (`AnonPages`) | |
| `memory_slab` | Slab allocator memory, reclaimable (`SReclaimable`) or not (`SUnreclaim`) | `kind={reclaimable,unreclaimable}` |
| `memory_kernel_reclaimable` | Kernel allocations reclaimable under pressure (`KReclaimable`) | |
| `memory_kernel_stack` | Kernel stacks (`KernelStack`) | |
| `memory_page_tables` | Process page tables (`PageTables`) | |
| `memory_percpu` | Per-CPU allocator memory (`Percpu`) | |
| `memory_swap_total` | Total swap (`SwapTotal`) | |
| `memory_swap_free` | Unused swap (`SwapFree`) | |
| `memory_swap_cached` | Swapped-out memory that is back in RAM with its swap slot still held (`SwapCached`) | |
| `memory_commit_limit` | Memory the overcommit policy allows to be committed (`CommitLimit`); enforced only with `vm.overcommit_memory=2` | |
| `memory_committed` | Memory committed to processes whether touched or not (`Committed_AS`) | |
| `memory_hugepages_anon` | Anonymous memory in transparent huge pages (`AnonHugePages`) | |
| `memory_hugepages_shmem` | Shared memory in transparent huge pages (`ShmemHugePages`) | |
| `memory_hugepages_file` | Page cache in transparent huge pages (`FileHugePages`) | |
| `memory_hugetlb` | Memory reserved for hugetlbfs pages of every size (`Hugetlb`); not in MemAvailable | |
| `memory_hugetlb_pages` | hugetlbfs pages of the default size (`HugePages_Total/Free/Rsvd/Surp`), in pages | `state={total,free,reserved,surplus}` |
| `memory_hardware_corrupted` | Memory retired after a hardware error (`HardwareCorrupted`); non-zero is a failing DIMM | |

A line the running kernel does not print (`HardwareCorrupted` without
`CONFIG_MEMORY_FAILURE`, the huge-page lines without the corresponding
config) leaves its gauge absent from the snapshot rather than at 0.

On macOS the sampler reads the `vm.page_*` and `vm.compressor` sysctls and
`hw.memsize` and `vm.swapusage`, unprivileged. It sets
`memory_total`, `memory_free`, `memory_available`, `memory_cached`,
`memory_anon`, `memory_swap_total` and `memory_swap_free`, and the macOS-only
gauges below; the rest are absent. `memory_free` excludes speculative pages,
as `vm_stat`'s "Pages free" does. `memory_cached` is the file-backed pages.
`memory_anon` omits anonymous pages on the per-CPU local queues, so
`vm_stat`'s "Anonymous pages" can read slightly higher.
`memory_available` has the Linux meaning, memory that can be handed out
without compressing or swapping anonymous memory: free, file-backed and
purgeable pages. `memory_active` and `memory_inactive` are absent because
macOS does not split those lists into file and anonymous pages.

| Metric | Description | Metadata |
|--------|-------------|----------|
| `memory_purgeable` | Unwired anonymous memory in objects marked volatile, which the kernel may discard without saving; counted in `memory_anon` and `memory_available` | |
| `memory_speculative` | File pages read ahead and not yet used; counted in `memory_cached` and `memory_available` | |
| `memory_compressed` | Compressed data the compressor holds in memory, in bytes; excludes segments swapped out and unused space within segments | |
| `memory_compressed_stored` | Uncompressed size of every page the compressor holds, including pages in segments swapped out (`vm_stat`'s "Pages stored in compressor") | |

The two compressor gauges cover different pages, so their ratio is not the
compression ratio. Each is set only when its sysctl is readable.

### memory_pagecache

BPF sampler on the page cache, per filesystem and optionally per cgroup:
buffered read calls and the bytes they ask for, pages filled by what the
filling task was doing, pages evicted, and mmap faults. Reads are one
`fentry` on `filemap_read` (`generic_file_buffered_read` before 5.12): no
`fexit`, no task storage, so a read pays one probe crossing. Fills are the
`mm_filemap_add_to_page_cache` tracepoint at the rate pages come in from the
device, each classified from the task's saved syscall number (a read
syscall, a write syscall, a page fault, or other; every fill is `other` on
kernels before 5.15, which lack `bpf_task_pt_regs`). Evictions are the
delete tracepoint; faults are `fentry` on `filemap_fault`. On aarch64 without
ftrace direct calls (before 6.4) fentry cannot attach: reads, read bytes and
faults read 0, so the hit ratio below is undefined there, and fills and
evictions are recorded. `rezolus status` then shows the sampler unsupported
and names the hooks left out.

**The hit ratio.** `pagecache_pages_added{reason="read"} × 4096 /
pagecache_read_bytes` is the fraction of bytes read that came from the
device, readahead included, so `1 −` that is the page-level hit ratio.
There is no per-call hit or miss and no latency by outcome: the design that
had them bracketed every read with an `fexit` and task storage
(`docs/journal/2026-09-29-pagecache-hit-ratio.md`), and this one keeps the
read path to a single `fentry`.

**Opt-in.** The read hook runs on every buffered read call. It is one of the
samplers the `[defaults]` section never turns on: enable it with
`[samplers.memory_pagecache] enabled = true`. `cgroup_attribution = true`
adds the per-cgroup series at the cost measured for `ext4_ops`.

Per filesystem means the slot registry's mounts (ext4, ext3, ext2, ocfs2,
xfs): every other filesystem, and the block devices' own page cache (inode
tables and directory blocks read through the buffer cache), lands in
`mount="other"`. A large folio counts as its pages on every kernel with
folios, wherever that kernel keeps the order. Read bytes are what each call
could return, clamped at end of file, so a `cat` of a 4 KiB file counts 4
KiB, not its 128 KiB buffer. The syscall table that classifies fills is
written after the programs attach, so fills in the agent's first instant are
`other`.

| Metric | Description | Metadata |
|--------|-------------|----------|
| `pagecache_reads` | Buffered read calls into the page cache, hits and misses alike | `mount`, `fstype`, `devnum`, `block_device` |
| `pagecache_read_bytes` | Bytes those calls could return: requested, clamped at end of file | `mount`, ... |
| `pagecache_pages_added` | Pages added, by the adding task's context: `read` (misses and their readahead), `write` (buffered writes of uncached pages), `fault` (mmap), `other` | `reason={read,write,fault,other}`, `mount`, ... |
| `pagecache_pages_evicted` | Pages removed: reclaim, truncation, invalidation | `mount`, ... |
| `pagecache_faults` | mmap faults served by the page cache, resident or not | `mount`, ... |
| `cgroup_pagecache_reads` | Read calls by the reading task's cgroup (`cgroup_attribution = true`) | `name` |
| `cgroup_pagecache_read_bytes` | Bytes a cgroup's reads could return | `name` |
| `cgroup_pagecache_pages_added` | Pages a cgroup's tasks filled, every reason | `name` |

### memory_slabinfo

Sizes of slab caches from `/proc/slabinfo`, read at most once per `interval`
(60 s by default, and a scrape up to 50ms early counts as due) off the scrape
cycle, since the file is root-only, lists every
cache on the machine and is generated under the slab lock.

`memory_slab_cache_bytes` is published for every cache the file lists, labeled
by `cache`. When `memory_slab` (meminfo's `SReclaimable` and `SUnreclaim`)
grows, this says which cache grew: a `kmalloc-*` size class, a ZFS, KVM or
VFIO cache, or any other. A cache that appears when a module loads gets its
series then, and one that goes away when its module unloads reads absent. A
cache that comes back can take a different slot, so its `id` label can change.
`caches = "fixed"` in `[samplers.memory_slabinfo]` publishes bytes for the
followed caches below only. At most 1024 caches are published; over that, the
followed caches come first and the rest are taken largest first, among the
slots free at that sweep: a slot once held is kept until its cache goes, so a
followed cache that first appears while every slot is held is not published.
A name listed twice is published once, at its larger line. The first
cache left out is logged as a warning, changes in the count at debug, and
fitting again at info. A kernel lists a few hundred caches, so the cap only
bounds what an unusual kernel could produce.

A cache's bytes are its slabs times pages per slab times the page size, free
objects included. The file gives pages per slab at the cache's preferred
order; under memory pressure SLUB allocates slabs at a smaller fallback order,
and those hold fewer pages, so the bytes are an upper bound per cache, exact
while no slab of the cache used the fallback.

`memory_slabinfo` also answers whether the filesystem metadata caches fit: a
filesystem with tens of millions of files whose inode cache is evicted pays a
synchronous inode-table read on `stat` and on every atime update
(`ext4_inode_loads`), and `ext4_inode_cache` here is the cause on the same
axis. `vm.vfs_cache_pressure` trades this memory against the page cache.

Caches whose object counts are followed: `dentry`, `inode_cache`,
`ext4_inode_cache`, `ext4_extent_status`, `jbd2_journal_head`, `buffer_head`,
`xfs_inode`, `radix_tree_node` (the page-cache index). Their object counts read
absent while the file does not list them, as their bytes do. A cache the
running kernel does not have has no series, and neither does one SLUB has
merged into a same-sized pool, which the file lists under one name only with
the pool's totals: caches without a constructor or a usercopy region are
candidates, and `ext4_extent_status` is merged on the Debian 13 6.12 kernel.
The inode and dentry caches have constructors and are never merged. A merged
pool's member names are the entries in `/sys/kernel/slab/` that link to one
directory. Booting with `slab_nomerge` lists every cache under its own name.

Not every slab allocation is in a cache. On SLUB, and on SLAB from 6.1, a
`kmalloc` larger than two pages (`kmalloc-8k` with 4 KiB pages) goes to the
page allocator, and since Linux 5.4 those pages are counted in `SUnreclaim`.
A `CONFIG_SLAB` kernel before 6.1 keeps kmalloc caches up to 4 MiB with 4 KiB
pages (2^(MAX_ORDER + PAGE_SHIFT − 1), at most 32 MiB), so there the
difference below is about zero. With every cache published, `memory_slab`
minus the sum of `memory_slab_cache_bytes` approximates the memory in large
`kmalloc` allocations; since the cache bytes are an upper bound, the difference can
understate it. OpenZFS's SPL creates caches of objects up to
`spl_kmem_cache_slab_limit` (`SPL_MAX_KMEM_ORDER_NR_PAGES` pages: 4 under
SLUB, so 16 KiB with 4 KiB pages) as Linux slab caches, which are listed here
under their ZFS names. Caches of larger objects, such as the larger
`zio_buf_*`, `zio_data_buf_*` and `zio_buf_comb_*` (one cache for data and
metadata when the two would be identical), are SPL's own on `vmalloc`, are in
neither this file nor `memory_slab`, and only `/proc/spl/kmem/slab` lists
them. ARC data in scatter ABDs, the default, comes from the page allocator and
is in neither file.

Measured on a 56-vCPU guest with a 196-line `/proc/slabinfo`, when only the
fixed caches were published: the sweep reads the file in 366–409 µs and parses
it in 51–63 µs, once per interval on the blocking pool; the scrape-path
`refresh()` is 0 µs except for the dispatch. Publishing every cache, measured on
a 16-vCPU arm64 VM (Docker Desktop, kernel 7.0.14) with 216 caches in a release
build: read 106–108 µs, parse and publish 79–87 µs per sweep, the mean of 200
sweeps in each of three runs (`slabinfo::tests::sweep_phase_timing`). On a
32-core x86 host (kernel 6.12.90) with 267 caches, from the sweep's debug line
at a 10 s interval over two minutes: read 1525–1559 µs (28884 bytes), parse
and publish 294–306 µs. The read's cost does not depend on `caches`; parse
and publish does.

| Metric | Description | Metadata |
|--------|-------------|----------|
| `memory_slab_cache_bytes` | Memory the cache holds: slabs times pages per slab times the page size, free objects in those slabs included; an upper bound (see above). Every cache by default; the followed caches only with `caches = "fixed"` | `cache`, `id` |
| `memory_slab_cache_objects` | Objects in a followed cache: `active` are in use, `total` are allocated to the cache's slabs whether in use or free | `cache`, `state={active,total}`, `id` |

### memory_vmstat

Memory NUMA metrics from /proc/vmstat. NUMA (Non-Uniform Memory Access) metrics
can be particularly relevant for multi-socket systems where memory access times
vary depending on which CPU is accessing which memory. These metrics may help
identify inefficient NUMA access patterns that can impact performance on NUMA
systems.

| Metric | Description | Metadata |
|--------|-------------|----------|
| `memory_numa_hit` | The number of allocations made on the intended node: the memory policy's choice, or the node the caller asked for (`numa_hit`) | |
| `memory_numa_miss` | The number of allocations made on a node other than the intended one (`numa_miss`). Summed over all nodes, as `/proc/vmstat` reports it, it equals `memory_numa_foreign` | |
| `memory_numa_foreign` | The number of allocations intended for a node that were made on another node, counted against the intended node (`numa_foreign`). Summed over all nodes, as `/proc/vmstat` reports it, it equals `memory_numa_miss` | |
| `memory_numa_interleave` | The number of interleave-policy allocations made on their intended node (`numa_interleave`) | |
| `memory_numa_local` | The number of allocations made on the node the allocating task was running on (`numa_local`) | |
| `memory_numa_other` | The number of allocations made on a node other than the one the allocating task was running on (`numa_other`) | |
| `memory_pages_dirtied` | Page-cache pages dirtied by writes (`nr_dirtied`); a page dirtied again before writeback counts once | |
| `memory_pages_written` | Page-cache pages written back by any path (`nr_written`): flushers, reclaim and integrity syncs alike. The complete count; `writeback_pages_written` below is only what the flusher's own accounting saw | |
| `memory_dirty_threshold` | The dirty-page limits the writeback throttle compares `Dirty` against, in bytes: `hard` throttles writers, `background` starts the flusher (`nr_dirty_threshold`, `nr_dirty_background_threshold`) | `kind={hard,background}` |
| `memory_reclaim_scanned` | Pages scanned by kswapd or by direct reclaim on the allocating thread (`pgscan_kswapd`, `pgscan_direct`) | `kind={kswapd,direct}` |
| `memory_reclaim_reclaimed` | Pages reclaimed by kswapd or by direct reclaim (`pgsteal_kswapd`, `pgsteal_direct`) | `kind={kswapd,direct}` |
| `memory_allocation_stalls` | Allocations that stalled to run direct reclaim, summed over zones (`allocstall_*`) | |
| `memory_page_faults` | Page faults of every kind (`pgfault`) | |
| `memory_major_page_faults` | Page faults that read the page from storage (`pgmajfault`); a synchronous I/O each | |
| `memory_swap_in` | Pages read back from swap (`pswpin`) | |
| `memory_swap_out` | Pages written to swap (`pswpout`) | |
| `memory_workingset_refaults` | Pages evicted and then needed again while their shadow entry survived (`workingset_refault_file`, `_anon`): a working set that does not fit. Kernel 5.9+ | `kind={file,anon}` |
| `memory_workingset_activations` | Refaulted pages placed straight on the active list (`workingset_activate_file`, `_anon`). Kernel 5.9+ | `kind={file,anon}` |
| `memory_workingset_restores` | Refaulted pages restored to the active list they were evicted from (`workingset_restore_file`, `_anon`). Kernel 5.9+ | `kind={file,anon}` |
| `memory_oom_kills` | Processes killed by the OOM killer (`oom_kill`) | |
| `memory_thp_faults` | Faults served with a transparent huge page, or that fell back to small pages because none could be allocated (`thp_fault_alloc`, `thp_fault_fallback`) | `outcome={allocated,fallback}` |
| `memory_thp_collapses` | Ranges khugepaged collapsed into a huge page (`thp_collapse_alloc`) | |
| `memory_thp_splits` | Huge pages split back into small pages (`thp_split_page`) | |
| `memory_compaction_stalls` | Allocations that stalled to compact memory on the allocating thread (`compact_stall`) | |
| `memory_compactions` | Direct compaction runs by outcome (`compact_success`, `compact_fail`) | `outcome={success,fail}` |
| `memory_numa_balancing_pte_updates` | Page-table entries the NUMA balancer marked to sample locality (`numa_pte_updates`) | |
| `memory_numa_balancing_hint_faults` | NUMA hinting faults on those entries (`numa_hint_faults`) | |
| `memory_numa_balancing_pages_migrated` | Pages the NUMA balancer moved to the accessing node (`numa_pages_migrated`) | |

Counters are in pages or events; the two thresholds are gauges in bytes. A
line the running kernel does not print (NUMA counters without NUMA, THP
counters without `CONFIG_TRANSPARENT_HUGEPAGE`, the working-set split before
5.9) leaves its metric absent rather than 0.

On macOS the sampler reads `host_statistics64` (the call `vm_stat` makes),
unprivileged, for the values with no sysctl in Apple's published kernel
source. It sets `memory_page_faults`, `memory_swap_in` and `memory_swap_out`,
and the macOS-only metrics below; the rest are absent.
Swap on macOS holds compressed memory, so the swap counters are kernel pages
(16 KiB on Apple silicon) of compressed data moved to and from the swap files,
not pages of memory as on Linux. There is no major-fault count;
`memory_pageins` is file pages only.

`host_statistics64` is rate-limited for every process that is not an Apple
platform binary: together they get 2 to 10 calls a second, and a call over
that returns the last result any of them fetched. A read is published only if
it has more faults than the sampler's last published read and none of its
counters is lower; otherwise that interval has no point, rather than a rate
of zero or a counter going backwards. A newer copy fetched by another process
cannot be detected; it is from the current one-second window.

| Metric | Description | Metadata |
|--------|-------------|----------|
| `memory_wired` | Memory wired down: it cannot be paged out or compressed (`wire_count`, which on macOS also counts throttled pages and free low-memory pages); a gauge, in bytes | |
| `memory_compressions` | Pages compressed into the compressor | |
| `memory_decompressions` | Pages decompressed out of the compressor | |
| `memory_pageins` | File pages read from disk on a fault or by read-ahead; pages a `read()` call fetches directly are not counted | |
| `memory_pageouts` | Dirty file pages the pageout daemon wrote back to free memory; `write()`, `fsync` and `msync` writeback are not counted | |

### memory_writeback

BPF sampler on the kernel's page-cache writeback tracepoints. Reports the
sleeps the dirty-page throttle imposes on writers, the flusher work items by
the reason they ran, and the pages written back. Filesystem-agnostic: these
are the `mm` layer's tracepoints, and `memory_dirty` / `memory_writeback` in
`memory_meminfo` are the gauges these rates act on.

The throttle tracepoint (`balance_dirty_pages`) fires only once dirty pages are
over the free-run ceiling, midway between the background and hard limits, so
`writeback_throttle_checks` is zero while dirty pages stay comfortably under
the limit and rises only when the throttle is being considered;
`writeback_throttle_events` counts the evaluations that made the writer sleep.
The sleep is a raw argument in jiffies, converted with the measured tick, so
the histogram has one-jiffy resolution. It is the sleep the kernel decided on,
traced before the writer sleeps: from Linux 6.0, a caller that passes
`BDP_ASYNC` (a non-blocking buffered write) gets `-EAGAIN` after the
tracepoint instead of sleeping, so it is counted in
`writeback_throttle_events`, `writeback_throttled_time` and the histogram
(and in the per-cgroup series below) without having slept, and a fatal signal
can end a sleep early. That tracepoint has had
two argument lists across kernel versions, and the sampler picks the program
written for the one BTF reports; a kernel with neither, or without BTF, runs
without the throttle metrics and reports the sampler unsupported, naming
writeback throttling, rather than reading the wrong argument.

With `cgroup_attribution = true` (off by default) each throttle sleep is also
counted against the cgroup of the writer that was made to sleep:
`cgroup_writeback_throttled_time / cgroup_writeback_throttle_events` is that
cgroup's mean sleep, and the series join `cgroup_scheduler_offcpu` on `name`.
The per-cgroup path runs once per sleep, not once per evaluation, so there is
no per-cgroup `writeback_throttle_checks` and no per-cgroup sleep histogram.
The cgroup is the writer's CPU-controller cgroup, as in the other `cgroup_*`
series, not the memory cgroup, if any, whose dirty limits made it sleep: the
limit that throttled it is often the host's. A cgroup's slot gets its `name`
at its first throttle sleep, so a cgroup that was never throttled has no
series rather than a zero one, and with the option on and no writer
throttled a recording looks as it does with the option off. The first value of
a cgroup's series already includes the sleeps up to that reading, so `rate()`
and `irate()` do not show them: a cgroup throttled in only one interval has a
non-zero counter and a zero rate, and in that interval the per-cgroup rates sum
to less than the machine-wide rate. Read the counter's value to see those
sleeps.

| Metric | Description | Metadata |
|--------|-------------|----------|
| `writeback_throttle_latency` | Distribution of the time a writer was made to sleep by the dirty-page throttle, in nanoseconds at one-jiffy resolution; sleeps only | |
| `writeback_throttle_checks` | Throttle evaluations of tasks whose dirty pages were over the free-run ceiling | |
| `writeback_throttle_events` | Evaluations that made the writer sleep | |
| `writeback_throttled_time` | Total writer sleep in the throttle, in nanoseconds | |
| `writeback_runs` | Flusher passes (one work item covering many inodes makes several), by why the work ran: `background` (dirty pages over the background threshold), `periodic` (the `dirty_writeback_centisecs` flusher), `sync`, `vmscan` (memory reclaim), `laptop_timer`, `fs_free_space`, `forker_thread`, `foreign_flush` (cgroup writeback) | `reason={background,vmscan,sync,periodic,laptop_timer,fs_free_space,forker_thread,foreign_flush}` |
| `writeback_pages_written` | Pages the flushers reported written back, summed over flusher wakeups | |
| `cgroup_writeback_throttle_events` | Throttle evaluations that made the writer sleep, by the writer's cgroup (`cgroup_attribution = true`) | `name` |
| `cgroup_writeback_throttled_time` | Time a cgroup's writers slept in the throttle, in nanoseconds | `name` |

## Network

Metrics related to network performance. These metrics provide insights into
network traffic, error rates, packet processing, and overall network health.

### network_ethtool

NIC driver statistics read via ethtool ioctls, the same mechanism as
`ethtool -S`. On AWS EC2 instances with ENA interfaces these expose the
allowance-exceeded counters that indicate instance-level rate limiting. On
hosts with no ENA interface the sampler reports as unsupported and produces
nothing.

On Linux the sampler lists interfaces from `/sys/class/net` and queries each
by name with an ioctl on a socket the agent opened, so it sees only the
interfaces in the agent's network namespace. An agent in a container without
host networking sees the container's interfaces (typically a veth), not the
host's ENA interfaces, and reports as unsupported unless an ENA interface was
moved into the container's namespace. The counters are the device's own, so
they cover all the traffic through an interface it does see, whichever
namespace sent it.

Every metric is **per interface**: each carries an `id` (the interface's slot)
and an `interface` label (its name, e.g. `eth0`). A host with several ENIs
reports each separately — which ENI is being throttled is the question these
counters exist to answer.

In V3 snapshots (the default), an interface whose driver reports ENA
allowance stats publishes each of those counters, including one at zero, so a
series at zero means that allowance has not been exceeded since the driver's
counter was last reset. A counter the interface's driver does not report has
no value. With `snapshot_format = "v2"` a zero entry is omitted.

| Metric | Description | Metadata |
|--------|-------------|----------|
| `network_ena_bandwidth_allowance_exceeded` | Packets queued or dropped due to the bandwidth allowance being exceeded | `direction={receive,transmit}`, `id`, `interface` |
| `network_ena_pps_allowance_exceeded` | Packets queued or dropped due to the PPS allowance being exceeded | `id`, `interface` |
| `network_ena_conntrack_allowance_exceeded` | Packets dropped due to the connection tracking allowance being exceeded | `id`, `interface` |
| `network_ena_linklocal_allowance_exceeded` | Packets dropped due to the link-local PPS allowance being exceeded | `id`, `interface` |

`id` is assigned from a name-sorted enumeration of interfaces, so it is stable
across agent restarts for an unchanged set of interfaces. Adding or removing a
NIC renumbers the ones after it — use `interface` to follow a series across
that.

### network_efa

AWS Elastic Fabric Adapter (EFA) counters from sysfs. An EFA device is listed
under `/sys/class/infiniband` (named `rdmap*`) with `efa` as its driver; other
RDMA drivers are not read. On a host with no EFA device the sampler reports as
unsupported and produces nothing.

The port counters can be read only through a `/sys` mounted in the host's
network namespace. In another namespace an EFA device is either listed under
`/sys/class/infiniband` without `ports/<n>/hw_counters/` (the RDMA subsystem's
default `shared` network namespace mode, which `rdma system` shows) or not
listed (`exclusive` mode). An agent in a container without host networking
therefore reports the sampler as unsupported, unless the host's `/sys` is
mounted at `/sys` in the container. The counters are the device's own and
cover all its traffic.

Port counters come from `ports/<n>/hw_counters/` and carry `device` (the
device name, e.g. `rdmap0s27`) and `port` labels. `id` numbers the ports from
0 in device-name and port-number order.

| Metric | Description | Labels |
|--------|-------------|--------|
| `network_efa_tx_bytes` | Bytes transmitted by an EFA port | `device`, `port`, `id` |
| `network_efa_tx_pkts` | Packets transmitted by an EFA port | `device`, `port`, `id` |
| `network_efa_rx_bytes` | Bytes received by an EFA port | `device`, `port`, `id` |
| `network_efa_rx_pkts` | Packets received by an EFA port | `device`, `port`, `id` |
| `network_efa_rx_drops` | Packets an EFA port dropped on receive | `device`, `port`, `id` |
| `network_efa_send_bytes` | Bytes in send work requests (two-sided messages) on an EFA port | `device`, `port`, `id` |
| `network_efa_send_wrs` | Send work requests on an EFA port | `device`, `port`, `id` |
| `network_efa_recv_bytes` | Bytes in receive work requests (two-sided messages) on an EFA port | `device`, `port`, `id` |
| `network_efa_recv_wrs` | Receive work requests on an EFA port | `device`, `port`, `id` |
| `network_efa_rdma_read_wrs` | RDMA read work requests this host issued on an EFA port | `device`, `port`, `id` |
| `network_efa_rdma_read_bytes` | Bytes read by RDMA reads this host issued on an EFA port | `device`, `port`, `id` |
| `network_efa_rdma_read_wr_err` | RDMA read work requests this host issued on an EFA port that completed with an error | `device`, `port`, `id` |
| `network_efa_rdma_read_resp_bytes` | Bytes an EFA port sent in response to RDMA reads issued by remote hosts | `device`, `port`, `id` |
| `network_efa_rdma_write_wrs` | RDMA write work requests this host issued on an EFA port | `device`, `port`, `id` |
| `network_efa_rdma_write_bytes` | Bytes written by RDMA writes this host issued on an EFA port | `device`, `port`, `id` |
| `network_efa_rdma_write_wr_err` | RDMA write work requests this host issued on an EFA port that completed with an error | `device`, `port`, `id` |
| `network_efa_rdma_write_recv_bytes` | Bytes an EFA port received from RDMA writes issued by remote hosts | `device`, `port`, `id` |
| `network_efa_retrans_bytes` | Bytes an EFA port retransmitted | `device`, `port`, `id` |
| `network_efa_retrans_pkts` | Packets an EFA port retransmitted | `device`, `port`, `id` |
| `network_efa_retrans_timeout_events` | Retransmission timeouts on an EFA port | `device`, `port`, `id` |
| `network_efa_unresponsive_remote_events` | Events an EFA port counted as a remote host not responding | `device`, `port`, `id` |
| `network_efa_impaired_remote_conn_events` | Events an EFA port counted as an impaired connection to a remote host | `device`, `port`, `id` |

Device counters come from the device's own `hw_counters/` and carry a
`device` label. `id` numbers the devices from 0 in name order.

| Metric | Description | Labels |
|--------|-------------|--------|
| `network_efa_cmds_err` | Admin commands to an EFA device that completed with an error | `device`, `id` |
| `network_efa_no_completion_cmds` | Admin commands to an EFA device that got no completion | `device`, `id` |
| `network_efa_alloc_pd_err` | Protection domain allocations on an EFA device that failed | `device`, `id` |
| `network_efa_alloc_mr_err` | Memory region allocations on an EFA device that failed | `device`, `id` |
| `network_efa_alloc_ucontext_err` | User context allocations on an EFA device that failed | `device`, `id` |
| `network_efa_create_ah_err` | Address handle creations on an EFA device that failed | `device`, `id` |
| `network_efa_create_cq_err` | Completion queue creations on an EFA device that failed | `device`, `id` |
| `network_efa_create_qp_err` | Queue pair creations on an EFA device that failed | `device`, `id` |
| `network_efa_get_dma_mr_err` | DMA memory region requests on an EFA device that failed | `device`, `id` |
| `network_efa_mmap_err` | Memory mappings of an EFA device's queues that failed | `device`, `id` |
| `network_efa_reg_mr_err` | Memory region registrations on an EFA device that failed | `device`, `id` |

The files present differ by driver version. Mainline drivers before 6.17
(Amazon's before r2.17.0) lack the `retrans_*`, `unresponsive_remote_events`
and `impaired_remote_conn_events` files; before 6.6 (r2.5.0) they also lack
`rdma_write_*`. On a device without RDMA write support the `rdma_write_*`
files exist and read 0. Amazon's out-of-tree driver also has `alloc_mr_err`
and `get_dma_mr_err`. A counter whose file is missing publishes nothing.
`lifespan`, `submitted_cmds`, `completed_cmds` and `keep_alive_rcvd` are not
read.

An EFA device has one port, and the driver fetches its port counters for the
whole device. On a host with an EFA PCI function the sampler waits for the
`efa` module, so a module that loads after the agent starts is read. On a host
without one the sampler reports unsupported at start. Discovery runs once: a
device unbound, or whose module is reloaded, after discovery is not read again
until the agent restarts, and the agent logs a warning.

#### Cadence

Reading a port's counters makes the driver send three to five admin commands
to the device, by driver version and device. The RDMA core then serves every
file of that port from the result for `hw_counters/lifespan` milliseconds (10
by default). On an im4gn.16xlarge sending about 55 Gbit/s over EFA, the first
file read took 1.8 ms at p50 and 2.8 ms at worst, and the other 21 files about
0.5 ms together. So this sampler reads on its own interval
(`[samplers.network_efa] interval`, default 1s), dispatched via
`spawn_blocking`, and serves cached values in between; a scrape arriving up to
50ms early counts as due. A port read that
returns an error ends that port's read for the interval, because the RDMA core
caches only a successful fetch and each further file would send the stats
commands again. At start, the agent warns when a port's `lifespan` is above
100 ms: a value fetched for another reader can then be that much older than
the window it is published in. Mainline drivers before 5.15 fetch the device
counters with admin commands too.

### network_interfaces

Counts packet drops, qdisc congestion drops, device transmits and transmit
timeouts with BPF, as host-wide counters; only
`network_qdisc_congestion_drop` has a label, `reason`. Linux only.

| Metric | Description | Metadata |
|--------|-------------|----------|
| `network_drop` | Packets freed with a drop reason that marks a device, resource, checksum, size or routing problem: `DEV_HDR`, `DEV_READY`, `FULL_RING`, `NOMEM`, `SOCKET_RCVBUFF`, `PROTO_MEM`, `CPU_BACKLOG`, `QDISC_DROP`, `QDISC_OVERLIMIT`, `FQ_BAND_LIMIT`, `FQ_FLOW_LIMIT`, `QDISC_BURST_DROP`, the `*_CSUM` reasons, `PKT_TOO_BIG`, `PKT_TOO_SMALL`, `HDR_TRUNC`, `IP_INHDR`, `NEIGH_CREATEFAIL`, `NEIGH_FAILED`, `NEIGH_QUEUEFULL`, `NEIGH_DEAD`, `IP_OUTNOROUTES` and `IP_INNOROUTES`. See below for how the reasons are matched | |
| `network_qdisc_congestion_drop` | Packets a qdisc dropped to signal congestion rather than for lack of room, by `reason`: `congested` (the drop decision of `codel`, `fq_codel`, `cake`, `pie`, `fq_pie`, `red`, `sfb`, `gred` and `dualpi2`), `flood` (`cake` dropping from a flow unresponsive to congestion signals) and `step` (`dualpi2` dropping a packet that is not ECN-capable over its L4S step). Linux 6.14 and later; a `reason` is absent where the kernel does not report it. See below | `reason` |
| `network_transmit_complete` | Calls to a network device's transmit function that it accepted, one per buffer (a TSO buffer is counted once), summed over every device a packet passes through | |
| `network_transmit_busy` | Calls to a network device's transmit function that returned non-zero: busy (the buffer is requeued and counted again when accepted), dropped, or an error; one per buffer, summed over every device a packet passes through | |
| `network_transmit_timeout` | Transmit timeouts: the kernel's watchdog found a transmit queue stopped for longer than the device's timeout and called the driver's timeout handler | |

`network_drop` comes from the `skb:kfree_skb` tracepoint and needs Linux 5.17
or later, where the tracepoint carries a drop reason; on an older kernel it
stays at zero. The reasons are matched by name: at start the agent reads the
value of each from `enum skb_drop_reason` in the kernel's BTF (or the
`btf_path` file) into a table the BPF program indexes. A reason the kernel
does not define is not counted (5.17 defines only `PKT_TOO_SMALL`, `TCP_CSUM`
and `UDP_CSUM`; 5.18 lacks `ICMP_CSUM`, `PKT_TOO_BIG` and `IP_INNOROUTES`;
`QDISC_OVERLIMIT`, `FQ_BAND_LIMIT` and `FQ_FLOW_LIMIT` exist from 6.14 to
7.0, `QDISC_BURST_DROP` from 6.19; 7.4 removed `HDR_TRUNC`), and neither is a
reason whose value is 256 or more, which the agent logs. Other reasons, such
as a packet with no socket to receive it, TCP sequence checks and netfilter
drops, are not counted. `QDISC_DROP` includes packets dropped by a tc filter
on a classful qdisc such as `htb`, but not by one on `clsact` or `ingress`,
whose reasons are `TC_INGRESS` and `TC_EGRESS`.

A qdisc drop is counted in `network_drop` when the queue is out of room, and
in `network_qdisc_congestion_drop` when the qdisc drops a packet to signal
congestion (active queue management), as far as the kernel's reasons tell the
two apart. Which drops are counted where depends on the kernel:

| Linux | `network_drop` | `network_qdisc_congestion_drop` | Neither |
|-------|----------------|---------------------------------|---------|
| 5.17 | None | Absent | All: they carry no reason |
| 5.18 to 6.13 | Drops at enqueue, as `QDISC_DROP`: a full queue, and congestion drops at enqueue by `pie`, `fq_pie`, `red`, `sfb`, `gred`, `choke` and `sfq` (with its RED options) | Absent: the kernel does not tell a congestion drop at enqueue from a full queue | Congestion drops at dequeue by `codel`, `fq_codel` and `cake`, which carry no reason |
| 6.14 to 7.0 | `QDISC_DROP`: drops at enqueue by qdiscs that give no reason of their own, such as `pfifo`, `bfifo`, `htb`, `tbf` and `sfq`, and `pfifo_fast` up to 6.16. This includes the congestion drops of `choke` and of `sfq` with its RED options, which give no reason of their own. `QDISC_OVERLIMIT`: a full queue or memory limit of `pfifo_fast` (from 6.17), `codel`, `fq_codel`, `cake`, `pie`, `fq_pie`, `gred` and `dualpi2`, and the drops by `red` and `sfb` listed below. `FQ_BAND_LIMIT` and `FQ_FLOW_LIMIT`: `fq`'s per-band and per-flow packet limits. `QDISC_BURST_DROP` (from 6.19) | `QDISC_CONGESTED` as `congested`, `CAKE_FLOOD` as `flood`, `DUALPI2_STEP_DROP` as `step` (from 6.17; `step` is absent before), all at `skb:kfree_skb` | `FQ_HORIZON_LIMIT`: `fq` refusing a packet timestamped beyond its horizon, which is a limit on how far ahead a sender may schedule, not on room in the queue. On 6.19 and 7.0, dequeue drops by `codel`, `fq_codel` and `cake` under a parent such as `tbf` or `htb`, which do not reach `skb:kfree_skb` (below) |
| 7.1 and later | At `qdisc:qdisc_drop`: `QDISC_DROP_GENERIC` (a qdisc that gives no reason of its own, including `choke`'s congestion drops, and tc filter drops on a classful qdisc), `QDISC_DROP_OVERLIMIT`, `QDISC_DROP_MAXFLOWS`, `QDISC_DROP_BAND_LIMIT` and `QDISC_DROP_FLOW_LIMIT` (including the RED drops of `sfq`), and any qdisc reason added later. `QDISC_DROP` at `skb:kfree_skb` for a packet `qdisc:qdisc_drop` did not see. `QDISC_BURST_DROP` | `QDISC_DROP_CONGESTED` as `congested`, `QDISC_DROP_FLOOD_PROTECTION` as `flood`, `QDISC_DROP_L4S_STEP_NON_ECN` as `step`: at `qdisc:qdisc_drop` for the qdisc's free list, and at `skb:kfree_skb` for a dequeue drop by `codel`, `fq_codel`, `cake` or `dualpi2` under a software parent such as `htb` or `prio`, which bypasses that list | `QDISC_DROP_HORIZON_LIMIT`, as `FQ_HORIZON_LIMIT` above |

On 6.14 to 7.0 `QDISC_OVERLIMIT` is not only a full queue: `red` gives it to a
packet it drops because the average queue is above its maximum threshold (with
`harddrop`, without `ecn`, or with `ecn` but not `nodrop` when the packet is
not ECN-capable), and `sfb` to a packet dropped because the flow's bins are
full or because it is over `sfb`'s rate limit for an unresponsive flow; these
are counted in `network_drop`. `gred` gives the same drop as `red`'s
`QDISC_CONGESTED`, which is counted in `network_qdisc_congestion_drop`. 7.1
keeps these choices as `QDISC_DROP_OVERLIMIT` and `QDISC_DROP_CONGESTED`
(`net/sched/sch_red.c`, `sch_gred.c`, `sch_sfb.c`).

How each kernel reports a qdisc drop, from the kernel source:

- **6.14 to 7.0.** The qdisc gives its reason to `kfree_skb` itself. The
  congestion reasons are in `include/net/dropreason-core.h` (v6.14 lines
  66-67, `QDISC_CONGESTED` and `CAKE_FLOOD`; `DUALPI2_STEP_DROP` from 6.17,
  line 130 at v7.0). A drop at enqueue is put on the caller's free list and
  freed after the qdisc lock is released: up to 6.18 the whole list is freed
  with the first packet's reason (`kfree_skb_list_reason(to_free,
  tcf_get_drop_reason(to_free))` in `__dev_xmit_skb`, `net/core/dev.c`), so
  a list holding a full-queue drop and a congestion drop is counted under
  whichever came first; from 6.19 each packet is freed with its own reason
  (`tcf_kfree_skb_list`, `include/net/sch_generic.h`). Up to 6.18 a dequeue
  drop by `codel`, `fq_codel` or `cake` is freed at once with its reason. In
  6.19 and 7.0 these three put a dequeue drop on their own free list
  (`qdisc_dequeue_drop`), which is freed only when that qdisc is the root of
  a device queue (`qdisc_run_end`); under a parent such as `tbf` or `htb`
  their dequeue drops are never freed (a memory leak) and do not reach
  `kfree_skb`, so they are counted nowhere. 7.1 frees such a drop at once
  with its reason (mainline commit a6bd339dbb35, "net_sched: fix skb memory
  leak in deferred qdisc drops"); on a 6.19 or 7.0 kernel that carries that
  fix, these drops reach `kfree_skb` with their core reason and are counted.
- **7.1 and later.** Qdiscs give a reason from `enum qdisc_drop_reason`
  (`include/net/dropreason-qdisc.h`), whose values carry the qdisc subsystem
  in their upper 16 bits. Every packet on the free list with a qdisc reason passes
  `__tcf_kfree_skb_list` (`net/sched/sch_generic.c` line 40), which fires
  `qdisc:qdisc_drop` with the qdisc's reason (line 54) and then frees the
  packet as `QDISC_DROP` (lines 55 and 59); that is the only place in the
  kernel that frees a packet as `QDISC_DROP`. A dequeue drop by `codel`,
  `fq_codel`, `cake` or `dualpi2` whose root qdisc does not free dequeue
  drops through its list is freed at once with the qdisc reason itself
  (`qdisc_dequeue_drop`, `include/net/sch_generic.h` line 1203) and never
  passes `qdisc:qdisc_drop`. The agent attaches `qdisc:qdisc_drop`, counts
  each packet there by its qdisc reason, and counts at `kfree_skb` both the
  qdisc reasons that bypass it and any `QDISC_DROP` packet it did not see:
  `qdisc:qdisc_drop` records the last packet it saw on each CPU, and the
  two events for one packet follow each other on one CPU with bottom halves
  disabled. Except on a PREEMPT_RT kernel, a packet is therefore counted once.
  On a PREEMPT_RT kernel a task can be preempted between the two events; if
  another task drops a packet on that CPU meanwhile, the first packet is also
  counted in `network_drop`. `network_drop` keeps every full-queue drop it
  counted on 6.14 to 7.0 even if `qdisc:qdisc_drop` fails to attach.

`qdisc:qdisc_drop` is attached only when the kernel's BTF describes it with
five arguments (`include/trace/events/qdisc.h` line 88); otherwise, on 7.1 and
later, `QDISC_DROP` is counted in `network_drop` as on earlier kernels, and
`network_qdisc_congestion_drop` is not published. If the tracepoint is in BTF
but the program fails to attach, `rezolus status` reports it, `network_drop`
includes the congestion drops, and `network_qdisc_congestion_drop` counts only
the dequeue drops under a software parent. The program runs once per packet a
qdisc drops onto its free list, never per packet sent.

`network_qdisc_congestion_drop` cannot see:

- Congestion drops before 6.14, where it is absent.
- The congestion drops of `choke` and of `sfq` with its RED options, which
  give no congestion reason of their own on any kernel (`QDISC_DROP` up to
  7.0; `QDISC_DROP_GENERIC` and `QDISC_DROP_FLOW_LIMIT` from 7.1); they are
  in `network_drop`.
- `red`'s hard mark and `sfb`'s rate limit for unresponsive flows, given as
  `QDISC_OVERLIMIT` (above); they are in `network_drop`.
- On 6.14 to 6.18, a congestion drop freed in one list after a full-queue
  drop, or the other way round (above).
- On 6.19 and 7.0, dequeue drops by `codel`, `fq_codel` and `cake` under a
  software parent (above).

`network_transmit_complete` and `network_transmit_busy` come from the
`net:net_dev_xmit` tracepoint, on its return code. A packet sent through a
veth and a bridge to a NIC is counted at each device.

`network_transmit_timeout` comes from a kprobe on the timeout handler of each
of these drivers: `virtio_net` (`virtnet_tx_timeout`), `ena`
(`ena_tx_timeout`), `gve` (`gve_tx_timeout`), `mlx4_en`
(`mlx4_en_tx_timeout`), `mlx5_core` (`mlx5e_tx_timeout`), `e1000e`
(`e1000_tx_timeout`), `igb` (`igb_tx_timeout`), `ixgbe` (`ixgbe_tx_timeout`),
`i40e` (`i40e_tx_timeout`), `ice` (`ice_tx_timeout`), `bnxt_en`
(`bnxt_tx_timeout`) and `tg3` (`tg3_tx_timeout`). A probe attaches if the
handler is in the running kernel, built in or in a loaded module, when the
agent starts. `virtio_net` has one from Linux 5.16. The sampler's status
reports a missing probe as a problem only when the driver is bound to a
present device. Timeouts on other drivers are not counted, except those of
`e1000`, whose handler has the same name as `e1000e`'s.

The tracepoints and kprobes do not filter by network namespace, so every
counter covers every network namespace on the host.

### network_traffic

Basic network traffic statistics.

| Metric | Description | Metadata |
|--------|-------------|----------|
| `network_bytes` | Bytes transferred, counted once per interface traversed — **reads high on stacked interfaces**, see below | `direction={receive,transmit}` |
| `network_packets` | Packets transferred, counted once per interface traversed — **reads high on stacked interfaces**, see below | `direction={receive,transmit}` |
| `network_host_bytes` | Bytes crossing this host's network boundary, counted once at the interface bound to a device driver | `direction={receive,transmit}` |
| `network_host_packets` | Packets crossing this host's network boundary, counted once at the interface bound to a device driver | `direction={receive,transmit}` |
| `network_interface_errors` | Errors reported by network interfaces (macOS only) | `direction={receive,transmit}` |
| `network_interface_drops` | Packets dropped at an interface's input or send queue (macOS only) | `direction={receive,transmit}` |

#### Which pair to use

The two pairs count at different layers, and neither is a drop-in replacement
for the other.

`network_bytes` / `network_packets` count **every netdev the packet is handed
to**. The kernel fires `net_dev_start_xmit` once per `net_device`, not once per
packet leaving the host, so on a stacked netdev each layer is counted:

```
bond0  -> xmit_one() -> trace_net_dev_start_xmit(skb, bond0)   # counted
  eth0 -> xmit_one() -> trace_net_dev_start_xmit(skb, eth0)    # counted again
```

A bonded host therefore reports roughly **2x** its real egress on these, and
VLAN-over-bond reports 3x. The receive side is not symmetric —
`trace_netif_receive_skb()` sits above the `another_round:` label in
`__netif_receive_skb_core()`, and bonding, bridging and VLAN untagging all
re-enter below it — so RX is counted once while TX is inflated. Use these when
you want stack activity, not a traffic total.

`network_host_bytes` / `network_host_packets` count the same traffic **once**,
at the interface bound to a device driver. This is the number to put on a
"network throughput" dashboard and the one to compare against a NIC's own
counters.

#### What "host boundary" means, and does not

The predicate is the presence of a bus parent (`SET_NETDEV_DEV()` — the same
thing `/sys/class/net/<if>/device` reflects). Verified against Linux v6.12:
bond, VLAN, bridge, veth, tun/tap, macvlan, ipvlan, vxlan, dummy and loopback
have none; `virtio_net` has one.

**This is not a claim that the frame reached a wire.** On bare metal the two
coincide. In a VM guest the boundary is the hypervisor: the guest counts its
own egress at `virtio_net`, but the hypervisor may hairpin that frame to
another guest on the same box without it ever touching a link. The guest cannot
distinguish the two cases, so the metric claims only what it can support.

Known scope limits:

- **Container east-west traffic is not counted.** A pod-to-pod flow that stays
  on the node (veth -> bridge -> veth) touches no bus-parented device. It
  appears in `network_bytes` (several times over) and not at all in
  `network_host_bytes`. If that traffic matters to you, `network_bytes` is the
  only thing that currently sees it.
- **VM east-west is not a gap in the same way.** Each guest counts its own side
  at `virtio_net`, so a fleet running the agent inside guests still sees it;
  the hypervisor correctly reports zero, because nothing left the box.
- **SR-IOV VF traffic is invisible to the hypervisor.** With a VF passed
  through to a guest, the host has no netdev for it at all, so no tracepoint
  fires — the host is blind to it both before and after this metric existed.
  Guests count their own VF (it has a PCI parent), but VF-to-VF traffic
  hairpinned by the NIC's embedded switch is counted by the guests without
  consuming link bandwidth. Seeing real link utilization under SR-IOV requires
  PF-side hardware counters, which Rezolus does not yet collect.

#### network_traffic on macOS

On macOS the sampler reads each interface's counters, unprivileged, with the
`IFMIB_IFDATA` sysctl (`net.link.generic.ifdata`).
`network_bytes` and `network_packets` sum every interface: loopback, bridges,
`utun` tunnels and the `vmenet` interfaces of virtual machines included, so
a packet that crosses a bridge and its member interface is counted on each.
`network_host_bytes` and `network_host_packets` sum two kinds of interface:

- the `IONetworkInterface` entries in the I/O registry that have no
  `IOResources` ancestor: wifi, Ethernet on PCIe, Thunderbolt or USB, and
  Thunderbolt networking;
- the interfaces with no delegate interface whose functional type is wifi
  or cellular, which adds `awdl0` (Apple Wireless Direct Link, used by
  AirDrop), `llw0` (low-latency WLAN) and `ap1`, all on the wifi radio.

They exclude `lo0`, bridges and `utun` tunnels, which have no
`IONetworkInterface`, and `vmenet` interfaces, which are software devices
under `IOResources`. A tunnel delegated to a wifi interface reports wifi as
its functional type, and is excluded because it has a delegate.

`network_interface_errors` sums the input errors (`ifi_ierrors`, receive) and
output errors (`ifi_oerrors`, transmit). `network_interface_drops` sums the
input queue drops (`ifi_iqdrops`, receive) and send queue drops
(`ifmd_snd_drops`, transmit). Both sum every interface, loopback included,
except those with an `IOResources` ancestor in the I/O registry. On macOS
26.6 these are the `vmenet` interfaces of virtual machines, whose
`ifi_iqdrops` grows in steps of about 0xAAAAAAAA that are not drops. `ifmd_snd_drops` is 32 bits; when it wraps, that read adds only
its new value.

An interface that is neither hardware-backed nor under `IOResources` when
first listed (`lo0`, bridges, `utun`, or an interface `if_nameindex` lists
before the I/O registry does) is classified again on the first read at least
2 seconds later, and on each read after that until a classification
succeeds. Its errors and drops are held until then: discarded if it is found
under `IOResources` or goes away first, added to the sums otherwise. An
interface found hardware-backed then is in `network_host_bytes` and
`network_host_packets` from that read on. A `vmenet` interface the I/O
registry has not listed by then is counted, and its `ifi_iqdrops` steps go
into `network_interface_drops`.

The counters start at zero when the sampler starts and add each interface's
increase since the previous read. An interface first listed after the
sampler started adds its whole count. When an interface goes away, its
traffic after the last read before that is not counted.

## Scheduler

Metrics related to the Linux kernel scheduler. The scheduler is responsible for
allocating CPU time to processes, and its behavior directly impacts application
responsiveness, throughput, and overall system performance. These metrics
provide insights into how efficiently the scheduler is managing processes and
CPU resources.

### scheduler

Instruments scheduler events, with one program on each scheduler hook, and
measures runqueue latency, process running time, context switches and CPU
migrations. It replaced the `scheduler_runqueue` and `cpu_migrations`
samplers, which each had a program on `sched_switch` (see
docs/journal/2026-10-03-one-program-per-hook.md); a config that still names
them is read as `[samplers.scheduler]`, with a warning. Its two parts are the
options `runqueue` and `migrations`, both on by default, and
`cgroup_attribution` applies to both.

The runqueue part measures runqueue latency, process running time, and
context switch information. These metrics help understand how long
processes wait before getting CPU time, how long they run once scheduled, and
how frequently they're switched out. High runqueue latencies can indicate CPU
contention or scheduling inefficiencies that directly impact application
performance and responsiveness.

On kernels whose BTF shows `sched_switch` with a `prev_state` argument
(mainline 5.18 and later, built with BTF), whether a switch was voluntary and
whether the task went into uninterruptible sleep come from that argument,
the state `__schedule()` read from the task before deciding whether to block
it. A sleep cancelled by a pending signal counts as involuntary, since the
task stays queued. Otherwise the state is read from the task, where a wakeup that lands
during the switch may already have replaced it. There
`scheduler_uninterruptible` and the `*_uninterruptible_wait` counters can
undercount short uninterruptible sleeps by an amount that depends on the
workload.

On every kernel, a switch that preempts the task counts as involuntary
whatever the task's state, as the kernel counts it: a preempted task stays on
the runqueue, and its runqueue latency is measured from the preemption.

Runqueue latency and wait include time a task is held on a runqueue throttled
by a cgroup CPU quota (`cpu.max`), the cgroup's own or an ancestor's. The
sampler times a task from its wakeup or preemption to its next switch-in and
does not see the throttle in between. A cgroup at a CPU limit therefore shows
runqueue wait even on idle CPUs. Each held task adds its own wait. With the
cgroup's own quota and one task per throttled runqueue that stays runnable, the
wait is close to the cgroup's throttled time. With more tasks per runqueue it
is higher, and a task asleep for part of a throttle adds less. Measured on
kernel 7.2 x86_64 and kernel 6.18 aarch64, per 30 s:

- one busy thread under a quota of 20 ms per 100 ms: 24.0 s of runqueue wait,
  against 23.8 to 24.0 s of `cpu.stat` `throttled_usec`
- one thread doing 2 ms of work every 10 ms under a 10 ms quota: 14.9 to
  15.0 s of runqueue wait, against 16.9 to 17.1 s of
  `cgroup_cpu_throttled_time`
- a thread under a quota it never reached: 0.1 to 0.4 s, as with no quota

| Metric | Description | Metadata |
|--------|-------------|----------|
| `scheduler_runqueue_latency` | Distribution of the time tasks waited between becoming runnable and running, including time held on a runqueue throttled by a cgroup CPU quota | |
| `scheduler_running` | Distribution of the amount of time tasks were on-CPU | |
| `scheduler_offcpu` | Distribution of the amount of time tasks were off-CPU | |
| `scheduler_uninterruptible` | Distribution of the amount of time tasks were off-CPU in uninterruptible sleep (D state), a subset of `scheduler_offcpu` | |
| `scheduler_uninterruptible_wait` | Time tasks spent in uninterruptible sleep, added in full when a task next runs, on the CPU it runs on. Over windows much longer than the sleeps, the rate summed across CPUs is the mean number of tasks in D state; a long sleep shows as a spike when it ends | `id`: the CPU |
| `scheduler_context_switch` | The number of involuntary context switches, where a runnable task was preempted; switches away from the idle task are excluded | `kind=involuntary`, `id`: the CPU |
| `scheduler_context_switch` | The number of voluntary context switches, where a task left the CPU because it blocked | `kind=voluntary`, `id`: the CPU |
| `task_create` | The number of tasks created by fork, vfork and clone: threads and processes together, user and kernel, on the CPU that created them. Counted with either part on | `id`: the CPU |

`task_create` is counted from `sched_wakeup_new`, which the sampler loads
whatever its parts. A new thread and a new process count the same, so it is
not a count of process starts to set against `process_exit`, which counts
each process once and leaves kernel threads out. Execs
(`process_exec`) and process exits (`process_exit`) are counted by
[cpu_usage](#cpu_usage), and are absent when that sampler is disabled.

The migrations part tracks when tasks move from one CPU to another, per CPU
and per cgroup, to show which containers might be experiencing high rates of
CPU migration.

| Metric | Description | Metadata |
|--------|-------------|----------|
| `cpu_migrations` | The number of CPU migrations | `direction={from,to}` |
| `cgroup_cpu_migrations` | The number of CPU migrations on a per-cgroup basis | `name`: the name of the cgroup |

## Hardware Sensors

The Linux `hw_sensors` sampler monitors hardware health: temperature, power,
voltage, current, fans, and cooling state. It reads thermal zones, hwmon
channels, and thermal cooling devices. It follows `[defaults]` like other
samplers; to set its read interval or turn it off:

```toml
[samplers.hw_sensors]
interval = "5s"
# enabled = false
```

On macOS, see [hw_sensors on macOS](#hw_sensors-on-macos).

Reads run in a nonoverlapping blocking task, dispatched by consumer activity
at most once per interval (5 seconds by default). A scrape arriving up to 50ms
early counts as due, so timer jitter does not make a consumer polling at the
interval miss readings. Discovery runs on the first sweep, then on the first
sweep at least 60 seconds, less half the read interval, after the previous
discovery; descriptive metadata is cached between passes.
Failed, disabled, faulted, removed or unreadable measurements are absent from
the live endpoint rather than zero. If every channel in a family fails, its
last successful acquisition window remains unchanged; a recorder that
deduplicates windows can retain the previous observation without an outage
marker. A sysfs read can invoke hardware access, so a slow driver costs the
background worker time on every sweep, not the scrape path. `nvme` and
`drivetemp` hwmon chips and ACPI `Processor` cooling devices (one per logical
CPU) are not read. Each drive hwmon read sends the drive a command, and
`drivehealth` reads each drive's temperature at its own interval; for NVMe that
is the Composite temperature and Temperature Sensors 1 to 8
(`drive_temperature_sensor`). `drivehealth` needs root to open the drive
devices, so an agent that does not run as root has no drive temperatures. A
family holds at most 256 sensor identities; a host with more temperature
channels than that, such as `coretemp` on a 256-core part, logs a warning and
omits the rest.

Measured with rezolus 5.28.0 on 2026-10-21, with only `hw_sensors` and
`rezolus_rusage` enabled, at a 5 second interval, one scrape per second for
150 seconds, against the same run with it off
(docs/journal/2026-09-17-sensors.md has the full data):

| Host | Values | Sweep p50 / max | Extra agent CPU |
| --- | ---: | --- | --- |
| EPYC 4564P, `bnxt_en` NIC (incl. 32 `Processor` cooling devices) | 41 | 21.9 / 45.7 ms | 120 ms (0.08% of a core) |
| Threadripper 1950X, 2 NVMe (incl. NVMe hwmon and 32 `Processor` cooling devices) | 44 | 26.6 / 33.4 ms | 40 ms (0.03%) |
| Threadripper 3970X, ASUS ROG Zenith II Extreme (incl. NVMe hwmon and 64 `Processor` cooling devices) | 93 | 323 / 354 ms | 83 ms (0.06%) |
| Raspberry Pi 4B (×2) | 4 | 0.17–0.18 / 0.36–11.8 ms | at most 34 ms (0.02%); the controls differed by up to 22 ms |

Most of the EPYC sweep is one `bnxt_en` port's temperature, at 20.9 ms per
read (median of 100); the other port takes 0.7 ms. The 1950X run
predates the `nvme` skip: its NVMe hwmon channels read at 7.6 and 14.4 ms
(median of 100, 10 ms apart), and its sweeps include them. Nearly all of the
3970X sweep is the `asusec` embedded-controller driver: one read per refresh
takes about 300 ms, and the rest about 30 µs; its NIC's MAC temperature adds
about 18 ms. About 2.8 ms of each sweep is CPU; the
rest is the worker waiting.

A Corsair AXi power supply is read through its Corsair Link USB dongle, USB ID
`1b1c:1c02`, which the `cp210x` driver exposes as `/dev/ttyUSBn`. Only an
AX1500i has been tested; another AXi model whose dongle has a different USB ID
is not found. Each PSU publishes input power, input voltage and input current
(the AC side, RMS), two temperatures and its fan speed, with
`source=corsair_axi`, `chip` set to the model the PSU reports (`AX1500i`) and
`device` the USB port (`1-13`). To leave the dongle alone:

```toml
[samplers.hw_sensors]
corsair_axi = false
```

The agent needs read-write access to the tty. Before opening it, the agent
checks in sysfs that the tty still belongs to a device with the dongle's USB
ID. It refuses the port if another process has set `TIOCEXCL` on it or holds a
`flock` on it, and otherwise locks it with `flock` before changing the port's
settings. The dongle is sent read requests and a setup command whose effect is
undocumented; no PSU register is written. The PSU's PMBus page is read when the
port is opened and again before a reading at most once a second. A page other
than 0 fails the port, and the agent does not switch it back, so the PSU's
readings stay absent until the page is 0 again. `cpsumon` sets page 0 at the
start of a readout and leaves page 2 at the end; no tool is known to leave it
on 0, and whether a power cycle resets it is not known. A process that already
has the port open without setting `TIOCEXCL` or taking a `flock`, such as
CyberPower's `pwrstatd` probing serial ports for a UPS, takes the PSU's
replies, and discovery reports an error (`no reply`, or a reply that does not
decode).

A reading does not reopen a port for 60 seconds after a failed open; discovery
tries again every 60 seconds. A failed reading, including a lost reply to the
page check, closes the port, and that register is not read for 1 second,
doubling on each consecutive failure up to 60 seconds. The port is closed on a
separate thread, because usb-serial's close can wait up to 30 seconds for
output to drain. A reading waits up to 100 ms for a previous close to return;
if it has not, readings of the port fail without waiting for the next second,
so a close that is draining costs at most 100 ms per second, and the 60-second
backoff does not apply. If discovery runs while that close is pending, the PSU
has no series until the next discovery. On an AX1500i the six readings and the
page check add about 35 ms to each sweep (two serial exchanges per register),
and a discovery that opens the port 42–46 ms. On the tested AX1500i the fan
reported 0 rpm up to 371 W input. Corsair HXi/RMi power supplies use other USB
IDs and are read by the kernel's `corsair-psu` hwmon driver.

`asusec` reports -40 °C for a temperature header with nothing connected.
Such a channel gets no slot and is not read on each sweep; discovery reads it
every 60 seconds and adds it once it reports another value.

Each family identifies a native channel with `sensor`, `source`, `chip`,
`channel`, and a native `label` when supplied by the kernel. `device` is the
last component of the device path: a PCI address such as `0000:0b:00.1`, a
platform or I2C device, `thermal_zoneN`, `cooling_deviceN`, or `hwmonN` for an
hwmon with no parent device (that one can renumber across reboots). `name` is a readable name, unique
within the family while the devices' paths differ in their last component, `<chip> <label or channel> <device>`, for example
`k10temp Tctl 0000:00:18.3`; when a driver repeats a label across channels,
the channel is added, `<chip> <label> (<channel>) <device>`. The Hardware
Sensors charts group by `name` when the recording has it and by `sensor`
otherwise; a recording that mixes both (it spans an agent upgrade, or combines
hosts on different versions) sums the series without `name` into one line. `board_model` and
`soc_compatible` preserve platform identity when available; `scope` records
verified board-specific interpretation. Derived power carries
`derived=voltage_x_current`.
Unknown boards retain native readings without inferred CPU/GPU associations.
Sensor slots are never reused for a different identity during the process;
each family supports at most 256 lifetime identities, reporting overflow.

| Metric | Type | Stored unit / interpretation |
| --- | --- | --- |
| `sensor_temperature` | Gauge | Millidegrees Celsius per temperature channel; signed |
| `sensor_power` | Gauge | Microwatts per channel; direct hwmon reading, checked INA3221 voltage × current, or Corsair AXi input power |
| `sensor_voltage` | Gauge | Millivolts per bus-voltage channel, or Corsair AXi AC input (RMS); excludes INA3221 shunt-voltage channels |
| `sensor_current` | Gauge | Milliamps per current channel, or Corsair AXi AC input (RMS) |
| `sensor_fan_speed` | Gauge | Measured revolutions per minute, including NVIDIA `pwm_tach/rpm` |
| `sensor_fan_pwm` | Gauge | Fan command on a 0–255 scale, not measured rotation |
| `sensor_cooling_state` | Gauge | Driver-defined cooling-state index, not a throttling percentage |

The Hardware Sensors dashboard plots every family separately by sensor, converting
temperature to Celsius, electrical measurements to W/V/A, and PWM to a fraction.
Native sensor sources can overlap thermal zones or existing GPU/drive readings;
these are distinct source series, not additive measurements. Power rails may
also overlap. Derived INA3221 power uses sequential voltage/current reads and
does not claim an atomic electrical sample.

The captured Thor fixture exposes GPU, CPU, two SoC thermal zones, and a junction
zone; INA3221 rail measurements; INA238 input power; fan PWM; and cooling states.
Thor INA238 input includes module and carrier, unlike Orin NX/Nano's module-only
VDD_IN. Orin layouts have synthetic test coverage, not hardware validation.
No NIC temperature is inferred from unlabeled external sensors.

This first sampler does not record configurable limits, trip points, fan modes,
or overcurrent event histories. A zero cooling state does not establish the
absence of every form of hardware throttling. See [hardware validation and
inventory commands](sensors-validation.md) for the remaining validation work.

### hw_sensors on macOS

On macOS the sampler reads two sources, and neither needs root:

- Temperatures, from the IOHIDEventSystem services on vendor usage page
  `0xff00`, usage 5. On Apple silicon these are the power manager's die and
  device sensors (`PMU tdie1`, `PMU tdev1`, ...), the battery gas gauge and
  the NAND. `IOHIDEventSystemClient` is private API: IOKit exports it, but
  the SDK has no header for it.
- Fan speeds, power-manager rail voltage, current and power, the charger
  input, system power and battery discharge power, from the System
  Management Controller (SMC) through the `AppleSMC` user client.

The sampler finds its sensors once, at startup; a sensor it does not find
then has no series. Reads are dispatched by consumer activity at most once
per `interval` (5 seconds by default), in a blocking task, as on Linux. A
read that fails is absent. Each sensor has `sensor` (the SMC key, or the HID
service's four-character location code), `name`, and `source` (`hid` or
`smc`). In a recording, `source` appears as `exported_source`, because the
recording's own `source` label takes precedence.

| Metric | Read from | `name` |
| --- | --- | --- |
| `sensor_temperature` | Each HID temperature service, one per location code (the SMC publishes some sensors as two services) | The service's `Product` |
| `sensor_fan_speed` | `F<n>Ac` for each of the `FNum` fans, at most ten | `fan <n>` |
| `sensor_voltage` | `VD0R`, and each rail's `V` key | `DC in`, and the rail |
| `sensor_current` | `ID0R`, and each rail's `I` key | `DC in`, and the rail |
| `sensor_power` | `PDTR`, `PSTR`, `PPBR`, and each rail's `P` key | `DC in`, `system`, `battery`, and the rail |

A rail is one that a HID voltage or current service on usage page `0xff08`
names. The service named `PMU vbuck0` at location `VP0b` is rail `PMU buck0`,
and its voltage, current and power are the SMC keys `VP0b`, `IP0b` and
`PP0b`. A voltage service's location must start with `V` and a current
service's with `I`. A location that is `VD0R` or `ID0R`, or whose power key
would be `PDTR`, `PSTR` or `PPBR`, is not a rail. The sampler does not read a
key the SMC does not have or that is not a 32-bit float; on an M4 Max, 14 of
the candidate keys are not read. When several sensors of one metric have the
same name, each has its `sensor` appended, as in `gas gauge battery (TG0B)`.

Apple does not document the SMC keys. `PDTR` (power from the charger), `VD0R`
and `ID0R` (its voltage and current) carry the meanings open-source SMC tools
give them. On an M4 Max on AC power, `VD0R` × `ID0R` matched `PDTR` within
0.5% in seven reads from 31 to 50 W, and each rail's power key equalled its
voltage times its current. The SMC updates these keys about once a second,
so a value can be up to a second older than the read that returned it.

`system` (`PSTR`) is the power the Mac consumes, from the charger and the
battery, not counting power going into the battery. `battery` (`PPBR`) is the
power the battery supplies. With the battery idle on AC power, `PSTR` equals
the previous second's `PDTR`, and `PPBR` reads about 0.4 W.

On an M4 Max on a Thunderbolt dock that held `PDTR` at about 57 W, with the
battery discharging under load, `PSTR` (about 97 W) read `PDTR` + `PPBR` +
1.2 W at the median over 116 one-second reads. The battery's own gauge
(`Voltage` × `InstantAmperage` of `AppleSmartBattery` in `ioreg`) updates
about once a minute while the current is steady, and every second or few
while it changes, holding each reading until the next. It read 36.1 W of
discharge at one update, and `PPBR` read 34.2 W in that second.

While the battery charges, `PPBR` reads about 0.4 W (up to 7.6 W for a few
seconds at a load step), so charging is not visible in `battery`. `DC in`
minus `system` is the power going into the battery: at the four gauge updates
before a load step, the gauge read 36.4, 72.6, 66.6 and 65.3 W, and the
previous second's `PDTR` minus the current `PSTR` read 36.3, 72.5, 66.3 and
65.4 W. At the seven updates during and after the step, the previous second's
`PDTR` minus the current `PSTR` reached each gauge reading one to two seconds
later. Because `PSTR` trails `PDTR` by a second, a single read of `DC in`
minus `system` is off by the change in `PDTR` over that second: 42 W at the
load step, and 46 W when charging stopped. Average it over a minute.

The SMC has many more temperature keys (281 reading between 10 and 120 °C on
an M4 Max), but their names are undocumented and differ between chips, so
they are not read. `sensor_fan_pwm` and `sensor_cooling_state` have no macOS
source. The sampler has not been run on an Intel Mac or on a Mac without a
battery.

On an M4 Max, with only `hw_sensors` and `rezolus_rusage` enabled at a 5
second interval and one scrape per second for 150 seconds, the sampler read
the 76 sensors other than `system` and `battery` per sweep in 34.5 ms at the
median, 38.0 ms at the 90th percentile and 324 ms at most (60 sweeps; four
took between 76 and 324 ms). The agent used 40 to 60 ms more CPU per run
than with the sampler off (0.03 to 0.04% of a core; two runs each). Thirty
back-to-back sweeps of the 78 sensors, `system` and `battery` included, took
33.0 ms at the median and 35.8 ms at most. Each SMC read takes about 165 µs
and each HID temperature read about 1 ms, nearly all of it waiting rather
than on CPU.

### thermal_pressure

macOS only. `thermal_pressure` is the thermal pressure level the operating
system reports to applications, from the `notify(3)` state of
`com.apple.system.thermalpressurelevel`. It needs no root. Each refresh calls
`notify_check`, a shared-memory check (16 to 50 ns on an M4 Max, varying with
the machine's load), and calls `notify_get_state` (10 to 34 µs) only when
`notify_check` reports a post, at startup, or after a failed check or read.
Over 1,200 one-second reads on an M4 Max, `notify_check` reported each of the
level's two rises and two falls. The levels are those of
`OSThermalPressureLevel` in `<libkern/OSThermalNotification.h>`:

| Value | Level |
| --- | --- |
| 0 | nominal |
| 1 | moderate |
| 2 | heavy |
| 3 | trapping |
| 4 | sleeping |

The level is the operating system's classification, not a measure of
throttling. Use `cpu_frequency` to see whether the CPU ran slower. On an
M4 Max with every CPU busy and a compute kernel on the GPU, read once a
second:

- Starting from cold, the level rose from 0 to 1 after 115 seconds of load
  in one run and 132 seconds in another, and to 2 two seconds later. In two
  later runs, started while the Mac was still warm, it reached 1 after 38 and
  51 seconds and 2 about 35 seconds after that. In the second run the fans
  averaged about 5,550 RPM when the level reached 2.
- In the second run, at level 0 under load, the performance cores'
  10-second medians were 4.47 to 4.51 GHz, except from 40 to 70 seconds into
  the load, when they were 3.50, 3.67 and 4.27 GHz. For the first minute at
  level 2 they were between 3.85 and 4.51 GHz, and after that between 2.75
  and 3.2 GHz. The efficiency cores ran at 2.59 GHz throughout.
- The level went back to 1 while the load continued (after 249 seconds of
  load in the first run, 242 in the second), and in the second run to 0 after
  301 seconds. In the last 20 seconds of that run's load, at level 0, the
  performance cores' 10-second medians were 2.64 and 3.26 GHz.

`NSProcessInfo.thermalState` read 1 (fair) at both level 1 and level 2. The
sampler has not been run on an Intel Mac or on Apple silicon other than the
M4 Max, and levels 3 and 4 have not been seen.

## Syscall

Metrics related to system calls. System calls are the interface between user
applications and the kernel. These metrics provide visibility into how
applications are interacting with the operating system, helping identify
inefficient patterns, excessive system call usage, or system call latency issues
that can impact performance.

### syscall

Instruments syscall enter and exit, with one program on each, to gather
syscall counts and syscall latency distributions. It replaced the
`syscall_counts` and `syscall_latency` samplers, which each had a program on
`sys_enter` (see docs/journal/2026-10-03-one-program-per-hook.md); a config
that still names them is read as `[samplers.syscall]`, with a warning. Its
two parts are the options `counts` and `latency`, both on by default, and
`cgroup_attribution` applies to the counts.

The counts help to identify excessive system calls or unexpected patterns of
system call usage.

| Metric | Description | Metadata |
|--------|-------------|----------|
| `syscall` | The number of syscalls by operation type on a per-CPU basis | `op={other,read,write,poll,lock,time,sleep,socket,yield,filesystem,memory,process,query,ipc,timer,event,sync,transfer,exec,clone,metadata}`, `id`: the CPU the syscall entered on |
| `cgroup_syscall` | The number of syscalls by operation type on a per-cgroup basis | `op={other,read,write,poll,lock,time,sleep,socket,yield,filesystem,memory,process,query,ipc,timer,event,sync,transfer,exec,clone,metadata}`, `name`: the name of the cgroup | |

The latency distributions track how long system calls take to complete,
which can reveal performance issues in the kernel or resource contention.
High system call latencies may indicate system-level bottlenecks.

| Metric | Description | Metadata |
|--------|-------------|----------|
| `syscall_latency` | Distribution of syscall latency | `op={other,read,write,poll,lock,time,sleep,socket,yield,filesystem,memory,process,query,ipc,timer,event,sync,transfer,exec,clone,metadata}` |

The `sync` class is `fsync`, `fdatasync`, `sync`, `syncfs` and `msync`: the
calls that block until data reaches the device. They are kept apart from
`filesystem` (lookups that usually complete from cache), `metadata` and
`memory` so that their latency, a device round trip, is visible on its own. The class
table is `syscall_lut()` in `src/agent/samplers/syscall/linux/mod.rs`.

The `transfer` class is the calls that move or duplicate data without a `read`
into a user buffer and a `write` out of it. `sendfile` copies between two file
descriptors inside the kernel. `copy_file_range` does the same between two
files, and the filesystem may share extents or copy on the server instead.
`splice` moves data between a pipe and another descriptor. `tee` duplicates a
pipe's contents into a second pipe without consuming them. `vmsplice` maps
user memory into a pipe, or fills user memory from one. `sendfile64`, a 32-bit
ABI call, is in the class too, but neither the x86_64 nor the aarch64 syscall
table has it. A server that switches to `sendfile` trades `read` and `write`
calls for these, so they have a class of their own. Agents before
6.0.0-alpha.217 count them as `other`.

The `exec` class is `execve` and `execveat`, and the `clone` class is the
calls that create a task: `clone`, `clone3`, `fork` and `vfork`. aarch64 has
only `clone` and `clone3`, and glibc's `fork()` and `pthread_create()` call
`clone` or `clone3` on both architectures, so `clone` counts threads as well
as processes. A call is counted when it enters, so both counters count every
attempt that seccomp lets through, failed or not; a call seccomp rejects is
not counted. This holds for 64-bit programs. A 32-bit program's calls carry
32-bit syscall numbers and are classed by what those numbers mean in the
64-bit table: on aarch64 its `fcntl64` and `socket` count as `exec` and its
`madvise` as `clone`; on x86_64 its `timerfd_create` and `oldolduname` count
as `exec`, its `setpgid` as `clone`, and its `execve` as `memory`. A call
counted as `clone` that returns 0 has no latency recorded.

`process` keeps the rest of process control: `exit`, `exit_group`, `wait4`,
`waitid`, `kill`, `tkill`, `tgkill`, `ptrace`, `prctl`, the process-group and
priority calls, and the scheduler-policy calls.

A latency is the time from a thread's entry into a call to its return from it,
matched by thread id. For `exec` that is:

- a failed exec: the time until the error is returned;
- a successful exec: the time to replace the program, until the thread returns
  into the new one. On an aarch64 kernel without the change that keeps the
  syscall number across exec (in mainline from 6.0, and in the stable
  releases 5.4.211, 5.10.137, 5.15.61, 5.18.18 and 5.19.2 and later in each
  series), that return carries no syscall number and is not recorded;
- a successful exec, on x86_64, of a 32-bit program by a 64-bit process:
  counted as `exec`, but the kernel reports its return with the 32-bit
  `execve` number, which is `munmap` in the 64-bit table, so the latency is
  recorded under `memory`. An x32 program's is recorded under `other`;
- an exec from a thread other than the process's first: not recorded, as a
  rule. The thread takes the first thread's id, and its return finds no entry
  under that id. If the first thread had called `exit` (not `exit_group`)
  before, its entry is still there, and the exec is recorded with a latency
  timed from that `exit`, which can be of any length;
- on x86_64, a program the kernel starts itself (a usermode helper, such as
  `modprobe` or a core dump pipe): the new task returns from its exec without
  having entered one, and is recorded under `exec` when its thread id holds an
  entry an earlier thread with that id left unmatched, with a latency of any
  length. aarch64 kernels do not trace that return.

So the `exec` latencies can hold rare values of any length.

For `clone` the latency is the caller's: the time to create the task, which
for a `fork` includes copying the page tables. A `vfork`, or a `clone` or
`clone3` with `CLONE_VFORK` as `posix_spawn()` makes, returns only when the
child has called exec or exited, so its latency includes the child's run until
then. The new task also returns from the call, with 0, but it never entered
it. That return is not recorded: on x86_64 the agent leaves it out, and
aarch64 kernels do not trace it.

Agents before 6.0.0-alpha.224 count `execve`, `execveat`, `clone`, `fork` and
`vfork` as `process`, and `clone3` as `other`, so `process` and `other` are
lower than in a recording from an earlier agent. How to compare the two is at
the end of this section. `clone3` cannot be told apart from the other
task-creation calls. On x86_64, earlier agents also recorded the new task's
return from a task-creation call, under `process` for `clone`, `fork` and
`vfork` and under `other` for `clone3`, timed from whatever entry its thread
id last left unmatched (often the `exit` of the previous thread with that id),
so their `process` and `other` latencies can hold values of any length that
this agent does not record. aarch64 kernels do not trace that return.

The `filesystem` and `metadata` classes split the filesystem calls by what
they cost. `filesystem` is the calls that open, close or look up a path, move
a descriptor's position, or read an inode's attributes, without changing a
directory or an inode: `open`, `openat`, `openat2`, `creat`, `close`, `lseek`,
`stat`, `fstat`, `lstat`, `newfstatat`, `statx`, `access`, `faccessat`,
`faccessat2`, `readlink`, `readlinkat`, `getdents`, `getdents64`, `getcwd`,
`chdir`, `fchdir`, the calls that read extended attributes (`getxattr`,
`lgetxattr`, `fgetxattr`, `getxattrat`, `listxattr`, `llistxattr`,
`flistxattr`, `listxattrat`) and `file_getattr`. On a cached path most
complete in a path walk. `metadata` is the calls that change a directory or an
inode, which take the directory's or the inode's lock and, on a journaling
filesystem, a transaction: `unlink`, `unlinkat`, `rename`, `renameat`,
`renameat2`, `link`, `linkat`, `symlink`, `symlinkat`, `mkdir`, `mkdirat`,
`rmdir`, `mknod`, `mknodat`, `truncate`, `ftruncate`, `chmod`, `fchmod`,
`fchmodat`, `fchmodat2`, `chown`, `fchown`, `lchown`, `fchownat`, `utime`,
`utimes`, `utimensat`, `futimesat`, the calls that set or remove extended
attributes (`setxattr`, `lsetxattr`, `fsetxattr`, `setxattrat`, `removexattr`,
`lremovexattr`, `fremovexattr`, `removexattrat`) and `file_setattr`. `creat`,
and an `open` that creates a file, are in `filesystem`: the class is by call,
not by flags. aarch64 has no `open`, `stat`, `readlink`, `access`, `unlink`,
`rename`, `mkdir` or `chmod`, only their `*at` forms (`openat`, `newfstatat`,
and so on). glibc's `stat()` and `lstat()` call `newfstatat` on aarch64, and
on x86_64 since glibc 2.33. Its `readlink()` calls `readlinkat` on aarch64 and
`readlink` on x86_64.

Agents before 6.0.0-alpha.245 count `unlink`, `rename`, `renameat`, `link`,
`symlink`, `mkdir`, `rmdir`, `truncate`, `ftruncate`, `chmod`, `fchmod`,
`chown`, `fchown`, `lchown`, `utime`, `utimes` and `utimensat` as
`filesystem`. They count these calls of the two classes as `other`: `openat2`,
`newfstatat`, `readlinkat`, `faccessat2`, the extended-attribute calls,
`file_getattr`, `unlinkat`, `renameat2`, `linkat`, `symlinkat`, `mkdirat`,
`mknod`, `mknodat`, `fchmodat`, `fchmodat2`, `fchownat`, `futimesat` and
`file_setattr`. No class of an earlier agent can be compared with `metadata`
alone.

To compare the counts with a recording from an agent from 6.0.0-alpha.224 up
to 6.0.0-alpha.244, compare the sum of `filesystem`, `metadata` and `other`
with its sum of `filesystem` and `other`. Calls moved between more classes
after older agents, so for one of those compare the sum of `filesystem`,
`metadata`, `process`, `exec`, `clone`, `transfer`, `sync`, `memory` and
`other` in each recording, leaving out the classes it does not have. For
`syscall_latency`, merge the histograms of the same classes before taking a
quantile, since quantiles do not add.

## TCP

Metrics related to TCP connections and performance.

### Network namespace scope

On Linux, TCP metrics come from two kinds of source, which cover different
parts of a host whose workloads run in network namespaces of their own (as
containers often do):

- **The agent's own network namespace only**: every `tcp_mib` metric. They are
  read from `/proc/net/snmp` and `/proc/net/netstat`, and those files show
  the counters of the network namespace of the process reading them. An agent
  in the host's namespace does not count the connections, retransmissions,
  losses or drops of a container that has its own namespace. An agent in a
  container counts those of the container's namespace. With host networking
  (`hostNetwork: true` in Kubernetes) that is the host's namespace; otherwise,
  in Kubernetes, it is the one that all the pod's containers share. For
  example, `tcp_established_connections` counts only connections in the
  agent's namespace, which can be fewer than on the whole host.
- **Every network namespace on the host**: the BPF samplers
  `tcp_connect_latency`, `tcp_packet_latency`, `tcp_receive`, `tcp_retransmit`
  and `tcp_traffic`. Their programs attach to kernel functions and tracepoints
  that sockets in every network namespace share (`tcp_v4_connect`,
  `tcp_v6_connect`, `inet_sock_set_state`, `tcp_destroy_sock`, `tcp_probe`,
  `tcp_rcv_space_adjust`, `tcp_rcv_established`, `tcp_retransmit_skb`,
  `tcp_sendmsg`, `tcp_cleanup_rbuf`) and do not filter by namespace.

On a host with containers that have their own namespaces, `tcp_retransmit`
(every namespace) can therefore be far higher than
`tcp_segments_retransmitted` (the agent's namespace), and `tcp_bytes` includes
the traffic of connections that `tcp_established_connections` leaves out. The
two retransmission counters also differ within one namespace; see the end of
[tcp_mib](#tcp_mib).

macOS has no network namespaces. The TCP samplers that run there (`tcp_mib`,
`tcp_retransmit` and `tcp_traffic`) cover the whole host.

### tcp_connect_latency

Measures the time from `connect()` on a TCP socket to the end of its
handshake, labeled by how the handshake ended. The start is the entry to
`tcp_v4_connect` or `tcp_v6_connect`; the end is the socket leaving
`SYN_SENT` (the `inet_sock_set_state` tracepoint). With
`TCP_FASTOPEN_CONNECT`, when the kernel will put data in the SYN, it sends the
SYN at the first write, so the time includes the wait before that write. The
`outcome` label is read at that transition:

- `established`: the socket became `ESTABLISHED`. A connect in `TCP_REPAIR`
  mode, as in a checkpoint restore, becomes `ESTABLISHED` with no handshake
  and is counted here.
- `refused`: the connect failed with `ECONNREFUSED`: a RST in reply to the
  SYN, or an ICMP port unreachable, which an iptables `REJECT` rule sends by
  default.
- `timeout`: the SYN retries ran out (`ETIMEDOUT`; `net.ipv4.tcp_syn_retries`,
  or the socket's `TCP_SYNCNT` or `TCP_USER_TIMEOUT`).
- `error`: the socket closed with another error, such as an ICMP host or
  network unreachable.
- `aborted`: the socket closed with no error: the caller closed it before an
  answer, or `connect()` failed after the socket entered `SYN_SENT`, such as
  with `EADDRNOTAVAIL` when no local port is free.

An ICMP error that arrives while a system call holds the socket lock, as
during `connect()`, does not close the socket. The kernel keeps its errno, as
it does for a route lookup that fails when a SYN is retransmitted. If the SYN
retries then run out, the connect is counted under the kept errno (`refused`
for a port unreachable, `error` otherwise), not `timeout`.

A `connect()` that fails before the socket enters `SYN_SENT`, such as one with
no route, is not counted, nor is a simultaneous open, which leaves `SYN_SENT`
for `SYN_RECV`. A later `connect()` on the same socket is timed from that call.
Agents before 6.0.0-alpha.120 time it from the failed call, or, on a socket
disconnected after a simultaneous open, from the connect that began that open.
The count of each histogram is the number of connects with that outcome while
fewer than 10,240 sockets have a connect in progress, a failed connect or a
simultaneous open not yet closed; connects beyond that are not counted. A query
over `tcp_connect_latency` without an `outcome` matcher merges every outcome,
including timeouts of seconds. Agents before 6.0.0-alpha.103 record one
unlabeled histogram, which also counts refused connects and ends the time at
the first segment received in `SYN_SENT`.

| Metric | Description | Metadata |
|--------|-------------|----------|
| `tcp_connect_latency` | Distribution of the time from `connect()` to the end of the handshake, in nanoseconds | `outcome`: `established`, `refused`, `timeout`, `error`, `aborted` |

On Linux, this sampler covers every network namespace on the host; see
[Network namespace scope](#network-namespace-scope).

### tcp_mib

TCP counters the kernel keeps as SNMP MIBs, read from the `TcpExt` section of
`/proc/net/netstat` and the `Tcp` section of `/proc/net/snmp` once per refresh.
These are counted by the kernel at each event site and are exposed only through
those two files, so this sampler reads procfs rather than attaching probes.
Each section is printed as a line of column names and a line of values; the
columns vary by kernel version and are matched by name. A column the running
kernel does not print leaves its metric absent rather than 0. The counts include
IPv4 and IPv6 together.

On Linux, every metric in this table covers only the agent's own network
namespace; see [Network namespace scope](#network-namespace-scope).

| Metric | Description | Metadata |
|--------|-------------|----------|
| `tcp_delayed_acks` | Delayed-ACK timer firings that sent an ACK (`DelayedACKs`), including firings first deferred because the socket was owned by the application | |
| `tcp_delayed_ack_deferrals` | Delayed-ACK timer firings that found the socket owned by the application and deferred the ACK until it was released (`DelayedACKLocked`) | |
| `tcp_duplicate_data_segments` | Duplicate data segments received (`DelayedACKLost`): ending at or below the next expected sequence number, or starting below it and failing the sequence or PAWS check. On each one the kernel sends its next ACKs immediately, up to 16 (quick-ACK mode). An accepted partial overlap is not counted; it gets a D-SACK (`tcp_dsacks_sent{kind="old"}`) |  |
| `tcp_rto_expirations` | Retransmission timer expirations plus SYN-ACK timeouts on pending connection requests (`TCPTimeouts`); not counted while the peer advertises a zero window | |
| `tcp_loss_probes` | Tail loss probes sent (`TCPLossProbes`) | |
| `tcp_loss_probe_recoveries` | Losses repaired by a tail loss probe that retransmitted the last segment, instead of an RTO (`TCPLossProbeRecovery`); probes that sent new data are not counted |  |
| `tcp_loss_retransmits` | Segments marked lost and retransmitted from the retransmit queue: `fast` during fast recovery, `slow_start` in the loss state entered on an RTO or a path MTU reduction (`TCPFastRetrans`, `TCPSlowStartRetrans`) | `kind={fast,slow_start}` |
| `tcp_retransmits_lost` | Retransmitted segments detected lost again (`TCPLostRetransmit`) | |
| `tcp_spurious_rtos` | RTOs that F-RTO found spurious and undid (`TCPSpuriousRTOs`) | |
| `tcp_fast_recoveries` | Entries into fast recovery, by whether the connection uses SACK (`TCPSackRecovery`, `TCPRenoRecovery`) | `kind={sack,reno}` |
| `tcp_dsacks_received` | ACKs received whose first SACK block is a D-SACK: below the cumulative ACK (`old`), or above it inside the second SACK block (`out_of_order`). The peer received a segment twice (`TCPDSACKRecv`, `TCPDSACKOfoRecv`) | `kind={old,out_of_order}` |
| `tcp_dsacks_sent` | D-SACKs sent for duplicate data below the next expected sequence number, or already held out of order (`TCPDSACKOldSent`, `TCPDSACKOfoSent`) | `kind={old,out_of_order}` |
| `tcp_zero_window_transitions` | Segments sent advertising a zero window after a non-zero one (`closed`), or a non-zero window after a zero one (`reopened`) (`TCPToZeroWindowAdv`, `TCPFromZeroWindowAdv`). A zero window advertised because the socket could not be charged memory for received data is not counted | `kind={closed,reopened}` |
| `tcp_zero_window_withheld` | Window selections that computed zero but advertised the current window, because an offered window is not shrunk (`TCPWantZeroWindowAdv`) | |
| `tcp_zero_window_drops` | Data segments dropped because the receive window was zero (`TCPZeroWindowDrop`) | |
| `tcp_prune_attempts` | Runs of the receive-queue pruner on a socket that could not be charged memory for an incoming segment (`PruneCalled`) | |
| `tcp_prune_failures` | Prune runs that could not bring receive memory under the buffer limit (`RcvPruned`). Usually followed by a drop counted in `tcp_rcvbuf_drops`; an in-order segment arriving at an empty receive queue is queued anyway |  |
| `tcp_out_of_order_prunes` | Times out-of-order data was discarded to free receive memory, once per pass that removed something, including passes from the retry loop after a prune (`OfoPruned`); can exceed `tcp_prune_attempts` |  |
| `tcp_collapsed_buffers` | Socket buffers freed by copying queued data into fewer, fuller buffers (`TCPRcvCollapsed`) | |
| `tcp_backlog_drops` | Segments dropped because the socket was owned by the application and its backlog plus receive memory exceeded twice the receive buffer plus half the send buffer plus 64 KiB, or the segment came from pfmemalloc reserves (`TCPBacklogDrop`) |  |
| `tcp_rcvbuf_drops` | Segments dropped because the socket could not be charged the memory to queue them: in order with a non-empty receive queue, or out of order (`TCPRcvQDrop`, `TCPOFODrop`) | `kind={in_order,out_of_order}` |
| `tcp_out_of_order_queued` | Segments placed in the out-of-order queue, including segments then discarded because the queue already held their data (`TCPOFOQueue`) |  |
| `tcp_memory_pressure_entries` | Times TCP entered memory pressure: total memory over the `tcp_mem` pressure threshold, or an skb or page allocation for sending failed (`TCPMemoryPressures`). The state is host-wide; the count lands in the namespace of the socket that triggered it |  |
| `tcp_autocorks` | Times a send held back a small segment while earlier data from the socket was still in the qdisc or device (`TCPAutoCorking`) | |
| `tcp_listen_overflows` | SYNs and handshake-completing ACKs dropped because the accept queue was full (`ListenOverflows`) | |
| `tcp_listen_drops` | Connection requests and handshake-completing ACKs a listener dropped for any reason, most overflows included (`ListenDrops`) | |
| `tcp_aborts` | Connections aborted, by reason: data after close, a zero-timeout `SO_LINGER` close, or an orphan with negative `TCP_LINGER2` having its FIN acknowledged (`data`); retries, probes or `TCP_USER_TIMEOUT` running out (`timeout`); orphans killed over `tcp_max_orphans` or the `tcp_mem` hard limit (`memory`); close with unread data (`close`); close in FIN-WAIT-2 with negative `TCP_LINGER2` (`linger`) (`TCPAbortOnData`, `TCPAbortOnTimeout`, `TCPAbortOnMemory`, `TCPAbortOnClose`, `TCPAbortOnLinger`) | `reason={data,timeout,memory,close,linger}` |
| `tcp_open_failures` | Connection attempts that failed: SYN-SENT or SYN-RECV to CLOSED, and pending passive opens reset (`AttemptFails`) | |
| `tcp_established_resets` | Connections moved to CLOSED directly from ESTABLISHED or CLOSE-WAIT (`EstabResets`) | |
| `tcp_input_errors` | Segments received in error (`InErrs`): a bad checksum, a data offset below the 20-byte minimum, a segment shorter than its header on the established fast path, or an unexpected SYN on an established connection |  |
| `tcp_checksum_errors` | Segments received with a bad checksum, also in `tcp_input_errors` (`InCsumErrors`) | |
| `tcp_resets_sent` | Segments sent with RST (`OutRsts`) | |
| `tcp_segments_retransmitted` | Segments retransmitted, in TSO/GSO segments, including tail loss probes and SYN-ACK retransmissions (`RetransSegs`) | |
| `tcp_established_connections` | Connections in ESTABLISHED or CLOSE-WAIT, a gauge (`CurrEstab`) | |

On macOS, see [TCP on macOS](#tcp-on-macos).

`tcp_segments_retransmitted` and `tcp_retransmit` (below) count different
things. The kernel adds to `RetransSegs` the segments of each retransmission
it hands to the transmit path, from every path including tail loss probes and
SYN-ACKs. `tcp_retransmit` adds, on entry to `tcp_retransmit_skb`, the
caller's upper bound on the segments to retransmit in that call, which can
exceed the number retransmitted and is counted even when the call returns
before retransmitting; tail loss probes and SYN-ACKs do not go through that
function. The probe also counts every network namespace on the host, while
`RetransSegs` covers only the agent's.

### tcp_packet_latency

Measures latency from a packet being received until application reads from the
socket. This metric captures how quickly applications respond to incoming data,
which can reveal application processing bottlenecks or inefficient socket read
patterns. High latencies here often indicate that applications aren't reading
from sockets promptly, which can lead to increased memory usage and network
bottlenecks.

| Metric | Description | Metadata |
|--------|-------------|----------|
| `tcp_packet_latency` | Distribution of latency from a socket becoming readable until a userspace read | |

On Linux, this sampler covers every network namespace on the host; see
[Network namespace scope](#network-namespace-scope).

### tcp_receive

Measures jitter and smoothed round trip time for TCP connections. These metrics
provide insights into network stability and latency. Jitter (variation in
latency) can severely impact real-time applications like video conferencing or
online gaming, while SRTT (Smoothed Round Trip Time) helps understand overall
network latency conditions that affect all TCP-based communications.

| Metric | Description | Metadata |
|--------|-------------|----------|
| `tcp_jitter` | Mean deviation of a TCP connection's round-trip time (mdev), sampled each time an established connection processes received data or ACKs | |
| `tcp_srtt` | Smoothed round-trip time of a TCP connection, sampled each time an established connection processes received data or ACKs | |

On Linux, this sampler covers every network namespace on the host; see
[Network namespace scope](#network-namespace-scope).

### tcp_retransmit

Counts TCP packet retransmissions. High retransmission rates may indicate
network congestion, packet loss, or connectivity issues that degrade network
performance and efficiency.

| Metric | Description | Metadata |
|--------|-------------|----------|
| `tcp_retransmit` | The number of TCP packets that were re-transmitted | |

On Linux, this sampler covers every network namespace on the host; see
[Network namespace scope](#network-namespace-scope).

On macOS, see [TCP on macOS](#tcp-on-macos).

### tcp_traffic

Samples TCP traffic to get metrics for TX/RX bytes and packets. These metrics
track the volume of TCP traffic, providing visibility into how much data is
being transferred over TCP connections. They help monitor application network
usage patterns, identify unexpected traffic spikes, and correlate application
behavior with network activity.

| Metric | Description | Metadata |
|--------|-------------|----------|
| `tcp_bytes` | The number of bytes transferred over TCP | `direction={receive,transmit}` |
| `tcp_packets` | The number of packets transferred over TCP | `direction={receive,transmit}` |
| `tcp_size` | Distribution of the size of TCP packets | `direction={receive,transmit}` |

On Linux, this sampler covers every network namespace on the host; see
[Network namespace scope](#network-namespace-scope).

On macOS, see [TCP on macOS](#tcp-on-macos).

#### TCP on macOS

On macOS, `tcp_mib`, `tcp_retransmit` and `tcp_traffic` read the kernel's
TCP statistics, the `net.inet.tcp.stats` sysctl that `netstat -s -p tcp`
prints, on each refresh and, while `tcp_traffic` runs, every 250 ms. The
kernel returns zeros to a process not running as root while
`net.inet.tcp.disable_access_to_stats` is set, which is the default, so the
agent needs root for them; without it the three samplers report themselves
unsupported. The counters cover IPv4 and IPv6 together.

| Metric | XNU counter |
|--------|-------------|
| `tcp_retransmit`, `tcp_segments_retransmitted` | `tcps_sndrexmitpack`: retransmissions of data sent |
| `tcp_delayed_acks` | `tcps_delack`: delayed-ACK timer firings that sent an ACK |
| `tcp_rto_expirations` | `tcps_rexmttimeo`: retransmission timer expirations |
| `tcp_checksum_errors` | `tcps_rcvbadsum`: segments received with a bad checksum |
| `tcp_input_errors` | `tcps_rcvbadsum`, `tcps_rcvbadoff` and `tcps_rcvshort`: a bad checksum, a bad data offset, or a segment shorter than its header or not pulled up for lack of mbufs |
| `tcp_bytes{direction="transmit"}` | `tcps_sndbyte`: data bytes sent for the first time |
| `tcp_bytes{direction="receive"}` | `tcps_rcvbyte` and `tcps_rcvoobyte`: data bytes of segments received in order with nothing queued for reassembly, and of segments received out of order |

The other metrics of these samplers are not set.

- `tcps_sndrexmitpack` counts a retransmission sent with TSO once however
  many segments it spans, so after an RTO it can be lower than the segments
  sent again, and it counts data only, so a retransmitted SYN or SYN-ACK is
  not included.
- `tcp_bytes{direction="receive"}` leaves out a segment that starts at the
  next expected byte while later data is queued for reassembly, mostly a
  retransmission from the peer or a reordered original, so it undercounts
  while the connection is losing or reordering packets. An
  out-of-order segment is counted in full before the kernel trims its
  overlap with segments already queued after it, so overlapping bytes are
  counted twice.
- `tcp_bytes` counts bytes when segments are sent and received; Linux counts
  them at the socket calls. `tcp_packets` and `tcp_size` count socket calls
  on Linux, which the macOS kernel does not count, and are not set.

The kernel's counters are 32 bits wide, and it updates them without
atomics, so a read can be higher than the next one. The agent keeps one
64-bit total per counter, shared by the three samplers, which starts at
zero at the first read and adds the increase since the previous read. A
fall of less than 256 MiB (2^28) is taken as a read lower than the previous
one and adds nothing, so a total is exact while its counter advances by less
than 2^32 - 2^28 between two reads. A larger advance loses a multiple of
2^32, and when it ends within 2^28 short of a multiple of 2^32 the total
holds until the counter advances by up to 256 MiB more. Reads happen when
the agent is scraped or streamed, and, while `tcp_traffic` runs, every 250
ms on a thread of the agent's own, which keeps the totals exact below 128
Gbit/s, less when the thread is delayed. Without `tcp_traffic`, the
counters `tcp_mib` and `tcp_retransmit` read count events, which stay far
below 2^32 between reads at any regular scrape or stream interval; an agent
left unread for days can lose a multiple of 2^32 on a busy counter.

## Rezolus

Metrics about Rezolus itself. These metrics provide visibility into Rezolus's
own resource consumption and performance. They're useful for monitoring the
overhead of Rezolus itself.

### rezolus_rusage

Samples resource utilization for Rezolus itself. This sampler tracks Rezolus's
CPU usage, memory consumption, and I/O operations.

| Metric | Description | Metadata |
|--------|-------------|----------|
| `rezolus_cpu_usage` | The amount of CPU time Rezolus was executing | `state={user,system}` |
| `rezolus_memory_usage_resident_set_size` | The total amount of memory allocated by Rezolus | |
| `rezolus_memory_page_reclaims` | The number of page faults which were serviced by reclaiming a page | |
| `rezolus_memory_page_faults` | The number of page faults which required an I/O operation | |
| `rezolus_blockio_operations` | The number of filesystem operations | `op={read,write}` |
| `rezolus_context_switch` | The number of context switches | `kind={voluntary,involuntary}` |

### BPF program statistics

Every BPF sampler publishes these for its own programs, with its name in the
`sampler` label. The agent reads them with one `bpf_prog_get_info_by_fd` call
per program on each refresh.

| Metric | Description | Metadata |
|--------|-------------|----------|
| `rezolus_bpf_run_time` | The time the sampler's BPF programs have been executing, summed over its programs | `unit=nanoseconds` |
| `rezolus_bpf_run_count` | The number of times the sampler's BPF programs have run, summed over its programs | |
| `rezolus_bpf_recursion_misses` | The runs of one BPF program that the kernel skipped | `program` |

`rezolus_bpf_run_time` and `rezolus_bpf_run_count` are counted by the kernel
only while BPF run-time statistics are on: with `bpf_stats = true` in
`[general]`, or the `kernel.bpf_stats_enabled` sysctl. That costs two clock
reads on every run of every BPF program on the host, so it is off by default.

#### Recursion misses

The kernel skips a run of a BPF program when a recursion guard is already
held on that CPU, and adds one to that program's `recursion_misses`. The
event that triggered the run is then missing from every metric the program
updates. The kernel counts misses whether or not run-time statistics are on,
and only on a miss, so the series costs nothing per event.

There are two guards:

- A `tp_btf`, `raw_tp`, `fentry` or `fexit` program has its own guard per
  CPU, held from before a run of the program starts until after it ends. A
  run is skipped when another run of the same program holds it.
- A `kprobe` or classic `tracepoint` program checks one guard per CPU shared
  by every program of those kinds (and perf event programs), Rezolus's or
  not. A run is skipped when any of them is running on the CPU, as from an
  interrupt, and also while a process on that CPU is inside a `bpf()` map
  operation, which raises the same guard with only migration disabled.

By attach type:

- **`tp_btf` and `raw_tp`.** The per-program guard exists from mainline 6.1;
  before that no run of these programs is skipped, and the series reads 0.
  Through 6.19 a tracepoint runs its programs with preemption off, so a run
  is skipped only when its hook fires inside another run of the program, as
  from an interrupt.
  **From 7.0**, a tracepoint calls its programs with preemption on: a program
  at a hook called from preemptible code can be preempted while it holds the
  guard, and every run of that program on that CPU is skipped until the
  preempted task runs again. On x86_64 and arm64, 7.0 and later cannot be
  built or booted without kernel preemption. On arm64 from 7.0 the guard is kept
  per interrupt level. **From 7.2** the same holds for `sys_enter` and
  `sys_exit`, which through 7.1 disable preemption around their programs
  themselves. These are the `syscall` sampler's hooks.
- **`fentry` and `fexit`** take their guard with only migration disabled, so
  on any kernel booted with preemption (`preempt=full`, `lazy` or RT) they
  can be preempted while holding it, before 7.0 as well.
- Hooks called with a spinlock held, interrupts off or bottom halves off
  cannot be preempted on a non-RT kernel, so their programs do not skip this
  way: `sched_switch`, `sched_wakeup`, `tlb_flush`, `netif_receive_skb` and
  `net_dev_start_xmit` among them.
- **`kprobe` and classic `tracepoint`** programs run with preemption off and
  are skipped under the shared guard above. Mainline counts those skips from
  6.7. The agent goes by the release number, so these programs have no series
  on an older kernel, including a distribution kernel with a lower number
  that backports the count (such as 5.14 in CentOS Stream 9).

**What it counts.** Skipped runs of one program, not skipped events of one
metric. A program can update several metrics, and one metric can be updated
by several programs (an entry hook and an exit hook, or a `tp_btf` program
and its `raw_tp` twin, of which only one is loaded). A skipped opener or
closer of a latency pair loses that sample. `rezolus_bpf_run_count` is summed
over a sampler's programs, so it does not give one program's miss rate:
`bpftool prog show` lists each program's `run_cnt` (with run statistics on)
and `recursion_misses` side by side. Read the sampler's code for what the
program updates.

**Labels.** One series per loaded program: `program` is the program's name
in the sampler's BPF object (for example `sys_enter_btf`), and `sampler` the
sampler. The number of series is the number of programs Rezolus loads, about
a hundred with every sampler on.

**When it is absent.** None of these is published as zero:

- a program that is not loaded (its twin is, or config turned it off);
- a program whose information the agent could not read on a refresh, for
  that refresh;
- every program on kernels older than 5.12, whose `bpf_prog_info` has no
  `recursion_misses`;
- `kprobe`, `kretprobe` and classic `tracepoint` programs on kernels older
  than 6.7, or when the agent cannot read the kernel release.

With `snapshot_format = "v2"` the agent also leaves out a group's entries at
zero, so a program with no misses has no series there.

The value is cumulative from the program's load, and the agent loads each
program once. A reading below the previous one counts in full.
