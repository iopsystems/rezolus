# Recording Metadata: Parquet Footer and `.rez` Manifest

Rezolus recordings carry metadata in one of two places depending on format:

- **`.parquet`** — key/value metadata in the single file's parquet footer.
  The canonical key list lives in
  [src/parquet_metadata.rs](../src/parquet_metadata.rs); most of this doc
  describes those keys.
- **`.rez`** — a tar archive (v1/v2: one recording per directory, one parquet
  table per sampler, metadata in a top-level `manifest.json`) or a SQLite
  container (v3: a `recordings` table holding each recording's labels and
  metadata). See [`.rez` archives](#rez-archives-metadata-lives-in-the-manifest)
  below for the mapping; the reader is metriken-storage's `rez` module
  (`rez::rez` for the tar container, `rez::rez_sqlite` for v3), which
  `crates/rez` re-exports.

The viewer, MCP, and downstream tools rely on this metadata to interpret the
data, distinguish recordings, build dashboards, and combine files.

**Rezolus 6.x reads both formats and writes neither.** It writes `.dendro`
archives, where each recording (a source in the archive's catalog) carries
the same keys in its own metadata map, and its identity in its labels. A
`recording` command that sets a key (`annotate`, `check --annotate`) edits a
`.dendro` in place; given a `.rez` or `.parquet` it needs `-o <new>.dendro`,
converts the recording there and edits the copy, and never changes the
original. This document describes the keys as 5.x wrote them, for reading
those files; where it shows how a key is set, the command is 6.x's unless it
says a 5.x binary.

This document covers *file-level* metadata. For per-column field metadata —
which keys are storage keys, which become series labels, and the `__` rule for
internal labels — see [labels.md](labels.md).

## Inspecting metadata

```bash
# Human-readable file-level metadata
target/release/rezolus recording metadata -i file.parquet --file

# Full JSON (includes nested per-source metadata, parsed)
target/release/rezolus recording metadata -i file.parquet --json

# Pull a single key (auto-pretty-prints if the value is JSON)
target/release/rezolus recording metadata -i file.parquet --field source
target/release/rezolus recording metadata -i file.parquet --field per_source_metadata

# .rez: describes the MANIFEST (recordings, labels, per-sampler tables +
# cadence). --file/--field don't apply — there is no single footer.
target/release/rezolus recording metadata -i file.rez
target/release/rezolus recording metadata -i file.rez --json   # full manifest JSON
```

## `.rez` archives: metadata lives in the manifest

The `.rez` format (metriken-storage's `rez` module, read through
`crates/rez/src/reader.rs`) is the 5.x recorder's per-sampler archive:
`manifest.json` plus `<dir>/<sampler>.parquet` tables per recording in the
tar container, the same maps in the v3 container's `recordings` table. A
recording is one endpoint on one host. A 5.x `.rez` holds a rezolus agent's
recordings and, from 5.19.1, Prometheus endpoints' (`prometheus/scrape`
groups), so `source` is whatever each endpoint was named.

Each manifest recording carries two maps:

- **`labels`** — the recording's identity for grouping/aliasing:
  `source` and `host` (auto-populated; `host` from the agent's systeminfo
  hostname) plus any `record --label k=v` (last wins). The viewer's A/B
  aliases baseline/experiment from `arm`/`host` labels. This replaces the
  parquet-combine `node`/`instance`/`pinned_node` machinery — `.rez` has no
  column renaming and no pinned node; label sets distinguish recordings.
- **`metadata`** — mirrors the keys the parquet writer would put in a
  footer: `sampling_interval_ms`, `source`, `systeminfo`, `descriptions`,
  `version` (see [`version`](#version)), plus any `record --metadata k=v`.
  Per *recording*, not per file, so a multi-recording archive assembled from
  several hosts or several agent builds stays unambiguous.

Structural differences from a single parquet file:

- **Per-sampler cadence.** Each table records at its own rate and carries
  `cadence_ns` in its manifest index — the recording-level
  `sampling_interval_ms` is the agent snapshot interval, not a promise about
  every table (e.g. a throttled expensive sampler runs slower).
- **Acquisition-window sidecars.** Every metric column has
  `<metric>:window_begin` / `<metric>:window_width` companions; the query
  engine consumes them for `rate()`/`irate()` uncertainty bounds and readers
  must not treat `:window_*` columns as metrics.
- **Reader-stamped (packed cgroup/task) windows are exposition-derived, not
  a staleness claim.** For mmap-direct cgroup/task counters
  (`task_cpu_usage`, the `cpu_bandwidth` cgroup maps, and similar
  `PackedCounters`-backed metrics), the window brackets the snapshot
  builder's own read of the value out of the BPF map, not any property of when the underlying BPF
  counter last changed — an artifact of how the value is exposed. It is a
  deliberate upper bound on the read span, honest in the same "never
  under-states uncertainty" direction as every other acquisition window,
  and (since the builder marks the window's end immediately after reading
  a group's members, not at eventual publish time) reflects the group's
  own read span rather than whole-walk time — not a claim that the
  counter is only that fresh. Spans vary by group: sparse task metrics on
  the v2 format include a capacity walk and read millisecond-scale. The
  other per-cgroup counters (`CgroupCounters`) are summed in the sampler's
  refresh, and their window brackets that sum.
- **Raw timestamps survive combining.** `recording combine` converts a
  `.rez` input to dendro and copies its rows unchanged, so windows and
  sampling-jitter fidelity are preserved.

What 6.x's `recording` commands do with a `.rez`:

| Command | `.rez` behavior |
|---------|-----------------|
| `recording metadata` | Describes the recordings, their labels and metadata, and each table (`--json` for JSON); `--file`/`--field` don't apply. |
| `recording annotate` | Needs `-o <new>.dendro`: the archive is converted there and every recording of the copy gets the KPIs (`--queries`, required, or `--undo`), the events and `--systeminfo`. `--source`, `--node` and `--filter` are refused. |
| `recording combine` | Converts each `.rez` input to dendro and copies its recordings into one `.dendro`, labels unchanged (`--ab` adds `arm`). |
| `recording filter` | Needs `-o <new>.dendro`; keeps the samplers (`--samplers`) or metrics (`--metrics`) named. |

## Single-source vs combined files

A "single-source" file comes from one recording (one rezolus agent, or one
service endpoint). A "combined" file was produced by a 5.x `parquet combine`
and may hold multiple rezolus nodes and/or multiple service instances.

Several keys live at the **top level** in single-source files but get nested
under [`per_source_metadata.<source>.<sub_key>`](#per_source_metadata) in
combined files. Where applicable this is called out below.

This single/combined nesting — and the `node`/`instance`/`pinned_node`
machinery it supports — is a **`.parquet`-only** concept. A `.rez` never
nests: each recording keeps its own `labels`/`metadata` maps in the manifest,
and combining appends recordings (see
[`.rez` archives](#rez-archives-metadata-lives-in-the-manifest)).

## Top-level keys

### `source`

Identifies the recording's source(s).

- Single-source file: a flat string, e.g. `"rezolus"`, `"llm-perf"`, `"vllm"`,
  `"sglang"`.
- Combined file: a JSON array of source names, e.g. `["rezolus","vllm"]`
  (deduplicated and sorted).

**Set at record time** in a parquet written by a 5.x recorder, inferred from
the endpoint type unless `--metadata source=<name>` gave it; the viewer picks
a built-in KPI template by it. In a `.dendro` written by 6.x `record` the
`source` label is the one the producer's handshake declares, and the
recorder infers none; the user names a recording with `alias=` on
`--endpoint`, and `source=` there, `--label source=` and `--metadata source=`
with `--url` are read as `alias`. The recording has a `source` metadata key
only when its producer's handshake metadata carries one, or when `--metadata
source=` is given with `--endpoint` or `--config`, where it applies to every
recording of the run as plain metadata.

**Not set after recording in 6.x.** A 5.x `recording annotate --source NAME`
(`--overwrite` to replace one) rewrote this key. In a `.dendro` the source is
a label of the recording, its producer's, and the user's name for it is its
`alias` label, set when it is recorded (`record --endpoint URL,alias=NAME`);
6.x does not relabel a recording: `annotate --source` is refused. A parquet file's `source` becomes its recording's `source` label
when `recording upgrade` converts it. A combined file becomes one recording
per input file, each labelled with that input's `source` and its `node` or
`instance`.

**In a `.rez`** the source appears both as a recording label and in the
recording's `metadata` map; it is always `rezolus` (the format required a
rezolus/msgpack endpoint).

### `version`

Agent/tool version string of the source that produced this file. Single-source
only — when files are combined this moves to
`per_source_metadata.<source>.<id>.version`.

**Set at record time** by the recorder, from the *agent it scraped* — not from
the recorder's own build. The two are separate processes and routinely
different versions, and the question this answers ("which build produced these
numbers?") is about the agent. The recorder reads it from the agent's `/status`
endpoint, falling back to the `Rezolus <version> Agent` banner on `/` for
agents older than `/status` (5.16.0). `record --metadata version=...`
overrides it. When the agent restarts mid-recording, an archive's `version`
becomes the new process's (the restart's epoch entry in the recorder layer
carries it; see [`producer_epoch`](#producer_epoch)), unless it was set with
`--metadata`.

**Absent, rather than empty, when there is nothing to record**: a Prometheus
source has no agent, and recorders that predate the capture wrote no version
at all. `mcp describe-recording` renders those as `unknown`.

### `producer_epoch`

Written by recorders before rezolus 6.0.0-alpha.119 (metriken-recorder 0.5),
and read from archives they wrote. A recording made since keeps each producer
epoch as an entry in its recorder layer (`metriken.layer.recorder`), with its
`from_ts` and the `version` the process reported, in place of this key and
[`producer_epochs`](#producer_epochs).

An opaque id — a v4 UUID — minted once per agent **process**. It changes when,
and only when, every cumulative counter in the recording restarted from zero
together, which for a process-scoped producer is once per process.

**Why it is needed.** From the values alone, a counter that was *reset* and one
that *wrapped* are identical — both went down — while their arithmetic is not
(`cur` versus `cur + (2^w - prev)`). Every consumer here assumes reset, which is
right for a restart and silently wrong for an overflow. This settles the restart
half for every counter at once. There is also a case no value-based heuristic
can catch: a counter reset to zero that counts past its previous value before
the next observation shows **no drop at all**, and the interval silently
undercounts. An epoch change is visible either way.

**What it does not cover.** A single counter that wrapped, or that a sampler
zeroes on read, did not restart the process — so this key says nothing about it.
That needs a generation per counter, which is row data rather than file
metadata.

**Set at record time** from the agent's `/status`, or, for a recording taken
off the agent's stream, from the stream handshake, which names the process
whose rows arrive. It is re-checked against every scraped snapshot's metadata
and every stream reconnect's handshake, which is how a restart *between* two
readings is caught. Absent for a Prometheus source, and for an agent old enough to predate
it (the `/` banner fallback deliberately yields no epoch rather than inventing a
restart boundary nobody observed).

Name and semantics follow dendro's `keys::PRODUCER_EPOCH`, so an archive written
here reads the same to any consumer of that format.

**When the agent restarted mid-recording**, an archive (`.dendro` or `.rez`,
written by `record` or by `hindsight`) was amended by such a recorder once
the first row from the new process was staged: `producer_epoch` became the new
epoch, [`producer_epochs`](#producer_epochs) gained an entry, and `version`,
`systeminfo` and `descriptions` were read again from the new process. A parquet
recording writes its metadata once, when it closes: `producer_epoch` is the
last epoch seen, `version`, `systeminfo` and `descriptions` are what the agent
reported when the recording opened, and there is no history; the recorder's
warning naming both epochs is the record of the restart.

### `producer_epochs`

Written by recorders before rezolus 6.0.0-alpha.119, as
[`producer_epoch`](#producer_epoch) is.

Every producer epoch an archive observed, in order, as a JSON array:

```json
[
  {"epoch": "0b1c…", "from_ts": 1789425944000000000, "version": "6.0.0"},
  {"epoch": "7f3e…", "from_ts": 1789426011000000000, "version": "6.0.1"}
]
```

`from_ts` is the timestamp of the first row from that process; every cumulative
counter reset there. The last entry is the current epoch, also under
`producer_epoch`. Written only when a restart is seen: absent means the archive
saw one process. The first entry is the epoch the archive opened with, from its
first row; it is left out when the agent restarted before that epoch's first
row was recorded. `version` is what the process reported. It is missing from
an epoch that came and went before its metadata could be fetched, from one
whose metadata could not be read (three tries, one tick apart, each checked
against the epoch `/status` reports), and from the opening epoch when
`version` was set with `--metadata`.

Name, shape, `epoch` and `from_ts` follow dendro's `keys::PRODUCER_EPOCHS`;
`version` is rezolus's addition.

After a restart, `version` and `systeminfo` describe the newest process, and
`descriptions` is the union of every process's descriptions (the newest wins
for a metric in both), so the rows from before the restart keep theirs. A
`version` set with `record --metadata` is kept.

### `sampling_interval_ms`

Collection interval in milliseconds, written as a decimal string (e.g.
`"1000"`).

A 5.x `recording combine` of parquet files required it to be **identical
across all inputs**, and used it to quantize timestamps to a common grid. 6.x
combines into a `.dendro` without either: each recording keeps its own
interval and timestamps.

**Set at record time** via the `--interval` flag on `rezolus record`.

**Viewer assumption — the sampling-jitter chart.** In the simple-capture metric
browser, selecting the synthetic `timestamp` row charts the inter-sample delta;
its "deviation" (jitter) mode needs a nominal cadence to subtract. The viewer
prefers this declared `sampling_interval_ms` — that's the *intended* interval, so
a producer consistently running behind intent shows a steady non-zero offset. But
foreign producers don't always declare it honestly: some hardcode a default (e.g.
`1000`) while actually sampling far faster. The viewer therefore trusts the
declared value **only when it's plausible** — at or below the observed average
interval, since a real target can't be slower than the cadence you actually
achieve. A declared value well above the average (more than 2×) is treated as a
bogus default and the baseline falls back to the average of the real intervals.
Same fallback when the field is absent. See `nominalMsFor` in
metriken-charts' `assets/charts/jitter.js`.

**Raw vs. grid-snapped timestamps.** Jitter is only observable on the raw
`timestamp` column. The viewer's charts are evaluated on a step grid
phase-fixed to step boundaries (`docs/rate-time-mode-design.md`), so anything
read through a query — including a hypothetical synthesized inter-sample-delta
metric — is structurally flat and cannot express jitter. An expanded chart's
SHOW SAMPLES (`rate_mode=raw`) returns points at the acquisition timestamps,
but the jitter chart bypasses the query path, reading raw
timestamps directly via `MetricsSource::sample_timestamps()` (served as
`/api/v1/timestamps`) — the direct path works in every mode and without a
rate query. Note also that a **combined parquet file** (from 5.x) had its
timestamps quantized to the common grid **on disk**, so the jitter signal is
gone from it whatever the time mode; run sampling-jitter analysis against the
original single-source file. A 6.x `recording combine` copies rows unchanged,
so raw timestamps and acquisition windows survive.

**In a `.rez`** this key sits in each recording's manifest `metadata` map and
describes the agent snapshot interval; individual sampler tables additionally
carry their own `cadence_ns`, which can differ (throttled samplers).

### `systeminfo`

JSON-serialised hardware summary fetched from the rezolus agent's
`/systeminfo` endpoint. Display-only — used by the viewer and MCP to render
the host summary panel.

In combined files, the *first* rezolus node's value is kept at the top level
for viewer compatibility. A copy of each node's `systeminfo` is stashed into
`per_source_metadata.rezolus.<node>.systeminfo` so multi-node combined files
don't lose per-host data.

**Set at record time** by the recorder when scraping a rezolus endpoint.

**Set or replace post-recording with `recording annotate --systeminfo`,**
which stores it in every recording of a `.dendro`:

```bash
# From a file
target/release/rezolus recording annotate run.dendro --systeminfo sysinfo.json

# Or piped from a live agent
curl -s http://agent:4241/systeminfo | \
    target/release/rezolus recording annotate run.dendro --systeminfo -

# A parquet file is not changed: the result is a new .dendro
target/release/rezolus recording annotate file.parquet --systeminfo sysinfo.json -o file.dendro
```

The value is validated as JSON before being written.

**`storage`** (Linux agents from 6.0.0-alpha.219) lists the host's block
devices, read from `/sys/class/block` with no ioctl and no capability: what
`nvme list` shows except namespace usage, and the disks, partitions and mounts `lsblk` shows. One
entry per whole device (a disk, an NVMe namespace, a device-mapper or md
device), sorted by name. Loop, RAM disk (`ram*`) and zram devices are left
out. Hidden devices (`hidden` reads 1: the per-path disks
`nvme<S>c<C>n<N>` of a native NVMe multipath namespace) are left out too, as
`lsblk` does, so a dual-path namespace is one entry, its head. Each entry has `name` and, when sysfs gives them:

| Field | From |
|-------|------|
| `generic` | `ng<X>n<Y>` for an NVMe namespace (when it exists under `class/nvme-generic`), `sg<N>` for a SCSI disk |
| `controller` | the `device` link: `nvme0`, `nvme-subsys0`, or a SCSI address `0:0:0:0` |
| `transport` | NVMe `device/transport` (`pcie`, `tcp`, `rdma`, `fc`); absent on a multipath head |
| `vendor` | `device/vendor`, on a SCSI device only (one with `device/scsi_level`) |
| `model` | `device/model` (NVMe, SCSI), `device/name` (MMC) |
| `serial` | `device/serial` (NVMe, MMC), the disk's `serial` (virtio), or the SCSI unit serial number VPD page `device/vpd_pg80` |
| `firmware` | `device/firmware_rev` (NVMe), `device/rev` (SCSI), `device/fwrev` (MMC) |
| `nsid` | the namespace's `nsid` |
| `size_bytes` | `size` × 512: sysfs counts 512-byte sectors whatever the logical block size, 4K-native devices included |
| `logical_block_size`, `physical_block_size`, `rotational`, `nr_requests`, `max_sectors_kb` | `queue/` |
| `scheduler` | the bracketed entry of `queue/scheduler` |
| `metadata_bytes` | the namespace's `metadata_bytes`, on kernels that expose it |
| `dm_name` | a device-mapper device's `dm/name` (`vg0-data`, `luks-…`) |
| `slaves` | the entries of a dm or md device's `slaves/`: the devices it is built on |
| `partitions` | `name`, `number`, `start_bytes`, `size_bytes`, `mounts`, `mounts_omitted` per partition |
| `mounts` | `mountpoint`, `fstype` from `/proc/self/mountinfo` (the agent's mount namespace), matched by device number or by mount source |
| `mounts_omitted` | how many mounts were left out of `mounts` past the cap; absent when none |

Only mounts of a filesystem's root (mountinfo's root field `/`) are listed, so
a bind mount of a subdirectory is not; on btrfs, whose subvolume mounts have
another root, every mount is. At most 16 are kept per device or partition,
`/` first and then by mount point.

The agent reads `storage` last, on a thread of its own, and waits at most one
second for it: reading sysfs can wait on a stuck device (a virtio disk's
`serial` sends the device a request with no timeout). When the read takes
longer (a request that arrives while another request's read is running waits
for it within the same second), the summary is sent without `storage` and the
agent logs a warning, so a summary with no `storage` from a Linux agent does
not by itself mean a host without disks. A thread stuck this way cannot be
killed, so the agent process may not exit until the device answers.

A field that cannot be read is left out, never zero or an empty string.
`storage` puts drive serial numbers, mount paths and device-mapper names in
recordings and in the agent's `/systeminfo` response. Mount paths and
device-mapper names can contain user, container or volume names, and a
dm-crypt name can contain the volume's UUID. A
recording made before `storage` existed, or on macOS (whose summary has no
`storage` key), has none; the viewer's System Info page and
`mcp describe-recording` then show no storage. The viewer shows one row per
device and partition; `describe-recording` prints a `Storage:` block.

### `descriptions`

JSON map of metric name → help text, read by the viewer. `mcp
describe-metrics` does not read it; it shows the descriptions built into the
running binary. In combined files this is union-merged across all
inputs (first writer wins on conflicts).

**Set at record time** by the recorder: for a Rezolus agent, fetched from
`/metrics/descriptions`, which has one entry per metric name (a name
whose series have different descriptions lists each label value with its
own, `One series per phase. phase=flushing: ...`); for a Prometheus
endpoint, the scrape's `# HELP` lines, first seen wins, written once a
scrape brings a metric name not seen before. Not user-editable.

### `sampler_status`

JSON array with one object per sampler of the recorded Rezolus agent, in the
shape of the `samplers` array of the agent's `/status`: `name`, `state`
(`active`, `disabled`, `failed` with `error`, `pmu_limited` with `cpus` and
`of`, `pmu_starved` with `wants` and `free`, `unsupported` with `reason`),
`health` (`healthy`, `degraded`, `unsupported`, `failed`) where the agent
reports one, `runtime_degraded` conditions, and `programs`. `programs` keeps
only the BPF programs whose `verdict` is neither `ok` nor `not_applicable`,
and is left out when none remain: a healthy program's entry says only that it
attached, and a `not_applicable` one that it was not expected to (a probe for
a network driver the host does not have). Estimated from a generated fixture
with the 44 samplers a Linux build registers, all healthy, and every BPF
program in their sources (178, 12 of them `not_applicable`; a host loads
fewer), the array is about 2.8 KB this way, against about 31 KB for
`/status`'s whole `samplers` array.

**Set at record time** by `record`, `hindsight` and the live viewer, from the
agent's `/status`, when the recorder connects and again after the agent
restarts: each restart's recorder-layer entry carries the new process's
array, and the recording's value is the newest. A restarted agent whose
`/status` has no `samplers`, or does not parse, gets the key with an empty
value, which removes it, so the old process's status is not shown as the new
one's. `record --metadata sampler_status=…` overrides it.

Its limits:

- **It is a snapshot taken at connect.** A sampler that degrades, fails or
  recovers while the same agent process keeps running is not reflected.
- A condition the agent finds only by reading its counters, such as a perf
  event that is never scheduled, can be missing when the recorder connects
  to an agent that has not sampled yet.
- After a restart, when the hook gives no usable reply within its attempts
  (neither `/status` nor `/` answers, or the reply takes longer than the
  scrape timeout), the recorder writes the restart's entry without it, and
  the previous process's `sampler_status` still stands. When `/status` fails
  without hanging (a 503, for example) and `/` answers, the key is cleared
  and `/status` is not asked again, at a restart or at the first connect.

`mcp describe-recording` prints it as a `Sampler Health` section: every
sampler that is not active and healthy, with its state and reason, and the
samplers disabled by configuration on a line of their own, since turning a
sampler off is not a fault. In a combined read each line names its
recording, and the recordings without the key are named on a line of their
own; a recording whose labels another recording also has is named with its
position in `describe-recording`'s list (the one `recording combine --ab`
takes), which is not its `__recording__` value when an earlier recording
holds several sources. `mcp describe-metrics` prints a `Sampler health`
line under each metric of such a sampler, saying its values may be
unmeasured or stale, found through the tables that hold the metric (a table
keyed `<sampler>/<group>`); a metric of a table the agent did not attribute
to a sampler (`unattributed/...`) is not marked.

A recording without the key (a Prometheus scrape, another producer's stream,
an agent whose `/status` has no `samplers` or did not answer, or a recording
made before 6.0.0-alpha.222, except one upgraded from a 5.x combined parquet
with a single input of that source), or with a value that is not a non-empty
array of objects, gets no section and no marks: absence says nothing about
health.

A 5.x recorder wrote the agent's `/samplers` array, every program included,
under `per_source_metadata.<source>.sampler_status` instead. `recording
upgrade` of a 5.x combined parquet copies it to the part of that source when
the source had one input; with several, a 5.x combine had kept one input's
array for all of them, and it is not copied. A 5.x single-source parquet
keeps it inside `per_source_metadata`, which nothing reads for health.

### `selection`

JSON snapshot of a viewer's selection/filter state — what charts were
expanded, what time range was zoomed in, what pins were placed, etc. Optional;
only present if the viewer wrote it back. Combined files preserve the value
from the primary (rezolus) input.

**Set by the viewer** when the user saves a selection. Not normally
user-editable, but can be cleared by re-writing the file without it.

### `service_queries`

JSON document containing a `ServiceExtension` — the KPI dashboard definition
the viewer uses to render the "Service" section for non-rezolus sources.
Schema lives in [src/viewer/service_extension.rs](../src/viewer/service_extension.rs);
templates live in [src/parquet_tools/templates/](../src/parquet_tools/templates/).

In combined files this moves under
`per_source_metadata.<source>.<id>.service_queries` so each instance can
carry its own KPI definitions.

**Update with `recording annotate`:**

```bash
# Embed a KPI file into every recording of an archive
target/release/rezolus recording annotate run.dendro --queries my_kpis.json

# Remove the KPIs annotate embedded (on a recording with identity layers,
# the template its producer sent, or record's, is used again)
target/release/rezolus recording annotate run.dendro --undo

# A parquet file or .rez is not changed: the result is a new .dendro
target/release/rezolus recording annotate file.parquet --queries my_kpis.json -o file.dendro

# Drop what the KPIs don't touch (a parquet file with neither --samplers
# nor --metrics keeps what its KPIs need)
target/release/rezolus recording filter file.parquet -o slim.dendro
```

Annotation validates each KPI by running its PromQL query against each
recording's data and sets `available: true|false` on each KPI accordingly.
`--queries` is required: the 5.x flow that picked a built-in template from a
parquet file's `source`, and `annotate --filter`, are gone (`--filter` is
refused, naming `recording filter`).

### `node`

Hostname/VM identifier for rezolus agent data. In combined files this lives
under `per_source_metadata.rezolus.<node>.node`.

A 5.x parquet `recording combine` required every rezolus input to have a
unique node label, and used the filename stem when the key was missing. 6.x
combines into a `.dendro`, where recordings are told apart by their labels.

**Set at record time.** A parquet recording comes from a 5.x recorder; 6.x
writes `.dendro`, where the same `--metadata node=web01` sets the key in each
recording's metadata:

```bash
# with a 5.x binary
target/release/rezolus record --url http://localhost:4241 -o web01.parquet --metadata node=web01
# with this one
target/release/rezolus record --url http://localhost:4241 -o web01.dendro --metadata node=web01

# (`record --node` was removed: it was never wired to anything. `--metadata
# node=NAME` writes the same `node` key, which is what combine reads.)
```

**Not set after recording in 6.x.** A 5.x `recording annotate --node NAME`
rewrote this key in a parquet footer; 6.x refuses `--node`, since a
recording's identity is its labels, set when it is recorded (`record
--endpoint URL,host=NAME` or `--label`).

### `instance`

Process/container identifier for service data (vllm, llm-perf, sglang, ...).
In combined files this lives under
`per_source_metadata.<source>.<instance>.instance`.

A 5.x parquet `recording combine` of several files of one source required
either every file to carry an `instance` label (unique within the source) or
none (it assigned `"0"`, `"1"`, ... in input order).

**Set at record time** (a 5.x recorder for parquet; 6.x sets the same key in a
`.dendro` recording's metadata):

```bash
# with a 5.x binary
target/release/rezolus record --url http://vllm-host:8000/metrics -o primary.parquet --metadata instance=primary
```

### `pinned_node`

The default rezolus node the viewer should focus on when opening a combined
file with multiple nodes. Only meaningful in combined files.

**Set at combine time by a 5.x binary** (`recording combine ... -o
combined.parquet --pinned web01`, which rejected a name no rezolus input's
`node` matched). 6.x refuses `--pinned`: it applied to the parquet row-merge,
which 6.x does not write.

### `events`

JSON document describing one-off events attached to the recording —
restarts, config changes, deploys, incidents, anomalies, free-form
markers. Stored at the top level in both single-source and combined files
because each event is self-describing (it carries its own optional
`source` / `node` / `instance` scope) rather than inheriting from
file-level metadata. Schema lives in
[crates/dashboard/src/events.rs](../crates/dashboard/src/events.rs).

Payload shape (canonical, sorted by `timestamp`, deduped by `id`):

```json
{
  "events": [
    {
      "timestamp": 1778598000000000000,
      "description": "vllm restart for new config",
      "kind": "restart",
      "details": "swapped tensor_parallel_size 2 → 4",
      "source": "vllm",
      "node": "gpu01",
      "instance": "0",
      "labels": { "reason": "OOM" },
      "duration_ns": 30000000000,
      "id": "evt-2026-05-12-001"
    }
  ]
}
```

Only `timestamp` (u64 nanoseconds since the Unix epoch) and `description`
are required. `kind` is free-form — conventional values are `restart`,
`config_change`, `deploy`, `incident`, `anomaly`, `marker`, `note`, but
nothing is validated. `duration_ns` lets an event span an interval rather
than a point; `id` is a stable identifier used to dedupe across merges
(later occurrences are dropped on combine).

**Update with `recording annotate`:**

```bash
target/release/rezolus recording annotate run.dendro --add-events events.json

cat events.json | target/release/rezolus recording annotate run.dendro --add-events -

target/release/rezolus recording annotate run.dendro \
    --event 'time=2026-05-12T15:23Z,kind=restart,description="vllm restart",node=gpu01' \
    --event 'time=2026-05-12T16:00Z,kind=marker,description="benchmark start",label.run=ci-42'

target/release/rezolus recording annotate run.dendro --clear-events

target/release/rezolus recording annotate run.dendro --clear-events --add-events new.json

# A parquet file or .rez is not changed: the result is a new .dendro
target/release/rezolus recording annotate file.parquet --add-events events.json -o file.dendro
```

- `--add-events FILE` accepts JSON (`{"events":[...]}`), a bare JSON array,
  a single JSON object, or JSONL. Use `-` to read from stdin.
- `--event KV` is a repeatable inline shorthand
  (`key=value,key=value,...`). Quoted values may contain commas and `=`.
  Free-form labels go through `label.<name>=<value>`. Aliases: `time`,
  `desc`, `duration` (alongside the canonical `timestamp`, `description`,
  `duration_ns`).
- `--clear-events` wipes existing events. Combine with `--add-events` /
  `--event` to "replace": order within one invocation is **clear → file
  events → inline events**.
- Operations are append-by-default. Events are sorted by timestamp on
  write; entries whose non-empty `id` collides with an earlier one are
  dropped (a warning is printed when this happens during an annotate
  invocation).
- Inputs accept RFC3339 timestamps (including the seconds-omitted short
  form `2026-05-12T15:23Z`) and humantime durations (`30s`, `1m30s`);
  canonical storage is always `u64` nanoseconds.

In a `.dendro` each recording keeps its events in its own metadata. A
recording read from several sources (one agent process recorded twice, or
a recording and a snapshot of it, which the readers present as one recording) shows the union of their events, deduped
by `id`; `remove_events` drops an event from each source's own payload.

## `per_source_metadata`

Top-level key only used in combined files. Value is a nested JSON object:

```json
{
  "rezolus": {
    "web01": { "version": "5.8.3", "node": "web01", "systeminfo": {...} },
    "web02": { "version": "5.8.3", "node": "web02", "systeminfo": {...} }
  },
  "vllm": {
    "0": {
      "version": "0.6.0", "instance": "0", "role": "service",
      "service_queries": {...}, "first_sample_ns": 1700000000000000000,
      "last_sample_ns": 1700000300000000000
    }
  }
}
```

The recorder writes a partial `per_source_metadata` even for single-source
files so it can stash per-source `first_sample_ns`, `last_sample_ns`, and
`role` without polluting the top level.

`recording upgrade` converts a combined file (written by 5.x `recording
combine`, or by the 5.x recorder given several endpoints) into one recording
per input.

- An input is the columns labelled with one `source` and one `node`
  (rezolus, and a column with no `instance` whose name starts with
  `<node>::`) or `instance` (any other source), and each recording also
  holds the timestamp and duration columns.
- A column whose `source` is an exporter's own label (5.x combine kept it
  in place of the input's) forms a recording of that name: the file does
  not say which input it came from.
- Columns that share a `source` and `node` or `instance` can come from
  several inputs (two exporters' columns with one foreign `source`, or a
  re-combined file's inputs). 5.x combine wrote each input's columns
  together, and one input's columns have distinct names after the last
  `::` in each (combine's `<node|instance>::` prefixes come before it).
  When the latest recording with those labels already holds a column with
  the same name after its last `::` and the same field metadata (apart
  from `source` and the `node` or `instance`), the column starts another
  recording with the same labels.
- A recording is labelled with its `source` and its `node` or `instance`,
  and its series do not repeat those labels. The first rezolus recording
  is written first, and the others follow in the file's column order.
- A recording's top-level metadata is its `source`; the keys written under
  `per_source_metadata.<source>` itself (the recorder's `first_sample_ns`,
  `last_sample_ns` and `role`, and `version`, which combine builds before
  5.10 wrote there; when several inputs share a source, these are the first
  input's; and the recorder's `sampler_status`, only when one input has
  that source), then the keys of its entry;
  its source's `descriptions`, else the file's; a top-level
  `service_queries` whose `service_name` is its source; and the file's other
  top-level keys (`sampling_interval_ms`, `events` and the rest).
- The first rezolus recording (else the first) also takes the file's
  `systeminfo` when its entry has none, its `selection`, and a top-level
  `service_queries` that names no input or has no `service_name`. That
  template reads only that recording's series, so its KPIs on other inputs'
  metrics have no data.
- A file whose `source` is an array but whose columns carry no `source`
  label (the 5.x recorder, 5.21 and later, given an array `source` for one
  endpoint) converts to one recording.

Three cases are not split as their inputs were:

- An input that was itself a combined file: its rezolus columns keep their
  `node` and form a recording per node, and their series keep the outer
  `instance` 5.x combine gave them as a label. Its other columns, which 5.x
  combine gave the outer `instance`, are grouped with the other columns of
  that `source` and `instance` as above.
- An input all of whose columns carry an exporter's own `source` (an
  exporter that labels every series, or a 5.x recorder before 5.21, which
  labelled an endpoint's columns with the endpoint's name, a rezolus
  agent's included) forms a recording of that name, without the input's
  `per_source_metadata`. Two such inputs with one name are told apart by
  `instance`, or by `node` when their columns carry no `instance` and their
  names start with `<node>::`. When those labels are also equal, the second
  input's columns join the first input's recording until one repeats a
  series the first input holds (as above), and from that column on they
  form a recording of their own with the same labels.
- An A/B tarball's arm that is a combined file converts to one recording,
  as every arm does.

The `recording upgrade` summary names each `per_source_metadata` entry no
recording uses (as `<source>/<entry>`), and each source of the file's
`source` array with neither a recording nor an entry, since their metadata
is not carried.

### Nested keys

| Key | Meaning |
|-----|---------|
| `version` | Agent/tool version that produced this source's data. |
| `service_queries` | `ServiceExtension` JSON for this source's KPI dashboard. |
| `role` | `"service"` (system under test) or `"loadgen"` (benchmark client). |
| `node` | Host where this source ran (rezolus: identity; service: informational). |
| `instance` | Service instance identifier within the source group. |
| `systeminfo` | Per-node hardware summary (rezolus only, populated by combine). |
| `first_sample_ns` | Nanosecond timestamp of the first successful scrape. |
| `last_sample_ns` | Nanosecond timestamp of the last successful scrape. |

## Editing metadata after the fact

There is no general-purpose "set arbitrary file-level key" CLI. The supported
mutators are:

| Tool | What it can change |
|------|--------------------|
| `rezolus record --metadata k=v` | Anything written at recording time; `--metadata` sets any top-level key, `node` and `instance` included. (The dedicated `--node`/`--instance` flags were removed — they never wrote anything.) |
| `rezolus recording annotate` | In each recording of a `.dendro`: adds/replaces `service_queries` (`--queries`) or removes it (`--undo`), sets/replaces `systeminfo` (`--systeminfo PATH`, or `-` for stdin), and appends, inserts or wipes `events` (`--add-events PATH` / `--event KV` / `--clear-events`). |
| `rezolus recording combine --ab` | Adds the `arm` label to each input's recordings (`--ab baseline=a.dendro experiment=b.dendro`), or, with one archive input, to the recordings at the two positions `rezolus mcp describe-recording` prints (`--ab baseline=0 experiment=1`; every source of a recording, such as one agent process recorded twice, takes its arm). |

6.x has no tool that edits a `.rez` or a parquet file.

## Example: a 5.x `parquet combine`

A worked example showing what a 5.x `recording combine` of parquet files
moved where, for reading the combined files it wrote (6.x combines into a
`.dendro` instead and writes no combined parquet). We start with three
single-source recordings — two rezolus agents on different hosts and one
vllm service instance — and combine them.

### Inputs

**`web01.parquet`** — produced by a 5.x
`rezolus record --url http://web01:4241 -o web01.parquet --metadata node=web01`:

```json
{
  "source": "rezolus",
  "version": "5.8.3",
  "sampling_interval_ms": "1000",
  "node": "web01",
  "systeminfo": "{\"cpu\": \"...\", \"memory\": \"...\"}",
  "descriptions": "{\"cpu_usage\": \"...\", ...}",
  "per_source_metadata": "{\"rezolus\": {\"web01\": {\"role\": \"service\", \"first_sample_ns\": 1700000000000000000, \"last_sample_ns\": 1700000300000000000}}}"
}
```

**`web02.parquet`** — same shape, with `node: "web02"` and its own
`systeminfo`/`per_source_metadata`.

**`vllm.parquet`** — produced by a 5.x
`rezolus record --url http://vllm:8000/metrics -o vllm.parquet --metadata instance=primary --metadata role=service`,
then annotated with `rezolus recording annotate vllm.parquet`:

```json
{
  "source": "vllm",
  "version": "0.6.0",
  "sampling_interval_ms": "1000",
  "instance": "primary",
  "descriptions": "{\"tokens\": \"...\", ...}",
  "service_queries": "{\"service_name\": \"vllm\", \"kpis\": [...]}",
  "per_source_metadata": "{\"vllm\": {\"primary\": {\"role\": \"service\", ...}}}"
}
```

### Command (5.x)

```bash
target/release/rezolus recording combine \
    web01.parquet web02.parquet vllm.parquet \
    -o combined.parquet \
    --pinned web01
```

### Inspecting the result

```bash
# Top-level keys only
target/release/rezolus recording metadata -i combined.parquet --file

# Full structured view (parses nested JSON values)
target/release/rezolus recording metadata -i combined.parquet --json

# Drill into a single key
target/release/rezolus recording metadata -i combined.parquet --field source
target/release/rezolus recording metadata -i combined.parquet --field per_source_metadata
target/release/rezolus recording metadata -i combined.parquet --field pinned_node
```

### Output: `combined.parquet`

```json
{
  "source": "[\"rezolus\",\"vllm\"]",
  "sampling_interval_ms": "1000",
  "systeminfo": "{\"cpu\": \"...\", ...}",
  "descriptions": "{\"cpu_usage\": \"...\", \"tokens\": \"...\", ...}",
  "pinned_node": "web01",
  "per_source_metadata": "{
    \"rezolus\": {
      \"web01\": {
        \"version\": \"5.8.3\",
        \"node\": \"web01\",
        \"role\": \"service\",
        \"systeminfo\": {\"cpu\": \"...\", ...},
        \"first_sample_ns\": 1700000000000000000,
        \"last_sample_ns\": 1700000300000000000
      },
      \"web02\": {
        \"version\": \"5.8.3\",
        \"node\": \"web02\",
        \"role\": \"service\",
        \"systeminfo\": {\"cpu\": \"...\", ...},
        ...
      }
    },
    \"vllm\": {
      \"primary\": {
        \"version\": \"0.6.0\",
        \"instance\": \"primary\",
        \"role\": \"service\",
        \"service_queries\": {\"service_name\": \"vllm\", \"kpis\": [...]},
        ...
      }
    }
  }"
}
```

### What changed, key by key

| Key | Behavior |
|-----|----------|
| `source` | Promoted from flat string → JSON array, deduplicated and sorted: `["rezolus","vllm"]`. |
| `version` | **Removed from top level.** Each input's version is moved under `per_source_metadata.<source>.<id>.version`. |
| `sampling_interval_ms` | Passed through unchanged. Combine refuses to run if inputs disagree, so this value is shared. |
| `systeminfo` | The first rezolus input's value is kept at the top level (viewer compatibility). Each rezolus node's `systeminfo` is also copied into `per_source_metadata.rezolus.<node>.systeminfo`. |
| `descriptions` | Union-merged across all inputs. First writer wins on key conflicts. |
| `node` | **Removed from top level.** Moves to `per_source_metadata.rezolus.<node>.node`. |
| `instance` | **Removed from top level.** Moves to `per_source_metadata.<source>.<instance>.instance`. |
| `service_queries` | **Removed from top level.** Moves to `per_source_metadata.<source>.<id>.service_queries` so each instance can carry its own KPI definitions. |
| `pinned_node` | New — added by `--pinned web01`. Validated against the actual rezolus nodes seen in the inputs. |
| `selection` | Preserved from the primary (rezolus) input if present; otherwise dropped. |
| `events` | Concatenated across all inputs, sorted by timestamp, deduped by stable `id`. Stays at the top level — each event is self-describing via its own `source`/`node`/`instance` fields. |
| `per_source_metadata` | Deep-merged. Pre-existing entries from already-combined inputs are preserved; new sub-entries are added per node/instance. |

Schema changes alongside the metadata: every metric column is renamed to
`<node-or-instance>::<metric>` (e.g. `web01::cpu_usage`, `primary::tokens`)
with `node`/`instance`/`source` labels added to the column-level metadata.
The `timestamp` and `duration` columns come from the first rezolus input
(or first input if none is rezolus) and are not prefixed.

## Writer-side knobs (not metadata, but related)

These are file-format settings every 5.x rezolus parquet writer applied.
They're not in the KV map but matter when producing parquet files of your own:

- **Row group size:** `MAX_ROW_GROUP_SIZE = 50_000` (matches
  `metriken-exposition`'s default). All rezolus tools enforce this so
  combined files don't end up with one giant row group.
- **Compression:** ZSTD on every column.

If you write parquet from another tool that you intend to read with rezolus
or feed into `recording combine`, match these settings.

## Histogram columns: required column metadata

A histogram column (`<metric>:buckets`, Arrow type `List<UInt64>`) MUST carry
`grouping_power` and `max_value_power` in its column-level metadata, both
parseable as `u8`. If either is missing or unparseable, `metriken-query`'s
parquet reader **silently drops the entire column** from the schema — no
error, no warning; the histogram simply never appears to queries.

The rezolus agent's exposition path stamps these automatically. Anything else
that writes histogram snapshots (external producers, test fixtures built via
`RezRecorder`/`metriken-exposition` builders) must stamp them itself — the
snapshot builders do not add them for you. See `histogram_labels()` in
`src/analysis/extract/golden.rs` for a working example.
