# Rezolus Design Principles

This document records the design principles Rezolus commits to. It exists for
two audiences:

- **Human contributors** evaluating a proposed change against the project's
  established design rules.
- **AI agents** working on the codebase, who use this document as a checklist
  before reviewing or writing instrumentation code.

The current scope is **BPF samplers**. Other scopes (userspace agent,
recorder/exporter, viewer) may be added as sibling top-level sections later;
the structure here is meant to grow without rework.

## BPF Samplers

The principles in this section apply to code under `src/agent/samplers/` and
`src/agent/bpf/`. They describe *why* the samplers are built the way they
are, not just *what* they do — the rationale matters because edge cases need
judgment, not rule-following.

The principles are listed in load-bearing order. Principle 1 is the
non-negotiable requirement; everything else is *how we meet it*.

### 1. Rezolus is a metrics agent, designed for fleetwide always-on production deployment

Not a tracer, not a profiler. The non-negotiable requirement: BPF probes are
light enough to leave on continuously across an entire fleet for the vast
majority of workloads. Every other principle in this section is *how we hold
to that target*.

*Caveat:* "light enough" is bounded by the rate of the kernel events being
instrumented and the per-probe entry cost. Workloads that drive any one
hot path at extreme rates — millions of packets per second, millions of
context switches per second, millions of syscalls per second, or millions
of block I/Os per second — can see measurable impact, both from the
cumulative entry/exit tax across all enabled probes and, at extreme
connection rates, from `tcp_connect_latency`, which runs a program on
every inet socket state change (TCP, and SCTP, DCCP or MPTCP where
present) and does an insert, a lookup and a delete per connect, and a
delete per destroyed socket. Less common patterns can trip the same
threshold for individual samplers (heavy mmap churn for `cpu/tlb_flush`,
throttle storms for `cpu/bandwidth`, PMU contention with other consumers
for `cpu/perf`) — the shape is always the same: one hot path firing at an
extreme rate. On those workloads the right answer is to run Rezolus on a
representative subset of machines, or to disable the specific samplers
driving the cost — not to treat it as a failure of the design.

**How to apply.**
- Treat any change that increases per-event work in a hot path as an overhead
  regression unless explicitly justified.
- Reject features whose cost scales with workload throughput (per-event
  ringbuf submission, stack walks, expensive helpers in hot paths).

**What we refuse.**
- Stack walking, flame graphs, per-event records — those belong in tracing
  and profiling tools, not Rezolus.
- Anything whose overhead is proportional to workload throughput rather than
  to kernel events of interest at fixed cost per event.

### 2. CO-RE on vanilla kernels

Rezolus runs against stock kernels with BTF. If kernel patches or custom
modules were on the table, the BPF entry/exit overhead would not be worth
paying — we would build the agent differently. Architecture-specific
`vmlinux.h` is checked in at `src/agent/bpf/{x86_64,aarch64}/vmlinux.h` so
builds are reproducible against a known-good kernel ABI snapshot rather than
depending on the build host's headers.

**Two distinct BTF requirements.** CO-RE relocations need BTF, but it may be
kernel-provided *or* supplied as an external file via the `btf_path` config —
the kernel need not expose its own. In contrast, BTF-typed program/helper
attach (`tp_btf`, `fentry`/`fexit`, `bpf_get_current_task_btf`) needs the
*kernel's own* BTF (`/sys/kernel/btf/vmlinux`) and cannot be satisfied by a
file. On kernels that lack in-kernel BTF (e.g. NVIDIA Tegra/L4T), Rezolus
detects this at startup (`kernel_has_btf`) and loads `raw_tp` variants of the
affected hooks instead, keeping CO-RE via the external BTF.

**How to apply.**
- New BPF code must use CO-RE (`BPF_CORE_READ`, `bpf_core_read`) for kernel
  field access.
- Updates to `vmlinux.h` are deliberate, version-pinned, and per-arch — not
  silently regenerated.

**What we refuse.**
- Patches that depend on kernel modifications, custom modules, or
  build-host kernel headers.
- BPF features that have not landed in the supported vanilla kernel
  baseline.

### 3. Bounded constant work per probe; lock-free common case; no event streams for measurement

No loops over arbitrarily-sized structures, no stack walks, no walking
process trees. No expensive helpers (`bpf_get_current_comm`, `bpf_d_path`)
on hot paths. Increments are `__atomic_fetch_add(__ATOMIC_RELAXED)`; no BPF
spin locks. We design *for* the verifier, not against it: bounded loops,
explicit bounds checks, `__always_inline` helpers, `bpf_ringbuf_reserve` to
keep large structs off the BPF stack.

**How to apply.**
- Each probe does O(1) work in the worst case.
- BPF→userspace ringbufs/perf-buffers are reserved for rare metadata (new
  cgroup, task lifecycle), not per-measurement events.
- Defensive bounds checks (`if (cgroup_id >= MAX_CGROUPS) return 0;`) are
  expected, not paranoia.

**What we refuse.**
- Per-event submission of measurements to userspace; that scales with
  workload throughput and can drop under load.
- Helpers or patterns that the verifier rejects on supported kernels —
  reframe the code, do not fight the verifier.

### 4. Probe-attach preference, lowest overhead first

`tp_btf` ≥ `raw_tp` > `tracepoint` > `fentry`/`fexit` > `kprobe`/`kretprobe`.
Use `kprobe` only when the target is `notrace`/inlined or no tracepoint
exists.

*Why `fentry` over `kprobe`:* nearly the same compatibility envelope (CO-RE
already requires BTF, principle 2; the exceptions are in the BTF caveat),
substantially lower per-call overhead, and
`fexit` exposes entry args + return value in one program — often eliminating
the side-maps that `kprobe`+`kretprobe` or `kprobe`+exit-tracepoint pairs
need today.

*BTF caveat.* The ordering above assumes in-kernel BTF. On a CO-RE-only kernel
(external BTF file, no `/sys/kernel/btf/vmlinux`) it collapses to `raw_tp` >
`tracepoint` > `kprobe`; `tp_btf` and `fentry`/`fexit` are unavailable. Hooks
that prefer `tp_btf` should ship a `raw_tp` twin sharing one `__always_inline`
body, selected at runtime via `kernel_has_btf` (or `kernel_btf_has_tracepoints`
for a module's tracepoint) and `BpfBuilder::disabled_programs` (see
`cpu/migrations`, `scheduler/runqueue`). `fentry`/`fexit` additionally needs
the target in BTF and a trampoline that can attach to it: aarch64 needs ftrace
direct calls (6.4+), and x86_64 trampolines take at most 6 arguments before
6.6. Select `fentry` twins with `kernel_can_fentry` (or `unused_twins` for a
list of hooks), never on `kernel_has_btf` alone, and give each a `kprobe`
twin where losing the hook matters. A hook with no twin that this kernel
cannot run goes to `BpfBuilder::unavailable_programs`, which reports it in the
sampler's status as unsupported; `disabled_programs` is for a program whose
twin does its work or that config turned off.

*Preemption limit.* `tp_btf`, `raw_tp` and `fentry`/`fexit` programs hold a
per-program, per-CPU recursion guard for each run, and the kernel skips any
run of the same program that finds it held on its CPU, adding one to the
program's `recursion_misses`. While the holder can be preempted, every event
at that hook on that CPU is lost until the holder runs again. On Linux 7.0
and later, a `tp_btf` or `raw_tp` program at a hook called from preemptible
code can skip events this way, and `sys_enter` and `sys_exit` can from 7.2;
`fentry`/`fexit` programs can on any preemptible kernel (`preempt=full`,
`lazy` or RT), before 7.0 too. x86_64 and arm64 7.0 kernels are always
preemptible. Hooks called with a spinlock held, interrupts off or bottom
halves off (`sched_switch`, `sched_wakeup`, `tlb_flush`,
`netif_receive_skb`) are not exposed on non-RT kernels. `kprobe` and classic
`tracepoint` programs are skipped instead while any program of those kinds,
or a `bpf()` map operation, holds the CPU's shared guard. The agent publishes
the skips per program as `rezolus_bpf_recursion_misses` (see
`docs/metrics.md`, "BPF program statistics"); a sampler whose hot hook shows
misses there undercounts.

**How to apply.**
- New samplers default to the highest-preference attach the target supports.
- Latency-style samplers prefer `fexit` to collapse the entry/exit pair into
  a single program.
- Existing `kprobe` attaches are migration candidates (see drift section).

**What we refuse.**
- `kprobe` use when a tracepoint exists for the same event.
- `kretprobe` use when `fexit` is available.

### 5. Arrays over hashmaps when the key is a bounded integer

`BPF_MAP_TYPE_ARRAY` for any key that fits a bounded integer space (PID,
CPU, cgroup id, syscall nr). Accept the bounded memory cost — even when only
a fraction of the keyspace is live. When the natural key is a kernel pointer
(`struct request*`, `struct sock*`) and the probe is on a per-packet or
per-event hot path, use a fixed array indexed by a hash of the pointer, each
slot one 64-bit word carrying a fingerprint of the key, and accept that a key
whose slot is taken is not measured (`tcp_packet_latency`). Fall back to
`BPF_MAP_TYPE_HASH` only for pointer keys off the hot path.

*Why:* BPF hashmap update cost — spinlock contention on `task_switch`-class
hot paths — is the dealbreaker, not just cycles. The bounded memory cost
(e.g. `MAX_PID = 4M` × `u64` × 3 arrays in `scheduler/runqueue` ≈ 96 MB) is
acceptable; hashmap latency in a hot probe is not.

**How to apply.**
- New per-PID, per-CPU, per-cgroup-id, or per-syscall maps use
  `BPF_MAP_TYPE_ARRAY` with `BPF_F_MMAPABLE`.
- Per-PID arrays are indexed through `pid_slot()` (`bpf/helpers.h`), not by
  the pid. Indexed by pid, eight entries share a cache line, so CPUs running
  threads with neighbouring pids write the same line. `pid_slot()` permutes
  each page so 48 consecutive pids use 48 different lines; `helpers.h` gives
  the line counts at other strides. Userspace that reads or labels a per-PID
  array by index uses the Rust `pid_slot`.
- Pointer keys on a hot path use a hashed array of one-word slots, with
  the miss rate stated next to it.
- A new `BPF_MAP_TYPE_HASH` requires a comment justifying why the key
  cannot be a bounded integer or a hashed slot.

**What we refuse.**
- Hashmaps on hot paths whose keys could be expressed as bounded integers
  with modest extra memory.
- Measurements with genuinely unbounded, non-pointer keys (e.g., per-flow
  tuple) handled by direct hashmap tracking; those need
  sampling/aggregation tricks instead.

### 6. Aggregate in BPF; mmap-direct from userspace

Counters and histograms live in `BPF_MAP_TYPE_ARRAY` maps with
`BPF_F_MMAPABLE`; userspace reads them via mmap with zero syscalls per
refresh.

*Why not `BPF_MAP_TYPE_PERCPU_ARRAY`:* it is not mmap-able, which would
force syscall reads on every refresh and defeat the design.

*Reads:* tolerate stale-but-aligned `u64` loads; we will catch the new
value next tick. Writes are `__atomic_fetch_add(__ATOMIC_RELAXED)`.

*Known ceiling:* `MAX_CPUS = 1024` is compile-time so BPF stride math stays
a constant; over-allocates on small machines, silently under-counts past
1024 CPUs. This is a known limitation.

**How to apply.**
- All hot-path counter/histogram maps use `BPF_F_MMAPABLE`.
- Userspace counter/histogram reads go through mmap, never through
  `bpf_map_lookup_elem`.

**What we refuse.**
- Per-refresh syscall reads of measurement data.
- BPF spin locks; userspace reader/writer locks on the read path.

### 7. Counter map layout matches the writer-concurrency pattern

Five counter strategies coexist in `src/agent/bpf/counters.rs`, and a
sixth, `process_table`, in `cpu_usage` (below). The choice is principled:

- **`Counters`** (per-CPU bank, cacheline-padded, summed at userspace) — for
  hot-path totals where many CPUs increment the same logical counter and
  write contention is the dominant cost.
- **`CpuCounters`** (same map layout, exposed as per-CPU breakdown) — same
  writer pattern, but per-CPU detail surfaces NUMA imbalance and hot-CPU
  skew at exposition time.
- **`PackedCounters`** (dense, no padding, mmap-attached directly to a
  metric group) — for high-cardinality keyed counters with one writer per
  slot at a time, such as per-task counters; padding would waste memory.
- **`CgroupCounters`** (`CGROUP_SHARDS` = 16 dense copies of a per-cgroup
  array, summed at refresh for the live cgroup slots) — for per-cgroup
  counters, which every CPU running one of the cgroup's tasks writes.
- **`FilesystemCounters`** (a cacheline-padded bank per CPU and filesystem
  slot, summed at refresh) — for per-filesystem counters, which every CPU
  writes.

Padding solves cross-CPU contention. A task runs on one CPU at a time, so
a per-task slot has one writer and packing wins. A cgroup's tasks run on
many CPUs at once, so one dense copy puts all of them on the same line.
Measured in a 56-vCPU KVM guest (7 L3 domains) with every sampler on and
4, 16 and 48 threads calling `getppid(2)` in one cgroup, `sys_enter` took
246-247, 299-305 and 503-508 ns per run with one copy and 142, 145 and 171
ns with 16 copies, none shared across two L3 caches. Copies assigned as
`cpu % 16`, each shared by CPUs in different L3 caches, left 280 ns at 48
threads, so the agent assigns copies from the L3 topology at startup
(`cgroup_shard_table()`; `cgroup_shard_of_cpu` in `bpf/cgroup.h`). A CPU
that sysfs does not list at startup writes copy `cpu % 16`. A copy
per possible CPU would remove the remaining sharing but costs 1.5 MiB per
CPU for the 47 maps (282 MiB at 192 CPUs); 16 copies cost 23.5 MiB on any
host. A sampler with a `cgroup_attribution` switch does not create its
cgroup maps when the switch is off.

`cpu_usage`'s `process_cpu_usage` is one `PackedCounters` copy whose slot
every CPU running one of the process's threads writes. The program on
`cpuacct_account_field` adds to it only when the task's utime or stime
advanced, which the kernel does about once per scheduler tick per busy
CPU, so a process's slot takes at most about one write per CPU per tick.
With tick-based accounting, ticks fire at the same time on every CPU
unless the kernel is booted with `skew_tick=1`, so those writes arrive
together. With that copy alone, in the same 56-vCPU guest
(HZ=250, 15.3k runs per second) with 48 spinning threads, the `cpu_usage`
programs took 306-314 ns per run with the threads in one process and
195-203 ns with 48 one-thread processes, against 162-177 ns without the
process counter: about 2 ms of CPU per second across the host. The cost
grows with the number of CPUs running the process and with HZ.

None of the five fits that slot. The array is indexed by pid, so the
`CgroupCounters` layout costs 32 MiB per copy, 512 MiB for `CGROUP_SHARDS`
copies, and the per-CPU layouts cost more. So `cpu_usage` has a sixth
layout, `process_table`: `CGROUP_SHARDS` copies assigned from the L3
topology as for `CgroupCounters`, each a direct-mapped table of 256
cache-line entries keyed by tgid and start time, 256 KiB in all. The agent
(`src/agent/samplers/cpu/linux/usage/process_table.rs`) gives an entry to a labelled process that used at least
half a CPU over a refresh, and frees it below an eighth. BPF adds to the
CPU's copy when the entry matches the task, and to `process_cpu_usage`
otherwise. Each refresh the agent moves the entries' counts into
`process_cpu_usage`, which stays the only exported map. In the same guest
the 1 × 48 case took 213 ns per run with the table (mean of four
interleaved rounds; 209 with 4,096 buckets), against 186 without the
process counter
([journal](journal/2026-10-27-process-cpu-usage-contention.md)).

**How to apply.**
- New samplers prefer `CpuCounters` over `Counters` (see also principle 9).
- Choose `PackedCounters` for per-task keyed counters and
  `CgroupCounters` (`cgroup_add()`/`cgroup_incr()` in `bpf/cgroup.h`) for
  per-cgroup ones. Per-cgroup gauges set by `array_set_if_larger` and
  rarely written counts keep one `PackedCounters` copy (`cpu_bandwidth`;
  `cpu_usage`'s `cgroup_exec` and `cgroup_exit_*`).
- Group widths (`COUNTER_GROUP_WIDTH` etc.) are sized to a whole number of
  cachelines (each cacheline is 8 × `u64` = 64 bytes); typical values are
  8 or 16.

**What we refuse.**
- Hand-rolling another counter strategy when one of the five fits.
  `process_table` exists because none did; a new layout records why in
  this principle.
- Padding `PackedCounters`-style keyed slots where each slot has one
  natural writer.

### 8. H2 (HDR-style) histograms in BPF; bounded relative error

Buckets are parameterized by `(grouping_power, max_power)`; the codebase
standardizes on `grouping_power = 3` (~6.25% max relative error, 496
buckets) across all current histograms.

*Why not built-in / log2 / linear:* none give bounded relative error across
the wide value ranges Rezolus measures (latencies from ns to seconds, sizes
from bytes to GB).

*Why we accept the BPF-side complexity:* H2 indexing requires CLZ; BPF
cannot loop, so CLZ is implemented as a 6-deep branch tree
(`src/agent/bpf/histogram.h`).

*Histograms are per-CPU sharded.* Each histogram map holds one slice of
buckets per possible CPU (`histogram_index()` in `bpf/helpers.h`), and
userspace sums the slices on read. With grouping power 3, the 8 buckets of
one power of two are one 64-byte cache line, so every value in
[1024, 2048) ns increments the same line however the values spread across
buckets; unsharded, every CPU recording latencies in that range would
write it. This was measured in a 56-vCPU KVM guest (7 L3 domains) with
threads calling `getppid(2)` in a loop, their thread ids spaced so the
per-thread map did not share cache lines. A `sys_exit` program writing one
shared histogram took 207, 263 and 284-294 ns per run at 4, 16 and 48
threads, against 96, 97 and 116 with per-CPU slices and 87, 89 and 104 with
no write.

The cost is memory: the kernel allocates every slice when the map is
created, and the agent mmaps and reads the whole map, so the same pages
count in its RSS. A slice is 3968 bytes; at 192 CPUs that is 744 KiB per
histogram, 42 MiB for the 58 histograms at the time of writing, and
225 MiB for those at 1024 possible CPUs. Each read also sums every slice:
with every sampler on at 56 CPUs the agent used about 0.7 ms more CPU per
`/metrics/json` read than with unsharded histograms (0.35-1.0 ms pairing
the extremes of two runs per build of 600 reads each), and the cost grows
with the number of possible CPUs. The map is declared for `MAX_CPUS`
slices and the builder sets it to the possible CPUs before load.

*Read shear:* userspace reads buckets non-atomically; this does not bias
percentile estimates meaningfully.

**How to apply.**
- Use `histogram_incr(&map, HISTOGRAM_POWER, value)` from
  `src/agent/bpf/helpers.h` with `HISTOGRAM_POWER = 3`, or
  `histogram_index()` for the index; never `value_to_index()` alone.
- Declare the map with `HISTOGRAM_BUCKETS * HISTOGRAM_SLICES` entries and
  register it with `.histogram()`, which sizes it and sums the slices.
- Deviate from `grouping_power = 3` only with a documented reason in the
  sampler.

**What we refuse.**
- Pure log2 / linear histograms when the value range demands bounded
  relative error.
- A histogram map in which two CPUs increment buckets in the same cache
  line.

### 9. The agent exposes detail; aggregation lives downstream

Two dimensions, same theme:

- **Distributions over summaries.** Histograms flow through the agent →
  exposition → recorder/viewer pipeline as full bucket arrays. Percentile
  choice and time-window choice live downstream (exporter, viewer,
  PromQL). The agent does not pre-compute p50/p99/etc.
- **Per-CPU over totals.** New samplers prefer `CpuCounters` and expose
  per-CPU values; callers wanting a total can sum downstream (the Rezolus
  Exporter is the natural place).

*Why:* you cannot recover a distribution from a percentile, but you can
compute any percentile from a distribution. Equivalently: per-CPU detail
surfaces NUMA imbalance, irq-affinity issues, and hot-CPU saturation;
summing is cheap and reversible — un-summing is impossible.

**How to apply.**
- Histograms are exported as full bucket arrays.
- New samplers default to `CpuCounters` (see principle 7).
- Existing `Counters`-using samplers are migration candidates (see drift
  section).

**What we refuse.**
- Pre-computing percentile scalars in the agent.
- Summing across CPUs in the agent for new samplers when per-CPU detail
  could be surfaced.

### 10. The agent never samples on its own clock; consumers drive cadence

Counters, gauges, and histograms live in mmap'd memory; the agent does no
periodic flushing or downsampling. Recorder, exporter, viewer's live mode,
and MCP queries each drive their own read cadence. Reading is memory
reads against the mmap'd arrays plus summing per-CPU histogram slices
(principle 8), with no syscalls, so multiple consumers at independent
cadences cost little.

*Why this matters:* it cleanly separates "produce metrics" from "decide
when to record them," and makes mmap-direct reads the right architecture.
If the agent had to push at a cadence, it would need explicit timing logic.

**How to apply.**
- New samplers expose state through metrics, not through periodic
  callbacks.
- Refresh logic on the userspace side reads mmap'd state on demand.

**What we refuse.**
- Agent-side timers that flush, decay, or downsample metrics.
- Coupling between collection cadence and exposition cadence.

**Exception: widening a narrow kernel counter.** A counter the kernel keeps
in 32 bits can wrap more than once between two consumer reads, and the lost
wraps cannot be recovered. A sampler over such a counter may read it on its
own timer, often enough that it cannot advance by the counter's range or
more between reads (for `tcp::macos`, 2^32 less the 256 MiB it accepts as a
racing update), to keep a 64-bit total; the timer updates that total and
sets no metric, and `refresh()` still reads the source itself. macOS
`tcp_traffic` does this, reading `net.inet.tcp.stats` every 250 ms
(`tcp::macos`).

### 11. Prefer to combine samplers to share probes

`kprobe`/`tracepoint` entry+exit overhead per probe is the real tax, not
the work inside the probe. If two metrics need data from the same hook,
share one probe rather than attaching twice.

*Counter-pressure:* separate samplers are independently configurable via
the agent's TOML config; combining them merges that knob. Acceptable
tradeoff — overhead beats configurability granularity for samplers that
genuinely share a hook.

*Acknowledged drift:* the current codebase has duplicate attaches (see
drift section).

**How to apply.**
- Before adding a sampler that attaches to an already-instrumented hook,
  consolidate into the existing sampler.
- A combined sampler tracks all needed metrics from one probe; over-
  instrumenting cheaply beats double-paying entry/exit overhead.

**What we refuse.**
- Adding a second `kprobe`/`tracepoint` attach for a hook another sampler
  already covers, when consolidation is feasible.

### 12. Cross-cutting BPF infrastructure lives in shared headers, not per-sampler

Reusable BPF building blocks live in shared headers and are reached for by
new samplers, not reinvented:

- `src/agent/bpf/cgroup.h` — cgroup attribution helpers.
- `src/agent/bpf/task.h` — task tracking helpers.
- `src/agent/bpf/helpers.h` — `array_add`, `array_set_if_larger`,
  `histogram_incr`, `histogram_index`, `pid_slot`.
- `src/agent/bpf/histogram.h` — CLZ + H2 indexing.

*Why:* anti-drift insurance — the next sampler should not grow a duplicate
`clz()` or its own cgroup-walk routine.

**How to apply.**
- New samplers `#include` from `src/agent/bpf/` and call existing helpers.
- Reusable cross-sampler patterns are added to the shared headers, not
  copied into the next sampler.

**What we refuse.**
- A duplicate `clz()`, cgroup walker, or histogram indexer in a new
  sampler.

### 13. Userspace overhead is part of the budget

RSS, refresh CPU, and exposition cost are held to the same always-on bar
as the BPF side. The agent's userspace footprint is not a free axis to
trade against BPF cleanliness; both sides matter.

The recent RSS reduction work (~500 MB → ~80 MB), `SparseCounterGroup` for
high-cardinality metrics, mmap-direct reads avoiding intermediate copies,
and careful label cardinality discipline are all expressions of this
principle.

**How to apply.**
- A sampler's userspace refresh path is bounded constant or O(active
  keys), not O(full keyspace) and not proportional to workload throughput.
  Per-CPU state (`CpuCounters`, histogram slices) is read once per
  possible CPU, so those reads are O(possible CPUs); a histogram slice is
  496 `u64`s, against 8-32 for a counter bank (principle 8).
- High-cardinality metrics use sparse representations.

**What we refuse.**
- A clean BPF program paired with an O(N) userspace refresh.
- Cardinality growth without a sparse-representation strategy.

### 14. Tolerate benign races for monotone values

`array_set_if_larger` (`src/agent/bpf/helpers.h`) is a non-atomic
load+compare+store, used for high-water-mark tracking
(`bandwidth_throttled_time`, etc.). Losing an
occasional update is fine: the next observation catches up because the
value is monotone.

**How to apply.**
- Use relaxed atomics by default.
- Benign-race non-atomic patterns are acceptable for
  monotonically-increasing values where occasional missed updates
  self-heal, and must be commented as such.

**What we refuse.**
- Non-atomic patterns on values that are not monotone or where missed
  updates do not self-heal.
- Uncommented benign-race code; the comment is part of the contract.

### 15. Prefer BPF probes (or `perf_event_open`) over parsing procfs/sysfs

When the same metric is reachable from a BPF probe or a hardware/software
perf counter, prefer that over parsing `/proc` or `/sys` text files on
every refresh. Two reasons:

- **Cost.** A procfs/sysfs read is `rewind` + `read` + UTF-8 parse on
  every refresh, with the kernel formatting the file from internal
  state on each read. The cost scales with the file size and is paid in
  full at every sampling tick. A BPF counter is a single mmap'd `u64`
  load (principle 6). At high sampling frequencies the difference
  dominates the agent's userspace budget (principle 13).
- **Resolution.** Many procfs/sysfs counters are exposed at a
  coarser granularity than the underlying kernel state, or are
  pre-aggregated in ways we cannot influence. A BPF probe lets us
  define the aggregation we actually want.

Discovery is the explicit exception. Walking `/sys/devices/system/cpu`
once at startup to enumerate CPU IDs, reading
`/sys/bus/event_source/devices/.../type` to find a perf event source,
or listing `/sys/class/net` to enumerate interfaces is not on a hot
path and is fine.

A small set of metrics genuinely have no useful BPF or perf hook —
some kernel-internal gauges only surface through procfs. Those keep
parsing the file, but the choice should be deliberate, not the default.

**How to apply.**
- A new sampler whose data is reachable from a tracepoint, `fentry`,
  `kprobe`, or `perf_event_open` counter should use that, not parse a
  file on every refresh.
- One-time discovery via sysfs/procfs at startup is fine. Per-refresh
  parsing is the pattern to avoid.
- If procfs is the only viable source, document why in the sampler
  module so a later reviewer does not have to rediscover it.

**What we refuse.**
- Reading `/proc/stat`, `/proc/meminfo`, `/proc/vmstat`, or similar on
  every refresh when the same data is reachable from a BPF probe or a
  perf counter at comparable or lower cost.

### 16. Measure sampler overhead; ship the number

"Bounded", "low", "negligible", "small" are claims about a *number*. State
the number. A sampler's per-refresh cost is measured on real hardware at
fleet-representative scale and reported in the effort's record (journal
close-out / PR), the same way a benchmark is. Overhead reasoned from code
shape is a guess, not a measurement — and guesses about cost are wrong in
exactly the cases that matter.

*Why this matters — the failure mode is specific.* The cost alarms in this
doc (principles 13, 15) fire loudly for an *obvious* offender like per-refresh
`/proc` parsing. They do **not** fire for a sampler that is a *legitimate*
principle-15 exception — sysfs is genuinely the only source (drive temperature,
a vendor SMI temperature call, an ioctl). There, "prefer BPF" has nothing to
say, so nothing catches an expensive read *except measuring it*. The
`drivehealth` sampler was reasoned as "bounded per-refresh cost — MET"; the
first measurement showed **~83 ms per refresh** for 22 drives, because reading a
drive's temperature issues a command to the physical drive (~4–8 ms each) —
invisible to code review, obvious on the first measurement (the per-sampler
`sampling latency: N us` debug line). The exception is exactly where you must
measure, because it is exactly where no other check protects you.

**How to measure.** Build; run the agent with only the sampler enabled and
`[log] level = "debug"`; scrape a few times; read the `<name> sampling
latency: N us` line. Do it at the worst case the fleet will hit (max drive /
CPU / process / interface count), not the dev box's trivial count.

**How to apply.**
- Every sampler add/change reports a *measured* per-refresh cost (µs at
  representative scale) in its journal close-out / PR.
- A refresh that touches a non-mmap source (sysfs, an ioctl, an SMI/library
  call, a page-table walk) is measured, never assumed cheap — that is where
  cost hides.
- Measure the worst case, not the dev box: cost usually scales with device /
  CPU / process count.

**What we refuse.**
- "Bounded" / "low overhead" as a GO claim with no measured number behind it.
- Reasoning about refresh cost from code shape instead of measuring it.
- Measuring only on a host with a trivial device / process count.

### 17. Expensive userspace reads: throttle and decouple from the scrape cadence

Principle 10 (consumers drive cadence, no agent-side clock) holds *because*
normal reads are free mmap loads. When a userspace refresh instead reads an
**expensive or slow** source — sysfs that issues a device command
(`drivetemp` → ATA), a vendor SMI/library call, an ioctl, a page-table walk —
letting consumers drive it at the snapshot-TTL rate (up to ~100 Hz) is exactly
wrong: it burns CPU, hammers hardware with commands, defeats device power
management, and adds no signal for a value that moves on the order of seconds.

Such a sampler reads on its **own bounded cadence** (a configurable interval,
throttled independent of the TTL) and serves the cached value from `refresh()`.
The read runs **off the async worker** (`spawn_blocking` or a background
thread), never inline, so a slow or hung device read cannot stall the runtime
or block other samplers. This is a deliberate, *documented* departure from
principle 10, justified by the source being a command/walk rather than an mmap
load. `drivehealth` applies this: it reads temperature via pass-through ioctl
(no module), throttled to a 60 s default interval and dispatched via
`spawn_blocking`, so `refresh()`'s sample-cycle contribution is ~2 µs while the
~176 ms full-drive sweep (23 drives, measured) runs off-cycle once per interval.

**How to apply.**
- A refresh over a non-mmap, cost-bearing source gets its own minimum re-read
  interval (configurable), and serves cached values between reads.
- Dispatch the read off the async runtime; add a bound/timeout where the
  source can hang (a spun-down or failing drive).
- Document the principle-10 departure in the sampler module, with the reason.

**What we refuse.**
- A synchronous, cost-bearing device / procfs read on the sample cycle at
  scrape cadence.
- Blocking a Tokio worker on a device read inside `refresh()`.
- An undocumented cadence departure from principle 10.

---

### 18. Acquisition groups: one window per read section, stamped last

A metric's acquisition window belongs to the **read section** that produced
it, not to the metric. A read section is one bracket over one source — a BPF
map sweep, a batch of like-entity map reads, a device sweep — and every
metric it fills shares its single window. This replaced per-entry
`set_with_window` stamping, whose windows encoded sweep position rather than
observation facts and tripled `.rez` column counts (journal
`2026-08-17-window-sidecar-cost.md`, proposal 2; measured acceptance in
`2026-08-19-v3-format-acceptance.md`).

**The machinery.** A sampler declares `AcquisitionGroup` statics (registered
on `samplers::ACQUISITION_GROUPS`) and brackets each read section with
`group.acquire()` → set plain values → `guard.finish()`. Rules the bracket
enforces, and that reviewers must protect:

- **Stamp last.** `finish()` publishes the window after the values, so a
  racing scrape can pair values with the previous window (lag — honest)
  but never with a future one (lead — a confident claim about data older
  than the window says). The bracket therefore spans the member `set()`
  calls; do not "tighten" it — the width is a deliberate upper bound on
  the read span, which over-states `rate()` uncertainty, never
  under-states it.
- **Error paths discard.** A failed read returns without `finish()` (drop
  discards; `discard()` says it explicitly). The previous window stands,
  and consumers see "nothing new" — missing beats wrong.
- **One writer per group.** The seqlock slot detects torn reads, not torn
  writers. A sampler with a blocking/async probe task stamps from that
  task only.
- **Granularity: like entities collapse, families do not.** Instances
  distinguished by a label within one metric family (syscall classes,
  block-op types, per-CPU banks, drives) share their sweep's single group;
  different metric families keep their own groups even when read
  back-to-back. `cpu_usage` reads four per-CPU counter maps = four groups;
  two of them hold two families each (`cpu_usage` with
  `cpu_usage_exited_tasks`, `process_exec` with `process_exit`) because each
  pair is one map, read in one sweep, so it is one read section;
  `syscall_latency` is one family with an instance per syscall class = one
  group.
- **Device-visit sweeps** (`gpu_amd_smi`, `gpu_nvidia`): a loop that visits
  each device once and issues several independently-fallible calls per
  visit is ONE group, even though those calls span metric families — the
  read section is device-major by a property of the source itself
  (per-device handles reached one at a time), and splitting it family-major
  without restructuring the loop would just emit several groups all
  wearing one identical whole-loop window: no new information, pure schema
  bloat. This is a distinct archetype, not a loosening of the family rule
  above — it applies only when (a) the loop visits like entities, (b) the
  per-visit calls are independently fallible with no phase boundary between
  them, and (c) the families genuinely cannot be read family-major without
  re-visiting every device once per family. Accepted cost: a call that
  keeps failing for one device retains its stale value under a window that
  just got freshly stamped by the OTHER calls in that same visit — the same
  trade `drivehealth` already makes across drives, named explicitly here so
  it's a known, documented property of the archetype rather than a
  surprise a reviewer has to rediscover.
- **Membership comes from registration, not values.** A declared group's
  schema is what the sampler registers (bounded by real population — e.g.
  possible CPUs, never the array capacity); a quiet member reports zero,
  it does not vanish. Value-sentinel membership is a V2 transitional
  behavior confined to the un-migrated default groups. One exception: a
  declared group of histograms is published from its first stamp, and its
  histograms are left out until then rather than published with no values.
  A histogram group no sampler on the host reads, such as one from a Linux
  `stats.rs` compiled on macOS, is never stamped and never published. An
  unstamped declared group of counters or gauges is still published, with
  null members. A declared group must hold only histograms or no
  histograms; a test (`no_declared_group_mixes_histograms_with_other_metrics`)
  checks this.
- **A changing population may revise its bound on every read.** Most groups
  set `set_member_bound` once at init from a boot-fixed population. A
  sampler whose population changes while it runs — the `filesystem` sweep,
  as mounts come and go — may store a new bound each read, from the group's
  single writer, before stamping the window. The snapshot builder reads the
  bound once per build, so every family of the group has the same members
  in one snapshot: those of the bound it read, which can be one sweep older
  than the window. Accepted cost: it reads values and labels per family
  without locking out that writer, so a read landing mid-snapshot can
  publish a member's new reading in some families and its old one in
  others for that one snapshot, and each membership change is a
  schema change in recordings. Never a fixed bound at
  array capacity (empty rows in every snapshot), and never a bound frozen at
  the startup count (later members invisible).
- **Reader-stamped groups: the acquisition is the exposition read.** A
  mmap-direct `PackedCounters` group has no sampler `refresh()` read to
  bracket — the snapshot builder's own walk IS the acquisition, so
  `create`/`create_v3` acquire/mark_end/finish it themselves
  (`AcquisitionGroup::set_reader_stamped`). The published window therefore
  describes when the builder READ the value out of the BPF map, not any
  property of when the counter itself last changed — an artifact of how
  the value is exposed, not a staleness claim. It is still an honest,
  deliberate upper bound (marking the end immediately after that group's
  member reads, not at eventual publish, keeps the width to the group's
  own read span rather than whole-walk time). When a step before the read
  fixes some members' values, the window begins no later than that step
  (`AcquisitionGroup::values_fixed_at`): `cpu_usage` moves `process_table`'s
  counts into `process_cpu_usage` before the read, so while any table entry
  is in use, and for the refresh that drains the last one, the
  `cpu_usage_process` window begins no later than the move. One
  exception on magnitude:
  V2's `task_cpu_usage` and `process_cpu_usage` spans include their full
  capacity walks — kept deliberately for ringbuf-loss robustness (see the
  comment at the V2 reader-stamped arm in `snapshot.rs`) — so those two
  metrics' V2 windows are millisecond-scale.

**What we refuse.**
- Per-entry window stamping in new or migrated samplers.
- A window published before its values, or stamped on a failed read.
- One group shared by two read sections, or two writers stamping one group.
- Splitting like-entity sweeps into per-entity groups (the 16-acquisition
  syscall_latency shape this design exists to remove).

**Not yet migrated** (windows still per-entry or absent): `cpu_bandwidth`'s
two ringbuf-populated cgroup gauges (`cgroup_cpu_bandwidth_quota`,
`cgroup_cpu_bandwidth_period_duration` — set via a `ringbuf_handler`, not
mmap-attached, so they are not `PackedCounters` and wave-2 Part A's
reader-stamped migration does not cover them; they still fall into their
sampler's windowless default group) and `cgroup_cpuset_cpus` (set by
`cpu_bandwidth`'s cpuset walk, which runs on its own thread only after an event
and at most once per interval; a window stamped by the walk would advance only
then, and `/metrics/stream` sends a group only when its window advances, so the
gauge would reach a recording once per walk, possibly once per agent run; it
stays in the windowless default group, sent every tick), plus external metrics (`record`/
push-ingested values carried on `ExternalMetric`, which stamps its own
per-value `Window` from the *source's* observation, not a Rezolus read
section — structurally outside acquisition-group discipline, not a pending
migration). `PackedCounters` (mmap-direct per-task counters and `cpu_bandwidth`'s
cgroup maps — its
acquisition is the exposition read, bracketed by `create`/`create_v3`
themselves) migrated in wave-2 Part A; declared reader-stamped groups use
metadata-presence membership (`load_metadata(idx).is_some()`), never
`0..entries()`, so a `MAX_PID`-scale group like `task_cpu_usage` never walks
its full backing capacity. Wave-2 Part B migrated the last refresh-read
samplers — `memory/meminfo`, `memory/vmstat`, `cpu/cores`, `drivehealth`,
`gpu/amd` (SMI), `gpu/nvidia` — each to one `AcquisitionGroup` per read
section (drivehealth and both GPU samplers collapse their whole per-drive/
per-device sweep into a single group per principle 18's "device sweep"
read-section shape, matching the like-entities rule; memory/cpu-cores are
one procfs/sysfs read each). `gpu_amd_pmu` (rocprofiler hardware counters)
is one group, `gpu_amd_pmu_devices`: `refresh` copies the per-GPU totals its
worker threads accumulate, one `sample` call per GPU, and the window begins no
later than the oldest worker's last accumulation.

A gap-closure pass (both waves had missed these; caught by the on-host
measurement in `2026-08-19-v3-format-acceptance.md`'s wave-2 addendum)
migrated the perf-event-backed per-CPU counter samplers: `cpu/dtlb`,
`cpu/l3`, `cpu/frequency`, `cpu/branch`, and `cpu/perf`'s base per-CPU
`cpu_cycles`/`cpu_instructions` (its cgroup counters were already
reader-stamped `PackedCounters` from Part A and were left alone). These are
a **fourth read-machinery shape**, distinct from BPF `Counters`/
`CpuCounters`/`PackedCounters`: a sampler-owned OS thread (one thread
sweeping every CPU/domain, or one thread per CPU/domain under `is_virt()`)
reads `perf_event` counters, synchronized with the async `refresh()` task by
a trigger/notify handshake (`SyncPrimitive`). The async task never touches a
metric value itself, but it is still the correct single writer: it uniquely
spans "before trigger" through "after every thread's `join_all`-confirmed
completion," which is exactly the bracket principle 18 asks for — `finish()`
only runs once `join_all` proves every thread's `set()` calls are done, so
the bracket cannot outrun the values it covers, and the perf thread(s) never
call `acquire()`/`finish()` themselves. `cpu/dtlb`, `cpu/l3`,
`cpu/frequency`, and `cpu/branch` each collapse their whole per-CPU sweep
into ONE group per metric family, matching the "read together, no phase
boundary" shape already established for `cpu_frequency`'s aperf/mperf/tsc:
one `read_group()` (a single grouped `perf_event_open` read) per core or L3
domain covers every member of that sampler's family, with no gap between
them. `cpu/perf` shares the same shape one level down, through BPF's own
`.perf_event()` machinery (`PerfCounters`/`CpuPerfCounters` in
`src/agent/bpf/builder.rs`, bracketed in `AsyncBpf::refresh`, not
sampler-specific thread code) — its `cpu_cycles`/`cpu_instructions` merge
into one group because `CpuPerfCounters::refresh` reads both, per CPU, in
one group read with no phase boundary, the same reasoning, not the
`cpu_usage` three-separate-BPF-map case. All five get
`set_member_bound(possible_cpus())`, same rationale as `CpuCounters::new`.
None of the five has a discard path in steady state: a single core's or
domain's failed/stalled perf read is individually, normally fallible (see
`perf_group::judge`), not a bulk sweep failure, so the group unconditionally
`finish()`es — the same ruling already established for the GPU/drivehealth
device-sweep archetype.

After this pass, the only remaining unmigrated windows are `cpu_bandwidth`'s
two ringbuf gauges and external metrics (both described above, both
structurally outside a read-section bracket rather than pending work). Any
future remaining migration goes through the checklist below.

---

### 19. Detect capabilities at runtime; take the best entry point available, fall back otherwise

The fleet runs a range of kernels, and the cheapest source for a metric is
often the newest one: a kfunc or BPF iterator where only a cgroupfs walk
existed before, `fentry` where only `kprobe` was possible, a tracepoint added
in a recent release, an mmap'able map where userspace used to do lookups. A
sampler probes for the better entry point at startup, uses it where the
kernel has it, and keeps the older, more expensive path as the fallback. The
fleet's oldest kernel does not set the ceiling for every host, and the newest
kernel is never a requirement.

*Why detect, not version-check.* A version number is a proxy. Distributions
backport, configs differ (`CONFIG_` options, in-kernel BTF, module BTF), and
the same release behaves differently across architectures (principle 4's
`fentry` caveats). Detect the capability itself: the symbol in BTF, the file
in sysfs, the attach or open that succeeds. Principle 4 already applies this
to attach types, selecting `fentry` twins with `kernel_can_fentry` and
tracepoint twins with `kernel_btf_has_tracepoints`, never on `kernel_has_btf`
alone.

*Why keep the fallback.* The sampler is always-on everywhere (principle 1). A
metric that exists only on new kernels fractures the fleet view, and an
operator comparing two hosts should see the same series from both. The
fallback may cost more; it must be correct and emit the same metrics, with the
same names, labels and semantics. Which path a host took is an implementation
detail, reported once at startup, not a difference the consumer has to know
about. Where a semantic difference is unavoidable (resolution, a field one
source lacks), document it next to the metric.

**How to apply.**
- Detect once, at init or on rediscovery, never per refresh. Log the path
  taken once; where the fallback changes cost or coverage, say so in the
  sampler's status.
- Detect the capability, not the kernel version: try to attach, open or read,
  and fall back on the specific error. `Unsupported` is for when no path
  works, not for the absence of the better one.
- Both paths emit the same metrics. A new path that needs different names or
  labels is a new sampler, not a fast path.
- The fallback stays tested and measured. It still has to meet principles 13,
  16 and 17 (measured cost, throttled and off-cycle if expensive), and CI's
  older kernels are where it runs; do not let "modern kernels have the fast
  path" leave it unexercised.
- Document the ladder in the module: which paths exist, which kernel
  capability gates each, and what the fallback costs.

**What we refuse.**
- A sampler that requires a kernel newer than the fleet floor when an older
  path exists.
- Gating on `uname -r` or a version tuple when the capability can be probed
  directly.
- A fast path whose series differ in name, labels or meaning from the
  fallback's.
- An untested or unmeasured fallback.

*Standing example.* `memory_cgroup` reads cgroupfs: a walk of the hierarchy
and three `openat`s per cgroup, measured at about 65 µs per cgroup with over
half the time in `openat` and `getdents64`. Kernels 7.0 and later expose memcg
kfuncs (`mm/bpf_memcontrol.c`) reachable from a BPF cgroup iterator, which
avoids the walk, the opens and the text formatting. Under this principle that
path is added gated on the kfuncs' presence in BTF, the cgroupfs sweep stays as
the fallback, and both emit the same `cgroup_memory_*` series.

## Reviewing or writing a sampler — operational checklist

A short pass an agent or human reviewer can run literally over a sampler
change. Each item is a yes/no question, or "justify in a comment."

- **Acquisition groups.** Does every read section have exactly one
  `AcquisitionGroup` bracket, stamped after values, discarded on error
  paths, with one writer, and grouped by the like-entities rule? Are the
  member metrics tagged `acq_group` 1:1 with the builder wiring?
  (Principle 18.)
- **Data source.** Is the metric reachable from a BPF probe (tracepoint /
  `fentry` / `kprobe`) or a `perf_event_open` counter? If yes, prefer
  that over parsing `/proc` or `/sys` on every refresh. One-time
  discovery via sysfs is fine; per-refresh text parsing is not. If
  procfs is genuinely the only source, justify it in a comment.
  (Principle 15.)
- **Hook deduplication.** Does another sampler already attach this hook? If
  yes, the change should consolidate the existing sampler rather than add
  a second attach. (Principle 11.)
- **Hook type.** Pick the lowest-overhead form the target supports.
  Default ordering: `tp_btf` ≥ `raw_tp` > `tracepoint` > `fentry`/`fexit`
  > `kprobe`/`kretprobe`. (Principle 4.)
- **Map structure.** Bounded-integer key → `BPF_MAP_TYPE_ARRAY` with
  `BPF_F_MMAPABLE`. Pointer key on a per-packet or per-event hot path → a
  fixed array indexed by a hash of the pointer, as `tcp_packet_latency`
  does; elsewhere `BPF_MAP_TYPE_HASH`, justified in a comment. Anything else
  needs explicit reasoning. (Principle 5.)
- **Counter layout.** Choose `Counters` / `CpuCounters` / `PackedCounters`
  / `CgroupCounters` based on the writer concurrency pattern (principle
  7). Prefer
  `CpuCounters` over `Counters` for new samplers (principle 9). Group
  width is a whole-number multiple of a cacheline (8 × `u64` = 64 bytes).
- **Histogram parameters.** Use `histogram_incr(&map, HISTOGRAM_POWER,
  value)` with `HISTOGRAM_POWER = 3` unless there is a documented reason
  to deviate, and declare the map with `HISTOGRAM_BUCKETS *
  HISTOGRAM_SLICES` entries. (Principle 8.)
- **Increments.** `array_add` / `__atomic_fetch_add(__ATOMIC_RELAXED)`. No
  spin locks. Non-atomic patterns (`array_set_if_larger`) are acceptable
  only for monotone values and must be commented. (Principles 3, 14.)
- **Helpers in hot paths.** No `bpf_get_current_comm`, `bpf_d_path`,
  stack-walking helpers, or anything proportional to workload throughput.
  (Principle 3.)
- **Userspace reads.** mmap-direct; never `bpf_map_lookup_elem` for
  hot-path counters/histograms. (Principle 6.)
- **Latency-style samplers.** Prefer `fexit` to collapse the entry/exit
  pair into one program when BTF allows. (Principle 4.)
- **Ringbufs.** Only for rare metadata (new cgroup, task lifecycle,
  similar). Never for per-measurement events. (Principle 3.)
- **Shared headers.** Use `cgroup.h`, `task.h`, `helpers.h`,
  `histogram.h`. Do not duplicate `clz()`, cgroup-walk logic, etc.
  (Principle 12.)
- **You record it, you display it.** Does the change plot every metric it
  adds? A dashboard section or card in `crates/dashboard/src/dashboard/`,
  with a test that the generated queries name the metric. A metric that
  only exists in a recording is found for the first time during an
  incident, if at all — #1185 is the standing example: six TCP metrics
  collected by default and never plotted. Label-keyed metrics (per device,
  mount, interface) chart through `sum by (<label>)`, so the viewer draws
  one line per entity with no per-entity configuration.
- **Series context.** What does one series represent, and does the slot or
  deduplication key match it? A filesystem is one superblock, not one mount
  path; a mismatch double-counts or merges. Do the labels carry what an
  operator needs to interpret a value away from the host — its source and the
  configuration that changes its behavior — and does the change say what it
  leaves out? State that can change during a series' life (read-only, link
  state, throttling, mode) is a gauge, not a label: a label change on a
  retained slot is misattributed within a `.rez` segment (#1205).
- **Userspace cost.** Will the new userspace refresh path be O(active
  keys), bounded constant, or O(N) in some workload-driven metric? Prefer
  the first two. (Principle 13.)
- **Refresh cost (measured, not asserted).** State the *measured* per-refresh
  cost (µs, from the `sampling latency` debug line) at fleet-representative
  scale — max drive / CPU / process / interface count, not the dev box. An
  unmeasured "bounded" is not an answer, and is most dangerous for samplers
  that are a legitimate principle-15 exception (no cost alarm fires for them).
  (Principle 16.)
- **Cadence for expensive reads.** Does the refresh read a non-mmap,
  cost-bearing source (sysfs device command, SMI/library call, ioctl,
  page-table walk)? If so, it must read on its own bounded interval decoupled
  from the scrape cycle and run off the async worker, with the principle-10
  departure documented. (Principle 17.)
- **Best available entry point, with a fallback.** Does a newer kernel offer
  a cheaper source for this data (a kfunc or iterator, `fentry`, a new
  tracepoint, an mmap'able map)? If so, detect that capability at init, not a
  version number; use it where present; keep the older path as the fallback
  with the same metrics and labels; and keep the fallback tested and
  measured. (Principle 19.)
- **Verifier-friendly patterns.** Defensive bounds checks
  (`if (id >= MAX) return 0;`), `__always_inline` helpers, branch trees
  in place of loops, `bpf_ringbuf_reserve` for large structs — these are
  expected, not signs of paranoia. (Principle 3.)
- **Per-sampler width macros are intentional.** A `COUNTER_GROUP_WIDTH N`
  define in each BPF program is sized to that sampler's metric count and
  is not a candidate for "deduplication." (`MAX_CPUS` is a different
  story — see the drift section for centralization.)

---

## Known drift / improvement candidates

Concrete items that violate or under-apply the principles above. As fixes
land, items are ticked off or removed; new drift gets added.

### Probe consolidation (principle 11)

Combine separate samplers that share a hook to halve the
entry/exit tax:

- ~~`sched_switch`: `cpu/migrations` + `cpu/perf` + `scheduler/runqueue`
  (3 attaches → 1 sampler with a shared probe).~~ Done as the `scheduler`
  sampler (`scheduler_runqueue` + `cpu_migrations`, 3 attaches → 2).
  `cpu_perf` stays apart: its program exists only for per-cgroup cycles and
  instructions, and the rest of it is per-CPU perf counters.
- ~~`block_rq_complete`: `blockio/latency` + `blockio/requests` (2 → 1).~~
  Done: the `blockio` sampler.
- ~~`sys_enter` / `sys_exit`: `syscall/latency` + `syscall/counts` (2+2
  attaches → 1+1).~~ Done: the `syscall` sampler.

See docs/journal/2026-10-03-one-program-per-hook.md.

### `fentry` migration (principle 4)

CO-RE already requires BTF (principle 2), so on x86_64 the cost is the
argument limit only; on aarch64 before 6.4 fentry cannot attach (see the BTF
caveat in principle 4), so each needs a kprobe twin, selected with
`kernel_can_fentry`, where the hook matters there (`tlb_finish_mmu` is
aarch64-only):

- TCP: `tcp_sendmsg`, `tcp_retransmit_skb`, `tcp_rcv_established`,
  `tcp_cleanup_rbuf`.
- ~~CFS bandwidth: `throttle_cfs_rq`, `unthrottle_cfs_rq`,
  `tg_set_cfs_bandwidth`.~~ Done: each has a kprobe twin, chosen per hook,
  and the cpu.max write hook is `tg_set_bandwidth` on kernels that have it.
- Other: `tlb_finish_mmu`, `cpuacct_account_field`.

### `Counters` → `CpuCounters` evaluation (principle 9)

Each of these uses `Counters` today and should be evaluated for
`CpuCounters` migration to expose per-CPU detail (callers wanting totals
can sum downstream via the Rezolus Exporter):

- `network/traffic`, `network/interfaces`.
- `tcp/traffic`, `tcp/retransmit`.
- `blockio/blockio`.
- ~~`syscall/counts`~~ — migrated: `syscall{op}` is per-CPU.

### Centralize `MAX_CPUS = 1024` (principles 6, 12)

Currently duplicated in every BPF program. Move into a shared header.
Counter group widths stay per-sampler — those vary by metric count and
are sized intentionally.

### Procfs parsing in hot path (principle 15)

Per-refresh text parsing of pseudo-filesystems where a BPF or perf-counter
source is plausible:

- `memory/vmstat`: `rewind` + `read_to_string` + parse of `/proc/vmstat`
  on every refresh. Most VM events have function-level hooks that a BPF
  counter could increment directly; whichever entries genuinely have no
  hook would stay on procfs and be documented as such.
- `memory/meminfo`: same pattern for `/proc/meminfo`. Some entries are
  computed gauges with no clean BPF source and would have to remain;
  the goal is to move what *can* move and make the residual deliberate.

Lower priority but in the same family:

- `cpu/cores` reads `/sys/devices/system/cpu/online` per refresh. The
  file is tiny so the cost is small, but a BPF hook on `cpu_up` /
  `cpu_down` would remove the per-refresh read entirely.

Sysfs use elsewhere (`cpu/{frequency,l3,branch,dtlb}`,
`network/ethtool`) is one-time discovery (CPU enumeration, perf event
source IDs, interface listing) — not drift.

### Low priority

NIC `*_tx_timeout` kprobes — fire only on stalls, `fentry` conversion is
not worth the churn.
