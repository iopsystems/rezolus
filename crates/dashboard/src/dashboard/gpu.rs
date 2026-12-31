use crate::MetricsSource;
use crate::plot::*;

/// The metrics we probe for GPU presence / id enumeration.
///
/// `gpu_engine_busy_time` and `gpu_frequency_sample` are Intel's — an Intel host
/// publishes neither `gpu_utilization` nor (on an integrated GPU) `gpu_memory`,
/// so without them such a host would enumerate no GPUs at all and the per-device
/// charts and selector would never appear.
const GPU_PROBE_METRICS: &[&str] = &[
    "gpu_utilization",
    "gpu_memory",
    "gpu_temperature",
    "gpu_power_usage",
    "gpu_clock",
    "gpu_memory_utilization",
    "gpmu_clock",
    "gpu_engine_busy_time",
    "gpu_frequency_sample",
];

/// True iff the recording has more than one GPU. Per-device charts are
/// suppressed when this is false because they degenerate to the aggregate.
///
/// Counts distinct `(vendor, id)` pairs, not distinct ids: a host with an
/// NVIDIA card and an Intel iGPU has two GPUs that are both `id="0"`, and
/// counting ids alone would call that a single-GPU host and hide the
/// per-device charts that separate them.
fn has_multiple_gpus(data: &dyn MetricsSource) -> bool {
    gpu_entries(data).len() > 1
}

/// One GPU present in the recording, as the selector needs to address it.
///
/// `id` alone does not identify a GPU. Every vendor's sampler numbers its own
/// devices from 0 (NVML's device index, ROCm's, and for Intel the PMU discovery
/// order), so on a host with an NVIDIA card and an Intel iGPU there are two
/// distinct GPUs both labelled `id="0"`. Selecting on `id` alone matches both.
struct GpuEntry {
    id: i64,
    /// The `vendor` label, absent on a series that does not carry one.
    /// `None` means "match on id alone", which is correct when nothing else
    /// disambiguates.
    vendor: Option<String>,
}

/// The distinct GPUs present in the recording, sorted by vendor then id so the
/// selector's order is stable across runs.
fn gpu_entries(data: &dyn MetricsSource) -> Vec<GpuEntry> {
    let mut seen: std::collections::BTreeSet<(Option<String>, i64)> =
        std::collections::BTreeSet::new();

    for metric in GPU_PROBE_METRICS {
        // Read whole label sets rather than one key at a time: pairing a
        // vendor with an id requires seeing them on the same series.
        for labels in data
            .counter_labels(metric)
            .into_iter()
            .chain(data.gauge_labels(metric))
        {
            let Some(id) = labels.get("id").and_then(|v| v.parse::<i64>().ok()) else {
                continue;
            };
            seen.insert((labels.get("vendor").cloned(), id));
        }
    }

    seen.into_iter()
        .map(|(vendor, id)| GpuEntry { id, vendor })
        .collect()
}

pub fn generate(data: &dyn MetricsSource, sections: Vec<Section>) -> View {
    let mut view = View::new(data, sections);
    let multi_gpu = has_multiple_gpus(data);

    // Tell the frontend which GPUs exist so it can render the GPU selector
    // (a picker that filters the non-per-GPU charts to a subset, or the
    // aggregate). Only meaningful with more than one GPU.
    //
    // `gpus` carries the (vendor, id) pairs the selector must filter on; `ids`
    // is kept alongside it for older frontends, which read only that field.
    let entries = gpu_entries(data);
    if entries.len() > 1 {
        let mut ids: Vec<i64> = entries.iter().map(|g| g.id).collect();
        ids.sort_unstable();
        ids.dedup();

        let gpus: Vec<serde_json::Value> = entries
            .iter()
            .map(|g| match &g.vendor {
                Some(v) => serde_json::json!({ "id": g.id, "vendor": v }),
                None => serde_json::json!({ "id": g.id }),
            })
            .collect();

        view.metadata.insert(
            "gpu_selector".to_string(),
            serde_json::json!({ "enabled": true, "ids": ids, "gpus": gpus }),
        );
    }

    let mut utilization = Group::new("Utilization", "utilization");

    let gpu = utilization.subgroup("GPU Utilization");
    gpu.describe("Fraction of time the GPU has work scheduled, averaged and per-device.");
    if multi_gpu {
        gpu.plot_promql(
            Plot::gauge("GPU %", "gpu-pct", Unit::Percentage).percentage_range(),
            "avg(gpu_utilization) / 100".to_string(),
        );
        gpu.plot_promql(
            Plot::gauge("GPU % (Per-GPU)", "gpu-pct-per-gpu", Unit::Percentage)
                .percentage_range()
                .with_row_label("GPU")
                .with_style(ChartStyle::Heatmap),
            "sum by (id, vendor) (gpu_utilization) / 100".to_string(),
        );
    } else {
        gpu.plot_promql_full(
            Plot::gauge("GPU %", "gpu-pct", Unit::Percentage).percentage_range(),
            "avg(gpu_utilization) / 100".to_string(),
        );
    }

    let mem_ctrl = utilization.subgroup("Memory Controller");
    mem_ctrl.describe("Fraction of time the memory controller is servicing requests.");
    if multi_gpu {
        mem_ctrl.plot_promql(
            Plot::gauge("Memory Controller %", "mem-ctrl-pct", Unit::Percentage).percentage_range(),
            "avg(gpu_memory_utilization) / 100".to_string(),
        );
        mem_ctrl.plot_promql(
            Plot::gauge(
                "Memory Controller % (Per-GPU)",
                "mem-ctrl-pct-per-gpu",
                Unit::Percentage,
            )
            .percentage_range()
            .with_row_label("GPU")
            .with_style(ChartStyle::Heatmap),
            "sum by (id, vendor) (gpu_memory_utilization) / 100".to_string(),
        );
    } else {
        mem_ctrl.plot_promql_full(
            Plot::gauge("Memory Controller %", "mem-ctrl-pct", Unit::Percentage).percentage_range(),
            "avg(gpu_memory_utilization) / 100".to_string(),
        );
    }

    view.group(utilization);

    let mut activity = Group::new("Parallel Compute Activity", "activity");

    let tensor = activity.subgroup("Tensor Activity");
    tensor.describe("Tensor core utilization — how busy the matrix-math units are.");
    if multi_gpu {
        tensor.plot_promql(
            Plot::gauge("GPU Tensor Activity %", "gpu-tensor-act", Unit::Percentage)
                .percentage_range(),
            "avg(gpu_tensor_utilization{vendor=\"nvidia\"}) / 100".to_string(),
        );
        tensor.plot_promql(
            Plot::gauge(
                "GPU Tensor Activity % (Per-GPU)",
                "gpu-tensor-act-per-gpu",
                Unit::Percentage,
            )
            .percentage_range()
            .with_row_label("GPU")
            .with_style(ChartStyle::Heatmap),
            "sum by (id, vendor) (gpu_tensor_utilization{vendor=\"nvidia\"}) / 100".to_string(),
        );
    } else {
        tensor.plot_promql_full(
            Plot::gauge("GPU Tensor Activity %", "gpu-tensor-act", Unit::Percentage)
                .percentage_range(),
            "avg(gpu_tensor_utilization{vendor=\"nvidia\"}) / 100".to_string(),
        );
    }

    let sm = activity.subgroup("SM Activity & Occupancy");
    sm.describe("Streaming multiprocessor active time and warp occupancy — core indicators of compute efficiency.");
    if multi_gpu {
        sm.plot_promql(
            Plot::gauge("GPU SM Activity %", "gpu-sm-act", Unit::Percentage).percentage_range(),
            "avg(gpu_sm_utilization{vendor=\"nvidia\"}) / 100".to_string(),
        );
        sm.plot_promql(
            Plot::gauge(
                "GPU SM Activity % (Per-GPU)",
                "gpu-sm-act-per-gpu",
                Unit::Percentage,
            )
            .percentage_range()
            .with_row_label("GPU")
            .with_style(ChartStyle::Heatmap),
            "sum by (id, vendor) (gpu_sm_utilization{vendor=\"nvidia\"}) / 100".to_string(),
        );
        sm.plot_promql(
            Plot::gauge("GPU SM Occupancy %", "gpu-sm-ocp", Unit::Percentage).percentage_range(),
            "avg(gpu_sm_occupancy{vendor=\"nvidia\"}) / 100".to_string(),
        );
        sm.plot_promql(
            Plot::gauge(
                "GPU SM Occupancy % (Per-GPU)",
                "gpu-sm-ocp-per-gpu",
                Unit::Percentage,
            )
            .percentage_range()
            .with_row_label("GPU")
            .with_style(ChartStyle::Heatmap),
            "sum by (id, vendor) (gpu_sm_occupancy{vendor=\"nvidia\"}) / 100".to_string(),
        );
    } else {
        sm.plot_promql_full(
            Plot::gauge("GPU SM Activity %", "gpu-sm-act", Unit::Percentage).percentage_range(),
            "avg(gpu_sm_utilization{vendor=\"nvidia\"}) / 100".to_string(),
        );
        sm.plot_promql_full(
            Plot::gauge("GPU SM Occupancy %", "gpu-sm-ocp", Unit::Percentage).percentage_range(),
            "avg(gpu_sm_occupancy{vendor=\"nvidia\"}) / 100".to_string(),
        );
    }

    view.group(activity);

    let mut memory = Group::new("Memory", "memory");

    let capacity = memory.subgroup("Capacity");
    capacity
        .describe("Total GPU memory used and free across all devices, plus overall utilization.");
    capacity.plot_promql(
        Plot::gauge("Used", "mem-used", Unit::Bytes),
        "sum(gpu_memory{state=\"used\"})".to_string(),
    );
    capacity.plot_promql(
        Plot::gauge("Free", "mem-free", Unit::Bytes),
        "sum(gpu_memory{state=\"free\"})".to_string(),
    );
    capacity.plot_promql_full(
        Plot::gauge("Memory Utilization %", "mem-util-pct", Unit::Percentage).percentage_range(),
        "sum(gpu_memory{state=\"used\"}) / (sum(gpu_memory{state=\"used\"}) + sum(gpu_memory{state=\"free\"}))".to_string(),
    );

    if multi_gpu {
        let per_device = memory.subgroup("Per-Device Capacity");
        per_device.describe("Memory used and free broken out by GPU id.");
        per_device.plot_promql(
            Plot::gauge("Used (Per-GPU)", "mem-used-per-gpu", Unit::Bytes)
                .with_row_label("GPU")
                .with_style(ChartStyle::Heatmap),
            "sum by (id, vendor) (gpu_memory{state=\"used\"})".to_string(),
        );
        per_device.plot_promql(
            Plot::gauge("Free (Per-GPU)", "mem-free-per-gpu", Unit::Bytes)
                .with_row_label("GPU")
                .with_style(ChartStyle::Heatmap),
            "sum by (id, vendor) (gpu_memory{state=\"free\"})".to_string(),
        );
    }

    let dram_bw = memory.subgroup("DRAM Bandwidth");
    dram_bw.describe("Fraction of peak memory bandwidth in use.");
    if multi_gpu {
        dram_bw.plot_promql(
            Plot::gauge(
                "DRAM Bandwidth Utilization %",
                "gpu-dram-act",
                Unit::Percentage,
            )
            .percentage_range(),
            "avg(gpu_dram_bandwidth_utilization{vendor=\"nvidia\"}) / 100".to_string(),
        );
        dram_bw.plot_promql(
            Plot::gauge(
                "DRAM Bandwidth % (Per-GPU)",
                "gpu-dram-act-per-gpu",
                Unit::Percentage,
            )
            .percentage_range()
            .with_row_label("GPU")
            .with_style(ChartStyle::Heatmap),
            "sum by (id, vendor) (gpu_dram_bandwidth_utilization{vendor=\"nvidia\"}) / 100"
                .to_string(),
        );
    } else {
        dram_bw.plot_promql_full(
            Plot::gauge(
                "DRAM Bandwidth Utilization %",
                "gpu-dram-act",
                Unit::Percentage,
            )
            .percentage_range(),
            "avg(gpu_dram_bandwidth_utilization{vendor=\"nvidia\"}) / 100".to_string(),
        );
    }

    view.group(memory);

    let mut pcie = Group::new("PCIe", "pcie");

    let rx = pcie.subgroup("Receive");
    rx.describe("Host-to-GPU traffic over PCIe.");
    rx.plot_promql(
        Plot::gauge("Total Receive Rate", "pcie-rx-per-gpu", Unit::Datarate),
        "sum(gpu_pcie_throughput{direction=\"receive\"})".to_string(),
    );
    rx.plot_promql(
        Plot::gauge(
            "Receive Bandwidth Utilization %",
            "pcie-rx-util",
            Unit::Percentage,
        )
        .percentage_range(),
        "gpu_pcie_throughput{direction=\"receive\"} / ignoring(direction) gpu_pcie_bandwidth{vendor=\"nvidia\"}"
            .to_string(),
    );

    let tx = pcie.subgroup("Transmit");
    tx.describe("GPU-to-host traffic over PCIe.");
    tx.plot_promql(
        Plot::gauge("Total Transmit Rate", "pcie-tx-per-gpu", Unit::Datarate),
        "sum(gpu_pcie_throughput{direction=\"transmit\"})".to_string(),
    );
    tx.plot_promql(
        Plot::gauge(
            "Transmit Bandwidth Utilization %",
            "pcie-tx-util",
            Unit::Percentage,
        )
        .percentage_range(),
        "gpu_pcie_throughput{direction=\"transmit\"} / ignoring(direction) gpu_pcie_bandwidth{vendor=\"nvidia\"}"
            .to_string(),
    );

    let capacity = pcie.subgroup("Link Capacity");
    capacity.describe("Aggregate theoretical PCIe bandwidth available to all GPUs.");
    capacity.plot_promql_full(
        Plot::gauge("Bandwidth", "pcie-bandwidth", Unit::Datarate),
        "sum(gpu_pcie_bandwidth{vendor=\"nvidia\"})".to_string(),
    );

    view.group(pcie);

    let mut power = Group::new("Power", "power");

    let draw = power.subgroup("Power Draw");
    draw.describe(
        "Power consumption, total and per-GPU. An AMD APU reports its whole socket, \
         including the CPU cores.",
    );
    if multi_gpu {
        draw.plot_promql(
            Plot::gauge("Power (W)", "power-watts", Unit::Count).with_axis_label("Watts"),
            "sum(gpu_power_usage) / 1000".to_string(),
        );
        draw.plot_promql(
            Plot::gauge("Power (Per-GPU)", "power-watts-per-gpu", Unit::Count)
                .with_axis_label("Watts")
                .with_row_label("GPU")
                .with_style(ChartStyle::Heatmap),
            "sum by (id, vendor) (gpu_power_usage) / 1000".to_string(),
        );
    } else {
        draw.plot_promql_full(
            Plot::gauge("Power (W)", "power-watts", Unit::Count).with_axis_label("Watts"),
            "sum(gpu_power_usage) / 1000".to_string(),
        );
    }

    let energy = power.subgroup("Energy");
    energy.describe("Energy consumption rate derived from the accumulating GPU energy counter.");
    energy.plot_promql_full(
        Plot::counter("Energy Rate (W)", "energy-rate", Unit::Count).with_axis_label("Watts"),
        "sum(irate(gpu_energy_consumption[5m])) / 1000".to_string(),
    );

    view.group(power);

    let mut thermal = Group::new("Temperature", "temperature");

    let temps = thermal.subgroup("Temperatures");
    temps.describe("Per-device temperatures and the hottest GPU across the system.");
    // AMD reports multiple temperature sensors per GPU (edge/junction/memory).
    // Use max (not sum) when aggregating so each value is the hottest sensor
    // reading rather than a meaningless sum across sensors. The "Max" chart is
    // the single hottest sensor across all (selected) GPUs.
    if multi_gpu {
        temps.plot_promql(
            Plot::gauge("Temperature (Per-GPU)", "temp-per-gpu", Unit::Count)
                .with_axis_label("°C")
                .with_row_label("GPU")
                .with_style(ChartStyle::Heatmap),
            "max by (id, vendor) (gpu_temperature)".to_string(),
        );
        temps.plot_promql(
            Plot::gauge("Max (°C)", "temp-max", Unit::Count).with_axis_label("°C"),
            "max(gpu_temperature)".to_string(),
        );
    } else {
        temps.plot_promql_full(
            Plot::gauge("Max (°C)", "temp-max", Unit::Count).with_axis_label("°C"),
            "max(gpu_temperature)".to_string(),
        );
    }

    view.group(thermal);

    let mut clocks = Group::new("Clocks", "clocks");

    let freqs = clocks.subgroup("Clock Frequencies");
    freqs.describe(
        "Per-device clock speeds for graphics, memory, compute, video, SoC and data fabric.",
    );
    freqs.plot_promql(
        Plot::gauge("Graphics", "clock-graphics", Unit::Frequency),
        "sum by (id, vendor) (gpu_clock{clock=\"graphics\"})".to_string(),
    );
    freqs.plot_promql(
        Plot::gauge("Memory", "clock-memory", Unit::Frequency),
        "sum by (id, vendor) (gpu_clock{clock=\"memory\"})".to_string(),
    );
    freqs.plot_promql(
        Plot::gauge("Compute", "clock-compute", Unit::Frequency),
        "sum by (id, vendor) (gpu_clock{clock=\"compute\"})".to_string(),
    );
    freqs.plot_promql(
        Plot::gauge("Video", "clock-video", Unit::Frequency),
        "sum by (id, vendor) (gpu_clock{clock=\"video\"})".to_string(),
    );
    freqs.plot_promql(
        Plot::gauge("SoC", "clock-soc", Unit::Frequency),
        "sum by (id, vendor) (gpu_clock{clock=\"soc\"})".to_string(),
    );
    freqs.plot_promql(
        Plot::gauge("Data Fabric", "clock-fabric", Unit::Frequency),
        "sum by (id, vendor) (gpu_clock{clock=\"fabric\"})".to_string(),
    );

    view.group(clocks);

    nvidia_video(&mut view, data);
    amd_pmu(&mut view);
    amd_apu(&mut view, data);
    intel_pmu(&mut view, data);

    view
}

/// The metrics of the NVIDIA video engines (NVENC, NVDEC, NVJPG, OFA), from
/// the `gpu_nvidia` sampler. Absent on a host that records none of them.
const NVIDIA_VIDEO_METRICS: &[&str] = &[
    "gpu_encoder_utilization",
    "gpu_decoder_utilization",
    "gpu_jpg_utilization",
    "gpu_ofa_utilization",
    "gpu_encoder_sessions",
];

/// Video engine utilization and encoder sessions from the `gpu_nvidia`
/// sampler. The engines are separate hardware from the SMs, so their work
/// does not show in GPU Utilization.
fn nvidia_video(view: &mut View, data: &dyn MetricsSource) {
    if !NVIDIA_VIDEO_METRICS.iter().any(|m| has_metric(data, m)) {
        return;
    }

    let mut video = Group::new("Video Engines", "video");

    let engines = video.subgroup("Engine Utilization");
    engines.describe(
        "Percent of NVML's sampling period each video engine was busy. These engines are \
         separate from the SMs, so a GPU busy encoding or decoding can show 0% GPU \
         utilization. A GPU without an engine may still report 0% for it.",
    );
    for (title, id, metric) in [
        ("Encoder %", "video-encoder-pct", "gpu_encoder_utilization"),
        ("Decoder %", "video-decoder-pct", "gpu_decoder_utilization"),
        ("JPEG %", "video-jpg-pct", "gpu_jpg_utilization"),
        ("Optical Flow %", "video-ofa-pct", "gpu_ofa_utilization"),
    ] {
        engines.plot_promql(
            Plot::gauge(title, id, Unit::Percentage).percentage_range(),
            format!("sum by (id, vendor) ({metric}) / 100"),
        );
    }

    let sessions = video.subgroup("Encoder Sessions");
    sessions.describe(
        "Active encoder sessions, their average frame rate, and the average encode latency \
         NVML reports. The averages are absent while the session count is 0.",
    );
    sessions.plot_promql(
        Plot::gauge("Sessions", "video-encoder-sessions", Unit::Count),
        "sum by (id, vendor) (gpu_encoder_sessions)".to_string(),
    );
    sessions.plot_promql(
        Plot::gauge("Average FPS", "video-encoder-fps", Unit::Count).with_axis_label("frames/s"),
        "sum by (id, vendor) (gpu_encoder_fps_average)".to_string(),
    );
    sessions.plot_promql(
        Plot::gauge("Average Latency", "video-encoder-latency", Unit::Time),
        "sum by (id, vendor) (gpu_encoder_latency_average) / 1000000000".to_string(),
    );

    let period = video.subgroup("NVML Sampling Period");
    period.describe(
        "The period NVML computed each engine's utilization over. A period shorter than the \
         sampling interval leaves part of each interval unseen; a longer one repeats a reading.",
    );
    period.plot_promql(
        Plot::gauge("Sampling Period", "video-sampling-period", Unit::Time),
        "sum by (id, vendor, engine) (gpu_video_utilization_sampling_period) / 1000000000"
            .to_string(),
    );

    view.group(video);
}

/// Rail power and throttle status from the `gpu_amd_sysfs` sampler. Absent on
/// any other host, where the section would have nothing to show.
fn amd_apu(view: &mut View, data: &dyn MetricsSource) {
    if data.label_values("gpu_rail_power", "rail").is_empty() {
        return;
    }

    let mut apu = Group::new("AMD APU Rails and Throttling", "amd-apu");

    let rails = apu.subgroup("Rail Power");
    rails.describe("Power per rail. The VDD rail also carries loads other than graphics.");
    rails.plot_promql(
        Plot::gauge("VDD Rail (W)", "rail-power-vdd", Unit::Count).with_axis_label("Watts"),
        "sum by (id, vendor) (gpu_rail_power{rail=\"vdd\"}) / 1000".to_string(),
    );
    rails.plot_promql(
        Plot::gauge("SoC Rail (W)", "rail-power-soc", Unit::Count).with_axis_label("Watts"),
        "sum by (id, vendor) (gpu_rail_power{rail=\"soc\"}) / 1000".to_string(),
    );

    let throttle = apu.subgroup("Throttling");
    throttle.describe(
        "The firmware's throttle status bitmask, nonzero while a limit is active. A limit \
         shorter than the sampling interval can be missed. docs/metrics.md lists the bits.",
    );
    throttle.plot_promql(
        Plot::gauge("Throttle Status", "throttle-status", Unit::Count),
        "max by (id, vendor) (gpu_throttle_status)".to_string(),
    );

    view.group(apu);
}

/// AMD GPU hardware performance counters (the `gpu_amd_pmu` sampler) and the
/// metrics derived from them. These raw counters are monotonic, so rates are
/// taken with `rate()`. Only populated on AMD hosts; the charts are empty
/// otherwise. See `docs/amd_gpu_pmu_events.md`.
fn amd_pmu(view: &mut View) {
    let mut pmu = Group::new("AMD GPU Performance Counters", "amd-pmu");

    // ----- GPU busy / compute -----
    let busy = pmu.subgroup("Compute Activity");
    busy.describe(
        "GPU busy fraction and vector-ALU throughput, derived from GRBM and SQ hardware counters.",
    );
    // Average number of WGPs actively executing waves = rate(SQ_BUSY_CYCLES) /
    // rate(GRBM_COUNT). SQ_BUSY_CYCLES is summed per-WGP, so dividing by total
    // clocks gives the mean count of busy WGPs.
    busy.plot_promql(
        Plot::gauge("Active Workgroup Processors", "amd-active-wgp", Unit::Count)
            .with_axis_label("WGPs"),
        "sum(irate(gpmu_busy_cycles[5m])) / sum(irate(gpmu_clock[5m]))".to_string(),
    );
    busy.plot_promql(
        Plot::counter("VALU Instructions/s", "amd-valu-rate", Unit::Count)
            .with_axis_label("instr/s"),
        "sum(irate(gpmu_valu_instructions[5m]))".to_string(),
    );
    busy.plot_promql(
        Plot::counter("SALU Instructions/s", "amd-salu-rate", Unit::Count)
            .with_axis_label("instr/s"),
        "sum(irate(gpmu_salu_instructions[5m]))".to_string(),
    );
    busy.plot_promql(
        Plot::counter("LDS Instructions/s", "amd-lds-rate", Unit::Count).with_axis_label("instr/s"),
        "sum(irate(gpmu_lds_instructions[5m]))".to_string(),
    );
    // Estimated total instructions/s = VALU + SALU + LDS issue rates.
    busy.plot_promql(
        Plot::counter(
            "Estimated Total Instructions (VALU + LDS + SALU)",
            "amd-total-insts",
            Unit::Count,
        )
        .with_axis_label("instr/s"),
        "sum(irate(gpmu_valu_instructions[5m])) + sum(irate(gpmu_salu_instructions[5m])) \
         + sum(irate(gpmu_lds_instructions[5m]))"
            .to_string(),
    );
    busy.plot_promql(
        Plot::counter("Total Busy Cycles/s", "amd-total-busy-cycles", Unit::Count)
            .with_axis_label("cycles/s"),
        "sum(irate(gpmu_busy_cycles[5m]))".to_string(),
    );
    // Estimated IPC = estimated total instructions / total busy cycles.
    busy.plot_promql(
        Plot::gauge(
            "Estimated IPC (Estimated Total Instructions / Total Busy Cycles)",
            "amd-est-ipc",
            Unit::Count,
        )
        .with_axis_label("instr/cycle"),
        "(sum(irate(gpmu_valu_instructions[5m])) + sum(irate(gpmu_salu_instructions[5m])) \
         + sum(irate(gpmu_lds_instructions[5m]))) / sum(irate(gpmu_busy_cycles[5m]))"
            .to_string(),
    );
    busy.plot_promql(
        Plot::counter("Waves/s", "amd-waves-rate", Unit::Count).with_axis_label("waves/s"),
        "sum(irate(gpmu_waves[5m]))".to_string(),
    );
    // Estimated instructions per wave = estimated total instructions / waves.
    busy.plot_promql(
        Plot::gauge(
            "Estimated Instructions Per Wave (Estimated Total Instructions / Waves)",
            "amd-insts-per-wave",
            Unit::Count,
        )
        .with_axis_label("instr/wave"),
        "(sum(irate(gpmu_valu_instructions[5m])) + sum(irate(gpmu_salu_instructions[5m])) \
         + sum(irate(gpmu_lds_instructions[5m]))) / sum(irate(gpmu_waves[5m]))"
            .to_string(),
    );
    busy.plot_promql(
        Plot::gauge("Cycles Per Wave", "amd-cycles-per-wave", Unit::Count)
            .with_axis_label("cycles/wave"),
        "sum(irate(gpmu_busy_cycles[5m])) / sum(irate(gpmu_waves[5m]))".to_string(),
    );
    // Average resident waves per active WGP cycle = rate(SQ_WAVE_CYCLES) /
    // rate(SQ_BUSY_CYCLES). Both are per-WGP wave-cycle counters, so the ratio
    // is the mean number of waves in flight while a WGP is busy. Computed from
    // rates (not cumulative totals) so it stays correct as long as the
    // per-interval delta doesn't saturate the per-WGP 32-bit accumulator.
    busy.plot_promql(
        Plot::gauge(
            "Average Waves Per Workgroup Processors",
            "amd-waves-per-wgp",
            Unit::Count,
        )
        .with_axis_label("waves/active cycle"),
        "sum(irate(gpmu_wave_cycles[5m])) / sum(irate(gpmu_busy_cycles[5m]))".to_string(),
    );
    // Average resident waves per GPU = rate(SQ_WAVE_CYCLES) /
    // rate(GRBM_GUI_ACTIVE). Normalizes wave-cycles by GPU-active cycles instead
    // of WGP-busy cycles, giving the mean waves in flight across the whole GPU.
    busy.plot_promql(
        Plot::gauge("Average Waves Per GPU", "amd-waves-per-gpu", Unit::Count)
            .with_axis_label("waves/active cycle"),
        "sum(irate(gpmu_wave_cycles[5m])) / sum(irate(gpmu_active_clock[5m]))".to_string(),
    );

    // ----- Caches -----
    let caches = pmu.subgroup("Caches");
    caches.describe(
        "Instruction-cache and L2 cache hit rates, derived from SQC and GL2C hardware counters.",
    );
    caches.plot_promql(
        Plot::gauge(
            "Instruction Cache Hit %",
            "amd-icache-hit",
            Unit::Percentage,
        )
        .percentage_range(),
        "sum(irate(gpmu_icache_hits[5m])) / sum(irate(gpmu_icache_requests[5m]))".to_string(),
    );
    caches.plot_promql(
        Plot::gauge("L2 Cache Hit %", "amd-l2-hit", Unit::Percentage).percentage_range(),
        "sum(irate(gpmu_l2_hits[5m])) / (sum(irate(gpmu_l2_hits[5m])) + sum(irate(gpmu_l2_misses[5m])))"
            .to_string(),
    );

    // ----- Memory bandwidth -----
    // GL2C<->VRAM requests, weighted by transaction size. RDNA reads are
    // predominantly 128-byte, writes predominantly 64-byte cache-line bursts.
    let bw = pmu.subgroup("Memory Bandwidth");
    bw.describe(
        "L2<->VRAM bandwidth, derived from GL2C read/write request counters \
         (reads weighted 128B, writes 64B).",
    );
    bw.plot_promql(
        Plot::counter(
            "Estimated Read Bandwidth (VRAM Read Requests x 128B)",
            "amd-mem-read-bw",
            Unit::Datarate,
        ),
        "sum(irate(gpmu_vram_read_requests[5m])) * 128".to_string(),
    );
    bw.plot_promql(
        Plot::counter(
            "Estimated Write Bandwidth (VRAM Write Requests x 64B)",
            "amd-mem-write-bw",
            Unit::Datarate,
        ),
        "sum(irate(gpmu_vram_write_requests[5m])) * 64".to_string(),
    );
    bw.plot_promql(
        Plot::counter("VRAM Read Requests", "amd-vram-read-req", Unit::Count)
            .with_axis_label("requests/s"),
        "sum(irate(gpmu_vram_read_requests[5m]))".to_string(),
    );
    bw.plot_promql(
        Plot::counter("VRAM Write Requests", "amd-vram-write-req", Unit::Count)
            .with_axis_label("requests/s"),
        "sum(irate(gpmu_vram_write_requests[5m]))".to_string(),
    );

    view.group(pmu);
}

/// Intel GPU metrics from the i915/xe PMU (the `gpu_intel_pmu` sampler).
///
/// Only populated on Intel hosts; the charts are empty otherwise. See
/// `docs/metrics.md#gpu_intel_pmu`.
///
/// Both PMU families are **cumulative counters**, so everything here is a
/// `rate()`. Two consequences shape the queries below:
///
/// - Engine busy is cumulative nanoseconds, so `rate()` yields nanoseconds of
///   busy time per second — dividing by 1e9 gives the busy fraction, which is
///   what the percentage charts plot.
/// - The frequency events are a running sum of one MHz sample per driver tick,
///   accumulated only while the GT is awake. `rate()` recovers average MHz over
///   the interval; a raw reading carries no meaning without its predecessor.
///   The GT parking while idle is why these drop to zero rather than to an idle
///   clock.
///
/// `gpu_memory` is deliberately absent here: the Intel sampler publishes it
/// under the same vendor-neutral name and labels the AMD and NVIDIA samplers
/// use, so it already appears in the shared Memory group above. VRAM is
/// discrete-only — an integrated GPU has no device-local memory region and
/// publishes no such series.
/// The engine classes the Intel sampler labels, in the order they are shown.
///
/// These are the `engine_class` values `gpu/linux/intel/mod.rs` maps sysfs
/// engine names onto; `other` is its fallback for an unrecognised prefix.
const ENGINE_CLASSES: [(&str, &str); 6] = [
    ("compute", "Compute"),
    ("render", "Render"),
    ("copy", "Copy"),
    ("video", "Video"),
    ("video-enhance", "Video Enhance"),
    ("other", "Other"),
];

fn intel_pmu(view: &mut View, data: &dyn MetricsSource) {
    // Nothing to show without the sampler's own metrics. The per-class
    // subgroups are each gated on the classes present, but the Frequency
    // subgroup and the group itself were not — so an NVIDIA- or AMD-only
    // recording rendered an empty "Intel GPU Performance Counters" section.
    let has_intel = !data
        .label_values("gpu_engine_busy_time", "engine_class")
        .is_empty()
        || !data
            .label_values("gpu_frequency_sample", "frequency")
            .is_empty();

    if !has_intel {
        return;
    }

    let mut pmu = Group::new("Intel GPU Performance Counters", "intel-pmu");

    // ----- Engine occupancy, one subgroup per engine class -----
    //
    // The i915/xe PMU counts busy time per engine, and the engine classes do
    // very different jobs — a compute kernel, a blit, a video decode. Stacking
    // every class into one chart made them hard to read against each other and
    // buried the one that mattered for a given workload. Each class now gets
    // its own subgroup with two plots: the aggregate across the host, and the
    // same broken out per GPU.
    //
    // Only classes the recording actually contains are emitted, so an
    // integrated GPU (no compute engine) shows no empty compute section.
    for (class_name, title) in ENGINE_CLASSES {
        let query_all = format!(
            "sum(irate(gpu_engine_busy_time{{engine_class=\"{class_name}\", \
             vendor=\"intel\"}}[5m])) / 1000000000"
        );

        if !data
            .label_values("gpu_engine_busy_time", "engine_class")
            .contains(class_name)
        {
            continue;
        }

        let engines = pmu.subgroup(title);
        engines.describe(format!(
            "Fraction of wall time the {class_name} engine(s) spent executing work, from the \
             i915/xe PMU. This is occupancy, not efficiency: an engine at 100% had work queued, \
             which does not mean the execution units were saturated — read it alongside the \
             frequency charts. Summing several engines of one class can exceed 100%, since they \
             run concurrently."
        ));

        engines.plot_promql(
            Plot::gauge(
                format!("{title} Busy %"),
                format!("intel-{class_name}-pct"),
                Unit::Percentage,
            ),
            query_all,
        );

        engines.plot_promql(
            Plot::gauge(
                format!("{title} Busy % (Per-GPU)"),
                format!("intel-{class_name}-pct-per-gpu"),
                Unit::Percentage,
            )
            .with_row_label("GPU")
            .with_style(ChartStyle::Heatmap),
            format!(
                "sum by (id, vendor) (irate(gpu_engine_busy_time{{engine_class=\"{class_name}\", \
                 vendor=\"intel\"}}[5m])) / 1000000000"
            ),
        );
    }

    // ----- Frequency -----
    let freq = pmu.subgroup("Frequency");
    freq.describe(
        "Average GPU frequency over each interval, recovered from the PMU's cumulative sum of \
         per-tick MHz samples. Requested is what the driver asked for; actual is what the \
         hardware delivered — a persistent gap between them means the GPU is being held back \
         (thermal, power or voltage limits). Both fall to zero when the GT parks, because the \
         driver stops sampling rather than because the clock reached zero.",
    );
    freq.plot_promql(
        Plot::gauge("Actual", "intel-freq-actual", Unit::Frequency),
        "sum by (id, vendor) (irate(gpu_frequency_sample{frequency=\"actual\", vendor=\"intel\"}[5m])) * 1000000"
            .to_string(),
    );
    freq.plot_promql(
        Plot::gauge("Requested", "intel-freq-requested", Unit::Frequency),
        "sum by (id, vendor) (irate(gpu_frequency_sample{frequency=\"requested\", vendor=\"intel\"}[5m])) * 1000000"
            .to_string(),
    );

    view.group(pmu);
}
