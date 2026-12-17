# Rezolus 6.0.0: release readiness

**Status: OPEN.** Plan opened 2026-10-08, updated 2026-12-17. At 52186192
`Cargo.toml` was at `6.0.0-alpha.178`; no `v6.*` tag exists and the latest release is v5.33.2.
Every GO criterion's status at 52186192 is under "Status at 6.0.0-alpha.178"
below.
This entry lists what has to be true before 6.0.0 is tagged and in what order,
and records the decisions taken on 2026-10-08, 2026-10-12, 2026-11-05,
2026-11-06, 2026-11-12, 2026-12-01, 2026-12-02, 2026-12-14, 2026-12-15 and
2026-12-16 (decision 18's
conditions confirmed; its container condition resolved by decision 19). On 2026-10-12
6.x became `.dendro`-only for writing, decision 1 was withdrawn (an agent
older than 5.21.0 is refused), and 6.0.0 now waits for metriken path steps 4
to 7, the viewer move included. On 2026-11-05 and 2026-11-06 (decisions 8
to 14) decision 7 was narrowed to what is merged, the 24-hour run and the
release candidate were waived, several items were deferred, and 6.0.0 was
made to wait for three Prometheus ingestion fixes and for systemslab to read
and record `.dendro`. On 2026-11-12 (decisions 15 to 17) Prometheus series
became stored as the exporter serves them, replacing decision 13's renaming,
an endpoint lost mid-run stopped changing `record`'s exit status, and the
RPM upgrade fix joined the release. On 2026-12-01 (decision 18) tagging was
held until dendro's single-file container is settled, and on 2026-12-02
(decision 19) the container was adopted: 6.0.0 ships on dendro format v6. On
2026-12-14 (decision 20) metriken-recorder's GO check 6 was made to block
6.0.0; measured on 2026-12-15 (UTC), `hindsight` failed it. On 2026-12-15
and 2026-12-16 (decisions 21 to 24) the wait4 CPU figure became the
verdict, the template's fold-cache copy was dropped, `record`'s CPU was
moved to the v6 build, and rezolus was held to crates.io releases of dendro
and metriken. The parent issue is #1224, closed.

Related entries in other repositories, opened the same day:

- metriken `docs/journal/2026-10-08-one-recording-stack.md`: one recording,
  exposition and viewing stack for every metriken producer, and readers for
  other languages. Its 2026-10-12 update and metriken
  `docs/journal/2026-10-12-metriken-recorder.md` (path step 4) record the
  decisions this entry took over on 2026-10-12.
- systemslab `docs/journal/2026-10-08-dendro-artifacts.md`: reading and then
  recording `.dendro` artifacts.
- cachecannon `docs/journal/2026-10-08-dendro-recording.md` and llm-perf
  `docs/journal/2026-10-08-dendro-recording.md`: getting each load generator
  into the same archive as the agent.

## Status at 6.0.0-alpha.178 (2026-12-01)

Checked at upstream/main 52186192. Each row is one GO criterion from the
list at the end of this entry. The container and full `cargo-build` rows are
decision 18's; the container row was updated on 2026-12-02 for decision 19.
The last row is decision 20's, added on 2026-12-15 (UTC) and updated on
2026-12-17.

| GO criterion | Status | Evidence |
|---|---|---|
| Fixture tests pass in CI | Passed on all four fork debug jobs at 52186192; not shown in upstream CI | `tests/released_archives.rs` runs in `cargo.yml`'s `test` step (`cargo test --workspace --exclude viewer --tests --bins`). The fork's run 46772827691 at 52186192 passed it on `build-ubuntu-22.04-debug` and `build-ubuntu-24.04-debug`, and, in the run's second attempt, on `build-macos-latest-debug` and `build-ubuntu-26.04-debug`. It also passed locally on macOS (aarch64). See "CI" below |
| Endpoint detection; agents older than 5.21.0 refused, with tests | Met | metriken-recorder `detect`; `src/recorder/agent_probe.rs` tests `an_unstreamable_agent_is_refused_by_version_pointing_at_a_5x_recorder`, `an_agent_without_a_stream_is_refused_by_version`, `predates_stream_compares_the_release` |
| No 6.x mode writes `.rez`, parquet or raw | Met | Every row of the inventory below is removed or writes `.dendro` (#1554, #1657, #1758, #1760) |
| No `RezArchive`, `StreamRecorderV3`, `MsgpackToParquet`, `ArrowWriter`, `copy_recordings_into` outside tests | Met | `git grep` over `src/`, `crates/viewer`, `crates/report-save` finds `ArrowWriter` only inside `mod tests` (`crates/report-save/src/lib.rs:436`, `src/parquet_tools/ab_tarball.rs:131`, `src/parquet_tools/combined_parquet.rs:447`) and in decision 12's staging writer (`combined_parquet.rs:369`), and none of the other four |
| Callers that ask `record` for parquet or `.rez` record `.dendro` | Met | The in-repository callers since #1446; systemslab's runner since iopsystems/systemslab#6853 |
| metriken path step 4 released, rezolus on it | Met | `Cargo.lock`: metriken-recorder 0.16.0 |
| Prometheus ingestion fixes, stored as served | Met | #1689; `Cargo.lock`: metriken-storage 0.14.2, metriken-query 0.52.2 |
| systemslab reads schema 5, float kinds, histogram scale; runner records `.dendro` | Met | Decision 14's 2026-12-01 status |
| RPM upgrade keeps units enabled and running | Met | #1692 |
| hindsight explains its startup refusal and creates nothing | Met | `tests/hindsight_dump.rs` |
| `site/docs/usage.html` uses `alias =` | Open, by plan | Its config example still has `source = "rezolus"` and `source = "my-service"`; the plan puts the change in the release PR, because the site deploys from main |
| Upgrade page and documentation fixes merged | Open | The static viewer bundle's README (`.github/workflows/release.yml:267-271`) says a `.rez`, `.parquet` or `.parquet.ab.tar` is refused; since #1760 the static viewer converts a `.rez` or single-source `.parquet` of up to 640 MiB on load. The rest describe current behaviour: `site/docs/upgrade.html`, `site/docs/usage.html`, `site/docs/architecture.html`, `config/hindsight.toml`, `src/mcp/skill/SKILL.md`, `docs/usage.md`; `export_query` and `--export-dir` appear only in `docs/backlog.md` and a test of the flag's refusal |
| Homebrew formula at the release, or bump automation fixed | Met | The tap's `Formula/rezolus.rb` is at 5.33.1, the latest stable tag; its only open PR is a dependabot bump of its actions |
| dendro's single-file container adopted or rejected (decision 18) | Open, decided; implementation pending | Adopted by decision 19 (2026-12-02): 6.0.0 ships on dendro format v6. Not yet specified, built or measured; the order is in decision 19 |
| A full `cargo-build` run passes at the commit to be tagged (decision 18) | Open | See "CI" below |
| dendro storage audit finding 2 removed or fixed | Open; removed for v6 archives once v6 ships | Decision 19 adopts the container that removes it. See "dendro storage audit findings 1 and 2"; finding 1's rezolus triggers are fixed (added 2026-12-02 at 6.0.0-alpha.181) |
| `record` and `hindsight` pass metriken-recorder GO check 6 (decision 20) | Open; on the releases (6.0.0-alpha.213) and dendro v6, `hindsight` passes and `record` passes by the letter but is about 11% worse paired by round, for the owner; on v5, both fail on VmHWM | Added 2026-12-15 (UTC), measured at 6.0.0-alpha.209 against 6.0.0-alpha.48: `hindsight` CPU +185% and VmHWM +8.3%, ranges disjoint; `record` CPU from wait4 +9.8% with ranges disjoint (decision 21 makes it the verdict). Re-run 2026-12-17 on metriken-recorder 0.17.1 and metriken-storage 0.15.2, on v5 and on a local v6 build: see the check-6 item under "Confidence items outside the GO criteria" and `2026-12-15-recorder-cost-mechanism.md` |

### CI

The fork's run at 52186192 (brayniac/rezolus 46772827691, from syncing
the fork's `main`) passed every step, smoketest and sampler health
included, on `build-ubuntu-22.04-debug` and `build-ubuntu-24.04-debug`, and
the `check`, `clippy`, `clippy-deny`, `rustfmt`, `audit`,
`test-developer-mode` and `wasm-viewer` jobs. In its first attempt
`build-ubuntu-24.04-release` ended with exit 143 (SIGTERM) during its
build step after 11 minutes, and fail-fast cancelled the macOS, 26.04 and
22.04 release jobs and the macOS and 26.04 debug jobs. The second attempt
(2026-12-02) ran those six jobs again and all passed, so every job of the
workflow, the release builds included, has passed at 52186192. The fork's
run at 04ade616 (2026-11-18, 44394785001) failed in
`build-ubuntu-26.04-release` after 55 minutes.

Both fork failures are the GitHub-hosted runner going away, not a build or
test failure (checked 2026-12-04):

| Job | Image, host | Ran | Step | Last output |
|---|---|---|---|---|
| 143090563892, 24.04 release, run 46772827691 attempt 1 | `ubuntu-24.04` 20261129.29.1, AWS us-east-1 | 11 min 29 s | `build` | `Compiling viewer v0.1.0` at 23:54:34, nothing for 3 minutes, then at 23:57:30 `##[error]The runner has received a shutdown signal. This can happen when the runner service is stopped, or a manually started runner is canceled.` and `Process completed with exit code 143.` |
| 135121733425, 26.04 release, run 44394785001 | `ubuntu-26.04` | 55 min | none recorded | No log (the logs API returns `BlobNotFound`). Annotation: "The hosted runner lost communication with the server. Anything in your workflow that terminates the runner process, starves it for CPU/Memory, or blocks its network access can cause this error." |

Ruled out for both jobs:

- Job timeout. No job in `.github/workflows/cargo.yml` sets
  `timeout-minutes`, so the limit is GitHub's default of 360 minutes; the
  jobs ended at 11 and 55 minutes.
- Cancellation by a newer push. Push runs take `github.run_id` as their
  concurrency group and `cancel-in-progress` is false for pushes, so no
  run cancels a push run. A cancelled job ends `cancelled` with "The
  operation was canceled", as the jobs fail-fast stopped did; 143090563892
  ended `failure` with the shutdown message.

Ruled out for 143090563892 only, since 135121733425 has no log and run
44394785001 was not rerun:

- Disk full. The log of 143090563892 has no `No space left on device`.
- A deterministic cost of the code or the image. The second attempt of the
  same commit passed `build-ubuntu-24.04-release` in 35 minutes
  (143682543857, image 20261122.23.1, AWS us-west-2), and upstream's
  144688354302 passed it on the failing image version 20261129.29.1 (Azure
  centralus, bc4a79e8). None of the three had a warm cache: each logs `No
  cache found.` from `rust-cache`. This does not rule out memory use that
  varies from run to run.
- Differing runner limits. Both repositories are public, and GitHub's
  standard hosted runners for public repositories are one size whichever
  account owns the repository; neither job logged `nproc` or `free`, so
  this rests on GitHub's documentation. The host cloud does not decide it
  either: the failure ran on AWS, and the passing second attempt did too.

At 04ade616 a deterministic cost is not excluded, though the 26.04 release
job passed on the fork at 52186192 (143682543890) and in every listed
upstream push run on `main` from 40740621244 on except 41086380136.

Upstream does not fail this way. The 34 `cargo-build` push runs on `main`
that the runs API listed on 2026-12-04, from 40355338902 (2026-10-26) to
47228292510 (2026-12-03), ran 124 release jobs (the 12 runs before
40740621244 have no 26.04 jobs): 120 passed in 8 to 64 minutes (Linux 13 to
46, macOS 8 to 64), one failed with exit 101 (41086380136,
`build-ubuntu-26.04-release`, a build or test failure), and fail-fast
cancelled the other three of that run. None lost its runner. The count
depends on the runs listing, which has a gap described below. Pull requests
build debug only (the `setup` job), and #1771, #1775 to #1777, #1779 to
#1781, #1783 and #1786 merged into `main` and #1765, #1766, #1785, #1788 and
#1789 into `release/5.x` show their checks passing (`gh pr checks`). On the fork, the runner was lost in 2 of the 4
push runs since 2026-10-30 (a123af42 and 5d63ca7b passed); its earlier
push failures (2026-09-18, two on 2026-09-22, 2026-10-01) were exit 101.

The cause is a hosted-runner loss on the fork, and which kind is unknown:
the runner VM running out of memory, or GitHub stopping the VM. At
143090563892 the runner process logged its own shutdown message and exit
143, which fits a VM being stopped better than the OOM killer, which sends
SIGKILL to the largest process (a `rustc` here) and would end cargo with
exit 101. 135121733425's lost communication fits either. Nothing in CI is
changed, since upstream's release jobs pass and the GO criterion is a run
on iopsystems/rezolus at the commit to be tagged. To tell the two apart,
start a sampler inside the `build` step itself, `(set +e; while sleep 10; do
free -m; df -h /; sudo dmesg | grep -iE 'oom|killed process' | tail -3; done) &
cargo build ...`: memory near zero in the last sample before a loss means
the VM ran out of memory, and ample memory means it was stopped. This shows
nothing for a loss that also loses the log, as at 135121733425.

Upstream's Actions listing has a gap. The runs API listed one run for
iopsystems/rezolus created between 2026-10-31 and 2026-11-29 when queried
on 2026-12-02 (on 2026-12-04, zero), and none of the 40 most recent pull
requests merged into `main` (#1703 to #1763, from forks and from
same-repository branches) showed a check. In the same period v5.30.0,
v5.31.0, v5.32.0 and v5.33.0 were tagged and released by
`github-actions[bot]`, which only the `Tag Release` and `Release`
workflows do, so runs happened that are not listed. On 2026-12-02,
`actions/runs?head_sha=9d894535fc91938489b4f58674107afdc707681e` returned
`total_count` 0 while the unfiltered list showed that commit's run; on
2026-12-04 the same filter returned two runs. Do not take "no runs" from
the `head_sha` filter as evidence; use `gh pr checks` or the unfiltered
list. Runs are listed again from 2026-11-30 (dependabot's f9772ade into
`main`), and the pull requests merged since show their
checks. The gap is most likely in the API's listing. Deletion of the
runs was not ruled out: the organization audit log was not checked
(decided 2026-12-04). The repository's `ci-status` ruleset requires
`verify all tests pass`, the macOS, 22.04 and 24.04 debug build jobs,
`check`, `setup`, `audit`, clippy, rustfmt and `wasm-viewer` on `main`, and
lets the repository admin role bypass it.

### Confidence items outside the GO criteria

- Histogram reads of a released archive are untested: the 5.29.2 fixtures
  came from a macOS agent (Plan, Compatibility). systemslab has a Linux 6.0
  recording with BPF histograms (iopsystems/systemslab#6869), which does not
  cover an archive a 5.x release wrote. Closed 2026-12-05 (UTC):
  `tests/released_archives.rs` now also reads a `.rez` and a `.dendro` that
  5.33.2 wrote on Linux with the runqueue, syscall, block IO and TCP packet
  latency histograms, and this build matches 5.33.2's `histogram_quantile`,
  `histogram_quantiles` and `histogram_percentiles` answers on them exactly
  (Plan, Compatibility).
- dendro's storage audit (dendro `docs/journal/2026-11-18-storage-audit.md`)
  confirmed two findings that its owner left unfixed on the current
  format, by the disposition of 2026-11-19. In finding 1, a writer's
  process closes a descriptor on the archive and a refused `ArchiveMut::open`
  in another process then deletes the live `-wal`. In finding 2, the
  `immutable=1` fallback reads corrupt data while another user's writer is
  active. Until 6.0.0-alpha.181 the live viewer met finding 1's first
  condition: its process holds the temporary archive's writer, and each
  reopen called `RezReader::open_recordings`, which reaches
  `dendro::archive::sniff` through `Container::of_path`. Every path has now
  been checked: the live viewer's two triggers of finding 1 are fixed, and
  finding 2 is open for in-place edits of a finished archive another user
  reads (see "dendro storage audit findings 1 and 2" below).
- dendro's single-file container
  (`docs/journal/2026-11-18-single-file-log-container.md`; the probe met G1
  on APFS, ext4 and xfs, and G2 once the writer sets its own preallocation,
  since G2 as written failed on default-mounted xfs; nothing is designed or
  built) would be a new schema version.
  6.0 reads schemas 4 and 5, so it would refuse those archives unless the
  convert-on-open that decision 19 requires is built. Decision 18
  makes 6.0.0 wait for the container to be settled; decision 19 adopts it.
- metriken-recorder's GO check 6 (CPU and peak RSS of `record` and
  `hindsight` against the recorder before the library) was measured on
  2026-12-15 (UTC), and `hindsight` fails it. Decision 20 (2026-12-14) makes
  check 6 a GO criterion. The harness is `scripts/recorder-cost.sh`
  (`scripts/recorder-cost.sh record|hindsight RUNS OUTDIR ARM=BINARY ...`).
  `$AGENT` must point at the agent under test: the image used already ran a
  Rezolus agent on 4241 and another Rezolus process on 4242, and the first
  attempt read that older agent without noticing. Method, on one 2-vCPU
  x86_64 VM (Debian 13):
  - Arms: 38122d4e (6.0.0-alpha.48, the parent of #1446, step 2) against
    9253b44b (6.0.0-alpha.209). Both binaries were built once with the
    release profile.
  - Both arms read one 6.0.0-alpha.209 agent.
  - Five alternating runs per build, 300 one-second passes each, and a
    `record` A/A pair for the floor.
  - CPU is utime+stime from `/proc/<pid>/stat`; peak RSS is `VmHWM`.

  Medians, with [min, max] over five runs:

  | tool | metric | 6.0.0-alpha.48 | 6.0.0-alpha.209 | change | check 6 |
  |---|---|---|---|---|---|
  | `record` | CPU s | 0.88 [0.87, 0.98] | 1.00 [0.98, 1.00] | +13.6% | passes by the letter: the ranges touch at 0.98 |
  | `record` | CPU s, wait4 | 1.02 [1.00, 1.10] | 1.12 [1.11, 1.14] | +9.8% | fails, ranges disjoint |
  | `record` | VmHWM KiB | 70184 [67264, 70688] | 72884 [70956, 73532] | +3.8% | passes |
  | `hindsight` | CPU s | 3.19 [3.12, 3.24] | 9.09 [9.05, 9.18] | +185% | fails, ranges disjoint |
  | `hindsight` | CPU s, wait4 | 3.31 [3.24, 3.35] | 9.24 [9.21, 9.34] | +179% | fails, ranges disjoint |
  | `hindsight` | VmHWM KiB | 67412 [67104, 67548] | 72988 [72896, 73272] | +8.3% | fails, ranges disjoint |

  - The `record` A/A CPU ranges were 0.99–1.02 and 1.00–1.04 s, both with
    median 1.01. So the floor resolves a 5% change.
  - The `record` CPU result passes only because one value is shared: base
    round 1, 0.98 s, against the current build's lowest, 0.98 s. Its
    median is 13.6% worse. The polled figure is the one check 6 names, but
    the last poll can come up to a second before exit and so misses the
    finalize. The CPU wait4 reports for the same runs (GNU time,
    `rusage_cpu_s`) includes it, and by that figure `record` fails: +9.8%,
    1.02 s [1.00, 1.10] against 1.12 s [1.11, 1.14]. On 2026-12-15 the
    owner made the wait4 figure the verdict, so `record` fails check 6.
  - The first attempt, which read the 5.28.0 agent on 4241, failed `record`
    by the polled figure as well: 0.94 s [0.93, 0.99] against 1.09 s
    [1.06, 1.11], +16% with disjoint ranges; `hindsight` was 2.5x.
  - `record`'s archive is about 56% larger (median 2.90 MB against 1.86 MB), and
    the `hindsight` buffer about 28% larger (15.7 MB against 12.2 MB).
  - `VmHWM` is polled once a second and misses `hindsight`'s peak during
    its dump at SIGINT. Peak RSS from wait4 (`rusage_maxrss_kib`) is
    higher for both builds: median 76872 KiB [72676, 85408] against
    85764 KiB [85472, 86340], +11.6% with disjoint ranges, so the verdict
    is the same.
  - The measurement used the harness before these were added: it now
    checks for bc, curl and pgrep, refuses a reused OUTDIR, leaves failed
    runs out of `SUMMARY`, prints the agent's `/status` version, also
    summarizes `rusage_cpu_s` and `rusage_maxrss_kib`, marks a run that
    exited before its first poll as failed (`exit=nopoll`), and stops the
    child when it is itself stopped. The measuring code is unchanged, and
    every run here exited 0 and was polled.

  The mechanisms were found on 2026-12-15 (`2026-12-15-recorder-cost-mechanism.md`
  has the profiles):
  - `hindsight` CPU: metriken-recorder ran a retention pass on every tick,
    and dendro 0.8.3's pass (`ArchiveMut::evict_streams`: per-stream bounds
    upserts and statements prepared anew, then `refresh_newest`) costs about
    2.7 times dendro 0.4.0's (writer on-CPU 10.63 s against 3.95 s), whether or not anything is old enough to drop.
    The dendro writer thread was 10.6 s of the current build's on-CPU time
    against 3.95 s for base. metriken-recorder 0.17.1 (iopsystems/metriken
    #481, released in #482) runs a pass once the cutoff has moved a sixtieth of the window, so
    a buffer may keep up to two sixtieths of the window more.
  - Peak RSS of both tools: the agent's 170 KB section template is stored
    three times in each source's metadata (the identity layers' entries and
    fold cache, and the merged key), about 800 KB against 70 KB at
    6.0.0-alpha.48. Against an agent that does not send the template, the
    VmHWM gap is +3.5% for `hindsight` and +0.1% for `record`.
    metriken-storage 0.15.2 (iopsystems/metriken #483) stores the layers
    without the fold cache (decision 22).
  - `record` CPU: not the template (+10.6% without it). The profile spreads
    it over dendro's per-tick commit (more WAL frames per tick) and the
    per-frame path, with no single function. Decision 23 judges it on v6.

  Re-run 2026-12-15 (UTC), one c7i.large, `scripts/recorder-cost.sh` with
  300 passes and 5 alternating runs per arm, reading a 6.0.0-alpha.212
  agent. Base is 38122d4e and the arm is fddbfbe9 (6.0.0-alpha.212) with an
  unreleased metriken-recorder that gated retention as 0.17.1 does, both
  built there with `-C force-frame-pointers=yes`:

  | tool | metric | 6.0.0-alpha.48 | alpha.212 + fix | change | check 6 |
  |---|---|---|---|---|---|
  | `hindsight` | CPU s, wait4 | 4.39 [4.07, 4.46] | 1.39 [1.27, 1.43] | -68% | passes |
  | `hindsight` | VmHWM KiB | 65980 [64752, 66376] | 72396 [71080, 72752] | +9.7% | fails, ranges disjoint |
  | `record` | CPU s, wait4 | 1.26 [1.25, 1.26] | 1.35 [1.34, 1.36] | +7.1% | fails, ranges disjoint |
  | `record` | VmHWM KiB | 70296 [69616, 70476] | 72952 [72796, 73404] | +3.8% | passes |

  The `record` A/A pair (the fixed build against itself) had wait4 CPU
  medians of 1.35 and 1.34 s, the two ranges together spanning 4.5% of the
  median. Check 6 still failed, on `hindsight`'s peak RSS and `record`'s
  CPU.

  Re-run 2026-12-17 (UTC) on the releases, against 38122d4e, with
  `scripts/recorder-cost.sh` (300 passes, 5 alternating runs per arm, an
  A/A pair of the new build after the A/B), one c7i.large per tool, both
  arms reading a 6.0.0-alpha.213 agent on the same host. On v5 the arm is
  c2369b03 (a commit on this change's branch, squashed when it merged;
  6.0.0-alpha.213: metriken-recorder 0.17.1, metriken-storage
  0.15.2, dendro 0.8.3). On v6 it is c2369b03 built through a local,
  uncommitted `[patch]` against the v6 metriken port merged with those
  releases and dendro v0.9.0-alpha.3 (decision 24; the patch and the build
  are in `2026-12-15-recorder-cost-mechanism.md`). Medians [min, max]:

  | tool | metric | v5: 38122d4e | v5: c2369b03 | change | v6: 38122d4e | v6: c2369b03 | change |
  |---|---|---|---|---|---|---|---|
  | `hindsight` | CPU s, wait4 | 4.68 [4.65, 4.71] | 1.39 [1.38, 1.41] | -70%, passes | 4.84 [4.55, 5.01] | 1.47 [1.42, 1.52] | -70%, passes |
  | `hindsight` | VmHWM KiB | 65572 [65092, 65856] | 72552 [72016, 72928] | +10.6%, fails | 67116 [64920, 67284] | 62584 [61460, 63024] | -6.8%, passes |
  | `record` | CPU s, wait4 | 1.29 [1.24, 1.30] | 1.34 [1.31, 1.38] | +3.9% | 1.30 [1.05, 1.35] | 1.45 [1.19, 1.48] | +11.5%, ranges overlap |
  | `record` | VmHWM KiB | 68920 [67996, 69132] | 75496 [74028, 77368] | +9.5%, fails | 70104 [67292, 70324] | 62120 [61676, 62816] | -11.4%, passes |

  - The v5 run shows the gating released in metriken-recorder 0.17.1 works
    as the unreleased fix did. Dropping the fold cache did not close either
    tool's VmHWM gap on v5: the template is still stored twice.
  - On v6, which 6.0.0 ships on (decision 19), `hindsight` passes on both
    figures, and both tools use less memory than 38122d4e.
  - `record`'s CPU is judged on v6 (decision 23). There its ranges overlap
    only through round 1, where both arms ran about 20% low. Paired by
    round, v6 used more CPU in all five rounds, +7% to +21%, median +11%.
    The host drifted by more than that between phases: the same v6 binary
    read 1.45 s in the A/B and 1.27 s in its A/A. An earlier v6 run of the
    same builds, which read the image's 5.28.0 agent by mistake, gave
    +12.4% with disjoint ranges. So `record` passes check 6 on v6 by the
    letter and is about 11% worse in substance; the owner decides.
  - Profiles of `record` on v6: of the extra CPU, about 0.09 s is in
    dendro's writer thread and 0.06 s elsewhere (schedstat), three quarters
    of the extra cycles in the writer by perf. There it is v6's per-commit
    bookkeeping, `Space::on_commit`'s sort of pins (13 to 14% of samples)
    and a clone of the catalog on every commit (9%), which is dendro's.

  Check 6 is not met: `record`'s CPU on v6 waits for the owner, and rezolus
  cannot take v6 until the v6 metriken port is released (decision 24).

## Where 6.0 stands

Every mode that writes an archive defaults to `.dendro`: `record`, the
`hindsight` buffer and its dumps, the live viewer's temporary archive, and
Save as Report from a dendro source. `view` (server and WASM), `mcp` and every
`recording` subcommand that reads an archive read `.dendro` and `.rez` through
`RezReader`, which wraps metriken-storage's `ArchiveReader` (metriken-archive
until metriken path step 2). Parquet is read through
`metriken_query::ParquetReader`. Changed 2026-10-26 by #1554: 6.x opens
`.dendro` only, and refuses `.rez`, parquet and `.parquet.ab.tar` with the
`recording upgrade` command that converts them. Changed 2026-11-24 by #1760:
the viewers convert a `.rez` or `.parquet` to `.dendro` when it is opened.

Measured on 2026-10-08:

- **The 5.25.1 reader read 6.0.0-alpha.41 archives.** A recording made by
  6.0.0-alpha.41's agent and `record` on a 32-core Linux host (3 minutes,
  2.2 MB, 89 tables, 28 long tables with occupant streams, 18 cgroups) was
  queried with the v5.25.1 and the 6.0 binaries. Of 431 query results over
  172 metrics, 393 were identical. 23 differed by floating-point rounding
  (relative difference about 1e-14) and 15 were `histogram_quantiles`
  results where 6.0 returns one more point at the start, the shared points
  agreeing. Per-cgroup queries (`sum by (name)`, `sum by (name, state)`,
  `{state="user"}`) returned the same 62–124 series with identical values. The
  dendro schema (`user_version` 4) and the encoder version
  (`metriken-archive/1`) are the same in dendro 0.3.3 / metriken-archive 0.2.7
  (5.25.1) and dendro 0.3.4 / metriken-archive 0.3.5 (6.0). This is what lets
  a reader pinned at 5.25.1, such as systemslab's after its phase 0 bump, read
  6.0 output. Corrected 2026-11-06: this no longer holds. Since #1506
  (2026-10-19, dendro 0.6) 6.0 writes dendro schema 5. 5.23.0 to 5.29.2
  read schema 4 only (dendro 0.3.3), and earlier releases do not open
  `.dendro`: rezolus 5.29.2 on a `.dendro` written by 6.0 exits 1 with
  `unsupported archive schema version 5: this build writes v4 and reads
  v4`. No 5.x release reads 6.0 output.
- **Long tables, checked against the values written.** An archive written by
  metriken-archive 0.3.5's `ArchiveWriter` with 57 task occupants replaced
  over 600 ticks, one vacant slot and a cgroup gauge group, finalized and
  with its occupant rows still in the WAL, returned every occupant with its
  written labels and rate from both binaries.

The extra first point is a query-engine difference between metriken-query
0.33 and 0.34, not a reader difference. Whether it was intended is not
recorded.

## Decisions (2026-10-08)

1. **Withdrawn 2026-10-12, replaced by decision 6.** It read: an agent that
   cannot stream is recorded to `.rez`, with a warning. A `record` run whose
   output was not named (no `-o`, no `--format`) and whose agent predates the
   stream (older than `STREAM_SINCE`, 5.21.0, `src/recorder/mod.rs:925`)
   writes `.rez` through the scrape path and logs a warning, as
   `demote_from_rez` (`src/recorder/mod.rs:2295`) already demotes a defaulted
   `--separate` run to parquet (line numbers as of 2026-10-08). A run writes
   one archive, so a defaulted run with any such agent among its endpoints
   writes `.rez` as a whole. An explicit `-o x.dendro` still refuses. `.rez`
   stays writable for as long as agents older than 5.21 are in use. It was
   never built.
2. **No single-schema parquet export.** A `.dendro` holds wide tables, long
   tables and occupant streams, and folding them into one wide parquet schema
   would undo the long layout. Consumers outside Rust get readers in their
   languages instead (metriken entry).
3. **`cachecannon view` reads `.dendro`** after a metriken bump (cachecannon
   entry), and is not retired.
4. **Recording, exposition and viewing converge.** Per-project recorders and
   viewer implementations are replaced by one stack: producers serve dendro's
   replication stream, `rezolus record` records any of them, and one viewer
   implementation reads the result (metriken entry). `cachecannon view` stays
   as a command and moves onto the shared viewer. The pieces become metriken
   crates (metriken entry, "Structure"): `metriken-types` (the acquisition
   window and the `__uid__` label key, below `metriken-core`),
   `metriken-model` (the data model, with no `metriken` dependency),
   `metriken-storage` (today's `metriken-archive` with `metriken-segment`'s
   tables, this repository's `crates/rez` and the parquet reader and writer),
   the stream route in `metriken-exposition`, `metriken-recorder` (from
   `src/recorder`, with `rezolus record` as its CLI), `metriken-dashboard` and
   `metriken-viewer` (from `crates/dashboard` and the viewer crates; planned
   for after 6.0.0 until decision 7 moved them before it, and after it
   again since decision 8). Applications own
   their dashboard templates, and the viewer loads them from the archive.

## Decisions (2026-10-12)

Taken with the metriken-recorder design (metriken
`docs/journal/2026-10-12-metriken-recorder.md`).

5. **rezolus 6.x writes `.dendro` only.** `record`, hindsight, the live viewer
   (already `.dendro` only), Save as Report in the server and the WASM viewer,
   and every `recording` subcommand that writes a new file produce `.dendro`.
   `.rez`, parquet and raw output are removed from 6.x. Reading `.rez` and
   parquet stays, in `view`, `mcp` and the `recording` subcommands (changed
   2026-10-26 by #1554: 6.x opens `.dendro` only, and `recording upgrade`
   converts `.rez` and parquet). The
   inventory of writers to remove is under "Removing the `.rez`, parquet and
   raw writers" below. `metriken-recorder` writes `.dendro` only and has no
   sink trait as a consequence.
6. **An agent older than 5.21.0 is refused by 6.x**, with a pointer to a 5.x
   recorder. At startup the run exits 1 and writes nothing; mid-run that
   endpoint is refused, the rest are recorded and finalized, and the run
   exits 1 (`refuse_mid_run`, as today for an agent that cannot stream).
   This replaces decision 1. rezolus's 5.x line does not adopt
   `metriken-recorder`: it keeps its own recorder and dependencies, and its
   scrape paths keep recording every agent version. Changed 2026-11-12 by
   decision 16: a mid-run refusal no longer changes the exit status.
7. **Narrowed 2026-11-05 by decision 8.** It read: **6.0.0 ships after
   metriken path steps 4 to 7 and the follow-ups listed in the plan's step
   7.** The steps: `metriken-recorder` (4), templates in the
   archive (5), `metriken-py` (6), `metriken-dashboard` and `metriken-viewer`
   (7). The follow-ups: the stream's frame size, sending only changed
   histogram members or sparse buckets; dendro's compaction keeping
   long-layout metadata; whether the route helper refuses an interval below
   its floor; the histogram query path; the storage scan's gaps. Each
   follow-up is kept only if measured a clear win. The viewer moving into
   metriken crates, out of scope on 2026-10-08, is in scope for 6.0.0, and
   6.0.0 no longer ships "from whichever side holds" the moved crates: all
   of them are on the metriken side by then.

## Decisions (2026-11-05)

Main was at fe47b669 (`6.0.0-alpha.124`); the latest release was v5.29.2.

8. **Decision 7 is narrowed.** 6.0.0 ships on `metriken-recorder` (path step
   4, released, rezolus on 0.8.1) and with the step 5 work merged by then:
   `alias`, `tier` and `service_kind` in `record`, the identity layers,
   `template=` as the recorder default below the producer's template with
   `template_override=true`, and `recording annotate` writing a user-layer
   entry (#1651, #1653). After 6.0.0: the rest of step 5 (`dashboard=FILE` and
   `dashboard_override=`, `recording upgrade` and `recording convert` writing
   the layers, `/about` and `agent_version`, `combine` and the agent's
   external metrics under the one clash rule), `metriken-py` (step 6),
   `metriken-dashboard` and `metriken-viewer` (step 7), and the decision 7
   follow-ups. None of them is planned to remove an argument of `record` or
   `recording` or change its meaning (`dashboard=FILE` and
   `dashboard_override=` are added), or to change the `.dendro` layout or the
   stream's wire format; a follow-up that changes the stream's frames after
   6.0.0 is negotiated in the handshake, as `metriken.frame_interval` and
   `metriken.update_floor` are.
9. **A legacy recording keeps its `source` label** (metriken
   `docs/journal/2026-10-19-recording-identity-and-views.md`, Q6, changed
   from option (c) to option (a) for 6.0.0). metriken-storage answers
   PromQL from a source's flat labels, which `layers::append` sets to the
   merged labels only when it writes the source, so hiding a legacy
   `source` needs a read-path change. rezolus reads `source` directly in
   about 25 places outside tests (`git grep` for `get("source")`,
   `== "source"` and `"source" =>` in `src` and `crates`; among them the
   dashboard's kind lookup, `src/recorder/mod.rs:886`, MCP and the viewer),
   and more through `.source` fields, which would first have to read the
   kind through D2. A 6.x recording carries `alias` and
   `__producer__`, and `source` only where its producer's handshake
   declares one (the 6.x agent declares `source=rezolus`,
   `src/agent/exposition/http/mod.rs:247`); a user's `source=` is recorded
   as `alias`. The selectors accept `source=X` for both.
10. **The 24-hour run and the day-long release candidate are waived for
    6.0.0**, by the owner's decision. `record`'s RSS and hindsight's RSS and
    file size over a day are therefore not checked before the tag. A
    shorter run would still check hindsight: its default retention is 15
    minutes (`config/hindsight.toml:8`), so its buffer is full long before
    hour 12.
11. **Deferred past 6.0.0:** the cross-version CI job, the smaller test
    gaps, and the measurement harness with the size comparison. The
    compatibility fixtures are reduced to a v3 `.rez` and a `.dendro` written
    by a 5.x release, each opened (the `.rez` after `recording upgrade`) and
    queried against that release's answers. The tar `.rez` from a 5.17.1
    prerelease, the parquet from a release before 5.18 and the 6.0
    recording of the 2026-10-08 measurement are deferred, so no test reads a
    parquet written by a release.
12. **The `ArrowWriter` criterion excludes the conversion stage.**
    `src/parquet_tools/combined_parquet.rs:392` (`:369` at 52186192) writes a staging parquet
    while converting a 5.x combined parquet to `.dendro`, and writes no
    output parquet.

## Decisions (2026-11-06)

13. **6.0.0 waits for three Prometheus ingestion fixes in
    metriken-recorder**, so that the first 6.x release stores Prometheus
    series as later 6.x releases will:
    - Prometheus scalars stored as floats: a float gauge and a float counter
      kind, chosen per source (iopsystems/metriken#378). A reader without
      them cannot decode a float cell, so if they landed after 6.0.0, a 6.0
      reader could not read a later 6.x recording of a Prometheus endpoint.
    - Units detected in Prometheus names and normalized (time to
      nanoseconds, bytes and bits to bytes), the unit token in the name
      replaced, and the original name kept in `__prometheus_name__`
      (iopsystems/metriken#379). A selector whose metric name matches no
      series is matched against `__prometheus_name__` by metriken-query, so
      queries and KPI lists written with the original names keep working.
      Renaming after 6.0.0 would leave two sets of names in recordings.
      Superseded 2026-11-12 by decision 15: series are stored under the
      exporter's names, in the exporter's units.
    - A histogram's observations above its highest finite bucket written as
      an overflow counter, and `histogram_quantile` returning `+Inf` with
      the band `[top bound, +Inf)` for a quantile among them
      (iopsystems/metriken#377).

    All three have landed. Floats (iopsystems/metriken#378):
    iopsystems/metriken#384, released in metriken-recorder 0.9 and
    metriken-storage 0.8, and taken by rezolus in #1677 (metriken-recorder
    0.10, metriken-storage 0.9, metriken-query 0.46). The overflow
    (iopsystems/metriken#377): iopsystems/metriken#388, released in
    metriken-recorder 0.11, metriken-storage 0.10 and metriken-query 0.47
    (iopsystems/metriken#389), and taken by rezolus in #1679. Units
    (iopsystems/metriken#379): iopsystems/metriken#392, released in
    metriken-recorder 0.12, metriken-storage 0.11 and metriken-query 0.48
    (iopsystems/metriken#393), and taken by rezolus in #1681. A query by an
    original name reads the renamed series in the normalized unit, under the
    stored name (metriken's D1a), so a KPI over a scalar whose name ended in
    `_seconds` or `_ms` reads nanoseconds in a new recording; a `_seconds`
    histogram's buckets were in nanoseconds already. The only Prometheus
    names with a unit in the shipped templates are 46 `_seconds` histogram
    KPIs, which keep the original names. Decision 15 replaced this
    renaming before 6.0.0 was tagged, so no release stores renamed series.

    Per-endpoint intervals, label selectors in `recording filter`, repeated
    scrapes of interval aggregates and grouping power 3 for converted
    histograms follow 6.0.0 (iopsystems/metriken#380, #1661,
    iopsystems/metriken#381 and iopsystems/metriken#382, in that order).
14. **6.0.0 waits for systemslab to read and record `.dendro`**, merged before
    the tag: its reader opening dendro schema 5 and decision 13's float
    kinds (the metriken-storage release that carries
    iopsystems/metriken#378), and the runner asking
    `rezolus record` for `.dendro`. iopsystems/systemslab#6371 does not do
    that as it stands: it pins rezolus `ab24b072` and metriken-storage 0.2,
    whose dendro 0.4 reads schema 4 only, and it says not to merge until 6.0.0
    is tagged. It has to move to that reader on a pre-release pin first. systemslab's runner asks any rezolus
    from 5.19 for `-o metrics.rez` (`crates/runner/src/metrics.rs:411`,
    `:466`), which 6.x refuses, and lab images install the `rezolus` package
    unpinned (`dockerfiles/scripts/install-rezolus.sh`), so a 6.0.0 package
    would leave newly built lab hosts recording nothing.

    Status 2026-11-12: iopsystems/systemslab#6853 is merged. It reads
    `.dendro` artifacts and records `.dendro` on rezolus 6.0 hosts. Its
    reader comes from a rezolus git pin whose `rez` and `dashboard` crates
    are on metriken-storage 0.5 and metriken-query 0.42, which cannot read
    float kinds (metriken-storage 0.8) or decision 15's histogram scale
    (metriken-query 0.50). The pin moves to a rezolus main commit in
    systemslab; until then this criterion is not met.

    Status 2026-12-01: met. iopsystems/systemslab#6855 (2026-11-13) moved
    the reader's pin to rezolus 8e3ebd96, on metriken-storage 0.13,
    metriken-query 0.50 and dendro 0.7.1, and iopsystems/systemslab#7002
    (2026-11-30) moved it to rezolus 9961bc9e, on metriken-storage 0.14.2,
    metriken-query 0.52.2 and dendro 0.8.3, the versions rezolus main
    locks. The runner picks `.dendro` for any rezolus from 6.0, prereleases
    included (`MIN_DENDRO_ONLY_VERSION`, systemslab
    `crates/runner/src/metrics.rs:587`), and since
    iopsystems/systemslab#6856 a job's `start-metrics` step fails when a 6.0
    recorder exits at startup, where before it reported success and the job
    had no metrics. systemslab v169.0.0 contains #6855; v170.0.0 contains
    #6855, #6856 and #7002. Not yet shown: a lab job recording `.dendro` on a test host
    (systemslab's own phase 1 criterion), and that the production server
    runs v170.0.0 or later.

## Decisions (2026-11-12)

15. **Prometheus series are stored as the exporter serves them**
    (iopsystems/metriken#410; metriken-recorder 0.15, metriken-storage
    0.13, metriken-query 0.50, metriken-charts 0.1.5; rezolus #1689). This
    replaces decision 13's renaming, by the owner's decision to stop
    rewriting metrics before 6.0.0 rather than after it. A series keeps the
    exporter's name and values; its unit (from a `# UNIT` line or the
    name's unit token) is written as the `unit` storage key. A histogram's
    bounds are stored as integers times a `scale` key, which metriken-query
    divides by, so a `_seconds` quantile reads seconds. The viewers' metric
    catalogs list each series' `unit`, and the metric browser, a gauge or
    histogram KPI over a bare selector, and `view --tui` scale by it, so the
    46 `_seconds` histogram KPIs draw times from 5.x recordings
    (nanoseconds, no `unit`) and 6.0 ones (seconds). `__prometheus_name__`
    and the fallback are gone. A recording made by a 6.0 development build
    with metriken-recorder 0.12 to 0.14 keeps its rewritten names
    (`..._nanoseconds`) and is read by them. A comparison of a 5.x and a
    6.0 recording of one `_seconds` histogram is off by 1e9, and the
    CHANGELOG and the upgrade page say so.
16. **An endpoint lost mid-run does not change `record`'s exit status**
    (metriken-recorder 0.15, rezolus #1689), by the owner's decision: a run
    that loses one endpoint must not fail a whole SystemsLab run. A refused
    endpoint, or one whose rows cannot be recorded, stops alone and is
    named at the end of the run. `record` exits 1 when the recording cannot
    start, when the archive cannot be written or saved, or when nothing was
    recorded. When no endpoint is left recording, a run with neither
    `--duration` nor a wrapped command ends; the others run to their own
    end. hindsight and the live viewer record one agent, so they stop on
    a source failure as on a refusal.
17. **The RPM upgrade fix ships with 6.0.0** (#1464, #1692). Every RPM
    upgrade left `rezolus` and `rezolus-exporter` stopped and disabled,
    because the outgoing package's `%preun` ran unguarded after the new
    `%post`. 6.0.0's package restores the units' state in `%posttrans`,
    which also repairs the upgrade from a 5.x package. Tested in an Amazon
    Linux 2023 guest with a control that reproduced the bug. `release/5.x`
    keeps the old scriptlets; a backport is not decided.

## Decisions (2026-12-01)

18. **NO-GO for tagging 6.0.0 at 6.0.0-alpha.178. 6.0.0 waits for dendro's
    single-file container to be settled**, by the owner's decision. dendro
    `docs/journal/2026-11-18-single-file-log-container.md` proposes
    replacing the SQLite container with one append-only file, which would
    be a new schema version. 6.0 reads schemas 4 and 5, so if the container
    shipped in a later 6.x, 6.0 readers (systemslab's pinned reader
    included) would refuse the new archives. The owner prefers to settle it
    before 6.0.0: the container is specified, tested, and judged on write,
    read and query speed and on space efficiency.

    Confirmed by the owner on 2026-12-02:
    - If the container is adopted, 6.0.0 ships on it: dendro,
      metriken-storage and rezolus move to it and systemslab's reader pin
      follows, which reopens decision 14. If it is not, the reason is
      recorded here and 6.0.0 ships on schema 5.
    - 6.0.0 also waits for a full `cargo-build` run that passes at the
      commit to be tagged (see "CI" under the 2026-12-01 status).

    Resolved by decision 19 (2026-12-02): the container is adopted. The
    `cargo-build` condition stands.

## Decisions (2026-12-02)

19. **dendro's single-file container (format v6) is adopted, and 6.0.0
    ships on it** (owner, 2026-12-02). This resolves decision 18's
    container condition.
    - Every 6.x writer writes v6 only.
    - A v4 or v5 `.dendro` is converted to v6 automatically when it is
      opened, as a `.rez` is today. Today only the viewers convert a legacy
      file on open; `record`, `hindsight`, `mcp` and the `recording`
      subcommands refuse it and name `recording upgrade`. Which of them
      convert a v4 or v5 file is not decided here and is settled when the
      spec is written.
    - Order: first the dendro spec is finalized; then a resilience proof
      against every condition where v5 failed; then a performance and size
      proof against v5, with acceptance thresholds; then metriken, rezolus
      and systemslab adopt it.
    - dendro storage audit finding 2 (a reader's view of an archive edited
      in place) will be removed for v6 archives: the v6 reader is required
      to have no `immutable=1` fallback. Only the v4 and v5 conversion
      reads its source with one, on a read-only filesystem (see "dendro storage audit findings 1 and 2").
    - Decision 14's systemslab reader pin is reopened by the move, as
      decision 18 already said.

## Decisions (2026-12-14)

20. **metriken-recorder's GO check 6 blocks 6.0.0** (owner, 2026-12-14).
    `rezolus record` and `rezolus hindsight` must each pass it against
    38122d4e, the commit before metriken path step 2. Check 6 is the CPU
    and peak RSS rule in metriken `docs/journal/2026-10-12-metriken-recorder.md`:
    a build fails when a median is more than 5% worse and the ranges do not
    overlap. It is measured with `scripts/recorder-cost.sh`. Decisions 10 and
    11 named neither check 6 nor its harness. The first measurement
    (2026-12-15 UTC) fails `hindsight` on CPU and on peak RSS. It is recorded
    under "Confidence items outside the GO criteria", where check 6 was
    listed before this decision.

## Decisions (2026-12-15 and 2026-12-16)

21. **CPU from wait4 decides check 6** (owner, 2026-12-15). The figure is
    `rusage_cpu_s` from `scripts/recorder-cost.sh` (GNU time), which
    includes the finalize; the polled `cpu_s` can miss up to the last
    second. By it `record` failed at 6.0.0-alpha.209 (+9.8%).
22. **The section template stored three times is fixed by storing the
    identity layers without their fold cache** (owner, 2026-12-16). Released
    in metriken-storage 0.15.2 (iopsystems/metriken #483) and taken at
    6.0.0-alpha.213: with a 174,128-byte template a source's metadata goes
    from 584,074 to 379,230 bytes. The template stays in the layers' entries
    and in the merged key.
23. **`record`'s CPU is judged on the dendro v6 build, not on v5** (owner,
    2026-12-16). 6.0.0 ships on v6 (decision 19), so v5's per-tick commit
    cost is not what users get. `hindsight` and both tools' peak RSS are
    still measured on the released v5 build as well.
24. **rezolus takes dendro and metriken only as crates.io releases**
    (owner, 2026-12-16). No git dependency or `[patch]` is committed. A v6
    build for measurement uses a local, uncommitted `[patch]` and is not
    merged.

## Plan

### Compatibility (blocks 6.0.0)

Reduced on 2026-11-05 (decision 11): the fixtures as decision 11 states;
the cross-version job and the smaller gaps are deferred.

No test opens an archive written by a released version. The tests build their
inputs with current code, and the only checked-in files from a release are the
parquet files in `site/viewer/data/`. v5.23.0–v5.25.1 already wrote `.dendro`
on request (`record -o x.dendro`, a hindsight `output` ending in `.dendro`,
`recording upgrade --to dendro`), so such files exist.

- Check in small archives written by released versions under
  `tests/fixtures/`: a tar `.rez` from a 5.17.1 prerelease
  (`v5.17.1-alpha.*`; no stable release wrote tar, since 5.18.0, the first
  release with `.rez`, writes v3 only), a v3 `.rez` from 5.18.0, a v5.25
  `.dendro`, a parquet from a 5.x release before 5.18, and the 6.0 recording
  described above. Store golden query results for each; a test opens each,
  queries it, runs `recording upgrade --to dendro` where it applies, and
  compares. A 5.x `record --stream -o x.rez` (with `caller_rows`) is not
  included: 5.x's stream support is a preview with no compatibility promise
  (decided 2026-10-08), and the identity index it wrote is not carried into
  `metriken-storage`. With decision 5, these fixtures are the only `.rez`
  and parquet inputs to the read-path tests that 6.x's own fixture writers
  did not produce. Reduced on 2026-11-05 (decision 11) to two archives from
  5.29.2, a v3 `.rez` and a `.dendro`, in `tests/fixtures/released/` and
  read by `tests/released_archives.rs`. They were recorded from a macOS
  agent, whose histogram samplers recorded nothing, so they test no
  histogram read. Added 2026-12-05 (UTC): a second pair, a v3 `.rez` and a
  `.dendro` written by 5.33.2 on Linux (kernel 7.2.11, x86_64) from the
  scheduler runqueue, syscall latency, block IO latency and TCP packet
  latency samplers, 60 s at 1 s under disk, localhost TCP and CPU load, with
  5.33.2's answers to 12 `histogram_quantile`, `histogram_quantiles` and
  `histogram_percentiles` queries. This build returns the same timestamps
  and values for all of them (21 series of 60 points per archive). The
  strided form (`histogram_quantiles([..], h, 5)`) is left out because
  metriken-query 0.39.0 and 0.40.0 changed its windows and stamps. See
  `tests/fixtures/released/README.md`.
- Deferred (decision 11). Its reader leg cannot pass as written, since no 5.x
  release reads 6.0 output (see the correction above). A CI job that runs the
  v5.25.1 and v5.27.0 binaries against the current agent, the current recorder
  against a v5.25.1 and a v5.27.0 agent, and the v5.25.1 and v5.27.0 readers
  on 6.0 output. v5.25.1 is the version measured above and the reader
  systemslab pins after its phase 0 bump. v5.27.0 was the latest 5.x release,
  the one a host upgrading to 6.0 runs. Both build with dendro 0.3.3,
  metriken-archive 0.2.7 and metriken-query 0.33.1 (each tag's `Cargo.lock`).
  The v5.22.1 reader on a 6.0 `.rez` (systemslab's current pin) is dropped:
  6.0 writes no `.rez`, and 5.22.1 does not read `.dendro`, so systemslab's
  pin must move to a reader that does (5.23.0 or later: the same dendro,
  metriken-archive and metriken-query versions as 5.25.1; only 5.25.1 was
  measured) before it consumes 6.x output (systemslab entry).
- A test that 6.x refuses an agent older than 5.21.0 at startup and mid-run
  (decision 6; metriken-recorder entry, check 3).
- Smaller gaps: `recording convert` is tested on V2 raw snapshots only and
  6.0 agents produce V3; the WASM viewer has no `.dendro` test;
  `tests/viewer_smoke.sh` (A/B tarballs, real combined parquet) runs in no
  workflow; `site/viewer/data/mr2-report.parquet` (a 5.11.0 report) is
  checked in and read by no test; no test upgrades a v1 tar archive.

### Behaviour

- **Endpoint detection.** `record` takes a 2xx answer on `/metrics/binary`
  that decodes as a metriken-exposition `Snapshot` as a Rezolus agent
  (`probe_endpoint`, `src/recorder/mod.rs:334`), and probes at all only when
  the URL's path is `/`. cachecannon serves msgpack there, so a `.dendro` run
  against it tries to stream it and is refused at startup. With `.dendro` the
  only output: stream any source whose `/metrics/stream` handshake opens,
  Rezolus agent or not. A source that answers `/metrics/binary` and
  identifies as a Rezolus agent (`/status`) but cannot stream is refused
  (decision 6); the agent serves no `/metrics` route to scrape. Any other
  source is scraped at `/metrics`. The metriken entry's plan for producers
  depends on this: cachecannon and llm-perf are streamed once they serve the
  route. This is the metriken-recorder entry's step 2, in rezolus's own
  recorder, before the library is extracted.

  Done 2026-10-12 (6.0.0-alpha.50; in metriken-recorder `src/detect.rs`
  since #1448): `src/recorder/detect.rs` asked a `/` or
  `/metrics/stream` URL for its stream first and hands any other answer to
  the `Probe` hook (`src/recorder/agent_probe.rs`), which recognises an
  agent by `/status` or the `/` banner; `/metrics/binary` is no longer read.
  The handshake's labels and metadata are adopted below the user's and the
  hook's. The metadata reads are bounded by the scrape timeout, which also
  closes the backlog's "unbounded startup probe".

### Removing the `.rez`, parquet and raw writers (blocks 6.0.0)

Inventory taken at upstream/main 4ffded35. The `.rez` container code (the v3
writer, `parquet_ingest`, `rez_v3_rewrite`, `to_dendro`) is metriken-storage's
(feature `rez`), re-exported by `crates/rez/src/lib.rs`; the rows below are
rezolus's callers of it and its own parquet and raw writers. The fixture
writers behind `test-support` (`rez::rez::recorder_tests_support`,
`rez_stream`) stay, because the read path is still tested on `.rez`.

`record` and hindsight: **done (this PR).** The metriken-recorder entry's
step 2 removes these and states the refusals: `record -o x.rez`, `.parquet`,
`.raw`, any other non-`.dendro` output, `--format` other than `dendro` and
`--separate` are refused with a pointer to a 5.x recorder (5.27.0 or later) or
`rezolus recording upgrade --to dendro`; hindsight refuses an `output` not
ending in `.dendro` at startup. The table below is the inventory as taken; the
Save as Report and `recording` rows after it were open then and have been done
since #1554, #1758 and #1760.

| Writer | Where | Writes |
|---|---|---|
| `Format::{Rez, Parquet, Raw}` and their defaults | `src/main.rs:42`, `src/recorder/config.rs:60-124` | output selection |
| `Sink::Rez` and its match arms in `RezStream`, and `start_rez_recorder`'s `else` branch. `start_rez_recorder`, `build_rez_metadata` and `build_rez_labels` also serve `Sink::Dendro` and stay, renamed. | `src/recorder/mod.rs:1598-1609` (variant), arms from `:1669` to `:2041`, `:2078-2084` (`else`) | `.rez` v3 through `rez_v3_writer::{RezArchive, StreamRecorderV3}` |
| `build_parquet_converter`, the `Format::Parquet` arms | `src/recorder/mod.rs:1238`, `:3503`, `:3541` | parquet through `MsgpackToParquet` |
| the `Format::Raw` arm | `src/recorder/mod.rs:3476` | raw msgpack |
| `--separate`, `separate_output_path`, `demote_from_rez` | `src/recorder/mod.rs:247`, `:1220`, `:2301` | one parquet or raw file per endpoint |
| hindsight `Writer::Rez`, `HindsightBuffer::create` and the `Writer::Rez` match arms. `Writer::Dendro` and `create_dendro` stay. | `src/hindsight/buffer.rs:75-79` (variant), `:137-156` (`create`), arms from `:175` to `:297` | `.rez` v3 buffer |
| hindsight `.rez` dump | `src/hindsight/buffer.rs:485-515` (`vacuum_into`, `copy_range`) | `.rez` dump of a `.rez` buffer |
| hindsight `output` ending `.parquet` | `src/hindsight/mod.rs:180` | warns and writes `.dendro`; becomes a refusal |

Save as Report, server (`src/viewer/actions.rs`, `save_with_selection` from
:751) and WASM (`crates/viewer/src/lib.rs`, `save_with_selection` from
:1018); the builders are in `crates/report-save/src/lib.rs`:

| Source | Builder | Writes today | Call sites |
|---|---|---|---|
| `.dendro` | `build_dendro_report` (:606) | `.dendro` (stays) | via `build_rez_report_from_rez` |
| `.rez` | `build_rez_report_from_rez` (:535) | `.rez` via `rez_v3_rewrite::copy_recordings_into` | `src/viewer/report_save_rez.rs:20`, `actions.rs:863`, `crates/viewer/src/lib.rs:1055` |
| two parquets (compare) | `build_rez_report_from_parquets` (:720) | `.rez` via `parquet_ingest`; row trim via `parquet_rows_in` (`crates/report-save/src/lib.rs:467`), which goes with it; `rewrite_parquet_bytes` (`:388`) also serves the one-parquet row and goes when both rows have gone | `actions.rs:910`, `crates/viewer/src/lib.rs:1088` |
| one parquet | `save_single_parquet` (:183) | parquet | `src/viewer/report_save.rs:21`, `crates/viewer/src/report_save.rs`, `actions.rs:922`, `crates/viewer/src/lib.rs:1099` |
| two parquets (A/B tarball) | `save_combined_ab_tarball` (:212) | `.parquet.ab.tar` | none outside its own tests; goes with `combine --ab` |

`recording` subcommands (`src/parquet_tools/`):

| Subcommand | Writer | Writes today |
|---|---|---|
| `combine` | `combine_rez_v3` (`combine.rs:344`) | `.rez` from `.rez` inputs |
| `combine` | `combine_parquet_to_rez` (`combine.rs:500`) | `.rez` from parquet inputs |
| `combine` | `combine_and_write` → `write_parquet` (`combine.rs:790`, `:1467`) | row-merged parquet |
| `combine --ab` | `write_ab_tarball` (`combine.rs:859`) | `.parquet.ab.tar` |
| `combine` | `combine_dendro` (`combine.rs:406`) | `.dendro` from `.rez` and `.dendro` inputs (stays); refuses parquet inputs |
| `convert` | `convert_file` with `MsgpackToParquet` (`convert.rs:372`, `:446`) | parquet from raw |
| `filter` | `filter_rez_v3` (`filter.rs:364`), tar inputs upgraded first (`filter.rs:187`) | `.rez`, in place unless `-o` |
| `filter` | `filter_parquet_file` (`filter.rs:80`) | parquet, in place unless `-o` |
| `snapshot` | `snapshot_rez` (`mod.rs:799`) | `.rez` copy of a `.rez` (`vacuum_into`, or a file copy for tar); a `.dendro` input already gives a `.dendro` |
| `upgrade` | `upgrade_rez` (`mod.rs:845`), the default `--to v3` | v3 `.rez` from tar, in place unless `-o` |
| `annotate` | `annotate_rez_any` → `annotate_rez_v3` (`annotate.rs:403`, `:487`), tar upgraded in place first | in-place `.rez` |
| `annotate` | `annotate_parquet`, `annotate_systeminfo`, `set_source_metadata`, `set_node_metadata`, `unannotate_parquet` over `rewrite_parquet` (`annotate.rs:170-865`, `mod.rs:1027`) | in-place parquet |
| `annotate --event`, `check --annotate`, MCP `add_event`, `remove_events`, `run_checks` with `annotate` | `events::{add_events_selected, remove_events_selected}` (`events.rs:200`, `:280`), `write_events` and `append_to_parquet` (`:458`, `:171`), `check::annotate_events` (`check.rs:838`) | in-place `.rez` (annotate path) or parquet |
| MCP `export_query` | `src/mcp/export.rs:50`, `:237` | CSV or parquet of one query's result rows |

Three pieces of work the removal needs and that do not exist today:

- **parquet to `.dendro`.** No path writes a parquet's rows into a `.dendro`:
  `parquet_ingest` writes `.rez`, and `combine` into a `.dendro` refuses
  parquet inputs (`combine.rs:208-216`). Save as Report from a parquet
  source and `combine` and `filter` of parquet inputs need one. `annotate`'s
  refusal on a parquet points at it (below), so it also needs a CLI form,
  for example `recording upgrade --to dendro` accepting a parquet.
- **`.rez` to `.dendro` in the WASM viewer.** `to_dendro` is re-exported only
  under `crates/rez`'s `write` feature (`crates/rez/src/lib.rs:14-15`), which
  the WASM viewer turns off. Whether metriken-storage's conversion builds for
  wasm32 without that feature is not checked.
- **raw to `.dendro`.** `convert` writes through `MsgpackToParquet` only.
  metriken-storage's writer stages V1 to V3 snapshots (metriken-recorder
  entry, "Left alone"), so this is a new caller, not new format code.

**Per-subcommand behaviour (decided 2026-10-12).** Decision 5 says which
files are written; these say how each subcommand behaves on an input it can
no longer write back. They were proposed here and accepted as a set, with
`export_query` removed rather than kept.

- **`annotate` on a `.rez` or a parquet** (and `--event`, `check --annotate`,
  MCP `add_event`, `remove_events`, `run_checks` with `annotate`, which share
  its writer): refused, with a pointer to `recording upgrade --to dendro` for
  a `.rez` and to the parquet-to-`.dendro` path for a parquet. 6.x keeps no
  `.rez` or parquet rewriter (`annotate_rez_v3`, `rewrite_parquet` go).
- **`filter` on a `.rez` or a parquet:** writes a `.dendro` at `-o`, which
  becomes required for those inputs (no in-place filter, since the container
  changes).
- **`combine`:** writes `.dendro` only. `.rez` inputs go through
  `combine_dendro`'s existing conversion; parquet inputs go through the new
  parquet-to-`.dendro` path. `--ab` and the row-merged parquet output are
  removed; a 2-source `.dendro` is the A/B form.
- **`convert`:** raw to `.dendro`. With no `-o` the output path is derived
  from the input as it is today (`convert.rs:66`), with `.dendro` in place
  of `.parquet`: `rezolus.raw.zst` becomes `rezolus.dendro`.
- **`snapshot` of a `.rez`:** writes a `.dendro` through `upgrade --to
  dendro`'s conversion. Whether `convert_v3_to_dendro` reads a consistent
  snapshot of a `.rez` that a 5.x writer is still appending to (a 5.x
  hindsight buffer) is not checked; if not, a `.rez` input is refused.
- **`upgrade`:** `--to dendro` becomes the default and `--to v3` is removed,
  so a tar `.rez` converts straight to `.dendro`; `-o` is required, as it is
  for `--to dendro` today (`mod.rs:732`).
- **Save as Report:** a `.rez` source converts to a `.dendro` report;
  parquet sources, single and compare, go through the parquet-to-`.dendro`
  path. If the WASM viewer cannot convert, its `.rez` and parquet sources
  offer no report save, with a message pointing at `rezolus view`.
- **MCP `export_query`:** removed, with its `--export-dir` flag. It wrote
  one query's result rows as CSV or parquet.

### Callers that ask `record` for parquet or `.rez` (block 6.0.0)

Each must ask for `.dendro` (and, where it combines files afterwards, combine
`.dendro`) before 6.0.0, because 6.x refuses the other outputs.

- `docker/rezolus-capture` and `scripts/rezolus-capture`: **done (this
  PR).** They recorded parquet and then ran `parquet combine`; each capture is
  now one `record` with an `--endpoint` per source writing `capture.dendro`.
- `data/test_fixtures/compare-demo.sh`: **done (this PR).** Records
  `baseline.dendro` and `experiment.dendro` and combines them into one
  `.dendro`.
- CI smoke steps in `.github/workflows/cargo.yml`: **done (this PR).** The
  release and debug steps record `.dendro`, and `-o rezolus.rez` is kept as
  a check that the refusal exits 2.
- llm-perf's server metrics: done. llm-perf records in-process and ignores
  `rezolus_bin` (llm-perf `src/recording.rs:102-105`).
- systemslab's runner: asks a rezolus from 5.19 for `-o metrics.rez`
  (systemslab `crates/runner/src/metrics.rs:293`, `MIN_REZ_VERSION` :411,
  the choice at :466). Decision 14.

Not blocking: `labels/specs/cpu_saturation.toml` and
`scheduler_contention.toml` record `-o /tmp/recording.rez` with a pinned
5.17.1-alpha.8 recorder (`cpu_saturation.toml:45-46`,
`scheduler_contention.toml:46-47`), which tagging 6.0.0 does not change.
Moving that pin to 6.x needs `-o /tmp/recording.dendro` and the collected
artifact renamed (`cpu_saturation.toml:63`, `:73-74`;
`scheduler_contention.toml:64`, `:74-75`). The comment that any agent version
serves (`cpu_saturation.toml:57`, `scheduler_contention.toml:58`) goes with
that move, since 6.x refuses an agent older than 5.21.0.

### metriken path (blocks 6.0.0)

Narrowed on 2026-11-05 (decision 8): step 4 only, with the step 5 work
merged by then.

Decision 7: metriken path steps 4 to 7 released and rezolus on them, and each
follow-up listed in decision 7 either landed or measured and dropped, with the
result recorded in the metriken entry. Step 4 moves `record`, hindsight and
the live viewer onto `metriken-recorder`; step 7 moves `crates/dashboard` and
the viewer crates into `metriken-dashboard` and `metriken-viewer`.

### Measurement

Deferred on 2026-11-05 (decisions 10 and 11).

Most numbers behind the format were measured once, while deciding one design
question; the scripts behind several are on a test host and not in any
repository. Before 6.0.0:

- commit the measurement harness (recorder transport comparison, open cost,
  writer replay) to the repository;
- record one agent to `.dendro` with 6.0 and to `.rez` and parquet with a 5.x
  recorder at the same time (6.0 writes neither), at the settings `record`
  uses, at 1 s and 100 ms, with and without per-task series, and compare
  sizes;
- run `hindsight` and `record` on a Linux host for 24 hours and log RSS, CPU,
  file size, free-list size and `-wal` size. The run fails if, at hour 24,
  hindsight's RSS or file size (its retention full by then) or `record`'s
  RSS is more than 5% above its value at hour 12. `record`'s file grows by
  design; its size is logged with no threshold.

### Documentation

- One 5.x → 6.0 upgrade page. The material is now spread across the
  CHANGELOG, `docs/usage.md` and dendro's `FORMAT.md` and `WIRE.md`. It says
  that 6.x writes `.dendro` only and reads `.rez` and parquet, how to convert
  (`recording upgrade --to dendro`), and that an agent older than 5.21.0
  needs a 5.x recorder or an agent upgrade.
- `site/docs/usage.html` and `site/docs/architecture.html` describe parquet
  and `.rez` and never mention `.dendro`.
- The README embedded in the viewer bundle by `.github/workflows/release.yml`
  says the viewer reads parquet; it also reads `.rez` and `.dendro`.
- The `recording` command's about text names `.parquet` and `.rez` only
  (`src/parquet_tools/mod.rs`).
- `src/mcp/skill/SKILL.md` gives `rezolus record -o out.rez` as the way to
  make a recording.
- `config/hindsight.toml`'s `output`, the path a dump is written to, moves
  from `/var/lib/rezolus/rezolus.rez` (5.25.1) to
  `/var/lib/rezolus/rezolus.dendro`. On a package upgrade an unmodified config
  follows it, and anything that reads dumps at the `.rez` path finds the last
  5.x dump. The upgrade page says so. A modified config that still names a
  `.rez` output is refused at startup under decision 5, and the upgrade page
  says that too. The config's comment on a `.rez` output
  (`config/hindsight.toml:17`) goes.
- `CLAUDE.md`, `docs/usage.md` and `record`'s help text describe `.rez`,
  parquet and raw output, `--separate` and the `.rez` hindsight buffer. The
  help text of `recording upgrade` (`--to v3`, in place), `snapshot` (a
  `.rez` copy), `combine` (`--ab`, the row-merged parquet), `filter` (in
  place) and `convert` (parquet) describes outputs 6.x removes. `CLAUDE.md`,
  `docs/usage.md` and `src/mcp/skill/SKILL.md` describe MCP `export_query`
  and `--export-dir`. All of these change with the writers.

### Distribution

- The Homebrew tap (`iopsystems/homebrew-iop`, `Formula/rezolus.rb`) was at
  5.19.0 with sixteen bump PRs open (iopsystems/homebrew-iop#134–#151). On
  2026-11-06 it is at 5.29.2, and 5.29.2 produced one bump PR
  (iopsystems/homebrew-iop#172), landed through `pr-pull` (GitHub shows it
  closed).
  `install.sh` sends macOS users to the tap.
- Hosts whose agents are older than 5.21 must be upgraded before a 6.0
  recorder can record them; until then a 5.x recorder records them
  (decision 6).

### Release candidate

Waived on 2026-11-05 (decision 10).

Run a release candidate's agent, `record` and `hindsight` for a day on a Linux
host and on one fleet host, and read the results with the 5.25.1 and the 6.0
reader.

## GO criteria for tagging 6.0.0

- The fixture tests pass in CI (the cross-version job is deferred,
  decision 11).
- The endpoint detection fix and the refusal of agents older than 5.21.0
  (decision 6) are merged, with tests.
- No 6.x mode writes `.rez`, parquet or raw: every writer in the inventory
  above is removed or writes `.dendro`, as the per-subcommand decisions
  say.
- Independently of the inventory: outside `#[cfg(test)]` modules, nothing
  in `src/`, `crates/viewer` or `crates/report-save` names `RezArchive`,
  `StreamRecorderV3`, `MsgpackToParquet`, `ArrowWriter` or
  `copy_recordings_into`. The first two write `.rez`, the next two write
  parquet, and the last copies `.rez` into `.rez`. The one use allowed is
  `ArrowWriter` staging a 5.x combined parquet while it is converted to
  `.dendro` (decision 12). `rez_v3_rewrite::upgrade_tar_to_v3` and
  `rez_v3_writer::ManifestSeed` are not on the list, because 6.x still used
  them (below, "Out of scope"); neither remains in `src` or `crates` at
  52186192.
- Every caller listed under "Callers that ask `record` for parquet or `.rez`"
  records `.dendro`.
- metriken path step 4 is released and rezolus is on it (decision 8).
- The three Prometheus ingestion fixes of decision 13, with decision 15's
  storage as served in place of its renaming, are released in metriken and
  rezolus is on them. Done 2026-11-12 (#1689).
- systemslab reads dendro schema 5 with decision 13's float kinds and
  decision 15's histogram scale, and its runner records `.dendro`, merged
  (decision 14). Done 2026-11-13 (iopsystems/systemslab#6853 and #6855;
  the pin is on rezolus 9961bc9e since #7002).
- An RPM upgrade keeps the units enabled and running (decision 17). Done
  2026-11-12 (#1692).
- hindsight says why it refuses an agent at startup and creates nothing
  first (found 2026-11-06, while writing the upgrade page). Done:
  `tests/hindsight_dump.rs`,
  `an_agent_older_than_the_stream_is_refused_with_a_message_and_nothing_created`.
- `site/docs/usage.html`'s config example uses `alias =`, in the release PR
  (the site deploys from main, and 5.29.2 ignores `alias`).
- The upgrade page and the documentation fixes above are merged.
- The Homebrew formula is at the release being tagged, or the tap's bump
  automation is fixed so the tag produces one PR that is merged.
- dendro's single-file container is settled (decision 18). Decided:
  adopted, and 6.0.0 ships on dendro format v6 (decision 19). Met when v6
  is implemented in dendro, metriken, rezolus and systemslab in the order
  decision 19 sets, and a v4 or v5 `.dendro` converts on open.
- A full `cargo-build` run passes at the commit to be tagged (decision 18).
- dendro storage audit finding 2 cannot corrupt a reader's view of an
  archive edited in place: removed by the single-file container or fixed in
  dendro (below, "dendro storage audit findings 1 and 2"). Decision 19
  chooses removal by v6.
- `record` and `hindsight` pass metriken-recorder GO check 6 against
  38122d4e, measured with `scripts/recorder-cost.sh` (decision 20). Open:
  on 2026-12-17, on dendro v6, `hindsight` passes and `record`'s CPU passes
  by the letter but is about 11% worse paired by round (decision 23 judges
  it on v6; the owner decides).

## dendro storage audit findings 1 and 2 (2026-12-02)

dendro's `docs/journal/2026-11-18-storage-audit.md` confirmed two
findings that dendro leaves unfixed on its current SQLite format until the
single-file container ships (the audit's "Disposition" section). This
section records a check of every rezolus path that opens an archive while a
writer may be live.

**Finding 1** (a `std::fs` open and close of an archive in the process that
writes it drops the writer's POSIX locks; another process's refused
`ArchiveMut::open` then deletes the live `-wal`). Fixed in rezolus. The
paths that did this were both in the live viewer (`view http://...`), which
writes its archive in the same process:

- Its `LiveReader` reopened the archive through
  `RezReader::open_recordings`, which reads the header with `std::fs`. It
  now opens through `RezReader::open_recordings_written_here`, SQLite only.
  Test: `a_live_reader_keeps_the_writers_locks` in `src/viewer/live.rs`.
- Save as Report read the live archive with `std::fs::read`
  (`src/viewer/report_save.rs`). It now builds the report from a sealed copy
  made through SQLite (`live_copy` in `src/viewer/actions.rs`), as the live
  Save does. The copy also holds the commits still in the `-wal`, which the
  main file alone did not. Test:
  `a_live_save_as_report_keeps_the_writers_locks`.

Both tests make the refused `ArchiveMut::open` from a second process. The
first fails with the old code at its `-wal` check. The second fails with the
old code because the report built from the main file alone has no rows
(500), and fails at its `-wal` check when a `std::fs` read of the archive is
added before the copy. `record` and hindsight touch their output only
through metriken-recorder's writer, dendro's `Archive::open` (hindsight's
`/status` and dumps) and `std::fs::metadata`, none of which closes a
descriptor on the file. The edits drop their readers before
`ArchiveMut::open` and publish after the write handle is closed. An edit
run against a running archive is refused at SQLite's lock while the writer
keeps it; the tests' second process makes that refused open against a dendro
writer in the test process (`HindsightBuffer`).

**Finding 2** (dendro's read open falls back to `immutable=1` when it
cannot create the `-shm` sidecar, and an `immutable=1` handle reads pages a
writer rewrites under it). Open; a GO criterion for 6.0.0 (see "GO criteria for tagging 6.0.0" above):

- dendro falls back only when no `-wal` exists (`Archive::open`, dendro
  0.8.3 `src/archive/sqlite.rs:1019-1031`). A running `record`, hindsight
  buffer or live view always has one, so a reader without write access to
  the directory, such as another user following a root-owned hindsight
  buffer, reads through the `-wal` or is refused. Test:
  `a_reader_without_write_access_reads_a_live_archive_through_its_wal`,
  which simulates the other user with `chmod` and checks that the main file
  alone (what `immutable=1` reads) ends before the last row the reader
  found.
- What remains: a reader that cannot create files in the directory opens a
  finished archive (no `-wal`) and gets an `immutable=1` handle. If anyone
  with write access then edits that file in place (`recording annotate`, `recording check
  --annotate`, `recording upgrade FILE` of a schema 5 archive, MCP
  `add_event`, `remove_events`, `run_checks` with `annotate=true`), the
  edit's close checkpoints into the file and the reader can return corrupt
  data or errors until it reopens. Nothing in rezolus can detect the reader,
  since an `immutable=1` handle takes no locks. Writers that put a new file
  in place (`record`, hindsight, an in-place `filter`, the schema 4
  `upgrade`, every `-o` edit) are not affected: the reader keeps the old
  file.
- Only the reader's view is affected; the edit writes the file correctly.
- Not documented for users as a limitation (owner, 2026-12-02). Before
  6.0.0 it is removed, either by the single-file container, which has no
  `immutable=1` fallback (dendro's container entry requires its copy-forward
  from v4 and v5 files to fall back to `immutable=1` only on a read-only
  filesystem), or by the audit's proposed fix on the current
  format: fall back to `immutable=1` only when the filesystem is read-only
  (`statvfs` `ST_RDONLY`). Decision 19 chooses the container. The
  `statvfs` fix refuses a reader that cannot create the
  `-shm` on a writable filesystem, such as another user reading a finished
  archive in a root-owned directory; whether that cost is acceptable is
  decided with it. Tracked in dendro.
- This case was not reproduced in rezolus; it follows from the audit's
  probe and from reading rezolus's edit paths.

## Out of scope for 6.0.0

- Segment compaction (dendro `CompactSpec`), and the "20 segments to 1"
  acceptance of #1224's phase 4 that depends on it. The decision 7 follow-up
  on compaction keeping long-layout metadata was in scope until decision 8
  moved it after 6.0.0; compaction itself is not.
- #1224's optional phase 5, an in-agent archive, which overlaps #1144.
- Reading `producer_epochs`, which 6.0 writes and nothing reads yet
  (`2026-10-05-metadata-after-agent-restart.md`).
- Removing the `.rez` writer from metriken-storage. rezolus stops writing
  `.rez` output, but still stages tar inputs through
  `rez_v3_rewrite::upgrade_tar_to_v3` (`src/parquet_tools/mod.rs:924`,
  `src/parquet_tools/combine.rs:439`) and seeds its `.dendro` sinks with
  `rez_v3_writer::ManifestSeed` (`src/recorder/mod.rs:1786`,
  `src/hindsight/mod.rs:301`, `src/viewer/live.rs:165`). Storage keeps
  those, or rezolus replaces them first. Whether storage keeps the rest of
  the writer for other users is metriken's decision. At 52186192 rezolus
  names neither `upgrade_tar_to_v3` nor `ManifestSeed`.

Until 2026-10-12 this list began with "Moving the viewer into metriken crates
(metriken entry, path step 7)", and said 6.0.0 ships from whichever side holds
the recorder and `crates/rez` when it is tagged. Decision 7 moved both into
scope.
