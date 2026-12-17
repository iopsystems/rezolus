# Why `hindsight` and `record` cost more than the recorder before metriken-recorder

Opened 2026-12-15, updated 2026-12-17. Status: open. On the releases,
`hindsight` passes check 6 on v6 and fails it on v5 (VmHWM), and `record`
on v6 passes by the letter but is about 11% worse paired by round. `hindsight` CPU:
retention on every tick, fixed in metriken-recorder 0.17.1 (iopsystems/metriken
#481, released in #482). Peak RSS of both tools: the agent's section template stored three
times in each source's metadata; metriken-storage 0.15.2 (iopsystems/metriken
#483, released in #484) drops the identity layers' fold cache, one of the three. Both are taken
at 6.0.0-alpha.213. `record` CPU: spread over dendro's per-tick commit and
the per-frame path; judged on dendro v6 (decision 23 of the readiness
entry). The 2026-12-17 re-runs are under "Check 6 on the releases".

metriken-recorder's GO check 6 failed for `hindsight` (CPU 2.85x polled, 2.79x by wait4; VmHWM
+8.3%) and for `record` (CPU from wait4 +9.8%), against 38122d4e
(6.0.0-alpha.48: dendro 0.4.0, metriken-storage 0.2.1, no metriken-recorder);
see the check-6 item in `2026-10-08-6-0-release-readiness.md`. This entry
names the mechanism of each and records the fix and what is left.

The Linux figures in the sections up to "Check 6 on the releases" are from
SystemsLab, one c7i.large (2 vCPU, x86_64) per job, reading a
6.0.0-alpha.212 agent on the same host. Every build was made there with
rustc 1.100.1, the release profile, `CARGO_PROFILE_RELEASE_DEBUG=0` and
`-C force-frame-pointers=yes`:

- base: 38122d4e (6.0.0-alpha.48)
- cur: fddbfbe9 (6.0.0-alpha.212)
- fix: fddbfbe9 with an unreleased metriken-recorder that gated retention
  the way 0.17.1 now does (a local `[patch.crates-io]`; otherwise
  metriken-recorder 0.17.0)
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

Measured (one 300 s run per arm, per-thread on-CPU time from
`/proc/<pid>/task/<tid>/schedstat`, `perf record -g --call-graph fp` at 499 Hz from 60 s to 240 s):

| arm | dendro-writer on-CPU | process cycles in the perf window | top of the writer's profile |
|---|---|---|---|
| base | 3.95 s | 8.36e9 | `evict_streams` 74.7% of samples |
| cur | 10.63 s | 22.6e9 | `evict_streams` 68.9%, `refresh_newest` 19.6%, SQLite statement preparation 43% |
| fix | 0.84 s | 2.14e9 | `seal_batch` 29.8%; no eviction |

The other threads were 0.5 to 0.6 s in each arm, so cur's 6.7 s over base is
the writer thread. The baseline's hindsight was eviction-bound too; dendro
0.8.3 made each pass about 2.7 times as expensive (writer on-CPU 10.63 s
against 3.95 s).

The fix, released in metriken-recorder 0.17.1 (iopsystems/metriken #481,
released in #482, 714084d): the recorder runs a retention pass for a source once the cutoff
has moved a sixtieth of `retain` since the last pass. The first pass waits
until the cutoff is past the oldest stamp staged, the step restarts when a
stamp falls below the last cutoff, and the retention state resets when the
producer changes. The documented bound: up to two sixtieths of the window
kept beyond `retain`, since sealing and dropping can each lag one step.
`rezolus hindsight --help`, `config/hindsight.toml` and the
`retained_secs` doc in `src/hindsight/http.rs` say so from
6.0.0-alpha.213.

The gating also holds once the buffer is full, when passes do drop rows. On
macOS (local, no LTO, the three builds side by side against one agent, the
420 s after 18 min, so past the 600 s lookback), hindsight used base 1.89 s,
cur 4.73 s, fix 0.72 s of CPU.

Check 6 with the unreleased gating (`scripts/recorder-cost.sh hindsight 5`,
300 passes, 2026-12-15):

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

Measured, 3 rounds per arm, base against fix, reading the normal agent or
the nodash agent on one host:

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

Check 6 with the fix (`scripts/recorder-cost.sh record 5`, 300 passes,
2026-12-15; the fix does not touch `record`, which has no `retain`):

| metric | base median [min, max] | fix median [min, max] | change |
|---|---|---|---|
| CPU s, wait4 | 1.26 [1.25, 1.26] | 1.35 [1.34, 1.36] | +7.1%, disjoint: fails |
| CPU s, polled | 1.13 [1.12, 1.14] | 1.21 [1.20, 1.22] | +7.1%, disjoint: fails |
| VmHWM KiB | 70296 [69616, 70476] | 72952 [72796, 73404] | +3.8%, passes |

A/A floor (fix against fix, interleaved, 5 rounds each): CPU wait4 1.35
[1.31, 1.37] and 1.34 [1.33, 1.36], medians 0.7% apart, the ranges
together 4.5% of the median, so the floor resolves a 5% change; VmHWM
73080 and 73432 KiB. All 30 check-6 runs exited 0.

Against the normal and the nodash agent, 3 rounds per arm:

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

Where the CPU goes, from the profiling runs (one 300 s run per arm, perf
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

## Check 6 on the releases (2026-12-17)

rezolus c2369b03 (a commit on the branch of the PR that added this section, squashed when it
merged; the build is 6.0.0-alpha.213: metriken-recorder 0.17.1,
metriken-storage 0.15.2, dendro 0.8.3) against 38122d4e (6.0.0-alpha.48),
`scripts/recorder-cost.sh` with 300 passes, 5 alternating runs per arm and
an A/A pair (c2369b03 against itself, 5 runs each) after the A/B. Each tool
ran on its own c7i.large, reading a c2369b03 agent on the same host (each
run's `AGENT` line names it: 6.0.0-alpha.213 on the job's own port). Builds
as above (frame pointers, `DEBUG=0`, rustc 1.100.1). All 40 runs exited 0.
Medians with [min, max]:

| tool | metric | 38122d4e | c2369b03 | change | A/A medians [min, max] | check 6 |
|---|---|---|---|---|---|---|
| `hindsight` | CPU s, wait4 | 4.68 [4.65, 4.71] | 1.39 [1.38, 1.41] | -70% | 1.39 [1.37, 1.44], 1.39 [1.38, 1.42] | passes |
| `hindsight` | VmHWM KiB | 65572 [65092, 65856] | 72552 [72016, 72928] | +10.6% | 72432 [71408, 72576], 73004 [72184, 73548] | fails, ranges disjoint |
| `record` | CPU s, wait4 | 1.29 [1.24, 1.30] | 1.34 [1.31, 1.38] | +3.9% | 1.39 [1.37, 1.40], 1.37 [1.36, 1.40] | passes: under 5% |
| `record` | VmHWM KiB | 68920 [67996, 69132] | 75496 [74028, 77368] | +9.5% | 74340 [72396, 77228], 74184 [73332, 77968] | fails, ranges disjoint |

- `hindsight` CPU by the polled figure: 4.56 [4.49, 4.59] against 1.25
  [1.23, 1.26], -73%. The released gating does what the unreleased one did
  on 2026-12-15 (-68%).
- `hindsight` peak RSS by wait4 (it includes the dump at SIGINT): 72692
  [71792, 85560] against 80728 [80364, 83948], +11%, ranges overlapping.
- `record` CPU by the polled figure: 1.16 [1.12, 1.16] against 1.21 [1.19,
  1.25], +4.3%. The A/A pair ran after the A/B and reads 2 to 4% higher
  than the A/B's c2369b03 runs, so the host drifted by about as much as the
  A/B difference; this v5 figure is not the verdict (decision 23).
- The A/A VmHWM ranges of `record` span 72396 to 77968 KiB, 7.5% of the
  median, so `record`'s VmHWM is noisier than `hindsight`'s. On 2026-12-15
  the same comparison read +3.8% in one job and +8.4% in another.
- Source metadata, as bytes of `recording metadata --json` of a 20-pass
  smoke recording: 91,549 at 38122d4e, 546,332 at c2369b03 (830,400 on
  2026-12-15 with metriken-storage 0.15.1). Dropping the fold cache removed
  one of the template's three copies; two remain (the layer's entries and
  the merged key). Both tools' VmHWM gaps on v5 are as large as on
  2026-12-15 (+9.7% `hindsight`; +3.8% and +8.4% `record`), when against an
  agent without the template they were +3.5% and +0.1%: removing one copy
  did not close them.

### On dendro v6 (decision 23), 2026-12-17

No metriken branch built on dendro v0.9.0-alpha.3 yet: the v6 port of
metriken-storage, metriken-recorder and metriken-exposition was a local
branch on dendro v0.9.0-alpha.2, older than metriken-recorder 0.17.1 and
metriken-storage 0.15.2. The v6 build measured here is that branch merged
with metriken main at e8397e1 (the two releases), with every dendro
dependency moved to the v0.9.0-alpha.3 tag (fb69339c), and c2369b03 built
against it through a local, uncommitted `[patch.crates-io]` that points
metriken, metriken-core, metriken-derive, metriken-exposition,
metriken-storage, metriken-recorder, metriken-model, metriken-types,
metriken-query and dendro at those checkouts, with the workspace's dendro
requirement raised to 0.9.0-alpha.3 so the patch applies (decision 24; not
merged). It builds with one dendro in the lock and no unused patch.

Same harness and host class as the v5 run, the same 38122d4e base, and
both arms reading a c2369b03 agent built on v5 (so both recorders read the
same stream). Two c7i.large, one per tool. All 40 runs exited 0.

| tool | metric | 38122d4e | c2369b03 on v6 | change | A/A medians [min, max] | check 6 |
|---|---|---|---|---|---|---|
| `hindsight` | CPU s, wait4 | 4.84 [4.55, 5.01] | 1.47 [1.42, 1.52] | -70% | 1.51 [1.49, 1.52], 1.52 [1.49, 1.53] | passes |
| `hindsight` | VmHWM KiB | 67116 [64920, 67284] | 62584 [61460, 63024] | -6.8% | 63056 [62060, 63604], 62996 [62144, 63580] | passes |
| `record` | CPU s, wait4 | 1.30 [1.05, 1.35] | 1.45 [1.19, 1.48] | +11.5% | 1.28 [1.26, 1.38], 1.27 [1.25, 1.29] | by the letter passes, ranges overlap; see below |
| `record` | VmHWM KiB | 70104 [67292, 70324] | 62120 [61676, 62816] | -11.4% | 63028 [62260, 63496], 63420 [62512, 63668] | passes |

`record` CPU on v6:

- The ranges overlap only through round 1, where both arms ran about 20%
  below their other rounds (1.05 and 1.19 s). Paired by round, the v6 build
  used more CPU in all five: +13%, +21%, +7%, +11% and +10%.
- By the polled figure: 1.16 [0.94, 1.21] against 1.34 [1.09, 1.38],
  +15.5%.
- The host drifted by more than the difference between phases: the same
  v6 binary read 1.45 s in the A/B and 1.27 to 1.28 s in the A/A an hour
  later. Only the alternating comparison controls for that.
- An earlier v6 run of the same two builds read the image's own 5.28.0
  agent on port 4241, through a mistake in the job script that left
  `AGENT` unset. There `record` CPU was 0.97 [0.96, 0.99] against
  1.09 [1.08, 1.12], +12.4% with disjoint ranges. It is not used for the
  verdict, since the agent was not the one check 6 names, but it points the
  same way.
- So by the letter of check 6 `record` passes on v6, and in substance it is
  about 11% worse. Whether it passes is for the owner.

Where `record`'s extra CPU on v6 goes. Two profiling runs per arm on the
`record` host, after the A/A pair: per-thread on-CPU from schedstat at the
end of the 300 s run (before the finalize), and `perf record -g --call-graph
fp` at 999 Hz from 60 s to 240 s.

| run | dendro-writer s | other threads s | perf cycles, 60-240 s | writer share of cycles |
|---|---|---|---|---|
| base 1 | 0.77 | 0.51 | 2.27e9 | 67.6% |
| base 2 | 0.74 | 0.44 | 2.30e9 | 68.5% |
| v6 1 | 0.86 | 0.54 | 2.78e9 | 69.5% |
| v6 2 | 0.83 | 0.53 | 2.74e9 | 69.3% |

- By schedstat the gap is about 0.15 s, the same as the wait4 gap. About
  0.09 s of it is in the dendro writer thread and about 0.06 s outside it.
- In the perf window, the writer's cycles rise from about 1.55e9 to 1.92e9
  and the rest from about 0.72e9 to 0.85e9, so three quarters of the extra
  cycles are in the writer.
- Inside the v6 writer, `commit_tick` is 28% of all samples. Two parts of
  it have no counterpart in the v5 writer:
  - `v6::space::Space::on_commit`: 13 to 14% of samples, most of it an
    unstable sort of `space::Pin`s (10 to 11%).
  - `v6::catalog::Catalog::clone`: 9% of samples. It is a clone of the
    catalog's `BTreeMap`s, live rows included, made on every commit.
- The base writer spends its commit in SQLite instead:
  `insert_wal_rows_batch` is 18 to 20% of its samples, and
  `pagerWalFrames` is 11 to 12%.
- Outside the writer, the per-frame path is metriken-recorder's
  `Driver::on_stream_event` (18 to 19% of v6 samples), against
  `handle_stream_event` at 38122d4e (19%), as on v5.
- So most of v6's extra `record` CPU is dendro v6's per-commit bookkeeping
  in the writer thread: the space sort and the catalog clone.

Memory over the run, polled each minute on the profiling runs: `record` and
`hindsight` VmHWM rise in steps when segments seal (about 120 s and
240 s), and the v6 build's RSS stays between 38 and 56 MB from 120 s on,
with no trend upward within 300 s. Unbounded per-occupant state under series
churn with retention would show over hours, not here.

On the v6 build, `cargo test --bin rezolus -- hindsight recorder` passes
91 tests and fails one: `a_dendro_buffer_plateaus_across_many_evict_cycles`
(at most 4097 pages over ticks 0-100, then 10241 pages, 0 free, over ticks
100-400). That test drives the test-only `HindsightBuffer` writer with
retention, and on v6 the file does not stop growing within it.

## Ruled out

- dendro's `apply_connection_pragmas`: unchanged between 0.4.0 and 0.8.3
  (dendro maintainers, 2026-12-15).
- Anything outside the writer thread for hindsight's CPU: the other threads
  account for at most 0.1 s of the 6.7 s difference.

## Decisions (owner)

- 2026-12-14: check 6 blocks 6.0.0 (readiness entry, decision 20).
- 2026-12-15: CPU from wait4 (`rusage_cpu_s`, which includes the
  finalize) decides check 6, not the polled figure (decision 21).
- 2026-12-16: the template stored three times is fixed by storing the
  identity layers without their fold cache (decision 22). Released in
  metriken-storage 0.15.2: with a 174,128-byte template a source's metadata
  goes from 584,074 to 379,230 bytes.
- 2026-12-16: `record`'s CPU is judged on the dendro v6 build, not on v5
  (decision 23).
- 2026-12-16: rezolus takes dendro and metriken only as crates.io
  releases; no git dependency or `[patch]` is committed. A v6 build for
  measurement uses a local, uncommitted `[patch]` (decision 24).

## Left to do

- `record` CPU on v6: about 11% worse paired by round, and passing by
  the letter of check 6 only because one round of each arm ran low. The
  owner decides whether that passes. If it is to be closed, the place is
  dendro v6's per-commit work in the writer thread (`Space::on_commit`'s
  sort of `Pin`s and the `Catalog` clone), which is dendro's.
- Both tools' VmHWM on v5 still fails (+10.6% `hindsight`, +9.5% `record`).
  On v6 both are below base, so this matters only if 6.0.0 ships on v5,
  which decision 19 rules out.
- The v6 metriken port has to be rebased onto dendro v0.9.0-alpha.3 and
  the two releases, and released, before rezolus can take v6 (decision
  24). The v6 file growth that `a_dendro_buffer_plateaus_across_many_evict_cycles`
  shows has to be checked there.
- A long `hindsight` run on v6 with series churn, for the per-occupant
  state that the 300 s runs cannot show.
