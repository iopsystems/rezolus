---
name: rezolus-mcp
description: Investigate a Rezolus performance recording (.dendro) through the rezolus MCP server. Discovery before query, verdicts and marks written back, links to the viewer.
---

# Investigating a Rezolus recording

The `rezolus` MCP server opens a recording file and answers about it.
Every tool that reads a recording takes `parquet_file`, the path to a
`.dendro` archive (the name is historical), which can hold several
recordings. A `.rez` or `.parquet` from an earlier release is refused with
the command that converts it, `rezolus recording upgrade FILE`; run it, or
ask the person to, and use the `.dendro` it writes. `viewer_link` reads no recording and takes no path. Ask the person for
the file if you were not given one; `rezolus record -o out.dendro` writes one.

## Workflow

1. **`describe_recording`** first. It says what the file holds: source,
   agent version, time range, duration, the block devices the agent
   recorded (model, serial, firmware, namespace, capacity, LBA size,
   partitions, mounts), and, for a multi-recording archive,
   the list of recordings with the `recording` selector that picks each.
   A Known Errata section lists metrics that the recording's agent version
   recorded wrongly or without what is needed to read them; do not draw
   conclusions from those metrics without accounting for the erratum.
   A Sampler Health section, when the recording has one, lists the samplers
   that were failed, degraded, PMU-limited, PMU-starved or unsupported when
   the recorder connected: the values of such a sampler may be unmeasured or
   stale, so do not read its zeros as idle or its flat lines as steady.
   Disabled samplers are listed apart; that is configuration, not a fault.
   No section means the recording does not say, not that every sampler was
   healthy. An archive listed for
   selection shows none; describe each recording with a selector.
   `describe_metrics` puts a `Sampler health` line under each metric of such
   a sampler.
   A Clock section, when present, says a recording's row timestamps and
   its host's wall clock disagree by the offset it gives (wall clock minus
   row timestamp): the clock was stepped, the host was suspended, or, on
   macOS, the two clocks drifted apart. `clock_sync` reads synchronized
   after a step and cannot show it. Before lining that recording up with
   another host's by time, correct it as the section says: after a step
   that corrected a clock wrong when the producer started, add the offset
   after the step to every row of that producer process, also rows before
   the step; after a suspend, or for drift, add to each row the offset
   observed nearest to it. For a Prometheus scrape the recorder stamps the
   rows, so the offset is the recorder host's. No section means none of the
   offsets it read reached 100 ms, or the recording has none (one upgraded
   from parquet or a v2 `.rez`).
2. **`describe_metrics`** before any query. Metric names, types and labels
   come from the recording, not from memory. A counter is queried with
   `irate(name[1m])` (the per-step rate; `rate(name[5m])` is the average
   over five minutes), a gauge directly, a histogram with
   `histogram_quantile(0.99, name)`.
3. **`extract_features`** for the overview: per-metric stats, noise class,
   anomalies, regime shifts, uncertainty, correlations, resource rankings.
   Read it before forming hypotheses; it needs at least 10 s of data.
4. **`query`**, **`detect_anomalies`**, **`analyze_correlation`** to test
   specific hypotheses. `detect_anomalies` and a check need ONE series:
   aggregate with `sum()` / `avg()` or add label matchers. A `query` is
   evaluated at one point per second of the recording by default. A matrix
   series with at most `points` points (default 200) is returned as
   `values`. A longer one is returned as at most `points` `buckets`, each
   `{t, min, lo, median, hi, max}` over the points in it (`lo` and `hi` are
   the `band` quantiles, default `[0.25, 0.75]`), with `decimated: true`,
   `bucket_width` in seconds and `raw_points`, the series' point count.
   Each bucket is `bucket_width` long and starts at a multiple of
   `bucket_width` from the Unix epoch. `t` is that start (a bucket of one
   point has that point's time). A point less than 1e-4 bucket widths before
   a boundary is counted in the bucket after it.
   Non-finite points are left out of the buckets and counted in
   `nonfinite_points`. To get every point, pass `points` at least
   `raw_points`; it has no upper limit. Pass `start` and `end` (from
   `describe_recording` or an event's time) to read a window, and
   `summarize: true` to get min, max, mean, p50, p90 and p99 per series
   over all its points instead. `above` restricts that summary to the
   points over a threshold, which leaves out startup, teardown and idle
   seconds. `irate()` is the rate over one `step`, so a coarser step also
   smooths the series and lowers its peaks.
5. Write back what you found (below), and hand the person a link.

Rules that hold on every recording:

- A missing metric is not zero. A sampler that was off or a kernel without
  the hook leaves the metric absent; say so rather than reading it as idle.
- `rate()`, `irate()` and `increase()` values, and `bool` comparisons of
  them, carry an uncertainty band `[lo, hi]` from the acquisition window.
  In a `query` series returned as `values` it is the `bands` (and
  `intervals`) list aligned with `values`. In a series returned as
  `buckets` it is each bucket's `unc_lo` and `unc_hi`: the median of the
  bucket's points' band lows and the median of their highs, not the widest
  band in the bucket. A difference inside the band is not a difference. A
  recording with no acquisition windows has no band, which says nothing
  about its precision. A parquet file upgraded to a `.dendro` has a band
  when it has a `duration` column (the window is `[timestamp, timestamp +
  duration]`), and none otherwise. In one upgraded from a combined 5.x
  parquet file (5.x `parquet combine`, or 5.x `record` with several
  endpoints and parquet output) the band is not a bound: 5.x rounded every
  row's timestamp in such a file to the interval, and kept one input's
  `duration` for every host, so rates there are off by the difference
  between the real and the stored spacing (up to 8.8% seen). A `.rez` that
  5.x `record` wrote was not rounded; one that 5.x `recording combine` made
  from combined parquet files was.
- A per-CPU query must group by every label that tells hosts apart, or it
  adds the same CPU id of different machines: `sum by (id, host)
  (irate(cpu_usage[1m])) / 1e9`, or `sum by (id, node) (...)`. This holds in
  a single recording too. `recording upgrade` gives each input of a combined
  parquet file its own recording, with `node` as a recording label, but one
  recording still holds several hosts, with `node` as a series label, when
  it is an arm of an A/B tarball that was itself a combined file, when it
  comes from a `.rez` that 5.x `recording combine` made from combined parquet
  files, or when it was converted by a 6.0 pre-release older than
  6.0.0-alpha.108, which added that split. A per-CPU rate over one interval
  can read a tick or a few above 1.0 (ticks are sometimes counted an interval
  or more late, and an earlier interval, usually the one before, reads low by
  as much); average over more intervals, and do not report it as more than one
  core of work.
- Correlation does not establish causation. Report it as co-movement.
- On a multi-recording archive of one run, the tools read every recording
  together unless a `recording` selector (e.g. `{"alias": "redis"}`) names
  one: each series carries its recording's labels, so `sum by (host)`
  answers per host and `{host="web-01"}` selects one. `extract_features`
  needs a selector, and so does every tool on a comparison (recordings
  carrying `arm`). Matching none or several is an
  error that lists the candidates; it never guesses. `run_checks` without
  a selector evaluates every recording and gives each its own verdicts.

## Writing back

- **`add_event`** marks an instant or a range (`duration`) in the
  recording; the viewer draws it on the timeline. Give a `kind`
  (`finding`, `spike`, `incident`, `deploy`), a one-line `description`,
  and put the evidence (the query, the numbers) in `details`. `source`
  defaults to `mcp`, so your marks can be filtered or removed as a group.
  `timestamp` is RFC 3339 or Unix seconds as a JSON number (never a
  digit-only string). The reply carries the event id; adding an event
  with an `id` already present changes nothing, so retrying is safe (a
  `kind=check` event is the exception: it replaces a stored check event
  with the same id).
- **`run_checks`** evaluates the recording's KPI checks (or a
  ServiceExtension object you pass as `queries`) and returns each verdict
  with its violation windows; `annotate: true` writes them as events.
- **`viewer_link`** builds a link into a running `rezolus view`: a
  `section` (`cpu`, `memory`, ..., or `service/<name>`), optional
  `chart_id`, `from`/`to`, and the rest of the view state. With
  `viewer_url` (or a server started with `--viewer-url`) it is a full URL;
  otherwise append the returned query and fragment to the viewer's
  address.
- **`remove_events`** exists only when the server was started with
  `--allow-mutating`. It removes by `ids`, `kind` and/or `source`; an empty
  filter is refused.

## Reporting

Lead with the finding and the instant it happened, then the evidence
(metric, query, values with their bands), then what you wrote back (event
ids) and the link. State what could not be measured.
