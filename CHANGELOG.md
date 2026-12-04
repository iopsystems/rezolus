## [Unreleased]

## [5.33.2] - 2026-12-04

### Changed

- **A query that reads a counter without `rate()` or `irate()` says so.**
  `rezolus mcp query run.rez cpu_usage` and the same bare selector in the
  viewer's query explorer failed with "Metric not found" for a metric the
  recording holds; the error now names the metric as a counter to read
  through `rate()` or `irate()`. A bare selector still reads gauges.
  (metriken-query 0.33.3, #1785)

- **A chart tooltip lists its rows by value, largest first.** Pinned rows
  still come first, and the order applies within the pinned and unpinned
  groups. A row clamped to the chart's range sorts by its raw value, rows with
  no value (`null`, `NaN`) go last, and rows with equal values keep the
  earlier name order. Per-CPU (`id=`) rows were listed in id order and now
  sort by value like the rest, and compare-mode rows (baseline, experiment)
  change places where their values cross. Backported from 6.0 (#1783) in
  #1788.

### Fixed

- **PromQL `=~` and `!~` match a regular expression anchored at both ends.**
  The query engine (metriken-query 0.33.6 and earlier) split the pattern on
  `|` and compared each part with the label value literally, so in
  `rezolus mcp query` and the viewer's query explorer
  `cgroup_cpu_usage{name=~".*ssh.service"}` answered "Metric not found" and
  `name!~"/system\\.slice/.*"` excluded nothing. Releases through 5.33.1 have
  this. metriken-query is now 0.33.7. A query that relied on the old
  comparison changes meaning: a `=` or `!=` value is compared whole, so
  `{name="a|b"}`, which matched `a` or `b`, now matches only the value `a|b`
  (use `name=~"a|b"`), `{name="a\\.b"}` (and `!=`), which matched `a.b`,
  now matches only `a\.b`, and a `=~` or `!~` pattern of names containing
  `.` or `+` is now read as a regex. In `histogram_percentiles`,
  `histogram_quantiles`, `histogram_heatmap`, `histogram_mean`,
  `histogram_count`, `histogram_sum` and `histogram_irate` (not
  `histogram_quantile`), a selector's quoted value is taken without
  unescaping (write `\.`, not `\\.`), and a `,` inside a pattern splits
  it. The Cgroups section escapes each selected cgroup name as a regex, so
  names containing `.` or a systemd `\x2d` still select exactly that
  cgroup. (#1745, #1785)

- **A query range's last point is no longer dropped.** The end of a range,
  converted from seconds, could fall a few hundred nanoseconds before the
  sample at that time, so a `rate()` or `irate()` chart or
  `rezolus mcp query` result lost its last point. Releases through 5.33.1
  have this. (metriken-query 0.33.5, #1785)

- **A percentile chart on a log y-axis draws a value of 0 at the bottom of
  the axis.** A 0 has no position on a log axis, so releases 5.30.0 through
  5.33.1 left such a point out, and a chart whose values were all 0 drew an
  empty axis from 1 to 10. The axis now starts at the power of ten at or below
  the smallest positive value, a value of 0 or less is drawn there as a red
  out-of-range point whose tooltip gives the true value, and a chart with no
  positive value shows a notice in place of the axis. `null` and `NaN` are
  still not drawn. When a log-axis chart is zoomed, a value of 0 or less no
  longer sets the axis minimum. Linear-axis charts are unchanged. In compare
  mode each percentile is drawn as its own line chart, which still leaves a 0
  out. Backported from 6.0 (#1783) in #1788.

## [5.33.1] - 2026-12-01

### Fixed

- **In V3 snapshots, `network_ethtool` publishes an ENA allowance counter
  that is zero.** The five `network_ena_*_allowance_exceeded` counters declared
  no acquisition group, and the V3 builder skips a zero entry of an undeclared
  counter group. An interface whose allowance was never exceeded therefore had
  no series, which reads the same as a host with no ENA interface. Releases
  from 5.21.0 through 5.33.0 have this. The counters are now in the group
  `network_ethtool_interfaces`, with one member per tracked interface. On a V3
  agent the Exceptions section's AWS ENA Allowance Exceeded group therefore
  appears for every host whose ENA driver reports allowance counters,
  including one where no allowance was exceeded. With
  `snapshot_format = "v2"` a zero entry is still omitted. A failing interface
  no longer stops the interfaces after it from updating, and an interface
  whose stats stop being readable is logged at warn, and at info when they can
  be read again. Backported from 6.0 (#1736) in #1765. (#1727)

## [5.33.0] - 2026-11-25

### Security

- url 2.5.9 (form_urlencoded 1.2.3), for RUSTSEC-2026-0592: `Url::origin()`
  on a URL with deeply nested `blob:` prefixes overflows the stack in 2.5.8
  and earlier. Rezolus does not call `Url::origin()` or
  `url::quirks::origin()`, and neither do reqwest or tower-http, the crates
  through which it depends on `url`. No `Cargo.toml` requirement changes.
  Backported from 6.0 (#1746) in #1755.

### Added

- The Cgroups section plots scheduling, CPU quota and throttling per cgroup.
  Both sides gain Runqueue Wait (`cgroup_scheduler_runqueue_wait`), Off-CPU
  Time (`cgroup_scheduler_offcpu`), Involuntary Context Switches
  (`cgroup_scheduler_context_switch{kind="involuntary"}`), CPU Throttle Events
  (`cgroup_cpu_throttled`, counted per CPU runqueue) and Average Throttle
  Duration (throttled time over throttle events). The individual side also
  plots CPU Quota (Cores), `cpu.max` quota over period, for cgroups that have
  a quota. The Scheduler section plots `scheduler_discarded_samples` when the
  recording has it (agents from 5.18.0 on), and the Exceptions section plots
  Throttled Time and Bandwidth Throttled Time per cgroup. Backported from 6.0
  (#1732, #1751) in #1752. (#1186, #1738, #1739)

### Fixed

- The Exceptions section plots Throttled Time and Bandwidth Throttled Time as
  time per second. Releases from 5.13.0 through 5.32.0 drew seconds per second
  as a percentage, so 1.5 s/s read as 150%. Backported from 6.0 (#1751) in
  #1752. (#1738)
- The Scheduler section's Runqueue Wait and Runqueue Latency descriptions say
  the wait includes time throttled by a cgroup CPU quota. Releases from 5.12.0
  through 5.32.0 called Runqueue Wait above 1s/s an indicator of scheduler
  pressure, but one cgroup at its CPU limit produces the same value with CPUs
  idle. Backported from 6.0 (#1751) in #1752. (#1737)

## [5.32.0] - 2026-11-15

### Added

- `hw_sensors` reads Corsair AXi power supplies through the Corsair Link USB
  dongle (`1b1c:1c02`; tested on an AX1500i): input power, voltage and
  current at the wall, two temperatures and the fan. On by default; turn it
  off with `[samplers.hw_sensors] corsair_axi = false`. Backported from 6.0
  (#1694) in #1699.

### Fixed

- An RPM upgrade no longer leaves `rezolus` and `rezolus-exporter` stopped
  and disabled. Backported from 6.0 (#1692) in #1695. (#1464)

## [5.31.0] - 2026-11-11

### Added

- AWS EFA counters. `network_efa` publishes each Elastic Fabric Adapter
  port's traffic, RDMA, retransmit and error counters
  (`ports/<n>/hw_counters`) and each device's admin command and verbs setup
  error counters, as `network_efa_<counter>` with `device` and `port` labels.
  Reading a port's counters sends admin commands to the device (1.8 ms at p50
  on an im4gn.16xlarge under load), so the sampler reads on its own interval,
  default 1s. The Network section gains an EFA group with a line per port, or
  per device for the device counters. Backported from 6.0 (#1683) in #1684.

### Changed

- dendro 0.3.5 carries 0.3.4's writer heartbeat: archives that `record`
  and `hindsight` write gain two nullable `sources` columns, `heartbeat` and
  `heartbeat_interval_ns`, updated every 5 s while the source is open. 5.30
  and earlier ignore them; a 6.0 viewer uses them to tell a running writer
  from a stopped one. Save as Report from a `.dendro` holds one more copy of
  the archive in memory while it serializes, since dendro 0.3.5's
  `Archive::serialize` copies through SQLite's backup API. In #1685.

### Security

- rusqlite 0.41 (libsqlite3-sys 0.39, SQLite 3.54) and dendro 0.3.5, for
  RUSTSEC-2026-0459 (CVE-2026-119375): SQLite before 3.54.0 can return
  uninitialized page-cache memory when a database is opened with a `-wal`
  file whose page size differs. The WASM viewer's SQLite stays at 3.53.0,
  from sqlite-wasm-rs 0.5; it opens recordings from bytes in memory, with no
  `-wal` file. 6.0 has this through dendro 0.7 (#1677); on 5.x it is in
  #1685.

## [5.30.0] - 2026-11-08

### Added

- An AMD APU sampler that needs no ROCm. `gpu_amd_sysfs` publishes
  `gpu_clock`, including the SoC and data fabric clocks, `gpu_power_usage`,
  `gpu_rail_power`, `gpu_temperature`, `gpu_utilization` and
  `gpu_throttle_status` from amdgpu's `gpu_metrics` (format v2.1) and
  `pp_dpm_fclk`, once a second by default. It reports unsupported when
  `gpu_amd_smi` is enabled and ROCm SMI finds a GPU, because both would
  publish the same series. The GPU section plots the SoC and fabric clocks,
  and a group shown only when `gpu_rail_power` is recorded plots rail power
  and throttle status. Backported from 6.0 (#1667) in #1669.
- `drive_temperature_sensor`: NVMe Temperature Sensors 1 to 8.
  `drivehealth` decodes them from the SMART/Health log it already reads
  (bytes 200 to 215), labelled `sensor={1..8}` and with the drive's labels,
  on Linux and macOS. A sensor the controller does not implement has no
  value. Backported from 6.0 (#1549) in #1671.

### Changed

- `hw_sensors` is on by default. It follows `[defaults]` like other
  samplers. On five hosts at the 5 second default it cost at most 0.08% of a
  core; reads run on a blocking worker, not the scrape path. It no longer
  reads ACPI `Processor` cooling devices, one per logical CPU, or `nvme` or
  `drivetemp` hwmon chips, whose reads send the drive a command; `drivehealth`
  reads each drive's temperature at its own interval (it needs root). An
  `asusec` temperature channel reading -40 °C, the driver's value for an
  empty header, is skipped. `[samplers.hw_sensors] enabled = false` turns it
  off, and an existing config that sets it keeps the sampler off. A host
  whose `/etc/rezolus/agent.toml` was edited keeps that file on a package
  upgrade, with the old packaged `enabled = false`; remove that line to turn
  the sampler on. Backported from 6.0 (#1527) in #1672.

### Security

- parquet and arrow 58.4.1 (thrift 0.23.0), zstd 0.13.4 and 0.14.3, and
  zstd-safe 7.4.0 and 8.2.0, for RUSTSEC-2026-0435 (unbounded allocation in
  thrift's binary protocol `read_bytes`), RUSTSEC-2026-0442 (arrow-data
  RunEndEncoded validation), RUSTSEC-2026-0391, RUSTSEC-2026-0398 and
  RUSTSEC-2026-0403 (zstd and zstd-safe). No `Cargo.toml` requirement
  changes. In #1673.
- The viewer bundles ECharts 6.1.0, up from 5.4.3, for GHSA-fgmj-fm8m-jvvx
  (CVE-2026-45249), an XSS in the Lines series tooltip. The viewer draws no
  Lines series, so it was not exposed. The charts set the drag-to-zoom
  selection colour and leave out the time axis's right-edge label, which
  ECharts 6's defaults changed. What still differs: the "OOB" tick on
  percentile charts takes the other tick labels' font, and a heatmap's first
  or last column can end a pixel earlier. Backported from 6.0 (#1613) in
  #1668.

### Fixed

- `ext4_alloc`, `ext4_journal` and `ext4_ops` start when the ext4 module
  loads, and `xfs_log` when the xfs module loads. On a host whose root
  filesystem is not ext4 (or not XFS), the module loads at the first mount of
  that filesystem, which often comes after the agent has started at boot. The
  ext4 samplers then failed to load with "Invalid argument (os error 22)" or
  reported unsupported, `xfs_log` reported unsupported, and none was retried
  until the agent restarted. A sampler whose module is not yet loaded now
  reports unsupported with "waiting for kernel module ext4 to load; starts
  when it does", checks every 5 s, and initialises once it loads. A kernel
  with no such module is reported unsupported at once. Backported from 6.0
  (#1441, #1442) in #1668.
- `tcp_connect_latency` times a `connect()` retried after a failure before
  `SYN_SENT`, such as one with no route, from the retry. It kept the failed
  call's start time and timed the next `connect()` on the same socket from
  it. Backported from 6.0 (#1645) in #1668.
- NVMe health metrics carry an acquisition window on Linux. The
  `drivehealth` sweep never acquired its NVMe acquisition group, so the
  temperature-time and thermal-management counters published with no
  window. A recording now holds one NVMe row per sweep instead of one per
  tick, and `rate()` on these counters gets an uncertainty band. Backported
  from 6.0 (#1553) in #1668.
- The BPF counter, histogram and initial-value mmaps no longer close the map
  fd that libbpf owns. Each wrapped the fd in a `File` and dropped it; they
  now map through the borrowed fd. Backported from 6.0 (#1555) in #1668.
- The macOS agent no longer leaks memory on every CPU sample. The
  `cpu_usage` sampler never freed the array `host_processor_info` returns,
  so each refresh leaked one page (16 KiB on Apple Silicon), about 1.4 GB a
  day at one sample a second. `cpu_usage` on macOS is now one series per CPU
  in each of `user` and `system`, labelled `id`, so the per-CPU charts draw
  on a Mac. Niced time is counted as `user`, as on Linux, and the `nice`
  state is gone. Backported from 6.0 (#1571) in #1668.
- The cgroups section's aggregate charts leave out the selected cgroups. The
  viewer removed their `name!~` exclusion before every query, so a cgroup
  moved to the individual side was still counted on the left. Backported
  from 6.0 (#1524) in #1668.
- A per-entity line chart has no legend. A chart with one line per sensor,
  mount or cgroup drew a legend that wrapped to as many rows as it had
  series, over the plot and the time axis. The tooltip names every series at
  the cursor. The compare-mode overlay keeps its two-entry legend.
  Backported from 6.0 (#1545) in #1668.
- A compare chart's decimated baseline draws an unbroken line, and a
  decimated envelope breaks at a missing bucket. Each series is now gapped
  and stepped by its own spacing; one spaced at least 1.5 times the interval
  draws unstepped, which also draws a slow sampler's series on a line chart
  as a line instead of isolated points. Backported from 6.0 (#1546) in #1668.
- A cgroup whose name holds a systemd `\xHH` escape, such as `\x2d`, can be
  selected in the viewer. The picker put selected names into the query
  unescaped, so systemd's `\x2d` (an escaped `-`) was consumed by the PromQL
  string and the cgroup was neither shown on the individual side nor removed
  from the aggregate. Names are now quoted for the PromQL string. A cgroup is
  offered for selection when its name is letters, digits,
  `/ _ . : @ - = , ~ %` and `\xHH` escapes; any other name is shown disabled
  with the reason, and a link that selects one drops it with a console
  warning. Backported from 6.0 (#1547) in #1670.

## [5.29.2] - 2026-10-29

### Security

- zstd-sys 2.1.2, for RUSTSEC-2026-0410, which affects only the WebAssembly
  viewer. 6.0 has it through the zstd 0.14 move (#1563), which needs parquet
  60; on 5.x it is taken directly in #1595. RUSTSEC-2026-0391,
  RUSTSEC-2026-0398 and RUSTSEC-2026-0403 (zstd, zstd-safe) remain on 5.x.

### Fixed

- `memory_pagecache` loads on 6.18 and later kernels. From 6.18
  `folio->flags` is a `memdesc_flags_t` struct, so the CO-RE relocation for
  the integer read of it failed, the verifier rejected the fill and eviction
  programs, and the sampler failed with `Invalid argument (os error 22)`. The
  flags word is now read from `flags.f` where the kernel wraps it.
  Backported from 6.0 (#1590) in #1595.

## [5.29.1] - 2026-10-27

### Fixed

- `memory_writeback` loads on kernels whose `enum wb_reason` has no
  `WB_REASON_LAPTOP_TIMER`, such as 7.0. The CO-RE relocation for it
  failed, the verifier rejected `writeback_start`, and the sampler failed
  with `Invalid argument (os error 22)`. Each reason is now compared only
  when the running kernel's enum has it; `writeback_runs` with
  `reason=laptop_timer` stays at zero on kernels without it (#1572).
  Backported from 6.0 (#1578) in #1580.
- The release workflow updates the Homebrew formula again. It failed for
  5.29.0 because Homebrew now refuses formulae from an untrusted tap; the
  workflow runs `brew trust --tap iopsystems/iop` after `brew tap`.
  Backported from 6.0 (#1579) in #1580.

## [5.29.0] - 2026-10-27

### Security

- rustls 0.23.46, for RUSTSEC-2026-0346 through 0349. Backported from 6.0
  (#1467) in #1479.
- rustls-webpki 0.103.16 and webpki-root-certs 1.0.10, for RUSTSEC-2026-0382
  and RUSTSEC-2026-0383. Backported from 6.0 (#1510) in #1511.

### Added

- `tcp_mib` sampler: TCP counters the kernel keeps as SNMP MIBs, from the
  `TcpExt` section of `/proc/net/netstat` and the `Tcp` section of
  `/proc/net/snmp`. Delayed-ACK timer firings and deferrals, and duplicate
  data received; RTO expirations, tail loss probes and their recoveries,
  lost-segment retransmits by fast recovery or slow start, spurious RTOs,
  fast recoveries by SACK or Reno, retransmits lost again, D-SACKs received
  and sent by kind, and `tcp_segments_retransmitted`; zero-window transitions,
  withheld zero windows and zero-window drops; receive-queue prunes, prune
  failures, out-of-order prunes, collapsed buffers, backlog drops,
  receive-buffer drops, out-of-order queueing and TCP memory-pressure
  entries; autocorking; listen overflows and drops; aborts by reason; open
  failures, established resets, resets sent, input and checksum errors; and
  `tcp_established_connections` as a gauge. Columns are matched by name, so
  a column the kernel does not print leaves its metric absent. Enabled by
  default, like `memory_vmstat`. The viewer's Network section plots each
  metric under TCP when the recording has it. Backported from 6.0 (#1472) in #1478.
- Ubuntu 26.04 (resolute) packages, for amd64 and arm64, published to the
  `ubuntu-resolute` apt repository. (#1573)

### Changed

- Debian and Ubuntu packages are published only to rezolus's own apt
  repositories (`<distro>-<codename>`), no longer also to the SystemsLab
  package registry. The `systemslab-repo` package (0.0.14 and later) lists
  rezolus's repositories. (#1573)

### Fixed

- Viewer: a display-mode line chart asks for one bucket per 4 px of its
  width instead of one per pixel, so a long range is drawn in a quarter as
  many buckets, and their min/max envelope no longer fills the chart. A
  per-entity heatmap draws in one frame up to 60000 cells; it was drawn
  progressively above 3000, which cleared and repainted it over several
  frames on every live refresh. Per-entity heatmaps are still fetched at
  the recording's interval on 5.x. Backported from 6.0 (#1421, #1525) in
  #1528.
- Viewer: a decimated multi-series line chart draws continuous lines. Once a
  range holds more samples than the chart's point budget, each point was
  drawn as a short dash followed by a gap, and percentile uncertainty bands
  were not drawn, because the gap check compared buckets with the recording
  interval. It now uses the spacing between buckets, and decimated lines are
  drawn unstepped, like the single-series decimated median. The min/max
  envelope still spans a bucket that is actually missing (#1519). Backported
  from 6.0 (#1520) in #1521.
- `cpu_perf`: `cgroup_cpu_cycles` and `cgroup_cpu_instructions` no longer
  credit a failed counter read as a count. The `sched_switch` program read
  the counters with `bpf_perf_event_read`, which returns a negative errno
  in the same u64 as the count. When the counter group was off the PMU
  (`-EBUSY`), the next switch credited minus the counter's count since the
  agent opened it to one cgroup, so that cgroup's series went backwards or
  wrapped to near 2^64. On a CPU with no counter open (outside a partial
  `reserved_pmu_counters` grant, or where the group failed to open) the
  first switch lowered one cgroup's counter by 2. Counters are now read with
  `bpf_perf_event_read_value`; a failed read credits nothing, and the next
  good read sets a new baseline. Backported from 6.0 (#1477) in #1480.

## [5.28.0] - 2026-10-13

### Added

- `drivehealth` reads the EC2 NVMe detailed performance statistics (log page
  0xD0) from EBS and instance store volumes on Nitro instances:
  `drive_performance_exceeded_time` (time demand exceeded the volume's or
  instance's IOPS or throughput limit) and `drive_queue_length`. Not yet run
  against a real EBS or instance store device. Backported from 6.0 (#1455)
  in #1456.

### Changed

- **`task_cpu_usage` series are no longer keyed by thread ID.** With
  `task_attribution = true`, the `id` label and `x<n>` series-name suffix
  are a slot index; select a thread by its `pid` label. (#1451)

- Reduced overhead when threads with neighbouring thread IDs run on
  different CPUs, by indexing per-thread BPF arrays through a permutation of
  the thread ID. (#1451)

- Reduced overhead by giving each CPU its own slice of every BPF histogram,
  at about 4 KiB of memory per possible CPU per histogram (about 42 MiB for
  all 58 at 192 CPUs). A read sums the slices: agent CPU over 30 s of
  `/metrics/json` reads every 50 ms went from 8570-8600 ms to 8880-8930 ms
  on 56 vCPUs. (#1451)

- Reduced overhead when many CPUs count the same cgroup, by giving each
  per-cgroup BPF counter 16 copies: 512 KiB per per-cgroup map instead of
  32 KiB, 23.5 MiB with every cgroup-counting sampler enabled (19.3 MB
  measured with the default samplers, against 3.5 MB). With cgroup
  attribution off the maps are not created. (#1452)

These BPF changes were measured on kernel 6.12 and have not yet been loaded
on 5.8-5.10 kernels.

### Fixed

- `cpu_l3` reports unsupported on a machine without L3 cache perf counters,
  such as a VM without a PMU, so `rezolus status` no longer exits 1 there. A
  permission refusal is also unsupported and names `perf_event_paranoid`,
  `CAP_PERFMON` and seccomp; any other open error is still a failure, now
  with its errno. (#1459)

- Corrected the swapped `memory_numa_miss` and `memory_numa_foreign`
  descriptions. The NUMA dashboard's remote plot now uses
  `memory_numa_other`, a Memory Policy subgroup plots hit, miss and
  interleave, and MCP anomaly detection analyses local, other and miss.
  (#1459)

- The agent's start-up log gives the reason for a sampler that is
  unsupported at init; it printed nothing after the dash. (#1459)

## [5.27.0] - 2026-10-12

### Changed

- **`tcp_packet_latency` costs less per segment and per read.** It kept
  each socket's start time in a hash map: every data segment attempted an
  insert, taking the bucket lock, and a read that found an entry deleted it.
  It now keeps them in a fixed 4 MiB array of one-word slots indexed by a
  hash of the socket's address, and attaches `tp_btf` programs where the
  kernel has `bpf_skc_to_tcp_sock` (5.9+), `raw_tp` otherwise. In a 6.12 VM
  over loopback (valkey-benchmark 4 KiB SET/GET, 48 clients, one run per
  arm), ns per run for `tcp_probe` / `tcp_rcv_space_adjust` went from
  393 / 598 to 254 / 364 with `tp_btf` and to 296 / 307 with `raw_tp`.
  - Only an in-order data segment (sequence number `rcv_nxt`) starts a
    sample. Duplicate, out-of-order and beyond-window segments used to, and
    a dropped one could leave a start time that a much later read recorded.
    An in-order segment the kernel then drops still starts one, as before.
  - A segment whose slot holds another socket's start time is not timed:
    about K / 2^19 of segments when K sockets hold a start time at once
    (0.20-0.22% of samples at 2000 clients against an exact reference).
    When a later in-order segment arrives before the read, the sample
    starts there and is shorter than the data's wait.
  - The old map stopped timing new sockets once 10240 held a start time;
    misses now grow with K instead (about 2% at K = 10240).

## [5.26.0] - 2026-10-09

### Added

- **Block IO and NVMe drive health on macOS.** `blockio_requests` publishes
  `blockio_operations` and `blockio_bytes` from the storage drivers' IOKit
  statistics, plus the macOS-only `blockio_retries`, `blockio_service_time`
  and `blockio_driver_errors`. `drivehealth` publishes `drive_temperature`,
  the warning and critical temperature-time counters and the thermal-throttle
  counters from each NVMe drive's SMART log. Neither needs root.

## [5.25.1] - 2026-10-04

### Fixed

- **Hindsight records through an agent outage.** A failed scrape exited
  Hindsight with status 1, so restarting the agent (a package upgrade, for
  example) discarded the buffer with no capture and left its staging
  directory behind; with `Restart=on-failure` each agent restart added
  another. A failed scrape is now a tick with no row: Hindsight keeps its
  buffer, keeps sealing and evicting, and tries again on the next tick. A
  scrape that gets no response within three intervals or 5 s, whichever is
  longer, returns an error status or does not decode counts as failed. The
  scrape had no timeout, so a hung agent also stalled the loop and stops. A
  scrape slower than the interval but inside the timeout is still recorded,
  as before. Hindsight logs a warning when the first scrape fails, a line
  when one succeeds again, and a warning when the agent's producer epoch
  changes (a restart between two scrapes fails neither). `/status` gains
  `failed_scrapes` and `scrapes_failing_since`. An agent that cannot be
  reached at startup still exits; the probe now runs before the staging
  directory is created, so that exit no longer leaves an empty one in
  `buffer_dir`.

## [5.25.0] - 2026-10-03

The per-cgroup BPF cost reductions, the `cgroup_attribution` option for five
more samplers and the hindsight stop fix from 6.0, backported in #1406.

### Changed

- `cpu_usage`, `cpu_migrations`, `cpu_tlb_flush`, `scheduler_runqueue` and
  `syscall_counts` honour `cgroup_attribution`, on by default as for
  `cpu_perf`, so nothing changes unless a config sets it. With
  `cgroup_attribution = false` the per-cgroup path (the task-group read, the
  new-cgroup check and the per-cgroup adds) is folded out of each sampler's
  hook and the `cgroup_*` series are absent; host-level series are
  unchanged. A config that already sets `[defaults] cgroup_attribution =
  false` now reaches these five samplers as well. The cgroups view finds
  cgroup names from any per-cgroup series when `cgroup_cpu_usage` is absent.
- `syscall_counts` attaches to `sys_enter` as a raw tracepoint (`tp_btf`,
  or `raw_tp` without kernel BTF) instead of the `raw_syscalls/sys_enter`
  tracepoint, and its per-cgroup path reads the task group once, as direct
  loads from a BTF task pointer on kernels from 5.11. On bare metal (EPYC
  4564P, 6.12, measured on 6.0) the program costs 33–39 ns per syscall with
  `cgroup_attribution` on, down from 140–151 ns.
- Every sampler with a per-event cgroup path reads the task group once, as
  direct loads from a BTF task pointer where the program is `tp_btf`,
  `fentry` or `fexit`, instead of through up to seven
  `bpf_probe_read_kernel()` calls. `cpu_tlb_flush` attaches to `tlb_flush`
  as `tp_btf` where the kernel has BTF.
- `scheduler_runqueue`, `cpu_migrations` and `cpu_usage` read the task's
  pid, state and CPU times as direct loads from BTF pointers.
  `syscall_latency` attaches to `sys_enter` and `sys_exit` as raw
  tracepoints instead of the `raw_syscalls` tracepoints. With `bpftrace`
  keeping classic programs on those tracepoints, the two syscall samplers
  together cost about 121 ns more per syscall than on classic tracepoints;
  with no other syscall tracer they cost about 82 ns less (KVM guest,
  measured on 6.0).
- The series of every sampler above are unchanged. Kernels older than 5.11
  keep the `bpf_probe_read_kernel()` paths.

### Fixed

- **Hindsight exits on SIGTERM and SIGINT.** Hindsight treated SIGTERM and
  SIGINT like SIGHUP: it captured the buffer and kept recording. `systemctl
  stop` and `restart` therefore waited out `TimeoutStopSec` (120 s) and
  SIGKILLed the daemon, leaving its buffer directory behind. SIGTERM and
  SIGINT now capture the buffer and exit with status 0, or 1 if that capture
  failed. A stop during a SIGHUP capture exits when that capture completes;
  a second stop exits at once with status 2 and removes the buffer
  directory. SIGHUP captures and keeps recording, and a SIGHUP during a
  capture is ignored.

## [5.24.0] - 2026-09-29

The filesystem telemetry and the attribution options from 6.0, backported in
#1376.

### Added

- `memory_pagecache` sampler (opt-in): the page cache's traffic per mount,
  and per cgroup with `cgroup_attribution = true`. Buffered read calls and
  bytes from one `fentry` on `filemap_read`, pages filled by the filling
  task's context (read, write, fault, other) from the add tracepoint, pages
  evicted, and mmap faults. Pages filled during reads over bytes read is the
  read miss ratio. The memory dashboard's Page Cache group gains the rates
  and the miss ratio when a recording has them.
- `xfs_log` sampler (opt-in): how long threads block on the XFS log, per
  mount and per cgroup, with host-wide latency histograms. Waiting for log
  space is the `xfs_log_grant_sleep`/`_wake` pair; a log force is
  `fentry`/`fexit` on `xfs_log_force` and `xfs_log_force_seq` (the fsync's
  log write); CIL-full waits are counted. The counts equal
  `xfs_log_space_sleeps` and `xfs_log_forces` from `xfs_stats` per mount;
  the time and the cgroup are what the stats file cannot carry. Needs
  kernels 5.12+ with XFS's BTF. The XFS dashboard gains a Blocked Time
  group and the cgroups dashboard an XFS log blocked-time plot.
- `xfs_stats` sampler: XFS's own per-mount counters from
  `/sys/fs/xfs/<dev>/stats/stats`, one sysfs read per XFS mount off the
  scrape cycle (1 s default): log writes, forces and force sleeps, in-core
  log buffer stalls, log-space requests and sleeps, AIL pusher outcomes,
  transactions, inode-cache lookups by outcome and reclaims, extents and
  blocks allocated and freed, directory operations, file calls and bytes,
  and the metadata buffer cache. Labeled `mount`, `fstype`, `devnum` and
  `block_device` through the same slot registry as the ext4 samplers, which
  now also assigns slots to XFS mounts. The viewer gains an XFS section.

- `ext4_ops` sampler (opt-in, never enabled by `[defaults]`): how long fsync,
  unlink, write and rename held the calling thread inside ext4. `ext4_op_latency{op}`
  histograms; per-filesystem `ext4_ops{op}`, `ext4_op_time{op}`,
  `ext4_op_errors{op}` and `ext4_write_bytes`; per-cgroup `cgroup_ext4_ops{op}`
  and `cgroup_ext4_op_time{op}`, the time a service's request threads are held
  inside the filesystem (with `cgroup_attribution = true`). fsync and unlink from their tracepoints, write and
  rename from `fentry`/`fexit` on `ext4_file_write_iter` and `ext4_rename2`
  (its arity confirmed from BTF), start timestamps in task local storage;
  kernels 5.12+. The ext4 dashboard gains an Operations group and a
  Write Path group that puts application bytes, writeback bytes, journal
  bytes and device bytes on one axis; the cgroup dashboards gain ext4 Blocked
  Time.

### Changed

- `cpu_perf` honours `cgroup_attribution` (on by default for this
  sampler). With `cgroup_attribution = false` its `sched_switch` program is
  not loaded, so nothing reads the PMU per context switch; `cpu_cycles` and
  `cpu_instructions` are read per CPU at scrape time and the `cgroup_cpu_*`
  series are absent. On a KVM guest with an emulated PMU the program's two
  counter reads measured 20 µs per context switch. A `[defaults]
  cgroup_attribution = false` reaches `cpu_perf` too.
- `cpu_usage` no longer exports `task_cpu_usage` unless its section (or
  `[defaults]`) sets `task_attribution = true`. The per-task accounting the
  host and cgroup totals are computed from still runs; what is dropped by
  default is the export: the task-metadata and task-exit events, the walk of
  the per-pid map's populated slots each time a snapshot is served, and one
  series per thread in recordings. Measured under 27 K short threads/s:
  refresh p50 78 µs off against 3,690 µs on, host totals unchanged.
- `ext4_journal` and `ext4_alloc` counters are per filesystem: every counter
  carries `mount`, `fstype`, `devnum` and `block_device`, the labels the
  `filesystem` sampler gives the same mount, with `mount="other"` for a
  device the agent's mount table does not know yet. The BPF programs look the
  device up in a `dev_t → slot` map the agent keeps in step with
  `/proc/self/mountinfo` (rescanned every 10 s, and sooner when `other`
  moves); counter banks are per CPU and per slot, 8 MiB and 12 MiB of
  eagerly allocated map for the two samplers. jbd2 events from an ocfs2
  mount get their own slot rather than being folded into the ext4 totals.
  Histograms stay host-wide. The ext4 dashboard draws one line per mount.
  Queries that sum these counters are unaffected; anything matching their
  exact label set sees the new labels.
- `ext4_ops` and `xfs_log` attribute to cgroups only when their section (or
  `[defaults]`) sets `cgroup_attribution = true`. The per-cgroup path was
  measured at half the end hook's cost (265 of 535 ns), so it is off by
  default; when off, the `cgroup_ext4_*` and `cgroup_xfs_log_*` series are
  absent and the path is folded out of the loaded program.

## [5.23.1] - 2026-09-29

5.23.0 was tagged but never published: its Ubuntu 20.04 package failed to
build, so no packages or release were made. 5.23.1 is that release without
focal.

### Removed

- **Ubuntu 20.04 (focal) packages are no longer built.** Focal ships clang 10,
  and the `memory_writeback` sampler's CO-RE enum relocations
  (`bpf_core_enum_value`) need clang 12, so the focal package no longer
  compiles. Focal's standard support ended in May 2025 and its GA kernel
  (5.4) is below the 5.8 minimum. Its repository keeps serving 5.22.1, the
  last focal release; `install.sh` still installs it there, with a warning.

### Added

- `rezolus mcp install` registers the MCP server with Claude Code and
  installs the `rezolus-mcp` skill, which tells the client how to investigate
  a recording (describe it and its metrics before querying, extract features
  before forming hypotheses, pick one recording out of a multi-recording
  archive). Registration runs `claude mcp add` in user (default) or project
  scope and replaces an existing entry in that scope; without `claude` on
  `PATH`, project scope writes `.mcp.json` and user scope prints the command.
  `--dry-run` changes nothing and `--no-skill` registers only. The skill file
  is replaced only when it is this skill and never through a symlink, and a
  warning names the removal command when another scope's `rezolus` entry
  would win. Backported from 6.0 without the server flags, since 5.x has
  only the read tools.

- `memory_slabinfo` sampler: sizes of the dentry, VFS/ext4/XFS inode,
  ext4 extent-status, jbd2 journal-head, buffer-head and page-cache-index
  slab caches from `/proc/slabinfo` (`memory_slab_cache_objects{cache,state}`,
  `memory_slab_cache_bytes{cache}`), read at most once per `interval`
  (60 s default) off the scrape cycle. Answers whether the metadata caches
  fit; `ext4_inode_cache` here is the cause behind `ext4_inode_loads`.
  Caches the kernel lacks are absent. The Memory dashboard's Kernel subgroup
  shows the caches when the recording has them.

- `filesystem` sampler: for each ext4 filesystem, `filesystem_errors` (the
  superblock's persisted error count, from sysfs `errors_count`) and
  `filesystem_written_bytes` (lifetime bytes written to the block device,
  journal included, from sysfs `lifetime_write_kbytes`), read on the existing
  60 s sweep and absent on other filesystem types. The Filesystem dashboard
  gains Device Writes and Errors cards.

- `syscall_counts` / `syscall_latency`: a `sync` class (`op="sync"`) for
  `fsync`, `fdatasync`, `sync`, `syncfs` and `msync`, split out of the
  `filesystem` and `memory` classes so their latency, a device round trip,
  is no longer averaged into metadata calls that complete from cache. New
  `syscall{op="sync"}`, `cgroup_syscall{op="sync"}` and
  `syscall_latency{op="sync"}` series; the Syscall dashboard gains a Sync
  subgroup.

- `ext4_alloc` sampler: BPF on ext4's block allocator and the metadata reads
  around it. Per extent allocation, requested versus returned blocks, groups
  scanned and the criterion reached (`ext4_allocations`,
  `ext4_allocation_blocks{kind}`, `ext4_allocation_groups_scanned`,
  `ext4_allocations_by_criterion{criterion}`, `ext4_allocation_size`);
  blocks freed; inodes allocated and freed; writeback passes with pages
  written, skipped and errors; discarded blocks and preallocation releases;
  and the synchronous inode-table and bitmap reads (`ext4_inode_loads`,
  `ext4_bitmap_loads{kind}`). Host-wide. The viewer's ext4 section gains
  Allocator, Inodes, Writeback and Metadata Reads groups.

- `memory_writeback` sampler: BPF on the page-cache writeback tracepoints.
  `writeback_throttle_latency`, `writeback_throttle_checks`,
  `writeback_throttle_events` and `writeback_throttled_time` from
  `balance_dirty_pages` (the sleep the dirty-page throttle imposes on
  writers); `writeback_runs{reason}` from `writeback_start`;
  `writeback_pages_written`. `balance_dirty_pages` has had two argument
  lists, so the sampler reads the tracepoint's argument count from BTF
  (`kernel_btf_tracepoint_arg_count`) and loads the matching program, or
  disables the hook and reports degraded when neither matches. The viewer's
  Memory section shows throttle latency, throttle rate, runs by reason and
  pages written when the recording has them.

- `memory_vmstat` exports `memory_pages_dirtied` and `memory_pages_written`
  (`nr_dirtied`, `nr_written`): the complete page-cache writeback counts,
  including pages written by integrity syncs, which the flusher's
  `writeback_pages_written` tracepoint does not account for.

- `memory_vmstat` exports the rest of what `/proc/vmstat` says about memory
  pressure, from the file it already reads: the dirty limits the writeback
  throttle uses (`memory_dirty_threshold{kind}`, gauges in bytes); reclaim
  scanned and reclaimed by kswapd versus direct (`memory_reclaim_scanned`,
  `memory_reclaim_reclaimed`), `memory_allocation_stalls` summed over
  zones; `memory_page_faults` and `memory_major_page_faults`; swap in and
  out; working-set refaults, activations and restores by file/anon (5.9+);
  `memory_oom_kills`; THP faults by outcome, collapses and splits;
  compaction stalls and outcomes; and the NUMA balancer's PTE updates, hint
  faults and migrations. Absent lines leave their metric absent. The viewer's
  Memory section gains Reclaim, Working Set and dirty-limit plots, gated on
  the recording.

- `memory_meminfo` exports 30 more gauges from the `/proc/meminfo` it
  already reads: `memory_dirty` and `memory_writeback`; the LRU lists
  (`memory_active`/`memory_inactive` by `kind`, `memory_unevictable`,
  `memory_mlocked`, `memory_shmem`, `memory_mapped`, `memory_anon`); kernel
  memory (`memory_slab` by `kind`, `memory_kernel_reclaimable`,
  `memory_kernel_stack`, `memory_page_tables`, `memory_percpu`); swap
  (`memory_swap_total`/`_free`/`_cached`); overcommit (`memory_commit_limit`,
  `memory_committed`); huge pages (`memory_hugepages_anon`/`_shmem`/`_file`,
  `memory_hugetlb`, `memory_hugetlb_pages` by `state`); and
  `memory_hardware_corrupted`. A line the kernel does not print leaves its
  gauge absent rather than 0. The viewer's Memory section gains Writeback,
  Page Cache, Anonymous, Kernel, Swap and Huge Pages subgroups, shown when
  the recording has the metrics.

- `ext4_journal` sampler: BPF on the jbd2 and ext4 tracepoints. Every phase
  of each journal commit (`ext4_journal_commit_latency{phase}`), commit,
  handle and block counts, checkpoint latency and counts, lock-buffer stalls,
  fsync/fdatasync counts and errors (`ext4_sync_file`,
  `ext4_sync_file_errors`), and `ext4_errors`/`ext4_shutdowns`. Host-wide.
  jbd2 reports its phases in jiffies; the sampler converts with a tick
  measured by `clock_getres(CLOCK_MONOTONIC_COARSE)`. The `tp_btf`/`raw_tp`
  twin is chosen per hook by `kernel_btf_has_tracepoints`, which consults
  module BTF as well as vmlinux, since ext4 is a module on some kernels.
  Viewer gains an ext4 section. Design: `docs/journal/2026-09-28-ext4-sampler.md`.

- The reader reads long tables in dendro archives, the 6.0 layout: one row
  per tick and occupant, with each occupant's labels in a parquet stream
  beside the table (`<table>/occupants`; the format is metriken-segment
  0.1.0's, the relabel metriken-query 0.32.0's).
  Series carry the occupant's labels plus an internal `__occupant__`, and
  filters on those labels work. Checked against the same data written one
  column per slot: every query agrees. Nothing writes this layout yet.

- `rezolus view`, `rezolus mcp` and the static-site viewer open dendro
  archives, recognized by content like a `.rez`. `RezReader` reads its
  container through a `Catalog` trait (`crates/rez/src/catalog.rs`) that
  `.rez` v3 and dendro both implement, so an archive written by
  `recording upgrade --to dendro` reads as the `.rez` it came from. Checked on
  two real recordings (581 MB and 1.28 GB): the same `mcp query` answers from
  the original and the conversion, per-thread and per-cgroup queries
  included. The `recording` subcommands still take `.rez` only.

- `recording upgrade --to dendro in.rez -o out.dendro` writes a copy of a
  `.rez` (v1, v2 or v3) as a dendro archive, the container #1224 plans for
  6.0. Recordings become sources and tables become streams; segment, WAL and
  caller-row bytes are copied unchanged, and WAL rows a sealed segment
  already holds are dropped. A timestamp above `i64::MAX` is refused rather
  than wrapped. `-o` is required and must not exist, because no rezolus
  release reads the output yet; opening one anywhere a `.rez` is expected now
  fails naming it as a dendro archive rather than with `no such table:
  recordings`. Measured on a 1.28 GB, 5,874-segment archive: 7.0 s, and the
  output matches the input table by table.

### Changed

- The archive reader moved to metriken-archive 0.1.0 (`ArchiveReader`), with
  no change in behaviour: every reader test passes unchanged. `RezReader`
  is now a wrapper that recognizes the container (a `.rez` v1/v2/v3 or a
  dendro archive) and derefs to `ArchiveReader`, so call sites are
  unchanged. `RezDb` implements `metriken_archive::Catalog`, and the
  identity index is read through `reader::IdentityIndex`, an
  `metriken_archive::IndexRelabel`. `catalog::Container::of_path` returns
  `None` for a file that is not a catalog container.

- The WAL row format (`WalGroupRow`, `WalCell`, `WalValue`) and WAL-tail
  materialization moved from `crates/rez/src/wal.rs` to metriken-segment
  0.1.2, and `wal_group_row`/`group_approx_bytes` to metriken-exposition
  0.21.1, with no change in behaviour; `rez::wal` and `rez::rez` re-export
  them. `WalValue::of` is now `rez::wal::wal_value`. The unused pre-dendro
  stream framing in `crates/rez/src/wire.rs` (`StreamFrame`,
  `encode_frame`, `decode_frame`, `encode_frame_filtered`,
  `STREAM_CONTENT_TYPE`) is deleted: `/metrics/stream` has sent dendro's
  replication frames since it shipped.

- The wide segment format, meaning the table model, its parquet encoding
  and decoding, `TableBuilder`/`GroupTableBuilder`, `Window` and the
  `GroupSchema` mirror, moved from `crates/rez` to metriken-segment 0.1.1,
  with no change in behaviour. `crates/rez` re-exports it under the old
  names. `TableBuilder::push_entries` is now the `rez::rez::PushEntries`
  trait. Dependencies: metriken-exposition 0.21.0, metriken-query 0.33.0.

- Agent: `syscall{op}` is now per-CPU, one series per op per CPU with an
  `id` label, as `cpu_usage` is (docs/principles.md principle 9). The BPF
  map already kept a bank per CPU; the sampler summed them before export.
  Dashboards sum over CPUs and are unchanged. A Prometheus scrape of the
  exporter now gets per-CPU series, so a query that read the host total
  needs `sum without (id)`. Measured on a 32-CPU host: refresh p50 43 µs and
  p90 96 µs, against 45 µs and 85 µs before.

- dendro 0.2.2 → 0.3.0: `Frame` is `#[non_exhaustive]`, so the recorder's
  frame naming has a catch-all arm. Behaviour is unchanged: the recorder still
  refuses any frame kind it was not written for.

- Hindsight logs the address its HTTP endpoint actually bound, not the
  configured one, so `listen = "127.0.0.1:0"` reports the port it got.

### Fixed

- Agent: a `/metrics/stream` interval with no reading to send (before the
  first sampling pass, or when a snapshot failed to encode) now gets an empty
  `Rows` frame with the next `seq`, as every other interval does. It was
  skipped, which left a gap a subscriber reads as lost intervals, and a
  subscriber waiting on its first interval waited for the next one.

- Agent: `cpu_usage` lost CPU from the per-CPU and per-cgroup totals under
  task churn, not only from the per-task view. Two causes, both in how a new
  task is started in BPF:
  - A task whose `task_info` event did not fit in the ring buffer (drained
    only when a snapshot is taken, about 1,130 events) looked new on every
    accounting hit and had its baseline re-zeroed each time, so every delta
    was skipped. The baseline is now set once per task instance and only the
    metadata send is retried.
  - Every task's first observation was skipped, which drops all the CPU of a
    thread that lives about one tick, and each field's first non-zero value.
    A task that started after the agent attached is now counted from zero; one
    that predates it is counted from its first observation, so an agent
    restart still does not credit running tasks' lifetime CPU to one tick.

  Measured on a 32-core host with 60 s of `stress-ng --pthread` (about 18,000
  threads/s) against the kernel's `cpu.stat`: the cgroup's CPU went from 22%
  of the kernel's figure (5.20.0) to 85%, system time from 20 to 80 of 94
  core-seconds. Without churn, totals were already within 1%.

- Recorder: retention of the identity index kept too little. It cut each
  stream's `caller_rows` at the latest `Full` at or before the row cutoff, but
  a segment is evicted only when its newest row is older than the cutoff, so a
  segment spanning the cutoff kept rows older than it and lost the `Full`
  they depend on. The reader would then skip the `Delta`s before its first
  `Full`, so up to one seal age (300 s) of rows at the old end of a rolling
  buffer would read without their task and cgroup labels. The cut is now the
  latest `Full` at or before the oldest row the stream still holds after
  eviction. No shipped path hit this: `hindsight` is the only caller of
  retention and it scrapes, so it writes no index, and `record --stream`
  writes the index but never evicts. It would have appeared once the rolling
  buffer took the stream. (introduced in #1281, v5.22.0)

## [5.22.1] - 2026-09-24

### Changed

- Viewer/dashboard: the section payload no longer carries `num_series`.
  Computing it counted every label set of every metric, which on a `.rez`
  forced every table's reader to be built — for an indexed table, replaying
  the identity index — the first time `/api/v1/sections` was asked, and
  re-walked the labels on every ask after that, undoing the lazy open for
  the first request a page makes. The rezolus viewer never rendered the
  number; systemslab's metrics page showed it as "N series" and drops that
  label in iopsystems/systemslab#6268.

## [5.22.0] - 2026-09-23

### Added

- Reader: a group table whose slots the identity index describes is read
  through it. A group table's columns are its slots, and a slot changes hands
  — a task exits and another lands in its BPF map slot, a cgroup id is
  recycled — so a column's own labels can only say what the slot meant when
  the segment was written. The reader now replays the stream's `caller_rows`
  into per-slot occupancy spans and cuts each column into one series per
  occupant, labelled with what the index says, with the occupant's `__uid__`
  on it. On archives that carry identity in both places today the two read
  paths agree series for series; once the writer stops copying identity into
  column metadata, the index is where the labels live. (#1280, #1284)
- Recorder: `record --stream` restates every stream's slot set into the
  archive every 300 s (the seal policy's age bound), so a rolling buffer can
  evict identity history and a reader of a long recording replays one
  restatement period rather than everything since connect. Retention cuts a
  stream's `caller_rows` back to the latest full restatement at or before the
  row cutoff and never past it; a stream with none on record keeps its
  history. (#1281)

### Changed

- Reader: a `.rez` table's segments are fetched from the archive as a query
  touches them, through a cache bounded by `--cache-size-mb`, instead of
  every segment's bytes and parsed footer being held for the reader's life.
  Open reads each footer once for the identity indexes and a per-segment time
  span, then lets it go. On a 1.3 GB, 9.6-hour archive whose per-task table
  had 159 segments of up to 2,851 columns, the viewer's resident size after
  building its dashboard went from 4.1 GB to 0.25 GB and `mcp
  describe-metrics` from 4.4 GB to 0.25 GB. Needs metriken-query 0.27.0.
  (#1283)
- Reader: `rate()` and `irate()` read each series as a sample stream and keep
  one interval's worth of it, so a query over many series costs the series it
  is looking at rather than the whole table. On the same archive,
  `sum(rate(task_cpu_usage[1m]))` over 6,644 task series peaked at 11.9 GB
  before and 0.98 GB after, with identical output. Needs metriken-query
  0.29.0. (#1286)
- Reader: composing a recording (systemslab's path) hands out one lazy child
  per table, built from the catalog the reader probes at open; a table opens
  the first time a composed query names one of its metrics, and composed
  `rate()` queries stream. Composing this archive used to open every table's
  every segment footer before any query. Needs metriken-query 0.30.0.
  (#1287)

### Fixed

- Reader: replaying a stream's identity index diffed the whole live slot set
  after every entry and serialized every slot for a state hash the reader
  never reads. On a ten-minute recording under task churn (248,511 entries)
  a query took 20 s; it takes 0.6 s. (#1282)

## [5.21.0] - 2026-09-23

### Added

- Agent: a `cpu_power` sampler reports CPU energy, power and idle-state
  residency, with Power and C-State Residency sections in the CPU dashboard.
  Everything is read through perf: the sampler discovers the `power`,
  `power_core`, `cstate_core` and `cstate_pkg` PMUs from
  `/sys/bus/event_source/devices` and opens counters on the CPUs each PMU's
  cpumask permits, so there is no vendor or model detection — which PMUs exist,
  which events they expose and which CPUs may read them are all properties the
  kernel already publishes, and they vary by part as much as by vendor. (#1071)
- Agent: an Intel GPU sampler, `gpu_intel_pmu`, covering integrated GPUs and
  discrete Arc cards through the i915/xe PMU. Each GPU registers its own PMU,
  discovered at init along with the engine set that GPU actually exposes: the
  perf type is assigned at boot and the engine set differs per part, so nothing
  is hardcoded. The viewer's per-GPU charts distinguish two vendors on one
  host. (#1173)
- Agent: a `filesystem` sampler reports total, free and available bytes and
  total and free inodes, plus whether it is read-only, for every locally mounted
  filesystem: one series per filesystem, labeled by `mount`, `fstype`, `devnum`
  and, for block-backed filesystems, `block_device`. The mount table is re-read on each sweep, so
  a filesystem mounted after startup appears on its own. Local filesystems
  only: network filesystems, FUSE and autofs are never sampled, and neither is a
  local filesystem another mount covers or that sits below a network, FUSE or
  autofs mount, because a lookup or `statvfs` that reaches a
  hard network mount blocks until the server answers. Sweeps
  run at most once per `[samplers.filesystem] interval` (default 60s), off the
  scrape cycle. The viewer gains a Filesystem section with one line per filesystem.
  (#1202)
- Agent: an opt-in Linux `hw_sensors` sampler reads native thermal zones, hwmon
  temperature and electrical channels, fan RPM/PWM, and cooling states. Includes
  INA3221 power derivation and Thor board interpretation, with a Hardware Sensors viewer
  section. Reads run in the blocking pool at a configurable interval (default
  5s). Thor inventory fixtures and synthetic Orin layouts are tested; hardware
  timing and Orin validation are still required before fleet-wide enablement.
  (#1203)
- Agent: `network_host_bytes` and `network_host_packets` count north/south
  traffic once, at the host boundary. The existing `network_bytes`/
  `network_packets` count TX once per `net_device` the skb is handed to rather
  than once per packet leaving the host, so a bonded host reports about twice
  its real egress and VLAN-over-bond three times. RX is not symmetric, which
  makes the older pair asymmetrically inflated rather than uniformly wrong. The
  new counters are additive; the old pair is unchanged. (#1214)
- Viewer: the host-boundary series appears above the per-interface panels in
  both dashboards and the TUI, rather than replacing them. The per-interface
  sum measured 3.04x the real figure on a bonded host, and about 1000x at idle
  on one running VMs, where loopback and virtual-interface traffic dominate.
  (#1219)
- Agent: `/metrics/rows`, a row-format endpoint that names a schema by hash
  instead of resending it on every scrape. `/metrics/binary` ships every
  acquisition group's full `GroupSchema` every time because each consumer
  decodes one snapshot in isolation; a consumer that keeps a cache does not
  need that. (#1237)
- Agent: a sampling clock of its own, running only while something is
  subscribed. `refresh()` was previously reachable from one place — a request
  whose TTL had expired — so the request was the cadence. Demand-driven rather
  than unconditional because a cross-CPU perf read measured 1002us p50 idle
  against 52us under load (19.3x): a perf event opened on another CPU charges
  that core's C-state exit latency to the read. (#1240)
- Agent: a sampling pass is served as dendro replication frames on
  `/metrics/stream`, with a slot index so that per-CPU churn stops resending
  schemas, and the index entries for a tick commit in the same transaction as
  the rows they describe. (#1247, #1249, #1254, #1257, #1260, #1266, #1267)
- Recorder: `--stream` subscribes to an agent's `/metrics/stream` instead of
  scraping it. A pump task per endpoint holds the subscription and the tick
  loop drains it, staging rows through the same path the row endpoint feeds.
  The recording is anchored on the handshake's clock and epoch. (#1261, #1272)
- Agent and recorder: a body carries the moment the values were read, and a
  recording keeps it. A timestamp used to be whatever clock read last — the
  recorder's tick when scraping, frame-emission time when streaming — and
  neither names the sample. Because the agent serves a cached pass for its TTL,
  a scrape inside that window gets values read up to a TTL earlier and one HTTP
  response looks the same either way. (#1269, #1270)
- Recorder: a capture records the version of the agent that produced it, under
  the `version` metadata key, in the `.rez` per-recording manifest and the
  parquet footer alike. Sampler behavior changes between builds, so when two
  recordings of one host disagree the first question is which agent versions
  wrote them — previously unanswerable from the files. (#1211)
- Agent: a `producer_epoch`, a v4 UUID minted once per process and carried on
  every snapshot. A consumer cannot otherwise tell a counter that was RESET
  from one that WRAPPED — both went down, and the arithmetic differs. The epoch
  changes when, and only when, every cumulative counter restarted from zero
  together. (#1231)
- Agent: a slot assignment mints its occupant's `__uid__`. A slot's labels say
  what it means, and two different things can carry the same labels — a PID
  wraps onto the same comm, a cgroup is deleted and recreated at the same path,
  a task restarts under the same name. A reader keying series on labels alone
  fuses those into one series with a reset in the middle, and attributes one
  task's counter to another. The uid is minted once per assignment from the
  assignment's generation and the producer epoch, and travels with the labels
  everywhere they already go: snapshot descriptors, `.rez` column metadata, and
  the identity index a stream carries. (#1276)
- Site: a physical AI section and a homepage theme toggle (#1262), and the
  README is now a guide to Rezolus workflows (#1263).

### Changed

- Agent: `network_traffic` attaches BTF-typed (`tp_btf`) rather than `raw_tp`.
  Without argument types the verifier compiles every field access to a
  `bpf_probe_read_kernel` call, and on a probe whose whole body is ~45ns one or
  two of those dominate it — which is why the host-boundary counters in #1214
  cost +28.8ns/run (+64%). (#1235)
- Agent: the schema cache validates by metadata version rather than by hashing
  labels. It folded every entry's label map into a 128-bit hash, for every slot
  of every group, every tick, so that a slot relabelled at a stable index would
  be noticed — measured at 13-19% of the agent's sampling CPU on a 32-core host
  in every build profiled. Labels only change on a slot assignment, and the
  metric store bumps a version on every mutation, so one version per metric now
  stands in for the fold. (#1277)
- Recorder: provenance describes a recording rather than a metric, and the
  Prometheus converter no longer labels individual metrics with it. (#1258,
  #1259)
- Consumers hide internal labels by rule rather than by name. A `__`-prefixed
  label is identity-bearing and matchable but dropped by `without` and hidden
  in output, so every place that hid `__name__` by name, or listed storage keys
  by name, now goes through one predicate — `is_internal_label`/`is_storage_key`
  in the metric catalog, MCP `describe-metrics`, anomaly and correlation
  selectors and the TUI legend, and a shared `labels.js` for the web legends,
  boxplot, compare and explorers. Without this a `__`-prefixed label would have
  become the legend text of every series carrying it, because the frontend
  named a series by the first label that is not `__name__` and labels arrive
  sorted. (#1275)

### Fixed

- Viewer: a recording made below a one-second cadence is read and drawn at that
  cadence instead of at one second. The frontend floored every query step and
  histogram stride at 1s, so nine of every ten samples of a `--interval 100ms`
  recording were discarded and a 2 Hz signal came back as a flat line at its
  mean. Nothing in the query path required the floor — the engine takes `step`
  as seconds and works in nanoseconds — and the Step selector now offers the
  sub-second choices such a recording can resolve. (#1273)
- `.rez`: a sub-second archive reads back the values it holds. The query engine
  rounded every timestamp to a grid taken from the file's declared
  `sampling_interval_ms` — a key a `.rez` segment does not carry, so it assumed
  one second — and ten rows of a 100ms second collapsed onto one instant,
  leaving a sub-second query returning held-forward copies of each second's
  survivor. metriken-query 0.24.0 reads the recorded timestamps instead.
  **Existing archives were never damaged, only misread**: they need no
  re-recording. `RezReader::interval()` now reports a measured cadence rather
  than the 1s default every `.rez` inherited, which is what lets the viewer
  open a sub-second recording at its own resolution.
- Agent: `network_ethtool` counters have per-interface identity. One
  `&'static LazyCounter` was shared across every interface per stat NAME and
  written with `set()`, so on a host where more than one interface exposes ENA
  allowance stats, whichever interface `read_dir` enumerated last silently
  overwrote the others. Multi-ENI EC2 instances are ordinary, so this was not a
  corner case on the hosts this sampler exists to serve. (#1216)
- Hindsight: the daemon writes its buffer out before exiting. The packaged
  service set `KillSignal=SIGKILL`, which cannot be caught, so every
  `systemctl stop` and `restart` threw away the lookback window — the one thing
  a flight recorder exists to keep — and orphaned the staging directory, so
  repeated restarts accumulated buffers until the filesystem filled. (#1225)
- Hindsight: the rolling buffer gets its own directory under `/var/lib`. It
  previously went wherever `output` pointed, defaulting to `/tmp/rezolus.rez`,
  so out of the box a buffer sized for a useful lookback — hundreds of
  megabytes to gigabytes — was created on tmpfs. That is memory with extra
  steps, competing with the workload being observed, on the same host, during
  the incident being recorded. (#1234)
- Agent: a tap device is present, not absent. `collect_nics` kept only
  interfaces whose `operstate` is exactly `up`, and a tap reports `unknown` for
  its whole life because there is no carrier to report on, so every VM tap and
  tun interface was missing from the hardware inventory embedded in every
  recording taken on a hypervisor or VPN host. (#1236)
- Agent: a per-CPU group declares the CPUs the host has, not the slots it could
  have. Membership was a dense prefix over `possible_cpus()`, which returns
  `max_id + 1` over hot-addable ids and may have gaps. (#1244)
- `.rez`: a relabeled group slot gets its own column rather than the previous
  occupant's. A slot's descriptor name is `{metric_id}x{slot}` whatever its
  labels are, and columns were keyed on that name alone with metadata copied
  only at creation, so a reused slot wrote into the first identity's column and
  kept its labels. (#1232)
- `.rez`: an index entry's state belongs to the source, not to one stream.
  dendro's subscriber keeps one `index_state` per source, so with several
  groups emitting index frames in a tick only the last one's state survived.
  (#1251)
- Viewer: every per-point column is clipped when serving a display tile.
  `uncLo`, `uncHi` and the interpolated flags are indexed by the same point
  index as `t` but came through at full length, misaligned by the window's
  start. (#1250)
- Viewer: only a decimated tile is judged against the point budget. A tile that
  was never decimated already holds every sample the recording has across its
  range, so no refetch can return more, and rejecting it forced one anyway.
  (#1252)
- Agent: one clock anchor per agent, not one per connection. Every subscription
  minted its own anchor and advertised it in the handshake, so two subscribers
  to one agent were told the same source had two timelines. (#1268)
- Recorder: a scrape's window is read off the row's own clock. `request_ns`/
  `response_ns` came from a raw wall reading while the row holding them is
  stamped on the recorder's anchored timeline, and the archive stores a window
  as an offset from its row's `ts` — so the offset carried the wall-versus-
  anchor divergence instead of the read's position within the tick. (#1271)

### Security

- rustls 0.23.45, for RUSTSEC-2026-0285: TLS 1.3 handshake messages sent at the
  wrong encryption level were accepted when they followed a key-changing
  message in the same record, where RFC 8446 section 5.1 requires terminating
  the connection. (#1212)

### Dependencies

- Two grouped dependency updates, 23 and 21 crates (#1210, #1264). The second
  takes `histogram` 1.6.0, which validates configurations and bucket counts on
  deserialize; the exporter now relies on that rather than re-checking a
  histogram it cannot rebuild.
- dendro moves from git to crates.io and then to 0.2.0 and 0.2.1, pinning the
  replication contract the streaming endpoints are built on. (#1230, #1246,
  #1255)
- metriken-query 0.25.0. 0.24.0 stopped rounding a recording's timestamps to a
  declared sampling grid, which is what lets a sub-second recording read back
  the values it holds; 0.25.0 makes `__`-prefixed labels internal. (#1273,
  #1275)

## [5.20.0] - 2026-09-10

### Added

- Viewer: stretches of time the producer never observed are drawn as a dashed,
  band-less segment rather than in the same ink as measured data. `rate()`
  across a hole has a value but no honest uncertainty bound, and was previously
  indistinguishable from a real point. Applies to both the display and matrix
  paths, and per-capture in A/B compare. (#1193, #1199)
- Viewer: the compare badge lists every capture in an N-way comparison, not
  just the first two. (#1172)

### Changed

- **`cgroup_cpu_bandwidth_quota` and `cgroup_cpu_bandwidth_period` now report
  real values instead of `0`.** The `tg_set_cfs_bandwidth` kprobe read `PARM2`
  as a pointer when the kernel passes a `u64`, which faulted on modern kernels.
  Anything that encoded the zero — a dashboard panel, an alert threshold — will
  see these series move. The sampler also gains fentry twins, with the kprobes
  kept as the CO-RE-only fallback. (#1166, #1168)
- **An unwritten counter-group entry now reads as absent rather than zero**, so
  a sampler that populates part of a group no longer publishes phantom zero
  series for the rest. Externally-backed (BPF mmap) groups are deliberately
  unaffected: that memory is kernel zero-filled and cannot carry a sentinel.
  (#1188, #1190)
- Debian 11 packages are no longer published. The distribution is end-of-life.
  (#1179)
- Dependencies: `metriken` 0.11.0, `metriken-exposition` 0.20.0,
  `metriken-query` 0.23.0, plus 11 routine updates. (#1174, #1188, #1190)

### Fixed

- Viewer: a single hole no longer strips the uncertainty band from an entire
  decimated series. (#1193)

## [5.19.1] - 2026-09-09

### Added

- Agent: block IO latency is now split into its three phases, each a histogram
  broken down by `op` (read, write, flush, discard). `blockio_queue_latency` is
  the time a request waited before the device began servicing it — the
  component that grows under saturation, where device latency alone stays flat.
  `blockio_total_latency` is the end-to-end span the issuing workload actually
  experiences, measured directly rather than summed (two histograms cannot be
  added). The sampler already traced `block_rq_insert`, but insert and issue
  shared one timestamp and issue overwrote it, discarding the interval — so
  this needs no new probe attach. A request that goes straight to the driver
  has no queue phase and records no queue sample. (#1054, #1124)

### Changed

- **Agent: `blockio_latency` is renamed `blockio_device_latency`.** It is the
  same measurement — the pre-split metric always reported the issue-to-complete
  span — but the bare name became ambiguous once the queue and end-to-end
  phases were split out alongside it. Readers treat the two names as one
  metric: the viewer, dashboard, and TUI resolve whichever name a recording
  carries (`blockio_device_latency_metric`), so existing recordings keep
  rendering unchanged. External consumers that query `blockio_latency` by name
  — Prometheus rules, Grafana dashboards, saved PromQL — need updating.
  (#1054, #1124)

### Fixed

- Exporter: `/metrics/binary` served zero bytes when the agent could not be
  reached. To a scraper that only reads the body that is the same as an empty
  snapshot, but not to a consumer that probes the endpoint to decide what it
  speaks: zero bytes are not a msgpack document, so the probe concluded the
  endpoint was Prometheus and fell through to the text route. `rezolus record`
  probes exactly that way, so pointed at an exporter whose source had not come
  up yet it reported `detected Prometheus`, refused with `.rez requires a
  rezolus (msgpack) endpoint`, and recorded nothing for the whole run — even
  when the source appeared seconds later. It now serves a valid msgpack
  document carrying no metrics, which is both true and recoverable: the
  consumer keeps its connection and picks up real data the moment the agent
  appears. An empty body *from* the agent is normalized the same way. (#1176)

### Removed

- **Debian 11 (bullseye) packages are no longer published.** Debian 11 has
  reached end of life: `bullseye-security` was last signed on 2026-08-31 and
  its `Release` file expired on 2026-09-07. apt refuses an expired `Release`,
  so `apt-get update` fails inside the build container and cannot be made to
  succeed without disabling the freshness check — which would mean shipping
  packages built against an archive that receives no further security updates.
  Debian 11 users should stay on 5.19.0 or upgrade to bookworm or trixie. The
  install script and the supported-distribution list are updated to match, so
  it reports the release as unsupported rather than adding a repository that
  has no packages for it.

## [5.19.0] - 2026-08-31

### Changed

- Agent: a sampler for a capability the machine lacks now reports `unsupported`
  rather than `failed`, and `rezolus status` no longer exits non-zero because of
  it. A host whose CPU has no L3 cache domain, or which has no ROCm library or
  ethtool support, used to fail a readiness check over hardware it was never
  going to have. Monitoring that alerts on the status exit code will stop firing
  on such hosts; a genuine initialization failure still exits non-zero, and
  `disabled`, `unsupported` and `failed` are now three answers rather than two.
  (#1102, #1103)
- GPU: a Tegra SoC's integrated GPU no longer records utilization or PCIe link
  metrics. NVML answers both queries there and answers wrongly — a hard-coded
  0% utilization indistinguishable from a genuinely idle GPU once it is a row in
  an archive, and a placeholder generation and width for a link an iGPU does not
  have. `gpu_sm_utilization`, `gpu_dram_bandwidth_utilization` and the PCIe
  series are absent on those parts now rather than present and wrong. (#1108)
- Viewer/MCP: a query against a `.rez` archive is 12.8x faster. A query opens
  only the tables it touches, where before it materialized the whole archive and
  spent 91% of its wall time opening tables it never read. `.rez` is now at or
  ahead of a single parquet holding the same window. No format change — existing
  archives get this on read. (#1107)

### Added

- Recorder: several endpoints record into one `.rez`. `rezolus record --endpoint
  http://web-01:4241 --endpoint http://web-02:4241 -o fleet.rez` writes one
  archive holding a recording per host, where before more than one endpoint
  silently demoted the output to parquet. Both arms of an A/B can now be
  captured concurrently rather than in sequence, so they share their background
  load instead of differing in it as well as in the experiment. (#1109)
- Packaging: `.rpm` packages for Enterprise Linux 10, and the install script now
  accepts Rocky Linux, AlmaLinux, RHEL, CentOS Stream and Oracle Linux at major
  9 or 10. `curl -fsSL https://install.rezolus.com | sudo bash` failed outright
  on EL10 before. (#1113)

### Fixed

- Recording: reading a `.rez` while it is being written no longer panics when
  retention evicts a table mid-query. A quiet sampler's only rows could be
  dropped between the probe that named its table and the query that opened it,
  crashing the viewer or MCP against a hindsight rolling buffer — which is the
  one thing that buffer exists to be read as. A table that has gone is reported
  absent, the same as one that was never there. (#1112)
- Recording: a Prometheus source that emits timestamps no longer writes
  acquisition windows anchored decades before the rows holding them. The
  optional trailing timestamp in the exposition format is a federation staleness
  marker, not a claim about when we read; taking it at face value gave a row
  recorded in 2026 a window one second after the Unix epoch — a ~56-year error
  in the operand `rate()` prices its uncertainty from, nonsense rather than
  conservative. The window is our fetch. Any pushgateway or federation exporter
  produced this, on the parquet path as well as `.rez`. (#1111)

## [5.18.0] - 2026-08-26

### Changed

- Scheduler: runqueue latency no longer counts the idle task, so it measures
  time real tasks spent waiting instead of time CPUs spent asleep. Reported
  latency drops, and the spurious outliers in the top histogram bucket — an
  underflow from a slot shared across CPUs — are gone. Alert thresholds tuned
  against the old numbers will need revisiting. (#1035)
- Scheduler: involuntary context switches no longer count a CPU waking from
  idle as a preemption. On a lightly loaded machine this was most of the count,
  charged to the root cgroup, so systems appeared to be under preemption
  pressure that did not exist. (#1046)
- Scheduler: context switches are now split into voluntary and involuntary.
  Only involuntary was emitted before, which made "no voluntary switches"
  indistinguishable from "not measured" — so a blocking handoff between two
  processes on a pipe looked the same as real preemption, despite pointing at
  completely different causes. (#1040)
- CPU: a task's CPU time is no longer lost when it exits. The counter and its
  labels are now released together, so the series ends cleanly rather than the
  task's total going missing. Workloads with heavy process churn were
  undercounted. (#1037)
- BPF: perf counters that never measured anything are no longer published, so a
  zero can be trusted. A counter that never got a PMU slot used to be
  indistinguishable from one that legitimately measured zero, which is common
  under virtualization where the PMU may not be available at all. Metrics that
  were previously present-and-zero will now be absent on such hosts. (#1052)
- Agent: `snapshot_format` defaults to v3, which reshapes `/metrics/json` from a
  flat `{counters, gauges, histograms}` into `{groups: [...]}`, and changes
  `/metrics/binary` with it. In exchange, each reading carries the window it was
  actually acquired over, making `rate()` error bars precise rather than
  approximated — and scrapes cost roughly half the wall time and a third of the
  agent CPU. Anything parsing those endpoints directly needs updating; set
  `[general] snapshot_format = "v2"` to defer. (#1076)
- Recorder: `rezolus record` writes `rezolus.rez` by default rather than
  `rezolus.parquet`. The extension picks the format now, so `--format` is rarely
  needed. Scripts that record with no arguments and then read `rezolus.parquet`
  will not find it — they fail at the read rather than silently recording the
  wrong thing. A `--format` contradicting the extension is an error rather than
  a silent choice between them. (#1097)
- Recorder: `record --node` and `--instance` are gone. No reader was ever
  written for either, so they accepted a value and dropped it; anything that
  looked like it was labelling a recording was not. `--metadata node=NAME` and
  `--metadata instance=NAME` write the keys `combine` actually reads. Passing
  the old flags is now an error rather than a silent no-op. (#1097)
- Recording: the `parquet` subcommand group is now `recording`, since these
  commands stopped being parquet-specific once `.rez` arrived. `rezolus parquet
  ...` still works, so existing scripts keep running. (#1075)
- Recorder: the tar `.rez` container is no longer written. Archives from older
  releases still open everywhere, and `recording upgrade` converts one. (#1074)
- Status: `rezolus status` with no arguments asks the agent on this machine, and
  accepts a bare host or `host:port`. It exits non-zero when any sampler is
  unhealthy, so it works as a readiness probe or a gate in a script. (#1099)
- Agent: a cached snapshot is served without re-encoding it. Every request used
  to rebuild a multi-megabyte body and throw it away; 500 requests against one
  cached snapshot went from about 2 MB of RSS growth to none. (#1084)

### Added

- Recorder: `.rez` recordings, where each sampler records at its own cadence and
  carries the window its reading actually covered. That window is what lets
  `rate()` and `irate()` report uncertainty bounds instead of a bare number, so
  you can tell a real change from sampling noise. Archives are around a third
  the size of the equivalent parquet and query about twice as fast. A recording
  is also valid at every instant: it is readable while still being written,
  survives a SIGKILL or power loss having lost at most one interval, and stops
  in the same bounded time whether it ran for a minute or a day. (#1017, #1041,
  #1060, #1061, #1070)
- Recording: queries spanning two samplers of a `.rez` are answered instead of
  refused, so ratios like cycles-per-instruction across samplers work. Where the
  two cadences differ materially the query is evaluated at the slow sampler's
  own timestamps, so its values are not silently held forward across points it
  never measured. (#1080, #1082)
- Recording: `convert` turns a raw msgpack recording into parquet after the
  fact, so a long unattended capture can record at the lowest possible overhead
  and pay the conversion cost later. (#1059)
- Recording: `upgrade` brings a v1/v2 (tar) `.rez` onto the current container.
  `combine`, `filter` and `annotate` do it in passing, so older archives keep
  working without a migration step. (#1073, #1074)
- Viewer: `--tui` explores a recording or a live agent from the terminal, for
  looking at a machine over ssh without forwarding a port or opening a browser.
  (#1019)
- MCP: `extract-features` summarizes a recording as a deterministic, versioned
  JSON record, so an agent can assess a capture without reading every series.
  (#1028, #1029, #1030, #1031, #1032)
- Agent: PMU hardware counters are budgeted rather than over-subscribed.
  Excess events used to open successfully, never get scheduled and read nothing,
  with which samplers won decided by an unspecified link order that could change
  between builds — and on a hypervisor this reached past the host, leaving
  guests counting nothing while reporting themselves healthy. Counters are now
  allocated per-PMU by rank, all-or-nothing, and `rezolus status` names the
  samplers that lost as pmu-limited or pmu-starved. `reserved_pmu_counters` and
  `reserved_pmu_cpus` leave headroom for other tooling on the box. (#1093,
  #1096)
- Viewer: rate time-alignment modes (Aligned/Raw) (#1023), sampling-jitter
  visualization for simple-capture parquets (#1014), and a swatch row explaining
  what each shade means on charts with band fills (#1021).

### Fixed

- Agent: a config file that omits the `[general]` table starts with the
  documented defaults instead of exiting with "ttl couldn't be parsed: value was
  empty". (#1099)
- Agent: `cpu_perf` opens its per-CPU events as one perf event group, so its
  counters describe the same slice of time and derived ratios are meaningful.
  (#1091)
- Agent: a host with no GPU no longer ships GPU tables in every recording. It
  used to carry 448 phantom AMD members and 672 NVIDIA ones, all null. (#1081)
- Agent: groups with no live sampler declare no members (#1086), and V2 external
  metrics get their own column key (#1090).
- Recorder: a `.rez` recording that cannot start now exits non-zero. It printed
  an error and exited 0 before, so a `record && analyze` pipeline carried on and
  analyzed whatever a previous run had left at that path. A usage error also
  prints one line instead of a panic backtrace. (#1097)
- Recorder: a malformed histogram cell can no longer wedge a `.rez` recording
  (#1077), and segment size accounting is corrected so seals are not
  mistimed (#1050).
- Exporter: a histogram that cannot be downsampled is dropped rather than
  panicking, so one bad metric no longer takes the exporter down. (#1088)
- CLI: six help-text claims that contradicted the code were corrected — three
  commands said v3 `.rez` archives "error clearly" long after they worked, which
  told users a working operation was unavailable. A test now fails the build if
  a help text names a flag its command does not define, or if an example
  invocation uses one. (#1098)
- CLI: the published documentation was five weeks behind the binary, listing two
  flags that now exit non-zero and omitting `status`, `.rez` and `--tui`
  entirely. (#1100)
- Analysis: subsystems are inferred from metric names, and absences that cannot
  be known are never asserted. (#1034)
- Viewer: restored a missing `boxplot.js` symlink that had taken the deployed
  viewer down, with a CI guard against recurrence. (#1012)
- Installer: the apt repository architecture is detected instead of hardcoded to
  amd64, so arm64 installs work. (#1018)

## [5.17.0] - 2026-07-16

### Added

- Viewer: server-side display decimation with a min/max envelope and zoom
  drill-down. Charts on long recordings render fast from a median + min/max
  envelope so short-lived spikes survive decimation, and zooming refetches
  the window at finer resolution. Applies to both the server and WASM
  (browser) viewers. (#1006)

### Changed

- Recorder: parquet files are written with smaller row groups (1800 rows)
  so the viewer can drill into zoomed windows faster. (#1003)

### Fixed

- Viewer: the WASM viewer package builds again — wasm-pack was invoked with
  a conflicting `--profile` flag. The size optimizations are now applied via
  environment overrides scoped to the WASM build. (#1007)
- Viewer: embedded JS assets are now revalidated with ETags, so browsers no
  longer serve a stale mix of modules after upgrading Rezolus. Client-only
  routes also no longer trigger a spurious section reload and console error.
  (#1010)

## [5.16.2] - 2026-07-09

### Fixed

- Viewer: non-Rezolus "simple capture" parquets now render correctly in the
  browser (WASM) viewer. The per-source `source:` section and its metric
  browser appear instead of empty Rezolus built-in sections. Source
  classification is now shared between the server and WASM backends, and also
  applies to captures uploaded to the server. (#997)
- Viewer: the chart Expand link now works in simple-capture (source) sections.
  Expanding a metric chart reconstructs it from the metric catalog and opens it
  in the single-chart view instead of landing on a blank route. (#998)

## [5.16.1] - 2026-07-08

### Fixed

- Viewer: chart queries now fetch the whole recording at its native
  sampling interval instead of a decimated trailing window, so charts
  render on load and short-lived spikes are no longer averaged away
  before they reach the display. The native sampling interval is now
  exposed by the metadata endpoints (server and WASM). (#995)

## [5.16.0] - 2026-07-07

### Added

- Agent (AMD GPU): new `gpu_amd_smi` sampler collects AMD GPU
  utilization, memory, power, temperature, and clock metrics via ROCm
  SMI, with a matching viewer dashboard. NVIDIA GPU metrics now carry a
  `vendor="nvidia"` label so multi-vendor fleets can be distinguished.
  (#973)
- Agent (AMD GPU): additional `gpu_amd_pmu` sampler reads AMD GPU
  hardware performance counters directly. It has high CPU and memory
  overhead and is therefore disabled by default; enable it explicitly
  and set the desired `perf_level`. (#973)
- Agent (drive health): `drivehealth` reports per-drive temperature via
  SMART pass-through ioctls, alongside the existing health metrics.
  (#992)
- Agent: sampler health classification and a new `rezolus agent status`
  command that reports each sampler as active/disabled/failed. (#977)
- Recorder: perf-record-style command wrapping — `rezolus record` can
  launch and record around a target command, capturing metrics for the
  span of that process. (#981)
- Viewer: "Save as Report" in two-file A/B compare mode, exporting the
  current comparison as a shareable report. (#960)
- Viewer: support for arbitrary "simple capture" parquets, with
  per-source detection and a Metrics browser for exploring their
  columns. (#989)

### Fixed

- Viewer: live mode now refreshes metadata so the chart query window
  tracks the TSDB as it grows. (#974)
- BPF: samplers now emit a warning when a program fails to attach due to
  a missing kernel symbol, instead of failing silently. (#972)

### Changed

- Every subcommand's `--help` output was reworked to be self-explanatory
  and agent-usable, and the README was reorganized to emphasize use
  cases and the full feature set. (#976, #987, #983)

## [5.15.0] - 2026-06-10

### Added

- Agent: resilient BPF attach and sampler status. The BPF builder now
  attaches each program individually and tolerates per-program failures
  (load/verify failures stay fatal), so a single dead probe no longer
  takes down its sibling programs. A new `GET /samplers` endpoint
  reports each sampler as `active`/`disabled`/`failed` with per-program
  attach detail, and recordings capture this status under
  `per_source_metadata.<source>.sampler_status`. (#954)
- GPU (NVIDIA): `gpu_tensor_utilization` now breaks out per-tensor-pipe
  activity via a `pipe` label — `hmma` (FP16/BF16, and FP32 matmul that
  runs as TF32), `imma` (integer), and `dfma` (FP64) — alongside the
  existing aggregate (`pipe=any`). Collected from NVML GPM, so it
  requires Hopper+ and is reported only where the corresponding pipe is
  supported. (#946)

### Fixed

- BPF samplers that rely on in-kernel BTF (`cpu_usage`, `cpu_migrations`,
  `cpu_perf`, `scheduler_runqueue`, `syscall_counts`) now work on kernels
  built without `/sys/kernel/btf/vmlinux` (e.g. NVIDIA Tegra/L4T). Each
  `tp_btf` hook gains a `raw_tp` twin selected at runtime via
  `kernel_has_btf()`, and `syscall_counts` uses `bpf_get_current_task()`
  instead of `bpf_get_current_task_btf()`. CO-RE still uses the external
  BTF file (`btf_path`). Stock BTF kernels are unaffected. (#948)
- BPF sampler correctness fixes from a full review against
  `docs/principles.md`: histogram bucketing used 32-bit shifts,
  mis-bucketing values ≥ 2³¹ (long-tail latencies ≥ ~2.15 s were
  misreported); blockio latency tracking silently dropped all requests
  on kernels < 5.11 due to a tracepoint argument layout difference;
  scheduler/runqueue could charge runqueue-wait and off-cpu time to the
  wrong cgroup; a full ringbuf no longer permanently suppresses a
  cgroup's name; `tcp_retransmit` now counts segments instead of calls
  (it undercounted with TSO/GSO); plus smaller metadata, histogram, and
  defensive-check fixes. (#956)

## [5.14.0] - 2026-06-03

### Added

- Viewer: Notebook / Selection / Report rework — Markdown notes,
  preamble, and editable titles; report-mode load with column-trim;
  SelectionView mirrors live compare mode. (#908 #909 #919 #931)
- Viewer: event annotations — add from chart tooltips, plus one-off
  event annotations baked into recordings. (#914 #929)
- Viewer: `<rezolus-chart>` embed component for charts with exact
  viewer parity. (#915)
- Dashboard: histogram rate|mean card pair and additional vLLM
  metrics. (#918 #938)
- WASM viewer: Save as Report works offline; restored Load Parquet
  upload affordance. (#923 #924)
- Parquet: combined A/B tarball artifact. (#912)

### Changed

- Adopt `metriken-query` 0.11 streaming `ParquetReader`. (#943)
- Refresh cargo dependencies. (#930)
- Viewer: refactor JS into domain subdirectories, trim redundant
  JS/Rust comments, and a Lit chart spike with CSS tokens /
  `charts.css` extraction. (#913 #932 #933)
- Trim parquet codecs to zstd-only and drop brotli. (#907)
- CI: drop release-profile builds from PR CI; generate A/B smoke
  fixtures on demand instead of checking them in. (#916 #917)

### Fixed

- Viewer: compare-mode bridge KPIs render both arms in section +
  Notebook. (#910)
- Viewer: narrow-screen fixes — topnav cleanup, and chart title-row +
  spectrum controls. (#925 #926)
- Viewer: add missing vllm-prefill / vllm-decode template symlinks.
  (#928)
- CI: locate the viewer tarball regardless of download nesting. (#905)

## [5.13.0] - 2026-05-10

### Added

- BPF: `blockio_requests` sampler now also reports per-op error counts
  (with a coarse class derived from `blk_status_t` — io / timeout /
  nospc / target / protection / unsupported / other) and requeue
  counts, exposed as `blockio_errors` and `blockio_requeues`. The new
  counters are folded into the existing sampler so the
  `block_rq_complete` hot path stays single-attach. (#873)
- Dashboard: new "Exceptions" section consolidating cross-subsystem
  fault signals — network drops & transmit faults, TCP retransmits,
  AWS ENA allowance hits, CFS bandwidth throttling, and the new block
  IO errors / requeues. (#873)
- Viewer (static site): `?capture=alias=URL` now accepts absolute
  http(s) URLs in addition to bundled-demo paths, with comma-separated
  pairs routing straight to A/B compare mode. Landing page split into
  Demos / Explore sections with a "Load from URL" textarea. (#886)
- Viewer (server): opt-in URL-fetch proxy via `--proxy-allow
  <HOST_PATTERN>` (repeatable, shell-style with `*` matching a single
  DNS label) plus a `--proxy-allow-any` escape hatch. Adds
  `POST /api/v1/load_url` so the browser can hand off remote parquet
  captures the server fetches and ingests on its behalf; the landing
  page greys out URL loading when no allowlist is configured and
  prints a warning at startup in any-mode. (#888)
- Viewer: tri-state `urlLoading` (`disabled` / `proxy` / `direct`)
  exposed via `/api/v1/mode` so the static-site and binary frontends
  surface accurate hints about how URL fetches will be performed.
  (#888)
- CI: release builds publish a self-contained
  `rezolus-viewer-vX.Y.Z.tar.gz` bundle (WASM + frontend assets, demo
  parquets excluded, symlinks dereferenced) alongside the deb/rpm
  packages. (#885)
- Tests: end-to-end `tests/viewer_smoke.sh` exercising `rezolus view`
  in upload-only, file, A/B, and proxy modes against checked-in demo
  parquets, plus a companion `viewer-smoke` skill for triage. (#893)
- Docs: `docs/principles.md` capturing the design rules Rezolus
  commits to for BPF samplers (always-on production use, in-kernel
  aggregation read via mmap, H2 histograms, etc.) and the operational
  checklist for reviewing or writing a sampler. (#887)

### Changed

- Viewer: split the 2.6k-line `src/viewer/mod.rs` into focused
  submodules (`state.rs`, `metadata.rs`, `routes.rs`, `actions.rs`).
  No behavior change. (#892)
- Viewer: multi-line chart palette swapped to d3 `schemeCategory10` /
  `schemeCategory20` for stronger discriminability on dark
  backgrounds; muted brown / gray pairs dropped from the cgroup color
  rotation. Per-chart description text now renders as a sibling block
  above the chart card. (#873)
- Bumped direct deps `arrow` / `parquet` 58.1.0 → 58.2.0 and `tokio`
  1.52.1 → 1.52.2; refreshed `Cargo.lock` for in-range bumps across
  `tower-http`, `wasm-bindgen`, `web-sys`, `webpki-root-certs`, the
  `arrow-*` transitive set, and others. Trimmed unused features
  (tokio's `full` → eight specific features, dropped axum's `http2`
  feature and the standalone `h2` direct dep), shrinking the
  transitive crate count. (#891)
- Viewer (server): enable reqwest's `rustls` feature so
  `/api/v1/load_url` can fetch HTTPS URLs. (#888)

### Fixed

- Viewer: cgroup selector columns now truncate long names with
  ellipsis instead of widening past the flex split. (#873)

## [5.12.1] - 2026-05-10

### Fixed

- Viewer: align compare-mode spectrum fetches with a shared step so the
  diff path on quantile heatmaps actually renders, instead of falling
  back to the baseline percentile scatter when the two captures have
  different durations. (#881)
- Viewer: pinned histogram (percentile-scatter) charts in the Selection
  section now wrap their stored query through `buildEffectiveQuery`,
  fixing the empty-card regression where the raw metric name was being
  fetched without the `histogram_quantiles(...)` wrapping. (#882)
- Viewer: persisted selection + notes now actually survive a page
  refresh — `setStorageScope` was wiping the just-bound file-scoped
  localStorage key on every load. (#882)
- Viewer: selection cards now show "Section: Group: Title" so pinned
  charts carry the same context the dashboard headers provide; spectrum
  controls use the narrow layout when rendered inside a selection card
  so they don't crowd the legend. (#882)
- CI: Homebrew formula bump on release no longer fails on permissions.
  (#880)

## [5.12.0] - 2026-05-09

### Added

- Viewer A/B compare mode for two parquet captures, with shared cursor/zoom,
  diff heatmaps, and a compact top-nav compare badge. (#820 #821 #822 #823
  #827 #828 #832)
- Quantile heatmap chart for histogram metrics, with Full/Tail toggles and a
  vertical color legend. Available in compare (A/B) mode with a unified scale
  and diff variant. (#868 #870 #872)
- Service templates for inference-library (vllm + sglang) and
  sglang-router/prefill/decode. Service templates are now embedded in the
  release binary. (#829 #836 #850)
- Per-CPU runqueue wait and context switch metrics in the dashboard. (#875)
- Site landing-page demos: grouped + polished layout and an inference A/B
  example. (#824 #830 #831)
- Viewer URL params honor `capture=alias=path`, scaling to N captures, with a
  matching positional CLI. (#827 #832)
- Recorder auto-labels `source=rezolus` when probing a Msgpack endpoint, so
  `--metadata source=rezolus` is no longer required for local agents. (#878)
- Parquet `annotate` gains `--node`, `--source`, and systeminfo JSON
  annotation; `--source` rename now updates matching `per_source_metadata`
  keys. (#840 #841 #853)
- Viewer: chart controls moved to top-right with icon-only buttons, and
  unavailable charts listed at the bottom of regular sections. (#859 #869)
- Viewer WASM is built during the GitHub Pages deploy. (#863)

### Changed

- Viewer: lazy section generation in two phases — split sections metadata
  from payloads and defer payload construction until a section is rendered.
  Reduces initial chart load memory and time. (#835 #848 #851)
- Viewer: observable `ChartsState` with zoom subscriptions; percentile pins
  stay local per chart. (#825 #828)
- Viewer: rename `histogram_percentiles` → `histogram_quantiles` and drop the
  `percentile` label. (#856)
- Dashboard: suppress per-device charts on single-GPU and single-CPU
  recordings. (#864)
- Bumped `metriken-query` 0.9.5 → 0.10.2 — 0.9.6 tightens load-path heap
  allocations (60–90% reduction on demo parquets, with a corresponding drop
  in the WASM viewer's memory footprint), and 0.10.x ships the streaming
  PromQL engine. Also bumped `histogram` and `wasm-bindgen`, and refreshed
  the rest of the cargo dependencies. (#839 #858)
- Marked the `rezolus` crate as unpublishable; prepared the `systeminfo`
  crate for publishing. (#771 #871)

### Fixed

- Viewer: preserve deferred per-cgroup charts when section payload filtering
  runs before the cgroup selector populates them. (#874)
- Viewer: missing histograms for service metrics. (#862)
- Viewer: compare-mode bug bash — legends, zoom, layout, default route — and
  follow-ups including diff-heatmap polish, narrow-screen time range bar, and
  pinning the node filter to both captures. (#821 #822 #823 #827 #852 #854)
- Viewer: redirect stale `#/service/...` hashes to the default route, and
  break the redirect loop when the default route itself is missing.
  (#842 #843)
- Viewer: drive template + category membership from the parquet source,
  refresh experiment charts when granularity changes, and fix WASM template
  parsing for inference-library. (#833 #838 #846)
- Viewer: multi-node selector tappable on mobile. (#865)
- WASM: rebuild plus a CI gate against bad externref-table layout. (#847)
- Parquet: flatten existing source arrays when combining, and expand array
  sources into `per_source_metadata`. (#845 #849)
- Installer: run as root and create the `rezolus` user on RPM systems. (#844)

## [5.11.0] - 2026-04-21

### Added

- Dashboard: subgroups and full-width plots. (#815)
- Viewer: preserve step override across save/load of selection. (#817)

### Fixed

- Agent: emit histograms in snapshots after metriken 0.2 core bump.
  Recordings made since 5.10.0 were missing all histogram columns. (#818)
- Viewer: hide subgroup header when all charts are empty. (#816)

## [5.10.0] - 2026-04-19

### Added

- Parquet subcommands: `metadata` to inspect files (#776), `annotate` to embed
  service extension KPIs (#767), `combine` to merge multi-source recordings
  (#777), and `filter` to reduce files to a needed subset of columns
  (#779 #781).
- Recorder support for multiple endpoints in a single recording. (#793)
- Multi-node viewer with combine/process monitoring modes and UX improvements.
  (#785 #795)
- WASM viewer crate imported from `rezolus-webview` for the browser-only
  static site viewer. (#800)
- Docker support with agent container and standalone `rezolus-capture` script.
  (#782 #783 #797)
- Service extension framework with runtime-loaded templates for SGLang,
  valkey, vllm, and cachecannon. Multiple service dashboard sections can be
  rendered per recording. (#774 #786 #788 #789 #794 #799)
- GPU dashboard improvements including PCIe bandwidth utilization. (#812)
- Viewer: granularity (step) selector to override query step (#773), splash
  screen and dashboard labels (#809), styled endpoints and script
  consolidation (#808), unit selector (#802), stable cgroup colors with
  selector swatches (#798).
- Support for multiple service endpoints and process monitoring modes. (#785)

### Changed

- Refactored agent to use metriken group types instead of local
  implementations. (#796)
- Unified dashboard JSON via a shared `dashboard` crate. (#806)
- Extracted shared Group component and helpers into `viewer_core.js`. (#804)
- Bumped metriken to 0.9.2 for GaugeGroup sentinel fix. (#811)
- Bumped metriken to crates.io and arrow/parquet to 58. (#803)

### Fixed

- Viewer: topology and sysinfo layout on narrow screens. (#810)
- Viewer: cgroup charts survive granularity change. (#801)
- Viewer: expand button URLs for site hash-based routing. (#791)
- Viewer: stable cgroup colors, swatches in selector, clear ghost legends.
  (#798)
- Parquet `filter` retains histogram columns. (#781)
- Selection/report localStorage scoped by file content fingerprint. (#790)
- Symlinked templates, WASM rebuild, and pre-commit hook for viewer assets.
  (#805)
- Inside `dataZoom` removed so charts no longer capture scroll events. (#792)

## [5.9.1] - 2026-04-12

### Fixed

- CI: install gnupg2 and pinentry for RPM signing in containers.

## [5.9.0] - 2026-04-10

### Added

- Light theme with automatic dark/light toggle. (#762)
- GPU Activity section showing GPM metrics. (#760)
- Viewer landing page with drag-and-drop file upload and live agent connect. (#753)
- Auto-generate dashboard JSON from Rust definitions. (#751)
- Interactive WASM viewer with demo on project site. (#739 #740)
- Save-as modal, toast notifications, and report metadata in viewer. (#738)
- Recorder `--metadata key=value` option for parquet metadata. (#737)
- Recorder support for recording from Prometheus endpoints. (#736)
- Selection section for curated chart collections in viewer. (#735)
- Interactive CPU topology diagram in viewer System Info. (#731)
- Serve and fetch systeminfo from agent. (#730)
- CPU topology, NIC summary, and NUMA locality in systeminfo. (#726)
- Embed system hardware summary in parquet metadata. (#724)
- GPG signing for RPM packages and release checksums. (#721)
- Integration tests for BPF samplers. (#720)
- Unit tests for metric group types. (#719)
- Project site. (#712)

### Changed

- Refactor metric types from style-based to semantic type system. (#766)
- Gate dump-dashboards behind xtask-commands feature flag. (#764)
- Replace ringlog with tracing ecosystem. (#715)
- Replace duplicated viewer lib files with symlinks to src/viewer/assets/lib. (#746)
- Viewer improvements: per-chart range clamping with OOB band (#741), time range
  bar UX (#733), Y-axis rescaling, no-data collapse, metadata, cgroup selector
  fix (#728), two-column layout for cgroups (#725), chart navigation and layout
  (#729), mobile-responsive layout and cgroup paired charts, API responses and
  topology rendering (#732), UI layout and descriptions (#713).

### Fixed

- Viewer: cgroup fixes, legend layout overhaul, and chart cleanup. (#765)
- Viewer: theme toggle placement and icon polish. (#763)
- Viewer: narrow-screen legend for heatmap charts and colon title. (#759)
- Viewer: hide chart buttons and add scroll gutter on touch devices. (#756)
- Viewer: responsive layout for narrow viewports. (#755)
- Replace out-of-tree import with local symlink in site. (#750)
- Pair cgroup charts by title instead of array index in viewer.
- Reduce memory footprint for per-task CPU usage metrics. (#718)
- Serve packed counter values directly from BPF mmap. (#722)
- CI: skip release/pages/tag workflows on forks (#744), dereference symlinks
  for GitHub Pages (#748), move GPG key check to shell guard (#749).
- Use tarball URL for Homebrew formula updates. (#723)

## [5.8.2] - 2026-03-19

### Fixed

- Use `bpf_ringbuf_reserve`/`submit` instead of stack allocation with
  `bpf_ringbuf_output` across all BPF programs. Fixes BPF stack overflow
  on newer kernels where combined stack size exceeded the 512-byte limit. (#710)

## [5.8.1] - 2026-03-16

### Fixed

- Remove unused BPF function requiring clang 15+. (#708)

## [5.8.0] - 2026-03-16

### Added

- Live mode for the viewer. (#704)

### Changed

- Use the __parent field to travel the cgroup tree. (#705)

## [5.7.0] - 2026-03-10

### Added

- Ensure tooltip background is present so that its text remains legible. (#697)

### Fixed

- Bump metriken-query to 0.2.0 which fixes histogram_quantile() semantics. (#699)
- Disable "Reset Zoom" button when already zoomed out. (#696)
- Fix charts shifting on hover.

## [5.6.0] - 2026-02-26

### Added

- GPU GPM metrics for Hopper+ GPUs. (#689)
- Socket group and socket mode configuration for external metrics socket. (#687)
- Network ethtool sampler for ENA allowance counters. (#683)
- Unix domain socket external metrics ingestion. (#677)
- SparseCounterGroup for high-cardinality metrics. (#676)
- Per-task CPU usage metrics. (#675)
- GPU metrics dashboard section in viewer. (#673)
- CUPTI PM sampling for GPU metrics. (#671)

### Changed

- Viewer uses metriken-query crate for TSDB and PromQL. (#678)
- Viewer style improvements. (#668 #674)

## [5.5.0] - 2026-01-23

### Added

- Memory section and network errors added to the viewer. (#637)
- Use stability analysis to improve anomaly detection in mcp server. (#639)
- Macos GPU sampler. (#642)
- Hindsight HTTP endpoint for snapshotting. (#652)
- Perf counters for branch prediction and DTLB. (#655)
- Improved support for CPU L3 sampler. (#664)


## [5.4.0] - 2025-09-30

### Fixed

- Fixes CPU IPNS, Frequency, and complex user queries in the viewer. (#629)

### Added

- Homebrew and Debian Trixie packaging jobs (#595 #612)
- Installation script and documentation (#613)
- MCP server for LLM guided analysis of recordings. (#614 #617 #618 #622)
- Support for external BTF. (#620)

## [5.3.1] - 2025-08-21

### Fixed

- Fixed RPM packaging to enable publishing to GCP Artifact Registry. (#609)

## [5.3.0] - 2025-08-20

### Added

- Improved cgroup exploration and a query explorer for Rezolus Viewer. (#604)

## [5.2.3] - 2025-08-04

### Fixes

- Fixes logging from libbpf so it is correctly directed to the debug log. (#597)

## [5.2.2] - 2025-07-28

### Fixes

- Fixes cpu usage sampler reporting incorrect values on Ubuntu 24 (noble)
  when installed from our deb packages, or when built on systems with clang-18.
  (#585)

## [5.2.1] - 2025-07-02

### Fixes

- Fixes scheduler runqueue sampler failing the BPF verifier on some systems
  since 5.2.0 (#576)

## [5.2.0] - 2025-07-01

### Added

- Adds per-cgroup context switch, runqueue wait, and off-cpu time. Adds runqueue
  waiting time on a per-CPU basis. (#568)

### Fixes

- Fixes CPU usage accounting bug when PIDs are re-used. (#571)

## [5.1.0] - 2025-06-24

### Changed

- Replaced `network_interfaces` sampler with a BPF based sampler. Results in
  changes to some network metrics. Improves sampling latency. (#565)

### Added

- Snapshot caching with TTL added to the agent. (#553)
- Rezolus viewer has more charts. (#554 #561)
- Realtime scheduling for the agent to improve sampling latency. (#559)
- Virtualization aware optimization for perf counter collection. (#548)
- Additional cgroup charts in Rezolus viewer. (#564)

### Fixed

- Softirq time added to system time when running in idle task context. (#556)

## [5.0.1] - 2025-06-13

### Fixed

- Rezolus Viewer served a 404 instead of using embedded index html. (#550)

## [5.0.0] - 2025-06-11

### Changed

- Many metrics have been renamed to use labels to track different categories
  instead of encoding that in the metric name.
- Removed any system-wide total metrics when summing across some metric would
  give the same result.
- BlockIO latency and size distributions split by operation. (#380 #381)
- CPU performance (instructions, cycles) tracking changed to allow using the
  same perf counters for tracking these per-cgroup. May result in slight skew
  since these are no-longer a grouped read. (#383)
- Removed TCP connection state sampler due to high CPU usage. (#456)
- Prometheus exposition moved out into a separate service. (#470)

### Added

- Recorder extended with additional options. (#387 #389)
- Hindsight recorder for always-on ringbuffer recording. (#409 #436 )
- Per-cgroup syscalls. (#419)
- Per-cgroup cpu usage. (#420 #425)
- SoftIRQ time tracked by IRQ kind. (#462)
- Sampler for TLB flush events. (#467)
- Softnet sampler for understanding kernel packet processing. (#480)
- Additional syscall groups. (#482 #503)
- CPU CFS throttling metrics for cgroups. (#488)
- CPU L3 Cache Hit/Access (AMD Zen only). (#487)
- CPU Migrations. (#491)
- Rezolus Viewer for opening parquet files. (#530)
- JSON endpoint for Rezolus Agent. (#532)
- BPF program stats. (#533)
- Per-sampler latency logging. (#535)

### Fixed

- Set open file limit for agent sufficiently high for large systems. (#511)
- Changed recorder missed tick behavior from burst to skip. (#513)

## [4.1.2] - 2024-11-25

### Fixed

- Fixed VM size for RPM packaging. (#376)
- Various dependencies updated.

## [4.1.1] - 2024-10-24

### Fixed

- Fixed packaging workflow so DEB and RPM artifacts are published. (#365)

## [4.1.0] - 2024-10-23

### Added

- `rezolus-recorder` which can connect to a running Rezolus instance and record
  metrics into a parquet file. (#356)

### Fixed

- Configured listen address was ignored and a default was used. (#362)

## [4.0.0] - 2024-09-27

### Changed

- All samplers are now async and run on-demand when a metrics endpoint is hit.
  Percentiles must now be calculated from the free-running histograms. (#334)
- BPF is now non-optional on Linux. (#336)
- Makes HTTP compression dependent on client accept headers, removes the need
  for separate configuration of compression. (#337)
- Removes histograms for counter and gauge metrics. (#338)
- Histogram grouping power reduced from 7 (0.781% error) to 3 (12.5% error).
  This reduces the memory footprint for each histogram. (#339)

### Added

- Syscall samplers now track yield syscall. (#310)
- TCP active open (connect) latency now tracked. (#342)

## [3.18.1] - 2024-08-09

### Changed

- Ubuntu Bionic dropped from packaging job. (#306)

## [3.18.0] - 2024-08-09

### Fixed

- CPU per core cycle and instruction counters were incorrect. The system totals
  reflected the appropriate value. (#304)

### Added

- Allow setting the metric snapshot interval to better address cases where
  metrics are not scraped on a per-second basis. (#286)
- Network carrier change metric. (#290)

### Changed

- Explicitly use relaxed atomics in BPF samplers. (#276)
- Split syscall sampler into syscall_latency and syscall_counts to allow more
  fine-grained configuration and allow for reduced overhead. (#298)
- Split block_io latency sampler into block_io_latency and block_io_requests to
  allow more fine-grained configuration and allow for reduced overhead. (#299)

## [3.17.0] - 2024-06-27

### Fixed

- Fixes sampler configuration inheritance for partially defined sampler config
  sections (#273)
- Linux BPF CPU usage sampler had idle time metric counting backwards (#281)

### Added

- Fallback for linux network traffic sampler to get metrics from sysfs when BPF
  is not enabled or fails to initialize (#274)
- JSON stats endpoints (#277)

## [3.16.0] - 2024-05-14

### Fixed

- Listen address could not be changed (#264)

### Added

- CPU busy time metric for non-Prometheus endpoints (#256)

## [3.15.0] - 2024-05-09

### Fixed

- CPU usage sampler could not be disabled (#259)
- Example config out-of-date (#260)

### Added

- Example Grafana/Prometheus dashboard (#239)
- Off-CPU time added to the scheduler runqueue sampler (#240)
- Filesystem sampler added and tracks the number of open file descriptors (#242)
- Log level can now be set in the config (#246)
- Network interface statistics for tx/rx errors (drop, crc, ...) (#247)
- BPF can be enabled/disabled per-sampler or globally. (#258)

## [3.14.2] - 2024-04-18

### Fixed

- CPU usage for soft and hard irq was incorrectly reported. (#236)

## [3.14.1] - 2024-04-16

### Fixed

- CPU usage reporting via BPF would report CPU as always idle on some systems.
  (#233)

## [3.14.0] - 2024-04-03

### Changed

- metriken crates updated which changes the msgpack output. (#224)

## Fixed

- Dependency updates to address RUSTSEC-2024-0332.

## [3.13.0] - 2024-04-01

### Changed

- Memory sampler was reporting memory usage stats in KiB, but with bytes for the
  unit metadata. This change corrects the sampler to report memory usage in
  bytes. This fix is disruptive as it will cause the memory stats to change.
  (#222)

## [3.12.0] - 2024-03-28

### Added

- MacOS cpu usage sampling. (#203)
- Metric unit annotations are added and exposed as metadata.
- Logs version number on startup. (#213)

### Fixed

- Incorrect summary stats (percentiles) were reported in version 3.10.2, 3.10.3,
  and 3.11.0. (#216)

## [3.11.0] - 2024-03-25

### Changed

- Refactored the scheduler and syscall BPF samplers to reduce overheads. (#193
  #195)

### Added

- BlockIO thoughput and operation metrics using BPF. (#198)
- Network throughput and packet metrics using BPF. (#200)

### Fixed

- Online CPU detection for CPU usage sampler needed a trimmed string. (#194)

## [3.10.3] - 2024-03-20

### Fixed

- Fixes an incorrect calculation of the number of online CPUs in the BPF-based
  CPU usage sampler.

## [3.10.2] - 2024-03-20

### Fixed

- Fixes a panic in the CPU perf event sampler due to a divide-by-zero. This
  occurs when there are no active perf event groups. (#185)

## [3.10.1] - 2024-03-20

### Fixed

- Fixes per-CPU idle time accounting in the BPF-based sampler. Starting in
  release 3.9.0 these metrics incorrectly report no idle time. (#181)

## [3.10.0] - 2024-03-19

### Added

- Additional system information fields including kernel version, CPU frequency
  details, network queues, and IRQ affinity. (#100)

### Fixed

- Fixes a panic on some systems when perf counter initialization has failed.
  This bug was introduced in 3.9.0. (#175)
- Fixes CPU idle time accounting in the BPF-based sampler. In 3.9.0 the sampler
  incorrectly reports no idle time. (#176)

## [3.9.0] - 2024-03-15

### Added

- CPU usage metrics are now collected via BPF when available. (#165)
- Perf event sampler can now initialize when only some counters are available.
  (#168)

## [3.8.0] - 2024-03-04

### Added

- Allows Rezolus to run on MacOS though sampler support is limited.
- Provides msgpack exposition format as a more efficient exposition format.

### Fixed

- Updates of various direct dependencies.

## [3.7.0] - 2023-12-21

### Added

- Optional compression for HTTP exposition. (#128)
- Additional GPU metrics for utilization and energy consumption. (#138)

### Fixed

- Duplicate metric name in Rezolus sampler. (#134)

## [3.6.1] - 2023-11-30

### Fixed

- Fixed incorrect type annotation for CPU metrics (frequency, ipkc, ipus). (#98)
- Fixed under-reported TCP retransmits. (#121)
- Fixed TCP segment metrics. (#123)

## [3.6.0] - 2023-10-26

### Added

- Allow configuration of individual samplers in the config file. This allows
  each sampler to be individually enabled/disabled and have its collection
  intervals adjusted.
- TCP connection state sampler which tracks the number of tcp connections in
  each state.
- Rezolus sampler which monitors resource utilization of Rezolus itself.
- Optional exposition of histogram buckets on the Prometheus/OpenTelemetry
  endpoint.
- Track latencies for each group of syscalls to help understand the breakdown of
  total syscall latency.

### Fixed

- Corrected a length check of the mmap'd histogram regions. This fix enables the
  fast path for reading histogram data into userspace.

## [3.5.0] - 2023-10-16

### Changed

- Updated `metriken` and replaced heatmaps with histograms. This reduces runtime
  resource utilization.

## [3.4.0] - 2023-10-10

### Changed

- Moved to fetching multiple percentiles at once to reduce overhead.
- Refactor of the hardware info sampler into a separate crate to allow reuse and
  make improvements to that sampler.

### Fixed

- Update `warp` to address RUSTSEC-2023-0065.

## [3.3.3] - 2023-08-08

### Added

- Packaging support for `aarch64`

### Fixed

- Updated dependencies to pull-in fixes and improvements.

## [3.3.2] - 2023-08-08

### Fixed

- Fixed hardware info and cpu samplers on platforms which do not expose either
  die or node information in the topology, which may happen on ARM.
- Fixed BPF program generation to restore compatibility with clang 11.

## [3.3.1] - 2023-08-07

### Fixed

- Fixed path inconsistency in Debian packaging.

## [3.3.0] - 2023-08-02

### Added

- Added BTF type definitions for aarch64 target architecture.

### Fixed

- Update dependencies to reduce overhead and pull-in bugfixes.
- Documentation improvements.

## [3.2.0] - 2023-07-26

### Added

- Added a TCP packet latency sampler to measure the latency from packet being
  received to being processed by the userspace application.
- Added per-device metrics for GPU sampler.

## [3.1.0] - 2023-07-26

### Added

- Added per-CPU metrics for usage, frequency, and perf counters.
- Added BPF to the set of default features.

## [3.0.0] - 2023-07-25

### Changed

- Rewritten implementation of Rezolus using libbpf-rs and perf-event2 to provide
  a more modern approach to BPF and Perf Event instrumentation. 

[unreleased]: https://github.com/iopsystems/rezolus/compare/v5.33.1...HEAD
[5.33.2]: https://github.com/iopsystems/rezolus/compare/v5.33.1...v5.33.2
[5.33.1]: https://github.com/iopsystems/rezolus/compare/v5.33.0...v5.33.1
[5.33.0]: https://github.com/iopsystems/rezolus/compare/v5.32.0...v5.33.0
[5.32.0]: https://github.com/iopsystems/rezolus/compare/v5.31.0...v5.32.0
[5.31.0]: https://github.com/iopsystems/rezolus/compare/v5.30.0...v5.31.0
[5.30.0]: https://github.com/iopsystems/rezolus/compare/v5.29.2...v5.30.0
[5.29.2]: https://github.com/iopsystems/rezolus/compare/v5.29.1...v5.29.2
[5.29.1]: https://github.com/iopsystems/rezolus/compare/v5.29.0...v5.29.1
[5.29.0]: https://github.com/iopsystems/rezolus/compare/v5.28.0...v5.29.0
[5.28.0]: https://github.com/iopsystems/rezolus/compare/v5.27.0...v5.28.0
[5.27.0]: https://github.com/iopsystems/rezolus/compare/v5.26.0...v5.27.0
[5.26.0]: https://github.com/iopsystems/rezolus/compare/v5.25.1...v5.26.0
[5.25.1]: https://github.com/iopsystems/rezolus/compare/v5.25.0...v5.25.1
[5.25.0]: https://github.com/iopsystems/rezolus/compare/v5.24.0...v5.25.0
[5.24.0]: https://github.com/iopsystems/rezolus/compare/v5.23.1...v5.24.0
[5.23.1]: https://github.com/iopsystems/rezolus/compare/v5.22.1...v5.23.1
[5.22.1]: https://github.com/iopsystems/rezolus/compare/v5.22.0...v5.22.1
[5.22.0]: https://github.com/iopsystems/rezolus/compare/v5.21.0...v5.22.0
[5.21.0]: https://github.com/iopsystems/rezolus/compare/v5.20.0...v5.21.0
[5.20.0]: https://github.com/iopsystems/rezolus/compare/v5.19.1...v5.20.0
[5.19.1]: https://github.com/iopsystems/rezolus/compare/v5.19.0...v5.19.1
[5.19.0]: https://github.com/iopsystems/rezolus/compare/v5.18.0...v5.19.0
[5.18.0]: https://github.com/iopsystems/rezolus/compare/v5.17.0...v5.18.0
[5.17.0]: https://github.com/iopsystems/rezolus/compare/v5.16.2...v5.17.0
[5.16.2]: https://github.com/iopsystems/rezolus/compare/v5.16.1...v5.16.2
[5.16.1]: https://github.com/iopsystems/rezolus/compare/v5.16.0...v5.16.1
[5.16.0]: https://github.com/iopsystems/rezolus/compare/v5.15.0...v5.16.0
[5.15.0]: https://github.com/iopsystems/rezolus/compare/v5.14.0...v5.15.0
[5.14.0]: https://github.com/iopsystems/rezolus/compare/v5.13.0...v5.14.0
[5.13.0]: https://github.com/iopsystems/rezolus/compare/v5.12.1...v5.13.0
[5.12.1]: https://github.com/iopsystems/rezolus/compare/v5.12.0...v5.12.1
[5.12.0]: https://github.com/iopsystems/rezolus/compare/v5.11.0...v5.12.0
[5.11.0]: https://github.com/iopsystems/rezolus/compare/v5.10.0...v5.11.0
[5.10.0]: https://github.com/iopsystems/rezolus/compare/v5.9.1...v5.10.0
[5.9.1]: https://github.com/iopsystems/rezolus/compare/v5.9.0...v5.9.1
[5.9.0]: https://github.com/iopsystems/rezolus/compare/v5.8.2...v5.9.0
[5.8.2]: https://github.com/iopsystems/rezolus/compare/v5.8.1...v5.8.2
[5.8.1]: https://github.com/iopsystems/rezolus/compare/v5.8.0...v5.8.1
[5.8.0]: https://github.com/iopsystems/rezolus/compare/v5.7.0...v5.8.0
[5.7.0]: https://github.com/iopsystems/rezolus/compare/v5.6.0...v5.7.0
[5.6.0]: https://github.com/iopsystems/rezolus/compare/v5.5.0...v5.6.0
[5.5.0]: https://github.com/iopsystems/rezolus/compare/v5.4.0...v5.5.0
[5.4.0]: https://github.com/iopsystems/rezolus/compare/v5.3.1...v5.4.0
[5.3.1]: https://github.com/iopsystems/rezolus/compare/v5.3.0...v5.3.1
[5.3.0]: https://github.com/iopsystems/rezolus/compare/v5.2.3...v5.3.0
[5.2.3]: https://github.com/iopsystems/rezolus/compare/v5.2.2...v5.2.3
[5.2.2]: https://github.com/iopsystems/rezolus/compare/v5.2.1...v5.2.2
[5.2.1]: https://github.com/iopsystems/rezolus/compare/v5.2.0...v5.2.1
[5.2.0]: https://github.com/iopsystems/rezolus/compare/v5.1.0...v5.2.0
[5.1.0]: https://github.com/iopsystems/rezolus/compare/v5.0.1...v5.1.0
[5.0.1]: https://github.com/iopsystems/rezolus/compare/v5.0.0...v5.0.1
[5.0.0]: https://github.com/iopsystems/rezolus/compare/v4.1.2...v5.0.0
[4.1.2]: https://github.com/iopsystems/rezolus/compare/v4.1.1...v4.1.2
[4.1.1]: https://github.com/iopsystems/rezolus/compare/v4.1.0...v4.1.1
[4.1.0]: https://github.com/iopsystems/rezolus/compare/v4.0.0...v4.1.0
[4.0.0]: https://github.com/iopsystems/rezolus/compare/v3.18.1...v4.0.0
[3.18.1]: https://github.com/iopsystems/rezolus/compare/v3.18.0...v3.18.1
[3.18.0]: https://github.com/iopsystems/rezolus/compare/v3.17.0...v3.18.0
[3.17.0]: https://github.com/iopsystems/rezolus/compare/v3.16.0...v3.17.0
[3.16.0]: https://github.com/iopsystems/rezolus/compare/v3.15.0...v3.16.0
[3.15.0]: https://github.com/iopsystems/rezolus/compare/v3.14.2...v3.15.0
[3.14.2]: https://github.com/iopsystems/rezolus/compare/v3.14.1...v3.14.2
[3.14.1]: https://github.com/iopsystems/rezolus/compare/v3.14.0...v3.14.1
[3.14.0]: https://github.com/iopsystems/rezolus/compare/v3.13.0...v3.14.0
[3.13.0]: https://github.com/iopsystems/rezolus/compare/v3.12.0...v3.13.0
[3.12.0]: https://github.com/iopsystems/rezolus/compare/v3.11.0...v3.12.0
[3.11.0]: https://github.com/iopsystems/rezolus/compare/v3.10.3...v3.11.0
[3.10.3]: https://github.com/iopsystems/rezolus/compare/v3.10.2...v3.10.3
[3.10.2]: https://github.com/iopsystems/rezolus/compare/v3.10.1...v3.10.2
[3.10.1]: https://github.com/iopsystems/rezolus/compare/v3.10.0...v3.10.1
[3.10.0]: https://github.com/iopsystems/rezolus/compare/v3.9.0...v3.10.0
[3.9.0]: https://github.com/iopsystems/rezolus/compare/v3.8.0...v3.9.0
[3.8.0]: https://github.com/iopsystems/rezolus/compare/v3.7.0...v3.8.0
[3.7.0]: https://github.com/iopsystems/rezolus/compare/v3.6.1...v3.7.0
[3.6.1]: https://github.com/iopsystems/rezolus/compare/v3.6.0...v3.6.1
[3.6.0]: https://github.com/iopsystems/rezolus/compare/v3.5.0...v3.6.0
[3.5.0]: https://github.com/iopsystems/rezolus/compare/v3.4.0...v3.5.0
[3.4.0]: https://github.com/iopsystems/rezolus/compare/v3.3.3...v3.4.0
[3.3.3]: https://github.com/iopsystems/rezolus/compare/v3.3.2...v3.3.3
[3.3.2]: https://github.com/iopsystems/rezolus/compare/v3.3.1...v3.3.2
[3.3.1]: https://github.com/iopsystems/rezolus/compare/v3.3.0...v3.3.1
[3.3.0]: https://github.com/iopsystems/rezolus/compare/v3.2.0...v3.3.0
[3.2.0]: https://github.com/iopsystems/rezolus/compare/v3.1.0...v3.2.0
[3.1.0]: https://github.com/iopsystems/rezolus/compare/v3.0.0...v3.1.0
[3.0.0]: https://github.com/iopsystems/rezolus/releases/tag/v3.0.0
