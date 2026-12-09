# `cgroup_cpuset_cpus` and the `isolated` label across CPU hotplug on 6.12

Status: measured, no mismatch found. Opened and closed 2026-12-09.

## Question

PR #1806 (6.0.0-alpha.198) added `cgroup_cpuset_cpus`, read by a walker thread
in `src/agent/samplers/cpu/linux/bandwidth/cpuset.rs` when the BPF event count
`cpuset_changes` moves, and the per-CPU `isolated` label on `cpu_usage`
(`src/agent/samplers/cpu/linux/usage/isolation.rs`). It was tested on one x86
host with kernel 7.2.12 and no hotplug. Does `cgroup_cpuset_cpus`
follow a CPU going offline and back online on kernel 6.12 (Debian 13,
cgroup v2), x86 and arm64, within one walker interval (10 s) plus one refresh?
Does `cpu_usage` keep `isolated="false"` throughout?

## Method

- Two 2-vCPU EC2 guests running Debian 13: c7i.large (x86, kernel
  `6.12.111+deb13-cloud-amd64`) and c6g.large (arm64, kernel
  `6.12.115+deb13.1-cloud-arm64`). One run each.
- rezolus v6.0.0-alpha.201 from the GitHub release .deb.
- `run.sh` in [2026-12-09-cpuset-hotplug/](2026-12-09-cpuset-hotplug/), as
  root: cgroup `/hotplug-test` with cpuset enabled and children `A` (cpuset `0-1`),
  `B` (`1`), `C` (`0`); the agent with its default config;
  `rezolus record --interval 1s`; a 60 s quiet hold; then five cycles of
  `echo 0 > /sys/devices/system/cpu/cpu1/online`, 30 s, `echo 1`, 30 s. Once a
  second it logs every `cpuset.cpus.effective`,
  `/sys/devices/system/cpu/{isolated,online}`, and the BPF map
  `cpuset_changes` (`bpftool -j map dump name cpuset_changes`).
- `analyze.py` compares the recording (through `rezolus view` and
  `/api/v1/query_range` at a 0.1 s step) with that log: every cgroup at
  T+11 s and 0.5 s before the next transition, and, for each cgroup whose
  count changed, the time from the end of the write to the first 0.1 s query
  point with the new value.

## Prediction as filed

- Each arm attaches at least one "cpuset: CPU hotplug" hook.
- After `echo 0 > cpu1/online`, every cgroup whose `cpuset.cpus.effective`
  contained CPU 1 reports one fewer CPU, within 10 s plus one refresh, and
  matching sysfs. After `echo 1`, every value returns to its pre-offline
  value within the same bound.
- `isolated` stays `"false"` on every CPU.
- Refuted by: a value that differs from sysfs after the bound; no hotplug hook
  attaching on 6.12; a value that never updates without some other cpuset
  event; an `isolated="true"` series.

The prediction was wrong for `B` (cpuset `1`). It said every cgroup containing
CPU 1 drops by one. `B`'s count stayed 1, because on cgroup v2 a cgroup whose
`cpuset.cpus` are all offline takes its parent's effective set: sysfs went
`1` -> `0` -> `1`. No refutation condition was met, since `B` matched sysfs
throughout. The `B` exception appears only in the context description, which
was edited after the runs, so its timestamp does not show it was written
first.

## Results (measured, one run per arm)

| | x86 | arm64 |
|---|---|---|
| Hotplug hook attached (`/status`, `bpftool prog show`) | `cpuset_update_active_cpus_fexit` | same |
| `cpuset_hotplug_workfn` in `/proc/kallsyms` | absent | absent |
| cgroups with a cpuset file (root excluded) / published | 35 / 35 | 34 / 34 |
| metric equal to the sysfs CPU count, live cgroups, checks / mismatches | 680 / 0 (34 live cgroups) | 680 / 0 (34 live cgroups) |
| every 0.1 s point of every live cgroup vs sysfs, comparisons / latest disagreement after a write began | 122570 / 1.08 s | 122570 / 0.89 s |
| cgroups whose count changed, at each of the 10 transitions | 32 | 32 |
| latency, write to first row with the new value, min-max (n=320) | 0.1-1.1 s | 0.4-0.7 s |
| `cpuset_changes` increase per transition | 1 | 1 |
| `cpuset_changes` during the 60 s quiet hold | flat | flat |
| control `C` (cpuset `0`), metric values over the run | 1 only | 1 only |
| `isolated` file / `cpu_usage` `isolated` values | empty / `"false"` only, both CPUs | same |

Per arm: `A` went 2 -> 1 -> 2 each cycle, as did `/hotplug-test` and every
systemd cgroup. `B`'s count stayed 1 while its sysfs set went `1` -> `0` ->
`1`. `C` stayed 1. All 32 changed cgroups updated in the same recorded row.

Checks: at 11 s after each of the 10 transitions and 0.5 s before the next
(for the last transition, 4.5 s after it), for each live cgroup. On x86 a systemd unit's cgroup (`systemd-hostnamed`)
was removed about 6-7 s after the agent started (agent started at
...590.60, sysfs last showed the cgroup at ...596.85), before the hold.
`cpuset_changes` read 2 at ...597.88 and the metric's last point was at
...603.0. An earlier count of 700 x86 checks included 20 comparisons of
the old `analyze.py`'s held last value with its last sysfs value (the series
itself ended about 6 s after the removal); those are now skipped (`analyze.py` `live()`), leaving 680 over 34 live cgroups. arm64 had
no removal and was 680 either way. The every-point row is `analyze.py`'s
section 1b, which counts a point as disagreeing when the metric differs from
the last sysfs sample at or before it.

The recorded artifacts use a different parent cgroup name from the one in
`run.sh`; it is passed as `analyze.py`'s third argument (the parent of A, B
and C in `sysfs.log`). `analyze.py` exits non-zero when that parent's `/C`
never appears in the log.

The x86 and arm64 disagreement figures (1.08 s and 0.89 s here, 1.04 s and
0.88 s in a second pass) differ by the phase of the evaluation points against
the viewer's 0.1 s grid: section 1b steps from the quiet-hold start (phase .669
on x86) and holds the previous snapped point's value, which shifts each
disagreement up to about 0.07 s later. Both figures are accurate to ±0.1 s.

## Inferred

- No walk ran in the quiet hold: `cpuset_changes` was flat, and
  `Cpusets::update` and `Trigger::wait` walk only when the count moves. The
  agent's debug log, which would show each walk, was not captured: the
  packaged `/etc/rezolus/agent.toml` sets nothing, so raising the level needs
  a file in `/etc/rezolus/agent.d/`.
- Each update was triggered by the hotplug hook alone, since each
  transition moved the count by exactly 1 and nothing else moved it.
- The latency depends on where the write falls against the 1 s recording
  tick, not on how long the walk takes. At x86 c4 online, `echo 1` began at
  1796849881.986 and finished at 1796849882.037. The row stamped 882.0007
  was taken before the write finished, and the next row, at 883.0, has the
  new value. `analyze.py` measures from the end of the write (882.037) to
  the first 0.1 s query point showing the new value, which gives 1.1 s; the
  query grid adds up to 0.1 s. The per-transition latency drifts down across cycles
  and wraps by about 1 s, which fits the writes drifting against the tick.
  This rests on the log's write times and
  the recorded rows in this run, and I did not test it with another tick
  phase.
- The removal being published about 6 s late is attributed to the walker's
  10 s minimum spacing after its startup walk. Code reading (`Trigger::wait`),
  not tested.
- A count cannot show that a cgroup moved to different CPUs (`B`). The
  metric matched sysfs as defined.

## Not covered

Isolated CPUs (`isolcpus=` cannot be set on these guests, so only the
`"false"` case was checked), cgroup v1, the kretprobe fallback (fexit
attached on both), kernels below 6.12, more than two CPUs, partition roots,
and hotplug during cgroup churn, where the 10 s walker spacing would bound
the latency.
