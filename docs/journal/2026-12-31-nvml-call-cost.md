# Per-call cost of a `gpu_nvidia` refresh on an NVIDIA L4

Status: measured. Opened and closed 2026-12-31. Recommends a code change,
not made here.

## Question

An earlier measurement put a `gpu_nvidia` refresh at about 47.6 ms p50
for one NVIDIA L4 (the agent's `gpu_nvidia sampling latency` debug line).
Which NVML calls make up that time? Should the slow ones move off the async
worker, be read less often, or both?

## Prediction as filed

The two `nvmlDeviceGetPcieThroughput` calls (receive and transmit), which
nvml.h documents as sampling over 20 ms, take about 20 ms each and together
at least 80 % of the sweep. Refuted if they take less than half of it.

Confirmed: 22.0 + 22.1 ms, 84-85 % of the sweep.

## Method

- One EC2 g6.xlarge (one NVIDIA L4, driver 550.163.01). One run. No rezolus
  build: a C probe,
  [`nvml_calls.c`](2026-12-31-nvml-call-cost/nvml_calls.c), loads
  libnvidia-ml and makes the calls of `refresh_nvml`
  (`src/agent/samplers/gpu/linux/nvidia/mod.rs` and `video.rs` at bf23af07)
  in the sampler's order. Each call has its own timer, and one more timer
  covers the whole sweep. The symbols are the ones nvml-wrapper 0.12.1 calls
  (`nvmlDeviceGetHandleByIndex_v2`, `nvmlDeviceGetMemoryInfo_v2`; the others
  are the plain names). GPM is timed only when `nvmlGpmQueryDeviceSupport`
  says it is supported, which on the L4 it is not.
- Idle, one process: 15 s settle after `nvmlInit` (the L4 drops from P0 to
  P8 about 11 s after init, so timing at once would measure P0), then 300
  sweeps 100 ms apart, 60 sweeps 1 s apart (spacing check), 300 more
  sweeps 100 ms apart (drift check and noise floor). The pstate is logged
  beside each sweep.
- Load: an NVENC H.264 encode of a CPU-generated 1080p60 stream running
  throughout, a new probe process, 10 s settle, 300 sweeps 100 ms apart.
- [`analyze.sh`](2026-12-31-nvml-call-cost/analyze.sh) prints p50/p90/max
  per call and per sweep, shares, and p50 per tenth of each part in time
  order.

## Results (measured, one run)

Every call succeeded in every round. Idle parts ran in P8 (660 of 660
sweeps), the load part in P0 (300 of 300).

| call, p50 | idle 100 ms (2 × 300) | idle 1 s (60) | load (300) |
|---|---|---|---|
| `nvmlDeviceGetPcieThroughput` receive | 21.98 ms | 21.97 ms | 21.69 ms |
| `nvmlDeviceGetPcieThroughput` transmit | 22.11 ms | 22.02 ms | 21.67 ms |
| `nvmlDeviceGetTotalEnergyConsumption` | 3.16-3.18 ms | 3.21 ms | 3.35 ms |
| encoder, decoder, JPEG, OFA utilisation (together) | 3.8 ms | 3.8 ms | 3.0 ms |
| `nvmlDeviceGetCurrPcieLinkGeneration` | 0.47 ms | 0.47 ms | 0.32 ms |
| `nvmlDeviceGetTemperature` | 0.31 ms | 0.32 ms | 0.29 ms |
| the 10 other calls (together) | ≈ 0.05 ms | ≈ 0.06 ms | ≈ 0.07 ms |
| whole sweep, one timer | 52.58 / 52.82 ms | 53.02 ms | 51.79 ms |
| PCIe receive + transmit, share of sweep | 84.2 / 83.6 % | 83.3 % | 85.4 % |

- The per-call timers account for the whole sweep: per round, sweep minus
  the sum of its calls is 0.8 µs p50.
- No drift: the sweep p50 of each tenth of each part stays within
  49.4-54.1 ms; the PCIe receive p50 within 21.5-23.0 ms.
- Noise floor: the two idle 100 ms parts differ by 0.24 ms in sweep p50.
  Spacing (1 s against 100 ms) moves the sweep p50 by 0.20-0.44 ms, within
  the 0.89 ms spread of 60-sweep blocks of the 100 ms parts: no measured
  effect.
- Under load the sweep is 0.8-1.0 ms shorter, all of it in the video
  utilisation and link generation calls; the PCIe sum is unchanged. The load
  part also differs in pstate (P0) and process, so this is not attributable
  to load alone.

## Inferred

- The 22 ms per PCIe call is the driver's 20 ms sampling window, not CPU
  work: it is the same at every spacing and in both pstates. CPU time
  inside the call was not measured.
- The probe agrees with the agent: without the five video-engine calls the
  earlier agent build lacked (3.8 ms here), the probe's sweep is about
  48.7 ms, against the agent's 47.6 ms p50.
- `NvidiaSampler::refresh` makes these calls synchronously inside an
  `async fn`, so a tokio worker is held for ≈ 52 ms per GPU per refresh,
  and the acquisition group `gpu_nvidia_devices` spans the whole sweep. On
  an 8-GPU host that is ≈ 0.4 s per refresh if the cost scales per GPU,
  which one GPU cannot show.

## Decision

Move the sweep off the async worker and keep the PCIe throughput reads at
the refresh cadence. Reading them less often does not shorten a refresh
that reads them and leaves a 20 ms sample standing for several intervals.
Whether the PCIe calls of several GPUs (or receive and transmit) can run
concurrently is worth measuring on a multi-GPU host. Filed as a separate
change; not made here.

## Not shown

Multi-GPU scaling; other models and drivers (GPM, unsupported on the L4,
adds calls on A100/H100); CPU against wall time inside the PCIe call; a
compute or DMA-saturating load (the load run reached 12 % GPU utilisation).
