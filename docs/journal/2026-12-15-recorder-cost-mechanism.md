# Why `hindsight` and `record` cost more than the recorder before metriken-recorder

Opened 2026-12-15 (REZOLUS-85). Status: open. `hindsight` CPU: retention
on every tick, fixed in metriken-recorder (not yet released or taken here).
Peak RSS of both tools: the agent's section template stored three times in
each source's metadata, not fixed. `record` CPU: spread over dendro's
per-tick commit and the per-frame path, not fixed.

metriken-recorder's GO check 6 failed for `hindsight` (CPU 2.85x, VmHWM
+8.3%) and for `record` (CPU from wait4 +9.8%), against 38122d4e
(6.0.0-alpha.48: dendro 0.4.0, metriken-storage 0.2.1, no metriken-recorder);
see the check-6 item in `2026-10-08-6-0-release-readiness.md`. This entry
names the mechanism of each and records the fix and what is left.

All Linux figures are from SystemsLab context
01a27af8-19bc-708c-2d5b-9dd2cae00a86, one c7i.large per job,
reading a 6.0.0-alpha.212 agent on the same host. Every build was made in
that context with rustc 1.100.1, the release profile,
`CARGO_PROFILE_RELEASE_DEBUG=0` and `-C force-frame-pointers=yes`:

- base: 38122d4e (6.0.0-alpha.48)
- cur: fddbfbe9 (6.0.0-alpha.212)
- fix: fddbfbe9 with metriken-recorder taken from metriken commit 2d70813
  (`[patch.crates-io]`; otherwise metriken-recorder 0.17.0)
- nodash: fddbfbe9 with an environment switch that leaves `dashboard` out of
  the agent's stream handshake; used only as an agent, to measure what the
  template costs a recorder

## hindsight CPU: a retention pass on every tick

A `Recorder` with `retain` (hindsight sets it to the lookback) called
`SourceRecorder::evict_before` after every commit, and that sends dendro's
writer two `evict_streams_before` passes. dendro 0.8.3's
`ArchiveMut::evict_streams` runs, for every stream of the source and in a
`BEGIN IMMEDIATE` transaction: `record_stream_bounds` (an
`execute_batch(BOUNDS_SQL)` and an upsert into `bounds` that reads the
stream's WAL rows and segments), a `COUNT`, two `DELETE`s and the
caller-row eviction with its own bounds upsert, each statement prepared
anew. The writer then refreshes each stream's newest row
(`refresh_newest`). dendro 0.4.0's pass was a `COUNT` and two `DELETE`s per
stream. A pass costs this whether or not anything is old enough to drop, and
in check 6 nothing is: the lookback (600 s) is longer than the run (300 s).

Measured (experiment 01a27b18-aba7-71af-062b-8f11ffe6605e, one 300 s run
per arm, per-thread on-CPU time from `/proc/<pid>/task/<tid>/schedstat`,
`perf record -g --call-graph fp` at 499 Hz from 60 s to 240 s):

| arm | dendro-writer on-CPU | process cycles in the perf window | top of the writer's profile |
|---|---|---|---|
| base | 3.95 s | 8.36e9 | `evict_streams` 74.7% of samples |
| cur | 10.63 s | 22.6e9 | `evict_streams` 68.9%, `refresh_newest` 19.6%, SQLite statement preparation 43% |
| fix | 0.84 s | 2.14e9 | `seal_batch` 29.8%; no eviction |

The other threads were 0.5 to 0.6 s in each arm, so cur's 6.7 s over base is
the writer thread. The baseline's hindsight was eviction-bound too; dendro
0.8.3 made each pass about 2.9 times as expensive.

The fix (metriken branch `task/rezolus-85-retain-step`, 2d70813 and
CHANGELOG be9a4f6): `Recorder::commit` runs a pass for a source only once
the cutoff is past the first stamp it staged, and then once the cutoff has
moved `retain / 60` since the last pass (`retention_cutoff`,
`RETAIN_STEPS`). A buffer holds at most a sixtieth of the window more than
before. Retention remains per tick for windows shorter than 60 ns, so the
existing 400 ms test (`retention_evicts_rows_older_than_the_window`) is
unchanged; `retention_runs_once_the_cutoff_has_moved_a_step` covers the
step.

The fix also holds once the buffer is full, when passes do drop rows. On
macOS (local, no LTO, the three builds side by side against one agent, the
420 s after 18 min, so past the 600 s lookback), hindsight used base 1.89 s,
cur 4.73 s, fix 0.72 s of CPU.

Check 6 with the fix, experiment 01a27b51-50de-715e-e4b4-4e552f440085, job
`check6` (`scripts/recorder-cost.sh hindsight 5`, 300 passes):

| metric | base median [min, max] | fix median [min, max] | change |
|---|---|---|---|
| CPU s, wait4 | 4.39 [4.07, 4.46] | 1.39 [1.27, 1.43] | -68%, passes |
| CPU s, polled | 4.26 [3.97, 4.34] | 1.20 [1.11, 1.26] | -72%, passes |
| VmHWM KiB | 65980 [64752, 66376] | 72396 [71080, 72752] | +9.7%, disjoint: fails |
| peak RSS KiB, wait4 | 66028 [64752, 78264] | 88284 [83580, 100772] | +34%, disjoint: fails |

## hindsight peak RSS and the archive's size: the source's metadata

The agent sends its section template (`dashboard`, about 170 KB) in the
stream handshake (`handshake_metadata` in
`src/agent/exposition/http/mod.rs`). metriken-storage's identity layers
(`layers::LayerDoc`) store each layer as its entries plus a cache of their
fold, and the source's top-level metadata holds the merged result, so the
template is stored three times, twice as JSON inside a JSON string. The
recorder layer does the same with `descriptions` (about 67 KB). A cur
recording's source metadata is about 800 KB (830400 bytes of
`recording metadata --json` in the job, 801682 bytes of `sources.metadata`
locally); base's is about 70 KB. That row is what grows the archive (on
macOS, a 300 s `record`: 1.44 MB cur, 0.63 MB base; segments about equal,
`sources` 807 KB against 74 KB) and it is rewritten whenever dendro updates
the row: its heartbeat does so every 5 s (`HEARTBEAT_INTERVAL`,
`UPDATE sources SET heartbeat = ...`), and SQLite rewrites the whole record
with its overflow pages.

Measured, job `mechanism` of the same experiment (3 rounds per arm, base
against fix, reading the normal agent or the nodash agent on one host):

| agent | VmHWM KiB base | VmHWM KiB fix | change | peak RSS KiB (wait4) base / fix |
|---|---|---|---|---|
| normal | 67248 [65448, 67716] | 72432 [71812, 72996] | +7.7% | 67964 / 85140 |
| nodash | 67312 [67284, 67372] | 69640 [69392, 69720] | +3.5% | 72700 / 71156 |

Without the template, fix's VmHWM is within 5% of base's and its peak RSS
at the dump is no higher. CPU did not move with the template in this
comparison (wait4 median fix 1.23 s with it, 1.25 s without; base 3.67 s,
3.58 s): hindsight's CPU is the retention pass, its memory is the metadata.
The smoke recordings of the job show the switch worked: 830400 bytes of
`recording metadata --json` and three mentions of `"dashboard` against the
normal agent, 243578 bytes and none against the nodash agent.

## record: peak RSS is the metadata, CPU is the per-tick write path

Check 6 with the fix (job `check6`, `scripts/recorder-cost.sh record 5`,
300 passes; the fix does not touch `record`, which has no `retain`):

| metric | base median [min, max] | fix median [min, max] | change |
|---|---|---|---|
| CPU s, wait4 | 1.26 [1.25, 1.26] | 1.35 [1.34, 1.36] | +7.1%, disjoint: fails |
| CPU s, polled | 1.13 [1.12, 1.14] | 1.21 [1.20, 1.22] | +7.1%, disjoint: fails |
| VmHWM KiB | 70296 [69616, 70476] | 72952 [72796, 73404] | +3.8%, passes |

A/A floor (fix against fix, interleaved, 5 rounds each): CPU wait4 1.35
[1.31, 1.37] and 1.34 [1.33, 1.36], medians 0.7% apart, the ranges
together 4.5% of the median, so the floor resolves a 5% change; VmHWM
73080 and 73432 KiB. All 30 check-6 runs exited 0.

Job `mechanism`, 3 rounds per arm:

| agent | CPU s wait4 base | CPU s wait4 fix | change | VmHWM KiB base / fix |
|---|---|---|---|---|
| normal | 1.22 [1.20, 1.23] | 1.26 [1.24, 1.27] | +3.3% | 70364 / 76248 (+8.4%) |
| nodash | 1.13 [1.11, 1.19] | 1.25 [1.25, 1.26] | +10.6%, disjoint | 70208 / 70264 (+0.1%) |

So `record`'s peak RSS gap is the template in the source's metadata, as for
`hindsight`, and its CPU gap is not: it is there, as large, without the
template. (A local macOS comparison had suggested otherwise: one 300 s run
each of the cur `record` against a normal and a nodash agent retired 2.02e9
and 1.79e9 instructions. On Linux the CPU difference does not follow the
template; the macOS figure is one run per arm on a laptop and is not used.)

Where the CPU goes, from experiment 01a27b18 (one 300 s run per arm, perf
at 499 Hz for 180 s, about 600 samples per run, so each percent is about
six samples). The two builds' functions differ (the recorder moved into
metriken-recorder, dendro's writer was restructured), so only coarse units
compare. Cycles in the window, base against cur: total 2.02e9 against
2.13e9; dendro's writer loop 1.21e9 against 1.26e9; inside it the COMMIT
path (`execute_batch`, mostly `pagerWalFrames` writing WAL frames) 0.28e9
against 0.52e9, partly offset by cheaper seals (`materialize` 0.41e9
against `materialize_after` 0.31e9); the per-frame path (rezolus
`handle_stream_event` 0.33e9 against metriken-recorder
`Driver::on_stream_event` 0.37e9). Per-thread on-CPU at 300 s: writer 0.77 s
against 0.85 s, the async threads about 0.45 s against 0.55 s. No single
function accounts for the gap; it is spread over the writer's per-tick
commit (more WAL frames per tick) and the per-frame path. That is as far as
these profiles go; a profile at a higher rate over several runs is the next
step if the gap is to be closed rather than accepted.

## Ruled out

- dendro's `apply_connection_pragmas`: unchanged between 0.4.0 and 0.8.3
  (DENDRO lead, 2026-12-15).
- Anything outside the writer thread for hindsight's CPU: the other threads
  account for at most 0.1 s of the 6.7 s difference.

## Left to do

- Release metriken-recorder with 2d70813, take it in rezolus, and update the
  text that says retention runs every tick (`rezolus hindsight --help` in
  `src/hindsight/mod.rs`, the comment above `recorder_cfg.retain`, and the
  retained-span bound documented in `src/hindsight/http.rs`).
- The metadata (peak RSS of both tools, and the archive's size): the
  agent's 170 KB template is stored three times in every source, and dendro
  v5 rewrites the row on each heartbeat. Options, none taken here: store the
  identity layers without their fold cache (metriken-storage; a local
  prototype, metriken branch `proto/rezolus-85-layer-cache` 4daa313, cut a
  `record` source's metadata from 802 KB to 521 KB and its max RSS on macOS
  from 42.8 MB to 39.5 MB, one run each); keep the template out of the
  layers' entries; or send it as a dendro document rather than metadata.
  Each changes a stored format and is the owner's call. dendro v6 (decision
  19) stores sources differently and was not measured here.
- `record` CPU (+7.1% by wait4, disjoint, against an A/A floor of 4.5%): no
  single function; dendro's per-tick commit writes more WAL frames and the
  per-frame path costs more. Whether to close it or accept it against v6 is
  open.
