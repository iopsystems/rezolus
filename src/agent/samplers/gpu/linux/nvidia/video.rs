//! What the NVIDIA video engines' NVML queries answered, mapped to gauge
//! values and to the startup line's names.
//!
//! The engines are NVENC (encoder), NVDEC (decoder), NVJPG (JPEG) and OFA
//! (optical flow). They are separate hardware from the SMs, so their work
//! does not show in `gpu_utilization`, which counts kernel residency.
//!
//! This file uses neither NVML nor metriken types, so that its tests build on
//! every platform: `gpu/mod.rs` also compiles it as a test module where the
//! Linux sampler is not built.

/// Nanoseconds in a microsecond. NVML reports sampling periods and encode
/// latency in microseconds; the agent records time in nanoseconds.
const NS_PER_US: i64 = 1_000;

/// The video-engine queries, in the order the startup line names them.
pub const ENCODER_UTILIZATION: &str = "encoder_utilization";
pub const DECODER_UTILIZATION: &str = "decoder_utilization";
pub const JPG_UTILIZATION: &str = "jpg_utilization";
pub const OFA_UTILIZATION: &str = "ofa_utilization";
pub const ENCODER_STATS: &str = "encoder_stats";

/// How an NVML query answered, as far as the startup line cares.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Answer {
    /// The query returned a value.
    Value,
    /// NVML returned `NOT_SUPPORTED` for this device.
    NotSupported,
    /// The driver's NVML library has no such function, so the query was not
    /// made. Only the JPEG and optical-flow queries, which the sampler looks
    /// up itself, can answer this way in practice.
    NoSymbol,
    /// Any other error. It is not named at startup: it may be transient, and
    /// the refresh leaves the metric absent for that sample either way.
    Failed,
}

/// The names the startup line gives for `answers`: a query NVML reported as
/// unsupported by its name, and one the driver library lacks by its name and
/// `(not in this driver)`.
pub fn unsupported_names(answers: &[(&'static str, Answer)]) -> Vec<String> {
    answers
        .iter()
        .filter_map(|(name, answer)| match answer {
            Answer::NotSupported => Some((*name).to_string()),
            Answer::NoSymbol => Some(format!("{name} (not in this driver)")),
            Answer::Value | Answer::Failed => None,
        })
        .collect()
}

/// One answer of a utilization query (`nvmlDeviceGet{Encoder,Decoder,Jpg,
/// Ofa}Utilization`): the percent of NVML's sampling period the engine was
/// busy, and that period in microseconds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Utilization {
    pub percent: u32,
    pub period_us: u32,
}

/// The gauge values for one utilization query: the percent, and the sampling
/// period in nanoseconds. Both are absent when the query gave no value, so an
/// unsupported or failed query is never recorded as an idle engine.
pub fn utilization_gauges(reading: Option<Utilization>) -> (Option<i64>, Option<i64>) {
    match reading {
        Some(u) => (Some(u.percent as i64), Some(u.period_us as i64 * NS_PER_US)),
        None => (None, None),
    }
}

/// One answer of `nvmlDeviceGetEncoderStats`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EncoderStats {
    /// Active encoder sessions.
    pub sessions: u32,
    /// The trailing average frames per second of all active sessions.
    pub average_fps: u32,
    /// The average encode latency, in microseconds.
    pub average_latency_us: u32,
}

/// The gauge values for `nvmlDeviceGetEncoderStats`: the session count, the
/// average FPS, and the average latency in nanoseconds.
///
/// NVML defines both averages over the active sessions and says nothing of
/// their value when there is none. With no session there is nothing to
/// average, so they are absent then, rather than a 0 that would read as a
/// measured stall; the session count of 0 is recorded and says why.
pub fn encoder_stats_gauges(reading: Option<EncoderStats>) -> [Option<i64>; 3] {
    match reading {
        None => [None, None, None],
        Some(s) if s.sessions == 0 => [Some(0), None, None],
        Some(s) => [
            Some(s.sessions as i64),
            Some(s.average_fps as i64),
            Some(s.average_latency_us as i64 * NS_PER_US),
        ],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_startup_line_names_unsupported_and_missing_queries_only() {
        let answers = [
            (ENCODER_UTILIZATION, Answer::NotSupported),
            (DECODER_UTILIZATION, Answer::Value),
            (JPG_UTILIZATION, Answer::NoSymbol),
            (OFA_UTILIZATION, Answer::Failed),
            (ENCODER_STATS, Answer::NotSupported),
        ];
        assert_eq!(
            unsupported_names(&answers),
            vec![
                "encoder_utilization".to_string(),
                "jpg_utilization (not in this driver)".to_string(),
                "encoder_stats".to_string(),
            ]
        );
    }

    #[test]
    fn a_utilization_maps_to_percent_and_a_period_in_nanoseconds() {
        assert_eq!(
            utilization_gauges(Some(Utilization {
                percent: 42,
                period_us: 166_667,
            })),
            (Some(42), Some(166_667_000))
        );
        // An idle engine that answered is a measured 0.
        assert_eq!(
            utilization_gauges(Some(Utilization {
                percent: 0,
                period_us: 1_000_000,
            })),
            (Some(0), Some(1_000_000_000))
        );
    }

    #[test]
    fn a_utilization_without_an_answer_is_absent_not_zero() {
        assert_eq!(utilization_gauges(None), (None, None));
    }

    #[test]
    fn encoder_stats_map_to_sessions_fps_and_latency_in_nanoseconds() {
        assert_eq!(
            encoder_stats_gauges(Some(EncoderStats {
                sessions: 3,
                average_fps: 60,
                average_latency_us: 1_250,
            })),
            [Some(3), Some(60), Some(1_250_000)]
        );
    }

    #[test]
    fn with_no_session_the_averages_are_absent() {
        assert_eq!(
            encoder_stats_gauges(Some(EncoderStats {
                sessions: 0,
                average_fps: 0,
                average_latency_us: 0,
            })),
            [Some(0), None, None]
        );
        assert_eq!(encoder_stats_gauges(None), [None, None, None]);
    }
}
