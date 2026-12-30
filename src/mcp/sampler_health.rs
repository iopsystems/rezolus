//! `describe-recording`'s sampler health section, read from the recording's
//! `sampler_status` metadata ([`crate::parquet_metadata::KEY_SAMPLER_STATUS`]).
//!
//! The key is the agent's sampler status as its `/status` reported it when
//! the recorder connected, and again after each agent restart. A recording
//! without it (one made before it was captured, a Prometheus scrape, another
//! producer's stream) gets no section: its absence says nothing about health,
//! so nothing is said.

use serde_json::{Map, Value};
use std::collections::BTreeMap;

/// The sampler health of one recording.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct RecordingHealth {
    /// The recording's labels; empty for the only recording of a file.
    pub labels: BTreeMap<String, String>,
    /// How many samplers the agent reported.
    pub total: usize,
    /// One line per sampler that is neither disabled by configuration nor
    /// active and healthy, in the agent's order: `name: state: reasons`.
    pub notable: Vec<String>,
    /// The samplers disabled by configuration. Not a fault.
    pub disabled: Vec<String>,
    /// Each sampler of [`Self::notable`] by name, with its short reason
    /// (`state`, and its health where that differs).
    pub unhealthy: BTreeMap<String, String>,
    /// The metrics of the recording held by a table of a sampler in
    /// [`Self::unhealthy`], each with the sampler's name and short reason.
    /// Filled by [`health_of`]; a metric in a table the agent did not
    /// attribute to a sampler (`unattributed/...`) is not in it.
    pub marks: BTreeMap<String, String>,
}

/// The health of the recording `reader` reads, from its `sampler_status`
/// metadata, with [`RecordingHealth::marks`] from the tables that hold each
/// of its metrics. `None` when it has no `sampler_status`, or when that is
/// not a JSON array.
pub(crate) fn health_of(
    labels: &BTreeMap<String, String>,
    reader: &crate::rez_reader::RezReader,
) -> Option<RecordingHealth> {
    use metriken_query::MetricsSource;
    let json = reader.metadata_get(crate::parquet_metadata::KEY_SAMPLER_STATUS)?;
    let mut health = parse(labels, &json)?;
    if health.unhealthy.is_empty() {
        return Some(health);
    }
    let names: std::collections::BTreeSet<String> = reader
        .counter_names()
        .into_iter()
        .chain(reader.gauge_names())
        .chain(reader.histogram_names())
        .chain(reader.gauge_histogram_names())
        .collect();
    for name in names {
        let owners = reader.owners_of(std::slice::from_ref(&name));
        let mut reasons: Vec<String> = owners
            .iter()
            .filter_map(|t| {
                // A streamed table is keyed `<sampler>/<group>`.
                let sampler = metriken_storage::table_sampler(t.sampler());
                let reason = health.unhealthy.get(sampler)?;
                Some(format!("{sampler} {reason}"))
            })
            .collect();
        reasons.dedup();
        if !reasons.is_empty() {
            health.marks.insert(name, reasons.join("; "));
        }
    }
    Some(health)
}

/// [`health_of`] over the key's value.
pub(crate) fn parse(labels: &BTreeMap<String, String>, json: &str) -> Option<RecordingHealth> {
    let Ok(Value::Array(samplers)) = serde_json::from_str::<Value>(json) else {
        return None;
    };
    let mut health = RecordingHealth {
        labels: labels.clone(),
        total: samplers.len(),
        notable: Vec::new(),
        disabled: Vec::new(),
        unhealthy: BTreeMap::new(),
        marks: BTreeMap::new(),
    };
    for sampler in &samplers {
        let Some(sampler) = sampler.as_object() else {
            continue;
        };
        let name = str_of(sampler, "name").unwrap_or("<unnamed>");
        let state = str_of(sampler, "state").unwrap_or("unknown");
        if state == "disabled" {
            health.disabled.push(printable(name));
            continue;
        }
        if let Some((head, line)) = notable(name, state, sampler) {
            health.notable.push(printable(&line));
            health.unhealthy.insert(name.to_string(), printable(&head));
        }
    }
    Some(health)
}

/// `text` with every control character (a newline, an escape) replaced by a
/// space, so a sampler's `error` or `reason`, which is the agent's text,
/// cannot start a line of its own that reads as another sampler's.
fn printable(text: &str) -> String {
    text.chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect()
}

fn str_of<'a>(obj: &'a Map<String, Value>, key: &str) -> Option<&'a str> {
    obj.get(key).and_then(Value::as_str)
}

/// The short reason (`state`, and the health where it differs) and the line
/// for a sampler that is not plainly healthy and active, or `None` for one
/// that is: state `active`, health absent or `healthy`, and no runtime
/// condition.
fn notable(name: &str, state: &str, sampler: &Map<String, Value>) -> Option<(String, String)> {
    let health = str_of(sampler, "health");
    let runtime: Vec<String> = sampler
        .get("runtime_degraded")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_object)
        .map(|c| {
            format!(
                "{}: {}",
                str_of(c, "condition").unwrap_or("condition"),
                str_of(c, "reason").unwrap_or("no reason given")
            )
        })
        .collect();
    if state == "active" && matches!(health, None | Some("healthy")) && runtime.is_empty() {
        return None;
    }

    let num = |key: &str| sampler.get(key).map(Value::to_string);
    let mut reasons: Vec<String> = Vec::new();
    match state {
        "active" => {}
        "failed" => reasons.push(str_of(sampler, "error").unwrap_or("").to_string()),
        "pmu_limited" => reasons.push(format!(
            "running on {} of {} CPUs",
            num("cpus").unwrap_or_else(|| "?".into()),
            num("of").unwrap_or_else(|| "?".into())
        )),
        "pmu_starved" => reasons.push(format!(
            "not started: wants {} PMU counters, {} free",
            num("wants").unwrap_or_else(|| "?".into()),
            num("free").unwrap_or_else(|| "?".into())
        )),
        "unsupported" => reasons.push(str_of(sampler, "reason").unwrap_or("").to_string()),
        // A state this build does not know: its fields, as the agent sent
        // them, rather than nothing.
        _ => {
            for (k, v) in sampler {
                if !matches!(
                    k.as_str(),
                    "name" | "state" | "health" | "programs" | "runtime_degraded"
                ) {
                    reasons.push(format!(
                        "{k}={}",
                        v.as_str().map_or(v.to_string(), String::from)
                    ));
                }
            }
        }
    }
    // The programs that did not attach as expected. A recorder keeps only
    // those; a 5.x `/samplers` array has every program, so `ok` is skipped.
    for p in sampler
        .get("programs")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_object)
    {
        let verdict = str_of(p, "verdict");
        let failed = match verdict {
            Some(v) => v != "ok" && v != "not_applicable",
            None => p.get("attached").and_then(Value::as_bool) != Some(true),
        };
        if !failed {
            continue;
        }
        let label = str_of(p, "label")
            .or(str_of(p, "name"))
            .unwrap_or("program");
        let error = str_of(p, "error").unwrap_or("did not attach");
        reasons.push(format!(
            "{label} {}: {error}",
            verdict.unwrap_or("not attached")
        ));
    }
    reasons.extend(runtime);
    reasons.retain(|r| !r.is_empty());

    let mut head = state.to_string();
    if let Some(h) = health.filter(|h| *h != "healthy" && *h != state) {
        head.push_str(&format!(" ({h})"));
    }
    let reasons = if reasons.is_empty() {
        "no reason given".to_string()
    } else {
        reasons.join("; ")
    };
    let line = format!("{name}: {head}: {reasons}");
    Some((head, line))
}

/// `describe-recording`'s sampler health section, or an empty string when no
/// recording has `sampler_status`. `combined` is every recording of a
/// combined view: each entry then names its recording, and the recordings
/// without `sampler_status` are named on a line of their own.
pub(crate) fn format_health(
    health: &[RecordingHealth],
    combined: Option<&[BTreeMap<String, String>]>,
) -> String {
    if health.is_empty() {
        return String::new();
    }
    let mut out = String::from(
        "\n\nSampler Health\n==============\n\
         As the agent reported it when the recorder connected, and again after each agent \
         restart; a sampler that changed state at another time is not reflected.\n",
    );
    for rec in health {
        let prefix = if combined.is_some() {
            format!("[{}] ", super::render_labels(&rec.labels))
        } else {
            String::new()
        };
        for line in &rec.notable {
            out.push_str(&format!("- {prefix}{line}\n"));
        }
        if !rec.disabled.is_empty() {
            out.push_str(&format!(
                "- {prefix}disabled by configuration (not a fault): {}\n",
                rec.disabled.join(", ")
            ));
        }
        if rec.notable.is_empty() {
            let running = rec.total - rec.disabled.len();
            out.push_str(&format!(
                "- {prefix}all {running} enabled samplers were active and healthy\n"
            ));
        }
    }
    let silent: Vec<String> = combined
        .unwrap_or_default()
        .iter()
        .filter(|l| !health.iter().any(|h| h.labels == **l))
        .map(|l| format!("[{}]", super::render_labels(l)))
        .collect();
    if !silent.is_empty() {
        out.push_str(&format!(
            "- no sampler status in these recordings, so nothing is said of their health: {}\n",
            silent.join(", ")
        ));
    }
    out.truncate(out.trim_end().len());
    out
}

#[cfg(test)]
/// A degraded, a failed, a PMU-limited, an unsupported and a disabled
/// sampler, and two healthy ones, as an agent's `/status` lists them
/// after the recorder's reduction.
pub(crate) const MIXED: &str = r#"[
    {"name":"blockio","state":"active","health":"degraded","programs":[
        {"name":"block_rq_complete","attached":false,"error":"permission denied",
         "label":"request completion","expected":true,"verdict":"broken"}]},
    {"name":"cpu_perf","state":"pmu_limited","cpus":4,"of":8,"health":"degraded"},
    {"name":"cpu_usage","state":"active"},
    {"name":"gpu_nvidia","state":"unsupported","reason":"no NVIDIA GPU","health":"unsupported"},
    {"name":"network_traffic","state":"disabled"},
    {"name":"scheduler","state":"active","health":"healthy"},
    {"name":"syscall","state":"failed","error":"failed to load BPF program"}
]"#;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_sampler_not_active_and_healthy_is_listed_with_its_reason() {
        let health = parse(&BTreeMap::new(), MIXED).unwrap();
        assert_eq!(health.total, 7);
        assert_eq!(
            health.notable,
            vec![
                "blockio: active (degraded): request completion broken: permission denied",
                "cpu_perf: pmu_limited (degraded): running on 4 of 8 CPUs",
                "gpu_nvidia: unsupported: no NVIDIA GPU",
                "syscall: failed: failed to load BPF program",
            ]
        );
        assert_eq!(health.disabled, vec!["network_traffic"]);
    }

    #[test]
    fn a_runtime_condition_and_an_unknown_state_are_listed() {
        let health = parse(
            &BTreeMap::new(),
            r#"[{"name":"slab","state":"active","health":"degraded",
                 "runtime_degraded":[{"condition":"stuck_sweep","reason":"sweep took 9s"}]},
                {"name":"x","state":"paused","until":"later"}]"#,
        )
        .unwrap();
        assert_eq!(
            health.notable,
            vec![
                "slab: active (degraded): stuck_sweep: sweep took 9s",
                "x: paused: until=later",
            ]
        );
    }

    #[test]
    fn all_healthy_says_so_and_a_value_that_is_not_an_array_is_nothing() {
        let health = parse(
            &BTreeMap::new(),
            r#"[{"name":"a","state":"active"},{"name":"b","state":"disabled"}]"#,
        )
        .unwrap();
        let text = format_health(&[health], None);
        assert!(
            text.contains("all 1 enabled samplers were active and healthy"),
            "{text}"
        );
        assert!(
            text.contains("disabled by configuration (not a fault): b"),
            "{text}"
        );
        assert_eq!(parse(&BTreeMap::new(), r#"{"a":1}"#), None);
        assert_eq!(parse(&BTreeMap::new(), "not json"), None);
        assert_eq!(format_health(&[], None), "");
    }
}
