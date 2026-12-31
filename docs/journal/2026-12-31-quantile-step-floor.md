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

## Method

A release build of `053e0bd8` (6.0.0-alpha.237) with a temporary patch that
dumps each query's values, resolutions and anomalies, and optionally drops
every TrendChange whose change is under 3 bucket widths. Unless said
otherwise, a TrendChange's *change* is the difference between the upper
medians of the 20 samples before it and the 20 from it, in the width of its
bucket (`cusum::local_resolution`: the larger of the sample's own width and
the median of its neighbours'). Sample n of cachecannon is at epoch 1776443959 + n.

## What the cachecannon steps are

| sample | p99 before → after (20-sample medians) | widths | score |
|---|---|---|---|
| 120 | 114687 → 106495 | 1 | 4.66 |
| 150 | 106495 → 114687 | 1 | 4.66 |
| 190 | 114687 → 98303 | 2 | 9.32 |
| 220 | 114687 → 98303 | 2 | 11.26 |

The p99 is mostly at 106495 for samples 120 to 149, at 114687 for 150 to 170
and 180 to 189, at 106495 for 171 to 179, at 98303 and 106495 for 190 to
209, at 114687 for 210 to 219, and at 98303 and 106495 from 220. All four
TrendChanges fall on changes in the syscall rate,
`sum(irate(syscall[1m]))`: it rises at 120 (0.96M/s to 1.07M/s), 190
(1.05M/s to 1.25M/s) and 220 (1.22M/s to 1.31M/s), where the p99 falls, and
drops from 1.10M/s to 1.01M/s for samples 150 to 159, where the p99 rises.
The detector lists the first three on the rate series, and the recovery at
160 instead of the drop at 150.

## What a floor would hide

**Recordings.** A floor of 3 widths on the change, applied where
`identify_anomalies` lists TrendChanges, removes:

- `cachecannon.dendro`: 54 of the 73 TrendChanges on histogram quantiles
  (1 under one width, 34 of 1 to 2 widths, 19 of 2 to 3).
- `c16.dendro`: 18 of the 51 on Rezolus histograms (4 under one width, 9 of
  1 to 2, 5 of 2 to 3). One of the four under one width, `syscall_latency`
  p50 at sample 71, is there only because that sample's own bucket is
  524288 wide; its median goes from 639 to 9215. Its 10 TrendChanges on quantiles of scraped
  histograms are all 3 or more le rungs apart, so a rung floor would remove
  none of them. A floor in that loop leaves `ladder_medians` cutting at the
  unfiltered changes; c16's totals become PointOutlier 1154, Combined 562,
  LevelShift 22, TrendChange 128 (TrendChange 146 without it).

What is shown about them: for each, the largest difference, over all
values, in the share of samples at or below that value between the 20
samples before and the 20 after. On cachecannon it is more than half for 47
of the 54, and 15 of the 54 fall on the same sample as a TrendChange of
`sum(irate(syscall[1m]))`. On c16 it is more than half for only 4 of the 18;
the other 14 were not shown to be real changes. The case for no floor rests
on cachecannon and the synthetic steps, not on c16.

The counts depend on how the change is measured. A floor on
`cusum::step_excess`, the excess the score is made of, would remove 53 of
the 73 and 7 of the 51. They also depend on where the floor sits: applied
right after `perform_cusum_analysis_with_allan` instead, it removes as many
TrendChanges, but on cachecannon the LevelShifts go from 10 to 31, since a
LevelShift near a TrendChange is dropped only while the TrendChange is
there; on c16 PointOutliers go from 1154 to 1155 (on `syscall_latency` p50,
which is not on a ladder). A floor there would partly relabel steps rather
than hide them.

**Synthetic steps.** The ignored test `measure_sustained_quantile_steps`
(`src/mcp/anomaly_detection/mod.rs`) quantizes a level, with independent
Gaussian noise of sigma times the level, to the bucket upper edges of
grouping power 2, 3 or 7, steps it down by a number of widths at sample 150
(to the end, or for 30 samples), and counts over 20 seeds a TrendChange
within 10 samples of the step's edges. The seeds set the level's phase
within its bucket; at power 2 none of the 20 phases lies between 0.33 and
0.74 of a bucket. LevelShift was 0 in every cell. Step to the end (the
30-sample excursion differs by up to 3 seeds per cell):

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

A 3-width floor on the change in the 50-sample medians removed every
TrendChange in the 0.5w to 2w columns and none at 3w and above. So with
noise of at most 1% of the quantile at powers 2 and 3, and with none at 7,
the floor would hide a sustained step of 1 to 2 widths that is now reported
in 16 to 20 of 20 seeds. With 3% noise, still below a bucket at powers 2 and
3, fewer are reported: 1 of 20 one-width steps at power 3. At power 7 with
1% or 3% noise a bucket (0.4% to 0.8%) is below the noise, the steps are
judged against the noise as on a series with no buckets, and the floor
changes nothing.

A one-bucket step in the quantile is not a change of one bucket in the
value behind it: that can be anywhere from 0 to 2 widths, since a value
just above an edge needs only a little to cross it. A true step of 0.05
width with no noise gave a TrendChange in 16 of 200 seeds at power 2, 9
at power 3 and 10 at power 7 (a temporary test over `quantized_step`).

**No step.** The ignored test `measure_unchanged_quantile` runs the same
series with no step, 200 seeds per cell, sigma 0.3%, 1%, 3% and 10%, with
independent noise and with noise of lag-1 correlation 0.5 and 0.9. Series
with any TrendChange or LevelShift, of 200 per cell:

| power | lag-1 | 0.3% | 1% | 3% | 10% |
|---|---|---|---|---|---|
| 2 | 0 | 0 | 2 | 0 | 0 |
| 2 | 0.5 | 1 | 5 | 28 | 20 |
| 2 | 0.9 | 14 | 68 | 174 | 189 |
| 3 | 0 | 0 | 2 | 0 | 1 |
| 3 | 0.5 | 1 | 5 | 17 | 93 |
| 3 | 0.9 | 14 | 69 | 196 | 197 |
| 7 | 0 | 0 | 1 | 0 | 0 |
| 7 | 0.5 | 21 | 89 | 93 | 105 |
| 7 | 0.9 | 192 | 199 | 200 | 200 |

Real quantiles are correlated: the median lag-1 correlation in the longest
stretch without a TrendChange (of at least 40 samples) of each quantile not
on a ladder is 0.65 on cachecannon (33 quantiles) and 0.49 on c16 (37).
Bucket hops in independent noise do not make steps. Correlated noise does,
and most at power 7, where from 1% noise up a bucket is below the noise: the
reports come from the trend test's response to correlated noise, not from
the buckets.

## Decision

No floor. A point outlier is one sample, and one sample one bucket off
carries no evidence: it is what a value near an edge does. A step compares
robust lines through 20 samples on each side, which leave a lone sample
out. That does not make it a test of most samples moving: a robust line
follows the bucket that holds the majority, so a smaller shift in the
majority moves it by a whole bucket (25% of the 20 samples on c16
`scheduler_running` p99 at sample 327, 35% on cachecannon
`scheduler_runqueue_latency` p99 at 122). The floor is still not the remedy:
on cachecannon it would hide steps that separate the samples before and
after clearly, and on the synthetic series every reported sustained step
of 1 to 2 widths. No floor also means accepting the TrendChanges and LevelShifts that
correlated noise makes on a quantile without a step (the lag-1 rows above).

Pinned by `a_sustained_one_bucket_step_on_a_histogram_quantile_is_a_trend_change`,
which fails with a 3-width floor in the TrendChange loop of
`identify_anomalies` and with one right after the CUSUM call.

## Reopen if

- A recording shows a TrendChange of under 3 widths on a quantile that
  hops between adjacent buckets with no sustained change in which bucket it
  is mostly in. The 14 c16 TrendChanges above that do not separate the
  samples by more than half are the place to look first, and so are the
  four with the same 20-sample median on both sides (cachecannon
  `syscall_latency` p50 at 149; c16 `itl` p90 at 66, `scheduler_running`
  p50 at 32 and p99 at 327).
- The trend noise scale changes so that a quantized series' noise is no
  longer measured from its own differences.
