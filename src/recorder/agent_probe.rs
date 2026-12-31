//! The recorder's [`Probe`] hook for Rezolus agents.
//!
//! The rezolus half of `metriken-recorder`'s detection and identity:
//! recognising a
//! Rezolus agent by `/status`, else the `/` banner every agent serves;
//! wording the refusal of one that cannot stream; and fetching what an agent
//! does not yet put in its handshake (`host` from `/systeminfo`, `version`,
//! `systeminfo`, `descriptions`, and `sampler_status` from `/status`).

use std::collections::BTreeMap;

use reqwest::{Client, Url};

use super::RELEASE_5X;
use crate::parquet_metadata::{KEY_DESCRIPTIONS, KEY_SAMPLER_STATUS, KEY_SYSTEMINFO, KEY_VERSION};
use ::dashboard::identity::REZOLUS;
use metriken_recorder::{At, Enrich, Probe, StreamAnswer, Verdict};
use metriken_storage::layers::PRODUCER_NAME;

/// The recorder-layer metadata key naming which of a producer's programs
/// answered (`agent`, `exporter`), beside `producer_name`.
const PRODUCER_COMPONENT: &str = "producer_component";

/// The first Rezolus release whose agent serves `/metrics/stream`.
pub(crate) const STREAM_SINCE: &str = "5.21.0";

/// The hook `record` detects and enriches endpoints with.
pub(crate) struct RezolusProbe {
    client: Client,
}

impl RezolusProbe {
    pub(crate) fn new(client: Client) -> Self {
        Self { client }
    }
}

/// One GET of a metadata route.
enum Fetched {
    /// A success, with its body.
    Body(String),
    /// An answer that says the route is not there or not this (a 404, a
    /// 403, a body that does not read), which asking again will not change.
    Answered,
    /// No answer, or one that may change (a 5xx, 408 or 429).
    Unanswered,
}

impl Fetched {
    fn answered(&self) -> bool {
        !matches!(self, Fetched::Unanswered)
    }

    fn body(self) -> Option<String> {
        match self {
            Fetched::Body(body) => Some(body),
            _ => None,
        }
    }
}

async fn fetch(client: &Client, base: &Url, path: &str) -> Fetched {
    let mut url = base.clone();
    url.set_path(path);
    url.set_query(None);
    let Ok(response) = client.get(url).send().await else {
        return Fetched::Unanswered;
    };
    let status = response.status();
    if status.is_success() {
        return match response.text().await {
            Ok(body) => Fetched::Body(body),
            Err(_) => Fetched::Answered,
        };
    }
    if StreamAnswer::Status(status.as_u16()).is_transient() {
        Fetched::Unanswered
    } else {
        Fetched::Answered
    }
}

/// What the endpoint is, as far as `/status` and `/` say.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Identified {
    /// A Rezolus agent. `version` from `/status` or the `/` banner;
    /// `epoch` from `/status` only (an agent old enough to lack `/status`
    /// predates the epoch).
    Agent {
        version: Option<String>,
        epoch: Option<String>,
        /// The `samplers` of `/status`, reduced by [`reduce_samplers`] and
        /// serialized; `None` when `/status` gave no array.
        samplers: Option<String>,
    },
    /// One of the two answered, and neither says it is an agent.
    Other,
    /// Neither answered.
    Unanswered,
}

/// Recognise a Rezolus agent at `base`. `/status` is the structured answer
/// and is tried first; it is recent (5.16.0), so an agent that predates it is
/// recognised by the `/` banner, `"Rezolus <version> Agent"`, which every
/// agent this project has shipped serves.
pub(crate) async fn identify(client: &Client, base: &Url) -> Identified {
    let status = fetch(client, base, "/status").await;
    let status_answered = status.answered();
    if let Some(body) = status.body() {
        if let Ok(status) = serde_json::from_str::<StatusBody>(&body) {
            let epoch = (!status.producer_epoch.is_empty()).then_some(status.producer_epoch);
            let version = (!status.version.is_empty()).then_some(status.version);
            if version.is_some() || epoch.is_some() {
                let samplers = status.samplers.and_then(reduce_samplers);
                return Identified::Agent {
                    version,
                    epoch,
                    samplers,
                };
            }
        }
    }
    let root = fetch(client, base, "/").await;
    let root_answered = root.answered();
    if let Some(version) = root.body().as_deref().and_then(parse_root_version) {
        return Identified::Agent {
            version: Some(version),
            epoch: None,
            samplers: None,
        };
    }
    if status_answered || root_answered {
        Identified::Other
    } else {
        Identified::Unanswered
    }
}

/// The parts of an agent's `/status` the hook reads. `uptime_seconds` and
/// `ttl_seconds` are required, as in [`crate::agent::sampler_status::AgentStatus`],
/// so another service's `/status` carrying a `version` is not taken for an
/// agent's; `samplers` is not, so an agent whose `/status` lacks it, or
/// carries one this build cannot read as an array, is still identified by
/// it, and recorded without [`KEY_SAMPLER_STATUS`].
#[derive(serde::Deserialize)]
struct StatusBody {
    version: String,
    #[serde(default)]
    producer_epoch: String,
    #[allow(dead_code)]
    uptime_seconds: u64,
    #[allow(dead_code)]
    ttl_seconds: u64,
    #[serde(default)]
    samplers: Option<serde_json::Value>,
}

/// The `samplers` array of `/status` as [`KEY_SAMPLER_STATUS`] stores it:
/// every sampler, each with its `programs` reduced to those whose `verdict`
/// is neither `ok` nor `not_applicable` (a program with no `verdict`, from
/// an agent that predates it, is kept when it did not attach), and
/// `programs` left out when none remain. A healthy program's entry says only
/// that it attached, which the sampler's state and health already say, and a
/// `not_applicable` one that it was not expected to (a probe for a driver the
/// host does not have); together they are most of the array's size on a
/// Linux host. Read as JSON rather than as
/// [`crate::agent::sampler_status::SamplerStatus`], so a sampler state this
/// build does not know is kept, not dropped. `None` when `samplers` is not
/// an array.
pub(crate) fn reduce_samplers(samplers: serde_json::Value) -> Option<String> {
    use serde_json::Value;
    let Value::Array(mut samplers) = samplers else {
        return None;
    };
    for sampler in &mut samplers {
        let Some(sampler) = sampler.as_object_mut() else {
            continue;
        };
        let keep = |p: &Value| match p.get("verdict") {
            Some(verdict) => !matches!(verdict.as_str(), Some("ok" | "not_applicable")),
            None => p.get("attached").and_then(Value::as_bool) != Some(true),
        };
        let empty = match sampler.get_mut("programs") {
            Some(Value::Array(programs)) => {
                programs.retain(keep);
                programs.is_empty()
            }
            _ => false,
        };
        if empty {
            sampler.remove("programs");
        }
    }
    Some(Value::Array(samplers).to_string())
}

/// Pull the version out of the agent's root page, whose first line is
/// `Rezolus <version> Agent`. Returns `None` for anything else, so a proxy's
/// error page or another service on the port is not taken for an agent.
pub(crate) fn parse_root_version(body: &str) -> Option<String> {
    let first = body.lines().next()?;
    let rest = first.strip_prefix("Rezolus ")?;
    let version = rest.strip_suffix(" Agent")?;
    if version.is_empty() || version.contains(char::is_whitespace) {
        return None;
    }
    Some(version.to_string())
}

#[async_trait::async_trait]
impl Probe for RezolusProbe {
    /// A Rezolus agent is never scraped by 6.x: one whose stream route gave a
    /// transient answer is retried, any other answer refuses it. Anything
    /// that answered `/status` or `/` and is not an agent is scraped as
    /// Prometheus; when neither answered, nothing is known yet.
    async fn not_streamable(&self, url: &Url, at: At, answer: &StreamAnswer) -> Verdict {
        match identify(&self.client, url).await {
            Identified::Agent { version, .. } => {
                if answer.is_transient() {
                    Verdict::Pending
                } else {
                    let mut stream_url = url.clone();
                    stream_url.set_path("/metrics/stream");
                    stream_url.set_query(None);
                    let reason = format!("{stream_url} answered {answer}");
                    Verdict::Refuse {
                        reason: unstreamable_agent(url, version.as_deref(), &reason, at),
                    }
                }
            }
            Identified::Other => Verdict::Scrape,
            Identified::Unanswered => Verdict::Pending,
        }
    }

    /// For a recognised agent: `host` (from `/systeminfo`'s hostname);
    /// metadata `producer_name` (`rezolus`), `producer_component` (`agent`)
    /// and `version`, `systeminfo` and `descriptions` where the agent
    /// served them as JSON objects, and `sampler_status` (reduced by
    /// [`reduce_samplers`]; empty, which removes the key, when its `/status`
    /// carried no `samplers` array). The recorder gives the recording
    /// `__producer__` from `producer_name`, so an agent whose handshake
    /// declares no producer identity is still read as the agent's. Nothing
    /// for an endpoint that `/status` or `/` answered without naming an
    /// agent. `Retry` when neither `/status` nor `/` answered, whatever the
    /// other routes did: whether their bodies are an agent's is not known.
    async fn enrich(&self, url: &Url, _epoch: Option<&str>) -> Enrich {
        let (systeminfo, descriptions, identified) = tokio::join!(
            fetch(&self.client, url, "/systeminfo"),
            fetch(&self.client, url, "/metrics/descriptions"),
            identify(&self.client, url),
        );
        let mut labels = BTreeMap::new();
        let mut metadata = BTreeMap::new();
        // Only an agent's routes are read: on anything else `/systeminfo`
        // and `/metrics/descriptions` are whatever its catch-all serves.
        let (version, epoch, samplers) = match identified {
            Identified::Agent {
                version,
                epoch,
                samplers,
            } => (version, epoch, samplers),
            Identified::Other => {
                return Enrich::Metadata {
                    epoch: None,
                    labels,
                    metadata,
                }
            }
            Identified::Unanswered => return Enrich::Retry,
        };
        metadata.insert(PRODUCER_NAME.to_string(), REZOLUS.to_string());
        metadata.insert(PRODUCER_COMPONENT.to_string(), "agent".to_string());
        if let Some(version) = version {
            metadata.insert(KEY_VERSION.to_string(), version);
        }
        // Always written, empty when this `/status` gave no `samplers`: the
        // fold keeps a key a later entry omits, so after a restart a missing
        // value would leave the dead process's status standing. An empty
        // value in the recorder layer removes the key from that layer, and a
        // first connect without `samplers` leaves no key at all.
        metadata.insert(KEY_SAMPLER_STATUS.to_string(), samplers.unwrap_or_default());
        if let Some(json) = systeminfo.body().filter(|b| is_json_object(b)) {
            if let Some(host) = super::rez::host_from_systeminfo(&json) {
                labels.insert("host".to_string(), host);
            }
            metadata.insert(KEY_SYSTEMINFO.to_string(), json);
        }
        if let Some(json) = descriptions.body().filter(|b| is_json_object(b)) {
            metadata.insert(KEY_DESCRIPTIONS.to_string(), json);
        }
        Enrich::Metadata {
            epoch,
            labels,
            metadata,
        }
    }

    fn merge(&self, key: &str, old: &str, new: &str) -> String {
        merge(key, old, new)
    }
}

/// Whether `body` parses as a JSON object, which an agent's `/systeminfo`
/// and `/metrics/descriptions` both are.
fn is_json_object(body: &str) -> bool {
    serde_json::from_str::<serde_json::Map<String, serde_json::Value>>(body).is_ok()
}

/// How a restarted agent's metadata value replaces the one on record:
/// `descriptions` is the union of the two maps, the new description winning
/// for a metric in both, so the rows from before the restart keep theirs.
/// Every other key takes the new value.
pub(crate) fn merge(key: &str, old: &str, new: &str) -> String {
    if key != KEY_DESCRIPTIONS {
        return new.to_string();
    }
    use serde_json::{Map, Value};
    let parse = |s: &str| serde_json::from_str::<Map<String, Value>>(s).ok();
    match (parse(old), parse(new)) {
        (Some(mut merged), Some(new_map)) => {
            merged.extend(new_map);
            Value::Object(merged).to_string()
        }
        _ => new.to_string(),
    }
}

/// The refusal for a Rezolus agent that cannot serve its replication stream.
///
/// Names the agent's version when `/status` or the `/` banner gave one. An
/// agent older than [`STREAM_SINCE`] is said to predate the stream; one at or
/// after it should serve the stream, so the refusal only quotes what the
/// route answered (a proxy that does not route `/metrics/stream` gives a 404
/// from a current agent). There is no scrape fallback: 6.x records agents by
/// stream only, and points at a 5.x recorder, which scrapes them.
pub(crate) fn unstreamable_agent(url: &Url, version: Option<&str>, reason: &str, at: At) -> String {
    let mut stream_url = url.clone();
    stream_url.set_path("/metrics/stream");
    stream_url.set_query(None);
    let why = match version {
        Some(version) => match predates_stream(version) {
            Some(true) => format!(
                "{url} is Rezolus {version}, which predates the replication stream \
                 (agents serve /metrics/stream from {STREAM_SINCE}): {reason}"
            ),
            _ => format!(
                "{url} is Rezolus {version}, which serves a replication stream, but \
                 {reason}. Check that {stream_url} is reachable from this host; a proxy in \
                 front of the agent may not route it"
            ),
        },
        None => format!(
            "{url} is a Rezolus agent of unknown version, and its replication stream \
             did not open: {reason}. Agents serve /metrics/stream from {STREAM_SINCE}"
        ),
    };
    let upgrade = match version.and_then(predates_stream) {
        Some(false) => String::new(),
        _ => format!("; or upgrade the agent to {STREAM_SINCE} or later"),
    };
    let fallback = format!(
        "rezolus 6.x records Rezolus agents from their replication stream only. A \
         rezolus 5.x recorder ({RELEASE_5X} or later) records this \
         agent by scraping it, and `rezolus recording upgrade --to dendro in.rez -o \
         out.dendro` converts its .rez afterwards{upgrade}"
    );
    let next = match at {
        At::Startup => "Nothing was recorded",
        At::Activation => {
            "This endpoint is excluded from this recording and not retried; the other \
             endpoints keep recording"
        }
        // `At` is non-exhaustive; a moment this hook does not know is
        // worded as a reconnect, the most conservative of the three.
        _ => RECONNECT_REFUSED,
    };
    format!("{why}. {next}. {fallback}")
}

/// What happens to an endpoint refused on a reconnect.
pub(crate) const RECONNECT_REFUSED: &str =
    "This endpoint's recording stops here, keeping the rows it had, and is not retried; the \
     other endpoints keep recording";

/// Whether `version` (as `/status` or the `/` banner reports it) is older
/// than [`STREAM_SINCE`]. `None` when it does not parse as
/// `major.minor.patch`; a pre-release or build suffix is ignored, so
/// `5.21.0-alpha.1` counts as 5.21.0.
pub(crate) fn predates_stream(version: &str) -> Option<bool> {
    let parse = |v: &str| -> Option<(u64, u64, u64)> {
        let core = v.split(['-', '+']).next()?;
        let mut parts = core.split('.').map(|p| p.parse::<u64>().ok());
        let triple = (parts.next()??, parts.next()??, parts.next()??);
        parts.next().is_none().then_some(triple)
    };
    Some(parse(version)? < parse(STREAM_SINCE)?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    /// A `/status` `samplers` array in the shape a Linux agent with every
    /// sampler enabled serves: the BPF samplers with as many programs as
    /// their `mod.bpf.c` has `SEC(...)` entries, all attached, except
    /// `network_interfaces`, 12 of whose 14 are driver probes for drivers
    /// the host does not have (`not_applicable`), and 23 samplers without
    /// programs. A generated estimate, not a capture from a host.
    fn every_sampler_healthy() -> serde_json::Value {
        const BPF: &[(&str, usize)] = &[
            ("blockio", 4),
            ("cpu_bandwidth", 28),
            ("cpu_perf", 2),
            ("cpu_tlb_flush", 3),
            ("cpu_usage", 10),
            ("ext4_alloc", 20),
            ("ext4_journal", 30),
            ("ext4_ops", 8),
            ("memory_edac", 2),
            ("memory_pagecache", 6),
            ("memory_writeback", 8),
            ("network_interfaces", 14),
            ("network_traffic", 4),
            ("scheduler", 6),
            ("syscall", 4),
            ("tcp_connect_latency", 7),
            ("tcp_packet_latency", 6),
            ("tcp_receive", 2),
            ("tcp_retransmit", 1),
            ("tcp_traffic", 4),
            ("xfs_log", 9),
        ];
        let mut samplers: Vec<serde_json::Value> = BPF
            .iter()
            .map(|&(name, programs)| {
                let programs: Vec<serde_json::Value> = (0..programs)
                    .map(|i| {
                        let absent = name == "network_interfaces" && i >= 2;
                        let mut p = serde_json::json!({
                            "name": format!("{name}_tracepoint_program_{i}"),
                            "attached": !absent,
                            "intent": {"type": "required"},
                            "label": format!("{name} probe {i}"),
                            "expected": !absent,
                            "verdict": if absent { "not_applicable" } else { "ok" },
                        });
                        if absent {
                            p["intent"] =
                                serde_json::json!({"type": "driver", "driver": "mlx5_core"});
                        }
                        p
                    })
                    .collect();
                serde_json::json!({
                    "name": name, "state": "active", "health": "healthy", "programs": programs,
                })
            })
            .collect();
        for i in 0..23 {
            samplers.push(serde_json::json!({
                "name": format!("counter_sampler_{i}"), "state": "active", "health": "healthy",
            }));
        }
        serde_json::Value::Array(samplers)
    }

    /// `reduce_samplers` drops the programs that are `ok` or `not_applicable`,
    /// and `programs` with them when none remain; keeps a `broken` one and,
    /// from an agent that predates `verdict`, one that did not attach; and
    /// keeps every sampler. The sizes it prints are the estimates the docs
    /// quote.
    #[test]
    fn reduce_samplers_keeps_only_the_programs_that_did_not_attach_as_expected() {
        let full = every_sampler_healthy();
        let full_len = full.to_string().len();
        let reduced = reduce_samplers(full).unwrap();
        eprintln!(
            "samplers: {full_len} bytes whole, {} bytes reduced",
            reduced.len()
        );
        let samplers: Vec<serde_json::Value> = serde_json::from_str(&reduced).unwrap();
        assert_eq!(samplers.len(), 44);
        assert!(
            samplers.iter().all(|s| s.get("programs").is_none()),
            "{reduced}"
        );

        let reduced = reduce_samplers(serde_json::json!([
            {"name": "blockio", "state": "active", "health": "degraded", "programs": [
                {"name": "a", "attached": false, "verdict": "broken", "error": "EPERM"},
                {"name": "b", "attached": true, "verdict": "ok"},
                {"name": "c", "attached": false, "verdict": "not_applicable"},
            ]},
            {"name": "old", "state": "active", "programs": [
                {"name": "d", "attached": false, "error": "EPERM"},
                {"name": "e", "attached": true},
            ]},
        ]))
        .unwrap();
        let samplers: Vec<serde_json::Value> = serde_json::from_str(&reduced).unwrap();
        let names = |i: usize| -> Vec<&str> {
            samplers[i]["programs"]
                .as_array()
                .unwrap()
                .iter()
                .map(|p| p["name"].as_str().unwrap())
                .collect()
        };
        assert_eq!(names(0), ["a"]);
        assert_eq!(names(1), ["d"]);
        assert_eq!(reduce_samplers(serde_json::json!({"a": 1})), None);
    }

    #[test]
    fn root_version_parses_the_agent_banner() {
        assert_eq!(
            parse_root_version("Rezolus 5.20.0 Agent\nFor information, see: https://rezolus.com\n")
                .as_deref(),
            Some("5.20.0")
        );
        // A prerelease is the interesting case: most of the sampler history
        // worth bisecting lives in `-alpha.N` builds.
        assert_eq!(
            parse_root_version("Rezolus 5.20.1-alpha.0 Agent\n").as_deref(),
            Some("5.20.1-alpha.0")
        );
    }

    #[test]
    fn root_version_refuses_anything_that_is_not_the_banner() {
        // A proxy error page, another service on the port, and a banner with
        // no version in it. None of these may be recorded as a version.
        assert_eq!(parse_root_version("<html>404</html>"), None);
        assert_eq!(parse_root_version("Prometheus 2.5\n"), None);
        assert_eq!(parse_root_version("Rezolus  Agent\n"), None);
        assert_eq!(parse_root_version("Rezolus 5.20.0 Exporter\n"), None);
        assert_eq!(parse_root_version(""), None);
    }

    /// The refusal names the agent and what its stream route answered, the
    /// agent's version when there is one, and points at a 5.x recorder, which
    /// scrapes it. Only an agent older than the stream is said to predate it
    /// (and told to upgrade): a current agent's 404 is quoted as the route's
    /// answer.
    #[test]
    fn an_unstreamable_agent_is_refused_by_version_pointing_at_a_5x_recorder() {
        let url: Url = "http://localhost:4241".parse().unwrap();
        let reason = "http://localhost:4241/metrics/stream answered HTTP 404";
        let msg = unstreamable_agent(&url, Some("5.20.0"), reason, At::Startup);
        for needle in [
            "http://localhost:4241/ is Rezolus 5.20.0",
            "predates",
            reason,
            STREAM_SINCE,
            "Nothing was recorded",
            "5.x recorder",
            RELEASE_5X,
            "recording upgrade --to dendro",
            "upgrade the agent",
        ] {
            assert!(msg.contains(needle), "{needle:?} in {msg}");
        }
        for gone in ["-o out.rez", "-o out.parquet"] {
            assert!(!msg.contains(gone), "{gone:?} in {msg}");
        }

        let msg = unstreamable_agent(&url, Some("5.22.1"), reason, At::Startup);
        assert!(!msg.contains("predates"), "{msg}");
        assert!(!msg.contains("upgrade the agent"), "{msg}");
        assert!(
            msg.contains("Rezolus 5.22.1, which serves") && msg.contains(reason),
            "{msg}"
        );
        assert!(
            msg.contains("Check that http://localhost:4241/metrics/stream is reachable"),
            "{msg}"
        );
        assert!(msg.contains("5.x recorder"), "{msg}");

        let msg = unstreamable_agent(&url, None, reason, At::Startup);
        assert!(msg.contains("unknown version"), "{msg}");
        assert!(msg.contains(STREAM_SINCE), "{msg}");
        assert!(msg.contains("5.x recorder"), "{msg}");

        // On activation and on a reconnect, only the endpoint is left out.
        let msg = unstreamable_agent(&url, Some("5.20.0"), reason, At::Activation);
        assert!(msg.contains("excluded from this recording"), "{msg}");
        assert!(msg.contains("5.x recorder"), "{msg}");
        let msg = unstreamable_agent(&url, Some("5.20.0"), reason, At::Reconnect);
        assert!(msg.contains("recording stops here"), "{msg}");
        assert!(msg.contains("5.x recorder"), "{msg}");
    }

    #[test]
    fn predates_stream_compares_the_release() {
        assert_eq!(predates_stream("5.20.0"), Some(true));
        assert_eq!(predates_stream("4.1.2"), Some(true));
        assert_eq!(predates_stream("5.21.0"), Some(false));
        assert_eq!(predates_stream("5.21.0-alpha.1"), Some(false));
        assert_eq!(predates_stream("6.0.0-alpha.14"), Some(false));
        assert_eq!(predates_stream("5.21"), None);
        assert_eq!(predates_stream("dev"), None);
    }

    // ── detection against in-process producers ──────────────────────────────

    use metriken_recorder::{self as detect, Detected, Transport};
    use std::sync::{Arc, Mutex};

    /// What a fake producer serves.
    #[derive(Clone)]
    enum Fake {
        /// A Prometheus exporter: `/metrics` and a 404 for everything else,
        /// `/` included.
        Prometheus,
        /// An agent older than the stream: the `/` banner, a 404 for the
        /// stream route and `/status`.
        OldAgent(&'static str),
        /// A current agent: a stream, `/status`, `/systeminfo`.
        Agent,
        /// A producer serving only the stream route, whose handshake carries
        /// these labels and metadata.
        StreamOnly(
            Vec<(&'static str, &'static str)>,
            Vec<(&'static str, &'static str)>,
        ),
        /// 503 for everything, as a proxy whose backend is down answers.
        Failing,
        /// 404 for everything, `/metrics` included.
        NotFound,
        /// A producer that is not an agent: a stream on the stream route,
        /// JSON objects on `/systeminfo` and `/metrics/descriptions`, and a
        /// 200 HTML page for every other path.
        Html,
        /// 503 on `/status` and `/`, JSON objects on `/systeminfo` and
        /// `/metrics/descriptions`: whether it is an agent is not known.
        UnsureAgent,
    }

    fn opening(
        epoch: &str,
        labels: &[(&'static str, &'static str)],
        metadata: &[(&'static str, &'static str)],
    ) -> Vec<u8> {
        let map = |pairs: &[(&'static str, &'static str)]| {
            pairs
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect()
        };
        let mut bytes = Vec::new();
        dendro::replicate::wire::write_preamble(&mut bytes).unwrap();
        dendro::replicate::wire::encode_frame(
            &dendro::replicate::Frame::Handshake {
                source: 0,
                uuid: Some(epoch.to_string()),
                labels: map(labels),
                metadata: map(metadata),
                clock_anchor_wall_ns: 1_700_000_000_000_000_000,
                complete: false,
            },
            &mut bytes,
        )
        .unwrap();
        bytes
    }

    fn answer(fake: &Fake, path: &str) -> axum::response::Response {
        use axum::http::{header::CONTENT_TYPE, StatusCode};
        use axum::response::IntoResponse;
        let stream = |labels: &[(&'static str, &'static str)],
                      metadata: &[(&'static str, &'static str)]| {
            (
                [(
                    CONTENT_TYPE,
                    metriken_exposition::stream::WIRE_NAMES.content_type,
                )],
                opening("epoch-1", labels, metadata),
            )
                .into_response()
        };
        match (fake, path) {
            (Fake::Failing, _) => StatusCode::SERVICE_UNAVAILABLE.into_response(),
            (Fake::Prometheus, "/metrics") => "# TYPE up gauge\nup 1\n".into_response(),
            (Fake::OldAgent(version), "/") => format!("Rezolus {version} Agent\n").into_response(),
            (Fake::Agent, "/metrics/stream") => stream(&[("source", "rezolus")], &[]),
            (Fake::Agent, "/status") => r#"{"version":"6.0.0","producer_epoch":"epoch-1",
                "uptime_seconds":1,"ttl_seconds":1,"samplers":[]}"#
                .into_response(),
            (Fake::Agent, "/systeminfo") => r#"{"hostname":"web-01"}"#.into_response(),
            (Fake::Agent, "/") => "Rezolus 6.0.0 Agent\n".into_response(),
            (Fake::StreamOnly(labels, metadata), "/metrics/stream") => stream(labels, metadata),
            (Fake::Html, "/metrics/stream") => stream(&[], &[]),
            (Fake::Html, "/systeminfo") => r#"{"hostname":"web-02"}"#.into_response(),
            (Fake::Html, "/metrics/descriptions") => r#"{"a":"b"}"#.into_response(),
            (Fake::UnsureAgent, "/status" | "/") => StatusCode::SERVICE_UNAVAILABLE.into_response(),
            (Fake::UnsureAgent, "/systeminfo") => r#"{"hostname":"web-03"}"#.into_response(),
            (Fake::UnsureAgent, "/metrics/descriptions") => r#"{"a":"b"}"#.into_response(),
            (Fake::Html, _) => {
                axum::response::Html("<html><body>hello</body></html>").into_response()
            }
            _ => StatusCode::NOT_FOUND.into_response(),
        }
    }

    /// Serve `fake` on a free port; the returned handle changes what it
    /// serves from the next request on.
    async fn serve(fake: Fake) -> (Url, Arc<Mutex<Fake>>) {
        let state = Arc::new(Mutex::new(fake));
        let shared = state.clone();
        let router = axum::Router::new().fallback(move |uri: axum::http::Uri| {
            let fake = shared.lock().unwrap().clone();
            async move { answer(&fake, uri.path()) }
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        });
        (format!("http://{addr}").parse().unwrap(), state)
    }

    fn client() -> Client {
        #[allow(deprecated)]
        let _ = rustls::crypto::ring::default_provider().install_default();
        Client::builder().http1_only().build().unwrap()
    }

    fn cfg() -> detect::DetectConfig {
        let mut cfg = detect::DetectConfig::new(Duration::from_millis(100), Duration::from_secs(2));
        cfg.wire_names = crate::recorder::stream::ACCEPTED_WIRE_NAMES.to_vec();
        cfg
    }

    /// Detection at startup through the library, with this hook.
    async fn detect_startup(url: &Url, transport: Transport) -> Detected {
        let client = client();
        let probe = RezolusProbe::new(client.clone());
        let spec = detect::EndpointSpec::new(url.clone()).with_transport(transport);
        detect::detect(&client, &cfg(), vec![spec], &probe)
            .await
            .remove(0)
    }

    /// The refusal the library reports when the endpoint at `url`, pending
    /// at startup, is detected on a recording's tick ([`At::Activation`]).
    async fn refused_on_activation(url: &Url) -> String {
        let client = client();
        let dir = tempfile::tempdir().unwrap();
        let mut cfg =
            detect::RecorderConfig::new(dir.path().join("a.dendro"), Duration::from_millis(100));
        cfg.wire_names = crate::recorder::stream::ACCEPTED_WIRE_NAMES.to_vec();
        let pending = Detected::Pending {
            spec: detect::EndpointSpec::new(url.clone()),
            reason: "pending at startup".to_string(),
        };
        let (recorder, _ids, mut events) = detect::Recorder::start(
            cfg,
            client.clone(),
            std::sync::Arc::new(RezolusProbe::new(client)),
            vec![pending],
            Vec::new(),
        )
        .await
        .unwrap();
        let reason = tokio::time::timeout(Duration::from_secs(5), async {
            while let Some(event) = events.recv().await {
                if let detect::Event::Refused { reason, .. } = event {
                    return reason;
                }
            }
            panic!("the event channel closed before a refusal");
        })
        .await
        .expect("refused within 5 s");
        recorder.discard().await;
        reason
    }

    /// A Prometheus exporter given by its root URL is scraped at `/metrics`:
    /// its stream route 404s, and `/status` and `/` answer without naming an
    /// agent.
    #[tokio::test]
    async fn a_prometheus_endpoint_at_the_root_is_scraped_at_metrics() {
        let (url, _) = serve(Fake::Prometheus).await;
        match detect_startup(&url, Transport::Auto).await {
            Detected::Scraped { url: scrape, .. } => assert_eq!(scrape.path(), "/metrics"),
            other => panic!("expected a scrape, got {}", describe(&other)),
        }
    }

    /// A producer serving only `/metrics/stream` (no `/metrics/binary`, no
    /// `/status`) is streamed, and the hook does not claim it is an agent.
    #[tokio::test]
    async fn a_stream_only_producer_is_streamed_with_its_handshake_identity() {
        let (url, _) = serve(Fake::StreamOnly(
            vec![("source", "cachecannon")],
            vec![("version", "0.3.0")],
        ))
        .await;
        let sub = match detect_startup(&url, Transport::Auto).await {
            Detected::Streamed { subscription, .. } => subscription,
            other => panic!("expected a stream, got {}", describe(&other)),
        };
        let source = sub.handshake();
        assert_eq!(source.labels["source"], "cachecannon");
        assert_eq!(source.metadata["version"], "0.3.0");

        let probe = RezolusProbe::new(client());
        let (labels, metadata) =
            detect::enrich_within(&probe, &url, Some("epoch-1"), Duration::from_secs(2))
                .await
                .expect("the producer answered, so the hook has a reply");
        assert!(
            labels.is_empty() && metadata.is_empty(),
            "{labels:?} {metadata:?}"
        );
    }

    /// An agent older than the stream is refused, by version, at startup and
    /// on activation, with the wording each calls for. Never scraped.
    #[tokio::test]
    async fn an_agent_without_a_stream_is_refused_by_version() {
        let (url, _) = serve(Fake::OldAgent("5.20.0")).await;
        let at_startup = match detect_startup(&url, Transport::Auto).await {
            Detected::Refused { reason, .. } => reason,
            other => panic!("expected a refusal, got {}", describe(&other)),
        };
        let on_activation = refused_on_activation(&url).await;
        for (reason, next) in [
            (at_startup, "Nothing was recorded"),
            (on_activation, "excluded from this recording"),
        ] {
            for needle in ["Rezolus 5.20.0", "predates", "answered HTTP 404", next] {
                assert!(reason.contains(needle), "{needle:?} in {reason}");
            }
        }
    }

    /// An endpoint that answers 503 to everything is pending, not scraped and
    /// not refused; once it answers as an agent it is streamed.
    #[tokio::test]
    async fn an_endpoint_answering_5xx_is_pending_until_it_streams() {
        let (url, fake) = serve(Fake::Failing).await;
        match detect_startup(&url, Transport::Auto).await {
            Detected::Pending { reason: why, .. } => assert!(why.contains("HTTP 503"), "{why}"),
            other => panic!("expected pending, got {}", describe(&other)),
        }
        *fake.lock().unwrap() = Fake::Agent;
        match detect_startup(&url, Transport::Auto).await {
            Detected::Streamed { .. } => {}
            other => panic!("expected a stream, got {}", describe(&other)),
        }
    }

    /// Nothing listening is pending.
    #[tokio::test]
    async fn an_unreachable_endpoint_is_pending() {
        let port = std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let url: Url = format!("http://127.0.0.1:{port}").parse().unwrap();
        assert!(matches!(
            detect_startup(&url, Transport::Auto).await,
            Detected::Pending { .. }
        ));
    }

    /// `protocol=stream` is never scraped, and `protocol=prometheus` never
    /// asked for a stream.
    #[tokio::test]
    async fn a_declared_protocol_overrides_detection() {
        let (prom, _) = serve(Fake::Prometheus).await;
        match detect_startup(&prom, Transport::Stream).await {
            Detected::Refused { reason, .. } => {
                assert!(reason.contains("protocol=stream"), "{reason}")
            }
            other => panic!("expected a refusal, got {}", describe(&other)),
        }
        let (agent, _) = serve(Fake::Agent).await;
        match detect_startup(&agent, Transport::Prometheus).await {
            Detected::Pending { reason: why, .. } => assert!(why.contains("HTTP 404"), "{why}"),
            other => panic!("expected pending, got {}", describe(&other)),
        }
    }

    /// A current agent's `enrich`: `producer_name=rezolus` and
    /// `producer_component=agent`, `host` from its systeminfo, and its
    /// version, and no `source` label; a reply about another process is
    /// discarded.
    #[tokio::test]
    async fn an_agents_enrich_names_it_and_its_host() {
        let (url, _) = serve(Fake::Agent).await;
        let probe = RezolusProbe::new(client());
        let (labels, metadata) =
            detect::enrich_within(&probe, &url, Some("epoch-1"), Duration::from_secs(2))
                .await
                .unwrap();
        assert!(!labels.contains_key("source"), "{labels:?}");
        assert_eq!(metadata[PRODUCER_NAME], "rezolus");
        assert_eq!(metadata[PRODUCER_COMPONENT], "agent");
        assert_eq!(labels["host"], "web-01");
        assert_eq!(metadata[KEY_VERSION], "6.0.0");
        assert!(
            detect::enrich_within(&probe, &url, Some("epoch-2"), Duration::from_secs(2))
                .await
                .is_err(),
            "a reply naming another epoch is discarded"
        );
    }

    /// A root URL whose stream route, `/status`, `/` and `/metrics` all
    /// answer 404 is pending, not scraped: there is nothing at `/metrics` to
    /// scrape, as a declared `protocol=prometheus` endpoint would find.
    #[tokio::test]
    async fn a_root_url_whose_metrics_404s_is_pending_not_scraped() {
        let (url, _) = serve(Fake::NotFound).await;
        match detect_startup(&url, Transport::Auto).await {
            Detected::Pending { reason: why, .. } => {
                assert!(why.contains("/metrics answered HTTP 404"), "{why}")
            }
            other => panic!("expected pending, got {}", describe(&other)),
        }
    }

    /// An endpoint that is not an agent gets no `host`, `systeminfo` or
    /// `descriptions` from `enrich`, though it answers `/systeminfo` and
    /// `/metrics/descriptions` with JSON objects.
    #[tokio::test]
    async fn enrich_takes_nothing_from_an_endpoint_that_is_not_an_agent() {
        let (url, _) = serve(Fake::Html).await;
        let probe = RezolusProbe::new(client());
        let (labels, metadata) =
            detect::enrich_within(&probe, &url, Some("epoch-1"), Duration::from_secs(2))
                .await
                .expect("the endpoint answered");
        assert!(
            labels.is_empty() && metadata.is_empty(),
            "{labels:?} {metadata:?}"
        );
    }

    /// When neither `/status` nor `/` answers, `enrich` asks again later
    /// rather than reply with nothing: `/systeminfo` and
    /// `/metrics/descriptions` answered, but whether they are an agent's is
    /// not known yet.
    #[tokio::test]
    async fn enrich_retries_while_status_and_root_do_not_answer() {
        let (url, _) = serve(Fake::UnsureAgent).await;
        let probe = RezolusProbe::new(client());
        assert_eq!(probe.enrich(&url, None).await, Enrich::Retry);
        let why = detect::enrich_within(&probe, &url, None, Duration::from_secs(2))
            .await
            .expect_err("nothing to take");
        assert!(why.contains("did not answer"), "{why}");
    }

    /// Another service's `/status` that carries a `version` but neither
    /// `uptime_seconds` nor `ttl_seconds` is not taken for an agent's: the
    /// endpoint is `Other`, and `enrich` takes nothing from it.
    #[tokio::test]
    async fn a_status_without_uptime_and_ttl_is_not_an_agents() {
        let router = axum::Router::new().fallback(|uri: axum::http::Uri| async move {
            use axum::response::IntoResponse;
            match uri.path() {
                "/status" => {
                    r#"{"version":"1.2.3","producer_epoch":"x","samplers":[]}"#.into_response()
                }
                _ => axum::http::StatusCode::NOT_FOUND.into_response(),
            }
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        });
        let url: Url = format!("http://{addr}").parse().unwrap();
        assert!(matches!(identify(&client(), &url).await, Identified::Other));
    }

    /// An agent whose `/systeminfo` or `/metrics/descriptions` body is not a
    /// JSON object (a proxy's error page served with a 200) does not have it
    /// recorded, nor a `host` taken from it.
    #[tokio::test]
    async fn enrich_takes_only_a_json_object_from_an_agent() {
        let router = axum::Router::new().fallback(|uri: axum::http::Uri| async move {
            use axum::response::IntoResponse;
            match uri.path() {
                "/" => "Rezolus 6.0.0 Agent\n".into_response(),
                "/systeminfo" => "<html>hostname</html>".into_response(),
                "/metrics/descriptions" => "[1, 2]".into_response(),
                _ => axum::http::StatusCode::NOT_FOUND.into_response(),
            }
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        });
        let url: Url = format!("http://{addr}").parse().unwrap();
        let probe = RezolusProbe::new(client());
        let (labels, metadata) = detect::enrich_within(&probe, &url, None, Duration::from_secs(2))
            .await
            .expect("the agent answered");
        assert_eq!(metadata[PRODUCER_NAME], "rezolus");
        assert!(!labels.contains_key("host"), "{labels:?}");
        assert!(!metadata.contains_key(KEY_SYSTEMINFO), "{metadata:?}");
        assert!(!metadata.contains_key(KEY_DESCRIPTIONS), "{metadata:?}");
        assert_eq!(metadata[KEY_VERSION], "6.0.0");
    }

    fn describe(d: &Detected) -> String {
        match d {
            Detected::Streamed { .. } => "a stream".to_string(),
            Detected::Scraped { url, .. } => format!("a scrape at {url}"),
            Detected::Refused { reason: r, .. } => format!("a refusal: {r}"),
            Detected::Pending { reason: w, .. } => format!("pending: {w}"),
        }
    }

    #[test]
    fn descriptions_merge_as_a_union_and_other_keys_take_the_new_value() {
        let merged: serde_json::Value = serde_json::from_str(&merge(
            KEY_DESCRIPTIONS,
            r#"{"a":"old a","b":"old b"}"#,
            r#"{"b":"new b","c":"new c"}"#,
        ))
        .unwrap();
        assert_eq!(
            merged,
            serde_json::json!({"a": "old a", "b": "new b", "c": "new c"})
        );
        assert_eq!(merge(KEY_DESCRIPTIONS, "not json", "{}"), "{}");
        assert_eq!(merge(KEY_VERSION, "1", "2"), "2");
    }
}
