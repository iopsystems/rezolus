# Archives written by a released rezolus

`tests/released_archives.rs` reads these with the current build and compares
its answers with the golden files. Do not regenerate them with the current
build: they stand for what users already have on disk.

## `v5.29.2.rez`, `v5.29.2.dendro`

Written on 2026-11-06 by rezolus 5.29.2, built from the `v5.29.2` tag, on
macOS (Apple M4 Max). One agent (`rezolus agent.toml`, the tag's
`config/agent.toml` with `listen = "127.0.0.1:14241"` and the `drivehealth`
sampler disabled, since its labels carry the drive's serial number) was
recorded by two `record` runs at the same time:

```
rezolus record --duration 15s --interval 1s http://127.0.0.1:14241 -o v5.29.2.rez
rezolus record --duration 15s --interval 1s http://127.0.0.1:14241 -o v5.29.2.dendro
```

Each holds one recording (`host=macbook.localdomain`, `source=rezolus`) of 16
rows per table. Data comes from `cpu_usage`, `blockio_requests` and
`rezolus_rusage`. The archives also hold 20 histogram streams with no data
(19 `unattributed/*` and `blockio_requests/blockio_requests_sizes`), so they
cannot test histogram reads; the `v5.33.2-linux` pair below does. The
`.rez` is a v3 archive. Both archives hold 16 rows at the same timestamps
except one near second 109 (1.75 ms past it in the `.rez`, 12.0 ms in the
`.dendro`), whose values also differ. 5.29.2's answers on the two differ at
109, 110 and 111, so a test that reads the wrong archive fails.

## `golden.json`

What 5.29.2's MCP `query` tool answered on each archive. Regenerate it, only
with a 5.29.2 binary, by `python3 golden.py path/to/rezolus-5.29.2`.

The queries are ones 6.0 answers the same way: gauges, `irate`, and `rate`
over a range of one interval. `tests/released_archives.rs` lists them too and
checks golden.json holds exactly those. 5.x answered `rate(x[r])` with the rate over
one step for any `r`; 6.0 answers with the average rate over `[t - r, t]`.

## `v5.33.2-linux.rez`, `v5.33.2-linux.dendro`

Written on 2026-12-05 (UTC) by rezolus 5.33.2, from the release's
`debian_bookworm_x86_rezolus_5.33.2-0_amd64.deb` (unpacked with
`dpkg-deb -x`, not installed), on a 64-CPU AMD Ryzen Threadripper 3970X
host running Debian 13 with kernel 7.2.11+deb13-amd64. They hold histogram
data, which the 5.29.2 pair does not.

The agent ran with this config, so only the four BPF histogram samplers
were on and no `cgroup_*` series (whose labels name the host's cgroups)
were recorded:

```toml
[general]
listen = "127.0.0.1:14241"
ttl = "10ms"

[log]
level = "info"

[defaults]
enabled = false
cgroup_attribution = false

[samplers.scheduler_runqueue]
enabled = true

[samplers.syscall_latency]
enabled = true

[samplers.blockio_latency]
enabled = true

[samplers.tcp_packet_latency]
enabled = true
```

It ran in its own UTS namespace with the host name `linux-fixture`
(`unshare --uts sh -c 'hostname linux-fixture && exec rezolus agent.toml'`),
so the recordings' `host` label and systeminfo `hostname` name no real host.
Two `record` runs read it at the same time:

```
rezolus record --duration 60s --interval 1s http://127.0.0.1:14241 -o v5.33.2-linux.rez
rezolus record --duration 60s --interval 1s http://127.0.0.1:14241 -o v5.33.2-linux.dendro
```

During the recording the host ran, for 75 s, a loop of `dd` writes and reads
of 16 MiB with `oflag=direct`/`iflag=direct` to the root filesystem (NVMe),
a loop of `curl` requests to the agent every 50 ms (TCP to localhost), and,
from 20 s to 35 s after the load started, 128 busy shell loops (twice the
CPU count), which put the runqueue latency p99 between 11 ms and 30 ms for
16 rows, against 11 us to 25 us in the others.

Each recorder's output (725 KB and 352 KB) also held 17 other histogram
tables (the agent registers every sampler's histograms, enabled or not, so
most were empty), so each was cut to the four histograms
the queries read with 5.33.2's own `recording filter`:

```
rezolus recording filter v5.33.2-linux.rez --metrics scheduler_runqueue_latency,syscall_latency,blockio_device_latency,tcp_packet_latency -o slim.rez
rezolus recording filter v5.33.2-linux.dendro --metrics scheduler_runqueue_latency,syscall_latency,blockio_device_latency,tcp_packet_latency -o slim.dendro
```

and `slim.rez` and `slim.dendro` were renamed to these files. The `.rez` is
a v3 archive. Each holds one recording (`host=linux-fixture`,
`source=rezolus`) of 61 rows per table, at the same timestamps in both.
5.33.2 answered every query identically on the two, so unlike the 5.29.2
pair, a test that read the wrong archive of this pair would still pass.

## `golden-v5.33.2-linux.json`

What 5.33.2's MCP `query` tool answered on each of the two archives above,
written by `python3 golden.py path/to/rezolus-5.33.2 v5.33.2-linux` with the
5.33.2 binary from the same package, on Linux. Regenerate it only with a
5.33.2 binary.

The queries are `histogram_quantile`, `histogram_quantiles` and
`histogram_percentiles` over the four histograms, with and without an `op`
matcher; 5.33.2 answered each with 60 points per series, at the rows'
timestamps (not whole seconds). A strided call (`histogram_quantiles([..],
h, 5)`) is not among them: metriken-query 0.39.0 lays its windows at
multiples of the stride and 0.40.0 stamps each closed window at its close
(5.33.2 used 0.33.7), so its points fall at other timestamps than 5.33.2's.
