# Backlog

The repo's consolidated backlog. Most items are **deferred/reopen conditions from
the [engineering journal](journal/README.md)** — each links its source entry (the
"why" and mechanism) and, where relevant, a code path; the journal entries are the
record, this file is the *ordering* layer. The last section holds **net-new
capability requests** not yet tied to an effort. When you pick an item up, read
its source (entry or origin) first, and close it out there.

Status key: **Open** (actionable now), **Roadmap** (planned next phase),
**By design** (documented limitation, reopen only if the assumption changes),
**Idea** (net-new capability, not yet scoped), **NO-GO** (measured or reasoned dead, as the item says; the
item carries the mechanism and a reopen condition), **Dropped** (no longer
applies; the item says why and when, and keeps its original text).

## Viewer — compare mode (A/B)

Source: [A/B compare mode](journal/2026-04-21-ab-compare-mode.md).

- **N-way compare (N > 2)** — Open. A comparison shows two arms;
  `combined::arm_slots` refuses more than two `arm` values, and other
  recordings are shown beside in their own sections (#1504). The JS overlay
  for extra captures (`viewer_core.js`) is unreachable from an archive. Needs
  the capture ids to stop being fixed at `baseline`/`experiment` and
  `arm_slots` to accept N. There is no in-browser choice of which two
  recordings of a 3+-recording archive fill the A/B slots: the CLI has
  `--baseline`/`--experiment`, and the WASM registry's
  `set_compare_requested` has no UI.
- **Live-agent compare** — Idea. A live connection is a `LiveReader` over a
  temporary dendro (`src/viewer/live.rs`), and a followed archive can already
  be compared (#1390); attaching to or from a live session is refused
  (`actions.rs`, "only available in file mode"). No demand.

## Viewer — charts & heatmap UX

Source: [viewer chart & heatmap UX](journal/2026-04-19-viewer-chart-ux.md).

- **Tick-label design review** — Open. X-axis tick formatting is inconsistent
  across chart types and across file vs live mode; metriken-charts hard-codes
  `splitNumber: 5` in `assets/charts/base.js`, `quantile_heatmap.js` and
  `histogram_heatmap.js`. The live-mode tick *overlap* observed 2026-06-21 is
  one visible symptom. Proper fix: a span-aware `minInterval` + width-bounded
  `splitNumber` cap + matching formatter, shared via metriken-charts'
  `assets/charts/util/`; the change lands in iopsystems/metriken first.
  *Reopen:* when fixing visible tick overlap or starting a chart-rendering
  quality pass.
- **One histogram read for count/mean/percentiles** — Open. Plots issue
  separate `histogram_mean`/`histogram_sum`/`histogram_quantiles` queries over
  one histogram (`crates/dashboard/src/plot.rs`); one engine call returning
  all three would cut query fan-out. *Reopen:* when touching dashboard chart
  generation or the viewer's histogram/percentile query paths.
- **In-chart label filtering** — Open. No way to hide series by label predicate
  (e.g. exclude `GPU=0`) or auto-hide flat/inactive series, so aggregates silently
  include dead series. *Reopen:* when working the chart toolbar, or after further
  "misleading average" reports.
- **Edit existing event annotations** — Open. Notebook bubbles offer Delete
  (metriken-charts `chart.js` → viewer `events/event_form.js::openEventInfo`
  with `onDelete`); Edit does not exist. Changes other than delete go through
  `recording annotate --add-events` / `--clear-events` or the MCP
  `add_event`/`remove_events` tools, outside the viewer. *Reopen:* if a
  `/events` management UI is requested.

## Viewer — selection / notebook / report

Source: [Selection → Notebook → Report](journal/2026-05-10-selection-notebook-report.md).

- **User-settable report title** — Open. Persist a title in the report
  payload (like `tagline`) and use it in `document.title` on the
  Report/Notebook routes; the tab already shows section and filename (#953).
- **Row-exact archive trim** — By design. A report keeps every segment
  overlapping the range whole (up to one segment's span, 5 min, beyond each
  end) plus one restatement period before it for long tables. *Reopen* if a
  report's edges are misread; needs a row filter in dendro's
  `copy_sources_into`.
- **Report schema-drift guard** — Open. A report JSON carries the baseline's
  `file_checksum` but nothing compares it on load; add `experiment_checksum`
  and a warning banner on mismatch.

## Viewer — display-mode decimation

Source: [display-mode decimation](journal/2026-07-13-viewer-display-decimation.md) (PR #1006).
The reopen conditions for its five measured NO-GOs (strided-median read,
cumulative histogram quantiles, decode worker, aggregation worker, M4) are in
that entry; do not reopen them without the stated trigger.

- **Live mode in the smoke test** — Open. `tests/viewer_smoke.sh` skips live
  mode; `serve_for_test` (used in `src/viewer/live.rs` tests) could back it.
  Pairs with a decision on the default live window and on retention for the
  live session's archive (none today).
- **Automated browser testing** — Idea. Run `viewer-render`-style headless
  assertions in CI, and add a server-vs-WASM display-bytes parity test (only
  `timestamps()` parity exists, `tests/wasm_viewer_timestamps.test.mjs`).
- **Mean vs. median for the decimated line** — Open; under discussion.
  Source: [mean vs. median](journal/2026-07-21-decimation-mean-vs-median.md).
  Median line is deliberate (robust typical level; envelope carries extremes)
  but forfeits conservation (`mean × width = Σ samples`); leaning is to carry
  a per-bucket mean in the display wire and surface it in the tooltip.
  Concrete sub-items regardless of outcome: a "(median)" qualifier on the
  tooltip value (part of #1768), and verifying notebook/compare stats
  recompute from raw queries rather than decimated medians.
- **Band views + budget policy redesign** — Open; the design landed, nothing
  is built. Source: [band views](journal/2026-07-21-viewer-band-views.md). Three decided
  pieces: (1) split spread ("what happened") from measurement ("what we can
  claim") into distinct chart views, never overlaid; (2) budget policy
  `native ≤ px/5 → raw, else min(px, ⌈native/5⌉)` honest buckets —
  **superseded by #1420 and #1421**: the budget is `clamp(px, 300, 1200) / 4`
  buckets (75 to 300) with raw passthrough at or below it, and buckets
  between the budget and 5× it can hold fewer than 5 samples. *Reopen* if that band is misread; restoring `⌈native/5⌉` above
  the raw gate brings exact five-number summaries back; (3) interval-hull worst-case
  envelope `[min(lo_i), max(hi_i)]` in the measurement view (possibility, not
  observation — needs its own visual voice). Open: view-toggle scope
  (per-chart + sticky global default is the leaning). End-state: unsnapped
  timestamps contract the measurement view into an exception surface —
  *partially landed* via #1023 (raw-mode queries, metriken-query 0.16.0);
  new open question is the measurement view's relationship to the expanded
  chart's SHOW SAMPLES view (see the entry's 2026-07-25 update).

## Viewer — performance / live mode

Source: [viewer performance & JS restructure](journal/2026-04-18-viewer-perf-restructure.md).

- **`LazySectionStore` never invalidates in live mode** — Open; a known bug.
  `routes.rs` `data` serves `sections.cached()` (`src/viewer/state.rs:207`)
  and inserts what it generates; nothing clears it during a live session, only
  replacing the whole store (startup/upload/connect/regenerate). Low impact
  today (section *structure* rarely changes mid-session; chart *data*
  bypasses the cache via live PromQL). Fix: skip `cached()`/`insert` when
  `state.live`; `generate` already does not cache. *Reopen:* when addressing
  the live-view no-update bug or if section structure observably freezes
  mid-session.
- **WASM viewer holds the whole archive in memory** — Open. Source:
  [retire the `.parquet.ab.tar` container](journal/2026-08-27-retire-ab-tarball.md).
  The browser opens a `.dendro` from bytes (`open_recordings_from_bytes`), so
  the archive is resident in wasm memory, and legacy conversion is capped at
  640 MiB (`MAX_CONVERT_BYTES`). Options as recorded: a read-only path that
  streams segment BLOBs without SQL, a `FileReaderSync` VFS in a worker
  (unverified), or OPFS `sahpool`.

## Viewer — simple capture

Source: [simple-capture viewer](journal/2026-07-03-simple-capture-viewer.md).

- **Minor cleanups** — Open; non-blocking. `metrics_handler`
  (`src/viewer/routes.rs`) parses the file metadata JSON on every request;
  `assemble_catalog` (`crates/dashboard/src/metric_catalog.rs`) repeats one
  loop four times, and its `_source_filter` parameter is still documented as
  "reserved for combined-file filtering (Task 5)", which #1504 did another
  way.
- **Jitter distribution side panels (CDF + PDF)** — Idea. Tracked in #1768.
  Two plots beside the jitter chart: a CDF of the inter-sample interval and a
  PDF of deviation from nominal, both recomputed from the zoom selection.
  Related caveat, deliberately parked: the jitter timeline bypasses
  display-mode decimation (`promql_query: null`) and renders through echarts
  LTTB, which has no min/max envelope guarantee, so an isolated spike can
  vanish at wide zoom (~47 samples/px on a 28k-point recording at 600px).
  Decision 2026-07-21: build the distributions first; add client-side
  bucketing of the timeline only if interpretability is still lacking.

## Parquet / recorder

Source: [per-source descriptions](journal/2026-07-04-per-source-descriptions.md).

- **`recording annotate --descriptions`** — Open. A Prometheus recording
  whose exporter sends no `# HELP`, or a raw file converted without
  `convert --descriptions`, has blank descriptions, and `annotate` has no
  flag to add them (it has `--systeminfo`). *Reopen:* if blank descriptions
  recur.
- Per-source-not-per-node descriptions, and "descriptions only exist if the origin
  supplied them," are by design and not backlog.

## Acquisition-window sidecars

Source: [window sidecar cost](journal/2026-08-17-window-sidecar-cost.md)
(every figure measured on a 32-core host). Its proposals 2 and 3 (window the
region read; bound the counter sweep to possible CPUs) landed in #1070.

- **Emit sidecars only for metrics that have a window** — Open; a
  metriken-storage change, landing in iopsystems/metriken. metriken-storage
  0.14.2's `table_to_batch` (`src/table.rs:225-242`) writes both per-metric
  sidecars for every column of a table without a table-level window, which
  6.x produces from `convert` of a V1 or V2 raw recording: every sealed
  non-group stream reaches it through metriken-storage's `Encoder`
  (`encoder.rs:283` → `wal.rs:152` → `table.rs:308`).
  `upgrade --to dendro` of a V2 `.rez` copies the 5.x segments byte for byte,
  sidecars included, so this change does not reach them. Streamed groups and
  Prometheus scrapes carry one table-level pair and are unaffected. Recorded
  as it was: Open, recorder-side, lossless, lands on its own. Both sidecar
  fields were pushed unconditionally, but only 413 of `cpu_usage`'s ~2,068
  metrics have a window, so 3,310 of its 6,206 columns are all-null; six
  tables (`cpu_perf`, `cpu_bandwidth`, `cpu_frequency`, `cpu_l3`, `cpu_dtlb`,
  `cpu_branch`) are windowless entirely and pay 3×. Worth 2.1× on
  `cpu_usage`, 2.8× on `syscall_counts`. Settle first: a reader must treat an
  absent sidecar as it treats an all-null one (`metriken-query` pairing
  logic).

## Recorder resource footprint

Source: [Recorder resource footprint — seal cost and peak RSS](journal/2026-08-13-recorder-resource-footprint.md)
(peak RSS 843 → 189 MB; seal policy retuned).

- **Recorder and hindsight have no self-metrics** — Open. Neither registers a
  single metric, so hindsight's own footprint is invisible on every fleet host
  it runs on (its `/status` reports passes). Natural shape is a per-sampler
  table at the recorder's own cadence. Related: #1291 (run `record` in its
  own cgroup).
- **`rezolus_memory_usage_resident_set_size` reports a peak, not current RSS** —
  Open; a defect in a shipped metric. It is fed from `ru_maxrss`
  (`src/agent/samplers/rezolus/rusage/mod.rs`), a monotonic high-water mark,
  under a name and description ("The total amount of memory allocated by
  Rezolus") that read as current usage, so it can never decrease. Either point
  it at `/proc/self/statm` or rename it to say high-water. A second defect:
  the sampler is not cfg-gated, and on macOS `ru_maxrss` is in bytes rather
  than KiB (getrusage(2)), so the `* KIBIBYTES` scaling reads 1024× high
  there; not observed on a host.
- **Flaky test** — Dropped 2026-12-03. The test was rewritten for a dendro
  buffer in #1329 and calls `buf.sync()` before its second-connection read;
  24 runs of it alone on macOS at f789a580 passed (at 1 in 6, 24 clean runs
  happen about 1.3% of the time; not run under parallel load or on Linux).
  *Reopen* if it fails in CI. Recorded as it was: Open.
  `hindsight::buffer::tests::at_retention_bound_flips_once_the_recording_outlasts_the_lookback`
  fails ~1 run in 6. Deterministic inputs, so the race is likely the writer
  thread's channel not being drained before the later assertions.
- **`WRITER_CACHE_SIZE_KIB` is unswept** — Open, low value; a dendro change.
  16 MiB (dendro 0.8.3 `src/archive/sqlite.rs:63`) is reasoned from
  `SealPolicy::max_bytes`; the knee between 2 and 256 MiB is not measured.
  Moot once v6 ships (decision 19): v6 has no SQLite page cache.

## `.rez` v3 container and dendro seal policy

Source: [`.rez` v3 — SQLite container with a real WAL](journal/2026-08-12-rez-sqlite-container.md)
(design landed 2026-08-12, `f0d58a74`; both gating measurements passed).

- **Adopt a target-encoded-size cap** — Open, applies to dendro too: dendro's
  `SealPolicy` (dendro 0.8.3 `src/seal.rs`), which metriken-storage's
  `ArchiveWriter` uses through `WriterConfig::default()`, has the same in-memory
  `max_bytes` (8 MiB) and `max_rows` (900) defaults. The figures below are from
  `.rez`. **Lower urgency after the 2026-08-13 footprint work**: segment count
  drives read cost (the compactor's problem) and does not affect peak RSS, which
  is set by column count. A single global *in-memory* `max_bytes` is mismatched
  at both ends: it makes `syscall_latency` emit 190 segments of 0.63 MB (7.6×
  past the ~25/table guidance) while letting `cpu_usage` emit 6.23 MiB ones,
  because the compression ratio spans 1.32:1 to 62:1. Now that the per-table
  ratio is measured and stable within ±5%, a cap of *target encoded size × an
  EWMA of the observed ratio* fixes both ends.
- **High-water-mark file growth** — Open; reopened by decision 19, which
  adopts dendro's single-file container (v6). SQLite never returns freed
  pages to the OS, so a transient volume spike inflates a hindsight file
  permanently (measured 16.0× on `.rez` when the working set shrank 16×).
  dendro creates archives with `auto_vacuum=INCREMENTAL` and its writer
  reclaims freed pages each retention pass (dendro 0.8.3 `src/writer.rs`).
  v6 reclaims space with chunked preallocation, hole punching of dead
  records, carrying live rows forward, and a dense rewrite (rebase) at close
  (dendro `docs/FORMAT-v6.md` §10; adopted, not implemented). A live
  archive's apparent size grows with every byte appended (§10.5), and
  hindsight never closes its buffer, so once v6 is implemented check the
  buffer's allocated size (`du`, `st_blocks` or `space_stats`) after a spike,
  not its apparent size.
- **v2 tar → v3 conversion tool** — Dropped 2026-10-12 (6.0 readiness, decision
  5 and per-subcommand behaviour): `recording upgrade --to v3` is removed and a
  tar `.rez` converts straight to `.dendro`. Recorded as it was: Open (on
  demand). Reading v2 stays supported; a converter is only needed to bring old
  recordings forward.
- **Per-table kill-loss for low-volume tables** — Dropped 2026-10-12: the
  dendro writer commits each tick's rows to the archive's WAL table in one
  transaction (dendro `Writer::wal_tick`), and readers materialize the WAL
  tail, so an unclean kill loses at most the ticks not yet committed (one
  committing, one in dendro's bound-1 hand-off at `writer.rs:352`, and one
  blocked in `wal_tick`'s send) rather than a quiet table's unsealed segment.
  That is the WAL the item asked for. Not measured on a killed dendro
  recording; *reopen* if a kill test recovers less than
  every committed tick. Recorded as it was: Open. At fleet scale a quiet
  table seals every 180–300 s, so an unclean kill can lose its whole
  recording while busy tables lose seconds (measured: 16 of 26 tables
  recovered nothing from a 120 s run). Correct by policy; a WAL covering the
  unsealed tail would close it.
- **Unfinalized archive not reported by MCP** — Open. `describe-recording`
  and query output do not say an archive was never finalized
  (`RezReader::complete()`); the viewers and `recording metadata` do. A
  following viewer tells a running writer from a killed one only through
  `HeartbeatWatch`.
- **Manifest resolution is O(archive bytes)** — Dropped 2026-12-03: a tar
  `.rez` is read only by `recording upgrade` and the viewers' one-time
  conversion (#1554, #1760), and the compactor its reopen condition named is
  dropped (below). Recorded as it was, By design: The authoritative manifest
  is the last tar entry, so resolution scans the archive: sub-10 ms at
  production settings, 19.3 s on a pathological 18 GB / 15k-segment archive.
  *Reopen:* if segment counts get pathological in practice (the compactor
  below is the real answer).
- **Offline `.rez` compactor** — Dropped 2026-10-12: 6.x writes no `.rez`
  ([6.0 readiness](journal/2026-10-08-6-0-release-readiness.md), decision 5);
  compaction is dendro's `CompactSpec`. Recorded as it was: Merge a segmented
  archive's per-table segments into single files offline (likely under
  `rezolus parquet`): recovers
  the compression ratio and per-segment footer overhead that streaming trades
  for durability, and its output is fully v1-readable (`file` + `files`,
  `version: 1`), making it the forward-compatibility downgrade path. With the
  segment-aware read path in scope, this is an optimization, not a read-speed
  requirement. Not needed for the streaming writer to ship.
- **Full metric-identity column keys in `.rez` tables** — Dropped 2026-10-12:
  a `.rez` write-format change, and 6.x writes no `.rez` (6.0 readiness,
  decision 5). Recorded as it was: Column names
  are per-agent-process numeric ids, so an agent restart mid-recording remaps
  them; the merge policy splits conflicting columns. Keying on metric name +
  labels at write time would make restarts seamless (write-format change).
  *Reopen:* if restart-heavy recordings make split columns a real annoyance.
- **Seal thresholds as compile-time constants** — Open. `record` seals at
  dendro's `SealPolicy::default()` (8 MiB, 900 rows, 300 s; dendro 0.8.3
  `src/seal.rs`) through metriken-recorder's `WriterConfig::default()`; only
  hindsight's `segment_rows` overrides one. Larger segments trade finalize
  time for size: in `.rez`, `max_rows: 900` cut finalize 1147.6 → 549.8 ms
  and left `.rez` 2.25× parquet's size at 50 ms (segments averaged 218 KB);
  finalize at a larger `max_rows` is not measured for dendro. `max_age` is
  wall time, so a paused producer or an offline conversion seals differently
  from a live recording; dendro 0.8.3's `SealPolicy::align` bounds a
  segment's row-time span, and neither `record` nor `hindsight` sets it. A
  row-time bound was prototyped for the seal-policy measurement
  ([entry](journal/2026-09-28-dendro-writer-adoption.md), "Seal policy") and
  matched the wall-time policy at 1 s. *Reopen:* if a workload needs tuning
  or archive size becomes the binding constraint; expose a `record` flag.
- **Fast finalize for the classic parquet path** — Dropped 2026-10-12: 6.x
  writes no parquet (6.0 readiness, decision 5). Recorded as it was, By design:
  The single-file parquet's wide schema is only knowable once recording ends, so
  its finalize replays the whole msgpack spool. *Reopen:* if a client needs
  `.parquet` output with fast stop — likely shape: record to `.rez`, convert
  offline.

## `.rez` v3 — read path

Source: [`.rez` v3 versus parquet on the read path](journal/2026-08-27-rez-vs-parquet-read-path.md).

- **Read cost on a live/unsealed archive is unmeasured** — Open. Both
  benchmark arms were finalized; hindsight reads a buffer with a live WAL
  tail, which materializes differently. Measure it on the container 6.0.0
  ships on, dendro format v6 (decision 19), whose live tail differs from the
  SQLite container's (dendro `docs/FORMAT-v6.md` §5.1); a measurement on the SQLite container would not carry
  over.

## dendro archives (6.0)

Source: [The layout of a rezolus dendro archive](journal/2026-09-25-dendro-archive-layout.md).

- **A sort key in dendro's `CompactSpec`** — Open. Sorting a task table by
  `(occupant, timestamp)` made a single-thread read 50 to 110 times smaller
  than arrival order. On disk it can go either way: a third smaller on the
  existing recordings, up to 50% larger on the spike's short-lived
  occupants. Compaction already re-encodes,
  so a caller-named sort key sorts off the tick path; segments declare it in
  parquet `sorting_columns`. It is also the reopen condition for the
  changes-only stream (NO-GO in arrival order, "Agent — changes-only
  stream" below).
- **A wide `.rez` segment with tens of thousands of columns cannot be
  read** — Dropped 2026-12-03: 6.x writes slot groups in the long layout, so
  it writes no such segment, and the cited `TableReader` is gone. *Reopen* if
  `recording upgrade` fails on a 5.x archive; a seal on column count would
  belong on release/5.x. Recorded as it was: Open, a defect of the `.rez`
  layout today. A 1 s recording of the
  synthetic spike wrote task segments of up to 90,227 columns (the age bound
  seals them; at 100 ms the 8 MiB cap seals near 11,000). arrow-rs fails on
  the 52,109-column one with `TooManyTables` from the `ARROW:schema`
  flatbuffer verifier (`VerifierOptions::default()`, `max_tables`
  1,000,000, arrow-ipc 58 `src/convert.rs:990`), and `RezReader` reports the
  table as evicted (`crates/rez/src/reader.rs:1289`) because
  `TableReader::reader` returns `None` for a read failure and for eviction
  alike. The busy host's largest segment, 38,388 columns, reads. Two fixes:
  report a read failure as one; and until the long layout, seal a segment
  on column count as well as bytes, rows and age.
- **`docs/labels.md` omits `name` from the identity labels** — Open. cgroup
  slots set it through `SlotIdentity` (`src/agent/bpf/mod.rs:1661`).
- **5.18–5.20 mid-segment occupant changes** — By design. The file does not
  record the new occupant's labels (#1232), so a conversion keeps what the file
  records. Reopen only if a recording from that range needs per-task
  attribution badly enough to accept unlabelled occupants.
- **Show agent restarts from the recorder layer's epochs** — Open. `record`
  and `hindsight` add an epoch entry (with `from_ts` and the process's
  `version`) to the recording's recorder layer when the agent restarts
  mid-recording (older recordings carry `producer_epochs`,
  `docs/journal/2026-10-05-metadata-after-agent-restart.md`), but nothing
  reads them: the viewer could mark each `from_ts` on the timeline
  and `mcp describe-recording` could list the epochs and versions. Reopen when
  a recording that spans an upgrade is being investigated.
- **`RezReader::open_with_pool` has only test callers** — Open, found while
  fixing #1109. `#[allow(dead_code)]` at `crates/rez/src/reader.rs:71`;
  delete it and move its tests to `open_recordings` + `combine`.

## Stream consumers and membership as events (6.0)

Source: metriken `docs/journal/2026-09-30-membership-as-events.md` (phase
5d). The recorder, hindsight (#1385) and the live viewer (#1386) record the
agent's stream, and slot groups travel in the long layout
(`/metrics/stream?layout=long`).

- **What bounds the live viewer's temporary archive** — Open. `rezolus view
  http://agent:4241` records into a temporary dendro archive with no
  retention (`src/viewer/live.rs`), so a viewer left open for days grows
  without bound. Hindsight's retention is the likely answer. Do before 6.0
  if hindsight's retention fits (not a GO criterion; owner to decide);
  otherwise when a long-running live session is reported.

## 6.0.0 release readiness

Source: [Rezolus 6.0.0: release readiness](journal/2026-10-08-6-0-release-readiness.md),
decisions 8 to 19 (2026-11-05 to 2026-12-02) for what 6.0.0 waits for. Its
status table gives each GO criterion's state.

Blocking 6.0.0:

- **dendro format v6 implemented and adopted** — Open (decisions 18 and 19).
  6.0.0 ships on dendro's single-file container, format v6: every 6.x
  writer writes v6 only, and a v4 or v5 `.dendro` is converted to v6 when
  opened (which subcommands convert is settled with the spec). Met
  when v6 is implemented in dendro, metriken, rezolus and systemslab in the
  order decision 19 sets (the spec, a resilience gate, a performance and
  size gate against v5, then adoption).
- **systemslab reads v6** — Open, follows the item above (decision 19
  reopens decision 14). Met for schema 5: systemslab reads schema 5 with
  decision 13's float kinds and decision 15's histogram scale, and its runner
  records `.dendro` (iopsystems/systemslab#6853 and #6855; the pin is on
  rezolus 9961bc9e since #7002).
- **A full `cargo-build` run passes at the commit to be tagged** — Open
  (decision 18). The fork's run at 52186192 passed the Ubuntu 22.04 and
  24.04 debug builds and the check, clippy, rustfmt, audit and wasm-viewer
  jobs. Its 24.04 release build ended with SIGTERM and fail-fast cancelled
  the other release builds, so no release build is shown at 52186192; the
  fixture tests passed on the fork's debug jobs and are not shown in upstream
  CI ([CI](journal/2026-10-08-6-0-release-readiness.md#ci)).
- **dendro storage audit finding 2** — Open; removed for v6 archives once v6
  ships (decision 19 chooses removal). The `immutable=1` fallback reads
  corrupt data while another user's writer is active, which affects in-place
  edits of a finished archive that another user reads
  ([dendro storage audit findings 1 and 2](journal/2026-10-08-6-0-release-readiness.md#dendro-storage-audit-findings-1-and-2-2026-12-02));
  finding 1's rezolus triggers are fixed.
- **Static viewer bundle README** — Open (the documentation-fixes GO
  criterion). The README that `.github/workflows/release.yml:267-271` embeds
  says a `.rez`, `.parquet` or `.parquet.ab.tar` is refused; since #1760 the
  static viewer converts a `.rez` or single-source `.parquet` of up to
  640 MiB on load.
- **CLI help and docs at the tag** — Open (GO criteria). `usage.html`'s
  config example uses `source =`, which 5.29.2 reads; it moves to `alias =`
  in the release PR, since the site deploys from main.

Undecided:

- **metriken-recorder GO check 6** — Open; whether it blocks 6.0.0 is not
  decided. CPU and peak RSS of `record` and `hindsight` against the recorder
  before the library were never measured, so no recorder cost figure exists
  for 6.0 ([Confidence items outside the GO criteria](journal/2026-10-08-6-0-release-readiness.md#confidence-items-outside-the-go-criteria)).

Not blocking:

- **Linux 5.29.2 fixtures with histograms** — Open. A pair of archives
  written by 5.29.2 from a Linux agent, so that histogram reads of a released
  archive are tested; the 5.29.2 fixtures in `tests/fixtures/released/`
  (#1659) were recorded on macOS and hold no histogram data.
- **Cross-version CI job** — Roadmap; deferred past 6.0.0 (decision 11). Its
  5.x binaries against a 6.0 agent and a 6.0 recorder against 5.x agents; its
  5.x-reader leg is dropped, since no 5.x release reads 6.0 output.
- **Smaller test gaps** — Roadmap; deferred past 6.0.0 (decision 11). V3 raw
  `recording convert`, `tests/viewer_smoke.sh` in CI, reading
  `site/viewer/data/mr2-report.dendro` in a test, upgrading a v1 tar archive.
- **More compatibility fixtures and the size comparison** — Roadmap;
  deferred past 6.0.0 (decision 11). A tar `.rez` fixture from a 5.17.1
  prerelease, a parquet fixture from a release before 5.18 and the 6.0
  recording of the 2026-10-08 measurement; the measurement harness and the
  size comparison.
- **24-hour run and release candidate soak** — Dropped 2026-11-05: waived by
  decision 10.
- **Consistent snapshot of a `.rez` a 5.x writer is appending to** — Open;
  does not block 6.0.0. `recording snapshot` refuses a `.rez` (it names
  `recording upgrade`), so the question moves to `recording upgrade`. A v6
  archive is the file alone, with no `-wal` or `-shm` sidecar (dendro
  `docs/FORMAT-v6.md` §1; adopted by decision 19), so `recording snapshot` may
  be unnecessary for v6 archives; decide when rezolus adopts v6.

## Agent — histogram groups with slots (after 6.0)

Source: [The layout of a rezolus dendro archive](journal/2026-09-25-dendro-archive-layout.md).
No sampler has a histogram group with slots. Slot groups travel and are
written in the long layout, which metriken-query reads from 0.31.0
(iopsystems/metriken#165): one row per observation, and a single-slot query
decodes only its pages. Both items are gated on the refresh cost measured at
fleet scale (docs/principles.md principle 16).

- **Per-device block IO latency** — Idea. Tracked in #1241 (no device
  dimension in `blockio`). The `blockio` sampler keeps host-wide histograms
  per `op` for device, queue and total time (`blockio_device_latency`,
  `blockio_queue_latency`, `blockio_total_latency`,
  `src/agent/samplers/blockio/linux/blockio/stats.rs`). BPF memory per
  device at grouping power 3, with one slice per possible CPU (principle 8):
  about 4 KB per CPU per histogram; 12 per device (4 ops × 3 families),
  about 9 MB per device at 192 CPUs; 64 devices, about 585 MB.
- **Per-cgroup runqueue latency** — Idea. Which container waits for CPU,
  where `scheduler_runqueue_latency` has one host-wide histogram. With one
  slice per possible CPU (principle 8), about 4 KB per CPU per cgroup: 3 GB
  at the 4,096-cgroup cap on 192 CPUs. Memory, and a histogram exported per
  live cgroup every tick, are the questions.

## Agent — per-task CPU usage completeness

Source: [The layout of a rezolus dendro archive](journal/2026-09-25-dendro-archive-layout.md),
"Is the per-task data worth keeping". The question came from the insights-model
repo's `docs/signal-gaps.md`, where per-task `task_cpu_usage` missed CPU the
cgroup counters saw.

**Measured on a 32-CPU x86_64 host, kernel 6.12, 2026-09-25/26.** rezolus 5.20.0 agent (its BPF accounting
is identical to `main`'s; only #1244 and #1266 touched this sampler since),
recorded with the current recorder at 1 s, against the kernel's `cpu.stat` per
workload sampled every 0.5 s. Four workloads for 120 s: A, two long-lived CPU
burners; B, 794 processes of 0.3 s; C, `stress-ng --pthread`, about 2.15M
threads (17,900/s), mostly kernel time; D, 84 threads of 2–4 s. Then D alone as
a control (39 threads, 60 s).

| | kernel | rezolus |
|---|---|---|
| user, A–D together | 610.6 core-s | 591.7 (−3%) |
| system, A–D together | 182.3 | 56.3 (**−69%**) |
| D alone, total | 60.7 | 59.9 (−1%) |
| A, live per-task series | 237.0 | 234.4 (−1%) |
| B, live per-task series | 235.9 | 0.0 |
| D alone, live per-task series | 60.7 | 21.0 (35%) |

In every run the cgroup total equalled the per-task totals moved to the
exited counter, so the loss is not between rezolus's own counters. Three
separate mechanisms account for the rest. Fix 1 (accounting that depended on
metadata delivery, the −69% system time) shipped in #1303; the others:

- **Fix 2 — stop losing task events silently** — Open.
  - Count `task_info`, `task_exit` and `cgroup_info` ring buffer drops in
    BPF and surface them in `rezolus status`. A full `cgroup_info` ring
    buffer also leaves a cgroup unnamed: `handle_new_cgroup_read` returns
    `-1` without advancing the serial number, so a later event retries
    (`src/agent/bpf/cgroup.h`), but until one arrives the cgroup's values
    have no `name`.
  - Shrink `task_info`: 192 of its 240 bytes are three 64-byte cgroup path
    names (`src/agent/bpf/task.h`) that the cgroup identity already carries.
    Sending the cgroup id instead fits about four times the events per
    drain.
- **Fix 3 — a per-interval CPU threshold for `task_cpu_usage` export** —
  Idea. `task_min_lifetime` (#1606) and `process_cpu_usage` (#1557) already
  cut the churn cardinality; a threshold would also drop long-lived idle
  threads. *Reopen:* if recordings with `task_attribution` on are still too
  wide.
- **Fix 4a — the reader treats a task series as starting from zero** — Open.
  Short-lived tasks are exported (in the control, about 38 of 39 threads
  appeared), but `rate()` takes a series' first sample as its baseline, so the
  CPU a task used before its first scrape is never counted, and the CPU after
  its last scrape goes to the exited counter. That left 35% of a 2–4 s
  thread's CPU visible per task. With `task_min_lifetime` the first exported
  sample is at least that old, so the loss is at least `task_min_lifetime` of
  CPU per task. The agent zeroes a task's counters at creation
  (`handle_new_task` in `mod.bpf.c`; only for tasks started after the agent
  attached), so the reader can credit the first sample's whole level. The
  fix belongs in metriken-query.
- **Fix 4b — consumers read `cgroup_cpu_usage_exited_tasks`** — Open. A task
  that exits before `task_min_lifetime` (default 1 s) or one interval
  (workload B) is visible only there, by design (`cgroup_exited` in
  `mod.bpf.c`). The insights-model analyses and the `measure-performance`
  skill, both outside this repository, should add it to per-task
  attribution.
- **Threads under one tick of CPU mostly get no series** — By design (the
  kernel's tick accounting). Measured 2026-09-28 on a 32-CPU host at 250 Hz: 180,000 threads
  that each ran 0.5 ms produced 24,976 task series, about 14%, where 12.5% is
  0.5 ms over a 4 ms tick at 250 Hz. `cpuacct_account_field` is charged per
  tick, so a short thread is charged a whole tick or nothing, and totals are
  right on average. Threads of 10 ms nearly all appeared
  (177,854 of 180,000 at 1 s). Where
  `VIRT_CPU_ACCOUNTING_GEN` is active (`nohz_full` CPUs) this may differ; not
  measured. Source: the layout entry's "A synthetic spike".

Also found on these runs, separate from the sampler:

- **Recordings of a 5.22.2-alpha agent end with a row stamped about 940 s
  late** — Open. Seen with a 5.22.2-alpha agent and the recorder before
  #1448: in both recordings of the #1303 build, every table's last row was
  about 940 s past the recording's end, and `rate()` over the recording spans
  the gap. Reproduce with the current agent and recorder before
  investigating; producer-stamped timestamps (#1269) are the first place to
  look.
- **A 5.20-or-earlier recording can attribute a new cgroup's CPU to the
  previous occupant of its CSS id** — By design (fixed forward by #1232). The
  first run's `/rzt.slice` reused id 107, and the 5.20.0 recorder filed all of
  its CPU under `/system.slice/slipwayd.service` for the whole recording.

## Agent — `process_cpu_usage` contention

Source: [Contention on `process_cpu_usage`](journal/2026-10-27-process-cpu-usage-contention.md).
GO, measured 2026-10-31 in a 56-vCPU guest: a sharded table of busy processes
(`process_table`), assigned by the agent.

- **Measure 1 × N on a two-socket or 100+ CPU host** — Open. The table was
  measured in one 7-L3 guest; check that it removes the contention where the
  cost on one copy would be larger.
- **Two entries per bucket in `process_table`** — Open, not needed yet. Two
  busy processes whose tgids hash to one bucket leave one of them on the
  contended slot. Reopen if that is seen.
- **The claim threshold in `process_table`** — Open, not measured. The agent
  gives a bucket to a process using at least half a CPU, so a busy
  single-threaded process, which cannot contend on its slot, can take a
  bucket and hold the one a many-threaded process hashes to. Claiming above
  about 1.5 CPUs would exclude single-threaded processes. No run measured
  either threshold against a mix of single- and many-threaded busy
  processes; that run, with a many-threaded churn workload, decides it.
- **L3-assigned stripes of `process_cpu_usage`** — Dropped 2026-10-31:
  superseded by `process_table` (#1632).
- **Per-CPU write combining** — NO-GO on correctness: up to K − 1 ticks per
  CPU stay uncommitted on nohz-idle CPUs and are dropped at exit. Reopen only
  with a flush that does not depend on ticks and an exit path that keeps
  pending deltas.
- **Process deltas through a ring buffer** — NO-GO (not built): conflicts
  with principles 3 and 6. Reopen if the 64 MiB of `process_attribution`
  maps becomes the problem, with a read-time flush (`BPF_PROG_RUN` on each
  CPU, 5.10).
- **Pending-bank per-CPU cgroup layout** — NO-GO (not built, on reasoning
  rather than measurement). One bank per CPU for the cgroup it last counted,
  about 200 B per CPU: a read racing a flush counts the bank twice or not at
  all, which makes a counter go backwards, and two programs on one CPU
  interleaving the check, add and switch would credit the wrong cgroup. #1450
  took 16 L3-assigned copies per cgroup map (`CgroupCounters`) instead.
  Source: written in #1450 (`2ce58cf6`) into the backlog item "Per-cgroup
  path: read the task group once, through BTF" (`git show
  f789a580:docs/backlog.md`). Reopen condition added 2026-12-03: a flush
  protocol that is atomic with respect to the reader.

## Agent — cgroup slots

Source: [The layout of a rezolus dendro archive](journal/2026-09-25-dendro-archive-layout.md), "Cgroups: long, reversed by the gate".

- **Cgroups past `MAX_CGROUPS` are dropped silently** — Open. `MAX_CGROUPS =
  4096` (`src/agent/bpf/cgroup.h:10`) is rezolus's BPF map size, not a kernel
  limit: the kernel allocates the CPU controller's `css.id` lowest-free with no
  upper bound (`kernel/cgroup/cgroup.c`, `cgroup_idr_alloc(&ss->css_idr, NULL,
  2, 0, …)`). A cgroup whose id is 4,096 or more returns `-1` from
  `handle_new_cgroup_read` (`src/agent/bpf/cgroup.h`) and is skipped at every
  other use of the id (each sampler checks `cgroup_id < MAX_CGROUPS`), with no counter and nothing in
  `rezolus status`. That happens once more than about 4,094 CPU-controller
  cgroups are live, counting dying ones that still hold their ids. Count the
  drops in BPF, surface them as a metric and a `status` degradation, and then
  decide whether the cap should be larger or sized to the host.
- **The memory sampler's cgroupfs root is fixed at `/sys/fs/cgroup`** — Open.
  `memory_cgroup` (`src/agent/samplers/memory/linux/cgroup/mod.rs`, `ROOT`)
  cannot be pointed at a host hierarchy mounted elsewhere. In a container with
  its own cgroup namespace, cgroupfs paths are relative to the container's root
  while the BPF samplers report host-absolute levels, so the two families'
  `name` labels stop matching. Make the root configurable, and decide what
  `name` means when the agent runs inside a namespace. Source: the review of
  PR #1537.
- **Tasks cannot overflow the same way** — By design. `MAX_PID = 4194304`
  (`src/agent/bpf/task.h:14`) equals the kernel's `PID_MAX_LIMIT` on 64-bit
  (`include/linux/threads.h:34`), so every TID fits.

## Agent — drive health sampler

Source: [drive health sampler — Phase 1 (module-free)](journal/2026-07-06-drive-health-sampler.md).
Phase 1 (temperature) + NVMe thermal-throttle counters shipped in #992 via
read-only pass-through ioctls — SATA ATA PASS-THROUGH (`ata.rs`) and NVMe Get Log
Page 0x02 (`nvme.rs`) — no kernel module.

- **NVMe hardware validation** — Open. The NVMe path (Composite temperature,
  the `drive_thermal_throttle_*` / `drive_temperature_{warning,critical}_time`
  counters, Temperature Sensors 1-8 (#1549), EC2 log page 0xD0 (#1455)) is
  fixture-verified only; no NVMe drive was on the GO-check host.
  *Reopen:* confirm on a host with an NVMe drive (bonus: one that has actually
  throttled, to exercise nonzero counters).
- **Time-bounded / synchronous refresh** — Roadmap. `drivehealth` reads on a
  `BlockingWorker` at most once per `interval` (60 s) and publishes the last
  value between reads; the acquisition window shows its age. Read inline
  where measured NVMe/SATA read cost allows. *Gated on* measuring NVMe read
  cost on real hardware. See the journal's "async freshness" design note.
- **SAS (true SCSI) temperature** — Roadmap. SATA (incl. SATA-behind-SAS) ships via
  ATA pass-through; pure-SAS drives need SCSI LOG SENSE page 0x0D. Deferred — no
  SAS-only hardware to verify against.
- **Phase 2 — NVMe SMART-log health (remainder)** — Roadmap. Wear
  (`percentage_used`), available spare, critical-warning bits, media errors,
  power-on hours — extends the Phase-1 NVMe Get Log Page 0x02 read (`nvme.rs`). The
  *thermal-throttle* subset of Phase 2 already shipped in #992.
- **Phase 3 — ATA/SATA + SAS SMART attributes** — Roadmap. Vendor-specific
  attribute parsing (reallocated sectors, etc.) over the pass-through path
  (`ata.rs`).
- **SATA serial label** — Open. Phase 1 leaves `serial` empty for SATA (NVMe serial
  comes from sysfs); SATA serial via ATA IDENTIFY is deferred. *Reopen:* if stable
  SATA fleet identity is needed.
- **Hotplug discovery** — Open. Phase 1 discovers drives once at startup; drives
  added later are missed. *Reopen:* if hotplug matters.

## Agent — filesystem sampler

Source: [Filesystem occupancy sampler — local mounts only](journal/2026-09-12-filesystem-sampler.md).

- **Network mounts** — By design. Never sampled: `statvfs` on a `hard` NFS/CIFS
  mount blocks until the server answers and the timeout is a mount option the
  agent cannot set. Reopen on demand for them; an opt-in needs its own blocking
  budget (bounded thread, per-mount deadline). The sampler's module doc
  (`src/agent/samplers/filesystem/linux/mod.rs`) points here.
- **Event-driven mount-table rescan** — Idea. `poll()` on the mountinfo
  descriptor reports `POLLPRI` on change; a sweep could rescan only then.
  Reopen if a many-thousand-mount host shows the per-sweep parse mattering.
- **`MAX_MOUNTS` = 256** — By design, raised from 64. Mounts past the cap are
  dropped, with a warning when their count changes; tmpfs mounts have their
  own cap, `MAX_TMPFS` = 64. Reopen if a real host exceeds it.
- **Partition-to-drive join** — Open. Tracked in #1217.
- **A network mount stacked mid-sweep** — By design. Covered local mounts are
  dropped and a changed mount id refuses publication, but a network mount
  stacked over a local path between the table read and the `open` can still
  park the sweep thread on the lookup. Reopen if a sweep is ever observed
  parked in `open`.
- **Filesystem context** — Open. Tracked in #1206.
- **Fleet-scale sweep cost** — Open. Measured only on a 3-filesystem host
  with an 87-line mount table; container hosts carry thousands of mount
  lines, and the sampler is on by default. Measure the sweep on a host with
  thousands of mount lines.

## Agent — ext4 samplers

Source: [ext4 telemetry through eBPF](journal/2026-09-28-ext4-sampler.md).
The entry specifies `ext4_journal` (phase 1, implemented and measured),
`ext4_alloc` (phase 2) and per-filesystem counters (phase 3).

- **Fleet probes on more kernels** — Open. Probes 1–3 passed on aarch64
  Debian 13 (`6.12.75`, built-in ext4) and x86_64 Debian 13 (`6.12.63`,
  `CONFIG_EXT4_FS=m` with module BTF, where the sampler runs healthy with
  `tp_btf` twins from module BTF). Still unprobed: RHEL-family (Rocky 10)
  and anything at the 5.8 floor.
- **Per-filesystem sync latency** — Roadmap. Needs histogram groups with slots
  (above, after 6.0) plus a per-thread start map: the `MAX_PID` array
  (32 MB, as `syscall_latency`) or task local storage with a per-sampler
  floor, as `ext4_ops` does (5.12).
- **Phase 3 lookup map** — Open. Built as `BPF_MAP_TYPE_HASH` keyed by
  `dev_t`, userspace-written, BPF read-only (justification in
  `bpf/filesystem.h`). The per-filesystem path costs +914 instructions per
  fsync over the host-wide phase 1 programs (ext4 entry, "Results — phase
  3"), and the bench does not split the hash lookup from the device
  derivation's pointer reads. Measure a bounded linear scan against the hash,
  and a `sb_dev` read cached per program run, before deciding either is worth
  changing.
- **Read latency via `fentry`/`fexit` on `ext4_file_read_iter`** — Idea.
  Writes are timed by `ext4_ops`, and the per-filesystem page-cache miss ratio
  is `memory_pagecache`'s. Check the symbol on the oldest fleet kernel first.
- **Phase 4 measurements left** — Open. Phase 4 (latencies timed in BPF)
  shipped in #1461; not yet run: the `null_blk` fsync throughput bench,
  aarch64, and a pre-6.6 x86_64 kernel where `jbd2__journal_start` is a
  kprobe.
- **Extent-status cache, handle stats, per-page writeback hooks** —
  Idea. `ext4_es_lookup_extent_exit`, `jbd2_handle_stats`,
  `ext4_da_write_pages`, `ext4_da_reserve_space`: all fire per lookup, per
  handle or per page. Measure the rate on a representative workload before
  attaching any of them. The ext4 entry's Phase 4 table gives the
  handle-start rate for one workload.
- **Fast commit** — By design. `ext4_fc_*` off by default; reopen if a fleet
  enables `fast_commit`.
- **Fails on module-ext4 kernels below 5.11** — By design. No module BTF,
  no CO-RE against jbd2 structs; the struct-reading programs fail to load
  and `rezolus status` reports the sampler failed rather than publishing
  zeros.

## Agent — filesystem telemetry gaps

Source: [Filesystem telemetry gaps](journal/2026-09-28-filesystem-telemetry-gaps.md).
Scoping only. Ordered as the entry's plan; each sampler carries the ext4
entry's gates (measured refresh µs, a rate probe before hot hooks, the
bare-metal probe-cost bench for anything at request rate).

- **`balance_dirty_pages` arity** — By design. 12 arguments on every kernel
  seen; the 8-argument form is written but untested until a kernel with it
  is on the rack. `kernel_btf_tracepoint_arg_count` picks; an unknown count reports the hook unsupported.
- **Merged slab caches** — By design. A cache SLUB merges into a same-sized
  pool (`ext4_extent_status` on Debian 13's 6.12) is absent from
  `/proc/slabinfo` under its own name and so from `memory_slabinfo`. Reopen if
  its residency becomes the question; `/sys/kernel/slab/<cache>` resolves
  aliases at one directory walk per cache per sweep.
- **Vacant filesystem slots are null columns** — By design. A slot freed by
  an unmount reads absent. A wide V3 snapshot carries it as a null column
  until reuse, the same trade the `filesystem` sampler makes; the
  long-layout stream `record` reads (#1394) sends no value for it. The
  stored form in an archive was not checked.
- **`ext4_ops` async direct-IO bytes** — By design. `ext4_file_write_iter`
  returns queued for an io_uring/libaio `O_DIRECT` write; its bytes land at
  completion, which the sampler does not hook, so `ext4_write_bytes` misses
  them and the write latency is submission time. Reopen with an
  `iomap_dio_complete`-side hook if a direct-IO workload needs the term.
- **`ext4_ops` on by default** — Open; the default-on decision is pending.
  Measured end to end at +2.26 µs per write+fsync pair (four probes), 12% at
  450 K ops/s, before the per-cgroup changes below. Per-cgroup attribution is
  the option `cgroup_attribution`, off by default, and folded out of the
  loaded program when off. The per-cgroup path moved to `task_group_of()`
  (#1397: ext4_ops 208-217 → 148-156 ns per run) and to 16 shards (#1450).
  Re-measure the per-pair cost on current main before deciding. Gaps entry,
  Deferred, "`ext4_ops` probe cost".
- **Syscall tracepoint type beside another syscall tracer** — By design
  (decided 2026-10-02): keep raw tracepoints, on the assumption that Rezolus is the
  only syscall tracer. They save about 82 ns per syscall there and cost about
  121 ns more beside another tool's classic programs (measured in a KVM
  guest, both samplers on; `docs/journal/2026-10-01-cgroup-path-helper-calls.md`).
- **`xfs_log` log-space latency verified only at zero** — Open. From
  [XFS telemetry](journal/2026-09-29-xfs-samplers.md): `xfs_stats` (#1351)
  and `xfs_log` (#1352, opt-in) shipped, but the log-space latency has only
  ever read 0 (three attempts to fill a 64 MiB log failed). *Reopen* on a
  host with nonzero `xfs_log_space_sleeps`. CIL wait is count only.
  Keeping it off by default is By design: `xfs_log` stays opt-in (1.3 µs per
  log force, by `kernel.bpf_stats_enabled`).
- **Refresh-dispatched sweeps race the snapshot walk** — Open, from
  [XFS telemetry](journal/2026-09-29-xfs-samplers.md) Results — step 1. A
  sweep dispatched by `refresh()` on a `BlockingWorker`
  (`src/agent/samplers/blocking.rs`; every sampler that uses it) can finish
  mid-walk, and metriken-exposition's group builder then widens the group's
  window to the union of two sweeps (`resolve_walk_window`), an interval
  wide. Drive sweeps from a timer, or emit pre-pass values with the pre-pass
  window (a metriken-exposition change). Reopen when a consumer needs the
  band tight.
- **Page-cache bracket design** — Idea. `memory_pagecache` (#1361, opt-in)
  shipped in the cheaper shape recorded in
  [Page-cache hit ratio](journal/2026-09-29-pagecache-hit-ratio.md). The
  bracket design (per-call hit/miss, latency by outcome) stays unbuilt;
  reopen if those are needed.
- **Per-cgroup writeback throttling** — Roadmap. Tracked in #1532. The
  premise that `balance_dirty_pages` needs an inode-keyed lookup on
  `cgroup_ino` is wrong: `handle_balance_dirty_pages`
  (`writeback/mod.bpf.c`) runs from tp_btf/raw_tp in the throttled task's
  context, so `task_group_of()` (`bpf/cgroup.h`) gives the css id
  directly.

## Agent — NVIDIA GPU sampler

Source: PR #1108 (Tegra placeholder gating), grounded in a measured Tegra
recording (single iGPU, 55 min at 1 s).

- **Video engine (NVENC/NVDEC) utilization** — Open. Tracked in #1194.
  Notes for that work, if the issue lacks them: avoid `encoder_sessions()`
  (a per-session `Vec`, unbounded cardinality); NVML calls are library calls,
  not mmap reads, so the change carries a measured per-refresh overhead and a
  cadence decision (principles 13/16/17); verify on Tegra whether the values
  are real or placeholders (#1108).
- **NVML utilization support is Tegra-generation-dependent** — Open, and the
  reason the gating in #1108 is deliberately narrow. NVIDIA's stated position is
  that NVML is not supported on Jetson (users are pointed at `tegrastats`), and
  there are Orin reports of NVML utilization not working; JetPack 7 / Thor
  release notes, by contrast, advertise newly-added NVML GPU monitoring. The
  measured recording behind #1108 shows `utilization_rates().gpu` working, so at
  least one generation populates it — but that is one host, and `utilization_rates`
  is documented only for "fully supported devices", a list Tegra iGPUs are not on.
  Consequence: on a generation where NVML does not populate it, the agent records
  a constant `0`, indistinguishable from a genuinely idle GPU. Note this is
  *main's existing behaviour*, not a regression from #1108 — that PR declined to
  gate `.gpu` rather than introducing the exposure. *Fix:* prefer the nvgpu
  driver's own load node (`/sys/devices/.../<addr>.gpu/load`, permille — the
  source `tegrastats` GR3D reads) as the `gpu_utilization` source when
  `is_tegra_soc()`, which works on every Tegra generation; it is one small sysfs
  read per tick, so per principles 13/16/17 it needs a *measured* per-refresh
  number. Failing that, stamp the SoC `compatible` string into snapshot metadata
  so a consumer can at least tell which generation produced a zero. See #1105
  for the Thor recordings.
- **Per-device Tegra discrimination** — Open. `is_tegra_soc()` reads
  `/proc/device-tree/compatible`, a *host* property, but "no real PCIe link / no
  utilization counters" is a *device* property. A Tegra board carrying a discrete
  PCIe GPU (NVIDIA IGX Orin is `nvidia,tegra234`) would have that card's genuine
  `gpu_pcie_bandwidth` and `gpu_pcie_throughput` suppressed. *Fix:* AND the
  host probe with a per-device discriminator (`Device::bus_type()` or
  `pci_info()`), stored as a `Vec<bool>` beside `gpm_supported`. *Gated on* access
  to a Tegra host with a discrete GPU — the discriminator's behaviour on a Tegra
  iGPU is unverified, and guessing risks breaking the fix on its target platform.
- **Tegra probe is invisible in containers** — Open. `/sys/firmware` is in runc's
  default masked-paths list, so a non-privileged container reads the device tree as
  absent and a genuine Tegra host is treated as not-Tegra (back to recording the
  placeholders). The documented deployments use `--privileged`, which disables
  masking, so the shipped path works; a Kubernetes pod granted only
  `CAP_BPF`/`CAP_PERFMON` does not. Nothing in the recording distinguishes
  "not Tegra" from "couldn't tell". *Fix:* subsumed by per-device discrimination
  above; failing that, make the probe three-valued and surface it in snapshot
  metadata (per the project's surface-errors-not-journald preference).
- **Gating is invisible to operators** — Open. On a Jetson an operator sees
  empty `gpu_pcie_bandwidth` / `gpu_pcie_throughput` charts and cannot tell
  "deliberately not read" from "the sampler broke". #1723 logs
  NVML-unsupported queries at startup but skips the PCIe queries on Tegra
  without saying so; a one-line startup log naming that skip is the cheap
  part. `set_runtime_degraded` (`src/agent/sampler_status.rs`) marks the
  whole sampler degraded and makes `rezolus status` exit 1, so it does not
  fit a deliberate gate, and there is no per-metric status. *Reopen:* if
  per-metric status machinery lands.

## Agent — `cpu_perf` under virtualization

Source: [XFS telemetry](journal/2026-09-29-xfs-samplers.md), Results — step
2, "Also observed". Found by reading the kernel's per-program statistics on
the CI guest while profiling `ext4_ops` and `xfs_log`.

- **`cpu_perf`'s `sched_switch` program costs 20.5 µs per run on a KVM
  guest** — Open. On a guest with an exposed vPMU, `cpu_perf`'s sched_switch
  program costs ~20 µs per switch (two trapped counter reads; measured on
  rezolus 5.20.0, systemslab `01a0edd1-f053-716d-7604-c6261d862311`).
  `cgroup_attribution = false` removes it (#1377). Left: detect a hypervisor
  at init (`hypervisor` CPU flag) and default the program off there.
  Bare-metal cost not measured.
- **A second agent's PMU reservations starve the first** — Open.
  With the image's `cpu_perf` holding the counters, every agent started
  beside it reported `cpu_branch`, `cpu_dtlb` and `cpu_perf` pmu-starved
  ("needs 2/cpu, 1 free"). Expected, but the status line does not say who
  holds them; a hint ("another perf user holds N counters") would save the
  diagnosis. Stop the image's service before a VM bench.

## Agent — per-cgroup I/O attribution

Source: [per-cgroup attribution for block I/O and network samplers](journal/2026-06-16-cgroup-io-attribution.md).
Rezolus attributes CPU, scheduler, syscall and TLB activity per cgroup, but
`blockio_*` is labeled only by `op` and `network_traffic` only by `direction` —
so a hypervisor host cannot answer "which guest is doing this I/O?". Nothing is
built: `blockio/linux/blockio/mod.bpf.c` and `network/linux/traffic/mod.bpf.c`
contain no cgroup references.

- **`cgroup_blockio_operations` / `cgroup_blockio_bytes`** — Open, and first.
  Cleanest attribution story: completion runs in IRQ/softirq context so
  `bpf_get_current_cgroup_id()` is wrong; the issuing cgroup comes off the
  request as `rq → bio → bi_blkg → blkcg → css.id`, a CO-RE read against types
  already in the checked-in `vmlinux.h`. Add the counters to the `blockio`
  sampler's `requests` part (`count_request` in
  `src/agent/samplers/blockio/linux/blockio/mod.bpf.c`). #1241 and #1294 ask
  for the sibling device dimension.
- **`cgroup_network_bytes` / `_packets`, TX first** — Open, after blockio.
  `skb->sk` is populated for locally originated traffic at
  `net_dev_start_xmit`, so TX attributes; at `netif_receive_skb` it is typically
  NULL (pre-demux), so RX does not.
- **Network RX attribution** — Open, and the decision that gates the network
  work. Either accept TX-only at the device hook, or move attribution to the
  socket layer — which overlaps the existing `tcp/*` samplers and so becomes a
  cross-sampler consolidation (principle 11) covering only TCP.
- **Interface as the tenant proxy** — Open, and arguably the *primary* network
  approach rather than cgroup attribution. Each guest already gets a dedicated
  host-side netdev (tap/macvtap/VF representor/veth), `skb->dev` is populated on
  both hooks (solving RX), and the chain is 2 derefs rather than blockio's 4.
  Breaks on kernel-bypass datapaths (OVS-DPDK, vhost-user, SR-IOV passthrough
  without a representor), shared interfaces, and ifindex reuse. Prefer emitting
  interface-keyed metrics and joining `ifname → tenant` downstream (principle
  9). Note `network_interfaces` is global-only today, so this is a real addition
  rather than a relabel. #1184's option 4 (key by interface, resolve topology
  in userspace) proposes the same keying for the stacked-interface double
  count.
- **Per-cgroup blockio size histograms** — By design.
  `MAX_CGROUPS × 496` H2 buckets is ~16 MB per op, ~64 MB for four; with
  the per-CPU slices principle 8 requires, ~3 GB per op and ~12 GB for four
  at 192 CPUs. That breaks the bounded-memory discipline (principles 8, 13).
  *Reopen:* only with config gating or a sparse representation, as its own
  proposal.
- **Counter layout and metric naming** — Open. Use `CgroupCounters` (16
  shards, as `cgroup_cpu_usage` does since #1450), and a distinct
  `cgroup_`-prefixed metric rather than a `cgroup` label on `blockio_*`.
- **Size the tax empirically, don't guess** — Open. Every sampler already exports
  `rezolus_bpf_run_time`/`rezolus_bpf_run_count`; take mean ns per invocation for
  `cpu_usage` as the fleetwide baseline, then measure `blockio_requests` /
  `network_traffic` before and after under fio / a packet generator (principle
  16). Per-event cost is roughly the cgroup tax `cpu/usage` already pays; the
  axis that actually differs is hook firing rate (Mpps / millions of IOPS vs
  tick accounting). The current-task cgroup path costs 6.5–11 ns through
  `task_group_of()`, but the blockio path walks `rq->bio->bi_blkg`, so that
  figure does not cover it.

## Agent — blockio latency (rq-field method)

Source: [blockio latency — drop the map, read rq timestamps](journal/2026-09-03-blockio-latency-rq-fields.md).
The sampler now computes device/queue/total latency from `struct request`'s own
`start_time_ns`/`io_start_time_ns` at `block_rq_complete`, no side map. Deferred
items from that effort:

- **Requeue under load** — Open. `block_rq_requeue` is counted
  (`blockio_requeues`) but does not touch latency state; a requeued request
  measures device latency from its last dispatch (`io_start_time_ns` is
  re-stamped). Not stress-tested (0 requeues on the probe workloads).
  *Reopen:* if `blockio_requeues` is nonzero and device tails look
  anomalous.
- **True partial completions** — Open. Recording is gated on
  `nr_bytes == __data_len` (final completion) for stateless dedup; the
  `nr_bytes < __data_len` branch is unexercised because real partials need SCSI
  residual / specific drivers we could not force. *Reopen:* if a device known to
  do partial completions shows count inflation or low-biased percentiles.
  `count_request` runs on every completion, partials included, so
  `blockio_operations` can exceed diskstats on such devices (#1294).
- **Tag-allocation wait phase** — Idea. `alloc_time_ns` yields a fourth phase
  (`start_time_ns − alloc_time_ns`, the wait for a free request tag — a deeper
  saturation signal than queue wait) but is 0% populated without an active
  iocost/iolatency controller. *Reopen:* expose it where a controller is active.

## metriken — measurement uncertainty (arc)

Source: [measurement uncertainty](journal/2026-07-08-measurement-uncertainty.md).
Phases 1 to 3 (acquisition windows, the archive, rate error bars) shipped
(#1017, #1070); what remains is below. Core lands in metriken; rezolus is the
first consumer.

- **Phase 4 — cross-host clock uncertainty** — Roadmap. NTP offset/frequency/root
  dispersion as a first-class term → honest cross-host correlation.
- **Gauge precision bands** — Idea. Histogram value bands and the MCP
  correlation band landed (journal 2026-07-16, 2026-07-17); statistical
  propagation was rejected for the no-distribution rule. The band term
  belongs in metriken-query.
- **Archive PII posture** — Open. Archives carry `systeminfo` and drivehealth
  serials (#992); the posture is not documented for
  `.dendro` (the entry's "Open questions / logistics", "Security/PII"; the
  drive-health entry calls `serial` potentially sensitive).

## Agent — fentry migration for hot kprobe samplers

Source: [fentry vs kprobe dispatch](journal/2026-09-04-fentry-vs-kprobe-dispatch.md).
Measured: an fentry probe is ~61 ns/call (56%) cheaper than kprobe on a clean
`tcp_sendmsg` (kernel 6.12).

- **Add BTF-gated fentry twins to the remaining kprobe samplers** — Open;
  low value. fentry twins landed for tcp_traffic, cpu_usage, tcp_receive,
  tcp_connect_latency and cpu_bandwidth (#1161-#1168, fallback #1463).
  kprobe-only: tcp_retransmit, cpu_tlb_flush on arm64, network_interfaces'
  tx_timeout hooks, all at low rate; migrate only with a measured gain,
  checked with `scripts/bench-fentry-vs-kprobe.sh` before and after.

## Viewer — investigation workflow (links, events, baselines, checks, MCP)

Five design entries opened 2026-09-28. They share one data model (events in
the manifest, capture ids, the decimated wire) and are ordered by dependency:
links and range events first, then event-anchored alignment, then the family
baseline, then checks, then the MCP tools that expose them.

Source: [Viewer links that carry the whole view](journal/2026-09-28-viewer-link-state.md).

- **Live-mode relative ranges** (`?last=5m`) — Open. Absolute `from`/`to`
  are ignored in live mode. *Reopen:* when live-agent links are requested.
- **`from`/`to` on the experiment side** — Open. The link sets the baseline's
  range override, as a drill-down does; experiment fetches use
  `experimentQueryRange` (`app.js` `queryRangeFromMeta(expMeta)`) and ignore
  it. The experiment window should be `[from − Δ, to − Δ]` with Δ the anchor
  difference, now resolvable per capture through `resolveAnchor`
  (`events/capture_events.js`).
- **`step` in the URL** — Open, one key. Already restored from localStorage.
- **About link prefix** — Open; a trivial bug. `#!/overview` in `app.js` with
  `m.route.prefix = '#'` matches nothing and lands on the default route by
  fallback.

Source: [Events as ranges, phases, and alignment anchors](journal/2026-09-28-events-ranges-and-alignment.md).

- **Run events on each recording's own timeline** — By design. Run events
  are stamped on the recorder's clock and a remote agent's rows on the
  agent's, so markers sit off the rows by the host skew. Every agent is
  streamed in 6.x and a frame arrives up to an interval late, so there is no
  (agent ts, recorder tick) pair to convert with. *Reopen:* if the stream
  handshake or frames carry a clock offset.
- **Numeric anchor editor** — Open, no demand. The `{ kind }` form covers
  the benchmark case; a typed ms offset has a stable base now (the
  recording start) but no control writes one.
- **Compare-mode event markers per capture** — Open. The overlay and split
  charts place the baseline's events by the first capture's anchor; with
  per-capture event lists now in `captureContext`, each capture's events
  could be drawn by its own anchor through `resolveAnchor`.
- **Events from the agent's own status transitions** — Idea. *Reopen:* when
  `/status` carries a transition log rather than current state.

Source: [A baseline built from many recordings](journal/2026-09-28-baseline-from-many-recordings.md).

- **Family named by label from the CLI** (`--baseline arm=nightly` matching
  many) — Open, no demand yet. The family is every attached capture but the
  experiment. Since #1504 the server viewer attaches only an archive's two
  arms and shows the other recordings beside (`src/viewer/mod.rs:1207-1213`),
  so a family band from one archive depends on N-way compare (Viewer — compare
  mode).
- **Per-bucket member count in the tooltip** — Open. `familyBand(...).n` is
  computed (metriken-charts `assets/charts/util/family_math.js`; the change
  lands in metriken first); the tooltip does not show it.
- **Family over heatmaps and percentile charts** — Open. The line case
  shipped (#1331); no reopen condition is recorded for the rest.

Source: [Checks with verdicts, stored in the recording](journal/2026-09-28-checks-with-verdicts.md).

- **Family checks** (`outside_family_sigma`) — Open.
- **Checks from inside the viewer** — Open. *Reopen:* after the CLI has users.

Source: [MCP write-back and tool tiers](journal/2026-09-28-mcp-write-back.md).

- **MCP `set_kpis` (mutating tier)** — Open; no producer of KPI sets on the
  agent side yet. It would sit behind `--allow-mutating` beside
  `remove_events` and write through the annotate KPI path.
- **Skills for other clients** — Open, no demand. The install command's
  client list is the place; the skill text is client-neutral.
- **`annotate --recording k=v`** — Open. `annotate` writes the same events
  into every recording of a multi-recording `.dendro`, so a hand-written
  `run_start` on a combined archive lands at one instant in all of them and
  alignment is a no-op. Parse with `RecordingSelector::parse("--recording",
  pairs)` (`src/parquet_tools/select.rs`) and write through
  `events::add_events_selected`, as MCP `add_event` does.

Related ideas with no entry yet:

- **Section-wide shared crosshair** — Idea. Hover cursor sync exists only
  within a compare group (`ChartsState._compareCursorSubs`,
  metriken-charts' `assets/charts/chart.js`); zoom is already global. A
  section-wide crosshair behind a toggle is a different thing from the
  pin-sync fan-out rejected in #828 and does not reopen that decision.
- **One reference page for time semantics** — Idea. Null propagation in
  compare, cross-cadence evaluation at the slow sampler's rows, the
  acquisition band, the grid and the expanded chart's samples view, and
  decimation are each correct
  and each documented in a different journal entry or in `CLAUDE.md`. A
  single page under `docs/` that states the rules, plus an `llms.txt` index,
  so an agent or a new reader gets them without the archaeology.

## Agent — changes-only stream

Source: [Sending only what changed](journal/2026-09-28-changes-only-stream.md).
NO-GO on size, measured 2026-09-29: on arrival-ordered long tables under
zstd-3, removing unchanged readings saved 25.0% on the busy host and cost
16.5% on the quiet host (rows dropped), or 12.4% and −10.6% (values nulled).

- **Agent: send only changed members; long layout v2** — NO-GO. Reopen when
  the `CompactSpec` sort key (above, "dendro archives (6.0)") lands and
  segments sorted by occupant still carry long runs of repeated values that
  their encoding does not already collapse.
- **Cgroup liveness without a removal event** — Open. A removed cgroup's
  labels stay until its id is reused: there is no removal event. A sweep
  like the one for tasks (`sweep_task_slots` in
  `src/agent/samplers/cpu/linux/usage/mod.rs`, which checks each labelled
  task slot against `task_start_times` after every drain) could check
  labelled cgroup ids against `cgroup_serial_numbers`.

## Tooling / skills

Source: [`document-feature` skill](journal/2026-07-02-document-feature-skill.md).

- **`document-feature` trigger-description optimizer** — Open; blocked. The
  skill-creator `run_loop.py` optimizer needs `ANTHROPIC_API_KEY` + the `anthropic`
  SDK; the `claude` CLI auth doesn't expose the key, so it couldn't run. The
  20-query eval set is bundled at `.claude/skills/document-feature/evals/trigger-evals.json`.
  *Reopen:* when an API key is available.

## Desired future capabilities

Net-new instrumentation/feature ideas — mostly raised during the Exceptions
dashboard work (#873). Each notes *what* and *why it matters operationally*;
implementation is decided per item. These are **Idea**-state (not yet scoped to an
effort); promote one to a journal entry when it's picked up.

- **Hardirq instrumentation** — Idea. Per-CPU hardware-interrupt delivery rate,
  broken down by source (per-device IRQ, IPI, LAPIC timer). Rezolus tracks softirq
  cost per CPU but not hardirq. *Why:* on CPU-isolated hosts any hardirq on an
  isolated CPU is a misconfiguration; on VMs, IPI traffic pays a multiplied VMEXIT
  cost; the LAPIC-timer rate shows whether `nohz_full` actually quiets the tick.
- **Per-CPU block-IO completion distribution** — Idea. `blockio_operations`
  aggregates across CPUs; a per-CPU breakdown shows how completions spread across
  cores. *Why:* lopsided completion (one CPU draining most) signals IRQ-affinity
  misconfig on multi-queue devices — invisible today until tail latency spikes.
- **IO submitter→completer CPU correlation** — Idea. Directly measure the fraction
  of IOs that complete on a different CPU than they were submitted from. *Why:*
  verifies `rq_affinity`; cross-CPU completion routing costs cache/NUMA traffic on
  every IO, and there's no metric that confirms it's working.
- **Protocol-level IO error breakdown** — Idea. `blockio_errors` buckets
  `blk_status_t` into 7 coarse classes; go deeper into protocol codes (NVMe SCT/SC,
  SCSI sense keys) to distinguish Media Error vs Aborted-by-Host vs Capacity
  Exceeded. *Why:* the coarse classes say "is storage misbehaving"; protocol codes
  say "how" — triage without `dmesg` archaeology.
- **Per-cgroup off-CPU latency distribution** — Idea. `cgroup_scheduler_offcpu` is
  a counter (total ns blocked); a per-cgroup histogram distinguishes many-short
  blocks from few-long. *Why:* two cgroups with equal total off-CPU time can have
  very different tail latency — the shape is the diagnostic (long tail → lock/IO
  stalls; short-and-many → scheduler interleaving).
- **System-configuration visibility** — Idea. Block tuning (IO scheduler,
  `rq_affinity`, NVMe queue mode), IRQ affinity and `nohz_full`. CPU
  isolation is `cpu_isolated` (#1729) and #1773 (cpuset limits, per-CPU
  isolation labels). *Why:* lets dashboards flag drift (e.g. a completion
  landing on an `isolcpus` CPU) and lets fleets compare intent vs reality at
  scale.
- **Streaming data adapter for embed-friendly charts** — Idea. The
  `<rezolus-chart>` web component and local WASM data adapter shipped in
  #915. Remaining: a server-streamed (SSE/Datastar) data adapter behind the
  same `Plot`/`View` descriptor and component API for the live server viewer
  (which records `/metrics/stream` into a temporary dendro,
  `src/viewer/live.rs`), plus a `<rezolus-section>` wrapper. *Why:* the
  static file-mode viewer and the live viewer share the frontend without
  forking it.
