# Rezolus usage guide

[Back to the project overview](../README.md)

- [Agent](#agent) and [Exporter](#exporter)
- [Hindsight](#hindsight) and its [HTTP endpoint](#http-endpoint-optional)
- [Recorder](#recorder): [format](#output-format), [labels](#tagging-a-recording), [multiple endpoints](#several-endpoints-in-one-archive), [durability](#archive-durability)
- [Viewer](#viewer), [recording tools](#recording-tools), and [MCP](#mcp-server)
- [Source-build helper](#source-build-capture-helper) and [Docker](#docker)

Rezolus ships as a single binary that runs in several roles. On packaged Linux
installations,
the first three can run as managed services; the rest are on-demand subcommands.

## Agent

The core component. It collects performance metrics from the system using eBPF,
perf events, NVML/GPM, and traditional sources, and serves them over HTTP. The
agent listens on `0.0.0.0:4241` by default, so the Exporter, Recorder, and Viewer
can all read from it — locally or across the network.

Individual samplers can be enabled, disabled, or retuned in the agent config.

```bash
# local settings go in a drop-in; /etc/rezolus/agent.toml sets nothing
sudo editor /etc/rezolus/agent.d/50-local.toml
# restart to apply
sudo systemctl restart rezolus
```

## Exporter

Transforms collected metrics for Prometheus compatibility and exposes them on a
Prometheus-compatible endpoint. It can summarize histogram distributions down to
a few percentiles to cut storage cost, or expose full histogram buckets when you
need them.

Set the exporter interval to match your scrape interval: too short and summary
metrics won't cover the gap between scrapes; too long and metrics go stale.

```bash
# local settings go in a drop-in; /etc/rezolus/exporter.toml sets nothing
sudo editor /etc/rezolus/exporter.d/50-local.toml
# the service runs as rezolus, so the file must be readable by it
sudo chmod 644 /etc/rezolus/exporter.d/50-local.toml
sudo systemctl restart rezolus-exporter
```

## Hindsight

Hindsight continuously collects telemetry into a local rolling buffer on disk.
Save the retained history after an incident without reproducing the workload.
It must be running before the event; configure its lookback and disk budget
before enabling it. It bounds retention, not the cost of collection or writes.

The buffer is an ordinary `.dendro` recording trimmed to the configured
lookback, so you can open it with `rezolus view` or the MCP tools _while it is
being written_, and a snapshot is a consistent point-in-time copy taken without
pausing the recording — however it is triggered, by signal or over HTTP.
`rezolus view` follows a running buffer: the end of its range advances with
the writer, and its start moves forward as retention evicts old rows (see
[Viewer](#viewer)). The buffer is `hindsight.dendro` in a temporary directory
under `buffer_dir`, removed when hindsight exits on SIGTERM or SIGINT; a killed
hindsight leaves it, unfinalized.

Snapshots are `.dendro` archives. An `output` not ending in `.dendro` is
refused at startup (exit 1). A 5.x hindsight (5.27.0 or later) wrote any such
path as a `.rez` archive, and the 5.x packaged config names
`/var/lib/rezolus/rezolus.rez`, so a config kept from 5.x needs its `output`
changed.

Hindsight reads the agent named by `source` over its replication stream
(`/metrics/stream`), which agents from 5.21.0 serve when `snapshot_format` is
`"v3"` (the default). An agent that cannot serve it is refused at startup.
If the stream drops, hindsight reconnects after one interval and keeps its
buffer. If the agent answers a reconnect but can no longer serve the stream,
or its rows cannot be recorded (a frame that cannot be read or decoded, rows
that cannot be encoded), hindsight writes the buffer to a timestamped file
beside `output`, where a SIGHUP capture goes, and exits with status 1.

Hindsight is **disabled by default**. Review the config before enabling it.

```bash
# local settings go in a drop-in; /etc/rezolus/hindsight.toml sets nothing
sudo editor /etc/rezolus/hindsight.d/50-local.toml
# the service runs as rezolus, so the file must be readable by it
sudo chmod 644 /etc/rezolus/hindsight.d/50-local.toml
sudo systemctl enable rezolus-hindsight
sudo systemctl start rezolus-hindsight
# save the buffer to a timestamped file beside the output path
sudo systemctl kill -sHUP rezolus-hindsight
```

SIGHUP writes the buffer to a timestamped file beside `output` (for
`rezolus.dendro`, `rezolus-20260915T204500Z.dendro`) and keeps recording; a
SIGHUP during a capture is ignored. SIGTERM or SIGINT, which `systemctl stop`
and ctrl-c send, does the same capture and then exits with status 0, or 1 if
the capture failed. A stop during a SIGHUP capture exits when that capture
completes. A second stop exits at once with status 2, removing the buffer
directory and abandoning the capture in progress.

Hindsight can also expose an optional HTTP endpoint for remote buffer
management — see [HTTP Endpoint](#http-endpoint-optional) below.

## Recorder

Records metrics to disk for benchmarking, lab tests, or offline workload
characterization. It detects how to record each endpoint (from its replication
stream, or by scraping it as Prometheus; see [Detection](#detection)) and
supports custom file-level metadata. The endpoint must already be running;
`record` does not launch an agent.

Like `perf record`, it can wrap a workload and capture for exactly its lifetime,
finalizing when the command exits:

```bash
rezolus record -- ./my-benchmark --threads 8
```

By default this records the local agent (`http://localhost:4241`) into
`rezolus.dendro`. Override the endpoint with `--url` and the output with `-o`:

```bash
rezolus record --url http://host:4241 -o run.dendro -- ./driver
```

Or record a fixed window instead, until `--duration` elapses or you press
ctrl-c:

```bash
rezolus record --interval 1s --duration 15m --url http://localhost:4241 -o run.dendro
```

When wrapping a command, `--duration` also acts as a safety cap: if the command
outlives it, recording stops and the command — along with any worker processes
it spawned — is terminated. The positional `<URL> <OUTPUT>` form still works but
is deprecated in favor of `--url`/`-o`.

### Running the recorder in its own cgroup

`record` runs in the cgroup of whatever started it. Started from a shell or a
script that shares a cgroup with the agent or the workload, its CPU and memory
are counted there, and the Cgroups page cannot tell the recorder's cost from
theirs. On a host with systemd, start it as a transient scope unit with
`systemd-run --scope`, which gives it a cgroup of its own:

```bash
sudo systemd-run --scope --unit=rezolus-record.scope \
  --property=CPUWeight=100 --property=MemoryAccounting=yes \
  rezolus record --url http://localhost:4241 --interval 100ms --duration 15m -o run.dendro
```

The command runs in the foreground in your working directory. A relative `-o`
is written there, owned by root because of `sudo`. Ctrl-c stops and finalizes
the recording as usual.

The scope is placed in `system.slice`, so its cgroup is
`/system.slice/rezolus-record.scope`. That is its `name` on the agent's
per-cgroup metrics and on the Cgroups page. The packaged agent's is
`/system.slice/rezolus.service`.

`CPUWeight=100` enables the CPU controller for the scope; 100 is the kernel's
default weight. `cgroup_cpu_usage` and the other BPF `cgroup_*` series count a
task under the nearest cgroup that has that controller, so without it the
recorder can be counted under `/system.slice`. systemd also enables the
controller for the other units in `system.slice`, and the scheduler then
divides CPU time between those units by weight.

`MemoryAccounting=yes` enables the memory controller for the scope. The
`cgroup_memory_*` series come from the `memory_cgroup` sampler, which is off
by default (enable it in the agent's config), reads every 60 s unless its
`interval` is set, and supports cgroup v2 only.

Give concurrent recordings different unit names
(`--unit=rezolus-record-web-01.scope`). A unit that failed stays loaded under
its name: if `systemd-run` refuses the name and no recording is using it,
clear it with `sudo systemctl reset-failed rezolus-record.scope`.

Record for a `--duration` (or until ctrl-c) rather than wrapping a command
with `-- <command>`: the wrapped command is the recorder's child, so it runs in
the same scope and its cost is counted with the recorder's.

### Output format

`record` writes a `.dendro` archive: separate acquisition groups with their
cadences and windows, one *recording* per endpoint. Groups whose members come
and go (threads, cgroups, CPUs) are stored one row per member. Rezolus agents
are streamed (5.21.0 or later) and Prometheus endpoints scraped, and one archive
can hold both; a Prometheus scrape gets an acquisition window spanning the HTTP
request and response. See [Streaming and scraping](#streaming-and-scraping).

A Prometheus series is stored as the exporter serves it: under its own name
(with any `:` replaced by `_`), with its own values, as floating-point numbers.
Its unit is written as the series' `unit` key: the unit its metric's
OpenMetrics `# UNIT` line names, or else the unit token its name ends in
before any `_bucket`, `_sum`, `_count` or `_total` (`_seconds` is
`seconds`, `_ms` is `milliseconds`, `_bytes` is `bytes`, `_kib` is
`kibibytes`, `_bits` is `bits`, and the rest of metriken-storage's
`prometheus_units::UNITS`). A `_count` or `_bucket` sample has no unit. The
metric catalogs (`/api/v1/metrics`, the WASM viewer's `metrics`) list it as
`unit`, and the viewer's charts scale by it: a `_seconds` histogram's
quantiles read seconds and are drawn as times. A histogram's bucket bounds
are stored as integers times a `scale` key, fixed by the unit for a time
(1e9 for seconds, 1e6 for milliseconds, 1e3 for microseconds, 1 for
nanoseconds) and otherwise the smallest power of 10, up to 1e9, that makes
every bound an integer (1e9, with the bounds rounded, when none up to 1e9
does); queries divide by it, so a quantile reads in the exporter's unit. A histogram query over series stored at different scales
is an error that says so. A recording whose Prometheus series are named
`..._nanoseconds` or `..._bytes` and carry `__prometheus_name__` holds them
in nanoseconds or bytes under that name, and a query by the exporter's name
does not find them. 5.x recorders stored a `_seconds` histogram's buckets in
nanoseconds under the exporter's name, with no `unit` key, and a chart reads
them as nanoseconds.

With no `-o` the recording goes to `rezolus.dendro`. The output path must end in
`.dendro`. rezolus 6.x writes no other format: an output ending in `.rez`,
`.parquet` or `.raw` (or in anything else), a `--format` other than `dendro`,
and `--separate` are refused as usage errors (exit 2), as are the same
settings in a `--config` file. A rezolus 5.x recorder (5.27.0 or later) still
writes `.rez`, parquet and raw, and `rezolus recording upgrade in.rez`
converts a `.rez` (or a parquet file, or a `.parquet.ab.tar`) into a
`.dendro`, which is the only format every other command opens.

The output path must not already exist — the recorder refuses rather than
truncate, since the archive is committed as it goes and has no staging file.
There is no `--force`.

When wrapping a command, rezolus passes its stdio straight through and exits
with the command's own status, so `rezolus record -o bench.dendro -- ./bench.sh &&
analyze bench.dendro` gates on the benchmark. Two substitutions: the
`--duration` cap exits 124 if it kills the command, and a recording failure
(a write error, an archive that could not be saved, or nothing recorded)
exits 1 whatever the command returned. An endpoint lost during the run (refused, or one whose rows
could not be recorded) is named at the end and does not change the exit
status.

A wrapped run is also marked in the recording: a `run_start` event when the
command spawns and a `run_end` event when its exit is observed, named by the
program alone. Pass `--record-command-line` to store the full argument list in
the `run_start` event's details, since arguments can carry paths or tokens you
may not want in a file you share.

### Tagging a recording

`-m/--metadata k=v` writes metadata on every recording in the archive. A
metadata key set this way outranks the value the producer reports, including
a Prometheus endpoint's HELP text as `descriptions`, and is kept when an agent
restarts. `producer_epoch`, `producer_epochs`, keys under `metriken.`,
`encoder` and `writer_sessions` are refused (exit 2).
`-l/--label k=v` tags the recordings inside the archive (`host` and `endpoint`
are added for you), every recording of the run alike:

```bash
rezolus record --url http://localhost:4241 -o out.dendro --label run=42
```

An A/B comparison is said with an `arm` label per recording, never with a
run-wide `--label arm=`, which would give an agent and a service of one run
the same arm. Give each endpoint of a concurrent A/B its own `arm=`
(`--endpoint http://a:4241,arm=baseline --endpoint http://b:4241,arm=experiment`),
or label two separate recordings when combining them (`recording combine
a.dendro b.dendro --ab baseline=a.dendro experiment=b.dendro -o ab.dendro`).
One recording per arm: one arm among unarmed recordings, two recordings
with the same arm, or more than two arms are refused by the viewer. A
recording without an arm in such an archive (an agent recorded beside two
arms of a service) is shown beside the comparison, in its own sections and
as a single capture.

`--label` applies to *every* recording the run produces, so in a multi-endpoint
run it cannot tell two endpoints apart — see below. An endpoint's `role=`
modifier is kept as the `role` key of that endpoint's recording metadata.

A recording's labels are the user's (`--label`, and `alias=`, `tier=`,
`service_kind=`, `arm=` and `host=` on its `--endpoint`), over the labels in
its producer's stream handshake, over what the recorder observed: `endpoint`,
the URL it recorded from, and `host` from a Rezolus agent's `/systeminfo`.
`alias=` names the recording; `source=` is its deprecated spelling and is
read as `alias=` (as are `--metadata source=` with `--url` and `--label
source=`), and a `source=` and an `alias=` that disagree are refused.
`tier=` labels the endpoint's role in a benchmark (`client`, `server`), and
`service_kind=` the role its producer runs in (`prefill`), which refines the
KPI template it takes. A recording has a `source` label only when its
producer declares one; the recorder infers none, and warns about an endpoint
that has neither an alias nor a `source`. A producer that declares its
identity in its handshake (a Rezolus agent does) also gives the recording `host` and
`__producer__`, which the viewer reads to show the built-in sections or find
a KPI template. Its metadata is its `--endpoint`'s `role=` (and `template=`
with `template_override=true`), over `--metadata`, over the handshake's
metadata, over what the recorder wrote: `template=` (as `service_queries`),
`sampling_interval_ms`, `transport`, and a Rezolus agent's `version`,
`systeminfo` and `descriptions`. A per-endpoint key beats the run-wide
`--metadata`. Each
recording keeps these as identity layers, which `recording metadata` and the
viewer's information panel read; the producer's epochs are entries in its
recorder layer. A producer that sends its `source` and version in its
handshake is therefore recorded under that name, with that version:

```bash
rezolus record --url http://loadgen:9090 -o run.dendro   # source and version from its handshake
```

When a Rezolus agent's metadata routes do not answer within the timeout, its
recording is added without what they give (`systeminfo`, `descriptions`, and
the `host` from `/systeminfo`), and a warning says so.

A recording of a Linux Rezolus agent identifies the host it came from: its
`systeminfo` holds the hostname, network interface names, drive serial
numbers, mount paths and device-mapper names. Consider this before sharing a
recording.

### KPI templates

The viewer shows a service's KPI section from the template its recording
carries: the `service_queries` key of the recording's metadata, a
`ServiceExtension` JSON (the format described under [Checks](#checks)). A
producer that serves `/metrics/stream` sends its own in the handshake, and
`record` keeps it (cachecannon and llm-perf send theirs from their next
releases). A scraped Prometheus endpoint has no handshake, so name a
template file on its `--endpoint`:

```bash
rezolus record --endpoint http://gpu-01:8000/metrics,alias=vllm,template=vllm.json -o run.dendro
```

In a `--config` file the same key is `template = "vllm.json"` in the
endpoint's `[[endpoints]]` entry. A relative path on `--endpoint` is read from
the working directory, and cannot contain a comma; a relative path in a
config file is read from the config file's directory. The file is read and
checked before the recording starts: one that cannot be read, is larger than
1 MiB, is not a `ServiceExtension`, or has a `unit_system` the viewer does not
know refuses the run (exit 2) and writes nothing, as `recording annotate
--queries` refuses it. The file is stored as written.

The viewer and `recording check` evaluate a template's queries against its
endpoint's recording only, so a query need not select by `source`; the
templates rezolus ships do not. On a streamed endpoint whose producer sends
its own template, the producer's is used: `template=` is a default, written
in the recording's recorder layer, beneath the producer's. The recorder logs
a warning saying so when it sees that handshake at startup. To use the file
over the producer's template, add `template_override=true`:

```bash
rezolus record --endpoint http://loadgen:9090,template=mine.json,template_override=true -o run.dendro
```

In a config file the key is `template_override = true`. The switch writes the
file in the recording's user layer. It is refused without `template=`, and
any value other than `true` or `false` is refused. Either way, `template=`
replaces a `--metadata service_queries=` value, which applies to every
recording, for that endpoint.

The templates rezolus ships in `crates/dashboard/templates/` (cachecannon,
llm-perf, vLLM, SGLang, Valkey and others) are a fallback: the viewer uses one
only for a recording that carries no template, matched by source name, and
`rezolus view --registry-templates` prefers them. For a producer that sends
its own template, the producer's copy is the one that is maintained, and
rezolus's copy serves recordings made before the producer sent one, so the two
need not match. For vLLM, SGLang and Valkey, which send none, the files there
are what `template=` is for.

### Several endpoints in one archive

An archive holds one *recording* per endpoint, so several endpoints can be
captured in a single invocation and land in one archive:

```bash
rezolus record --endpoint http://web-01:4241 --endpoint http://web-02:4241 -o fleet.dendro
```

An archive of several recordings from one run opens in the viewer as one
combined view: every series carries its recording's labels (`source`, `host`,
`--label`s), a template renders once per recording that carries it (two agents
show the built-in sections once per host, the second host's at routes ending
in `@<host>`), and every chart in a recording's sections reads only that
recording's sources (an Overview chart normalized by a service's throughput
also reads that service's recording). An expanded chart
(`#/<section>/chart/<id>`) lists those sources' uuids under Scope, below its
query: edit the list to read other sources, or Remove it to read every
recording. The edit applies to that view only: it is not written to the URL,
and the section's chart keeps its own scope. `rezolus view fleet.dendro
--baseline host=web-01 --experiment host=web-02` opens the same archive as an
A/B comparison. A/B is opt-in, never inferred from when recordings were taken:
recordings that carry an `arm` label open as a comparison, so a concurrent
A/B run records with intent,
`--endpoint http://a:4241,arm=baseline --endpoint http://b:4241,arm=experiment`
(`arm=` labels that endpoint's recording, over a run-wide `--label arm=`).
The comparison takes one recording per arm; every recording without an arm
(or, with `--baseline`/`--experiment`, every recording they do not name) is
shown beside it, its sections at routes ending in `@<key>` (its host, or
the labels that tell it apart), drawn as a single capture rather than a
third arm. Its system info and metadata are listed with the baseline's, and
when the baseline has no system metrics (two services compared) the page
opens on the comparison's first service section, else on the first beside
recording's overview.
Concurrent captures share the same time period; captures taken sequentially
can also differ in background load, not just the experimental change.

Each recording is identified by its label set. Every recording carries the
`endpoint` it was recorded from, and a Rezolus agent's carries its `host`, so
two endpoints of one run are already distinguishable; `--label` applies to
every recording alike and cannot name one. `alias=` on each endpoint names
it, and leaves the `source` its producer declares, which an older
cachecannon's or llm-perf's KPI template selects:

```bash
rezolus record \
  --endpoint http://localhost:4241,alias=redis \
  --endpoint http://localhost:4242,alias=valkey \
  -o ab.dendro
```

If two recordings end up with identical labels, the recorder warns at startup:
nothing downstream can tell them apart, and they will also seal their segments
in lockstep. Rezolus and Prometheus endpoints can coexist in one archive
(see [Output format](#output-format)).

### Archive durability

A `.dendro` is a SQLite container with incrementally committed samples and sealed
Parquet segments. Ctrl-c and SIGTERM interrupt the wait between samples and
finalize the still-open segments, rather than rewriting the entire recording.
There is no `.partial` staging file. After an unclean stop, inspect the archive's
completion status and retained time range before treating it as a complete run:

```bash
rezolus recording metadata -i out.dendro   # reports "not cleanly finalized"
```

For a file still being written, use `rezolus recording snapshot live.dendro -o
incident.dendro` to include committed data in SQLite's sidecar; copying only the
main file can miss recent samples.

`.rez` archives recorded by older releases, tar or SQLite, and `.parquet`
files are opened only by `rezolus recording upgrade old.rez`, which writes
`old.dendro`; every other command refuses them with that command.

### Detection

`record` decides per endpoint, before it creates the archive:

- A URL whose path is `/` or `/metrics/stream` is asked for its stream first.
  A stream handshake means the endpoint is streamed.
- Any other answer from the stream route (a 404 or 409, a content type that
  is not a stream, a 5xx, a timeout, no connection) asks the endpoint's
  `/status`, then its `/` page. A Rezolus agent is refused (below) unless the
  answer was a 5xx, a 408, a 429, a timeout or no connection, in which case
  it is retried each tick. Anything else that answered is scraped as
  Prometheus at `/metrics` once `/metrics` answers with a success, and
  retried each tick until then. When neither route answered, the endpoint is
  retried each tick.
- A URL with any other path (`http://host:9090/metrics`) is scraped at that
  URL.

`--endpoint url,protocol=stream` records the endpoint from its stream only and
never scrapes it (`rezolus` and `msgpack` are accepted for it too);
`protocol=prometheus` scrapes it only, at `/metrics` when the URL's path is
`/`. A producer needs no `/metrics/binary`: only a 5.x recorder reads it.

### Streaming and scraping

`record` takes each streamed endpoint from its replication stream
(`/metrics/stream`). The producer pushes one frame per `--interval`, carrying
only the acquisition groups it re-read since the last frame, stamped when the
producer sampled rather than when the recorder asked. A group of slots (per
task, per cgroup, per CPU) arrives keyed by occupant, and each occupant's
labels arrive when it appears on the connection, so a task starting or
exiting costs that task's labels rather than the group's whole member list.
The `.dendro` writes those labels into its occupant streams. An agent that
serves only the wide layout, where each change resends the group's member
list, is recorded all the same. A Prometheus endpoint cannot stream, so it is
scraped each tick, and one run can hold both kinds, each endpoint its own
recording:

```bash
rezolus record --url http://localhost:4241 -o run.dendro
rezolus record --endpoint http://agent:4241 --endpoint http://svc:9090/metrics,alias=svc -o run.dendro
```

There is no scrape path for a Rezolus agent. An agent that cannot serve the
stream — older than 5.21.0, when `/metrics/stream` shipped, a V2 agent, a
stream route that answers 404 or another refusal (a proxy that does not route
the path, or answers 401 or 403), or one whose handshake does not decode (a
replication protocol version mismatch names both versions) — is refused with
its version. At startup the run is refused (exit 1) before the archive is
created. An agent that comes up later and is refused is left out: the other
endpoints keep recording, the archive is finalized, and the exit status does
not change. When
no endpoint is left recording, a run with neither `--duration` nor a wrapped
command ends there; a `--duration` run or a wrapped command runs on to its
own end. At the end each refused
endpoint gets its own line, saying from when the archive has no rows for it.
Every refusal points at a rezolus 5.x recorder, which scrapes such an agent;
convert its `.rez` afterwards if you want a `.dendro`, or upgrade the agent:

```bash
# with a rezolus 5.x binary
rezolus record --url http://old-host:4241 -o run.rez
# with this one
rezolus recording upgrade run.rez
```

An agent serves its stream as `application/vnd.metriken.replication.v1+dendro`,
with the `x-metriken-frame-interval`, `x-metriken-update-floor` and
`x-metriken-layout` headers. Agents from 5.21.0 through 6.0.0-alpha.44 served
the same frames as `application/vnd.rezolus.replication.v1+dendro` with
`x-rezolus-*` headers, and `record`, `hindsight` and the live viewer accept
both. `record --stream` from 5.21.0 through 5.26.x, and `record` to `.dendro`,
`hindsight` and the live viewer from 6.0.0-alpha builds through alpha.44,
refuse a current agent's stream and name the content type they got. Drop
`--stream` (5.x), upgrade, or record that agent with a 5.x recorder to a `.rez`
or parquet, which scrape `/metrics/binary`.

An agent that is merely unreachable is retried each tick, as is one that
answers but whose stream fails to open with an error that can change (a 5xx,
408 or 429 from a proxy, a handshake that times out). A stream that drops mid-run, or that
produces no frame for the interval the agent serves plus the scrape timeout
(twice the interval, between 2 s and 10 s), is reconnected after one interval (at least a second), with the drop and the reconnect logged; rows between the two
are lost, as a failed scrape's are. An agent that comes back unable to serve
the stream (a 404, a wrong content type, a handshake that does not decode) is
refused as a late agent is: its recording stops with the rows it had and is
finalized, it is not retried, the other endpoints keep recording, and the exit
status does not change. A streamed endpoint is never switched to scraping.

A wrapped command (`-- <command>`) that exits on its own is followed by a wait
for each agent's frame stamped at or after the exit, at most one interval plus
the scrape timeout (twice the interval, between 2 s and 10 s), so the interval the command exited in is recorded even
when the agent's next frame is seconds away. Other stops (`--duration`,
ctrl-c) wait one interval, at most two seconds.

Streamed rows and the tick's scrapes go through one archive writer and are
committed together, once per tick.

A `.rez` recorded by a 5.x `record --stream` converts with `rezolus recording
upgrade`, its stream labels kept.

## Viewer

`rezolus view` runs a Rust HTTP server that reads recordings or streams a live
agent, evaluates PromQL queries, and serves the web dashboard. Run it locally
to keep processing on your machine. It supports A/B comparisons, diff heatmaps,
and quantile heatmaps. A remote agent must be reachable from the viewer server.

```bash
# open a recording
rezolus view run.dendro
# A/B compare two runs: combine them into one archive with each input's arm
rezolus recording combine baseline.dendro experiment.dendro \
    --ab baseline=baseline.dendro experiment=experiment.dendro -o ab.dendro
rezolus view ab.dendro
# one run of several endpoints opens as one combined view; name two
# recordings to compare them instead
rezolus view fleet.dendro --baseline host=web-01 --experiment host=web-02
# two one-recording archives are compared as given
rezolus view baseline.dendro experiment.dendro
# stream live from an agent
rezolus view http://localhost:4241
# upload-only mode (no file argument)
rezolus view
```

A live agent is recorded over its replication stream (`/metrics/stream`,
served by agents from 5.21.0 when `snapshot_format` is `"v3"`, the default)
into a temporary `.dendro` archive under the system temp directory, which
the view reads as it grows and which is deleted when the viewer exits. Save
capture downloads a copy of it as `rezolus-capture.dendro`.

A `.dendro` file that was not finalized when opened, such as a
running hindsight buffer or a `rezolus record` in progress, is followed: the
viewer reopens it and the page refreshes the current section every 5
seconds, as for a live agent. The page keeps its file-mode behavior:
the file name, the `from`/`to` range in a link, and A/B compare for a
two-recording archive, whose experiment charts are fetched again when the
experiment's range changes. When retention evicts the start of a zoomed
window, the window is cut to the new start, or reset to the full range when
none of it is left.

A `.dendro` writer bumps a heartbeat in the file every 5 seconds, whether or
not it has rows to write, and the viewer reads it on each reopen. How often
it reopens depends on what the heartbeat shows for the recordings it
follows:

- A writer is running: every 2 seconds, however rarely rows arrive. A
  recording sampled once a minute has each row read within 2 seconds of
  its write.
- No writer is running and each recording either has a stopped writer or is
  finalized. A writer reads as stopped when its heartbeat has not changed
  during 15 seconds (three heartbeat intervals) of the viewer reading it:
  the writer was killed, it is paused or blocked (Ctrl-Z, a stalled disk),
  or the file is a copy, such as a `rezolus recording snapshot` copy or a
  `cp` of a running archive. The wait doubles after each reopen that finds
  no new row, up to 60 seconds, and returns to 2 seconds if the writer
  beats again.
- Some recording has no heartbeat (a source whose writer did not record
  one) and no writer is running: every 2 seconds while rows
  arrive; after a reopen that finds no new row the wait doubles, up to 60
  seconds, and a new row sets it back to 2 seconds.

Following stops when the writer finalizes the file (`record` exits), when
the file is removed, or when another file is loaded in the page. It does not
stop because a writer has stopped or no rows arrive. Hindsight removes its
buffer when it exits on SIGTERM or SIGINT, without finalizing it; after
that, charts already loaded stay on the page, and data the page had not yet
read cannot be read. A finalized file is opened once and not reopened. An
archive in which two recordings have the same labels is not followed,
because a reopen finds each recording by its labels.

Prefer the terminal? Pass `--tui` to render in the terminal instead of the
browser — a curated live overview plus a drill-down browser of the same
sections. It works with a recording or a live agent URL (not upload-only
mode), and serves no HTTP, so `--listen` and the `--proxy-*` flags don't apply.
A/B compare remains browser-only.

```bash
# explore a recording in the terminal
rezolus view --tui run.dendro
# stream a live agent in the terminal UI
rezolus view --tui http://localhost:4241
```

Keys: `Tab`/`o` toggle overview ↔ browser, `j`/`k` move/scroll, `Enter`/`l`
open, `Esc`/`h` back, `[` / `]` change the time window, `r` refresh, `?` help,
`q` quit.

The same web dashboard is also available as a browser-only static site under
[`site/viewer/`](../site/viewer/), powered by the
[`crates/viewer`](../crates/viewer) WASM module. It runs the PromQL query engine
client-side, so uploaded recordings never leave the browser. A `.rez` or
`.parquet` upload of up to 640 MiB is converted to a `.dendro` in the browser;
a larger one, a combined 5.x parquet file or a `.parquet.ab.tar` is refused
with the command that converts it on your machine,
`rezolus recording upgrade FILE`.

### Aligning captures in a comparison

Two recordings rarely start at the same instant, so a comparison draws each
capture on a relative axis: `+0s` is that capture's anchor. By default the
anchor is the capture's recording start. The compare badge's **Align on**
menu lists every event kind any capture carries (a `run_start` written by
`rezolus record -- <command>`, or any kind added with `recording annotate
--event`); choosing one makes each capture's earliest event of that kind
its `+0s`, so two benchmark runs line up on the moment the benchmark
started rather than on when the recorder happened to start. A kind that
some captures lack is listed but not selectable, naming which ones lack it.
A capture whose saved anchor names an event its file does not carry is
drawn from its recording start, and the badge says so. The anchor rides in
the link as `anchor.<capture>=kind:<event kind>` (see below). Alignment
reads the events in each recording's file; an event added in the Notebook
counts only after it is saved into the recording. The diff views (the diff
heatmap, and the quantile diff) pair the two captures' cells by sample
step, shifting one capture by the whole number of steps between the two
anchors; when the anchors differ by a fraction of a step, no cells line up
and those views show the two captures side by side instead and say why.

### A baseline made of many recordings

With three or more captures open (a multi-recording archive, or one assembled
with `recording combine`), the compare badge's **Baseline** menu can switch
from a single capture to a family: every capture except the experiment
becomes one baseline, drawn as a band, mean ± kσ (the menu offers k of 1,
2 or 3; a link may carry any positive k) or min..max, with its mean as a
line, and the experiment as the one line over it. Each member is aligned
by its own anchor, resampled onto the first member's grid so each
contributes one value per bucket whatever its cadence, and the legend
names the member count. The family applies to the line overlays; the
per-CPU, per-cgroup and percentile split charts, and the heatmap views,
still draw one series per capture. This is the nightly-run
question: is tonight's run outside where the last twenty landed. The
setting rides in the link as `family=sigma:2` or `family=envelope`. The
band is a spread over runs, not the acquisition-window measurement band;
the two are never drawn on one chart.

### Linking to a view

A viewer URL reproduces the view it was copied from. The section lives in
the hash (`#/overview`, `#/cpu`, `#/cgroups`, `#/service/<name>`; a chart
expanded from its toolbar is `#/<section>/chart/<id>`); the time range, an
expanded chart's samples view, selectors and compare anchors live in the
query string, **before** the
hash, so a link pasted to a colleague opens at the same window with the same
filters. Parameters placed after the hash (`#/cpu?from=...`) are not read.
The viewer rewrites the query string as you zoom or change a selector, so
the address bar is always a link to what you see. Both the server viewer and
the static site read the same parameters; the static site adds `capture=`
for the file, and `compare=1`, which opens an archive of several
recordings of one run as an A/B comparison of its first two (the static
site's form of `rezolus view --baseline .. --experiment ..`; without it such
an archive is one combined view). Otherwise compare mode comes from what
was opened (two files, or an archive whose recordings carry `arm`), and the
`anchor.*` keys only apply then.

```text
http://127.0.0.1:4200/?from=2026-09-28T14:03:11.250Z&to=2026-09-28T14:05:40Z#/cpu
https://rezolus.com/viewer/?capture=demo.dendro&from=2026-05-10T00:36:00Z&to=2026-05-10T00:37:00Z&time=raw#/scheduler/chart/<id>
http://127.0.0.1:4200/?node=web-01&cgroup=/system.slice&cgroup=/user.slice#/cgroups
```

| Parameter | Value | Notes |
| --- | --- | --- |
| `from`, `to` | RFC 3339 UTC (`2026-09-28T14:03:11.250Z`) or Unix seconds (`1759068191.25`, fractions allowed) | Both required, `to` after `from`; clamped to the recording; ignored in live mode |
| `time` | `raw` | Opens an expanded chart (`#/<section>/chart/<id>`) with SHOW SAMPLES on: a point at each sample's own timestamp. Absent means the step grid. A section drops it |
| `node` | node name | Multi-node recordings; must exist in the recording |
| `gpu` | `vendor:id`, repeatable (`gpu=nvidia:0&gpu=nvidia:1`) | Filters the GPU section; a bare id when the sampler set no vendor |
| `cgroup` | cgroup name, repeatable | Selected cgroups on the cgroups section, one key per name |
| `instance` | instance id | A service's instance, scoped by the `#/service/<name>` in the hash |
| `anchor.<capture>` (`baseline`, `experiment`, or a named arm of a multi-recording archive) | signed integer milliseconds, or `kind:<event kind>` | Compare mode only; each key is independent and `0` (no shift) is absent. The value names the instant, measured from that capture's start, that is drawn at `+0s`: `anchor.experiment=1500` puts the experiment's 1.5 s mark at the axis origin, shifting its trace 1.5 s to the left. `anchor.experiment=kind:run_start` uses the earliest `run_start` event in that capture's file instead; a capture with no such event is drawn from its recording start and the compare badge says so |

Values are ordinary query-string values: a `/` may be written as is, and
anything else (`&`, `=`, spaces) percent-encoded as a browser would. A
parameter in the URL wins over what the browser remembered for that key;
keys the URL does not name keep their remembered values, and the address
bar is then rewritten to include them (a remembered compare anchor, for
one), so a copied link carries the effective view. Granularity, pinned
percentiles and the heatmap toggle are not carried. A value the recording
cannot satisfy (a node it does not have, a range outside it, `from`/`to` in
live mode, a cgroup it does not have on the cgroups section, or in compare
mode a cgroup no capture has) is dropped
with a warning in the browser console and the link is rewritten without
it. An expanded cgroup chart does not check its `cgroup` keys: a cgroup the
recording lacks draws nothing. A granularity change
resets the window and drops `from`/`to`. Loading a different file resets
the view and clears these keys; on the static site a link therefore needs
its `capture=`, since a file dropped onto the page starts fresh. Everything
else in the query string (`capture=`, `compare=`) is kept, re-encoded as a
browser would.

## Recording tools

`rezolus recording` inspects and transforms `.dendro` recordings; `upgrade`
brings any recording an earlier release wrote up to date, and converts the
`.rez` archives, `.parquet` files and `.parquet.ab.tar` A/B tarballs 5.x
wrote, which every other subcommand refuses with that command.
`parquet` remains a compatibility alias for the command. Check `rezolus recording <subcommand>
--help` for each one's flags.

- **Metadata** — inspect a recording: an archive's recordings, labels,
  metadata and tables.
- **Annotate** — embed service extension KPI definitions for custom viewer
  dashboards.
- **Check** — evaluate the checks a recording's KPIs carry and report a
  verdict per check. See [Checks](#checks) below.
- **Combine** — combine `.dendro` recordings into one `.dendro`, a recording
  per input recording, which the viewer
  opens as one combined view; `--ab` labels each input's recordings as the
  baseline or experiment arm of a comparison. Two inputs that are copies of
  one recording (a file and a snapshot of it, or two snapshots or hindsight
  dumps of one buffer) are one recording, which takes each metadata key
  (KPIs, systeminfo) from the first input that holds it, except events,
  which are both inputs' (an event with one id once, from the first input),
  and a note names which of the KPIs and systeminfo were edited
  differently and the input each is taken from; to compare two annotations
  of one recording, use `--ab`.
- **Convert** — turn a raw msgpack recording (`record -o out.raw` in 5.x)
  into a `.dendro`. The input may be plain or zstd-compressed; which one it is
  is detected from the file's contents, not its name.
- **Filter** — keep the named samplers (`--samplers`) or metrics
  (`--metrics`).
- **Upgrade** — bring a recording an earlier release wrote up to what this
  release writes.
  - A `.rez` archive (v1, v2 or v3), a `.parquet` file or a `.parquet.ab.tar`
    A/B tarball becomes a new `.dendro` (`<name>.dendro` beside it without
    `-o`). A tarball becomes two recordings labelled `arm=baseline` and
    `arm=experiment`, which the viewer opens as the comparison.
  - A `.dendro` is upgraded in place, or into a new file with `-o`: each
    sealed segment's index is rewritten as this release writes it, so the
    viewer opens a table from the indexes instead of reading every segment,
    and a table's first chart takes less time. One an earlier 6.0 build wrote
    is re-indexed without rewriting any segment's data. A 5.x `.dendro`
    (schema 4) is copied into the current layout and the copy renamed over
    it, which needs free space for one copy; 5.x cannot open the result. A
    current one is left as it is.
    A recording this release records is current, and so is the output of
    `filter --metrics`; a `snapshot`, `combine` or `filter` without
    `--metrics` of an older recording keeps its indexes and needs an
    upgrade. Upgrading in place is refused while another process has the
    file open (a viewer, a recording), and while it runs the viewer cannot
    open the file.
- **Snapshot** — copy an archive that is still being written consistently,
  including committed data in SQLite's sidecar, into a `.dendro`. Prefer this
  over copying an active file with `cp`.

On a recording with identity layers, `annotate --queries` (also spelled
`--template`) and `--systeminfo` append one user-layer entry by `annotate`:
the template is used over the one the recording's producer sent, which stays
in the producer layer. `--undo` removes the templates annotate set: the
template `record` wrote with `template_override=true`, if any, is used
again, else the producer's, else the recorder's `template=` default. A
producer's template cannot be removed from a layered recording; annotate a
template whose `kpis` is `[]` in its place, or open the recording with
`rezolus view --registry-templates`, which renders the registry's template
for a source the registry knows. On a recording without layers they set
and remove the metadata keys themselves.
`--add-events` and `--event` write the `events` key, which is outside the
layers, either way.

`annotate`, `filter` and `check --annotate` edit a `.dendro` in place (or a
copy, given `-o`). A recording read from several sources (one agent process
recorded twice, or a recording and a snapshot of it, combined) takes each
metadata key from the first source
holding it, so removing KPIs from one file with `--undo` does not remove
them from a combined recording whose other source still has them: annotate
the combined recording instead, which edits every source. A new output is
written in a directory beside it,
`.<output>.rezolus-staging.<pid>.<random>`, and appears only once it is
complete; it never replaces a file that exists, except an in-place `filter`
(which replaces its input) and `convert --force`. A command killed part way
leaves that directory behind, safe to delete.

```bash
rezolus recording metadata -i run.dendro
rezolus recording annotate run.dendro --queries ext.json
rezolus recording annotate run.dendro --event 'time=2026-09-28T14:03:11Z,kind=deploy,description=rollout'
rezolus recording annotate run.dendro --event 'time=2026-09-28T14:00Z,duration=90s,kind=warmup,description=warm-up'
rezolus recording check run.dendro --annotate
rezolus recording combine rezolus.dendro service.dendro -o combined.dendro
rezolus recording convert rezolus.raw.zst              # writes rezolus.dendro
rezolus recording filter run.dendro --samplers cpu_usage -o slim.dendro
rezolus recording snapshot live.dendro -o incident.dendro
rezolus recording upgrade run.dendro                    # a .dendro, in place
rezolus recording upgrade capture.rez -o capture.dendro
```

`convert` infers the sampling interval from the median gap between snapshot
timestamps; pass `--interval` to override it. It warns on stderr (without
failing) when the sampled gaps have no dominant cadence, or when they are closer
together than the whole milliseconds `sampling_interval_ms` can hold. A raw recording carries no
`systeminfo` or metric descriptions — the recorder fetches those from the
agent's `/systeminfo` and `/metrics/descriptions` endpoints while recording — so
supply them with `--systeminfo` / `--descriptions` if you saved them. A raw
snapshot stream never carried acquisition windows, so a converted recording
has no rate bands.

### Checks

A check is a threshold on a KPI. It lives on the KPI itself, as a `check`
object in the service-extension JSON that `recording annotate --queries`
embeds, so the recording carries what it is judged against. A complete file:

```json
{
  "service_name": "myservice",
  "aliases": ["my-service"],
  "service_metadata": {},
  "kpis": [
    {
      "role": "latency",
      "title": "p99 request latency",
      "query": "request_latency_seconds",
      "type": "histogram",
      "unit_system": "time",
      "check": {"above": 0.25, "quantile": 0.99, "for": "10s", "severity": "fail"}
    },
    {
      "role": "throughput",
      "title": "Request rate",
      "query": "sum(irate(http_requests_total[10s]))",
      "type": "delta_counter",
      "unit_system": "rate",
      "check": {"below": 100, "severity": "warn"}
    },
    {
      "role": "queue",
      "title": "Queue depth",
      "query": "queue_depth",
      "type": "gauge"
    }
  ]
}
```

The file: `service_name` is required; `producer`, `service_kind`, `aliases`
(other `source` names this template matches) and `service_metadata` are
optional. `producer` names the program whose recordings the template reads
(`service_name` when absent), and `service_kind` the role it is for when
that program runs in several: the built-in `vllm-prefill` template has
`"producer": "vllm"` and `"service_kind": "prefill"`. `view --category NAME`
compares two recordings through a category template (`"category": true`),
whose `members` name producers or registry templates (by name or alias),
and which takes one recording from each side; the built-in
`inference-library` has `vllm` and `sglang`, so it takes a `vllm-prefill`
recording as the `vllm` member. Each KPI needs `role`
(any word; it groups charts on the dashboard), `title` (keep it unique within
the file, since it names the check in the output and in events), `query`
(PromQL) and `type`, one of `gauge`, `histogram` or a counter kind
(`delta_counter`, `counter`); any other `type` is charted as a counter and
evaluated as written. `description`, `unit_system`, `subtype`, `percentiles`,
`subgroup`, `subgroup_description`, `full_width`, `denominator` and `check`
are optional. A KPI without `check` is a chart only. `unit_system` is one of
`time`, `bytes`, `bitrate`, `datarate`, `percentage`, `frequency`, `power`,
`count`, `rate`, `temperature` or `cores`; `recording annotate` refuses
any other. A `gauge` or `histogram` KPI whose `query` is a bare selector
(`name` or `name{...}`) is charted in the unit its series are stored in, so
a Prometheus `_seconds` histogram with `unit_system: time` reads as
seconds.

The check:

- Exactly one of `above` / `below` is the threshold, compared in the query's
  own unit (seconds for the histogram above, requests per second for the
  rate). The comparison is strict: a value equal to the threshold passes.
  A Prometheus `_seconds` histogram is stored in seconds, so 0.25 s is
  `0.25`. A 5.x recording stored its buckets in nanoseconds, where 0.25 s is
  `250000000`.
- `for` is the shortest run that counts (default `0s`, so one point is
  enough). Accepted forms: `500ms`, `10s`, `1m30s`, `2h`, `1d`, `1.5s`, or a
  bare number of seconds.
- `severity` is `fail` (default) or `warn`.
- `quantile`, in (0, 1], is required on a histogram KPI: its query names the
  raw histogram and the check evaluates `histogram_quantile(<quantile>,
  <query>)` itself, so leave `histogram_quantile` out of the query. On any
  other type `quantile` is an error.
- Unknown keys inside `check` are rejected, so a misspelled `for` cannot
  become a check that never fires.

`rezolus recording check <file>` runs every check over the whole recording
through the query engine, the same path `rezolus mcp query` uses, and prints
one line per check followed by a summary:

```
PASS          Queue depth low  above 10
FAIL          p99 request latency  p99 above 0.25 for 10s  [2026-09-28T14:03:11Z..2026-09-28T14:03:41Z, 3 windows]
2 checks: 1 passed, 1 failed, 0 warned, 0 indeterminate, 0 errors
```

Which checks run: the KPIs embedded in the recording; else the built-in
template whose `service_name` or `aliases` match the recording's `source`
metadata (the same lookup the viewer makes), or the templates in
`--templates <DIR>` in place of the built-in set. `--queries kpis.json` runs
that file's checks instead of either and writes nothing to the recording.

How a check is evaluated: the query runs on a grid of one point per step,
where the step is the recording's sampling interval capped at 1 s, and must
yield exactly one series (aggregate with `sum(...)` or add label matchers if
it yields several). A query that matches nothing is an error, not a pass.
Each point is classified against the threshold. Where a value carries an
acquisition-window band (`rate()`, `irate()`, histogram quantiles), the band
is compared rather than the point: `above` fires only when the whole band is
above the threshold and `below` only when it is entirely below. A point
whose band straddles the threshold, or a point interpolated across a span the
recording never observed, is neither, and is classified `INDETERMINATE`.

The run rule: a run is consecutive points that do not pass. A passing point
ends it, and so does a gap of more than 1.5 steps between points, because the
engine emits no point where the recording has no data and `for` must not
count time nobody observed. A run violates only if every point in it
violates; one indeterminate point makes the whole run indeterminate. This is
deliberate: splitting on the straddle would turn 60 s of violation with every
tenth point straddling into runs of 9 s and 1 s, none reaching `for: 30s`,
and report a pass; instead it is one 60 s `INDETERMINATE` window. The step
is the evaluation grid step or the series' own point spacing (the median gap
between its points), whichever is coarser: a 10 s sampler evaluated on a 1 s
grid yields one point per 10 s, each spanning its 10 s, so the 10 s between
them is not a gap, while a real hole still is. A run's span is
`last point - first point + step`, and the run is a window when
`span >= for`. A check with any violating window is `FAIL` (or `WARN` by
severity) even if it also has indeterminate windows, which the line then
counts beside it; with only indeterminate windows it is `INDETERMINATE`;
otherwise `PASS`.

Exit status: `2` if any check could not be evaluated or the command itself
failed; else `1` if any check with severity `fail` failed; else `0`. `WARN`
and `INDETERMINATE` never fail the run. A recording with no checks exits `0`
with a note on stderr.

`--json` prints the verdicts as an array with one object per check:
`recording` (the recording's labels), `title`, `query` (as
evaluated, so a histogram KPI's is wrapped in `histogram_quantile`), `check`
(as loaded, `for` as a duration string), `status` (`pass`, `warn`, `fail`,
`indeterminate`, `error`), `windows` and `indeterminate` (each entry has
`start` and `end` as RFC 3339, `start_ns`, `duration_ns` and `points`), and
`error` (present on `error` only).

`--annotate` writes each `FAIL`/`WARN` window into the recording as a range
event: `kind=check`, `timestamp` at the window start, `duration_ns` for its
span (so the event ends one step after the last violating point), the KPI
title as `description`, and `details` carrying the condition plus the check
JSON on a second line. That JSON is the version record: editing the template
later does not change what an old recording claims. The event id is a hash of
the title, the evaluated query, the condition and the window start, so
running the checks again overwrites a check event of the same id whose
content differs (a window that grew, or an event edited in the viewer),
adds nothing for one that did not change, and leaves a window that no longer
fires with its old event. Only a stored `kind=check` event is overwritten;
an event of another kind that carries the same id is kept.
The viewer draws these as shaded bands. On a multi-recording archive every
recording is checked and each line is prefixed with the recording's labels;
with `--annotate` each recording's events go into that recording only.
`--recording k=v` narrows the run, and the write, to one recording. With
`--json`, the annotation report goes to stderr so stdout stays one JSON
array.

## MCP Server

Exposes Rezolus recordings to LLM-based assistants over the Model Context
Protocol, with tools for querying metrics via PromQL, detecting anomalies, and
analyzing correlations — useful for AI-guided performance investigation. Runs as
a stdio MCP server or as one-shot CLI commands.

### Setup with Claude Code

```bash
rezolus mcp install                                    # user scope: every project
rezolus mcp install --scope project                    # this directory's .mcp.json
rezolus mcp install --dry-run                          # say what would be done
```

`install` registers this binary as the `rezolus` server through `claude mcp
add` and installs the `rezolus-mcp` skill (`~/.claude/skills/rezolus-mcp/` or
`.claude/skills/rezolus-mcp/`), which carries the workflow: describe the
recording and its metrics before querying, extract features before forming
hypotheses, the recording selector, and what to write back. In Claude Code,
`/mcp` lists the server and `/rezolus-mcp` loads the skill; `claude mcp list`
checks the connection from a shell. Re-running replaces the entry, which is
how the server's flags (`--allow-mutating` and `--viewer-url`, both accepted
by `install`) are changed. Without `claude` on `PATH`, project
scope writes `.mcp.json` directly and user scope prints the command to run.
A skill file that is not this skill, or a symlink, is never overwritten.
Claude Code resolves a server name local, then project, then user; when
another scope's `rezolus` entry would win, `install` says so and prints the
`claude mcp remove` command. A project-scope server is approved in Claude
Code the first time it opens in that directory.

```bash
rezolus mcp                                                  # stdio server
rezolus mcp detect-anomalies run.dendro              # anomaly detection
rezolus mcp query run.dendro "sum(irate(cpu_cycles[1m]))"
rezolus mcp query run.dendro "sum(irate(blockio_bytes[1m]))" \
    --start 2026-11-13T15:00:00Z --end 2026-11-13T15:30:00Z --above 5e8
```

A query is evaluated at the multiples of the step from `--start` to `--end`
(Unix seconds or RFC 3339, the end included); by default every second of the
recording, or a coarser whole-second step on a recording of more than a
million seconds. A query combining samplers of different cadence is evaluated
at the slower one's rows instead, and `histogram_quantile()` and the other
histogram functions without a stride argument give one point per row that
holds observations, wherever the step falls (a gauge histogram gives one per
step; `histogram_quantiles([q], h, STEP)` gives one per step). No point after
the recording's last row is returned. `--step` takes seconds or humantime such
as `10s`. `irate()` is the rate over one step, so a larger step also averages
over a longer interval. Each series prints min, max, mean, p50, p90 and p99
over its points that are not NaN (nearest rank); `--above VALUE` computes
them over the points strictly above VALUE, and prints how many there were.
When any series has more points than `--points` (default 200), the statistics
are followed by one line of JSON holding the whole result, in the form the MCP
`query` tool returns (below); `--above` prints no JSON.

The MCP `query` tool takes `start` and `end` (an RFC 3339 string or Unix
seconds as a JSON number) and `step` (a humantime string or seconds as a JSON
number). A matrix series with at most `points` points (default 200) is
returned with all its `values`. A longer series is returned as at most
`points` buckets `{t, min, lo, median, hi, max}`, with `decimated: true`,
`bucket_width` in seconds and `raw_points`, the series' point count. Each
bucket is `bucket_width` long and starts at a multiple of `bucket_width` from
the Unix epoch. `t` is that start (a bucket of one point has that point's
time). A point less than 1e-4 bucket widths before a boundary is counted in
the bucket after it. `lo` and `hi` are the quantiles given by `band` (default
`[0.25, 0.75]`). `unc_lo` and `unc_hi` are the median of the bucket's points'
uncertainty band lows and the median of their highs. Non-finite points are
left out of the buckets and counted in `nonfinite_points`. `points` has no
upper limit; a value at least a series' `raw_points` returns all its points.
When `summarize` is true the tool returns the statistics per series instead,
over every point, or over the points above `above` when that is given.

`extract-features` distills a whole recording into one deterministic, versioned
JSON record — the structured input for an AI-assisted bottleneck assessment,
rather than a series of ad-hoc queries. For every metric it reports summary
stats, noise classification, anomalies, regime shifts, and acquisition-window
uncertainty; alongside that it reports top cross-metric correlations, resource
rankings, and subsystem coverage. Requires a recording of at least 10 seconds:

```bash
rezolus mcp extract-features run.dendro
```

The six read tools are `describe_recording`, `describe_metrics`,
`extract_features`, `detect_anomalies`, `analyze_correlation`, and `query`.
CLI names use hyphens. For an investigation, describe the recording and metrics
first, confirm the source and time range, extract features, then query specific
hypotheses. Missing metrics are not zero, and correlations do not establish
causation.

### Write tools

The stdio server also writes, in two tiers decided by what a tool can
destroy. The additive tools are always on: the worst a wrong call does is add
an event.

- `add_event` marks an instant or a range in the recording. It takes
  `timestamp` (RFC 3339, or Unix seconds as a JSON number; a digit-only
  string is refused as ambiguous), `description`, and optionally `kind`,
  `duration` (`30s`, or seconds as a number), `details`,
  `node`, `instance` and `id`. `source` defaults to `mcp`, so agent-written
  events can be filtered or removed as a group later. The event lands through
  the same manifest update `recording annotate --event` uses and the viewer
  draws it on the next open. Adding an event whose `id` is already present is
  a no-op (a `kind=check` event replaces a stored check event with the same
  id, so a verdict that grew is rewritten); the reply carries the id (minted
  as `mcp:<uuid>` when not given).
- `run_checks` evaluates the recording's KPI checks, the `check` blocks that
  `recording annotate --queries` embeds, or a ServiceExtension object passed
  as `queries`, and returns every verdict with its violation windows and a
  summary. With `annotate: true` the windows are written into the recording
  as `kind=check` events, exactly as `rezolus recording check --annotate`.
- `viewer_link` builds a link that opens a running viewer at a `section` (or
  one `chart_id`) with the view state set: `from`/`to`, `time`, `node`,
  `gpu`, `cgroup`, `instance`, `family` and compare `anchors`, the same keys
  as "Linking to a view". `time: "raw"` requires `chart_id`. A service section is `service/<name>`. It opens
  nothing and reads no recording. The reply carries the hash fragment and
  the query string; with `viewer_url` in the call, or `rezolus mcp
  --viewer-url http://127.0.0.1:4200`, it carries a full URL to hand to the
  person. The address must be `http://` or `https://` with no fragment; one
  that already has a query (the static site's `?capture=demo`) gets the view
  keys appended to it.

The mutating tools can take another person's events out of a shared
recording, so they are off unless the operator starting the server says
otherwise:

```bash
rezolus mcp --allow-mutating
```

- `remove_events` drops events by `ids`, `kind` and/or `source` (every given
  field must match; `source: "mcp"` removes everything an agent wrote). An
  empty filter is refused, since clearing every event is `recording annotate
  --clear-events`, typed by a person.

Without the flag `remove_events` is neither listed nor callable; a call
answers with the flag's name. On a multi-recording archive, `add_event` and
`remove_events` need the `recording` selector below and refuse to write to
every arm; `run_checks` without a selector evaluates every recording and
gives each its own verdicts, as `recording check` does. A write edits a
`.dendro` in place, or a copy at `output`. Every tool refuses a `.rez` or
`.parquet` recording with the command that converts it, `rezolus recording
upgrade FILE`. The reply of a write carries the writer's report line.

### Multi-recording archives

An archive built from several endpoints (see "Several endpoints in one archive"
above) holds one *recording* per endpoint. With no selector, the tools read
the recordings of one run together, as the viewer does: every series carries
its recording's labels, so `sum by (host) (irate(cpu_usage[1m]))` answers per
host and a matcher (`cpu_usage{host="web-01"}`) selects one recording's series.
`extract-features`, whose record describes one recording, needs a selector,
and so does every tool on a comparison (recordings carrying `arm`).
`describe-recording` with no selector lists
what the archive holds and the flag that picks each one:

```
$ rezolus mcp describe-recording ab.dendro
ab.dendro holds 2 recordings with data (a multi-host or A/B archive):
  - alias=redis, host=web-01 (position 0)
    select with: --recording alias=redis
  - alias=valkey, host=web-01 (position 1)
    select with: --recording alias=valkey

Run any tool with one of the selectors above to analyze that recording.
```

Then pass `--recording key=value` (repeatable, ANDed) to any of the six
subcommands to analyze that one recording:

```bash
rezolus mcp query ab.dendro "sum(irate(cpu_cycles[1m]))" --recording alias=valkey
```

A selector must name exactly one recording: matching none or several is an
error that lists the candidates, never a guess at which one you meant. The
stdio server's tools, read and write alike, take the same selector as an
optional `recording` object instead of repeated flags, e.g.
`{"alias": "valkey"}`.


## HTTP endpoint (optional)


Hindsight can optionally expose an HTTP endpoint for remote buffer management.
Enable it by adding a `listen` address to the configuration:

```toml
listen = "127.0.0.1:4242"
```

Available endpoints:

- `GET /status` — returns buffer status: the time range actually retained, rows
  and segments per sampler, on-disk size, and whether retention has started
- `GET /dump` — downloads the buffer as an archive, in the buffer's format
- `POST /dump/file` — writes the buffer to the configured output file

The `/dump` and `/dump/file` endpoints support query parameters for time
filtering. An archive segment is an immutable parquet blob, so a filtered dump
keeps any segment overlapping the range rather than splitting one: you may get
a little more than you asked for, and `/dump/file` reports the span it actually
wrote.

| Parameter | Description                             | Example                       |
| --------- | --------------------------------------- | ----------------------------- |
| `last`    | Relative time range                     | `?last=5m`                    |
| `start`   | Start time (Unix timestamp or RFC 3339) | `?start=2024-01-01T12:00:00Z` |
| `end`     | End time (Unix timestamp or RFC 3339)   | `?end=2024-01-01T13:00:00Z`   |

Examples:

```bash
# check buffer status
curl http://localhost:4242/status

# download last 5 minutes as a .dendro archive
curl -o dump.dendro "http://localhost:4242/dump?last=5m"

# download a specific time range using RFC 3339 datetime
curl -o dump.dendro "http://localhost:4242/dump?start=2024-01-01T12:00:00Z&end=2024-01-01T13:00:00Z"

# trigger a dump to the configured output file
curl -X POST http://localhost:4242/dump/file
```


## Source-build capture helper

After installing the [build prerequisites](installation.md#build-prerequisites),
run these commands from the repository root:

```bash
cargo build --release
sudo scripts/rezolus-capture --rezolus ./target/release/rezolus --duration 60s
```

The helper starts an agent if necessary, records it with one `rezolus record`
into `capture.dendro` in the output directory (`--output-dir`, default `.`),
and launches the viewer on it. Its default agent config is
`config/agent.toml`; use `--agent-config` if you run it elsewhere. For service
metrics, pass paired `--endpoint` and `--source` flags: each endpoint becomes
its own recording in the archive, labelled `alias=<NAME>`, beside the agent's
`alias=rezolus`. `--command` records for the lifetime of the command
(`rezolus record -- <command>`), and `--pid` until that process exits. Run
`scripts/rezolus-capture --help` for its full options.

## Docker

```bash
docker run --rm -it --privileged \
  -p 8080:8080 -v "$(pwd)/data:/data" \
  ghcr.io/iopsystems/rezolus:latest \
  rezolus-capture --duration 60s
```

See [Docker usage](../docker/README.md) for system and service captures.
