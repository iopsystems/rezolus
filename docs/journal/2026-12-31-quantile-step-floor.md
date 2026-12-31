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
every TrendChange whose change is under 3 bucket widths. A TrendChange's
*change* is the difference between the upper medians of the 20 samples
before it and the 20 from it, in the width of its bucket
(`cusum::local_resolution`). Sample n of cachecannon is at epoch
1776443959 + n.

## The cachecannon steps

| sample | p99 before → after (20-sample medians) | widths | score |
|---|---|---|---|
| 120 | 114687 → 106495 | 1 | 4.66 |
| 150 | 106495 → 114687 | 1 | 4.66 |
| 190 | 114687 → 98303 | 2 | 9.32 |
| 220 | 114687 → 98303 | 2 | 11.26 |

All four fall on changes in the syscall rate, `sum(irate(syscall[1m]))`: it
rises at 120 (0.96M/s to 1.07M/s), 190 (1.05M/s to 1.25M/s) and 220
(1.22M/s to 1.31M/s), where the p99 falls, and drops from 1.10M/s to
1.01M/s for samples 150 to 159, where the p99 rises. The p99 does not follow
every change of the rate: it stays at 114687 when the rate rises back at
160, and is at 106495 for samples 171 to 179 with no step in the rate.

## What a floor would hide

**Recordings.** A 3-width floor on the change, applied where
`identify_anomalies` lists TrendChanges, removes 54 of the 73 TrendChanges on
histogram quantiles of `cachecannon.dendro`, and 18 of the 51 on quantiles of
`c16.dendro`'s histograms not scraped from Prometheus. c16's 10 TrendChanges
on quantiles of scraped histograms are all 3 or more `le` rungs apart. In
that loop the floor leaves `ladder_medians` cutting at the unfiltered
changes, and c16's totals become PointOutlier 1154, Combined 562,
LevelShift 22, TrendChange 128 (146 without the floor).

For each removed TrendChange, the largest difference, over all values, in
the share of samples at or below that value between the 20 samples before
and the 20 after: more than half for 47 of the 54 on cachecannon (15 of the
54 fall on the same sample as a TrendChange of `sum(irate(syscall[1m]))`),
and for only 4 of the 18 on c16. For 13 of the other 14, the robust lines at
the split differ by 3 widths or more (`cusum::step_excess`, 3.5 to 20.9),
though the medians do not. The case for
no floor rests on cachecannon and the synthetic steps, not on c16.

Measured on `cusum::step_excess`, the excess the score is made of, instead
of the medians, a 3-width floor removes 52 of the 73 and 7 of the 51. Applied
right after `perform_cusum_analysis_with_allan` instead, it removes as many
TrendChanges but relabels some steps: a LevelShift near a TrendChange is
dropped only while the TrendChange is there, so cachecannon's LevelShifts
go from 10 to 31. c16's LevelShifts stay at 22, and its PointOutliers go
from 1154 to 1155.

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
in 16 to 20 of 20 seeds. At power 7 with 1% or 3% noise a bucket (0.4% to
0.8%) is below the noise, the steps are judged against the noise as on a
series with no buckets, and the floor changes nothing. A one-bucket step in
the quantile can come from a much smaller change in the value behind it: a
true step of 0.05 width with no noise gave a TrendChange in 16 of 200 seeds
at power 2, 9 at power 3 and 10 at power 7 (a temporary test over
`quantized_step`).

**No step.** The ignored test `measure_unchanged_quantile` runs the same
series with no step, 200 seeds per cell, sigma 0.3%, 1%, 3% and 10%, with
independent noise and with noise of lag-1 correlation 0.5 and 0.9. Series
with any TrendChange or LevelShift, of 200 per cell; the last column is the
same noise not put in buckets (resolution none), which gives the same count
at every sigma:

| power | lag-1 | 0.3% | 1% | 3% | 10% | no buckets |
|---|---|---|---|---|---|---|
| 2 | 0 | 0 | 2 | 0 | 0 | 0 |
| 2 | 0.5 | 1 | 5 | 28 | 20 | 102 |
| 2 | 0.9 | 14 | 68 | 174 | 189 | 200 |
| 3 | 0 | 0 | 2 | 0 | 1 | 0 |
| 3 | 0.5 | 1 | 5 | 17 | 93 | 102 |
| 3 | 0.9 | 14 | 69 | 196 | 197 | 200 |
| 7 | 0 | 0 | 1 | 0 | 0 | 0 |
| 7 | 0.5 | 21 | 89 | 93 | 105 | 102 |
| 7 | 0.9 | 192 | 199 | 200 | 200 | 200 |

Bucket hops in independent noise rarely make steps (6 of 2400 series).
Correlated noise does, and without buckets as often or more (in all but
one cell, 105 with buckets and 102 without): the trend test responds to
correlated noise with or without buckets. Real quantiles are correlated: the
median lag-1 correlation in the longest stretch without a TrendChange (of at
least 40 samples) is 0.65 over the 33 quantiles not on a ladder that have
such a stretch on cachecannon, and 0.49 over the 37 on c16.

The same test counts the TrendChanges a 3-width floor on the change in
the 20-sample upper medians would keep. In every correlated cell at powers 2
and 3 with sigma up to 3% it keeps none (of 1 to 961 per cell); at sigma
10% it keeps 4 to 157, and at power 7 from 0 of 29 (0.3%, lag-1 0.5) to
881 of 938 (10%, lag-1 0.9).

## Decision

No floor. A point outlier is one sample, and one sample one bucket off
carries no evidence: it is what a value near an edge does. A step compares
robust lines through 20 samples on each side, which leave a lone sample
out. That does not make it a test of most samples moving: a robust line
follows the bucket that holds the majority, so a smaller shift in the
majority moves it by a whole bucket (35% of the 20 samples on cachecannon
`scheduler_runqueue_latency` p99 at 122). The floor is still not the remedy:
on cachecannon it would hide steps that separate the samples before and
after clearly, and on the synthetic series every reported sustained step of
1 to 2 widths.

The price is plain: some reported steps on a coarse quantile are
correlated noise. On the synthetic series of powers 2 and 3 with noise of at
most 3%, a floor would have removed every such TrendChange, together with
the real steps of 1 to 2 widths. Without a floor these reports stay.

Pinned by `a_sustained_one_bucket_step_on_a_histogram_quantile_is_a_trend_change`,
which fails with a 3-width floor in the TrendChange loop of
`identify_anomalies` and with one right after the CUSUM call.

## Reopen if

- A recording shows a TrendChange of under 3 widths on a quantile that
  hops between adjacent buckets with no sustained change in which bucket it
  is mostly in. Equal 20-sample medians alone do not show that: cachecannon
  `syscall_latency` p50 has them at sample 149, but it is at 24575 for
  samples 120 to 149, at 26623 for 9 of the 10 from 150 to 159, where the
  syscall rate drops, and at 22527 for 18 of the 19 from 161 to 179.
- The trend noise scale changes so that a quantized series' noise is no
  longer measured from its own differences.
