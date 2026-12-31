//! `dashboard::fidelity` over archives written here: each rule
//! (`COARSE_FACTOR`, `GAP_FACTOR`, `JITTER_QUANTILE` with `JITTER_FRACTION`,
//! the coarsest metric of several, the cross-cadence evaluation) has a case
//! on each side of its threshold, so a changed rule fails a test.

use std::path::Path;

use dashboard::fidelity::{Degraded, Fidelity, Statistic, fidelity};
use metriken_query::{QueryOptions, RateMode};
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

fn fid(r: &RezReader, q: &str, start: f64, end: f64, step: f64, points: Option<usize>) -> Fidelity {
    fidelity(
        r,
        q,
        t0() + start,
        t0() + end,
        step,
        points,
        &QueryOptions::default(),
    )
    .unwrap()
}

fn reasons(f: &Fidelity) -> Vec<&'static str> {
    f.degraded
        .iter()
        .map(|d| match d {
            Degraded::Coarse { .. } => "coarse",
            Degraded::Gaps { .. } => "gaps",
            Degraded::Jitter { .. } => "jitter",
        })
        .collect()
}

fn close(a: f64, b: f64) -> bool {
    (a - b).abs() < 1e-6
}

#[test]
fn a_one_second_series_at_one_second_is_faithful() {
    let dir = tempfile::tempdir().unwrap();
    let r = at(dir.path(), "fast", &every(SEC, 300));
    for q in ["fast", "irate(fast_total[5m])"] {
        let f = fid(&r, q, 0.0, 300.0, 1.0, None);
        assert_eq!(reasons(&f), Vec::<&str>::new(), "{q}");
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
    // predecessor for `irate`, so 300.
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
    assert_eq!(reasons(&f), Vec::<&str>::new());
    // Displayed with a 75-point budget, a point is the median of a 10 s
    // bucket's grid points, which is still coarser than a minute.
    let f = fid(&r, "slow", 0.0, 600.0, 1.0, Some(75));
    assert_eq!(f.statistic, Statistic::Median);
    assert!(close(f.plotted_step, 10.0));
    assert!(close(f.grid_points_per_point, 10.0));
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
    assert_eq!(
        reasons(&fid(&under, "under", 0.0, 120.0, 1.0, None)),
        Vec::<&str>::new()
    );
}

#[test]
fn a_missing_run_of_samples_is_a_gap() {
    let dir = tempfile::tempdir().unwrap();
    let offsets: Vec<u64> = every(SEC, 300)
        .into_iter()
        .filter(|o| !(100 * SEC..=104 * SEC).contains(o))
        .collect();
    let r = at(dir.path(), "holed", &offsets);
    let f = fid(&r, "holed", 0.0, 300.0, 1.0, None);
    assert_eq!(reasons(&f), vec!["gaps"]);
    let gaps = &f.metrics[0].gaps;
    assert_eq!(gaps.len(), 1);
    assert!(close(gaps[0].start - t0(), 99.0));
    assert!(close(gaps[0].end - t0(), 105.0));
    // Out of view, the gap is not reported.
    assert_eq!(
        reasons(&fid(&r, "holed", 150.0, 300.0, 1.0, None)),
        Vec::<&str>::new()
    );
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
    assert_eq!(
        reasons(&fid(&r, "less", 0.0, 120.0, 1.0, None)),
        Vec::<&str>::new()
    );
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
    // percentile is the 0.3 s deviation, under half the median.
    let r = at(dir.path(), "steady", &split_every(40, 400));
    let f = fid(&r, "steady", 0.0, 400.0, 1.0, None);
    assert_eq!(reasons(&f), Vec::<&str>::new());
    assert!(
        close(f.metrics[0].jitter.unwrap(), 0.0),
        "{:?}",
        f.metrics[0]
    );
}

#[test]
fn two_samplers_take_the_coarsest() {
    let dir = tempfile::tempdir().unwrap();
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
    let r = open(dir.path(), "two", vec![Source::rezolus(rows)]);
    let f = fid(&r, "fast_g / slow_g", 0.0, 600.0, 1.0, None);
    assert_eq!(f.coarsest.as_deref(), Some("slow_g"));
    let names: Vec<&str> = f.metrics.iter().map(|m| m.metric.as_str()).collect();
    assert_eq!(names, vec!["slow_g", "fast_g"]);
    assert_eq!(
        f.degraded,
        vec![Degraded::Coarse {
            metric: "slow_g".into(),
            median_interval: 60.0,
            plotted_step: 1.0,
        }]
    );
    // The engine evaluates it at the slow sampler's rows...
    assert_eq!(f.evaluated_at.as_deref(), Some("slow_g"));
    // ...unless the step is at least the slow interval, or in raw mode.
    assert_eq!(
        fid(&r, "fast_g / slow_g", 0.0, 600.0, 60.0, None).evaluated_at,
        None
    );
    let raw = QueryOptions::with_rate_mode(RateMode::Raw);
    let f = fidelity(&r, "fast_g / slow_g", t0(), t0() + 600.0, 1.0, None, &raw).unwrap();
    assert_eq!(f.evaluated_at, None);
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
    assert_eq!(reasons(&f), vec!["coarse"]);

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

#[test]
fn a_selector_reads_only_its_series() {
    // Two series of one gauge, one of them read only every 10 s: the
    // selector picking the dense one is not coarse.
    let labelled = |name: &str, dev: &str| {
        let mut g = gauge(name, name, 1, None);
        g.metadata.insert("dev".to_string(), dev.to_string());
        g.name = format!("{name}/{dev}");
        g
    };
    let dir = tempfile::tempdir().unwrap();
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
    let r = open(dir.path(), "sel", vec![Source::rezolus(rows)]);
    let dense = fid(&r, r#"disk{dev="a"}"#, 0.0, 120.0, 1.0, None);
    assert!(close(dense.metrics[0].median_interval.unwrap(), 1.0));
    let sparse = fid(&r, r#"disk{dev="b"}"#, 0.0, 120.0, 1.0, None);
    assert!(close(sparse.metrics[0].median_interval.unwrap(), 10.0));
}
