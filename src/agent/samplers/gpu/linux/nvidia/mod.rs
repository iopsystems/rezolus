const NAME: &str = "gpu_nvidia";

use crate::agent::*;

use metriken::GaugeGroup;
use nvml_wrapper::enum_wrappers::device::*;
use nvml_wrapper::enums::gpm::GpmMetricId;
use nvml_wrapper::error::NvmlError;
use nvml_wrapper::gpm::{gpm_metrics_get, GpmSample};
use nvml_wrapper::Nvml;
use tokio::sync::Mutex;

mod stats;
mod video;

use stats::*;
use video::Answer;

const KB: i64 = 1024;
const MB: i64 = 1024 * KB;
const MHZ: i64 = 1_000_000;

/// GaugeGroup's unset sentinel: a slot holding it is not published.
const UNSET: i64 = i64::MIN;

impl video::Slot for GaugeGroup {
    /// Set slot `id` to `value`, or leave it unpublished when there is none,
    /// so that a query which gave no value this time is absent from the
    /// snapshot rather than holding an earlier value.
    fn set_or_unset(&self, id: usize, value: Option<i64>) {
        self.set(id, value.unwrap_or(UNSET));
    }
}

/// The video-engine gauges, by what each holds.
static VIDEO_GAUGES: video::Gauges<'static, GaugeGroup> = video::Gauges {
    encoder_utilization: &GPU_ENCODER_UTILIZATION,
    encoder_sampling_period: &GPU_ENCODER_SAMPLING_PERIOD,
    decoder_utilization: &GPU_DECODER_UTILIZATION,
    decoder_sampling_period: &GPU_DECODER_SAMPLING_PERIOD,
    jpg_utilization: &GPU_JPG_UTILIZATION,
    jpg_sampling_period: &GPU_JPG_SAMPLING_PERIOD,
    ofa_utilization: &GPU_OFA_UTILIZATION,
    ofa_sampling_period: &GPU_OFA_SAMPLING_PERIOD,
    encoder_sessions: &GPU_ENCODER_SESSIONS,
    encoder_fps_average: &GPU_ENCODER_FPS_AVERAGE,
    encoder_latency_average: &GPU_ENCODER_LATENCY_AVERAGE,
};

/// Write GPU `id`'s video readings to every video gauge, unsetting each one
/// without a reading.
fn write_video(id: usize, readings: &video::Readings) {
    video::write(&VIDEO_GAUGES, id, readings);
}

/// Make the video queries for one GPU. The encoder queries are not made on
/// a GPU whose startup probe found no encoder.
fn read_video(nvml: &Nvml, device: &nvml_wrapper::Device<'_>, encoder: bool) -> video::Readings {
    video::Readings {
        encoder: if encoder {
            device.encoder_utilization().map(utilization).ok()
        } else {
            None
        },
        decoder: device.decoder_utilization().map(utilization).ok(),
        jpg: jpg_utilization(nvml, device).ok(),
        ofa: ofa_utilization(nvml, device).ok(),
        encoder_stats: if encoder {
            device.encoder_stats().map(encoder_stats).ok()
        } else {
            None
        },
    }
}

/// Whether the startup probe finds no encoder on `device`: every encoder
/// type `nvml-wrapper` knows (H.264 and HEVC) answers `NOT_SUPPORTED` to
/// `nvmlDeviceGetEncoderCapacity`.
fn no_encoder(device: &nvml_wrapper::Device<'_>) -> bool {
    video::encoder_absent(&[
        answer(&device.encoder_capacity(EncoderType::H264)),
        answer(&device.encoder_capacity(EncoderType::HEVC)),
    ])
}

fn utilization(info: nvml_wrapper::structs::device::UtilizationInfo) -> video::Utilization {
    video::Utilization {
        percent: info.utilization,
        period_us: info.sampling_period,
    }
}

fn encoder_stats(stats: nvml_wrapper::structs::device::EncoderStats) -> video::EncoderStats {
    video::EncoderStats {
        sessions: stats.session_count,
        average_fps: stats.average_fps,
        average_latency_us: stats.average_latency,
    }
}

fn answer<T>(result: &Result<T, NvmlError>) -> Answer {
    match result {
        Ok(_) => Answer::Value,
        Err(NvmlError::NotSupported) => Answer::NotSupported,
        Err(NvmlError::FailedToLoadSymbol(_)) => Answer::NoSymbol,
        Err(_) => Answer::Failed,
    }
}

/// Call one of NVML's utilization queries that `nvml-wrapper` 0.12.1 binds
/// (in `nvml-wrapper-sys`) but does not wrap: `nvmlDeviceGetJpgUtilization`
/// or `nvmlDeviceGetOfaUtilization`. The wrapper resolves every symbol when
/// NVML is loaded and keeps a missing one as an error, so a driver library
/// without the function answers `FailedToLoadSymbol` and nothing is called.
macro_rules! unwrapped_utilization {
    ($nvml:expr, $device:expr, $symbol:ident) => {
        nvml_wrapper::error::nvml_sym($nvml.lib().$symbol.as_ref()).and_then(|query| {
            let mut percent: std::os::raw::c_uint = 0;
            let mut period_us: std::os::raw::c_uint = 0;
            // SAFETY: `query` was resolved from the loaded NVML library,
            // which `$nvml` keeps loaded for the duration of the call, and
            // its type is nvml.h's `nvmlReturn_t (nvmlDevice_t, unsigned int
            // *utilization, unsigned int *samplingPeriodUs)`. The handle comes
            // from a live `Device` of that same `Nvml`, and both out-pointers
            // are to initialized locals that outlive the call. NVML writes
            // only through them.
            let code = unsafe { query($device.handle(), &mut percent, &mut period_us) };
            nvml_wrapper::error::nvml_try(code).map(|()| video::Utilization { percent, period_us })
        })
    };
}

fn jpg_utilization(
    nvml: &Nvml,
    device: &nvml_wrapper::Device<'_>,
) -> Result<video::Utilization, NvmlError> {
    unwrapped_utilization!(nvml, device, nvmlDeviceGetJpgUtilization)
}

fn ofa_utilization(
    nvml: &Nvml,
    device: &nvml_wrapper::Device<'_>,
) -> Result<video::Utilization, NvmlError> {
    unwrapped_utilization!(nvml, device, nvmlDeviceGetOfaUtilization)
}

fn init(config: Arc<Config>) -> SamplerResult {
    // Zero FIRST — see the equivalent comment in the AMD sampler. Here the
    // leak is via `?`: `Nvml::init()` failing on a host without the NVIDIA
    // driver (`libnvidia-ml.so.1` absent) returns before
    // `NvidiaInner::new` can set the real bound, leaving the group at
    // backing capacity and putting a phantom all-null `gpu_nvidia` table
    // into every archive.
    GPU_NVIDIA_ACQ.set_member_bound(0);

    if !config.enabled(NAME) {
        return Ok(None);
    }

    let inner = NvidiaInner::new().map_err(|e| match e {
        // No driver on this host: `libnvidia-ml.so.1` absent, the kernel module
        // not loaded, or NVML's library missing. That is a machine without an
        // NVIDIA GPU stack, not a fault — reporting it as failed makes every
        // GPU-less host look broken and, because a failed sampler exits
        // non-zero, fails `rezolus status` as a readiness probe. Any other NVML
        // error is a real failure and still reported as one.
        NvmlError::LibloadingError(_) | NvmlError::DriverNotLoaded | NvmlError::LibraryNotFound => {
            anyhow::Error::from(crate::agent::sampler_status::Unsupported(format!(
                "no NVIDIA driver on this host ({e})"
            )))
        }
        other => anyhow::Error::from(other),
    })?;

    Ok(Some(Box::new(Nvidia {
        inner: inner.into(),
    })))
}

#[distributed_slice(SAMPLERS)]
static SAMPLER_ENTRY: crate::agent::samplers::SamplerEntry = crate::agent::samplers::SamplerEntry {
    name: NAME,
    module: module_path!(),
    init,
};

struct Nvidia {
    inner: Mutex<NvidiaInner>,
}

#[async_trait]
impl Sampler for Nvidia {
    fn name(&self) -> &'static str {
        NAME
    }

    async fn refresh(&self) {
        let mut inner = self.inner.lock().await;
        let _ = inner.refresh().await;
    }
}

/// The queries `refresh_nvml` makes that `device` answers with
/// `NotSupported`, by name, and the video-engine queries the driver library
/// lacks. GPM is reported separately. The PCIe queries are left out on a
/// Tegra SoC, where the refresh does not make them.
fn unsupported_queries(
    nvml: &Nvml,
    device: &nvml_wrapper::Device<'_>,
    tegra_soc: bool,
    no_encoder: bool,
) -> Vec<String> {
    fn check<T>(name: &'static str, result: Result<T, NvmlError>, out: &mut Vec<&'static str>) {
        if matches!(result, Err(NvmlError::NotSupported)) {
            out.push(name);
        }
    }
    let mut out = Vec::new();
    check(
        "total_energy_consumption",
        device.total_energy_consumption(),
        &mut out,
    );
    check("power_usage", device.power_usage(), &mut out);
    check(
        "temperature(gpu)",
        device.temperature(TemperatureSensor::Gpu),
        &mut out,
    );
    if !tegra_soc {
        check(
            "pcie_throughput(receive)",
            device.pcie_throughput(PcieUtilCounter::Receive),
            &mut out,
        );
        check(
            "pcie_throughput(send)",
            device.pcie_throughput(PcieUtilCounter::Send),
            &mut out,
        );
        check(
            "current_pcie_link_width",
            device.current_pcie_link_width(),
            &mut out,
        );
        check(
            "current_pcie_link_gen",
            device.current_pcie_link_gen(),
            &mut out,
        );
    }
    check("memory_info", device.memory_info(), &mut out);
    check(
        "clock_info(graphics)",
        device.clock_info(Clock::Graphics),
        &mut out,
    );
    check("clock_info(sm)", device.clock_info(Clock::SM), &mut out);
    check(
        "clock_info(memory)",
        device.clock_info(Clock::Memory),
        &mut out,
    );
    check(
        "clock_info(video)",
        device.clock_info(Clock::Video),
        &mut out,
    );
    check("utilization_rates", device.utilization_rates(), &mut out);
    let mut out: Vec<String> = out.into_iter().map(String::from).collect();
    // Without an encoder the two encoder queries are not made; `startup_names`
    // names the encoder in their place, so the answer given here is unused.
    out.extend(video::startup_names(
        no_encoder,
        &[
            (
                video::ENCODER_UTILIZATION,
                if no_encoder {
                    Answer::Value
                } else {
                    answer(&device.encoder_utilization())
                },
            ),
            (
                video::DECODER_UTILIZATION,
                answer(&device.decoder_utilization()),
            ),
            (
                video::JPG_UTILIZATION,
                answer(&jpg_utilization(nvml, device)),
            ),
            (
                video::OFA_UTILIZATION,
                answer(&ofa_utilization(nvml, device)),
            ),
            (
                video::ENCODER_STATS,
                if no_encoder {
                    Answer::Value
                } else {
                    answer(&device.encoder_stats())
                },
            ),
        ],
    ));
    out
}

/// The startup line for GPU `id`, or `None` when it supports every query
/// and GPM.
fn unsupported_summary<S: AsRef<str>>(
    id: usize,
    unsupported: &[S],
    gpm_unsupported: bool,
) -> Option<String> {
    let mut names: Vec<&str> = unsupported.iter().map(AsRef::as_ref).collect();
    if gpm_unsupported {
        names.push("gpm");
    }
    if names.is_empty() {
        return None;
    }
    Some(format!("GPU {id} does not support: {}", names.join(", ")))
}

struct NvidiaInner {
    // SAFETY: gpm_samples must be declared before nvml so that samples are
    // dropped before the Nvml instance they reference. Rust drops struct
    // fields in declaration order.
    gpm_samples: Vec<Option<GpmSample<'static>>>,
    nvml: Nvml,
    devices: usize,
    gpm_supported: Vec<bool>,
    /// Whether this host is a Tegra SoC, whose integrated GPU NVML enumerates
    /// but only partly describes. Probed once at init — the device tree is
    /// fixed for the life of the process.
    tegra_soc: bool,
    /// Per GPU, whether the startup probe found an encoder (see
    /// `no_encoder`). Probed once at init.
    encoder: Vec<bool>,
}

impl NvidiaInner {
    pub fn new() -> Result<Self, NvmlError> {
        let nvml = Nvml::init()?;
        let devices = nvml.device_count()? as usize;

        // Real population, not backing capacity (MAX_GPUS). `nvml.device_count()`
        // enumerates devices densely — every index in `0..devices` is a real
        // GPU, and `refresh_nvml()`'s device loop indexes every metric group
        // by that same contiguous index — so a prefix bound is correct
        // (dense indexing, not the sparse metadata-presence mechanism). Set
        // once at init, before any snapshot walk reads it.
        GPU_NVIDIA_ACQ.set_member_bound(devices);

        let mut gpm_supported = vec![false; devices];

        for (id, slot) in gpm_supported.iter_mut().enumerate() {
            if let Ok(device) = nvml.device_by_index(id as _) {
                if let Ok(supported) = device.gpm_support() {
                    *slot = supported;
                }
            }
        }

        let gpm_samples = (0..devices).map(|_| None).collect();

        let tegra_soc = crate::common::is_tegra_soc();

        // A GPU that cannot be opened here is probed as having an encoder, so
        // its encoder queries are still made if it can be opened later.
        let encoder: Vec<bool> = (0..devices)
            .map(|id| {
                nvml.device_by_index(id as _)
                    .map(|device| !no_encoder(&device))
                    .unwrap_or(true)
            })
            .collect();

        // Name, once, the queries each device reports as NOT_SUPPORTED. The
        // refresh skips a failed query, so its metric has no value either
        // way; this line names the ones NVML reported as unsupported when the
        // agent started. A GPM support query that fails for another reason
        // (a driver older than the GPM API has no symbol for it) is logged as
        // that error, not as unsupported.
        for (id, has_encoder) in encoder.iter().enumerate() {
            if let Ok(device) = nvml.device_by_index(id as _) {
                let unsupported = unsupported_queries(&nvml, &device, tegra_soc, !has_encoder);
                let gpm = device.gpm_support();
                let gpm_unsupported = matches!(gpm, Ok(false) | Err(NvmlError::NotSupported));
                if let Err(e) = &gpm {
                    if !matches!(e, NvmlError::NotSupported) {
                        info!("{NAME}: GPU {id}: the GPM support query failed: {e}");
                    }
                }
                if let Some(line) = unsupported_summary(id, &unsupported, gpm_unsupported) {
                    info!("{NAME}: {line}");
                }
            }
        }

        Ok(Self {
            gpm_samples,
            nvml,
            devices,
            gpm_supported,
            tegra_soc,
            encoder,
        })
    }

    pub async fn refresh(&mut self) -> Result<(), std::io::Error> {
        self.refresh_nvml();
        Ok(())
    }

    // Acquisition-group bracket (principle 18): ONE group for the whole
    // device sweep — see `stats::GPU_NVIDIA_ACQ`'s doc comment for the
    // grounding/ruling (mirrors `gpu_amd_smi`). Every NVML/GPM call below is
    // independently fallible (a metric unsupported on a given GPU/driver, no
    // GPM sample pair yet on the first tick); that is normal partial
    // telemetry, not a failed read section, so the group always `finish()`es
    // once the device loop completes rather than needing a `discard()`
    // branch (contrast `drivehealth`, whose `read_all` can fail for every
    // drive at once).
    fn refresh_nvml(&mut self) {
        let guard = GPU_NVIDIA_ACQ.acquire();

        for id in 0..self.devices {
            if let Ok(device) = self.nvml.device_by_index(id as _) {
                /*
                 * energy
                 */

                if let Ok(v) = device.total_energy_consumption() {
                    GPU_ENERGY_CONSUMPTION.set(id, v as _);
                }

                /*
                 * power
                 */

                if let Ok(v) = device.power_usage() {
                    GPU_POWER_USAGE.set(id, v as _);
                }

                /*
                 * temperature
                 */

                if let Ok(v) = device.temperature(TemperatureSensor::Gpu) {
                    GPU_TEMPERATURE.set(id, v as _);
                }

                /*
                 * pcie link
                 */

                // A Tegra SoC's integrated GPU sits on the memory fabric,
                // not a PCIe link to the host, so nothing derived from such a
                // link is recorded there. That is a fact about the hardware,
                // not about any particular NVML build: the whole block is
                // gated on it rather than on which of these calls happens to
                // fail today.
                //
                // It matters because the failure modes differ and are not
                // stable. On a measured Tegra recording `pcie_throughput()`
                // returned an error every sample — no `gpu_pcie_throughput`
                // appears in any of its 3290 snapshots — so `if let Ok(..)`
                // alone would have sufficed. But the link queries below
                // *succeeded* on that same host, reporting gen 1 x1, a rate
                // no real NVIDIA GPU runs at, which the table turns into a
                // constant, fabricated 250 MiB/s. Relying on an error that
                // NVML is not contractually obliged to keep returning would
                // leave the first JetPack that answers `Ok(0)` silently
                // recording throughput for a link that does not exist.
                if !self.tegra_soc {
                    if let Ok(v) = device
                        .pcie_throughput(PcieUtilCounter::Receive)
                        .map(|v| v as i64 * KB)
                    {
                        GPU_PCIE_THROUGHPUT_RX.set(id, v);
                    }

                    if let Ok(v) = device
                        .pcie_throughput(PcieUtilCounter::Send)
                        .map(|v| v as i64 * KB)
                    {
                        GPU_PCIE_THROUGHPUT_TX.set(id, v);
                    }

                    if let Ok(link_width) = device.current_pcie_link_width() {
                        if let Ok(link_gen) = device.current_pcie_link_gen() {
                            let v = match link_gen {
                                1 => 250 * MB,
                                2 => 500 * MB,
                                3 => 984 * MB,
                                4 => 1970 * MB,
                                5 => 3940 * MB,
                                6 => 7560 * MB,
                                7 => 15130 * MB,
                                _ => 0,
                            };

                            if v > 0 {
                                let v = v * link_width as i64;
                                GPU_PCIE_BANDWIDTH.set(id, v as _);
                            }
                        }
                    }
                }

                /*
                 * memory
                 */

                if let Ok(memory_info) = device.memory_info() {
                    GPU_MEMORY_FREE.set(id, memory_info.free as _);
                    GPU_MEMORY_USED.set(id, memory_info.used as _);
                }

                /*
                 * clocks
                 */

                if let Ok(frequency) = device.clock_info(Clock::Graphics).map(|f| f as i64 * MHZ) {
                    GPU_CLOCK_GRAPHICS.set(id, frequency);
                }

                if let Ok(frequency) = device.clock_info(Clock::SM).map(|f| f as i64 * MHZ) {
                    GPU_CLOCK_COMPUTE.set(id, frequency);
                }

                if let Ok(frequency) = device.clock_info(Clock::Memory).map(|f| f as i64 * MHZ) {
                    GPU_CLOCK_MEMORY.set(id, frequency);
                }

                if let Ok(frequency) = device.clock_info(Clock::Video).map(|f| f as i64 * MHZ) {
                    GPU_CLOCK_VIDEO.set(id, frequency);
                }

                /*
                 * utilization
                 */

                // Both fields are recorded on every host, Tegra included. A
                // measured Tegra recording shows `.gpu` tracking a workload
                // cleanly — idle, ramp, a ~91% plateau, decay, idle, peaking
                // at 97 — so the reading is real there, not a placeholder.
                //
                // `.memory` read 0 for that whole run and is deliberately
                // *not* gated on the strength of it. NVML defines both fields
                // as duty cycles of *time*, not intensity: `.gpu` is the
                // percent of time at least one kernel was resident, `.memory`
                // the percent of time global memory was being read or
                // written. A compute-bound kernel whose working set stays in
                // cache or registers pins `.gpu` high while `.memory` rounds
                // to zero. The same recording bears that out — the GPU drew
                // *less* power during the 91% plateau (17.3 W) than while
                // idle (19.0 W), so the plateau was its lightest phase, and a
                // zero global-memory duty cycle there is the expected reading
                // rather than a broken counter.
                if let Ok(utilization) = device.utilization_rates() {
                    GPU_UTILIZATION.set(id, utilization.gpu as i64);
                    GPU_MEMORY_UTILIZATION.set(id, utilization.memory as i64);
                }

                /*
                 * video engines
                 */

                // Five NVML calls per GPU, three on a GPU without an encoder.
                // Each query that gives no value (NOT_SUPPORTED, a driver
                // without the JPEG or optical-flow symbol, any other error)
                // leaves its metrics absent for this sample; an engine that
                // answered 0 is recorded as 0. See `video.rs` for the mapping
                // and docs/metrics.md for what NVML cannot tell apart.
                write_video(id, &read_video(&self.nvml, &device, self.encoder[id]));

                /*
                 * GPM metrics (Hopper+)
                 */

                if self.gpm_supported[id] {
                    if let Ok(new_sample) = device.gpm_sample() {
                        // SAFETY: The sample borrows from self.nvml. We transmute
                        // the lifetime to 'static so we can store it in the struct.
                        // This is sound because gpm_samples is declared before nvml
                        // in the struct, so samples drop before nvml.
                        let new_sample: GpmSample<'static> =
                            unsafe { std::mem::transmute(new_sample) };

                        if let Some(prev_sample) = self.gpm_samples[id].as_ref() {
                            if let Ok(results) = gpm_metrics_get(
                                // SAFETY: transmuting &Nvml back to its true lifetime
                                // for the duration of this call. The reference is valid
                                // because self.nvml is alive.
                                unsafe { std::mem::transmute::<&Nvml, &Nvml>(&self.nvml) },
                                prev_sample,
                                &new_sample,
                                &[
                                    GpmMetricId::SmUtil,
                                    GpmMetricId::SmOccupancy,
                                    GpmMetricId::DramBwUtil,
                                    GpmMetricId::AnyTensorUtil,
                                    GpmMetricId::HmmaTensorUtil,
                                    GpmMetricId::ImmaTensorUtil,
                                    GpmMetricId::DfmaTensorUtil,
                                ],
                            ) {
                                for result in results.into_iter().flatten() {
                                    match result.metric_id {
                                        GpmMetricId::SmUtil => {
                                            GPU_SM_UTILIZATION.set(id, result.value as i64);
                                        }
                                        GpmMetricId::SmOccupancy => {
                                            GPU_SM_OCCUPANCY.set(id, result.value as i64);
                                        }
                                        GpmMetricId::DramBwUtil => {
                                            GPU_DRAM_BW_UTILIZATION.set(id, result.value as i64);
                                        }
                                        GpmMetricId::AnyTensorUtil => {
                                            GPU_TENSOR_UTILIZATION.set(id, result.value as i64);
                                        }
                                        GpmMetricId::HmmaTensorUtil => {
                                            GPU_TENSOR_UTILIZATION_HMMA
                                                .set(id, result.value as i64);
                                        }
                                        GpmMetricId::ImmaTensorUtil => {
                                            GPU_TENSOR_UTILIZATION_IMMA
                                                .set(id, result.value as i64);
                                        }
                                        GpmMetricId::DfmaTensorUtil => {
                                            GPU_TENSOR_UTILIZATION_DFMA
                                                .set(id, result.value as i64);
                                        }
                                        _ => {}
                                    }
                                }
                            }
                        }

                        self.gpm_samples[id] = Some(new_sample);
                    }
                }
            } else {
                // The GPU could not be opened (fallen off the bus, reset):
                // its video gauges are unset rather than repeating the last
                // reading under this refresh's window. The older metrics
                // above keep their last value.
                write_video(id, &video::Readings::NONE);
            }
        }

        guard.finish();
    }
}

#[cfg(test)]
mod tests {
    use super::stats::*;
    use super::{unsupported_summary, video, write_video};

    /// Every video gauge's slot `id`, read from the statics by name, in the
    /// order of `video::tests::DISTINCT`.
    fn video_slot(id: usize) -> Vec<Option<i64>> {
        [
            &GPU_ENCODER_UTILIZATION,
            &GPU_ENCODER_SAMPLING_PERIOD,
            &GPU_DECODER_UTILIZATION,
            &GPU_DECODER_SAMPLING_PERIOD,
            &GPU_JPG_UTILIZATION,
            &GPU_JPG_SAMPLING_PERIOD,
            &GPU_OFA_UTILIZATION,
            &GPU_OFA_SAMPLING_PERIOD,
            &GPU_ENCODER_SESSIONS,
            &GPU_ENCODER_FPS_AVERAGE,
            &GPU_ENCODER_LATENCY_AVERAGE,
        ]
        .iter()
        .map(|g| g.value(id))
        .collect()
    }

    // The only test that writes these statics, so it owns their slots.
    #[test]
    fn nvidia_video_readings_reach_their_gauges_and_a_lost_gpu_unsets_them() {
        write_video(1, &video::tests::distinct());
        assert_eq!(video_slot(1), video::tests::DISTINCT.map(Some).to_vec());
        assert_eq!(video_slot(0), vec![None; 11]);

        write_video(1, &video::Readings::NONE);
        assert_eq!(video_slot(1), vec![None; 11]);

        write_video(1, &video::tests::distinct());
        assert_eq!(video_slot(1), video::tests::DISTINCT.map(Some).to_vec());
    }

    #[test]
    fn the_startup_line_names_each_unsupported_query_and_gpm() {
        assert_eq!(
            unsupported_summary(0, &["memory_info", "clock_info(video)"], true).as_deref(),
            Some("GPU 0 does not support: memory_info, clock_info(video), gpm")
        );
        assert_eq!(
            unsupported_summary::<&str>(1, &[], true).as_deref(),
            Some("GPU 1 does not support: gpm")
        );
        assert_eq!(unsupported_summary::<&str>(2, &[], false), None);
    }
}
