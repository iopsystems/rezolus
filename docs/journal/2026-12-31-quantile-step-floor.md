# A bucket floor for TrendChange and LevelShift on histogram quantiles: NO-GO

**Status: NO-GO, measured.** `detect-anomalies` keeps reporting a sustained
step of one or two buckets on a histogram quantile as a TrendChange. The
point-outlier floor (`QUANTIZATION_MIN_STEPS`, 3 bucket widths, and
`LADDER_MIN_RUNGS` for quantiles of histograms scraped from Prometheus,
#1860) is not extended to TrendChange or LevelShift.

## Question

`histogram_quantile(0.99, syscall_latency)` on
`site/viewer/data/cachecannon.dendro` takes three adjacent bucket values
(98303, 106495, 114687: grouping power 3, buckets 8192 wide) and has
TrendChanges at samples 120, 150, 190 and 220. Point outliers on such a
quantile must be 3 bucket widths from their neighbours, because a value near
a bucket edge falls either side of it from sample to sample. Should a step of
fewer than 3 widths be a TrendChange or LevelShift at all?

## What the cachecannon steps are

Measured with a release build of `053e0bd8` (6.0.0-alpha.237), plus a
temporary print of each TrendChange's step (the change in the upper median
of the 20 samples each side, in bucket widths):

| sample | p99 before → after (20-sample medians) | widths | score |
|---|---|---|---|
| 120 | 114687 → 106495 | 1 | 4.66 |
| 150 | 106495 → 114687 | 1 | 4.66 |
| 190 | 114687 → 98303 | 2 | 9.32 |
| 220 | 114687 → 98303 | 2 | 11.26 |

The two sustained stretches at another bucket last 30 samples (120 to 150)
and 50 samples (190 to the end, at 98303 and 106495, with a return to
114687 for samples 211 to 217). `detect-anomalies` on `sum(irate(syscall[1m]))` and
`sum(irate(cpu_cycles[1m]))` in the same recording lists TrendChanges at the
same seconds as samples 120, 190 and 220 (epochs 1776444079, 1776444149,
1776444179). Three of the four p99 steps fall on load steps, so they are
changes in the recording, not artefacts of the bucket grid.

## What a floor would hide

**Recordings.** Of the TrendChanges on histogram quantiles in the exhaustive
sweep (same build and print), a floor of 3 widths on the median change would
remove:

- `cachecannon.dendro`: 54 of 73 (1 under one width, 34 of 1 to 2 widths,
  19 of 2 to 3).
- `c16.dendro`: 18 of the 51 on Rezolus histograms (4 under one width, 9 of
  1 to 2, 5 of 2 to 3). Its 10 TrendChanges on quantiles of scraped
  histograms are all 3 or more le rungs, so a rung floor would remove none
  of them and would not change the cuts `ladder_medians` takes from them.

**Synthetic steps.** The ignored test `measure_sustained_quantile_steps`
(`src/mcp/anomaly_detection/mod.rs`) quantizes a level, with Gaussian noise
of sigma times the level, to the bucket upper edges of grouping power 2, 3 or
7, steps it down by a number of widths at sample 150 (to the end, or for 30
samples), and counts over 20 seeds (bucket phases) a TrendChange within 10
samples of the step's edges. "Floored": of those, how many a 3-width floor on
the 50-sample median change removes. LevelShift was 0 in every cell (a
LevelShift within 20 samples of a TrendChange is dropped). Step to the end
(the 30-sample excursion differs by at most 2 seeds per cell):

| power | sigma | 0.5w | 1w | 1.5w | 2w | 3w | 4w | 6w |
|---|---|---|---|---|---|---|---|---|
| 2 | 0 | 10 | 20 | 20 | 20 | 20 | 20 | 20 |
| 2 | 1% | 9 | 16 | 20 | 20 | 20 | 20 | 20 |
| 2 | 3% | 2 | 5 | 14 | 17 | 18 | 20 | 20 |
| 3 | 0 | 9 | 20 | 20 | 20 | 20 | 20 | 20 |
| 3 | 1% | 7 | 16 | 19 | 20 | 20 | 20 | 20 |
| 3 | 3% | 0 | 1 | 8 | 15 | 16 | 20 | 20 |
| 7 | 0 | 7 | 20 | 20 | 20 | 20 | 20 | 20 |
| 7 | 1% | 0 | 0 | 0 | 0 | 0 | 1 | 8 |
| 7 | 3% | 0 | 0 | 0 | 0 | 0 | 0 | 0 |

The floor removed every TrendChange in the 0.5w to 2w columns and none at 3w
and above. With noise of at most 1% of the quantile at grouping powers 2 and
3, and with none at 7, a sustained step of 1 to 2 widths is reported in 16 to
20 of 20 seeds, and the floor would hide all of them. With 3% noise, which
is still below a bucket at powers 2 and 3, fewer are: 1 of 20 one-width
steps at power 3. At power 2 one bucket is
12.5% to 25% of the quantile, so 2 widths is a change of 25% to 50%. At
power 7 with 1% or 3% noise a bucket (0.4% to 0.8%) is below the noise: the
steps are judged against the noise as on a series with no buckets, and the
floor changes nothing.

**No step.** The ignored test `measure_unchanged_quantile` runs the same
series with no step, 200 seeds per cell, sigma 0.3%, 1%, 3% and 10%: at most
2 of 200 series get any TrendChange or LevelShift in a cell (power 2 and 3
at 1%: 2 LevelShifts each; power 3 at 10% and power 7 at 1%: 1 TrendChange
each), 6 series in all. Bucket hops alone do not make steps.

## Decision

No floor. A point outlier is one sample, and one sample one bucket off
carries no evidence: it is what a value near an edge does. A TrendChange
needs robust lines through 20 samples on each side to differ by 3 noise
units, so most of those samples must have moved. The measurements show that
this already rejects hops (the null above, and the test
`bucket_hops_of_a_histogram_quantile_are_not_steps`). They also show that
the steps a floor would remove are real sustained changes. On cachecannon
they coincide with load steps.

Pinned by `a_sustained_one_bucket_step_on_a_histogram_quantile_is_a_trend_change`,
which fails if a 3-width floor is added.

## Reopen if

- A recording shows a TrendChange of under 3 widths on a quantile that
  hops between adjacent buckets with no sustained change in which bucket it
  is mostly in. Five of the quantile TrendChanges above (1 on cachecannon, 4
  on c16) have the same 20-sample median on both sides. They were not
  examined; they are the place to look first.
- The trend noise scale changes so that a quantized series' noise is no
  longer measured from its own differences.
