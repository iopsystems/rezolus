use metriken_query::MetricsSource;
use metriken_storage::{is_internal_label, is_storage_key};

/// The per-CPU busy-fraction example, which the test also checks the value of.
const PER_CPU_EXAMPLE: &str = "sum by (id) (irate(cpu_usage[1m])) / 1e9";

/// The example queries `describe-metrics` prints, by heading: each is
/// `(query, what it shows)`. Every one must run as written: a counter
/// (`cpu_usage` among them) only under `rate()`/`irate()`, since the engine
/// refuses a bare counter name.
const QUERY_EXAMPLES: &[(&str, &[(&str, &str)])] = &[
    (
        "Counter queries (irate() is the per-second rate; rate(x[r]) averages over r):",
        &[
            (
                "irate(cpu_cycles[1m])",
                "CPU cycles per second for each core",
            ),
            (
                "sum(irate(cpu_cycles[1m]))",
                "Total CPU cycles/sec across all cores",
            ),
            (
                "irate(cpu_instructions[1m])",
                "Instructions retired per second",
            ),
            (
                "sum(irate(blockio_bytes[1m]))",
                "Total block I/O bytes per second",
            ),
            (
                "irate(syscall{op=\"read\"}[1m])",
                "Read syscalls per second (filtered by label)",
            ),
            (
                "sum by (op) (irate(blockio_operations[1m]))",
                "Block I/O ops/sec grouped by operation",
            ),
            (
                PER_CPU_EXAMPLE,
                "Busy fraction of each CPU (0 to 1; see the note below)",
            ),
            (
                "sum(irate(cpu_usage[1m])) / 1e9",
                "Busy cores across all CPUs",
            ),
        ],
    ),
    (
        "Gauge queries (instant values):",
        &[
            ("cpu_cores", "Number of online CPUs"),
            ("memory_total", "Total system memory in bytes"),
            (
                "memory_available",
                "Memory available for new allocations in bytes",
            ),
        ],
    ),
    (
        "Histogram queries (use histogram_quantile for percentiles):",
        &[
            (
                "histogram_quantile(0.99, scheduler_runqueue_latency)",
                "p99 runqueue latency",
            ),
            (
                "histogram_quantile(0.50, tcp_size{direction=\"receive\"})",
                "Median TCP receive size",
            ),
        ],
    ),
];

/// Aggregation and filtering patterns `describe-metrics` prints after the
/// examples. These are templates over placeholder names, so they do not run.
const AGGREGATION: &[(&str, &str)] = &[
    ("sum(gauge_metric)", "Sum across all series"),
    ("avg(gauge_metric)", "Average across all series"),
    ("max(gauge_metric)", "Maximum value across all series"),
    ("metric{label=\"value\"}", "Filter by label value"),
    ("sum by (label) (metric)", "Aggregate by label"),
];

/// Format metrics description for display
/// `errata` are the known errata of the recording, or of each joined recording
/// when `combined`; each is printed under the metrics it covers.
/// `health` is the sampler health of the recording, or of each joined
/// recording, from its `sampler_status`; a metric of a sampler that was not
/// active and healthy gets a line saying so.
pub fn format_metrics_description(
    data: &dyn MetricsSource,
    errata: &[super::RecordingErrata],
    health: &[super::sampler_health::RecordingHealth],
    combined: bool,
) -> String {
    let mut output = String::new();
    output.push_str("Available Metrics in Recording\n");
    output.push_str("===============================\n\n");

    let descriptions = crate::common::metric_descriptions();

    let errata_lines = |output: &mut String, name: &str| {
        for rec in errata {
            for f in ::dashboard::errata::for_metric(&rec.findings, name) {
                if combined {
                    output.push_str(&format!(
                        "  Erratum [{}]: {}\n",
                        super::render_labels(&rec.labels),
                        f.describe()
                    ));
                } else {
                    output.push_str(&format!("  Erratum: {}\n", f.describe()));
                }
            }
        }
        for rec in health {
            if let Some(mark) = rec.marks.get(name) {
                let at = if combined {
                    format!(" [{}]", rec.name)
                } else {
                    String::new()
                };
                output.push_str(&format!(
                    "  Sampler health{at}: {mark} when the recorder connected; \
                     its values may be unmeasured or stale\n"
                ));
            }
        }
    };

    let helper = |output: &mut String,
                  name: &str,
                  labels_list: &[std::collections::BTreeMap<String, String>]| {
        let mut all_keys = std::collections::HashSet::new();
        for labels in labels_list {
            for key in labels.keys() {
                if !is_storage_key(key) && !is_internal_label(key) {
                    all_keys.insert(key.clone());
                }
            }
        }
        if !all_keys.is_empty() {
            let mut keys: Vec<_> = all_keys.into_iter().collect();
            keys.sort();
            output.push_str(&format!("  Labels: {}\n", keys.join(", ")));
        }
        output.push_str(&format!("  Series count: {}\n", labels_list.len()));
        let _ = name;
    };

    let mut counter_names = data.counter_names();
    if !counter_names.is_empty() {
        counter_names.sort();
        output.push_str("COUNTERS (monotonically increasing values):\n");
        output.push_str("-------------------------------------------\n");
        for name in &counter_names {
            output.push_str(&format!("• {name}\n"));
            if let Some(desc) = descriptions.get(name.as_str()) {
                output.push_str(&format!("  Description: {desc}\n"));
            }
            errata_lines(&mut output, name);
            let labels_list = data.counter_labels(name);
            helper(&mut output, name, &labels_list);
            output.push('\n');
        }
    }

    let mut gauge_names = data.gauge_names();
    if !gauge_names.is_empty() {
        gauge_names.sort();
        output.push_str("\nGAUGES (values that can go up or down):\n");
        output.push_str("----------------------------------------\n");
        for name in &gauge_names {
            output.push_str(&format!("• {name}\n"));
            if let Some(desc) = descriptions.get(name.as_str()) {
                output.push_str(&format!("  Description: {desc}\n"));
            }
            errata_lines(&mut output, name);
            let labels_list = data.gauge_labels(name);
            helper(&mut output, name, &labels_list);
            output.push('\n');
        }
    }

    let mut histogram_names = data.histogram_names();
    if !histogram_names.is_empty() {
        histogram_names.sort();
        output.push_str("\nHISTOGRAMS (distributions of values):\n");
        output.push_str("--------------------------------------\n");
        for name in &histogram_names {
            output.push_str(&format!("• {name}\n"));
            if let Some(desc) = descriptions.get(name.as_str()) {
                output.push_str(&format!("  Description: {desc}\n"));
            }
            errata_lines(&mut output, name);
            let labels_list = data.histogram_labels(name);
            helper(&mut output, name, &labels_list);
            output.push('\n');
        }
    }

    let mut gauge_histogram_names = data.gauge_histogram_names();
    if !gauge_histogram_names.is_empty() {
        gauge_histogram_names.sort();
        output.push_str("\nGAUGE HISTOGRAMS (distributions as they are at each sample):\n");
        output.push_str("-------------------------------------------------------------\n");
        for name in &gauge_histogram_names {
            output.push_str(&format!("• {name}\n"));
            if let Some(desc) = descriptions.get(name.as_str()) {
                output.push_str(&format!("  Description: {desc}\n"));
            }
            errata_lines(&mut output, name);
            let labels_list = data.gauge_histogram_labels(name);
            helper(&mut output, name, &labels_list);
            output.push('\n');
        }
    }

    let total_counters = counter_names.len();
    let total_gauges = gauge_names.len();
    let total_histograms = histogram_names.len();
    let total_gauge_histograms = gauge_histogram_names.len();
    let total_metrics = total_counters + total_gauges + total_histograms + total_gauge_histograms;

    let total_counter_series: usize = counter_names
        .iter()
        .map(|n| data.counter_labels(n).len())
        .sum();
    let total_gauge_series: usize = gauge_names.iter().map(|n| data.gauge_labels(n).len()).sum();
    let total_histogram_series: usize = histogram_names
        .iter()
        .map(|n| data.histogram_labels(n).len())
        .sum();
    let total_gauge_histogram_series: usize = gauge_histogram_names
        .iter()
        .map(|n| data.gauge_histogram_labels(n).len())
        .sum();
    let total_series = total_counter_series
        + total_gauge_series
        + total_histogram_series
        + total_gauge_histogram_series;

    output.push_str("\nSUMMARY:\n");
    output.push_str("--------\n");
    output.push_str(&format!("Total unique metrics: {total_metrics}\n"));
    output.push_str(&format!("  Counters: {total_counters}\n"));
    output.push_str(&format!("  Gauges: {total_gauges}\n"));
    output.push_str(&format!("  Histograms: {total_histograms}\n"));
    if total_gauge_histograms > 0 {
        output.push_str(&format!("  Gauge histograms: {total_gauge_histograms}\n"));
    }
    output.push_str(&format!("\nTotal time series: {total_series}\n"));
    output.push_str(&format!("  Counter series: {total_counter_series}\n"));
    output.push_str(&format!("  Gauge series: {total_gauge_series}\n"));
    output.push_str(&format!("  Histogram series: {total_histogram_series}\n"));
    if total_gauge_histograms > 0 {
        output.push_str(&format!(
            "  Gauge histogram series: {total_gauge_histogram_series}\n"
        ));
    }
    output.push_str(&format!(
        "\nSampling interval: {}ms\n",
        data.interval() * 1000.0
    ));

    output.push_str("\n\nCOMMON QUERY PATTERNS:\n");
    output.push_str("----------------------\n");
    output.push_str(
        "Use the 'rezolus mcp query <file> <query>' command to execute these queries.\n\
         An example whose metric is not listed above fails on this recording.\n\n",
    );

    let groups = QUERY_EXAMPLES.iter().chain(std::iter::once(&(
        "Aggregation and filtering:",
        AGGREGATION,
    )));
    for (heading, examples) in groups {
        output.push_str(heading);
        output.push('\n');
        // Line up the descriptions within the group.
        let width = examples.iter().map(|(q, _)| q.len()).max().unwrap_or(0);
        for (query, what) in *examples {
            output.push_str(&format!("  {query:<width$} - {what}\n"));
        }
        output.push('\n');
    }

    output.push_str(
        "Note: Counter metrics track cumulative values, so use irate() to get per-second rates.\n",
    );
    output
        .push_str("      Gauges can be queried directly as they represent point-in-time values.\n");
    output.push_str("      Histograms require histogram_quantile() to extract percentiles.\n");
    output.push_str(
        "      A per-CPU cpu_usage rate over one interval can read a tick or a few (1/HZ s\n      \
         each) above 1: ticks are sometimes counted an interval late, and an earlier\n      \
         interval reads low by as much. Average over more intervals.\n",
    );
    output.push_str(
        "      When a query reads several hosts, a per-CPU query must also group by the\n      \
         label that tells them apart, or it adds the same CPU id of different hosts:\n      \
         sum by (id, host) (...), or sum by (id, node) (...).\n",
    );

    output
}

#[cfg(test)]
mod tests {
    /// A gauge histogram has its own section and counts in the summary.
    #[test]
    fn a_gauge_histogram_is_described() {
        use ::rez::fixtures::{map, snap_gauge_histogram, write_dendro, Finish, Source, ANCHOR};
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("gh.dendro");
        let rows = (0..3u64)
            .map(|i| {
                let ts = ANCHOR + i * 1_000_000_000;
                (snap_gauge_histogram(ts, "depth", "queue", 100), ts)
            })
            .collect();
        let source = Source {
            labels: map(&[("source", "rezolus")]),
            metadata: map(&[]),
            rows,
        };
        write_dendro(&path, &[source], None, Finish::Finalized);
        let readers = crate::rez_reader::RezReader::open_recordings(
            &path,
            metriken_storage::BufferPool::new(8 << 20),
        )
        .unwrap();
        let text = super::format_metrics_description(&readers[0].1, &[], &[], false);
        assert!(text.contains("GAUGE HISTOGRAMS"), "{text}");
        assert!(text.contains("• depth"), "{text}");
        assert!(text.contains("Gauge histograms: 1"), "{text}");
    }

    /// Every example query runs as written on the demo recording, which holds
    /// every metric they name, and returns at least one series with a finite
    /// point: none queries a counter as a gauge (the engine refuses a bare
    /// counter), and none names a metric the agent does not produce. The
    /// per-CPU example reads each CPU's busy fraction, between 0 and 1 but
    /// for a few late scheduler ticks.
    #[test]
    fn every_example_query_runs() {
        use metriken_query::{MetricsSource, QueryResult};
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("demo.dendro");
        std::fs::copy(
            concat!(env!("CARGO_MANIFEST_DIR"), "/site/viewer/data/demo.dendro"),
            &path,
        )
        .unwrap();
        let readers = crate::rez_reader::RezReader::open_recordings(
            &path,
            metriken_storage::BufferPool::new(64 << 20),
        )
        .unwrap();
        let reader = &readers[0].1;
        let (start, end) = reader.time_range().unwrap();
        let text = super::format_metrics_description(reader, &[], &[], false);
        let mut per_cpu_checked = false;
        for (_, examples) in super::QUERY_EXAMPLES {
            for (query, what) in *examples {
                assert!(
                    text.lines().any(|l| {
                        l.trim_start().starts_with(query) && l.ends_with(&format!(" - {what}"))
                    }),
                    "example {query:?} is not printed"
                );
                let result = reader
                    .query_range(query, start, end, 1.0)
                    .unwrap_or_else(|e| panic!("example {query:?} fails: {e}"));
                let QueryResult::Matrix { result, .. } = result else {
                    panic!("example {query:?} is not a range of series: {result:?}");
                };
                let finite: Vec<f64> = result
                    .iter()
                    .flat_map(|s| s.values.iter().map(|(_, v)| *v))
                    .filter(|v| v.is_finite())
                    .collect();
                assert!(!finite.is_empty(), "example {query:?} has no point");
                if *query == super::PER_CPU_EXAMPLE {
                    // demo.dendro: 8 CPUs at HZ=250, and late ticks of up to
                    // 3 x 4 ms on one CPU.
                    assert_eq!(result.len(), 8, "{query}");
                    let max = finite.iter().cloned().fold(f64::MIN, f64::max);
                    let min = finite.iter().cloned().fold(f64::MAX, f64::min);
                    assert!(min >= 0.0, "{query}: {min}");
                    assert!(
                        max > 1.0 && max < 1.0 + 3.0 * 0.004 + 1e-6,
                        "{query}: {max}"
                    );
                    per_cpu_checked = true;
                }
            }
        }
        assert!(per_cpu_checked, "the per-CPU example is not in the table");
    }
}
