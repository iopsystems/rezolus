//! What `dashboard::fidelity` costs on a wide metric beside the chart's own
//! query: `cargo test --release -p viewer --test fidelity_cost -- --ignored
//! --nocapture`.

use std::time::Instant;

use metriken_query::QueryOptions;
use rez::fixtures::{ANCHOR, Finish, Source, counter, snap, write_dendro};
use rez::reader::RezReader;

#[test]
#[ignore]
fn a_wide_counter() {
    const SERIES: u64 = 500;
    const ROWS: u64 = 3600;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("wide.dendro");
    let rows = (0..ROWS)
        .map(|s| {
            let ts = ANCHOR + s * 1_000_000_000;
            let counters = (0..SERIES)
                .map(|id| {
                    let mut c = counter("wide", "wide", s * (id + 1), None);
                    c.metadata.insert("id".to_string(), id.to_string());
                    c.name = format!("wide/{id}");
                    c
                })
                .collect();
            (snap(ts, counters, vec![]), ts)
        })
        .collect();
    write_dendro(&path, &[Source::rezolus(rows)], None, Finish::Finalized);
    let r = RezReader::open_recordings(&path, metriken_storage::BufferPool::new(256 << 20))
        .unwrap()
        .remove(0)
        .1;
    let t0 = ANCHOR as f64 / 1e9;
    let opts = QueryOptions::default();
    for (label, start, end) in [
        ("whole hour", t0, t0 + (ROWS - 1) as f64),
        ("five minutes", t0 + 1800.0, t0 + 2100.0),
    ] {
        for q in ["sum(irate(wide[5m]))", "sum by (id) (irate(wide[5m]))"] {
            for _ in 0..2 {
                let begin = Instant::now();
                dashboard::display_wire::display_query(
                    &r,
                    q,
                    start,
                    end,
                    1.0,
                    200,
                    [0.25, 0.75],
                    &opts,
                )
                .unwrap();
                let chart = begin.elapsed();
                let begin = Instant::now();
                dashboard::fidelity::fidelity(
                    &r,
                    q,
                    start,
                    end,
                    1.0,
                    dashboard::fidelity::display(Some(200), start, end, None, None),
                    &opts,
                )
                .unwrap();
                let fid = begin.elapsed();
                println!("{label} {q}: chart {chart:.1?}, fidelity {fid:.1?}");
            }
        }
    }
}

/// `fidelity` beside the chart's own query for a counter of 100 series read
/// every 100 ms for an hour, and of 200 series read every second for eight
/// hours.
#[test]
#[ignore]
fn a_fast_or_long_counter() {
    for (period_ms, rows, series) in [(100u64, 36_000u64, 100u64), (1000, 28_800, 200)] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("w.dendro");
        let rows_v = (0..rows)
            .map(|s| {
                let ts = ANCHOR + s * period_ms * 1_000_000;
                let counters = (0..series)
                    .map(|id| {
                        let mut c = counter("w", "w", s * (id + 1), None);
                        c.metadata.insert("id".to_string(), id.to_string());
                        c.name = format!("w/{id}");
                        c
                    })
                    .collect();
                (snap(ts, counters, vec![]), ts)
            })
            .collect();
        write_dendro(&path, &[Source::rezolus(rows_v)], None, Finish::Finalized);
        let r = RezReader::open_recordings(&path, metriken_storage::BufferPool::new(256 << 20))
            .unwrap()
            .remove(0)
            .1;
        let t0 = ANCHOR as f64 / 1e9;
        let end = t0 + (rows - 1) as f64 * period_ms as f64 / 1e3;
        let step = (period_ms as f64 / 1e3).min(1.0);
        let opts = QueryOptions::default();
        let q = "sum(irate(w[5m]))";
        for _ in 0..2 {
            let begin = Instant::now();
            dashboard::display_wire::display_query(&r, q, t0, end, step, 200, [0.25, 0.75], &opts)
                .unwrap();
            let chart = begin.elapsed();
            let begin = Instant::now();
            dashboard::fidelity::fidelity(
                &r,
                q,
                t0,
                end,
                step,
                dashboard::fidelity::display(Some(200), t0, end, None, None),
                &opts,
            )
            .unwrap();
            println!(
                "{period_ms} ms x {rows} rows x {series} series: chart {chart:.1?}, fidelity {:.1?}",
                begin.elapsed()
            );
        }
    }
}
