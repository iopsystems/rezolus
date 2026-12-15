---
name: reviewing-samplers
description: Use when reviewing a Rezolus sampler change before merge — a new sampler, a change to an existing sampler's probes/refresh/metrics, or core changes that affect samplers; or whenever a sampler's overhead, cadence, or data source is in question.
---

# Reviewing Samplers

## Overview

**Measure, don't assert.** A sampler's overhead is a *number* you produce on real hardware — not an adjective you reason to. `docs/principles.md` is the spec (15 principles + an operational checklist); this skill is the pass that runs it, with one non-negotiable addition: you do not pass a sampler on a predicted cost.

The trap this skill exists to catch: code review reliably flags an *obvious* cost offender (per-refresh `/proc` parsing — principle 15 fires loudly). It does **not** flag a sampler that is a *legitimate* principle-15 exception — sysfs/ioctl/SMI is genuinely the only source. There, no cost alarm fires, so an expensive read sails through as "bounded". That is exactly where you must measure. (`drivehealth` shipped its first cut reasoned "bounded — MET"; measured cost was ~83 ms/refresh — an ATA command per drive.)

## When to use

- Any new sampler, or a change to a sampler's probe / refresh path / metrics.
- Core changes to the sample cycle, exposition, or metric groups.
- A sampler's overhead, cadence, or data source is questioned.

Not for: viewer/recorder/parquet-only changes that don't touch a sampler's refresh path.

## The review

1. **Run the operational checklist in `docs/principles.md`** ("Reviewing or writing a sampler — operational checklist") literally — one yes/no or "justify in a comment" per item, citing the principle. It is the source of truth; do not restate it here.
2. **Measure the overhead (Principle 16) — the step a review cannot skip.** Produce the per-refresh µs number on real hardware at fleet-representative scale (recipe below). An unmeasured "bounded" / "low" fails the review. Report the numbers: the per-refresh µs, idle and loaded for a sampler that runs code on other CPUs (below).
3. **Cadence (Principle 17).** Does `refresh()` read a non-mmap, cost-bearing source (sysfs device command, ioctl, SMI/library call, page-table walk)? If so, require: its own bounded re-read interval (configurable), reads dispatched **off** the async worker (`spawn_blocking`/background), and the principle-10 departure documented in the module. A synchronous device read on the sample cycle is a fail.
4. **Data-source justification (Principle 15).** A per-refresh sysfs/procfs parse must be a genuine exception (no BPF/perf hook) *and* commented as such in the module.
5. **Robust to absence.** No device / no permission → the sampler emits zero series and never errors the agent. Linux-only samplers compile a metric-only no-op elsewhere.
6. **Displayed ("you record it, you display it").** Every new metric has a viewer card: a section or card in `crates/dashboard/src/dashboard/`, with a generator test naming the metric in a query. A sampler PR without its dashboard change is incomplete, not a follow-up. Label-keyed metrics chart via `sum by (<label>)`. (Principles checklist.)
7. **Series context (principles checklist). REQUIRED section in the report**, one line per metric family, each with three parts:
   - **Unit:** what one series represents (CPU, device, superblock, mount path, task) and whether the slot or deduplication key matches it.
   - **Interpretation:** the labels recorded, and the context an operator would need to read the value off-host that is *not* recorded — source or identity, and configuration that changes behavior (options, driver, mode). Each omission is either stated in the PR as a scope decision or raised as a finding.
   - **Changing state:** anything that can change during a series' life is a gauge, not a label.
8. **Verdict.** GO / NO-GO stated with the *measured numbers* and the specific failing checklist items — never adjectives. The number lands in the effort's journal close-out (see the engineering-journal skill).

## Measurement recipe

Minimal config — only the sampler under review, debug logs, no realtime privilege:

```toml
[general]
listen = "127.0.0.1:4299"
[scheduler]
policy = "normal"     # avoids SCHED_RR / CAP_SYS_NICE for a local run
[log]
level = "debug"
[defaults]
enabled = false
[samplers.<name>]
enabled = true
```

```bash
target/debug/rezolus /tmp/cfg.toml &          # build first
for i in $(seq 5); do curl -s localhost:4299/metrics/json >/dev/null; sleep 0.2; done
grep "<name> sampling latency" <logfile>       # per-sampler µs, this is the number
```

Measure at the worst case the fleet will hit: max device, CPU, process and interface count. Cost usually scales with count. If you can't reach that scale, say so and bound the extrapolation.

If `refresh()` makes work happen on another CPU, also measure with the machine idle, and report both the idle and the loaded per-refresh µs. That covers reading a perf event opened with `.one_cpu(N)` from another CPU, waking a thread pinned to another CPU, reading `/dev/cpu/N/msr`, and anything else that ends in `smp_call_function_single`. Loaded means every CPU busy (for example `stress-ng --cpu 0`); a partly loaded machine falls between the two figures. Take at least 200 refreshes per state (`seq 200` in the loop above) and report p50 and p99, with the kernel version. A sampler that makes no work happen on other CPUs may report the loaded number only; say so in the review.

Idle is usually the expensive case for such a sampler. A cross-CPU read runs on the target core through `smp_call_function_single`, and a target core in a deep C-state has to wake first; under load the target cores are already awake, and [#1226](https://github.com/iopsystems/rezolus/issues/1226) measured 1.4 to 1.9 µs per read. A thread pinned to the target core reads locally, but waking it still wakes the core. The idle cost depends on how many target cores are asleep and how long they take to wake. The `latency` value in cpuidle sysfs is the driver's declared worst-case wake time, not a prediction, so measure the idle cost rather than compute it.

Samplers this applies to: `cpu_power`, `cpu_frequency`, `cpu_branch`, `cpu_dtlb`, `cpu_l3` and `gpu_intel_pmu`. Some reads are local in the kernel even when the counter was opened on another CPU: Intel uncore events (`cpu_l3` on Intel) set `PERF_EV_CAP_READ_ACTIVE_PKG`, so a read from a CPU in the same package needs no IPI, and when a PMU declares a scope, the perf core sets `PERF_EV_CAP_READ_SCOPE` on its events, so a read from a CPU in the counter's scope is local. The mechanism and the Intel C-state PMUs have it from Linux 6.12, RAPL from 6.13. Which reads IPI therefore depends on the PMU and the kernel; measure rather than infer.

Figures for `cpu_power` from [#1226](https://github.com/iopsystems/rezolus/issues/1226) and [#1071](https://github.com/iopsystems/rezolus/issues/1071), p50 per refresh (the kernel version was not recorded):

| Host | Counters | Idle, serial reads | Loaded, serial reads | Idle, one pinned thread per CPU | Loaded, one pinned thread per CPU |
|---|---|---|---|---|---|
| 16 threads, 10 cores | 38 | 1002 µs | 52 µs | 241 µs | 64 µs |
| 12 threads, 6 cores | 28 | ~794 µs | 52 µs | 522 µs | 82 µs |
| 24 threads, AMD | 13 | 44 µs | 24 µs | 36 µs | 38 µs |

The 16-thread host's deepest C-state declares an exit latency of 1048 µs.

Before measuring idle, check that deep C-states can be entered: `/sys/devices/system/cpu/cpuidle/current_driver` (`none` or `haltpoll` is common in VMs), each state's `disable` file, and `/proc/cmdline` for `idle=`, `cpuidle.off=` or `max_cstate=`. A process holding `/dev/cpu_dma_latency` open (a tuned latency profile does) or a nonzero `/sys/devices/system/cpu/cpu*/power/pm_qos_resume_latency_us` also keeps cores out of deep states.

Produce the idle condition by stopping the test workload and keeping unrelated background activity quiet.

Confirm residency with snapshots of `/sys/devices/system/cpu/cpu*/cpuidle/state*/` before and after the measurement: `name` and `latency` identify the states, and the `time` deltas against elapsed time give deep-state residency. Repeat the residency snapshot with the sampler disabled. If deep-state residency is lower with the sampler enabled, the sampler is waking idle cores; report both residency figures, because the lost residency costs the host power and wake latency beyond the refresh time. If deep idle is unavailable or not reached, report that.

## Red flags — STOP

- About to approve with "looks bounded" / "should be cheap" and **no measured µs number**.
- The refresh reads sysfs/ioctl/SMI/`/proc` but you didn't check cadence (Principle 17).
- The PR adds a metric and touches nothing under `crates/dashboard/` — recorded, never displayed.
- A report with no series-context section, or one that accepts the labels because they *identify* each series without asking what is needed to *interpret* it.
- Treating a legitimate principle-15 exception as automatically cheap — that is the one case where nothing else will catch the cost.
- Reporting a *target* ("< 100 µs") instead of a *measurement*.

## Common rationalizations

| Excuse | Reality |
|--------|---------|
| "It's O(active keys), so it's bounded." | Bounded is a measured µs number. Produce it. |
| "It's a legit sysfs exception; the cost concern doesn't apply." | The exception is precisely where no alarm fires. Measure it there most of all. |
| "Target is < ~100 µs, that's fine." | A target is a prediction. Report the measurement. |
| "Dev box shows ~0 µs." | Measure at fleet-worst-case device/process count; cost scales with it. |
| "Measured under load, that's the realistic case." | Idle measured 19.3x busy for a cross-CPU perf sampler (#1071, recorded in [#1226](https://github.com/iopsystems/rezolus/issues/1226)). Load hides the cost you are looking for. |
| "Reads are just small sysfs files." | `drivehealth`'s "small sysfs read" was ~83 ms/refresh. Measure. |
| "The labels identify each series, so they're sufficient." | Identity is not interpretation. Name what an operator reading the recording off-host needs, and the state that changes under a series. |
