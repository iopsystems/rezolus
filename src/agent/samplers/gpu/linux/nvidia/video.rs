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

/// What the startup line names in place of the encoder queries on a GPU whose
/// startup probe found no encoder (see [`encoder_absent`]).
pub const NO_ENCODER: &str = "encoder (no H.264 or HEVC encoder)";

/// How an NVML query answered.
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

/// Whether the startup probe found no encoder: every encoder type
/// `nvmlDeviceGetEncoderCapacity` was asked about answered `NOT_SUPPORTED`,
/// which `nvml.h` documents as the device not supporting that type. Any
/// other answer (a value, including a capacity of 0, or an error) does not
/// count as absent, and no answers at all is not absent either.
pub fn encoder_absent(capacities: &[Answer]) -> bool {
    !capacities.is_empty() && capacities.iter().all(|a| *a == Answer::NotSupported)
}

/// The names the startup line gives for the video queries: those of
/// [`unsupported_names`], except that on a GPU without an encoder the two
/// encoder queries, which the sampler does not make, are named once as
/// [`NO_ENCODER`].
pub fn startup_names(no_encoder: bool, answers: &[(&'static str, Answer)]) -> Vec<String> {
    if !no_encoder {
        return unsupported_names(answers);
    }
    let rest: Vec<(&'static str, Answer)> = answers
        .iter()
        .copied()
        .filter(|(name, _)| *name != ENCODER_UTILIZATION && *name != ENCODER_STATS)
        .collect();
    let mut names = vec![NO_ENCODER.to_string()];
    names.extend(unsupported_names(&rest));
    names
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
/// NVML defines the average FPS over all active sessions, and does not say
/// what the average latency covers or what either reads with no session.
/// Both are absent when the session count is 0.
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

/// What the video queries of one refresh gave for one GPU. `None` is a query
/// that gave no value, was not made, or a GPU that could not be opened.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Readings {
    pub encoder: Option<Utilization>,
    pub decoder: Option<Utilization>,
    pub jpg: Option<Utilization>,
    pub ofa: Option<Utilization>,
    pub encoder_stats: Option<EncoderStats>,
}

impl Readings {
    /// Every query without a value: what a GPU that cannot be opened gives.
    pub const NONE: Readings = Readings {
        encoder: None,
        decoder: None,
        jpg: None,
        ofa: None,
        encoder_stats: None,
    };
}

/// A per-GPU gauge: set slot `id` to a value, or leave it unpublished.
pub trait Slot {
    fn set_or_unset(&self, id: usize, value: Option<i64>);
}

/// The eleven gauges the video queries write, by what each holds.
pub struct Gauges<'a, G> {
    pub encoder_utilization: &'a G,
    pub encoder_sampling_period: &'a G,
    pub decoder_utilization: &'a G,
    pub decoder_sampling_period: &'a G,
    pub jpg_utilization: &'a G,
    pub jpg_sampling_period: &'a G,
    pub ofa_utilization: &'a G,
    pub ofa_sampling_period: &'a G,
    pub encoder_sessions: &'a G,
    pub encoder_fps_average: &'a G,
    pub encoder_latency_average: &'a G,
}

/// Write one GPU's readings to every one of `gauges`' slot `id`: a value
/// where its query gave one, unset everywhere else, so that nothing from an
/// earlier refresh is left standing.
pub fn write<G: Slot>(gauges: &Gauges<'_, G>, id: usize, readings: &Readings) {
    for (reading, percent, period) in [
        (
            readings.encoder,
            gauges.encoder_utilization,
            gauges.encoder_sampling_period,
        ),
        (
            readings.decoder,
            gauges.decoder_utilization,
            gauges.decoder_sampling_period,
        ),
        (
            readings.jpg,
            gauges.jpg_utilization,
            gauges.jpg_sampling_period,
        ),
        (
            readings.ofa,
            gauges.ofa_utilization,
            gauges.ofa_sampling_period,
        ),
    ] {
        let (p, s) = utilization_gauges(reading);
        percent.set_or_unset(id, p);
        period.set_or_unset(id, s);
    }
    let [sessions, fps, latency] = encoder_stats_gauges(readings.encoder_stats);
    gauges.encoder_sessions.set_or_unset(id, sessions);
    gauges.encoder_fps_average.set_or_unset(id, fps);
    gauges.encoder_latency_average.set_or_unset(id, latency);
}

#[cfg(test)]
pub(crate) mod tests {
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

    #[test]
    fn the_encoder_is_absent_only_when_every_type_is_not_supported() {
        use Answer::*;
        assert!(encoder_absent(&[NotSupported, NotSupported]));
        // A capacity of 0 is a value, not an absent encoder.
        assert!(!encoder_absent(&[NotSupported, Value]));
        assert!(!encoder_absent(&[Value, Value]));
        // An error is not documented as absence.
        assert!(!encoder_absent(&[NotSupported, Failed]));
        assert!(!encoder_absent(&[NotSupported, NoSymbol]));
        assert!(!encoder_absent(&[]));
    }

    #[test]
    fn without_an_encoder_the_startup_line_names_it_once() {
        let answers = [
            (ENCODER_UTILIZATION, Answer::NotSupported),
            (DECODER_UTILIZATION, Answer::Value),
            (JPG_UTILIZATION, Answer::NotSupported),
            (OFA_UTILIZATION, Answer::Value),
            (ENCODER_STATS, Answer::Value),
        ];
        assert_eq!(
            startup_names(true, &answers),
            vec![NO_ENCODER.to_string(), "jpg_utilization".to_string()]
        );
        assert_eq!(
            startup_names(false, &answers),
            vec![
                "encoder_utilization".to_string(),
                "jpg_utilization".to_string()
            ]
        );
    }

    /// Eleven per-GPU slots with a distinct sentinel each, so a test can tell
    /// which gauge got which value.
    struct Fake(std::cell::RefCell<[Option<i64>; 2]>);

    impl Slot for Fake {
        fn set_or_unset(&self, id: usize, value: Option<i64>) {
            self.0.borrow_mut()[id] = value;
        }
    }

    fn fakes() -> [Fake; 11] {
        std::array::from_fn(|_| Fake(std::cell::RefCell::new([None; 2])))
    }

    fn gauges(f: &[Fake; 11]) -> Gauges<'_, Fake> {
        Gauges {
            encoder_utilization: &f[0],
            encoder_sampling_period: &f[1],
            decoder_utilization: &f[2],
            decoder_sampling_period: &f[3],
            jpg_utilization: &f[4],
            jpg_sampling_period: &f[5],
            ofa_utilization: &f[6],
            ofa_sampling_period: &f[7],
            encoder_sessions: &f[8],
            encoder_fps_average: &f[9],
            encoder_latency_average: &f[10],
        }
    }

    /// Readings with a distinct value in every field.
    pub(crate) fn distinct() -> Readings {
        Readings {
            encoder: Some(Utilization {
                percent: 11,
                period_us: 1_001,
            }),
            decoder: Some(Utilization {
                percent: 22,
                period_us: 2_002,
            }),
            jpg: Some(Utilization {
                percent: 33,
                period_us: 3_003,
            }),
            ofa: Some(Utilization {
                percent: 44,
                period_us: 4_004,
            }),
            encoder_stats: Some(EncoderStats {
                sessions: 5,
                average_fps: 66,
                average_latency_us: 7_007,
            }),
        }
    }

    /// What [`distinct`] writes, in the order of [`fakes`].
    pub(crate) const DISTINCT: [i64; 11] = [
        11, 1_001_000, 22, 2_002_000, 33, 3_003_000, 44, 4_004_000, 5, 66, 7_007_000,
    ];

    fn slot(f: &[Fake; 11], id: usize) -> Vec<Option<i64>> {
        f.iter().map(|g| g.0.borrow()[id]).collect()
    }

    #[test]
    fn write_sets_each_gauge_of_one_gpu_and_unsets_them_without_readings() {
        let f = fakes();
        let g = gauges(&f);
        write(&g, 1, &distinct());
        assert_eq!(slot(&f, 1), DISTINCT.map(Some).to_vec());
        assert_eq!(slot(&f, 0), vec![None; 11]);

        // A GPU that could not be opened keeps nothing from before.
        write(&g, 1, &Readings::NONE);
        assert_eq!(slot(&f, 1), vec![None; 11]);

        write(&g, 1, &distinct());
        assert_eq!(slot(&f, 1), DISTINCT.map(Some).to_vec());
    }
}
