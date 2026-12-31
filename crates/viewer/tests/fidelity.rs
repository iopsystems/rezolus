//! `dashboard::fidelity` over archives written here: each rule
//! (`COARSE_FACTOR`, `GAP_FACTOR` and the plotted-step bound on a gap that
//! degrades, `JITTER_QUANTILE` with `JITTER_FRACTION`, too few samples in
//! view, the coarsest selector of several, the engine's cross-cadence
//! points) has a case on each side of its threshold, so a changed rule fails
//! a test.

use std::path::Path;

use dashboard::fidelity::{Degraded, Fidelity, Statistic, Verdict, fidelity};
use metriken_query::{MetricsSource, QueryOptions, QueryResult, RateMode};
use rez::fixtures::{
    ANCHOR, Finish, Source, counter, gauge, snap, snap_gauge_histogram, snap_histogram,
    write_dendro,
};
use rez::reader::RezReader;

const SEC: u64 = 1_000_000_000;

/// The anchor in seconds, the range queries start from.
fn t0() -> f64 {
    ANCHOR as f64 / 1e9
}

/// A recording of gauge `name` (sampler `name`) read at `offsets` (ns from
/// the anchor), and of counter `<name>_total` beside it.
fn at(dir: &Path, name: &str, offsets: &[u64]) -> RezReader {
    let rows = offsets
        .iter()
        .enumerate()
        .map(|(i, o)| {
            let ts = ANCHOR + o;
            let c = counter(&format!("{name}_total"), name, i as u64 * 10, None);
            (
                snap(ts, vec![c], vec![gauge(name, name, i as i64, None)]),
                ts,
            )
        })
        .collect();
    open(dir, name, vec![Source::rezolus(rows)])
}

fn open(dir: &Path, name: &str, sources: Vec<Source>) -> RezReader {
    let path = dir.join(format!("{name}.dendro"));
    write_dendro(&path, &sources, None, Finish::Finalized);
    let mut recs =
        RezReader::open_recordings(&path, metriken_storage::BufferPool::new(8 << 20)).unwrap();
    recs.remove(0).1
}

/// Every `every_ns` for `span_s` seconds, from the anchor.
fn every(every_ns: u64, span_s: u64) -> Vec<u64> {
    (0..=span_s * SEC / every_ns)
        .map(|i| i * every_ns)
        .collect()
}

/// Every second for `span_s` seconds, less the seconds in `hole`.
fn holed(span_s: u64, hole: std::ops::RangeInclusive<u64>) -> Vec<u64> {
    (0..=span_s)
        .filter(|s| !hole.contains(s))
        .map(|s| s * SEC)
        .collect()
}

fn fid(r: &RezReader, q: &str, start: f64, end: f64, step: f64, points: Option<usize>) -> Fidelity {
    fidelity(
        r,
        q,
        t0() + start,
        t0() + end,
        step,
        dashboard::fidelity::display(points, t0() + start, t0() + end, None, None),
        &QueryOptions::default(),
    )
    .unwrap()
}

/// The degraded reasons, then `unknown` when the verdict is unknown: empty
/// only for a faithful chart.
fn reasons(f: &Fidelity) -> Vec<&'static str> {
    assert_eq!(
        f.verdict == Verdict::Degraded,
        !f.degraded.is_empty(),
        "{f:?}"
    );
    let mut out: Vec<&'static str> = f
        .degraded
        .iter()
        .map(|d| match d {
            Degraded::Coarse { .. } => "coarse",
            Degraded::FewSamples { .. } => "few_samples",
            Degraded::Gaps { .. } => "gaps",
            Degraded::Jitter { .. } => "jitter",
            Degraded::MissingBefore { .. } => "missing_before",
            Degraded::MissingAfter { .. } => "missing_after",
        })
        .collect();
    if f.verdict == Verdict::Unknown {
        out.push("unknown");
    }
    if out.is_empty() {
        assert_eq!(f.verdict, Verdict::Faithful);
    }
    out
}

fn close(a: f64, b: f64) -> bool {
    (a - b).abs() < 1e-6
}

const NONE: Vec<&str> = Vec::new();

#[test]
fn a_one_second_series_at_one_second_is_faithful() {
    let dir = tempfile::tempdir().unwrap();
    let r = at(dir.path(), "fast", &every(SEC, 300));
    for q in ["fast", "irate(fast_total[5m])"] {
        let f = fid(&r, q, 0.0, 300.0, 1.0, None);
        assert_eq!(reasons(&f), NONE, "{q}");
        let m = &f.metrics[0];
        assert!(m.measured, "{q}");
        assert!(close(m.median_interval.unwrap(), 1.0), "{q}: {m:?}");
        assert!(close(m.jitter.unwrap(), 0.0), "{q}");
        assert!(m.gaps.is_empty());
        assert!(close(f.samples_per_point.unwrap(), 1.0));
        assert_eq!(f.statistic, Statistic::Point);
        assert_eq!(f.evaluated_at, None);
    }
    // The gauge is read at 301 instants; the counter's first sample has no
    // sample before it for `rate`, so 300.
    assert_eq!(
        fid(&r, "fast", 0.0, 300.0, 1.0, None).metrics[0].samples,
        301
    );
    assert_eq!(
        fid(&r, "irate(fast_total[5m])", 0.0, 300.0, 1.0, None).metrics[0].samples,
        300
    );
}

#[test]
fn a_sixty_second_series_at_one_second_is_coarse() {
    let dir = tempfile::tempdir().unwrap();
    let r = at(dir.path(), "slow", &every(60 * SEC, 600));
    let f = fid(&r, "irate(slow_total[5m])", 0.0, 600.0, 1.0, None);
    assert_eq!(reasons(&f), vec!["coarse"]);
    assert_eq!(f.coarsest.as_deref(), Some("slow_total"));
    assert!(close(f.metrics[0].median_interval.unwrap(), 60.0));
    assert!(close(f.samples_per_point.unwrap(), 1.0 / 60.0));
    // At a 60 s step it is faithful.
    let f = fid(&r, "irate(slow_total[5m])", 0.0, 600.0, 60.0, None);
    assert_eq!(reasons(&f), NONE);
    // Displayed with a 75-point budget, a point is the median of a 10 s
    // bucket's grid points, which is still coarser than a minute.
    let f = fid(&r, "slow", 0.0, 600.0, 1.0, Some(75));
    assert_eq!(f.statistic, Statistic::Median);
    assert!(close(f.plotted_step, 10.0));
    assert!(close(f.evaluations_per_point, 10.0));
    assert_eq!(reasons(&f), vec!["coarse"]);
}

#[test]
fn coarse_starts_at_twice_the_plotted_step() {
    let dir = tempfile::tempdir().unwrap();
    let two = at(dir.path(), "two", &every(2 * SEC, 120));
    assert_eq!(
        reasons(&fid(&two, "two", 0.0, 120.0, 1.0, None)),
        vec!["coarse"]
    );
    let under = at(dir.path(), "under", &every(1_900_000_000, 120));
    assert_eq!(reasons(&fid(&under, "under", 0.0, 120.0, 1.0, None)), NONE);
}

#[test]
fn a_missing_run_of_samples_is_a_gap() {
    let dir = tempfile::tempdir().unwrap();
    let r = at(dir.path(), "holed", &holed(300, 100..=104));
    let f = fid(&r, "holed", 0.0, 300.0, 1.0, None);
    assert_eq!(reasons(&f), vec!["gaps"]);
    let gaps = &f.metrics[0].gaps;
    assert_eq!(gaps.len(), 1);
    assert!(close(gaps[0].start - t0(), 99.0));
    assert!(close(gaps[0].end - t0(), 105.0));
    assert!(close(gaps[0].interval, 6.0));
    // Out of view, the gap is not reported.
    assert_eq!(reasons(&fid(&r, "holed", 150.0, 300.0, 1.0, None)), NONE);
}

#[test]
fn a_counters_gap_ends_at_the_first_sample_after_it() {
    // A raw `irate` gives no point for a pair more than four intervals
    // apart, so the first sample after a longer hole would be missed and
    // the gap end a second late (111 for 110).
    let dir = tempfile::tempdir().unwrap();
    let r = at(dir.path(), "c", &holed(300, 100..=109));
    let f = fid(&r, "irate(c_total[5m])", 0.0, 300.0, 1.0, None);
    let gaps = &f.metrics[0].gaps;
    assert_eq!(gaps.len(), 1, "{gaps:?}");
    assert!(close(gaps[0].start - t0(), 99.0));
    assert!(close(gaps[0].end - t0(), 110.0), "{gaps:?}");
    // The gauge beside it agrees.
    let g = &fid(&r, "c", 0.0, 300.0, 1.0, None).metrics[0].gaps;
    assert_eq!(g, gaps);
}

#[test]
fn a_gap_degrades_only_when_the_chart_can_show_it() {
    // One missed second is listed as a gap whatever the step; it degrades
    // a chart at a 1 s step and not one drawing 10 s buckets.
    let dir = tempfile::tempdir().unwrap();
    let r = at(dir.path(), "missed", &holed(1000, 500..=500));
    let f = fid(&r, "missed", 0.0, 1000.0, 1.0, None);
    assert_eq!(reasons(&f), vec!["gaps"]);
    let f = fid(&r, "missed", 0.0, 1000.0, 1.0, Some(100));
    assert!(close(f.plotted_step, 10.0));
    assert_eq!(f.metrics[0].gaps.len(), 1);
    assert_eq!(reasons(&f), NONE);
    // A 20 s hole degrades it: longer than 1.5 buckets.
    let r = at(dir.path(), "hole", &holed(1000, 500..=519));
    let f = fid(&r, "hole", 0.0, 1000.0, 1.0, Some(100));
    assert_eq!(reasons(&f), vec!["gaps"]);
    // A 14 s one does not: 15 s is not over 1.5 buckets.
    let r = at(dir.path(), "short", &holed(1000, 500..=513));
    let f = fid(&r, "short", 0.0, 1000.0, 1.0, Some(100));
    assert_eq!(reasons(&f), NONE);
}

#[test]
fn a_gap_is_longer_than_one_and_a_half_median_intervals() {
    let dir = tempfile::tempdir().unwrap();
    // One interval of 1.6 s then 0.4 s: a gap (and not jitter: two
    // intervals of 120 are off by more than half).
    let mut late: Vec<u64> = every(SEC, 120);
    late[60] += 600_000_000;
    let r = at(dir.path(), "late", &late);
    assert_eq!(
        reasons(&fid(&r, "late", 0.0, 120.0, 1.0, None)),
        vec!["gaps"]
    );
    // 1.4 s then 0.6 s: neither.
    let mut less: Vec<u64> = every(SEC, 120);
    less[60] += 400_000_000;
    let r = at(dir.path(), "less", &less);
    assert_eq!(reasons(&fid(&r, "less", 0.0, 120.0, 1.0, None)), NONE);
}

#[test]
fn a_hole_across_an_edge_of_the_view_is_seen_and_clipped() {
    let dir = tempfile::tempdir().unwrap();
    let r = at(dir.path(), "edge", &holed(300, 100..=109));
    for q in ["edge", "irate(edge_total[5m])"] {
        // Across the start: from 99 to 110, clipped at 105.
        let f = fid(&r, q, 105.0, 200.0, 1.0, None);
        assert_eq!(reasons(&f), vec!["gaps"], "{q}");
        let g = f.metrics[0].gaps[0];
        assert!(close(g.start - t0(), 105.0), "{q}: {g:?}");
        assert!(close(g.end - t0(), 110.0), "{q}: {g:?}");
        assert!(close(g.interval, 11.0), "{q}: {g:?}");
        // Across the end: clipped at 105.
        let f = fid(&r, q, 0.0, 105.0, 1.0, None);
        assert_eq!(reasons(&f), vec!["gaps"], "{q}");
        let g = f.metrics[0].gaps[0];
        assert!(close(g.start - t0(), 99.0), "{q}: {g:?}");
        assert!(close(g.end - t0(), 105.0), "{q}: {g:?}");
        // Inside the hole, no sample in view: one gap over the whole view,
        // and too few samples.
        let f = fid(&r, q, 102.0, 107.0, 1.0, None);
        assert_eq!(reasons(&f), vec!["few_samples", "gaps"], "{q}");
    }
}

#[test]
fn a_slow_series_zoomed_in_is_not_faithful() {
    let dir = tempfile::tempdir().unwrap();
    let r = at(dir.path(), "zoom", &every(60 * SEC, 1200));
    // No sample in view (65 to 115): the median comes from around it.
    let f = fid(&r, "zoom", 65.0, 115.0, 1.0, None);
    let m = &f.metrics[0];
    assert_eq!(m.samples, 0);
    assert!(close(m.median_interval.unwrap(), 60.0), "{m:?}");
    assert_eq!(
        f.degraded[1],
        Degraded::FewSamples {
            selector: "zoom".into(),
            kind: "gauge",
            samples: 0,
        }
    );
    assert_eq!(reasons(&f), vec!["coarse", "few_samples"]);
    // One sample in view (at 120).
    let f = fid(&r, "irate(zoom_total[5m])", 100.0, 150.0, 1.0, None);
    assert_eq!(f.metrics[0].samples, 1);
    assert_eq!(reasons(&f), vec!["coarse", "few_samples"]);
    // Two samples in view, at a step coarse enough: faithful.
    let f = fid(&r, "zoom", 100.0, 200.0, 31.0, None);
    assert_eq!(f.metrics[0].samples, 2);
    assert_eq!(reasons(&f), NONE);
}

#[test]
fn a_series_slower_than_the_first_margin_is_read_again_wider() {
    let dir = tempfile::tempdir().unwrap();
    // Every ten minutes: the first read (two minutes each side of a view
    // of 100 s) finds no sample, the second (an hour each side) does.
    let r = at(dir.path(), "rare", &every(600 * SEC, 7200));
    let f = fid(&r, "rare", 1000.0, 1100.0, 1.0, None);
    let m = &f.metrics[0];
    assert!(close(m.median_interval.unwrap(), 600.0), "{m:?}");
    assert_eq!(reasons(&f), vec!["coarse", "few_samples"]);
    // Beyond the second margin there is nothing to measure: every three
    // hours, seen from the middle of a gap. Nothing is degraded, and the
    // chart is not faithful either: its fidelity is unknown.
    let r = at(dir.path(), "rarer", &every(10800 * SEC, 21600));
    let f = fid(&r, "rarer", 4000.0, 5000.0, 1.0, None);
    assert_eq!(f.metrics[0].median_interval, None);
    assert_eq!(f.metrics[0].samples, 0);
    assert_eq!(reasons(&f), vec!["unknown"]);
    assert_eq!(f.unknown, vec!["rarer".to_string()]);
}

/// Samples every second, with an extra sample 0.3 s into every `nth`
/// second: those split one interval into 0.3 s and 0.7 s, off the median
/// (1 s) by 0.7 s and 0.3 s, and none is a gap.
fn split_every(nth: u64, span_s: u64) -> Vec<u64> {
    let mut out = Vec::new();
    for s in 0..=span_s {
        out.push(s * SEC);
        if s % nth == nth - 1 && s < span_s {
            out.push(s * SEC + 300_000_000);
        }
    }
    out
}

#[test]
fn irregular_intervals_are_jitter() {
    let dir = tempfile::tempdir().unwrap();
    // One interval in eleven is off by 0.7 s: more than 5%.
    let r = at(dir.path(), "jittery", &split_every(10, 300));
    let f = fid(&r, "jittery", 0.0, 300.0, 1.0, None);
    assert_eq!(reasons(&f), vec!["jitter"]);
    let m = &f.metrics[0];
    assert!(close(m.median_interval.unwrap(), 1.0));
    assert!(close(m.jitter.unwrap(), 0.7), "{m:?}");
    assert!(m.gaps.is_empty());
}

#[test]
fn jitter_is_the_ninety_fifth_percentile() {
    let dir = tempfile::tempdir().unwrap();
    // One interval in 41 is off by 0.7 s: under 5%, so the 95th
    // percentile is a deviation of 0, under half the median.
    let r = at(dir.path(), "steady", &split_every(40, 400));
    let f = fid(&r, "steady", 0.0, 400.0, 1.0, None);
    assert_eq!(reasons(&f), NONE);
    assert!(
        close(f.metrics[0].jitter.unwrap(), 0.0),
        "{:?}",
        f.metrics[0]
    );
}

/// A 1 s gauge `fast_g` (sampler `fast`) and a 60 s gauge `slow_g` (sampler
/// `slow`) over ten minutes.
fn two_samplers(dir: &Path) -> RezReader {
    let rows = every(SEC, 600)
        .into_iter()
        .map(|o| {
            let ts = ANCHOR + o;
            let mut g = vec![gauge("fast_g", "fast", 1, None)];
            if o % (60 * SEC) == 0 {
                g.push(gauge("slow_g", "slow", 2, None));
            }
            (snap(ts, vec![], g), ts)
        })
        .collect();
    open(dir, "two", vec![Source::rezolus(rows)])
}

/// The distinct timestamps of the points the engine returns.
fn points_of(r: &RezReader, q: &str, step: f64) -> Vec<f64> {
    points_with(r, q, step, &QueryOptions::default())
}

/// The same in raw mode.
fn raw_points_of(r: &RezReader, q: &str, step: f64) -> Vec<f64> {
    points_with(r, q, step, &QueryOptions::with_rate_mode(RateMode::Raw))
}

fn points_with(r: &RezReader, q: &str, step: f64, opts: &QueryOptions) -> Vec<f64> {
    let QueryResult::Matrix { result, .. } = r
        .query_range_opts(q, t0(), t0() + 600.0, step, opts)
        .unwrap()
    else {
        panic!("a matrix");
    };
    let mut t: Vec<f64> = result
        .iter()
        .flat_map(|s| s.values.iter().map(|(t, _)| *t))
        .collect();
    t.sort_by(f64::total_cmp);
    t.dedup();
    t
}

#[test]
fn two_samplers_are_evaluated_at_the_slow_ones_rows() {
    let dir = tempfile::tempdir().unwrap();
    let r = two_samplers(dir.path());
    let names =
        |f: &Fidelity| -> Vec<String> { f.metrics.iter().map(|m| m.metric.clone()).collect() };

    // The engine puts the points of `fast_g / slow_g` at a 1 s step on the
    // slow sampler's rows, a minute apart...
    let points = points_of(&r, "fast_g / slow_g", 1.0);
    assert_eq!(points.len(), 11, "{points:?}");
    let f = fid(&r, "fast_g / slow_g", 0.0, 600.0, 1.0, None);
    assert_eq!(names(&f), ["slow_g", "fast_g"]);
    assert_eq!(f.coarsest.as_deref(), Some("slow_g"));
    assert_eq!(f.evaluated_at.as_deref(), Some("slow_g"));
    // ...so a point is one reading of each, not a point between readings.
    assert!(close(f.plotted_step, 60.0), "{f:?}");
    assert!(close(f.samples_per_point.unwrap(), 1.0));
    assert_eq!(reasons(&f), NONE);

    // At a 60 s step the grid is kept, and is no finer than the slow one.
    let points = points_of(&r, "fast_g / slow_g", 60.0);
    assert_eq!(points.len(), 10, "{points:?}");
    assert!(points.iter().all(|t| close(t % 60.0, 0.0)), "{points:?}");
    let f = fid(&r, "fast_g / slow_g", 0.0, 600.0, 60.0, None);
    assert_eq!(f.evaluated_at, None);
    assert_eq!(reasons(&f), NONE);

    // In raw mode nothing is moved: the engine puts a point at every
    // sample of either, a second apart whatever the step, and each holds
    // the slow one's last reading. So the slow one is coarse.
    let raw = QueryOptions::with_rate_mode(RateMode::Raw);
    for step in [1.0, 10.0] {
        let points = raw_points_of(&r, "fast_g / slow_g", step);
        assert_eq!(points.len(), 601, "{step}");
        let f = fidelity(&r, "fast_g / slow_g", t0(), t0() + 600.0, step, None, &raw).unwrap();
        assert_eq!(f.evaluated_at, None);
        assert!(close(f.plotted_step, 1.0), "{f:?}");
        assert_eq!(
            f.degraded,
            vec![Degraded::Coarse {
                selector: "slow_g".into(),
                median_interval: 60.0,
                plotted_step: 1.0,
            }]
        );
    }
    // The slow one alone in raw mode is drawn once per sample: a point is
    // one reading, not coarse.
    assert_eq!(raw_points_of(&r, "slow_g", 1.0).len(), 11);
    let f = fidelity(&r, "slow_g", t0(), t0() + 600.0, 1.0, None, &raw).unwrap();
    assert!(close(f.plotted_step, 60.0), "{f:?}");
    assert!(close(f.samples_per_point.unwrap(), 1.0));
    assert_eq!(reasons(&f), NONE);

    // A query of one sampler stays on the grid, and the slow one alone is
    // coarse.
    assert_eq!(points_of(&r, "slow_g", 1.0).len(), 601);
    let f = fid(&r, "slow_g", 0.0, 600.0, 1.0, None);
    assert_eq!(f.evaluated_at, None);
    assert_eq!(reasons(&f), vec!["coarse"]);
}

#[test]
fn an_idle_histogram_is_read_at_every_row() {
    // The same histogram at every row: no row holds new observations, so
    // `histogram_count` would give no point at all.
    let dir = tempfile::tempdir().unwrap();
    let rows = every(SEC, 300)
        .into_iter()
        .map(|o| (snap_histogram(ANCHOR + o, "lat", "lat", 5), ANCHOR + o))
        .collect();
    let r = open(dir.path(), "idle", vec![Source::rezolus(rows)]);
    let f = fid(&r, "histogram_quantile(0.5, lat)", 0.0, 300.0, 1.0, None);
    let m = &f.metrics[0];
    assert_eq!(m.kind, "histogram");
    assert!(close(m.median_interval.unwrap(), 1.0), "{m:?}");
    // The first two rows of the recording give no point.
    assert_eq!(m.samples, 299);
    assert_eq!(reasons(&f), NONE);
}

#[test]
fn histograms_are_measured_and_gauge_histograms_are_not() {
    let dir = tempfile::tempdir().unwrap();
    let rows = every(10 * SEC, 300)
        .into_iter()
        .enumerate()
        .map(|(i, o)| {
            (
                snap_histogram(ANCHOR + o, "lat", "lat", i as u64 + 1),
                ANCHOR + o,
            )
        })
        .collect();
    let r = open(dir.path(), "h", vec![Source::rezolus(rows)]);
    let f = fid(&r, "histogram_quantile(0.5, lat)", 0.0, 300.0, 1.0, None);
    assert_eq!(f.metrics[0].kind, "histogram");
    assert!(close(f.metrics[0].median_interval.unwrap(), 10.0));
    // The engine draws a quantile once per row, 10 s apart whatever the
    // step: one sample per point, not coarse.
    let points = any_points(&r, "histogram_quantile(0.5, lat)", 0.0, 300.0, 1.0);
    assert!(close(spacing(&points), 10.0), "{points:?}");
    assert!(close(f.plotted_step, 10.0), "{f:?}");
    assert_eq!(reasons(&f), NONE);
    let f = fid(&r, "histogram_heatmap(lat)", 0.0, 300.0, 1.0, None);
    assert_eq!(f.statistic, Statistic::Heatmap);

    let rows = every(10 * SEC, 300)
        .into_iter()
        .map(|o| {
            (
                snap_gauge_histogram(ANCHOR + o, "occ", "occ", 3),
                ANCHOR + o,
            )
        })
        .collect();
    let r = open(dir.path(), "gh", vec![Source::rezolus(rows)]);
    let f = fid(&r, "histogram_quantile(0.5, occ)", 0.0, 300.0, 1.0, None);
    assert_eq!(f.metrics[0].kind, "gauge_histogram");
    assert!(!f.metrics[0].measured);
    assert_eq!(f.coarsest, None);
    assert!(f.degraded.is_empty());
}

/// Two series of gauge `disk`, `dev="a"` read every second and `dev="b"`
/// every 10 s.
fn two_devices(dir: &Path) -> RezReader {
    let labelled = |name: &str, dev: &str| {
        let mut g = gauge(name, name, 1, None);
        g.metadata.insert("dev".to_string(), dev.to_string());
        g.name = format!("{name}/{dev}");
        g
    };
    let rows = every(SEC, 120)
        .into_iter()
        .map(|o| {
            let ts = ANCHOR + o;
            let mut g = vec![labelled("disk", "a")];
            if o % (10 * SEC) == 0 {
                g.push(labelled("disk", "b"));
            }
            (snap(ts, vec![], g), ts)
        })
        .collect();
    open(dir, "sel", vec![Source::rezolus(rows)])
}

#[test]
fn a_selector_reads_only_its_series() {
    let dir = tempfile::tempdir().unwrap();
    let r = two_devices(dir.path());
    let median = |q: &str| fid(&r, q, 0.0, 120.0, 1.0, None).metrics[0].median_interval;
    assert!(close(median(r#"disk{dev="a"}"#).unwrap(), 1.0));
    assert!(close(median(r#"disk{dev="b"}"#).unwrap(), 10.0));
    assert!(close(
        median(r#"{__name__="disk", dev="b"}"#).unwrap(),
        10.0
    ));
    assert!(close(
        median(r#"sum by (disk) (disk{dev="b"})"#).unwrap(),
        10.0
    ));
}

#[test]
fn two_selectors_of_one_metric_are_measured_apart() {
    let dir = tempfile::tempdir().unwrap();
    let r = two_devices(dir.path());
    let q = r#"disk{dev="a"} / on (disk) disk{dev="b"}"#;
    let f = fid(&r, q, 0.0, 120.0, 1.0, None);
    let sels: Vec<(&str, Option<f64>)> = f
        .metrics
        .iter()
        .map(|m| (m.selector.as_str(), m.median_interval))
        .collect();
    assert_eq!(
        sels,
        [
            (r#"disk{dev="b"}"#, Some(10.0)),
            (r#"disk{dev="a"}"#, Some(1.0))
        ]
    );
    assert_eq!(f.coarsest.as_deref(), Some(r#"disk{dev="b"}"#));
}

/// A histogram `name` read at `offsets` (ns from the anchor), with new
/// observations at every row.
fn hist(dir: &Path, name: &str, offsets: &[u64]) -> RezReader {
    let rows = offsets
        .iter()
        .enumerate()
        .map(|(i, o)| {
            (
                snap_histogram(ANCHOR + o, name, name, i as u64 + 1),
                ANCHOR + o,
            )
        })
        .collect();
    open(dir, name, vec![Source::rezolus(rows)])
}

#[test]
fn fewer_than_two_samples_is_never_faithful() {
    // A 60 s sampler in a recording too short for an interval, seen whole
    // at a 1 s step.
    let dir = tempfile::tempdir().unwrap();
    // A gauge read once (30 s): one sample, no interval.
    let r = at(dir.path(), "g30", &every(60 * SEC, 30));
    let f = fid(&r, "g30", 0.0, 30.0, 1.0, None);
    assert_eq!(
        (f.metrics[0].samples, f.metrics[0].median_interval),
        (1, None)
    );
    assert_eq!(reasons(&f), vec!["few_samples"]);
    assert_eq!(
        f.degraded,
        vec![Degraded::FewSamples {
            selector: "g30".into(),
            kind: "gauge",
            samples: 1,
        }]
    );
    // Its counter: no sample before the only row, so none in view and no
    // interval. Unknown.
    let f = fid(&r, "irate(g30_total[5m])", 0.0, 30.0, 1.0, None);
    assert_eq!(f.metrics[0].samples, 0);
    assert_eq!(reasons(&f), vec!["unknown"]);
    // A counter read twice (100 s): one sample.
    let r = at(dir.path(), "c100", &every(60 * SEC, 100));
    let f = fid(&r, "irate(c100_total[5m])", 0.0, 100.0, 1.0, None);
    assert_eq!(
        (f.metrics[0].samples, f.metrics[0].median_interval),
        (1, None)
    );
    assert_eq!(reasons(&f), vec!["few_samples"]);
    assert_eq!(
        f.degraded,
        vec![Degraded::FewSamples {
            selector: "c100_total".into(),
            kind: "counter",
            samples: 1,
        }]
    );
    // A histogram read twice (100 s): the first two rows give no point.
    let r = hist(dir.path(), "h100", &every(60 * SEC, 100));
    let f = fid(&r, "histogram_quantile(0.5, h100)", 0.0, 100.0, 1.0, None);
    assert_eq!(
        (f.metrics[0].samples, f.metrics[0].median_interval),
        (0, None)
    );
    assert_eq!(reasons(&f), vec!["unknown"]);
    assert_eq!(f.unknown, vec!["h100".to_string()]);
    // Three times (150 s): one sample.
    let r = hist(dir.path(), "h150", &every(60 * SEC, 150));
    let f = fid(&r, "histogram_quantile(0.5, h150)", 0.0, 150.0, 1.0, None);
    assert_eq!(
        (f.metrics[0].samples, f.metrics[0].median_interval),
        (1, None)
    );
    assert_eq!(reasons(&f), vec!["few_samples"]);
    assert_eq!(
        f.degraded,
        vec![Degraded::FewSamples {
            selector: "h150".into(),
            kind: "histogram",
            samples: 1,
        }]
    );
}

#[test]
fn a_name_regex_is_unknown() {
    let dir = tempfile::tempdir().unwrap();
    let r = at(dir.path(), "o", &every(SEC, 600));
    let f = fid(&r, r#"{__name__=~"o|o_total"}"#, 0.0, 600.0, 1.0, None);
    assert_eq!(f.metrics.len(), 1, "{f:?}");
    assert_eq!(f.metrics[0].kind, "pattern");
    assert!(!f.metrics[0].measured);
    assert_eq!(reasons(&f), vec!["unknown"]);
    // A gauge histogram alone, which has no raw form: unknown too.
    let rows = every(SEC, 60)
        .into_iter()
        .map(|o| {
            (
                snap_gauge_histogram(ANCHOR + o, "occ", "occ", 3),
                ANCHOR + o,
            )
        })
        .collect();
    let r = open(dir.path(), "gh", vec![Source::rezolus(rows)]);
    let f = fid(&r, "histogram_quantile(0.5, occ)", 0.0, 60.0, 1.0, None);
    assert_eq!(reasons(&f), vec!["unknown"]);
}

#[test]
fn a_step_or_range_that_is_not_a_number_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let r = at(dir.path(), "s", &every(SEC, 60));
    let opts = QueryOptions::default();
    for (start, end, step) in [
        (0.0, 60.0, 0.0),
        (0.0, 60.0, f64::NAN),
        (0.0, 60.0, -1.0),
        (0.0, 60.0, f64::INFINITY),
        (f64::NAN, 60.0, 1.0),
        (0.0, f64::INFINITY, 1.0),
        (60.0, 0.0, 1.0),
    ] {
        let e = fidelity(&r, "s", t0() + start, t0() + end, step, None, &opts).unwrap_err();
        assert_eq!(dashboard::fidelity::error_type(&e), "bad_data", "{e}");
    }
}

/// A 1 s gauge `fast_g` (sampler `fast`), 100 every seventh second and 1
/// otherwise, and a 60 s gauge `slow_g` (sampler `slow`), over ten minutes.
fn two_samplers_with_peaks(dir: &Path) -> RezReader {
    let rows = every(SEC, 600)
        .into_iter()
        .map(|o| {
            let ts = ANCHOR + o;
            let s = o / SEC;
            let v = if s.is_multiple_of(7) { 100 } else { 1 };
            let mut g = vec![gauge("fast_g", "fast", v, None)];
            if s.is_multiple_of(60) {
                g.push(gauge("slow_g", "slow", 2, None));
            }
            (snap(ts, vec![], g), ts)
        })
        .collect();
    open(dir, "peaks", vec![Source::rezolus(rows)])
}

#[test]
fn a_filtered_cross_cadence_query_is_drawn_at_the_slow_interval() {
    let dir = tempfile::tempdir().unwrap();
    let r = two_samplers_with_peaks(dir.path());
    // The engine evaluates at the slow rows and the filter keeps two of
    // them, seven minutes apart: the evaluations are still a minute apart.
    let q = "(fast_g > 50) or (slow_g > 50)";
    assert_eq!(points_of(&r, q, 1.0), vec![t0(), t0() + 420.0]);
    let f = fid(&r, q, 0.0, 600.0, 1.0, None);
    assert_eq!(f.evaluated_at.as_deref(), Some("slow_g"));
    assert!(close(f.plotted_step, 60.0), "{f:?}");
    assert_eq!(reasons(&f), NONE);

    // A view between two slow rows has no point at all; the engine's rule
    // on the measured intervals says it is evaluated at the slow rows.
    let f = fid(&r, "fast_g / slow_g", 65.0, 115.0, 1.0, None);
    assert_eq!(f.evaluated_at.as_deref(), Some("slow_g"));
    assert!(close(f.plotted_step, 60.0), "{f:?}");
    assert_eq!(reasons(&f), vec!["few_samples"]);
    // So does a filter that keeps nothing.
    let f = fid(&r, "fast_g / slow_g > 1e9", 0.0, 600.0, 1.0, None);
    assert_eq!(f.evaluated_at.as_deref(), Some("slow_g"));
    assert!(close(f.plotted_step, 60.0), "{f:?}");
    assert_eq!(reasons(&f), NONE);
}

#[test]
fn a_filtered_grid_query_stays_on_the_grid() {
    // Samplers 1.8x apart (5 s and 9 s): the engine keeps the grid. A
    // filter thins the points to runs seconds apart, which are not at the
    // slow rows, so they are not read as moved.
    let dir = tempfile::tempdir().unwrap();
    let rows = (0..=1200u64)
        .map(|h| {
            let ts = ANCHOR + h * SEC / 2;
            let mut g = vec![];
            if h % 10 == 0 {
                g.push(gauge("a_g", "a", if h % 70 == 0 { 100 } else { 1 }, None));
            }
            if h % 18 == 0 {
                g.push(gauge("b_g", "b", 2, None));
            }
            (snap(ts, vec![], g), ts)
        })
        .collect();
    let r = open(dir.path(), "r18", vec![Source::rezolus(rows)]);
    let q = "(a_g > 50) / b_g";
    let points = points_of(&r, q, 1.0);
    assert!(points.iter().all(|t| close(t.fract(), t0().fract())));
    let f = fid(&r, q, 0.0, 600.0, 1.0, None);
    assert_eq!(f.evaluated_at, None, "{f:?}");
    assert!(close(f.plotted_step, 1.0));
}

/// Three 1 s gauges over ten minutes: `whole_g` throughout, `late_g` from
/// `late` seconds on, `early_g` until `early` seconds; and counters and
/// histograms beside the late and early ones.
fn partial(dir: &Path, late: u64, early: u64) -> RezReader {
    let rows = (0..=600u64)
        .map(|s| {
            let ts = ANCHOR + s * SEC;
            let mut g = vec![gauge("whole_g", "whole", 1, None)];
            let mut c = vec![];
            if s >= late {
                g.push(gauge("late_g", "late", 1, None));
                c.push(counter("late_c", "late", s * 10, None));
            }
            if s <= early {
                g.push(gauge("early_g", "early", 1, None));
                c.push(counter("early_c", "early", s * 10, None));
            }
            let mut snapshot = snap(ts, c, g);
            if s >= late {
                snapshot = rez::fixtures::with_histogram(snapshot, "late_h", "late", 1000, s + 1);
            }
            if s <= early {
                snapshot = rez::fixtures::with_histogram(snapshot, "early_h", "early", 1000, s + 1);
            }
            (snapshot, ts)
        })
        .collect();
    open(
        dir,
        &format!("partial{late}_{early}"),
        vec![Source::rezolus(rows)],
    )
}

#[test]
fn a_series_that_starts_late_or_stops_early_is_not_faithful() {
    let dir = tempfile::tempdir().unwrap();
    let r = partial(dir.path(), 182, 30);
    // Throughout: faithful.
    assert_eq!(reasons(&fid(&r, "whole_g", 0.0, 600.0, 1.0, None)), NONE);
    // From 182 s of the recording: nothing before it.
    // The first sample is named for every kind, though a counter's read has
    // no point at its first row and a histogram's none at its first two;
    // the last sample is each kind's last row.
    for (q, kind, sel) in [
        ("late_g", "gauge", "late_g"),
        ("irate(late_c[1m])", "counter", "late_c"),
        ("histogram_quantile(0.5, late_h)", "histogram", "late_h"),
    ] {
        let f = fid(&r, q, 0.0, 323.0, 1.0, None);
        assert_eq!(reasons(&f), vec!["missing_before"], "{q} {f:?}");
        let g = f.metrics[0].missing_before.unwrap();
        assert_eq!((g.start, g.end), (t0(), t0() + 182.0), "{q} {g:?}");
        assert!(close(g.interval, 182.0), "{q} {g:?}");
        assert!(!g.cut);
        assert!(f.metrics[0].gaps.is_empty());
        assert_eq!(
            f.degraded,
            vec![Degraded::MissingBefore {
                selector: sel.into(),
                kind,
                first: t0() + 182.0,
                from: None,
            }],
            "{q}"
        );
    }
    // Until 30 s: nothing after it.
    for (q, kind, sel) in [
        ("early_g", "gauge", "early_g"),
        ("irate(early_c[1m])", "counter", "early_c"),
        ("histogram_quantile(0.5, early_h)", "histogram", "early_h"),
    ] {
        let f = fid(&r, q, 0.0, 600.0, 1.0, None);
        assert_eq!(reasons(&f), vec!["missing_after"], "{q} {f:?}");
        assert_eq!(
            f.degraded,
            vec![Degraded::MissingAfter {
                selector: sel.into(),
                kind,
                last: t0() + 30.0,
                to: None,
            }],
            "{q}"
        );
        let g = f.metrics[0].missing_after.unwrap();
        assert!(close(g.interval, 570.0), "{q} {g:?}");
    }
    // A view that ends before the series starts, or starts after it stops:
    // the reason names the series' own first (last) sample, not the view's
    // edge.
    let f = fid(&r, "late_g", 100.0, 150.0, 1.0, None);
    assert!(
        f.degraded.contains(&Degraded::MissingBefore {
            selector: "late_g".into(),
            kind: "gauge",
            first: t0() + 182.0,
            from: None,
        }),
        "{f:?}"
    );
    assert_eq!(f.metrics[0].missing_before.unwrap().end, t0() + 150.0);
    let f = fid(&r, "early_g", 100.0, 150.0, 1.0, None);
    assert!(
        f.degraded.contains(&Degraded::MissingAfter {
            selector: "early_g".into(),
            kind: "gauge",
            last: t0() + 30.0,
            to: None,
        }),
        "{f:?}"
    );
    // A view of the part each has: faithful.
    assert_eq!(reasons(&fid(&r, "late_g", 200.0, 600.0, 1.0, None)), NONE);
    assert_eq!(reasons(&fid(&r, "early_g", 0.0, 30.0, 1.0, None)), NONE);
    // A start or a stop within the gap rule is not one: a counter's first
    // point is at its second row, and a series one second late is on time.
    let r = partial(dir.path(), 1, 599);
    for q in [
        "late_g",
        "early_g",
        "irate(late_c[1m])",
        "irate(early_c[1m])",
    ] {
        let f = fid(&r, q, 0.0, 600.0, 1.0, None);
        assert_eq!(reasons(&f), NONE, "{q} {f:?}");
        assert_eq!(f.metrics[0].missing_before, None, "{q}");
        assert_eq!(f.metrics[0].missing_after, None, "{q}");
    }
    // A late start a chart of 10 s buckets cannot show (5 s): listed, not
    // degraded.
    let r = partial(dir.path(), 5, 600);
    let f = fid(&r, "late_g", 0.0, 600.0, 10.0, None);
    assert!(f.metrics[0].missing_before.is_some(), "{f:?}");
    assert_eq!(reasons(&f), NONE);
    let f = fid(&r, "late_g", 0.0, 600.0, 1.0, None);
    assert_eq!(reasons(&f), vec!["missing_before"]);
}

#[test]
fn a_late_histogram_counts_its_first_two_rows() {
    // A histogram's read has no point for its first two rows: from the
    // recording's start, it is on time.
    let dir = tempfile::tempdir().unwrap();
    let r = hist(dir.path(), "hon", &every(SEC, 600));
    let f = fid(&r, "histogram_quantile(0.5, hon)", 0.0, 600.0, 1.0, None);
    assert_eq!(f.metrics[0].missing_before, None, "{f:?}");
    assert_eq!(reasons(&f), NONE);
}

#[test]
fn an_absent_name_beside_a_measured_one_does_not_decide() {
    let dir = tempfile::tempdir().unwrap();
    let r = at(dir.path(), "here", &every(SEC, 600));
    // `here or gone` is drawn from `here` alone.
    let f = fid(&r, "here or gone", 0.0, 600.0, 1.0, None);
    assert_eq!(f.verdict, Verdict::Faithful, "{f:?}");
    assert_eq!(f.absent, vec!["gone".to_string()]);
    assert!(f.unknown.is_empty());
    let gone = f.metrics.iter().find(|m| m.selector == "gone").unwrap();
    assert_eq!((gone.kind, gone.measured), ("absent", false));
    // The measured one degraded (one sample in view): degraded.
    let f = fid(&r, "here or gone", 0.0, 0.5, 0.1, None);
    assert_eq!(reasons(&f), vec!["coarse", "few_samples"], "{f:?}");
    assert_eq!(f.absent, vec!["gone".to_string()]);
    // Alone, nothing is measured: unknown.
    let f = fid(&r, "gone", 0.0, 600.0, 1.0, None);
    assert_eq!(reasons(&f), vec!["unknown"]);
    assert_eq!(f.unknown, vec!["gone".to_string()]);
    assert!(f.absent.is_empty());
    // A pattern beside a measured name is still unknown: it may match
    // what is drawn.
    let f = fid(&r, r#"here or {__name__=~"he.*"}"#, 0.0, 600.0, 1.0, None);
    assert_eq!(reasons(&f), vec!["unknown"], "{f:?}");
}

#[test]
fn a_zoomed_display_keeps_the_bucket_width_of_the_drawn_data() {
    use dashboard::fidelity::{Display, display};
    let dir = tempfile::tempdir().unwrap();
    let r = at(dir.path(), "z", &every(SEC, 600));
    let opts = QueryOptions::default();
    // Drawn over 600 s in 60 buckets: 10 s each.
    let whole = fidelity(
        &r,
        "z",
        t0(),
        t0() + 600.0,
        1.0,
        display(Some(60), t0(), t0() + 600.0, None, None),
        &opts,
    )
    .unwrap();
    assert!(close(whole.plotted_step, 10.0), "{whole:?}");
    assert_eq!(whole.statistic, Statistic::Median);
    // Zoomed to 60 s of it: the buckets drawn are still 10 s, not 1 s.
    let d = display(
        Some(60),
        t0() + 100.0,
        t0() + 160.0,
        Some(t0()),
        Some(t0() + 600.0),
    );
    assert_eq!(
        d,
        Some(Display {
            points: 60,
            start: t0(),
            end: t0() + 600.0
        })
    );
    let zoomed = fidelity(&r, "z", t0() + 100.0, t0() + 160.0, 1.0, d, &opts).unwrap();
    assert!(close(zoomed.plotted_step, 10.0), "{zoomed:?}");
    assert_eq!(zoomed.metrics[0].samples, 61);
    // Without the drawn range, the view's own: a point per evaluation.
    let own = fidelity(
        &r,
        "z",
        t0() + 100.0,
        t0() + 160.0,
        1.0,
        display(Some(60), t0() + 100.0, t0() + 160.0, None, None),
        &opts,
    )
    .unwrap();
    assert!(close(own.plotted_step, 1.0), "{own:?}");
}

/// A source that counts its range queries.
struct Counting<'a>(&'a RezReader, std::sync::atomic::AtomicUsize);

impl Counting<'_> {
    fn reads(&self) -> usize {
        self.1.load(std::sync::atomic::Ordering::Relaxed)
    }
}

impl MetricsSource for Counting<'_> {
    fn query_range_opts(
        &self,
        expr: &str,
        start_s: f64,
        end_s: f64,
        step_s: f64,
        opts: &QueryOptions,
    ) -> Result<QueryResult, metriken_query::QueryError> {
        self.1.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        self.0.query_range_opts(expr, start_s, end_s, step_s, opts)
    }
    fn query_range_display_opts(
        &self,
        expr: &str,
        start_s: f64,
        end_s: f64,
        step_s: f64,
        display: &metriken_query::DisplayOptions,
        opts: &QueryOptions,
    ) -> Result<metriken_query::DisplayResult, metriken_query::QueryError> {
        self.0
            .query_range_display_opts(expr, start_s, end_s, step_s, display, opts)
    }
    fn query(
        &self,
        expr: &str,
        time: Option<f64>,
    ) -> Result<QueryResult, metriken_query::QueryError> {
        self.0.query(expr, time)
    }
    fn columns(
        &self,
        query: &str,
    ) -> Result<std::collections::HashSet<String>, metriken_query::QueryError> {
        self.0.columns(query)
    }
    fn time_range(&self) -> Option<(f64, f64)> {
        self.0.time_range()
    }
    fn time_range_ns(&self) -> Option<(u64, u64)> {
        self.0.time_range_ns()
    }
    fn interval(&self) -> f64 {
        self.0.interval()
    }
    fn source(&self) -> String {
        self.0.source()
    }
    fn version(&self) -> String {
        self.0.version()
    }
    fn filename(&self) -> Option<String> {
        self.0.filename()
    }
    fn metadata_get(&self, key: &str) -> Option<String> {
        self.0.metadata_get(key)
    }
    fn file_metadata(&self) -> std::collections::HashMap<String, String> {
        self.0.file_metadata()
    }
    fn counter_names(&self) -> Vec<String> {
        self.0.counter_names()
    }
    fn gauge_names(&self) -> Vec<String> {
        self.0.gauge_names()
    }
    fn histogram_names(&self) -> Vec<String> {
        self.0.histogram_names()
    }
    fn gauge_histogram_names(&self) -> Vec<String> {
        self.0.gauge_histogram_names()
    }
    fn counter_labels(&self, name: &str) -> Vec<std::collections::BTreeMap<String, String>> {
        self.0.counter_labels(name)
    }
    fn gauge_labels(&self, name: &str) -> Vec<std::collections::BTreeMap<String, String>> {
        self.0.gauge_labels(name)
    }
    fn histogram_labels(&self, name: &str) -> Vec<std::collections::BTreeMap<String, String>> {
        self.0.histogram_labels(name)
    }
}

#[test]
fn a_counter_with_many_holes_is_read_once_more_not_once_per_hole() {
    // A 1 s counter with a 10 s hole every 30 s over 20 minutes: 40 holes.
    let dir = tempfile::tempdir().unwrap();
    let offsets: Vec<u64> = (0..=1200u64)
        .filter(|s| !(s % 30 >= 10 && s % 30 < 20))
        .map(|s| s * SEC)
        .collect();
    let r = at(dir.path(), "holes", &offsets);
    let c = Counting(&r, Default::default());
    let f = fidelity(
        &c,
        "irate(holes_total[1m])",
        t0(),
        t0() + 1200.0,
        1.0,
        None,
        &QueryOptions::default(),
    )
    .unwrap();
    // The raw irate, then one rate over the margin: not one per hole.
    assert_eq!(c.reads(), 2, "{f:?}");
    // Each hole still ends at its first sample after it.
    let gaps = &f.metrics[0].gaps;
    assert_eq!(gaps.len(), 40, "{gaps:?}");
    assert!(gaps.iter().all(|g| close(g.interval, 11.0)), "{gaps:?}");

    // A few holes are each read alone.
    let offsets: Vec<u64> = (0..=1200u64)
        .filter(|s| !(s % 300 >= 10 && s % 300 < 20))
        .map(|s| s * SEC)
        .collect();
    let r = at(dir.path(), "few_holes", &offsets);
    let c = Counting(&r, Default::default());
    let f = fidelity(
        &c,
        "irate(few_holes_total[1m])",
        t0(),
        t0() + 1200.0,
        1.0,
        None,
        &QueryOptions::default(),
    )
    .unwrap();
    assert_eq!(f.metrics[0].gaps.len(), 4, "{f:?}");
    assert_eq!(c.reads(), 1 + 4);
}

/// Histogram `lat` read every 60 s with observations growing, and gauge
/// `fast_g` every second, over 1200 s.
fn slow_hist(dir: &Path) -> RezReader {
    let rows = every(SEC, 1200)
        .into_iter()
        .map(|o| {
            let ts = ANCHOR + o;
            let mut s = snap(ts, vec![], vec![gauge("fast_g", "fast", 1, None)]);
            if o % (60 * SEC) == 0 {
                s = rez::fixtures::with_histogram(s, "lat", "lat", 1000, 10 * (o / SEC + 1));
            }
            (s, ts)
        })
        .collect();
    open(dir, "slowhist", vec![Source::rezolus(rows)])
}

fn any_points(r: &RezReader, q: &str, start: f64, end: f64, step: f64) -> Vec<f64> {
    let mut t: Vec<f64> =
        match r.query_range_opts(q, t0() + start, t0() + end, step, &QueryOptions::default()) {
            Ok(QueryResult::Matrix { result, .. }) => result
                .iter()
                .flat_map(|s| s.values.iter().map(|(t, _)| *t))
                .collect(),
            Ok(QueryResult::HistogramHeatmap { result, .. }) => result.timestamps.clone(),
            Ok(other) => panic!("{q}: {other:?}"),
            Err(e) => {
                eprintln!("{q}: ERR {e:?}");
                return vec![];
            }
        };
    t.sort_by(f64::total_cmp);
    t.dedup();
    t.iter().map(|x| x - t0()).collect()
}

/// The median spacing of `points`.
fn spacing(points: &[f64]) -> f64 {
    let mut d: Vec<f64> = points.windows(2).map(|w| w[1] - w[0]).collect();
    d.sort_by(f64::total_cmp);
    d[d.len() / 2]
}

#[test]
fn a_histogram_function_is_drawn_once_per_row_or_per_stride() {
    // A histogram read every 60 s: an unstrided function gives one point per
    // row whatever the step, so it is drawn at the samples, not coarse. The
    // plotted step is checked against the engine's own points each time.
    let dir = tempfile::tempdir().unwrap();
    let r = slow_hist(dir.path());
    for q in [
        "histogram_quantile(0.5, lat)",
        "histogram_quantiles([0.5, 0.95], lat)",
        "histogram_heatmap(lat)",
        "histogram_mean(lat)",
        "histogram_quantile(0.5, lat) * 1000",
        "abs(histogram_quantile(0.5, lat))",
        // The engine's grouped form.
        "histogram_mean by (x) (lat)",
        "histogram_count without (x) (lat)",
    ] {
        let points = any_points(&r, q, 0.0, 1200.0, 1.0);
        assert_eq!(points.len(), 20, "{q}");
        assert!(close(spacing(&points), 60.0), "{q}");
        let f = fid(&r, q, 0.0, 1200.0, 1.0, None);
        assert!(close(f.plotted_step, 60.0), "{q}: {f:?}");
        assert_eq!(f.per_row.as_deref(), Some("lat"), "{q}");
        assert_eq!(f.stride, None, "{q}");
        assert!(close(f.samples_per_point.unwrap(), 1.0), "{q}");
        assert_eq!(reasons(&f), NONE, "{q}");
        // A display budget coarser than a row: the median of the rows in
        // each bucket, not of steps.
        let f = fid(&r, q, 0.0, 1200.0, 1.0, Some(5));
        assert!(f.plotted_step > 60.0, "{q}: {f:?}");
        assert!(
            close(f.evaluations_per_point, f.plotted_step / 60.0),
            "{q}: {f:?}"
        );
    }
    // A strided one gives one point per stride window: at a 4 s stride over
    // 60 s rows, a row's observations are spread over 15 columns: coarse.
    for q in [
        "histogram_heatmap(lat, 4)",
        "histogram_quantiles([0.5], lat, 4)",
        "histogram_mean by (x) (lat, 4)",
        "histogram_count without (x) (lat, 4)",
    ] {
        let points = any_points(&r, q, 0.0, 1200.0, 1.0);
        assert!(close(spacing(&points), 4.0), "{q}");
        let f = fid(&r, q, 0.0, 1200.0, 1.0, None);
        assert!(close(f.plotted_step, 4.0), "{q}: {f:?}");
        assert_eq!((f.per_row.as_deref(), f.stride), (None, Some(4.0)), "{q}");
        assert_eq!(reasons(&f), vec!["coarse"], "{q}");
    }
    // At a stride of the rows' interval, not.
    let f = fid(&r, "histogram_heatmap(lat, 60)", 0.0, 1200.0, 1.0, None);
    assert!(close(
        spacing(&any_points(
            &r,
            "histogram_heatmap(lat, 60)",
            0.0,
            1200.0,
            1.0
        )),
        60.0
    ));
    assert_eq!(reasons(&f), NONE, "{f:?}");
    // Inside a subquery the points are on the grid: coarse.
    let q = "max_over_time(histogram_quantile(0.5, lat)[2m:])";
    assert!(close(spacing(&any_points(&r, q, 0.0, 1200.0, 1.0)), 1.0));
    let f = fid(&r, q, 0.0, 1200.0, 1.0, None);
    assert!(close(f.plotted_step, 1.0), "{f:?}");
    assert_eq!(f.per_row, None);
    assert_eq!(reasons(&f), vec!["coarse"]);
    // In raw mode an unstrided function is per row too.
    let raw = QueryOptions::with_rate_mode(RateMode::Raw);
    let f = fidelity(
        &r,
        "histogram_quantile(0.5, lat)",
        t0(),
        t0() + 1200.0,
        1.0,
        None,
        &raw,
    )
    .unwrap();
    assert!(close(f.plotted_step, 60.0), "{f:?}");
    assert_eq!(reasons(&f), NONE);
}

#[test]
fn raw_mode_over_two_offset_samplers_is_drawn_at_the_fastest_interval() {
    // `a_g` and `b_g` both read every second, `b_g` stamped 10 ms after.
    // In raw mode the engine puts a point at every sample of either, so
    // the points alternate 10 ms and 990 ms apart; each selector is drawn
    // at every one of its samples, which is not coarse.
    let dir = tempfile::tempdir().unwrap();
    let mut rows = Vec::new();
    for s in 0..=600u64 {
        let ts = ANCHOR + s * SEC;
        rows.push((snap(ts, vec![], vec![gauge("a_g", "a", 1, None)]), ts));
        let ts = ts + 10_000_000;
        rows.push((snap(ts, vec![], vec![gauge("b_g", "b", 2, None)]), ts));
    }
    let r = open(dir.path(), "offset", vec![Source::rezolus(rows)]);
    let raw = QueryOptions::with_rate_mode(RateMode::Raw);
    let points = raw_points_of(&r, "a_g / b_g", 1.0);
    assert!(points.len() > 1000, "{}", points.len());
    let f = fidelity(&r, "a_g / b_g", t0(), t0() + 600.0, 1.0, None, &raw).unwrap();
    assert!(close(f.plotted_step, 1.0), "{f:?}");
    assert_eq!(reasons(&f), NONE, "{f:?}");
}

#[test]
fn a_hole_longer_than_the_wide_margin_is_not_a_late_start() {
    // Samples every second for the first hour, none for 152 minutes, then
    // every second again to 300 minutes.
    let dir = tempfile::tempdir().unwrap();
    let offsets: Vec<u64> = (0..=18_000u64)
        .filter(|s| *s < 3600 || *s >= 211 * 60)
        .map(|s| s * SEC)
        .collect();
    let r = at(dir.path(), "holey", &offsets);
    // A view of 180 to 240 minutes: the read reaches back 60 minutes, not
    // to the recording's start, so all it can say is that there is no
    // sample from the view's start to 211 minutes.
    for (q, kind) in [("holey", "gauge"), ("irate(holey_total[1m])", "counter")] {
        let f = fid(&r, q, 180.0 * 60.0, 240.0 * 60.0, 1.0, None);
        assert_eq!(reasons(&f), vec!["missing_before"], "{q} {f:?}");
        assert_eq!(
            f.degraded,
            vec![Degraded::MissingBefore {
                selector: f.metrics[0].selector.clone(),
                kind,
                first: t0() + 211.0 * 60.0,
                from: Some(t0() + 180.0 * 60.0),
            }],
            "{q}"
        );
        let g = f.metrics[0].missing_before.unwrap();
        assert!(g.cut, "{q} {g:?}");
        // From where the read stopped, not from the recording's start.
        assert!(close(g.interval, 211.0 * 60.0 - 120.0 * 60.0), "{q} {g:?}");
    }
    // A view of 30 to 90 minutes, which the hole ends: nothing from the
    // last sample to the view's end, and the read stopped short of the
    // recording's end.
    for (q, kind) in [("holey", "gauge"), ("irate(holey_total[1m])", "counter")] {
        let f = fid(&r, q, 30.0 * 60.0, 90.0 * 60.0, 1.0, None);
        assert_eq!(reasons(&f), vec!["missing_after"], "{q} {f:?}");
        assert_eq!(
            f.degraded,
            vec![Degraded::MissingAfter {
                selector: f.metrics[0].selector.clone(),
                kind,
                last: t0() + 3599.0,
                to: Some(t0() + 90.0 * 60.0),
            }],
            "{q}"
        );
        let g = f.metrics[0].missing_after.unwrap();
        assert!(g.cut, "{q} {g:?}");
        assert!(close(g.interval, 150.0 * 60.0 - 3599.0), "{q} {g:?}");
    }
}

#[test]
fn raw_mode_with_a_subquery_is_drawn_at_the_step_and_the_plain_selectors_samples() {
    // A subquery is evaluated on the step grid, so in raw mode a query
    // holding one has a point at every step, and at every sample of the
    // selectors outside it. Checked against the engine's points each time.
    let dir = tempfile::tempdir().unwrap();
    let r = two_samplers(dir.path());
    let raw = QueryOptions::with_rate_mode(RateMode::Raw);
    for (q, step, drawn) in [
        ("max_over_time(slow_g[5m:])", 1.0, 1.0),
        ("max_over_time(slow_g[5m:])", 10.0, 10.0),
        ("max_over_time(slow_g[5m:10s])", 10.0, 10.0),
        ("max_over_time(slow_g offset 1m [5m:])", 10.0, 10.0),
        ("max_over_time(slow_g OFFSET 1m [5m:])", 10.0, 10.0),
        ("max_over_time(slow_g @ 1700000000 [5m:])", 10.0, 10.0),
        ("max_over_time(slow_g # comment\n[5m:])", 10.0, 10.0),
        ("max_over_time(slow_g[5m:]) + fast_g", 1.0, 1.0),
        ("max_over_time(slow_g[5m:]) + fast_g", 10.0, 1.0),
        ("max_over_time(fast_g[1m:]) + slow_g", 10.0, 10.0),
        (
            "max_over_time(slow_g[5m:]) + on() group_left slow_g",
            10.0,
            10.0,
        ),
    ] {
        let points = raw_points_of(&r, q, step);
        assert!(close(spacing(&points), drawn), "{q} at {step}: {points:?}");
        let f = fidelity(&r, q, t0(), t0() + 600.0, step, None, &raw).unwrap();
        assert!(close(f.plotted_step, drawn), "{q} at {step}: {f:?}");
        // The 60 s gauge between two points: coarse, never faithful.
        assert_eq!(reasons(&f), vec!["coarse"], "{q} at {step}");
    }
}
