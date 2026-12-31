# Four sampler changes measured on Linux 6.12 before merge

Status: measured, closed 2026-12-31. All count checks pass; for #1844 only
zeros could be compared. No refresh-cost rise exceeded the run-to-run floor,
but the floors are wide: a rise of up to about 40% (#1857), 14% (#1851) and 17%
idle or 8% under load (#1844) is not excluded, and for #1855 one of more than
100% is not.

## Question

PRs #1857 (syscall class `metadata`), #1855 (per-cgroup writeback throttling),
#1851 (`cpu_throttle_duration`) and #1844 (`rezolus_bpf_recursion_misses`)
had not been loaded on a real kernel, and their per-refresh cost had not
been measured (principle 16). For each one: does it load and count correctly
on Linux 6.12, and what does it add to the agent's cost per refresh?

## Method

- One 4-vCPU c7i.xlarge (2 cores x 2 threads), Debian 13, kernel
  `6.12.111+deb13-cloud-amd64`, cgroup v2, bpftool 7.5.0.
- Five builds in one target directory, all with LTO off and 16 codegen units,
  so absolute figures are not a release build's:
  - base `053e0bd8` (6.0.0-alpha.237)
  - #1857 `4c8173e2`
  - #1855 `ec021d80`
  - #1851 `ea9bdfff`
  - #1844 `6bed29d0`
- Each agent's version, from its `/status` on port 14241, was checked against
  its build in every run.
- Count checks: on-demand `/metrics/json` snapshots taken around each action;
  for #1857 with idle windows subtracted. This kernel loads the BTF and
  fentry/fexit program variants, so the `kprobe` and `raw_tp` fallbacks were
  not exercised.
- Cost: base and change interleaved (B A A B B A A B), 60 s each, recorded by
  base's `rezolus record --interval 1s`. Recorded per run: the
  `sampling latency` debug lines, utime and stime in 10 ms ticks, VmHWM, and
  snapshot and archive sizes.
  - The single-sampler changes ran that sampler alone, under a load that
    exercises it.
  - #1844 ran with every sampler on, idle and under a mixed load.
- Noise floor: the larger of the two sides' ranges over 4 runs.

## Results

- **#1857.** 300000 `unlink` calls added exactly 300000 to `op="metadata"` in
  the calling cgroup. 300000 `newfstatat` calls added 300009 to `filesystem`,
  of which 9 are the loop's own start-up calls.
  Machine-wide, the residual was at most 0.12% of N. The latency histograms'
  counts for `metadata` and `filesystem` moved by the same amounts as the
  machine-wide counters. Base counts `unlink` under `filesystem` and
  `newfstatat` under `other`.
  - Refresh p50: +6 µs (+2%), floor 161 µs.
  - Peak RSS: +558 kB, floor 492 kB. That is about the size of the new
    512 KiB per-cgroup map.
- **#1855.** With `cgroup_attribution = true`, the writing cgroup's
  `cgroup_writeback_throttle_events` (+884) and `cgroup_writeback_throttled_time`
  (+7.236 s) equal the machine-wide counters exactly. A CPU-only cgroup has no
  series, and with the option off there are none.
  - Refresh p50: −2.5 µs with the option off and +125 µs with it on, both
    within a floor of 267 µs. Runs sit at about 80 or about 320 µs. All 4 runs
    with the option on were at the upper level, against 4 of 8 with it off, so
    whether the option raises the chance of that level is open. Among
    upper-level runs, the option-on runs were 11 µs (3%) higher, and a rise of
    up to about 46 µs is not excluded.
  - Peak RSS with the option on: +1.8 MB (+5%), floor 1.4 MB.
- **#1851.** Under `cpu.max 20000 100000` with 4 spinners:
  - Histogram count +802, equal to `cgroup_cpu_throttled`.
  - Bucket-midpoint sum 74.78 s, against 76.17 s for
    `cgroup_cpu_throttled_time` (−1.8%).
  - `cpu.stat`: `nr_throttled` counts periods (201, about a quarter of the
    per-runqueue count on 4 CPUs). `throttled_usec` equals the per-runqueue
    time sum within 0.001%.
  - The `unthrottle_cfs_rq` fentry program costs +0.3 µs per call (1418 against
    1123 ns, `bpf_stats_enabled=1`, 2 windows a side; floor 169 ns).
  - Refresh p50: +12 µs (+3%), floor 60 µs.
- **#1844.** One series for each of the agent's 92 loaded programs, all 0
  before and after load (11 of them, `network_interfaces` hooks for other
  drivers, are not attached on this host). bpftool showed no
  `recursion_misses` for those programs, so only zeros were compared; another
  agent's program on the host showed 38.
  - Snapshot pass p50: +8% idle (floor 18%) and +4% under load (floor 7%).
    Agent CPU: +3% and +7%. Each is within its floor, but all four, and the
    single 300 s pair (+6% and +6%), point the same way, so a cost of about 5%
    of a pass is likely.
  - Archive: about +10% (19 new acquisition groups).

## Learned

- **Per-sampler times with every sampler on.** In an all-sampler agent, a
  sampler's `sampling latency` line is not its own cost. The samplers'
  futures are polled under one `join_all`
  (`src/agent/exposition/http/snapshot.rs`), and each is timed from first poll
  to completion (`src/agent/samplers/mod.rs`). #1844 moved those figures by
  −70% to +460% in both directions while the pass total moved +8%. Compare
  the pass total, or run one sampler alone.
- **Refresh levels on this host class.** A single sampler's refresh time has
  two levels on this host class that both builds show:
  - memory_writeback: about 80 µs or about 320 µs per run.
  - syscall: about 200 µs or about 340 µs per pass.

  The load was the same in every run, and host CPU use and the migration rate
  were similar (51 to 63 migrations/s in the syscall runs, 61 to 66 in the
  writeback runs) and did not follow the level. The cause is open.
  Pinning the agent is the next thing to try. Until then, a cost comparison on
  this class cannot resolve a few percent.
- **Agent CPU resolution.** Agent CPU in 10 ms ticks is 7–11 ticks per 60 s
  for one sampler. 5% of that is under one tick, so a single-sampler CPU
  comparison needs `schedstat` or a longer run.
- **bpftool on Debian 13.** bpftool 7.5.0 on Debian 13 prints no `pids`.
  Tell agents' programs apart by id set and load time.
