# NVIDIA video engine metrics on one L4: values and refresh cost

Status: measured. The metrics match an independent NVML reader, the five calls
add about 4.0 ms to a refresh on a settled idle GPU and 2.5 ms under transcode,
and they do not change the idle GPU's pstate or power. Opened and closed
2026-12-31.

## Question

PR #1847 adds per-GPU video engine metrics to `gpu_nvidia`
(`src/agent/samplers/gpu/linux/nvidia/`): encoder, decoder, JPEG and
optical-flow utilization, each with NVML's sampling period, plus encoder
session count, average FPS and average latency. That is five NVML calls per
GPU per refresh. Before this run nothing had executed on a GPU. On an NVIDIA
L4, do the values equal what an independent NVML program reads, idle and
under encode, decode and transcode? What do the five calls add to a refresh,
and do they wake an idle GPU?

## Method

- One EC2 g6.xlarge (one NVIDIA L4, 4 vCPU), Debian 13, kernel 6.12.111,
  NVIDIA driver 550.163.01 from Debian. Two runs on fresh hosts.
- The first run gave the idle power, the idle cost and one encode phase. Its
  decode and transcode loads stopped after 1 to 1.5 s, so its results under
  those loads are not used. The second run repeated encode and gave the
  decode, transcode and loaded-cost results. Each load therefore rests on one
  run, except encode, which rests on two.
- Arms: base `main` at 053e0bd8 (6.0.0-alpha.237); branch 5de1a9ec
  (6.0.0-alpha.247, the PR with 053e0bd8 merged). Both were built on the host
  with `CARGO_PROFILE_RELEASE_LTO=off`, `CODEGEN_UNITS=16`, `DEBUG=false`, so
  **not** the shipped LTO profile.
- One config: only `gpu_nvidia`, on a port the host's own agent does not
  use. Every start checked that the process owned the port and that
  `/status` gave the expected version. The recording's metadata names the
  branch build.
- Independent reader: a C program of about 100 lines that `dlopen`s
  `libnvidia-ml.so.1` and prints the same five queries once a second, beside
  `nvidia-smi dmon -s u` and `nvidia-smi encodersessions`. Its `bench` mode
  times the five calls.
- Loads: 1080p30 H.264 input, unpaced, 60 s each. Encode was CPU decode
  with `h264_nvenc`. Decode was `-hwaccel cuda -hwaccel_output_format cuda` to
  `-f null`. Transcode was both. `-stream_loop -1` with `-hwaccel cuda`
  stops at the first loop on this ffmpeg (7.1, "hwaccel changed ...
  Impossible to convert between the formats"). A concat list of the input
  runs continuously, so check that a GPU-decode load is still running past
  the input's length before measuring.
- Cost: the `gpu_nvidia sampling latency` debug line over 100 refreshes per
  session, in 8 sessions ordered base, branch, branch, base, base, branch,
  branch, base. This ran idle and again with a transcode running.

## Results

| check | measured |
|---|---|
| encoder utilization | 50 % in the agent, the probe and dmon, under encode and transcode (consistent with one stream on one of the L4's two NVENC engines) |
| decoder utilization | 25 % under decode, 14 % under transcode, equal in all three; 0 % under encode |
| JPEG, OFA | present, 0 % throughout |
| sampling period | 200 ms for every engine, in the agent and the probe |
| encoder sessions | 1 under encode and transcode, 0 idle and under decode |
| average FPS | 439, the same as the probe; absent whenever the session count is 0 |
| average latency | agent / (probe µs × 1000) = 0.99–1.07; absent with no session |
| `gpu_utilization` | 12 % under encode, 1 % under decode, 2 % under transcode |
| startup line | `GPU 0 does not support: gpm`; no video query named |

NVML's encoder latency average reads 0.3–9.7 s for an unpaced encode at
439 fps, rising and falling in a cycle. `nvidia-smi encodersessions` shows
the same numbers. The agent reports what NVML returns, and this run does
not explain the values. In two of the four session starts the probe saw, its
first sample read `sessions=1 fps=0`.

Refresh cost, as the median of 4 session p50s per arm:

| condition | base | branch | branch − base | within-arm range | probe, five calls |
|---|---|---|---|---|---|
| idle, under 10 s after agent start | 46.29 ms | 49.26 ms | +2.97 ms | 1.46 ms | 2.52 ms |
| idle, 13 s or more after agent start | 48.65 ms | 52.69 ms | +4.04 ms | 0.20 ms | not measured |
| transcode | 48.37 ms | 50.87 ms | +2.50 ms | 1.49 ms | 3.05 ms |

The idle sessions step up about 12 s after the agent starts, about when the
idle GPU goes from P0 to P8 in the power windows (pstate was not logged during
the cost sessions), so they are split there: 47 refreshes per session before
10 s and 34 or 35 from 13 s. The p50 over all 100 refreshes, 47.55 against
49.96 ms, mixes the two states and understates the added cost in both. The probe
timed the five calls right after NVML initialised, so its idle figure compares
with the first row only. Under transcode the added cost is 0.82 times the
probe's figure. The base refresh, which makes none of these calls, already takes
46 to 49 ms for one GPU on this L4.
Its 13 NVML calls would take about 6.5 ms at the video calls' average of 0.5 ms,
so some of them must be much slower. `nvmlDeviceGetPcieThroughput` is documented
to sample for 20 ms and is called twice, but the calls were not timed one by
one. They are the slow ones: 22 ms each, most of the refresh; see
[Per-call cost of a `gpu_nvidia` refresh on an NVIDIA L4](2026-12-31-nvml-call-cost.md).

Idle power: with base or branch polled at 1 Hz, the GPU settled in P8 at
about 12.2 W. Base and branch differed by −0.01 W against a 0.17 W spread
between two windows of one arm. Every window began in P0: 11 one-second
readings with no agent, and 6 with an agent, whose window started 5 s after the
agent did. That fits about 11 s of P0 after a process initialises NVML.

## Not shown by one L4

- A GPU without NVENC: the `NOT_SUPPORTED` encoder probe path. The L4
  answers capacity 100 for H.264, HEVC and AV1.
- MIG, Tegra, a GPU lost mid-run, several GPUs and their index mapping, and
  JPEG or OFA under load.
- The shipped LTO build's refresh time. The time is in the driver, so it
  should not differ much, but that was not measured.
