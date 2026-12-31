//! The section template against the Rust section generators.
//!
//! Every section the template defines must render the same JSON as the
//! generator for that route, on every fixture catalog. The catalogs are a
//! real recording's metric set (`bench`), every metric a generator names
//! with two series each (`sink`), the same with one series each and with
//! every metric a gauge, a recording from before the renames (`legacy`), a
//! host with three GPUs from two vendors, two vendors' GPUs sharing
//! `id="0"`, GPUs with no `vendor` label or a non-integer `id`, an Intel GPU
//! with every engine class and an unknown one, devices with ids `"01"` and
//! `"1"`, a macOS recording, `bench` with the Linux filesystem, meminfo and
//! vmstat metrics it lacks (`linux`), an empty recording, and `sink` with
//! each named metric removed in turn, so every presence predicate is seen
//! both ways.
//!
//! Golden files under `tests/golden/` hold the generators' output for the
//! named catalogs, so the template stays checked once a generator is
//! removed. `REZOLUS_BLESS=1 cargo test -p dashboard section_template`
//! rewrites them from the generators.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::PathBuf;

use metriken_query::{MetricsSource, QueryError, QueryOptions, QueryResult};

use crate::dashboard::{DashboardContext, build_dashboard_context, generate_section};
use crate::section_template::SectionTemplate;

type Labels = BTreeMap<String, String>;

/// A metric catalog with no samples: what the generators and the template
/// read to decide what to show.
#[derive(Clone, Default)]
pub(crate) struct Catalog {
    counters: BTreeMap<String, Vec<Labels>>,
    gauges: BTreeMap<String, Vec<Labels>>,
    histograms: BTreeMap<String, Vec<Labels>>,
}

impl Catalog {
    /// Add a counter series per label set.
    pub(crate) fn counter(mut self, name: &str, series: &[&[(&str, &str)]]) -> Self {
        self.counters
            .insert(name.into(), series.iter().map(|s| labels(s)).collect());
        self
    }

    /// Add a gauge series per label set.
    pub(crate) fn gauge(mut self, name: &str, series: &[&[(&str, &str)]]) -> Self {
        self.gauges
            .insert(name.into(), series.iter().map(|s| labels(s)).collect());
        self
    }

    /// Add a histogram series per label set.
    pub(crate) fn histogram(mut self, name: &str, series: &[&[(&str, &str)]]) -> Self {
        self.histograms
            .insert(name.into(), series.iter().map(|s| labels(s)).collect());
        self
    }

    fn from_json(json: &str) -> Self {
        let mut doc: BTreeMap<String, BTreeMap<String, Vec<Labels>>> =
            serde_json::from_str(json).unwrap();
        Self {
            counters: doc.remove("counter").unwrap_or_default(),
            gauges: doc.remove("gauge").unwrap_or_default(),
            histograms: doc.remove("histogram").unwrap_or_default(),
        }
    }

    fn without(&self, name: &str) -> Self {
        let mut out = self.clone();
        out.counters.remove(name);
        out.gauges.remove(name);
        out.histograms.remove(name);
        out
    }

    /// Every metric reduced to its first series.
    fn single(&self) -> Self {
        let first = |m: &BTreeMap<String, Vec<Labels>>| {
            m.iter()
                .map(|(k, v)| (k.clone(), v.iter().take(1).cloned().collect()))
                .collect()
        };
        Self {
            counters: first(&self.counters),
            gauges: first(&self.gauges),
            histograms: first(&self.histograms),
        }
    }

    /// Every metric as a gauge, so a predicate on the metric type is seen
    /// false while the metric is present.
    fn as_gauges(&self) -> Self {
        let mut gauges = self.gauges.clone();
        gauges.extend(self.counters.clone());
        gauges.extend(self.histograms.clone());
        Self {
            gauges,
            ..Self::default()
        }
    }

    /// Every series without `key`, so a predicate on the label is seen
    /// false while the metrics are present.
    fn without_label(&self, key: &str) -> Self {
        let strip = |m: &BTreeMap<String, Vec<Labels>>| {
            m.iter()
                .map(|(k, v)| {
                    let v = v
                        .iter()
                        .map(|l| {
                            l.iter()
                                .filter(|(lk, _)| lk.as_str() != key)
                                .map(|(a, b)| (a.clone(), b.clone()))
                                .collect()
                        })
                        .collect();
                    (k.clone(), v)
                })
                .collect()
        };
        Self {
            counters: strip(&self.counters),
            gauges: strip(&self.gauges),
            histograms: strip(&self.histograms),
        }
    }

    /// Every series with `key="value"` added.
    fn with_label(&self, key: &str, value: &str) -> Self {
        let add = |m: &BTreeMap<String, Vec<Labels>>| {
            m.iter()
                .map(|(k, v)| {
                    let v = v
                        .iter()
                        .map(|l| {
                            let mut l = l.clone();
                            l.insert(key.to_string(), value.to_string());
                            l
                        })
                        .collect();
                    (k.clone(), v)
                })
                .collect()
        };
        Self {
            counters: add(&self.counters),
            gauges: add(&self.gauges),
            histograms: add(&self.histograms),
        }
    }

    fn rename(&mut self, from: &str, to: &str) {
        for m in [&mut self.counters, &mut self.gauges, &mut self.histograms] {
            if let Some(v) = m.remove(from) {
                m.insert(to.to_string(), v);
            }
        }
    }

    fn names(&self) -> BTreeSet<String> {
        self.counters
            .keys()
            .chain(self.gauges.keys())
            .chain(self.histograms.keys())
            .cloned()
            .collect()
    }
}

impl MetricsSource for Catalog {
    fn query_range_opts(
        &self,
        _: &str,
        _: f64,
        _: f64,
        _: f64,
        _: &QueryOptions,
    ) -> Result<QueryResult, QueryError> {
        Err(QueryError::Unsupported("catalog fixture".into()))
    }
    fn query(&self, _: &str, _: Option<f64>) -> Result<QueryResult, QueryError> {
        Err(QueryError::Unsupported("catalog fixture".into()))
    }
    fn columns(&self, _: &str) -> Result<HashSet<String>, QueryError> {
        Ok(HashSet::new())
    }
    fn time_range(&self) -> Option<(f64, f64)> {
        Some((1_700_000_000.0, 1_700_000_060.0))
    }
    fn time_range_ns(&self) -> Option<(u64, u64)> {
        Some((1_700_000_000_000_000_000, 1_700_000_060_000_000_000))
    }
    fn interval(&self) -> f64 {
        1.0
    }
    fn source(&self) -> String {
        "rezolus".into()
    }
    fn version(&self) -> String {
        "6.0.0".into()
    }
    fn filename(&self) -> Option<String> {
        None
    }
    fn metadata_get(&self, _: &str) -> Option<String> {
        None
    }
    fn file_metadata(&self) -> HashMap<String, String> {
        HashMap::new()
    }
    fn counter_names(&self) -> Vec<String> {
        self.counters.keys().cloned().collect()
    }
    fn gauge_names(&self) -> Vec<String> {
        self.gauges.keys().cloned().collect()
    }
    fn histogram_names(&self) -> Vec<String> {
        self.histograms.keys().cloned().collect()
    }
    fn counter_labels(&self, name: &str) -> Vec<Labels> {
        self.counters.get(name).cloned().unwrap_or_default()
    }
    fn gauge_labels(&self, name: &str) -> Vec<Labels> {
        self.gauges.get(name).cloned().unwrap_or_default()
    }
    fn histogram_labels(&self, name: &str) -> Vec<Labels> {
        self.histograms.get(name).cloned().unwrap_or_default()
    }
}

/// The generator sources, read for the metric names they mention.
const GENERATOR_SOURCES: &[&str] = &[
    include_str!("dashboard/blockio.rs"),
    include_str!("dashboard/cgroups.rs"),
    include_str!("dashboard/cpu.rs"),
    include_str!("dashboard/exceptions.rs"),
    include_str!("dashboard/ext4.rs"),
    include_str!("dashboard/filesystem.rs"),
    include_str!("dashboard/gpu.rs"),
    include_str!("dashboard/hw_sensors.rs"),
    include_str!("dashboard/memory.rs"),
    include_str!("dashboard/network.rs"),
    include_str!("dashboard/overview.rs"),
    include_str!("dashboard/rezolus.rs"),
    include_str!("dashboard/scheduler.rs"),
    include_str!("dashboard/softirq.rs"),
    include_str!("dashboard/syscall.rs"),
    include_str!("dashboard/xfs.rs"),
    include_str!("plot.rs"),
];

/// Every lowercase `a_b` token in a generator's string literals, plus the
/// names the CPU generator builds with `format!`. Over-inclusion is
/// harmless: a metric no generator reads changes nothing.
fn named_metrics() -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    for src in GENERATOR_SOURCES {
        for (i, literal) in src.split('"').enumerate() {
            if i % 2 == 0 {
                continue;
            }
            for token in
                literal.split(|c: char| !(c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_'))
            {
                if token.contains('_')
                    && token.starts_with(|c: char| c.is_ascii_lowercase())
                    && !token.ends_with('_')
                {
                    out.insert(token.to_string());
                }
            }
        }
    }
    for level in [1, 2, 3, 6, 7, 8, 9, 10] {
        out.insert(format!("core_c{level}_residency"));
        out.insert(format!("package_c{level}_residency"));
    }
    out
}

fn labels(pairs: &[(&str, &str)]) -> Labels {
    pairs
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect()
}

/// Every named metric, typed as in `bench` where it appears there and as a
/// counter otherwise, with two series that differ in every label a
/// generator splits on.
fn sink(bench: &Catalog) -> Catalog {
    let series = vec![
        labels(&[
            ("id", "0"),
            ("op", "read"),
            ("state", "user"),
            ("direction", "transmit"),
            ("mount", "/"),
            ("vendor", "nvidia"),
            ("engine_class", "render"),
            ("frequency", "actual"),
            ("sensor", "coretemp:native-0"),
            ("name", "coretemp temp1 native-0"),
            ("kind", "net_rx"),
            ("rail", "vdd"),
            ("isolated", "false"),
        ]),
        labels(&[
            ("id", "1"),
            ("op", "write"),
            ("state", "system"),
            ("direction", "receive"),
            ("mount", "/data"),
            ("vendor", "nvidia"),
            ("engine_class", "video"),
            ("frequency", "requested"),
            ("sensor", "coretemp:native-1"),
            ("name", "coretemp temp1 native-1"),
            ("kind", "timer"),
            ("rail", "soc"),
            ("isolated", "true"),
        ]),
    ];
    let mut out = Catalog::default();
    for name in named_metrics() {
        let target = if bench.gauges.contains_key(&name) {
            &mut out.gauges
        } else if bench.histograms.contains_key(&name) {
            &mut out.histograms
        } else {
            &mut out.counters
        };
        target.insert(name, series.clone());
    }
    out
}

/// The `bench` fixture with every series that has an `id` label repeated
/// for ids 0 to `n - 1`: a host with `n` CPUs (and as many of every other
/// device with an `id`).
pub(crate) fn bench_with_ids(n: usize) -> Catalog {
    with_ids(
        &Catalog::from_json(include_str!("../tests/fixtures/catalogs/bench.json")),
        n,
    )
}

/// `base` with every series that has an `id` label repeated for ids 0 to
/// `n - 1`.
pub(crate) fn with_ids(bench: &Catalog, n: usize) -> Catalog {
    let widen = |metrics: &BTreeMap<String, Vec<Labels>>| -> BTreeMap<String, Vec<Labels>> {
        metrics
            .iter()
            .map(|(name, series)| {
                let mut out = Vec::new();
                let mut seen = BTreeSet::new();
                for labels in series {
                    let mut base = labels.clone();
                    if base.remove("id").is_none() {
                        out.push(labels.clone());
                        continue;
                    }
                    if seen.insert(base.clone()) {
                        for i in 0..n {
                            let mut one = base.clone();
                            one.insert("id".to_string(), i.to_string());
                            out.push(one);
                        }
                    }
                }
                (name.clone(), out)
            })
            .collect()
    };
    Catalog {
        counters: widen(&bench.counters),
        gauges: widen(&bench.gauges),
        histograms: widen(&bench.histograms),
    }
}

/// `sink` built from the `bench` fixture: the largest catalog.
pub(crate) fn sink_catalog() -> Catalog {
    sink(&Catalog::from_json(include_str!(
        "../tests/fixtures/catalogs/bench.json"
    )))
}

fn legacy(bench: &Catalog) -> Catalog {
    let mut out = bench
        .without("network_host_bytes")
        .without("network_host_packets")
        .without("blockio_queue_latency")
        .without("blockio_total_latency");
    out.rename("blockio_device_latency", "blockio_latency");
    out
}

/// The CPU, memory, block IO, network and TCP series a macOS agent
/// publishes when it can read the TCP statistics. CPU usage is per CPU in
/// user and system; frequency is the aperf/mperf/tsc triple and power the
/// cores, per-core, GPU, DRAM and SoC-block energy counters. Memory has no
/// buffers, LRU lists, commit accounting or swap cache, and has the
/// macOS-only page classes and compressor. Block IO
/// has the storage driver's counters but no latency or size histograms.
/// Network has bytes and packets, and the macOS-only interface errors and
/// drops, but no network_drop. TCP has the tcp_mib,
/// tcp_retransmit and tcp_bytes counters but no tcp_packet_latency.
/// Filesystem has the space, inode and read-only gauges, and the macOS-only
/// per-volume use. Hardware sensors has temperature, power, voltage, current
/// and fan speed, but no fan PWM or cooling state, and the macOS-only thermal
/// pressure level.
fn macos() -> Catalog {
    let mut out = Catalog::default();
    for name in [
        "memory_total",
        "memory_free",
        "memory_available",
        "memory_cached",
        "memory_anon",
        "memory_swap_total",
        "memory_swap_free",
        "memory_purgeable",
        "memory_speculative",
        "memory_compressed",
        "memory_compressed_stored",
        "memory_wired",
        "cpu_cores",
        "thermal_pressure",
    ] {
        out.gauges.insert(name.into(), vec![labels(&[])]);
    }
    out.counters.insert(
        "cpu_usage".into(),
        ["0", "1"]
            .iter()
            .flat_map(|id| {
                ["user", "system"]
                    .iter()
                    .map(move |state| labels(&[("id", id), ("state", state)]))
            })
            .collect(),
    );
    for name in ["cpu_tsc", "cpu_aperf", "cpu_mperf", "cpu_core_energy"] {
        out.counters.insert(
            name.into(),
            vec![labels(&[("id", "0")]), labels(&[("id", "1")])],
        );
    }
    for name in ["cpu_cores_energy", "cpu_igpu_energy", "cpu_dram_energy"] {
        out.counters
            .insert(name.into(), vec![labels(&[("id", "0")])]);
    }
    out.counters.insert(
        "cpu_soc_energy".into(),
        vec![labels(&[("block", "ANE")]), labels(&[("block", "DISP")])],
    );
    for name in [
        "blockio_bytes",
        "blockio_operations",
        "blockio_driver_errors",
        "blockio_retries",
        "blockio_service_time",
    ] {
        out.counters.insert(
            name.into(),
            vec![labels(&[("op", "read")]), labels(&[("op", "write")])],
        );
    }
    for name in [
        "memory_page_faults",
        "memory_swap_in",
        "memory_swap_out",
        "memory_compressions",
        "memory_decompressions",
        "memory_pageins",
        "memory_pageouts",
        "tcp_retransmit",
        "tcp_segments_retransmitted",
        "tcp_delayed_acks",
        "tcp_rto_expirations",
        "tcp_checksum_errors",
        "tcp_input_errors",
    ] {
        out.counters.insert(name.into(), vec![labels(&[])]);
    }
    for name in [
        "filesystem_total",
        "filesystem_free",
        "filesystem_available",
        "filesystem_inodes_total",
        "filesystem_inodes_free",
        "filesystem_readonly",
        "filesystem_volume_used",
    ] {
        out.gauges.insert(
            name.into(),
            vec![
                labels(&[("mount", "/"), ("fstype", "apfs")]),
                labels(&[("mount", "/System/Volumes/Data"), ("fstype", "apfs")]),
            ],
        );
    }
    for name in [
        "network_bytes",
        "network_packets",
        "network_host_bytes",
        "network_host_packets",
        "network_interface_errors",
        "network_interface_drops",
        "tcp_bytes",
    ] {
        out.counters.insert(
            name.into(),
            vec![
                labels(&[("direction", "receive")]),
                labels(&[("direction", "transmit")]),
            ],
        );
    }
    for (name, sensors) in [
        (
            "sensor_temperature",
            &[
                ("TP1b", "PMU tdie1", "hid"),
                ("TN0n", "NAND CH0 temp", "hid"),
            ][..],
        ),
        (
            "sensor_power",
            &[("PDTR", "DC in", "smc"), ("PP0b", "PMU buck0", "smc")],
        ),
        (
            "sensor_voltage",
            &[("VD0R", "DC in", "smc"), ("VP0b", "PMU buck0", "smc")],
        ),
        (
            "sensor_current",
            &[("ID0R", "DC in", "smc"), ("IP0b", "PMU buck0", "smc")],
        ),
        (
            "sensor_fan_speed",
            &[("F0Ac", "fan 0", "smc"), ("F1Ac", "fan 1", "smc")],
        ),
    ] {
        out.gauges.insert(
            name.into(),
            sensors
                .iter()
                .map(|(sensor, n, source)| {
                    labels(&[("sensor", sensor), ("name", n), ("source", source)])
                })
                .collect(),
        );
    }
    out
}

/// The `bench` recording with the Linux filesystem sampler's metrics for an
/// ext4 root and an XFS data volume, a tmpfs, and the meminfo and vmstat
/// metrics that gate the tmpfs and page fault charts. The sections read only
/// whether each metric is present, so the labels and types follow the agent
/// but no test asserts them.
fn linux(bench: &Catalog) -> Catalog {
    let mut out = bench.clone();
    let ext4 = [
        ("mount", "/"),
        ("fstype", "ext4"),
        ("devnum", "259:2"),
        ("block_device", "nvme0n1p2"),
    ];
    let xfs = [
        ("mount", "/data"),
        ("fstype", "xfs"),
        ("devnum", "259:5"),
        ("block_device", "nvme1n1"),
    ];
    for name in [
        "filesystem_total",
        "filesystem_free",
        "filesystem_available",
        "filesystem_inodes_total",
        "filesystem_inodes_free",
        "filesystem_readonly",
    ] {
        out.gauges
            .insert(name.into(), vec![labels(&ext4), labels(&xfs)]);
    }
    out.gauges
        .insert("filesystem_errors".into(), vec![labels(&ext4)]);
    out.counters
        .insert("filesystem_written_bytes".into(), vec![labels(&ext4)]);
    let tmpfs = [
        ("mount", "/dev/shm"),
        ("fstype", "tmpfs"),
        ("devnum", "0:25"),
    ];
    for name in [
        "filesystem_tmpfs_used",
        "filesystem_tmpfs_size",
        "filesystem_tmpfs_inodes_used",
        "filesystem_tmpfs_inodes_total",
    ] {
        out.gauges.insert(name.into(), vec![labels(&tmpfs)]);
    }
    for name in ["memory_active", "memory_inactive"] {
        out.gauges.insert(
            name.into(),
            vec![labels(&[("kind", "anon")]), labels(&[("kind", "file")])],
        );
    }
    for name in ["memory_shmem", "memory_mapped"] {
        out.gauges.insert(name.into(), vec![labels(&[])]);
    }
    for name in ["memory_reclaim_scanned", "memory_reclaim_reclaimed"] {
        out.counters.insert(
            name.into(),
            vec![labels(&[("kind", "kswapd")]), labels(&[("kind", "direct")])],
        );
    }
    for name in [
        "memory_allocation_stalls",
        "memory_page_faults",
        "memory_major_page_faults",
        "memory_oom_kills",
    ] {
        out.counters.insert(name.into(), vec![labels(&[])]);
    }
    out
}

/// Two NVIDIA GPUs and an Intel iGPU that shares id 0 with one of them.
fn gpus() -> Catalog {
    let mut out = Catalog::default();
    let series = vec![
        labels(&[("id", "0"), ("vendor", "nvidia")]),
        labels(&[("id", "1"), ("vendor", "nvidia")]),
    ];
    for name in [
        "gpu_utilization",
        "gpu_memory",
        "gpu_temperature",
        "gpu_power_usage",
    ] {
        out.gauges.insert(name.into(), series.clone());
    }
    out.counters.insert(
        "gpu_engine_busy_time".into(),
        vec![
            labels(&[("id", "0"), ("vendor", "intel"), ("engine_class", "render")]),
            labels(&[("id", "0"), ("vendor", "intel"), ("engine_class", "video")]),
        ],
    );
    out.counters.insert(
        "gpu_frequency_sample".into(),
        vec![labels(&[
            ("id", "0"),
            ("vendor", "intel"),
            ("frequency", "actual"),
        ])],
    );
    out
}

/// An NVIDIA GPU and an Intel iGPU, both `id="0"`: two GPUs only when
/// counted by `(vendor, id)`.
fn gpus_sharing_an_id() -> Catalog {
    let mut out = Catalog::default();
    out.gauges.insert(
        "gpu_utilization".into(),
        vec![labels(&[("id", "0"), ("vendor", "nvidia")])],
    );
    out.counters.insert(
        "gpu_engine_busy_time".into(),
        vec![labels(&[
            ("id", "0"),
            ("vendor", "intel"),
            ("engine_class", "render"),
        ])],
    );
    out
}

/// Two GPUs from a sampler that sets no `vendor` label (as the Apple GPU
/// sampler does), so the selector lists entries without a vendor.
fn gpus_without_vendor() -> Catalog {
    let mut out = Catalog::default();
    out.gauges.insert(
        "gpu_utilization".into(),
        vec![labels(&[("id", "0")]), labels(&[("id", "1")])],
    );
    out
}

/// One GPU, plus a series whose `id` is not an integer and one with no
/// `id`. Counting either as a GPU would make this a multi-GPU host.
fn gpus_with_unparsed_id() -> Catalog {
    let mut out = Catalog::default();
    out.gauges.insert(
        "gpu_utilization".into(),
        vec![
            labels(&[("id", "0"), ("vendor", "nvidia")]),
            labels(&[("id", "gpu"), ("vendor", "nvidia")]),
        ],
    );
    out.gauges
        .insert("gpu_temperature".into(), vec![labels(&[("vendor", "amd")])]);
    out
}

/// An Intel GPU with an engine of every class the sampler names, plus one it
/// does not (`blitter`), so every class's subgroup is seen present and an
/// unknown class is seen ignored.
fn intel_all_engines() -> Catalog {
    let series: Vec<Labels> = [
        "compute",
        "render",
        "copy",
        "video",
        "video-enhance",
        "other",
        "blitter",
    ]
    .iter()
    .map(|class| labels(&[("id", "0"), ("vendor", "intel"), ("engine_class", class)]))
    .collect();
    let mut out = Catalog::default();
    out.counters.insert("gpu_engine_busy_time".into(), series);
    out.counters.insert(
        "gpu_frequency_sample".into(),
        vec![
            labels(&[("id", "0"), ("vendor", "intel"), ("frequency", "actual")]),
            labels(&[("id", "0"), ("vendor", "intel"), ("frequency", "requested")]),
        ],
    );
    out
}

/// An AMD APU read by `gpu_amd_sysfs`, whose rail and throttle metrics no
/// other sampler publishes.
fn amd_apu() -> Catalog {
    let amd =
        |label: (&'static str, &'static str)| labels(&[("id", "0"), ("vendor", "amd"), label]);
    let mut out = Catalog::default();
    out.gauges.insert(
        "gpu_clock".into(),
        ["graphics", "compute", "memory", "soc", "fabric"]
            .iter()
            .map(|clock| amd(("clock", clock)))
            .collect(),
    );
    out.gauges.insert(
        "gpu_rail_power".into(),
        vec![amd(("rail", "vdd")), amd(("rail", "soc"))],
    );
    out.gauges.insert(
        "gpu_throttle_status".into(),
        vec![labels(&[("id", "0"), ("vendor", "amd")])],
    );
    out
}

/// The video-engine metrics `gpu_nvidia` records on one NVIDIA GPU.
const NVIDIA_VIDEO: [&str; 8] = [
    "gpu_encoder_utilization",
    "gpu_decoder_utilization",
    "gpu_jpg_utilization",
    "gpu_ofa_utilization",
    "gpu_encoder_sessions",
    "gpu_encoder_fps_average",
    "gpu_encoder_latency_average",
    "gpu_video_utilization_sampling_period",
];

/// One NVIDIA GPU recording every video-engine metric.
fn nvidia_video() -> Catalog {
    let gpu = || labels(&[("id", "0"), ("vendor", "nvidia")]);
    let mut out = Catalog::default();
    out.gauges.insert("gpu_utilization".into(), vec![gpu()]);
    for name in NVIDIA_VIDEO {
        if name == "gpu_video_utilization_sampling_period" {
            out.gauges.insert(
                name.into(),
                ["encoder", "decoder", "jpg", "ofa"]
                    .iter()
                    .map(|engine| labels(&[("id", "0"), ("vendor", "nvidia"), ("engine", engine)]))
                    .collect(),
            );
        } else {
            out.gauges.insert(name.into(), vec![gpu()]);
        }
    }
    out
}

/// An EFA host read by `network_efa`: two devices with one port each, every
/// port and device counter the sampler publishes.
fn efa() -> Catalog {
    let mut out = Catalog::default();
    let ports: Vec<Labels> = ["rdmap0s27", "rdmap0s28"]
        .iter()
        .enumerate()
        .map(|(i, device)| labels(&[("id", &i.to_string()), ("device", device), ("port", "1")]))
        .collect();
    let devices: Vec<Labels> = ["rdmap0s27", "rdmap0s28"]
        .iter()
        .enumerate()
        .map(|(i, device)| labels(&[("id", &i.to_string()), ("device", device)]))
        .collect();
    for name in EFA_PORT_METRICS {
        out.counters.insert(name.to_string(), ports.clone());
    }
    for name in EFA_DEVICE_METRICS {
        out.counters.insert(name.to_string(), devices.clone());
    }
    out
}

/// Every port counter `network_efa` publishes (its `stats.rs`).
const EFA_PORT_METRICS: &[&str] = &[
    "network_efa_tx_bytes",
    "network_efa_tx_pkts",
    "network_efa_rx_bytes",
    "network_efa_rx_pkts",
    "network_efa_rx_drops",
    "network_efa_send_bytes",
    "network_efa_send_wrs",
    "network_efa_recv_bytes",
    "network_efa_recv_wrs",
    "network_efa_rdma_read_wrs",
    "network_efa_rdma_read_bytes",
    "network_efa_rdma_read_wr_err",
    "network_efa_rdma_read_resp_bytes",
    "network_efa_rdma_write_wrs",
    "network_efa_rdma_write_bytes",
    "network_efa_rdma_write_wr_err",
    "network_efa_rdma_write_recv_bytes",
    "network_efa_retrans_bytes",
    "network_efa_retrans_pkts",
    "network_efa_retrans_timeout_events",
    "network_efa_unresponsive_remote_events",
    "network_efa_impaired_remote_conn_events",
];

/// Every device counter `network_efa` publishes.
const EFA_DEVICE_METRICS: &[&str] = &[
    "network_efa_cmds_err",
    "network_efa_no_completion_cmds",
    "network_efa_alloc_pd_err",
    "network_efa_alloc_mr_err",
    "network_efa_alloc_ucontext_err",
    "network_efa_create_ah_err",
    "network_efa_create_cq_err",
    "network_efa_create_qp_err",
    "network_efa_get_dma_mr_err",
    "network_efa_mmap_err",
    "network_efa_reg_mr_err",
];

/// The checklist in `docs/principles.md` requires a test that the queries
/// name each metric a sampler adds.
#[test]
fn the_network_section_plots_every_metric_network_efa_adds() {
    let ctx = build_dashboard_context(None, &[], None, &[]);
    let json = render_generator(&efa(), "/network", &ctx);
    for name in EFA_PORT_METRICS {
        assert!(
            json.contains(&format!("sum by (device, port) (irate({name}[5m]))")),
            "{name} is not plotted per port"
        );
    }
    for name in EFA_DEVICE_METRICS {
        assert!(
            json.contains(&format!("sum by (device) (irate({name}[5m]))")),
            "{name} is not plotted per device"
        );
    }

    let other = render_generator(&Catalog::default(), "/network", &ctx);
    assert!(!other.contains("network_efa"));
    assert!(!other.contains("\"EFA\""));
}

/// GPUs and CPUs with ids `"01"` and `"1"`: one device where ids are
/// compared as integers, two where they are compared as strings.
fn non_canonical_ids() -> Catalog {
    let series = vec![
        labels(&[("id", "01"), ("vendor", "nvidia"), ("state", "user")]),
        labels(&[("id", "1"), ("vendor", "nvidia"), ("state", "user")]),
    ];
    let mut out = Catalog::default();
    for name in ["gpu_utilization", "gpu_memory", "gpu_power_usage"] {
        out.gauges.insert(name.into(), series.clone());
    }
    for name in [
        "cpu_usage",
        "cpu_cycles",
        "cpu_instructions",
        "scheduler_runqueue_wait",
    ] {
        out.counters.insert(name.into(), series.clone());
    }
    out
}

/// `bench`, which has no `cpu_instructions`, with DTLB misses added: the
/// dtlb and perf samplers are configured separately, so DTLB MPKI is hidden
/// while DTLB Misses is drawn.
fn dtlb_without_instructions(bench: &Catalog) -> Catalog {
    let mut out = bench.clone();
    out.counters
        .insert("cpu_dtlb_miss".into(), vec![labels(&[("id", "0")])]);
    out
}

fn named_catalogs() -> Vec<(&'static str, Catalog)> {
    let bench = Catalog::from_json(include_str!("../tests/fixtures/catalogs/bench.json"));
    let sink = sink(&bench);
    vec![
        ("bench", bench.clone()),
        ("bench-single", bench.single()),
        ("legacy", legacy(&bench)),
        ("sink", sink.clone()),
        ("sink-single", sink.single()),
        ("sink-gauges", sink.as_gauges()),
        // A recording from an agent that did not label hw_sensors channels
        // with `name`.
        ("sink-without-name", sink.without_label("name")),
        ("gpus", gpus()),
        ("gpus-sharing-an-id", gpus_sharing_an_id()),
        ("gpus-without-vendor", gpus_without_vendor()),
        ("gpus-with-unparsed-id", gpus_with_unparsed_id()),
        ("intel-all-engines", intel_all_engines()),
        ("amd-apu", amd_apu()),
        ("nvidia-video", nvidia_video()),
        ("efa", efa()),
        ("non-canonical-ids", non_canonical_ids()),
        ("macos", macos()),
        ("linux", linux(&bench)),
        (
            "dtlb-without-instructions",
            dtlb_without_instructions(&bench),
        ),
        ("empty", Catalog::default()),
    ]
}

fn template() -> SectionTemplate {
    SectionTemplate::parse(&crate::rezolus_template::json()).unwrap()
}

fn render_generator(data: &Catalog, route: &str, ctx: &DashboardContext) -> String {
    let view = generate_section(data, route, ctx).unwrap();
    serde_json::to_string_pretty(&view).unwrap()
}

fn render_template(
    t: &SectionTemplate,
    data: &Catalog,
    route: &str,
    ctx: &DashboardContext,
) -> String {
    let mut params = BTreeMap::new();
    if let Some(tq) = &ctx.throughput_query {
        params.insert("throughput".to_string(), tq.clone());
    }
    let view = t
        .expand(data, route, ctx.sections.clone(), &params)
        .unwrap_or_else(|e| panic!("{route}: {e}"))
        .unwrap_or_else(|| panic!("{route}: not in the template"));
    serde_json::to_string_pretty(&view).unwrap()
}

/// The contexts each section is rendered in: the default, and for the
/// overview one with a throughput KPI.
fn contexts() -> Vec<(&'static str, DashboardContext)> {
    let plain = build_dashboard_context(None, &[], None, &[]);
    let mut throughput = plain.clone();
    throughput.throughput_query = Some("sum(irate(requests[5m]))".to_string());
    vec![("", plain), ("throughput", throughput)]
}

fn routes(t: &SectionTemplate) -> Vec<String> {
    t.sections().into_iter().map(|s| s.route).collect()
}

fn golden_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/golden")
}

fn golden_name(catalog: &str, route: &str, ctx: &str) -> String {
    let route = route.trim_start_matches('/');
    if ctx.is_empty() {
        format!("{catalog}/{route}.json")
    } else {
        format!("{catalog}/{route}.{ctx}.json")
    }
}

/// The checklist in `docs/principles.md` requires a test that the queries
/// name each metric a sampler adds.
#[test]
fn the_gpu_section_plots_what_gpu_amd_sysfs_adds_on_an_apu_only() {
    let ctx = build_dashboard_context(None, &[], None, &[]);
    let apu = render_generator(&amd_apu(), "/gpu", &ctx);
    for name in [
        "gpu_rail_power{rail=\\\"vdd\\\"}",
        "gpu_rail_power{rail=\\\"soc\\\"}",
        "gpu_throttle_status",
        "gpu_clock{clock=\\\"soc\\\"}",
        "gpu_clock{clock=\\\"fabric\\\"}",
    ] {
        assert!(apu.contains(name), "{name} is not plotted");
    }

    let other = render_generator(&intel_all_engines(), "/gpu", &ctx);
    assert!(!other.contains("gpu_rail_power"));
}

/// The checklist in `docs/principles.md` requires a test that the queries
/// name each metric a sampler adds.
#[test]
fn the_gpu_section_plots_the_nvidia_video_engines_only_where_recorded() {
    let ctx = build_dashboard_context(None, &[], None, &[]);
    let video = render_generator(&nvidia_video(), "/gpu", &ctx);
    for name in NVIDIA_VIDEO {
        assert!(video.contains(name), "{name} is not plotted");
    }
    assert!(group_names(&video).contains(&"Video Engines".to_string()));

    let other = render_generator(&gpus(), "/gpu", &ctx);
    assert!(!group_names(&other).contains(&"Video Engines".to_string()));
}

/// The Video Engines group shows when any one of its gating metrics is
/// recorded, in the template as in the generator.
#[test]
fn the_video_engines_group_shows_with_any_one_engine_metric() {
    let t = template();
    let ctx = build_dashboard_context(None, &[], None, &[]);
    let gate = [
        "gpu_encoder_utilization",
        "gpu_decoder_utilization",
        "gpu_jpg_utilization",
        "gpu_ofa_utilization",
        "gpu_encoder_sessions",
    ];
    for keep in gate {
        let data = NVIDIA_VIDEO
            .iter()
            .filter(|m| **m != keep)
            .fold(nvidia_video(), |c, m| c.without(m));
        let generated = render_generator(&data, "/gpu", &ctx);
        assert!(
            group_names(&generated).contains(&"Video Engines".to_string()),
            "no Video Engines group with only {keep}"
        );
        assert_eq!(
            generated,
            render_template(&t, &data, "/gpu", &ctx),
            "{keep}"
        );
    }
}

#[test]
fn section_template_matches_the_generators() {
    let t = template();
    let mut failures = Vec::new();
    for (ctx_name, ctx) in contexts() {
        for route in routes(&t) {
            if !ctx_name.is_empty() && route != "/overview" {
                continue;
            }
            for (name, data) in named_catalogs() {
                let want = render_generator(&data, &route, &ctx);
                let got = render_template(&t, &data, &route, &ctx);
                if want != got {
                    failures.push(format!("{route} on {name} {ctx_name}"));
                }
            }
        }
    }
    assert!(
        failures.is_empty(),
        "template differs from the generator: {failures:#?}"
    );
}

/// Each named metric removed from `sink` in turn, so every predicate on a
/// metric's presence is seen false while the rest hold.
#[test]
fn section_template_matches_the_generators_with_each_metric_absent() {
    let t = template();
    let bench = Catalog::from_json(include_str!("../tests/fixtures/catalogs/bench.json"));
    let sink = sink(&bench);
    let ctx = build_dashboard_context(None, &[], None, &[]);
    let mut failures = BTreeMap::<String, Vec<String>>::new();
    for metric in sink.names() {
        let data = sink.without(&metric);
        for route in routes(&t) {
            if render_generator(&data, &route, &ctx) != render_template(&t, &data, &route, &ctx) {
                failures.entry(route).or_default().push(metric.clone());
            }
        }
    }
    assert!(
        failures.is_empty(),
        "template differs from the generator without: {failures:#?}"
    );
}

/// The group names of a rendered section.
fn group_names(json: &str) -> Vec<String> {
    let v: serde_json::Value = serde_json::from_str(json).unwrap();
    v["groups"]
        .as_array()
        .unwrap()
        .iter()
        .map(|g| g["name"].as_str().unwrap().to_string())
        .collect()
}

/// On a macOS recording the overview draws CPU, network traffic and block
/// IO, and none of the Linux-only charts.
#[test]
fn overview_on_macos_draws_only_what_a_mac_records() {
    let ctx = build_dashboard_context(None, &[], None, &[]);
    let json = render_generator(&macos(), "/overview", &ctx);
    assert_eq!(group_names(&json), ["CPU", "Network", "BlockIO"]);
    for query in [
        "\"tcp_packet_latency\"",
        "\"scheduler_runqueue_latency\"",
        "\"syscall_latency\"",
        "irate(syscall[",
        "irate(softirq[",
        "irate(softirq_time[",
    ] {
        assert!(!json.contains(query), "{query} in {json}");
    }
}

/// On a macOS recording the exceptions section draws only TCP Retransmits,
/// and nothing when the agent could not read the TCP statistics.
#[test]
fn exceptions_on_macos_draw_only_tcp_retransmits() {
    let ctx = build_dashboard_context(None, &[], None, &[]);
    let json = render_generator(&macos(), "/exceptions", &ctx);
    assert_eq!(group_names(&json), ["TCP"]);
    let json = render_generator(&macos().without("tcp_retransmit"), "/exceptions", &ctx);
    assert!(group_names(&json).is_empty(), "{json}");
}

/// A macOS recording without the TCP statistics has the interface errors
/// and drops but neither network_drop nor tcp_retransmit, so the network
/// section's Errors group has no Drops & Retransmits subgroup.
#[test]
fn network_on_macos_without_tcp_stats_matches_the_template() {
    let ctx = build_dashboard_context(None, &[], None, &[]);
    let data = macos().without("tcp_retransmit");
    let generated = render_generator(&data, "/network", &ctx);
    assert!(!generated.contains("Drops & Retransmits"), "{generated}");
    assert!(
        generated.contains("Interface Errors & Drops"),
        "{generated}"
    );
    assert_eq!(
        generated,
        render_template(&template(), &data, "/network", &ctx)
    );
}

/// A subgroup gated on any of several metrics, rendered with only one of
/// them present, so each alternative of the gate is seen alone. The
/// each-metric-absent test leaves the others present, which keeps the gate
/// true whichever one is removed.
#[test]
fn section_template_matches_the_generators_with_one_metric_of_each_any_gate() {
    let t = template();
    let ctx = build_dashboard_context(None, &[], None, &[]);
    let gates: [&[&str]; 2] = [
        &["memory_wired", "memory_purgeable", "memory_speculative"],
        &[
            "memory_compressed",
            "memory_compressed_stored",
            "memory_compressions",
        ],
    ];
    let mut failures = Vec::new();
    for gate in gates {
        for keep in gate {
            let data = gate
                .iter()
                .filter(|m| *m != keep)
                .fold(macos(), |c, m| c.without(m));
            if render_generator(&data, "/memory", &ctx)
                != render_template(&t, &data, "/memory", &ctx)
            {
                failures.push(*keep);
            }
        }
    }
    assert!(
        failures.is_empty(),
        "template differs from the generator with only: {failures:?}"
    );
}

#[test]
fn section_template_matches_the_golden_files() {
    let t = template();
    let bless = std::env::var_os("REZOLUS_BLESS").is_some();
    let mut failures = Vec::new();
    for (ctx_name, ctx) in contexts() {
        for route in routes(&t) {
            if !ctx_name.is_empty() && route != "/overview" {
                continue;
            }
            for (name, data) in named_catalogs() {
                let path = golden_dir().join(golden_name(name, &route, ctx_name));
                if bless {
                    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                    std::fs::write(&path, render_generator(&data, &route, &ctx) + "\n").unwrap();
                }
                let want = std::fs::read_to_string(&path)
                    .unwrap_or_else(|e| panic!("{}: {e}", path.display()));
                if want.trim_end() != render_template(&t, &data, &route, &ctx) {
                    failures.push(path.display().to_string());
                }
            }
        }
    }
    assert!(failures.is_empty(), "template differs from: {failures:#?}");
}

/// The template lists every section the generators do, in the same order,
/// so the navigation built from it is the navigation built from them.
#[test]
fn section_template_lists_the_generators_sections() {
    let from_template: Vec<(String, String)> = template()
        .sections()
        .into_iter()
        .map(|s| (s.name, s.route))
        .collect();
    let from_generators: Vec<(String, String)> = build_dashboard_context(None, &[], None, &[])
        .sections
        .into_iter()
        .map(|s| (s.name, s.route))
        .collect();
    assert_eq!(from_template, from_generators);
}

/// What the viewers render: the context `build_template_context` makes from
/// the embedded template, rendered with `render_section`, has the navigation
/// and every section's JSON of the generators' context, with and without a
/// service section and a throughput KPI.
#[test]
fn a_template_context_renders_what_the_generators_render() {
    use crate::dashboard::{SourceEntry, build_template_context, render_section};
    use crate::source_templates::embedded_dashboard_template;

    let ext: crate::ServiceExtension = serde_json::from_value(serde_json::json!({
        "service_name": "svc",
        "kpis": [{"role": "throughput", "title": "Requests", "query": "sum(irate(requests[5m]))", "type": "delta_counter", "denominator": true}],
    }))
    .unwrap();
    let services: &[&[(&str, &crate::ServiceExtension)]] = &[&[], &[("svc", &ext)]];
    let sources = [
        vec![],
        vec![SourceEntry {
            name: "rezolus".into(),
            is_rezolus: true,
        }],
        vec![SourceEntry {
            name: "app".into(),
            is_rezolus: false,
        }],
    ];
    let mut failures = Vec::new();
    for svc in services {
        for src in &sources {
            let want_ctx = build_dashboard_context(Some(7), svc, None, src);
            assert_eq!(want_ctx.throughput_query.is_some(), !svc.is_empty());
            let got_ctx =
                build_template_context(embedded_dashboard_template(), Some(7), svc, None, src);
            assert_eq!(
                serde_json::to_string(&want_ctx.sections).unwrap(),
                serde_json::to_string(&got_ctx.sections).unwrap(),
                "navigation, {} services, {} sources",
                svc.len(),
                src.len()
            );
            for (name, data) in named_catalogs() {
                for section in &want_ctx.sections {
                    let want = generate_section(&data, &section.route, &want_ctx)
                        .map(|v| serde_json::to_string(&v).unwrap());
                    let got = render_section(&data, &section.route, &got_ctx).map(|r| {
                        assert!(r.error.is_none(), "{}: {:?}", section.route, r.error);
                        serde_json::to_string(&r.view).unwrap()
                    });
                    if want != got {
                        failures.push(format!("{} on {name}", section.route));
                    }
                }
            }
        }
    }
    assert!(failures.is_empty(), "differs: {failures:#?}");
}

/// A template section that cannot be expanded renders as an empty view
/// carrying the reason, and the other sections render as usual. A route the
/// template does not have is a 404 even when a generator has it, and a
/// template section under `/service/` or `/source/` is neither listed nor
/// rendered.
#[test]
fn a_template_context_renders_the_templates_routes_only() {
    use crate::dashboard::{TEMPLATE_ERROR_KEY, build_template_context, render_section};
    use crate::section_template::TemplateErrorKind;

    let plot = |query: &str| {
        serde_json::json!({"name": "g", "id": "g", "subgroups": [{"plots": [
            {"kind": "gauge", "title": "t", "id": "p", "unit": "count", "query": query}
        ]}]})
    };
    let doc = serde_json::json!({
        "schema": 1,
        "params": ["throughput"],
        "sections": [
            {"name": "Fine", "route": "/fine", "groups": [plot("up")]},
            {"name": "Needs throughput", "route": "/needs", "groups": [plot("${throughput}")]},
            {"name": "Shadow", "route": "/service/svc", "groups": [plot("up")]},
            {"name": "Shadow source", "route": "/source/app", "groups": [plot("up")]},
            {"name": "About", "route": "/about", "groups": [plot("up")]},
            {"name": "Report", "route": "/report", "groups": [plot("up")]},
            {"name": "Deep", "route": "/a/b", "groups": [plot("up")]},
        ],
    });
    let template = std::sync::Arc::new(SectionTemplate::parse(&doc.to_string()).unwrap());
    let ctx = build_template_context(template, None, &[], None, &[]);
    let routes: Vec<&str> = ctx.sections.iter().map(|s| s.route.as_str()).collect();
    assert_eq!(routes, ["/fine", "/needs"]);

    let data = Catalog::default();
    let fine = render_section(&data, "/fine", &ctx).unwrap();
    assert!(fine.error.is_none());
    assert!(!fine.view.metadata.contains_key(TEMPLATE_ERROR_KEY));

    let needs = render_section(&data, "/needs", &ctx).unwrap();
    let error = needs.error.expect("an unset parameter");
    assert_eq!(error.kind(), TemplateErrorKind::UnsetParam);
    let json = serde_json::to_value(&needs.view).unwrap();
    assert_eq!(json["groups"], serde_json::json!([]));
    assert_eq!(json["metadata"][TEMPLATE_ERROR_KEY], error.to_string());
    assert_eq!(json["sections"].as_array().unwrap().len(), 2);

    // With the parameter set, it renders.
    let mut with = ctx.clone();
    with.throughput_query = Some("sum(irate(requests[5m]))".into());
    assert!(
        render_section(&data, "/needs", &with)
            .unwrap()
            .error
            .is_none()
    );

    assert!(render_section(&data, "/cpu", &ctx).is_none());
    assert!(render_section(&data, "/service/svc", &ctx).is_none());
    assert!(render_section(&data, "/source/app", &ctx).is_none());
    assert!(render_section(&data, "/about", &ctx).is_none());
    assert!(render_section(&data, "/report", &ctx).is_none());
    assert!(render_section(&data, "/a/b", &ctx).is_none());
}

#[test]
fn reserved_routes_are_the_frontends_and_deeper_ones() {
    use crate::dashboard::{CLIENT_ROUTES, is_reserved_route};
    for route in CLIENT_ROUTES {
        assert!(is_reserved_route(route), "{route}");
    }
    for route in [
        "/",
        "",
        "cpu",
        "/service/x",
        "/source/x",
        "/cpu/chart/p",
        "/a/b",
    ] {
        assert!(is_reserved_route(route), "{route}");
    }
    // Every section of the Rezolus template is shown.
    for section in template().sections() {
        assert!(!is_reserved_route(&section.route), "{}", section.route);
    }
    assert!(!is_reserved_route("/aboutx"));
}

/// `tcp_connect_latency` labeled by `outcome` gets the rate by outcome and
/// one latency chart per outcome class, in place of the single chart a
/// recording without the label gets.
#[test]
fn section_template_matches_the_generator_with_connect_outcomes() {
    let t = template();
    let ctx = build_dashboard_context(None, &[], None, &[]);
    let data = Catalog::from_json(include_str!("../tests/fixtures/catalogs/bench.json")).histogram(
        "tcp_connect_latency",
        &[
            &[("outcome", "established")],
            &[("outcome", "refused")],
            &[("outcome", "timeout")],
            &[("outcome", "error")],
            &[("outcome", "aborted")],
        ],
    );
    let json = render_generator(&data, "/network", &ctx);
    assert_eq!(json, render_template(&t, &data, "/network", &ctx));
    for query in [
        "sum by (outcome) (histogram_irate(tcp_connect_latency))",
        r#"tcp_connect_latency{outcome=\"established\"}"#,
        r#"tcp_connect_latency{outcome=\"refused\"}"#,
        r#"tcp_connect_latency{outcome=~\"timeout|error|aborted\"}"#,
    ] {
        assert!(json.contains(query), "{query} missing from {json}");
    }
    assert!(!json.contains(r#""tcp_connect_latency""#), "{json}");
}

/// The Housekeeping and Isolated CPUs subgroup is drawn only when some CPU is
/// labelled `isolated="true"`: a host whose CPUs are all `isolated="false"`
/// would draw a housekeeping plot that repeats Busy %, and a recording made
/// before the label has neither value.
#[test]
fn the_isolation_plots_need_an_isolated_cpu() {
    const SUBGROUP: &str = "Housekeeping and Isolated CPUs";
    let t = template();
    let bench = Catalog::from_json(include_str!("../tests/fixtures/catalogs/bench.json"));
    let ctx = build_dashboard_context(None, &[], None, &[]);
    let with_isolated = sink(&bench);
    let none_isolated = with_isolated
        .without_label("isolated")
        .with_label("isolated", "false");
    let unlabelled = with_isolated.without_label("isolated");
    for (name, data, shown) in [
        ("an isolated CPU", &with_isolated, true),
        ("no isolated CPU", &none_isolated, false),
        ("no label", &unlabelled, false),
    ] {
        for (renderer, json) in [
            ("generator", render_generator(data, "/cpu", &ctx)),
            ("template", render_template(&t, data, "/cpu", &ctx)),
        ] {
            assert_eq!(json.contains(SUBGROUP), shown, "{renderer} with {name}");
        }
    }
}

/// The checklist in `docs/principles.md` requires a test that the queries
/// name each metric a sampler adds: `cpu_bandwidth`'s host-wide throttle
/// duration histogram gets a latency chart in CPU Throttling on the
/// Exceptions page, and a recording without it gets none.
#[test]
fn the_exceptions_section_plots_the_throttle_duration_histogram() {
    let t = template();
    let ctx = build_dashboard_context(None, &[], None, &[]);
    let bench = Catalog::from_json(include_str!("../tests/fixtures/catalogs/bench.json"));
    let with = bench.clone().histogram("cpu_throttle_duration", &[&[]]);
    let json = render_generator(&with, "/exceptions", &ctx);
    assert_eq!(json, render_template(&t, &with, "/exceptions", &ctx));
    assert!(
        json.contains(r#""promql_query": "cpu_throttle_duration""#),
        "cpu_throttle_duration is not plotted: {json}"
    );

    let without = render_generator(&bench, "/exceptions", &ctx);
    assert!(!without.contains("cpu_throttle_duration"), "{without}");
}

/// Whether `query` scales by a nanosecond-to-second factor: divides by 1e9
/// (`/ 1000000000`, `/ 1e9`, `/ (1e9)`) or has `* 1e-9` after a value.
fn scales_by_a_billionth(query: &str) -> bool {
    let chars: Vec<char> = query.chars().collect();
    (0..chars.len()).any(|i| {
        let scale = match chars[i] {
            '/' => 1e9,
            '*' => 1e-9,
            _ => return false,
        };
        let literal: String = chars[i + 1..]
            .iter()
            .skip_while(|c| c.is_whitespace() || **c == '(')
            .take_while(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '+' | '-'))
            .filter(|c| **c != '_')
            .collect();
        literal
            .parse::<f64>()
            .is_ok_and(|v| (v - scale).abs() <= scale * 1e-9)
    })
}

/// Every query of a plot drawn with `unit_system: time` in a rendered view.
fn time_queries(view: &serde_json::Value, out: &mut Vec<String>) {
    match view {
        serde_json::Value::Object(map) => {
            if map
                .get("opts")
                .and_then(|o| o.get("format"))
                .and_then(|f| f.get("unit_system"))
                .is_some_and(|u| u == "time")
                || map.get("unit_system").is_some_and(|u| u == "time")
            {
                for key in ["promql_query", "promql_query_total", "query"] {
                    if let Some(q) = map.get(key).and_then(|q| q.as_str()) {
                        out.push(q.to_string());
                    }
                }
            }
            map.values().for_each(|v| time_queries(v, out));
        }
        serde_json::Value::Array(items) => items.iter().for_each(|v| time_queries(v, out)),
        _ => {}
    }
}

#[test]
fn scales_by_a_billionth_spots_each_spelling() {
    for q in [
        "max(clock_maximum_error) / 1000000000",
        "max(clock_maximum_error)/1e9",
        "x / (1e9)",
        "x / 1_000_000_000",
        "x / 1E+9",
        "x * 1e-9",
        "x * 0.000000001",
    ] {
        assert!(scales_by_a_billionth(q), "{q}");
    }
    for q in [
        "max(clock_maximum_error)",
        "sum(irate(a[5m])) / sum(irate(b[5m]))",
        "x / 1e6",
        "x / 10000000000",
        "x * 1e9",
    ] {
        assert!(!scales_by_a_billionth(q), "{q}");
    }
}

/// `Unit::Time` is nanoseconds (metriken-charts' `time` unit system has base
/// `ns`), and every Rezolus time metric is recorded in nanoseconds, so a time
/// plot that divides by 1e9 shows seconds as nanoseconds: 16 s reads 16 ns.
/// Checked on what the generators and the section template render, on the
/// section template itself (some of its plots need a label that no named
/// catalog has), and on the service templates' KPIs, whose `_seconds`
/// histograms the chart rescales from their stored unit instead.
#[test]
fn no_time_plot_converts_nanoseconds_to_seconds() {
    let t = template();
    let mut queries = Vec::new();
    for (_, ctx) in contexts() {
        for route in routes(&t) {
            for (_, data) in named_catalogs() {
                for json in [
                    render_generator(&data, &route, &ctx),
                    render_template(&t, &data, &route, &ctx),
                ] {
                    time_queries(&serde_json::from_str(&json).unwrap(), &mut queries);
                }
            }
        }
    }
    assert!(
        queries.iter().any(|q| q == "scheduler_runqueue_latency"),
        "the walk found no time plot"
    );
    time_queries(
        &serde_json::from_str(&crate::rezolus_template::json()).unwrap(),
        &mut queries,
    );
    assert!(
        queries
            .iter()
            .any(|q| q.contains("tcp_connect_latency{outcome=")),
        "the walk missed the section template's own plots"
    );
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("templates");
    for entry in std::fs::read_dir(&dir).unwrap() {
        let path = entry.unwrap().path();
        if path.extension().is_some_and(|e| e == "json") {
            let text = std::fs::read_to_string(&path).unwrap();
            time_queries(&serde_json::from_str(&text).unwrap(), &mut queries);
        }
    }
    assert!(
        queries
            .iter()
            .any(|q| q == "vllm_e2e_request_latency_seconds"),
        "the walk found no service template's time KPI"
    );
    let wrong: BTreeSet<&String> = queries
        .iter()
        .filter(|q| scales_by_a_billionth(q))
        .collect();
    assert!(
        wrong.is_empty(),
        "time plots whose query converts nanoseconds to seconds: {wrong:#?}"
    );
}
