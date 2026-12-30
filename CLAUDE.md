# CLAUDE.md

This file provides guidance to Claude Code (claude.ai/code) when working with code in this repository.

## Project Overview

Rezolus is a high-resolution systems performance telemetry agent written in Rust that uses eBPF for low-overhead instrumentation on Linux. It collects detailed metrics across CPU, scheduler, block IO, network, system calls, and container-level performance.

## Build Commands

```bash
# Build (debug)
cargo build

# Build (release)
cargo build --release

# Run tests
cargo test

# Run specific test
cargo test test_name

# Run tests for a specific package
cargo test -p package_name

# Run pure-JS viewer tests (compare-math, selection-migration) — no
# bundler, no jsdom, just node's built-in test runner. The --import hook
# resolves imports of charts/ to the metriken-charts crate's assets.
node --import ./tests/support/charts.mjs --test tests/*.mjs

# Format code (runs rustfmt and clang-format on .c/.h files)
cargo xtask fmt

# Lint
cargo clippy

# Dump dashboard JSON for inspection/debugging
cargo run -p dashboard                  # print to stdout
cargo run -p dashboard -- output_dir/   # write files to directory

# Developer mode build (serves viewer assets from disk; the page reloads when one changes)
cargo build --features developer-mode

# Print a counter's stored rows from a COPY of an archive (PromQL refuses a bare counter)
cargo run -p rez --example dump_counter -- copy.dendro cpu_usage id=0

# Build the WASM viewer for the static site (outputs to site/viewer/pkg/,
# and copies the metriken-charts chart assets into site/viewer/lib/)
./crates/viewer/build.sh
```

### Chart modules

The chart modules (`/lib/charts/`, `/lib/charts.css`) are the metriken-charts
crate's `assets/`, in iopsystems/metriken; rezolus has no copy. To change one,
edit it in a metriken checkout and add an uncommitted
`[patch.crates-io] metriken-charts = { path = "<metriken>/metriken-charts" }`
to `Cargo.toml`; the checkout's version must satisfy the workspace's
`metriken-charts` requirement, or cargo ignores the patch with a warning.
When the checkout's version differs from the one in `Cargo.lock`, `cargo build`
keeps the locked version and records the patch as `[[patch.unused]]`; run
`cargo update -p metriken-charts` to switch the lock to the checkout.
`build.sh` and `tests/support/charts.mjs` read `cargo metadata --locked`, so
they use whichever version the lock names. Commit neither the `[patch]` nor
the `Cargo.lock` change. `cargo run --features developer-mode -- view …` then
serves the edited files from disk and reloads the page when one changes.
`node --import ./tests/support/charts.mjs --test tests/<file>.test.mjs` tests
against them; without `--import`, an import of `charts/` fails with
`ERR_MODULE_NOT_FOUND`. `./crates/viewer/build.sh` copies them into
`site/viewer/lib/` for the static viewer. The change lands in metriken first,
and rezolus takes it by updating `Cargo.lock`.

## Running Modes

```bash
# Agent (default) - requires sudo for eBPF on Linux
sudo target/release/rezolus config/agent.toml

# Exporter - Prometheus-compatible metrics endpoint
sudo target/release/rezolus exporter config/exporter.toml

# Recorder - capture metrics to a .dendro archive (the only format 6.x writes)
target/release/rezolus record                                                           # localhost:4241 -> rezolus.dendro
target/release/rezolus record --url http://localhost:4241 -o out.dendro --label run=42  # per-sampler archive
target/release/rezolus record --endpoint http://a:4241,arm=baseline --endpoint http://b:4241,arm=experiment -o ab.dendro  # a concurrent A/B: arm= labels that endpoint's recording
target/release/rezolus record --endpoint http://web-01:4241 --endpoint http://web-02:4241 -o fleet.dendro  # one recording per endpoint
target/release/rezolus record --endpoint http://host:9090/metrics,alias=llm-perf -o out.dendro
target/release/rezolus record --endpoint http://agent:4241 --endpoint http://svc:9090/metrics,alias=svc -o run.dendro  # agent streamed, Prometheus scraped, one archive
target/release/rezolus record --endpoint http://gpu:8000/metrics,alias=vllm,template=vllm.json -o run.dendro  # KPI template into that recording's service_queries
#   template= (TOML: template = "FILE") is read and checked in RecordingConfig::from_args (EndpointConfig::load_template ->
#   parquet_tools::annotate::load_queries: ServiceExtension + check_unit_systems), refused with exit 2 before recording;
#   endpoint_spec puts it in the spec's default_metadata (recorder layer), beneath a streamed producer's handshake
#   service_queries; with template_override=true it goes in the spec's metadata (user layer), over it.
#   A producer can send its own template in the handshake (cachecannon and llm-perf do from their next releases);
#   crates/dashboard/templates is the fallback for recordings without one and the source of template= files for
#   vLLM/SGLang/Valkey. A config file's relative template = is read from the config file's directory; load_queries
#   refuses a file over 1 MiB (MAX_DASHBOARD_BYTES), for annotate --queries too.
target/release/rezolus record -o bench.dendro -- ./bench.sh   # record for the command's lifetime; writes run_start/run_end events
#   (program name only; --record-command-line adds the full argument list)
# Detection by stream (metriken_recorder::detect, the generic half; src/recorder/agent_probe.rs,
# rezolus's Probe hook): a URL whose path is / or /metrics/stream is asked for its stream first;
# a handshake means streamed. Any other answer goes to the hook's not_streamable(url, At, StreamAnswer)
# -> Verdict: it identifies a Rezolus agent by /status, else the / banner; an agent is Pending on
# a 5xx/408/429/timeout/no connection and refused otherwise (`unstreamable_agent`); neither route
# answering is Pending; anything else that answered is scraped as Prometheus at /metrics once
# /metrics answers 2xx (Pending until then). Late detection and enrich run on spawned tasks. Any
# other path is scraped at its URL. protocol=stream (also rezolus, msgpack) streams only,
# protocol=prometheus scrapes only. /metrics/binary is not read. Identity (metriken-recorder's):
# layers (metriken-recorder 0.8): labels user (--label, alias=, tier=, service_kind=, arm=, host=;
# source= read as alias=) > handshake labels >
# recorder (endpoint = the URL; the hook's host from /systeminfo); no source is inferred; a handshake
# producer identity or the hook's producer_name gives __producer__; metadata endpoint
# role= (template= with template_override=true) > user --metadata > handshake metadata > recorder
# (template= as service_queries, sampling_interval_ms, transport, the hook's version, systeminfo, sampler_status,
# descriptions); epochs are recorder-layer entries; --metadata
# producer_epoch(s)= and metriken.* keys are refused, and a pinned key survives a restart and a
# scrape's HELP text. The startup enrich runs concurrently
# per streamed endpoint, bounded by the scrape timeout (warning on fallback); a late activation's
# enrich runs on its own task (EndpointStatus::Activating) and the recording is added on the
# first tick after it returns. Restarts add a recorder entry (the hook's reply) and a producer entry
# (the new handshake); the handshake's keys outrank the hook's, and the fold unions descriptions.
# The output must end in .dendro (default
# rezolus.dendro); -o ending in .rez/.parquet/.raw or anything else, --format other than dendro
# (a hidden flag kept so `--format dendro` still parses) and --separate (hidden) are refused in
# src/recorder/config.rs (`check_output`, `check_format`, `refuse_separate`) with exit 2,
# naming a 5.x recorder (`RELEASE_5X` "or later", src/recorder/mod.rs) and quoting the path as given
# (-o, positional OUTPUT, or the config file's output). The same for a --config
# file's output/format/separate. Any number of endpoints, rezolus or Prometheus, each its own
# recording in one archive. A Prometheus scrape becomes one acquisition group per target
# (`prometheus/scrape`), windowed by the real HTTP round trip.
# Also: --metadata key=value (repeatable, every recording), --label key=value (repeatable;
# host/endpoint added), --interval, --duration; an endpoint's role= is its recording's
# `role` metadata key.
# Every streamed endpoint is recorded from /metrics/stream and every Prometheus endpoint scraped
# (src/recorder/mod.rs `run`, over metriken-recorder's `detect` and `Recorder`); both feed one
# ArchiveWriter, one commit per tick. A streamed endpoint is never switched to a scrape. There is no scrape path
# for an agent: one that cannot serve the stream (older than 5.21.0, V2 agent, 404/409/foreign content type, handshake that does not decode) is refused
# with its version, pointing at a 5.x recorder (`unstreamable_agent`). At startup that is
# before the archive exists (exit 1); an agent that comes up later, or is refused on a
# reconnect, is marked Refused and left out from then on (a reconnect keeps the rows it had),
# the rest finalize, and the exit status does not change (`Event::Refused`, then `refusal_summary`). An
# endpoint whose rows cannot be encoded, staged or decoded stops alone (`Event::SourceFailed`,
# then `failure_summary`), likewise. Exit 1 is for a run that could not start, an
# archive that could not be written or saved (`Event::Failed`, a `finish` error), or nothing
# recorded (`Summary::discarded`). An unreachable agent (or a 5xx/408/429 /
# handshake timeout) is retried each tick, and a stream that drops (or goes silent for the
# interval the agent serves plus the scrape timeout) is reconnected after one interval, at least
# a second. The stream interval is negotiated: an --interval below the agent's TTL is served,
# and recorded, at the TTL. A wrapped command that
# exits on its own waits for each agent's frame stamped at or after the exit (bounded by
# interval + scrape timeout). When no endpoint is left recording (`Event::NoneRecording`), a run
# with neither --duration nor a wrapped command ends; the others run to their own end. Each
# refused or failed endpoint gets a line.
# Groups of slots arrive in the long layout (/metrics/stream?layout=long: values keyed by
# occupant, each occupant's labels once on <group>/occupants; metriken_storage::StreamDecoder
# and SourceRecorder::stage_streamed); other groups carry their schema when it changes. An
# agent that serves only the wide layout is recorded through the same decoder. The agent sends
# no index frames.
# The agent serves the stream through metriken-exposition's StreamSubscription, as
# application/vnd.metriken.replication.v1+dendro with x-metriken-frame-interval,
# x-metriken-update-floor and x-metriken-layout (WIRE_NAMES). Recorder, hindsight and the
# live viewer also accept the vnd.rezolus / x-rezolus-* names that agents 5.21.0 through
# 6.0.0-alpha.44 serve (src/recorder/stream.rs ACCEPTED_WIRE_NAMES); 5.x `record --stream`
# and 6.0-alpha consumers through alpha.44 refuse a current agent's stream by its content type. --stream was
# removed before 6.0.0 (clap's unknown-argument error).

# Viewer - web dashboard for .dendro recordings, live agents, or upload mode
target/release/rezolus view out.dendro [--listen ADDR]              # archive: one run's recordings = one combined view
target/release/rezolus view a.dendro b.dendro                       # two-file A/B: each a one-recording .dendro
target/release/rezolus view fleet.dendro --baseline host=web-01 --experiment host=web-02  # pick two arms
#   Every input (file, upload, URL load, attached experiment, the WASM viewer) is opened as a .dendro: a .rez,
#   .parquet or .parquet.ab.tar is converted to one when it is opened. The server converts with `recording
#   upgrade`'s converter into a temporary directory (src/viewer/legacy_load.rs; removed when `run` returns, from a
#   panic hook `run` chains, by `exit_viewer` and by the ctrl-c handlers). The WASM viewer
#   converts in memory (rez::legacy::to_dendro_bytes) a .rez or a single-source .parquet of at most
#   MAX_CONVERT_BYTES (640 MiB; the wasm32 heap peaked at 4.5-5.2x the file) and says so in a notice; a larger file,
#   a combined 5.x parquet and a .parquet.ab.tar are refused with `rezolus recording upgrade FILE`. The experiment of a two-file comparison is one recording; the baseline is one
#   recording on the command line, and in an upload or the WASM viewer may also be an archive shown as a
#   comparison (the experiment replaces its arm; Save as Report is then refused). Anything else is refused with the combine /
#   describe-recording / view --baseline --experiment commands (rez::container::one_recording_hint).
target/release/rezolus view http://localhost:4241 [--listen ADDR]   # live agent connection
target/release/rezolus view [--listen ADDR]                         # upload-only mode (no file)
target/release/rezolus view --tui out.dendro                        # terminal UI (recording or live agent; not upload-only)
target/release/rezolus view --tui http://localhost:4241             # terminal UI, live agent
target/release/rezolus view out.dendro --registry-templates          # built-in KPI templates over the recording's own
#   A source's KPI template is its metadata's `service_queries` (a dendro source's metadata),
#   ahead of the built-in registry, which is consulted only for a source without one; --registry-templates
#   inverts that for sources the registry knows. Shared lookup: crates/dashboard/src/source_templates.rs
#   (both shells; WASM: WasmCaptureRegistry::set_prefer_registry_templates, no site UI). `dashboard` is the section template for the built-in
#   sections: a Rezolus agent sends it in its stream handshake (src/agent/exposition/http/mod.rs `handshake_metadata`,
#   revision `rezolus <version>`), dendro sources keep it, and both viewers expand it (<= 1 MiB and it parses) or the
#   embedded one (crates/dashboard/src/rezolus_template.rs); --registry-templates picks the embedded one here too.

# Hindsight - rolling .dendro buffer for incident analysis (an output not ending in .dendro is refused)
target/release/rezolus hindsight config/hindsight.toml

# Recording tools - file operations on .dendro recordings
target/release/rezolus recording metadata -i run.dendro               # recordings, labels, tables + cadence
target/release/rezolus recording metadata -i run.dendro --json
# Only `upgrade` opens a legacy file (.rez v1/v2/v3, .parquet, .parquet.ab.tar); every other subcommand
# refuses one with `<program> recording upgrade FILE` (rez::container::{Container, not_dendro, require_dendro}).
# A .dendro is edited in place, or copied to -o first (src/parquet_tools/legacy.rs `edit_target`).
target/release/rezolus recording annotate run.dendro --queries ext.json   # embed KPIs into each recording
target/release/rezolus recording annotate run.dendro --event 'time=2026-05-12T15:23Z,kind=deploy,description=rollout'
target/release/rezolus recording check run.dendro                     # evaluate the KPI checks the recording carries; exit 1 on FAIL, 2 on ERROR
target/release/rezolus recording check run.dendro --queries kpis.json --json   # checks from a file instead, verdicts as JSON
target/release/rezolus recording check fleet.dendro --recording host=web-01 --annotate  # one recording; write FAIL/WARN windows as kind=check events
# A check is `"check": {"above"|"below": <n>, "for": "10s", "severity": "fail"|"warn", "quantile": 0.99}` on a KPI
# (crates/dashboard/src/service_extension.rs). Values with an acquisition band are compared by the band; a
# straddle is INDETERMINATE, which never fails. See docs/journal/2026-09-28-checks-with-verdicts.md.
target/release/rezolus recording convert rezolus.raw.zst               # raw msgpack -> .dendro (writes rezolus.dendro)
target/release/rezolus recording convert rezolus.raw -o out.dendro --interval 250ms
# convert auto-detects zstd by magic bytes; interval is inferred from snapshot timestamps unless --interval
# is given; -m/--metadata key=value tags the source (`source` also labels it); --force overwrites an existing
# output. Raw input only; MsgpackToArchive (metriken-storage `convert`).
target/release/rezolus recording combine web-01.dendro web-02.dendro -o run.dendro   # one archive, a recording per input recording (opens combined)
target/release/rezolus recording combine a.dendro b.dendro --ab baseline=a.dendro experiment=b.dendro -o ab.dendro  # A/B: stamps arm on each input's recordings
target/release/rezolus recording combine two.dendro --ab baseline=0 experiment=1 -o ab.dendro   # one archive input: arms by position
# combine takes .dendro inputs, each copied with dendro's copy_sources_into_as_copies (live tail sealed, uuids kept,
#   except that a source the output already holds -- a file and a snapshot of it, two dumps of one buffer -- is kept
#   under a fresh uuid with the one it copies as its `origin`, and metriken-storage reads it as a copy of that
#   source, so they are one recording); one file given twice is refused (combine.rs `refuse_one_file_twice`). Every
#   other copy (snapshot, filter, -o edits, upgrade -o, Save as Report) copies the same way, so an archive with two
#   sources under one uuid (written before 6.0.0-alpha.169) copies too.
#   Any output but a
#   new .dendro is refused (the 5.x parquet row-merge, .parquet.ab.tar, .rez), as are --pinned, --category and
#   --bypass-time-check. A conflicting existing arm is refused before copying, naming the input; the viewer
#   fills the slots by arm value (dashboard::combined::arm_slots): one recording per arm, every other shown
#   beside (dashboard::dashboard::add_beside_sections).
target/release/rezolus recording filter run.dendro --samplers cpu_usage,scheduler -o slim.dendro   # keep those samplers' streams
target/release/rezolus recording filter run.dendro --metrics cpu_usage,cpu_frequency                # in place: keep every series of those metrics
target/release/rezolus recording filter run.dendro --metrics 'task_ops{comm="nginx"}' --metrics mem_free -o slim.dendro  # union of series matching PromQL selectors or bare names
target/release/rezolus recording filter run.dendro --metrics-file kpis.txt -o slim.dendro  # one selector per line; skips blanks/# comments; combines with --metrics; prunes long rows and occupants
target/release/rezolus recording upgrade old.rez                      # any .rez (v1/v2/v3) or .parquet -> old.dendro
target/release/rezolus recording upgrade in.parquet -o out.dendro     # (metriken-storage to_dendro::convert_path; --to v3 is refused)
target/release/rezolus recording upgrade ab.parquet.ab.tar            # A/B tarball -> two recordings, arm=baseline/experiment
#   (src/parquet_tools/ab_tarball.rs; the tarball's aliases and category are not carried over)
target/release/rezolus recording snapshot live.dendro -o incident.dendro   # complete copy of an archive still being written
target/release/rezolus recording upgrade run.dendro   # a .dendro, in place: rewrite sealed segments' names indexes (schema 4 is copied into the current layout first; refused while open elsewhere)
# A parquet upgraded to .dendro gets the window [timestamp, timestamp + duration] from its duration column (metriken-storage
# to_dendro DurationWindows), so it has a rate band; one with no duration column is WINDOWLESS (no band). One upgraded from a
# combined 5.x parquet file (parquet combine, or record with several endpoints and parquet output; a .rez written by 5.x
# record was not rounded) has row timestamps rounded to the interval and one input's duration for every host: its rates
# are off by the real minus the stored spacing and its band is not a bound.

# MCP - AI analysis server or CLI commands
# Status - agent health check (exits 1 if any sampler is degraded/failed/pmu-limited)
target/release/rezolus status                       # defaults to http://localhost:4241
target/release/rezolus status web-01                # bare host/host:port is normalized
target/release/rezolus status --json

target/release/rezolus mcp                                                    # stdio server
target/release/rezolus mcp install [--scope user|project] [--dry-run] [--no-skill] [server flags]
#   registers the server with Claude Code via `claude mcp add` (project scope writes .mcp.json
#   when `claude` is absent) and installs the rezolus-mcp skill (src/mcp/skill/SKILL.md,
#   embedded; replaced only when the file there is ours). src/mcp/install.rs.
target/release/rezolus mcp describe-recording run.dendro                   # describe recording
target/release/rezolus mcp describe-metrics run.dendro                     # list all metrics
target/release/rezolus mcp detect-anomalies run.dendro                     # exhaustive anomaly detection
target/release/rezolus mcp detect-anomalies run.dendro "cpu_usage"          # targeted anomaly detection
target/release/rezolus mcp query run.dendro "sum(irate(cpu_cycles[1m]))"     # PromQL query
target/release/rezolus mcp query run.dendro "sum(irate(blockio_bytes[1m]))" --start 2026-11-13T15:00:00Z --end 2026-11-13T15:30:00Z --step 1s --above 5e8
# --start/--end: Unix seconds or RFC 3339 (default: the recording's span, end included); --step: seconds or
#   humantime (default 1s, coarser on a recording of more than a million seconds); points at multiples of step
#   (except cross-cadence: the slower sampler's rows; unstrided histogram functions: one per row), irate() over one step;
#   each series prints min/max/mean/p50/p90/p99 (nearest rank), over the points strictly above --above when given.
#   --points N (default 200): when any series has more than N points, the statistics are followed by one
#   compact JSON line of the whole result (crates/dashboard/src/display_json.rs encode_query_json): a series
#   over N as at most N buckets {t,min,lo,median,hi,max} with decimated:true, bucket_width in seconds and
#   raw_points, every other series with all its values; non-finite points are left out of the buckets and
#   counted in nonfinite_points. When none is over N, only the statistics. --band LO,HI sets lo/hi (default
#   0.25,0.75). Statistics use every point; --above prints no JSON. The MCP query tool takes points (no upper
#   limit; >= raw_points returns every point) and band:[lo,hi], and returns that JSON for any matrix.
#   src/mcp/window.rs, shared with the MCP query tool (start/end/step; summarize=true [+ above] returns
#   resultType "summary" with those statistics per series instead of the points). window::query asks the engine
#   for the part of the window the recording covers (from the step grid point at or before the covered part's
#   start when that part is one instant) and drops points outside [start, end]; the engine reads the rows
#   after that end a point at it needs (metriken-query 0.50.3: each series' next row for a grid
#   rate()/irate(), and for the strided histogram functions the rows until the windows at the end are
#   closed, except in the cases its crate docs list). Points after the recording's last row are dropped too.
# query prints an acquisition-window uncertainty band [lo, hi] beside rate()/irate()/increase() values
# and bool comparisons of them (scalar ops scale the band, e.g. rate(x)*k; series-op-series combines
# both operands' bands by interval arithmetic; other non-histogram queries have no band to show)
target/release/rezolus mcp analyze-correlation run.dendro "metric1" "metric2"
target/release/rezolus mcp extract-features run.dendro            # structured feature record (JSON)
target/release/rezolus mcp describe-recording multi.dendro             # lists the recordings + their selectors, not an error
target/release/rezolus mcp query multi.dendro "sum(irate(cpu_cycles[1m]))" --recording alias=redis  # pick one recording
# --recording key=value (repeatable, ANDed) is on all six subcommands, and the stdio server's
#   tools take an optional recording object, e.g. {"alias": "redis"}, same semantics (source=X also matches alias or __producer__ X);
# it must name exactly one recording: none or several is an error listing the candidates, never a
#   first match. With no selector, an archive of one run is read combined (crate::viewer::opens_combined;
#   series carry their recording's labels); extract-features and a comparison (arm) need one.
# The stdio server also has write tools with no CLI form, in tiers by what they can destroy:
#   add_event (an instant or range event, source=mcp by default, id returned) and run_checks
#   (KPI checks -> verdicts JSON; annotate=true writes them as kind=check events) are always on;
#   remove_events (by ids/kind/source, empty filter refused) needs `rezolus mcp --allow-mutating`
#   and is otherwise neither listed nor callable. add_event/remove_events refuse a multi-recording
#   archive without a selector (never stamp every arm); run_checks without one evaluates every
#   recording, as the CLI does. timestamp/duration: RFC 3339 or humantime strings, or numbers in
#   seconds; digit-only strings are refused as ambiguous. Handlers: src/mcp/server.rs; the write
#   path is parquet_tools::events::{add_events_selected, remove_events_selected} over the annotate
#   writer, whose report line the reply carries. A .dendro is edited in place, or copied to
#   "output" first; a legacy input is refused with the upgrade command. Each write first drops the server's cached readers of its input and output, since
#   dendro will not open for writing an archive a reader holds.
#   viewer_link (src/mcp/link.rs) formats the url_state.js wire form (fragment + query;
#   full URL with `--viewer-url` or a viewer_url argument), pinned to the JS parser by
#   tests/viewer_link_parity.test.mjs.
```

## Architecture

### Operating Modes

The binary operates in seven modes via subcommands:

1. **Agent** (`src/agent/`) - Default. Collects system metrics via samplers.
2. **Exporter** (`src/exporter/`) - Pulls from agent's msgpack endpoint, exposes Prometheus metrics.
3. **Recorder** (`src/recorder/`) - Writes metrics to a `.dendro` archive, the only format 6.x writes, through metriken-recorder's `Recorder` (metriken's `docs/journal/2026-10-12-metriken-recorder.md`): detection, the stream and scrape transports, restart metadata, the tick and the archive are the library's, and `src/recorder/mod.rs` is the CLI, the wrapped command, signals, exit codes and messages. Detects each endpoint by stream (`metriken_recorder::detect`, with the Rezolus `Probe` hook in `agent_probe.rs`): producers serving `/metrics/stream` are streamed and Prometheus endpoints scraped, an agent that cannot stream is refused, pointing at a 5.x recorder, and a streamed producer's `source`, labels and metadata come from its handshake, above the hook's and below the user's. Defaults to `rezolus.dendro` when no `-o` is given; any output not ending in `.dendro`, `--format` other than `dendro`, and `--separate` are refused (exit 2). Several endpoints in one run write one multi-recording archive, a recording each. Supports `--metadata key=value`; `--label key=value` tags every archive recording in the run, so `--endpoint url,alias=name` names an endpoint (`source=` is read as `alias=`; each recording's `endpoint` label already tells two apart) (see "`.rez` archive format" below).
4. **Hindsight** (`src/hindsight/`) - Maintains a rolling archive buffer on disk (the archive writer with retention: everything older than `duration` is evicted each tick) for post-incident snapshots. It is a stream consumer, like `record`: a metriken-recorder `Recorder` with one streamed source (`Transport::Stream`, the Rezolus probe hook) and `retain` set to the lookback, which writes each interval at the agent's own stamp; `/status` counts passes and the retention bound from its `Committed` events. An agent that cannot stream is refused at startup. The buffer is readable live by the viewer/MCP/`recording metadata`. It is a dendro archive (`buffer.rs`'s `HindsightBuffer` remains as the tests' direct writer); an `output` not ending in `.dendro` is refused at config load (`config/general.rs` `check_output`), as `record` refuses one. Its snapshots go through dendro's `copy_sources_into_as_copies` on the read handle, which seals the live tail into the copy (a fully sealed artifact, no WAL rows), and a ranged one starts one occupant restatement period early so long tables keep their labels.
5. **Viewer** (`src/viewer/`) - Web dashboard with PromQL query engine and TSDB (from `metriken-query` crate). Supports `.dendro` archives (a legacy `.rez`/`.parquet`/`.parquet.ab.tar` is converted to one on load, `src/viewer/legacy_load.rs`), a two-file comparison of two one-recording archives, live agent connections and upload-only mode. An archive of several recordings opens as ONE combined view unless it is a comparison (`dashboard::combined::layout`, one function both shells call: A/B is opt-in: when `--baseline`/`--experiment` (`?compare=1` on the static site) are given or any recording carries `arm`, from `record --endpoint url,arm=` or `recording combine --ab`; combined otherwise, nothing inferred from timing). Combined: `RezReader::combine` joins the recordings (every series under its recording's labels, metriken-storage `series_labels`), `dashboard::dashboard::build_combined_context` instantiates each template once per recording that carries it (the first instance at the template's routes, the others at `<route>@<key>`, `Section::instance` naming the host for the sidebar's per-instance groups), and every plot of an instance carries `scope`, the uuids of its recording's sources (`Member::sources`; with the throughput service's too for an Overview chart containing the throughput query), which the page sends with each range query so the engine reads only those sources; rendered against `combined::Scoped` (the recording's catalog and header). `combined::restrict_query` (a token-level rewrite adding the recording's discriminating label matchers to every selector: `k="v"` for a label it has, `k!="v"`/`k!~"v1|v2"` for one only other recordings carry) remains for a recording any of whose sources lacks a uuid (`combined::source_uuids`), for `Scoped`'s instant query and `columns`, and for the `__capture__` matcher of a recording beside a comparison. A comparison: >2 recordings shows the first two unless `--baseline k=v` / `--experiment k=v` name which recordings fill the slots — repeatable, ANDed, subset match, the same selector semantics as the MCP `--recording` flag, and each must name exactly one recording or the run is refused with a listing. Live agent connections are a stream consumer (`src/viewer/live.rs` records `/metrics/stream` into a temporary dendro archive through a metriken-recorder `Recorder` with no retention and reads it through `rez::live::LiveReader`, which reopens after each `Committed` event because an open `ArchiveReader`'s view is fixed; saving copies the archive). A `.dendro` opened while unfinalized (a running hindsight buffer, a `record` in progress) is followed: `src/viewer/follow.rs` wraps every recording shown (baseline, experiment and any further capture) in a `LiveReader`, and a thread reopens the archive and hands each reader its recording (`LiveReader::replace`, matched by full label set). Each reopen of a dendro archive first reads the catalog's `sources` once (before `open_recordings`, so a source the catalog reads as finalized is finalized in the open that follows) and judges each followed recording's writer with a `dendro::archive::HeartbeatWatch` (matched by exact label set): any `Live` → reopen every 2 s with no backoff, however slowly rows arrive; otherwise (`Stopped`: killed, paused, or a `cp`/`recording snapshot` copy; or `Unknown`: a source with no heartbeat) → 2 s while the newest row advances, and after a reopen that finds no new row the wait doubles, capped at 60 s (`follow::MAX_WAIT`); a `Stopped` writer that beats again is `Live` again. The follow ends only when every recording is finalized, when the file is removed (hindsight removes its buffer on SIGTERM/SIGINT without finalizing it), or when the baseline is replaced. Do not end a follow on time since the last row or on `Stopped`: a writer may sample once a minute, `interval()` reads 1 s for an archive with too few rows, and a paused writer reads `Stopped` until it beats again. Detaching the experiment drops its reader from the follow; replacing the baseline ends it; a comparison whose shown recordings share a label set with another recording is not followed; a combined archive is followed as one `LiveReader::combined`, which joins every recording again on each reopen. `/api/v1/mode` reports `following` (distinct from `live`), and the page polls as in live mode but keeps the file-mode label, `from`/`to` handling and compare; in compare mode `noteRecordingExtent` replaces `experimentQueryRange` when the experiment's range changes, and `CompareChartWrapper` fetches again when that range changes. A finalized file is never reopened. Generates service KPI dashboards from `ServiceExtension` metadata.
6. **MCP** (`src/mcp/`) - AI analysis tools (anomaly detection, correlation, PromQL queries, feature extraction). Runs as stdio server or one-shot CLI commands. `query` prints acquisition-window uncertainty bands `[lo, hi]` beside `rate()`/`irate()`/`increase()` values and `bool` comparisons of them (scalar ops scale the band; series-op-series combines both operands' bands by interval arithmetic, and operands from *different* acquisition tables have their bands widened to the union of both spans first — identical edges mean the same read, so the common case widens by nothing; other non-histogram queries have no band). See `docs/journal/2026-08-21-cross-table-uncertainty.md`. `extract-features` emits a deterministic, versioned overview record (JSON) summarizing a recording's Rezolus-native features.
7. **Recording tools** (`src/parquet_tools/`, `rezolus recording`, alias `parquet`) - File operations on `.dendro` only (every subcommand but `upgrade` refuses a legacy file with `<program> recording upgrade FILE`): `metadata` (inspect a recording), `annotate` (KPIs with `--queries`/`--template` or removed with `--undo`, a systeminfo JSON with `--systeminfo`, timeline events, into each recording's source metadata, in place; on a recording with identity layers the KPIs and systeminfo are a user-layer entry by `annotate`, and `--undo` restores the template `record`'s user entries set (`template_override=true`), or unsets it; `--source`, `--node` and `--filter` are refused), `check` (KPI check verdicts, `--annotate` writes them as events), `combine` (`.dendro` inputs into one `.dendro`, `--ab` labels arms), `filter` (keep named samplers or metrics), `convert` (raw msgpack, plain or zstd, into a `.dendro`), `snapshot` (a complete sealed copy of an archive still being written — `cp` leaves SQLite's `-wal` sidecar behind and silently ends early), `upgrade` (any `.rez`, `.parquet` or `.parquet.ab.tar` into a new `.dendro`, never changing the input; a `.dendro` in place, or to `-o`: each sealed segment's names index rewritten through metriken-storage's `reindex` so a table opens from its segments' indexes, a schema 4 archive copied into the current layout and renamed over the input, refused while another connection has it open; `filter --metrics` re-indexes its own output, since dendro drops a projected segment's index). An edit with `-o` goes to a copy (`src/parquet_tools/legacy.rs` `edit_target`, which stages the copy beside the output and moves it there once the edit succeeded). Every new output (edits, `combine`, `filter -o`, `snapshot`, `upgrade`, `convert`) is staged in a directory beside it named `.<output>.rezolus-staging.<pid>.<random>` and published with `legacy::publish`: a hard link, then the staged name removed (a `create_new` copy where links are unsupported), so an output that appeared meanwhile is refused, never replaced (an in-place `filter`, an in-place `upgrade` of a schema 4 `.dendro`, and `convert --force` rename over the file, as asked). A process killed mid-write leaves that directory behind; nothing cleans it up.

### Sampler Architecture

Samplers live in `src/agent/samplers/{category}/`. Each sampler:
- Has platform-specific implementations (`linux/`, `macos/`)
- Registers via `linkme` distributed slice (`SAMPLERS` in `src/agent/samplers/mod.rs`)
- Implements the `Sampler` trait with `name()` and `refresh()` methods

Samplers with eBPF programs (Linux only) have a `mod.bpf.c` file alongside the Rust module. The BPF programs are compiled at build time by `build.rs`.

BPF-enabled samplers: `blockio/blockio`, `cpu/{bandwidth,perf,tlb_flush,usage}`, `network/{interfaces,traffic}`, `scheduler/scheduler`, `syscall/syscall`, `tcp/{connect_latency,packet_latency,receive,retransmit,traffic}`.

### eBPF Build System

`build.rs` compiles BPF programs using libbpf-cargo:
- Architecture-specific vmlinux.h headers in `src/agent/bpf/{x86_64,aarch64}/`
- Output skeletons go to `$OUT_DIR/{sampler}_{program}.bpf.rs`
- Requires clang for BPF compilation

### Parquet File Format

Parquet files produced by 5.x recorders use a columnar layout from `metriken-exposition`:
- **`timestamp`** (UInt64) - Nanoseconds since Unix epoch. Present in every file.
- **`duration`** (UInt64, nullable) - Snapshot collection duration in nanoseconds.
- **Metric columns** - One per metric: counters (UInt64), gauges (Int64), histograms (List&lt;UInt64&gt;).
- **Column metadata** - Each field carries `metric_type` ("counter"/"gauge"/"histogram"/"timestamp"/"duration") and metric labels. `docs/labels.md` is the audit of which keys are storage keys (`metric`, `metric_type`, `unit`, histogram config: consumed on load, never labels), which are labels, and the `__` rule for internal labels (`__name__`, `__run__`, planned `__incarnation__`: identity and matchable, hidden from listings and legends).

File-level metadata keys are defined in `crates/dashboard/src/keys.rs` (the keys readers look up, shared by both viewers, `report-save` and the `recording` tools) and `src/parquet_metadata.rs` (the ones only rezolus writes, plus re-exports):
- `source` - Recording source: `"rezolus"` (single) or `["rezolus","llm-perf"]` (combined).
- `version` - Version of the **agent that was recorded**, not the recorder's own build; read from the agent's `/status` (or its `/` banner for agents older than 5.16.0), or for another streamed producer from the `version` key of its stream handshake's metadata. Absent for a Prometheus source and for recordings written by recorders that predate the capture. In a `.dendro` or `.rez` it is per-recording, so a multi-host or multi-build archive stays unambiguous.
- `producer_epoch` - An opaque id (v4 UUID) minted once per agent **process**, so it changes when and only when every cumulative counter restarted from zero together. Carried on every snapshot and on `/status`, and it is the source uuid of the agent's `/metrics/stream` handshake: the recorder and hindsight compare each reconnect's handshake with the epoch on record (`note_epoch` in src/recorder/mod.rs), which is how they notice a restart between two connections — values alone cannot distinguish a counter that reset from one that wrapped. A 5.x scraping recorder read it from each snapshot instead. Source-wide: it says nothing about a single counter that wrapped or that a sampler zeroes on read. Name and semantics follow dendro's `keys::PRODUCER_EPOCH`.
- `sampling_interval_ms` - Collection interval in milliseconds.
- `systeminfo` - JSON hardware summary from agent.
- `descriptions` - JSON map of metric name to help text. Present in single-source files; combined files nest this under `per_source_metadata.<source>.descriptions` instead.
- `per_source_metadata` - Per-source map with `version`, `role` ("service"/"loadgen"), `service_queries` (ServiceExtension KPI definitions), and `descriptions` (metric name → help text, combined files only).

### `.rez` Archive Format

The `.rez` format, which `rezolus recording upgrade` and the viewers (converting on load) read (metriken-storage's `src/rez/`: `rez.rs`, `rez_sqlite.rs`, `open.rs`), is a container holding many parquet tables plus a `manifest.json`, rather than a single parquet file. Two container shapes exist and both are readable:

- **v2 (tar)** — a tar archive with `manifest.json` and one table per sampler (`<recording>/<sampler>.parquet`).
- **v3 (SQLite)** — a SQLite container (metriken-storage's `src/rez/rez_sqlite.rs`; the writer was removed in 0.5) with a real WAL: rows land in the WAL and are periodically sealed into parquet segments. This is what a 5.x `hindsight` maintains as its rolling buffer (6.x keeps a `.dendro`), and it is readable live while a writer is still appending.

Each sampler records at its own cadence. Table granularity depends on the snapshot format the agent produced:

- From a **SnapshotV2** agent, a table holds a whole sampler and each metric carries its own acquisition-window columns (`<m>:window_begin`/`<m>:window_width`).
- From a **SnapshotV3** agent, tables are per *acquisition group* and keyed `<sampler>/<group>` (see "Acquisition Groups" in `docs/principles.md`, principle 18). Because a group is by definition one read with one window, the table carries a single table-level window pair — bare `:window_begin`/`:window_width` with no metric id — applying to every metric in it. `table_sampler()` splits a table key at the first `/`, so the sampler stays the manifest/filter unit, and the reader unions a sampler's group tables (dispatch by metric name — no timestamp join, no column concatenation, no null filling).

Either way the query engine consumes the window columns to compute `rate()`/`irate()` uncertainty bounds.

A segment carries no declared sampling interval and needs none: the rows carry timestamps, and metriken-query reads them. (Until 0.24.0 it rounded every timestamp to a grid derived from the file's `sampling_interval_ms`, defaulting to 1000ms when absent — which a `.rez` segment always is. A sub-second archive therefore read back wrong, ten rows of a second collapsing onto one instant, until the reader stopped rounding.) `RezReader::interval()` is a measured figure — a table's catalog span over its gaps, rounded to whole ms — and it is only a hint: the staleness bound and the step the viewer opens at. Nothing is rounded to it, so it does not have to be exactly right.

Because each sampler records at its own cadence, a query spanning *two samplers of materially different cadence* (measured row spacing differing by at least 2x, with the slower coarser than the step) is evaluated at the **slow sampler's own row timestamps** rather than on the uniform `start + k·step` grid — otherwise nearly every point lands where the slow sampler never read and its value is merely held forward. metriken-query (`src/archive.rs`, the private `cross_cadence_eval_timestamps`, reached through `eval_timestamps_for` and the query methods) picks those timestamps and passes them as `QueryOptions::eval_timestamps`; cadence is measured from the rows (never `interval()`, which reports one nominal value for the whole archive) and per *sampler*, since a group that skips ticks is sparse within its sampler's cadence rather than a second cadence. Single-sampler queries and `RateMode::Raw` are untouched.

A `.dendro` (and a `.rez` from a 5.x recorder) holds any number of endpoints, rezolus or Prometheus. A Prometheus target is converted on the way in: one scrape is one request and one response, so it becomes a single V3 acquisition group named `prometheus/scrape`, windowed by the real HTTP round trip (metriken-recorder's `PrometheusConverter`). That is why it is a group rather than a flat V2 snapshot — a V2 table carries `<name>:window_begin`/`<name>:window_width` per value column, which would triple the schema width of every Prometheus table. The manifest carries per-recording label sets (`host`/`endpoint` added, plus any `record --label k=v`, which applies to every recording in the run); a multi-recording archive of one run (`record --endpoint a --endpoint b`) opens as one combined view; one whose recordings carry `arm` (`record --endpoint url,arm=baseline`, `recording combine --ab`) drives the viewer's A/B comparison, aliasing baseline/experiment from each recording's `arm`/`host` labels. dendro staggers each stream's first seal by stream and the source's label key (`dendro::seal`), so two recordings of the same agent do not seal in lockstep; identical label sets, and label sets that differ only in case, warn when the recording is added (metriken-recorder).

### `.rez` lives in its own crate

`crates/rez` opens `.dendro` only: `RezReader::open*` and `open_recordings*`
refuse anything else, and `rez::container` names the container
(`Container::of_path`/`of_bytes`) and words the refusal (`not_dendro`,
`require_dendro`). The `.rez` format is `metriken-storage`'s (feature `rez`; with `write`, the
`.rez`-to-dendro converters), read in rezolus by `recording upgrade` and the viewers' conversion on load: container (v2 tar, v3 SQLite `RezDb`) and opening
an archive by content (`metriken_storage::rez::open`). metriken-storage 0.5 has
no `.rez` writer. The converters (0.5.1) are `to_dendro::convert_path` (any
`.rez` or a parquet file to a new `.dendro`, by path), `ParquetToArchive` and
`rez::to_dendro::convert_tar_into` (into an open `ArchiveMut`, which can be
in memory: the WASM viewer's Save-as-Report); a v3 `.rez` converts by path
only. The archive reader is
storage's `ArchiveReader`; queries over it are `metriken-query`'s, which
implements `MetricsSource` for it under its `archive` feature (`crates/rez`
turns that on unconditionally, since the wasm viewer's read path needs it too;
the workspace declares metriken-query with `default-features = false`). See metriken's
`docs/journal/2026-10-09-storage-scan.md`. `crates/rez` keeps `RezReader` and
`LiveReader`, which implement `MetricsSource` and so cannot live in storage,
and re-exports storage's `rez` modules at the paths call sites use
(`rez::rez_sqlite`, `rez::catalog`, `rez::to_dendro`, ...). The `caller_rows` identity index
a 5.x `record --stream -o out.rez` wrote is not read; such a table logs a
warning and keeps the labels its segments carry.
It is a workspace crate rather than a module of the binary because `rezolus` is
**binary-only** (no `lib` target), so nothing can depend on it: a reader living
there was reachable by the server viewer and by nothing else; the static-site
WASM viewer reads archives through `crates/rez`.

The binary re-exports the modules under the paths call sites already use
(`crate::recorder::rez`, `crate::rez_reader`, …), so `.rez` code reads the same
from inside `rezolus`.

Test fixtures are `rez::fixtures`, behind `rez`'s `test-support` feature
rather than `#[cfg(test)]`: a `#[cfg(test)]` module in another crate is
invisible to the binary crate's tests. The binary and `crates/viewer` enable
that feature as a dev-dependency. A test writes a `.dendro` through
metriken-storage's `ArchiveWriter` (`write_dendro`, `one_run`,
`multi_recording`); a test of `upgrade` (or of a refusal) reads one of the archives the
last `.rez` writer produced, committed in `crates/rez/tests/fixtures/rez/`
(`committed_rez`; `edited_rez`, `rez_with_identity`, `add_rez_metadata` and
`append_rez_wal_tick` derive the catalog state a test needs from one with
SQL, and `tar_rez` a multi-recording tar from `v2.rez`).
`tests/released_archives.rs` reads two pairs of a `.rez` and a `.dendro`
(`tests/fixtures/released/`): one that rezolus 5.29.2 wrote on macOS, and one
that 5.33.2 wrote on Linux with the BPF histogram samplers, and compares this
build's answers with each release's (`histogram_quantile`,
`histogram_quantiles` and `histogram_percentiles` for the Linux pair).

**A recording is a read group.** `RezReader::open_recordings` (and
`open_recordings_from_bytes`) returns one reader per read group of the
archive's sources (`crates/rez/src/reader.rs` `read_groups`, over
metriken-storage's `process::form` and `process::read_groups`): sources with
one identity (a shared uuid, which only an archive written before
6.0.0-alpha.169 holds, or a copy kept under a fresh uuid with that uuid as its
`origin`) or sharing a `producer_epoch` with overlapping
spans (one agent process recorded twice) are one recording, flattened with
`ArchiveReader::flatten` and read once; one epoch with disjoint spans is two. Every consumer sees these: the viewers' slots and
combined members, MCP `--recording`, `recording check`, and the edits, which
map a group back to its sources by `reader.sources()[i].catalog_index` and
write each one.

**The `write` feature (default on) is what separates the two halves.** With it
off, `crates/rez` reads archives (container, catalog, WAL-tail materialization,
`RezReader`) and converts a `.rez` or parquet file in memory (`legacy`), with
no ingest path. That configuration is the one that compiles for
`wasm32-unknown-unknown`, and the reason it has to exist is narrow: `metriken`'s
registry (`metriken-core`) declares a `linkme` distributed slice, and `linkme`
gates on a fixed `target_os` list that `unknown` is not in. Storage's read path
names only `metriken-model` and `metriken-types` types (`Window`,
`GroupSchema`, the WAL rows), and its writers read `metriken-model` snapshots,
so no `.rez` code needs the registry; `rez`'s `write` feature still turns on
`metriken-storage/stream`, which does.

`cargo check -p rez --no-default-features --target wasm32-unknown-unknown` is a
CI step for exactly this reason; nothing else catches a registry type creeping
back onto the read path.

### Service Extensions

Service-level KPI dashboards are defined in `crates/dashboard/src/service_extension.rs` (`ServiceExtension`/`Kpi` structs). They allow the viewer to generate custom dashboard sections from PromQL queries embedded in a recording's metadata. The `recording annotate` command validates and embeds these. Templates live in `crates/dashboard/templates/`.

### Built-in sections and section templates

The built-in sections (Overview, Exceptions, CPU, ...) are rendered from a section template (`crates/dashboard/src/section_template.rs`, schema 1), not by the Rust generators in `crates/dashboard/src/dashboard/`. Which template: `dashboard::source_templates::resolve_dashboard_template` takes the source's `dashboard` metadata key (sent by the agent in its stream handshake) when it is at most `MAX_DASHBOARD_BYTES` (1 MiB) and parses, else the embedded `rezolus_template::json()`, parsed once; parsed recording templates are cached by text. A recording's template with no showable section falls back too. `dashboard::dashboard::build_template_context` lists the template's sections less `is_reserved_route` ones (the page's own routes in `CLIENT_ROUTES`, and any route of more than one segment, which covers `/service/` and `/source/`), and `render_section` expands a built-in route with the viewer parameter `throughput` from the throughput KPI; `/service/` routes stay on the `ServiceExtension` generators. A section that cannot expand is an empty view with `metadata.template_error`, which each `viewer_api.js` copy logs once. The sidebar groups sections by route (`ui/section_groups.js`), and `SectionContent` mounts the query explorer and the client-only views by route (`ui/client_views.js`); `SectionTemplate::parse` refuses a body section at `/query`. `/api/v1/file_metadata` (`capture_registry.rs` `for_page`) and WASM `file_metadata_json` leave `dashboard` out. The server viewer (`src/viewer/metadata.rs` `capture_dashboard_template`, `state.rs` `LazySectionStore::generate`) and the WASM viewer (`crates/viewer/src/lib.rs` `dashboard_template`, `get_section`) both go through these. The generators stay: `crates/dashboard/src/section_template_tests.rs` checks the template renders byte-identical JSON to them, and `src/viewer/dashboard_queries_test.rs` grows its fixture from their reads.

### Static Site Viewer (WASM)

The `site/` directory hosts a browser-only viewer deployed to GitHub Pages. It shares the `src/viewer/assets/` frontend (via symlinks) with the server-backed viewer, but loads recordings directly in the browser through a WASM module.

The WASM crate lives at `crates/viewer/`. It targets `wasm32-unknown-unknown` and builds via `./crates/viewer/build.sh`; output goes to `site/viewer/pkg/` where the frontend imports it as `../pkg/wasm_viewer.js`. It is a workspace member like any other, but it cannot depend on `rezolus` itself — that is a **binary-only** crate with no `lib` target — so anything both viewers need lives in a shared crate (`dashboard`, `rez`) instead. See the `viewer-parity` skill.

**It opens `.dendro` archives, and converts a `.rez` or `.parquet` to one in memory.** A recording is recognized by content, not by filename, exactly as the CLI recognizes it. `rez::legacy::to_dendro_bytes` converts a `.rez` (either container) or a single-source `.parquet` as `recording upgrade` does, when it is at most `MAX_CONVERT_BYTES` (640 MiB, `crates/viewer/src/lib.rs`: converting holds the SQLite image, the new archive and its serialized copies at once, and the wasm32 heap peaked at 4.5-5.2x the file); the converted bytes replace the upload (Save as Report copies them) and a notice says the file was converted. A larger file, a combined 5.x parquet and a `.parquet.ab.tar` are refused with a message naming `rezolus recording upgrade FILE`, to run locally. The experiment slot takes a one-recording `.dendro`. A multi-recording archive opens as `rezolus view` opens it: one combined capture (`Viewer::new` and `WasmCaptureRegistry::attach` alike) unless it is a comparison by `dashboard::combined::layout`, or `WasmCaptureRegistry::set_compare_requested(true)` asks for one (the server's `--baseline`/`--experiment`), when its recordings fill the A/B slots and the rest attach after.

Save-as-Report writes a `.dendro` (`report_save::build_report`, one function for both viewers; `crates/report-save`'s `ReportSource::{Dendro, Compare}`): a dendro source is copied (`build_dendro_report`, which seals the live tail with metriken-storage's `Encoder`, available without a feature gate on wasm32), and a two-file comparison copies both archives into one in-memory `ArchiveMut`, labelled `arm=baseline`/`arm=experiment` so it reopens as the comparison. A legacy source cannot reach it, since the viewers convert one on load and keep the converted archive; given legacy bytes it refuses them.

One thing the browser cannot have: SQLite's `-wal` **sidecar**. An archive carries its own unsealed rows in a WAL table inside the file, and those travel with an upload — but SQLite also commits into a sidecar file not yet checkpointed into the archive, and an upload is one file. `rezolus view archive.dendro` opens by path with the sidecar beside it and sees further. This only differs for a copy taken from under a running recorder. `rezolus recording snapshot <archive> -o out.dendro` reads through the sidecar for an exact copy, without pausing the writer. The viewer says when a copy may be short rather than rendering short in silence: `RezReader::complete()` is false for an unfinalized archive, and `WasmCaptureRegistry::notices()` reports it.

Two constraints shape how that works, and both are runtime failures rather than compile errors if broken:

- **No `metriken`.** Its registry declares a `linkme` distributed slice, and `linkme` has no wasm32 implementation — hence `crates/rez`'s `write` feature, which the viewer turns off. CI checks `cargo check -p rez --no-default-features --target wasm32-unknown-unknown`.
- **No threads.** `std::thread::spawn` compiles for wasm32 and panics at runtime, so the reader's parallel footer probe has a sequential wasm arm.

Building the bundle needs a clang that can target wasm32 (zstd and SQLite are compiled from C). Apple's does not; Homebrew LLVM does — `CC_wasm32_unknown_unknown=/opt/homebrew/opt/llvm/bin/clang`.

`crates/viewer` is `crate-type = ["cdylib", "rlib"]` so its behavior is testable natively (`cargo test -p viewer`, a CI step); `tests/wasm_viewer_*.test.mjs` drive the built bundle from node.

### Key Dependencies

- `metriken` - Metrics registration and exposition
- `metriken-exposition` - Snapshot serialization, and (`stream-tokio`) the `/metrics/stream` route the agent serves
- `metriken-storage` - Archive reader and writer, reading `.rez`, the `.rez`/parquet to `.dendro` converters (`rez` with `write`), and (`convert`) raw msgpack to `.dendro` conversion
- `metriken-query` - TSDB, PromQL query engine (re-exported in `src/viewer/mod.rs`)
- `libbpf-rs` / `libbpf-cargo` - eBPF program management (Linux)
- `axum` - HTTP server
- `tokio` - Async runtime
- `parquet` / `arrow` - Parquet file I/O

### Configuration

TOML configs in `config/`:
- `agent.toml` - Sampler enable/disable, collection intervals
- `exporter.toml` - Scrape interval (must match Prometheus), percentile settings
- `hindsight.toml` - Buffer size, output path

## BPF Sampler Principles

When working on code under `src/agent/samplers/` or `src/agent/bpf/`, read `docs/principles.md` first. It captures the design rules Rezolus commits to for BPF samplers (always-on fleetwide production, in-kernel aggregation read via mmap, H2 histograms, etc.), the operational checklist for reviewing or writing a sampler, and the current improvement backlog. Any change to BPF code should be consistent with that document. If a change appears to conflict with a principle, raise it explicitly with reasoning rather than working around it.

## Platform Support

- **Linux**: Full support including eBPF (kernel 5.8+)
- **macOS**: Limited (CPU usage, CPU frequency and energy on Apple silicon, memory, network traffic, TCP counters, GPU, block IO counters, filesystem space, NVMe drive health, hardware sensors (temperatures, fans, power rails), and thermal pressure; no eBPF)
- **Architectures**: x86_64 and ARM64

## Git Conventions

Do not append claude.ai session links to commit messages.

In the commands below, `<remote>` is the remote that points at iopsystems/rezolus: `upstream` in a fork checkout, otherwise `origin`.

Before committing on any PR, run `git fetch --tags <remote>` and then `./scripts/sync-docs-version.sh`. The script sets the sidebar version label in `site/docs/*.html` to the newest stable `v*` tag; when it changes a file, that change goes in the same commit.

Every PR to `main` other than a release PR bumps the pre-release revision in `Cargo.toml` (and `Cargo.lock`) by one from `<remote>/main`'s, including docs-only and dependency-only PRs: run `git fetch <remote> && git show <remote>/main:Cargo.toml | grep '^version'`, then, for example, `6.0.0-alpha.62` becomes `6.0.0-alpha.63`. Only release PRs change the major, minor or patch version.

Commit subjects and PR titles are conventional, `type(scope): description`. Open every PR other than a release PR as a draft.

## Releases

Cut stable releases with `/cs:release`. What it cannot read from the repository:

- `main` carries 6.x. `release/5.x` carries 5.x; a 5.x patch release is a release PR into `release/5.x`. A 5.x release is recorded only in `release/5.x`'s `CHANGELOG.md`; `main`'s changelog has no 5.x sections after 5.22.1.
- Check the base against `<remote>/main` or `<remote>/release/5.x`, push the release branch to the fork in a fork checkout, and open the PR with `gh pr create --repo iopsystems/rezolus --base <base>`.
- `release.toml` sets the commit message to `release: prepare v{{version}}`, `publish = false`, and leaves tagging and pushing to the workflow. `tag-release.yml` calls `brayniac/rust-workflows` `tag-release.yml@v1` on pushes to `main` and `release/5.x`. After tagging from `main` it pushes the next development version (`X.Y.(Z+1)-alpha.0`) straight to `main`; after tagging from `release/5.x` it does no bump, and that branch keeps the released version until its next release PR.
- `release.yml` runs on every `v*` tag pushed to iopsystems/rezolus. It builds the .deb and .rpm packages and the static viewer tarball, and creates the GitHub release. A tag containing `-` or `+` is marked as a pre-release and skips the package-registry uploads. A stable tag goes to the apt and yum registries; it becomes the GitHub "Latest" release and updates the Homebrew formula only when it is the highest stable tag, so a 5.x patch cut after 6.0 does neither. Nothing is published to crates.io.
- A prerelease tags the current `main` version by hand, with no release PR: run `git fetch <remote>` and check `git rev-parse HEAD` equals `git rev-parse <remote>/main`, with a clean tree and a `Cargo.toml` version ending in `-alpha.N`, `-beta.N` or `-rc.N` (the rpm step handles only those); check `git ls-remote --tags <remote> v<version>` returns nothing, then `git tag -a v<version> -m "Prerelease v<version>"` and `git push <remote> v<version>`. Do not tag a stable version by hand; that goes through a release PR.
