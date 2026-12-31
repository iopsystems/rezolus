# Per-call cost of a `gpu_nvidia` refresh on an NVIDIA L4

Status: measured. Opened and closed 2026-12-31. Recommends a code change,
not made here.

## Question

[NVIDIA video engine metrics on one L4](2026-12-31-nvidia-video-engines-l4.md)
put a `gpu_nvidia` refresh at 46 to 49 ms for one NVIDIA L4 (the agent's
`gpu_nvidia sampling latency` debug line) and left open which calls take
that time. Which NVML calls make up the refresh? Should the slow ones move
off the async worker, be read less often, or both?

## Prediction as filed

The two `nvmlDeviceGetPcieThroughput` calls (receive and transmit), which
nvml.h documents as sampling over 20 ms, take about 20 ms each and together
at least 80 % of the sweep. Refuted if they take less than half of it.

Confirmed: 22.0 + 22.1 ms, 83-85 % of the sweep.

## Method

- One EC2 g6.xlarge (one NVIDIA L4, driver 550.163.01). One run. No rezolus
  build: a C probe,
  [`nvml_calls.c`](2026-12-31-nvml-call-cost/nvml_calls.c), loads
  libnvidia-ml and makes the 19 calls of `refresh_nvml`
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
  per call and per sweep, shares, the p50 per tenth of each part in time
  order, the time outside the two PCIe calls, the sweep without the five
  video calls, and the p50 of each 60-sweep block.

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
| whole sweep, p90 | 54.38 / 54.68 ms | 54.53 ms | 53.47 ms |
| PCIe receive + transmit, share of sweep | 84.2 / 83.6 % | 83.3 % | 85.4 % |

- The per-call timers account for the whole sweep: per round, sweep minus
  the sum of its calls is 0.8 µs p50 idle and 1.3 µs under load.
- No drift: the sweep p50 of each tenth of each part stays within
  49.4-54.1 ms; the PCIe receive p50 within 21.5-23.0 ms.
- Noise floor: the two idle 100 ms parts differ by 0.24 ms in sweep p50,
  and the p50s of their 60-sweep blocks span 52.20-53.09 ms. Spacing (1 s
  against 100 ms) moves the sweep p50 by 0.20-0.44 ms, inside that span: no
  measured effect.
- Under load: the sweep p50s of 60-sweep blocks span 51.28-52.57 ms,
  overlapping the idle blocks, so no difference in the whole sweep is shown.
  The time outside the two PCIe calls does separate: p50 8.51 and 8.41 ms
  idle (blocks 7.89-8.74 ms), 7.30 ms under load (blocks 7.08-7.47 ms),
  mostly in the video utilisation and link generation calls. That is one
  run per condition, and the load part also differs in pstate (P0) and
  process, so it is not attributable to load alone.
- Without the five video-engine calls (encoder, decoder, JPEG and OFA
  utilisation, and encoder stats), the idle sweep p50 is 48.7-49.0 ms; with
  them, 52.6-52.8 ms in the 100 ms parts.

## Inferred

- **Agreement with the agent.** The settled-idle agent figures in the
  earlier entry's run (13 s or more after start, median of four session
  p50s) are 48.65 ms without the video calls and 52.69 ms with them; the
  probe gives 48.7-49.0 and 52.6-52.8 ms. The 47.55 ms p50 that the earlier
  entry quotes pools refreshes from before and after a step about 12 s in,
  when the GPU appears to drop from P0 to P8, and so sits lower. The probe
  and the agent agree once the state is matched, and the earlier entry's
  open question is answered: the two PCIe calls are the slow ones.
- **The PCIe call's time.** 22 ms per call matches the 20 ms sampling
  interval nvml.h documents, plus about 2 ms, at either spacing and in
  either pstate. Whether the calling thread sleeps or spins during it was
  not measured.
- **What the block does to the agent** (read from the code at bf23af07).
  `Nvidia::refresh` makes these calls synchronously inside an
  `async fn`. The agent's runtime has one worker thread
  (`src/agent/mod.rs`, `.worker_threads(1)`), and a sampling pass polls
  every sampler in one task (`join_all` in
  `src/agent/exposition/http/snapshot.rs`). So for about 52 ms per GPU per
  pass no other sampler, HTTP request or stream on that runtime makes
  progress. On an 8-GPU host that would be about 0.4 s per pass if the cost
  scales per GPU, which one GPU cannot show.
- **The acquisition window.** The acquisition group `gpu_nvidia_devices`
  spans the whole sweep, so every `gpu_nvidia` metric carries a window of
  about 52 ms per GPU.

## Decision

Read the sweep as principle 17 asks of an expensive read: on
`BlockingWorker` (`src/agent/samplers/blocking.rs`) with its own
configurable minimum interval. `refresh` admits a sweep when one is due,
returns at once without waiting for it, and publishes the last completed
sweep. A value can be up to about one interval plus one consumer period
plus one sweep old, for a sweep shorter than the interval, and its
acquisition window, stamped by the blocking task around the NVML calls,
says when it was read. This is a documented departure from principle 10,
as for `drivehealth`.

Two alternatives fall short:

- Awaiting the blocking read inside `refresh` frees the runtime thread, but
  every sampling pass still takes at least the sweep.
- Reading PCIe throughput less often, alone, still holds the thread for
  44 ms per GPU on each pass that reads it.

Whether the driver overlaps the sampling windows of several GPUs, or of
receive and transmit, would need a host with several GPUs. With full
overlap a sweep would take about 22 ms + 8.4 ms × GPUs, since the other
calls take about 8.4 ms per GPU. Splitting PCIe throughput into an
acquisition group of its own narrows the other metrics' windows only if
PCIe is read in a separate pass over the devices, and principle 18 names
this sweep as one group, so that change would have to argue the exception
and update the principle.

Not made here.

## Not shown

Multi-GPU scaling, and whether the PCIe calls of several GPUs or of
receive and transmit overlap; other models and drivers (GPM, unsupported
on the L4, adds calls on A100/H100); CPU against wall time inside the PCIe
call; a compute or DMA-saturating load (the load run reached 12 % GPU
utilisation).
