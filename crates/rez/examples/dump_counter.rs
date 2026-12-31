//! Print a counter's stored rows: one line per row and series, with the row
//! timestamp, the acquisition window and the cumulative value, as stored
//! (no rate, no grid).
//!
//! ```sh
//! cargo run -p rez --example dump_counter -- COPY.dendro cpu_usage [key=value ...]
//! ```
//!
//! Output is tab-separated: `labels ts_ns win_begin_ns win_end_ns value`
//! (`-` for a row with no window). `labels` is the recording's labels, each
//! prefixed `rec.` (`rec.source=rezolus`), then the series' own labels; the
//! `key=value` matchers select on the series' labels only. It exits 1 when no
//! row matches. Opening an archive can write to it, so give it a copy.

use metriken_storage::{ArchiveReader, BufferPool, CounterValues, Labels};
use std::collections::BTreeMap;
use std::path::Path;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.len() < 2 {
        eprintln!("usage: dump_counter FILE METRIC [key=value ...]");
        std::process::exit(2);
    }
    let path = Path::new(&args[0]);
    let metric = &args[1];
    let mut want = BTreeMap::new();
    for kv in &args[2..] {
        let (k, v) = kv.split_once('=').ok_or("matcher must be key=value")?;
        want.insert(k.to_string(), v.to_string());
    }

    let pool = BufferPool::new(64 << 20);
    let mut printed = false;
    for (rec_labels, reader) in ArchiveReader::open_read_groups(path, pool)? {
        for table in reader.owners_of(std::slice::from_ref(metric)) {
            let Some(tr) = table.reader() else { continue };
            let Some(counters) = tr
                .source()
                .counters(metric, &Labels::default(), 0, u64::MAX)
            else {
                continue;
            };
            for series in counters.series {
                let labels = &series.labels.inner;
                if want.iter().any(|(k, v)| labels.get(k) != Some(v)) {
                    continue;
                }
                let name = format!(
                    "{}{}",
                    rec_labels
                        .iter()
                        .map(|(k, v)| format!("rec.{k}={v},"))
                        .collect::<String>(),
                    labels
                        .iter()
                        .map(|(k, v)| format!("{k}={v}"))
                        .collect::<Vec<_>>()
                        .join(",")
                );
                for (i, ts) in series.timestamps.iter().enumerate() {
                    let v = match &series.values {
                        CounterValues::Int(v) => v[i].to_string(),
                        CounterValues::Float(v) => v[i].to_string(),
                    };
                    let w = series
                        .windows
                        .as_ref()
                        .map(|w| format!("{}\t{}", w[i].0, w[i].1))
                        .unwrap_or_else(|| "-\t-".to_string());
                    println!("{name}\t{ts}\t{w}\t{v}");
                    printed = true;
                }
            }
        }
    }
    if !printed {
        return Err(format!("no counter rows match {metric}").into());
    }
    Ok(())
}
